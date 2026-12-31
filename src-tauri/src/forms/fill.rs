//! Form taslaklarını belgeye yazma (docs/engineering/form-filling-plan.md, Faz 3).
//!
//! Yalnız job worker'da, session snapshot'ının kopyası üzerinde `atomic_write_pdf` içinde
//! çalışır. Değerler PDFium'un form-fill ortamından yazılır (`FORM_*`): PDFium `/V`, `/AS`
//! ve `/AP`'yi birlikte günceller (bkz. plan, Faz 0). pdfium-render'ın `PdfDocument`'i belge
//! ve form handle'larını açmadığı ve `FORM_OnAfterLoadPage`'i çağırmadığı için ham
//! binding'ler kullanılır; pdfium-render'ın form setter'ları kullanılmaz.
//!
//! Doğrulama iki katmanlıdır. Yazmadan önce her edit belgeye karşı denetlenir: alan adı ile
//! annotation indeksi eşleşmeli, alan türü değer türüne uymalı, alan read-only olmamalı
//! (PDFium read-only alana yazmayı engellemiyor). Yazdıktan sonra değer PDFium'dan geri
//! okunur: PDFium MaxLen'i aşan metni sessizce kırptığı için farklı geri gelen değer
//! reddedilir. Kayıttan sonra `atomic_write_pdf`'in doğrulama adımı geçici dosyayı yeniden
//! açıp Faz 1 okuyucusuyla aynı değerleri bekler.
//!
//! Kayıt artımlıdır (`FPDF_INCREMENTAL`): orijinal baytlar korunur ve değişiklikler sona
//! eklenir, böylece mevcut dijital imzalar kendi revizyonları için geçerli kalır.
//!
//! Acrobat'ın Format, Validate ve Calculate sekmelerinin yazdığı AF betikleri ([`super::af`])
//! JavaScript motoru olmadan çalışır. Betikler PDFium'dan (`FPDFAnnot_GetFormAdditionalAction
//! JavaScript`) okunur:
//! - Metin edit'i önce Keystroke'tan geçer (biçime uymayan değer reddedilir, sayılar
//!   normalleşir), sonra Validate'ten (aralık dışı değer reddedilir).
//! - Biçimli alanın görünüm akışı biçimli metni çizer (`$1,234.50`), `/V` ham değeri tutar
//!   (`1234.5`); Acrobat da böyle saklar. Bu yalnız widget'ı alanın kendisi olan (`/T` taşıyan)
//!   widget'larda yapılır; diğerlerinde görünüm ham değeri çizer.
//! - Edit'lerden sonra hesaplanan metin alanları yeniden hesaplanır ve değişenler yazılır.
//!   Sıra `/CO` değil bağımlılık sırasıdır: her alan okuduğu hesaplanan alanlardan sonra
//!   çalışır (döngüdekiler belge sırasıyla bir kez). Acrobat `/CO`'yu izler; `/CO` yanlış
//!   sıralıysa Acrobat eski değeri kullanır, biz kullanmayız.
//!
//! AF dışındaki özel betikler çalıştırılmaz; o alanlar biçimsiz/hesaplanmamış kalır.

use super::af;
use super::{
    check_form_type_for_mutation, FormFieldKind, FormMutationError, MAX_FORM_OPTIONS_PER_FIELD,
    MAX_FORM_TEXT_CHARS, SESSION_FORM_FILL_INVALID,
};
use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure,
};
use crate::incremental_save::{self, RawDocument};
use crate::pdf_permissions::{RequiredPermission, DOCUMENT_SESSION_PERMISSION_DENIED};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::os::raw::{c_int, c_ulong};
use std::path::{Path, PathBuf};

/// Tek istekte en fazla edit sayısı.
pub const MAX_FORM_EDITS: usize = 500;
/// Tek istekteki tüm metin değerlerinin toplam karakter sınırı (job isteği 1 MiB ile sınırlı).
pub const MAX_FORM_EDIT_TEXT_TOTAL_CHARS: usize = 256 * 1024;

const OPERATION: &str = "fill_form_fields";
pub(super) const FPDF_ANNOT_WIDGET: i32 = 20;
pub(super) const FIELD_FLAG_READ_ONLY: c_int = 1;
pub(super) const FIELD_FLAG_PASSWORD: c_int = 1 << 13;
pub(super) const FIELD_FLAG_NO_TOGGLE_TO_OFF: c_int = 1 << 14;
pub(super) const FIELD_FLAG_EDIT: c_int = 1 << 18;
pub(super) const CHOICE_FLAG_MULTI_SELECT: c_int = 1 << 21;
pub(super) const ANNOT_FLAG_INVISIBLE: c_int = 1;
pub(super) const ANNOT_FLAG_HIDDEN: c_int = 1 << 1;
pub(super) const ANNOT_FLAG_NOVIEW: c_int = 1 << 5;
pub(super) const FPDF_FORMFIELD_PUSHBUTTON: c_int = 1;
pub(super) const FPDF_FORMFIELD_CHECKBOX: c_int = 2;
pub(super) const FPDF_FORMFIELD_RADIOBUTTON: c_int = 3;
pub(super) const FPDF_FORMFIELD_COMBOBOX: c_int = 4;
pub(super) const FPDF_FORMFIELD_LISTBOX: c_int = 5;
pub(super) const FPDF_FORMFIELD_TEXTFIELD: c_int = 6;
pub(super) const FPDF_FORMFIELD_SIGNATURE: c_int = 7;
const FPDF_ANNOT_AACTION_KEY_STROKE: c_int = 12;
const FPDF_ANNOT_AACTION_FORMAT: c_int = 13;
const FPDF_ANNOT_AACTION_VALIDATE: c_int = 14;
const FPDF_ANNOT_AACTION_CALCULATE: c_int = 15;
const FLAT_NORMALDISPLAY: c_int = 0;
const FLATTEN_FAIL: c_int = 0;

/// Option A glif kaybı tespiti sınırları (DoS koruması).
const MAX_GLYPH_CHECK_PAGES: usize = 32;
const MAX_GLYPH_CHECK_FIELDS: usize = 100;
const MAX_GLYPH_CHECK_CHARS_PER_FIELD: usize = 4_096;
const MAX_GLYPH_CHECK_PAGE_OBJECTS: c_int = 50_000;
const MAX_GLYPH_EXTRACT_UNITS: usize = 16_384;
const BOUNDED_TEXT_PADDING_PT: f64 = 2.0;

/// Yazma sonrası PDFium görünüm akışında (`/AP`) çizilemeyen karakterlerin bildirimi
/// (docs/engineering/form-filling-plan.md, Faz 0b Seçenek A).
///
/// `stored_value`, `/AP`'ye çizilmesi beklenen değeri (AF biçimi aktifse biçimli metni, yoksa
/// ham `/V` değerini) taşır; frontend bunu opak DOM katmanında gösterir.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FormAppearanceWarning {
    pub page_index: u32,
    pub annot_index: u32,
    pub field_name: String,
    pub undrawn_chars: Vec<String>,
    pub stored_value: String,
}

/// Bir alan betiğinin okunacak en fazla uzunluğu (UTF-16LE bayt, sonlandırıcı dahil). Daha
/// uzun betik okunmaz; alan o betik yokmuş gibi davranır.
const MAX_FIELD_SCRIPT_BYTES: c_ulong = 64 * 1024;
/// Yeniden hesaplama için taranacak en fazla widget sayısı.
const MAX_CALCULATION_WIDGETS: usize = 100_000;
/// En fazla hesaplanan alan sayısı; sıralama bu sayının karesiyle büyür.
const MAX_CALCULATED_FIELDS: usize = 2_000;

/// Bir widget'a yazılacak değer. `field_name` ve `annot_index` birlikte doğrulanır:
/// annotation indeksi okumadan bu yana kaydıysa istek reddedilir.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FormFieldEdit {
    pub page_index: u32,
    pub annot_index: u32,
    pub field_name: String,
    #[serde(flatten)]
    pub value: FormFieldValue,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FormFieldValue {
    Text {
        text: String,
    },
    Checkbox {
        checked: bool,
    },
    /// Bu widget'ı grubunda seçili yap.
    Radio,
    /// Seçili seçenek indeksleri (combo için tam bir tane).
    Choice {
        selected: Vec<u32>,
    },
}

/// İsteğin belgeden bağımsız denetimi; session preflight'ı ve job worker aynı kuralı uygular.
pub fn validate_request(edits: &[FormFieldEdit]) -> Result<(), String> {
    if edits.is_empty() {
        return Err("Form yazma isteği boş".to_string());
    }
    if edits.len() > MAX_FORM_EDITS {
        return Err(format!(
            "Form yazma isteği {MAX_FORM_EDITS} edit sınırını aşıyor"
        ));
    }
    let mut names = HashSet::new();
    let mut total_chars = 0usize;
    for edit in edits {
        let name_chars = edit.field_name.chars().count();
        if name_chars == 0 || name_chars > MAX_FORM_TEXT_CHARS {
            return Err("Form alanı adı boş veya çok uzun".to_string());
        }
        if !names.insert(edit.field_name.as_str()) {
            return Err(format!(
                "'{}' alanı istekte birden fazla kez yer alıyor",
                edit.field_name
            ));
        }
        match &edit.value {
            FormFieldValue::Text { text } => {
                let chars = text.chars().count();
                if chars > MAX_FORM_TEXT_CHARS {
                    return Err(format!(
                        "'{}' değeri {MAX_FORM_TEXT_CHARS} karakter sınırını aşıyor",
                        edit.field_name
                    ));
                }
                if text.contains('\0') {
                    return Err(format!(
                        "'{}' değeri NUL karakteri içeriyor",
                        edit.field_name
                    ));
                }
                total_chars += chars;
            }
            FormFieldValue::Choice { selected } => {
                if selected.len() > MAX_FORM_OPTIONS_PER_FIELD {
                    return Err(format!("'{}' seçimi çok uzun", edit.field_name));
                }
                let unique: HashSet<_> = selected.iter().collect();
                if unique.len() != selected.len() {
                    return Err(format!(
                        "'{}' seçimi tekrar eden indeks içeriyor",
                        edit.field_name
                    ));
                }
            }
            FormFieldValue::Checkbox { .. } | FormFieldValue::Radio => {}
        }
    }
    if total_chars > MAX_FORM_EDIT_TEXT_TOTAL_CHARS {
        return Err(format!(
            "Form yazma isteğindeki toplam metin {MAX_FORM_EDIT_TEXT_TOTAL_CHARS} karakter sınırını aşıyor"
        ));
    }
    Ok(())
}

/// `file_path`'teki PDF'in form alanlarını yerinde, atomik olarak doldurur ve Option A
/// görünüm akışı glif kaybı uyarılarını döndürür.
pub(crate) fn fill_form_fields_report_with_warnings(
    file_path: String,
    edits: Vec<FormFieldEdit>,
    password: Option<String>,
) -> Result<(AtomicWriteReport, Vec<FormAppearanceWarning>), FormMutationError> {
    if let Err(detail) = validate_request(&edits) {
        let io = DocumentIoError::new(
            OPERATION,
            crate::document_io::DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail.clone(),
        );
        return Err(FormMutationError {
            code: SESSION_FORM_FILL_INVALID,
            detail,
            io: Some(Box::new(io)),
        });
    }
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let typed_error: Cell<Option<&'static str>> = Cell::new(None);
    let warnings_slot: RefCell<Vec<FormAppearanceWarning>> = RefCell::new(Vec::new());
    let result = atomic_write_pdf_with_credential(
        OPERATION,
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        |pdfium, temp| {
            let (expected, warnings) = fill_and_save(
                pdfium.bindings(),
                &source,
                password.as_deref(),
                &edits,
                temp,
                &typed_error,
            )?;
            *warnings_slot.borrow_mut() = warnings;
            Ok(expected)
        },
        |document, expected| verify_saved(document, expected),
    );
    match result {
        Ok(report) => Ok((report, warnings_slot.into_inner())),
        Err(io) => Err(FormMutationError::from_io(
            io,
            typed_error.get(),
            SESSION_FORM_FILL_INVALID,
        )),
    }
}

/// `file_path`'teki PDF'in form alanlarını yerinde, atomik olarak doldurur.
pub(crate) fn fill_form_fields_report(
    file_path: String,
    edits: Vec<FormFieldEdit>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    fill_form_fields_report_with_warnings(file_path, edits, password)
        .map(|(report, _)| report)
        .map_err(|error| {
            error.io.map(|io| *io).unwrap_or_else(|| {
                DocumentIoError::new(
                    OPERATION,
                    crate::document_io::DocumentIoStage::Preflight,
                    CommitState::Prepared,
                    error.detail,
                )
            })
        })
}

/// Checkbox ve radyo widget'larının dışa aktarma (açık durum) değerleri, `(sayfa, annotation
/// indeksi)` anahtarıyla. XFDF içe aktarması bir radyo grubunun hangi düğmesinin seçileceğini
/// bundan bulur. Yalnız okur; belge kaydedilmez.
pub(crate) fn widget_export_values(
    bindings: &dyn PdfiumLibraryBindings,
    source: &Path,
    password: Option<&str>,
) -> Result<HashMap<(u32, u32), String>, DocumentIoFailure> {
    const FPDF_ANNOT_WIDGET: FPDF_ANNOTATION_SUBTYPE = 20;
    const FPDF_FORMFIELD_CHECKBOX: c_int = 2;
    const FPDF_FORMFIELD_RADIOBUTTON: c_int = 3;
    let path = source
        .to_str()
        .ok_or_else(|| DocumentIoFailure::preflight("PDF yolu UTF-8 değil"))?;
    let document = RawDocument::open(bindings, path, password)
        .ok_or_else(|| DocumentIoFailure::preflight("PDF form değerleri için açılamadı"))?;
    let form = FormEnvironment::init(bindings, &document)?;
    let mut values = HashMap::new();
    for page_index in 0..u32::from(document.page_count()?) {
        let page = RawPage::load(bindings, &document, &form, page_index)?;
        for index in 0..bindings.FPDFPage_GetAnnotCount(page.handle) {
            let Ok(annotation) = RawAnnotation::get(bindings, &page, index) else {
                continue;
            };
            if bindings.FPDFAnnot_GetSubtype(annotation.handle) != FPDF_ANNOT_WIDGET
                || !matches!(
                    bindings.FPDFAnnot_GetFormFieldType(form.handle, annotation.handle),
                    FPDF_FORMFIELD_CHECKBOX | FPDF_FORMFIELD_RADIOBUTTON
                )
            {
                continue;
            }
            let length = bindings.FPDFAnnot_GetFormFieldExportValue(
                form.handle,
                annotation.handle,
                std::ptr::null_mut(),
                0,
            );
            if length <= 2 || length > 4096 {
                continue;
            }
            let mut buffer = vec![0u16; (length / 2) as usize];
            if bindings.FPDFAnnot_GetFormFieldExportValue(
                form.handle,
                annotation.handle,
                buffer.as_mut_ptr(),
                length,
            ) != length
            {
                continue;
            }
            buffer.pop();
            values.insert(
                (page_index, index as u32),
                String::from_utf16_lossy(&buffer),
            );
        }
    }
    Ok(values)
}

/// Yazılan bir widget'ın kayıttan sonra okunması beklenen durumu.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExpectedWidget {
    pub(super) page_index: u32,
    pub(super) annot_index: u32,
    pub(super) field_name: String,
    pub(super) value: FormFieldValue,
}

#[derive(Debug, Clone)]
struct GlyphCheckTarget {
    page_index: u32,
    annot_index: u32,
    field_name: String,
    expected_display: String,
    rect: [f64; 4],
}

fn fill_and_save(
    bindings: &dyn PdfiumLibraryBindings,
    source: &Path,
    password: Option<&str>,
    edits: &[FormFieldEdit],
    temp: &Path,
    error_code: &Cell<Option<&'static str>>,
) -> Result<(Vec<ExpectedWidget>, Vec<FormAppearanceWarning>), DocumentIoFailure> {
    let source_str = source
        .to_str()
        .ok_or_else(|| DocumentIoFailure::preflight("PDF yolu UTF-8 değil"))?;
    let document = RawDocument::open_for_mutation_with_permission(
        bindings,
        source,
        password,
        RequiredPermission::FillForms,
    )
    .inspect_err(|failure| {
        if failure.detail.contains("güvenlik izinleri") {
            error_code.set(Some(DOCUMENT_SESSION_PERMISSION_DENIED));
        }
    })?;
    check_form_type_for_mutation(
        bindings.FPDF_GetFormType(document.handle),
        SESSION_FORM_FILL_INVALID,
        error_code,
    )?;
    let form = FormEnvironment::init(bindings, &document)?;
    let page_count = u32::try_from(bindings.FPDF_GetPageCount(document.handle)).unwrap_or(0);

    let mut by_page: BTreeMap<u32, Vec<&FormFieldEdit>> = BTreeMap::new();
    for edit in edits {
        if edit.page_index >= page_count {
            return Err(DocumentIoFailure::preflight(format!(
                "'{}' için sayfa {} yok (sayfa sayısı {page_count})",
                edit.field_name, edit.page_index
            )));
        }
        by_page.entry(edit.page_index).or_default().push(edit);
    }

    let mut expected = Vec::with_capacity(edits.len());
    let mut glyph_targets: Vec<GlyphCheckTarget> = Vec::new();
    // Edit'lerden sonra alanların `/V` değerleri; hesaplamalar bunları okur.
    let mut edited = BTreeMap::new();
    for (page_index, page_edits) in by_page {
        let page = RawPage::load(bindings, &document, &form, page_index)?;
        for edit in page_edits {
            let (stored, field_value, glyph_target) =
                apply_edit(bindings, &form, &page, page_index, edit)?;
            edited.insert(edit.field_name.clone(), field_value);
            expected.push(ExpectedWidget {
                page_index,
                annot_index: edit.annot_index,
                field_name: edit.field_name.clone(),
                value: stored,
            });
            if let Some(target) = glyph_target {
                glyph_targets.push(target);
            }
        }
    }

    let fields = scan_fields(bindings, source_str, password)?;
    let calculated = recalculate(&fields, &edited)?;
    let mut writes_by_page: BTreeMap<u32, Vec<&CalculatedValue>> = BTreeMap::new();
    for write in &calculated {
        writes_by_page
            .entry(write.page_index)
            .or_default()
            .push(write);
    }
    for (page_index, writes) in writes_by_page {
        let page = RawPage::load(bindings, &document, &form, page_index)?;
        for write in writes {
            let annot_index = c_int::try_from(write.annot_index)
                .map_err(|_| DocumentIoFailure::write("Annotation indeksi sınır dışı"))?;
            let annot = RawAnnotation::get(bindings, &page, annot_index)?;
            if field_name(bindings, &form, &annot) != write.field_name {
                return Err(DocumentIoFailure::write(format!(
                    "Hesaplanan '{}' alanı belgede yerinde değil",
                    write.field_name
                )));
            }
            let display_text = write_text(
                bindings,
                &form,
                &page,
                &annot,
                &write.field_name,
                &write.value,
                &write.format,
            )?;
            // Kullanıcı hesaplanan alanı da düzenlediyse hesaplanan değer kazanır.
            expected.retain(|item| item.field_name != write.field_name);
            expected.push(ExpectedWidget {
                page_index,
                annot_index: write.annot_index,
                field_name: write.field_name.clone(),
                value: FormFieldValue::Text {
                    text: write.value.clone(),
                },
            });
            glyph_targets.retain(|item| item.field_name != write.field_name);
            let flags = bindings.FPDFAnnot_GetFormFieldFlags(form.handle, annot.handle);
            if let Some(target) = build_glyph_check_target(
                bindings,
                &annot,
                page_index,
                write.annot_index,
                &write.field_name,
                flags,
                display_text,
            ) {
                glyph_targets.push(target);
            }
        }
    }

    drop(form);
    let affected_pages: Vec<u32> = expected.iter().map(|item| item.page_index).collect();
    let mode = incremental_save::save_mutation_for_pages_with_credential(
        &document,
        source,
        temp,
        &affected_pages,
        password,
    )?;
    let appearance_warnings = detect_undrawn_glyphs(bindings, temp, password, &glyph_targets);
    tracing::info!(
        operation = OPERATION,
        write_mode = ?mode,
        calculated_fields = calculated.len(),
        appearance_warnings = appearance_warnings.len(),
        "Form değerleri yazıldı"
    );
    Ok((expected, appearance_warnings))
}

fn build_glyph_check_target(
    bindings: &dyn PdfiumLibraryBindings,
    annot: &RawAnnotation<'_>,
    page_index: u32,
    annot_index: u32,
    field_name: &str,
    field_flags: c_int,
    expected_display: String,
) -> Option<GlyphCheckTarget> {
    if field_flags & FIELD_FLAG_PASSWORD != 0 {
        return None;
    }
    let annot_flags = bindings.FPDFAnnot_GetFlags(annot.handle);
    if annot_flags & (ANNOT_FLAG_INVISIBLE | ANNOT_FLAG_HIDDEN | ANNOT_FLAG_NOVIEW) != 0 {
        return None;
    }
    if !expected_display
        .chars()
        .any(|c| !c.is_whitespace() && !c.is_control())
    {
        return None;
    }
    let mut rect = FS_RECTF {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    if !bindings.is_true(bindings.FPDFAnnot_GetRect(annot.handle, &mut rect)) {
        return None;
    }
    let (left, right) = (
        f64::from(rect.left).min(f64::from(rect.right)),
        f64::from(rect.left).max(f64::from(rect.right)),
    );
    let (bottom, top) = (
        f64::from(rect.bottom).min(f64::from(rect.top)),
        f64::from(rect.bottom).max(f64::from(rect.top)),
    );
    if !left.is_finite()
        || !right.is_finite()
        || !bottom.is_finite()
        || !top.is_finite()
        || (right - left) <= 0.01
        || (top - bottom) <= 0.01
    {
        return None;
    }
    Some(GlyphCheckTarget {
        page_index,
        annot_index,
        field_name: field_name.to_string(),
        expected_display,
        rect: [left, bottom, right, top],
    })
}

/// Bir edit'i yazar. Kayıttan sonra beklenen değeri (metin Keystroke'la normalleşmiş olabilir),
/// alanın hesaplamaların okuyacağı `/V` değerini ve varsa glif kaybı kontrol hedefini döndürür.
fn apply_edit(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    page: &RawPage<'_>,
    page_index: u32,
    edit: &FormFieldEdit,
) -> Result<(FormFieldValue, String, Option<GlyphCheckTarget>), DocumentIoFailure> {
    let annot_index = c_int::try_from(edit.annot_index)
        .map_err(|_| DocumentIoFailure::preflight("Annotation indeksi sınır dışı"))?;
    if annot_index >= bindings.FPDFPage_GetAnnotCount(page.handle) {
        return Err(DocumentIoFailure::preflight(format!(
            "'{}' için annotation {} sayfada yok",
            edit.field_name, edit.annot_index
        )));
    }
    let annot = RawAnnotation::get(bindings, page, annot_index)?;
    if bindings.FPDFAnnot_GetSubtype(annot.handle) != FPDF_ANNOT_WIDGET {
        return Err(DocumentIoFailure::preflight(format!(
            "Annotation {} bir form widget'ı değil",
            edit.annot_index
        )));
    }
    let name = field_name(bindings, form, &annot);
    if name != edit.field_name {
        return Err(DocumentIoFailure::preflight(format!(
            "Annotation {} '{}' alanına ait, istek '{}' bekliyordu; belge okumadan bu yana değişmiş",
            edit.annot_index, name, edit.field_name
        )));
    }
    let field_type = bindings.FPDFAnnot_GetFormFieldType(form.handle, annot.handle);
    let expected_kind = match &edit.value {
        FormFieldValue::Text { .. } => field_type == FPDF_FORMFIELD_TEXTFIELD,
        FormFieldValue::Checkbox { .. } => field_type == FPDF_FORMFIELD_CHECKBOX,
        FormFieldValue::Radio => field_type == FPDF_FORMFIELD_RADIOBUTTON,
        FormFieldValue::Choice { .. } => {
            field_type == FPDF_FORMFIELD_COMBOBOX || field_type == FPDF_FORMFIELD_LISTBOX
        }
    };
    if !expected_kind {
        return Err(DocumentIoFailure::preflight(format!(
            "'{}' alanının türü istenen değerle uyuşmuyor",
            edit.field_name
        )));
    }
    let flags = bindings.FPDFAnnot_GetFormFieldFlags(form.handle, annot.handle);
    if flags & FIELD_FLAG_READ_ONLY != 0 {
        return Err(DocumentIoFailure::preflight(format!(
            "'{}' alanı read-only",
            edit.field_name
        )));
    }

    let mut glyph_display: Option<String> = None;
    let stored = match &edit.value {
        FormFieldValue::Text { text } => {
            let actions = field_actions(bindings, form, &annot);
            let raw = af::keystroke(&actions.format, &edit.field_name, text)
                .map_err(DocumentIoFailure::preflight)?;
            af::validate(&actions.validate, &raw).map_err(DocumentIoFailure::preflight)?;
            let displayed = write_text(
                bindings,
                form,
                page,
                &annot,
                &edit.field_name,
                &raw,
                &actions.format,
            )?;
            glyph_display = Some(displayed);
            FormFieldValue::Text { text: raw }
        }
        FormFieldValue::Checkbox { checked } => {
            if is_checked(bindings, form, &annot) != *checked {
                press_space(bindings, form, page, &annot)?;
            }
            if is_checked(bindings, form, &annot) != *checked {
                return Err(DocumentIoFailure::write(format!(
                    "'{}' checkbox durumu değiştirilemedi",
                    edit.field_name
                )));
            }
            edit.value.clone()
        }
        FormFieldValue::Radio => {
            if !is_checked(bindings, form, &annot) {
                press_space(bindings, form, page, &annot)?;
            }
            if !is_checked(bindings, form, &annot) {
                return Err(DocumentIoFailure::write(format!(
                    "'{}' radio düğmesi seçilemedi",
                    edit.field_name
                )));
            }
            edit.value.clone()
        }
        FormFieldValue::Choice { selected } => {
            write_choice(
                bindings, form, page, &annot, edit, selected, field_type, flags,
            )?;
            if field_type == FPDF_FORMFIELD_COMBOBOX {
                glyph_display = Some(field_value(bindings, form, &annot));
            }
            edit.value.clone()
        }
    };
    let current_value = field_value(bindings, form, &annot);
    let glyph_target = glyph_display.and_then(|display| {
        build_glyph_check_target(
            bindings,
            &annot,
            page_index,
            edit.annot_index,
            &edit.field_name,
            flags,
            display,
        )
    });
    Ok((stored, current_value, glyph_target))
}

/// Metin alanına ham değeri yazar ve görünüm akışına (`/AP`) çizilen metni döndürür. Alanın
/// biçimi varsa görünüm akışı biçimli metni çizer ve `/V` ham değeri tutar (Acrobat'ın saklama
/// biçimi); bu ancak widget sözlüğü alanın kendisiyse (`/T` taşıyorsa) güvenlidir, yoksa `/V`
/// widget'a yazılırdı. Biçimli metin yazılamazsa (ör. MaxLen onu keserse) görünüm ham değeri
/// çizer.
pub(super) fn write_text(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    page: &RawPage<'_>,
    annot: &RawAnnotation<'_>,
    field_name: &str,
    raw: &str,
    format: &af::Format,
) -> Result<String, DocumentIoFailure> {
    let display = af::format_value(format, raw);
    if display != raw && bindings.is_true(bindings.FPDFAnnot_HasKey(annot.handle, "T")) {
        replace_text(bindings, form, page, annot, field_name, &display)?;
        let raw_value = wide(raw);
        if same_text(&field_value(bindings, form, annot), &display)
            && bindings.is_true(bindings.FPDFAnnot_SetStringValue(
                annot.handle,
                "V",
                raw_value.as_ptr(),
            ))
            && same_text(&field_value(bindings, form, annot), raw)
        {
            return Ok(display);
        }
    }
    replace_text(bindings, form, page, annot, field_name, raw)?;

    let written = field_value(bindings, form, annot);
    if same_text(&written, raw) {
        return Ok(raw.to_string());
    }
    let requested = normalize_newlines(raw);
    let stored = normalize_newlines(&written);
    if requested.starts_with(&stored) {
        return Err(DocumentIoFailure::preflight(format!(
            "'{field_name}' alanı en fazla {} karakter kabul ediyor (MaxLen)",
            stored.chars().count()
        )));
    }
    Err(DocumentIoFailure::write(format!(
        "'{field_name}' alanına yazılan değer PDFium'dan farklı geri okundu"
    )))
}

pub(super) fn replace_text(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    page: &RawPage<'_>,
    annot: &RawAnnotation<'_>,
    field_name: &str,
    text: &str,
) -> Result<(), DocumentIoFailure> {
    focus(bindings, form, annot, field_name)?;
    bindings.FORM_SelectAllText(form.handle, page.handle);
    let wide = wide(text);
    bindings.FORM_ReplaceSelection(form.handle, page.handle, wide.as_ptr());
    bindings.FORM_ForceToKillFocus(form.handle);
    Ok(())
}

pub(super) fn same_text(left: &str, right: &str) -> bool {
    normalize_newlines(left) == normalize_newlines(right)
}

pub(super) fn field_name(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
) -> String {
    wide_string(|buffer, length| {
        bindings.FPDFAnnot_GetFormFieldName(form.handle, annot.handle, buffer, length)
    })
}

pub(super) fn field_value(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
) -> String {
    wide_string(|buffer, length| {
        bindings.FPDFAnnot_GetFormFieldValue(form.handle, annot.handle, buffer, length)
    })
}

/// Alanın Format, Keystroke, Validate ve Calculate betikleri. PDFium betiği alan sözlüğünden
/// (kalıtımla) okur.
pub(super) fn field_actions(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
) -> af::Actions {
    let script = |event: c_int| {
        let fetch = |buffer: *mut FPDF_WCHAR, length: c_ulong| {
            bindings.FPDFAnnot_GetFormAdditionalActionJavaScript(
                form.handle,
                annot.handle,
                event,
                buffer,
                length,
            )
        };
        let length = fetch(std::ptr::null_mut(), 0);
        if length > MAX_FIELD_SCRIPT_BYTES {
            tracing::warn!(
                operation = OPERATION,
                event,
                length,
                "Alan betiği sınırdan uzun; okunmadı"
            );
            return None;
        }
        Some(wide_string(fetch)).filter(|script| !script.is_empty())
    };
    af::actions_from_scripts(
        script(FPDF_ANNOT_AACTION_FORMAT).as_deref(),
        script(FPDF_ANNOT_AACTION_KEY_STROKE).as_deref(),
        script(FPDF_ANNOT_AACTION_VALIDATE).as_deref(),
        script(FPDF_ANNOT_AACTION_CALCULATE).as_deref(),
    )
}

// ---------------------------------------------------------------------------
// Yeniden hesaplama
// ---------------------------------------------------------------------------

/// Bir alanın hesaplama için okunan durumu (belge sırasındaki ilk widget'ından).
pub(super) struct ScannedField {
    pub(super) name: String,
    pub(super) page_index: u32,
    pub(super) annot_index: u32,
    pub(super) field_type: c_int,
    pub(super) value: String,
    pub(super) actions: af::Actions,
}

/// Bir hesaplamanın yazılacak sonucu.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct CalculatedValue {
    pub(super) page_index: u32,
    pub(super) annot_index: u32,
    pub(super) field_name: String,
    pub(super) value: String,
    pub(super) format: af::Format,
}

/// Belgedeki tüm alanları ayrı, salt-okunur bir PDFium belgesinde tarar. Yazılan belgede
/// yalnız edit'lerin ve değişen hesaplanan alanların sayfaları yüklenir: bir sayfanın form
/// görünümünü kurmak `/NeedAppearances` belgelerde o sayfanın widget'larına görünüm akışı
/// üretir ve bu, dokunulmamış sayfaları da kayda katardı.
pub(super) fn scan_fields(
    bindings: &dyn PdfiumLibraryBindings,
    source: &str,
    password: Option<&str>,
) -> Result<Vec<ScannedField>, DocumentIoFailure> {
    let document = RawDocument::open(bindings, source, password)
        .ok_or_else(|| DocumentIoFailure::preflight("PDF form hesaplaması için açılamadı"))?;
    let form = FormEnvironment::init(bindings, &document)?;
    let page_count = u32::try_from(bindings.FPDF_GetPageCount(document.handle)).unwrap_or(0);
    let mut names = HashSet::new();
    let mut fields = Vec::new();
    let mut widgets = 0usize;
    for page_index in 0..page_count {
        let page = RawPage::load(bindings, &document, &form, page_index)?;
        for index in 0..bindings.FPDFPage_GetAnnotCount(page.handle) {
            let annot = RawAnnotation::get(bindings, &page, index)?;
            if bindings.FPDFAnnot_GetSubtype(annot.handle) != FPDF_ANNOT_WIDGET {
                continue;
            }
            widgets += 1;
            if widgets > MAX_CALCULATION_WIDGETS {
                return Err(DocumentIoFailure::preflight(format!(
                    "Belgede form hesaplaması için {MAX_CALCULATION_WIDGETS}'den fazla widget var"
                )));
            }
            let name = field_name(bindings, &form, &annot);
            if name.is_empty() || !names.insert(name.clone()) {
                continue;
            }
            fields.push(ScannedField {
                page_index,
                annot_index: u32::try_from(index).unwrap_or(u32::MAX),
                field_type: bindings.FPDFAnnot_GetFormFieldType(form.handle, annot.handle),
                value: field_value(bindings, &form, &annot),
                actions: field_actions(bindings, &form, &annot),
                name,
            });
        }
    }
    Ok(fields)
}

/// Hesaplanan metin alanlarını bağımlılık sırasıyla çalıştırır; değeri değişenleri döndürür.
/// `edited`, bu istekte yazılan alanların yeni değerleridir.
pub(super) fn recalculate(
    fields: &[ScannedField],
    edited: &BTreeMap<String, String>,
) -> Result<Vec<CalculatedValue>, DocumentIoFailure> {
    let mut values: BTreeMap<String, String> = fields
        .iter()
        .map(|field| (field.name.clone(), field.value.clone()))
        .collect();
    values.extend(
        edited
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    let mut writes = Vec::new();
    for index in calculation_order(fields)? {
        let field = &fields[index];
        if field.field_type != FPDF_FORMFIELD_TEXTFIELD {
            continue;
        }
        let lookup = |name: &str| values_under(&values, name);
        let Some(value) = af::calculate(&field.actions.calculate, &lookup) else {
            continue;
        };
        if values.get(&field.name) == Some(&value) {
            continue;
        }
        values.insert(field.name.clone(), value.clone());
        writes.push(CalculatedValue {
            page_index: field.page_index,
            annot_index: field.annot_index,
            field_name: field.name.clone(),
            value,
            format: field.actions.format.clone(),
        });
    }
    Ok(writes)
}

/// `name` alanının ve altındaki alanların (`name.0`, `name.1`) değerleri; AF'nin grup okuması.
fn values_under(values: &BTreeMap<String, String>, name: &str) -> Vec<String> {
    values
        .range(name.to_string()..)
        .take_while(|(key, _)| key.starts_with(name))
        .filter(|(key, _)| key.len() == name.len() || key[name.len()..].starts_with('.'))
        .map(|(_, value)| value.clone())
        .collect()
}

/// Hesaplanan alanların (`fields` indeksleri) çalışma sırası: her alan okuduğu hesaplanan
/// alanlardan sonra, bunun dışında belge sırasıyla. Bir döngüdeki alanlar sona, belge
/// sırasıyla eklenir; döngü için doğru sıra yoktur.
fn calculation_order(fields: &[ScannedField]) -> Result<Vec<usize>, DocumentIoFailure> {
    let calculated: Vec<usize> = fields
        .iter()
        .enumerate()
        .filter(|(_, field)| field.actions.calculate != af::Calculate::None)
        .map(|(index, _)| index)
        .collect();
    if calculated.len() > MAX_CALCULATED_FIELDS {
        return Err(DocumentIoFailure::preflight(format!(
            "Belgede {MAX_CALCULATED_FIELDS}'den fazla hesaplanan alan var"
        )));
    }
    let reads = |field: &str, read: &str| {
        field
            .strip_prefix(read)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    };
    let count = calculated.len();
    let mut dependents = vec![Vec::new(); count];
    let mut waiting = vec![0usize; count];
    for (k, &index) in calculated.iter().enumerate() {
        let names = fields[index].actions.calculate.reads();
        for (j, &other) in calculated.iter().enumerate() {
            if j != k && names.iter().any(|read| reads(&fields[other].name, read)) {
                dependents[j].push(k);
                waiting[k] += 1;
            }
        }
    }
    let mut ready: BTreeSet<usize> = (0..count).filter(|&k| waiting[k] == 0).collect();
    let mut order = Vec::with_capacity(count);
    while let Some(k) = ready.pop_first() {
        order.push(k);
        for &dependent in &dependents[k] {
            waiting[dependent] -= 1;
            if waiting[dependent] == 0 {
                ready.insert(dependent);
            }
        }
    }
    if order.len() < count {
        let placed: HashSet<usize> = order.iter().copied().collect();
        order.extend((0..count).filter(|k| !placed.contains(k)));
    }
    Ok(order.into_iter().map(|k| calculated[k]).collect())
}

#[allow(clippy::too_many_arguments)]
fn write_choice(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    page: &RawPage<'_>,
    annot: &RawAnnotation<'_>,
    edit: &FormFieldEdit,
    selected: &[u32],
    field_type: c_int,
    flags: c_int,
) -> Result<(), DocumentIoFailure> {
    let option_count = bindings
        .FPDFAnnot_GetOptionCount(form.handle, annot.handle)
        .max(0);
    if selected
        .iter()
        .any(|index| i64::from(*index) >= i64::from(option_count))
    {
        return Err(DocumentIoFailure::preflight(format!(
            "'{}' seçimi seçenek sayısının ({option_count}) dışında",
            edit.field_name
        )));
    }
    let multi = field_type == FPDF_FORMFIELD_LISTBOX && flags & CHOICE_FLAG_MULTI_SELECT != 0;
    if field_type == FPDF_FORMFIELD_COMBOBOX && selected.len() != 1 {
        return Err(DocumentIoFailure::preflight(format!(
            "'{}' combo kutusunda tam bir seçenek seçilmeli",
            edit.field_name
        )));
    }
    if !multi && selected.len() > 1 {
        return Err(DocumentIoFailure::preflight(format!(
            "'{}' birden fazla seçime izin vermiyor",
            edit.field_name
        )));
    }

    focus(bindings, form, annot, &edit.field_name)?;
    for index in 0..option_count {
        let want = selected
            .iter()
            .any(|value| i64::from(*value) == i64::from(index));
        let has =
            bindings.is_true(bindings.FPDFAnnot_IsOptionSelected(form.handle, annot.handle, index));
        if want != has {
            bindings.FORM_SetIndexSelected(
                form.handle,
                page.handle,
                index,
                if want { 1 } else { 0 },
            );
        }
    }
    bindings.FORM_ForceToKillFocus(form.handle);

    let actual: Vec<u32> = (0..option_count)
        .filter(|index| {
            bindings.is_true(bindings.FPDFAnnot_IsOptionSelected(form.handle, annot.handle, *index))
        })
        .map(|index| index as u32)
        .collect();
    let mut wanted = selected.to_vec();
    wanted.sort_unstable();
    if actual != wanted {
        return Err(DocumentIoFailure::write(format!(
            "'{}' seçimi uygulanamadı",
            edit.field_name
        )));
    }
    Ok(())
}

pub(super) fn focus(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
    field_name: &str,
) -> Result<(), DocumentIoFailure> {
    if bindings.is_true(bindings.FORM_SetFocusedAnnot(form.handle, annot.handle)) {
        Ok(())
    } else {
        Err(DocumentIoFailure::write(format!(
            "'{field_name}' alanına odaklanılamadı"
        )))
    }
}

pub(super) fn press_space(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    page: &RawPage<'_>,
    annot: &RawAnnotation<'_>,
) -> Result<(), DocumentIoFailure> {
    focus(bindings, form, annot, "button")?;
    bindings.FORM_OnChar(form.handle, page.handle, c_int::from(b' '), 0);
    bindings.FORM_ForceToKillFocus(form.handle);
    Ok(())
}

pub(super) fn is_checked(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
) -> bool {
    bindings.is_true(bindings.FPDFAnnot_IsChecked(form.handle, annot.handle))
}

/// PDFium çok satırlı alanda satır sonunu `\r\n` olarak saklar.
pub(super) fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub(super) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// PDFium'un "uzunluğu sor, sonra doldur" UTF-16LE string API'leri için.
pub(super) fn wide_string(fetch: impl Fn(*mut FPDF_WCHAR, c_ulong) -> c_ulong) -> String {
    let length = fetch(std::ptr::null_mut(), 0);
    if length <= 2 {
        return String::new();
    }
    let mut buffer = vec![0u16; (length as usize).div_ceil(2)];
    fetch(buffer.as_mut_ptr(), length);
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

pub(super) fn verify_saved(
    document: &PdfDocument<'_>,
    expected: &[ExpectedWidget],
) -> Result<(), DocumentIoFailure> {
    let mut pages: BTreeMap<u32, Vec<super::FormWidgetData>> = BTreeMap::new();
    for item in expected {
        let widgets = match pages.entry(item.page_index) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(
                super::read_page_form_fields(document, item.page_index).map_err(|error| {
                    DocumentIoFailure::invariant(format!("Kaydedilen form okunamadı: {error:?}"))
                })?,
            ),
        };
        let widget = widgets
            .iter()
            .find(|widget| widget.annot_index == item.annot_index)
            .ok_or_else(|| {
                DocumentIoFailure::invariant(format!(
                    "Kaydedilen belgede '{}' widget'ı yok",
                    item.field_name
                ))
            })?;
        if widget.field_name != item.field_name {
            return Err(DocumentIoFailure::invariant(format!(
                "Kaydedilen widget '{}' yerine '{}' adını taşıyor",
                item.field_name, widget.field_name
            )));
        }
        let matches = match &item.value {
            FormFieldValue::Text { text } => {
                widget.kind == FormFieldKind::Text
                    && normalize_newlines(widget.value.as_deref().unwrap_or(""))
                        == normalize_newlines(text)
            }
            FormFieldValue::Checkbox { checked } => widget.checked == Some(*checked),
            FormFieldValue::Radio => widget.checked == Some(true),
            FormFieldValue::Choice { selected } => {
                let mut wanted = selected.clone();
                wanted.sort_unstable();
                widget
                    .options
                    .iter()
                    .enumerate()
                    .filter(|(_, option)| option.selected)
                    .map(|(index, _)| index as u32)
                    .collect::<Vec<_>>()
                    == wanted
            }
        };
        if !matches {
            return Err(DocumentIoFailure::invariant(format!(
                "Kaydedilen belgede '{}' değeri doğrulanamadı",
                item.field_name
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Seçenek A: Yazma sonrası görünüm akışı (/AP) glif kaybı tespiti (yalnız PDFium)
// ---------------------------------------------------------------------------

struct RawTextPage<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_TEXTPAGE,
}

impl<'b> RawTextPage<'b> {
    fn load(bindings: &'b dyn PdfiumLibraryBindings, page: FPDF_PAGE) -> Option<Self> {
        let handle = bindings.FPDFText_LoadPage(page);
        (!handle.is_null()).then_some(Self { bindings, handle })
    }
}

impl Drop for RawTextPage<'_> {
    fn drop(&mut self) {
        self.bindings.FPDFText_ClosePage(self.handle);
    }
}

struct PlainRawPage<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_PAGE,
}

impl<'b> PlainRawPage<'b> {
    fn load(
        bindings: &'b dyn PdfiumLibraryBindings,
        document: &RawDocument<'_>,
        page_index: u32,
    ) -> Option<Self> {
        let index = c_int::try_from(page_index).ok()?;
        let handle = bindings.FPDF_LoadPage(document.handle, index);
        (!handle.is_null()).then_some(Self { bindings, handle })
    }
}

impl Drop for PlainRawPage<'_> {
    fn drop(&mut self) {
        self.bindings.FPDF_ClosePage(self.handle);
    }
}

/// `expected` içindeki boşluk/kontrol dışı karakterlerden `drawn` içinde hiç bulunmayanları
/// ilk görüldükleri sırayla (tekrarsız) döndürür.
fn find_missing_chars(expected: &str, drawn: &str) -> Vec<char> {
    let drawn_chars: HashSet<char> = drawn
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect();
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for ch in expected
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .take(MAX_GLYPH_CHECK_CHARS_PER_FIELD)
    {
        if !drawn_chars.contains(&ch) && seen.insert(ch) {
            missing.push(ch);
        }
    }
    missing
}

/// Sayfanın kendi içerik nesnelerini kaldırıp bellekten temizler; yalnızca annotation/widget
/// görünümleri kalır. Limit aşılırsa `false` döner.
fn clear_page_objects_bounded(bindings: &dyn PdfiumLibraryBindings, page: FPDF_PAGE) -> bool {
    let count = bindings.FPDFPage_CountObjects(page);
    if !(0..=MAX_GLYPH_CHECK_PAGE_OBJECTS).contains(&count) {
        return false;
    }
    for index in (0..count).rev() {
        let obj = bindings.FPDFPage_GetObject(page, index);
        if !obj.is_null() && bindings.is_true(bindings.FPDFPage_RemoveObject(page, obj)) {
            bindings.FPDFPageObj_Destroy(obj);
        }
    }
    bindings.is_true(bindings.FPDFPage_GenerateContent(page))
}

fn extract_bounded_text(
    bindings: &dyn PdfiumLibraryBindings,
    text_page: FPDF_TEXTPAGE,
    rect: [f64; 4],
) -> String {
    let left = rect[0] - BOUNDED_TEXT_PADDING_PT;
    let bottom = rect[1] - BOUNDED_TEXT_PADDING_PT;
    let right = rect[2] + BOUNDED_TEXT_PADDING_PT;
    let top = rect[3] + BOUNDED_TEXT_PADDING_PT;
    let needed = bindings.FPDFText_GetBoundedText(
        text_page,
        left,
        top,
        right,
        bottom,
        std::ptr::null_mut(),
        0,
    );
    if needed <= 0 {
        return String::new();
    }
    let cap = (needed as usize).min(MAX_GLYPH_EXTRACT_UNITS);
    let mut buf = vec![0u16; cap + 1];
    let written = bindings.FPDFText_GetBoundedText(
        text_page,
        left,
        top,
        right,
        bottom,
        buf.as_mut_ptr(),
        buf.len() as c_int,
    );
    let len = (written.max(0) as usize).min(buf.len());
    let end = buf[..len].iter().position(|u| *u == 0).unwrap_or(len);
    String::from_utf16_lossy(&buf[..end])
}

fn extract_full_page_text(
    bindings: &dyn PdfiumLibraryBindings,
    text_page: FPDF_TEXTPAGE,
) -> String {
    let count = bindings.FPDFText_CountChars(text_page);
    if count <= 0 {
        return String::new();
    }
    let cap = (count as usize).min(MAX_GLYPH_EXTRACT_UNITS);
    let mut buf = vec![0u16; cap + 1];
    let written = bindings.FPDFText_GetText(text_page, 0, cap as c_int, buf.as_mut_ptr());
    let len = (written.max(0) as usize).min(buf.len());
    let end = buf[..len].iter().position(|u| *u == 0).unwrap_or(len);
    String::from_utf16_lossy(&buf[..end])
}

/// Dar bir kutuda taşan/kaydırılan metnin yanlış pozitif üretmesini önlemek için tek bir
/// widget'ı yalıtılmış geçici PDFium belgesinde düzleştirip tüm sayfa metnini çıkarır.
fn extract_isolated_widget_text(
    bindings: &dyn PdfiumLibraryBindings,
    temp_path: &str,
    password: Option<&str>,
    page_index: u32,
    keep_annot_index: u32,
) -> Option<String> {
    let doc = RawDocument::open(bindings, temp_path, password)?;
    {
        let page = PlainRawPage::load(bindings, &doc, page_index)?;
        if !clear_page_objects_bounded(bindings, page.handle) {
            return None;
        }
        let annot_count = bindings.FPDFPage_GetAnnotCount(page.handle);
        let keep = c_int::try_from(keep_annot_index).ok()?;
        for idx in (0..annot_count).rev() {
            if idx != keep {
                bindings.FPDFPage_RemoveAnnot(page.handle, idx);
            }
        }
        if bindings.FPDFPage_Flatten(page.handle, FLAT_NORMALDISPLAY) == FLATTEN_FAIL {
            return None;
        }
    }
    let page = PlainRawPage::load(bindings, &doc, page_index)?;
    let text_page = RawTextPage::load(bindings, page.handle)?;
    Some(extract_full_page_text(bindings, text_page.handle))
}

/// Kaydedilen geçici PDF'i salt bellekte açıp düzenlenen görünür metin/combo alanlarının
/// `/AP` akışında çizilemeyen karakterlerini tespit eder (Seçenek A). `temp` diske geri
/// yazılmaz. Beklenmedik PDFium/limit hataları uyarı olarak loglanır ve geçerli kaydı bozmaz.
fn detect_undrawn_glyphs(
    bindings: &dyn PdfiumLibraryBindings,
    temp: &Path,
    password: Option<&str>,
    targets: &[GlyphCheckTarget],
) -> Vec<FormAppearanceWarning> {
    if targets.is_empty() {
        return Vec::new();
    }
    let Some(temp_str) = temp.to_str() else {
        return Vec::new();
    };
    let mut by_page: BTreeMap<u32, Vec<&GlyphCheckTarget>> = BTreeMap::new();
    let mut scheduled_fields = 0usize;
    for target in targets {
        if scheduled_fields >= MAX_GLYPH_CHECK_FIELDS {
            tracing::warn!(
                operation = OPERATION,
                limit = MAX_GLYPH_CHECK_FIELDS,
                "Glif kaybı kontrolü alan sınırına ulaştı; kalan alanlar atlandı"
            );
            break;
        }
        if !by_page.contains_key(&target.page_index) && by_page.len() >= MAX_GLYPH_CHECK_PAGES {
            tracing::warn!(
                operation = OPERATION,
                limit = MAX_GLYPH_CHECK_PAGES,
                "Glif kaybı kontrolü sayfa sınırına ulaştı; kalan sayfalar atlandı"
            );
            continue;
        }
        by_page.entry(target.page_index).or_default().push(target);
        scheduled_fields += 1;
    }

    let Some(doc) = RawDocument::open(bindings, temp_str, password) else {
        tracing::warn!(
            operation = OPERATION,
            "Glif kaybı kontrolü için geçici PDF açılamadı"
        );
        return Vec::new();
    };

    let mut warnings = Vec::new();
    for (page_index, page_targets) in by_page {
        let flattened_ok = {
            let Some(page) = PlainRawPage::load(bindings, &doc, page_index) else {
                continue;
            };
            if !clear_page_objects_bounded(bindings, page.handle) {
                tracing::warn!(
                    operation = OPERATION,
                    page_index,
                    "Sayfa nesne limiti nedeniyle glif kaybı kontrolü atlandı"
                );
                continue;
            }
            bindings.FPDFPage_Flatten(page.handle, FLAT_NORMALDISPLAY) != FLATTEN_FAIL
        };
        if !flattened_ok {
            tracing::warn!(
                operation = OPERATION,
                page_index,
                "Glif kaybı kontrolünde sayfa düzleştirilemedi"
            );
            continue;
        }
        let Some(page) = PlainRawPage::load(bindings, &doc, page_index) else {
            continue;
        };
        let Some(text_page) = RawTextPage::load(bindings, page.handle) else {
            continue;
        };

        for target in page_targets {
            let bounded = extract_bounded_text(bindings, text_page.handle, target.rect);
            let mut missing = find_missing_chars(&target.expected_display, &bounded);
            if !missing.is_empty() {
                if let Some(isolated) = extract_isolated_widget_text(
                    bindings,
                    temp_str,
                    password,
                    page_index,
                    target.annot_index,
                ) {
                    missing = find_missing_chars(&target.expected_display, &isolated);
                }
            }
            if !missing.is_empty() {
                warnings.push(FormAppearanceWarning {
                    page_index: target.page_index,
                    annot_index: target.annot_index,
                    field_name: target.field_name.clone(),
                    undrawn_chars: missing.into_iter().map(|ch| ch.to_string()).collect(),
                    stored_value: target.expected_display.clone(),
                });
            }
        }
    }
    warnings
}

// ---------------------------------------------------------------------------
// Ham PDFium kaynakları. Bırakma sırası önemlidir: annotation → sayfa → form ortamı →
// belge. Sarmalayıcılar ödünç alma ilişkisiyle bu sırayı derleyiciye zorlatır.
// ---------------------------------------------------------------------------

pub(super) struct FormEnvironment<'d> {
    bindings: &'d dyn PdfiumLibraryBindings,
    pub(super) handle: FPDF_FORMHANDLE,
    // PDFium bu yapının adresini ortam kapanana kadar tutar; `Box::into_raw` ile Rust'ın
    // `Box` üzerindeki `noalias` varsayımı ve taşınma riski ortadan kaldırılır.
    info: *mut FPDF_FORMFILLINFO,
    _document: std::marker::PhantomData<&'d RawDocument<'d>>,
}

impl<'d> FormEnvironment<'d> {
    pub(super) fn init(
        bindings: &'d dyn PdfiumLibraryBindings,
        document: &'d RawDocument<'_>,
    ) -> Result<Self, DocumentIoFailure> {
        let info = Box::into_raw(Box::new(form_fill_info()));
        let handle = bindings.FPDFDOC_InitFormFillEnvironment(document.handle, info);
        if handle.is_null() {
            // SAFETY: `info` was allocated via `Box::into_raw` above and PDFium rejected it.
            unsafe {
                drop(Box::from_raw(info));
            }
            return Err(DocumentIoFailure::preflight("PDF form ortamı kurulamadı"));
        }
        Ok(Self {
            bindings,
            handle,
            info,
            _document: std::marker::PhantomData,
        })
    }
}

impl Drop for FormEnvironment<'_> {
    fn drop(&mut self) {
        self.bindings.FPDFDOC_ExitFormFillEnvironment(self.handle);
        // SAFETY: `self.info` was created via `Box::into_raw` in `init` and PDFium no longer
        // accesses it after `FPDFDOC_ExitFormFillEnvironment` completes.
        unsafe {
            drop(Box::from_raw(self.info));
        }
    }
}

pub(super) struct RawPage<'f> {
    bindings: &'f dyn PdfiumLibraryBindings,
    form: FPDF_FORMHANDLE,
    pub(super) handle: FPDF_PAGE,
    _form: std::marker::PhantomData<&'f FormEnvironment<'f>>,
}

impl<'f> RawPage<'f> {
    pub(super) fn load(
        bindings: &'f dyn PdfiumLibraryBindings,
        document: &'f RawDocument<'_>,
        form: &'f FormEnvironment<'_>,
        page_index: u32,
    ) -> Result<Self, DocumentIoFailure> {
        let index = c_int::try_from(page_index)
            .map_err(|_| DocumentIoFailure::preflight("Sayfa indeksi sınır dışı"))?;
        let handle = bindings.FPDF_LoadPage(document.handle, index);
        if handle.is_null() {
            return Err(DocumentIoFailure::preflight(format!(
                "Sayfa {page_index} yüklenemedi"
            )));
        }
        // Sayfanın form görünümünü kurar; `/Fields` dışı widget'lar da burada alana döner.
        bindings.FORM_OnAfterLoadPage(handle, form.handle);
        Ok(Self {
            bindings,
            form: form.handle,
            handle,
            _form: std::marker::PhantomData,
        })
    }
}

impl Drop for RawPage<'_> {
    fn drop(&mut self) {
        self.bindings.FORM_OnBeforeClosePage(self.handle, self.form);
        self.bindings.FPDF_ClosePage(self.handle);
    }
}

pub(super) struct RawAnnotation<'p> {
    bindings: &'p dyn PdfiumLibraryBindings,
    pub(super) handle: FPDF_ANNOTATION,
    _page: std::marker::PhantomData<&'p RawPage<'p>>,
}

impl<'p> RawAnnotation<'p> {
    pub(super) fn get(
        bindings: &'p dyn PdfiumLibraryBindings,
        page: &'p RawPage<'_>,
        index: c_int,
    ) -> Result<Self, DocumentIoFailure> {
        let handle = bindings.FPDFPage_GetAnnot(page.handle, index);
        if handle.is_null() {
            return Err(DocumentIoFailure::preflight(format!(
                "Annotation {index} okunamadı"
            )));
        }
        Ok(Self {
            bindings,
            handle,
            _page: std::marker::PhantomData,
        })
    }
}

impl Drop for RawAnnotation<'_> {
    fn drop(&mut self) {
        self.bindings.FPDFPage_CloseAnnot(self.handle);
    }
}

fn form_fill_info() -> FPDF_FORMFILLINFO {
    FPDF_FORMFILLINFO {
        version: 2,
        Release: None,
        FFI_Invalidate: None,
        FFI_OutputSelectedRect: None,
        FFI_SetCursor: None,
        FFI_SetTimer: None,
        FFI_KillTimer: None,
        FFI_GetLocalTime: None,
        FFI_OnChange: None,
        FFI_GetPage: None,
        FFI_GetCurrentPage: None,
        FFI_GetRotation: None,
        FFI_ExecuteNamedAction: None,
        FFI_SetTextFieldFocus: None,
        FFI_DoURIAction: None,
        FFI_DoGoToAction: None,
        m_pJsPlatform: std::ptr::null_mut(),
        xfa_disabled: 1,
        FFI_DisplayCaret: None,
        FFI_GetCurrentPageIndex: None,
        FFI_SetCurrentPage: None,
        FFI_GotoURL: None,
        FFI_GetPageViewRect: None,
        FFI_PageEvent: None,
        FFI_PopupMenu: None,
        FFI_OpenFile: None,
        FFI_EmailTo: None,
        FFI_UploadTo: None,
        FFI_GetPlatform: None,
        FFI_GetLanguage: None,
        FFI_DownloadFromURL: None,
        FFI_PostRequestURL: None,
        FFI_PutRequestURL: None,
        FFI_OnFocusChange: None,
        FFI_DoURIActionWithKeyboardModifier: None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use crate::document_io::DocumentIoStage;
    use lopdf::dictionary;

    // standard_fixture annotation order: name 0, notes 1, code 2 (comb, MaxLen 6), locked 3
    // (read-only), agree 4, newsletter 5, color Red 6 / Blue 7, country 8, langs 9, secret 10.

    fn edit(
        page_index: u32,
        annot_index: u32,
        field_name: &str,
        value: FormFieldValue,
    ) -> FormFieldEdit {
        FormFieldEdit {
            page_index,
            annot_index,
            field_name: field_name.to_string(),
            value,
        }
    }

    fn text(value: &str) -> FormFieldValue {
        FormFieldValue::Text {
            text: value.to_string(),
        }
    }

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("form.pdf");
        standard_fixture(&path);
        (directory, path)
    }

    fn fill(path: &Path, edits: Vec<FormFieldEdit>) -> Result<AtomicWriteReport, DocumentIoError> {
        fill_form_fields_report(path.to_string_lossy().to_string(), edits, None)
    }

    fn read(path: &Path) -> Vec<super::super::FormWidgetData> {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            super::super::read_page_form_fields(&document, 0).map_err(|error| format!("{error:?}"))
        })
        .unwrap()
    }

    fn widget(
        widgets: &[super::super::FormWidgetData],
        annot_index: u32,
    ) -> &super::super::FormWidgetData {
        widgets
            .iter()
            .find(|w| w.annot_index == annot_index)
            .unwrap()
    }

    fn rejected(path: &Path, edits: Vec<FormFieldEdit>) -> DocumentIoError {
        let before = std::fs::read(path).unwrap();
        let error = fill(path, edits).unwrap_err();
        assert_eq!(
            std::fs::read(path).unwrap(),
            before,
            "rejected fill changed the file"
        );
        error
    }

    #[test]
    fn writes_every_kind_and_the_saved_file_reads_back() {
        let (_directory, path) = fixture();
        fill(
            &path,
            vec![
                edit(0, 0, "name", text("Çağrı Yılmaz")),
                edit(0, 1, "notes", text("Satır bir\nSatır iki")),
                edit(0, 2, "code", text("AB12")),
                edit(0, 4, "agree", FormFieldValue::Checkbox { checked: false }),
                edit(
                    0,
                    5,
                    "newsletter",
                    FormFieldValue::Checkbox { checked: true },
                ),
                edit(0, 6, "color", FormFieldValue::Radio),
                edit(
                    0,
                    8,
                    "country",
                    FormFieldValue::Choice { selected: vec![0] },
                ),
                edit(0, 9, "langs", FormFieldValue::Choice { selected: vec![1] }),
            ],
        )
        .unwrap();

        let widgets = read(&path);
        assert_eq!(widget(&widgets, 0).value.as_deref(), Some("Çağrı Yılmaz"));
        assert_eq!(
            normalize_newlines(widget(&widgets, 1).value.as_deref().unwrap()),
            "Satır bir\nSatır iki"
        );
        assert_eq!(widget(&widgets, 2).value.as_deref(), Some("AB12"));
        assert_eq!(widget(&widgets, 3).value.as_deref(), Some("fixed"));
        assert_eq!(widget(&widgets, 4).checked, Some(false));
        assert_eq!(widget(&widgets, 5).checked, Some(true));
        assert_eq!(widget(&widgets, 6).checked, Some(true));
        assert_eq!(widget(&widgets, 7).checked, Some(false));
        assert_eq!(
            widget(&widgets, 8)
                .options
                .iter()
                .map(|o| o.selected)
                .collect::<Vec<_>>(),
            vec![true, false]
        );
        assert_eq!(
            widget(&widgets, 9)
                .options
                .iter()
                .map(|o| o.selected)
                .collect::<Vec<_>>(),
            vec![false, true, false]
        );
    }

    #[test]
    fn written_text_gets_a_regenerated_normal_appearance() {
        // The fixture's text widgets have no /AP; PDFium's form-fill path must create one
        // that draws the new value (pdfium-render's set_value only writes /V).
        let (_directory, path) = fixture();
        fill(&path, vec![edit(0, 0, "name", text("Lovelace"))]).unwrap();
        let document = lopdf::Document::load(&path).unwrap();
        let page_id = *document.get_pages().get(&1).unwrap();
        let page = document.get_dictionary(page_id).unwrap();
        let annots = document
            .dereference(page.get(b"Annots").unwrap())
            .unwrap()
            .1
            .as_array()
            .unwrap();
        let widget = document
            .dereference(&annots[0])
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let ap = document
            .dereference(widget.get(b"AP").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let normal = document.dereference(ap.get(b"N").unwrap()).unwrap().1;
        let lopdf::Object::Stream(stream) = normal else {
            panic!("/AP /N is not a stream: {normal:?}");
        };
        let content = stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone());
        assert!(
            String::from_utf8_lossy(&content).contains("(Lovelace) Tj"),
            "{}",
            String::from_utf8_lossy(&content)
        );
    }

    #[test]
    fn unsigned_fill_appends_an_incremental_update() {
        let (_directory, path) = fixture();
        let original = std::fs::read(&path).unwrap();
        fill(&path, vec![edit(0, 0, "name", text("Grace"))]).unwrap();
        let saved = std::fs::read(&path).unwrap();
        assert!(saved.len() > original.len());
        assert!(
            saved.starts_with(&original),
            "original bytes were rewritten"
        );
    }

    #[test]
    fn signed_fill_keeps_the_signed_bytes_and_the_signature() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("signed.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("name"), "V" => string("Ada") },
            [50.0, 700.0, 300.0, 720.0],
        );
        f.signature_field(Some(2));
        f.save(&path, true);
        let original = std::fs::read(&path).unwrap();
        let signatures = |path: &Path| {
            crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
                let document = pdfium
                    .load_pdf_from_file(path, None)
                    .map_err(|error| error.to_string())?;
                Ok(document
                    .signatures()
                    .iter()
                    .map(|signature| signature.bytes())
                    .collect::<Vec<_>>())
            })
            .unwrap()
        };
        let before = signatures(&path);
        assert_eq!(before.len(), 1);

        fill(&path, vec![edit(0, 0, "name", text("Grace"))]).unwrap();

        let saved = std::fs::read(&path).unwrap();
        assert!(saved.starts_with(&original), "signed bytes were rewritten");
        assert_eq!(signatures(&path), before);
        assert_eq!(widget(&read(&path), 0).value.as_deref(), Some("Grace"));
    }

    fn last_xref_object(bytes: &[u8]) -> (usize, Vec<u8>) {
        let startxref = bytes
            .windows(b"startxref".len())
            .rposition(|window| window == b"startxref")
            .unwrap();
        let digits: String = String::from_utf8_lossy(&bytes[startxref + 9..])
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let offset: usize = digits.parse().unwrap();
        (offset, bytes[offset..startxref].to_vec())
    }

    #[test]
    fn incremental_fill_of_an_xref_stream_pdf_writes_a_well_formed_xref_stream() {
        // lopdf writes the fixture with a cross-reference stream, as most current PDFs are.
        let (_directory, path) = fixture();
        let original = std::fs::read(&path).unwrap();
        assert!(String::from_utf8_lossy(&last_xref_object(&original).1).contains("/Type/XRef"));
        fill(&path, vec![edit(0, 0, "name", text("Grace"))]).unwrap();
        let saved = std::fs::read(&path).unwrap();
        assert!(saved.starts_with(&original));
        let (offset, object) = last_xref_object(&saved);
        assert!(offset >= original.len());
        let text = String::from_utf8_lossy(&object);
        assert!(text.contains("/Type/XRef"), "{text}");
        assert!(text.trim_end().ends_with("endobj"), "{text}");
        assert_eq!(widget(&read(&path), 0).value.as_deref(), Some("Grace"));
    }

    #[test]
    fn read_only_field_is_rejected_without_touching_the_file() {
        let (_directory, path) = fixture();
        let error = rejected(&path, vec![edit(0, 3, "locked", text("hacked"))]);
        assert_eq!(error.stage, DocumentIoStage::Preflight);
        assert!(error.detail.contains("read-only"), "{}", error.detail);
    }

    #[test]
    fn name_and_index_must_match() {
        let (_directory, path) = fixture();
        let error = rejected(&path, vec![edit(0, 0, "notes", text("x"))]);
        assert_eq!(error.stage, DocumentIoStage::Preflight);
        assert!(error.detail.contains("'name'"), "{}", error.detail);
        let error = rejected(&path, vec![edit(0, 40, "name", text("x"))]);
        assert_eq!(error.stage, DocumentIoStage::Preflight);
        let error = rejected(&path, vec![edit(3, 0, "name", text("x"))]);
        assert_eq!(error.stage, DocumentIoStage::Preflight);
    }

    #[test]
    fn text_over_max_len_is_rejected_instead_of_truncated() {
        let (_directory, path) = fixture();
        let error = rejected(&path, vec![edit(0, 2, "code", text("ABCDEFGH"))]);
        assert_eq!(error.stage, DocumentIoStage::Preflight);
        assert!(
            error.detail.contains("MaxLen") && error.detail.contains('6'),
            "{}",
            error.detail
        );
    }

    #[test]
    fn value_kind_must_match_the_field() {
        let (_directory, path) = fixture();
        let error = rejected(
            &path,
            vec![edit(
                0,
                0,
                "name",
                FormFieldValue::Checkbox { checked: true },
            )],
        );
        assert!(error.detail.contains("türü"), "{}", error.detail);
        let error = rejected(
            &path,
            vec![edit(
                0,
                8,
                "country",
                FormFieldValue::Choice {
                    selected: vec![0, 1],
                },
            )],
        );
        assert!(error.detail.contains("combo"), "{}", error.detail);
        let error = rejected(
            &path,
            vec![edit(
                0,
                9,
                "langs",
                FormFieldValue::Choice { selected: vec![7] },
            )],
        );
        assert!(error.detail.contains("seçenek"), "{}", error.detail);
    }

    #[test]
    fn one_bad_edit_rejects_the_whole_batch() {
        let (_directory, path) = fixture();
        rejected(
            &path,
            vec![
                edit(0, 0, "name", text("ok")),
                edit(0, 3, "locked", text("no")),
            ],
        );
    }

    #[test]
    fn writes_widgets_outside_acroform_fields() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("orphan.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("listed"), "V" => string("a") },
            [50.0, 700.0, 300.0, 720.0],
        );
        f.orphan_widget(
            dictionary! { "FT" => "Tx", "T" => string("orphan"), "V" => string("b") },
            [50.0, 650.0, 300.0, 670.0],
        );
        f.save(&path, true);
        fill(&path, vec![edit(0, 1, "orphan", text("written"))]).unwrap();
        assert_eq!(widget(&read(&path), 1).value.as_deref(), Some("written"));
    }

    #[test]
    fn request_validation_is_document_independent() {
        assert!(validate_request(&[]).is_err());
        let duplicate = vec![edit(0, 0, "a", text("1")), edit(0, 1, "a", text("2"))];
        assert!(validate_request(&duplicate)
            .unwrap_err()
            .contains("birden fazla"));
        assert!(validate_request(&[edit(0, 0, "a", text("x\0y"))]).is_err());
        assert!(validate_request(&[edit(0, 0, "", text("x"))]).is_err());
        let long = "x".repeat(MAX_FORM_TEXT_CHARS + 1);
        assert!(validate_request(&[edit(0, 0, "a", text(&long))]).is_err());
        let repeated = FormFieldValue::Choice {
            selected: vec![1, 1],
        };
        assert!(validate_request(&[edit(0, 0, "a", repeated)]).is_err());
        let many: Vec<_> = (0..=MAX_FORM_EDITS as u32)
            .map(|i| edit(0, i, &format!("f{i}"), text("x")))
            .collect();
        assert!(validate_request(&many).is_err());
        let chunk = "x".repeat(MAX_FORM_TEXT_CHARS);
        let big: Vec<_> = (0..(MAX_FORM_EDIT_TEXT_TOTAL_CHARS / MAX_FORM_TEXT_CHARS + 1) as u32)
            .map(|i| edit(0, i, &format!("f{i}"), text(&chunk)))
            .collect();
        assert!(validate_request(&big).unwrap_err().contains("toplam"));
    }

    #[test]
    fn edit_json_shape_matches_the_frontend_contract() {
        let parsed: Vec<FormFieldEdit> = serde_json::from_str(
            r#"[
                {"pageIndex":0,"annotIndex":1,"fieldName":"a","kind":"text","text":"x"},
                {"pageIndex":0,"annotIndex":2,"fieldName":"b","kind":"checkbox","checked":true},
                {"pageIndex":1,"annotIndex":3,"fieldName":"c","kind":"radio"},
                {"pageIndex":1,"annotIndex":4,"fieldName":"d","kind":"choice","selected":[0,2]}
            ]"#,
        )
        .unwrap();
        assert_eq!(parsed[0].value, text("x"));
        assert_eq!(parsed[1].value, FormFieldValue::Checkbox { checked: true });
        assert_eq!(parsed[2].value, FormFieldValue::Radio);
        assert_eq!(
            parsed[3].value,
            FormFieldValue::Choice {
                selected: vec![0, 2]
            }
        );
        assert_eq!(parsed[3].page_index, 1);
    }

    // --- AF format, validate and calculate --------------------------------------------------

    const MONEY_FORMAT: &str = "AFNumber_Format(2, 0, 0, 0, \"$\", true);";
    const MONEY_KEYSTROKE: &str = "AFNumber_Keystroke(2, 0, 0, 0, \"$\", true);";

    fn text_field(name: &str, events: &[(&str, &str)]) -> lopdf::Dictionary {
        let mut field = dictionary! { "FT" => "Tx", "T" => string(name) };
        if !events.is_empty() {
            field.set("AA", scripts(events));
        }
        field
    }

    /// Text fields stacked down page 0 in the order given; field `i` is annotation `i`.
    fn text_fields(path: &Path, fields: Vec<lopdf::Dictionary>) {
        let mut f = FormFixture::new();
        for (i, field) in fields.into_iter().enumerate() {
            let top = 760.0 - 30.0 * i as f32;
            f.widget(field, [50.0, top - 20.0, 300.0, top]);
        }
        f.save(path, true);
    }

    /// The content of the normal appearance stream of annotation `annot_index` on `page`.
    fn normal_appearance(path: &Path, page: u32, annot_index: usize) -> String {
        let document = lopdf::Document::load(path).unwrap();
        let page_id = *document.get_pages().get(&(page + 1)).unwrap();
        let page = document.get_dictionary(page_id).unwrap();
        let annots = document
            .dereference(page.get(b"Annots").unwrap())
            .unwrap()
            .1
            .as_array()
            .unwrap();
        let widget = document
            .dereference(&annots[annot_index])
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let ap = document
            .dereference(widget.get(b"AP").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let lopdf::Object::Stream(stream) = document.dereference(ap.get(b"N").unwrap()).unwrap().1
        else {
            panic!("/AP /N is not a stream");
        };
        let content = stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone());
        String::from_utf8_lossy(&content).into_owned()
    }

    fn value_of(path: &Path, page: u32, annot_index: u32) -> Option<String> {
        let widgets = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            super::super::read_page_form_fields(&document, page)
                .map_err(|error| format!("{error:?}"))
        })
        .unwrap();
        widget(&widgets, annot_index).value.clone()
    }

    #[test]
    fn a_formatted_number_is_stored_raw_and_drawn_formatted() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("money.pdf");
        text_fields(
            &path,
            vec![text_field(
                "total",
                &[("F", MONEY_FORMAT), ("K", MONEY_KEYSTROKE)],
            )],
        );
        fill(&path, vec![edit(0, 0, "total", text("$1,234.5"))]).unwrap();
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("1234.5"));
        let appearance = normal_appearance(&path, 0, 0);
        assert!(appearance.contains("($1,234.50) Tj"), "{appearance}");
    }

    #[test]
    fn non_ascii_currency_from_an_escaped_script_is_drawn() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("euro.pdf");
        text_fields(
            &path,
            vec![text_field(
                "price",
                &[("F", "AFNumber_Format(2, 2, 0, 0, \" \\u20AC\", false);")],
            )],
        );
        fill(&path, vec![edit(0, 0, "price", text("1234,5"))]).unwrap();
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("1234.5"));
        // WinAnsi encodes the euro sign as 0x80.
        let appearance = normal_appearance(&path, 0, 0);
        assert!(appearance.contains("1.234,50 \u{fffd}"), "{appearance}");
    }

    #[test]
    fn a_special_format_keeps_the_typed_value_and_draws_the_mask() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("phone.pdf");
        text_fields(
            &path,
            vec![text_field(
                "phone",
                &[
                    ("F", "AFSpecial_Format(2);"),
                    ("K", "AFSpecial_Keystroke(2);"),
                ],
            )],
        );
        fill(&path, vec![edit(0, 0, "phone", text("5551234567"))]).unwrap();
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("5551234567"));
        let appearance = normal_appearance(&path, 0, 0);
        assert!(
            appearance.contains("(\\(555\\) 123-4567) Tj"),
            "{appearance}"
        );
    }

    #[test]
    fn text_that_does_not_fit_the_format_is_rejected_without_touching_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("formats.pdf");
        text_fields(
            &path,
            vec![
                text_field("total", &[("F", MONEY_FORMAT), ("K", MONEY_KEYSTROKE)]),
                text_field("due", &[("F", "AFDate_FormatEx(\"mm/dd/yyyy\");")]),
                text_field("zip", &[("K", "AFSpecial_KeystrokeEx(\"99999\");")]),
            ],
        );
        let error = rejected(&path, vec![edit(0, 0, "total", text("ten"))]);
        assert_eq!(error.stage, DocumentIoStage::Preflight);
        assert!(
            error.detail.contains("[ total ] alanının biçimine uymuyor"),
            "{}",
            error.detail
        );
        let error = rejected(&path, vec![edit(0, 1, "due", text("2/30/2024"))]);
        assert!(error.detail.contains("mm/dd/yyyy"), "{}", error.detail);
        let error = rejected(&path, vec![edit(0, 2, "zip", text("12a45"))]);
        assert!(error.detail.contains("[ zip ]"), "{}", error.detail);
        // A blank value clears a formatted field.
        fill(&path, vec![edit(0, 0, "total", text("  "))]).unwrap();
        assert_eq!(value_of(&path, 0, 0).as_deref().unwrap_or(""), "");
    }

    #[test]
    fn a_value_outside_the_validated_range_is_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("range.pdf");
        text_fields(
            &path,
            vec![text_field(
                "percent",
                &[("V", "AFRange_Validate(true, 0, true, 100);")],
            )],
        );
        let error = rejected(&path, vec![edit(0, 0, "percent", text("120"))]);
        assert_eq!(error.stage, DocumentIoStage::Preflight);
        assert!(
            error
                .detail
                .contains("0 veya daha büyük ve 100 veya daha küçük"),
            "{}",
            error.detail
        );
        fill(&path, vec![edit(0, 0, "percent", text("100"))]).unwrap();
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("100"));
    }

    #[test]
    fn calculated_fields_follow_the_fields_they_read() {
        // `total` comes first in the document but reads `subtotal`, which reads the edited
        // fields: the dependency order, not document order, decides. Both are read-only, as
        // calculated fields usually are.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("invoice.pdf");
        let mut total = text_field(
            "total",
            &[
                (
                    "C",
                    "AFSimple_Calculate(\"SUM\", new Array (\"subtotal\", \"shipping\"));",
                ),
                ("F", MONEY_FORMAT),
            ],
        );
        total.set("Ff", 1);
        let mut subtotal = text_field(
            "subtotal",
            &[(
                "C",
                "/** BVCALC unit\\ price * qty EVCALC **/ event.value = AFMakeNumber(getField(\"unit price\").value) * AFMakeNumber(getField(\"qty\").value);",
            )],
        );
        subtotal.set("Ff", 1);
        let mut shipping = text_field("shipping", &[]);
        shipping.set("V", string("5"));
        text_fields(
            &path,
            vec![
                total,
                subtotal,
                text_field("unit price", &[]),
                text_field("qty", &[]),
                shipping,
            ],
        );
        let original = std::fs::read(&path).unwrap();
        fill(
            &path,
            vec![
                edit(0, 2, "unit price", text("2.5")),
                edit(0, 3, "qty", text("4")),
            ],
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(&original));
        assert_eq!(value_of(&path, 0, 1).as_deref(), Some("10"));
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("15"));
        let appearance = normal_appearance(&path, 0, 0);
        assert!(appearance.contains("($15.00) Tj"), "{appearance}");

        // A later edit recalculates from the stored values.
        fill(&path, vec![edit(0, 4, "shipping", text("0.5"))]).unwrap();
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("10.5"));
    }

    #[test]
    fn a_calculation_reads_fields_on_other_pages() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("pages.pdf");
        let mut f = FormFixture::new();
        f.widget(text_field("qty", &[]), [50.0, 700.0, 300.0, 720.0]);
        f.next_page();
        f.widget(
            text_field("double", &[("C", "/** BVCALC qty * 2 EVCALC **/")]),
            [50.0, 700.0, 300.0, 720.0],
        );
        f.save(&path, true);
        fill(&path, vec![edit(0, 0, "qty", text("21"))]).unwrap();
        assert_eq!(value_of(&path, 1, 0).as_deref(), Some("42"));
    }

    #[test]
    fn a_calculated_field_the_user_typed_into_takes_the_calculated_value() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("override.pdf");
        text_fields(
            &path,
            vec![
                text_field("a", &[]),
                text_field("sum", &[("C", "AFSimple_Calculate(\"SUM\", \"a\");")]),
            ],
        );
        fill(
            &path,
            vec![edit(0, 0, "a", text("3")), edit(0, 1, "sum", text("99"))],
        )
        .unwrap();
        assert_eq!(value_of(&path, 0, 1).as_deref(), Some("3"));
    }

    #[test]
    fn checkbox_export_values_feed_calculations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("checkbox.pdf");
        let mut f = FormFixture::new();
        f.checkbox("extra", [50.0, 700.0, 66.0, 716.0], "10", "Off");
        f.widget(
            text_field(
                "cost",
                &[("C", "AFSimple_Calculate(\"SUM\", new Array(\"extra\"));")],
            ),
            [100.0, 700.0, 300.0, 720.0],
        );
        f.save(&path, true);
        fill(
            &path,
            vec![edit(
                0,
                0,
                "extra",
                FormFieldValue::Checkbox { checked: true },
            )],
        )
        .unwrap();
        assert_eq!(value_of(&path, 0, 1).as_deref(), Some("10"));
    }

    #[test]
    fn a_widget_that_is_not_the_field_draws_the_raw_value() {
        // `/V` belongs to the parent field; writing it to the kid widget would leave the
        // field and the widget disagreeing, so the appearance shows the raw value instead.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("kid.pdf");
        let mut f = FormFixture::new();
        f.field_with_kid_widget(
            text_field("total", &[("F", MONEY_FORMAT)]),
            [50.0, 700.0, 300.0, 720.0],
        );
        f.save(&path, true);
        fill(&path, vec![edit(0, 0, "total", text("7"))]).unwrap();
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("7"));
        let appearance = normal_appearance(&path, 0, 0);
        assert!(appearance.contains("(7) Tj"), "{appearance}");
        let document = lopdf::Document::load(&path).unwrap();
        let kids_with_v = document
            .objects
            .values()
            .filter_map(|object| object.as_dict().ok())
            .filter(|dict| dict.has(b"Parent") && dict.has(b"V"))
            .count();
        assert_eq!(kids_with_v, 0, "a kid widget got its own /V");
    }

    #[test]
    fn fields_without_scripts_are_written_as_before() {
        let (_directory, path) = fixture();
        fill(&path, vec![edit(0, 0, "name", text("  spaced  "))]).unwrap();
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("  spaced  "));
    }

    #[test]
    fn scanning_for_calculations_leaves_untouched_pages_as_they_were() {
        // With /NeedAppearances, loading a page's form view generates appearances for its
        // widgets. The scan loads every page, so it runs in its own document: a fill on page 1
        // must not give page 2's widget an appearance stream in the saved file.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("untouched.pdf");
        let mut f = FormFixture::new();
        f.widget(text_field("first", &[]), [50.0, 700.0, 300.0, 720.0]);
        f.next_page();
        let mut second = text_field("second", &[]);
        second.set("V", string("keep"));
        f.widget(second, [50.0, 700.0, 300.0, 720.0]);
        f.save(&path, true);
        let mut document = lopdf::Document::load(&path).unwrap();
        let acroform = document
            .catalog()
            .unwrap()
            .get(b"AcroForm")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_dictionary_mut(acroform)
            .unwrap()
            .set("NeedAppearances", true);
        document.save(&path).unwrap();

        fill(&path, vec![edit(0, 0, "first", text("x"))]).unwrap();

        let saved = lopdf::Document::load(&path).unwrap();
        let second = saved
            .objects
            .values()
            .filter_map(|object| object.as_dict().ok())
            .find(|dict| dict.get(b"T").ok() == Some(&string("second")))
            .unwrap();
        assert!(!second.has(b"AP"), "page 2's widget got an appearance");
    }

    fn scanned(name: &str, calculate: &str) -> ScannedField {
        ScannedField {
            name: name.to_string(),
            page_index: 0,
            annot_index: 0,
            field_type: FPDF_FORMFIELD_TEXTFIELD,
            value: String::new(),
            actions: af::actions_from_scripts(
                None,
                None,
                None,
                Some(calculate).filter(|c| !c.is_empty()),
            ),
        }
    }

    #[test]
    fn calculation_order_puts_each_field_after_what_it_reads() {
        let fields = vec![
            scanned("total", "AFSimple_Calculate(\"SUM\", \"row\");"),
            scanned("row.0", "/** BVCALC a * 2 EVCALC **/"),
            scanned("a", ""),
            scanned("row.1", "/** BVCALC row.0 + 1 EVCALC **/"),
            scanned("rowing", "/** BVCALC 1 EVCALC **/"),
        ];
        // `total` reads the group `row` (row.0 and row.1) but not `rowing`.
        assert_eq!(calculation_order(&fields).unwrap(), vec![1, 3, 0, 4]);
        // A loop has no right order: its fields run once, in document order, after the rest.
        let looped = vec![
            scanned("x", "/** BVCALC y + 1 EVCALC **/"),
            scanned("y", "/** BVCALC x + 1 EVCALC **/"),
            scanned("z", "/** BVCALC 3 EVCALC **/"),
        ];
        assert_eq!(calculation_order(&looped).unwrap(), vec![2, 0, 1]);
    }

    #[test]
    fn group_reads_take_the_field_and_its_children_only() {
        let values: BTreeMap<String, String> = [
            ("row", "1"),
            ("row.0", "2"),
            ("row.1", "3"),
            ("rowing", "9"),
            ("rox", "8"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        assert_eq!(values_under(&values, "row"), ["1", "2", "3"]);
        assert_eq!(values_under(&values, "row.1"), ["3"]);
        assert!(values_under(&values, "missing").is_empty());
    }

    #[test]
    fn too_many_calculated_fields_are_refused() {
        let fields: Vec<_> = (0..=MAX_CALCULATED_FIELDS)
            .map(|i| scanned(&format!("f{i}"), "/** BVCALC 1 EVCALC **/"))
            .collect();
        assert!(calculation_order(&fields).is_err());
    }

    #[test]
    fn fill_rejects_xfa_full_with_typed_error_and_allows_xfa_foreground() {
        let dir = tempfile::tempdir().unwrap();
        let full_path = dir.path().join("xfa-full.pdf");
        xfa_full_fixture(&full_path);
        let before = std::fs::read(&full_path).unwrap();
        let err = fill_form_fields_report_with_warnings(
            full_path.to_string_lossy().to_string(),
            vec![edit(0, 0, "xfa_fallback", text("attempt"))],
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, super::super::FORM_XFA_UNSUPPORTED);
        assert_eq!(std::fs::read(&full_path).unwrap(), before);

        let hybrid_path = dir.path().join("xfa-hybrid.pdf");
        xfa_foreground_fixture(&hybrid_path);
        let (_, warnings) = fill_form_fields_report_with_warnings(
            hybrid_path.to_string_lossy().to_string(),
            vec![edit(0, 0, "hybrid_name", text("Grace"))],
            None,
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(value_of(&hybrid_path, 0, 0).as_deref(), Some("Grace"));
    }

    #[test]
    fn detects_undrawn_unicode_glyphs_without_false_positives_on_password_hidden_or_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("glyphs.pdf");
        let mut f = FormFixture::new();
        // 0: Normal visible text field (BMP unencodable Azeri ə U+0259 + Romanian ș/ț U+0219/U+021B)
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("unencodable") },
            [50.0, 740.0, 350.0, 765.0],
        );
        // 1: Normal visible text field (Turkish — clean on patched macOS, detected on unpatched)
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("turkish") },
            [50.0, 700.0, 350.0, 725.0],
        );
        // 2: Password field (must be skipped even with unencodable chars)
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("pass"), "Ff" => 1 << 13 },
            [50.0, 660.0, 250.0, 685.0],
        );
        // 3: Hidden field (must be skipped)
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("hidden"), "F" => 2 },
            [50.0, 620.0, 250.0, 645.0],
        );
        // 4: Very narrow box with long ASCII text (overflow must NOT false-positive!)
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("narrow") },
            [50.0, 580.0, 95.0, 600.0],
        );
        f.save(&path, true);

        let (_, warnings) = fill_form_fields_report_with_warnings(
            path.to_string_lossy().to_string(),
            vec![
                edit(0, 0, "unencodable", text("Bakı əl ș ț ə")),
                edit(0, 1, "turkish", text("Çağrı Şişli ığüö")),
                edit(0, 2, "pass", text("gizli-ə-ș")),
                edit(0, 4, "narrow", text("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789")),
            ],
            None,
        )
        .unwrap();

        // /V still stores the exact unencodable Unicode text without data loss.
        assert_eq!(value_of(&path, 0, 0).as_deref(), Some("Bakı əl ș ț ə"));
        // Only the unencodable visible field should report missing glyphs; password & narrow must NOT!
        assert!(
            warnings.iter().all(|w| w.field_name != "pass"
                && w.field_name != "narrow"
                && w.field_name != "hidden"),
            "unexpected false positive in warnings: {warnings:?}"
        );
        let unenc = warnings
            .iter()
            .find(|w| w.field_name == "unencodable")
            .expect("expected appearance warning for unencodable Unicode chars");
        assert_eq!(unenc.page_index, 0);
        assert_eq!(unenc.annot_index, 0);
        assert_eq!(unenc.stored_value, "Bakı əl ș ț ə");
        // Azeri ə (U+0259) and Romanian ș/ț (U+0219/U+021B) are unencodable in WinAnsi/CP1250/CP1254
        // and must be reported deduplicated in order of appearance.
        // On patched macOS arm64 Turkish dotless `ı` (U+0131) renders cleanly; on upstream
        // unpatched Linux/Windows PDFium `ı` is also dropped and reported first.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            assert_eq!(unenc.undrawn_chars, vec!["ə", "ș", "ț"]);
            assert!(
                warnings.iter().all(|w| w.field_name != "turkish"),
                "patched macOS arm64 should draw Turkish glyphs cleanly: {warnings:?}"
            );
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            assert!(
                unenc.undrawn_chars == vec!["ı", "ə", "ș", "ț"]
                    || unenc.undrawn_chars == vec!["ə", "ș", "ț"],
                "unexpected undrawn chars on non-macOS-arm64 runtime: {:?}",
                unenc.undrawn_chars
            );
        }
    }

    #[test]
    fn encrypted_form_fill_enforces_fill_forms_permission_and_preserves_encryption() {
        use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
        use lopdf::{Document, EncryptionState, EncryptionVersion, Object, Permissions};
        use std::sync::Arc;

        #[derive(Clone, Copy)]
        enum Kind {
            Rc4_128,
            Aes128,
            Aes256,
        }

        let base_dir = tempfile::tempdir().unwrap();
        let base_path = base_dir.path().join("base-form.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("customer") },
            [50.0, 700.0, 250.0, 725.0],
        );
        f.save(&base_path, true);
        let base_bytes = std::fs::read(&base_path).unwrap();

        let encrypt = |kind: Kind, owner: &str, user: &str, perms: Permissions| -> (Vec<u8>, i32) {
            let mut doc = Document::load_mem(&base_bytes).unwrap();
            if !doc.trailer.has(b"ID") {
                doc.trailer.set(
                    "ID",
                    Object::Array(vec![
                        Object::string_literal("fill-enc-id"),
                        Object::string_literal("fill-enc-id"),
                    ]),
                );
            }
            let key = [0x71u8; 32];
            let (version, rev) = match kind {
                Kind::Rc4_128 => (
                    EncryptionVersion::V2 {
                        document: &doc,
                        owner_password: owner,
                        user_password: user,
                        key_length: 128,
                        permissions: perms,
                    },
                    3,
                ),
                Kind::Aes128 => (
                    EncryptionVersion::V4 {
                        document: &doc,
                        encrypt_metadata: true,
                        crypt_filters: BTreeMap::from([(
                            b"StdCF".to_vec(),
                            Arc::new(Aes128CryptFilter) as Arc<dyn CryptFilter>,
                        )]),
                        stream_filter: b"StdCF".to_vec(),
                        string_filter: b"StdCF".to_vec(),
                        owner_password: owner,
                        user_password: user,
                        permissions: perms,
                    },
                    4,
                ),
                Kind::Aes256 => (
                    EncryptionVersion::V5 {
                        encrypt_metadata: true,
                        crypt_filters: BTreeMap::from([(
                            b"StdCF".to_vec(),
                            Arc::new(Aes256CryptFilter) as Arc<dyn CryptFilter>,
                        )]),
                        file_encryption_key: &key,
                        stream_filter: b"StdCF".to_vec(),
                        string_filter: b"StdCF".to_vec(),
                        owner_password: owner,
                        user_password: user,
                        permissions: perms,
                    },
                    6,
                ),
            };
            let state = EncryptionState::try_from(version).unwrap();
            doc.encrypt(&state).unwrap();
            let mut out = Vec::new();
            doc.save_to(&mut out).unwrap();
            (out, rev)
        };

        for (kind, owner_pw, user_pw) in [
            (Kind::Rc4_128, "ff-rc4-owner", "ff-rc4-user"),
            (Kind::Aes128, "ff-aes128-owner", "ff-aes128-user"),
            (Kind::Aes256, "Sahip-Form", "Kullanıcı-Form-ğş"),
        ] {
            let dir = tempfile::tempdir().unwrap();

            // 1. PRINTABLE only (no FILLABLE): rejected with DOCUMENT_SESSION_PERMISSION_DENIED, bytes unchanged.
            let (restricted_bytes, expected_rev) =
                encrypt(kind, owner_pw, user_pw, Permissions::PRINTABLE);
            let restricted_path = dir.path().join("restricted.pdf");
            std::fs::write(&restricted_path, &restricted_bytes).unwrap();
            let err = fill_form_fields_report_with_warnings(
                restricted_path.to_string_lossy().into_owned(),
                vec![edit(0, 0, "customer", text("Blocked"))],
                Some(user_pw.into()),
            )
            .unwrap_err();
            assert_eq!(err.code, DOCUMENT_SESSION_PERMISSION_DENIED);
            assert!(err.detail.contains("güvenlik izinleri"), "{}", err.detail);
            assert_eq!(std::fs::read(&restricted_path).unwrap(), restricted_bytes);

            // Wrong password rejected unchanged.
            assert!(fill_form_fields_report_with_warnings(
                restricted_path.to_string_lossy().into_owned(),
                vec![edit(0, 0, "customer", text("WrongPw"))],
                Some("wrong".into()),
            )
            .is_err());
            assert_eq!(std::fs::read(&restricted_path).unwrap(), restricted_bytes);

            // 2. FILLABLE only (without MODIFIABLE/ANNOTABLE): succeeds and preserves encryption.
            let (permitted_bytes, _) = encrypt(kind, owner_pw, user_pw, Permissions::FILLABLE);
            let permitted_path = dir.path().join("permitted.pdf");
            std::fs::write(&permitted_path, &permitted_bytes).unwrap();

            fill_form_fields_report_with_warnings(
                permitted_path.to_string_lossy().into_owned(),
                vec![edit(0, 0, "customer", text("Ada Lovelace"))],
                Some(user_pw.into()),
            )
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
                assert!(pdfium.load_pdf_from_file(&permitted_path, None).is_err());
                let doc = pdfium
                    .load_pdf_from_file(&permitted_path, Some(user_pw))
                    .map_err(|e| e.to_string())?;
                let widgets =
                    crate::forms::read_page_form_fields(&doc, 0).map_err(|e| format!("{e:?}"))?;
                assert_eq!(widgets[0].value.as_deref(), Some("Ada Lovelace"));
                Ok(())
            })
            .unwrap();
        }
    }
}
