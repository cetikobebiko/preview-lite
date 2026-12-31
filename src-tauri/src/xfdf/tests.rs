use super::*;
use crate::signature_verification::inspect::inspect_signatures;
use crate::signature_verification::{ByteRangeStatus, CryptographicIntegrityStatus};
use lopdf::dictionary;

fn blank_annot(kind: AnnotKind, page: u32, rect: [f32; 4]) -> XfdfAnnotation {
    XfdfAnnotation {
        kind,
        page,
        rect,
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
    }
}

fn sample() -> XfdfData {
    let mut highlight = blank_annot(AnnotKind::Highlight, 0, [10.0, 20.0, 110.0, 40.0]);
    highlight.color = Some([255, 204, 0]);
    highlight.contents = Some("Önemli: \"çğış\"".into());
    highlight.title = Some("Umut".into());
    highlight.name = Some("a1".into());
    highlight.date = Some("D:20261029120000Z".into());
    highlight.coords = vec![10.0, 40.0, 110.0, 40.0, 10.0, 20.0, 110.0, 20.0];

    let mut ink = blank_annot(AnnotKind::Ink, 1, [0.0, 0.0, 50.0, 50.0]);
    ink.color = Some([0, 0, 255]);
    ink.ink = vec![
        vec![[1.0, 2.0], [3.5, 4.25]],
        vec![[10.0, 10.0], [20.0, 20.0]],
    ];
    ink.width = Some(2.0);

    XfdfData {
        fields: vec![
            XfdfField {
                name: "person.name".into(),
                values: vec!["Ada & <Lovelace>".into()],
                rich_value: None,
            },
            XfdfField {
                name: "person.age".into(),
                values: vec!["36".into()],
                rich_value: None,
            },
            XfdfField {
                name: "langs".into(),
                values: vec!["English".into(), "Japanese".into()],
                rich_value: None,
            },
        ],
        annotations: vec![highlight, ink],
        skipped_annotations: 0,
        format: ExchangeFormat::Xfdf,
    }
}

fn fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(rel)
}

fn standard_form(directory: &Path) -> PathBuf {
    let path = directory.join("form.pdf");
    crate::forms::test_support::standard_fixture(&path);
    path
}

#[test]
fn write_then_parse_round_trips() {
    let data = sample();
    let text = write(&data, "rapor.pdf");
    assert!(
        text.contains("<field name=\"person\"><field name=\"name\">"),
        "{text}"
    );
    assert!(text.contains("Ada &amp; &lt;Lovelace&gt;"));
    assert_eq!(parse(&text).unwrap(), data);
}

#[test]
fn unsupported_annotations_are_counted_and_skipped() {
    let text = r##"<?xml version="1.0"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
  <annots>
    <sound page="0" rect="0,0,10,10"/>
    <freetext page="0" rect="10,10,100,40"><contents-richtext><body xmlns="http://www.w3.org/1999/xhtml"><p>Merhaba</p></body></contents-richtext></freetext>
    <square page="2" rect="10,10,0,0" color="#ff0000" width="3"/>
    <ink page="0" rect="0,0,1,1"><inklist></inklist></ink>
    <polygon page="0" rect="0,0,10,10"><vertices>1,2;3,4</vertices></polygon>
  </annots>
</xfdf>"##;
    let data = parse(text).unwrap();
    // sound + empty ink + 2-vertex polygon skipped = 3
    assert_eq!(data.skipped_annotations, 3);
    assert_eq!(data.annotations.len(), 2);
    assert_eq!(data.annotations[0].kind, AnnotKind::FreeText);
    assert_eq!(data.annotations[0].contents.as_deref(), Some("Merhaba"));
    assert!(data.annotations[0].rich_text.is_some());

    let square = &data.annotations[1];
    assert_eq!(square.rect, [0.0, 0.0, 10.0, 10.0]);
    assert_eq!(square.color, Some([255, 0, 0]));
    assert_eq!(square.width, Some(3.0));
}

#[test]
fn malformed_input_is_rejected() {
    assert!(parse("<fdf/>").is_err());
    assert!(parse("<!DOCTYPE xfdf [<!ENTITY x \"y\">]><xfdf/>")
        .unwrap_err()
        .contains("DOCTYPE"));
    assert!(
        parse("<xfdf><annots><text rect=\"0,0,1,1\"/></annots></xfdf>")
            .unwrap_err()
            .contains("page")
    );
    assert!(parse("<xfdf><annots><text page=\"0\" rect=\"0,0,NaN,1\"/></annots></xfdf>").is_err());
    assert!(parse(
        "<xfdf><annots><highlight page=\"0\" rect=\"0,0,1,1\" coords=\"1,2,3\"/></annots></xfdf>"
    )
    .is_err());
    assert!(parse("<xfdf><fields><field><value>x</value></field></fields></xfdf>").is_err());
    let huge = "a".repeat(MAX_XFDF_BYTES + 1);
    assert!(parse(&huge).unwrap_err().contains("16 MiB"));
}

#[test]
fn entity_and_cdata_text_is_decoded() {
    let text = "<xfdf><fields><field name=\"a\"><value>x &amp; <![CDATA[<y>]]></value></field></fields></xfdf>";
    assert_eq!(
        parse(text).unwrap().fields[0].values,
        vec!["x & <y>".to_string()]
    );
}

#[test]
fn detect_format_auto_detects_fdf_with_bom_and_whitespace_vs_xfdf() {
    assert_eq!(detect_format(b"%FDF-1.2\n"), ExchangeFormat::Fdf);
    assert_eq!(
        detect_format(b"\xEF\xBB\xBF  \r\n%FDF-1.4\n"),
        ExchangeFormat::Fdf
    );
    assert_eq!(
        detect_format(b"<?xml version=\"1.0\"?><xfdf/>"),
        ExchangeFormat::Xfdf
    );
    assert_eq!(detect_format(b"\xEF\xBB\xBF<xfdf/>"), ExchangeFormat::Xfdf);
    assert_eq!(
        ExchangeFormat::from_option(None).unwrap(),
        ExchangeFormat::Xfdf
    );
    assert_eq!(
        ExchangeFormat::from_option(Some("xfdf")).unwrap(),
        ExchangeFormat::Xfdf
    );
    assert_eq!(
        ExchangeFormat::from_option(Some("fdf")).unwrap(),
        ExchangeFormat::Fdf
    );
    assert!(ExchangeFormat::from_option(Some("xml")).is_err());
    assert!(ExchangeFormat::from_option(Some("FDF")).is_err());
}

#[test]
fn fdf_write_then_parse_round_trips_annotations_fields_irt_richtext_unicode() {
    let mut parent = blank_annot(AnnotKind::Highlight, 0, [10.0, 20.0, 120.0, 40.0]);
    parent.color = Some([255, 204, 0]);
    parent.contents = Some("Türkçe metin: ğüşiöç ĞÜŞİÖÇ (parantez) \\ters".into());
    parent.rich_text = Some(
        "<body xmlns=\"http://www.w3.org/1999/xhtml\"><p><b>Türkçe</b> <i>zengin</i></p></body>"
            .into(),
    );
    parent.default_style = Some("font-size: 12pt; color: #112233".into());
    parent.title = Some("Ayşe Yılmaz".into());
    parent.subject = Some("İnceleme".into());
    parent.name = Some("parent-1".into());
    parent.creation_date = Some("D:20261201100000Z".into());
    parent.date = Some("D:20261201100500Z".into());
    parent.coords = vec![10.0, 40.0, 120.0, 40.0, 10.0, 20.0, 120.0, 20.0];

    let mut reply = blank_annot(AnnotKind::Text, 0, [10.0, 20.0, 120.0, 40.0]);
    reply.contents = Some("Yanıtım: onaylandı ✓".into());
    reply.title = Some("Mehmet".into());
    reply.name = Some("reply-1".into());
    reply.in_reply_to = Some("parent-1".into());
    reply.reply_type = Some(ReplyType::Reply);

    let mut arrow = blank_annot(AnnotKind::Line, 0, [20.0, 50.0, 150.0, 80.0]);
    arrow.color = Some([220, 38, 38]);
    arrow.line = Some([20.0, 50.0, 150.0, 80.0]);
    arrow.line_endings = Some(["None".into(), "ClosedArrow".into()]);
    arrow.width = Some(2.5);
    arrow.name = Some("arrow-1".into());

    let mut poly = blank_annot(AnnotKind::Polygon, 1, [10.0, 10.0, 90.0, 90.0]);
    poly.color = Some([0, 128, 255]);
    poly.interior_color = Some([200, 230, 255]);
    poly.vertices = vec![[10.0, 10.0], [90.0, 10.0], [50.0, 90.0]];
    poly.width = Some(1.5);

    let mut stamp = blank_annot(AnnotKind::Stamp, 1, [200.0, 200.0, 320.0, 250.0]);
    stamp.color = Some([16, 185, 129]);
    stamp.stamp_name = Some("Approved".into());

    let data = XfdfData {
        fields: vec![
            XfdfField {
                name: "user.full_name".into(),
                values: vec!["Şebnem Çağlar".into()],
                rich_value: Some(
                    "<body xmlns=\"http://www.w3.org/1999/xhtml\"><p><b>Şebnem</b> Çağlar</p></body>"
                        .into(),
                ),
            },
            XfdfField {
                name: "user.langs".into(),
                values: vec!["Türkçe".into(), "English".into()],
                rich_value: None,
            },
        ],
        annotations: vec![parent, reply, arrow, poly, stamp],
        skipped_annotations: 0,
        format: ExchangeFormat::Fdf,
    };

    let bytes = fdf::write_fdf(&data, "sözleşme.pdf");
    assert!(bytes.starts_with(b"%FDF-1.2\n"));
    let parsed = parse_bytes(&bytes).unwrap();
    assert_eq!(parsed.format, ExchangeFormat::Fdf);
    assert_eq!(parsed.fields, data.fields);
    assert_eq!(parsed.annotations.len(), data.annotations.len());
    assert_eq!(parsed.annotations[0].contents, data.annotations[0].contents);
    assert_eq!(
        parsed.annotations[0].rich_text,
        data.annotations[0].rich_text
    );
    assert_eq!(
        parsed.annotations[0].default_style,
        data.annotations[0].default_style
    );
    assert_eq!(
        parsed.annotations[1].in_reply_to.as_deref(),
        Some("parent-1")
    );
    assert_eq!(parsed.annotations[1].reply_type, Some(ReplyType::Reply));
    assert_eq!(parsed.annotations[2].line, data.annotations[2].line);
    assert_eq!(
        parsed.annotations[2].line_endings,
        data.annotations[2].line_endings
    );
    assert_eq!(parsed.annotations[3].vertices, data.annotations[3].vertices);
    assert_eq!(
        parsed.annotations[4].stamp_name.as_deref(),
        Some("Approved")
    );
}

#[test]
fn fdf_parser_resolves_nm_string_irt_and_pdfdoc_encoding() {
    // 0x80 = bullet (•), 0xA0 = euro (€), /IRT as direct NM string, /V as Name /Yes.
    let mut raw = Vec::new();
    raw.extend_from_slice(
        b"%FDF-1.4\n1 0 obj\n<< /FDF << /F (doc.pdf) /Fields [ << /T (agree) /V /Yes >> ] /Annots [ << /Subtype /Text /Page 0 /Rect [0 0 20 20] /Contents (",
    );
    raw.extend_from_slice(&[0x80, b' ', 0xA0, b'5']);
    raw.extend_from_slice(
        b") /IRT (existing-parent) /RT /Group >> ] >> >>\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n",
    );
    let parsed = parse_bytes(&raw).unwrap();
    assert_eq!(parsed.fields[0].values, vec!["Yes"]);
    assert_eq!(
        parsed.annotations[0].contents.as_deref(),
        Some("\u{2022} \u{20AC}5")
    );
    assert_eq!(
        parsed.annotations[0].in_reply_to.as_deref(),
        Some("existing-parent")
    );
    assert_eq!(parsed.annotations[0].reply_type, Some(ReplyType::Group));
}

#[test]
fn fdf_parser_rejects_adversarial_and_malformed_inputs() {
    // 1. /JavaScript rejected
    let js_fdf = b"%FDF-1.2\n1 0 obj\n<< /FDF << /JavaScript << /Before (app.alert(1)) >> /Fields [] >> >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF";
    assert!(
        parse_bytes(js_fdf).unwrap_err().contains("JavaScript"),
        "JavaScript in FDF must be rejected"
    );

    // 2. External URL in /F and /UF rejected
    let url_f = b"%FDF-1.2\n1 0 obj\n<< /FDF << /F (https://evil.example/a.pdf) >> >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF";
    assert!(parse_bytes(url_f).is_err());
    let url_uf = b"%FDF-1.2\n1 0 obj\n<< /FDF << /UF (file:///etc/passwd) >> >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF";
    assert!(parse_bytes(url_uf).is_err());
    let url_fs = b"%FDF-1.2\n1 0 obj\n<< /FDF << /F << /FS /URL /F (x.pdf) >> >> >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF";
    assert!(parse_bytes(url_fs).is_err());

    // 3. Cyclic indirect object references
    let cyclic_ref = b"%FDF-1.2\n1 0 obj\n<< /FDF 2 0 R >>\nendobj\n2 0 obj\n3 0 R\nendobj\n3 0 obj\n2 0 R\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF";
    assert!(parse_bytes(cyclic_ref).unwrap_err().contains("döngülü"));

    // 4. Cyclic /Kids in /Fields
    let cyclic_kids = b"%FDF-1.2\n1 0 obj\n<< /FDF << /Fields [ 2 0 R ] >> >>\nendobj\n2 0 obj\n<< /T (a) /Kids [ 2 0 R ] >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF";
    assert!(parse_bytes(cyclic_kids).unwrap_err().contains("döngülü"));

    // 5. Deep /Kids exceeding MAX_FIELD_DEPTH (64)
    let mut deep_fdf =
        String::from("%FDF-1.2\n1 0 obj\n<< /FDF << /Fields [ 2 0 R ] >> >>\nendobj\n");
    for i in 2..=(MAX_FIELD_DEPTH + 5) {
        deep_fdf.push_str(&format!(
            "{i} 0 obj\n<< /T (f{i}) /Kids [ {} 0 R ] >>\nendobj\n",
            i + 1
        ));
    }
    deep_fdf.push_str(&format!(
        "{} 0 obj\n<< /T (leaf) /V (x) >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF",
        MAX_FIELD_DEPTH + 6
    ));
    assert!(parse_bytes(deep_fdf.as_bytes())
        .unwrap_err()
        .contains("iç içelik"));

    // 6. Malformed stream (missing /Length or missing endstream)
    let bad_stream = b"%FDF-1.2\n1 0 obj\n<< /FDF << /Fields [] >> >>\nendobj\n2 0 obj\n<< /Length 100 >>\nstream\nabc\nendstream\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF";
    assert!(parse_bytes(bad_stream).is_err());

    // 7. Non-UTF8 garbage without %FDF- header
    assert!(parse_bytes(&[0xFF, 0xFE, 0x00, 0x01]).is_err());

    // 8. Oversized FDF > 16 MiB
    let mut huge = b"%FDF-1.2\n".to_vec();
    huge.resize(MAX_XFDF_BYTES + 1, b' ');
    assert!(parse_bytes(&huge).unwrap_err().contains("16 MiB"));

    // 9. Exponential binary DAG bomb in /Kids (40 levels, no /V or /RV) must fail fast!
    let mut dag_fdf =
        String::from("%FDF-1.2\n1 0 obj\n<< /FDF << /Fields [ 2 0 R ] >> >>\nendobj\n");
    for i in 2..=41 {
        dag_fdf.push_str(&format!(
            "{i} 0 obj\n<< /Kids [ {} 0 R {} 0 R ] >>\nendobj\n",
            i + 1,
            i + 1
        ));
    }
    dag_fdf.push_str("42 0 obj\n<< >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF");
    assert!(
        parse_bytes(dag_fdf.as_bytes())
            .unwrap_err()
            .contains("düğüm sayısı"),
        "binary /Kids DAG blowup must be rejected"
    );

    // 10. Deep /T-less /Kids chain exceeding MAX_FIELD_DEPTH (64) must fail!
    let mut deep_tless =
        String::from("%FDF-1.2\n1 0 obj\n<< /FDF << /Fields [ 2 0 R ] >> >>\nendobj\n");
    for i in 2..=(MAX_FIELD_DEPTH + 4) {
        deep_tless.push_str(&format!(
            "{i} 0 obj\n<< /Kids [ {} 0 R ] >>\nendobj\n",
            i + 1
        ));
    }
    deep_tless.push_str(&format!(
        "{} 0 obj\n<< /T (leaf) /V (x) >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF",
        MAX_FIELD_DEPTH + 5
    ));
    assert!(
        parse_bytes(deep_tless.as_bytes())
            .unwrap_err()
            .contains("iç içelik"),
        "/T-less /Kids chain over MAX_FIELD_DEPTH must be rejected"
    );
}

#[test]
fn exports_form_values_and_imports_them_back() {
    let directory = tempfile::tempdir().unwrap();
    let path = standard_form(directory.path());
    let exported = export_snapshot(&path, None, false, true, "form.pdf").unwrap();
    let data = parse(&exported).unwrap();
    let value = |name: &str| {
        data.fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.values.clone())
    };
    assert_eq!(value("name"), Some(vec!["Ada".to_string()]));
    assert_eq!(value("color"), Some(vec!["Blue".to_string()]));
    assert_eq!(
        value("langs"),
        Some(vec!["English".to_string(), "Japanese".to_string()])
    );
    assert_eq!(value("newsletter"), Some(vec!["Off".to_string()]));

    let changed = r#"<xfdf><fields>
        <field name="name"><value>Grace</value></field>
        <field name="color"><value>Red</value></field>
        <field name="newsletter"><value>On</value></field>
        <field name="country"><value>TR</value></field>
        <field name="locked"><value>changed</value></field>
        <field name="missing"><value>ignored</value></field>
    </fields></xfdf>"#;
    import_report(
        path.to_string_lossy().into_owned(),
        changed.to_string(),
        None,
    )
    .unwrap();
    let data = parse(&export_snapshot(&path, None, false, true, "form.pdf").unwrap()).unwrap();
    let value = |name: &str| {
        data.fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.values.clone())
    };
    assert_eq!(value("name"), Some(vec!["Grace".to_string()]));
    assert_eq!(value("color"), Some(vec!["Red".to_string()]));
    assert_eq!(value("newsletter"), Some(vec!["On".to_string()]));
    assert_eq!(value("country"), Some(vec!["TR".to_string()]));
    assert_eq!(value("locked"), Some(vec!["fixed".to_string()]));
}

#[test]
fn fdf_export_and_import_round_trip_forms_with_rich_value_and_unicode() {
    let directory = tempfile::tempdir().unwrap();
    let path = standard_form(directory.path());

    // Build an FDF modifying text (+ /RV), radio, checkbox, combo, listbox.
    let fdf_data = XfdfData {
        fields: vec![
            XfdfField {
                name: "name".into(),
                values: vec!["Çağrı Şen".into()],
                rich_value: Some(
                    "<body xmlns=\"http://www.w3.org/1999/xhtml\"><p><b>Çağrı</b> Şen</p></body>"
                        .into(),
                ),
            },
            XfdfField {
                name: "color".into(),
                values: vec!["Red".into()],
                rich_value: None,
            },
            XfdfField {
                name: "newsletter".into(),
                values: vec!["On".into()],
                rich_value: None,
            },
            XfdfField {
                name: "country".into(),
                values: vec!["TR".into()],
                rich_value: None,
            },
            XfdfField {
                name: "langs".into(),
                values: vec!["English".into()],
                rich_value: None,
            },
        ],
        annotations: Vec::new(),
        skipped_annotations: 0,
        format: ExchangeFormat::Fdf,
    };
    let fdf_bytes = fdf::write_fdf(&fdf_data, "form.pdf");
    let (_, summary) =
        import_bytes_report_with_summary(path.to_string_lossy().into_owned(), fdf_bytes, None)
            .unwrap();
    assert_eq!(summary.format, ExchangeFormat::Fdf);
    assert_eq!(summary.fields, 5);

    // Export back as FDF and verify values + /RV!
    let exported_fdf =
        export_snapshot_bytes(&path, None, false, true, "form.pdf", ExchangeFormat::Fdf).unwrap();
    assert!(exported_fdf.starts_with(b"%FDF-1.2\n"));
    let reparsed = parse_bytes(&exported_fdf).unwrap();
    let field = |name: &str| reparsed.fields.iter().find(|f| f.name == name);
    assert_eq!(field("name").unwrap().values, vec!["Çağrı Şen"]);
    assert_eq!(
        field("name").unwrap().rich_value.as_deref(),
        Some("<body xmlns=\"http://www.w3.org/1999/xhtml\"><p><b>Çağrı</b> Şen</p></body>")
    );
    assert_eq!(field("color").unwrap().values, vec!["Red"]);
    assert_eq!(field("newsletter").unwrap().values, vec!["On"]);
    assert_eq!(field("country").unwrap().values, vec!["TR"]);
    assert_eq!(field("langs").unwrap().values, vec!["English"]);
}

#[test]
fn imports_annotations_and_exports_them_with_their_geometry() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("doc.pdf");
    std::fs::copy(fixture("pdf/three-distinct-pages.pdf"), &path).unwrap();
    let mut data = sample();
    data.fields.clear();
    let mut stray = data.annotations[0].clone();
    stray.page = 7;
    data.annotations.push(stray);
    let before = std::fs::read(&path).unwrap();
    import_report(
        path.to_string_lossy().into_owned(),
        write(&data, "doc.pdf"),
        None,
    )
    .unwrap();
    assert!(
        std::fs::read(&path).unwrap().starts_with(&before),
        "appended incrementally"
    );

    let exported = parse(&export_snapshot(&path, None, true, false, "doc.pdf").unwrap()).unwrap();
    assert_eq!(exported.annotations.len(), 2);
    let highlight = &exported.annotations[0];
    assert_eq!(highlight.kind, AnnotKind::Highlight);
    assert_eq!(highlight.contents.as_deref(), Some("Önemli: \"çğış\""));
    assert_eq!(highlight.title.as_deref(), Some("Umut"));
    assert_eq!(highlight.name.as_deref(), Some("a1"));
    assert_eq!(highlight.color, Some([255, 204, 0]));
    assert_eq!(highlight.coords, data.annotations[0].coords);
    let ink = &exported.annotations[1];
    assert_eq!((ink.kind, ink.page), (AnnotKind::Ink, 1));
    assert_eq!(ink.ink, data.annotations[1].ink);
}

#[test]
fn import_with_nothing_applicable_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("doc.pdf");
    std::fs::copy(fixture("pdf/minimal.pdf"), &path).unwrap();
    let before = std::fs::read(&path).unwrap();
    let text = "<xfdf><fields><field name=\"nope\"><value>x</value></field></fields></xfdf>";
    let error =
        import_report(path.to_string_lossy().into_owned(), text.to_string(), None).unwrap_err();
    assert!(error.to_string().contains("uygulanabilecek"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn parse_color_rejects_non_ascii_six_byte_strings_without_panicking() {
    assert_eq!(parse_color("#FF8040"), Some([255, 128, 64]));
    assert_eq!(parse_color("  #00aa11 "), Some([0, 170, 17]));
    assert_eq!(parse_color("#a€bc"), None);
    assert_eq!(parse_color("#€€"), None);
    assert_eq!(parse_color("#12345z"), None);
    let crafted = r##"<xfdf><annots><square page="0" rect="0,0,10,10" color="#a€bc"/><text page="0" rect="0,0,10,10" color="#€€"/></annots></xfdf>"##;
    let parsed = parse(crafted).unwrap();
    assert_eq!(parsed.annotations.len(), 2);
    assert_eq!(parsed.annotations[0].color, None);
    assert_eq!(parsed.annotations[1].color, None);
}

#[test]
fn parse_rejects_deeply_nested_fields_and_amplification_payloads() {
    let mut deep = String::from("<xfdf><fields>");
    for index in 0..=MAX_FIELD_DEPTH {
        deep.push_str(&format!("<field name=\"f{index}\">"));
    }
    deep.push_str("<value>x</value>");
    for _ in 0..=MAX_FIELD_DEPTH {
        deep.push_str("</field>");
    }
    deep.push_str("</fields></xfdf>");
    assert!(
        parse(&deep).unwrap_err().contains("iç içelik"),
        "deeply nested fields should fail"
    );

    let segment = "a".repeat(20_000);
    let mut long_path = String::from("<xfdf><fields>");
    for _ in 0..4 {
        long_path.push_str(&format!("<field name=\"{segment}\">"));
    }
    long_path.push_str("<value>v</value></field></field></field></field></fields></xfdf>");
    assert!(
        parse(&long_path).unwrap_err().contains("alan yolu"),
        "joined field path over 64 KiB should fail"
    );

    let prefix = "p".repeat(16_384);
    let mut bomb = format!("<xfdf><fields><field name=\"{prefix}\">");
    for index in 0..2_500 {
        bomb.push_str(&format!(
            "<field name=\"k{index}\"><value>v</value></field>"
        ));
    }
    bomb.push_str("</field></fields></xfdf>");
    assert!(bomb.len() < MAX_XFDF_BYTES);
    assert!(
        parse(&bomb).unwrap_err().contains("veri sınırı"),
        "cumulative field byte amplification should be bounded"
    );
}

#[test]
fn write_handles_deeply_dotted_field_names_iteratively_without_stack_overflow() {
    let depth = 16_000usize;
    let deep_name = std::iter::repeat_n("s", depth)
        .collect::<Vec<_>>()
        .join(".");
    let data = XfdfData {
        fields: vec![XfdfField {
            name: deep_name,
            values: vec!["leaf".to_string()],
            rich_value: None,
        }],
        annotations: Vec::new(),
        skipped_annotations: 0,
        format: ExchangeFormat::Xfdf,
    };
    let xml = write(&data, "deep.pdf");
    assert!(xml.contains("<value>leaf</value>"));
    assert_eq!(xml.matches("<field name=\"s\">").count(), depth);
    assert_eq!(xml.matches("</field>").count(), depth);
}

#[test]
fn irt_export_preserves_replies_and_synthesizes_deterministic_nm_when_parent_lacks_nm() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("with-reply.pdf");
    std::fs::copy(fixture("pdf/annotations.pdf"), &path).unwrap();

    // Add a reply via Madde 17 API (which ensures parent has /NM and links /IRT).
    crate::annotations::add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        "0".to_string(),
        "Bu yanıt dışa aktarmada korunmalı".to_string(),
        Some("Reviewer".to_string()),
        None,
    )
    .unwrap();

    // Remove /NM from parent manually via lopdf to verify synthetic deterministic /NM generation!
    {
        let mut doc = Document::load(&path).unwrap();
        let page_id = *doc.get_pages().get(&1).unwrap();
        let annots = doc
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        let parent_id = annots[0].as_reference().unwrap();
        doc.get_dictionary_mut(parent_id).unwrap().remove(b"NM");
        doc.save(&path).unwrap();
    }

    for format in [ExchangeFormat::Xfdf, ExchangeFormat::Fdf] {
        let exported =
            export_snapshot_bytes(&path, None, true, false, "with-reply.pdf", format).unwrap();
        let parsed = parse_bytes(&exported).unwrap();
        assert_eq!(parsed.format, format);
        assert_eq!(parsed.annotations.len(), 2, "parent + reply should export");
        let parent = &parsed.annotations[0];
        let reply = &parsed.annotations[1];
        assert_eq!(
            parent.name.as_deref(),
            Some("ag-export-p0-a0"),
            "deterministic synthetic /NM expected"
        );
        assert_eq!(reply.in_reply_to, parent.name);
        assert_eq!(reply.reply_type, Some(ReplyType::Reply));
        assert_eq!(
            reply.contents.as_deref(),
            Some("Bu yanıt dışa aktarmada korunmalı")
        );
        assert_eq!(reply.title.as_deref(), Some("Reviewer"));
    }
}

#[test]
fn irt_import_orders_reply_before_parent_and_multi_level_chains_xfdf_and_fdf() {
    for format in [ExchangeFormat::Xfdf, ExchangeFormat::Fdf] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chain.pdf");
        std::fs::copy(fixture("pdf/minimal.pdf"), &path).unwrap();

        // Input order is intentionally reversed: grand-reply -> reply -> parent!
        let mut grand_reply = blank_annot(AnnotKind::Text, 0, [50.0, 50.0, 70.0, 70.0]);
        grand_reply.name = Some("r2".into());
        grand_reply.in_reply_to = Some("r1".into());
        grand_reply.reply_type = Some(ReplyType::Reply);
        grand_reply.contents = Some("İkinci seviye yanıt".into());
        grand_reply.title = Some("Bob".into());

        let mut reply = blank_annot(AnnotKind::Text, 0, [50.0, 50.0, 70.0, 70.0]);
        reply.name = Some("r1".into());
        reply.in_reply_to = Some("p1".into());
        reply.reply_type = Some(ReplyType::Reply);
        reply.contents = Some("Birinci seviye yanıt".into());
        reply.title = Some("Alice".into());
        reply.subject = Some("Konu-1".into());

        let mut group_member = blank_annot(AnnotKind::Text, 0, [100.0, 100.0, 120.0, 120.0]);
        group_member.name = Some("g1".into());
        group_member.in_reply_to = Some("p1".into());
        group_member.reply_type = Some(ReplyType::Group);
        group_member.contents = Some("Grup üyesi".into());

        let mut parent = blank_annot(AnnotKind::Highlight, 0, [50.0, 50.0, 200.0, 70.0]);
        parent.name = Some("p1".into());
        parent.color = Some([255, 220, 0]);
        parent.contents = Some("Ana vurgu".into());
        parent.title = Some("Umut".into());

        let data = XfdfData {
            fields: Vec::new(),
            annotations: vec![grand_reply, reply, group_member, parent],
            skipped_annotations: 0,
            format,
        };
        let payload = match format {
            ExchangeFormat::Xfdf => write(&data, "chain.pdf").into_bytes(),
            ExchangeFormat::Fdf => fdf::write_fdf(&data, "chain.pdf"),
        };

        let (_, summary) =
            import_bytes_report_with_summary(path.to_string_lossy().into_owned(), payload, None)
                .unwrap();
        assert_eq!(summary.annotations, 4);
        assert_eq!(summary.replies, 3);
        assert_eq!(summary.format, format);

        // Verify via export AND via PDFium + `annotations::enrich_page_annotations`!
        let enriched = read_enriched_page_annotations(&path, 0);
        assert_eq!(enriched.len(), 4);
        let en_by_nm = |nm: &str| {
            enriched
                .iter()
                .find(|a| a.nm.as_deref() == Some(nm))
                .unwrap_or_else(|| panic!("missing enriched annotation {nm}: {enriched:#?}"))
        };
        let en_p1 = en_by_nm("p1");
        assert_eq!(en_p1.parent_id, None);
        assert_eq!(en_p1.parent_nm, None);
        assert_eq!(en_p1.author.as_deref(), Some("Umut"));
        assert_eq!(en_p1.contents.as_deref(), Some("Ana vurgu"));

        let en_r1 = en_by_nm("r1");
        assert_eq!(en_r1.parent_id.as_deref(), Some(en_p1.id.as_str()));
        assert_eq!(en_r1.parent_nm.as_deref(), Some("p1"));
        assert_eq!(en_r1.reply_type.as_deref(), Some("R"));
        assert_eq!(en_r1.author.as_deref(), Some("Alice"));
        assert_eq!(en_r1.subject.as_deref(), Some("Konu-1"));
        assert_eq!(en_r1.contents.as_deref(), Some("Birinci seviye yanıt"));

        let en_r2 = en_by_nm("r2");
        assert_eq!(en_r2.parent_id.as_deref(), Some(en_r1.id.as_str()));
        assert_eq!(en_r2.parent_nm.as_deref(), Some("r1"));
        assert_eq!(en_r2.reply_type.as_deref(), Some("R"));
        assert_eq!(en_r2.author.as_deref(), Some("Bob"));
        assert_eq!(en_r2.contents.as_deref(), Some("İkinci seviye yanıt"));

        let en_g1 = en_by_nm("g1");
        assert_eq!(en_g1.parent_id.as_deref(), Some(en_p1.id.as_str()));
        assert_eq!(en_g1.parent_nm.as_deref(), Some("p1"));
        assert_eq!(en_g1.reply_type.as_deref(), Some("Group"));
        assert_eq!(en_g1.contents.as_deref(), Some("Grup üyesi"));

        let exported =
            export_snapshot_bytes(&path, None, true, false, "chain.pdf", format).unwrap();
        let reparsed = parse_bytes(&exported).unwrap();
        assert_eq!(reparsed.annotations.len(), 4);

        let by_nm = |nm: &str| {
            reparsed
                .annotations
                .iter()
                .find(|a| a.name.as_deref() == Some(nm))
                .unwrap()
        };
        assert_eq!(by_nm("p1").in_reply_to, None);
        assert_eq!(by_nm("r1").in_reply_to.as_deref(), Some("p1"));
        assert_eq!(by_nm("r1").reply_type, Some(ReplyType::Reply));
        assert_eq!(by_nm("r1").subject.as_deref(), Some("Konu-1"));
        assert_eq!(by_nm("r2").in_reply_to.as_deref(), Some("r1"));
        assert_eq!(by_nm("g1").in_reply_to.as_deref(), Some("p1"));
        assert_eq!(by_nm("g1").reply_type, Some(ReplyType::Group));
    }
}

#[test]
fn irt_import_links_reply_to_existing_annotation_and_disambiguates_nm_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("collision.pdf");
    std::fs::copy(fixture("pdf/minimal.pdf"), &path).unwrap();

    // 1. Seed initial parent with /NM = "note-1".
    let initial = r##"<xfdf><annots>
        <text page="0" rect="40,40,60,60" name="note-1" title="Origin"><contents>Orijinal</contents></text>
    </annots></xfdf>"##;
    import_report(
        path.to_string_lossy().into_owned(),
        initial.to_string(),
        None,
    )
    .unwrap();

    // 2. Import standalone reply targeting existing "note-1" on the page.
    let external_reply = r##"<xfdf><annots>
        <text page="0" rect="40,40,60,60" name="ext-r1" inreplyto="note-1" replyType="R" title="Bob"><contents>Mevcut nota yanıt</contents></text>
    </annots></xfdf>"##;
    import_report(
        path.to_string_lossy().into_owned(),
        external_reply.to_string(),
        None,
    )
    .unwrap();

    // 3. Re-import a batch that ALSO defines name="note-1" + a reply to "note-1":
    //    "note-1" must be deterministically remapped to "note-1-import-1" and its bundled reply
    //    MUST point to "note-1-import-1" (NOT the pre-existing "note-1")!
    let colliding_batch = r##"<xfdf><annots>
        <text page="0" rect="100,100,120,120" name="note-1" title="NewOrigin"><contents>Yeni ebeveyn</contents></text>
        <text page="0" rect="100,100,120,120" name="ext-r1" inreplyto="note-1" replyType="R" title="Carol"><contents>Yeni ebeveyne yanıt</contents></text>
    </annots></xfdf>"##;
    import_report(
        path.to_string_lossy().into_owned(),
        colliding_batch.to_string(),
        None,
    )
    .unwrap();

    let exported =
        parse(&export_snapshot(&path, None, true, false, "collision.pdf").unwrap()).unwrap();
    assert_eq!(exported.annotations.len(), 4);
    let find = |nm: &str| {
        exported
            .annotations
            .iter()
            .find(|a| a.name.as_deref() == Some(nm))
            .unwrap()
    };
    assert_eq!(find("note-1").contents.as_deref(), Some("Orijinal"));
    assert_eq!(find("ext-r1").in_reply_to.as_deref(), Some("note-1"));
    assert_eq!(
        find("note-1-import-1").contents.as_deref(),
        Some("Yeni ebeveyn")
    );
    assert_eq!(
        find("ext-r1-import-1").in_reply_to.as_deref(),
        Some("note-1-import-1")
    );

    // Also verify via production PDFium + `annotations::enrich_page_annotations` readback!
    let enriched = read_enriched_page_annotations(&path, 0);
    assert_eq!(enriched.len(), 4);
    let en = |nm: &str| {
        enriched
            .iter()
            .find(|a| a.nm.as_deref() == Some(nm))
            .unwrap()
    };
    let orig = en("note-1");
    let ext = en("ext-r1");
    let remapped_parent = en("note-1-import-1");
    let remapped_reply = en("ext-r1-import-1");
    assert_eq!(ext.parent_id.as_deref(), Some(orig.id.as_str()));
    assert_eq!(ext.parent_nm.as_deref(), Some("note-1"));
    assert_eq!(ext.reply_type.as_deref(), Some("R"));
    assert_eq!(
        remapped_reply.parent_id.as_deref(),
        Some(remapped_parent.id.as_str())
    );
    assert_eq!(remapped_reply.parent_nm.as_deref(), Some("note-1-import-1"));
    assert_eq!(remapped_reply.reply_type.as_deref(), Some("R"));
    assert_eq!(remapped_reply.author.as_deref(), Some("Carol"));
}

fn read_enriched_page_annotations(
    path: &Path,
    page_index: u32,
) -> Vec<crate::annotations::AnnotationData> {
    let mut items = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
        let doc = crate::pdf_engine::open_pdfium_doc(pdfium, &path.to_string_lossy(), None)?;
        crate::annotations::read_page_annotations(&doc, page_index)
    })
    .unwrap();
    let lopdf_doc = Document::load(path).unwrap();
    crate::annotations::enrich_page_annotations(&lopdf_doc, page_index, &mut items);
    items
}

#[test]
fn irt_import_refuses_widget_and_link_as_irt_parents() {
    let dir = tempfile::tempdir().unwrap();
    let path = standard_form(dir.path());

    // Attach explicit /NM to an existing Widget annotation and add a Link annotation with /NM.
    {
        let mut doc = Document::load(&path).unwrap();
        let page_id = *doc.get_pages().get(&1).unwrap();
        let mut annots = doc
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        let widget_id = annots[0].as_reference().unwrap();
        doc.get_dictionary_mut(widget_id).unwrap().set(
            "NM",
            Object::String(b"widget-target".to_vec(), StringFormat::Literal),
        );
        let link_id = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Link",
            "Rect" => vec![Object::Real(10.0), Object::Real(10.0), Object::Real(60.0), Object::Real(30.0)],
            "NM" => Object::String(b"link-target".to_vec(), StringFormat::Literal),
        });
        annots.push(Object::Reference(link_id));
        doc.get_dictionary_mut(page_id)
            .unwrap()
            .set("Annots", Object::Array(annots));
        doc.save(&path).unwrap();
    }

    let xfdf = r##"<xfdf><annots>
        <text page="0" rect="10,10,30,30" name="reply-to-widget" inreplyto="widget-target" replyType="R"><contents>Widget yanıt denemesi</contents></text>
        <text page="0" rect="40,10,60,30" name="reply-to-link" inreplyto="link-target" replyType="R"><contents>Link yanıt denemesi</contents></text>
    </annots></xfdf>"##;
    import_report(path.to_string_lossy().into_owned(), xfdf.to_string(), None).unwrap();

    // Neither imported note may carry /IRT pointing to the refused Widget or Link parent.
    let enriched = read_enriched_page_annotations(&path, 0);
    for nm in ["reply-to-widget", "reply-to-link"] {
        let item = enriched
            .iter()
            .find(|a| a.nm.as_deref() == Some(nm))
            .unwrap();
        assert_eq!(item.parent_id, None, "{nm} must not link to refused parent");
        assert_eq!(item.parent_nm, None, "{nm} must not link to refused parent");
        assert_eq!(
            item.reply_type, None,
            "{nm} must not carry /RT without /IRT"
        );
    }
}

#[test]
fn irt_import_rejects_and_skips_cyclic_chains_without_looping() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cyclic.pdf");
    std::fs::copy(fixture("pdf/minimal.pdf"), &path).unwrap();

    // Pure cyclic pair -> rejected with preflight error, nothing written.
    let pure_cycle = r##"<xfdf><annots>
        <text page="0" rect="10,10,30,30" name="a" inreplyto="b"><contents>A</contents></text>
        <text page="0" rect="10,10,30,30" name="b" inreplyto="a"><contents>B</contents></text>
    </annots></xfdf>"##;
    let before = std::fs::read(&path).unwrap();
    assert!(import_report(
        path.to_string_lossy().into_owned(),
        pure_cycle.to_string(),
        None
    )
    .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // Mixed: 1 valid + 1 self-cycle + 2 mutual-cycle -> valid imports, 3 skipped.
    let mixed = r##"<xfdf><annots>
        <text page="0" rect="10,10,30,30" name="self" inreplyto="self"><contents>Self</contents></text>
        <text page="0" rect="10,10,30,30" name="c1" inreplyto="c2"><contents>C1</contents></text>
        <text page="0" rect="10,10,30,30" name="c2" inreplyto="c1"><contents>C2</contents></text>
        <text page="0" rect="50,50,70,70" name="ok"><contents>Geçerli</contents></text>
    </annots></xfdf>"##;
    let (_, summary) =
        import_report_with_summary(path.to_string_lossy().into_owned(), mixed.to_string(), None)
            .unwrap();
    assert_eq!(summary.annotations, 1);
    assert_eq!(summary.skipped_annotations, 3);
}

#[test]
fn richtext_round_trip_xfdf_and_fdf_persists_rc_ds_and_derives_plain_contents_fallback() {
    for format in [ExchangeFormat::Xfdf, ExchangeFormat::Fdf] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("richtext.pdf");
        std::fs::copy(fixture("pdf/minimal.pdf"), &path).unwrap();

        let mut note = blank_annot(AnnotKind::FreeText, 0, [40.0, 600.0, 300.0, 660.0]);
        note.name = Some("rt-ft-1".into());
        note.color = Some([20, 40, 120]);
        // Intentionally omit plain contents to verify fallback derivation from rich_text!
        note.contents = None;
        note.rich_text = Some(
            "<body xmlns=\"http://www.w3.org/1999/xhtml\"><p><b>Özet:</b> <i>Önemli</i> not<br/>İkinci satır</p></body>"
                .into(),
        );
        note.default_style = Some("font-family: Helvetica; font-size: 12pt; color: #142878".into());

        let mut hl = blank_annot(AnnotKind::Highlight, 0, [40.0, 500.0, 200.0, 520.0]);
        hl.name = Some("rt-hl-1".into());
        hl.color = Some([255, 230, 0]);
        hl.rich_text = Some(
            "<body xmlns=\"http://www.w3.org/1999/xhtml\"><p>Vurgulu <sup>1</sup></p></body>"
                .into(),
        );
        hl.default_style = Some("font-size: 11pt".into());

        let data = XfdfData {
            fields: Vec::new(),
            annotations: vec![note, hl],
            skipped_annotations: 0,
            format,
        };
        let payload = match format {
            ExchangeFormat::Xfdf => write(&data, "richtext.pdf").into_bytes(),
            ExchangeFormat::Fdf => fdf::write_fdf(&data, "richtext.pdf"),
        };

        import_bytes_report_with_summary(path.to_string_lossy().into_owned(), payload, None)
            .unwrap();

        let exported =
            export_snapshot_bytes(&path, None, true, false, "richtext.pdf", format).unwrap();
        let reparsed = parse_bytes(&exported).unwrap();
        assert_eq!(reparsed.annotations.len(), 2);

        let ft = reparsed
            .annotations
            .iter()
            .find(|a| a.name.as_deref() == Some("rt-ft-1"))
            .unwrap();
        assert_eq!(
            ft.contents.as_deref(),
            Some("Özet: Önemli not\nİkinci satır")
        );
        assert!(ft.rich_text.as_deref().unwrap().contains("<b>Özet:</b>"));
        assert_eq!(
            ft.default_style.as_deref(),
            Some("font-family: Helvetica; font-size: 12pt; color: #142878")
        );

        let hl_out = reparsed
            .annotations
            .iter()
            .find(|a| a.name.as_deref() == Some("rt-hl-1"))
            .unwrap();
        assert_eq!(hl_out.contents.as_deref(), Some("Vurgulu 1"));
        assert!(hl_out
            .rich_text
            .as_deref()
            .unwrap()
            .contains("<sup>1</sup>"));
        assert_eq!(hl_out.default_style.as_deref(), Some("font-size: 11pt"));
    }
}

#[test]
fn richtext_sanitizes_xss_and_rejects_doctype_in_xfdf_and_fdf() {
    // XSS inside XFDF <contents-richtext> is stripped cleanly while preserving safe text.
    let xss_xfdf = concat!(
        r#"<xfdf><annots><text page="0" rect="10,10,30,30" defaultstyle="color: #000; background: expression(alert(1))">"#,
        r#"<contents-richtext><body xmlns="http://www.w3.org/1999/xhtml" onload="evil()">"#,
        r#"<p onclick="bad()">Güvenli <script>steal()</script><a href="javascript:alert(1)">link</a></p>"#,
        r#"</body></contents-richtext></text></annots></xfdf>"#,
    );
    let parsed = parse(xss_xfdf).unwrap();
    let annot = &parsed.annotations[0];
    let rc = annot.rich_text.as_deref().unwrap();
    assert!(!rc.contains("script"), "{rc}");
    assert!(!rc.contains("steal"), "{rc}");
    assert!(!rc.contains("onclick"), "{rc}");
    assert!(!rc.contains("onload"), "{rc}");
    assert!(!rc.contains("javascript:"), "{rc}");
    assert!(rc.contains("Güvenli"), "{rc}");
    assert_eq!(annot.default_style.as_deref(), Some("color: #000"));
    assert_eq!(annot.contents.as_deref(), Some("Güvenli link"));

    // DOCTYPE inside FDF /RC string is rejected.
    let xxe_fdf = b"%FDF-1.2\n1 0 obj\n<< /FDF << /Annots [ << /Subtype /Text /Page 0 /Rect [0 0 10 10] /RC (<!DOCTYPE body [<!ENTITY x \"boom\">]><body>&x;</body>) >> ] >> >>\nendobj\ntrailer << /Root 1 0 R >>\n%%EOF";
    assert!(
        parse_bytes(xxe_fdf).unwrap_err().contains("DOCTYPE"),
        "DOCTYPE inside FDF /RC must be rejected"
    );
}

#[test]
fn structured_annotations_line_arrow_polygon_freetext_stamp_round_trip_xfdf_and_fdf() {
    for format in [ExchangeFormat::Xfdf, ExchangeFormat::Fdf] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("structured.pdf");
        std::fs::copy(fixture("pdf/minimal.pdf"), &path).unwrap();

        let mut line = blank_annot(AnnotKind::Line, 0, [20.0, 100.0, 160.0, 140.0]);
        line.name = Some("ln-1".into());
        line.color = Some([220, 38, 38]);
        line.line = Some([20.0, 100.0, 160.0, 140.0]);
        line.line_endings = Some(["None".into(), "ClosedArrow".into()]);
        line.width = Some(2.0);

        let mut poly = blank_annot(AnnotKind::Polygon, 0, [200.0, 100.0, 320.0, 220.0]);
        poly.name = Some("pg-1".into());
        poly.color = Some([37, 99, 235]);
        poly.interior_color = Some([219, 234, 254]);
        poly.vertices = vec![[200.0, 100.0], [320.0, 100.0], [260.0, 220.0]];
        poly.width = Some(2.0);

        let mut ft = blank_annot(AnnotKind::FreeText, 0, [40.0, 300.0, 260.0, 360.0]);
        ft.name = Some("ft-1".into());
        ft.color = Some([15, 23, 42]);
        ft.contents = Some("Serbest metin: çğış".into());

        let mut stamp = blank_annot(AnnotKind::Stamp, 0, [300.0, 300.0, 440.0, 350.0]);
        stamp.name = Some("st-1".into());
        stamp.color = Some([22, 163, 74]);
        stamp.stamp_name = Some("Approved".into());

        let data = XfdfData {
            fields: Vec::new(),
            annotations: vec![line, poly, ft, stamp],
            skipped_annotations: 0,
            format,
        };
        let payload = match format {
            ExchangeFormat::Xfdf => write(&data, "structured.pdf").into_bytes(),
            ExchangeFormat::Fdf => fdf::write_fdf(&data, "structured.pdf"),
        };

        import_bytes_report_with_summary(path.to_string_lossy().into_owned(), payload, None)
            .unwrap();

        // Every structured annotation must have a non-empty /AP /N readable by PDFium!
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let doc = crate::pdf_engine::open_pdfium_doc(pdfium, &path.to_string_lossy(), None)?;
            let page = doc.pages().get(0).map_err(|e| e.to_string())?;
            assert_eq!(page.annotations().len(), 4);
            for i in 0..4 {
                let annot = page.annotations().get(i).map_err(|e| e.to_string())?;
                assert!(
                    !annot.objects().is_empty(),
                    "structured annotation {i} missing /AP /N"
                );
            }
            Ok(())
        })
        .unwrap();

        let exported =
            export_snapshot_bytes(&path, None, true, false, "structured.pdf", format).unwrap();
        let reparsed = parse_bytes(&exported).unwrap();
        assert_eq!(reparsed.annotations.len(), 4);
        assert_eq!(
            reparsed.annotations[0].line_endings,
            Some(["None".into(), "ClosedArrow".into()])
        );
        assert_eq!(reparsed.annotations[1].vertices.len(), 3);
        assert_eq!(
            reparsed.annotations[2].contents.as_deref(),
            Some("Serbest metin: çğış")
        );
        assert_eq!(
            reparsed.annotations[3].stamp_name.as_deref(),
            Some("Approved")
        );
    }
}

#[test]
fn signed_pdf_preserves_original_bytes_and_signature_validity_on_fdf_and_xfdf_import() {
    let dir = tempfile::tempdir().unwrap();
    let signed_src = fixture("signature/sig-09-rsa-pkcs1-sha256.pdf");
    let path = dir.path().join("signed-import.pdf");
    std::fs::copy(&signed_src, &path).unwrap();
    let original_bytes = std::fs::read(&path).unwrap();

    // 1. Import FDF with Highlight + Rich Text + IRT reply + Stamp (triggers both Step 1 and Step 2!).
    let mut hl = blank_annot(AnnotKind::Highlight, 0, [50.0, 650.0, 220.0, 670.0]);
    hl.name = Some("sig-hl-1".into());
    hl.color = Some([255, 220, 0]);
    hl.contents = Some("İmzalı belge yorumu".into());
    hl.rich_text = Some(
        "<body xmlns=\"http://www.w3.org/1999/xhtml\"><p><b>İmzalı</b> belge</p></body>".into(),
    );
    hl.default_style = Some("font-size: 12pt".into());

    let mut reply = blank_annot(AnnotKind::Text, 0, [50.0, 650.0, 220.0, 670.0]);
    reply.name = Some("sig-reply-1".into());
    reply.in_reply_to = Some("sig-hl-1".into());
    reply.reply_type = Some(ReplyType::Reply);
    reply.contents = Some("İmzayı bozmadan yanıt".into());

    let mut stamp = blank_annot(AnnotKind::Stamp, 0, [250.0, 640.0, 380.0, 680.0]);
    stamp.name = Some("sig-stamp-1".into());
    stamp.color = Some([22, 163, 74]);
    stamp.stamp_name = Some("Reviewed".into());

    let fdf_bytes = fdf::write_fdf(
        &XfdfData {
            fields: Vec::new(),
            annotations: vec![hl, reply, stamp],
            skipped_annotations: 0,
            format: ExchangeFormat::Fdf,
        },
        "signed-import.pdf",
    );

    import_bytes_report_with_summary(path.to_string_lossy().into_owned(), fdf_bytes, None).unwrap();

    let after_bytes = std::fs::read(&path).unwrap();
    assert!(
        after_bytes.starts_with(&original_bytes),
        "signed PDF original byte prefix must remain untouched after incremental FDF import"
    );

    // G2 cryptographic signature verification MUST still report Valid over original ByteRange!
    let report = inspect_signatures(&path, None, "xfdf-signed-check", 2).unwrap();
    assert_eq!(report.signatures.len(), 1);
    let sig = &report.signatures[0];
    assert_eq!(sig.byte_range_status, ByteRangeStatus::Valid, "{sig:#?}");
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid,
        "{sig:#?}"
    );
}

#[test]
fn encrypted_xfdf_import_enforces_granular_fill_vs_annotate_permissions_and_preserves_encryption() {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
    use lopdf::{Document, EncryptionState, EncryptionVersion, Object, Permissions};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    #[derive(Clone, Copy)]
    enum Kind {
        Rc4_128,
        Aes128,
        Aes256,
    }

    let base_dir = tempfile::tempdir().unwrap();
    let base_form = standard_form(base_dir.path());
    let base_bytes = std::fs::read(&base_form).unwrap();

    let encrypt = |kind: Kind, owner: &str, user: &str, perms: Permissions| -> (Vec<u8>, i32) {
        let mut doc = Document::load_mem(&base_bytes).unwrap();
        if !doc.trailer.has(b"ID") {
            doc.trailer.set(
                "ID",
                Object::Array(vec![
                    Object::string_literal("xfdf-enc-id"),
                    Object::string_literal("xfdf-enc-id"),
                ]),
            );
        }
        let key = [0x94u8; 32];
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

    // Field-only XFDF with rich value (/RV) to also exercise `persist_field_rich_values_report`.
    let field_only_xfdf = r#"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
  <fields>
    <field name="name">
      <value>Grace Hopper</value>
      <value-richtext><body xmlns="http://www.w3.org/1999/xhtml"><p><b>Grace</b> Hopper</p></body></value-richtext>
    </field>
    <field name="newsletter"><value>On</value></field>
  </fields>
</xfdf>"#;

    // Mixed field + classic annotation XFDF.
    let mixed_xfdf = r##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
  <fields>
    <field name="name"><value>Alan Turing</value></field>
  </fields>
  <annots>
    <text page="0" rect="50,500,74,524" color="#ffcc00" name="xfdf-enc-note" title="Reviewer">
      <contents>Şifreli XFDF notu</contents>
    </text>
  </annots>
</xfdf>"##;

    // Annotation-only XFDF.
    let annot_only_xfdf = r##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/">
  <annots>
    <highlight page="0" rect="50,450,180,470" color="#ffeb3b" name="xfdf-enc-hl">
      <contents>Yalnız açıklama</contents>
    </highlight>
  </annots>
</xfdf>"##;

    for (kind, owner_pw, user_pw) in [
        (Kind::Rc4_128, "xf-rc4-owner", "xf-rc4-user"),
        (Kind::Aes128, "xf-aes128-owner", "xf-aes128-user"),
        (Kind::Aes256, "Sahip-Xfdf", "Parola-Xfdf-ğş"),
    ] {
        let dir = tempfile::tempdir().unwrap();

        // Case A: View-only (PRINTABLE) -> both field-only and annotation XFDF rejected unchanged.
        let (view_only_bytes, expected_rev) =
            encrypt(kind, owner_pw, user_pw, Permissions::PRINTABLE);
        let view_only_path = dir.path().join("view-only.pdf");
        std::fs::write(&view_only_path, &view_only_bytes).unwrap();
        for payload in [field_only_xfdf, annot_only_xfdf, mixed_xfdf] {
            let err = import_report(
                view_only_path.to_string_lossy().into_owned(),
                payload.to_string(),
                Some(user_pw.into()),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("güvenlik izinleri"), "{err}");
            assert_eq!(std::fs::read(&view_only_path).unwrap(), view_only_bytes);
        }

        // Case B (CRITICAL per #95): FILLABLE only (`fill_forms && !annotate`):
        // - Mixed (fields + annotations) and annotation-only MUST be rejected upfront with zero partial mutation!
        // - Field-only (including /RV) MUST succeed and preserve encryption!
        let (fill_only_bytes, _) = encrypt(kind, owner_pw, user_pw, Permissions::FILLABLE);
        let fill_only_path = dir.path().join("fill-only.pdf");
        std::fs::write(&fill_only_path, &fill_only_bytes).unwrap();

        for payload in [mixed_xfdf, annot_only_xfdf] {
            let err = import_report(
                fill_only_path.to_string_lossy().into_owned(),
                payload.to_string(),
                Some(user_pw.into()),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("güvenlik izinleri"), "{err}");
            assert_eq!(
                std::fs::read(&fill_only_path).unwrap(),
                fill_only_bytes,
                "mixed/annot XFDF must not partially mutate fields when Annotate is denied"
            );
        }

        import_report(
            fill_only_path.to_string_lossy().into_owned(),
            field_only_xfdf.to_string(),
            Some(user_pw.into()),
        )
        .unwrap();

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &fill_only_path,
                Some(user_pw),
                expected_rev,
            )?;
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &fill_only_path,
                Some(owner_pw),
                expected_rev,
            )?;
            assert!(pdfium.load_pdf_from_file(&fill_only_path, None).is_err());
            Ok(())
        })
        .unwrap();
        let exported = parse(
            &export_snapshot(&fill_only_path, Some(user_pw), false, true, "form.pdf").unwrap(),
        )
        .unwrap();
        let name_field = exported.fields.iter().find(|f| f.name == "name").unwrap();
        assert_eq!(name_field.values, vec!["Grace Hopper".to_string()]);
        assert!(name_field.rich_value.is_some());

        // Case C: ANNOTABLE (implies both FillForms & Annotate): mixed XFDF succeeds and preserves encryption.
        let (annot_bytes, _) = encrypt(kind, owner_pw, user_pw, Permissions::ANNOTABLE);
        let annot_path = dir.path().join("annot-allowed.pdf");
        std::fs::write(&annot_path, &annot_bytes).unwrap();

        import_report(
            annot_path.to_string_lossy().into_owned(),
            mixed_xfdf.to_string(),
            Some(user_pw.into()),
        )
        .unwrap();

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &annot_path,
                Some(user_pw),
                expected_rev,
            )?;
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &annot_path,
                Some(owner_pw),
                expected_rev,
            )?;
            assert!(pdfium.load_pdf_from_file(&annot_path, None).is_err());
            let doc = pdfium
                .load_pdf_from_file(&annot_path, Some(user_pw))
                .map_err(|e| e.to_string())?;
            let widgets =
                crate::forms::read_page_form_fields(&doc, 0).map_err(|e| format!("{e:?}"))?;
            let name = widgets.iter().find(|w| w.field_name == "name").unwrap();
            assert_eq!(name.value.as_deref(), Some("Alan Turing"));
            let page = doc.pages().get(0).map_err(|e| e.to_string())?;
            let contents: Vec<String> = page
                .annotations()
                .iter()
                .filter_map(|a| a.contents())
                .collect();
            assert!(
                contents.iter().any(|c| c == "Şifreli XFDF notu"),
                "{contents:?}"
            );
            Ok(())
        })
        .unwrap();
    }
}
