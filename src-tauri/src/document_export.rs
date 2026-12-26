//! Belgeyi Word (.docx), PowerPoint (.pptx), HTML, RTF ya da Markdown olarak dışa aktarma.
//!
//! Job worker'da çalışır. PDFium her sayfayı PdfCraft yazıcılarının modeline indirir
//! ([`writers::Page`]): biçimi (punto, kalın, italik, renk, açı) aynı kalan metin parçaları
//! paragraflara birleştirilir; sayfadaki görüntüler PNG olarak alınır. Yazıcılar
//! ([`writers`], [`pptx`], [`markdown`]) PdfCraft 0.16.1'den taşınmıştır: başlıkları punto
//! farkından, tabloları hizalanmış kısa bloklardan bulurlar; aynı satırda biçimi değişen metin
//! (italik bir kelime, bir bağlantı) kendi biçiminde bir parça olarak paragrafında kalır.
//!
//! Sınırlar: Form XObject içindeki görüntüler (en fazla 8 seviye, CTM birleşimiyle) ve
//! sayfa arka plan rengi (DOCX/PPTX/HTML için) alınır; metin katmanı olmayan (taranmış) sayfalar
//! yalnız görüntüleriyle çıkar. RTF ve Markdown görselleri ve arka plan rengini almaz.

pub(crate) mod markdown;
mod pptx;
pub(crate) mod writers;
mod zip;

use crate::job_worker::JobFailure;
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::ops::ControlFlow;
use std::sync::Arc;
pub(crate) use writers::{Block, Image, Page};

/// Bir belgeden alınacak en fazla görüntü ve kodlanmış toplam boyutları. Yazıcılar Word
/// paketinde de 1000 görüntü ve 512 MiB ile sınırlıdır.
const MAX_IMAGES: usize = 1000;
const MAX_IMAGE_BYTES: usize = 256 << 20;
/// Bundan büyük bir görüntü (piksel) alınmaz: PNG'ye kodlamak worker belleğini zorlar.
const MAX_IMAGE_PIXELS: u64 = 40_000_000;
/// Form XObject iç içeliği sınırı (`embedded_images.rs` ile uyumlu).
const MAX_FORM_DEPTH: usize = 8;
/// Sayfa başına gezilecek en fazla nesne (DAG-tekrarlı Form XObject DoS koruması).
const MAX_PAGE_OBJECTS: usize = 100_000;
/// Arka plan taramasında gezilecek en fazla baştaki nesne.
const MAX_BG_SCAN_OBJECTS: usize = 1024;
/// Arka plan adayı bir path nesnesinde izin verilen en fazla segment.
const MAX_BG_PATH_SEGMENTS: u32 = 64;

/// `[a, b, c, d, e, f]`: x' = a·x + c·y + e, y' = b·x + d·y + f.
type Matrix = [f64; 6];

const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn matrix(value: PdfMatrix) -> Matrix {
    [
        value.a(),
        value.b(),
        value.c(),
        value.d(),
        value.e(),
        value.f(),
    ]
    .map(f64::from)
}

/// Önce `inner`, sonra `outer`.
fn then(inner: Matrix, outer: Matrix) -> Matrix {
    let [a, b, c, d, e, f] = inner;
    let [oa, ob, oc, od, oe, of] = outer;
    [
        a * oa + b * oc,
        a * ob + b * od,
        c * oa + d * oc,
        c * ob + d * od,
        e * oa + f * oc + oe,
        e * ob + f * od + of,
    ]
}

fn apply(m: Matrix, [x, y]: [f64; 2]) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DocumentExportFormat {
    Docx,
    Pptx,
    Html,
    Rtf,
    /// Uzantısıyla aynı adı taşır (`"md"`), arayüz biçim adını uzantı olarak kullanır.
    #[serde(rename = "md")]
    Markdown,
}

impl DocumentExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Docx => "docx",
            Self::Pptx => "pptx",
            Self::Html => "html",
            Self::Rtf => "rtf",
            Self::Markdown => "md",
        }
    }

    /// Whether the writer puts the page images in: the RTF and Markdown writers leave them out,
    /// so they are not read (or PNG-encoded) for those.
    fn has_images(self) -> bool {
        !matches!(self, Self::Rtf | Self::Markdown)
    }
}

/// Belgenin `pages` sayfalarını (fiziksel, bu sırayla) `format`'ta yazar; `title` belgenin
/// başlığı olur.
pub(crate) fn export_document(
    pdfium: &Pdfium,
    document: &PdfDocument<'_>,
    pages: &[u32],
    format: DocumentExportFormat,
    title: &str,
) -> Result<Vec<u8>, JobFailure> {
    let pages = read_pages(pdfium, document, pages, format.has_images())?;
    Ok(write(&pages, format, title))
}

fn write(pages: &[Page], format: DocumentExportFormat, title: &str) -> Vec<u8> {
    match format {
        DocumentExportFormat::Docx => writers::docx(pages, title),
        DocumentExportFormat::Pptx => pptx::pptx(pages, title),
        DocumentExportFormat::Html => writers::html(pages, title).into_bytes(),
        DocumentExportFormat::Rtf => writers::rtf(pages).into_bytes(),
        DocumentExportFormat::Markdown => markdown::markdown(pages).into_bytes(),
    }
}

/// Sayfanın görüntülendiği hâline (`/Rotate` uygulanmış, sol alt köken) dönüşüm.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    left: f64,
    bottom: f64,
    width: f64,
    height: f64,
    rotation: u16,
}

impl Frame {
    pub(crate) fn rotation(self) -> u16 {
        self.rotation
    }

    pub(crate) fn displayed_size(self) -> (f64, f64) {
        if self.rotation % 180 == 90 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }

    fn point(self, x: f64, y: f64) -> (f64, f64) {
        let (u, v) = (x - self.left, y - self.bottom);
        match self.rotation {
            90 => (v, self.width - u),
            180 => (self.width - u, self.height - v),
            270 => (self.height - v, u),
            _ => (u, v),
        }
    }

    /// `[x0, y0, x1, y1]` in page space → the displayed page's axis-aligned box.
    pub(crate) fn rect(self, [x0, y0, x1, y1]: [f64; 4]) -> [f64; 4] {
        let (a, b) = (self.point(x0, y0), self.point(x1, y1));
        [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)]
    }
}

pub(crate) fn frame(pdfium: &Pdfium, page: &PdfPage<'_>) -> Frame {
    if let Some(geometry) = crate::redaction::extract_page_geometry(pdfium, page) {
        let b = geometry.effective_box;
        return Frame {
            left: b.left.into(),
            bottom: b.bottom.into(),
            width: b.width.into(),
            height: b.height.into(),
            rotation: geometry.intrinsic_rotation.as_u16(),
        };
    }
    Frame {
        left: 0.0,
        bottom: 0.0,
        width: page.width().value.into(),
        height: page.height().value.into(),
        rotation: 0,
    }
}

fn read_pages(
    pdfium: &Pdfium,
    document: &PdfDocument<'_>,
    selection: &[u32],
    images: bool,
) -> Result<Vec<Page>, JobFailure> {
    if selection.is_empty() || selection.len() > crate::job_worker::MAX_JOB_PAGES {
        return Err(JobFailure::new(
            "SESSION_JOB_INVALID_PAGE_SELECTION",
            "Dışa aktarılacak sayfa seçimi boş ya da sınırı aşıyor",
        ));
    }
    let mut budget = Budget::default();
    let mut pages = Vec::with_capacity(selection.len());
    for &index in selection {
        let page = u16::try_from(index)
            .ok()
            .and_then(|index| document.pages().get(index).ok())
            .ok_or_else(|| {
                JobFailure::new(
                    "SESSION_JOB_INVALID_PAGE_SELECTION",
                    format!("Belgede {}. sayfa yok", u64::from(index) + 1),
                )
            })?;
        let frame = frame(pdfium, &page);
        let text = page.text().map_err(|error| {
            JobFailure::new(
                "SESSION_JOB_EXPORT_TEXT_FAILED",
                format!(
                    "{}. sayfanın metni okunamadı: {error}",
                    u64::from(index) + 1
                ),
            )
        })?;
        let (width, height) = frame.displayed_size();
        pages.push(Page {
            width,
            height,
            blocks: paragraphs(page_segments(&text, frame, &mut budget)?),
            images: if images {
                page_images(document, &page, frame, &mut budget)
            } else {
                Vec::new()
            },
            background: if images {
                page_background(&page, frame)
            } else {
                None
            },
        });
    }
    Ok(pages)
}

#[derive(Default)]
struct Budget {
    chars: usize,
    images: usize,
    image_bytes: usize,
    png_cache: HashMap<[u8; 32], Arc<[u8]>>,
}

/// What makes two pieces of text one block: the same look and direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Style {
    pub(crate) size: f64,
    pub(crate) bold: bool,
    pub(crate) italic: bool,
    pub(crate) color: [f64; 3],
    pub(crate) rotation: f64,
}

/// A run of same-styled text on one line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Segment {
    pub(crate) text: String,
    pub(crate) rect: [f64; 4],
    pub(crate) style: Style,
    pub(crate) starts_line: bool,
    pub(crate) ends_line: bool,
    /// The source had a word space (or a word-sized gap) just before / just after `text`,
    /// which `text` leaves out because the style changed there.
    pub(crate) space_before: bool,
    pub(crate) space_after: bool,
}

fn char_style(character: &PdfPageTextChar<'_>, page_rotation: u16) -> Style {
    let name = character.font_name().to_ascii_lowercase();
    let weight = match character.font_weight() {
        Some(PdfFontWeight::Weight600)
        | Some(PdfFontWeight::Weight700Bold)
        | Some(PdfFontWeight::Weight800)
        | Some(PdfFontWeight::Weight900) => true,
        Some(PdfFontWeight::Custom(weight)) => weight >= 600,
        _ => false,
    };
    let bold = weight
        || ["bold", "black", "heavy", "semibold", "demi"]
            .iter()
            .any(|part| name.contains(part));
    let (angle, slanted) = char_angle(character);
    let italic = character.font_is_italic()
        || name.contains("italic")
        || name.contains("oblique")
        || slanted;
    let color = character.fill_color().map_or([0.0; 3], |color| {
        [color.red(), color.green(), color.blue()].map(|c| f64::from(c) / 255.0)
    });
    let angle = angle - f64::from(page_rotation);
    let mut rotation = angle.rem_euclid(360.0);
    if rotation > 180.0 {
        rotation -= 360.0;
    }
    if rotation.abs() < 0.5 || (360.0 - rotation.abs()) < 0.5 {
        rotation = 0.0;
    }
    Style {
        size: (f64::from(character.scaled_font_size().value) * 2.0).round() / 2.0,
        bold,
        italic,
        color,
        rotation,
    }
}

/// A slant this many degrees or more (up to [`MAX_SLANT`]) is an italic drawn by shearing an
/// upright font.
const MIN_SLANT: f64 = 5.0;
const MAX_SLANT: f64 = 45.0;

/// The character's rotation in degrees, as `FPDFText_GetCharAngle` measures it, and whether its
/// text matrix slants it. PDFium takes the angle from the matrix's `c` term, so an upright word
/// set as a synthetic oblique (`[1 0 0.21 1]`, an italic made by shearing an upright font) reads
/// as rotated by 12° and would never join its sentence. Here the angle comes from the x axis
/// alone (`atan2(-b, a)`, the same value for a pure rotation), and the y axis leaning away from
/// the x axis's normal is the slant.
fn char_angle(character: &PdfPageTextChar<'_>) -> (f64, bool) {
    let Ok(matrix) = character.matrix() else {
        return (f64::from(character.angle_degrees().unwrap_or(0.0)), false);
    };
    let [a, b, c, d] = [matrix.a(), matrix.b(), matrix.c(), matrix.d()].map(f64::from);
    let angle = (-b).atan2(a).to_degrees().rem_euclid(360.0);
    // The x axis's normal is (-b, a); the slant is the y axis's angle from it.
    let slant = ((-b) * d - a * c)
        .atan2((-b) * c + a * d)
        .to_degrees()
        .abs();
    (angle, (MIN_SLANT..=MAX_SLANT).contains(&slant))
}

/// The page's text as same-styled runs per line, in PDFium's reading order.
fn page_segments(
    text: &PdfPageText<'_>,
    frame: Frame,
    budget: &mut Budget,
) -> Result<Vec<Segment>, JobFailure> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut current: Option<Segment> = None;
    let mut line_break = true;
    let mut space = false;
    let mut last: Option<[f64; 4]> = None;
    for character in text.chars().iter() {
        let value = match character.unicode_char() {
            Some('\u{00A0}') => ' ',
            Some('\u{00AD}' | '\u{200B}' | '\0') | None => continue,
            Some(value) => value,
        };
        if value == '\r' || value == '\n' {
            line_break = true;
            continue;
        }
        if value.is_whitespace() {
            space = true;
            continue;
        }
        let Ok(bounds) = character.loose_bounds() else {
            continue;
        };
        let raw = [
            bounds.left().value,
            bounds.bottom().value,
            bounds.right().value,
            bounds.top().value,
        ]
        .map(f64::from);
        if raw.iter().any(|v| !v.is_finite()) || raw[2] < raw[0] || raw[3] < raw[1] {
            continue;
        }
        budget.chars += 1;
        if budget.chars > crate::job_worker::MAX_JOB_TEXT_CHARS {
            return Err(JobFailure::new(
                "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
                "Belgenin metni dışa aktarma sınırını aşıyor",
            ));
        }
        let rect = frame.rect(raw);
        let style = char_style(&character, frame.rotation);
        let size = style.size.max(1.0);
        // A line ends where PDFium says so, or (for upright text) where the next character
        // no longer shares the line's height or jumps back to the left.
        if let (Some(prev), false) = (last, line_break) {
            if style.rotation == 0.0 {
                let overlap = prev[3].min(rect[3]) - prev[1].max(rect[1]);
                let shorter = (prev[3] - prev[1]).min(rect[3] - rect[1]).max(0.1);
                if overlap < 0.4 * shorter || rect[0] < prev[0] - size {
                    line_break = true;
                }
            }
            if !line_break && rect[0] - prev[2] > 0.25 * size {
                space = true;
            }
        }
        let continues = current
            .as_ref()
            .is_some_and(|segment| !line_break && segment.style == style);
        if continues {
            if let Some(segment) = current.as_mut() {
                if space {
                    segment.text.push(' ');
                }
                segment.text.push(value);
                segment.rect = union(segment.rect, rect);
            }
        } else {
            if let Some(mut done) = current.take() {
                done.ends_line = line_break;
                done.space_after = space;
                segments.push(done);
            }
            current = Some(Segment {
                text: value.to_string(),
                rect,
                style,
                starts_line: line_break,
                ends_line: true,
                space_before: space,
                space_after: false,
            });
        }
        line_break = false;
        space = false;
        last = Some(rect);
    }
    if let Some(done) = current {
        segments.push(done);
    }
    Ok(segments)
}

fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// Blocks from segments: whole upright lines in the same style, one under the other with
/// ordinary line spacing and overlapping horizontally, become one paragraph.
fn paragraphs(segments: Vec<Segment>) -> Vec<Block> {
    paragraph_members(segments)
        .into_iter()
        .map(|(block, _)| block)
        .collect()
}

/// [`paragraphs`] with, for each block, the indices of the segments it was made from. The
/// automatic tagger (`a11y_tagging`) groups page objects with the same rules as the export.
pub(crate) fn paragraph_members(segments: Vec<Segment>) -> Vec<(Block, Vec<usize>)> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut members: Vec<Vec<usize>> = Vec::new();
    // Whether the last block is made of whole lines, so a following line may join it.
    let mut open = false;
    for (index, segment) in segments.into_iter().enumerate() {
        let whole_line = segment.starts_line && segment.ends_line;
        let joins = open
            && whole_line
            && segment.style.rotation == 0.0
            && blocks.last().is_some_and(|block| {
                let size = segment.style.size.max(1.0);
                let same = block.size == segment.style.size
                    && block.bold == segment.style.bold
                    && block.italic == segment.style.italic
                    && block.color == segment.style.color
                    && block.rotation == 0.0;
                let gap = block.rect[1] - segment.rect[3];
                let overlap =
                    block.rect[2].min(segment.rect[2]) - block.rect[0].max(segment.rect[0]);
                same && (-0.2 * size..=0.9 * size).contains(&gap) && overlap > 0.0
            });
        if joins {
            if let Some(block) = blocks.last_mut() {
                let hyphenated = block.text.ends_with('-')
                    && block
                        .text
                        .chars()
                        .rev()
                        .nth(1)
                        .is_some_and(char::is_alphabetic);
                if hyphenated {
                    block.text.pop();
                } else {
                    block.text.push(' ');
                }
                block.text.push_str(&segment.text);
                block.rect = union(block.rect, segment.rect);
                block.space_around[1] = segment.space_after;
            }
            if let Some(last) = members.last_mut() {
                last.push(index);
            }
            continue;
        }
        open = whole_line && segment.style.rotation == 0.0;
        blocks.push(Block {
            text: segment.text,
            rect: segment.rect,
            size: segment.style.size,
            bold: segment.style.bold,
            italic: segment.style.italic,
            color: segment.style.color,
            rotation: segment.style.rotation,
            space_around: [segment.space_before, segment.space_after],
        });
        members.push(vec![index]);
    }
    blocks.into_iter().zip(members).collect()
}

fn color_tag(color: image::ColorType) -> u8 {
    match color {
        image::ColorType::L8 => 1,
        image::ColorType::La8 => 2,
        image::ColorType::Rgb8 => 3,
        image::ColorType::Rgba8 => 4,
        image::ColorType::L16 => 5,
        image::ColorType::La16 => 6,
        image::ColorType::Rgb16 => 7,
        image::ColorType::Rgba16 => 8,
        image::ColorType::Rgb32F => 9,
        image::ColorType::Rgba32F => 10,
        _ => 0,
    }
}

/// The page's image objects (including those inside nested Form XObjects) as PNG; images past the
/// budget or too large are left out.
fn page_images(
    document: &PdfDocument<'_>,
    page: &PdfPage<'_>,
    frame: Frame,
    budget: &mut Budget,
) -> Vec<Image> {
    let mut images = Vec::new();
    let mut object_budget = MAX_PAGE_OBJECTS;
    for object in page.objects().iter() {
        if budget.images >= MAX_IMAGES || object_budget == 0 {
            break;
        }
        collect_images(
            document,
            &object,
            IDENTITY,
            0,
            frame,
            budget,
            &mut object_budget,
            &mut images,
        );
    }
    images
}

#[allow(clippy::too_many_arguments)]
fn collect_images(
    document: &PdfDocument<'_>,
    object: &PdfPageObject<'_>,
    outer: Matrix,
    depth: usize,
    frame: Frame,
    budget: &mut Budget,
    object_budget: &mut usize,
    images: &mut Vec<Image>,
) {
    if budget.images >= MAX_IMAGES || *object_budget == 0 {
        return;
    }
    *object_budget -= 1;

    if let Some(image) = object.as_image_object() {
        let (Ok(width), Ok(height)) = (image.width(), image.height()) else {
            return;
        };
        let pixels = u64::from(width.unsigned_abs()) * u64::from(height.unsigned_abs());
        if pixels == 0 || pixels > MAX_IMAGE_PIXELS {
            return;
        }
        // Read the object's matrix before bitmap extraction.
        let Ok(own) = image.matrix() else {
            return;
        };
        let full_ctm = then(matrix(own), outer);
        if !full_ctm.iter().all(|v| v.is_finite()) {
            return;
        }
        let size = [
            full_ctm[0].hypot(full_ctm[1]),
            full_ctm[2].hypot(full_ctm[3]),
        ];
        if !size[0].is_finite() || !size[1].is_finite() || size[0] <= 0.0 || size[1] <= 0.0 {
            return;
        }
        let corners =
            [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]].map(|corner| apply(full_ctm, corner));
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for [x, y] in corners {
            if !x.is_finite() || !y.is_finite() {
                return;
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        let mut rotation = (full_ctm[1].atan2(full_ctm[0]).to_degrees()
            - f64::from(frame.rotation))
        .rem_euclid(360.0);
        if rotation > 180.0 {
            rotation -= 360.0;
        }
        if rotation.abs() < 1e-6 {
            rotation = 0.0;
        }
        let Ok(bitmap) = image
            .get_processed_image(document)
            .or_else(|_| image.get_raw_image())
        else {
            return;
        };
        let key: [u8; 32] = Sha256::new()
            .chain_update(bitmap.width().to_le_bytes())
            .chain_update(bitmap.height().to_le_bytes())
            .chain_update([color_tag(bitmap.color())])
            .chain_update(bitmap.as_bytes())
            .finalize()
            .into();
        let bytes = if let Some(cached) = budget.png_cache.get(&key) {
            if budget.image_bytes.saturating_add(cached.len()) > MAX_IMAGE_BYTES {
                return;
            }
            Arc::clone(cached)
        } else {
            let mut png = std::io::Cursor::new(Vec::new());
            if bitmap.write_to(&mut png, image::ImageFormat::Png).is_err() {
                return;
            }
            let encoded: Arc<[u8]> = Arc::from(png.into_inner());
            if budget.image_bytes.saturating_add(encoded.len()) > MAX_IMAGE_BYTES {
                return;
            }
            budget.png_cache.insert(key, Arc::clone(&encoded));
            encoded
        };
        budget.images += 1;
        budget.image_bytes += bytes.len();
        images.push(Image {
            ext: "png",
            bytes,
            rect: frame.rect([min_x, min_y, max_x, max_y]),
            size,
            rotation,
        });
    } else if let Some(form) = object.as_x_object_form_object() {
        if depth >= MAX_FORM_DEPTH {
            return;
        }
        let Ok(own) = form.matrix() else {
            return;
        };
        let ctm = then(matrix(own), outer);
        if !ctm.iter().all(|v| v.is_finite()) {
            return;
        }
        for index in 0..form.len() {
            if budget.images >= MAX_IMAGES || *object_budget == 0 {
                break;
            }
            if let Ok(child) = form.get(index) {
                collect_images(
                    document,
                    &child,
                    ctm,
                    depth + 1,
                    frame,
                    budget,
                    object_budget,
                    images,
                );
            }
        }
    }
}

/// Detects a uniform solid/composited full-page background painted before any visible foreground
/// content. Returns `None` for white (`[255, 255, 255]`) or when no full-page background exists.
fn page_background(page: &PdfPage<'_>, frame: Frame) -> Option<[f64; 3]> {
    let (disp_w, disp_h) = frame.displayed_size();
    if !disp_w.is_finite() || !disp_h.is_finite() || disp_w <= 0.0 || disp_h <= 0.0 {
        return None;
    }
    let tol = (disp_w.min(disp_h) * 0.02).clamp(2.0, 12.0);
    let mut bg: Option<[f64; 3]> = None;
    let mut object_budget = MAX_BG_SCAN_OBJECTS;
    for object in page.objects().iter() {
        if scan_background_object(
            &object,
            IDENTITY,
            0,
            frame,
            (disp_w, disp_h),
            tol,
            &mut object_budget,
            &mut bg,
        )
        .is_break()
        {
            break;
        }
    }
    bg.filter(|color| writers::rgb8(*color) != [255, 255, 255])
}

#[allow(clippy::too_many_arguments)]
fn scan_background_object(
    object: &PdfPageObject<'_>,
    outer: Matrix,
    depth: usize,
    frame: Frame,
    displayed: (f64, f64),
    tol: f64,
    object_budget: &mut usize,
    bg: &mut Option<[f64; 3]>,
) -> ControlFlow<()> {
    if *object_budget == 0 {
        return ControlFlow::Break(());
    }
    *object_budget -= 1;

    if let Some(path) = object.as_path_object() {
        let fill_mode = path.fill_mode().unwrap_or(PdfPathFillMode::None);
        let has_visible_stroke = path.is_stroked().unwrap_or(false)
            && path.stroke_color().map_or(true, |color| color.alpha() > 0);
        if matches!(fill_mode, PdfPathFillMode::None) {
            return if has_visible_stroke {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            };
        }
        let Ok(fill_color) = path.fill_color() else {
            return ControlFlow::Break(());
        };
        if fill_color.alpha() == 0 {
            return if has_visible_stroke {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            };
        }
        if !clip_covers_page(object.get_clip_path(), outer, frame, displayed, tol)
            || !is_full_page_rect(path, outer, frame, displayed, tol)
        {
            return ControlFlow::Break(());
        }
        let fg = [fill_color.red(), fill_color.green(), fill_color.blue()]
            .map(|channel| f64::from(channel) / 255.0);
        let alpha = fill_color.alpha();
        *bg = Some(if alpha == 255 {
            fg
        } else {
            let base = bg.unwrap_or([1.0; 3]);
            let a = f64::from(alpha) / 255.0;
            [0, 1, 2].map(|i| a * fg[i] + (1.0 - a) * base[i])
        });
        return if has_visible_stroke {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        };
    }

    if let Some(form) = object.as_x_object_form_object() {
        if form.is_empty() {
            return ControlFlow::Continue(());
        }
        if depth >= MAX_FORM_DEPTH {
            return ControlFlow::Break(());
        }
        if !clip_covers_page(object.get_clip_path(), outer, frame, displayed, tol) {
            return ControlFlow::Break(());
        }
        let Ok(own) = form.matrix() else {
            return ControlFlow::Break(());
        };
        let ctm = then(matrix(own), outer);
        if !ctm.iter().all(|v| v.is_finite()) {
            return ControlFlow::Break(());
        }
        for index in 0..form.len() {
            let Ok(child) = form.get(index) else {
                return ControlFlow::Break(());
            };
            if scan_background_object(
                &child,
                ctm,
                depth + 1,
                frame,
                displayed,
                tol,
                object_budget,
                bg,
            )
            .is_break()
            {
                return ControlFlow::Break(());
            }
        }
        return ControlFlow::Continue(());
    }

    if let Some(text) = object.as_text_object() {
        if text.render_mode() == PdfPageTextRenderMode::Invisible {
            return ControlFlow::Continue(());
        }
        return ControlFlow::Break(());
    }

    // Images, shadings, and unsupported objects are visible foreground (or non-solid).
    ControlFlow::Break(())
}

/// Checks that every clipping path attached to an object covers the displayed page within `tol`.
fn clip_covers_page(
    clip: Option<PdfClipPath<'_>>,
    outer: Matrix,
    frame: Frame,
    (disp_w, disp_h): (f64, f64),
    tol: f64,
) -> bool {
    let Some(clip) = clip else {
        return true;
    };
    let count = clip.len();
    // PDFium returns -1 from FPDFClipPath_CountPaths when an object has no clip path
    // (`!HasRef()`), which pdfium-render casts to `u16::MAX`.
    if count == 0 || count == u16::MAX {
        return true;
    }
    for path in clip.iter() {
        let len = path.len();
        if len == 0 {
            return false;
        }
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        );
        for index in 0..len {
            let Ok(segment) = path.get(index) else {
                return false;
            };
            let (sx, sy) = segment.point();
            let [px, py] = apply(outer, [f64::from(sx.value), f64::from(sy.value)]);
            if !px.is_finite() || !py.is_finite() {
                return false;
            }
            let (dx, dy) = frame.point(px, py);
            min_x = min_x.min(dx);
            min_y = min_y.min(dy);
            max_x = max_x.max(dx);
            max_y = max_y.max(dy);
        }
        if !(min_x <= tol && min_y <= tol && max_x >= disp_w - tol && max_y >= disp_h - tol) {
            return false;
        }
    }
    true
}

/// Checks that `path` is a single closed axis-aligned rectangle covering `[0, 0, disp_w, disp_h]`
/// within `tol` in displayed page space.
fn is_full_page_rect(
    path: &PdfPagePathObject<'_>,
    outer: Matrix,
    frame: Frame,
    (disp_w, disp_h): (f64, f64),
    tol: f64,
) -> bool {
    let Ok(own) = path.matrix() else {
        return false;
    };
    let ctm = then(matrix(own), outer);
    if !ctm.iter().all(|v| v.is_finite()) {
        return false;
    }
    let segments = path.segments();
    let count = segments.len();
    if !(4..=MAX_BG_PATH_SEGMENTS).contains(&count) {
        return false;
    }
    let mut move_tos = 0usize;
    let mut points: Vec<[f64; 2]> = Vec::with_capacity(6);
    for index in 0..count {
        let Ok(segment) = segments.get(index) else {
            return false;
        };
        let (sx, sy) = segment.point();
        let [px, py] = apply(ctm, [f64::from(sx.value), f64::from(sy.value)]);
        if !px.is_finite() || !py.is_finite() {
            return false;
        }
        let (dx, dy) = frame.point(px, py);
        let pt = [dx, dy];
        match segment.segment_type() {
            PdfPathSegmentType::MoveTo => {
                move_tos += 1;
                if move_tos > 1 {
                    return false;
                }
                points.push(pt);
            }
            PdfPathSegmentType::LineTo => {
                let Some(&prev) = points.last() else {
                    return false;
                };
                if (pt[0] - prev[0]).hypot(pt[1] - prev[1]) > 1e-3 {
                    points.push(pt);
                }
            }
            PdfPathSegmentType::BezierTo | PdfPathSegmentType::Unknown => return false,
        }
    }
    if move_tos != 1 {
        return false;
    }
    if points.len() > 1
        && (points[0][0] - points[points.len() - 1][0])
            .hypot(points[0][1] - points[points.len() - 1][1])
            <= 1e-3
    {
        points.pop();
    }
    if points.len() != 4 {
        return false;
    }
    let mut horizontal = [false; 4];
    for i in 0..4 {
        let a = points[i];
        let b = points[(i + 1) % 4];
        let dx = (b[0] - a[0]).abs();
        let dy = (b[1] - a[1]).abs();
        if dy <= 0.5 && dx > 0.5 {
            horizontal[i] = true;
        } else if dx <= 0.5 && dy > 0.5 {
            horizontal[i] = false;
        } else {
            return false;
        }
    }
    if horizontal[0] == horizontal[1]
        || horizontal[1] == horizontal[2]
        || horizontal[2] == horizontal[3]
    {
        return false;
    }
    let min_x = points.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let min_y = points.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_x = points
        .iter()
        .map(|p| p[0])
        .fold(f64::NEG_INFINITY, f64::max);
    let max_y = points
        .iter()
        .map(|p| p[1])
        .fold(f64::NEG_INFINITY, f64::max);
    min_x <= tol && min_y <= tol && max_x >= disp_w - tol && max_y >= disp_h - tol
}

/// Test PDF'i: kalın 20 pt bir başlık, iki satırlık 11 pt bir paragraf ve 2×2 piksellik bir
/// görüntü (sayfada 100×50 pt, (72, 500)'de).
#[cfg(test)]
pub(crate) fn sample_pdf(rotate: i64) -> Vec<u8> {
    use lopdf::content::{Content, Operation};
    use lopdf::{dictionary, Document, Object, Stream, StringFormat};

    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font = |name: &str| dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => name.to_string() };
    let regular = document.add_object(font("Helvetica"));
    let bold = document.add_object(font("Helvetica-Bold"));
    let image = document.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2,
            "Height" => 2,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255],
    ));
    let text = |font: &str, size: i64, y: i64, value: &str| {
        vec![
            Operation::new("BT", vec![]),
            Operation::new(
                "Tf",
                vec![Object::Name(font.as_bytes().to_vec()), size.into()],
            ),
            Operation::new("Td", vec![72.into(), y.into()]),
            Operation::new(
                "Tj",
                vec![Object::String(
                    value.as_bytes().to_vec(),
                    StringFormat::Literal,
                )],
            ),
            Operation::new("ET", vec![]),
        ]
    };
    let mut operations = Vec::new();
    operations.extend(text("F2", 20, 720, "Quarterly Report"));
    operations.extend(text("F1", 11, 690, "This is the first line and"));
    operations.extend(text("F1", 11, 677, "this is the second line."));
    operations.extend([
        Operation::new("q", vec![]),
        Operation::new(
            "cm",
            vec![
                100.into(),
                0.into(),
                0.into(),
                50.into(),
                72.into(),
                500.into(),
            ],
        ),
        Operation::new("Do", vec![Object::Name(b"Im1".to_vec())]),
        Operation::new("Q", vec![]),
    ]);
    let content = document.add_object(Stream::new(
        dictionary! {},
        Content { operations }.encode().unwrap(),
    ));
    let page = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Rotate" => rotate,
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => regular, "F2" => bold },
            "XObject" => dictionary! { "Im1" => image },
        },
        "Contents" => content,
    });
    document.objects.insert(
        pages_id,
        Object::Dictionary(
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
        ),
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    document.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    const UPRIGHT: Style = Style {
        size: 12.0,
        bold: false,
        italic: false,
        color: [0.0; 3],
        rotation: 0.0,
    };

    fn line(text: &str, y: f64, style: Style) -> Segment {
        Segment {
            text: text.into(),
            rect: [72.0, y, 72.0 + 6.0 * text.len() as f64, y + 12.0],
            style,
            starts_line: true,
            ends_line: true,
            space_before: false,
            space_after: false,
        }
    }

    fn sample_pages(rotate: i64) -> Vec<Page> {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let bytes = sample_pdf(rotate);
        let document = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
        read_pages(&pdfium, &document, &[0], true).unwrap()
    }

    #[test]
    fn pdfium_reads_headings_paragraphs_and_images() {
        let pages = sample_pages(0);
        let page = &pages[0];
        assert_eq!((page.width, page.height), (612.0, 792.0));
        let got: Vec<_> = page
            .blocks
            .iter()
            .map(|b| (b.text.as_str(), b.size, b.bold))
            .collect();
        assert_eq!(
            got,
            [
                ("Quarterly Report", 20.0, true),
                (
                    "This is the first line and this is the second line.",
                    11.0,
                    false
                ),
            ]
        );
        assert_eq!(page.images.len(), 1);
        let image = &page.images[0];
        assert_eq!(image.rect, [72.0, 500.0, 172.0, 550.0]);
        assert_eq!(image.size, [100.0, 50.0]);
        assert!(image.bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn exports_are_word_powerpoint_html_and_rtf() {
        let pages = sample_pages(0);
        let docx = write(&pages, DocumentExportFormat::Docx, "Rapor");
        let document = writers::tests::part(&docx, "word/document.xml");
        assert!(
            document.contains("<w:pStyle w:val=\"Heading1\"/>"),
            "{document}"
        );
        assert!(document.contains("This is the first line and this is the second line."));
        assert!(docx
            .windows(b"word/media/image1.png".len())
            .any(|w| w == b"word/media/image1.png"));
        let slide = writers::tests::part(
            &write(&pages, DocumentExportFormat::Pptx, "Rapor"),
            "ppt/slides/slide1.xml",
        );
        assert!(slide.contains("Quarterly Report"), "{slide}");
        let html = String::from_utf8(write(&pages, DocumentExportFormat::Html, "Rapor")).unwrap();
        assert!(
            html.contains("<title>Rapor</title>") && html.contains("<h1>Quarterly Report</h1>"),
            "{html}"
        );
        assert!(html.contains("data:image/png;base64,"));
        let rtf = String::from_utf8(write(&pages, DocumentExportFormat::Rtf, "Rapor")).unwrap();
        assert!(
            rtf.starts_with("{\\rtf1") && rtf.contains("\\b Quarterly Report"),
            "{rtf}"
        );
    }

    #[test]
    fn rotated_pages_are_exported_as_displayed() {
        let pages = sample_pages(90);
        let page = &pages[0];
        assert_eq!((page.width, page.height), (792.0, 612.0));
        assert_eq!(page.images[0].rect, [500.0, 440.0, 550.0, 540.0]);
        // The text reads top to bottom on the displayed page, so it is rotated there.
        assert!(
            page.blocks.iter().all(|b| b.rotation == -90.0),
            "{:?}",
            page.blocks
        );
    }

    #[test]
    fn rotated_frames_map_page_space_to_the_displayed_page() {
        let frame = |rotation| Frame {
            left: 10.0,
            bottom: 20.0,
            width: 100.0,
            height: 200.0,
            rotation,
        };
        // The page's top-left corner, (10, 220).
        assert_eq!(frame(0).point(10.0, 220.0), (0.0, 200.0));
        assert_eq!(frame(90).point(10.0, 220.0), (200.0, 100.0));
        assert_eq!(frame(180).point(10.0, 220.0), (100.0, 0.0));
        assert_eq!(frame(270).point(10.0, 220.0), (0.0, 0.0));
        assert_eq!(frame(90).displayed_size(), (200.0, 100.0));
        assert_eq!(
            frame(90).rect([10.0, 20.0, 20.0, 40.0]),
            [0.0, 90.0, 20.0, 100.0]
        );
    }

    #[test]
    fn whole_lines_in_one_style_join_into_paragraphs() {
        let heading = Style {
            size: 20.0,
            bold: true,
            ..UPRIGHT
        };
        let blocks = paragraphs(vec![
            Segment {
                rect: [72.0, 700.0, 300.0, 720.0],
                ..line("Başlık", 700.0, heading)
            },
            line("The first line of a para-", 680.0, UPRIGHT),
            line("graph goes on here.", 666.0, UPRIGHT),
            line("Far below: a new one.", 600.0, UPRIGHT),
        ]);
        let got: Vec<_> = blocks.iter().map(|b| (b.text.as_str(), b.bold)).collect();
        assert_eq!(
            got,
            [
                ("Başlık", true),
                ("The first line of a paragraph goes on here.", false),
                ("Far below: a new one.", false),
            ]
        );
        assert_eq!(blocks[1].rect[1], 666.0);
    }

    #[test]
    fn a_style_change_inside_a_line_is_a_block_of_its_own() {
        let bold = Style {
            bold: true,
            ..UPRIGHT
        };
        let mut start = line("Read the", 700.0, UPRIGHT);
        start.ends_line = false;
        let mut word = line("manual", 700.0, bold);
        word.starts_line = false;
        word.ends_line = false;
        let mut end = line("today.", 700.0, UPRIGHT);
        end.starts_line = false;
        let next = line("Next line.", 686.0, UPRIGHT);
        let blocks = paragraphs(vec![start, word, end, next]);
        let got: Vec<_> = blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(got, ["Read the", "manual", "today.", "Next line."]);
    }

    #[test]
    fn rotated_text_never_joins() {
        let turned = Style {
            rotation: 90.0,
            ..UPRIGHT
        };
        let blocks = paragraphs(vec![line("one", 700.0, turned), line("two", 686.0, turned)]);
        assert_eq!(blocks.len(), 2);
    }

    /// One line set as "Before ", an oblique "Chevron" and " after.": PDFium reads three
    /// styles, so three blocks, and the spaces between them sit outside every block's text.
    /// `sheared` sets "Chevron" in the upright font with a sheared text matrix instead of
    /// Helvetica-Oblique (a synthetic oblique, as JSTOR cover pages set journal titles).
    fn italic_sentence_pdf(sheared: bool) -> Vec<u8> {
        use lopdf::content::{Content, Operation};
        use lopdf::{dictionary, Document, Object, Stream, StringFormat};

        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let font = |name: &str| dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => name.to_string() };
        let regular = document.add_object(font("Helvetica"));
        let oblique = document.add_object(font("Helvetica-Oblique"));
        let show = |font: &str, value: &str| {
            [
                Operation::new(
                    "Tf",
                    vec![Object::Name(font.as_bytes().to_vec()), 11.into()],
                ),
                Operation::new(
                    "Tj",
                    vec![Object::String(
                        value.as_bytes().to_vec(),
                        StringFormat::Literal,
                    )],
                ),
            ]
        };
        let mut operations = vec![
            Operation::new("BT", vec![]),
            Operation::new("Td", vec![72.into(), 700.into()]),
        ];
        operations.extend(show("F1", "Before "));
        if sheared {
            // Helvetica advances: "Before " is 3.224 em, "Chevron" 3.779 em, at 11 pt.
            let at = |shear: f64, x: f64| {
                Operation::new(
                    "Tm",
                    vec![
                        1.into(),
                        0.into(),
                        Object::Real(shear as f32),
                        1.into(),
                        Object::Real(x as f32),
                        700.into(),
                    ],
                )
            };
            operations.push(at(12f64.to_radians().tan(), 72.0 + 3.224 * 11.0));
            operations.extend(show("F1", "Chevron"));
            operations.push(at(0.0, 72.0 + (3.224 + 3.779) * 11.0));
        } else {
            operations.extend(show("F2", "Chevron"));
        }
        operations.extend(show("F1", " after."));
        operations.push(Operation::new("ET", vec![]));
        let content = document.add_object(Stream::new(
            dictionary! {},
            Content { operations }.encode().unwrap(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => regular, "F2" => oblique } },
            "Contents" => content,
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
            ),
        );
        let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    /// PdfCraft #4158 through real PDFium: the italic word stays in its sentence as a run of
    /// its own, and the spaces the source had around it survive into every format.
    #[test]
    fn an_italic_word_keeps_its_sentence_and_spaces() {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let bytes = italic_sentence_pdf(false);
        let document = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
        let pages = read_pages(&pdfium, &document, &[0], true).unwrap();
        let blocks: Vec<_> = pages[0]
            .blocks
            .iter()
            .map(|b| (b.text.as_str(), b.italic, b.space_around))
            .collect();
        assert_eq!(
            blocks,
            [
                ("Before", false, [false, true]),
                ("Chevron", true, [true, true]),
                ("after.", false, [true, false]),
            ]
        );
        let html = String::from_utf8(write(&pages, DocumentExportFormat::Html, "T")).unwrap();
        assert!(
            html.contains("<p>Before <em>Chevron </em>after.</p>"),
            "{html}"
        );
        let md = String::from_utf8(write(&pages, DocumentExportFormat::Markdown, "T")).unwrap();
        assert_eq!(md, "Before *Chevron* after.\n");
        let rtf = String::from_utf8(write(&pages, DocumentExportFormat::Rtf, "T")).unwrap();
        assert!(rtf.contains(" Before {"), "{rtf}");
        assert!(rtf.contains(" Chevron }"), "{rtf}");
        let docx = write(&pages, DocumentExportFormat::Docx, "T");
        let xml = writers::tests::part(&docx, "word/document.xml");
        assert_eq!(xml.matches("<w:p>").count(), 1, "one paragraph: {xml}");
        assert!(
            xml.contains(">Before </w:t>") && xml.contains(">Chevron </w:t>"),
            "{xml}"
        );
    }

    /// A synthetic oblique is a slant, not a rotation: PDFium's char angle reads the sheared
    /// word as turned 12°, which kept it out of its sentence and lost its italic.
    #[test]
    fn a_sheared_italic_word_keeps_its_sentence() {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let bytes = italic_sentence_pdf(true);
        let document = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
        let pages = read_pages(&pdfium, &document, &[0], true).unwrap();
        let blocks: Vec<_> = pages[0]
            .blocks
            .iter()
            .map(|b| (b.text.as_str(), b.italic, b.rotation))
            .collect();
        assert_eq!(
            blocks,
            [
                ("Before", false, 0.0),
                ("Chevron", true, 0.0),
                ("after.", false, 0.0),
            ]
        );
        let md = String::from_utf8(write(&pages, DocumentExportFormat::Markdown, "T")).unwrap();
        assert_eq!(md, "Before *Chevron* after.\n");
    }

    /// RTF and Markdown have no images, so they are not read for them; the other formats still
    /// get them.
    #[test]
    fn formats_without_images_do_not_read_them() {
        let formats = [
            DocumentExportFormat::Docx,
            DocumentExportFormat::Pptx,
            DocumentExportFormat::Html,
            DocumentExportFormat::Rtf,
            DocumentExportFormat::Markdown,
        ];
        let with: Vec<_> = formats.into_iter().filter(|f| f.has_images()).collect();
        assert_eq!(
            with,
            [
                DocumentExportFormat::Docx,
                DocumentExportFormat::Pptx,
                DocumentExportFormat::Html
            ]
        );
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let bytes = sample_pdf(0);
        let document = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
        // One Pdfium at a time: a second instance on this thread would wait on the first's lock.
        let with = read_pages(&pdfium, &document, &[0], true).unwrap();
        let without = read_pages(&pdfium, &document, &[0], false).unwrap();
        assert_eq!(with[0].images.len(), 1);
        assert!(without[0].images.is_empty());
        assert_eq!(without[0].blocks, with[0].blocks);
        let md = export_document(
            &pdfium,
            &document,
            &[0],
            DocumentExportFormat::Markdown,
            "T",
        )
        .unwrap();
        assert_eq!(md, write(&without, DocumentExportFormat::Markdown, "T"));
        let rtf =
            export_document(&pdfium, &document, &[0], DocumentExportFormat::Rtf, "T").unwrap();
        assert_eq!(rtf, write(&without, DocumentExportFormat::Rtf, "T"));
        assert_eq!(
            rtf,
            write(&with, DocumentExportFormat::Rtf, "T"),
            "the RTF writer leaves images out"
        );
    }

    #[test]
    fn markdown_is_named_after_its_extension() {
        assert_eq!(
            serde_json::to_value(DocumentExportFormat::Markdown).unwrap(),
            serde_json::json!("md")
        );
        assert_eq!(DocumentExportFormat::Markdown.extension(), "md");
    }

    fn assert_rect_close(actual: [f64; 4], expected: [f64; 4], label: &str) {
        for i in 0..4 {
            assert!(
                (actual[i] - expected[i]).abs() <= 0.5,
                "{label}: rect[{i}] actual={actual:?} expected={expected:?}"
            );
        }
    }

    fn assert_pair_close(actual: [f64; 2], expected: [f64; 2], label: &str) {
        for i in 0..2 {
            assert!(
                (actual[i] - expected[i]).abs() <= 0.5,
                "{label}: size[{i}] actual={actual:?} expected={expected:?}"
            );
        }
    }

    fn assert_rgb_close(actual: Option<[f64; 3]>, expected: [u8; 3], label: &str) {
        let color = actual.unwrap_or_else(|| panic!("{label}: expected background, got None"));
        let got = writers::rgb8(color);
        for i in 0..3 {
            assert!(
                got[i].abs_diff(expected[i]) <= 1,
                "{label}: rgb8={got:?} expected={expected:?} (raw={color:?})"
            );
        }
    }

    fn make_rgb_image(document: &mut lopdf::Document, rgb: [u8; 3]) -> lopdf::ObjectId {
        use lopdf::{dictionary, Stream};
        let mut pixels = Vec::with_capacity(12);
        for _ in 0..4 {
            pixels.extend_from_slice(&rgb);
        }
        document.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 2,
                "Height" => 2,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            pixels,
        ))
    }

    fn make_form(
        document: &mut lopdf::Document,
        bbox: [f32; 4],
        matrix: Option<[f32; 6]>,
        xobjects: lopdf::Dictionary,
        content: &str,
    ) -> lopdf::ObjectId {
        use lopdf::{dictionary, Object, Stream};
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => bbox.into_iter().map(Object::Real).collect::<Vec<_>>(),
            "Resources" => dictionary! { "XObject" => xobjects },
        };
        if let Some(m) = matrix {
            dict.set(
                "Matrix",
                m.into_iter().map(Object::Real).collect::<Vec<_>>(),
            );
        }
        document.add_object(Stream::new(dict, content.as_bytes().to_vec()))
    }

    fn build_single_page_pdf(
        media_box: [f32; 4],
        crop_box: Option<[f32; 4]>,
        rotate: i64,
        content: &str,
        configure: impl FnOnce(&mut lopdf::Document, &mut lopdf::Dictionary),
    ) -> Vec<u8> {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let font = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let mut resources = dictionary! {
            "Font" => dictionary! { "F1" => font },
        };
        configure(&mut document, &mut resources);
        let content_id =
            document.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
        let mut page_dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => media_box.into_iter().map(Object::Real).collect::<Vec<_>>(),
            "Rotate" => rotate,
            "Resources" => resources,
            "Contents" => content_id,
        };
        if let Some(crop) = crop_box {
            page_dict.set(
                "CropBox",
                crop.into_iter().map(Object::Real).collect::<Vec<_>>(),
            );
        }
        let page = document.add_object(page_dict);
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page.into()],
                "Count" => 1,
            }),
        );
        let catalog = document.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        document.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn form_xobject_images_single_and_nested_flow_to_docx_pptx_html_only() {
        use lopdf::dictionary;
        // Single-level form: page cm translates by (10, 20), form /Matrix scales 2x,
        // image cm places a 30x20 image at (5, 10) -> page rect [20, 40, 80, 80], size [60, 40].
        // Nested 3-level form: page cm (+100, +200), outer /Matrix identity,
        // mid cm (+10, +20) & /Matrix [2 0 0 2 0 0], inner cm (+5, +5) & /Matrix [1 0 0 1 1 2],
        // image cm [10 0 0 15 2 3] -> in mid space: (2+1+5, 3+2+5) = (8, 10), size (10, 15)
        // -> after mid /Matrix (2x): (16, 20), size (20, 30)
        // -> after mid cm (+10, +20): (26, 40)
        // -> after page cm (+100, +200): [126, 240, 146, 270], size [20, 30].
        let pdf_bytes = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "BT /F1 12 Tf 72 720 Td (Form XObject Test) Tj ET \
             q 1 0 0 1 10 20 cm /FmSingle Do Q \
             q 1 0 0 1 100 200 cm /FmOuter Do Q",
            |doc, resources| {
                let img1 = make_rgb_image(doc, [220, 40, 40]);
                let img2 = make_rgb_image(doc, [40, 80, 220]);
                let single = make_form(
                    doc,
                    [0.0, 0.0, 200.0, 200.0],
                    Some([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
                    dictionary! { "Im1" => img1 },
                    "q 30 0 0 20 5 10 cm /Im1 Do Q",
                );
                let inner = make_form(
                    doc,
                    [0.0, 0.0, 200.0, 200.0],
                    Some([1.0, 0.0, 0.0, 1.0, 1.0, 2.0]),
                    dictionary! { "Im2" => img2 },
                    "q 10 0 0 15 2 3 cm /Im2 Do Q",
                );
                let mid = make_form(
                    doc,
                    [0.0, 0.0, 200.0, 200.0],
                    Some([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
                    dictionary! { "FmInner" => inner },
                    "q 1 0 0 1 5 5 cm /FmInner Do Q",
                );
                let outer = make_form(
                    doc,
                    [0.0, 0.0, 400.0, 400.0],
                    None,
                    dictionary! { "FmMid" => mid },
                    "q 1 0 0 1 10 20 cm /FmMid Do Q",
                );
                resources.set(
                    "XObject",
                    dictionary! {
                        "FmSingle" => single,
                        "FmOuter" => outer,
                    },
                );
            },
        );

        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let document = pdfium.load_pdf_from_byte_slice(&pdf_bytes, None).unwrap();
        let pages = read_pages(&pdfium, &document, &[0], true).unwrap();
        assert_eq!(pages[0].images.len(), 2);
        assert_rect_close(
            pages[0].images[0].rect,
            [20.0, 40.0, 80.0, 80.0],
            "single form",
        );
        assert_pair_close(pages[0].images[0].size, [60.0, 40.0], "single form");
        assert_eq!(pages[0].images[0].rotation, 0.0);
        assert!(pages[0].images[0].bytes.starts_with(b"\x89PNG"));

        assert_rect_close(
            pages[0].images[1].rect,
            [126.0, 240.0, 146.0, 270.0],
            "3-level nested form",
        );
        assert_pair_close(pages[0].images[1].size, [20.0, 30.0], "3-level nested form");
        assert_eq!(pages[0].images[1].rotation, 0.0);
        assert!(pages[0].images[1].bytes.starts_with(b"\x89PNG"));

        // DOCX, PPTX, and HTML include both Form XObject images.
        let docx =
            export_document(&pdfium, &document, &[0], DocumentExportFormat::Docx, "T").unwrap();
        assert!(docx
            .windows(b"word/media/image1.png".len())
            .any(|w| w == b"word/media/image1.png"));
        assert!(docx
            .windows(b"word/media/image2.png".len())
            .any(|w| w == b"word/media/image2.png"));

        let pptx =
            export_document(&pdfium, &document, &[0], DocumentExportFormat::Pptx, "T").unwrap();
        let slide = writers::tests::part(&pptx, "ppt/slides/slide1.xml");
        assert_eq!(slide.matches("<p:pic>").count(), 2, "{slide}");
        assert!(pptx
            .windows(b"ppt/media/image2.png".len())
            .any(|w| w == b"ppt/media/image2.png"));

        let html = String::from_utf8(
            export_document(&pdfium, &document, &[0], DocumentExportFormat::Html, "T").unwrap(),
        )
        .unwrap();
        assert_eq!(html.matches("data:image/png;base64,").count(), 2, "{html}");

        // Markdown and RTF omit images completely (and skip image extraction).
        let md = String::from_utf8(
            export_document(
                &pdfium,
                &document,
                &[0],
                DocumentExportFormat::Markdown,
                "T",
            )
            .unwrap(),
        )
        .unwrap();
        assert!(!md.contains("PNG") && !md.contains("![") && md.contains("Form XObject Test"));
        let rtf = String::from_utf8(
            export_document(&pdfium, &document, &[0], DocumentExportFormat::Rtf, "T").unwrap(),
        )
        .unwrap();
        assert!(!rtf.contains("\\pict") && rtf.contains("Form XObject Test"));
    }

    #[test]
    fn form_xobject_images_handle_all_rotations_and_cropbox() {
        use lopdf::dictionary;
        // MediaBox [0, 0, 612, 792], CropBox [50, 40, 550, 740] -> cropped page 500x700.
        // Form placed at page (100, 120) with /Matrix 1x, image cm [80 0 0 40 20 30]
        // -> page-space rect [120, 150, 200, 190], size [80, 40].
        // Cropped coords (u = x - 50, v = y - 40): u in [70, 150], v in [110, 150].
        // Expected displayed rects and rotations for /Rotate 0, 90, 180, 270:
        let cases = [
            (0i64, (500.0, 700.0), [70.0, 110.0, 150.0, 150.0], 0.0),
            (90, (700.0, 500.0), [110.0, 350.0, 150.0, 430.0], -90.0),
            (180, (500.0, 700.0), [350.0, 550.0, 430.0, 590.0], 180.0),
            (270, (700.0, 500.0), [550.0, 70.0, 590.0, 150.0], 90.0),
        ];
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        for (rotate, expected_dim, expected_rect, expected_rot) in cases {
            let pdf_bytes = build_single_page_pdf(
                [0.0, 0.0, 612.0, 792.0],
                Some([50.0, 40.0, 550.0, 740.0]),
                rotate,
                "q 1 0 0 1 100 120 cm /Fm Do Q",
                |doc, resources| {
                    let img = make_rgb_image(doc, [10, 180, 90]);
                    let form = make_form(
                        doc,
                        [0.0, 0.0, 200.0, 200.0],
                        None,
                        dictionary! { "Im" => img },
                        "q 80 0 0 40 20 30 cm /Im Do Q",
                    );
                    resources.set("XObject", dictionary! { "Fm" => form });
                },
            );
            let document = pdfium.load_pdf_from_byte_slice(&pdf_bytes, None).unwrap();
            let pages = read_pages(&pdfium, &document, &[0], true).unwrap();
            assert_eq!(
                (pages[0].width, pages[0].height),
                expected_dim,
                "rotate={rotate}"
            );
            assert_eq!(pages[0].images.len(), 1, "rotate={rotate}");
            assert_rect_close(
                pages[0].images[0].rect,
                expected_rect,
                &format!("rotate={rotate}"),
            );
            assert_pair_close(
                pages[0].images[0].size,
                [80.0, 40.0],
                &format!("rotate={rotate}"),
            );
            assert!(
                (pages[0].images[0].rotation - expected_rot).abs() <= 1e-3,
                "rotate={rotate}: got {} expected {}",
                pages[0].images[0].rotation,
                expected_rot
            );
        }
    }

    #[test]
    fn form_xobject_depth_limit_and_repeated_image_arc_sharing() {
        use lopdf::{dictionary, Document, Object, Stream};
        // Build a 12-level deep chain (depth 1..=12). Put an image at depth 8 (extracted) and
        // an image at depth 9 (skipped by MAX_FORM_DEPTH = 8).
        let deep_pdf = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "/Fm1 Do",
            |doc, resources| {
                let shallow_img = make_rgb_image(doc, [255, 0, 0]);
                let deep_img = make_rgb_image(doc, [0, 0, 255]);
                // Level 12 leaf has deep_img
                let mut child = make_form(
                    doc,
                    [0.0, 0.0, 200.0, 200.0],
                    None,
                    dictionary! { "ImDeep" => deep_img },
                    "q 20 0 0 20 10 10 cm /ImDeep Do Q",
                );
                // Levels 11 down to 1: level 8 also draws shallow_img directly (image visited at depth 8).
                for level in (1..=11).rev() {
                    let mut xobjs = dictionary! { "Next" => child };
                    let mut stream = String::from("/Next Do");
                    if level == MAX_FORM_DEPTH {
                        xobjs.set("ImOk", shallow_img);
                        stream.push_str(" q 30 0 0 30 50 50 cm /ImOk Do Q");
                    }
                    child = make_form(doc, [0.0, 0.0, 200.0, 200.0], None, xobjs, &stream);
                }
                resources.set("XObject", dictionary! { "Fm1" => child });
            },
        );
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let doc = pdfium.load_pdf_from_byte_slice(&deep_pdf, None).unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        assert_eq!(
            pages[0].images.len(),
            1,
            "image at depth MAX_FORM_DEPTH is extracted, deeper image is skipped"
        );
        assert_rect_close(pages[0].images[0].rect, [50.0, 50.0, 80.0, 80.0], "depth 8");

        // Repeated Form XObject across 2 pages shares Arc<[u8]> while counting each placement.
        let mut multi = Document::with_version("1.7");
        let pages_id = multi.new_object_id();
        let logo_img = make_rgb_image(&mut multi, [30, 120, 200]);
        let logo_form = make_form(
            &mut multi,
            [0.0, 0.0, 100.0, 100.0],
            None,
            dictionary! { "Logo" => logo_img },
            "q 40 0 0 20 0 0 cm /Logo Do Q",
        );
        let c1 = multi.add_object(Stream::new(
            dictionary! {},
            b"q 1 0 0 1 10 10 cm /FmLogo Do Q q 1 0 0 1 200 10 cm /FmLogo Do Q".to_vec(),
        ));
        let c2 = multi.add_object(Stream::new(
            dictionary! {},
            b"q 1 0 0 1 50 300 cm /FmLogo Do Q".to_vec(),
        ));
        let p1 = multi.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "FmLogo" => logo_form } },
            "Contents" => c1,
        });
        let p2 = multi.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "FmLogo" => logo_form } },
            "Contents" => c2,
        });
        multi.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![p1.into(), p2.into()],
                "Count" => 2,
            }),
        );
        let catalog = multi.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        multi.trailer.set("Root", catalog);
        let mut multi_bytes = Vec::new();
        multi.save_to(&mut multi_bytes).unwrap();

        let multi_doc = pdfium.load_pdf_from_byte_slice(&multi_bytes, None).unwrap();
        let mut budget = Budget::default();
        let page0 = multi_doc.pages().get(0).unwrap();
        let page1 = multi_doc.pages().get(1).unwrap();
        let imgs0 = page_images(&multi_doc, &page0, frame(&pdfium, &page0), &mut budget);
        let imgs1 = page_images(&multi_doc, &page1, frame(&pdfium, &page1), &mut budget);
        assert_eq!(imgs0.len(), 2);
        assert_eq!(imgs1.len(), 1);
        assert!(Arc::ptr_eq(&imgs0[0].bytes, &imgs0[1].bytes));
        assert!(Arc::ptr_eq(&imgs0[0].bytes, &imgs1[0].bytes));
        assert_eq!(budget.png_cache.len(), 1, "encoded only once");
        assert_eq!(budget.images, 3, "every placement charged to budget.images");
        assert_eq!(
            budget.image_bytes,
            imgs0[0].bytes.len() * 3,
            "every placement charged to budget.image_bytes"
        );
        assert_rect_close(imgs0[0].rect, [10.0, 10.0, 50.0, 30.0], "p1 first");
        assert_rect_close(imgs0[1].rect, [200.0, 10.0, 240.0, 30.0], "p1 second");
        assert_rect_close(imgs1[0].rect, [50.0, 300.0, 90.0, 320.0], "p2 first");
    }

    #[test]
    fn page_background_detects_solid_form_rotated_cropbox_white_reset_alpha_and_black() {
        use lopdf::{dictionary, Object};
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();

        // 1. Direct solid teal background + visible text
        let solid = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "0 0.5 0.5 rg 0 0 612 792 re f 0 0 0 rg BT /F1 12 Tf 72 720 Td (Hello) Tj ET",
            |_, _| {},
        );
        let doc = pdfium.load_pdf_from_byte_slice(&solid, None).unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        assert_rgb_close(pages[0].background, [0, 128, 128], "direct solid");
        // RTF / Markdown path skips background extraction
        let no_img_pages = read_pages(&pdfium, &doc, &[0], false).unwrap();
        assert_eq!(no_img_pages[0].background, None);
        // Verify emitted in DOCX, PPTX, and HTML
        let docx = write(&pages, DocumentExportFormat::Docx, "Solid");
        assert!(writers::tests::part(&docx, "word/document.xml")
            .contains("<w:background w:color=\"008080\"/>"));
        assert!(writers::tests::part(&docx, "word/settings.xml")
            .contains("<w:displayBackgroundShape/>"));
        let pptx = write(&pages, DocumentExportFormat::Pptx, "Solid");
        assert!(writers::tests::part(&pptx, "ppt/slides/slide1.xml")
            .contains("<p:bg><p:bgPr><a:solidFill><a:srgbClr val=\"008080\"/></a:solidFill><a:effectLst/></p:bgPr></p:bg><p:spTree>"));
        let html = String::from_utf8(write(&pages, DocumentExportFormat::Html, "Solid")).unwrap();
        assert!(html.contains("<body style=\"background-color:#008080\">"));

        // 2. Leading Form XObject background + invisible OCR text before it
        let in_form = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "BT /F1 12 Tf 3 Tr 72 720 Td (OCR text) Tj ET /FmBg Do 0 0 0 rg BT /F1 12 Tf 0 Tr 72 680 Td (Visible) Tj ET",
            |doc, resources| {
                let form = make_form(
                    doc,
                    [0.0, 0.0, 306.0, 396.0],
                    Some([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
                    dictionary! {},
                    "0.2 0.4 0.6 rg 0 0 306 396 re f",
                );
                resources.set("XObject", dictionary! { "FmBg" => form });
            },
        );
        let doc = pdfium.load_pdf_from_byte_slice(&in_form, None).unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        assert_rgb_close(pages[0].background, [51, 102, 153], "leading form + OCR");

        // 3. /Rotate 90 + offset CropBox
        let rotated_crop = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            Some([50.0, 40.0, 550.0, 740.0]),
            90,
            "0.8 0.9 0.2 rg 50 40 500 700 re f 0 0 0 rg BT /F1 12 Tf 100 100 Td (Rot) Tj ET",
            |_, _| {},
        );
        let doc = pdfium
            .load_pdf_from_byte_slice(&rotated_crop, None)
            .unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        assert_rgb_close(pages[0].background, [204, 230, 51], "rotate 90 + cropbox");

        // 4. White reset rectangle followed by colored background -> colored
        let white_then_color = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "1 1 1 rg 0 0 612 792 re f 0.1 0.2 0.3 rg 0 0 612 792 re f BT /F1 12 Tf 72 720 Td (Hi) Tj ET",
            |_, _| {},
        );
        let doc = pdfium
            .load_pdf_from_byte_slice(&white_then_color, None)
            .unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        assert_rgb_close(pages[0].background, [26, 51, 77], "white reset then color");

        // 5. White background alone (and colored followed by white reset) -> None
        for (label, stream) in [
            (
                "white alone",
                "1 1 1 rg 0 0 612 792 re f 0 0 0 rg BT /F1 12 Tf 72 720 Td (Hi) Tj ET",
            ),
            (
                "color then white reset",
                "0.5 0 0 rg 0 0 612 792 re f 1 1 1 rg 0 0 612 792 re f 0 0 0 rg BT /F1 12 Tf 72 720 Td (Hi) Tj ET",
            ),
        ] {
            let bytes = build_single_page_pdf([0.0, 0.0, 612.0, 792.0], None, 0, stream, |_, _| {});
            let doc = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
            let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
            assert_eq!(pages[0].background, None, "{label}");
        }

        // 6. Semi-transparent fill (50% red over default white -> [255, 128, 128])
        let alpha_pdf = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "q /GS50 gs 1 0 0 rg 0 0 612 792 re f Q 0 0 0 rg BT /F1 12 Tf 72 720 Td (Hi) Tj ET",
            |doc, resources| {
                let gs = doc.add_object(dictionary! {
                    "Type" => "ExtGState",
                    "ca" => Object::Real(0.5),
                });
                resources.set("ExtGState", dictionary! { "GS50" => gs });
            },
        );
        let doc = pdfium.load_pdf_from_byte_slice(&alpha_pdf, None).unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        assert_rgb_close(pages[0].background, [255, 128, 128], "semi-transparent red");

        // 6b. Semi-transparent 50% red composited over prior opaque blue -> [128, 0, 128]
        let stacked_alpha_pdf = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "0 0 1 rg 0 0 612 792 re f q /GS50 gs 1 0 0 rg 0 0 612 792 re f Q",
            |doc, resources| {
                let gs = doc.add_object(dictionary! {
                    "Type" => "ExtGState",
                    "ca" => Object::Real(0.5),
                });
                resources.set("ExtGState", dictionary! { "GS50" => gs });
            },
        );
        let doc = pdfium
            .load_pdf_from_byte_slice(&stacked_alpha_pdf, None)
            .unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        assert_rgb_close(
            pages[0].background,
            [128, 0, 128],
            "semi-transparent red over blue",
        );

        // 7. Black background ([0, 0, 0]) -> preserved as "000000" in DOCX, PPTX, HTML
        let black_pdf = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "0 0 0 rg 0 0 612 792 re f 1 1 1 rg BT /F1 12 Tf 72 720 Td (Dark slide) Tj ET",
            |_, _| {},
        );
        let doc = pdfium.load_pdf_from_byte_slice(&black_pdf, None).unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        assert_rgb_close(pages[0].background, [0, 0, 0], "black background");
        let docx = write(&pages, DocumentExportFormat::Docx, "Dark");
        assert!(writers::tests::part(&docx, "word/document.xml")
            .contains("<w:background w:color=\"000000\"/>"));
        let pptx = write(&pages, DocumentExportFormat::Pptx, "Dark");
        assert!(writers::tests::part(&pptx, "ppt/slides/slide1.xml")
            .contains("<a:srgbClr val=\"000000\"/>"));
        let html = String::from_utf8(write(&pages, DocumentExportFormat::Html, "Dark")).unwrap();
        assert!(html.contains("<body style=\"background-color:#000000\">"));
    }

    #[test]
    fn page_background_detects_page_marks_background() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("marked.pdf");
        std::fs::write(&pdf_path, sample_pdf(0)).unwrap();

        let op = crate::page_marks::PageMarkOp::Background {
            spec: crate::page_marks::BackgroundSpec {
                color: "#224466".into(),
                opacity: 0.5,
            },
            replace: true,
        };
        crate::page_marks::add_page_marks_report(
            pdf_path.to_string_lossy().into_owned(),
            op,
            vec![0],
            None,
        )
        .unwrap();

        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let bytes = std::fs::read(&pdf_path).unwrap();
        let doc = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
        let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
        // 50% #224466 (34, 68, 102) over white (255, 255, 255) -> (145, 162, 179)
        assert_rgb_close(pages[0].background, [145, 162, 179], "page_marks 50% bg");
        let pptx = write(&pages, DocumentExportFormat::Pptx, "Marked");
        assert!(writers::tests::part(&pptx, "ppt/slides/slide1.xml").contains("<p:bg>"));
    }

    #[test]
    fn page_background_rejects_false_positives() {
        use lopdf::{dictionary, Object};
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();

        let simple_cases: &[(&str, &str)] = &[
            (
                "partial header banner",
                "0.1 0.3 0.6 rg 0 700 612 92 re f 0 0 0 rg BT /F1 12 Tf 72 600 Td (Body) Tj ET",
            ),
            (
                "inset box outside tolerance",
                "0.1 0.3 0.6 rg 30 30 552 732 re f",
            ),
            (
                "stroke-only page border",
                "0.1 0.3 0.6 RG 2 w 0 0 612 792 re S",
            ),
            (
                "filled triangle",
                "0.1 0.3 0.6 rg 0 0 m 612 0 l 306 792 l h f",
            ),
            (
                "filled bezier curve",
                "0.1 0.3 0.6 rg 0 0 m 612 0 l 612 792 306 792 0 792 c h f",
            ),
            (
                "rectangle with hole (two subpaths)",
                "0.1 0.3 0.6 rg 0 0 612 792 re 100 100 200 200 re f*",
            ),
            (
                "full-page fill clipped to small box",
                "q 50 50 150 150 re W n 0.1 0.3 0.6 rg 0 0 612 792 re f Q",
            ),
            (
                "foreground text followed by full-page overlay",
                "0 0 0 rg BT /F1 12 Tf 72 720 Td (Foreground) Tj ET 0.9 0.1 0.1 rg 0 0 612 792 re f",
            ),
        ];
        for &(label, stream) in simple_cases {
            let bytes = build_single_page_pdf([0.0, 0.0, 612.0, 792.0], None, 0, stream, |_, _| {});
            let doc = pdfium.load_pdf_from_byte_slice(&bytes, None).unwrap();
            let pages = read_pages(&pdfium, &doc, &[0], true).unwrap();
            assert_eq!(pages[0].background, None, "false positive: {label}");
        }

        // Clipped Form XObject containing a full-page fill must be rejected.
        let clipped_form = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "q 50 50 150 150 re W n /Fm Do Q",
            |doc, resources| {
                let form = make_form(
                    doc,
                    [0.0, 0.0, 612.0, 792.0],
                    None,
                    dictionary! {},
                    "0.2 0.5 0.7 rg 0 0 612 792 re f",
                );
                resources.set("XObject", dictionary! { "Fm" => form });
            },
        );
        let doc = pdfium
            .load_pdf_from_byte_slice(&clipped_form, None)
            .unwrap();
        assert_eq!(
            read_pages(&pdfium, &doc, &[0], true).unwrap()[0].background,
            None,
            "clipped Form XObject must be rejected"
        );

        // Form XObject with a small /BBox containing a full-page fill must also be rejected
        // because PDF clips Form XObject rendering to its /BBox.
        let small_bbox_form = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "/Fm Do",
            |doc, resources| {
                let form = make_form(
                    doc,
                    [50.0, 50.0, 200.0, 200.0],
                    None,
                    dictionary! {},
                    "0.2 0.5 0.7 rg 0 0 612 792 re f",
                );
                resources.set("XObject", dictionary! { "Fm" => form });
            },
        );
        let doc = pdfium
            .load_pdf_from_byte_slice(&small_bbox_form, None)
            .unwrap();
        assert_eq!(
            read_pages(&pdfium, &doc, &[0], true).unwrap()[0].background,
            None,
            "Form XObject clipped by small /BBox must be rejected"
        );

        // Form XObject with a small `W n` clip inside the form stream must also be rejected.
        let inner_clipped_form = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "/Fm Do",
            |doc, resources| {
                let form = make_form(
                    doc,
                    [0.0, 0.0, 306.0, 396.0],
                    Some([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
                    dictionary! {},
                    "q 0 0 50 50 re W n 0.2 0.5 0.7 rg 0 0 306 396 re f Q",
                );
                resources.set("XObject", dictionary! { "Fm" => form });
            },
        );
        let doc = pdfium
            .load_pdf_from_byte_slice(&inner_clipped_form, None)
            .unwrap();
        assert_eq!(
            read_pages(&pdfium, &doc, &[0], true).unwrap()[0].background,
            None,
            "Form XObject with small inner W n clip must be rejected"
        );

        // Foreground image followed by semi-transparent full-page overlay must be rejected.
        let img_then_overlay = build_single_page_pdf(
            [0.0, 0.0, 612.0, 792.0],
            None,
            0,
            "q 100 0 0 100 50 50 cm /Im1 Do Q q /GS50 gs 0 0 1 rg 0 0 612 792 re f Q",
            |doc, resources| {
                let img = make_rgb_image(doc, [20, 200, 20]);
                let gs = doc.add_object(dictionary! {
                    "Type" => "ExtGState",
                    "ca" => Object::Real(0.5),
                });
                resources.set("XObject", dictionary! { "Im1" => img });
                resources.set("ExtGState", dictionary! { "GS50" => gs });
            },
        );
        let doc = pdfium
            .load_pdf_from_byte_slice(&img_then_overlay, None)
            .unwrap();
        assert_eq!(
            read_pages(&pdfium, &doc, &[0], true).unwrap()[0].background,
            None,
            "overlay after foreground image must be rejected"
        );
    }

    #[test]
    fn multipage_distinct_backgrounds_emit_per_format_and_pass_external_zip_check() {
        use lopdf::{dictionary, Document, Object, Stream};
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let img = make_rgb_image(&mut doc, [200, 100, 50]);
        let form = make_form(
            &mut doc,
            [0.0, 0.0, 100.0, 100.0],
            None,
            dictionary! { "Im" => img },
            "q 60 0 0 40 10 10 cm /Im Do Q",
        );

        let page_streams = [
            "0 0.5 0.5 rg 0 0 612 792 re f 0 0 0 rg BT /F1 18 Tf 72 720 Td (Page One Teal) Tj ET q 1 0 0 1 72 500 cm /Fm Do Q",
            "0 0 0 rg BT /F1 12 Tf 72 720 Td (Page Two Plain) Tj ET",
            "0 0 0 rg 0 0 612 792 re f 1 1 1 rg BT /F1 12 Tf 72 720 Td (Page Three Dark) Tj ET",
        ];
        let mut kids = Vec::new();
        for stream in page_streams {
            let cid = doc.add_object(Stream::new(dictionary! {}, stream.as_bytes().to_vec()));
            let pid = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! { "F1" => font },
                    "XObject" => dictionary! { "Fm" => form },
                },
                "Contents" => cid,
            });
            kids.push(pid.into());
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => 3,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut pdf_bytes = Vec::new();
        doc.save_to(&mut pdf_bytes).unwrap();

        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let pdf_doc = pdfium.load_pdf_from_byte_slice(&pdf_bytes, None).unwrap();

        let docx = export_document(
            &pdfium,
            &pdf_doc,
            &[0, 1, 2],
            DocumentExportFormat::Docx,
            "Multi",
        )
        .unwrap();
        let pptx = export_document(
            &pdfium,
            &pdf_doc,
            &[0, 1, 2],
            DocumentExportFormat::Pptx,
            "Multi",
        )
        .unwrap();
        let html = String::from_utf8(
            export_document(
                &pdfium,
                &pdf_doc,
                &[0, 1, 2],
                DocumentExportFormat::Html,
                "Multi",
            )
            .unwrap(),
        )
        .unwrap();

        // DOCX must NOT emit <w:background> when page backgrounds differ.
        assert!(!writers::tests::part(&docx, "word/document.xml").contains("<w:background"));
        assert!(!docx
            .windows(b"word/settings.xml".len())
            .any(|w| w == b"word/settings.xml"));

        // PPTX emits per-slide <p:bg> independently.
        assert!(writers::tests::part(&pptx, "ppt/slides/slide1.xml")
            .contains("<p:bg><p:bgPr><a:solidFill><a:srgbClr val=\"008080\"/></a:solidFill><a:effectLst/></p:bgPr></p:bg><p:spTree>"));
        assert!(!writers::tests::part(&pptx, "ppt/slides/slide2.xml").contains("<p:bg>"));
        assert!(writers::tests::part(&pptx, "ppt/slides/slide3.xml")
            .contains("<p:bg><p:bgPr><a:solidFill><a:srgbClr val=\"000000\"/></a:solidFill><a:effectLst/></p:bgPr></p:bg><p:spTree>"));

        // HTML uses plain <body> with per-page <section> wrappers and <hr> separators.
        assert!(html.contains("\n<body>\n"), "{html}");
        assert!(
            html.contains("<section style=\"background-color:#008080;padding:1em 1.5em\">\n"),
            "{html}"
        );
        assert!(html.contains("<section>\n"), "{html}");
        assert!(
            html.contains("<section style=\"background-color:#000000;padding:1em 1.5em\">\n"),
            "{html}"
        );
        assert_eq!(html.matches("<hr>").count(), 2, "{html}");

        // Verify ZIP methods on real generated DOCX and PPTX: XML deflated (8), PNG stored (0).
        let check_zip_methods = |archive: &[u8], label: &str| {
            let at = |i: usize, n: usize| {
                archive[i..i + n]
                    .iter()
                    .rev()
                    .fold(0usize, |v, b| v << 8 | *b as usize)
            };
            let mut i = 0;
            let mut deflated_xml = 0usize;
            let mut stored_png = 0usize;
            let mut xml_raw_bytes = 0usize;
            let mut xml_comp_bytes = 0usize;
            while archive[i..].starts_with(b"PK\x03\x04") {
                let (method, comp, raw, name_len, extra) = (
                    at(i + 8, 2),
                    at(i + 18, 4),
                    at(i + 22, 4),
                    at(i + 26, 2),
                    at(i + 28, 2),
                );
                let name = std::str::from_utf8(&archive[i + 30..i + 30 + name_len]).unwrap();
                if name.ends_with(".png") {
                    assert_eq!(method, 0, "{label}: {name} must stay stored");
                    stored_png += 1;
                } else if name.ends_with(".xml") {
                    assert_eq!(method, 8, "{label}: {name} should be deflated");
                    deflated_xml += 1;
                    xml_raw_bytes += raw;
                    xml_comp_bytes += comp;
                }
                i = i + 30 + name_len + extra + comp;
            }
            assert!(deflated_xml >= 4, "{label}: expected deflated XML parts");
            assert_eq!(stored_png, 1, "{label}: expected 1 stored PNG");
            assert!(
                xml_comp_bytes * 2 < xml_raw_bytes,
                "{label}: expected >50% XML deflate savings (comp={xml_comp_bytes}, raw={xml_raw_bytes})"
            );
            (xml_comp_bytes, xml_raw_bytes)
        };
        let (docx_comp, docx_raw) = check_zip_methods(&docx, "docx");
        let (pptx_comp, pptx_raw) = check_zip_methods(&pptx, "pptx");
        eprintln!(
            "ZIP XML compression: docx {docx_comp}/{docx_raw} bytes ({:.1}% saved), pptx {pptx_comp}/{pptx_raw} bytes ({:.1}% saved)",
            100.0 * (1.0 - docx_comp as f64 / docx_raw as f64),
            100.0 * (1.0 - pptx_comp as f64 / pptx_raw as f64),
        );

        // External zip integrity check using `python3 -m zipfile -t`.
        let dir = tempfile::tempdir().unwrap();
        let docx_path = dir.path().join("out.docx");
        let pptx_path = dir.path().join("out.pptx");
        std::fs::write(&docx_path, &docx).unwrap();
        std::fs::write(&pptx_path, &pptx).unwrap();
        for path in [&docx_path, &pptx_path] {
            let output = std::process::Command::new("python3")
                .args(["-m", "zipfile", "-t"])
                .arg(path)
                .output()
                .expect("python3 must be available to verify ZIP integrity");
            assert!(
                output.status.success(),
                "python3 -m zipfile -t failed for {}: stdout={} stderr={}",
                path.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}
