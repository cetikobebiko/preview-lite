//! Otomatik etiketleme testleri: gerçek PDFium ile, corpus ve Prompt 13 fixture'ları üzerinde.

use super::*;
use crate::document_structure::test_support::{pdf_with, write_temp};
use crate::incremental_save::{RawDocument, RawPage};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use pdfium_render::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/pdf")
        .join(name)
}

fn copy(path: &Path) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("input.pdf");
    std::fs::copy(path, &target).unwrap();
    (dir, target)
}

fn tag(path: &Path, language: Option<&str>) -> Result<(), String> {
    auto_tag_report(
        path.to_string_lossy().to_string(),
        AutoTagRequest {
            language: language.map(str::to_string),
        },
        None,
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// Her sayfanın bitmap'i (annotation ve form dahil), 1.25 ölçekte; en uzun kenar en fazla 1500
/// piksel, böylece 7200 pt'lik sayfa paralel testlerin yanında yüzlerce MB ayırmaz.
fn renders(path: &Path) -> Vec<Vec<u8>> {
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
        let document = pdfium
            .load_pdf_from_file(path, None)
            .map_err(|e| e.to_string())?;
        Ok(document
            .pages()
            .iter()
            .map(|page| {
                let edge = page.width().value.max(page.height().value).max(1.0);
                let config = PdfRenderConfig::new()
                    .scale_page_by_factor((1500.0 / edge).min(1.25))
                    .render_annotations(true)
                    .render_form_data(true);
                page.render_with_config(&config).unwrap().as_raw_bytes()
            })
            .collect())
    })
    .unwrap()
}

/// Sayfa başına (nesne türü, MCID, işaret adları).
fn objects(path: &Path) -> Vec<Vec<(i32, i32, Vec<String>)>> {
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
        let bindings = pdfium.bindings();
        let document = RawDocument::open(bindings, path.to_str().unwrap(), None).unwrap();
        let mut pages = Vec::new();
        for index in 0..u32::from(document.page_count().unwrap()) {
            let page = RawPage::load(&document, index).unwrap();
            let mut out = Vec::new();
            for i in 0..bindings.FPDFPage_CountObjects(page.handle) {
                let object = bindings.FPDFPage_GetObject(page.handle, i);
                let names = (0..bindings.FPDFPageObj_CountMarks(object))
                    .map(|m| {
                        let mark = bindings.FPDFPageObj_GetMark(object, m as _);
                        let mut length = 0;
                        bindings.FPDFPageObjMark_GetName(
                            mark,
                            std::ptr::null_mut(),
                            0,
                            &mut length,
                        );
                        let mut buffer = vec![0u16; (length as usize).div_ceil(2)];
                        bindings.FPDFPageObjMark_GetName(
                            mark,
                            buffer.as_mut_ptr(),
                            length,
                            &mut length,
                        );
                        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
                        String::from_utf16_lossy(&buffer[..end])
                    })
                    .collect();
                out.push((
                    bindings.FPDFPageObj_GetType(object),
                    bindings.FPDFPageObj_GetMarkedContentID(object),
                    names,
                ));
            }
            pages.push(out);
        }
        Ok(pages)
    })
    .unwrap()
}

/// Yapı ağacındaki öğe türlerinin sayısı (lopdf ile).
fn struct_types(document: &Document) -> BTreeMap<String, usize> {
    let mut types = BTreeMap::new();
    for object in document.objects.values() {
        if let Ok(dict) = object.as_dict() {
            if dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"StructElem") {
                let tag =
                    String::from_utf8_lossy(dict.get(b"S").unwrap().as_name().unwrap()).to_string();
                *types.entry(tag).or_default() += 1;
            }
        }
    }
    types
}

fn page_ids(document: &Document) -> Vec<ObjectId> {
    document.get_pages().into_values().collect()
}

/// Etiketlenen PDF'in yapısal tutarlılığı: her MCID tam bir öğede, ParentTree birebir,
/// işaretsiz nesne yok.
fn assert_consistent(path: &Path) {
    let document = Document::load(path).unwrap();
    let catalog = document.catalog().unwrap();
    assert!(catalog.has(b"StructTreeRoot"));
    let mark_info = document
        .dereference(catalog.get(b"MarkInfo").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert!(mark_info.get(b"Marked").unwrap().as_bool().unwrap());
    // MCID → owning elements, from the elements' K arrays.
    let mut owners: BTreeMap<(ObjectId, i64), Vec<ObjectId>> = BTreeMap::new();
    for (id, object) in &document.objects {
        let Ok(dict) = object.as_dict() else { continue };
        if dict.get(b"Type").and_then(Object::as_name).ok() != Some(b"StructElem") {
            continue;
        }
        let Ok(page) = dict.get(b"Pg").and_then(Object::as_reference) else {
            continue;
        };
        if let Ok(Object::Array(kids)) = dict.get(b"K") {
            for kid in kids {
                if let Ok(mcid) = kid.as_i64() {
                    owners.entry((page, mcid)).or_default().push(*id);
                }
            }
        }
    }
    let content = objects(path);
    for (index, page_id) in page_ids(&document).into_iter().enumerate() {
        let page = document.get_dictionary(page_id).unwrap();
        assert_eq!(page.get(b"Tabs").unwrap().as_name().unwrap(), b"S");
        let mcids: BTreeSet<i64> = content[index]
            .iter()
            .filter(|object| object.1 >= 0)
            .map(|object| i64::from(object.1))
            .collect();
        // Every visible object is marked: an MCID or an Artifact.
        for (object_index, (_, mcid, names)) in content[index].iter().enumerate() {
            assert!(
                *mcid >= 0 || names.iter().any(|name| name == "Artifact"),
                "page {index} object {object_index} unmarked: {names:?}"
            );
        }
        for mcid in &mcids {
            assert_eq!(
                owners.get(&(page_id, *mcid)).map(Vec::len),
                Some(1),
                "page {index} MCID {mcid} must belong to exactly one element"
            );
        }
        let owned_here = owners.keys().filter(|(page, _)| *page == page_id).count();
        assert_eq!(
            owned_here,
            mcids.len(),
            "page {index}: elements claim MCIDs the content lacks"
        );
        if mcids.is_empty() {
            continue;
        }
        let key = page.get(b"StructParents").unwrap().as_i64().unwrap();
        let root = document
            .dereference(catalog.get(b"StructTreeRoot").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let tree = document
            .dereference(root.get(b"ParentTree").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        let nums = tree.get(b"Nums").unwrap().as_array().unwrap();
        let entry = nums
            .chunks(2)
            .find(|pair| pair[0].as_i64().unwrap() == key)
            .map(|pair| {
                document
                    .dereference(&pair[1])
                    .unwrap()
                    .1
                    .as_array()
                    .unwrap()
                    .clone()
            })
            .unwrap();
        assert_eq!(entry.len(), mcids.len());
        for (mcid, parent) in entry.iter().enumerate() {
            assert_eq!(
                parent.as_reference().unwrap(),
                owners[&(page_id, mcid as i64)][0],
                "ParentTree entry for MCID {mcid} on page {index}"
            );
        }
    }
}

#[test]
fn untagged_mixed_fixture_gets_a_consistent_tree_and_looks_the_same() {
    let (_dir, path) = copy(&fixture("a11y-untagged-mixed.pdf"));
    let original = std::fs::read(&path).unwrap();
    let before = renders(&path);
    let objects_before = objects(&path);
    tag(&path, None).unwrap();

    // One incremental update: the original bytes are a prefix of the result.
    let tagged = std::fs::read(&path).unwrap();
    assert!(tagged.starts_with(&original));
    assert_eq!(renders(&path), before, "appearance must not change");
    let objects_after = objects(&path);
    assert_eq!(
        objects_after
            .iter()
            .map(|page| page.iter().map(|o| o.0).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
        objects_before
            .iter()
            .map(|page| page.iter().map(|o| o.0).collect::<Vec<_>>())
            .collect::<Vec<_>>(),
    );
    assert_consistent(&path);

    let document = Document::load(&path).unwrap();
    let types = struct_types(&document);
    for tag in [
        "Document", "H1", "P", "L", "LI", "LBody", "Table", "TR", "TH", "TD", "Figure", "Link",
        "Form", "Annot",
    ] {
        assert!(types.contains_key(tag), "missing {tag}: {types:?}");
    }
    // Figures carry no alt text: it is never invented.
    for object in document.objects.values() {
        if let Ok(dict) = object.as_dict() {
            if dict.get(b"S").and_then(Object::as_name).ok() == Some(b"Figure") {
                assert!(!dict.has(b"Alt"));
            }
        }
    }
    assert_eq!(
        types["LI"], 2,
        "each bullet line is its own list item: {types:?}"
    );
    assert_eq!(types["TH"], 3, "{types:?}");
    let catalog = document.catalog().unwrap();
    assert!(!catalog.has(b"Lang"), "language is never guessed");
    let preferences = document
        .dereference(catalog.get(b"ViewerPreferences").unwrap())
        .unwrap()
        .1
        .as_dict()
        .unwrap();
    assert!(preferences
        .get(b"DisplayDocTitle")
        .unwrap()
        .as_bool()
        .unwrap());

    // Header, page numbers and vector shapes are artifacts; the text after them is content.
    let pages = objects(&path);
    let first = &pages[0];
    assert_eq!(first[0].1, -1, "repeated header is an artifact");
    assert!(first[0].2.iter().any(|name| name == "Artifact"));
    assert_eq!(first.last().unwrap().1, -1, "page number is an artifact");
    assert!(
        first[1].1 >= 0 && first[1].2 == ["H1"],
        "heading: {:?}",
        first[1]
    );

    // The annotations are tied into the tree.
    for page_id in page_ids(&document) {
        let page = document.get_dictionary(page_id).unwrap();
        if let Ok(annots) = page.get(b"Annots").and_then(Object::as_array) {
            for annot in annots {
                let annot = document.dereference(annot).unwrap().1.as_dict().unwrap();
                assert!(annot.has(b"StructParent"));
            }
        }
    }

    // The basic audit now sees a structure tree; figures still need human review.
    let audit = crate::a11y::audit_accessibility_document(&document);
    let result = |id: &str| {
        audit
            .checks
            .iter()
            .find(|check| check.id == id)
            .unwrap()
            .result
    };
    assert_eq!(
        result("tagging.structure-tree-root"),
        crate::a11y::AccessibilityCheckResult::Pass
    );
    assert_eq!(
        result("tagging.mark-info"),
        crate::a11y::AccessibilityCheckResult::Pass
    );
    assert_eq!(
        result("structure.parent-tree"),
        crate::a11y::AccessibilityCheckResult::Pass
    );
    assert_eq!(
        result("structure.figure-alternative-description"),
        crate::a11y::AccessibilityCheckResult::Fail
    );
}

#[test]
fn rotated_cropped_page_with_form_xobject_and_inline_image_is_tagged_without_visual_change() {
    let (_dir, path) = copy(&fixture("a11y-untagged-mixed.pdf"));
    let before = renders(&path);
    tag(&path, Some("tr")).unwrap();
    assert_eq!(renders(&path)[2], before[2]);
    let pages = objects(&path);
    // Page 3: text, Form XObject (holds text → P), image XObject, inline image.
    let kinds: Vec<(i32, bool)> = pages[2].iter().map(|o| (o.0, o.1 >= 0)).collect();
    assert_eq!(
        kinds,
        vec![(1, true), (5, true), (3, true), (3, true), (1, true)]
    );
    assert_eq!(pages[2][1].2, ["P"]);
    assert_eq!(pages[2][2].2, ["Figure"]);
    assert_eq!(pages[2][3].2, ["Figure"]);
    let document = Document::load(&path).unwrap();
    assert_eq!(
        document
            .catalog()
            .unwrap()
            .get(b"Lang")
            .unwrap()
            .as_str()
            .unwrap(),
        b"tr"
    );
}

#[test]
fn corpus_fixtures_are_tagged_with_identical_renders() {
    for name in [
        "ai-text-rich.pdf",
        "release-smoke.pdf",
        "reorder-rich.pdf",
        "reorder-with-form.pdf",
        "annotations.pdf",
        "three-distinct-pages.pdf",
        "minimal.pdf",
        "large-page-dimensions.pdf",
        "scanned-turkish.pdf",
    ] {
        let (_dir, path) = copy(&fixture(name));
        let before = renders(&path);
        tag(&path, None).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(renders(&path), before, "{name}: appearance changed");
        assert_consistent(&path);
    }
}

#[test]
fn page_mark_artifacts_are_kept_and_everything_else_is_tagged() {
    let (_dir, path) = copy(&fixture("ai-text-rich.pdf"));
    crate::page_marks::add_page_marks_report(
        path.to_string_lossy().to_string(),
        crate::page_marks::PageMarkOp::HeaderFooter {
            spec: crate::page_marks::HeaderFooterSpec {
                texts: ["Üst bilgi", "", "", "", "<<page>>", ""]
                    .iter()
                    .map(|t| t.to_string())
                    .collect(),
                font_size: 10.0,
                color: "#000000".to_string(),
                margins: [36.0, 36.0, 72.0, 72.0],
                start_number: 1,
                date: crate::page_marks::MarkDate {
                    year: 2026,
                    month: 12,
                    day: 12,
                },
            },
            replace: false,
        },
        vec![],
        None,
    )
    .unwrap();
    let marked = objects(&path);
    let pagination: usize = marked
        .iter()
        .flatten()
        .filter(|o| o.2.iter().any(|name| name == "Artifact"))
        .count();
    assert!(pagination > 0);
    let before = renders(&path);
    tag(&path, None).unwrap();
    assert_eq!(renders(&path), before);
    let after = objects(&path);
    let kept: usize = after
        .iter()
        .flatten()
        .filter(|o| o.1 == -1 && o.2.iter().any(|name| name == "Artifact"))
        .count();
    assert!(kept >= pagination);
    assert!(after
        .iter()
        .flatten()
        .filter(|o| o.0 == 1)
        .any(|o| o.1 >= 0));
    assert_consistent(&path);
}

#[test]
fn searchable_ocr_copy_tags_the_text_and_keeps_the_scan_as_background() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("searchable.pdf");
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
        let words = crate::searchable_pdf::tests::fixture_page_words(pdfium);
        crate::searchable_pdf::write_searchable_copy(
            pdfium,
            &fixture("scanned-turkish.pdf"),
            None,
            &words,
            &path,
        )
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
    })
    .unwrap();
    let before = renders(&path);
    tag(&path, None).unwrap();
    assert_eq!(renders(&path), before);
    let pages = objects(&path);
    // Page 1: the full-page scan under OCR text is an artifact; the invisible words are content.
    let first = &pages[0];
    let image = first.iter().find(|o| o.0 == 3).unwrap();
    assert_eq!(image.1, -1);
    assert!(image.2.iter().any(|name| name == "Artifact"));
    assert!(first.iter().filter(|o| o.0 == 1).all(|o| o.1 >= 0));
    assert_consistent(&path);
}

fn assert_refused(path: &Path, expected: &str) {
    let before = std::fs::read(path).unwrap();
    let error = tag(path, None).unwrap_err();
    assert!(error.contains(expected), "{error}");
    assert_eq!(
        std::fs::read(path).unwrap(),
        before,
        "a refused document must not change"
    );
}

#[test]
fn tagged_partially_tagged_and_encrypted_documents_are_refused_unchanged() {
    let (_dir, tagged) = copy(&fixture("a11y-tagged-simple.pdf"));
    assert_refused(&tagged, "zaten etiketli");

    let marked = pdf_with(1, |document, catalog, _| {
        let info = document.add_object(dictionary! { "Marked" => true });
        document
            .get_dictionary_mut(catalog)
            .unwrap()
            .set("MarkInfo", info);
    });
    let (_dir, marked) = write_temp(&marked);
    assert_refused(&marked, "kısmen etiketli");

    let mcid = pdf_with(1, |document, _, pages| {
        let content = document.add_object(Stream::new(
            dictionary! {},
            b"/P <</MCID 0>> BDC 0 0 10 10 re f EMC".to_vec(),
        ));
        document
            .get_dictionary_mut(pages[0])
            .unwrap()
            .set("Contents", content);
    });
    let (_dir, mcid) = write_temp(&mcid);
    assert_refused(&mcid, "MCID");

    let properties = pdf_with(1, |document, _, pages| {
        let content = document.add_object(Stream::new(
            dictionary! {},
            b"/Span /MC0 BDC 0 0 10 10 re f EMC".to_vec(),
        ));
        let page = document.get_dictionary_mut(pages[0]).unwrap();
        page.set("Contents", content);
        page.set(
            "Resources",
            dictionary! { "Properties" => dictionary! { "MC0" => dictionary! { "MCID" => 0 } } },
        );
    });
    let (_dir, properties) = write_temp(&properties);
    assert_refused(&properties, "MCID");

    let struct_parents = pdf_with(1, |document, _, pages| {
        document
            .get_dictionary_mut(pages[0])
            .unwrap()
            .set("StructParents", 0);
    });
    let (_dir, struct_parents) = write_temp(&struct_parents);
    assert_refused(&struct_parents, "StructParents");

    let (_dir, encrypted) = copy(&fixture("encrypted.pdf"));
    assert_refused(&encrypted, "parola");
    let before = std::fs::read(&encrypted).unwrap();
    let error = auto_tag_report(
        encrypted.to_string_lossy().to_string(),
        AutoTagRequest::default(),
        Some("wrong-password".to_string()),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("parola"), "{error}");
    assert_eq!(std::fs::read(&encrypted).unwrap(), before);
}

#[test]
fn encrypted_documents_auto_tag_when_permitted_and_refuse_when_restricted() {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
    use lopdf::{Document, EncryptionState, EncryptionVersion, Object, Permissions};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let encrypt = |base: &[u8], kind: &str, owner: &str, user: &str, perms: Permissions| {
        let mut doc = Document::load_mem(base).unwrap();
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("autotag-enc-id"),
                Object::string_literal("autotag-enc-id"),
            ]),
        );
        let key = [0xA1u8; 32];
        let version = match kind {
            "aes128" => EncryptionVersion::V4 {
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
            _ => EncryptionVersion::V5 {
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
        };
        let state = EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    };

    let base = std::fs::read(fixture("a11y-untagged-mixed.pdf")).unwrap();

    // 1. Restricted encrypted PDF (no MODIFIABLE): refused at Preflight unchanged.
    let restricted = encrypt(
        &base,
        "aes128",
        "owner-pw",
        "user-pw",
        Permissions::PRINTABLE | Permissions::ANNOTABLE,
    );
    let (_dir, restricted_path) = write_temp(&restricted);
    let denied = auto_tag_report(
        restricted_path.to_string_lossy().to_string(),
        AutoTagRequest::default(),
        Some("user-pw".to_string()),
    )
    .unwrap_err();
    assert_eq!(denied.stage, DocumentIoStage::Preflight, "{denied}");
    assert!(denied.detail.contains("izin vermiyor"), "{denied}");
    assert_eq!(std::fs::read(&restricted_path).unwrap(), restricted);

    // 2. Permitted encrypted PDFs (AES-128 & AES-256 with MODIFIABLE): auto-tagging succeeds,
    //    passes verify (objects, ParentTree, pixel-identical appearance), and preserves encryption.
    for (kind, expected_rev, owner, user) in [
        ("aes128", 4, "aes128-owner", "aes128-user"),
        ("aes256", 6, "Sahip-ğ", "Kullanıcı-ş"),
    ] {
        let enc = encrypt(&base, kind, owner, user, Permissions::MODIFIABLE);
        let (_dir, path) = write_temp(&enc);
        auto_tag_report(
            path.to_string_lossy().to_string(),
            AutoTagRequest {
                language: Some("tr".to_string()),
            },
            Some(user.to_string()),
        )
        .unwrap();
        let updated = std::fs::read(&path).unwrap();
        assert!(updated.starts_with(&enc), "{kind}");

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &path,
                Some(user),
                expected_rev,
            )?;
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &path,
                Some(owner),
                expected_rev,
            )?;
            assert!(pdfium.load_pdf_from_file(&path, None).is_err());
            Ok(())
        })
        .unwrap();

        let loaded = crate::lopdf_compat::load_mem_with_credential(&updated, Some(user)).unwrap();
        let inspection = crate::a11y::inspect_structure_tree_from_document(&loaded).unwrap();
        assert!(inspection.root.is_some(), "{kind}");
        assert!(
            inspection.findings.is_empty(),
            "{kind}: {:?}",
            inspection.findings
        );
    }
}

#[test]
fn content_that_cannot_be_mapped_safely_is_refused_unchanged() {
    let unbalanced = pdf_with(1, |document, _, pages| {
        let content =
            document.add_object(Stream::new(dictionary! {}, b"0 0 10 10 re f EMC".to_vec()));
        document
            .get_dictionary_mut(pages[0])
            .unwrap()
            .set("Contents", content);
    });
    let (_dir, unbalanced) = write_temp(&unbalanced);
    assert_refused(&unbalanced, "EMC");

    let unterminated = pdf_with(1, |document, _, pages| {
        let content = document.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf (open Tj ET".to_vec(),
        ));
        document
            .get_dictionary_mut(pages[0])
            .unwrap()
            .set("Contents", content);
    });
    let (_dir, unterminated) = write_temp(&unterminated);
    assert_refused(&unterminated, "kapanmayan");
}

#[test]
fn documents_over_the_page_limit_are_refused() {
    let large = pdf_with(MAX_TAG_PAGES + 1, |_, _, _| {});
    let (_dir, large) = write_temp(&large);
    assert_refused(&large, "en fazla 500");
}

#[test]
fn language_must_be_a_language_tag() {
    for valid in [None, Some(""), Some("tr"), Some("en-US"), Some("  de ")] {
        assert!(
            validate_request(&AutoTagRequest {
                language: valid.map(str::to_string)
            })
            .is_ok(),
            "{valid:?}"
        );
    }
    for invalid in ["e", "en_US", "türkçe", "x".repeat(40).as_str(), "en--US"] {
        assert!(
            validate_request(&AutoTagRequest {
                language: Some(invalid.to_string())
            })
            .is_err(),
            "{invalid}"
        );
    }
    let (_dir, path) = copy(&fixture("minimal.pdf"));
    assert_refused_with_language(&path, "en_US");
}

fn assert_refused_with_language(path: &Path, language: &str) {
    let before = std::fs::read(path).unwrap();
    assert!(tag(path, Some(language)).unwrap_err().contains("BCP 47"));
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn requests_reject_unknown_fields() {
    assert!(serde_json::from_str::<AutoTagRequest>(r#"{"language":"tr","alt":"x"}"#).is_err());
    assert_eq!(
        serde_json::from_str::<AutoTagRequest>(r#"{}"#).unwrap(),
        AutoTagRequest::default()
    );
}

#[test]
fn verification_rejects_an_output_whose_mcids_differ_from_the_plan() {
    let (_dir, path) = copy(&fixture("ai-text-rich.pdf"));
    let source = path.with_file_name("source.pdf");
    std::fs::copy(&path, &source).unwrap();
    tag(&path, None).unwrap();
    let pages = objects(&path);
    let mut expected: Vec<verify::ExpectedPage> = pages
        .iter()
        .map(|page| verify::ExpectedPage {
            mcids: page.iter().map(|o| o.1).collect(),
            artifact: page.iter().map(|o| o.1 < 0).collect(),
            mcid_count: page.iter().filter(|o| o.1 >= 0).count(),
        })
        .collect();
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
        // The real plan verifies.
        verify::verify(pdfium, &source, &path, None, &expected).map_err(|e| e.detail)?;
        // A different plan does not.
        expected[0].mcids.swap(0, 1);
        let error = verify::verify(pdfium, &source, &path, None, &expected).unwrap_err();
        assert!(error.detail.contains("MCID"), "{}", error.detail);
        // An untagged file is not a tagged one.
        expected[0].mcids.swap(0, 1);
        let error = verify::verify(pdfium, &source, &source, None, &expected).unwrap_err();
        assert!(error.detail.contains("MCID"), "{}", error.detail);
        Ok(())
    })
    .unwrap();
}
