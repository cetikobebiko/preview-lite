//! Okuma sırası testleri: gerçek PDFium ile, Prompt 13 fixture'ları üzerinde.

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

fn read(path: &Path) -> ReadingOrderLayout {
    crate::pdf_engine::with_pdfium(|pdfium| inspect_snapshot(pdfium, path, None)).unwrap()
}

fn apply(path: &Path, edit: ReadingOrderEdit) -> Result<(), String> {
    set_reading_order_report(path.to_string_lossy().to_string(), edit, None)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn swap(parent: &str, first: &str, second: &str) -> ReadingOrderMove {
    ReadingOrderMove {
        parent: parent.to_string(),
        first: first.to_string(),
        second: second.to_string(),
    }
}

fn renders(path: &Path) -> Vec<Vec<u8>> {
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
        let document = pdfium
            .load_pdf_from_file(path, None)
            .map_err(|e| e.to_string())?;
        let config = PdfRenderConfig::new().scale_page_by_factor(1.0);
        Ok(document
            .pages()
            .iter()
            .map(|page| page.render_with_config(&config).unwrap().as_raw_bytes())
            .collect())
    })
    .unwrap()
}

fn mcids(path: &Path) -> Vec<Vec<i32>> {
    crate::pdf_engine::with_pdfium(|pdfium| object_mcids(pdfium, path).map_err(|e| e.detail))
        .unwrap()
}

fn types(page: &ReadingOrderPage) -> Vec<String> {
    page.items
        .iter()
        .map(|item| item.structure_type.clone())
        .collect()
}

fn in_unit_square(rect: &NormalizedPageRect) -> bool {
    rect.x >= 0.0
        && rect.y >= 0.0
        && rect.x + rect.width <= 1.0 + 1e-4
        && rect.y + rect.height <= 1.0 + 1e-4
}

#[test]
fn tagged_page_lists_its_elements_in_reading_order_with_boxes() {
    let (_dir, path) = copy(&fixture("a11y-tagged-simple.pdf"));
    let layout = read(&path);
    assert!(layout.editable, "{:?}", layout.reason);
    assert_eq!(layout.pages.len(), 1);
    let page = &layout.pages[0];
    assert_eq!(page.tabs.as_deref(), Some("S"));
    // The Document element only groups the others and is not listed.
    assert_eq!(types(page), vec!["H1", "P"]);
    let [heading, paragraph] = [&page.items[0], &page.items[1]];
    assert_eq!((heading.order, paragraph.order), (1, 2));
    assert_eq!(heading.parent_id.as_deref(), Some("7 0"));
    assert_eq!(heading.next_sibling, paragraph.id);
    assert_eq!(paragraph.previous_sibling, heading.id);
    assert_eq!(heading.previous_sibling, None);
    for item in &page.items {
        assert_eq!(item.rects.len(), 1, "{item:?}");
        assert!(in_unit_square(&item.rects[0]));
        assert!(!item.unplaced_content);
    }
    // The heading is drawn above the paragraph (top-left origin).
    assert!(heading.rects[0].y < paragraph.rects[0].y);
}

#[test]
fn swapping_siblings_changes_only_the_order_and_tabs() {
    let (_dir, path) = copy(&fixture("a11y-tagged-simple.pdf"));
    let original = std::fs::read(&path).unwrap();
    let before_layout = read(&path);
    let (render_before, mcids_before) = (renders(&path), mcids(&path));
    let before_doc = Document::load(&path).unwrap();
    apply(
        &path,
        ReadingOrderEdit {
            moves: vec![swap("7 0", "8 0", "9 0")],
            tabs: vec![TabsEdit {
                page_index: 0,
                order: TabOrder::R,
            }],
        },
    )
    .unwrap();
    // One incremental update; content, MCIDs, ParentTree and appearance unchanged.
    assert!(std::fs::read(&path).unwrap().starts_with(&original));
    let after_doc = Document::load(&path).unwrap();
    assert_eq!(decoded_contents(&before_doc), decoded_contents(&after_doc));
    assert_eq!(
        parent_tree_fingerprint(&before_doc),
        parent_tree_fingerprint(&after_doc)
    );
    assert_eq!(mcids(&path), mcids_before);
    assert_eq!(renders(&path), render_before);
    let layout = read(&path);
    let page = &layout.pages[0];
    assert_eq!(types(page), vec!["P", "H1"]);
    assert_eq!(page.tabs.as_deref(), Some("R"));
    // Same boxes, new numbers.
    assert_eq!(page.items[0].rects, before_layout.pages[0].items[1].rects);
    assert_eq!(page.items[0].order, 1);
    // Swapping back restores the original order.
    apply(
        &path,
        ReadingOrderEdit {
            moves: vec![swap("7 0", "9 0", "8 0")],
            tabs: vec![],
        },
    )
    .unwrap();
    assert_eq!(types(&read(&path).pages[0]), vec!["H1", "P"]);
}

#[test]
fn an_auto_tagged_document_can_be_reordered_page_by_page() {
    let (_dir, path) = copy(&fixture("a11y-untagged-mixed.pdf"));
    crate::a11y_tagging::auto_tag_report(
        path.to_string_lossy().to_string(),
        crate::a11y_tagging::AutoTagRequest::default(),
        None,
    )
    .unwrap();
    let layout = read(&path);
    assert!(layout.editable, "{:?}", layout.reason);
    assert_eq!(layout.pages.len(), 3);
    for page in &layout.pages {
        assert!(
            !page.items.is_empty(),
            "page {} has no items",
            page.page_index
        );
        for item in &page.items {
            assert!(item.rects.iter().all(in_unit_square), "{item:?}");
            assert_eq!(
                usize::try_from(item.order).unwrap(),
                page.items.iter().position(|i| i == item).unwrap() + 1
            );
        }
    }
    // Page 1: the first two top-level elements are adjacent siblings under Document.
    let page = &layout.pages[0];
    let first = &page.items[0];
    let second_id = first
        .next_sibling
        .clone()
        .expect("a next sibling on the page");
    let second = page
        .items
        .iter()
        .find(|item| item.id.as_ref() == Some(&second_id))
        .unwrap();
    let (first_type, second_type) = (first.structure_type.clone(), second.structure_type.clone());
    let parent = first.parent_id.clone().unwrap();
    let before = (renders(&path), mcids(&path));
    apply(
        &path,
        ReadingOrderEdit {
            moves: vec![swap(&parent, first.id.as_ref().unwrap(), &second_id)],
            tabs: vec![],
        },
    )
    .unwrap();
    assert_eq!((renders(&path), mcids(&path)), before);
    let after = read(&path);
    let top: Vec<String> = after.pages[0]
        .items
        .iter()
        .filter(|item| item.depth == 0)
        .take(2)
        .map(|item| item.structure_type.clone())
        .collect();
    assert_eq!(top, vec![second_type, first_type]);
    // The other pages are untouched.
    assert_eq!(after.pages[1], layout.pages[1]);
    assert_eq!(after.pages[2], layout.pages[2]);
}

fn assert_refused(path: &Path, edit: ReadingOrderEdit, expected: &str) {
    let before = std::fs::read(path).unwrap();
    let error = apply(path, edit).unwrap_err();
    assert!(error.contains(expected), "{error}");
    assert_eq!(
        std::fs::read(path).unwrap(),
        before,
        "a refused edit must not change the file"
    );
}

#[test]
fn invalid_stale_and_unsupported_edits_are_refused_unchanged() {
    let (_dir, tagged) = copy(&fixture("a11y-tagged-simple.pdf"));
    // Not siblings of that parent (stale or wrong ids).
    assert_refused(
        &tagged,
        ReadingOrderEdit {
            moves: vec![swap("7 0", "8 0", "6 0")],
            tabs: vec![],
        },
        "çocuğu değil",
    );
    assert_refused(
        &tagged,
        ReadingOrderEdit {
            moves: vec![swap("9 0", "8 0", "7 0")],
            tabs: vec![],
        },
        "çocuğu değil",
    );
    // Nothing would change.
    assert_refused(
        &tagged,
        ReadingOrderEdit {
            moves: vec![],
            tabs: vec![TabsEdit {
                page_index: 0,
                order: TabOrder::S,
            }],
        },
        "değişiklik yok",
    );
    assert_refused(
        &tagged,
        ReadingOrderEdit {
            moves: vec![],
            tabs: vec![TabsEdit {
                page_index: 3,
                order: TabOrder::R,
            }],
        },
        "belgede yok",
    );

    // Untagged: nothing to edit; the layout says why.
    let (_dir, untagged) = copy(&fixture("a11y-untagged-mixed.pdf"));
    let layout = read(&untagged);
    assert!(!layout.editable && layout.pages.is_empty());
    assert!(layout.reason.unwrap().contains("yapı ağacı yok"));
    assert_refused(
        &untagged,
        ReadingOrderEdit {
            moves: vec![swap("root", "1 0", "2 0")],
            tabs: vec![],
        },
        "yapı ağacı yok",
    );

    let (_dir, encrypted) = copy(&fixture("encrypted.pdf"));
    assert_refused(
        &encrypted,
        ReadingOrderEdit {
            moves: vec![],
            tabs: vec![TabsEdit {
                page_index: 0,
                order: TabOrder::R,
            }],
        },
        "Şifreli",
    );
}

#[test]
fn only_adjacent_siblings_may_swap() {
    // Three paragraphs under Document; swapping the first and the third skips the second.
    let (_dir, path) = copy(&fixture("a11y-untagged-mixed.pdf"));
    crate::a11y_tagging::auto_tag_report(
        path.to_string_lossy().to_string(),
        crate::a11y_tagging::AutoTagRequest::default(),
        None,
    )
    .unwrap();
    let page = read(&path).pages[0].clone();
    let top: Vec<&ReadingOrderItem> = page.items.iter().filter(|item| item.depth == 0).collect();
    assert!(top.len() >= 3);
    let parent = top[0].parent_id.clone().unwrap();
    assert_refused(
        &path,
        ReadingOrderEdit {
            moves: vec![swap(
                &parent,
                top[0].id.as_ref().unwrap(),
                top[2].id.as_ref().unwrap(),
            )],
            tabs: vec![],
        },
        "bitişik",
    );
}

#[test]
fn requests_are_checked_before_the_document_is_read() {
    assert!(validate_request(&ReadingOrderEdit::default())
        .unwrap_err()
        .contains("değişikliği yok"));
    assert!(validate_request(&ReadingOrderEdit {
        moves: vec![swap("7 0", "x", "9 0")],
        tabs: vec![]
    })
    .is_err());
    assert!(validate_request(&ReadingOrderEdit {
        moves: vec![swap("7 0", "8 0", "8 0")],
        tabs: vec![]
    })
    .is_err());
    assert!(validate_request(&ReadingOrderEdit {
        moves: vec![swap("root", "8 0", "9 0")],
        tabs: vec![]
    })
    .is_ok());
    let twice = vec![
        TabsEdit {
            page_index: 0,
            order: TabOrder::R,
        },
        TabsEdit {
            page_index: 0,
            order: TabOrder::C,
        },
    ];
    assert!(validate_request(&ReadingOrderEdit {
        moves: vec![],
        tabs: twice
    })
    .is_err());
    let many = vec![swap("7 0", "8 0", "9 0"); MAX_READING_ORDER_MOVES + 1];
    assert!(validate_request(&ReadingOrderEdit {
        moves: many,
        tabs: vec![]
    })
    .is_err());
    assert!(
        serde_json::from_str::<ReadingOrderEdit>(r#"{"moves":[],"tabs":[],"alt":"x"}"#).is_err()
    );
    assert!(
        serde_json::from_str::<ReadingOrderEdit>(r#"{"tabs":[{"pageIndex":0,"order":"W"}]}"#)
            .is_err()
    );
    assert!(
        serde_json::from_str::<ReadingOrderEdit>(r#"{"tabs":[{"pageIndex":0,"order":"C"}]}"#)
            .is_ok()
    );
}
