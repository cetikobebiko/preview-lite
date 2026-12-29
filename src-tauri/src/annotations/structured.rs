//! Madde 17 yapısal artımlı annotation yazıcıları (`Line`, `Arrow`, `Polygon`, `FreeText`,
//! `Stamp`, `/IRT` yanıtları ve BFS cascade delete).
//!
//! AGENTS.md sınırları içindedir: yalnız izole job worker'da, `atomic_write_pdf` içinde,
//! `document_structure::StructureWriter` (`lopdf::IncrementalDocument`) üzerinden artımlı
//! yazılır. Tüm koordinat dönüşümleri PDFium `PageDisplayTransform::for_page` ile yapılır; kayıt
//! sonrasında çıktı PDFium ile yeniden açılarak doğrulanır.

use super::{
    new_annotation_nm, open_pdfium_doc, page_annotation_fingerprints, pdf_date_utc,
    validate_annotation_options, validate_author, validate_hex_color, validate_normalized_rect,
    validate_page_index, validate_text_contents, AnnotationOptions, NormalizedPageRect,
    MAX_ANNOT_ID_CHARS, MIN_LINE_LENGTH_PT,
};
use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure, DocumentIoStage,
};
use crate::document_structure::{check_page_count_with_permission, StructureWriter};
use crate::forms::author::visual_dims_and_matrix;
use crate::forms::{decode_pdf_text, parse_hex_color, resolve_obj, MAX_STRUCTURAL_DEPTH};
use crate::incremental_save::FPDF_FULL_REWRITE;
use crate::page_marks::{win_ansi, SYSTEM_FONT_CANDIDATES};
use crate::pdf_permissions::{check_file_permission, RequiredPermission};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use pdfium_render::prelude::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::os::raw::{c_int, c_ulong};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const FPDF_FONT_TRUETYPE: c_int = 2;
/// `/F 4` = Print bayrağı (ISO 32000-1 Tablo 165).
const ANNOT_FLAG_PRINT: i64 = 4;
/// `/F 2` = Hidden bayrağı (IRT yanıtları ebeveyn üzerinde yapışkan not ikonu çizmesin).
const ANNOT_FLAG_HIDDEN: i64 = 2;

const DEFAULT_STROKE_WIDTH: f32 = 2.0;
const DEFAULT_OPACITY: f32 = 1.0;
const DEFAULT_STAMP_OPACITY: f32 = 0.9;
const DEFAULT_FONT_SIZE: f32 = 12.0;

const REFUSED_REPLY_PARENT_SUBTYPES: &[&str] = &["Popup", "Link", "Widget", "XfaWidget"];

fn fmt_num(value: f32) -> String {
    let rounded = (f64::from(value) * 10_000.0).round() / 10_000.0;
    let text = format!("{rounded:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn pdf_ascii_string(value: &str) -> Object {
    Object::String(value.as_bytes().to_vec(), StringFormat::Literal)
}

/// ASCII dışı karakterler için `0xFE 0xFF` BOM'lu UTF-16BE (Türkçe `ğ Ğ ş Ş ı İ ö Ö ü Ü ç Ç`
/// kayıpsız); saf ASCII için literal string.
fn pdf_text_string(value: &str) -> Object {
    if value.is_ascii() {
        Object::String(value.as_bytes().to_vec(), StringFormat::Literal)
    } else {
        let mut bytes = Vec::with_capacity(2 + value.len() * 2);
        bytes.extend_from_slice(&[0xFE, 0xFF]);
        for unit in value.encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        Object::String(bytes, StringFormat::Hexadecimal)
    }
}

fn rgb_array(rgb: [f32; 3]) -> Object {
    Object::Array(
        rgb.iter()
            .map(|v| Object::Real(v.clamp(0.0, 1.0)))
            .collect(),
    )
}

fn rect_object(rect: [f32; 4]) -> Object {
    Object::Array(rect.iter().map(|v| Object::Real(*v)).collect())
}

fn page_rotation_degrees(page: &PdfPage<'_>) -> u16 {
    match page.rotation().unwrap_or(PdfPageRenderRotation::None) {
        PdfPageRenderRotation::None => 0,
        PdfPageRenderRotation::Degrees90 => 90,
        PdfPageRenderRotation::Degrees180 => 180,
        PdfPageRenderRotation::Degrees270 => 270,
    }
}

/// Sayfanın `/Annots` dizisine `annot_id` referansını ekler (inline veya indirect `/Annots`).
fn append_page_annot(
    writer: &mut StructureWriter,
    page_id: ObjectId,
    annot_id: ObjectId,
) -> Result<(), DocumentIoFailure> {
    let annots_ref = writer
        .dict(page_id)?
        .get(b"Annots")
        .ok()
        .and_then(|obj| obj.as_reference().ok());

    if let Some(arr_id) = annots_ref {
        let mut items = writer
            .object(arr_id)?
            .as_array()
            .map_err(|_| DocumentIoFailure::preflight("Sayfa /Annots dizisi geçersiz"))?
            .clone();
        items.push(Object::Reference(annot_id));
        writer.set(arr_id, Object::Array(items));
    } else {
        let mut existing = match writer.dict(page_id)?.get(b"Annots") {
            Ok(Object::Array(items)) => items.clone(),
            Ok(other) => writer
                .resolve(other)?
                .as_array()
                .map_err(|_| DocumentIoFailure::preflight("Sayfa /Annots dizisi geçersiz"))?
                .clone(),
            Err(_) => Vec::new(),
        };
        existing.push(Object::Reference(annot_id));
        writer.edit(page_id, |dict| {
            dict.set("Annots", Object::Array(existing));
        })?;
    }
    Ok(())
}

/// Sayfanın `/Annots` dizisini ve indirect ise `ObjectId`'sini okur.
fn read_page_annots_array(
    writer: &StructureWriter,
    page_id: ObjectId,
) -> Result<(Option<ObjectId>, Vec<Object>), DocumentIoFailure> {
    let page_dict = writer.dict(page_id)?;
    let Ok(raw) = page_dict.get(b"Annots") else {
        return Ok((None, Vec::new()));
    };
    if let Ok(arr_id) = raw.as_reference() {
        let items = writer
            .object(arr_id)?
            .as_array()
            .map_err(|_| DocumentIoFailure::preflight("Sayfa /Annots dizisi geçersiz"))?
            .clone();
        Ok((Some(arr_id), items))
    } else {
        let items = writer
            .resolve(raw)?
            .as_array()
            .map_err(|_| DocumentIoFailure::preflight("Sayfa /Annots dizisi geçersiz"))?
            .clone();
        Ok((None, items))
    }
}

/// `annot_id` çözüm kuralı (#99 §1): saf ASCII rakam ise 0-tabanlı indeks, değilse sayfa içinde
/// benzersiz `/NM` eşleşmesi.
fn resolve_annot_index(
    writer: &StructureWriter,
    annots: &[Object],
    annot_id: &str,
) -> Result<usize, DocumentIoFailure> {
    if annot_id.is_empty()
        || annot_id.chars().count() > MAX_ANNOT_ID_CHARS
        || annot_id.chars().any(char::is_control)
    {
        return Err(DocumentIoFailure::preflight(
            "Annotation kimliği geçersiz veya boş",
        ));
    }
    if annot_id.bytes().all(|b| b.is_ascii_digit()) {
        let index = annot_id.parse::<usize>().map_err(|_| {
            DocumentIoFailure::preflight(format!(
                "Annotation indeksi aralık dışında: {annot_id} >= {}",
                annots.len()
            ))
        })?;
        if index >= annots.len() {
            return Err(DocumentIoFailure::preflight(format!(
                "Annotation indeksi aralık dışında: {index} >= {}",
                annots.len()
            )));
        }
        return Ok(index);
    }

    let mut matched = Vec::new();
    for (idx, entry) in annots.iter().enumerate() {
        let Ok(dict) = writer.resolve(entry).and_then(|o| {
            o.as_dict()
                .map_err(|_| DocumentIoFailure::preflight("Annotation sözlük değil"))
        }) else {
            continue;
        };
        let nm = dict
            .get(b"NM")
            .ok()
            .and_then(|obj| writer.resolve(obj).ok())
            .and_then(|obj| obj.as_str().ok())
            .map(decode_pdf_text);
        if nm.as_deref() == Some(annot_id) {
            matched.push(idx);
        }
    }

    match matched.as_slice() {
        [single] => Ok(*single),
        [] => Err(DocumentIoFailure::preflight(format!(
            "Annotation bulunamadı (/NM): {annot_id}"
        ))),
        _ => Err(DocumentIoFailure::preflight(format!(
            "Annotation /NM birden fazla öğeyle eşleşiyor: {annot_id}"
        ))),
    }
}

fn add_ext_gstate(writer: &mut StructureWriter, opacity: f32) -> ObjectId {
    writer.add(dictionary! {
        "Type" => "ExtGState",
        "ca" => Object::Real(opacity),
        "CA" => Object::Real(opacity),
    })
}

fn build_line_or_arrow_ap(
    writer: &mut StructureWriter,
    p1: [f32; 2],
    p2: [f32; 2],
    rgb: [f32; 3],
    stroke_width: f32,
    opacity: f32,
    arrow_style: Option<&str>,
) -> ([f32; 4], ObjectId) {
    let dx = p2[0] - p1[0];
    let dy = p2[1] - p1[1];
    let len = dx.hypot(dy);
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;

    let pad = stroke_width.max(1.0);
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        p1[0].min(p2[0]),
        p1[1].min(p2[1]),
        p1[0].max(p2[0]),
        p1[1].max(p2[1]),
    );

    let arrow_geom = arrow_style.map(|style| {
        let hl = (stroke_width * 4.5).clamp(8.0, 36.0).min(len * 0.6);
        let hw = hl * 0.45;
        let bx = p2[0] - ux * hl;
        let by = p2[1] - uy * hl;
        let w1 = [bx + px * hw, by + py * hw];
        let w2 = [bx - px * hw, by - py * hw];
        for pt in [w1, w2] {
            min_x = min_x.min(pt[0]);
            min_y = min_y.min(pt[1]);
            max_x = max_x.max(pt[0]);
            max_y = max_y.max(pt[1]);
        }
        (style, [bx, by], w1, w2)
    });

    let rx0 = min_x - pad;
    let ry0 = min_y - pad;
    let rx1 = max_x + pad;
    let ry1 = max_y + pad;
    let rw = (rx1 - rx0).max(1.0);
    let rh = (ry1 - ry0).max(1.0);

    let mut content = String::new();
    content.push_str("q\n");
    let mut resources = Dictionary::new();
    if opacity < 1.0 - 1e-4 {
        let gs_id = add_ext_gstate(writer, opacity);
        resources.set(
            "ExtGState",
            dictionary! { "GS0" => Object::Reference(gs_id) },
        );
        content.push_str("/GS0 gs\n");
    }

    let r = fmt_num(rgb[0]);
    let g = fmt_num(rgb[1]);
    let b = fmt_num(rgb[2]);
    let w = fmt_num(stroke_width);

    match arrow_geom {
        None => {
            content.push_str(&format!(
                "1 J {w} w {r} {g} {b} RG {} {} m {} {} l S\n",
                fmt_num(p1[0] - rx0),
                fmt_num(p1[1] - ry0),
                fmt_num(p2[0] - rx0),
                fmt_num(p2[1] - ry0),
            ));
        }
        Some(("ClosedArrow", base, w1, w2)) => {
            content.push_str(&format!(
                "1 J {w} w {r} {g} {b} RG {} {} m {} {} l S\n",
                fmt_num(p1[0] - rx0),
                fmt_num(p1[1] - ry0),
                fmt_num(base[0] - rx0),
                fmt_num(base[1] - ry0),
            ));
            content.push_str(&format!(
                "{r} {g} {b} rg {} {} m {} {} l {} {} l h f\n",
                fmt_num(p2[0] - rx0),
                fmt_num(p2[1] - ry0),
                fmt_num(w1[0] - rx0),
                fmt_num(w1[1] - ry0),
                fmt_num(w2[0] - rx0),
                fmt_num(w2[1] - ry0),
            ));
        }
        Some((_, _, w1, w2)) => {
            // OpenArrow
            content.push_str(&format!(
                "1 J 1 j {w} w {r} {g} {b} RG {} {} m {} {} l S\n",
                fmt_num(p1[0] - rx0),
                fmt_num(p1[1] - ry0),
                fmt_num(p2[0] - rx0),
                fmt_num(p2[1] - ry0),
            ));
            content.push_str(&format!(
                "{} {} m {} {} l {} {} l S\n",
                fmt_num(w1[0] - rx0),
                fmt_num(w1[1] - ry0),
                fmt_num(p2[0] - rx0),
                fmt_num(p2[1] - ry0),
                fmt_num(w2[0] - rx0),
                fmt_num(w2[1] - ry0),
            ));
        }
    }
    content.push_str("Q\n");

    let stream_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "FormType" => 1,
        "BBox" => rect_object([0.0, 0.0, rw, rh]),
        "Resources" => Object::Dictionary(resources),
    };
    let ap_id = writer.add(Stream::new(stream_dict, content.into_bytes()));
    ([rx0, ry0, rx1, ry1], ap_id)
}

fn build_polygon_ap(
    writer: &mut StructureWriter,
    vertices: &[[f32; 2]],
    stroke_rgb: [f32; 3],
    fill_rgb: Option<[f32; 3]>,
    stroke_width: f32,
    opacity: f32,
) -> ([f32; 4], ObjectId) {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    );
    for &[x, y] in vertices {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    let pad = stroke_width.max(1.0);
    let rx0 = min_x - pad;
    let ry0 = min_y - pad;
    let rx1 = max_x + pad;
    let ry1 = max_y + pad;
    let rw = (rx1 - rx0).max(1.0);
    let rh = (ry1 - ry0).max(1.0);

    let mut content = String::new();
    content.push_str("q\n");
    let mut resources = Dictionary::new();
    if opacity < 1.0 - 1e-4 {
        let gs_id = add_ext_gstate(writer, opacity);
        resources.set(
            "ExtGState",
            dictionary! { "GS0" => Object::Reference(gs_id) },
        );
        content.push_str("/GS0 gs\n");
    }

    content.push_str(&format!(
        "1 j {} w {} {} {} RG\n",
        fmt_num(stroke_width),
        fmt_num(stroke_rgb[0]),
        fmt_num(stroke_rgb[1]),
        fmt_num(stroke_rgb[2]),
    ));
    if let Some(frgb) = fill_rgb {
        content.push_str(&format!(
            "{} {} {} rg\n",
            fmt_num(frgb[0]),
            fmt_num(frgb[1]),
            fmt_num(frgb[2]),
        ));
    }
    for (idx, &[x, y]) in vertices.iter().enumerate() {
        let op = if idx == 0 { "m" } else { "l" };
        content.push_str(&format!("{} {} {op}\n", fmt_num(x - rx0), fmt_num(y - ry0)));
    }
    let paint = if fill_rgb.is_some() { "h B\n" } else { "h S\n" };
    content.push_str(paint);
    content.push_str("Q\n");

    let stream_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "FormType" => 1,
        "BBox" => rect_object([0.0, 0.0, rw, rh]),
        "Resources" => Object::Dictionary(resources),
    };
    let ap_id = writer.add(Stream::new(stream_dict, content.into_bytes()));
    ([rx0, ry0, rx1, ry1], ap_id)
}

// ---------------------------------------------------------------------------
// Stamp `/AP /N`
// ---------------------------------------------------------------------------

fn stamp_label(stamp_name: &str) -> &'static str {
    match stamp_name {
        "Approved" => "APPROVED",
        "Draft" => "DRAFT",
        "Confidential" => "CONFIDENTIAL",
        "Reviewed" => "REVIEWED",
        "Final" => "FINAL",
        "NotApproved" => "NOT APPROVED",
        "Experimental" => "EXPERIMENTAL",
        "AsIs" => "AS IS",
        "Expired" => "EXPIRED",
        "NotForPublicRelease" => "NOT FOR PUBLIC RELEASE",
        "Sold" => "SOLD",
        "Departmental" => "DEPARTMENTAL",
        "ForComment" => "FOR COMMENT",
        "TopSecret" => "TOP SECRET",
        "ForPublicRelease" => "FOR PUBLIC RELEASE",
        _ => "STAMP",
    }
}

/// Helvetica-Bold AFM karakter genişliği (1/1000 em).
fn helvetica_bold_char_width_em(c: char) -> f32 {
    let units: f32 = match c {
        'A' => 722.0,
        'B' => 722.0,
        'C' => 722.0,
        'D' => 722.0,
        'E' => 667.0,
        'F' => 611.0,
        'I' => 278.0,
        'L' => 611.0,
        'N' => 722.0,
        'O' => 778.0,
        'P' => 667.0,
        'R' => 722.0,
        'S' => 667.0,
        'T' => 611.0,
        'V' => 667.0,
        'W' => 944.0,
        ' ' => 278.0,
        _ => 700.0,
    };
    units / 1000.0
}

fn append_rounded_rect_path(out: &mut String, x: f32, y: f32, w: f32, h: f32, radius: f32) {
    let r = radius.min(w * 0.5).min(h * 0.5).max(0.0);
    if r <= 0.1 {
        out.push_str(&format!(
            "{} {} {} {} re\n",
            fmt_num(x),
            fmt_num(y),
            fmt_num(w),
            fmt_num(h)
        ));
        return;
    }
    const K: f32 = 0.552_284_8;
    let c = r * K;
    let x0 = x;
    let y0 = y;
    let x1 = x + w;
    let y1 = y + h;
    out.push_str(&format!("{} {} m\n", fmt_num(x0 + r), fmt_num(y0)));
    out.push_str(&format!("{} {} l\n", fmt_num(x1 - r), fmt_num(y0)));
    out.push_str(&format!(
        "{} {} {} {} {} {} c\n",
        fmt_num(x1 - r + c),
        fmt_num(y0),
        fmt_num(x1),
        fmt_num(y0 + r - c),
        fmt_num(x1),
        fmt_num(y0 + r),
    ));
    out.push_str(&format!("{} {} l\n", fmt_num(x1), fmt_num(y1 - r)));
    out.push_str(&format!(
        "{} {} {} {} {} {} c\n",
        fmt_num(x1),
        fmt_num(y1 - r + c),
        fmt_num(x1 - r + c),
        fmt_num(y1),
        fmt_num(x1 - r),
        fmt_num(y1),
    ));
    out.push_str(&format!("{} {} l\n", fmt_num(x0 + r), fmt_num(y1)));
    out.push_str(&format!(
        "{} {} {} {} {} {} c\n",
        fmt_num(x0 + r - c),
        fmt_num(y1),
        fmt_num(x0),
        fmt_num(y1 - r + c),
        fmt_num(x0),
        fmt_num(y1 - r),
    ));
    out.push_str(&format!("{} {} l\n", fmt_num(x0), fmt_num(y0 + r)));
    out.push_str(&format!(
        "{} {} {} {} {} {} c\n",
        fmt_num(x0),
        fmt_num(y0 + r - c),
        fmt_num(x0 + r - c),
        fmt_num(y0),
        fmt_num(x0 + r),
        fmt_num(y0),
    ));
    out.push_str("h\n");
}

fn build_stamp_ap(
    writer: &mut StructureWriter,
    rect_w: f32,
    rect_h: f32,
    page_rotation: u16,
    stamp_name: &str,
    rgb: [f32; 3],
    opacity: f32,
) -> ObjectId {
    let (vis_w, vis_h, matrix) = visual_dims_and_matrix(rect_w, rect_h, page_rotation);
    let label = stamp_label(stamp_name);

    let border_w = (vis_h * 0.06).clamp(1.2, 3.0);
    let outer_inset = border_w * 0.5;
    let outer_w = (vis_w - 2.0 * outer_inset).max(2.0);
    let outer_h = (vis_h - 2.0 * outer_inset).max(2.0);
    let radius = (vis_w.min(vis_h) * 0.14).clamp(2.0, 10.0);

    // Hafif renkli zemin (beyaza %88 yaklaştırılmış).
    let tint = [
        1.0 - (1.0 - rgb[0]) * 0.12,
        1.0 - (1.0 - rgb[1]) * 0.12,
        1.0 - (1.0 - rgb[2]) * 0.12,
    ];

    let mut content = String::new();
    content.push_str("q\n");
    content.push_str(&format!(
        "0 0 {} {} re W n\n",
        fmt_num(vis_w),
        fmt_num(vis_h)
    ));
    let mut resources = Dictionary::new();
    if opacity < 1.0 - 1e-4 {
        let gs_id = add_ext_gstate(writer, opacity);
        resources.set(
            "ExtGState",
            dictionary! { "GS0" => Object::Reference(gs_id) },
        );
        content.push_str("/GS0 gs\n");
    }

    // Dış yuvarlatılmış çerçeve + hafif renkli zemin.
    content.push_str(&format!(
        "{} w {} {} {} RG {} {} {} rg\n",
        fmt_num(border_w),
        fmt_num(rgb[0]),
        fmt_num(rgb[1]),
        fmt_num(rgb[2]),
        fmt_num(tint[0]),
        fmt_num(tint[1]),
        fmt_num(tint[2]),
    ));
    append_rounded_rect_path(
        &mut content,
        outer_inset,
        outer_inset,
        outer_w,
        outer_h,
        radius,
    );
    content.push_str("B\n");

    // İç ince çift çerçeve.
    let inner_inset = outer_inset + border_w * 1.45;
    if vis_w > inner_inset * 2.0 + 6.0 && vis_h > inner_inset * 2.0 + 4.0 {
        let inner_w = vis_w - 2.0 * inner_inset;
        let inner_h = vis_h - 2.0 * inner_inset;
        content.push_str(&format!(
            "{} w {} {} {} RG\n",
            fmt_num((border_w * 0.45).max(0.6)),
            fmt_num(rgb[0]),
            fmt_num(rgb[1]),
            fmt_num(rgb[2]),
        ));
        append_rounded_rect_path(
            &mut content,
            inner_inset,
            inner_inset,
            inner_w,
            inner_h,
            (radius - border_w).max(1.0),
        );
        content.push_str("S\n");
    }

    // Ortalanmış otomatik ölçekli Helvetica-Bold metin.
    let width_at_1pt: f32 = label.chars().map(helvetica_bold_char_width_em).sum();
    let text_pad_x = (inner_inset + 4.0).min(vis_w * 0.2);
    let text_pad_y = (inner_inset + 2.0).min(vis_h * 0.2);
    let avail_w = (vis_w - 2.0 * text_pad_x).max(4.0);
    let avail_h = (vis_h - 2.0 * text_pad_y).max(4.0);
    let font_size = (avail_w / width_at_1pt.max(0.1))
        .min(avail_h * 0.65)
        .clamp(5.0, 48.0);
    let text_w = width_at_1pt * font_size;
    let tx = (vis_w - text_w) * 0.5;
    let ty = (vis_h - font_size * 0.72) * 0.5;

    content.push_str(&format!(
        "BT /HelvB {} Tf {} {} {} rg {} {} Td ({label}) Tj ET\n",
        fmt_num(font_size),
        fmt_num(rgb[0]),
        fmt_num(rgb[1]),
        fmt_num(rgb[2]),
        fmt_num(tx),
        fmt_num(ty),
    ));
    content.push_str("Q\n");

    let font_id = writer.add(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => "WinAnsiEncoding",
    });
    resources.set(
        "Font",
        dictionary! { "HelvB" => Object::Reference(font_id) },
    );

    let mut stream_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "FormType" => 1,
        "BBox" => rect_object([0.0, 0.0, vis_w, vis_h]),
        "Resources" => Object::Dictionary(resources),
    };
    if let Some(m) = matrix {
        stream_dict.set(
            "Matrix",
            Object::Array(m.iter().map(|v| Object::Real(*v)).collect()),
        );
    }
    writer.add(Stream::new(stream_dict, content.into_bytes()))
}

// ---------------------------------------------------------------------------
// FreeText `/AP /N` (bellek-içi geçici PDFium belgesi + Unicode TTF gömme)
// ---------------------------------------------------------------------------

#[repr(C)]
struct MemWriter {
    base: FPDF_FILEWRITE,
    bytes: Vec<u8>,
    failed: bool,
}

unsafe extern "C" fn write_mem_block(
    this: *mut FPDF_FILEWRITE,
    data: *const c_void,
    size: c_ulong,
) -> c_int {
    if this.is_null() {
        return 0;
    }
    // SAFETY: `this` points to the `base` field of the live `MemWriter` passed to `FPDF_SaveAsCopy`.
    let writer = unsafe { &mut *this.cast::<MemWriter>() };
    if size == 0 {
        return 1;
    }
    if data.is_null() {
        writer.failed = true;
        return 0;
    }
    let Ok(len) = usize::try_from(size) else {
        writer.failed = true;
        return 0;
    };
    // SAFETY: `data` is non-null and readable for `len` bytes for this callback invocation.
    let slice = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) };
    writer.bytes.extend_from_slice(slice);
    1
}

struct ScratchDoc<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_DOCUMENT,
}

impl Drop for ScratchDoc<'_> {
    fn drop(&mut self) {
        self.bindings.FPDF_CloseDocument(self.handle);
    }
}

struct ScratchPage<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_PAGE,
}

impl Drop for ScratchPage<'_> {
    fn drop(&mut self) {
        self.bindings.FPDF_ClosePage(self.handle);
    }
}

struct ScratchFont<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_FONT,
}

impl Drop for ScratchFont<'_> {
    fn drop(&mut self) {
        self.bindings.FPDFFont_Close(self.handle);
    }
}

fn measure_text_width(
    bindings: &dyn PdfiumLibraryBindings,
    doc: FPDF_DOCUMENT,
    font: FPDF_FONT,
    font_size: f32,
    text: &str,
) -> Result<f32, DocumentIoFailure> {
    if text.is_empty() {
        return Ok(0.0);
    }
    let obj = bindings.FPDFPageObj_CreateTextObj(doc, font, font_size);
    if obj.is_null() {
        return Err(DocumentIoFailure::write(
            "Metin ölçüm nesnesi oluşturulamadı",
        ));
    }
    if !bindings.is_true(bindings.FPDFText_SetText_str(obj, text)) {
        bindings.FPDFPageObj_Destroy(obj);
        return Err(DocumentIoFailure::write("Metin ölçüm içeriği ayarlanamadı"));
    }
    let (mut left, mut bottom, mut right, mut top) = (0.0, 0.0, 0.0, 0.0);
    let width = if bindings.is_true(bindings.FPDFPageObj_GetBounds(
        obj,
        &mut left,
        &mut bottom,
        &mut right,
        &mut top,
    )) {
        (right - left).max(0.0)
    } else {
        0.0
    };
    bindings.FPDFPageObj_Destroy(obj);
    Ok(width)
}

fn wrap_freetext_lines(
    bindings: &dyn PdfiumLibraryBindings,
    doc: FPDF_DOCUMENT,
    font: FPDF_FONT,
    font_size: f32,
    text: &str,
    max_width: f32,
) -> Result<Vec<String>, DocumentIoFailure> {
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    let mut lines = Vec::new();
    for paragraph in normalized.split('\n') {
        if paragraph.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_string()
            } else {
                format!("{current} {word}")
            };
            if measure_text_width(bindings, doc, font, font_size, &candidate)? <= max_width {
                current = candidate;
                continue;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            if measure_text_width(bindings, doc, font, font_size, word)? <= max_width {
                current = word.to_string();
            } else {
                // Tek kelime satır genişliğini aşıyorsa karakter sınırından böl.
                let mut piece = String::new();
                for ch in word.chars() {
                    let mut next = piece.clone();
                    next.push(ch);
                    if !piece.is_empty()
                        && measure_text_width(bindings, doc, font, font_size, &next)? > max_width
                    {
                        lines.push(std::mem::take(&mut piece));
                    }
                    piece.push(ch);
                }
                current = piece;
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
    }
    Ok(lines)
}

fn copy_object_deep(
    src: &Document,
    obj: &Object,
    writer: &mut StructureWriter,
    map: &mut HashMap<ObjectId, ObjectId>,
    depth: usize,
) -> Result<Object, DocumentIoFailure> {
    if depth > MAX_STRUCTURAL_DEPTH {
        return Err(DocumentIoFailure::write(
            "FreeText görünüm kaynağı referans zinciri çok derin",
        ));
    }
    match obj {
        Object::Reference(old_id) => {
            if let Some(&new_id) = map.get(old_id) {
                return Ok(Object::Reference(new_id));
            }
            let new_id = writer.add(Object::Null);
            map.insert(*old_id, new_id);
            let target = src.get_object(*old_id).map_err(|error| {
                DocumentIoFailure::write(format!(
                    "Geçici FreeText kaynağı nesne {} {} okunamadı: {error}",
                    old_id.0, old_id.1
                ))
            })?;
            let copied = copy_object_deep(src, target, writer, map, depth + 1)?;
            writer.set(new_id, copied);
            Ok(Object::Reference(new_id))
        }
        Object::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(copy_object_deep(src, item, writer, map, depth + 1)?);
            }
            Ok(Object::Array(out))
        }
        Object::Dictionary(dict) => {
            let mut out = Dictionary::new();
            for (key, value) in dict.iter() {
                let copied = copy_object_deep(src, value, writer, map, depth + 1)?;
                out.set(key.clone(), copied);
            }
            Ok(Object::Dictionary(out))
        }
        Object::Stream(stream) => {
            let mut out_dict = Dictionary::new();
            for (key, value) in stream.dict.iter() {
                let copied = copy_object_deep(src, value, writer, map, depth + 1)?;
                out_dict.set(key.clone(), copied);
            }
            Ok(Object::Stream(Stream::new(
                out_dict,
                stream.content.clone(),
            )))
        }
        other => Ok(other.clone()),
    }
}

fn extract_page_content_bytes(doc: &Document, page_dict: &Dictionary) -> Vec<u8> {
    let mut out = Vec::new();
    let Ok(contents) = page_dict.get(b"Contents") else {
        return out;
    };
    let Some(resolved) = resolve_obj(doc, contents) else {
        return out;
    };
    let append_stream = |stream: &Stream, buf: &mut Vec<u8>| {
        let bytes = stream
            .decompressed_content()
            .unwrap_or_else(|_| stream.content.clone());
        if !buf.is_empty() {
            buf.push(b'\n');
        }
        buf.extend_from_slice(&bytes);
    };
    match resolved {
        Object::Stream(stream) => append_stream(stream, &mut out),
        Object::Array(items) => {
            for item in items {
                if let Some(Object::Stream(stream)) = resolve_obj(doc, item) {
                    append_stream(stream, &mut out);
                }
            }
        }
        _ => {}
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_freetext_ap(
    bindings: &dyn PdfiumLibraryBindings,
    writer: &mut StructureWriter,
    rect_w: f32,
    rect_h: f32,
    page_rotation: u16,
    text: &str,
    font_size: f32,
    text_rgb: [f32; 3],
    fill_rgb: Option<[f32; 3]>,
    opacity: f32,
) -> Result<ObjectId, DocumentIoFailure> {
    let (vis_w, vis_h, matrix) = visual_dims_and_matrix(rect_w, rect_h, page_rotation);
    let scratch_bytes =
        render_freetext_scratch_pdf(bindings, vis_w, vis_h, text, font_size, text_rgb)?;

    let scratch_doc = Document::load_mem(&scratch_bytes).map_err(|error| {
        DocumentIoFailure::write(format!("FreeText geçici PDF ayrıştırılamadı: {error}"))
    })?;
    let scratch_page_id = *scratch_doc
        .get_pages()
        .get(&1)
        .ok_or_else(|| DocumentIoFailure::write("FreeText geçici PDF'inde sayfa bulunamadı"))?;
    let scratch_page_dict = scratch_doc
        .get_dictionary(scratch_page_id)
        .map_err(|error| {
            DocumentIoFailure::write(format!("FreeText geçici sayfa sözlüğü okunamadı: {error}"))
        })?;

    let scratch_content = extract_page_content_bytes(&scratch_doc, scratch_page_dict);
    let mut id_map = HashMap::new();
    let mut resources_dict = match scratch_page_dict.get(b"Resources") {
        Ok(res_obj) => {
            let resolved = resolve_obj(&scratch_doc, res_obj)
                .ok_or_else(|| DocumentIoFailure::write("FreeText geçici /Resources çözülemedi"))?;
            match copy_object_deep(&scratch_doc, resolved, writer, &mut id_map, 0)? {
                Object::Dictionary(d) => d,
                _ => Dictionary::new(),
            }
        }
        Err(_) => Dictionary::new(),
    };

    let mut form_bytes = Vec::with_capacity(scratch_content.len() + 256);
    form_bytes.extend_from_slice(
        format!("q\n0 0 {} {} re W n\n", fmt_num(vis_w), fmt_num(vis_h)).as_bytes(),
    );

    if opacity < 1.0 - 1e-4 {
        let gs_id = add_ext_gstate(writer, opacity);
        match resources_dict.get_mut(b"ExtGState") {
            Ok(Object::Dictionary(existing)) => {
                existing.set("AGGS0", Object::Reference(gs_id));
            }
            Ok(Object::Reference(ext_id)) => {
                let ext_id = *ext_id;
                writer.edit(ext_id, |d| {
                    d.set("AGGS0", Object::Reference(gs_id));
                })?;
            }
            _ => {
                resources_dict.set(
                    "ExtGState",
                    dictionary! { "AGGS0" => Object::Reference(gs_id) },
                );
            }
        }
        form_bytes.extend_from_slice(b"/AGGS0 gs\n");
    }

    if let Some(frgb) = fill_rgb {
        form_bytes.extend_from_slice(
            format!(
                "q {} {} {} rg 0 0 {} {} re f Q\n",
                fmt_num(frgb[0]),
                fmt_num(frgb[1]),
                fmt_num(frgb[2]),
                fmt_num(vis_w),
                fmt_num(vis_h),
            )
            .as_bytes(),
        );
    }

    form_bytes.extend_from_slice(b"q\n");
    form_bytes.extend_from_slice(&scratch_content);
    form_bytes.extend_from_slice(b"\nQ\nQ\n");

    let mut stream_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "FormType" => 1,
        "BBox" => rect_object([0.0, 0.0, vis_w, vis_h]),
        "Resources" => Object::Dictionary(resources_dict),
    };
    if let Some(m) = matrix {
        stream_dict.set(
            "Matrix",
            Object::Array(m.iter().map(|v| Object::Real(*v)).collect()),
        );
    }
    Ok(writer.add(Stream::new(stream_dict, form_bytes)))
}

fn render_freetext_scratch_pdf(
    bindings: &dyn PdfiumLibraryBindings,
    vis_w: f32,
    vis_h: f32,
    text: &str,
    font_size: f32,
    text_rgb: [f32; 3],
) -> Result<Vec<u8>, DocumentIoFailure> {
    let doc_handle = bindings.FPDF_CreateNewDocument();
    if doc_handle.is_null() {
        return Err(DocumentIoFailure::write(
            "FreeText için geçici PDFium belgesi oluşturulamadı",
        ));
    }
    let doc = ScratchDoc {
        bindings,
        handle: doc_handle,
    };

    let needs_unicode = !win_ansi(text);
    let font_handle = if needs_unicode {
        let bytes = SYSTEM_FONT_CANDIDATES
            .iter()
            .find_map(|path| std::fs::read(path).ok())
            .ok_or_else(|| {
                DocumentIoFailure::preflight(
                    "Bu karakterler için gömülecek bir TrueType sistem fontu bulunamadı",
                )
            })?;
        let size = u32::try_from(bytes.len())
            .map_err(|_| DocumentIoFailure::preflight("Sistem fontu çok büyük"))?;
        bindings.FPDFText_LoadFont(doc.handle, bytes.as_ptr(), size, FPDF_FONT_TRUETYPE, 1)
    } else {
        bindings.FPDFText_LoadStandardFont(doc.handle, "Helvetica")
    };
    if font_handle.is_null() {
        return Err(DocumentIoFailure::write("FreeText fontu yüklenemedi"));
    }
    let font = ScratchFont {
        bindings,
        handle: font_handle,
    };

    let page_handle = bindings.FPDFPage_New(doc.handle, 0, f64::from(vis_w), f64::from(vis_h));
    if page_handle.is_null() {
        return Err(DocumentIoFailure::write(
            "FreeText için geçici sayfa oluşturulamadı",
        ));
    }
    let page = ScratchPage {
        bindings,
        handle: page_handle,
    };

    let pad_x = 4.0f32.min(vis_w * 0.1);
    let pad_y = 4.0f32.min(vis_h * 0.1);
    let max_width = (vis_w - 2.0 * pad_x).max(1.0);
    let lines = wrap_freetext_lines(
        bindings,
        doc.handle,
        font.handle,
        font_size,
        text,
        max_width,
    )?;

    let r = (text_rgb[0].clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (text_rgb[1].clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (text_rgb[2].clamp(0.0, 1.0) * 255.0).round() as u32;

    let line_height = font_size * 1.25;
    let mut y = vis_h - pad_y - font_size * 0.85;
    for line in &lines {
        if !line.is_empty() {
            let obj = bindings.FPDFPageObj_CreateTextObj(doc.handle, font.handle, font_size);
            if obj.is_null() {
                return Err(DocumentIoFailure::write(
                    "FreeText metin nesnesi oluşturulamadı",
                ));
            }
            if !bindings.is_true(bindings.FPDFText_SetText_str(obj, line))
                || !bindings.is_true(bindings.FPDFPageObj_SetFillColor(obj, r, g, b, 255))
            {
                bindings.FPDFPageObj_Destroy(obj);
                return Err(DocumentIoFailure::write(
                    "FreeText metin nesnesi ayarlanamadı",
                ));
            }
            bindings.FPDFPageObj_Transform(obj, 1.0, 0.0, 0.0, 1.0, f64::from(pad_x), f64::from(y));
            bindings.FPDFPage_InsertObject(page.handle, obj);
        }
        y -= line_height;
        if y + font_size < 0.0 {
            break;
        }
    }

    if !bindings.is_true(bindings.FPDFPage_GenerateContent(page.handle)) {
        return Err(DocumentIoFailure::write(
            "FreeText görünüm içeriği üretilemedi",
        ));
    }

    // Sayfa ve font handle'ları kayıttan önce kapatılır.
    drop(page);
    drop(font);

    let mut mem = Box::new(MemWriter {
        base: FPDF_FILEWRITE {
            version: 1,
            WriteBlock: Some(write_mem_block),
        },
        bytes: Vec::new(),
        failed: false,
    });
    let ok = bindings.FPDF_SaveAsCopy(
        doc.handle,
        std::ptr::addr_of_mut!(mem.base),
        FPDF_FULL_REWRITE,
    );
    if !bindings.is_true(ok) || mem.failed || mem.bytes.is_empty() {
        return Err(DocumentIoFailure::write(
            "FreeText geçici PDF bellek kaydı başarısız",
        ));
    }
    Ok(mem.bytes)
}

// ---------------------------------------------------------------------------
// 5 yeni tip yazımı (`Line`, `Arrow`, `Polygon`, `FreeText`, `Stamp`)
// ---------------------------------------------------------------------------

struct ExpectedStructuredAnnot {
    page_count: usize,
    previous_count: usize,
    expected_pdfium_type: String,
    expected_nm: String,
    expected_contents: Option<String>,
    expected_stamp_name: Option<String>,
    expected_line_endings: Option<[String; 2]>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn add_structured_annotation_report(
    file_path: String,
    page_index: u32,
    annot_type: String,
    normalized_rect: NormalizedPageRect,
    color: String,
    contents: Option<String>,
    options: Option<AnnotationOptions>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let opts = options.unwrap_or_default();
    let preflight = || -> Result<(), DocumentIoFailure> {
        validate_normalized_rect(&normalized_rect)?;
        validate_hex_color(&color, "Renk")?;
        validate_annotation_options(&annot_type, &opts, contents.as_deref())?;
        Ok(())
    };
    if let Err(error) = preflight() {
        return Err(DocumentIoError::new(
            "add_annotation",
            error.stage,
            CommitState::Prepared,
            error.detail,
        ));
    }

    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let expected_pdfium_type = match annot_type.as_str() {
        "Line" | "Arrow" => "Line".to_string(),
        "Polygon" => "Polygon".to_string(),
        "FreeText" => "FreeText".to_string(),
        "Stamp" => "Stamp".to_string(),
        other => {
            return Err(DocumentIoError::new(
                "add_annotation",
                DocumentIoStage::Preflight,
                CommitState::Prepared,
                format!("Desteklenmeyen yapısal annotation tipi: {other}"),
            ))
        }
    };

    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        "add_annotation",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            // 1. Yapısal artımlı yazıcı (şifreli belgelerde parolayla açar; xref-tutarsız dosyaları reddeder).
            let mut writer = StructureWriter::load_with_credential(
                &source,
                write_password.as_deref(),
                "annotation ekleme",
            )?;
            check_file_permission(
                pdfium.bindings(),
                &source,
                write_password.as_deref(),
                RequiredPermission::Annotate,
            )
            .map_err(DocumentIoFailure::preflight)?;

            // 2. PDFium ile sayfa sayısı, görüntü dönüşümü ve /Rotate oku.
            let (page_count, previous_count, display, page_rotation) = {
                let reader = open_pdfium_doc(
                    pdfium,
                    source.to_string_lossy().as_ref(),
                    write_password.as_deref(),
                )
                .map_err(DocumentIoFailure::preflight)?;
                let pdfium_pages = usize::from(validate_page_index(&reader, page_index)?);
                let lopdf_pages = writer.page_ids().len();
                if pdfium_pages != lopdf_pages {
                    return Err(DocumentIoFailure::preflight(format!(
                        "Sayfa ağacında {lopdf_pages} sayfa var, PDFium {pdfium_pages} sayfa görüyor"
                    )));
                }
                let before = page_annotation_fingerprints(&reader, page_index as u16)?;
                let page = reader.pages().get(page_index as u16).map_err(|error| {
                    DocumentIoFailure::preflight(format!("Sayfa bulunamadı: {error}"))
                })?;
                let display = super::PageDisplayTransform::for_page(&page)
                    .map_err(DocumentIoFailure::preflight)?;
                let rotation = page_rotation_degrees(&page);
                (pdfium_pages, before.len(), display, rotation)
            };

            let page_id = *writer
                .page_ids()
                .get(page_index as usize)
                .ok_or_else(|| DocumentIoFailure::preflight("Sayfa nesnesi bulunamadı"))?;

            let rgb = parse_hex_color(&color).ok_or_else(|| {
                DocumentIoFailure::preflight(format!("Geçersiz hex renk: {color}"))
            })?;
            let fill_rgb = opts
                .fill_color
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|hex| {
                    parse_hex_color(hex).ok_or_else(|| {
                        DocumentIoFailure::preflight(format!("Geçersiz fillColor: {hex}"))
                    })
                })
                .transpose()?;
            let stroke_width = opts.stroke_width.unwrap_or(DEFAULT_STROKE_WIDTH);
            let now = pdf_date_utc(SystemTime::now());
            let nm = new_annotation_nm();
            let author = opts
                .author
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let mut expected_stamp_name = None;
            let mut expected_line_endings = None;

            let mut annot_dict = dictionary! {
                "Type" => "Annot",
                "F" => Object::Integer(ANNOT_FLAG_PRINT),
                "NM" => pdf_ascii_string(&nm),
                "CreationDate" => pdf_ascii_string(&now),
                "M" => pdf_ascii_string(&now),
                "P" => Object::Reference(page_id),
            };
            if let Some(ref a) = author {
                annot_dict.set("T", pdf_text_string(a));
            }
            if let Some(ref text) = contents {
                if !text.is_empty() {
                    annot_dict.set("Contents", pdf_text_string(text));
                }
            }

            let ap_id = match annot_type.as_str() {
                "Line" | "Arrow" => {
                    let pts = opts.points.as_deref().ok_or_else(|| {
                        DocumentIoFailure::preflight("Line/Arrow tam 2 nokta gerektirir")
                    })?;
                    let p1 = display.normalized_to_user_point(&pts[0]);
                    let p2 = display.normalized_to_user_point(&pts[1]);
                    let len = (p2[0] - p1[0]).hypot(p2[1] - p1[1]);
                    if !len.is_finite() || len < MIN_LINE_LENGTH_PT {
                        return Err(DocumentIoFailure::preflight(format!(
                            "Çizgi uzunluğu en az {MIN_LINE_LENGTH_PT:.1} pt olmalı (ölçülen: {len:.2} pt)"
                        )));
                    }
                    let opacity = opts.opacity.unwrap_or(DEFAULT_OPACITY);
                    let arrow_style = if annot_type == "Arrow" {
                        Some(opts.line_ending.as_deref().unwrap_or("ClosedArrow"))
                    } else {
                        None
                    };
                    let (rect, ap_id) = build_line_or_arrow_ap(
                        &mut writer,
                        p1,
                        p2,
                        rgb,
                        stroke_width,
                        opacity,
                        arrow_style,
                    );
                    let second_le = arrow_style.unwrap_or("None");
                    expected_line_endings = Some(["None".to_string(), second_le.to_string()]);

                    annot_dict.set("Subtype", "Line");
                    annot_dict.set("Rect", rect_object(rect));
                    annot_dict.set(
                        "L",
                        Object::Array(vec![
                            Object::Real(p1[0]),
                            Object::Real(p1[1]),
                            Object::Real(p2[0]),
                            Object::Real(p2[1]),
                        ]),
                    );
                    annot_dict.set(
                        "LE",
                        Object::Array(vec![
                            Object::Name(b"None".to_vec()),
                            Object::Name(second_le.as_bytes().to_vec()),
                        ]),
                    );
                    annot_dict.set("C", rgb_array(rgb));
                    if arrow_style == Some("ClosedArrow") {
                        annot_dict.set("IC", rgb_array(rgb));
                    }
                    annot_dict.set(
                        "BS",
                        dictionary! {
                            "W" => Object::Real(stroke_width),
                            "S" => "S",
                        },
                    );
                    annot_dict.set("CA", Object::Real(opacity));
                    ap_id
                }
                "Polygon" => {
                    let pts = opts.points.as_deref().ok_or_else(|| {
                        DocumentIoFailure::preflight("Polygon en az 3 köşe gerektirir")
                    })?;
                    let user_pts: Vec<[f32; 2]> = pts
                        .iter()
                        .map(|pt| display.normalized_to_user_point(pt))
                        .collect();
                    let opacity = opts.opacity.unwrap_or(DEFAULT_OPACITY);
                    let (rect, ap_id) = build_polygon_ap(
                        &mut writer,
                        &user_pts,
                        rgb,
                        fill_rgb,
                        stroke_width,
                        opacity,
                    );
                    let mut vertices = Vec::with_capacity(user_pts.len() * 2);
                    for [x, y] in user_pts {
                        vertices.push(Object::Real(x));
                        vertices.push(Object::Real(y));
                    }
                    annot_dict.set("Subtype", "Polygon");
                    annot_dict.set("Rect", rect_object(rect));
                    annot_dict.set("Vertices", Object::Array(vertices));
                    annot_dict.set("C", rgb_array(rgb));
                    if let Some(frgb) = fill_rgb {
                        annot_dict.set("IC", rgb_array(frgb));
                    }
                    annot_dict.set(
                        "BS",
                        dictionary! {
                            "W" => Object::Real(stroke_width),
                            "S" => "S",
                        },
                    );
                    annot_dict.set("CA", Object::Real(opacity));
                    ap_id
                }
                "FreeText" => {
                    let text = contents.as_deref().ok_or_else(|| {
                        DocumentIoFailure::preflight("FreeText boş olmayan içerik gerektirir")
                    })?;
                    let user_rect = display.normalized_to_user_rect(&normalized_rect);
                    let rect = [
                        user_rect.x,
                        user_rect.y,
                        user_rect.x + user_rect.width,
                        user_rect.y + user_rect.height,
                    ];
                    let font_size = opts.font_size.unwrap_or(DEFAULT_FONT_SIZE);
                    let opacity = opts.opacity.unwrap_or(DEFAULT_OPACITY);
                    let da = format!(
                        "/Helv {} Tf {} {} {} rg",
                        fmt_num(font_size),
                        fmt_num(rgb[0]),
                        fmt_num(rgb[1]),
                        fmt_num(rgb[2]),
                    );
                    let ap_id = build_freetext_ap(
                        pdfium.bindings(),
                        &mut writer,
                        user_rect.width,
                        user_rect.height,
                        page_rotation,
                        text,
                        font_size,
                        rgb,
                        fill_rgb,
                        opacity,
                    )?;
                    annot_dict.set("Subtype", "FreeText");
                    annot_dict.set("Rect", rect_object(rect));
                    annot_dict.set("DA", pdf_ascii_string(&da));
                    if let Some(frgb) = fill_rgb {
                        annot_dict.set("C", rgb_array(frgb));
                    }
                    annot_dict.set("CA", Object::Real(opacity));
                    ap_id
                }
                "Stamp" => {
                    let stamp_name = opts.stamp_name.as_deref().ok_or_else(|| {
                        DocumentIoFailure::preflight("Stamp için stampName zorunludur")
                    })?;
                    let user_rect = display.normalized_to_user_rect(&normalized_rect);
                    let rect = [
                        user_rect.x,
                        user_rect.y,
                        user_rect.x + user_rect.width,
                        user_rect.y + user_rect.height,
                    ];
                    let opacity = opts.opacity.unwrap_or(DEFAULT_STAMP_OPACITY);
                    let ap_id = build_stamp_ap(
                        &mut writer,
                        user_rect.width,
                        user_rect.height,
                        page_rotation,
                        stamp_name,
                        rgb,
                        opacity,
                    );
                    expected_stamp_name = Some(stamp_name.to_string());
                    annot_dict.set("Subtype", "Stamp");
                    annot_dict.set("Name", Object::Name(stamp_name.as_bytes().to_vec()));
                    annot_dict.set("Rect", rect_object(rect));
                    annot_dict.set("C", rgb_array(rgb));
                    annot_dict.set("CA", Object::Real(opacity));
                    ap_id
                }
                _ => unreachable!("preflight checked annot_type"),
            };

            annot_dict.set("AP", dictionary! { "N" => Object::Reference(ap_id) });
            let annot_obj_id = writer.add(annot_dict);
            append_page_annot(&mut writer, page_id, annot_obj_id)?;
            writer.finish(temp)?;

            // Yapısal doğrulama: /NM, /Name, /LE yazılan temp dosyasında aynen duruyor mu?
            verify_structured_temp(
                temp,
                write_password.as_deref(),
                page_index,
                &nm,
                expected_stamp_name.as_deref(),
                expected_line_endings.as_ref(),
            )?;

            Ok(ExpectedStructuredAnnot {
                page_count,
                previous_count,
                expected_pdfium_type: expected_pdfium_type.clone(),
                expected_nm: nm,
                expected_contents: contents.clone().filter(|s| !s.is_empty()),
                expected_stamp_name,
                expected_line_endings,
            })
        },
        move |document, expected| {
            if usize::from(document.pages().len()) != expected.page_count {
                return Err(DocumentIoFailure::invariant(
                    "Annotation ekleme sayfa sayısını değiştirdi",
                ));
            }
            let after = page_annotation_fingerprints(document, page_index as u16)?;
            if after.len() != expected.previous_count + 1 {
                return Err(DocumentIoFailure::invariant(format!(
                    "Annotation sayısı +1 olmadı: önce {}, sonra {}",
                    expected.previous_count,
                    after.len()
                )));
            }
            let last_fp = after
                .last()
                .ok_or_else(|| DocumentIoFailure::invariant("Eklenen annotation okunamadı"))?;
            if last_fp.annotation_type != expected.expected_pdfium_type {
                return Err(DocumentIoFailure::invariant(format!(
                    "Eklenen annotation tipi uyuşmuyor: beklenen {}, okunan {}",
                    expected.expected_pdfium_type, last_fp.annotation_type
                )));
            }
            if last_fp.contents != expected.expected_contents {
                return Err(DocumentIoFailure::invariant(
                    "Eklenen annotation /Contents PDFium okumasıyla uyuşmuyor",
                ));
            }
            let page = document.pages().get(page_index as u16).map_err(|error| {
                DocumentIoFailure::invariant(format!("Sayfa doğrulanamadı: {error}"))
            })?;
            let last_annot = page
                .annotations()
                .get((after.len() - 1) as PdfPageAnnotationIndex)
                .map_err(|error| {
                    DocumentIoFailure::invariant(format!("Eklenen annotation açılamadı: {error}"))
                })?;
            if last_annot.objects().is_empty() {
                return Err(DocumentIoFailure::invariant(format!(
                    "Eklenen {} annotation'ın /AP /N görünüm akışı boş",
                    expected.expected_pdfium_type
                )));
            }
            if last_annot.name().as_deref() != Some(expected.expected_nm.as_str()) {
                return Err(DocumentIoFailure::invariant(
                    "Eklenen annotation /NM PDFium'dan geri okunamadı",
                ));
            }
            let _ = (
                &expected.expected_stamp_name,
                &expected.expected_line_endings,
            );
            Ok(())
        },
    )
}

fn load_temp_for_verify(
    temp: &Path,
    password: Option<&str>,
    context: &str,
) -> Result<Document, DocumentIoFailure> {
    let bytes = std::fs::read(temp)
        .map_err(|error| DocumentIoFailure::invariant(format!("{context} okunamadı: {error}")))?;
    crate::lopdf_compat::load_mem_with_options_and_credential(
        &bytes,
        lopdf::LoadOptions::default(),
        password,
    )
    .map_err(|error| DocumentIoFailure::invariant(format!("{context} ayrıştırılamadı: {error:?}")))
}

fn verify_structured_temp(
    temp: &Path,
    password: Option<&str>,
    page_index: u32,
    expected_nm: &str,
    expected_stamp_name: Option<&str>,
    expected_line_endings: Option<&[String; 2]>,
) -> Result<(), DocumentIoFailure> {
    let doc = load_temp_for_verify(temp, password, "Çıktı PDF yapısal doğrulanamadı")?;
    let page_id = *doc
        .get_pages()
        .get(&(page_index + 1))
        .ok_or_else(|| DocumentIoFailure::invariant("Çıktı sayfası bulunamadı"))?;
    let page_dict = doc
        .get_dictionary(page_id)
        .map_err(|_| DocumentIoFailure::invariant("Çıktı sayfa sözlüğü okunamadı"))?;
    let annots = page_dict
        .get(b"Annots")
        .ok()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_array().ok())
        .ok_or_else(|| DocumentIoFailure::invariant("Çıktı /Annots dizisi bulunamadı"))?;
    let last = annots
        .last()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_dict().ok())
        .ok_or_else(|| DocumentIoFailure::invariant("Eklenen annotation sözlüğü bulunamadı"))?;
    let nm = last
        .get(b"NM")
        .ok()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_str().ok())
        .map(decode_pdf_text);
    if nm.as_deref() != Some(expected_nm) {
        return Err(DocumentIoFailure::invariant(
            "Eklenen annotation yapısal /NM doğrulanamadı",
        ));
    }
    if let Some(expected_name) = expected_stamp_name {
        let actual = last
            .get(b"Name")
            .ok()
            .and_then(|o| resolve_obj(&doc, o))
            .and_then(|o| o.as_name().ok())
            .and_then(|b| std::str::from_utf8(b).ok());
        if actual != Some(expected_name) {
            return Err(DocumentIoFailure::invariant(
                "Eklenen Stamp /Name yapısal olarak doğrulanamadı",
            ));
        }
    }
    if let Some([le0, le1]) = expected_line_endings {
        let arr = last
            .get(b"LE")
            .ok()
            .and_then(|o| resolve_obj(&doc, o))
            .and_then(|o| o.as_array().ok())
            .ok_or_else(|| DocumentIoFailure::invariant("Line/Arrow /LE bulunamadı"))?;
        let names: Vec<Option<&str>> = arr
            .iter()
            .map(|o| {
                resolve_obj(&doc, o)
                    .and_then(|o| o.as_name().ok())
                    .and_then(|b| std::str::from_utf8(b).ok())
            })
            .collect();
        if names != [Some(le0.as_str()), Some(le1.as_str())] {
            return Err(DocumentIoFailure::invariant(
                "Line/Arrow /LE yapısal olarak doğrulanamadı",
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// `/IRT` + `/RT /R` yanıt ekleme (`AddAnnotationReply`)
// ---------------------------------------------------------------------------

pub(crate) fn add_annotation_reply_report(
    file_path: String,
    page_index: u32,
    parent_annot_id: String,
    contents: String,
    author: Option<String>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let preflight = || -> Result<(), DocumentIoFailure> {
        if parent_annot_id.is_empty()
            || parent_annot_id.chars().count() > MAX_ANNOT_ID_CHARS
            || parent_annot_id.chars().any(char::is_control)
        {
            return Err(DocumentIoFailure::preflight(
                "parentAnnotId boş olamaz ve en fazla 256 karakter olabilir",
            ));
        }
        validate_text_contents(&contents, true)?;
        validate_author(author.as_deref())?;
        Ok(())
    };
    if let Err(error) = preflight() {
        return Err(DocumentIoError::new(
            "add_annotation_reply",
            error.stage,
            CommitState::Prepared,
            error.detail,
        ));
    }

    let path = PathBuf::from(&file_path);
    let source = path.clone();

    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        "add_annotation_reply",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            let mut writer = StructureWriter::load_with_credential(
                &source,
                write_password.as_deref(),
                "yanıt ekleme",
            )?;
            let page_count = check_page_count_with_permission(
                pdfium,
                &source,
                write_password.as_deref(),
                RequiredPermission::Annotate,
                &writer,
            )?;
            if page_index as usize >= page_count {
                return Err(DocumentIoFailure::preflight(format!(
                    "Sayfa indeksi aralık dışında: {page_index} >= {page_count}"
                )));
            }
            let previous_count = {
                let reader = open_pdfium_doc(
                    pdfium,
                    source.to_string_lossy().as_ref(),
                    write_password.as_deref(),
                )
                .map_err(DocumentIoFailure::preflight)?;
                page_annotation_fingerprints(&reader, page_index as u16)?.len()
            };

            let page_id = *writer
                .page_ids()
                .get(page_index as usize)
                .ok_or_else(|| DocumentIoFailure::preflight("Sayfa nesnesi bulunamadı"))?;
            let (annots_arr_id, mut annots) = read_page_annots_array(&writer, page_id)?;
            let parent_idx = resolve_annot_index(&writer, &annots, &parent_annot_id)?;

            // Ebeveyn sözlüğü inline ise indirect nesneye yükselt (/IRT indirect ref zorunlu).
            let parent_obj_id = match &annots[parent_idx] {
                Object::Reference(id) => *id,
                inline => {
                    let dict = writer
                        .resolve(inline)?
                        .as_dict()
                        .map_err(|_| {
                            DocumentIoFailure::preflight("Ebeveyn annotation sözlük değil")
                        })?
                        .clone();
                    let promoted_id = writer.add(dict);
                    annots[parent_idx] = Object::Reference(promoted_id);
                    if let Some(arr_id) = annots_arr_id {
                        writer.set(arr_id, Object::Array(annots.clone()));
                    } else {
                        let updated = annots.clone();
                        writer.edit(page_id, |d| d.set("Annots", Object::Array(updated)))?;
                    }
                    promoted_id
                }
            };

            let parent_dict = writer.dict(parent_obj_id)?.clone();
            let parent_subtype = parent_dict
                .get(b"Subtype")
                .ok()
                .and_then(|o| writer.resolve(o).ok())
                .and_then(|o| o.as_name().ok())
                .and_then(|b| std::str::from_utf8(b).ok())
                .unwrap_or("");
            if REFUSED_REPLY_PARENT_SUBTYPES.contains(&parent_subtype) {
                return Err(DocumentIoFailure::preflight(format!(
                    "{parent_subtype} annotation'ına yanıt eklenemez"
                )));
            }

            let parent_rect = parent_dict
                .get(b"Rect")
                .ok()
                .and_then(|o| writer.resolve(o).ok())
                .and_then(|o| o.as_array().ok())
                .filter(|arr| arr.len() == 4)
                .cloned()
                .ok_or_else(|| {
                    DocumentIoFailure::preflight("Ebeveyn annotation /Rect alanı geçersiz")
                })?;

            // Ebeveynin /NM'si yoksa aynı artımlı güncellemede ata.
            let existing_parent_nm = parent_dict
                .get(b"NM")
                .ok()
                .and_then(|o| writer.resolve(o).ok())
                .and_then(|o| o.as_str().ok())
                .map(decode_pdf_text)
                .filter(|s| !s.is_empty());
            let parent_nm = match existing_parent_nm {
                Some(nm) => nm,
                None => {
                    let generated = new_annotation_nm();
                    writer.edit(parent_obj_id, |dict| {
                        dict.set("NM", pdf_ascii_string(&generated));
                    })?;
                    generated
                }
            };

            let now = pdf_date_utc(SystemTime::now());
            let reply_nm = new_annotation_nm();
            let mut reply_dict = dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => Object::Array(parent_rect),
                "IRT" => Object::Reference(parent_obj_id),
                "RT" => "R",
                "NM" => pdf_ascii_string(&reply_nm),
                "Contents" => pdf_text_string(&contents),
                "CreationDate" => pdf_ascii_string(&now),
                "M" => pdf_ascii_string(&now),
                "P" => Object::Reference(page_id),
                "F" => Object::Integer(ANNOT_FLAG_HIDDEN),
            };
            if let Some(a) = author.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                reply_dict.set("T", pdf_text_string(a));
            }

            let reply_obj_id = writer.add(reply_dict);
            append_page_annot(&mut writer, page_id, reply_obj_id)?;
            writer.finish(temp)?;

            // Yapısal doğrulama: /IRT indirect ref, /RT /R, /NM, ebeveyn /NM.
            verify_reply_temp(
                temp,
                write_password.as_deref(),
                page_index,
                parent_obj_id,
                &parent_nm,
                &reply_nm,
            )?;

            Ok((page_count, previous_count, reply_nm, contents.clone()))
        },
        move |document, (page_count, previous_count, reply_nm, expected_contents)| {
            if usize::from(document.pages().len()) != *page_count {
                return Err(DocumentIoFailure::invariant(
                    "Yanıt ekleme sayfa sayısını değiştirdi",
                ));
            }
            let after = page_annotation_fingerprints(document, page_index as u16)?;
            if after.len() != previous_count + 1 {
                return Err(DocumentIoFailure::invariant(format!(
                    "Yanıt ekleme sonrası annotation sayısı +1 olmadı: önce {previous_count}, sonra {}",
                    after.len()
                )));
            }
            let last = after
                .last()
                .ok_or_else(|| DocumentIoFailure::invariant("Eklenen yanıt okunamadı"))?;
            if last.annotation_type != "Text"
                || last.contents.as_deref() != Some(expected_contents.as_str())
            {
                return Err(DocumentIoFailure::invariant(
                    "Eklenen yanıt tipi veya içeriği PDFium ile doğrulanamadı",
                ));
            }
            let page = document.pages().get(page_index as u16).map_err(|error| {
                DocumentIoFailure::invariant(format!("Sayfa doğrulanamadı: {error}"))
            })?;
            let last_annot = page
                .annotations()
                .get((after.len() - 1) as PdfPageAnnotationIndex)
                .map_err(|error| {
                    DocumentIoFailure::invariant(format!("Eklenen yanıt açılamadı: {error}"))
                })?;
            if last_annot.name().as_deref() != Some(reply_nm.as_str()) {
                return Err(DocumentIoFailure::invariant(
                    "Eklenen yanıtın /NM alanı PDFium'dan okunamadı",
                ));
            }
            Ok(())
        },
    )
}

fn verify_reply_temp(
    temp: &Path,
    password: Option<&str>,
    page_index: u32,
    expected_parent_id: ObjectId,
    expected_parent_nm: &str,
    expected_reply_nm: &str,
) -> Result<(), DocumentIoFailure> {
    let doc = load_temp_for_verify(temp, password, "Yanıt çıktısı")?;
    let page_id = *doc
        .get_pages()
        .get(&(page_index + 1))
        .ok_or_else(|| DocumentIoFailure::invariant("Sayfa bulunamadı"))?;
    let page_dict = doc
        .get_dictionary(page_id)
        .map_err(|_| DocumentIoFailure::invariant("Sayfa sözlüğü okunamadı"))?;
    let annots = page_dict
        .get(b"Annots")
        .ok()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_array().ok())
        .ok_or_else(|| DocumentIoFailure::invariant("/Annots bulunamadı"))?;
    let reply = annots
        .last()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_dict().ok())
        .ok_or_else(|| DocumentIoFailure::invariant("Eklenen yanıt sözlüğü bulunamadı"))?;
    if reply.get(b"IRT").ok() != Some(&Object::Reference(expected_parent_id)) {
        return Err(DocumentIoFailure::invariant(
            "Yanıt /IRT indirect nesne referansı doğrulanamadı",
        ));
    }
    let rt = reply
        .get(b"RT")
        .ok()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_name().ok());
    if rt != Some(b"R") {
        return Err(DocumentIoFailure::invariant("Yanıt /RT /R doğrulanamadı"));
    }
    let nm = reply
        .get(b"NM")
        .ok()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_str().ok())
        .map(decode_pdf_text);
    if nm.as_deref() != Some(expected_reply_nm) {
        return Err(DocumentIoFailure::invariant("Yanıt /NM doğrulanamadı"));
    }
    let parent_dict = doc
        .get_dictionary(expected_parent_id)
        .map_err(|_| DocumentIoFailure::invariant("Ebeveyn sözlüğü doğrulanamadı"))?;
    let p_nm = parent_dict
        .get(b"NM")
        .ok()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_str().ok())
        .map(decode_pdf_text);
    if p_nm.as_deref() != Some(expected_parent_nm) {
        return Err(DocumentIoFailure::invariant("Ebeveyn /NM doğrulanamadı"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Cascade Delete (`DeleteAnnotation`) — `/NM` veya indeks + BFS `/IRT` & `/Popup`
// ---------------------------------------------------------------------------

pub(crate) fn delete_annotation_structured_report(
    file_path: String,
    page_index: u32,
    annot_id: String,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    if annot_id.is_empty()
        || annot_id.chars().count() > MAX_ANNOT_ID_CHARS
        || annot_id.chars().any(char::is_control)
    {
        return Err(DocumentIoError::new(
            "delete_annotation",
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            "Annotation ID geçerli bir indeks veya /NM değil",
        ));
    }

    let path = PathBuf::from(&file_path);
    let source = path.clone();

    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        "delete_annotation",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            let mut writer = StructureWriter::load_with_credential(
                &source,
                write_password.as_deref(),
                "annotation silme",
            )?;
            let page_count = check_page_count_with_permission(
                pdfium,
                &source,
                write_password.as_deref(),
                RequiredPermission::Annotate,
                &writer,
            )?;
            if page_index as usize >= page_count {
                return Err(DocumentIoFailure::preflight(format!(
                    "Sayfa indeksi aralık dışında: {page_index} >= {page_count}"
                )));
            }
            let previous_count = {
                let reader = open_pdfium_doc(
                    pdfium,
                    source.to_string_lossy().as_ref(),
                    write_password.as_deref(),
                )
                .map_err(DocumentIoFailure::preflight)?;
                page_annotation_fingerprints(&reader, page_index as u16)?.len()
            };

            let page_id = *writer
                .page_ids()
                .get(page_index as usize)
                .ok_or_else(|| DocumentIoFailure::preflight("Sayfa nesnesi bulunamadı"))?;
            let (annots_arr_id, annots) = read_page_annots_array(&writer, page_id)?;
            let target_idx = resolve_annot_index(&writer, &annots, &annot_id)?;

            // BFS: hedef, tüm geçişli /IRT yanıtları ve /Parent veya /Popup ile bağlı popup'lar.
            let mut to_delete_indices = HashSet::new();
            let mut to_delete_ids = HashSet::new();
            let mut queue = VecDeque::new();

            to_delete_indices.insert(target_idx);
            if let Ok(target_obj_id) = annots[target_idx].as_reference() {
                to_delete_ids.insert(target_obj_id);
                queue.push_back(target_obj_id);
            } else if let Ok(dict) = writer
                .resolve(&annots[target_idx])
                .and_then(|o| o.as_dict().map_err(|_| DocumentIoFailure::preflight("")))
            {
                if let Ok(Object::Reference(popup_id)) = dict.get(b"Popup") {
                    if to_delete_ids.insert(*popup_id) {
                        for (idx, entry) in annots.iter().enumerate() {
                            if entry.as_reference().ok() == Some(*popup_id) {
                                to_delete_indices.insert(idx);
                            }
                        }
                        queue.push_back(*popup_id);
                    }
                }
            }

            while let Some(del_id) = queue.pop_front() {
                // Silinen nesnenin doğrudan işaret ettiği /Popup varsa onu da sil.
                if let Ok(del_dict) = writer.dict(del_id) {
                    if let Ok(Object::Reference(popup_id)) = del_dict.get(b"Popup") {
                        if to_delete_ids.insert(*popup_id) {
                            for (idx, entry) in annots.iter().enumerate() {
                                if entry.as_reference().ok() == Some(*popup_id) {
                                    to_delete_indices.insert(idx);
                                }
                            }
                            queue.push_back(*popup_id);
                        }
                    }
                }
                for (idx, entry) in annots.iter().enumerate() {
                    if to_delete_indices.contains(&idx) {
                        continue;
                    }
                    let Ok(dict) = writer.resolve(entry).and_then(|o| {
                        o.as_dict()
                            .map_err(|_| DocumentIoFailure::preflight("Annotation sözlük değil"))
                    }) else {
                        continue;
                    };
                    let irt_matches = matches!(
                        dict.get(b"IRT"),
                        Ok(Object::Reference(irt_id)) if *irt_id == del_id
                    );
                    let popup_parent_matches = matches!(
                        dict.get(b"Parent"),
                        Ok(Object::Reference(parent_id)) if *parent_id == del_id
                    ) && dict
                        .get(b"Subtype")
                        .ok()
                        .and_then(|o| writer.resolve(o).ok())
                        .and_then(|o| o.as_name().ok())
                        == Some(b"Popup");
                    if irt_matches || popup_parent_matches {
                        to_delete_indices.insert(idx);
                        if let Ok(child_id) = entry.as_reference() {
                            if to_delete_ids.insert(child_id) {
                                queue.push_back(child_id);
                            }
                        }
                    }
                }
            }

            let deleted_count = to_delete_indices.len();
            let remaining: Vec<Object> = annots
                .into_iter()
                .enumerate()
                .filter_map(|(idx, obj)| (!to_delete_indices.contains(&idx)).then_some(obj))
                .collect();

            if let Some(arr_id) = annots_arr_id {
                writer.set(arr_id, Object::Array(remaining));
            } else {
                writer.edit(page_id, |dict| {
                    dict.set("Annots", Object::Array(remaining));
                })?;
            }
            writer.finish(temp)?;

            // Yapısal doğrulama: silinen herhangi bir ObjectId'ye işaret eden sarkan /IRT kalmamalı.
            verify_no_dangling_irt(temp, write_password.as_deref(), page_index, &to_delete_ids)?;

            Ok((page_count, previous_count, deleted_count))
        },
        move |document, (page_count, previous_count, deleted_count)| {
            if usize::from(document.pages().len()) != *page_count {
                return Err(DocumentIoFailure::invariant(
                    "Annotation silme sayfa sayısını değiştirdi",
                ));
            }
            let after = page_annotation_fingerprints(document, page_index as u16)?;
            if after.len() + *deleted_count != *previous_count {
                return Err(DocumentIoFailure::invariant(format!(
                    "Annotation sayısı -{deleted_count} olmadı: önce {previous_count}, sonra {}",
                    after.len()
                )));
            }
            Ok(())
        },
    )
}

fn verify_no_dangling_irt(
    temp: &Path,
    password: Option<&str>,
    page_index: u32,
    deleted_ids: &HashSet<ObjectId>,
) -> Result<(), DocumentIoFailure> {
    if deleted_ids.is_empty() {
        return Ok(());
    }
    let doc = load_temp_for_verify(temp, password, "Silme çıktısı")?;
    let page_id = *doc
        .get_pages()
        .get(&(page_index + 1))
        .ok_or_else(|| DocumentIoFailure::invariant("Sayfa bulunamadı"))?;
    let page_dict = doc
        .get_dictionary(page_id)
        .map_err(|_| DocumentIoFailure::invariant("Sayfa sözlüğü okunamadı"))?;
    let Some(annots) = page_dict
        .get(b"Annots")
        .ok()
        .and_then(|o| resolve_obj(&doc, o))
        .and_then(|o| o.as_array().ok())
    else {
        return Ok(());
    };
    for entry in annots {
        if let Some(dict) = resolve_obj(&doc, entry).and_then(|o| o.as_dict().ok()) {
            if let Ok(Object::Reference(irt_id)) = dict.get(b"IRT") {
                if deleted_ids.contains(irt_id) {
                    return Err(DocumentIoFailure::invariant(
                        "Silme sonrası sarkan /IRT referansı tespit edildi",
                    ));
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// XFDF / FDF İçe Aktarma Yapısal Geçişi (IRT, Rich Text `/RC`/`/DS`, ve
// `Line`/`Polygon`/`FreeText`/`Stamp`)
// ---------------------------------------------------------------------------

/// Step 1 (PDFium) tarafından oluşturulmuş bir açıklamaya Step 2'de (`StructureWriter`) eklenecek
/// yapısal alanlar.
pub(crate) struct Step1StructuralPatch {
    pub(crate) page_index: u32,
    /// Step 1 sonrası sayfanın `/Annots` dizisindeki 0-tabanlı indeks.
    pub(crate) annot_index: usize,
    pub(crate) rich_text: Option<String>,
    pub(crate) default_style: Option<String>,
    pub(crate) subject: Option<String>,
    pub(crate) interior_color: Option<[u8; 3]>,
    pub(crate) opacity: Option<f32>,
    pub(crate) in_reply_to: Option<String>,
    pub(crate) reply_type: Option<crate::xfdf::ReplyType>,
}

const VALID_LINE_ENDINGS: &[&str] = &[
    "None",
    "Square",
    "Circle",
    "Diamond",
    "OpenArrow",
    "ClosedArrow",
    "Butt",
    "ROpenArrow",
    "RClosedArrow",
    "Slash",
];

fn sanitize_line_ending(name: &str) -> &'static str {
    VALID_LINE_ENDINGS
        .iter()
        .copied()
        .find(|&valid| valid == name)
        .unwrap_or("None")
}

fn sanitize_import_stamp_name(name: Option<&str>) -> String {
    match name {
        Some(n)
            if !n.is_empty()
                && n.len() <= 64
                && n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) =>
        {
            n.to_string()
        }
        _ => "Draft".to_string(),
    }
}

fn build_empty_box_ap(
    writer: &mut StructureWriter,
    rect_w: f32,
    rect_h: f32,
    fill_rgb: Option<[f32; 3]>,
    opacity: f32,
) -> ObjectId {
    let w = rect_w.max(1.0);
    let h = rect_h.max(1.0);
    let mut content = String::from("q\n");
    let mut resources = Dictionary::new();
    if opacity < 1.0 - 1e-4 {
        let gs_id = add_ext_gstate(writer, opacity);
        resources.set(
            "ExtGState",
            dictionary! { "GS0" => Object::Reference(gs_id) },
        );
        content.push_str("/GS0 gs\n");
    }
    if let Some(frgb) = fill_rgb {
        content.push_str(&format!(
            "{} {} {} rg 0 0 {} {} re f\n",
            fmt_num(frgb[0]),
            fmt_num(frgb[1]),
            fmt_num(frgb[2]),
            fmt_num(w),
            fmt_num(h),
        ));
    }
    content.push_str("Q\n");
    let stream_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "FormType" => 1,
        "BBox" => rect_object([0.0, 0.0, w, h]),
        "Resources" => Object::Dictionary(resources),
    };
    writer.add(Stream::new(stream_dict, content.into_bytes()))
}

fn rgb_from_u8([r, g, b]: [u8; 3]) -> [f32; 3] {
    [
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    ]
}

/// Sayfadaki bir annotation girişi inline sözlük ise `/IRT` hedefi olabilmesi için dolaylı
/// nesneye yükseltir ve `ObjectId`'sini döndürür.
fn ensure_indirect_annot(
    writer: &mut StructureWriter,
    page_id: ObjectId,
    annots_arr_id: Option<ObjectId>,
    annots: &mut [Object],
    index: usize,
) -> Result<ObjectId, DocumentIoFailure> {
    if let Ok(id) = annots[index].as_reference() {
        return Ok(id);
    }
    let dict = writer
        .resolve(&annots[index])?
        .as_dict()
        .map_err(|_| DocumentIoFailure::preflight("Annotation sözlük değil"))?
        .clone();
    let promoted_id = writer.add(dict);
    annots[index] = Object::Reference(promoted_id);
    if let Some(arr_id) = annots_arr_id {
        writer.set(arr_id, Object::Array(annots.to_vec()));
    } else {
        let updated = annots.to_vec();
        writer.edit(page_id, |d| d.set("Annots", Object::Array(updated)))?;
    }
    Ok(promoted_id)
}

fn can_be_reply_parent(writer: &StructureWriter, obj_id: ObjectId) -> bool {
    let Ok(dict) = writer.dict(obj_id) else {
        return false;
    };
    let subtype = dict
        .get(b"Subtype")
        .ok()
        .and_then(|o| writer.resolve(o).ok())
        .and_then(|o| o.as_name().ok())
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    !REFUSED_REPLY_PARENT_SUBTYPES.contains(&subtype)
}

/// Step 2 artımlı yapısal geçişi:
/// - Step 1'de oluşturulan klasik açıklamaların `/RC`, `/DS`, `/Subj`, `/IC`, `/CA`, `/IRT`,
///   `/RT` alanlarını ekler;
/// - Yeni yapısal açıklamaları (`Line`, `Polygon`, `FreeText`, `Stamp`) ve `Text` yanıtlarını
///   (`/IRT` + `/RT`) topolojik sırada artımlı olarak yazar;
/// - Orijinal baytları koruyarak `temp`'e kaydeder.
pub(crate) fn import_annotations_structured_pass(
    pdfium: &Pdfium,
    source: &Path,
    temp: &Path,
    password: Option<&str>,
    step1_patches: &[Step1StructuralPatch],
    step2_annotations: &[crate::xfdf::XfdfAnnotation],
) -> Result<(), DocumentIoFailure> {
    use crate::xfdf::{AnnotKind, ReplyType};

    let mut writer =
        StructureWriter::load_with_credential(source, password, "XFDF/FDF açıklama içe aktarma")?;
    check_file_permission(
        pdfium.bindings(),
        source,
        password,
        RequiredPermission::Annotate,
    )
    .map_err(DocumentIoFailure::preflight)?;
    let page_rotations: HashMap<u32, u16> = {
        let reader = open_pdfium_doc(pdfium, source.to_string_lossy().as_ref(), password)
            .map_err(DocumentIoFailure::preflight)?;
        let pdfium_pages = usize::from(reader.pages().len());
        let lopdf_pages = writer.page_ids().len();
        if pdfium_pages != lopdf_pages {
            return Err(DocumentIoFailure::preflight(format!(
                "Sayfa ağacında {lopdf_pages} sayfa var, PDFium {pdfium_pages} sayfa görüyor"
            )));
        }
        let mut rots = HashMap::new();
        for annot in step2_annotations {
            if let std::collections::hash_map::Entry::Vacant(e) = rots.entry(annot.page) {
                let rot = reader
                    .pages()
                    .get(annot.page as u16)
                    .map(|p| page_rotation_degrees(&p))
                    .unwrap_or(0);
                e.insert(rot);
            }
        }
        rots
    };

    // Etkilenen sayfalar için mevcut `/NM -> ObjectId` ve inline indeks haritasını hazırla.
    let mut affected_pages: HashSet<u32> = HashSet::new();
    for p in step1_patches {
        affected_pages.insert(p.page_index);
    }
    for a in step2_annotations {
        affected_pages.insert(a.page);
    }

    // Sayfa başına: (page_id, nm -> ObjectId veya inline indeks).
    let mut page_nm_to_obj: HashMap<u32, HashMap<String, ObjectId>> = HashMap::new();
    let mut page_nm_to_inline_idx: HashMap<u32, HashMap<String, usize>> = HashMap::new();

    for &page_index in &affected_pages {
        let page_id = *writer
            .page_ids()
            .get(page_index as usize)
            .ok_or_else(|| DocumentIoFailure::preflight("Sayfa nesnesi bulunamadı"))?;
        let (_, annots) = read_page_annots_array(&writer, page_id)?;
        let mut nm_obj = HashMap::new();
        let mut nm_inline = HashMap::new();
        for (idx, entry) in annots.iter().enumerate() {
            let Ok(dict) = writer.resolve(entry).and_then(|o| {
                o.as_dict()
                    .map_err(|_| DocumentIoFailure::preflight("Annotation sözlük değil"))
            }) else {
                continue;
            };
            let nm = dict
                .get(b"NM")
                .ok()
                .and_then(|o| writer.resolve(o).ok())
                .and_then(|o| o.as_str().ok())
                .map(decode_pdf_text)
                .filter(|s| !s.is_empty());
            if let Some(nm) = nm {
                if let Ok(obj_id) = entry.as_reference() {
                    nm_obj.entry(nm).or_insert(obj_id);
                } else {
                    nm_inline.entry(nm).or_insert(idx);
                }
            }
        }
        page_nm_to_obj.insert(page_index, nm_obj);
        page_nm_to_inline_idx.insert(page_index, nm_inline);
    }

    // Bir sayfadaki hedef /NM için ObjectId çözümle (inline ise dolaylıya yükselt).
    let resolve_parent_obj = |writer: &mut StructureWriter,
                              page_index: u32,
                              parent_nm: &str,
                              page_nm_to_obj: &mut HashMap<u32, HashMap<String, ObjectId>>,
                              page_nm_to_inline_idx: &mut HashMap<u32, HashMap<String, usize>>|
     -> Result<Option<ObjectId>, DocumentIoFailure> {
        if let Some(&obj_id) = page_nm_to_obj
            .get(&page_index)
            .and_then(|m| m.get(parent_nm))
        {
            return Ok(can_be_reply_parent(writer, obj_id).then_some(obj_id));
        }
        let inline_idx = page_nm_to_inline_idx
            .get(&page_index)
            .and_then(|m| m.get(parent_nm).copied());
        if let Some(idx) = inline_idx {
            let page_id = *writer
                .page_ids()
                .get(page_index as usize)
                .ok_or_else(|| DocumentIoFailure::preflight("Sayfa nesnesi bulunamadı"))?;
            let (arr_id, mut annots) = read_page_annots_array(writer, page_id)?;
            if idx < annots.len() {
                let promoted = ensure_indirect_annot(writer, page_id, arr_id, &mut annots, idx)?;
                page_nm_to_obj
                    .entry(page_index)
                    .or_default()
                    .insert(parent_nm.to_string(), promoted);
                if let Some(m) = page_nm_to_inline_idx.get_mut(&page_index) {
                    m.remove(parent_nm);
                }
                return Ok(can_be_reply_parent(writer, promoted).then_some(promoted));
            }
        }
        Ok(None)
    };

    // 1. Step 1 klasik açıklamalarının metadata/zengin-metin alanlarını uygula (IRT hariç).
    let mut deferred_step1_irt: Vec<(u32, ObjectId, String, Option<ReplyType>)> = Vec::new();
    for patch in step1_patches {
        let page_id = *writer
            .page_ids()
            .get(patch.page_index as usize)
            .ok_or_else(|| DocumentIoFailure::preflight("Sayfa nesnesi bulunamadı"))?;
        let (arr_id, mut annots) = read_page_annots_array(&writer, page_id)?;
        if patch.annot_index >= annots.len() {
            continue;
        }
        let obj_id = ensure_indirect_annot(
            &mut writer,
            page_id,
            arr_id,
            &mut annots,
            patch.annot_index,
        )?;
        writer.edit(obj_id, |dict| {
            if let Some(rc) = patch.rich_text.as_deref() {
                dict.set("RC", pdf_text_string(rc));
            }
            if let Some(ds) = patch.default_style.as_deref() {
                dict.set("DS", pdf_text_string(ds));
            }
            if let Some(subj) = patch.subject.as_deref() {
                dict.set("Subj", pdf_text_string(subj));
            }
            if let Some(ic) = patch.interior_color {
                dict.set("IC", rgb_array(rgb_from_u8(ic)));
            }
            if let Some(ca) = patch.opacity {
                dict.set("CA", Object::Real(ca.clamp(0.0, 1.0)));
            }
        })?;
        if let Some(irt_nm) = patch.in_reply_to.as_ref() {
            deferred_step1_irt.push((patch.page_index, obj_id, irt_nm.clone(), patch.reply_type));
        }
    }

    // 2. Step 2 açıklamalarını (yapısal + Text yanıtları) topolojik sırada oluştur.
    let now = pdf_date_utc(SystemTime::now());
    for annot in step2_annotations {
        let page_id = *writer
            .page_ids()
            .get(annot.page as usize)
            .ok_or_else(|| DocumentIoFailure::preflight("Sayfa nesnesi bulunamadı"))?;
        let page_rotation = page_rotations.get(&annot.page).copied().unwrap_or(0);

        let resolved_parent_id = if let Some(parent_nm) = annot.in_reply_to.as_deref() {
            resolve_parent_obj(
                &mut writer,
                annot.page,
                parent_nm,
                &mut page_nm_to_obj,
                &mut page_nm_to_inline_idx,
            )?
        } else {
            None
        };

        let nm = annot.name.clone().unwrap_or_else(new_annotation_nm);
        let cdate = annot.creation_date.as_deref().unwrap_or(&now);
        let mdate = annot.date.as_deref().unwrap_or(&now);

        let mut annot_dict = dictionary! {
            "Type" => "Annot",
            "NM" => pdf_text_string(&nm),
            "CreationDate" => pdf_text_string(cdate),
            "M" => pdf_text_string(mdate),
            "P" => Object::Reference(page_id),
        };
        if let Some(t) = annot.title.as_deref() {
            annot_dict.set("T", pdf_text_string(t));
        }
        if let Some(subj) = annot.subject.as_deref() {
            annot_dict.set("Subj", pdf_text_string(subj));
        }
        if let Some(contents) = annot.contents.as_deref() {
            annot_dict.set("Contents", pdf_text_string(contents));
        }
        if let Some(rc) = annot.rich_text.as_deref() {
            annot_dict.set("RC", pdf_text_string(rc));
        }
        if let Some(ds) = annot.default_style.as_deref() {
            annot_dict.set("DS", pdf_text_string(ds));
        }

        if let Some(parent_id) = resolved_parent_id {
            let rt = annot.reply_type.unwrap_or(ReplyType::Reply);
            annot_dict.set("IRT", Object::Reference(parent_id));
            annot_dict.set("RT", Object::Name(rt.pdf_name().as_bytes().to_vec()));
        }

        match annot.kind {
            AnnotKind::Text => {
                // Yanıt notu (veya sarkan /IRT'si düşürülen not).
                let is_reply = resolved_parent_id.is_some()
                    && annot.reply_type.unwrap_or(ReplyType::Reply) == ReplyType::Reply;
                annot_dict.set("Subtype", "Text");
                annot_dict.set(
                    "F",
                    Object::Integer(if is_reply {
                        ANNOT_FLAG_HIDDEN
                    } else {
                        ANNOT_FLAG_PRINT
                    }),
                );
                let mut rect = annot.rect;
                if (rect[2] - rect[0]).abs() < 0.01 && (rect[3] - rect[1]).abs() < 0.01 {
                    if let Some(parent_id) = resolved_parent_id {
                        if let Ok(pdict) = writer.dict(parent_id) {
                            if let Some(arr) = pdict
                                .get(b"Rect")
                                .ok()
                                .and_then(|o| writer.resolve(o).ok())
                                .and_then(|o| o.as_array().ok())
                            {
                                if arr.len() == 4 {
                                    let vals: Vec<f32> = arr
                                        .iter()
                                        .filter_map(|o| match o {
                                            Object::Real(v) => Some(*v),
                                            Object::Integer(v) => Some(*v as f32),
                                            _ => None,
                                        })
                                        .collect();
                                    if vals.len() == 4 {
                                        rect = [vals[0], vals[1], vals[2], vals[3]];
                                    }
                                }
                            }
                        }
                    }
                }
                annot_dict.set("Rect", rect_object(rect));
                if let Some(color) = annot.color {
                    annot_dict.set("C", rgb_array(rgb_from_u8(color)));
                }
            }
            AnnotKind::Line => {
                let rgb = rgb_from_u8(annot.color.unwrap_or([220, 38, 38]));
                let stroke_width = annot
                    .width
                    .unwrap_or(DEFAULT_STROKE_WIDTH)
                    .clamp(0.5, 24.0);
                let opacity = annot.opacity.unwrap_or(DEFAULT_OPACITY).clamp(0.05, 1.0);
                let [x1, y1, x2, y2] = annot.line.unwrap_or(annot.rect);
                let p1 = [x1, y1];
                let mut p2 = [x2, y2];
                if (p2[0] - p1[0]).hypot(p2[1] - p1[1]) < MIN_LINE_LENGTH_PT {
                    p2 = [p1[0] + MIN_LINE_LENGTH_PT, p1[1]];
                }
                let [head_le, tail_le] = annot
                    .line_endings
                    .as_ref()
                    .map(|[h, t]| [sanitize_line_ending(h), sanitize_line_ending(t)])
                    .unwrap_or(["None", "None"]);
                let arrow_style = match tail_le {
                    "ClosedArrow" => Some("ClosedArrow"),
                    "OpenArrow" => Some("OpenArrow"),
                    _ => None,
                };
                let (ap_rect, ap_id) = build_line_or_arrow_ap(
                    &mut writer,
                    p1,
                    p2,
                    rgb,
                    stroke_width,
                    opacity,
                    arrow_style,
                );
                annot_dict.set("Subtype", "Line");
                annot_dict.set("F", Object::Integer(ANNOT_FLAG_PRINT));
                annot_dict.set("Rect", rect_object(ap_rect));
                annot_dict.set(
                    "L",
                    Object::Array(vec![
                        Object::Real(p1[0]),
                        Object::Real(p1[1]),
                        Object::Real(p2[0]),
                        Object::Real(p2[1]),
                    ]),
                );
                annot_dict.set(
                    "LE",
                    Object::Array(vec![
                        Object::Name(head_le.as_bytes().to_vec()),
                        Object::Name(tail_le.as_bytes().to_vec()),
                    ]),
                );
                annot_dict.set("C", rgb_array(rgb));
                if let Some(ic) = annot.interior_color {
                    annot_dict.set("IC", rgb_array(rgb_from_u8(ic)));
                } else if arrow_style == Some("ClosedArrow") {
                    annot_dict.set("IC", rgb_array(rgb));
                }
                annot_dict.set(
                    "BS",
                    dictionary! { "W" => Object::Real(stroke_width), "S" => "S" },
                );
                annot_dict.set("CA", Object::Real(opacity));
                annot_dict.set("AP", dictionary! { "N" => Object::Reference(ap_id) });
            }
            AnnotKind::Polygon => {
                let rgb = rgb_from_u8(annot.color.unwrap_or([37, 99, 235]));
                let fill_rgb = annot.interior_color.map(rgb_from_u8);
                let stroke_width = annot
                    .width
                    .unwrap_or(DEFAULT_STROKE_WIDTH)
                    .clamp(0.5, 24.0);
                let opacity = annot.opacity.unwrap_or(DEFAULT_OPACITY).clamp(0.05, 1.0);
                let (ap_rect, ap_id) = build_polygon_ap(
                    &mut writer,
                    &annot.vertices,
                    rgb,
                    fill_rgb,
                    stroke_width,
                    opacity,
                );
                let mut vertices = Vec::with_capacity(annot.vertices.len() * 2);
                for &[x, y] in &annot.vertices {
                    vertices.push(Object::Real(x));
                    vertices.push(Object::Real(y));
                }
                annot_dict.set("Subtype", "Polygon");
                annot_dict.set("F", Object::Integer(ANNOT_FLAG_PRINT));
                annot_dict.set("Rect", rect_object(ap_rect));
                annot_dict.set("Vertices", Object::Array(vertices));
                annot_dict.set("C", rgb_array(rgb));
                if let Some(frgb) = fill_rgb {
                    annot_dict.set("IC", rgb_array(frgb));
                }
                annot_dict.set(
                    "BS",
                    dictionary! { "W" => Object::Real(stroke_width), "S" => "S" },
                );
                annot_dict.set("CA", Object::Real(opacity));
                annot_dict.set("AP", dictionary! { "N" => Object::Reference(ap_id) });
            }
            AnnotKind::FreeText => {
                let parsed_da = annot
                    .default_appearance
                    .as_deref()
                    .map(crate::forms::parse_da_string);
                let font_size = parsed_da
                    .as_ref()
                    .and_then(|d| d.font_size)
                    .unwrap_or(DEFAULT_FONT_SIZE)
                    .clamp(6.0, 72.0);
                let text_rgb = parsed_da
                    .as_ref()
                    .and_then(|d| d.text_color)
                    .unwrap_or_else(|| rgb_from_u8(annot.color.unwrap_or([0, 0, 0])));
                let fill_rgb = annot.interior_color.map(rgb_from_u8);
                let opacity = annot.opacity.unwrap_or(DEFAULT_OPACITY).clamp(0.05, 1.0);
                let rect = annot.rect;
                let rect_w = (rect[2] - rect[0]).max(4.0);
                let rect_h = (rect[3] - rect[1]).max(4.0);
                let text = annot.contents.as_deref().unwrap_or("");
                let da = annot.default_appearance.clone().unwrap_or_else(|| {
                    format!(
                        "/Helv {} Tf {} {} {} rg",
                        fmt_num(font_size),
                        fmt_num(text_rgb[0]),
                        fmt_num(text_rgb[1]),
                        fmt_num(text_rgb[2]),
                    )
                });
                let ap_id = if text.trim().is_empty() {
                    build_empty_box_ap(&mut writer, rect_w, rect_h, fill_rgb, opacity)
                } else {
                    build_freetext_ap(
                        pdfium.bindings(),
                        &mut writer,
                        rect_w,
                        rect_h,
                        page_rotation,
                        text,
                        font_size,
                        text_rgb,
                        fill_rgb,
                        opacity,
                    )?
                };
                annot_dict.set("Subtype", "FreeText");
                annot_dict.set("F", Object::Integer(ANNOT_FLAG_PRINT));
                annot_dict.set("Rect", rect_object(rect));
                annot_dict.set("DA", pdf_ascii_string(&da));
                if let Some(frgb) = fill_rgb {
                    annot_dict.set("C", rgb_array(frgb));
                } else if let Some(c) = annot.color {
                    annot_dict.set("C", rgb_array(rgb_from_u8(c)));
                }
                annot_dict.set("CA", Object::Real(opacity));
                annot_dict.set("AP", dictionary! { "N" => Object::Reference(ap_id) });
            }
            AnnotKind::Stamp => {
                let stamp_name = sanitize_import_stamp_name(annot.stamp_name.as_deref());
                let rgb = rgb_from_u8(annot.color.unwrap_or([220, 38, 38]));
                let opacity = annot
                    .opacity
                    .unwrap_or(DEFAULT_STAMP_OPACITY)
                    .clamp(0.05, 1.0);
                let rect = annot.rect;
                let rect_w = (rect[2] - rect[0]).max(8.0);
                let rect_h = (rect[3] - rect[1]).max(8.0);
                let ap_id = build_stamp_ap(
                    &mut writer,
                    rect_w,
                    rect_h,
                    page_rotation,
                    &stamp_name,
                    rgb,
                    opacity,
                );
                annot_dict.set("Subtype", "Stamp");
                annot_dict.set("F", Object::Integer(ANNOT_FLAG_PRINT));
                annot_dict.set("Name", Object::Name(stamp_name.as_bytes().to_vec()));
                annot_dict.set("Rect", rect_object(rect));
                annot_dict.set("C", rgb_array(rgb));
                annot_dict.set("CA", Object::Real(opacity));
                annot_dict.set("AP", dictionary! { "N" => Object::Reference(ap_id) });
            }
            _ => continue,
        }

        let annot_obj_id = writer.add(annot_dict);
        append_page_annot(&mut writer, page_id, annot_obj_id)?;
        page_nm_to_obj
            .entry(annot.page)
            .or_default()
            .entry(nm)
            .or_insert(annot_obj_id);
    }

    // 3. Step 1 açıklamalarından `/IRT` taşıyanları (ör. `/RT /Group` ile gruplanmış şekil/vurgu)
    //    tüm ebeveynler oluşturulduktan sonra bağla.
    for (page_index, child_obj_id, parent_nm, reply_type) in deferred_step1_irt {
        if let Some(parent_id) = resolve_parent_obj(
            &mut writer,
            page_index,
            &parent_nm,
            &mut page_nm_to_obj,
            &mut page_nm_to_inline_idx,
        )? {
            if parent_id != child_obj_id {
                let rt = reply_type.unwrap_or(ReplyType::Reply);
                writer.edit(child_obj_id, |dict| {
                    dict.set("IRT", Object::Reference(parent_id));
                    dict.set("RT", Object::Name(rt.pdf_name().as_bytes().to_vec()));
                })?;
            }
        }
    }

    writer.finish(temp)?;
    Ok(())
}
