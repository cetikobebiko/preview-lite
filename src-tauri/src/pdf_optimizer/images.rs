// Copyright (c) 2026 ArtCraft Team and the PdfCraft contributors.
// Licensed under the MIT License; see src-tauri/licenses/pdfcraft.txt.
//
// Ported from PdfCraft 0.16.1, crates/optimize/src/images.rs (MIT OR Apache-2.0, used under MIT).
// Extended with strict indirect Filter/DecodeParms & LZW decoding, 4-channel CMYK Flate
// preservation, and canonical PDFium scratch-PDF decoding for JPX, CCITT/JBIG2/1-bit
// monochrome, /ColorTransform 0 & RGB-named JPEGs, /Lab, /Indexed, and CMYK JPEG -> sRGB.

//! Image resampling and recompression.

use super::ccitt;
use super::filters::{self, CanonicalFilter};
use super::pdfium_decode::{self, DecodedPixels};
use super::walk::{effective_resolutions, int, number, resolve, used_elsewhere};
use super::{ImageCompression, ImageSettings, OptimizeReport, OptimizeSettings, MAX_PPI};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};
use pdfium_render::prelude::PdfiumLibraryBindings;
use std::collections::HashSet;

/// Images with more pixels than this are left alone (memory).
pub(crate) const MAX_PIXELS: u64 = 64_000_000;
/// Largest JPEG decoded out of the generic filters around it.
const MAX_JPEG_BYTES: usize = 256 * 1024 * 1024;
/// Markers and fill bytes read before the first scan of a JPEG, at most.
const MAX_HEADER_STEPS: usize = 4096;
/// Images smaller than this aren't recompressed without resampling: icons and rules don't gain,
/// and JPEG would blur them.
const MIN_RECOMPRESS_PIXELS: u64 = 64 * 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColorSpaceKind {
    Gray,
    Rgb,
    Cmyk,
    Lab,
    Indexed,
}

/// Validates that the base color space of an `/Indexed` array is not an unresolved resource name.
fn is_valid_indexed_base_cs(document: &Document, object: &Object, depth: usize) -> bool {
    if depth >= 4 {
        return false;
    }
    let Some(resolved) = filters::resolve_strict(document, object) else {
        return false;
    };
    match resolved {
        Object::Name(n) => matches!(
            n.as_slice(),
            b"DeviceGray" | b"G" | b"DeviceRGB" | b"RGB" | b"DeviceCMYK" | b"CMYK"
        ),
        Object::Array(values) => {
            let Some(Object::Name(family)) = values
                .first()
                .and_then(|v| filters::resolve_strict(document, v))
            else {
                return false;
            };
            match family.as_slice() {
                b"CalGray" | b"CalRGB" | b"Lab" => true,
                b"ICCBased" => matches!(
                    values
                        .get(1)
                        .and_then(|v| filters::resolve_strict(document, v)),
                    Some(Object::Stream(icc)) if matches!(int(&icc.dict, b"N"), Some(1 | 3 | 4))
                ),
                b"Separation" => {
                    values.len() == 4 && is_valid_indexed_base_cs(document, &values[2], depth + 1)
                }
                b"DeviceN" => {
                    values.len() >= 4 && is_valid_indexed_base_cs(document, &values[2], depth + 1)
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// Classifies an image's `/ColorSpace`.
///
/// - Returns `Some(Some(kind))` for supported device/Cal/ICC/Lab/Indexed color spaces.
/// - Returns `Some(None)` ONLY when `/ColorSpace` is absent AND the image is `JPXDecode`
///   (allowed by ISO 32000-1 §8.9.5).
/// - Returns `None` for unresolved named resource color spaces (e.g. `/CS1`), dangling
///   references, `/Indexed` with an unresolved base space, or unsupported spaces.
pub(crate) fn classify_color_space(
    document: &Document,
    dict: &Dictionary,
    is_jpx: bool,
) -> Option<Option<ColorSpaceKind>> {
    let Ok(cs_obj) = dict.get(b"ColorSpace") else {
        return is_jpx.then_some(None);
    };
    let resolved = filters::resolve_strict(document, cs_obj)?;
    let kind = match resolved {
        Object::Name(n) => match n.as_slice() {
            b"DeviceGray" | b"G" => ColorSpaceKind::Gray,
            b"DeviceRGB" | b"RGB" => ColorSpaceKind::Rgb,
            b"DeviceCMYK" | b"CMYK" => ColorSpaceKind::Cmyk,
            _ => return None,
        },
        Object::Array(values) => {
            let Object::Name(family) = filters::resolve_strict(document, values.first()?)? else {
                return None;
            };
            match family.as_slice() {
                b"CalGray" => ColorSpaceKind::Gray,
                b"CalRGB" => ColorSpaceKind::Rgb,
                b"ICCBased" => match filters::resolve_strict(document, values.get(1)?)? {
                    Object::Stream(icc) => match int(&icc.dict, b"N")? {
                        1 => ColorSpaceKind::Gray,
                        3 => ColorSpaceKind::Rgb,
                        4 => ColorSpaceKind::Cmyk,
                        _ => return None,
                    },
                    _ => return None,
                },
                b"Lab" => ColorSpaceKind::Lab,
                b"Indexed" => {
                    if values.len() != 4 {
                        return None;
                    }
                    if !is_valid_indexed_base_cs(document, &values[1], 0) {
                        return None;
                    }
                    let Object::Integer(hival) = filters::resolve_strict(document, &values[2])?
                    else {
                        return None;
                    };
                    if !(0..=255).contains(hival) {
                        return None;
                    }
                    match filters::resolve_strict(document, &values[3])? {
                        Object::String(..) | Object::Stream(_) => ColorSpaceKind::Indexed,
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(Some(kind))
}

/// Hard fail-closed skip conditions: `/ImageMask true`, `/Mask` present, or `/SMaskInData != 0`.
pub(crate) fn is_hard_skip_image(document: &Document, dict: &Dictionary) -> bool {
    if let Ok(im) = dict.get(b"ImageMask") {
        match filters::resolve_strict(document, im) {
            Some(Object::Boolean(true)) | None => return true,
            Some(Object::Boolean(false)) => {}
            Some(_) => return true,
        }
    }
    if dict.has(b"Mask") {
        return true;
    }
    if let Ok(smid) = dict.get(b"SMaskInData") {
        match filters::resolve_strict(document, smid) {
            Some(Object::Integer(0)) => {}
            _ => return true,
        }
    }
    false
}

/// Returns `true` if the image is a 1-bit monochrome image (CCITT, JBIG2, or 1-bit Gray
/// generic-filter stream). `/Indexed` 1-bit images are NOT monochrome (their palette may be
/// colored) and go through the color PDFium path instead.
pub(crate) fn is_1bit_monochrome(
    dict: &Dictionary,
    cs: Option<ColorSpaceKind>,
    layers: &[(CanonicalFilter, Option<Dictionary>)],
) -> bool {
    if !matches!(cs, Some(ColorSpaceKind::Gray)) {
        return false;
    }
    let last_filter = layers.last().map(|(f, _)| *f);
    let bpc = int(dict, b"BitsPerComponent");
    match last_filter {
        Some(CanonicalFilter::CcittFaxDecode | CanonicalFilter::Jbig2Decode) => {
            matches!(bpc, Some(1) | None)
        }
        _ if layers.iter().all(|(f, _)| f.is_generic()) => bpc == Some(1),
        _ => false,
    }
}

/// Derived 2× monochrome PPI thresholds matching Acrobat defaults with zero IPC schema changes.
pub(crate) fn mono_thresholds(gray: &ImageSettings) -> (f64, f64) {
    (
        (gray.target_ppi * 2.0).min(MAX_PPI),
        (gray.above_ppi * 2.0).min(MAX_PPI),
    )
}

/// What a JPEG's header says before its first scan.
pub(super) struct JpegHeader {
    /// The transform flag of its last Adobe APP14 segment.
    adobe: Option<u8>,
    /// Component identifiers of its frame.
    components: Vec<u8>,
    width: usize,
    height: usize,
}

/// Reads a JPEG's segments up to the first scan. `None` if they can't be read.
pub(super) fn jpeg_header(data: &[u8]) -> Option<JpegHeader> {
    if data.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut header = JpegHeader {
        adobe: None,
        components: Vec::new(),
        width: 0,
        height: 0,
    };
    let mut i = 2usize;
    for _ in 0..MAX_HEADER_STEPS {
        if *data.get(i)? != 0xFF {
            return None;
        }
        let marker = *data.get(i.checked_add(1)?)?;
        match marker {
            0xFF => i = i.checked_add(1)?,
            0xDA | 0xD9 => return (!header.components.is_empty()).then_some(header),
            0x01 | 0xD0..=0xD8 => i = i.checked_add(2)?,
            _ => {
                let len = usize::from(u16::from_be_bytes([
                    *data.get(i.checked_add(2)?)?,
                    *data.get(i.checked_add(3)?)?,
                ]));
                let end = i.checked_add(2)?.checked_add(len)?;
                let segment = data.get(i.checked_add(4)?..end)?;
                match marker {
                    0xEE => {
                        if let Some(rest) = segment.strip_prefix(b"Adobe") {
                            header.adobe = Some(*rest.get(6)?);
                        }
                    }
                    // Start of frame, every kind but the DHT/JPG/DAC markers in that range.
                    0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                        header.height =
                            usize::from(u16::from_be_bytes([*segment.get(1)?, *segment.get(2)?]));
                        header.width =
                            usize::from(u16::from_be_bytes([*segment.get(3)?, *segment.get(4)?]));
                        let count = usize::from(*segment.get(5)?);
                        header.components = (0..count)
                            .map(|k| segment.get(6 + 3 * k).copied())
                            .collect::<Option<_>>()?;
                    }
                    _ => {}
                }
                i = end;
            }
        }
    }
    None
}

/// Checks whether a JPEG decoded by the `image` crate matches PDFium / ISO 32000-2 §7.4.8
/// using an already-materialized `DecodeParms` dictionary for the `DCTDecode` layer.
pub(crate) fn jpeg_reads_alike_with_parms(
    dct_parms: Option<&Dictionary>,
    n: usize,
    header: &JpegHeader,
) -> bool {
    if header.components.len() != n {
        return false;
    }
    if n == 1 {
        return true;
    }
    if n != 3 {
        return false;
    }
    let entry = match dct_parms.and_then(|d| d.get(b"ColorTransform").ok()) {
        None => None,
        Some(Object::Integer(v)) => Some(*v),
        Some(_) => return false,
    };
    let ycc = match header.adobe {
        Some(1) => entry.is_none() || entry == Some(1),
        Some(_) => false,
        None => entry.is_none() || entry == Some(1),
    };
    ycc && header.components.as_slice() != b"RGB"
}

/// Convenience helper for direct-dict unit tests.
#[cfg(test)]
pub(super) fn jpeg_reads_alike(stream: &Stream, n: usize, header: &JpegHeader) -> bool {
    let empty = Document::new();
    let Some(layers) = filters::resolve_filters_and_parms(&empty, &stream.dict) else {
        return false;
    };
    let Some((CanonicalFilter::DctDecode, dct_parms)) = layers.last() else {
        return false;
    };
    jpeg_reads_alike_with_parms(dct_parms.as_ref(), n, header)
}

fn jpeg_samples(data: &[u8], w: u32, h: u32, n: usize) -> Option<Vec<u8>> {
    use image::ImageDecoder;
    let decoder = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(data)).ok()?;
    if decoder.dimensions() != (w, h) {
        return None;
    }
    let expected = match n {
        1 => image::ColorType::L8,
        _ => image::ColorType::Rgb8,
    };
    if decoder.color_type() != expected {
        return None;
    }
    let mut out = vec![0; usize::try_from(decoder.total_bytes()).ok()?];
    decoder.read_image(&mut out).ok()?;
    Some(out)
}

/// How far an image of `bytes` samples in `rows` rows is decoded: more can only be a
/// decompression bomb, and the image is left alone.
fn allowance(bytes: usize, rows: u32) -> Option<usize> {
    bytes
        .checked_add(usize::try_from(rows).ok()?)?
        .checked_mul(3)?
        .checked_add(4096)
}

/// Whether `decode` is the default decode array for `n` components (`[0 1]` each).
pub(crate) fn is_identity_decode(document: &Document, decode: &Object, n: usize) -> bool {
    let Object::Array(values) = resolve(document, decode) else {
        return false;
    };
    values.len() == 2 * n
        && values.chunks(2).all(|pair| {
            number(resolve(document, &pair[0])) == Some(0.0)
                && number(resolve(document, &pair[1])) == Some(1.0)
        })
}

/// Checks whether a generic-filter-only image stream decompresses strictly and contains at least
/// the expected packed sample bytes (preventing silent zero-padding of truncated streams).
pub(crate) fn verify_generic_stream_bytes(
    stream: &Stream,
    layers: &[(CanonicalFilter, Option<Dictionary>)],
    cs: ColorSpaceKind,
    w: u32,
    h: u32,
) -> Option<Vec<u8>> {
    if !layers.iter().all(|(f, _)| f.is_generic()) {
        return None;
    }
    let bpc = usize::try_from(int(&stream.dict, b"BitsPerComponent")?).ok()?;
    if !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
        return None;
    }
    let n_raw: usize = match cs {
        ColorSpaceKind::Gray | ColorSpaceKind::Indexed => 1,
        ColorSpaceKind::Rgb | ColorSpaceKind::Lab => 3,
        ColorSpaceKind::Cmyk => 4,
    };
    let w_usize = usize::try_from(w).ok()?;
    let h_usize = usize::try_from(h).ok()?;
    let row_bits = w_usize.checked_mul(n_raw)?.checked_mul(bpc)?;
    let row_bytes = row_bits.div_ceil(8);
    let expected = row_bytes.checked_mul(h_usize)?;
    let decoded =
        filters::decompress_layers_strict(&stream.content, layers, allowance(expected, h)?).ok()?;
    if decoded.len() < expected {
        return None;
    }
    Some(decoded)
}

/// Attempts the direct fast path for 8-bit Gray (1 ch), RGB (3 ch), or CMYK (4 ch, generic only)
/// with identity/absent `/Decode` and either generic filters or standard YCbCr/Gray JPEG.
pub(crate) fn try_decode_native(
    document: &Document,
    stream: &Stream,
    layers: &[(CanonicalFilter, Option<Dictionary>)],
    cs: ColorSpaceKind,
    w: u32,
    h: u32,
    allow_cmyk_native: bool,
) -> Option<Vec<u8>> {
    let n = match cs {
        ColorSpaceKind::Gray => 1,
        ColorSpaceKind::Rgb => 3,
        ColorSpaceKind::Cmyk if allow_cmyk_native => 4,
        _ => return None,
    };
    if int(&stream.dict, b"BitsPerComponent") != Some(8) {
        return None;
    }
    if stream
        .dict
        .get(b"Decode")
        .is_ok_and(|decode| !is_identity_decode(document, decode, n))
    {
        return None;
    }
    let expected = usize::try_from(w)
        .ok()?
        .checked_mul(usize::try_from(h).ok()?)?
        .checked_mul(n)?;

    if layers.iter().all(|(f, _)| f.is_generic()) {
        let samples =
            filters::decompress_layers_strict(&stream.content, layers, allowance(expected, h)?)
                .ok()?;
        return Some(samples.get(..expected)?.to_vec());
    }

    if n != 4 {
        if let Some(((CanonicalFilter::DctDecode, dct_parms), outer)) = layers.split_last() {
            if outer.iter().all(|(f, _)| f.is_generic()) {
                let jpeg_bytes = if outer.is_empty() {
                    std::borrow::Cow::Borrowed(stream.content.as_slice())
                } else {
                    std::borrow::Cow::Owned(
                        filters::decompress_layers_strict(&stream.content, outer, MAX_JPEG_BYTES)
                            .ok()?,
                    )
                };
                let header = jpeg_header(&jpeg_bytes)?;
                if (header.width, header.height) != (w as usize, h as usize)
                    || !jpeg_reads_alike_with_parms(dct_parms.as_ref(), n, &header)
                {
                    return None;
                }
                let samples = jpeg_samples(&jpeg_bytes, w, h, n)?;
                return (samples.len() == expected).then_some(samples);
            }
        }
    }
    None
}

/// Decodes an 8-bit grayscale `/SMask` stream using strict indirect Filter/DecodeParms resolution.
pub(crate) fn decode_smask_samples(
    document: &Document,
    mask: &Stream,
    mw: u32,
    mh: u32,
) -> Option<Vec<u8>> {
    let layers = filters::resolve_filters_and_parms(document, &mask.dict)?;
    try_decode_native(document, mask, &layers, ColorSpaceKind::Gray, mw, mh, false)
}

/// Resamples 8-bit samples with `n` channels (1 = Gray, 3 = RGB, 4 = CMYK) using Catmull-Rom.
pub(crate) fn resample_8bit(
    px: &[u8],
    n: usize,
    w: u32,
    h: u32,
    nw: u32,
    nh: u32,
) -> Option<Vec<u8>> {
    use image::imageops::{resize, FilterType};
    match n {
        1 => Some(
            resize(
                &image::GrayImage::from_raw(w, h, px.to_vec())?,
                nw,
                nh,
                FilterType::CatmullRom,
            )
            .into_raw(),
        ),
        3 => Some(
            resize(
                &image::RgbImage::from_raw(w, h, px.to_vec())?,
                nw,
                nh,
                FilterType::CatmullRom,
            )
            .into_raw(),
        ),
        4 => {
            let npix = usize::try_from(w)
                .ok()?
                .checked_mul(usize::try_from(h).ok()?)?;
            if px.len() != npix.checked_mul(4)? {
                return None;
            }
            let new_npix = usize::try_from(nw)
                .ok()?
                .checked_mul(usize::try_from(nh).ok()?)?;
            let mut planes: [Vec<u8>; 4] = [
                Vec::with_capacity(npix),
                Vec::with_capacity(npix),
                Vec::with_capacity(npix),
                Vec::with_capacity(npix),
            ];
            for chunk in px.as_chunks::<4>().0 {
                planes[0].push(chunk[0]);
                planes[1].push(chunk[1]);
                planes[2].push(chunk[2]);
                planes[3].push(chunk[3]);
            }
            let mut resized: [Vec<u8>; 4] = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
            for ch in 0..4 {
                let img = image::GrayImage::from_raw(w, h, std::mem::take(&mut planes[ch]))?;
                resized[ch] = resize(&img, nw, nh, FilterType::CatmullRom).into_raw();
            }
            let [c, m, y, k] = resized;
            let mut out = Vec::with_capacity(new_npix.checked_mul(4)?);
            for (((&cv, &mv), &yv), &kv) in c.iter().zip(&m).zip(&y).zip(&k) {
                out.extend_from_slice(&[cv, mv, yv, kv]);
            }
            Some(out)
        }
        _ => None,
    }
}

fn jpeg(px: &[u8], n: usize, w: u32, h: u32, quality: u8) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder =
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
    let colour = if n == 1 {
        image::ExtendedColorType::L8
    } else {
        image::ExtendedColorType::Rgb8
    };
    encoder.encode(px, w, h, colour).ok()?;
    Some(out)
}

/// Encodes 8-bit samples into a replacement PDF Image XObject stream.
///
/// If `override_cs` is `Some(name)` (e.g. `b"DeviceRGB"` after PDFium color conversion),
/// `/ColorSpace` is set to that name; otherwise the original `/ColorSpace` is preserved intact.
pub(crate) fn encode_8bit_stream(
    old: &Dictionary,
    px: &[u8],
    n: usize,
    (w, h): (u32, u32),
    compression: ImageCompression,
    was_dct: bool,
    override_cs: Option<&[u8]>,
) -> Option<Stream> {
    let mut dict = old.clone();
    for key in [&b"Filter"[..], b"DecodeParms", b"Decode", b"Length", b"DL"] {
        dict.remove(key);
    }
    dict.set("Width", i64::from(w));
    dict.set("Height", i64::from(h));
    dict.set("BitsPerComponent", 8);
    if let Some(cs_name) = override_cs {
        dict.set("ColorSpace", Object::Name(cs_name.to_vec()));
    }
    let quality = if n == 4 {
        // 4-channel CMYK native preservation is strictly lossless Flate.
        None
    } else {
        match compression {
            ImageCompression::Jpeg { quality } => Some(quality),
            ImageCompression::Flate => None,
            ImageCompression::Retain => was_dct.then_some(80),
        }
    };
    let content = match quality {
        Some(quality) => {
            dict.set("Filter", Object::Name(b"DCTDecode".to_vec()));
            jpeg(px, n, w, h, quality)?
        }
        None => {
            dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
            miniz_oxide::deflate::compress_to_vec_zlib(px, 9)
        }
    };
    Some(Stream::new(dict, content))
}

/// Encodes 8-bit grayscale (`< 128` = black, `>= 128` = white) strictly as 1-bit lossless:
/// picks the smaller of ITU-T T.6 CCITT Group 4 and 1-bit packed `FlateDecode` (level 9).
pub(crate) fn encode_1bit_lossless(
    old: &Dictionary,
    gray: &[u8],
    (w, h): (u32, u32),
) -> Option<Stream> {
    let w_usize = usize::try_from(w).ok()?;
    let h_usize = usize::try_from(h).ok()?;
    let g4 = ccitt::encode_g4(gray, w_usize, h_usize)?;
    let packed_rows = ccitt::pack_1bit_rows(gray, w_usize, h_usize)?;
    let flate = miniz_oxide::deflate::compress_to_vec_zlib(&packed_rows, 9);

    let mut dict = old.clone();
    for key in [&b"Filter"[..], b"DecodeParms", b"Decode", b"Length", b"DL"] {
        dict.remove(key);
    }
    dict.set("Width", i64::from(w));
    dict.set("Height", i64::from(h));
    dict.set("BitsPerComponent", 1);
    dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));

    if g4.len() <= flate.len() {
        dict.set("Filter", Object::Name(b"CCITTFaxDecode".to_vec()));
        dict.set(
            "DecodeParms",
            dictionary! {
                "K" => -1,
                "EndOfBlock" => true,
                "BlackIs1" => false,
                "Columns" => i64::from(w),
                "Rows" => i64::from(h),
            },
        );
        Some(Stream::new(dict, g4))
    } else {
        dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        Some(Stream::new(dict, flate))
    }
}

/// A replacement image and, when it was resampled with it, its soft mask.
struct Processed {
    image: Stream,
    smask: Option<(ObjectId, Stream)>,
    lossy: bool,
}

fn finalize_with_smask(
    document: &Document,
    stream: &Stream,
    image: Stream,
    (w, h): (u32, u32),
    (nw, nh): (u32, u32),
    lossy: bool,
) -> Option<Processed> {
    let dict = &stream.dict;
    let mut smask = None;
    let mut before = stream.content.len();
    if let Ok(Object::Reference(mask_id)) = dict.get(b"SMask") {
        let Some(Object::Stream(mask)) = document.objects.get(mask_id) else {
            return None;
        };
        before += mask.content.len();
        if (nw, nh) != (w, h) {
            if int(&mask.dict, b"BitsPerComponent") != Some(8)
                || mask.dict.has(b"Matte")
                || mask.dict.has(b"Decode")
            {
                return None;
            }
            let mw = u32::try_from(int(&mask.dict, b"Width")?).ok()?;
            let mh = u32::try_from(int(&mask.dict, b"Height")?).ok()?;
            let samples = decode_smask_samples(document, mask, mw, mh)?;
            let samples = resample_8bit(&samples, 1, mw, mh, nw, nh)?;
            let new_mask = encode_8bit_stream(
                &mask.dict,
                &samples,
                1,
                (nw, nh),
                ImageCompression::Flate,
                false,
                None,
            )?;
            smask = Some((*mask_id, new_mask));
        }
    }
    let after = image.content.len()
        + smask.as_ref().map_or(0, |(_, mask)| mask.content.len())
        + match (&smask, dict.get(b"SMask")) {
            (None, Ok(Object::Reference(mask_id))) => match document.objects.get(mask_id) {
                Some(Object::Stream(mask)) => mask.content.len(),
                _ => 0,
            },
            _ => 0,
        };
    (after < before).then_some(Processed {
        image,
        smask,
        lossy,
    })
}

fn target_dims(w: u32, h: u32, ppi: f64, target_ppi: f64) -> (u32, u32) {
    let k = target_ppi / ppi;
    (
        ((f64::from(w) * k).round() as u32).max(1),
        ((f64::from(h) * k).round() as u32).max(1),
    )
}

/// Processes a single image according to the full codec & color-space matrix.
fn process(
    bindings: &dyn PdfiumLibraryBindings,
    document: &Document,
    id: ObjectId,
    stream: &Stream,
    ppi: f64,
    default_cs_remapped: bool,
    settings: &OptimizeSettings,
) -> Option<Processed> {
    let dict = &stream.dict;
    if is_hard_skip_image(document, dict) {
        return None;
    }
    let w = u32::try_from(int(dict, b"Width")?).ok()?;
    let h = u32::try_from(int(dict, b"Height")?).ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let layers = filters::resolve_filters_and_parms(document, dict)?;
    if layers.iter().any(|(f, _)| *f == CanonicalFilter::Crypt) {
        return None;
    }
    let last_filter = layers.last().map(|(f, _)| *f);
    let is_jpx = last_filter == Some(CanonicalFilter::JpxDecode);
    let was_dct = last_filter == Some(CanonicalFilter::DctDecode);
    let cs = classify_color_space(document, dict, is_jpx)?;

    // 1. 1-bit Monochrome path (CCITT, JBIG2, 1-bit Flate/LZW Gray).
    if is_1bit_monochrome(dict, cs, &layers) {
        if default_cs_remapped {
            return None;
        }
        let (mono_target_ppi, mono_above_ppi) = mono_thresholds(&settings.gray);
        let resize = settings.gray.downsample && ppi.is_finite() && ppi > mono_above_ppi;
        let recompress = !matches!(settings.gray.compression, ImageCompression::Retain);
        if !resize && (!recompress || u64::from(w) * u64::from(h) < MIN_RECOMPRESS_PIXELS) {
            return None;
        }
        if layers.iter().all(|(f, _)| f.is_generic()) {
            verify_generic_stream_bytes(stream, &layers, ColorSpaceKind::Gray, w, h)?;
        }
        let (DecodedPixels::Gray(px), dw, dh) =
            pdfium_decode::decode_image_via_pdfium(bindings, document, id, true)?
        else {
            return None;
        };
        if (dw, dh) != (w, h) {
            return None;
        }
        let (nw, nh) = if resize {
            target_dims(w, h, ppi, mono_target_ppi)
        } else {
            (w, h)
        };
        let px = if (nw, nh) != (w, h) {
            resample_8bit(&px, 1, w, h, nw, nh)?
        } else {
            px
        };
        let image = encode_1bit_lossless(dict, &px, (nw, nh))?;
        return finalize_with_smask(document, stream, image, (w, h), (nw, nh), resize);
    }

    // 2. Direct fast path (preserves original /ColorSpace intact).
    if let Some(cs_kind @ (ColorSpaceKind::Gray | ColorSpaceKind::Rgb | ColorSpaceKind::Cmyk)) = cs
    {
        let image_settings = if cs_kind == ColorSpaceKind::Gray {
            &settings.gray
        } else {
            &settings.color
        };
        let allow_cmyk_native = matches!(
            image_settings.compression,
            ImageCompression::Flate | ImageCompression::Retain
        );
        let n = match cs_kind {
            ColorSpaceKind::Gray => 1,
            ColorSpaceKind::Rgb => 3,
            ColorSpaceKind::Cmyk => 4,
            _ => unreachable!(),
        };
        let can_try_native = cs_kind != ColorSpaceKind::Cmyk || allow_cmyk_native;
        if can_try_native {
            let resize =
                image_settings.downsample && ppi.is_finite() && ppi > image_settings.above_ppi;
            let recompress = (n != 4
                && matches!(image_settings.compression, ImageCompression::Jpeg { .. }))
                || (image_settings.compression == ImageCompression::Flate && was_dct);
            if let Some(px) =
                try_decode_native(document, stream, &layers, cs_kind, w, h, allow_cmyk_native)
            {
                if !resize && (!recompress || u64::from(w) * u64::from(h) < MIN_RECOMPRESS_PIXELS) {
                    return None;
                }
                let (nw, nh) = if resize {
                    target_dims(w, h, ppi, image_settings.target_ppi)
                } else {
                    (w, h)
                };
                let px = if (nw, nh) != (w, h) {
                    resample_8bit(&px, n, w, h, nw, nh)?
                } else {
                    px
                };
                let image = encode_8bit_stream(
                    dict,
                    &px,
                    n,
                    (nw, nh),
                    image_settings.compression,
                    was_dct,
                    None,
                )?;
                let lossy = resize
                    || matches!(image_settings.compression, ImageCompression::Jpeg { .. })
                    || (image_settings.compression == ImageCompression::Retain && was_dct);
                return finalize_with_smask(document, stream, image, (w, h), (nw, nh), lossy);
            }
        }
    }

    // 3. PDFium scratch-PDF path (JPX, /ColorTransform 0 & RGB-named JPEGs, /Lab, /Indexed,
    //    CMYK under DCT/JPX/non-identity Decode or Jpeg target, non-identity Decode).
    if default_cs_remapped {
        return None;
    }

    // Pre-check whether target settings could possibly optimize this image before invoking PDFium.
    let might_optimize = |img_cfg: &ImageSettings| -> bool {
        let resize = img_cfg.downsample && ppi.is_finite() && ppi > img_cfg.above_ppi;
        let recompress = matches!(img_cfg.compression, ImageCompression::Jpeg { .. })
            || (img_cfg.compression == ImageCompression::Flate && (was_dct || is_jpx));
        resize || (recompress && u64::from(w) * u64::from(h) >= MIN_RECOMPRESS_PIXELS)
    };
    let worth_decoding = match cs {
        Some(ColorSpaceKind::Gray) => might_optimize(&settings.gray),
        Some(
            ColorSpaceKind::Rgb
            | ColorSpaceKind::Cmyk
            | ColorSpaceKind::Lab
            | ColorSpaceKind::Indexed,
        ) => might_optimize(&settings.color),
        None => might_optimize(&settings.color) || might_optimize(&settings.gray),
    };
    if !worth_decoding {
        return None;
    }

    // For generic-filter streams (e.g. truncated CMYK/Lab/Indexed Flate), verify full sample
    // length strictly before sending to PDFium so truncated data never gets silently padded.
    if layers.iter().all(|(f, _)| f.is_generic()) {
        let cs_kind = cs?;
        verify_generic_stream_bytes(stream, &layers, cs_kind, w, h)?;
    }

    let collapse_gray = matches!(cs, Some(ColorSpaceKind::Gray) | None);
    let (decoded, dw, dh) =
        pdfium_decode::decode_image_via_pdfium(bindings, document, id, collapse_gray)?;
    if (dw, dh) != (w, h) {
        return None;
    }

    let (px, n, override_cs, image_settings) = match decoded {
        DecodedPixels::Gray(px) => (px, 1usize, &b"DeviceGray"[..], &settings.gray),
        DecodedPixels::Rgb(px) => (px, 3usize, &b"DeviceRGB"[..], &settings.color),
    };

    let resize = image_settings.downsample && ppi.is_finite() && ppi > image_settings.above_ppi;
    let recompress = matches!(image_settings.compression, ImageCompression::Jpeg { .. })
        || (image_settings.compression == ImageCompression::Flate && (was_dct || is_jpx));
    if !resize && (!recompress || u64::from(w) * u64::from(h) < MIN_RECOMPRESS_PIXELS) {
        return None;
    }

    let (nw, nh) = if resize {
        target_dims(w, h, ppi, image_settings.target_ppi)
    } else {
        (w, h)
    };
    let px = if (nw, nh) != (w, h) {
        resample_8bit(&px, n, w, h, nw, nh)?
    } else {
        px
    };
    let image = encode_8bit_stream(
        dict,
        &px,
        n,
        (nw, nh),
        image_settings.compression,
        was_dct,
        Some(override_cs),
    )?;
    let lossy = resize
        || matches!(image_settings.compression, ImageCompression::Jpeg { .. })
        || (image_settings.compression == ImageCompression::Retain && was_dct);
    finalize_with_smask(document, stream, image, (w, h), (nw, nh), lossy)
}

/// Resample and recompress the colour, grey, and 1-bit monochrome images `pages` draw.
/// Returns `true` if any image underwent a lossy (resampled or JPEG) rewrite.
pub(super) fn run(
    bindings: &dyn PdfiumLibraryBindings,
    document: &mut Document,
    pages: &[ObjectId],
    settings: &OptimizeSettings,
    skip_ids: &HashSet<ObjectId>,
    report: &mut OptimizeReport,
) -> bool {
    let resolutions = effective_resolutions(document, pages);
    let images: HashSet<ObjectId> = resolutions.ppi.keys().copied().collect();
    // An image drawn somewhere the walk didn't look (an annotation, a pattern) may be drawn
    // larger there: it may be recompressed, but not resampled.
    let elsewhere = used_elsewhere(document, &images, &resolutions.read);
    // Soft masks are processed with their image, not on their own; one shared by several images
    // (drawn by the pages or not), or drawn as an image too, would get two sizes, so those images
    // keep theirs.
    let mut mask_users: std::collections::HashMap<ObjectId, usize> = Default::default();
    for object in document.objects.values() {
        if let Object::Stream(stream) = object {
            if let Ok(Object::Reference(mask)) = stream.dict.get(b"SMask") {
                *mask_users.entry(*mask).or_default() += 1;
            }
        }
    }
    let mut ids: Vec<(ObjectId, f64)> = resolutions
        .ppi
        .into_iter()
        .filter(|(id, _)| !mask_users.contains_key(id) && !skip_ids.contains(id))
        .collect();
    ids.sort_by_key(|(id, _)| *id);

    let mut any_lossy = false;
    for (id, ppi) in ids {
        let Some(Object::Stream(stream)) = document.objects.get(&id) else {
            continue;
        };
        if is_hard_skip_image(document, &stream.dict) {
            continue;
        }
        let is_jpx = filters::resolve_filters_and_parms(document, &stream.dict)
            .and_then(|l| l.last().map(|(f, _)| *f))
            == Some(CanonicalFilter::JpxDecode);
        if classify_color_space(document, &stream.dict, is_jpx).is_none() {
            continue;
        }
        report.images += 1;
        let shared_mask = match stream.dict.get(b"SMask") {
            Ok(Object::Reference(mask)) => {
                mask_users.get(mask).copied().unwrap_or(0) > 1 || images.contains(mask)
            }
            _ => false,
        };
        let ppi = if elsewhere.contains(&id) || shared_mask {
            f64::INFINITY
        } else {
            ppi
        };
        let default_cs_remapped = resolutions.default_cs_images.contains(&id);
        let Some(processed) = process(
            bindings,
            document,
            id,
            stream,
            ppi,
            default_cs_remapped,
            settings,
        ) else {
            continue;
        };
        let resized = int(&processed.image.dict, b"Width") != int(&stream.dict, b"Width")
            || int(&processed.image.dict, b"Height") != int(&stream.dict, b"Height");
        report.image_bytes_before += stream.content.len() as u64;
        report.image_bytes_after += processed.image.content.len() as u64;
        if resized {
            report.images_resampled += 1;
        } else {
            report.images_recompressed += 1;
        }
        if processed.lossy {
            any_lossy = true;
        }
        if let Some((mask_id, mask)) = processed.smask {
            document.objects.insert(mask_id, Object::Stream(mask));
        }
        document.objects.insert(id, Object::Stream(processed.image));
    }
    any_lossy
}
