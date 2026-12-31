use super::*;
use lopdf::{dictionary, Stream, StringFormat};

fn pdf_str(value: &str) -> Object {
    Object::String(value.as_bytes().to_vec(), StringFormat::Literal)
}

fn check_by_id<'a>(report: &'a AccessibilityAuditReport, id: &str) -> &'a AccessibilityCheck {
    report
        .checks
        .iter()
        .find(|item| item.id == id)
        .unwrap_or_else(|| panic!("missing check id {id}"))
}

fn assert_report_invariants(report: &AccessibilityAuditReport) {
    assert_eq!(report.schema_version, ACCESSIBILITY_AUDIT_SCHEMA_VERSION);
    assert_eq!(report.audit_version, ACCESSIBILITY_AUDIT_VERSION);
    assert_eq!(report.checks.len(), 26);
    assert_eq!(report.coverage.implemented_check_ids.len(), 20);
    assert_eq!(report.coverage.not_implemented_check_ids.len(), 6);
    assert_eq!(
        report.coverage.machine_check_count as usize,
        report.coverage.implemented_check_ids.len()
    );
    assert_eq!(
        report.coverage.human_review_count as usize,
        report.human_review.len()
    );
    let mut seen_incomplete = HashSet::new();
    for id in &report.coverage.incomplete_check_ids {
        assert!(
            seen_incomplete.insert(id),
            "duplicate id in incomplete_check_ids: {id}"
        );
    }
    for check in &report.checks {
        assert!(!check.conformance_claim);
        if check.result == AccessibilityCheckResult::Indeterminate {
            assert!(
                seen_incomplete.contains(&check.id),
                "indeterminate check {} missing from incomplete_check_ids",
                check.id
            );
        }
        assert!(check.evidence.len() <= MAX_EVIDENCE_PER_CHECK);
        for ev in &check.evidence {
            assert!(ev.message.len() <= 2048);
            if let Some(preview) = &ev.value_preview {
                assert!(preview.len() <= 2048);
            }
            if let Some(path) = &ev.structure_path {
                assert!(path.len() <= 2048);
            }
        }
    }
    if report.truncated {
        assert_eq!(
            report.summary_status,
            AccessibilitySummaryStatus::AuditIncomplete
        );
    }
    let json = serde_json::to_string(report).unwrap();
    assert!(!json.contains("\"score\""));
}

/// Builds a valid PDF 1.7 document with PDF/UA-1 metadata, XMP title, DisplayDocTitle,
/// Lang, MarkInfo, StructTreeRoot, and a single page whose content stream, StructTreeRoot,
/// and ParentTree match cleanly.
fn valid_tagged_single_page_doc(content: &[u8]) -> (Document, ObjectId, ObjectId, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let content_id = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let page_id = doc.new_object_id();
    let pages_id = doc.add_object(dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(page_id)],
        "Count" => 1,
    });
    let p_elem_id = doc.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "P",
        "Pg" => page_id,
        "K" => vec![Object::Integer(0)],
    });
    let page_parents_id = doc.add_object(Object::Array(vec![Object::Reference(p_elem_id)]));
    let parent_tree_id = doc.add_object(dictionary! {
        "Nums" => vec![Object::Integer(0), Object::Reference(page_parents_id)],
    });
    let struct_root_id = doc.add_object(dictionary! {
        "Type" => "StructTreeRoot",
        "K" => vec![Object::Reference(p_elem_id)],
        "ParentTree" => parent_tree_id,
    });
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "StructParents" => 0,
            "Tabs" => "S",
        }),
    );
    let metadata_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        br#"<x:xmpmeta xmlns:x='adobe:ns:meta/' xmlns:pdfuaid='http://www.aiim.org/pdfua/ns/id/' xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'><rdf:RDF><rdf:Description><pdfuaid:part>1</pdfuaid:part><dc:title><rdf:Alt><rdf:li xml:lang='x-default'>Accessible doc</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta>"#.to_vec(),
    ));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "StructTreeRoot" => struct_root_id,
        "MarkInfo" => dictionary! { "Marked" => true },
        "Lang" => pdf_str("en-US"),
        "Metadata" => metadata_id,
        "ViewerPreferences" => dictionary! { "DisplayDocTitle" => true },
    });
    doc.trailer.set("Root", catalog_id);
    (doc, page_id, struct_root_id, parent_tree_id)
}

#[test]
fn mcid_valid_inline_property_artifact_and_nested_non_mcid_pass() {
    let content = b"q 0 0 100 100 re W n \
        /Artifact BMC 0 0 10 10 re f EMC \
        BT /F1 12 Tf \
        /P << /MCID 0 /Alt (See /MCID 99) >> BDC /Span BMC (Hello) Tj EMC EMC \
        /P /Prop1 BDC (World) Tj EMC \
        ET Q";
    let (mut doc, page_id, struct_root_id, parent_tree_id) = valid_tagged_single_page_doc(content);

    // Add a second StructElem using an MCR for MCID 1, and /Resources/Properties/Prop1.
    let p2_id = doc.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "P",
        "K" => Object::Dictionary(dictionary! {
            "Type" => "MCR",
            "Pg" => page_id,
            "MCID" => 1,
        }),
    });
    let p1_id = doc
        .get_dictionary(struct_root_id)
        .unwrap()
        .get(b"K")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .as_reference()
        .unwrap();
    doc.get_object_mut(struct_root_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "K",
            vec![Object::Reference(p1_id), Object::Reference(p2_id)],
        );
    let page_parents_id = doc.add_object(Object::Array(vec![
        Object::Reference(p1_id),
        Object::Reference(p2_id),
    ]));
    doc.get_object_mut(parent_tree_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Nums",
            vec![Object::Integer(0), Object::Reference(page_parents_id)],
        );
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Resources",
            dictionary! {
                "Properties" => dictionary! {
                    "Prop1" => dictionary! { "MCID" => 1 },
                },
            },
        );

    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(
        check_by_id(&report, "structure.content-association").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        check_by_id(&report, "structure.parent-tree").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        report.summary_status,
        AccessibilitySummaryStatus::NoFindingsInImplementedChecks
    );
}

#[test]
fn mcid_detects_orphan_missing_duplicate_unmarked_nested_and_balance_errors() {
    // 1. Orphan content MCID (MCID 1 not in StructTreeRoot)
    let (doc, _, _, _) = valid_tagged_single_page_doc(
        b"/P <</MCID 0>> BDC (ok) Tj EMC /P <</MCID 1>> BDC (orphan) Tj EMC",
    );
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    let ca = check_by_id(&report, "structure.content-association");
    assert_eq!(ca.result, AccessibilityCheckResult::Fail);
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("not referenced in StructTreeRoot")));

    // 2. Missing content MCID (StructTreeRoot expects MCID 0, content stream has none)
    let (doc, _, _, _) = valid_tagged_single_page_doc(b"/Artifact BMC (only artifact) Tj EMC");
    let report = audit_accessibility_document(&doc);
    let ca = check_by_id(&report, "structure.content-association");
    assert_eq!(ca.result, AccessibilityCheckResult::Fail);
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("not present in the page content stream")));

    // 3. Duplicate content MCID
    let (doc, _, _, _) = valid_tagged_single_page_doc(
        b"/P <</MCID 0>> BDC (a) Tj EMC /P <</MCID 0>> BDC (b) Tj EMC",
    );
    let report = audit_accessibility_document(&doc);
    let ca = check_by_id(&report, "structure.content-association");
    assert_eq!(ca.result, AccessibilityCheckResult::Fail);
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("duplicate MCID 0")));

    // 4. Unmarked real content (and non-MCID /Span outside MCID/Artifact)
    let (doc, _, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (ok) Tj EMC /Span BMC (unmarked) Tj EMC");
    let report = audit_accessibility_document(&doc);
    let ca = check_by_id(&report, "structure.content-association");
    assert_eq!(ca.result, AccessibilityCheckResult::Fail);
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("outside any MCID or /Artifact")));

    // 5. Unmarked Image XObject Do -> Fail
    let (mut doc, page_id, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (ok) Tj EMC /Im1 Do");
    let img_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Image" },
        vec![0u8; 4],
    ));
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "Im1" => img_id } },
        );
    let report = audit_accessibility_document(&doc);
    assert_eq!(
        check_by_id(&report, "structure.content-association").result,
        AccessibilityCheckResult::Fail
    );

    // 6. Nested MCID inside MCID & MCID inside /Artifact & unmatched EMC & unclosed BDC
    let (doc, _, _, _) = valid_tagged_single_page_doc(
        b"/P <</MCID 0>> BDC /P <</MCID 1>> BDC (nested) Tj EMC EMC /Artifact BMC /P <</MCID 2>> BDC (art) Tj EMC EMC EMC /P <</MCID 3>> BDC",
    );
    let report = audit_accessibility_document(&doc);
    let ca = check_by_id(&report, "structure.content-association");
    assert_eq!(ca.result, AccessibilityCheckResult::Fail);
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("nested MCID")));
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("nested inside an /Artifact")));
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("unmatched EMC")));
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("unclosed BMC/BDC")));

    // 7. ParentTree StructElem mismatch
    let (mut doc, _, _, parent_tree_id) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (ok) Tj EMC");
    let other_elem = doc.add_object(dictionary! { "Type" => "StructElem", "S" => "P" });
    let wrong_parents = doc.add_object(Object::Array(vec![Object::Reference(other_elem)]));
    doc.get_object_mut(parent_tree_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Nums",
            vec![Object::Integer(0), Object::Reference(wrong_parents)],
        );
    let report = audit_accessibility_document(&doc);
    let ca = check_by_id(&report, "structure.content-association");
    assert_eq!(ca.result, AccessibilityCheckResult::Fail);
    assert!(ca
        .evidence
        .iter()
        .any(|e| e.message.contains("does not match the owning StructElem")));
}

#[test]
fn mcid_form_xobject_and_mcr_stm_are_incomplete_not_false_fail() {
    // 1. Unmarked Form XObject Do -> Indeterminate + incompleteCheckIds
    let (mut doc, page_id, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (ok) Tj EMC /Fm1 Do");
    let fm_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form" },
        b"/P <</MCID 0>> BDC (inside form) Tj EMC".to_vec(),
    ));
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "Fm1" => fm_id } },
        );
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(
        check_by_id(&report, "structure.content-association").result,
        AccessibilityCheckResult::Indeterminate
    );
    assert_eq!(
        report.summary_status,
        AccessibilitySummaryStatus::AuditIncomplete
    );

    // 2. Form XObject wrapped inside /Artifact -> Pass!
    let (mut doc, page_id, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (ok) Tj EMC /Artifact BMC /Fm1 Do EMC");
    let fm_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form" },
        b"(decorative) Tj".to_vec(),
    ));
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Resources",
            dictionary! { "XObject" => dictionary! { "Fm1" => fm_id } },
        );
    let report = audit_accessibility_document(&doc);
    assert_eq!(
        check_by_id(&report, "structure.content-association").result,
        AccessibilityCheckResult::Pass
    );

    // 3. MCR with /Stm -> Indeterminate + AuditIncomplete
    let (mut doc, page_id, struct_root_id, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (ok) Tj EMC");
    let stm_id = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form" },
        b"/P <</MCID 5>> BDC (xobj) Tj EMC".to_vec(),
    ));
    let mcr_elem = doc.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "P",
        "K" => Object::Dictionary(dictionary! {
            "Type" => "MCR",
            "Pg" => page_id,
            "Stm" => stm_id,
            "MCID" => 5,
        }),
    });
    let p1_id = doc
        .get_dictionary(struct_root_id)
        .unwrap()
        .get(b"K")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .as_reference()
        .unwrap();
    doc.get_object_mut(struct_root_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "K",
            vec![Object::Reference(p1_id), Object::Reference(mcr_elem)],
        );
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(
        check_by_id(&report, "structure.content-association").result,
        AccessibilityCheckResult::Indeterminate
    );
    assert_eq!(
        report.summary_status,
        AccessibilitySummaryStatus::AuditIncomplete
    );
}

#[test]
fn mcid_content_stream_bomb_and_depth_limit_fail_closed_incomplete() {
    // 1. FlateDecode decompression bomb in page /Contents
    let (mut doc, page_id, _, _) = valid_tagged_single_page_doc(b"");
    let bomb_plain = vec![b' '; MAX_CONTENT_STREAM_BYTES_PER_PAGE * 2];
    let bomb_compressed = miniz_oxide::deflate::compress_to_vec_zlib(&bomb_plain, 6);
    let bomb_stream = doc.add_object(Stream::new(
        dictionary! { "Filter" => "FlateDecode" },
        bomb_compressed,
    ));
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Contents", bomb_stream);
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert!(report.truncated);
    assert_eq!(
        check_by_id(&report, "structure.content-association").result,
        AccessibilityCheckResult::Indeterminate
    );
    assert_eq!(
        report.summary_status,
        AccessibilitySummaryStatus::AuditIncomplete
    );

    // 2. Mark depth exceeding MAX_MARK_DEPTH
    let deep = "/Span BMC ".repeat(MAX_MARK_DEPTH + 2);
    let (doc, _, _, _) = valid_tagged_single_page_doc(deep.as_bytes());
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert!(report.truncated);
    assert_eq!(
        check_by_id(&report, "structure.content-association").result,
        AccessibilityCheckResult::Indeterminate
    );
}

#[test]
fn annotations_positive_filtering_and_negative_semantics() {
    let (mut doc, page_id, struct_root_id, parent_tree_id) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (See link) Tj EMC");
    let p_elem_id = doc
        .get_dictionary(struct_root_id)
        .unwrap()
        .get(b"K")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .as_reference()
        .unwrap();

    // Active Link with /Contents, active Text with StructElem /Alt, plus filtered Popup, Hidden, NoView.
    let link_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Contents" => pdf_str("Open example website"),
        "StructParent" => 1,
    });
    let text_annot_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "StructParent" => 2,
    });
    let popup_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Popup",
    });
    let hidden_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "F" => 2,
    });
    let noview_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Text",
        "F" => 32,
    });
    let link_elem_id = doc.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "CustomLink",
        "Pg" => page_id,
        "K" => Object::Dictionary(dictionary! { "Type" => "OBJR", "Obj" => link_id, "Pg" => page_id }),
    });
    let annot_elem_id = doc.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "Annot",
        "Alt" => pdf_str("Reviewer note"),
        "Pg" => page_id,
        "K" => Object::Dictionary(dictionary! { "Type" => "OBJR", "Obj" => text_annot_id, "Pg" => page_id }),
    });
    doc.get_object_mut(struct_root_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("RoleMap", dictionary! { "CustomLink" => "Link" });
    doc.get_object_mut(struct_root_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "K",
            vec![
                Object::Reference(p_elem_id),
                Object::Reference(link_elem_id),
                Object::Reference(annot_elem_id),
            ],
        );
    let page_parents = doc
        .get_dictionary(parent_tree_id)
        .unwrap()
        .get(b"Nums")
        .unwrap()
        .as_array()
        .unwrap()[1]
        .clone();
    doc.get_object_mut(parent_tree_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Nums",
            vec![
                Object::Integer(0),
                page_parents,
                Object::Integer(1),
                Object::Reference(link_elem_id),
                Object::Integer(2),
                Object::Reference(annot_elem_id),
            ],
        );
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Annots",
            vec![
                Object::Reference(link_id),
                Object::Reference(text_annot_id),
                Object::Reference(popup_id),
                Object::Reference(hidden_id),
                Object::Reference(noview_id),
            ],
        );

    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(
        check_by_id(&report, "annotations.inventory").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        check_by_id(&report, "annotations.structure-association").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        check_by_id(&report, "annotations.alternative-description").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        check_by_id(&report, "annotations.tab-order").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        report.summary_status,
        AccessibilitySummaryStatus::NoFindingsInImplementedChecks
    );

    // Negative: remove /Contents, change /Tabs to /R, break role of link_elem_id to /P
    doc.get_object_mut(link_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Contents", pdf_str("   "));
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Tabs", "R");
    doc.get_object_mut(link_elem_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("S", "P");

    let bad = audit_accessibility_document(&doc);
    assert_report_invariants(&bad);
    assert_eq!(
        check_by_id(&bad, "annotations.structure-association").result,
        AccessibilityCheckResult::Fail
    );
    assert_eq!(
        check_by_id(&bad, "annotations.alternative-description").result,
        AccessibilityCheckResult::Fail
    );
    assert_eq!(
        check_by_id(&bad, "annotations.tab-order").result,
        AccessibilityCheckResult::Fail
    );
    assert_eq!(
        check_by_id(&bad, "annotations.tab-order").evidence[0].page_index,
        Some(0)
    );
}

#[test]
fn forms_positive_tu_vs_t_only_inheritance_and_tab_order() {
    let (mut doc, page_id, struct_root_id, parent_tree_id) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (Name:) Tj EMC");
    let p_elem_id = doc
        .get_dictionary(struct_root_id)
        .unwrap()
        .get(b"K")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .as_reference()
        .unwrap();

    let parent_field_id = doc.add_object(dictionary! {
        "FT" => "Tx",
        "T" => pdf_str("full_name_field"),
        "TU" => pdf_str("Full legal name"),
    });
    let widget_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => parent_field_id,
        "StructParent" => 1,
    });
    let hidden_widget_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "F" => 2,
    });
    doc.get_object_mut(parent_field_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Kids", vec![Object::Reference(widget_id)]);

    let form_elem_id = doc.add_object(dictionary! {
        "Type" => "StructElem",
        "S" => "Form",
        "Pg" => page_id,
        "K" => Object::Dictionary(dictionary! { "Type" => "OBJR", "Obj" => widget_id, "Pg" => page_id }),
    });
    doc.get_object_mut(struct_root_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "K",
            vec![
                Object::Reference(p_elem_id),
                Object::Reference(form_elem_id),
            ],
        );
    let page_parents = doc
        .get_dictionary(parent_tree_id)
        .unwrap()
        .get(b"Nums")
        .unwrap()
        .as_array()
        .unwrap()[1]
        .clone();
    doc.get_object_mut(parent_tree_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Nums",
            vec![
                Object::Integer(0),
                page_parents,
                Object::Integer(1),
                Object::Reference(form_elem_id),
            ],
        );
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Annots",
            vec![
                Object::Reference(widget_id),
                Object::Reference(hidden_widget_id),
            ],
        );
    let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    doc.get_object_mut(catalog_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "AcroForm",
            dictionary! { "Fields" => vec![Object::Reference(parent_field_id)] },
        );

    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(
        check_by_id(&report, "forms.inventory").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        check_by_id(&report, "forms.widget-association").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        check_by_id(&report, "forms.accessible-name").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        check_by_id(&report, "forms.tab-order").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        check_by_id(&report, "annotations.inventory").result,
        AccessibilityCheckResult::NotApplicable
    );
    assert_eq!(
        report.summary_status,
        AccessibilitySummaryStatus::NoFindingsInImplementedChecks
    );

    // Negative: remove /TU leaving only /T -> Fail with explicit /T-only evidence; drop /Tabs -> Fail; wrong role -> Fail
    doc.get_object_mut(parent_field_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .remove(b"TU");
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .remove(b"Tabs");
    doc.get_object_mut(form_elem_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("S", "Annot");

    let bad = audit_accessibility_document(&doc);
    assert_report_invariants(&bad);
    let name_check = check_by_id(&bad, "forms.accessible-name");
    assert_eq!(name_check.result, AccessibilityCheckResult::Fail);
    assert!(name_check
        .evidence
        .iter()
        .any(|e| e.message.contains("only internal /T")));
    assert_eq!(
        name_check.evidence[0].value_preview.as_deref(),
        Some("full_name_field")
    );
    assert_eq!(
        check_by_id(&bad, "forms.widget-association").result,
        AccessibilityCheckResult::Fail
    );
    assert_eq!(
        check_by_id(&bad, "forms.tab-order").result,
        AccessibilityCheckResult::Fail
    );
}

#[test]
fn forms_pure_xfa_vs_hybrid_xfa_and_parent_cycles() {
    // 1. Pure XFA -> all 4 forms.* checks Indeterminate + AuditIncomplete
    let (mut doc, _, _, _) = valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (xfa) Tj EMC");
    let xfa_stream = doc.add_object(Stream::new(dictionary! {}, b"<xdp/>".to_vec()));
    let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    doc.get_object_mut(catalog_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("AcroForm", dictionary! { "XFA" => xfa_stream });

    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    for id in [
        "forms.inventory",
        "forms.widget-association",
        "forms.accessible-name",
        "forms.tab-order",
    ] {
        assert_eq!(
            check_by_id(&report, id).result,
            AccessibilityCheckResult::Indeterminate,
            "pure XFA check {id}"
        );
    }
    assert_eq!(
        report.summary_status,
        AccessibilitySummaryStatus::AuditIncomplete
    );

    // 2. Hybrid XFA (XFA + AcroForm widget without /TU or /StructParent) ->
    //    forms.inventory = Indeterminate, while widget checks evaluate AcroForm widgets!
    let (mut doc, page_id, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (hybrid) Tj EMC");
    let xfa_stream = doc.add_object(Stream::new(dictionary! {}, b"<xdp/>".to_vec()));
    let widget_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => pdf_str("hybrid_field"),
    });
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Annots", vec![Object::Reference(widget_id)]);
    let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    doc.get_object_mut(catalog_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "AcroForm",
            dictionary! {
                "XFA" => xfa_stream,
                "Fields" => vec![Object::Reference(widget_id)],
            },
        );
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(
        check_by_id(&report, "forms.inventory").result,
        AccessibilityCheckResult::Indeterminate
    );
    assert_eq!(
        check_by_id(&report, "forms.widget-association").result,
        AccessibilityCheckResult::Fail
    );
    assert_eq!(
        check_by_id(&report, "forms.accessible-name").result,
        AccessibilityCheckResult::Fail
    );
    assert_eq!(
        check_by_id(&report, "forms.tab-order").result,
        AccessibilityCheckResult::Pass
    );
    assert_eq!(
        report.summary_status,
        AccessibilitySummaryStatus::AuditIncomplete
    );

    // 3. /Parent cycle and /AcroForm /Fields cycle terminate safely
    let (mut doc, page_id, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (cycle) Tj EMC");
    let field_a = doc.new_object_id();
    let field_b = doc.new_object_id();
    doc.objects.insert(
        field_a,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "Parent" => field_b,
            "Kids" => vec![Object::Reference(field_b)],
        }),
    );
    doc.objects.insert(
        field_b,
        Object::Dictionary(dictionary! {
            "Parent" => field_a,
            "Kids" => vec![Object::Reference(field_a)],
        }),
    );
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Annots", vec![Object::Reference(field_a)]);
    let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
    doc.get_object_mut(catalog_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "AcroForm",
            dictionary! { "Fields" => vec![Object::Reference(field_a)] },
        );
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(
        check_by_id(&report, "forms.inventory").result,
        AccessibilityCheckResult::Fail
    );
    assert!(check_by_id(&report, "forms.accessible-name")
        .evidence
        .iter()
        .any(|e| e.message.contains("cycle")));
}

#[test]
fn utf8_multibyte_previews_respect_2048_byte_limit_and_mixed_pages_report_page_index() {
    // 512 four-byte emojis would be 2048 bytes; 600 emojis must be capped <= 2048 bytes.
    let emoji_512_plus = "😀".repeat(600);
    let preview = bounded_preview(&emoji_512_plus);
    assert!(preview.len() <= 2048);
    assert!(preview.chars().count() <= 512);

    // Mixed 2-page doc: page 1 valid, page 2 unmarked content + bad /Tabs + /T-only widget
    let (mut doc, page1_id, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (Page 1 ok) Tj EMC");
    let pages_id = doc
        .get_dictionary(page1_id)
        .unwrap()
        .get(b"Parent")
        .unwrap()
        .as_reference()
        .unwrap();
    let page2_content = doc.add_object(Stream::new(
        dictionary! {},
        b"BT (Unmarked p2) Tj ET".to_vec(),
    ));
    let widget2 = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::String(emoji_512_plus.as_bytes().to_vec(), StringFormat::Literal),
    });
    let page2_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => page2_content,
        "Annots" => vec![Object::Reference(widget2)],
    });
    doc.get_object_mut(pages_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set(
            "Kids",
            vec![Object::Reference(page1_id), Object::Reference(page2_id)],
        );
    doc.get_object_mut(pages_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Count", 2);

    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(report.document_facts.page_count, 2);
    assert!(check_by_id(&report, "structure.content-association")
        .evidence
        .iter()
        .any(|e| e.page_index == Some(1)));
    assert!(check_by_id(&report, "forms.tab-order")
        .evidence
        .iter()
        .any(|e| e.page_index == Some(1)));
    assert!(check_by_id(&report, "forms.accessible-name")
        .evidence
        .iter()
        .any(|e| e.page_index == Some(1)));
}

#[test]
fn untagged_and_encrypted_documents_preserve_honest_results() {
    // Untagged doc with an active annotation
    let mut doc = Document::with_version("1.7");
    let link_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
    });
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Annots" => vec![Object::Reference(link_id)],
    });
    let pages_id = doc.add_object(dictionary! {
        "Type" => "Pages",
        "Kids" => vec![Object::Reference(page_id)],
        "Count" => 1,
    });
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Parent", pages_id);
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert_eq!(
        check_by_id(&report, "structure.content-association").result,
        AccessibilityCheckResult::NotApplicable
    );
    assert_eq!(
        check_by_id(&report, "annotations.structure-association").result,
        AccessibilityCheckResult::Fail
    );
    assert_eq!(
        check_by_id(&report, "annotations.alternative-description").result,
        AccessibilityCheckResult::Fail
    );
    assert_eq!(
        check_by_id(&report, "annotations.tab-order").result,
        AccessibilityCheckResult::Fail
    );

    // Owner-only encrypted PDF still reports encrypted == true and obeys all invariants
    let encrypted_bytes = crate::lopdf_compat::owner_only_encrypted_pdf(1);
    let encrypted_doc = Document::load_mem(&encrypted_bytes).unwrap();
    let encrypted_report = audit_accessibility_document(&encrypted_doc);
    assert_report_invariants(&encrypted_report);
    assert!(encrypted_report.document_facts.encrypted);
}

#[test]
fn parent_depth_and_annots_limits_produce_truncated_incomplete_reports() {
    // 1. /Parent chain exceeding MAX_FORM_FIELD_DEPTH
    let (mut doc, page_id, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (deep) Tj EMC");
    let mut current_id = doc.add_object(dictionary! { "TU" => pdf_str("Leaf") });
    for _ in 0..=MAX_FORM_FIELD_DEPTH {
        current_id = doc.add_object(dictionary! { "Parent" => current_id });
    }
    let widget_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Parent" => current_id,
    });
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Annots", vec![Object::Reference(widget_id)]);
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert!(report.truncated);
    assert_eq!(
        check_by_id(&report, "forms.accessible-name").result,
        AccessibilityCheckResult::Indeterminate
    );

    // 2. /Annots exceeding MAX_ANNOTS_PER_PAGE
    let (mut doc, page_id, _, _) =
        valid_tagged_single_page_doc(b"/P <</MCID 0>> BDC (many) Tj EMC");
    let popup_id = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Popup" });
    let annots = vec![Object::Reference(popup_id); MAX_ANNOTS_PER_PAGE + 1];
    doc.get_object_mut(page_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Annots", annots);
    let report = audit_accessibility_document(&doc);
    assert_report_invariants(&report);
    assert!(report.truncated);
    assert_eq!(
        check_by_id(&report, "annotations.inventory").result,
        AccessibilityCheckResult::Indeterminate
    );
}
