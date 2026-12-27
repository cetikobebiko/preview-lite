//! ISO 32000-1 §12.7.7 FDF (Forms Data Format) yazıcı ve sınırlı ayrıştırıcı.
//!
//! Tamamen bellek-içi ve yalıtılmış job worker'da çalışır; hiçbir dış dosya veya ağ erişimi
//! yapmaz. `/JavaScript`, harici dosya/URL referansları, bozuk veya aşırı büyük akışlar,
//! döngülü `/Kids` / `/Parent` / `/IRT` / dolaylı referans zincirleri güvenli biçimde reddedilir.

use super::richtext::{rich_text_to_plain_text, sanitize_default_style, sanitize_rich_text};
use super::{
    annotation_payload_bytes, charge_parsed_bytes, AnnotKind, ExchangeFormat, ReplyType,
    XfdfAnnotation, XfdfData, XfdfField, MAX_COORDINATE, MAX_FIELD_DEPTH, MAX_FIELD_NAME_BYTES,
    MAX_FIELD_VALUES, MAX_ITEMS, MAX_PARSED_BYTES, MAX_TEXT_CHARS, MAX_XFDF_BYTES,
};
use std::collections::{HashMap, HashSet};

const MAX_FDF_OBJECTS: usize = 50_000;
const MAX_FDF_CONTAINER_DEPTH: usize = 64;
const MAX_FDF_TOKENS: usize = 2_000_000;
const MAX_FDF_STRING_BYTES: usize = MAX_TEXT_CHARS * 4;
const MAX_FDF_REF_DEPTH: usize = 32;
const MAX_FDF_FIELD_TRAVERSAL_NODES: usize = MAX_ITEMS * 4;

// ---------------------------------------------------------------------------
// PDFDocEncoding tablosu (ISO 32000-1 Ek D.2) ve metin kodlama/çözme
// ---------------------------------------------------------------------------

/// PDFDocEncoding 0x80..=0x9F kod noktaları (ISO 32000-1 Ek D.2).
const PDF_DOC_80_9F: [char; 32] = [
    '\u{2022}', // 0x80 BULLET
    '\u{2020}', // 0x81 DAGGER
    '\u{2021}', // 0x82 DOUBLE DAGGER
    '\u{2026}', // 0x83 HORIZONTAL ELLIPSIS
    '\u{2014}', // 0x84 EM DASH
    '\u{2013}', // 0x85 EN DASH
    '\u{0192}', // 0x86 LATIN SMALL LETTER F WITH HOOK
    '\u{2044}', // 0x87 FRACTION SLASH
    '\u{2039}', // 0x88 SINGLE LEFT-POINTING ANGLE QUOTATION MARK
    '\u{203A}', // 0x89 SINGLE RIGHT-POINTING ANGLE QUOTATION MARK
    '\u{2212}', // 0x8A MINUS SIGN
    '\u{2030}', // 0x8B PER MILLE SIGN
    '\u{201E}', // 0x8C DOUBLE LOW-9 QUOTATION MARK
    '\u{201C}', // 0x8D LEFT DOUBLE QUOTATION MARK
    '\u{201D}', // 0x8E RIGHT DOUBLE QUOTATION MARK
    '\u{2018}', // 0x8F LEFT SINGLE QUOTATION MARK
    '\u{2019}', // 0x90 RIGHT SINGLE QUOTATION MARK
    '\u{201A}', // 0x91 SINGLE LOW-9 QUOTATION MARK
    '\u{2122}', // 0x92 TRADE MARK SIGN
    '\u{FB01}', // 0x93 LATIN SMALL LIGATURE FI
    '\u{FB02}', // 0x94 LATIN SMALL LIGATURE FL
    '\u{0141}', // 0x95 LATIN CAPITAL LETTER L WITH STROKE
    '\u{0152}', // 0x96 LATIN CAPITAL LIGATURE OE
    '\u{0160}', // 0x97 LATIN CAPITAL LETTER S WITH CARON
    '\u{0178}', // 0x98 LATIN CAPITAL LETTER Y WITH DIAERESIS
    '\u{017D}', // 0x99 LATIN CAPITAL LETTER Z WITH CARON
    '\u{0131}', // 0x9A LATIN SMALL LETTER DOTLESS I
    '\u{0142}', // 0x9B LATIN SMALL LETTER L WITH STROKE
    '\u{0153}', // 0x9C LATIN SMALL LIGATURE OE
    '\u{0161}', // 0x9D LATIN SMALL LETTER S WITH CARON
    '\u{017E}', // 0x9E LATIN SMALL LETTER Z WITH CARON
    '\u{FFFD}', // 0x9F undefined
];

/// PDF metin dizesini çözer: UTF-16BE (`FE FF`), UTF-8 (`EF BB BF`) veya PDFDocEncoding.
pub(crate) fn decode_fdf_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .chunks(2)
            .map(|pair| u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            0x18 => out.push('\u{02D8}'),
            0x19 => out.push('\u{02C7}'),
            0x1A => out.push('\u{02C6}'),
            0x1B => out.push('\u{02D9}'),
            0x1C => out.push('\u{02DD}'),
            0x1D => out.push('\u{02DB}'),
            0x1E => out.push('\u{02DA}'),
            0x1F => out.push('\u{02DC}'),
            0x80..=0x9F => out.push(PDF_DOC_80_9F[(b - 0x80) as usize]),
            0xA0 => out.push('\u{20AC}'), // EURO SIGN
            _ => out.push(char::from(b)),
        }
    }
    out
}

/// PDF metin dizesi yazar: saf yazdırılabilir ASCII için kaçışlı literal `(...)`,
/// ASCII dışı karakterler için UTF-16BE BOM hex dizesi `<FEFF...>`.
fn write_pdf_string(out: &mut Vec<u8>, text: &str) {
    let is_safe_ascii = text
        .bytes()
        .all(|b| b == b'\n' || b == b'\r' || b == b'\t' || (0x20..=0x7E).contains(&b));
    if is_safe_ascii {
        out.push(b'(');
        for b in text.bytes() {
            match b {
                b'\\' => out.extend_from_slice(b"\\\\"),
                b'(' => out.extend_from_slice(b"\\("),
                b')' => out.extend_from_slice(b"\\)"),
                b'\r' => out.extend_from_slice(b"\\r"),
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\t' => out.extend_from_slice(b"\\t"),
                _ => out.push(b),
            }
        }
        out.push(b')');
    } else {
        out.extend_from_slice(b"<FEFF");
        for unit in text.encode_utf16() {
            let [hi, lo] = unit.to_be_bytes();
            push_hex_byte(out, hi);
            push_hex_byte(out, lo);
        }
        out.push(b'>');
    }
}

fn push_hex_byte(out: &mut Vec<u8>, b: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push(HEX[(b >> 4) as usize]);
    out.push(HEX[(b & 0x0F) as usize]);
}

fn write_pdf_name(out: &mut Vec<u8>, name: &str) {
    out.push(b'/');
    for b in name.bytes() {
        if !(0x21..=0x7E).contains(&b)
            || matches!(
                b,
                b'#' | b'/' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'%'
            )
        {
            out.push(b'#');
            push_hex_byte(out, b);
        } else {
            out.push(b);
        }
    }
}

fn format_num(value: f32) -> String {
    let rounded = (f64::from(value) * 10_000.0).round() / 10_000.0;
    let text = format!("{rounded:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".into()
    } else {
        trimmed.into()
    }
}

fn write_f32_array(out: &mut Vec<u8>, values: &[f32]) {
    out.push(b'[');
    for (idx, v) in values.iter().enumerate() {
        if idx > 0 {
            out.push(b' ');
        }
        out.extend_from_slice(format_num(*v).as_bytes());
    }
    out.push(b']');
}

fn write_rgb_array(out: &mut Vec<u8>, [r, g, b]: [u8; 3]) {
    write_f32_array(
        out,
        &[
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
        ],
    );
}

// ---------------------------------------------------------------------------
// FDF Yazma (ISO 32000-1 §12.7.7)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FdfFieldNode {
    name: String,
    values: Option<Vec<String>>,
    rich_value: Option<String>,
    children: Vec<usize>,
}

struct FdfFieldTree {
    nodes: Vec<FdfFieldNode>,
}

impl FdfFieldTree {
    fn new() -> Self {
        Self {
            nodes: vec![FdfFieldNode::default()],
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
                    self.nodes.push(FdfFieldNode {
                        name: segment.to_string(),
                        ..FdfFieldNode::default()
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

    /// Yinelemeli (stack-safe) `/Fields` ağacı serileştirme.
    fn write_children(&self, out: &mut Vec<u8>) {
        enum Frame {
            Enter(usize),
            AfterKids,
            CloseDict,
        }
        out.push(b'[');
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
                    out.extend_from_slice(b"\n<< /T ");
                    write_pdf_string(out, &node.name);
                    if let Some(values) = &node.values {
                        if values.len() == 1 {
                            out.extend_from_slice(b" /V ");
                            write_pdf_string(out, &values[0]);
                        } else {
                            out.extend_from_slice(b" /V [");
                            for (i, v) in values.iter().enumerate() {
                                if i > 0 {
                                    out.push(b' ');
                                }
                                write_pdf_string(out, v);
                            }
                            out.push(b']');
                        }
                    }
                    if let Some(rv) = &node.rich_value {
                        out.extend_from_slice(b" /RV ");
                        write_pdf_string(out, rv);
                    }
                    stack.push(Frame::CloseDict);
                    if !node.children.is_empty() {
                        out.extend_from_slice(b" /Kids [");
                        stack.push(Frame::AfterKids);
                        for &child_idx in node.children.iter().rev() {
                            stack.push(Frame::Enter(child_idx));
                        }
                    }
                }
                Frame::AfterKids => {
                    out.push(b']');
                }
                Frame::CloseDict => {
                    out.extend_from_slice(b" >>");
                }
            }
        }
        out.push(b']');
    }
}

/// `data`'yı ISO 32000-1 §12.7.7 `%FDF-1.2` baytlarına dönüştürür.
pub fn write_fdf(data: &XfdfData, file_name: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(b"%FDF-1.2\n%\xE2\xE3\xCF\xD3\n");

    // Nesne 1 = FDF katalogu; Nesne 2.. = her açıklama dolaylı nesne olarak (böylece /IRT
    // dolaylı referans `N 0 R` olarak yazılabilir).
    let first_annot_obj_num = 2u32;
    let mut annot_obj_by_page_nm: HashMap<(u32, &str), u32> = HashMap::new();
    for (idx, annot) in data.annotations.iter().enumerate() {
        if let Some(nm) = annot.name.as_deref() {
            annot_obj_by_page_nm
                .entry((annot.page, nm))
                .or_insert(first_annot_obj_num + idx as u32);
        }
    }

    // 1 0 obj (FDF Catalog)
    out.extend_from_slice(b"1 0 obj\n<<\n/FDF <<\n/F ");
    write_pdf_string(&mut out, file_name);
    if !data.fields.is_empty() {
        let mut tree = FdfFieldTree::new();
        for field in &data.fields {
            tree.insert(
                field.name.split('.'),
                &field.values,
                field.rich_value.as_deref(),
            );
        }
        out.extend_from_slice(b"\n/Fields ");
        tree.write_children(&mut out);
    }
    if !data.annotations.is_empty() {
        out.extend_from_slice(b"\n/Annots [");
        for idx in 0..data.annotations.len() {
            if idx > 0 {
                out.push(b' ');
            }
            out.extend_from_slice(format!("{} 0 R", first_annot_obj_num + idx as u32).as_bytes());
        }
        out.push(b']');
    }
    out.extend_from_slice(b"\n>>\n>>\nendobj\n");

    // 2..N 0 obj (Annotations)
    for (idx, annot) in data.annotations.iter().enumerate() {
        let obj_num = first_annot_obj_num + idx as u32;
        out.extend_from_slice(format!("{obj_num} 0 obj\n<<\n/Type /Annot\n/Subtype ").as_bytes());
        write_pdf_name(&mut out, annot.kind.subtype());
        out.extend_from_slice(format!("\n/Page {}", annot.page).as_bytes());
        out.extend_from_slice(b"\n/Rect ");
        write_f32_array(&mut out, &annot.rect);

        if let Some(color) = annot.color {
            out.extend_from_slice(b"\n/C ");
            write_rgb_array(&mut out, color);
        }
        if let Some(ic) = annot.interior_color {
            out.extend_from_slice(b"\n/IC ");
            write_rgb_array(&mut out, ic);
        }
        if let Some(opacity) = annot.opacity {
            out.extend_from_slice(format!("\n/CA {}", format_num(opacity)).as_bytes());
        }
        if let Some(contents) = annot.contents.as_deref() {
            out.extend_from_slice(b"\n/Contents ");
            write_pdf_string(&mut out, contents);
        }
        if let Some(title) = annot.title.as_deref() {
            out.extend_from_slice(b"\n/T ");
            write_pdf_string(&mut out, title);
        }
        if let Some(subj) = annot.subject.as_deref() {
            out.extend_from_slice(b"\n/Subj ");
            write_pdf_string(&mut out, subj);
        }
        if let Some(nm) = annot.name.as_deref() {
            out.extend_from_slice(b"\n/NM ");
            write_pdf_string(&mut out, nm);
        }
        if let Some(irt_nm) = annot.in_reply_to.as_deref() {
            out.extend_from_slice(b"\n/IRT ");
            if let Some(&parent_obj) = annot_obj_by_page_nm.get(&(annot.page, irt_nm)) {
                out.extend_from_slice(format!("{parent_obj} 0 R").as_bytes());
            } else {
                write_pdf_string(&mut out, irt_nm);
            }
            let rt = annot.reply_type.unwrap_or(ReplyType::Reply);
            out.extend_from_slice(b"\n/RT ");
            write_pdf_name(&mut out, rt.pdf_name());
        } else if let Some(rt) = annot.reply_type {
            out.extend_from_slice(b"\n/RT ");
            write_pdf_name(&mut out, rt.pdf_name());
        }
        if let Some(rc) = annot.rich_text.as_deref() {
            out.extend_from_slice(b"\n/RC ");
            write_pdf_string(&mut out, rc);
        }
        if let Some(ds) = annot.default_style.as_deref() {
            out.extend_from_slice(b"\n/DS ");
            write_pdf_string(&mut out, ds);
        }
        if let Some(da) = annot.default_appearance.as_deref() {
            out.extend_from_slice(b"\n/DA ");
            write_pdf_string(&mut out, da);
        }
        if !annot.coords.is_empty() {
            out.extend_from_slice(b"\n/QuadPoints ");
            write_f32_array(&mut out, &annot.coords);
        }
        if !annot.ink.is_empty() {
            out.extend_from_slice(b"\n/InkList [");
            for (s_idx, stroke) in annot.ink.iter().enumerate() {
                if s_idx > 0 {
                    out.push(b' ');
                }
                let flat: Vec<f32> = stroke.iter().flat_map(|[x, y]| [*x, *y]).collect();
                write_f32_array(&mut out, &flat);
            }
            out.push(b']');
        }
        if !annot.vertices.is_empty() {
            let flat: Vec<f32> = annot.vertices.iter().flat_map(|[x, y]| [*x, *y]).collect();
            out.extend_from_slice(b"\n/Vertices ");
            write_f32_array(&mut out, &flat);
        }
        if let Some(line) = annot.line {
            out.extend_from_slice(b"\n/L ");
            write_f32_array(&mut out, &line);
        }
        if let Some([head, tail]) = annot.line_endings.as_ref() {
            out.extend_from_slice(b"\n/LE [");
            write_pdf_name(&mut out, head);
            out.push(b' ');
            write_pdf_name(&mut out, tail);
            out.push(b']');
        }
        if let Some(name) = annot.stamp_name.as_deref() {
            out.extend_from_slice(b"\n/Name ");
            write_pdf_name(&mut out, name);
        }
        if let Some(width) = annot.width {
            out.extend_from_slice(format!("\n/BS << /W {} /S /S >>", format_num(width)).as_bytes());
        }
        if let Some(cdate) = annot.creation_date.as_deref() {
            out.extend_from_slice(b"\n/CreationDate ");
            write_pdf_string(&mut out, cdate);
        }
        if let Some(mdate) = annot.date.as_deref() {
            out.extend_from_slice(b"\n/M ");
            write_pdf_string(&mut out, mdate);
        }
        out.extend_from_slice(b"\n>>\nendobj\n");
    }

    out.extend_from_slice(b"trailer\n<<\n/Root 1 0 R\n>>\n%%EOF\n");
    out
}

// ---------------------------------------------------------------------------
// Sınırlı FDF Ayrıştırıcı (ISO 32000-1 §12.7.7)
// ---------------------------------------------------------------------------

type ObjId = (u32, u16);

#[derive(Clone, Debug)]
enum FdfObj {
    Null,
    Bool,
    Int(i64),
    Real(f64),
    Name(Vec<u8>),
    String(Vec<u8>),
    Array(Vec<FdfObj>),
    Dict(Vec<(Vec<u8>, FdfObj)>),
    Stream {
        dict: Vec<(Vec<u8>, FdfObj)>,
        data: Vec<u8>,
    },
    Ref(ObjId),
}

impl FdfObj {
    fn as_dict(&self) -> Option<&[(Vec<u8>, FdfObj)]> {
        match self {
            Self::Dict(entries) | Self::Stream { dict: entries, .. } => Some(entries),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[FdfObj]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    fn as_name(&self) -> Option<&[u8]> {
        match self {
            Self::Name(name) => Some(name),
            _ => None,
        }
    }

    fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Int(v) => Some(*v as f32).filter(|n| n.is_finite()),
            Self::Real(v) => Some(*v as f32).filter(|n| n.is_finite()),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    fn as_ref(&self) -> Option<ObjId> {
        match self {
            Self::Ref(id) => Some(*id),
            _ => None,
        }
    }
}

fn dict_get<'a>(dict: &'a [(Vec<u8>, FdfObj)], key: &[u8]) -> Option<&'a FdfObj> {
    // PDF/FDF'te aynı anahtar yinelenirse sonuncusu geçerlidir.
    dict.iter()
        .rev()
        .find(|(k, _)| k.as_slice() == key)
        .map(|(_, v)| v)
}

struct FdfDoc {
    objects: HashMap<ObjId, FdfObj>,
    trailer_root: Option<ObjId>,
}

impl FdfDoc {
    fn resolve<'a>(&'a self, mut obj: &'a FdfObj) -> Result<&'a FdfObj, String> {
        let mut seen = HashSet::new();
        for _ in 0..MAX_FDF_REF_DEPTH {
            match obj {
                FdfObj::Ref(id) => {
                    if !seen.insert(*id) {
                        return Err("FDF içinde döngülü nesne referansı tespit edildi".into());
                    }
                    obj = self
                        .objects
                        .get(id)
                        .ok_or_else(|| format!("FDF nesnesi bulunamadı: {} {} R", id.0, id.1))?;
                }
                other => return Ok(other),
            }
        }
        Err("FDF dolaylı referans zinciri çok derin".into())
    }

    fn resolve_text_or_stream(&self, obj: &FdfObj) -> Result<Option<String>, String> {
        match self.resolve(obj)? {
            FdfObj::String(bytes) => {
                let text = decode_fdf_text(bytes);
                if text.chars().count() > MAX_TEXT_CHARS {
                    return Err("FDF metni çok uzun".into());
                }
                Ok(Some(text))
            }
            FdfObj::Stream { dict, data } => {
                let decoded_bytes = decode_fdf_stream(self, dict, data)?;
                let text = decode_fdf_text(&decoded_bytes);
                if text.chars().count() > MAX_TEXT_CHARS {
                    return Err("FDF akış metni çok uzun".into());
                }
                Ok(Some(text))
            }
            FdfObj::Null => Ok(None),
            _ => Ok(None),
        }
    }
}

fn decode_fdf_stream(
    doc: &FdfDoc,
    dict: &[(Vec<u8>, FdfObj)],
    data: &[u8],
) -> Result<Vec<u8>, String> {
    let Some(filter_obj) = dict_get(dict, b"Filter") else {
        if data.len() > MAX_FDF_STRING_BYTES {
            return Err("FDF akışı boyut sınırını aşıyor".into());
        }
        return Ok(data.to_vec());
    };
    let resolved = doc.resolve(filter_obj)?;
    let filter_name = match resolved {
        FdfObj::Name(name) => name.as_slice(),
        FdfObj::Array(items) if items.len() == 1 => doc
            .resolve(&items[0])?
            .as_name()
            .ok_or("FDF akış /Filter geçersiz")?,
        _ => return Err("FDF zincirli veya desteklenmeyen akış filtresi reddedildi".into()),
    };
    if filter_name != b"FlateDecode" {
        return Err("FDF desteklenmeyen akış filtresi reddedildi".into());
    }
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, MAX_FDF_STRING_BYTES)
        .map_err(|_| "FDF sıkıştırılmış akış çözülemedi veya sınır aşıldı".to_string())
}

// ---------------------------------------------------------------------------
// Sınırlı FDF Sözlük/Nesne Okuyucu
// ---------------------------------------------------------------------------

struct FdfParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    tokens: usize,
    parsed_bytes: usize,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'\x0C' | b'\0')
}

fn is_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

impl<'a> FdfParser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            tokens: 0,
            parsed_bytes: 0,
        }
    }

    fn bump_token(&mut self) -> Result<(), String> {
        self.tokens += 1;
        if self.tokens > MAX_FDF_TOKENS {
            return Err("FDF jeton sayısı sınırı aşıldı".into());
        }
        Ok(())
    }

    fn charge_bytes(&mut self, n: usize) -> Result<(), String> {
        charge_parsed_bytes(&mut self.parsed_bytes, n)
    }

    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if is_ws(b) {
                self.pos += 1;
            } else if b == b'%' {
                while self.pos < self.bytes.len()
                    && self.bytes[self.pos] != b'\n'
                    && self.bytes[self.pos] != b'\r'
                {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek2(&self) -> Option<[u8; 2]> {
        if self.pos + 1 < self.bytes.len() {
            Some([self.bytes[self.pos], self.bytes[self.pos + 1]])
        } else {
            None
        }
    }

    fn read_keyword(&mut self) -> &'a [u8] {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if is_ws(b) || is_delim(b) {
                break;
            }
            self.pos += 1;
        }
        &self.bytes[start..self.pos]
    }

    fn read_name(&mut self) -> Result<Vec<u8>, String> {
        self.bump_token()?;
        if self.peek() != Some(b'/') {
            return Err("FDF ad '/' ile başlamalı".into());
        }
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if is_ws(b) || is_delim(b) {
                break;
            }
            if b == b'#' {
                if self.pos + 2 >= self.bytes.len() {
                    return Err("FDF ad içinde eksik hex kaçışı".into());
                }
                let hi = hex_nibble(self.bytes[self.pos + 1])
                    .ok_or("FDF ad içinde geçersiz hex kaçışı")?;
                let lo = hex_nibble(self.bytes[self.pos + 2])
                    .ok_or("FDF ad içinde geçersiz hex kaçışı")?;
                out.push((hi << 4) | lo);
                self.pos += 3;
            } else {
                out.push(b);
                self.pos += 1;
            }
            if out.len() > 1_024 {
                return Err("FDF ad çok uzun".into());
            }
        }
        self.charge_bytes(out.len())?;
        Ok(out)
    }

    fn read_literal_string(&mut self) -> Result<Vec<u8>, String> {
        self.bump_token()?;
        if self.peek() != Some(b'(') {
            return Err("FDF literal dize '(' ile başlamalı".into());
        }
        self.pos += 1;
        let mut out = Vec::new();
        let mut paren_depth = 1usize;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'\\' => {
                    if self.pos >= self.bytes.len() {
                        return Err("FDF dize kaçışı tamamlanmamış".into());
                    }
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut val = u32::from(esc - b'0');
                            for _ in 0..2 {
                                if let Some(d @ b'0'..=b'7') = self.peek() {
                                    val = (val << 3) | u32::from(d - b'0');
                                    self.pos += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    paren_depth += 1;
                    if paren_depth > MAX_FDF_CONTAINER_DEPTH {
                        return Err("FDF dize parantez iç içeliği çok derin".into());
                    }
                    out.push(b'(');
                }
                b')' => {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        self.charge_bytes(out.len())?;
                        return Ok(out);
                    }
                    out.push(b')');
                }
                b'\r' => {
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
            if out.len() > MAX_FDF_STRING_BYTES {
                return Err("FDF dizesi boyut sınırını aşıyor".into());
            }
        }
        Err("FDF literal dizesi kapatılmamış".into())
    }

    fn read_hex_string(&mut self) -> Result<Vec<u8>, String> {
        self.bump_token()?;
        if self.peek() != Some(b'<') {
            return Err("FDF hex dizesi '<' ile başlamalı".into());
        }
        self.pos += 1;
        let mut out = Vec::new();
        let mut high: Option<u8> = None;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'>' {
                if let Some(hi) = high {
                    out.push(hi << 4);
                }
                self.charge_bytes(out.len())?;
                return Ok(out);
            }
            if is_ws(b) {
                continue;
            }
            let nibble = hex_nibble(b).ok_or("FDF hex dizesinde geçersiz karakter")?;
            if let Some(hi) = high.take() {
                out.push((hi << 4) | nibble);
                if out.len() > MAX_FDF_STRING_BYTES {
                    return Err("FDF hex dizesi boyut sınırını aşıyor".into());
                }
            } else {
                high = Some(nibble);
            }
        }
        Err("FDF hex dizesi kapatılmamış".into())
    }

    fn parse_object(&mut self, depth: usize) -> Result<FdfObj, String> {
        if depth > MAX_FDF_CONTAINER_DEPTH {
            return Err("FDF nesne iç içelik sınırı aşıldı".into());
        }
        self.skip_ws_and_comments();
        let Some(b) = self.peek() else {
            return Err("FDF beklenmedik dosya sonu".into());
        };
        match b {
            b'/' => Ok(FdfObj::Name(self.read_name()?)),
            b'(' => Ok(FdfObj::String(self.read_literal_string()?)),
            b'<' => {
                if self.peek2() == Some(*b"<<") {
                    self.parse_dict(depth + 1)
                } else {
                    Ok(FdfObj::String(self.read_hex_string()?))
                }
            }
            b'[' => self.parse_array(depth + 1),
            _ => {
                self.bump_token()?;
                let saved = self.pos;
                let word = self.read_keyword();
                match word {
                    b"true" | b"false" => Ok(FdfObj::Bool),
                    b"null" => Ok(FdfObj::Null),
                    _ => {
                        let s = std::str::from_utf8(word)
                            .map_err(|_| "FDF geçersiz belirteç".to_string())?;
                        if let Ok(int_val) = s.parse::<i64>() {
                            // `N G R` dolaylı referans ileri bakışı.
                            if let Some(obj_num) = u32::try_from(int_val).ok().filter(|&n| n > 0) {
                                let after_first = self.pos;
                                self.skip_ws_and_comments();
                                let second_word = self.read_keyword();
                                if let Ok(gen_num) = std::str::from_utf8(second_word)
                                    .ok()
                                    .and_then(|w| w.parse::<u16>().ok())
                                    .ok_or(())
                                {
                                    self.skip_ws_and_comments();
                                    let third_word = self.read_keyword();
                                    if third_word == b"R" {
                                        self.bump_token()?;
                                        return Ok(FdfObj::Ref((obj_num, gen_num)));
                                    }
                                }
                                self.pos = after_first;
                            }
                            Ok(FdfObj::Int(int_val))
                        } else if let Ok(real_val) = s.parse::<f64>() {
                            if !real_val.is_finite() {
                                return Err("FDF sonlu olmayan sayı".into());
                            }
                            Ok(FdfObj::Real(real_val))
                        } else {
                            self.pos = saved;
                            Err(format!("FDF beklenmedik belirteç: {s}"))
                        }
                    }
                }
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<FdfObj, String> {
        self.bump_token()?;
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b']') => {
                    self.pos += 1;
                    return Ok(FdfObj::Array(items));
                }
                Some(_) => {
                    items.push(self.parse_object(depth)?);
                    if items.len() > MAX_ITEMS * 4 {
                        return Err("FDF dizisi çok uzun".into());
                    }
                }
                None => return Err("FDF dizisi kapatılmamış".into()),
            }
        }
    }

    fn parse_dict(&mut self, depth: usize) -> Result<FdfObj, String> {
        self.bump_token()?;
        self.pos += 2; // '<<'
        let mut entries = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek2() == Some(*b">>") {
                self.pos += 2;
                return Ok(FdfObj::Dict(entries));
            }
            if self.peek().is_none() {
                return Err("FDF sözlüğü kapatılmamış".into());
            }
            let key = self.read_name()?;
            let val = self.parse_object(depth)?;
            entries.push((key, val));
            if entries.len() > 2_048 {
                return Err("FDF sözlüğü çok fazla anahtar içeriyor".into());
            }
        }
    }

    fn parse_stream_body(
        &mut self,
        dict: Vec<(Vec<u8>, FdfObj)>,
        objects: &HashMap<ObjId, FdfObj>,
    ) -> Result<FdfObj, String> {
        // `stream` hemen ardından `\r\n` veya `\n` gelmelidir (ISO 32000-1 §7.3.8.1).
        if self.peek() == Some(b'\r') {
            self.pos += 1;
            if self.peek() != Some(b'\n') {
                return Err("FDF stream başlığı '\\r\\n' veya '\\n' ile bitmeli".into());
            }
            self.pos += 1;
        } else if self.peek() == Some(b'\n') {
            self.pos += 1;
        } else {
            return Err("FDF stream başlığı satır sonu ile bitmeli".into());
        }

        // `/Length` doğrudan tam sayı ya da önceden ayrıştırılmış dolaylı nesne olabilir.
        let length_obj = dict_get(&dict, b"Length")
            .ok_or("FDF stream /Length anahtarı zorunludur")?;
        let length = match length_obj {
            FdfObj::Int(n) => *n,
            FdfObj::Ref(id) => objects
                .get(id)
                .and_then(FdfObj::as_i64)
                .ok_or("FDF stream dolaylı /Length çözülemedi")?,
            _ => return Err("FDF stream /Length tam sayı olmalı".into()),
        };
        if length < 0 || length as usize > MAX_FDF_STRING_BYTES {
            return Err("FDF stream /Length geçersiz veya sınırı aşıyor".into());
        }
        let len = length as usize;
        if self.pos.saturating_add(len) > self.bytes.len() {
            return Err("FDF stream /Length dosya sonunu aşıyor".into());
        }
        let data = self.bytes[self.pos..self.pos + len].to_vec();
        self.pos += len;
        self.charge_bytes(len)?;

        // Akış verisinden sonra isteğe bağlı satır sonu + `endstream`.
        while matches!(self.peek(), Some(b'\r' | b'\n' | b' ')) {
            self.pos += 1;
        }
        let end_kw = self.read_keyword();
        if end_kw != b"endstream" {
            return Err("FDF stream 'endstream' ile bitmiyor".into());
        }
        Ok(FdfObj::Stream { dict, data })
    }

    fn parse_document(&mut self) -> Result<FdfDoc, String> {
        // İsteğe bağlı UTF-8 BOM + başlangıç boşluğu.
        if self.bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            self.pos = 3;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
        if !self.bytes[self.pos..].starts_with(b"%FDF-") {
            return Err("Geçerli %FDF- başlığı bulunamadı".into());
        }
        // Sürüm satırını doğrula (`%FDF-1.2`, `%FDF-1.4`, vb.).
        let ver_start = self.pos + 5;
        let mut ver_end = ver_start;
        while ver_end < self.bytes.len()
            && !matches!(self.bytes[ver_end], b'\r' | b'\n')
        {
            ver_end += 1;
        }
        let version = std::str::from_utf8(&self.bytes[ver_start..ver_end])
            .map_err(|_| "FDF sürüm başlığı geçersiz")?
            .trim();
        let valid_version = version.len() >= 3
            && version.as_bytes()[0].is_ascii_digit()
            && version.as_bytes()[1] == b'.'
            && version.as_bytes()[2].is_ascii_digit();
        if !valid_version {
            return Err(format!("FDF sürüm başlığı geçersiz: {version}"));
        }
        self.pos = ver_end;

        let mut objects: HashMap<ObjId, FdfObj> = HashMap::new();
        let mut trailer_root: Option<ObjId> = None;

        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.bytes.len() {
                break;
            }
            let kw = self.read_keyword();
            if kw.is_empty() {
                return Err("FDF ayrıştırmada beklenmedik karakter".into());
            }
            match kw {
                b"trailer" => {
                    let trailer_obj = self.parse_object(0)?;
                    let Some(trailer_dict) = trailer_obj.as_dict() else {
                        return Err("FDF trailer sözlük olmalı".into());
                    };
                    if let Some(root_ref) = dict_get(trailer_dict, b"Root").and_then(FdfObj::as_ref)
                    {
                        trailer_root = Some(root_ref);
                    }
                }
                b"xref" => {
                    // Bazı üreticiler isteğe bağlı xref tablosu ekleyebilir; `trailer`'a kadar atla.
                    while self.pos < self.bytes.len() {
                        self.skip_ws_and_comments();
                        let save = self.pos;
                        let word = self.read_keyword();
                        if word == b"trailer" {
                            self.pos = save;
                            break;
                        }
                        if word.is_empty() {
                            return Err("FDF xref bölümü bozuk".into());
                        }
                    }
                }
                b"startxref" => {
                    self.skip_ws_and_comments();
                    let _ = self.read_keyword();
                }
                _ => {
                    // `N G obj ... endobj`
                    let obj_num: u32 = std::str::from_utf8(kw)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(|| {
                            format!(
                                "FDF beklenmedik üst düzey belirteç: {}",
                                String::from_utf8_lossy(kw)
                            )
                        })?;
                    self.skip_ws_and_comments();
                    let gen_kw = self.read_keyword();
                    let gen_num: u16 = std::str::from_utf8(gen_kw)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or("FDF nesne nesil numarası geçersiz")?;
                    self.skip_ws_and_comments();
                    if self.read_keyword() != b"obj" {
                        return Err("FDF nesnesi 'obj' anahtar sözcüğüyle başlamalı".into());
                    }
                    if objects.len() >= MAX_FDF_OBJECTS {
                        return Err("FDF nesne sayısı sınırı aşıldı".into());
                    }
                    let mut val = self.parse_object(0)?;
                    self.skip_ws_and_comments();
                    let after = self.read_keyword();
                    if after == b"stream" {
                        let FdfObj::Dict(dict) = val else {
                            return Err("FDF stream öncesi sözlük bulunamadı".into());
                        };
                        val = self.parse_stream_body(dict, &objects)?;
                        self.skip_ws_and_comments();
                        if self.read_keyword() != b"endobj" {
                            return Err("FDF stream nesnesi 'endobj' ile bitmiyor".into());
                        }
                    } else if after != b"endobj" {
                        return Err("FDF nesnesi 'endobj' ile bitmiyor".into());
                    }
                    objects.insert((obj_num, gen_num), val);
                }
            }
        }

        Ok(FdfDoc {
            objects,
            trailer_root,
        })
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// FDF -> XfdfData dönüşümü ve güvenlik kontrolleri
// ---------------------------------------------------------------------------

fn validate_safe_file_spec(doc: &FdfDoc, obj: &FdfObj, key_name: &str) -> Result<(), String> {
    let check_str = |s: &str| -> Result<(), String> {
        let lower = s.trim().to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ftp://")
            || lower.starts_with("file://")
            || lower.starts_with("\\\\")
        {
            return Err(format!(
                "FDF {key_name} harici/ağ dosya referansı güvenlik nedeniyle reddedildi"
            ));
        }
        Ok(())
    };
    match doc.resolve(obj)? {
        FdfObj::String(bytes) => check_str(&decode_fdf_text(bytes)),
        FdfObj::Dict(dict) => {
            if let Some(fs) = dict_get(dict, b"FS") {
                if doc.resolve(fs)?.as_name() == Some(b"URL") {
                    return Err(format!(
                        "FDF {key_name} /FS /URL harici dosya referansı reddedildi"
                    ));
                }
            }
            if let Some(f) = dict_get(dict, b"F") {
                if let FdfObj::String(bytes) = doc.resolve(f)? {
                    check_str(&decode_fdf_text(bytes))?;
                }
            }
            if let Some(uf) = dict_get(dict, b"UF") {
                if let FdfObj::String(bytes) = doc.resolve(uf)? {
                    check_str(&decode_fdf_text(bytes))?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn fdf_color_from_array(doc: &FdfDoc, obj: &FdfObj) -> Result<Option<[u8; 3]>, String> {
    let Some(arr) = doc.resolve(obj)?.as_array() else {
        return Ok(None);
    };
    if arr.is_empty() {
        return Ok(None);
    }
    let mut vals = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(v) = doc.resolve(item)?.as_f32() else {
            return Ok(None);
        };
        vals.push(v);
    }
    let Some(rgb) = crate::forms::pdf_color_array_to_rgb(&vals) else {
        return Ok(None);
    };
    Ok(Some([
        (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]))
}

fn fdf_f32_array(doc: &FdfDoc, obj: &FdfObj, max_len: usize) -> Result<Option<Vec<f32>>, String> {
    let Some(arr) = doc.resolve(obj)?.as_array() else {
        return Ok(None);
    };
    if arr.len() > max_len {
        return Err("FDF sayı dizisi boyut sınırını aşıyor".into());
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(v) = doc.resolve(item)?.as_f32() else {
            return Err("FDF sayı dizisinde geçersiz sayı".into());
        };
        if v.abs() > MAX_COORDINATE {
            return Err("FDF koordinatı izin verilen sınırı aşıyor".into());
        }
        out.push(v);
    }
    Ok(Some(out))
}

fn parse_fdf_fields(
    doc: &FdfDoc,
    fields_arr: &[FdfObj],
    parsed_bytes: &mut usize,
) -> Result<Vec<XfdfField>, String> {
    let mut result: Vec<XfdfField> = Vec::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();

    struct Frame<'a> {
        obj: &'a FdfObj,
        depth: usize,
        prefix: Vec<String>,
        prefix_bytes: usize,
        ancestors: Vec<ObjId>,
    }

    let mut stack: Vec<Frame<'_>> = fields_arr
        .iter()
        .rev()
        .map(|obj| Frame {
            obj,
            depth: 0,
            prefix: Vec::new(),
            prefix_bytes: 0,
            ancestors: Vec::new(),
        })
        .collect();
    let mut visited_nodes: usize = 0;

    while let Some(frame) = stack.pop() {
        visited_nodes += 1;
        if visited_nodes > MAX_FDF_FIELD_TRAVERSAL_NODES {
            return Err("FDF /Fields düğüm sayısı sınırı aşıldı".into());
        }
        if frame.depth >= MAX_FIELD_DEPTH {
            return Err("FDF alan iç içelik sınırı aşıldı".into());
        }
        let mut ancestors = frame.ancestors;
        if let Some(id) = frame.obj.as_ref() {
            if ancestors.contains(&id) {
                return Err("FDF /Fields /Kids içinde döngülü referans tespit edildi".into());
            }
            ancestors.push(id);
        }
        let resolved = doc.resolve(frame.obj)?;
        let Some(dict) = resolved.as_dict() else {
            continue;
        };
        // /Parent döngüsünü de kontrol et (varsa).
        if let Some(parent_ref) = dict_get(dict, b"Parent").and_then(FdfObj::as_ref) {
            // Kendine işaret eden /Parent reddedilir.
            if frame.obj.as_ref() == Some(parent_ref) {
                return Err("FDF alanında kendine işaret eden /Parent döngüsü".into());
            }
        }

        let segment = match dict_get(dict, b"T") {
            Some(t_obj) => doc
                .resolve_text_or_stream(t_obj)?
                .ok_or("FDF alan /T geçersiz")?,
            None => String::new(),
        };

        let mut path = frame.prefix;
        let mut path_bytes = frame.prefix_bytes;
        if !segment.is_empty() {
            if path.len() >= MAX_FIELD_DEPTH {
                return Err("FDF alan iç içelik sınırı aşıldı".into());
            }
            let sep = usize::from(!path.is_empty());
            path_bytes = path_bytes.saturating_add(sep).saturating_add(segment.len());
            if path_bytes > MAX_FIELD_NAME_BYTES {
                return Err("FDF alan yolu çok uzun".into());
            }
            path.push(segment);
        }

        // /V ve /RV oku.
        let mut rich_value: Option<String> = None;
        if let Some(rv_obj) = dict_get(dict, b"RV") {
            if let Some(raw_rv) = doc.resolve_text_or_stream(rv_obj)? {
                if !raw_rv.trim().is_empty() {
                    let clean = sanitize_rich_text(&raw_rv)?;
                    rich_value = Some(clean);
                }
            }
        }

        let mut values_opt: Option<Vec<String>> = None;
        if let Some(v_obj) = dict_get(dict, b"V") {
            let v_resolved = doc.resolve(v_obj)?;
            let parsed_vals = match v_resolved {
                FdfObj::String(_) | FdfObj::Stream { .. } => {
                    doc.resolve_text_or_stream(v_resolved)?.into_iter().collect()
                }
                FdfObj::Name(name) => {
                    vec![String::from_utf8_lossy(name).into_owned()]
                }
                FdfObj::Array(items) => {
                    if items.len() > MAX_FIELD_VALUES {
                        return Err("FDF alanında çok fazla değer var".into());
                    }
                    let mut vals = Vec::with_capacity(items.len());
                    for item in items {
                        match doc.resolve(item)? {
                            FdfObj::String(_) | FdfObj::Stream { .. } => {
                                if let Some(s) = doc.resolve_text_or_stream(item)? {
                                    vals.push(s);
                                }
                            }
                            FdfObj::Name(name) => {
                                vals.push(String::from_utf8_lossy(name).into_owned());
                            }
                            _ => {}
                        }
                    }
                    vals
                }
                FdfObj::Null => Vec::new(),
                _ => Vec::new(),
            };
            values_opt = Some(parsed_vals);
        }

        if (values_opt.is_some() || rich_value.is_some()) && !path.is_empty() {
            let full_name = path.join(".");
            let mut vals = values_opt.unwrap_or_default();
            if vals.is_empty() {
                if let Some(rv) = rich_value.as_deref() {
                    let plain = rich_text_to_plain_text(rv);
                    if !plain.is_empty() {
                        vals.push(plain);
                    }
                }
            }
            if let Some(&existing_idx) = index_of.get(&full_name) {
                let existing = &mut result[existing_idx];
                if existing.values.len().saturating_add(vals.len()) > MAX_FIELD_VALUES {
                    return Err(format!("FDF alanı {full_name} için çok fazla değer"));
                }
                for v in vals {
                    charge_parsed_bytes(parsed_bytes, v.len())?;
                    existing.values.push(v);
                }
                if existing.rich_value.is_none() {
                    if let Some(rv) = rich_value {
                        charge_parsed_bytes(parsed_bytes, rv.len())?;
                        existing.rich_value = Some(rv);
                    }
                }
            } else {
                if result.len() >= MAX_ITEMS {
                    return Err("FDF'te çok fazla alan var".into());
                }
                let payload = full_name
                    .len()
                    .saturating_add(vals.iter().map(String::len).sum::<usize>())
                    .saturating_add(rich_value.as_ref().map_or(0, String::len));
                charge_parsed_bytes(parsed_bytes, payload)?;
                index_of.insert(full_name.clone(), result.len());
                result.push(XfdfField {
                    name: full_name,
                    values: vals,
                    rich_value,
                });
            }
        }

        // /Kids çocuklarını yığına ekle (ters sırada ki belge sırası korunsun).
        if let Some(kids_obj) = dict_get(dict, b"Kids") {
            if let Some(kids) = doc.resolve(kids_obj)?.as_array() {
                if kids.len() > MAX_ITEMS {
                    return Err("FDF /Kids dizisi çok fazla öğe içeriyor".into());
                }
                for kid in kids.iter().rev() {
                    stack.push(Frame {
                        obj: kid,
                        depth: frame.depth + 1,
                        prefix: path.clone(),
                        prefix_bytes: path_bytes,
                        ancestors: ancestors.clone(),
                    });
                }
            }
        }
    }

    Ok(result)
}

fn parse_fdf_annots(
    doc: &FdfDoc,
    annots_arr: &[FdfObj],
    parsed_bytes: &mut usize,
) -> Result<(Vec<XfdfAnnotation>, usize), String> {
    if annots_arr.len() > MAX_ITEMS * 2 {
        return Err("FDF'te çok fazla açıklama var".into());
    }

    // 1. Geçiş: ObjId -> /NM haritası ve hangi nesnelerin /IRT ile hedeflendiği.
    let mut obj_id_to_nm: HashMap<ObjId, String> = HashMap::new();
    let mut irt_targets: HashSet<ObjId> = HashSet::new();
    let mut existing_nms: HashSet<String> = HashSet::new();

    for entry in annots_arr {
        let resolved = doc.resolve(entry)?;
        let Some(dict) = resolved.as_dict() else {
            continue;
        };
        if let Some(nm_obj) = dict_get(dict, b"NM") {
            if let Some(nm) = doc.resolve_text_or_stream(nm_obj)? {
                if !nm.is_empty() {
                    if let Some(id) = entry.as_ref() {
                        obj_id_to_nm.insert(id, nm.clone());
                    }
                    existing_nms.insert(nm);
                }
            }
        }
        if let Some(irt_ref) = dict_get(dict, b"IRT").and_then(FdfObj::as_ref) {
            irt_targets.insert(irt_ref);
        }
    }

    // /IRT hedefi olup /NM'si olmayan açıklamalara deterministik /NM sentezle.
    for entry in annots_arr {
        if let Some(id) = entry.as_ref() {
            if irt_targets.contains(&id) && !obj_id_to_nm.contains_key(&id) {
                let mut candidate = format!("fdf-annot-{}", id.0);
                let mut suffix = 1u32;
                while existing_nms.contains(&candidate) {
                    candidate = format!("fdf-annot-{}-{suffix}", id.0);
                    suffix += 1;
                }
                existing_nms.insert(candidate.clone());
                obj_id_to_nm.insert(id, candidate);
            }
        }
    }

    // 2. Geçiş: her açıklamayı XfdfAnnotation'a dönüştür.
    let mut annotations = Vec::new();
    let mut skipped = 0usize;

    for entry in annots_arr {
        let self_id = entry.as_ref();
        let resolved = doc.resolve(entry)?;
        let Some(dict) = resolved.as_dict() else {
            skipped += 1;
            continue;
        };
        let Some(subtype_bytes) = dict_get(dict, b"Subtype")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(FdfObj::as_name)
        else {
            skipped += 1;
            continue;
        };
        let Some(kind) = AnnotKind::from_subtype(subtype_bytes) else {
            skipped += 1;
            continue;
        };

        let page_i64 = dict_get(dict, b"Page")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(FdfObj::as_i64)
            .ok_or("FDF açıklaması geçerli tam sayı /Page taşımalı")?;
        let page = u32::try_from(page_i64)
            .map_err(|_| format!("FDF sayfa numarası geçersiz: {page_i64}"))?;

        let rect_vals = dict_get(dict, b"Rect")
            .map(|o| fdf_f32_array(doc, o, 4))
            .transpose()?
            .flatten()
            .ok_or("FDF açıklaması dört sayılı /Rect taşımalı")?;
        let [a, b, c, d] = rect_vals[..] else {
            return Err("FDF /Rect dört sayı olmalı".into());
        };
        let rect = [a.min(c), b.min(d), a.max(c), b.max(d)];

        let color = dict_get(dict, b"C")
            .map(|o| fdf_color_from_array(doc, o))
            .transpose()?
            .flatten();
        let interior_color = dict_get(dict, b"IC")
            .map(|o| fdf_color_from_array(doc, o))
            .transpose()?
            .flatten();
        let opacity = dict_get(dict, b"CA")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(FdfObj::as_f32)
            .filter(|v| (0.0..=1.0).contains(v));

        let mut contents = dict_get(dict, b"Contents")
            .map(|o| doc.resolve_text_or_stream(o))
            .transpose()?
            .flatten();
        let title = dict_get(dict, b"T")
            .map(|o| doc.resolve_text_or_stream(o))
            .transpose()?
            .flatten()
            .filter(|s| !s.is_empty());
        let subject = dict_get(dict, b"Subj")
            .map(|o| doc.resolve_text_or_stream(o))
            .transpose()?
            .flatten()
            .filter(|s| !s.is_empty());
        let creation_date = dict_get(dict, b"CreationDate")
            .map(|o| doc.resolve_text_or_stream(o))
            .transpose()?
            .flatten()
            .filter(|s| !s.is_empty());
        let date = dict_get(dict, b"M")
            .map(|o| doc.resolve_text_or_stream(o))
            .transpose()?
            .flatten()
            .filter(|s| !s.is_empty());
        let default_appearance = dict_get(dict, b"DA")
            .map(|o| doc.resolve_text_or_stream(o))
            .transpose()?
            .flatten()
            .filter(|s| !s.is_empty());

        let name = self_id
            .and_then(|id| obj_id_to_nm.get(&id).cloned())
            .or_else(|| {
                dict_get(dict, b"NM")
                    .and_then(|o| doc.resolve_text_or_stream(o).ok())
                    .flatten()
                    .filter(|s| !s.is_empty())
            });

        let rich_text = match dict_get(dict, b"RC") {
            Some(rc_obj) => match doc.resolve_text_or_stream(rc_obj)? {
                Some(raw_rc) if !raw_rc.trim().is_empty() => Some(sanitize_rich_text(&raw_rc)?),
                _ => None,
            },
            None => None,
        };
        let default_style = dict_get(dict, b"DS")
            .map(|o| doc.resolve_text_or_stream(o))
            .transpose()?
            .flatten()
            .and_then(|ds| sanitize_default_style(&ds));

        if contents.as_deref().map(str::trim).unwrap_or("").is_empty() {
            if let Some(rc) = rich_text.as_deref() {
                let plain = rich_text_to_plain_text(rc);
                if !plain.is_empty() {
                    contents = Some(plain);
                }
            }
        }

        // /IRT çözümlemesi (dolaylı nesne referansı veya /NM metin dizesi).
        let in_reply_to = match dict_get(dict, b"IRT") {
            Some(FdfObj::Ref(target_id)) => {
                // Doğrudan kendine referans döngüsünü burada da tespit et (topolojik sıralama da yakalar).
                if let Some(target_nm) = obj_id_to_nm.get(target_id) {
                    Some(target_nm.clone())
                } else {
                    // /Annots dışındaki bir nesneye işaret ediyorsa onun /NM'sini okumayı dene.
                    doc.objects
                        .get(target_id)
                        .and_then(FdfObj::as_dict)
                        .and_then(|d| dict_get(d, b"NM"))
                        .and_then(|o| doc.resolve_text_or_stream(o).ok())
                        .flatten()
                        .filter(|s| !s.is_empty())
                }
            }
            Some(other) => doc
                .resolve_text_or_stream(other)?
                .filter(|s| !s.is_empty()),
            None => None,
        };
        let reply_type = dict_get(dict, b"RT")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(FdfObj::as_name)
            .and_then(ReplyType::from_pdf_name);

        let coords = match dict_get(dict, b"QuadPoints") {
            Some(qp) => {
                let vals = fdf_f32_array(doc, qp, 8 * 4096)?.unwrap_or_default();
                if vals.len() % 8 != 0 {
                    return Err("FDF /QuadPoints dörtgen başına 8 sayı olmalı".into());
                }
                vals
            }
            None => Vec::new(),
        };

        let mut ink = Vec::new();
        if let Some(ink_obj) = dict_get(dict, b"InkList") {
            if let Some(strokes) = doc.resolve(ink_obj)?.as_array() {
                if strokes.len() > crate::annotations::MAX_INK_STROKES {
                    return Err("FDF /InkList çizgi sınırı aşıldı".into());
                }
                for stroke_obj in strokes {
                    let vals = fdf_f32_array(
                        doc,
                        stroke_obj,
                        crate::annotations::MAX_INK_STROKE_POINTS * 2,
                    )?
                    .unwrap_or_default();
                    if vals.len() % 2 != 0 {
                        return Err("FDF /InkList çizgisi nokta çiftlerinden oluşmalı".into());
                    }
                    if !vals.is_empty() {
                        ink.push(vals.chunks(2).map(|p| [p[0], p[1]]).collect());
                    }
                }
            }
        }

        let vertices = match dict_get(dict, b"Vertices") {
            Some(v_obj) => {
                let vals = fdf_f32_array(
                    doc,
                    v_obj,
                    crate::annotations::MAX_POLYGON_VERTICES * 2,
                )?
                .unwrap_or_default();
                if vals.len() % 2 != 0 {
                    return Err("FDF /Vertices nokta çiftlerinden oluşmalı".into());
                }
                vals.chunks(2).map(|p| [p[0], p[1]]).collect()
            }
            None => Vec::new(),
        };

        let line = match dict_get(dict, b"L") {
            Some(l_obj) => {
                let vals = fdf_f32_array(doc, l_obj, 4)?.unwrap_or_default();
                if vals.len() == 4 {
                    Some([vals[0], vals[1], vals[2], vals[3]])
                } else {
                    return Err("FDF /L dört sayı olmalı".into());
                }
            }
            None => None,
        };

        let line_endings = dict_get(dict, b"LE")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(FdfObj::as_array)
            .filter(|arr| arr.len() == 2)
            .and_then(|arr| {
                let a = doc.resolve(&arr[0]).ok()?.as_name()?;
                let b = doc.resolve(&arr[1]).ok()?.as_name()?;
                let a = std::str::from_utf8(a).ok()?.to_string();
                let b = std::str::from_utf8(b).ok()?.to_string();
                Some([a, b])
            });

        let stamp_name = if kind == AnnotKind::Stamp {
            dict_get(dict, b"Name")
                .and_then(|o| doc.resolve(o).ok())
                .and_then(FdfObj::as_name)
                .and_then(|b| std::str::from_utf8(b).ok())
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .map(str::to_string)
        } else {
            None
        };

        let width = dict_get(dict, b"BS")
            .and_then(|o| doc.resolve(o).ok())
            .and_then(FdfObj::as_dict)
            .and_then(|bs| dict_get(bs, b"W"))
            .and_then(|o| doc.resolve(o).ok())
            .and_then(FdfObj::as_f32)
            .or_else(|| {
                dict_get(dict, b"Border")
                    .and_then(|o| doc.resolve(o).ok())
                    .and_then(FdfObj::as_array)
                    .and_then(|arr| arr.get(2))
                    .and_then(|o| doc.resolve(o).ok())
                    .and_then(FdfObj::as_f32)
            })
            .filter(|w| w.is_finite() && (0.0..=100.0).contains(w));

        if (kind == AnnotKind::Ink && ink.is_empty())
            || (kind == AnnotKind::Polygon && vertices.len() < 3)
        {
            skipped += 1;
            continue;
        }

        if annotations.len() >= MAX_ITEMS {
            return Err("FDF'te çok fazla açıklama var".into());
        }

        let annotation = XfdfAnnotation {
            kind,
            page,
            rect,
            color,
            interior_color,
            opacity,
            contents,
            rich_text,
            default_style,
            default_appearance,
            title,
            subject,
            name,
            creation_date,
            date,
            in_reply_to,
            reply_type,
            coords,
            ink,
            width,
            line,
            line_endings,
            vertices,
            stamp_name,
        };
        charge_parsed_bytes(parsed_bytes, annotation_payload_bytes(&annotation))?;
        annotations.push(annotation);
    }

    Ok((annotations, skipped))
}

/// FDF baytlarını (`%FDF-1.x`) ayrıştırır.
pub fn parse_fdf(bytes: &[u8]) -> Result<XfdfData, String> {
    if bytes.len() > MAX_XFDF_BYTES {
        return Err("FDF dosyası 16 MiB sınırını aşıyor".into());
    }
    let mut parser = FdfParser::new(bytes);
    let doc = parser.parse_document()?;

    // Kök sözlüğü bul: trailer /Root veya /FDF anahtarı taşıyan ilk nesne (ör. 1 0 obj).
    let root_obj = if let Some(root_id) = doc.trailer_root {
        doc.objects
            .get(&root_id)
            .ok_or("FDF trailer /Root nesnesi bulunamadı")?
    } else {
        doc.objects
            .values()
            .find(|obj| obj.as_dict().is_some_and(|d| dict_get(d, b"FDF").is_some()))
            .ok_or("FDF kök sözlüğü (/Root /FDF) bulunamadı")?
    };

    let root_dict = doc
        .resolve(root_obj)?
        .as_dict()
        .ok_or("FDF kök nesnesi sözlük olmalı")?;
    let fdf_obj = dict_get(root_dict, b"FDF").ok_or("FDF /FDF sözlüğü bulunamadı")?;
    let fdf_dict = doc
        .resolve(fdf_obj)?
        .as_dict()
        .ok_or("FDF /FDF değeri sözlük olmalı")?;

    // Güvenlik denetimleri: /JavaScript, gömülü dış FDF / şablon, harici URL dosya referansları.
    if dict_get(fdf_dict, b"JavaScript").is_some() {
        return Err("FDF /JavaScript güvenlik nedeniyle reddedildi".into());
    }
    if dict_get(fdf_dict, b"EmbeddedFDFs").is_some() || dict_get(fdf_dict, b"Pages").is_some() {
        return Err("FDF harici şablon/gömülü FDF referansı desteklenmiyor".into());
    }
    if let Some(f_obj) = dict_get(fdf_dict, b"F") {
        validate_safe_file_spec(&doc, f_obj, "/F")?;
    }
    if let Some(uf_obj) = dict_get(fdf_dict, b"UF") {
        validate_safe_file_spec(&doc, uf_obj, "/UF")?;
    }

    let mut parsed_bytes = 0usize;
    let fields = match dict_get(fdf_dict, b"Fields") {
        Some(f_obj) => {
            let arr = doc
                .resolve(f_obj)?
                .as_array()
                .ok_or("FDF /Fields dizi olmalı")?;
            parse_fdf_fields(&doc, arr, &mut parsed_bytes)?
        }
        None => Vec::new(),
    };

    let (annotations, skipped_annotations) = match dict_get(fdf_dict, b"Annots") {
        Some(a_obj) => {
            let arr = doc
                .resolve(a_obj)?
                .as_array()
                .ok_or("FDF /Annots dizi olmalı")?;
            parse_fdf_annots(&doc, arr, &mut parsed_bytes)?
        }
        None => (Vec::new(), 0),
    };

    if parsed_bytes > MAX_PARSED_BYTES {
        return Err("FDF ayrıştırılan veri sınırı aşıldı".into());
    }

    Ok(XfdfData {
        fields,
        annotations,
        skipped_annotations,
        format: ExchangeFormat::Fdf,
    })
}
