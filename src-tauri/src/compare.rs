//! Belge karşılaştırma: açık belge ile seçilen bir PDF arasında kelime düzeyinde metin ve
//! PDFium tabanlı görsel fark bölgeleri karşılaştırması.
//!
//! Job worker'da çalışır. İki belge de PDFium ile açılır:
//! - Metin yolu: kelimeler metin katmanıyla aynı kurala göre ayrılır
//!   ([`crate::worker::pdfium::for_each_word`]) ve [`diff::compare`] ile karşılaştırılır.
//!   Değişikliklerin dikdörtgenleri sayfanın etkin kutusuna göre normalize edilir (sol üst
//!   köken, `/Rotate` uygulanmadan), böylece arayüz onları hassas veri vurgularıyla aynı
//!   yoldan sayfaya çizer.
//! - Görsel yol: eşleşen sayfalar sınırlı boyutta (maks 1200 px) PDFium ile görüntü uzayında
//!   (`CropBox` + `/Rotate` uygulanmış) RGBA olarak çizilir ve [`diff::visual_regions`] ile
//!   farklılaşan piksel bölgeleri `[0, 1]` normalize kutulara dönüştürülür.

pub mod diff;

use crate::annotations::NormalizedPageRect;
use crate::job_worker::JobFailure;
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};

/// Bir belgeden okunacak en fazla kelime. Kelime başına ~100 bayt ile iki belge birlikte
/// ~100 MB eder; diff'in kendisi bundan küçüktür.
pub(crate) const MAX_COMPARE_WORDS: usize = 500_000;
/// Arayüze gönderilen en fazla değişiklik; fazlası `totalChanges` ile sayılır.
pub(crate) const MAX_COMPARE_CHANGES: usize = 5_000;
const MAX_SIDE_TEXT_CHARS: usize = 1_000;
const MAX_SIDE_RECTS: usize = 200;

/// Görsel piksel farkı için kanal başına tolerans (0..255).
pub(crate) const VISUAL_PIXEL_TOLERANCE: u8 = 16;
/// Görsel karşılaştırma hedef ölçeği (1.5 ≈ 108 DPI).
pub(crate) const VISUAL_TARGET_SCALE: f64 = 1.5;
/// Görsel karşılaştırma için tek kenar üst sınırı (piksel).
pub(crate) const VISUAL_MAX_DIMENSION_PX: u32 = 1_200;
/// Görsel olarak karşılaştırılacak en fazla eşleşen sayfa.
pub(crate) const MAX_VISUAL_COMPARE_PAGES: usize = 200;
/// Sayfa başına arayüze gönderilen en fazla görsel fark bölgesi.
pub(crate) const MAX_VISUAL_REGIONS_PER_PAGE: usize = 200;
/// Belge genelinde arayüze gönderilen en fazla görsel fark bölgesi.
pub(crate) const MAX_VISUAL_TOTAL_REGIONS: usize = 5_000;
/// İki sayfanın boyutunun farklı sayılması için point cinsinden eşik.
const SIZE_MISMATCH_TOLERANCE_PT: f64 = 1.0;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompareMode {
    Text,
    Visual,
    #[default]
    Both,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Inserted,
    Deleted,
    Replaced,
}

/// Bir değişikliğin bir belgedeki tarafı.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ComparedSide {
    /// Bu taraftaki kelimeler; ekleme ya da silmenin karşı tarafında boştur.
    pub text: String,
    pub text_truncated: bool,
    /// 0 tabanlı fiziksel sayfa. Boş tarafta, kelimelerin olacağı yerin sayfası.
    pub page_index: u32,
    /// Sayfanın `/Rotate` değeri; arayüz dikdörtgeni görünüme göre döndürürken kullanır.
    pub intrinsic_rotation: u16,
    /// Satır başına birleştirilmiş kelime kutuları, sayfanın etkin kutusuna göre normalize.
    pub rects: Vec<NormalizedPageRect>,
    /// Boş tarafta: kelimelerin olacağı yerin yanındaki kelimenin kutusu.
    pub near: Option<NormalizedPageRect>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ComparedChange {
    pub kind: ChangeKind,
    pub old: ComparedSide,
    pub new: ComparedSide,
}

/// Tek bir eşleşen sayfadaki görsel fark bölgeleri (açık belgenin görüntü uzayında).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisualPageDiff {
    pub page_index: u32,
    pub regions: Vec<NormalizedPageRect>,
    pub total_regions: usize,
    pub size_mismatch: bool,
    pub current_page_size_pt: [f32; 2],
    pub other_page_size_pt: [f32; 2],
}

/// Görsel karşılaştırma özeti ve fark içeren sayfalar.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisualComparison {
    pub pages: Vec<VisualPageDiff>,
    pub changed_pages: usize,
    pub total_regions: usize,
    pub compared_pages: u32,
    pub total_paired_pages: u32,
    pub truncated_pages: bool,
    pub truncated_regions: bool,
    pub size_mismatch_pages: usize,
    pub extra_pages_in_current: u32,
    pub extra_pages_in_other: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DocumentComparison {
    pub mode: CompareMode,
    /// Açık belge eski sürüm mü (`true`), yeni sürüm mü.
    pub current_is_old: bool,
    pub old_page_count: u32,
    pub new_page_count: u32,
    pub changes: Vec<ComparedChange>,
    /// Bulunan tüm değişiklikler; `changes` en fazla [`MAX_COMPARE_CHANGES`] tanesini taşır.
    pub total_changes: usize,
    pub old_words: usize,
    pub new_words: usize,
    pub visual: Option<VisualComparison>,
}

/// Bir sayfanın etkin kutusu (`left, bottom, width, height`, point) ve `/Rotate` değeri.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PageFrame {
    effective_box: [f64; 4],
    rotation: u16,
}

#[derive(Debug, Default)]
struct DocumentWords {
    words: Vec<diff::Word>,
    /// Sayfa başına; geometrisi okunamayan sayfa `None` (kelimeleri dikdörtgensiz kalır).
    pages: Vec<Option<PageFrame>>,
}

/// Açık belgeyi (`current`) seçilen belgeyle (`other`) karşılaştırır.
pub(crate) fn compare_documents<F>(
    pdfium: &Pdfium,
    current: &PdfDocument<'_>,
    other: &PdfDocument<'_>,
    current_is_old: bool,
    mode: CompareMode,
    mut check_cancelled: F,
) -> Result<DocumentComparison, JobFailure>
where
    F: FnMut() -> Result<(), JobFailure>,
{
    check_cancelled()?;
    let current_page_count = usize::from(current.pages().len());
    if current_page_count > crate::job_worker::MAX_JOB_PAGES {
        return Err(JobFailure::new(
            "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
            "Açık belgenin sayfa sayısı karşılaştırma sınırını aşıyor",
        ));
    }
    let other_page_count = usize::from(other.pages().len());
    if other_page_count > crate::job_worker::MAX_JOB_PAGES {
        return Err(JobFailure::new(
            "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
            "Seçilen belgenin sayfa sayısı karşılaştırma sınırını aşıyor",
        ));
    }
    let (old_page_count, new_page_count) = if current_is_old {
        (current_page_count as u32, other_page_count as u32)
    } else {
        (other_page_count as u32, current_page_count as u32)
    };

    let (changes, total_changes, old_words, new_words) = match mode {
        CompareMode::Text | CompareMode::Both => {
            let current_words = read_words(pdfium, current, "Açık belgenin", &mut check_cancelled)?;
            let other_words = read_words(pdfium, other, "Seçilen belgenin", &mut check_cancelled)?;
            let (old, new) = if current_is_old {
                (current_words, other_words)
            } else {
                (other_words, current_words)
            };
            let text_cmp = comparison_of(&old, &new, current_is_old);
            (
                text_cmp.changes,
                text_cmp.total_changes,
                text_cmp.old_words,
                text_cmp.new_words,
            )
        }
        CompareMode::Visual => (Vec::new(), 0, 0, 0),
    };

    let visual = match mode {
        CompareMode::Visual | CompareMode::Both => {
            Some(compare_visual_pages(current, other, &mut check_cancelled)?)
        }
        CompareMode::Text => None,
    };

    Ok(DocumentComparison {
        mode,
        current_is_old,
        old_page_count,
        new_page_count,
        changes,
        total_changes,
        old_words,
        new_words,
        visual,
    })
}

fn comparison_of(
    old: &DocumentWords,
    new: &DocumentWords,
    current_is_old: bool,
) -> DocumentComparison {
    let found = diff::compare(&old.words, &new.words);
    let total_changes = found.changes.len();
    let changes = found
        .changes
        .iter()
        .take(MAX_COMPARE_CHANGES)
        .map(|change| ComparedChange {
            kind: match change.kind {
                diff::Kind::Inserted => ChangeKind::Inserted,
                diff::Kind::Deleted => ChangeKind::Deleted,
                diff::Kind::Replaced => ChangeKind::Replaced,
            },
            old: side(&change.old, &old.pages),
            new: side(&change.new, &new.pages),
        })
        .collect();
    DocumentComparison {
        mode: CompareMode::Text,
        current_is_old,
        old_page_count: u32::try_from(old.pages.len()).unwrap_or(u32::MAX),
        new_page_count: u32::try_from(new.pages.len()).unwrap_or(u32::MAX),
        changes,
        total_changes,
        old_words: old.words.len(),
        new_words: new.words.len(),
        visual: None,
    }
}

fn compare_visual_pages<F>(
    current: &PdfDocument<'_>,
    other: &PdfDocument<'_>,
    check_cancelled: &mut F,
) -> Result<VisualComparison, JobFailure>
where
    F: FnMut() -> Result<(), JobFailure>,
{
    compare_visual_pages_with_limits(
        current,
        other,
        MAX_VISUAL_COMPARE_PAGES,
        MAX_VISUAL_REGIONS_PER_PAGE,
        MAX_VISUAL_TOTAL_REGIONS,
        check_cancelled,
    )
}

fn compare_visual_pages_with_limits<F>(
    current: &PdfDocument<'_>,
    other: &PdfDocument<'_>,
    max_pages: usize,
    max_regions_per_page: usize,
    max_total_regions: usize,
    check_cancelled: &mut F,
) -> Result<VisualComparison, JobFailure>
where
    F: FnMut() -> Result<(), JobFailure>,
{
    let current_count = usize::from(current.pages().len());
    let other_count = usize::from(other.pages().len());
    let total_paired = current_count.min(other_count);
    let compared = total_paired.min(max_pages);
    let truncated_pages = total_paired > max_pages;
    let extra_pages_in_current = current_count.saturating_sub(other_count) as u32;
    let extra_pages_in_other = other_count.saturating_sub(current_count) as u32;

    let mut pages = Vec::new();
    let mut total_regions = 0usize;
    let mut emitted_regions = 0usize;
    let mut truncated_regions = false;
    let mut size_mismatch_pages = 0usize;

    for page_index in 0..compared {
        check_cancelled()?;
        let page_idx_u16 = u16::try_from(page_index).map_err(|_| {
            JobFailure::new(
                "SESSION_JOB_COMPARE_VISUAL_FAILED",
                format!(
                    "{}. sayfa indeksi desteklenen sınırı aşıyor",
                    page_index + 1
                ),
            )
        })?;
        let cur_page = current.pages().get(page_idx_u16).map_err(|error| {
            JobFailure::new(
                "SESSION_JOB_COMPARE_VISUAL_FAILED",
                format!(
                    "Açık belgenin {}. sayfası okunamadı: {error}",
                    page_index + 1
                ),
            )
        })?;
        let oth_page = other.pages().get(page_idx_u16).map_err(|error| {
            JobFailure::new(
                "SESSION_JOB_COMPARE_VISUAL_FAILED",
                format!(
                    "Seçilen belgenin {}. sayfası okunamadı: {error}",
                    page_index + 1
                ),
            )
        })?;

        let (cur_w_pt, cur_h_pt) = validated_page_size_pt(&cur_page, "Açık belgenin", page_index)?;
        let (oth_w_pt, oth_h_pt) =
            validated_page_size_pt(&oth_page, "Seçilen belgenin", page_index)?;
        let size_mismatch = (cur_w_pt - oth_w_pt).abs() > SIZE_MISMATCH_TOLERANCE_PT
            || (cur_h_pt - oth_h_pt).abs() > SIZE_MISMATCH_TOLERANCE_PT;

        let (cur_w_px, cur_h_px) = visual_render_dimensions(cur_w_pt, cur_h_pt);
        let (oth_w_px, oth_h_px) = visual_render_dimensions(oth_w_pt, oth_h_pt);

        let (cur_rgba, cur_bw, cur_bh) =
            render_visual_page_rgba(&cur_page, cur_w_px, cur_h_px, "Açık belgenin", page_index)?;
        let (oth_rgba, oth_bw, oth_bh) = render_visual_page_rgba(
            &oth_page,
            oth_w_px,
            oth_h_px,
            "Seçilen belgenin",
            page_index,
        )?;

        // Always pass a = current, b = other so output boxes align with the displayed document.
        let raw_regions = diff::visual_regions(
            (&cur_rgba, cur_bw, cur_bh),
            (&oth_rgba, oth_bw, oth_bh),
            VISUAL_PIXEL_TOLERANCE,
        );
        // Drop both page bitmaps before storing normalized boxes.
        drop(cur_rgba);
        drop(oth_rgba);

        let normalized_regions: Vec<NormalizedPageRect> = raw_regions
            .into_iter()
            .filter_map(|rect| normalize_visual_region(rect, cur_bw, cur_bh))
            .collect();
        let page_total_regions = normalized_regions.len();

        if page_total_regions == 0 && !size_mismatch {
            continue;
        }
        if size_mismatch {
            size_mismatch_pages += 1;
        }
        total_regions += page_total_regions;

        let remaining_global = max_total_regions.saturating_sub(emitted_regions);
        let allowed = max_regions_per_page.min(remaining_global);
        if page_total_regions > allowed {
            truncated_regions = true;
        }
        let regions: Vec<NormalizedPageRect> =
            normalized_regions.into_iter().take(allowed).collect();
        emitted_regions += regions.len();

        pages.push(VisualPageDiff {
            page_index: page_index as u32,
            regions,
            total_regions: page_total_regions,
            size_mismatch,
            current_page_size_pt: [cur_w_pt as f32, cur_h_pt as f32],
            other_page_size_pt: [oth_w_pt as f32, oth_h_pt as f32],
        });
    }

    let changed_pages = pages.len();
    Ok(VisualComparison {
        pages,
        changed_pages,
        total_regions,
        compared_pages: compared as u32,
        total_paired_pages: total_paired as u32,
        truncated_pages,
        truncated_regions,
        size_mismatch_pages,
        extra_pages_in_current,
        extra_pages_in_other,
    })
}

fn validated_page_size_pt(
    page: &PdfPage<'_>,
    label: &str,
    page_index: usize,
) -> Result<(f64, f64), JobFailure> {
    let w_pt = f64::from(page.width().value);
    let h_pt = f64::from(page.height().value);
    if !w_pt.is_finite() || !h_pt.is_finite() || w_pt <= 0.0 || h_pt <= 0.0 {
        return Err(JobFailure::new(
            "SESSION_JOB_COMPARE_VISUAL_FAILED",
            format!("{label} {}. sayfasının boyutları geçersiz", page_index + 1),
        ));
    }
    Ok((w_pt, h_pt))
}

fn visual_render_dimensions(w_pt: f64, h_pt: f64) -> (u32, u32) {
    let max_dim = f64::from(VISUAL_MAX_DIMENSION_PX);
    let scale = VISUAL_TARGET_SCALE.min(max_dim / w_pt.max(h_pt));
    let w_px = (w_pt * scale).round().clamp(1.0, max_dim) as u32;
    let h_px = (h_pt * scale).round().clamp(1.0, max_dim) as u32;
    (w_px, h_px)
}

fn render_visual_page_rgba(
    page: &PdfPage<'_>,
    w_px: u32,
    h_px: u32,
    label: &str,
    page_index: usize,
) -> Result<(Vec<u8>, u32, u32), JobFailure> {
    let config = PdfRenderConfig::new()
        .set_target_size(w_px as i32, h_px as i32)
        .rotate(PdfPageRenderRotation::None, true)
        .clear_before_rendering(true)
        .set_clear_color(PdfColor::WHITE)
        .render_annotations(true)
        .render_form_data(true)
        .set_reverse_byte_order(true)
        .use_lcd_text_rendering(false)
        .use_print_quality(false);
    let bitmap = page.render_with_config(&config).map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_COMPARE_VISUAL_FAILED",
            format!(
                "{label} {}. sayfası görsel karşılaştırma için çizilemedi: {error}",
                page_index + 1
            ),
        )
    })?;
    let bw = u32::try_from(bitmap.width()).unwrap_or(0);
    let bh = u32::try_from(bitmap.height()).unwrap_or(0);
    let expected_len = (bw as usize)
        .checked_mul(bh as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    let rgba = bitmap.as_raw_bytes();
    if bw == 0 || bh == 0 || expected_len != Some(rgba.len()) {
        return Err(JobFailure::new(
            "SESSION_JOB_COMPARE_VISUAL_FAILED",
            format!(
                "{label} {}. sayfasının bitmap tamponu geçersiz",
                page_index + 1
            ),
        ));
    }
    Ok((rgba, bw, bh))
}

/// `[x0, y0, x1, y1]` (görüntü uzayında piksel, sol üst köken) → `[0.0, 1.0]` normalize kutu.
fn normalize_visual_region(
    rect: [u32; 4],
    width_px: u32,
    height_px: u32,
) -> Option<NormalizedPageRect> {
    if width_px == 0 || height_px == 0 || rect[2] <= rect[0] || rect[3] <= rect[1] {
        return None;
    }
    let w = width_px as f32;
    let h = height_px as f32;
    let x0 = (rect[0] as f32 / w).clamp(0.0, 1.0);
    let y0 = (rect[1] as f32 / h).clamp(0.0, 1.0);
    let x1 = (rect[2] as f32 / w).clamp(0.0, 1.0);
    let y1 = (rect[3] as f32 / h).clamp(0.0, 1.0);
    let out = NormalizedPageRect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    };
    let finite = [out.x, out.y, out.width, out.height]
        .iter()
        .all(|value| value.is_finite());
    (finite && out.width > 0.0 && out.height > 0.0).then_some(out)
}

fn side(side: &diff::Side, pages: &[Option<PageFrame>]) -> ComparedSide {
    let frame = pages.get(side.page).copied().flatten();
    let mut text: String = side.text.chars().take(MAX_SIDE_TEXT_CHARS).collect();
    let text_truncated = text.len() < side.text.len();
    if text_truncated {
        text.push('…');
    }
    let normalize = |rect: &[f64; 4]| frame.and_then(|frame| normalized(rect, frame));
    ComparedSide {
        text,
        text_truncated,
        page_index: u32::try_from(side.page).unwrap_or(u32::MAX),
        intrinsic_rotation: frame.map_or(0, |frame| frame.rotation),
        rects: side
            .rects
            .iter()
            .take(MAX_SIDE_RECTS)
            .filter_map(normalize)
            .collect(),
        near: side.near.as_ref().and_then(normalize),
    }
}

/// `[x0, y0, x1, y1]` (point, sol alt köken) → etkin kutuya göre `[0, 1]`, sol üst köken.
fn normalized(rect: &[f64; 4], frame: PageFrame) -> Option<NormalizedPageRect> {
    let [left, bottom, width, height] = frame.effective_box;
    let top = bottom + height;
    let out = NormalizedPageRect {
        x: ((rect[0] - left) / width) as f32,
        y: ((top - rect[3]) / height) as f32,
        width: ((rect[2] - rect[0]) / width) as f32,
        height: ((rect[3] - rect[1]) / height) as f32,
    };
    let finite = [out.x, out.y, out.width, out.height]
        .iter()
        .all(|value| value.is_finite());
    (finite && out.width > 0.0 && out.height > 0.0).then_some(out)
}

fn read_words<F>(
    pdfium: &Pdfium,
    document: &PdfDocument<'_>,
    label: &str,
    check_cancelled: &mut F,
) -> Result<DocumentWords, JobFailure>
where
    F: FnMut() -> Result<(), JobFailure>,
{
    let page_count = usize::from(document.pages().len());
    if page_count > crate::job_worker::MAX_JOB_PAGES {
        return Err(JobFailure::new(
            "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
            format!("{label} sayfa sayısı karşılaştırma sınırını aşıyor"),
        ));
    }
    let mut out = DocumentWords {
        words: Vec::new(),
        pages: Vec::with_capacity(page_count),
    };
    for (page_index, page) in document.pages().iter().enumerate() {
        check_cancelled()?;
        out.pages.push(page_frame(pdfium, &page));
        let text = page.text().map_err(|error| {
            JobFailure::new(
                "SESSION_JOB_COMPARE_TEXT_FAILED",
                format!(
                    "{label} {}. sayfasının metni okunamadı: {error}",
                    page_index + 1
                ),
            )
        })?;
        crate::worker::pdfium::for_each_word(&text, |word, [x0, y0, x1, y1]| {
            if word.is_empty() || x0 >= x1 || y0 >= y1 {
                return Ok(());
            }
            if out.words.len() >= MAX_COMPARE_WORDS {
                return Err(JobFailure::new(
                    "SESSION_JOB_COMPARE_WORD_LIMIT_EXCEEDED",
                    format!(
                        "{label} kelime sayısı karşılaştırma sınırını ({MAX_COMPARE_WORDS}) aşıyor"
                    ),
                ));
            }
            out.words.push(diff::Word {
                text: word.to_string(),
                page: page_index,
                rect: [x0.into(), y0.into(), x1.into(), y1.into()],
            });
            Ok(())
        })?;
    }
    Ok(out)
}

fn page_frame(pdfium: &Pdfium, page: &PdfPage<'_>) -> Option<PageFrame> {
    let geometry = crate::redaction::extract_page_geometry(pdfium, page)?;
    let effective = geometry.effective_box;
    Some(PageFrame {
        effective_box: [
            effective.left.into(),
            effective.bottom.into(),
            effective.width.into(),
            effective.height.into(),
        ],
        rotation: geometry.intrinsic_rotation.as_u16(),
    })
}

/// Test PDF'i: her sayfa satır satır Helvetica 12 pt metin (ilk satır taban çizgisi y=720,
/// x=72), isteğe bağlı CropBox ve `/Rotate` ile.
#[cfg(test)]
pub(crate) struct TestPage<'a> {
    pub lines: &'a [&'a str],
    pub crop_box: Option<[i64; 4]>,
    pub rotate: i64,
}

#[cfg(test)]
pub(crate) fn text_pdf(pages: &[TestPage<'_>]) -> Vec<u8> {
    use lopdf::content::{Content, Operation};
    use lopdf::{dictionary, Document, Object, Stream, StringFormat};

    let mut document = Document::with_version("1.7");
    let pages_id = document.new_object_id();
    let font_id = document.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let mut kids = Vec::new();
    for page in pages {
        let mut operations = Vec::new();
        for (line, text) in page.lines.iter().enumerate() {
            operations.extend([
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
                Operation::new("Td", vec![72.into(), (720 - 20 * line as i64).into()]),
                Operation::new(
                    "Tj",
                    vec![Object::String(
                        text.as_bytes().to_vec(),
                        StringFormat::Literal,
                    )],
                ),
                Operation::new("ET", vec![]),
            ]);
        }
        let content_id = document.add_object(Stream::new(
            dictionary! {},
            Content { operations }.encode().unwrap(),
        ));
        let mut dict = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
            "Rotate" => page.rotate,
        };
        if let Some(crop) = page.crop_box {
            dict.set(
                "CropBox",
                crop.iter().map(|&v| v.into()).collect::<Vec<Object>>(),
            );
        }
        kids.push(Object::Reference(document.add_object(dict)));
    }
    let count = kids.len() as i64;
    document.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }),
    );
    let catalog_id = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    document.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: PageFrame = PageFrame {
        effective_box: [0.0, 0.0, 600.0, 800.0],
        rotation: 0,
    };

    fn document(pages: &[&str]) -> DocumentWords {
        let mut out = DocumentWords::default();
        for (page, text) in pages.iter().enumerate() {
            out.pages.push(Some(FRAME));
            for (i, word) in text.split_whitespace().enumerate() {
                let x = 60.0 + 50.0 * i as f64;
                out.words.push(diff::Word {
                    text: word.into(),
                    page,
                    rect: [x, 700.0, x + 40.0, 720.0],
                });
            }
        }
        out
    }

    fn page<'a>(lines: &'a [&'a str]) -> TestPage<'a> {
        TestPage {
            lines,
            crop_box: None,
            rotate: 0,
        }
    }

    fn compare_pdfs(current: &[u8], other: &[u8], current_is_old: bool) -> DocumentComparison {
        compare_pdfs_with_mode(current, other, current_is_old, CompareMode::Both)
    }

    fn compare_pdfs_with_mode(
        current: &[u8],
        other: &[u8],
        current_is_old: bool,
        mode: CompareMode,
    ) -> DocumentComparison {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let current = pdfium.load_pdf_from_byte_slice(current, None).unwrap();
        let other = pdfium.load_pdf_from_byte_slice(other, None).unwrap();
        compare_documents(&pdfium, &current, &other, current_is_old, mode, || Ok(())).unwrap()
    }

    #[derive(Clone)]
    struct GraphicRect {
        /// [x, y, width, height] in PDF user space (bottom-left origin).
        rect: [f32; 4],
        /// [r, g, b] in 0.0..=1.0.
        rgb: [f32; 3],
    }

    #[derive(Clone)]
    struct VisualTestPage<'a> {
        media_box: [f32; 4],
        crop_box: Option<[f32; 4]>,
        rotate: i64,
        lines: &'a [&'a str],
        text_rgb: [f32; 3],
        rects: Vec<GraphicRect>,
    }

    impl<'a> Default for VisualTestPage<'a> {
        fn default() -> Self {
            Self {
                media_box: [0.0, 0.0, 612.0, 792.0],
                crop_box: None,
                rotate: 0,
                lines: &[],
                text_rgb: [0.0, 0.0, 0.0],
                rects: Vec::new(),
            }
        }
    }

    fn visual_pdf(pages: &[VisualTestPage<'_>]) -> Vec<u8> {
        use lopdf::content::{Content, Operation};
        use lopdf::{dictionary, Document, Object, Stream, StringFormat};

        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let mut kids = Vec::new();
        for page in pages {
            let mut operations = Vec::new();
            for graphic in &page.rects {
                operations.extend([
                    Operation::new(
                        "rg",
                        vec![
                            graphic.rgb[0].into(),
                            graphic.rgb[1].into(),
                            graphic.rgb[2].into(),
                        ],
                    ),
                    Operation::new(
                        "re",
                        vec![
                            graphic.rect[0].into(),
                            graphic.rect[1].into(),
                            graphic.rect[2].into(),
                            graphic.rect[3].into(),
                        ],
                    ),
                    Operation::new("f", vec![]),
                ]);
            }
            if !page.lines.is_empty() {
                operations.push(Operation::new(
                    "rg",
                    vec![
                        page.text_rgb[0].into(),
                        page.text_rgb[1].into(),
                        page.text_rgb[2].into(),
                    ],
                ));
                for (line, text) in page.lines.iter().enumerate() {
                    operations.extend([
                        Operation::new("BT", vec![]),
                        Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
                        Operation::new("Td", vec![72.into(), (720 - 20 * line as i64).into()]),
                        Operation::new(
                            "Tj",
                            vec![Object::String(
                                text.as_bytes().to_vec(),
                                StringFormat::Literal,
                            )],
                        ),
                        Operation::new("ET", vec![]),
                    ]);
                }
            }
            let content_id = document.add_object(Stream::new(
                dictionary! {},
                Content { operations }.encode().unwrap(),
            ));
            let mut dict = dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => page.media_box.iter().map(|&v| Object::Real(v)).collect::<Vec<Object>>(),
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => content_id,
                "Rotate" => page.rotate,
            };
            if let Some(crop) = page.crop_box {
                dict.set(
                    "CropBox",
                    crop.iter()
                        .map(|&v| Object::Real(v))
                        .collect::<Vec<Object>>(),
                );
            }
            kids.push(Object::Reference(document.add_object(dict)));
        }
        let count = kids.len() as i64;
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }),
        );
        let catalog_id =
            document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn pdfium_words_are_compared_and_located_on_their_pages() {
        let v1 = text_pdf(&[
            page(&["The quick brown fox", "jumps over the dog"]),
            page(&["Second page stays"]),
        ]);
        let v2 = text_pdf(&[
            page(&["The quick red fox", "jumps over the dog"]),
            page(&["Second page stays here"]),
        ]);
        let comparison = compare_pdfs(&v2, &v1, false);
        assert_eq!((comparison.old_words, comparison.new_words), (11, 12));
        let got: Vec<_> = comparison
            .changes
            .iter()
            .map(|c| {
                (
                    c.kind,
                    c.old.text.as_str(),
                    c.new.text.as_str(),
                    c.new.page_index,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (ChangeKind::Replaced, "brown", "red", 0),
                (ChangeKind::Inserted, "", "here", 1),
            ]
        );
        // "red" sits on the first line: baseline 720 of 792, after "The quick " at x=72.
        let rect = &comparison.changes[0].new.rects[0];
        assert!((0.15..0.35).contains(&rect.x), "{rect:?}");
        assert!((0.07..0.10).contains(&rect.y), "{rect:?}");
        assert!(rect.width > 0.0 && rect.width < 0.1, "{rect:?}");
        // The inserted word has no box in the old document, only its neighbour's.
        let inserted = &comparison.changes[1];
        assert!(inserted.old.rects.is_empty() && inserted.old.near.is_some());
        assert!(inserted.new.rects[0].x > 0.25, "{:?}", inserted.new.rects);
    }

    #[test]
    fn rects_are_relative_to_the_crop_box_and_carry_the_page_rotation() {
        let cropped = |lines| TestPage {
            lines,
            crop_box: Some([36, 396, 576, 756]),
            rotate: 90,
        };
        let v1 = text_pdf(&[cropped(&["alpha beta"])]);
        let v2 = text_pdf(&[cropped(&["alpha gamma"])]);
        let comparison = compare_pdfs(&v1, &v2, true);
        let change = &comparison.changes[0];
        assert_eq!(change.old.intrinsic_rotation, 90);
        let rect = &change.old.rects[0];
        // Baseline 720 is 36 pt under the crop box's top (756) of its 360 pt height. A
        // 12 pt line is ~0.035 of that height; against the 792 pt media box it would be
        // under 0.02.
        assert!((0.05..0.12).contains(&rect.y), "{rect:?}");
        assert!((0.025..0.045).contains(&rect.height), "{rect:?}");
        assert!(rect.x > (72.0 - 36.0) / 540.0, "{rect:?}");
    }

    #[test]
    fn identical_documents_have_no_changes() {
        let v1 = text_pdf(&[page(&["same words on the page"])]);
        let comparison = compare_pdfs(&v1, &v1, true);
        assert!(comparison.changes.is_empty());
        assert_eq!(comparison.total_changes, 0);
        assert_eq!(comparison.old_words, 5);
    }

    #[test]
    fn rects_are_normalized_to_the_effective_box_with_a_top_left_origin() {
        let frame = PageFrame {
            effective_box: [100.0, 50.0, 400.0, 200.0],
            rotation: 90,
        };
        let rect = normalized(&[150.0, 100.0, 250.0, 150.0], frame).unwrap();
        assert_eq!(
            rect,
            NormalizedPageRect {
                x: 0.125,
                y: 0.5,
                width: 0.25,
                height: 0.25
            }
        );
        assert!(normalized(&[150.0, 100.0, 150.0, 150.0], frame).is_none());
    }

    #[test]
    fn the_current_document_can_be_either_side() {
        let v1 = document(&["the quick brown fox"]);
        let v2 = document(&["the quick red fox"]);
        let as_old = comparison_of(&v1, &v2, true);
        assert_eq!(as_old.changes.len(), 1);
        let change = &as_old.changes[0];
        assert_eq!(change.kind, ChangeKind::Replaced);
        assert_eq!(
            (change.old.text.as_str(), change.new.text.as_str()),
            ("brown", "red")
        );
        assert_eq!(
            change.new.rects,
            [NormalizedPageRect {
                x: 0.266_666_68,
                y: 0.1,
                width: 0.066_666_67,
                height: 0.025
            }]
        );
        assert_eq!((as_old.old_words, as_old.new_words), (4, 4));

        let as_new = comparison_of(&v2, &v1, false);
        assert!(!as_new.current_is_old);
        assert_eq!(as_new.changes[0].old.text, "red");
    }

    #[test]
    fn a_one_sided_change_points_at_its_neighbour_in_the_other_document() {
        let old = document(&["alpha beta", "gamma delta"]);
        let new = document(&["alpha beta", "gamma"]);
        let comparison = comparison_of(&old, &new, true);
        let change = &comparison.changes[0];
        assert_eq!(change.kind, ChangeKind::Deleted);
        assert_eq!((change.old.page_index, change.new.page_index), (1, 1));
        assert!(change.new.rects.is_empty());
        assert!(change.new.near.is_some());
    }

    #[test]
    fn pages_without_geometry_keep_their_text_but_no_rects() {
        let mut old = document(&["one two"]);
        old.pages[0] = None;
        let new = document(&["one three"]);
        let comparison = comparison_of(&old, &new, true);
        let change = &comparison.changes[0];
        assert_eq!(change.old.text, "two");
        assert!(change.old.rects.is_empty());
        assert_eq!(change.new.rects.len(), 1);
    }

    #[test]
    fn long_sides_and_many_changes_are_capped() {
        let long = vec!["x"; MAX_SIDE_TEXT_CHARS].join(" ");
        let comparison = comparison_of(&document(&[""]), &document(&[&long]), true);
        let inserted = &comparison.changes[0].new;
        assert!(inserted.text_truncated);
        assert_eq!(inserted.text.chars().count(), MAX_SIDE_TEXT_CHARS + 1);
        assert!(inserted.rects.len() <= MAX_SIDE_RECTS);

        let old: Vec<String> = (0..MAX_COMPARE_CHANGES + 10)
            .map(|i| format!("a{i} same{i}"))
            .collect();
        let new: Vec<String> = (0..MAX_COMPARE_CHANGES + 10)
            .map(|i| format!("b{i} same{i}"))
            .collect();
        let comparison = comparison_of(
            &document(&[&old.join(" ")]),
            &document(&[&new.join(" ")]),
            true,
        );
        assert_eq!(comparison.total_changes, MAX_COMPARE_CHANGES + 10);
        assert_eq!(comparison.changes.len(), MAX_COMPARE_CHANGES);
    }

    #[test]
    fn the_wire_shape_is_camel_case() {
        let v1 = visual_pdf(&[VisualTestPage {
            lines: &["alpha beta"],
            rects: vec![GraphicRect {
                rect: [60.0, 200.0, 120.0, 80.0],
                rgb: [0.9, 0.1, 0.1],
            }],
            ..Default::default()
        }]);
        let v2 = visual_pdf(&[
            VisualTestPage {
                lines: &["alpha gamma"],
                rects: vec![GraphicRect {
                    rect: [60.0, 200.0, 120.0, 80.0],
                    rgb: [0.1, 0.2, 0.9],
                }],
                ..Default::default()
            },
            VisualTestPage::default(),
        ]);
        let comparison = compare_pdfs_with_mode(&v1, &v2, true, CompareMode::Both);
        let json = serde_json::to_value(&comparison).unwrap();
        assert_eq!(json["mode"], "both");
        assert_eq!(json["currentIsOld"], true);
        assert_eq!(json["oldPageCount"], 1);
        assert_eq!(json["newPageCount"], 2);
        assert_eq!(json["totalChanges"], 1);
        assert_eq!(json["changes"][0]["kind"], "replaced");
        assert_eq!(json["changes"][0]["new"]["pageIndex"], 0);
        assert_eq!(json["changes"][0]["new"]["intrinsicRotation"], 0);
        assert!(json["changes"][0]["old"]["near"].is_null());

        let visual = &json["visual"];
        assert!(visual.is_object());
        assert_eq!(visual["changedPages"], 1);
        assert!(visual["totalRegions"].as_u64().unwrap() >= 1);
        assert_eq!(visual["comparedPages"], 1);
        assert_eq!(visual["totalPairedPages"], 1);
        assert_eq!(visual["truncatedPages"], false);
        assert_eq!(visual["truncatedRegions"], false);
        assert_eq!(visual["sizeMismatchPages"], 0);
        assert_eq!(visual["extraPagesInCurrent"], 0);
        assert_eq!(visual["extraPagesInOther"], 1);
        let page0 = &visual["pages"][0];
        assert_eq!(page0["pageIndex"], 0);
        assert_eq!(page0["sizeMismatch"], false);
        assert!(page0["totalRegions"].as_u64().unwrap() >= 1);
        assert_eq!(
            page0["currentPageSizePt"],
            serde_json::json!([612.0, 792.0])
        );
        assert_eq!(page0["otherPageSizePt"], serde_json::json!([612.0, 792.0]));
        let region0 = &page0["regions"][0];
        assert!(region0["x"].is_number());
        assert!(region0["y"].is_number());
        assert!(region0["width"].is_number());
        assert!(region0["height"].is_number());
    }

    #[test]
    fn visual_identical_pages_produce_zero_regions() {
        let pdf = visual_pdf(&[VisualTestPage {
            lines: &["Identical text line"],
            rects: vec![GraphicRect {
                rect: [100.0, 300.0, 150.0, 100.0],
                rgb: [0.2, 0.5, 0.8],
            }],
            ..Default::default()
        }]);
        let comparison = compare_pdfs_with_mode(&pdf, &pdf, true, CompareMode::Both);
        assert!(comparison.changes.is_empty());
        let visual = comparison.visual.expect("visual comparison expected");
        assert!(visual.pages.is_empty());
        assert_eq!(visual.changed_pages, 0);
        assert_eq!(visual.total_regions, 0);
        assert_eq!(visual.compared_pages, 1);
        assert_eq!(visual.total_paired_pages, 1);
        assert_eq!(visual.size_mismatch_pages, 0);
    }

    #[test]
    fn visual_diff_detects_color_and_shape_changes_when_text_is_identical() {
        let a = visual_pdf(&[VisualTestPage {
            lines: &["Same contract clause"],
            text_rgb: [0.0, 0.0, 0.0],
            rects: vec![GraphicRect {
                rect: [300.0, 200.0, 120.0, 120.0],
                rgb: [0.1, 0.7, 0.2],
            }],
            ..Default::default()
        }]);
        let b = visual_pdf(&[VisualTestPage {
            lines: &["Same contract clause"],
            text_rgb: [0.0, 0.0, 0.0],
            rects: vec![GraphicRect {
                rect: [300.0, 200.0, 120.0, 120.0],
                rgb: [0.85, 0.1, 0.1],
            }],
            ..Default::default()
        }]);
        let comparison = compare_pdfs_with_mode(&a, &b, true, CompareMode::Both);
        assert!(comparison.changes.is_empty());
        assert_eq!(comparison.total_changes, 0);
        let visual = comparison.visual.expect("visual comparison expected");
        assert_eq!(visual.changed_pages, 1);
        assert_eq!(visual.pages.len(), 1);
        assert_eq!(visual.pages[0].page_index, 0);
        assert!(!visual.pages[0].regions.is_empty());
        // Rectangle is at x=[300..420]/612 ≈ [0.49..0.69], top-down y=[472..592]/792 ≈ [0.60..0.75].
        let rect = &visual.pages[0].regions[0];
        assert!((0.45..0.52).contains(&rect.x), "{rect:?}");
        assert!((0.56..0.63).contains(&rect.y), "{rect:?}");
        assert!((0.16..0.24).contains(&rect.width), "{rect:?}");
        assert!((0.12..0.20).contains(&rect.height), "{rect:?}");
    }

    #[test]
    fn visual_diff_detects_changes_on_scanned_no_text_pages() {
        let scanned_a = visual_pdf(&[VisualTestPage {
            rects: vec![GraphicRect {
                rect: [80.0, 500.0, 140.0, 90.0],
                rgb: [0.0, 0.0, 0.0],
            }],
            ..Default::default()
        }]);
        let scanned_b = visual_pdf(&[VisualTestPage {
            rects: vec![
                GraphicRect {
                    rect: [80.0, 500.0, 140.0, 90.0],
                    rgb: [0.0, 0.0, 0.0],
                },
                GraphicRect {
                    rect: [360.0, 120.0, 120.0, 80.0],
                    rgb: [0.0, 0.0, 0.0],
                },
            ],
            ..Default::default()
        }]);
        let both = compare_pdfs_with_mode(&scanned_a, &scanned_b, true, CompareMode::Both);
        assert_eq!((both.old_words, both.new_words), (0, 0));
        assert!(both.changes.is_empty());
        let visual = both.visual.expect("visual expected");
        assert_eq!(visual.changed_pages, 1);
        assert_eq!(visual.total_regions, 1);
        let region = &visual.pages[0].regions[0];
        // Second rect: x=[360..480]/612 ≈ [0.59..0.78], top-down y=[592..672]/792 ≈ [0.75..0.85].
        assert!((0.55..0.62).contains(&region.x), "{region:?}");
        assert!((0.72..0.78).contains(&region.y), "{region:?}");
    }

    #[test]
    fn visual_regions_respect_crop_box_and_intrinsic_rotations_90_180_270() {
        // MediaBox 600x800, CropBox [50, 100, 450, 700] => unrotated cropped size 400x600.
        // Mark in PDF user space: x in [70, 130], y in [600, 660]
        // => unrotated top-left normalized u in [0.05, 0.20], v in [0.0667, 0.1667].
        let crop = Some([50.0, 100.0, 450.0, 700.0]);
        let mark = GraphicRect {
            rect: [70.0, 600.0, 60.0, 60.0],
            rgb: [0.9, 0.0, 0.0],
        };
        let cases = [
            // (rotate, expected_display_size, expected_x_range, expected_y_range)
            // 90° CW: (u, v) -> (1 - v, u) => x in [0.833..0.933], y in [0.05..0.20]
            (90, [600.0, 400.0], 0.80..0.87, 0.02..0.09),
            // 180° CW: (u, v) -> (1 - u, 1 - v) => x in [0.80..0.95], y in [0.833..0.933]
            (180, [400.0, 600.0], 0.77..0.84, 0.80..0.87),
            // 270° CW: (u, v) -> (v, 1 - u) => x in [0.067..0.167], y in [0.80..0.95]
            (270, [600.0, 400.0], 0.04..0.10, 0.77..0.84),
        ];

        for (rotate, expected_size, x_range, y_range) in cases {
            let base = visual_pdf(&[VisualTestPage {
                media_box: [0.0, 0.0, 600.0, 800.0],
                crop_box: crop,
                rotate,
                ..Default::default()
            }]);
            let marked = visual_pdf(&[VisualTestPage {
                media_box: [0.0, 0.0, 600.0, 800.0],
                crop_box: crop,
                rotate,
                rects: vec![mark.clone()],
                ..Default::default()
            }]);
            // Verify both current_is_old=true and current_is_old=false place regions in current's display space.
            for current_is_old in [true, false] {
                let cmp =
                    compare_pdfs_with_mode(&marked, &base, current_is_old, CompareMode::Visual);
                let visual = cmp.visual.expect("visual expected");
                assert_eq!(visual.pages.len(), 1, "rotate={rotate}");
                let page_diff = &visual.pages[0];
                assert_eq!(
                    page_diff.current_page_size_pt, expected_size,
                    "rotate={rotate}"
                );
                assert!(!page_diff.size_mismatch, "rotate={rotate}");
                assert_eq!(page_diff.regions.len(), 1, "rotate={rotate}");
                let rect = &page_diff.regions[0];
                assert!(
                    x_range.contains(&rect.x),
                    "rotate={rotate} current_is_old={current_is_old}: {rect:?}"
                );
                assert!(
                    y_range.contains(&rect.y),
                    "rotate={rotate} current_is_old={current_is_old}: {rect:?}"
                );
                assert!(rect.x + rect.width <= 1.0001 && rect.y + rect.height <= 1.0001);
            }
        }
    }

    #[test]
    fn visual_size_mismatch_is_reported_even_with_zero_pixel_regions() {
        let blank_letter = visual_pdf(&[VisualTestPage {
            media_box: [0.0, 0.0, 612.0, 792.0],
            ..Default::default()
        }]);
        let blank_smaller = visual_pdf(&[VisualTestPage {
            media_box: [0.0, 0.0, 500.0, 700.0],
            ..Default::default()
        }]);
        let cmp = compare_pdfs_with_mode(&blank_letter, &blank_smaller, true, CompareMode::Visual);
        let visual = cmp.visual.expect("visual expected");
        assert_eq!(visual.size_mismatch_pages, 1);
        assert_eq!(visual.changed_pages, 1);
        assert_eq!(visual.total_regions, 0);
        assert_eq!(visual.pages.len(), 1);
        assert!(visual.pages[0].size_mismatch);
        assert!(visual.pages[0].regions.is_empty());
        assert_eq!(visual.pages[0].current_page_size_pt, [612.0, 792.0]);
        assert_eq!(visual.pages[0].other_page_size_pt, [500.0, 700.0]);

        // Differences <= 1.0 pt do not trigger size_mismatch.
        let within_tolerance = visual_pdf(&[VisualTestPage {
            media_box: [0.0, 0.0, 612.5, 791.5],
            ..Default::default()
        }]);
        let cmp_ok =
            compare_pdfs_with_mode(&blank_letter, &within_tolerance, true, CompareMode::Visual);
        let visual_ok = cmp_ok.visual.expect("visual expected");
        assert_eq!(visual_ok.size_mismatch_pages, 0);
        assert!(visual_ok.pages.is_empty());

        // Mismatched sizes with visual content do not panic and report both mismatch and regions.
        let marked_smaller = visual_pdf(&[VisualTestPage {
            media_box: [0.0, 0.0, 500.0, 700.0],
            rects: vec![GraphicRect {
                rect: [50.0, 50.0, 120.0, 120.0],
                rgb: [0.0, 0.0, 0.8],
            }],
            ..Default::default()
        }]);
        let cmp_marked =
            compare_pdfs_with_mode(&blank_letter, &marked_smaller, false, CompareMode::Visual);
        let visual_marked = cmp_marked.visual.expect("visual expected");
        assert_eq!(visual_marked.size_mismatch_pages, 1);
        assert_eq!(visual_marked.pages[0].current_page_size_pt, [612.0, 792.0]);
        assert_eq!(visual_marked.pages[0].other_page_size_pt, [500.0, 700.0]);
        assert!(!visual_marked.pages[0].regions.is_empty());
    }

    #[test]
    fn extra_pages_and_page_counts_are_reported_for_both_directions() {
        let three_pages = visual_pdf(&[
            VisualTestPage::default(),
            VisualTestPage::default(),
            VisualTestPage::default(),
        ]);
        let one_page = visual_pdf(&[VisualTestPage::default()]);

        let cur_longer_as_old =
            compare_pdfs_with_mode(&three_pages, &one_page, true, CompareMode::Both);
        assert_eq!(
            (
                cur_longer_as_old.old_page_count,
                cur_longer_as_old.new_page_count
            ),
            (3, 1)
        );
        let v1 = cur_longer_as_old.visual.unwrap();
        assert_eq!(v1.total_paired_pages, 1);
        assert_eq!(v1.compared_pages, 1);
        assert_eq!(v1.extra_pages_in_current, 2);
        assert_eq!(v1.extra_pages_in_other, 0);

        let cur_shorter_as_new =
            compare_pdfs_with_mode(&one_page, &three_pages, false, CompareMode::Both);
        assert_eq!(
            (
                cur_shorter_as_new.old_page_count,
                cur_shorter_as_new.new_page_count
            ),
            (3, 1)
        );
        let v2 = cur_shorter_as_new.visual.unwrap();
        assert_eq!(v2.total_paired_pages, 1);
        assert_eq!(v2.compared_pages, 1);
        assert_eq!(v2.extra_pages_in_current, 0);
        assert_eq!(v2.extra_pages_in_other, 2);
    }

    #[test]
    fn compare_modes_text_visual_and_both_behave_independently() {
        let a = text_pdf(&[page(&["hello old world"])]);
        let b = text_pdf(&[page(&["hello new world"])]);

        let text_only = compare_pdfs_with_mode(&a, &b, true, CompareMode::Text);
        assert_eq!(text_only.mode, CompareMode::Text);
        assert!(text_only.visual.is_none());
        assert_eq!(text_only.total_changes, 1);
        assert_eq!((text_only.old_words, text_only.new_words), (3, 3));
        assert_eq!((text_only.old_page_count, text_only.new_page_count), (1, 1));

        let visual_only = compare_pdfs_with_mode(&a, &b, true, CompareMode::Visual);
        assert_eq!(visual_only.mode, CompareMode::Visual);
        assert!(visual_only.changes.is_empty());
        assert_eq!(visual_only.total_changes, 0);
        assert_eq!((visual_only.old_words, visual_only.new_words), (0, 0));
        assert_eq!(
            (visual_only.old_page_count, visual_only.new_page_count),
            (1, 1)
        );
        let vis = visual_only.visual.expect("visual expected");
        assert_eq!(vis.changed_pages, 1);
        assert!(vis.total_regions >= 1);

        let both = compare_pdfs_with_mode(&a, &b, true, CompareMode::Both);
        assert_eq!(both.mode, CompareMode::Both);
        assert_eq!(both.total_changes, 1);
        assert_eq!((both.old_words, both.new_words), (3, 3));
        assert!(both.visual.expect("visual expected").total_regions >= 1);
    }

    #[test]
    fn visual_page_and_region_limits_truncate_and_preserve_true_counts() {
        assert_eq!(VISUAL_PIXEL_TOLERANCE, 16);
        assert_eq!(VISUAL_TARGET_SCALE, 1.5);
        assert_eq!(VISUAL_MAX_DIMENSION_PX, 1_200);
        assert_eq!(MAX_VISUAL_COMPARE_PAGES, 200);
        assert_eq!(MAX_VISUAL_REGIONS_PER_PAGE, 200);
        assert_eq!(MAX_VISUAL_TOTAL_REGIONS, 5_000);

        // Build 3 pages, each with 6 well-separated marks (> 24 pt apart so visual_regions does not merge them).
        let mut marks = Vec::new();
        for row in 0..3 {
            for col in 0..2 {
                marks.push(GraphicRect {
                    rect: [
                        60.0 + col as f32 * 220.0,
                        100.0 + row as f32 * 220.0,
                        24.0,
                        24.0,
                    ],
                    rgb: [0.0, 0.0, 0.0],
                });
            }
        }
        let blank_3 = visual_pdf(&[
            VisualTestPage::default(),
            VisualTestPage::default(),
            VisualTestPage::default(),
        ]);
        let marked_3 = visual_pdf(&[
            VisualTestPage {
                rects: marks.clone(),
                ..Default::default()
            },
            VisualTestPage {
                rects: marks.clone(),
                ..Default::default()
            },
            VisualTestPage {
                rects: marks,
                ..Default::default()
            },
        ]);

        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let doc_a = pdfium.load_pdf_from_byte_slice(&blank_3, None).unwrap();
        let doc_b = pdfium.load_pdf_from_byte_slice(&marked_3, None).unwrap();

        // Page truncation: max_pages = 2 on 3 paired pages.
        let page_capped =
            compare_visual_pages_with_limits(&doc_a, &doc_b, 2, 200, 5_000, &mut || Ok(()))
                .unwrap();
        assert!(page_capped.truncated_pages);
        assert!(!page_capped.truncated_regions);
        assert_eq!(page_capped.compared_pages, 2);
        assert_eq!(page_capped.total_paired_pages, 3);
        assert_eq!(page_capped.changed_pages, 2);
        assert_eq!(page_capped.total_regions, 12);

        // Per-page region cap = 2, global cap = 3 across 3 pages (true total = 18).
        let region_capped =
            compare_visual_pages_with_limits(&doc_a, &doc_b, 10, 2, 3, &mut || Ok(())).unwrap();
        assert!(!region_capped.truncated_pages);
        assert!(region_capped.truncated_regions);
        assert_eq!(region_capped.changed_pages, 3);
        assert_eq!(region_capped.total_regions, 18);
        assert_eq!(region_capped.pages[0].regions.len(), 2);
        assert_eq!(region_capped.pages[0].total_regions, 6);
        assert_eq!(region_capped.pages[1].regions.len(), 1);
        assert_eq!(region_capped.pages[1].total_regions, 6);
        assert_eq!(region_capped.pages[2].regions.len(), 0);
        assert_eq!(region_capped.pages[2].total_regions, 6);
    }

    #[test]
    fn cooperative_cancellation_stops_text_and_visual_compare() {
        let a = text_pdf(&[page(&["page one"]), page(&["page two"])]);
        let b = text_pdf(&[page(&["page one diff"]), page(&["page two diff"])]);
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let doc_a = pdfium.load_pdf_from_byte_slice(&a, None).unwrap();
        let doc_b = pdfium.load_pdf_from_byte_slice(&b, None).unwrap();

        for mode in [CompareMode::Text, CompareMode::Visual, CompareMode::Both] {
            let mut calls = 0usize;
            let err = compare_documents(&pdfium, &doc_a, &doc_b, true, mode, || {
                calls += 1;
                if calls >= 2 {
                    Err(JobFailure::new(
                        "SESSION_JOB_WORKER_CANCELLED",
                        "Belge karşılaştırma iptal edildi",
                    ))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert_eq!(err.code, "SESSION_JOB_WORKER_CANCELLED", "mode={mode:?}");
        }
    }

    #[test]
    fn visual_render_dimensions_stay_within_max_bounds() {
        assert_eq!(visual_render_dimensions(612.0, 792.0), (918, 1188));
        assert_eq!(visual_render_dimensions(595.28, 841.89), (848, 1200));
        assert_eq!(visual_render_dimensions(4000.0, 2000.0), (1200, 600));
        assert_eq!(visual_render_dimensions(0.01, 1000.0), (1, 1200));
    }
}
