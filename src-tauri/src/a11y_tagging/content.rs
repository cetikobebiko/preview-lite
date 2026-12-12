//! Sayfa içerik akışında işaretli içerik (marked content) ekleme.
//!
//! PDFium'un `FPDFPageObj_AddMark` + `FPDFPage_GenerateContent` yolu işaretlenen nesneleri
//! kendi nesne modelinden yeniden üretir ve bu kayıplıdır (Prompt 13 Gate 0: satır içi görseller
//! düşer, dolgu rengi metne sızar). Bu modül bunun yerine çözülmüş içerik akışını belirteçlere
//! ayırır ve yalnız `BDC`/`BMC` … `EMC` operatörlerini, boyanan her birimin (PDFium'un bir sayfa
//! nesnesi) özgün baytlarının önüne ve arkasına ekler. Özgün operatör baytları hiç değişmez.
//!
//! Ayrıştırıcı grafik durumunu yorumlamaz, render etmez: yalnız operatörlerin bayt aralıklarını
//! ve hangi operatörün PDFium'da hangi tür nesne ürettiğini bilir. Eşleme her sayfada PDFium'un
//! nesne türleri dizisiyle karşılaştırılır ve uymazsa işlem reddedilir; yazımdan sonra PDFium
//! yeni MCID'leri geri okur (bkz. `verify`). Ayrıştırıcı sınırlıdır ve belirsizlikte hata verir.

/// Bir sayfanın çözülmüş içerik akışlarının toplam boyutu için üst sınır.
pub(crate) const MAX_CONTENT_BYTES: usize = 64 << 20;
/// Bir sayfada etiketlenecek en fazla birim (PDFium sayfa nesnesi).
pub(crate) const MAX_UNITS_PER_PAGE: usize = 20_000;
/// Bir sayfada okunacak en fazla operatör.
const MAX_OPERATORS: usize = 4_000_000;
/// İç içe işaretli içerik için üst sınır.
const MAX_MARK_DEPTH: usize = 256;

/// PDFium'un bir sayfa nesnesi türü (`FPDF_PAGEOBJ_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnitKind {
    Text,
    Path,
    Image,
    Shading,
    Form,
}

/// `Do` operatörünün çizdiği XObject türü.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum XObjectKind {
    Image,
    Form,
    /// PostScript ya da bilinmeyen alt tür: PDFium nesne üretmez.
    Other,
}

/// Boyanan bir birim: PDFium'un bir sayfa nesnesine karşılık gelen operatör aralığı.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContentUnit {
    pub(crate) kind: UnitKind,
    /// İlk operandın (ya da operatörün) ilk baytı.
    pub(crate) start: usize,
    /// Son operatörün bittiği yer.
    pub(crate) end: usize,
    /// Birim zaten bir `/Artifact` işaretli içerik dizisinin içinde.
    pub(crate) in_artifact: bool,
}

/// Bir sayfa içeriğinin taranması.
#[derive(Debug, Default)]
pub(crate) struct ContentScan {
    pub(crate) units: Vec<ContentUnit>,
    /// İçerikte `/MCID` taşıyan satır içi bir işaret var (belge kısmen etiketli).
    pub(crate) has_inline_mcid: bool,
    /// `/Tag /Ad BDC` biçimindeki işaretlerin özellik adları (kaynaklardaki `/Properties`).
    pub(crate) property_names: Vec<Vec<u8>>,
}

#[derive(Debug)]
struct Operator {
    name: Vec<u8>,
    /// İlk operandın başlangıcı (operand yoksa operatörün kendisi).
    start: usize,
    end: usize,
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\r' | b'\t' | b'\x0c' | 0)
}

fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn is_regular(byte: u8) -> bool {
    !is_whitespace(byte) && !is_delimiter(byte)
}

/// İçeriği operatörlere ayırır. Belirsizlikte (kapanmayan dizi, `ID`'siz `BI`) hata verir.
fn operators(content: &[u8]) -> Result<Vec<Operator>, String> {
    let mut operators = Vec::new();
    let mut index = 0;
    let mut operand_start: Option<usize> = None;
    while index < content.len() {
        let byte = content[index];
        if is_whitespace(byte) {
            index += 1;
            continue;
        }
        if byte == b'%' {
            while index < content.len() && content[index] != b'\n' && content[index] != b'\r' {
                index += 1;
            }
            continue;
        }
        let token = index;
        match byte {
            b'(' => {
                let mut depth = 0usize;
                loop {
                    let Some(&current) = content.get(index) else {
                        return Err("içerik akışında kapanmayan metin dizisi".to_string());
                    };
                    match current {
                        b'\\' => index += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                index += 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
            }
            b'<' if content.get(index + 1) == Some(&b'<') => index += 2,
            b'>' if content.get(index + 1) == Some(&b'>') => index += 2,
            b'<' => {
                while index < content.len() && content[index] != b'>' {
                    index += 1;
                }
                if index >= content.len() {
                    return Err("içerik akışında kapanmayan onaltılık dizi".to_string());
                }
                index += 1;
            }
            b')' | b'>' => return Err("içerik akışında beklenmeyen ayraç".to_string()),
            b'[' | b']' | b'{' | b'}' => index += 1,
            b'/' => {
                index += 1;
                while index < content.len() && is_regular(content[index]) {
                    index += 1;
                }
            }
            _ => {
                while index < content.len() && is_regular(content[index]) {
                    index += 1;
                }
                let word = &content[token..index];
                let operand = word
                    .iter()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+'))
                    || matches!(word, b"true" | b"false" | b"null");
                if !operand {
                    if operators.len() >= MAX_OPERATORS {
                        return Err("sayfada çok fazla içerik operatörü var".to_string());
                    }
                    let start = operand_start.take().unwrap_or(token);
                    if word == b"BI" {
                        let end = inline_image_end(content, index)?;
                        operators.push(Operator {
                            name: b"BI".to_vec(),
                            start,
                            end,
                        });
                        index = end;
                    } else {
                        operators.push(Operator {
                            name: word.to_vec(),
                            start,
                            end: index,
                        });
                    }
                    continue;
                }
            }
        }
        if operand_start.is_none() {
            operand_start = Some(token);
        }
    }
    Ok(operators)
}

/// `BI` sözlüğünden sonra `ID`, tek boşluk, veri ve boşlukla çevrili `EI`.
fn inline_image_end(content: &[u8], from: usize) -> Result<usize, String> {
    let mut index = from;
    // Sözlük belirteçleri: adlar, sayılar, diziler; ilk çıplak `ID` sözcüğüne kadar.
    loop {
        while index < content.len() && is_whitespace(content[index]) {
            index += 1;
        }
        let Some(&byte) = content.get(index) else {
            return Err("satır içi görselde ID yok".to_string());
        };
        if byte == b'/' {
            index += 1;
            while index < content.len() && is_regular(content[index]) {
                index += 1;
            }
            continue;
        }
        if !is_regular(byte) {
            index += 1;
            continue;
        }
        let token = index;
        while index < content.len() && is_regular(content[index]) {
            index += 1;
        }
        if &content[token..index] == b"ID" {
            break;
        }
    }
    // `ID`'den sonra tek bir boşluk, sonra veri.
    let data = index + 1;
    let mut cursor = data;
    while cursor + 2 <= content.len() {
        if content[cursor] == b'E'
            && content[cursor + 1] == b'I'
            && cursor > data
            && is_whitespace(content[cursor - 1])
            && content
                .get(cursor + 2)
                .is_none_or(|&next| is_whitespace(next) || is_delimiter(next))
        {
            return Ok(cursor + 2);
        }
        cursor += 1;
    }
    Err("satır içi görselin sonu (EI) bulunamadı".to_string())
}

/// `#xx` kaçışlı bir ad (eğik çizgisiz) baytları.
fn decode_name(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'#' && index + 2 < raw.len() {
            if let Ok(value) =
                u8::from_str_radix(&String::from_utf8_lossy(&raw[index + 1..index + 3]), 16)
            {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(raw[index]);
        index += 1;
    }
    out
}

/// Bir operatörün üst düzey operandlarındaki adlar (eğik çizgisiz, çözülmüş); sözlük, dizi ve
/// metin dizisi içindeki adlar alınmaz.
fn operand_names(content: &[u8], operator: &Operator) -> Vec<Vec<u8>> {
    let operands = &content[operator.start..operator.end - operator.name.len()];
    let mut names = Vec::new();
    let mut depth = 0usize;
    let mut index = 0;
    while index < operands.len() {
        match operands[index] {
            b'(' => {
                let mut nesting = 0usize;
                while index < operands.len() {
                    match operands[index] {
                        b'\\' => index += 1,
                        b'(' => nesting += 1,
                        b')' => {
                            nesting = nesting.saturating_sub(1);
                            if nesting == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    index += 1;
                }
                index += 1;
            }
            b'<' if operands.get(index + 1) == Some(&b'<') => {
                depth += 1;
                index += 2;
            }
            b'>' if operands.get(index + 1) == Some(&b'>') => {
                depth = depth.saturating_sub(1);
                index += 2;
            }
            b'<' => {
                while index < operands.len() && operands[index] != b'>' {
                    index += 1;
                }
                index += 1;
            }
            b'[' => {
                depth += 1;
                index += 1;
            }
            b']' => {
                depth = depth.saturating_sub(1);
                index += 1;
            }
            b'/' => {
                let start = index + 1;
                index = start;
                while index < operands.len() && is_regular(operands[index]) {
                    index += 1;
                }
                if depth == 0 {
                    names.push(decode_name(&operands[start..index]));
                }
            }
            _ => index += 1,
        }
    }
    names
}

/// İçeriği tarar: boyanan birimler ve mevcut işaretler. `xobject` bir `Do` adının türünü verir.
pub(crate) fn scan(
    content: &[u8],
    xobject: &dyn Fn(&[u8]) -> XObjectKind,
) -> Result<ContentScan, String> {
    let operators = operators(content)?;
    let mut scan = ContentScan::default();
    let mut path_start: Option<usize> = None;
    let mut marks: Vec<bool> = Vec::new();
    for operator in &operators {
        let in_artifact = marks.iter().any(|artifact| *artifact);
        let unit = match operator.name.as_slice() {
            b"BMC" | b"BDC" => {
                if marks.len() >= MAX_MARK_DEPTH {
                    return Err("işaretli içerik çok derin".to_string());
                }
                let names = operand_names(content, operator);
                let artifact = names.first().is_some_and(|tag| tag == b"Artifact");
                if operator.name == b"BDC" {
                    let operands = &content[operator.start..operator.end];
                    if operands.windows(5).any(|window| window == b"/MCID") {
                        scan.has_inline_mcid = true;
                    }
                    if let Some(property) = names.get(1) {
                        scan.property_names.push(property.clone());
                    }
                }
                marks.push(artifact);
                None
            }
            b"EMC" => {
                if marks.pop().is_none() {
                    return Err("içerik akışında eşi olmayan EMC".to_string());
                }
                None
            }
            b"m" | b"l" | b"c" | b"v" | b"y" | b"h" | b"re" => {
                if path_start.is_none() {
                    path_start = Some(operator.start);
                }
                None
            }
            b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" => {
                Some((UnitKind::Path, path_start.take().unwrap_or(operator.start)))
            }
            b"n" => {
                path_start = None;
                None
            }
            b"Tj" | b"TJ" | b"'" | b"\"" => Some((UnitKind::Text, operator.start)),
            b"BI" => Some((UnitKind::Image, operator.start)),
            b"sh" => Some((UnitKind::Shading, operator.start)),
            b"Do" => match operand_names(content, operator)
                .first()
                .map_or(XObjectKind::Other, |name| xobject(name))
            {
                XObjectKind::Image => Some((UnitKind::Image, operator.start)),
                XObjectKind::Form => Some((UnitKind::Form, operator.start)),
                XObjectKind::Other => None,
            },
            _ => None,
        };
        if let Some((kind, start)) = unit {
            if scan.units.len() >= MAX_UNITS_PER_PAGE {
                return Err(format!(
                    "sayfada {MAX_UNITS_PER_PAGE} nesne sınırından fazla nesne var"
                ));
            }
            scan.units.push(ContentUnit {
                kind,
                start,
                end: operator.end,
                in_artifact,
            });
        }
    }
    Ok(scan)
}

/// Bir birimin etrafına eklenecek işaret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Wrap {
    /// Dokunma (zaten bir Artifact dizisinin içinde).
    Keep,
    Artifact,
    /// `/<tag> <</MCID n>> BDC`. `tag` sabit bir ASCII rol adıdır.
    Mcid {
        tag: &'static str,
        mcid: u32,
    },
}

/// Özgün baytları koruyarak her birimi `wraps`'teki işaretle sarar.
pub(crate) fn splice(content: &[u8], units: &[ContentUnit], wraps: &[Wrap]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + units.len() * 32);
    let mut at = 0;
    for (unit, wrap) in units.iter().zip(wraps) {
        let open = match wrap {
            Wrap::Keep => continue,
            Wrap::Artifact => "\n/Artifact BMC\n".to_string(),
            Wrap::Mcid { tag, mcid } => format!("\n/{tag} <</MCID {mcid}>> BDC\n"),
        };
        out.extend_from_slice(&content[at..unit.start]);
        out.extend_from_slice(open.as_bytes());
        out.extend_from_slice(&content[unit.start..unit.end]);
        out.extend_from_slice(b"\nEMC\n");
        at = unit.end;
    }
    out.extend_from_slice(&content[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(content: &[u8]) -> Vec<UnitKind> {
        scan(content, &|name| match name {
            b"Im1" => XObjectKind::Image,
            b"Fx1" | b"F x" => XObjectKind::Form,
            _ => XObjectKind::Other,
        })
        .unwrap()
        .units
        .iter()
        .map(|unit| unit.kind)
        .collect()
    }

    #[test]
    fn units_follow_the_operators_pdfium_turns_into_page_objects() {
        let content =
            b"q 1 0 0 1 0 0 cm BT /F1 12 Tf (a\\)b(c)) Tj [(x) -20 <4142>] TJ (y) ' 1 2 (z) \" ET \
            0 0 m 1 1 l S 0 0 5 5 re W n /Im1 Do /Fx1 Do /PS1 Do /Sh0 sh \
            BI /W 2 /H 1 /CS /G /BPC 8 ID \x00EI\x01 EI Q";
        assert_eq!(
            kinds(content),
            vec![
                UnitKind::Text,
                UnitKind::Text,
                UnitKind::Text,
                UnitKind::Text,
                UnitKind::Path,
                UnitKind::Image,
                UnitKind::Form,
                UnitKind::Shading,
                UnitKind::Image,
            ]
        );
    }

    #[test]
    fn a_path_unit_starts_at_its_first_construction_operand() {
        let content = b"1 0 0 rg 10 20 m 30 40 l h f";
        let scan = scan(content, &|_| XObjectKind::Other).unwrap();
        assert_eq!(
            &content[scan.units[0].start..scan.units[0].end],
            b"10 20 m 30 40 l h f"
        );
    }

    #[test]
    fn names_with_escapes_resolve_xobjects() {
        assert_eq!(kinds(b"/F#20x Do"), vec![UnitKind::Form]);
    }

    #[test]
    fn existing_artifacts_and_mcids_are_reported() {
        let content = b"/Artifact <</Type /Pagination>> BDC BT (h) Tj ET EMC /P <</MCID 0>> BDC BT (p) Tj ET EMC /OC /oc1 BDC BT (q) Tj ET EMC";
        let scan = scan(content, &|_| XObjectKind::Other).unwrap();
        assert_eq!(
            scan.units
                .iter()
                .map(|unit| unit.in_artifact)
                .collect::<Vec<_>>(),
            vec![true, false, false]
        );
        assert!(scan.has_inline_mcid);
        assert_eq!(scan.property_names, vec![b"oc1".to_vec()]);
    }

    #[test]
    fn malformed_content_fails_closed() {
        for content in [
            &b"BT (open Tj ET"[..],
            b"BT <414 Tj ET",
            b"EMC",
            b"BI /W 1 /H 1 ID \x00",
            b"BI /W 1",
            b") Tj",
        ] {
            assert!(
                scan(content, &|_| XObjectKind::Other).is_err(),
                "{content:?}"
            );
        }
    }

    #[test]
    fn splice_keeps_every_original_byte_in_order() {
        let content = b"q BT /F1 12 Tf(a)Tj ET 0 0 m 1 1 l S Q";
        let scan = scan(content, &|_| XObjectKind::Other).unwrap();
        let out = splice(
            content,
            &scan.units,
            &[Wrap::Mcid { tag: "P", mcid: 7 }, Wrap::Artifact],
        );
        let text = String::from_utf8(out.clone()).unwrap();
        assert!(text.contains("/P <</MCID 7>> BDC\n(a)Tj\nEMC"), "{text}");
        assert!(text.contains("/Artifact BMC\n0 0 m 1 1 l S\nEMC"), "{text}");
        // Removing what was inserted gives the original back.
        let stripped = text
            .replace("\n/P <</MCID 7>> BDC\n", "")
            .replace("\n/Artifact BMC\n", "")
            .replace("\nEMC\n", "");
        assert_eq!(stripped.as_bytes(), content);
        // Keep leaves the unit alone.
        assert_eq!(
            splice(content, &scan.units, &[Wrap::Keep, Wrap::Keep]),
            content.to_vec()
        );
    }

    #[test]
    fn spliced_content_scans_to_the_same_units() {
        let content = b"BT (a) Tj (b) Tj ET 0 0 5 5 re f /Im1 Do";
        let before = kinds(content);
        let first = scan(content, &|_| XObjectKind::Image).unwrap();
        let out = splice(
            content,
            &first.units,
            &[
                Wrap::Mcid { tag: "P", mcid: 0 },
                Wrap::Mcid { tag: "P", mcid: 1 },
                Wrap::Artifact,
                Wrap::Mcid {
                    tag: "Figure",
                    mcid: 2,
                },
            ],
        );
        assert_eq!(kinds(&out), before);
        let rescanned = scan(&out, &|_| XObjectKind::Image).unwrap();
        assert!(rescanned.has_inline_mcid);
        assert_eq!(
            rescanned
                .units
                .iter()
                .filter(|unit| unit.in_artifact)
                .count(),
            1
        );
    }

    #[test]
    fn the_unit_limit_is_enforced() {
        let content = b"BT (a) Tj ET ".repeat(MAX_UNITS_PER_PAGE + 1);
        assert!(scan(&content, &|_| XObjectKind::Other)
            .unwrap_err()
            .contains("sınırından"));
    }
}
