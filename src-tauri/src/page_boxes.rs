//! Sayfa kutusu düzenleme (Prompt 14A): seçili sayfaların `/CropBox`, `/BleedBox`, `/TrimBox` ve
//! `/ArtBox` değerleri.
//!
//! Sınırlar (AGENTS.md): okuma, plan ve yazım yalnız job worker'da, session snapshot'ının kopyası
//! üzerinde çalışır. Yapı `lopdf` ile artımlı yazılır ([`StructureWriter`]): yalnız değişen sayfa
//! sözlükleri yeni revizyona eklenir; içerik akışları, kaynaklar ve açıklamalar yazılmaz. Görüntü
//! çerçevesi, içerik sınırı ve yazımdan sonraki doğrulama PDFium'dandır. `/MediaBox` düzenlenmez.
//!
//! Kurallar (ISO 32000-1 §7.7.3.3 Tablo 30, §7.9.5, §14.11.2; bölüm numaraları
//! `docs/engineering/page-box-editing.md`'de kaynak durumuyla listelenir):
//! - Yalnız `/MediaBox` ve `/CropBox` kalıtılır; Bleed/Trim/Art'ın varsayılanı CropBox'tır.
//! - Dikdörtgen herhangi iki karşı köşeyle verilebilir; okunurken normalize edilir, normalize
//!   (`[llx lly urx ury]`) yazılır.
//! - Reddedilir: sonlu olmayan değer, alanı sıfır ya da negatif kutu, MediaBox dışına taşan kutu
//!   (spec kesişime indirir; örtük kırpmayı önlemek için daha katıyız), sayfa ağacının üst
//!   düğümünde Bleed/Trim/Art (kalıtılmaz; PDFium'un okuması belirsiz).
//! - Uyarılır: Trim ⊄ Bleed, Bleed/Trim/Art ⊄ CropBox, Annex C'nin (bilgilendirici) 3–14 400
//!   birim aralığı dışında kalan kutu, `/UserUnit` ≠ 1.
//!
//! Koordinatlar: istekteki pay ve dikdörtgenler sayfanın **düzenlemeden önceki** görüntü
//! çerçevesindedir (`/Rotate` uygulanmış etkin kutu, sol üst köken; bkz. [`PageFrame`]); her sayfa
//! kendi çerçevesiyle kullanıcı uzayına çevrilir, böylece karışık döndürmeli toplu düzenleme doğru
//! olur. Değerler kullanıcı birimindedir (`/UserUnit` ile çarpılmamış).

use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure, DocumentIoStage,
};
use crate::document_structure::{check_page_count_with_permission, StructureWriter};
use crate::pdf_permissions::{read_file_security, RequiredPermission};
use crate::page_geometry::PageFrame;
use lopdf::{Document, Object, ObjectId};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

const OPERATION: &str = "set_page_boxes";
const WHAT: &str = "sayfa kutusu düzenleme";
/// Bir isteğin düzenleyebileceği ve listeleyebileceği en fazla sayfa.
pub const MAX_PAGE_BOX_PAGES: usize = crate::job_worker::MAX_JOB_PAGES;
/// Sayfa ağacında yukarı doğru en fazla adım.
const MAX_PARENT_DEPTH: usize = 64;
/// Referans zincirlerinde en fazla adım.
const MAX_REFERENCE_DEPTH: usize = 32;
/// Pay ve kenar payı mutlak değer sınırı (kullanıcı birimi).
const MAX_MARGIN: f64 = 1.0e6;
/// İçerik sınırının çevresine eklenebilecek en büyük pay.
const MAX_CONTENT_MARGIN: f64 = 1_000.0;
/// Kapsama ve geri okuma karşılaştırmalarında izinli fark (kullanıcı birimi). Kutular f32 olarak
/// yazılır; 14 400 birimde f32 adımı ~0.001'dir.
const TOLERANCE: f64 = 0.01;
/// Normalize dikdörtgenin [0, 1] dışına izinli taşması.
const NORMALIZED_SLACK: f64 = 1e-6;
/// ISO 32000-1 Annex C (bilgilendirici): önerilen en küçük ve en büyük sayfa boyutu.
const ANNEX_C_MIN: f64 = 3.0;
const ANNEX_C_MAX: f64 = 14_400.0;
/// İçerik sınırı ölçümünde render'ın uzun kenarı (piksel).
const CONTENT_MEASURE_PIXELS: f64 = 2_000.0;
/// Bu değerin altındaki kanal "boş değil" sayılır (beyaz zemin 255).
const CONTENT_INK_THRESHOLD: u8 = 250;
/// Raporda en fazla bu kadar hata iletisi.
const MAX_ERRORS: usize = 50;

/// Düzenlenebilir kutular. `/MediaBox` bilerek yoktur.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum PageBoxKind {
    Crop,
    Bleed,
    Trim,
    Art,
}

impl PageBoxKind {
    pub const ALL: [PageBoxKind; 4] = [Self::Crop, Self::Bleed, Self::Trim, Self::Art];

    pub fn key(self) -> &'static [u8] {
        match self {
            Self::Crop => b"CropBox",
            Self::Bleed => b"BleedBox",
            Self::Trim => b"TrimBox",
            Self::Art => b"ArtBox",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Crop => "CropBox",
            Self::Bleed => "BleedBox",
            Self::Trim => "TrimBox",
            Self::Art => "ArtBox",
        }
    }

    fn slot(self) -> usize {
        match self {
            Self::Crop => 0,
            Self::Bleed => 1,
            Self::Trim => 2,
            Self::Art => 3,
        }
    }
}

/// Bir kutunun yeni değeri.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum BoxSpec {
    /// Görüntülenen sayfanın kenarlarından içeri doğru pay (kullanıcı birimi); negatif pay
    /// dışarı taşar.
    Margins {
        top: f64,
        right: f64,
        bottom: f64,
        left: f64,
    },
    /// Görüntülenen sayfada normalize dikdörtgen (sol üst köken, [0, 1]).
    Normalized {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    /// PDFium render'ında boş olmayan piksellerin sınırı, çevresine `margin` eklenmiş ve
    /// görüntülenen sayfaya kırpılmış ("boşluğu kırp"). Açıklamalar ve form alanları sayılmaz.
    ContentBounds { margin: f64 },
    /// Sayfa düzeyindeki anahtarı kaldırır: kutu kalıtılan ya da varsayılan değere döner.
    Clear,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BoxChange {
    #[serde(rename = "box")]
    pub target: PageBoxKind,
    pub spec: BoxSpec,
}

/// Aynı değişikliklerin uygulanacağı sayfalar (0 tabanlı, fiziksel sıra).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageBoxEdit {
    pub pages: Vec<u32>,
    pub changes: Vec<BoxChange>,
}

/// Salt okunur inceleme isteği: `pages` listelenecek sayfalar; `edit` verilirse uygulanmadan
/// planlanır ve sonucu (kabul, hata, uyarı, sonuç kutuları) döner.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageBoxInspectRequest {
    pub pages: Vec<u32>,
    #[serde(default)]
    pub edit: Option<PageBoxEdit>,
}

/// Kutu değerinin nereden geldiği.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum BoxSource {
    /// Sayfanın kendi sözlüğünde.
    Page,
    /// Sayfa ağacının üst düğümünden kalıtılmış.
    Inherited,
    /// Yok; varsayılan (CropBox → MediaBox, diğerleri → CropBox).
    Default,
    /// Değer var ama dört sonlu sayıdan oluşan bir dizi değil.
    Malformed,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BoxValue {
    /// Etkin değer, normalize `[x0, y0, x1, y1]` (kullanıcı uzayı); varsayılanlar uygulanmış.
    pub rect: Option<[f64; 4]>,
    pub source: BoxSource,
    /// Görüntülenen sayfada normalize `[x, y, width, height]` (sol üst köken).
    pub normalized: Option<[f64; 4]>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PageBoxesInfo {
    pub page_index: u32,
    pub rotation_degrees: u32,
    pub user_unit: f64,
    /// Görüntülenen sayfanın genişliği ve yüksekliği (kullanıcı birimi, döndürme uygulanmış).
    pub display_size: [f64; 2],
    pub media: BoxValue,
    pub crop: BoxValue,
    pub bleed: BoxValue,
    pub trim: BoxValue,
    pub art: BoxValue,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PageBoxPreview {
    pub page_index: u32,
    pub changed: bool,
    pub crop: BoxValue,
    pub bleed: BoxValue,
    pub trim: BoxValue,
    pub art: BoxValue,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PageBoxPlanReport {
    /// Bu düzenleme uygulanırsa kabul edilir mi.
    pub accepted: bool,
    pub errors: Vec<String>,
    pub pages: Vec<PageBoxPreview>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PageBoxLayout {
    pub page_count: u32,
    pub editable: bool,
    pub reason: Option<String>,
    pub pages: Vec<PageBoxesInfo>,
    pub plan: Option<PageBoxPlanReport>,
}

type Rect = [f64; 4];

/// İstek sınırları (worker'a gitmeden komutta da denetlenir).
pub(crate) fn validate_edit(edit: &PageBoxEdit) -> Result<(), String> {
    if edit.pages.is_empty() {
        return Err("Düzenlenecek sayfa seçilmedi".to_string());
    }
    if edit.pages.len() > MAX_PAGE_BOX_PAGES {
        return Err(format!(
            "Bir düzenleme en fazla {MAX_PAGE_BOX_PAGES} sayfaya uygulanabilir"
        ));
    }
    let mut seen = HashSet::with_capacity(edit.pages.len());
    if let Some(page) = edit.pages.iter().find(|page| !seen.insert(**page)) {
        return Err(format!("Sayfa {} birden çok kez seçildi", page + 1));
    }
    if edit.changes.is_empty() {
        return Err("Değiştirilecek kutu seçilmedi".to_string());
    }
    let mut targets = HashSet::new();
    for change in &edit.changes {
        if !targets.insert(change.target) {
            return Err(format!(
                "{} birden çok kez değiştirildi",
                change.target.name()
            ));
        }
        validate_spec(change.target, &change.spec)?;
    }
    Ok(())
}

fn validate_spec(target: PageBoxKind, spec: &BoxSpec) -> Result<(), String> {
    let name = target.name();
    match *spec {
        BoxSpec::Margins {
            top,
            right,
            bottom,
            left,
        } => {
            if [top, right, bottom, left]
                .iter()
                .any(|value| !value.is_finite() || value.abs() > MAX_MARGIN)
            {
                return Err(format!("{name} payları sonlu ve makul olmalı"));
            }
        }
        BoxSpec::Normalized {
            x,
            y,
            width,
            height,
        } => {
            let finite = [x, y, width, height].iter().all(|value| value.is_finite());
            if !finite || width <= 0.0 || height <= 0.0 {
                return Err(format!(
                    "{name} dikdörtgeni sonlu ve pozitif boyutlu olmalı"
                ));
            }
            if x < -NORMALIZED_SLACK
                || y < -NORMALIZED_SLACK
                || x + width > 1.0 + NORMALIZED_SLACK
                || y + height > 1.0 + NORMALIZED_SLACK
            {
                return Err(format!(
                    "{name} dikdörtgeni görüntülenen sayfanın içinde olmalı"
                ));
            }
        }
        BoxSpec::ContentBounds { margin } => {
            if !margin.is_finite() || !(0.0..=MAX_CONTENT_MARGIN).contains(&margin) {
                return Err(format!(
                    "{name} içerik payı 0 ile {MAX_CONTENT_MARGIN} arasında olmalı"
                ));
            }
        }
        BoxSpec::Clear => {}
    }
    Ok(())
}

pub(crate) fn validate_inspect_request(request: &PageBoxInspectRequest) -> Result<(), String> {
    if request.pages.len() > MAX_PAGE_BOX_PAGES {
        return Err(format!(
            "En fazla {MAX_PAGE_BOX_PAGES} sayfanın kutuları listelenebilir"
        ));
    }
    if let Some(edit) = &request.edit {
        validate_edit(edit)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Geometri yardımcıları

fn normalize(rect: Rect) -> Rect {
    [
        rect[0].min(rect[2]),
        rect[1].min(rect[3]),
        rect[0].max(rect[2]),
        rect[1].max(rect[3]),
    ]
}

fn width(rect: Rect) -> f64 {
    rect[2] - rect[0]
}

fn height(rect: Rect) -> f64 {
    rect[3] - rect[1]
}

fn contains(outer: Rect, inner: Rect) -> bool {
    inner[0] >= outer[0] - TOLERANCE
        && inner[1] >= outer[1] - TOLERANCE
        && inner[2] <= outer[2] + TOLERANCE
        && inner[3] <= outer[3] + TOLERANCE
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let rect = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    (width(rect) > 0.0 && height(rect) > 0.0).then_some(rect)
}

fn close(a: Rect, b: Rect) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= TOLERANCE)
}

/// Yazılacak değerle aynı: binde bire yuvarlanmış, f32'ye sığan sayı.
fn quantize(value: f64) -> f64 {
    let rounded = (value * 1000.0).round() / 1000.0;
    if rounded.fract() == 0.0 && rounded.abs() < 1.0e9 {
        rounded
    } else {
        f64::from(rounded as f32)
    }
}

fn number(value: f64) -> Object {
    if value.fract() == 0.0 && value.abs() < 1.0e9 {
        Object::Integer(value as i64)
    } else {
        Object::Real(value as f32)
    }
}

fn rect_object(rect: Rect) -> Object {
    Object::Array(rect.iter().map(|value| number(*value)).collect())
}

/// Kullanıcı uzayı kutusu → görüntülenen sayfada normalize `[x, y, w, h]`.
fn normalized_in(frame: PageFrame, rect: Option<Rect>) -> Option<[f64; 4]> {
    frame.normalized_rect(rect?)
}

/// Görüntü uzayında `[u0, v0, u1, v1]` (pt, sol üst köken) → kullanıcı uzayında normalize kutu.
fn display_to_user(frame: PageFrame, [u0, v0, u1, v1]: Rect) -> Rect {
    let (x0, y0) = frame.to_user(u0, v0);
    let (x1, y1) = frame.to_user(u1, v1);
    normalize([x0, y0, x1, y1])
}

// ---------------------------------------------------------------------------------------------
// lopdf: sayfa ağacı ve kutu değerleri

fn resolve<'a>(document: &'a Document, mut object: &'a Object) -> Option<&'a Object> {
    for _ in 0..MAX_REFERENCE_DEPTH {
        match object {
            Object::Reference(id) => object = document.get_object(*id).ok()?,
            other => return Some(other),
        }
    }
    None
}

fn parse_rect(document: &Document, object: &Object) -> Option<Rect> {
    let values = resolve(document, object)?.as_array().ok()?;
    if values.len() != 4 {
        return None;
    }
    let mut rect = [0.0; 4];
    for (slot, value) in rect.iter_mut().zip(values) {
        *slot = match resolve(document, value)? {
            Object::Integer(value) => *value as f64,
            Object::Real(value) => f64::from(*value),
            _ => return None,
        };
        if !slot.is_finite() {
            return None;
        }
    }
    Some(normalize(rect))
}

/// Sayfanın kendi değeri ve üst düğümlerden kalıtılan değer (ham nesne olarak).
struct Lookup<'a> {
    own: Option<&'a Object>,
    inherited: Option<&'a Object>,
}

fn lookup<'a>(document: &'a Document, page: ObjectId, key: &[u8]) -> Result<Lookup<'a>, String> {
    let mut current = page;
    let mut visited = HashSet::new();
    let mut own = None;
    for depth in 0..MAX_PARENT_DEPTH {
        if !visited.insert(current) {
            return Err("Sayfa ağacında döngü var".to_string());
        }
        let dict = document
            .get_object(current)
            .and_then(Object::as_dict)
            .map_err(|_| format!("Sayfa ağacı düğümü {} {} okunamadı", current.0, current.1))?;
        if let Ok(value) = dict.get(key) {
            if depth == 0 {
                own = Some(value);
            } else {
                return Ok(Lookup {
                    own,
                    inherited: Some(value),
                });
            }
        }
        match dict.get(b"Parent") {
            Ok(Object::Reference(id)) => current = *id,
            _ => {
                return Ok(Lookup {
                    own,
                    inherited: None,
                })
            }
        }
    }
    Err("Sayfa ağacı çok derin".to_string())
}

fn user_unit(document: &Document, page: ObjectId) -> f64 {
    lookup(document, page, b"UserUnit")
        .ok()
        .and_then(|found| found.own.or(found.inherited))
        .and_then(|value| resolve(document, value))
        .and_then(|value| match value {
            Object::Integer(value) => Some(*value as f64),
            Object::Real(value) => Some(f64::from(*value)),
            _ => None,
        })
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(1.0)
}

/// Bir sayfanın kutularının lopdf'teki hali.
struct PageModel {
    media: Option<Rect>,
    media_source: BoxSource,
    /// Sayfanın kendi değeri: `None` yok, `Some(None)` bozuk.
    own: [Option<Option<Rect>>; 4],
    /// Yalnız CropBox kalıtılır; Bleed/Trim/Art için üst düğümde değer varsa `true`.
    inherited_crop: Option<Option<Rect>>,
    nonstandard_inherited: Vec<PageBoxKind>,
    user_unit: f64,
}

fn page_model(document: &Document, page: ObjectId) -> Result<PageModel, String> {
    let media = lookup(document, page, b"MediaBox")?;
    let (media_rect, media_source) = match (media.own, media.inherited) {
        (Some(value), _) => (parse_rect(document, value), BoxSource::Page),
        (None, Some(value)) => (parse_rect(document, value), BoxSource::Inherited),
        (None, None) => (None, BoxSource::Default),
    };
    let media_source = if media_rect.is_none() && media_source != BoxSource::Default {
        BoxSource::Malformed
    } else {
        media_source
    };
    let mut own = [None; 4];
    let mut inherited_crop = None;
    let mut nonstandard_inherited = Vec::new();
    for kind in PageBoxKind::ALL {
        let found = lookup(document, page, kind.key())?;
        own[kind.slot()] = found.own.map(|value| parse_rect(document, value));
        if let Some(value) = found.inherited {
            if kind == PageBoxKind::Crop {
                inherited_crop = Some(parse_rect(document, value));
            } else {
                nonstandard_inherited.push(kind);
            }
        }
    }
    Ok(PageModel {
        media: media_rect,
        media_source,
        own,
        inherited_crop,
        nonstandard_inherited,
        user_unit: user_unit(document, page),
    })
}

/// Bir sayfanın kutuları, başka modüllerin salt okunur kullanımı için (ör. PDF/X hazırlık
/// denetimi). `own` sırası Crop, Bleed, Trim, Art: `None` yok, `Some(None)` bozuk; değerler
/// normalize. `effective` varsayılanları uygulanmış etkin değerlerdir.
pub(crate) struct PageBoxFacts {
    pub(crate) own: [Option<Option<[f64; 4]>>; 4],
    pub(crate) effective: [Option<[f64; 4]>; 4],
}

pub(crate) fn page_box_facts(document: &Document, page: ObjectId) -> Result<PageBoxFacts, String> {
    let model = page_model(document, page)?;
    let effective = model.effective(&[None; 4]);
    Ok(PageBoxFacts {
        own: model.own,
        effective: effective.rects,
    })
}

/// Kutuların etkin değerleri (varsayılanlar uygulanmış) ve kaynakları.
#[derive(Clone, Copy, Debug)]
struct Effective {
    rects: [Option<Rect>; 4],
    sources: [BoxSource; 4],
}

impl PageModel {
    /// `own` geçersiz kılınmış kutularla etkin değerler. `overrides[slot]`: `None` değişmez,
    /// `Some(None)` kaldırılır, `Some(Some(r))` yazılır.
    fn effective(&self, overrides: &[Option<Option<Rect>>; 4]) -> Effective {
        let own_of = |kind: PageBoxKind| -> Option<Option<Rect>> {
            match overrides[kind.slot()] {
                Some(value) => value.map(Some),
                None => self.own[kind.slot()],
            }
        };
        let (crop, crop_source) = match own_of(PageBoxKind::Crop) {
            Some(Some(rect)) => (Some(rect), BoxSource::Page),
            Some(None) => (None, BoxSource::Malformed),
            None => match self.inherited_crop {
                Some(Some(rect)) => (Some(rect), BoxSource::Inherited),
                Some(None) => (None, BoxSource::Malformed),
                None => (self.media, BoxSource::Default),
            },
        };
        let mut rects = [crop, None, None, None];
        let mut sources = [
            crop_source,
            BoxSource::Default,
            BoxSource::Default,
            BoxSource::Default,
        ];
        for kind in [PageBoxKind::Bleed, PageBoxKind::Trim, PageBoxKind::Art] {
            let (rect, source) = match own_of(kind) {
                Some(Some(rect)) => (Some(rect), BoxSource::Page),
                Some(None) => (None, BoxSource::Malformed),
                None => (crop, BoxSource::Default),
            };
            rects[kind.slot()] = rect;
            sources[kind.slot()] = source;
        }
        Effective { rects, sources }
    }
}

fn box_value(frame: Option<PageFrame>, rect: Option<Rect>, source: BoxSource) -> BoxValue {
    BoxValue {
        rect,
        source,
        normalized: frame.and_then(|frame| normalized_in(frame, rect)),
    }
}

// ---------------------------------------------------------------------------------------------
// PDFium görünümü

/// PDFium'un bir sayfa için okuduğu kutular (normalize) ve görüntü çerçevesi.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PdfiumBoxes {
    /// MediaBox, CropBox, BleedBox, TrimBox, ArtBox; PDFium okuyamazsa `None`.
    raw: [Option<Rect>; 5],
    /// `FPDF_GetPageBoundingBox`: render edilen kutu (CropBox ∩ MediaBox).
    bbox: Option<Rect>,
    rotation: i32,
}

fn read_pdfium_boxes(bindings: &dyn PdfiumLibraryBindings, page: FPDF_PAGE) -> PdfiumBoxes {
    fn get(bindings: &dyn PdfiumLibraryBindings, page: FPDF_PAGE, which: usize) -> Option<Rect> {
        let (mut l, mut b, mut r, mut t) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let found = match which {
            0 => bindings.FPDFPage_GetMediaBox(page, &mut l, &mut b, &mut r, &mut t),
            1 => bindings.FPDFPage_GetCropBox(page, &mut l, &mut b, &mut r, &mut t),
            2 => bindings.FPDFPage_GetBleedBox(page, &mut l, &mut b, &mut r, &mut t),
            3 => bindings.FPDFPage_GetTrimBox(page, &mut l, &mut b, &mut r, &mut t),
            _ => bindings.FPDFPage_GetArtBox(page, &mut l, &mut b, &mut r, &mut t),
        };
        let rect = [f64::from(l), f64::from(b), f64::from(r), f64::from(t)];
        (bindings.is_true(found) && rect.iter().all(|value| value.is_finite()))
            .then(|| normalize(rect))
    }
    let mut fs = FS_RECTF {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    let bbox = bindings
        .is_true(bindings.FPDF_GetPageBoundingBox(page, &mut fs))
        .then(|| {
            normalize([
                f64::from(fs.left),
                f64::from(fs.bottom),
                f64::from(fs.right),
                f64::from(fs.top),
            ])
        });
    PdfiumBoxes {
        raw: [
            get(bindings, page, 0),
            get(bindings, page, 1),
            get(bindings, page, 2),
            get(bindings, page, 3),
            get(bindings, page, 4),
        ],
        bbox,
        rotation: bindings.FPDFPage_GetRotation(page),
    }
}

/// Planın PDFium'dan istediği: sayfanın görüntü çerçevesi ve içerik sınırı.
struct PdfiumView<'d, 'p> {
    document: &'d PdfDocument<'p>,
    bindings: &'p dyn PdfiumLibraryBindings,
}

impl PdfiumView<'_, '_> {
    fn page(&self, index: u32) -> Option<PdfPage<'_>> {
        let index = u16::try_from(index).ok()?;
        self.document.pages().get(index).ok()
    }

    fn frame(&self, index: u32) -> Option<PageFrame> {
        let page = self.page(index)?;
        PageFrame::of(self.bindings, &page)
    }

    /// Boş olmayan piksellerin sınırı, görüntü uzayında `[u0, v0, u1, v1]` (pt). Sayfa boşsa
    /// `Ok(None)`.
    fn content_bounds(&self, index: u32, frame: PageFrame) -> Result<Option<Rect>, String> {
        let page = self
            .page(index)
            .ok_or_else(|| format!("Sayfa {} PDFium ile açılamadı", index + 1))?;
        let (display_width, display_height) = frame.display_size();
        let scale = CONTENT_MEASURE_PIXELS / display_width.max(display_height);
        let pixel_width = (display_width * scale).round().max(1.0) as i32;
        let pixel_height = (display_height * scale).round().max(1.0) as i32;
        let config = PdfRenderConfig::new()
            .set_target_size(pixel_width, pixel_height)
            .render_annotations(false)
            .render_form_data(false);
        let bitmap = page
            .render_with_config(&config)
            .map_err(|error| format!("Sayfa {} render edilemedi: {error}", index + 1))?;
        let (bitmap_width, bitmap_height) = (bitmap.width() as usize, bitmap.height() as usize);
        let rgba = bitmap.as_rgba_bytes();
        if bitmap_width == 0 || bitmap_height == 0 || rgba.len() < bitmap_width * bitmap_height * 4
        {
            return Err(format!("Sayfa {} render'ı beklenmeyen boyutta", index + 1));
        }
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (usize::MAX, usize::MAX, 0, 0);
        for (row, line) in rgba.chunks_exact(bitmap_width * 4).enumerate() {
            for (column, pixel) in line.as_chunks::<4>().0.iter().enumerate() {
                let ink = pixel[0].min(pixel[1]).min(pixel[2]) < CONTENT_INK_THRESHOLD;
                if ink && pixel[3] > 0 {
                    min_x = min_x.min(column);
                    min_y = min_y.min(row);
                    max_x = max_x.max(column);
                    max_y = max_y.max(row);
                }
            }
        }
        if min_x == usize::MAX {
            return Ok(None);
        }
        // Bir piksel pay: kenar yumuşatması sınırı yarım piksel içeri çekebilir.
        let to_u = display_width / bitmap_width as f64;
        let to_v = display_height / bitmap_height as f64;
        Ok(Some([
            (min_x.saturating_sub(1)) as f64 * to_u,
            (min_y.saturating_sub(1)) as f64 * to_v,
            ((max_x + 2).min(bitmap_width)) as f64 * to_u,
            ((max_y + 2).min(bitmap_height)) as f64 * to_v,
        ]))
    }
}

// ---------------------------------------------------------------------------------------------
// Plan

struct PlannedPage {
    index: u32,
    id: ObjectId,
    /// Yazılacak değişiklikler: `Some(r)` yaz, `None` kaldır.
    updates: Vec<(PageBoxKind, Option<Rect>)>,
    /// Düzenlemeden sonra Crop (etkin, varsayılan uygulanmış) ve MediaBox.
    crop_after: Rect,
    media: Rect,
    /// Kaldırılan CropBox'ın yerine kalıtılan değer (PDFium'un okuyabileceği).
    inherited_crop: Option<Rect>,
    preview: PageBoxPreview,
}

struct Plan {
    pages: Vec<PlannedPage>,
    errors: Vec<String>,
}

impl Plan {
    fn changed(&self) -> bool {
        self.pages.iter().any(|page| !page.updates.is_empty())
    }

    fn report(&self) -> PageBoxPlanReport {
        let mut errors = self.errors.clone();
        if errors.is_empty() && !self.changed() {
            errors.push("İstenen kutular belgedekiyle aynı; değişiklik yok".to_string());
        }
        PageBoxPlanReport {
            accepted: errors.is_empty(),
            errors,
            pages: self.pages.iter().map(|page| page.preview.clone()).collect(),
        }
    }
}

fn plan(
    document: &Document,
    page_ids: &[ObjectId],
    view: &PdfiumView<'_, '_>,
    edit: &PageBoxEdit,
) -> Plan {
    let mut plan = Plan {
        pages: Vec::new(),
        errors: Vec::new(),
    };
    let push_error = |errors: &mut Vec<String>, message: String| {
        if errors.len() < MAX_ERRORS {
            errors.push(message);
        }
    };
    let mut pages: Vec<u32> = edit.pages.clone();
    pages.sort_unstable();
    for index in pages {
        let label = index + 1;
        let Some(&id) = page_ids.get(index as usize) else {
            push_error(
                &mut plan.errors,
                format!(
                    "Sayfa {label} belgede yok (sayfa sayısı {})",
                    page_ids.len()
                ),
            );
            continue;
        };
        match plan_page(document, id, index, view, edit) {
            Ok(page) => plan.pages.push(page),
            Err(messages) => {
                for message in messages {
                    push_error(&mut plan.errors, format!("Sayfa {label}: {message}"));
                }
            }
        }
    }
    plan
}

fn plan_page(
    document: &Document,
    id: ObjectId,
    index: u32,
    view: &PdfiumView<'_, '_>,
    edit: &PageBoxEdit,
) -> Result<PlannedPage, Vec<String>> {
    let model = page_model(document, id).map_err(|message| vec![message])?;
    let media = model
        .media
        .ok_or_else(|| vec!["MediaBox okunamadı; kutular düzenlenemez".to_string()])?;
    let frame = view
        .frame(index)
        .ok_or_else(|| vec!["PDFium görüntü çerçevesi okunamadı".to_string()])?;
    let mut errors = Vec::new();
    for kind in &model.nonstandard_inherited {
        errors.push(format!(
            "{} sayfa ağacının üst düğümünde tanımlı (kalıtılmaz); bu sayfa düzenlenemez",
            kind.name()
        ));
    }
    let (display_width, display_height) = frame.display_size();
    let mut overrides: [Option<Option<Rect>>; 4] = [None; 4];
    for change in &edit.changes {
        let name = change.target.name();
        let display = match change.spec {
            BoxSpec::Clear => {
                overrides[change.target.slot()] = Some(None);
                continue;
            }
            BoxSpec::Margins {
                top,
                right,
                bottom,
                left,
            } => [left, top, display_width - right, display_height - bottom],
            BoxSpec::Normalized {
                x,
                y,
                width,
                height,
            } => [
                x * display_width,
                y * display_height,
                (x + width) * display_width,
                (y + height) * display_height,
            ],
            BoxSpec::ContentBounds { margin } => match view.content_bounds(index, frame) {
                Ok(Some([u0, v0, u1, v1])) => [
                    (u0 - margin).max(0.0),
                    (v0 - margin).max(0.0),
                    (u1 + margin).min(display_width),
                    (v1 + margin).min(display_height),
                ],
                Ok(None) => {
                    errors.push(format!("{name}: sayfada içerik bulunamadı"));
                    continue;
                }
                Err(message) => {
                    errors.push(message);
                    continue;
                }
            },
        };
        if display[2] - display[0] <= 0.0 || display[3] - display[1] <= 0.0 {
            errors.push(format!("{name} boyutu sıfır ya da negatif olur"));
            continue;
        }
        let user = display_to_user(frame, display).map(quantize);
        if !user.iter().all(|value| value.is_finite()) || width(user) <= 0.0 || height(user) <= 0.0
        {
            errors.push(format!("{name} boyutu sıfır ya da negatif olur"));
            continue;
        }
        if !contains(media, user) {
            errors.push(format!("{name} MediaBox'ın dışına taşıyor"));
            continue;
        }
        overrides[change.target.slot()] = Some(Some(user));
    }

    // Yalnız gerçekten değişen anahtarlar yazılır.
    let mut updates = Vec::new();
    for kind in PageBoxKind::ALL {
        match overrides[kind.slot()] {
            None => {}
            Some(None) => {
                if model.own[kind.slot()].is_some() {
                    updates.push((kind, None));
                }
            }
            Some(Some(rect)) => {
                let same = matches!(model.own[kind.slot()], Some(Some(own)) if close(own, rect));
                if !same {
                    updates.push((kind, Some(rect)));
                }
            }
        }
    }

    // Değişmeyen ama bozuk bir kutu sonucu belirsiz bırakır.
    for kind in PageBoxKind::ALL {
        if overrides[kind.slot()].is_none() && matches!(model.own[kind.slot()], Some(None)) {
            errors.push(format!(
                "{} bozuk; düzenlemeye bu kutuyu da ekleyin (yeni değer ya da kaldır)",
                kind.name()
            ));
        }
    }
    if (overrides[PageBoxKind::Crop.slot()].is_none() && model.own[0].is_none())
        || overrides[PageBoxKind::Crop.slot()] == Some(None)
    {
        if let Some(None) = model.inherited_crop {
            errors.push("Kalıtılan CropBox bozuk; CropBox'a yeni bir değer verin".to_string());
        }
    }

    let after = model.effective(&overrides);
    let crop_after = after.rects[0].unwrap_or(media);
    if overrides[0] == Some(None) {
        if let Some(Some(inherited)) = model.inherited_crop {
            if !contains(media, inherited) {
                errors.push(
                    "CropBox kaldırılırsa kalıtılan CropBox MediaBox'ın dışına taşıyor".to_string(),
                );
            }
        }
    }
    if intersect(crop_after, media).is_none() {
        errors.push("Görüntülenecek alan (CropBox ∩ MediaBox) boş olur".to_string());
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    let warnings = warnings_for(&model, &after, media);
    let inherited_crop = model.inherited_crop.flatten();
    let preview = PageBoxPreview {
        page_index: index,
        changed: !updates.is_empty(),
        crop: box_value(Some(frame), after.rects[0], after.sources[0]),
        bleed: box_value(Some(frame), after.rects[1], after.sources[1]),
        trim: box_value(Some(frame), after.rects[2], after.sources[2]),
        art: box_value(Some(frame), after.rects[3], after.sources[3]),
        warnings,
    };
    Ok(PlannedPage {
        index,
        id,
        updates,
        crop_after,
        media,
        inherited_crop,
        preview,
    })
}

fn warnings_for(model: &PageModel, after: &Effective, media: Rect) -> Vec<String> {
    let mut warnings = Vec::new();
    let explicit = |kind: PageBoxKind| after.sources[kind.slot()] == BoxSource::Page;
    let rect = |kind: PageBoxKind| after.rects[kind.slot()];
    if let (Some(trim), Some(bleed)) = (rect(PageBoxKind::Trim), rect(PageBoxKind::Bleed)) {
        if (explicit(PageBoxKind::Trim) || explicit(PageBoxKind::Bleed)) && !contains(bleed, trim) {
            warnings.push("TrimBox, BleedBox'ın dışına taşıyor".to_string());
        }
    }
    if let Some(crop) = rect(PageBoxKind::Crop) {
        for kind in [PageBoxKind::Bleed, PageBoxKind::Trim, PageBoxKind::Art] {
            if let Some(value) = rect(kind).filter(|_| explicit(kind)) {
                if !contains(crop, value) {
                    warnings.push(format!(
                        "{} CropBox'ın dışına taşıyor; görüntülenen sayfa dışında kalan kısım gösterilmez",
                        kind.name()
                    ));
                }
                if !contains(media, value) {
                    warnings.push(format!("{} MediaBox'ın dışına taşıyor", kind.name()));
                }
            }
        }
    }
    for kind in PageBoxKind::ALL {
        if let Some(value) = rect(kind).filter(|_| explicit(kind)) {
            let (w, h) = (width(value), height(value));
            if w < ANNEX_C_MIN || h < ANNEX_C_MIN || w > ANNEX_C_MAX || h > ANNEX_C_MAX {
                warnings.push(format!(
                    "{} boyutu ISO 32000-1 Annex C'nin önerdiği 3–14 400 birim aralığının dışında",
                    kind.name()
                ));
            }
        }
    }
    if (model.user_unit - 1.0).abs() > f64::EPSILON {
        warnings.push(format!(
            "Sayfanın /UserUnit değeri {}; kutu değerleri kullanıcı birimindedir",
            model.user_unit
        ));
    }
    warnings
}

// ---------------------------------------------------------------------------------------------
// Salt okunur inceleme

/// Snapshot'taki sayfa kutuları ve (istenirse) bir düzenlemenin uygulanmadan planı.
pub(crate) fn inspect_snapshot(
    pdfium: &Pdfium,
    snapshot: &Path,
    credential: Option<&str>,
    request: &PageBoxInspectRequest,
) -> Result<PageBoxLayout, String> {
    validate_inspect_request(request)?;
    let bytes = crate::document_structure::read_bounded_bytes(
        snapshot,
        crate::document_structure::MAX_STRUCTURE_INPUT_BYTES,
        || "PDF sayfa kutularını okumak için çok büyük (256 MiB sınırı)".to_string(),
    )?;
    let document = crate::lopdf_compat::load_mem_with_credential(&bytes, credential)
        .map_err(|error| format!("PDF yapısı ayrıştırılamadı: {error:?}"))?;
    let encrypted = crate::lopdf_compat::was_encrypted(&document);
    let unsupported_encrypt_dict = encrypted
        && document
            .encryption_state
            .as_ref()
            .and_then(|state| state.encrypt_object_id())
            .is_none();
    let (_, _, permissions) = read_file_security(pdfium.bindings(), snapshot, credential)?;
    let high = crate::pdf_engine::open_pdfium_doc(pdfium, &snapshot.to_string_lossy(), credential)?;
    let page_ids: Vec<ObjectId> = document.get_pages().into_values().collect();
    if usize::from(high.pages().len()) != page_ids.len() {
        return Err("PDFium ve yapı okuyucusu farklı sayıda sayfa görüyor".to_string());
    }
    let view = PdfiumView {
        document: &high,
        bindings: pdfium.bindings(),
    };
    let listed: BTreeSet<u32> = request.pages.iter().copied().collect();
    let mut pages = Vec::with_capacity(listed.len());
    for index in listed {
        let Some(&id) = page_ids.get(index as usize) else {
            return Err(format!("Sayfa {} belgede yok", index + 1));
        };
        let model = page_model(&document, id)?;
        let frame = view.frame(index);
        let effective = model.effective(&[None; 4]);
        let (display_width, display_height) =
            frame.map(|frame| frame.display_size()).unwrap_or_default();
        let rotation = frame.map_or(0, |frame| u32::from(frame.rotation) * 90);
        pages.push(PageBoxesInfo {
            page_index: index,
            rotation_degrees: rotation,
            user_unit: model.user_unit,
            display_size: [display_width, display_height],
            media: box_value(frame, model.media, model.media_source),
            crop: box_value(frame, effective.rects[0], effective.sources[0]),
            bleed: box_value(frame, effective.rects[1], effective.sources[1]),
            trim: box_value(frame, effective.rects[2], effective.sources[2]),
            art: box_value(frame, effective.rects[3], effective.sources[3]),
        });
    }
    let (editable, reason) = if !permissions.modify {
        (
            false,
            Some(RequiredPermission::Modify.denied_message(Some(WHAT))),
        )
    } else if unsupported_encrypt_dict {
        (
            false,
            Some(format!(
                "Şifreli PDF'nin güvenlik sözlüğü artımlı {WHAT} için desteklenmiyor"
            )),
        )
    } else {
        (true, None)
    };
    let plan = match (&request.edit, editable) {
        (Some(edit), true) => Some(plan(&document, &page_ids, &view, edit).report()),
        _ => None,
    };
    Ok(PageBoxLayout {
        page_count: page_ids.len().min(u32::MAX as usize) as u32,
        editable,
        reason,
        pages,
        plan,
    })
}

// ---------------------------------------------------------------------------------------------
// Yazım

/// PDFium'un yazımdan sonra okuması beklenen değer.
#[derive(Clone, Copy, Debug)]
enum Expect {
    Exactly(Option<Rect>),
    /// Kaldırılan anahtar: PDFium kalıtılan değeri ya da hiçbir şey okuyabilir.
    InheritedOrNone(Option<Rect>),
}

impl Expect {
    fn matches(self, actual: Option<Rect>) -> bool {
        let same = |expected: Option<Rect>| match (expected, actual) {
            (None, None) => true,
            (Some(a), Some(b)) => close(a, b),
            _ => false,
        };
        match self {
            Self::Exactly(expected) => same(expected),
            Self::InheritedOrNone(inherited) => actual.is_none() || same(inherited),
        }
    }
}

struct ExpectedPage {
    index: u32,
    raw: [Expect; 5],
    bbox: Option<Rect>,
    rotation: i32,
    edited: bool,
}

const RAW_NAMES: [&str; 5] = ["MediaBox", "CropBox", "BleedBox", "TrimBox", "ArtBox"];

/// `file_path`'teki PDF'in seçili sayfalarının kutularını değiştirir; yerinde, atomik, artımlı.
pub(crate) fn set_page_boxes_report(
    file_path: String,
    edit: PageBoxEdit,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let preflight = |detail: String| {
        DocumentIoError::new(
            OPERATION,
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail,
        )
    };
    validate_edit(&edit).map_err(preflight)?;
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        OPERATION,
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| write(pdfium, &source, write_password.as_deref(), temp, &edit),
        |document, expected| verify_saved(document, expected),
    )
}

fn write(
    pdfium: &Pdfium,
    source: &Path,
    password: Option<&str>,
    temp: &Path,
    edit: &PageBoxEdit,
) -> Result<Vec<ExpectedPage>, DocumentIoFailure> {
    let mut writer = StructureWriter::load_with_credential(source, password, WHAT)?;
    check_page_count_with_permission(
        pdfium,
        source,
        password,
        RequiredPermission::Modify,
        &writer,
    )?;
    let document = crate::pdf_engine::open_pdfium_doc(
        pdfium,
        source.to_string_lossy().as_ref(),
        password,
    )
    .map_err(DocumentIoFailure::preflight)?;
    let bindings = pdfium.bindings();
    let view = PdfiumView {
        document: &document,
        bindings,
    };
    let page_ids = writer.page_ids();
    let planned = plan(writer.previous(), &page_ids, &view, edit);
    let report = planned.report();
    if !report.accepted {
        return Err(DocumentIoFailure::preflight(report.errors.join("; ")));
    }

    // Önce: PDFium'un bütün sayfalarda okuduğu kutular.
    let mut expected = Vec::with_capacity(page_ids.len());
    for index in 0..page_ids.len() {
        let page = u16::try_from(index)
            .ok()
            .and_then(|index| document.pages().get(index).ok())
            .ok_or_else(|| {
                DocumentIoFailure::preflight(format!("Sayfa {} okunamadı", index + 1))
            })?;
        let before = read_pdfium_boxes(bindings, bindings.get_handle_from_page(&page));
        expected.push(ExpectedPage {
            index: index as u32,
            raw: before.raw.map(Expect::Exactly),
            bbox: before.bbox,
            rotation: before.rotation,
            edited: false,
        });
    }
    drop(document);

    let changed_ids: BTreeSet<ObjectId> = planned
        .pages
        .iter()
        .filter(|page| !page.updates.is_empty())
        .map(|page| page.id)
        .collect();
    for page in planned.pages.iter().filter(|page| !page.updates.is_empty()) {
        writer.edit(page.id, |dict| {
            for (kind, value) in &page.updates {
                match value {
                    Some(rect) => dict.set(kind.key(), rect_object(*rect)),
                    None => {
                        dict.remove(kind.key());
                    }
                }
            }
        })?;
        let target = &mut expected[page.index as usize];
        target.edited = true;
        for (kind, value) in &page.updates {
            target.raw[kind.slot() + 1] = match value {
                Some(rect) => Expect::Exactly(Some(*rect)),
                None if *kind == PageBoxKind::Crop => Expect::InheritedOrNone(page.inherited_crop),
                None => Expect::Exactly(None),
            };
        }
        target.bbox = intersect(page.crop_after, page.media);
    }

    // Yalnız düzenlenen sayfa sözlükleri yeni revizyonda; onlarda da yalnız kutu anahtarları.
    let written: BTreeSet<ObjectId> = writer.written_object_ids().into_iter().collect();
    if written != changed_ids {
        return Err(DocumentIoFailure::invariant(
            "Artımlı güncelleme düzenlenen sayfa sözlüklerinden başka nesne içeriyor",
        ));
    }
    for id in &changed_ids {
        let before = writer
            .previous()
            .get_object(*id)
            .and_then(Object::as_dict)
            .map_err(|_| DocumentIoFailure::invariant("Önceki sayfa sözlüğü okunamadı"))?;
        let after = writer.dict(*id)?;
        let others = |dict: &lopdf::Dictionary| -> Vec<String> {
            let mut entries: Vec<String> = dict
                .iter()
                .filter(|(key, _)| {
                    !PageBoxKind::ALL
                        .iter()
                        .any(|kind| kind.key() == key.as_slice())
                })
                .map(|(key, value)| format!("{key:?}={value:?}"))
                .collect();
            entries.sort();
            entries
        };
        if others(before) != others(after) {
            return Err(DocumentIoFailure::invariant(
                "Sayfa sözlüğünde kutu anahtarlarından başka bir değer değişti",
            ));
        }
    }
    writer.finish(temp)?;
    Ok(expected)
}

/// Yazılan dosyada PDFium'un okuduğu kutular beklenenle aynı mı: düzenlenen sayfalarda yeni
/// değerler, ötekilerde önceki değerler. Görüntü çerçevesi de tutarlı olmalı.
fn verify_saved(
    document: &PdfDocument<'_>,
    expected: &[ExpectedPage],
) -> Result<(), DocumentIoFailure> {
    if usize::from(document.pages().len()) != expected.len() {
        return Err(DocumentIoFailure::invariant("Sayfa sayısı değişti"));
    }
    let bindings = document.bindings();
    for page_expected in expected {
        let label = page_expected.index + 1;
        let page = document
            .pages()
            .get(page_expected.index as u16)
            .map_err(|error| {
                DocumentIoFailure::invariant(format!("Sayfa {label} okunamadı: {error}"))
            })?;
        let actual = read_pdfium_boxes(bindings, bindings.get_handle_from_page(&page));
        for (slot, expect) in page_expected.raw.iter().enumerate() {
            if !expect.matches(actual.raw[slot]) {
                return Err(DocumentIoFailure::invariant(format!(
                    "Sayfa {label} {}: PDFium {:?} okudu, beklenen {:?}",
                    RAW_NAMES[slot], actual.raw[slot], expect
                )));
            }
        }
        let bbox_ok = match (page_expected.bbox, actual.bbox) {
            (Some(a), Some(b)) => close(a, b),
            (None, None) => true,
            _ => false,
        };
        if !bbox_ok {
            return Err(DocumentIoFailure::invariant(format!(
                "Sayfa {label} görüntülenen kutusu {:?}, beklenen {:?}",
                actual.bbox, page_expected.bbox
            )));
        }
        if actual.rotation != page_expected.rotation {
            return Err(DocumentIoFailure::invariant(format!(
                "Sayfa {label} döndürmesi değişti"
            )));
        }
        if page_expected.edited && PageFrame::of(bindings, &page).is_none() {
            return Err(DocumentIoFailure::invariant(format!(
                "Sayfa {label} görüntü çerçevesi PDFium'un sayfa boyutuyla tutarsız"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
