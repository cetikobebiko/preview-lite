//! PDF/X hazırlık denetimi testleri: gerçek PDFium (baskı kaynağı incelemesi) ve lopdf ile,
//! Prompt 14B fixture'ları ve onlardan türetilen belgeler üzerinde.

use super::*;
use lopdf::{dictionary, Stream};
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pdf")
        .join(name)
}

fn identity() -> ReadinessIdentity {
    ReadinessIdentity {
        session_id: "session".to_string(),
        content_generation: 3,
        request_id: "request-1".to_string(),
    }
}

fn run(path: &Path, credential: Option<&str>) -> PdfXReadinessReport {
    check_snapshot(
        path,
        credential,
        "PDF/X-4",
        identity(),
        PrepressCancellation::none(),
    )
    .unwrap()
}

fn status(report: &PdfXReadinessReport, rule: &str) -> CheckStatus {
    check(report, rule).status
}

fn check<'a>(report: &'a PdfXReadinessReport, rule: &str) -> &'a ReadinessCheck {
    report
        .checks
        .iter()
        .find(|check| check.rule_id == rule)
        .unwrap_or_else(|| panic!("rule {rule} missing"))
}

/// The marked fixture, edited with lopdf and written to a temp file.
fn edited(edit: impl FnOnce(&mut Document)) -> (tempfile::TempDir, PathBuf) {
    let mut document = Document::load(fixture("pdfx4-readiness-marked.pdf")).unwrap();
    edit(&mut document);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("edited.pdf");
    document.save(&path).unwrap();
    (dir, path)
}

fn set_xmp(document: &mut Document, from: &str, to: &str) {
    let id = document
        .catalog()
        .unwrap()
        .get(b"Metadata")
        .unwrap()
        .as_reference()
        .unwrap();
    let stream = document
        .get_object_mut(id)
        .unwrap()
        .as_stream_mut()
        .unwrap();
    let text = String::from_utf8(stream.content.clone()).unwrap();
    assert!(text.contains(from), "XMP has {from}");
    stream.set_plain_content(text.replace(from, to).into_bytes());
}

const SOURCED_CHECKS: [&str; 13] = [
    "PDFX4-ENCRYPTION",
    "PDFX4-OUTPUT-INTENT",
    "PDFX4-OUTPUT-PROFILE-EMBEDDED",
    "PDFX4-FONTS-EMBEDDED",
    "PDFX4-XMP-METADATA",
    "PDFX4-XMP-REQUIRED-PROPERTIES",
    "PDFX4-VERSION-IDENTIFIER",
    "PDFX4-INFO-MATCHES-XMP",
    "PDFX4-TRAPPED",
    "PDFX4-PAGE-BOXES",
    "PDFX4-NO-SCRIPTING",
    "PDFX4-NO-MULTIMEDIA",
    "PDFX4-NO-EXTERNAL-CONTENT",
];

#[test]
fn every_rule_is_sourced_or_marked_source_required() {
    let policy = policy_for("PDF/X-4").unwrap();
    assert_eq!(policy.schema_version, "pdf-x-readiness-policy/1");
    assert_eq!(policy.target, "PDF/X-4");
    assert_eq!(policy.normative_source.status, "licensed_not_in_repository");
    let known = known_checks();
    let mut ids = BTreeSet::new();
    for rule in &policy.rules {
        assert!(ids.insert(rule.id.clone()), "duplicate rule {}", rule.id);
        assert!(
            known.contains(rule.check.as_str()),
            "unknown check {}",
            rule.check
        );
        match rule.source_status {
            SourceStatus::PublicSecondary => {
                for reference in [rule.source.as_ref(), rule.secondary_source.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    let source = policy
                        .sources
                        .get(&reference.reference)
                        .expect("source key");
                    assert!(source.url.starts_with("https://"), "{}", source.url);
                    assert!(!reference.section.is_empty());
                    let words = reference.quote.split_whitespace().count();
                    assert!(
                        (1..=12).contains(&words),
                        "{}: quote has {words} words",
                        rule.id
                    );
                }
                assert!(rule.source.is_some(), "{} has no source", rule.id);
                assert!(!rule.check.starts_with("observe_"), "{}", rule.id);
            }
            SourceStatus::SourceRequired => {
                assert!(rule.source.is_none(), "{} has a source", rule.id);
                assert!(rule.check.starts_with("observe_"), "{}", rule.id);
            }
        }
    }
    for id in SOURCED_CHECKS {
        assert!(ids.contains(id), "{id}");
    }
    // The 2005 FAQ covers PDF/X-1a/X-3 only and is never a rule's only source.
    assert!(policy.rules.iter().all(|rule| rule
        .source
        .as_ref()
        .is_none_or(|source| source.reference != "eci-pdfx-faq-2005")));
}

#[test]
fn only_pdf_x_4_is_a_target() {
    assert!(policy_for("PDF/X-4").is_ok());
    for target in ["PDF/X-1a", "PDF/X-4p", "PDF/X-6", ""] {
        assert!(policy_for(target).is_err(), "{target}");
    }
}

#[test]
fn marked_fixture_passes_every_sourced_machine_check() {
    let path = fixture("pdfx4-readiness-marked.pdf");
    let report = run(&path, None);
    assert_eq!(report.schema_version, "pdf-x-readiness/1");
    assert!(!report.conformance_claim);
    assert_eq!(report.identity, identity());
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(
        report.document_sha256,
        format!("sha256:{}", hex_lower(&Sha256::digest(&bytes)))
    );
    for rule in SOURCED_CHECKS {
        assert_eq!(
            status(&report, rule),
            CheckStatus::PassedMachineCheck,
            "{rule}: {:?}",
            check(&report, rule)
        );
    }
    for rule in ["PDFX4-CONTENT-COLOUR-USAGE", "PDFX4-FONT-GLYPH-COVERAGE"] {
        assert_eq!(status(&report, rule), CheckStatus::NotChecked, "{rule}");
    }
    for rule in report
        .checks
        .iter()
        .filter(|check| check.source_status == SourceStatus::SourceRequired)
    {
        assert_eq!(rule.status, CheckStatus::NotChecked, "{}", rule.rule_id);
        assert!(rule.source.is_none());
    }
    assert_eq!(
        check(&report, "PDFX4-OUTPUT-INTENT-SUBTYPE").evidence,
        vec!["/S GTS_PDFX"]
    );
    assert_eq!(
        check(&report, "PDFX4-HEADER-VERSION").evidence,
        vec!["Başlık sürümü: PDF 1.6"]
    );
    assert!(check(&report, "PDFX4-ANNOTATION-PLACEMENT")
        .evidence
        .is_empty());
    let summary = &report.summary;
    assert_eq!(summary.passed_machine_check, 13);
    assert_eq!(summary.failed, 0);
    assert_eq!(
        (summary.passed_machine_check + summary.failed + summary.not_checked) as usize,
        report.checks.len()
    );
    assert_eq!(summary.source_required, 8);
    let encryption = check(&report, "PDFX4-ENCRYPTION").source.as_ref().unwrap();
    assert!(encryption.url.contains("loc.gov"));
}

#[test]
fn gaps_fixture_fails_and_lists_observations() {
    let report = run(&fixture("pdfx4-readiness-gaps.pdf"), None);
    let expect = [
        ("PDFX4-ENCRYPTION", CheckStatus::PassedMachineCheck),
        ("PDFX4-OUTPUT-INTENT", CheckStatus::Failed),
        ("PDFX4-OUTPUT-PROFILE-EMBEDDED", CheckStatus::Failed),
        ("PDFX4-FONTS-EMBEDDED", CheckStatus::Failed),
        ("PDFX4-XMP-METADATA", CheckStatus::Failed),
        ("PDFX4-XMP-REQUIRED-PROPERTIES", CheckStatus::NotChecked),
        ("PDFX4-VERSION-IDENTIFIER", CheckStatus::NotChecked),
        ("PDFX4-INFO-MATCHES-XMP", CheckStatus::NotChecked),
        ("PDFX4-TRAPPED", CheckStatus::NotChecked),
        ("PDFX4-PAGE-BOXES", CheckStatus::Failed),
        ("PDFX4-NO-SCRIPTING", CheckStatus::Failed),
        ("PDFX4-NO-MULTIMEDIA", CheckStatus::Failed),
        ("PDFX4-NO-EXTERNAL-CONTENT", CheckStatus::Failed),
    ];
    for (rule, expected) in expect {
        assert_eq!(
            status(&report, rule),
            expected,
            "{rule}: {:?}",
            check(&report, rule)
        );
    }
    assert!(check(&report, "PDFX4-FONTS-EMBEDDED").evidence[0].starts_with("Helvetica (Type1"));
    assert_eq!(
        check(&report, "PDFX4-PAGE-BOXES").evidence,
        vec!["Sayfa 1: TrimBox ve ArtBox yok"]
    );
    let scripting = &check(&report, "PDFX4-NO-SCRIPTING").evidence;
    assert!(
        scripting.iter().any(|line| line.contains("OpenAction")),
        "{scripting:?}"
    );
    assert!(check(&report, "PDFX4-NO-MULTIMEDIA").evidence[0].contains("Screen"));
    assert!(check(&report, "PDFX4-NO-EXTERNAL-CONTENT").evidence[0].contains("/F"));
    // SOURCE_REQUIRED rules still produce no result, only observations.
    assert_eq!(
        status(&report, "PDFX4-TRIM-ART-EXCLUSIVE"),
        CheckStatus::NotChecked
    );
    assert_eq!(
        check(&report, "PDFX4-TRIM-ART-EXCLUSIVE").evidence,
        vec!["Sayfa 2"]
    );
    assert_eq!(
        check(&report, "PDFX4-BLEED-RELATION").evidence,
        vec!["Sayfa 2: BleedBox TrimBox'ı kapsamıyor"]
    );
    assert_eq!(
        check(&report, "PDFX4-ANNOTATION-PLACEMENT").evidence,
        vec!["Sayfa 2: /Screen"]
    );
    assert_eq!(
        check(&report, "PDFX4-EMBEDDED-FILES").evidence,
        vec!["EmbeddedFiles ad ağacı: en az 1 girdi"]
    );
    assert_eq!(
        check(&report, "PDFX4-HEADER-VERSION").evidence,
        vec!["Başlık sürümü: PDF 1.7"]
    );
    assert!(!report.conformance_claim);
}

#[test]
fn encrypted_document_fails_encryption_and_checks_nothing_else() {
    let path = fixture("encrypted.pdf");
    let report = run(&path, Some("fixture-password"));
    assert_eq!(status(&report, "PDFX4-ENCRYPTION"), CheckStatus::Failed);
    for check in report
        .checks
        .iter()
        .filter(|check| check.rule_id != "PDFX4-ENCRYPTION")
    {
        assert_eq!(check.status, CheckStatus::NotChecked, "{}", check.rule_id);
    }
    assert!(report.document_sha256.starts_with("sha256:"));
}

#[test]
fn font_programs_are_found_for_type0_type3_and_truetype() {
    let (_dir, path) = edited(|document| {
        let program = document.add_object(Stream::new(dictionary! {}, vec![0, 1, 0, 0]));
        let descriptor = document.add_object(dictionary! {
            "Type" => "FontDescriptor", "FontName" => "Embedded", "FontFile2" => program,
        });
        let descendant = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "Embedded",
            "FontDescriptor" => descriptor,
        });
        document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Embedded",
            "DescendantFonts" => vec![Object::Reference(descendant)],
        });
        document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "TrueType", "BaseFont" => "Embedded",
            "FontDescriptor" => descriptor,
        });
        document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type3", "FontBBox" => vec![0.into(), 0.into(), 1.into(), 1.into()],
        });
    });
    let report = run(&path, None);
    assert_eq!(
        status(&report, "PDFX4-FONTS-EMBEDDED"),
        CheckStatus::PassedMachineCheck,
        "{:?}",
        check(&report, "PDFX4-FONTS-EMBEDDED")
    );
    assert!(check(&report, "PDFX4-FONTS-EMBEDDED")
        .reason
        .starts_with("3 font"));

    let (_dir, path) = edited(|document| {
        let descriptor =
            document.add_object(dictionary! { "Type" => "FontDescriptor", "FontName" => "Bare" });
        let descendant = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType0", "BaseFont" => "Bare", "FontDescriptor" => descriptor,
        });
        document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Bare",
            "DescendantFonts" => vec![Object::Reference(descendant)],
        });
    });
    let report = run(&path, None);
    assert_eq!(status(&report, "PDFX4-FONTS-EMBEDDED"), CheckStatus::Failed);
    assert!(check(&report, "PDFX4-FONTS-EMBEDDED").evidence[0].starts_with("Bare (Type0"));
}

#[test]
fn info_xmp_mismatch_trapped_unknown_and_x4p_values() {
    let (_dir, path) = edited(|document| {
        let info = document
            .trailer
            .get(b"Info")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_object_mut(info)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Title", Object::string_literal("Another title"));
        set_xmp(document, "pdf:Trapped=\"False\"", "pdf:Trapped=\"Unknown\"");
    });
    let report = run(&path, None);
    assert_eq!(
        status(&report, "PDFX4-INFO-MATCHES-XMP"),
        CheckStatus::Failed
    );
    let evidence = &check(&report, "PDFX4-INFO-MATCHES-XMP").evidence;
    assert!(
        evidence.iter().any(|line| line.contains("Info /Title")),
        "{evidence:?}"
    );
    assert!(
        evidence.iter().any(|line| line.contains("Info /Trapped")),
        "{evidence:?}"
    );
    assert_eq!(status(&report, "PDFX4-TRAPPED"), CheckStatus::NotChecked);

    let (_dir, path) = edited(|document| {
        set_xmp(document, ">PDF/X-4<", ">PDF/X-4p<");
        set_xmp(document, " xmpMM:VersionID=\"1\"", "");
        let intent = document
            .catalog()
            .unwrap()
            .get(b"OutputIntents")
            .unwrap()
            .as_array()
            .unwrap()[0]
            .as_reference()
            .unwrap();
        let dict = document
            .get_object_mut(intent)
            .unwrap()
            .as_dict_mut()
            .unwrap();
        dict.remove(b"DestOutputProfile");
        dict.set("DestOutputProfileRef", dictionary! { "URLs" => vec![] });
    });
    let report = run(&path, None);
    assert_eq!(
        status(&report, "PDFX4-VERSION-IDENTIFIER"),
        CheckStatus::Failed
    );
    assert_eq!(
        check(&report, "PDFX4-VERSION-IDENTIFIER").evidence,
        vec!["Değer: PDF/X-4p"]
    );
    assert_eq!(
        status(&report, "PDFX4-OUTPUT-PROFILE-EMBEDDED"),
        CheckStatus::Failed
    );
    assert!(check(&report, "PDFX4-OUTPUT-PROFILE-EMBEDDED")
        .reason
        .contains("PDF/X-4p"));
    assert_eq!(
        status(&report, "PDFX4-XMP-REQUIRED-PROPERTIES"),
        CheckStatus::Failed
    );
    assert_eq!(
        check(&report, "PDFX4-XMP-REQUIRED-PROPERTIES").evidence,
        vec!["xmpMM:VersionID yok"]
    );
    // The Info GTS_PDFXVersion "PDF/X-4" no longer matches the XMP value.
    assert_eq!(
        status(&report, "PDFX4-INFO-MATCHES-XMP"),
        CheckStatus::Failed
    );
}

#[test]
fn xmp_reader_finds_element_attribute_and_alternative_values_by_namespace() {
    let xmp = XmpPacket::parse(
        br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><r:RDF xmlns:r="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
        <r:Description xmlns:a="http://ns.adobe.com/xap/1.0/" xmlns:t="http://purl.org/dc/elements/1.1/"
          xmlns:id="http://www.npes.org/pdfx/ns/id/" a:CreateDate='2026-01-02'>
        <a:ModifyDate>2026-01-03</a:ModifyDate>
        <t:title><r:Alt><r:li xml:lang="tr">Baslik</r:li><r:li xml:lang="x-default">Title &amp; more</r:li></r:Alt></t:title>
        <id:GTS_PDFXVersion>PDF/X-4</id:GTS_PDFXVersion>
        </r:Description></r:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    assert_eq!(
        xmp.get(XMP_NS_XAP, "CreateDate").as_deref(),
        Some("2026-01-02")
    );
    assert_eq!(
        xmp.get(XMP_NS_XAP, "ModifyDate").as_deref(),
        Some("2026-01-03")
    );
    assert_eq!(xmp.get(XMP_NS_DC, "title").as_deref(), Some("Title & more"));
    assert_eq!(
        xmp.get(XMP_NS_PDFXID, "GTS_PDFXVersion").as_deref(),
        Some("PDF/X-4")
    );
    assert_eq!(xmp.get(XMP_NS_XAP, "MetadataDate"), None);
    assert_eq!(xmp.get(XMP_NS_MM, "DocumentID"), None);
    assert!(XmpPacket::parse(b"not xmp").is_none());
}

#[test]
fn reports_and_policy_never_claim_conformance() {
    for name in ["pdfx4-readiness-marked.pdf", "pdfx4-readiness-gaps.pdf"] {
        let report = run(&fixture(name), None);
        let text = serde_json::to_string(&report).unwrap().to_lowercase();
        for phrase in FORBIDDEN_PHRASES {
            assert!(!text.contains(phrase), "{name}: {phrase}");
        }
        assert!(text.contains("\"conformanceclaim\":false"));
    }
    let policy = PDF_X_4_POLICY.to_lowercase();
    for phrase in FORBIDDEN_PHRASES {
        assert!(!policy.contains(phrase), "policy: {phrase}");
    }
}

#[test]
fn readiness_does_not_change_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snapshot.pdf");
    std::fs::copy(fixture("pdfx4-readiness-gaps.pdf"), &path).unwrap();
    let before = std::fs::read(&path).unwrap();
    run(&path, None);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn inline_direct_actions_annotations_and_fonts_are_detected() {
    let (_dir, path) = edited(|document| {
        let page_id = *document.get_pages().values().next().unwrap();
        let page = document
            .get_object_mut(page_id)
            .unwrap()
            .as_dict_mut()
            .unwrap();
        // Direct inline JavaScript action inside page /AA (not an indirect object).
        page.set(
            "AA",
            dictionary! {
                "O" => dictionary! {
                    "S" => "JavaScript",
                    "JS" => Object::string_literal("app.alert(1)"),
                },
            },
        );
        // Direct inline multimedia + file attachment annotations in /Annots.
        page.set(
            "Annots",
            vec![
                Object::Dictionary(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "RichMedia",
                    "Rect" => vec![20.into(), 20.into(), 80.into(), 80.into()],
                }),
                Object::Dictionary(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "FileAttachment",
                    "Rect" => vec![90.into(), 90.into(), 110.into(), 110.into()],
                }),
            ],
        );
        // Direct inline unembedded font dictionary inside page /Resources.
        page.set(
            "Resources",
            dictionary! {
                "Font" => dictionary! {
                    "FInline" => dictionary! {
                        "Type" => "Font",
                        "Subtype" => "Type1",
                        "BaseFont" => "InlineHelvetica",
                    },
                },
            },
        );
    });
    let report = run(&path, None);
    assert_eq!(status(&report, "PDFX4-NO-SCRIPTING"), CheckStatus::Failed);
    assert_eq!(status(&report, "PDFX4-NO-MULTIMEDIA"), CheckStatus::Failed);
    assert!(
        check(&report, "PDFX4-NO-MULTIMEDIA")
            .evidence
            .iter()
            .any(|line| line.contains("RichMedia")),
        "{:?}",
        check(&report, "PDFX4-NO-MULTIMEDIA").evidence
    );
    assert_eq!(status(&report, "PDFX4-FONTS-EMBEDDED"), CheckStatus::Failed);
    assert!(
        check(&report, "PDFX4-FONTS-EMBEDDED")
            .evidence
            .iter()
            .any(|line| line.contains("InlineHelvetica")),
        "{:?}",
        check(&report, "PDFX4-FONTS-EMBEDDED").evidence
    );
    assert_eq!(
        status(&report, "PDFX4-EMBEDDED-FILES"),
        CheckStatus::NotChecked
    );
    assert!(
        check(&report, "PDFX4-EMBEDDED-FILES")
            .evidence
            .iter()
            .any(|line| line.contains("1 dosya eki")),
        "{:?}",
        check(&report, "PDFX4-EMBEDDED-FILES").evidence
    );
}

#[test]
fn truncated_print_inspection_marks_both_output_intent_rules_not_checked() {
    let policy = policy_for("PDF/X-4").unwrap();
    let document = Document::load(fixture("pdfx4-readiness-marked.pdf")).unwrap();
    let mut print = crate::prepress::inspect_print_resources(
        fixture("pdfx4-readiness-marked.pdf")
            .to_string_lossy()
            .to_string(),
        None,
        PrepressResultIdentity {
            session_id: "session".to_string(),
            content_generation: 3,
            physical_page_index: 0,
            request_id: "request-1".to_string(),
            methodology_version: crate::prepress::PRINT_INSPECTION_VERSION.to_string(),
        },
        PrepressCancellation::none(),
    )
    .unwrap();
    print.output_intents.clear();
    print.truncated = true;
    let inputs = Inputs {
        document: &document,
        encrypted: false,
        print: Some(&print),
        xmp: read_xmp(&document),
        objects: scan_objects(&document),
        pages: scan_pages(&document),
    };
    let report = build_report(&policy, identity(), "sha256:00".to_string(), &inputs);
    assert_eq!(
        status(&report, "PDFX4-OUTPUT-INTENT"),
        CheckStatus::NotChecked
    );
    assert_eq!(
        status(&report, "PDFX4-OUTPUT-PROFILE-EMBEDDED"),
        CheckStatus::NotChecked
    );
}

#[test]
fn xmp_reader_skips_self_closing_rdf_li() {
    let xmp = XmpPacket::parse(
        br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
        <rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/">
        <dc:title><rdf:Alt><rdf:li xml:lang="de"/><rdf:li xml:lang="x-default">Real Title</rdf:li></rdf:Alt></dc:title>
        </rdf:Description></rdf:RDF></x:xmpmeta>"#,
    )
    .unwrap();
    assert_eq!(xmp.get(XMP_NS_DC, "title").as_deref(), Some("Real Title"));
}
