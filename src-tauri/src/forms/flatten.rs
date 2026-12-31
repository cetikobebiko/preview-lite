//! Form alanlarını statik sayfa içeriğine düzleştirme (Item 16, Bölüm 2).
//!
//! Yalnız job worker'da, session snapshot'ının kopyası üzerinde `atomic_write_pdf` içinde
//! çalışır.
//!
//! `AGENTS.md` `lopdf` gerekçesi: PDFium'un `FPDFPage_Flatten(page, FLAT_NORMALDISPLAY)`
//! çağrısı bir sayfadaki **tüm** annotation'ları (Highlight, Text/Yapışkan Not, Ink, Square,
//! Link vb.) düzleştirir ve `/Catalog /AcroForm` girdisini kaldırmaz. Bu modül `lopdf`'i
//! (PDFium preflight'ından sonra, `MAX_FLATTEN_INPUT_BYTES` ve `MAX_STRUCTURAL_DEPTH`
//! sınırları içinde) yalnızca iki yapısal adım için kullanır:
//! 1. Düzleştirme öncesinde widget dışı annotation'ları geçici bir sayfa anahtarına
//!    (`/AGY_StashedAnnots`) ayırarak `FPDFPage_Flatten`'ın yalnızca form widget'larını
//!    görmesini ve PDFium serileştirmesinin widget dışı nesne alt ağaçlarını korumasını
//!    sağlamak;
//! 2. Düzleştirme sonrasında widget dışı annotation'ları `/Annots` içine eksiksiz geri
//!    yüklemek, geçici anahtarı silmek ve düzleştirilen widget'ları `/AcroForm /Fields`,
//!    `/AcroForm /CO` (ve tüm alanlar düzleştirildiyse `/AcroForm` + `/Perms /DocMDP`)
//!    içinden temizlemek.
//!
//! Görünüm üretimi ve düzleştirme çizimi tamamen kanonik PDFium motoruna (`FPDF_FFLDraw` +
//! `FPDFPage_Flatten`) aittir; çıktı kayıt sonrası PDFium ile yeniden açılıp 0 widget ve %100
//! korunan widget dışı annotation invariant'larıyla doğrulanır.

use super::fill::{FormEnvironment, RawPage, FPDF_ANNOT_WIDGET};
use super::{
    check_form_type_for_mutation, read_form_info, read_page_form_fields, resolve_obj,
    validate_target_pages, FormMutationError, FormType, MAX_STRUCTURAL_DEPTH,
    SESSION_FORM_FLATTEN_INVALID, SESSION_FORM_FLATTEN_NO_FIELDS,
};
use crate::annotations;
use crate::document_io::{
    atomic_write_pdf, AtomicWriteReport, CommitState, DocumentIoError, DocumentIoFailure,
    DocumentIoStage,
};
use crate::incremental_save::{self, RawDocument, FPDF_FULL_REWRITE};
use lopdf::{Document, Object, ObjectId};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::os::raw::c_int;
use std::path::{Path, PathBuf};

const OPERATION: &str = "flatten_form_fields";
/// Yapısal `lopdf` adımı için dosya boyutu sınırı (256 MiB).
pub const MAX_FLATTEN_INPUT_BYTES: usize = 256 * 1024 * 1024;
const FLAT_NORMALDISPLAY: c_int = 0;
const FLATTEN_FAIL: c_int = 0;
const STASH_KEY: &[u8] = b"AGY_StashedAnnots";

/// Form düzleştirme sonucu özeti.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FormFlattenSummary {
    pub flattened_widget_count: u32,
    pub preserved_annotation_count: u32,
    pub signatures_invalidated: bool,
}

/// İsteğin belgeden bağımsız doğrulaması (`pages` boşsa tüm sayfalar).
pub fn validate_request(pages: &[u32]) -> Result<(), String> {
    validate_target_pages(pages)
}

#[derive(Debug)]
struct ExpectedFlatten {
    page_count: u32,
    target_pages: Vec<u32>,
    whole_document: bool,
    /// Hedef sayfalardaki beklenen widget dışı annotation listesi (tür + sayım).
    preserved_by_page: BTreeMap<u32, Vec<String>>,
}

/// `file_path`'teki PDF'in form widget'larını statik sayfa içeriğine düzleştirir; widget dışı
/// annotation'ları (Highlight, Ink, Text, Link vb.) eksiksiz korur.
pub(crate) fn flatten_form_fields_report(
    file_path: String,
    pages: Vec<u32>,
    password: Option<String>,
) -> Result<(AtomicWriteReport, FormFlattenSummary), FormMutationError> {
    if let Err(detail) = validate_request(&pages) {
        let io = DocumentIoError::new(
            OPERATION,
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail.clone(),
        );
        return Err(FormMutationError {
            code: SESSION_FORM_FLATTEN_INVALID,
            detail,
            io: Some(Box::new(io)),
        });
    }
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let typed_error: Cell<Option<&'static str>> = Cell::new(None);
    let summary_slot: RefCell<Option<FormFlattenSummary>> = RefCell::new(None);
    let result = atomic_write_pdf(
        OPERATION,
        std::slice::from_ref(&path),
        &path,
        |pdfium, temp| {
            let (expected, summary) = flatten_and_save(
                pdfium,
                &source,
                password.as_deref(),
                &pages,
                temp,
                &typed_error,
            )?;
            *summary_slot.borrow_mut() = Some(summary);
            Ok(expected)
        },
        verify_flattened,
    );
    match result {
        Ok(report) => {
            let summary = summary_slot.into_inner().unwrap_or(FormFlattenSummary {
                flattened_widget_count: 0,
                preserved_annotation_count: 0,
                signatures_invalidated: false,
            });
            Ok((report, summary))
        }
        Err(io) => Err(FormMutationError::from_io(
            io,
            typed_error.get(),
            SESSION_FORM_FLATTEN_INVALID,
        )),
    }
}

fn flatten_and_save(
    pdfium: &Pdfium,
    source: &Path,
    password: Option<&str>,
    requested_pages: &[u32],
    temp: &Path,
    error_code: &Cell<Option<&'static str>>,
) -> Result<(ExpectedFlatten, FormFlattenSummary), DocumentIoFailure> {
    let bindings = pdfium.bindings();
    let source_str = source
        .to_str()
        .ok_or_else(|| DocumentIoFailure::preflight("PDF yolu UTF-8 değil"))?;

    // 1. PDFium preflight (lopdf'ten ÖNCE): şifreleme, XFA/AcroForm, sayfa sınırları, imza sayısı.
    let page_count = {
        let raw = RawDocument::open(bindings, source_str, password)
            .ok_or_else(|| DocumentIoFailure::preflight("PDF form düzleştirme için açılamadı"))?;
        if bindings.FPDF_GetSecurityHandlerRevision(raw.handle) != -1 {
            return Err(DocumentIoFailure::preflight(
                "Şifreli PDF mutasyonları henüz desteklenmiyor",
            ));
        }
        check_form_type_for_mutation(
            bindings.FPDF_GetFormType(raw.handle),
            SESSION_FORM_FLATTEN_INVALID,
            error_code,
        )?;
        u32::try_from(bindings.FPDF_GetPageCount(raw.handle)).unwrap_or(0)
    };
    let target_pages = resolve_target_pages(requested_pages, page_count)?;
    let whole_document = requested_pages.is_empty() || target_pages.len() == page_count as usize;

    // İmza sayısı ve hedef sayfalardaki widget / widget dışı annotation envanterini PDFium'dan oku.
    let (signatures_invalidated, flattened_widget_count, preserved_by_page, preserved_total) = {
        let doc = pdfium
            .load_pdf_from_file(source, password)
            .map_err(|error| {
                DocumentIoFailure::preflight(format!("PDF düzleştirme preflight hatası: {error}"))
            })?;
        let info = read_form_info(&doc);
        // Guardrail #4: Tam yeniden yazım kısmi sayfa düzleştirmede bile tüm imzaları bozar.
        let signatures_invalidated = info.signature_count > 0;
        let mut widget_count = 0u32;
        let mut preserved_map = BTreeMap::new();
        let mut preserved_count = 0u32;
        for &page_index in &target_pages {
            let widgets = read_page_form_fields(&doc, page_index).map_err(|error| {
                DocumentIoFailure::preflight(format!("Form alanları okunamadı: {error:?}"))
            })?;
            widget_count = widget_count.saturating_add(widgets.len() as u32);
            let non_widgets: Vec<_> = annotations::read_page_annotations(&doc, page_index)
                .map_err(|error| {
                    DocumentIoFailure::preflight(format!("Sayfa açıklamaları okunamadı: {error}"))
                })?
                .into_iter()
                .filter(|annot| annot.annot_type != "Widget")
                .collect();
            preserved_count = preserved_count.saturating_add(non_widgets.len() as u32);
            let kinds: Vec<String> = non_widgets.into_iter().map(|a| a.annot_type).collect();
            preserved_map.insert(page_index, kinds);
        }
        (
            signatures_invalidated,
            widget_count,
            preserved_map,
            preserved_count,
        )
    };

    if flattened_widget_count == 0 {
        error_code.set(Some(SESSION_FORM_FLATTEN_NO_FIELDS));
        return Err(DocumentIoFailure::preflight(
            "Düzleştirilecek form alanı bulunamadı",
        ));
    }

    // 2. Dosya boyutu sınırı (lopdf).
    let meta = std::fs::metadata(source)
        .map_err(|error| DocumentIoFailure::preflight(format!("PDF boyutu okunamadı: {error}")))?;
    if meta.len() > MAX_FLATTEN_INPUT_BYTES as u64 {
        return Err(DocumentIoFailure::preflight(format!(
            "PDF boyutu form düzleştirme sınırını ({} MiB) aşıyor",
            MAX_FLATTEN_INPUT_BYTES / (1024 * 1024)
        )));
    }

    let work_dir = create_sibling_tempdir(temp)?;
    let stage1_path = work_dir.path().join("stage1-stashed.pdf");
    let stage2_path = work_dir.path().join("stage2-flattened.pdf");

    // 3. Adım A: Eksik `/AP` akışlarını PDFium ile üret (NeedAppearances / yeni alanlar)
    //    ve widget dışı annotation'ları `/AGY_StashedAnnots` altına ayır.
    let prepared_path = work_dir.path().join("stage0-ap.pdf");
    materialize_missing_appearances(
        bindings,
        source_str,
        password,
        &target_pages,
        &prepared_path,
    )?;
    stash_non_widget_annotations(&prepared_path, &target_pages, &stage1_path)?;

    // 4. Adım B: Kanonik PDFium `FPDFPage_Flatten(FLAT_NORMALDISPLAY)` (yalnız widget'lar).
    flatten_pages_with_pdfium(
        bindings,
        &stage1_path,
        password,
        &target_pages,
        &stage2_path,
    )?;

    // 5. Adım C: Widget dışı annotation'ları geri yükle, `/AGY_StashedAnnots` sil,
    //    `/AcroForm` (`/Fields`, `/CO`) ve gerekirse `/Perms /DocMDP` temizle.
    restore_annotations_and_clean_acroform(
        &stage2_path,
        &target_pages,
        signatures_invalidated,
        temp,
    )?;

    let summary = FormFlattenSummary {
        flattened_widget_count,
        preserved_annotation_count: preserved_total,
        signatures_invalidated,
    };
    let expected = ExpectedFlatten {
        page_count,
        target_pages,
        whole_document,
        preserved_by_page,
    };
    tracing::info!(
        operation = OPERATION,
        flattened_widgets = summary.flattened_widget_count,
        preserved_annotations = summary.preserved_annotation_count,
        signatures_invalidated = summary.signatures_invalidated,
        "Form alanları düzleştirildi"
    );
    Ok((expected, summary))
}

fn create_sibling_tempdir(temp: &Path) -> Result<tempfile::TempDir, DocumentIoFailure> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("agy-form-flatten-");
    match temp.parent() {
        Some(parent) => builder.tempdir_in(parent),
        None => builder.tempdir(),
    }
    .map_err(|error| {
        DocumentIoFailure::write(format!("Geçici düzleştirme dizini açılamadı: {error}"))
    })
}

fn resolve_target_pages(requested: &[u32], page_count: u32) -> Result<Vec<u32>, DocumentIoFailure> {
    if requested.is_empty() {
        return Ok((0..page_count).collect());
    }
    let mut pages = requested.to_vec();
    for &page in &pages {
        if page >= page_count {
            return Err(DocumentIoFailure::preflight(format!(
                "Sayfa {} belgede yok (sayfa sayısı {page_count})",
                page + 1
            )));
        }
    }
    pages.sort_unstable();
    pages.dedup();
    Ok(pages)
}

/// Hedef sayfalardaki `/AP` akışı eksik (ör. `/NeedAppearances` veya yeni oluşturulmuş)
/// widget'lar için PDFium'un kanonik görünüm üretimini (`FORM_OnAfterLoadPage` + 1×1
/// `FPDF_FFLDraw`) tetikleyip ara kopyaya kaydeder.
fn materialize_missing_appearances(
    bindings: &dyn PdfiumLibraryBindings,
    source_str: &str,
    password: Option<&str>,
    target_pages: &[u32],
    output_path: &Path,
) -> Result<(), DocumentIoFailure> {
    let document = RawDocument::open(bindings, source_str, password)
        .ok_or_else(|| DocumentIoFailure::write("PDF görünüm hazırlığı için açılamadı"))?;
    {
        let form = FormEnvironment::init(bindings, &document)?;
        let bitmap = bindings.FPDFBitmap_Create(1, 1, 1);
        for &page_index in target_pages {
            let page = RawPage::load(bindings, &document, &form, page_index)?;
            if !bitmap.is_null() {
                bindings.FPDF_FFLDraw(form.handle, bitmap, page.handle, 0, 0, 1, 1, 0, 0);
            }
        }
        if !bitmap.is_null() {
            bindings.FPDFBitmap_Destroy(bitmap);
        }
    }
    incremental_save::save_copy(bindings, document.handle, output_path, FPDF_FULL_REWRITE)
}

fn is_widget_annot(doc: &Document, entry: &Object) -> bool {
    resolve_obj(doc, entry)
        .and_then(|obj| obj.as_dict().ok())
        .and_then(|dict| dict.get(b"Subtype").ok())
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_name().ok())
        == Some(b"Widget")
}

/// Hedef sayfalardaki widget dışı annotation'ları `/Annots` dizisinden `/AGY_StashedAnnots`
/// altına taşır; böylece `FPDFPage_Flatten` yalnızca form widget'larını düzleştirir ve PDFium
/// `FPDF_SaveAsCopy` widget dışı annotation nesne grafiklerini çöp toplamadan korur.
fn stash_non_widget_annotations(
    input_path: &Path,
    target_pages: &[u32],
    output_path: &Path,
) -> Result<(), DocumentIoFailure> {
    let bytes = std::fs::read(input_path)
        .map_err(|error| DocumentIoFailure::write(format!("Ara PDF okunamadı: {error}")))?;
    let mut doc = Document::load_mem(&bytes)
        .map_err(|error| DocumentIoFailure::write(format!("Ara PDF ayrıştırılamadı: {error}")))?;
    let page_map = doc.get_pages();
    for &page_index in target_pages {
        let Some(page_num) = page_index.checked_add(1) else {
            continue;
        };
        let Some(&page_id) = page_map.get(&page_num) else {
            continue;
        };
        let Some(annots) = doc
            .get_dictionary(page_id)
            .ok()
            .and_then(|dict| dict.get(b"Annots").ok())
            .and_then(|obj| resolve_obj(&doc, obj))
            .and_then(|obj| obj.as_array().ok())
            .cloned()
        else {
            continue;
        };
        let mut widgets = Vec::new();
        let mut preserved = Vec::new();
        for entry in annots {
            if is_widget_annot(&doc, &entry) {
                widgets.push(entry);
            } else {
                preserved.push(entry);
            }
        }
        if !preserved.is_empty() {
            let page_dict = doc.get_dictionary_mut(page_id).map_err(|error| {
                DocumentIoFailure::write(format!("Sayfa sözlüğü düzenlenemedi: {error}"))
            })?;
            page_dict.set(STASH_KEY, Object::Array(preserved));
            if widgets.is_empty() {
                page_dict.remove(b"Annots");
            } else {
                page_dict.set("Annots", Object::Array(widgets));
            }
        }
    }
    doc.save(output_path)
        .map_err(|error| DocumentIoFailure::write(format!("Ara PDF kaydedilemedi: {error}")))?;
    Ok(())
}

/// Hedef sayfalardaki form widget'larını PDFium'un kanonik `FPDFPage_Flatten(FLAT_NORMALDISPLAY)`
/// motoruyla sayfa içeriğine düzleştirir.
fn flatten_pages_with_pdfium(
    bindings: &dyn PdfiumLibraryBindings,
    input_path: &Path,
    password: Option<&str>,
    target_pages: &[u32],
    output_path: &Path,
) -> Result<(), DocumentIoFailure> {
    let input_str = input_path
        .to_str()
        .ok_or_else(|| DocumentIoFailure::write("Ara PDF yolu UTF-8 değil"))?;
    let document = RawDocument::open(bindings, input_str, password)
        .ok_or_else(|| DocumentIoFailure::write("Ara PDF düzleştirme için açılamadı"))?;
    for &page_index in target_pages {
        let index = c_int::try_from(page_index)
            .map_err(|_| DocumentIoFailure::preflight("Sayfa indeksi sınır dışı"))?;
        let page = bindings.FPDF_LoadPage(document.handle, index);
        if page.is_null() {
            return Err(DocumentIoFailure::write(format!(
                "Sayfa {} düzleştirme için açılamadı",
                page_index + 1
            )));
        }
        let result = bindings.FPDFPage_Flatten(page, FLAT_NORMALDISPLAY);
        bindings.FPDF_ClosePage(page);
        if result == FLATTEN_FAIL {
            return Err(DocumentIoFailure::write(format!(
                "Sayfa {} form alanları düzleştirilemedi",
                page_index + 1
            )));
        }
        // `FPDFPage_Flatten` sonrası sayfa handle'ı geçersizleşir; gizli/NoView widget kalıntısı
        // varsa sayfayı taze bir handle ile yeniden yükleyip kaldır.
        let reloaded = bindings.FPDF_LoadPage(document.handle, index);
        if !reloaded.is_null() {
            let remaining = bindings.FPDFPage_GetAnnotCount(reloaded);
            for idx in (0..remaining).rev() {
                let annot = bindings.FPDFPage_GetAnnot(reloaded, idx);
                if !annot.is_null() {
                    let is_widget = bindings.FPDFAnnot_GetSubtype(annot) == FPDF_ANNOT_WIDGET;
                    bindings.FPDFPage_CloseAnnot(annot);
                    if is_widget {
                        bindings.FPDFPage_RemoveAnnot(reloaded, idx);
                    }
                }
            }
            bindings.FPDF_ClosePage(reloaded);
        }
    }
    incremental_save::save_copy(bindings, document.handle, output_path, FPDF_FULL_REWRITE)
}

/// Widget dışı annotation'ları `/AGY_StashedAnnots` altından `/Annots`'a geri yükler, geçici
/// anahtarı siler, düzleştirilen widget'ları `/AcroForm /Fields` ve `/AcroForm /CO` içinden
/// temizler ve hiç widget kalmadıysa `/AcroForm`'u (ve imza geçersizse `/Perms /DocMDP`'yi)
/// kaldırır.
fn restore_annotations_and_clean_acroform(
    input_path: &Path,
    target_pages: &[u32],
    signatures_invalidated: bool,
    output_path: &Path,
) -> Result<(), DocumentIoFailure> {
    let bytes = std::fs::read(input_path).map_err(|error| {
        DocumentIoFailure::write(format!("Düzleştirilmiş PDF okunamadı: {error}"))
    })?;
    let mut doc = Document::load_mem(&bytes).map_err(|error| {
        DocumentIoFailure::write(format!("Düzleştirilmiş PDF ayrıştırılamadı: {error}"))
    })?;

    let target_set: HashSet<u32> = target_pages.iter().copied().collect();
    let page_map = doc.get_pages();

    // 1. Tüm sayfalarda `/AGY_StashedAnnots` geri yükle ve hedef sayfalarda widget kalıntısı bırakma.
    for (&page_num, &page_id) in &page_map {
        let page_index = page_num.saturating_sub(1);
        let stashed = doc
            .get_dictionary(page_id)
            .ok()
            .and_then(|dict| dict.get(STASH_KEY).ok())
            .and_then(|obj| resolve_obj(&doc, obj))
            .and_then(|obj| obj.as_array().ok())
            .cloned();

        let existing = doc
            .get_dictionary(page_id)
            .ok()
            .and_then(|dict| dict.get(b"Annots").ok())
            .and_then(|obj| resolve_obj(&doc, obj))
            .and_then(|obj| obj.as_array().ok())
            .cloned()
            .unwrap_or_default();

        let is_target = target_set.contains(&page_index);
        let mut combined: Vec<Object> = if is_target {
            existing
                .into_iter()
                .filter(|entry| !is_widget_annot(&doc, entry))
                .collect()
        } else {
            existing
        };
        if let Some(restored) = stashed {
            combined.extend(restored);
        }

        if let Ok(page_dict) = doc.get_dictionary_mut(page_id) {
            page_dict.remove(STASH_KEY);
            if combined.is_empty() {
                page_dict.remove(b"Annots");
            } else {
                page_dict.set("Annots", Object::Array(combined));
            }
        }
    }

    // 2. Belge genelinde hâlâ bir sayfada bulunan widget ObjectId'lerini topla.
    let mut remaining_widget_ids: HashSet<ObjectId> = HashSet::new();
    let mut has_inline_widget = false;
    for &page_id in page_map.values() {
        let Some(annots) = doc
            .get_dictionary(page_id)
            .ok()
            .and_then(|dict| dict.get(b"Annots").ok())
            .and_then(|obj| resolve_obj(&doc, obj))
            .and_then(|obj| obj.as_array().ok())
        else {
            continue;
        };
        for entry in annots {
            if is_widget_annot(&doc, entry) {
                if let Ok(id) = entry.as_reference() {
                    remaining_widget_ids.insert(id);
                } else {
                    has_inline_widget = true;
                }
            }
        }
    }

    // 3. `/AcroForm` temizliği (`/Fields`, `/CO`, tamamen boşsa `/AcroForm` kaldırılır).
    let no_widgets_left = remaining_widget_ids.is_empty() && !has_inline_widget;
    if no_widgets_left {
        if let Ok(catalog) = doc.catalog_mut() {
            catalog.remove(b"AcroForm");
        }
    } else {
        prune_acroform_fields_and_co(&mut doc, &remaining_widget_ids);
    }

    // 4. Tam yeniden yazım mevcut imzaları geçersiz kıldığı için `/Perms /DocMDP` kaldırılır.
    if signatures_invalidated {
        remove_doc_mdp(&mut doc);
    }

    doc.save(output_path).map_err(|error| {
        DocumentIoFailure::write(format!("Düzleştirilmiş PDF kaydedilemedi: {error}"))
    })?;
    Ok(())
}

/// Kısmi sayfa düzleştirmede `/AcroForm /Fields` ve `/AcroForm /CO` dizilerinden artık hiçbir
/// sayfada yer almayan düzleştirilmiş widget'ları özyinelemeli olarak budar.
fn prune_acroform_fields_and_co(doc: &mut Document, remaining_widgets: &HashSet<ObjectId>) {
    let acroform_ref = doc
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"AcroForm").ok())
        .and_then(|obj| obj.as_reference().ok());

    let fields = doc
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"AcroForm").ok())
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_dict().ok())
        .and_then(|af| af.get(b"Fields").ok())
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_array().ok())
        .cloned();

    let Some(fields) = fields else {
        return;
    };

    let mut surviving_nodes: HashSet<ObjectId> = HashSet::new();
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut pruned_fields = Vec::new();
    for entry in fields {
        if let Ok(id) = entry.as_reference() {
            if prune_field_node(
                doc,
                id,
                remaining_widgets,
                &mut surviving_nodes,
                &mut visited,
                0,
            ) {
                pruned_fields.push(Object::Reference(id));
            }
        }
    }

    // `/CO` içinden yalnızca hayatta kalan alan referanslarını tut.
    let pruned_co: Option<Vec<Object>> = doc
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"AcroForm").ok())
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_dict().ok())
        .and_then(|af| af.get(b"CO").ok())
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_array().ok())
        .map(|co| {
            co.iter()
                .filter(|entry| {
                    entry
                        .as_reference()
                        .ok()
                        .is_some_and(|id| surviving_nodes.contains(&id))
                })
                .cloned()
                .collect()
        });

    if let Some(af_id) = acroform_ref {
        if let Ok(af_dict) = doc.get_dictionary_mut(af_id) {
            af_dict.set("Fields", Object::Array(pruned_fields));
            if let Some(co) = pruned_co {
                if co.is_empty() {
                    af_dict.remove(b"CO");
                } else {
                    af_dict.set("CO", Object::Array(co));
                }
            }
        }
    } else if let Ok(catalog) = doc.catalog_mut() {
        if let Ok(Object::Dictionary(af_dict)) = catalog.get_mut(b"AcroForm") {
            af_dict.set("Fields", Object::Array(pruned_fields));
            if let Some(co) = pruned_co {
                if co.is_empty() {
                    af_dict.remove(b"CO");
                } else {
                    af_dict.set("CO", Object::Array(co));
                }
            }
        }
    }
}

fn prune_field_node(
    doc: &mut Document,
    node_id: ObjectId,
    remaining_widgets: &HashSet<ObjectId>,
    surviving_nodes: &mut HashSet<ObjectId>,
    visited: &mut HashSet<ObjectId>,
    depth: usize,
) -> bool {
    if depth >= MAX_STRUCTURAL_DEPTH || !visited.insert(node_id) {
        return false;
    }
    let kids = doc
        .get_dictionary(node_id)
        .ok()
        .and_then(|dict| dict.get(b"Kids").ok())
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_array().ok())
        .cloned();

    let Some(kids) = kids else {
        if remaining_widgets.contains(&node_id) {
            surviving_nodes.insert(node_id);
            return true;
        }
        return false;
    };

    let mut kept_kids = Vec::new();
    for kid in kids {
        if let Ok(kid_id) = kid.as_reference() {
            if prune_field_node(
                doc,
                kid_id,
                remaining_widgets,
                surviving_nodes,
                visited,
                depth + 1,
            ) {
                kept_kids.push(Object::Reference(kid_id));
            }
        }
    }
    if kept_kids.is_empty() {
        if remaining_widgets.contains(&node_id) {
            if let Ok(dict) = doc.get_dictionary_mut(node_id) {
                dict.remove(b"Kids");
            }
            surviving_nodes.insert(node_id);
            return true;
        }
        return false;
    }
    if let Ok(dict) = doc.get_dictionary_mut(node_id) {
        dict.set("Kids", Object::Array(kept_kids));
    }
    surviving_nodes.insert(node_id);
    true
}

fn remove_doc_mdp(doc: &mut Document) {
    let perms_ref = doc
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"Perms").ok())
        .and_then(|obj| obj.as_reference().ok());

    if let Some(perms_id) = perms_ref {
        let now_empty = if let Ok(perms) = doc.get_dictionary_mut(perms_id) {
            perms.remove(b"DocMDP");
            perms.is_empty()
        } else {
            false
        };
        if now_empty {
            if let Ok(catalog) = doc.catalog_mut() {
                catalog.remove(b"Perms");
            }
        }
    } else if let Ok(catalog) = doc.catalog_mut() {
        let now_empty = if let Ok(Object::Dictionary(perms)) = catalog.get_mut(b"Perms") {
            perms.remove(b"DocMDP");
            perms.is_empty()
        } else {
            false
        };
        if now_empty {
            catalog.remove(b"Perms");
        }
    }
}

// ---------------------------------------------------------------------------
// Kayıt sonrası PDFium doğrulaması
// ---------------------------------------------------------------------------

fn verify_flattened(
    document: &PdfDocument<'_>,
    expected: &ExpectedFlatten,
) -> Result<(), DocumentIoFailure> {
    if u32::from(document.pages().len()) != expected.page_count {
        return Err(DocumentIoFailure::invariant(
            "Düzleştirme sonrası sayfa sayısı değişti",
        ));
    }
    if expected.whole_document {
        let info = read_form_info(document);
        if info.form_type != FormType::None {
            return Err(DocumentIoFailure::invariant(format!(
                "Tüm belge düzleştirildi ancak form türü hâlâ {:?}",
                info.form_type
            )));
        }
    }
    for &page_index in &expected.target_pages {
        let remaining_widgets = read_page_form_fields(document, page_index).map_err(|error| {
            DocumentIoFailure::invariant(format!("Düzleştirilen sayfa okunamadı: {error:?}"))
        })?;
        if !remaining_widgets.is_empty() {
            return Err(DocumentIoFailure::invariant(format!(
                "Sayfa {} üzerinde hâlâ {} form widget'ı kaldı",
                page_index + 1,
                remaining_widgets.len()
            )));
        }
        let expected_kinds = expected
            .preserved_by_page
            .get(&page_index)
            .cloned()
            .unwrap_or_default();
        let actual_kinds: Vec<String> = annotations::read_page_annotations(document, page_index)
            .map_err(|error| {
                DocumentIoFailure::invariant(format!(
                    "Düzleştirilen sayfanın açıklamaları okunamadı: {error}"
                ))
            })?
            .into_iter()
            .filter(|annot| annot.annot_type != "Widget")
            .map(|a| a.annot_type)
            .collect();
        if actual_kinds != expected_kinds {
            return Err(DocumentIoFailure::invariant(format!(
                "Sayfa {} üzerindeki widget dışı açıklamalar korunamadı (beklenen {expected_kinds:?}, bulunan {actual_kinds:?})",
                page_index + 1
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::super::{FORM_XFA_UNSUPPORTED, SESSION_FORM_FLATTEN_NO_FIELDS};
    use super::*;
    use lopdf::dictionary;

    fn page_text(path: &Path, page: u16) -> String {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let doc = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|e| e.to_string())?;
            let p = doc.pages().get(page).map_err(|e| e.to_string())?;
            let text = p.text().map_err(|e| e.to_string())?;
            Ok(crate::worker::pdfium::full_page_text(&text))
        })
        .unwrap()
    }

    #[test]
    fn flattens_widgets_into_static_content_while_preserving_all_non_widget_annotations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.pdf");
        let mut f = FormFixture::new();
        // Text widget WITHOUT /AP (tests AP materialization before flatten!)
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("customer"), "V" => string("Ada Lovelace") },
            [50.0, 720.0, 300.0, 745.0],
        );
        // Rotated widget (/MK /R 90)
        f.widget(
            dictionary! {
                "FT" => "Tx", "T" => string("rot"), "V" => string("Vertical"),
                "MK" => dictionary! { "R" => 90 },
            },
            [350.0, 560.0, 380.0, 740.0],
        );
        // Checkbox
        f.checkbox("agree", [50.0, 680.0, 66.0, 696.0], "On", "On");
        // Hidden widget (must also be removed cleanly)
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("hidden_id"), "V" => string("secret"), "F" => 2 },
            [50.0, 640.0, 150.0, 660.0],
        );
        // Non-widget annotations: Highlight, Text (sticky note) + Popup, Ink, Square, Link!
        f.non_widget_annot(
            dictionary! {
                "Subtype" => "Highlight",
                "C" => vec![Object::Real(1.0), Object::Real(1.0), Object::Real(0.0)],
                "QuadPoints" => vec![
                    Object::Real(50.0), Object::Real(520.0), Object::Real(200.0), Object::Real(520.0),
                    Object::Real(50.0), Object::Real(500.0), Object::Real(200.0), Object::Real(500.0),
                ],
                "Contents" => string("Highlighted note"),
            },
            [50.0, 500.0, 200.0, 520.0],
        );
        let note_id = f.non_widget_annot(
            dictionary! {
                "Subtype" => "Text",
                "Contents" => string("Sticky comment"),
                "C" => vec![Object::Real(1.0), Object::Real(0.8), Object::Real(0.0)],
            },
            [50.0, 450.0, 74.0, 474.0],
        );
        f.non_widget_annot(
            dictionary! {
                "Subtype" => "Popup",
                "Parent" => note_id,
                "Open" => false,
            },
            [80.0, 420.0, 220.0, 474.0],
        );
        f.non_widget_annot(
            dictionary! {
                "Subtype" => "Ink",
                "C" => vec![Object::Real(0.0), Object::Real(0.0), Object::Real(1.0)],
                "InkList" => vec![Object::Array(vec![
                    Object::Real(60.0), Object::Real(360.0),
                    Object::Real(120.0), Object::Real(390.0),
                ])],
            },
            [55.0, 355.0, 125.0, 395.0],
        );
        f.non_widget_annot(
            dictionary! {
                "Subtype" => "Link",
                "A" => dictionary! { "S" => "URI", "URI" => string("https://example.com") },
            },
            [50.0, 300.0, 200.0, 320.0],
        );
        // Signature widget (invalidated on flatten!)
        f.signature_field(Some(1));
        f.save(&path, true);

        let (_, summary) =
            flatten_form_fields_report(path.to_string_lossy().to_string(), vec![], None).unwrap();

        assert_eq!(summary.flattened_widget_count, 5);
        assert!(summary.preserved_annotation_count >= 3, "{summary:?}");
        assert!(summary.signatures_invalidated);

        // Verify flattened text became real static page content (even though original had no /AP!).
        let text = page_text(&path, 0);
        assert!(
            text.contains("Ada Lovelace"),
            "flattened text missing: {text:?}"
        );

        // Verify zero stash keys, zero /AcroForm, zero /Perms /DocMDP, and Popup + Link still intact!
        let doc = Document::load(&path).unwrap();
        assert!(!doc.catalog().unwrap().has(b"AcroForm"));
        assert!(!doc.catalog().unwrap().has(b"Perms"));
        let page_id = *doc.get_pages().get(&1).unwrap();
        let page_dict = doc.get_dictionary(page_id).unwrap();
        assert!(!page_dict.has(STASH_KEY));
        let annots = page_dict.get(b"Annots").unwrap().as_array().unwrap();
        let subtypes: Vec<String> = annots
            .iter()
            .filter_map(|e| resolve_obj(&doc, e).and_then(|o| o.as_dict().ok()))
            .filter_map(|d| d.get(b"Subtype").ok()?.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .collect();
        assert_eq!(subtypes, vec!["Highlight", "Text", "Popup", "Ink", "Link"]);
    }

    #[test]
    fn partial_page_flatten_prunes_fields_and_co_while_keeping_other_pages_interactive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two-page.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("p1_field"), "V" => string("PageOne") },
            [50.0, 720.0, 260.0, 745.0],
        );
        f.signature_field(Some(2));
        f.next_page();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("p2_field"), "V" => string("PageTwo") },
            [50.0, 720.0, 260.0, 745.0],
        );
        f.save(&path, true);

        // Add /CO referencing both fields to verify partial flatten prunes /CO cleanly.
        let mut doc = Document::load(&path).unwrap();
        let af_id = doc
            .catalog()
            .unwrap()
            .get(b"AcroForm")
            .unwrap()
            .as_reference()
            .unwrap();
        let fields = doc
            .get_dictionary(af_id)
            .unwrap()
            .get(b"Fields")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        doc.get_dictionary_mut(af_id)
            .unwrap()
            .set("CO", Object::Array(fields));
        doc.save(&path).unwrap();

        let (_, summary) =
            flatten_form_fields_report(path.to_string_lossy().to_string(), vec![0], None).unwrap();
        assert_eq!(summary.flattened_widget_count, 2);
        // Guardrail #4: partial-page flatten still invalidates signatures (full rewrite).
        assert!(summary.signatures_invalidated);

        // Page 0 flattened, Page 1 still interactive!
        let (info, p0, p1) = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let d = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|e| e.to_string())?;
            Ok((
                read_form_info(&d),
                read_page_form_fields(&d, 0).unwrap(),
                read_page_form_fields(&d, 1).unwrap(),
            ))
        })
        .unwrap();
        assert_eq!(info.form_type, FormType::AcroForm);
        assert!(p0.is_empty());
        assert_eq!(p1.len(), 1);
        assert_eq!(p1[0].field_name, "p2_field");
        assert!(page_text(&path, 0).contains("PageOne"));

        // Verify /AcroForm /Fields and /CO only have 1 surviving field (p2_field).
        let doc = Document::load(&path).unwrap();
        let af = resolve_obj(&doc, doc.catalog().unwrap().get(b"AcroForm").unwrap())
            .unwrap()
            .as_dict()
            .unwrap();
        assert_eq!(af.get(b"Fields").unwrap().as_array().unwrap().len(), 1);
        assert_eq!(af.get(b"CO").unwrap().as_array().unwrap().len(), 1);
        assert!(!doc.catalog().unwrap().has(b"Perms"));

        // Flattening page 0 again fails with SESSION_FORM_FLATTEN_NO_FIELDS!
        let err = flatten_form_fields_report(path.to_string_lossy().to_string(), vec![0], None)
            .unwrap_err();
        assert_eq!(err.code, SESSION_FORM_FLATTEN_NO_FIELDS);
    }

    #[test]
    fn flatten_rejects_xfa_full_and_allows_xfa_foreground() {
        let dir = tempfile::tempdir().unwrap();
        let full_path = dir.path().join("xfa-full.pdf");
        xfa_full_fixture(&full_path);
        let before = std::fs::read(&full_path).unwrap();
        let err = flatten_form_fields_report(full_path.to_string_lossy().to_string(), vec![], None)
            .unwrap_err();
        assert_eq!(err.code, FORM_XFA_UNSUPPORTED);
        assert_eq!(std::fs::read(&full_path).unwrap(), before);

        let hybrid_path = dir.path().join("xfa-hybrid.pdf");
        xfa_foreground_fixture(&hybrid_path);
        let (_, summary) =
            flatten_form_fields_report(hybrid_path.to_string_lossy().to_string(), vec![], None)
                .unwrap();
        assert_eq!(summary.flattened_widget_count, 1);
        assert!(!summary.signatures_invalidated);
        assert!(page_text(&hybrid_path, 0).contains("Ada"));
    }

    #[test]
    fn flatten_request_validation_and_structural_bounds_are_enforced() {
        assert!(validate_request(&[]).is_ok());
        assert!(validate_request(&[0, 1]).is_ok());
        assert!(validate_request(&[0, 0]).is_err());
        let too_many: Vec<u32> = (0..=crate::job_worker::MAX_JOB_PAGES as u32).collect();
        assert!(validate_request(&too_many).is_err());

        // Plain PDF without AcroForm -> SESSION_FORM_FLATTEN_INVALID, untouched.
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.pdf");
        FormFixture::new().save(&plain, false);
        let before = std::fs::read(&plain).unwrap();
        let err = flatten_form_fields_report(plain.to_string_lossy().to_string(), vec![], None)
            .unwrap_err();
        assert_eq!(err.code, super::super::SESSION_FORM_FLATTEN_INVALID);
        assert_eq!(std::fs::read(&plain).unwrap(), before);

        // Out-of-range page index -> SESSION_FORM_FLATTEN_INVALID.
        let form = dir.path().join("form.pdf");
        standard_fixture(&form);
        let err = flatten_form_fields_report(form.to_string_lossy().to_string(), vec![5], None)
            .unwrap_err();
        assert_eq!(err.code, super::super::SESSION_FORM_FLATTEN_INVALID);

        // Cyclic /Kids graph in prune_field_node terminates safely within MAX_STRUCTURAL_DEPTH.
        let mut cyclic_doc = Document::with_version("1.7");
        let a = cyclic_doc.new_object_id();
        let b = cyclic_doc.new_object_id();
        cyclic_doc.objects.insert(
            a,
            Object::Dictionary(dictionary! { "Kids" => vec![Object::Reference(b)] }),
        );
        cyclic_doc.objects.insert(
            b,
            Object::Dictionary(dictionary! { "Kids" => vec![Object::Reference(a)] }),
        );
        let remaining = HashSet::new();
        let mut surviving = HashSet::new();
        let mut visited = HashSet::new();
        assert!(!prune_field_node(
            &mut cyclic_doc,
            a,
            &remaining,
            &mut surviving,
            &mut visited,
            0
        ));
    }
}
