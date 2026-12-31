mod enrich;
mod structured;
#[cfg(test)]
mod structured_tests;

pub(crate) use enrich::enrich_page_annotations;
pub(crate) use structured::add_annotation_reply_report;

use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure, DocumentIoStage,
};
use crate::incremental_save::{save_mutation_for_pages_with_credential, RawDocument, RawPage};
use crate::pdf_permissions::RequiredPermission;
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::os::raw::c_int;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Annotation IPC koordinat sözleşmesi: sayfanın görüntü uzayında normalize dikdörtgen.
///
/// Görüntü uzayı, PDFium'un sayfayı ek döndürme olmadan render ettiği bitmap'tir:
/// sayfanın `/Rotate`'i ve CropBox'ı uygulanmış, viewer rotation'ı uygulanmamış.
/// Köken sol-üst köşe, y aşağı doğru; `x`/`width` görüntü genişliğine, `y`/`height`
/// görüntü yüksekliğine bölünmüştür ve dikdörtgen [0, 1]² içinde kalır.
///
/// PDF user space'e (ve tersine) dönüşüm yalnız bu modülde, worker process'inde
/// PDFium'un `FPDF_DeviceToPage` dönüşümüyle yapılır (bkz. [`PageDisplayTransform`]).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct NormalizedPageRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Görüntü uzayında normalize nokta ([`NormalizedPageRect`] ile aynı uzay); mürekkep
/// (Ink) çizgileri bu noktaların dizileridir.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct NormalizedPoint {
    pub x: f32,
    pub y: f32,
}

/// Tek mürekkep açıklamasında en fazla çizgi ve çizgi başına en fazla nokta.
pub const MAX_INK_STROKES: usize = 64;
pub const MAX_INK_STROKE_POINTS: usize = 4_096;
/// Çokgen açıklamasında en fazla köşe sayısı.
pub const MAX_POLYGON_VERTICES: usize = 256;
/// Açıklama ve yanıt metni karakter sınırı.
pub const MAX_ANNOTATION_TEXT_CHARS: usize = 32_768;
/// Yazar (`/T`) karakter sınırı.
pub const MAX_AUTHOR_CHARS: usize = 255;
/// `/NM` veya `parentAnnotId` karakter sınırı.
pub const MAX_ANNOT_ID_CHARS: usize = 256;
/// İzin verilen standart Stamp `/Name` değerleri.
pub const STAMP_NAMES: &[&str] = &[
    "Approved",
    "Draft",
    "Confidential",
    "Reviewed",
    "Final",
    "NotApproved",
];
/// Line / Arrow için user space minimum uzunluk (pt).
pub(crate) const MIN_LINE_LENGTH_PT: f32 = 1.0;
const MIN_STROKE_WIDTH: f32 = 0.5;
const MAX_STROKE_WIDTH: f32 = 24.0;
const MIN_OPACITY: f32 = 0.05;
const MAX_OPACITY: f32 = 1.0;
const MIN_FONT_SIZE: f32 = 6.0;
const MAX_FONT_SIZE: f32 = 72.0;
/// Kare, daire ve mürekkep açıklamalarının çizgi kalınlığı (pt).
const SHAPE_BORDER_WIDTH: f32 = 2.0;

/// PDF user space dikdörtgeni (point): x = left, y = bottom. IPC'ye çıkmaz.
#[derive(Debug, Clone)]
pub(crate) struct RectData {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct AnnotationData {
    pub id: String,
    pub annot_type: String,
    pub color: String, // hex: #RRGGBB
    /// Annotation `/Rect`'inin görüntü uzayındaki karşılığı; bounds okunamazsa `None`.
    pub normalized_rect: Option<NormalizedPageRect>,
    pub contents: Option<String>,
    pub nm: Option<String>,
    pub parent_id: Option<String>,
    pub parent_nm: Option<String>,
    pub reply_type: Option<String>,
    pub author: Option<String>,
    pub modified_at: Option<String>,
    pub subject: Option<String>,
    pub stamp_name: Option<String>,
    pub line_endings: Option<[String; 2]>,
}

/// Yeni annotation seçenekleri (Madde 17). Bincode'da kullanılmaz; yalnız Tauri JSON IPC ve
/// job worker JSON recipe'sinde taşınır.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnnotationOptions {
    #[serde(default)]
    pub points: Option<Vec<NormalizedPoint>>,
    #[serde(default)]
    pub stroke_width: Option<f32>,
    #[serde(default)]
    pub fill_color: Option<String>,
    #[serde(default)]
    pub opacity: Option<f32>,
    #[serde(default)]
    pub line_ending: Option<String>,
    #[serde(default)]
    pub font_size: Option<f32>,
    #[serde(default)]
    pub stamp_name: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
}

pub(crate) fn new_annotation_nm() -> String {
    format!("ag-{}", uuid::Uuid::new_v4())
}

/// Normalize sınır toleransı: frontend'in [0, 1]'e kıstığı değerlerdeki float hatası.
const NORMALIZED_RECT_EPSILON: f32 = 1e-4;

/// Görüntü uzayı → PDF user space dönüşümünün örneklendiği sabit cihaz boyutu (px).
/// Yalnız köşeler örneklendiğinden sonuç bu değerden bağımsızdır.
const DISPLAY_SAMPLE_PIXELS: Pixels = 1000;

/// Sayfanın normalize görüntü uzayı ile PDF user space arasındaki afin dönüşüm.
///
/// `/Rotate` ve CropBox formülle türetilmez: PDFium'un kendi `FPDF_DeviceToPage`
/// dönüşümü ek döndürmesiz bir cihaz dikdörtgeninin üç köşesinde örneklenir
/// (sol-üst, sağ-üst, sol-alt). PDFium sayfa görüntüsünü cihaz dikdörtgenine
/// köşeden köşeye eşlediği için köşe örnekleri tam dönüşümü verir; render ve
/// metin geometrisi de aynı matristen geldiğinden annotation render edilen
/// görüntüde frontend'in gördüğü yere düşer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PageDisplayTransform {
    /// Görüntü (0, 0) noktasının user space karşılığı.
    origin: [f64; 2],
    /// Görüntü (1, 0) − (0, 0).
    x_axis: [f64; 2],
    /// Görüntü (0, 1) − (0, 0).
    y_axis: [f64; 2],
}

impl PageDisplayTransform {
    pub(crate) fn for_page(page: &PdfPage<'_>) -> Result<Self, String> {
        let config =
            PdfRenderConfig::new().set_fixed_size(DISPLAY_SAMPLE_PIXELS, DISPLAY_SAMPLE_PIXELS);
        let sample = |x: Pixels, y: Pixels| {
            page.pixels_to_points(x, y, &config)
                .map(|(page_x, page_y)| [f64::from(page_x.value), f64::from(page_y.value)])
                .map_err(|error| format!("PDFium görüntü → sayfa dönüşümü başarısız: {error}"))
        };
        let origin = sample(0, 0)?;
        let right = sample(DISPLAY_SAMPLE_PIXELS, 0)?;
        let bottom = sample(0, DISPLAY_SAMPLE_PIXELS)?;
        Self::from_corners(origin, right, bottom)
    }

    fn from_corners(origin: [f64; 2], right: [f64; 2], bottom: [f64; 2]) -> Result<Self, String> {
        let transform = Self {
            origin,
            x_axis: [right[0] - origin[0], right[1] - origin[1]],
            y_axis: [bottom[0] - origin[0], bottom[1] - origin[1]],
        };
        let determinant = transform.determinant();
        if !determinant.is_finite() || determinant.abs() < f64::EPSILON {
            return Err("Sayfa görüntü dönüşümü tekil; sayfa boyutu geçersiz".to_string());
        }
        Ok(transform)
    }

    /// Görüntü kökeninin user space karşılığı ve normalize görüntü eksenleri:
    /// `(origin, x_axis, y_axis)`.
    pub(crate) fn parts(&self) -> ([f64; 2], [f64; 2], [f64; 2]) {
        (self.origin, self.x_axis, self.y_axis)
    }

    fn determinant(&self) -> f64 {
        self.x_axis[0] * self.y_axis[1] - self.y_axis[0] * self.x_axis[1]
    }

    fn display_to_user(&self, [u, v]: [f64; 2]) -> [f64; 2] {
        [
            self.origin[0] + u * self.x_axis[0] + v * self.y_axis[0],
            self.origin[1] + u * self.x_axis[1] + v * self.y_axis[1],
        ]
    }

    fn user_to_display(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let (dx, dy) = (x - self.origin[0], y - self.origin[1]);
        let determinant = self.determinant();
        [
            (dx * self.y_axis[1] - dy * self.y_axis[0]) / determinant,
            (self.x_axis[0] * dy - self.x_axis[1] * dx) / determinant,
        ]
    }

    /// Görüntü uzayı noktasının user space karşılığı.
    pub(crate) fn normalized_to_user_point(&self, point: &NormalizedPoint) -> [f32; 2] {
        let [x, y] = self.display_to_user([f64::from(point.x), f64::from(point.y)]);
        [x as f32, y as f32]
    }

    /// Görüntü uzayı dikdörtgeninin user space'teki eksen hizalı karşılığı.
    /// `/Rotate` 90'ın katı olduğundan köşeler yine eksen hizalı bir dikdörtgen oluşturur.
    pub(crate) fn normalized_to_user_rect(&self, rect: &NormalizedPageRect) -> RectData {
        let [left, bottom, right, top] = bounding_box(
            [
                [rect.x, rect.y],
                [rect.x + rect.width, rect.y],
                [rect.x, rect.y + rect.height],
                [rect.x + rect.width, rect.y + rect.height],
            ]
            .map(|[u, v]| self.display_to_user([f64::from(u), f64::from(v)])),
        );
        RectData {
            x: left as f32,
            y: bottom as f32,
            width: (right - left) as f32,
            height: (top - bottom) as f32,
        }
    }

    pub(crate) fn user_to_normalized_rect(&self, rect: &RectData) -> NormalizedPageRect {
        let [left, top, right, bottom] = bounding_box(
            [
                [rect.x, rect.y],
                [rect.x + rect.width, rect.y],
                [rect.x, rect.y + rect.height],
                [rect.x + rect.width, rect.y + rect.height],
            ]
            .map(|[x, y]| self.user_to_display([f64::from(x), f64::from(y)])),
        );
        NormalizedPageRect {
            x: left as f32,
            y: top as f32,
            width: (right - left) as f32,
            height: (bottom - top) as f32,
        }
    }
}

/// Noktaların eksen hizalı sınır kutusu: [min_x, min_y, max_x, max_y].
fn bounding_box(points: [[f64; 2]; 4]) -> [f64; 4] {
    points.iter().fold(
        [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ],
        |[min_x, min_y, max_x, max_y], [x, y]| {
            [min_x.min(*x), min_y.min(*y), max_x.max(*x), max_y.max(*y)]
        },
    )
}

fn open_pdfium_doc<'a>(
    pdfium: &'a Pdfium,
    file_path: &str,
    password: Option<&'a str>,
) -> Result<PdfDocument<'a>, String> {
    let path = Path::new(file_path);
    if !path.exists() {
        return Err("Dosya bulunamadı".to_string());
    }

    pdfium
        .load_pdf_from_file(path, password)
        .map_err(|e| format!("Pdfium açılamadı: {:?}", e))
}

fn hex_to_rgb(hex: &str) -> (u8, u8, u8) {
    let hex = hex.trim_start_matches('#');
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..2], 16).unwrap_or(0);
        let g = u8::from_str_radix(&hex[2..4], 16).unwrap_or(0);
        let b = u8::from_str_radix(&hex[4..6], 16).unwrap_or(0);
        (r, g, b)
    } else {
        (0, 0, 0)
    }
}

pub(crate) fn rgb_to_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{:02X}{:02X}{:02X}", r, g, b)
}

#[derive(Clone, Debug)]
struct AnnotationFingerprint {
    annotation_type: String,
    bounds: [f32; 4],
    contents: Option<String>,
}

impl AnnotationFingerprint {
    fn matches(&self, other: &Self) -> bool {
        self.annotation_type == other.annotation_type
            && self.contents == other.contents
            && self
                .bounds
                .iter()
                .zip(other.bounds)
                .all(|(left, right)| (*left - right).abs() <= 0.01)
    }
}

fn build_annotation_fingerprint<E: std::fmt::Display>(
    annotation_type: String,
    bounds: Result<PdfRect, E>,
    contents: Option<String>,
) -> Result<AnnotationFingerprint, DocumentIoFailure> {
    let bounds = bounds.map_err(|error| {
        DocumentIoFailure::invariant(format!("Annotation bounds okunamadı: {error}"))
    })?;
    Ok(AnnotationFingerprint {
        annotation_type,
        bounds: [
            bounds.left().value,
            bounds.bottom().value,
            bounds.right().value,
            bounds.top().value,
        ],
        contents: contents.filter(|contents| !contents.is_empty()),
    })
}

fn annotation_fingerprint(
    annotation: &PdfPageAnnotation<'_>,
) -> Result<AnnotationFingerprint, DocumentIoFailure> {
    build_annotation_fingerprint(
        format!("{:?}", annotation.annotation_type()),
        annotation.bounds(),
        annotation.contents(),
    )
}

fn page_annotation_fingerprints(
    document: &PdfDocument<'_>,
    page_index: u16,
) -> Result<Vec<AnnotationFingerprint>, DocumentIoFailure> {
    let page = document.pages().get(page_index).map_err(|error| {
        DocumentIoFailure::invariant(format!(
            "Sayfa {page_index} annotation doğrulaması için açılamadı: {error}"
        ))
    })?;
    let annotations = page.annotations();
    (0..annotations.len())
        .map(|index| {
            annotations
                .get(index)
                .map_err(|error| {
                    DocumentIoFailure::invariant(format!("Annotation {index} okunamadı: {error}"))
                })
                .and_then(|annotation| annotation_fingerprint(&annotation))
        })
        .collect()
}

fn validate_page_index(
    document: &PdfDocument<'_>,
    page_index: u32,
) -> Result<u16, DocumentIoFailure> {
    let page_count = document.pages().len();
    if page_index >= page_count as u32 {
        return Err(DocumentIoFailure::preflight(format!(
            "Sayfa indeksi aralık dışında: {page_index} >= {page_count}"
        )));
    }
    Ok(page_count)
}

pub(crate) fn validate_normalized_rect(rect: &NormalizedPageRect) -> Result<(), DocumentIoFailure> {
    let values = [rect.x, rect.y, rect.width, rect.height];
    if !values.iter().all(|value| value.is_finite()) || rect.width <= 0.0 || rect.height <= 0.0 {
        return Err(DocumentIoFailure::preflight(
            "Annotation rect değerleri finite olmalı; width ve height pozitif olmalı",
        ));
    }
    let within_page = |start: f32, extent: f32| {
        start >= -NORMALIZED_RECT_EPSILON && start + extent <= 1.0 + NORMALIZED_RECT_EPSILON
    };
    if !within_page(rect.x, rect.width) || !within_page(rect.y, rect.height) {
        return Err(DocumentIoFailure::preflight(
            "Annotation rect normalize görüntü uzayında [0, 1] aralığında olmalı",
        ));
    }
    Ok(())
}

pub(crate) fn rect_data_from_pdf_rect(bounds: &PdfRect) -> RectData {
    RectData {
        x: bounds.left().value,
        y: bounds.bottom().value,
        width: bounds.width().value,
        height: bounds.height().value,
    }
}

/// `RectData` PDF user space'te x = left, y = bottom taşır (bkz. `read_page_annotations`).
/// pdfium-render `PdfRect::new` argüman sırası (bottom, left, top, right)'tır.
fn pdf_rect_from_rect_data(rect: &RectData) -> PdfRect {
    PdfRect::new(
        PdfPoints::new(rect.y),
        PdfPoints::new(rect.x),
        PdfPoints::new(rect.y + rect.height),
        PdfPoints::new(rect.x + rect.width),
    )
}

/// Text markup (Highlight/Underline) için tek dikdörtgenlik `/QuadPoints`.
///
/// Sıra: (x1, y1) üst-sol, (x2, y2) üst-sağ, (x3, y3) alt-sol, (x4, y4) alt-sağ.
/// PDF 1.7 §12.5.6.10 metni saat yönü tersine sıra tarif eder; ancak Acrobat bu
/// "Z" sırasını yazar/bekler ve PDFium da aynı varsayımla okur
/// (`CPDF_Annot::RectFromQuadPoints`: sol-alt = (x3, y3), sağ-üst = (x2, y2)).
/// pdfium-render `PdfQuadPoints::from_rect` alt-soldan başlayan saat yönü tersi
/// sıra üretir; PDFium onu sıfır genişlikli bir dikdörtgen olarak okur ve
/// görünüm akışı boş kalır. Bu yüzden `from_rect` kullanılmaz.
fn text_markup_quad_points(bounds: &PdfRect) -> PdfQuadPoints {
    PdfQuadPoints::new(
        bounds.left(),
        bounds.top(),
        bounds.right(),
        bounds.top(),
        bounds.left(),
        bounds.bottom(),
        bounds.right(),
        bounds.bottom(),
    )
}

/// Kaydedilen dosyada açık `/AP /N` görünüm akışı taşıması gereken tipler (pdfium-render
/// adlarıyla). Hepsinin akışını PDFium'un `CPDF_GenerateAP`'ı üretir.
fn requires_generated_appearance(annotation_type: &str) -> bool {
    matches!(
        annotation_type,
        "Highlight" | "Underline" | "Strikeout" | "Squiggly" | "Square" | "Circle" | "Ink"
    )
}

const FPDF_ANNOT_TEXT: FPDF_ANNOTATION_SUBTYPE = 1;
const FPDF_ANNOT_SQUARE: FPDF_ANNOTATION_SUBTYPE = 5;
const FPDF_ANNOT_CIRCLE: FPDF_ANNOTATION_SUBTYPE = 6;
const FPDF_ANNOT_HIGHLIGHT: FPDF_ANNOTATION_SUBTYPE = 9;
const FPDF_ANNOT_UNDERLINE: FPDF_ANNOTATION_SUBTYPE = 10;
const FPDF_ANNOT_SQUIGGLY: FPDF_ANNOTATION_SUBTYPE = 11;
const FPDF_ANNOT_STRIKEOUT: FPDF_ANNOTATION_SUBTYPE = 12;
const FPDF_ANNOT_INK: FPDF_ANNOTATION_SUBTYPE = 15;
const FPDF_ANNOT_FLAG_HIDDEN: c_int = 1 << 1;
const COLORTYPE_COLOR: FPDFANNOT_COLORTYPE = 0;
const COLORTYPE_INTERIOR_COLOR: FPDFANNOT_COLORTYPE = 1;
/// `FPDF_RenderPageBitmap` bayrağı: etkileşim gerektirmeyen annotation'ları da çiz.
const RENDER_ANNOTATIONS: c_int = 0x01;

/// Ham PDFium annotation handle'ı; düşerken kapanır.
struct RawAnnotation<'p> {
    bindings: &'p dyn PdfiumLibraryBindings,
    handle: FPDF_ANNOTATION,
    _page: std::marker::PhantomData<&'p RawPage<'p>>,
}

impl<'p> RawAnnotation<'p> {
    fn wrap(page: &'p RawPage<'_>, handle: FPDF_ANNOTATION) -> Option<Self> {
        (!handle.is_null()).then_some(Self {
            bindings: page.bindings,
            handle,
            _page: std::marker::PhantomData,
        })
    }

    fn create(
        page: &'p RawPage<'_>,
        subtype: FPDF_ANNOTATION_SUBTYPE,
        name: &str,
    ) -> Result<Self, DocumentIoFailure> {
        Self::wrap(
            page,
            page.bindings.FPDFPage_CreateAnnot(page.handle, subtype),
        )
        .ok_or_else(|| DocumentIoFailure::write(format!("{name} annotation oluşturulamadı")))
    }

    fn get(page: &'p RawPage<'_>, index: c_int) -> Result<Self, DocumentIoFailure> {
        Self::wrap(page, page.bindings.FPDFPage_GetAnnot(page.handle, index))
            .ok_or_else(|| DocumentIoFailure::write(format!("Annotation {index} okunamadı")))
    }

    fn check(&self, ok: FPDF_BOOL, what: &str) -> Result<(), DocumentIoFailure> {
        if self.bindings.is_true(ok) {
            Ok(())
        } else {
            Err(DocumentIoFailure::write(format!(
                "Annotation {what} ayarlanamadı"
            )))
        }
    }

    fn set_string(&self, key: &str, value: &str) -> Result<(), DocumentIoFailure> {
        self.check(
            self.bindings
                .FPDFAnnot_SetStringValue_str(self.handle, key, value),
            key,
        )
    }

    fn set_color(
        &self,
        color_type: FPDFANNOT_COLORTYPE,
        (red, green, blue): (u8, u8, u8),
    ) -> Result<(), DocumentIoFailure> {
        let ok = self.bindings.FPDFAnnot_SetColor(
            self.handle,
            color_type,
            u32::from(red),
            u32::from(green),
            u32::from(blue),
            255,
        );
        self.check(ok, "rengi")
    }

    fn set_rect(&self, bounds: &PdfRect) -> Result<(), DocumentIoFailure> {
        let rect = FS_RECTF {
            left: bounds.left().value,
            top: bounds.top().value,
            right: bounds.right().value,
            bottom: bounds.bottom().value,
        };
        self.check(
            self.bindings.FPDFAnnot_SetRect(self.handle, &rect),
            "bounds",
        )
    }

    fn set_border_width(&self, width: f32) -> Result<(), DocumentIoFailure> {
        self.check(
            self.bindings
                .FPDFAnnot_SetBorder(self.handle, 0.0, 0.0, width),
            "kenarlığı",
        )
    }

    fn add_ink_stroke(&self, points: &[FS_POINTF]) -> Result<(), DocumentIoFailure> {
        let index =
            self.bindings
                .FPDFAnnot_AddInkStroke(self.handle, points.as_ptr(), points.len() as _);
        if index < 0 {
            return Err(DocumentIoFailure::write("Mürekkep çizgisi eklenemedi"));
        }
        Ok(())
    }

    fn rect(&self) -> Result<[f32; 4], DocumentIoFailure> {
        let mut rect = FS_RECTF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        self.check(
            self.bindings.FPDFAnnot_GetRect(self.handle, &mut rect),
            "bounds okuması",
        )?;
        Ok([rect.left, rect.bottom, rect.right, rect.top])
    }

    fn append_quad_points(&self, quad: &PdfQuadPoints) -> Result<(), DocumentIoFailure> {
        let raw = FS_QUADPOINTSF {
            x1: quad.x1.value,
            y1: quad.y1.value,
            x2: quad.x2.value,
            y2: quad.y2.value,
            x3: quad.x3.value,
            y3: quad.y3.value,
            x4: quad.x4.value,
            y4: quad.y4.value,
        };
        self.check(
            self.bindings
                .FPDFAnnot_AppendAttachmentPoints(self.handle, &raw),
            "QuadPoints",
        )
    }
}

impl Drop for RawAnnotation<'_> {
    fn drop(&mut self) {
        self.bindings.FPDFPage_CloseAnnot(self.handle);
    }
}

/// Mürekkep çizgilerinin sınır kutusu, çizgi kalınlığının yarısı kadar genişletilmiş.
fn ink_bounds(strokes: &[Vec<FS_POINTF>], width: f32) -> PdfRect {
    let points = strokes.iter().flatten();
    let (mut left, mut bottom, mut right, mut top) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for point in points {
        left = left.min(point.x);
        bottom = bottom.min(point.y);
        right = right.max(point.x);
        top = top.max(point.y);
    }
    let pad = width / 2.0;
    PdfRect::new(
        PdfPoints::new(bottom - pad),
        PdfPoints::new(left - pad),
        PdfPoints::new(top + pad),
        PdfPoints::new(right + pad),
    )
}

/// pdfium-render'ın annotation tarihleriyle aynı biçim (UTC): `D:YYYYMMDDHHmmSSZ00'00'`.
fn pdf_date_utc(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let of_day = seconds % 86_400;
    format!(
        "D:{year:04}{month:02}{day:02}{:02}{:02}{:02}Z00'00'",
        of_day / 3_600,
        of_day % 3_600 / 60,
        of_day % 60
    )
}

/// 1970-01-01'den itibaren gün sayısını proleptik Gregoryen takvim tarihine çevirir
/// (Howard Hinnant, "chrono-Compatible Low-Level Date Algorithms", `civil_from_days`).
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Sayfanın son annotation'ı için normal görünüm akışını (`/AP /N`) PDFium'a ürettirir.
///
/// PDFium'un kendi AP üreticisi (`CPDF_GenerateAP`), `/AP`'si olmayan ve gizli olmayan
/// annotation'lar için sayfa annotation'larla render edilirken çalışır ve akışı annotation
/// sözlüğüne yazar; ardından yapılan kayıt bu akışı dosyaya taşır. Highlight için `/C`
/// renginde `re f` dolgusu ve `/BM /Multiply` ExtGState'i, Underline için dikdörtgenin altında
/// 1 pt `/C` renginde çizgi üretir.
///
/// Sayfadaki diğer annotation'lar render süresince gizlenir; aksi halde onların görünümleri de
/// dosyaya kalıcı olarak yazılırdı. Bayrakları sonra geri yüklenir (`/F` hiç yoksa anlamca
/// eşdeğer `/F 0` olarak yazılır).
fn generate_last_annotation_appearance(page: &RawPage<'_>) -> Result<(), DocumentIoFailure> {
    let target = page.bindings.FPDFPage_GetAnnotCount(page.handle) - 1;
    if target < 0 {
        return Err(DocumentIoFailure::invariant(
            "Görünüm akışı üretilecek annotation bulunamadı",
        ));
    }
    generate_annotation_appearances_batch(page, 0..target)
}

/// Sayfadaki yeni annotation'lar için normal görünüm akışlarını (`/AP /N`) tek bir render
/// geçişinde PDFium'a ürettirir. `hide_indices` içindeki annotation'lar (ör. önceden var olanlar
/// veya `Text` notları) render süresince gizlenir ve ardından görünürlük bayrakları geri yüklenir.
fn generate_annotation_appearances_batch(
    page: &RawPage<'_>,
    hide_indices: impl IntoIterator<Item = c_int>,
) -> Result<(), DocumentIoFailure> {
    let bindings = page.bindings;
    let mut hidden_for_render = Vec::new();
    for index in hide_indices {
        let annotation = RawAnnotation::get(page, index)?;
        let flags = bindings.FPDFAnnot_GetFlags(annotation.handle);
        if flags & FPDF_ANNOT_FLAG_HIDDEN == 0 {
            if !bindings.is_true(
                bindings.FPDFAnnot_SetFlags(annotation.handle, flags | FPDF_ANNOT_FLAG_HIDDEN),
            ) {
                return Err(DocumentIoFailure::write(format!(
                    "Annotation {index} gizlenemedi"
                )));
            }
            hidden_for_render.push((index, flags));
        }
    }

    // Bitmap içeriği kullanılmaz; yalnız PDFium'un annotation listesini kurması gerekir.
    let rendered = render_annotations_once(page);

    for (index, flags) in hidden_for_render {
        let annotation = RawAnnotation::get(page, index)?;
        if !bindings.is_true(bindings.FPDFAnnot_SetFlags(annotation.handle, flags)) {
            return Err(DocumentIoFailure::write(format!(
                "Annotation {index} görünürlüğü geri yüklenemedi"
            )));
        }
    }
    rendered
}

fn render_annotations_once(page: &RawPage<'_>) -> Result<(), DocumentIoFailure> {
    const WIDTH: c_int = 16;
    let bindings = page.bindings;
    let page_width = bindings.FPDF_GetPageWidthF(page.handle);
    let page_height = bindings.FPDF_GetPageHeightF(page.handle);
    let height = if page_width > 0.0 && page_height.is_finite() {
        ((WIDTH as f32 * page_height / page_width).round() as c_int).clamp(1, 4_096)
    } else {
        WIDTH
    };
    let bitmap = bindings.FPDFBitmap_Create(WIDTH, height, 0);
    if bitmap.is_null() {
        return Err(DocumentIoFailure::write(
            "Annotation görünüm akışı üretilemedi: bitmap oluşturulamadı",
        ));
    }
    bindings.FPDFBitmap_FillRect(bitmap, 0, 0, WIDTH, height, 0xFFFF_FFFF);
    bindings.FPDF_RenderPageBitmap(
        bitmap,
        page.handle,
        0,
        0,
        WIDTH,
        height,
        0,
        RENDER_ANNOTATIONS,
    );
    bindings.FPDFBitmap_Destroy(bitmap);
    Ok(())
}

fn last_annotation_has_appearance_objects(
    document: &PdfDocument<'_>,
    page_index: u16,
) -> Result<bool, DocumentIoFailure> {
    let page = document.pages().get(page_index).map_err(|error| {
        DocumentIoFailure::invariant(format!(
            "Sayfa {page_index} görünüm akışı doğrulaması için açılamadı: {error}"
        ))
    })?;
    let annotations = page.annotations();
    let last = annotations
        .len()
        .checked_sub(1)
        .ok_or_else(|| DocumentIoFailure::invariant("Doğrulanacak annotation bulunamadı"))
        .and_then(|index| {
            annotations.get(index).map_err(|error| {
                DocumentIoFailure::invariant(format!("Annotation {index} okunamadı: {error}"))
            })
        })?;
    // FPDFAnnot_GetObjectCount AP üretmez; yalnız dosyadaki `/AP /N` akışını sayar.
    Ok(!last.objects().is_empty())
}

/// Annotation'ın UI'da gösterilecek rengi.
///
/// `pdfium-render 0.8.37` `PdfPageAnnotation::fill_color()` / `stroke_color()` içinde
/// `FPDFAnnot_GetColor` başarısız döndüğünde (`/AP` taşıyan ya da `/IC` içermeyen form
/// widget / link / note annotation'larında) `FPDF_ANNOTATION` handle'ını yanlışlıkla
/// `FPDF_PAGEOBJECT` olarak cast edip `FPDFPageObj_Get*Color`'a geçirir; bu da Linux/Windows
/// PDFium runtime'larında `CPDF_ColorState::GetFillColorRef` içinde `SIGSEGV` /
/// `STATUS_ACCESS_VIOLATION` üretir. Bu nedenle `annotation.fill_color()` / `stroke_color()`
/// asla çağrılmaz: önce görünüm akışındaki (`/AP`) path/text nesnelerinden renk okunur,
/// nesne yoksa doğrudan `FPDFAnnot_GetColor` sorgulanır.
pub(crate) fn annotation_display_color(
    page: &PdfPage<'_>,
    annot_index: usize,
    annotation: &PdfPageAnnotation<'_>,
) -> PdfColor {
    const FALLBACK: PdfColor = PdfColor::new(0, 0, 0, 255);
    let mut saw_object = false;
    for object in annotation.objects().iter().take(32) {
        saw_object = true;
        if let Some(path) = object.as_path_object() {
            let color = match path.fill_mode() {
                Ok(PdfPathFillMode::None) => path.stroke_color().ok(),
                Ok(_) => path.fill_color().ok(),
                Err(_) => None,
            };
            if let Some(c) = color {
                return c;
            }
        } else if let Some(text) = object.as_text_object() {
            if let Some(c) = text.fill_color().ok().or_else(|| text.stroke_color().ok()) {
                return c;
            }
        }
    }
    if saw_object {
        return FALLBACK;
    }
    let Ok(index) = std::os::raw::c_int::try_from(annot_index) else {
        return FALLBACK;
    };
    let bindings = page.bindings();
    let page_handle = bindings.get_handle_from_page(page);
    let raw_annot = bindings.FPDFPage_GetAnnot(page_handle, index);
    if raw_annot.is_null() {
        return FALLBACK;
    }
    const COLORTYPE_COLOR: FPDFANNOT_COLORTYPE = 0;
    const COLORTYPE_INTERIOR_COLOR: FPDFANNOT_COLORTYPE = 1;
    let mut found = None;
    for color_type in [COLORTYPE_INTERIOR_COLOR, COLORTYPE_COLOR] {
        let mut r: std::os::raw::c_uint = 0;
        let mut g: std::os::raw::c_uint = 0;
        let mut b: std::os::raw::c_uint = 0;
        let mut a: std::os::raw::c_uint = 0;
        if bindings.is_true(
            bindings.FPDFAnnot_GetColor(raw_annot, color_type, &mut r, &mut g, &mut b, &mut a),
        ) {
            found = Some(PdfColor::new(r as u8, g as u8, b as u8, a as u8));
            break;
        }
    }
    bindings.FPDFPage_CloseAnnot(raw_annot);
    found.unwrap_or(FALLBACK)
}

/// İstekteki tip adının pdfium-render'ın okuduğu adı.
fn expected_annotation_type(value: &str) -> Result<&'static str, DocumentIoFailure> {
    match value {
        "Highlight" => Ok("Highlight"),
        "Underline" => Ok("Underline"),
        "StrikeOut" => Ok("Strikeout"),
        "Squiggly" => Ok("Squiggly"),
        "Square" => Ok("Square"),
        "Circle" => Ok("Circle"),
        "Ink" => Ok("Ink"),
        "Text" => Ok("Text"),
        "Line" | "Arrow" => Ok("Line"),
        "Polygon" => Ok("Polygon"),
        "FreeText" => Ok("FreeText"),
        "Stamp" => Ok("Stamp"),
        _ => Err(DocumentIoFailure::preflight(format!(
            "Desteklenmeyen annotation tipi: {value}"
        ))),
    }
}

fn is_structured_annotation_type(annot_type: &str) -> bool {
    matches!(
        annot_type,
        "Line" | "Arrow" | "Polygon" | "FreeText" | "Stamp"
    )
}

pub(crate) fn validate_hex_color(value: &str, field: &str) -> Result<(), DocumentIoFailure> {
    if crate::forms::parse_hex_color(value).is_none() {
        return Err(DocumentIoFailure::preflight(format!(
            "{field} #RRGGBB biçiminde olmalı: {value}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_text_contents(
    value: &str,
    required_non_empty: bool,
) -> Result<(), DocumentIoFailure> {
    if required_non_empty && value.trim().is_empty() {
        return Err(DocumentIoFailure::preflight("Açıklama içeriği boş olamaz"));
    }
    if value.chars().count() > MAX_ANNOTATION_TEXT_CHARS {
        return Err(DocumentIoFailure::preflight(format!(
            "Açıklama içeriği {MAX_ANNOTATION_TEXT_CHARS} karakter sınırını aşıyor"
        )));
    }
    if value
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(DocumentIoFailure::preflight(
            "Açıklama içeriği izin verilmeyen kontrol karakteri içeriyor",
        ));
    }
    Ok(())
}

pub(crate) fn validate_author(value: Option<&str>) -> Result<(), DocumentIoFailure> {
    let Some(author) = value else {
        return Ok(());
    };
    if author.chars().count() > MAX_AUTHOR_CHARS {
        return Err(DocumentIoFailure::preflight(format!(
            "Yazar adı {MAX_AUTHOR_CHARS} karakter sınırını aşıyor"
        )));
    }
    if author.chars().any(char::is_control) {
        return Err(DocumentIoFailure::preflight(
            "Yazar adı kontrol karakteri içeremez",
        ));
    }
    Ok(())
}

fn validate_normalized_point(point: &NormalizedPoint) -> bool {
    point.x.is_finite()
        && point.y.is_finite()
        && (-NORMALIZED_RECT_EPSILON..=1.0 + NORMALIZED_RECT_EPSILON).contains(&point.x)
        && (-NORMALIZED_RECT_EPSILON..=1.0 + NORMALIZED_RECT_EPSILON).contains(&point.y)
}

pub(crate) fn validate_annotation_options(
    annot_type: &str,
    options: &AnnotationOptions,
    contents: Option<&str>,
) -> Result<(), DocumentIoFailure> {
    if annot_type == "FreeText" {
        let text = contents.ok_or_else(|| {
            DocumentIoFailure::preflight("FreeText açıklaması boş olmayan metin gerektirir")
        })?;
        validate_text_contents(text, true)?;
    } else if let Some(text) = contents {
        validate_text_contents(text, false)?;
    }

    validate_author(options.author.as_deref())?;

    if let Some(fill) = options.fill_color.as_deref() {
        if !fill.is_empty() {
            validate_hex_color(fill, "fillColor")?;
        }
    }

    if let Some(w) = options.stroke_width {
        if !w.is_finite() || !(MIN_STROKE_WIDTH..=MAX_STROKE_WIDTH).contains(&w) {
            return Err(DocumentIoFailure::preflight(format!(
                "strokeWidth {MIN_STROKE_WIDTH}–{MAX_STROKE_WIDTH} aralığında olmalı"
            )));
        }
    }

    if let Some(alpha) = options.opacity {
        if !alpha.is_finite() || !(MIN_OPACITY..=MAX_OPACITY).contains(&alpha) {
            return Err(DocumentIoFailure::preflight(format!(
                "opacity {MIN_OPACITY}–{MAX_OPACITY} aralığında olmalı"
            )));
        }
    }

    match annot_type {
        "Line" | "Arrow" => {
            let points = options.points.as_deref().ok_or_else(|| {
                DocumentIoFailure::preflight(format!("{annot_type} tam 2 nokta gerektirir"))
            })?;
            if points.len() != 2 {
                return Err(DocumentIoFailure::preflight(format!(
                    "{annot_type} tam 2 nokta gerektirir (alınan: {})",
                    points.len()
                )));
            }
            if !points.iter().all(validate_normalized_point) {
                return Err(DocumentIoFailure::preflight(
                    "Noktalar normalize görüntü uzayında [0, 1] aralığında olmalı",
                ));
            }
        }
        "Polygon" => {
            let points = options.points.as_deref().ok_or_else(|| {
                DocumentIoFailure::preflight("Polygon 3–256 köşe noktası gerektirir")
            })?;
            if !(3..=MAX_POLYGON_VERTICES).contains(&points.len()) {
                return Err(DocumentIoFailure::preflight(format!(
                    "Polygon 3–{MAX_POLYGON_VERTICES} köşe noktası taşımalı (alınan: {})",
                    points.len()
                )));
            }
            if !points.iter().all(validate_normalized_point) {
                return Err(DocumentIoFailure::preflight(
                    "Polygon köşeleri normalize görüntü uzayında [0, 1] aralığında olmalı",
                ));
            }
        }
        _ => {
            if options.points.is_some() {
                return Err(DocumentIoFailure::preflight(format!(
                    "{annot_type} açıklaması points seçeneği taşıyamaz"
                )));
            }
        }
    }

    if let Some(ending) = options.line_ending.as_deref() {
        if annot_type != "Arrow" {
            return Err(DocumentIoFailure::preflight(format!(
                "lineEnding yalnız Arrow tipinde kullanılabilir (alınan tip: {annot_type})"
            )));
        }
        if !matches!(ending, "ClosedArrow" | "OpenArrow") {
            return Err(DocumentIoFailure::preflight(format!(
                "Geçersiz lineEnding değeri: {ending}"
            )));
        }
    }

    if let Some(fs) = options.font_size {
        if annot_type != "FreeText" {
            return Err(DocumentIoFailure::preflight(format!(
                "fontSize yalnız FreeText tipinde kullanılabilir (alınan tip: {annot_type})"
            )));
        }
        if !fs.is_finite() || !(MIN_FONT_SIZE..=MAX_FONT_SIZE).contains(&fs) {
            return Err(DocumentIoFailure::preflight(format!(
                "fontSize {MIN_FONT_SIZE}–{MAX_FONT_SIZE} aralığında olmalı"
            )));
        }
    }

    match (annot_type, options.stamp_name.as_deref()) {
        ("Stamp", Some(name)) if STAMP_NAMES.contains(&name) => {}
        ("Stamp", Some(name)) => {
            return Err(DocumentIoFailure::preflight(format!(
                "Desteklenmeyen stampName değeri: {name}"
            )));
        }
        ("Stamp", None) => {
            return Err(DocumentIoFailure::preflight(
                "Stamp açıklaması stampName gerektirir",
            ));
        }
        (_, Some(_)) => {
            return Err(DocumentIoFailure::preflight(format!(
                "stampName yalnız Stamp tipinde kullanılabilir (alınan tip: {annot_type})"
            )));
        }
        (_, None) => {}
    }

    Ok(())
}

pub(crate) fn read_page_annotations(
    document: &PdfDocument<'_>,
    page_index: u32,
) -> Result<Vec<AnnotationData>, String> {
    let page_index = u16::try_from(page_index)
        .map_err(|_| "Sayfa indeksi PDFium sınırını aşıyor".to_string())?;
    let page = document
        .pages()
        .get(page_index)
        .map_err(|e| format!("Sayfa bulunamadı: {:?}", e))?;

    let display = PageDisplayTransform::for_page(&page)?;
    let annots = page.annotations();
    let mut result = Vec::new();

    for i in 0..annots.len() {
        if let Ok(annot) = annots.get(i) {
            let color = annotation_display_color(&page, i, &annot);
            // `/Rect` PDF user space'tedir; frontend'e görüntü uzayında normalize gider.
            let normalized_rect = annot
                .bounds()
                .ok()
                .map(|bounds| display.user_to_normalized_rect(&rect_data_from_pdf_rect(&bounds)));

            let annot_type = format!("{:?}", annot.annotation_type());
            let contents = annot.contents();
            let nm = annot.name().filter(|s| !s.is_empty());
            let author = annot.creator().filter(|s| !s.is_empty());
            let modified_at = annot.modification_date().filter(|s| !s.is_empty());

            result.push(AnnotationData {
                id: i.to_string(),
                annot_type,
                color: rgb_to_hex(color.red(), color.green(), color.blue()),
                normalized_rect,
                contents,
                nm,
                parent_id: None,
                parent_nm: None,
                reply_type: None,
                author,
                modified_at,
                subject: None,
                stamp_name: None,
                line_endings: None,
            });
        }
    }

    Ok(result)
}

/// Mürekkep çizgileri yalnız Ink'te ve orada zorunlu; noktalar [0, 1]² içinde.
fn validate_ink_strokes(
    annot_type: &str,
    ink_strokes: Option<&[Vec<NormalizedPoint>]>,
) -> Result<(), DocumentIoFailure> {
    let Some(strokes) = ink_strokes else {
        return if annot_type == "Ink" {
            Err(DocumentIoFailure::preflight(
                "Ink açıklaması çizgi gerektirir",
            ))
        } else {
            Ok(())
        };
    };
    if annot_type != "Ink" {
        return Err(DocumentIoFailure::preflight(format!(
            "{annot_type} açıklaması mürekkep çizgisi taşıyamaz"
        )));
    }
    if strokes.is_empty() || strokes.len() > MAX_INK_STROKES {
        return Err(DocumentIoFailure::preflight(format!(
            "Ink açıklaması 1–{MAX_INK_STROKES} çizgi taşımalı"
        )));
    }
    let within = |value: f32| {
        value.is_finite()
            && (-NORMALIZED_RECT_EPSILON..=1.0 + NORMALIZED_RECT_EPSILON).contains(&value)
    };
    for stroke in strokes {
        if stroke.is_empty() || stroke.len() > MAX_INK_STROKE_POINTS {
            return Err(DocumentIoFailure::preflight(format!(
                "Mürekkep çizgisi 1–{MAX_INK_STROKE_POINTS} nokta taşımalı"
            )));
        }
        if !stroke
            .iter()
            .all(|point| within(point.x) && within(point.y))
        {
            return Err(DocumentIoFailure::preflight(
                "Mürekkep noktaları normalize görüntü uzayında [0, 1] aralığında olmalı",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn add_annotation_report(
    file_path: String,
    page_index: u32,
    annot_type: String,
    normalized_rect: NormalizedPageRect,
    color: String,
    contents: Option<String>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    add_annotation_with_ink_report(
        file_path,
        page_index,
        annot_type,
        normalized_rect,
        None,
        color,
        contents,
        password,
    )
}

/// `normalized_rect` Ink'te yalnız istemcinin sınır kutusudur; `/Rect` çizgilerden ve kalınlıktan
/// hesaplanır.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_annotation_with_ink_report(
    file_path: String,
    page_index: u32,
    annot_type: String,
    normalized_rect: NormalizedPageRect,
    ink_strokes: Option<Vec<Vec<NormalizedPoint>>>,
    color: String,
    contents: Option<String>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    add_annotation_with_options_report(
        file_path,
        page_index,
        annot_type,
        normalized_rect,
        ink_strokes,
        color,
        contents,
        None,
        password,
    )
}

/// Tüm 13 annotation tipini (eski 8 tip PDFium + yeni 5 tip `StructureWriter`) destekleyen
/// kanonik artımlı yazım giriş noktası.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_annotation_with_options_report(
    file_path: String,
    page_index: u32,
    annot_type: String,
    normalized_rect: NormalizedPageRect,
    ink_strokes: Option<Vec<Vec<NormalizedPoint>>>,
    color: String,
    contents: Option<String>,
    options: Option<AnnotationOptions>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let expected_type = expected_annotation_type(&annot_type)
        .map_err(|error| {
            DocumentIoError::new(
                "add_annotation",
                error.stage,
                CommitState::Prepared,
                error.detail,
            )
        })?
        .to_string();

    if is_structured_annotation_type(&annot_type) {
        if ink_strokes.is_some() {
            return Err(DocumentIoError::new(
                "add_annotation",
                DocumentIoStage::Preflight,
                CommitState::Prepared,
                format!("{annot_type} açıklaması mürekkep çizgisi taşıyamaz"),
            ));
        }
        return structured::add_structured_annotation_report(
            file_path,
            page_index,
            annot_type,
            normalized_rect,
            color,
            contents,
            options,
            password,
        );
    }

    let opts = options.unwrap_or_default();
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    validate_normalized_rect(&normalized_rect)
        .and_then(|()| validate_hex_color(&color, "Renk"))
        .and_then(|()| validate_ink_strokes(&annot_type, ink_strokes.as_deref()))
        .and_then(|()| validate_annotation_options(&annot_type, &opts, contents.as_deref()))
        .map_err(|error| {
            DocumentIoError::new(
                "add_annotation",
                error.stage,
                CommitState::Prepared,
                error.detail,
            )
        })?;
    let stroke_width = opts.stroke_width.unwrap_or(SHAPE_BORDER_WIDTH);
    let author = opts
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let password_for_write = password.clone();

    atomic_write_pdf_with_credential(
        "add_annotation",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            // Okumalar (görüntü dönüşümü, önceki parmak izleri) pdfium-render ile aynı dosyanın ayrı
            // bir açılışında yapılır; düzenleme ve artımlı kayıt ham PDFium ile (`RawDocument`),
            // çünkü pdfium-render 0.8.37 `PdfDocument`'in handle'ını açmaz.
            let (page_count, before, bounds, strokes) = {
                let reader = open_pdfium_doc(
                    pdfium,
                    source.to_string_lossy().as_ref(),
                    password_for_write.as_deref(),
                )
                .map_err(DocumentIoFailure::preflight)?;
                let page_count = validate_page_index(&reader, page_index)?;
                let before = page_annotation_fingerprints(&reader, page_index as u16)?;
                let page = reader.pages().get(page_index as u16).map_err(|error| {
                    DocumentIoFailure::preflight(format!("Sayfa bulunamadı: {error}"))
                })?;
                let display =
                    PageDisplayTransform::for_page(&page).map_err(DocumentIoFailure::preflight)?;
                let bounds =
                    pdf_rect_from_rect_data(&display.normalized_to_user_rect(&normalized_rect));
                let strokes: Vec<Vec<FS_POINTF>> = ink_strokes
                    .iter()
                    .flatten()
                    .map(|stroke| {
                        stroke
                            .iter()
                            .map(|point| {
                                let [x, y] = display.normalized_to_user_point(point);
                                FS_POINTF { x, y }
                            })
                            .collect()
                    })
                    .collect();
                (page_count, before, bounds, strokes)
            };
            let (subtype, color_type) = match annot_type.as_str() {
                "Highlight" => (FPDF_ANNOT_HIGHLIGHT, COLORTYPE_COLOR),
                "Underline" => (FPDF_ANNOT_UNDERLINE, COLORTYPE_COLOR),
                "StrikeOut" => (FPDF_ANNOT_STRIKEOUT, COLORTYPE_COLOR),
                "Squiggly" => (FPDF_ANNOT_SQUIGGLY, COLORTYPE_COLOR),
                "Square" => (FPDF_ANNOT_SQUARE, COLORTYPE_COLOR),
                "Circle" => (FPDF_ANNOT_CIRCLE, COLORTYPE_COLOR),
                "Ink" => (FPDF_ANNOT_INK, COLORTYPE_COLOR),
                // pdfium-render'ın `set_fill_color`'ı gibi `/IC`.
                "Text" => (FPDF_ANNOT_TEXT, COLORTYPE_INTERIOR_COLOR),
                _ => {
                    return Err(DocumentIoFailure::preflight(format!(
                        "Desteklenmeyen annotation tipi: {annot_type}"
                    )))
                }
            };
            let bindings = pdfium.bindings();
            let document = RawDocument::open_for_mutation_with_permission(
                bindings,
                &source,
                password_for_write.as_deref(),
                RequiredPermission::Annotate,
            )?;
            let nm = new_annotation_nm();
            let saved_bounds = {
                let page = RawPage::load(&document, page_index)?;
                {
                    let annotation = RawAnnotation::create(&page, subtype, &annot_type)?;
                    annotation.set_string("NM", &nm)?;
                    annotation.set_string("CreationDate", &pdf_date_utc(SystemTime::now()))?;
                    if let Some(ref a) = author {
                        annotation.set_string("T", a)?;
                    }
                    if subtype == FPDF_ANNOT_TEXT {
                        // pdfium-render'ın `create_text_annotation("")`'ı gibi.
                        annotation.set_string("Contents", "")?;
                    }
                    // Text markup rengi spec gereği `/C`'dir; `/IC` bu tiplerde tanımsızdır.
                    // FPDFAnnot_SetColor AP varken başarısız olduğundan AP'den önce ayarlanır.
                    annotation.set_color(color_type, hex_to_rgb(&color))?;
                    match subtype {
                        FPDF_ANNOT_TEXT => annotation.set_rect(&bounds)?,
                        FPDF_ANNOT_SQUARE | FPDF_ANNOT_CIRCLE => {
                            annotation.set_rect(&bounds)?;
                            annotation.set_border_width(stroke_width)?;
                        }
                        FPDF_ANNOT_INK => {
                            annotation.set_rect(&ink_bounds(&strokes, stroke_width))?;
                            annotation.set_border_width(stroke_width)?;
                            for stroke in &strokes {
                                annotation.add_ink_stroke(stroke)?;
                            }
                        }
                        _ => {
                            annotation.set_rect(&bounds)?;
                            annotation.append_quad_points(&text_markup_quad_points(&bounds))?;
                        }
                    }
                    if let Some(value) = contents.as_deref() {
                        annotation.set_string("Contents", value)?;
                    }
                    annotation.set_string("M", &pdf_date_utc(SystemTime::now()))?;
                }
                if requires_generated_appearance(&expected_type) {
                    generate_last_annotation_appearance(&page)?;
                }
                // PDFium's appearance generator may widen `/Rect` (by the border, for shapes and
                // ink); the saved annotation is checked against what PDFium left.
                let count = bindings.FPDFPage_GetAnnotCount(page.handle);
                let rect = RawAnnotation::get(&page, count - 1)?.rect()?;
                rect
            };
            let mode = save_mutation_for_pages_with_credential(
                &document,
                &source,
                temp,
                &[page_index],
                password_for_write.as_deref(),
            )?;
            tracing::info!(operation = "add_annotation", write_mode = ?mode, "Annotation eklendi");
            let expected = AnnotationFingerprint {
                annotation_type: expected_type.clone(),
                bounds: saved_bounds,
                contents: contents.clone().filter(|contents| !contents.is_empty()),
            };
            Ok((page_count, before.len(), expected, nm))
        },
        move |document, (page_count, previous_count, expected, expected_nm)| {
            if document.pages().len() != *page_count {
                return Err(DocumentIoFailure::invariant(
                    "Annotation ekleme sayfa sayısını değiştirdi",
                ));
            }
            let after = page_annotation_fingerprints(document, page_index as u16)?;
            if after.len() != previous_count + 1 {
                return Err(DocumentIoFailure::invariant(format!(
                    "Annotation sayısı +1 olmadı: önce {previous_count}, sonra {}",
                    after.len()
                )));
            }
            if !after
                .last()
                .is_some_and(|fingerprint| fingerprint.matches(expected))
            {
                return Err(DocumentIoFailure::invariant(
                    "Eklenen annotation type/bounds/contents ile doğrulanamadı",
                ));
            }
            if requires_generated_appearance(&expected.annotation_type)
                && !last_annotation_has_appearance_objects(document, page_index as u16)?
            {
                return Err(DocumentIoFailure::invariant(format!(
                    "Eklenen {} annotation'ın normal görünüm akışı (/AP /N) yok veya boş",
                    expected.annotation_type
                )));
            }
            let page = document.pages().get(page_index as u16).map_err(|error| {
                DocumentIoFailure::invariant(format!("Sayfa doğrulanamadı: {error}"))
            })?;
            let last_annot = page
                .annotations()
                .get((after.len() - 1) as PdfPageAnnotationIndex)
                .map_err(|error| {
                    DocumentIoFailure::invariant(format!("Annotation açılamadı: {error}"))
                })?;
            if last_annot.name().as_deref() != Some(expected_nm.as_str()) {
                return Err(DocumentIoFailure::invariant(
                    "Eklenen annotation /NM alanı PDFium'dan okunamadı",
                ));
            }
            Ok(())
        },
    )
}

/// XFDF / FDF içe aktarmasının açıklamalarını (PDF user space geometrisiyle) artımlı olarak
/// ekler.
/// - Önce topolojik `/IRT` sıralaması ve sayfa bazlı deterministik `/NM` çakışma ayrıştırması
///   yapılır (çakışan ebeveyn `/NM` yeniden adlandırılırken aynı topludaki yanıtların
///   `in_reply_to` hedefleri yeni `/NM`'ye yönlendirilir).
/// - Klasik 8 tip (yanıt olmayanlar) PDFium ile görünüm akışlarıyla (`/AP /N`) oluşturulur.
/// - Yapısal tipler (`Line`, `Polygon`, `FreeText`, `Stamp`), `/IRT` yanıtları ve `/RC`/`/DS`
///   zengin metin alanları `StructureWriter` ile artımlı olarak eklenir/yamalanır.
pub(crate) fn import_annotations_report(
    file_path: String,
    annotations: Vec<crate::xfdf::XfdfAnnotation>,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    use crate::xfdf::{order_annotations_topologically, AnnotKind, XfdfAnnotation};
    use std::collections::{BTreeMap, HashMap, HashSet};

    let (ordered, _) = order_annotations_topologically(annotations);
    if ordered.is_empty() {
        return Err(DocumentIoError::new(
            "import_annotations",
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            "İçe aktarılacak geçerli açıklama yok".to_string(),
        ));
    }

    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let password_for_write = password.clone();
    atomic_write_pdf_with_credential(
        "import_annotations",
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            let bindings = pdfium.bindings();
            let (page_count, existing_counts, existing_nms_by_page) = {
                let document = RawDocument::open_for_mutation_with_permission(
                    bindings,
                    &source,
                    password_for_write.as_deref(),
                    RequiredPermission::Annotate,
                )?;
                let page_count = u32::from(document.page_count()?);
                let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
                let mut nms_by_page: HashMap<u32, HashSet<String>> = HashMap::new();
                for annot in &ordered {
                    if annot.page >= page_count {
                        return Err(DocumentIoFailure::preflight(format!(
                            "Açıklamanın sayfası belgede yok: {}",
                            annot.page + 1
                        )));
                    }
                    if let std::collections::btree_map::Entry::Vacant(e) = counts.entry(annot.page)
                    {
                        let page = RawPage::load(&document, annot.page)?;
                        let count = bindings.FPDFPage_GetAnnotCount(page.handle).max(0);
                        e.insert(count as usize);
                        let mut nms = HashSet::new();
                        for idx in 0..count {
                            if let Ok(raw) = RawAnnotation::get(&page, idx) {
                                let len = bindings.FPDFAnnot_GetStringValue(
                                    raw.handle,
                                    "NM",
                                    std::ptr::null_mut(),
                                    0,
                                );
                                if len > 2 && len <= 4096 {
                                    let mut buf = vec![0u16; (len / 2) as usize];
                                    if bindings.FPDFAnnot_GetStringValue(
                                        raw.handle,
                                        "NM",
                                        buf.as_mut_ptr(),
                                        len,
                                    ) == len
                                    {
                                        buf.pop();
                                        let nm = String::from_utf16_lossy(&buf);
                                        if !nm.is_empty() {
                                            nms.insert(nm);
                                        }
                                    }
                                }
                            }
                        }
                        nms_by_page.insert(annot.page, nms);
                    }
                }
                (page_count, counts, nms_by_page)
            };

            // Deterministik /NM çakışma ayrıştırması (sayfa bazlı, topolojik sırada).
            let mut used_nms_by_page = existing_nms_by_page;
            let mut batch_nm_remap: HashMap<(u32, String), String> = HashMap::new();
            let mut resolved_annots: Vec<XfdfAnnotation> = Vec::with_capacity(ordered.len());
            let mut total_added_by_page: BTreeMap<u32, usize> = BTreeMap::new();

            for mut annot in ordered {
                if annot.page >= page_count {
                    continue;
                }
                // Önce in_reply_to'yu aynı topluda yeniden adlandırılan ebeveyne yönlendir.
                if let Some(orig_irt) = annot.in_reply_to.as_ref() {
                    if let Some(remapped) = batch_nm_remap.get(&(annot.page, orig_irt.clone())) {
                        annot.in_reply_to = Some(remapped.clone());
                    }
                }
                // Çakışan /NM'yi deterministik yeniden adlandır ve toplu haritasına kaydet.
                if let Some(orig_nm) = annot.name.clone() {
                    let used = used_nms_by_page.entry(annot.page).or_default();
                    if used.contains(&orig_nm) {
                        let mut suffix = 1u32;
                        let mut candidate = format!("{orig_nm}-import-{suffix}");
                        while used.contains(&candidate) {
                            suffix += 1;
                            candidate = format!("{orig_nm}-import-{suffix}");
                        }
                        used.insert(candidate.clone());
                        batch_nm_remap
                            .entry((annot.page, orig_nm))
                            .or_insert_with(|| candidate.clone());
                        annot.name = Some(candidate);
                    } else {
                        used.insert(orig_nm.clone());
                        batch_nm_remap
                            .entry((annot.page, orig_nm.clone()))
                            .or_insert(orig_nm);
                    }
                }
                *total_added_by_page.entry(annot.page).or_insert(0) += 1;
                resolved_annots.push(annot);
            }

            // Step 1 (PDFium klasik) ve Step 2 (StructureWriter) ayrımı.
            let mut step1_by_page: BTreeMap<u32, Vec<XfdfAnnotation>> = BTreeMap::new();
            let mut step2_annotations: Vec<XfdfAnnotation> = Vec::new();
            let mut needs_step2_patch = false;

            for annot in resolved_annots {
                let is_step2 = annot.kind.is_structured()
                    || (annot.kind == AnnotKind::Text && annot.in_reply_to.is_some());
                if is_step2 {
                    step2_annotations.push(annot);
                } else {
                    if annot.rich_text.is_some()
                        || annot.default_style.is_some()
                        || annot.interior_color.is_some()
                        || annot.opacity.is_some()
                        || annot.in_reply_to.is_some()
                        || annot.reply_type.is_some()
                    {
                        needs_step2_patch = true;
                    }
                    step1_by_page.entry(annot.page).or_default().push(annot);
                }
            }

            let run_step1 = !step1_by_page.is_empty();
            let run_step2 = !step2_annotations.is_empty() || needs_step2_patch;

            let mut step1_patches: Vec<structured::Step1StructuralPatch> = Vec::new();
            let mut stage1_file: Option<tempfile::NamedTempFile> = None;

            if run_step1 {
                let document = RawDocument::open_for_mutation_with_permission(
                    bindings,
                    &source,
                    password_for_write.as_deref(),
                    RequiredPermission::Annotate,
                )?;
                let affected_step1_pages: Vec<u32> = step1_by_page.keys().copied().collect();
                for (page_index, page_annotations) in step1_by_page {
                    let page = RawPage::load(&document, page_index)?;
                    let before = bindings.FPDFPage_GetAnnotCount(page.handle).max(0);
                    let mut has_appearance_target = false;
                    let mut text_indices = Vec::new();

                    for (offset, annotation) in page_annotations.into_iter().enumerate() {
                        let kind = annotation.kind;
                        let [left, bottom, right, top] = annotation.rect;
                        let bounds = PdfRect::new_from_values(bottom, left, top, right);
                        {
                            let created = RawAnnotation::create(
                                &page,
                                kind.pdfium_subtype(),
                                kind.subtype(),
                            )?;
                            let now = pdf_date_utc(SystemTime::now());
                            created.set_string(
                                "CreationDate",
                                annotation.creation_date.as_deref().unwrap_or(&now),
                            )?;
                            let color = annotation
                                .color
                                .map(|[r, g, b]| (r, g, b))
                                .unwrap_or((255, 204, 0));
                            let color_type = if kind == AnnotKind::Text {
                                COLORTYPE_INTERIOR_COLOR
                            } else {
                                COLORTYPE_COLOR
                            };
                            created.set_color(color_type, color)?;
                            let width = annotation.width.unwrap_or(SHAPE_BORDER_WIDTH);
                            match kind {
                                AnnotKind::Text => {
                                    created.set_rect(&bounds)?;
                                    created.set_string("Contents", "")?;
                                }
                                AnnotKind::Square | AnnotKind::Circle => {
                                    created.set_rect(&bounds)?;
                                    created.set_border_width(width)?;
                                }
                                AnnotKind::Ink => {
                                    let strokes: Vec<Vec<FS_POINTF>> = annotation
                                        .ink
                                        .iter()
                                        .map(|stroke| {
                                            stroke
                                                .iter()
                                                .map(|[x, y]| FS_POINTF { x: *x, y: *y })
                                                .collect()
                                        })
                                        .collect();
                                    created.set_rect(&ink_bounds(&strokes, width))?;
                                    created.set_border_width(width)?;
                                    for stroke in &strokes {
                                        created.add_ink_stroke(stroke)?;
                                    }
                                }
                                AnnotKind::Highlight
                                | AnnotKind::Underline
                                | AnnotKind::StrikeOut
                                | AnnotKind::Squiggly => {
                                    created.set_rect(&bounds)?;
                                    if annotation.coords.is_empty() {
                                        created.append_quad_points(&text_markup_quad_points(
                                            &bounds,
                                        ))?;
                                    }
                                    for [x1, y1, x2, y2, x3, y3, x4, y4] in
                                        annotation.coords.as_chunks::<8>().0
                                    {
                                        created.append_quad_points(
                                            &PdfQuadPoints::new_from_values(
                                                *x1, *y1, *x2, *y2, *x3, *y3, *x4, *y4,
                                            ),
                                        )?;
                                    }
                                }
                                _ => {}
                            }
                            if let Some(contents) = annotation.contents.as_deref() {
                                created.set_string("Contents", contents)?;
                            }
                            if let Some(title) = annotation.title.as_deref() {
                                created.set_string("T", title)?;
                            }
                            if let Some(subj) = annotation.subject.as_deref() {
                                created.set_string("Subj", subj)?;
                            }
                            if let Some(name) = annotation.name.as_deref() {
                                created.set_string("NM", name)?;
                            }
                            created.set_string("M", annotation.date.as_deref().unwrap_or(&now))?;
                        }
                        let new_idx = (before as usize) + offset;
                        if annotation.rich_text.is_some()
                            || annotation.default_style.is_some()
                            || annotation.interior_color.is_some()
                            || annotation.opacity.is_some()
                            || annotation.in_reply_to.is_some()
                            || annotation.reply_type.is_some()
                        {
                            step1_patches.push(structured::Step1StructuralPatch {
                                page_index,
                                annot_index: new_idx,
                                rich_text: annotation.rich_text,
                                default_style: annotation.default_style,
                                subject: annotation.subject,
                                interior_color: annotation.interior_color,
                                opacity: annotation.opacity,
                                in_reply_to: annotation.in_reply_to,
                                reply_type: annotation.reply_type,
                            });
                        }
                        if kind == AnnotKind::Text {
                            if let Ok(offset_i32) = c_int::try_from(offset) {
                                if let Some(idx) = before.checked_add(offset_i32) {
                                    text_indices.push(idx);
                                }
                            }
                        } else {
                            has_appearance_target = true;
                        }
                    }
                    if has_appearance_target {
                        generate_annotation_appearances_batch(
                            &page,
                            (0..before).chain(text_indices),
                        )?;
                    }
                }
                let step1_target = if run_step2 {
                    let parent_dir = temp.parent().unwrap_or_else(|| Path::new("."));
                    let tmp = tempfile::NamedTempFile::new_in(parent_dir).map_err(|error| {
                        DocumentIoFailure::write(format!("Ara geçici PDF oluşturulamadı: {error}"))
                    })?;
                    let target = tmp.path().to_path_buf();
                    stage1_file = Some(tmp);
                    target
                } else {
                    temp.to_path_buf()
                };
                let mode = save_mutation_for_pages_with_credential(
                    &document,
                    &source,
                    &step1_target,
                    &affected_step1_pages,
                    password_for_write.as_deref(),
                )?;
                tracing::info!(
                    operation = "import_annotations",
                    phase = "step1_pdfium",
                    write_mode = ?mode,
                    "Klasik açıklamalar içe aktarıldı"
                );
            }

            if run_step2 {
                let step2_source = stage1_file
                    .as_ref()
                    .map(|f| f.path())
                    .unwrap_or(source.as_path());
                structured::import_annotations_structured_pass(
                    pdfium,
                    step2_source,
                    temp,
                    password_for_write.as_deref(),
                    &step1_patches,
                    &step2_annotations,
                )?;
                tracing::info!(
                    operation = "import_annotations",
                    phase = "step2_structured",
                    structured_count = step2_annotations.len(),
                    patched_count = step1_patches.len(),
                    "Yapısal/IRT/zengin metin açıklamaları içe aktarıldı"
                );
            }

            let mut expected: BTreeMap<u32, (usize, usize)> = BTreeMap::new();
            for (page_index, count) in total_added_by_page {
                let before = existing_counts.get(&page_index).copied().unwrap_or(0);
                expected.insert(page_index, (before, count));
            }
            Ok(expected)
        },
        move |document, added| {
            for (page_index, (before, count)) in added {
                let page = document.pages().get(*page_index as u16).map_err(|error| {
                    DocumentIoFailure::invariant(format!("Sayfa okunamadı: {error}"))
                })?;
                let now = page.annotations().len();
                if now != before + count {
                    return Err(DocumentIoFailure::invariant(format!(
                        "Sayfa {} açıklama sayısı {before} + {count} olmadı: {now}",
                        page_index + 1
                    )));
                }
            }
            Ok(())
        },
    )
}

pub(crate) fn delete_annotation_report(
    file_path: String,
    page_index: u32,
    annot_id: String,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    structured::delete_annotation_structured_report(file_path, page_index, annot_id, password)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("pdf")
            .join("annotations.pdf")
    }

    /// Döndürülmemiş, MediaBox kökeni (0, 0) olan bir sayfada user space dikdörtgenini
    /// görüntü uzayına elle çevirir. `PageDisplayTransform`'u kullanmaz; böylece bu
    /// yardımcıyı kullanan testlerin beklenen değerleri dönüşümden bağımsız kalır.
    fn unrotated_page_normalized_rect(
        path: &Path,
        page_index: u32,
        rect: &RectData,
    ) -> NormalizedPageRect {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            let page = document
                .pages()
                .get(page_index as u16)
                .map_err(|error| error.to_string())?;
            assert_eq!(page.rotation().unwrap(), PdfPageRenderRotation::None);
            let media = page.boundaries().media().unwrap().bounds;
            assert_eq!((media.left().value, media.bottom().value), (0.0, 0.0));
            assert!(page.boundaries().crop().is_err(), "CropBox beklenmiyor");
            let (width, height) = (page.width().value, page.height().value);
            Ok(NormalizedPageRect {
                x: rect.x / width,
                y: (height - rect.y - rect.height) / height,
                width: rect.width / width,
                height: rect.height / height,
            })
        })
        .unwrap()
    }

    /// Testlerdeki user space dikdörtgenini (döndürülmemiş sayfa) IPC sözleşmesine çevirip ekler.
    fn add_annotation_with_password(
        file_path: String,
        page_index: u32,
        annot_type: String,
        rect: RectData,
        color: String,
        contents: Option<String>,
        password: Option<String>,
    ) -> Result<String, String> {
        let normalized_rect =
            unrotated_page_normalized_rect(Path::new(&file_path), page_index, &rect);
        add_annotation_report(
            file_path,
            page_index,
            annot_type,
            normalized_rect,
            color,
            contents,
            password,
        )
        .map(|_| "ok".to_string())
        .map_err(|error| error.to_string())
    }

    fn delete_annotation_with_password(
        file_path: String,
        page_index: u32,
        annot_id: String,
        password: Option<String>,
    ) -> Result<(), String> {
        delete_annotation_report(file_path, page_index, annot_id, password)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn annotation_fingerprints(path: &Path) -> Vec<AnnotationFingerprint> {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            page_annotation_fingerprints(&document, 0).map_err(|error| error.detail)
        })
        .unwrap()
    }

    #[test]
    fn document_io_annotation_add_and_delete_are_atomic() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        assert_eq!(annotation_fingerprints(&path).len(), 1);

        add_annotation_with_password(
            path.to_string_lossy().to_string(),
            0,
            "Highlight".to_string(),
            RectData {
                x: 100.0,
                y: 100.0,
                width: 80.0,
                height: 20.0,
            },
            "#FFCC00".to_string(),
            Some("Atomic highlight".to_string()),
            None,
        )
        .unwrap();
        let after_add = annotation_fingerprints(&path);
        assert_eq!(after_add.len(), 2);
        assert_eq!(
            after_add.last().and_then(|item| item.contents.as_deref()),
            Some("Atomic highlight")
        );

        delete_annotation_with_password(
            path.to_string_lossy().to_string(),
            0,
            "0".to_string(),
            None,
        )
        .unwrap();
        let after_delete = annotation_fingerprints(&path);
        assert_eq!(after_delete.len(), 1);
        assert!(!after_delete
            .iter()
            .any(|item| item.contents.as_deref() == Some("Fixture note")));
    }

    #[test]
    fn document_io_invalid_annotation_type_preserves_original_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        let original = fs::read(&path).unwrap();

        let error = add_annotation_with_password(
            path.to_string_lossy().to_string(),
            0,
            "Unknown".to_string(),
            RectData {
                x: 1.0,
                y: 1.0,
                width: 10.0,
                height: 10.0,
            },
            "#FFFFFF".to_string(),
            None,
            None,
        )
        .unwrap_err();
        assert!(error.contains("Desteklenmeyen annotation"));
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn document_io_invalid_annotation_id_preserves_original_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        let original = fs::read(&path).unwrap();

        let error = delete_annotation_with_password(
            path.to_string_lossy().to_string(),
            0,
            "99".to_string(),
            None,
        )
        .unwrap_err();

        assert!(error.contains("aralık dışında"), "{error}");
        assert_eq!(fs::read(path).unwrap(), original);
    }

    fn read_annotations(path: &Path) -> Vec<AnnotationData> {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            read_page_annotations(&document, 0)
        })
        .unwrap()
    }

    fn assert_normalized_rect_eq(actual: &NormalizedPageRect, expected: &NormalizedPageRect) {
        const TOLERANCE: f32 = 1e-5;
        for (field, read, written) in [
            ("x", actual.x, expected.x),
            ("y", actual.y, expected.y),
            ("width", actual.width, expected.width),
            ("height", actual.height, expected.height),
        ] {
            assert!(
                (read - written).abs() <= TOLERANCE,
                "{field}: okunan {read}, yazılan {written}; okunan {actual:?}, yazılan {expected:?}"
            );
        }
    }

    #[test]
    fn pdf_rect_from_rect_data_maps_x_to_left_and_y_to_bottom() {
        let bounds = pdf_rect_from_rect_data(&RectData {
            x: 100.0,
            y: 500.0,
            width: 50.0,
            height: 20.0,
        });

        assert_eq!(bounds.left().value, 100.0);
        assert_eq!(bounds.bottom().value, 500.0);
        assert_eq!(bounds.right().value, 150.0);
        assert_eq!(bounds.top().value, 520.0);
    }

    #[test]
    fn added_annotation_rect_round_trips_through_production_read_path() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        // Asimetrik rect: x≠y ve width≠height olmalı ki eksen takası yakalansın.
        let rect = RectData {
            x: 100.0,
            y: 500.0,
            width: 50.0,
            height: 20.0,
        };

        for annot_type in ["Highlight", "Underline", "Text"] {
            add_annotation_with_password(
                path.to_string_lossy().to_string(),
                0,
                annot_type.to_string(),
                rect.clone(),
                "#FFCC00".to_string(),
                Some(format!("{annot_type} round-trip")),
                None,
            )
            .unwrap();

            let annotations = read_annotations(&path);
            let added = annotations.last().unwrap();
            assert_eq!(added.annot_type, annot_type);
            assert_eq!(
                added.contents.as_deref(),
                Some(format!("{annot_type} round-trip").as_str())
            );
            // 612x792 sayfada elle hesaplanan görüntü uzayı karşılığı.
            assert_normalized_rect_eq(
                added.normalized_rect.as_ref().unwrap(),
                &NormalizedPageRect {
                    x: 100.0 / 612.0,
                    y: 272.0 / 792.0,
                    width: 50.0 / 612.0,
                    height: 20.0 / 792.0,
                },
            );
            let bounds = annotation_fingerprints(&path).last().unwrap().bounds;
            for (read, written) in bounds.into_iter().zip([100.0, 500.0, 150.0, 520.0]) {
                assert!(
                    (read - written).abs() <= 0.01,
                    "{annot_type} user space bounds: okunan {bounds:?}"
                );
            }
            assert_eq!(added.color, "#FFCC00", "{annot_type} rengi");
        }
    }

    fn named_fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("pdf")
            .join(name)
    }

    /// Sayfayı 1 px = 1 pt ölçekle, annotation'larla birlikte beyaz zemine render eder.
    fn render_page_with_annotations(path: &Path, page_index: u16) -> (usize, usize, Vec<u8>) {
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

    /// PDF user space dikdörtgeninin bitmap satır/sütun aralığı: (left, top, right, bottom), bitiş hariç.
    fn pixel_bounds(rect: &RectData, page_height: usize) -> (usize, usize, usize, usize) {
        (
            rect.x as usize,
            page_height - (rect.y + rect.height) as usize,
            (rect.x + rect.width) as usize,
            page_height - rect.y as usize,
        )
    }

    fn is_non_white(pixel: &[u8]) -> bool {
        pixel[0] < 250 || pixel[1] < 250 || pixel[2] < 250
    }

    struct PixelCensus {
        inside: usize,
        outside: usize,
        inside_rows: Vec<usize>,
    }

    fn census(width: usize, rgba: &[u8], bounds: (usize, usize, usize, usize)) -> PixelCensus {
        let (left, top, right, bottom) = bounds;
        let mut census = PixelCensus {
            inside: 0,
            outside: 0,
            inside_rows: Vec::new(),
        };
        for (index, pixel) in rgba.as_chunks::<4>().0.iter().enumerate() {
            if !is_non_white(pixel) {
                continue;
            }
            let (x, y) = (index % width, index / width);
            if (left..right).contains(&x) && (top..bottom).contains(&y) {
                census.inside += 1;
                if !census.inside_rows.contains(&y) {
                    census.inside_rows.push(y);
                }
            } else {
                census.outside += 1;
            }
        }
        census
    }

    fn add_markup(path: &Path, annot_type: &str, rect: &RectData, color: &str) {
        add_annotation_with_password(
            path.to_string_lossy().to_string(),
            0,
            annot_type.to_string(),
            rect.clone(),
            color.to_string(),
            None,
            None,
        )
        .unwrap();
    }

    fn markup_rect() -> RectData {
        // Tamsayı koordinatlar: 1 pt = 1 px ölçekte kenar antialias'ı oluşmaz.
        RectData {
            x: 100.0,
            y: 500.0,
            width: 200.0,
            height: 20.0,
        }
    }

    #[test]
    fn text_markup_quad_points_use_acrobat_corner_order() {
        let quad = text_markup_quad_points(&pdf_rect_from_rect_data(&markup_rect()));

        let corners = [
            (quad.x1.value, quad.y1.value),
            (quad.x2.value, quad.y2.value),
            (quad.x3.value, quad.y3.value),
            (quad.x4.value, quad.y4.value),
        ];
        assert_eq!(
            corners,
            [
                (100.0, 520.0),
                (300.0, 520.0),
                (100.0, 500.0),
                (300.0, 500.0)
            ]
        );
    }

    #[test]
    fn saved_highlight_is_painted_by_pdfium_only_inside_its_rect() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("highlight.pdf");
        fs::copy(named_fixture("minimal.pdf"), &path).unwrap();
        let rect = markup_rect();

        add_markup(&path, "Highlight", &rect, "#FFCC00");

        let bytes = fs::read(&path).unwrap();
        for key in [&b"/AP"[..], b"/QuadPoints", b"/C[", b"/BM/Multiply"] {
            assert!(
                bytes.windows(key.len()).any(|window| window == key),
                "kaydedilen dosyada {} yok",
                String::from_utf8_lossy(key)
            );
        }
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let document = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|error| error.to_string())?;
            let page = document.pages().get(0).map_err(|error| error.to_string())?;
            let annotation = page
                .annotations()
                .get(0)
                .map_err(|error| error.to_string())?;
            assert!(!annotation.objects().is_empty(), "/AP /N akışı boş");
            assert_eq!(
                annotation.attachment_points().first().unwrap(),
                text_markup_quad_points(&pdf_rect_from_rect_data(&rect))
            );
            Ok(())
        })
        .unwrap();

        let (width, height, rgba) = render_page_with_annotations(&path, 0);
        assert_eq!((width, height), (612, 792));
        let bounds = pixel_bounds(&rect, height);
        let census = census(width, &rgba, bounds);
        eprintln!(
            "highlight: inside={} outside={} area={}",
            census.inside,
            census.outside,
            200 * 20
        );
        assert_eq!(
            census.inside,
            200 * 20,
            "highlight dikdörtgeni tam boyanmalı"
        );
        assert_eq!(census.outside, 0, "highlight dikdörtgen dışına taşmamalı");
        let center = ((bounds.1 + 10) * width + bounds.0 + 100) * 4;
        assert_eq!(&rgba[center..center + 3], &[255, 204, 0]);

        let annotations = read_annotations(&path);
        assert_eq!(annotations[0].color, "#FFCC00");
    }

    #[test]
    fn saved_underline_is_painted_by_pdfium_as_line_at_rect_bottom() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("underline.pdf");
        fs::copy(named_fixture("minimal.pdf"), &path).unwrap();
        let rect = markup_rect();

        add_markup(&path, "Underline", &rect, "#0033CC");

        let (width, height, rgba) = render_page_with_annotations(&path, 0);
        let bounds = pixel_bounds(&rect, height);
        let census = census(width, &rgba, bounds);
        eprintln!(
            "underline: inside={} outside={} rows={:?} rect_rows={}..{}",
            census.inside, census.outside, census.inside_rows, bounds.1, bounds.3
        );
        assert!(census.inside > 0, "underline hiç boyanmadı");
        assert_eq!(census.outside, 0, "underline dikdörtgen dışına taşmamalı");
        assert!(
            census.inside_rows.iter().all(|row| *row >= bounds.3 - 3),
            "underline yalnız dikdörtgenin alt 3 px'inde olmalı: {:?}",
            census.inside_rows
        );

        let annotations = read_annotations(&path);
        assert_eq!(annotations[0].color, "#0033CC");
    }

    #[test]
    fn markup_appearance_generation_does_not_bake_other_annotations() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();

        add_markup(&path, "Highlight", &markup_rect(), "#FFCC00");

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let document = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|error| error.to_string())?;
            let page = document.pages().get(0).map_err(|error| error.to_string())?;
            let annotations = page.annotations();
            assert_eq!(annotations.len(), 2);
            let note = annotations.get(0).map_err(|error| error.to_string())?;
            assert_eq!(note.contents().as_deref(), Some("Fixture note"));
            assert!(
                note.objects().is_empty(),
                "fixture notunun AP'si yazılmamalı"
            );
            assert!(!note.is_hidden(), "fixture notu görünür kalmalı");
            let highlight = annotations.get(1).map_err(|error| error.to_string())?;
            assert!(!highlight.objects().is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn highlighted_text_stays_extractable_and_visible() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("release-smoke.pdf");
        fs::copy(named_fixture("release-smoke.pdf"), &path).unwrap();
        // Helvetica 12 pt `RELEASE_SMOKE_ALPHA_TOKEN` satırı, taban çizgisi y = 720.
        let rect = RectData {
            x: 45.0,
            y: 715.0,
            width: 200.0,
            height: 20.0,
        };
        let dark_pixels = |path: &Path| {
            let (width, height, rgba) = render_page_with_annotations(path, 0);
            let (left, top, right, bottom) = pixel_bounds(&rect, height);
            rgba.as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(index, pixel)| {
                    let (x, y) = (index % width, index / width);
                    (left..right).contains(&x)
                        && (top..bottom).contains(&y)
                        && pixel[..3].iter().all(|channel| *channel < 80)
                })
                .count()
        };
        let dark_before = dark_pixels(&path);

        add_markup(&path, "Highlight", &rect, "#FFFF00");

        let dark_after = dark_pixels(&path);
        eprintln!("highlighted text: dark pixels before={dark_before} after={dark_after}");
        assert!(dark_before > 0);
        assert!(
            dark_after >= dark_before,
            "highlight metni örtmemeli: önce {dark_before}, sonra {dark_after}"
        );
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let document = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|error| error.to_string())?;
            let page = document.pages().get(0).map_err(|error| error.to_string())?;
            let text = page.text().map_err(|error| error.to_string())?;
            assert_eq!(
                text.inside_rect(pdf_rect_from_rect_data(&rect)).trim(),
                "RELEASE_SMOKE_ALPHA_TOKEN"
            );
            assert!(text.all().contains("RELEASE_SMOKE_ALPHA_TOKEN"));
            Ok(())
        })
        .unwrap();
    }

    fn redaction_fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("redaction")
            .join(name)
    }

    /// `cropbox-mediabox-diff.pdf`'ten türetilir: `/Rotate 90` ve asimetrik CropBox
    /// `[30 70 530 720]` (MediaBox `[0 0 600 800]`). İkisi birden yalnız bu sayfada var.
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

    /// Görüntü uzayı geometri vakası. `expected_user` elle türetilmiştir:
    /// `/Rotate` sayfayı görüntülerken saat yönünde döndürür (PDF 32000-1 §7.7.3.3)
    /// ve görüntü CropBox'ı kaplar.
    struct DisplayCase {
        name: &'static str,
        path: PathBuf,
        page_index: u16,
        display_size: (usize, usize),
        normalized: NormalizedPageRect,
        expected_user: RectData,
    }

    fn normalized(x: f32, y: f32, width: f32, height: f32) -> NormalizedPageRect {
        NormalizedPageRect {
            x,
            y,
            width,
            height,
        }
    }

    fn user(x: f32, y: f32, width: f32, height: f32) -> RectData {
        RectData {
            x,
            y,
            width,
            height,
        }
    }

    /// Kare olmayan sayfalar; normalize değerler görüntüde tamsayı piksele denk gelir.
    fn display_cases(directory: &Path) -> Vec<DisplayCase> {
        let rotations = redaction_fixture("rotations.pdf");
        vec![
            // MediaBox [0 0 600 800]: x = 600u, y = 800 − 800v.
            DisplayCase {
                name: "/Rotate 0",
                path: rotations.clone(),
                page_index: 0,
                display_size: (600, 800),
                normalized: normalized(0.1, 0.25, 0.3, 0.05),
                expected_user: user(60.0, 560.0, 180.0, 40.0),
            },
            // Görüntü sol-üst = user (0, 0); sağa gidiş +y, aşağı gidiş +x.
            DisplayCase {
                name: "/Rotate 90",
                path: rotations.clone(),
                page_index: 1,
                display_size: (800, 600),
                normalized: normalized(0.1, 0.25, 0.3, 0.05),
                expected_user: user(150.0, 80.0, 30.0, 240.0),
            },
            // Görüntü sol-üst = user (600, 0); sağa gidiş −x, aşağı gidiş +y.
            DisplayCase {
                name: "/Rotate 180",
                path: rotations.clone(),
                page_index: 2,
                display_size: (600, 800),
                normalized: normalized(0.1, 0.25, 0.3, 0.05),
                expected_user: user(360.0, 200.0, 180.0, 40.0),
            },
            // Görüntü sol-üst = user (600, 800); sağa gidiş −y, aşağı gidiş −x.
            DisplayCase {
                name: "/Rotate 270",
                path: rotations,
                page_index: 3,
                display_size: (800, 600),
                normalized: normalized(0.1, 0.25, 0.3, 0.05),
                expected_user: user(420.0, 480.0, 30.0, 240.0),
            },
            // CropBox [50 50 550 750]: x = 50 + 500u, y = 750 − 700v.
            DisplayCase {
                name: "CropBox origin (50, 50)",
                path: redaction_fixture("cropbox-mediabox-diff.pdf"),
                page_index: 0,
                display_size: (500, 700),
                normalized: normalized(0.1, 0.25, 0.3, 0.05),
                expected_user: user(100.0, 540.0, 150.0, 35.0),
            },
            // CropBox [30 70 530 720] + /Rotate 90: görüntü sol-üst = user (30, 70);
            // x = 30 + 500v, y = 70 + 650u.
            DisplayCase {
                name: "/Rotate 90 + CropBox origin (30, 70)",
                path: rotated_offset_cropbox_copy(directory),
                page_index: 0,
                display_size: (650, 500),
                normalized: normalized(0.2, 0.1, 0.4, 0.06),
                expected_user: user(80.0, 200.0, 30.0, 260.0),
            },
        ]
    }

    fn display_transform(path: &Path, page_index: u16) -> PageDisplayTransform {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            let page = document
                .pages()
                .get(page_index)
                .map_err(|error| error.to_string())?;
            PageDisplayTransform::for_page(&page)
        })
        .unwrap()
    }

    fn assert_user_rect_eq(case: &str, actual: &RectData, expected: &RectData) {
        for (field, read, written) in [
            ("x", actual.x, expected.x),
            ("y", actual.y, expected.y),
            ("width", actual.width, expected.width),
            ("height", actual.height, expected.height),
        ] {
            assert!(
                (read - written).abs() <= 0.01,
                "{case} {field}: hesaplanan {actual:?}, beklenen {expected:?}"
            );
        }
    }

    #[test]
    fn page_display_transform_matches_hand_derived_user_space_rects() {
        let directory = tempfile::tempdir().unwrap();
        for case in display_cases(directory.path()) {
            let transform = display_transform(&case.path, case.page_index);

            let user_rect = transform.normalized_to_user_rect(&case.normalized);
            assert_user_rect_eq(case.name, &user_rect, &case.expected_user);
            assert_normalized_rect_eq(
                &transform.user_to_normalized_rect(&case.expected_user),
                &case.normalized,
            );
        }
    }

    #[test]
    fn page_display_transform_rejects_degenerate_corners() {
        let error =
            PageDisplayTransform::from_corners([0.0, 0.0], [10.0, 0.0], [20.0, 0.0]).unwrap_err();
        assert!(error.contains("tekil"), "{error}");
    }

    #[test]
    fn normalized_rect_outside_unit_square_is_rejected_before_writing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        let original = fs::read(&path).unwrap();

        for rect in [
            normalized(-0.01, 0.1, 0.2, 0.2),
            normalized(0.9, 0.1, 0.2, 0.2),
            normalized(0.1, 0.9, 0.2, 0.2),
            normalized(0.1, 0.1, 0.0, 0.2),
            // Eski sözleşmenin point değerleri artık reddedilir.
            normalized(100.0, 500.0, 50.0, 20.0),
        ] {
            let error = add_annotation_report(
                path.to_string_lossy().to_string(),
                0,
                "Highlight".to_string(),
                rect.clone(),
                "#FFCC00".to_string(),
                None,
                None,
            )
            .unwrap_err();
            assert_eq!(error.stage, DocumentIoStage::Preflight, "{rect:?}");
        }
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    fn read_annotations_on(path: &Path, page_index: u32) -> Vec<AnnotationData> {
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(path, None)
                .map_err(|error| error.to_string())?;
            read_page_annotations(&document, page_index)
        })
        .unwrap()
    }

    #[test]
    fn display_space_rect_lands_on_the_same_pixels_in_the_pdfium_render() {
        let directory = tempfile::tempdir().unwrap();
        for (index, case) in display_cases(directory.path()).into_iter().enumerate() {
            let path = directory.path().join(format!("case-{index}.pdf"));
            fs::copy(&case.path, &path).unwrap();
            let (_, _, before) = render_page_with_annotations(&path, case.page_index);

            add_annotation_report(
                path.to_string_lossy().to_string(),
                u32::from(case.page_index),
                "Highlight".to_string(),
                case.normalized.clone(),
                "#FFCC00".to_string(),
                None,
                None,
            )
            .unwrap_or_else(|error| panic!("{}: {error}", case.name));

            // Render, sayfanın kendi /Rotate'i ve CropBox'ıyla yapılır (viewer rotation yok);
            // frontend'in görüntü uzayı tam olarak bu bitmap'tir.
            let (width, height, after) = render_page_with_annotations(&path, case.page_index);
            assert_eq!((width, height), case.display_size, "{}", case.name);
            let (display_width, display_height) = (width as f32, height as f32);
            let rect = &case.normalized;
            let left = (rect.x * display_width).round() as usize;
            let top = (rect.y * display_height).round() as usize;
            let right = ((rect.x + rect.width) * display_width).round() as usize;
            let bottom = ((rect.y + rect.height) * display_height).round() as usize;

            let (mut inside, mut outside) = (0, 0);
            for (pixel_index, (old, new)) in before
                .as_chunks::<4>()
                .0
                .iter()
                .zip(after.as_chunks::<4>().0)
                .enumerate()
            {
                let changed = old[..3]
                    .iter()
                    .zip(&new[..3])
                    .any(|(a, b)| a.abs_diff(*b) > 2);
                if !changed {
                    continue;
                }
                let (x, y) = (pixel_index % width, pixel_index / width);
                if (left..right).contains(&x) && (top..bottom).contains(&y) {
                    inside += 1;
                } else {
                    outside += 1;
                }
            }
            let area = (right - left) * (bottom - top);
            eprintln!(
                "{}: display {width}x{height}, rect px [{left},{top})-[{right},{bottom}), inside={inside}/{area} outside={outside}",
                case.name
            );
            assert_eq!(
                outside, 0,
                "{}: highlight dikdörtgen dışına düştü",
                case.name
            );
            assert!(
                inside * 10 >= area * 9,
                "{}: highlight dikdörtgenin yalnız {inside}/{area} pikselini boyadı",
                case.name
            );

            let annotations = read_annotations_on(&path, u32::from(case.page_index));
            let added = annotations.last().unwrap();
            assert_normalized_rect_eq(added.normalized_rect.as_ref().unwrap(), rect);
        }
    }

    #[test]
    fn every_annotation_type_round_trips_display_rect_on_rotated_offset_cropbox_page() {
        let directory = tempfile::tempdir().unwrap();
        let path = rotated_offset_cropbox_copy(directory.path());
        let rect = normalized(0.2, 0.1, 0.4, 0.06);

        for annot_type in ["Highlight", "Underline", "Text"] {
            add_annotation_report(
                path.to_string_lossy().to_string(),
                0,
                annot_type.to_string(),
                rect.clone(),
                "#0033CC".to_string(),
                Some(format!("{annot_type} rotated")),
                None,
            )
            .unwrap_or_else(|error| panic!("{annot_type}: {error}"));

            let added = read_annotations(&path).pop().unwrap();
            assert_eq!(added.annot_type, annot_type);
            assert_normalized_rect_eq(added.normalized_rect.as_ref().unwrap(), &rect);
            let bounds = annotation_fingerprints(&path).last().unwrap().bounds;
            for (read, written) in bounds.into_iter().zip([80.0, 200.0, 110.0, 460.0]) {
                assert!(
                    (read - written).abs() <= 0.01,
                    "{annot_type} user space bounds: okunan {bounds:?}"
                );
            }
        }
    }

    #[test]
    fn markup_shape_and_ink_types_are_saved_with_pdfium_appearances() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        let rect = normalized(0.2, 0.3, 0.3, 0.05);
        for (annot_type, read_as) in [
            ("StrikeOut", "Strikeout"),
            ("Squiggly", "Squiggly"),
            ("Square", "Square"),
            ("Circle", "Circle"),
        ] {
            // The validation step of `atomic_write_pdf` already requires a non-empty `/AP /N`.
            add_annotation_report(
                path.to_string_lossy().to_string(),
                0,
                annot_type.to_string(),
                rect.clone(),
                "#CC0000".to_string(),
                None,
                None,
            )
            .unwrap_or_else(|error| panic!("{annot_type}: {error}"));
            let added = read_annotations(&path).pop().unwrap();
            assert_eq!(added.annot_type, read_as);
            assert_eq!(added.color, "#CC0000", "{annot_type}");
        }

        let stroke = vec![
            NormalizedPoint { x: 0.1, y: 0.6 },
            NormalizedPoint { x: 0.2, y: 0.65 },
            NormalizedPoint { x: 0.3, y: 0.6 },
        ];
        add_annotation_with_ink_report(
            path.to_string_lossy().to_string(),
            0,
            "Ink".to_string(),
            normalized(0.1, 0.6, 0.2, 0.05),
            Some(vec![
                stroke.clone(),
                vec![
                    NormalizedPoint { x: 0.4, y: 0.7 },
                    NormalizedPoint { x: 0.5, y: 0.75 },
                ],
            ]),
            "#0033CC".to_string(),
            None,
            None,
        )
        .unwrap();
        let ink = read_annotations(&path).pop().unwrap();
        assert_eq!(ink.annot_type, "Ink");
        // `/Rect` covers both strokes and the line width.
        let bounds = ink.normalized_rect.unwrap();
        assert!(
            bounds.x < 0.1 && bounds.x + bounds.width > 0.5,
            "{bounds:?}"
        );
        assert!(
            bounds.y < 0.6 && bounds.y + bounds.height > 0.75,
            "{bounds:?}"
        );
    }

    #[test]
    fn ink_strokes_are_required_for_ink_and_refused_elsewhere() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        let original = fs::read(&path).unwrap();
        let point = NormalizedPoint { x: 0.5, y: 0.5 };
        for (annot_type, strokes) in [
            ("Ink", None),
            ("Ink", Some(Vec::new())),
            ("Ink", Some(vec![Vec::new()])),
            ("Ink", Some(vec![vec![NormalizedPoint { x: 1.5, y: 0.5 }]])),
            (
                "Ink",
                Some(vec![vec![NormalizedPoint {
                    x: f32::NAN,
                    y: 0.5,
                }]]),
            ),
            ("Square", Some(vec![vec![point]])),
        ] {
            let error = add_annotation_with_ink_report(
                path.to_string_lossy().to_string(),
                0,
                annot_type.to_string(),
                normalized(0.1, 0.1, 0.2, 0.2),
                strokes.clone(),
                "#000000".to_string(),
                None,
                None,
            )
            .unwrap_err();
            assert_eq!(
                error.stage,
                DocumentIoStage::Preflight,
                "{annot_type} {strokes:?}"
            );
        }
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn annotation_bounds_read_error_is_not_silently_defaulted() {
        let error =
            build_annotation_fingerprint::<&str>("Text".to_string(), Err("simulated"), None)
                .unwrap_err();

        assert_eq!(
            error.stage,
            crate::document_io::DocumentIoStage::ValidateInvariant
        );
        assert!(error.detail.contains("Annotation bounds okunamadı"));
    }

    fn add_highlight(path: &Path) {
        add_annotation_with_password(
            path.to_string_lossy().to_string(),
            0,
            "Highlight".to_string(),
            RectData {
                x: 100.0,
                y: 100.0,
                width: 80.0,
                height: 20.0,
            },
            "#FFCC00".to_string(),
            Some("Incremental highlight".to_string()),
            None,
        )
        .unwrap();
    }

    #[test]
    fn annotation_add_and_delete_append_incremental_updates() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        let original = fs::read(&path).unwrap();

        add_highlight(&path);
        let added = fs::read(&path).unwrap();
        assert!(added.len() > original.len());
        assert!(
            added.starts_with(&original),
            "add rewrote the original bytes"
        );

        delete_annotation_with_password(
            path.to_string_lossy().to_string(),
            0,
            "0".to_string(),
            None,
        )
        .unwrap();
        let deleted = fs::read(&path).unwrap();
        assert!(deleted.len() > added.len());
        assert!(
            deleted.starts_with(&added),
            "delete rewrote the previous bytes"
        );
    }

    #[test]
    fn annotation_add_keeps_signed_bytes_and_signatures() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("signature.pdf");
        fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sanitization/signature.pdf"),
            &path,
        )
        .unwrap();
        let original = fs::read(&path).unwrap();
        let signatures = |path: &Path| {
            crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
                let document = pdfium
                    .load_pdf_from_file(path, None)
                    .map_err(|error| error.to_string())?;
                Ok(document
                    .signatures()
                    .iter()
                    .map(|signature| signature.bytes())
                    .collect::<Vec<_>>())
            })
            .unwrap()
        };
        let before = signatures(&path);
        assert_eq!(before.len(), 1);

        add_highlight(&path);

        assert!(
            fs::read(&path).unwrap().starts_with(&original),
            "signed bytes were rewritten"
        );
        assert_eq!(signatures(&path), before);
    }

    #[test]
    fn added_annotation_carries_creation_and_modification_dates() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("annotations.pdf");
        fs::copy(fixture(), &path).unwrap();
        add_highlight(&path);

        let document = lopdf::Document::load(&path).unwrap();
        let page = *document.get_pages().get(&1).unwrap();
        let annots = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Annots")
            .and_then(|annots| document.dereference(annots))
            .and_then(|(_, annots)| annots.as_array())
            .unwrap()
            .clone();
        let last = document
            .get_dictionary(annots.last().unwrap().as_reference().unwrap())
            .unwrap();
        for key in [&b"CreationDate"[..], b"M"] {
            let value = last.get(key).and_then(lopdf::Object::as_str).unwrap();
            let text = std::str::from_utf8(value).unwrap();
            assert_eq!(text.len(), "D:20261018125456Z00'00'".len(), "{text}");
            assert!(
                text.starts_with("D:") && text.ends_with("Z00'00'"),
                "{text}"
            );
            assert!(
                text[2..16].bytes().all(|byte| byte.is_ascii_digit()),
                "{text}"
            );
        }
    }

    #[test]
    fn civil_from_days_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(20_744), (2026, 10, 18));
    }

    #[test]
    fn pdf_dates_use_the_pdfium_render_utc_format() {
        let at = |seconds| UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        assert_eq!(pdf_date_utc(at(1_792_328_096)), "D:20261018125456Z00'00'");
        assert_eq!(
            pdf_date_utc(at(951_782_400 + 86_399)),
            "D:20000229235959Z00'00'"
        );
        assert_eq!(pdf_date_utc(at(0)), "D:19700101000000Z00'00'");
    }

    #[test]
    fn hex_to_rgb_rejects_non_ascii_six_byte_strings_without_panicking() {
        assert_eq!(hex_to_rgb("#FF8040"), (255, 128, 64));
        assert_eq!(hex_to_rgb("00ffaa"), (0, 255, 170));
        // 6 UTF-8 bytes with multi-byte '€' (3 bytes each) would slice mid-codepoint if unchecked.
        assert_eq!("#a€bc".trim_start_matches('#').len(), 6);
        assert_eq!("#€€".trim_start_matches('#').len(), 6);
        assert_eq!(hex_to_rgb("#a€bc"), (0, 0, 0));
        assert_eq!(hex_to_rgb("#€€"), (0, 0, 0));
        assert_eq!(hex_to_rgb("#zzzzzz"), (0, 0, 0));
        assert_eq!(hex_to_rgb("#12345"), (0, 0, 0));
    }

    #[test]
    fn import_annotations_batches_appearances_per_page_preserving_existing_and_text() {
        use crate::xfdf::{AnnotKind, XfdfAnnotation};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("batch-import.pdf");
        fs::copy(fixture(), &path).unwrap();
        // Seed one pre-existing annotation on page 0 (on top of any already in the fixture).
        add_highlight(&path);
        let before_count = {
            let doc = lopdf::Document::load(&path).unwrap();
            let p = *doc.get_pages().get(&1).unwrap();
            doc.get_dictionary(p)
                .unwrap()
                .get(b"Annots")
                .and_then(|annots| doc.dereference(annots))
                .and_then(|(_, annots)| annots.as_array())
                .unwrap()
                .len()
        };

        let mut batch = Vec::new();
        for idx in 0..8 {
            let y = 100.0 + (idx as f32) * 20.0;
            batch.push(XfdfAnnotation {
                kind: if idx % 3 == 0 {
                    AnnotKind::Text
                } else if idx % 3 == 1 {
                    AnnotKind::Highlight
                } else {
                    AnnotKind::Square
                },
                page: 0,
                rect: [50.0, y, 150.0, y + 12.0],
                color: Some([255, 180, 0]),
                interior_color: None,
                opacity: None,
                contents: Some(format!("item-{idx}")),
                rich_text: None,
                default_style: None,
                default_appearance: None,
                title: Some("Tester".to_string()),
                subject: None,
                name: Some(format!("nm-{idx}")),
                creation_date: None,
                date: None,
                in_reply_to: None,
                reply_type: None,
                width: Some(1.5),
                coords: Vec::new(),
                ink: Vec::new(),
                line: None,
                line_endings: None,
                vertices: Vec::new(),
                stamp_name: None,
            });
        }

        import_annotations_report(path.to_string_lossy().into_owned(), batch, None).unwrap();

        let document = lopdf::Document::load(&path).unwrap();
        let page = *document.get_pages().get(&1).unwrap();
        let annots = document
            .get_dictionary(page)
            .unwrap()
            .get(b"Annots")
            .and_then(|annots| document.dereference(annots))
            .and_then(|(_, annots)| annots.as_array())
            .unwrap()
            .clone();
        assert_eq!(annots.len(), before_count + 8);
        for (i, annot_ref) in annots.iter().enumerate() {
            let dict = document
                .get_dictionary(annot_ref.as_reference().unwrap())
                .unwrap();
            // No annotation should be left hidden after batch appearance generation.
            let flags = dict.get(b"F").and_then(lopdf::Object::as_i64).unwrap_or(0);
            assert_eq!(
                flags & i64::from(FPDF_ANNOT_FLAG_HIDDEN),
                0,
                "annotation {i} left hidden"
            );
            let subtype = dict
                .get(b"Subtype")
                .and_then(lopdf::Object::as_name)
                .unwrap();
            if i >= before_count && subtype != b"Text" {
                assert!(
                    dict.get(b"AP").is_ok(),
                    "imported non-Text annotation {i} missing /AP"
                );
            }
        }
    }

    #[test]
    fn encrypted_classic_annotations_and_import_enforce_annotate_permission_and_preserve_encryption(
    ) {
        use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
        use lopdf::{Document, EncryptionState, EncryptionVersion, Object, Permissions};
        use std::collections::BTreeMap;
        use std::sync::Arc;

        #[derive(Clone, Copy)]
        enum Kind {
            Rc4_128,
            Aes128,
            Aes256,
        }

        let base_bytes = fs::read(fixture()).unwrap();
        let encrypt = |kind: Kind, owner: &str, user: &str, perms: Permissions| -> (Vec<u8>, i32) {
            let mut doc = Document::load_mem(&base_bytes).unwrap();
            if !doc.trailer.has(b"ID") {
                doc.trailer.set(
                    "ID",
                    Object::Array(vec![
                        Object::string_literal("annot-enc-id"),
                        Object::string_literal("annot-enc-id"),
                    ]),
                );
            }
            let key = [0x51u8; 32];
            let (version, rev) = match kind {
                Kind::Rc4_128 => (
                    EncryptionVersion::V2 {
                        document: &doc,
                        owner_password: owner,
                        user_password: user,
                        key_length: 128,
                        permissions: perms,
                    },
                    3,
                ),
                Kind::Aes128 => (
                    EncryptionVersion::V4 {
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
                    4,
                ),
                Kind::Aes256 => (
                    EncryptionVersion::V5 {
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
                    6,
                ),
            };
            let state = EncryptionState::try_from(version).unwrap();
            doc.encrypt(&state).unwrap();
            let mut out = Vec::new();
            doc.save_to(&mut out).unwrap();
            (out, rev)
        };

        for (kind, owner_pw, user_pw) in [
            (Kind::Rc4_128, "a-rc4-owner", "a-rc4-user"),
            (Kind::Aes128, "a-aes128-owner", "a-aes128-user"),
            (Kind::Aes256, "Sahip-ığü", "Kullanıcı-şç"),
        ] {
            let dir = tempfile::tempdir().unwrap();

            // 1. FILLABLE only (no ANNOTABLE) -> classic add_annotation & import_annotations refused unchanged.
            let (restricted_bytes, expected_rev) =
                encrypt(kind, owner_pw, user_pw, Permissions::FILLABLE);
            let restricted_path = dir.path().join("restricted.pdf");
            fs::write(&restricted_path, &restricted_bytes).unwrap();

            let err = add_annotation_with_options_report(
                restricted_path.to_string_lossy().into_owned(),
                0,
                "Highlight".into(),
                NormalizedPageRect {
                    x: 0.1,
                    y: 0.1,
                    width: 0.3,
                    height: 0.05,
                },
                None,
                "#ffeb3b".into(),
                Some("Reddedilmeli".into()),
                None,
                Some(user_pw.into()),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("güvenlik izinleri"), "{err}");
            assert_eq!(fs::read(&restricted_path).unwrap(), restricted_bytes);

            let batch_one = vec![crate::xfdf::XfdfAnnotation {
                kind: crate::xfdf::AnnotKind::Text,
                page: 0,
                rect: [60.0, 120.0, 84.0, 144.0],
                color: Some([255, 210, 0]),
                interior_color: None,
                opacity: None,
                contents: Some("Not".into()),
                rich_text: None,
                default_style: None,
                default_appearance: None,
                title: Some("Tester".into()),
                subject: None,
                name: Some("enc-note-1".into()),
                creation_date: None,
                date: None,
                in_reply_to: None,
                reply_type: None,
                width: None,
                coords: Vec::new(),
                ink: Vec::new(),
                line: None,
                line_endings: None,
                vertices: Vec::new(),
                stamp_name: None,
            }];
            let imp_err = import_annotations_report(
                restricted_path.to_string_lossy().into_owned(),
                batch_one.clone(),
                Some(user_pw.into()),
            )
            .unwrap_err()
            .to_string();
            assert!(imp_err.contains("güvenlik izinleri"), "{imp_err}");
            assert_eq!(fs::read(&restricted_path).unwrap(), restricted_bytes);

            // 2. ANNOTABLE granted -> classic Highlight + import_annotations_report succeed
            //    and preserve encryption revision & both passwords.
            let (permitted_bytes, _) = encrypt(kind, owner_pw, user_pw, Permissions::ANNOTABLE);
            let permitted_path = dir.path().join("permitted.pdf");
            fs::write(&permitted_path, &permitted_bytes).unwrap();

            add_annotation_with_options_report(
                permitted_path.to_string_lossy().into_owned(),
                0,
                "Highlight".into(),
                NormalizedPageRect {
                    x: 0.1,
                    y: 0.15,
                    width: 0.3,
                    height: 0.05,
                },
                None,
                "#ffeb3b".into(),
                Some("Şifreli Vurgu".into()),
                None,
                Some(user_pw.into()),
            )
            .unwrap();

            import_annotations_report(
                permitted_path.to_string_lossy().into_owned(),
                batch_one,
                Some(user_pw.into()),
            )
            .unwrap();

            crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &permitted_path,
                    Some(user_pw),
                    expected_rev,
                )?;
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &permitted_path,
                    Some(owner_pw),
                    expected_rev,
                )?;
                assert!(pdfium.load_pdf_from_file(&permitted_path, None).is_err());
                let doc = pdfium
                    .load_pdf_from_file(&permitted_path, Some(user_pw))
                    .map_err(|e| e.to_string())?;
                let page = doc.pages().get(0).map_err(|e| e.to_string())?;
                let contents: Vec<String> = page
                    .annotations()
                    .iter()
                    .filter_map(|a| a.contents())
                    .collect();
                assert!(
                    contents.iter().any(|c| c == "Şifreli Vurgu"),
                    "{contents:?}"
                );
                assert!(contents.iter().any(|c| c == "Not"), "{contents:?}");
                Ok(())
            })
            .unwrap();
        }
    }
}
