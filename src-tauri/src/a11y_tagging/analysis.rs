//! PDFium ile sayfa nesnelerinin okunması: tür, görüntülenen sayfadaki kutu, metin ve biçim.
//!
//! PDFium burada kanonik metin ve geometri kaynağıdır. Kutular, dışa aktarmanın kullandığı
//! görüntü çerçevesine (`/Rotate` ve CropBox uygulanmış, sol alt köken) çevrilir; böylece rol
//! çıkarımı dışa aktarmanın paragraf ve tablo kararlarını aynı koordinatlarda kullanır.

use super::content::UnitKind;
use crate::document_export::{Frame, Style};
use pdfium_render::prelude::*;

/// Bir sayfa nesnesinin metni ve biçimi.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TextInfo {
    pub(crate) text: String,
    pub(crate) style: Style,
    /// Görünmez metin (render modu 3), ör. aranabilir PDF'in OCR katmanı.
    pub(crate) invisible: bool,
}

/// Bir sayfa nesnesi (içerik akışındaki bir birim).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ObjectInfo {
    pub(crate) kind: UnitKind,
    /// Görüntülenen sayfada `[x0, y0, x1, y1]` (punto, y yukarı).
    pub(crate) rect: [f64; 4],
    pub(crate) text: Option<TextInfo>,
    /// Form XObject'in içinde metin / görsel var mı.
    pub(crate) form_has_text: bool,
    pub(crate) form_has_image: bool,
}

/// Bir sayfanın nesneleri, içerik akışı sırasıyla.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PageInfo {
    /// Görüntülenen sayfa boyutu.
    pub(crate) width: f64,
    pub(crate) height: f64,
    pub(crate) objects: Vec<ObjectInfo>,
}

fn rect_of(object: &PdfPageObject<'_>, frame: Frame) -> [f64; 4] {
    object.bounds().map_or([0.0; 4], |bounds| {
        let rect = bounds.to_rect();
        frame.rect(
            [
                rect.left().value,
                rect.bottom().value,
                rect.right().value,
                rect.top().value,
            ]
            .map(f64::from),
        )
    })
}

fn text_style(object: &PdfPageObject<'_>, text: &PdfPageTextObject<'_>, frame: Frame) -> Style {
    let font = text.font();
    let name = font.name().to_ascii_lowercase();
    let weight = match font.weight() {
        Ok(
            PdfFontWeight::Weight600
            | PdfFontWeight::Weight700Bold
            | PdfFontWeight::Weight800
            | PdfFontWeight::Weight900,
        ) => true,
        Ok(PdfFontWeight::Custom(weight)) => weight >= 600,
        _ => false,
    };
    let bold = weight
        || ["bold", "black", "heavy", "semibold", "demi"]
            .iter()
            .any(|part| name.contains(part));
    let italic = font.italic_angle().is_ok_and(|angle| angle != 0)
        || name.contains("italic")
        || name.contains("oblique");
    let color = object.fill_color().map_or([0.0; 3], |color| {
        [color.red(), color.green(), color.blue()].map(|c| f64::from(c) / 255.0)
    });
    let angle = text.matrix().map_or(0.0, |m| {
        f64::from(m.b()).atan2(f64::from(m.a())).to_degrees()
    });
    let mut rotation = (angle - f64::from(frame.rotation())).rem_euclid(360.0);
    if rotation > 180.0 {
        rotation -= 360.0;
    }
    if rotation.abs() < 0.5 {
        rotation = 0.0;
    }
    Style {
        size: (f64::from(text.scaled_font_size().value) * 2.0).round() / 2.0,
        bold,
        italic,
        color,
        rotation,
    }
}

/// Bir sayfanın nesneleri. Türü PDFium'da tanımsız olan nesne `None` olur (eşleme reddedilir).
pub(crate) fn read_page(pdfium: &Pdfium, page: &PdfPage<'_>) -> Result<PageInfo, String> {
    let frame = crate::document_export::frame(pdfium, page);
    let (width, height) = frame.displayed_size();
    let mut objects = Vec::new();
    for object in page.objects().iter() {
        let kind = match object.object_type() {
            PdfPageObjectType::Text => UnitKind::Text,
            PdfPageObjectType::Path => UnitKind::Path,
            PdfPageObjectType::Image => UnitKind::Image,
            PdfPageObjectType::Shading => UnitKind::Shading,
            PdfPageObjectType::XObjectForm => UnitKind::Form,
            PdfPageObjectType::Unsupported => {
                return Err("PDFium desteklenmeyen bir sayfa nesnesi bildirdi".to_string())
            }
        };
        let rect = rect_of(&object, frame);
        let text = object.as_text_object().map(|text| TextInfo {
            text: text.text(),
            style: text_style(&object, text, frame),
            invisible: text.render_mode() == PdfPageTextRenderMode::Invisible,
        });
        let (mut form_has_text, mut form_has_image) = (false, false);
        if let Some(form) = object.as_x_object_form_object() {
            for child in form.iter() {
                match child.object_type() {
                    PdfPageObjectType::Text => form_has_text = true,
                    PdfPageObjectType::Image => form_has_image = true,
                    _ => {}
                }
            }
        }
        objects.push(ObjectInfo {
            kind,
            rect,
            text,
            form_has_text,
            form_has_image,
        });
    }
    Ok(PageInfo {
        width,
        height,
        objects,
    })
}
