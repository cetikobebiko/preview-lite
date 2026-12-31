//! Form alanlarını varsayılan değerlerine (`/DV`) sıfırlama (Item 16, Bölüm 1).
//!
//! Yalnız job worker'da, session snapshot'ının kopyası üzerinde `atomic_write_pdf` içinde
//! çalışır.
//!
//! `AGENTS.md` `lopdf` gerekçesi:
//! 1. PDFium'un public C API'si kalıtımlı `/DV`, Name tipindeki `/DV` (checkbox/radio), Array
//!    tipindeki `/DV` (çoklu seçimli liste), `/AP /N` durum adları ve `/Opt` `[export, display]`
//!    çiftlerini doğrudan okumayı desteklemez; `lopdf` salt-okunur `/DV`/`/Opt` incelemesi için
//!    kullanılır.
//! 2. `pdfium-render 0.8.37` varsayılan özellikleriyle `FPDFAnnot_SetFormFieldFlags` açmadığı
//!    için `NoToggleToOff` (`Ff` bit 15) taşıyan bir radyo grubunu `/Off`'a sıfırlamak ve
//!    düzenlenebilir olmayan bir combo kutusunun seçimini tamamen boşaltmak PDFium `FORM_*`
//!    üzerinden tek başına yapılamaz. Yalnızca bu iki uç durumda, PDFium kaydından sonra
//!    sınırlı `lopdf::IncrementalDocument` ile ilgili widget/parent sözlüklerinde `/V`/`/AS`/`/I`
//!    artımlı olarak `/Off`/boş duruma çekilir; böylece imzalı önek baytları korunur ve çıktı
//!    PDFium ile yeniden açılıp doğrulanır.
//!
//! Her iki `lopdf` kullanımı da PDFium preflight'ından (şifresiz, geçerli, `XfaFull` değil)
//! sonra, `MAX_RESET_INPUT_BYTES` ve `MAX_STRUCTURAL_DEPTH` sınırları içinde ve yalnızca izole
//! job worker'da çalışır.

use super::fill::{
    field_actions, field_name, field_value, focus, is_checked, normalize_newlines, press_space,
    recalculate, replace_text, same_text, scan_fields, wide_string, write_text, FormEnvironment,
    RawAnnotation, RawPage, ANNOT_FLAG_HIDDEN, ANNOT_FLAG_INVISIBLE, ANNOT_FLAG_NOVIEW,
    CHOICE_FLAG_MULTI_SELECT, FIELD_FLAG_EDIT, FIELD_FLAG_NO_TOGGLE_TO_OFF, FIELD_FLAG_READ_ONLY,
    FPDF_ANNOT_WIDGET, FPDF_FORMFIELD_CHECKBOX, FPDF_FORMFIELD_COMBOBOX, FPDF_FORMFIELD_LISTBOX,
    FPDF_FORMFIELD_PUSHBUTTON, FPDF_FORMFIELD_RADIOBUTTON, FPDF_FORMFIELD_SIGNATURE,
    FPDF_FORMFIELD_TEXTFIELD,
};
use super::{
    check_form_type_for_mutation, decode_pdf_text, inherited_key, resolve_obj,
    validate_target_pages, FormFieldKind, FormMutationError, MAX_FORM_OPTIONS_PER_FIELD,
    MAX_FORM_TEXT_CHARS, MAX_STRUCTURAL_DEPTH, SESSION_FORM_RESET_INVALID,
    SESSION_FORM_RESET_NO_FIELDS,
};
use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure, DocumentIoStage,
};
use crate::incremental_save::{self, RawDocument};
use crate::pdf_permissions::{RequiredPermission, DOCUMENT_SESSION_PERMISSION_DENIED};
use lopdf::{Dictionary, Document, IncrementalDocument, Object, ObjectId};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::os::raw::c_int;
use std::path::{Path, PathBuf};

const OPERATION: &str = "reset_form_fields";
/// Salt-okunur `/DV` yapısal incelemesi için dosya boyutu sınırı (256 MiB).
pub const MAX_RESET_INPUT_BYTES: usize = 256 * 1024 * 1024;
const MAX_RESET_WIDGETS: usize = 100_000;

/// Form sıfırlama sonucu özeti.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FormResetSummary {
    pub reset_count: u32,
    pub skipped_read_only_count: u32,
    pub skipped_signature_count: u32,
}

/// İsteğin belgeden bağımsız doğrulaması (`pages` boşsa tüm sayfalar).
pub fn validate_request(pages: &[u32]) -> Result<(), String> {
    validate_target_pages(pages)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum DefaultValue {
    #[default]
    None,
    Text(String),
    Name(String),
    Array(Vec<String>),
}

#[derive(Debug, Clone, Default)]
struct WidgetDefaults {
    dv: DefaultValue,
    /// `/Opt` girdileri: `(export_value, display_label)`.
    opt_pairs: Vec<(String, String)>,
    /// `/AP /N` sözlüğündeki `Off` dışındaki açık durum adı.
    on_state: Option<String>,
}

#[derive(Debug, Clone)]
enum ExpectedResetValue {
    Text(String),
    Checkbox(bool),
    RadioChecked,
    RadioUnchecked,
    Choice(Vec<u32>),
    ComboText(String),
}

#[derive(Debug, Clone)]
struct ExpectedResetWidget {
    page_index: u32,
    annot_index: u32,
    field_name: String,
    value: ExpectedResetValue,
}

#[derive(Debug, Clone)]
enum IncrementalStructuralClear {
    /// `NoToggleToOff` taşıyan radyo grubundaki tüm widget'ları `/Off` yapar.
    RadioGroupOff { widgets: Vec<(u32, u32)> },
    /// Düzenlenebilir olmayan combo kutusunun `/V`, `/I` ve `/AP` girdilerini temizler.
    ComboClear { page_index: u32, annot_index: u32 },
}

#[derive(Debug, Clone)]
struct RadioKid {
    page_index: u32,
    annot_index: u32,
    checked: bool,
    on_state: Option<String>,
    export_value: String,
}

/// `file_path`'teki PDF'in form alanlarını varsayılan değerlerine (`/DV`) sıfırlar.
pub(crate) fn reset_form_fields_report(
    file_path: String,
    pages: Vec<u32>,
    password: Option<String>,
) -> Result<(AtomicWriteReport, FormResetSummary), FormMutationError> {
    if let Err(detail) = validate_request(&pages) {
        let io = DocumentIoError::new(
            OPERATION,
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail.clone(),
        );
        return Err(FormMutationError {
            code: SESSION_FORM_RESET_INVALID,
            detail,
            io: Some(Box::new(io)),
        });
    }
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let typed_error: Cell<Option<&'static str>> = Cell::new(None);
    let summary_slot: RefCell<Option<FormResetSummary>> = RefCell::new(None);
    let result = atomic_write_pdf_with_credential(
        OPERATION,
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        |pdfium, temp| {
            let (expected, summary) = reset_and_save(
                pdfium.bindings(),
                &source,
                password.as_deref(),
                &pages,
                temp,
                &typed_error,
            )?;
            *summary_slot.borrow_mut() = Some(summary);
            Ok(expected)
        },
        |document, expected| verify_reset_saved(document, expected),
    );
    match result {
        Ok(report) => {
            let summary = summary_slot.into_inner().unwrap_or(FormResetSummary {
                reset_count: 0,
                skipped_read_only_count: 0,
                skipped_signature_count: 0,
            });
            Ok((report, summary))
        }
        Err(io) => Err(FormMutationError::from_io(
            io,
            typed_error.get(),
            SESSION_FORM_RESET_INVALID,
        )),
    }
}

fn reset_and_save(
    bindings: &dyn PdfiumLibraryBindings,
    source: &Path,
    password: Option<&str>,
    requested_pages: &[u32],
    temp: &Path,
    error_code: &Cell<Option<&'static str>>,
) -> Result<(Vec<ExpectedResetWidget>, FormResetSummary), DocumentIoFailure> {
    // 1. PDFium preflight: şifreleme izinleri, XFA / AcroForm türü, sayfa sınırları (lopdf'ten ÖNCE).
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
        SESSION_FORM_RESET_INVALID,
        error_code,
    )?;
    let page_count = u32::try_from(bindings.FPDF_GetPageCount(document.handle)).unwrap_or(0);
    let target_pages = resolve_target_pages(requested_pages, page_count)?;

    // 2. Sınırlı salt-okunur lopdf `/DV`, `/Opt` ve `/AP /N` incelemesi.
    let defaults_map = read_widget_defaults_bounded(source, password, &target_pages)?;

    // 3. PDFium FORM_* ortamı ile hedef sayfalardaki alanları sıfırla.
    let form = FormEnvironment::init(bindings, &document)?;
    let mut expected: Vec<ExpectedResetWidget> = Vec::new();
    let mut edited: BTreeMap<String, String> = BTreeMap::new();
    let mut reset_fields: HashSet<String> = HashSet::new();
    let mut skipped_read_only: HashSet<String> = HashSet::new();
    let mut skipped_signatures: HashSet<String> = HashSet::new();
    let mut radio_groups: BTreeMap<String, (DefaultValue, Vec<RadioKid>)> = BTreeMap::new();
    let mut structural_clears: Vec<IncrementalStructuralClear> = Vec::new();
    let mut pdfium_mutated = false;
    let mut total_widgets = 0usize;

    for &page_index in &target_pages {
        let page = RawPage::load(bindings, &document, &form, page_index)?;
        let annot_count = bindings.FPDFPage_GetAnnotCount(page.handle);
        for idx in 0..annot_count {
            let annot = RawAnnotation::get(bindings, &page, idx)?;
            if bindings.FPDFAnnot_GetSubtype(annot.handle) != FPDF_ANNOT_WIDGET {
                continue;
            }
            total_widgets += 1;
            if total_widgets > MAX_RESET_WIDGETS {
                return Err(DocumentIoFailure::preflight(format!(
                    "Belgede form sıfırlama için {MAX_RESET_WIDGETS}'den fazla widget var"
                )));
            }
            let annot_index = u32::try_from(idx).unwrap_or(u32::MAX);
            let field_type = bindings.FPDFAnnot_GetFormFieldType(form.handle, annot.handle);
            let name = field_name(bindings, &form, &annot);
            let key_name = if name.is_empty() {
                format!("__anon_{page_index}_{annot_index}")
            } else {
                name.clone()
            };

            if field_type == FPDF_FORMFIELD_SIGNATURE {
                skipped_signatures.insert(key_name);
                continue;
            }
            if field_type == FPDF_FORMFIELD_PUSHBUTTON {
                continue;
            }
            let flags = bindings.FPDFAnnot_GetFormFieldFlags(form.handle, annot.handle);
            if flags & FIELD_FLAG_READ_ONLY != 0 {
                skipped_read_only.insert(key_name);
                continue;
            }
            let annot_flags = bindings.FPDFAnnot_GetFlags(annot.handle);
            let is_non_interactive_hidden =
                annot_flags & (ANNOT_FLAG_INVISIBLE | ANNOT_FLAG_HIDDEN | ANNOT_FLAG_NOVIEW) != 0;
            let defaults = defaults_map
                .get(&(page_index, annot_index))
                .cloned()
                .unwrap_or_default();

            match field_type {
                FPDF_FORMFIELD_TEXTFIELD => {
                    let target_raw = match &defaults.dv {
                        DefaultValue::Text(s) | DefaultValue::Name(s) => s.clone(),
                        _ => String::new(),
                    };
                    let current = field_value(bindings, &form, &annot);
                    if same_text(&current, &target_raw) {
                        continue;
                    }
                    if is_non_interactive_hidden && !try_focus(bindings, &form, &annot) {
                        continue;
                    }
                    // Guardrail #3: keystroke/validate çalıştırılmaz, yalnız format uygulanır.
                    let actions = field_actions(bindings, &form, &annot);
                    write_text(
                        bindings,
                        &form,
                        &page,
                        &annot,
                        &name,
                        &target_raw,
                        &actions.format,
                    )?;
                    edited.insert(name.clone(), target_raw.clone());
                    expected.push(ExpectedResetWidget {
                        page_index,
                        annot_index,
                        field_name: name.clone(),
                        value: ExpectedResetValue::Text(target_raw),
                    });
                    reset_fields.insert(key_name);
                    pdfium_mutated = true;
                }
                FPDF_FORMFIELD_CHECKBOX => {
                    let export = read_export_value(bindings, &form, &annot);
                    let target_checked = checkbox_default_checked(
                        &defaults.dv,
                        defaults.on_state.as_deref(),
                        &export,
                    );
                    if is_checked(bindings, &form, &annot) == target_checked {
                        continue;
                    }
                    if is_non_interactive_hidden && !try_focus(bindings, &form, &annot) {
                        continue;
                    }
                    press_space(bindings, &form, &page, &annot)?;
                    if is_checked(bindings, &form, &annot) != target_checked {
                        return Err(DocumentIoFailure::write(format!(
                            "'{name}' checkbox varsayılan durumuna sıfırlanamadı"
                        )));
                    }
                    edited.insert(name.clone(), field_value(bindings, &form, &annot));
                    expected.push(ExpectedResetWidget {
                        page_index,
                        annot_index,
                        field_name: name.clone(),
                        value: ExpectedResetValue::Checkbox(target_checked),
                    });
                    reset_fields.insert(key_name);
                    pdfium_mutated = true;
                }
                FPDF_FORMFIELD_RADIOBUTTON => {
                    let export = read_export_value(bindings, &form, &annot);
                    let checked = is_checked(bindings, &form, &annot);
                    let entry = radio_groups
                        .entry(name.clone())
                        .or_insert_with(|| (defaults.dv.clone(), Vec::new()));
                    if matches!(entry.0, DefaultValue::None)
                        && !matches!(defaults.dv, DefaultValue::None)
                    {
                        entry.0 = defaults.dv.clone();
                    }
                    entry.1.push(RadioKid {
                        page_index,
                        annot_index,
                        checked,
                        on_state: defaults.on_state.clone(),
                        export_value: export,
                    });
                }
                FPDF_FORMFIELD_COMBOBOX => {
                    if let Some((exp, needs_structural_clear)) = reset_combo_box(
                        bindings,
                        &form,
                        &page,
                        &annot,
                        page_index,
                        annot_index,
                        &name,
                        flags,
                        is_non_interactive_hidden,
                        &defaults,
                    )? {
                        if needs_structural_clear {
                            edited.insert(name.clone(), String::new());
                            structural_clears.push(IncrementalStructuralClear::ComboClear {
                                page_index,
                                annot_index,
                            });
                        } else {
                            edited.insert(name.clone(), field_value(bindings, &form, &annot));
                            pdfium_mutated = true;
                        }
                        expected.push(exp);
                        reset_fields.insert(key_name);
                    }
                }
                FPDF_FORMFIELD_LISTBOX => {
                    if let Some(exp) = reset_list_box(
                        bindings,
                        &form,
                        &page,
                        &annot,
                        page_index,
                        annot_index,
                        &name,
                        flags,
                        is_non_interactive_hidden,
                        &defaults,
                    )? {
                        edited.insert(name.clone(), field_value(bindings, &form, &annot));
                        expected.push(exp);
                        reset_fields.insert(key_name);
                        pdfium_mutated = true;
                    }
                }
                _ => {}
            }
        }
    }

    // Radyo gruplarını grup düzeyinde sıfırla (kardeş widget tutarlılığı).
    for (group_name, (dv, kids)) in radio_groups {
        if kids.is_empty() {
            continue;
        }
        let target_dv = match &dv {
            DefaultValue::Name(s) | DefaultValue::Text(s) => {
                let clean = s.trim_start_matches('/');
                (!clean.is_empty() && clean != "Off").then_some(clean)
            }
            _ => None,
        };
        let target_kid = target_dv.and_then(|wanted| {
            kids.iter().find(|kid| {
                kid.on_state.as_deref() == Some(wanted)
                    || (!kid.export_value.is_empty() && kid.export_value == wanted)
            })
        });

        if let Some(target) = target_kid {
            if target.checked {
                continue;
            }
            let page = RawPage::load(bindings, &document, &form, target.page_index)?;
            let idx = c_int::try_from(target.annot_index)
                .map_err(|_| DocumentIoFailure::write("Annotation indeksi sınır dışı"))?;
            let annot = RawAnnotation::get(bindings, &page, idx)?;
            press_space(bindings, &form, &page, &annot)?;
            if !is_checked(bindings, &form, &annot) {
                return Err(DocumentIoFailure::write(format!(
                    "'{group_name}' radio düğmesi varsayılan değerine seçilemedi"
                )));
            }
            edited.insert(group_name.clone(), field_value(bindings, &form, &annot));
            expected.push(ExpectedResetWidget {
                page_index: target.page_index,
                annot_index: target.annot_index,
                field_name: group_name.clone(),
                value: ExpectedResetValue::RadioChecked,
            });
            reset_fields.insert(group_name);
            pdfium_mutated = true;
        } else {
            // /DV yok veya /Off -> seçili radio düğmesini kapat.
            let Some(checked_kid) = kids.iter().find(|kid| kid.checked) else {
                continue;
            };
            let page = RawPage::load(bindings, &document, &form, checked_kid.page_index)?;
            let idx = c_int::try_from(checked_kid.annot_index)
                .map_err(|_| DocumentIoFailure::write("Annotation indeksi sınır dışı"))?;
            let annot = RawAnnotation::get(bindings, &page, idx)?;
            let orig_flags = bindings.FPDFAnnot_GetFormFieldFlags(form.handle, annot.handle);
            let cleared_via_pdfium = if orig_flags & FIELD_FLAG_NO_TOGGLE_TO_OFF == 0 {
                press_space(bindings, &form, &page, &annot)?;
                !is_checked(bindings, &form, &annot)
            } else {
                false
            };
            if cleared_via_pdfium {
                pdfium_mutated = true;
            } else {
                // `NoToggleToOff` set veya PDFium kapatamadı: artımlı lopdf geçişiyle `/Off` yap.
                structural_clears.push(IncrementalStructuralClear::RadioGroupOff {
                    widgets: kids
                        .iter()
                        .map(|kid| (kid.page_index, kid.annot_index))
                        .collect(),
                });
            }
            edited.insert(group_name.clone(), String::new());
            expected.push(ExpectedResetWidget {
                page_index: checked_kid.page_index,
                annot_index: checked_kid.annot_index,
                field_name: group_name.clone(),
                value: ExpectedResetValue::RadioUnchecked,
            });
            reset_fields.insert(group_name);
        }
    }

    // 4. AF yeniden hesaplama (salt-okunur toplam alanları dahil güncellenir).
    let fields = scan_fields(bindings, source_str, password)?;
    let calculated = recalculate(&fields, &edited)?;
    let mut writes_by_page: BTreeMap<u32, Vec<_>> = BTreeMap::new();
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
            write_text(
                bindings,
                &form,
                &page,
                &annot,
                &write.field_name,
                &write.value,
                &write.format,
            )?;
            expected.retain(|item| item.field_name != write.field_name);
            expected.push(ExpectedResetWidget {
                page_index,
                annot_index: write.annot_index,
                field_name: write.field_name.clone(),
                value: ExpectedResetValue::Text(write.value.clone()),
            });
            reset_fields.insert(write.field_name.clone());
            skipped_read_only.remove(&write.field_name);
            pdfium_mutated = true;
        }
    }

    if reset_fields.is_empty() {
        error_code.set(Some(SESSION_FORM_RESET_NO_FIELDS));
        return Err(DocumentIoFailure::preflight(
            "Sıfırlanacak düzenlenebilir veya değişmiş form alanı bulunamadı",
        ));
    }

    let affected_pages: Vec<u32> = expected.iter().map(|item| item.page_index).collect();
    let mode = if pdfium_mutated || structural_clears.is_empty() {
        incremental_save::save_mutation_for_pages_with_credential(
            &document,
            source,
            temp,
            &affected_pages,
            password,
        )?
    } else {
        let source_bytes =
            crate::document_structure::read_bounded_bytes(source, MAX_RESET_INPUT_BYTES, || {
                "PDF boyutu artımlı sıfırlama sınırını aşıyor".to_string()
            })
            .map_err(DocumentIoFailure::preflight)?;
        if let Some(reason) = incremental_save::find_xref_inconsistency(&source_bytes) {
            if bindings.FPDF_GetSignatureCount(document.handle) > 0 {
                return Err(DocumentIoFailure::preflight(format!(
                    "İmzalı belge artımlı (incremental) kaydedilemedi; imzaları korumak için tam yeniden yazıma geçilmedi: Belgenin xref zinciri onarım gerektiriyor: {reason}"
                )));
            }
            incremental_save::save_mutation_for_pages_with_credential(
                &document,
                source,
                temp,
                &affected_pages,
                password,
            )?
        } else {
            std::fs::copy(source, temp).map_err(|error| {
                DocumentIoFailure::write(format!("Kaynak PDF temp'e kopyalanamadı: {error}"))
            })?;
            incremental_save::WriteMode::Appended
        }
    };
    if !structural_clears.is_empty() {
        apply_incremental_structural_clears(temp, password, &structural_clears)?;
    }
    let summary = FormResetSummary {
        reset_count: u32::try_from(reset_fields.len()).unwrap_or(u32::MAX),
        skipped_read_only_count: u32::try_from(skipped_read_only.len()).unwrap_or(u32::MAX),
        skipped_signature_count: u32::try_from(skipped_signatures.len()).unwrap_or(u32::MAX),
    };
    tracing::info!(
        operation = OPERATION,
        write_mode = ?mode,
        reset_count = summary.reset_count,
        skipped_read_only = summary.skipped_read_only_count,
        skipped_signatures = summary.skipped_signature_count,
        "Form alanları varsayılan değerlerine sıfırlandı"
    );
    Ok((expected, summary))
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

fn try_focus(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
) -> bool {
    let ok = bindings.is_true(bindings.FORM_SetFocusedAnnot(form.handle, annot.handle));
    if ok {
        bindings.FORM_ForceToKillFocus(form.handle);
    }
    ok
}

fn read_export_value(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
) -> String {
    wide_string(|buffer, length| {
        bindings.FPDFAnnot_GetFormFieldExportValue(form.handle, annot.handle, buffer, length)
    })
}

fn checkbox_default_checked(dv: &DefaultValue, on_state: Option<&str>, export: &str) -> bool {
    let wanted = match dv {
        DefaultValue::Name(s) | DefaultValue::Text(s) => s.trim_start_matches('/'),
        _ => return false,
    };
    if wanted.is_empty() || wanted == "Off" {
        return false;
    }
    if let Some(on) = on_state {
        if wanted == on {
            return true;
        }
    }
    if !export.is_empty() && wanted == export {
        return true;
    }
    on_state.is_none() && export.is_empty()
}

fn option_label(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
    index: c_int,
) -> String {
    wide_string(|buffer, length| {
        bindings.FPDFAnnot_GetOptionLabel(form.handle, annot.handle, index, buffer, length)
    })
}

fn match_option_index(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
    option_count: c_int,
    opt_pairs: &[(String, String)],
    wanted: &str,
) -> Option<u32> {
    let count = usize::try_from(option_count.max(0)).unwrap_or(0);
    // Önce `/Opt` export değeri, sonra `/Opt` görüntü etiketi eşleştirilir.
    for (idx, (export, _)) in opt_pairs.iter().enumerate().take(count) {
        if export == wanted {
            return u32::try_from(idx).ok();
        }
    }
    for (idx, (_, label)) in opt_pairs.iter().enumerate().take(count) {
        if label == wanted {
            return u32::try_from(idx).ok();
        }
    }
    for idx in 0..option_count.max(0) {
        if option_label(bindings, form, annot, idx) == wanted {
            return u32::try_from(idx).ok();
        }
    }
    None
}

fn selected_option_indices(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    annot: &RawAnnotation<'_>,
    option_count: c_int,
) -> Vec<u32> {
    (0..option_count.max(0))
        .filter(|index| {
            bindings.is_true(bindings.FPDFAnnot_IsOptionSelected(form.handle, annot.handle, *index))
        })
        .map(|index| index as u32)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn reset_combo_box(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    page: &RawPage<'_>,
    annot: &RawAnnotation<'_>,
    page_index: u32,
    annot_index: u32,
    name: &str,
    flags: c_int,
    is_non_interactive_hidden: bool,
    defaults: &WidgetDefaults,
) -> Result<Option<(ExpectedResetWidget, bool)>, DocumentIoFailure> {
    let option_count = bindings
        .FPDFAnnot_GetOptionCount(form.handle, annot.handle)
        .max(0);
    let current_selected = selected_option_indices(bindings, form, annot, option_count);
    let current_val = field_value(bindings, form, annot);
    let editable = flags & FIELD_FLAG_EDIT != 0;

    let dv_text = match &defaults.dv {
        DefaultValue::Text(s) | DefaultValue::Name(s) if !s.is_empty() => Some(s.as_str()),
        DefaultValue::Array(items) => items.first().map(String::as_str).filter(|s| !s.is_empty()),
        _ => None,
    };

    if let Some(wanted) = dv_text {
        if let Some(idx) = match_option_index(
            bindings,
            form,
            annot,
            option_count,
            &defaults.opt_pairs,
            wanted,
        ) {
            let opt_lbl = option_label(bindings, form, annot, idx as c_int);
            let export_matches = defaults
                .opt_pairs
                .get(idx as usize)
                .is_some_and(|(export, _)| same_text(&current_val, export));
            if current_selected == vec![idx]
                && (same_text(&current_val, &opt_lbl) || export_matches)
            {
                return Ok(None);
            }
            if is_non_interactive_hidden && !try_focus(bindings, form, annot) {
                return Ok(None);
            }
            apply_choice_indices(bindings, form, page, annot, name, option_count, &[idx])?;
            return Ok(Some((
                ExpectedResetWidget {
                    page_index,
                    annot_index,
                    field_name: name.to_string(),
                    value: ExpectedResetValue::Choice(vec![idx]),
                },
                false,
            )));
        }
        if editable {
            if same_text(&current_val, wanted) && current_selected.is_empty() {
                return Ok(None);
            }
            if is_non_interactive_hidden && !try_focus(bindings, form, annot) {
                return Ok(None);
            }
            if !current_selected.is_empty() {
                apply_choice_indices(bindings, form, page, annot, name, option_count, &[])?;
            }
            replace_text(bindings, form, page, annot, name, wanted)?;
            return Ok(Some((
                ExpectedResetWidget {
                    page_index,
                    annot_index,
                    field_name: name.to_string(),
                    value: ExpectedResetValue::ComboText(wanted.to_string()),
                },
                false,
            )));
        }
    }

    // /DV yok veya eşleşmiyor -> seçimi temizle.
    if current_selected.is_empty() && current_val.is_empty() {
        return Ok(None);
    }
    if is_non_interactive_hidden && !try_focus(bindings, form, annot) {
        return Ok(None);
    }
    if !current_selected.is_empty() {
        apply_choice_indices(bindings, form, page, annot, name, option_count, &[])?;
    }
    let mut needs_structural_clear = false;
    if !field_value(bindings, form, annot).is_empty() {
        if editable {
            replace_text(bindings, form, page, annot, name, "")?;
        }
        if !field_value(bindings, form, annot).is_empty()
            || !selected_option_indices(bindings, form, annot, option_count).is_empty()
        {
            needs_structural_clear = true;
        }
    }
    Ok(Some((
        ExpectedResetWidget {
            page_index,
            annot_index,
            field_name: name.to_string(),
            value: ExpectedResetValue::Choice(Vec::new()),
        },
        needs_structural_clear,
    )))
}

#[allow(clippy::too_many_arguments)]
fn reset_list_box(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    page: &RawPage<'_>,
    annot: &RawAnnotation<'_>,
    page_index: u32,
    annot_index: u32,
    name: &str,
    flags: c_int,
    is_non_interactive_hidden: bool,
    defaults: &WidgetDefaults,
) -> Result<Option<ExpectedResetWidget>, DocumentIoFailure> {
    let option_count = bindings
        .FPDFAnnot_GetOptionCount(form.handle, annot.handle)
        .max(0);
    let multi = flags & CHOICE_FLAG_MULTI_SELECT != 0;
    let wanted_values: Vec<&str> = match &defaults.dv {
        DefaultValue::Text(s) | DefaultValue::Name(s) if !s.is_empty() => vec![s.as_str()],
        DefaultValue::Array(items) => items
            .iter()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    };
    let mut target_indices: Vec<u32> = Vec::new();
    for wanted in wanted_values {
        if let Some(idx) = match_option_index(
            bindings,
            form,
            annot,
            option_count,
            &defaults.opt_pairs,
            wanted,
        ) {
            if !target_indices.contains(&idx) {
                target_indices.push(idx);
                if !multi {
                    break;
                }
            }
        }
    }
    target_indices.sort_unstable();
    let current_selected = selected_option_indices(bindings, form, annot, option_count);
    if current_selected == target_indices {
        return Ok(None);
    }
    if is_non_interactive_hidden && !try_focus(bindings, form, annot) {
        return Ok(None);
    }
    apply_choice_indices(
        bindings,
        form,
        page,
        annot,
        name,
        option_count,
        &target_indices,
    )?;
    let actual = selected_option_indices(bindings, form, annot, option_count);
    if actual != target_indices {
        return Err(DocumentIoFailure::write(format!(
            "'{name}' listesi varsayılan seçimine sıfırlanamadı"
        )));
    }
    Ok(Some(ExpectedResetWidget {
        page_index,
        annot_index,
        field_name: name.to_string(),
        value: ExpectedResetValue::Choice(target_indices),
    }))
}

fn apply_choice_indices(
    bindings: &dyn PdfiumLibraryBindings,
    form: &FormEnvironment<'_>,
    page: &RawPage<'_>,
    annot: &RawAnnotation<'_>,
    field_name: &str,
    option_count: c_int,
    selected: &[u32],
) -> Result<(), DocumentIoFailure> {
    focus(bindings, form, annot, field_name)?;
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
    Ok(())
}

// ---------------------------------------------------------------------------
// Sınırlı artımlı lopdf temizliği (yalnız NoToggleToOff radio & non-editable combo)
// ---------------------------------------------------------------------------

const MAX_DECOMPRESSED_RESET_STREAM_BYTES: usize = 64 * 1024 * 1024;
const STALE_RESET_TRAILER_KEYS: &[&[u8]] = &[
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

fn apply_incremental_structural_clears(
    temp: &Path,
    password: Option<&str>,
    clears: &[IncrementalStructuralClear],
) -> Result<(), DocumentIoFailure> {
    let bytes = std::fs::read(temp)
        .map_err(|error| DocumentIoFailure::write(format!("Temp PDF okunamadı: {error}")))?;
    if bytes.len() > MAX_RESET_INPUT_BYTES {
        return Err(DocumentIoFailure::preflight(
            "PDF boyutu artımlı sıfırlama sınırını aşıyor",
        ));
    }
    let previous = crate::lopdf_compat::load_mem_with_options_and_credential(
        &bytes,
        lopdf::LoadOptions::with_max_decompressed_size(MAX_DECOMPRESSED_RESET_STREAM_BYTES),
        password,
    )
    .map_err(|error| match error {
        crate::lopdf_compat::CredentialedLoadError::Parse => {
            DocumentIoFailure::write("Temp PDF artımlı güncelleme için açılamadı")
        }
        crate::lopdf_compat::CredentialedLoadError::CredentialRequired => {
            DocumentIoFailure::preflight("Şifreli PDF artımlı sıfırlama için parola gerekiyor")
        }
        crate::lopdf_compat::CredentialedLoadError::CredentialRejected => {
            DocumentIoFailure::preflight("Şifreli PDF artımlı sıfırlama parolası doğrulanamadı")
        }
    })?;
    if crate::lopdf_compat::was_encrypted(&previous) {
        let has_indirect_encrypt = previous
            .encryption_state
            .as_ref()
            .and_then(|state| state.encrypt_object_id())
            .is_some();
        if !has_indirect_encrypt {
            return Err(DocumentIoFailure::preflight(
                "Şifreli PDF'nin güvenlik sözlüğü artımlı form sıfırlama için desteklenmiyor",
            ));
        }
    }
    let version = previous.version.clone();
    let pages = previous.get_pages();
    let mut inc = IncrementalDocument::create_from(bytes, previous);
    inc.new_document.version = version;
    for key in STALE_RESET_TRAILER_KEYS {
        inc.new_document.trailer.remove(key);
    }

    let lookup_annot_id = |doc: &Document, page_index: u32, annot_index: u32| -> Option<ObjectId> {
        let page_num = page_index.checked_add(1)?;
        let &page_id = pages.get(&page_num)?;
        let page_dict = doc.get_dictionary(page_id).ok()?;
        let annots = resolve_obj(doc, page_dict.get(b"Annots").ok()?)?
            .as_array()
            .ok()?;
        annots.get(annot_index as usize)?.as_reference().ok()
    };

    let edit_dict = |inc: &mut IncrementalDocument,
                     id: ObjectId,
                     f: &dyn Fn(&mut Dictionary)|
     -> Result<(), DocumentIoFailure> {
        inc.opt_clone_object_to_new_document(id).map_err(|error| {
            DocumentIoFailure::write(format!("Nesne artımlı revizyona kopyalanamadı: {error}"))
        })?;
        let dict = inc
            .new_document
            .get_dictionary_mut(id)
            .map_err(|error| DocumentIoFailure::write(format!("Nesne sözlük değil: {error}")))?;
        f(dict);
        Ok(())
    };

    let clear_ancestors = |inc: &mut IncrementalDocument,
                           ancestor_ids: BTreeSet<ObjectId>|
     -> Result<(), DocumentIoFailure> {
        for ancestor_id in ancestor_ids {
            let needs_clear = inc
                .get_prev_documents()
                .get_dictionary(ancestor_id)
                .ok()
                .is_some_and(|dict| dict.has(b"V") || dict.has(b"I"));
            if needs_clear {
                edit_dict(inc, ancestor_id, &|dict| {
                    dict.remove(b"V");
                    dict.remove(b"I");
                })?;
            }
        }
        Ok(())
    };

    for clear in clears {
        match clear {
            IncrementalStructuralClear::RadioGroupOff { widgets } => {
                let mut ancestor_ids = BTreeSet::new();
                for &(page_index, annot_index) in widgets {
                    let Some(widget_id) =
                        lookup_annot_id(inc.get_prev_documents(), page_index, annot_index)
                    else {
                        continue;
                    };
                    ancestor_ids.extend(collect_ancestor_field_ids(
                        inc.get_prev_documents(),
                        widget_id,
                    ));
                    edit_dict(&mut inc, widget_id, &|dict| {
                        dict.set("AS", Object::Name(b"Off".to_vec()));
                        dict.remove(b"V");
                        dict.remove(b"I");
                    })?;
                }
                clear_ancestors(&mut inc, ancestor_ids)?;
            }
            IncrementalStructuralClear::ComboClear {
                page_index,
                annot_index,
            } => {
                if let Some(widget_id) =
                    lookup_annot_id(inc.get_prev_documents(), *page_index, *annot_index)
                {
                    let ancestor_ids: BTreeSet<ObjectId> =
                        collect_ancestor_field_ids(inc.get_prev_documents(), widget_id)
                            .into_iter()
                            .collect();
                    edit_dict(&mut inc, widget_id, &|dict| {
                        dict.remove(b"V");
                        dict.remove(b"I");
                        dict.remove(b"AP");
                    })?;
                    clear_ancestors(&mut inc, ancestor_ids)?;
                }
            }
        }
    }

    inc.save(temp).map_err(|error| {
        DocumentIoFailure::write(format!("Artımlı sıfırlama kaydedilemedi: {error}"))
    })?;
    Ok(())
}

fn collect_ancestor_field_ids(doc: &Document, start_id: ObjectId) -> Vec<ObjectId> {
    let mut ancestors = Vec::new();
    let mut current = start_id;
    let mut seen = HashSet::new();
    seen.insert(current);
    for _ in 0..MAX_STRUCTURAL_DEPTH {
        let Ok(dict) = doc.get_dictionary(current) else {
            return ancestors;
        };
        let Ok(Object::Reference(parent_id)) = dict.get(b"Parent") else {
            return ancestors;
        };
        if !seen.insert(*parent_id) {
            return Vec::new();
        }
        ancestors.push(*parent_id);
        current = *parent_id;
    }
    Vec::new()
}

// ---------------------------------------------------------------------------
// Sınırlı salt-okunur lopdf `/DV`, `/Opt` ve `/AP /N` okuması
// ---------------------------------------------------------------------------

fn read_widget_defaults_bounded(
    source: &Path,
    password: Option<&str>,
    target_pages: &[u32],
) -> Result<HashMap<(u32, u32), WidgetDefaults>, DocumentIoFailure> {
    let meta = std::fs::metadata(source)
        .map_err(|error| DocumentIoFailure::preflight(format!("PDF boyutu okunamadı: {error}")))?;
    if meta.len() > MAX_RESET_INPUT_BYTES as u64 {
        return Err(DocumentIoFailure::preflight(format!(
            "PDF boyutu form sıfırlama inceleme sınırını ({} MiB) aşıyor",
            MAX_RESET_INPUT_BYTES / (1024 * 1024)
        )));
    }
    let bytes = std::fs::read(source)
        .map_err(|error| DocumentIoFailure::preflight(format!("PDF okunamadı: {error}")))?;
    let Ok(doc) = crate::lopdf_compat::load_mem_with_options_and_credential(
        &bytes,
        lopdf::LoadOptions::with_max_decompressed_size(MAX_DECOMPRESSED_RESET_STREAM_BYTES),
        password,
    ) else {
        // Bozuk/alışılmadık xref'te lopdf ayrıştıramazsa `/DV` yok sayılarak devam edilir;
        // PDFium kanonik yazma yoludur.
        tracing::warn!(
            operation = OPERATION,
            "lopdf salt-okunur /DV incelemesi yapılamadı; varsayılan değerler boş kabul ediliyor"
        );
        return Ok(HashMap::new());
    };
    let pages = doc.get_pages();
    let mut map = HashMap::new();
    for &page_index in target_pages {
        let Some(page_num) = page_index.checked_add(1) else {
            continue;
        };
        let Some(&page_id) = pages.get(&page_num) else {
            continue;
        };
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Some(annots) = page_dict
            .get(b"Annots")
            .ok()
            .and_then(|obj| resolve_obj(&doc, obj))
            .and_then(|obj| obj.as_array().ok())
        else {
            continue;
        };
        for (idx, entry) in annots.iter().enumerate() {
            let Ok(annot_index) = u32::try_from(idx) else {
                break;
            };
            let widget_id = entry.as_reference().ok();
            let Some(widget_dict) = resolve_obj(&doc, entry).and_then(|obj| obj.as_dict().ok())
            else {
                continue;
            };
            if widget_dict
                .get(b"Subtype")
                .ok()
                .and_then(|obj| resolve_obj(&doc, obj))
                .and_then(|obj| obj.as_name().ok())
                != Some(b"Widget")
            {
                continue;
            }
            let dv = extract_default_value(&doc, widget_id, widget_dict);
            let opt_pairs = extract_opt_pairs(&doc, widget_id, widget_dict);
            let on_state = extract_on_state(&doc, widget_dict);
            map.insert(
                (page_index, annot_index),
                WidgetDefaults {
                    dv,
                    opt_pairs,
                    on_state,
                },
            );
        }
    }
    Ok(map)
}

fn bounded_str(bytes: &[u8]) -> Option<String> {
    let text = decode_pdf_text(bytes);
    (text.chars().count() <= MAX_FORM_TEXT_CHARS).then_some(text)
}

fn extract_default_value(
    doc: &Document,
    widget_id: Option<lopdf::ObjectId>,
    widget_dict: &Dictionary,
) -> DefaultValue {
    let Some(obj) = inherited_key(doc, widget_id, widget_dict, b"DV") else {
        return DefaultValue::None;
    };
    match obj {
        Object::String(bytes, _) => bounded_str(bytes)
            .map(DefaultValue::Text)
            .unwrap_or(DefaultValue::None),
        Object::Name(bytes) => {
            let name = String::from_utf8_lossy(bytes).into_owned();
            if name.chars().count() <= MAX_FORM_TEXT_CHARS {
                DefaultValue::Name(name)
            } else {
                DefaultValue::None
            }
        }
        Object::Array(items) => {
            let mut values = Vec::new();
            for item in items.iter().take(MAX_FORM_OPTIONS_PER_FIELD) {
                let Some(resolved) = resolve_obj(doc, item) else {
                    continue;
                };
                match resolved {
                    Object::String(bytes, _) => {
                        if let Some(text) = bounded_str(bytes) {
                            values.push(text);
                        }
                    }
                    Object::Name(bytes) => {
                        let text = String::from_utf8_lossy(bytes).into_owned();
                        if text.chars().count() <= MAX_FORM_TEXT_CHARS {
                            values.push(text);
                        }
                    }
                    _ => {}
                }
            }
            if values.is_empty() {
                DefaultValue::None
            } else {
                DefaultValue::Array(values)
            }
        }
        _ => DefaultValue::None,
    }
}

fn extract_opt_pairs(
    doc: &Document,
    widget_id: Option<lopdf::ObjectId>,
    widget_dict: &Dictionary,
) -> Vec<(String, String)> {
    let Some(items) =
        inherited_key(doc, widget_id, widget_dict, b"Opt").and_then(|obj| obj.as_array().ok())
    else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for item in items.iter().take(MAX_FORM_OPTIONS_PER_FIELD) {
        let Some(resolved) = resolve_obj(doc, item) else {
            continue;
        };
        match resolved {
            Object::String(bytes, _) => {
                if let Some(text) = bounded_str(bytes) {
                    pairs.push((text.clone(), text));
                }
            }
            Object::Array(pair) => {
                let export = pair
                    .first()
                    .and_then(|o| resolve_obj(doc, o))
                    .and_then(|o| o.as_str().ok())
                    .and_then(bounded_str);
                let label = pair
                    .get(1)
                    .and_then(|o| resolve_obj(doc, o))
                    .and_then(|o| o.as_str().ok())
                    .and_then(bounded_str)
                    .or_else(|| export.clone());
                if let (Some(e), Some(l)) = (export, label) {
                    pairs.push((e, l));
                }
            }
            _ => {}
        }
    }
    pairs
}

fn extract_on_state(doc: &Document, widget_dict: &Dictionary) -> Option<String> {
    let ap = widget_dict
        .get(b"AP")
        .ok()
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_dict().ok())?;
    let normal = ap
        .get(b"N")
        .ok()
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_dict().ok())?;
    for (key, _) in normal.iter() {
        if key != b"Off" {
            return Some(String::from_utf8_lossy(key).into_owned());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Kayıt sonrası PDFium doğrulaması
// ---------------------------------------------------------------------------

fn verify_reset_saved(
    document: &PdfDocument<'_>,
    expected: &[ExpectedResetWidget],
) -> Result<(), DocumentIoFailure> {
    let mut pages: BTreeMap<u32, Vec<super::FormWidgetData>> = BTreeMap::new();
    for item in expected {
        let widgets = match pages.entry(item.page_index) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(
                super::read_page_form_fields(document, item.page_index).map_err(|error| {
                    DocumentIoFailure::invariant(format!("Sıfırlanan form okunamadı: {error:?}"))
                })?,
            ),
        };
        let widget = widgets
            .iter()
            .find(|widget| widget.annot_index == item.annot_index)
            .ok_or_else(|| {
                DocumentIoFailure::invariant(format!(
                    "Sıfırlanan belgede '{}' widget'ı yok",
                    item.field_name
                ))
            })?;
        let matches = match &item.value {
            ExpectedResetValue::Text(text) => {
                widget.kind == FormFieldKind::Text
                    && normalize_newlines(widget.value.as_deref().unwrap_or(""))
                        == normalize_newlines(text)
            }
            ExpectedResetValue::Checkbox(checked) => widget.checked == Some(*checked),
            ExpectedResetValue::RadioChecked => widget.checked == Some(true),
            ExpectedResetValue::RadioUnchecked => widget.checked == Some(false),
            ExpectedResetValue::Choice(selected) => {
                let mut wanted = selected.clone();
                wanted.sort_unstable();
                let actual: Vec<u32> = widget
                    .options
                    .iter()
                    .enumerate()
                    .filter(|(_, option)| option.selected)
                    .map(|(index, _)| index as u32)
                    .collect();
                actual == wanted
            }
            ExpectedResetValue::ComboText(text) => {
                widget.kind == FormFieldKind::ComboBox
                    && normalize_newlines(widget.value.as_deref().unwrap_or(""))
                        == normalize_newlines(text)
            }
        };
        if !matches {
            return Err(DocumentIoFailure::invariant(format!(
                "Sıfırlanan belgede '{}' varsayılan değeri doğrulanamadı (beklenen {:?}, okunan value={:?} checked={:?})",
                item.field_name, item.value, widget.value, widget.checked
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::super::{FORM_XFA_UNSUPPORTED, SESSION_FORM_RESET_NO_FIELDS};
    use super::*;
    use lopdf::dictionary;

    fn read_page(path: &Path, page: u32) -> Vec<super::super::FormWidgetData> {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            super::super::read_page_form_fields(&document, page)
                .map_err(|error| format!("{error:?}"))
        })
        .unwrap()
    }

    fn by_name<'a>(
        widgets: &'a [super::super::FormWidgetData],
        name: &str,
    ) -> Vec<&'a super::super::FormWidgetData> {
        widgets.iter().filter(|w| w.field_name == name).collect()
    }

    #[test]
    fn resets_to_dv_or_empty_respecting_read_only_signature_and_pushbutton() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reset.pdf");
        let mut f = FormFixture::new();
        // Text with /DV
        f.widget(
            dictionary! {
                "FT" => "Tx", "T" => string("greeting"),
                "V" => string("Edited"), "DV" => string("Merhaba"),
            },
            [50.0, 740.0, 260.0, 760.0],
        );
        // Text without /DV (with AFRange_Validate to ensure reset bypasses validate!)
        f.widget(
            dictionary! {
                "FT" => "Tx", "T" => string("age"),
                "V" => string("42"),
                "AA" => scripts(&[("V", "AFRange_Validate(true, 18, true, 99);")]),
            },
            [50.0, 710.0, 150.0, 730.0],
        );
        // Read-only text (must NOT be reset!)
        f.widget(
            dictionary! {
                "FT" => "Tx", "T" => string("locked"),
                "Ff" => 1, "V" => string("KeepMe"), "DV" => string("Ignored"),
            },
            [50.0, 680.0, 260.0, 700.0],
        );
        // Checkbox with /DV /On (currently Off) -> becomes checked
        let ap1 = {
            let mut tmp = FormFixture::new();
            let _ = &mut tmp;
            dictionary! {}
        };
        let _ = ap1;
        f.checkbox("terms", [50.0, 640.0, 66.0, 656.0], "On", "On");
        f.checkbox("optin", [100.0, 640.0, 116.0, 656.0], "On", "Off");
        // Radio group with NoToggleToOff and NO /DV (currently Blue) -> cleared to unchecked!
        f.radio(
            "color",
            &[
                ("Red", [50.0, 600.0, 66.0, 616.0]),
                ("Blue", [100.0, 600.0, 116.0, 616.0]),
            ],
            "Blue",
        );
        // Non-editable ComboBox without /DV (currently DE) -> cleared!
        f.widget(
            dictionary! {
                "FT" => "Ch", "T" => string("country"), "Ff" => 1 << 17,
                "Opt" => vec![
                    Object::Array(vec![string("TR"), string("Türkiye")]),
                    Object::Array(vec![string("DE"), string("Almanya")]),
                ],
                "V" => string("DE"),
            },
            [50.0, 560.0, 220.0, 580.0],
        );
        // ComboBox with /DV matching export value "TR" (currently DE) -> selects index 0
        f.widget(
            dictionary! {
                "FT" => "Ch", "T" => string("home_country"), "Ff" => 1 << 17,
                "Opt" => vec![
                    Object::Array(vec![string("TR"), string("Türkiye")]),
                    Object::Array(vec![string("DE"), string("Almanya")]),
                ],
                "V" => string("DE"),
                "DV" => string("TR"),
            },
            [250.0, 560.0, 420.0, 580.0],
        );
        // Multi-select ListBox with Array /DV ["English", "Japanese"] (currently ["Deutsch"])
        f.widget(
            dictionary! {
                "FT" => "Ch", "T" => string("langs"), "Ff" => 1 << 21,
                "Opt" => vec![string("English"), string("Deutsch"), string("Japanese")],
                "V" => vec![string("Deutsch")],
                "DV" => vec![string("English"), string("Japanese")],
            },
            [50.0, 470.0, 200.0, 540.0],
        );
        // PushButton (must be skipped)
        f.widget(
            dictionary! { "FT" => "Btn", "T" => string("btn"), "Ff" => 1 << 16 },
            [250.0, 500.0, 340.0, 520.0],
        );
        // Signature field (must be skipped & counted)
        f.signature_field(Some(2));
        f.save(&path, true);

        let original_bytes = std::fs::read(&path).unwrap();
        let (_, summary) =
            reset_form_fields_report(path.to_string_lossy().to_string(), vec![], None).unwrap();

        assert_eq!(summary.skipped_read_only_count, 1);
        assert_eq!(summary.skipped_signature_count, 1);
        assert!(summary.reset_count >= 6, "{summary:?}");

        // Signed PDF must be saved incrementally (original bytes preserved as prefix).
        let saved_bytes = std::fs::read(&path).unwrap();
        assert!(
            saved_bytes.starts_with(&original_bytes),
            "signed reset must preserve original signed byte prefix"
        );

        let widgets = read_page(&path, 0);
        assert_eq!(
            by_name(&widgets, "greeting")[0].value.as_deref(),
            Some("Merhaba")
        );
        assert_eq!(
            by_name(&widgets, "age")[0].value.as_deref().unwrap_or(""),
            ""
        );
        assert_eq!(
            by_name(&widgets, "locked")[0].value.as_deref(),
            Some("KeepMe")
        );
        assert_eq!(by_name(&widgets, "terms")[0].checked, Some(false));
        assert_eq!(by_name(&widgets, "optin")[0].checked, Some(false));
        let radios = by_name(&widgets, "color");
        assert_eq!(
            radios.iter().map(|r| r.checked).collect::<Vec<_>>(),
            vec![Some(false), Some(false)]
        );
        let country = by_name(&widgets, "country")[0];
        assert!(country.options.iter().all(|o| !o.selected));
        assert_eq!(country.value.as_deref().unwrap_or(""), "");
        let home = by_name(&widgets, "home_country")[0];
        assert_eq!(
            home.options.iter().map(|o| o.selected).collect::<Vec<_>>(),
            vec![true, false]
        );
        let langs = by_name(&widgets, "langs")[0];
        assert_eq!(
            langs.options.iter().map(|o| o.selected).collect::<Vec<_>>(),
            vec![true, false, true]
        );

        // Second reset when everything is already at default -> SESSION_FORM_RESET_NO_FIELDS, file untouched!
        let before_second = std::fs::read(&path).unwrap();
        let err =
            reset_form_fields_report(path.to_string_lossy().to_string(), vec![], None).unwrap_err();
        assert_eq!(err.code, SESSION_FORM_RESET_NO_FIELDS);
        assert_eq!(std::fs::read(&path).unwrap(), before_second);
    }

    #[test]
    fn reset_recalculates_af_calculated_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calc-reset.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("a"), "V" => string("10"), "DV" => string("2") },
            [50.0, 740.0, 150.0, 760.0],
        );
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("b"), "V" => string("20"), "DV" => string("3") },
            [50.0, 710.0, 150.0, 730.0],
        );
        f.widget(
            dictionary! {
                "FT" => "Tx", "T" => string("sum"), "Ff" => 1, "V" => string("30"),
                "AA" => scripts(&[("C", r#"AFSimple_Calculate("SUM", new Array("a", "b"));"#)]),
            },
            [50.0, 680.0, 150.0, 700.0],
        );
        f.save(&path, true);

        let (_, summary) =
            reset_form_fields_report(path.to_string_lossy().to_string(), vec![], None).unwrap();
        assert_eq!(summary.reset_count, 3);
        let widgets = read_page(&path, 0);
        assert_eq!(by_name(&widgets, "a")[0].value.as_deref(), Some("2"));
        assert_eq!(by_name(&widgets, "b")[0].value.as_deref(), Some("3"));
        assert_eq!(by_name(&widgets, "sum")[0].value.as_deref(), Some("5"));
    }

    #[test]
    fn reset_rejects_xfa_full_and_allows_xfa_foreground() {
        let dir = tempfile::tempdir().unwrap();
        let full_path = dir.path().join("xfa-full.pdf");
        xfa_full_fixture(&full_path);
        let before = std::fs::read(&full_path).unwrap();
        let err = reset_form_fields_report(full_path.to_string_lossy().to_string(), vec![], None)
            .unwrap_err();
        assert_eq!(err.code, FORM_XFA_UNSUPPORTED);
        assert_eq!(std::fs::read(&full_path).unwrap(), before);

        let hybrid_path = dir.path().join("xfa-hybrid.pdf");
        xfa_foreground_fixture(&hybrid_path);
        let (_, summary) =
            reset_form_fields_report(hybrid_path.to_string_lossy().to_string(), vec![], None)
                .unwrap();
        assert_eq!(summary.reset_count, 1);
        let widgets = read_page(&hybrid_path, 0);
        assert_eq!(
            by_name(&widgets, "hybrid_name")[0].value.as_deref(),
            Some("DefaultAda")
        );
    }

    #[test]
    fn reset_selects_radio_default_value_when_dv_present() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("radio-dv.pdf");
        let mut f = FormFixture::new();
        f.radio(
            "choice",
            &[
                ("YesOpt", [50.0, 600.0, 66.0, 616.0]),
                ("NoOpt", [100.0, 600.0, 116.0, 616.0]),
            ],
            "NoOpt",
        );
        f.save(&path, true);
        // Set /DV /YesOpt on the radio parent field.
        let mut doc = Document::load(&path).unwrap();
        let catalog = doc.catalog().unwrap().clone();
        let af_id = catalog.get(b"AcroForm").unwrap().as_reference().unwrap();
        let field_id = doc
            .get_dictionary(af_id)
            .unwrap()
            .get(b"Fields")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        doc.get_dictionary_mut(field_id)
            .unwrap()
            .set("DV", name("YesOpt"));
        doc.save(&path).unwrap();

        let (_, summary) =
            reset_form_fields_report(path.to_string_lossy().to_string(), vec![], None).unwrap();
        assert_eq!(summary.reset_count, 1);
        let widgets = read_page(&path, 0);
        let radios = by_name(&widgets, "choice");
        assert_eq!(
            radios.iter().map(|r| r.checked).collect::<Vec<_>>(),
            vec![Some(true), Some(false)]
        );
    }

    #[test]
    fn reset_request_validation_and_structural_bounds_are_enforced() {
        assert!(validate_request(&[]).is_ok());
        assert!(validate_request(&[0, 2]).is_ok());
        assert!(validate_request(&[1, 1]).is_err());
        let too_many: Vec<u32> = (0..=crate::job_worker::MAX_JOB_PAGES as u32).collect();
        assert!(validate_request(&too_many).is_err());

        // Plain PDF without AcroForm -> SESSION_FORM_RESET_INVALID, untouched.
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.pdf");
        FormFixture::new().save(&plain, false);
        let before = std::fs::read(&plain).unwrap();
        let err = reset_form_fields_report(plain.to_string_lossy().to_string(), vec![], None)
            .unwrap_err();
        assert_eq!(err.code, super::super::SESSION_FORM_RESET_INVALID);
        assert_eq!(std::fs::read(&plain).unwrap(), before);

        // Out-of-range page index -> SESSION_FORM_RESET_INVALID.
        let form = dir.path().join("form.pdf");
        standard_fixture(&form);
        let err = reset_form_fields_report(form.to_string_lossy().to_string(), vec![9], None)
            .unwrap_err();
        assert_eq!(err.code, super::super::SESSION_FORM_RESET_INVALID);

        // Cyclic /Parent reference terminates safely without stack overflow.
        let mut cyclic_doc = Document::with_version("1.7");
        let a = cyclic_doc.new_object_id();
        let b = cyclic_doc.new_object_id();
        cyclic_doc
            .objects
            .insert(a, Object::Dictionary(dictionary! { "Parent" => b }));
        cyclic_doc
            .objects
            .insert(b, Object::Dictionary(dictionary! { "Parent" => a }));
        let dict_a = cyclic_doc.get_dictionary(a).unwrap();
        assert_eq!(
            extract_default_value(&cyclic_doc, Some(a), dict_a),
            DefaultValue::None
        );
        assert!(collect_ancestor_field_ids(&cyclic_doc, a).is_empty());
    }

    #[test]
    fn reset_clears_v_and_i_across_three_level_nested_radio_and_combo_ancestors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested-3-level.pdf");
        let mut f = FormFixture::new();
        f.radio(
            "color",
            &[
                ("Red", [50.0, 600.0, 66.0, 616.0]),
                ("Blue", [100.0, 600.0, 116.0, 616.0]),
            ],
            "Blue",
        );
        f.field_with_kid_widget(
            dictionary! {
                "FT" => "Ch", "T" => string("country"), "Ff" => 1 << 17,
                "Opt" => vec![
                    Object::Array(vec![string("TR"), string("Türkiye")]),
                    Object::Array(vec![string("DE"), string("Almanya")]),
                ],
                "V" => string("DE"),
                "I" => vec![Object::Integer(1)],
            },
            [50.0, 560.0, 220.0, 580.0],
        );
        f.save(&path, true);

        // Wrap both 2-level fields under a 3rd-level root container (`section`) so `/V` and `/I`
        // live on the intermediate parent field dicts rather than on the root ancestor.
        let mut doc = Document::load(&path).unwrap();
        let af_id = doc
            .catalog()
            .unwrap()
            .get(b"AcroForm")
            .unwrap()
            .as_reference()
            .unwrap();
        let top_fields = doc
            .get_dictionary(af_id)
            .unwrap()
            .get(b"Fields")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        let radio_mid_id = top_fields[0].as_reference().unwrap();
        let combo_mid_id = top_fields[1].as_reference().unwrap();
        let root_id = doc.add_object(dictionary! {
            "T" => string("section"),
            "Kids" => vec![Object::Reference(radio_mid_id), Object::Reference(combo_mid_id)],
        });
        doc.get_dictionary_mut(radio_mid_id)
            .unwrap()
            .set("Parent", root_id);
        doc.get_dictionary_mut(combo_mid_id)
            .unwrap()
            .set("Parent", root_id);
        doc.get_dictionary_mut(af_id)
            .unwrap()
            .set("Fields", vec![Object::Reference(root_id)]);
        doc.save(&path).unwrap();

        let (_, summary) =
            reset_form_fields_report(path.to_string_lossy().to_string(), vec![], None).unwrap();
        assert_eq!(summary.reset_count, 2);

        let widgets = read_page(&path, 0);
        let radios = by_name(&widgets, "section.color");
        assert_eq!(
            radios.iter().map(|r| r.checked).collect::<Vec<_>>(),
            vec![Some(false), Some(false)]
        );
        let country = by_name(&widgets, "section.country")[0];
        assert!(country.options.iter().all(|o| !o.selected));
        assert_eq!(country.value.as_deref().unwrap_or(""), "");

        // Confirm `/V` and `/I` were actually removed from the intermediate parent dicts.
        let reloaded = Document::load(&path).unwrap();
        let radio_mid = reloaded.get_dictionary(radio_mid_id).unwrap();
        assert!(
            !radio_mid.has(b"V"),
            "intermediate radio parent still has /V"
        );
        let combo_mid = reloaded.get_dictionary(combo_mid_id).unwrap();
        assert!(
            !combo_mid.has(b"V"),
            "intermediate combo parent still has /V"
        );
        assert!(
            !combo_mid.has(b"I"),
            "intermediate combo parent still has /I"
        );
    }

    #[test]
    fn signed_radio_only_reset_refuses_inconsistent_xref() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("signed-radio-bad-xref.pdf");
        let mut f = FormFixture::new();
        // Only a NoToggleToOff radio group + signature -> `pdfium_mutated == false`,
        // `structural_clears` non-empty.
        f.radio(
            "color",
            &[
                ("Red", [50.0, 600.0, 66.0, 616.0]),
                ("Blue", [100.0, 600.0, 116.0, 616.0]),
            ],
            "Blue",
        );
        f.signature_field(Some(2));
        f.save(&path, true);

        // Shift `startxref` by +7 so PDFium still opens it via recovery while
        // `find_xref_inconsistency` flags the broken xref chain.
        let bytes = std::fs::read(&path).unwrap();
        let keyword = bytes
            .windows(b"startxref".len())
            .rposition(|w| w == b"startxref")
            .unwrap();
        let offset_str = std::str::from_utf8(&bytes[keyword + b"startxref".len()..])
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        let offset: usize = offset_str.parse().unwrap();
        let mut broken = bytes[..keyword].to_vec();
        broken.extend_from_slice(format!("startxref\n{}\n%%EOF\n", offset + 7).as_bytes());
        assert!(incremental_save::find_xref_inconsistency(&broken).is_some());
        std::fs::write(&path, &broken).unwrap();

        let err =
            reset_form_fields_report(path.to_string_lossy().to_string(), vec![], None).unwrap_err();
        assert_eq!(err.code, super::super::SESSION_FORM_RESET_INVALID);
        assert!(
            err.detail.contains("imzaları korumak") && err.detail.contains("xref zinciri"),
            "unexpected detail: {}",
            err.detail
        );
        assert_eq!(std::fs::read(&path).unwrap(), broken);
    }

    #[test]
    fn encrypted_form_reset_including_structural_clears_enforces_fill_forms_and_preserves_encryption(
    ) {
        use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
        use lopdf::{EncryptionState, EncryptionVersion, Permissions};
        use std::sync::Arc;

        #[derive(Clone, Copy)]
        enum Kind {
            Rc4_128,
            Aes128,
            Aes256,
        }

        // Build a form with:
        // - text field with `/DV` ("DefaultName") and current `/V` ("EditedName")
        // - NoToggleToOff radio group (exercises `apply_incremental_structural_clears`!)
        let base_dir = tempfile::tempdir().unwrap();
        let base_path = base_dir.path().join("base-reset.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! {
                "FT" => "Tx",
                "T" => string("customer"),
                "DV" => string("DefaultName"),
                "V" => string("EditedName"),
            },
            [50.0, 700.0, 250.0, 725.0],
        );
        f.radio(
            "color",
            &[
                ("Red", [50.0, 620.0, 66.0, 636.0]),
                ("Blue", [100.0, 620.0, 116.0, 636.0]),
            ],
            "Blue",
        );
        f.save(&base_path, true);
        let base_bytes = std::fs::read(&base_path).unwrap();

        let encrypt = |kind: Kind, owner: &str, user: &str, perms: Permissions| -> (Vec<u8>, i32) {
            let mut doc = Document::load_mem(&base_bytes).unwrap();
            if !doc.trailer.has(b"ID") {
                doc.trailer.set(
                    "ID",
                    Object::Array(vec![
                        Object::string_literal("reset-enc-id"),
                        Object::string_literal("reset-enc-id"),
                    ]),
                );
            }
            let key = [0x82u8; 32];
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
            (Kind::Rc4_128, "fr-rc4-owner", "fr-rc4-user"),
            (Kind::Aes128, "fr-aes128-owner", "fr-aes128-user"),
            (Kind::Aes256, "Sahip-Sıfırla", "Kullanıcı-Sıfırla-çö"),
        ] {
            let dir = tempfile::tempdir().unwrap();

            // 1. Restricted (PRINTABLE only -> FillForms denied): refused with DOCUMENT_SESSION_PERMISSION_DENIED, bytes unchanged.
            let (restricted_bytes, expected_rev) =
                encrypt(kind, owner_pw, user_pw, Permissions::PRINTABLE);
            let restricted_path = dir.path().join("restricted.pdf");
            std::fs::write(&restricted_path, &restricted_bytes).unwrap();
            let err = reset_form_fields_report(
                restricted_path.to_string_lossy().into_owned(),
                vec![],
                Some(user_pw.into()),
            )
            .unwrap_err();
            assert_eq!(err.code, DOCUMENT_SESSION_PERMISSION_DENIED);
            assert!(err.detail.contains("güvenlik izinleri"), "{}", err.detail);
            assert_eq!(std::fs::read(&restricted_path).unwrap(), restricted_bytes);

            // 2. Permitted (FILLABLE only): resets `/DV` text AND structurally clears NoToggleToOff radio,
            //    preserving encryption revision and both passwords.
            let (permitted_bytes, _) = encrypt(kind, owner_pw, user_pw, Permissions::FILLABLE);
            let permitted_path = dir.path().join("permitted.pdf");
            std::fs::write(&permitted_path, &permitted_bytes).unwrap();

            let (_, summary) = reset_form_fields_report(
                permitted_path.to_string_lossy().into_owned(),
                vec![],
                Some(user_pw.into()),
            )
            .unwrap();
            assert_eq!(summary.reset_count, 2);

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
                let customer = by_name(&widgets, "customer")[0];
                assert_eq!(customer.value.as_deref(), Some("DefaultName"));
                let radios = by_name(&widgets, "color");
                assert_eq!(
                    radios.iter().map(|r| r.checked).collect::<Vec<_>>(),
                    vec![Some(false), Some(false)]
                );
                Ok(())
            })
            .unwrap();
        }
    }
}
