#![no_main]

use libfuzzer_sys::fuzz_target;
use pdfium_render::prelude::*;
use std::sync::OnceLock;

static PDFIUM: OnceLock<Option<Pdfium>> = OnceLock::new();

fn init_pdfium() -> Option<Pdfium> {
    let bindings = Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("../lib"))
        .or_else(|_| Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path("./")))
        .or_else(|_| Pdfium::bind_to_system_library())
        .ok()?;
    Some(Pdfium::new(bindings))
}

fuzz_target!(|data: &[u8]| {
    let Some(pdfium) = PDFIUM.get_or_init(init_pdfium).as_ref() else {
        return;
    };

    // FPDF_LoadMemDocument -> equivalent to load_pdf_from_byte_slice
    if let Ok(doc) = pdfium.load_pdf_from_byte_slice(data, None) {
        let pages = doc.pages();
        if !pages.is_empty() {
            if let Ok(page) = pages.get(0) {
                let config = PdfRenderConfig::new()
                    .set_target_width(100)
                    .set_clear_color(PdfColor::WHITE);
                let _ = page.render_with_config(&config);

                if let Ok(text) = page.text() {
                    let _ = text.all();
                }
            }
        }
    }
});
