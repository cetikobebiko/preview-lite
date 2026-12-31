//! Form alanı oluşturma ve değiştirme (docs/engineering/form-authoring-plan.md, Faz A).
//!
//! PDFium'un public API'si widget oluşturamaz ve `/AcroForm /Fields`'i değiştiremez; bu yüzden
//! yapı `lopdf` ile yazılır. Kullanım AGENTS.md'nin sınırları içindedir: yalnız job worker'da,
//! session snapshot'ının kopyası üzerinde, `atomic_write_pdf` içinde çalışır; şifreli belgeler
//! reddedilir. Yazım artımlıdır (`lopdf::IncrementalDocument`): orijinal baytlar aynen kalır,
//! değişen ve yeni nesneler sona eklenir, böylece imzalı baytlar korunur.
//!
//! PDFium otoritesini korur: normalize görüntü uzayı ↔ PDF user space dönüşümü PDFium'un
//! `PageDisplayTransform`'u ile yapılır, `annot_index` PDFium'un annotation sırasıdır ve kayıttan
//! sonra çıktı PDFium ile yeniden açılıp Faz 1 okuyucusuyla doğrulanır. Değer ve değer görünümü
//! bu modülün işi değildir; onlar `forms::fill`'in PDFium FORM yoludur. Burada üretilen görünüm
//! akışları yalnız sabit kenar/zemin ve checkbox/radio işaretleridir; kullanıcı metni görünüm
//! akışına yazılmaz.

use super::{
    af, decode_pdf_text, format_da_string, normalize_rotation, parse_da_string, parse_hex_color,
    pdf_color_array_to_rgb, read_page_tab_order, FormBorderStyle, FormFieldKind, FormFontFamily,
    FormWidgetData, PageTabOrder, MAX_FORM_OPTIONS_PER_FIELD, MAX_FORM_WIDGETS_PER_PAGE,
};
use crate::annotations::{
    validate_normalized_rect, NormalizedPageRect, PageDisplayTransform, RectData,
};
use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure, DocumentIoStage,
};
use crate::document_structure::StructureWriter;
use crate::pdf_permissions::{check_file_permission, RequiredPermission};
use lopdf::{dictionary, Dictionary, Object, ObjectId, Stream, StringFormat};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Tek istekte en fazla işlem sayısı (çoklu seçim hizalama/taşıma dahil).
pub const MAX_AUTHOR_OPS: usize = 200;
/// Çoğaltma (`Duplicate`) işleminde en fazla hedef sayfa sayısı.
pub const MAX_DUPLICATE_TARGET_PAGES: usize = 500;
/// Tarih biçimi dizesi için en fazla karakter sayısı.
pub const MAX_DATE_FORMAT_CHARS: usize = 64;
/// Alan adı (kısmi ad) ve radio export değeri için karakter sınırı.
pub const MAX_FIELD_NAME_CHARS: usize = 255;
/// İpucu, başlık ve seçenek etiketi için karakter sınırı.
pub const MAX_FIELD_LABEL_CHARS: usize = 1024;
/// `lopdf` tüm dosyayı belleğe alır; bu boyutun üstündeki belgeler reddedilir.
pub const MAX_AUTHOR_INPUT_BYTES: usize = 256 * 1024 * 1024;
/// Alan ağacı yürüyüşünde en fazla düğüm ve derinlik.
const MAX_FIELD_NODES: usize = 100_000;
const MAX_FIELD_DEPTH: usize = 64;

const OPERATION: &str = "author_form_fields";

// ISO 32000-2 Tablo 226, 228, 229, 231 (bit n → 1 << (n - 1)).
const FF_READ_ONLY: i64 = 1;
const FF_REQUIRED: i64 = 1 << 1;
const FF_MULTILINE: i64 = 1 << 12;
const FF_NO_TOGGLE_TO_OFF: i64 = 1 << 14;
const FF_RADIO: i64 = 1 << 15;
const FF_PUSHBUTTON: i64 = 1 << 16;
const FF_COMBO: i64 = 1 << 17;
const FF_EDIT: i64 = 1 << 18;
const FF_MULTI_SELECT: i64 = 1 << 21;
const FF_COMB: i64 = 1 << 24;
/// Annotation flag Print.
const ANNOT_PRINT: i64 = 4;

const BORDER_GRAY: f32 = 0.5;
const BUTTON_BG_GRAY: f32 = 0.9;

/// Algılanan ve tek istekte eklenen alanlar için üst sınır.
pub const MAX_DETECTED_FIELDS: usize = 2_000;

/// Yeni widget'ın görünüşü.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct FieldStyle {
    /// Sayfa çizgiyi ya da kutuyu zaten çiziyor: alanın kendi kenarı ve zemini yok. Opak bir
    /// zemin basılı formu (ör. comb hücrelerinin ayraçlarını) örterdi.
    bare: bool,
    /// Metin alanı: comb bayrağı ve bu kadar karakter.
    comb: Option<u32>,
    /// Sayfanın etkin `/Rotate` değeri (`0 | 90 | 180 | 270`); sıfır değilse `/MK /R` yazılır.
    rotation: u16,
}

/// Bir widget'ın görünüm akışı (`/AP /N`) ve `/DA` üretimi için çözümlenmiş değerler.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ResolvedAppearance {
    border_color: Option<[f32; 3]>,
    fill_color: Option<[f32; 3]>,
    border_width: f32,
    border_style: FormBorderStyle,
    font_family: FormFontFamily,
    font_size: f32,
    text_color: [f32; 3],
    rotation: u16,
}

impl ResolvedAppearance {
    fn default_box(rotation: u16) -> Self {
        Self {
            border_color: Some([BORDER_GRAY, BORDER_GRAY, BORDER_GRAY]),
            fill_color: Some([1.0, 1.0, 1.0]),
            border_width: 1.0,
            border_style: FormBorderStyle::Solid,
            font_family: FormFontFamily::Helv,
            font_size: 12.0,
            text_color: [0.0, 0.0, 0.0],
            rotation,
        }
    }

    fn default_push_button(rotation: u16) -> Self {
        Self {
            fill_color: Some([BUTTON_BG_GRAY, BUTTON_BG_GRAY, BUTTON_BG_GRAY]),
            ..Self::default_box(rotation)
        }
    }

    fn bare(rotation: u16) -> Self {
        Self {
            border_color: None,
            fill_color: None,
            border_width: 0.0,
            ..Self::default_box(rotation)
        }
    }
}

/// Çoğaltılan alanların hedef sayfalardaki adlandırma stratejisi.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DuplicateNaming {
    /// Her hedef sayfada bağımsız yeni alan (`<ad>_p<sayfa1>`).
    Unique,
    /// Aynı üst alanı paylaşan bağlı widget'lar (değer tüm sayfalarda ortak).
    Linked,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(
    tag = "op",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum FormAuthorOp {
    /// Sayfaya yeni alan ekler. `name` yoksa Acrobat kuralıyla üretilir (`Text1` …).
    Add {
        page_index: u32,
        normalized_rect: NormalizedPageRect,
        field: NewField,
        name: Option<String>,
    },
    /// Widget'ı sayfadan, alanı formdan siler; alanın son widget'ıysa üst alan da kalkar.
    Delete {
        page_index: u32,
        annot_index: u32,
        field_name: String,
    },
    /// Widget'ı taşır/boyutlandırır. Görünüm akışı PDF kuralıyla yeni `/Rect`'e ölçeklenir.
    Move {
        page_index: u32,
        annot_index: u32,
        field_name: String,
        normalized_rect: NormalizedPageRect,
    },
    /// Widget'ın ait olduğu alanın özelliklerini ve görünümünü değiştirir.
    SetProps {
        page_index: u32,
        annot_index: u32,
        field_name: String,
        props: FieldPropsPatch,
    },
    /// Mevcut widget'ı aynı görsel konumda hedef sayfalara çoğaltır.
    Duplicate {
        page_index: u32,
        annot_index: u32,
        field_name: String,
        target_pages: Vec<u32>,
        naming: DuplicateNaming,
    },
    /// Sayfanın `/Tabs` sekme sırasını ayarlar veya temizler (`None`).
    SetPageTabOrder {
        page_index: u32,
        tab_order: Option<PageTabOrder>,
    },
    /// Sayfanın `/Annots` içindeki widget sırasını tam permütasyonla günceller.
    ReorderPageWidgets {
        page_index: u32,
        widget_annot_indices: Vec<u32>,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum NewField {
    Text {
        multiline: bool,
    },
    Checkbox {},
    /// `group` adında radio grubu varsa ona katılır, yoksa grup oluşturulur.
    Radio {
        group: String,
        export: String,
    },
    Combo {
        options: Vec<String>,
        editable: bool,
    },
    List {
        options: Vec<String>,
        multi: bool,
    },
    /// Eylemsiz düğme (`/FT /Btn`, `FF_PUSHBUTTON`, `/MK /CA`).
    PushButton {
        caption: String,
    },
    /// Boş, imzasız imza alanı yer tutucusu (`/FT /Sig`, `/V` yok).
    Signature {},
    /// `AFDate_FormatEx` / `AFDate_KeystrokeEx` tarih biçimli metin alanı.
    Date {
        format: String,
    },
}

/// Widget görünüm yaması (`/MK`, `/BS`, `/DA`). `None` alanlar değişmez.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FieldAppearancePatch {
    /// `""` kenarlık rengini temizler (`/MK /BC` kalkar); aksi halde `#RRGGBB`.
    pub border_color: Option<String>,
    /// `""` zemin rengini temizler (`/MK /BG` kalkar); aksi halde `#RRGGBB`.
    pub fill_color: Option<String>,
    /// Kenarlık kalınlığı (pt, `0.0..=12.0`; `0.0` kenarlık yok).
    pub border_width: Option<f32>,
    /// Kenarlık stili (`/BS /S`).
    pub border_style: Option<FormBorderStyle>,
    /// Yazı tipi ailesi (`/DA`).
    pub font_family: Option<FormFontFamily>,
    /// Yazı boyutu (pt; `0.0` otomatik veya `4.0..=72.0`).
    pub font_size: Option<f32>,
    /// Metin rengi (`#RRGGBB`, boş olamaz).
    pub text_color: Option<String>,
}

/// `None` alanlar değişmez. `tooltip: ""` ipucunu, `max_len: 0` sınırı, `caption: ""` düğme
/// başlığını, `date_format: ""` tarih biçim eylemini kaldırır.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FieldPropsPatch {
    pub name: Option<String>,
    pub tooltip: Option<String>,
    pub required: Option<bool>,
    pub read_only: Option<bool>,
    pub multiline: Option<bool>,
    pub max_len: Option<u32>,
    pub options: Option<Vec<String>>,
    pub caption: Option<String>,
    pub date_format: Option<String>,
    pub appearance: Option<FieldAppearancePatch>,
}

impl FormAuthorOp {
    fn page_index(&self) -> u32 {
        match self {
            Self::Add { page_index, .. }
            | Self::Delete { page_index, .. }
            | Self::Move { page_index, .. }
            | Self::SetProps { page_index, .. }
            | Self::Duplicate { page_index, .. }
            | Self::SetPageTabOrder { page_index, .. }
            | Self::ReorderPageWidgets { page_index, .. } => *page_index,
        }
    }
}

// ---------------------------------------------------------------------------
// İstek doğrulaması (belgeden bağımsız)
// ---------------------------------------------------------------------------

pub fn validate_request(ops: &[FormAuthorOp]) -> Result<(), String> {
    if ops.is_empty() {
        return Err("Form tasarım isteği boş".to_string());
    }
    if ops.len() > MAX_AUTHOR_OPS {
        return Err(format!(
            "Form tasarım isteği {MAX_AUTHOR_OPS} işlem sınırını aşıyor"
        ));
    }
    let mut targets = HashSet::new();
    let mut tab_order_pages = HashSet::new();
    let mut reorder_pages = HashSet::new();
    let mut non_tab_order_pages = HashSet::new();
    let mut total_added = 0usize;

    for op in ops {
        match op {
            FormAuthorOp::Add {
                page_index,
                normalized_rect,
                field,
                name,
            } => {
                non_tab_order_pages.insert(*page_index);
                total_added = total_added.saturating_add(1);
                validate_rect(normalized_rect)?;
                if let Some(name) = name {
                    validate_partial_name(name)?;
                }
                match field {
                    NewField::Radio { group, export } => {
                        validate_partial_name(group)?;
                        validate_export(export)?;
                    }
                    NewField::Combo { options, .. } | NewField::List { options, .. } => {
                        validate_options(options)?;
                    }
                    NewField::PushButton { caption } => {
                        validate_caption(caption, false)?;
                    }
                    NewField::Date { format } => {
                        validate_date_format(format)?;
                    }
                    NewField::Text { .. } | NewField::Checkbox {} | NewField::Signature {} => {}
                }
            }
            FormAuthorOp::Delete {
                page_index,
                annot_index,
                field_name,
            }
            | FormAuthorOp::Move {
                page_index,
                annot_index,
                field_name,
                ..
            }
            | FormAuthorOp::SetProps {
                page_index,
                annot_index,
                field_name,
                ..
            } => {
                non_tab_order_pages.insert(*page_index);
                if field_name.is_empty() || field_name.chars().count() > MAX_FIELD_LABEL_CHARS {
                    return Err("Hedef alan adı boş veya çok uzun".to_string());
                }
                if !targets.insert((*page_index, *annot_index)) {
                    return Err(format!(
                        "Sayfa {page_index} annotation {annot_index} istekte birden fazla kez hedefleniyor"
                    ));
                }
                if let FormAuthorOp::Move {
                    normalized_rect, ..
                } = op
                {
                    validate_rect(normalized_rect)?;
                }
                if let FormAuthorOp::SetProps { props, .. } = op {
                    if let Some(name) = &props.name {
                        validate_partial_name(name)?;
                    }
                    if let Some(tooltip) = &props.tooltip {
                        if tooltip.chars().count() > MAX_FIELD_LABEL_CHARS {
                            return Err("İpucu çok uzun".to_string());
                        }
                    }
                    if let Some(options) = &props.options {
                        validate_options(options)?;
                    }
                    if let Some(caption) = &props.caption {
                        validate_caption(caption, true)?;
                    }
                    if let Some(date_format) = &props.date_format {
                        if !date_format.is_empty() {
                            validate_date_format(date_format)?;
                        }
                    }
                    if let Some(appearance) = &props.appearance {
                        validate_appearance_patch(appearance)?;
                    }
                }
            }
            FormAuthorOp::Duplicate {
                page_index,
                annot_index,
                field_name,
                target_pages,
                ..
            } => {
                non_tab_order_pages.insert(*page_index);
                if field_name.is_empty() || field_name.chars().count() > MAX_FIELD_LABEL_CHARS {
                    return Err("Hedef alan adı boş veya çok uzun".to_string());
                }
                if !targets.insert((*page_index, *annot_index)) {
                    return Err(format!(
                        "Sayfa {page_index} annotation {annot_index} istekte birden fazla kez hedefleniyor"
                    ));
                }
                if target_pages.is_empty() || target_pages.len() > MAX_DUPLICATE_TARGET_PAGES {
                    return Err(format!(
                        "Çoğaltma hedef sayfa sayısı 1..={MAX_DUPLICATE_TARGET_PAGES} aralığında olmalıdır"
                    ));
                }
                let mut seen_targets = HashSet::new();
                for &target in target_pages {
                    if target == *page_index {
                        return Err("Çoğaltma hedef sayfaları kaynak sayfayı içeremez".to_string());
                    }
                    if !seen_targets.insert(target) {
                        return Err(format!(
                            "Çoğaltma isteğinde sayfa {target} birden fazla kez yer alıyor"
                        ));
                    }
                    non_tab_order_pages.insert(target);
                }
                total_added = total_added.saturating_add(target_pages.len());
            }
            FormAuthorOp::SetPageTabOrder { page_index, .. } => {
                if !tab_order_pages.insert(*page_index) {
                    return Err(format!(
                        "Sayfa {page_index} için istekte birden fazla sekme sırası ayarı var"
                    ));
                }
            }
            FormAuthorOp::ReorderPageWidgets {
                page_index,
                widget_annot_indices,
            } => {
                if !reorder_pages.insert(*page_index) {
                    return Err(format!(
                        "Sayfa {page_index} için istekte birden fazla widget sıralama işlemi var"
                    ));
                }
                if widget_annot_indices.is_empty()
                    || widget_annot_indices.len() > MAX_FORM_WIDGETS_PER_PAGE
                {
                    return Err(format!(
                        "Widget sıralama listesi 1..={MAX_FORM_WIDGETS_PER_PAGE} aralığında olmalıdır"
                    ));
                }
                let mut seen_indices = HashSet::new();
                for &idx in widget_annot_indices {
                    if !seen_indices.insert(idx) {
                        return Err(format!(
                            "Widget sıralama listesinde annotation {idx} birden fazla kez yer alıyor"
                        ));
                    }
                }
            }
        }
    }

    if total_added > MAX_DETECTED_FIELDS {
        return Err(format!(
            "Tek istekte en fazla {MAX_DETECTED_FIELDS} form widget'ı eklenebilir"
        ));
    }
    for page in &reorder_pages {
        if non_tab_order_pages.contains(page) {
            return Err(format!(
                "Sayfa {page} üzerinde widget sırası değiştirilirken aynı sayfada başka alan işlemi yapılamaz"
            ));
        }
    }
    Ok(())
}

fn validate_rect(rect: &NormalizedPageRect) -> Result<(), String> {
    validate_normalized_rect(rect).map_err(|failure| failure.detail)
}

fn validate_partial_name(name: &str) -> Result<(), String> {
    let chars = name.chars().count();
    if chars == 0 || chars > MAX_FIELD_NAME_CHARS {
        return Err("Alan adı boş olamaz ve en fazla 255 karakter olabilir".to_string());
    }
    if name.contains('.') {
        return Err("Alan adı nokta içeremez (nokta alan hiyerarşisini ayırır)".to_string());
    }
    if name.chars().any(char::is_control) {
        return Err("Alan adı kontrol karakteri içeremez".to_string());
    }
    Ok(())
}

fn validate_caption(caption: &str, allow_empty: bool) -> Result<(), String> {
    let chars = caption.chars().count();
    if (!allow_empty && chars == 0) || chars > MAX_FIELD_LABEL_CHARS {
        return Err(format!(
            "Düğme başlığı{} en fazla {MAX_FIELD_LABEL_CHARS} karakter olabilir",
            if allow_empty { "" } else { " boş olamaz ve" }
        ));
    }
    if caption.chars().any(char::is_control) {
        return Err("Düğme başlığı kontrol karakteri içeremez".to_string());
    }
    Ok(())
}

fn validate_date_format(format: &str) -> Result<(), String> {
    let chars = format.chars().count();
    if chars == 0 || chars > MAX_DATE_FORMAT_CHARS {
        return Err(format!(
            "Tarih biçimi 1..={MAX_DATE_FORMAT_CHARS} karakter olmalıdır"
        ));
    }
    if !format
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'/' | b':' | b',' | b'-'))
    {
        return Err(
            "Tarih biçimi yalnız ASCII harf, rakam ve [ ./:,-] karakterlerini içerebilir"
                .to_string(),
        );
    }
    let Some((fmt_js, _)) = af::format_js(&af::Format::Date(format.to_string())) else {
        return Err("Geçersiz tarih biçimi".to_string());
    };
    if af::parse_format(&fmt_js) != Some(af::Format::Date(format.to_string())) {
        return Err("Tarih biçimi AFDate betiğiyle uyumlu değil".to_string());
    }
    Ok(())
}

fn validate_appearance_patch(patch: &FieldAppearancePatch) -> Result<(), String> {
    if let Some(color) = &patch.border_color {
        if !color.is_empty() && parse_hex_color(color).is_none() {
            return Err("Kenarlık rengi #RRGGBB biçiminde veya boş olmalıdır".to_string());
        }
    }
    if let Some(color) = &patch.fill_color {
        if !color.is_empty() && parse_hex_color(color).is_none() {
            return Err("Zemin rengi #RRGGBB biçiminde veya boş olmalıdır".to_string());
        }
    }
    if let Some(width) = patch.border_width {
        if !width.is_finite() || !(0.0..=12.0).contains(&width) {
            return Err("Kenarlık kalınlığı 0..=12 pt aralığında olmalıdır".to_string());
        }
    }
    if let Some(size) = patch.font_size {
        if !size.is_finite() || (size != 0.0 && !(4.0..=72.0).contains(&size)) {
            return Err("Yazı boyutu 0 (otomatik) veya 4..=72 pt aralığında olmalıdır".to_string());
        }
    }
    if let Some(color) = &patch.text_color {
        if parse_hex_color(color).is_none() {
            return Err("Metin rengi #RRGGBB biçiminde olmalıdır".to_string());
        }
    }
    Ok(())
}

fn validate_export(export: &str) -> Result<(), String> {
    let chars = export.chars().count();
    if chars == 0 || chars > MAX_FIELD_NAME_CHARS || export == "Off" {
        return Err("Radio export değeri boş, çok uzun ya da 'Off' olamaz".to_string());
    }
    if export
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '/')
    {
        return Err("Radio export değeri boşluk, '/' veya kontrol karakteri içeremez".to_string());
    }
    Ok(())
}

fn validate_options(options: &[String]) -> Result<(), String> {
    if options.is_empty() || options.len() > MAX_FORM_OPTIONS_PER_FIELD {
        return Err("Seçenek listesi boş olamaz ve sınırı aşamaz".to_string());
    }
    if options
        .iter()
        .any(|option| option.is_empty() || option.chars().count() > MAX_FIELD_LABEL_CHARS)
    {
        return Err("Seçenekler boş olamaz ve en fazla 1024 karakter olabilir".to_string());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Giriş noktası
// ---------------------------------------------------------------------------

/// `file_path`'teki PDF'te form yapısını yerinde, atomik ve artımlı olarak değiştirir.
pub(crate) fn author_form_fields_report(
    file_path: String,
    ops: Vec<FormAuthorOp>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let preflight = |detail: String| {
        DocumentIoError::new(
            OPERATION,
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail,
        )
    };
    validate_request(&ops).map_err(preflight)?;
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        OPERATION,
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| author_and_save(pdfium, &source, write_password.as_deref(), &ops, temp),
        verify_saved,
    )
}

/// Kayıttan sonra PDFium ile doğrulanacak sonuç.
#[derive(Debug)]
pub(crate) struct Expected {
    signature_count: u32,
    /// Sayfa → beklenen form widget sayısı.
    widget_counts: BTreeMap<u32, usize>,
    /// Sayfa → beklenen tam widget ad sırası (`ReorderPageWidgets`).
    widget_orders: BTreeMap<u32, Vec<String>>,
    checks: Vec<ExpectedWidget>,
}

#[derive(Debug)]
struct ExpectedWidget {
    page_index: u32,
    field_name: String,
    kind: FormFieldKind,
    normalized_rect: Option<NormalizedPageRect>,
    required: Option<bool>,
    read_only: Option<bool>,
    multiline: Option<bool>,
    options: Option<Vec<String>>,
}

fn page_rotation_degrees(page: &PdfPage<'_>) -> u16 {
    match page.rotation() {
        Ok(PdfPageRenderRotation::Degrees90) => 90,
        Ok(PdfPageRenderRotation::Degrees180) => 180,
        Ok(PdfPageRenderRotation::Degrees270) => 270,
        _ => 0,
    }
}

fn author_and_save(
    pdfium: &Pdfium,
    source: &Path,
    password: Option<&str>,
    ops: &[FormAuthorOp],
    temp: &Path,
) -> Result<Expected, DocumentIoFailure> {
    // PDFium: izin, geometri, sayfa döndürmesi, imza sayısı ve mevcut widget'lar.
    let geometry = open_geometry(pdfium, source, password)?;
    let page_count = u32::from(geometry.pages().len());
    let signature_count = super::read_form_info(&geometry).signature_count;
    let mut widget_counts = BTreeMap::new();
    let mut transforms = BTreeMap::new();
    let mut rotations = BTreeMap::new();
    let mut initial_widgets: BTreeMap<u32, Vec<FormWidgetData>> = BTreeMap::new();

    let mut referenced_pages = Vec::new();
    for op in ops {
        referenced_pages.push(op.page_index());
        if let FormAuthorOp::Duplicate { target_pages, .. } = op {
            referenced_pages.extend(target_pages.iter().copied());
        }
    }

    for page_index in referenced_pages {
        if page_index >= page_count {
            return Err(DocumentIoFailure::preflight(format!(
                "Sayfa {page_index} yok (sayfa sayısı {page_count})"
            )));
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = transforms.entry(page_index) {
            let page = geometry.pages().get(page_index as u16).map_err(|error| {
                DocumentIoFailure::preflight(format!("Sayfa açılamadı: {error}"))
            })?;
            rotations.insert(page_index, page_rotation_degrees(&page));
            entry.insert(
                PageDisplayTransform::for_page(&page).map_err(DocumentIoFailure::preflight)?,
            );
            drop(page);
            let widgets = super::read_page_form_fields(&geometry, page_index).map_err(|error| {
                DocumentIoFailure::preflight(format!("Form okunamadı: {error:?}"))
            })?;
            widget_counts.insert(page_index, widgets.len());
            initial_widgets.insert(page_index, widgets);
        }
    }
    drop(geometry);

    // lopdf: yapı.
    let mut writer = open_writer(source, password)?;
    let pages = writer.page_ids();

    // Hedefler istekteki tüm işlemlerden önce, orijinal annotation sırasına göre çözülür.
    let mut resolved = Vec::with_capacity(ops.len());
    for op in ops {
        let page_id = *pages.get(&(op.page_index() + 1)).ok_or_else(|| {
            DocumentIoFailure::preflight(format!("Sayfa {} yapıda bulunamadı", op.page_index()))
        })?;
        let target = match op {
            FormAuthorOp::Add { .. }
            | FormAuthorOp::SetPageTabOrder { .. }
            | FormAuthorOp::ReorderPageWidgets { .. } => None,
            FormAuthorOp::Delete {
                annot_index,
                field_name,
                ..
            }
            | FormAuthorOp::Move {
                annot_index,
                field_name,
                ..
            }
            | FormAuthorOp::SetProps {
                annot_index,
                field_name,
                ..
            }
            | FormAuthorOp::Duplicate {
                annot_index,
                field_name,
                ..
            } => Some(writer.resolve_widget(page_id, *annot_index, field_name)?),
        };
        resolved.push((page_id, target));
    }

    let mut names = writer.field_names()?;
    let mut checks = Vec::new();
    let mut widget_orders = BTreeMap::new();
    let mut tab_order_checks: BTreeMap<u32, Option<PageTabOrder>> = BTreeMap::new();

    for (op, (page_id, target)) in ops.iter().zip(resolved) {
        let page_index = op.page_index();
        let transform = &transforms[&page_index];
        match op {
            FormAuthorOp::Add {
                normalized_rect,
                field,
                name,
                ..
            } => {
                let count = widget_counts.entry(page_index).or_default();
                if *count >= MAX_FORM_WIDGETS_PER_PAGE {
                    return Err(DocumentIoFailure::preflight(format!(
                        "Sayfa {page_index} en fazla {MAX_FORM_WIDGETS_PER_PAGE} form widget'ı taşıyabilir"
                    )));
                }
                let rect = user_rect(transform, normalized_rect);
                let style = FieldStyle {
                    bare: false,
                    comb: None,
                    rotation: rotations[&page_index],
                };
                let full_name =
                    writer.add_field(page_id, rect, field, name.as_deref(), &mut names, style)?;
                *count += 1;
                checks.push(ExpectedWidget {
                    page_index,
                    field_name: full_name,
                    kind: new_field_kind(field),
                    normalized_rect: Some(normalized_rect.clone()),
                    required: None,
                    read_only: None,
                    multiline: match field {
                        NewField::Text { multiline } => Some(*multiline),
                        NewField::Date { .. } => Some(false),
                        _ => None,
                    },
                    options: match field {
                        NewField::Combo { options, .. } | NewField::List { options, .. } => {
                            Some(options.clone())
                        }
                        _ => None,
                    },
                });
            }
            FormAuthorOp::Delete { .. } => {
                let target = target.expect("resolved");
                let removed_field = writer.delete_widget(page_id, &target)?;
                if removed_field {
                    names.remove(&target.full_name);
                }
                if let Some(count) = widget_counts.get_mut(&page_index) {
                    *count = count.saturating_sub(1);
                }
            }
            FormAuthorOp::Move {
                normalized_rect, ..
            } => {
                let target = target.expect("resolved");
                writer.edit(target.widget, |widget| {
                    widget.set("Rect", rect_object(user_rect(transform, normalized_rect)));
                    Ok(())
                })?;
                checks.push(ExpectedWidget {
                    page_index,
                    field_name: target.full_name.clone(),
                    kind: target.kind,
                    normalized_rect: Some(normalized_rect.clone()),
                    required: None,
                    read_only: None,
                    multiline: None,
                    options: None,
                });
            }
            FormAuthorOp::SetProps { props, .. } => {
                let target = target.expect("resolved");
                let full_name = writer.set_props(&target, props, &mut names)?;
                checks.push(ExpectedWidget {
                    page_index,
                    field_name: full_name,
                    kind: target.kind,
                    normalized_rect: None,
                    required: props.required,
                    read_only: props.read_only,
                    multiline: props.multiline,
                    options: props.options.clone(),
                });
            }
            FormAuthorOp::Duplicate {
                annot_index,
                target_pages,
                naming,
                ..
            } => {
                let target = target.expect("resolved");
                if target.kind == FormFieldKind::Unknown {
                    return Err(DocumentIoFailure::preflight(
                        "Bilinmeyen türdeki form alanı çoğaltılamaz",
                    ));
                }
                if *naming == DuplicateNaming::Linked && target.kind == FormFieldKind::Signature {
                    return Err(DocumentIoFailure::preflight(
                        "İmza alanları sayfalar arasında bağlanamaz; benzersiz adlandırma kullanın",
                    ));
                }
                let source_rect = initial_widgets[&page_index]
                    .iter()
                    .find(|w| w.annot_index == *annot_index)
                    .and_then(|w| w.normalized_rect.clone())
                    .or_else(|| {
                        writer.widget_rect(target.widget).ok().map(|r| {
                            transform.user_to_normalized_rect(&RectData {
                                x: r[0],
                                y: r[1],
                                width: r[2] - r[0],
                                height: r[3] - r[1],
                            })
                        })
                    })
                    .ok_or_else(|| {
                        DocumentIoFailure::preflight("Kaynak widget dikdörtgeni okunamadı")
                    })?;

                let mut target_specs = Vec::with_capacity(target_pages.len());
                for &target_page in target_pages {
                    let count = widget_counts.entry(target_page).or_default();
                    if *count >= MAX_FORM_WIDGETS_PER_PAGE {
                        return Err(DocumentIoFailure::preflight(format!(
                            "Sayfa {target_page} en fazla {MAX_FORM_WIDGETS_PER_PAGE} form widget'ı taşıyabilir"
                        )));
                    }
                    let target_page_id = *pages.get(&(target_page + 1)).ok_or_else(|| {
                        DocumentIoFailure::preflight(format!(
                            "Sayfa {target_page} yapıda bulunamadı"
                        ))
                    })?;
                    let target_rect = user_rect(&transforms[&target_page], &source_rect);
                    let target_rotation = rotations[&target_page];
                    target_specs.push((target_page, target_page_id, target_rect, target_rotation));
                }

                let created =
                    writer.duplicate_widget(&target, &target_specs, *naming, &mut names)?;
                for (target_page, new_name) in created {
                    *widget_counts.entry(target_page).or_default() += 1;
                    checks.push(ExpectedWidget {
                        page_index: target_page,
                        field_name: new_name,
                        kind: target.kind,
                        normalized_rect: Some(source_rect.clone()),
                        required: None,
                        read_only: None,
                        multiline: None,
                        options: None,
                    });
                }
            }
            FormAuthorOp::SetPageTabOrder { tab_order, .. } => {
                writer.set_page_tab_order(page_id, *tab_order)?;
                tab_order_checks.insert(page_index, *tab_order);
            }
            FormAuthorOp::ReorderPageWidgets {
                widget_annot_indices,
                ..
            } => {
                let current_widgets = &initial_widgets[&page_index];
                let expected_names =
                    writer.reorder_page_widgets(page_id, current_widgets, widget_annot_indices)?;
                widget_orders.insert(page_index, expected_names);
            }
        }
    }

    writer.finish(temp)?;
    if !tab_order_checks.is_empty() {
        let saved_bytes = std::fs::read(temp).map_err(|error| {
            DocumentIoFailure::invariant(format!(
                "Kaydedilen PDF /Tabs doğrulaması için okunamadı: {error}"
            ))
        })?;
        let saved_doc = crate::lopdf_compat::load_mem_with_options_and_credential(
            &saved_bytes,
            lopdf::LoadOptions::default(),
            password,
        )
        .map_err(|error| {
            DocumentIoFailure::invariant(format!(
                "Kaydedilen PDF /Tabs doğrulaması için açılamadı: {error:?}"
            ))
        })?;
        for (&page_index, &expected_order) in &tab_order_checks {
            let actual = read_page_tab_order(&saved_doc, page_index);
            if actual != expected_order {
                return Err(DocumentIoFailure::invariant(format!(
                    "Sayfa {page_index}: beklenen /Tabs {expected_order:?}, okunan {actual:?}"
                )));
            }
        }
    }
    Ok(Expected {
        signature_count,
        widget_counts,
        widget_orders,
        checks,
    })
}

/// Geometri ve okuma için PDFium belgesi; `AuthorForms` iznini ham PDFium üzerinden doğrular.
fn open_geometry<'a>(
    pdfium: &'a Pdfium,
    source: &Path,
    password: Option<&'a str>,
) -> Result<PdfDocument<'a>, DocumentIoFailure> {
    check_file_permission(
        pdfium.bindings(),
        source,
        password,
        RequiredPermission::AuthorForms,
    )
    .map_err(DocumentIoFailure::preflight)?;
    pdfium
        .load_pdf_from_file(source, password)
        .map_err(|error| DocumentIoFailure::preflight(format!("PDF açılamadı: {error}")))
}

fn open_writer(source: &Path, password: Option<&str>) -> Result<Writer, DocumentIoFailure> {
    let structure = StructureWriter::load_with_credential(source, password, "form tasarımı")?;
    Ok(Writer::new(structure))
}

// ---------------------------------------------------------------------------
// Otomatik alan algılama
// ---------------------------------------------------------------------------

/// Bu yüksekliğin (pt) üstündeki algılanan metin alanları çok satırlıdır.
const MULTILINE_HEIGHT: f64 = 30.0;

/// `file_path`'teki PDF'in `pages` sayfalarında (0 tabanlı; boşsa tümü) form alanlarını
/// algılar (`forms::detect`) ve hepsini tek bir artımlı yazımla ekler. Hiç alan bulunmazsa
/// belge değişmez ve preflight hatası döner.
pub(crate) fn detect_form_fields_report(
    file_path: String,
    pages: Vec<u32>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let preflight = |detail: String| {
        DocumentIoError::new(
            DETECT_OPERATION,
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail,
        )
    };
    validate_detect_pages(&pages).map_err(preflight)?;
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        DETECT_OPERATION,
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            detect_and_save(pdfium, &source, write_password.as_deref(), &pages, temp)
        },
        verify_saved,
    )
}

const DETECT_OPERATION: &str = "detect_form_fields";

pub fn validate_detect_pages(pages: &[u32]) -> Result<(), String> {
    if pages.len() > crate::job_worker::MAX_JOB_PAGES {
        return Err("Algılama isteğinde çok fazla sayfa var".to_string());
    }
    let mut seen = HashSet::new();
    if pages.iter().any(|page| !seen.insert(*page)) {
        return Err("Algılama isteğinde bir sayfa birden fazla kez var".to_string());
    }
    Ok(())
}

fn detect_and_save(
    pdfium: &Pdfium,
    source: &Path,
    password: Option<&str>,
    pages: &[u32],
    temp: &Path,
) -> Result<Expected, DocumentIoFailure> {
    // PDFium: izin ve her sayfanın kelimeleri, şekilleri, widget'ları, döndürmesi ve geometrisi.
    let geometry = open_geometry(pdfium, source, password)?;
    let page_count = u32::from(geometry.pages().len());
    let signature_count = super::read_form_info(&geometry).signature_count;
    let list: Vec<u32> = if pages.is_empty() {
        (0..page_count).collect()
    } else {
        pages.to_vec()
    };
    let mut inputs = Vec::with_capacity(list.len());
    let mut scans = super::detect::MAX_SCANNED_PAGES;
    for page_index in list {
        if page_index >= page_count {
            return Err(DocumentIoFailure::preflight(format!(
                "Sayfa {page_index} yok (sayfa sayısı {page_count})"
            )));
        }
        let page = geometry
            .pages()
            .get(page_index as u16)
            .map_err(|error| DocumentIoFailure::preflight(format!("Sayfa açılamadı: {error}")))?;
        let rotation = page_rotation_degrees(&page);
        let transform =
            PageDisplayTransform::for_page(&page).map_err(DocumentIoFailure::preflight)?;
        let input = super::detect::read_page(&page, &transform, &mut scans)
            .map_err(DocumentIoFailure::preflight)?;
        drop(page);
        let widgets = super::read_page_form_fields(&geometry, page_index)
            .map_err(|error| DocumentIoFailure::preflight(format!("Form okunamadı: {error:?}")))?
            .len();
        inputs.push((page_index, transform, rotation, input, widgets));
    }
    drop(geometry);

    // lopdf: adlar yapıdaki alanlara karşı tekil olur.
    let mut writer = open_writer(source, password)?;
    let page_ids = writer.page_ids();
    let mut names = writer.field_names()?;
    let mut widget_counts = BTreeMap::new();
    let mut checks = Vec::new();
    for (page_index, transform, rotation, input, widgets) in inputs {
        let page_id = *page_ids.get(&(page_index + 1)).ok_or_else(|| {
            DocumentIoFailure::preflight(format!("Sayfa {page_index} yapıda bulunamadı"))
        })?;
        let found = input.candidates(&names);
        let room = MAX_FORM_WIDGETS_PER_PAGE
            .saturating_sub(widgets)
            .min(MAX_DETECTED_FIELDS - checks.len());
        let mut count = widgets;
        for candidate in found.into_iter().take(room) {
            let [x0, y0, x1, y1] = candidate.rect;
            let rect = [x0 as f32, y0 as f32, x1 as f32, y1 as f32];
            let (field, comb) = match candidate.kind {
                super::detect::Kind::Text => (
                    NewField::Text {
                        multiline: y1 - y0 > MULTILINE_HEIGHT,
                    },
                    None,
                ),
                super::detect::Kind::CheckBox => (NewField::Checkbox {}, None),
                super::detect::Kind::Comb { cells } => (
                    NewField::Text { multiline: false },
                    Some(u32::try_from(cells).unwrap_or(u32::MAX)),
                ),
            };
            let style = FieldStyle {
                bare: true,
                comb,
                rotation,
            };
            let full_name = writer.add_field(
                page_id,
                rect,
                &field,
                Some(&candidate.name),
                &mut names,
                style,
            )?;
            count += 1;
            checks.push(ExpectedWidget {
                page_index,
                field_name: full_name,
                kind: new_field_kind(&field),
                normalized_rect: Some(transform.user_to_normalized_rect(&RectData {
                    x: rect[0],
                    y: rect[1],
                    width: rect[2] - rect[0],
                    height: rect[3] - rect[1],
                })),
                required: None,
                read_only: None,
                multiline: match field {
                    NewField::Text { multiline } => Some(multiline),
                    _ => None,
                },
                options: None,
            });
        }
        widget_counts.insert(page_index, count);
        if checks.len() >= MAX_DETECTED_FIELDS {
            break;
        }
    }
    if checks.is_empty() {
        return Err(DocumentIoFailure::preflight(
            "Seçilen sayfalarda eklenecek form alanı bulunamadı",
        ));
    }
    writer.finish(temp)?;
    Ok(Expected {
        signature_count,
        widget_counts,
        widget_orders: BTreeMap::new(),
        checks,
    })
}

fn new_field_kind(field: &NewField) -> FormFieldKind {
    match field {
        NewField::Text { .. } | NewField::Date { .. } => FormFieldKind::Text,
        NewField::Checkbox {} => FormFieldKind::Checkbox,
        NewField::Radio { .. } => FormFieldKind::RadioButton,
        NewField::Combo { .. } => FormFieldKind::ComboBox,
        NewField::List { .. } => FormFieldKind::ListBox,
        NewField::PushButton { .. } => FormFieldKind::PushButton,
        NewField::Signature {} => FormFieldKind::Signature,
    }
}

/// PDF user space dikdörtgeni: [sol, alt, sağ, üst].
fn user_rect(transform: &PageDisplayTransform, rect: &NormalizedPageRect) -> [f32; 4] {
    let user = transform.normalized_to_user_rect(rect);
    [user.x, user.y, user.x + user.width, user.y + user.height]
}

fn rect_object(rect: [f32; 4]) -> Object {
    Object::Array(rect.iter().map(|value| Object::Real(*value)).collect())
}

fn verify_saved(document: &PdfDocument<'_>, expected: &Expected) -> Result<(), DocumentIoFailure> {
    let actual_sigs = super::read_form_info(document).signature_count;
    if actual_sigs != expected.signature_count {
        return Err(DocumentIoFailure::invariant(format!(
            "Kaydedilen belgede imza sayısı değişti: beklenen {}, okunan {actual_sigs}",
            expected.signature_count
        )));
    }
    let mut pages: BTreeMap<u32, Vec<FormWidgetData>> = BTreeMap::new();
    for (&page_index, &count) in &expected.widget_counts {
        let widgets = super::read_page_form_fields(document, page_index).map_err(|error| {
            DocumentIoFailure::invariant(format!("Kaydedilen form okunamadı: {error:?}"))
        })?;
        if widgets.len() != count {
            return Err(DocumentIoFailure::invariant(format!(
                "Sayfa {page_index}: beklenen {count} form widget'ı, okunan {}",
                widgets.len()
            )));
        }
        pages.insert(page_index, widgets);
    }
    for (&page_index, expected_order) in &expected.widget_orders {
        let actual_names: Vec<&str> = pages[&page_index]
            .iter()
            .map(|widget| widget.field_name.as_str())
            .collect();
        let expected_names: Vec<&str> = expected_order.iter().map(String::as_str).collect();
        if actual_names != expected_names {
            return Err(DocumentIoFailure::invariant(format!(
                "Sayfa {page_index}: beklenen widget sırası {expected_names:?}, okunan {actual_names:?}"
            )));
        }
    }
    for check in &expected.checks {
        let found = pages[&check.page_index].iter().any(|widget| {
            widget.field_name == check.field_name
                && widget.kind == check.kind
                && check.normalized_rect.as_ref().is_none_or(|rect| {
                    widget
                        .normalized_rect
                        .as_ref()
                        .is_some_and(|read| close_rect(read, rect))
                })
                && check.required.is_none_or(|value| widget.required == value)
                && check
                    .read_only
                    .is_none_or(|value| widget.read_only == value)
                && check
                    .multiline
                    .is_none_or(|value| widget.multiline == value)
                && check.options.as_ref().is_none_or(|labels| {
                    widget
                        .options
                        .iter()
                        .map(|option| &option.label)
                        .eq(labels.iter())
                })
        });
        if !found {
            return Err(DocumentIoFailure::invariant(format!(
                "Kaydedilen belgede '{}' alanı beklenen biçimde bulunamadı",
                check.field_name
            )));
        }
    }
    Ok(())
}

fn close_rect(a: &NormalizedPageRect, b: &NormalizedPageRect) -> bool {
    const TOLERANCE: f32 = 1e-3;
    (a.x - b.x).abs() < TOLERANCE
        && (a.y - b.y).abs() < TOLERANCE
        && (a.width - b.width).abs() < TOLERANCE
        && (a.height - b.height).abs() < TOLERANCE
}

// ---------------------------------------------------------------------------
// lopdf artımlı yazım
// ---------------------------------------------------------------------------

/// Hedeflenen mevcut widget.
#[derive(Debug, Clone)]
struct Target {
    widget: ObjectId,
    /// `/T` taşıyan alan düğümü (widget kendisi ya da üst alanı).
    field: ObjectId,
    full_name: String,
    kind: FormFieldKind,
}

struct Writer {
    structure: StructureWriter,
}

impl Writer {
    fn new(structure: StructureWriter) -> Self {
        Self { structure }
    }

    fn page_ids(&self) -> BTreeMap<u32, ObjectId> {
        self.structure.previous().get_pages()
    }

    /// Nesnenin güncel hali: yeni revizyonda değiştirildiyse o, değilse önceki.
    fn object(&self, id: ObjectId) -> Result<&Object, DocumentIoFailure> {
        self.structure.object(id)
    }

    fn dict(&self, id: ObjectId) -> Result<Dictionary, DocumentIoFailure> {
        self.object(id)?.as_dict().cloned().map_err(|_| {
            DocumentIoFailure::preflight(format!("Nesne {} {} sözlük değil", id.0, id.1))
        })
    }

    /// Referansları (sınırlı) izleyerek değeri çözer.
    fn resolve<'a>(&'a self, mut object: &'a Object) -> Result<&'a Object, DocumentIoFailure> {
        for _ in 0..MAX_FIELD_DEPTH {
            match object {
                Object::Reference(id) => object = self.object(*id)?,
                other => return Ok(other),
            }
        }
        Err(DocumentIoFailure::preflight("Referans zinciri çok derin"))
    }

    fn add(&mut self, object: impl Into<Object>) -> ObjectId {
        self.structure.add(object)
    }

    /// Nesneyi yeni revizyona kopyalayıp sözlük olarak düzenler.
    fn edit<R>(
        &mut self,
        id: ObjectId,
        f: impl FnOnce(&mut Dictionary) -> Result<R, DocumentIoFailure>,
    ) -> Result<R, DocumentIoFailure> {
        self.structure.edit(id, f)?
    }

    fn finish(self, temp: &Path) -> Result<(), DocumentIoFailure> {
        self.structure.finish(temp)
    }

    /// `id` nesnesinden başlayıp `path` anahtarlarını izleyen sözlüğü düzenler. Yolda bir
    /// referans varsa düzenleme o nesnede sürer; eksik sözlükler satır içi oluşturulur.
    fn edit_path(
        &mut self,
        id: ObjectId,
        path: &[&[u8]],
        f: &mut dyn FnMut(&mut Dictionary) -> Result<(), DocumentIoFailure>,
    ) -> Result<(), DocumentIoFailure> {
        let root = self.dict(id)?;
        let mut cursor = &root;
        for (index, key) in path.iter().enumerate() {
            match cursor.get(key) {
                Ok(Object::Reference(next)) => {
                    let next = *next;
                    return self.edit_path(next, &path[index + 1..], f);
                }
                Ok(Object::Dictionary(inner)) => cursor = inner,
                Ok(_) => {
                    return Err(DocumentIoFailure::preflight(format!(
                        "'{}' bir sözlük değil",
                        String::from_utf8_lossy(key)
                    )))
                }
                Err(_) => break,
            }
        }
        self.edit(id, |dict| {
            let mut current = dict;
            for key in path {
                if !current.has(key) {
                    current.set(key.to_vec(), Dictionary::new());
                }
                current = current
                    .get_mut(key)
                    .and_then(Object::as_dict_mut)
                    .map_err(|_| DocumentIoFailure::write("Sözlük yolu düzenlenemedi"))?;
            }
            f(current)
        })
    }

    /// `owner` sözlüğündeki (`path` ile) `key` dizisini düzenler; dizi referanssa o nesne
    /// düzenlenir, yoksa oluşturulur.
    fn edit_array(
        &mut self,
        owner: ObjectId,
        path: &[&[u8]],
        key: &[u8],
        f: &mut dyn FnMut(&mut Vec<Object>),
    ) -> Result<(), DocumentIoFailure> {
        let mut holder = owner;
        let mut cursor = self.dict(owner)?;
        let mut remaining = path;
        while let Some((first, rest)) = remaining.split_first() {
            match cursor.get(first).cloned() {
                Ok(Object::Reference(next)) => {
                    holder = next;
                    cursor = self.dict(next)?;
                    remaining = rest;
                    continue;
                }
                Ok(Object::Dictionary(inner)) => {
                    cursor = inner;
                    remaining = rest;
                    continue;
                }
                _ => break,
            }
        }
        if let Ok(Object::Reference(array_id)) = cursor.get(key) {
            let array_id = *array_id;
            let mut array = self
                .structure
                .object(array_id)?
                .as_array()
                .map_err(|_| DocumentIoFailure::write("Dizi nesnesi düzenlenemedi"))?
                .clone();
            f(&mut array);
            self.structure.set(array_id, Object::Array(array));
            return Ok(());
        }
        let inline_path: Vec<&[u8]> = if holder == owner {
            path.to_vec()
        } else {
            remaining.to_vec()
        };
        self.edit_path(holder, &inline_path, &mut |dict| {
            if !matches!(dict.get(key), Ok(Object::Array(_))) {
                dict.set(key.to_vec(), Object::Array(Vec::new()));
            }
            let array = dict
                .get_mut(key)
                .and_then(Object::as_array_mut)
                .map_err(|_| DocumentIoFailure::write("Dizi düzenlenemedi"))?;
            f(array);
            Ok(())
        })
    }

    fn catalog_id(&self) -> Result<ObjectId, DocumentIoFailure> {
        self.structure.catalog_id()
    }

    /// AcroForm sözlüğünün güncel hali (yoksa boş).
    fn acroform(&self) -> Result<Dictionary, DocumentIoFailure> {
        let catalog = self.dict(self.catalog_id()?)?;
        match catalog.get(b"AcroForm") {
            Ok(object) => self
                .resolve(object)?
                .as_dict()
                .cloned()
                .map_err(|_| DocumentIoFailure::preflight("AcroForm bir sözlük değil")),
            Err(_) => Ok(Dictionary::new()),
        }
    }

    /// `/T` zincirinden tam nitelikli ad (PDFium'un `FPDFAnnot_GetFormFieldName`'i ile aynı).
    fn full_name(&self, mut id: ObjectId) -> Result<String, DocumentIoFailure> {
        let mut parts = Vec::new();
        let mut seen = HashSet::new();
        for _ in 0..MAX_FIELD_DEPTH {
            if !seen.insert(id) {
                return Err(DocumentIoFailure::preflight("Alan ağacında döngü var"));
            }
            let dict = self.dict(id)?;
            if let Ok(title) = dict.get(b"T") {
                if let Ok(bytes) = self.resolve(title)?.as_str() {
                    parts.push(decode_text(bytes));
                }
            }
            match dict.get(b"Parent").and_then(Object::as_reference) {
                Ok(parent) => id = parent,
                Err(_) => {
                    parts.reverse();
                    return Ok(parts.join("."));
                }
            }
        }
        Err(DocumentIoFailure::preflight("Alan ağacı çok derin"))
    }

    /// Kalıtımla gelen bir anahtar (`/FT`, `/Ff` …).
    fn inherited(&self, mut id: ObjectId, key: &[u8]) -> Result<Option<Object>, DocumentIoFailure> {
        for _ in 0..MAX_FIELD_DEPTH {
            let dict = self.dict(id)?;
            if let Ok(value) = dict.get(key) {
                return Ok(Some(self.resolve(value)?.clone()));
            }
            match dict.get(b"Parent").and_then(Object::as_reference) {
                Ok(parent) => id = parent,
                Err(_) => return Ok(None),
            }
        }
        Err(DocumentIoFailure::preflight("Alan ağacı çok derin"))
    }

    fn field_kind(&self, widget: ObjectId) -> Result<FormFieldKind, DocumentIoFailure> {
        let field_type = self.inherited(widget, b"FT")?;
        let flags = self
            .inherited(widget, b"Ff")?
            .and_then(|value| value.as_i64().ok())
            .unwrap_or(0);
        Ok(
            match field_type.as_ref().and_then(|value| value.as_name().ok()) {
                Some(b"Tx") => FormFieldKind::Text,
                Some(b"Btn") if flags & (1 << 16) != 0 => FormFieldKind::PushButton,
                Some(b"Btn") if flags & FF_RADIO != 0 => FormFieldKind::RadioButton,
                Some(b"Btn") => FormFieldKind::Checkbox,
                Some(b"Ch") if flags & FF_COMBO != 0 => FormFieldKind::ComboBox,
                Some(b"Ch") => FormFieldKind::ListBox,
                Some(b"Sig") => FormFieldKind::Signature,
                _ => FormFieldKind::Unknown,
            },
        )
    }

    /// Sayfadaki `annot_index`'inci annotation'ı (PDFium sırası) çözer ve adını doğrular.
    fn resolve_widget(
        &self,
        page: ObjectId,
        annot_index: u32,
        field_name: &str,
    ) -> Result<Target, DocumentIoFailure> {
        let page_dict = self.dict(page)?;
        let annots = match page_dict.get(b"Annots") {
            Ok(object) => self
                .resolve(object)?
                .as_array()
                .cloned()
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let entry = annots.get(annot_index as usize).ok_or_else(|| {
            DocumentIoFailure::preflight(format!("Annotation {annot_index} sayfada yok"))
        })?;
        let widget = entry.as_reference().map_err(|_| {
            DocumentIoFailure::preflight("Satır içi annotation sözlükleri düzenlenemiyor")
        })?;
        let dict = self.dict(widget)?;
        if dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Widget".as_slice()) {
            return Err(DocumentIoFailure::preflight(format!(
                "Annotation {annot_index} bir form widget'ı değil"
            )));
        }
        let full_name = self.full_name(widget)?;
        if full_name != field_name {
            return Err(DocumentIoFailure::preflight(format!(
                "Annotation {annot_index} '{full_name}' alanına ait, istek '{field_name}' bekliyordu; belge okumadan bu yana değişmiş"
            )));
        }
        let field = if dict.has(b"T") {
            widget
        } else {
            dict.get(b"Parent")
                .and_then(Object::as_reference)
                .map_err(|_| DocumentIoFailure::preflight("Widget'ın alanı bulunamadı"))?
        };
        Ok(Target {
            widget,
            field,
            full_name,
            kind: self.field_kind(widget)?,
        })
    }

    /// Belgedeki tüm tam nitelikli alan adları: `/Fields` ağacı ve sayfa widget'ları.
    fn field_names(&self) -> Result<HashSet<String>, DocumentIoFailure> {
        let mut names = HashSet::new();
        let mut seen = HashSet::new();
        let mut stack: Vec<(ObjectId, usize)> = Vec::new();
        if let Ok(fields) = self.acroform()?.get(b"Fields") {
            for field in self
                .resolve(fields)?
                .as_array()
                .cloned()
                .unwrap_or_default()
            {
                if let Ok(id) = field.as_reference() {
                    stack.push((id, 0));
                }
            }
        }
        for page in self.page_ids().values() {
            if let Ok(annots) = self.dict(*page)?.get(b"Annots") {
                for annot in self
                    .resolve(annots)?
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                {
                    if let Ok(id) = annot.as_reference() {
                        stack.push((id, 0));
                    }
                }
            }
        }
        while let Some((id, depth)) = stack.pop() {
            if depth > MAX_FIELD_DEPTH || !seen.insert(id) {
                continue;
            }
            if seen.len() > MAX_FIELD_NODES {
                return Err(DocumentIoFailure::preflight("Form alan ağacı çok büyük"));
            }
            let Ok(dict) = self.dict(id) else { continue };
            if dict.has(b"T") {
                names.insert(self.full_name(id)?);
            }
            if let Ok(kids) = dict.get(b"Kids") {
                for kid in self.resolve(kids)?.as_array().cloned().unwrap_or_default() {
                    if let Ok(kid) = kid.as_reference() {
                        stack.push((kid, depth + 1));
                    }
                }
            }
        }
        Ok(names)
    }

    /// `/DR`'de `/Helv` ve `/ZaDb` fontlarını garanti eder; AcroForm yoksa oluşturur.
    fn ensure_acroform(&mut self) -> Result<(), DocumentIoFailure> {
        let catalog = self.catalog_id()?;
        if self.dict(catalog)?.get(b"AcroForm").is_err() {
            let acroform = self.add(dictionary! { "Fields" => Object::Array(Vec::new()) });
            self.edit(catalog, |dict| {
                dict.set("AcroForm", acroform);
                Ok(())
            })?;
        }
        let fonts = self.acroform()?;
        let existing = fonts
            .get(b"DR")
            .ok()
            .and_then(|dr| self.resolve(dr).ok())
            .and_then(|dr| dr.as_dict().ok())
            .and_then(|dr| dr.get(b"Font").ok())
            .and_then(|font| self.resolve(font).ok())
            .and_then(|font| font.as_dict().ok())
            .cloned()
            .unwrap_or_default();
        let mut missing = Vec::new();
        if !existing.has(b"Helv") {
            missing.push((
                b"Helv".to_vec(),
                self.add(dictionary! {
                    "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                    "Encoding" => "WinAnsiEncoding",
                }),
            ));
        }
        if !existing.has(b"ZaDb") {
            missing.push((
                b"ZaDb".to_vec(),
                self.add(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "ZapfDingbats" }),
            ));
        }
        if missing.is_empty() {
            return Ok(());
        }
        self.edit_path(catalog, &[b"AcroForm", b"DR", b"Font"], &mut |font| {
            for (name, id) in &missing {
                font.set(name.clone(), *id);
            }
            Ok(())
        })
    }

    /// `/AcroForm /DR /Font`'ta istenen standart fontun (`/Helv`, `/TiRo`, `/Cour`) bulunduğunu
    /// garanti eder ve referansını döndürür.
    fn ensure_font(&mut self, family: FormFontFamily) -> Result<Object, DocumentIoFailure> {
        self.ensure_acroform()?;
        let font_key = family.pdf_name().as_bytes();
        if let Some(existing) = self
            .acroform()?
            .get(b"DR")
            .ok()
            .and_then(|dr| self.resolve(dr).ok())
            .and_then(|dr| dr.as_dict().ok())
            .and_then(|dr| dr.get(b"Font").ok())
            .and_then(|font| self.resolve(font).ok())
            .and_then(|font| font.as_dict().ok())
            .and_then(|font| font.get(font_key).ok())
            .cloned()
        {
            return Ok(existing);
        }
        let catalog = self.catalog_id()?;
        let id = self.add(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => family.base_font(),
            "Encoding" => "WinAnsiEncoding",
        });
        let key_vec = font_key.to_vec();
        self.edit_path(catalog, &[b"AcroForm", b"DR", b"Font"], &mut |font| {
            font.set(key_vec.clone(), id);
            Ok(())
        })?;
        Ok(Object::Reference(id))
    }

    fn appearance_stream(
        &mut self,
        rect_w: f32,
        rect_h: f32,
        rotation: u16,
        font_family: FormFontFamily,
        content: String,
    ) -> Result<ObjectId, DocumentIoFailure> {
        let font = self.ensure_font(font_family)?;
        let (vis_w, vis_h, matrix) = visual_dims_and_matrix(rect_w, rect_h, rotation);
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => rect_object([0.0, 0.0, vis_w, vis_h]),
            "Resources" => dictionary! {
                "Font" => dictionary! { font_family.pdf_name() => font }
            },
        };
        if let Some(m) = matrix {
            dict.set(
                "Matrix",
                Object::Array(m.iter().map(|v| Object::Real(*v)).collect()),
            );
        }
        Ok(self.add(Stream::new(dict, content.into_bytes())))
    }

    fn widget_rect(&self, widget: ObjectId) -> Result<[f32; 4], DocumentIoFailure> {
        let dict = self.dict(widget)?;
        let arr = dict
            .get(b"Rect")
            .ok()
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| obj.as_array().ok())
            .ok_or_else(|| DocumentIoFailure::preflight("Widget /Rect bulunamadı"))?;
        if arr.len() != 4 {
            return Err(DocumentIoFailure::preflight("Widget /Rect geçersiz"));
        }
        let mut vals = [0.0f32; 4];
        for (slot, entry) in vals.iter_mut().zip(arr.iter()) {
            let resolved = self.resolve(entry)?;
            *slot = match resolved {
                Object::Real(v) if v.is_finite() => *v,
                Object::Integer(v) => *v as f32,
                _ => return Err(DocumentIoFailure::preflight("Widget /Rect sayısal değil")),
            };
        }
        Ok([
            vals[0].min(vals[2]),
            vals[1].min(vals[3]),
            vals[0].max(vals[2]),
            vals[1].max(vals[3]),
        ])
    }

    fn read_resolved_appearance(
        &self,
        widget: ObjectId,
    ) -> Result<ResolvedAppearance, DocumentIoFailure> {
        let dict = self.dict(widget)?;
        let mk = dict
            .get(b"MK")
            .ok()
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| obj.as_dict().ok())
            .cloned();
        let bs = dict
            .get(b"BS")
            .ok()
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| obj.as_dict().ok())
            .cloned();

        let color_from = |d: &Dictionary, key: &[u8]| -> Option<[f32; 3]> {
            let arr = self.resolve(d.get(key).ok()?).ok()?.as_array().ok()?;
            if arr.is_empty() {
                return None;
            }
            let mut vals = Vec::with_capacity(arr.len());
            for item in arr {
                let r = self.resolve(item).ok()?;
                let v = match r {
                    Object::Real(v) if v.is_finite() => *v,
                    Object::Integer(v) => *v as f32,
                    _ => return None,
                };
                vals.push(v);
            }
            pdf_color_array_to_rgb(&vals)
        };

        let rotation = mk
            .as_ref()
            .and_then(|m| m.get(b"R").ok())
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| obj.as_i64().ok())
            .map(normalize_rotation)
            .unwrap_or(0);
        let border_color = mk.as_ref().and_then(|m| color_from(m, b"BC"));
        let fill_color = mk.as_ref().and_then(|m| color_from(m, b"BG"));

        let border_width = bs
            .as_ref()
            .and_then(|b| b.get(b"W").ok())
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| match obj {
                Object::Real(v) if v.is_finite() && *v >= 0.0 => Some(*v),
                Object::Integer(v) if *v >= 0 => Some(*v as f32),
                _ => None,
            })
            .or_else(|| {
                dict.get(b"Border")
                    .ok()
                    .and_then(|obj| self.resolve(obj).ok())
                    .and_then(|obj| obj.as_array().ok())
                    .and_then(|arr| arr.get(2))
                    .and_then(|obj| self.resolve(obj).ok())
                    .and_then(|obj| match obj {
                        Object::Real(v) if v.is_finite() && *v >= 0.0 => Some(*v),
                        Object::Integer(v) if *v >= 0 => Some(*v as f32),
                        _ => None,
                    })
            })
            .unwrap_or(1.0);

        let border_style = bs
            .as_ref()
            .and_then(|b| b.get(b"S").ok())
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| obj.as_name().ok())
            .and_then(FormBorderStyle::from_pdf_name)
            .unwrap_or(FormBorderStyle::Solid);

        let da_text = self
            .inherited(widget, b"DA")?
            .and_then(|obj| obj.as_str().ok().map(decode_pdf_text))
            .or_else(|| {
                self.acroform()
                    .ok()
                    .and_then(|af| af.get(b"DA").ok().cloned())
                    .and_then(|obj| {
                        self.resolve(&obj)
                            .ok()
                            .and_then(|r| r.as_str().ok().map(decode_pdf_text))
                    })
            });
        let parsed_da = da_text.as_deref().map(parse_da_string).unwrap_or_default();

        Ok(ResolvedAppearance {
            border_color,
            fill_color,
            border_width,
            border_style,
            font_family: parsed_da.font_family.unwrap_or(FormFontFamily::Helv),
            font_size: parsed_da.font_size.unwrap_or(12.0),
            text_color: parsed_da.text_color.unwrap_or([0.0, 0.0, 0.0]),
            rotation,
        })
    }

    fn has_non_empty_value(&self, widget: ObjectId) -> Result<bool, DocumentIoFailure> {
        let Some(v) = self.inherited(widget, b"V")? else {
            return Ok(false);
        };
        Ok(match v {
            Object::String(bytes, _) => !bytes.is_empty(),
            Object::Array(items) => !items.is_empty(),
            Object::Name(name) => !name.is_empty() && name != b"Off",
            _ => false,
        })
    }

    /// Checkbox veya Radio widget'ının `/AP /N` sözlüğündeki `Off` dışındaki açık durum adını okur.
    fn on_state_name(&self, widget: ObjectId, fallback: &str) -> Result<String, DocumentIoFailure> {
        let dict = self.dict(widget)?;
        let Some(n_dict) = dict
            .get(b"AP")
            .ok()
            .and_then(|ap| self.resolve(ap).ok())
            .and_then(|ap| ap.as_dict().ok())
            .and_then(|ap| ap.get(b"N").ok())
            .and_then(|n| self.resolve(n).ok())
            .and_then(|n| n.as_dict().ok())
        else {
            return Ok(fallback.to_string());
        };
        for (key, _) in n_dict.iter() {
            if key != b"Off" {
                if let Ok(name) = std::str::from_utf8(key) {
                    if !name.is_empty() {
                        return Ok(name.to_string());
                    }
                }
            }
        }
        Ok(fallback.to_string())
    }

    fn build_widget_ap(
        &mut self,
        kind: FormFieldKind,
        rect: [f32; 4],
        app: &ResolvedAppearance,
        bare: bool,
        on_state: &str,
    ) -> Result<Option<Dictionary>, DocumentIoFailure> {
        let (rect_w, rect_h) = ((rect[2] - rect[0]).abs(), (rect[3] - rect[1]).abs());
        if rect_w <= 0.0 || rect_h <= 0.0 {
            return Ok(None);
        }
        let (vis_w, vis_h, _) = visual_dims_and_matrix(rect_w, rect_h, app.rotation);
        match kind {
            FormFieldKind::Text | FormFieldKind::ComboBox | FormFieldKind::ListBox => {
                let content = if bare {
                    "/Tx BMC EMC".to_string()
                } else {
                    draw_box(vis_w, vis_h, app, true)
                };
                let ap =
                    self.appearance_stream(rect_w, rect_h, app.rotation, app.font_family, content)?;
                Ok(Some(dictionary! { "N" => ap }))
            }
            FormFieldKind::PushButton => {
                let content = push_button_appearance(vis_w, vis_h, app);
                let ap =
                    self.appearance_stream(rect_w, rect_h, app.rotation, app.font_family, content)?;
                Ok(Some(dictionary! { "N" => ap }))
            }
            FormFieldKind::Signature => {
                let content = signature_appearance(vis_w, vis_h, app);
                let ap =
                    self.appearance_stream(rect_w, rect_h, app.rotation, app.font_family, content)?;
                Ok(Some(dictionary! { "N" => ap }))
            }
            FormFieldKind::Checkbox => {
                let on_content = checkbox_on(vis_w, vis_h, app, bare);
                let off_content = if bare {
                    String::new()
                } else {
                    draw_box(vis_w, vis_h, app, false)
                };
                let on = self.appearance_stream(
                    rect_w,
                    rect_h,
                    app.rotation,
                    FormFontFamily::Helv,
                    on_content,
                )?;
                let off = self.appearance_stream(
                    rect_w,
                    rect_h,
                    app.rotation,
                    FormFontFamily::Helv,
                    off_content,
                )?;
                Ok(Some(dictionary! {
                    "N" => dictionary! { on_state.as_bytes().to_vec() => on, "Off" => off }
                }))
            }
            FormFieldKind::RadioButton => {
                let on = self.appearance_stream(
                    rect_w,
                    rect_h,
                    app.rotation,
                    FormFontFamily::Helv,
                    radio_on(vis_w, vis_h, app),
                )?;
                let off = self.appearance_stream(
                    rect_w,
                    rect_h,
                    app.rotation,
                    FormFontFamily::Helv,
                    radio_off(vis_w, vis_h, app),
                )?;
                Ok(Some(dictionary! {
                    "N" => dictionary! { on_state.as_bytes().to_vec() => on, "Off" => off }
                }))
            }
            FormFieldKind::Unknown => Ok(None),
        }
    }

    fn add_field(
        &mut self,
        page: ObjectId,
        rect: [f32; 4],
        field: &NewField,
        name: Option<&str>,
        names: &mut HashSet<String>,
        style: FieldStyle,
    ) -> Result<String, DocumentIoFailure> {
        self.ensure_acroform()?;
        let catalog = self.catalog_id()?;
        let rotation = normalize_rotation(i64::from(style.rotation));
        let app = if style.bare {
            ResolvedAppearance::bare(rotation)
        } else if matches!(field, NewField::PushButton { .. }) {
            ResolvedAppearance::default_push_button(rotation)
        } else {
            ResolvedAppearance::default_box(rotation)
        };

        let mut mk = Dictionary::new();
        if let Some(bc) = app.border_color {
            mk.set("BC", rgb_array(bc));
        }
        if let Some(bg) = app.fill_color {
            mk.set("BG", rgb_array(bg));
        }
        if rotation != 0 {
            mk.set("R", i64::from(rotation));
        }

        let mut widget = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Rect" => rect_object(rect),
            "F" => ANNOT_PRINT,
            "P" => page,
            "MK" => mk,
        };
        if !style.bare {
            widget.set("BS", dictionary! { "W" => 1, "S" => "S" });
        }

        if let NewField::Radio { group, export } = field {
            if let Some(ap) =
                self.build_widget_ap(FormFieldKind::RadioButton, rect, &app, false, export)?
            {
                widget.set("AP", ap);
            }
            widget.set("AS", "Off");
            widget.set("DA", text_string("/ZaDb 0 Tf 0 g"));
            if let Some(mk) = widget
                .get_mut(b"MK")
                .ok()
                .and_then(|mk| mk.as_dict_mut().ok())
            {
                mk.set("CA", text_string("l"));
            }
            let existing = self.find_radio_group(group)?;
            let parent = match existing {
                Some(parent) => parent,
                None => {
                    if names.contains(group) {
                        return Err(DocumentIoFailure::preflight(format!(
                            "'{group}' adında radio olmayan bir alan zaten var"
                        )));
                    }
                    let parent = self.add(dictionary! {
                        "FT" => "Btn", "T" => text_string(group), "Ff" => FF_RADIO | FF_NO_TOGGLE_TO_OFF,
                        "V" => "Off", "Kids" => Object::Array(Vec::new()), "DA" => text_string("/ZaDb 0 Tf 0 g"),
                    });
                    self.edit_array(catalog, &[b"AcroForm"], b"Fields", &mut |fields| {
                        fields.push(Object::Reference(parent));
                    })?;
                    names.insert(group.clone());
                    parent
                }
            };
            widget.set("Parent", parent);
            let widget = self.add(widget);
            self.edit_array(parent, &[], b"Kids", &mut |kids| {
                kids.push(Object::Reference(widget))
            })?;
            self.edit_array(page, &[], b"Annots", &mut |annots| {
                annots.push(Object::Reference(widget))
            })?;
            return Ok(group.clone());
        }

        let full_name = match name {
            Some(name) => {
                if names.contains(name) {
                    return Err(DocumentIoFailure::preflight(format!(
                        "'{name}' adında bir alan zaten var"
                    )));
                }
                name.to_string()
            }
            None => default_name(field, names),
        };
        widget.set("T", text_string(&full_name));
        match field {
            NewField::Text { multiline } => {
                widget.set("FT", "Tx");
                widget.set("DA", text_string("/Helv 12 Tf 0 g"));
                if *multiline {
                    widget.set("Ff", FF_MULTILINE);
                }
                if let Some(cells) = style.comb {
                    widget.set("Ff", FF_COMB);
                    widget.set("MaxLen", i64::from(cells));
                }
                if let Some(ap) =
                    self.build_widget_ap(FormFieldKind::Text, rect, &app, style.bare, "")?
                {
                    widget.set("AP", ap);
                }
            }
            NewField::Date { format } => {
                widget.set("FT", "Tx");
                widget.set("DA", text_string("/Helv 12 Tf 0 g"));
                widget.set("AA", date_aa_dict(format)?);
                if let Some(ap) =
                    self.build_widget_ap(FormFieldKind::Text, rect, &app, style.bare, "")?
                {
                    widget.set("AP", ap);
                }
            }
            NewField::Checkbox {} => {
                widget.set("FT", "Btn");
                widget.set("V", "Off");
                widget.set("AS", "Off");
                widget.set("DA", text_string("/ZaDb 0 Tf 0 g"));
                if let Some(mk) = widget
                    .get_mut(b"MK")
                    .ok()
                    .and_then(|mk| mk.as_dict_mut().ok())
                {
                    mk.set("CA", text_string("4"));
                }
                if let Some(ap) =
                    self.build_widget_ap(FormFieldKind::Checkbox, rect, &app, style.bare, "Yes")?
                {
                    widget.set("AP", ap);
                }
            }
            NewField::Combo { options, editable } => {
                widget.set("FT", "Ch");
                widget.set("Ff", FF_COMBO | if *editable { FF_EDIT } else { 0 });
                widget.set(
                    "Opt",
                    Object::Array(options.iter().map(|option| text_string(option)).collect()),
                );
                widget.set("DA", text_string("/Helv 12 Tf 0 g"));
                if let Some(ap) =
                    self.build_widget_ap(FormFieldKind::ComboBox, rect, &app, style.bare, "")?
                {
                    widget.set("AP", ap);
                }
            }
            NewField::List { options, multi } => {
                widget.set("FT", "Ch");
                if *multi {
                    widget.set("Ff", FF_MULTI_SELECT);
                }
                widget.set(
                    "Opt",
                    Object::Array(options.iter().map(|option| text_string(option)).collect()),
                );
                widget.set("DA", text_string("/Helv 12 Tf 0 g"));
                if let Some(ap) =
                    self.build_widget_ap(FormFieldKind::ListBox, rect, &app, style.bare, "")?
                {
                    widget.set("AP", ap);
                }
            }
            NewField::PushButton { caption } => {
                widget.set("FT", "Btn");
                widget.set("Ff", FF_PUSHBUTTON);
                widget.set("DA", text_string("/Helv 12 Tf 0 g"));
                if let Some(mk) = widget
                    .get_mut(b"MK")
                    .ok()
                    .and_then(|mk| mk.as_dict_mut().ok())
                {
                    mk.set("CA", text_string(caption));
                }
                if let Some(ap) =
                    self.build_widget_ap(FormFieldKind::PushButton, rect, &app, false, "")?
                {
                    widget.set("AP", ap);
                }
            }
            NewField::Signature {} => {
                widget.set("FT", "Sig");
                widget.set("DA", text_string("/Helv 12 Tf 0 g"));
                if let Some(ap) =
                    self.build_widget_ap(FormFieldKind::Signature, rect, &app, false, "")?
                {
                    widget.set("AP", ap);
                }
            }
            NewField::Radio { .. } => unreachable!("handled above"),
        }
        let widget = self.add(widget);
        self.edit_array(catalog, &[b"AcroForm"], b"Fields", &mut |fields| {
            fields.push(Object::Reference(widget))
        })?;
        self.edit_array(page, &[], b"Annots", &mut |annots| {
            annots.push(Object::Reference(widget))
        })?;
        names.insert(full_name.clone());
        Ok(full_name)
    }

    /// Üst düzeyde `group` adını taşıyan radio alanı.
    fn find_radio_group(&self, group: &str) -> Result<Option<ObjectId>, DocumentIoFailure> {
        let Ok(fields) = self.acroform()?.get(b"Fields").cloned() else {
            return Ok(None);
        };
        for field in self
            .resolve(&fields)?
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let Ok(id) = field.as_reference() else {
                continue;
            };
            let Ok(dict) = self.dict(id) else { continue };
            let is_group = dict.has(b"Kids")
                && dict
                    .get(b"T")
                    .ok()
                    .and_then(|title| title.as_str().ok())
                    .map(decode_text)
                    .as_deref()
                    == Some(group);
            if is_group {
                let flags = dict.get(b"Ff").and_then(Object::as_i64).unwrap_or(0);
                if dict.get(b"FT").and_then(Object::as_name).ok() == Some(b"Btn".as_slice())
                    && flags & FF_RADIO != 0
                {
                    return Ok(Some(id));
                }
                return Err(DocumentIoFailure::preflight(format!(
                    "'{group}' adında radio olmayan bir alan zaten var"
                )));
            }
        }
        Ok(None)
    }

    /// Widget'ı siler; alanın tamamı da kaldırıldıysa `true` döner.
    fn delete_widget(
        &mut self,
        page: ObjectId,
        target: &Target,
    ) -> Result<bool, DocumentIoFailure> {
        let widget = target.widget;
        let catalog = self.catalog_id()?;
        let remove = |list: &mut Vec<Object>, id: ObjectId| {
            list.retain(|entry| entry.as_reference().ok() != Some(id));
        };
        self.edit_array(page, &[], b"Annots", &mut |annots| remove(annots, widget))?;
        if target.field == widget {
            // Alan ile widget aynı nesne: alanı üstünden ya da /Fields'ten çıkar.
            match self
                .dict(widget)?
                .get(b"Parent")
                .and_then(Object::as_reference)
            {
                Ok(parent) => {
                    self.edit_array(parent, &[], b"Kids", &mut |kids| remove(kids, widget))?
                }
                Err(_) => self.edit_array(catalog, &[b"AcroForm"], b"Fields", &mut |fields| {
                    remove(fields, widget)
                })?,
            }
            return Ok(true);
        }
        // Widget, alanın çocuğu: alanın son widget'ıysa alan da kalkar.
        let field = target.field;
        let mut remaining = 0;
        self.edit_array(field, &[], b"Kids", &mut |kids| {
            remove(kids, widget);
            remaining = kids.len();
        })?;
        if remaining == 0 {
            match self
                .dict(field)?
                .get(b"Parent")
                .and_then(Object::as_reference)
            {
                Ok(parent) => {
                    self.edit_array(parent, &[], b"Kids", &mut |kids| remove(kids, field))?
                }
                Err(_) => self.edit_array(catalog, &[b"AcroForm"], b"Fields", &mut |fields| {
                    remove(fields, field)
                })?,
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn set_props(
        &mut self,
        target: &Target,
        props: &FieldPropsPatch,
        names: &mut HashSet<String>,
    ) -> Result<String, DocumentIoFailure> {
        let is_text = target.kind == FormFieldKind::Text;
        let is_choice = matches!(
            target.kind,
            FormFieldKind::ComboBox | FormFieldKind::ListBox
        );
        let is_button = target.kind == FormFieldKind::PushButton;
        if props.multiline.is_some() && !is_text {
            return Err(DocumentIoFailure::preflight(
                "Çok satırlı yalnız metin alanlarında ayarlanabilir",
            ));
        }
        if props.max_len.is_some() && !is_text {
            return Err(DocumentIoFailure::preflight(
                "En fazla karakter yalnız metin alanlarında ayarlanabilir",
            ));
        }
        if props.date_format.is_some() && !is_text {
            return Err(DocumentIoFailure::preflight(
                "Tarih biçimi yalnız metin alanlarında ayarlanabilir",
            ));
        }
        if props.options.is_some() && !is_choice {
            return Err(DocumentIoFailure::preflight(
                "Seçenekler yalnız liste ve açılır kutularda ayarlanabilir",
            ));
        }
        if props.caption.is_some() && !is_button {
            return Err(DocumentIoFailure::preflight(
                "Düğme başlığı yalnız düğme (PushButton) alanlarında ayarlanabilir",
            ));
        }

        let mut full_name = target.full_name.clone();
        if let Some(name) = &props.name {
            let prefix = target
                .full_name
                .rsplit_once('.')
                .map(|(prefix, _)| format!("{prefix}."))
                .unwrap_or_default();
            let renamed = format!("{prefix}{name}");
            if renamed != target.full_name {
                if names.contains(&renamed) {
                    return Err(DocumentIoFailure::preflight(format!(
                        "'{renamed}' adında bir alan zaten var"
                    )));
                }
                names.remove(&target.full_name);
                names.insert(renamed.clone());
                full_name = renamed;
            }
        }
        let current_flags = self
            .inherited(target.field, b"Ff")?
            .and_then(|value| value.as_i64().ok())
            .unwrap_or(0);
        let mut flags = current_flags;
        for (value, bit) in [
            (props.required, FF_REQUIRED),
            (props.read_only, FF_READ_ONLY),
            (props.multiline, FF_MULTILINE),
        ] {
            match value {
                Some(true) => flags |= bit,
                Some(false) => flags &= !bit,
                None => {}
            }
        }

        let has_field_changes = props.name.is_some()
            || props.tooltip.is_some()
            || flags != current_flags
            || props.max_len.is_some()
            || props.options.is_some();
        if has_field_changes {
            self.edit(target.field, |field| {
                if let Some(name) = &props.name {
                    field.set("T", text_string(name));
                }
                if let Some(tooltip) = &props.tooltip {
                    if tooltip.is_empty() {
                        field.remove(b"TU");
                    } else {
                        field.set("TU", text_string(tooltip));
                    }
                }
                if flags != current_flags {
                    field.set("Ff", flags);
                }
                if let Some(max_len) = props.max_len {
                    if max_len == 0 {
                        field.remove(b"MaxLen");
                    } else {
                        field.set("MaxLen", i64::from(max_len));
                    }
                }
                if let Some(options) = &props.options {
                    field.set(
                        "Opt",
                        Object::Array(options.iter().map(|option| text_string(option)).collect()),
                    );
                }
                Ok(())
            })?;
        }

        if let Some(date_format) = &props.date_format {
            self.set_date_format(target.field, date_format)?;
        }

        if let Some(caption) = &props.caption {
            let caption = caption.clone();
            self.edit_path(target.widget, &[b"MK"], &mut |mk| {
                if caption.is_empty() {
                    mk.remove(b"CA");
                } else {
                    mk.set("CA", text_string(&caption));
                }
                Ok(())
            })?;
        }

        if let Some(appearance) = &props.appearance {
            self.apply_appearance_patch(target, appearance)?;
        }

        Ok(full_name)
    }

    fn set_date_format(&mut self, field: ObjectId, format: &str) -> Result<(), DocumentIoFailure> {
        if format.is_empty() {
            let aa_ref = self
                .dict(field)?
                .get(b"AA")
                .ok()
                .and_then(|obj| obj.as_reference().ok());
            let mut is_empty = false;
            if let Some(aa_id) = aa_ref {
                self.edit(aa_id, |aa| {
                    aa.remove(b"F");
                    aa.remove(b"K");
                    is_empty = aa.is_empty();
                    Ok(())
                })?;
                if is_empty {
                    self.edit(field, |dict| {
                        dict.remove(b"AA");
                        Ok(())
                    })?;
                }
            } else if self.dict(field)?.has(b"AA") {
                self.edit(field, |dict| {
                    if let Ok(aa) = dict.get_mut(b"AA").and_then(Object::as_dict_mut) {
                        aa.remove(b"F");
                        aa.remove(b"K");
                        is_empty = aa.is_empty();
                    }
                    if is_empty {
                        dict.remove(b"AA");
                    }
                    Ok(())
                })?;
            }
            return Ok(());
        }
        let actions = date_aa_dict(format)?;
        let f_action = actions.get(b"F").expect("F action").clone();
        let k_action = actions.get(b"K").expect("K action").clone();
        self.edit_path(field, &[b"AA"], &mut |aa| {
            aa.set("F", f_action.clone());
            aa.set("K", k_action.clone());
            Ok(())
        })
    }

    fn apply_appearance_patch(
        &mut self,
        target: &Target,
        patch: &FieldAppearancePatch,
    ) -> Result<(), DocumentIoFailure> {
        self.ensure_acroform()?;
        let mut resolved = self.read_resolved_appearance(target.widget)?;

        if let Some(bc) = &patch.border_color {
            resolved.border_color = if bc.is_empty() {
                None
            } else {
                parse_hex_color(bc)
            };
        }
        if let Some(bg) = &patch.fill_color {
            resolved.fill_color = if bg.is_empty() {
                None
            } else {
                parse_hex_color(bg)
            };
        }
        if let Some(w) = patch.border_width {
            resolved.border_width = w;
        }
        if let Some(s) = patch.border_style {
            resolved.border_style = s;
        }
        if let Some(font) = patch.font_family {
            resolved.font_family = font;
        }
        if let Some(size) = patch.font_size {
            resolved.font_size = size;
        }
        if let Some(tc) = &patch.text_color {
            if let Some(rgb) = parse_hex_color(tc) {
                resolved.text_color = rgb;
            }
        }

        // /MK (BC / BG; /R ve /CA korunur)
        if patch.border_color.is_some() || patch.fill_color.is_some() {
            let bc_patch = patch.border_color.is_some();
            let bg_patch = patch.fill_color.is_some();
            let bc = resolved.border_color;
            let bg = resolved.fill_color;
            self.edit_path(target.widget, &[b"MK"], &mut |mk| {
                if bc_patch {
                    match bc {
                        Some(rgb) => mk.set("BC", rgb_array(rgb)),
                        None => {
                            mk.remove(b"BC");
                        }
                    }
                }
                if bg_patch {
                    match bg {
                        Some(rgb) => mk.set("BG", rgb_array(rgb)),
                        None => {
                            mk.remove(b"BG");
                        }
                    }
                }
                Ok(())
            })?;
        }

        // /BS (W / S / D)
        if patch.border_width.is_some() || patch.border_style.is_some() {
            let w_patch = patch.border_width;
            let s_patch = patch.border_style;
            self.edit_path(target.widget, &[b"BS"], &mut |bs| {
                if let Some(w) = w_patch {
                    bs.set("W", Object::Real(w));
                }
                if let Some(s) = s_patch {
                    bs.set("S", s.pdf_name());
                    if s == FormBorderStyle::Dashed {
                        bs.set("D", Object::Array(vec![Object::Integer(3)]));
                    } else {
                        bs.remove(b"D");
                    }
                }
                Ok(())
            })?;
        }

        // /DA (font / size / text_color)
        if patch.font_family.is_some() || patch.font_size.is_some() || patch.text_color.is_some() {
            self.ensure_font(resolved.font_family)?;
            let da = format_da_string(
                resolved.font_family,
                resolved.font_size,
                resolved.text_color,
            );
            self.edit(target.widget, |widget| {
                widget.set("DA", text_string(&da));
                Ok(())
            })?;
        }

        // /AP /N yenileme (veya dolu metin/seçim alanında /AP kaldırma)
        let is_text_or_choice = matches!(
            target.kind,
            FormFieldKind::Text | FormFieldKind::ComboBox | FormFieldKind::ListBox
        );
        if is_text_or_choice && self.has_non_empty_value(target.widget)? {
            self.edit(target.widget, |widget| {
                widget.remove(b"AP");
                Ok(())
            })?;
            return Ok(());
        }

        if let Ok(rect) = self.widget_rect(target.widget) {
            let fallback_on = match target.kind {
                FormFieldKind::Checkbox => "Yes",
                FormFieldKind::RadioButton => "Choice1",
                _ => "",
            };
            let on_state = self.on_state_name(target.widget, fallback_on)?;
            if let Some(ap) =
                self.build_widget_ap(target.kind, rect, &resolved, false, &on_state)?
            {
                self.edit(target.widget, |widget| {
                    widget.set("AP", ap);
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    fn duplicate_widget(
        &mut self,
        target: &Target,
        target_specs: &[(u32, ObjectId, [f32; 4], u16)],
        naming: DuplicateNaming,
        names: &mut HashSet<String>,
    ) -> Result<Vec<(u32, String)>, DocumentIoFailure> {
        self.ensure_acroform()?;
        let catalog = self.catalog_id()?;
        let source_widget = self.dict(target.widget)?;
        let base_appearance = self.read_resolved_appearance(target.widget)?;
        self.ensure_font(base_appearance.font_family)?;

        let source_mk = source_widget
            .get(b"MK")
            .ok()
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| obj.as_dict().ok())
            .cloned()
            .unwrap_or_default();
        let source_bs = source_widget
            .get(b"BS")
            .ok()
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| obj.as_dict().ok())
            .cloned();
        let source_annot_flags = source_widget
            .get(b"F")
            .ok()
            .and_then(|obj| self.resolve(obj).ok())
            .and_then(|obj| obj.as_i64().ok())
            .unwrap_or(ANNOT_PRINT);
        let source_widget_da = source_widget
            .get(b"DA")
            .ok()
            .and_then(|obj| self.resolve(obj).ok())
            .cloned();
        let fallback_on = match target.kind {
            FormFieldKind::Checkbox => "Yes",
            FormFieldKind::RadioButton => "Choice1",
            _ => "",
        };
        let on_state = self.on_state_name(target.widget, fallback_on)?;

        let mut created = Vec::with_capacity(target_specs.len());

        match naming {
            DuplicateNaming::Unique => {
                let partial = target
                    .full_name
                    .rsplit('.')
                    .next()
                    .unwrap_or(&target.full_name);
                let inherited_ft = self.inherited(target.widget, b"FT")?;
                let inherited_ff = self.inherited(target.widget, b"Ff")?;
                let inherited_da = self.inherited(target.widget, b"DA")?;
                let inherited_tu = self.inherited(target.widget, b"TU")?;
                let inherited_max_len = self.inherited(target.widget, b"MaxLen")?;
                let inherited_opt = self.inherited(target.widget, b"Opt")?;
                let inherited_aa = self.inherited(target.widget, b"AA")?;
                let inherited_q = self.inherited(target.widget, b"Q")?;
                let is_bare = base_appearance.border_color.is_none()
                    && base_appearance.fill_color.is_none()
                    && source_bs.is_none();

                for &(target_page, target_page_id, target_rect, target_rotation) in target_specs {
                    let rot = normalize_rotation(i64::from(target_rotation));
                    let new_name = unique_duplicate_name(partial, target_page + 1, names);
                    let mut app = base_appearance;
                    app.rotation = rot;

                    let mut mk = source_mk.clone();
                    if rot != 0 {
                        mk.set("R", i64::from(rot));
                    } else {
                        mk.remove(b"R");
                    }

                    let mut dup = dictionary! {
                        "Type" => "Annot",
                        "Subtype" => "Widget",
                        "Rect" => rect_object(target_rect),
                        "F" => source_annot_flags,
                        "P" => target_page_id,
                        "MK" => mk,
                    };
                    if let Some(bs) = &source_bs {
                        dup.set("BS", bs.clone());
                    }

                    if target.kind == FormFieldKind::RadioButton {
                        let ff = inherited_ff
                            .as_ref()
                            .and_then(|v| v.as_i64().ok())
                            .unwrap_or(FF_RADIO | FF_NO_TOGGLE_TO_OFF)
                            | FF_RADIO;
                        let mut parent_dict = dictionary! {
                            "FT" => "Btn",
                            "T" => text_string(&new_name),
                            "Ff" => ff,
                            "V" => "Off",
                            "Kids" => Object::Array(Vec::new()),
                            "DA" => inherited_da.clone().unwrap_or_else(|| text_string("/ZaDb 0 Tf 0 g")),
                        };
                        if let Some(tu) = &inherited_tu {
                            parent_dict.set("TU", tu.clone());
                        }
                        let parent_id = self.add(parent_dict);
                        self.edit_array(catalog, &[b"AcroForm"], b"Fields", &mut |fields| {
                            fields.push(Object::Reference(parent_id));
                        })?;

                        dup.set("Parent", parent_id);
                        dup.set("AS", "Off");
                        if let Some(da) = &source_widget_da {
                            dup.set("DA", da.clone());
                        } else if let Some(da) = &inherited_da {
                            dup.set("DA", da.clone());
                        }
                        if let Some(ap) = self.build_widget_ap(
                            FormFieldKind::RadioButton,
                            target_rect,
                            &app,
                            false,
                            &on_state,
                        )? {
                            dup.set("AP", ap);
                        }
                        let dup_id = self.add(dup);
                        self.edit_array(parent_id, &[], b"Kids", &mut |kids| {
                            kids.push(Object::Reference(dup_id));
                        })?;
                        self.edit_array(target_page_id, &[], b"Annots", &mut |annots| {
                            annots.push(Object::Reference(dup_id));
                        })?;
                    } else {
                        if let Some(ft) = &inherited_ft {
                            dup.set("FT", ft.clone());
                        }
                        dup.set("T", text_string(&new_name));
                        if let Some(ff) = &inherited_ff {
                            dup.set("Ff", ff.clone());
                        }
                        if let Some(da) = &inherited_da {
                            dup.set("DA", da.clone());
                        }
                        if let Some(tu) = &inherited_tu {
                            dup.set("TU", tu.clone());
                        }
                        if let Some(max_len) = &inherited_max_len {
                            dup.set("MaxLen", max_len.clone());
                        }
                        if let Some(opt) = &inherited_opt {
                            dup.set("Opt", opt.clone());
                        }
                        if let Some(aa) = &inherited_aa {
                            dup.set("AA", aa.clone());
                        }
                        if let Some(q) = &inherited_q {
                            dup.set("Q", q.clone());
                        }
                        if target.kind == FormFieldKind::Checkbox {
                            dup.set("V", "Off");
                            dup.set("AS", "Off");
                        }
                        if let Some(ap) = self.build_widget_ap(
                            target.kind,
                            target_rect,
                            &app,
                            is_bare,
                            &on_state,
                        )? {
                            dup.set("AP", ap);
                        }
                        let dup_id = self.add(dup);
                        self.edit_array(catalog, &[b"AcroForm"], b"Fields", &mut |fields| {
                            fields.push(Object::Reference(dup_id));
                        })?;
                        self.edit_array(target_page_id, &[], b"Annots", &mut |annots| {
                            annots.push(Object::Reference(dup_id));
                        })?;
                    }

                    names.insert(new_name.clone());
                    created.push((target_page, new_name));
                }
            }
            DuplicateNaming::Linked => {
                let parent_id = if target.widget == target.field {
                    self.promote_merged_widget_to_parent(target.widget)?
                } else {
                    target.field
                };

                let parent_v = self.inherited(parent_id, b"V")?;
                let has_non_empty_v = self.has_non_empty_value(parent_id)?;
                let is_bare = base_appearance.border_color.is_none()
                    && base_appearance.fill_color.is_none()
                    && source_bs.is_none();

                for &(target_page, target_page_id, target_rect, target_rotation) in target_specs {
                    let rot = normalize_rotation(i64::from(target_rotation));
                    let mut app = base_appearance;
                    app.rotation = rot;

                    let mut mk = source_mk.clone();
                    if rot != 0 {
                        mk.set("R", i64::from(rot));
                    } else {
                        mk.remove(b"R");
                    }

                    let mut dup = dictionary! {
                        "Type" => "Annot",
                        "Subtype" => "Widget",
                        "Rect" => rect_object(target_rect),
                        "F" => source_annot_flags,
                        "P" => target_page_id,
                        "Parent" => parent_id,
                        "MK" => mk,
                    };
                    if let Some(bs) = &source_bs {
                        dup.set("BS", bs.clone());
                    }
                    if let Some(da) = &source_widget_da {
                        dup.set("DA", da.clone());
                    }

                    match target.kind {
                        FormFieldKind::Checkbox | FormFieldKind::RadioButton => {
                            let is_on = parent_v
                                .as_ref()
                                .and_then(|v| v.as_name().ok())
                                .is_some_and(|name| name == on_state.as_bytes());
                            if is_on {
                                dup.set("AS", Object::Name(on_state.as_bytes().to_vec()));
                            } else {
                                dup.set("AS", "Off");
                            }
                            if let Some(ap) = self.build_widget_ap(
                                target.kind,
                                target_rect,
                                &app,
                                target.kind == FormFieldKind::Checkbox && is_bare,
                                &on_state,
                            )? {
                                dup.set("AP", ap);
                            }
                        }
                        FormFieldKind::Text | FormFieldKind::ComboBox | FormFieldKind::ListBox => {
                            if !has_non_empty_v {
                                if let Some(ap) = self.build_widget_ap(
                                    target.kind,
                                    target_rect,
                                    &app,
                                    is_bare,
                                    "",
                                )? {
                                    dup.set("AP", ap);
                                }
                            }
                        }
                        FormFieldKind::PushButton => {
                            if let Some(ap) = self.build_widget_ap(
                                FormFieldKind::PushButton,
                                target_rect,
                                &app,
                                false,
                                "",
                            )? {
                                dup.set("AP", ap);
                            }
                        }
                        FormFieldKind::Signature | FormFieldKind::Unknown => {
                            unreachable!("rejected earlier")
                        }
                    }

                    let dup_id = self.add(dup);
                    self.edit_array(parent_id, &[], b"Kids", &mut |kids| {
                        kids.push(Object::Reference(dup_id));
                    })?;
                    self.edit_array(target_page_id, &[], b"Annots", &mut |annots| {
                        annots.push(Object::Reference(dup_id));
                    })?;
                    created.push((target_page, target.full_name.clone()));
                }
            }
        }

        Ok(created)
    }

    /// Birleşik widget+alan nesnesini artımlı olarak üst alan (`/Kids: [widget]`) + çocuk
    /// widget (`/Parent: parent`) yapısına yükseltir.
    fn promote_merged_widget_to_parent(
        &mut self,
        widget_id: ObjectId,
    ) -> Result<ObjectId, DocumentIoFailure> {
        let catalog = self.catalog_id()?;
        let source = self.dict(widget_id)?;
        let grandparent = source.get(b"Parent").and_then(Object::as_reference).ok();

        const FIELD_KEYS: &[&[u8]] = &[
            b"FT", b"T", b"Ff", b"TU", b"V", b"DV", b"MaxLen", b"Opt", b"AA", b"Q", b"DA", b"TM",
            b"RV",
        ];
        const WIDGET_STRIP_KEYS: &[&[u8]] = &[
            b"FT", b"T", b"Ff", b"TU", b"V", b"DV", b"MaxLen", b"Opt", b"AA", b"Q", b"TM", b"RV",
        ];

        let mut parent = Dictionary::new();
        for &key in FIELD_KEYS {
            if let Ok(value) = source.get(key) {
                parent.set(key.to_vec(), value.clone());
            }
        }
        if let Some(gp) = grandparent {
            parent.set("Parent", gp);
        }
        parent.set("Kids", Object::Array(vec![Object::Reference(widget_id)]));
        let parent_id = self.add(parent);

        self.edit(widget_id, |widget| {
            for &key in WIDGET_STRIP_KEYS {
                widget.remove(key);
            }
            widget.set("Parent", parent_id);
            Ok(())
        })?;

        let mut replaced = false;
        let replace = |list: &mut Vec<Object>, old_id: ObjectId, new_id: ObjectId| -> bool {
            let mut found = false;
            for entry in list.iter_mut() {
                if entry.as_reference().ok() == Some(old_id) {
                    *entry = Object::Reference(new_id);
                    found = true;
                }
            }
            found
        };

        if let Some(gp) = grandparent {
            self.edit_array(gp, &[], b"Kids", &mut |kids| {
                replaced = replace(kids, widget_id, parent_id);
            })?;
        } else {
            self.edit_array(catalog, &[b"AcroForm"], b"Fields", &mut |fields| {
                replaced = replace(fields, widget_id, parent_id);
                if !replaced {
                    fields.push(Object::Reference(parent_id));
                }
            })?;
        }
        Ok(parent_id)
    }

    fn set_page_tab_order(
        &mut self,
        page_id: ObjectId,
        tab_order: Option<PageTabOrder>,
    ) -> Result<(), DocumentIoFailure> {
        self.edit(page_id, |page| {
            match tab_order {
                Some(order) => page.set("Tabs", order.pdf_name()),
                None => {
                    page.remove(b"Tabs");
                }
            }
            Ok(())
        })
    }

    /// Sayfanın `/Annots` dizisinde yalnız form widget yuvalarını yerinde permüte eder;
    /// widget olmayan açıklamaların indeksleri değişmez.
    fn reorder_page_widgets(
        &mut self,
        page_id: ObjectId,
        current_widgets: &[FormWidgetData],
        requested_indices: &[u32],
    ) -> Result<Vec<String>, DocumentIoFailure> {
        let current_slots: Vec<u32> = current_widgets.iter().map(|w| w.annot_index).collect();
        let current_set: HashSet<u32> = current_slots.iter().copied().collect();
        let requested_set: HashSet<u32> = requested_indices.iter().copied().collect();
        if current_slots.len() != requested_indices.len() || current_set != requested_set {
            return Err(DocumentIoFailure::preflight(
                "Widget sırası sayfadaki mevcut form widget'larının tam permütasyonu olmalıdır",
            ));
        }

        let name_by_index: BTreeMap<u32, &str> = current_widgets
            .iter()
            .map(|w| (w.annot_index, w.field_name.as_str()))
            .collect();
        let expected_names: Vec<String> = requested_indices
            .iter()
            .map(|idx| name_by_index[idx].to_string())
            .collect();

        let page_dict = self.dict(page_id)?;
        let annots = match page_dict.get(b"Annots") {
            Ok(obj) => self.resolve(obj)?.as_array().cloned().unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        for &idx in &current_slots {
            if (idx as usize) >= annots.len() {
                return Err(DocumentIoFailure::preflight(format!(
                    "Annotation {idx} sayfanın /Annots dizisinde bulunamadı"
                )));
            }
        }

        let reordered: Vec<Object> = requested_indices
            .iter()
            .map(|&idx| annots[idx as usize].clone())
            .collect();

        self.edit_array(page_id, &[], b"Annots", &mut |list| {
            for (&slot, entry) in current_slots.iter().zip(reordered.iter()) {
                if let Some(target) = list.get_mut(slot as usize) {
                    *target = entry.clone();
                }
            }
        })?;

        Ok(expected_names)
    }
}

fn date_aa_dict(format: &str) -> Result<Dictionary, DocumentIoFailure> {
    let (format_js, keystroke_js) = af::format_js(&af::Format::Date(format.to_string()))
        .ok_or_else(|| DocumentIoFailure::preflight("Geçersiz tarih biçimi"))?;
    Ok(dictionary! {
        "F" => dictionary! {
            "Type" => "Action",
            "S" => "JavaScript",
            "JS" => text_string(&format_js),
        },
        "K" => dictionary! {
            "Type" => "Action",
            "S" => "JavaScript",
            "JS" => text_string(&keystroke_js),
        },
    })
}

fn rgb_array(rgb: [f32; 3]) -> Object {
    Object::Array(
        rgb.iter()
            .map(|v| Object::Real(v.clamp(0.0, 1.0)))
            .collect(),
    )
}

/// ISO 32000-1 §12.5.6.19: `/MK /R` için görsel `(vis_w, vis_h)` ve Form XObject `/Matrix`.
pub(crate) fn visual_dims_and_matrix(
    rect_w: f32,
    rect_h: f32,
    rotation: u16,
) -> (f32, f32, Option<[f32; 6]>) {
    match rotation {
        90 => {
            let (vis_w, vis_h) = (rect_h, rect_w);
            (vis_w, vis_h, Some([0.0, 1.0, -1.0, 0.0, vis_h, 0.0]))
        }
        180 => {
            let (vis_w, vis_h) = (rect_w, rect_h);
            (vis_w, vis_h, Some([-1.0, 0.0, 0.0, -1.0, vis_w, vis_h]))
        }
        270 => {
            let (vis_w, vis_h) = (rect_h, rect_w);
            (vis_w, vis_h, Some([0.0, -1.0, 1.0, 0.0, 0.0, vis_w]))
        }
        _ => (rect_w, rect_h, None),
    }
}

/// Çoğaltmada hedef sayfa için tekil alan adı (`<ad>_p<sayfa1>`, çakışmada `_2`, `_3` …).
fn unique_duplicate_name(partial: &str, page_one_based: u32, names: &HashSet<String>) -> String {
    let base: String = partial
        .chars()
        .filter(|&c| c != '.' && !c.is_control())
        .collect();
    let base = if base.is_empty() {
        "Field"
    } else {
        base.as_str()
    };
    let build = |suffix: &str| {
        let max_base_chars = MAX_FIELD_NAME_CHARS.saturating_sub(suffix.chars().count());
        let trimmed: String = base.chars().take(max_base_chars).collect();
        format!("{trimmed}{suffix}")
    };
    let first = build(&format!("_p{page_one_based}"));
    if !names.contains(&first) {
        return first;
    }
    (2..)
        .map(|n| build(&format!("_p{page_one_based}_{n}")))
        .find(|candidate| !names.contains(candidate))
        .expect("unbounded")
}

/// İlk boş Acrobat adı: `Text1`, `Check Box1`, `Dropdown1`, `List Box1`, `Button1`,
/// `Signature1`, `Date1`.
fn default_name(field: &NewField, names: &HashSet<String>) -> String {
    let base = match field {
        NewField::Text { .. } => "Text",
        NewField::Checkbox {} => "Check Box",
        NewField::Combo { .. } => "Dropdown",
        NewField::List { .. } => "List Box",
        NewField::Radio { .. } => "Group",
        NewField::PushButton { .. } => "Button",
        NewField::Signature {} => "Signature",
        NewField::Date { .. } => "Date",
    };
    (1..)
        .map(|n| format!("{base}{n}"))
        .find(|candidate| !names.contains(candidate))
        .expect("unbounded")
}

/// PDF text string: ASCII literal, diğerleri UTF-16BE (BOM).
fn text_string(text: &str) -> Object {
    if text.is_ascii() {
        Object::String(text.as_bytes().to_vec(), StringFormat::Literal)
    } else {
        let mut bytes = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        Object::String(bytes, StringFormat::Hexadecimal)
    }
}

/// PDF text string çözümü: UTF-16BE (BOM) ya da PDFDocEncoding (Latin-1 ile yaklaşık).
fn decode_text(bytes: &[u8]) -> String {
    decode_pdf_text(bytes)
}

fn fmt(value: f32) -> String {
    let rounded = (value * 1000.0).round() / 1000.0;
    let text = format!("{rounded:.3}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn fmt_rgb(rgb: [f32; 3], op: &str) -> String {
    format!(
        "{} {} {} {op}",
        fmt(rgb[0].clamp(0.0, 1.0)),
        fmt(rgb[1].clamp(0.0, 1.0)),
        fmt(rgb[2].clamp(0.0, 1.0)),
    )
}

/// Çözümlenmiş görünümle kutu çizimi (dolgu + kenarlık stili); `text_block` ise boş `/Tx` ekler.
/// Kullanıcı metni kesinlikle içerik akışına yazılmaz.
fn draw_box(width: f32, height: f32, app: &ResolvedAppearance, text_block: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(bg) = app.fill_color {
        parts.push(format!(
            "{} 0 0 {} {} re f",
            fmt_rgb(bg, "rg"),
            fmt(width),
            fmt(height)
        ));
    }
    if let Some(bc) = app.border_color {
        if app.border_width > 0.0 {
            let bw = app.border_width;
            let half = bw / 2.0;
            let iw = (width - bw).max(0.0);
            let ih = (height - bw).max(0.0);
            match app.border_style {
                FormBorderStyle::Solid => {
                    parts.push(format!(
                        "{} {} w {} {} {} {} re S",
                        fmt_rgb(bc, "RG"),
                        fmt(bw),
                        fmt(half),
                        fmt(half),
                        fmt(iw),
                        fmt(ih),
                    ));
                }
                FormBorderStyle::Dashed => {
                    parts.push(format!(
                        "{} {} w [3] 0 d {} {} {} {} re S [] 0 d",
                        fmt_rgb(bc, "RG"),
                        fmt(bw),
                        fmt(half),
                        fmt(half),
                        fmt(iw),
                        fmt(ih),
                    ));
                }
                FormBorderStyle::Underline => {
                    parts.push(format!(
                        "{} {} w 0 {} m {} {} l S",
                        fmt_rgb(bc, "RG"),
                        fmt(bw),
                        fmt(half),
                        fmt(width),
                        fmt(half),
                    ));
                }
                FormBorderStyle::Beveled | FormBorderStyle::Inset => {
                    parts.push(format!(
                        "{} {} w {} {} {} {} re S",
                        fmt_rgb(bc, "RG"),
                        fmt(bw),
                        fmt(half),
                        fmt(half),
                        fmt(iw),
                        fmt(ih),
                    ));
                    if width > bw * 4.0 && height > bw * 4.0 {
                        let inset = bw * 1.5;
                        let (tl_color, br_color) = if app.border_style == FormBorderStyle::Beveled {
                            ("1 1 1 RG", "0.4 0.4 0.4 RG")
                        } else {
                            ("0.4 0.4 0.4 RG", "1 1 1 RG")
                        };
                        parts.push(format!(
                            "q {} w {tl_color} {} {} m {} {} l {} {} l S {br_color} {} {} m {} {} l {} {} l S Q",
                            fmt(bw),
                            fmt(inset),
                            fmt(inset),
                            fmt(inset),
                            fmt(height - inset),
                            fmt(width - inset),
                            fmt(height - inset),
                            fmt(width - inset),
                            fmt(height - inset),
                            fmt(width - inset),
                            fmt(inset),
                            fmt(inset),
                            fmt(inset),
                        ));
                    }
                }
            }
        }
    }
    if text_block {
        parts.push("/Tx BMC EMC".to_string());
    }
    parts.join(" ")
}

/// Düğme görünümü: yalnız stilize kutu (kullanıcı `caption` metni akışa yazılmaz).
fn push_button_appearance(width: f32, height: f32, app: &ResolvedAppearance) -> String {
    draw_box(width, height, app, false)
}

/// İmza yer tutucusu görünümü: stilize kutu + sabit vektör imza çizgisi (kullanıcı metni yok).
fn signature_appearance(width: f32, height: f32, app: &ResolvedAppearance) -> String {
    let mut parts = Vec::new();
    let frame = draw_box(width, height, app, false);
    if !frame.is_empty() {
        parts.push(frame);
    }
    if width > 12.0 && height > 12.0 {
        let pad = (width * 0.08).clamp(4.0, 14.0);
        let y = height * 0.28;
        parts.push(format!(
            "q 0.65 G 0.75 w {} {} m {} {} l S Q",
            fmt(pad),
            fmt(y),
            fmt((width - pad).max(pad)),
            fmt(y),
        ));
    }
    parts.join(" ")
}

/// Kutu (`!bare` ise) ve onay işareti (yollarla; font gerekmez).
fn checkbox_on(width: f32, height: f32, app: &ResolvedAppearance, bare: bool) -> String {
    let mut parts = Vec::new();
    if !bare {
        let frame = draw_box(width, height, app, false);
        if !frame.is_empty() {
            parts.push(frame);
        }
    }
    parts.push(format!(
        "{} {} w 1 J 1 j {} {} m {} {} l {} {} l S",
        fmt_rgb(app.text_color, "RG"),
        fmt((width.min(height) / 10.0).max(1.0)),
        fmt(width * 0.22),
        fmt(height * 0.52),
        fmt(width * 0.42),
        fmt(height * 0.28),
        fmt(width * 0.78),
        fmt(height * 0.74),
    ));
    parts.join(" ")
}

/// Çember yolu (4 Bezier eğrisi).
fn circle(cx: f32, cy: f32, r: f32) -> String {
    const KAPPA: f32 = 0.552_284_8;
    let k = r * KAPPA;
    format!(
        "{} {} m {} {} {} {} {} {} c {} {} {} {} {} {} c {} {} {} {} {} {} c {} {} {} {} {} {} c",
        fmt(cx + r),
        fmt(cy),
        fmt(cx + r),
        fmt(cy + k),
        fmt(cx + k),
        fmt(cy + r),
        fmt(cx),
        fmt(cy + r),
        fmt(cx - k),
        fmt(cy + r),
        fmt(cx - r),
        fmt(cy + k),
        fmt(cx - r),
        fmt(cy),
        fmt(cx - r),
        fmt(cy - k),
        fmt(cx - k),
        fmt(cy - r),
        fmt(cx),
        fmt(cy - r),
        fmt(cx + k),
        fmt(cy - r),
        fmt(cx + r),
        fmt(cy - k),
        fmt(cx + r),
        fmt(cy),
    )
}

fn radio_off(width: f32, height: f32, app: &ResolvedAppearance) -> String {
    let bw = if app.border_color.is_some() {
        app.border_width.max(0.0)
    } else {
        0.0
    };
    let r = (width.min(height) / 2.0 - bw / 2.0).max(0.5);
    let (cx, cy) = (width / 2.0, height / 2.0);
    let mut parts = Vec::new();
    if let Some(bg) = app.fill_color {
        parts.push(format!("{} {} f", fmt_rgb(bg, "rg"), circle(cx, cy, r)));
    }
    if let Some(bc) = app.border_color {
        if bw > 0.0 {
            let dash = if app.border_style == FormBorderStyle::Dashed {
                "[3] 0 d "
            } else {
                ""
            };
            let undash = if app.border_style == FormBorderStyle::Dashed {
                " [] 0 d"
            } else {
                ""
            };
            parts.push(format!(
                "{} {} w {dash}{} S{undash}",
                fmt_rgb(bc, "RG"),
                fmt(bw),
                circle(cx, cy, r),
            ));
        }
    }
    parts.join(" ")
}

fn radio_on(width: f32, height: f32, app: &ResolvedAppearance) -> String {
    let bw = if app.border_color.is_some() {
        app.border_width.max(0.0)
    } else {
        0.0
    };
    let r = (width.min(height) / 2.0 - bw / 2.0).max(0.5);
    let (cx, cy) = (width / 2.0, height / 2.0);
    let mut parts = Vec::new();
    let off = radio_off(width, height, app);
    if !off.is_empty() {
        parts.push(off);
    }
    parts.push(format!(
        "{} {} f",
        fmt_rgb(app.text_color, "rg"),
        circle(cx, cy, (r * 0.45).max(0.5)),
    ));
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::super::fill::{fill_form_fields_report, FormFieldEdit, FormFieldValue};
    use super::super::test_support::*;
    use super::*;

    // standard_fixture annotation order: name 0, notes 1, code 2, locked 3, agree 4,
    // newsletter 5, color Red 6 / Blue 7, country 8, langs 9, secret 10.

    fn rect(x: f32, y: f32, width: f32, height: f32) -> NormalizedPageRect {
        NormalizedPageRect {
            x,
            y,
            width,
            height,
        }
    }

    fn add(field: NewField, name: Option<&str>, at: NormalizedPageRect) -> FormAuthorOp {
        FormAuthorOp::Add {
            page_index: 0,
            normalized_rect: at,
            field,
            name: name.map(str::to_string),
        }
    }

    fn fixture() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("form.pdf");
        standard_fixture(&path);
        (directory, path)
    }

    fn encrypt_form_bytes(
        base: &[u8],
        kind: &str,
        owner: &str,
        user: &str,
        perms: lopdf::Permissions,
    ) -> Vec<u8> {
        use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
        use lopdf::{Document, EncryptionState, EncryptionVersion};
        use std::sync::Arc;

        let mut doc = Document::load_mem(base).unwrap();
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("form-author-enc-id"),
                Object::string_literal("form-author-enc-id"),
            ]),
        );
        let key = [0x91u8; 32];
        let version = match kind {
            "rc4" => EncryptionVersion::V2 {
                document: &doc,
                owner_password: owner,
                user_password: user,
                key_length: 128,
                permissions: perms,
            },
            "aes128" => EncryptionVersion::V4 {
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
            _ => EncryptionVersion::V5 {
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
        };
        let state = EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn owner_only_encrypted_input_respects_author_forms_permission() {
        // Permitted owner-only PDF (Permissions::all()) authors incrementally and preserves encryption.
        let directory = tempfile::tempdir().unwrap();
        let permitted_path = directory.path().join("owner-only-permitted.pdf");
        let permitted_bytes = crate::lopdf_compat::owner_only_encrypted_pdf(1);
        std::fs::write(&permitted_path, &permitted_bytes).unwrap();
        author(
            &permitted_path,
            vec![
                add(
                    NewField::Text { multiline: false },
                    Some("name"),
                    rect(0.1, 0.1, 0.4, 0.1),
                ),
                FormAuthorOp::SetPageTabOrder {
                    page_index: 0,
                    tab_order: Some(PageTabOrder::R),
                },
            ],
        )
        .unwrap();
        assert!(std::fs::read(&permitted_path)
            .unwrap()
            .starts_with(&permitted_bytes));
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &permitted_path,
                None,
                3,
            )?;
            let doc = pdfium
                .load_pdf_from_file(&permitted_path, None)
                .map_err(|e| e.to_string())?;
            let widgets =
                crate::forms::read_page_form_fields(&doc, 0).map_err(|e| format!("{e:?}"))?;
            assert_eq!(widgets.len(), 1);
            assert_eq!(widgets[0].field_name, "name");
            Ok(())
        })
        .unwrap();

        // Restricted owner-only PDFs lacking EITHER Modify OR Annotate are refused unchanged
        // (AuthorForms requires BOTH modify && annotate).
        let base = page_pdf("", None);
        for (label, perms) in [
            ("modify-only", lopdf::Permissions::MODIFIABLE),
            ("annotate-only", lopdf::Permissions::ANNOTABLE),
        ] {
            let restricted_path = directory.path().join(format!("owner-only-{label}.pdf"));
            std::fs::write(
                &restricted_path,
                encrypt_form_bytes(&base, "rc4", "owner", "", perms),
            )
            .unwrap();
            let error = rejected(
                &restricted_path,
                vec![add(
                    NewField::Text { multiline: false },
                    Some("name"),
                    rect(0.1, 0.1, 0.4, 0.1),
                )],
            );
            assert_eq!(error.stage, DocumentIoStage::Preflight, "{label}: {error}");
            assert!(error.detail.contains("izin vermiyor"), "{label}: {error}");
        }
    }

    fn author(path: &Path, ops: Vec<FormAuthorOp>) -> Result<AtomicWriteReport, DocumentIoError> {
        author_form_fields_report(path.to_string_lossy().to_string(), ops, None)
    }

    fn rejected(path: &Path, ops: Vec<FormAuthorOp>) -> DocumentIoError {
        let before = std::fs::read(path).unwrap();
        let error = author(path, ops).unwrap_err();
        assert_eq!(
            std::fs::read(path).unwrap(),
            before,
            "rejected request changed the file"
        );
        error
    }

    fn read(path: &Path) -> Vec<FormWidgetData> {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            super::super::read_page_form_fields(&document, 0).map_err(|error| format!("{error:?}"))
        })
        .unwrap()
    }

    fn named<'a>(widgets: &'a [FormWidgetData], name: &str) -> Vec<&'a FormWidgetData> {
        widgets
            .iter()
            .filter(|widget| widget.field_name == name)
            .collect()
    }

    fn detect(path: &Path) -> Result<AtomicWriteReport, DocumentIoError> {
        detect_form_fields_report(path.to_string_lossy().to_string(), Vec::new(), None)
    }

    /// Basılı bir form: alt çizgili ad, çizgili şehir, onay kutusu ve beş hücreli posta kodu.
    fn printed_form(directory: &tempfile::TempDir) -> PathBuf {
        let path = directory.path().join("printed.pdf");
        std::fs::write(
            &path,
            page_pdf(
                "BT /F1 10 Tf 50 700 Td (Name: ______________________) Tj ET \
                 BT /F1 10 Tf 50 650 Td (City) Tj ET 90 648 m 300 648 l S \
                 56 600 10 10 re S BT /F1 10 Tf 72 601 Td (I agree) Tj ET \
                 BT /F1 10 Tf 40 505 Td (Postcode) Tj ET \
                 120 500 18 22 re 138 500 18 22 re 156 500 18 22 re 174 500 18 22 re 192 500 18 22 re S",
                None,
            ),
        )
        .unwrap();
        path
    }

    #[test]
    fn detected_fields_are_added_bare_in_one_incremental_write_and_fill() {
        let directory = tempfile::tempdir().unwrap();
        let path = printed_form(&directory);
        let original = std::fs::read(&path).unwrap();
        detect(&path).unwrap();
        let saved = std::fs::read(&path).unwrap();
        assert!(
            saved.starts_with(&original),
            "detection rewrote the original bytes"
        );

        let widgets = read(&path);
        let found: Vec<(&str, FormFieldKind)> = widgets
            .iter()
            .map(|widget| (widget.field_name.as_str(), widget.kind))
            .collect();
        assert_eq!(
            found,
            [
                ("Name", FormFieldKind::Text),
                ("City", FormFieldKind::Text),
                ("I agree", FormFieldKind::Checkbox),
                ("Postcode", FormFieldKind::Text),
            ]
        );

        // Basılı form görünür kalır: kenar ve zemin yok; posta kodu beş hücreli bir comb.
        let document = lopdf::Document::load_mem(&saved).unwrap();
        let widget = |name: &str| {
            document
                .objects
                .values()
                .filter_map(|object| object.as_dict().ok())
                .find(|dict| {
                    dict.get(b"T")
                        .ok()
                        .and_then(|t| t.as_str().ok())
                        .is_some_and(|t| t == name.as_bytes())
                })
                .unwrap()
                .clone()
        };
        for name in ["Name", "City", "I agree", "Postcode"] {
            let mk = widget(name).get(b"MK").unwrap().as_dict().unwrap().clone();
            assert!(
                mk.get(b"BC").is_err() && mk.get(b"BG").is_err(),
                "{name}: {mk:?}"
            );
        }
        let postcode = widget("Postcode");
        assert_eq!(
            postcode.get(b"Ff").unwrap().as_i64().unwrap() & FF_COMB,
            FF_COMB
        );
        assert_eq!(postcode.get(b"MaxLen").unwrap().as_i64().unwrap(), 5);
        let rect: Vec<f32> = postcode
            .get(b"Rect")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_float().unwrap())
            .collect();
        assert_eq!(rect, [120.0, 500.0, 210.0, 522.0]);

        let index = |name: &str| named(&widgets, name)[0].annot_index;
        fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("Name"),
                    field_name: "Name".into(),
                    value: FormFieldValue::Text {
                        text: "Ayşe Yılmaz".into(),
                    },
                },
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("I agree"),
                    field_name: "I agree".into(),
                    value: FormFieldValue::Checkbox { checked: true },
                },
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("Postcode"),
                    field_name: "Postcode".into(),
                    value: FormFieldValue::Text {
                        text: "34000".into(),
                    },
                },
            ],
            None,
        )
        .unwrap();
        let filled = read(&path);
        assert_eq!(
            named(&filled, "Name")[0].value.as_deref(),
            Some("Ayşe Yılmaz")
        );
        assert_eq!(named(&filled, "I agree")[0].checked, Some(true));
        assert_eq!(
            named(&filled, "Postcode")[0].value.as_deref(),
            Some("34000")
        );
    }

    #[test]
    fn a_scanned_form_gets_fields_where_its_picture_has_blanks() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("scan.pdf");
        let (grey, size) = scanned_form();
        // OCR katmanı gibi görünmez metin, etiketler için.
        let text = [
            (60.0, 702.0, "Name"),
            (76.0, 502.0, "Yes"),
            (60.0, 625.0, "Comments"),
        ];
        std::fs::write(&path, scan_pdf(&grey, size, [612.0, 792.0], 0, &text)).unwrap();
        let original = std::fs::read(&path).unwrap();
        detect(&path).unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(&original));
        let widgets = read(&path);
        let found: Vec<(&str, FormFieldKind, bool)> = widgets
            .iter()
            .map(|w| (w.field_name.as_str(), w.kind, w.multiline))
            .collect();
        assert_eq!(
            found,
            [
                ("Name", FormFieldKind::Text, false),
                ("Comments", FormFieldKind::Text, true),
                ("Yes", FormFieldKind::Checkbox, false),
            ]
        );
        let index = |name: &str| named(&widgets, name)[0].annot_index;
        fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("Name"),
                    field_name: "Name".into(),
                    value: FormFieldValue::Text {
                        text: "Çağrı Öztürk".into(),
                    },
                },
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("Yes"),
                    field_name: "Yes".into(),
                    value: FormFieldValue::Checkbox { checked: true },
                },
            ],
            None,
        )
        .unwrap();
        let filled = read(&path);
        assert_eq!(
            named(&filled, "Name")[0].value.as_deref(),
            Some("Çağrı Öztürk")
        );
        assert_eq!(named(&filled, "Yes")[0].checked, Some(true));
    }

    #[test]
    fn detecting_again_finds_nothing_new_and_leaves_the_file_alone() {
        let directory = tempfile::tempdir().unwrap();
        let path = printed_form(&directory);
        detect(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let error = detect(&path).unwrap_err();
        assert!(format!("{error:?}").contains("bulunamadı"), "{error:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before);

        // Boş sayfa: aynı hata, belge değişmez.
        let blank = directory.path().join("blank.pdf");
        std::fs::write(
            &blank,
            page_pdf("BT /F1 10 Tf 50 700 Td (Hello) Tj ET", None),
        )
        .unwrap();
        let before = std::fs::read(&blank).unwrap();
        assert!(detect(&blank).is_err());
        assert_eq!(std::fs::read(&blank).unwrap(), before);
    }

    #[test]
    fn detected_names_skip_the_form_s_existing_names() {
        // standard_fixture'ın "name" alanı var; algılanan "Name" ondan farklı (büyük/küçük
        // harf), ama ikinci bir basılı "name" etiketi numaralanır.
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("printed.pdf");
        std::fs::write(
            &path,
            page_pdf(
                "BT /F1 10 Tf 50 300 Td (name ______________________) Tj ET \
                 BT /F1 10 Tf 50 250 Td (name ______________________) Tj ET",
                None,
            ),
        )
        .unwrap();
        detect(&path).unwrap();
        let names: Vec<String> = read(&path).into_iter().map(|w| w.field_name).collect();
        assert_eq!(names, ["name", "name2"]);
        assert!(validate_detect_pages(&[0, 0]).is_err());
        let error = detect_form_fields_report(path.to_string_lossy().to_string(), vec![3], None)
            .unwrap_err();
        assert!(format!("{error:?}").contains("Sayfa 3 yok"), "{error:?}");
    }

    #[test]
    fn adds_every_kind_incrementally_and_the_fill_path_fills_them() {
        let (_directory, path) = fixture();
        let original = std::fs::read(&path).unwrap();
        author(
            &path,
            vec![
                add(
                    NewField::Text { multiline: true },
                    None,
                    rect(0.55, 0.30, 0.30, 0.06),
                ),
                add(NewField::Checkbox {}, None, rect(0.55, 0.40, 0.03, 0.02)),
                add(
                    NewField::Combo {
                        options: vec!["Bir".into(), "İki".into()],
                        editable: false,
                    },
                    None,
                    rect(0.55, 0.45, 0.25, 0.03),
                ),
                add(
                    NewField::List {
                        options: vec!["A".into(), "B".into(), "C".into()],
                        multi: true,
                    },
                    None,
                    rect(0.55, 0.50, 0.25, 0.08),
                ),
                add(
                    NewField::Radio {
                        group: "Answer".into(),
                        export: "Yes".into(),
                    },
                    None,
                    rect(0.55, 0.62, 0.03, 0.02),
                ),
                add(
                    NewField::Radio {
                        group: "Answer".into(),
                        export: "No".into(),
                    },
                    None,
                    rect(0.60, 0.62, 0.03, 0.02),
                ),
            ],
        )
        .unwrap();
        let saved = std::fs::read(&path).unwrap();
        assert!(
            saved.starts_with(&original),
            "authoring rewrote the original bytes"
        );

        let widgets = read(&path);
        assert_eq!(widgets.len(), 11 + 6);
        let text = named(&widgets, "Text1")[0];
        assert_eq!(text.kind, FormFieldKind::Text);
        assert!(text.multiline);
        assert!(close_rect(
            text.normalized_rect.as_ref().unwrap(),
            &rect(0.55, 0.30, 0.30, 0.06)
        ));
        assert_eq!(named(&widgets, "Check Box1")[0].checked, Some(false));
        let combo = named(&widgets, "Dropdown1")[0];
        assert_eq!(
            combo
                .options
                .iter()
                .map(|o| o.label.as_str())
                .collect::<Vec<_>>(),
            ["Bir", "İki"]
        );
        assert!(named(&widgets, "List Box1")[0].multi_select);
        let radios = named(&widgets, "Answer");
        assert_eq!(radios.len(), 2);
        assert!(radios
            .iter()
            .all(|radio| radio.kind == FormFieldKind::RadioButton));

        let index = |name: &str, nth: usize| named(&widgets, name)[nth].annot_index;
        fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("Text1", 0),
                    field_name: "Text1".into(),
                    value: FormFieldValue::Text {
                        text: "Satır".into(),
                    },
                },
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("Check Box1", 0),
                    field_name: "Check Box1".into(),
                    value: FormFieldValue::Checkbox { checked: true },
                },
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("Dropdown1", 0),
                    field_name: "Dropdown1".into(),
                    value: FormFieldValue::Choice { selected: vec![1] },
                },
                FormFieldEdit {
                    page_index: 0,
                    annot_index: index("Answer", 1),
                    field_name: "Answer".into(),
                    value: FormFieldValue::Radio,
                },
            ],
            None,
        )
        .unwrap();
        let filled = read(&path);
        assert_eq!(named(&filled, "Text1")[0].value.as_deref(), Some("Satır"));
        assert_eq!(named(&filled, "Check Box1")[0].checked, Some(true));
        assert!(named(&filled, "Dropdown1")[0].options[1].selected);
        assert_eq!(
            named(&filled, "Answer")
                .iter()
                .map(|radio| radio.checked)
                .collect::<Vec<_>>(),
            vec![Some(false), Some(true)]
        );
    }

    #[test]
    fn default_names_skip_existing_ones_and_explicit_duplicates_are_rejected() {
        let (_directory, path) = fixture();
        author(
            &path,
            vec![
                add(
                    NewField::Text { multiline: false },
                    None,
                    rect(0.6, 0.3, 0.2, 0.03),
                ),
                add(
                    NewField::Text { multiline: false },
                    None,
                    rect(0.6, 0.35, 0.2, 0.03),
                ),
            ],
        )
        .unwrap();
        let widgets = read(&path);
        assert_eq!(named(&widgets, "Text1").len(), 1);
        assert_eq!(named(&widgets, "Text2").len(), 1);
        let error = rejected(
            &path,
            vec![add(
                NewField::Text { multiline: false },
                Some("name"),
                rect(0.6, 0.4, 0.2, 0.03),
            )],
        );
        assert!(error.detail.contains("zaten var"), "{}", error.detail);
        let error = rejected(
            &path,
            vec![add(
                NewField::Radio {
                    group: "name".into(),
                    export: "A".into(),
                },
                None,
                rect(0.6, 0.4, 0.03, 0.02),
            )],
        );
        assert!(error.detail.contains("radio olmayan"), "{}", error.detail);
    }

    #[test]
    fn delete_removes_widgets_and_empty_parent_fields() {
        let (_directory, path) = fixture();
        author(
            &path,
            vec![
                FormAuthorOp::Delete {
                    page_index: 0,
                    annot_index: 1,
                    field_name: "notes".into(),
                },
                FormAuthorOp::Delete {
                    page_index: 0,
                    annot_index: 6,
                    field_name: "color".into(),
                },
            ],
        )
        .unwrap();
        let widgets = read(&path);
        assert!(named(&widgets, "notes").is_empty());
        assert_eq!(named(&widgets, "color").len(), 1);
        let blue = named(&widgets, "color")[0].annot_index;
        author(
            &path,
            vec![FormAuthorOp::Delete {
                page_index: 0,
                annot_index: blue,
                field_name: "color".into(),
            }],
        )
        .unwrap();
        assert!(named(&read(&path), "color").is_empty());

        // The radio parent left the form's /Fields once its last kid was gone.
        let document = lopdf::Document::load(&path).unwrap();
        let catalog = document.catalog().unwrap();
        let acroform = document
            .dereference(catalog.get(b"AcroForm").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let fields = document
            .dereference(acroform.get(b"Fields").unwrap())
            .unwrap()
            .1
            .as_array()
            .unwrap();
        let titles: Vec<String> = fields
            .iter()
            .map(|field| {
                let dict = document.dereference(field).unwrap().1.as_dict().unwrap();
                decode_text(dict.get(b"T").unwrap().as_str().unwrap())
            })
            .collect();
        assert!(
            !titles.contains(&"color".to_string()) && !titles.contains(&"notes".to_string()),
            "{titles:?}"
        );
    }

    #[test]
    fn move_updates_the_widget_rect() {
        let (_directory, path) = fixture();
        let target = rect(0.2, 0.6, 0.4, 0.05);
        author(
            &path,
            vec![FormAuthorOp::Move {
                page_index: 0,
                annot_index: 0,
                field_name: "name".into(),
                normalized_rect: target.clone(),
            }],
        )
        .unwrap();
        let moved = read(&path);
        assert!(close_rect(
            named(&moved, "name")[0].normalized_rect.as_ref().unwrap(),
            &target
        ));
        assert_eq!(named(&moved, "name")[0].value.as_deref(), Some("Ada"));
    }

    #[test]
    fn set_props_renames_and_changes_flags_options_and_limits() {
        let (_directory, path) = fixture();
        author(
            &path,
            vec![
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: 0,
                    field_name: "name".into(),
                    props: FieldPropsPatch {
                        name: Some("fullName".into()),
                        tooltip: Some("Ad soyad".into()),
                        required: Some(true),
                        read_only: Some(true),
                        ..Default::default()
                    },
                },
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: 8,
                    field_name: "country".into(),
                    props: FieldPropsPatch {
                        options: Some(vec!["TR".into(), "DE".into(), "FR".into()]),
                        ..Default::default()
                    },
                },
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: 1,
                    field_name: "notes".into(),
                    props: FieldPropsPatch {
                        multiline: Some(false),
                        max_len: Some(4),
                        ..Default::default()
                    },
                },
            ],
        )
        .unwrap();
        let widgets = read(&path);
        let renamed = named(&widgets, "fullName")[0];
        assert!(renamed.required && renamed.read_only);
        assert!(named(&widgets, "name").is_empty());
        assert_eq!(
            named(&widgets, "country")[0]
                .options
                .iter()
                .map(|o| o.label.as_str())
                .collect::<Vec<_>>(),
            ["TR", "DE", "FR"]
        );
        assert!(!named(&widgets, "notes")[0].multiline);
        // MaxLen 4 is enforced by the fill path.
        let error = fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![FormFieldEdit {
                page_index: 0,
                annot_index: 1,
                field_name: "notes".into(),
                value: FormFieldValue::Text {
                    text: "12345".into(),
                },
            }],
            None,
        )
        .unwrap_err();
        assert!(error.detail.contains("MaxLen"), "{}", error.detail);

        let error = rejected(
            &path,
            vec![FormAuthorOp::SetProps {
                page_index: 0,
                annot_index: 2,
                field_name: "code".into(),
                props: FieldPropsPatch {
                    name: Some("fullName".into()),
                    ..Default::default()
                },
            }],
        );
        assert!(error.detail.contains("zaten var"), "{}", error.detail);
        let error = rejected(
            &path,
            vec![FormAuthorOp::SetProps {
                page_index: 0,
                annot_index: 4,
                field_name: "agree".into(),
                props: FieldPropsPatch {
                    multiline: Some(true),
                    ..Default::default()
                },
            }],
        );
        assert!(error.detail.contains("metin"), "{}", error.detail);
    }

    #[test]
    fn name_and_index_must_match() {
        let (_directory, path) = fixture();
        let error = rejected(
            &path,
            vec![FormAuthorOp::Delete {
                page_index: 0,
                annot_index: 0,
                field_name: "notes".into(),
            }],
        );
        assert!(error.detail.contains("'name'"), "{}", error.detail);
        rejected(
            &path,
            vec![FormAuthorOp::Delete {
                page_index: 0,
                annot_index: 99,
                field_name: "x".into(),
            }],
        );
        rejected(
            &path,
            vec![FormAuthorOp::Delete {
                page_index: 4,
                annot_index: 0,
                field_name: "name".into(),
            }],
        );
    }

    #[test]
    fn adding_to_a_document_without_a_form_creates_the_acroform() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("plain.pdf");
        FormFixture::new().save(&path, false);
        author(
            &path,
            vec![add(
                NewField::Checkbox {},
                Some("Onay"),
                rect(0.1, 0.1, 0.03, 0.02),
            )],
        )
        .unwrap();
        let widgets = read(&path);
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].field_name, "Onay");
        assert_eq!(widgets[0].kind, FormFieldKind::Checkbox);
    }

    #[test]
    fn encrypted_authoring_detection_and_cyclic_field_trees_work_as_specified() {
        // 1. Permitted AES-128 & AES-256 PDFs (MODIFIABLE | ANNOTATABLE) support both authoring
        //    (including /Tabs check) and field detection while preserving encryption & passwords.
        let directory = tempfile::tempdir().unwrap();
        let printed = std::fs::read(printed_form(&directory)).unwrap();

        for (kind, expected_rev, owner, user) in [
            ("aes128", 4, "aes128-owner", "aes128-user"),
            ("aes256", 6, "Sahip-ğ", "Kullanıcı-ş"),
        ] {
            let enc = encrypt_form_bytes(
                &printed,
                kind,
                owner,
                user,
                lopdf::Permissions::MODIFIABLE | lopdf::Permissions::ANNOTABLE,
            );
            let detect_path = directory.path().join(format!("detect-{kind}.pdf"));
            std::fs::write(&detect_path, &enc).unwrap();

            // Missing password is refused unchanged.
            let missing = detect_form_fields_report(
                detect_path.to_string_lossy().to_string(),
                Vec::new(),
                None,
            )
            .unwrap_err();
            assert_eq!(
                missing.stage,
                DocumentIoStage::Preflight,
                "{kind}: {missing}"
            );
            assert_eq!(std::fs::read(&detect_path).unwrap(), enc);

            // Detect fields on encrypted PDF.
            detect_form_fields_report(
                detect_path.to_string_lossy().to_string(),
                Vec::new(),
                Some(user.to_string()),
            )
            .unwrap();
            assert!(
                std::fs::read(&detect_path).unwrap().starts_with(&enc),
                "{kind}"
            );

            // Author an extra field + tab order on the same encrypted PDF.
            author_form_fields_report(
                detect_path.to_string_lossy().to_string(),
                vec![
                    add(
                        NewField::Checkbox {},
                        Some("ExtraCheck"),
                        rect(0.1, 0.05, 0.04, 0.03),
                    ),
                    FormAuthorOp::SetPageTabOrder {
                        page_index: 0,
                        tab_order: Some(PageTabOrder::S),
                    },
                ],
                Some(user.to_string()),
            )
            .unwrap();

            crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &detect_path,
                    Some(user),
                    expected_rev,
                )?;
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &detect_path,
                    Some(owner),
                    expected_rev,
                )?;
                assert!(pdfium.load_pdf_from_file(&detect_path, None).is_err());
                let doc = pdfium
                    .load_pdf_from_file(&detect_path, Some(user))
                    .map_err(|e| e.to_string())?;
                let widgets =
                    crate::forms::read_page_form_fields(&doc, 0).map_err(|e| format!("{e:?}"))?;
                assert!(widgets.iter().any(|w| w.field_name == "Name"), "{kind}");
                assert!(
                    widgets.iter().any(|w| w.field_name == "ExtraCheck"),
                    "{kind}"
                );
                Ok(())
            })
            .unwrap();
        }

        // 2. Restricted encrypted PDF (MODIFIABLE without ANNOTATABLE) rejects both author & detect.
        let restricted = encrypt_form_bytes(
            &printed,
            "aes128",
            "owner-pw",
            "user-pw",
            lopdf::Permissions::MODIFIABLE,
        );
        let restricted_path = directory.path().join("restricted-detect.pdf");
        std::fs::write(&restricted_path, &restricted).unwrap();
        let denied_detect = detect_form_fields_report(
            restricted_path.to_string_lossy().to_string(),
            Vec::new(),
            Some("user-pw".to_string()),
        )
        .unwrap_err();
        assert_eq!(
            denied_detect.stage,
            DocumentIoStage::Preflight,
            "{denied_detect}"
        );
        assert!(
            denied_detect.detail.contains("izin vermiyor"),
            "{denied_detect}"
        );
        assert_eq!(std::fs::read(&restricted_path).unwrap(), restricted);

        // 3. Cyclic field tree is still rejected unchanged.
        let (_directory, path) = fixture();
        let mut document = lopdf::Document::load(&path).unwrap();
        let page_id = *document.get_pages().get(&1).unwrap();
        let annots = document
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        let widget = annots[0].as_reference().unwrap();
        document
            .get_dictionary_mut(widget)
            .unwrap()
            .set("Parent", widget);
        document.save(&path).unwrap();
        let before = std::fs::read(&path).unwrap();
        let result = author(
            &path,
            vec![FormAuthorOp::Delete {
                page_index: 0,
                annot_index: 0,
                field_name: "name".into(),
            }],
        );
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn signed_documents_keep_their_signed_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("signed.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("name") },
            [50.0, 700.0, 300.0, 720.0],
        );
        f.signature_field(Some(2));
        f.save(&path, true);
        let original = std::fs::read(&path).unwrap();
        author(
            &path,
            vec![add(
                NewField::Text { multiline: false },
                None,
                rect(0.1, 0.3, 0.3, 0.03),
            )],
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(&original));
        assert_eq!(named(&read(&path), "Text1").len(), 1);
    }

    #[test]
    fn request_validation_is_document_independent() {
        let good = rect(0.1, 0.1, 0.2, 0.05);
        assert!(validate_request(&[]).is_err());
        let many: Vec<_> = (0..=MAX_AUTHOR_OPS)
            .map(|_| add(NewField::Checkbox {}, None, good.clone()))
            .collect();
        assert!(validate_request(&many).is_err());
        for name in ["", "a.b", "tab\there"] {
            assert!(
                validate_request(&[add(NewField::Checkbox {}, Some(name), good.clone())]).is_err(),
                "{name:?}"
            );
        }
        for export in ["", "Off", "a b", "a/b"] {
            let radio = NewField::Radio {
                group: "g".into(),
                export: export.into(),
            };
            assert!(
                validate_request(&[add(radio, None, good.clone())]).is_err(),
                "{export:?}"
            );
        }
        let empty_options = NewField::Combo {
            options: vec![],
            editable: false,
        };
        assert!(validate_request(&[add(empty_options, None, good.clone())]).is_err());
        assert!(
            validate_request(&[add(NewField::Checkbox {}, None, rect(0.9, 0.1, 0.3, 0.1))])
                .is_err()
        );
        let delete = FormAuthorOp::Delete {
            page_index: 0,
            annot_index: 1,
            field_name: "a".into(),
        };
        assert!(validate_request(&[delete.clone(), delete])
            .unwrap_err()
            .contains("birden fazla"));
    }

    #[test]
    fn op_json_shape_matches_the_frontend_contract() {
        let ops: Vec<FormAuthorOp> = serde_json::from_str(
            r#"[
                {"op":"add","pageIndex":0,"normalizedRect":{"x":0.1,"y":0.1,"width":0.2,"height":0.05},
                 "field":{"kind":"radio","group":"g","export":"Yes"},"name":null},
                {"op":"add","pageIndex":0,"normalizedRect":{"x":0.1,"y":0.2,"width":0.2,"height":0.05},
                 "field":{"kind":"combo","options":["a"],"editable":true}},
                {"op":"delete","pageIndex":1,"annotIndex":2,"fieldName":"x"},
                {"op":"move","pageIndex":1,"annotIndex":3,"fieldName":"y","normalizedRect":{"x":0,"y":0,"width":0.5,"height":0.5}},
                {"op":"set_props","pageIndex":0,"annotIndex":4,"fieldName":"z","props":{"required":true,"maxLen":5}}
            ]"#,
        )
        .unwrap();
        assert!(
            matches!(&ops[0], FormAuthorOp::Add { field: NewField::Radio { group, .. }, name: None, .. } if group == "g")
        );
        assert!(matches!(
            &ops[1],
            FormAuthorOp::Add {
                field: NewField::Combo { editable: true, .. },
                name: None,
                ..
            }
        ));
        assert!(matches!(
            &ops[2],
            FormAuthorOp::Delete { annot_index: 2, .. }
        ));
        assert!(matches!(&ops[3], FormAuthorOp::Move { page_index: 1, .. }));
        assert!(
            matches!(&ops[4], FormAuthorOp::SetProps { props, .. } if props.required == Some(true) && props.max_len == Some(5))
        );

        // Faz C new ops & fields JSON contract
        let faz_c: Vec<FormAuthorOp> = serde_json::from_str(
            r##"[
                {"op":"add","pageIndex":0,"normalizedRect":{"x":0.1,"y":0.1,"width":0.2,"height":0.05},
                 "field":{"kind":"push_button","caption":"Gönder"},"name":null},
                {"op":"add","pageIndex":0,"normalizedRect":{"x":0.1,"y":0.2,"width":0.25,"height":0.08},
                 "field":{"kind":"signature"},"name":null},
                {"op":"add","pageIndex":0,"normalizedRect":{"x":0.1,"y":0.3,"width":0.2,"height":0.04},
                 "field":{"kind":"date","format":"dd.mm.yyyy"},"name":null},
                {"op":"set_props","pageIndex":0,"annotIndex":0,"fieldName":"Text1","props":{
                    "caption":"Yeni","dateFormat":"yyyy-mm-dd",
                    "appearance":{"borderColor":"#1E40AF","fillColor":"","borderWidth":2.0,
                                  "borderStyle":"dashed","fontFamily":"TiRo","fontSize":0.0,"textColor":"#111111"}
                }},
                {"op":"duplicate","pageIndex":0,"annotIndex":1,"fieldName":"Text1","targetPages":[1,2],"naming":"unique"},
                {"op":"set_page_tab_order","pageIndex":0,"tabOrder":"R"},
                {"op":"set_page_tab_order","pageIndex":1,"tabOrder":null},
                {"op":"reorder_page_widgets","pageIndex":2,"widgetAnnotIndices":[3,1,2]}
            ]"##,
        )
        .unwrap();
        assert!(matches!(
            &faz_c[0],
            FormAuthorOp::Add {
                field: NewField::PushButton { caption },
                ..
            } if caption == "Gönder"
        ));
        assert!(matches!(
            &faz_c[1],
            FormAuthorOp::Add {
                field: NewField::Signature {},
                ..
            }
        ));
        assert!(matches!(
            &faz_c[2],
            FormAuthorOp::Add {
                field: NewField::Date { format },
                ..
            } if format == "dd.mm.yyyy"
        ));
        assert!(matches!(
            &faz_c[4],
            FormAuthorOp::Duplicate {
                naming: DuplicateNaming::Unique,
                target_pages,
                ..
            } if target_pages == &[1, 2]
        ));
        assert!(matches!(
            &faz_c[5],
            FormAuthorOp::SetPageTabOrder {
                tab_order: Some(PageTabOrder::R),
                ..
            }
        ));
        assert!(matches!(
            &faz_c[6],
            FormAuthorOp::SetPageTabOrder {
                tab_order: None,
                ..
            }
        ));
        assert!(matches!(
            &faz_c[7],
            FormAuthorOp::ReorderPageWidgets {
                widget_annot_indices,
                ..
            } if widget_annot_indices == &[3, 1, 2]
        ));

        // deny_unknown_fields must reject extraneous keys on authoring structs/enums.
        assert!(serde_json::from_str::<FormAuthorOp>(
            r#"{"op":"set_page_tab_order","pageIndex":0,"tabOrder":"R","extra":1}"#
        )
        .is_err());
        assert!(serde_json::from_str::<FieldAppearancePatch>(
            r##"{"borderColor":"#000000","unknown":true}"##
        )
        .is_err());
        assert!(serde_json::from_str::<FieldPropsPatch>(r#"{"required":true,"bogus":1}"#).is_err());
        assert!(serde_json::from_str::<NewField>(r#"{"kind":"signature","extra":true}"#).is_err());
    }

    fn read_page_enriched(path: &Path, page_index: u32) -> Vec<FormWidgetData> {
        let mut widgets = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            super::super::read_page_form_fields(&document, page_index)
                .map_err(|error| format!("{error:?}"))
        })
        .unwrap();
        let lopdf_doc = lopdf::Document::load(path).unwrap();
        super::super::enrich_page_form_fields(&lopdf_doc, page_index, &mut widgets);
        widgets
    }

    fn rotated_multipage_pdf(pages: &[([f32; 2], i64)]) -> Vec<u8> {
        let mut doc = lopdf::Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(pages.len());
        for &([w, h], rotate) in pages {
            let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
            let mut page_dict = dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => rect_object([0.0, 0.0, w, h]),
                "Contents" => content,
            };
            if rotate != 0 {
                page_dict.set("Rotate", rotate);
            }
            let page_id = doc.add_object(page_dict);
            kids.push(Object::Reference(page_id));
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => pages.len() as i64,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn adds_push_button_signature_and_date_and_round_trips_with_af_fill() {
        let (_directory, path) = fixture();
        let original = std::fs::read(&path).unwrap();
        author(
            &path,
            vec![
                add(
                    NewField::PushButton {
                        caption: "Gönder (Onayla)".into(),
                    },
                    None,
                    rect(0.55, 0.25, 0.20, 0.04),
                ),
                add(NewField::Signature {}, None, rect(0.55, 0.35, 0.30, 0.08)),
                add(
                    NewField::Date {
                        format: "dd.mm.yyyy".into(),
                    },
                    None,
                    rect(0.55, 0.48, 0.22, 0.04),
                ),
            ],
        )
        .unwrap();
        let saved = std::fs::read(&path).unwrap();
        assert!(saved.starts_with(&original));

        // Unsigned /FT /Sig must NOT increment FormInfo.signature_count.
        let sig_count = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let doc = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|e| e.to_string())?;
            Ok(super::super::read_form_info(&doc).signature_count)
        })
        .unwrap();
        assert_eq!(sig_count, 0);

        let widgets = read_page_enriched(&path, 0);
        let btn = named(&widgets, "Button1")[0];
        assert_eq!(btn.kind, FormFieldKind::PushButton);
        assert_eq!(btn.caption.as_deref(), Some("Gönder (Onayla)"));
        assert_eq!(
            btn.appearance.as_ref().unwrap().fill_color.as_deref(),
            Some("#E6E6E6")
        );

        let sig = named(&widgets, "Signature1")[0];
        assert_eq!(sig.kind, FormFieldKind::Signature);

        let date = named(&widgets, "Date1")[0];
        assert_eq!(date.kind, FormFieldKind::Text);
        assert_eq!(date.date_format.as_deref(), Some("dd.mm.yyyy"));

        // Security invariant: user caption is NEVER interpolated into /AP /N stream bytes.
        let lopdf_doc = lopdf::Document::load(&path).unwrap();
        let page_id = *lopdf_doc.get_pages().get(&1).unwrap();
        let annots = lopdf_doc
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        let btn_id = annots[btn.annot_index as usize].as_reference().unwrap();
        let btn_dict = lopdf_doc.get_dictionary(btn_id).unwrap();
        let ap_ref = btn_dict
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_reference()
            .unwrap();
        let ap_stream = lopdf_doc.get_object(ap_ref).unwrap().as_stream().unwrap();
        let ap_text = String::from_utf8_lossy(&ap_stream.content);
        assert!(
            !ap_text.contains("Onayla") && !ap_text.contains("Tj"),
            "PushButton AP must not contain user caption text: {ap_text}"
        );

        // Signature1 has no /V.
        let sig_id = annots[sig.annot_index as usize].as_reference().unwrap();
        assert!(lopdf_doc.get_dictionary(sig_id).unwrap().get(b"V").is_err());

        // Date field validates & formats through forms/fill.rs + forms/af.rs.
        let bad = fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![FormFieldEdit {
                page_index: 0,
                annot_index: date.annot_index,
                field_name: "Date1".into(),
                value: FormFieldValue::Text {
                    text: "not-a-date".into(),
                },
            }],
            None,
        );
        assert!(bad.is_err());

        fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![FormFieldEdit {
                page_index: 0,
                annot_index: date.annot_index,
                field_name: "Date1".into(),
                value: FormFieldValue::Text {
                    text: "18/10/2026".into(),
                },
            }],
            None,
        )
        .unwrap();
        let filled = read_page_enriched(&path, 0);
        assert_eq!(
            named(&filled, "Date1")[0].value.as_deref(),
            Some("18/10/2026")
        );

        // SetProps caption & date_format updates + kind rejection.
        let btn_idx = named(&filled, "Button1")[0].annot_index;
        let date_idx = named(&filled, "Date1")[0].annot_index;
        assert!(rejected(
            &path,
            vec![FormAuthorOp::SetProps {
                page_index: 0,
                annot_index: date_idx,
                field_name: "Date1".into(),
                props: FieldPropsPatch {
                    caption: Some("Nope".into()),
                    ..Default::default()
                },
            }]
        )
        .detail
        .contains("PushButton"));
        assert!(rejected(
            &path,
            vec![FormAuthorOp::SetProps {
                page_index: 0,
                annot_index: btn_idx,
                field_name: "Button1".into(),
                props: FieldPropsPatch {
                    date_format: Some("dd.mm.yyyy".into()),
                    ..Default::default()
                },
            }]
        )
        .detail
        .contains("metin"));

        author(
            &path,
            vec![
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: btn_idx,
                    field_name: "Button1".into(),
                    props: FieldPropsPatch {
                        caption: Some(String::new()),
                        ..Default::default()
                    },
                },
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: date_idx,
                    field_name: "Date1".into(),
                    props: FieldPropsPatch {
                        date_format: Some(String::new()),
                        ..Default::default()
                    },
                },
            ],
        )
        .unwrap();
        let cleared = read_page_enriched(&path, 0);
        assert_eq!(named(&cleared, "Button1")[0].caption, None);
        assert_eq!(named(&cleared, "Date1")[0].date_format, None);
    }

    #[test]
    fn appearance_patch_updates_mk_bs_da_and_preserves_filled_values_and_on_states() {
        let (_directory, path) = fixture();
        // Patch empty Text ("notes", idx 1), filled Text ("name", idx 0, "Ada"),
        // Checkbox ("agree", idx 4, on-state "On"), Radio ("color", idx 6, export "Red").
        author(
            &path,
            vec![
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: 1,
                    field_name: "notes".into(),
                    props: FieldPropsPatch {
                        appearance: Some(FieldAppearancePatch {
                            border_color: Some("#1E40AF".into()),
                            fill_color: Some("#FEF3C7".into()),
                            border_width: Some(2.5),
                            border_style: Some(FormBorderStyle::Dashed),
                            font_family: Some(FormFontFamily::TiRo),
                            font_size: Some(14.5),
                            text_color: Some("#991B1B".into()),
                        }),
                        ..Default::default()
                    },
                },
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: 0,
                    field_name: "name".into(),
                    props: FieldPropsPatch {
                        appearance: Some(FieldAppearancePatch {
                            border_color: Some("".into()),
                            fill_color: Some("".into()),
                            border_width: Some(0.0),
                            border_style: Some(FormBorderStyle::Underline),
                            font_family: Some(FormFontFamily::Cour),
                            font_size: Some(0.0),
                            text_color: Some("#047857".into()),
                        }),
                        ..Default::default()
                    },
                },
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: 4,
                    field_name: "agree".into(),
                    props: FieldPropsPatch {
                        appearance: Some(FieldAppearancePatch {
                            border_color: Some("#000000".into()),
                            border_style: Some(FormBorderStyle::Beveled),
                            text_color: Some("#2563EB".into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                },
                FormAuthorOp::SetProps {
                    page_index: 0,
                    annot_index: 6,
                    field_name: "color".into(),
                    props: FieldPropsPatch {
                        appearance: Some(FieldAppearancePatch {
                            border_color: Some("#374151".into()),
                            border_style: Some(FormBorderStyle::Inset),
                            text_color: Some("#DC2626".into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                },
            ],
        )
        .unwrap();

        let widgets = read_page_enriched(&path, 0);
        let notes_app = named(&widgets, "notes")[0].appearance.as_ref().unwrap();
        assert_eq!(notes_app.border_color.as_deref(), Some("#1E40AF"));
        assert_eq!(notes_app.fill_color.as_deref(), Some("#FEF3C7"));
        assert_eq!(notes_app.border_width, Some(2.5));
        assert_eq!(notes_app.border_style, Some(FormBorderStyle::Dashed));
        assert_eq!(notes_app.font_family, Some(FormFontFamily::TiRo));
        assert_eq!(notes_app.font_size, Some(14.5));
        assert_eq!(notes_app.text_color.as_deref(), Some("#991B1B"));

        // Filled "name" kept its value "Ada", cleared BC/BG, updated DA, and removed /AP.
        let name = named(&widgets, "name")[0];
        assert_eq!(name.value.as_deref(), Some("Ada"));
        let name_app = name.appearance.as_ref().unwrap();
        assert_eq!(name_app.border_color, None);
        assert_eq!(name_app.fill_color, None);
        assert_eq!(name_app.border_width, Some(0.0));
        assert_eq!(name_app.border_style, Some(FormBorderStyle::Underline));
        assert_eq!(name_app.font_family, Some(FormFontFamily::Cour));
        assert_eq!(name_app.font_size, Some(0.0));
        assert_eq!(name_app.text_color.as_deref(), Some("#047857"));

        let doc = lopdf::Document::load(&path).unwrap();
        let page_id = *doc.get_pages().get(&1).unwrap();
        let annots = doc
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        let name_dict = doc
            .get_dictionary(annots[0].as_reference().unwrap())
            .unwrap();
        assert!(
            name_dict.get(b"AP").is_err(),
            "filled widget /AP should be removed"
        );
        let notes_dict = doc
            .get_dictionary(annots[1].as_reference().unwrap())
            .unwrap();
        assert!(
            notes_dict
                .get(b"BS")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"D")
                .is_ok(),
            "Dashed style must set /BS /D [3]"
        );

        // /AcroForm /DR /Font has /TiRo and /Cour registered on demand.
        let catalog = doc.catalog().unwrap();
        let af = doc
            .dereference(catalog.get(b"AcroForm").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let dr = doc
            .dereference(af.get(b"DR").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let fonts = doc
            .dereference(dr.get(b"Font").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        assert!(fonts.has(b"TiRo") && fonts.has(b"Cour"));

        // Checkbox "agree" kept its checked state ("On") and Radio "color" kept export "Red".
        assert_eq!(named(&widgets, "agree")[0].checked, Some(true));
        let agree_dict = doc
            .get_dictionary(annots[4].as_reference().unwrap())
            .unwrap();
        let agree_ap_n = agree_dict
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_dict()
            .unwrap();
        assert!(agree_ap_n.has(b"On") && agree_ap_n.has(b"Off"));
    }

    #[test]
    fn rotated_pages_set_and_preserve_mk_r_and_ap_matrices() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rotated.pdf");
        std::fs::write(
            &path,
            rotated_multipage_pdf(&[
                ([612.0, 792.0], 0),
                ([612.0, 792.0], 90),
                ([612.0, 792.0], 180),
                ([612.0, 792.0], 270),
            ]),
        )
        .unwrap();

        let box_rect = rect(0.1, 0.1, 0.3, 0.05);
        author(
            &path,
            vec![
                FormAuthorOp::Add {
                    page_index: 0,
                    normalized_rect: box_rect.clone(),
                    field: NewField::Text { multiline: false },
                    name: Some("r0".into()),
                },
                FormAuthorOp::Add {
                    page_index: 1,
                    normalized_rect: box_rect.clone(),
                    field: NewField::Text { multiline: false },
                    name: Some("r90".into()),
                },
                FormAuthorOp::Add {
                    page_index: 2,
                    normalized_rect: box_rect.clone(),
                    field: NewField::PushButton {
                        caption: "Btn".into(),
                    },
                    name: Some("r180".into()),
                },
                FormAuthorOp::Add {
                    page_index: 3,
                    normalized_rect: box_rect.clone(),
                    field: NewField::Signature {},
                    name: Some("r270".into()),
                },
            ],
        )
        .unwrap();

        for (page, expected_rot) in [(0u32, 0u16), (1, 90), (2, 180), (3, 270)] {
            let widgets = read_page_enriched(&path, page);
            assert_eq!(widgets.len(), 1);
            assert_eq!(widgets[0].rotation, expected_rot, "page {page}");
            assert!(close_rect(
                widgets[0].normalized_rect.as_ref().unwrap(),
                &box_rect
            ));
        }

        // Check /MK /R omission on R=0 and /AP /N /Matrix on R=90/180/270.
        let doc = lopdf::Document::load(&path).unwrap();
        let page_map = doc.get_pages();
        let widget_dict = |page_num: u32| {
            let pid = *page_map.get(&page_num).unwrap();
            let annots = doc
                .get_dictionary(pid)
                .unwrap()
                .get(b"Annots")
                .unwrap()
                .as_array()
                .unwrap();
            doc.get_dictionary(annots[0].as_reference().unwrap())
                .unwrap()
                .clone()
        };
        assert!(widget_dict(1)
            .get(b"MK")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"R")
            .is_err());
        for (page_num, expect_matrix) in [(2u32, true), (3, true), (4, true)] {
            let wd = widget_dict(page_num);
            let ap_ref = wd
                .get(b"AP")
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"N")
                .unwrap()
                .as_reference()
                .unwrap();
            let stream = doc.get_object(ap_ref).unwrap().as_stream().unwrap();
            assert_eq!(stream.dict.has(b"Matrix"), expect_matrix, "page {page_num}");
        }

        // Move and SetProps (appearance) on R=90 preserve /MK /R = 90.
        author(
            &path,
            vec![
                FormAuthorOp::Move {
                    page_index: 1,
                    annot_index: 0,
                    field_name: "r90".into(),
                    normalized_rect: rect(0.2, 0.2, 0.25, 0.06),
                },
                FormAuthorOp::SetProps {
                    page_index: 2,
                    annot_index: 0,
                    field_name: "r180".into(),
                    props: FieldPropsPatch {
                        appearance: Some(FieldAppearancePatch {
                            border_color: Some("#0000FF".into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                },
            ],
        )
        .unwrap();
        assert_eq!(read_page_enriched(&path, 1)[0].rotation, 90);
        assert_eq!(read_page_enriched(&path, 2)[0].rotation, 180);

        // detect_form_fields on a rotated 90° page sets /MK /R = 90 even when bare.
        let detect_path = directory.path().join("rotated-detect.pdf");
        let mut detect_doc = lopdf::Document::load_mem(&page_pdf(
            "BT /F1 10 Tf 50 700 Td (Name: ______________________) Tj ET \
             100 500 180 22 re S",
            None,
        ))
        .unwrap();
        let pid = *detect_doc.get_pages().get(&1).unwrap();
        detect_doc
            .get_dictionary_mut(pid)
            .unwrap()
            .set("Rotate", 90);
        detect_doc.save(&detect_path).unwrap();
        detect(&detect_path).unwrap();
        let detected = read_page_enriched(&detect_path, 0);
        assert!(!detected.is_empty());
        assert!(detected.iter().all(|w| w.rotation == 90));
    }

    #[test]
    fn duplicate_unique_and_linked_handles_rotations_fills_and_rejects_linked_signature() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("dup.pdf");
        std::fs::write(
            &path,
            rotated_multipage_pdf(&[
                ([612.0, 792.0], 0),
                ([612.0, 792.0], 90),
                ([595.0, 842.0], 270),
            ]),
        )
        .unwrap();

        let r_text = rect(0.1, 0.1, 0.3, 0.05);
        let r_sig = rect(0.1, 0.3, 0.3, 0.08);
        let r_date = rect(0.1, 0.5, 0.25, 0.04);
        author(
            &path,
            vec![
                FormAuthorOp::Add {
                    page_index: 0,
                    normalized_rect: r_text.clone(),
                    field: NewField::Text { multiline: false },
                    name: Some("Header".into()),
                },
                FormAuthorOp::Add {
                    page_index: 0,
                    normalized_rect: r_sig.clone(),
                    field: NewField::Signature {},
                    name: Some("Sig".into()),
                },
                FormAuthorOp::Add {
                    page_index: 0,
                    normalized_rect: r_date.clone(),
                    field: NewField::Date {
                        format: "dd.mm.yyyy".into(),
                    },
                    name: Some("SignedDate".into()),
                },
            ],
        )
        .unwrap();

        // Linked duplicate of Signature MUST be rejected at preflight.
        let err = rejected(
            &path,
            vec![FormAuthorOp::Duplicate {
                page_index: 0,
                annot_index: 1,
                field_name: "Sig".into(),
                target_pages: vec![1],
                naming: DuplicateNaming::Linked,
            }],
        );
        assert!(
            err.detail
                .contains("İmza alanları sayfalar arasında bağlanamaz"),
            "{}",
            err.detail
        );

        // Unique duplicate of Date + Signature, and Linked duplicate of Text (promotes merged widget!).
        let original = std::fs::read(&path).unwrap();
        author(
            &path,
            vec![
                FormAuthorOp::Duplicate {
                    page_index: 0,
                    annot_index: 0,
                    field_name: "Header".into(),
                    target_pages: vec![1, 2],
                    naming: DuplicateNaming::Linked,
                },
                FormAuthorOp::Duplicate {
                    page_index: 0,
                    annot_index: 1,
                    field_name: "Sig".into(),
                    target_pages: vec![1],
                    naming: DuplicateNaming::Unique,
                },
                FormAuthorOp::Duplicate {
                    page_index: 0,
                    annot_index: 2,
                    field_name: "SignedDate".into(),
                    target_pages: vec![1, 2],
                    naming: DuplicateNaming::Unique,
                },
            ],
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(&original));

        let p1 = read_page_enriched(&path, 1);
        let p2 = read_page_enriched(&path, 2);
        assert_eq!(p1.len(), 3);
        assert_eq!(p2.len(), 2);
        assert!(p1.iter().all(|w| w.rotation == 90));
        assert!(p2.iter().all(|w| w.rotation == 270));
        assert_eq!(named(&p1, "Sig_p2")[0].kind, FormFieldKind::Signature);
        assert_eq!(
            named(&p1, "SignedDate_p2")[0].date_format.as_deref(),
            Some("dd.mm.yyyy")
        );
        assert_eq!(
            named(&p2, "SignedDate_p3")[0].date_format.as_deref(),
            Some("dd.mm.yyyy")
        );
        assert!(close_rect(
            named(&p2, "Header")[0].normalized_rect.as_ref().unwrap(),
            &r_text
        ));

        // Filling linked "Header" on page 0 updates its value on page 1 and page 2!
        fill_form_fields_report(
            path.to_string_lossy().to_string(),
            vec![FormFieldEdit {
                page_index: 0,
                annot_index: 0,
                field_name: "Header".into(),
                value: FormFieldValue::Text {
                    text: "Ortak Başlık".into(),
                },
            }],
            None,
        )
        .unwrap();
        assert_eq!(
            named(&read_page_enriched(&path, 0), "Header")[0]
                .value
                .as_deref(),
            Some("Ortak Başlık")
        );
        assert_eq!(
            named(&read_page_enriched(&path, 1), "Header")[0]
                .value
                .as_deref(),
            Some("Ortak Başlık")
        );
        assert_eq!(
            named(&read_page_enriched(&path, 2), "Header")[0]
                .value
                .as_deref(),
            Some("Ortak Başlık")
        );
    }

    #[test]
    fn tab_order_and_widget_reordering_preserve_non_widget_annotations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("tabs.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("first") },
            [50.0, 700.0, 200.0, 720.0],
        );
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("second") },
            [50.0, 660.0, 200.0, 680.0],
        );
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("third") },
            [50.0, 620.0, 200.0, 640.0],
        );
        f.save(&path, true);

        // Interleave non-widget Text annotations at /Annots indices 0 and 2:
        // [Note0(0), first(1), Note2(2), second(3), third(4)]
        let mut doc = lopdf::Document::load(&path).unwrap();
        let page_id = *doc.get_pages().get(&1).unwrap();
        let note0 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect_object([10.0, 10.0, 30.0, 30.0]), "Contents" => string("note-0"),
        });
        let note2 = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text",
            "Rect" => rect_object([40.0, 10.0, 60.0, 30.0]), "Contents" => string("note-2"),
        });
        let orig_annots = doc
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        doc.get_dictionary_mut(page_id).unwrap().set(
            "Annots",
            Object::Array(vec![
                Object::Reference(note0),
                orig_annots[0].clone(),
                Object::Reference(note2),
                orig_annots[1].clone(),
                orig_annots[2].clone(),
            ]),
        );
        doc.save(&path).unwrap();

        // SetPageTabOrder + ReorderPageWidgets together on same page is allowed.
        let original = std::fs::read(&path).unwrap();
        author(
            &path,
            vec![
                FormAuthorOp::SetPageTabOrder {
                    page_index: 0,
                    tab_order: Some(PageTabOrder::W),
                },
                FormAuthorOp::ReorderPageWidgets {
                    page_index: 0,
                    widget_annot_indices: vec![4, 1, 3],
                },
            ],
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(&original));

        let saved_doc = lopdf::Document::load(&path).unwrap();
        assert_eq!(read_page_tab_order(&saved_doc, 0), Some(PageTabOrder::W));
        let annots = saved_doc
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        // Non-widget annotations stay at exact indices 0 and 2!
        assert_eq!(annots[0].as_reference().unwrap(), note0);
        assert_eq!(annots[2].as_reference().unwrap(), note2);

        let widgets = read_page_enriched(&path, 0);
        let order: Vec<(&str, u32)> = widgets
            .iter()
            .map(|w| (w.field_name.as_str(), w.annot_index))
            .collect();
        assert_eq!(order, [("third", 1), ("first", 3), ("second", 4)]);

        // Clearing /Tabs to None removes it.
        author(
            &path,
            vec![FormAuthorOp::SetPageTabOrder {
                page_index: 0,
                tab_order: None,
            }],
        )
        .unwrap();
        assert_eq!(
            read_page_tab_order(&lopdf::Document::load(&path).unwrap(), 0),
            None
        );

        // Non-permutation (missing widget or including non-widget index 0) is rejected.
        rejected(
            &path,
            vec![FormAuthorOp::ReorderPageWidgets {
                page_index: 0,
                widget_annot_indices: vec![1, 3],
            }],
        );
        rejected(
            &path,
            vec![FormAuthorOp::ReorderPageWidgets {
                page_index: 0,
                widget_annot_indices: vec![0, 1, 3],
            }],
        );
    }

    #[test]
    fn batched_move_and_signed_pdf_prefix_preservation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("signed-batch.pdf");
        let mut f = FormFixture::new();
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("a") },
            [50.0, 700.0, 150.0, 720.0],
        );
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("b") },
            [200.0, 650.0, 300.0, 670.0],
        );
        f.widget(
            dictionary! { "FT" => "Tx", "T" => string("c") },
            [350.0, 600.0, 450.0, 620.0],
        );
        f.signature_field(Some(2));
        f.save(&path, true);
        let original = std::fs::read(&path).unwrap();

        // Single batched Move aligning a, b, c to x = 0.1 + adding unsigned Signature + /Tabs.
        author(
            &path,
            vec![
                FormAuthorOp::Move {
                    page_index: 0,
                    annot_index: 0,
                    field_name: "a".into(),
                    normalized_rect: rect(0.1, 0.1, 0.2, 0.03),
                },
                FormAuthorOp::Move {
                    page_index: 0,
                    annot_index: 1,
                    field_name: "b".into(),
                    normalized_rect: rect(0.1, 0.2, 0.2, 0.03),
                },
                FormAuthorOp::Move {
                    page_index: 0,
                    annot_index: 2,
                    field_name: "c".into(),
                    normalized_rect: rect(0.1, 0.3, 0.2, 0.03),
                },
                add(NewField::Signature {}, None, rect(0.1, 0.4, 0.25, 0.07)),
                FormAuthorOp::SetPageTabOrder {
                    page_index: 0,
                    tab_order: Some(PageTabOrder::R),
                },
            ],
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(&original));

        // Existing signed signature still counted as 1; new unsigned Signature1 did not increment it.
        let sig_count = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let doc = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|e| e.to_string())?;
            Ok(super::super::read_form_info(&doc).signature_count)
        })
        .unwrap();
        assert_eq!(sig_count, 1);

        let widgets = read_page_enriched(&path, 0);
        for (name, y) in [("a", 0.1f32), ("b", 0.2), ("c", 0.3)] {
            assert!(close_rect(
                named(&widgets, name)[0].normalized_rect.as_ref().unwrap(),
                &rect(0.1, y, 0.2, 0.03)
            ));
        }
        assert_eq!(
            named(&widgets, "Signature1")[0].kind,
            FormFieldKind::Signature
        );
    }

    #[test]
    fn faz_c_request_validation_enforces_all_bounds_and_conflicts() {
        let good = rect(0.1, 0.1, 0.2, 0.05);
        // PushButton caption validation
        assert!(validate_request(&[add(
            NewField::PushButton { caption: "".into() },
            None,
            good.clone()
        )])
        .is_err());
        assert!(validate_request(&[add(
            NewField::PushButton {
                caption: "bad\nline".into()
            },
            None,
            good.clone()
        )])
        .is_err());

        // Date format validation
        for bad_fmt in ["", "dd.mm.yyyy;alert(1)", "gün.ay.yıl", &"d".repeat(65)] {
            assert!(
                validate_request(&[add(
                    NewField::Date {
                        format: bad_fmt.into()
                    },
                    None,
                    good.clone()
                )])
                .is_err(),
                "{bad_fmt:?}"
            );
        }

        // Appearance patch validation
        let with_app = |app: FieldAppearancePatch| {
            vec![FormAuthorOp::SetProps {
                page_index: 0,
                annot_index: 0,
                field_name: "x".into(),
                props: FieldPropsPatch {
                    appearance: Some(app),
                    ..Default::default()
                },
            }]
        };
        assert!(validate_request(&with_app(FieldAppearancePatch {
            border_color: Some("red".into()),
            ..Default::default()
        }))
        .is_err());
        assert!(validate_request(&with_app(FieldAppearancePatch {
            text_color: Some("".into()),
            ..Default::default()
        }))
        .is_err());
        assert!(validate_request(&with_app(FieldAppearancePatch {
            border_width: Some(12.5),
            ..Default::default()
        }))
        .is_err());
        assert!(validate_request(&with_app(FieldAppearancePatch {
            font_size: Some(3.0),
            ..Default::default()
        }))
        .is_err());
        assert!(validate_request(&with_app(FieldAppearancePatch {
            font_size: Some(0.0),
            ..Default::default()
        }))
        .is_ok());

        // Duplicate validation
        assert!(validate_request(&[FormAuthorOp::Duplicate {
            page_index: 0,
            annot_index: 0,
            field_name: "x".into(),
            target_pages: vec![],
            naming: DuplicateNaming::Unique,
        }])
        .is_err());
        assert!(validate_request(&[FormAuthorOp::Duplicate {
            page_index: 1,
            annot_index: 0,
            field_name: "x".into(),
            target_pages: vec![0, 1],
            naming: DuplicateNaming::Unique,
        }])
        .is_err());
        assert!(validate_request(&[FormAuthorOp::Duplicate {
            page_index: 0,
            annot_index: 0,
            field_name: "x".into(),
            target_pages: vec![1, 1],
            naming: DuplicateNaming::Unique,
        }])
        .is_err());

        // ReorderPageWidgets conflict with Duplicate (both source page_index AND target_pages!)
        assert!(validate_request(&[
            FormAuthorOp::Duplicate {
                page_index: 0,
                annot_index: 0,
                field_name: "x".into(),
                target_pages: vec![2],
                naming: DuplicateNaming::Unique,
            },
            FormAuthorOp::ReorderPageWidgets {
                page_index: 2,
                widget_annot_indices: vec![0],
            },
        ])
        .is_err());
        assert!(validate_request(&[
            FormAuthorOp::Duplicate {
                page_index: 0,
                annot_index: 0,
                field_name: "x".into(),
                target_pages: vec![2],
                naming: DuplicateNaming::Unique,
            },
            FormAuthorOp::ReorderPageWidgets {
                page_index: 0,
                widget_annot_indices: vec![0],
            },
        ])
        .is_err());

        // Duplicate + Delete targeting the same (page_index, annot_index) is rejected.
        assert!(validate_request(&[
            FormAuthorOp::Duplicate {
                page_index: 0,
                annot_index: 0,
                field_name: "x".into(),
                target_pages: vec![1],
                naming: DuplicateNaming::Unique,
            },
            FormAuthorOp::Delete {
                page_index: 0,
                annot_index: 0,
                field_name: "x".into(),
            },
        ])
        .is_err());

        // Duplicate SetPageTabOrder on same page rejected.
        assert!(validate_request(&[
            FormAuthorOp::SetPageTabOrder {
                page_index: 0,
                tab_order: Some(PageTabOrder::R),
            },
            FormAuthorOp::SetPageTabOrder {
                page_index: 0,
                tab_order: Some(PageTabOrder::C),
            },
        ])
        .is_err());

        // Total added widgets cap (5 * 401 = 2005 > MAX_DETECTED_FIELDS 2000).
        let five_dups: Vec<_> = (0..5)
            .map(|i| FormAuthorOp::Duplicate {
                page_index: 0,
                annot_index: i,
                field_name: format!("f{i}"),
                target_pages: (1..=401).collect(),
                naming: DuplicateNaming::Unique,
            })
            .collect();
        assert!(validate_request(&five_dups).is_err());
    }
}
