//! Sayfa kutusu testleri: gerçek PDFium ile, `page-boxes.pdf` fixture'ı ve küçük lopdf belgeleri
//! üzerinde.

use super::*;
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

fn inspect(path: &Path, pages: Vec<u32>, edit: Option<PageBoxEdit>) -> PageBoxLayout {
    crate::pdf_engine::with_pdfium(|pdfium| {
        inspect_snapshot(pdfium, path, None, &PageBoxInspectRequest { pages, edit })
    })
    .unwrap()
}

fn apply(path: &Path, edit: PageBoxEdit) -> Result<(), String> {
    set_page_boxes_report(path.to_string_lossy().to_string(), edit, None)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn edit(pages: Vec<u32>, changes: Vec<(PageBoxKind, BoxSpec)>) -> PageBoxEdit {
    PageBoxEdit {
        pages,
        changes: changes
            .into_iter()
            .map(|(target, spec)| BoxChange { target, spec })
            .collect(),
    }
}

fn margins(top: f64, right: f64, bottom: f64, left: f64) -> BoxSpec {
    BoxSpec::Margins {
        top,
        right,
        bottom,
        left,
    }
}

fn assert_rect(actual: Option<[f64; 4]>, expected: [f64; 4]) {
    let actual = actual.expect("rect");
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 0.01),
        "{actual:?} != {expected:?}"
    );
}

/// PDFium'un okuduğu bütün sayfaların kutuları.
fn pdfium_boxes(path: &Path) -> Vec<PdfiumBoxes> {
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
        let document = pdfium.load_pdf_from_file(path, None).unwrap();
        let bindings = pdfium.bindings();
        Ok(document
            .pages()
            .iter()
            .map(|page| read_pdfium_boxes(bindings, bindings.get_handle_from_page(&page)))
            .collect())
    })
    .unwrap()
}

fn object_dump(document: &Document) -> std::collections::BTreeMap<ObjectId, String> {
    document
        .objects
        .iter()
        .map(|(id, object)| (*id, format!("{object:?}")))
        .collect()
}

#[test]
fn validate_edit_rejects_malformed_requests() {
    let crop = |spec| edit(vec![0], vec![(PageBoxKind::Crop, spec)]);
    assert!(validate_edit(&crop(margins(1.0, 1.0, 1.0, 1.0))).is_ok());
    assert!(validate_edit(&edit(vec![], vec![(PageBoxKind::Crop, BoxSpec::Clear)])).is_err());
    assert!(validate_edit(&edit(vec![0, 0], vec![(PageBoxKind::Crop, BoxSpec::Clear)])).is_err());
    assert!(validate_edit(&edit(vec![0], vec![])).is_err());
    assert!(validate_edit(&edit(
        vec![0],
        vec![
            (PageBoxKind::Trim, BoxSpec::Clear),
            (PageBoxKind::Trim, BoxSpec::Clear)
        ]
    ))
    .is_err());
    assert!(validate_edit(&crop(margins(f64::NAN, 0.0, 0.0, 0.0))).is_err());
    assert!(validate_edit(&crop(margins(f64::INFINITY, 0.0, 0.0, 0.0))).is_err());
    assert!(validate_edit(&crop(margins(2.0e6, 0.0, 0.0, 0.0))).is_err());
    let normalized = |x, y, width, height| {
        crop(BoxSpec::Normalized {
            x,
            y,
            width,
            height,
        })
    };
    assert!(validate_edit(&normalized(0.1, 0.1, 0.5, 0.5)).is_ok());
    assert!(validate_edit(&normalized(0.6, 0.1, 0.5, 0.5)).is_err());
    assert!(validate_edit(&normalized(0.1, 0.1, 0.0, 0.5)).is_err());
    assert!(validate_edit(&normalized(-0.1, 0.1, 0.5, 0.5)).is_err());
    assert!(validate_edit(&crop(BoxSpec::ContentBounds { margin: -1.0 })).is_err());
    assert!(validate_edit(&crop(BoxSpec::ContentBounds { margin: 5_000.0 })).is_err());
    let too_many = PageBoxEdit {
        pages: (0..=MAX_PAGE_BOX_PAGES as u32).collect(),
        changes: vec![BoxChange {
            target: PageBoxKind::Crop,
            spec: BoxSpec::Clear,
        }],
    };
    assert!(validate_edit(&too_many).is_err());
}

#[test]
fn edit_deserializes_from_the_frontend_wire_shape() {
    let json = r#"{"pages":[0,2],"changes":[
        {"box":"crop","spec":{"kind":"margins","top":1,"right":2,"bottom":3,"left":4}},
        {"box":"trim","spec":{"kind":"normalized","x":0.1,"y":0.2,"width":0.3,"height":0.4}},
        {"box":"art","spec":{"kind":"contentBounds","margin":6}},
        {"box":"bleed","spec":{"kind":"clear"}}]}"#;
    let parsed: PageBoxEdit = serde_json::from_str(json).unwrap();
    assert_eq!(parsed.pages, vec![0, 2]);
    assert_eq!(parsed.changes[0].spec, margins(1.0, 2.0, 3.0, 4.0));
    assert_eq!(
        parsed.changes[2].spec,
        BoxSpec::ContentBounds { margin: 6.0 }
    );
    assert_eq!(parsed.changes[3].spec, BoxSpec::Clear);
    assert!(
        serde_json::from_str::<PageBoxEdit>(r#"{"pages":[0],"changes":[],"extra":1}"#).is_err()
    );
    assert!(serde_json::from_str::<PageBoxEdit>(
        r#"{"pages":[0],"changes":[{"box":"media","spec":{"kind":"clear"}}]}"#
    )
    .is_err());
}

#[test]
fn inspection_reports_inherited_inverted_rotated_and_user_unit_boxes() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    let layout = inspect(&path, vec![0, 1, 2, 3], None);
    assert_eq!(layout.page_count, 4);
    assert!(layout.editable);
    let [one, two, three, four] = &layout.pages[..] else {
        panic!("four pages")
    };
    assert_eq!(one.media.source, BoxSource::Inherited);
    assert_eq!(one.crop.source, BoxSource::Inherited);
    assert_rect(one.crop.rect, [20.0, 20.0, 592.0, 772.0]);
    assert_eq!(one.trim.source, BoxSource::Default);
    assert_rect(one.trim.rect, [20.0, 20.0, 592.0, 772.0]);
    assert_eq!(one.display_size, [572.0, 752.0]);
    // The inverted CropBox array is normalized.
    assert_eq!(two.crop.source, BoxSource::Page);
    assert_rect(two.crop.rect, [40.0, 30.0, 560.0, 750.0]);
    assert_rect(two.trim.rect, [60.0, 50.0, 540.0, 730.0]);
    assert_eq!(two.art.source, BoxSource::Default);
    assert_eq!(three.rotation_degrees, 90);
    assert_eq!(three.display_size, [650.0, 500.0]);
    assert_eq!(four.user_unit, 2.0);
    assert_eq!(four.media.source, BoxSource::Page);
    assert_rect(four.media.rect, [0.0, 0.0, 300.0, 400.0]);
    assert_eq!(four.crop.source, BoxSource::Inherited);
    // Displayed: CropBox ∩ MediaBox.
    assert_eq!(four.display_size, [280.0, 380.0]);
}

#[test]
fn crop_is_written_only_on_the_selected_page_and_the_inherited_value_stays() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    let original = std::fs::read(&path).unwrap();
    let before = pdfium_boxes(&path);
    apply(
        &path,
        edit(
            vec![0],
            vec![(PageBoxKind::Crop, margins(52.0, 72.0, 20.0, 80.0))],
        ),
    )
    .unwrap();
    let edited = std::fs::read(&path).unwrap();
    assert!(edited.starts_with(&original), "incremental update");

    let after = pdfium_boxes(&path);
    assert_rect(after[0].bbox, [100.0, 40.0, 520.0, 720.0]);
    assert_rect(after[0].raw[1], [100.0, 40.0, 520.0, 720.0]);
    assert_eq!(after[1..], before[1..], "unselected pages keep their boxes");

    let document = Document::load_mem(&edited).unwrap();
    let pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    let root = document
        .get_object(pages[0])
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"Parent")
        .unwrap()
        .as_reference()
        .unwrap();
    let root_crop = document
        .get_object(root)
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"CropBox")
        .unwrap();
    assert_eq!(
        parse_rect(&document, root_crop),
        Some([20.0, 20.0, 592.0, 772.0])
    );
    let layout = inspect(&path, vec![0, 3], None);
    assert_eq!(layout.pages[0].crop.source, BoxSource::Page);
    assert_eq!(layout.pages[1].crop.source, BoxSource::Inherited);
}

#[test]
fn box_edit_changes_only_box_keys_of_edited_page_dictionaries() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    let original = Document::load(&path).unwrap();
    apply(
        &path,
        edit(
            vec![0, 1],
            vec![
                (PageBoxKind::Trim, margins(30.0, 30.0, 30.0, 30.0)),
                (PageBoxKind::Art, BoxSpec::Clear),
            ],
        ),
    )
    .unwrap();
    let edited = Document::load(&path).unwrap();
    let pages: Vec<ObjectId> = original.get_pages().into_values().collect();
    let (before, after) = (object_dump(&original), object_dump(&edited));
    assert_eq!(before.len(), after.len(), "no object added or removed");
    for (id, dump) in &before {
        if *id == pages[0] || *id == pages[1] {
            continue;
        }
        assert_eq!(after.get(id), Some(dump), "object {id:?} changed");
    }
    for &page in &pages[..2] {
        let strip = |document: &Document| {
            let mut dict = document
                .get_object(page)
                .unwrap()
                .as_dict()
                .unwrap()
                .clone();
            for kind in PageBoxKind::ALL {
                dict.remove(kind.key());
            }
            format!("{dict:?}")
        };
        assert_eq!(strip(&original), strip(&edited));
    }
    // Content streams are byte-identical after decoding as well.
    for &page in &pages {
        assert_eq!(
            original.get_page_content(page),
            edited.get_page_content(page)
        );
    }
}

#[test]
fn rotated_page_display_rectangle_maps_to_user_space() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    // /Rotate 90, CropBox [30 70 530 720]: displayed 650 x 500; the displayed top-left is
    // user (30, 70) and displayed +u runs along user +y.
    let request = edit(
        vec![2],
        vec![(
            PageBoxKind::Crop,
            BoxSpec::Normalized {
                x: 0.0,
                y: 0.0,
                width: 0.5,
                height: 0.5,
            },
        )],
    );
    let plan = inspect(&path, vec![2], Some(request.clone())).plan.unwrap();
    assert!(plan.accepted, "{:?}", plan.errors);
    assert_rect(plan.pages[0].crop.rect, [30.0, 70.0, 280.0, 395.0]);
    apply(&path, request).unwrap();
    let after = pdfium_boxes(&path);
    assert_rect(after[2].bbox, [30.0, 70.0, 280.0, 395.0]);
    assert_eq!(after[2].rotation, 1);
}

#[test]
fn user_unit_page_boxes_stay_in_user_units() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    // /UserUnit 2: the displayed frame (CropBox ∩ MediaBox) is [20 20 300 400] in user units.
    apply(
        &path,
        edit(
            vec![3],
            vec![(PageBoxKind::Crop, margins(10.0, 10.0, 10.0, 10.0))],
        ),
    )
    .unwrap();
    let after = pdfium_boxes(&path);
    assert_rect(after[3].raw[1], [30.0, 30.0, 290.0, 390.0]);
    assert_rect(after[3].bbox, [30.0, 30.0, 290.0, 390.0]);
    let layout = inspect(&path, vec![3], None);
    assert_eq!(layout.pages[0].display_size, [260.0, 360.0]);
    let plan = inspect(
        &path,
        vec![3],
        Some(edit(
            vec![3],
            vec![(PageBoxKind::Trim, margins(5.0, 5.0, 5.0, 5.0))],
        )),
    )
    .plan
    .unwrap();
    assert!(plan.pages[0]
        .warnings
        .iter()
        .any(|warning| warning.contains("UserUnit")));
}

#[test]
fn invalid_box_relations_are_rejected_and_the_file_is_unchanged() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    let original = std::fs::read(&path).unwrap();
    // Page 1 displays [20 20 592 772] inside MediaBox [0 0 612 792]: 25 pt outward leaves it.
    let outside = apply(
        &path,
        edit(
            vec![0],
            vec![(PageBoxKind::Crop, margins(-25.0, 0.0, 0.0, 0.0))],
        ),
    )
    .unwrap_err();
    assert!(outside.contains("MediaBox"), "{outside}");
    let empty = apply(
        &path,
        edit(
            vec![0],
            vec![(PageBoxKind::Crop, margins(400.0, 0.0, 400.0, 0.0))],
        ),
    )
    .unwrap_err();
    assert!(empty.contains("sıfır ya da negatif"), "{empty}");
    let missing = apply(
        &path,
        edit(vec![9], vec![(PageBoxKind::Crop, BoxSpec::Clear)]),
    )
    .unwrap_err();
    assert!(missing.contains("belgede yok"), "{missing}");
    // Nothing to clear on page 1 (its CropBox is inherited): no change.
    let unchanged = apply(
        &path,
        edit(vec![0], vec![(PageBoxKind::Crop, BoxSpec::Clear)]),
    )
    .unwrap_err();
    assert!(unchanged.contains("değişiklik yok"), "{unchanged}");
    // A rejected edit is all-or-nothing across pages.
    let mixed = apply(
        &path,
        edit(
            vec![0, 1],
            vec![(PageBoxKind::Crop, margins(-30.0, 0.0, 0.0, 0.0))],
        ),
    )
    .unwrap_err();
    assert!(mixed.contains("Sayfa 1"), "{mixed}");
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn clearing_a_page_crop_box_restores_the_inherited_value() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    let request = edit(vec![1], vec![(PageBoxKind::Crop, BoxSpec::Clear)]);
    let plan = inspect(&path, vec![1], Some(request.clone())).plan.unwrap();
    assert!(plan.accepted, "{:?}", plan.errors);
    assert_eq!(plan.pages[0].crop.source, BoxSource::Inherited);
    apply(&path, request).unwrap();
    let after = pdfium_boxes(&path);
    assert_rect(after[1].bbox, [20.0, 20.0, 592.0, 772.0]);
    let layout = inspect(&path, vec![1], None);
    assert_eq!(layout.pages[0].crop.source, BoxSource::Inherited);
    assert_eq!(layout.pages[0].trim.source, BoxSource::Page);
}

#[test]
fn print_box_relations_produce_warnings_not_rejections() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    // Page 2: Bleed [50 40 550 740]; a TrimBox wider than it is a warning.
    let request = edit(
        vec![1],
        vec![(
            PageBoxKind::Trim,
            BoxSpec::Normalized {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
        )],
    );
    let plan = inspect(&path, vec![1], Some(request)).plan.unwrap();
    assert!(plan.accepted, "{:?}", plan.errors);
    let warnings = &plan.pages[0].warnings;
    assert!(
        warnings
            .iter()
            .any(|warning| warning.contains("TrimBox, BleedBox")),
        "{warnings:?}"
    );
    // A CropBox smaller than the explicit BleedBox/TrimBox: they leave the displayed page.
    let shrink = edit(
        vec![1],
        vec![(PageBoxKind::Crop, margins(100.0, 100.0, 100.0, 100.0))],
    );
    let plan = inspect(&path, vec![1], Some(shrink)).plan.unwrap();
    assert!(plan.accepted);
    assert!(plan.pages[0]
        .warnings
        .iter()
        .any(|warning| warning.contains("BleedBox CropBox'ın dışına")));
    // Tiny box: Annex C (informative) warning.
    let tiny = edit(
        vec![0],
        vec![(PageBoxKind::Art, margins(0.0, 570.0, 750.0, 0.0))],
    );
    let plan = inspect(&path, vec![0], Some(tiny)).plan.unwrap();
    assert!(plan.accepted, "{:?}", plan.errors);
    assert!(plan.pages[0]
        .warnings
        .iter()
        .any(|warning| warning.contains("Annex C")));
}

fn write_doc(document: &mut Document) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.pdf");
    document.save(&path).unwrap();
    (dir, path)
}

#[test]
fn a_trim_box_on_the_page_tree_root_is_refused() {
    let bytes = crate::document_structure::test_support::pdf_with(2, |document, catalog, _| {
        let pages = document
            .get_object(catalog)
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_object_mut(pages)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set(
                "TrimBox",
                vec![10.into(), 10.into(), 290.into(), 390.into()],
            );
    });
    let (_dir, path) = crate::document_structure::test_support::write_temp(&bytes);
    let error = apply(
        &path,
        edit(
            vec![0],
            vec![(PageBoxKind::Crop, margins(5.0, 5.0, 5.0, 5.0))],
        ),
    )
    .unwrap_err();
    assert!(error.contains("üst düğümünde"), "{error}");
}

#[test]
fn a_malformed_box_must_be_replaced_or_cleared() {
    let mut document = Document::load_mem(&crate::document_structure::test_support::pdf_with(
        1,
        |document, _, kids| {
            document
                .get_object_mut(kids[0])
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("ArtBox", vec![Object::Name(b"bad".to_vec())]);
        },
    ))
    .unwrap();
    let (_dir, path) = write_doc(&mut document);
    let error = apply(
        &path,
        edit(
            vec![0],
            vec![(PageBoxKind::Crop, margins(5.0, 5.0, 5.0, 5.0))],
        ),
    )
    .unwrap_err();
    assert!(error.contains("ArtBox bozuk"), "{error}");
    apply(
        &path,
        edit(
            vec![0],
            vec![
                (PageBoxKind::Crop, margins(5.0, 5.0, 5.0, 5.0)),
                (PageBoxKind::Art, BoxSpec::Clear),
            ],
        ),
    )
    .unwrap();
    let after = pdfium_boxes(&path);
    assert_rect(after[0].bbox, [5.0, 5.0, 295.0, 395.0]);
    assert_eq!(after[0].raw[4], None);
}

#[test]
fn encrypted_documents_respect_permissions_and_preserve_encryption() {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
    use lopdf::{Document, EncryptionState, EncryptionVersion, Object, Permissions};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let encrypt = |base: &[u8], kind: &str, owner: &str, user: &str, perms: Permissions| {
        let mut doc = Document::load_mem(base).unwrap();
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("page-boxes-enc-id"),
                Object::string_literal("page-boxes-enc-id"),
            ]),
        );
        let key = [0x71u8; 32];
        let version = match kind {
            "rc4" => EncryptionVersion::V2 {
                document: &doc,
                owner_password: owner,
                user_password: user,
                key_length: 128,
                permissions: perms,
            },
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

    let base = std::fs::read(fixture("page-boxes.pdf")).unwrap();
    let request = edit(
        vec![0],
        vec![(PageBoxKind::Crop, margins(5.0, 5.0, 5.0, 5.0))],
    );

    // 1. Restricted-permission encrypted PDF (no MODIFIABLE): inspect reports editable=false and
    //    mutation is refused unchanged.
    let restricted = encrypt(
        &base,
        "aes128",
        "owner-pw",
        "user-pw",
        Permissions::PRINTABLE | Permissions::ANNOTABLE,
    );
    let (_dir, restricted_path) = crate::document_structure::test_support::write_temp(&restricted);
    let layout = crate::pdf_engine::with_pdfium(|pdfium| {
        inspect_snapshot(
            pdfium,
            &restricted_path,
            Some("user-pw"),
            &PageBoxInspectRequest {
                pages: vec![0],
                edit: Some(request.clone()),
            },
        )
    })
    .unwrap();
    assert!(!layout.editable);
    assert!(
        layout
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("izin vermiyor")),
        "{:?}",
        layout.reason
    );
    assert!(layout.plan.is_none());

    let denied = set_page_boxes_report(
        restricted_path.to_string_lossy().to_string(),
        request.clone(),
        Some("user-pw".to_string()),
    )
    .unwrap_err();
    assert_eq!(denied.stage, DocumentIoStage::Preflight, "{denied}");
    assert!(denied.detail.contains("izin vermiyor"), "{denied}");
    assert_eq!(std::fs::read(&restricted_path).unwrap(), restricted);

    // 2. Permitted encrypted PDFs (RC4-128, AES-128, AES-256): inspect reports editable=true with
    //    plan, and Margins + ContentBounds mutations succeed preserving encryption & readback.
    for (kind, expected_rev, owner, user) in [
        ("rc4", 3, "rc4-owner", "rc4-user"),
        ("aes128", 4, "aes128-owner", "aes128-user"),
        ("aes256", 6, "Sahip-ç", "Kullanıcı-ğ"),
    ] {
        let enc = encrypt(&base, kind, owner, user, Permissions::MODIFIABLE);
        let (_dir, path) = crate::document_structure::test_support::write_temp(&enc);

        // Missing password fails at Preflight unchanged.
        let missing =
            set_page_boxes_report(path.to_string_lossy().to_string(), request.clone(), None)
                .unwrap_err();
        assert_eq!(
            missing.stage,
            DocumentIoStage::Preflight,
            "{kind}: {missing}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), enc);

        let content_req = edit(
            vec![0],
            vec![(PageBoxKind::Crop, BoxSpec::ContentBounds { margin: 2.0 })],
        );
        let layout = crate::pdf_engine::with_pdfium(|pdfium| {
            inspect_snapshot(
                pdfium,
                &path,
                Some(user),
                &PageBoxInspectRequest {
                    pages: vec![0],
                    edit: Some(content_req.clone()),
                },
            )
        })
        .unwrap();
        assert!(layout.editable, "{kind}");
        assert!(layout.reason.is_none(), "{kind}: {:?}", layout.reason);
        let planned = layout
            .plan
            .expect("permitted encrypted doc must return plan");
        assert!(planned.accepted, "{kind}: {:?}", planned.errors);
        let expected_crop = planned.pages[0].crop.rect.unwrap();

        set_page_boxes_report(
            path.to_string_lossy().to_string(),
            content_req,
            Some(user.to_string()),
        )
        .unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(&enc), "{kind}");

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
            let doc = pdfium
                .load_pdf_from_file(&path, Some(user))
                .map_err(|e| e.to_string())?;
            let page = doc.pages().get(0).map_err(|e| e.to_string())?;
            let read = read_pdfium_boxes(
                pdfium.bindings(),
                pdfium.bindings().get_handle_from_page(&page),
            );
            assert_rect(read.bbox, expected_crop);
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn content_bounds_trim_whitespace_without_annotations() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    // Page 1: "Box one" (24 pt Helvetica at 100, 700) and a blue rectangle 100..300 x 300..400;
    // the /Text annotation at 400..420 x 600..620 is not content.
    let request = edit(
        vec![0],
        vec![(PageBoxKind::Crop, BoxSpec::ContentBounds { margin: 0.0 })],
    );
    let plan = inspect(&path, vec![0], Some(request.clone())).plan.unwrap();
    assert!(plan.accepted, "{:?}", plan.errors);
    let crop = plan.pages[0].crop.rect.unwrap();
    assert!((crop[0] - 100.0).abs() < 2.0, "{crop:?}");
    assert!((crop[1] - 300.0).abs() < 2.0, "{crop:?}");
    assert!((crop[2] - 300.0).abs() < 2.0, "{crop:?}");
    assert!(crop[3] > 712.0 && crop[3] < 726.0, "{crop:?}");
    apply(&path, request).unwrap();
    assert_rect(pdfium_boxes(&path)[0].bbox, crop);

    // A blank page has no content to trim to.
    let blank = crate::document_structure::test_support::pdf_with(1, |_, _, _| {});
    let (_blank_dir, blank_path) = crate::document_structure::test_support::write_temp(&blank);
    let error = apply(
        &blank_path,
        edit(
            vec![0],
            vec![(PageBoxKind::Crop, BoxSpec::ContentBounds { margin: 4.0 })],
        ),
    )
    .unwrap_err();
    assert!(error.contains("içerik bulunamadı"), "{error}");
}

/// Tüketici tutarlılığı: CropBox değişince metin katmanının ve açıklamaların normalize
/// koordinatları yeni görüntülenen kutuya göredir (aynı PDFium yolları, gerçek PDFium).
#[test]
fn text_layer_and_annotations_follow_the_new_crop_box() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    apply(
        &path,
        edit(
            vec![0],
            vec![(PageBoxKind::Crop, margins(52.0, 72.0, 20.0, 80.0))],
        ),
    )
    .unwrap();
    // New displayed box [100 40 520 720]: 420 x 680.
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
        let document = pdfium.load_pdf_from_file(&path, None).unwrap();
        let page = document.pages().get(0).unwrap();
        let normalizer = crate::worker::pdfium::PageNormalizer::of(&page).unwrap();
        assert!(matches!(
            normalizer,
            crate::worker::pdfium::PageNormalizer::Displayed(frame)
                if close(frame.bbox, [100.0, 40.0, 520.0, 720.0])
        ));
        let text = page.text().unwrap();
        let mut words = Vec::new();
        crate::worker::pdfium::for_each_word(&text, |word, bounds| -> Result<(), String> {
            if !word.trim().is_empty() {
                words.push((word.to_string(), bounds, normalizer.rect(bounds).unwrap()));
            }
            Ok(())
        })?;
        let (_, bounds, rect) = words
            .iter()
            .find(|(word, _, _)| word == "Box")
            .expect("word Box");
        let expected = [
            (f64::from(bounds[0]) - 100.0) / 420.0,
            (720.0 - f64::from(bounds[3])) / 680.0,
            f64::from(bounds[2] - bounds[0]) / 420.0,
            f64::from(bounds[3] - bounds[1]) / 680.0,
        ];
        for (got, want) in rect.iter().zip(expected) {
            assert!(
                (f64::from(*got) - want).abs() < 1e-4,
                "{rect:?} vs {expected:?}"
            );
        }
        assert!(rect[0].abs() < 0.01, "the word starts at the new left edge");

        let annotations = crate::annotations::read_page_annotations(&document, 0)?;
        let note = annotations[0].normalized_rect.clone().expect("note rect");
        let expected = [300.0 / 420.0, 100.0 / 680.0, 20.0 / 420.0, 20.0 / 680.0];
        for (got, want) in [note.x, note.y, note.width, note.height]
            .iter()
            .zip(expected)
        {
            assert!((f64::from(*got) - want).abs() < 1e-3, "{note:?}");
        }
        Ok(())
    })
    .unwrap();
}

/// PDFium'un geri okuduğu kutu beklenenden farklıysa doğrulama başarısız olur (mutasyon
/// reddedilir; `atomic_write_pdf` hedefi değiştirmez).
#[test]
fn verification_fails_when_pdfium_reads_another_box() {
    let (_dir, path) = copy(&fixture("page-boxes.pdf"));
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
        let document = pdfium.load_pdf_from_file(&path, None).unwrap();
        let bindings = pdfium.bindings();
        let expected: Vec<ExpectedPage> = document
            .pages()
            .iter()
            .enumerate()
            .map(|(index, page)| {
                let read = read_pdfium_boxes(bindings, bindings.get_handle_from_page(&page));
                ExpectedPage {
                    index: index as u32,
                    raw: read.raw.map(Expect::Exactly),
                    bbox: read.bbox,
                    rotation: read.rotation,
                    edited: false,
                }
            })
            .collect();
        assert!(verify_saved(&document, &expected).is_ok());
        let mut wrong_crop = expected;
        wrong_crop[0].raw[1] = Expect::Exactly(Some([100.0, 40.0, 520.0, 720.0]));
        let error = verify_saved(&document, &wrong_crop).unwrap_err();
        assert!(error.detail.contains("CropBox"), "{}", error.detail);
        // Page 1 inherits its CropBox: PDFium's FPDFPage_GetCropBox reads only the page's own
        // dictionary, so the raw value is absent; the displayed box is still checked.
        let mut wrong_bbox = wrong_crop;
        wrong_bbox[0].raw[1] = Expect::Exactly(None);
        assert!(verify_saved(&document, &wrong_bbox).is_ok());
        wrong_bbox[0].bbox = Some([0.0, 0.0, 612.0, 792.0]);
        let error = verify_saved(&document, &wrong_bbox).unwrap_err();
        assert!(
            error.detail.contains("görüntülenen kutusu"),
            "{}",
            error.detail
        );
        Ok(())
    })
    .unwrap();
}

#[test]
fn clearing_crop_box_onto_malformed_or_oversized_inherited_crop_is_refused() {
    // Parent has a malformed CropBox while the page itself has a valid own CropBox:
    // clearing the page's CropBox would expose the malformed inherited value and must be refused.
    let bytes = crate::document_structure::test_support::pdf_with(1, |document, catalog, kids| {
        let pages = document
            .get_object(catalog)
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        document
            .get_object_mut(pages)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("CropBox", vec![Object::Name(b"broken".to_vec())]);
        document
            .get_object_mut(kids[0])
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set(
                "CropBox",
                vec![10.into(), 10.into(), 290.into(), 390.into()],
            );
    });
    let (_dir, path) = crate::document_structure::test_support::write_temp(&bytes);
    let original = std::fs::read(&path).unwrap();
    let error = apply(
        &path,
        edit(vec![0], vec![(PageBoxKind::Crop, BoxSpec::Clear)]),
    )
    .unwrap_err();
    assert!(error.contains("Kalıtılan CropBox bozuk"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), original);

    // Parent's inherited CropBox extends beyond the page's smaller own MediaBox.
    let oversized =
        crate::document_structure::test_support::pdf_with(1, |document, catalog, kids| {
            let pages = document
                .get_object(catalog)
                .unwrap()
                .as_dict()
                .unwrap()
                .get(b"Pages")
                .unwrap()
                .as_reference()
                .unwrap();
            document
                .get_object_mut(pages)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("CropBox", vec![0.into(), 0.into(), 600.into(), 800.into()]);
            let page = document
                .get_object_mut(kids[0])
                .unwrap()
                .as_dict_mut()
                .unwrap();
            page.set("MediaBox", vec![0.into(), 0.into(), 300.into(), 400.into()]);
            page.set(
                "CropBox",
                vec![10.into(), 10.into(), 290.into(), 390.into()],
            );
        });
    let (_dir2, path2) = crate::document_structure::test_support::write_temp(&oversized);
    let original2 = std::fs::read(&path2).unwrap();
    let error2 = apply(
        &path2,
        edit(vec![0], vec![(PageBoxKind::Crop, BoxSpec::Clear)]),
    )
    .unwrap_err();
    assert!(error2.contains("MediaBox"), "{error2}");
    assert_eq!(std::fs::read(&path2).unwrap(), original2);
}

#[test]
fn negative_and_inverted_coordinates_round_trip_with_pdfium() {
    let bytes = crate::document_structure::test_support::pdf_with(1, |document, _, kids| {
        let page = document
            .get_object_mut(kids[0])
            .unwrap()
            .as_dict_mut()
            .unwrap();
        page.set(
            "MediaBox",
            vec![(-100).into(), (-50).into(), 500.into(), 750.into()],
        );
        // Inverted corners: [urx ury llx lly].
        page.set(
            "CropBox",
            vec![480.into(), 720.into(), (-80).into(), (-30).into()],
        );
    });
    let (_dir, path) = crate::document_structure::test_support::write_temp(&bytes);
    let layout = inspect(&path, vec![0], None);
    assert_rect(layout.pages[0].media.rect, [-100.0, -50.0, 500.0, 750.0]);
    assert_rect(layout.pages[0].crop.rect, [-80.0, -30.0, 480.0, 720.0]);
    assert_eq!(layout.pages[0].display_size, [560.0, 750.0]);

    apply(
        &path,
        edit(
            vec![0],
            vec![(PageBoxKind::Crop, margins(10.0, 20.0, 15.0, 25.0))],
        ),
    )
    .unwrap();
    let after = pdfium_boxes(&path);
    assert_rect(after[0].raw[1], [-55.0, -15.0, 460.0, 710.0]);
    assert_rect(after[0].bbox, [-55.0, -15.0, 460.0, 710.0]);
}

#[test]
fn mixed_rotations_0_90_180_270_batch_edit_maps_each_page_frame() {
    let bytes = crate::document_structure::test_support::pdf_with(4, |document, _, kids| {
        for (index, &kid) in kids.iter().enumerate() {
            let page = document.get_object_mut(kid).unwrap().as_dict_mut().unwrap();
            page.set("MediaBox", vec![0.into(), 0.into(), 400.into(), 600.into()]);
            page.set("Rotate", Object::Integer((index as i64) * 90));
        }
    });
    let (_dir, path) = crate::document_structure::test_support::write_temp(&bytes);
    apply(
        &path,
        edit(
            vec![0, 1, 2, 3],
            vec![(PageBoxKind::Crop, margins(10.0, 20.0, 30.0, 40.0))],
        ),
    )
    .unwrap();
    let after = pdfium_boxes(&path);
    assert_rect(after[0].bbox, [40.0, 30.0, 380.0, 590.0]);
    assert_eq!(after[0].rotation, 0);
    assert_rect(after[1].bbox, [10.0, 40.0, 370.0, 580.0]);
    assert_eq!(after[1].rotation, 1);
    assert_rect(after[2].bbox, [20.0, 10.0, 360.0, 570.0]);
    assert_eq!(after[2].rotation, 2);
    assert_rect(after[3].bbox, [30.0, 20.0, 390.0, 560.0]);
    assert_eq!(after[3].rotation, 3);
}

#[test]
fn signed_document_page_box_edit_preserves_original_signed_bytes() {
    let signed = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/signature/sig-09-rsa-pkcs1-sha256.pdf");
    let (_dir, path) = copy(&signed);
    let original = std::fs::read(&path).unwrap();
    let before = pdfium_boxes(&path);
    apply(
        &path,
        edit(
            vec![0],
            vec![(PageBoxKind::Trim, margins(10.0, 10.0, 10.0, 10.0))],
        ),
    )
    .unwrap();
    let edited = std::fs::read(&path).unwrap();
    assert!(
        edited.starts_with(&original),
        "page-box edit on a signed PDF must append an incremental update preserving original signed bytes"
    );
    let after = pdfium_boxes(&path);
    let media = before[0].bbox.expect("signed page bbox");
    assert_rect(
        after[0].raw[3],
        [
            media[0] + 10.0,
            media[1] + 10.0,
            media[2] - 10.0,
            media[3] - 10.0,
        ],
    );
    assert_eq!(after[0].bbox, before[0].bbox);
}
