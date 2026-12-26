//! Contiguous image strip merging.
//!
//! Runs BEFORE `images::run` so horizontal or vertical image strips emitted by scanners and
//! printers are stitched into a single Image XObject and resampled/compressed once without
//! boundary seams or double-JPEGing.

use super::cleanup::{own_xobjects, reachable_ref_counts, xobjects_dict_mut};
use super::filters::{self, CanonicalFilter};
use super::images::{
    classify_color_space, decode_smask_samples, encode_1bit_lossless, encode_8bit_stream,
    is_1bit_monochrome, is_hard_skip_image, mono_thresholds, resample_8bit, try_decode_native,
    verify_generic_stream_bytes, ColorSpaceKind, MAX_PIXELS,
};
use super::pdfium_decode::{self, DecodedPixels};
use super::walk::{
    held_page_resources, int, name, resources_has_default_cs, user_unit, Matrix, PAGE_DECODE_BUDGET,
};
use super::{ImageCompression, OptimizeReport, OptimizeSettings};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use pdfium_render::prelude::PdfiumLibraryBindings;
use std::collections::{HashMap, HashSet};

/// Maximum merged width or height (pixels).
const MAX_MERGED_DIM: u32 = 65_535;
/// Geometric contiguity tolerance in physical points.
const GEOM_EPS_PT: f64 = 1e-2;
/// Maximum allowed relative PPI difference between strips in a run (1%).
const MAX_PPI_REL_DIFF: f64 = 0.01;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PageMergeDelta {
    pub(crate) object_delta: i32,
    pub(crate) lossy: bool,
}

pub(crate) struct StripMergeOutcome {
    pub(crate) skip_ids: HashSet<ObjectId>,
    pub(crate) page_deltas: Vec<PageMergeDelta>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Orientation {
    /// Stacked vertically, first strip on top (`f_i == f_{i+1} + d_{i+1}`).
    HorizontalTopDown,
    /// Stacked vertically, first strip on bottom (`f_i + d_i == f_{i+1}`).
    HorizontalBottomUp,
    /// Side-by-side, first strip on left (`e_i + a_i == e_{i+1}`).
    VerticalLeftRight,
    /// Side-by-side, first strip on right (`e_i == e_{i+1} + a_{i+1}`).
    VerticalRightLeft,
}

struct StripCandidate {
    op_start: usize,
    op_end: usize,
    xobj_name: Vec<u8>,
    img_id: ObjectId,
    smask_id: Option<ObjectId>,
    /// Local axis-aligned `[a, 0, 0, d, e, f]` inside `q ... Q`.
    a: f64,
    d: f64,
    e: f64,
    f: f64,
    outer_a: f64,
    outer_d: f64,
    w: u32,
    h: u32,
    is_1bit: bool,
    interpolate: bool,
    intent: Option<Vec<u8>>,
    cs: Option<ColorSpaceKind>,
    was_dct: bool,
    layers: Vec<(CanonicalFilter, Option<Dictionary>)>,
}

struct MergedRun {
    op_start: usize,
    op_end: usize,
    first_name: Vec<u8>,
    first_id: ObjectId,
    first_smask_id: Option<ObjectId>,
    removed_names: Vec<Vec<u8>>,
    merged_cm: [f64; 6],
    merged_stream: Stream,
    merged_smask: Option<Stream>,
    strip_count: usize,
    lossy: bool,
    resized: bool,
    bytes_before: usize,
    bytes_after: usize,
}

fn is_upright_axis_aligned(m: Matrix) -> bool {
    let [a, b, c, d, ..] = m.0;
    b.abs() <= 1e-6 && c.abs() <= 1e-6 && a > 1e-3 && d > 1e-3
}

/// Matches a strict `q cm+ Do Q` block starting at `ops[0]`.
/// Returns `(op_count, composed_local_matrix, xobject_name)`.
fn match_strip_block(ops: &[Operation]) -> Option<(usize, Matrix, Vec<u8>)> {
    if ops.len() < 4 || ops[0].operator != "q" || !ops[0].operands.is_empty() {
        return None;
    }
    let mut i = 1;
    let mut local = Matrix::IDENTITY;
    let mut cm_count = 0usize;
    while let Some(op) = ops.get(i) {
        if op.operator == "cm" {
            let m = Matrix::from_operands(&op.operands)?;
            local = m.then(&local);
            cm_count += 1;
            i += 1;
        } else {
            break;
        }
    }
    if cm_count == 0 {
        return None;
    }
    let do_op = ops.get(i)?;
    if do_op.operator != "Do" || do_op.operands.len() != 1 {
        return None;
    }
    let Object::Name(ref xobj_name) = do_op.operands[0] else {
        return None;
    };
    let q_end = ops.get(i + 1)?;
    if q_end.operator != "Q" || !q_end.operands.is_empty() {
        return None;
    }
    Some((i + 2, local, xobj_name.clone()))
}

fn resolve_bool_default_false(document: &Document, dict: &Dictionary, key: &[u8]) -> Option<bool> {
    match dict.get(key) {
        Err(_) => Some(false),
        Ok(obj) => match filters::resolve_strict(document, obj)? {
            Object::Boolean(b) => Some(*b),
            _ => None,
        },
    }
}

fn resolve_opt_name(document: &Document, dict: &Dictionary, key: &[u8]) -> Option<Option<Vec<u8>>> {
    match dict.get(key) {
        Err(_) => Some(None),
        Ok(obj) => match filters::resolve_strict(document, obj)? {
            Object::Name(n) => Some(Some(n.clone())),
            _ => None,
        },
    }
}

struct StripBlock {
    op_start: usize,
    op_end: usize,
    local: Matrix,
    outer: Matrix,
    xobj_name: Vec<u8>,
}

fn validate_strip_candidate(
    document: &Document,
    xobjects: &Dictionary,
    graph_refs: &HashMap<ObjectId, usize>,
    page_draw_counts: &HashMap<Vec<u8>, usize>,
    block: StripBlock,
) -> Option<StripCandidate> {
    let StripBlock {
        op_start,
        op_end,
        local,
        outer,
        xobj_name,
    } = block;
    if !is_upright_axis_aligned(outer) || !is_upright_axis_aligned(local) {
        return None;
    }
    if page_draw_counts.get(&xobj_name).copied().unwrap_or(0) != 1 {
        return None;
    }
    let Ok(Object::Reference(img_id)) = xobjects.get(&xobj_name) else {
        return None;
    };
    let img_id = *img_id;
    // Unique ownership across the entire reachable document graph.
    if graph_refs.get(&img_id).copied().unwrap_or(0) != 1 {
        return None;
    }
    let Object::Stream(stream) = document.objects.get(&img_id)? else {
        return None;
    };
    if name(&stream.dict, b"Subtype") != Some(b"Image") {
        return None;
    }
    if is_hard_skip_image(document, &stream.dict) || stream.dict.has(b"OC") {
        return None;
    }
    let w = u32::try_from(int(&stream.dict, b"Width")?).ok()?;
    let h = u32::try_from(int(&stream.dict, b"Height")?).ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let layers = filters::resolve_filters_and_parms(document, &stream.dict)?;
    if layers.iter().any(|(f, _)| *f == CanonicalFilter::Crypt) {
        return None;
    }
    let last_filter = layers.last().map(|(f, _)| *f);
    let is_jpx = last_filter == Some(CanonicalFilter::JpxDecode);
    let was_dct = last_filter == Some(CanonicalFilter::DctDecode);
    let cs = classify_color_space(document, &stream.dict, is_jpx)?;
    let is_1bit = is_1bit_monochrome(&stream.dict, cs, &layers);
    let interpolate = resolve_bool_default_false(document, &stream.dict, b"Interpolate")?;
    let intent = resolve_opt_name(document, &stream.dict, b"Intent")?;

    // Check /SMask if present: must be an unshared matching-size 8-bit Gray mask without /Matte or /Decode.
    let smask_id = match stream.dict.get(b"SMask") {
        Err(_) => None,
        Ok(Object::Reference(mid)) => {
            if graph_refs.get(mid).copied().unwrap_or(0) != 1 {
                return None;
            }
            let Object::Stream(mask) = document.objects.get(mid)? else {
                return None;
            };
            if int(&mask.dict, b"BitsPerComponent") != Some(8)
                || mask.dict.has(b"Matte")
                || mask.dict.has(b"Decode")
                || u32::try_from(int(&mask.dict, b"Width")?).ok()? != w
                || u32::try_from(int(&mask.dict, b"Height")?).ok()? != h
            {
                return None;
            }
            Some(*mid)
        }
        Ok(_) => return None,
    };

    Some(StripCandidate {
        op_start,
        op_end,
        xobj_name,
        img_id,
        smask_id,
        a: local.0[0],
        d: local.0[3],
        e: local.0[4],
        f: local.0[5],
        outer_a: outer.0[0],
        outer_d: outer.0[3],
        w,
        h,
        is_1bit,
        interpolate,
        intent,
        cs,
        was_dct,
        layers,
    })
}

fn attributes_compatible(a: &StripCandidate, b: &StripCandidate) -> bool {
    a.is_1bit == b.is_1bit
        && a.interpolate == b.interpolate
        && a.intent == b.intent
        && a.smask_id.is_some() == b.smask_id.is_some()
        && a.img_id != b.img_id
        && a.xobj_name != b.xobj_name
        && (a.smask_id.is_none() || a.smask_id != b.smask_id)
        && (a.outer_a - b.outer_a).abs() <= 1e-9
        && (a.outer_d - b.outer_d).abs() <= 1e-9
}

fn detect_pair_orientation(
    prev: &StripCandidate,
    next: &StripCandidate,
    unit: f64,
) -> Option<Orientation> {
    let sx = prev.outer_a * unit;
    let sy = prev.outer_d * unit;
    // Horizontal strips (stacked vertically): same e, same a, same pixel width w.
    if prev.w == next.w
        && ((prev.e - next.e) * sx).abs() <= GEOM_EPS_PT
        && ((prev.a - next.a) * sx).abs() <= GEOM_EPS_PT
    {
        let ppi0 = f64::from(prev.h) / prev.d;
        let ppi1 = f64::from(next.h) / next.d;
        if (ppi1 - ppi0).abs() / ppi0 <= MAX_PPI_REL_DIFF {
            if ((prev.f - (next.f + next.d)) * sy).abs() <= GEOM_EPS_PT {
                return Some(Orientation::HorizontalTopDown);
            }
            if (((prev.f + prev.d) - next.f) * sy).abs() <= GEOM_EPS_PT {
                return Some(Orientation::HorizontalBottomUp);
            }
        }
    }
    // Vertical strips (side-by-side): same f, same d, same pixel height h.
    if prev.h == next.h
        && ((prev.f - next.f) * sy).abs() <= GEOM_EPS_PT
        && ((prev.d - next.d) * sy).abs() <= GEOM_EPS_PT
    {
        let ppi0 = f64::from(prev.w) / prev.a;
        let ppi1 = f64::from(next.w) / next.a;
        if (ppi1 - ppi0).abs() / ppi0 <= MAX_PPI_REL_DIFF {
            if (((prev.e + prev.a) - next.e) * sx).abs() <= GEOM_EPS_PT {
                return Some(Orientation::VerticalLeftRight);
            }
            if ((prev.e - (next.e + next.a)) * sx).abs() <= GEOM_EPS_PT {
                return Some(Orientation::VerticalRightLeft);
            }
        }
    }
    None
}

fn extends_run(
    first: &StripCandidate,
    prev: &StripCandidate,
    next: &StripCandidate,
    orientation: Orientation,
    unit: f64,
) -> bool {
    if !attributes_compatible(first, next) {
        return false;
    }
    let sx = first.outer_a * unit;
    let sy = first.outer_d * unit;
    match orientation {
        Orientation::HorizontalTopDown => {
            first.w == next.w
                && ((first.e - next.e) * sx).abs() <= GEOM_EPS_PT
                && ((first.a - next.a) * sx).abs() <= GEOM_EPS_PT
                && ((prev.f - (next.f + next.d)) * sy).abs() <= GEOM_EPS_PT
                && {
                    let ppi0 = f64::from(first.h) / first.d;
                    let ppi_n = f64::from(next.h) / next.d;
                    (ppi_n - ppi0).abs() / ppi0 <= MAX_PPI_REL_DIFF
                }
        }
        Orientation::HorizontalBottomUp => {
            first.w == next.w
                && ((first.e - next.e) * sx).abs() <= GEOM_EPS_PT
                && ((first.a - next.a) * sx).abs() <= GEOM_EPS_PT
                && (((prev.f + prev.d) - next.f) * sy).abs() <= GEOM_EPS_PT
                && {
                    let ppi0 = f64::from(first.h) / first.d;
                    let ppi_n = f64::from(next.h) / next.d;
                    (ppi_n - ppi0).abs() / ppi0 <= MAX_PPI_REL_DIFF
                }
        }
        Orientation::VerticalLeftRight => {
            first.h == next.h
                && ((first.f - next.f) * sy).abs() <= GEOM_EPS_PT
                && ((first.d - next.d) * sy).abs() <= GEOM_EPS_PT
                && (((prev.e + prev.a) - next.e) * sx).abs() <= GEOM_EPS_PT
                && {
                    let ppi0 = f64::from(first.w) / first.a;
                    let ppi_n = f64::from(next.w) / next.a;
                    (ppi_n - ppi0).abs() / ppi0 <= MAX_PPI_REL_DIFF
                }
        }
        Orientation::VerticalRightLeft => {
            first.h == next.h
                && ((first.f - next.f) * sy).abs() <= GEOM_EPS_PT
                && ((first.d - next.d) * sy).abs() <= GEOM_EPS_PT
                && ((prev.e - (next.e + next.a)) * sx).abs() <= GEOM_EPS_PT
                && {
                    let ppi0 = f64::from(first.w) / first.a;
                    let ppi_n = f64::from(next.w) / next.a;
                    (ppi_n - ppi0).abs() / ppi0 <= MAX_PPI_REL_DIFF
                }
        }
    }
}

/// Checks whether two image dicts have the exact same resolved `/ColorSpace` object
/// (so native stitching without PDFium color conversion has zero color seam).
fn same_resolved_cs(document: &Document, a: &Dictionary, b: &Dictionary) -> bool {
    let (Ok(ca), Ok(cb)) = (a.get(b"ColorSpace"), b.get(b"ColorSpace")) else {
        return false;
    };
    let (Some(ra), Some(rb)) = (
        filters::resolve_strict(document, ca),
        filters::resolve_strict(document, cb),
    ) else {
        return false;
    };
    match (ra, rb) {
        (Object::Name(na), Object::Name(nb)) => na == nb,
        _ => ca == cb,
    }
}

fn stitch_pixels(
    strips: &[(&[u8], u32, u32)],
    channels: usize,
    orientation: Orientation,
    total_w: u32,
    total_h: u32,
) -> Option<Vec<u8>> {
    let tw = usize::try_from(total_w).ok()?;
    let th = usize::try_from(total_h).ok()?;
    let total_bytes = tw.checked_mul(th)?.checked_mul(channels)?;
    let mut out = Vec::with_capacity(total_bytes);

    match orientation {
        Orientation::HorizontalTopDown => {
            for &(px, _, _) in strips {
                out.extend_from_slice(px);
            }
        }
        Orientation::HorizontalBottomUp => {
            // PDF Y-up: last strip is visually on top, so its rows go first.
            for &(px, _, _) in strips.iter().rev() {
                out.extend_from_slice(px);
            }
        }
        Orientation::VerticalLeftRight => {
            for y in 0..th {
                for &(px, sw, _) in strips {
                    let row_bytes = usize::try_from(sw).ok()?.checked_mul(channels)?;
                    let start = y * row_bytes;
                    out.extend_from_slice(px.get(start..start + row_bytes)?);
                }
            }
        }
        Orientation::VerticalRightLeft => {
            // Last strip is visually leftmost.
            for y in 0..th {
                for &(px, sw, _) in strips.iter().rev() {
                    let row_bytes = usize::try_from(sw).ok()?.checked_mul(channels)?;
                    let start = y * row_bytes;
                    out.extend_from_slice(px.get(start..start + row_bytes)?);
                }
            }
        }
    }
    (out.len() == total_bytes).then_some(out)
}

fn merge_run(
    bindings: &dyn PdfiumLibraryBindings,
    document: &Document,
    run: &[StripCandidate],
    orientation: Orientation,
    unit: f64,
    page_has_default_cs: bool,
    settings: &OptimizeSettings,
) -> Option<MergedRun> {
    if run.len() < 2 {
        return None;
    }
    let first = &run[0];
    let last = run.last()?;

    let (total_w, total_h, merged_cm) = match orientation {
        Orientation::HorizontalTopDown => {
            let tw = first.w;
            let th = run.iter().try_fold(0u32, |acc, s| acc.checked_add(s.h))?;
            let sum_d: f64 = run.iter().map(|s| s.d).sum();
            (tw, th, [first.a, 0.0, 0.0, sum_d, first.e, last.f])
        }
        Orientation::HorizontalBottomUp => {
            let tw = first.w;
            let th = run.iter().try_fold(0u32, |acc, s| acc.checked_add(s.h))?;
            let sum_d: f64 = run.iter().map(|s| s.d).sum();
            (tw, th, [first.a, 0.0, 0.0, sum_d, first.e, first.f])
        }
        Orientation::VerticalLeftRight => {
            let tw = run.iter().try_fold(0u32, |acc, s| acc.checked_add(s.w))?;
            let th = first.h;
            let sum_a: f64 = run.iter().map(|s| s.a).sum();
            (tw, th, [sum_a, 0.0, 0.0, first.d, first.e, first.f])
        }
        Orientation::VerticalRightLeft => {
            let tw = run.iter().try_fold(0u32, |acc, s| acc.checked_add(s.w))?;
            let th = first.h;
            let sum_a: f64 = run.iter().map(|s| s.a).sum();
            (tw, th, [sum_a, 0.0, 0.0, first.d, last.e, first.f])
        }
    };

    if total_w == 0
        || total_h == 0
        || total_w > MAX_MERGED_DIM
        || total_h > MAX_MERGED_DIM
        || u64::from(total_w) * u64::from(total_h) > MAX_PIXELS
    {
        return None;
    }

    let first_stream = match document.objects.get(&first.img_id)? {
        Object::Stream(s) => s,
        _ => return None,
    };

    let mut bytes_before = 0usize;
    for s in run {
        let Object::Stream(st) = document.objects.get(&s.img_id)? else {
            return None;
        };
        bytes_before = bytes_before.checked_add(st.content.len())?;
        if let Some(mid) = s.smask_id {
            let Object::Stream(mst) = document.objects.get(&mid)? else {
                return None;
            };
            bytes_before = bytes_before.checked_add(mst.content.len())?;
        }
    }

    let phys_w = merged_cm[0] * first.outer_a * unit;
    let phys_h = merged_cm[3] * first.outer_d * unit;
    if phys_w <= 1e-6 || phys_h <= 1e-6 {
        return None;
    }
    let ppi = (f64::from(total_w) / (phys_w / 72.0)).min(f64::from(total_h) / (phys_h / 72.0));

    // Decode all /SMask streams if present.
    let stitched_smask = if first.smask_id.is_some() {
        let mut mask_bufs = Vec::with_capacity(run.len());
        for s in run {
            let mid = s.smask_id?;
            let Object::Stream(mst) = document.objects.get(&mid)? else {
                return None;
            };
            let px = decode_smask_samples(document, mst, s.w, s.h)?;
            mask_bufs.push((px, s.w, s.h));
        }
        let refs: Vec<(&[u8], u32, u32)> = mask_bufs
            .iter()
            .map(|(buf, w, h)| (buf.as_slice(), *w, *h))
            .collect();
        Some(stitch_pixels(&refs, 1, orientation, total_w, total_h)?)
    } else {
        None
    };

    // Decode, stitch, and encode image pixels.
    let (merged_stream, nw, nh, lossy) = if first.is_1bit {
        if page_has_default_cs {
            return None;
        }
        let mut strip_bufs = Vec::with_capacity(run.len());
        for s in run {
            let Object::Stream(st) = document.objects.get(&s.img_id)? else {
                return None;
            };
            if s.layers.iter().all(|(f, _)| f.is_generic()) {
                verify_generic_stream_bytes(st, &s.layers, ColorSpaceKind::Gray, s.w, s.h)?;
            }
            let (DecodedPixels::Gray(px), dw, dh) =
                pdfium_decode::decode_image_via_pdfium(bindings, document, s.img_id, true)?
            else {
                return None;
            };
            if (dw, dh) != (s.w, s.h) {
                return None;
            }
            strip_bufs.push((px, s.w, s.h));
        }
        let refs: Vec<(&[u8], u32, u32)> = strip_bufs
            .iter()
            .map(|(buf, w, h)| (buf.as_slice(), *w, *h))
            .collect();
        let stitched = stitch_pixels(&refs, 1, orientation, total_w, total_h)?;

        let (mono_target_ppi, mono_above_ppi) = mono_thresholds(&settings.gray);
        let resize = settings.gray.downsample && ppi.is_finite() && ppi > mono_above_ppi;
        let (nw, nh) = if resize {
            let k = mono_target_ppi / ppi;
            (
                ((f64::from(total_w) * k).round() as u32).max(1),
                ((f64::from(total_h) * k).round() as u32).max(1),
            )
        } else {
            (total_w, total_h)
        };
        let px = if (nw, nh) != (total_w, total_h) {
            resample_8bit(&stitched, 1, total_w, total_h, nw, nh)?
        } else {
            stitched
        };
        let stream = encode_1bit_lossless(&first_stream.dict, &px, (nw, nh))?;
        (stream, nw, nh, resize)
    } else {
        // Try native same-CS decoding across ALL strips first (preserves original /ColorSpace).
        let allow_cmyk_native = matches!(
            settings.color.compression,
            ImageCompression::Flate | ImageCompression::Retain
        );
        let all_same_native_cs = first
            .cs
            .filter(|k| {
                matches!(
                    k,
                    ColorSpaceKind::Gray | ColorSpaceKind::Rgb | ColorSpaceKind::Cmyk
                )
            })
            .is_some_and(|first_cs| {
                run.iter().all(|s| {
                    s.cs == Some(first_cs)
                        && match document.objects.get(&s.img_id) {
                            Some(Object::Stream(st)) => {
                                same_resolved_cs(document, &first_stream.dict, &st.dict)
                            }
                            _ => false,
                        }
                })
            });

        let native_attempt = if all_same_native_cs {
            let cs_kind = first.cs?;
            let mut bufs = Vec::with_capacity(run.len());
            let mut ok = true;
            for s in run {
                let Some(Object::Stream(st)) = document.objects.get(&s.img_id) else {
                    ok = false;
                    break;
                };
                if let Some(px) = try_decode_native(
                    document,
                    st,
                    &s.layers,
                    cs_kind,
                    s.w,
                    s.h,
                    allow_cmyk_native,
                ) {
                    bufs.push((px, s.w, s.h));
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                let n = match cs_kind {
                    ColorSpaceKind::Gray => 1,
                    ColorSpaceKind::Rgb => 3,
                    ColorSpaceKind::Cmyk => 4,
                    _ => unreachable!(),
                };
                Some((bufs, n, None))
            } else {
                None
            }
        } else {
            None
        };

        let (strip_bufs, n, override_cs) = match native_attempt {
            Some(native) => native,
            None => {
                // Fall back to decoding ALL strips in the run via PDFium so there is zero color seam.
                if page_has_default_cs {
                    return None;
                }
                let collapse_gray = run
                    .iter()
                    .all(|s| matches!(s.cs, Some(ColorSpaceKind::Gray) | None));
                let mut bufs = Vec::with_capacity(run.len());
                let mut expected_gray: Option<bool> = None;
                for s in run {
                    let Object::Stream(st) = document.objects.get(&s.img_id)? else {
                        return None;
                    };
                    if s.layers.iter().all(|(f, _)| f.is_generic()) {
                        let cs_kind = s.cs?;
                        verify_generic_stream_bytes(st, &s.layers, cs_kind, s.w, s.h)?;
                    }
                    let (decoded, dw, dh) = pdfium_decode::decode_image_via_pdfium(
                        bindings,
                        document,
                        s.img_id,
                        collapse_gray,
                    )?;
                    if (dw, dh) != (s.w, s.h) {
                        return None;
                    }
                    match decoded {
                        DecodedPixels::Gray(px) => {
                            if expected_gray == Some(false) {
                                return None;
                            }
                            expected_gray = Some(true);
                            bufs.push((px, s.w, s.h));
                        }
                        DecodedPixels::Rgb(px) => {
                            if expected_gray == Some(true) {
                                return None;
                            }
                            expected_gray = Some(false);
                            bufs.push((px, s.w, s.h));
                        }
                    }
                }
                if expected_gray == Some(true) {
                    (bufs, 1usize, Some(&b"DeviceGray"[..]))
                } else {
                    (bufs, 3usize, Some(&b"DeviceRGB"[..]))
                }
            }
        };

        let refs: Vec<(&[u8], u32, u32)> = strip_bufs
            .iter()
            .map(|(buf, w, h)| (buf.as_slice(), *w, *h))
            .collect();
        let stitched = stitch_pixels(&refs, n, orientation, total_w, total_h)?;

        let image_settings = if n == 1 {
            &settings.gray
        } else {
            &settings.color
        };
        let resize = image_settings.downsample && ppi.is_finite() && ppi > image_settings.above_ppi;
        let (nw, nh) = if resize {
            let k = image_settings.target_ppi / ppi;
            (
                ((f64::from(total_w) * k).round() as u32).max(1),
                ((f64::from(total_h) * k).round() as u32).max(1),
            )
        } else {
            (total_w, total_h)
        };
        let px = if (nw, nh) != (total_w, total_h) {
            resample_8bit(&stitched, n, total_w, total_h, nw, nh)?
        } else {
            stitched
        };

        // In lossless mode (`!downsample && Retain`), never lossily re-encode strips into JPEG;
        // use lossless Flate so JPEG strips won't bloat (caught by `bytes_after < bytes_before`).
        let was_all_dct = run.iter().all(|s| s.was_dct);
        let eff_compression = match image_settings.compression {
            ImageCompression::Retain if !resize => ImageCompression::Flate,
            other => other,
        };
        let stream = encode_8bit_stream(
            &first_stream.dict,
            &px,
            n,
            (nw, nh),
            eff_compression,
            was_all_dct,
            override_cs,
        )?;
        let encoded_jpeg = name(&stream.dict, b"Filter") == Some(b"DCTDecode");
        let lossy = resize || encoded_jpeg || override_cs.is_some();
        (stream, nw, nh, lossy)
    };

    // Encode stitched (and resampled, if needed) /SMask in lockstep.
    let merged_smask = if let Some(smask_px) = stitched_smask {
        let first_mid = first.smask_id?;
        let Object::Stream(first_mask_stream) = document.objects.get(&first_mid)? else {
            return None;
        };
        let final_smask_px = if (nw, nh) != (total_w, total_h) {
            resample_8bit(&smask_px, 1, total_w, total_h, nw, nh)?
        } else {
            smask_px
        };
        Some(encode_8bit_stream(
            &first_mask_stream.dict,
            &final_smask_px,
            1,
            (nw, nh),
            ImageCompression::Flate,
            false,
            None,
        )?)
    } else {
        None
    };

    let bytes_after =
        merged_stream.content.len() + merged_smask.as_ref().map_or(0, |m| m.content.len());
    if bytes_after >= bytes_before {
        return None;
    }

    Some(MergedRun {
        op_start: first.op_start,
        op_end: last.op_end,
        first_name: first.xobj_name.clone(),
        first_id: first.img_id,
        first_smask_id: first.smask_id,
        removed_names: run[1..].iter().map(|s| s.xobj_name.clone()).collect(),
        merged_cm,
        merged_stream,
        merged_smask,
        strip_count: run.len(),
        lossy,
        resized: (nw, nh) != (total_w, total_h),
        bytes_before,
        bytes_after,
    })
}

fn process_adjacent_group(
    bindings: &dyn PdfiumLibraryBindings,
    document: &Document,
    group: &[StripCandidate],
    unit: f64,
    page_has_default_cs: bool,
    settings: &OptimizeSettings,
    accepted: &mut Vec<MergedRun>,
) {
    let mut i = 0;
    while i + 1 < group.len() {
        let first = &group[i];
        let second = &group[i + 1];
        if !attributes_compatible(first, second) {
            i += 1;
            continue;
        }
        let Some(orientation) = detect_pair_orientation(first, second, unit) else {
            i += 1;
            continue;
        };
        let mut end = i + 2;
        while end < group.len()
            && extends_run(first, &group[end - 1], &group[end], orientation, unit)
        {
            end += 1;
        }
        if let Some(merged) = merge_run(
            bindings,
            document,
            &group[i..end],
            orientation,
            unit,
            page_has_default_cs,
            settings,
        ) {
            accepted.push(merged);
            i = end;
        } else {
            i += 1;
        }
    }
}

fn pdf_num(v: f64) -> Object {
    if v.fract() == 0.0 && v.abs() < 1e12 {
        Object::Integer(v as i64)
    } else {
        Object::Real(v as f32)
    }
}

/// Returns `true` if `xobjects` (or any nested Form XObject reachable from it) contains a
/// Form XObject without its own `/Resources` dictionary (which inherits the page's `/Resources`
/// per ISO 32000-1 and could draw strips that are about to be overwritten/removed).
fn has_inherited_resource_form(document: &Document, xobjects: &Dictionary, depth: usize) -> bool {
    if depth >= 8 {
        return true;
    }
    for (_, val) in xobjects.iter() {
        let Some(Object::Stream(st)) = filters::resolve_strict(document, val) else {
            continue;
        };
        if name(&st.dict, b"Subtype") == Some(b"Form") {
            match st.dict.get(b"Resources") {
                Err(_) => return true,
                Ok(res_obj) => {
                    let Some(res_dict) = super::walk::dict_of(document, res_obj) else {
                        return true;
                    };
                    if let Ok(sub_xobj) = res_dict.get(b"XObject") {
                        if let Some(sub_dict) = super::walk::dict_of(document, sub_xobj) {
                            if has_inherited_resource_form(document, sub_dict, depth + 1) {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

/// Advances `ctm_stack` across `q`/`Q`/`cm` operators of a skipped content stream so subsequent
/// streams in a multi-stream `/Contents` array see the exact accumulated CTM.
fn advance_ctm_stack(ctm_stack: &mut Vec<Matrix>, ops: &[Operation]) {
    for op in ops {
        let outer = *ctm_stack.last().unwrap_or(&Matrix::IDENTITY);
        match op.operator.as_str() {
            "q" => ctm_stack.push(outer),
            "Q" if ctm_stack.len() > 1 => {
                ctm_stack.pop();
            }
            "cm" => {
                if let Some(m) = Matrix::from_operands(&op.operands) {
                    if let Some(top) = ctm_stack.last_mut() {
                        *top = m.then(&outer);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Detects and merges contiguous horizontal/vertical image strips on every page before
/// `images::run`.
pub(super) fn run(
    bindings: &dyn PdfiumLibraryBindings,
    document: &mut Document,
    pages: &[ObjectId],
    settings: &OptimizeSettings,
    report: &mut OptimizeReport,
) -> StripMergeOutcome {
    let mut skip_ids = HashSet::new();
    let mut page_deltas = vec![PageMergeDelta::default(); pages.len()];
    let graph_refs = reachable_ref_counts(document);

    for (page_idx, &page_id) in pages.iter().enumerate() {
        let Some((xobj_place, xobjects_dict)) = own_xobjects(document, page_id, &graph_refs) else {
            continue;
        };
        if has_inherited_resource_form(document, &xobjects_dict, 0) {
            continue;
        }
        let page_has_default_cs = held_page_resources(document, page_id)
            .is_some_and(|(res, _)| resources_has_default_cs(document, &res));
        let unit = user_unit(document, page_id);
        let content_ids = document.get_page_contents(page_id);
        if content_ids.is_empty() {
            continue;
        }

        // Decode & strictly parse every content stream of this page so we have exact page-wide
        // `/Name Do` draw counts. Skip page if any content stream cannot be decoded/parsed.
        let mut decoded_streams: Vec<(ObjectId, Content, bool)> =
            Vec::with_capacity(content_ids.len());
        let mut budget = PAGE_DECODE_BUDGET;
        let mut page_parse_ok = true;
        let mut page_draw_counts: HashMap<Vec<u8>, usize> = HashMap::new();

        for &cid in &content_ids {
            let Some(Object::Stream(stream)) = document.objects.get(&cid) else {
                page_parse_ok = false;
                break;
            };
            let Ok(bytes) = filters::decompress_stream_strict(document, stream, budget) else {
                page_parse_ok = false;
                break;
            };
            budget = budget.saturating_sub(bytes.len());
            let Ok(parsed) = Content::decode_strict(&bytes) else {
                page_parse_ok = false;
                break;
            };
            for op in &parsed.operations {
                if op.operator == "Do" {
                    if let Some(Object::Name(n)) = op.operands.first() {
                        *page_draw_counts.entry(n.clone()).or_default() += 1;
                    }
                }
            }
            let was_flate = filters::resolve_filters_and_parms(document, &stream.dict)
                .is_some_and(|l| l.len() == 1 && l[0].0 == CanonicalFilter::FlateDecode);
            decoded_streams.push((cid, parsed, was_flate));
        }
        if !page_parse_ok {
            continue;
        }

        // Maintain one CTM stack across all logically concatenated `/Contents` streams of the page.
        let mut ctm_stack = vec![Matrix::IDENTITY];
        for (cid, parsed, was_flate) in decoded_streams {
            // Never rewrite a shared content stream or one containing inline images (BI/ID/EI),
            // but still advance the CTM stack across its `q`/`Q`/`cm` ops for subsequent streams.
            if graph_refs.get(&cid).copied().unwrap_or(0) != 1
                || parsed
                    .operations
                    .iter()
                    .any(|op| matches!(op.operator.as_str(), "BI" | "ID" | "EI"))
            {
                advance_ctm_stack(&mut ctm_stack, &parsed.operations);
                continue;
            }

            let ops = &parsed.operations;
            let mut current_group: Vec<StripCandidate> = Vec::new();
            let mut accepted: Vec<MergedRun> = Vec::new();
            let mut idx = 0usize;

            while idx < ops.len() {
                let outer = *ctm_stack.last().unwrap_or(&Matrix::IDENTITY);
                if let Some((block_len, local_cm, xobj_name)) = match_strip_block(&ops[idx..]) {
                    if let Some(cand) = validate_strip_candidate(
                        document,
                        &xobjects_dict,
                        &graph_refs,
                        &page_draw_counts,
                        StripBlock {
                            op_start: idx,
                            op_end: idx + block_len,
                            local: local_cm,
                            outer,
                            xobj_name,
                        },
                    ) {
                        current_group.push(cand);
                    } else if current_group.len() >= 2 {
                        process_adjacent_group(
                            bindings,
                            document,
                            &current_group,
                            unit,
                            page_has_default_cs,
                            settings,
                            &mut accepted,
                        );
                        current_group.clear();
                    } else {
                        current_group.clear();
                    }
                    idx += block_len;
                    continue;
                }

                // Any non-strip operator breaks the contiguous run.
                if current_group.len() >= 2 {
                    process_adjacent_group(
                        bindings,
                        document,
                        &current_group,
                        unit,
                        page_has_default_cs,
                        settings,
                        &mut accepted,
                    );
                }
                current_group.clear();

                let op = &ops[idx];
                match op.operator.as_str() {
                    "q" => ctm_stack.push(outer),
                    "Q" if ctm_stack.len() > 1 => {
                        ctm_stack.pop();
                    }
                    "cm" => {
                        if let Some(m) = Matrix::from_operands(&op.operands) {
                            if let Some(top) = ctm_stack.last_mut() {
                                *top = m.then(&outer);
                            }
                        }
                    }
                    _ => {}
                }
                idx += 1;
            }

            if current_group.len() >= 2 {
                process_adjacent_group(
                    bindings,
                    document,
                    &current_group,
                    unit,
                    page_has_default_cs,
                    settings,
                    &mut accepted,
                );
            }

            if accepted.is_empty() {
                continue;
            }

            // Rebuild operations with merged runs replaced by a single `q <merged_cm> cm /FirstName Do Q`.
            let mut new_ops = Vec::with_capacity(ops.len());
            let mut cursor = 0usize;
            for merged in &accepted {
                new_ops.extend_from_slice(&ops[cursor..merged.op_start]);
                new_ops.push(Operation::new("q", vec![]));
                new_ops.push(Operation::new(
                    "cm",
                    merged.merged_cm.into_iter().map(pdf_num).collect(),
                ));
                new_ops.push(Operation::new(
                    "Do",
                    vec![Object::Name(merged.first_name.clone())],
                ));
                new_ops.push(Operation::new("Q", vec![]));
                cursor = merged.op_end;
            }
            new_ops.extend_from_slice(&ops[cursor..]);

            let Ok(encoded_content) = Content {
                operations: new_ops,
            }
            .encode() else {
                continue;
            };

            // Commit content stream, merged image/SMask streams, and XObject dictionary updates.
            if let Some(Object::Stream(content_stream)) = document.objects.get_mut(&cid) {
                let packed = miniz_oxide::deflate::compress_to_vec_zlib(&encoded_content, 9);
                if was_flate || packed.len() + 19 < encoded_content.len() {
                    content_stream.dict.remove(b"DecodeParms");
                    content_stream
                        .dict
                        .set("Filter", Object::Name(b"FlateDecode".to_vec()));
                    content_stream.set_content(packed);
                } else {
                    content_stream.dict.remove(b"Filter");
                    content_stream.dict.remove(b"DecodeParms");
                    content_stream.set_content(encoded_content);
                }
            }

            for merged in accepted {
                let k = merged.strip_count;
                let mut stream = merged.merged_stream;
                if let (Some(smask_id), Some(smask_stream)) =
                    (merged.first_smask_id, merged.merged_smask)
                {
                    document
                        .objects
                        .insert(smask_id, Object::Stream(smask_stream));
                    stream.dict.set("SMask", smask_id);
                }
                document
                    .objects
                    .insert(merged.first_id, Object::Stream(stream));
                if let Some(xobj_mut) = xobjects_dict_mut(document, xobj_place) {
                    for rm_name in &merged.removed_names {
                        xobj_mut.remove(rm_name);
                    }
                }
                skip_ids.insert(merged.first_id);
                report.images += 1;
                report.image_strips_merged += k;
                report.image_bytes_before += merged.bytes_before as u64;
                report.image_bytes_after += merged.bytes_after as u64;
                if merged.resized {
                    report.images_resampled += 1;
                } else {
                    report.images_recompressed += 1;
                }
                page_deltas[page_idx].object_delta += (k - 1) as i32;
                if merged.lossy {
                    page_deltas[page_idx].lossy = true;
                }
            }
        }
    }

    StripMergeOutcome {
        skip_ids,
        page_deltas,
    }
}
