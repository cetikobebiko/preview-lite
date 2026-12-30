use std::collections::{BTreeMap, HashSet};
use std::time::Instant;

use lopdf::{Dictionary, Document, Object, ObjectId};

use super::{
    bounded_message, bounded_preview, check, direct_dictionary, has_nonempty_text, name_value,
    object_id_string, resolve_object_chain, standard, text_value, AccessibilityAutomation,
    AccessibilityCheck, AccessibilityCheckResult, AccessibilityEvidence, AccessibilitySeverity,
    AccessibilityTextState, ParentTreeEntry, ParentTreeInspection, StructureAuditIndex,
    COOPERATIVE_DEADLINE, MAX_ACROFORM_FIELDS, MAX_ANNOTS_PER_PAGE, MAX_CHILDREN_PER_NODE,
    MAX_CONTENT_PAGES, MAX_EVIDENCE_PER_CHECK, MAX_FORM_FIELD_DEPTH, MAX_TOTAL_ANNOTS,
};

const ANNOT_FLAG_HIDDEN: i64 = 1 << 1;
const ANNOT_FLAG_NOVIEW: i64 = 1 << 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum XfaMode {
    None,
    PureXfa,
    HybridXfa,
}

enum InheritedLookup<'a> {
    Found(&'a Object),
    Missing,
    Cycle(ObjectId),
    DepthExceeded,
    Malformed,
}

struct ScannedAnnot {
    page_index: u32,
    page_id: ObjectId,
    object_id: Option<ObjectId>,
    subtype: String,
    struct_parent: Option<Result<i64, ()>>,
    contents_state: AccessibilityTextState,
    contents_preview: Option<String>,
}

struct ScannedWidget {
    page_index: u32,
    page_id: ObjectId,
    object_id: Option<ObjectId>,
    struct_parent: Option<Result<i64, ()>>,
    field_type: Option<String>,
    tu_state: AccessibilityTextState,
    t_state: AccessibilityTextState,
    t_preview: Option<String>,
    parent_chain_error: Option<String>,
}

pub(super) struct SemanticsAudit {
    pub(super) annotation_checks: Vec<AccessibilityCheck>,
    pub(super) form_checks: Vec<AccessibilityCheck>,
    pub(super) truncated: bool,
    pub(super) incomplete_ids: Vec<String>,
    pub(super) warnings: Vec<String>,
}

fn push_bounded(list: &mut Vec<AccessibilityEvidence>, item: AccessibilityEvidence) {
    if list.len() < MAX_EVIDENCE_PER_CHECK {
        list.push(item);
    }
}

fn make_evidence(
    page_index: Option<u32>,
    object_id: Option<ObjectId>,
    structure_path: Option<&str>,
    field: Option<&str>,
    message: impl Into<String>,
    value_preview: Option<String>,
) -> AccessibilityEvidence {
    AccessibilityEvidence {
        object_id: object_id.map(object_id_string),
        page_index,
        structure_path: structure_path.map(bounded_preview),
        field: field.map(str::to_string),
        message: bounded_message(message.into()),
        value_preview: value_preview.map(|v| bounded_preview(&v)),
    }
}

fn inherited_field_key<'a>(
    doc: &'a Document,
    start_id: Option<ObjectId>,
    start_dict: &'a Dictionary,
    key: &[u8],
) -> InheritedLookup<'a> {
    let mut seen = HashSet::new();
    if let Some(id) = start_id {
        seen.insert(id);
    }
    let mut current = start_dict;
    for _ in 0..MAX_FORM_FIELD_DEPTH {
        if let Ok(value) = current.get(key) {
            return match resolve_object_chain(doc, value) {
                Some(resolved) => InheritedLookup::Found(resolved),
                None => InheritedLookup::Malformed,
            };
        }
        let Ok(parent) = current.get(b"Parent") else {
            return InheritedLookup::Missing;
        };
        match parent {
            Object::Reference(parent_id) => {
                if !seen.insert(*parent_id) {
                    return InheritedLookup::Cycle(*parent_id);
                }
                let Some(next_dict) = doc
                    .get_object(*parent_id)
                    .ok()
                    .and_then(|obj| direct_dictionary(doc, obj))
                else {
                    return InheritedLookup::Malformed;
                };
                current = next_dict;
            }
            Object::Dictionary(dict) => current = dict,
            _ => return InheritedLookup::Malformed,
        }
    }
    InheritedLookup::DepthExceeded
}

struct AcroFormScan {
    has_acroform: bool,
    has_xfa: bool,
    field_count: usize,
    truncated: bool,
    findings: Vec<AccessibilityEvidence>,
    warnings: Vec<String>,
}

fn scan_acroform(doc: &Document, catalog: Option<&Dictionary>, started: Instant) -> AcroFormScan {
    let mut out = AcroFormScan {
        has_acroform: false,
        has_xfa: false,
        field_count: 0,
        truncated: false,
        findings: Vec::new(),
        warnings: Vec::new(),
    };
    let Some(catalog) = catalog else {
        return out;
    };
    let Ok(acroform_obj) = catalog.get(b"AcroForm") else {
        return out;
    };
    out.has_acroform = true;
    let Some(acroform_dict) = direct_dictionary(doc, acroform_obj) else {
        push_bounded(
            &mut out.findings,
            make_evidence(
                None,
                acroform_obj.as_reference().ok(),
                None,
                Some("/AcroForm"),
                "Catalog /AcroForm is present but could not be resolved to a dictionary",
                None,
            ),
        );
        return out;
    };

    if let Ok(xfa) = acroform_dict.get(b"XFA") {
        if !matches!(resolve_object_chain(doc, xfa), Some(Object::Null)) {
            out.has_xfa = true;
        }
    }

    let Ok(fields_obj) = acroform_dict.get(b"Fields") else {
        return out;
    };
    let Some(Object::Array(root_fields)) = resolve_object_chain(doc, fields_obj) else {
        push_bounded(
            &mut out.findings,
            make_evidence(
                None,
                fields_obj.as_reference().ok(),
                None,
                Some("/Fields"),
                "/AcroForm /Fields is present but is not a resolvable array",
                None,
            ),
        );
        return out;
    };

    let mut stack: Vec<(Object, usize)> = Vec::new();
    if root_fields.len() > MAX_CHILDREN_PER_NODE {
        out.truncated = true;
        out.warnings.push(format!(
            "AcroForm /Fields root count {} exceeds limit {}",
            root_fields.len(),
            MAX_CHILDREN_PER_NODE
        ));
    }
    for item in root_fields.iter().take(MAX_CHILDREN_PER_NODE) {
        stack.push((item.clone(), 0));
    }

    let mut visited: HashSet<ObjectId> = HashSet::new();
    while let Some((item, depth)) = stack.pop() {
        if started.elapsed() >= COOPERATIVE_DEADLINE {
            out.truncated = true;
            let warn = "Accessibility inspection cooperative deadline reached".to_string();
            if !out.warnings.contains(&warn) {
                out.warnings.push(warn);
            }
            break;
        }
        if depth > MAX_FORM_FIELD_DEPTH {
            out.truncated = true;
            let warn = format!("AcroForm field tree depth exceeds limit {MAX_FORM_FIELD_DEPTH}");
            if !out.warnings.contains(&warn) {
                out.warnings.push(warn);
            }
            continue;
        }
        if out.field_count >= MAX_ACROFORM_FIELDS {
            out.truncated = true;
            let warn = format!("AcroForm field count exceeds limit {MAX_ACROFORM_FIELDS}");
            if !out.warnings.contains(&warn) {
                out.warnings.push(warn);
            }
            break;
        }
        let item_id = item.as_reference().ok();
        if let Some(id) = item_id {
            if !visited.insert(id) {
                push_bounded(
                    &mut out.findings,
                    make_evidence(
                        None,
                        Some(id),
                        None,
                        Some("/Fields"),
                        format!(
                            "AcroForm field tree cycle or duplicate reference at {}",
                            object_id_string(id)
                        ),
                        None,
                    ),
                );
                continue;
            }
        }
        let Some(dict) = direct_dictionary(doc, &item) else {
            push_bounded(
                &mut out.findings,
                make_evidence(
                    None,
                    item_id,
                    None,
                    Some("/Fields"),
                    "AcroForm /Fields contains a dangling or non-dictionary entry",
                    None,
                ),
            );
            continue;
        };
        out.field_count += 1;
        if let Ok(kids_obj) = dict.get(b"Kids") {
            if let Some(Object::Array(kids)) = resolve_object_chain(doc, kids_obj) {
                if kids.len() > MAX_CHILDREN_PER_NODE {
                    out.truncated = true;
                    let warn = format!(
                        "AcroForm field /Kids count {} exceeds limit {}",
                        kids.len(),
                        MAX_CHILDREN_PER_NODE
                    );
                    if !out.warnings.contains(&warn) {
                        out.warnings.push(warn);
                    }
                }
                for kid in kids.iter().take(MAX_CHILDREN_PER_NODE) {
                    stack.push((kid.clone(), depth + 1));
                }
            }
        }
    }

    out
}

fn page_tabs_name(doc: &Document, page_dict: &Dictionary) -> Option<String> {
    let tabs_obj = page_dict.get(b"Tabs").ok()?;
    let resolved = resolve_object_chain(doc, tabs_obj)?;
    name_value(Some(resolved))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn audit_annotations_and_forms(
    doc: &Document,
    catalog: Option<&Dictionary>,
    has_structure_tree: bool,
    structure_truncated: bool,
    structure_index: &StructureAuditIndex,
    parent_tree: &ParentTreeInspection,
    started: Instant,
) -> SemanticsAudit {
    let pages = doc.get_pages();
    let mut warnings: Vec<String> = Vec::new();
    let mut incomplete_ids: Vec<String> = Vec::new();
    let mut annots_truncated = false;
    let mut parent_depth_truncated = false;

    let mut total_annots_scanned = 0usize;
    let mut non_widget_total = 0usize;
    let mut filtered_popup = 0usize;
    let mut filtered_hidden_non_widget = 0usize;
    let mut non_widget_subtypes: BTreeMap<String, usize> = BTreeMap::new();
    let mut active_annots: Vec<ScannedAnnot> = Vec::new();
    let mut malformed_annot_evidence: Vec<AccessibilityEvidence> = Vec::new();
    let mut pages_with_active_non_widget: BTreeMap<u32, Option<String>> = BTreeMap::new();

    let mut total_widgets = 0usize;
    let mut filtered_hidden_widgets = 0usize;
    let mut widget_field_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut active_widgets: Vec<ScannedWidget> = Vec::new();
    let mut pages_with_active_widgets: BTreeMap<u32, Option<String>> = BTreeMap::new();

    if pages.len() > MAX_CONTENT_PAGES {
        annots_truncated = true;
        warnings.push(format!(
            "Page count {} exceeds the {} annotation/form audit limit",
            pages.len(),
            MAX_CONTENT_PAGES
        ));
    }

    'page_loop: for (&page_number, &page_id) in pages.iter().take(MAX_CONTENT_PAGES) {
        if started.elapsed() >= COOPERATIVE_DEADLINE {
            annots_truncated = true;
            let warn = "Accessibility inspection cooperative deadline reached".to_string();
            if !warnings.contains(&warn) {
                warnings.push(warn);
            }
            break;
        }
        let Some(page_index) = page_number.checked_sub(1) else {
            continue;
        };
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Ok(annots_obj) = page_dict.get(b"Annots") else {
            continue;
        };
        let Some(resolved_annots) = resolve_object_chain(doc, annots_obj) else {
            push_bounded(
                &mut malformed_annot_evidence,
                make_evidence(
                    Some(page_index),
                    annots_obj.as_reference().ok(),
                    None,
                    Some("/Annots"),
                    format!(
                        "Page {} /Annots reference could not be resolved",
                        page_number
                    ),
                    None,
                ),
            );
            continue;
        };
        let Object::Array(annot_items) = resolved_annots else {
            if !matches!(resolved_annots, Object::Null) {
                push_bounded(
                    &mut malformed_annot_evidence,
                    make_evidence(
                        Some(page_index),
                        annots_obj.as_reference().ok(),
                        None,
                        Some("/Annots"),
                        format!("Page {} /Annots is not an array", page_number),
                        None,
                    ),
                );
            }
            continue;
        };

        if annot_items.len() > MAX_ANNOTS_PER_PAGE {
            annots_truncated = true;
            warnings.push(format!(
                "Page {} annotation count {} exceeds limit {}",
                page_number,
                annot_items.len(),
                MAX_ANNOTS_PER_PAGE
            ));
        }

        let page_tabs = page_tabs_name(doc, page_dict);

        for item in annot_items.iter().take(MAX_ANNOTS_PER_PAGE) {
            if total_annots_scanned >= MAX_TOTAL_ANNOTS {
                annots_truncated = true;
                let warn =
                    format!("Total annotation count exceeds the {MAX_TOTAL_ANNOTS} audit limit");
                if !warnings.contains(&warn) {
                    warnings.push(warn);
                }
                break 'page_loop;
            }
            total_annots_scanned += 1;

            let annot_id = item.as_reference().ok();
            let Some(annot_dict) = direct_dictionary(doc, item) else {
                push_bounded(
                    &mut malformed_annot_evidence,
                    make_evidence(
                        Some(page_index),
                        annot_id,
                        None,
                        Some("/Annots"),
                        format!(
                            "Page {} contains a dangling or non-dictionary annotation entry",
                            page_number
                        ),
                        None,
                    ),
                );
                continue;
            };

            let subtype =
                name_value(annot_dict.get(b"Subtype").ok()).unwrap_or_else(|| "Unknown".into());
            let flags = annot_dict
                .get(b"F")
                .ok()
                .and_then(|obj| resolve_object_chain(doc, obj))
                .and_then(|obj| obj.as_i64().ok())
                .unwrap_or(0);
            let is_hidden_or_noview = (flags & (ANNOT_FLAG_HIDDEN | ANNOT_FLAG_NOVIEW)) != 0;

            let struct_parent = annot_dict.get(b"StructParent").ok().map(|obj| {
                resolve_object_chain(doc, obj)
                    .and_then(|v| v.as_i64().ok())
                    .filter(|&k| k >= 0)
                    .ok_or(())
            });

            if subtype == "Widget" {
                total_widgets += 1;
                let field_type = match inherited_field_key(doc, annot_id, annot_dict, b"FT") {
                    InheritedLookup::Found(obj) => name_value(Some(obj)),
                    _ => None,
                };
                *widget_field_types
                    .entry(field_type.clone().unwrap_or_else(|| "Unknown".to_string()))
                    .or_insert(0) += 1;

                if is_hidden_or_noview {
                    filtered_hidden_widgets += 1;
                    continue;
                }

                pages_with_active_widgets
                    .entry(page_index)
                    .or_insert_with(|| page_tabs.clone());

                let mut parent_chain_error = None;
                let tu_state = match inherited_field_key(doc, annot_id, annot_dict, b"TU") {
                    InheritedLookup::Found(obj) => text_value(Some(obj)).0,
                    InheritedLookup::Missing => AccessibilityTextState::Missing,
                    InheritedLookup::Cycle(id) => {
                        parent_chain_error = Some(format!(
                            "Form field /Parent cycle detected at {}",
                            object_id_string(id)
                        ));
                        AccessibilityTextState::Invalid
                    }
                    InheritedLookup::DepthExceeded => {
                        parent_depth_truncated = true;
                        let warn = format!(
                            "Form field /Parent chain exceeds depth limit {MAX_FORM_FIELD_DEPTH}"
                        );
                        if !warnings.contains(&warn) {
                            warnings.push(warn.clone());
                        }
                        parent_chain_error = Some(warn);
                        AccessibilityTextState::Invalid
                    }
                    InheritedLookup::Malformed => AccessibilityTextState::Invalid,
                };
                let (t_state, t_preview) =
                    match inherited_field_key(doc, annot_id, annot_dict, b"T") {
                        InheritedLookup::Found(obj) => text_value(Some(obj)),
                        InheritedLookup::Missing => (AccessibilityTextState::Missing, None),
                        InheritedLookup::Cycle(id) => {
                            if parent_chain_error.is_none() {
                                parent_chain_error = Some(format!(
                                    "Form field /Parent cycle detected at {}",
                                    object_id_string(id)
                                ));
                            }
                            (AccessibilityTextState::Invalid, None)
                        }
                        InheritedLookup::DepthExceeded => {
                            parent_depth_truncated = true;
                            let warn = format!(
                                "Form field /Parent chain exceeds depth limit {MAX_FORM_FIELD_DEPTH}"
                            );
                            if !warnings.contains(&warn) {
                                warnings.push(warn.clone());
                            }
                            if parent_chain_error.is_none() {
                                parent_chain_error = Some(warn);
                            }
                            (AccessibilityTextState::Invalid, None)
                        }
                        InheritedLookup::Malformed => (AccessibilityTextState::Invalid, None),
                    };

                active_widgets.push(ScannedWidget {
                    page_index,
                    page_id,
                    object_id: annot_id,
                    struct_parent,
                    field_type,
                    tu_state,
                    t_state,
                    t_preview,
                    parent_chain_error,
                });
            } else {
                non_widget_total += 1;
                *non_widget_subtypes.entry(subtype.clone()).or_insert(0) += 1;
                if subtype == "Popup" {
                    filtered_popup += 1;
                    continue;
                }
                if is_hidden_or_noview {
                    filtered_hidden_non_widget += 1;
                    continue;
                }

                pages_with_active_non_widget
                    .entry(page_index)
                    .or_insert_with(|| page_tabs.clone());

                let contents_obj = annot_dict
                    .get(b"Contents")
                    .ok()
                    .and_then(|obj| resolve_object_chain(doc, obj));
                let (contents_state, contents_preview) = text_value(contents_obj);
                active_annots.push(ScannedAnnot {
                    page_index,
                    page_id,
                    object_id: annot_id,
                    subtype,
                    struct_parent,
                    contents_state,
                    contents_preview,
                });
            }
        }
    }

    let acroform = scan_acroform(doc, catalog, started);
    for warn in acroform.warnings {
        if !warnings.contains(&warn) {
            warnings.push(warn);
        }
    }
    let forms_truncated = annots_truncated || acroform.truncated;
    let truncated = forms_truncated || parent_depth_truncated;

    let xfa_mode = if !acroform.has_xfa {
        XfaMode::None
    } else if acroform.field_count == 0 && total_widgets == 0 {
        XfaMode::PureXfa
    } else {
        XfaMode::HybridXfa
    };

    // -----------------------------------------------------------------------
    // Annotation checks (non-Widget)
    // -----------------------------------------------------------------------
    let annot_checks_truncated = annots_truncated;
    let annot_assoc_truncated = annots_truncated || structure_truncated || parent_tree.truncated;

    // 1. annotations.inventory
    let mut annot_inventory_evidence = malformed_annot_evidence.clone();
    let annot_inventory_result = if annot_checks_truncated {
        incomplete_ids.push("annotations.inventory".to_string());
        AccessibilityCheckResult::Indeterminate
    } else if !malformed_annot_evidence.is_empty() {
        AccessibilityCheckResult::Fail
    } else if non_widget_total == 0 {
        push_bounded(
            &mut annot_inventory_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/Annots"),
                "No non-Widget annotations found",
                None,
            ),
        );
        AccessibilityCheckResult::NotApplicable
    } else {
        let subtype_summary = non_widget_subtypes
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", ");
        push_bounded(
            &mut annot_inventory_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/Annots"),
                format!(
                    "Non-Widget annotations: {} total ({} active, {} Popup filtered, {} Hidden/NoView filtered)",
                    non_widget_total,
                    active_annots.len(),
                    filtered_popup,
                    filtered_hidden_non_widget
                ),
                Some(subtype_summary),
            ),
        );
        AccessibilityCheckResult::Pass
    };

    // 2. annotations.structure-association
    let mut annot_assoc_evidence: Vec<AccessibilityEvidence> = Vec::new();
    let annot_assoc_result = if active_annots.is_empty() && !annot_assoc_truncated {
        // Still check if there are orphan non-Widget OBJRs pointing to non-Widget annotations.
        check_orphan_objrs(
            doc,
            structure_index,
            parent_tree,
            false,
            &mut annot_assoc_evidence,
        );
        if annot_assoc_evidence.is_empty() {
            AccessibilityCheckResult::NotApplicable
        } else {
            AccessibilityCheckResult::Fail
        }
    } else if annot_assoc_truncated {
        incomplete_ids.push("annotations.structure-association".to_string());
        AccessibilityCheckResult::Indeterminate
    } else if !has_structure_tree {
        push_bounded(
            &mut annot_assoc_evidence,
            make_evidence(
                Some(active_annots[0].page_index),
                active_annots[0].object_id,
                None,
                Some("/StructParent"),
                format!(
                    "{} active non-Widget annotation(s) cannot be associated with structure because StructTreeRoot is missing",
                    active_annots.len()
                ),
                None,
            ),
        );
        AccessibilityCheckResult::Fail
    } else {
        for annot in &active_annots {
            let expected_role = if annot.subtype == "Link" {
                "Link"
            } else {
                "Annot"
            };
            verify_annot_or_widget_association(
                annot.page_index,
                annot.page_id,
                annot.object_id,
                &annot.subtype,
                annot.struct_parent,
                expected_role,
                structure_index,
                parent_tree,
                &mut annot_assoc_evidence,
            );
        }
        check_orphan_objrs(
            doc,
            structure_index,
            parent_tree,
            false,
            &mut annot_assoc_evidence,
        );
        if annot_assoc_evidence.is_empty() {
            AccessibilityCheckResult::Pass
        } else {
            AccessibilityCheckResult::Fail
        }
    };

    // 3. annotations.alternative-description
    let mut annot_alt_evidence: Vec<AccessibilityEvidence> = Vec::new();
    let annot_alt_result = if annot_checks_truncated {
        incomplete_ids.push("annotations.alternative-description".to_string());
        AccessibilityCheckResult::Indeterminate
    } else if active_annots.is_empty() {
        AccessibilityCheckResult::NotApplicable
    } else {
        for annot in &active_annots {
            if has_nonempty_text(annot.contents_state) {
                continue;
            }
            // Also check associated StructElem /Alt (via StructParent -> ParentTree or OBJR).
            let struct_alt_present =
                linked_struct_elem_alt_present(annot, structure_index, parent_tree);
            if struct_alt_present {
                continue;
            }
            let detail = match annot.contents_state {
                AccessibilityTextState::Missing => "missing /Contents and associated /Alt",
                AccessibilityTextState::Empty => "empty /Contents and missing associated /Alt",
                AccessibilityTextState::WhitespaceOnly => {
                    "whitespace-only /Contents and missing associated /Alt"
                }
                AccessibilityTextState::Invalid => {
                    "invalid or oversized /Contents and missing associated /Alt"
                }
                AccessibilityTextState::Present => continue,
            };
            push_bounded(
                &mut annot_alt_evidence,
                make_evidence(
                    Some(annot.page_index),
                    annot.object_id,
                    None,
                    Some("/Contents"),
                    format!(
                        "{} annotation on page {} has {}",
                        annot.subtype,
                        annot.page_index + 1,
                        detail
                    ),
                    annot.contents_preview.clone(),
                ),
            );
        }
        if annot_alt_evidence.is_empty() {
            AccessibilityCheckResult::Pass
        } else {
            AccessibilityCheckResult::Fail
        }
    };

    // 4. annotations.tab-order
    let mut annot_tabs_evidence: Vec<AccessibilityEvidence> = Vec::new();
    let annot_tabs_result = if annot_checks_truncated {
        incomplete_ids.push("annotations.tab-order".to_string());
        AccessibilityCheckResult::Indeterminate
    } else if pages_with_active_non_widget.is_empty() {
        AccessibilityCheckResult::NotApplicable
    } else {
        for (&page_index, tabs) in &pages_with_active_non_widget {
            if tabs.as_deref() != Some("S") {
                let actual = tabs.as_deref().unwrap_or("missing");
                push_bounded(
                    &mut annot_tabs_evidence,
                    make_evidence(
                        Some(page_index),
                        None,
                        None,
                        Some("/Tabs"),
                        format!(
                            "Page {} contains active non-Widget annotations but /Tabs is not /S (found: {})",
                            page_index + 1,
                            actual
                        ),
                        Some(actual.to_string()),
                    ),
                );
            }
        }
        if annot_tabs_evidence.is_empty() {
            AccessibilityCheckResult::Pass
        } else {
            AccessibilityCheckResult::Fail
        }
    };

    let annotation_checks = vec![
        check(
            "annotations.inventory",
            "Annotation inventory",
            "annotations",
            annot_inventory_result,
            AccessibilitySeverity::Info,
            AccessibilityAutomation::Machine,
            annot_inventory_evidence,
            vec![standard("ISO 32000-1 / ISO 32000-2", "12.5")],
            vec![
                "Annotation inventory confirms structural readability only, not accessibility or PDF/UA conformance".to_string(),
                "Popup, Hidden (F&2), and NoView (F&32) annotations are filtered from structural and alternative-description requirements".to_string(),
            ],
        ),
        check(
            "annotations.structure-association",
            "Annotation structure associations",
            "annotations",
            annot_assoc_result,
            AccessibilitySeverity::Major,
            AccessibilityAutomation::Machine,
            annot_assoc_evidence,
            vec![
                standard("ISO 14289-1:2014", "7.18.1, 7.18.5"),
                standard("Matterhorn Protocol 1.1", "28-002, 28-003"),
            ],
            vec![
                "Verifies non-Widget /StructParent -> ParentTree -> StructElem (Link/Annot) -> OBJR linkage".to_string(),
            ],
        ),
        check(
            "annotations.alternative-description",
            "Annotation alternative descriptions",
            "annotations",
            annot_alt_result,
            AccessibilitySeverity::Major,
            AccessibilityAutomation::Mixed,
            annot_alt_evidence,
            vec![
                standard("ISO 14289-1:2014", "7.18.1, 7.18.5"),
                standard("Matterhorn Protocol 1.1", "28-001, 28-008"),
            ],
            vec![
                "Checks presence of non-empty /Contents or associated StructElem /Alt; link purpose and description quality require human review".to_string(),
            ],
        ),
        check(
            "annotations.tab-order",
            "Page annotation tab order",
            "annotations",
            annot_tabs_result,
            AccessibilitySeverity::Major,
            AccessibilityAutomation::Machine,
            annot_tabs_evidence,
            vec![
                standard("ISO 14289-1:2014", "7.18.3"),
                standard("Matterhorn Protocol 1.1", "28-004"),
            ],
            Vec::new(),
        ),
    ];

    // -----------------------------------------------------------------------
    // Form checks (/AcroForm + Widget annotations + XFA distinction)
    // -----------------------------------------------------------------------
    let form_assoc_truncated = forms_truncated || structure_truncated || parent_tree.truncated;

    // 1. forms.inventory
    let mut form_inventory_evidence = acroform.findings.clone();
    let form_inventory_result = if xfa_mode == XfaMode::PureXfa {
        incomplete_ids.push("forms.inventory".to_string());
        push_bounded(
            &mut form_inventory_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/XFA"),
                "Dynamic XFA form detected (/AcroForm /XFA without AcroForm fields or widgets); XFA form accessibility semantics are not supported by this audit",
                Some("xfa_only".to_string()),
            ),
        );
        AccessibilityCheckResult::Indeterminate
    } else if xfa_mode == XfaMode::HybridXfa {
        incomplete_ids.push("forms.inventory".to_string());
        push_bounded(
            &mut form_inventory_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/XFA"),
                format!(
                    "Hybrid XFA + AcroForm detected (AcroForm fields: {}, widgets: {} total / {} active / {} hidden); XFA template semantics are not audited",
                    acroform.field_count,
                    total_widgets,
                    active_widgets.len(),
                    filtered_hidden_widgets
                ),
                Some("hybrid_xfa".to_string()),
            ),
        );
        AccessibilityCheckResult::Indeterminate
    } else if forms_truncated {
        incomplete_ids.push("forms.inventory".to_string());
        AccessibilityCheckResult::Indeterminate
    } else if !acroform.findings.is_empty() {
        AccessibilityCheckResult::Fail
    } else if !acroform.has_acroform && total_widgets == 0 {
        push_bounded(
            &mut form_inventory_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/AcroForm"),
                "No AcroForm dictionary or Widget annotations found",
                None,
            ),
        );
        AccessibilityCheckResult::NotApplicable
    } else if !acroform.has_acroform && total_widgets > 0 {
        push_bounded(
            &mut form_inventory_evidence,
            make_evidence(
                active_widgets.first().map(|w| w.page_index),
                active_widgets.first().and_then(|w| w.object_id),
                None,
                Some("/AcroForm"),
                format!(
                    "{} Widget annotation(s) found on pages without a Catalog /AcroForm dictionary",
                    total_widgets
                ),
                None,
            ),
        );
        AccessibilityCheckResult::Warning
    } else if acroform.field_count == 0 && total_widgets == 0 {
        push_bounded(
            &mut form_inventory_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/AcroForm"),
                "Catalog /AcroForm is present with no fields or page Widget annotations",
                None,
            ),
        );
        AccessibilityCheckResult::NotApplicable
    } else {
        let types_summary = widget_field_types
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", ");
        push_bounded(
            &mut form_inventory_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/AcroForm"),
                format!(
                    "AcroForm fields: {}; Widget annotations: {} total ({} active, {} Hidden/NoView filtered)",
                    acroform.field_count,
                    total_widgets,
                    active_widgets.len(),
                    filtered_hidden_widgets
                ),
                if types_summary.is_empty() {
                    None
                } else {
                    Some(types_summary)
                },
            ),
        );
        AccessibilityCheckResult::Pass
    };

    // 2. forms.widget-association
    let mut form_assoc_evidence: Vec<AccessibilityEvidence> = Vec::new();
    let form_assoc_result = if xfa_mode == XfaMode::PureXfa {
        incomplete_ids.push("forms.widget-association".to_string());
        push_bounded(
            &mut form_assoc_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/XFA"),
                "Dynamic XFA form widgets cannot be audited for PDF structure association",
                None,
            ),
        );
        AccessibilityCheckResult::Indeterminate
    } else if form_assoc_truncated {
        incomplete_ids.push("forms.widget-association".to_string());
        AccessibilityCheckResult::Indeterminate
    } else if active_widgets.is_empty() {
        check_orphan_objrs(
            doc,
            structure_index,
            parent_tree,
            true,
            &mut form_assoc_evidence,
        );
        if form_assoc_evidence.is_empty() {
            AccessibilityCheckResult::NotApplicable
        } else {
            AccessibilityCheckResult::Fail
        }
    } else if !has_structure_tree {
        push_bounded(
            &mut form_assoc_evidence,
            make_evidence(
                Some(active_widgets[0].page_index),
                active_widgets[0].object_id,
                None,
                Some("/StructParent"),
                format!(
                    "{} active Widget annotation(s) cannot be associated with Form structure because StructTreeRoot is missing",
                    active_widgets.len()
                ),
                None,
            ),
        );
        AccessibilityCheckResult::Fail
    } else {
        for widget in &active_widgets {
            verify_annot_or_widget_association(
                widget.page_index,
                widget.page_id,
                widget.object_id,
                "Widget",
                widget.struct_parent,
                "Form",
                structure_index,
                parent_tree,
                &mut form_assoc_evidence,
            );
        }
        check_orphan_objrs(
            doc,
            structure_index,
            parent_tree,
            true,
            &mut form_assoc_evidence,
        );
        if form_assoc_evidence.is_empty() {
            AccessibilityCheckResult::Pass
        } else {
            AccessibilityCheckResult::Fail
        }
    };

    // 3. forms.accessible-name (/TU vs /T-only)
    let mut form_name_evidence: Vec<AccessibilityEvidence> = Vec::new();
    let form_name_result = if xfa_mode == XfaMode::PureXfa {
        incomplete_ids.push("forms.accessible-name".to_string());
        push_bounded(
            &mut form_name_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/XFA"),
                "Dynamic XFA form accessible names cannot be audited",
                None,
            ),
        );
        AccessibilityCheckResult::Indeterminate
    } else if forms_truncated || parent_depth_truncated {
        incomplete_ids.push("forms.accessible-name".to_string());
        AccessibilityCheckResult::Indeterminate
    } else if active_widgets.is_empty() {
        AccessibilityCheckResult::NotApplicable
    } else {
        for widget in &active_widgets {
            if let Some(chain_err) = &widget.parent_chain_error {
                push_bounded(
                    &mut form_name_evidence,
                    make_evidence(
                        Some(widget.page_index),
                        widget.object_id,
                        None,
                        Some("/Parent"),
                        format!("Widget on page {}: {}", widget.page_index + 1, chain_err),
                        None,
                    ),
                );
                continue;
            }
            if has_nonempty_text(widget.tu_state) {
                continue;
            }
            let ft_label = widget.field_type.as_deref().unwrap_or("Widget");
            if widget.tu_state == AccessibilityTextState::Invalid {
                push_bounded(
                    &mut form_name_evidence,
                    make_evidence(
                        Some(widget.page_index),
                        widget.object_id,
                        None,
                        Some("/TU"),
                        format!(
                            "Form {} widget on page {} has an invalid or oversized /TU accessible name",
                            ft_label,
                            widget.page_index + 1
                        ),
                        widget.t_preview.clone(),
                    ),
                );
            } else if has_nonempty_text(widget.t_state) {
                push_bounded(
                    &mut form_name_evidence,
                    make_evidence(
                        Some(widget.page_index),
                        widget.object_id,
                        None,
                        Some("/TU"),
                        format!(
                            "Form {} widget on page {} is missing /TU accessible name ({:?}); only internal /T field name is present",
                            ft_label,
                            widget.page_index + 1,
                            widget.tu_state
                        ),
                        widget.t_preview.clone(),
                    ),
                );
            } else {
                push_bounded(
                    &mut form_name_evidence,
                    make_evidence(
                        Some(widget.page_index),
                        widget.object_id,
                        None,
                        Some("/TU"),
                        format!(
                            "Form {} widget on page {} has neither a valid /TU accessible name ({:?}) nor a /T field name ({:?})",
                            ft_label,
                            widget.page_index + 1,
                            widget.tu_state,
                            widget.t_state
                        ),
                        None,
                    ),
                );
            }
        }
        if form_name_evidence.is_empty() {
            AccessibilityCheckResult::Pass
        } else {
            AccessibilityCheckResult::Fail
        }
    };

    // 4. forms.tab-order
    let mut form_tabs_evidence: Vec<AccessibilityEvidence> = Vec::new();
    let form_tabs_result = if xfa_mode == XfaMode::PureXfa {
        incomplete_ids.push("forms.tab-order".to_string());
        push_bounded(
            &mut form_tabs_evidence,
            make_evidence(
                None,
                None,
                None,
                Some("/XFA"),
                "Dynamic XFA form page tab order cannot be audited",
                None,
            ),
        );
        AccessibilityCheckResult::Indeterminate
    } else if forms_truncated {
        incomplete_ids.push("forms.tab-order".to_string());
        AccessibilityCheckResult::Indeterminate
    } else if pages_with_active_widgets.is_empty() {
        AccessibilityCheckResult::NotApplicable
    } else {
        for (&page_index, tabs) in &pages_with_active_widgets {
            if tabs.as_deref() != Some("S") {
                let actual = tabs.as_deref().unwrap_or("missing");
                push_bounded(
                    &mut form_tabs_evidence,
                    make_evidence(
                        Some(page_index),
                        None,
                        None,
                        Some("/Tabs"),
                        format!(
                            "Page {} contains active form widgets but /Tabs is not /S (found: {})",
                            page_index + 1,
                            actual
                        ),
                        Some(actual.to_string()),
                    ),
                );
            }
        }
        if form_tabs_evidence.is_empty() {
            AccessibilityCheckResult::Pass
        } else {
            AccessibilityCheckResult::Fail
        }
    };

    let form_checks = vec![
        check(
            "forms.inventory",
            "Interactive form inventory",
            "forms",
            form_inventory_result,
            if xfa_mode != XfaMode::None {
                AccessibilitySeverity::Major
            } else {
                AccessibilitySeverity::Info
            },
            AccessibilityAutomation::Machine,
            form_inventory_evidence,
            vec![standard("ISO 32000-1 / ISO 32000-2", "12.7")],
            vec![
                "Distinguishes AcroForm, hybrid XFA+AcroForm, and dynamic XFA; XFA semantics are outside implemented machine checks".to_string(),
                "Hidden (F&2) and NoView (F&32) widgets are filtered from interactive requirements".to_string(),
            ],
        ),
        check(
            "forms.widget-association",
            "Form widget structure associations",
            "forms",
            form_assoc_result,
            AccessibilitySeverity::Major,
            AccessibilityAutomation::Machine,
            form_assoc_evidence,
            vec![
                standard("ISO 14289-1:2014", "7.18.4"),
                standard("Matterhorn Protocol 1.1", "28-003"),
            ],
            vec![
                "Verifies Widget /StructParent -> ParentTree -> Form StructElem -> OBJR linkage".to_string(),
            ],
        ),
        check(
            "forms.accessible-name",
            "Form accessible names",
            "forms",
            form_name_result,
            AccessibilitySeverity::Major,
            AccessibilityAutomation::Mixed,
            form_name_evidence,
            vec![
                standard("ISO 14289-1:2014", "7.18.4"),
                standard("Matterhorn Protocol 1.1", "28-010"),
            ],
            vec![
                "Internal field name /T is supplemental evidence and does not satisfy the /TU accessible-name check".to_string(),
                "Form instructions, error handling, and keyboard usability require human review".to_string(),
            ],
        ),
        check(
            "forms.tab-order",
            "Form page tab order",
            "forms",
            form_tabs_result,
            AccessibilitySeverity::Major,
            AccessibilityAutomation::Machine,
            form_tabs_evidence,
            vec![
                standard("ISO 14289-1:2014", "7.18.3"),
                standard("Matterhorn Protocol 1.1", "28-004"),
            ],
            Vec::new(),
        ),
    ];

    SemanticsAudit {
        annotation_checks,
        form_checks,
        truncated,
        incomplete_ids,
        warnings,
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_annot_or_widget_association(
    page_index: u32,
    page_id: ObjectId,
    object_id: Option<ObjectId>,
    subtype: &str,
    struct_parent: Option<Result<i64, ()>>,
    expected_role: &str,
    structure_index: &StructureAuditIndex,
    parent_tree: &ParentTreeInspection,
    findings: &mut Vec<AccessibilityEvidence>,
) {
    let Some(annot_id) = object_id else {
        push_bounded(
            findings,
            make_evidence(
                Some(page_index),
                None,
                None,
                Some("/Annots"),
                format!(
                    "{} annotation on page {} is a direct dictionary and cannot be referenced by an OBJR",
                    subtype,
                    page_index + 1
                ),
                None,
            ),
        );
        return;
    };

    let key = match struct_parent {
        Some(Ok(key)) => key,
        Some(Err(())) => {
            push_bounded(
                findings,
                make_evidence(
                    Some(page_index),
                    Some(annot_id),
                    None,
                    Some("/StructParent"),
                    format!(
                        "{} annotation on page {} has an invalid /StructParent value",
                        subtype,
                        page_index + 1
                    ),
                    None,
                ),
            );
            return;
        }
        None => {
            push_bounded(
                findings,
                make_evidence(
                    Some(page_index),
                    Some(annot_id),
                    None,
                    Some("/StructParent"),
                    format!(
                        "{} annotation on page {} is missing /StructParent",
                        subtype,
                        page_index + 1
                    ),
                    None,
                ),
            );
            return;
        }
    };

    let elem_id = match parent_tree.entries.get(&key) {
        Some(ParentTreeEntry::StructElem(id)) => *id,
        Some(_) => {
            push_bounded(
                findings,
                make_evidence(
                    Some(page_index),
                    Some(annot_id),
                    None,
                    Some("/StructParent"),
                    format!(
                        "{} annotation on page {} /StructParent key {} does not resolve to a StructElem in ParentTree",
                        subtype,
                        page_index + 1,
                        key
                    ),
                    Some(key.to_string()),
                ),
            );
            return;
        }
        None => {
            push_bounded(
                findings,
                make_evidence(
                    Some(page_index),
                    Some(annot_id),
                    None,
                    Some("/StructParent"),
                    format!(
                        "{} annotation on page {} /StructParent key {} has no ParentTree entry",
                        subtype,
                        page_index + 1,
                        key
                    ),
                    Some(key.to_string()),
                ),
            );
            return;
        }
    };

    let Some(elem_info) = structure_index.elements_by_id.get(&elem_id) else {
        push_bounded(
            findings,
            make_evidence(
                Some(page_index),
                Some(annot_id),
                None,
                Some("/StructParent"),
                format!(
                    "{} annotation on page {} ParentTree[{}] points to {}, which is not reachable from StructTreeRoot",
                    subtype,
                    page_index + 1,
                    key,
                    object_id_string(elem_id)
                ),
                Some(object_id_string(elem_id)),
            ),
        );
        return;
    };

    if elem_info.mapped_type.as_deref() != Some(expected_role) {
        let actual_role = elem_info
            .mapped_type
            .as_deref()
            .or(elem_info.raw_type.as_deref())
            .unwrap_or("unknown");
        push_bounded(
            findings,
            make_evidence(
                Some(page_index),
                Some(annot_id),
                Some(&elem_info.path),
                Some("/S"),
                format!(
                    "{} annotation on page {} is linked to role /{} instead of expected /{}",
                    subtype,
                    page_index + 1,
                    actual_role,
                    expected_role
                ),
                Some(actual_role.to_string()),
            ),
        );
    }

    let objrs = structure_index.objr_by_target.get(&annot_id);
    let matching_objr = objrs
        .into_iter()
        .flatten()
        .find(|objr| objr.owner_elem_id == Some(elem_id));
    match matching_objr {
        Some(objr) => {
            let effective_pg = objr.objr_page_id.or(objr.owner_page_id);
            if let Some(pg) = effective_pg {
                if pg != page_id {
                    push_bounded(
                        findings,
                        make_evidence(
                            Some(page_index),
                            Some(annot_id),
                            Some(&objr.owner_path),
                            Some("/Pg"),
                            format!(
                                "{} annotation OBJR on page {} references a different page object {}",
                                subtype,
                                page_index + 1,
                                object_id_string(pg)
                            ),
                            Some(object_id_string(pg)),
                        ),
                    );
                }
            }
        }
        None => {
            push_bounded(
                findings,
                make_evidence(
                    Some(page_index),
                    Some(annot_id),
                    Some(&elem_info.path),
                    Some("OBJR"),
                    format!(
                        "{} annotation on page {} ({}) is not referenced by an OBJR child of its ParentTree StructElem {}",
                        subtype,
                        page_index + 1,
                        object_id_string(annot_id),
                        object_id_string(elem_id)
                    ),
                    Some(object_id_string(elem_id)),
                ),
            );
        }
    }
}

fn linked_struct_elem_alt_present(
    annot: &ScannedAnnot,
    structure_index: &StructureAuditIndex,
    parent_tree: &ParentTreeInspection,
) -> bool {
    if let Some(Ok(key)) = annot.struct_parent {
        if let Some(ParentTreeEntry::StructElem(elem_id)) = parent_tree.entries.get(&key) {
            if let Some(elem) = structure_index.elements_by_id.get(elem_id) {
                if has_nonempty_text(elem.alt_text_state) {
                    return true;
                }
            }
        }
    }
    if let Some(annot_id) = annot.object_id {
        if let Some(objrs) = structure_index.objr_by_target.get(&annot_id) {
            if objrs
                .iter()
                .any(|objr| has_nonempty_text(objr.owner_alt_state))
            {
                return true;
            }
        }
    }
    false
}

fn check_orphan_objrs(
    doc: &Document,
    structure_index: &StructureAuditIndex,
    parent_tree: &ParentTreeInspection,
    widgets_only: bool,
    findings: &mut Vec<AccessibilityEvidence>,
) {
    let page_indices: std::collections::HashMap<ObjectId, u32> = doc
        .get_pages()
        .into_iter()
        .filter_map(|(num, id)| num.checked_sub(1).map(|idx| (id, idx)))
        .collect();
    for objr in &structure_index.all_objrs {
        let Some(target_dict) = doc
            .get_object(objr.target_obj_id)
            .ok()
            .and_then(|obj| direct_dictionary(doc, obj))
        else {
            continue;
        };
        let Some(subtype) = name_value(target_dict.get(b"Subtype").ok()) else {
            continue;
        };
        let is_widget = subtype == "Widget";
        if is_widget != widgets_only {
            continue;
        }
        if !is_widget && subtype == "Popup" {
            continue;
        }
        let flags = target_dict
            .get(b"F")
            .ok()
            .and_then(|obj| resolve_object_chain(doc, obj))
            .and_then(|obj| obj.as_i64().ok())
            .unwrap_or(0);
        if (flags & (ANNOT_FLAG_HIDDEN | ANNOT_FLAG_NOVIEW)) != 0 {
            continue;
        }
        let page_index = objr
            .objr_page_id
            .or(objr.owner_page_id)
            .and_then(|pg| page_indices.get(&pg).copied());
        let sp_key = target_dict
            .get(b"StructParent")
            .ok()
            .and_then(|obj| resolve_object_chain(doc, obj))
            .and_then(|obj| obj.as_i64().ok())
            .filter(|&k| k >= 0);
        let back_matches = sp_key
            .and_then(|key| parent_tree.entries.get(&key))
            .is_some_and(|entry| match entry {
                ParentTreeEntry::StructElem(id) => Some(*id) == objr.owner_elem_id,
                _ => false,
            });
        if !back_matches {
            push_bounded(
                findings,
                make_evidence(
                    page_index,
                    Some(objr.target_obj_id),
                    Some(&objr.owner_path),
                    Some("OBJR"),
                    format!(
                        "OBJR references {} {} without a matching /StructParent -> ParentTree back-link to its StructElem",
                        subtype,
                        object_id_string(objr.target_obj_id)
                    ),
                    Some(object_id_string(objr.target_obj_id)),
                ),
            );
        }
    }
}
