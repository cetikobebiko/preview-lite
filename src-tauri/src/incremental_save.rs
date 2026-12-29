//! Artımlı (append-only) PDF kaydı ve doğrulaması
//! (docs/engineering/undo-redo-and-incremental-save-design.md §4.2–§4.4).
//!
//! PDFium'un `FPDF_SaveAsCopy(FPDF_INCREMENTAL)` yolu, onun xref stream kusurunun onarımı ve
//! artımlı çıktının commit'ten önce denetlenmesi burada toplanır. Yalnız job worker'da, session
//! snapshot'ının kopyası üzerinde, `atomic_write_pdf` içinde çağrılır.
//!
//! `find_xref_inconsistency` kullanıcı PDF'ini lopdf ile ayrıştırır. AGENTS.md'nin lopdf
//! sınırları içindedir: yalnız yapısal denetimdir, render veya geometri üretmez, belgeyi
//! değiştirmez ve aynı worker sınırında çalışır. Gerekçe: PDFium onarılmış (tutarsız) bir xref
//! zinciri üzerine artımlı kayıtta `/Prev`'i sessizce düşürür ve zinciri koparır (tasarım §8.1,
//! S4); PDFium bunu bildiren bir API sunmaz.

mod compact;

use crate::document_io::DocumentIoFailure;
use pdfium_render::prelude::*;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::io::Write;
use std::os::raw::{c_int, c_ulong};
use std::path::Path;

pub(crate) const FPDF_INCREMENTAL: FPDF_DWORD = 1;
pub(crate) const FPDF_FULL_REWRITE: FPDF_DWORD = 0;

/// Bir mutasyonun working PDF'i nasıl yazdığı (tasarım §4.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WriteMode {
    /// Girdinin baytları aynen korundu, değişiklikler sona eklendi; §4.3 denetimleri geçti.
    Appended,
    /// Artımlı, ancak değişmemiş nesneler de yazıldı (ham PDFium çıktısı, karar K5).
    AppendedUnminimized,
    /// Belge baştan yazıldı; mevcut imzalar geçerliliğini yitirir.
    Rewritten,
}

/// Ham PDFium belge handle'ı. pdfium-render 0.8.37 `PdfDocument`'in handle'ını açmadığı için
/// artımlı kayıt (`FPDF_SaveAsCopy` bayrakları) yalnız ham binding'lerle açılan belgede yapılabilir.
pub struct RawDocument<'b> {
    pub bindings: &'b dyn PdfiumLibraryBindings,
    pub handle: FPDF_DOCUMENT,
}

impl<'b> RawDocument<'b> {
    /// PDFium belgeyi açamazsa `None`; hata metnini çağıran kendi bağlamında verir.
    pub fn open(
        bindings: &'b dyn PdfiumLibraryBindings,
        path: &str,
        password: Option<&str>,
    ) -> Option<Self> {
        let handle = bindings.FPDF_LoadDocument(path, password);
        (!handle.is_null()).then_some(Self { bindings, handle })
    }
}

impl<'b> RawDocument<'b> {
    /// Bir mutasyon için açar: yol UTF-8 olmalı, PDFium belgeyi verilen parola ile açabilmeli ve
    /// şifreliyse `required` izni belgede açık olmalıdır (ham PDFium binding'leriyle kontrol
    /// edilir; `pdfium-render` `.permissions()` AES-256 R5/R6'da başarısız olur).
    #[allow(dead_code)] // Wave 2 PDFium mutasyon modülleri tarafından kullanılacak
    pub(crate) fn open_for_mutation_with_permission(
        bindings: &'b dyn PdfiumLibraryBindings,
        source: &Path,
        password: Option<&str>,
        required: crate::pdf_permissions::RequiredPermission,
    ) -> Result<Self, DocumentIoFailure> {
        let path = source
            .to_str()
            .ok_or_else(|| DocumentIoFailure::preflight("PDF yolu UTF-8 değil"))?;
        let document = Self::open(bindings, path, password).ok_or_else(|| {
            DocumentIoFailure::preflight(format!(
                "PDF yüklenemedi (PDFium hata kodu {})",
                bindings.FPDF_GetLastError()
            ))
        })?;
        crate::pdf_permissions::check_raw_document_permission(bindings, document.handle, required)
            .map_err(DocumentIoFailure::preflight)?;
        Ok(document)
    }

    #[allow(dead_code)] // Wave 2 PDFium mutasyon modülleri tarafından kullanılacak
    pub(crate) fn security_handler_revision(&self) -> i32 {
        self.bindings.FPDF_GetSecurityHandlerRevision(self.handle)
    }

    /// Bir mutasyon için açar: yol UTF-8 olmalı, PDFium belgeyi açabilmeli ve belge şifresiz
    /// olmalı (şifreli belge mutasyonları henüz desteklenmiyor; `ensure_unprotected` ile aynı).
    pub(crate) fn open_for_mutation(
        bindings: &'b dyn PdfiumLibraryBindings,
        source: &Path,
        password: Option<&str>,
    ) -> Result<Self, DocumentIoFailure> {
        let path = source
            .to_str()
            .ok_or_else(|| DocumentIoFailure::preflight("PDF yolu UTF-8 değil"))?;
        let document = Self::open(bindings, path, password).ok_or_else(|| {
            DocumentIoFailure::preflight(format!(
                "PDF yüklenemedi (PDFium hata kodu {})",
                bindings.FPDF_GetLastError()
            ))
        })?;
        let revision = bindings.FPDF_GetSecurityHandlerRevision(document.handle);
        if revision != -1 {
            return Err(DocumentIoFailure::preflight(format!(
                "Şifreli PDF mutasyonları henüz desteklenmiyor (security handler revision: {revision})"
            )));
        }
        Ok(document)
    }

    pub(crate) fn page_count(&self) -> Result<u16, DocumentIoFailure> {
        u16::try_from(self.bindings.FPDF_GetPageCount(self.handle)).map_err(|_| {
            DocumentIoFailure::preflight("PDF sayfa sayısı desteklenen aralıkta değil")
        })
    }
}

impl Drop for RawDocument<'_> {
    fn drop(&mut self) {
        self.bindings.FPDF_CloseDocument(self.handle);
    }
}

/// Ham PDFium sayfa handle'ı; düşerken kapanır. Kayıttan önce düşürülmelidir.
pub(crate) struct RawPage<'d> {
    pub(crate) bindings: &'d dyn PdfiumLibraryBindings,
    pub(crate) handle: FPDF_PAGE,
    _document: std::marker::PhantomData<&'d RawDocument<'d>>,
}

impl<'d> RawPage<'d> {
    pub(crate) fn load(
        document: &'d RawDocument<'_>,
        index: u32,
    ) -> Result<Self, DocumentIoFailure> {
        let handle = c_int::try_from(index)
            .map(|index| document.bindings.FPDF_LoadPage(document.handle, index))
            .unwrap_or(std::ptr::null_mut());
        if handle.is_null() {
            return Err(DocumentIoFailure::preflight(format!(
                "Sayfa bulunamadı: {index}"
            )));
        }
        Ok(Self {
            bindings: document.bindings,
            handle,
            _document: std::marker::PhantomData,
        })
    }
}

impl Drop for RawPage<'_> {
    fn drop(&mut self) {
        self.bindings.FPDF_ClosePage(self.handle);
    }
}

/// PDFium ile düzenlenmiş `document`'i `source`'un artımlı güncellemesi olarak `temp`'e yazar
/// (tasarım §4.3–§4.4, §9.1 K5-B). Sıra:
///
/// 1. `source`'un xref zinciri tutarsızsa eklenecek sağlam bir zincir yoktur (S4).
/// 2. `FPDF_INCREMENTAL` ile kayıt ve PDFium'un xref stream kusurunun onarımı.
/// 3. `validate_append_only`: çıktı `source`'un baytlarıyla başlar ve zincire doğru bağlanır.
/// 4. K5-B sıkıştırma (`compact::try_compact_appended_pdf`): uygunsa (≤ 64 MiB, şifresiz) yalnız
///    değişen nesneler artımlı yazılır ve takas öncesi §4.3 + S4 + PDFium render eşdeğerliği
///    doğrulanır; aksi durumda ham PDFium çıktısı dokunulmadan korunur (`AppendedUnminimized`).
///
/// Bunlardan 1–3 tutmazsa imzalı belge hata verir (imzaları korumak için tam yeniden yazıma
/// geçilmez); imzasız belge tam yeniden yazılır. Sonuç asla sessiz değildir: dönen `WriteMode`
/// ve log hangi yolun seçildiğini söyler. PDFium ile yeniden açma ve recipe'ye özgü denetim
/// `atomic_write_pdf`'in doğrulama adımıdır.
#[allow(dead_code)]
pub(crate) fn save_mutation(
    document: &RawDocument<'_>,
    source: &Path,
    temp: &Path,
) -> Result<WriteMode, DocumentIoFailure> {
    save_mutation_for_pages(document, source, temp, &[])
}

/// [`save_mutation`]'ın etkilenen 0-tabanlı sayfa indeksleri ipucu alan sürümü. K5-B render
/// doğrulaması öncelikle bu sayfalarda çalıştırılır; liste boşsa değişen nesnelerden türetilir.
pub(crate) fn save_mutation_for_pages(
    document: &RawDocument<'_>,
    source: &Path,
    temp: &Path,
    affected_pages: &[u32],
) -> Result<WriteMode, DocumentIoFailure> {
    save_mutation_for_pages_with_credential(document, source, temp, affected_pages, None)
}

/// [`save_mutation_for_pages`]'ın şifreli belge parolası alan sürümü: çıktı üzerinde (tam
/// yeniden yazım geri dönüş yolu dahil) şifreleme revizyonunun korunduğunu doğrular.
pub(crate) fn save_mutation_for_pages_with_credential(
    document: &RawDocument<'_>,
    source: &Path,
    temp: &Path,
    affected_pages: &[u32],
    password: Option<&str>,
) -> Result<WriteMode, DocumentIoFailure> {
    save_mutation_with_config(
        document,
        source,
        temp,
        affected_pages,
        password,
        compact::CompactConfig::default(),
    )
}

/// Entegrasyon testleri için özel hata türü sızdırmayan [`save_mutation_for_pages`] sarmalayıcısı.
#[doc(hidden)]
pub fn save_mutation_for_pages_checked(
    document: &RawDocument<'_>,
    source: &Path,
    temp: &Path,
    affected_pages: &[u32],
) -> Result<WriteMode, String> {
    save_mutation_for_pages(document, source, temp, affected_pages)
        .map_err(|failure| failure.detail)
}

fn verify_saved_encryption_preserved(
    bindings: &dyn PdfiumLibraryBindings,
    temp: &Path,
    password: Option<&str>,
    source_revision: i32,
) -> Result<(), DocumentIoFailure> {
    if source_revision == crate::pdf_permissions::UNPROTECTED_SECURITY_REVISION {
        return Ok(());
    }
    if let Some(password) = password {
        return crate::pdf_permissions::verify_encryption_preserved(
            bindings,
            temp,
            Some(password),
            source_revision,
        )
        .map_err(DocumentIoFailure::invariant);
    }
    // Parola verilmemişse (yalnız sahip parolalı ya da eski çağrıcı): parolasız açmayı dene.
    // Açılırsa revizyon hâlâ `source_revision` olmalı (asla -1 değil); FPDF_ERR_PASSWORD (4)
    // dönerse şifreleme hâlâ zorunludur (kesin revizyon `atomic_write_pdf_with_credential` /
    // `ValidateMutationOutput` tarafından parolayla doğrulanır).
    let Some(path_str) = temp.to_str() else {
        return Err(DocumentIoFailure::invariant("Temp PDF yolu UTF-8 değil"));
    };
    if let Some(reopened) = RawDocument::open(bindings, path_str, None) {
        let actual_revision = bindings.FPDF_GetSecurityHandlerRevision(reopened.handle);
        if actual_revision != source_revision {
            return Err(DocumentIoFailure::invariant(format!(
                "Şifreli belge çıktısı şifrelemesini kaybetti veya değiştirdi (beklenen security handler revision: {source_revision}, çıktı: {actual_revision})"
            )));
        }
        return Ok(());
    }
    const FPDF_ERR_PASSWORD: FPDF_DWORD = 4;
    let last_error = bindings.FPDF_GetLastError();
    if last_error == FPDF_ERR_PASSWORD {
        return Ok(());
    }
    Err(DocumentIoFailure::invariant(format!(
        "Şifreli belge çıktısı yeniden doğrulanamadı (PDFium hata kodu {last_error})"
    )))
}

fn save_mutation_with_config(
    document: &RawDocument<'_>,
    source: &Path,
    temp: &Path,
    affected_pages: &[u32],
    password: Option<&str>,
    compact_config: compact::CompactConfig,
) -> Result<WriteMode, DocumentIoFailure> {
    let bindings = document.bindings;
    let signed = bindings.FPDF_GetSignatureCount(document.handle) > 0;
    let source_revision = bindings.FPDF_GetSecurityHandlerRevision(document.handle);
    let fall_back = |failure: DocumentIoFailure| -> Result<WriteMode, DocumentIoFailure> {
        if signed {
            return Err(DocumentIoFailure::new(
                failure.stage,
                format!(
                    "İmzalı belge artımlı (incremental) kaydedilemedi; imzaları korumak için tam yeniden yazıma geçilmedi: {}",
                    failure.detail
                ),
            ));
        }
        tracing::warn!(
            code = "INCREMENTAL_WRITE_FALLBACK",
            reason = %failure.detail,
            "Artımlı kayıt kullanılamadı; imzasız belge tam yeniden yazılıyor"
        );
        save_copy(bindings, document.handle, temp, FPDF_FULL_REWRITE)?;
        verify_saved_encryption_preserved(bindings, temp, password, source_revision)?;
        Ok(WriteMode::Rewritten)
    };

    let (input, inconsistency) = {
        let original = std::fs::read(source)
            .map_err(|error| DocumentIoFailure::write(format!("Kaynak PDF okunamadı: {error}")))?;
        (
            InputFingerprint::of(&original),
            find_xref_inconsistency(&original),
        )
    };
    if let Some(reason) = inconsistency {
        return fall_back(DocumentIoFailure::preflight(format!(
            "Belgenin xref zinciri onarım gerektiriyor: {reason}"
        )));
    }
    if let Err(failure) = save_copy(bindings, document.handle, temp, FPDF_INCREMENTAL) {
        return fall_back(failure);
    }
    let mut appended = match read_appended_section(temp, &input)
        .map_err(|error| DocumentIoFailure::write(format!("Temp PDF okunamadı: {error}")))?
    {
        Ok(appended) => appended,
        Err(failure) => return fall_back(failure),
    };
    if repair_appended_xref_stream(&mut appended, input.len) {
        replace_appended_section(temp, input.len, &appended)
            .map_err(|error| DocumentIoFailure::write(format!("Temp PDF yazılamadı: {error}")))?;
    }
    if let Err(failure) = validate_appended_section(&input, &appended) {
        return fall_back(failure);
    }
    let appended_len = appended.len();
    drop(appended);

    let mode = compact::try_compact_appended_pdf_with_config(
        document,
        temp,
        &input,
        appended_len,
        affected_pages,
        compact_config,
    );
    verify_saved_encryption_preserved(bindings, temp, password, source_revision)?;
    Ok(mode)
}

/// Artımlı çıktıyı girdiyle karşılaştırmak için girdiden gereken her şey; girdinin kendisi
/// bellekte tutulmaz.
pub(crate) struct InputFingerprint {
    pub(crate) len: usize,
    digest: String,
    /// Son `startxref` değeri; girdide yoksa `None` (çıktı o zaman zincire bağlanamaz).
    startxref: Option<usize>,
}

impl InputFingerprint {
    pub(crate) fn of(bytes: &[u8]) -> Self {
        Self {
            len: bytes.len(),
            digest: crate::hex_lower(Sha256::digest(bytes)),
            startxref: last_startxref(bytes).map(|(_, offset)| offset),
        }
    }
}

/// `path`'teki çıktının girdiden sonra eklenen bölümü. Öneki diskten akışla SHA-256'lanır;
/// çıktı girdiden uzun değilse ya da girdinin baytlarıyla başlamıyorsa iç `Err` (artımlı
/// değil), okuma hatasıysa dış `Err`.
pub(crate) fn read_appended_section(
    path: &Path,
    input: &InputFingerprint,
) -> std::io::Result<Result<Vec<u8>, DocumentIoFailure>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let output_len = file.metadata()?.len();
    if output_len <= input.len as u64 {
        return Ok(Err(DocumentIoFailure::invariant(format!(
            "Artımlı çıktı ({output_len} bayt) girdiden ({} bayt) uzun değil",
            input.len
        ))));
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 128 * 1024];
    let mut remaining = input.len;
    while remaining > 0 {
        let chunk = remaining.min(buffer.len());
        file.read_exact(&mut buffer[..chunk])?;
        hasher.update(&buffer[..chunk]);
        remaining -= chunk;
    }
    if crate::hex_lower(hasher.finalize()) != input.digest {
        return Ok(Err(DocumentIoFailure::invariant(
            "Artımlı çıktı girdinin baytlarıyla başlamıyor",
        )));
    }
    let mut appended = Vec::with_capacity((output_len - input.len as u64) as usize);
    file.read_to_end(&mut appended)?;
    Ok(Ok(appended))
}

/// `path`'i ilk `input_len` baytına kısaltıp `appended`'ı ekler ve diske indirir.
fn replace_appended_section(path: &Path, input_len: usize, appended: &[u8]) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom};
    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.set_len(input_len as u64)?;
    file.seek(SeekFrom::End(0))?;
    file.write_all(appended)?;
    file.sync_all()
}

/// PDFium (7961; `main`'de de aynı) kaynak dosya cross-reference stream kullanıyorsa artımlı
/// güncellemenin xref stream nesnesini `/Type /XRef` olmadan ve `endobj` olmadan yazar
/// (`CPDF_Creator::WriteDoc_Stage4`: trailer'dan `Type`'ı atlar, `endstream`'den sonra
/// `startxref`'e geçer). PDFium bunu okur ama CoreGraphics (Preview, PDFKit) reddeder.
///
/// Onarım yalnız PDFium'un yazdığı kalıp birebir eşleşirse yapılır: `startxref` güncellemenin
/// içinde `N 0 obj <<` ile başlayan bir nesneyi göstermeli. Eklemeler o nesnenin başlangıcından
/// sonradır; `startxref`, xref girdileri ve stream `/Length` değişmez. Onarım yapıldıysa true.
#[cfg(test)]
pub(crate) fn repair_incremental_xref_stream(output: &mut Vec<u8>, original_len: usize) -> bool {
    if original_len > output.len() {
        return false;
    }
    let mut appended = output.split_off(original_len);
    let repaired = repair_appended_xref_stream(&mut appended, original_len);
    output.append(&mut appended);
    repaired
}

/// [`repair_incremental_xref_stream`]'in yalnız eklenen bölüm üzerinde çalışanı: `output`,
/// dosyanın `base` ofsetinden sonraki baytlarıdır; `startxref` değerleri dosya ofsetidir.
fn repair_appended_xref_stream(output: &mut Vec<u8>, base: usize) -> bool {
    let Some(startxref) = find_last(output, b"startxref") else {
        return false;
    };
    let digits: Vec<u8> = output[startxref + b"startxref".len()..]
        .iter()
        .copied()
        .skip_while(u8::is_ascii_whitespace)
        .take_while(u8::is_ascii_digit)
        .collect();
    let Some(xref_offset) = std::str::from_utf8(&digits)
        .ok()
        .and_then(|text| text.parse::<usize>().ok())
    else {
        return false;
    };
    let Some(xref_offset) = xref_offset.checked_sub(base) else {
        return false;
    };
    if xref_offset >= startxref {
        return false;
    }
    let object = &output[xref_offset..startxref];
    let header_len = object
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if header_len == 0 || !object[header_len..].starts_with(b" 0 obj <<") {
        return false;
    }
    let dict_start = xref_offset + header_len + b" 0 obj <<".len();
    let Some(stream_keyword) = find_first(&output[dict_start..startxref], b">>stream") else {
        return false;
    };
    let dict = &output[dict_start..dict_start + stream_keyword];
    if find_first(dict, b"/W[").is_none() || find_first(dict, b"/Index[").is_none() {
        return false;
    }
    let has_type = find_first(dict, b"/Type").is_some();
    let mut repaired = false;
    let mut insert_endobj = None;
    if let Some(endstream) = find_last(&output[dict_start..startxref], b"endstream") {
        let after = dict_start + endstream + b"endstream".len();
        let rest = &output[after..startxref];
        if find_first(rest, b"endobj").is_none() {
            insert_endobj = Some(after);
        }
    } else {
        return false;
    }
    // Sondan başa ekle ki önceki konumlar geçerli kalsın.
    if let Some(at) = insert_endobj {
        output.splice(at..at, b"\r\nendobj".iter().copied());
        repaired = true;
    }
    if !has_type {
        output.splice(dict_start..dict_start, b"/Type/XRef".iter().copied());
        repaired = true;
    }
    repaired
}

/// Artımlı olduğu iddia edilen çıktının commit'ten önceki denetimi (tasarım §4.3, 1–3):
/// çıktı girdiden uzundur, ilk `input.len()` baytının SHA-256'sı `before_digest`'tir (girdi
/// baytları aynen korunmuş), son `startxref` girdinin ötesindeki yeni bölümü gösterir ve o
/// bölümün `/Prev`'i girdinin son `startxref` değeridir. PDFium ile yeniden açma ve recipe'ye
/// özgü denetim (§4.3, 4) çağıranın işidir.
pub(crate) fn validate_append_only(
    input: &[u8],
    before_digest: &str,
    output: &[u8],
) -> Result<(), DocumentIoFailure> {
    if output.len() <= input.len() {
        return Err(DocumentIoFailure::invariant(format!(
            "Artımlı çıktı ({} bayt) girdiden ({} bayt) uzun değil",
            output.len(),
            input.len()
        )));
    }
    let prefix_digest = crate::hex_lower(Sha256::digest(&output[..input.len()]));
    if prefix_digest != before_digest {
        return Err(DocumentIoFailure::invariant(
            "Artımlı çıktı girdinin baytlarıyla başlamıyor",
        ));
    }
    validate_appended_section(&InputFingerprint::of(input), &output[input.len()..])
}

/// Entegrasyon testleri için özel hata türü sızdırmayan [`validate_append_only`] sarmalayıcısı.
#[doc(hidden)]
pub fn validate_append_only_checked(
    input: &[u8],
    before_digest: &str,
    output: &[u8],
) -> Result<(), String> {
    validate_append_only(input, before_digest, output).map_err(|failure| failure.detail)
}

/// [`validate_append_only`]'nin önek denetiminden sonraki kısmı, yalnız eklenen bölüm üzerinde
/// ([`read_appended_section`] önek denetimini diskten yapar).
pub(crate) fn validate_appended_section(
    input: &InputFingerprint,
    appended: &[u8],
) -> Result<(), DocumentIoFailure> {
    let input_xref = input
        .startxref
        .ok_or_else(|| DocumentIoFailure::invariant("Girdide okunabilir startxref yok"))?;
    let (keyword, output_xref) = last_startxref(appended)
        .ok_or_else(|| DocumentIoFailure::invariant("Artımlı çıktıda okunabilir startxref yok"))?;
    let Some(section_start) = output_xref
        .checked_sub(input.len)
        .filter(|&start| start < keyword)
    else {
        return Err(DocumentIoFailure::invariant(format!(
            "Son startxref ({output_xref}) girdiden sonra eklenen bölümü göstermiyor"
        )));
    };
    let section = &appended[section_start..keyword];
    let prev = section_prev(section)
        .ok_or_else(|| DocumentIoFailure::invariant("Artımlı bölümün trailer'ında /Prev yok"))?;
    if prev != input_xref {
        return Err(DocumentIoFailure::invariant(format!(
            "Artımlı bölümün /Prev değeri ({prev}) girdinin son startxref değeri ({input_xref}) değil"
        )));
    }
    Ok(())
}

/// Belgenin xref zinciri dosyayla tutarlı mı, yani belge onarım gerektirmeden açılabiliyor mu
/// (tasarım §4.4, S4). Tutarlıysa `None`, değilse nedeni. Tutarsız girdi üzerine artımlı kayıt
/// yapılmaz: eklenecek sağlam bir zincir yoktur.
///
/// Denetim: lopdf belgeyi yükleyebilir; son `startxref` bir xref tablosunu (`xref`) ya da bir
/// nesne başlığını gösterir; çözülen her `Normal` xref girdisi kendi `N G obj` başlığını
/// gösterir. Şifreli belgeler parola gerektirmeden denetlenir.
/// lopdf nesneleri yine ayrıştırır ama her birini hemen bırakır; bellekte yalnız xref tablosu
/// kalır.
pub fn find_xref_inconsistency(bytes: &[u8]) -> Option<String> {
    // Only the xref data is needed; dropping every object while loading keeps the check from
    // holding a parsed copy of the whole document. Encrypted files ignore the filter in lopdf.
    let options = lopdf::LoadOptions::with_filter(|_, _| None);
    let document = match lopdf::Document::load_mem_with_options(bytes, options) {
        Ok(document) => document,
        Err(error) => return Some(format!("lopdf xref zincirini okuyamadı: {error}")),
    };
    let Some((_, xref)) = last_startxref(bytes) else {
        return Some("Okunabilir startxref yok".to_string());
    };
    match bytes.get(xref..) {
        Some(rest) if rest.starts_with(b"xref") || rest.first().is_some_and(u8::is_ascii_digit) => {
        }
        _ => return Some(format!("startxref ({xref}) bir xref bölümünü göstermiyor")),
    }
    // Lenient loading silently corrects a startxref, /Prev or /XRefStm that misses its
    // section, or rebuilds the table by scanning; lopdf 0.46 reports either in
    // `xref_recovery`. A corrected start differing from the declared one is also a repair.
    if let Some(recovery) = document.xref_recovery {
        return Some(format!(
            "lopdf xref zincirini onararak okudu ({recovery:?})"
        ));
    }
    if document.xref_start != xref {
        return Some(format!(
            "startxref ({xref}) lopdf tarafından {} olarak düzeltildi",
            document.xref_start
        ));
    }
    for (&number, entry) in &document.reference_table.entries {
        if let lopdf::xref::XrefEntry::Normal { offset, generation } = *entry {
            if !object_header_at(bytes, offset as usize, number, u32::from(generation)) {
                return Some(format!(
                    "Nesne {number} {generation} için xref offset'i ({offset}) nesne başlığını göstermiyor"
                ));
            }
        }
    }
    None
}

/// Son `startxref` anahtar kelimesinin konumu ve gösterdiği offset.
fn last_startxref(bytes: &[u8]) -> Option<(usize, usize)> {
    let keyword = find_last(bytes, b"startxref")?;
    let offset = leading_uint(skip_whitespace(&bytes[keyword + b"startxref".len()..]))?.0;
    Some((keyword, usize::try_from(offset).ok()?))
}

/// Bir xref bölümünün (tablo + `trailer` ya da xref stream nesnesi) trailer sözlüğündeki `/Prev`.
fn section_prev(section: &[u8]) -> Option<usize> {
    let dict = if section.starts_with(b"xref") {
        &section[find_last(section, b"trailer")?..]
    } else {
        &section[..find_first(section, b"stream").unwrap_or(section.len())]
    };
    let mut from = 0;
    while let Some(at) = find_first(&dict[from..], b"/Prev") {
        let after = &dict[from + at + b"/Prev".len()..];
        // `/PrevX` gibi daha uzun bir ad değil, tam `/Prev` anahtarı olmalı.
        if after
            .first()
            .is_some_and(|byte| is_pdf_whitespace(*byte) || byte.is_ascii_digit())
        {
            return usize::try_from(leading_uint(skip_whitespace(after))?.0).ok();
        }
        from += at + 1;
    }
    None
}

/// `offset`'te `number generation obj` başlığı var mı (aralarda PDF boşluğu).
fn object_header_at(bytes: &[u8], offset: usize, number: u32, generation: u32) -> bool {
    let Some(rest) = bytes.get(offset..) else {
        return false;
    };
    let Some((found_number, rest)) = leading_uint(rest) else {
        return false;
    };
    let after_number = skip_whitespace(rest);
    if found_number != u64::from(number) || after_number.len() == rest.len() {
        return false;
    }
    let Some((found_generation, rest)) = leading_uint(after_number) else {
        return false;
    };
    let after_generation = skip_whitespace(rest);
    found_generation == u64::from(generation)
        && after_generation.len() < rest.len()
        && after_generation.starts_with(b"obj")
}

fn leading_uint(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let digits = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits == 0 || digits > 19 {
        return None;
    }
    let value = std::str::from_utf8(&bytes[..digits]).ok()?.parse().ok()?;
    Some((value, &bytes[digits..]))
}

fn skip_whitespace(bytes: &[u8]) -> &[u8] {
    let skipped = bytes
        .iter()
        .take_while(|byte| is_pdf_whitespace(**byte))
        .count();
    &bytes[skipped..]
}

/// ISO 32000-1 Tablo 1: NUL, TAB, LF, FF, CR, SP.
fn is_pdf_whitespace(byte: u8) -> bool {
    matches!(byte, b'\0' | b'\t' | b'\n' | b'\x0C' | b'\r' | b' ')
}

fn find_first(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn find_last(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

/// `FPDF_SaveAsCopy` için dosyaya yazan `FPDF_FILEWRITE`. `base` ilk alan olmalıdır:
/// PDFium callback'e bu alanın adresini geri verir.
#[repr(C)]
struct FileWriter {
    base: FPDF_FILEWRITE,
    file: std::fs::File,
    failed: bool,
}

unsafe extern "C" fn write_block(
    this: *mut FPDF_FILEWRITE,
    data: *const c_void,
    size: c_ulong,
) -> c_int {
    if this.is_null() {
        return 0;
    }
    // SAFETY: `this` is non-null and points at the `base` field of the live, pinned
    // `FileWriter` passed to `FPDF_SaveAsCopy` below (`#[repr(C)]`, `base` first).
    let writer = unsafe { &mut *this.cast::<FileWriter>() };
    if size == 0 {
        return 1;
    }
    if data.is_null() {
        writer.failed = true;
        return 0;
    }
    let Ok(len) = usize::try_from(size) else {
        writer.failed = true;
        return 0;
    };
    // SAFETY: `data` is non-null and `len > 0`; PDFium passes a readable buffer of `len`
    // bytes valid for the duration of this call.
    let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) };
    if writer.file.write_all(bytes).is_err() {
        writer.failed = true;
        return 0;
    }
    1
}

pub(crate) fn save_copy(
    bindings: &dyn PdfiumLibraryBindings,
    document: FPDF_DOCUMENT,
    temp: &Path,
    flags: FPDF_DWORD,
) -> Result<(), DocumentIoFailure> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .create(true)
        .open(temp)
        .map_err(|error| DocumentIoFailure::write(format!("Temp PDF açılamadı: {error}")))?;
    let mut writer = Box::new(FileWriter {
        base: FPDF_FILEWRITE {
            version: 1,
            WriteBlock: Some(write_block),
        },
        file,
        failed: false,
    });
    let saved = bindings.FPDF_SaveAsCopy(document, &mut writer.base, flags);
    if !bindings.is_true(saved) || writer.failed {
        return Err(DocumentIoFailure::write("Temp PDF kaydedilemedi"));
    }
    writer.file.sync_all().map_err(|error| {
        DocumentIoFailure::write(format!("Temp PDF senkronize edilemedi: {error}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_io::DocumentIoStage;
    use std::path::PathBuf;

    fn fixture(relative: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(relative)
    }

    fn digest(bytes: &[u8]) -> String {
        crate::hex_lower(Sha256::digest(bytes))
    }

    fn last_xref_object(bytes: &[u8]) -> (usize, Vec<u8>) {
        let startxref = find_last(bytes, b"startxref").unwrap();
        let digits: String = String::from_utf8_lossy(&bytes[startxref + 9..])
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let offset: usize = digits.parse().unwrap();
        (offset, bytes[offset..startxref].to_vec())
    }

    /// `input`'un ilk sayfasını PDFium ile 90° döndürüp `save_mutation_with_config` ile kaydeder;
    /// sonucu ve (başarılıysa) temp çıktısını döner.
    fn rotate_and_save_with_config(
        input: &[u8],
        password: Option<&str>,
        config: compact::CompactConfig,
    ) -> (Result<WriteMode, DocumentIoFailure>, Vec<u8>, Vec<String>) {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.pdf");
        let temp = directory.path().join("temp.pdf");
        std::fs::write(&source, input).unwrap();
        let result = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let bindings = pdfium.bindings();
            let document = RawDocument::open(bindings, source.to_str().unwrap(), password)
                .ok_or("PDFium belgeyi açamadı")?;
            let page = bindings.FPDF_LoadPage(document.handle, 0);
            bindings.FPDFPage_SetRotation(page, 1);
            bindings.FPDF_ClosePage(page);
            Ok(save_mutation_with_config(
                &document,
                &source,
                &temp,
                &[0],
                password,
                config,
            ))
        })
        .unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), input, "kaynak değişmemeli");
        let leftovers: Vec<String> = std::fs::read_dir(directory.path())
            .unwrap()
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().to_string_lossy().into_owned();
                (name != "source.pdf" && name != "temp.pdf").then_some(name)
            })
            .collect();
        (result, std::fs::read(&temp).unwrap_or_default(), leftovers)
    }

    fn rotate_and_save(
        input: &[u8],
        password: Option<&str>,
    ) -> (Result<WriteMode, DocumentIoFailure>, Vec<u8>) {
        let (result, output, leftovers) =
            rotate_and_save_with_config(input, password, compact::CompactConfig::default());
        assert!(
            leftovers.is_empty(),
            "kardeş geçici dosya artığı kalmamalı: {leftovers:?}"
        );
        (result, output)
    }

    /// Fixture'ı döndürüp kaydeder; şifresiz belgeler K5-B (`Appended`), şifreli belgeler
    /// `AppendedUnminimized` dönmeli.
    fn rotate_first_page(relative: &str, password: Option<&str>) -> (Vec<u8>, Vec<u8>) {
        let input = std::fs::read(fixture(relative)).unwrap();
        let (result, output) = rotate_and_save(&input, password);
        let mode = result.unwrap_or_else(|failure| panic!("{relative}: {}", failure.detail));
        let expected = if password.is_some() {
            WriteMode::AppendedUnminimized
        } else {
            WriteMode::Appended
        };
        assert_eq!(mode, expected, "{relative}");
        (input, output)
    }

    fn shifted_startxref(relative: &str) -> Vec<u8> {
        let bytes = std::fs::read(fixture(relative)).unwrap();
        let (keyword, xref) = last_startxref(&bytes).unwrap();
        let mut shifted = bytes[..keyword].to_vec();
        shifted.extend_from_slice(format!("startxref\n{}\n%%EOF\n", xref + 7).as_bytes());
        shifted
    }

    #[test]
    fn inconsistent_unsigned_input_falls_back_to_a_full_rewrite() {
        let input = shifted_startxref("pdf/three-distinct-pages.pdf");
        assert!(find_xref_inconsistency(&input).is_some());
        let (result, output) = rotate_and_save(&input, None);
        assert_eq!(result.unwrap(), WriteMode::Rewritten);
        assert!(!output.starts_with(&input));
        assert_eq!(find_xref_inconsistency(&output), None);
    }

    #[test]
    fn inconsistent_signed_input_is_refused_instead_of_rewritten() {
        let input = shifted_startxref("sanitization/signature.pdf");
        assert!(find_xref_inconsistency(&input).is_some());
        let (result, _) = rotate_and_save(&input, None);
        let failure = result.unwrap_err();
        assert_eq!(failure.stage, DocumentIoStage::Preflight);
        assert!(
            failure.detail.contains("imzaları korumak"),
            "{}",
            failure.detail
        );
        assert!(
            failure.detail.contains("xref zinciri"),
            "{}",
            failure.detail
        );
    }

    #[test]
    fn repairs_pdfium_incremental_xref_streams_without_moving_offsets() {
        let original = b"%PDF-1.7\n1 0 obj <<>> endobj\nstartxref\n9\n%%EOF\n".to_vec();
        let object_at = original.len();
        let mut output = original.clone();
        output.extend_from_slice(
            b"12 0 obj <</Root 1 0 R /Size 13/Prev 9/W[0 4 1]/Index[1 1]/Length 5>>stream\r\nABCDE\r\nendstream",
        );
        output.extend_from_slice(format!("\r\nstartxref\r\n{object_at}\r\n%%EOF\r\n").as_bytes());

        assert!(repair_incremental_xref_stream(&mut output, original.len()));
        assert!(output.starts_with(&original));
        let (offset, object) = last_xref_object(&output);
        assert_eq!(
            offset, object_at,
            "startxref must still point at the object"
        );
        let text = String::from_utf8_lossy(&object);
        assert!(
            text.starts_with("12 0 obj <</Type/XRef/Root 1 0 R"),
            "{text}"
        );
        assert!(
            text.contains(">>stream\r\nABCDE\r\nendstream\r\nendobj"),
            "{text}"
        );
        // Idempotent, and a classic trailer is left alone.
        assert!(!repair_incremental_xref_stream(&mut output, original.len()));
        let mut classic = original.clone();
        classic.extend_from_slice(format!("xref\n0 1\n0000000000 65535 f \ntrailer\n<</Size 1>>\nstartxref\n{object_at}\n%%EOF\n").as_bytes());
        let before = classic.clone();
        assert!(!repair_incremental_xref_stream(
            &mut classic,
            original.len()
        ));
        assert_eq!(classic, before);
    }

    #[test]
    fn pdfium_incremental_saves_pass_the_append_only_check() {
        for (relative, password) in [
            ("pdf/three-distinct-pages.pdf", None),
            ("sanitization/incremental-revision.pdf", None),
            ("sanitization/object-xref-stream.pdf", None),
            ("sanitization/incremental-xref-stream-chain.pdf", None),
            ("sanitization/hybrid-xref.pdf", None),
            ("sanitization/signature.pdf", None),
            ("pdf/encrypted.pdf", Some("fixture-password")),
        ] {
            let (input, output) = rotate_first_page(relative, password);
            validate_append_only(&input, &digest(&input), &output)
                .unwrap_or_else(|failure| panic!("{relative}: {}", failure.detail));
            assert_eq!(find_xref_inconsistency(&output), None, "{relative}");
        }
    }

    #[test]
    fn xref_stream_saves_are_repaired_into_well_formed_objects() {
        let (input, output) = rotate_first_page("sanitization/object-xref-stream.pdf", None);
        let (offset, object) = last_xref_object(&output);
        assert!(offset >= input.len());
        let text = String::from_utf8_lossy(&object);
        assert!(
            text.contains("/Type/XRef") || text.contains("/Type /XRef"),
            "{text}"
        );
        assert!(text.trim_end().ends_with("endobj"), "{text}");
    }

    #[test]
    fn k5b_oversized_threshold_falls_back_cleanly_without_failing() {
        let input = std::fs::read(fixture("pdf/three-distinct-pages.pdf")).unwrap();
        let (result, output, leftovers) = rotate_and_save_with_config(
            &input,
            None,
            compact::CompactConfig {
                max_input_bytes: 16,
                max_appended_bytes: compact::MAX_K5B_APPENDED_BYTES,
                fault_injection: None,
            },
        );
        assert_eq!(result.unwrap(), WriteMode::AppendedUnminimized);
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
        validate_append_only(&input, &digest(&input), &output).unwrap();
        assert_eq!(find_xref_inconsistency(&output), None);
    }

    #[test]
    fn k5b_verification_and_render_mismatch_fall_back_with_zero_leftovers() {
        let input = std::fs::read(fixture("pdf/three-distinct-pages.pdf")).unwrap();
        let (baseline_res, baseline_raw, _) = rotate_and_save_with_config(
            &input,
            None,
            compact::CompactConfig {
                max_input_bytes: 0,
                max_appended_bytes: compact::MAX_K5B_APPENDED_BYTES,
                fault_injection: None,
            },
        );
        assert_eq!(baseline_res.unwrap(), WriteMode::AppendedUnminimized);

        for fault in [
            compact::CompactFault::CorruptCompactedBeforeVerify,
            compact::CompactFault::ForceRenderMismatch,
        ] {
            let (result, output, leftovers) = rotate_and_save_with_config(
                &input,
                None,
                compact::CompactConfig {
                    fault_injection: Some(fault),
                    ..Default::default()
                },
            );
            assert_eq!(result.unwrap(), WriteMode::AppendedUnminimized, "{fault:?}");
            assert!(
                leftovers.is_empty(),
                "fault={fault:?} left temp files: {leftovers:?}"
            );
            assert_eq!(
                output.len(),
                baseline_raw.len(),
                "fault={fault:?} must keep raw PDFium output intact"
            );
            validate_append_only(&input, &digest(&input), &output).unwrap();
            assert_eq!(find_xref_inconsistency(&output), None);
        }
    }

    #[test]
    fn k5b_bypasses_owner_only_encrypted_pdf_and_preserves_encryption() {
        let input = crate::lopdf_compat::owner_only_encrypted_pdf(2);
        let (result, output) = rotate_and_save(&input, None);
        assert_eq!(result.unwrap(), WriteMode::AppendedUnminimized);
        validate_append_only(&input, &digest(&input), &output).unwrap();
        assert_eq!(find_xref_inconsistency(&output), None);

        let loaded = lopdf::Document::load_mem(&output).unwrap();
        assert!(crate::lopdf_compat::was_encrypted(&loaded));

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let bindings = pdfium.bindings();
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("owner.pdf");
            std::fs::write(&path, &output).unwrap();
            let doc = RawDocument::open(bindings, path.to_str().unwrap(), None)
                .ok_or("owner-only encrypted output did not reopen")?;
            assert_ne!(
                bindings.FPDF_GetSecurityHandlerRevision(doc.handle),
                -1,
                "output must remain encrypted"
            );
            let page = RawPage::load(&doc, 0).map_err(|e| e.detail)?;
            assert_eq!(bindings.FPDFPage_GetRotation(page.handle), 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn k5b_compacts_xref_stream_with_flate_predictor_without_leaking_decode_parms() {
        use lopdf::{dictionary, Document, Object, Stream};
        use miniz_oxide::deflate::compress_to_vec_zlib;

        // Build a PDF 1.5 with an image stream (so PDFium bloats the tail) and a Flate+PNG-Up
        // predictor XRef stream carrying `/DecodeParms << /Predictor 12 /Columns 5 >>`.
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let img_data = vec![0xABu8; 64 * 1024];
        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 128,
                "Height" => 128,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            img_data,
        ));
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"q 100 0 0 100 50 50 cm /Im0 Do Q".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });

        // Serialize objects manually into a clean PDF 1.5 with a PNG-Up predictor XRef stream.
        let mut bytes = b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets: std::collections::BTreeMap<u32, usize> = Default::default();
        for (&(obj_num, gen_num), obj) in &doc.objects {
            offsets.insert(obj_num, bytes.len());
            bytes.extend_from_slice(format!("{obj_num} {gen_num} obj\n").as_bytes());
            match obj {
                Object::Stream(stream) => {
                    let mut d = stream.dict.clone();
                    d.set("Length", stream.content.len() as i64);
                    let mut tmp = Vec::new();
                    // Minimal dictionary writer via lopdf Save
                    let mut single = Document::new();
                    single.objects.insert((1, 0), Object::Dictionary(d));
                    single.save_to(&mut tmp).unwrap();
                    let start = find_first(&tmp, b"<<").unwrap();
                    let end = find_first(&tmp[start..], b"endobj").unwrap() + start;
                    bytes.extend_from_slice(tmp[start..end].trim_ascii_end());
                    bytes.extend_from_slice(b"\nstream\n");
                    bytes.extend_from_slice(&stream.content);
                    bytes.extend_from_slice(b"\nendstream\nendobj\n");
                }
                _ => {
                    let mut tmp = Vec::new();
                    let mut single = Document::new();
                    single.objects.insert((1, 0), obj.clone());
                    single.save_to(&mut tmp).unwrap();
                    let start = find_first(&tmp, b"1 0 obj").unwrap() + b"1 0 obj".len();
                    let end = find_first(&tmp[start..], b"endobj").unwrap() + start;
                    bytes.extend_from_slice(tmp[start..end].trim_ascii());
                    bytes.extend_from_slice(b"\nendobj\n");
                }
            }
        }
        let xref_obj_num = doc.max_id + 1;
        let xref_offset = bytes.len();
        offsets.insert(xref_obj_num, xref_offset);
        let size = xref_obj_num + 1;

        // Build W = [1, 3, 1] -> 5 bytes/row, PNG Predictor 12 (Up = filter byte 2 + delta from prev row).
        let mut raw_rows = Vec::with_capacity(size as usize * 5);
        for num in 0..size {
            if num == 0 {
                raw_rows.extend_from_slice(&[0u8, 0, 0, 0, 0xFF]);
            } else if let Some(&off) = offsets.get(&num) {
                raw_rows.push(1);
                raw_rows.push(((off >> 16) & 0xFF) as u8);
                raw_rows.push(((off >> 8) & 0xFF) as u8);
                raw_rows.push((off & 0xFF) as u8);
                raw_rows.push(0);
            } else {
                raw_rows.extend_from_slice(&[0u8, 0, 0, 0, 0]);
            }
        }
        let mut predicted = Vec::with_capacity(size as usize * 6);
        let mut prev_row = [0u8; 5];
        for row in raw_rows.chunks_exact(5) {
            predicted.push(2); // PNG Up filter
            for i in 0..5 {
                predicted.push(row[i].wrapping_sub(prev_row[i]));
            }
            prev_row.copy_from_slice(row);
        }
        let compressed = compress_to_vec_zlib(&predicted, 6);
        bytes.extend_from_slice(
            format!(
                "{xref_obj_num} 0 obj\n<</Type /XRef /Size {size} /Root {} 0 R /W [1 3 1] /Filter /FlateDecode /DecodeParms <</Predictor 12 /Columns 5>> /Length {}>>\nstream\n",
                catalog_id.0,
                compressed.len()
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(&compressed);
        bytes.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF\n").as_bytes(),
        );

        assert_eq!(
            find_xref_inconsistency(&bytes),
            None,
            "fixture must be valid"
        );
        assert!(
            find_first(&bytes[xref_offset..], b"/DecodeParms").is_some(),
            "fixture XRef stream must carry /DecodeParms"
        );

        let (result, output) = rotate_and_save(&bytes, None);
        assert_eq!(result.unwrap(), WriteMode::Appended);
        validate_append_only(&bytes, &digest(&bytes), &output).unwrap();
        assert_eq!(find_xref_inconsistency(&output), None);

        let (offset, xref_obj) = last_xref_object(&output);
        assert!(offset >= bytes.len());
        let text = String::from_utf8_lossy(&xref_obj);
        assert!(
            !text.contains("/DecodeParms"),
            "compacted XRef stream must not leak stale /DecodeParms: {text}"
        );
        assert!(
            output.len() - bytes.len() < 4096,
            "64 KB image should not be re-emitted; tail was {} bytes",
            output.len() - bytes.len()
        );
        Document::load_mem_with_options(
            &output,
            lopdf::LoadOptions {
                strict: true,
                ..Default::default()
            },
        )
        .expect("compacted output must pass strict lopdf load");
    }

    #[test]
    fn k5b_rejects_compacted_output_when_not_smaller_than_raw() {
        let input = std::fs::read(fixture("pdf/minimal.pdf")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let raw_temp = dir.path().join("raw.pdf");
        let comp_temp = dir.path().join("comp.pdf");
        std::fs::write(&raw_temp, &input).unwrap();
        std::fs::write(&comp_temp, &input).unwrap();
        let fp = InputFingerprint::of(&input);

        let err = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            Ok(compact::verify_compacted_output_for_test(
                pdfium.bindings(),
                &raw_temp,
                &comp_temp,
                &fp,
                input.len(),
            ))
        })
        .unwrap()
        .unwrap_err();
        assert!(err.contains("küçük değil"), "{err}");
    }

    fn invariant_detail(input: &[u8], output: &[u8]) -> String {
        let failure = validate_append_only(input, &digest(input), output).unwrap_err();
        assert_eq!(failure.stage, DocumentIoStage::ValidateInvariant);
        failure.detail
    }

    #[test]
    fn append_only_check_rejects_each_broken_invariant() {
        let (input, output) = rotate_first_page("pdf/three-distinct-pages.pdf", None);

        // 1. Çıktı girdiden uzun değil.
        assert!(invariant_detail(&input, &input).contains("uzun değil"));

        // 2. Girdinin bir baytı değişmiş.
        let mut changed = output.clone();
        changed[20] ^= 0x01;
        assert!(invariant_detail(&input, &changed).contains("baytlarıyla başlamıyor"));
        // Yanlış beklenen digest de aynı sonucu verir.
        let failure = validate_append_only(&input, &digest(b"other"), &output).unwrap_err();
        assert!(failure.detail.contains("baytlarıyla başlamıyor"));

        // 3a. Sona eklenen bölüm yeni bir startxref içermiyor.
        let mut no_section = input.clone();
        no_section.extend_from_slice(b"\n% only a comment\n");
        assert!(invariant_detail(&input, &no_section).contains("startxref"));

        // 3b. /Prev girdinin son startxref değeri değil.
        let (_, input_xref) = last_startxref(&input).unwrap();
        let prev = format!("/Prev {input_xref}");
        let at = find_last(&output, prev.as_bytes()).expect("PDFium /Prev yazmalı");
        let mut wrong_prev = output.clone();
        let digit = at + "/Prev ".len();
        wrong_prev[digit] = if wrong_prev[digit] == b'1' {
            b'2'
        } else {
            b'1'
        };
        assert!(invariant_detail(&input, &wrong_prev).contains("/Prev"));

        // 3c. /Prev hiç yok.
        let mut no_prev = output.clone();
        no_prev[at + 1..at + 5].copy_from_slice(b"Xrev");
        assert!(invariant_detail(&input, &no_prev).contains("/Prev yok"));
    }

    #[test]
    fn section_prev_reads_tables_and_streams_and_ignores_longer_names() {
        assert_eq!(
            section_prev(b"xref\n0 1\n0000000000 65535 f \ntrailer\n<</Size 1/Prev 186>>\n"),
            Some(186)
        );
        assert_eq!(
            section_prev(b"7 0 obj\n<</Type/XRef/Prev\n42/W[1 2 1]>>stream\n/Prev 9\nendstream"),
            Some(42)
        );
        assert_eq!(
            section_prev(b"xref\n0 1\ntrailer\n<</PrevX 5/Prev 7>>"),
            Some(7)
        );
        assert_eq!(section_prev(b"xref\n0 1\ntrailer\n<</Size 1>>"), None);
    }

    #[test]
    fn consistent_fixtures_have_no_xref_inconsistency() {
        for relative in [
            "pdf/minimal.pdf",
            "pdf/three-distinct-pages.pdf",
            "pdf/encrypted.pdf",
            "sanitization/incremental-revision.pdf",
            "sanitization/object-xref-stream.pdf",
            "sanitization/incremental-xref-stream-chain.pdf",
            "sanitization/hybrid-xref.pdf",
            "sanitization/signature.pdf",
            "redaction/object-stream.pdf",
        ] {
            let bytes = std::fs::read(fixture(relative)).unwrap();
            assert_eq!(find_xref_inconsistency(&bytes), None, "{relative}");
        }
    }

    #[test]
    fn files_that_need_xref_repair_are_reported() {
        let base = std::fs::read(fixture("pdf/three-distinct-pages.pdf")).unwrap();
        let (keyword, xref) = last_startxref(&base).unwrap();

        let mut shifted = base[..keyword].to_vec();
        shifted.extend_from_slice(format!("startxref\n{}\n%%EOF\n", xref + 7).as_bytes());

        let mut wrong_entry = base.clone();
        let entry = find_first(&wrong_entry[xref..], b" 00000 n").unwrap() + xref - 10;
        wrong_entry[entry..entry + 10].copy_from_slice(b"0000000003");

        let mut leading_garbage = b"XYZ".to_vec();
        leading_garbage.extend_from_slice(&base);

        // lopdf 0.46 corrects a /Prev that misses the previous section by a few bytes and
        // reports it only through `xref_recovery`; every object offset still checks out.
        let revised = std::fs::read(fixture("sanitization/incremental-revision.pdf")).unwrap();
        let (_, last_xref) = last_startxref(&revised).unwrap();
        let prev = section_prev(&revised[last_xref..]).unwrap();
        let prev_key = last_xref + find_last(&revised[last_xref..], b"/Prev").unwrap();
        let prev_end = prev_key
            + find_first(&revised[prev_key..], prev.to_string().as_bytes()).unwrap()
            + prev.to_string().len();
        let mut prev_shifted = revised[..prev_key].to_vec();
        prev_shifted.extend_from_slice(format!("/Prev {}", prev + 3).as_bytes());
        prev_shifted.extend_from_slice(&revised[prev_end..]);

        for (name, bytes) in [
            (
                "malformed",
                std::fs::read(fixture("pdf/malformed.pdf")).unwrap(),
            ),
            ("startxref-shifted", shifted),
            ("entry-offset-wrong", wrong_entry),
            ("leading-garbage", leading_garbage),
            ("truncated-tail", base[..keyword].to_vec()),
            ("prev-shifted", prev_shifted),
        ] {
            assert!(find_xref_inconsistency(&bytes).is_some(), "{name}");
        }
    }

    #[test]
    fn object_headers_accept_pdf_whitespace_only_between_tokens() {
        let bytes = b"xx1 0 obj<<>>12  3\r\nobj 4 0obj";
        assert!(object_header_at(bytes, 2, 1, 0));
        assert!(object_header_at(bytes, 13, 12, 3));
        assert!(!object_header_at(bytes, 13, 12, 0));
        assert!(!object_header_at(bytes, 2, 2, 0));
        // `obj` tokenine boşluk olmadan bitişik numara geçerli bir başlık değil.
        assert!(!object_header_at(bytes, 24, 4, 0));
        assert!(!object_header_at(bytes, 999, 1, 0));
    }

    #[test]
    fn write_modes_serialize_to_the_design_names() {
        assert_eq!(
            serde_json::to_string(&[
                WriteMode::Appended,
                WriteMode::AppendedUnminimized,
                WriteMode::Rewritten,
            ])
            .unwrap(),
            r#"["appended","appended-unminimized","rewritten"]"#
        );
    }

    #[test]
    fn write_block_guards_null_pointers_and_zero_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.pdf");
        let file = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .create(true)
            .open(&path)
            .unwrap();
        let mut writer = Box::new(FileWriter {
            base: FPDF_FILEWRITE {
                version: 1,
                WriteBlock: Some(write_block),
            },
            file,
            failed: false,
        });

        // Null `this` returns 0 without dereferencing.
        let rc_null_this = unsafe { write_block(std::ptr::null_mut(), std::ptr::null(), 0) };
        assert_eq!(rc_null_this, 0);

        // Zero-length write with null `data` succeeds without UB or setting `failed`.
        let rc_zero = unsafe { write_block(&mut writer.base, std::ptr::null(), 0) };
        assert_eq!(rc_zero, 1);
        assert!(!writer.failed);

        // Non-zero write with null `data` marks failure and returns 0 without UB.
        let rc_null_data = unsafe { write_block(&mut writer.base, std::ptr::null(), 4) };
        assert_eq!(rc_null_data, 0);
        assert!(writer.failed);

        // Reset failure and verify normal write works.
        writer.failed = false;
        let payload = b"%PDF-1.7\n";
        let rc_ok = unsafe {
            write_block(
                &mut writer.base,
                payload.as_ptr().cast::<c_void>(),
                payload.len() as c_ulong,
            )
        };
        assert_eq!(rc_ok, 1);
        assert!(!writer.failed);
        drop(writer);
        assert_eq!(std::fs::read(&path).unwrap(), payload);
    }

    #[test]
    fn open_for_mutation_with_permission_enforces_iso_bits_and_preserves_encryption() {
        use crate::pdf_permissions::RequiredPermission;
        use lopdf::{
            dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream,
        };

        let mut plain = Document::with_version("1.7");
        let pages_id = plain.new_object_id();
        let content_id =
            plain.add_object(Stream::new(dictionary! {}, b"BT /F1 12 Tf (p0) Tj ET".to_vec()));
        let page_id = plain.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => content_id,
        });
        plain.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = plain.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        plain.trailer.set("Root", catalog_id);
        plain.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("inc-perm-id"),
                Object::string_literal("inc-perm-id"),
            ]),
        );

        let state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &plain,
            owner_password: "owner",
            user_password: "user",
            key_length: 128,
            permissions: Permissions::FILLABLE | Permissions::PRINTABLE,
        })
        .unwrap();
        plain.encrypt(&state).unwrap();
        let mut bytes = Vec::new();
        plain.save_to(&mut bytes).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("restricted.pdf");
        let temp = dir.path().join("out.pdf");
        std::fs::write(&source, &bytes).unwrap();

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let bindings = pdfium.bindings();
            // User credential has FillForms only -> Modify and Assemble are refused.
            let denied = RawDocument::open_for_mutation_with_permission(
                bindings,
                &source,
                Some("user"),
                RequiredPermission::Assemble,
            );
            assert!(denied.is_err());
            assert!(
                denied.err().unwrap().detail.contains("izin vermiyor"),
                "expected permission-denied message"
            );

            // FillForms is allowed for the user credential.
            let allowed_user = RawDocument::open_for_mutation_with_permission(
                bindings,
                &source,
                Some("user"),
                RequiredPermission::FillForms,
            )
            .map_err(|f| f.detail)?;
            assert_eq!(allowed_user.security_handler_revision(), 3);
            drop(allowed_user);

            // Owner credential unlocks Assemble & saves incrementally preserving encryption.
            let allowed_owner = RawDocument::open_for_mutation_with_permission(
                bindings,
                &source,
                Some("owner"),
                RequiredPermission::Assemble,
            )
            .map_err(|f| f.detail)?;
            let page = RawPage::load(&allowed_owner, 0).map_err(|f| f.detail)?;
            bindings.FPDFPage_SetRotation(page.handle, 1);
            drop(page);
            let mode = save_mutation_for_pages_with_credential(
                &allowed_owner,
                &source,
                &temp,
                &[0],
                Some("owner"),
            )
            .map_err(|f| f.detail)?;
            assert_eq!(mode, WriteMode::AppendedUnminimized);
            crate::pdf_permissions::verify_encryption_preserved(bindings, &temp, Some("user"), 3)?;
            Ok(())
        })
        .unwrap();
    }
}
