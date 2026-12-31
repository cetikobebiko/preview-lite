mod import_fixup;

use crate::document_io::{
    atomic_write_pdf, atomic_write_pdf_with_credential, ensure_unprotected, AtomicWriteReport,
    CommitState, DocumentIoError, DocumentIoFailure, DocumentIoStage,
};
use crate::incremental_save::{
    find_xref_inconsistency, read_appended_section, save_mutation_for_pages_with_credential,
    validate_appended_section, InputFingerprint, RawDocument, RawPage, WriteMode,
};
use crate::pdf_permissions::{
    read_file_security, RequiredPermission, UNPROTECTED_SECURITY_REVISION,
};
use pdfium_render::prelude::*;
use std::collections::HashSet;
use std::os::raw::c_int;
use std::path::{Path, PathBuf};

const MAX_PAGE_DIMENSION_POINTS: f32 = 14_400.0;

fn degrees_from_rotation(rotation: PdfPageRenderRotation) -> i32 {
    match rotation {
        PdfPageRenderRotation::Degrees90 => 90,
        PdfPageRenderRotation::Degrees180 => 180,
        PdfPageRenderRotation::Degrees270 => 270,
        PdfPageRenderRotation::None => 0,
    }
}

fn combine_rotation_degrees(
    current_quarter_turns: i32,
    delta_degrees: i32,
) -> Result<PdfPageRenderRotation, String> {
    rotation_from_degrees(delta_degrees)?;
    let normalized_current = current_quarter_turns.rem_euclid(4) * 90;
    let normalized_delta = delta_degrees.rem_euclid(360);
    rotation_from_degrees(normalized_current + normalized_delta)
}

fn rotation_from_degrees(degrees: i32) -> Result<PdfPageRenderRotation, String> {
    if degrees % 90 != 0 {
        return Err(format!(
            "DOCUMENT_IO_ERROR operation=rotate_page stage=preflight state=prepared: \
             Rotasyon 90 derecenin katı olmalı: {degrees}"
        ));
    }
    Ok(match degrees.rem_euclid(360) {
        90 => PdfPageRenderRotation::Degrees90,
        180 => PdfPageRenderRotation::Degrees180,
        270 => PdfPageRenderRotation::Degrees270,
        _ => PdfPageRenderRotation::None,
    })
}

fn save_logged(
    operation: &str,
    document: &RawDocument<'_>,
    source: &Path,
    temp: &Path,
    affected_pages: &[u32],
    password: Option<&str>,
) -> Result<WriteMode, DocumentIoFailure> {
    let mode =
        save_mutation_for_pages_with_credential(document, source, temp, affected_pages, password)?;
    tracing::info!(operation, write_mode = ?mode, "Sayfa mutasyonu kaydedildi");
    Ok(mode)
}

#[derive(Clone, Debug)]
struct PageSnapshot {
    width: f32,
    height: f32,
    rotation: String,
    text: String,
    annotations: Vec<(String, [f32; 4], Option<String>)>,
}

fn page_snapshots(document: &PdfDocument<'_>) -> Result<Vec<PageSnapshot>, DocumentIoFailure> {
    document
        .pages()
        .as_range()
        .map(|index| {
            let page = document.pages().get(index).map_err(|error| {
                DocumentIoFailure::preflight(format!("Sayfa {index} okunamadı: {error}"))
            })?;
            let rotation = page.rotation().map_err(|error| {
                DocumentIoFailure::preflight(format!("Sayfa {index} rotasyonu okunamadı: {error}"))
            })?;
            let text = page.text().map_err(|error| {
                DocumentIoFailure::preflight(format!("Sayfa {index} metni okunamadı: {error}"))
            })?;
            let annotations = page.annotations();
            let mut annotation_snapshots = Vec::with_capacity(annotations.len());
            for annotation_index in 0..annotations.len() {
                let annotation = annotations.get(annotation_index).map_err(|error| {
                    DocumentIoFailure::preflight(format!(
                        "Sayfa {index} annotation {annotation_index} okunamadı: {error}"
                    ))
                })?;
                let bounds = annotation.bounds().map_err(|error| {
                    DocumentIoFailure::preflight(format!(
                        "Sayfa {index} annotation {annotation_index} bounds okunamadı: {error}"
                    ))
                })?;
                annotation_snapshots.push((
                    format!("{:?}", annotation.annotation_type()),
                    [
                        bounds.left().value,
                        bounds.bottom().value,
                        bounds.right().value,
                        bounds.top().value,
                    ],
                    annotation
                        .contents()
                        .filter(|contents| !contents.is_empty()),
                ));
            }
            Ok(PageSnapshot {
                width: page.width().value,
                height: page.height().value,
                rotation: format!("{rotation:?}"),
                text: crate::worker::pdfium::full_page_text(&text),
                annotations: annotation_snapshots,
            })
        })
        .collect()
}

fn validate_page_snapshots(
    document: &PdfDocument<'_>,
    expected: &[PageSnapshot],
) -> Result<(), DocumentIoFailure> {
    let actual =
        page_snapshots(document).map_err(|error| DocumentIoFailure::invariant(error.detail))?;
    if actual.len() != expected.len() {
        return Err(DocumentIoFailure::invariant(format!(
            "Reorder sayfa sayısı invariant'ı bozuldu: beklenen {}, bulunan {}",
            expected.len(),
            actual.len()
        )));
    }
    for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        let dimensions_match = (actual.width - expected.width).abs() <= 0.01
            && (actual.height - expected.height).abs() <= 0.01;
        let annotations_match = actual.annotations.len() == expected.annotations.len()
            && actual
                .annotations
                .iter()
                .zip(&expected.annotations)
                .all(|(left, right)| {
                    left.0 == right.0
                        && left.2 == right.2
                        && left
                            .1
                            .iter()
                            .zip(right.1)
                            .all(|(left, right)| (*left - right).abs() <= 0.01)
                });
        if !dimensions_match
            || actual.rotation != expected.rotation
            || actual.text != expected.text
            || !annotations_match
        {
            return Err(DocumentIoFailure::invariant(format!(
                "Reorder sayfa {index} içerik/rotasyon/annotation invariant'ı bozuldu"
            )));
        }
    }
    Ok(())
}

fn reject_unsupported_reorder_features(
    pdfium: &Pdfium,
    document: &PdfDocument<'_>,
    source: &std::path::Path,
    password: Option<&str>,
) -> Result<(), DocumentIoFailure> {
    let unsupported = if !document.metadata().is_empty() {
        Some("metadata")
    } else if document.bookmarks().root().is_some() {
        Some("bookmark/outline")
    } else if document.form().is_some() {
        Some("AcroForm")
    } else if !document.attachments().is_empty() {
        Some("attachment")
    } else if !document.signatures().is_empty() {
        Some("digital signature")
    } else {
        None
    };
    if let Some(feature) = unsupported {
        return Err(DocumentIoFailure::preflight(format!(
            "Reorder bu belge özelliğini güvenli biçimde koruyamıyor: {feature}"
        )));
    }

    let source = source.to_str().ok_or_else(|| {
        DocumentIoFailure::preflight("Named-destination kontrolü için kaynak yolu UTF-8 olmalı")
    })?;
    let raw = pdfium.bindings().FPDF_LoadDocument(source, password);
    if raw.is_null() {
        return Err(DocumentIoFailure::preflight(
            "Named-destination kontrolü için kaynak PDF açılamadı",
        ));
    }
    let named_destination_count = pdfium.bindings().FPDF_CountNamedDests(raw);
    pdfium.bindings().FPDF_CloseDocument(raw);
    if named_destination_count > 0 {
        return Err(DocumentIoFailure::preflight(
            "Reorder named destination içeren belgeleri güvenli biçimde koruyamıyor",
        ));
    }
    Ok(())
}

/// Sayfa ağacında miras alınan sayfa özellikleri (ISO 32000-1 §7.7.3.4).
const INHERITABLE_PAGE_KEYS: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];
/// Sayfa ağacı derinliği için savunma sınırı; gerçek belgeler bunun çok altındadır.
const MAX_PAGE_TREE_DEPTH: usize = 64;

struct PageLeaf {
    id: lopdf::ObjectId,
    parent: lopdf::ObjectId,
    /// Kökten bu sayfaya kadar miras gelen özellikler (alt düğüm üst düğümü ezer).
    inherited: lopdf::Dictionary,
}

fn collect_page_leaves(
    document: &lopdf::Document,
    node: lopdf::ObjectId,
    parent: lopdf::ObjectId,
    inherited: &lopdf::Dictionary,
    depth: usize,
    visited: &mut HashSet<lopdf::ObjectId>,
    leaves: &mut Vec<PageLeaf>,
) -> Result<(), String> {
    if depth > MAX_PAGE_TREE_DEPTH {
        return Err("sayfa ağacı çok derin".to_string());
    }
    if !visited.insert(node) {
        return Err(format!("sayfa ağacında {node:?} birden fazla kez geçiyor"));
    }
    let dictionary = document
        .get_dictionary(node)
        .map_err(|error| format!("sayfa ağacı düğümü {node:?} okunamadı: {error}"))?;
    let is_pages = dictionary
        .get(b"Type")
        .and_then(lopdf::Object::as_name)
        .map(|name| name == b"Pages")
        .unwrap_or_else(|_| dictionary.has(b"Kids"));
    if !is_pages {
        leaves.push(PageLeaf {
            id: node,
            parent,
            inherited: inherited.clone(),
        });
        return Ok(());
    }
    let mut here = inherited.clone();
    for key in INHERITABLE_PAGE_KEYS {
        if let Ok(value) = dictionary.get(key) {
            here.set(key.to_vec(), value.clone());
        }
    }
    let kids = dictionary
        .get(b"Kids")
        .and_then(lopdf::Object::as_array)
        .map_err(|_| format!("sayfa ağacı düğümü {node:?} /Kids taşımıyor"))?;
    for kid in kids {
        let kid = kid
            .as_reference()
            .map_err(|_| "sayfa ağacında doğrudan (dolaylı olmayan) nesne var".to_string())?;
        collect_page_leaves(document, kid, node, &here, depth + 1, visited, leaves)?;
    }
    Ok(())
}

/// Tam permütasyonu lopdf ile artımlı bir güncelleme olarak yazar (tasarım §4.1, S3/S3b).
///
/// Yalnız sayfa ağacı değişir: kök `/Pages` düğümünün `/Kids`'i yeni sırayla yazılır. Ara
/// düğümlerin altındaki sayfalar köke taşınır; ara düğümlerden miras aldıkları özellikler
/// sayfaya açıkça yazılır. Kök düğümün kendi özellikleri yerinde kalır, bu yüzden zaten kökün
/// altındaki sayfalara dokunulmaz. Diğer bütün nesneler (outline, named destination, AcroForm,
/// ekler, imzalar, metadata) değişmez ve aynı sayfa nesnelerini göstermeye devam eder.
///
/// AGENTS.md lopdf sınırları: job worker'da, snapshot'ın kopyası üzerinde, `atomic_write_pdf`
/// içinde çalışır; şifreli belge reddedilir; çıktı `validate_append_only` ve ardından PDFium
/// sayfa doğrulamasından geçer. Gerekçe: PDFium'un sayfa sırasını değiştiren bir API'si yoktur.
/// Lets the reorder see the page tree without holding a copy of every stream: content is
/// emptied except in object and xref streams, which lopdf still has to read. Only page-tree
/// dictionaries are written, so the emptied streams are never serialized.
///
/// lopdf uses the filter two ways: for a top-level object it keeps the object as modified in
/// place and only checks the result for `None`; for a member of an object stream it keeps the
/// returned object. Streams are never object-stream members, so only non-streams are returned.
fn page_tree_only(
    id: lopdf::ObjectId,
    object: &mut lopdf::Object,
) -> Option<(lopdf::ObjectId, lopdf::Object)> {
    match object {
        lopdf::Object::Stream(stream) => {
            if !stream.dict.has_type(b"ObjStm") && !stream.dict.has_type(b"XRef") {
                stream.content = Vec::new();
            }
            Some((id, lopdf::Object::Null))
        }
        other => Some((id, other.clone())),
    }
}

/// Önceki XRef akışından yeni artımlı trailer'a taşınmaması gereken iç anahtarlar.
const STALE_REORDER_TRAILER_KEYS: &[&[u8]] = &[
    b"XRefStm",
    b"Type",
    b"W",
    b"Index",
    b"Length",
    b"Filter",
    b"DecodeParms",
    b"DL",
    b"F",
    b"FFilter",
    b"FDecodeParms",
];

/// Tek bir akışın açılma üst sınırı (64 MiB).
const MAX_DECOMPRESSED_REORDER_STREAM_BYTES: usize = 64 * 1024 * 1024;

/// Writes the reordered document to `temp` as an incremental update of `input`. `input` is
/// consumed so the bytes are held once; the output goes straight to the file and is checked
/// from disk.
fn reorder_incrementally(
    input: Vec<u8>,
    order: &[u32],
    page_count: usize,
    temp: &Path,
    password: Option<&str>,
) -> Result<(), String> {
    if let Some(reason) = find_xref_inconsistency(&input) {
        return Err(format!("xref zinciri onarım gerektiriyor: {reason}"));
    }
    let might_be_encrypted =
        password.is_some() || input.windows(b"/Encrypt".len()).any(|w| w == b"/Encrypt");
    let options = lopdf::LoadOptions {
        filter: (!might_be_encrypted).then_some(page_tree_only),
        max_decompressed_size: Some(MAX_DECOMPRESSED_REORDER_STREAM_BYTES),
        ..Default::default()
    };
    let previous =
        crate::lopdf_compat::load_mem_with_options_and_credential(&input, options, password)
            .map_err(|error| match error {
                crate::lopdf_compat::CredentialedLoadError::Parse => {
                    "lopdf belgeyi ayrıştıramadı".to_string()
                }
                crate::lopdf_compat::CredentialedLoadError::CredentialRequired => {
                    "şifreli belge için parola gerekiyor".to_string()
                }
                crate::lopdf_compat::CredentialedLoadError::CredentialRejected => {
                    "şifreli belge parolası doğrulanamadı".to_string()
                }
            })?;
    if crate::lopdf_compat::was_encrypted(&previous) {
        let has_indirect_encrypt = previous
            .encryption_state
            .as_ref()
            .and_then(|state| state.encrypt_object_id())
            .is_some();
        if !has_indirect_encrypt {
            return Err(
                "şifreli belgenin güvenlik sözlüğü artımlı sıralama için desteklenmiyor"
                    .to_string(),
            );
        }
    }
    let catalog = previous
        .trailer
        .get(b"Root")
        .and_then(lopdf::Object::as_reference)
        .map_err(|_| "belge kataloğu bulunamadı".to_string())?;
    let root = previous
        .get_dictionary(catalog)
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(lopdf::Object::as_reference)
        .map_err(|_| "kök /Pages düğümü bulunamadı".to_string())?;
    let mut leaves = Vec::with_capacity(page_count);
    collect_page_leaves(
        &previous,
        root,
        root,
        &lopdf::Dictionary::new(),
        0,
        &mut HashSet::new(),
        &mut leaves,
    )?;
    if leaves.len() != page_count {
        return Err(format!(
            "sayfa ağacında {} sayfa var, PDFium {page_count} sayfa görüyor",
            leaves.len()
        ));
    }
    let version = previous.version.clone();
    let fingerprint = InputFingerprint::of(&input);
    let mut incremental = lopdf::IncrementalDocument::create_from(input, previous);
    // Artımlı bölümün başına yazılan `%PDF-x.y` satırı yalnız bir yorumdur; sürümü koru.
    incremental.new_document.version = version;
    for key in STALE_REORDER_TRAILER_KEYS {
        incremental.new_document.trailer.remove(key);
    }
    for leaf in leaves.iter().filter(|leaf| leaf.parent != root) {
        incremental
            .opt_clone_object_to_new_document(leaf.id)
            .map_err(|error| format!("sayfa {:?} kopyalanamadı: {error}", leaf.id))?;
        let page = incremental
            .new_document
            .get_object_mut(leaf.id)
            .and_then(lopdf::Object::as_dict_mut)
            .map_err(|error| format!("sayfa {:?} düzenlenemedi: {error}", leaf.id))?;
        for (key, value) in leaf.inherited.iter() {
            if page.get(key).is_err() {
                page.set(key.clone(), value.clone());
            }
        }
        page.set("Parent", lopdf::Object::Reference(root));
    }
    incremental
        .opt_clone_object_to_new_document(root)
        .map_err(|error| format!("kök /Pages kopyalanamadı: {error}"))?;
    let root_dictionary = incremental
        .new_document
        .get_object_mut(root)
        .and_then(lopdf::Object::as_dict_mut)
        .map_err(|error| format!("kök /Pages düzenlenemedi: {error}"))?;
    root_dictionary.set(
        "Kids",
        lopdf::Object::Array(
            order
                .iter()
                .map(|&index| lopdf::Object::Reference(leaves[index as usize].id))
                .collect(),
        ),
    );
    root_dictionary.set("Count", lopdf::Object::Integer(page_count as i64));
    {
        let file =
            std::fs::File::create(temp).map_err(|error| format!("temp PDF açılamadı: {error}"))?;
        let mut writer = std::io::BufWriter::new(file);
        incremental
            .save_to(&mut writer)
            .map_err(|error| format!("artımlı güncelleme yazılamadı: {error}"))?;
        writer
            .into_inner()
            .map_err(|error| error.into_error())
            .and_then(|file| file.sync_all())
            .map_err(|error| format!("temp PDF yazılamadı: {error}"))?;
    }
    drop(incremental);
    let appended = read_appended_section(temp, &fingerprint)
        .map_err(|error| format!("temp PDF okunamadı: {error}"))?
        .map_err(|failure| failure.detail)?;
    validate_appended_section(&fingerprint, &appended).map_err(|failure| failure.detail)
}

#[derive(Clone, Copy)]
pub enum ReorderMode {
    FullPermutation,
    OrderedSubset,
}

fn validate_reorder(
    order: &[u32],
    page_count: u16,
    mode: ReorderMode,
) -> Result<(), DocumentIoFailure> {
    if order.is_empty() {
        return Err(DocumentIoFailure::preflight("Sayfa sırası boş bırakılamaz"));
    }
    if matches!(mode, ReorderMode::FullPermutation) && order.len() != page_count as usize {
        return Err(DocumentIoFailure::preflight(format!(
            "Yerinde reorder tam permütasyon olmalı: beklenen {page_count}, verilen {}",
            order.len()
        )));
    }
    let mut seen = HashSet::with_capacity(order.len());
    for &index in order {
        if index >= page_count as u32 {
            return Err(DocumentIoFailure::preflight(format!(
                "Sayfa indeksi aralık dışında: {index} >= {page_count}"
            )));
        }
        if !seen.insert(index) {
            return Err(DocumentIoFailure::preflight(format!(
                "Tekrarlanan sayfa indeksi: {index}"
            )));
        }
    }
    if matches!(mode, ReorderMode::FullPermutation) && seen.len() != page_count as usize {
        return Err(DocumentIoFailure::preflight(
            "Yerinde reorder bütün sayfaları tam bir kez içermeli",
        ));
    }
    Ok(())
}

pub fn reorder_pdf_to_target(
    source_path: String,
    page_order: Vec<u32>,
    target_path: String,
    password: Option<String>,
    mode: ReorderMode,
) -> Result<(), String> {
    reorder_pdf_to_target_report(source_path, page_order, target_path, password, mode)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

const MAX_INCREMENTAL_REORDER_BYTES: usize = 256 * 1024 * 1024;

fn read_bounded_reorder_input(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let file =
        std::fs::File::open(path).map_err(|error| format!("Kaynak PDF okunamadı: {error}"))?;
    let meta_len = file
        .metadata()
        .map_err(|error| format!("Kaynak PDF okunamadı: {error}"))?
        .len();
    let max_u64 = max_bytes as u64;
    if meta_len > max_u64 {
        return Err("Kaynak PDF artımlı sıralama için çok büyük (256 MiB sınırı)".to_string());
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta_len).unwrap_or(0).min(max_bytes));
    file.take(max_u64.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Kaynak PDF okunamadı: {error}"))?;
    if bytes.len() > max_bytes {
        return Err("Kaynak PDF artımlı sıralama için çok büyük (256 MiB sınırı)".to_string());
    }
    Ok(bytes)
}

pub(crate) fn reorder_pdf_to_target_report(
    source_path: String,
    page_order: Vec<u32>,
    target_path: String,
    password: Option<String>,
    mode: ReorderMode,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let source = PathBuf::from(&source_path);
    let target = PathBuf::from(&target_path);
    let source_for_write = source.clone();
    let password_for_write = password.clone();
    atomic_write_pdf_with_credential(
        match mode {
            ReorderMode::FullPermutation => "reorder_pages",
            ReorderMode::OrderedSubset => "reorder_pdf_pages",
        },
        std::slice::from_ref(&source),
        &target,
        password.as_deref(),
        move |pdfium, temp| {
            let (security_revision, _bits, permissions) = read_file_security(
                pdfium.bindings(),
                &source_for_write,
                password_for_write.as_deref(),
            )
            .map_err(|detail| {
                DocumentIoFailure::preflight(format!("Kaynak PDF açılamadı: {detail}"))
            })?;
            let is_encrypted = security_revision != UNPROTECTED_SECURITY_REVISION;
            if is_encrypted {
                if matches!(mode, ReorderMode::OrderedSubset) {
                    return Err(DocumentIoFailure::preflight(
                        "Şifreli PDF'lerde sayfa ayıklama desteklenmiyor; önce güvenlik ayarlarından korumasız bir kopya oluşturun",
                    ));
                }
                if !permissions.allows(RequiredPermission::Assemble) {
                    return Err(DocumentIoFailure::preflight(
                        RequiredPermission::Assemble.denied_message(Some("sayfa sıralama")),
                    ));
                }
            }
            let source_document = pdfium
                .load_pdf_from_file(&source_for_write, password_for_write.as_deref())
                .map_err(|error| {
                    DocumentIoFailure::preflight(format!("Kaynak PDF açılamadı: {error}"))
                })?;
            let source_count = source_document.pages().len();
            validate_reorder(&page_order, source_count, mode)?;
            let source_pages = page_snapshots(&source_document)?;
            let expected_pages = page_order
                .iter()
                .map(|index| source_pages[*index as usize].clone())
                .collect::<Vec<_>>();

            // Yerinde sıralama önce artımlı denenir; böylece imzalı baytlar, şifreleme ve sayfa
            // dışındaki bütün yapılar korunur. Ayıklama (OrderedSubset) yeni bir belgedir,
            // yalnızca şifresiz PDF'lerde PDFium'la yazılır.
            if matches!(mode, ReorderMode::FullPermutation) {
                let incremental_result =
                    read_bounded_reorder_input(&source_for_write, MAX_INCREMENTAL_REORDER_BYTES)
                        .and_then(|input| {
                            reorder_incrementally(
                                input,
                                &page_order,
                                usize::from(source_count),
                                temp,
                                password_for_write.as_deref(),
                            )
                        });
                match incremental_result {
                    Ok(()) => {
                        tracing::info!(
                            operation = "reorder_pages",
                            write_mode = ?WriteMode::Appended,
                            "Sayfa sırası kaydedildi"
                        );
                        return Ok(expected_pages);
                    }
                    Err(reason) if is_encrypted => {
                        // KRİTİK: `create_new_pdf()` şifrelemeyi sessizce kaldırır; şifreli
                        // belgelerde asla tam yeniden yazıma geçilmez (fail-closed).
                        return Err(DocumentIoFailure::write(format!(
                            "Şifreli belge artımlı (incremental) sıralanamadı; şifrelemeyi korumak için tam yeniden yazıma geçilmedi: {reason}"
                        )));
                    }
                    Err(reason) if !source_document.signatures().is_empty() => {
                        return Err(DocumentIoFailure::write(format!(
                            "İmzalı belge artımlı (incremental) sıralanamadı; imzaları korumak için tam yeniden yazıma geçilmedi: {reason}"
                        )));
                    }
                    Err(reason) => tracing::warn!(
                        code = "INCREMENTAL_WRITE_FALLBACK",
                        reason = %reason,
                        "Artımlı sıralama kullanılamadı; imzasız belge tam yeniden yazılıyor"
                    ),
                }
            }

            reject_unsupported_reorder_features(
                pdfium,
                &source_document,
                &source_for_write,
                password_for_write.as_deref(),
            )?;

            let mut output = pdfium.create_new_pdf().map_err(|error| {
                DocumentIoFailure::write(format!("Yeni PDF oluşturulamadı: {error}"))
            })?;
            for &index in &page_order {
                let destination = output.pages().len();
                output
                    .pages_mut()
                    .copy_page_from_document(&source_document, index as u16, destination)
                    .map_err(|error| {
                        DocumentIoFailure::write(format!("Sayfa {index} kopyalanamadı: {error}"))
                    })?;
            }
            output.save_to_file(temp).map_err(|error| {
                DocumentIoFailure::write(format!("Temp PDF kaydedilemedi: {error}"))
            })?;
            Ok(expected_pages)
        },
        |document, expected_pages| validate_page_snapshots(document, expected_pages),
    )
}

/// Rotates a page clockwise by `degrees` relative to its current /Rotate value.
pub(crate) fn rotate_page_report(
    file_path: String,
    page_index: u32,
    degrees: i32,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    rotation_from_degrees(degrees).map_err(|detail| {
        DocumentIoError::new(
            "rotate_page",
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail,
        )
    })?;
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let password_for_write = password.clone();

    atomic_write_pdf_with_credential(
        "rotate_page",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            let bindings = pdfium.bindings();
            let document = RawDocument::open_for_mutation_with_permission(
                bindings,
                &source,
                password_for_write.as_deref(),
                RequiredPermission::Assemble,
            )?;
            let page_count = document.page_count()?;
            if page_index >= u32::from(page_count) {
                return Err(DocumentIoFailure::preflight(format!(
                    "Sayfa indeksi aralık dışında: {page_index} >= {page_count}"
                )));
            }
            let rotation = {
                let page = RawPage::load(&document, page_index)?;
                // FPDFPage_{Get,Set}Rotation çeyrek dönüş sayısıdır (0–3).
                let rotation =
                    combine_rotation_degrees(bindings.FPDFPage_GetRotation(page.handle), degrees)
                        .map_err(DocumentIoFailure::preflight)?;
                bindings.FPDFPage_SetRotation(page.handle, degrees_from_rotation(rotation) / 90);
                rotation
            };
            save_logged(
                "rotate_page",
                &document,
                &source,
                temp,
                &[page_index],
                password_for_write.as_deref(),
            )?;
            Ok((page_count, format!("{rotation:?}")))
        },
        move |document, (expected_count, expected_rotation)| {
            if document.pages().len() != *expected_count {
                return Err(DocumentIoFailure::invariant(format!(
                    "Rotate sayfa sayısını değiştirdi: beklenen {expected_count}, bulunan {}",
                    document.pages().len()
                )));
            }
            let page = document.pages().get(page_index as u16).map_err(|error| {
                DocumentIoFailure::invariant(format!("Döndürülen sayfa doğrulanamadı: {error}"))
            })?;
            let actual = page.rotation().map_err(|error| {
                DocumentIoFailure::invariant(format!("Sayfa rotasyonu okunamadı: {error}"))
            })?;
            if format!("{actual:?}") != *expected_rotation {
                return Err(DocumentIoFailure::invariant(format!(
                    "Rotasyon invariant'ı bozuldu: beklenen {expected_rotation}, bulunan {actual:?}"
                )));
            }
            Ok(())
        },
    )
}

pub(crate) fn delete_pages_report(
    file_path: String,
    page_indices: Vec<u32>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let password_for_write = password.clone();
    atomic_write_pdf_with_credential(
        "delete_pages",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            let bindings = pdfium.bindings();
            let document = RawDocument::open_for_mutation_with_permission(
                bindings,
                &source,
                password_for_write.as_deref(),
                RequiredPermission::Assemble,
            )?;
            let page_count = document.page_count()?;
            if page_indices.is_empty() {
                return Err(DocumentIoFailure::preflight("Silinecek sayfa listesi boş"));
            }
            let mut unique = HashSet::with_capacity(page_indices.len());
            for &index in &page_indices {
                if index >= page_count as u32 {
                    return Err(DocumentIoFailure::preflight(format!(
                        "Sayfa indeksi aralık dışında: {index} >= {page_count}"
                    )));
                }
                if !unique.insert(index) {
                    return Err(DocumentIoFailure::preflight(format!(
                        "Tekrarlanan sayfa indeksi: {index}"
                    )));
                }
            }
            if unique.len() >= page_count as usize {
                return Err(DocumentIoFailure::preflight(
                    "Belgedeki bütün sayfalar silinemez",
                ));
            }
            let mut sorted = unique.into_iter().collect::<Vec<_>>();
            sorted.sort_unstable_by(|left, right| right.cmp(left));
            for index in sorted {
                bindings.FPDFPage_Delete(document.handle, index as c_int);
            }
            let expected_count = page_count - page_indices.len() as u16;
            if document.page_count()? != expected_count {
                return Err(DocumentIoFailure::write(format!(
                    "Sayfalar silinemedi: beklenen {expected_count} sayfa"
                )));
            }
            save_logged(
                "delete_pages",
                &document,
                &source,
                temp,
                &[],
                password_for_write.as_deref(),
            )?;
            Ok(expected_count)
        },
        |document, expected_count| {
            if document.pages().len() != *expected_count {
                return Err(DocumentIoFailure::invariant(format!(
                    "Delete sayfa sayısı invariant'ı bozuldu: beklenen {expected_count}, bulunan {}",
                    document.pages().len()
                )));
            }
            Ok(())
        },
    )
}

pub(crate) fn insert_blank_page_report(
    file_path: String,
    at_index: u32,
    width: f32,
    height: f32,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || width > MAX_PAGE_DIMENSION_POINTS
        || height > MAX_PAGE_DIMENSION_POINTS
    {
        return Err(DocumentIoError::new(
            "insert_blank_page",
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            format!(
                "Sayfa boyutları PDF point olarak 0 ile {MAX_PAGE_DIMENSION_POINTS} arasında olmalı"
            ),
        ));
    }

    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let password_for_write = password.clone();
    atomic_write_pdf_with_credential(
        "insert_blank_page",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            let bindings = pdfium.bindings();
            let document = RawDocument::open_for_mutation_with_permission(
                bindings,
                &source,
                password_for_write.as_deref(),
                RequiredPermission::Assemble,
            )?;
            let page_count = document.page_count()?;
            if at_index > page_count as u32 {
                return Err(DocumentIoFailure::preflight(format!(
                    "Ekleme indeksi aralık dışında: {at_index} > {page_count}"
                )));
            }
            let page = bindings.FPDFPage_New(
                document.handle,
                at_index as c_int,
                f64::from(width),
                f64::from(height),
            );
            if page.is_null() {
                return Err(DocumentIoFailure::write("Boş sayfa oluşturulamadı"));
            }
            bindings.FPDF_ClosePage(page);
            save_logged(
                "insert_blank_page",
                &document,
                &source,
                temp,
                &[at_index],
                password_for_write.as_deref(),
            )?;
            Ok((page_count + 1, width, height))
        },
        move |document, (expected_count, expected_width, expected_height)| {
            if document.pages().len() != *expected_count {
                return Err(DocumentIoFailure::invariant(format!(
                    "Blank-page sayfa sayısı invariant'ı bozuldu: beklenen {expected_count}, bulunan {}",
                    document.pages().len()
                )));
            }
            let size = document
                .pages()
                .page_size(at_index as u16)
                .map_err(|error| {
                    DocumentIoFailure::invariant(format!("Yeni sayfa MediaBox okunamadı: {error}"))
                })?;
            if (size.width().value - expected_width).abs() > 0.01
                || (size.height().value - expected_height).abs() > 0.01
            {
                return Err(DocumentIoFailure::invariant(format!(
                    "Yeni sayfa MediaBox invariant'ı bozuldu: beklenen {}x{}, bulunan {}x{}",
                    expected_width,
                    expected_height,
                    size.width().value,
                    size.height().value
                )));
            }
            Ok(())
        },
    )
}

/// Bir içe aktarmada en fazla kopyalanan sayfa.
const MAX_IMPORTED_PAGES: usize = 10_000;

/// Sayfaları `at_index`'e kopyalar: `source` yoksa aynı belgeden (çoğaltma), varsa job
/// dizinindeki başka bir PDF'ten. `source_pages` boşsa kaynağın tüm sayfaları alınır.
/// `replace_count` > 0 ise eklenen sayfalardan hemen sonra gelen o kadar eski sayfa silinir;
/// böylece `at_index`'ten başlayan sayfalar kaynaktakilerle değiştirilmiş olur.
///
/// PDFium (`FPDF_ImportPagesByIndex`) sayfa içeriğini ve açıklamaları kopyalar; ardından
/// `import_fixup` kopyalanan form alanlarını hedef `/AcroForm`'a artımlı olarak kaydeder,
/// değiştirilen sayfalardan kalan yetim alanları temizler ve dahili bağlantı hedeflerini yeni
/// sayfalara yeniden bağlar.
pub(crate) fn import_pages_report(
    file_path: String,
    source: Option<PathBuf>,
    source_pages: Vec<u32>,
    at_index: u32,
    replace_count: u32,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    if source_pages.len() > MAX_IMPORTED_PAGES {
        return Err(DocumentIoError::new(
            "import_pages",
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            format!("Bir seferde en fazla {MAX_IMPORTED_PAGES} sayfa eklenebilir"),
        ));
    }
    let path = PathBuf::from(&file_path);
    let target = path.clone();
    let password_for_write = password.clone();
    let mut inputs = vec![path.clone()];
    inputs.extend(source.iter().cloned());
    atomic_write_pdf_with_credential(
        "import_pages",
        &inputs,
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            let bindings = pdfium.bindings();
            let document = RawDocument::open_for_mutation_with_permission(
                bindings,
                &target,
                password_for_write.as_deref(),
                RequiredPermission::Assemble,
            )?;
            let page_count = u32::from(document.page_count()?);
            let dest_was_signed = bindings.FPDF_GetSignatureCount(document.handle) > 0;
            // Çoğaltmada kaynak, düzenlenen belgenin ayrı açılmış bir kopyasıdır: PDFium aynı
            // handle'ı hem kaynak hem hedef olarak kullanmaz.
            let same_document = source.is_none();
            let (source_path, source_password) = match &source {
                Some(path) => (path.as_path(), None),
                None => (target.as_path(), password_for_write.as_deref()),
            };
            let source_str = source_path
                .to_str()
                .ok_or_else(|| DocumentIoFailure::preflight("Kaynak PDF yolu UTF-8 değil"))?;
            let source_document = RawDocument::open(bindings, source_str, source_password)
                .ok_or_else(|| {
                    DocumentIoFailure::preflight(format!(
                        "Kaynak PDF açılamadı (PDFium hata kodu {}); parolalı PDF'lerden sayfa eklenemez",
                        bindings.FPDF_GetLastError()
                    ))
                })?;
            let source_count = u32::from(source_document.page_count()?);
            let indices: Vec<u32> = if source_pages.is_empty() {
                (0..source_count).collect()
            } else {
                source_pages.clone()
            };
            if indices.is_empty() || indices.len() > MAX_IMPORTED_PAGES {
                return Err(DocumentIoFailure::preflight(
                    "Eklenecek sayfa yok ya da sayfa sayısı sınırı aşıldı",
                ));
            }
            if let Some(bad) = indices.iter().find(|index| **index >= source_count) {
                return Err(DocumentIoFailure::preflight(format!(
                    "Kaynak sayfa aralık dışında: {} > {source_count}",
                    bad + 1
                )));
            }
            if at_index > page_count || replace_count > page_count - at_index {
                return Err(DocumentIoFailure::preflight(format!(
                    "Ekleme konumu aralık dışında: {at_index} (+{replace_count}) > {page_count}"
                )));
            }
            let mut sizes = Vec::with_capacity(indices.len());
            for index in &indices {
                let mut size = FS_SIZEF {
                    width: 0.0,
                    height: 0.0,
                };
                if !bindings.is_true(bindings.FPDF_GetPageSizeByIndexF(
                    source_document.handle,
                    *index as c_int,
                    &mut size,
                )) {
                    return Err(DocumentIoFailure::preflight(
                        "Kaynak sayfa boyutu okunamadı",
                    ));
                }
                sizes.push((size.width, size.height));
            }
            let c_indices: Vec<c_int> = indices.iter().map(|index| *index as c_int).collect();
            if !bindings.is_true(bindings.FPDF_ImportPagesByIndex_vec(
                document.handle,
                source_document.handle,
                c_indices,
                at_index as c_int,
            )) {
                return Err(DocumentIoFailure::write("Sayfalar kopyalanamadı"));
            }
            let inserted = indices.len() as u32;
            // Değiştirilen sayfalar eklenenlerin hemen arkasındadır; sondan başa silinir.
            for offset in (0..replace_count).rev() {
                bindings.FPDFPage_Delete(document.handle, (at_index + inserted + offset) as c_int);
            }
            let affected_pages: Vec<u32> = (at_index..at_index + inserted).collect();
            let write_mode = save_logged(
                "import_pages",
                &document,
                &target,
                temp,
                &affected_pages,
                password_for_write.as_deref(),
            )?;
            // `source_document`, `save_logged` ve `document` kapanışı tamamlanana kadar canlı
            // kalmalı: `FPDF_ImportPagesByIndex` kopyaladığı bazı dolaylı referanslarda (ör.
            // içe aktarılmayan `/Parent` veya `/Dest`) kaynak `CPDF_IndirectObjectHolder`
            // işaretçisini tutabilir; `FPDF_FULL_REWRITE` sırasında `source_document` daha önce
            // kapatılmışsa PDFium `GetObjectsWithReferences` içinde çöker (SIGSEGV).
            drop(document);
            drop(source_document);
            if dest_was_signed && write_mode == WriteMode::Rewritten {
                return Err(DocumentIoFailure::write(
                    "İmzalı belge artımlı (incremental) kaydedilemedi; imzaları korumak için tam yeniden yazıma geçilmedi",
                ));
            }

            let fixup = import_fixup::apply_post_import_fixup(import_fixup::ImportFixupParams {
                temp_path: temp,
                orig_dest_path: &target,
                source_path,
                dest_password: password_for_write.as_deref(),
                source_password,
                same_document,
                source_indices: &indices,
                at_index,
                orig_dest_page_count: page_count,
                replace_count,
                dest_was_signed,
                orig_object_ids_preserved: write_mode != WriteMode::Rewritten,
            })?;

            Ok((
                page_count + inserted - replace_count,
                at_index,
                sizes,
                fixup,
            ))
        },
        move |document, (expected_count, at_index, sizes, fixup)| {
            let count = u32::from(document.pages().len());
            if count != *expected_count {
                return Err(DocumentIoFailure::invariant(format!(
                    "Sayfa ekleme sayı invariant'ı bozuldu: beklenen {expected_count}, bulunan {count}"
                )));
            }
            for (offset, (width, height)) in sizes.iter().enumerate() {
                let index = (*at_index as usize + offset) as u16;
                let size = document.pages().page_size(index).map_err(|error| {
                    DocumentIoFailure::invariant(format!("Eklenen sayfa boyutu okunamadı: {error}"))
                })?;
                if (size.width().value - width).abs() > 0.01
                    || (size.height().value - height).abs() > 0.01
                {
                    return Err(DocumentIoFailure::invariant(format!(
                        "Eklenen {}. sayfanın boyutu kaynaktakiyle uyuşmuyor",
                        offset + 1
                    )));
                }
            }
            if fixup.expect_acroform {
                let info = crate::forms::read_form_info(document);
                if info.form_type == crate::forms::FormType::None {
                    return Err(DocumentIoFailure::invariant(
                        "İçe aktarılan form alanları AcroForm'a kaydedilemedi",
                    ));
                }
                if info.form_type != crate::forms::FormType::XfaFull {
                    for &page_index in &fixup.imported_form_pages {
                        let widgets =
                            crate::forms::read_page_form_fields(document, page_index).map_err(
                                |error| {
                                    DocumentIoFailure::invariant(format!(
                                        "İçe aktarılan sayfa {page_index} form alanları doğrulanamadı: {error:?}"
                                    ))
                                },
                            )?;
                        if widgets.is_empty() {
                            return Err(DocumentIoFailure::invariant(format!(
                                "İçe aktarılan sayfa {page_index} form alanları PDFium tarafından okunamadı"
                            )));
                        }
                    }
                }
            }
            for &(page_index, annot_index, expected_target_page) in &fixup.expected_link_targets {
                let page_u16 = u16::try_from(page_index).map_err(|_| {
                    DocumentIoFailure::invariant("Bağlantı doğrulama sayfa indeksi aralık dışında")
                })?;
                let page = document.pages().get(page_u16).map_err(|error| {
                    DocumentIoFailure::invariant(format!(
                        "Bağlantı doğrulama sayfası {page_index} yüklenemedi: {error}"
                    ))
                })?;
                // pdfium-render 0.8.37'nin `page.links().get()` işlevi `start_pos` olarak
                // annotation indeksi geçer; `page.annotations().get(annot_index)` doğrudan ilgili
                // Link annotation'ını verir.
                let annot = page.annotations().get(annot_index).map_err(|error| {
                    DocumentIoFailure::invariant(format!(
                        "Sayfa {page_index} annotation {annot_index} PDFium'da bulunamadı: {error}"
                    ))
                })?;
                let PdfPageAnnotation::Link(ref link_annot) = annot else {
                    return Err(DocumentIoFailure::invariant(format!(
                        "Sayfa {page_index} annotation {annot_index} Link türünde değil"
                    )));
                };
                let link = link_annot.link().map_err(|error| {
                    DocumentIoFailure::invariant(format!(
                        "Sayfa {page_index} bağlantı {annot_index} okunamadı: {error}"
                    ))
                })?;
                let actual_target = link
                    .destination()
                    .and_then(|dest| dest.page_index().ok())
                    .or_else(|| match link.action() {
                        Some(PdfAction::LocalDestination(local)) => local
                            .destination()
                            .ok()
                            .and_then(|dest| dest.page_index().ok()),
                        _ => None,
                    });
                if actual_target != Some(expected_target_page) {
                    return Err(DocumentIoFailure::invariant(format!(
                        "Sayfa {page_index} bağlantı {annot_index} hedefi {actual_target:?}, beklenen {expected_target_page}"
                    )));
                }
            }
            Ok(())
        },
    )
}

pub fn merge_pdfs(file_paths: Vec<String>, output_path: String) -> Result<(), String> {
    if file_paths.is_empty() {
        return Err(
            "DOCUMENT_IO_ERROR operation=merge_pdfs stage=preflight state=prepared: \
             Birleştirilecek PDF listesi boş"
                .to_string(),
        );
    }
    let sources = file_paths.iter().map(PathBuf::from).collect::<Vec<_>>();
    let sources_for_write = sources.clone();
    let target = PathBuf::from(output_path);
    atomic_write_pdf(
        "merge_pdfs",
        &sources,
        &target,
        move |pdfium, temp| {
            let mut documents = Vec::with_capacity(sources_for_write.len());
            let mut expected_count: u32 = 0;
            for source in &sources_for_write {
                let document = pdfium.load_pdf_from_file(source, None).map_err(|error| {
                    DocumentIoFailure::preflight(format!(
                        "{} yüklenemedi: {error}",
                        source.display()
                    ))
                })?;
                ensure_unprotected(&document)?;
                expected_count = expected_count
                    .checked_add(document.pages().len() as u32)
                    .ok_or_else(|| {
                        DocumentIoFailure::preflight(
                            "Birleştirme sayfa sayısı desteklenen aralığı aşıyor",
                        )
                    })?;
                documents.push(document);
            }
            if expected_count == 0 || expected_count > u16::MAX as u32 {
                return Err(DocumentIoFailure::preflight(format!(
                    "Birleştirme çıktı sayfa sayısı geçersiz: {expected_count}"
                )));
            }
            let mut output = pdfium.create_new_pdf().map_err(|error| {
                DocumentIoFailure::write(format!("Yeni PDF oluşturulamadı: {error}"))
            })?;
            for document in &documents {
                output.pages_mut().append(document).map_err(|error| {
                    DocumentIoFailure::write(format!("PDF birleştirilemedi: {error}"))
                })?;
            }
            output.save_to_file(temp).map_err(|error| {
                DocumentIoFailure::write(format!("Temp PDF kaydedilemedi: {error}"))
            })?;
            Ok(expected_count as u16)
        },
        |document, expected_count| {
            if document.pages().len() != *expected_count {
                return Err(DocumentIoFailure::invariant(format!(
                    "Merge sayfa sayısı invariant'ı bozuldu: beklenen {expected_count}, bulunan {}",
                    document.pages().len()
                )));
            }
            Ok(())
        },
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_only_encrypted_input_reorders_incrementally_and_preserves_encryption() {
        let input = crate::lopdf_compat::owner_only_encrypted_pdf(2);
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("out.pdf");
        reorder_incrementally(input.clone(), &[1, 0], 2, &output, None).unwrap();
        let saved = fs::read(&output).unwrap();
        assert!(
            saved.starts_with(&input),
            "incremental prefix must be preserved"
        );
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let expected_rev =
                crate::pdf_permissions::read_mem_document_security(pdfium.bindings(), &input, None)
                    .unwrap()
                    .0;
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &output,
                None,
                expected_rev,
            )?;
            let doc = pdfium
                .load_pdf_from_file(&output, None)
                .map_err(|e| e.to_string())?;
            assert_eq!(doc.pages().len(), 2);
            Ok(())
        })
        .unwrap();
    }
    use std::fs;
    use std::path::Path;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("pdf")
            .join(name)
    }

    fn copied_fixture(name: &str, directory: &Path) -> PathBuf {
        let target = directory.join(name);
        fs::copy(fixture(name), &target).unwrap();
        target
    }

    /// Peak-memory harness for one production mutation on a large file, not a regular test.
    /// Run one file per process and read "peak memory footprint" from `/usr/bin/time -l`:
    /// `MEASURE_PDF=<file> MEASURE_OP=rotate|reorder /usr/bin/time -l cargo test --release
    /// --config 'profile.release.panic="unwind"' --lib -- --ignored --exact
    /// manipulation::tests::measure_mutation_memory`.
    #[test]
    #[ignore]
    fn measure_mutation_memory() {
        let source = PathBuf::from(std::env::var("MEASURE_PDF").expect("MEASURE_PDF"));
        let operation = std::env::var("MEASURE_OP").unwrap_or_else(|_| "rotate".into());
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("working.pdf");
        fs::copy(&source, &path).unwrap();
        let before = fs::metadata(&path).unwrap().len();
        let started = std::time::Instant::now();
        let path_string = path.to_string_lossy().to_string();
        match operation.as_str() {
            "rotate" => rotate_page_report(path_string, 0, 90, None).map(|_| ()),
            "reorder" => {
                let pages = {
                    let pdfium = crate::pdf_engine::get_pdfium().unwrap();
                    let document = pdfium.load_pdf_from_file(&path, None).unwrap();
                    document.pages().len() as u32
                };
                let mut order: Vec<u32> = (0..pages).collect();
                order.swap(0, 1);
                reorder_pdf_to_target_report(
                    path_string.clone(),
                    order,
                    path_string,
                    None,
                    ReorderMode::FullPermutation,
                )
                .map(|_| ())
            }
            other => panic!("unknown MEASURE_OP {other}"),
        }
        .unwrap();
        let after = fs::metadata(&path).unwrap().len();
        eprintln!(
            "MEASURE op={operation} input={before} growth={} elapsed_ms={}",
            after - before,
            started.elapsed().as_millis()
        );
    }

    fn rotate_page_with_password(
        file_path: String,
        page_index: u32,
        degrees: i32,
        password: Option<String>,
    ) -> Result<(), String> {
        rotate_page_report(file_path, page_index, degrees, password)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn delete_pages_with_password(
        file_path: String,
        page_indices: Vec<u32>,
        password: Option<String>,
    ) -> Result<(), String> {
        delete_pages_report(file_path, page_indices, password)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn insert_blank_page_with_password(
        file_path: String,
        at_index: u32,
        width: f32,
        height: f32,
        password: Option<String>,
    ) -> Result<(), String> {
        insert_blank_page_report(file_path, at_index, width, height, password)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn assert_page_sizes(path: &Path, expected: &[(f32, f32)]) {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            assert_eq!(document.pages().len() as usize, expected.len());
            for (index, (width, height)) in expected.iter().enumerate() {
                let size = document
                    .pages()
                    .page_size(index as u16)
                    .map_err(|error| error.to_string())?;
                assert!((size.width().value - width).abs() <= 0.01);
                assert!((size.height().value - height).abs() <= 0.01);
            }
            Ok(())
        })
        .unwrap();
    }

    fn assert_reordered_pages(source: &Path, output: &Path, order: &[usize]) {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let source_document = pdfium
                .load_pdf_from_file(source, None)
                .map_err(|error| error.to_string())?;
            let output_document = pdfium
                .load_pdf_from_file(output, None)
                .map_err(|error| error.to_string())?;
            let source_pages = page_snapshots(&source_document).map_err(|error| error.detail)?;
            let expected = order
                .iter()
                .map(|index| source_pages[*index].clone())
                .collect::<Vec<_>>();
            validate_page_snapshots(&output_document, &expected).map_err(|error| error.detail)
        })
        .unwrap();
    }

    #[test]
    fn document_io_rotate_page_commits_valid_pdf() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_fixture("minimal.pdf", directory.path());
        let original = fs::read(&path).unwrap();
        let error =
            rotate_page_with_password(path.to_string_lossy().to_string(), 0, 45, None).unwrap_err();
        assert!(error.contains("90 derecenin katı"));
        assert_eq!(fs::read(&path).unwrap(), original);

        rotate_page_with_password(path.to_string_lossy().to_string(), 0, 90, None).unwrap();

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let document = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|error| error.to_string())?;
            let rotation = document
                .pages()
                .get(0)
                .map_err(|error| error.to_string())?
                .rotation()
                .map_err(|error| error.to_string())?;
            assert_eq!(format!("{rotation:?}"), "Degrees90");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn document_io_rotate_page_is_relative_to_current_rotation() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_fixture("minimal.pdf", directory.path());
        let file_path = path.to_string_lossy().to_string();
        let page_rotation = || {
            crate::pdf_engine::with_pdfium(|pdfium| -> Result<String, String> {
                let document = pdfium
                    .load_pdf_from_file(&path, None)
                    .map_err(|error| error.to_string())?;
                let rotation = document
                    .pages()
                    .get(0)
                    .map_err(|error| error.to_string())?
                    .rotation()
                    .map_err(|error| error.to_string())?;
                Ok(format!("{rotation:?}"))
            })
            .unwrap()
        };

        rotate_page_with_password(file_path.clone(), 0, 90, None).unwrap();
        rotate_page_with_password(file_path.clone(), 0, 90, None).unwrap();
        assert_eq!(page_rotation(), "Degrees180");
        rotate_page_with_password(file_path.clone(), 0, -90, None).unwrap();
        assert_eq!(page_rotation(), "Degrees90");
        rotate_page_with_password(file_path.clone(), 0, -180, None).unwrap();
        assert_eq!(page_rotation(), "Degrees270");
        rotate_page_with_password(file_path, 0, 90, None).unwrap();
        assert_eq!(page_rotation(), "None");
    }

    #[derive(Clone, Copy)]
    enum TestEncKind {
        Rc4_128,
        Aes128,
        Aes256,
    }

    fn encrypt_fixture_bytes(
        base_bytes: &[u8],
        kind: TestEncKind,
        owner_pw: &str,
        user_pw: &str,
        permissions: lopdf::Permissions,
    ) -> (Vec<u8>, i32) {
        use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
        use lopdf::{Document, EncryptionState, EncryptionVersion, Object};
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let mut doc = Document::load_mem(base_bytes).unwrap();
        if !doc.trailer.has(b"ID") {
            doc.trailer.set(
                "ID",
                Object::Array(vec![
                    Object::string_literal("manip-enc-test-id"),
                    Object::string_literal("manip-enc-test-id"),
                ]),
            );
        }
        let key = [0x42u8; 32];
        let (version, expected_rev) = match kind {
            TestEncKind::Rc4_128 => (
                EncryptionVersion::V2 {
                    document: &doc,
                    owner_password: owner_pw,
                    user_password: user_pw,
                    key_length: 128,
                    permissions,
                },
                3,
            ),
            TestEncKind::Aes128 => (
                EncryptionVersion::V4 {
                    document: &doc,
                    encrypt_metadata: true,
                    crypt_filters: BTreeMap::from([(
                        b"StdCF".to_vec(),
                        Arc::new(Aes128CryptFilter) as Arc<dyn CryptFilter>,
                    )]),
                    stream_filter: b"StdCF".to_vec(),
                    string_filter: b"StdCF".to_vec(),
                    owner_password: owner_pw,
                    user_password: user_pw,
                    permissions,
                },
                4,
            ),
            TestEncKind::Aes256 => (
                EncryptionVersion::V5 {
                    encrypt_metadata: true,
                    crypt_filters: BTreeMap::from([(
                        b"StdCF".to_vec(),
                        Arc::new(Aes256CryptFilter) as Arc<dyn CryptFilter>,
                    )]),
                    file_encryption_key: &key,
                    stream_filter: b"StdCF".to_vec(),
                    string_filter: b"StdCF".to_vec(),
                    owner_password: owner_pw,
                    user_password: user_pw,
                    permissions,
                },
                6,
            ),
        };
        let state = EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        (out, expected_rev)
    }

    #[test]
    fn document_io_encrypted_mutations_enforce_permissions_and_preserve_encryption() {
        let base_bytes = fs::read(fixture("three-distinct-pages.pdf")).unwrap();
        let cases = [
            (TestEncKind::Rc4_128, "rc4-owner", "rc4-user"),
            (TestEncKind::Aes128, "aes128-owner", "aes128-user"),
            (TestEncKind::Aes256, "Sahip-ığüöç", "Şifre-ığüöç"),
        ];

        for (kind, owner_pw, user_pw) in cases {
            let directory = tempfile::tempdir().unwrap();

            // 1. Restricted permissions (PRINTABLE only -> Assemble denied): refused unchanged.
            let (restricted_bytes, expected_rev) = encrypt_fixture_bytes(
                &base_bytes,
                kind,
                owner_pw,
                user_pw,
                lopdf::Permissions::PRINTABLE,
            );
            let restricted_path = directory.path().join("restricted.pdf");
            fs::write(&restricted_path, &restricted_bytes).unwrap();
            let restricted_str = restricted_path.to_string_lossy().to_string();

            // Wrong password refused unchanged.
            let wrong_err =
                rotate_page_with_password(restricted_str.clone(), 0, 90, Some("wrong".into()))
                    .unwrap_err();
            assert!(!wrong_err.is_empty());
            assert_eq!(fs::read(&restricted_path).unwrap(), restricted_bytes);

            // Missing Assemble permission refused unchanged for rotate, delete, insert, reorder, import.
            for err in [
                rotate_page_with_password(restricted_str.clone(), 0, 90, Some(user_pw.into()))
                    .unwrap_err(),
                delete_pages_with_password(restricted_str.clone(), vec![1], Some(user_pw.into()))
                    .unwrap_err(),
                insert_blank_page_with_password(
                    restricted_str.clone(),
                    1,
                    200.0,
                    300.0,
                    Some(user_pw.into()),
                )
                .unwrap_err(),
                reorder_pdf_to_target(
                    restricted_str.clone(),
                    vec![2, 0, 1],
                    restricted_str.clone(),
                    Some(user_pw.into()),
                    ReorderMode::FullPermutation,
                )
                .unwrap_err(),
                import_pages_report(
                    restricted_str.clone(),
                    None,
                    vec![0],
                    1,
                    0,
                    Some(user_pw.into()),
                )
                .unwrap_err()
                .to_string(),
            ] {
                assert!(
                    err.contains("güvenlik izinleri"),
                    "expected permission error, got: {err}"
                );
                assert_eq!(fs::read(&restricted_path).unwrap(), restricted_bytes);
            }

            // 2. Permitted (ASSEMBLABLE only, without MODIFIABLE): rotate, insert, duplicate,
            //    reorder, and delete all succeed and preserve encryption revision & both passwords.
            let (permitted_bytes, _) = encrypt_fixture_bytes(
                &base_bytes,
                kind,
                owner_pw,
                user_pw,
                lopdf::Permissions::ASSEMBLABLE,
            );
            let permitted_path = directory.path().join("permitted.pdf");
            fs::write(&permitted_path, &permitted_bytes).unwrap();
            let permitted_str = permitted_path.to_string_lossy().to_string();

            // ExtractPages (OrderedSubset) MUST stay fail-closed even with owner password!
            let extract_out = directory.path().join("extract.pdf");
            let extract_err = reorder_pdf_to_target(
                permitted_str.clone(),
                vec![0, 2],
                extract_out.to_string_lossy().to_string(),
                Some(owner_pw.into()),
                ReorderMode::OrderedSubset,
            )
            .unwrap_err();
            assert!(
                extract_err.contains("sayfa ayıklama desteklenmiyor"),
                "{extract_err}"
            );
            assert!(
                !extract_out.exists(),
                "ExtractPages must not write decrypted output"
            );

            // Rotate
            rotate_page_with_password(permitted_str.clone(), 0, 90, Some(user_pw.into())).unwrap();
            // Insert blank page
            insert_blank_page_with_password(
                permitted_str.clone(),
                1,
                250.0,
                350.0,
                Some(user_pw.into()),
            )
            .unwrap();
            // Same-document duplicate via import_pages_report
            import_pages_report(
                permitted_str.clone(),
                None,
                vec![0],
                2,
                0,
                Some(user_pw.into()),
            )
            .unwrap();
            // Reorder (5 pages now)
            reorder_pdf_to_target(
                permitted_str.clone(),
                vec![4, 3, 2, 1, 0],
                permitted_str.clone(),
                Some(user_pw.into()),
                ReorderMode::FullPermutation,
            )
            .unwrap();
            // Delete one page (4 pages left)
            delete_pages_with_password(permitted_str.clone(), vec![0], Some(user_pw.into()))
                .unwrap();

            crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &permitted_path,
                    Some(user_pw),
                    expected_rev,
                )?;
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &permitted_path,
                    Some(owner_pw),
                    expected_rev,
                )?;
                assert!(
                    pdfium.load_pdf_from_file(&permitted_path, None).is_err(),
                    "output must still require password (rev={expected_rev})"
                );
                let doc = pdfium
                    .load_pdf_from_file(&permitted_path, Some(user_pw))
                    .map_err(|e| e.to_string())?;
                assert_eq!(doc.pages().len(), 4);
                Ok(())
            })
            .unwrap();
        }
    }

    #[test]
    fn import_pages_on_encrypted_form_pdf_runs_encrypted_fixup_and_preserves_encryption() {
        let dir = tempfile::tempdir().unwrap();
        let plain_form = dir.path().join("plain-form.pdf");
        crate::forms::test_support::standard_fixture(&plain_form);
        let plain_bytes = fs::read(&plain_form).unwrap();

        let (enc_bytes, expected_rev) = encrypt_fixture_bytes(
            &plain_bytes,
            TestEncKind::Aes256,
            "Sahip-Import",
            "Parola-Import-ğş",
            lopdf::Permissions::ASSEMBLABLE,
        );
        let enc_path = dir.path().join("encrypted-form.pdf");
        fs::write(&enc_path, &enc_bytes).unwrap();

        // Duplicate page 0 within the encrypted AcroForm document -> exercises both PDFium
        // `FPDF_ImportPagesByIndex` and `import_fixup::apply_post_import_fixup` encrypted incremental save!
        import_pages_report(
            enc_path.to_string_lossy().into_owned(),
            None,
            vec![0],
            1,
            0,
            Some("Parola-Import-ğş".into()),
        )
        .unwrap();

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &enc_path,
                Some("Parola-Import-ğş"),
                expected_rev,
            )?;
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &enc_path,
                Some("Sahip-Import"),
                expected_rev,
            )?;
            assert!(pdfium.load_pdf_from_file(&enc_path, None).is_err());
            let doc = pdfium
                .load_pdf_from_file(&enc_path, Some("Parola-Import-ğş"))
                .map_err(|e| e.to_string())?;
            assert_eq!(doc.pages().len(), 2);
            let p0_widgets =
                crate::forms::read_page_form_fields(&doc, 0).map_err(|e| format!("{e:?}"))?;
            let p1_widgets =
                crate::forms::read_page_form_fields(&doc, 1).map_err(|e| format!("{e:?}"))?;
            assert!(!p0_widgets.is_empty());
            assert!(!p1_widgets.is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn document_io_delete_pages_preflights_and_preserves_invalid_source() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_fixture("three-distinct-pages.pdf", directory.path());
        let original = fs::read(&path).unwrap();

        let error =
            delete_pages_with_password(path.to_string_lossy().to_string(), vec![1, 1], None)
                .unwrap_err();
        assert!(error.contains("Tekrarlanan"));
        assert_eq!(fs::read(&path).unwrap(), original);

        let error = delete_pages_with_password(path.to_string_lossy().to_string(), vec![99], None)
            .unwrap_err();
        assert!(error.contains("aralık dışında"));
        assert_eq!(fs::read(&path).unwrap(), original);

        delete_pages_with_password(path.to_string_lossy().to_string(), vec![1], None).unwrap();
        assert_page_sizes(&path, &[(300.0, 400.0), (500.0, 600.0)]);
    }

    #[test]
    fn document_io_reorder_modes_preserve_full_and_subset_contracts() {
        let directory = tempfile::tempdir().unwrap();
        let source = copied_fixture("reorder-rich.pdf", directory.path());
        let subset = directory.path().join("subset.pdf");
        let original = fs::read(&source).unwrap();

        for (invalid_order, expected_error) in [
            (vec![2, 0], "tam permütasyon"),
            (vec![2, 2, 0], "Tekrarlanan"),
            (vec![0, 1, 99], "aralık dışında"),
            (vec![], "boş bırakılamaz"),
        ] {
            let error = reorder_pdf_to_target(
                source.to_string_lossy().to_string(),
                invalid_order,
                source.to_string_lossy().to_string(),
                None,
                ReorderMode::FullPermutation,
            )
            .unwrap_err();
            assert!(error.contains(expected_error), "{error}");
            assert_eq!(fs::read(&source).unwrap(), original);
        }

        reorder_pdf_to_target(
            source.to_string_lossy().to_string(),
            vec![2, 0],
            subset.to_string_lossy().to_string(),
            None,
            ReorderMode::OrderedSubset,
        )
        .unwrap();
        assert_reordered_pages(&source, &subset, &[2, 0]);

        let before_full_reorder = directory.path().join("before-full-reorder.pdf");
        fs::copy(&source, &before_full_reorder).unwrap();
        reorder_pdf_to_target(
            source.to_string_lossy().to_string(),
            vec![2, 0, 1],
            source.to_string_lossy().to_string(),
            None,
            ReorderMode::FullPermutation,
        )
        .unwrap();
        assert_reordered_pages(&before_full_reorder, &source, &[2, 0, 1]);
    }

    fn document_features(path: &Path) -> (bool, bool, bool, i32) {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            let raw = pdfium
                .bindings()
                .FPDF_LoadDocument(path.to_str().unwrap(), None);
            let named = pdfium.bindings().FPDF_CountNamedDests(raw);
            pdfium.bindings().FPDF_CloseDocument(raw);
            Ok((
                !document.metadata().is_empty(),
                document.bookmarks().root().is_some(),
                document.form().is_some(),
                named as i32,
            ))
        })
        .unwrap()
    }

    #[test]
    fn document_io_reorder_keeps_document_features_and_extract_still_rejects_them() {
        for fixture_name in [
            "reorder-with-metadata.pdf",
            "reorder-with-outline.pdf",
            "reorder-with-named-destination.pdf",
            "reorder-with-form.pdf",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let source = copied_fixture(fixture_name, directory.path());
            let original = fs::read(&source).unwrap();
            let before = document_features(&source);

            // Ayıklama yeni bir belgedir; PDFium sayfa kopyası bu yapıları korumaz.
            let subset = directory.path().join("subset.pdf");
            let error = reorder_pdf_to_target(
                source.to_string_lossy().to_string(),
                vec![2, 0],
                subset.to_string_lossy().to_string(),
                None,
                ReorderMode::OrderedSubset,
            )
            .unwrap_err();
            assert!(
                error.contains("güvenli biçimde koruyamıyor"),
                "{fixture_name}: {error}"
            );

            let before_reorder = directory.path().join("before.pdf");
            fs::copy(&source, &before_reorder).unwrap();
            reorder_pdf_to_target(
                source.to_string_lossy().to_string(),
                vec![2, 0, 1],
                source.to_string_lossy().to_string(),
                None,
                ReorderMode::FullPermutation,
            )
            .unwrap();
            assert!(
                fs::read(&source).unwrap().starts_with(&original),
                "{fixture_name}: reorder rewrote the original bytes"
            );
            assert_reordered_pages(&before_reorder, &source, &[2, 0, 1]);
            assert_eq!(document_features(&source), before, "{fixture_name}");
        }
    }

    fn signed_three_pages(path: &Path) {
        use lopdf::{dictionary, Object, StringFormat};
        let mut document = lopdf::Document::load(fixture("three-distinct-pages.pdf")).unwrap();
        let page = *document.get_pages().get(&1).unwrap();
        let signature = document.add_object(dictionary! {
            "Type" => "Sig", "Filter" => "Adobe.PPKLite", "SubFilter" => "adbe.pkcs7.detached",
            "ByteRange" => vec![0.into(), 100.into(), 200.into(), 300.into()],
            "Contents" => Object::String(vec![0x30, 0x82, 0x01, 0x00, 0xAB, 0xCD], StringFormat::Hexadecimal),
        });
        let field = document.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig",
            "T" => Object::string_literal("signature"), "V" => signature, "F" => 132,
            "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()], "P" => page,
        });
        document
            .get_object_mut(page)
            .and_then(Object::as_dict_mut)
            .unwrap()
            .set("Annots", vec![Object::Reference(field)]);
        let catalog = document
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
            .unwrap();
        document
            .get_object_mut(catalog)
            .and_then(Object::as_dict_mut)
            .unwrap()
            .set(
                "AcroForm",
                dictionary! { "Fields" => vec![Object::Reference(field)], "SigFlags" => 3 },
            );
        document.save(path).unwrap();
    }

    #[test]
    fn document_io_reorder_of_a_signed_document_keeps_the_signed_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("signed.pdf");
        signed_three_pages(&source);
        let original = fs::read(&source).unwrap();
        let before_signatures = signature_bytes(&source);
        assert_eq!(before_signatures.len(), 1);
        let before = directory.path().join("before.pdf");
        fs::copy(&source, &before).unwrap();

        reorder_pdf_to_target(
            source.to_string_lossy().to_string(),
            vec![1, 2, 0],
            source.to_string_lossy().to_string(),
            None,
            ReorderMode::FullPermutation,
        )
        .unwrap();

        assert!(
            fs::read(&source).unwrap().starts_with(&original),
            "signed bytes were rewritten"
        );
        assert_eq!(signature_bytes(&source), before_signatures);
        assert_reordered_pages(&before, &source, &[1, 2, 0]);
    }

    /// Kök (MediaBox 600x800, Rotate 90, Resources/F1) → ara düğüm (MediaBox 300x400) →
    /// [P1, P2 (Rotate 0)]; P3 doğrudan kökte, kendi MediaBox'ıyla.
    fn nested_page_tree(path: &Path) {
        use lopdf::{dictionary, Object, Stream};
        let mut document = lopdf::Document::with_version("1.7");
        let root = document.new_object_id();
        let middle = document.new_object_id();
        let font = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica"
        });
        let mut page = |parent: lopdf::ObjectId, label: &str, extra: lopdf::Dictionary| {
            let content = document.add_object(Stream::new(
                dictionary! {},
                format!("BT /F1 24 Tf 40 40 Td ({label}) Tj ET").into_bytes(),
            ));
            let mut dictionary = dictionary! {
                "Type" => "Page", "Parent" => parent, "Contents" => content
            };
            for (key, value) in extra.iter() {
                dictionary.set(key.clone(), value.clone());
            }
            document.add_object(dictionary)
        };
        let p1 = page(middle, "NESTED-P1", dictionary! {});
        let p2 = page(middle, "NESTED-P2", dictionary! { "Rotate" => 0 });
        let p3 = page(
            root,
            "NESTED-P3",
            dictionary! { "MediaBox" => vec![0.into(), 0.into(), 500.into(), 500.into()] },
        );
        document.objects.insert(
            middle,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Parent" => root, "Count" => 2,
                "Kids" => vec![p1.into(), p2.into()],
                "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
            }),
        );
        document.objects.insert(
            root,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Count" => 3, "Kids" => vec![middle.into(), p3.into()],
                "MediaBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Rotate" => 90,
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
            }),
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
        document.trailer.set("Root", catalog);
        document.save(path).unwrap();
    }

    #[test]
    fn document_io_reorder_flattens_a_nested_page_tree_and_keeps_inherited_attributes() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("nested.pdf");
        nested_page_tree(&source);
        let original = fs::read(&source).unwrap();
        let before = directory.path().join("before.pdf");
        fs::copy(&source, &before).unwrap();

        reorder_pdf_to_target(
            source.to_string_lossy().to_string(),
            vec![2, 1, 0],
            source.to_string_lossy().to_string(),
            None,
            ReorderMode::FullPermutation,
        )
        .unwrap();

        assert!(fs::read(&source).unwrap().starts_with(&original));
        // Metin (miras Resources), boyut (miras MediaBox) ve dönüş (miras + override) korunur.
        assert_reordered_pages(&before, &source, &[2, 1, 0]);
    }

    /// Three pages of distinct sizes whose page dictionaries live in an object stream.
    fn pages_in_object_stream(path: &Path) {
        use lopdf::{dictionary, Object, Stream};
        let mut document = lopdf::Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let kids = [(300, 400), (400, 500), (500, 600)]
            .into_iter()
            .map(|(width, height)| {
                let content = document.add_object(Stream::new(dictionary! {}, Vec::new()));
                Object::Reference(document.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), width.into(), height.into()],
                    "Contents" => content,
                }))
            })
            .collect::<Vec<_>>();
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 3 }),
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document
            .save_with_options(
                &mut bytes,
                lopdf::SaveOptions::builder()
                    .use_object_streams(true)
                    .build(),
            )
            .unwrap();
        assert!(bytes.windows(6).any(|window| window == b"ObjStm"));
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn document_io_reorder_appends_when_page_dictionaries_are_in_an_object_stream() {
        // The reorder loads lopdf with a filter; object-stream members take the filter's
        // returned object, so a wrong return value would lose the pages and force a rewrite.
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("object-stream.pdf");
        pages_in_object_stream(&source);
        let original = fs::read(&source).unwrap();

        reorder_pdf_to_target(
            source.to_string_lossy().to_string(),
            vec![2, 0, 1],
            source.to_string_lossy().to_string(),
            None,
            ReorderMode::FullPermutation,
        )
        .unwrap();

        assert!(fs::read(&source).unwrap().starts_with(&original));
        assert_page_sizes(&source, &[(500.0, 600.0), (300.0, 400.0), (400.0, 500.0)]);
    }

    fn shifted_startxref(path: &Path) {
        let bytes = fs::read(path).unwrap();
        let keyword = bytes
            .windows(b"startxref".len())
            .rposition(|window| window == b"startxref")
            .unwrap();
        let (offset, _) = last_xref_section(&bytes);
        let mut shifted = bytes[..keyword].to_vec();
        shifted.extend_from_slice(format!("startxref\n{}\n%%EOF\n", offset + 7).as_bytes());
        fs::write(path, shifted).unwrap();
    }

    #[test]
    fn document_io_reorder_falls_back_to_a_rewrite_only_for_unsigned_documents() {
        let directory = tempfile::tempdir().unwrap();
        let unsigned = copied_fixture("three-distinct-pages.pdf", directory.path());
        shifted_startxref(&unsigned);
        let original = fs::read(&unsigned).unwrap();
        reorder_pdf_to_target(
            unsigned.to_string_lossy().to_string(),
            vec![2, 0, 1],
            unsigned.to_string_lossy().to_string(),
            None,
            ReorderMode::FullPermutation,
        )
        .unwrap();
        assert!(
            !fs::read(&unsigned).unwrap().starts_with(&original),
            "expected a rewrite"
        );
        assert_page_sizes(&unsigned, &[(500.0, 600.0), (300.0, 400.0), (400.0, 500.0)]);

        let signed = directory.path().join("signed.pdf");
        signed_three_pages(&signed);
        shifted_startxref(&signed);
        let original = fs::read(&signed).unwrap();
        let error = reorder_pdf_to_target(
            signed.to_string_lossy().to_string(),
            vec![2, 0, 1],
            signed.to_string_lossy().to_string(),
            None,
            ReorderMode::FullPermutation,
        )
        .unwrap_err();
        assert!(error.contains("imzaları korumak"), "{error}");
        assert_eq!(fs::read(&signed).unwrap(), original);
    }

    #[test]
    fn document_io_insert_blank_page_validates_media_box() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_fixture("minimal.pdf", directory.path());
        insert_blank_page_with_password(path.to_string_lossy().to_string(), 1, 200.0, 300.0, None)
            .unwrap();
        assert_page_sizes(&path, &[(612.0, 792.0), (200.0, 300.0)]);
    }

    fn import_pages(
        path: &Path,
        source: Option<&Path>,
        source_pages: Vec<u32>,
        at_index: u32,
        replace_count: u32,
    ) -> Result<(), String> {
        import_pages_report(
            path.to_string_lossy().to_string(),
            source.map(Path::to_path_buf),
            source_pages,
            at_index,
            replace_count,
            None,
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    /// `output`'un sayfaları sırasıyla `expected`'daki (belge, sayfa) sayfalarıyla aynı mı.
    fn assert_page_sequence(output: &Path, expected: &[(&Path, usize)]) {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let mut wanted = Vec::new();
            for (path, index) in expected {
                let document = pdfium
                    .load_pdf_from_file(*path, None)
                    .map_err(|error| error.to_string())?;
                wanted
                    .push(page_snapshots(&document).map_err(|error| error.detail)?[*index].clone());
            }
            let output_document = pdfium
                .load_pdf_from_file(output, None)
                .map_err(|error| error.to_string())?;
            validate_page_snapshots(&output_document, &wanted).map_err(|error| error.detail)
        })
        .unwrap();
    }

    #[test]
    fn import_pages_duplicates_pages_of_the_same_document() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_fixture("three-distinct-pages.pdf", directory.path());
        let original = directory.path().join("original.pdf");
        fs::copy(&path, &original).unwrap();
        import_pages(&path, None, vec![0, 2], 1, 0).unwrap();
        let o = original.as_path();
        assert_page_sequence(&path, &[(o, 0), (o, 0), (o, 2), (o, 1), (o, 2)]);
        // Appended incrementally: the original bytes are still the file's prefix.
        assert!(fs::read(&path)
            .unwrap()
            .starts_with(&fs::read(&original).unwrap()));
    }

    #[test]
    fn import_pages_inserts_all_pages_of_another_pdf() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_fixture("minimal.pdf", directory.path());
        let original = directory.path().join("original.pdf");
        fs::copy(&path, &original).unwrap();
        let other = fixture("three-distinct-pages.pdf");
        import_pages(&path, Some(&other), vec![], 0, 0).unwrap();
        let (o, t) = (original.as_path(), other.as_path());
        assert_page_sequence(&path, &[(t, 0), (t, 1), (t, 2), (o, 0)]);
    }

    #[test]
    fn import_pages_replaces_a_run_of_pages() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_fixture("three-distinct-pages.pdf", directory.path());
        let original = directory.path().join("original.pdf");
        fs::copy(&path, &original).unwrap();
        let other = fixture("minimal.pdf");
        // Pages 2–3 become the single page of minimal.pdf.
        import_pages(&path, Some(&other), vec![0], 1, 2).unwrap();
        assert_page_sequence(&path, &[(original.as_path(), 0), (other.as_path(), 0)]);
    }

    #[test]
    fn import_pages_rejects_out_of_range_requests_without_writing() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_fixture("minimal.pdf", directory.path());
        let before = fs::read(&path).unwrap();
        let other = fixture("three-distinct-pages.pdf");
        for (pages, at, replace) in [(vec![3], 0, 0), (vec![0], 2, 0), (vec![0], 0, 2)] {
            let error = import_pages(&path, Some(&other), pages, at, replace).unwrap_err();
            assert!(error.contains("aralık dışında"), "{error}");
        }
        assert!(
            import_pages(&path, Some(&fixture("encrypted.pdf")), vec![], 0, 0)
                .unwrap_err()
                .contains("Kaynak PDF açılamadı")
        );
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    fn copied_from(relative: &str, directory: &Path) -> PathBuf {
        let target = directory.join(Path::new(relative).file_name().unwrap());
        fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(relative),
            &target,
        )
        .unwrap();
        target
    }

    fn signature_bytes(path: &Path) -> Vec<Vec<u8>> {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            Ok(document
                .signatures()
                .iter()
                .map(|signature| signature.bytes())
                .collect())
        })
        .unwrap()
    }

    fn last_xref_section(bytes: &[u8]) -> (usize, String) {
        let keyword = bytes
            .windows(b"startxref".len())
            .rposition(|window| window == b"startxref")
            .unwrap();
        let offset: usize = String::from_utf8_lossy(&bytes[keyword + 9..])
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap();
        (
            offset,
            String::from_utf8_lossy(&bytes[offset..keyword]).into_owned(),
        )
    }

    type Mutation = fn(String) -> Result<(), String>;

    const PAGE_MUTATIONS: [(&str, Mutation); 3] = [
        ("rotate", |path| {
            rotate_page_with_password(path, 0, 90, None)
        }),
        ("delete", |path| {
            delete_pages_with_password(path, vec![1], None)
        }),
        ("insert", |path| {
            insert_blank_page_with_password(path, 0, 200.0, 300.0, None)
        }),
    ];

    #[test]
    fn document_io_page_mutations_append_an_incremental_update() {
        for (name, mutate) in PAGE_MUTATIONS {
            let directory = tempfile::tempdir().unwrap();
            let path = copied_fixture("three-distinct-pages.pdf", directory.path());
            let original = fs::read(&path).unwrap();
            mutate(path.to_string_lossy().to_string()).unwrap();
            let saved = fs::read(&path).unwrap();
            assert!(saved.len() > original.len(), "{name}");
            assert!(
                saved.starts_with(&original),
                "{name}: original bytes were rewritten"
            );
        }
    }

    #[test]
    fn document_io_page_mutations_keep_signed_bytes_and_signatures() {
        // signature.pdf tek sayfalıdır; silme tüm sayfaları sileceği için burada denenmez.
        for (name, mutate) in PAGE_MUTATIONS
            .into_iter()
            .filter(|(name, _)| *name != "delete")
        {
            let directory = tempfile::tempdir().unwrap();
            let path = copied_from("sanitization/signature.pdf", directory.path());
            let original = fs::read(&path).unwrap();
            let before = signature_bytes(&path);
            assert_eq!(before.len(), 1);
            mutate(path.to_string_lossy().to_string()).unwrap();
            assert!(
                fs::read(&path).unwrap().starts_with(&original),
                "{name}: signed bytes were rewritten"
            );
            assert_eq!(signature_bytes(&path), before, "{name}");
        }
    }

    #[test]
    fn document_io_rotate_of_an_xref_stream_pdf_writes_a_well_formed_xref_stream() {
        let directory = tempfile::tempdir().unwrap();
        let path = copied_from("sanitization/object-xref-stream.pdf", directory.path());
        let original = fs::read(&path).unwrap();
        rotate_page_with_password(path.to_string_lossy().to_string(), 0, 90, None).unwrap();
        let saved = fs::read(&path).unwrap();
        assert!(saved.starts_with(&original));
        let (offset, section) = last_xref_section(&saved);
        assert!(offset >= original.len());
        assert!(section.contains("/Type/XRef"), "{section}");
        assert!(section.trim_end().ends_with("endobj"), "{section}");
    }

    #[test]
    fn document_io_merge_validates_total_page_count() {
        let directory = tempfile::tempdir().unwrap();
        let first = copied_fixture("minimal.pdf", directory.path());
        let second_source = fixture("three-distinct-pages.pdf");
        let output = directory.path().join("merged.pdf");
        merge_pdfs(
            vec![
                first.to_string_lossy().to_string(),
                second_source.to_string_lossy().to_string(),
            ],
            output.to_string_lossy().to_string(),
        )
        .unwrap();
        assert_page_sizes(
            &output,
            &[
                (612.0, 792.0),
                (300.0, 400.0),
                (400.0, 500.0),
                (500.0, 600.0),
            ],
        );
    }

    #[test]
    fn incremental_reorder_rejects_oversized_input_before_allocating() {
        let directory = tempfile::tempdir().unwrap();
        let oversized = directory.path().join("huge.pdf");
        let file = std::fs::File::create(&oversized).unwrap();
        file.set_len(MAX_INCREMENTAL_REORDER_BYTES as u64 + 1)
            .unwrap();
        drop(file);
        let err =
            read_bounded_reorder_input(&oversized, MAX_INCREMENTAL_REORDER_BYTES).unwrap_err();
        assert!(err.contains("256 MiB"), "{err}");
    }

    #[test]
    fn combine_rotation_degrees_avoids_i32_overflow_for_extreme_multiples_of_90() {
        // Largest multiple of 90 <= i32::MAX (2_147_483_610 == 90 mod 360);
        // adding 3 * 90 without reducing mod 360 first would overflow i32.
        let near_max_multiple = (i32::MAX / 90) * 90;
        assert_eq!(near_max_multiple % 90, 0);
        assert_eq!(near_max_multiple.rem_euclid(360), 90);
        assert!(3_i32
            .checked_mul(90)
            .unwrap()
            .checked_add(near_max_multiple)
            .is_none());
        assert_eq!(
            combine_rotation_degrees(3, near_max_multiple).unwrap(),
            PdfPageRenderRotation::None
        );
        assert_eq!(
            combine_rotation_degrees(2, near_max_multiple).unwrap(),
            PdfPageRenderRotation::Degrees270
        );

        let near_min_multiple = (i32::MIN / 90) * 90;
        assert_eq!(near_min_multiple % 90, 0);
        assert_eq!(near_min_multiple.rem_euclid(360), 270);
        assert_eq!(
            combine_rotation_degrees(1, near_min_multiple).unwrap(),
            PdfPageRenderRotation::None
        );
        assert_eq!(
            combine_rotation_degrees(2, near_min_multiple).unwrap(),
            PdfPageRenderRotation::Degrees90
        );

        assert!(combine_rotation_degrees(0, 45).is_err());
    }
}
