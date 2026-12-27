use base64::Engine as _;
use image::{RgbImage, RgbaImage};
use pdfium_render::prelude::*;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::document_session::{
    SessionJobCancellationCheckpoint, SessionJobChildProcessOwner, SessionJobOperationError,
};
use crate::pdf_engine::render_service::{checked_rgba_len, MAX_PIXEL_DIMENSION, MAX_RENDER_BYTES};
use crate::pdf_engine::{get_pdfium, open_pdfium_doc};

/// CUPS job options for the paper and two-sided printing a laid-out print asks for.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn cups_job_options(spool: Option<crate::print_imposition::SpoolOptions>) -> Vec<String> {
    let Some(spool) = spool else {
        return Vec::new();
    };
    let mut options = Vec::new();
    if let Some(media) = spool.media {
        options.extend(["-o".to_string(), format!("media={media}")]);
    }
    match spool.duplex {
        crate::print_layout::Duplex::Off => {}
        crate::print_layout::Duplex::LongEdge => {
            options.extend(["-o".to_string(), "sides=two-sided-long-edge".to_string()]);
        }
        crate::print_layout::Duplex::ShortEdge => {
            options.extend(["-o".to_string(), "sides=two-sided-short-edge".to_string()]);
        }
    }
    options
}

/// Environment variable carrying the PDF path to the constant Windows print script.
pub(crate) const WINDOWS_PRINT_PATH_ENV: &str = "ANTIGRAVITY_PRINT_FILE_PATH";
/// Optional Windows `Set-PrintConfiguration -PaperSize` enum name (static table only).
pub(crate) const WINDOWS_PRINT_PAPER_SIZE_ENV: &str = "ANTIGRAVITY_PRINT_PAPER_SIZE";
/// Optional Microsoft Print Schema `psk:PageMediaSize` option name (static table only).
pub(crate) const WINDOWS_PRINT_MEDIA_SCHEMA_ENV: &str = "ANTIGRAVITY_PRINT_MEDIA_SCHEMA";
/// Optional media width in micrometers for PrintTicket `psk:MediaSizeWidth`.
pub(crate) const WINDOWS_PRINT_MEDIA_WIDTH_ENV: &str = "ANTIGRAVITY_PRINT_MEDIA_WIDTH_MICRONS";
/// Optional media height in micrometers for PrintTicket `psk:MediaSizeHeight`.
pub(crate) const WINDOWS_PRINT_MEDIA_HEIGHT_ENV: &str = "ANTIGRAVITY_PRINT_MEDIA_HEIGHT_MICRONS";
/// Optional Windows duplexing mode (`OneSided`, `TwoSidedLongEdge`, `TwoSidedShortEdge`).
pub(crate) const WINDOWS_PRINT_DUPLEX_ENV: &str = "ANTIGRAVITY_PRINT_DUPLEX";

/// Constant PowerShell script used on Windows for printing. Contains no interpolated paths or
/// user data; reads the target path and spool options strictly from `ANTIGRAVITY_PRINT_*`
/// environment variables, applies paper size and duplex to the default Windows printer via
/// PrintTicket XML (covering all 21 `PAPERS` entries including label and wide-format sizes) with
/// fallback to `Set-PrintConfiguration -PaperSize / -DuplexingMode`, submits via
/// `Start-Process -Verb Print`, and restores the previous configuration in `finally`.
pub(crate) const WINDOWS_PRINT_SCRIPT: &str = "\
$ErrorActionPreference = 'Stop'; \
$paperSize = $env:ANTIGRAVITY_PRINT_PAPER_SIZE; \
$mediaSchema = $env:ANTIGRAVITY_PRINT_MEDIA_SCHEMA; \
$mediaW = $env:ANTIGRAVITY_PRINT_MEDIA_WIDTH_MICRONS; \
$mediaH = $env:ANTIGRAVITY_PRINT_MEDIA_HEIGHT_MICRONS; \
$duplex = $env:ANTIGRAVITY_PRINT_DUPLEX; \
$wantsConfig = [bool]($paperSize -or $mediaSchema -or $duplex); \
$changed = $false; \
$printerName = $null; \
$prevXml = $null; \
$prevPaper = $null; \
$prevDuplex = $null; \
try { \
  if ($wantsConfig) { \
    $printer = Get-CimInstance -ClassName Win32_Printer -Filter 'Default = True' | Select-Object -First 1; \
    if ($null -eq $printer -or [string]::IsNullOrWhiteSpace($printer.Name)) { \
      throw 'Varsayilan Windows yazicisi bulunamadi.'; \
    } \
    $printerName = $printer.Name; \
    $prevConfig = Get-PrintConfiguration -PrinterName $printerName; \
    $prevXml = $prevConfig.PrintTicketXML; \
    $prevPaper = $prevConfig.PaperSize; \
    $prevDuplex = $prevConfig.DuplexingMode; \
    $effectiveDuplex = $duplex; \
    if ($effectiveDuplex -eq 'OneSided' -and ($null -eq $prevDuplex -or [string]$prevDuplex -eq 'OneSided')) { \
      $effectiveDuplex = $null; \
    } \
    $applied = $false; \
    if (-not [string]::IsNullOrWhiteSpace($prevXml) -and ($mediaSchema -or $effectiveDuplex)) { \
      try { \
        [xml]$doc = $prevXml; \
        $psf = 'http://schemas.microsoft.com/windows/2003/08/printing/printschemaframework'; \
        $psk = 'http://schemas.microsoft.com/windows/2003/08/printing/printschemakeywords'; \
        $xsi = 'http://www.w3.org/2001/XMLSchema-instance'; \
        $xsd = 'http://www.w3.org/2001/XMLSchema'; \
        $nsm = New-Object System.Xml.XmlNamespaceManager($doc.NameTable); \
        $nsm.AddNamespace('psf', $psf); \
        $psfPrefix = $doc.DocumentElement.GetPrefixOfNamespace($psf); \
        if ([string]::IsNullOrEmpty($psfPrefix)) { \
          $psfPrefix = 'psf'; \
          $doc.DocumentElement.SetAttribute('xmlns:psf', $psf); \
        } \
        $pskPrefix = $doc.DocumentElement.GetPrefixOfNamespace($psk); \
        if ([string]::IsNullOrEmpty($pskPrefix)) { \
          $pskPrefix = 'psk'; \
          $doc.DocumentElement.SetAttribute('xmlns:psk', $psk); \
        } \
        $xsdPrefix = $doc.DocumentElement.GetPrefixOfNamespace($xsd); \
        if ([string]::IsNullOrEmpty($xsdPrefix)) { \
          $xsdPrefix = 'xsd'; \
          $doc.DocumentElement.SetAttribute('xmlns:xsd', $xsd); \
        } \
        if ([string]::IsNullOrEmpty($doc.DocumentElement.GetPrefixOfNamespace($xsi))) { \
          $doc.DocumentElement.SetAttribute('xmlns:xsi', $xsi); \
        } \
        if ($mediaSchema) { \
          $mediaFeatName = ($pskPrefix + ':PageMediaSize'); \
          $mediaLocal = ($mediaSchema -split ':', 2)[-1]; \
          $mediaOptName = ($pskPrefix + ':' + $mediaLocal); \
          $feat = $doc.SelectNodes('//psf:Feature', $nsm) | Where-Object { $_.GetAttribute('name') -eq $mediaFeatName } | Select-Object -First 1; \
          if ($null -eq $feat) { \
            $feat = $doc.CreateElement($psfPrefix, 'Feature', $psf); \
            $feat.SetAttribute('name', $mediaFeatName); \
            $null = $doc.DocumentElement.AppendChild($feat); \
          } else { \
            $feat.RemoveAll(); \
            $feat.SetAttribute('name', $mediaFeatName); \
          } \
          $opt = $doc.CreateElement($psfPrefix, 'Option', $psf); \
          $opt.SetAttribute('name', $mediaOptName); \
          if ($mediaW -and $mediaH) { \
            foreach ($pair in @(@(($pskPrefix + ':MediaSizeWidth'), $mediaW), @(($pskPrefix + ':MediaSizeHeight'), $mediaH))) { \
              $sp = $doc.CreateElement($psfPrefix, 'ScoredProperty', $psf); \
              $sp.SetAttribute('name', $pair[0]); \
              $val = $doc.CreateElement($psfPrefix, 'Value', $psf); \
              $val.SetAttribute('type', $xsi, ($xsdPrefix + ':integer')); \
              $val.InnerText = $pair[1]; \
              $null = $sp.AppendChild($val); \
              $null = $opt.AppendChild($sp); \
            } \
          } \
          $null = $feat.AppendChild($opt); \
        } \
        if ($effectiveDuplex) { \
          $duplexFeatName = ($pskPrefix + ':JobDuplexAllDocumentsContiguously'); \
          $feat = $doc.SelectNodes('//psf:Feature', $nsm) | Where-Object { $_.GetAttribute('name') -eq $duplexFeatName } | Select-Object -First 1; \
          if ($null -eq $feat) { \
            $feat = $doc.CreateElement($psfPrefix, 'Feature', $psf); \
            $feat.SetAttribute('name', $duplexFeatName); \
            $null = $doc.DocumentElement.AppendChild($feat); \
          } else { \
            $feat.RemoveAll(); \
            $feat.SetAttribute('name', $duplexFeatName); \
          } \
          $opt = $doc.CreateElement($psfPrefix, 'Option', $psf); \
          $opt.SetAttribute('name', ($pskPrefix + ':' + $effectiveDuplex)); \
          $null = $feat.AppendChild($opt); \
        } \
        Set-PrintConfiguration -PrinterName $printerName -PrintTicketXml $doc.OuterXml; \
        $applied = $true; \
        $changed = $true; \
      } catch { \
        $applied = $false; \
      } \
    } \
    if (-not $applied -and ($paperSize -or $effectiveDuplex) -and (-not $mediaSchema -or $paperSize)) { \
      $cfgParams = @{ PrinterName = $printerName }; \
      if ($paperSize) { $cfgParams['PaperSize'] = $paperSize } \
      if ($effectiveDuplex) { $cfgParams['DuplexingMode'] = $effectiveDuplex } \
      Set-PrintConfiguration @cfgParams; \
      $applied = $true; \
      $changed = $true; \
    } \
    if (-not $applied -and ($mediaSchema -or $effectiveDuplex)) { \
      throw 'Windows yazici kagidi veya cift yuz ayari uygulanamadi.'; \
    } \
  } \
  $proc = Start-Process -FilePath $env:ANTIGRAVITY_PRINT_FILE_PATH -Verb Print -PassThru; \
  if ($changed) { \
    if ($null -ne $proc) { \
      $null = $proc.WaitForExit(15000); \
    } else { \
      Start-Sleep -Milliseconds 3000; \
    } \
  } \
} finally { \
  if ($changed -and -not [string]::IsNullOrWhiteSpace($printerName)) { \
    try { \
      if (-not [string]::IsNullOrWhiteSpace($prevXml)) { \
        Set-PrintConfiguration -PrinterName $printerName -PrintTicketXml $prevXml; \
      } else { \
        $restoreParams = @{ PrinterName = $printerName }; \
        if ($null -ne $prevPaper) { $restoreParams['PaperSize'] = $prevPaper } \
        if ($null -ne $prevDuplex) { $restoreParams['DuplexingMode'] = $prevDuplex } \
        if ($restoreParams.Count -gt 1) { Set-PrintConfiguration @restoreParams } \
      } \
    } catch {} \
  } \
}";

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn windows_duplex_mode(duplex: crate::print_layout::Duplex) -> &'static str {
    match duplex {
        crate::print_layout::Duplex::Off => "OneSided",
        crate::print_layout::Duplex::LongEdge => "TwoSidedLongEdge",
        crate::print_layout::Duplex::ShortEdge => "TwoSidedShortEdge",
    }
}

/// `-EncodedCommand` expects UTF-16LE base64; deterministic for the constant script.
pub(crate) fn windows_print_encoded_script() -> String {
    let utf16: Vec<u8> = WINDOWS_PRINT_SCRIPT
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

pub(crate) fn windows_print_powershell_args() -> Vec<OsString> {
    [
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-EncodedCommand",
    ]
    .into_iter()
    .map(OsString::from)
    .chain(std::iter::once(OsString::from(
        windows_print_encoded_script(),
    )))
    .collect()
}

/// Builds the Windows print `Command` without interpolating `print_path` or spool options into
/// any PowerShell command string. Clears all optional `ANTIGRAVITY_PRINT_*` environment variables
/// first so inherited parent environment values cannot spoof paper or duplex settings.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn windows_print_command(
    print_path: &Path,
    spool: Option<crate::print_imposition::SpoolOptions>,
) -> Command {
    let mut command = Command::new("powershell.exe");
    command
        .args(windows_print_powershell_args())
        .env_remove(WINDOWS_PRINT_PAPER_SIZE_ENV)
        .env_remove(WINDOWS_PRINT_MEDIA_SCHEMA_ENV)
        .env_remove(WINDOWS_PRINT_MEDIA_WIDTH_ENV)
        .env_remove(WINDOWS_PRINT_MEDIA_HEIGHT_ENV)
        .env_remove(WINDOWS_PRINT_DUPLEX_ENV)
        .env(WINDOWS_PRINT_PATH_ENV, print_path)
        .stdin(Stdio::null());
    if let Some(spool) = spool {
        if let Some(paper) = spool.windows_paper {
            if let Some(size_enum) = paper.paper_size_enum {
                command.env(WINDOWS_PRINT_PAPER_SIZE_ENV, size_enum);
            }
            command
                .env(WINDOWS_PRINT_MEDIA_SCHEMA_ENV, paper.print_schema_name)
                .env(
                    WINDOWS_PRINT_MEDIA_WIDTH_ENV,
                    paper.width_microns.to_string(),
                )
                .env(
                    WINDOWS_PRINT_MEDIA_HEIGHT_ENV,
                    paper.height_microns.to_string(),
                );
        }
        command.env(WINDOWS_PRINT_DUPLEX_ENV, windows_duplex_mode(spool.duplex));
    }
    command
}

/// `spool` (paper, duplex) goes to CUPS (`lpr`/`lp`) on macOS and Linux, and to the default
/// Windows printer via PrintTicket / `Set-PrintConfiguration` in `windows_print_command`.
pub(crate) fn submit_print_file(
    print_path: &Path,
    spool: Option<crate::print_imposition::SpoolOptions>,
    cancellation: &SessionJobCancellationCheckpoint,
    child_processes: &SessionJobChildProcessOwner,
) -> Result<(), SessionJobOperationError> {
    cancellation.check_cancelled()?;
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("lpr");
        command.args(cups_job_options(spool)).arg(print_path);
        command
    };
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut command = Command::new("lp");
        command.args(cups_job_options(spool)).arg(print_path);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = windows_print_command(print_path, spool);
    let status = child_processes.run_with_timeout(
        &mut command,
        std::time::Duration::from_secs(120),
        cancellation,
    )?;
    if status.success() {
        Ok(())
    } else {
        Err(SessionJobOperationError::failed(
            "Yazdırma işlemi başarısız oldu",
        ))
    }
}

/// Görsel dışa aktarımda kabul edilen DPI aralığı. 36 DPI, PDF'in 72 pt/inç
/// biriminin yarısıdır; altında metin okunaksızlaşır. 1200 DPI profesyonel
/// baskı/prepress çıktılarının üst sınırıdır; daha yükseği kartvizit boyutundaki
/// sayfalarda bile piksel/bayt sınırına takılır. Asıl bellek koruması sayfa
/// başına `checked_export_render_size` kontrolüdür; bu aralık yalnız IPC'den
/// gelen anlamsız değerleri (NaN, negatif, 1e30) erken reddeder.
pub(crate) const MIN_EXPORT_DPI: f32 = 36.0;
pub(crate) const MAX_EXPORT_DPI: f32 = 1200.0;

pub(crate) const EXPORT_DPI_INVALID_CODE: &str = "SESSION_JOB_INVALID_EXPORT_DPI";
pub(crate) const EXPORT_FORMAT_INVALID_CODE: &str = "SESSION_JOB_INVALID_EXPORT_FORMAT";
pub(crate) const EXPORT_RENDER_LIMIT_CODE: &str = "SESSION_JOB_RENDER_LIMIT_EXCEEDED";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExportRenderSize {
    pub(crate) width: u32,
    pub(crate) height: u32,
}

pub(crate) fn validate_export_dpi(dpi: f32) -> Result<(), SessionJobOperationError> {
    if dpi.is_finite() && (MIN_EXPORT_DPI..=MAX_EXPORT_DPI).contains(&dpi) {
        return Ok(());
    }
    Err(SessionJobOperationError::failed_with_code(
        EXPORT_DPI_INVALID_CODE,
        format!(
            "Çözünürlük {MIN_EXPORT_DPI}–{MAX_EXPORT_DPI} DPI aralığında olmalıdır (istenen: {dpi})"
        ),
    ))
}

/// Canlı render ile aynı sınırlar: kenar başına `MAX_PIXEL_DIMENSION`, RGBA
/// olarak `MAX_RENDER_BYTES`. Boyutlar f64'te hesaplanır ve u32'ye yalnız
/// sınır içindeyse dönüştürülür.
fn export_render_size_at(page_width: f64, page_height: f64, dpi: f64) -> Option<ExportRenderSize> {
    let scale = dpi / 72.0;
    let width = (page_width * scale).round();
    let height = (page_height * scale).round();
    let max_dimension = f64::from(MAX_PIXEL_DIMENSION);
    if !(1.0..=max_dimension).contains(&width) || !(1.0..=max_dimension).contains(&height) {
        return None;
    }
    let size = ExportRenderSize {
        width: width as u32,
        height: height as u32,
    };
    checked_rgba_len(size.width, size.height).ok().map(|_| size)
}

/// Sayfanın sınırlara sığdığı en yüksek tam sayı DPI; `MIN_EXPORT_DPI`
/// altında kalırsa `None`.
fn max_export_dpi_for_page(page_width: f64, page_height: f64) -> Option<f64> {
    let max_dimension = f64::from(MAX_PIXEL_DIMENSION);
    let max_pixels = (MAX_RENDER_BYTES / 4) as f64;
    let scale = (max_dimension / page_width)
        .min(max_dimension / page_height)
        .min((max_pixels / (page_width * page_height)).sqrt());
    let mut dpi = (scale * 72.0).floor().min(f64::from(MAX_EXPORT_DPI));
    // Yuvarlama sınırı birkaç piksel aşabilir; sığana kadar DPI'ı düşür.
    while dpi >= f64::from(MIN_EXPORT_DPI) {
        if export_render_size_at(page_width, page_height, dpi).is_some() {
            return Some(dpi);
        }
        dpi -= 1.0;
    }
    None
}

/// `page_width`/`page_height` PDFium'un /Rotate uygulanmış sayfa boyutudur
/// (`FPDF_GetPageWidthF`/`FPDF_GetPageHeightF`, pt). Sınır aşılırsa render
/// ölçeklenmez; kullanıcı istediği DPI'dan farklı bir çıktıyı fark etmeden
/// almasın diye açık hata ve önerilen en yüksek DPI döner.
pub(crate) fn checked_export_render_size(
    page_number: u32,
    page_width: f32,
    page_height: f32,
    dpi: f32,
) -> Result<ExportRenderSize, SessionJobOperationError> {
    validate_export_dpi(dpi)?;
    let page_width = f64::from(page_width);
    let page_height = f64::from(page_height);
    if !page_width.is_finite()
        || !page_height.is_finite()
        || page_width <= 0.0
        || page_height <= 0.0
    {
        return Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_INVALID_RENDER_PARAMETERS",
            format!("Sayfa {page_number} boyutları geçersiz"),
        ));
    }
    let dpi = f64::from(dpi);
    if let Some(size) = export_render_size_at(page_width, page_height, dpi) {
        return Ok(size);
    }
    let scale = dpi / 72.0;
    let width = (page_width * scale).round();
    let height = (page_height * scale).round();
    if width < 1.0 || height < 1.0 {
        return Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_INVALID_RENDER_PARAMETERS",
            format!("Sayfa {page_number} {dpi} DPI'da bir pikselden küçük kalıyor"),
        ));
    }
    let limit = format!(
        "Sayfa {page_number}, {dpi} DPI'da {width:.0}×{height:.0} piksel olur; görsel dışa aktarım en fazla {MAX_PIXEL_DIMENSION}×{MAX_PIXEL_DIMENSION} piksel ve {} MiB destekler.",
        MAX_RENDER_BYTES / (1024 * 1024)
    );
    let suggestion = match max_export_dpi_for_page(page_width, page_height) {
        Some(max_dpi) => format!(" Bu sayfa için en fazla {max_dpi:.0} DPI seçin."),
        None => {
            format!(" Bu sayfa en düşük çözünürlükte ({MIN_EXPORT_DPI} DPI) bile sınırı aşıyor.")
        }
    };
    Err(SessionJobOperationError::failed_with_code(
        EXPORT_RENDER_LIMIT_CODE,
        format!("{limit}{suggestion}"),
    ))
}

/// IPC'den gelen u32 indeksi PDFium'un u16 indeksine kayıpsız çevirir;
/// belgede olmayan sayfa sessizce atlanmaz, hata olur.
fn checked_export_page_index(
    page_idx: u32,
    page_count: PdfPageIndex,
) -> Result<PdfPageIndex, SessionJobOperationError> {
    PdfPageIndex::try_from(page_idx)
        .ok()
        .filter(|index| *index < page_count)
        .ok_or_else(|| {
            SessionJobOperationError::failed_with_code(
                "SESSION_JOB_INVALID_PAGE",
                format!(
                    "Sayfa {} belgede yok (sayfa sayısı: {page_count})",
                    u64::from(page_idx) + 1
                ),
            )
        })
}

/// Dışa aktarılan bitmap'i diske yazar ve tepe belleği iki bitmap boyutuyla
/// sınırlar. pdfium-render 0.8 PDFium tamponuna ödünç erişim vermediği için
/// `as_raw_bytes` bir kopya alır; PDFium bitmap'i hemen bırakılır, encoder
/// yalnız bu kopya üzerinde çalışır. JPEG için alfa kanalı yerinde atılır;
/// `image`'in kendi RGBA→RGB dönüşümü üçüncü bir tampon ayırırdı.
fn write_export_bitmap(
    bitmap: PdfBitmap<'_>,
    size: ExportRenderSize,
    format: ExportImageFormat,
    out_path: &Path,
) -> Result<(), SessionJobOperationError> {
    let actual = (bitmap.width(), bitmap.height());
    if actual != (size.width as i32, size.height as i32)
        || bitmap.format().ok() != Some(PdfBitmapFormat::BGRA)
    {
        return Err(SessionJobOperationError::failed(format!(
            "PDFium beklenmeyen bitmap döndürdü: {}×{}",
            actual.0, actual.1
        )));
    }
    let mut pixels = bitmap.as_raw_bytes();
    drop(bitmap);
    let expected = checked_rgba_len(size.width, size.height)
        .map_err(|e| SessionJobOperationError::failed(format!("Bitmap boyutu geçersiz: {e}")))?;
    if pixels.len() != expected {
        return Err(SessionJobOperationError::failed(
            "PDFium geçersiz bitmap tamponu döndürdü",
        ));
    }
    let saved = match format {
        ExportImageFormat::Png => RgbaImage::from_raw(size.width, size.height, pixels)
            .map(|image| image.save_with_format(out_path, image::ImageFormat::Png)),
        ExportImageFormat::Jpeg => {
            rgba_to_rgb_in_place(&mut pixels);
            RgbImage::from_raw(size.width, size.height, pixels)
                .map(|image| image.save_with_format(out_path, image::ImageFormat::Jpeg))
        }
    };
    saved
        .ok_or_else(|| SessionJobOperationError::failed("Görsel tamponu oluşturulamadı"))?
        .map_err(|e| SessionJobOperationError::failed(format!("Görsel kaydedilemedi: {}", e)))
}

/// RGBA pikselleri aynı tampon içinde RGB'ye sıkıştırır; kapasite korunur,
/// yeni ayırma yapılmaz.
fn rgba_to_rgb_in_place(pixels: &mut Vec<u8>) {
    let count = pixels.len() / 4;
    for index in 0..count {
        pixels.copy_within(index * 4..index * 4 + 3, index * 3);
    }
    pixels.truncate(count * 3);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExportImageFormat {
    Png,
    Jpeg,
}

impl ExportImageFormat {
    fn from_request(format: &str) -> Result<Self, SessionJobOperationError> {
        if format.eq_ignore_ascii_case("png") {
            Ok(Self::Png)
        } else if format.eq_ignore_ascii_case("jpeg") || format.eq_ignore_ascii_case("jpg") {
            Ok(Self::Jpeg)
        } else {
            Err(SessionJobOperationError::failed_with_code(
                EXPORT_FORMAT_INVALID_CODE,
                format!(
                    "Desteklenmeyen görsel dışa aktarım biçimi: '{format}' (desteklenenler: png, jpeg)"
                ),
            ))
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

pub(crate) fn validate_export_image_format(format: &str) -> Result<(), SessionJobOperationError> {
    ExportImageFormat::from_request(format).map(|_| ())
}

fn export_image_file_name(page_idx: u32, format: ExportImageFormat) -> String {
    format!("sayfa_{}.{}", u64::from(page_idx) + 1, format.extension())
}

/// Outputs the image export worker produces for `pages`, in output order, and
/// the names they are published under (`{stem}_sayfa_{n}.{ext}`). A repeated
/// page yields one file, at its first position, as in the worker.
pub(crate) fn try_planned_export_image_outputs(
    pages: &[u32],
    format: &str,
    stem: &str,
) -> Result<Vec<crate::output_names::PlannedOutput>, SessionJobOperationError> {
    let format = ExportImageFormat::from_request(format)?;
    let mut seen_pages = HashSet::with_capacity(pages.len());
    Ok(pages
        .iter()
        .filter(|page_idx| seen_pages.insert(**page_idx))
        .map(|&page_idx| crate::output_names::PlannedOutput {
            worker_name: export_image_file_name(page_idx, format),
            target_name: crate::output_names::page_image_output_name(
                stem,
                page_idx,
                format.extension(),
            ),
        })
        .collect())
}

/// Convenience wrapper for callers that already hold a validated format enum (e.g. `batch`).
pub(crate) fn planned_export_image_outputs(
    pages: &[u32],
    format: &str,
    stem: &str,
) -> Vec<crate::output_names::PlannedOutput> {
    try_planned_export_image_outputs(pages, format, stem).unwrap_or_default()
}

pub(crate) fn export_pages_as_images_with_password(
    file_path: String,
    pages: Vec<u32>,
    output_dir: String,
    format: String,
    dpi: f32,
    password: Option<String>,
    cancellation: Option<&SessionJobCancellationCheckpoint>,
) -> Result<Vec<String>, SessionJobOperationError> {
    validate_export_dpi(dpi)?;
    let format = ExportImageFormat::from_request(&format)?;
    let pdfium = get_pdfium().map_err(SessionJobOperationError::from)?;
    let document = open_pdfium_doc(&pdfium, &file_path, password.as_deref())
        .map_err(SessionJobOperationError::from)?;

    let doc_pages = document.pages();
    let page_count = doc_pages.len();

    // Tüm sayfalar render'dan önce doğrulanır: sınır aşan bir sayfa hiçbir
    // bitmap ayrılmadan ve kısmi çıktı yazılmadan raporlanır. Tekrarlanan
    // sayfa aynı dosyayı üreteceği için bir kez, ilk geçtiği sırada işlenir.
    let mut seen_pages = HashSet::with_capacity(pages.len());
    let mut planned = Vec::with_capacity(pages.len());
    for page_idx in pages {
        if let Some(cancellation) = cancellation {
            cancellation.check_cancelled()?;
        }
        if !seen_pages.insert(page_idx) {
            continue;
        }
        let index = checked_export_page_index(page_idx, page_count)?;
        let page = doc_pages.get(index).map_err(|e| {
            SessionJobOperationError::failed(format!("Sayfa {} yüklenemedi: {:?}", page_idx + 1, e))
        })?;
        let size =
            checked_export_render_size(page_idx + 1, page.width().value, page.height().value, dpi)?;
        planned.push((page_idx, index, size));
    }

    let mut generated_files = Vec::with_capacity(planned.len());
    for (page_idx, index, size) in planned {
        if let Some(cancellation) = cancellation {
            cancellation.check_cancelled()?;
        }
        let page = doc_pages.get(index).map_err(|e| {
            SessionJobOperationError::failed(format!("Sayfa {} yüklenemedi: {:?}", page_idx + 1, e))
        })?;

        // Doğrulanan boyutlar sınır içinde olduğundan i32'ye sığar.
        // FPDF_REVERSE_BYTE_ORDER ile PDFium doğrudan RGBA yazar.
        let render_config = PdfRenderConfig::new()
            .set_target_size(size.width as i32, size.height as i32)
            .set_reverse_byte_order(true);

        let bitmap = page.render_with_config(&render_config).map_err(|e| {
            SessionJobOperationError::failed(format!("Sayfa render etme hatası: {:?}", e))
        })?;

        let out_path = Path::new(&output_dir).join(export_image_file_name(page_idx, format));
        write_export_bitmap(bitmap, size, format, &out_path)?;

        generated_files.push(out_path.to_string_lossy().to_string());
    }

    Ok(generated_files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn laid_out_prints_tell_cups_the_paper_and_short_edge_duplex() {
        use crate::print_imposition::SpoolOptions;
        use crate::print_layout::{windows_paper, Duplex};
        assert!(cups_job_options(None).is_empty());
        let booklet = SpoolOptions {
            media: Some("A4"),
            windows_paper: windows_paper(4),
            duplex: Duplex::ShortEdge,
        };
        assert_eq!(
            cups_job_options(Some(booklet)),
            ["-o", "media=A4", "-o", "sides=two-sided-short-edge"]
        );
        let long_edge = SpoolOptions {
            media: Some("Letter"),
            windows_paper: windows_paper(0),
            duplex: Duplex::LongEdge,
        };
        assert_eq!(
            cups_job_options(Some(long_edge)),
            ["-o", "media=Letter", "-o", "sides=two-sided-long-edge"]
        );
        let plain = SpoolOptions {
            media: None,
            windows_paper: None,
            duplex: Duplex::Off,
        };
        assert!(cups_job_options(Some(plain)).is_empty());
    }

    fn failure_code(error: SessionJobOperationError) -> String {
        match error {
            SessionJobOperationError::Failed(failure) => failure.code,
            SessionJobOperationError::Cancelled(reason) => panic!("unexpected cancel: {reason:?}"),
        }
    }

    fn failure_message(error: SessionJobOperationError) -> String {
        match error {
            SessionJobOperationError::Failed(failure) => failure.message,
            SessionJobOperationError::Cancelled(reason) => panic!("unexpected cancel: {reason:?}"),
        }
    }

    #[test]
    fn export_dpi_rejects_non_finite_negative_and_out_of_range_values() {
        for dpi in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -300.0,
            0.0,
            35.9,
            1200.1,
            1e30,
            f32::MAX,
        ] {
            let error = validate_export_dpi(dpi).unwrap_err();
            assert_eq!(failure_code(error), EXPORT_DPI_INVALID_CODE, "dpi {dpi}");
            let error = checked_export_render_size(1, 595.0, 842.0, dpi).unwrap_err();
            assert_eq!(failure_code(error), EXPORT_DPI_INVALID_CODE, "dpi {dpi}");
        }
        for dpi in [MIN_EXPORT_DPI, 72.0, 150.0, 300.0, 600.0, MAX_EXPORT_DPI] {
            assert!(validate_export_dpi(dpi).is_ok(), "dpi {dpi}");
        }
    }

    #[test]
    fn a4_at_300_dpi_is_within_limits() {
        let size = checked_export_render_size(1, 595.0, 842.0, 300.0).unwrap();
        assert_eq!(
            size,
            ExportRenderSize {
                width: 2479,
                height: 3508
            }
        );
        // Landscape (/Rotate 90 sonrası) aynı alanı aynı sınırla kabul eder.
        let size = checked_export_render_size(1, 842.0, 595.0, 300.0).unwrap();
        assert_eq!(
            size,
            ExportRenderSize {
                width: 3508,
                height: 2479
            }
        );
    }

    #[test]
    fn a0_at_600_dpi_is_rejected_with_a_lower_dpi_suggestion() {
        // 2384×3370 pt × 600/72 ≈ 19867×28083 px ≈ 2.2 GB RGBA.
        let error = checked_export_render_size(1, 2384.0, 3370.0, 600.0).unwrap_err();
        let SessionJobOperationError::Failed(failure) = error else {
            panic!("expected failure");
        };
        assert_eq!(failure.code, EXPORT_RENDER_LIMIT_CODE);
        assert!(
            failure.message.contains("19867×28083"),
            "{}",
            failure.message
        );
        let max_dpi = max_export_dpi_for_page(2384.0, 3370.0).unwrap();
        assert!(failure
            .message
            .contains(&format!("en fazla {max_dpi:.0} DPI")));
        assert!(export_render_size_at(2384.0, 3370.0, max_dpi).is_some());
        assert!(export_render_size_at(2384.0, 3370.0, max_dpi + 1.0).is_none());
    }

    #[test]
    fn large_page_dimensions_fixture_size_is_rejected_at_common_dpis() {
        // tests/fixtures/pdf/large-page-dimensions.pdf: 7200×7200 pt.
        for dpi in [150.0, 300.0, 600.0, MAX_EXPORT_DPI] {
            let error = checked_export_render_size(1, 7200.0, 7200.0, dpi).unwrap_err();
            assert_eq!(failure_code(error), EXPORT_RENDER_LIMIT_CODE, "dpi {dpi}");
        }
        assert_eq!(max_export_dpi_for_page(7200.0, 7200.0), Some(81.0));
        assert!(checked_export_render_size(1, 7200.0, 7200.0, 81.0).is_ok());
    }

    #[test]
    fn single_side_above_pixel_dimension_is_rejected_even_when_bytes_fit() {
        // 16385×100 px yalnız ~6.5 MB ama kenar sınırını aşar.
        let error = checked_export_render_size(1, 16_385.0, 100.0, 72.0).unwrap_err();
        assert_eq!(failure_code(error), EXPORT_RENDER_LIMIT_CODE);
        assert!(checked_export_render_size(1, 16_384.0, 100.0, 72.0).is_ok());
    }

    #[test]
    fn page_too_large_even_at_minimum_dpi_says_so() {
        let message = failure_message(
            checked_export_render_size(3, 200_000.0, 200_000.0, 300.0).unwrap_err(),
        );
        assert!(message.starts_with("Sayfa 3,"), "{message}");
        assert!(message.contains("en düşük çözünürlükte"), "{message}");
    }

    #[test]
    fn invalid_page_geometry_is_rejected_before_casting() {
        for (width, height) in [
            (f32::NAN, 842.0),
            (595.0, f32::INFINITY),
            (0.0, 842.0),
            (595.0, -1.0),
        ] {
            let error = checked_export_render_size(1, width, height, 300.0).unwrap_err();
            assert_eq!(failure_code(error), "SESSION_JOB_INVALID_RENDER_PARAMETERS");
        }
        let error = checked_export_render_size(1, 0.4, 0.4, 72.0).unwrap_err();
        assert_eq!(failure_code(error), "SESSION_JOB_INVALID_RENDER_PARAMETERS");
    }

    #[test]
    fn page_index_conversion_rejects_out_of_range_and_u16_overflow() {
        assert_eq!(checked_export_page_index(0, 3).unwrap(), 0);
        assert_eq!(checked_export_page_index(2, 3).unwrap(), 2);
        for page_idx in [3, u32::from(u16::MAX), u32::from(u16::MAX) + 1, u32::MAX] {
            let error = checked_export_page_index(page_idx, 3).unwrap_err();
            assert_eq!(
                failure_code(error),
                "SESSION_JOB_INVALID_PAGE",
                "{page_idx}"
            );
        }
        // 65536 → `as u16` ile 0'a sarardı; artık hata.
        let message = failure_message(checked_export_page_index(65_536, u16::MAX).unwrap_err());
        assert!(message.contains("Sayfa 65537"), "{message}");
    }

    #[test]
    fn rgba_to_rgb_in_place_drops_alpha_without_reallocating() {
        let mut pixels = vec![1, 2, 3, 255, 4, 5, 6, 128, 7, 8, 9, 0];
        let capacity = pixels.capacity();
        let buffer = pixels.as_ptr();
        rgba_to_rgb_in_place(&mut pixels);
        assert_eq!(pixels, vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(pixels.capacity(), capacity);
        assert_eq!(pixels.as_ptr(), buffer);
    }

    #[test]
    fn export_format_accepts_png_and_jpeg_and_rejects_unsupported_formats() {
        assert_eq!(
            ExportImageFormat::from_request("jpeg").unwrap().extension(),
            "jpg"
        );
        assert_eq!(
            ExportImageFormat::from_request("JPEG").unwrap().extension(),
            "jpg"
        );
        assert_eq!(
            ExportImageFormat::from_request("jpg").unwrap().extension(),
            "jpg"
        );
        assert_eq!(
            ExportImageFormat::from_request("png").unwrap().extension(),
            "png"
        );
        assert_eq!(
            ExportImageFormat::from_request("PNG").unwrap().extension(),
            "png"
        );
        for unsupported in ["svg", "SVG", "webp", "tiff", "gif", "", " png "] {
            let error = ExportImageFormat::from_request(unsupported).unwrap_err();
            assert_eq!(
                failure_code(error),
                EXPORT_FORMAT_INVALID_CODE,
                "format {unsupported:?}"
            );
            let error = try_planned_export_image_outputs(&[0], unsupported, "doc").unwrap_err();
            assert_eq!(
                failure_code(error),
                EXPORT_FORMAT_INVALID_CODE,
                "planned format {unsupported:?}"
            );
        }
    }

    #[test]
    fn windows_print_command_never_interpolates_path_into_powershell_script() {
        use crate::print_imposition::SpoolOptions;
        use crate::print_layout::{windows_paper, Duplex};

        let hostile = Path::new(r#"C:\Temp\a$(calc.exe)`"b\doc.pdf"#);
        let command = windows_print_command(hostile, None);
        assert_eq!(command.get_program(), "powershell.exe");

        let args: Vec<&std::ffi::OsStr> = command.get_args().collect();
        let expected_encoded = windows_print_encoded_script();
        assert_eq!(
            args,
            vec![
                std::ffi::OsStr::new("-NoLogo"),
                std::ffi::OsStr::new("-NoProfile"),
                std::ffi::OsStr::new("-NonInteractive"),
                std::ffi::OsStr::new("-EncodedCommand"),
                std::ffi::OsStr::new(expected_encoded.as_str()),
            ]
        );
        // Decoded UTF-16LE script must equal the constant script and never contain any path bytes.
        let decoded_bytes = base64::engine::general_purpose::STANDARD
            .decode(&expected_encoded)
            .unwrap();
        let units: Vec<u16> = decoded_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        let decoded = String::from_utf16(&units).unwrap();
        assert_eq!(decoded, WINDOWS_PRINT_SCRIPT);
        assert!(!decoded.contains("calc.exe"));
        assert!(!decoded.contains("doc.pdf"));
        assert!(decoded.contains(WINDOWS_PRINT_PATH_ENV));
        assert!(decoded.contains(WINDOWS_PRINT_PAPER_SIZE_ENV));
        assert!(decoded.contains(WINDOWS_PRINT_MEDIA_SCHEMA_ENV));
        assert!(decoded.contains(WINDOWS_PRINT_MEDIA_WIDTH_ENV));
        assert!(decoded.contains(WINDOWS_PRINT_MEDIA_HEIGHT_ENV));
        assert!(decoded.contains(WINDOWS_PRINT_DUPLEX_ENV));
        // PrintTicket XML must resolve the driver's actual psk/psf namespace prefix (e.g. ns0000
        // on Windows V4/XPS drivers) rather than hardcoding literal `psk:` QNames.
        assert!(decoded.contains("$pskPrefix = $doc.DocumentElement.GetPrefixOfNamespace($psk)"));
        assert!(decoded.contains("$psfPrefix = $doc.DocumentElement.GetPrefixOfNamespace($psf)"));
        assert!(decoded.contains("($pskPrefix + ':PageMediaSize')"));
        assert!(decoded.contains("($pskPrefix + ':MediaSizeWidth')"));
        assert!(decoded.contains("($pskPrefix + ':MediaSizeHeight')"));
        assert!(decoded.contains("($pskPrefix + ':JobDuplexAllDocumentsContiguously')"));
        assert!(decoded.contains("($pskPrefix + ':' + $mediaLocal)"));
        assert!(decoded.contains("($pskPrefix + ':' + $effectiveDuplex)"));
        for hardcoded in [
            "'psk:PageMediaSize'",
            "'psk:MediaSizeWidth'",
            "'psk:MediaSizeHeight'",
            "'psk:JobDuplexAllDocumentsContiguously'",
            "'psk:' + $effectiveDuplex",
        ] {
            assert!(
                !decoded.contains(hardcoded),
                "WINDOWS_PRINT_SCRIPT must not hardcode {hardcoded}"
            );
        }
        // Fallback Set-PrintConfiguration must never silently drop an unmapped paper size.
        assert!(
            decoded.contains(
                "if (-not $applied -and ($paperSize -or $effectiveDuplex) -and (-not $mediaSchema -or $paperSize))"
            ),
            "fallback must guard against dropping non-enum paper sizes"
        );
        assert!(decoded.contains("Set-PrintConfiguration"));
        assert!(decoded.contains("finally"));

        // Without spool options, all spool env vars are explicitly removed so parent env cannot spoof them.
        let envs: Vec<_> = command.get_envs().collect();
        assert!(envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_PATH_ENV),
            Some(hostile.as_os_str()),
        )));
        for removed in [
            WINDOWS_PRINT_PAPER_SIZE_ENV,
            WINDOWS_PRINT_MEDIA_SCHEMA_ENV,
            WINDOWS_PRINT_MEDIA_WIDTH_ENV,
            WINDOWS_PRINT_MEDIA_HEIGHT_ENV,
            WINDOWS_PRINT_DUPLEX_ENV,
        ] {
            assert!(
                envs.contains(&(std::ffi::OsStr::new(removed), None)),
                "expected {removed} to be cleared when spool is None"
            );
        }

        // With booklet spool options (A4 + short-edge duplex), exact env vars are propagated while
        // the encoded PowerShell script remains byte-for-byte identical (no interpolation).
        let booklet = SpoolOptions {
            media: Some("A4"),
            windows_paper: windows_paper(4),
            duplex: Duplex::ShortEdge,
        };
        let booklet_cmd = windows_print_command(hostile, Some(booklet));
        let booklet_args: Vec<&std::ffi::OsStr> = booklet_cmd.get_args().collect();
        assert_eq!(booklet_args, args, "script must remain constant");
        let booklet_envs: Vec<_> = booklet_cmd.get_envs().collect();
        assert!(booklet_envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_PAPER_SIZE_ENV),
            Some(std::ffi::OsStr::new("A4")),
        )));
        assert!(booklet_envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_MEDIA_SCHEMA_ENV),
            Some(std::ffi::OsStr::new("psk:ISOA4")),
        )));
        assert!(booklet_envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_MEDIA_WIDTH_ENV),
            Some(std::ffi::OsStr::new("210000")),
        )));
        assert!(booklet_envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_MEDIA_HEIGHT_ENV),
            Some(std::ffi::OsStr::new("297000")),
        )));
        assert!(booklet_envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_DUPLEX_ENV),
            Some(std::ffi::OsStr::new("TwoSidedShortEdge")),
        )));
    }

    #[test]
    fn windows_print_command_covers_all_papers_and_duplex_modes() {
        use crate::print_imposition::SpoolOptions;
        use crate::print_layout::{cups_media, windows_paper, Duplex, LABEL_PAPER, PAPERS};

        // 4 x 6 in label has no legacy -PaperSize enum: must leave PAPER_SIZE cleared and pass PrintTicket schema + microns.
        let label_spool = SpoolOptions {
            media: cups_media(LABEL_PAPER),
            windows_paper: windows_paper(LABEL_PAPER),
            duplex: Duplex::Off,
        };
        let cmd = windows_print_command(Path::new("label.pdf"), Some(label_spool));
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(std::ffi::OsStr::new(WINDOWS_PRINT_PAPER_SIZE_ENV), None)));
        assert!(envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_MEDIA_SCHEMA_ENV),
            Some(std::ffi::OsStr::new("psk:NorthAmerica4x6")),
        )));
        assert!(envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_MEDIA_WIDTH_ENV),
            Some(std::ffi::OsStr::new("101600")),
        )));
        assert!(envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_MEDIA_HEIGHT_ENV),
            Some(std::ffi::OsStr::new("152400")),
        )));
        assert!(envs.contains(&(
            std::ffi::OsStr::new(WINDOWS_PRINT_DUPLEX_ENV),
            Some(std::ffi::OsStr::new("OneSided")),
        )));

        // Every paper in PAPERS propagates valid schema + dimensions; every Duplex maps cleanly.
        for (index, (name, _)) in PAPERS.iter().enumerate() {
            let win_paper = windows_paper(index).unwrap();
            let spool = SpoolOptions {
                media: cups_media(index),
                windows_paper: Some(win_paper),
                duplex: Duplex::LongEdge,
            };
            let cmd = windows_print_command(Path::new("doc.pdf"), Some(spool));
            let envs: Vec<_> = cmd.get_envs().collect();
            assert!(
                envs.contains(&(
                    std::ffi::OsStr::new(WINDOWS_PRINT_MEDIA_SCHEMA_ENV),
                    Some(std::ffi::OsStr::new(win_paper.print_schema_name)),
                )),
                "missing schema env for {name}"
            );
            assert!(envs.contains(&(
                std::ffi::OsStr::new(WINDOWS_PRINT_DUPLEX_ENV),
                Some(std::ffi::OsStr::new("TwoSidedLongEdge")),
            )));
            if let Some(size_enum) = win_paper.paper_size_enum {
                assert!(envs.contains(&(
                    std::ffi::OsStr::new(WINDOWS_PRINT_PAPER_SIZE_ENV),
                    Some(std::ffi::OsStr::new(size_enum)),
                )));
            } else {
                assert!(envs.contains(&(
                    std::ffi::OsStr::new(WINDOWS_PRINT_PAPER_SIZE_ENV),
                    None,
                )));
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cupsfilter_accepts_imposed_booklet_and_label_pdfs_with_cups_options() {
        use crate::print_imposition::{
            impose, PrintBookletSides, PrintDuplex, PrintLabelFill, PrintLabelOrder,
            PrintLayoutRequest, PrintMode, PrintOrientation,
        };

        let cupsfilter = Path::new("/usr/sbin/cupsfilter");
        let airprint_ppd = Path::new(
            "/System/Library/Frameworks/ApplicationServices.framework/Versions/A/Frameworks/PrintCore.framework/Versions/A/Resources/AirPrint.ppd",
        );
        if !cupsfilter.is_file() || !airprint_ppd.is_file() {
            return;
        }

        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pdf/page-boxes.pdf");
        let directory = tempfile::tempdir().unwrap();
        let pdfium = get_pdfium().unwrap();

        let cases = [
            (
                "booklet-a4.pdf",
                PrintLayoutRequest {
                    paper: "A4".into(),
                    orientation: PrintOrientation::Auto,
                    duplex: None,
                    mode: PrintMode::Booklet {
                        sides: PrintBookletSides::Both,
                        right_binding: false,
                    },
                },
                vec![0, 1, 2, 3],
                2usize,
                "media=A4 sides=two-sided-short-edge",
            ),
            (
                "labels-a4.pdf",
                PrintLayoutRequest {
                    paper: "A4".into(),
                    orientation: PrintOrientation::Auto,
                    duplex: None,
                    mode: PrintMode::Labels {
                        columns: 2,
                        rows: 7,
                        margin_top_points: 42.94,
                        margin_bottom_points: 42.94,
                        margin_left_points: 13.18,
                        margin_right_points: 13.18,
                        horizontal_gap_points: 7.09,
                        vertical_gap_points: 0.0,
                        order: PrintLabelOrder::Horizontal,
                        fill: PrintLabelFill::RepeatSheet,
                        start_position: 1,
                        border: true,
                        auto_rotate: true,
                    },
                },
                vec![0],
                1usize,
                "media=A4",
            ),
            (
                "fit-letter-long-edge.pdf",
                PrintLayoutRequest {
                    paper: "US Letter".into(),
                    orientation: PrintOrientation::Portrait,
                    duplex: Some(PrintDuplex::LongEdge),
                    mode: PrintMode::Fit,
                },
                vec![0, 1],
                2usize,
                "media=Letter sides=two-sided-long-edge",
            ),
        ];

        for (file_name, request, pages, expected_sheets, expected_cups_opts) in cases {
            let output_pdf = directory.path().join(file_name);
            let sheets = impose(
                pdfium.bindings(),
                &fixture,
                None,
                &request.settings(pages).unwrap(),
                &output_pdf,
            )
            .unwrap();
            assert_eq!(sheets.len(), expected_sheets, "{file_name}");

            let options = cups_job_options(Some(request.spool_options()));
            let out = Command::new(cupsfilter)
                .arg("-p")
                .arg(airprint_ppd)
                .args(&options)
                .arg("-m")
                .arg("image/pwg-raster")
                .arg(&output_pdf)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success(),
                "cupsfilter failed for {file_name}: {stderr}"
            );
            assert!(
                out.stdout.starts_with(b"RaS2"),
                "expected PWG Raster RaS2 header for {file_name}, got {} bytes",
                out.stdout.len()
            );
            assert!(
                stderr.contains(expected_cups_opts),
                "cupsfilter stderr for {file_name} did not echo '{expected_cups_opts}': {stderr}"
            );
            assert!(
                stderr.contains(&format!("has {expected_sheets} page")),
                "cupsfilter stderr for {file_name} did not report {expected_sheets} page(s): {stderr}"
            );
        }
    }
}
