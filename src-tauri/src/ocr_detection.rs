//! PDFium tabanlı taranmış sayfa sınıflandırması.
//!
//! Yalnız job worker'da çalışır; hem `detect_scanned_pages` hem de
//! `searchable_pdf::plan` bu tek kaynağa dayanır, böylece "taranmış sayfa"
//! banner'ı ile "aranabilir PDF" sayfa seçimi her sayfada birebir tutarlıdır.
//!
//! Heuristik yalnızca ham karakter uzunluğuna (`< 20`) bakmaz:
//! - Sayfanın görünür çerçevesini (`PageFrame::of_page`, `/CropBox ∩ /MediaBox`
//!   ve `/Rotate` 0/90/180/270) kullanır.
//! - Sayfa nesneleri ile iç içe Form XObject'lerdeki görsellerin birikimli CTM
//!   altındaki kutularını görünür çerçeveye kırpıp üst üste binmeleri çift
//!   saymadan birleşim alanı oranını (`image_coverage`) hesaplar; 1×1 arka plan
//!   dolgusu gibi mikro görselleri eler.
//! - `FPDFText` karakterlerini görünür çerçeveye kırparak alfanümerik yoğunluk,
//!   anlamlı sözcük sayısı ve gövde (`0.10 < norm_y < 0.90`) ile üst/alt `%10`
//!   kenar bandını ayırır. Böylece boş sayfalar, yalnızca vektör içeren sayfalar
//!   ve küçük logolu sayfalar taranmış sayılmaz; buna karşın kenar boşluğunda
//!   kısa başlık/altbilgi/sayfa numarası veya gövdesinde OCR gürültüsü taşıyan
//!   taranmış sayfalar doğru biçimde taranmış olarak sınıflandırılır.

use crate::page_geometry::PageFrame;
use pdfium_render::prelude::*;
use std::os::raw::{c_int, c_uint, c_ulong};

const FPDF_PAGEOBJ_IMAGE: c_int = 3;
const FPDF_PAGEOBJ_FORM: c_int = 5;

/// Form XObject iç içeliği için güvenlik sınırı.
const MAX_FORM_DEPTH: usize = 8;
/// Kötü niyetli/aşırı yoğun sayfalarda nesne taraması üst sınırı.
const MAX_INSPECTED_OBJECTS: usize = 20_000;
/// Birleşim alanı hesabına alınacak en fazla kırpılmış görsel kutusu.
const MAX_IMAGE_RECTS: usize = 1_024;
/// 1×1 veya 4×4 arka plan dolgularını ayıklamak için asgari piksel alanı ve kenar.
const MIN_IMAGE_PIXEL_AREA: u64 = 256;
const MIN_IMAGE_LONG_EDGE_PX: u32 = 16;

/// Görünür sayfa alanının en az bu kadarını kaplayan anlamlı görsel tarama sayılır.
pub(crate) const MIN_SCAN_IMAGE_COVERAGE: f64 = 0.30;
/// Kenar bandı başlık/altbilgi/damga toleransı için baskın tarama görseli eşiği.
pub(crate) const DOMINANT_SCAN_IMAGE_COVERAGE: f64 = 0.55;
/// Görüntülenen sayfada üst ve alt kenar bandı oranı (her biri %10).
const MARGIN_BAND_RATIO: f64 = 0.10;

/// Gerçek dijital metin katmanı sayılması için asgari ölçütler.
const MIN_MEANINGFUL_ALNUM_CHARS: usize = 20;
const MIN_MEANINGFUL_WORDS: usize = 3;
/// Baskın tarama görselinde yalnız kenar bandında kabul edilen en fazla damga/başlık karakteri.
const MAX_MARGIN_STAMP_ALNUM_CHARS: usize = 80;
const MAX_MARGIN_STAMP_BODY_ALNUM_CHARS: usize = 15;
const MAX_MARGIN_STAMP_BODY_WORDS: usize = 3;
/// Sayfa kenarına değen karakter kutularını düşürmemek için pay (pt).
const CHAR_BBOX_EPSILON_PT: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageOcrClass {
    /// OCR gereksinimi olan taranmış sayfa.
    Scanned,
    /// Zaten anlamlı metin katmanı taşıyan sayfa (dijital veya aranabilir kopya).
    HasText,
    /// Boş, yalnızca vektör ya da tarama ölçeğinde görsel taşımayan sayfa.
    NoImage,
}

impl PageOcrClass {
    pub(crate) fn is_scanned(self) -> bool {
        matches!(self, Self::Scanned)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PageOcrSignals {
    /// Görünür sayfa alanına kırpılmış geçerli görsellerin birleşim oranı `[0.0, 1.0]`.
    pub(crate) image_coverage: f64,
    /// Görünür çerçeve içindeki etkin alfanümerik karakter sayısı (CJK karakterleri 2 sayılır).
    pub(crate) effective_alnum_chars: usize,
    /// Görünür çerçeve içindeki anlamlı sözcük sayısı (≥2 harf veya boşluksuz yazı birimi).
    pub(crate) meaningful_words: usize,
    /// Gövde bandındaki (`0.10 < norm_y < 0.90`) etkin alfanümerik karakter sayısı.
    pub(crate) body_effective_alnum_chars: usize,
    /// Gövde bandındaki anlamlı sözcük sayısı.
    pub(crate) body_meaningful_words: usize,
}

/// PDFium sayfasını sınıflandırır (`detect_scanned_pages` ve `searchable_pdf::plan` ortak girişi).
pub(crate) fn classify_page(bindings: &dyn PdfiumLibraryBindings, page: FPDF_PAGE) -> PageOcrClass {
    classify_signals(&inspect_page_signals(bindings, page))
}

/// Saf karar fonksiyonu: tüm eşikler bu tek noktada toplanır.
pub(crate) fn classify_signals(signals: &PageOcrSignals) -> PageOcrClass {
    let has_meaningful_text = signals.effective_alnum_chars >= MIN_MEANINGFUL_ALNUM_CHARS
        && signals.meaningful_words >= MIN_MEANINGFUL_WORDS;
    let is_margin_only_stamp = signals.image_coverage >= DOMINANT_SCAN_IMAGE_COVERAGE
        && signals.effective_alnum_chars <= MAX_MARGIN_STAMP_ALNUM_CHARS
        && signals.body_effective_alnum_chars < MAX_MARGIN_STAMP_BODY_ALNUM_CHARS
        && signals.body_meaningful_words < MAX_MARGIN_STAMP_BODY_WORDS;

    if has_meaningful_text && !is_margin_only_stamp {
        PageOcrClass::HasText
    } else if signals.image_coverage >= MIN_SCAN_IMAGE_COVERAGE {
        PageOcrClass::Scanned
    } else {
        PageOcrClass::NoImage
    }
}

/// Sayfanın metin ve görsel sinyallerini PDFium üzerinden toplar.
pub(crate) fn inspect_page_signals(
    bindings: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
) -> PageOcrSignals {
    let Some(frame) = effective_page_frame(bindings, page) else {
        return PageOcrSignals::default();
    };
    let page_area = rect_area(frame.bbox);
    if !page_area.is_finite() || page_area <= 0.0 {
        return PageOcrSignals::default();
    }

    let image_coverage = inspect_image_coverage(bindings, page, frame.bbox, page_area);
    let text = inspect_text_signals(bindings, page, frame);

    PageOcrSignals {
        image_coverage,
        effective_alnum_chars: text.effective_alnum_chars,
        meaningful_words: text.meaningful_words,
        body_effective_alnum_chars: text.body_effective_alnum_chars,
        body_meaningful_words: text.body_meaningful_words,
    }
}

fn effective_page_frame(
    bindings: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
) -> Option<PageFrame> {
    if let Some(frame) = PageFrame::of_page(bindings, page) {
        return Some(frame);
    }
    let width = f64::from(bindings.FPDF_GetPageWidthF(page));
    let height = f64::from(bindings.FPDF_GetPageHeightF(page));
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(PageFrame {
        rotation: bindings.FPDFPage_GetRotation(page).rem_euclid(4) as u8,
        bbox: [0.0, 0.0, width, height],
    })
}

/// `[a, b, c, d, e, f]`: `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
type AffineMatrix = [f64; 6];

const IDENTITY_MATRIX: AffineMatrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn compose_matrix(parent: AffineMatrix, child: AffineMatrix) -> AffineMatrix {
    [
        parent[0] * child[0] + parent[2] * child[1],
        parent[1] * child[0] + parent[3] * child[1],
        parent[0] * child[2] + parent[2] * child[3],
        parent[1] * child[2] + parent[3] * child[3],
        parent[0] * child[4] + parent[2] * child[5] + parent[4],
        parent[1] * child[4] + parent[3] * child[5] + parent[5],
    ]
}

fn transform_rect_bounds(matrix: AffineMatrix, [x0, y0, x1, y1]: [f64; 4]) -> Option<[f64; 4]> {
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (x, y) in corners {
        let tx = matrix[0] * x + matrix[2] * y + matrix[4];
        let ty = matrix[1] * x + matrix[3] * y + matrix[5];
        if !tx.is_finite() || !ty.is_finite() {
            return None;
        }
        min_x = min_x.min(tx);
        min_y = min_y.min(ty);
        max_x = max_x.max(tx);
        max_y = max_y.max(ty);
    }
    Some([min_x, min_y, max_x, max_y])
}

fn clip_rect(rect: [f64; 4], clip: [f64; 4]) -> Option<[f64; 4]> {
    let x0 = rect[0].max(clip[0]);
    let y0 = rect[1].max(clip[1]);
    let x1 = rect[2].min(clip[2]);
    let y1 = rect[3].min(clip[3]);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

fn rect_area([x0, y0, x1, y1]: [f64; 4]) -> f64 {
    (x1 - x0).max(0.0) * (y1 - y0).max(0.0)
}

fn rect_intersects_expanded(rect: [f64; 4], bounds: [f64; 4], epsilon: f64) -> bool {
    rect[2] >= bounds[0] - epsilon
        && rect[0] <= bounds[2] + epsilon
        && rect[3] >= bounds[1] - epsilon
        && rect[1] <= bounds[3] + epsilon
}

struct ImageCollector {
    page_bbox: [f64; 4],
    rects: Vec<[f64; 4]>,
    visited_objects: usize,
}

impl ImageCollector {
    fn visit(
        &mut self,
        bindings: &dyn PdfiumLibraryBindings,
        object: FPDF_PAGEOBJECT,
        ctm: AffineMatrix,
        depth: usize,
    ) {
        if object.is_null()
            || self.visited_objects >= MAX_INSPECTED_OBJECTS
            || self.rects.len() >= MAX_IMAGE_RECTS
        {
            return;
        }
        self.visited_objects += 1;

        match bindings.FPDFPageObj_GetType(object) {
            FPDF_PAGEOBJ_IMAGE => self.record_image(bindings, object, ctm),
            FPDF_PAGEOBJ_FORM if depth < MAX_FORM_DEPTH => {
                let mut fs_matrix = FS_MATRIX {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: 0.0,
                    f: 0.0,
                };
                let form_matrix =
                    if bindings.is_true(bindings.FPDFPageObj_GetMatrix(object, &mut fs_matrix)) {
                        let parsed = [
                            f64::from(fs_matrix.a),
                            f64::from(fs_matrix.b),
                            f64::from(fs_matrix.c),
                            f64::from(fs_matrix.d),
                            f64::from(fs_matrix.e),
                            f64::from(fs_matrix.f),
                        ];
                        if parsed.iter().all(|value| value.is_finite()) {
                            parsed
                        } else {
                            IDENTITY_MATRIX
                        }
                    } else {
                        IDENTITY_MATRIX
                    };
                let child_ctm = compose_matrix(ctm, form_matrix);
                let count = bindings.FPDFFormObj_CountObjects(object).max(0);
                for index in 0..count {
                    if self.visited_objects >= MAX_INSPECTED_OBJECTS
                        || self.rects.len() >= MAX_IMAGE_RECTS
                    {
                        break;
                    }
                    let child = bindings.FPDFFormObj_GetObject(object, index as c_ulong);
                    self.visit(bindings, child, child_ctm, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn record_image(
        &mut self,
        bindings: &dyn PdfiumLibraryBindings,
        object: FPDF_PAGEOBJECT,
        ctm: AffineMatrix,
    ) {
        let (mut px_w, mut px_h): (c_uint, c_uint) = (0, 0);
        if bindings.is_true(bindings.FPDFImageObj_GetImagePixelSize(object, &mut px_w, &mut px_h)) {
            let pixel_area = u64::from(px_w) * u64::from(px_h);
            if pixel_area < MIN_IMAGE_PIXEL_AREA || px_w.max(px_h) < MIN_IMAGE_LONG_EDGE_PX {
                return;
            }
        }

        let (mut left, mut bottom, mut right, mut top) = (0f32, 0f32, 0f32, 0f32);
        if !bindings.is_true(bindings.FPDFPageObj_GetBounds(
            object,
            &mut left,
            &mut bottom,
            &mut right,
            &mut top,
        )) {
            return;
        }
        let local = [
            f64::from(left).min(f64::from(right)),
            f64::from(bottom).min(f64::from(top)),
            f64::from(left).max(f64::from(right)),
            f64::from(bottom).max(f64::from(top)),
        ];
        if !local.iter().all(|value| value.is_finite()) {
            return;
        }
        let Some(page_rect) = transform_rect_bounds(ctm, local) else {
            return;
        };
        if let Some(clipped) = clip_rect(page_rect, self.page_bbox) {
            self.rects.push(clipped);
        }
    }
}

fn inspect_image_coverage(
    bindings: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
    page_bbox: [f64; 4],
    page_area: f64,
) -> f64 {
    let mut collector = ImageCollector {
        page_bbox,
        rects: Vec::new(),
        visited_objects: 0,
    };
    let count = bindings.FPDFPage_CountObjects(page).max(0);
    for index in 0..count {
        if collector.visited_objects >= MAX_INSPECTED_OBJECTS
            || collector.rects.len() >= MAX_IMAGE_RECTS
        {
            break;
        }
        let object = bindings.FPDFPage_GetObject(page, index);
        collector.visit(bindings, object, IDENTITY_MATRIX, 0);
    }
    if collector.rects.is_empty() {
        return 0.0;
    }
    (rect_union_area(&collector.rects) / page_area).clamp(0.0, 1.0)
}

/// Eksene hizalı dikdörtgenlerin kesin birleşim alanı (sweep-line).
/// Üst üste binen görseller çift sayılmaz; çok şeritli taramalar doğru toplanır.
pub(crate) fn rect_union_area(rects: &[[f64; 4]]) -> f64 {
    if rects.is_empty() {
        return 0.0;
    }
    let mut xs = Vec::with_capacity(rects.len() * 2);
    for &[x0, _, x1, _] in rects {
        if x1 > x0 && x0.is_finite() && x1.is_finite() {
            xs.push(x0);
            xs.push(x1);
        }
    }
    if xs.len() < 2 {
        return 0.0;
    }
    xs.sort_by(f64::total_cmp);
    xs.dedup();

    let mut total_area = 0.0;
    let mut intervals: Vec<(f64, f64)> = Vec::new();
    for pair in xs.windows(2) {
        let (x_start, x_end) = (pair[0], pair[1]);
        let dx = x_end - x_start;
        if dx <= 0.0 {
            continue;
        }
        intervals.clear();
        for &[rx0, ry0, rx1, ry1] in rects {
            if rx0 <= x_start && rx1 >= x_end && ry1 > ry0 {
                intervals.push((ry0, ry1));
            }
        }
        if intervals.is_empty() {
            continue;
        }
        intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut covered_y = 0.0;
        let mut current_start = intervals[0].0;
        let mut current_end = intervals[0].1;
        for &(y0, y1) in &intervals[1..] {
            if y0 <= current_end {
                current_end = current_end.max(y1);
            } else {
                covered_y += current_end - current_start;
                current_start = y0;
                current_end = y1;
            }
        }
        covered_y += current_end - current_start;
        total_area += dx * covered_y;
    }
    total_area
}

#[derive(Default)]
struct TextAccumulator {
    effective_alnum_chars: usize,
    meaningful_words: usize,
    current_alpha_run: usize,
}

impl TextAccumulator {
    fn push(&mut self, character: char) {
        if is_non_spacing_script_char(character) {
            self.flush_word();
            self.effective_alnum_chars = self.effective_alnum_chars.saturating_add(2);
            self.meaningful_words = self.meaningful_words.saturating_add(1);
        } else if character.is_alphanumeric() {
            self.effective_alnum_chars = self.effective_alnum_chars.saturating_add(1);
            if character.is_alphabetic() {
                self.current_alpha_run = self.current_alpha_run.saturating_add(1);
            }
        } else {
            self.flush_word();
        }
    }

    fn flush_word(&mut self) {
        if self.current_alpha_run >= 2 {
            self.meaningful_words = self.meaningful_words.saturating_add(1);
        }
        self.current_alpha_run = 0;
    }

    fn finish(mut self) -> (usize, usize) {
        self.flush_word();
        (self.effective_alnum_chars, self.meaningful_words)
    }
}

/// Kelime ayırıcı boşluk kullanmayan (CJK, Japonca, Korece, Tay, Lao, Myanmar, Kmer) yazılar.
fn is_non_spacing_script_char(character: char) -> bool {
    matches!(
        character as u32,
        0x1100..=0x11FF
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x0E00..=0x0EFF
            | 0x1000..=0x109F
            | 0x1780..=0x17FF
    )
}

struct TextSignals {
    effective_alnum_chars: usize,
    meaningful_words: usize,
    body_effective_alnum_chars: usize,
    body_meaningful_words: usize,
}

fn inspect_text_signals(
    bindings: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
    frame: PageFrame,
) -> TextSignals {
    let text = bindings.FPDFText_LoadPage(page);
    if text.is_null() {
        return TextSignals {
            effective_alnum_chars: 0,
            meaningful_words: 0,
            body_effective_alnum_chars: 0,
            body_meaningful_words: 0,
        };
    }

    let count = bindings.FPDFText_CountChars(text).max(0);
    let mut total = TextAccumulator::default();
    let mut body = TextAccumulator::default();

    for index in 0..count {
        let Some(character) = char::from_u32(bindings.FPDFText_GetUnicode(text, index)) else {
            total.flush_word();
            body.flush_word();
            continue;
        };
        if character == '\0' || character.is_control() || character.is_whitespace() {
            total.flush_word();
            body.flush_word();
            continue;
        }

        let (mut left, mut right, mut bottom, mut top) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        let in_page_and_body = if bindings.is_true(bindings.FPDFText_GetCharBox(
            text,
            index,
            &mut left,
            &mut right,
            &mut bottom,
            &mut top,
        )) {
            let char_rect = [
                left.min(right),
                bottom.min(top),
                left.max(right),
                bottom.max(top),
            ];
            if !char_rect.iter().all(|value| value.is_finite()) {
                (true, true)
            } else if !rect_intersects_expanded(char_rect, frame.bbox, CHAR_BBOX_EPSILON_PT) {
                (false, false)
            } else {
                let in_body = frame.normalized_rect(char_rect).is_none_or(|normalized| {
                    let center_y = normalized[1] + normalized[3] * 0.5;
                    center_y > MARGIN_BAND_RATIO && center_y < (1.0 - MARGIN_BAND_RATIO)
                });
                (true, in_body)
            }
        } else {
            // Karakter kutusu okunamazsa dijital metni kaçırmamak için temkinli davranılır.
            (true, true)
        };

        if !in_page_and_body.0 {
            total.flush_word();
            body.flush_word();
            continue;
        }

        total.push(character);
        if in_page_and_body.1 {
            body.push(character);
        } else {
            body.flush_word();
        }
    }

    bindings.FPDFText_ClosePage(text);

    let (effective_alnum_chars, meaningful_words) = total.finish();
    let (body_effective_alnum_chars, body_meaningful_words) = body.finish();
    TextSignals {
        effective_alnum_chars,
        meaningful_words,
        body_effective_alnum_chars,
        body_meaningful_words,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incremental_save::{RawDocument, RawPage};
    use crate::searchable_pdf::SkipReason;
    use lopdf::{dictionary, Document, Object, Stream};

    fn text_stats(sample: &str) -> (usize, usize) {
        let mut acc = TextAccumulator::default();
        for ch in sample.chars() {
            if ch == '\0' || ch.is_control() || ch.is_whitespace() {
                acc.flush_word();
            } else {
                acc.push(ch);
            }
        }
        acc.finish()
    }

    fn save_pdf_to_temp(doc: &mut Document, name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        doc.save(&path).unwrap();
        (dir, path)
    }

    struct SyntheticFormSpec {
        name: String,
        bbox: [f32; 4],
        stream: Vec<u8>,
        refs: Vec<String>,
    }

    /// Tek sayfalık PDF üretici: opsiyonel görsel(ler), opsiyonel Form XObject, opsiyonel metin,
    /// opsiyonel vektör yollar, `/Rotate` ve `/CropBox` ile gerçek PDFium testleri kurar.
    struct SyntheticPageSpec {
        media_box: [f32; 4],
        crop_box: Option<[f32; 4]>,
        rotation: i32,
        images: Vec<(String, u32, u32)>,
        forms: Vec<SyntheticFormSpec>,
        content: Vec<u8>,
    }

    impl SyntheticPageSpec {
        fn a4() -> Self {
            Self {
                media_box: [0.0, 0.0, 595.0, 842.0],
                crop_box: None,
                rotation: 0,
                images: Vec::new(),
                forms: Vec::new(),
                content: Vec::new(),
            }
        }

        fn build_pdf(pages: Vec<SyntheticPageSpec>) -> Document {
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let font_id = doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            });

            let mut kids = Vec::with_capacity(pages.len());
            for spec in pages {
                let mut xobjects = lopdf::Dictionary::new();
                let mut image_ids = std::collections::HashMap::new();
                for (name, width, height) in &spec.images {
                    let pixels = vec![200u8; (*width as usize) * (*height as usize)];
                    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&pixels, 6);
                    let id = doc.add_object(Stream::new(
                        dictionary! {
                            "Type" => "XObject",
                            "Subtype" => "Image",
                            "Width" => i64::from(*width),
                            "Height" => i64::from(*height),
                            "ColorSpace" => "DeviceGray",
                            "BitsPerComponent" => 8,
                            "Filter" => "FlateDecode",
                        },
                        compressed,
                    ));
                    image_ids.insert(name.clone(), id);
                    xobjects.set(name.as_bytes(), id);
                }

                let mut form_ids = std::collections::HashMap::new();
                for form in &spec.forms {
                    let mut form_xobjects = lopdf::Dictionary::new();
                    for ref_name in &form.refs {
                        if let Some(&id) = image_ids.get(ref_name) {
                            form_xobjects.set(ref_name.as_bytes(), id);
                        } else if let Some(&id) = form_ids.get(ref_name) {
                            form_xobjects.set(ref_name.as_bytes(), id);
                        }
                    }
                    let form_id = doc.add_object(Stream::new(
                        dictionary! {
                            "Type" => "XObject",
                            "Subtype" => "Form",
                            "BBox" => vec![
                                Object::Real(form.bbox[0]),
                                Object::Real(form.bbox[1]),
                                Object::Real(form.bbox[2]),
                                Object::Real(form.bbox[3]),
                            ],
                            "Resources" => dictionary! {
                                "XObject" => form_xobjects,
                            },
                        },
                        form.stream.clone(),
                    ));
                    form_ids.insert(form.name.clone(), form_id);
                    xobjects.set(form.name.as_bytes(), form_id);
                }

                let content_id = doc.add_object(Stream::new(dictionary! {}, spec.content));
                let mut page_dict = dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![
                        Object::Real(spec.media_box[0]),
                        Object::Real(spec.media_box[1]),
                        Object::Real(spec.media_box[2]),
                        Object::Real(spec.media_box[3]),
                    ],
                    "Rotate" => spec.rotation,
                    "Resources" => dictionary! {
                        "Font" => dictionary! { "F1" => font_id },
                        "XObject" => xobjects,
                    },
                    "Contents" => content_id,
                };
                if let Some(crop) = spec.crop_box {
                    page_dict.set(
                        "CropBox",
                        vec![
                            Object::Real(crop[0]),
                            Object::Real(crop[1]),
                            Object::Real(crop[2]),
                            Object::Real(crop[3]),
                        ],
                    );
                }
                kids.push(Object::Reference(doc.add_object(page_dict)));
            }

            let count = kids.len() as i64;
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => kids,
                    "Count" => count,
                }),
            );
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", catalog_id);
            doc
        }
    }

    fn classify_all_pages_with_bindings(
        bindings: &dyn PdfiumLibraryBindings,
        path: &std::path::Path,
    ) -> Vec<(PageOcrClass, PageOcrSignals)> {
        let raw = RawDocument::open(bindings, path.to_str().unwrap(), None).unwrap();
        let count = bindings.FPDF_GetPageCount(raw.handle) as u32;
        let mut out = Vec::with_capacity(count as usize);
        for index in 0..count {
            let page = RawPage::load(&raw, index).unwrap();
            let signals = inspect_page_signals(bindings, page.handle);
            let class = classify_signals(&signals);
            out.push((class, signals));
        }
        out
    }

    fn classify_all_pages(path: &std::path::Path) -> Vec<(PageOcrClass, PageOcrSignals)> {
        crate::pdf_engine::with_pdfium(|pdfium| {
            Ok::<_, String>(classify_all_pages_with_bindings(pdfium.bindings(), path))
        })
        .unwrap()
    }

    #[test]
    fn rect_union_area_handles_overlaps_and_strips_accurately() {
        assert_eq!(rect_union_area(&[]), 0.0);
        // Tek dikdörtgen: 100 x 50 = 5000.
        assert!((rect_union_area(&[[0.0, 0.0, 100.0, 50.0]]) - 5000.0).abs() < 1e-9);
        // Tam üst üste binen iki dikdörtgen çift sayılmaz.
        assert!(
            (rect_union_area(&[[0.0, 0.0, 100.0, 50.0], [0.0, 0.0, 100.0, 50.0]]) - 5000.0).abs()
                < 1e-9
        );
        // Kısmi örtüşme: [0,0,10,10] ∪ [5,5,15,15] = 100 + 100 - 25 = 175.
        assert!(
            (rect_union_area(&[[0.0, 0.0, 10.0, 10.0], [5.0, 5.0, 15.0, 15.0]]) - 175.0).abs()
                < 1e-9
        );
        // 10 yatay tarama şeridi: her biri 100x10 = 1000, toplam 10000.
        let strips: Vec<[f64; 4]> = (0..10)
            .map(|i| [0.0, f64::from(i * 10), 100.0, f64::from((i + 1) * 10)])
            .collect();
        assert!((rect_union_area(&strips) - 10_000.0).abs() < 1e-9);
    }

    #[test]
    fn text_accumulator_distinguishes_meaningful_text_from_noise_and_handles_cjk() {
        // OCR gürültüsü: yalnız noktalama veya tekil kopuk harfler veya saf rakamlar.
        assert_eq!(
            text_stats("| . _ - ~ = / \\ ; : ' \" , . ! ? @ # $ % ^ & *"),
            (0, 0)
        );
        let (alnum, words) = text_stats("a b c d e f g h i j k l m n o p q r s t u v");
        assert_eq!(alnum, 22);
        assert_eq!(words, 0);
        let (alnum, words) = text_stats("2026-12-29 14:30:00 #000123456789");
        assert!(alnum >= 20);
        assert_eq!(words, 0);

        // Anlamlı Türkçe metin.
        let (alnum, words) = text_stats("Bu sayfada zaten bir metin katmanı var.");
        assert!(alnum >= MIN_MEANINGFUL_ALNUM_CHARS);
        assert!(words >= MIN_MEANINGFUL_WORDS);

        // Boşluksuz CJK metin.
        let (alnum, words) = text_stats("这是一个用于测试中文文档的示例段落。");
        assert!(alnum >= MIN_MEANINGFUL_ALNUM_CHARS);
        assert!(words >= MIN_MEANINGFUL_WORDS);
    }

    #[test]
    fn classify_signals_covers_every_decision_boundary() {
        // Boş sayfa.
        assert_eq!(
            classify_signals(&PageOcrSignals::default()),
            PageOcrClass::NoImage
        );
        // Küçük logolu (vektör/boş) sayfa.
        assert_eq!(
            classify_signals(&PageOcrSignals {
                image_coverage: 0.08,
                ..PageOcrSignals::default()
            }),
            PageOcrClass::NoImage
        );
        // Saf tarama.
        assert_eq!(
            classify_signals(&PageOcrSignals {
                image_coverage: 0.85,
                ..PageOcrSignals::default()
            }),
            PageOcrClass::Scanned
        );
        // Yarım sayfa fiş/fatura taraması.
        assert_eq!(
            classify_signals(&PageOcrSignals {
                image_coverage: 0.35,
                ..PageOcrSignals::default()
            }),
            PageOcrClass::Scanned
        );
        // Yalnız kenar bandında başlık/altbilgi bulunan taranmış sayfa.
        assert_eq!(
            classify_signals(&PageOcrSignals {
                image_coverage: 0.90,
                effective_alnum_chars: 42,
                meaningful_words: 5,
                body_effective_alnum_chars: 0,
                body_meaningful_words: 0,
            }),
            PageOcrClass::Scanned
        );
        // Fotoğraf + gövdede gerçek dijital metin (karma dijital sayfa).
        assert_eq!(
            classify_signals(&PageOcrSignals {
                image_coverage: 0.65,
                effective_alnum_chars: 60,
                meaningful_words: 8,
                body_effective_alnum_chars: 60,
                body_meaningful_words: 8,
            }),
            PageOcrClass::HasText
        );
        // Görselsiz kısa dijital metin (kenar bandında olsa bile taranmış değil).
        assert_eq!(
            classify_signals(&PageOcrSignals {
                image_coverage: 0.0,
                effective_alnum_chars: 32,
                meaningful_words: 6,
                body_effective_alnum_chars: 0,
                body_meaningful_words: 0,
            }),
            PageOcrClass::HasText
        );
    }

    #[test]
    fn pdfium_distinguishes_blank_vector_logo_spacer_and_scanned_pages() {
        // Sayfa 0: boş sayfa -> NoImage.
        let blank = SyntheticPageSpec::a4();

        // Sayfa 1: yalnızca vektör çizimleri (dikdörtgen + ızgara çizgileri, görsel yok) -> NoImage.
        let mut vector_only = SyntheticPageSpec::a4();
        vector_only.content =
            b"0.5 w 50 50 495 742 re S 50 400 m 545 400 l S 300 50 m 300 792 l S".to_vec();

        // Sayfa 2: vektör + küçük 80x80 pt logo (~%1.3 alan) -> NoImage.
        let mut small_logo = SyntheticPageSpec::a4();
        small_logo.images.push(("ImLogo".into(), 64, 64));
        small_logo.content = b"q 80 0 0 80 40 720 cm /ImLogo Do Q 1 w 40 40 500 650 re S".to_vec();

        // Sayfa 3: tam sayfaya yayılmış 1x1 piksel arka plan dolgusu -> NoImage.
        let mut spacer_bg = SyntheticPageSpec::a4();
        spacer_bg.images.push(("ImBg".into(), 1, 1));
        spacer_bg.content = b"q 595 0 0 842 0 0 cm /ImBg Do Q".to_vec();

        // Sayfa 4: üst üste binen iki küçük (%20'lik) görsel -> birleşim %20 < %30 -> NoImage.
        let mut overlapping_small = SyntheticPageSpec::a4();
        overlapping_small.images.push(("ImA".into(), 120, 120));
        overlapping_small.content =
            b"q 300 0 0 330 50 200 cm /ImA Do Q q 300 0 0 330 50 200 cm /ImA Do Q".to_vec();

        // Sayfa 5: tam sayfa tarama görseli -> Scanned.
        let mut full_scan = SyntheticPageSpec::a4();
        full_scan.images.push(("ImScan".into(), 200, 280));
        full_scan.content = b"q 595 0 0 842 0 0 cm /ImScan Do Q".to_vec();

        // Sayfa 6: 10 yatay tarama şeridi (her biri %9 alan, toplam %90) -> Scanned.
        let mut stripped_scan = SyntheticPageSpec::a4();
        stripped_scan.images.push(("ImStrip".into(), 300, 20));
        let mut strip_ops = Vec::new();
        for i in 0..10 {
            let y = 40 + i * 76;
            strip_ops
                .extend_from_slice(format!("q 595 0 0 76 0 {y} cm /ImStrip Do Q\n").as_bytes());
        }
        stripped_scan.content = strip_ops;

        let mut doc = SyntheticPageSpec::build_pdf(vec![
            blank,
            vector_only,
            small_logo,
            spacer_bg,
            overlapping_small,
            full_scan,
            stripped_scan,
        ]);
        let (_dir, path) = save_pdf_to_temp(&mut doc, "archetypes.pdf");
        let results = classify_all_pages(&path);
        let classes: Vec<PageOcrClass> = results.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            classes,
            vec![
                PageOcrClass::NoImage,
                PageOcrClass::NoImage,
                PageOcrClass::NoImage,
                PageOcrClass::NoImage,
                PageOcrClass::NoImage,
                PageOcrClass::Scanned,
                PageOcrClass::Scanned,
            ],
            "signals: {results:?}"
        );
        assert!(results[4].1.image_coverage < MIN_SCAN_IMAGE_COVERAGE);
        assert!(results[5].1.image_coverage > 0.99);
        assert!(results[6].1.image_coverage > 0.85);
    }

    #[test]
    fn pdfium_handles_scanned_with_header_footer_ocr_noise_and_born_digital_mixed_pages() {
        // Sayfa 0: tam sayfa tarama + üst ve alt %10 kenar bandında başlık/sayfa numarası -> Scanned.
        let mut scan_with_header = SyntheticPageSpec::a4();
        scan_with_header.images.push(("Im0".into(), 200, 280));
        scan_with_header.content = concat!(
            "q 595 0 0 842 0 0 cm /Im0 Do Q ",
            "BT /F1 10 Tf 40 810 Td (CONFIDENTIAL ARCHIVE - DOC 2026) Tj ET ",
            "BT /F1 10 Tf 40 24 Td (Page 12 of 48) Tj ET"
        )
        .as_bytes()
        .to_vec();

        // Sayfa 1: tam sayfa tarama + gövdede OCR gürültüsü (noktalama & tek harfler) -> Scanned.
        let mut scan_with_noise = SyntheticPageSpec::a4();
        scan_with_noise.images.push(("Im0".into(), 200, 280));
        scan_with_noise.content = concat!(
            "q 595 0 0 842 0 0 cm /Im0 Do Q ",
            "BT /F1 12 Tf 80 420 Td (| . _ - ~ = / 1 2 3 4 5 a b c d e f g h i j k l m n o p q r s t) Tj ET"
        )
        .as_bytes()
        .to_vec();

        // Sayfa 2: tam sayfa fotoğraf + gövdede anlamlı dijital metin -> HasText.
        let mut digital_mixed = SyntheticPageSpec::a4();
        digital_mixed.images.push(("Im0".into(), 200, 280));
        digital_mixed.content = concat!(
            "q 595 0 0 842 0 0 cm /Im0 Do Q ",
            "BT /F1 14 Tf 80 420 Td (Annual financial report summary for board review.) Tj ET"
        )
        .as_bytes()
        .to_vec();

        // Sayfa 3: görselsiz saf dijital metin -> HasText.
        let mut born_digital = SyntheticPageSpec::a4();
        born_digital.content =
            b"BT /F1 12 Tf 72 720 Td (This is a regular born digital document page.) Tj ET"
                .to_vec();

        let mut doc = SyntheticPageSpec::build_pdf(vec![
            scan_with_header,
            scan_with_noise,
            digital_mixed,
            born_digital,
        ]);
        let (_dir, path) = save_pdf_to_temp(&mut doc, "text-vs-scan.pdf");
        let results = classify_all_pages(&path);
        let classes: Vec<PageOcrClass> = results.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            classes,
            vec![
                PageOcrClass::Scanned,
                PageOcrClass::Scanned,
                PageOcrClass::HasText,
                PageOcrClass::HasText,
            ],
            "signals: {results:?}"
        );
        // Kenar başlıklı taranmış sayfa üzerinde `searchable_pdf::write_searchable_copy` + doğrulama
        // akışının görsel/metin doğrulamasıyla birlikte geçtiğini doğrula.
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let plan = crate::searchable_pdf::plan(pdfium.bindings(), &path, None, None).unwrap();
            assert_eq!(plan.pages[0].skip, None);
            assert_eq!(plan.pages[1].skip, None);
            assert_eq!(plan.pages[2].skip, Some(SkipReason::HasText));
            assert_eq!(plan.pages[3].skip, Some(SkipReason::HasText));

            let out_dir = tempfile::tempdir().unwrap();
            let searchable_out = out_dir.path().join("searchable-header.pdf");
            let words = vec![crate::searchable_pdf::PageWords {
                page_index: 0,
                bitmap_width: (595.0 * crate::searchable_pdf::OCR_RENDER_SCALE).round() as u32,
                bitmap_height: (842.0 * crate::searchable_pdf::OCR_RENDER_SCALE).round() as u32,
                words: vec![
                    crate::searchable_pdf::LayoutWord {
                        text: "Taranmis".into(),
                        left: 160,
                        top: 400,
                        width: 140,
                        height: 30,
                    },
                    crate::searchable_pdf::LayoutWord {
                        text: "govde".into(),
                        left: 320,
                        top: 400,
                        width: 110,
                        height: 30,
                    },
                    crate::searchable_pdf::LayoutWord {
                        text: "metni".into(),
                        left: 450,
                        top: 400,
                        width: 110,
                        height: 30,
                    },
                    crate::searchable_pdf::LayoutWord {
                        text: "burada".into(),
                        left: 580,
                        top: 400,
                        width: 120,
                        height: 30,
                    },
                ],
            }];
            let report = crate::searchable_pdf::write_searchable_copy(
                pdfium,
                &path,
                None,
                &words,
                &searchable_out,
            )
            .unwrap();
            assert_eq!(report.pages_written, 1);
            assert_eq!(report.words_written, 4);

            // Yazıldıktan sonra sayfa 0 artık gövde metnine sahip olduğundan HasText olmalı.
            let after = classify_all_pages_with_bindings(pdfium.bindings(), &searchable_out);
            assert_eq!(after[0].0, PageOcrClass::HasText, "{:?}", after[0].1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn pdfium_handles_rotated_cropped_and_form_xobject_wrapped_scans() {
        // Sayfa 0: /Rotate 90 + tam sayfa tarama + görüntülenen üst kenarda başlık -> Scanned.
        // /Rotate 90 saat yönünde döndürür: kullanıcı uzayında x=24 (sol) ekranda üst kenardır!
        let mut rotated_90_header = SyntheticPageSpec {
            media_box: [0.0, 0.0, 842.0, 595.0],
            crop_box: None,
            rotation: 90,
            images: vec![("Im0".into(), 280, 200)],
            forms: Vec::new(),
            content: concat!(
                "q 842 0 0 595 0 0 cm /Im0 Do Q ",
                // x=30..42 (842 genişliğin ilk %5'i -> rotate 90'da üst %5 kenar bandı!)
                "BT /F1 10 Tf 0 1 -1 0 36 80 Tm (ROTATED HEADER - ARCHIVE PAGE 4) Tj ET"
            )
            .as_bytes()
            .to_vec(),
        };
        let _ = &mut rotated_90_header;

        // Sayfa 1: /CropBox içindeki taranmış görsel + CropBox dışında kalan uzun metin -> Scanned.
        let cropped_scan = SyntheticPageSpec {
            media_box: [0.0, 0.0, 595.0, 842.0],
            crop_box: Some([100.0, 100.0, 500.0, 700.0]),
            rotation: 0,
            images: vec![("Im0".into(), 200, 240)],
            forms: Vec::new(),
            content: concat!(
                "q 400 0 0 600 100 100 cm /Im0 Do Q ",
                // y=30 CropBox'ın (100..700) tamamen dışında kalır.
                "BT /F1 12 Tf 120 30 Td (Hidden cropped off digital text outside visible page box.) Tj ET"
            )
            .as_bytes()
            .to_vec(),
        };

        // Sayfa 2: /CropBox dışında kalan görsel, CropBox içi boş -> NoImage.
        let cropped_out_image = SyntheticPageSpec {
            media_box: [0.0, 0.0, 595.0, 842.0],
            crop_box: Some([300.0, 0.0, 595.0, 842.0]),
            rotation: 0,
            images: vec![("Im0".into(), 200, 240)],
            forms: Vec::new(),
            content: b"q 250 0 0 842 0 0 cm /Im0 Do Q".to_vec(),
        };

        // Sayfa 3: Form XObject içinde ölçeklenmiş ve kaydırılmış tarama görseli (%50 alan) -> Scanned.
        let form_wrapped_scan = SyntheticPageSpec {
            media_box: [0.0, 0.0, 595.0, 842.0],
            crop_box: None,
            rotation: 0,
            images: vec![("Im0".into(), 200, 200)],
            forms: vec![SyntheticFormSpec {
                name: "Fm0".into(),
                bbox: [0.0, 0.0, 1.0, 1.0],
                stream: b"q 1 0 0 1 0 0 cm /Im0 Do Q".to_vec(),
                refs: vec!["Im0".into()],
            }],
            // Form 595 x 421 boyutunda (%50 alan) sayfa ortasına yerleştirilir.
            content: b"q 595 0 0 421 0 210 cm /Fm0 Do Q".to_vec(),
        };

        // Sayfa 4: İç içe 2 katmanlı döndürülmüş Form XObject içindeki tarama görseli -> Scanned.
        let nested_form_scan = SyntheticPageSpec {
            media_box: [0.0, 0.0, 595.0, 842.0],
            crop_box: None,
            rotation: 0,
            images: vec![("Im0".into(), 200, 200)],
            forms: vec![
                SyntheticFormSpec {
                    name: "FmInner".into(),
                    bbox: [0.0, 0.0, 1.0, 1.0],
                    stream: b"q 1 0 0 1 0 0 cm /Im0 Do Q".to_vec(),
                    refs: vec!["Im0".into()],
                },
                SyntheticFormSpec {
                    name: "FmOuter".into(),
                    bbox: [0.0, 0.0, 842.0, 595.0],
                    stream: b"q 842 0 0 595 0 0 cm /FmInner Do Q".to_vec(),
                    refs: vec!["FmInner".into()],
                },
            ],
            // 90° döndürülmüş dış form: (0..842, 0..595) -> (0..595, 0..842) tam sayfa!
            content: b"q 0 1 -1 0 595 0 cm /FmOuter Do Q".to_vec(),
        };

        // Sayfa 5: Form XObject içinde küçük (%4) ikon -> NoImage.
        let form_small_icon = SyntheticPageSpec {
            media_box: [0.0, 0.0, 595.0, 842.0],
            crop_box: None,
            rotation: 0,
            images: vec![("Im0".into(), 64, 64)],
            forms: vec![SyntheticFormSpec {
                name: "FmIcon".into(),
                bbox: [0.0, 0.0, 1.0, 1.0],
                stream: b"q 1 0 0 1 0 0 cm /Im0 Do Q".to_vec(),
                refs: vec!["Im0".into()],
            }],
            content: b"q 100 0 0 100 40 700 cm /FmIcon Do Q".to_vec(),
        };

        let mut doc = SyntheticPageSpec::build_pdf(vec![
            rotated_90_header,
            cropped_scan,
            cropped_out_image,
            form_wrapped_scan,
            nested_form_scan,
            form_small_icon,
        ]);
        let (_dir, path) = save_pdf_to_temp(&mut doc, "geometry-and-forms.pdf");
        let results = classify_all_pages(&path);
        let classes: Vec<PageOcrClass> = results.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            classes,
            vec![
                PageOcrClass::Scanned,
                PageOcrClass::Scanned,
                PageOcrClass::NoImage,
                PageOcrClass::Scanned,
                PageOcrClass::Scanned,
                PageOcrClass::NoImage,
            ],
            "signals: {results:?}"
        );
        // Form XObject alan hesabının ölçeği tam doğru ölçtüğünü doğrula (%50 ve %100 ve %2).
        assert!(
            (results[3].1.image_coverage - 0.50).abs() < 0.02,
            "expected ~0.50 coverage for half-page Form XObject, got {}",
            results[3].1.image_coverage
        );
        assert!(
            results[4].1.image_coverage > 0.98,
            "expected ~1.00 coverage for rotated nested Form XObject, got {}",
            results[4].1.image_coverage
        );
        assert!(
            results[5].1.image_coverage < 0.05,
            "expected <0.05 coverage for small Form XObject icon, got {}",
            results[5].1.image_coverage
        );
    }

    #[test]
    fn scanned_turkish_fixture_matches_before_and_after_searchable_copy() {
        let source = crate::searchable_pdf::tests::fixture("scanned-turkish.pdf");
        let before = classify_all_pages(&source);
        let before_classes: Vec<PageOcrClass> = before.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            before_classes,
            vec![
                PageOcrClass::Scanned,
                PageOcrClass::Scanned,
                PageOcrClass::Scanned,
                PageOcrClass::Scanned,
                PageOcrClass::Scanned,
                PageOcrClass::HasText,
                PageOcrClass::NoImage,
            ]
        );

        let dir = tempfile::tempdir().unwrap();
        let searchable = dir.path().join("searchable.pdf");
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let pages = crate::searchable_pdf::tests::fixture_page_words(pdfium);
            crate::searchable_pdf::write_searchable_copy(pdfium, &source, None, &pages, &searchable)
                .map(drop)
                .map_err(|failure| failure.message)
        })
        .unwrap();

        let after = classify_all_pages(&searchable);
        let after_classes: Vec<PageOcrClass> = after.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            after_classes,
            vec![
                PageOcrClass::HasText,
                PageOcrClass::HasText,
                PageOcrClass::HasText,
                PageOcrClass::HasText,
                PageOcrClass::HasText,
                PageOcrClass::HasText,
                PageOcrClass::NoImage,
            ]
        );
    }
}
