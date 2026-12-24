//! AcroForm alanlarının salt-okunur modeli (docs/engineering/form-filling-plan.md, Faz 1).
//!
//! Okuma yalnız worker process'inde, pdfium-render'ın getter'larıyla yapılır. Değer
//! yazan pdfium-render setter'ları kullanılmaz: görünüm akışı üretmezler ve checkbox
//! on-state'ini `/Yes` varsayarlar (bkz. plan, "pdfium-render'ın yüksek seviye form
//! API'si neden kullanılmayacak"). Aynı nedenle checkbox durumu pdfium-render'ın
//! `is_checked` sezgisinden değil, widget'ın `/AS` değerinden türetilir.

pub mod af;
pub mod author;
pub mod detect;
pub mod fill;
pub mod flatten;
pub mod reset;
#[cfg(test)]
pub(crate) mod test_support;

use crate::annotations::{
    rect_data_from_pdf_rect, rgb_to_hex, NormalizedPageRect, PageDisplayTransform,
};
use crate::document_io::{DocumentIoError, DocumentIoFailure, DocumentIoStage};
use lopdf::{Dictionary, Object, ObjectId};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::HashSet;
use std::os::raw::c_int;

/// Dinamik XFA formları (`FormType::XfaFull`) desteklenmiyor; mutasyonlar fail-closed reddedilir.
pub const FORM_XFA_UNSUPPORTED: &str = "FORM_XFA_UNSUPPORTED";
pub const SESSION_FORM_FILL_INVALID: &str = "SESSION_FORM_FILL_INVALID";
pub const SESSION_FORM_RESET_INVALID: &str = "SESSION_FORM_RESET_INVALID";
pub const SESSION_FORM_RESET_NO_FIELDS: &str = "SESSION_FORM_RESET_NO_FIELDS";
pub const SESSION_FORM_FLATTEN_INVALID: &str = "SESSION_FORM_FLATTEN_INVALID";
pub const SESSION_FORM_FLATTEN_NO_FIELDS: &str = "SESSION_FORM_FLATTEN_NO_FIELDS";

pub(crate) const FORMTYPE_ACRO_FORM: c_int = 1;
pub(crate) const FORMTYPE_XFA_FULL: c_int = 2;
pub(crate) const FORMTYPE_XFA_FOREGROUND: c_int = 3;

/// Form mutasyonu hatası: job worker -> `DocumentSessionError` arasında tür güvenli hata kodu taşır.
#[derive(Debug)]
pub(crate) struct FormMutationError {
    pub code: &'static str,
    pub detail: String,
    pub io: Option<Box<DocumentIoError>>,
}

impl FormMutationError {
    pub(crate) fn from_io(
        io: DocumentIoError,
        typed_code: Option<&'static str>,
        preflight_code: &'static str,
    ) -> Self {
        let code = if let Some(code) = typed_code {
            code
        } else if io.stage == DocumentIoStage::Preflight {
            preflight_code
        } else {
            "SESSION_MUTATION_WORKER_FAILED"
        };
        let detail = if code == "SESSION_MUTATION_WORKER_FAILED" {
            format!("Mutation worker işlemi başarısız: {io}")
        } else {
            io.detail.clone()
        };
        Self {
            code,
            detail,
            io: Some(Box::new(io)),
        }
    }
}

/// Hedef sayfa listesini (`reset` / `flatten`) belgeden bağımsız doğrular; boş liste = tüm sayfalar.
pub fn validate_target_pages(pages: &[u32]) -> Result<(), String> {
    if pages.len() > crate::job_worker::MAX_JOB_PAGES {
        return Err(format!(
            "Sayfa listesi {} sınırını aşıyor",
            crate::job_worker::MAX_JOB_PAGES
        ));
    }
    let mut seen = HashSet::with_capacity(pages.len());
    for &page in pages {
        if !seen.insert(page) {
            return Err(format!(
                "Sayfa {} listede birden fazla kez yer alıyor",
                page + 1
            ));
        }
    }
    Ok(())
}

/// PDFium `FPDF_GetFormType` sonucunu mutasyon preflight'ı için denetler:
/// - `FORMTYPE_ACRO_FORM` ve `FORMTYPE_XFA_FOREGROUND` (hibrit AcroForm katmanı) kabul edilir.
/// - `FORMTYPE_XFA_FULL` `FORM_XFA_UNSUPPORTED` koduyla fail-closed reddedilir.
/// - Diğerleri (`FORMTYPE_NONE` vb.) `invalid_code` ile reddedilir.
pub(crate) fn check_form_type_for_mutation(
    form_type: c_int,
    invalid_code: &'static str,
    error_code: &Cell<Option<&'static str>>,
) -> Result<(), DocumentIoFailure> {
    match form_type {
        FORMTYPE_ACRO_FORM | FORMTYPE_XFA_FOREGROUND => Ok(()),
        FORMTYPE_XFA_FULL => {
            error_code.set(Some(FORM_XFA_UNSUPPORTED));
            Err(DocumentIoFailure::preflight(
                "Dinamik XFA formları desteklenmiyor; belge salt-okunur olarak görüntülenebilir.",
            ))
        }
        _ => {
            error_code.set(Some(invalid_code));
            Err(DocumentIoFailure::preflight(
                "Belge etkileşimli AcroForm içermiyor",
            ))
        }
    }
}

/// Bir sayfada döndürülecek en fazla widget sayısı.
pub const MAX_FORM_WIDGETS_PER_PAGE: usize = 2_000;
/// Bir alan değerinin veya seçenek etiketinin en fazla karakter sayısı.
pub const MAX_FORM_TEXT_CHARS: usize = 32_768;
/// Bir combo/list alanındaki en fazla seçenek sayısı.
pub const MAX_FORM_OPTIONS_PER_FIELD: usize = 4_096;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormType {
    None,
    AcroForm,
    XfaFull,
    XfaForeground,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct FormInfo {
    pub form_type: FormType,
    /// Belgedeki dijital imza sayısı. Form kaydı artımlıdır ve imzalı baytları korur, ama
    /// imzalı belge imzadan sonra değiştirilmiş görünür; frontend ilk yazmadan önce uyarır.
    pub signature_count: u32,
    /// Bir imza DocMDP P=1 ile her değişikliği yasaklıyor: form yazımı sertifikayı bozar.
    pub signatures_forbid_changes: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormFieldKind {
    Text,
    Checkbox,
    RadioButton,
    ComboBox,
    ListBox,
    PushButton,
    Signature,
    Unknown,
}

/// Bir sayfanın `/Tabs` sekme sırası (ISO 32000-2 Tablo 31).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageTabOrder {
    R,
    C,
    S,
    A,
    W,
}

impl PageTabOrder {
    pub fn pdf_name(self) -> &'static str {
        match self {
            Self::R => "R",
            Self::C => "C",
            Self::S => "S",
            Self::A => "A",
            Self::W => "W",
        }
    }

    pub fn from_pdf_name(name: &[u8]) -> Option<Self> {
        match name {
            b"R" => Some(Self::R),
            b"C" => Some(Self::C),
            b"S" => Some(Self::S),
            b"A" => Some(Self::A),
            b"W" => Some(Self::W),
            _ => None,
        }
    }
}

/// Widget kenarlık stili (`/BS /S`).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FormBorderStyle {
    Solid,
    Dashed,
    Beveled,
    Inset,
    Underline,
}

impl FormBorderStyle {
    pub fn pdf_name(self) -> &'static str {
        match self {
            Self::Solid => "S",
            Self::Dashed => "D",
            Self::Beveled => "B",
            Self::Inset => "I",
            Self::Underline => "U",
        }
    }

    pub fn from_pdf_name(name: &[u8]) -> Option<Self> {
        match name {
            b"S" => Some(Self::Solid),
            b"D" => Some(Self::Dashed),
            b"B" => Some(Self::Beveled),
            b"I" => Some(Self::Inset),
            b"U" => Some(Self::Underline),
            _ => None,
        }
    }
}

/// Standart AcroForm yazı tipi ailesi (`/DA` ve `/AcroForm /DR /Font`).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormFontFamily {
    Helv,
    TiRo,
    Cour,
}

impl FormFontFamily {
    pub fn pdf_name(self) -> &'static str {
        match self {
            Self::Helv => "Helv",
            Self::TiRo => "TiRo",
            Self::Cour => "Cour",
        }
    }

    pub fn base_font(self) -> &'static str {
        match self {
            Self::Helv => "Helvetica",
            Self::TiRo => "Times-Roman",
            Self::Cour => "Courier",
        }
    }

    pub fn from_pdf_name(name: &str) -> Option<Self> {
        match name {
            "Helv" | "Helvetica" => Some(Self::Helv),
            "TiRo" | "Times-Roman" | "Times" => Some(Self::TiRo),
            "Cour" | "Courier" => Some(Self::Cour),
            _ => None,
        }
    }
}

/// Bir form widget'ının `/MK`, `/BS` ve `/DA` sözlüklerinden okunan görünüm özellikleri.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
pub struct FormAppearanceData {
    /// `/MK /BC` kenarlık rengi (`#RRGGBB`, büyük harf); yoksa/boşsa `None`.
    pub border_color: Option<String>,
    /// `/MK /BG` zemin rengi (`#RRGGBB`, büyük harf); yoksa/boşsa `None`.
    pub fill_color: Option<String>,
    /// `/BS /W` kenarlık kalınlığı (pt; `0.0` = kenarlık yok).
    pub border_width: Option<f32>,
    /// `/BS /S` kenarlık stili.
    pub border_style: Option<FormBorderStyle>,
    /// `/DA` yazı tipi ailesi.
    pub font_family: Option<FormFontFamily>,
    /// `/DA` yazı boyutu (pt; `0.0` = otomatik).
    pub font_size: Option<f32>,
    /// `/DA` metin rengi (`#RRGGBB`, büyük harf).
    pub text_color: Option<String>,
}

impl FormAppearanceData {
    fn is_empty(&self) -> bool {
        self.border_color.is_none()
            && self.fill_color.is_none()
            && self.border_width.is_none()
            && self.border_style.is_none()
            && self.font_family.is_none()
            && self.font_size.is_none()
            && self.text_color.is_none()
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct FormFieldOption {
    pub label: String,
    pub selected: bool,
}

/// Bir sayfadaki tek bir form widget'ı. Aynı ada sahip birden fazla widget aynı alanın
/// görünümleridir (ör. radio grubunun düğmeleri).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FormWidgetData {
    /// Sayfanın `/Annots` dizisindeki indeks. Yazma isteği alan adıyla birlikte doğrular.
    pub annot_index: u32,
    /// Tam nitelikli alan adı (`parent.child`).
    pub field_name: String,
    pub kind: FormFieldKind,
    pub read_only: bool,
    pub required: bool,
    /// Metin, combo ve list için alanın değeri; checkbox ve radio için grubun değeri.
    pub value: Option<String>,
    /// Checkbox ve radio: bu widget seçili mi.
    pub checked: Option<bool>,
    /// Combo ve list seçenekleri, belgedeki sırayla.
    pub options: Vec<FormFieldOption>,
    pub multiline: bool,
    pub password: bool,
    // Comb, DoNotScroll, RichText, FileSelect ve Sort bilinçli olarak yok: pdfium-render
    // 0.8.37 bu bayrakları ISO 32000 Tablo 228/230'daki bitlerin bir üstünden okuyor
    // (ör. Comb için `1 << 25`) ve ham `/Ff` public değil. Faz 3'ün ham yazma yolu
    // `FPDFAnnot_GetFormFieldFlags` ile doğru bayrakları okur.
    pub multi_select: bool,
    /// Combo: serbest metin girişine izin veriyor mu.
    pub editable: bool,
    /// Hidden veya NoView bayrağı: görüntülenmez, etkileşim almaz.
    pub hidden: bool,
    /// Widget `/Rect`'inin görüntü uzayındaki karşılığı; bounds okunamazsa `None`.
    pub normalized_rect: Option<NormalizedPageRect>,
    /// `/TU` araç ipucu (kalıtımlı).
    #[serde(default)]
    pub tooltip: Option<String>,
    /// `/MaxLen` en fazla karakter sayısı (kalıtımlı).
    #[serde(default)]
    pub max_len: Option<u32>,
    /// `/MK /CA` düğme normal başlığı.
    #[serde(default)]
    pub caption: Option<String>,
    /// `/AA /F` içindeki `AFDate_FormatEx` / `AFDate_Format` tarih biçimi (kalıtımlı).
    #[serde(default)]
    pub date_format: Option<String>,
    /// `/MK /R` widget döndürmesi (`0 | 90 | 180 | 270`).
    #[serde(default)]
    pub rotation: u16,
    /// `/MK`, `/BS` ve `/DA` görünüm özeti (worker `lopdf` zenginleştirmesi; yoksa `None`).
    #[serde(default)]
    pub appearance: Option<FormAppearanceData>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FormReadError {
    /// PDFium sayfayı veya alanı okuyamadı.
    Pdfium(String),
    /// Sayfa, IPC sınırları içinde döndürülemeyecek kadar büyük form verisi taşıyor.
    LimitExceeded(String),
}

pub(crate) fn read_form_info(document: &PdfDocument<'_>) -> FormInfo {
    let form_type = match document.form().map(|form| form.form_type()) {
        None | Some(PdfFormType::None) => FormType::None,
        Some(PdfFormType::Acrobat) => FormType::AcroForm,
        Some(PdfFormType::XfaFull) => FormType::XfaFull,
        Some(PdfFormType::XfaForeground) => FormType::XfaForeground,
    };
    let signatures = document.signatures();
    let mut signature_count = 0u32;
    let mut signatures_forbid_changes = false;
    for signature in signatures.iter() {
        // PDFium's FPDF_GetSignatureCount counts unsigned /FT /Sig placeholder fields
        // (which have no /V, so bytes/signing_date/reason are all empty/None). Only signed
        // signature fields should count toward FormInfo.signature_count.
        if signature.bytes().is_empty()
            && signature.signing_date().is_none()
            && signature.reason().is_none()
        {
            continue;
        }
        signature_count = signature_count.saturating_add(1);
        if matches!(
            signature.modification_detection_permission(),
            Ok(PdfSignatureModificationDetectionPermission::Mdp1)
        ) {
            signatures_forbid_changes = true;
        }
    }
    FormInfo {
        form_type,
        signature_count,
        signatures_forbid_changes,
    }
}

pub(crate) fn read_page_form_fields(
    document: &PdfDocument<'_>,
    page_index: u32,
) -> Result<Vec<FormWidgetData>, FormReadError> {
    let Some(form) = document.form() else {
        return Ok(Vec::new());
    };
    if form.form_type() == PdfFormType::XfaFull {
        return Ok(Vec::new());
    }
    let page_index = u16::try_from(page_index)
        .map_err(|_| FormReadError::Pdfium("Sayfa indeksi PDFium sınırını aşıyor".to_string()))?;
    let page = document
        .pages()
        .get(page_index)
        .map_err(|error| FormReadError::Pdfium(format!("Sayfa bulunamadı: {error:?}")))?;
    let display = PageDisplayTransform::for_page(&page).map_err(FormReadError::Pdfium)?;

    // PDFium adopts widgets that only the page's `/Annots` reaches (not the form's
    // `/Fields`) when it builds the page's form view: `CPDF_InteractiveForm::FixPageFields`
    // runs in the `CPDFSDK_PageView` constructor. pdfium-render creates that view only
    // through `FPDF_FFLDraw`, so a 1×1 render with form data runs it before the widgets are
    // read. Without it such widgets have no form field type and are skipped.
    page.render_with_config(
        &PdfRenderConfig::new()
            .set_fixed_size(1, 1)
            .render_form_data(true),
    )
    .map_err(|error| FormReadError::Pdfium(format!("Sayfa form görünümü kurulamadı: {error}")))?;

    let annotations = page.annotations();
    let mut widgets = Vec::new();
    for index in 0..annotations.len() {
        let Ok(annotation) = annotations.get(index) else {
            continue;
        };
        let Some(field) = annotation.as_form_field() else {
            continue;
        };
        if widgets.len() == MAX_FORM_WIDGETS_PER_PAGE {
            return Err(FormReadError::LimitExceeded(format!(
                "Sayfada {MAX_FORM_WIDGETS_PER_PAGE}'den fazla form widget'ı var"
            )));
        }
        let normalized_rect = annotation
            .bounds()
            .ok()
            .map(|bounds| display.user_to_normalized_rect(&rect_data_from_pdf_rect(&bounds)));
        let hidden = annotation.is_hidden() || annotation.is_printable_but_not_viewable();
        let annot_index = u32::try_from(index).map_err(|_| {
            FormReadError::LimitExceeded("Annotation indeksi u32 sınırını aşıyor".to_string())
        })?;
        widgets.push(widget_data(annot_index, field, hidden, normalized_rect)?);
    }
    Ok(widgets)
}

fn widget_data(
    annot_index: u32,
    field: &PdfFormField<'_>,
    hidden: bool,
    normalized_rect: Option<NormalizedPageRect>,
) -> Result<FormWidgetData, FormReadError> {
    let mut widget = FormWidgetData {
        annot_index,
        field_name: bounded(field.name().unwrap_or_default())?,
        kind: FormFieldKind::Unknown,
        read_only: field.is_read_only(),
        required: field.is_required(),
        value: None,
        checked: None,
        options: Vec::new(),
        multiline: false,
        password: false,
        multi_select: false,
        editable: false,
        hidden,
        normalized_rect,
        tooltip: None,
        max_len: None,
        caption: None,
        date_format: None,
        rotation: 0,
        appearance: None,
    };
    match field {
        PdfFormField::Text(text) => {
            widget.kind = FormFieldKind::Text;
            widget.value = text.value().map(bounded).transpose()?;
            widget.multiline = text.is_multiline();
            widget.password = text.is_password();
        }
        PdfFormField::Checkbox(checkbox) => {
            widget.kind = FormFieldKind::Checkbox;
            widget.value = checkbox.group_value().map(bounded).transpose()?;
            widget.checked = Some(match field.appearance_stream() {
                Some(state) => is_on_state(&state),
                None => checkbox.is_checked().unwrap_or(false),
            });
        }
        PdfFormField::RadioButton(radio) => {
            widget.kind = FormFieldKind::RadioButton;
            widget.value = radio.group_value().map(bounded).transpose()?;
            // pdfium-render 0.8.37'nin `is_checked()` işlevi `group_value() == appearance_stream()`
            // karşılaştırmasında her ikisi de `"Off"` olduğunda yanlışlıkla `true` döndürür;
            // bu nedenle `/AS` mevcutsa Checkbox ile aynı `is_on_state` kuralı kullanılır.
            widget.checked = Some(match field.appearance_stream() {
                Some(state) => is_on_state(&state),
                None => radio.is_checked().unwrap_or(false),
            });
        }
        PdfFormField::ComboBox(combo) => {
            widget.kind = FormFieldKind::ComboBox;
            widget.value = combo.value().map(bounded).transpose()?;
            widget.options = options(combo.options())?;
            widget.multi_select = combo.is_multiselect();
            widget.editable = combo.has_editable_text_box();
        }
        PdfFormField::ListBox(list) => {
            widget.kind = FormFieldKind::ListBox;
            widget.value = list.value().map(bounded).transpose()?;
            widget.options = options(list.options())?;
            widget.multi_select = list.is_multiselect();
        }
        PdfFormField::PushButton(_) => widget.kind = FormFieldKind::PushButton,
        PdfFormField::Signature(_) => widget.kind = FormFieldKind::Signature,
        PdfFormField::Unknown(_) => {}
    }
    Ok(widget)
}

/// `/AS` değeri bir on-state mi: tanımlı ve `Off` dışında bir ad.
fn is_on_state(state: &str) -> bool {
    let name = state.trim_start_matches('/');
    !name.is_empty() && name != "Off"
}

fn options(options: &PdfFormFieldOptions<'_>) -> Result<Vec<FormFieldOption>, FormReadError> {
    if options.len() > MAX_FORM_OPTIONS_PER_FIELD {
        return Err(FormReadError::LimitExceeded(format!(
            "Form alanında {MAX_FORM_OPTIONS_PER_FIELD}'ten fazla seçenek var"
        )));
    }
    options
        .iter()
        .map(|option| {
            Ok(FormFieldOption {
                label: bounded(option.label().cloned().unwrap_or_default())?,
                selected: option.is_set(),
            })
        })
        .collect()
}

fn bounded(text: String) -> Result<String, FormReadError> {
    if text.chars().count() > MAX_FORM_TEXT_CHARS {
        return Err(FormReadError::LimitExceeded(format!(
            "Form alanı metni {MAX_FORM_TEXT_CHARS} karakter sınırını aşıyor"
        )));
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// Worker-side structural readback (/MK, /BS, /DA, /TU, /MaxLen, /AA /F, /Tabs)
// ---------------------------------------------------------------------------

pub(crate) const MAX_STRUCTURAL_DEPTH: usize = 64;
const MAX_JS_STREAM_BYTES: usize = 64 * 1024;

/// `#RRGGBB` hex rengini `[0.0..=1.0; 3]` RGB bileşenlerine çevirir.
pub(crate) fn parse_hex_color(hex: &str) -> Option<[f32; 3]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 7 || bytes[0] != b'#' || !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let r = u8::from_str_radix(&hex[1..3], 16).ok()?;
    let g = u8::from_str_radix(&hex[3..5], 16).ok()?;
    let b = u8::from_str_radix(&hex[5..7], 16).ok()?;
    Some([
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    ])
}

/// `[0.0..=1.0; 3]` RGB bileşenlerini büyük harf `#RRGGBB` biçimine çevirir.
pub(crate) fn rgb_unit_to_hex(rgb: [f32; 3]) -> Option<String> {
    if !rgb.iter().all(|v| v.is_finite()) {
        return None;
    }
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(rgb_to_hex(to_u8(rgb[0]), to_u8(rgb[1]), to_u8(rgb[2])))
}

/// PDF renk bileşen dizisini (1 Gray, 3 RGB, 4 CMYK) `#RRGGBB`'ye çevirir.
pub(crate) fn pdf_color_array_to_rgb(values: &[f32]) -> Option<[f32; 3]> {
    if !values.iter().all(|v| v.is_finite()) {
        return None;
    }
    match values {
        [g] => {
            let g = g.clamp(0.0, 1.0);
            Some([g, g, g])
        }
        [r, g, b] => Some([r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0)]),
        [c, m, y, k] => {
            let (c, m, y, k) = (
                c.clamp(0.0, 1.0),
                m.clamp(0.0, 1.0),
                y.clamp(0.0, 1.0),
                k.clamp(0.0, 1.0),
            );
            Some([
                (1.0 - c) * (1.0 - k),
                (1.0 - m) * (1.0 - k),
                (1.0 - y) * (1.0 - k),
            ])
        }
        _ => None,
    }
}

/// Ayrıştırılmış `/DA` (Default Appearance) dizesi.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ParsedDa {
    pub font_family: Option<FormFontFamily>,
    pub font_size: Option<f32>,
    pub text_color: Option<[f32; 3]>,
}

/// `/DA` dizesinden yazı tipi (`/Helv 12 Tf`) ve metin rengini (`g` / `rg` / `k`) çıkarır.
pub(crate) fn parse_da_string(da: &str) -> ParsedDa {
    let mut parsed = ParsedDa::default();
    let tokens: Vec<&str> = da.split_whitespace().collect();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            "Tf" if i >= 2 => {
                if let Some(font_name) = tokens[i - 2].strip_prefix('/') {
                    if let Some(family) = FormFontFamily::from_pdf_name(font_name) {
                        parsed.font_family = Some(family);
                    }
                }
                if let Ok(size) = tokens[i - 1].parse::<f32>() {
                    if size.is_finite() && size >= 0.0 {
                        parsed.font_size = Some(size);
                    }
                }
            }
            "g" | "G" if i >= 1 => {
                if let Ok(g) = tokens[i - 1].parse::<f32>() {
                    if let Some(rgb) = pdf_color_array_to_rgb(&[g]) {
                        parsed.text_color = Some(rgb);
                    }
                }
            }
            "rg" | "RG" if i >= 3 => {
                if let (Ok(r), Ok(g), Ok(b)) = (
                    tokens[i - 3].parse::<f32>(),
                    tokens[i - 2].parse::<f32>(),
                    tokens[i - 1].parse::<f32>(),
                ) {
                    if let Some(rgb) = pdf_color_array_to_rgb(&[r, g, b]) {
                        parsed.text_color = Some(rgb);
                    }
                }
            }
            "k" | "K" if i >= 4 => {
                if let (Ok(c), Ok(m), Ok(y), Ok(k)) = (
                    tokens[i - 4].parse::<f32>(),
                    tokens[i - 3].parse::<f32>(),
                    tokens[i - 2].parse::<f32>(),
                    tokens[i - 1].parse::<f32>(),
                ) {
                    if let Some(rgb) = pdf_color_array_to_rgb(&[c, m, y, k]) {
                        parsed.text_color = Some(rgb);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    parsed
}

/// `/DA` dizesi üretir (`/<Font> <size> Tf <r> <g> <b> rg` veya siyah için `0 g`).
pub(crate) fn format_da_string(family: FormFontFamily, size: f32, rgb: [f32; 3]) -> String {
    let fmt_num = |value: f32| {
        let rounded = (value * 10_000.0).round() / 10_000.0;
        let text = format!("{rounded:.4}");
        let trimmed = text.trim_end_matches('0').trim_end_matches('.');
        if trimmed.is_empty() || trimmed == "-0" {
            "0".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let size_str = fmt_num(size.max(0.0));
    let color_str = if (rgb[0] - rgb[1]).abs() < 1e-4 && (rgb[1] - rgb[2]).abs() < 1e-4 {
        format!("{} g", fmt_num(rgb[0].clamp(0.0, 1.0)))
    } else {
        format!(
            "{} {} {} rg",
            fmt_num(rgb[0].clamp(0.0, 1.0)),
            fmt_num(rgb[1].clamp(0.0, 1.0)),
            fmt_num(rgb[2].clamp(0.0, 1.0)),
        )
    };
    format!("/{} {} Tf {}", family.pdf_name(), size_str, color_str)
}

/// PDF text string çözümü: UTF-16BE (BOM) ya da PDFDocEncoding (Latin-1 yaklaşık).
pub(crate) fn decode_pdf_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks(2)
            .map(|pair| u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

pub(crate) fn normalize_rotation(degrees: i64) -> u16 {
    match degrees.rem_euclid(360) {
        90 => 90,
        180 => 180,
        270 => 270,
        _ => 0,
    }
}

pub(crate) fn resolve_obj<'a>(doc: &'a lopdf::Document, mut obj: &'a Object) -> Option<&'a Object> {
    let mut seen = HashSet::new();
    for _ in 0..MAX_STRUCTURAL_DEPTH {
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

fn obj_as_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Real(v) if v.is_finite() => Some(*v),
        Object::Integer(v) => Some(*v as f32),
        _ => None,
    }
}

fn color_array_from_dict(doc: &lopdf::Document, dict: &Dictionary, key: &[u8]) -> Option<String> {
    let arr = resolve_obj(doc, dict.get(key).ok()?)?.as_array().ok()?;
    if arr.is_empty() {
        return None;
    }
    let mut values = Vec::with_capacity(arr.len());
    for entry in arr {
        let resolved = resolve_obj(doc, entry)?;
        values.push(obj_as_f32(resolved)?);
    }
    let rgb = pdf_color_array_to_rgb(&values)?;
    rgb_unit_to_hex(rgb)
}

pub(crate) fn inherited_key<'a>(
    doc: &'a lopdf::Document,
    start_id: Option<ObjectId>,
    start_dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Object> {
    let mut seen = HashSet::new();
    if let Some(id) = start_id {
        seen.insert(id);
    }
    let mut current = start_dict;
    for _ in 0..MAX_STRUCTURAL_DEPTH {
        if let Ok(value) = current.get(key) {
            return resolve_obj(doc, value);
        }
        let Ok(Object::Reference(parent_id)) = current.get(b"Parent") else {
            return None;
        };
        if !seen.insert(*parent_id) {
            return None;
        }
        current = doc.get_object(*parent_id).ok()?.as_dict().ok()?;
    }
    None
}

fn decode_js_object(doc: &lopdf::Document, obj: &Object) -> Option<String> {
    match resolve_obj(doc, obj)? {
        Object::String(bytes, _) => {
            if bytes.len() > MAX_JS_STREAM_BYTES {
                return None;
            }
            Some(decode_pdf_text(bytes))
        }
        Object::Stream(stream) => {
            if stream.content.len() > MAX_JS_STREAM_BYTES {
                return None;
            }
            let bytes = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            if bytes.len() > MAX_JS_STREAM_BYTES {
                return None;
            }
            Some(decode_pdf_text(&bytes))
        }
        _ => None,
    }
}

fn extract_date_format(
    doc: &lopdf::Document,
    widget_id: Option<ObjectId>,
    widget_dict: &Dictionary,
) -> Option<String> {
    let aa = inherited_key(doc, widget_id, widget_dict, b"AA")?
        .as_dict()
        .ok()?;
    let format_action = resolve_obj(doc, aa.get(b"F").ok()?)?.as_dict().ok()?;
    let action_type = resolve_obj(doc, format_action.get(b"S").ok()?)?
        .as_name()
        .ok()?;
    if action_type != b"JavaScript" {
        return None;
    }
    let js = decode_js_object(doc, format_action.get(b"JS").ok()?)?;
    match af::parse_format(&js) {
        Some(af::Format::Date(fmt)) if !fmt.is_empty() && fmt.chars().count() <= 64 => Some(fmt),
        _ => None,
    }
}

fn bounded_text(bytes: &[u8]) -> Option<String> {
    let text = decode_pdf_text(bytes);
    if text.chars().count() > MAX_FORM_TEXT_CHARS {
        return None;
    }
    Some(text)
}

/// İzole worker'daki `lopdf::Document`'ten bir sayfanın `/Tabs` değerini okur.
pub(crate) fn read_page_tab_order(doc: &lopdf::Document, page_index: u32) -> Option<PageTabOrder> {
    let page_num = page_index.checked_add(1)?;
    let page_id = *doc.get_pages().get(&page_num)?;
    let page_dict = doc.get_dictionary(page_id).ok()?;
    let tabs = resolve_obj(doc, page_dict.get(b"Tabs").ok()?)?;
    PageTabOrder::from_pdf_name(tabs.as_name().ok()?)
}

/// PDFium'dan okunan `FormWidgetData` listesini, izole worker'daki `lopdf::Document`'ten
/// PDFium C API'sinin açmadığı yapısal alanlarla (`/MK`, `/BS`, `/DA`, `/TU`, `/MaxLen`,
/// `/AA /F`) zenginleştirir. PDFium kanonik otorite olarak kalır; bu işlev asla widget eklemez
/// veya silmez ve bozuk/eksik nesnelerde zarif biçimde `None` bırakır.
pub(crate) fn enrich_page_form_fields(
    doc: &lopdf::Document,
    page_index: u32,
    widgets: &mut [FormWidgetData],
) {
    if widgets.is_empty() {
        return;
    }
    let Some(page_num) = page_index.checked_add(1) else {
        return;
    };
    let Some(&page_id) = doc.get_pages().get(&page_num) else {
        return;
    };
    let Ok(page_dict) = doc.get_dictionary(page_id) else {
        return;
    };
    let Some(annots) = page_dict
        .get(b"Annots")
        .ok()
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_array().ok())
    else {
        return;
    };

    let acroform_da = doc
        .catalog()
        .ok()
        .and_then(|catalog| catalog.get(b"AcroForm").ok())
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_dict().ok())
        .and_then(|af| af.get(b"DA").ok())
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_str().ok())
        .map(decode_pdf_text);

    for widget in widgets.iter_mut() {
        let Some(annot_entry) = annots.get(widget.annot_index as usize) else {
            continue;
        };
        let widget_id = annot_entry.as_reference().ok();
        let Some(widget_dict) = resolve_obj(doc, annot_entry).and_then(|obj| obj.as_dict().ok())
        else {
            continue;
        };

        // /TU (tooltip, inherited)
        widget.tooltip = inherited_key(doc, widget_id, widget_dict, b"TU")
            .and_then(|obj| obj.as_str().ok())
            .and_then(bounded_text);

        // /MaxLen (inherited)
        widget.max_len = inherited_key(doc, widget_id, widget_dict, b"MaxLen")
            .and_then(|obj| obj.as_i64().ok())
            .and_then(|value| u32::try_from(value).ok())
            .filter(|&value| value > 0);

        // /AA /F -> AFDate_FormatEx / AFDate_Format (inherited)
        widget.date_format = extract_date_format(doc, widget_id, widget_dict);

        // /MK (widget-level): /BC, /BG, /CA, /R
        let mk_dict = widget_dict
            .get(b"MK")
            .ok()
            .and_then(|obj| resolve_obj(doc, obj))
            .and_then(|obj| obj.as_dict().ok());

        let mut appearance = FormAppearanceData::default();
        if let Some(mk) = mk_dict {
            if let Ok(r_obj) = mk.get(b"R") {
                if let Some(deg) = resolve_obj(doc, r_obj).and_then(|obj| obj.as_i64().ok()) {
                    widget.rotation = normalize_rotation(deg);
                }
            }
            if widget.kind == FormFieldKind::PushButton {
                widget.caption = mk
                    .get(b"CA")
                    .ok()
                    .and_then(|obj| resolve_obj(doc, obj))
                    .and_then(|obj| obj.as_str().ok())
                    .and_then(bounded_text);
            }
            appearance.border_color = color_array_from_dict(doc, mk, b"BC");
            appearance.fill_color = color_array_from_dict(doc, mk, b"BG");
        }

        // /BS (widget-level): /W, /S
        if let Some(bs) = widget_dict
            .get(b"BS")
            .ok()
            .and_then(|obj| resolve_obj(doc, obj))
            .and_then(|obj| obj.as_dict().ok())
        {
            appearance.border_width = bs
                .get(b"W")
                .ok()
                .and_then(|obj| resolve_obj(doc, obj))
                .and_then(obj_as_f32)
                .filter(|&w| w >= 0.0);
            appearance.border_style = bs
                .get(b"S")
                .ok()
                .and_then(|obj| resolve_obj(doc, obj))
                .and_then(|obj| obj.as_name().ok())
                .and_then(FormBorderStyle::from_pdf_name);
        } else if let Some(border) = widget_dict
            .get(b"Border")
            .ok()
            .and_then(|obj| resolve_obj(doc, obj))
            .and_then(|obj| obj.as_array().ok())
        {
            if let Some(w) = border
                .get(2)
                .and_then(|obj| resolve_obj(doc, obj))
                .and_then(obj_as_f32)
                .filter(|&w| w >= 0.0)
            {
                appearance.border_width = Some(w);
            }
        }

        // /DA (widget -> /Parent -> /AcroForm)
        let da_str = inherited_key(doc, widget_id, widget_dict, b"DA")
            .and_then(|obj| obj.as_str().ok())
            .map(decode_pdf_text)
            .or_else(|| acroform_da.clone());
        if let Some(da) = da_str {
            let parsed = parse_da_string(&da);
            appearance.font_family = parsed.font_family;
            appearance.font_size = parsed.font_size;
            appearance.text_color = parsed.text_color.and_then(rgb_unit_to_hex);
        }

        widget.appearance = (!appearance.is_empty()).then_some(appearance);
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use lopdf::dictionary;
    use std::path::Path;

    fn read(path: &Path) -> (FormInfo, Result<Vec<FormWidgetData>, FormReadError>) {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            Ok((
                read_form_info(&document),
                read_page_form_fields(&document, 0),
            ))
        })
        .unwrap()
    }

    fn by_name<'a>(widgets: &'a [FormWidgetData], field: &str) -> Vec<&'a FormWidgetData> {
        widgets.iter().filter(|w| w.field_name == field).collect()
    }

    #[test]
    fn reads_kinds_values_flags_and_options() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("form.pdf");
        standard_fixture(&path);
        let (info, widgets) = read(&path);
        let widgets = widgets.unwrap();

        assert_eq!(info.form_type, FormType::AcroForm);
        assert_eq!(info.signature_count, 0);
        assert_eq!(widgets.len(), 11);
        assert!(widgets
            .windows(2)
            .all(|w| w[0].annot_index < w[1].annot_index));

        let name = by_name(&widgets, "name")[0];
        assert_eq!(name.kind, FormFieldKind::Text);
        assert_eq!(name.value.as_deref(), Some("Ada"));
        assert!(!name.read_only && !name.multiline && !name.hidden);
        assert!(by_name(&widgets, "notes")[0].multiline);
        assert_eq!(by_name(&widgets, "code")[0].kind, FormFieldKind::Text);
        let locked = by_name(&widgets, "locked")[0];
        assert!(locked.read_only && locked.required);
        assert!(by_name(&widgets, "secret")[0].hidden);

        let radios = by_name(&widgets, "color");
        assert_eq!(radios.len(), 2);
        assert!(radios.iter().all(|w| w.kind == FormFieldKind::RadioButton));
        assert_eq!(
            radios.iter().map(|w| w.checked).collect::<Vec<_>>(),
            vec![Some(false), Some(true)]
        );

        let country = by_name(&widgets, "country")[0];
        assert_eq!(country.kind, FormFieldKind::ComboBox);
        assert!(country.editable && !country.multi_select);
        assert_eq!(country.value.as_deref(), Some("DE"));
        assert_eq!(
            country.options,
            vec![
                FormFieldOption {
                    label: "TR".into(),
                    selected: false
                },
                FormFieldOption {
                    label: "DE".into(),
                    selected: true
                },
            ]
        );

        let langs = by_name(&widgets, "langs")[0];
        assert_eq!(langs.kind, FormFieldKind::ListBox);
        assert!(langs.multi_select);
        assert_eq!(
            langs.options.iter().map(|o| o.selected).collect::<Vec<_>>(),
            vec![true, false, true]
        );
    }

    #[test]
    fn checkbox_state_comes_from_appearance_state_not_yes() {
        // pdfium-render's is_checked() only accepts a "/Yes" appearance state.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("form.pdf");
        standard_fixture(&path);
        let widgets = read(&path).1.unwrap();
        assert_eq!(by_name(&widgets, "agree")[0].checked, Some(true));
        assert_eq!(by_name(&widgets, "newsletter")[0].checked, Some(false));
        assert!(is_on_state("/On") && is_on_state("Yes") && is_on_state("0"));
        assert!(!is_on_state("Off") && !is_on_state("/Off") && !is_on_state(""));
    }

    #[test]
    fn widget_rect_is_normalized_display_space() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("form.pdf");
        standard_fixture(&path);
        let widgets = read(&path).1.unwrap();
        let rect = by_name(&widgets, "name")[0]
            .normalized_rect
            .clone()
            .unwrap();
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3;
        assert!(close(rect.x, 50.0 / 612.0), "{rect:?}");
        assert!(close(rect.y, (792.0 - 720.0) / 792.0), "{rect:?}");
        assert!(close(rect.width, 250.0 / 612.0), "{rect:?}");
        assert!(close(rect.height, 20.0 / 792.0), "{rect:?}");
    }

    #[test]
    fn widgets_outside_acroform_fields_are_read() {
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
        let widgets = read(&path).1.unwrap();
        assert_eq!(
            widgets
                .iter()
                .map(|w| (w.field_name.as_str(), w.value.as_deref()))
                .collect::<Vec<_>>(),
            vec![("listed", Some("a")), ("orphan", Some("b"))]
        );
    }

    #[test]
    fn form_info_reports_signatures_and_doc_mdp_lock() {
        let directory = tempfile::tempdir().unwrap();
        for (doc_mdp, forbid) in [(None, false), (Some(2), false), (Some(1), true)] {
            let path = directory.path().join(format!("signed-{doc_mdp:?}.pdf"));
            let mut f = FormFixture::new();
            f.widget(
                dictionary! { "FT" => "Tx", "T" => string("name") },
                [50.0, 700.0, 300.0, 720.0],
            );
            f.signature_field(doc_mdp);
            f.save(&path, true);
            let (info, _) = read(&path);
            assert_eq!(info.signature_count, 1, "{doc_mdp:?}");
            assert_eq!(info.signatures_forbid_changes, forbid, "{doc_mdp:?}");
        }
    }

    #[test]
    fn document_without_acroform_has_no_fields() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("plain.pdf");
        FormFixture::new().save(&path, false);
        let (info, widgets) = read(&path);
        assert_eq!(info.form_type, FormType::None);
        assert_eq!(widgets.unwrap(), Vec::new());
    }

    #[test]
    fn oversized_value_is_a_limit_error() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("big.pdf");
        let mut f = FormFixture::new();
        let long = "x".repeat(MAX_FORM_TEXT_CHARS + 1);
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("big"), "V" => string(&long) },
            [50.0, 700.0, 300.0, 720.0],
        );
        f.save(&path, true);
        assert!(matches!(
            read(&path).1,
            Err(FormReadError::LimitExceeded(_))
        ));
    }

    #[test]
    fn da_and_color_helpers_round_trip() {
        let rgb = parse_hex_color("#1e40af").unwrap();
        assert_eq!(rgb_unit_to_hex(rgb).as_deref(), Some("#1E40AF"));
        assert!(parse_hex_color("#12345").is_none());
        assert!(parse_hex_color("1E40AF").is_none());
        assert!(parse_hex_color("#GGGGGG").is_none());

        assert_eq!(
            rgb_unit_to_hex(pdf_color_array_to_rgb(&[0.5]).unwrap()).as_deref(),
            Some("#808080")
        );
        assert_eq!(
            rgb_unit_to_hex(pdf_color_array_to_rgb(&[0.0, 1.0, 1.0, 0.0]).unwrap()).as_deref(),
            Some("#FF0000")
        );

        let da = format_da_string(FormFontFamily::TiRo, 14.5, rgb);
        let parsed = parse_da_string(&da);
        assert_eq!(parsed.font_family, Some(FormFontFamily::TiRo));
        assert_eq!(parsed.font_size, Some(14.5));
        assert_eq!(
            parsed.text_color.and_then(rgb_unit_to_hex).as_deref(),
            Some("#1E40AF")
        );

        let auto_da = format_da_string(FormFontFamily::Cour, 0.0, [0.0, 0.0, 0.0]);
        assert_eq!(auto_da, "/Cour 0 Tf 0 g");
        let parsed_auto = parse_da_string(&auto_da);
        assert_eq!(parsed_auto.font_family, Some(FormFontFamily::Cour));
        assert_eq!(parsed_auto.font_size, Some(0.0));
        assert_eq!(
            parsed_auto.text_color.and_then(rgb_unit_to_hex).as_deref(),
            Some("#000000")
        );
    }

    #[test]
    fn enriches_structural_fields_and_reads_page_tab_order() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("enriched.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! {
                "FT" => "Tx",
                "T" => string("birth"),
                "TU" => string("Dogum tarihi"),
                "MaxLen" => 10,
                "DA" => string("/TiRo 11 Tf 0.1 0.2 0.3 rg"),
                "MK" => dictionary! {
                    "BC" => vec![Object::Real(1.0), Object::Real(0.0), Object::Real(0.0)],
                    "BG" => vec![Object::Real(0.95)],
                    "R" => 90,
                },
                "BS" => dictionary! { "W" => Object::Real(2.5), "S" => "D" },
                "AA" => scripts(&[("F", r#"AFDate_FormatEx("dd.mm.yyyy");"#)]),
            },
            [50.0, 700.0, 200.0, 725.0],
        );
        f.widget(
            dictionary! {
                "FT" => "Btn",
                "T" => string("submit"),
                "Ff" => 1 << 16,
                "MK" => dictionary! {
                    "CA" => string("Send"),
                    "R" => -90,
                },
                "BS" => dictionary! { "W" => 1, "S" => "B" },
            },
            [50.0, 650.0, 150.0, 675.0],
        );
        f.save(&path, true);

        let mut lopdf_doc = lopdf::Document::load(&path).unwrap();
        assert_eq!(read_page_tab_order(&lopdf_doc, 0), None);
        let page_id = *lopdf_doc.get_pages().get(&1).unwrap();
        lopdf_doc
            .get_dictionary_mut(page_id)
            .unwrap()
            .set("Tabs", "W");
        assert_eq!(read_page_tab_order(&lopdf_doc, 0), Some(PageTabOrder::W));

        let mut widgets = read(&path).1.unwrap();
        enrich_page_form_fields(&lopdf_doc, 0, &mut widgets);
        let birth = by_name(&widgets, "birth")[0];
        assert_eq!(birth.tooltip.as_deref(), Some("Dogum tarihi"));
        assert_eq!(birth.max_len, Some(10));
        assert_eq!(birth.date_format.as_deref(), Some("dd.mm.yyyy"));
        assert_eq!(birth.rotation, 90);
        assert_eq!(birth.caption, None);
        let app = birth.appearance.as_ref().unwrap();
        assert_eq!(app.border_color.as_deref(), Some("#FF0000"));
        assert_eq!(app.fill_color.as_deref(), Some("#F2F2F2"));
        assert_eq!(app.border_width, Some(2.5));
        assert_eq!(app.border_style, Some(FormBorderStyle::Dashed));
        assert_eq!(app.font_family, Some(FormFontFamily::TiRo));
        assert_eq!(app.font_size, Some(11.0));
        assert_eq!(app.text_color.as_deref(), Some("#1A334D"));

        let submit = by_name(&widgets, "submit")[0];
        assert_eq!(submit.kind, FormFieldKind::PushButton);
        assert_eq!(submit.caption.as_deref(), Some("Send"));
        assert_eq!(submit.rotation, 270);
        assert_eq!(
            submit.appearance.as_ref().unwrap().border_style,
            Some(FormBorderStyle::Beveled)
        );
    }

    #[test]
    fn xfa_full_is_detected_and_suppresses_interactive_widgets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("xfa-full.pdf");
        xfa_full_fixture(&path);
        let (info, widgets) = read(&path);
        assert_eq!(info.form_type, FormType::XfaFull);
        assert_eq!(widgets.unwrap(), Vec::new());
    }

    #[test]
    fn xfa_foreground_is_detected_and_exposes_acroform_layer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("xfa-foreground.pdf");
        xfa_foreground_fixture(&path);
        let (info, widgets) = read(&path);
        assert_eq!(info.form_type, FormType::XfaForeground);
        let widgets = widgets.unwrap();
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].field_name, "hybrid_name");
        assert_eq!(widgets[0].value.as_deref(), Some("Ada"));
    }
}
