//! 1-page scratch-PDF PDFium decoder for complex image codecs and color spaces.
//!
//! Uses PDFium (the application's canonical PDF decoder) to decode `JPXDecode`,
//! `CCITTFaxDecode`, `JBIG2Decode` (including indirect `/JBIG2Globals`), `/ColorTransform 0`
//! and RGB-named JPEGs, `/Lab`, `/Indexed`, CMYK/ICC, and non-identity `/Decode` arrays
//! without adding any extra Rust crates.

use super::walk::{each_ref, int};
use lopdf::{dictionary, Document, Object, ObjectId};
use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_BITMAP, FPDF_DOCUMENT, FPDF_PAGE};
use std::collections::{HashMap, VecDeque};

/// Maximum image pixel count decoded via scratch PDF.
const MAX_PIXELS: u64 = 64_000_000;
/// Maximum indirect objects cloned into the scratch PDF closure.
const MAX_CLOSURE_OBJECTS: usize = 256;
/// Maximum total raw stream bytes across the scratch PDF closure.
const MAX_CLOSURE_BYTES: usize = 64 * 1024 * 1024;

const FPDF_PAGEOBJ_IMAGE: i32 = 3;
const FPDF_BITMAP_GRAY: i32 = 1;
const FPDF_BITMAP_BGR: i32 = 2;
const FPDF_BITMAP_BGRX: i32 = 3;
const FPDF_BITMAP_BGRA: i32 = 4;

/// Decoded 8-bit image pixels from PDFium.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DecodedPixels {
    Gray(Vec<u8>),
    Rgb(Vec<u8>),
}

/// RAII handle for an in-memory PDFium document.
///
/// Rust executes `Drop::drop` before dropping struct fields, so `FPDF_CloseDocument` always
/// completes while `_buf` is still alive at its stable heap address (`Box<[u8]>`).
struct MemDocument<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_DOCUMENT,
    _buf: Box<[u8]>,
}

impl<'b> MemDocument<'b> {
    fn open(bindings: &'b dyn PdfiumLibraryBindings, bytes: Vec<u8>) -> Option<Self> {
        let buf = bytes.into_boxed_slice();
        let handle = bindings.FPDF_LoadMemDocument(&buf, None);
        if handle.is_null() {
            return None;
        }
        Some(Self {
            bindings,
            handle,
            _buf: buf,
        })
    }
}

impl Drop for MemDocument<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            self.bindings.FPDF_CloseDocument(self.handle);
        }
    }
}

struct OwnedPage<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_PAGE,
}

impl<'b> OwnedPage<'b> {
    fn load(doc: &MemDocument<'b>, index: i32) -> Option<Self> {
        let handle = doc.bindings.FPDF_LoadPage(doc.handle, index);
        if handle.is_null() {
            return None;
        }
        Some(Self {
            bindings: doc.bindings,
            handle,
        })
    }
}

impl Drop for OwnedPage<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            self.bindings.FPDF_ClosePage(self.handle);
        }
    }
}

struct OwnedBitmap<'b> {
    bindings: &'b dyn PdfiumLibraryBindings,
    handle: FPDF_BITMAP,
}

impl<'b> OwnedBitmap<'b> {
    fn wrap(bindings: &'b dyn PdfiumLibraryBindings, handle: FPDF_BITMAP) -> Option<Self> {
        if handle.is_null() {
            return None;
        }
        Some(Self { bindings, handle })
    }

    fn width(&self) -> i32 {
        self.bindings.FPDFBitmap_GetWidth(self.handle)
    }

    fn height(&self) -> i32 {
        self.bindings.FPDFBitmap_GetHeight(self.handle)
    }
}

impl Drop for OwnedBitmap<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            self.bindings.FPDFBitmap_Destroy(self.handle);
        }
    }
}

fn remap_refs(object: &mut Object, map: &HashMap<ObjectId, ObjectId>) {
    match object {
        Object::Reference(id) => {
            if let Some(&new_id) = map.get(id) {
                *id = new_id;
            }
        }
        Object::Array(items) => {
            for item in items {
                remap_refs(item, map);
            }
        }
        Object::Dictionary(dict) => {
            for (_, val) in dict.iter_mut() {
                remap_refs(val, map);
            }
        }
        Object::Stream(stream) => {
            for (_, val) in stream.dict.iter_mut() {
                remap_refs(val, map);
            }
        }
        _ => {}
    }
}

/// Builds a self-contained 1-page scratch PDF drawing only `image_id` (with masks,
/// alternates, metadata, and optional content stripped so PDFium decodes pure color samples).
fn build_scratch_pdf(document: &Document, image_id: ObjectId, w: u32, h: u32) -> Option<Vec<u8>> {
    let Object::Stream(root_stream) = document.objects.get(&image_id)? else {
        return None;
    };

    let mut cloned_root = root_stream.clone();
    for strip_key in [
        &b"SMask"[..],
        b"Mask",
        b"Alternates",
        b"OPI",
        b"StructParent",
        b"Metadata",
        b"OC",
    ] {
        cloned_root.dict.remove(strip_key);
    }

    let mut total_bytes = cloned_root.content.len();
    if total_bytes > MAX_CLOSURE_BYTES {
        return None;
    }

    let mut scratch = Document::with_version("1.7");
    let mut id_map: HashMap<ObjectId, ObjectId> = HashMap::new();
    let scratch_root_id = scratch.new_object_id();
    id_map.insert(image_id, scratch_root_id);

    let mut queue: VecDeque<ObjectId> = VecDeque::new();
    let root_obj = Object::Stream(cloned_root);
    each_ref(&root_obj, |ref_id| {
        if !id_map.contains_key(&ref_id) {
            queue.push_back(ref_id);
        }
    });

    let mut cloned_objects: Vec<(ObjectId, Object)> = vec![(scratch_root_id, root_obj)];

    while let Some(src_id) = queue.pop_front() {
        if id_map.contains_key(&src_id) {
            continue;
        }
        if cloned_objects.len() >= MAX_CLOSURE_OBJECTS {
            return None;
        }
        // Fail closed if any referenced dependency (e.g. DecodeParms, JBIG2Globals, ICC profile)
        // is missing from the source document.
        let src_obj = document.objects.get(&src_id)?.clone();
        if let Object::Stream(ref s) = src_obj {
            total_bytes = total_bytes.checked_add(s.content.len())?;
            if total_bytes > MAX_CLOSURE_BYTES {
                return None;
            }
        }
        let dst_id = scratch.new_object_id();
        id_map.insert(src_id, dst_id);
        each_ref(&src_obj, |ref_id| {
            if !id_map.contains_key(&ref_id) {
                queue.push_back(ref_id);
            }
        });
        cloned_objects.push((dst_id, src_obj));
    }

    for (dst_id, mut obj) in cloned_objects {
        remap_refs(&mut obj, &id_map);
        scratch.objects.insert(dst_id, obj);
    }

    let content_bytes = format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q").into_bytes();
    let content_id =
        scratch.add_object(lopdf::Stream::new(lopdf::Dictionary::new(), content_bytes));
    let pages_id = scratch.new_object_id();
    let page_id = scratch.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), i64::from(w).into(), i64::from(h).into()],
        "Contents" => content_id,
        "Resources" => dictionary! {
            "XObject" => dictionary! { "Im0" => scratch_root_id },
        },
    });
    scratch.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog_id = scratch.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    scratch.trailer.set("Root", catalog_id);

    let mut buf = Vec::new();
    scratch.save_to(&mut buf).ok()?;
    Some(buf)
}

/// Decodes an Image XObject via a 1-page scratch PDF loaded in PDFium.
///
/// Fails closed (returns `None`) if PDFium cannot decode the image, dimensions mismatch,
/// closure bounds are exceeded, or a BGRA bitmap contains any pixel with `alpha != 255`
/// (preventing silent transparency loss such as embedded JPX alpha).
pub(crate) fn decode_image_via_pdfium(
    bindings: &dyn PdfiumLibraryBindings,
    document: &Document,
    image_id: ObjectId,
    collapse_gray_if_achromatic: bool,
) -> Option<(DecodedPixels, u32, u32)> {
    let Object::Stream(stream) = document.objects.get(&image_id)? else {
        return None;
    };
    let w = u32::try_from(int(&stream.dict, b"Width")?).ok()?;
    let h = u32::try_from(int(&stream.dict, b"Height")?).ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }

    let scratch_bytes = build_scratch_pdf(document, image_id, w, h)?;
    let mem_doc = MemDocument::open(bindings, scratch_bytes)?;
    let page = OwnedPage::load(&mem_doc, 0)?;

    if bindings.FPDFPage_CountObjects(page.handle) != 1 {
        return None;
    }
    let page_obj = bindings.FPDFPage_GetObject(page.handle, 0);
    if page_obj.is_null() || bindings.FPDFPageObj_GetType(page_obj) != FPDF_PAGEOBJ_IMAGE {
        return None;
    }

    let want_w = i32::try_from(w).ok()?;
    let want_h = i32::try_from(h).ok()?;

    let raw_bmp = OwnedBitmap::wrap(bindings, bindings.FPDFImageObj_GetBitmap(page_obj))
        .filter(|bmp| bmp.width() == want_w && bmp.height() == want_h);

    let bitmap = match raw_bmp {
        Some(bmp) => bmp,
        None => {
            let rendered = OwnedBitmap::wrap(
                bindings,
                bindings.FPDFImageObj_GetRenderedBitmap(mem_doc.handle, page.handle, page_obj),
            )?;
            if rendered.width() != want_w || rendered.height() != want_h {
                return None;
            }
            rendered
        }
    };

    let format = bindings.FPDFBitmap_GetFormat(bitmap.handle);
    let stride = usize::try_from(bindings.FPDFBitmap_GetStride(bitmap.handle)).ok()?;
    let buffer_ptr = bindings.FPDFBitmap_GetBuffer(bitmap.handle) as *const u8;
    if buffer_ptr.is_null() {
        return None;
    }

    let w_usize = usize::try_from(w).ok()?;
    let h_usize = usize::try_from(h).ok()?;
    let min_row_bytes = match format {
        FPDF_BITMAP_GRAY => w_usize,
        FPDF_BITMAP_BGR => w_usize.checked_mul(3)?,
        FPDF_BITMAP_BGRX | FPDF_BITMAP_BGRA => w_usize.checked_mul(4)?,
        _ => return None,
    };
    if stride < min_row_bytes {
        return None;
    }
    let total_bytes = stride.checked_mul(h_usize)?;
    // SAFETY: `bitmap` is a live `FPDF_BITMAP` valid until the end of this function;
    // PDFium owns an allocated buffer of at least `stride * h_usize` bytes.
    let raw = unsafe { std::slice::from_raw_parts(buffer_ptr, total_bytes) };

    let decoded = match format {
        FPDF_BITMAP_GRAY => {
            let mut out = Vec::with_capacity(w_usize.checked_mul(h_usize)?);
            for y in 0..h_usize {
                let row = &raw[y * stride..y * stride + w_usize];
                out.extend_from_slice(row);
            }
            DecodedPixels::Gray(out)
        }
        FPDF_BITMAP_BGR => {
            let mut out = Vec::with_capacity(w_usize.checked_mul(h_usize)?.checked_mul(3)?);
            for y in 0..h_usize {
                let row = &raw[y * stride..y * stride + w_usize * 3];
                for px in row.as_chunks::<3>().0 {
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                }
            }
            DecodedPixels::Rgb(out)
        }
        FPDF_BITMAP_BGRX => {
            let mut out = Vec::with_capacity(w_usize.checked_mul(h_usize)?.checked_mul(3)?);
            for y in 0..h_usize {
                let row = &raw[y * stride..y * stride + w_usize * 4];
                for px in row.as_chunks::<4>().0 {
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                }
            }
            DecodedPixels::Rgb(out)
        }
        FPDF_BITMAP_BGRA => {
            let mut out = Vec::with_capacity(w_usize.checked_mul(h_usize)?.checked_mul(3)?);
            for y in 0..h_usize {
                let row = &raw[y * stride..y * stride + w_usize * 4];
                for px in row.as_chunks::<4>().0 {
                    if px[3] != 255 {
                        return None;
                    }
                    out.push(px[2]);
                    out.push(px[1]);
                    out.push(px[0]);
                }
            }
            DecodedPixels::Rgb(out)
        }
        _ => return None,
    };

    let decoded = match decoded {
        DecodedPixels::Rgb(rgb)
            if collapse_gray_if_achromatic
                && rgb
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .all(|p| p[0] == p[1] && p[1] == p[2]) =>
        {
            DecodedPixels::Gray(rgb.as_chunks::<3>().0.iter().map(|p| p[0]).collect())
        }
        other => other,
    };

    Some((decoded, w, h))
}
