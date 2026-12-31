//! ISO 32000-1 §12.7.3.4 zengin metin (`/RC`, `/DS`, `/RV`, XFDF `<contents-richtext>` ve
//! `<value-richtext>`) doğrulama, temizleme ve düz metin geri dönüş çıkarıcı.
//!
//! Güvenlik kuralları:
//! - `<!DOCTYPE`, `<!ENTITY` ve işleme yönergeleri (`<?...?>`, `<?xml ...?>` dışında) reddedilir.
//! - Yalnız ISO 32000-1 §12.7.3.4 güvenli XHTML alt kümesi korunur:
//!   `body`, `p`, `span`, `b`, `i`, `br`, `sup`, `sub`, `a`.
//! - `<script>`, `<style>`, `<iframe>`, `<object>`, `<embed>`, `<svg>`, `<math>`, `<form>` vb.
//!   tehlikeli alt ağaçlar içindeki metinle birlikte tamamen atılır.
//! - Tüm `on*` olay öznitelikleri ve `javascript:`/`data:`/`vbscript:`/`file:` URI'leri atılır.
//! - CSS `style` ve `/DS` (default style) değerleri güvenli özellik beyaz listesiyle süzülür.
//! - Derinlik, düğüm sayısı ve toplam karakter boyutu sıkı sınırlarla korunur.

use quick_xml::events::{BytesStart, Event};
use quick_xml::XmlVersion;

/// Zengin metin XML girdisi / çıktısı karakter sınırı.
pub(crate) const MAX_RICH_TEXT_CHARS: usize = super::MAX_TEXT_CHARS;
/// Zengin metin XML iç içelik derinlik sınırı.
const MAX_RICH_TEXT_DEPTH: usize = 32;
/// Zengin metin içindeki en fazla XML öğe sayısı.
const MAX_RICH_TEXT_NODES: usize = 4_096;
/// `/DS` (default style) en fazla karakter sayısı.
pub(crate) const MAX_DEFAULT_STYLE_CHARS: usize = 2_048;

const XHTML_NS: &str = "http://www.w3.org/1999/xhtml";
const XFA_NS: &str = "http://www.xfa.org/schema/xfa-data/1.0/";

/// İçeriğiyle birlikte tamamen düşürülecek tehlikeli/aktif öğeler.
const DROP_SUBTREE_TAGS: &[&str] = &[
    "script", "style", "iframe", "object", "embed", "applet", "svg", "math", "noscript",
    "template", "head", "title", "meta", "link", "form", "input", "button", "textarea", "select",
    "base", "frame", "frameset",
];

/// ISO 32000-1 §12.7.3.4 izin verilen güvenli XHTML öğeleri.
const ALLOWED_TAGS: &[&str] = &["body", "p", "span", "b", "i", "br", "sup", "sub", "a"];

/// ISO 32000-1 Tablo 225 güvenli CSS stil özellikleri.
const ALLOWED_CSS_PROPERTIES: &[&str] = &[
    "text-align",
    "vertical-align",
    "font-size",
    "font-style",
    "font-weight",
    "font-family",
    "font",
    "color",
    "text-decoration",
    "line-height",
    "margin",
    "margin-top",
    "margin-bottom",
    "margin-left",
    "margin-right",
    "text-indent",
    "letter-spacing",
    "font-stretch",
];

fn xml_escape(text: &str) -> String {
    quick_xml::escape::escape(text).into_owned()
}

fn contains_forbidden_xml_decl(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("<!doctype") || lower.contains("<!entity")
}

/// CSS `style` veya `/DS` dizesini güvenli özellik beyaz listesiyle süzüp kanonikleştirir.
pub(crate) fn sanitize_css_declarations(raw: &str, max_chars: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max_chars {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return None;
    }
    let mut kept = Vec::new();
    for decl in trimmed.split(';') {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        let Some((prop_raw, val_raw)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop_raw.trim().to_ascii_lowercase();
        if !ALLOWED_CSS_PROPERTIES.contains(&prop.as_str()) {
            continue;
        }
        let val = val_raw.trim();
        if val.is_empty() || val.len() > 256 {
            continue;
        }
        let val_lower = val.to_ascii_lowercase();
        if val_lower.contains("url(")
            || val_lower.contains("expression(")
            || val_lower.contains("@import")
            || val_lower.contains("javascript:")
            || val_lower.contains("vbscript:")
            || val_lower.contains("behavior:")
            || val_lower.contains("-moz-binding")
            || val_lower.contains("/*")
            || val_lower.contains("*/")
            || val.contains('\\')
            || val.contains('<')
            || val.contains('>')
            || val.contains('{')
            || val.contains('}')
        {
            continue;
        }
        if !val.chars().all(|c| {
            c.is_alphanumeric()
                || matches!(
                    c,
                    ' ' | '#' | ',' | '.' | '%' | '-' | '_' | '\'' | '"' | '(' | ')' | '+'
                )
        }) {
            continue;
        }
        kept.push(format!("{prop}: {val}"));
    }
    if kept.is_empty() {
        None
    } else {
        let joined = kept.join("; ");
        if joined.chars().count() > max_chars {
            None
        } else {
            Some(joined)
        }
    }
}

/// `/DS` (default style) dizesini doğrular ve temizler.
pub(crate) fn sanitize_default_style(raw: &str) -> Option<String> {
    sanitize_css_declarations(raw, MAX_DEFAULT_STYLE_CHARS)
}

fn sanitize_href(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2_048 {
        return None;
    }
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    // Şema önündeki görünmez boşluk/kontrol hilelerine karşı temizlenmiş küçük harfli karşılaştırma.
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn sanitize_simple_attr(raw: &str, max_len: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max_len {
        return None;
    }
    if trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

fn sanitize_attributes(tag: &str, start: &BytesStart<'_>) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut has_xhtml_ns = false;
    for attr in start.attributes() {
        let attr = attr.map_err(|error| format!("Zengin metin özniteliği okunamadı: {error}"))?;
        let key_bytes = attr.key.as_ref();
        let Ok(key_str) = std::str::from_utf8(key_bytes) else {
            continue;
        };
        let key_lower = key_str.to_ascii_lowercase();
        // Olay işleyicileri kesinlikle yasaktır.
        if key_lower.starts_with("on") {
            continue;
        }
        let value = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|error| format!("Zengin metin özniteliği çözülemedi: {error}"))?
            .into_owned();

        match (tag, key_lower.as_str()) {
            ("body", "xmlns") => {
                if value.trim() == XHTML_NS {
                    has_xhtml_ns = true;
                    out.push(("xmlns".to_string(), XHTML_NS.to_string()));
                }
            }
            ("body", "xmlns:xfa") => {
                if value.trim() == XFA_NS {
                    out.push(("xmlns:xfa".to_string(), XFA_NS.to_string()));
                }
            }
            ("body", "xfa:apiversion") => {
                if let Some(v) = sanitize_simple_attr(&value, 64) {
                    out.push(("xfa:APIVersion".to_string(), v));
                }
            }
            ("body", "xfa:spec") => {
                if let Some(v) = sanitize_simple_attr(&value, 32) {
                    out.push(("xfa:spec".to_string(), v));
                }
            }
            (_, "style") => {
                if let Some(css) = sanitize_css_declarations(&value, MAX_DEFAULT_STYLE_CHARS) {
                    out.push(("style".to_string(), css));
                }
            }
            ("body" | "p" | "span" | "b" | "i" | "sup" | "sub", "dir") => {
                let d = value.trim().to_ascii_lowercase();
                if d == "ltr" || d == "rtl" {
                    out.push(("dir".to_string(), d));
                }
            }
            ("body" | "p" | "span" | "b" | "i" | "sup" | "sub", "lang" | "xml:lang") => {
                if let Some(v) = sanitize_simple_attr(&value, 32) {
                    if v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                        out.push((key_lower, v));
                    }
                }
            }
            ("a", "href") => {
                if let Some(href) = sanitize_href(&value) {
                    out.push(("href".to_string(), href));
                }
            }
            ("a", "title") => {
                if let Some(title) = sanitize_simple_attr(&value, 256) {
                    out.push(("title".to_string(), title));
                }
            }
            _ => {}
        }
    }
    if tag == "body" && !has_xhtml_ns {
        out.insert(0, ("xmlns".to_string(), XHTML_NS.to_string()));
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum FrameKind {
    /// Çıktıya yazılan güvenli öğe.
    Emit(&'static str),
    /// Etiketi soyulup yalnız güvenli çocukları korunan öğe (ör. `div`, `strong`).
    Unwrap,
    /// İçeriğiyle birlikte tamamen düşürülen tehlikeli alt ağaç (ör. `script`).
    DropSubtree,
}

fn classify_tag(name: &str) -> FrameKind {
    if DROP_SUBTREE_TAGS.contains(&name) {
        return FrameKind::DropSubtree;
    }
    if let Some(&allowed) = ALLOWED_TAGS.iter().find(|&&t| t == name) {
        return FrameKind::Emit(allowed);
    }
    FrameKind::Unwrap
}

/// Zengin metin XML parçasını doğrular ve ISO 32000-1 §12.7.3.4 güvenli XHTML alt kümesine
/// temizler. Çıktı daima iyi biçimli `<body xmlns="http://www.w3.org/1999/xhtml">...</body>`
/// köklü XML'dir.
///
/// `<!DOCTYPE`, `<!ENTITY`, aşırı derinlik, aşırı düğüm sayısı, aşırı boyut veya bozuk XML
/// durumunda `Err` döndürür.
pub(crate) fn sanitize_rich_text(raw: &str) -> Result<String, String> {
    if raw.chars().count() > MAX_RICH_TEXT_CHARS {
        return Err("Zengin metin boyutu sınırı aşıyor".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Zengin metin boş".into());
    }
    if contains_forbidden_xml_decl(trimmed) {
        return Err("Zengin metin içinde DOCTYPE/ENTITY yasaktır".into());
    }

    // Fragment (ör. `<p>a</p><p>b</p>` veya düz metin) gelebileceği için geçici bir kök sarmalayıcı
    // ile ayrıştırıp ardından tek `<body>` köküne indirgiyoruz.
    let without_xml_decl = strip_xml_declaration(trimmed);
    let wrapped = format!("<__ag_rt_root__>{without_xml_decl}</__ag_rt_root__>");

    let mut reader = quick_xml::Reader::from_str(&wrapped);
    reader.config_mut().trim_text(false);

    let mut stack: Vec<FrameKind> = Vec::new();
    let mut drop_depth: usize = 0;
    let mut node_count: usize = 0;
    let mut out = String::new();
    let mut body_attrs: Option<Vec<(String, String)>> = None;

    loop {
        let event = reader
            .read_event()
            .map_err(|error| format!("Zengin metin XML ayrıştırılamadı: {error}"))?;
        match event {
            Event::DocType(_) => {
                return Err("Zengin metin içinde DOCTYPE/ENTITY yasaktır".into());
            }
            Event::PI(_) => {
                return Err("Zengin metin içinde XML işleme yönergesi yasaktır".into());
            }
            Event::Start(start) => {
                let local_bytes = start.local_name();
                let local = std::str::from_utf8(local_bytes.as_ref())
                    .map_err(|_| "Zengin metin etiket adı geçersiz UTF-8")?
                    .to_ascii_lowercase();
                if local == "__ag_rt_root__" && stack.is_empty() {
                    stack.push(FrameKind::Unwrap);
                    continue;
                }
                if stack.len() > MAX_RICH_TEXT_DEPTH {
                    return Err("Zengin metin XML derinlik sınırı aşıldı".into());
                }
                node_count += 1;
                if node_count > MAX_RICH_TEXT_NODES {
                    return Err("Zengin metin öğe sayısı sınırı aşıldı".into());
                }
                if drop_depth > 0 {
                    drop_depth += 1;
                    stack.push(FrameKind::DropSubtree);
                    continue;
                }
                let kind = classify_tag(&local);
                match kind {
                    FrameKind::DropSubtree => {
                        drop_depth = 1;
                        stack.push(FrameKind::DropSubtree);
                    }
                    FrameKind::Unwrap => {
                        stack.push(FrameKind::Unwrap);
                    }
                    FrameKind::Emit("body") => {
                        // İlk üst düzey <body> özniteliklerini sakla; tüm <body> etiketlerini
                        // soyup en sonda tek kök <body ...>...</body> olarak sarmala.
                        if body_attrs.is_none() && stack.len() == 1 {
                            body_attrs = Some(sanitize_attributes("body", &start)?);
                        }
                        stack.push(FrameKind::Unwrap);
                    }
                    FrameKind::Emit(tag) => {
                        let attrs = sanitize_attributes(tag, &start)?;
                        if tag == "br" {
                            write_void_tag(&mut out, tag, &attrs);
                            stack.push(FrameKind::Unwrap);
                        } else {
                            write_open_tag(&mut out, tag, &attrs);
                            stack.push(FrameKind::Emit(tag));
                        }
                    }
                }
            }
            Event::Empty(start) => {
                let local_bytes = start.local_name();
                let local = std::str::from_utf8(local_bytes.as_ref())
                    .map_err(|_| "Zengin metin etiket adı geçersiz UTF-8")?
                    .to_ascii_lowercase();
                if stack.len() > MAX_RICH_TEXT_DEPTH {
                    return Err("Zengin metin XML derinlik sınırı aşıldı".into());
                }
                node_count += 1;
                if node_count > MAX_RICH_TEXT_NODES {
                    return Err("Zengin metin öğe sayısı sınırı aşıldı".into());
                }
                if drop_depth > 0 {
                    continue;
                }
                if let FrameKind::Emit(tag) = classify_tag(&local) {
                    if tag == "body" {
                        if body_attrs.is_none() && stack.len() == 1 {
                            body_attrs = Some(sanitize_attributes("body", &start)?);
                        }
                    } else {
                        let attrs = sanitize_attributes(tag, &start)?;
                        write_void_tag(&mut out, tag, &attrs);
                    }
                }
            }
            Event::End(_) => {
                let Some(frame) = stack.pop() else {
                    return Err("Zengin metin XML etiketleri dengesiz".into());
                };
                match frame {
                    FrameKind::DropSubtree => {
                        drop_depth = drop_depth.saturating_sub(1);
                    }
                    FrameKind::Emit(tag) => {
                        out.push_str("</");
                        out.push_str(tag);
                        out.push('>');
                    }
                    FrameKind::Unwrap => {}
                }
            }
            Event::Text(text) => {
                if drop_depth > 0 {
                    continue;
                }
                let decoded = text
                    .xml_content(XmlVersion::Implicit1_0)
                    .map_err(|error| format!("Zengin metin çözülemedi: {error}"))?;
                if !decoded.is_empty() {
                    out.push_str(&xml_escape(&decoded));
                }
            }
            Event::GeneralRef(reference) => {
                if drop_depth > 0 {
                    continue;
                }
                let name = reference
                    .decode()
                    .map_err(|error| format!("Zengin metin varlığı çözülemedi: {error}"))?;
                let entity = format!("&{name};");
                let resolved = quick_xml::escape::unescape(&entity)
                    .map_err(|error| format!("Zengin metin varlığı çözülemedi: {error}"))?;
                out.push_str(&xml_escape(&resolved));
            }
            Event::CData(cdata) => {
                if drop_depth > 0 {
                    continue;
                }
                let text = String::from_utf8_lossy(&cdata);
                if !text.is_empty() {
                    out.push_str(&xml_escape(&text));
                }
            }
            Event::Comment(_) | Event::Decl(_) => {}
            Event::Eof => break,
        }
        if out.len() > MAX_RICH_TEXT_CHARS * 4 {
            return Err("Temizlenmiş zengin metin boyut sınırını aşıyor".into());
        }
    }

    let root_attrs =
        body_attrs.unwrap_or_else(|| vec![("xmlns".to_string(), XHTML_NS.to_string())]);
    let mut final_xml = String::with_capacity(out.len() + 64);
    write_open_tag(&mut final_xml, "body", &root_attrs);
    final_xml.push_str(&out);
    final_xml.push_str("</body>");

    if final_xml.chars().count() > MAX_RICH_TEXT_CHARS {
        return Err("Temizlenmiş zengin metin karakter sınırını aşıyor".into());
    }
    Ok(final_xml)
}

fn strip_xml_declaration(input: &str) -> &str {
    if let Some(rest) = input.strip_prefix("<?xml") {
        if rest.as_bytes().first().is_some_and(u8::is_ascii_whitespace) {
            if let Some(end) = rest.find("?>") {
                return rest[end + 2..].trim_start();
            }
        }
    }
    input
}

fn write_open_tag(out: &mut String, tag: &str, attrs: &[(String, String)]) {
    out.push('<');
    out.push_str(tag);
    for (k, v) in attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&xml_escape(v));
        out.push('"');
    }
    out.push('>');
}

fn write_void_tag(out: &mut String, tag: &str, attrs: &[(String, String)]) {
    out.push('<');
    out.push_str(tag);
    for (k, v) in attrs {
        out.push(' ');
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&xml_escape(v));
        out.push('"');
    }
    out.push_str("/>");
}

/// Temizlenmiş zengin metin XHTML'inden düz metin (`/Contents` geri dönüşü) türetir.
pub(crate) fn rich_text_to_plain_text(sanitized_xhtml: &str) -> String {
    let mut reader = quick_xml::Reader::from_str(sanitized_xhtml);
    reader.config_mut().trim_text(false);
    let mut out = String::new();
    let mut in_paragraph = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                if start.local_name().as_ref().eq_ignore_ascii_case(b"p") {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    in_paragraph = true;
                } else if start.local_name().as_ref().eq_ignore_ascii_case(b"br") {
                    out.push('\n');
                }
            }
            Ok(Event::Empty(start)) => {
                if start.local_name().as_ref().eq_ignore_ascii_case(b"br") {
                    out.push('\n');
                }
            }
            Ok(Event::End(end)) => {
                if end.local_name().as_ref().eq_ignore_ascii_case(b"p") && in_paragraph {
                    in_paragraph = false;
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            Ok(Event::Text(text)) => {
                if let Ok(decoded) = text.xml_content(XmlVersion::Implicit1_0) {
                    out.push_str(&decoded);
                }
            }
            Ok(Event::GeneralRef(reference)) => {
                if let Ok(name) = reference.decode() {
                    let entity = format!("&{name};");
                    if let Ok(resolved) = quick_xml::escape::unescape(&entity) {
                        out.push_str(&resolved);
                    }
                }
            }
            Ok(Event::CData(cdata)) => {
                out.push_str(&String::from_utf8_lossy(&cdata));
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    out.trim_matches('\n').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_safe_iso_xhtml_subset_and_strips_xss() {
        let dirty = concat!(
            r#"<body xmlns="http://www.w3.org/1999/xhtml" onload="alert(1)">"#,
            r#"<p style="color: #FF0000; background: url(javascript:alert(1)); font-weight: bold" onclick="evil()">"#,
            r#"Merhaba <b>kalın</b> <i>italik</i> <span style="font-size: 14pt">çğış</span><br/>"#,
            r#"<script>alert("xss")</script>"#,
            r#"<a href="javascript:alert(1)" title="bad">bad-link</a> "#,
            r#"<a href="https://example.com/doc" onclick="x()">good-link</a>"#,
            r#"<sup>2</sup><sub>i</sub>"#,
            r#"</p></body>"#,
        );
        let clean = sanitize_rich_text(dirty).unwrap();
        assert!(!clean.contains("onload"), "{clean}");
        assert!(!clean.contains("onclick"), "{clean}");
        assert!(!clean.contains("<script"), "{clean}");
        assert!(!clean.contains("alert"), "{clean}");
        assert!(!clean.contains("javascript:"), "{clean}");
        assert!(!clean.contains("url("), "{clean}");
        assert!(
            clean.contains("color: #FF0000; font-weight: bold"),
            "{clean}"
        );
        assert!(clean.contains("<b>kalın</b>"), "{clean}");
        assert!(clean.contains("<i>italik</i>"), "{clean}");
        assert!(clean.contains("<br/>"), "{clean}");
        assert!(
            clean.contains("href=\"https://example.com/doc\""),
            "{clean}"
        );
        assert!(clean.contains("<a>bad-link</a>") || clean.contains("title=\"bad\">bad-link</a>"));

        let plain = rich_text_to_plain_text(&clean);
        assert!(plain.contains("Merhaba kalın italik çğış\n"), "{plain}");
        assert!(plain.contains("good-link"), "{plain}");
        assert!(!plain.contains("alert"), "{plain}");
    }

    #[test]
    fn rejects_doctype_and_entity_and_excessive_depth() {
        assert!(
            sanitize_rich_text("<!DOCTYPE body [<!ENTITY a \"x\">]><body>&a;</body>")
                .unwrap_err()
                .contains("DOCTYPE")
        );
        assert!(sanitize_rich_text(
            "<?xml-stylesheet type=\"text/xsl\" href=\"evil\"?><body>hi</body>"
        )
        .is_err());
        let mut deep = String::new();
        for _ in 0..40 {
            deep.push_str("<span>");
        }
        deep.push('x');
        for _ in 0..40 {
            deep.push_str("</span>");
        }
        assert!(sanitize_rich_text(&deep).unwrap_err().contains("derinlik"));
    }

    #[test]
    fn sanitizes_default_style() {
        assert_eq!(
            sanitize_default_style(
                "font: Helvetica 12pt; color: #112233; text-align: left; behavior: url(x.htc)"
            ),
            Some("font: Helvetica 12pt; color: #112233; text-align: left".to_string())
        );
        assert_eq!(
            sanitize_default_style("background: expression(alert(1))"),
            None
        );
    }

    #[test]
    fn always_emits_single_well_formed_body_root_even_with_trailing_or_multiple_bodies() {
        for raw in [
            "<body dir=\"ltr\"><p>a</p></body><p>b</p>",
            "<body><p>a</p></body>trailing text",
            "leading<body><p>a</p></body>trailing",
            "<body><p>first</p></body><body><p>second</p></body>",
        ] {
            let clean = sanitize_rich_text(raw).unwrap();
            assert!(
                clean.starts_with("<body ") && clean.ends_with("</body>"),
                "must have single <body> root: {clean}"
            );
            // Verify well-formed single-root XML via quick-xml event depth tracking.
            let mut reader = quick_xml::Reader::from_str(&clean);
            let mut depth = 0usize;
            let mut root_count = 0usize;
            loop {
                match reader.read_event().unwrap() {
                    Event::Start(_) => {
                        if depth == 0 {
                            root_count += 1;
                        }
                        depth += 1;
                    }
                    Event::Empty(_) => {
                        if depth == 0 {
                            root_count += 1;
                        }
                    }
                    Event::End(_) => depth -= 1,
                    Event::Eof => break,
                    _ => {}
                }
            }
            assert_eq!(depth, 0, "unbalanced XML: {clean}");
            assert_eq!(root_count, 1, "expected exactly 1 root element: {clean}");
        }
        let trailing = sanitize_rich_text("<body dir=\"ltr\"><p>a</p></body><p>b</p>").unwrap();
        assert_eq!(
            trailing,
            "<body xmlns=\"http://www.w3.org/1999/xhtml\" dir=\"ltr\"><p>a</p><p>b</p></body>"
        );
    }
}
