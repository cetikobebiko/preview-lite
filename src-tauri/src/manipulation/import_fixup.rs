//! Sayfa ekleme/değiştirme (`import_pages_report`) sonrası yapısal onarım:
//! 1. Kopyalanan sayfalardaki form widget'larını (`/Subtype /Widget`) hedef `/AcroForm`'a kaydetme,
//!    `/DR`, `/DA`, `/Q`, `/NeedAppearances` ve `/CO` birleştirme, deterministik alan adı çakışma
//!    çözümü ve değiştirilen sayfalardan kalan yetim alanların temizlenmesi.
//! 2. Kopyalanan (ve değiştirilen) sayfalardaki dahili bağlantı hedeflerini (`/Dest`, `/A /GoTo`,
//!    adlandırılmış hedefler `/Dests` ve `/Names /Dests`) yeni hedef sayfa nesnelerine yeniden
//!    bağlama; harici bağlantıları (`/URI`, `/GoToR`, `/Launch` vb.) koruma ve içe aktarılmayan
//!    kaynak sayfalara giden kırık referansları güvenli biçimde temizleme.
//!
//! `AGENTS.md` `lopdf` sınırları:
//! - Yalnız izole job worker içinde, session snapshot'ının geçici kopyası (`temp`) üzerinde ve
//!   `atomic_write_pdf` sınırları içinde çağrılır; ana process'te kullanıcı PDF yolu açılmaz.
//! - PDFium kanonik sayfa kopyalama, render ve doğrulama motorudur; `lopdf` yalnızca PDFium'un
//!   `FPDF_ImportPagesByIndex` API'sinin kopyalamadığı `/AcroForm` kaydı ve dahili bağlantı hedefi
//!   yeniden eşlemesi için artımlı güncelleme (`IncrementalDocument`) yazar.
//! - İmzalı belgelerde önceki baytlar birebir korunur (append-only); xref tutarsızlığı veya
//!   artımlı doğrulama hatasında tam yeniden yazıma düşülmeden fail-closed hata döner.

use crate::document_io::DocumentIoFailure;
use crate::document_structure::read_bounded_bytes;
use crate::incremental_save::{
    find_xref_inconsistency, read_appended_section, validate_appended_section, InputFingerprint,
};
use lopdf::{dictionary, Dictionary, Document, IncrementalDocument, LoadOptions, Object, ObjectId};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

/// `lopdf` tüm dosyayı belleğe alır; 256 MiB üstündeki belgeler reddedilir.
const MAX_IMPORT_FIXUP_BYTES: usize = 256 * 1024 * 1024;
/// Tek bir akışın açılma üst sınırı (64 MiB).
const MAX_DECOMPRESSED_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Dolaylı referans çözümleme derinlik sınırı.
const MAX_REF_DEPTH: usize = 64;
/// Sayfa ağacı derinlik sınırı.
const MAX_PAGE_TREE_DEPTH: usize = 64;
/// Form alan ağacı derinlik ve düğüm sınırları.
const MAX_FIELD_DEPTH: usize = 64;
const MAX_FIELD_NODES: usize = 100_000;
/// Ad ağacı (`/Names /Dests`) derinlik, düğüm ve girdi sınırları.
const MAX_NAME_TREE_DEPTH: usize = 64;
const MAX_NAME_TREE_NODES: usize = 50_000;
const MAX_NAMED_DESTS: usize = 100_000;
/// Kaynaktan `/DR` veya alan alt nesnesi klonlarken derinlik ve nesne sayısı sınırları.
const MAX_CLONE_DEPTH: usize = 64;
const MAX_CLONE_OBJECTS: usize = 20_000;
/// Sayfa başına incelenecek en fazla annotation sayısı.
const MAX_ANNOTS_PER_PAGE: usize = 100_000;
/// Üretilen benzersiz alan adının karakter üst sınırı.
const MAX_FIELD_NAME_CHARS: usize = 255;
/// PDFium doğrulamasında örneklenecek en fazla yeniden bağlanan bağlantı sayısı.
const MAX_LINK_VERIFY_CHECKS: usize = 512;

/// `lopdf::IncrementalDocument` trailer'ından temizlenecek önceki XRef stream iç anahtarları.
const STALE_TRAILER_KEYS: &[&[u8]] = &[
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
    b"XRefStm",
];

/// `/AcroForm /DR` içinde birleştirilecek standart kaynak alt sözlükleri.
const DR_SUBDICT_KEYS: &[&[u8]] = &[
    b"Font",
    b"XObject",
    b"ExtGState",
    b"ColorSpace",
    b"Pattern",
    b"Shading",
    b"Properties",
];

pub(crate) struct ImportFixupParams<'a> {
    pub temp_path: &'a Path,
    pub orig_dest_path: &'a Path,
    pub source_path: &'a Path,
    pub dest_password: Option<&'a str>,
    pub source_password: Option<&'a str>,
    pub same_document: bool,
    pub source_indices: &'a [u32],
    pub at_index: u32,
    pub orig_dest_page_count: u32,
    pub replace_count: u32,
    pub dest_was_signed: bool,
    /// `save_logged` artımlı yazdıysa `true`, tam yeniden yazımla (`WriteMode::Rewritten`)
    /// nesne numaraları yeniden dağıtıldıysa `false`.
    pub orig_object_ids_preserved: bool,
}

#[derive(Debug, Default)]
pub(crate) struct ImportFixupSummary {
    /// Kaydedilen belgede en az bir tür bilgisi taşıyan AcroForm alanı kaydedildiyse `true`.
    pub expect_acroform: bool,
    /// Tür bilgisi taşıyan form alanı kaydedilen yeni sayfaların 0-tabanlı indeksleri.
    pub imported_form_pages: Vec<u32>,
    /// PDFium bağlantı API'si ile doğrulanacak yeniden eşlenmiş dahili bağlantılar:
    /// `(hedef_belge_sayfa_indeksi, sayfa_annots_indeksi, beklenen_hedef_sayfa_indeksi)`.
    pub expected_link_targets: Vec<(u32, usize, u16)>,
}

/// Kardeş geçici dosya için RAII temizlik koruması.
struct SiblingTempGuard {
    path: PathBuf,
    armed: bool,
}

impl SiblingTempGuard {
    fn create_near(target: &Path) -> Result<(Self, File), DocumentIoFailure> {
        let parent = target
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let named = tempfile::Builder::new()
            .prefix(".import-fixup-")
            .suffix(".pdf")
            .tempfile_in(parent)
            .map_err(|error| {
                DocumentIoFailure::write(format!("Import fixup geçici dosyası açılamadı: {error}"))
            })?;
        let (file, temp_path) = named.into_parts();
        let path = temp_path.keep().map_err(|error| {
            DocumentIoFailure::write(format!(
                "Import fixup geçici dosya yolu sabitlenemedi: {error}"
            ))
        })?;
        Ok((Self { path, armed: true }, file))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SiblingTempGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Artımlı PDF düzenleme yazıcısı (yalnız değişen ve yeni nesneleri sona ekler).
struct FixupWriter {
    incremental: IncrementalDocument,
    input: InputFingerprint,
}

impl FixupWriter {
    fn from_bytes(bytes: Vec<u8>, previous: Document) -> Self {
        let version = previous.version.clone();
        let input = InputFingerprint::of(&bytes);
        let mut incremental = IncrementalDocument::create_from(bytes, previous);
        incremental.new_document.version = version;
        for key in STALE_TRAILER_KEYS {
            incremental.new_document.trailer.remove(key);
        }
        Self { incremental, input }
    }

    fn has_changes(&self) -> bool {
        !self.incremental.new_document.objects.is_empty()
    }

    fn object(&self, id: ObjectId) -> Option<&Object> {
        self.incremental
            .new_document
            .get_object(id)
            .or_else(|_| self.incremental.get_prev_documents().get_object(id))
            .ok()
    }

    fn resolve<'a>(&'a self, mut obj: &'a Object) -> Option<&'a Object> {
        let mut seen = HashSet::new();
        for _ in 0..MAX_REF_DEPTH {
            match obj {
                Object::Reference(id) => {
                    if !seen.insert(*id) {
                        return None;
                    }
                    obj = self.object(*id)?;
                }
                other => return Some(other),
            }
        }
        None
    }

    fn dict(&self, id: ObjectId) -> Option<&Dictionary> {
        self.object(id)?.as_dict().ok()
    }

    /// Önceki revizyondaki değiştirilmemiş sözlük (paylaşılan nesne klonlanırken önce bu
    /// okunur ki önceki batch'in yaptığı ad/hedef değişiklikleri sonraki batch'e sızmasın).
    fn prev_dict(&self, id: ObjectId) -> Option<&Dictionary> {
        self.incremental
            .get_prev_documents()
            .get_object(id)
            .ok()
            .and_then(|o| o.as_dict().ok())
            .or_else(|| self.dict(id))
    }

    fn catalog_id(&self) -> Result<ObjectId, DocumentIoFailure> {
        self.incremental
            .new_document
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
            .map_err(|_| DocumentIoFailure::write("Hedef PDF kataloğu bulunamadı"))
    }

    fn add(&mut self, object: impl Into<Object>) -> ObjectId {
        self.incremental.new_document.add_object(object)
    }

    fn set(&mut self, id: ObjectId, object: impl Into<Object>) {
        self.incremental.new_document.set_object(id, object);
    }

    fn edit_dict<R>(
        &mut self,
        id: ObjectId,
        f: impl FnOnce(&mut Dictionary) -> R,
    ) -> Result<R, DocumentIoFailure> {
        self.incremental
            .opt_clone_object_to_new_document(id)
            .map_err(|error| {
                DocumentIoFailure::write(format!("Nesne {id:?} kopyalanamadı: {error}"))
            })?;
        let dict = self
            .incremental
            .new_document
            .get_object_mut(id)
            .and_then(Object::as_dict_mut)
            .map_err(|_| DocumentIoFailure::write(format!("Nesne {id:?} sözlük değil")))?;
        Ok(f(dict))
    }

    /// Kaynak belgedeki bir nesneyi (ve tüm dolaylı alt nesnelerini) derin kopyalar.
    /// Döngüleri `clone_map` ile kırar; `/Page`, `/Pages` ve `/Catalog` nesnelerini kopyalamaz.
    fn clone_from_source(
        &mut self,
        source: &Document,
        object: &Object,
        clone_map: &mut HashMap<ObjectId, ObjectId>,
        cloned_count: &mut usize,
        depth: usize,
    ) -> Result<Object, DocumentIoFailure> {
        if depth > MAX_CLONE_DEPTH {
            return Ok(Object::Null);
        }
        match object {
            Object::Reference(src_id) => {
                if let Some(&mapped) = clone_map.get(src_id) {
                    return Ok(Object::Reference(mapped));
                }
                if *cloned_count >= MAX_CLONE_OBJECTS {
                    return Err(DocumentIoFailure::write(
                        "Kaynak nesne kopyalama sınırı aşıldı",
                    ));
                }
                let Ok(target) = source.get_object(*src_id) else {
                    return Ok(Object::Null);
                };
                if is_structural_root_object(target) {
                    return Ok(Object::Null);
                }
                let new_id = self.add(Object::Null);
                *cloned_count += 1;
                clone_map.insert(*src_id, new_id);
                let cloned =
                    self.clone_from_source(source, target, clone_map, cloned_count, depth + 1)?;
                self.set(new_id, cloned);
                Ok(Object::Reference(new_id))
            }
            Object::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.clone_from_source(
                        source,
                        item,
                        clone_map,
                        cloned_count,
                        depth + 1,
                    )?);
                }
                Ok(Object::Array(out))
            }
            Object::Dictionary(dict) => {
                let mut out = Dictionary::new();
                for (key, value) in dict.iter() {
                    let cloned =
                        self.clone_from_source(source, value, clone_map, cloned_count, depth + 1)?;
                    out.set(key.clone(), cloned);
                }
                Ok(Object::Dictionary(out))
            }
            Object::Stream(stream) => {
                let mut out_dict = Dictionary::new();
                for (key, value) in stream.dict.iter() {
                    if key == b"Length" {
                        continue;
                    }
                    let cloned =
                        self.clone_from_source(source, value, clone_map, cloned_count, depth + 1)?;
                    out_dict.set(key.clone(), cloned);
                }
                out_dict.set("Length", Object::Integer(stream.content.len() as i64));
                Ok(Object::Stream(lopdf::Stream::new(
                    out_dict,
                    stream.content.clone(),
                )))
            }
            primitive => Ok(primitive.clone()),
        }
    }

    fn finish_and_swap(mut self, temp_path: &Path) -> Result<(), DocumentIoFailure> {
        let (mut sibling, file) = SiblingTempGuard::create_near(temp_path)?;
        {
            let mut output = BufWriter::new(file);
            self.incremental.save_to(&mut output).map_err(|error| {
                DocumentIoFailure::write(format!("Artımlı import fixup yazılamadı: {error}"))
            })?;
            output.flush().map_err(|error| {
                DocumentIoFailure::write(format!("Import fixup flush edilemedi: {error}"))
            })?;
            let file = output.into_inner().map_err(|error| {
                DocumentIoFailure::write(format!("Import fixup buffer alınamadı: {error}"))
            })?;
            file.sync_all().map_err(|error| {
                DocumentIoFailure::write(format!("Import fixup senkronize edilemedi: {error}"))
            })?;
        }
        let input = self.input;
        drop(self.incremental);

        let appended = read_appended_section(sibling.path(), &input)
            .map_err(|error| {
                DocumentIoFailure::write(format!("Import fixup çıktısı okunamadı: {error}"))
            })?
            .map_err(|failure| {
                DocumentIoFailure::invariant(format!(
                    "Import fixup önceki baytları korumadı: {}",
                    failure.detail
                ))
            })?;
        validate_appended_section(&input, &appended)?;

        let final_bytes = read_bounded_bytes(sibling.path(), MAX_IMPORT_FIXUP_BYTES, || {
            "Import fixup çıktısı 256 MiB sınırını aşıyor".to_string()
        })
        .map_err(DocumentIoFailure::invariant)?;
        if let Some(reason) = find_xref_inconsistency(&final_bytes) {
            return Err(DocumentIoFailure::invariant(format!(
                "Import fixup sonrası xref tutarsızlığı: {reason}"
            )));
        }

        swap_into_temp(sibling.path(), temp_path)?;
        sibling.disarm();
        Ok(())
    }
}

fn swap_into_temp(src: &Path, dst: &Path) -> Result<(), DocumentIoFailure> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        let _ = std::fs::remove_file(dst);
        std::fs::rename(src, dst).map_err(|error| {
            DocumentIoFailure::write(format!("Import fixup çıktısı taşınamadı: {error}"))
        })?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::copy(src, dst).map_err(|error| {
            DocumentIoFailure::write(format!("Import fixup çıktısı kopyalanamadı: {error}"))
        })?;
        let _ = std::fs::remove_file(src);
        Ok(())
    }
}

fn is_structural_root_object(obj: &Object) -> bool {
    let Ok(dict) = obj.as_dict() else {
        return false;
    };
    matches!(
        dict.get(b"Type").and_then(Object::as_name).ok(),
        Some(b"Page" | b"Pages" | b"Catalog")
    )
}

/// `FPDF_ImportPagesByIndex` + `FPDFPage_Delete` + `save_logged` ardından çalıştırılır.
/// `temp_path` üzerindeki PDF'e (gerekiyorsa) artımlı bir revizyon ekleyerek AcroForm alanlarını
/// kaydeder, yetim alanları temizler ve dahili bağlantı hedeflerini yeni sayfalara bağlar.
pub(crate) fn apply_post_import_fixup(
    params: ImportFixupParams<'_>,
) -> Result<ImportFixupSummary, DocumentIoFailure> {
    let inserted = params.source_indices.len();
    if inserted == 0 {
        return Ok(ImportFixupSummary::default());
    }
    let expected_final_count = params
        .orig_dest_page_count
        .saturating_add(inserted as u32)
        .saturating_sub(params.replace_count) as usize;

    let temp_bytes = read_bounded_bytes(params.temp_path, MAX_IMPORT_FIXUP_BYTES, || {
        "Sayfa ekleme sonrası PDF 256 MiB sınırını aşıyor".to_string()
    })
    .map_err(DocumentIoFailure::write)?;

    if let Some(reason) = find_xref_inconsistency(&temp_bytes) {
        if params.dest_was_signed {
            return Err(DocumentIoFailure::write(format!(
                "İmzalı belge artımlı (incremental) güncellenemedi; imzaları korumak için tam yeniden yazıma geçilmedi: {reason}"
            )));
        }
        return Err(DocumentIoFailure::write(format!(
            "Sayfa ekleme sonrası xref zinciri tutarsız: {reason}"
        )));
    }

    let prev_doc = crate::lopdf_compat::load_mem_with_options_and_credential(
        &temp_bytes,
        LoadOptions::with_max_decompressed_size(MAX_DECOMPRESSED_STREAM_BYTES),
        params.dest_password,
    )
    .map_err(|error| match error {
        crate::lopdf_compat::CredentialedLoadError::Parse => {
            DocumentIoFailure::write("Sayfa ekleme çıktısı ayrıştırılamadı")
        }
        crate::lopdf_compat::CredentialedLoadError::CredentialRequired => {
            DocumentIoFailure::preflight("Şifreli PDF sayfa ekleme onarımı için parola gerekiyor")
        }
        crate::lopdf_compat::CredentialedLoadError::CredentialRejected => {
            DocumentIoFailure::preflight(
                "Şifreli PDF sayfa ekleme onarımı için parola doğrulanamadı",
            )
        }
    })?;

    if crate::lopdf_compat::was_encrypted(&prev_doc) {
        let has_indirect_encrypt = prev_doc
            .encryption_state
            .as_ref()
            .and_then(|state| state.encrypt_object_id())
            .is_some();
        if !has_indirect_encrypt {
            return Err(DocumentIoFailure::preflight(
                "Şifreli PDF'nin güvenlik sözlüğü artımlı sayfa ekleme onarımı için desteklenmiyor",
            ));
        }
    }

    let temp_pages = collect_page_ids(&prev_doc).map_err(DocumentIoFailure::write)?;
    if temp_pages.len() != expected_final_count {
        return Err(DocumentIoFailure::invariant(format!(
            "Sayfa ağacı uyuşmazlığı: beklenen {expected_final_count}, bulunan {}",
            temp_pages.len()
        )));
    }

    let at = params.at_index as usize;
    let imported_page_ids = temp_pages[at..at + inserted].to_vec();
    let mut surviving_orig_pages: Vec<(u32, ObjectId)> =
        Vec::with_capacity(temp_pages.len().saturating_sub(inserted));
    for (idx, &page_id) in temp_pages.iter().enumerate() {
        if idx < at || idx >= at + inserted {
            surviving_orig_pages.push((idx as u32, page_id));
        }
    }
    let dst_page_id_to_index: HashMap<ObjectId, u16> = temp_pages
        .iter()
        .enumerate()
        .filter_map(|(i, &id)| u16::try_from(i).ok().map(|idx| (id, idx)))
        .collect();

    // Hızlı çıkış: değiştirilen sayfa yoksa ve eklenen sayfalarda hiç Widget/Link yoksa ek revizyon yazma.
    let imported_has_widgets_or_links = imported_page_ids
        .iter()
        .any(|&page_id| page_has_widget_or_link(&prev_doc, page_id));
    if !imported_has_widgets_or_links && params.replace_count == 0 {
        return Ok(ImportFixupSummary::default());
    }

    // Kaynak belgeyi yükle (aynı belge çoğaltmasında kaynak = orijinal hedef belge).
    let source_bytes = read_bounded_bytes(params.source_path, MAX_IMPORT_FIXUP_BYTES, || {
        "Kaynak PDF 256 MiB sınırını aşıyor".to_string()
    })
    .map_err(DocumentIoFailure::preflight)?;
    let source_doc = crate::lopdf_compat::load_mem_with_options_and_credential(
        &source_bytes,
        LoadOptions::with_max_decompressed_size(MAX_DECOMPRESSED_STREAM_BYTES),
        params.source_password,
    )
    .map_err(|error| match error {
        crate::lopdf_compat::CredentialedLoadError::Parse => {
            DocumentIoFailure::preflight("Kaynak PDF ayrıştırılamadı")
        }
        crate::lopdf_compat::CredentialedLoadError::CredentialRequired => {
            DocumentIoFailure::preflight("Parolalı kaynak PDF'lerden sayfa eklenemez")
        }
        crate::lopdf_compat::CredentialedLoadError::CredentialRejected => {
            DocumentIoFailure::preflight("Kaynak PDF parolası doğrulanamadı")
        }
    })?;
    drop(source_bytes);

    let src_pages = collect_page_ids(&source_doc).map_err(DocumentIoFailure::preflight)?;
    let src_page_id_to_index: HashMap<ObjectId, u32> = src_pages
        .iter()
        .enumerate()
        .map(|(idx, &id)| (id, idx as u32))
        .collect();
    let src_named_dests = read_named_destinations(&source_doc);

    // Değiştirilen sayfaların orijinal hedef ObjectId haritası: yalnızca artımlı kayıtta
    // (orijinal ObjectId'ler korunduğunda) kurulur. `WriteMode::Rewritten` durumunda tüm nesne
    // numaraları yeniden dağıtıldığından eski ObjectId eşleştirmesi yapılmaz.
    let mut replaced_page_remap: HashMap<ObjectId, ObjectId> = HashMap::new();
    if params.replace_count > 0 && params.orig_object_ids_preserved {
        let orig_dest_pages: Vec<ObjectId> = if params.same_document {
            src_pages.clone()
        } else {
            let orig_bytes =
                read_bounded_bytes(params.orig_dest_path, MAX_IMPORT_FIXUP_BYTES, || {
                    "Orijinal hedef PDF 256 MiB sınırını aşıyor".to_string()
                })
                .map_err(DocumentIoFailure::preflight)?;
            let orig_may_be_encrypted = params.dest_password.is_some()
                || orig_bytes
                    .windows(b"/Encrypt".len())
                    .any(|w| w == b"/Encrypt");
            let orig_doc = crate::lopdf_compat::load_mem_with_options_and_credential(
                &orig_bytes,
                LoadOptions {
                    filter: (!orig_may_be_encrypted).then_some(non_stream_filter),
                    max_decompressed_size: Some(MAX_DECOMPRESSED_STREAM_BYTES),
                    ..Default::default()
                },
                params.dest_password,
            )
            .map_err(|error| match error {
                crate::lopdf_compat::CredentialedLoadError::Parse => {
                    DocumentIoFailure::preflight("Orijinal hedef PDF ayrıştırılamadı")
                }
                crate::lopdf_compat::CredentialedLoadError::CredentialRequired => {
                    DocumentIoFailure::preflight(
                        "Şifreli hedef PDF'yi okumak için parola gerekiyor",
                    )
                }
                crate::lopdf_compat::CredentialedLoadError::CredentialRejected => {
                    DocumentIoFailure::preflight("Şifreli hedef PDF parolası doğrulanamadı")
                }
            })?;
            collect_page_ids(&orig_doc).map_err(DocumentIoFailure::preflight)?
        };
        if orig_dest_pages.len() == params.orig_dest_page_count as usize {
            for k in 0..params.replace_count as usize {
                if let Some(&old_id) = orig_dest_pages.get(at + k) {
                    let target_slot = k.min(inserted.saturating_sub(1));
                    replaced_page_remap.insert(old_id, imported_page_ids[target_slot]);
                }
            }
        }
    }

    let mut writer = FixupWriter::from_bytes(temp_bytes, prev_doc);
    let mut summary = ImportFixupSummary::default();

    // Hayatta kalan orijinal sayfalardaki widget ve link ObjectId'lerini topla.
    let mut surviving_widget_ids = HashSet::new();
    let mut has_inline_surviving_widget = false;
    let mut surviving_link_ids = HashSet::new();
    for &(_, page_id) in &surviving_orig_pages {
        collect_page_annot_ids(
            &writer,
            page_id,
            &mut surviving_widget_ids,
            &mut has_inline_surviving_widget,
            &mut surviving_link_ids,
        );
    }

    // 1. Değiştirilen sayfalardan kalan yetim AcroForm alanlarını temizle.
    let replaced_page_set: HashSet<ObjectId> = replaced_page_remap.keys().copied().collect();
    if params.replace_count > 0 {
        prune_orphaned_acroform_fields(&mut writer, &surviving_widget_ids, &replaced_page_set)?;
    }

    // Hayatta kalan mevcut alan adları ve nesne kimlikleri (çakışma tespiti ve izolasyon için).
    let (mut existing_root_names, mut existing_full_names, existing_field_nodes) =
        collect_existing_field_inventory(&writer, &surviving_widget_ids);

    // 2. İçe aktarılan sayfaları tekrarsız kaynak-sayfa gruplarına (batch) ayır.
    // Aynı kaynak sayfa aynı çağrıda birden çok kez kopyalanırsa ([0, 0]), her kopya ayrı
    // batch'e düşer ve kendi bağımsız alan ağaçlarına/adlarına kavuşur.
    let mut batches: Vec<Vec<(u32, u32, ObjectId)>> = Vec::new();
    let mut seen_src_counts: HashMap<u32, usize> = HashMap::new();
    for (slot, &src_page_idx) in params.source_indices.iter().enumerate() {
        let count = seen_src_counts.entry(src_page_idx).or_insert(0);
        let batch_idx = *count;
        *count += 1;
        if batches.len() <= batch_idx {
            batches.push(Vec::new());
        }
        batches[batch_idx].push((
            src_page_idx,
            params.at_index + slot as u32,
            imported_page_ids[slot],
        ));
    }

    // 3. Kopyalanan sayfalardaki form alanlarını işle ve AcroForm'a bağla.
    let mut claimed_widget_ids = surviving_widget_ids.clone();
    let mut claimed_field_nodes = existing_field_nodes;
    let mut all_new_root_fields: Vec<ObjectId> = Vec::new();
    let mut imported_co_entries: Vec<ObjectId> = Vec::new();
    let mut registered_typed_pages: BTreeSet<u32> = BTreeSet::new();
    let mut src_clone_map: HashMap<ObjectId, ObjectId> = HashMap::new();
    let mut cloned_object_count: usize = 0;

    let src_co_ids = read_acroform_co(&source_doc);

    for batch in &batches {
        let mut batch_src_to_dst_field: HashMap<ObjectId, ObjectId> = HashMap::new();
        let mut batch_children_map: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
        let mut batch_roots: Vec<ObjectId> = Vec::new();
        let mut batch_root_set: HashSet<ObjectId> = HashSet::new();
        let mut batch_fallback_parent_clones: HashMap<ObjectId, ObjectId> = HashMap::new();

        for &(src_page_idx, dst_page_idx, dst_page_id) in batch {
            let src_widget_ids = src_pages
                .get(src_page_idx as usize)
                .map(|&src_page_id| collect_doc_page_widgets(&source_doc, src_page_id))
                .unwrap_or_default();

            let mut dst_annots = page_annots_cloned(&writer, dst_page_id);
            let mut annots_modified = false;
            let mut widget_ordinal = 0usize;

            let limit = dst_annots.len().min(MAX_ANNOTS_PER_PAGE);
            for annot_entry in dst_annots.iter_mut().take(limit) {
                if !is_subtype_in_writer(&writer, annot_entry, b"Widget") {
                    continue;
                }
                let matched_src_widget = src_widget_ids.get(widget_ordinal).copied().flatten();
                widget_ordinal += 1;

                // Satır içi widget sözlüğünü dolaylı nesneye yükselt.
                let mut widget_id = match annot_entry {
                    Object::Reference(id) => *id,
                    Object::Dictionary(dict) => {
                        let new_id = writer.add(Object::Dictionary(dict.clone()));
                        *annot_entry = Object::Reference(new_id);
                        annots_modified = true;
                        new_id
                    }
                    _ => continue,
                };

                // Aynı widget nesnesi başka bir sayfa tarafından zaten sahiplenilmişse orijinal
                // (değiştirilmemiş) sözlükten klonla.
                if !claimed_widget_ids.insert(widget_id) {
                    let Some(cloned_dict) = writer.prev_dict(widget_id).cloned() else {
                        continue;
                    };
                    let fresh_id = writer.add(Object::Dictionary(cloned_dict));
                    *annot_entry = Object::Reference(fresh_id);
                    annots_modified = true;
                    claimed_widget_ids.insert(fresh_id);
                    widget_id = fresh_id;
                }

                // `/P` her zaman yeni hedef sayfayı göstermeli.
                writer.edit_dict(widget_id, |dict| {
                    dict.set("P", Object::Reference(dst_page_id));
                })?;

                // Kaynaktaki `/Parent` zinciri (varsa) kanonik alan ağacı kaynağıdır.
                let src_parent_chain = matched_src_widget
                    .map(|src_wid| collect_source_parent_chain(&source_doc, src_wid))
                    .unwrap_or_default();

                let root_id = if !src_parent_chain.is_empty() {
                    if let Some(src_wid) = matched_src_widget {
                        batch_src_to_dst_field.insert(src_wid, widget_id);
                    }
                    // `src_parent_chain` [p1, p2, ..., root] sırasındadır.
                    let mut child_dst_id = widget_id;
                    let mut top_dst_id = widget_id;
                    for &src_anc_id in &src_parent_chain {
                        let dst_anc_id =
                            if let Some(&existing) = batch_src_to_dst_field.get(&src_anc_id) {
                                existing
                            } else {
                                let created = clone_source_field_parent(
                                    &mut writer,
                                    &source_doc,
                                    src_anc_id,
                                    &mut src_clone_map,
                                    &mut cloned_object_count,
                                )?;
                                batch_src_to_dst_field.insert(src_anc_id, created);
                                created
                            };
                        writer.edit_dict(child_dst_id, |dict| {
                            dict.set("Parent", Object::Reference(dst_anc_id));
                        })?;
                        push_unique(
                            batch_children_map.entry(dst_anc_id).or_default(),
                            child_dst_id,
                        );
                        child_dst_id = dst_anc_id;
                        top_dst_id = dst_anc_id;
                    }
                    top_dst_id
                } else if matched_src_widget.is_some() {
                    // Kaynakta bağımsız (merged) widget: varsa artık `/Parent` temizle.
                    if let Some(src_wid) = matched_src_widget {
                        batch_src_to_dst_field.insert(src_wid, widget_id);
                    }
                    if writer.dict(widget_id).is_some_and(|d| d.has(b"Parent")) {
                        writer.edit_dict(widget_id, |dict| {
                            dict.remove(b"Parent");
                        })?;
                    }
                    widget_id
                } else {
                    // Eşleşmeyen widget (ör. bozuk kaynak /Annots): hedefteki `/Parent` zincirini güvenle izle.
                    wire_fallback_parent_chain(
                        &mut writer,
                        widget_id,
                        &claimed_field_nodes,
                        &mut batch_fallback_parent_clones,
                        &mut batch_children_map,
                    )?
                };

                // Kopyalanan imzalı `/FT /Sig` alanındaki `/V` (eski ByteRange) yeni belgede
                // geçersiz/bozuk imza oluşturur; yalnızca kopyalanan widget'tan `/V` temizlenir.
                if is_signature_field_in_writer(&writer, widget_id) {
                    clear_signature_value_up_chain(&mut writer, widget_id)?;
                }

                if has_known_field_type_in_writer(&writer, widget_id) {
                    registered_typed_pages.insert(dst_page_idx);
                }

                if batch_root_set.insert(root_id) {
                    batch_roots.push(root_id);
                }
            }

            if annots_modified {
                writer.edit_dict(dst_page_id, |page| {
                    page.set("Annots", Object::Array(dst_annots));
                })?;
            }
        }

        // Batch içindeki tüm ara ve kök düğümlerin `/Kids` dizilerini kesinleştir.
        for (&parent_id, kids) in &batch_children_map {
            writer.edit_dict(parent_id, |dict| {
                dict.set(
                    "Kids",
                    Object::Array(kids.iter().copied().map(Object::Reference).collect()),
                );
            })?;
            claimed_field_nodes.insert(parent_id);
        }

        // Batch köklerinin `/Parent`'ını kaldır ve alan adı çakışmalarını deterministik çöz.
        for &root_id in &batch_roots {
            if writer.dict(root_id).is_some_and(|d| d.has(b"Parent")) {
                writer.edit_dict(root_id, |dict| {
                    dict.remove(b"Parent");
                })?;
            }
            claimed_field_nodes.insert(root_id);

            resolve_root_field_name_collision(
                &mut writer,
                root_id,
                &mut existing_root_names,
                &mut existing_full_names,
            )?;

            all_new_root_fields.push(root_id);
        }

        // Kaynak `/CO` sırasını bu batch'in yeni alanlarına eşle.
        for &src_co_id in &src_co_ids {
            if let Some(&dst_field_id) = batch_src_to_dst_field.get(&src_co_id) {
                push_unique(&mut imported_co_entries, dst_field_id);
            }
        }
    }

    // 4. `/AcroForm` oluştur/güncelle (`/Fields`, `/DR`, `/DA`, `/Q`, `/NeedAppearances`, `/CO`).
    if !all_new_root_fields.is_empty() {
        wire_imported_fields_into_acroform(
            &mut writer,
            &source_doc,
            params.same_document,
            &all_new_root_fields,
            &imported_co_entries,
            &mut src_clone_map,
            &mut cloned_object_count,
        )?;
        summary.expect_acroform = !registered_typed_pages.is_empty();
        summary.imported_form_pages = registered_typed_pages.into_iter().collect();
    } else if params.replace_count > 0
        && surviving_widget_ids.is_empty()
        && !has_inline_surviving_widget
        && !params.dest_was_signed
    {
        remove_empty_acroform_if_safe(&mut writer)?;
    }

    // 5. Kopyalanan sayfalardaki `/Subtype /Link` hedeflerini yeni sayfalara yeniden bağla.
    // Aynı kaynak sayfanın birden fazla kopyalandığı çok sayfalı içe aktarmalarda (ör. `[0, 1, 0]`)
    // sonraki batch'ler kendi batch'inde olmayan ama ilk batch'te eklenen kaynak sayfalara
    // `first_imported_src_to_dst` üzerinden bağlanır.
    let mut first_imported_src_to_dst: HashMap<u32, ObjectId> = HashMap::new();
    for (slot, &src_page_idx) in params.source_indices.iter().enumerate() {
        first_imported_src_to_dst
            .entry(src_page_idx)
            .or_insert(imported_page_ids[slot]);
    }
    let same_doc_layout = params.same_document.then_some(SameDocPageLayout {
        temp_pages: &temp_pages,
        at_index: at,
        inserted,
        replace_count: params.replace_count as usize,
    });

    let mut claimed_link_ids = surviving_link_ids;
    for batch in &batches {
        let batch_src_to_dst: HashMap<u32, ObjectId> = batch
            .iter()
            .map(|&(src_idx, _, dst_id)| (src_idx, dst_id))
            .collect();

        for &(src_page_idx, dst_page_idx, dst_page_id) in batch {
            let src_links = src_pages
                .get(src_page_idx as usize)
                .map(|&src_page_id| collect_doc_page_links(&source_doc, src_page_id))
                .unwrap_or_default();

            let mut dst_annots = page_annots_cloned(&writer, dst_page_id);
            let mut annots_modified = false;
            let mut link_ordinal = 0usize;

            let limit = dst_annots.len().min(MAX_ANNOTS_PER_PAGE);
            for (annot_idx, annot_entry) in dst_annots.iter_mut().take(limit).enumerate() {
                if !is_subtype_in_writer(&writer, annot_entry, b"Link") {
                    continue;
                }
                let current_link_ordinal = link_ordinal;
                link_ordinal += 1;

                let Some(src_link_dict) = src_links.get(current_link_ordinal) else {
                    continue;
                };

                // Bu bağlantının yeniden yazılması gerekiyor mu önceden belirle.
                let dest_action = plan_imported_link_update(
                    &source_doc,
                    src_link_dict,
                    &src_page_id_to_index,
                    &src_named_dests,
                    &batch_src_to_dst,
                    &first_imported_src_to_dst,
                    same_doc_layout,
                );

                let needs_p_fix = match annot_entry {
                    Object::Reference(id) => writer
                        .prev_dict(*id)
                        .and_then(|d| d.get(b"P").ok())
                        .and_then(|p| p.as_reference().ok())
                        .is_some_and(|p_id| p_id != dst_page_id),
                    Object::Dictionary(d) => d
                        .get(b"P")
                        .ok()
                        .and_then(|p| p.as_reference().ok())
                        .is_some_and(|p_id| p_id != dst_page_id),
                    _ => false,
                };

                if dest_action.is_noop() && !needs_p_fix {
                    if let Object::Reference(id) = annot_entry {
                        claimed_link_ids.insert(*id);
                    }
                    continue;
                }

                // Paylaşılan ya da satır içi Link annotation'ı güvenli biçimde izole et.
                let link_id = match annot_entry {
                    Object::Reference(id) => {
                        if !claimed_link_ids.insert(*id) {
                            let Some(cloned) = writer.prev_dict(*id).cloned() else {
                                continue;
                            };
                            let fresh_id = writer.add(Object::Dictionary(cloned));
                            *annot_entry = Object::Reference(fresh_id);
                            annots_modified = true;
                            claimed_link_ids.insert(fresh_id);
                            fresh_id
                        } else {
                            *id
                        }
                    }
                    Object::Dictionary(dict) => {
                        let fresh_id = writer.add(Object::Dictionary(dict.clone()));
                        *annot_entry = Object::Reference(fresh_id);
                        annots_modified = true;
                        claimed_link_ids.insert(fresh_id);
                        fresh_id
                    }
                    _ => continue,
                };

                apply_link_plan(&mut writer, link_id, dst_page_id, needs_p_fix, &dest_action)?;

                if summary.expected_link_targets.len() < MAX_LINK_VERIFY_CHECKS {
                    if let Some(target_page_id) = dest_action.remapped_target_page() {
                        if let Some(&target_page_idx) = dst_page_id_to_index.get(&target_page_id) {
                            summary.expected_link_targets.push((
                                dst_page_idx,
                                annot_idx,
                                target_page_idx,
                            ));
                        }
                    }
                }
            }

            if annots_modified {
                writer.edit_dict(dst_page_id, |page| {
                    page.set("Annots", Object::Array(dst_annots));
                })?;
            }
        }
    }

    // 6. Değiştirilen sayfalara (`replace_count > 0`) işaret eden mevcut bağlantıları ve
    //    belgedeki `/Dests` / `/Names /Dests` girdilerini yeni sayfalara güncelle.
    if params.replace_count > 0 && !replaced_page_remap.is_empty() {
        remap_surviving_links_for_replaced_pages(
            &mut writer,
            &surviving_orig_pages,
            &replaced_page_remap,
            &dst_page_id_to_index,
            &mut summary.expected_link_targets,
        )?;
        remap_dest_catalog_named_dests(&mut writer, &replaced_page_remap)?;
    }

    if !writer.has_changes() {
        return Ok(summary);
    }

    writer.finish_and_swap(params.temp_path)?;
    Ok(summary)
}

// ---------------------------------------------------------------------------
// Sayfa ağacı ve hafif filtre yardımcıları
// ---------------------------------------------------------------------------

fn non_stream_filter(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    match object {
        Object::Stream(stream) => {
            if !stream.dict.has_type(b"ObjStm") && !stream.dict.has_type(b"XRef") {
                stream.content = Vec::new();
            }
            Some((id, Object::Null))
        }
        other => Some((id, other.clone())),
    }
}

fn collect_page_ids(doc: &Document) -> Result<Vec<ObjectId>, String> {
    let catalog = doc
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|_| "Belge kataloğu bulunamadı".to_string())?;
    let pages_root = doc
        .get_dictionary(catalog)
        .and_then(|c| c.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|_| "Kök /Pages düğümü bulunamadı".to_string())?;
    let mut leaves = Vec::new();
    let mut visited = HashSet::new();
    walk_page_tree(doc, pages_root, 0, &mut visited, &mut leaves)?;
    Ok(leaves)
}

fn walk_page_tree(
    doc: &Document,
    node: ObjectId,
    depth: usize,
    visited: &mut HashSet<ObjectId>,
    leaves: &mut Vec<ObjectId>,
) -> Result<(), String> {
    if depth > MAX_PAGE_TREE_DEPTH {
        return Err("Sayfa ağacı derinlik sınırını aşıyor".to_string());
    }
    if !visited.insert(node) {
        return Err("Sayfa ağacında döngü tespit edildi".to_string());
    }
    let dict = doc
        .get_dictionary(node)
        .map_err(|error| format!("Sayfa ağacı düğümü {node:?} okunamadı: {error}"))?;
    let is_pages = dict
        .get(b"Type")
        .and_then(Object::as_name)
        .map(|name| name == b"Pages")
        .unwrap_or_else(|_| dict.has(b"Kids"));
    if !is_pages {
        leaves.push(node);
        return Ok(());
    }
    let kids = dict
        .get(b"Kids")
        .and_then(|obj| resolve_in_doc(doc, obj).ok_or(lopdf::Error::ObjectNotFound(node)))
        .and_then(Object::as_array)
        .map_err(|_| format!("Sayfa ağacı düğümü {node:?} /Kids taşımıyor"))?;
    for kid in kids {
        let kid_id = kid
            .as_reference()
            .map_err(|_| "Sayfa ağacında doğrudan nesne var".to_string())?;
        walk_page_tree(doc, kid_id, depth + 1, visited, leaves)?;
    }
    Ok(())
}

fn resolve_in_doc<'a>(doc: &'a Document, mut obj: &'a Object) -> Option<&'a Object> {
    let mut seen = HashSet::new();
    for _ in 0..MAX_REF_DEPTH {
        match obj {
            Object::Reference(id) => {
                if !seen.insert(*id) {
                    return None;
                }
                obj = doc.get_object(*id).ok()?;
            }
            other => return Some(other),
        }
    }
    None
}

fn page_has_widget_or_link(doc: &Document, page_id: ObjectId) -> bool {
    let Some(annots) = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|p| p.get(b"Annots").ok())
        .and_then(|obj| resolve_in_doc(doc, obj))
        .and_then(|obj| obj.as_array().ok())
    else {
        return false;
    };
    for entry in annots.iter().take(MAX_ANNOTS_PER_PAGE) {
        let Some(dict) = resolve_in_doc(doc, entry).and_then(|o| o.as_dict().ok()) else {
            continue;
        };
        if matches!(
            dict.get(b"Subtype").and_then(Object::as_name).ok(),
            Some(b"Widget" | b"Link")
        ) {
            return true;
        }
    }
    false
}

fn page_annots_cloned(writer: &FixupWriter, page_id: ObjectId) -> Vec<Object> {
    writer
        .dict(page_id)
        .and_then(|p| p.get(b"Annots").ok())
        .and_then(|obj| writer.resolve(obj))
        .and_then(|obj| obj.as_array().ok())
        .cloned()
        .unwrap_or_default()
}

fn is_subtype_in_writer(writer: &FixupWriter, entry: &Object, expected: &[u8]) -> bool {
    writer
        .resolve(entry)
        .and_then(|o| o.as_dict().ok())
        .and_then(|d| d.get(b"Subtype").ok())
        .and_then(|s| writer.resolve(s))
        .and_then(|s| s.as_name().ok())
        .is_some_and(|name| name == expected)
}

fn collect_page_annot_ids(
    writer: &FixupWriter,
    page_id: ObjectId,
    widgets: &mut HashSet<ObjectId>,
    has_inline_widget: &mut bool,
    links: &mut HashSet<ObjectId>,
) {
    let annots = page_annots_cloned(writer, page_id);
    for entry in annots.iter().take(MAX_ANNOTS_PER_PAGE) {
        if is_subtype_in_writer(writer, entry, b"Widget") {
            if let Ok(id) = entry.as_reference() {
                widgets.insert(id);
            } else {
                *has_inline_widget = true;
            }
        } else if is_subtype_in_writer(writer, entry, b"Link") {
            if let Ok(id) = entry.as_reference() {
                links.insert(id);
            }
        }
    }
}

fn collect_doc_page_widgets(doc: &Document, page_id: ObjectId) -> Vec<Option<ObjectId>> {
    let Some(annots) = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|p| p.get(b"Annots").ok())
        .and_then(|o| resolve_in_doc(doc, o))
        .and_then(|o| o.as_array().ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in annots.iter().take(MAX_ANNOTS_PER_PAGE) {
        let is_widget = resolve_in_doc(doc, entry)
            .and_then(|o| o.as_dict().ok())
            .and_then(|d| d.get(b"Subtype").ok())
            .and_then(|s| resolve_in_doc(doc, s))
            .and_then(|s| s.as_name().ok())
            .is_some_and(|name| name == b"Widget");
        if is_widget {
            out.push(entry.as_reference().ok());
        }
    }
    out
}

fn collect_doc_page_links(doc: &Document, page_id: ObjectId) -> Vec<&Dictionary> {
    let Some(annots) = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|p| p.get(b"Annots").ok())
        .and_then(|o| resolve_in_doc(doc, o))
        .and_then(|o| o.as_array().ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in annots.iter().take(MAX_ANNOTS_PER_PAGE) {
        let Some(dict) = resolve_in_doc(doc, entry).and_then(|o| o.as_dict().ok()) else {
            continue;
        };
        let is_link = dict
            .get(b"Subtype")
            .ok()
            .and_then(|s| resolve_in_doc(doc, s))
            .and_then(|s| s.as_name().ok())
            .is_some_and(|name| name == b"Link");
        if is_link {
            out.push(dict);
        }
    }
    out
}

fn push_unique(vec: &mut Vec<ObjectId>, id: ObjectId) {
    if !vec.contains(&id) {
        vec.push(id);
    }
}

// ---------------------------------------------------------------------------
// Form alanları: yetim temizliği, ağaç kurulumu, çakışma çözümü, AcroForm birleştirme
// ---------------------------------------------------------------------------

fn read_acroform_co(doc: &Document) -> Vec<ObjectId> {
    let Some(co) = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"AcroForm").ok())
        .and_then(|o| resolve_in_doc(doc, o))
        .and_then(|o| o.as_dict().ok())
        .and_then(|af| af.get(b"CO").ok())
        .and_then(|o| resolve_in_doc(doc, o))
        .and_then(|o| o.as_array().ok())
    else {
        return Vec::new();
    };
    co.iter()
        .take(MAX_FIELD_NODES)
        .filter_map(|entry| entry.as_reference().ok())
        .collect()
}

fn prune_orphaned_acroform_fields(
    writer: &mut FixupWriter,
    surviving_widgets: &HashSet<ObjectId>,
    replaced_pages: &HashSet<ObjectId>,
) -> Result<(), DocumentIoFailure> {
    let catalog_id = writer.catalog_id()?;
    let af_entry = match writer
        .dict(catalog_id)
        .and_then(|c| c.get(b"AcroForm").ok())
    {
        Some(obj) => obj.clone(),
        None => return Ok(()),
    };
    let af_ref = af_entry.as_reference().ok();
    let Some(af_dict) = writer
        .resolve(&af_entry)
        .and_then(|o| o.as_dict().ok())
        .cloned()
    else {
        return Ok(());
    };
    let Some(fields) = af_dict
        .get(b"Fields")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_array().ok())
        .cloned()
    else {
        return Ok(());
    };

    let mut surviving_nodes = HashSet::new();
    let mut visited = HashSet::new();
    let mut kept_fields = Vec::with_capacity(fields.len());
    let mut fields_changed = false;

    for entry in &fields {
        let Ok(id) = entry.as_reference() else {
            fields_changed = true;
            continue;
        };
        if prune_field_node(
            writer,
            id,
            surviving_widgets,
            replaced_pages,
            &mut surviving_nodes,
            &mut visited,
            0,
        )? {
            kept_fields.push(Object::Reference(id));
        } else {
            fields_changed = true;
        }
    }

    let mut co_update: Option<Vec<Object>> = None;
    if let Some(co) = af_dict
        .get(b"CO")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_array().ok())
    {
        let filtered: Vec<Object> = co
            .iter()
            .filter(|entry| {
                entry
                    .as_reference()
                    .ok()
                    .is_some_and(|id| surviving_nodes.contains(&id))
            })
            .cloned()
            .collect();
        if filtered.len() != co.len() {
            co_update = Some(filtered);
        }
    }

    if !fields_changed && co_update.is_none() {
        return Ok(());
    }

    let af_id = match af_ref {
        Some(id) => id,
        None => {
            let new_id = writer.add(Object::Dictionary(af_dict));
            writer.edit_dict(catalog_id, |c| {
                c.set("AcroForm", Object::Reference(new_id));
            })?;
            new_id
        }
    };
    writer.edit_dict(af_id, |af| {
        if fields_changed {
            af.set("Fields", Object::Array(kept_fields));
        }
        if let Some(co) = co_update {
            if co.is_empty() {
                af.remove(b"CO");
            } else {
                af.set("CO", Object::Array(co));
            }
        }
    })?;
    Ok(())
}

fn prune_field_node(
    writer: &mut FixupWriter,
    node_id: ObjectId,
    surviving_widgets: &HashSet<ObjectId>,
    replaced_pages: &HashSet<ObjectId>,
    surviving_nodes: &mut HashSet<ObjectId>,
    visited: &mut HashSet<ObjectId>,
    depth: usize,
) -> Result<bool, DocumentIoFailure> {
    if depth >= MAX_FIELD_DEPTH || visited.len() >= MAX_FIELD_NODES || !visited.insert(node_id) {
        return Ok(false);
    }
    let Some(dict) = writer.dict(node_id).cloned() else {
        return Ok(false);
    };

    let kids = dict
        .get(b"Kids")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_array().ok())
        .cloned();

    let Some(kids) = kids else {
        let is_widget = dict
            .get(b"Subtype")
            .ok()
            .and_then(|s| writer.resolve(s))
            .and_then(|s| s.as_name().ok())
            .is_some_and(|name| name == b"Widget");
        if is_widget {
            if surviving_widgets.contains(&node_id) {
                surviving_nodes.insert(node_id);
                return Ok(true);
            }
            return Ok(false);
        }
        if let Some(page_ref) = dict.get(b"P").ok().and_then(|p| p.as_reference().ok()) {
            if replaced_pages.contains(&page_ref) {
                return Ok(false);
            }
        }
        // Widget olmayan saf veri alanı -> koru.
        surviving_nodes.insert(node_id);
        return Ok(true);
    };

    let mut kept_kids = Vec::with_capacity(kids.len());
    let mut changed = false;
    for kid in &kids {
        let Ok(kid_id) = kid.as_reference() else {
            changed = true;
            continue;
        };
        if prune_field_node(
            writer,
            kid_id,
            surviving_widgets,
            replaced_pages,
            surviving_nodes,
            visited,
            depth + 1,
        )? {
            kept_kids.push(Object::Reference(kid_id));
        } else {
            changed = true;
        }
    }

    if kept_kids.is_empty() {
        if surviving_widgets.contains(&node_id) {
            writer.edit_dict(node_id, |d| {
                d.remove(b"Kids");
            })?;
            surviving_nodes.insert(node_id);
            return Ok(true);
        }
        return Ok(false);
    }

    if changed {
        writer.edit_dict(node_id, |d| {
            d.set("Kids", Object::Array(kept_kids));
        })?;
    }
    surviving_nodes.insert(node_id);
    Ok(true)
}

fn remove_empty_acroform_if_safe(writer: &mut FixupWriter) -> Result<(), DocumentIoFailure> {
    let catalog_id = writer.catalog_id()?;
    let Some(af_dict) = writer
        .dict(catalog_id)
        .and_then(|c| c.get(b"AcroForm").ok())
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_dict().ok())
    else {
        return Ok(());
    };
    if af_dict.has(b"XFA") {
        return Ok(());
    }
    let fields_empty = af_dict
        .get(b"Fields")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_array().ok())
        .is_none_or(Vec::is_empty);
    if fields_empty {
        writer.edit_dict(catalog_id, |c| {
            c.remove(b"AcroForm");
        })?;
    }
    Ok(())
}

fn collect_existing_field_inventory(
    writer: &FixupWriter,
    surviving_widgets: &HashSet<ObjectId>,
) -> (HashSet<String>, HashSet<String>, HashSet<ObjectId>) {
    let mut root_names = HashSet::new();
    let mut full_names = HashSet::new();
    let mut nodes = HashSet::new();

    let mut stack: Vec<(ObjectId, String, usize)> = Vec::new();
    if let Ok(catalog_id) = writer.catalog_id() {
        if let Some(fields) = writer
            .dict(catalog_id)
            .and_then(|c| c.get(b"AcroForm").ok())
            .and_then(|o| writer.resolve(o))
            .and_then(|o| o.as_dict().ok())
            .and_then(|af| af.get(b"Fields").ok())
            .and_then(|o| writer.resolve(o))
            .and_then(|o| o.as_array().ok())
        {
            for entry in fields {
                if let Ok(id) = entry.as_reference() {
                    if let Some(t) = read_partial_name(writer, id) {
                        root_names.insert(t);
                    }
                    stack.push((id, String::new(), 0));
                }
            }
        }
    }

    while let Some((id, prefix, depth)) = stack.pop() {
        if depth >= MAX_FIELD_DEPTH || nodes.len() >= MAX_FIELD_NODES || !nodes.insert(id) {
            continue;
        }
        let Some(dict) = writer.dict(id) else {
            continue;
        };
        let current_name = match read_partial_name(writer, id) {
            Some(t) if !prefix.is_empty() => format!("{prefix}.{t}"),
            Some(t) => t,
            None => prefix.clone(),
        };
        if !current_name.is_empty() {
            full_names.insert(current_name.clone());
        }
        if let Some(kids) = dict
            .get(b"Kids")
            .ok()
            .and_then(|o| writer.resolve(o))
            .and_then(|o| o.as_array().ok())
        {
            for kid in kids {
                if let Ok(kid_id) = kid.as_reference() {
                    stack.push((kid_id, current_name.clone(), depth + 1));
                }
            }
        }
    }

    // `/Fields` dışında kalan ama hayatta olan sayfa widget'larını da envantere ekle.
    for &wid in surviving_widgets {
        if nodes.insert(wid) {
            let full = full_name_in_writer(writer, wid);
            if !full.is_empty() {
                if let Some(root_part) = full.split('.').next() {
                    root_names.insert(root_part.to_string());
                }
                full_names.insert(full);
            }
        }
    }

    (root_names, full_names, nodes)
}

fn read_partial_name(writer: &FixupWriter, id: ObjectId) -> Option<String> {
    let dict = writer.dict(id)?;
    let t = dict.get(b"T").ok()?;
    let resolved = writer.resolve(t)?;
    lopdf::decode_text_string(resolved)
        .ok()
        .or_else(|| resolved.as_str().ok().map(crate::forms::decode_pdf_text))
}

fn full_name_in_writer(writer: &FixupWriter, mut id: ObjectId) -> String {
    let mut parts = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..MAX_FIELD_DEPTH {
        if !seen.insert(id) {
            break;
        }
        if let Some(t) = read_partial_name(writer, id) {
            parts.push(t);
        }
        match writer
            .dict(id)
            .and_then(|d| d.get(b"Parent").ok())
            .and_then(|p| p.as_reference().ok())
        {
            Some(parent) => id = parent,
            None => break,
        }
    }
    parts.reverse();
    parts.join(".")
}

fn collect_source_parent_chain(source: &Document, widget_id: ObjectId) -> Vec<ObjectId> {
    let mut chain = Vec::new();
    let mut seen = HashSet::from([widget_id]);
    let mut current = widget_id;
    for _ in 0..MAX_FIELD_DEPTH {
        let Some(parent_id) = source
            .get_dictionary(current)
            .ok()
            .and_then(|d| d.get(b"Parent").ok())
            .and_then(|p| p.as_reference().ok())
        else {
            break;
        };
        if !seen.insert(parent_id) {
            break;
        }
        if source.get_dictionary(parent_id).is_err() {
            break;
        }
        chain.push(parent_id);
        current = parent_id;
    }
    chain
}

fn clone_source_field_parent(
    writer: &mut FixupWriter,
    source: &Document,
    src_parent_id: ObjectId,
    clone_map: &mut HashMap<ObjectId, ObjectId>,
    cloned_count: &mut usize,
) -> Result<ObjectId, DocumentIoFailure> {
    let src_dict = source
        .get_dictionary(src_parent_id)
        .map_err(|_| DocumentIoFailure::write("Kaynak üst alan sözlüğü okunamadı"))?;
    let is_sig = src_dict
        .get(b"FT")
        .ok()
        .and_then(|o| resolve_in_doc(source, o))
        .and_then(|o| o.as_name().ok())
        .is_some_and(|ft| ft == b"Sig");

    let mut cloned = Dictionary::new();
    for (key, value) in src_dict.iter() {
        if matches!(key.as_slice(), b"Kids" | b"Parent" | b"P") {
            continue;
        }
        if is_sig && key.as_slice() == b"V" {
            continue;
        }
        let cloned_val = writer.clone_from_source(source, value, clone_map, cloned_count, 0)?;
        cloned.set(key.clone(), cloned_val);
    }
    cloned.set("Kids", Object::Array(Vec::new()));
    Ok(writer.add(Object::Dictionary(cloned)))
}

fn wire_fallback_parent_chain(
    writer: &mut FixupWriter,
    widget_id: ObjectId,
    claimed_field_nodes: &HashSet<ObjectId>,
    batch_clones: &mut HashMap<ObjectId, ObjectId>,
    batch_children_map: &mut HashMap<ObjectId, Vec<ObjectId>>,
) -> Result<ObjectId, DocumentIoFailure> {
    let mut chain = Vec::new();
    let mut seen = HashSet::from([widget_id]);
    let mut current = widget_id;
    for _ in 0..MAX_FIELD_DEPTH {
        let Some(parent_id) = writer
            .dict(current)
            .and_then(|d| d.get(b"Parent").ok())
            .and_then(|p| p.as_reference().ok())
        else {
            break;
        };
        if !seen.insert(parent_id) || writer.dict(parent_id).is_none() {
            // Döngü veya kırık referans: bu noktada bağı kes.
            writer.edit_dict(current, |d| {
                d.remove(b"Parent");
            })?;
            break;
        }
        chain.push(parent_id);
        current = parent_id;
    }

    if chain.is_empty() {
        return Ok(widget_id);
    }

    let mut child_id = widget_id;
    let mut top_id = widget_id;
    for &orig_parent in &chain {
        let target_parent = if claimed_field_nodes.contains(&orig_parent) {
            if let Some(&cloned_id) = batch_clones.get(&orig_parent) {
                cloned_id
            } else {
                let mut dict = writer.dict(orig_parent).cloned().unwrap_or_default();
                dict.remove(b"Kids");
                dict.remove(b"Parent");
                let fresh_id = writer.add(Object::Dictionary(dict));
                batch_clones.insert(orig_parent, fresh_id);
                fresh_id
            }
        } else {
            orig_parent
        };
        writer.edit_dict(child_id, |d| {
            d.set("Parent", Object::Reference(target_parent));
        })?;
        push_unique(
            batch_children_map.entry(target_parent).or_default(),
            child_id,
        );
        child_id = target_parent;
        top_id = target_parent;
    }
    Ok(top_id)
}

fn inherited_ft_in_writer(writer: &FixupWriter, mut id: ObjectId) -> Option<Vec<u8>> {
    let mut seen = HashSet::new();
    for _ in 0..MAX_FIELD_DEPTH {
        if !seen.insert(id) {
            return None;
        }
        let dict = writer.dict(id)?;
        if let Some(ft) = dict
            .get(b"FT")
            .ok()
            .and_then(|o| writer.resolve(o))
            .and_then(|o| o.as_name().ok())
        {
            return Some(ft.to_vec());
        }
        id = dict.get(b"Parent").ok()?.as_reference().ok()?;
    }
    None
}

fn is_signature_field_in_writer(writer: &FixupWriter, id: ObjectId) -> bool {
    inherited_ft_in_writer(writer, id).as_deref() == Some(b"Sig")
}

fn has_known_field_type_in_writer(writer: &FixupWriter, id: ObjectId) -> bool {
    matches!(
        inherited_ft_in_writer(writer, id).as_deref(),
        Some(b"Tx" | b"Btn" | b"Ch" | b"Sig")
    )
}

fn clear_signature_value_up_chain(
    writer: &mut FixupWriter,
    mut id: ObjectId,
) -> Result<(), DocumentIoFailure> {
    let mut seen = HashSet::new();
    for _ in 0..MAX_FIELD_DEPTH {
        if !seen.insert(id) {
            break;
        }
        let Some(dict) = writer.dict(id) else {
            break;
        };
        let has_v = dict.has(b"V");
        let parent = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
        if has_v {
            writer.edit_dict(id, |d| {
                d.remove(b"V");
            })?;
        }
        match parent {
            Some(p) => id = p,
            None => break,
        }
    }
    Ok(())
}

/// Bir kök alan alt ağacındaki tüm göreceli son ekleri toplar (kökün kendisi için `""`,
/// alt düğümler için `".child"`, `".child.grandchild"`).
fn collect_subtree_suffixes(writer: &FixupWriter, root_id: ObjectId) -> Vec<String> {
    let mut suffixes = vec![String::new()];
    let mut visited = HashSet::from([root_id]);
    let mut stack: Vec<(ObjectId, String, usize)> = Vec::new();
    if let Some(kids) = writer
        .dict(root_id)
        .and_then(|d| d.get(b"Kids").ok())
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_array().ok())
    {
        for kid in kids {
            if let Ok(kid_id) = kid.as_reference() {
                stack.push((kid_id, String::new(), 1));
            }
        }
    }
    while let Some((id, prefix, depth)) = stack.pop() {
        if depth >= MAX_FIELD_DEPTH || visited.len() >= MAX_FIELD_NODES || !visited.insert(id) {
            continue;
        }
        let next_prefix = match read_partial_name(writer, id) {
            Some(t) if !t.is_empty() => {
                let s = format!("{prefix}.{t}");
                suffixes.push(s.clone());
                s
            }
            _ => prefix,
        };
        if let Some(kids) = writer
            .dict(id)
            .and_then(|d| d.get(b"Kids").ok())
            .and_then(|o| writer.resolve(o))
            .and_then(|o| o.as_array().ok())
        {
            for kid in kids {
                if let Ok(kid_id) = kid.as_reference() {
                    stack.push((kid_id, next_prefix.clone(), depth + 1));
                }
            }
        }
    }
    suffixes
}

fn resolve_root_field_name_collision(
    writer: &mut FixupWriter,
    root_id: ObjectId,
    existing_root_names: &mut HashSet<String>,
    existing_full_names: &mut HashSet<String>,
) -> Result<(), DocumentIoFailure> {
    let orig_t = read_partial_name(writer, root_id).unwrap_or_default();
    let suffixes = collect_subtree_suffixes(writer, root_id);

    let collides = |candidate: &str| -> bool {
        if candidate.is_empty() {
            return existing_root_names.contains("")
                || existing_full_names.contains("")
                || suffixes.iter().any(|suffix| {
                    let trimmed = suffix.trim_start_matches('.');
                    !trimmed.is_empty() && existing_full_names.contains(trimmed)
                });
        }
        if existing_root_names.contains(candidate) {
            return true;
        }
        suffixes.iter().any(|suffix| {
            let full = if suffix.is_empty() {
                candidate.to_string()
            } else {
                format!("{candidate}{suffix}")
            };
            existing_full_names.contains(&full)
        })
    };

    let chosen = if !orig_t.is_empty() && !collides(&orig_t) {
        orig_t.clone()
    } else if orig_t.is_empty() && !collides("") {
        String::new()
    } else {
        let base_clean: String = orig_t
            .chars()
            .filter(|&c| c != '.' && !c.is_control())
            .collect();
        let base = if base_clean.is_empty() {
            "Field"
        } else {
            base_clean.as_str()
        };
        let mut n: u64 = 2;
        let candidate = loop {
            let suffix = format!("_{n}");
            let max_base = MAX_FIELD_NAME_CHARS.saturating_sub(suffix.chars().count());
            let trimmed: String = base.chars().take(max_base).collect();
            let candidate = format!("{trimmed}{suffix}");
            if !collides(&candidate) {
                break candidate;
            }
            n = n.saturating_add(1);
        };
        writer.edit_dict(root_id, |dict| {
            dict.set("T", lopdf::text_string(&candidate));
        })?;
        candidate
    };

    existing_root_names.insert(chosen.clone());
    for suffix in &suffixes {
        let full = if chosen.is_empty() {
            suffix.trim_start_matches('.').to_string()
        } else if suffix.is_empty() {
            chosen.clone()
        } else {
            format!("{chosen}{suffix}")
        };
        if !full.is_empty() {
            existing_full_names.insert(full);
        }
    }
    Ok(())
}

fn wire_imported_fields_into_acroform(
    writer: &mut FixupWriter,
    source_doc: &Document,
    same_document: bool,
    new_roots: &[ObjectId],
    imported_co: &[ObjectId],
    src_clone_map: &mut HashMap<ObjectId, ObjectId>,
    cloned_count: &mut usize,
) -> Result<(), DocumentIoFailure> {
    let catalog_id = writer.catalog_id()?;

    // Hedef `/AcroForm` yoksa oluştur; satır içiyse dolaylı nesneye yükselt.
    let af_id = match writer
        .dict(catalog_id)
        .and_then(|c| c.get(b"AcroForm").ok())
        .cloned()
    {
        Some(Object::Reference(id)) if writer.dict(id).is_some() => id,
        Some(Object::Dictionary(inline)) => {
            let id = writer.add(Object::Dictionary(inline));
            writer.edit_dict(catalog_id, |c| {
                c.set("AcroForm", Object::Reference(id));
            })?;
            id
        }
        _ => {
            let id = writer.add(dictionary! { "Fields" => Object::Array(Vec::new()) });
            writer.edit_dict(catalog_id, |c| {
                c.set("AcroForm", Object::Reference(id));
            })?;
            id
        }
    };

    let dest_af_before = writer.dict(af_id).cloned().unwrap_or_default();
    let src_af = source_doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"AcroForm").ok())
        .and_then(|o| resolve_in_doc(source_doc, o))
        .and_then(|o| o.as_dict().ok());

    // 1. `/Fields` dizisine yeni kök alanları ekle (yinelenmeden).
    let mut fields = dest_af_before
        .get(b"Fields")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_array().ok())
        .cloned()
        .unwrap_or_default();
    let mut existing_refs: HashSet<ObjectId> = fields
        .iter()
        .filter_map(|o| o.as_reference().ok())
        .collect();
    for &root_id in new_roots {
        if existing_refs.insert(root_id) {
            fields.push(Object::Reference(root_id));
        }
    }

    // 2. `/DR` (Default Resources) birleştirme — mevcut hedef kaynakları ezmeden.
    let merged_dr = merge_acroform_dr(
        writer,
        &dest_af_before,
        source_doc,
        src_af,
        same_document,
        src_clone_map,
        cloned_count,
    )?;

    // 3. `/DA`, `/Q`, `/NeedAppearances` birleştirme.
    let mut new_af_da: Option<Object> = None;
    let mut propagate_da: Option<Object> = None;
    if let Some(src_da) = src_af
        .and_then(|af| af.get(b"DA").ok())
        .and_then(|o| resolve_in_doc(source_doc, o))
    {
        match dest_af_before
            .get(b"DA")
            .ok()
            .and_then(|o| writer.resolve(o))
        {
            None => new_af_da = Some(src_da.clone()),
            Some(dest_da) if dest_da != src_da => propagate_da = Some(src_da.clone()),
            _ => {}
        }
    }

    let mut new_af_q: Option<Object> = None;
    let mut propagate_q: Option<Object> = None;
    if let Some(src_q) = src_af
        .and_then(|af| af.get(b"Q").ok())
        .and_then(|o| resolve_in_doc(source_doc, o))
    {
        match dest_af_before
            .get(b"Q")
            .ok()
            .and_then(|o| writer.resolve(o))
        {
            None => new_af_q = Some(src_q.clone()),
            Some(dest_q) if dest_q != src_q => propagate_q = Some(src_q.clone()),
            _ => {}
        }
    }

    let set_need_appearances = !dest_af_before.has(b"NeedAppearances")
        && src_af
            .and_then(|af| af.get(b"NeedAppearances").ok())
            .and_then(|o| resolve_in_doc(source_doc, o))
            .and_then(|o| o.as_bool().ok())
            == Some(true);

    // 4. `/CO` (Calculation Order) birleştirme.
    let mut updated_co: Option<Vec<Object>> = None;
    if !imported_co.is_empty() {
        let mut co = dest_af_before
            .get(b"CO")
            .ok()
            .and_then(|o| writer.resolve(o))
            .and_then(|o| o.as_array().ok())
            .cloned()
            .unwrap_or_default();
        let mut co_seen: HashSet<ObjectId> =
            co.iter().filter_map(|o| o.as_reference().ok()).collect();
        for &id in imported_co {
            if co_seen.insert(id) {
                co.push(Object::Reference(id));
            }
        }
        updated_co = Some(co);
    }

    // Hedef `/AcroForm`'u güncelle (mevcut `/SigFlags`, `/XFA` vb. korunur).
    writer.edit_dict(af_id, |af| {
        af.set("Fields", Object::Array(fields));
        if let Some(dr) = merged_dr {
            af.set("DR", Object::Dictionary(dr));
        }
        if let Some(da) = new_af_da {
            af.set("DA", da);
        }
        if let Some(q) = new_af_q {
            af.set("Q", q);
        }
        if set_need_appearances {
            af.set("NeedAppearances", Object::Boolean(true));
        }
        if let Some(co) = updated_co {
            af.set("CO", Object::Array(co));
        }
    })?;

    // Hedef `/AcroForm` farklı `/DA` veya `/Q` taşıyorsa, kendi `/DA`/`/Q`'su olmayan yeni kök
    // alanlara kaynak belgenin varsayılanını aktar.
    if propagate_da.is_some() || propagate_q.is_some() {
        for &root_id in new_roots {
            let needs_da =
                propagate_da.is_some() && writer.dict(root_id).is_some_and(|d| !d.has(b"DA"));
            let needs_q =
                propagate_q.is_some() && writer.dict(root_id).is_some_and(|d| !d.has(b"Q"));
            if needs_da || needs_q {
                writer.edit_dict(root_id, |dict| {
                    if needs_da {
                        if let Some(da) = &propagate_da {
                            dict.set("DA", da.clone());
                        }
                    }
                    if needs_q {
                        if let Some(q) = &propagate_q {
                            dict.set("Q", q.clone());
                        }
                    }
                })?;
            }
        }
    }

    Ok(())
}

fn merge_acroform_dr(
    writer: &mut FixupWriter,
    dest_af: &Dictionary,
    source_doc: &Document,
    src_af: Option<&Dictionary>,
    same_document: bool,
    src_clone_map: &mut HashMap<ObjectId, ObjectId>,
    cloned_count: &mut usize,
) -> Result<Option<Dictionary>, DocumentIoFailure> {
    let mut dest_dr = dest_af
        .get(b"DR")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_dict().ok())
        .cloned()
        .unwrap_or_default();
    let mut dr_changed = false;

    if !same_document {
        if let Some(src_dr) = src_af
            .and_then(|af| af.get(b"DR").ok())
            .and_then(|o| resolve_in_doc(source_doc, o))
            .and_then(|o| o.as_dict().ok())
        {
            for &subkey in DR_SUBDICT_KEYS {
                let Some(src_sub) = src_dr
                    .get(subkey)
                    .ok()
                    .and_then(|o| resolve_in_doc(source_doc, o))
                    .and_then(|o| o.as_dict().ok())
                else {
                    continue;
                };
                let mut dest_sub = dest_dr
                    .get(subkey)
                    .ok()
                    .and_then(|o| writer.resolve(o))
                    .and_then(|o| o.as_dict().ok())
                    .cloned()
                    .unwrap_or_default();
                let mut sub_changed = false;
                for (res_name, res_val) in src_sub.iter() {
                    if !dest_sub.has(res_name) {
                        let cloned = writer.clone_from_source(
                            source_doc,
                            res_val,
                            src_clone_map,
                            cloned_count,
                            0,
                        )?;
                        dest_sub.set(res_name.clone(), cloned);
                        sub_changed = true;
                    }
                }
                if sub_changed {
                    dest_dr.set(subkey.to_vec(), Object::Dictionary(dest_sub));
                    dr_changed = true;
                }
            }

            if !dest_dr.has(b"ProcSet") {
                if let Ok(proc_set) = src_dr.get(b"ProcSet") {
                    let cloned = writer.clone_from_source(
                        source_doc,
                        proc_set,
                        src_clone_map,
                        cloned_count,
                        0,
                    )?;
                    dest_dr.set("ProcSet", cloned);
                    dr_changed = true;
                }
            }
        }
    }

    // `/DR /Font` içinde en azından `/Helv` bulunmasını garanti et (PDFium doldurma sırasında
    // görünüm akışı üretmek için Helvetica'ya ihtiyaç duyabilir).
    let mut dest_fonts = dest_dr
        .get(b"Font")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_dict().ok())
        .cloned()
        .unwrap_or_default();
    if !dest_fonts.has(b"Helv") {
        let helv = writer.add(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        dest_fonts.set("Helv", Object::Reference(helv));
        dest_dr.set("Font", Object::Dictionary(dest_fonts));
        dr_changed = true;
    }

    Ok(dr_changed.then_some(dest_dr))
}

// ---------------------------------------------------------------------------
// Bağlantı hedefleri: adlandırılmış hedefler ve `/Dest` / `/A /GoTo` yeniden eşleme
// ---------------------------------------------------------------------------

#[derive(Default)]
struct NamedDestinations {
    /// `/Catalog /Dests` sözlüğünden (PDF 1.1 ad anahtarları).
    dict_dests: HashMap<Vec<u8>, Vec<Object>>,
    /// `/Catalog /Names /Dests` ad ağacından (PDF 1.2+ dize anahtarları).
    tree_dests: HashMap<Vec<u8>, Vec<Object>>,
}

impl NamedDestinations {
    fn lookup_string(&self, key: &[u8]) -> Option<&[Object]> {
        self.tree_dests
            .get(key)
            .or_else(|| self.dict_dests.get(key))
            .map(Vec::as_slice)
    }

    fn lookup_name(&self, key: &[u8]) -> Option<&[Object]> {
        self.dict_dests
            .get(key)
            .or_else(|| self.tree_dests.get(key))
            .map(Vec::as_slice)
    }
}

fn read_named_destinations(doc: &Document) -> NamedDestinations {
    let mut result = NamedDestinations::default();
    let Ok(catalog) = doc.catalog() else {
        return result;
    };

    // 1. PDF 1.1 `/Catalog /Dests` sözlüğü
    if let Some(dests_dict) = catalog
        .get(b"Dests")
        .ok()
        .and_then(|o| resolve_in_doc(doc, o))
        .and_then(|o| o.as_dict().ok())
    {
        for (key, value) in dests_dict.iter() {
            if result.dict_dests.len() >= MAX_NAMED_DESTS {
                break;
            }
            if let Some(arr) = extract_named_dest_array(doc, value) {
                result.dict_dests.insert(key.clone(), arr);
            }
        }
    }

    // 2. PDF 1.2+ `/Catalog /Names /Dests` ad ağacı
    if let Some(tree_root) = catalog
        .get(b"Names")
        .ok()
        .and_then(|o| resolve_in_doc(doc, o))
        .and_then(|o| o.as_dict().ok())
        .and_then(|names| names.get(b"Dests").ok())
    {
        let mut visited_nodes = HashSet::new();
        let mut node_count = 0usize;
        walk_dests_name_tree(
            doc,
            tree_root,
            0,
            &mut visited_nodes,
            &mut node_count,
            &mut result.tree_dests,
        );
    }

    result
}

fn extract_named_dest_array(doc: &Document, value: &Object) -> Option<Vec<Object>> {
    match resolve_in_doc(doc, value)? {
        Object::Array(arr) => Some(arr.clone()),
        Object::Dictionary(dict) => resolve_in_doc(doc, dict.get(b"D").ok()?)?
            .as_array()
            .ok()
            .cloned(),
        _ => None,
    }
}

fn walk_dests_name_tree(
    doc: &Document,
    node_obj: &Object,
    depth: usize,
    visited: &mut HashSet<ObjectId>,
    node_count: &mut usize,
    out: &mut HashMap<Vec<u8>, Vec<Object>>,
) {
    if depth > MAX_NAME_TREE_DEPTH
        || *node_count >= MAX_NAME_TREE_NODES
        || out.len() >= MAX_NAMED_DESTS
    {
        return;
    }
    if let Ok(id) = node_obj.as_reference() {
        if !visited.insert(id) {
            return;
        }
    }
    *node_count += 1;
    let Some(dict) = resolve_in_doc(doc, node_obj).and_then(|o| o.as_dict().ok()) else {
        return;
    };
    if let Some(names) = dict
        .get(b"Names")
        .ok()
        .and_then(|o| resolve_in_doc(doc, o))
        .and_then(|o| o.as_array().ok())
    {
        for pair in names.as_chunks::<2>().0 {
            if out.len() >= MAX_NAMED_DESTS {
                return;
            }
            let Some(key_bytes) = resolve_in_doc(doc, &pair[0]).and_then(|o| o.as_str().ok())
            else {
                continue;
            };
            if let Some(arr) = extract_named_dest_array(doc, &pair[1]) {
                out.insert(key_bytes.to_vec(), arr);
            }
        }
    }
    if let Some(kids) = dict
        .get(b"Kids")
        .ok()
        .and_then(|o| resolve_in_doc(doc, o))
        .and_then(|o| o.as_array().ok())
    {
        for kid in kids {
            walk_dests_name_tree(doc, kid, depth + 1, visited, node_count, out);
        }
    }
}

enum DestUpdate {
    Keep,
    SetExplicit(ObjectId, Vec<Object>),
    Clear,
}

struct LinkUpdatePlan {
    dest: DestUpdate,
    action_goto: DestUpdate,
}

impl LinkUpdatePlan {
    fn is_noop(&self) -> bool {
        matches!(self.dest, DestUpdate::Keep) && matches!(self.action_goto, DestUpdate::Keep)
    }

    fn remapped_target_page(&self) -> Option<ObjectId> {
        match (&self.dest, &self.action_goto) {
            (DestUpdate::SetExplicit(id, _), _) | (_, DestUpdate::SetExplicit(id, _)) => Some(*id),
            _ => None,
        }
    }
}

struct ResolvedDestSpec {
    src_page_idx: u32,
    tail: Vec<Object>,
}

fn extract_dest_spec(
    source: &Document,
    dest_obj: &Object,
    src_page_id_to_index: &HashMap<ObjectId, u32>,
    src_named_dests: &NamedDestinations,
) -> Option<ResolvedDestSpec> {
    let resolved = resolve_in_doc(source, dest_obj)?;
    let arr: &[Object] = match resolved {
        Object::Array(arr) => arr.as_slice(),
        Object::String(bytes, _) => src_named_dests.lookup_string(bytes)?,
        Object::Name(bytes) => src_named_dests.lookup_name(bytes)?,
        _ => return None,
    };
    let first = arr.first()?;
    let src_page_idx = match first {
        Object::Reference(page_id) => *src_page_id_to_index.get(page_id)?,
        Object::Integer(idx) => {
            let idx = u32::try_from(*idx).ok()?;
            if (idx as usize) < src_page_id_to_index.len() {
                idx
            } else {
                return None;
            }
        }
        _ => return None,
    };
    let tail = sanitize_dest_tail(source, &arr[1..]);
    Some(ResolvedDestSpec { src_page_idx, tail })
}

fn sanitize_dest_tail(source: &Document, raw_tail: &[Object]) -> Vec<Object> {
    let mut out = Vec::with_capacity(raw_tail.len());
    for item in raw_tail {
        match resolve_in_doc(source, item) {
            Some(Object::Name(n)) => out.push(Object::Name(n.clone())),
            Some(Object::Integer(i)) => out.push(Object::Integer(*i)),
            Some(Object::Real(r)) if r.is_finite() => out.push(Object::Real(*r)),
            _ => out.push(Object::Null),
        }
    }
    if out.is_empty() {
        out.push(Object::Name(b"Fit".to_vec()));
    }
    out
}

#[derive(Clone, Copy)]
struct SameDocPageLayout<'a> {
    temp_pages: &'a [ObjectId],
    at_index: usize,
    inserted: usize,
    replace_count: usize,
}

impl SameDocPageLayout<'_> {
    /// Aynı belgedeki orijinal 0-tabanlı `src_page_idx` sayfasının ekleme/değiştirme sonrası
    /// `temp_pages` içindeki güncel `ObjectId`'sini sayfa-indeksi aritmetiği ile bulur
    /// (hem artımlı kayıtta hem `WriteMode::Rewritten` tam yeniden yazımında çalışır).
    fn resolve_page_id(&self, src_page_idx: u32) -> Option<ObjectId> {
        let idx = src_page_idx as usize;
        let target_idx = if idx < self.at_index {
            idx
        } else if idx < self.at_index.saturating_add(self.replace_count) {
            let offset = idx - self.at_index;
            self.at_index + offset.min(self.inserted.saturating_sub(1))
        } else {
            idx.checked_sub(self.replace_count)?
                .checked_add(self.inserted)?
        };
        self.temp_pages.get(target_idx).copied()
    }
}

fn resolve_imported_target(
    spec: Option<ResolvedDestSpec>,
    batch_src_to_dst: &HashMap<u32, ObjectId>,
    first_imported_src_to_dst: &HashMap<u32, ObjectId>,
    same_doc_layout: Option<SameDocPageLayout<'_>>,
) -> DestUpdate {
    let Some(spec) = spec else {
        return DestUpdate::Clear;
    };
    if let Some(&new_dst_page_id) = batch_src_to_dst
        .get(&spec.src_page_idx)
        .or_else(|| first_imported_src_to_dst.get(&spec.src_page_idx))
    {
        return DestUpdate::SetExplicit(new_dst_page_id, spec.tail);
    }
    if let Some(layout) = same_doc_layout {
        if let Some(target_page_id) = layout.resolve_page_id(spec.src_page_idx) {
            return DestUpdate::SetExplicit(target_page_id, spec.tail);
        }
    }
    DestUpdate::Clear
}

fn plan_imported_link_update(
    source: &Document,
    src_link: &Dictionary,
    src_page_id_to_index: &HashMap<ObjectId, u32>,
    src_named_dests: &NamedDestinations,
    batch_src_to_dst: &HashMap<u32, ObjectId>,
    first_imported_src_to_dst: &HashMap<u32, ObjectId>,
    same_doc_layout: Option<SameDocPageLayout<'_>>,
) -> LinkUpdatePlan {
    let dest = match src_link.get(b"Dest") {
        Ok(src_dest) => {
            let spec = extract_dest_spec(source, src_dest, src_page_id_to_index, src_named_dests);
            resolve_imported_target(
                spec,
                batch_src_to_dst,
                first_imported_src_to_dst,
                same_doc_layout,
            )
        }
        Err(_) => DestUpdate::Keep,
    };

    let action_goto = match src_link
        .get(b"A")
        .ok()
        .and_then(|o| resolve_in_doc(source, o))
        .and_then(|o| o.as_dict().ok())
    {
        Some(action) => {
            let is_goto = action
                .get(b"S")
                .ok()
                .and_then(|s| resolve_in_doc(source, s))
                .and_then(|s| s.as_name().ok())
                .is_some_and(|s| s == b"GoTo");
            if is_goto {
                let spec = action.get(b"D").ok().and_then(|d| {
                    extract_dest_spec(source, d, src_page_id_to_index, src_named_dests)
                });
                resolve_imported_target(
                    spec,
                    batch_src_to_dst,
                    first_imported_src_to_dst,
                    same_doc_layout,
                )
            } else {
                // Harici eylemler (/URI, /GoToR, /Launch, /Named vb.) olduğu gibi korunur.
                DestUpdate::Keep
            }
        }
        None => DestUpdate::Keep,
    };

    LinkUpdatePlan { dest, action_goto }
}

fn build_explicit_dest_array(page_id: ObjectId, tail: &[Object]) -> Object {
    let mut arr = Vec::with_capacity(1 + tail.len());
    arr.push(Object::Reference(page_id));
    arr.extend(tail.iter().cloned());
    Object::Array(arr)
}

fn apply_link_plan(
    writer: &mut FixupWriter,
    link_id: ObjectId,
    dst_page_id: ObjectId,
    needs_p_fix: bool,
    plan: &LinkUpdatePlan,
) -> Result<(), DocumentIoFailure> {
    let existing_action = match &plan.action_goto {
        DestUpdate::SetExplicit(_, _) => writer
            .dict(link_id)
            .and_then(|d| d.get(b"A").ok())
            .and_then(|o| writer.resolve(o))
            .and_then(|o| o.as_dict().ok())
            .cloned(),
        _ => None,
    };

    writer.edit_dict(link_id, |link| {
        if needs_p_fix {
            link.set("P", Object::Reference(dst_page_id));
        }
        match &plan.dest {
            DestUpdate::Keep => {}
            DestUpdate::SetExplicit(page_id, tail) => {
                link.set("Dest", build_explicit_dest_array(*page_id, tail));
            }
            DestUpdate::Clear => {
                link.remove(b"Dest");
            }
        }
        match &plan.action_goto {
            DestUpdate::Keep => {}
            DestUpdate::SetExplicit(page_id, tail) => {
                let mut action = existing_action.unwrap_or_default();
                action.set("Type", Object::Name(b"Action".to_vec()));
                action.set("S", Object::Name(b"GoTo".to_vec()));
                action.set("D", build_explicit_dest_array(*page_id, tail));
                link.set("A", Object::Dictionary(action));
            }
            DestUpdate::Clear => {
                link.remove(b"A");
            }
        }
    })
}

fn remap_surviving_links_for_replaced_pages(
    writer: &mut FixupWriter,
    surviving_pages: &[(u32, ObjectId)],
    replaced_page_remap: &HashMap<ObjectId, ObjectId>,
    dst_page_id_to_index: &HashMap<ObjectId, u16>,
    expected_link_targets: &mut Vec<(u32, usize, u16)>,
) -> Result<(), DocumentIoFailure> {
    for &(page_idx, page_id) in surviving_pages {
        let mut annots = page_annots_cloned(writer, page_id);
        let mut annots_modified = false;

        let limit = annots.len().min(MAX_ANNOTS_PER_PAGE);
        for (annot_idx, annot_entry) in annots.iter_mut().take(limit).enumerate() {
            if !is_subtype_in_writer(writer, annot_entry, b"Link") {
                continue;
            }

            let Some(link_dict) = writer
                .resolve(annot_entry)
                .and_then(|o| o.as_dict().ok())
                .cloned()
            else {
                continue;
            };

            let remapped_dest = link_dict
                .get(b"Dest")
                .ok()
                .and_then(|o| writer.resolve(o))
                .and_then(|o| o.as_array().ok())
                .and_then(|arr| remap_dest_array_for_replaced(arr, replaced_page_remap));

            let remapped_action = link_dict
                .get(b"A")
                .ok()
                .and_then(|o| writer.resolve(o))
                .and_then(|o| o.as_dict().ok())
                .filter(|action| {
                    action
                        .get(b"S")
                        .ok()
                        .and_then(|s| writer.resolve(s))
                        .and_then(|s| s.as_name().ok())
                        .is_some_and(|s| s == b"GoTo")
                })
                .and_then(|action| {
                    let arr = action
                        .get(b"D")
                        .ok()
                        .and_then(|d| writer.resolve(d))
                        .and_then(|d| d.as_array().ok())?;
                    let (new_page_id, new_arr) =
                        remap_dest_array_for_replaced(arr, replaced_page_remap)?;
                    let mut updated_action = action.clone();
                    updated_action.set("D", Object::Array(new_arr));
                    Some((new_page_id, updated_action))
                });

            if remapped_dest.is_none() && remapped_action.is_none() {
                continue;
            }

            let link_id = match annot_entry {
                Object::Reference(id) => *id,
                Object::Dictionary(dict) => {
                    let fresh_id = writer.add(Object::Dictionary(dict.clone()));
                    *annot_entry = Object::Reference(fresh_id);
                    annots_modified = true;
                    fresh_id
                }
                _ => continue,
            };

            let target_page_id = remapped_dest
                .as_ref()
                .map(|(id, _)| *id)
                .or_else(|| remapped_action.as_ref().map(|(id, _)| *id));

            writer.edit_dict(link_id, |link| {
                if let Some((_, new_arr)) = remapped_dest {
                    link.set("Dest", Object::Array(new_arr));
                }
                if let Some((_, updated_action)) = remapped_action {
                    link.set("A", Object::Dictionary(updated_action));
                }
            })?;

            if expected_link_targets.len() < MAX_LINK_VERIFY_CHECKS {
                if let Some(target_id) = target_page_id {
                    if let Some(&target_idx) = dst_page_id_to_index.get(&target_id) {
                        expected_link_targets.push((page_idx, annot_idx, target_idx));
                    }
                }
            }
        }

        if annots_modified {
            writer.edit_dict(page_id, |page| {
                page.set("Annots", Object::Array(annots));
            })?;
        }
    }
    Ok(())
}

fn remap_dest_array_for_replaced(
    arr: &[Object],
    replaced_page_remap: &HashMap<ObjectId, ObjectId>,
) -> Option<(ObjectId, Vec<Object>)> {
    let old_page_id = arr.first()?.as_reference().ok()?;
    let &new_page_id = replaced_page_remap.get(&old_page_id)?;
    let mut updated = arr.to_vec();
    updated[0] = Object::Reference(new_page_id);
    Some((new_page_id, updated))
}

fn remap_dest_catalog_named_dests(
    writer: &mut FixupWriter,
    replaced_page_remap: &HashMap<ObjectId, ObjectId>,
) -> Result<(), DocumentIoFailure> {
    let catalog_id = writer.catalog_id()?;

    // 1. `/Catalog /Dests` sözlüğü
    if let Some(dests_entry) = writer
        .dict(catalog_id)
        .and_then(|c| c.get(b"Dests").ok())
        .cloned()
    {
        if let Some(mut dests_dict) = writer
            .resolve(&dests_entry)
            .and_then(|o| o.as_dict().ok())
            .cloned()
        {
            let mut changed = false;
            let keys: Vec<Vec<u8>> = dests_dict
                .iter()
                .take(MAX_NAMED_DESTS)
                .map(|(k, _)| k.clone())
                .collect();
            for key in keys {
                if let Ok(val) = dests_dict.get(&key).cloned() {
                    if let Some(updated_val) =
                        remap_named_dest_value(writer, &val, replaced_page_remap)
                    {
                        dests_dict.set(key, updated_val);
                        changed = true;
                    }
                }
            }
            if changed {
                match dests_entry.as_reference().ok() {
                    Some(dests_id) => writer.set(dests_id, Object::Dictionary(dests_dict)),
                    None => {
                        writer.edit_dict(catalog_id, |c| {
                            c.set("Dests", Object::Dictionary(dests_dict));
                        })?;
                    }
                }
            }
        }
    }

    // 2. `/Catalog /Names /Dests` ad ağacı
    let names_entry = writer
        .dict(catalog_id)
        .and_then(|c| c.get(b"Names").ok())
        .cloned();
    if let Some(names_obj) = names_entry {
        let names_ref = names_obj.as_reference().ok();
        let tree_root = writer
            .resolve(&names_obj)
            .and_then(|o| o.as_dict().ok())
            .and_then(|names| names.get(b"Dests").ok())
            .cloned();
        if let Some(root_obj) = tree_root {
            let mut visited = HashSet::new();
            let mut node_count = 0usize;
            if let Some(updated_inline) = remap_dests_tree_node(
                writer,
                &root_obj,
                replaced_page_remap,
                0,
                &mut visited,
                &mut node_count,
            )? {
                match names_ref {
                    Some(names_id) => {
                        writer.edit_dict(names_id, |names| {
                            names.set("Dests", Object::Dictionary(updated_inline));
                        })?;
                    }
                    None => {
                        let mut names_dict = writer
                            .resolve(&names_obj)
                            .and_then(|o| o.as_dict().ok())
                            .cloned()
                            .unwrap_or_default();
                        names_dict.set("Dests", Object::Dictionary(updated_inline));
                        writer.edit_dict(catalog_id, |c| {
                            c.set("Names", Object::Dictionary(names_dict));
                        })?;
                    }
                }
            }
        }
    }

    Ok(())
}

fn remap_named_dest_value(
    writer: &FixupWriter,
    val: &Object,
    replaced_page_remap: &HashMap<ObjectId, ObjectId>,
) -> Option<Object> {
    match writer.resolve(val)? {
        Object::Array(arr) => {
            let (_, updated) = remap_dest_array_for_replaced(arr, replaced_page_remap)?;
            Some(Object::Array(updated))
        }
        Object::Dictionary(dict) => {
            let arr = writer.resolve(dict.get(b"D").ok()?)?.as_array().ok()?;
            let (_, updated) = remap_dest_array_for_replaced(arr, replaced_page_remap)?;
            let mut new_dict = dict.clone();
            new_dict.set("D", Object::Array(updated));
            Some(Object::Dictionary(new_dict))
        }
        _ => None,
    }
}

fn remap_dests_tree_node(
    writer: &mut FixupWriter,
    node_obj: &Object,
    replaced_page_remap: &HashMap<ObjectId, ObjectId>,
    depth: usize,
    visited: &mut HashSet<ObjectId>,
    node_count: &mut usize,
) -> Result<Option<Dictionary>, DocumentIoFailure> {
    if depth > MAX_NAME_TREE_DEPTH || *node_count >= MAX_NAME_TREE_NODES {
        return Ok(None);
    }
    let node_ref = node_obj.as_reference().ok();
    if let Some(id) = node_ref {
        if !visited.insert(id) {
            return Ok(None);
        }
    }
    *node_count += 1;

    let Some(mut dict) = writer
        .resolve(node_obj)
        .and_then(|o| o.as_dict().ok())
        .cloned()
    else {
        return Ok(None);
    };

    let mut dict_changed = false;
    if let Some(mut names) = dict
        .get(b"Names")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_array().ok())
        .cloned()
    {
        let mut names_changed = false;
        for pair in names
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .take(MAX_NAMED_DESTS)
        {
            if let Some(updated_val) = remap_named_dest_value(writer, &pair[1], replaced_page_remap)
            {
                pair[1] = updated_val;
                names_changed = true;
            }
        }
        if names_changed {
            dict.set("Names", Object::Array(names));
            dict_changed = true;
        }
    }

    if let Some(mut kids) = dict
        .get(b"Kids")
        .ok()
        .and_then(|o| writer.resolve(o))
        .and_then(|o| o.as_array().ok())
        .cloned()
    {
        let mut kids_changed = false;
        for kid in &mut kids {
            if let Some(updated_inline) = remap_dests_tree_node(
                writer,
                kid,
                replaced_page_remap,
                depth + 1,
                visited,
                node_count,
            )? {
                *kid = Object::Dictionary(updated_inline);
                kids_changed = true;
            }
        }
        if kids_changed {
            dict.set("Kids", Object::Array(kids));
            dict_changed = true;
        }
    }

    if dict_changed {
        if let Some(id) = node_ref {
            writer.set(id, Object::Dictionary(dict));
            return Ok(None);
        }
        return Ok(Some(dict));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forms::fill::{fill_form_fields_report, FormFieldEdit, FormFieldValue};
    use crate::forms::{
        read_form_info, read_page_form_fields, FormFieldKind, FormInfo, FormType, FormWidgetData,
    };
    use crate::manipulation::import_pages_report;
    use lopdf::{Stream, StringFormat};
    use pdfium_render::prelude::*;
    use std::fs;

    fn str_lit(s: &str) -> Object {
        Object::String(s.as_bytes().to_vec(), StringFormat::Literal)
    }

    fn name_obj(s: &str) -> Object {
        Object::Name(s.as_bytes().to_vec())
    }

    fn rect(r: [f32; 4]) -> Object {
        Object::Array(r.iter().map(|&v| Object::Real(v)).collect())
    }

    fn on_off_ap(doc: &mut Document, on: &str) -> Object {
        let on_ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect([0.0, 0.0, 16.0, 16.0]),
            },
            b"0 g 2 2 12 12 re f".to_vec(),
        ));
        let off_ap = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Form",
                "BBox" => rect([0.0, 0.0, 16.0, 16.0]),
            },
            Vec::new(),
        ));
        Object::Dictionary(dictionary! {
            "N" => dictionary! {
                on => on_ap,
                "Off" => off_ap,
            }
        })
    }

    fn make_link_annot(
        doc: &mut Document,
        page_id: ObjectId,
        r: [f32; 4],
        extra: Dictionary,
    ) -> ObjectId {
        let mut dict = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => rect(r),
            "Border" => vec![0.into(), 0.into(), 0.into()],
            "P" => page_id,
        };
        for (k, v) in extra.iter() {
            dict.set(k.clone(), v.clone());
        }
        doc.add_object(dict)
    }

    fn read_pdfium_links(path: &Path, page_idx: u16) -> Vec<(Option<u16>, Option<String>, String)> {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let doc = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|e| e.to_string())?;
            let page = doc.pages().get(page_idx).map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            for annot in page.annotations().iter() {
                let PdfPageAnnotation::Link(ref link_annot) = annot else {
                    continue;
                };
                let link = link_annot.link().map_err(|e| e.to_string())?;
                let describe = |dest: Option<PdfDestination<'_>>| -> (Option<u16>, String) {
                    let target_page = dest.as_ref().and_then(|d| d.page_index().ok());
                    let view = dest
                        .as_ref()
                        .and_then(|d| d.view_settings().ok())
                        .map(|v| format!("{v:?}"))
                        .unwrap_or_else(|| "None".to_string());
                    (target_page, view)
                };
                let direct_dest = link.destination();
                let (target_page, uri, view) = match link.action() {
                    Some(PdfAction::LocalDestination(local)) => {
                        let (tp, v) = describe(local.destination().ok().or(direct_dest));
                        (tp, None, v)
                    }
                    Some(PdfAction::Uri(u)) => {
                        let (tp, v) = describe(direct_dest);
                        (tp, u.uri().ok(), v)
                    }
                    Some(PdfAction::RemoteDestination(_)) => {
                        let (tp, v) = describe(direct_dest);
                        (tp, Some("<GoToR>".to_string()), v)
                    }
                    _ => {
                        let (tp, v) = describe(direct_dest);
                        (tp, None, v)
                    }
                };
                out.push((target_page, uri, view));
            }
            Ok(out)
        })
        .unwrap()
    }

    fn read_fields(path: &Path, page_idx: u32) -> (FormInfo, Vec<FormWidgetData>) {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let doc = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|e| e.to_string())?;
            let info = read_form_info(&doc);
            let fields = read_page_form_fields(&doc, page_idx).map_err(|e| format!("{e:?}"))?;
            Ok((info, fields))
        })
        .unwrap()
    }

    fn by_name<'a>(widgets: &'a [FormWidgetData], name: &str) -> Vec<&'a FormWidgetData> {
        widgets.iter().filter(|w| w.field_name == name).collect()
    }

    fn run_import(
        target: &Path,
        source: Option<&Path>,
        source_pages: Vec<u32>,
        at_index: u32,
        replace_count: u32,
    ) -> Result<(), String> {
        import_pages_report(
            target.to_string_lossy().to_string(),
            source.map(Path::to_path_buf),
            source_pages,
            at_index,
            replace_count,
            None,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn save_plain_pdf(path: &Path, page_count: usize) {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::new();
        for _ in 0..page_count {
            let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
            let p = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]),
                "Contents" => content,
            });
            kids.push(Object::Reference(p));
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_count as i64,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }

    fn build_rich_three_page_form_and_link_pdf(
        path: &Path,
        with_custom_font: bool,
        with_sig_placeholder: bool,
    ) {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let p0 = doc.new_object_id();
        let p1 = doc.new_object_id();
        let p2 = doc.new_object_id();

        let helv = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let tiro = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Times-Roman",
            "Encoding" => "WinAnsiEncoding",
        });
        let custom_f = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Courier",
            "Encoding" => "WinAnsiEncoding",
        });

        // Page 0 widgets:
        // 1. Text field `name`
        let w_name = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Tx", "T" => str_lit("name"), "V" => str_lit("Ada"),
            "Rect" => rect([50.0, 700.0, 250.0, 720.0]), "F" => 4, "P" => p0,
            "DA" => str_lit("/Helv 10 Tf 0 g"),
        });
        // 2. Checkbox `agree`
        let ap_agree = on_off_ap(&mut doc, "Yes");
        let w_agree = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Btn", "T" => str_lit("agree"), "V" => "Yes", "AS" => "Yes",
            "AP" => ap_agree, "Rect" => rect([50.0, 660.0, 66.0, 676.0]), "F" => 4, "P" => p0,
        });
        // 3. Radio group `color` (Red on p0, Blue on p0)
        let radio_parent = doc.new_object_id();
        let ap_red = on_off_ap(&mut doc, "Red");
        let ap_blue = on_off_ap(&mut doc, "Blue");
        let w_red = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "Parent" => radio_parent, "AP" => ap_red, "AS" => "Red",
            "Rect" => rect([50.0, 620.0, 66.0, 636.0]), "F" => 4, "P" => p0,
        });
        let w_blue = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "Parent" => radio_parent, "AP" => ap_blue, "AS" => "Off",
            "Rect" => rect([80.0, 620.0, 96.0, 636.0]), "F" => 4, "P" => p0,
        });
        doc.objects.insert(
            radio_parent,
            Object::Dictionary(dictionary! {
                "FT" => "Btn", "T" => str_lit("color"), "Ff" => (1 << 15) | (1 << 14),
                "V" => "Red", "Kids" => vec![Object::Reference(w_red), Object::Reference(w_blue)],
            }),
        );
        // 4. Hierarchical cross-page tree: `addr` -> `addr.city` (p0) & `addr.zip` (p1)
        let addr_root = doc.new_object_id();
        let w_city = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Tx", "T" => str_lit("city"), "V" => str_lit("Istanbul"),
            "Parent" => addr_root,
            "Rect" => rect([50.0, 580.0, 200.0, 600.0]), "F" => 4, "P" => p0,
            "DA" => str_lit("/Helv 10 Tf 0 g"),
        });
        let w_zip = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Tx", "T" => str_lit("zip"), "V" => str_lit("34000"),
            "Parent" => addr_root,
            "Rect" => rect([50.0, 580.0, 150.0, 600.0]), "F" => 4, "P" => p1,
            "DA" => str_lit("/Helv 10 Tf 0 g"),
        });
        doc.objects.insert(
            addr_root,
            Object::Dictionary(dictionary! {
                "T" => str_lit("addr"),
                "Kids" => vec![Object::Reference(w_city), Object::Reference(w_zip)],
            }),
        );
        // 5. ComboBox `country` + PushButton `btn` + Unsigned Signature placeholder `sig_slot`
        let w_country = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Ch", "T" => str_lit("country"), "Ff" => 1 << 17,
            "Opt" => vec![str_lit("TR"), str_lit("DE")], "V" => str_lit("TR"),
            "Rect" => rect([50.0, 540.0, 200.0, 560.0]), "F" => 4, "P" => p0,
            "DA" => str_lit("/Helv 10 Tf 0 g"),
        });
        let w_btn = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Btn", "T" => str_lit("btn"), "Ff" => 1 << 16,
            "MK" => dictionary! { "CA" => str_lit("Submit") },
            "Rect" => rect([50.0, 500.0, 130.0, 520.0]), "F" => 4, "P" => p0,
        });
        let w_sig = with_sig_placeholder.then(|| {
            doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Sig", "T" => str_lit("sig_slot"),
                "Rect" => rect([50.0, 450.0, 200.0, 480.0]), "F" => 4, "P" => p0,
            })
        });
        // 6. Cross-page radio `spread_radio` (opt1 on p0, opt2 on p2) -> tests partial import pruning!
        let spread_parent = doc.new_object_id();
        let ap_o1 = on_off_ap(&mut doc, "Opt1");
        let ap_o2 = on_off_ap(&mut doc, "Opt2");
        let w_o1 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "Parent" => spread_parent, "AP" => ap_o1, "AS" => "Opt1",
            "Rect" => rect([260.0, 620.0, 276.0, 636.0]), "F" => 4, "P" => p0,
        });
        let w_o2 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "Parent" => spread_parent, "AP" => ap_o2, "AS" => "Off",
            "Rect" => rect([260.0, 620.0, 276.0, 636.0]), "F" => 4, "P" => p2,
        });
        doc.objects.insert(
            spread_parent,
            Object::Dictionary(dictionary! {
                "FT" => "Btn", "T" => str_lit("spread_radio"), "Ff" => (1 << 15) | (1 << 14),
                "V" => "Opt1", "Kids" => vec![Object::Reference(w_o1), Object::Reference(w_o2)],
            }),
        );
        // 7. Calculated field `total` on p1 (in `/CO`) + ListBox `tags` on p1
        let w_total = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Tx", "T" => str_lit("total"), "V" => str_lit("100"),
            "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p1,
            "DA" => str_lit("/Helv 10 Tf 0 g"),
        });
        let w_tags = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Ch", "T" => str_lit("tags"), "Ff" => 1 << 21,
            "Opt" => vec![str_lit("Alpha"), str_lit("Beta")],
            "Rect" => rect([50.0, 640.0, 200.0, 690.0]), "F" => 4, "P" => p1,
            "DA" => str_lit("/Helv 10 Tf 0 g"),
        });
        // 8. Page 2 text field `footer_note`
        let w_footer = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Tx", "T" => str_lit("footer_note"), "V" => str_lit("End"),
            "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p2,
            "DA" => str_lit("/Helv 10 Tf 0 g"),
        });

        // Links on Page 0:
        // L0: Explicit /Dest to p1 with /XYZ 10 200 1.5
        let l0_explicit = make_link_annot(
            &mut doc,
            p0,
            [300.0, 700.0, 400.0, 720.0],
            dictionary! {
                "Dest" => vec![p1.into(), "XYZ".into(), Object::Real(10.0), Object::Real(200.0), Object::Real(1.5)],
            },
        );
        // L1: /A /GoTo to p1 with /FitH 500
        let l1_goto = make_link_annot(
            &mut doc,
            p0,
            [300.0, 660.0, 400.0, 680.0],
            dictionary! {
                "A" => dictionary! {
                    "S" => "GoTo",
                    "D" => vec![p1.into(), "FitH".into(), Object::Real(500.0)],
                },
            },
        );
        // L2: Named /Dest (sec_p1) via /Names /Dests -> p1
        let l2_named_str = make_link_annot(
            &mut doc,
            p0,
            [300.0, 620.0, 400.0, 640.0],
            dictionary! { "Dest" => str_lit("sec_p1") },
        );
        // L3: /A /GoTo with named /D (sec_p1) -> p1
        let l3_goto_named = make_link_annot(
            &mut doc,
            p0,
            [300.0, 580.0, 400.0, 600.0],
            dictionary! {
                "A" => dictionary! { "S" => "GoTo", "D" => str_lit("sec_p1") },
            },
        );
        // L4: Explicit /Dest to p2 (non-imported when importing [0, 1])
        let l4_to_p2 = make_link_annot(
            &mut doc,
            p0,
            [300.0, 540.0, 400.0, 560.0],
            dictionary! { "Dest" => vec![p2.into(), "Fit".into()] },
        );
        // L5: External /URI
        let l5_uri = make_link_annot(
            &mut doc,
            p0,
            [300.0, 500.0, 400.0, 520.0],
            dictionary! {
                "A" => dictionary! { "S" => "URI", "URI" => str_lit("https://example.com/keep") },
            },
        );
        // L6: Remote /GoToR
        let l6_gotor = make_link_annot(
            &mut doc,
            p0,
            [300.0, 460.0, 400.0, 480.0],
            dictionary! {
                "A" => dictionary! {
                    "S" => "GoToR",
                    "F" => str_lit("other.pdf"),
                    "D" => vec![0.into(), "Fit".into()],
                },
            },
        );

        // Link on Page 1: PDF 1.1 /Dests /p0_top -> p0
        let l_p1_back = make_link_annot(
            &mut doc,
            p1,
            [300.0, 700.0, 400.0, 720.0],
            dictionary! { "Dest" => name_obj("p0_top") },
        );

        let c0 = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let c1 = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let c2 = doc.add_object(Stream::new(dictionary! {}, Vec::new()));

        let mut p0_annots: Vec<Object> = vec![
            w_name.into(),
            w_agree.into(),
            w_red.into(),
            w_blue.into(),
            w_city.into(),
            w_country.into(),
            w_btn.into(),
        ];
        if let Some(sig) = w_sig {
            p0_annots.push(sig.into());
        }
        p0_annots.extend([
            w_o1.into(),
            l0_explicit.into(),
            l1_goto.into(),
            l2_named_str.into(),
            l3_goto_named.into(),
            l4_to_p2.into(),
            l5_uri.into(),
            l6_gotor.into(),
        ]);

        doc.objects.insert(
            p0,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c0,
                "Annots" => p0_annots,
            }),
        );
        doc.objects.insert(
            p1,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c1,
                "Annots" => vec![w_zip.into(), w_total.into(), w_tags.into(), l_p1_back.into()],
            }),
        );
        doc.objects.insert(
            p2,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c2,
                "Annots" => vec![w_o2.into(), w_footer.into()],
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p0.into(), p1.into(), p2.into()],
                "Count" => 3,
            }),
        );

        let mut font_dict = dictionary! { "Helv" => helv };
        if with_custom_font {
            font_dict.set("TiRo", tiro);
            font_dict.set("CustomF", custom_f);
        }
        let mut af_fields: Vec<Object> = vec![
            w_name.into(),
            w_agree.into(),
            radio_parent.into(),
            addr_root.into(),
            w_country.into(),
            w_btn.into(),
        ];
        if let Some(sig) = w_sig {
            af_fields.push(sig.into());
        }
        af_fields.extend([
            spread_parent.into(),
            w_total.into(),
            w_tags.into(),
            w_footer.into(),
        ]);
        let acroform = doc.add_object(dictionary! {
            "Fields" => af_fields,
            "DR" => dictionary! { "Font" => font_dict },
            "DA" => str_lit(if with_custom_font { "/TiRo 11 Tf 0 0 1 rg" } else { "/Helv 10 Tf 0 g" }),
            "Q" => 1,
            "NeedAppearances" => true,
            "CO" => vec![Object::Reference(w_total)],
        });

        let dests_leaf = doc.add_object(dictionary! {
            "Names" => vec![
                str_lit("sec_p1"),
                Object::Dictionary(dictionary! {
                    "D" => vec![p1.into(), "Fit".into()],
                }),
            ],
        });
        let dests_v11 = doc.add_object(dictionary! {
            "p0_top" => vec![p0.into(), "Fit".into()],
        });

        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "AcroForm" => acroform,
            "Dests" => dests_v11,
            "Names" => dictionary! { "Dests" => dests_leaf },
        });
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }

    #[test]
    fn same_doc_duplicate_registers_forms_remaps_links_and_stays_fillable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doc.pdf");
        build_rich_three_page_form_and_link_pdf(&path, false, true);
        let original = fs::read(&path).unwrap();

        // Duplicate pages [0, 1] at index 2 -> [P0, P1, DupP0, DupP1, P2].
        run_import(&path, None, vec![0, 1], 2, 0).unwrap();

        let saved = fs::read(&path).unwrap();
        assert!(
            saved.starts_with(&original),
            "same-doc duplicate must preserve original bytes incrementally"
        );
        assert_eq!(find_xref_inconsistency(&saved), None);

        // Verify PDFium reads all original and disambiguated duplicated fields.
        let (info, p0_fields) = read_fields(&path, 0);
        assert_eq!(info.form_type, FormType::AcroForm);
        assert_eq!(by_name(&p0_fields, "name")[0].value.as_deref(), Some("Ada"));
        assert_eq!(
            by_name(&p0_fields, "addr.city")[0].value.as_deref(),
            Some("Istanbul")
        );

        let (_, dup_p0_fields) = read_fields(&path, 2);
        assert_eq!(
            by_name(&dup_p0_fields, "name_2")[0].value.as_deref(),
            Some("Ada")
        );
        assert_eq!(by_name(&dup_p0_fields, "agree_2")[0].checked, Some(true));
        let dup_radios = by_name(&dup_p0_fields, "color_2");
        assert_eq!(dup_radios.len(), 2);
        assert_eq!(
            dup_radios.iter().map(|w| w.checked).collect::<Vec<_>>(),
            vec![Some(true), Some(false)]
        );
        assert_eq!(
            by_name(&dup_p0_fields, "addr_2.city")[0].value.as_deref(),
            Some("Istanbul")
        );
        assert_eq!(
            by_name(&dup_p0_fields, "country_2")[0].kind,
            FormFieldKind::ComboBox
        );
        assert_eq!(
            by_name(&dup_p0_fields, "btn_2")[0].kind,
            FormFieldKind::PushButton
        );
        assert_eq!(
            by_name(&dup_p0_fields, "sig_slot_2")[0].kind,
            FormFieldKind::Signature
        );

        let (_, dup_p1_fields) = read_fields(&path, 3);
        assert_eq!(
            by_name(&dup_p1_fields, "addr_2.zip")[0].value.as_deref(),
            Some("34000")
        );
        assert_eq!(
            by_name(&dup_p1_fields, "total_2")[0].value.as_deref(),
            Some("100")
        );
        assert_eq!(
            by_name(&dup_p1_fields, "tags_2")[0].kind,
            FormFieldKind::ListBox
        );

        // Fill duplicated fields via PDFium and ensure originals are completely independent!
        let name2_annot = by_name(&dup_p0_fields, "name_2")[0].annot_index;
        let blue2_annot = dup_radios[1].annot_index;
        let zip2_annot = by_name(&dup_p1_fields, "addr_2.zip")[0].annot_index;
        fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![
                FormFieldEdit {
                    page_index: 2,
                    annot_index: name2_annot,
                    field_name: "name_2".into(),
                    value: FormFieldValue::Text {
                        text: "Grace".into(),
                    },
                },
                FormFieldEdit {
                    page_index: 2,
                    annot_index: blue2_annot,
                    field_name: "color_2".into(),
                    value: FormFieldValue::Radio,
                },
                FormFieldEdit {
                    page_index: 3,
                    annot_index: zip2_annot,
                    field_name: "addr_2.zip".into(),
                    value: FormFieldValue::Text {
                        text: "94043".into(),
                    },
                },
            ],
            None,
        )
        .unwrap();

        let (_, p0_after) = read_fields(&path, 0);
        let (_, p1_after) = read_fields(&path, 1);
        let (_, dup_p0_after) = read_fields(&path, 2);
        let (_, dup_p1_after) = read_fields(&path, 3);
        assert_eq!(by_name(&p0_after, "name")[0].value.as_deref(), Some("Ada"));
        assert_eq!(
            by_name(&p0_after, "color")
                .iter()
                .map(|w| w.checked)
                .collect::<Vec<_>>(),
            vec![Some(true), Some(false)]
        );
        assert_eq!(
            by_name(&p1_after, "addr.zip")[0].value.as_deref(),
            Some("34000")
        );
        assert_eq!(
            by_name(&dup_p0_after, "name_2")[0].value.as_deref(),
            Some("Grace")
        );
        assert_eq!(
            by_name(&dup_p0_after, "color_2")
                .iter()
                .map(|w| w.checked)
                .collect::<Vec<_>>(),
            vec![Some(false), Some(true)]
        );
        assert_eq!(
            by_name(&dup_p1_after, "addr_2.zip")[0].value.as_deref(),
            Some("94043")
        );

        // Verify PDFium link targets on DupP0 (page 2), DupP1 (page 3), and original P0 (page 0).
        let dup_p0_links = read_pdfium_links(&path, 2);
        assert_eq!(dup_p0_links.len(), 7);
        assert_eq!(dup_p0_links[0].0, Some(3)); // Explicit /Dest -> DupP1
        assert!(
            dup_p0_links[0].2.contains("SpecificCoordinatesAndZoom"),
            "XYZ view must be preserved: {}",
            dup_p0_links[0].2
        );
        assert_eq!(dup_p0_links[1].0, Some(3)); // /A /GoTo -> DupP1
        assert!(
            dup_p0_links[1].2.contains("FitPageHorizontallyToWindow"),
            "FitH view must be preserved: {}",
            dup_p0_links[1].2
        );
        assert_eq!(dup_p0_links[2].0, Some(3)); // Named /Dest (sec_p1) -> DupP1
        assert_eq!(dup_p0_links[3].0, Some(3)); // /A /GoTo named (sec_p1) -> DupP1
        assert_eq!(dup_p0_links[4].0, Some(4)); // Non-duplicated P2 still lives at index 4!
        assert_eq!(
            dup_p0_links[5].1.as_deref(),
            Some("https://example.com/keep")
        );
        assert_eq!(dup_p0_links[6].1.as_deref(), Some("<GoToR>"));

        let dup_p1_links = read_pdfium_links(&path, 3);
        assert_eq!(dup_p1_links.len(), 1);
        assert_eq!(dup_p1_links[0].0, Some(2)); // PDF 1.1 /Dests /p0_top -> DupP0

        let orig_p0_links = read_pdfium_links(&path, 0);
        assert_eq!(orig_p0_links[0].0, Some(1));
        assert_eq!(orig_p0_links[4].0, Some(4));
    }

    #[test]
    fn same_doc_duplicate_same_page_twice_isolates_copies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("self-dup.pdf");
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let p0 = doc.new_object_id();
        let helv = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        let w = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget",
            "FT" => "Tx", "T" => str_lit("item"), "V" => str_lit("v0"),
            "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p0,
            "DA" => str_lit("/Helv 10 Tf 0 g"),
        });
        let self_link = make_link_annot(
            &mut doc,
            p0,
            [250.0, 700.0, 350.0, 720.0],
            dictionary! { "Dest" => vec![p0.into(), "Fit".into()] },
        );
        let c0 = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        doc.objects.insert(
            p0,
            Object::Dictionary(dictionary! {
                "Type" => "Page", "Parent" => pages_id,
                "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c0,
                "Annots" => vec![w.into(), self_link.into()],
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![p0.into()], "Count" => 1 },
            ),
        );
        let af = doc.add_object(dictionary! {
            "Fields" => vec![w.into()],
            "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv } },
        });
        let cat = doc
            .add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id, "AcroForm" => af });
        doc.trailer.set("Root", cat);
        doc.save(&path).unwrap();

        run_import(&path, None, vec![0, 0], 1, 0).unwrap();

        let (_, f0) = read_fields(&path, 0);
        let (_, f1) = read_fields(&path, 1);
        let (_, f2) = read_fields(&path, 2);
        assert_eq!(f0[0].field_name, "item");
        assert_eq!(f1[0].field_name, "item_2");
        assert_eq!(f2[0].field_name, "item_3");

        // Self-links point to each copy's own page.
        assert_eq!(read_pdfium_links(&path, 0)[0].0, Some(0));
        assert_eq!(read_pdfium_links(&path, 1)[0].0, Some(1));
        assert_eq!(read_pdfium_links(&path, 2)[0].0, Some(2));

        // Filling item_2 does not alter item or item_3.
        fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![FormFieldEdit {
                page_index: 1,
                annot_index: f1[0].annot_index,
                field_name: "item_2".into(),
                value: FormFieldValue::Text {
                    text: "edited".into(),
                },
            }],
            None,
        )
        .unwrap();
        assert_eq!(read_fields(&path, 0).1[0].value.as_deref(), Some("v0"));
        assert_eq!(read_fields(&path, 1).1[0].value.as_deref(), Some("edited"));
        assert_eq!(read_fields(&path, 2).1[0].value.as_deref(), Some("v0"));
    }

    #[test]
    fn cross_doc_insert_into_plain_pdf_creates_acroform_merges_dr_and_remaps_links() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest-plain.pdf");
        let source = dir.path().join("source-rich.pdf");
        save_plain_pdf(&dest, 1);
        build_rich_three_page_form_and_link_pdf(&source, true, true);
        let original = fs::read(&dest).unwrap();

        // Insert pages [0, 1] of 3-page source at index 1 (leaving source page 2 unimported!).
        run_import(&dest, Some(&source), vec![0, 1], 1, 0).unwrap();

        let saved = fs::read(&dest).unwrap();
        assert!(saved.starts_with(&original));
        assert_eq!(find_xref_inconsistency(&saved), None);

        // Verify AcroForm properties in lopdf: /DR (/TiRo, /CustomF, /Helv), /DA, /Q, /NeedAppearances, /CO.
        let loaded = Document::load_mem(&saved).unwrap();
        let af = resolve_in_doc(&loaded, loaded.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        let dr_fonts = resolve_in_doc(
            &loaded,
            resolve_in_doc(&loaded, af.get(b"DR").unwrap())
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Font")
                .unwrap(),
        )
        .unwrap()
        .as_dict()
        .unwrap();
        assert!(dr_fonts.has(b"Helv"));
        assert!(dr_fonts.has(b"TiRo"));
        assert!(dr_fonts.has(b"CustomF"));
        assert_eq!(
            resolve_in_doc(&loaded, af.get(b"Q").unwrap())
                .unwrap()
                .as_i64()
                .unwrap(),
            1
        );
        assert!(resolve_in_doc(&loaded, af.get(b"NeedAppearances").unwrap())
            .unwrap()
            .as_bool()
            .unwrap());
        let co = resolve_in_doc(&loaded, af.get(b"CO").unwrap())
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(co.len(), 1);
        let co_field = loaded
            .get_dictionary(co[0].as_reference().unwrap())
            .unwrap();
        assert_eq!(
            lopdf::decode_text_string(co_field.get(b"T").unwrap()).unwrap(),
            "total"
        );

        // Verify partial cross-page radio `spread_radio` pruned its unimported page-2 kid!
        let fields_arr = resolve_in_doc(&loaded, af.get(b"Fields").unwrap())
            .unwrap()
            .as_array()
            .unwrap();
        let spread_obj = fields_arr
            .iter()
            .filter_map(|o| o.as_reference().ok())
            .find(|&id| {
                loaded
                    .get_dictionary(id)
                    .ok()
                    .and_then(|d| d.get(b"T").ok())
                    .and_then(|t| lopdf::decode_text_string(t).ok())
                    .as_deref()
                    == Some("spread_radio")
            })
            .expect("spread_radio must be registered");
        let spread_kids = loaded
            .get_dictionary(spread_obj)
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(
            spread_kids.len(),
            1,
            "unimported page-2 radio kid must be pruned"
        );

        // Verify PDFium reads and fills imported fields!
        let (info, p1_fields) = read_fields(&dest, 1);
        assert_eq!(info.form_type, FormType::AcroForm);
        let name_w = by_name(&p1_fields, "name")[0];
        assert_eq!(name_w.value.as_deref(), Some("Ada"));
        fill_form_fields_report(
            dest.to_string_lossy().to_string(),
            vec![FormFieldEdit {
                page_index: 1,
                annot_index: name_w.annot_index,
                field_name: "name".into(),
                value: FormFieldValue::Text {
                    text: "Filled".into(),
                },
            }],
            None,
        )
        .unwrap();
        assert_eq!(
            by_name(&read_fields(&dest, 1).1, "name")[0]
                .value
                .as_deref(),
            Some("Filled")
        );

        // Verify PDFium links on imported page 1 (source page 0) and page 2 (source page 1):
        let p1_links = read_pdfium_links(&dest, 1);
        assert_eq!(p1_links.len(), 7);
        assert_eq!(p1_links[0].0, Some(2)); // Explicit /Dest -> dest page 2
        assert_eq!(p1_links[1].0, Some(2)); // /A /GoTo -> dest page 2
        assert_eq!(p1_links[2].0, Some(2)); // Named /Dest (sec_p1) -> dest page 2
        assert_eq!(p1_links[3].0, Some(2)); // /A /GoTo named (sec_p1) -> dest page 2
        assert_eq!(p1_links[4].0, None); // Link to unimported source page 2 cleared safely!
        assert_eq!(p1_links[5].1.as_deref(), Some("https://example.com/keep"));
        assert_eq!(p1_links[6].1.as_deref(), Some("<GoToR>"));

        let p2_links = read_pdfium_links(&dest, 2);
        assert_eq!(p2_links.len(), 1);
        assert_eq!(p2_links[0].0, Some(1)); // PDF 1.1 /Dests /p0_top -> dest page 1
    }

    #[test]
    fn cross_doc_insert_with_existing_acroform_merges_resources_and_disambiguates_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest-form.pdf");
        let source = dir.path().join("src-form.pdf");

        // Build dest with /AcroForm: `name`, `dest_calc` in /CO, /DR /Font { /Helv }, /DA "/Helv 12 Tf 0 g", /Q 0
        {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let p0 = doc.new_object_id();
            let helv = doc.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            });
            let w_name = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("name"), "V" => str_lit("DestVal"),
                "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p0,
                "DA" => str_lit("/Helv 12 Tf 0 g"),
            });
            let w_calc = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("dest_calc"), "V" => str_lit("10"),
                "Rect" => rect([50.0, 660.0, 200.0, 680.0]), "F" => 4, "P" => p0,
                "DA" => str_lit("/Helv 12 Tf 0 g"),
            });
            let c0 = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
            doc.objects.insert(
                p0,
                Object::Dictionary(dictionary! {
                    "Type" => "Page", "Parent" => pages_id,
                    "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c0,
                    "Annots" => vec![w_name.into(), w_calc.into()],
                }),
            );
            doc.objects.insert(
                pages_id,
                Object::Dictionary(
                    dictionary! { "Type" => "Pages", "Kids" => vec![p0.into()], "Count" => 1 },
                ),
            );
            let af = doc.add_object(dictionary! {
                "Fields" => vec![w_name.into(), w_calc.into()],
                "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv } },
                "DA" => str_lit("/Helv 12 Tf 0 g"),
                "Q" => 0,
                "CO" => vec![w_calc.into()],
            });
            let cat = doc.add_object(
                dictionary! { "Type" => "Catalog", "Pages" => pages_id, "AcroForm" => af },
            );
            doc.trailer.set("Root", cat);
            doc.save(&dest).unwrap();
        }

        // Build source with colliding `name` (relying on source /AcroForm /DA & /Q), `email`, `src_calc` in /CO, /DR /Font { /Helv, /Cour }
        {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let p0 = doc.new_object_id();
            let helv = doc.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            });
            let cour = doc.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier",
                "Encoding" => "WinAnsiEncoding",
            });
            let w_name = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("name"), "V" => str_lit("SrcVal"),
                "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p0,
            });
            let w_email = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("email"), "V" => str_lit("a@b.c"),
                "Rect" => rect([50.0, 660.0, 200.0, 680.0]), "F" => 4, "P" => p0,
                "DA" => str_lit("/Cour 10 Tf 0 g"),
            });
            let w_calc = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("src_calc"), "V" => str_lit("20"),
                "Rect" => rect([50.0, 620.0, 200.0, 640.0]), "F" => 4, "P" => p0,
                "DA" => str_lit("/Cour 10 Tf 0 g"),
            });
            let c0 = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
            doc.objects.insert(
                p0,
                Object::Dictionary(dictionary! {
                    "Type" => "Page", "Parent" => pages_id,
                    "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c0,
                    "Annots" => vec![w_name.into(), w_email.into(), w_calc.into()],
                }),
            );
            doc.objects.insert(
                pages_id,
                Object::Dictionary(
                    dictionary! { "Type" => "Pages", "Kids" => vec![p0.into()], "Count" => 1 },
                ),
            );
            let af = doc.add_object(dictionary! {
                "Fields" => vec![w_name.into(), w_email.into(), w_calc.into()],
                "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv, "Cour" => cour } },
                "DA" => str_lit("/Cour 10 Tf 1 0 0 rg"),
                "Q" => 2,
                "CO" => vec![w_calc.into()],
            });
            let cat = doc.add_object(
                dictionary! { "Type" => "Catalog", "Pages" => pages_id, "AcroForm" => af },
            );
            doc.trailer.set("Root", cat);
            doc.save(&source).unwrap();
        }

        run_import(&dest, Some(&source), vec![0], 1, 0).unwrap();

        let loaded = Document::load(&dest).unwrap();
        let af = resolve_in_doc(&loaded, loaded.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        // Dest /DA & /Q preserved!
        assert_eq!(
            lopdf::decode_text_string(af.get(b"DA").unwrap()).unwrap(),
            "/Helv 12 Tf 0 g"
        );
        assert_eq!(af.get(b"Q").unwrap().as_i64().unwrap(), 0);
        // /DR merged /Cour without clobbering /Helv!
        let fonts = resolve_in_doc(
            &loaded,
            resolve_in_doc(&loaded, af.get(b"DR").unwrap())
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Font")
                .unwrap(),
        )
        .unwrap()
        .as_dict()
        .unwrap();
        assert!(fonts.has(b"Helv"));
        assert!(fonts.has(b"Cour"));
        // /CO merged both dest_calc and src_calc!
        let co = af.get(b"CO").unwrap().as_array().unwrap();
        let co_names: Vec<String> = co
            .iter()
            .map(|o| {
                let d = loaded.get_dictionary(o.as_reference().unwrap()).unwrap();
                lopdf::decode_text_string(d.get(b"T").unwrap()).unwrap()
            })
            .collect();
        assert_eq!(co_names, vec!["dest_calc", "src_calc"]);

        // Imported `name` -> `name_2` inherited source's /DA & /Q because dest's differed.
        let name2_id = af
            .get(b"Fields")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o.as_reference().ok())
            .find(|&id| {
                loaded
                    .get_dictionary(id)
                    .ok()
                    .and_then(|d| d.get(b"T").ok())
                    .and_then(|t| lopdf::decode_text_string(t).ok())
                    .as_deref()
                    == Some("name_2")
            })
            .expect("name_2 must exist");
        let name2_dict = loaded.get_dictionary(name2_id).unwrap();
        assert_eq!(
            lopdf::decode_text_string(name2_dict.get(b"DA").unwrap()).unwrap(),
            "/Cour 10 Tf 1 0 0 rg"
        );
        assert_eq!(name2_dict.get(b"Q").unwrap().as_i64().unwrap(), 2);

        // Both `name` and `name_2` + `email` are readable & fillable via PDFium.
        let (_, p0_fields) = read_fields(&dest, 0);
        let (_, p1_fields) = read_fields(&dest, 1);
        assert_eq!(
            by_name(&p0_fields, "name")[0].value.as_deref(),
            Some("DestVal")
        );
        assert_eq!(
            by_name(&p1_fields, "name_2")[0].value.as_deref(),
            Some("SrcVal")
        );
        assert_eq!(
            by_name(&p1_fields, "email")[0].value.as_deref(),
            Some("a@b.c")
        );

        fill_form_fields_report(
            dest.to_string_lossy().to_string(),
            vec![FormFieldEdit {
                page_index: 1,
                annot_index: by_name(&p1_fields, "name_2")[0].annot_index,
                field_name: "name_2".into(),
                value: FormFieldValue::Text {
                    text: "Updated2".into(),
                },
            }],
            None,
        )
        .unwrap();
        assert_eq!(
            by_name(&read_fields(&dest, 0).1, "name")[0]
                .value
                .as_deref(),
            Some("DestVal")
        );
        assert_eq!(
            by_name(&read_fields(&dest, 1).1, "name_2")[0]
                .value
                .as_deref(),
            Some("Updated2")
        );
    }

    #[test]
    fn cross_doc_replace_cleans_orphan_fields_and_remaps_surviving_links_and_named_dests() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest-replace.pdf");
        let replacement = dir.path().join("replacement.pdf");
        let plain = dir.path().join("plain.pdf");
        save_plain_pdf(&plain, 1);

        // Dest: 3 pages (P0, P1, P2). P0 has links (explicit, GoTo, inline /Names /Dests, /Dests) to P1 & P2.
        // P1 has `old_p1`, `shared_name`, `calc_p1` (in /CO).
        {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let p0 = doc.new_object_id();
            let p1 = doc.new_object_id();
            let p2 = doc.new_object_id();
            let helv = doc.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            });
            let w_p0 = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("keep_p0"), "V" => str_lit("P0"),
                "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p0,
                "DA" => str_lit("/Helv 10 Tf 0 g"),
            });
            let l_to_p1 = make_link_annot(
                &mut doc,
                p0,
                [250.0, 700.0, 350.0, 720.0],
                dictionary! { "Dest" => vec![p1.into(), "XYZ".into(), 0.into(), 600.into(), 0.into()] },
            );
            let l_goto_p2 = make_link_annot(
                &mut doc,
                p0,
                [250.0, 660.0, 350.0, 680.0],
                dictionary! { "A" => dictionary! { "S" => "GoTo", "D" => vec![p2.into(), "Fit".into()] } },
            );
            let l_named_tree = make_link_annot(
                &mut doc,
                p0,
                [250.0, 620.0, 350.0, 640.0],
                dictionary! { "Dest" => str_lit("sec_p1") },
            );
            let l_named_v11 = make_link_annot(
                &mut doc,
                p0,
                [250.0, 580.0, 350.0, 600.0],
                dictionary! { "Dest" => name_obj("old_p1_v11") },
            );
            let w_old_p1 = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("old_p1"), "V" => str_lit("gone"),
                "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p1,
                "DA" => str_lit("/Helv 10 Tf 0 g"),
            });
            let w_shared = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("shared_name"), "V" => str_lit("old"),
                "Rect" => rect([50.0, 660.0, 200.0, 680.0]), "F" => 4, "P" => p1,
                "DA" => str_lit("/Helv 10 Tf 0 g"),
            });
            let w_calc_p1 = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("calc_p1"), "V" => str_lit("99"),
                "Rect" => rect([50.0, 620.0, 200.0, 640.0]), "F" => 4, "P" => p1,
                "DA" => str_lit("/Helv 10 Tf 0 g"),
            });
            let w_p2 = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("keep_p2"), "V" => str_lit("P2"),
                "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p2,
                "DA" => str_lit("/Helv 10 Tf 0 g"),
            });

            for (pid, annots) in [
                (
                    p0,
                    vec![
                        w_p0.into(),
                        l_to_p1.into(),
                        l_goto_p2.into(),
                        l_named_tree.into(),
                        l_named_v11.into(),
                    ],
                ),
                (p1, vec![w_old_p1.into(), w_shared.into(), w_calc_p1.into()]),
                (p2, vec![w_p2.into()]),
            ] {
                let c = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
                doc.objects.insert(
                    pid,
                    Object::Dictionary(dictionary! {
                        "Type" => "Page", "Parent" => pages_id,
                        "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c,
                        "Annots" => annots,
                    }),
                );
            }
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages", "Kids" => vec![p0.into(), p1.into(), p2.into()], "Count" => 3,
                }),
            );
            let af = doc.add_object(dictionary! {
                "Fields" => vec![w_p0.into(), w_old_p1.into(), w_shared.into(), w_calc_p1.into(), w_p2.into()],
                "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv } },
                "CO" => vec![w_calc_p1.into()],
            });
            let cat = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
                "AcroForm" => af,
                "Dests" => dictionary! { "old_p1_v11" => vec![p1.into(), "Fit".into()] },
                "Names" => dictionary! {
                    "Dests" => dictionary! {
                        "Names" => vec![str_lit("sec_p1"), Object::Array(vec![p1.into(), "FitH".into(), 400.into()])],
                    },
                },
            });
            doc.trailer.set("Root", cat);
            doc.save(&dest).unwrap();
        }

        // Replacement page has `shared_name` and `new_p1`.
        {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let p0 = doc.new_object_id();
            let helv = doc.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            });
            let w_shared = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("shared_name"), "V" => str_lit("new"),
                "Rect" => rect([50.0, 660.0, 200.0, 680.0]), "F" => 4, "P" => p0,
                "DA" => str_lit("/Helv 10 Tf 0 g"),
            });
            let w_new = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("new_p1"), "V" => str_lit("fresh"),
                "Rect" => rect([50.0, 620.0, 200.0, 640.0]), "F" => 4, "P" => p0,
                "DA" => str_lit("/Helv 10 Tf 0 g"),
            });
            let c0 = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
            doc.objects.insert(
                p0,
                Object::Dictionary(dictionary! {
                    "Type" => "Page", "Parent" => pages_id,
                    "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c0,
                    "Annots" => vec![w_shared.into(), w_new.into()],
                }),
            );
            doc.objects.insert(
                pages_id,
                Object::Dictionary(
                    dictionary! { "Type" => "Pages", "Kids" => vec![p0.into()], "Count" => 1 },
                ),
            );
            let af = doc.add_object(dictionary! {
                "Fields" => vec![w_shared.into(), w_new.into()],
                "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv } },
            });
            let cat = doc.add_object(
                dictionary! { "Type" => "Catalog", "Pages" => pages_id, "AcroForm" => af },
            );
            doc.trailer.set("Root", cat);
            doc.save(&replacement).unwrap();
        }

        // Replace page 1 with replacement page 0.
        run_import(&dest, Some(&replacement), vec![0], 1, 1).unwrap();

        let loaded = Document::load(&dest).unwrap();
        let af = resolve_in_doc(&loaded, loaded.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        let field_names: Vec<String> = af
            .get(b"Fields")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| {
                let d = loaded.get_dictionary(o.as_reference().unwrap()).unwrap();
                lopdf::decode_text_string(d.get(b"T").unwrap()).unwrap()
            })
            .collect();
        assert_eq!(
            field_names,
            vec!["keep_p0", "keep_p2", "shared_name", "new_p1"]
        );
        assert!(!af.has(b"CO"), "orphaned calc_p1 must be pruned from /CO");

        // Verify surviving links on P0 (explicit, GoTo, inline /Names /Dests, /Dests) via PDFium!
        let p0_links = read_pdfium_links(&dest, 0);
        assert_eq!(p0_links.len(), 4);
        assert_eq!(p0_links[0].0, Some(1)); // Explicit /Dest -> new P1
        assert_eq!(p0_links[1].0, Some(2)); // /A /GoTo -> P2
        assert_eq!(p0_links[2].0, Some(1)); // Inline /Names /Dests (sec_p1) -> new P1
        assert_eq!(p0_links[3].0, Some(1)); // /Dests /old_p1_v11 -> new P1

        // Now replace ALL 3 pages with 1 plain page -> AcroForm must be cleanly removed!
        run_import(&dest, Some(&plain), vec![0], 0, 3).unwrap();
        let (info, widgets) = read_fields(&dest, 0);
        assert_eq!(info.form_type, FormType::None);
        assert!(widgets.is_empty());
    }

    #[test]
    fn signed_pdf_preserves_signed_bytes_and_signatures_on_import_and_duplicate() {
        let dir = tempfile::tempdir().unwrap();
        let signed = dir.path().join("signed.pdf");
        let src = dir.path().join("src.pdf");
        build_rich_three_page_form_and_link_pdf(&src, false, true);

        // Build a 2-page signed PDF with a signature widget on page 0.
        {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let p0 = doc.new_object_id();
            let p1 = doc.new_object_id();
            let sig_dict = doc.add_object(dictionary! {
                "Type" => "Sig", "Filter" => "Adobe.PPKLite", "SubFilter" => "adbe.pkcs7.detached",
                "ByteRange" => vec![0.into(), 100.into(), 200.into(), 300.into()],
                "Contents" => Object::String(vec![0x30, 0x82, 0x01, 0x00, 0xAB, 0xCD], StringFormat::Hexadecimal),
            });
            let sig_field = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig",
                "T" => str_lit("signature"), "V" => sig_dict, "F" => 132,
                "Rect" => rect([0.0, 0.0, 0.0, 0.0]), "P" => p0,
            });
            for (pid, annots) in [(p0, vec![sig_field.into()]), (p1, vec![])] {
                let c = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
                doc.objects.insert(
                    pid,
                    Object::Dictionary(dictionary! {
                        "Type" => "Page", "Parent" => pages_id,
                        "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c,
                        "Annots" => annots,
                    }),
                );
            }
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => vec![p0.into(), p1.into()], "Count" => 2 }),
            );
            let af = doc.add_object(dictionary! {
                "Fields" => vec![sig_field.into()],
                "SigFlags" => 3,
            });
            let cat = doc.add_object(
                dictionary! { "Type" => "Catalog", "Pages" => pages_id, "AcroForm" => af },
            );
            doc.trailer.set("Root", cat);
            doc.save(&signed).unwrap();
        }

        let original = fs::read(&signed).unwrap();
        let before_sigs =
            crate::pdf_engine::with_pdfium(|pdfium| -> Result<Vec<Vec<u8>>, String> {
                let doc = pdfium
                    .load_pdf_from_file(&signed, None)
                    .map_err(|e| e.to_string())?;
                Ok(doc.signatures().iter().map(|s| s.bytes()).collect())
            })
            .unwrap();
        assert_eq!(before_sigs.len(), 1);

        // 1. Cross-doc insert of [0, 1] into signed PDF.
        run_import(&signed, Some(&src), vec![0, 1], 2, 0).unwrap();
        let after_insert = fs::read(&signed).unwrap();
        assert!(
            after_insert.starts_with(&original),
            "signed bytes must be preserved"
        );
        assert_eq!(find_xref_inconsistency(&after_insert), None);

        let loaded = Document::load_mem(&after_insert).unwrap();
        let af = resolve_in_doc(&loaded, loaded.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(af.get(b"SigFlags").unwrap().as_i64().unwrap(), 3);
        assert_eq!(
            by_name(&read_fields(&signed, 2).1, "name")[0]
                .value
                .as_deref(),
            Some("Ada")
        );
        assert_eq!(read_pdfium_links(&signed, 2)[0].0, Some(3));

        // 2. Duplicate signed page 0 itself -> must NOT create a bogus second cryptographic signature!
        run_import(&signed, None, vec![0], 1, 0).unwrap();
        let after_dup = fs::read(&signed).unwrap();
        assert!(
            after_dup.starts_with(&original),
            "signed bytes must still be preserved"
        );
        let (info, _) = read_fields(&signed, 0);
        assert_eq!(
            info.signature_count, 1,
            "copied sig widget must not duplicate cryptographic /V"
        );

        // 3. Corrupt startxref on signed PDF -> fail-closed without rewriting bytes!
        let corrupt = dir.path().join("signed-corrupt.pdf");
        let kw = original
            .windows(b"startxref".len())
            .rposition(|w| w == b"startxref")
            .unwrap();
        let mut shifted = original[..kw].to_vec();
        shifted.extend_from_slice(b"startxref\n999999\n%%EOF\n");
        fs::write(&corrupt, &shifted).unwrap();
        let err = run_import(&corrupt, Some(&src), vec![0], 1, 0).unwrap_err();
        assert!(err.contains("imzaları korumak"), "{err}");
        assert_eq!(fs::read(&corrupt).unwrap(), shifted);
    }

    #[test]
    fn xref_stream_pdf_import_keeps_clean_xref_and_reads_forms_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("object-xref-stream.pdf");
        fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sanitization/object-xref-stream.pdf"),
            &dest,
        )
        .unwrap();
        let original = fs::read(&dest).unwrap();
        let src = dir.path().join("src.pdf");
        build_rich_three_page_form_and_link_pdf(&src, true, true);

        run_import(&dest, Some(&src), vec![0, 1], 1, 0).unwrap();
        let saved = fs::read(&dest).unwrap();
        assert!(saved.starts_with(&original));
        assert_eq!(find_xref_inconsistency(&saved), None);
        assert_eq!(
            by_name(&read_fields(&dest, 1).1, "name")[0]
                .value
                .as_deref(),
            Some("Ada")
        );
        assert_eq!(read_pdfium_links(&dest, 1)[0].0, Some(2));
    }

    #[test]
    fn cyclic_and_malformed_pdf_structures_stay_bounded_without_panic() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest.pdf");
        let malformed_src = dir.path().join("cyclic.pdf");
        save_plain_pdf(&dest, 1);

        // Source PDF with:
        // - Cyclic /Parent chain on widget: W -> P1 -> P2 -> P1
        // - Cyclic /Names /Dests tree: N1 /Kids [N2], N2 /Kids [N1]
        // - Cyclic /DR /Font dictionary
        // - Malformed links: /Dest [9999 0 R /XYZ], /Dest [null /Fit], /Dest (missing)
        {
            let mut doc = Document::with_version("1.7");
            let pages_id = doc.new_object_id();
            let p0 = doc.new_object_id();

            let p1_field = doc.new_object_id();
            let p2_field = doc.new_object_id();
            let w_cyc = doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Widget",
                "FT" => "Tx", "T" => str_lit("cyc_widget"),
                "Parent" => p1_field,
                "Rect" => rect([50.0, 700.0, 200.0, 720.0]), "F" => 4, "P" => p0,
            });
            doc.objects.insert(
                p1_field,
                Object::Dictionary(dictionary! {
                    "T" => str_lit("p1"),
                    "Parent" => p2_field,
                    "Kids" => vec![w_cyc.into()],
                }),
            );
            doc.objects.insert(
                p2_field,
                Object::Dictionary(dictionary! {
                    "T" => str_lit("p2"),
                    "Parent" => p1_field,
                    "Kids" => vec![p1_field.into()],
                }),
            );

            let l_bad_ref = make_link_annot(
                &mut doc,
                p0,
                [250.0, 700.0, 350.0, 720.0],
                dictionary! { "Dest" => vec![Object::Reference((9999, 0)), "XYZ".into()] },
            );
            let l_null_page = make_link_annot(
                &mut doc,
                p0,
                [250.0, 660.0, 350.0, 680.0],
                dictionary! { "Dest" => vec![Object::Null, "Fit".into()] },
            );
            let l_missing_named = make_link_annot(
                &mut doc,
                p0,
                [250.0, 620.0, 350.0, 640.0],
                dictionary! { "Dest" => str_lit("does_not_exist") },
            );

            let c0 = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
            doc.objects.insert(
                p0,
                Object::Dictionary(dictionary! {
                    "Type" => "Page", "Parent" => pages_id,
                    "MediaBox" => rect([0.0, 0.0, 612.0, 792.0]), "Contents" => c0,
                    "Annots" => vec![w_cyc.into(), l_bad_ref.into(), l_null_page.into(), l_missing_named.into()],
                }),
            );
            doc.objects.insert(
                pages_id,
                Object::Dictionary(
                    dictionary! { "Type" => "Pages", "Kids" => vec![p0.into()], "Count" => 1 },
                ),
            );

            // Cyclic /Names /Dests tree
            let n1 = doc.new_object_id();
            let n2 = doc.new_object_id();
            doc.objects.insert(
                n1,
                Object::Dictionary(dictionary! { "Kids" => vec![n2.into()] }),
            );
            doc.objects.insert(
                n2,
                Object::Dictionary(dictionary! { "Kids" => vec![n1.into()] }),
            );

            // Cyclic /DR /Font entry
            let cyc_font = doc.new_object_id();
            doc.objects.insert(
                cyc_font,
                Object::Dictionary(dictionary! {
                    "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                    "SelfRef" => cyc_font,
                }),
            );
            let af = doc.add_object(dictionary! {
                "Fields" => vec![p1_field.into()],
                "DR" => dictionary! { "Font" => dictionary! { "CycF" => cyc_font } },
            });
            let cat = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
                "AcroForm" => af,
                "Names" => dictionary! { "Dests" => n1 },
            });
            doc.trailer.set("Root", cat);
            doc.save(&malformed_src).unwrap();
        }

        // Must complete without infinite loop, stack overflow, or panic!
        run_import(&dest, Some(&malformed_src), vec![0], 1, 0).unwrap();

        let saved = fs::read(&dest).unwrap();
        assert_eq!(find_xref_inconsistency(&saved), None);
        // All 3 broken links were stripped cleanly (no dangling targets).
        for (target, _, _) in read_pdfium_links(&dest, 1) {
            assert_eq!(target, None);
        }
        // Cyclic widget was registered without a cycle and is readable by PDFium!
        let (info, fields) = read_fields(&dest, 1);
        assert_eq!(info.form_type, FormType::AcroForm);
        assert_eq!(fields.len(), 1);
    }

    fn shift_startxref_on_disk(path: &Path) {
        let bytes = fs::read(path).unwrap();
        let kw = bytes
            .windows(b"startxref".len())
            .rposition(|w| w == b"startxref")
            .unwrap();
        let offset: usize = String::from_utf8_lossy(&bytes[kw + 9..])
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .unwrap();
        let mut shifted = bytes[..kw].to_vec();
        shifted.extend_from_slice(format!("startxref\n{}\n%%EOF\n", offset + 7).as_bytes());
        fs::write(path, shifted).unwrap();
    }

    #[test]
    fn unsigned_rewritten_fallback_preserves_same_doc_links_and_safe_cross_doc_replace() {
        let dir = tempfile::tempdir().unwrap();

        // (a) Unsigned shifted-startxref same-doc duplicate: forces WriteMode::Rewritten!
        // Page 0 has links to Page 1 (explicit/GoTo/named) and Page 2 (non-duplicated).
        // Duplicating [0] at index 1 yields [P0, DupP0, P1, P2].
        let dup_path = dir.path().join("rewritten-dup.pdf");
        build_rich_three_page_form_and_link_pdf(&dup_path, false, false);
        shift_startxref_on_disk(&dup_path);
        let before_dup = fs::read(&dup_path).unwrap();
        assert!(find_xref_inconsistency(&before_dup).is_some());

        run_import(&dup_path, None, vec![0], 1, 0).unwrap();

        let after_dup = fs::read(&dup_path).unwrap();
        assert!(
            !after_dup.starts_with(&before_dup),
            "unsigned shifted-startxref must take WriteMode::Rewritten fallback"
        );
        assert_eq!(find_xref_inconsistency(&after_dup), None);

        // Duplicated page (index 1) must still link to surviving P1 (now index 2) and P2 (now index 3)!
        let dup_links = read_pdfium_links(&dup_path, 1);
        assert_eq!(dup_links.len(), 7);
        assert_eq!(dup_links[0].0, Some(2));
        assert_eq!(dup_links[1].0, Some(2));
        assert_eq!(dup_links[2].0, Some(2));
        assert_eq!(dup_links[3].0, Some(2));
        assert_eq!(dup_links[4].0, Some(3));
        assert_eq!(dup_links[5].1.as_deref(), Some("https://example.com/keep"));

        let (_, dup_fields) = read_fields(&dup_path, 1);
        assert_eq!(
            by_name(&dup_fields, "name_2")[0].value.as_deref(),
            Some("Ada")
        );

        // (b) Unsigned shifted-startxref cross-doc replace: forces WriteMode::Rewritten!
        // Replacing page 1 with source page 0 must prune page 1's orphan fields (`total`, `tags`)
        // without corrupting surviving page 0 / page 2 fields or links via stale ObjectIds.
        let rep_dest = dir.path().join("rewritten-replace.pdf");
        let rep_src = dir.path().join("rep-src.pdf");
        build_rich_three_page_form_and_link_pdf(&rep_dest, false, false);
        build_rich_three_page_form_and_link_pdf(&rep_src, false, false);
        shift_startxref_on_disk(&rep_dest);
        assert!(find_xref_inconsistency(&fs::read(&rep_dest).unwrap()).is_some());

        run_import(&rep_dest, Some(&rep_src), vec![0], 1, 1).unwrap();
        assert_eq!(find_xref_inconsistency(&fs::read(&rep_dest).unwrap()), None);

        // Surviving P0 & P2 fields intact; replaced P1 orphan fields (`total`, `tags`) pruned;
        // newly imported P1 fields registered cleanly (`name_2`).
        let (_, p0_fields) = read_fields(&rep_dest, 0);
        let (_, p1_fields) = read_fields(&rep_dest, 1);
        let (_, p2_fields) = read_fields(&rep_dest, 2);
        assert_eq!(by_name(&p0_fields, "name")[0].value.as_deref(), Some("Ada"));
        assert_eq!(
            by_name(&p1_fields, "name_2")[0].value.as_deref(),
            Some("Ada")
        );
        assert_eq!(
            by_name(&p2_fields, "footer_note")[0].value.as_deref(),
            Some("End")
        );
        assert!(by_name(&p1_fields, "total").is_empty());

        let loaded = Document::load(&rep_dest).unwrap();
        let af = resolve_in_doc(&loaded, loaded.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        assert!(!af.has(b"CO"), "replaced page 1 /CO entry must be pruned");
        // Surviving P0's link to surviving P2 (index 2) remains intact!
        assert_eq!(read_pdfium_links(&rep_dest, 0)[4].0, Some(2));
    }

    #[test]
    fn cross_doc_repeated_source_pages_preserve_cross_links_in_later_batches() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest-plain.pdf");
        let src = dir.path().join("src-rich.pdf");
        save_plain_pdf(&dest, 1);
        build_rich_three_page_form_and_link_pdf(&src, false, true);

        // Insert source pages [0, 1, 0] at index 1 -> [Plain0, Src0_copy1, Src1, Src0_copy2].
        run_import(&dest, Some(&src), vec![0, 1, 0], 1, 0).unwrap();

        // Batch 0: Src0_copy1 (page 1) links to Src1 (page 2); non-imported src page 2 cleared.
        let copy1_links = read_pdfium_links(&dest, 1);
        assert_eq!(copy1_links.len(), 7);
        assert_eq!(copy1_links[0].0, Some(2));
        assert_eq!(copy1_links[1].0, Some(2));
        assert_eq!(copy1_links[2].0, Some(2));
        assert_eq!(copy1_links[3].0, Some(2));
        assert_eq!(copy1_links[4].0, None);
        assert_eq!(
            copy1_links[5].1.as_deref(),
            Some("https://example.com/keep")
        );

        // Batch 0: Src1 (page 2) back-link points to Src0_copy1 (page 1).
        let p1_links = read_pdfium_links(&dest, 2);
        assert_eq!(p1_links.len(), 1);
        assert_eq!(p1_links[0].0, Some(1));

        // Batch 1: Src0_copy2 (page 3) must STILL resolve cross-links to imported Src1 (page 2)
        // via first_imported_src_to_dst instead of clearing them!
        let copy2_links = read_pdfium_links(&dest, 3);
        assert_eq!(copy2_links.len(), 7);
        assert_eq!(copy2_links[0].0, Some(2));
        assert_eq!(copy2_links[1].0, Some(2));
        assert_eq!(copy2_links[2].0, Some(2));
        assert_eq!(copy2_links[3].0, Some(2));
        assert_eq!(copy2_links[4].0, None);
        assert_eq!(
            copy2_links[5].1.as_deref(),
            Some("https://example.com/keep")
        );

        // Batch 0 and Batch 1 have independent disambiguated form fields.
        let (_, f1) = read_fields(&dest, 1);
        let (_, f3) = read_fields(&dest, 3);
        assert_eq!(by_name(&f1, "name")[0].value.as_deref(), Some("Ada"));
        assert_eq!(by_name(&f3, "name_2")[0].value.as_deref(), Some("Ada"));
    }
}
