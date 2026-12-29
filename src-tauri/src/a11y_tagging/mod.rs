//! Otomatik etiketleme (Prompt 13A): etiketsiz bir PDF'e yapı ağacı eklenir.
//!
//! Sonuç `StructTreeRoot`, `ParentTree`, sayfalarda `/StructParents` ve `/Tabs /S`, katalogda
//! `MarkInfo /Marked true`, içerikte MCID'li işaretli içerik ve dekoratif içerik için `/Artifact`
//! taşır. Görünüm değişmez: yalnız işaret operatörleri eklenir ve her sayfanın render'ı önce/sonra
//! karşılaştırılır. Roller sezgiseldir; sonuç "etiketlendi; insan incelemesi gerekli" diye sunulur,
//! hiçbir zaman erişilebilirlik ya da PDF/UA uygunluğu iddiası taşımaz. `Figure` öğelerine alt
//! metin yazılmaz (boş ya da uydurma alt metin asla yazılmaz).
//!
//! Sınır (AGENTS.md): yalnız job worker'da, session snapshot'ının kopyası üzerinde
//! `atomic_write_pdf` içinde çalışır. PDFium nesneleri, metni, geometriyi ve render'ı verir ve
//! sonucu doğrular; lopdf yalnız yapısal yazım yapar (içeriğe işaret ekleme, yapı ağacı),
//! artımlı olarak. Şifreli, zaten ya da kısmen etiketli belgeler ve sınırı aşan belgeler açık
//! bir mesajla reddedilir; belge değişmez.

pub(crate) mod analysis;
pub(crate) mod content;
pub(crate) mod reading_order;
pub(crate) mod roles;
mod verify;
mod writer;

use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoStage,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const OPERATION: &str = "auto_tag";
pub(crate) const WHAT: &str = "otomatik etiketleme";
/// Otomatik etiketlenebilecek en fazla sayfa.
pub const MAX_TAG_PAGES: usize = 500;
/// `/Lang` değeri için üst sınır (BCP 47 etiketi).
pub const MAX_LANGUAGE_CHARS: usize = 35;

/// Otomatik etiketleme isteği.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AutoTagRequest {
    /// Belge dili (`/Lang`, BCP 47). Boşsa yazılmaz; asla tahmin edilmez.
    #[serde(default)]
    pub language: Option<String>,
}

pub(crate) fn validate_request(request: &AutoTagRequest) -> Result<(), String> {
    let Some(language) = request.language.as_deref().map(str::trim) else {
        return Ok(());
    };
    if language.is_empty() {
        return Ok(());
    }
    if language.chars().count() > MAX_LANGUAGE_CHARS
        || !crate::a11y::valid_language_tag(Some(language))
    {
        return Err(format!(
            "Belge dili geçerli bir BCP 47 etiketi olmalı (ör. tr, en-US): {language:?}"
        ));
    }
    Ok(())
}

/// Belgeyi yerinde (atomik olarak) etiketler.
pub(crate) fn auto_tag_report(
    file_path: String,
    request: AutoTagRequest,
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
    validate_request(&request).map_err(preflight)?;
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        OPERATION,
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| {
            writer::write(pdfium, &source, write_password.as_deref(), temp, &request).map(|_| ())
        },
        |_, ()| Ok(()),
    )
}

#[cfg(test)]
mod tests;
