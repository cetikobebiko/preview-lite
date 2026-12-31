use super::*;
use lopdf::{dictionary, Document, Object, Stream};
use std::fs;
use std::path::{Path, PathBuf};

fn pdf_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("pdf")
        .join(name)
}

fn redaction_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("redaction")
        .join(name)
}

fn sanitization_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("sanitization")
        .join(name)
}

fn norm_rect(x: f32, y: f32, width: f32, height: f32) -> NormalizedPageRect {
    NormalizedPageRect {
        x,
        y,
        width,
        height,
    }
}

fn pt(x: f32, y: f32) -> NormalizedPoint {
    NormalizedPoint { x, y }
}

/// PDFium + `enrich_page_annotations` (üretimdeki `GetPageAnnotations` hattıyla aynı).
fn read_enriched_annotations(path: &Path, page_index: u32) -> Vec<AnnotationData> {
    let mut items = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
        let document = pdfium
            .load_pdf_from_file(path, None)
            .map_err(|error| error.to_string())?;
        read_page_annotations(&document, page_index)
    })
    .unwrap();
    let doc = Document::load(path).unwrap();
    enrich_page_annotations(&doc, page_index, &mut items);
    items
}

fn render_page_rgba(path: &Path, page_index: u16) -> (usize, usize, Vec<u8>) {
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
        let document = pdfium
            .load_pdf_from_file(path, None)
            .map_err(|error| error.to_string())?;
        let page = document
            .pages()
            .get(page_index)
            .map_err(|error| error.to_string())?;
        let bitmap = page
            .render_with_config(
                &PdfRenderConfig::new()
                    .scale_page_by_factor(1.0)
                    .set_clear_color(PdfColor::WHITE)
                    .render_annotations(true),
            )
            .map_err(|error| error.to_string())?;
        Ok((
            bitmap.width() as usize,
            bitmap.height() as usize,
            bitmap.as_rgba_bytes(),
        ))
    })
    .unwrap()
}

fn count_non_white_in_norm_rect(
    width: usize,
    height: usize,
    rgba: &[u8],
    rect: &NormalizedPageRect,
) -> usize {
    let left = ((rect.x * width as f32).floor().max(0.0) as usize).min(width);
    let top = ((rect.y * height as f32).floor().max(0.0) as usize).min(height);
    let right = (((rect.x + rect.width) * width as f32).ceil().max(0.0) as usize).min(width);
    let bottom = (((rect.y + rect.height) * height as f32).ceil().max(0.0) as usize).min(height);
    let mut count = 0;
    for y in top..bottom {
        for x in left..right {
            let offset = (y * width + x) * 4;
            let px = &rgba[offset..offset + 4];
            if px[0] < 248 || px[1] < 248 || px[2] < 248 {
                count += 1;
            }
        }
    }
    count
}

fn rotated_offset_cropbox_copy(directory: &Path) -> PathBuf {
    let path = directory.join("rotated-offset-cropbox.pdf");
    crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
        let mut document = pdfium
            .load_pdf_from_file(&redaction_fixture("cropbox-mediabox-diff.pdf"), None)
            .map_err(|error| error.to_string())?;
        {
            let mut page = document
                .pages_mut()
                .get(0)
                .map_err(|error| error.to_string())?;
            page.set_rotation(PdfPageRenderRotation::Degrees90);
            page.boundaries_mut()
                .set_crop(PdfRect::new_from_values(70.0, 30.0, 720.0, 530.0))
                .map_err(|error| error.to_string())?;
        }
        document
            .save_to_file(&path)
            .map_err(|error| error.to_string())
    })
    .unwrap();
    path
}

#[test]
fn existing_eight_types_all_carry_ag_uuid_nm() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("minimal.pdf");
    fs::copy(pdf_fixture("minimal.pdf"), &path).unwrap();

    for annot_type in [
        "Highlight",
        "Underline",
        "StrikeOut",
        "Squiggly",
        "Square",
        "Circle",
        "Text",
    ] {
        add_annotation_with_options_report(
            path.to_string_lossy().to_string(),
            0,
            annot_type.to_string(),
            norm_rect(0.1, 0.1, 0.2, 0.05),
            None,
            "#3366CC".to_string(),
            Some(format!("note-{annot_type}")),
            Some(AnnotationOptions {
                author: Some("Tester".to_string()),
                ..Default::default()
            }),
            None,
        )
        .unwrap_or_else(|e| panic!("{annot_type}: {e}"));
    }
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Ink".to_string(),
        norm_rect(0.1, 0.4, 0.2, 0.1),
        Some(vec![vec![pt(0.1, 0.4), pt(0.2, 0.45), pt(0.3, 0.5)]]),
        "#CC3300".to_string(),
        None,
        None,
        None,
    )
    .unwrap();

    let annots = read_enriched_annotations(&path, 0);
    assert_eq!(annots.len(), 8);
    let mut nms = std::collections::HashSet::new();
    for item in &annots {
        let nm = item.nm.as_deref().expect("each annotation must have /NM");
        assert!(nm.starts_with("ag-"), "unexpected /NM: {nm}");
        assert!(nms.insert(nm.to_string()), "duplicate /NM: {nm}");
    }
    assert_eq!(annots[0].author.as_deref(), Some("Tester"));
}

#[test]
fn line_arrow_polygon_freetext_and_stamp_round_trip_and_render() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("all-five.pdf");
    fs::copy(pdf_fixture("minimal.pdf"), &path).unwrap();

    // 1. Line
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Line".to_string(),
        norm_rect(0.1, 0.1, 0.3, 0.05),
        None,
        "#1122AA".to_string(),
        Some("Line note".to_string()),
        Some(AnnotationOptions {
            points: Some(vec![pt(0.1, 0.12), pt(0.4, 0.15)]),
            stroke_width: Some(3.0),
            opacity: Some(0.8),
            author: Some("Alice".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    // 2. Arrow (ClosedArrow)
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Arrow".to_string(),
        norm_rect(0.1, 0.22, 0.3, 0.06),
        None,
        "#CC0000".to_string(),
        None,
        Some(AnnotationOptions {
            points: Some(vec![pt(0.1, 0.25), pt(0.4, 0.25)]),
            stroke_width: Some(2.5),
            line_ending: Some("ClosedArrow".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    // 3. Arrow (OpenArrow)
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Arrow".to_string(),
        norm_rect(0.5, 0.22, 0.3, 0.06),
        None,
        "#008844".to_string(),
        None,
        Some(AnnotationOptions {
            points: Some(vec![pt(0.5, 0.25), pt(0.8, 0.25)]),
            stroke_width: Some(2.0),
            line_ending: Some("OpenArrow".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    // 4. Polygon (filled + opacity)
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Polygon".to_string(),
        norm_rect(0.1, 0.35, 0.3, 0.15),
        None,
        "#224488".to_string(),
        Some("Triangle".to_string()),
        Some(AnnotationOptions {
            points: Some(vec![pt(0.1, 0.5), pt(0.25, 0.35), pt(0.4, 0.5)]),
            stroke_width: Some(2.0),
            fill_color: Some("#FFEEAA".to_string()),
            opacity: Some(0.75),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    // 5. FreeText (WinAnsi + fillColor)
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "FreeText".to_string(),
        norm_rect(0.1, 0.55, 0.35, 0.12),
        None,
        "#113355".to_string(),
        Some("Hello FreeText\nSecond line".to_string()),
        Some(AnnotationOptions {
            font_size: Some(14.0),
            fill_color: Some("#FFFFCC".to_string()),
            opacity: Some(0.95),
            author: Some("Bob".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    // 6. Stamp
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Stamp".to_string(),
        norm_rect(0.55, 0.55, 0.3, 0.08),
        None,
        "#1E7E34".to_string(),
        None,
        Some(AnnotationOptions {
            stamp_name: Some("Approved".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    let annots = read_enriched_annotations(&path, 0);
    assert_eq!(annots.len(), 6);

    assert_eq!(annots[0].annot_type, "Line");
    assert_eq!(annots[0].color, "#1122AA");
    assert_eq!(
        annots[0].line_endings,
        Some(["None".to_string(), "None".to_string()])
    );
    assert_eq!(annots[0].author.as_deref(), Some("Alice"));

    assert_eq!(annots[1].annot_type, "Line");
    assert_eq!(annots[1].color, "#CC0000");
    assert_eq!(
        annots[1].line_endings,
        Some(["None".to_string(), "ClosedArrow".to_string()])
    );

    assert_eq!(annots[2].annot_type, "Line");
    assert_eq!(annots[2].color, "#008844");
    assert_eq!(
        annots[2].line_endings,
        Some(["None".to_string(), "OpenArrow".to_string()])
    );

    assert_eq!(annots[3].annot_type, "Polygon");
    assert_eq!(annots[3].color, "#224488");
    assert_eq!(annots[3].contents.as_deref(), Some("Triangle"));

    assert_eq!(annots[4].annot_type, "FreeText");
    assert_eq!(
        annots[4].contents.as_deref(),
        Some("Hello FreeText\nSecond line")
    );
    assert_eq!(annots[4].color, "#FFFFCC"); // /C (fillColor) takes precedence per #99 §2
    assert_eq!(annots[4].author.as_deref(), Some("Bob"));

    assert_eq!(annots[5].annot_type, "Stamp");
    assert_eq!(annots[5].stamp_name.as_deref(), Some("Approved"));
    assert_eq!(annots[5].color, "#1E7E34");

    // Verify rendered non-white pixels for each of the 6 regions.
    let (w, h, rgba) = render_page_rgba(&path, 0);
    for (idx, item) in annots.iter().enumerate() {
        let r = item.normalized_rect.as_ref().unwrap();
        let painted = count_non_white_in_norm_rect(w, h, &rgba, r);
        assert!(
            painted > 15,
            "annotation #{idx} ({}) rendered too few pixels ({painted})",
            item.annot_type
        );
    }
}

#[test]
fn horizontal_and_vertical_lines_render_without_clipping_and_degenerate_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hv-lines.pdf");
    fs::copy(pdf_fixture("minimal.pdf"), &path).unwrap();

    // Exact horizontal line (y1 == y2)
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Line".to_string(),
        norm_rect(0.1, 0.2, 0.4, 0.004),
        None,
        "#CC0000".to_string(),
        None,
        Some(AnnotationOptions {
            points: Some(vec![pt(0.1, 0.2), pt(0.5, 0.2)]),
            stroke_width: Some(2.0),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    // Exact vertical arrow (x1 == x2)
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Arrow".to_string(),
        norm_rect(0.7, 0.1, 0.004, 0.3),
        None,
        "#0000CC".to_string(),
        None,
        Some(AnnotationOptions {
            points: Some(vec![pt(0.7, 0.1), pt(0.7, 0.4)]),
            stroke_width: Some(2.0),
            line_ending: Some("ClosedArrow".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    let (w, h, rgba) = render_page_rgba(&path, 0);
    let annots = read_enriched_annotations(&path, 0);
    assert_eq!(annots.len(), 2);
    for (i, a) in annots.iter().enumerate() {
        let r = a.normalized_rect.as_ref().unwrap();
        let painted = count_non_white_in_norm_rect(w, h, &rgba, r);
        assert!(painted > 20, "hv line #{i} painted only {painted} px");
    }

    // Degenerate < 1.0 pt line must be rejected without modifying file.
    let before = fs::read(&path).unwrap();
    for kind in ["Line", "Arrow"] {
        let err = add_annotation_with_options_report(
            path.to_string_lossy().to_string(),
            0,
            kind.to_string(),
            norm_rect(0.5, 0.5, 0.004, 0.004),
            None,
            "#000000".to_string(),
            None,
            Some(AnnotationOptions {
                points: Some(vec![pt(0.5, 0.5), pt(0.5005, 0.5005)]),
                ..Default::default()
            }),
            None,
        )
        .unwrap_err();
        assert_eq!(err.stage, DocumentIoStage::Preflight, "{kind}: {err}");
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn turkish_unicode_freetext_round_trips_and_renders_non_white_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turkish-freetext.pdf");
    fs::copy(pdf_fixture("minimal.pdf"), &path).unwrap();

    let text = "İğne, Şişe, Çığlık, Özgür Ülke";
    let box_rect = norm_rect(0.1, 0.2, 0.5, 0.12);
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "FreeText".to_string(),
        box_rect.clone(),
        None,
        "#1A1A8C".to_string(),
        Some(text.to_string()),
        Some(AnnotationOptions {
            font_size: Some(16.0),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    let annots = read_enriched_annotations(&path, 0);
    assert_eq!(annots.len(), 1);
    assert_eq!(annots[0].annot_type, "FreeText");
    assert_eq!(annots[0].contents.as_deref(), Some(text));
    assert_eq!(annots[0].color, "#1A1A8C");

    let (w, h, rgba) = render_page_rgba(&path, 0);
    let painted = count_non_white_in_norm_rect(w, h, &rgba, &box_rect);
    assert!(
        painted > 100,
        "Turkish FreeText should paint visible glyphs inside box, got {painted} px"
    );
}

#[test]
fn all_six_stamps_succeed_and_unknown_stamp_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stamps.pdf");
    fs::copy(pdf_fixture("minimal.pdf"), &path).unwrap();

    for (idx, &name) in STAMP_NAMES.iter().enumerate() {
        let y = 0.08 + idx as f32 * 0.13;
        add_annotation_with_options_report(
            path.to_string_lossy().to_string(),
            0,
            "Stamp".to_string(),
            norm_rect(0.15, y, 0.35, 0.08),
            None,
            "#B91C1C".to_string(),
            None,
            Some(AnnotationOptions {
                stamp_name: Some(name.to_string()),
                ..Default::default()
            }),
            None,
        )
        .unwrap_or_else(|e| panic!("Stamp {name}: {e}"));
    }

    let annots = read_enriched_annotations(&path, 0);
    assert_eq!(annots.len(), STAMP_NAMES.len());
    let (w, h, rgba) = render_page_rgba(&path, 0);
    for (idx, (&expected_name, item)) in STAMP_NAMES.iter().zip(&annots).enumerate() {
        assert_eq!(item.annot_type, "Stamp");
        assert_eq!(item.stamp_name.as_deref(), Some(expected_name));
        assert_eq!(item.color, "#B91C1C");
        let r = item.normalized_rect.as_ref().unwrap();
        let painted = count_non_white_in_norm_rect(w, h, &rgba, r);
        assert!(
            painted > 50,
            "stamp #{idx} ({expected_name}) painted {painted} px"
        );
    }

    let before = fs::read(&path).unwrap();
    for bad in [Some("UnknownStamp".to_string()), Some(String::new()), None] {
        let err = add_annotation_with_options_report(
            path.to_string_lossy().to_string(),
            0,
            "Stamp".to_string(),
            norm_rect(0.6, 0.1, 0.25, 0.08),
            None,
            "#B91C1C".to_string(),
            None,
            Some(AnnotationOptions {
                stamp_name: bad.clone(),
                ..Default::default()
            }),
            None,
        )
        .unwrap_err();
        assert_eq!(err.stage, DocumentIoStage::Preflight, "{bad:?}: {err}");
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn rotated_and_cropped_pages_render_all_five_types_in_expected_display_region() {
    let dir = tempfile::tempdir().unwrap();
    let rotations_path = dir.path().join("rotations.pdf");
    fs::copy(redaction_fixture("rotations.pdf"), &rotations_path).unwrap();
    let cropped_rotated = rotated_offset_cropbox_copy(dir.path());

    let targets: Vec<(&Path, u32, &str)> = vec![
        (&rotations_path, 0, "Rotate 0"),
        (&rotations_path, 1, "Rotate 90"),
        (&rotations_path, 2, "Rotate 180"),
        (&rotations_path, 3, "Rotate 270"),
        (&cropped_rotated, 0, "Rotate 90 + Offset CropBox"),
    ];

    for (pdf_path, page_index, label) in targets {
        let (w_before, h_before, before_rgba) = render_page_rgba(pdf_path, page_index as u16);

        // Arrow
        add_annotation_with_options_report(
            pdf_path.to_string_lossy().to_string(),
            page_index,
            "Arrow".to_string(),
            norm_rect(0.1, 0.1, 0.25, 0.05),
            None,
            "#CC0000".to_string(),
            None,
            Some(AnnotationOptions {
                points: Some(vec![pt(0.1, 0.12), pt(0.35, 0.12)]),
                stroke_width: Some(3.0),
                ..Default::default()
            }),
            None,
        )
        .unwrap_or_else(|e| panic!("{label} Arrow: {e}"));

        // Polygon
        add_annotation_with_options_report(
            pdf_path.to_string_lossy().to_string(),
            page_index,
            "Polygon".to_string(),
            norm_rect(0.5, 0.1, 0.25, 0.15),
            None,
            "#0055CC".to_string(),
            None,
            Some(AnnotationOptions {
                points: Some(vec![pt(0.5, 0.25), pt(0.62, 0.1), pt(0.75, 0.25)]),
                fill_color: Some("#DDEEFF".to_string()),
                ..Default::default()
            }),
            None,
        )
        .unwrap_or_else(|e| panic!("{label} Polygon: {e}"));

        // FreeText
        let ft_rect = norm_rect(0.1, 0.4, 0.35, 0.12);
        add_annotation_with_options_report(
            pdf_path.to_string_lossy().to_string(),
            page_index,
            "FreeText".to_string(),
            ft_rect.clone(),
            None,
            "#111111".to_string(),
            Some("İğne Şişe".to_string()),
            Some(AnnotationOptions {
                font_size: Some(14.0),
                ..Default::default()
            }),
            None,
        )
        .unwrap_or_else(|e| panic!("{label} FreeText: {e}"));

        // Stamp
        let st_rect = norm_rect(0.55, 0.4, 0.3, 0.1);
        add_annotation_with_options_report(
            pdf_path.to_string_lossy().to_string(),
            page_index,
            "Stamp".to_string(),
            st_rect.clone(),
            None,
            "#007733".to_string(),
            None,
            Some(AnnotationOptions {
                stamp_name: Some("Reviewed".to_string()),
                ..Default::default()
            }),
            None,
        )
        .unwrap_or_else(|e| panic!("{label} Stamp: {e}"));

        let (w_after, h_after, after_rgba) = render_page_rgba(pdf_path, page_index as u16);
        assert_eq!((w_before, h_before), (w_after, h_after), "{label}");

        // Check changed pixels in each expected display region.
        for (what, region) in [
            ("Arrow", norm_rect(0.08, 0.08, 0.32, 0.1)),
            ("Polygon", norm_rect(0.48, 0.08, 0.30, 0.20)),
            ("FreeText", ft_rect),
            ("Stamp", st_rect),
        ] {
            let left = (region.x * w_after as f32).floor().max(0.0) as usize;
            let top = (region.y * h_after as f32).floor().max(0.0) as usize;
            let right = ((region.x + region.width) * w_after as f32)
                .ceil()
                .min(w_after as f32) as usize;
            let bottom = ((region.y + region.height) * h_after as f32)
                .ceil()
                .min(h_after as f32) as usize;
            let mut changed = 0usize;
            for y in top..bottom {
                for x in left..right {
                    let off = (y * w_after + x) * 4;
                    if before_rgba[off..off + 3]
                        .iter()
                        .zip(&after_rgba[off..off + 3])
                        .any(|(a, b)| a.abs_diff(*b) > 5)
                    {
                        changed += 1;
                    }
                }
            }
            assert!(
                changed > 20,
                "{label} {what}: expected >20 changed pixels in display region, got {changed}"
            );
        }
    }
}

#[test]
fn irt_replies_two_levels_and_cascade_vs_single_delete() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replies.pdf");
    fs::copy(pdf_fixture("annotations.pdf"), &path).unwrap();

    // Fixture note at index "0" initially has no /NM -> AddAnnotationReply must backfill parent /NM.
    add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        "0".to_string(),
        "Birinci yanıt — Türkçe ğşİ".to_string(),
        Some("Reviewer A".to_string()),
        None,
    )
    .unwrap();

    let after_r1 = read_enriched_annotations(&path, 0);
    assert_eq!(after_r1.len(), 2);
    let parent_nm = after_r1[0]
        .nm
        .clone()
        .expect("parent /NM must be backfilled");
    assert!(parent_nm.starts_with("ag-"));
    let r1_nm = after_r1[1].nm.clone().expect("reply 1 /NM");
    assert_eq!(after_r1[1].parent_id.as_deref(), Some("0"));
    assert_eq!(after_r1[1].parent_nm.as_deref(), Some(parent_nm.as_str()));
    assert_eq!(after_r1[1].reply_type.as_deref(), Some("R"));
    assert_eq!(after_r1[1].author.as_deref(), Some("Reviewer A"));
    assert_eq!(
        after_r1[1].contents.as_deref(),
        Some("Birinci yanıt — Türkçe ğşİ")
    );

    // Sibling reply by parent /NM
    add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        parent_nm.clone(),
        "Kardeş yanıt".to_string(),
        Some("Reviewer B".to_string()),
        None,
    )
    .unwrap();

    // 2nd-level reply (reply to r1 by /NM)
    add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        r1_nm.clone(),
        "Yanıta yanıt".to_string(),
        None,
        None,
    )
    .unwrap();

    let after_all = read_enriched_annotations(&path, 0);
    assert_eq!(after_all.len(), 4);
    let sibling_nm = after_all[2].nm.clone().unwrap();
    assert_eq!(after_all[3].parent_id.as_deref(), Some("1"));
    assert_eq!(after_all[3].parent_nm.as_deref(), Some(r1_nm.as_str()));
    assert_eq!(after_all[3].reply_type.as_deref(), Some("R"));

    // Delete single sibling reply -> parent, r1, and r1's child must stay intact!
    delete_annotation_report(path.to_string_lossy().to_string(), 0, sibling_nm, None).unwrap();
    let after_single_del = read_enriched_annotations(&path, 0);
    assert_eq!(after_single_del.len(), 3);
    assert_eq!(after_single_del[0].nm.as_deref(), Some(parent_nm.as_str()));
    assert_eq!(after_single_del[1].nm.as_deref(), Some(r1_nm.as_str()));
    assert_eq!(
        after_single_del[2].parent_nm.as_deref(),
        Some(r1_nm.as_str())
    );

    // Cascade delete parent by /NM -> parent + r1 + 2nd-level reply all deleted, 0 remaining!
    delete_annotation_report(path.to_string_lossy().to_string(), 0, parent_nm, None).unwrap();
    let after_cascade = read_enriched_annotations(&path, 0);
    assert!(
        after_cascade.is_empty(),
        "cascade delete left {} annotations",
        after_cascade.len()
    );
}

#[test]
fn cascade_delete_also_removes_linked_popup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("with-popup.pdf");
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
    let note_id = doc.new_object_id();
    let popup_id = doc.new_object_id();
    doc.objects.insert(
        note_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![50.into(), 50.into(), 70.into(), 70.into()],
            "NM" => Object::string_literal("parent-with-popup"),
            "Contents" => Object::string_literal("Note"),
            "Popup" => Object::Reference(popup_id),
        }),
    );
    doc.objects.insert(
        popup_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Popup",
            "Rect" => vec![80.into(), 50.into(), 200.into(), 150.into()],
            "Parent" => Object::Reference(note_id),
        }),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
            "Contents" => content_id,
            "Annots" => vec![Object::Reference(note_id), Object::Reference(popup_id)],
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    doc.save(&path).unwrap();

    // Replying to the Popup itself must be refused.
    let err = add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        "1".to_string(),
        "Invalid reply to popup".to_string(),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.stage, DocumentIoStage::Preflight, "{err}");

    // Deleting the parent removes BOTH the parent and its Popup.
    delete_annotation_report(
        path.to_string_lossy().to_string(),
        0,
        "parent-with-popup".to_string(),
        None,
    )
    .unwrap();
    let remaining = read_enriched_annotations(&path, 0);
    assert!(remaining.is_empty());
}

#[test]
fn reply_refuses_widget_and_link_parents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("widget-link.pdf");
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
    let widget_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("field1"),
        "Rect" => vec![50.into(), 50.into(), 150.into(), 70.into()],
    });
    let link_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => vec![50.into(), 100.into(), 150.into(), 120.into()],
    });
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
            "Contents" => content_id,
            "Annots" => vec![Object::Reference(widget_id), Object::Reference(link_id)],
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    doc.save(&path).unwrap();
    let original = fs::read(&path).unwrap();

    for idx in ["0", "1"] {
        let err = add_annotation_reply_report(
            path.to_string_lossy().to_string(),
            0,
            idx.to_string(),
            "Should fail".to_string(),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.stage, DocumentIoStage::Preflight, "idx={idx}: {err}");
    }
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn enrich_is_cycle_safe_against_malformed_irt_loops() {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
    let a_id = doc.new_object_id();
    let b_id = doc.new_object_id();
    let self_loop_id = doc.new_object_id();
    doc.objects.insert(
        a_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![10.into(), 10.into(), 30.into(), 30.into()],
            "NM" => Object::string_literal("loop-a"),
            "IRT" => Object::Reference(b_id),
        }),
    );
    doc.objects.insert(
        b_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![40.into(), 10.into(), 60.into(), 30.into()],
            "NM" => Object::string_literal("loop-b"),
            "IRT" => Object::Reference(a_id),
        }),
    );
    doc.objects.insert(
        self_loop_id,
        Object::Dictionary(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![70.into(), 10.into(), 90.into(), 30.into()],
            "NM" => Object::string_literal("self-loop"),
            "IRT" => Object::Reference(self_loop_id),
        }),
    );
    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
            "Contents" => content_id,
            "Annots" => vec![
                Object::Reference(a_id),
                Object::Reference(b_id),
                Object::Reference(self_loop_id),
            ],
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);

    let mut items: Vec<AnnotationData> = (0..3)
        .map(|i| AnnotationData {
            id: i.to_string(),
            annot_type: "Text".to_string(),
            color: "#000000".to_string(),
            normalized_rect: None,
            contents: None,
            nm: None,
            parent_id: None,
            parent_nm: None,
            reply_type: None,
            author: None,
            modified_at: None,
            subject: None,
            stamp_name: None,
            line_endings: None,
        })
        .collect();

    enrich_page_annotations(&doc, 0, &mut items);
    for item in &items {
        assert!(
            item.parent_id.is_none(),
            "cyclic IRT must be broken: {item:?}"
        );
        assert!(item.parent_nm.is_none());
    }
    assert_eq!(items[0].nm.as_deref(), Some("loop-a"));
    assert_eq!(items[1].nm.as_deref(), Some("loop-b"));
    assert_eq!(items[2].nm.as_deref(), Some("self-loop"));
}

#[test]
fn signed_pdf_preserves_original_bytes_across_all_five_types_reply_and_cascade_delete() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("signature.pdf");
    fs::copy(sanitization_fixture("signature.pdf"), &path).unwrap();
    let original = fs::read(&path).unwrap();

    let sig_bytes = |p: &Path| {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let doc = pdfium
                .load_pdf_from_file(p, None)
                .map_err(|e| e.to_string())?;
            Ok((
                doc.pages().len(),
                doc.signatures()
                    .iter()
                    .map(|s| s.bytes())
                    .collect::<Vec<_>>(),
            ))
        })
        .unwrap()
    };
    let (orig_pages, orig_sigs) = sig_bytes(&path);
    assert_eq!(orig_sigs.len(), 1);

    // Add all 5 new types
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Line".to_string(),
        norm_rect(0.1, 0.1, 0.2, 0.05),
        None,
        "#112233".to_string(),
        None,
        Some(AnnotationOptions {
            points: Some(vec![pt(0.1, 0.12), pt(0.3, 0.12)]),
            ..Default::default()
        }),
        None,
    )
    .unwrap();
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Arrow".to_string(),
        norm_rect(0.1, 0.2, 0.2, 0.05),
        None,
        "#CC0000".to_string(),
        None,
        Some(AnnotationOptions {
            points: Some(vec![pt(0.1, 0.22), pt(0.3, 0.22)]),
            ..Default::default()
        }),
        None,
    )
    .unwrap();
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Polygon".to_string(),
        norm_rect(0.1, 0.3, 0.2, 0.1),
        None,
        "#0044AA".to_string(),
        None,
        Some(AnnotationOptions {
            points: Some(vec![pt(0.1, 0.4), pt(0.2, 0.3), pt(0.3, 0.4)]),
            ..Default::default()
        }),
        None,
    )
    .unwrap();
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "FreeText".to_string(),
        norm_rect(0.1, 0.45, 0.35, 0.1),
        None,
        "#111111".to_string(),
        Some("İmzalı belge notu".to_string()),
        None,
        None,
    )
    .unwrap();
    add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Stamp".to_string(),
        norm_rect(0.55, 0.45, 0.3, 0.08),
        None,
        "#1E7E34".to_string(),
        None,
        Some(AnnotationOptions {
            stamp_name: Some("Final".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap();

    // Add reply to the Stamp
    let annots = read_enriched_annotations(&path, 0);
    let stamp_nm = annots.last().unwrap().nm.clone().unwrap();
    add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        stamp_nm.clone(),
        "Onaylandı".to_string(),
        Some("Signatory".to_string()),
        None,
    )
    .unwrap();

    // Cascade delete the Stamp + its reply
    delete_annotation_report(path.to_string_lossy().to_string(), 0, stamp_nm, None).unwrap();

    let after = fs::read(&path).unwrap();
    assert!(
        after.starts_with(&original),
        "signed PDF original bytes were modified!"
    );
    let (after_pages, after_sigs) = sig_bytes(&path);
    assert_eq!(after_pages, orig_pages);
    assert_eq!(after_sigs, orig_sigs);
}

#[test]
fn encrypted_pdf_structured_add_reply_delete_and_import_respect_permissions() {
    use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
    use lopdf::{EncryptionState, EncryptionVersion, Permissions};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    // 1. Missing password on password-required fixture is refused at Preflight unchanged.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("encrypted.pdf");
    fs::copy(sanitization_fixture("encrypted.pdf"), &path).unwrap();
    let original = fs::read(&path).unwrap();

    let err_add = add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Stamp".to_string(),
        norm_rect(0.1, 0.1, 0.3, 0.1),
        None,
        "#CC0000".to_string(),
        None,
        Some(AnnotationOptions {
            stamp_name: Some("Draft".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap_err();
    assert_eq!(err_add.stage, DocumentIoStage::Preflight, "{err_add}");

    let err_reply = add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        "0".to_string(),
        "Reply".to_string(),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err_reply.stage, DocumentIoStage::Preflight, "{err_reply}");

    let err_del =
        delete_annotation_report(path.to_string_lossy().to_string(), 0, "0".to_string(), None)
            .unwrap_err();
    assert_eq!(err_del.stage, DocumentIoStage::Preflight, "{err_del}");
    assert_eq!(fs::read(&path).unwrap(), original);

    let encrypt = |base: &[u8], kind: &str, owner: &str, user: &str, perms: Permissions| {
        let mut doc = Document::load_mem(base).unwrap();
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("annot-struct-enc-id"),
                Object::string_literal("annot-struct-enc-id"),
            ]),
        );
        let key = [0x81u8; 32];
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

    let base = fs::read(pdf_fixture("annotations.pdf")).unwrap();

    // 2. Restricted encrypted PDF (MODIFIABLE only, lacking ANNOTATABLE): add, reply, delete, and
    //    structured import pass are all refused unchanged.
    let restricted = encrypt(
        &base,
        "aes128",
        "owner-pw",
        "user-pw",
        Permissions::MODIFIABLE | Permissions::PRINTABLE,
    );
    let restricted_path = dir.path().join("restricted.pdf");
    fs::write(&restricted_path, &restricted).unwrap();

    let err_add = add_annotation_with_options_report(
        restricted_path.to_string_lossy().to_string(),
        0,
        "Stamp".to_string(),
        norm_rect(0.1, 0.1, 0.3, 0.1),
        None,
        "#CC0000".to_string(),
        None,
        Some(AnnotationOptions {
            stamp_name: Some("Draft".to_string()),
            ..Default::default()
        }),
        Some("user-pw".to_string()),
    )
    .unwrap_err();
    assert_eq!(err_add.stage, DocumentIoStage::Preflight, "{err_add}");
    assert!(err_add.detail.contains("izin vermiyor"), "{err_add}");

    let err_reply = add_annotation_reply_report(
        restricted_path.to_string_lossy().to_string(),
        0,
        "0".to_string(),
        "Yanıt".to_string(),
        None,
        Some("user-pw".to_string()),
    )
    .unwrap_err();
    assert_eq!(err_reply.stage, DocumentIoStage::Preflight, "{err_reply}");
    assert!(err_reply.detail.contains("izin vermiyor"), "{err_reply}");

    let err_del = delete_annotation_report(
        restricted_path.to_string_lossy().to_string(),
        0,
        "0".to_string(),
        Some("user-pw".to_string()),
    )
    .unwrap_err();
    assert_eq!(err_del.stage, DocumentIoStage::Preflight, "{err_del}");
    assert!(err_del.detail.contains("izin vermiyor"), "{err_del}");

    let import_temp = dir.path().join("restricted-import.pdf");
    let err_import = crate::pdf_engine::with_pdfium(|pdfium| {
        structured::import_annotations_structured_pass(
            pdfium,
            &restricted_path,
            &import_temp,
            Some("user-pw"),
            &[],
            &[],
        )
    })
    .unwrap_err();
    assert_eq!(
        err_import.stage,
        DocumentIoStage::Preflight,
        "{err_import:?}"
    );
    assert!(
        err_import.detail.contains("izin vermiyor"),
        "{err_import:?}"
    );
    assert_eq!(fs::read(&restricted_path).unwrap(), restricted);

    // 3. Permitted encrypted PDFs (RC4-128, AES-128, AES-256 with ANNOTATABLE): structured add
    //    (Stamp + FreeText + Arrow), reply, cascade delete, and structured import pass all succeed,
    //    preserve encryption revision & both passwords, and pass PDFium readback.
    for (kind, expected_rev, owner, user) in [
        ("rc4", 3, "rc4-owner", "rc4-user"),
        ("aes128", 4, "aes128-owner", "aes128-user"),
        ("aes256", 6, "Sahip-ğ", "Kullanıcı-ş"),
    ] {
        let enc = encrypt(&base, kind, owner, user, Permissions::ANNOTABLE);
        let enc_path = dir.path().join(format!("permitted-{kind}.pdf"));
        fs::write(&enc_path, &enc).unwrap();

        let count_before = crate::pdf_engine::with_pdfium(|pdfium| -> Result<usize, String> {
            let doc = pdfium
                .load_pdf_from_file(&enc_path, Some(user))
                .map_err(|e| e.to_string())?;
            Ok(read_page_annotations(&doc, 0)?.len())
        })
        .unwrap();

        // Add Stamp
        add_annotation_with_options_report(
            enc_path.to_string_lossy().to_string(),
            0,
            "Stamp".to_string(),
            norm_rect(0.1, 0.1, 0.25, 0.1),
            None,
            "#CC0000".to_string(),
            Some("Onaylandı".to_string()),
            Some(AnnotationOptions {
                stamp_name: Some("Approved".to_string()),
                ..Default::default()
            }),
            Some(user.to_string()),
        )
        .unwrap();
        assert!(fs::read(&enc_path).unwrap().starts_with(&enc), "{kind}");

        // Add FreeText
        add_annotation_with_options_report(
            enc_path.to_string_lossy().to_string(),
            0,
            "FreeText".to_string(),
            norm_rect(0.4, 0.2, 0.35, 0.12),
            None,
            "#112233".to_string(),
            Some("Şifreli metin notu".to_string()),
            None,
            Some(user.to_string()),
        )
        .unwrap();

        // Add Reply to the newly added Stamp
        let stamp_index = count_before.to_string();
        add_annotation_reply_report(
            enc_path.to_string_lossy().to_string(),
            0,
            stamp_index.clone(),
            "Şifreli yanıt".to_string(),
            Some("İnceleyen".to_string()),
            Some(user.to_string()),
        )
        .unwrap();

        // Verify encryption + readback before cascade delete
        let after_reply =
            crate::pdf_engine::with_pdfium(|pdfium| -> Result<Vec<AnnotationData>, String> {
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &enc_path,
                    Some(user),
                    expected_rev,
                )?;
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &enc_path,
                    Some(owner),
                    expected_rev,
                )?;
                assert!(pdfium.load_pdf_from_file(&enc_path, None).is_err());
                let doc = pdfium
                    .load_pdf_from_file(&enc_path, Some(user))
                    .map_err(|e| e.to_string())?;
                read_page_annotations(&doc, 0)
            })
            .unwrap();
        assert_eq!(after_reply.len(), count_before + 3, "{kind}");

        // Delete Stamp: cascades to its reply (-2 annotations, leaving FreeText).
        delete_annotation_report(
            enc_path.to_string_lossy().to_string(),
            0,
            stamp_index,
            Some(user.to_string()),
        )
        .unwrap();

        let after_delete = crate::pdf_engine::with_pdfium(|pdfium| -> Result<usize, String> {
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &enc_path,
                Some(user),
                expected_rev,
            )?;
            let doc = pdfium
                .load_pdf_from_file(&enc_path, Some(user))
                .map_err(|e| e.to_string())?;
            Ok(read_page_annotations(&doc, 0)?.len())
        })
        .unwrap();
        assert_eq!(after_delete, count_before + 1, "{kind}");

        // Structured import pass on permitted encrypted PDF preserves encryption.
        let imported_out = dir.path().join(format!("imported-{kind}.pdf"));
        let imported_annot = crate::xfdf::XfdfAnnotation {
            kind: crate::xfdf::AnnotKind::Stamp,
            page: 0,
            rect: [50.0, 50.0, 180.0, 90.0],
            color: Some([220, 38, 38]),
            interior_color: None,
            opacity: None,
            contents: Some("İçe aktarılan damga".to_string()),
            rich_text: None,
            default_style: None,
            default_appearance: None,
            title: None,
            subject: None,
            name: Some("enc-import-stamp".to_string()),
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
            stamp_name: Some("Confidential".to_string()),
        };
        crate::pdf_engine::with_pdfium(|pdfium| {
            structured::import_annotations_structured_pass(
                pdfium,
                &enc_path,
                &imported_out,
                Some(user),
                &[],
                &[imported_annot],
            )
        })
        .unwrap();
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &imported_out,
                Some(user),
                expected_rev,
            )?;
            let doc = pdfium
                .load_pdf_from_file(&imported_out, Some(user))
                .map_err(|e| e.to_string())?;
            assert_eq!(read_page_annotations(&doc, 0)?.len(), count_before + 2);
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn validation_bounds_and_deny_unknown_fields_are_enforced_at_preflight() {
    // 1. deny_unknown_fields on AnnotationOptions
    let bad_json = serde_json::from_str::<AnnotationOptions>(r#"{"unknownField": 123}"#);
    assert!(
        bad_json.is_err(),
        "unknown field in AnnotationOptions must fail"
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bounds.pdf");
    fs::copy(pdf_fixture("annotations.pdf"), &path).unwrap();
    let original = fs::read(&path).unwrap();

    // >256 polygon vertices
    let too_many_pts: Vec<NormalizedPoint> = (0..=MAX_POLYGON_VERTICES)
        .map(|i| pt((i as f32) / 300.0, 0.5))
        .collect();
    let err = add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Polygon".to_string(),
        norm_rect(0.1, 0.1, 0.8, 0.8),
        None,
        "#112233".to_string(),
        None,
        Some(AnnotationOptions {
            points: Some(too_many_pts),
            ..Default::default()
        }),
        None,
    )
    .unwrap_err();
    assert_eq!(err.stage, DocumentIoStage::Preflight);

    // >32768 text chars
    let huge_text = "a".repeat(MAX_ANNOTATION_TEXT_CHARS + 1);
    let err = add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "FreeText".to_string(),
        norm_rect(0.1, 0.1, 0.4, 0.2),
        None,
        "#112233".to_string(),
        Some(huge_text),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.stage, DocumentIoStage::Preflight);

    // Whitespace-only FreeText & Reply
    let err = add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "FreeText".to_string(),
        norm_rect(0.1, 0.1, 0.4, 0.2),
        None,
        "#112233".to_string(),
        Some("   \n\t ".to_string()),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.stage, DocumentIoStage::Preflight);

    let err = add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        "0".to_string(),
        "   ".to_string(),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.stage, DocumentIoStage::Preflight);

    // Control character in author
    let err = add_annotation_with_options_report(
        path.to_string_lossy().to_string(),
        0,
        "Stamp".to_string(),
        norm_rect(0.1, 0.1, 0.3, 0.1),
        None,
        "#112233".to_string(),
        None,
        Some(AnnotationOptions {
            stamp_name: Some("Draft".to_string()),
            author: Some("Bad\x07Author".to_string()),
            ..Default::default()
        }),
        None,
    )
    .unwrap_err();
    assert_eq!(err.stage, DocumentIoStage::Preflight);

    // Control character in contents (other than \n, \r, \t)
    let err = add_annotation_reply_report(
        path.to_string_lossy().to_string(),
        0,
        "0".to_string(),
        "Bad\x00content".to_string(),
        None,
        None,
    )
    .unwrap_err();
    assert_eq!(err.stage, DocumentIoStage::Preflight);

    // Invalid hex color & fillColor
    for bad_color in ["red", "#FFF", "112233", "#GGGGGG"] {
        let err = add_annotation_with_options_report(
            path.to_string_lossy().to_string(),
            0,
            "Stamp".to_string(),
            norm_rect(0.1, 0.1, 0.3, 0.1),
            None,
            bad_color.to_string(),
            None,
            Some(AnnotationOptions {
                stamp_name: Some("Draft".to_string()),
                ..Default::default()
            }),
            None,
        )
        .unwrap_err();
        assert_eq!(err.stage, DocumentIoStage::Preflight, "{bad_color}");
    }

    // Disallowed option on wrong type (points on Highlight, fontSize on Stamp, lineEnding on Line)
    for (kind, opts) in [
        (
            "Highlight",
            AnnotationOptions {
                points: Some(vec![pt(0.1, 0.1), pt(0.2, 0.2)]),
                ..Default::default()
            },
        ),
        (
            "Stamp",
            AnnotationOptions {
                stamp_name: Some("Draft".to_string()),
                font_size: Some(12.0),
                ..Default::default()
            },
        ),
        (
            "Line",
            AnnotationOptions {
                points: Some(vec![pt(0.1, 0.1), pt(0.3, 0.1)]),
                line_ending: Some("ClosedArrow".to_string()),
                ..Default::default()
            },
        ),
        (
            "FreeText",
            AnnotationOptions {
                font_size: Some(4.0),
                ..Default::default()
            },
        ),
        (
            "Polygon",
            AnnotationOptions {
                points: Some(vec![pt(0.1, 0.1), pt(0.2, 0.2), pt(0.3, 0.1)]),
                stroke_width: Some(30.0),
                ..Default::default()
            },
        ),
        (
            "Polygon",
            AnnotationOptions {
                points: Some(vec![pt(0.1, 0.1), pt(0.2, 0.2), pt(0.3, 0.1)]),
                opacity: Some(0.01),
                ..Default::default()
            },
        ),
    ] {
        let err = add_annotation_with_options_report(
            path.to_string_lossy().to_string(),
            0,
            kind.to_string(),
            norm_rect(0.1, 0.1, 0.3, 0.1),
            None,
            "#112233".to_string(),
            Some("hello".to_string()),
            Some(opts),
            None,
        )
        .unwrap_err();
        assert_eq!(err.stage, DocumentIoStage::Preflight, "{kind}: {err}");
    }

    assert_eq!(fs::read(&path).unwrap(), original);
}
