// Copyright (c) 2026 ArtCraft Team and the PdfCraft contributors.
// Licensed under the MIT License; see src-tauri/licenses/pdfcraft.txt.
//
// Ported from PdfCraft 0.16.1, crates/optimize/src/lib.rs (MIT OR Apache-2.0, used under MIT).
// Extended with strict indirect Filter/DecodeParms & LZW -> Flate conversion, canonical PDFium
// decoding for JPX/CCITT/JBIG2/CMYK/Lab/Indexed/RGB JPEG, pure-Rust CCITT Group 4 encoding,
// contiguous image strip merging, and PDFium visual render parity verification.

//! PDF Optimizer (Acrobat: Reduce File Size / Optimize PDF), as a "save an optimized copy" job.
//!
//! - **Image strip merging** ([`strips`]): contiguous horizontal/vertical image strips are merged
//!   into a single Image XObject before resampling/recompression to avoid seams and double-JPEGing.
//! - **Images** ([`images`]): each colour, grey, or 1-bit monochrome image's effective resolution
//!   is measured where the pages draw it ([`walk`]); images above a threshold are resampled
//!   (bicubic) and stored as JPEG, Flate, or 1-bit lossless CCITT G4 / Flate ([`ccitt`],
//!   [`pdfium_decode`]). A new image replaces the old one only if strictly smaller.
//! - **Clean up** ([`cleanup`]): unused XObjects, page thumbnails, and alternate images are
//!   removed; unencoded and strict LZW streams ([`lzw`], [`filters`]) are Flate-compressed.
//! - **Object streams:** non-stream objects are packed into compressed object streams.
//!
//! Like `document_security`, PDFium opens the snapshot with the session's credential and writes
//! a plain full copy into the job directory; lopdf only reads, changes and serializes that copy
//! (AGENTS.md: structural writing), never the user's file. The output is opened again with
//! PDFium: page count, page sizes, adjusted page object counts, and visual render parity on
//! strip-merged pages must match the source.

mod ccitt;
mod cleanup;
mod filters;
mod images;
mod lzw;
mod pdfium_decode;
mod strips;
mod walk;

use crate::incremental_save::{save_copy, RawDocument, RawPage};
use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_BITMAP, FPDF_DWORD, FPDF_PAGE};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use strips::PageMergeDelta;

/// `FPDF_SaveAsCopy`: full rewrite.
const FPDF_NO_INCREMENTAL: FPDF_DWORD = 2;
/// `FPDF_ANNOT`: render annotations when verifying visual parity.
const FPDF_ANNOT_RENDER_FLAG: i32 = 0x01;
/// Maximum edge length (px) for PDFium visual parity verification renders.
const MAX_VERIFY_RENDER_EDGE_PX: i32 = 512;
/// Lowest and highest resolution a setting may ask for (ppi).
const MIN_PPI: f64 = 9.0;
pub(crate) const MAX_PPI: f64 = 2400.0;

/// How resampled or recompressed images are stored.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImageCompression {
    /// JPEG with a quality from 1 to 100.
    Jpeg { quality: u8 },
    /// Lossless (zlib).
    Flate,
    /// Keep the image's own compression (resampled images become Flate if they weren't JPEG).
    Retain,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageSettings {
    /// Resample images whose effective resolution is above `above_ppi` down to `target_ppi`.
    pub downsample: bool,
    pub target_ppi: f64,
    pub above_ppi: f64,
    pub compression: ImageCompression,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OptimizeSettings {
    pub color: ImageSettings,
    pub gray: ImageSettings,
    pub remove_unused_xobjects: bool,
    pub discard_thumbnails: bool,
    pub discard_alternate_images: bool,
    /// Flate-compress streams stored without a filter or encoded with LZWDecode.
    pub flate_unencoded: bool,
    /// Pack non-stream objects into compressed object streams (PDF 1.5).
    pub object_streams: bool,
}

/// What an optimization did.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OptimizeReport {
    /// Size of the session's document and of the copy, in bytes.
    pub input_bytes: u64,
    pub output_bytes: u64,
    /// Colour, grey, and 1-bit monochrome images the pages draw, and how many of them changed.
    pub images: usize,
    pub images_resampled: usize,
    pub images_recompressed: usize,
    /// Encoded bytes of the images that changed, before and after.
    pub image_bytes_before: u64,
    pub image_bytes_after: u64,
    pub unused_xobjects: usize,
    pub thumbnails: usize,
    pub alternate_images: usize,
    pub streams_compressed: usize,
    /// LZWDecode streams losslessly re-compressed as FlateDecode.
    #[serde(default)]
    pub lzw_streams_converted: usize,
    /// Contiguous image strips merged into unified Image XObjects.
    #[serde(default)]
    pub image_strips_merged: usize,
    /// The document had signatures; they are invalid in the copy.
    pub signatures_invalidated: bool,
}

struct TempFileGuard {
    path: PathBuf,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct VerifyBitmap<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_BITMAP,
}

impl<'b> VerifyBitmap<'b> {
    fn create(bindings: &'b dyn PdfiumLibraryBindings, width: i32, height: i32) -> Option<Self> {
        let handle = bindings.FPDFBitmap_Create(width, height, 0);
        (!handle.is_null()).then_some(Self { bindings, handle })
    }
}

impl Drop for VerifyBitmap<'_> {
    fn drop(&mut self) {
        self.bindings.FPDFBitmap_Destroy(self.handle);
    }
}

fn validate_images(settings: &ImageSettings, what: &str) -> Result<(), String> {
    if !(MIN_PPI..=MAX_PPI).contains(&settings.target_ppi)
        || !(MIN_PPI..=MAX_PPI).contains(&settings.above_ppi)
    {
        return Err(format!(
            "{what} görüntü çözünürlükleri {MIN_PPI}–{MAX_PPI} ppi aralığında olmalı"
        ));
    }
    if settings.above_ppi < settings.target_ppi {
        return Err(format!(
            "{what} görüntülerde eşik çözünürlüğü hedef çözünürlükten küçük olamaz"
        ));
    }
    if let ImageCompression::Jpeg { quality } = settings.compression {
        if !(1..=100).contains(&quality) {
            return Err(format!("{what} görüntülerde JPEG kalitesi 1–100 olmalı"));
        }
    }
    Ok(())
}

pub fn validate_request(settings: &OptimizeSettings) -> Result<(), String> {
    validate_images(&settings.color, "Renkli")?;
    validate_images(&settings.gray, "Gri tonlamalı")
}

/// Optimize `document` in place.
fn optimize(
    bindings: &dyn PdfiumLibraryBindings,
    document: &mut lopdf::Document,
    settings: &OptimizeSettings,
) -> (OptimizeReport, Vec<PageMergeDelta>) {
    let mut report = OptimizeReport::default();
    let pages: Vec<lopdf::ObjectId> = document.get_pages().into_values().collect();
    let mut strip_outcome = strips::run(bindings, document, &pages, settings, &mut report);
    let any_image_lossy = images::run(
        bindings,
        document,
        &pages,
        settings,
        &strip_outcome.skip_ids,
        &mut report,
    );
    if any_image_lossy {
        for delta in &mut strip_outcome.page_deltas {
            if delta.object_delta > 0 {
                delta.lossy = true;
            }
        }
    }
    if settings.remove_unused_xobjects {
        report.unused_xobjects = cleanup::remove_unused(document, &pages);
    }
    if settings.discard_thumbnails {
        report.thumbnails = cleanup::discard_thumbnails(document, &pages);
    }
    if settings.discard_alternate_images {
        report.alternate_images = cleanup::discard_alternate_images(document);
    }
    if settings.flate_unencoded {
        // Prune unreachable objects before compressing streams so dropped streams aren't wasted.
        document.prune_objects();
        report.streams_compressed = cleanup::flate_unencoded(document);
        report.lzw_streams_converted = cleanup::convert_lzw_to_flate(document);
    }
    (report, strip_outcome.page_deltas)
}

/// Each page's size (pt) and number of page objects, as PDFium reads them.
fn page_signatures(document: &RawDocument) -> Result<Vec<(i64, i64, i32)>, String> {
    let bindings = document.bindings;
    let count = document.page_count().map_err(|failure| failure.detail)?;
    let mut out = Vec::with_capacity(usize::from(count));
    for index in 0..u32::from(count) {
        let page = RawPage::load(document, index).map_err(|failure| failure.detail)?;
        // Hundredths of a point: the copy rewrites numbers, which may round differently.
        let width = (bindings.FPDF_GetPageWidthF(page.handle) * 100.0).round() as i64;
        let height = (bindings.FPDF_GetPageHeightF(page.handle) * 100.0).round() as i64;
        out.push((width, height, bindings.FPDFPage_CountObjects(page.handle)));
    }
    Ok(out)
}

/// Writes an optimized copy of `snapshot` to `output`. `credential` is the password the
/// session opened the document with.
pub(crate) fn write_optimized_copy(
    bindings: &dyn PdfiumLibraryBindings,
    snapshot: &Path,
    credential: Option<&str>,
    settings: &OptimizeSettings,
    output: &Path,
) -> Result<OptimizeReport, String> {
    validate_request(settings)?;
    let path = snapshot.to_str().ok_or("PDF yolu UTF-8 değil")?;
    let source = RawDocument::open(bindings, path, credential).ok_or_else(|| {
        format!(
            "PDF açılamadı (PDFium hata kodu {})",
            bindings.FPDF_GetLastError()
        )
    })?;
    if bindings.FPDF_GetSecurityHandlerRevision(source.handle) != -1 {
        // A plain copy would drop the protection; re-protecting needs the owner's settings.
        return Err("Parola korumalı belgeler optimize edilemez; önce Güvenlik ile korumasız bir kopya kaydedip onu optimize edin".into());
    }
    let expected = page_signatures(&source)?;
    // CAP-01 canonical discovery (Prompt 11 G2): the copy is a full rewrite.
    let signatures_invalidated = crate::signature_verification::discovery::copy_loses_signatures(
        bindings, snapshot, credential,
    );
    let plain = output.with_file_name(format!(
        "{}.plain",
        output
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("Çıktı adı geçersiz")?
    ));
    let _plain_guard = TempFileGuard {
        path: plain.clone(),
    };
    save_copy(bindings, source.handle, &plain, FPDF_NO_INCREMENTAL)
        .map_err(|failure| failure.detail)?;
    drop(source);

    let (mut report, page_deltas) = write_output(bindings, &plain, settings, output)?;
    report.signatures_invalidated = signatures_invalidated;
    verify_copy(bindings, &plain, output, &expected, &page_deltas)?;
    drop(_plain_guard);

    report.input_bytes = std::fs::metadata(snapshot)
        .map_err(|error| format!("Belge boyutu okunamadı: {error}"))?
        .len();
    report.output_bytes = std::fs::metadata(output)
        .map_err(|error| format!("Kopya boyutu okunamadı: {error}"))?
        .len();
    Ok(report)
}

/// Optimizes PDFium's plain copy and serializes it to `output`.
fn write_output(
    bindings: &dyn PdfiumLibraryBindings,
    plain: &Path,
    settings: &OptimizeSettings,
    output: &Path,
) -> Result<(OptimizeReport, Vec<PageMergeDelta>), String> {
    let size = std::fs::metadata(plain)
        .map_err(|error| format!("Belge kopyası okunamadı: {error}"))?
        .len();
    if size > crate::document_structure::MAX_STRUCTURE_INPUT_BYTES as u64 {
        return Err("Belge optimizasyon için çok büyük (256 MiB sınırı)".into());
    }
    let mut document = lopdf::Document::load(plain)
        .map_err(|error| format!("Belge kopyası ayrıştırılamadı: {error}"))?;
    if crate::lopdf_compat::was_encrypted(&document) {
        return Err("PDFium şifresiz kopya yazamadı".into());
    }
    let (report, page_deltas) = optimize(bindings, &mut document, settings);
    document.prune_objects();
    let mut file = std::io::BufWriter::new(
        std::fs::File::create(output).map_err(|error| format!("Kopya açılamadı: {error}"))?,
    );
    let saved = if settings.object_streams {
        document.save_modern(&mut file)
    } else {
        document.save_to(&mut file)
    };
    saved.map_err(|error| format!("Kopya yazılamadı: {error}"))?;
    let file = file
        .into_inner()
        .map_err(|error| format!("Kopya yazılamadı: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("Kopya diske yazılamadı: {error}"))?;
    Ok((report, page_deltas))
}

fn render_dimensions(width_pt: f32, height_pt: f32, max_edge: i32) -> (i32, i32) {
    let w = if width_pt.is_finite() && width_pt > 0.0 {
        f64::from(width_pt)
    } else {
        1.0
    };
    let h = if height_pt.is_finite() && height_pt > 0.0 {
        f64::from(height_pt)
    } else {
        1.0
    };
    let max_dim = w.max(h);
    let scale = f64::from(max_edge) / max_dim;
    let pw = (w * scale).round().clamp(1.0, f64::from(max_edge)) as i32;
    let ph = (h * scale).round().clamp(1.0, f64::from(max_edge)) as i32;
    (pw, ph)
}

fn render_page_rgb(
    bindings: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
) -> Result<(Vec<u8>, i32, i32), String> {
    let width_pt = bindings.FPDF_GetPageWidthF(page);
    let height_pt = bindings.FPDF_GetPageHeightF(page);
    let (bw, bh) = render_dimensions(width_pt, height_pt, MAX_VERIFY_RENDER_EDGE_PX);
    let bitmap = VerifyBitmap::create(bindings, bw, bh)
        .ok_or_else(|| "PDFium doğrulama bitmap'i oluşturulamadı".to_string())?;
    bindings.FPDFBitmap_FillRect(bitmap.handle, 0, 0, bw, bh, 0xFFFF_FFFF);
    bindings.FPDF_RenderPageBitmap(bitmap.handle, page, 0, 0, bw, bh, 0, FPDF_ANNOT_RENDER_FLAG);
    let stride = usize::try_from(bindings.FPDFBitmap_GetStride(bitmap.handle))
        .map_err(|_| "geçersiz bitmap stride".to_string())?;
    let row_bytes = (bw as usize) * 4;
    if stride < row_bytes {
        return Err("bitmap stride satır genişliğinden küçük".to_string());
    }
    let buffer_ptr = bindings.FPDFBitmap_GetBuffer(bitmap.handle) as *const u8;
    if buffer_ptr.is_null() {
        return Err("PDFium bitmap tamponu boş".to_string());
    }
    let total_bytes = stride
        .checked_mul(bh as usize)
        .ok_or_else(|| "bitmap boyutu taştı".to_string())?;
    // SAFETY: `bitmap` is live and valid until this function returns; PDFium owns at least
    // `stride * bh` bytes for the bitmap buffer.
    let pixels = unsafe { std::slice::from_raw_parts(buffer_ptr, total_bytes) };
    let mut rgb = Vec::with_capacity((bw as usize) * (bh as usize) * 3);
    for row in 0..(bh as usize) {
        let slice = &pixels[row * stride..row * stride + row_bytes];
        for px in slice.as_chunks::<4>().0 {
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
    }
    Ok((rgb, bw, bh))
}

fn verify_copy(
    bindings: &dyn PdfiumLibraryBindings,
    plain: &Path,
    output: &Path,
    expected: &[(i64, i64, i32)],
    page_deltas: &[PageMergeDelta],
) -> Result<(), String> {
    let path = output.to_str().ok_or("Çıktı yolu UTF-8 değil")?;
    let document = RawDocument::open(bindings, path, None)
        .ok_or("Optimize edilmiş kopya PDFium ile açılamadı")?;
    let actual = page_signatures(&document)?;
    if actual.len() != expected.len() {
        return Err(format!(
            "Kopyanın sayfa sayısı değişti ({} → {})",
            expected.len(),
            actual.len()
        ));
    }
    for (index, (before, after)) in expected.iter().zip(&actual).enumerate() {
        if before.0 != after.0 || before.1 != after.1 {
            return Err(format!("Kopyada {}. sayfanın boyutu değişti", index + 1));
        }
        let expected_objects = before.2 - page_deltas.get(index).map_or(0, |d| d.object_delta);
        if expected_objects != after.2 {
            return Err(format!(
                "Kopyada {}. sayfanın nesne sayısı değişti ({} → {})",
                index + 1,
                expected_objects,
                after.2
            ));
        }
    }

    // Visual render parity check on every page where image strips were merged.
    let any_merged = page_deltas.iter().any(|d| d.object_delta > 0);
    if any_merged {
        let plain_path = plain.to_str().ok_or("Geçici kopya yolu UTF-8 değil")?;
        let plain_doc = RawDocument::open(bindings, plain_path, None)
            .ok_or("Geçici kopya görsel doğrulama için PDFium ile açılamadı")?;
        for (index, delta) in page_deltas.iter().enumerate() {
            if delta.object_delta <= 0 {
                continue;
            }
            let plain_page =
                RawPage::load(&plain_doc, index as u32).map_err(|failure| failure.detail)?;
            let out_page =
                RawPage::load(&document, index as u32).map_err(|failure| failure.detail)?;
            let (before_rgb, bw1, bh1) = render_page_rgb(bindings, plain_page.handle)?;
            let (after_rgb, bw2, bh2) = render_page_rgb(bindings, out_page.handle)?;
            if bw1 != bw2 || bh1 != bh2 || before_rgb.len() != after_rgb.len() {
                return Err(format!(
                    "Kopyada {}. sayfanın görsel boyutu değişti",
                    index + 1
                ));
            }
            let sum_abs: u64 = before_rgb
                .iter()
                .zip(&after_rgb)
                .map(|(&a, &b)| u64::from(a.abs_diff(b)))
                .sum();
            let mae = (sum_abs as f64) / (before_rgb.len() as f64 * 255.0);
            let max_mae = if delta.lossy {
                12.0 / 255.0
            } else {
                2.0 / 255.0
            };
            if mae > max_mae {
                return Err(format!(
                    "Kopyada {}. sayfada görsel eşitsizlik saptandı (MAE {:.4} > {:.4})",
                    index + 1,
                    mae,
                    max_mae
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
