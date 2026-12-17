//! PDF/X hazırlık denetimi (Prompt 14B): seçilen hedef (ilk sürümde yalnız PDF/X-4) için salt
//! okunur, makine-okunur bir kontrol listesi. **Uygunluk beyanı değildir**: her rapor
//! `conformanceClaim: false` taşır ve hiçbir metin "PDF/X uyumlu", "baskıya hazır",
//! "compliant" ya da "conformant" demez.
//!
//! Kurallar gömülü politika dosyasındadır (`pdf-x-4.policy.json`). ISO 15930-7 lisanslıdır ve
//! repo'da yoktur; her kural ya herkese açık ikincil bir kaynağa (ad, bölüm, ≤ 12 kelimelik
//! alıntı) bağlanır ya da `SOURCE_REQUIRED` olarak işaretlenir. `SOURCE_REQUIRED` kural hiçbir
//! zaman makine sonucu üretmez: durumu her zaman `not_checked`'tir, yalnız gözlem listeler.
//!
//! Sınırlar (AGENTS.md): yalnız job worker'da, session snapshot'ı üzerinde çalışır; belge
//! değişmez. Girdiler: snapshot baytlarının SHA-256'sı, lopdf ile yapı (kimlik bilgisiyle
//! açılır), `print-resource-inspection/1` (OutputIntent, ICC, spot renkler) ve 14A'nın kutu
//! modeli. İçerik akışı kullanımı ve glif kapsamı incelenmez.

use crate::document_session::SessionJobOperationError;
use crate::prepress::{
    PrepressCancellation, PrepressResultIdentity, PrintResourceInspectionReport,
};
use lopdf::{Dictionary, Document, Object, ObjectId};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::collections::BTreeSet;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub const READINESS_SCHEMA_VERSION: &str = "pdf-x-readiness/1";
pub const READINESS_METHODOLOGY_VERSION: &str = "pdf-x-readiness/1.0";
const PDF_X_4_POLICY: &str = include_str!("pdf-x-4.policy.json");
/// Bir kontrolün kanıt listesinde en fazla bu kadar satır.
const MAX_EVIDENCE: usize = 20;
/// Referans zincirlerinde en fazla adım.
const MAX_REFERENCE_DEPTH: usize = 32;
/// Çözülmüş XMP paketinin en büyük boyutu.
const MAX_XMP_BYTES: usize = 4 * 1024 * 1024;
const XMP_NS_XAP: &str = "http://ns.adobe.com/xap/1.0/";
const XMP_NS_MM: &str = "http://ns.adobe.com/xap/1.0/mm/";
const XMP_NS_DC: &str = "http://purl.org/dc/elements/1.1/";
const XMP_NS_PDF: &str = "http://ns.adobe.com/pdf/1.3/";
const XMP_NS_PDFXID: &str = "http://www.npes.org/pdfx/ns/id/";
const XMP_NS_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

/// Rapor ve arayüz metinlerinde bulunmaması gereken ifadeler (küçük harfle karşılaştırılır).
pub const FORBIDDEN_PHRASES: [&str; 4] =
    ["pdf/x uyumlu", "baskıya hazır", "compliant", "conformant"];

// ---------------------------------------------------------------------------------------------
// Politika

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadinessPolicy {
    pub schema_version: String,
    pub policy_id: String,
    pub policy_version: String,
    pub target: String,
    pub normative_source: NormativeSource,
    pub sources: BTreeMap<String, PolicySource>,
    pub rules: Vec<PolicyRule>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NormativeSource {
    pub name: String,
    pub status: String,
    pub note: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicySource {
    pub name: String,
    pub publisher: String,
    pub url: String,
    pub last_update: String,
    pub accessed: String,
    pub kind: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuleSourceRef {
    #[serde(rename = "ref")]
    pub reference: String,
    pub section: String,
    pub quote: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum SourceStatus {
    #[serde(rename = "public_secondary")]
    PublicSecondary,
    #[serde(rename = "SOURCE_REQUIRED")]
    SourceRequired,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicyRule {
    pub id: String,
    pub title: String,
    pub description: String,
    pub source_status: SourceStatus,
    pub source: Option<RuleSourceRef>,
    #[serde(default)]
    pub secondary_source: Option<RuleSourceRef>,
    pub check: String,
    pub input: String,
    pub not_checked_when: Vec<String>,
}

/// Desteklenen hedefler ve politikaları.
pub fn policy_for(target: &str) -> Result<ReadinessPolicy, String> {
    match target {
        "PDF/X-4" => serde_json::from_str(PDF_X_4_POLICY)
            .map_err(|error| format!("PDF/X-4 politikası okunamadı: {error}")),
        other => Err(format!("Desteklenmeyen hedef: {other} (yalnız PDF/X-4)")),
    }
}

// ---------------------------------------------------------------------------------------------
// Rapor

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    PassedMachineCheck,
    Failed,
    NotChecked,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessSourceCitation {
    pub name: String,
    pub publisher: String,
    pub url: String,
    pub section: String,
    pub quote: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessCheck {
    pub rule_id: String,
    pub title: String,
    pub status: CheckStatus,
    pub source_status: SourceStatus,
    pub source: Option<ReadinessSourceCitation>,
    pub reason: String,
    pub evidence: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessSummary {
    pub passed_machine_check: u32,
    pub failed: u32,
    pub not_checked: u32,
    pub source_required: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessIdentity {
    pub session_id: String,
    pub content_generation: u64,
    pub request_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PdfXReadinessReport {
    pub schema_version: String,
    pub methodology_version: String,
    pub policy_id: String,
    pub policy_version: String,
    pub target: String,
    pub identity: ReadinessIdentity,
    /// `sha256:` + snapshot baytlarının onaltılık özeti.
    pub document_sha256: String,
    /// Her zaman `false`: bu rapor bir uygunluk sonucu değildir.
    pub conformance_claim: bool,
    pub summary: ReadinessSummary,
    pub checks: Vec<ReadinessCheck>,
    pub limitations: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// lopdf yardımcıları

fn resolve<'a>(document: &'a Document, mut object: &'a Object) -> Option<&'a Object> {
    for _ in 0..MAX_REFERENCE_DEPTH {
        match object {
            Object::Reference(id) => object = document.get_object(*id).ok()?,
            other => return Some(other),
        }
    }
    None
}

fn resolve_dict<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    match resolve(document, object)? {
        Object::Dictionary(dict) => Some(dict),
        Object::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

fn name_of(document: &Document, object: Option<&Object>) -> Option<String> {
    match resolve(document, object?)? {
        Object::Name(name) => Some(String::from_utf8_lossy(name).into_owned()),
        _ => None,
    }
}

fn text_of(document: &Document, object: Option<&Object>) -> Option<String> {
    match resolve(document, object?)? {
        value @ Object::String(..) => lopdf::decode_text_string(value).ok(),
        Object::Name(name) => Some(String::from_utf8_lossy(name).into_owned()),
        _ => None,
    }
}

fn rect_of(document: &Document, object: Option<&Object>) -> Option<[f64; 4]> {
    let values = resolve(document, object?)?.as_array().ok()?;
    if values.len() != 4 {
        return None;
    }
    let mut rect = [0.0; 4];
    for (slot, value) in rect.iter_mut().zip(values) {
        *slot = match resolve(document, value)? {
            Object::Integer(value) => *value as f64,
            Object::Real(value) => f64::from(*value),
            _ => return None,
        };
        if !slot.is_finite() {
            return None;
        }
    }
    Some([
        rect[0].min(rect[2]),
        rect[1].min(rect[3]),
        rect[0].max(rect[2]),
        rect[1].max(rect[3]),
    ])
}

fn intersects(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    const TOLERANCE: f64 = 0.01;
    inner[0] >= outer[0] - TOLERANCE
        && inner[1] >= outer[1] - TOLERANCE
        && inner[2] <= outer[2] + TOLERANCE
        && inner[3] <= outer[3] + TOLERANCE
}

fn id_label(id: ObjectId) -> String {
    format!("nesne {} {}", id.0, id.1)
}

fn stream_bytes(stream: &lopdf::Stream) -> Option<Vec<u8>> {
    if stream.dict.has(b"Filter") {
        stream.decompressed_content().ok()
    } else {
        Some(stream.content.clone())
    }
}

// ---------------------------------------------------------------------------------------------
// XMP okuyucusu (sınırlı)

/// Bir XMP paketinin metni ve ad alanı önekleri. Tam bir XML ayrıştırıcısı değildir: öğe ve
/// öznitelik biçimindeki basit özellikleri, ad alanına bağlı her önekle arar.
pub(crate) struct XmpPacket {
    text: String,
    prefixes: HashMap<String, Vec<String>>,
}

impl XmpPacket {
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_XMP_BYTES {
            return None;
        }
        let text = String::from_utf8_lossy(bytes).into_owned();
        if !(text.contains("xmpmeta") || text.contains("RDF")) {
            return None;
        }
        let mut prefixes: HashMap<String, Vec<String>> = HashMap::new();
        let mut rest = text.as_str();
        while let Some(index) = rest.find("xmlns:") {
            rest = &rest[index + 6..];
            let Some(equals) = rest.find('=') else { break };
            let prefix = rest[..equals].trim().to_string();
            let after = rest[equals + 1..].trim_start();
            let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
                continue;
            };
            let Some(end) = after[1..].find(quote) else {
                break;
            };
            let uri = after[1..1 + end].to_string();
            if !prefix.is_empty() && prefix.len() < 64 {
                let entry = prefixes.entry(uri).or_default();
                if !entry.contains(&prefix) {
                    entry.push(prefix);
                }
            }
        }
        Some(Self { text, prefixes })
    }

    fn rdf_prefixes(&self) -> Vec<String> {
        self.prefixes
            .get(XMP_NS_RDF)
            .cloned()
            .unwrap_or_else(|| vec!["rdf".to_string()])
    }

    /// Özelliğin metin değeri: öğe (`<p:name>…</p:name>`, dizi ise `x-default` ya da ilk
    /// `rdf:li`) veya öznitelik (`p:name="…"`) biçiminde.
    pub(crate) fn get(&self, namespace: &str, name: &str) -> Option<String> {
        let prefixes = self.prefixes.get(namespace)?;
        for prefix in prefixes {
            let qualified = format!("{prefix}:{name}");
            if let Some(value) = self.element_value(&qualified) {
                return Some(value);
            }
            if let Some(value) = self.attribute_value(&qualified) {
                return Some(value);
            }
        }
        None
    }

    fn element_value(&self, qualified: &str) -> Option<String> {
        let open = format!("<{qualified}");
        let mut search = 0;
        while let Some(found) = self.text[search..].find(&open) {
            let start = search + found + open.len();
            search = start;
            let next = self.text[start..].chars().next()?;
            if !(next == '>' || next == '/' || next.is_whitespace()) {
                continue;
            }
            let tag_end = start + self.text[start..].find('>')?;
            if self.text[..tag_end].ends_with('/') {
                // `<p:name rdf:resource="…"/>` gibi boş öğe: değer yok.
                return Some(String::new());
            }
            let close = format!("</{qualified}>");
            let body_end = tag_end + 1 + self.text[tag_end + 1..].find(&close)?;
            let body = &self.text[tag_end + 1..body_end];
            return Some(self.simple_value(body));
        }
        None
    }

    fn simple_value(&self, body: &str) -> String {
        for rdf in self.rdf_prefixes() {
            let li = format!("<{rdf}:li");
            if body.contains(&li) {
                let mut first = None;
                let mut rest = body;
                while let Some(index) = rest.find(&li) {
                    rest = &rest[index + li.len()..];
                    let Some(tag_end) = rest.find('>') else { break };
                    let attributes = &rest[..tag_end];
                    if attributes.ends_with('/') {
                        rest = &rest[tag_end + 1..];
                        continue;
                    }
                    let Some(end) = rest[tag_end + 1..].find(&format!("</{rdf}:li>")) else {
                        break;
                    };
                    let value = unescape(rest[tag_end + 1..tag_end + 1 + end].trim());
                    if attributes.contains("x-default") {
                        return value;
                    }
                    first.get_or_insert(value);
                }
                return first.unwrap_or_default();
            }
        }
        unescape(strip_tags(body).trim())
    }

    fn attribute_value(&self, qualified: &str) -> Option<String> {
        let mut search = 0;
        while let Some(found) = self.text[search..].find(qualified) {
            let start = search + found;
            search = start + qualified.len();
            let before = self.text[..start].chars().last();
            if !before.is_some_and(char::is_whitespace) {
                continue;
            }
            let after = self.text[search..].trim_start();
            let Some(after) = after.strip_prefix('=') else {
                continue;
            };
            let after = after.trim_start();
            let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'')?;
            let end = after[1..].find(quote)?;
            return Some(unescape(&after[1..1 + end]));
        }
        None
    }
}

fn strip_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut inside = false;
    for c in text.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(c),
            _ => {}
        }
    }
    out
}

fn unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn read_xmp(document: &Document) -> XmpState {
    let Ok(catalog) = document.catalog() else {
        return XmpState::Missing;
    };
    let Some(object) = catalog.get(b"Metadata").ok() else {
        return XmpState::Missing;
    };
    let Some(Object::Stream(stream)) = resolve(document, object) else {
        return XmpState::Undecodable("Katalog /Metadata bir akış değil".to_string());
    };
    let Some(bytes) = stream_bytes(stream) else {
        return XmpState::Undecodable("/Metadata akışı çözülemedi".to_string());
    };
    match XmpPacket::parse(&bytes) {
        Some(packet) => XmpState::Present(packet),
        None => XmpState::Undecodable("/Metadata akışında XMP paketi bulunamadı".to_string()),
    }
}

enum XmpState {
    Missing,
    Undecodable(String),
    Present(XmpPacket),
}

// ---------------------------------------------------------------------------------------------
// Dosya taraması (bütün nesneler)

#[derive(Default)]
struct ObjectScan {
    scripting: Vec<String>,
    multimedia: Vec<String>,
    external: Vec<String>,
    fonts_not_embedded: Vec<String>,
    font_count: u32,
    file_attachments: u32,
}

fn push_limited(list: &mut Vec<String>, value: String) {
    if list.len() < MAX_EVIDENCE && !list.contains(&value) {
        list.push(value);
    }
}

fn font_embedded(document: &Document, font: &Dictionary) -> bool {
    let has_program = |descriptor: Option<&Object>| {
        descriptor
            .and_then(|value| resolve_dict(document, value))
            .is_some_and(|descriptor| {
                descriptor.has(b"FontFile")
                    || descriptor.has(b"FontFile2")
                    || descriptor.has(b"FontFile3")
            })
    };
    match name_of(document, font.get(b"Subtype").ok()).as_deref() {
        // Type3 glifleri içerik akışlarıdır; ayrı bir font programı yoktur.
        Some("Type3") => true,
        Some("Type0") => font
            .get(b"DescendantFonts")
            .ok()
            .and_then(|value| resolve(document, value))
            .and_then(|value| value.as_array().ok())
            .and_then(|array| array.first())
            .and_then(|value| resolve_dict(document, value))
            .is_some_and(|descendant| has_program(descendant.get(b"FontDescriptor").ok())),
        _ => has_program(font.get(b"FontDescriptor").ok()),
    }
}

fn scan_dict(
    document: &Document,
    id: ObjectId,
    dict: &Dictionary,
    is_stream: bool,
    scan: &mut ObjectScan,
) {
    let type_name = name_of(document, dict.get(b"Type").ok());
    let subtype = name_of(document, dict.get(b"Subtype").ok());
    let action = name_of(document, dict.get(b"S").ok());
    if action.as_deref() == Some("JavaScript") || dict.has(b"JS") {
        push_limited(
            &mut scan.scripting,
            format!("{}: JavaScript eylemi", id_label(id)),
        );
    }
    if matches!(
        action.as_deref(),
        Some("Rendition" | "Movie" | "Sound" | "RichMediaExecute")
    ) {
        push_limited(
            &mut scan.multimedia,
            format!(
                "{}: /{} eylemi",
                id_label(id),
                action.as_deref().unwrap_or("")
            ),
        );
    }
    let is_annotation =
        type_name.as_deref() == Some("Annot") || (dict.has(b"Rect") && dict.has(b"Subtype"));
    if is_annotation
        && matches!(
            subtype.as_deref(),
            Some("Screen" | "Movie" | "Sound" | "RichMedia" | "3D")
        )
    {
        push_limited(
            &mut scan.multimedia,
            format!(
                "{}: /{} açıklaması",
                id_label(id),
                subtype.as_deref().unwrap_or("")
            ),
        );
    }
    if is_stream && type_name.as_deref() == Some("Sound") {
        push_limited(
            &mut scan.multimedia,
            format!("{}: ses nesnesi", id_label(id)),
        );
    }
    if is_annotation && subtype.as_deref() == Some("FileAttachment") {
        scan.file_attachments += 1;
    }
    if is_stream && dict.has(b"F") {
        push_limited(
            &mut scan.external,
            format!("{}: verisi dış dosyada (/F)", id_label(id)),
        );
    }
    if subtype.as_deref() == Some("Form") && dict.has(b"Ref") {
        push_limited(
            &mut scan.external,
            format!("{}: referans XObject (/Ref)", id_label(id)),
        );
    }
    if dict.has(b"OPI") {
        push_limited(
            &mut scan.external,
            format!("{}: OPI sözlüğü", id_label(id)),
        );
    }
    if type_name.as_deref() == Some("Font")
        && !matches!(subtype.as_deref(), Some("CIDFontType0" | "CIDFontType2"))
    {
        scan.font_count += 1;
        if !font_embedded(document, dict) {
            let base = name_of(document, dict.get(b"BaseFont").ok())
                .unwrap_or_else(|| "(adsız)".to_string());
            push_limited(
                &mut scan.fonts_not_embedded,
                format!(
                    "{base} ({}, {})",
                    subtype.as_deref().unwrap_or("?"),
                    id_label(id)
                ),
            );
        }
    }
}

fn scan_direct_children(
    document: &Document,
    id: ObjectId,
    object: &Object,
    depth: usize,
    scan: &mut ObjectScan,
) {
    if depth >= MAX_REFERENCE_DEPTH {
        return;
    }
    match object {
        Object::Dictionary(dict) => {
            scan_dict(document, id, dict, false, scan);
            for (_, value) in dict.iter() {
                if matches!(value, Object::Dictionary(_) | Object::Array(_)) {
                    scan_direct_children(document, id, value, depth + 1, scan);
                }
            }
        }
        Object::Array(items) => {
            for item in items {
                if matches!(item, Object::Dictionary(_) | Object::Array(_)) {
                    scan_direct_children(document, id, item, depth + 1, scan);
                }
            }
        }
        _ => {}
    }
}

fn scan_objects(document: &Document) -> ObjectScan {
    let mut scan = ObjectScan::default();
    for (id, object) in &document.objects {
        match object {
            Object::Dictionary(dict) => {
                scan_dict(document, *id, dict, false, &mut scan);
                for (_, value) in dict.iter() {
                    if matches!(value, Object::Dictionary(_) | Object::Array(_)) {
                        scan_direct_children(document, *id, value, 1, &mut scan);
                    }
                }
            }
            Object::Stream(stream) => {
                scan_dict(document, *id, &stream.dict, true, &mut scan);
                for (_, value) in stream.dict.iter() {
                    if matches!(value, Object::Dictionary(_) | Object::Array(_)) {
                        scan_direct_children(document, *id, value, 1, &mut scan);
                    }
                }
            }
            Object::Array(items) => {
                for item in items {
                    if matches!(item, Object::Dictionary(_) | Object::Array(_)) {
                        scan_direct_children(document, *id, item, 1, &mut scan);
                    }
                }
            }
            _ => {}
        }
    }
    if let Ok(catalog) = document.catalog() {
        if let Some(names) = catalog
            .get(b"Names")
            .ok()
            .and_then(|value| resolve_dict(document, value))
        {
            if names.has(b"JavaScript") {
                push_limited(
                    &mut scan.scripting,
                    "Katalog /Names /JavaScript ad ağacı".to_string(),
                );
            }
        }
        if let Some(open) = catalog
            .get(b"OpenAction")
            .ok()
            .and_then(|value| resolve_dict(document, value))
        {
            if name_of(document, open.get(b"S").ok()).as_deref() == Some("JavaScript") {
                push_limited(
                    &mut scan.scripting,
                    "Katalog /OpenAction JavaScript".to_string(),
                );
            }
        }
    }
    scan
}

fn embedded_file_names(document: &Document) -> Option<usize> {
    let catalog = document.catalog().ok()?;
    let names = resolve_dict(document, catalog.get(b"Names").ok()?)?;
    let tree = resolve_dict(document, names.get(b"EmbeddedFiles").ok()?)?;
    let direct = tree
        .get(b"Names")
        .ok()
        .and_then(|value| resolve(document, value))
        .and_then(|value| value.as_array().ok())
        .map_or(0, |array| array.len() / 2);
    let kids = tree
        .get(b"Kids")
        .ok()
        .and_then(|value| resolve(document, value))
        .and_then(|value| value.as_array().ok())
        .map_or(0, Vec::len);
    Some(direct + kids)
}

// ---------------------------------------------------------------------------------------------
// Sayfa kutuları ve açıklamalar

#[derive(Default)]
struct PageScan {
    without_trim_or_art: Vec<String>,
    trim_and_art: Vec<String>,
    bleed_not_containing_trim: Vec<String>,
    annotations_in_boxes: Vec<String>,
    unreadable: Vec<String>,
    pages: u32,
}

fn scan_pages(document: &Document) -> PageScan {
    use crate::page_boxes::page_box_facts;
    let mut scan = PageScan::default();
    for (ordinal, (_, page_id)) in document.get_pages().into_iter().enumerate() {
        let label = format!("Sayfa {}", ordinal + 1);
        scan.pages += 1;
        let facts = match page_box_facts(document, page_id) {
            Ok(facts) => facts,
            Err(error) => {
                push_limited(&mut scan.unreadable, format!("{label}: {error}"));
                continue;
            }
        };
        // own: Crop, Bleed, Trim, Art.
        let own_rect = |slot: usize| facts.own[slot].flatten();
        let (bleed, trim, art) = (own_rect(1), own_rect(2), own_rect(3));
        if trim.is_none() && art.is_none() {
            let malformed =
                matches!(facts.own[2], Some(None)) || matches!(facts.own[3], Some(None));
            push_limited(
                &mut scan.without_trim_or_art,
                if malformed {
                    format!("{label}: TrimBox/ArtBox bozuk")
                } else {
                    format!("{label}: TrimBox ve ArtBox yok")
                },
            );
        }
        if trim.is_some() && art.is_some() {
            push_limited(&mut scan.trim_and_art, label.clone());
        }
        if let (Some(trim), Some(bleed_effective)) = (trim, facts.effective[1]) {
            if !contains(bleed_effective, trim) {
                push_limited(&mut scan.bleed_not_containing_trim, label.clone());
            }
        }
        let boxes: Vec<[f64; 4]> = [trim, art, bleed].into_iter().flatten().collect();
        if boxes.is_empty() {
            continue;
        }
        let Some(annots) = document
            .get_object(page_id)
            .ok()
            .and_then(|page| page.as_dict().ok())
            .and_then(|page| page.get(b"Annots").ok())
            .and_then(|value| resolve(document, value))
            .and_then(|value| value.as_array().ok())
        else {
            continue;
        };
        for annot in annots {
            let Some(annot) = resolve_dict(document, annot) else {
                continue;
            };
            let subtype = name_of(document, annot.get(b"Subtype").ok())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "?".to_string());
            if subtype == "TrapNet" {
                continue;
            }
            if let Some(rect) = rect_of(document, annot.get(b"Rect").ok()) {
                if boxes.iter().any(|area| intersects(*area, rect)) {
                    push_limited(
                        &mut scan.annotations_in_boxes,
                        format!("{label}: /{subtype}"),
                    );
                }
            }
        }
    }
    scan
}

// ---------------------------------------------------------------------------------------------
// Değerlendirme

struct Inputs<'a> {
    document: &'a Document,
    encrypted: bool,
    print: Option<&'a PrintResourceInspectionReport>,
    xmp: XmpState,
    objects: ObjectScan,
    pages: PageScan,
}

struct Outcome {
    status: CheckStatus,
    reason: String,
    evidence: Vec<String>,
}

fn outcome(status: CheckStatus, reason: impl Into<String>, evidence: Vec<String>) -> Outcome {
    Outcome {
        status,
        reason: reason.into(),
        evidence,
    }
}

fn not_checked(reason: impl Into<String>) -> Outcome {
    outcome(CheckStatus::NotChecked, reason, Vec::new())
}

fn pass_or_fail(problems: Vec<String>, pass: &str, fail: &str) -> Outcome {
    if problems.is_empty() {
        outcome(CheckStatus::PassedMachineCheck, pass, Vec::new())
    } else {
        outcome(CheckStatus::Failed, fail, problems)
    }
}

const ENCRYPTED_NOT_CHECKED: &str = "Belge şifreli; yapısal inceleme desteklenmiyor";

fn evaluate(rule: &PolicyRule, inputs: &Inputs<'_>) -> Outcome {
    if rule.source_status == SourceStatus::SourceRequired {
        let mut result = observe(rule, inputs);
        result.status = CheckStatus::NotChecked;
        return result;
    }
    if rule.check == "encryption" {
        return if inputs.encrypted {
            outcome(
                CheckStatus::Failed,
                "Belge şifreli (trailer /Encrypt)",
                vec!["/Encrypt".to_string()],
            )
        } else {
            outcome(
                CheckStatus::PassedMachineCheck,
                "Trailer'da /Encrypt yok",
                Vec::new(),
            )
        };
    }
    if inputs.encrypted {
        return not_checked(ENCRYPTED_NOT_CHECKED);
    }
    match rule.check.as_str() {
        "output_intent_present" | "output_profile_embedded" => {
            let Some(print) = inputs.print else {
                return not_checked("Baskı kaynakları incelenemedi");
            };
            let intents: Vec<_> = print
                .output_intents
                .iter()
                .filter(|intent| intent.dictionary_present)
                .collect();
            if rule.check == "output_intent_present" {
                if intents.is_empty() && print.truncated {
                    return not_checked("Kaynak incelemesi sınırda kesildi");
                }
                let evidence = intents
                    .iter()
                    .map(|intent| {
                        format!(
                            "/S {} · {}",
                            intent.subtype.as_deref().unwrap_or("?"),
                            intent
                                .output_condition_identifier
                                .as_deref()
                                .unwrap_or("OutputConditionIdentifier yok")
                        )
                    })
                    .take(MAX_EVIDENCE)
                    .collect();
                return if intents.is_empty() {
                    outcome(
                        CheckStatus::Failed,
                        "Katalogda OutputIntent yok",
                        Vec::new(),
                    )
                } else {
                    outcome(
                        CheckStatus::PassedMachineCheck,
                        format!("{} OutputIntent bulundu", intents.len()),
                        evidence,
                    )
                };
            }
            if intents.iter().any(|intent| intent.has_dest_output_profile) {
                outcome(
                    CheckStatus::PassedMachineCheck,
                    "Bir OutputIntent gömülü DestOutputProfile taşıyor",
                    Vec::new(),
                )
            } else if print.truncated {
                not_checked("Kaynak incelemesi sınırda kesildi")
            } else if intents.is_empty() {
                outcome(
                    CheckStatus::Failed,
                    "Gömülü profil taşıyan OutputIntent yok (OutputIntent yok)",
                    Vec::new(),
                )
            } else if intents
                .iter()
                .any(|intent| intent.has_external_profile_reference)
            {
                outcome(
                    CheckStatus::Failed,
                    "Profil yalnız dışarıdan başvurulmuş (DestOutputProfileRef; PDF/X-4p yaklaşımı); PDF/X-4 hedefi gömülü profil ister",
                    vec!["DestOutputProfileRef".to_string()],
                )
            } else {
                outcome(
                    CheckStatus::Failed,
                    "OutputIntent'lerde DestOutputProfile yok",
                    Vec::new(),
                )
            }
        }
        "fonts_embedded" => {
            let scan = &inputs.objects;
            if scan.font_count == 0 {
                return outcome(
                    CheckStatus::PassedMachineCheck,
                    "Belgede font sözlüğü yok",
                    Vec::new(),
                );
            }
            pass_or_fail(
                scan.fonts_not_embedded.clone(),
                &format!("{} font tanımının hepsinde gömülü font programı var (tanım düzeyi)", scan.font_count),
                "Gömülü font programı olmayan font tanımları var (kullanılmayan tanımlar da sayılır)",
            )
        }
        "xmp_present" => match &inputs.xmp {
            XmpState::Present(_) => outcome(
                CheckStatus::PassedMachineCheck,
                "Katalogda XMP paketi var",
                Vec::new(),
            ),
            XmpState::Missing => {
                outcome(CheckStatus::Failed, "Katalogda /Metadata yok", Vec::new())
            }
            XmpState::Undecodable(reason) => not_checked(reason.clone()),
        },
        "xmp_required_properties" => {
            let XmpState::Present(xmp) = &inputs.xmp else {
                return not_checked("XMP paketi yok ya da çözülemedi");
            };
            let required = [
                (XMP_NS_XAP, "CreateDate", "xmp:CreateDate"),
                (XMP_NS_XAP, "ModifyDate", "xmp:ModifyDate"),
                (XMP_NS_XAP, "MetadataDate", "xmp:MetadataDate"),
                (XMP_NS_DC, "title", "dc:title"),
                (XMP_NS_MM, "DocumentID", "xmpMM:DocumentID"),
                (XMP_NS_MM, "VersionID", "xmpMM:VersionID"),
            ];
            let missing = required
                .iter()
                .filter(|(ns, name, _)| {
                    xmp.get(ns, name)
                        .is_none_or(|value| value.trim().is_empty())
                })
                .map(|(_, _, label)| format!("{label} yok"))
                .collect();
            pass_or_fail(
                missing,
                "Gerekli altı XMP özelliğinin hepsi var",
                "Eksik XMP özellikleri",
            )
        }
        "version_identifier" => {
            let XmpState::Present(xmp) = &inputs.xmp else {
                return not_checked("XMP paketi yok ya da çözülemedi");
            };
            match xmp.get(XMP_NS_PDFXID, "GTS_PDFXVersion") {
                Some(value) if value.trim() == "PDF/X-4" => outcome(
                    CheckStatus::PassedMachineCheck,
                    "pdfxid:GTS_PDFXVersion = PDF/X-4 (üreticinin beyanı; uygunluk kanıtı değil)",
                    Vec::new(),
                ),
                Some(value) => outcome(
                    CheckStatus::Failed,
                    "pdfxid:GTS_PDFXVersion başka bir değer taşıyor",
                    vec![format!("Değer: {}", value.trim())],
                ),
                None => outcome(
                    CheckStatus::Failed,
                    "XMP'de pdfxid:GTS_PDFXVersion yok",
                    Vec::new(),
                ),
            }
        }
        "info_matches_xmp" => {
            let XmpState::Present(xmp) = &inputs.xmp else {
                return not_checked("XMP paketi yok ya da çözülemedi");
            };
            let info = inputs
                .document
                .trailer
                .get(b"Info")
                .ok()
                .and_then(|value| resolve_dict(inputs.document, value));
            let Some(info) = info else {
                return outcome(
                    CheckStatus::PassedMachineCheck,
                    "Info sözlüğü yok; karşılaştırılacak değer yok",
                    Vec::new(),
                );
            };
            let pairs = [
                ("Title", XMP_NS_DC, "title", "dc:title"),
                ("Trapped", XMP_NS_PDF, "Trapped", "pdf:Trapped"),
                (
                    "GTS_PDFXVersion",
                    XMP_NS_PDFXID,
                    "GTS_PDFXVersion",
                    "pdfxid:GTS_PDFXVersion",
                ),
            ];
            let mut problems = Vec::new();
            let mut compared = 0;
            for (key, ns, name, label) in pairs {
                let Some(info_value) = text_of(inputs.document, info.get(key.as_bytes()).ok())
                else {
                    continue;
                };
                compared += 1;
                match xmp.get(ns, name) {
                    Some(xmp_value) if xmp_value.trim() == info_value.trim() => {}
                    Some(xmp_value) => problems.push(format!(
                        "Info /{key} \"{}\" ≠ {label} \"{}\"",
                        info_value.trim(),
                        xmp_value.trim()
                    )),
                    None => problems.push(format!("Info /{key} var, {label} yok")),
                }
            }
            if compared == 0 {
                return outcome(
                    CheckStatus::PassedMachineCheck,
                    "Info sözlüğünde Title, Trapped ya da GTS_PDFXVersion yok",
                    Vec::new(),
                );
            }
            pass_or_fail(
                problems,
                "Karşılaştırılan Info değerleri XMP ile aynı",
                "Info ile XMP farklı",
            )
        }
        "trapped" => {
            let XmpState::Present(xmp) = &inputs.xmp else {
                return not_checked("XMP paketi yok ya da çözülemedi");
            };
            match xmp.get(XMP_NS_PDF, "Trapped").map(|value| value.trim().to_string()) {
                Some(value) if value == "True" || value == "False" => outcome(
                    CheckStatus::PassedMachineCheck,
                    format!("pdf:Trapped = {value}"),
                    Vec::new(),
                ),
                Some(value) if value == "Unknown" => not_checked(
                    "pdf:Trapped = Unknown; herkese açık kaynak PDF/X-4 için izinli değerleri belirtmiyor",
                ),
                Some(value) => outcome(
                    CheckStatus::Failed,
                    "pdf:Trapped tanınmayan bir değer taşıyor",
                    vec![format!("Değer: {value}")],
                ),
                None => outcome(CheckStatus::Failed, "XMP'de pdf:Trapped yok", Vec::new()),
            }
        }
        "page_boxes" => {
            let scan = &inputs.pages;
            if !scan.unreadable.is_empty() {
                return outcome(
                    CheckStatus::NotChecked,
                    "Bazı sayfaların kutuları okunamadı",
                    scan.unreadable.clone(),
                );
            }
            if scan.pages == 0 {
                return not_checked("Belgede sayfa bulunamadı");
            }
            pass_or_fail(
                scan.without_trim_or_art.clone(),
                &format!(
                    "{} sayfanın hepsinde kendi TrimBox ya da ArtBox'ı var",
                    scan.pages
                ),
                "TrimBox ya da ArtBox'ı olmayan sayfalar",
            )
        }
        "no_scripting" => pass_or_fail(
            inputs.objects.scripting.clone(),
            "JavaScript eylemi bulunmadı",
            "JavaScript eylemi bulundu",
        ),
        "no_multimedia" => pass_or_fail(
            inputs.objects.multimedia.clone(),
            "Multimedya açıklaması ya da eylemi bulunmadı",
            "Multimedya bulundu",
        ),
        "no_external_content" => pass_or_fail(
            inputs.objects.external.clone(),
            "Dış dosya, referans XObject ya da OPI bulunmadı",
            "Dış içerik bağımlılığı bulundu",
        ),
        "not_inspectable" => {
            not_checked("Bu uygulama içerik akışı kullanımını ve glif kapsamını incelemez")
        }
        other => not_checked(format!("Bilinmeyen kontrol: {other}")),
    }
}

/// `SOURCE_REQUIRED` kurallarının gözlemleri: makine sonucu üretmez, yalnız listeler.
fn observe(rule: &PolicyRule, inputs: &Inputs<'_>) -> Outcome {
    let reason = "Herkese açık bir kaynağa bağlanmadı (SOURCE_REQUIRED); sonuç üretilmez, yalnız gözlem listelenir";
    if inputs.encrypted && rule.check != "observe_header_version" {
        return not_checked(format!("{reason}. {ENCRYPTED_NOT_CHECKED}"));
    }
    let evidence: Vec<String> = match rule.check.as_str() {
        "observe_output_intent_subtypes" => inputs.print.map_or_else(Vec::new, |print| {
            print
                .output_intents
                .iter()
                .map(|intent| format!("/S {}", intent.subtype.as_deref().unwrap_or("yok")))
                .take(MAX_EVIDENCE)
                .collect()
        }),
        "observe_output_condition_identifiers" => inputs.print.map_or_else(Vec::new, |print| {
            print
                .output_intents
                .iter()
                .map(|intent| {
                    intent
                        .output_condition_identifier
                        .clone()
                        .unwrap_or_else(|| "yok".to_string())
                })
                .take(MAX_EVIDENCE)
                .collect()
        }),
        "observe_trim_and_art" => inputs.pages.trim_and_art.clone(),
        "observe_bleed_relation" => inputs
            .pages
            .bleed_not_containing_trim
            .iter()
            .map(|page| format!("{page}: BleedBox TrimBox'ı kapsamıyor"))
            .collect(),
        "observe_annotation_placement" => inputs.pages.annotations_in_boxes.clone(),
        "observe_embedded_files" => {
            let mut evidence = Vec::new();
            if let Some(count) = embedded_file_names(inputs.document) {
                evidence.push(format!("EmbeddedFiles ad ağacı: en az {count} girdi"));
            }
            if inputs.objects.file_attachments > 0 {
                evidence.push(format!(
                    "{} dosya eki açıklaması",
                    inputs.objects.file_attachments
                ));
            }
            evidence
        }
        "observe_header_version" => vec![format!("Başlık sürümü: PDF {}", inputs.document.version)],
        "observe_spot_colors" => inputs.print.map_or_else(Vec::new, |print| {
            print
                .spot_colors
                .iter()
                .map(|spot| {
                    format!(
                        "{} [{}] alternatif: {}",
                        spot.family,
                        spot.colorant_names.join(", "),
                        spot.alternate_family.as_deref().unwrap_or("yok")
                    )
                })
                .take(MAX_EVIDENCE)
                .collect()
        }),
        _ => Vec::new(),
    };
    outcome(CheckStatus::NotChecked, reason, evidence)
}

fn citation(
    policy: &ReadinessPolicy,
    reference: Option<&RuleSourceRef>,
) -> Option<ReadinessSourceCitation> {
    let reference = reference?;
    let source = policy.sources.get(&reference.reference)?;
    Some(ReadinessSourceCitation {
        name: source.name.clone(),
        publisher: source.publisher.clone(),
        url: source.url.clone(),
        section: reference.section.clone(),
        quote: reference.quote.clone(),
    })
}

/// Raporu politika ve girdilerden kurar.
fn build_report(
    policy: &ReadinessPolicy,
    identity: ReadinessIdentity,
    document_sha256: String,
    inputs: &Inputs<'_>,
) -> PdfXReadinessReport {
    let mut summary = ReadinessSummary::default();
    let checks: Vec<ReadinessCheck> = policy
        .rules
        .iter()
        .map(|rule| {
            let result = evaluate(rule, inputs);
            match result.status {
                CheckStatus::PassedMachineCheck => summary.passed_machine_check += 1,
                CheckStatus::Failed => summary.failed += 1,
                CheckStatus::NotChecked => summary.not_checked += 1,
            }
            if rule.source_status == SourceStatus::SourceRequired {
                summary.source_required += 1;
            }
            ReadinessCheck {
                rule_id: rule.id.clone(),
                title: rule.title.clone(),
                status: result.status,
                source_status: rule.source_status,
                source: citation(policy, rule.source.as_ref()),
                reason: result.reason,
                evidence: result.evidence,
            }
        })
        .collect();
    PdfXReadinessReport {
        schema_version: READINESS_SCHEMA_VERSION.to_string(),
        methodology_version: READINESS_METHODOLOGY_VERSION.to_string(),
        policy_id: policy.policy_id.clone(),
        policy_version: policy.policy_version.clone(),
        target: policy.target.clone(),
        identity,
        document_sha256,
        conformance_claim: false,
        summary,
        checks,
        limitations: vec![
            "Bu bir uygunluk sonucu değildir: kurallar lisanslı ISO 15930-7 metninden değil, herkese açık ikincil kaynaklardan alındı; bağımsız bir PDF/X doğrulayıcısı çalıştırılmadı.".to_string(),
            "Tanım düzeyinde inceleme: içerik akışlarında hangi renk uzaylarının ve fontların kullanıldığı, glif kapsamı ve görünür sonuç incelenmez.".to_string(),
            "Nesne taraması dosyadaki bütün nesneleri sayar; kullanılmayan nesneler de bulgu üretebilir.".to_string(),
            "XMP okuyucusu sınırlıdır: basit öğe ve öznitelik biçimindeki özellikleri ad alanına göre arar.".to_string(),
        ],
    }
}

fn readiness_error(code: &'static str, message: impl Into<String>) -> SessionJobOperationError {
    SessionJobOperationError::failed_with_code(code, message)
}

/// Snapshot üzerinde hazırlık denetimi (job worker). Belge değişmez.
pub(crate) fn check_snapshot(
    snapshot: &Path,
    credential: Option<&str>,
    target: &str,
    identity: ReadinessIdentity,
    cancellation: PrepressCancellation<'_>,
) -> Result<PdfXReadinessReport, SessionJobOperationError> {
    let policy = policy_for(target)
        .map_err(|message| readiness_error("PDF_X_READINESS_INVALID_TARGET", message))?;
    cancellation.check()?;
    let bytes = crate::document_structure::read_bounded_bytes(
        snapshot,
        crate::document_structure::MAX_STRUCTURE_INPUT_BYTES,
        || "PDF hazırlık denetimi için çok büyük (256 MiB sınırı)".to_string(),
    )
    .map_err(|message| readiness_error("PDF_X_READINESS_INPUT_REJECTED", message))?;
    let document_sha256 = format!("sha256:{}", hex_lower(&Sha256::digest(&bytes)));
    let document =
        crate::lopdf_compat::load_mem_with_credential(&bytes, credential).map_err(|error| {
            readiness_error(
                "PDF_X_READINESS_PARSE_FAILED",
                format!("PDF yapısı ayrıştırılamadı: {error:?}"),
            )
        })?;
    let encrypted = crate::lopdf_compat::was_encrypted(&document);
    cancellation.check()?;
    let print = if encrypted {
        None
    } else {
        Some(crate::prepress::inspect_print_resources(
            snapshot.to_string_lossy().to_string(),
            None,
            PrepressResultIdentity {
                session_id: identity.session_id.clone(),
                content_generation: identity.content_generation,
                physical_page_index: 0,
                request_id: identity.request_id.clone(),
                methodology_version: crate::prepress::PRINT_INSPECTION_VERSION.to_string(),
            },
            cancellation,
        )?)
    };
    cancellation.check()?;
    let (objects, pages, xmp) = if encrypted {
        (
            ObjectScan::default(),
            PageScan::default(),
            XmpState::Missing,
        )
    } else {
        (
            scan_objects(&document),
            scan_pages(&document),
            read_xmp(&document),
        )
    };
    let inputs = Inputs {
        document: &document,
        encrypted,
        print: print.as_ref(),
        xmp,
        objects,
        pages,
    };
    Ok(build_report(&policy, identity, document_sha256, &inputs))
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Uygulanan bütün kontrol kimlikleri (politika testleri için).
#[cfg(test)]
pub(crate) fn known_checks() -> BTreeSet<&'static str> {
    [
        "encryption",
        "output_intent_present",
        "output_profile_embedded",
        "fonts_embedded",
        "xmp_present",
        "xmp_required_properties",
        "version_identifier",
        "info_matches_xmp",
        "trapped",
        "page_boxes",
        "no_scripting",
        "no_multimedia",
        "no_external_content",
        "not_inspectable",
        "observe_output_intent_subtypes",
        "observe_output_condition_identifiers",
        "observe_trim_and_art",
        "observe_bleed_relation",
        "observe_annotation_placement",
        "observe_embedded_files",
        "observe_header_version",
        "observe_spot_colors",
    ]
    .into_iter()
    .collect()
}

#[cfg(test)]
mod tests;
