//! XFDF (ISO 19444-1) ve FDF (ISO 32000-1 §12.7.7) ile açıklama ve form verisi alışverişi.
//!
//! Bu modülün çekirdeği saftır: [`parse`] XFDF metnini, [`fdf::parse_fdf`] FDF baytlarını,
//! [`parse_bytes`] başlığa göre biçimi otomatik algılayıp ayrıştırır; [`write`] ve
//! [`fdf::write_fdf`] veriyi XFDF / FDF biçimine çevirir. Belgeyle ilgili kısımlar izole job
//! worker'da çalışır: [`export_snapshot_bytes`] PDFium (kanonik geometri/metin/form) + `lopdf`
//! (yapısal `/IRT`, `/RT`, `/RC`, `/DS`, `/RV`, `/Subj`, `/L`, `/LE`, `/Vertices`, `/Name`) ile
//! okur; [`import_bytes_report_with_summary`] alanları `forms::fill` ile doldurur, varsa `/RV`
//! zengin metinlerini ve açıklamaları (`annotations::import_annotations_report`) artımlı olarak
//! yazar.
//!
//! Desteklenen açıklamalar (12 PDF alt türü / 13 UI aracı): `Text`, `Highlight`, `Underline`,
//! `StrikeOut`, `Squiggly`, `Square`, `Circle`, `Ink`, `Line` (`Arrow` dahil `/LE` ile),
//! `Polygon`, `FreeText`, `Stamp` ve `/IRT` yanıt zincirleri. Sayfa numaraları 0 tabanlıdır;
//! koordinatlar PDF user space'tedir.

pub mod fdf;
pub(crate) mod richtext;

use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure, DocumentIoStage,
};
use crate::document_structure::{
    check_page_count_with_permission, read_bounded_bytes, StructureWriter,
    MAX_STRUCTURE_INPUT_BYTES,
};
use crate::forms::fill::{FormFieldEdit, FormFieldValue};
use crate::forms::{
    decode_pdf_text, pdf_color_array_to_rgb, resolve_obj, FormFieldKind, MAX_STRUCTURAL_DEPTH,
};
use crate::incremental_save::{RawDocument, RawPage};
use crate::pdf_permissions::{
    read_file_security, RequiredPermission, UNPROTECTED_SECURITY_REVISION,
};
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};
use pdfium_render::prelude::*;
use quick_xml::events::{BytesStart, Event};
use quick_xml::XmlVersion;
use richtext::{rich_text_to_plain_text, sanitize_default_style, sanitize_rich_text};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::os::raw::c_ulong;
use std::path::{Path, PathBuf};

/// İçe aktarılan XFDF / FDF dosyasının sınırı.
pub const MAX_XFDF_BYTES: usize = 16 * 1024 * 1024;
/// En fazla açıklama ve en fazla alan.
pub(crate) const MAX_ITEMS: usize = 10_000;
/// Bir metnin (içerik, değer, ad, zengin metin) en fazla karakter uzunluğu.
pub(crate) const MAX_TEXT_CHARS: usize = 64 * 1024;
/// `<field>` / `/Kids` iç içelik sınırı.
pub(crate) const MAX_FIELD_DEPTH: usize = 64;
/// Genel XML öğe iç içelik sınırı.
const MAX_XML_DEPTH: usize = 256;
/// Birleştirilmiş tam nitelikli alan adının (`a.b.c`) en fazla bayt uzunluğu.
pub(crate) const MAX_FIELD_NAME_BYTES: usize = 64 * 1024;
/// Ayrıştırılan alan ve açıklama verilerinin kümülatif bayt bütçesi.
pub(crate) const MAX_PARSED_BYTES: usize = 32 * 1024 * 1024;
/// Bir alanın en fazla değeri (çok seçimli liste).
pub(crate) const MAX_FIELD_VALUES: usize = 1_000;
/// Koordinatların mutlak sınırı (pt).
pub(crate) const MAX_COORDINATE: f32 = 1.0e6;

/// Veri değişim biçimi (XFDF veya FDF).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExchangeFormat {
    #[default]
    Xfdf,
    Fdf,
}

impl ExchangeFormat {
    pub fn from_option(format: Option<&str>) -> Result<Self, String> {
        match format {
            None => Ok(Self::Xfdf),
            Some("xfdf") => Ok(Self::Xfdf),
            Some("fdf") => Ok(Self::Fdf),
            Some(other) => Err(format!(
                "Desteklenmeyen dışa aktarma biçimi: '{other}' ('xfdf' veya 'fdf' olmalı)"
            )),
        }
    }

    pub fn default_output_name(self) -> &'static str {
        match self {
            Self::Xfdf => "export.xfdf",
            Self::Fdf => "export.fdf",
        }
    }
}

/// İsteğe bağlı UTF-8 BOM ve baştaki boşluktan sonra `%FDF-` başlığı varsa `Fdf`, aksi halde `Xfdf`.
pub fn detect_format(bytes: &[u8]) -> ExchangeFormat {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let trimmed = stripped
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |idx| &stripped[idx..]);
    if trimmed.starts_with(b"%FDF-") {
        ExchangeFormat::Fdf
    } else {
        ExchangeFormat::Xfdf
    }
}

/// `/RT` (Reply Type — ISO 32000-1 Tablo 170).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplyType {
    /// `/RT /R` (XFDF `replyType="R"` veya varsayılan).
    Reply,
    /// `/RT /Group` (XFDF `replyType="Group"`).
    Group,
}

impl ReplyType {
    pub fn pdf_name(self) -> &'static str {
        match self {
            Self::Reply => "R",
            Self::Group => "Group",
        }
    }

    pub fn xfdf_value(self) -> &'static str {
        match self {
            Self::Reply => "R",
            Self::Group => "Group",
        }
    }

    pub(crate) fn from_pdf_name(name: &[u8]) -> Option<Self> {
        if name.eq_ignore_ascii_case(b"R") {
            Some(Self::Reply)
        } else if name.eq_ignore_ascii_case(b"Group") {
            Some(Self::Group)
        } else {
            None
        }
    }

    pub(crate) fn from_xfdf(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if trimmed.eq_ignore_ascii_case("R") || trimmed.eq_ignore_ascii_case("reply") {
            Some(Self::Reply)
        } else if trimmed.eq_ignore_ascii_case("Group") {
            Some(Self::Group)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnnotKind {
    Text,
    Highlight,
    Underline,
    StrikeOut,
    Squiggly,
    Square,
    Circle,
    Ink,
    Line,
    Polygon,
    FreeText,
    Stamp,
}

impl AnnotKind {
    const ALL: [AnnotKind; 12] = [
        Self::Text,
        Self::Highlight,
        Self::Underline,
        Self::StrikeOut,
        Self::Squiggly,
        Self::Square,
        Self::Circle,
        Self::Ink,
        Self::Line,
        Self::Polygon,
        Self::FreeText,
        Self::Stamp,
    ];

    pub fn element(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Highlight => "highlight",
            Self::Underline => "underline",
            Self::StrikeOut => "strikeout",
            Self::Squiggly => "squiggly",
            Self::Square => "square",
            Self::Circle => "circle",
            Self::Ink => "ink",
            Self::Line => "line",
            Self::Polygon => "polygon",
            Self::FreeText => "freetext",
            Self::Stamp => "stamp",
        }
    }

    fn from_element(name: &[u8]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.element().as_bytes() == name)
    }

    /// PDF `/Subtype` adı.
    pub fn subtype(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Highlight => "Highlight",
            Self::Underline => "Underline",
            Self::StrikeOut => "StrikeOut",
            Self::Squiggly => "Squiggly",
            Self::Square => "Square",
            Self::Circle => "Circle",
            Self::Ink => "Ink",
            Self::Line => "Line",
            Self::Polygon => "Polygon",
            Self::FreeText => "FreeText",
            Self::Stamp => "Stamp",
        }
    }

    pub(crate) fn from_subtype(name: &[u8]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.subtype().as_bytes() == name)
    }

    /// PDFium `FPDF_ANNOTATION_SUBTYPE` değeri.
    pub fn pdfium_subtype(self) -> FPDF_ANNOTATION_SUBTYPE {
        match self {
            Self::Text => 1,
            Self::FreeText => 3,
            Self::Line => 4,
            Self::Square => 5,
            Self::Circle => 6,
            Self::Polygon => 7,
            Self::Highlight => 9,
            Self::Underline => 10,
            Self::Squiggly => 11,
            Self::StrikeOut => 12,
            Self::Stamp => 13,
            Self::Ink => 15,
        }
    }

    fn from_pdfium(subtype: FPDF_ANNOTATION_SUBTYPE) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.pdfium_subtype() == subtype)
    }

    pub fn is_text_markup(self) -> bool {
        matches!(
            self,
            Self::Highlight | Self::Underline | Self::StrikeOut | Self::Squiggly
        )
    }

    pub fn is_structured(self) -> bool {
        matches!(
            self,
            Self::Line | Self::Polygon | Self::FreeText | Self::Stamp
        )
    }
}

/// Bir açıklama; geometri PDF user space'tedir.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XfdfAnnotation {
    pub kind: AnnotKind,
    pub page: u32,
    /// sol, alt, sağ, üst.
    pub rect: [f32; 4],
    pub color: Option<[u8; 3]>,
    /// İç dolgu rengi (`/IC`, XFDF `interior-color`).
    #[serde(default)]
    pub interior_color: Option<[u8; 3]>,
    /// Saydamlık (`/CA`, XFDF `opacity`).
    #[serde(default)]
    pub opacity: Option<f32>,
    pub contents: Option<String>,
    /// Temizlenmiş zengin metin XHTML (`/RC`, XFDF `<contents-richtext>`).
    #[serde(default)]
    pub rich_text: Option<String>,
    /// Varsayılan stil dizesi (`/DS`, XFDF `defaultstyle`).
    #[serde(default)]
    pub default_style: Option<String>,
    /// Varsayılan görünüm dizesi (`/DA`, XFDF `<defaultappearance>`).
    #[serde(default)]
    pub default_appearance: Option<String>,
    /// Yazar (`/T`, XFDF `title`).
    pub title: Option<String>,
    /// Konu (`/Subj`, XFDF `subject`).
    #[serde(default)]
    pub subject: Option<String>,
    /// Benzersiz ad (`/NM`, XFDF `name`).
    pub name: Option<String>,
    /// Oluşturulma tarihi (`/CreationDate`, XFDF `creationdate`).
    #[serde(default)]
    pub creation_date: Option<String>,
    /// Değiştirilme tarihi (`/M`, PDF tarih biçimi, XFDF `date`).
    pub date: Option<String>,
    /// Yanıtlanan açıklamanın `/NM` değeri (`/IRT`, XFDF `inreplyto`).
    #[serde(default)]
    pub in_reply_to: Option<String>,
    /// Yanıt türü (`/RT`, XFDF `replyType`).
    #[serde(default)]
    pub reply_type: Option<ReplyType>,
    /// Metin işaretlemesi: dörtgen başına 8 sayı (`/QuadPoints`).
    pub coords: Vec<f32>,
    /// Mürekkep çizgileri (`/InkList`).
    pub ink: Vec<Vec<[f32; 2]>>,
    /// Kenarlık kalınlığı (pt, `/BS /W`).
    pub width: Option<f32>,
    /// Çizgi/ok uç noktaları (`/L`, XFDF `start` + `end`).
    #[serde(default)]
    pub line: Option<[f32; 4]>,
    /// Çizgi uç stilleri (`/LE`, XFDF `head` + `tail`).
    #[serde(default)]
    pub line_endings: Option<[String; 2]>,
    /// Çokgen köşeleri (`/Vertices`, XFDF `<vertices>`).
    #[serde(default)]
    pub vertices: Vec<[f32; 2]>,
    /// Damga adı (`/Name`, XFDF `icon`).
    #[serde(default)]
    pub stamp_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XfdfField {
    /// Tam nitelikli ad (`parent.child`).
    pub name: String,
    pub values: Vec<String>,
    /// Zengin metin alan değeri (`/RV`, XFDF `<value-richtext>`).
    #[serde(default)]
    pub rich_value: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct XfdfData {
    pub fields: Vec<XfdfField>,
    pub annotations: Vec<XfdfAnnotation>,
    /// İçe aktarmada tanınmayan, döngülü ya da desteklenmeyen açıklamalar.
    pub skipped_annotations: usize,
    #[serde(default)]
    pub format: ExchangeFormat,
}

/// İçe aktarma isteğinin özeti; komut, veriyi belgeye uygulamadan önce döndürür.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XfdfSummary {
    pub fields: usize,
    pub annotations: usize,
    pub skipped_annotations: usize,
    #[serde(default)]
    pub format: ExchangeFormat,
    #[serde(default)]
    pub replies: usize,
}

impl XfdfData {
    pub fn summary(&self) -> XfdfSummary {
        let replies = self
            .annotations
            .iter()
            .filter(|a| a.in_reply_to.is_some())
            .count();
        XfdfSummary {
            fields: self.fields.len(),
            annotations: self.annotations.len(),
            skipped_annotations: self.skipped_annotations,
            format: self.format,
            replies,
        }
    }
}

// ---------------------------------------------------------------------------
// Yazma (XFDF)
// ---------------------------------------------------------------------------

fn escape(text: &str) -> String {
    quick_xml::escape::escape(text).into_owned()
}

fn number(value: f32) -> String {
    let rounded = (value * 10_000.0).round() / 10_000.0;
    let text = format!("{rounded:.4}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".into()
    } else {
        text.into()
    }
}

fn numbers(values: &[f32]) -> String {
    values
        .iter()
        .map(|value| number(*value))
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Default)]
struct FieldNode {
    name: String,
    values: Option<Vec<String>>,
    rich_value: Option<String>,
    children: Vec<usize>,
}

/// Arena-backed field hierarchy tree: iterative insert, serialize, and drop avoid stack
/// overflows even for deeply dotted field names (tens of thousands of `.`-separated segments).
struct FieldTree {
    nodes: Vec<FieldNode>,
}

impl FieldTree {
    fn new() -> Self {
        Self {
            nodes: vec![FieldNode::default()],
        }
    }

    fn insert<'a>(
        &mut self,
        path: impl Iterator<Item = &'a str>,
        values: &[String],
        rich_value: Option<&str>,
    ) {
        let mut current = 0usize;
        for segment in path {
            let existing = self.nodes[current]
                .children
                .iter()
                .copied()
                .find(|&child_idx| self.nodes[child_idx].name == segment);
            current = match existing {
                Some(child_idx) => child_idx,
                None => {
                    let child_idx = self.nodes.len();
                    self.nodes.push(FieldNode {
                        name: segment.to_string(),
                        ..FieldNode::default()
                    });
                    self.nodes[current].children.push(child_idx);
                    child_idx
                }
            };
        }
        self.nodes[current].values = Some(values.to_vec());
        if let Some(rv) = rich_value {
            self.nodes[current].rich_value = Some(rv.to_string());
        }
    }

    fn write_children(&self, out: &mut String) {
        enum Frame {
            Enter(usize),
            Exit,
        }
        let mut stack: Vec<Frame> = self.nodes[0]
            .children
            .iter()
            .rev()
            .copied()
            .map(Frame::Enter)
            .collect();
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Enter(idx) => {
                    let node = &self.nodes[idx];
                    out.push_str(&format!("<field name=\"{}\">", escape(&node.name)));
                    for value in node.values.iter().flatten() {
                        out.push_str(&format!("<value>{}</value>", escape(value)));
                    }
                    if let Some(rv) = node.rich_value.as_deref() {
                        if let Ok(clean) = sanitize_rich_text(rv) {
                            out.push_str("<value-richtext>");
                            out.push_str(&clean);
                            out.push_str("</value-richtext>");
                        }
                    }
                    stack.push(Frame::Exit);
                    for &child_idx in node.children.iter().rev() {
                        stack.push(Frame::Enter(child_idx));
                    }
                }
                Frame::Exit => {
                    out.push_str("</field>\n");
                }
            }
        }
    }
}

/// `data`'yı XFDF metnine çevirir; `file_name` `<f href>` olarak yazılır.
pub fn write(data: &XfdfData, file_name: &str) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xfdf xmlns=\"http://ns.adobe.com/xfdf/\" xml:space=\"preserve\">\n",
    );
    out.push_str(&format!("<f href=\"{}\"/>\n", escape(file_name)));
    if !data.fields.is_empty() {
        let mut tree = FieldTree::new();
        for field in &data.fields {
            tree.insert(
                field.name.split('.'),
                &field.values,
                field.rich_value.as_deref(),
            );
        }
        out.push_str("<fields>\n");
        tree.write_children(&mut out);
        out.push_str("</fields>\n");
    }
    if !data.annotations.is_empty() {
        out.push_str("<annots>\n");
        for annotation in &data.annotations {
            write_annotation(annotation, &mut out);
        }
        out.push_str("</annots>\n");
    }
    out.push_str("</xfdf>\n");
    out
}

fn write_annotation(annotation: &XfdfAnnotation, out: &mut String) {
    let element = annotation.kind.element();
    out.push_str(&format!(
        "<{element} page=\"{}\" rect=\"{}\"",
        annotation.page,
        numbers(&annotation.rect)
    ));
    if let Some([r, g, b]) = annotation.color {
        out.push_str(&format!(" color=\"#{r:02X}{g:02X}{b:02X}\""));
    }
    if let Some([r, g, b]) = annotation.interior_color {
        out.push_str(&format!(" interior-color=\"#{r:02X}{g:02X}{b:02X}\""));
    }
    if let Some(opacity) = annotation.opacity {
        out.push_str(&format!(" opacity=\"{}\"", number(opacity)));
    }
    for (key, value) in [
        ("name", &annotation.name),
        ("title", &annotation.title),
        ("subject", &annotation.subject),
        ("creationdate", &annotation.creation_date),
        ("date", &annotation.date),
        ("inreplyto", &annotation.in_reply_to),
        ("defaultstyle", &annotation.default_style),
    ] {
        if let Some(value) = value {
            out.push_str(&format!(" {key}=\"{}\"", escape(value)));
        }
    }
    if let Some(rt) = annotation.reply_type {
        out.push_str(&format!(" replyType=\"{}\"", rt.xfdf_value()));
    } else if annotation.in_reply_to.is_some() {
        out.push_str(" replyType=\"R\"");
    }
    if let Some(width) = annotation.width {
        out.push_str(&format!(" width=\"{}\"", number(width)));
    }
    if !annotation.coords.is_empty() {
        out.push_str(&format!(" coords=\"{}\"", numbers(&annotation.coords)));
    }
    if let Some([x1, y1, x2, y2]) = annotation.line {
        out.push_str(&format!(
            " start=\"{},{}\" end=\"{},{}\"",
            number(x1),
            number(y1),
            number(x2),
            number(y2)
        ));
    }
    if let Some([head, tail]) = annotation.line_endings.as_ref() {
        out.push_str(&format!(
            " head=\"{}\" tail=\"{}\"",
            escape(head),
            escape(tail)
        ));
    }
    if let Some(icon) = annotation.stamp_name.as_deref() {
        out.push_str(&format!(" icon=\"{}\"", escape(icon)));
    }
    out.push('>');
    if let Some(contents) = &annotation.contents {
        out.push_str(&format!("<contents>{}</contents>", escape(contents)));
    }
    if let Some(rich_text) = annotation.rich_text.as_deref() {
        if let Ok(clean) = sanitize_rich_text(rich_text) {
            out.push_str("<contents-richtext>");
            out.push_str(&clean);
            out.push_str("</contents-richtext>");
        }
    }
    if let Some(da) = annotation.default_appearance.as_deref() {
        out.push_str(&format!(
            "<defaultappearance>{}</defaultappearance>",
            escape(da)
        ));
    }
    if !annotation.ink.is_empty() {
        out.push_str("<inklist>");
        for stroke in &annotation.ink {
            let points: Vec<String> = stroke
                .iter()
                .map(|[x, y]| format!("{},{}", number(*x), number(*y)))
                .collect();
            out.push_str(&format!("<gesture>{}</gesture>", points.join(";")));
        }
        out.push_str("</inklist>");
    }
    if !annotation.vertices.is_empty() {
        let points: Vec<String> = annotation
            .vertices
            .iter()
            .map(|[x, y]| format!("{},{}", number(*x), number(*y)))
            .collect();
        out.push_str(&format!("<vertices>{}</vertices>", points.join(";")));
    }
    out.push_str(&format!("</{element}>\n"));
}

// ---------------------------------------------------------------------------
// Okuma (XFDF + otomatik FDF algılama)
// ---------------------------------------------------------------------------

fn parse_numbers(text: &str, what: &str) -> Result<Vec<f32>, String> {
    text.split([',', ' ', ';', '\n', '\r', '\t'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse::<f32>()
                .ok()
                .filter(|value| value.is_finite() && value.abs() <= MAX_COORDINATE)
                .ok_or_else(|| format!("XFDF {what} sayısı geçersiz: {part}"))
        })
        .collect()
}

fn parse_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |index: usize| u8::from_str_radix(&hex[index..index + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

fn bounded(text: String, what: &str) -> Result<String, String> {
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err(format!("XFDF {what} çok uzun"));
    }
    Ok(text)
}

fn annotation_from(kind: AnnotKind, start: &BytesStart<'_>) -> Result<XfdfAnnotation, String> {
    let mut annotation = XfdfAnnotation {
        kind,
        page: 0,
        rect: [0.0; 4],
        color: None,
        interior_color: None,
        opacity: None,
        contents: None,
        rich_text: None,
        default_style: None,
        default_appearance: None,
        title: None,
        subject: None,
        name: None,
        creation_date: None,
        date: None,
        in_reply_to: None,
        reply_type: None,
        coords: Vec::new(),
        ink: Vec::new(),
        width: None,
        line: None,
        line_endings: None,
        vertices: Vec::new(),
        stamp_name: None,
    };
    let mut has_page = false;
    let mut has_rect = false;
    let mut start_pt: Option<[f32; 2]> = None;
    let mut end_pt: Option<[f32; 2]> = None;
    let mut head_le: Option<String> = None;
    let mut tail_le: Option<String> = None;

    for attribute in start.attributes() {
        let attribute = attribute.map_err(|error| format!("XFDF özniteliği okunamadı: {error}"))?;
        let value = attribute
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|error| format!("XFDF özniteliği çözülemedi: {error}"))?
            .into_owned();
        match attribute.key.local_name().as_ref() {
            b"page" => {
                annotation.page = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("XFDF sayfa numarası geçersiz: {value}"))?;
                has_page = true;
            }
            b"rect" => {
                let rect = parse_numbers(&value, "rect")?;
                let [a, b, c, d] = rect[..] else {
                    return Err("XFDF rect dört sayı olmalı".into());
                };
                annotation.rect = [a.min(c), b.min(d), a.max(c), b.max(d)];
                has_rect = true;
            }
            b"color" => annotation.color = parse_color(&value),
            b"interior-color" => annotation.interior_color = parse_color(&value),
            b"opacity" => {
                annotation.opacity = value
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|o| o.is_finite() && (0.0..=1.0).contains(o));
            }
            b"title" => annotation.title = Some(bounded(value, "yazar adı")?),
            b"subject" => {
                let v = bounded(value, "konu")?;
                if !v.is_empty() {
                    annotation.subject = Some(v);
                }
            }
            b"name" => {
                let v = bounded(value, "açıklama adı")?;
                if !v.is_empty() {
                    annotation.name = Some(v);
                }
            }
            b"creationdate" => {
                let v = bounded(value, "oluşturulma tarihi")?;
                if !v.is_empty() {
                    annotation.creation_date = Some(v);
                }
            }
            b"date" => annotation.date = Some(bounded(value, "tarih")?),
            b"inreplyto" => {
                let v = bounded(value, "inreplyto")?;
                if !v.is_empty() {
                    annotation.in_reply_to = Some(v);
                }
            }
            b"replyType" | b"replytype" => {
                annotation.reply_type = ReplyType::from_xfdf(&value);
            }
            b"defaultstyle" => {
                annotation.default_style = sanitize_default_style(&value);
            }
            b"width" => {
                annotation.width = value
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|width| width.is_finite() && (0.0..=100.0).contains(width));
            }
            b"coords" => {
                let coords = parse_numbers(&value, "coords")?;
                if coords.len() % 8 != 0 || coords.len() > 8 * 4096 {
                    return Err("XFDF coords dörtgen başına 8 sayı olmalı".into());
                }
                annotation.coords = coords;
            }
            b"start" => {
                let pts = parse_numbers(&value, "start")?;
                if pts.len() != 2 {
                    return Err("XFDF start iki sayı olmalı".into());
                }
                start_pt = Some([pts[0], pts[1]]);
            }
            b"end" => {
                let pts = parse_numbers(&value, "end")?;
                if pts.len() != 2 {
                    return Err("XFDF end iki sayı olmalı".into());
                }
                end_pt = Some([pts[0], pts[1]]);
            }
            b"head" => {
                let v = bounded(value, "head")?;
                if !v.is_empty() && v.len() <= 64 {
                    head_le = Some(v);
                }
            }
            b"tail" => {
                let v = bounded(value, "tail")?;
                if !v.is_empty() && v.len() <= 64 {
                    tail_le = Some(v);
                }
            }
            b"icon" if kind == AnnotKind::Stamp => {
                let v = bounded(value, "stamp icon")?;
                if !v.is_empty() && v.len() <= 64 {
                    annotation.stamp_name = Some(v);
                }
            }
            _ => {}
        }
    }
    if !has_page || !has_rect {
        return Err(format!("XFDF <{}> page ve rect taşımalı", kind.element()));
    }
    if let (Some([x1, y1]), Some([x2, y2])) = (start_pt, end_pt) {
        annotation.line = Some([x1, y1, x2, y2]);
    }
    if head_le.is_some() || tail_le.is_some() {
        annotation.line_endings = Some([
            head_le.unwrap_or_else(|| "None".to_string()),
            tail_le.unwrap_or_else(|| "None".to_string()),
        ]);
    }
    Ok(annotation)
}

fn parse_gesture(text: &str) -> Result<Vec<[f32; 2]>, String> {
    let values = parse_numbers(text, "gesture")?;
    if values.len() % 2 != 0 || values.len() / 2 > crate::annotations::MAX_INK_STROKE_POINTS {
        return Err("XFDF gesture nokta çiftlerinden oluşmalı".into());
    }
    Ok(values.chunks(2).map(|pair| [pair[0], pair[1]]).collect())
}

fn parse_vertices(text: &str) -> Result<Vec<[f32; 2]>, String> {
    let values = parse_numbers(text, "vertices")?;
    if values.len() % 2 != 0 || values.len() / 2 > crate::annotations::MAX_POLYGON_VERTICES {
        return Err("XFDF vertices nokta çiftlerinden oluşmalı".into());
    }
    Ok(values.chunks(2).map(|pair| [pair[0], pair[1]]).collect())
}

#[derive(Clone, Copy)]
enum RichTextTarget {
    Annotation,
    Field,
}

/// Ayrıştırılan XFDF'in neresinde olunduğu.
enum Context {
    Fields,
    /// `<field>` iç içeliği; `<value>` içinde metin toplanır.
    Field {
        in_value: bool,
    },
    Annots,
    Annotation,
    Contents,
    DefaultStyle,
    DefaultAppearance,
    Gesture,
    Vertices,
    RichText {
        target: RichTextTarget,
    },
    /// Atlanan bir alt ağaç (desteklenmeyen açıklama vb.).
    Skip,
    Other,
}

pub(crate) fn charge_parsed_bytes(
    parsed_bytes: &mut usize,
    additional: usize,
) -> Result<(), String> {
    *parsed_bytes = parsed_bytes.saturating_add(additional);
    if *parsed_bytes > MAX_PARSED_BYTES {
        return Err("XFDF ayrıştırılan veri sınırı aşıldı".into());
    }
    Ok(())
}

struct ParseState {
    data: XfdfData,
    field_path: Vec<String>,
    field_path_bytes: usize,
    // Tam nitelikli ada göre toplanan değerler ve varsa zengin metin, belgedeki sırayla.
    field_entries: Vec<(String, Vec<String>, Option<String>)>,
    field_index: HashMap<String, usize>,
    parsed_bytes: usize,
    current: Option<XfdfAnnotation>,
    buffer: String,
    rich_depth: usize,
    rich_target: Option<RichTextTarget>,
    rich_buffer: String,
}

impl ParseState {
    fn new() -> Self {
        Self {
            data: XfdfData::default(),
            field_path: Vec::new(),
            field_path_bytes: 0,
            field_entries: Vec::new(),
            field_index: HashMap::new(),
            parsed_bytes: 0,
            current: None,
            buffer: String::new(),
            rich_depth: 0,
            rich_target: None,
            rich_buffer: String::new(),
        }
    }

    fn push_field_segment(&mut self, segment: String) -> Result<(), String> {
        if self.field_path.len() >= MAX_FIELD_DEPTH {
            return Err("XFDF alan iç içelik sınırı aşıldı".into());
        }
        let segment = bounded(segment, "alan adı")?;
        let sep = usize::from(!self.field_path.is_empty());
        let next_bytes = self
            .field_path_bytes
            .saturating_add(sep)
            .saturating_add(segment.len());
        if next_bytes > MAX_FIELD_NAME_BYTES {
            return Err("XFDF alan yolu çok uzun".into());
        }
        self.field_path.push(segment);
        self.field_path_bytes = next_bytes;
        Ok(())
    }

    fn pop_field_segment(&mut self) {
        if let Some(popped) = self.field_path.pop() {
            let sep = usize::from(!self.field_path.is_empty());
            self.field_path_bytes = self
                .field_path_bytes
                .saturating_sub(popped.len().saturating_add(sep));
        }
    }

    fn record_field_value(&mut self, value: String) -> Result<(), String> {
        let name = self.field_path.join(".");
        if name.len() > MAX_FIELD_NAME_BYTES {
            return Err("XFDF alan yolu çok uzun".into());
        }
        if let Some(&index) = self.field_index.get(&name) {
            let (_, values, _) = &mut self.field_entries[index];
            if values.len() >= MAX_FIELD_VALUES {
                return Err(format!("XFDF alanı {name} için çok fazla değer"));
            }
            charge_parsed_bytes(&mut self.parsed_bytes, value.len())?;
            values.push(value);
        } else {
            if self.field_entries.len() >= MAX_ITEMS {
                return Err("XFDF'te çok fazla alan var".into());
            }
            charge_parsed_bytes(
                &mut self.parsed_bytes,
                name.len().saturating_add(value.len()),
            )?;
            let index = self.field_entries.len();
            self.field_index.insert(name.clone(), index);
            self.field_entries.push((name, vec![value], None));
        }
        Ok(())
    }

    fn record_field_rich_value(&mut self, rich_value: String) -> Result<(), String> {
        let name = self.field_path.join(".");
        if name.is_empty() {
            return Ok(());
        }
        if name.len() > MAX_FIELD_NAME_BYTES {
            return Err("XFDF alan yolu çok uzun".into());
        }
        if let Some(&index) = self.field_index.get(&name) {
            charge_parsed_bytes(&mut self.parsed_bytes, rich_value.len())?;
            let (_, _, slot) = &mut self.field_entries[index];
            *slot = Some(rich_value);
        } else {
            if self.field_entries.len() >= MAX_ITEMS {
                return Err("XFDF'te çok fazla alan var".into());
            }
            charge_parsed_bytes(
                &mut self.parsed_bytes,
                name.len().saturating_add(rich_value.len()),
            )?;
            let index = self.field_entries.len();
            self.field_index.insert(name.clone(), index);
            self.field_entries
                .push((name, Vec::new(), Some(rich_value)));
        }
        Ok(())
    }
}

/// Ham baytları başlığa göre otomatik algılayarak FDF (`%FDF-`) veya XFDF (UTF-8 XML) olarak ayrıştırır.
pub fn parse_bytes(bytes: &[u8]) -> Result<XfdfData, String> {
    if bytes.len() > MAX_XFDF_BYTES {
        return Err("Dosya 16 MiB sınırını aşıyor".into());
    }
    match detect_format(bytes) {
        ExchangeFormat::Fdf => fdf::parse_fdf(bytes),
        ExchangeFormat::Xfdf => {
            let text = std::str::from_utf8(bytes)
                .map_err(|error| format!("XFDF geçerli UTF-8 değil: {error}"))?;
            let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
            parse(text)
        }
    }
}

/// XFDF metnini ayrıştırır.
pub fn parse(text: &str) -> Result<XfdfData, String> {
    if text.len() > MAX_XFDF_BYTES {
        return Err("XFDF dosyası 16 MiB sınırını aşıyor".into());
    }
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut reader = quick_xml::Reader::from_str(text);
    reader.config_mut().trim_text(false);
    let mut state = ParseState::new();
    let mut stack: Vec<Context> = Vec::new();
    let mut seen_root = false;
    loop {
        let event = reader
            .read_event()
            .map_err(|error| format!("XFDF ayrıştırılamadı: {error}"))?;

        if let Event::DocType(_) = event {
            return Err("XFDF içinde DOCTYPE/ENTITY yasaktır".into());
        }
        if let Event::PI(_) = event {
            return Err("XFDF içinde XML işleme yönergesi yasaktır".into());
        }

        // `<contents-richtext>` veya `<value-richtext>` içindeyken tüm alt XML ham yakalanır
        // ve kapanışta `sanitize_rich_text` ile doğrulanıp temizlenir.
        if state.rich_depth > 0 {
            match event {
                Event::Start(start) => {
                    if stack.len().saturating_add(state.rich_depth) >= MAX_XML_DEPTH {
                        return Err("XFDF iç içelik sınırı aşıldı".into());
                    }
                    state.rich_depth += 1;
                    state.rich_buffer.push('<');
                    state
                        .rich_buffer
                        .push_str(&String::from_utf8_lossy(start.as_ref()));
                    state.rich_buffer.push('>');
                }
                Event::Empty(start) => {
                    state.rich_buffer.push('<');
                    state
                        .rich_buffer
                        .push_str(&String::from_utf8_lossy(start.as_ref()));
                    state.rich_buffer.push_str("/>");
                }
                Event::End(end) => {
                    state.rich_depth -= 1;
                    if state.rich_depth == 0 {
                        let context = stack.pop().ok_or("XFDF öğeleri dengesiz")?;
                        close(context, &mut state)?;
                    } else {
                        state.rich_buffer.push_str("</");
                        state
                            .rich_buffer
                            .push_str(&String::from_utf8_lossy(end.as_ref()));
                        state.rich_buffer.push('>');
                    }
                }
                Event::Text(text) => {
                    state
                        .rich_buffer
                        .push_str(&String::from_utf8_lossy(text.as_ref()));
                }
                Event::GeneralRef(reference) => {
                    state.rich_buffer.push('&');
                    state
                        .rich_buffer
                        .push_str(&String::from_utf8_lossy(reference.as_ref()));
                    state.rich_buffer.push(';');
                }
                Event::CData(cdata) => {
                    state.rich_buffer.push_str("<![CDATA[");
                    state
                        .rich_buffer
                        .push_str(&String::from_utf8_lossy(cdata.as_ref()));
                    state.rich_buffer.push_str("]]>");
                }
                Event::Eof => return Err("XFDF zengin metin etiketi kapatılmamış".into()),
                _ => {}
            }
            if state.rich_buffer.len() > MAX_TEXT_CHARS * 4 {
                return Err("XFDF zengin metni çok uzun".into());
            }
            continue;
        }

        let is_empty = matches!(event, Event::Empty(_));
        match event {
            Event::Start(start) | Event::Empty(start) => {
                if stack.len() >= MAX_XML_DEPTH {
                    return Err("XFDF iç içelik sınırı aşıldı".into());
                }
                let name = start.local_name();
                let name = name.as_ref();
                let parent = stack.last();
                let context = match (parent, name) {
                    (None, b"xfdf") => {
                        seen_root = true;
                        Context::Other
                    }
                    (None, _) => return Err("XFDF kök öğesi <xfdf> olmalı".into()),
                    (Some(Context::Other), b"fields") if stack.len() == 1 => Context::Fields,
                    (Some(Context::Other), b"annots") if stack.len() == 1 => Context::Annots,
                    (Some(Context::Fields | Context::Field { .. }), b"field") => {
                        let field_name = start
                            .attributes()
                            .filter_map(Result::ok)
                            .find(|attribute| attribute.key.local_name().as_ref() == b"name")
                            .and_then(|attribute| {
                                attribute.normalized_value(XmlVersion::Implicit1_0).ok()
                            })
                            .map(|value| value.into_owned())
                            .ok_or("XFDF <field> name taşımalı")?;
                        state.push_field_segment(field_name)?;
                        Context::Field { in_value: false }
                    }
                    (Some(Context::Field { .. }), b"value") => {
                        state.buffer.clear();
                        Context::Field { in_value: true }
                    }
                    (Some(Context::Field { .. }), b"value-richtext") => {
                        state.rich_buffer.clear();
                        if !is_empty {
                            state.rich_depth = 1;
                            state.rich_target = Some(RichTextTarget::Field);
                        }
                        Context::RichText {
                            target: RichTextTarget::Field,
                        }
                    }
                    (Some(Context::Annots), _) => match AnnotKind::from_element(name) {
                        Some(kind) => {
                            if state.data.annotations.len() >= MAX_ITEMS {
                                return Err("XFDF'te çok fazla açıklama var".into());
                            }
                            state.current = Some(annotation_from(kind, &start)?);
                            Context::Annotation
                        }
                        None => {
                            state.data.skipped_annotations += 1;
                            Context::Skip
                        }
                    },
                    (Some(Context::Annotation), b"contents") => {
                        state.buffer.clear();
                        Context::Contents
                    }
                    (Some(Context::Annotation), b"contents-richtext") => {
                        state.rich_buffer.clear();
                        if !is_empty {
                            state.rich_depth = 1;
                            state.rich_target = Some(RichTextTarget::Annotation);
                        }
                        Context::RichText {
                            target: RichTextTarget::Annotation,
                        }
                    }
                    (Some(Context::Annotation), b"defaultstyle") => {
                        state.buffer.clear();
                        Context::DefaultStyle
                    }
                    (Some(Context::Annotation), b"defaultappearance") => {
                        state.buffer.clear();
                        Context::DefaultAppearance
                    }
                    (Some(Context::Annotation), b"vertices") => {
                        state.buffer.clear();
                        Context::Vertices
                    }
                    (Some(Context::Annotation), b"inklist") => Context::Other,
                    (Some(Context::Other), b"gesture") if state.current.is_some() => {
                        state.buffer.clear();
                        Context::Gesture
                    }
                    _ => Context::Skip,
                };
                if is_empty {
                    close(context, &mut state)?;
                } else {
                    stack.push(context);
                }
            }
            Event::End(_) => {
                let context = stack.pop().ok_or("XFDF öğeleri dengesiz")?;
                close(context, &mut state)?;
            }
            Event::Text(text) => {
                if matches!(
                    stack.last(),
                    Some(
                        Context::Field { in_value: true }
                            | Context::Contents
                            | Context::DefaultStyle
                            | Context::DefaultAppearance
                            | Context::Gesture
                            | Context::Vertices
                    )
                ) {
                    let decoded = text
                        .xml_content(XmlVersion::Implicit1_0)
                        .map_err(|error| format!("XFDF metni çözülemedi: {error}"))?;
                    state.buffer.push_str(&decoded);
                }
            }
            Event::GeneralRef(reference) => {
                if matches!(
                    stack.last(),
                    Some(
                        Context::Field { in_value: true }
                            | Context::Contents
                            | Context::DefaultStyle
                            | Context::DefaultAppearance
                            | Context::Gesture
                            | Context::Vertices
                    )
                ) {
                    let name = reference
                        .decode()
                        .map_err(|error| format!("XFDF metni çözülemedi: {error}"))?;
                    let entity = format!("&{name};");
                    let resolved = quick_xml::escape::unescape(&entity)
                        .map_err(|error| format!("XFDF metni çözülemedi: {error}"))?;
                    state.buffer.push_str(&resolved);
                }
            }
            Event::CData(cdata) => {
                if matches!(
                    stack.last(),
                    Some(
                        Context::Field { in_value: true }
                            | Context::Contents
                            | Context::DefaultStyle
                            | Context::DefaultAppearance
                            | Context::Gesture
                            | Context::Vertices
                    )
                ) {
                    state.buffer.push_str(&String::from_utf8_lossy(&cdata));
                }
            }
            Event::Eof => break,
            _ => {}
        }
        if state.buffer.len() > MAX_TEXT_CHARS * 4 {
            return Err("XFDF metni çok uzun".into());
        }
    }
    if !seen_root {
        return Err("XFDF kök öğesi <xfdf> bulunamadı".into());
    }
    state.data.fields = state
        .field_entries
        .into_iter()
        .map(|(name, mut values, rich_value)| {
            if values.is_empty() {
                if let Some(rv) = rich_value.as_deref() {
                    let plain = rich_text_to_plain_text(rv);
                    if !plain.is_empty() {
                        values.push(plain);
                    }
                }
            }
            XfdfField {
                name,
                values,
                rich_value,
            }
        })
        .collect();
    state.data.format = ExchangeFormat::Xfdf;
    Ok(state.data)
}

pub(crate) fn annotation_payload_bytes(annotation: &XfdfAnnotation) -> usize {
    let text_bytes = annotation
        .contents
        .as_ref()
        .map_or(0, String::len)
        .saturating_add(annotation.rich_text.as_ref().map_or(0, String::len))
        .saturating_add(annotation.default_style.as_ref().map_or(0, String::len))
        .saturating_add(
            annotation
                .default_appearance
                .as_ref()
                .map_or(0, String::len),
        )
        .saturating_add(annotation.title.as_ref().map_or(0, String::len))
        .saturating_add(annotation.subject.as_ref().map_or(0, String::len))
        .saturating_add(annotation.name.as_ref().map_or(0, String::len))
        .saturating_add(annotation.creation_date.as_ref().map_or(0, String::len))
        .saturating_add(annotation.date.as_ref().map_or(0, String::len))
        .saturating_add(annotation.in_reply_to.as_ref().map_or(0, String::len))
        .saturating_add(annotation.stamp_name.as_ref().map_or(0, String::len));
    let coords_bytes = annotation
        .coords
        .len()
        .saturating_mul(std::mem::size_of::<f32>());
    let ink_bytes = annotation.ink.iter().fold(0usize, |acc, stroke| {
        acc.saturating_add(stroke.len().saturating_mul(std::mem::size_of::<[f32; 2]>()))
    });
    let vertices_bytes = annotation
        .vertices
        .len()
        .saturating_mul(std::mem::size_of::<[f32; 2]>());
    text_bytes
        .saturating_add(coords_bytes)
        .saturating_add(ink_bytes)
        .saturating_add(vertices_bytes)
}

fn close(context: Context, state: &mut ParseState) -> Result<(), String> {
    match context {
        Context::Field { in_value: true } => {
            let value = bounded(std::mem::take(&mut state.buffer), "alan değeri")?;
            state.record_field_value(value)?;
        }
        Context::Field { in_value: false } => {
            state.pop_field_segment();
        }
        Context::Contents => {
            if let Some(annotation) = state.current.as_mut() {
                annotation.contents = Some(bounded(
                    std::mem::take(&mut state.buffer),
                    "açıklama metni",
                )?);
            }
        }
        Context::DefaultStyle => {
            let raw = bounded(std::mem::take(&mut state.buffer), "defaultstyle")?;
            if let Some(annotation) = state.current.as_mut() {
                if let Some(clean) = sanitize_default_style(&raw) {
                    annotation.default_style = Some(clean);
                }
            }
        }
        Context::DefaultAppearance => {
            let raw = bounded(std::mem::take(&mut state.buffer), "defaultappearance")?;
            if let Some(annotation) = state.current.as_mut() {
                let trimmed = raw.trim();
                if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
                    annotation.default_appearance = Some(trimmed.to_string());
                }
            }
        }
        Context::RichText { target } => {
            state.rich_target = None;
            let raw = std::mem::take(&mut state.rich_buffer);
            if !raw.trim().is_empty() {
                let sanitized = sanitize_rich_text(&raw)?;
                match target {
                    RichTextTarget::Annotation => {
                        if let Some(annotation) = state.current.as_mut() {
                            annotation.rich_text = Some(sanitized);
                        }
                    }
                    RichTextTarget::Field => {
                        state.record_field_rich_value(sanitized)?;
                    }
                }
            }
        }
        Context::Gesture => {
            if let Some(annotation) = state.current.as_mut() {
                if annotation.ink.len() >= crate::annotations::MAX_INK_STROKES {
                    return Err("XFDF mürekkep açıklamasında çok fazla çizgi var".into());
                }
                let stroke = parse_gesture(&state.buffer)?;
                if !stroke.is_empty() {
                    annotation.ink.push(stroke);
                }
            }
            state.buffer.clear();
        }
        Context::Vertices => {
            if let Some(annotation) = state.current.as_mut() {
                annotation.vertices = parse_vertices(&state.buffer)?;
            }
            state.buffer.clear();
        }
        Context::Annotation => {
            if let Some(mut annotation) = state.current.take() {
                if annotation
                    .contents
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    if let Some(rc) = annotation.rich_text.as_deref() {
                        let plain = rich_text_to_plain_text(rc);
                        if !plain.is_empty() {
                            annotation.contents = Some(plain);
                        }
                    }
                }
                // Çizgisiz mürekkep veya 3 köşeden az çokgen çizilemez.
                if (annotation.kind == AnnotKind::Ink && annotation.ink.is_empty())
                    || (annotation.kind == AnnotKind::Polygon && annotation.vertices.len() < 3)
                {
                    state.data.skipped_annotations += 1;
                } else {
                    charge_parsed_bytes(
                        &mut state.parsed_bytes,
                        annotation_payload_bytes(&annotation),
                    )?;
                    state.data.annotations.push(annotation);
                }
            }
        }
        Context::Fields | Context::Annots | Context::Skip | Context::Other => {}
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Topolojik IRT sıralama ve döngü kırıcı/atlayıcı
// ---------------------------------------------------------------------------

/// İçe aktarılacak açıklamaları aynı sayfa içindeki `in_reply_to -> name` bağımlılıklarına
/// göre topolojik olarak sıralar (ebeveynler daima yanıtlardan önce gelir).
///
/// Kendi kendine veya karşılıklı döngü oluşturan (`A -> B -> A`) ve bunlara bağlı yanıtlar
/// güvenle atlanır; dönen `(sıralı_liste, döngü_nedeniyle_atlanan_sayı)` çifti asla döngü
/// içermez.
pub(crate) fn order_annotations_topologically(
    annotations: Vec<XfdfAnnotation>,
) -> (Vec<XfdfAnnotation>, usize) {
    let n = annotations.len();
    if n <= 1 {
        if n == 1 {
            let a = &annotations[0];
            if let (Some(nm), Some(irt)) = (a.name.as_deref(), a.in_reply_to.as_deref()) {
                if nm == irt {
                    return (Vec::new(), 1);
                }
            }
        }
        return (annotations, 0);
    }

    // Sayfa + /NM -> toplu içindeki ilk açıklamanın indeksi.
    let mut owner_by_page_nm: HashMap<(u32, &str), usize> = HashMap::new();
    for (idx, annot) in annotations.iter().enumerate() {
        if let Some(nm) = annot.name.as_deref() {
            owner_by_page_nm.entry((annot.page, nm)).or_insert(idx);
        }
    }

    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut in_degree: Vec<usize> = vec![0; n];
    let mut self_cyclic: Vec<bool> = vec![false; n];

    for (idx, annot) in annotations.iter().enumerate() {
        let Some(irt) = annot.in_reply_to.as_deref() else {
            continue;
        };
        if annot.name.as_deref() == Some(irt) {
            self_cyclic[idx] = true;
            continue;
        }
        if let Some(&parent_idx) = owner_by_page_nm.get(&(annot.page, irt)) {
            if parent_idx == idx {
                self_cyclic[idx] = true;
            } else {
                dependents[parent_idx].push(idx);
                in_degree[idx] += 1;
            }
        }
    }

    let mut ready: BTreeSet<usize> = BTreeSet::new();
    for idx in 0..n {
        if !self_cyclic[idx] && in_degree[idx] == 0 {
            ready.insert(idx);
        }
    }

    let mut order = Vec::with_capacity(n);
    while let Some(idx) = ready.pop_first() {
        order.push(idx);
        for &child in &dependents[idx] {
            if self_cyclic[child] {
                continue;
            }
            in_degree[child] -= 1;
            if in_degree[child] == 0 {
                ready.insert(child);
            }
        }
    }

    let skipped_cyclic = n - order.len();
    let mut slots: Vec<Option<XfdfAnnotation>> = annotations.into_iter().map(Some).collect();
    let ordered = order
        .into_iter()
        .filter_map(|idx| slots[idx].take())
        .collect();
    (ordered, skipped_cyclic)
}

// ---------------------------------------------------------------------------
// Belgeden okuma (dışa aktarma — PDFium + lopdf yapısal zenginleştirme)
// ---------------------------------------------------------------------------

const COLORTYPE_COLOR: FPDFANNOT_COLORTYPE = 0;
const COLORTYPE_INTERIOR_COLOR: FPDFANNOT_COLORTYPE = 1;

fn read_string(
    bindings: &dyn PdfiumLibraryBindings,
    annotation: FPDF_ANNOTATION,
    key: &str,
) -> Option<String> {
    let length = bindings.FPDFAnnot_GetStringValue(annotation, key, std::ptr::null_mut(), 0);
    // UTF-16LE, sonlandırıcı dahil; yalnız sonlandırıcı boş metindir.
    if length <= 2 || length > (MAX_TEXT_CHARS as c_ulong) * 4 {
        return None;
    }
    let mut buffer = vec![0u16; (length / 2) as usize];
    let written = bindings.FPDFAnnot_GetStringValue(annotation, key, buffer.as_mut_ptr(), length);
    if written != length {
        return None;
    }
    buffer.pop();
    Some(String::from_utf16_lossy(&buffer)).filter(|text| !text.is_empty())
}

/// `/C` (yoksa `/IC`). PDFium görünüm akışı olan açıklamada rengi vermez; o zaman görünümün
/// ilk yolunun rengi alınır (`annotations::annotation_display_color` gibi).
fn read_color(
    bindings: &dyn PdfiumLibraryBindings,
    annotation: FPDF_ANNOTATION,
    appearance: Option<&PdfPageAnnotation<'_>>,
) -> Option<[u8; 3]> {
    for color_type in [COLORTYPE_COLOR, COLORTYPE_INTERIOR_COLOR] {
        let (mut r, mut g, mut b, mut a) = (0, 0, 0, 0);
        if bindings.is_true(
            bindings.FPDFAnnot_GetColor(annotation, color_type, &mut r, &mut g, &mut b, &mut a),
        ) {
            return Some([r as u8, g as u8, b as u8]);
        }
    }
    let path = appearance?
        .objects()
        .iter()
        .next()?
        .as_path_object()
        .map(|path| match path.fill_mode() {
            Ok(PdfPathFillMode::None) => path.stroke_color().ok(),
            Ok(_) => path.fill_color().ok(),
            Err(_) => None,
        })??;
    Some([path.red(), path.green(), path.blue()])
}

fn lopdf_obj_as_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Real(v) if v.is_finite() => Some(*v),
        Object::Integer(v) => Some(*v as f32),
        _ => None,
    }
}

fn lopdf_read_text_or_stream(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<String> {
    let resolved = resolve_obj(doc, dict.get(key).ok()?)?;
    match resolved {
        Object::String(bytes, _) => {
            let decoded = fdf::decode_fdf_text(bytes);
            if decoded.is_empty() || decoded.chars().count() > MAX_TEXT_CHARS {
                None
            } else {
                Some(decoded)
            }
        }
        Object::Stream(stream) => {
            let bytes = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            if bytes.len() > MAX_TEXT_CHARS * 4 {
                return None;
            }
            let decoded = fdf::decode_fdf_text(&bytes);
            if decoded.is_empty() || decoded.chars().count() > MAX_TEXT_CHARS {
                None
            } else {
                Some(decoded)
            }
        }
        _ => None,
    }
}

fn lopdf_read_color(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<[u8; 3]> {
    let arr = resolve_obj(doc, dict.get(key).ok()?)?.as_array().ok()?;
    if arr.is_empty() {
        return None;
    }
    let mut vals = Vec::with_capacity(arr.len());
    for item in arr {
        vals.push(lopdf_obj_as_f32(resolve_obj(doc, item)?)?);
    }
    let rgb = pdf_color_array_to_rgb(&vals)?;
    Some([
        (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    ])
}

fn lopdf_read_f32_array(
    doc: &Document,
    dict: &Dictionary,
    key: &[u8],
    max_len: usize,
) -> Option<Vec<f32>> {
    let arr = resolve_obj(doc, dict.get(key).ok()?)?.as_array().ok()?;
    if arr.len() > max_len {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let v = lopdf_obj_as_f32(resolve_obj(doc, item)?)?;
        if v.abs() > MAX_COORDINATE {
            return None;
        }
        out.push(v);
    }
    Some(out)
}

fn lopdf_irt_chain_is_cyclic(doc: &Document, self_id: Option<ObjectId>, irt_id: ObjectId) -> bool {
    let mut visited = HashSet::new();
    if let Some(id) = self_id {
        visited.insert(id);
    }
    let mut current = irt_id;
    for _ in 0..MAX_STRUCTURAL_DEPTH {
        if !visited.insert(current) {
            return true;
        }
        let Ok(obj) = doc.get_object(current) else {
            return false;
        };
        let Ok(dict) = obj.as_dict() else {
            return false;
        };
        match dict.get(b"IRT") {
            Ok(Object::Reference(next_id)) => current = *next_id,
            _ => return false,
        }
    }
    true
}

struct StructuralPageAnnots<'a> {
    doc: &'a Document,
    entries: &'a [Object],
    obj_id_to_index: HashMap<ObjectId, usize>,
    nm_by_index: Vec<Option<String>>,
}

impl<'a> StructuralPageAnnots<'a> {
    fn for_page(doc: &'a Document, page_index: u32) -> Option<Self> {
        let page_num = page_index.checked_add(1)?;
        let &page_id = doc.get_pages().get(&page_num)?;
        let page_dict = doc.get_dictionary(page_id).ok()?;
        let entries = page_dict
            .get(b"Annots")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_array().ok())?;

        let mut obj_id_to_index = HashMap::with_capacity(entries.len());
        let mut nm_by_index = Vec::with_capacity(entries.len());
        let mut used_nms: HashSet<String> = HashSet::new();
        let mut irt_targets: HashSet<ObjectId> = HashSet::new();

        for (idx, entry) in entries.iter().enumerate() {
            if let Ok(obj_id) = entry.as_reference() {
                obj_id_to_index.entry(obj_id).or_insert(idx);
            }
            let dict = resolve_obj(doc, entry).and_then(|o| o.as_dict().ok());
            let nm = dict.and_then(|d| lopdf_read_text_or_stream(doc, d, b"NM"));
            if let Some(ref s) = nm {
                used_nms.insert(s.clone());
            }
            if let Some(Ok(Object::Reference(irt_id))) = dict.map(|d| d.get(b"IRT")) {
                irt_targets.insert(*irt_id);
            }
            nm_by_index.push(nm);
        }

        // Bir ebeveyn `/IRT` ile hedeflenmişse ve `/NM` taşımıyorsa deterministik `/NM` üret
        // ki dışa aktarmada yanıt bağlantısı asla kopmasın.
        for (idx, entry) in entries.iter().enumerate() {
            if let Ok(obj_id) = entry.as_reference() {
                if irt_targets.contains(&obj_id) && nm_by_index[idx].is_none() {
                    let mut candidate = format!("ag-export-p{page_index}-a{idx}");
                    let mut suffix = 1u32;
                    while used_nms.contains(&candidate) {
                        candidate = format!("ag-export-p{page_index}-a{idx}-{suffix}");
                        suffix += 1;
                    }
                    used_nms.insert(candidate.clone());
                    nm_by_index[idx] = Some(candidate);
                }
            }
        }

        Some(Self {
            doc,
            entries,
            obj_id_to_index,
            nm_by_index,
        })
    }

    fn enrich(&self, index: usize, annotation: &mut XfdfAnnotation) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        let self_id = entry.as_reference().ok();
        let Some(dict) = resolve_obj(self.doc, entry).and_then(|o| o.as_dict().ok()) else {
            return;
        };

        if let Some(nm) = self.nm_by_index.get(index).and_then(|v| v.clone()) {
            annotation.name = Some(nm);
        }
        if annotation.title.is_none() {
            annotation.title = lopdf_read_text_or_stream(self.doc, dict, b"T");
        }
        if annotation.subject.is_none() {
            annotation.subject = lopdf_read_text_or_stream(self.doc, dict, b"Subj");
        }
        if annotation.creation_date.is_none() {
            annotation.creation_date = lopdf_read_text_or_stream(self.doc, dict, b"CreationDate");
        }
        if annotation.date.is_none() {
            annotation.date = lopdf_read_text_or_stream(self.doc, dict, b"M");
        }
        if annotation.contents.is_none() {
            annotation.contents = lopdf_read_text_or_stream(self.doc, dict, b"Contents");
        }

        if let Some(raw_rc) = lopdf_read_text_or_stream(self.doc, dict, b"RC") {
            if let Ok(clean) = sanitize_rich_text(&raw_rc) {
                annotation.rich_text = Some(clean);
            }
        }
        if let Some(raw_ds) = lopdf_read_text_or_stream(self.doc, dict, b"DS") {
            annotation.default_style = sanitize_default_style(&raw_ds);
        }
        if annotation.kind == AnnotKind::FreeText {
            annotation.default_appearance = lopdf_read_text_or_stream(self.doc, dict, b"DA");
        }

        // /C ve /IC (PDFium AP taşıyan Line/Polygon/FreeText/Stamp için /C döndürmeyebilir).
        if let Some(c) = lopdf_read_color(self.doc, dict, b"C") {
            annotation.color = Some(c);
        } else if annotation.kind == AnnotKind::FreeText {
            if let Some(da) = annotation.default_appearance.as_deref() {
                if let Some(rgb) = crate::forms::parse_da_string(da).text_color {
                    annotation.color = Some([
                        (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                        (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                        (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    ]);
                }
            }
        }
        if annotation.kind != AnnotKind::Text {
            annotation.interior_color = lopdf_read_color(self.doc, dict, b"IC");
        }
        if let Some(ca) = dict
            .get(b"CA")
            .ok()
            .and_then(|o| resolve_obj(self.doc, o))
            .and_then(lopdf_obj_as_f32)
            .filter(|v| (0.0..=1.0).contains(v))
        {
            if (ca - 1.0).abs() > 1e-4 {
                annotation.opacity = Some(ca);
            }
        }

        // /IRT ve /RT
        if let Ok(Object::Reference(irt_id)) = dict.get(b"IRT") {
            if !lopdf_irt_chain_is_cyclic(self.doc, self_id, *irt_id) {
                if let Some(&parent_idx) = self.obj_id_to_index.get(irt_id) {
                    if let Some(parent_nm) =
                        self.nm_by_index.get(parent_idx).and_then(|v| v.clone())
                    {
                        annotation.in_reply_to = Some(parent_nm);
                        let rt = dict
                            .get(b"RT")
                            .ok()
                            .and_then(|o| resolve_obj(self.doc, o))
                            .and_then(|o| o.as_name().ok())
                            .and_then(ReplyType::from_pdf_name)
                            .unwrap_or(ReplyType::Reply);
                        annotation.reply_type = Some(rt);
                    }
                }
            }
        }

        // Tip-özel yapısal geometri ve özellikler.
        match annotation.kind {
            AnnotKind::Line => {
                if let Some(vals) = lopdf_read_f32_array(self.doc, dict, b"L", 4) {
                    if vals.len() == 4 {
                        annotation.line = Some([vals[0], vals[1], vals[2], vals[3]]);
                    }
                }
                if let Some(arr) = dict
                    .get(b"LE")
                    .ok()
                    .and_then(|o| resolve_obj(self.doc, o))
                    .and_then(|o| o.as_array().ok())
                    .filter(|a| a.len() == 2)
                {
                    let head = resolve_obj(self.doc, &arr[0])
                        .and_then(|o| o.as_name().ok())
                        .and_then(|b| std::str::from_utf8(b).ok())
                        .map(str::to_string);
                    let tail = resolve_obj(self.doc, &arr[1])
                        .and_then(|o| o.as_name().ok())
                        .and_then(|b| std::str::from_utf8(b).ok())
                        .map(str::to_string);
                    if let (Some(h), Some(t)) = (head, tail) {
                        annotation.line_endings = Some([h, t]);
                    }
                }
            }
            AnnotKind::Polygon => {
                if let Some(vals) = lopdf_read_f32_array(
                    self.doc,
                    dict,
                    b"Vertices",
                    crate::annotations::MAX_POLYGON_VERTICES * 2,
                ) {
                    if vals.len() >= 6 && vals.len() % 2 == 0 {
                        annotation.vertices = vals.chunks(2).map(|p| [p[0], p[1]]).collect();
                    }
                }
            }
            AnnotKind::Stamp => {
                annotation.stamp_name = dict
                    .get(b"Name")
                    .ok()
                    .and_then(|o| resolve_obj(self.doc, o))
                    .and_then(|o| o.as_name().ok())
                    .and_then(|b| std::str::from_utf8(b).ok())
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                    .map(str::to_string);
            }
            _ => {}
        }

        if annotation.width.is_none()
            && matches!(
                annotation.kind,
                AnnotKind::Line | AnnotKind::Polygon | AnnotKind::Square | AnnotKind::Circle
            )
        {
            annotation.width = dict
                .get(b"BS")
                .ok()
                .and_then(|o| resolve_obj(self.doc, o))
                .and_then(|o| o.as_dict().ok())
                .and_then(|bs| bs.get(b"W").ok())
                .and_then(|o| resolve_obj(self.doc, o))
                .and_then(lopdf_obj_as_f32)
                .filter(|w| (0.0..=100.0).contains(w));
        }
    }
}

fn read_annotation(
    bindings: &dyn PdfiumLibraryBindings,
    annotation: FPDF_ANNOTATION,
    appearance: Option<&PdfPageAnnotation<'_>>,
    kind: AnnotKind,
    page: u32,
) -> Option<XfdfAnnotation> {
    let mut rect = FS_RECTF {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    if !bindings.is_true(bindings.FPDFAnnot_GetRect(annotation, &mut rect)) {
        return None;
    }
    let mut coords = Vec::new();
    if kind.is_text_markup() {
        let count = bindings.FPDFAnnot_CountAttachmentPoints(annotation);
        for index in 0..count.min(4096) {
            let mut quad = FS_QUADPOINTSF {
                x1: 0.0,
                y1: 0.0,
                x2: 0.0,
                y2: 0.0,
                x3: 0.0,
                y3: 0.0,
                x4: 0.0,
                y4: 0.0,
            };
            if bindings
                .is_true(bindings.FPDFAnnot_GetAttachmentPoints(annotation, index, &mut quad))
            {
                coords.extend([
                    quad.x1, quad.y1, quad.x2, quad.y2, quad.x3, quad.y3, quad.x4, quad.y4,
                ]);
            }
        }
    }
    let mut ink = Vec::new();
    if kind == AnnotKind::Ink {
        let strokes = bindings
            .FPDFAnnot_GetInkListCount(annotation)
            .min(crate::annotations::MAX_INK_STROKES as c_ulong);
        for stroke in 0..strokes {
            let points =
                bindings.FPDFAnnot_GetInkListPath(annotation, stroke, std::ptr::null_mut(), 0);
            let points = points.min(crate::annotations::MAX_INK_STROKE_POINTS as c_ulong);
            let mut buffer = vec![FS_POINTF { x: 0.0, y: 0.0 }; points as usize];
            let read =
                bindings.FPDFAnnot_GetInkListPath(annotation, stroke, buffer.as_mut_ptr(), points);
            buffer.truncate(read.min(points) as usize);
            if !buffer.is_empty() {
                ink.push(buffer.iter().map(|point| [point.x, point.y]).collect());
            }
        }
        if ink.is_empty() {
            return None;
        }
    }
    let (mut horizontal, mut vertical, mut width) = (0.0, 0.0, 0.0);
    let width = (bindings.is_true(bindings.FPDFAnnot_GetBorder(
        annotation,
        &mut horizontal,
        &mut vertical,
        &mut width,
    )) && matches!(kind, AnnotKind::Square | AnnotKind::Circle | AnnotKind::Ink))
    .then_some(width);
    Some(XfdfAnnotation {
        kind,
        page,
        rect: [
            rect.left.min(rect.right),
            rect.bottom.min(rect.top),
            rect.left.max(rect.right),
            rect.bottom.max(rect.top),
        ],
        color: read_color(bindings, annotation, appearance),
        interior_color: None,
        opacity: None,
        contents: read_string(bindings, annotation, "Contents"),
        rich_text: None,
        default_style: None,
        default_appearance: None,
        title: read_string(bindings, annotation, "T"),
        subject: read_string(bindings, annotation, "Subj"),
        name: read_string(bindings, annotation, "NM"),
        creation_date: read_string(bindings, annotation, "CreationDate"),
        date: read_string(bindings, annotation, "M"),
        in_reply_to: None,
        reply_type: None,
        coords,
        ink,
        width,
        line: None,
        line_endings: None,
        vertices: Vec::new(),
        stamp_name: None,
    })
}

fn try_load_lopdf_for_export(path: &Path, credential: Option<&str>) -> Option<Document> {
    let bytes = read_bounded_bytes(path, MAX_STRUCTURE_INPUT_BYTES, String::new).ok()?;
    crate::lopdf_compat::load_mem_with_credential(&bytes, credential).ok()
}

/// Belgedeki desteklenen açıklamalar (yanıtlar ve zengin metin dahil), sayfa sırasıyla.
fn read_annotations(
    bindings: &dyn PdfiumLibraryBindings,
    reader: &PdfDocument<'_>,
    structural: Option<&Document>,
    path: &Path,
    password: Option<&str>,
) -> Result<Vec<XfdfAnnotation>, String> {
    let path_str = path.to_str().ok_or("PDF yolu UTF-8 değil")?;
    let document = RawDocument::open(bindings, path_str, password).ok_or_else(|| {
        format!(
            "PDF açılamadı (PDFium hata kodu {})",
            bindings.FPDF_GetLastError()
        )
    })?;
    let page_count = document.page_count().map_err(|failure| failure.detail)?;
    let mut annotations = Vec::new();
    for page_index in 0..u32::from(page_count) {
        let page = RawPage::load(&document, page_index).map_err(|failure| failure.detail)?;
        let reader_page = reader.pages().get(page_index as u16).ok();
        let reader_annotations = reader_page.as_ref().map(|page| page.annotations());
        let structural_page =
            structural.and_then(|doc| StructuralPageAnnots::for_page(doc, page_index));
        let count = bindings.FPDFPage_GetAnnotCount(page.handle);
        for index in 0..count {
            let handle = bindings.FPDFPage_GetAnnot(page.handle, index);
            if handle.is_null() {
                continue;
            }
            let kind = AnnotKind::from_pdfium(bindings.FPDFAnnot_GetSubtype(handle));
            let appearance = reader_annotations
                .as_ref()
                .and_then(|annotations| annotations.get(index as PdfPageAnnotationIndex).ok());
            let mut annotation = kind.and_then(|kind| {
                read_annotation(bindings, handle, appearance.as_ref(), kind, page_index)
            });
            bindings.FPDFPage_CloseAnnot(handle);
            if let Some(ref mut annot) = annotation {
                if let Some(ref sp) = structural_page {
                    sp.enrich(index as usize, annot);
                }
                if annot.kind == AnnotKind::Polygon && annot.vertices.len() < 3 {
                    continue;
                }
                if annotations.len() >= MAX_ITEMS {
                    return Err("Belgede dışa aktarılamayacak kadar çok açıklama var".into());
                }
                annotations.push(annotation.unwrap());
            }
        }
    }
    Ok(annotations)
}

/// AcroForm alan ağacından tam nitelikli alan adı -> temizlenmiş `/RV` haritası çıkarır.
fn collect_field_rich_values(doc: &Document) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(root_ref) = doc.trailer.get(b"Root").and_then(Object::as_reference) else {
        return out;
    };
    let Ok(catalog) = doc.get_dictionary(root_ref) else {
        return out;
    };
    let Some(acroform) = catalog
        .get(b"AcroForm")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_dict().ok())
    else {
        return out;
    };
    let Some(fields) = acroform
        .get(b"Fields")
        .ok()
        .and_then(|o| resolve_obj(doc, o))
        .and_then(|o| o.as_array().ok())
    else {
        return out;
    };

    struct Frame<'a> {
        obj: &'a Object,
        depth: usize,
        prefix: Vec<String>,
        visited: Vec<ObjectId>,
    }
    let mut stack: Vec<Frame<'_>> = fields
        .iter()
        .rev()
        .map(|obj| Frame {
            obj,
            depth: 0,
            prefix: Vec::new(),
            visited: Vec::new(),
        })
        .collect();
    let max_nodes = MAX_ITEMS * 4;
    let mut visited_nodes = 0usize;

    while let Some(frame) = stack.pop() {
        visited_nodes += 1;
        if visited_nodes > max_nodes || frame.depth >= MAX_FIELD_DEPTH {
            continue;
        }
        let mut visited = frame.visited;
        if let Ok(id) = frame.obj.as_reference() {
            if visited.contains(&id) {
                continue;
            }
            visited.push(id);
        }
        let Some(dict) = resolve_obj(doc, frame.obj).and_then(|o| o.as_dict().ok()) else {
            continue;
        };
        let mut path = frame.prefix;
        if let Some(t) = lopdf_read_text_or_stream(doc, dict, b"T") {
            if path.len() >= MAX_FIELD_DEPTH {
                continue;
            }
            path.push(t);
        }
        if !path.is_empty() {
            if let Some(raw_rv) = lopdf_read_text_or_stream(doc, dict, b"RV") {
                if let Ok(clean) = sanitize_rich_text(&raw_rv) {
                    out.entry(path.join(".")).or_insert(clean);
                    if out.len() >= MAX_ITEMS {
                        break;
                    }
                }
            }
        }
        if let Some(kids) = dict
            .get(b"Kids")
            .ok()
            .and_then(|o| resolve_obj(doc, o))
            .and_then(|o| o.as_array().ok())
        {
            for kid in kids.iter().rev() {
                stack.push(Frame {
                    obj: kid,
                    depth: frame.depth + 1,
                    prefix: path.clone(),
                    visited: visited.clone(),
                });
            }
        }
    }
    out
}

/// Belgedeki form alanlarının değerleri (ve varsa `/RV` zengin metinleri), ilk görüldükleri sırayla.
fn read_fields(
    document: &PdfDocument<'_>,
    structural: Option<&Document>,
) -> Result<Vec<XfdfField>, String> {
    let rich_values = structural
        .map(collect_field_rich_values)
        .unwrap_or_default();
    let mut fields: Vec<XfdfField> = Vec::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();
    for page_index in 0..u32::from(document.pages().len()) {
        let widgets = crate::forms::read_page_form_fields(document, page_index)
            .map_err(|error| format!("Form alanları okunamadı: {error:?}"))?;
        for widget in widgets {
            let values = match widget.kind {
                FormFieldKind::Text | FormFieldKind::ComboBox => {
                    widget.value.clone().into_iter().collect()
                }
                FormFieldKind::ListBox => widget
                    .options
                    .iter()
                    .filter(|option| option.selected)
                    .map(|option| option.label.clone())
                    .collect(),
                FormFieldKind::Checkbox | FormFieldKind::RadioButton => {
                    vec![widget
                        .value
                        .clone()
                        .filter(|value| !value.is_empty())
                        .unwrap_or_else(|| "Off".into())]
                }
                FormFieldKind::PushButton | FormFieldKind::Signature | FormFieldKind::Unknown => {
                    continue
                }
            };
            if index_of.contains_key(&widget.field_name) {
                continue;
            }
            if fields.len() >= MAX_ITEMS {
                return Err("Belgede dışa aktarılamayacak kadar çok alan var".into());
            }
            let rich_value = rich_values.get(&widget.field_name).cloned();
            index_of.insert(widget.field_name.clone(), fields.len());
            fields.push(XfdfField {
                name: widget.field_name,
                values,
                rich_value,
            });
        }
    }
    Ok(fields)
}

/// Snapshot'ın açıklamalarını ve/veya alan değerlerini istenen biçimde (XFDF veya FDF) ham bayt
/// olarak döndürür.
pub(crate) fn export_snapshot_bytes(
    snapshot: &Path,
    credential: Option<&str>,
    include_comments: bool,
    include_fields: bool,
    file_name: &str,
    format: ExchangeFormat,
) -> Result<Vec<u8>, String> {
    if !include_comments && !include_fields {
        return Err("Açıklamaları ya da form alanlarını seçin".into());
    }
    let pdfium = crate::pdf_engine::get_pdfium()?;
    let mut data = XfdfData {
        format,
        ..XfdfData::default()
    };
    let document =
        crate::pdf_engine::open_pdfium_doc(&pdfium, &snapshot.to_string_lossy(), credential)?;
    let structural = try_load_lopdf_for_export(snapshot, credential);
    if include_fields {
        data.fields = read_fields(&document, structural.as_ref())?;
    }
    if include_comments {
        data.annotations = read_annotations(
            pdfium.bindings(),
            &document,
            structural.as_ref(),
            snapshot,
            credential,
        )?;
    }
    if data.fields.is_empty() && data.annotations.is_empty() {
        return Err("Belgede dışa aktarılacak açıklama ya da form alanı yok".into());
    }
    Ok(match format {
        ExchangeFormat::Xfdf => write(&data, file_name).into_bytes(),
        ExchangeFormat::Fdf => fdf::write_fdf(&data, file_name),
    })
}

/// Snapshot'ın açıklamalarını ve/veya alan değerlerini XFDF metni olarak döndürür.
#[cfg(test)]
pub(crate) fn export_snapshot(
    snapshot: &Path,
    credential: Option<&str>,
    include_comments: bool,
    include_fields: bool,
    file_name: &str,
) -> Result<String, String> {
    let bytes = export_snapshot_bytes(
        snapshot,
        credential,
        include_comments,
        include_fields,
        file_name,
        ExchangeFormat::Xfdf,
    )?;
    String::from_utf8(bytes).map_err(|e| format!("XFDF UTF-8 dönüşümü başarısız: {e}"))
}

// ---------------------------------------------------------------------------
// Belgeye uygulama (içe aktarma)
// ---------------------------------------------------------------------------

/// Alan değerlerini belgedeki widget'lara düzenleme olarak eşler. Belgede olmayan,
/// salt okunur ya da değeri uymayan alanlar atlanır.
fn field_edits(
    document: &PdfDocument<'_>,
    fields: &[XfdfField],
    radio_exports: &HashMap<(u32, u32), String>,
) -> Result<(Vec<FormFieldEdit>, HashMap<String, String>), String> {
    let wanted: HashMap<&str, &XfdfField> = fields
        .iter()
        .map(|field| (field.name.as_str(), field))
        .collect();
    let mut edits = Vec::new();
    let mut rich_values = HashMap::new();
    let mut done: HashSet<String> = HashSet::new();
    for page_index in 0..u32::from(document.pages().len()) {
        let widgets = crate::forms::read_page_form_fields(document, page_index)
            .map_err(|error| format!("Form alanları okunamadı: {error:?}"))?;
        for widget in widgets {
            let Some(&field) = wanted.get(widget.field_name.as_str()) else {
                continue;
            };
            if widget.read_only || done.contains(&widget.field_name) {
                continue;
            }
            let values = field.values.as_slice();
            let first = values.first().map(String::as_str).unwrap_or("");
            let value = match widget.kind {
                FormFieldKind::Text => {
                    if let Some(rv) = field.rich_value.as_ref() {
                        rich_values.insert(widget.field_name.clone(), rv.clone());
                    }
                    Some(FormFieldValue::Text {
                        text: first.to_string(),
                    })
                }
                FormFieldKind::Checkbox => Some(FormFieldValue::Checkbox {
                    checked: !first.is_empty() && first != "Off",
                }),
                FormFieldKind::RadioButton => radio_exports
                    .get(&(page_index, widget.annot_index))
                    .filter(|export| export.as_str() == first)
                    .map(|_| FormFieldValue::Radio),
                FormFieldKind::ComboBox => widget
                    .options
                    .iter()
                    .position(|option| option.label == first)
                    .map(|index| FormFieldValue::Choice {
                        selected: vec![index as u32],
                    }),
                FormFieldKind::ListBox => {
                    let selected: Vec<u32> = widget
                        .options
                        .iter()
                        .enumerate()
                        .filter(|(_, option)| values.contains(&option.label))
                        .map(|(index, _)| index as u32)
                        .collect();
                    (!selected.is_empty() || values.is_empty())
                        .then_some(FormFieldValue::Choice { selected })
                }
                FormFieldKind::PushButton | FormFieldKind::Signature | FormFieldKind::Unknown => {
                    None
                }
            };
            if let Some(value) = value {
                done.insert(widget.field_name.clone());
                edits.push(FormFieldEdit {
                    page_index,
                    annot_index: widget.annot_index,
                    field_name: widget.field_name,
                    value,
                });
            }
        }
    }
    Ok((edits, rich_values))
}

fn pdf_text_object(value: &str) -> Object {
    if value.is_ascii() {
        Object::String(value.as_bytes().to_vec(), StringFormat::Literal)
    } else {
        let mut bytes = Vec::with_capacity(2 + value.len() * 2);
        bytes.extend_from_slice(&[0xFE, 0xFF]);
        for unit in value.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        Object::String(bytes, StringFormat::Hexadecimal)
    }
}

/// Doldurulan metin alanlarının `/RV` (Rich Value) girişlerini artımlı olarak yazar.
fn persist_field_rich_values_report(
    file_path: String,
    rich_values: HashMap<String, String>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let password_for_write = password.clone();
    atomic_write_pdf_with_credential(
        "import_xfdf_field_rv",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            let mut writer = StructureWriter::load_with_credential(
                &source,
                password_for_write.as_deref(),
                "form zengin metin (/RV) yazımı",
            )?;
            let page_count = check_page_count_with_permission(
                pdfium,
                &source,
                password_for_write.as_deref(),
                RequiredPermission::FillForms,
                &writer,
            )?;
            let catalog_id = writer.catalog_id()?;
            let acroform_obj = writer.dict(catalog_id)?.get(b"AcroForm").ok().cloned();
            let Some(acroform_obj) = acroform_obj else {
                writer.finish(temp)?;
                return Ok((page_count, password_for_write.clone()));
            };
            let fields_list: Vec<Object> = {
                let acro_dict = writer
                    .resolve(&acroform_obj)?
                    .as_dict()
                    .map_err(|_| DocumentIoFailure::preflight("/AcroForm sözlük değil"))?;
                match acro_dict.get(b"Fields") {
                    Ok(f_obj) => writer
                        .resolve(f_obj)?
                        .as_array()
                        .map_err(|_| DocumentIoFailure::preflight("/AcroForm /Fields dizi değil"))?
                        .clone(),
                    Err(_) => Vec::new(),
                }
            };

            // Iterative walk to find indirect ObjectIds matching field names in `rich_values`.
            let mut target_updates: Vec<(ObjectId, String)> = Vec::new();
            struct Frame {
                obj: Object,
                depth: usize,
                prefix: Vec<String>,
                visited: Vec<ObjectId>,
            }
            let mut stack: Vec<Frame> = fields_list
                .into_iter()
                .rev()
                .map(|obj| Frame {
                    obj,
                    depth: 0,
                    prefix: Vec::new(),
                    visited: Vec::new(),
                })
                .collect();
            let max_nodes = MAX_ITEMS * 4;
            let mut visited_nodes = 0usize;

            while let Some(frame) = stack.pop() {
                visited_nodes += 1;
                if visited_nodes > max_nodes || frame.depth >= MAX_FIELD_DEPTH {
                    continue;
                }
                let mut visited = frame.visited;
                let obj_id = frame.obj.as_reference().ok();
                if let Some(id) = obj_id {
                    if visited.contains(&id) {
                        continue;
                    }
                    visited.push(id);
                }
                let Ok(dict) = writer.resolve(&frame.obj).and_then(|o| {
                    o.as_dict()
                        .map_err(|_| DocumentIoFailure::preflight("Alan sözlük değil"))
                }) else {
                    continue;
                };
                let dict_clone = dict.clone();
                let mut path = frame.prefix;
                if let Ok(t_obj) = dict_clone.get(b"T") {
                    if let Ok(t_res) = writer.resolve(t_obj) {
                        if let Ok(bytes) = t_res.as_str() {
                            let seg = decode_pdf_text(bytes);
                            if !seg.is_empty() && path.len() < MAX_FIELD_DEPTH {
                                path.push(seg);
                            }
                        }
                    }
                }
                if let Some(id) = obj_id {
                    if !path.is_empty() {
                        let full = path.join(".");
                        if let Some(rv) = rich_values.get(&full) {
                            target_updates.push((id, rv.clone()));
                        }
                    }
                }
                if let Ok(kids_obj) = dict_clone.get(b"Kids") {
                    if let Ok(kids) = writer.resolve(kids_obj).and_then(|o| {
                        o.as_array()
                            .map_err(|_| DocumentIoFailure::preflight("/Kids dizi değil"))
                    }) {
                        for kid in kids.iter().rev() {
                            stack.push(Frame {
                                obj: kid.clone(),
                                depth: frame.depth + 1,
                                prefix: path.clone(),
                                visited: visited.clone(),
                            });
                        }
                    }
                }
            }

            for (field_id, rv) in target_updates {
                writer.edit(field_id, |dict| {
                    dict.set("RV", pdf_text_object(&rv));
                })?;
            }
            writer.finish(temp)?;
            Ok((page_count, password_for_write.clone()))
        },
        move |document, (page_count, _)| {
            if usize::from(document.pages().len()) != *page_count {
                return Err(DocumentIoFailure::invariant(
                    "Form /RV yazımı sayfa sayısını değiştirdi",
                ));
            }
            Ok(())
        },
    )
}

fn import_failure(stage: DocumentIoStage, detail: impl Into<String>) -> DocumentIoError {
    DocumentIoError::new("import_xfdf", stage, CommitState::Prepared, detail.into())
}

/// Ham XFDF veya FDF baytlarını otomatik algılayarak `file_path`'e uygular:
/// önce alanlar doldurulur (ve varsa `/RV` yazılır), sonra açıklamalar topolojik `/IRT`
/// sırasıyla ve `/NM` çakışma ayrıştırmasıyla eklenir. Tümü artımlıdır.
pub(crate) fn import_bytes_report_with_summary(
    file_path: String,
    bytes: Vec<u8>,
    password: Option<String>,
) -> Result<(AtomicWriteReport, XfdfSummary), DocumentIoError> {
    let mut data =
        parse_bytes(&bytes).map_err(|detail| import_failure(DocumentIoStage::Preflight, detail))?;
    let (ordered_annotations, cyclic_skipped) = order_annotations_topologically(data.annotations);
    data.annotations = ordered_annotations;
    data.skipped_annotations = data.skipped_annotations.saturating_add(cyclic_skipped);
    let summary = data.summary();
    if summary.fields == 0 && summary.annotations == 0 {
        return Err(import_failure(
            DocumentIoStage::Preflight,
            "Dosyada içe aktarılabilecek açıklama ya da form alanı yok",
        ));
    }
    let path = PathBuf::from(&file_path);
    let (edits, field_rich_values, annotations) =
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let (security_revision, _bits, permissions) =
                read_file_security(pdfium.bindings(), &path, password.as_deref())?;
            if security_revision != UNPROTECTED_SECURITY_REVISION {
                if !data.fields.is_empty() && !permissions.allows(RequiredPermission::FillForms) {
                    return Err(RequiredPermission::FillForms
                        .denied_message(Some("XFDF/FDF form alanı içe aktarma")));
                }
                if !data.annotations.is_empty() && !permissions.allows(RequiredPermission::Annotate)
                {
                    return Err(RequiredPermission::Annotate
                        .denied_message(Some("XFDF/FDF açıklama içe aktarma")));
                }
            }
            let document =
                crate::pdf_engine::open_pdfium_doc(pdfium, &file_path, password.as_deref())?;
            let page_count = u32::from(document.pages().len());
            let (edits, rich_values) = if data.fields.is_empty() {
                (Vec::new(), HashMap::new())
            } else {
                let radio_exports = crate::forms::fill::widget_export_values(
                    pdfium.bindings(),
                    &path,
                    password.as_deref(),
                )
                .map_err(|failure| failure.detail)?;
                field_edits(&document, &data.fields, &radio_exports)?
            };
            let annotations: Vec<XfdfAnnotation> = data
                .annotations
                .iter()
                .filter(|annotation| annotation.page < page_count)
                .cloned()
                .collect();
            Ok((edits, rich_values, annotations))
        })
        .map_err(|detail| import_failure(DocumentIoStage::Preflight, detail))?;
    if edits.is_empty() && annotations.is_empty() {
        return Err(import_failure(
            DocumentIoStage::Preflight,
            "Dosyada bu belgeye uygulanabilecek açıklama ya da form alanı yok",
        ));
    }
    let mut report = None;
    if !edits.is_empty() {
        report = Some(crate::forms::fill::fill_form_fields_report(
            file_path.clone(),
            edits,
            password.clone(),
        )?);
        if !field_rich_values.is_empty() {
            report = Some(persist_field_rich_values_report(
                file_path.clone(),
                field_rich_values,
                password.clone(),
            )?);
        }
    }
    if !annotations.is_empty() {
        report = Some(crate::annotations::import_annotations_report(
            file_path,
            annotations,
            password,
        )?);
    }
    Ok((report.expect("at least one write ran"), summary))
}

/// Metin girdisi (XFDF veya ASCII FDF) için sarmalayıcı.
pub(crate) fn import_report_with_summary(
    file_path: String,
    xfdf: String,
    password: Option<String>,
) -> Result<(AtomicWriteReport, XfdfSummary), DocumentIoError> {
    import_bytes_report_with_summary(file_path, xfdf.into_bytes(), password)
}

#[cfg(test)]
pub(crate) fn import_report(
    file_path: String,
    xfdf: String,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    import_report_with_summary(file_path, xfdf, password).map(|(report, _)| report)
}

#[cfg(test)]
mod tests;
