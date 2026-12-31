// Copyright (c) 2026 ArtCraft Team and the PdfCraft contributors.
// Licensed under the MIT License; see src-tauri/licenses/pdfcraft.txt.
//
// Ported from PdfCraft 0.14.0, crates/organize/src/xmp.rs and the `esc` helper of
// crates/organize/src/pdfx.rs (MIT OR Apache-2.0, used under MIT). Changes from the original:
// the `pdfcraft_cos` packet access (`sync_info`, `remove_properties`, `edit_packet`,
// `info_value`) is replaced by the text-only [`sync_info`]; the packet is read and written by
// `super::metadata` with lopdf. Reading values back (`get_property`, `list_items`,
// `text_value`, `unescape`) and the work-counting test hook are not ported, with their tests.

//! Keeping the catalog's XMP metadata (`/Root /Metadata`, ISO 32000-2 §14.3.2) in step with the
//! document information when the metadata dialog changes it.
//!
//! Files that carry XMP state the title and author twice, and viewers that read XMP first show
//! the packet's value, so changing only `/Info` leaves the file disagreeing with itself. Each
//! information key maps to the XMP property PDF/A pairs it with (ISO 19005-1 §6.7.3): Title →
//! `dc:title`, Author → `dc:creator`, Subject → `dc:description`, Keywords → `pdf:Keywords`,
//! Creator → `xmp:CreatorTool`, Producer → `pdf:Producer`.
//!
//! The packet is edited as text, touching only the property that changed: everything else in it
//! (other schemas, padding, unknown properties) stays byte for byte.

const DC: &str = "http://purl.org/dc/elements/1.1/";
const PDF: &str = "http://ns.adobe.com/pdf/1.3/";
const XMP: &str = "http://ns.adobe.com/xap/1.0/";

const EMPTY_PACKET: &str = concat!(
    "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n",
    "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n",
    "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n",
    "</rdf:RDF>\n",
    "</x:xmpmeta>\n",
    "<?xpacket end=\"w\"?>",
);

/// How an XMP property holds its value.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    /// A language alternative: `rdf:Alt` with an `x-default` item.
    LangAlt,
    /// An ordered array: `rdf:Seq` (the authors).
    Seq,
    /// Plain text.
    Text,
}

/// The XMP property (qualified name, namespace) that mirrors a document information key.
fn property(key: &str) -> Option<(&'static str, &'static str, Shape)> {
    Some(match key {
        "Title" => ("dc:title", DC, Shape::LangAlt),
        "Author" => ("dc:creator", DC, Shape::Seq),
        "Subject" => ("dc:description", DC, Shape::LangAlt),
        "Keywords" => ("pdf:Keywords", PDF, Shape::Text),
        "Creator" => ("xmp:CreatorTool", XMP, Shape::Text),
        "Producer" => ("pdf:Producer", PDF, Shape::Text),
        _ => return None,
    })
}

/// `xmp` after the information entry `key` became `value` (empty: removed); `None` when nothing
/// changes, `key` has no XMP counterpart, or the packet has no `rdf:RDF` to add the property to.
pub(crate) fn sync_info(xmp: &str, key: &str, value: &str) -> Option<String> {
    let (name, ns, shape) = property(key)?;
    set_property(xmp, name, ns, shape, value)
}

/// Synthesizes a minimal UTF-8 XMP packet (ISO 32000-2 §14.3.2) populated with every non-empty
/// entry that maps to an XMP property. Returns `None` when no entry yields an XMP property.
pub(crate) fn build_packet(entries: &[(&str, &str)]) -> Option<String> {
    let mut packet = EMPTY_PACKET.to_string();
    let mut populated = false;
    for &(key, value) in entries {
        if value.is_empty() {
            continue;
        }
        if let Some(next) = sync_info(&packet, key, value) {
            packet = next;
            populated = true;
        }
    }
    populated.then_some(packet)
}

/// XML text for `s`: markup characters escaped, characters XML can't hold dropped.
fn esc(s: &str) -> String {
    s.chars()
        .filter(|c| {
            (!c.is_control() || matches!(c, '\t' | '\n' | '\r'))
                && !matches!(c, '\u{FFFE}' | '\u{FFFF}')
        })
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `xmp` with the property `name` (namespace `ns`) set to `value`, or removed when `value` is
/// empty; `None` when nothing changes or the packet has no `rdf:RDF` to add the property to.
fn set_property(xmp: &str, name: &str, ns: &str, shape: Shape, value: &str) -> Option<String> {
    let element = (!value.is_empty()).then(|| match shape {
        Shape::LangAlt => format!(
            "<{name}><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></{name}>",
            esc(value)
        ),
        Shape::Seq => format!(
            "<{name}><rdf:Seq><rdf:li>{}</rdf:li></rdf:Seq></{name}>",
            esc(value)
        ),
        Shape::Text => format!("<{name}>{}</{name}>", esc(value)),
    });
    // The element form, `<dc:title>…</dc:title>` (or `<dc:title/>`): replaced where it stands, so
    // it keeps the namespace declaration of the description around it.
    if let Some((start, end)) = element_span(xmp, name) {
        let mut out = String::with_capacity(xmp.len());
        out.push_str(xmp.get(..start)?);
        out.push_str(element.as_deref().unwrap_or_default());
        out.push_str(xmp.get(end..)?);
        return Some(out);
    }
    // The attribute form, `pdf:Keywords="…"` on an `rdf:Description`: only simple text can be
    // written there; a structured value moves to an element of its own.
    if let Some((start, value_start, value_end, quote)) = attribute_span(xmp, name) {
        let mut out = String::with_capacity(xmp.len());
        if shape == Shape::Text && !value.is_empty() {
            let escaped = if quote == '"' {
                esc(value)
            } else {
                esc(value).replace('\'', "&apos;")
            };
            out.push_str(xmp.get(..value_start)?);
            out.push_str(&escaped);
            out.push_str(xmp.get(value_end..)?);
            return Some(out);
        }
        out.push_str(xmp.get(..start)?);
        out.push_str(xmp.get(value_end + 1..)?);
        return match element {
            Some(e) => insert_description(&out, name, ns, &e),
            None => Some(out),
        };
    }
    insert_description(xmp, name, ns, element.as_deref()?)
}

/// `xmp` with a new `rdf:Description` holding `element` (and declaring its namespace) as the last
/// description of the packet.
fn insert_description(xmp: &str, name: &str, ns: &str, element: &str) -> Option<String> {
    let prefix = name.split(':').next()?;
    let at = xmp.rfind("</rdf:RDF>")?;
    // Every description of a packet describes the same resource (XMP: one `rdf:about` value).
    let about = attribute_span(xmp, "rdf:about")
        .and_then(|(_, s, e, _)| xmp.get(s..e))
        .unwrap_or_default()
        .replace('"', "&quot;");
    let mut out = String::with_capacity(xmp.len() + element.len() + 128);
    out.push_str(xmp.get(..at)?);
    out.push_str(&format!("<rdf:Description rdf:about=\"{about}\" xmlns:{prefix}=\"{ns}\">{element}</rdf:Description>\n"));
    out.push_str(xmp.get(at..)?);
    Some(out)
}

/// Where the element `name` is in `xmp`, from its `<` to past its end tag (or past `/>`).
fn element_span(xmp: &str, name: &str) -> Option<(usize, usize)> {
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(i) = xmp
        .get(from..)
        .and_then(|s| s.find(&open))
        .map(|i| i + from)
    {
        let after = i + open.len();
        from = after;
        // `<dc:title` must end there: not `<dc:titles`.
        match xmp.get(after..).and_then(|s| s.chars().next()) {
            Some('>' | '/') => {}
            Some(c) if c.is_whitespace() => {}
            _ => continue,
        }
        let tag_end = after + xmp.get(after..)?.find('>')?;
        if xmp.get(..tag_end)?.ends_with('/') {
            return Some((i, tag_end + 1));
        }
        let close = format!("</{name}>");
        let end = tag_end + xmp.get(tag_end..)?.find(&close)? + close.len();
        return Some((i, end));
    }
    None
}

/// Where the attribute `name` is in `xmp`: its start (including the whitespace before it), the
/// start and end of its value, and its quote character. Only matches inside a start tag.
fn attribute_span(xmp: &str, name: &str) -> Option<(usize, usize, usize, char)> {
    let mut from = 0;
    // The last `<` and `>` before the match, found by one pass over the packet rather than by
    // searching back from every match.
    let (mut scanned, mut last_open, mut last_close) = (0, None, None);
    while let Some(i) = xmp.get(from..).and_then(|s| s.find(name)).map(|i| i + from) {
        from = i + name.len();
        let before = xmp.get(..i)?;
        let gap = xmp.get(scanned..i)?;
        if let Some(at) = gap.rfind('<') {
            last_open = Some(scanned + at);
        }
        if let Some(at) = gap.rfind('>') {
            last_close = Some(scanned + at);
        }
        scanned = i;
        // Preceded by whitespace, and inside a tag (the last `<` comes after the last `>`).
        if !before.ends_with(char::is_whitespace) || last_open < last_close || last_open.is_none() {
            continue;
        }
        let rest = xmp.get(from..)?;
        let trimmed = rest.trim_start();
        let Some(after_eq) = trimmed.strip_prefix('=') else {
            continue;
        };
        let after_eq = after_eq.trim_start();
        let Some(quote) = after_eq.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
            continue;
        };
        let value_start = xmp.len() - after_eq.len() + 1;
        let value_end = value_start + xmp.get(value_start..)?.find(quote)?;
        let start = before.trim_end().len();
        return Some((start, value_start, value_end, quote));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape of a LibreOffice export: one description per schema, element forms.
    const PACKET: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
  <rdf:Description rdf:about=\"\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\">\n   <pdf:Producer>Writer 1.0</pdf:Producer>\n  </rdf:Description>\n\
  <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n\
   <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Untitled 1</rdf:li></rdf:Alt></dc:title>\n\
   <dc:creator><rdf:Seq><rdf:li>Old Author</rdf:li></rdf:Seq></dc:creator>\n\
   <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">Old subject</rdf:li></rdf:Alt></dc:description>\n\
  </rdf:Description>\n </rdf:RDF>\n</x:xmpmeta>\n<?xpacket end=\"w\"?>";

    #[test]
    fn element_values_are_replaced_in_place() {
        let out = set_property(PACKET, "dc:title", DC, Shape::LangAlt, "Guide & <draft>").unwrap();
        assert!(out.contains("<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Guide &amp; &lt;draft&gt;</rdf:li></rdf:Alt></dc:title>\n"), "{out}");
        assert!(!out.contains("Untitled 1"));
        // Everything else is untouched.
        assert_eq!(
            out.replace("Guide &amp; &lt;draft&gt;", "Untitled 1"),
            PACKET
        );
        let out = set_property(PACKET, "dc:creator", DC, Shape::Seq, "Demo Consulting").unwrap();
        assert!(
            out.contains(
                "<dc:creator><rdf:Seq><rdf:li>Demo Consulting</rdf:li></rdf:Seq></dc:creator>"
            ),
            "{out}"
        );
    }

    #[test]
    fn an_empty_value_removes_the_property() {
        let out = set_property(PACKET, "dc:description", DC, Shape::LangAlt, "").unwrap();
        assert!(!out.contains("dc:description"), "{out}");
        assert!(out.contains("Untitled 1") && out.contains("Old Author"));
        // Nothing to remove: no change.
        assert_eq!(
            set_property(PACKET, "pdf:Keywords", PDF, Shape::Text, ""),
            None
        );
    }

    #[test]
    fn a_missing_property_gets_a_description_of_its_own() {
        let out = set_property(PACKET, "pdf:Keywords", PDF, Shape::Text, "alpha, beta").unwrap();
        let added =
            "<rdf:Description rdf:about=\"\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"><pdf:Keywords>alpha, beta</pdf:Keywords></rdf:Description>\n";
        assert!(
            out.find(added)
                .is_some_and(|at| at > out.find("<dc:creator>").unwrap()
                    && at < out.find("</rdf:RDF>").unwrap()),
            "{out}"
        );
        assert_eq!(out.replacen(added, "", 1), PACKET);
        // A packet with no rdf:RDF to add to is left alone.
        assert_eq!(
            set_property("<x:xmpmeta/>", "pdf:Keywords", PDF, Shape::Text, "alpha"),
            None
        );
    }

    #[test]
    fn attribute_values_are_rewritten_where_they_stand() {
        let packet = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"r\"><rdf:Description rdf:about='uuid:1' \
                      xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmp:CreatorTool='Old \"tool\"' dc:title=\"Odd\"/></rdf:RDF></x:xmpmeta>";
        let out =
            set_property(packet, "xmp:CreatorTool", XMP, Shape::Text, "Writer's tool").unwrap();
        assert!(
            out.contains("xmp:CreatorTool='Writer&apos;s tool'"),
            "{out}"
        );
        // A title can't be an attribute: it moves to an element, in a description for the same resource.
        let out = set_property(packet, "dc:title", DC, Shape::LangAlt, "Guide").unwrap();
        assert!(!out.contains("dc:title=\"Odd\""), "{out}");
        assert!(out.contains("<rdf:Description rdf:about=\"uuid:1\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title><rdf:Alt>"), "{out}");
        let out = set_property(packet, "xmp:CreatorTool", XMP, Shape::Text, "").unwrap();
        assert!(
            out.contains("xmlns:dc=\"http://purl.org/dc/elements/1.1/\" dc:title=\"Odd\"/>"),
            "{out}"
        );
    }

    #[test]
    fn lookalike_names_and_text_are_not_matched() {
        let packet = "<rdf:RDF xmlns:rdf=\"r\"><rdf:Description rdf:about=\"\"><dc:titles>keep</dc:titles>\
                      <dc:subject>say dc:title=\"no\"</dc:subject><dc:title/></rdf:Description></rdf:RDF>";
        let out = set_property(packet, "dc:title", DC, Shape::LangAlt, "New").unwrap();
        assert!(
            out.contains("<dc:titles>keep</dc:titles>") && out.contains("say dc:title=\"no\""),
            "{out}"
        );
        assert!(out.contains("<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">New</rdf:li></rdf:Alt></dc:title></rdf:Description>"), "{out}");
    }

    #[test]
    fn hostile_packets_do_not_panic() {
        for packet in [
            "",
            "<",
            "<dc:title",
            "<dc:title>",
            "<dc:title x='",
            " dc:title=",
            "<a dc:title=\"",
            "</rdf:RDF>",
            "é<dc:title é>",
        ] {
            for value in ["", "v"] {
                let _ = set_property(packet, "dc:title", DC, Shape::LangAlt, value);
                let _ = set_property(packet, "pdf:Keywords", PDF, Shape::Text, value);
            }
        }
    }

    #[test]
    fn build_packet_creates_well_formed_xmp_with_all_six_fields() {
        let entries = [
            ("Title", "Çeyrek & <Rapor> \"2026\""),
            ("Author", "Şule Ağaoğlu"),
            ("Subject", "İzmir > Bütçe & Planlama"),
            ("Keywords", "bütçe, ğüşıöç, <tag>"),
            ("Creator", "Antigravity Editör & Araç"),
            ("Producer", "PDF Üretici \"v2\""),
        ];
        let packet = build_packet(&entries).expect("non-empty entries must produce a packet");
        assert!(
            packet.starts_with("<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>"),
            "{packet}"
        );
        assert!(packet.ends_with("<?xpacket end=\"w\"?>"), "{packet}");
        assert!(
            packet.contains(
                "<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Çeyrek &amp; &lt;Rapor&gt; &quot;2026&quot;</rdf:li></rdf:Alt></dc:title>"
            ),
            "{packet}"
        );
        assert!(
            packet.contains(
                "<dc:creator><rdf:Seq><rdf:li>Şule Ağaoğlu</rdf:li></rdf:Seq></dc:creator>"
            ),
            "{packet}"
        );
        assert!(
            packet.contains(
                "<dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">İzmir &gt; Bütçe &amp; Planlama</rdf:li></rdf:Alt></dc:description>"
            ),
            "{packet}"
        );
        assert!(
            packet.contains("<pdf:Keywords>bütçe, ğüşıöç, &lt;tag&gt;</pdf:Keywords>"),
            "{packet}"
        );
        assert!(
            packet.contains("<xmp:CreatorTool>Antigravity Editör &amp; Araç</xmp:CreatorTool>"),
            "{packet}"
        );
        assert!(
            packet.contains("<pdf:Producer>PDF Üretici &quot;v2&quot;</pdf:Producer>"),
            "{packet}"
        );

        // Verify strict XML well-formedness and namespace bindings via quick-xml.
        let mut reader = quick_xml::reader::NsReader::from_str(&packet);
        let mut buf = Vec::new();
        let mut resolved_props = Vec::new();
        loop {
            match reader.read_resolved_event_into(&mut buf) {
                Ok((
                    quick_xml::name::ResolveResult::Bound(ns),
                    quick_xml::events::Event::Start(e),
                )) => {
                    resolved_props.push((
                        String::from_utf8_lossy(ns.as_ref()).into_owned(),
                        String::from_utf8_lossy(e.local_name().as_ref()).into_owned(),
                    ));
                }
                Ok((
                    quick_xml::name::ResolveResult::Unbound,
                    quick_xml::events::Event::Start(e),
                )) => {
                    panic!(
                        "unexpected unbound start element: {}",
                        String::from_utf8_lossy(e.name().as_ref())
                    );
                }
                Ok((_, quick_xml::events::Event::Eof)) => break,
                Ok(_) => {}
                Err(error) => panic!("synthesized XMP is not well-formed XML: {error}\n{packet}"),
            }
            buf.clear();
        }
        for (ns, local) in [
            (DC, "title"),
            (DC, "creator"),
            (DC, "description"),
            (PDF, "Keywords"),
            (XMP, "CreatorTool"),
            (PDF, "Producer"),
        ] {
            assert!(
                resolved_props.iter().any(|(n, l)| n == ns && l == local),
                "missing ({ns}, {local}) in {resolved_props:?}"
            );
        }
    }

    #[test]
    fn build_packet_returns_none_when_no_xmp_values_are_populated() {
        assert_eq!(build_packet(&[]), None);
        assert_eq!(
            build_packet(&[
                ("Title", ""),
                ("Author", ""),
                ("Subject", ""),
                ("Keywords", ""),
                ("Creator", ""),
                ("Producer", ""),
            ]),
            None
        );
        assert_eq!(build_packet(&[("UnknownKey", "value")]), None);
    }

    #[test]
    fn sync_info_updates_and_removes_creator_and_producer_on_existing_xmp() {
        let with_creator = sync_info(PACKET, "Creator", "Yeni Editör <1.0>").unwrap();
        assert!(
            with_creator.contains(
                "<rdf:Description rdf:about=\"\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\"><xmp:CreatorTool>Yeni Editör &lt;1.0&gt;</xmp:CreatorTool></rdf:Description>"
            ),
            "{with_creator}"
        );
        let with_producer = sync_info(&with_creator, "Producer", "Yeni Üretici & Co").unwrap();
        assert!(
            with_producer.contains("<pdf:Producer>Yeni Üretici &amp; Co</pdf:Producer>"),
            "{with_producer}"
        );
        assert!(!with_producer.contains("Writer 1.0"), "{with_producer}");
        // Existing properties remain intact.
        assert!(with_producer.contains("Untitled 1"), "{with_producer}");
        assert!(with_producer.contains("Old Author"), "{with_producer}");

        // Clearing both removes their elements while preserving everything else.
        let cleared = sync_info(&with_producer, "Creator", "").unwrap();
        let cleared = sync_info(&cleared, "Producer", "").unwrap();
        assert!(!cleared.contains("xmp:CreatorTool"), "{cleared}");
        assert!(!cleared.contains("pdf:Producer"), "{cleared}");
        assert!(cleared.contains("Untitled 1"), "{cleared}");
    }
}
