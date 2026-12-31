use crate::annotations::NormalizedPageRect;
use crate::document_session::{SessionJobContext, SessionJobOperationError};
use crate::prepress::{
    PrepressResultIdentity, PrintResourceInspectionReport, RgbDerivedCoveragePreview,
    RgbDerivedProcessPreview,
};
use crate::redaction::SensitiveScanReport;
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
#[cfg(not(test))]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tempfile::NamedTempFile;

pub const JOB_WORKER_PROTOCOL_VERSION: u16 = 12;
pub const SECURE_REDACTION_TRANSFORM_OUTPUT_NAME: &str = "secure-redaction-transform.pdf";
const PREPRESS_CANCELLATION_MARKER: &str = "prepress-cancel.requested";
const MAX_JOB_REQUEST_BYTES: u64 = 1024 * 1024;
const MAX_INLINE_MUTATION_RECIPE_BYTES: u64 = 512 * 1024;
pub(crate) const MAX_STAGED_MUTATION_RECIPE_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_JOB_RESPONSE_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_JOB_TEXT_CHARS: usize = 32 * 1024 * 1024;
pub(crate) const MAX_JOB_TEXT_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_JOB_PAGES: usize = 10_000;
pub(crate) const MIN_SPLIT_MAX_BYTES: u64 = 10 * 1024;
pub(crate) const MAX_SPLIT_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const SPLIT_BY_SIZE_TRIAL_FILE_NAME: &str = "split-size-trial.pdf";
static NEXT_JOB_WORKER_EXCHANGE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn validate_split_max_bytes(max_bytes: u64) -> Result<(), String> {
    if !(MIN_SPLIT_MAX_BYTES..=MAX_SPLIT_MAX_BYTES).contains(&max_bytes) {
        return Err(format!(
            "Hedef dosya boyutu {MIN_SPLIT_MAX_BYTES} bayt ile {MAX_SPLIT_MAX_BYTES} bayt arasında olmalıdır (girilen: {max_bytes} bayt)"
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JobPageText {
    pub page_index: u32,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedPageText {
    pub page_index: u32,
    pub text: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedPagesText {
    pub total_page_count: u32,
    pub pages: Vec<ExtractedPageText>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum MutationRecipe {
    RotatePage {
        page_index: u32,
        degrees: i32,
    },
    DeletePages {
        page_indices: Vec<u32>,
    },
    ReorderPages {
        page_order: Vec<u32>,
    },
    ExtractPages {
        page_order: Vec<u32>,
    },
    InsertBlankPage {
        at_index: u32,
        width: f32,
        height: f32,
    },
    AddAnnotation {
        page_index: u32,
        annot_type: String,
        /// Sayfa görüntü uzayında normalize dikdörtgen; bkz. [`NormalizedPageRect`].
        normalized_rect: NormalizedPageRect,
        /// Yalnız Ink: görüntü uzayında normalize çizgiler.
        #[serde(default)]
        ink_strokes: Option<Vec<Vec<crate::annotations::NormalizedPoint>>>,
        color: String,
        contents: Option<String>,
        #[serde(default)]
        options: Option<Box<crate::annotations::AnnotationOptions>>,
    },
    AddAnnotationReply {
        page_index: u32,
        parent_annot_id: String,
        contents: String,
        #[serde(default)]
        author: Option<String>,
    },
    DeleteAnnotation {
        page_index: u32,
        annot_id: String,
    },
    /// Form taslaklarını PDFium form-fill ortamıyla yazar; bkz. `forms::fill`.
    FillFormFields {
        edits: Vec<crate::forms::fill::FormFieldEdit>,
    },
    /// Form alanlarını varsayılan değerlerine (`/DV`) sıfırlar; bkz. `forms::reset`.
    ResetFormFields {
        /// 0 tabanlı; boş: bütün sayfalar.
        #[serde(default)]
        pages: Vec<u32>,
    },
    /// Form alanlarını statik sayfa içeriğine düzleştirir (widget dışı annotation'lar korunur);
    /// bkz. `forms::flatten`.
    FlattenFormFields {
        /// 0 tabanlı; boş: bütün sayfalar.
        #[serde(default)]
        pages: Vec<u32>,
    },
    /// Form alanı ekler, siler, taşır ya da özelliklerini değiştirir; bkz. `forms::author`.
    AuthorFormFields {
        ops: Vec<crate::forms::author::FormAuthorOp>,
    },
    /// Form alanlarını algılar ve ekler; bkz. `forms::author::detect_form_fields_report`.
    DetectFormFields {
        /// 0 tabanlı; boş: bütün sayfalar.
        pages: Vec<u32>,
    },
    /// Sayfaları aynı belgeden (çoğaltma) ya da başka bir PDF'ten kopyalar; `replace_count` > 0
    /// ise eklenenlerin arkasındaki o kadar sayfa silinir. Bkz. `manipulation::import_pages_report`.
    ImportPages {
        /// Kaynak PDF'in yolu. Hiçbir zaman worker'a gönderilmez: komut tarafında kullanıcının
        /// seçtiği dosyadır ve motor onu iş dizinine kopyalayıp `input_name`'i doldurur; worker
        /// tarafında `input_name`'in iş dizinindeki yoludur. `input_name` yoksa kaynak belgenin
        /// kendisidir.
        #[serde(skip)]
        source_path: Option<PathBuf>,
        #[serde(default)]
        input_name: Option<String>,
        /// Kaynakta 0 tabanlı sayfalar; boşsa tümü.
        source_pages: Vec<u32>,
        at_index: u32,
        replace_count: u32,
    },
    /// XFDF'teki alan değerlerini doldurur ve açıklamaları ekler; bkz. `xfdf::import_report_with_summary`.
    ImportXfdf {
        /// Kaynak XFDF dosyasının yolu. Hiçbir zaman worker'a gönderilmez: komut tarafında
        /// kullanıcının seçtiği dosyadır ve motor onu iş dizinine kopyalayıp `input_name`'i
        /// doldurur; worker tarafında `input_name`'in iş dizinindeki yoludur.
        #[serde(skip)]
        source_path: Option<PathBuf>,
        #[serde(default)]
        input_name: Option<String>,
        /// Testler için doğrudan XFDF metni; üretim akışı `input_name` kullanır.
        #[serde(default)]
        xfdf: Option<String>,
    },
    /// `/Info` (ve varsa XMP) meta verisini yazar; bkz. `document_structure::metadata`.
    SetMetadata {
        metadata: crate::document_structure::metadata::DocumentMetadataEdit,
    },
    /// Sayfa etiketi aralıklarını değiştirir; bkz. `document_structure::labels`.
    SetPageLabels {
        ranges: Vec<crate::document_structure::labels::PageLabelRange>,
    },
    /// Yer imi ağacını istenen hale getirir; bkz. `document_structure::outline`.
    SetOutline {
        tree: Vec<crate::document_structure::outline::OutlineEditNode>,
    },
    /// Üstbilgi/altbilgi, filigran ya da arka plan ekler veya kaldırır; bkz. `page_marks`.
    PageMarks {
        op: crate::page_marks::PageMarkOp,
        /// Boş: bütün sayfalar.
        pages: Vec<u32>,
    },
    /// Etiketsiz belgeye yapı ağacı ekler; bkz. `a11y_tagging`.
    AutoTag {
        request: crate::a11y_tagging::AutoTagRequest,
    },
    /// Yapı öğelerinin sırasını ve sayfaların sekme sırasını değiştirir; bkz.
    /// `a11y_tagging::reading_order`.
    SetReadingOrder {
        edit: crate::a11y_tagging::reading_order::ReadingOrderEdit,
    },
    /// Seçili sayfaların Crop/Bleed/Trim/Art kutularını değiştirir; bkz. `page_boxes`.
    SetPageBoxes {
        edit: crate::page_boxes::PageBoxEdit,
    },
}

impl MutationRecipe {
    pub fn operation_name(&self) -> &'static str {
        match self {
            Self::RotatePage { .. } => "rotate_page",
            Self::DeletePages { .. } => "delete_pages",
            Self::ReorderPages { .. } => "reorder_pages",
            Self::ExtractPages { .. } => "extract_pages",
            Self::InsertBlankPage { .. } => "insert_blank_page",
            Self::AddAnnotation { .. } => "add_annotation",
            Self::AddAnnotationReply { .. } => "add_annotation_reply",
            Self::DeleteAnnotation { .. } => "delete_annotation",
            Self::FillFormFields { .. } => "fill_form_fields",
            Self::ResetFormFields { .. } => "reset_form_fields",
            Self::FlattenFormFields { .. } => "flatten_form_fields",
            Self::AuthorFormFields { .. } => "author_form_fields",
            Self::DetectFormFields { .. } => "detect_form_fields",
            Self::ImportPages {
                input_name,
                source_path,
                replace_count,
                ..
            } => match (
                input_name.is_some() || source_path.is_some(),
                *replace_count > 0,
            ) {
                (_, true) => "replace_pages",
                (true, false) => "insert_pages",
                (false, false) => "duplicate_pages",
            },
            Self::ImportXfdf { .. } => "import_xfdf",
            Self::SetMetadata { .. } => "set_document_metadata",
            Self::SetPageLabels { .. } => "set_page_labels",
            Self::SetOutline { .. } => "set_outline",
            Self::PageMarks { .. } => "add_page_marks",
            Self::AutoTag { .. } => "auto_tag",
            Self::SetReadingOrder { .. } => "set_reading_order",
            Self::SetPageBoxes { .. } => "set_page_boxes",
        }
    }

    /// Bu mutasyonun şifreli bir belgede çalışabilmesi için gereken ISO 32000 izin kategorisi.
    pub fn required_permission(&self) -> crate::pdf_permissions::RequiredPermission {
        use crate::pdf_permissions::RequiredPermission;
        match self {
            Self::RotatePage { .. }
            | Self::DeletePages { .. }
            | Self::ReorderPages { .. }
            | Self::InsertBlankPage { .. }
            | Self::ImportPages { .. }
            | Self::SetOutline { .. } => RequiredPermission::Assemble,
            Self::AddAnnotation { .. }
            | Self::AddAnnotationReply { .. }
            | Self::DeleteAnnotation { .. } => RequiredPermission::Annotate,
            Self::FillFormFields { .. }
            | Self::ResetFormFields { .. }
            | Self::ImportXfdf { .. } => RequiredPermission::FillForms,
            Self::AuthorFormFields { .. } | Self::DetectFormFields { .. } => {
                RequiredPermission::AuthorForms
            }
            Self::ExtractPages { .. }
            | Self::FlattenFormFields { .. }
            | Self::SetMetadata { .. }
            | Self::SetPageLabels { .. }
            | Self::PageMarks { .. }
            | Self::AutoTag { .. }
            | Self::SetReadingOrder { .. }
            | Self::SetPageBoxes { .. } => RequiredPermission::Modify,
        }
    }

    /// Tam yeniden yazım gerektiren mutasyonlar (sessiz şifre çözme riski nedeniyle) şifreli
    /// belgelerde desteklenmez.
    pub fn supports_encrypted_documents(&self) -> bool {
        self.encrypted_unsupported_message().is_none()
    }

    pub fn encrypted_unsupported_message(&self) -> Option<&'static str> {
        match self {
            Self::ExtractPages { .. } => Some(
                "Şifreli PDF'lerde sayfa ayıklama işlemi desteklenmiyor; önce güvenlik ayarlarından korumasız bir kopya oluşturun",
            ),
            Self::FlattenFormFields { .. } => Some(
                "Şifreli PDF'lerde form düzleştirme işlemi desteklenmiyor; önce güvenlik ayarlarından korumasız bir kopya oluşturun",
            ),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum JobCommand {
    ValidateSnapshot,
    /// Read-only, for a batch input copied into the job directory: page count and
    /// whether the file is encrypted. A file that needs a user password fails with
    /// [`BATCH_INPUT_PASSWORD_REQUIRED`] instead of a generic open failure.
    InspectBatchInput,
    MutatePdf {
        recipe: MutationRecipe,
        output_name: String,
    },
    /// Large `MutationRecipe` JSON staged into `job_dir` when inline JSON would risk exceeding
    /// `MAX_JOB_REQUEST_BYTES` (e.g. high-point Ink strokes, 10k-node outlines, 10k page labels).
    MutatePdfStaged {
        recipe_input_name: String,
        output_name: String,
    },
    ValidateMutationOutput {
        output_name: String,
    },
    /// Validates a newly generated copy/export PDF (split, merge, etc.) that is intentionally
    /// unprotected even when the source session snapshot was encrypted.
    ValidateCopyOutput {
        output_name: String,
    },
    SplitPdf {
        ranges: Vec<(u32, u32)>,
    },
    SplitPdfBySize {
        max_bytes: u64,
    },
    MergePdf {
        additional_input_names: Vec<String>,
        output_name: String,
    },
    /// Read-only: the snapshot's page label ranges (`/PageLabels`), read with lopdf.
    InspectPageLabels,
    /// Read-only: the structure elements of every page in reading order, with their boxes; see
    /// `a11y_tagging::reading_order`.
    InspectReadingOrder,
    /// Read-only: page boxes of the listed pages and, optionally, the plan of an edit without
    /// applying it; see `page_boxes`.
    InspectPageBoxes {
        request: crate::page_boxes::PageBoxInspectRequest,
    },
    /// Read-only: the snapshot's comments and/or form values as an XFDF or FDF file; see `xfdf`.
    ExportXfdf {
        include_comments: bool,
        include_fields: bool,
        /// Written as `<f href>` (XFDF) or `/F (...)` (FDF).
        file_name: String,
        output_name: String,
        #[serde(default)]
        format: crate::xfdf::ExchangeFormat,
    },
    /// Writes the distinct images on `pages` (empty: all) as PNG files; see `embedded_images`.
    ExtractEmbeddedImages {
        pages: Vec<u32>,
    },
    /// Writes a password-protected or unprotected copy of the snapshot; see `document_security`.
    SecurityCopy {
        op: crate::document_security::SecurityOp,
        output_name: String,
    },
    /// Writes an optimized (smaller) copy of the snapshot; see `pdf_optimizer`.
    OptimizedCopy {
        settings: crate::pdf_optimizer::OptimizeSettings,
        output_name: String,
    },
    /// Read-only: compares the snapshot with a PDF copied into the job directory.
    /// Cancelled cooperatively, checked before every page.
    CompareDocuments {
        other_input_name: String,
        current_is_old: bool,
        #[serde(default)]
        mode: crate::compare::CompareMode,
    },
    /// Writes the snapshot as Word, PowerPoint, HTML or RTF into the job directory.
    ExportDocument {
        format: crate::document_export::DocumentExportFormat,
        title: String,
        pages: Vec<u32>,
        output_name: String,
    },
    /// Read-only: the snapshot's annotations as a Markdown notes file in the job directory;
    /// see `notes_export`. Cancelled cooperatively, checked before every page.
    ExportNotesMarkdown {
        header: crate::notes_export::NotesHeader,
        output_name: String,
    },
    DetectScannedPages,
    /// Read-only: classifies pages for a searchable copy; see `searchable_pdf::plan`.
    PlanSearchableCopy {
        pages: Option<Vec<u32>>,
    },
    /// Writes a copy with an invisible OCR text layer; the words are Tesseract TSV files
    /// the main process wrote into the job directory. See `searchable_pdf`.
    SearchableCopy {
        pages: Vec<SearchablePageInput>,
        output_name: String,
    },
    RenderOcrPage {
        page_index: u32,
        output_name: String,
        scale: f32,
    },
    ExtractText {
        pages: Option<Vec<u32>>,
        format: String,
    },
    /// Read-only structured per-page text extraction (`pages` empty = all pages).
    /// Cancelled cooperatively via `PREPRESS_CANCELLATION_MARKER` between pages.
    ExtractPagesText {
        pages: Vec<u32>,
    },
    ExtractSemanticText,
    ExportPagesAsImages {
        pages: Vec<u32>,
        format: String,
        dpi: f32,
    },
    PreparePrint {
        pages: Option<Vec<u32>>,
        /// Sheets laid out with `print_layout`; `None` prints the pages as they are.
        #[serde(default)]
        layout: Option<crate::print_imposition::PrintLayoutRequest>,
        output_name: String,
    },
    InspectPrintResources {
        content_generation: u64,
        physical_page_index: u32,
        request_id: String,
    },
    /// Read-only PDF/X readiness checklist for `target` (only "PDF/X-4"); see `pdf_x_readiness`.
    CheckPdfXReadiness {
        content_generation: u64,
        request_id: String,
        target: String,
    },
    GenerateRgbDerivedCoveragePreview {
        content_generation: u64,
        physical_page_index: u32,
        request_id: String,
        threshold_percent: f32,
        scale: f32,
    },
    GenerateRgbDerivedProcessPreview {
        content_generation: u64,
        physical_page_index: u32,
        request_id: String,
        scale: f32,
    },
    ScanSensitiveData {
        patterns: Vec<crate::redaction::ScanPatternSpec>,
    },
    PlanSecureRedaction {
        content_generation: u64,
        policy: crate::secure_redaction::SecureRedactionPolicy,
        acknowledgements: crate::secure_redaction::RedactionAcknowledgements,
        regions: Vec<crate::secure_redaction::RedactionRegionInput>,
    },
    /// Private worker-only operation; no public Tauri command exposes this.
    ApplySecureRedaction {
        content_generation: u64,
        policy: crate::secure_redaction::SecureRedactionPolicy,
        acknowledgements: crate::secure_redaction::RedactionAcknowledgements,
        regions: Vec<crate::secure_redaction::RedactionRegionInput>,
        expected_input_digest: String,
        expected_plan_digest: String,
        output_name: String,
    },
    /// Private worker-only verifier. The artifact name is derived internally;
    /// callers cannot supply an output path or verification result.
    VerifySecureRedaction {
        content_generation: u64,
        policy: crate::secure_redaction::SecureRedactionPolicy,
        acknowledgements: crate::secure_redaction::RedactionAcknowledgements,
        regions: Vec<crate::secure_redaction::RedactionRegionInput>,
        transform_report: crate::secure_redaction::SecureRedactionTransformReport,
    },
    /// Private, read-only sanitization inspection. The worker receives only the
    /// immutable snapshot path supplied by the session-job protocol.
    InspectDocumentSanitization {
        schema_version: String,
        policy_schema_version: String,
        inspection_profile: String,
        #[cfg(feature = "sanitization-test-support")]
        #[serde(default)]
        test_behavior: crate::sanitization_inspection::SanitizationInspectionTestBehavior,
    },
    /// Private transform core. The output is fixed inside the private job
    /// directory and is intentionally not a publication path.
    SanitizePdf {
        content_generation: u64,
        policy: crate::sanitization::SanitizationPolicy,
        expected_input_digest: String,
        expected_inspection_digest: String,
        output_name: String,
        #[cfg(feature = "sanitization-test-support")]
        #[serde(default)]
        test_behavior: crate::sanitization_transform::SanitizationTransformTestBehavior,
    },
    /// Private verifier core. It derives the canonical artifact path from the
    /// job directory and never accepts a publication target.
    VerifySanitizedPdf {
        content_generation: u64,
        policy: crate::sanitization::SanitizationPolicy,
        expected_input_digest: String,
        expected_transform_digest: String,
        transform_report: crate::sanitization::SanitizationTransformReport,
        output_name: String,
        #[cfg(feature = "sanitization-test-support")]
        #[serde(default)]
        test_behavior: crate::sanitization_verifier::SanitizationVerificationTestBehavior,
    },
    /// Read-only signature verification of the immutable snapshot (Prompt 11 G2/G4/G5).
    /// CMS/DER, trust chains, `/DSS`, and `/DocTimeStamp` are parsed only here, never in
    /// the main process or the viewer worker.
    InspectSignatures {
        schema_version: u32,
        content_generation: u64,
        #[serde(default)]
        settings: crate::signature_settings::SignatureSettings,
        #[cfg(feature = "signing-test-support")]
        #[serde(default)]
        allow_loopback_for_test: bool,
    },
    /// PAdES signing step 1 (Prompt 11 G3, protocol 12): append the invisible signature field
    /// and placeholder to a copy of the snapshot. Carries no secret.
    PrepareSignature {
        content_generation: u64,
        /// The broker's nonce (64 hex), echoed in the result.
        nonce: String,
        placeholder_bytes: u64,
        /// `/M`, from the broker's clock.
        signing_time_pdf: String,
        staged_name: String,
    },
    /// PAdES signing step 3: write the CMS built from the broker's public outputs (and
    /// optional verified RFC 3161 signature timestamp token for B-T+).
    FinalizeSignature {
        staged_name: String,
        byte_range: [u64; 4],
        snapshot_len: u64,
        placeholder_bytes: u64,
        /// Base64 DER of the SignedAttributes `SET` the broker signed.
        signed_attributes_der: String,
        /// Base64 signature value.
        signature_value: String,
        signer_certificate_der: String,
        chain_der: Vec<String>,
        algorithm: crate::signing_broker::SignatureAlgorithm,
        output_name: String,
        #[serde(default)]
        signature_timestamp_token_der: Option<String>,
        #[serde(default)]
        signature_timestamp_nonce: Option<u64>,
        #[cfg(feature = "signing-test-support")]
        #[serde(default)]
        test_behavior: crate::signature_signing::SigningWorkerTestBehavior,
    },
    /// PAdES signing / LTV verification step: reopen the finalized output and verify it offline.
    VerifySignedOutput {
        content_generation: u64,
        output_name: String,
        #[serde(default)]
        settings: crate::signature_settings::SignatureSettings,
    },
    /// PAdES B-LT / LTV: append incremental `/DSS` + `/VRI` inside the ephemeral job worker.
    AppendDss {
        input_name: Option<String>,
        dss_input_name: String,
        output_name: String,
    },
    /// PAdES B-LTA: prepare an incremental `/DocTimeStamp` revision with fixed-width placeholder.
    PrepareDocTimestamp {
        input_name: Option<String>,
        staged_name: String,
        placeholder_bytes: u64,
    },
    /// PAdES B-LTA: verify RFC 3161 token and splice into `/DocTimeStamp` `/Contents`.
    FinalizeDocTimestamp {
        staged_name: String,
        byte_range: [u64; 4],
        placeholder_bytes: u64,
        byte_range_digest_b64: String,
        timestamp_token_der_b64: String,
        expected_nonce: Option<u64>,
        output_name: String,
    },
    /// `enable_session_pades_ltv`: inspect baseline and extract public certs + `/VRI` keys.
    ExtractLtvMaterial {
        content_generation: u64,
        #[serde(default)]
        settings: crate::signature_settings::SignatureSettings,
    },
}

#[derive(Deserialize, Serialize)]
struct JobRequest {
    protocol_version: u16,
    snapshot_path: PathBuf,
    credential: Option<String>,
    authoritative_job_id: String,
    authoritative_session_id: String,
    command: JobCommand,
}

impl std::fmt::Debug for JobRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobRequest")
            .field("protocol_version", &self.protocol_version)
            .field("snapshot_path", &self.snapshot_path)
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "[REDACTED]"),
            )
            .field("authoritative_job_id", &self.authoritative_job_id)
            .field("authoritative_session_id", &self.authoritative_session_id)
            .field("command", &self.command)
            .finish()
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub enum JobResult {
    SnapshotValid,
    BatchInputInspection {
        page_count: u32,
        /// Encrypted but opened without a password: only an owner password restricts it.
        protected: bool,
    },
    MutationValidated,
    MutatedXfdf {
        path: PathBuf,
        summary: crate::xfdf::XfdfSummary,
    },
    MutatedFormFill {
        path: PathBuf,
        appearance_warnings: Vec<crate::forms::fill::FormAppearanceWarning>,
    },
    MutatedFormReset {
        path: PathBuf,
        summary: crate::forms::reset::FormResetSummary,
    },
    MutatedFormFlatten {
        path: PathBuf,
        summary: crate::forms::flatten::FormFlattenSummary,
    },
    ScannedPages(Vec<bool>),
    File(PathBuf),
    Files(Vec<PathBuf>),
    Text(String),
    PageTexts(Vec<JobPageText>),
    ExtractedPagesText(ExtractedPagesText),
    Comparison(crate::compare::DocumentComparison),
    PageLabels(Vec<crate::document_structure::labels::PageLabelRange>),
    ReadingOrder(crate::a11y_tagging::reading_order::ReadingOrderLayout),
    PageBoxes(crate::page_boxes::PageBoxLayout),
    PrintResourceInspection(PrintResourceInspectionReport),
    PdfXReadiness(crate::pdf_x_readiness::PdfXReadinessReport),
    RgbDerivedCoveragePreview(RgbDerivedCoveragePreview),
    RgbDerivedProcessPreview(RgbDerivedProcessPreview),
    SensitiveReport(SensitiveScanReport),
    SecureRedactionPlan(crate::secure_redaction::SecureRedactionPlan),
    SecureRedactionTransform(crate::secure_redaction::SecureRedactionTransformReport),
    SecureRedactionVerification(crate::secure_redaction::SecureRedactionVerificationReport),
    SanitizationInspection(crate::sanitization::SanitizationInspectionReport),
    SanitizationTransform(crate::sanitization::SanitizationTransformReport),
    SanitizationVerification(crate::sanitization::SanitizationVerificationReport),
    OptimizedCopy {
        path: PathBuf,
        report: crate::pdf_optimizer::OptimizeReport,
    },
    SecurityCopy {
        path: PathBuf,
        report: crate::copy_jobs::CopySignatureReport,
    },
    /// Split outputs; the pages are copied into new documents, so the snapshot's
    /// signatures are not valid in them.
    SplitCopies {
        paths: Vec<PathBuf>,
        report: crate::copy_jobs::CopySignatureReport,
    },
    /// Size-bounded split outputs; the pages are copied into new documents, so the
    /// snapshot's signatures are not valid in them.
    SplitBySizeCopies {
        parts: Vec<SplitBySizeWorkerPart>,
        report: crate::copy_jobs::CopySignatureReport,
    },
    /// Merge output; `report` covers the snapshot and every added input.
    MergedCopy {
        path: PathBuf,
        report: crate::copy_jobs::CopySignatureReport,
    },
    SearchablePlan(crate::searchable_pdf::SearchablePlan),
    SearchableCopy {
        path: PathBuf,
        report: crate::searchable_pdf::SearchableCopyReport,
    },
    SignatureInspection(crate::signature_verification::PdfSignatureVerificationReport),
    SignaturePrepared(crate::signature_signing::PreparedSignature),
    SignatureFinalized(crate::signature_signing::FinalizeOutcome),
    SignedOutputVerification(crate::signature_signing::SignedOutputVerification),
    DssAppended(crate::signature_signing::DssAppendOutcome),
    DocTimestampPrepared(crate::signature_signing::PreparedDocTimestampOutcome),
    DocTimestampFinalized(crate::signature_signing::FinalizedDocTimestampOutcome),
    LtvMaterialExtracted(crate::signature_signing::ExtractedLtvMaterial),
}

/// One size-bounded split part produced inside the job worker directory.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SplitBySizeWorkerPart {
    pub path: PathBuf,
    pub start_page: u32,
    pub end_page: u32,
    pub byte_size: u64,
    pub exceeds_limit: bool,
}

/// One OCR'd page of a `SearchableCopy` request: the OCR bitmap size and the job-directory
/// file holding Tesseract's TSV output for it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct SearchablePageInput {
    pub page_index: u32,
    pub bitmap_width: u32,
    pub bitmap_height: u32,
    pub tsv_name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JobFailure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct JobResponse {
    protocol_version: u16,
    result: Result<JobResult, JobFailure>,
}

impl JobFailure {
    pub(crate) fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

pub(crate) fn validate_request_protocol_version(version: u16) -> Result<(), JobFailure> {
    if version != JOB_WORKER_PROTOCOL_VERSION {
        Err(JobFailure::new(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!(
                "Job worker request protocol sürümü eşleşmedi: expected {}, got {}",
                JOB_WORKER_PROTOCOL_VERSION, version
            ),
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn validate_response_protocol_version(
    version: u16,
) -> Result<(), SessionJobOperationError> {
    if version != JOB_WORKER_PROTOCOL_VERSION {
        Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!(
                "Job worker response protocol sürümü eşleşmedi: expected {}, got {}",
                JOB_WORKER_PROTOCOL_VERSION, version
            ),
        ))
    } else {
        Ok(())
    }
}

pub fn run_job(
    context: &SessionJobContext,
    command: JobCommand,
    _timeout: Duration,
) -> Result<JobResult, SessionJobOperationError> {
    context.cancellation.check_cancelled()?;
    let job_dir = context.snapshot_path.parent().ok_or_else(|| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            "Job snapshot dizini çözümlenemedi",
        )
    })?;
    let command = stage_large_mutation_command(job_dir, command)?;
    #[cfg(test)]
    {
        // In unit tests the job worker runs in-process; serialize PDFium FFI across
        // concurrent async tasks so two threads never race on FPDF_InitLibrary/FPDF_DestroyLibrary.
        let _pdfium_guard = crate::pdf_engine::lock_pdfium();
        execute_command(
            job_dir,
            &context.snapshot_path,
            context
                .credential
                .as_ref()
                .map(|credential| credential.as_deref()),
            &context.job_id.to_string(),
            &context.owner_session_id,
            command,
        )
        .map_err(|failure| {
            SessionJobOperationError::failed_with_code(failure.code, failure.message)
        })
    }
    #[cfg(not(test))]
    {
        // These commands poll the cancellation marker themselves, so a cancel lets them stop
        // between steps before the worker is killed.
        let cooperative_prepress = matches!(
            &command,
            JobCommand::InspectPrintResources { .. }
                | JobCommand::CheckPdfXReadiness { .. }
                | JobCommand::GenerateRgbDerivedCoveragePreview { .. }
                | JobCommand::GenerateRgbDerivedProcessPreview { .. }
                | JobCommand::ExportNotesMarkdown { .. }
                | JobCommand::CompareDocuments { .. }
                | JobCommand::SplitPdfBySize { .. }
                | JobCommand::ExtractPagesText { .. }
        );
        let exchange_id = NEXT_JOB_WORKER_EXCHANGE_ID.fetch_add(1, Ordering::Relaxed);
        let response_path = job_dir.join(format!("worker-response-{exchange_id}.json"));
        let request = JobRequest {
            protocol_version: JOB_WORKER_PROTOCOL_VERSION,
            snapshot_path: context.snapshot_path.clone(),
            credential: context
                .credential
                .as_ref()
                .map(|credential| credential.as_deref().to_string()),
            authoritative_job_id: context.job_id.to_string(),
            authoritative_session_id: context.owner_session_id.clone(),
            command,
        };
        let request_payload = encode_request_payload(&request, MAX_JOB_REQUEST_BYTES)?;

        let executable = job_worker_executable()?;
        let mut child = Command::new(executable);
        crate::pdf_engine::apply_worker_runtime_env(&mut child);
        child
            .arg("--run-job-worker")
            .arg("--job-request-stdin")
            .arg("--job-response")
            .arg(&response_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status = if cooperative_prepress {
            let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
            context.child_processes.run_with_timeout_cooperative_stdin(
                &mut child,
                request_payload,
                _timeout,
                &context.cancellation,
                Duration::from_millis(500),
                || create_cancellation_marker(&marker),
            )?
        } else {
            context.child_processes.run_job_worker_with_timeout_stdin(
                &mut child,
                request_payload,
                _timeout,
                &context.cancellation,
            )?
        };
        if !status.success() {
            return Err(SessionJobOperationError::failed_with_code(
                "SESSION_JOB_WORKER_CRASHED",
                format!("Job worker typed outcome üretmeden kapandı: {status}"),
            ));
        }

        let response: JobResponse = read_json_bounded(&response_path, MAX_JOB_RESPONSE_BYTES)?;
        validate_response_protocol_version(response.protocol_version)?;
        response.result.map_err(|failure| {
            SessionJobOperationError::failed_with_code(failure.code, failure.message)
        })
    }
}

#[cfg(not(test))]
fn job_worker_executable() -> Result<PathBuf, SessionJobOperationError> {
    let current = std::env::current_exe().map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_SPAWN_FAILED",
            format!("Job worker executable çözümlenemedi: {error}"),
        )
    })?;
    if current
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "deps")
    {
        let binary_name = format!("preview-alternative{}", std::env::consts::EXE_SUFFIX);
        if let Some(candidate) = current
            .parent()
            .and_then(Path::parent)
            .map(|parent| parent.join(binary_name))
            .filter(|path| path.is_file())
        {
            return Ok(candidate);
        }
    }
    Ok(current)
}

pub fn validate_output_file(
    context: &SessionJobContext,
    source: &Path,
) -> Result<PathBuf, SessionJobOperationError> {
    context.cancellation.check_cancelled()?;
    let job_dir = context.snapshot_path.parent().ok_or_else(|| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            "Job output dizini çözümlenemedi",
        )
    })?;
    let canonical_job_dir = job_dir.canonicalize().map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_OUTPUT_READ_FAILED",
            format!("Job output dizini doğrulanamadı: {error}"),
        )
    })?;
    let canonical_source = source.canonicalize().map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_OUTPUT_READ_FAILED",
            format!("Job worker çıktısı doğrulanamadı: {error}"),
        )
    })?;
    if !canonical_source.starts_with(&canonical_job_dir) || !canonical_source.is_file() {
        return Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            "Main process job dizini dışındaki worker çıktısını kabul etmedi",
        ));
    }
    Ok(canonical_source)
}

fn create_validation_exchange_dir(
    temp_root: Option<&Path>,
) -> Result<tempfile::TempDir, SessionJobOperationError> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("antigravity-pdf-validation-");
    let created = match temp_root {
        Some(root) => builder.tempdir_in(root),
        None => builder.tempdir(),
    };
    created.map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_VALIDATION_TEMP_FAILED",
            format!("Validation worker temp dizini oluşturulamadı: {error}"),
        )
    })
}

#[cfg_attr(test, allow(dead_code))]
pub(crate) fn validate_pdf_file_isolated(
    source: &Path,
    credential: Option<String>,
    timeout: Duration,
    temp_root: Option<&Path>,
) -> Result<(), SessionJobOperationError> {
    let exchange_dir = create_validation_exchange_dir(temp_root)?;
    let snapshot_path = exchange_dir.path().join("snapshot.pdf");
    fs::copy(source, &snapshot_path).map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_VALIDATION_COPY_FAILED",
            format!("Validation worker snapshot kopyası oluşturulamadı: {error}"),
        )
    })?;
    let context =
        SessionJobContext::detached(snapshot_path, credential, "atomic-output-validation");
    match run_job(&context, JobCommand::ValidateSnapshot, timeout)? {
        JobResult::SnapshotValid => Ok(()),
        _ => Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            "Validation worker beklenmeyen sonuç döndürdü",
        )),
    }
}

pub fn run_job_worker() {
    let response_path = match argument_path("--job-response") {
        Ok(path) => path,
        Err(message) => {
            eprintln!("{message:?}");
            std::process::exit(2);
        }
    };
    let response = execute_worker_request();
    if let Err(error) = write_worker_response(&response_path, &response) {
        let fallback = JobResponse {
            protocol_version: JOB_WORKER_PROTOCOL_VERSION,
            result: Err(error.clone()),
        };
        if !response_path.exists() && write_worker_response(&response_path, &fallback).is_ok() {
            return;
        }
        eprintln!("job worker response yazılamadı: {}", error.message);
        std::process::exit(3);
    }
}

fn execute_worker_request() -> JobResponse {
    let result = (|| {
        let response_path = argument_path("--job-response")?;
        validate_response_protocol_path(&response_path)?;
        if !has_flag("--job-request-stdin") {
            return Err(job_failed(
                "SESSION_JOB_WORKER_PROTOCOL_ERROR",
                "Job worker yalnız stdin request protokolünü kabul eder",
            ));
        }
        let request: JobRequest =
            read_json_bounded_reader(std::io::stdin().lock(), MAX_JOB_REQUEST_BYTES)?;
        validate_request_protocol_version(request.protocol_version)?;
        let job_dir = response_path.parent().ok_or_else(|| {
            JobFailure::new(
                "SESSION_JOB_WORKER_PROTOCOL_ERROR",
                "Job worker response dizini çözümlenemedi",
            )
        })?;
        if request.snapshot_path.parent() != Some(job_dir)
            || request
                .snapshot_path
                .file_name()
                .and_then(|name| name.to_str())
                != Some("snapshot.pdf")
        {
            return Err(JobFailure::new(
                "SESSION_JOB_WORKER_PATH_REJECTED",
                "Job worker yalnız kendi immutable snapshot girdisini kabul eder",
            ));
        }
        crate::worker::pdfium::apply_resource_limits();
        execute_command(
            job_dir,
            &request.snapshot_path,
            request.credential.as_deref(),
            &request.authoritative_job_id,
            &request.authoritative_session_id,
            request.command,
        )
    })();
    JobResponse {
        protocol_version: JOB_WORKER_PROTOCOL_VERSION,
        result,
    }
}

fn execute_command(
    job_dir: &Path,
    snapshot_path: &Path,
    credential: Option<&str>,
    authoritative_job_id: &str,
    authoritative_session_id: &str,
    command: JobCommand,
) -> Result<JobResult, JobFailure> {
    match command {
        JobCommand::ValidateSnapshot => {
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let document = crate::pdf_engine::open_pdfium_doc(
                &pdfium,
                &snapshot_path.to_string_lossy(),
                credential,
            )
            .map_err(pdf_open_failed)?;
            if document.pages().is_empty() {
                return Err(JobFailure::new(
                    "SESSION_JOB_SNAPSHOT_INVALID",
                    "Session job snapshot en az bir sayfa içermelidir",
                ));
            }
            Ok(JobResult::SnapshotValid)
        }
        JobCommand::InspectBatchInput => inspect_batch_input(snapshot_path, credential),
        JobCommand::InspectSignatures {
            schema_version,
            content_generation,
            settings,
            #[cfg(feature = "signing-test-support")]
            allow_loopback_for_test,
        } => {
            if schema_version != crate::signature_verification::SIGNATURE_REPORT_SCHEMA_VERSION {
                return Err(job_failed(
                    "SESSION_JOB_WORKER_PROTOCOL_ERROR",
                    "İmza raporu şema sürümü eşleşmedi",
                ));
            }
            let options = crate::signature_verification::inspect::InspectOptions {
                settings,
                now_unix: None,
                #[cfg(feature = "signing-test-support")]
                allow_loopback_for_test,
            };
            crate::signature_verification::inspect::inspect_signatures_with_options(
                snapshot_path,
                credential,
                authoritative_session_id,
                content_generation,
                &options,
            )
            .map(JobResult::SignatureInspection)
            .map_err(|(code, message)| JobFailure::new(code, message))
        }
        JobCommand::PrepareSignature {
            content_generation,
            nonce,
            placeholder_bytes,
            signing_time_pdf,
            staged_name,
        } => crate::signature_signing::prepare::prepare_signature(
            crate::signature_signing::prepare::PrepareRequest {
                snapshot: snapshot_path,
                credential,
                job_dir,
                session_id: authoritative_session_id,
                content_generation,
                nonce: &nonce,
                placeholder_bytes,
                signing_time_pdf: &signing_time_pdf,
                staged_name: &staged_name,
            },
        )
        .map(JobResult::SignaturePrepared)
        .map_err(|(code, message)| JobFailure::new(code, message)),
        JobCommand::FinalizeSignature {
            staged_name,
            byte_range,
            snapshot_len,
            placeholder_bytes,
            signed_attributes_der,
            signature_value,
            signer_certificate_der,
            chain_der,
            algorithm,
            output_name,
            signature_timestamp_token_der,
            signature_timestamp_nonce,
            #[cfg(feature = "signing-test-support")]
            test_behavior,
        } => {
            #[cfg(feature = "signing-test-support")]
            if test_behavior == crate::signature_signing::SigningWorkerTestBehavior::Crash {
                std::process::abort();
            }
            let decode = |text: &str| {
                crate::signature_signing::base64_decode(text).ok_or_else(|| {
                    job_failed(
                        crate::signature_signing::SIGNATURE_PROTOCOL_ERROR,
                        "İmza sonlandırma isteği çözülemedi",
                    )
                })
            };
            let chain = chain_der
                .iter()
                .map(|text| decode(text))
                .collect::<Result<Vec<_>, _>>()?;
            let ts_token = signature_timestamp_token_der
                .as_deref()
                .map(decode)
                .transpose()?;
            crate::signature_signing::finalize::finalize_signature(
                crate::signature_signing::finalize::FinalizeRequest {
                    job_dir,
                    staged_name: &staged_name,
                    byte_range,
                    snapshot_len,
                    placeholder_bytes,
                    signed_attributes_der: &decode(&signed_attributes_der)?,
                    signature_value: &decode(&signature_value)?,
                    signer_certificate_der: &decode(&signer_certificate_der)?,
                    chain_der: &chain,
                    algorithm,
                    output_name: &output_name,
                    signature_timestamp_token_der: ts_token.as_deref(),
                    signature_timestamp_nonce,
                },
            )
            .map(JobResult::SignatureFinalized)
            .map_err(|(code, message)| JobFailure::new(code, message))
        }
        JobCommand::VerifySignedOutput {
            content_generation,
            output_name,
            settings,
        } => crate::signature_signing::verify_output::verify_signed_output(
            snapshot_path,
            job_dir,
            &output_name,
            authoritative_session_id,
            content_generation,
            &settings,
        )
        .map(JobResult::SignedOutputVerification)
        .map_err(|(code, message)| JobFailure::new(code, message)),
        JobCommand::AppendDss {
            input_name,
            dss_input_name,
            output_name,
        } => crate::signature_signing::ltv_worker::append_dss_in_worker(
            snapshot_path,
            job_dir,
            input_name.as_deref(),
            &dss_input_name,
            &output_name,
        )
        .map(JobResult::DssAppended)
        .map_err(|(code, message)| JobFailure::new(code, message)),
        JobCommand::PrepareDocTimestamp {
            input_name,
            staged_name,
            placeholder_bytes,
        } => crate::signature_signing::ltv_worker::prepare_doc_timestamp_in_worker(
            snapshot_path,
            job_dir,
            input_name.as_deref(),
            &staged_name,
            placeholder_bytes,
        )
        .map(JobResult::DocTimestampPrepared)
        .map_err(|(code, message)| JobFailure::new(code, message)),
        JobCommand::FinalizeDocTimestamp {
            staged_name,
            byte_range,
            placeholder_bytes,
            byte_range_digest_b64,
            timestamp_token_der_b64,
            expected_nonce,
            output_name,
        } => crate::signature_signing::ltv_worker::finalize_doc_timestamp_in_worker(
            job_dir,
            &staged_name,
            byte_range,
            placeholder_bytes,
            &byte_range_digest_b64,
            &timestamp_token_der_b64,
            expected_nonce,
            &output_name,
        )
        .map(JobResult::DocTimestampFinalized)
        .map_err(|(code, message)| JobFailure::new(code, message)),
        JobCommand::ExtractLtvMaterial {
            content_generation,
            settings,
        } => crate::signature_signing::ltv_worker::extract_ltv_material_in_worker(
            snapshot_path,
            credential,
            authoritative_session_id,
            content_generation,
            &settings,
        )
        .map(JobResult::LtvMaterialExtracted)
        .map_err(|(code, message)| JobFailure::new(code, message)),
        JobCommand::MutatePdf {
            recipe,
            output_name,
        } => execute_mutate_pdf_command(job_dir, snapshot_path, credential, recipe, &output_name),
        JobCommand::MutatePdfStaged {
            recipe_input_name,
            output_name,
        } => {
            let recipe = load_staged_mutation_recipe(job_dir, &recipe_input_name)?;
            execute_mutate_pdf_command(job_dir, snapshot_path, credential, recipe, &output_name)
        }
        JobCommand::ValidateMutationOutput { output_name } => {
            let output_path = checked_existing_output_path(job_dir, &output_name)?;
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let expected_revision = crate::pdf_permissions::read_file_security_revision(
                pdfium.bindings(),
                snapshot_path,
                credential,
            )
            .map_err(|detail| {
                JobFailure::new(
                    "SESSION_MUTATION_VALIDATION_OPEN_FAILED",
                    format!("Kaynak snapshot güvenlik durumu okunamadı: {detail}"),
                )
            })?;
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &output_path,
                credential,
                expected_revision,
            )
            .map_err(|detail| {
                JobFailure::new("SESSION_MUTATION_VALIDATION_INVARIANT_FAILED", detail)
            })?;
            let document = pdfium
                .load_pdf_from_file(&output_path, credential)
                .map_err(|error| {
                    JobFailure::new(
                        "SESSION_MUTATION_VALIDATION_OPEN_FAILED",
                        format!("Mutation çıktısı PDFium ile yeniden açılamadı: {error}"),
                    )
                })?;
            if document.pages().is_empty() {
                return Err(JobFailure::new(
                    "SESSION_MUTATION_VALIDATION_INVARIANT_FAILED",
                    "Mutation çıktısı en az bir sayfa içermelidir",
                ));
            }
            Ok(JobResult::MutationValidated)
        }
        JobCommand::ValidateCopyOutput { output_name } => {
            let output_path = checked_existing_output_path(job_dir, &output_name)?;
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let document = pdfium
                .load_pdf_from_file(&output_path, None)
                .map_err(|error| {
                    JobFailure::new(
                        "SESSION_MUTATION_VALIDATION_OPEN_FAILED",
                        format!("Çıktı PDF PDFium ile yeniden açılamadı: {error}"),
                    )
                })?;
            if document.pages().is_empty() {
                return Err(JobFailure::new(
                    "SESSION_MUTATION_VALIDATION_INVARIANT_FAILED",
                    "Çıktı PDF en az bir sayfa içermelidir",
                ));
            }
            Ok(JobResult::MutationValidated)
        }
        JobCommand::SplitPdf { ranges } => {
            let (paths, report) = split_pdf(snapshot_path, credential, job_dir, &ranges)?;
            Ok(JobResult::SplitCopies { paths, report })
        }
        JobCommand::SplitPdfBySize { max_bytes } => {
            let (parts, report) = split_pdf_by_size(snapshot_path, credential, job_dir, max_bytes)?;
            Ok(JobResult::SplitBySizeCopies { parts, report })
        }
        JobCommand::MergePdf {
            additional_input_names,
            output_name,
        } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            let report = merge_pdf(
                snapshot_path,
                credential,
                job_dir,
                &additional_input_names,
                &output_path,
            )?;
            Ok(JobResult::MergedCopy {
                path: output_path,
                report,
            })
        }
        JobCommand::InspectReadingOrder => {
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let layout = crate::a11y_tagging::reading_order::inspect_snapshot(
                &pdfium,
                snapshot_path,
                credential,
            )
            .map_err(|message| JobFailure::new("SESSION_READING_ORDER_UNREADABLE", message))?;
            Ok(JobResult::ReadingOrder(layout))
        }
        JobCommand::InspectPageBoxes { request } => {
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let layout =
                crate::page_boxes::inspect_snapshot(&pdfium, snapshot_path, credential, &request)
                    .map_err(|message| JobFailure::new("SESSION_PAGE_BOXES_UNREADABLE", message))?;
            Ok(JobResult::PageBoxes(layout))
        }
        JobCommand::InspectPageLabels => {
            let ranges =
                crate::document_structure::labels::inspect_snapshot(snapshot_path, credential)
                    .map_err(|message| {
                        JobFailure::new("SESSION_PAGE_LABELS_UNREADABLE", message)
                    })?;
            Ok(JobResult::PageLabels(ranges))
        }
        JobCommand::ExportXfdf {
            include_comments,
            include_fields,
            file_name,
            output_name,
            format,
        } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            let bytes = crate::xfdf::export_snapshot_bytes(
                snapshot_path,
                credential,
                include_comments,
                include_fields,
                &file_name,
                format,
            )
            .map_err(|message| job_failed("SESSION_XFDF_EXPORT_FAILED", message))?;
            fs::write(&output_path, bytes).map_err(|error| {
                job_failed(
                    "SESSION_JOB_OUTPUT_WRITE_FAILED",
                    format!("XFDF/FDF yazılamadı: {error}"),
                )
            })?;
            Ok(JobResult::File(output_path))
        }
        JobCommand::ExtractEmbeddedImages { pages } => {
            if pages.len() > MAX_JOB_PAGES {
                return Err(job_failed(
                    "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
                    "Görsel çıkarma sayfa limiti aşıldı",
                ));
            }
            let output_dir = job_dir.join("worker-output-embedded-images");
            fs::create_dir(&output_dir).map_err(|error| {
                job_failed(
                    "SESSION_JOB_OUTPUT_WRITE_FAILED",
                    format!("Görsel çıkarma geçici dizini oluşturulamadı: {error}"),
                )
            })?;
            let files = with_document(snapshot_path, credential, |document| {
                crate::embedded_images::extract_images(document, &pages, &output_dir)
                    .map_err(|message| job_failed("SESSION_EMBEDDED_IMAGES_FAILED", message))
            })?;
            Ok(JobResult::Files(files))
        }
        JobCommand::SecurityCopy { op, output_name } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let report = crate::document_security::write_security_copy(
                pdfium.bindings(),
                snapshot_path,
                credential,
                &op,
                &output_path,
            )
            .map_err(|message| job_failed("SESSION_SECURITY_COPY_FAILED", message))?;
            Ok(JobResult::SecurityCopy {
                path: output_path,
                report,
            })
        }
        JobCommand::OptimizedCopy {
            settings,
            output_name,
        } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let report = crate::pdf_optimizer::write_optimized_copy(
                pdfium.bindings(),
                snapshot_path,
                credential,
                &settings,
                &output_path,
            )
            .map_err(|message| job_failed("SESSION_OPTIMIZE_FAILED", message))?;
            Ok(JobResult::OptimizedCopy {
                path: output_path,
                report,
            })
        }
        JobCommand::CompareDocuments {
            other_input_name,
            current_is_old,
            mode,
        } => {
            let other_path = checked_existing_output_path(job_dir, &other_input_name)?;
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let current = crate::pdf_engine::open_pdfium_doc(
                &pdfium,
                &snapshot_path.to_string_lossy(),
                credential,
            )
            .map_err(pdf_open_failed)?;
            let other = pdfium
                .load_pdf_from_file(&other_path, None)
                .map_err(|error| match error {
                    PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
                        job_failed(
                            "SESSION_JOB_COMPARE_INPUT_PASSWORD_REQUIRED",
                            "Seçilen PDF parola korumalı; parolalı bir belgeyle karşılaştırma yapılamaz",
                        )
                    }
                    error => job_failed(
                        "SESSION_JOB_COMPARE_INPUT_OPEN_FAILED",
                        format!("Seçilen PDF açılamadı: {error}"),
                    ),
                })?;
            let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
            let comparison = crate::compare::compare_documents(
                &pdfium,
                &current,
                &other,
                current_is_old,
                mode,
                || {
                    if marker.exists() {
                        Err(job_failed(
                            "SESSION_JOB_WORKER_CANCELLED",
                            "Belge karşılaştırma iptal edildi",
                        ))
                    } else {
                        Ok(())
                    }
                },
            )?;
            Ok(JobResult::Comparison(comparison))
        }
        JobCommand::ExportDocument {
            format,
            title,
            pages,
            output_name,
        } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let document = crate::pdf_engine::open_pdfium_doc(
                &pdfium,
                &snapshot_path.to_string_lossy(),
                credential,
            )
            .map_err(pdf_open_failed)?;
            let bytes = crate::document_export::export_document(
                &pdfium, &document, &pages, format, &title,
            )?;
            fs::write(&output_path, bytes).map_err(|error| {
                job_failed(
                    "SESSION_JOB_OUTPUT_WRITE_FAILED",
                    format!("Dışa aktarılan belge yazılamadı: {error}"),
                )
            })?;
            Ok(JobResult::File(output_path))
        }
        JobCommand::ExportNotesMarkdown {
            header,
            output_name,
        } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
            let markdown =
                crate::notes_export::export_snapshot(snapshot_path, credential, &header, || {
                    if marker.exists() {
                        Err(job_failed(
                            "SESSION_JOB_WORKER_CANCELLED",
                            "Not dışa aktarma iptal edildi",
                        ))
                    } else {
                        Ok(())
                    }
                })?;
            // Empty documents fail above, so no file is ever written for them.
            fs::write(&output_path, markdown).map_err(|error| {
                job_failed(
                    "SESSION_JOB_OUTPUT_WRITE_FAILED",
                    format!("Not dosyası yazılamadı: {error}"),
                )
            })?;
            Ok(JobResult::File(output_path))
        }
        JobCommand::DetectScannedPages => {
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let document = crate::pdf_engine::open_pdfium_doc(
                &pdfium,
                &snapshot_path.to_string_lossy(),
                credential,
            )
            .map_err(pdf_open_failed)?;
            let page_count = usize::from(document.pages().len());
            if page_count > MAX_JOB_PAGES {
                return Err(job_failed(
                    "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
                    "Taranmış sayfa tespiti sayfa limiti aşıldı",
                ));
            }
            let bindings = pdfium.bindings();
            let mut flags = Vec::with_capacity(page_count);
            for page in document.pages().iter() {
                let handle = bindings.get_handle_from_page(&page);
                flags.push(crate::ocr_detection::classify_page(bindings, handle).is_scanned());
            }
            Ok(JobResult::ScannedPages(flags))
        }
        JobCommand::PlanSearchableCopy { pages } => {
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            crate::searchable_pdf::plan(
                pdfium.bindings(),
                snapshot_path,
                credential,
                pages.as_deref(),
            )
            .map(JobResult::SearchablePlan)
            .map_err(|failure| job_failed(failure.code, failure.message))
        }
        JobCommand::SearchableCopy { pages, output_name } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            if pages.len() > crate::searchable_pdf::MAX_SEARCHABLE_PAGES {
                return Err(job_failed(
                    "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
                    "Aranabilir kopya sayfa limiti aşıldı",
                ));
            }
            let mut inputs = Vec::with_capacity(pages.len());
            let mut total_words = 0usize;
            for page in pages {
                let tsv_path = checked_existing_output_path(job_dir, &page.tsv_name)?;
                let words = crate::ocr::read_tsv_layout_words(&tsv_path)
                    .map_err(|(code, message)| job_failed(code, message))?;
                total_words += words.len();
                if total_words > crate::searchable_pdf::MAX_SEARCHABLE_WORDS {
                    return Err(job_failed(
                        "OCR_OUTPUT_TOO_LARGE",
                        format!(
                            "OCR çıktısı toplam {} kelime sınırını aşıyor",
                            crate::searchable_pdf::MAX_SEARCHABLE_WORDS
                        ),
                    ));
                }
                inputs.push(crate::searchable_pdf::PageWords {
                    page_index: page.page_index,
                    bitmap_width: page.bitmap_width,
                    bitmap_height: page.bitmap_height,
                    words,
                });
            }
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let report = crate::searchable_pdf::write_searchable_copy(
                &pdfium,
                snapshot_path,
                credential,
                &inputs,
                &output_path,
            )
            .map_err(|failure| job_failed(failure.code, failure.message))?;
            Ok(JobResult::SearchableCopy {
                path: output_path,
                report,
            })
        }
        JobCommand::RenderOcrPage {
            page_index,
            output_name,
            scale,
        } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            with_document(snapshot_path, credential, |document| {
                let page = get_page(document, page_index)?;
                let target_width =
                    checked_ocr_render_width(page.width().value, page.height().value, scale)?;
                let bitmap = page
                    .render_with_config(&PdfRenderConfig::new().set_target_width(target_width))
                    .map_err(|_| {
                        job_failed("SESSION_JOB_RENDER_FAILED", "OCR sayfası render edilemedi")
                    })?;
                bitmap
                    .as_image()
                    .save_with_format(&output_path, image::ImageFormat::Png)
                    .map_err(|error| {
                        JobFailure::new(
                            "SESSION_JOB_OUTPUT_WRITE_FAILED",
                            format!("OCR hazırlık çıktısı yazılamadı: {error}"),
                        )
                    })?;
                Ok(JobResult::File(output_path))
            })
        }
        JobCommand::ExtractText { pages, format } => {
            let text = extract_text(snapshot_path, credential, pages.as_deref(), &format)?;
            Ok(JobResult::Text(text))
        }
        JobCommand::ExtractPagesText { pages } => {
            let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
            let extracted = extract_pages_text(
                snapshot_path,
                credential,
                &pages,
                MAX_JOB_PAGES,
                MAX_JOB_TEXT_CHARS,
                MAX_JOB_TEXT_BYTES,
                || {
                    if marker.exists() {
                        Err(job_failed(
                            "SESSION_JOB_WORKER_CANCELLED",
                            "Sayfa metin çıkarma iptal edildi",
                        ))
                    } else {
                        Ok(())
                    }
                },
            )?;
            Ok(JobResult::ExtractedPagesText(extracted))
        }
        JobCommand::ExtractSemanticText => with_document(snapshot_path, credential, |document| {
            let mut page_texts = Vec::new();
            let mut total_chars = 0usize;
            let mut total_bytes = 0usize;
            for (page_index, page) in document.pages().iter().enumerate() {
                if page_texts.len() >= MAX_JOB_PAGES {
                    return Err(job_failed(
                        "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
                        "Semantic extraction sayfa limiti aşıldı",
                    ));
                }
                let text = page
                    .text()
                    .map(|text| crate::worker::pdfium::full_page_text(&text))
                    .unwrap_or_default();
                accumulate_semantic_text_budget(
                    &mut total_chars,
                    &mut total_bytes,
                    &text,
                    MAX_JOB_TEXT_CHARS,
                    MAX_JOB_TEXT_BYTES,
                )?;
                page_texts.push(JobPageText {
                    page_index: page_index as u32,
                    text,
                });
            }
            Ok(JobResult::PageTexts(page_texts))
        }),
        JobCommand::ExportPagesAsImages { pages, format, dpi } => {
            if pages.len() > MAX_JOB_PAGES {
                return Err(job_failed(
                    "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
                    "Image export sayfa limiti aşıldı",
                ));
            }
            let output_dir = job_dir.join("worker-output-images");
            fs::create_dir(&output_dir).map_err(|error| {
                JobFailure::new(
                    "SESSION_JOB_OUTPUT_WRITE_FAILED",
                    format!("Image export geçici dizini oluşturulamadı: {error}"),
                )
            })?;
            let paths = crate::export::export_pages_as_images_with_password(
                snapshot_path.to_string_lossy().to_string(),
                pages,
                output_dir.to_string_lossy().to_string(),
                format,
                dpi,
                credential.map(str::to_string),
                None,
            )
            .map_err(operation_failure)?;
            Ok(JobResult::Files(
                paths.into_iter().map(PathBuf::from).collect(),
            ))
        }
        JobCommand::PreparePrint {
            pages,
            layout: Some(layout),
            output_name,
        } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
            let pages = match pages.filter(|pages| !pages.is_empty()) {
                Some(pages) => pages.into_iter().map(|page| page as usize).collect(),
                None => {
                    let document = crate::pdf_engine::open_pdfium_doc(
                        &pdfium,
                        &snapshot_path.to_string_lossy(),
                        credential,
                    )
                    .map_err(pdf_open_failed)?;
                    (0..usize::from(document.pages().len())).collect()
                }
            };
            crate::print_imposition::impose(
                pdfium.bindings(),
                snapshot_path,
                credential,
                &layout.settings(pages)?,
                &output_path,
            )?;
            Ok(JobResult::File(output_path))
        }
        JobCommand::PreparePrint {
            pages,
            layout: None,
            output_name,
        } => {
            let output_path = checked_output_path(job_dir, &output_name)?;
            prepare_print_pdf(snapshot_path, credential, pages.as_deref(), &output_path)?;
            Ok(JobResult::File(output_path))
        }
        JobCommand::InspectPrintResources {
            content_generation,
            physical_page_index,
            request_id,
        } => {
            let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
            let report = crate::prepress::inspect_print_resources(
                snapshot_path.to_string_lossy().to_string(),
                credential.map(str::to_string),
                PrepressResultIdentity {
                    session_id: authoritative_session_id.to_string(),
                    content_generation,
                    physical_page_index,
                    request_id,
                    methodology_version: crate::prepress::PRINT_INSPECTION_VERSION.to_string(),
                },
                crate::prepress::PrepressCancellation::marker(&marker),
            )
            .map_err(operation_failure)?;
            Ok(JobResult::PrintResourceInspection(report))
        }
        JobCommand::CheckPdfXReadiness {
            content_generation,
            request_id,
            target,
        } => {
            let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
            let report = crate::pdf_x_readiness::check_snapshot(
                snapshot_path,
                credential,
                &target,
                crate::pdf_x_readiness::ReadinessIdentity {
                    session_id: authoritative_session_id.to_string(),
                    content_generation,
                    request_id,
                },
                crate::prepress::PrepressCancellation::marker(&marker),
            )
            .map_err(operation_failure)?;
            Ok(JobResult::PdfXReadiness(report))
        }
        JobCommand::GenerateRgbDerivedCoveragePreview {
            content_generation,
            physical_page_index,
            request_id,
            threshold_percent,
            scale,
        } => {
            let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
            let result = crate::prepress::generate_rgb_derived_coverage_preview(
                snapshot_path.to_string_lossy().to_string(),
                credential.map(str::to_string),
                PrepressResultIdentity {
                    session_id: authoritative_session_id.to_string(),
                    content_generation,
                    physical_page_index,
                    request_id,
                    methodology_version: crate::prepress::RGB_PREVIEW_METHODOLOGY_VERSION
                        .to_string(),
                },
                threshold_percent,
                scale,
                crate::prepress::PrepressCancellation::marker(&marker),
            )
            .map_err(operation_failure)?;
            Ok(JobResult::RgbDerivedCoveragePreview(result))
        }
        JobCommand::GenerateRgbDerivedProcessPreview {
            content_generation,
            physical_page_index,
            request_id,
            scale,
        } => {
            let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
            let result = crate::prepress::generate_rgb_derived_process_preview(
                snapshot_path.to_string_lossy().to_string(),
                credential.map(str::to_string),
                PrepressResultIdentity {
                    session_id: authoritative_session_id.to_string(),
                    content_generation,
                    physical_page_index,
                    request_id,
                    methodology_version: crate::prepress::RGB_PREVIEW_METHODOLOGY_VERSION
                        .to_string(),
                },
                scale,
                crate::prepress::PrepressCancellation::marker(&marker),
            )
            .map_err(operation_failure)?;
            Ok(JobResult::RgbDerivedProcessPreview(result))
        }
        JobCommand::ScanSensitiveData { patterns } => {
            let report =
                crate::redaction::scan_sensitive_file(snapshot_path, credential, &patterns)
                    .map_err(operation_failure)?;
            Ok(JobResult::SensitiveReport(report))
        }
        JobCommand::PlanSecureRedaction {
            content_generation,
            policy,
            acknowledgements,
            regions,
        } => {
            let plan = crate::secure_redaction_inspection::inspect_and_plan_secure_redaction(
                snapshot_path,
                credential,
                content_generation,
                policy,
                acknowledgements,
                regions,
            )
            .map_err(operation_failure)?;
            Ok(JobResult::SecureRedactionPlan(plan))
        }
        JobCommand::ApplySecureRedaction {
            content_generation,
            policy,
            acknowledgements,
            regions,
            expected_input_digest,
            expected_plan_digest,
            output_name,
        } => execute_secure_redaction_transform(SecureRedactionTransformJobArgs {
            job_dir,
            snapshot_path,
            credential,
            job_id: authoritative_job_id,
            session_id: authoritative_session_id,
            content_generation,
            policy,
            acknowledgements,
            regions,
            expected_input_digest: &expected_input_digest,
            expected_plan_digest: &expected_plan_digest,
            output_name: &output_name,
        })
        .map(JobResult::SecureRedactionTransform),
        JobCommand::VerifySecureRedaction {
            content_generation,
            policy,
            acknowledgements,
            regions,
            transform_report,
        } => crate::secure_redaction_verifier::verify_secure_redaction(
            crate::secure_redaction_verifier::SecureRedactionVerificationArgs {
                job_dir,
                snapshot_path,
                credential,
                job_id: authoritative_job_id,
                session_id: authoritative_session_id,
                content_generation,
                policy,
                acknowledgements,
                regions,
                transform_report,
            },
        )
        .map(JobResult::SecureRedactionVerification)
        .map_err(operation_failure),
        JobCommand::InspectDocumentSanitization {
            schema_version,
            policy_schema_version,
            inspection_profile,
            #[cfg(feature = "sanitization-test-support")]
            test_behavior,
        } => {
            #[cfg(not(feature = "sanitization-test-support"))]
            let inspection = crate::sanitization_inspection::inspect_snapshot(
                snapshot_path,
                credential,
                &schema_version,
                &policy_schema_version,
                &inspection_profile,
            );
            #[cfg(feature = "sanitization-test-support")]
            let inspection = crate::sanitization_inspection::inspect_snapshot_with_test_behavior(
                snapshot_path,
                credential,
                &schema_version,
                &policy_schema_version,
                &inspection_profile,
                test_behavior,
            );
            inspection
                .map(JobResult::SanitizationInspection)
                .map_err(operation_failure)
        }
        JobCommand::SanitizePdf {
            content_generation,
            policy,
            expected_input_digest,
            expected_inspection_digest,
            output_name,
            #[cfg(feature = "sanitization-test-support")]
            test_behavior,
        } => crate::sanitization_transform::execute_transform(
            crate::sanitization_transform::SanitizationTransformExecutionArgs {
                job_dir,
                snapshot_path,
                credential,
                content_generation,
                policy,
                expected_input_digest: &expected_input_digest,
                expected_inspection_digest: &expected_inspection_digest,
                output_name: &output_name,
                #[cfg(feature = "sanitization-test-support")]
                test_behavior,
            },
        )
        .map(JobResult::SanitizationTransform),
        JobCommand::VerifySanitizedPdf {
            content_generation,
            policy,
            expected_input_digest,
            expected_transform_digest,
            transform_report,
            output_name,
            #[cfg(feature = "sanitization-test-support")]
            test_behavior,
        } => crate::sanitization_verifier::verify_sanitized_pdf(
            job_dir,
            content_generation,
            policy,
            &expected_input_digest,
            &expected_transform_digest,
            transform_report,
            &output_name,
            #[cfg(feature = "sanitization-test-support")]
            test_behavior,
        )
        .map(JobResult::SanitizationVerification)
        .map_err(operation_failure),
    }
}

struct SecureRedactionTransformJobArgs<'a> {
    pub job_dir: &'a Path,
    pub snapshot_path: &'a Path,
    pub credential: Option<&'a str>,
    pub job_id: &'a str,
    pub session_id: &'a str,
    pub content_generation: u64,
    pub policy: crate::secure_redaction::SecureRedactionPolicy,
    pub acknowledgements: crate::secure_redaction::RedactionAcknowledgements,
    pub regions: Vec<crate::secure_redaction::RedactionRegionInput>,
    pub expected_input_digest: &'a str,
    pub expected_plan_digest: &'a str,
    pub output_name: &'a str,
}

fn execute_secure_redaction_transform(
    args: SecureRedactionTransformJobArgs<'_>,
) -> Result<crate::secure_redaction::SecureRedactionTransformReport, JobFailure> {
    let SecureRedactionTransformJobArgs {
        job_dir,
        snapshot_path,
        credential,
        job_id,
        session_id,
        content_generation,
        policy,
        acknowledgements,
        regions,
        expected_input_digest,
        expected_plan_digest,
        output_name,
    } = args;
    use crate::secure_redaction::{
        evaluate_secure_redaction_rebuild_geometry, make_redaction_error, PageRedactionStrategy,
        SecureRedactionErrorCode, SecureRedactionTransformEvidence, TransformPageFeatureLoss,
        TransformRasterPageEvidence, MAX_SECURE_REDACTION_OUTPUT_BYTES, REDACTION_SCHEMA_VERSION,
    };

    if output_name != SECURE_REDACTION_TRANSFORM_OUTPUT_NAME {
        return Err(job_failed(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            "Secure redaction output adı sabit internal artifact adı olmalıdır",
        ));
    }
    crate::secure_redaction::validate_sha256_digest(expected_input_digest, "expected_input_digest")
        .map_err(operation_failure)?;
    crate::secure_redaction::validate_sha256_digest(expected_plan_digest, "expected_plan_digest")
        .map_err(operation_failure)?;

    // The digest is taken again from the immutable physical snapshot immediately before opening it.
    let actual_input_digest = crate::document_io::sha256_file(snapshot_path).map_err(|error| {
        operation_failure(make_redaction_error(
            SecureRedactionErrorCode::RedactionPlanStale,
            format!("Snapshot SHA-256 digest hesaplanamadı: {error}"),
        ))
    })?;
    if actual_input_digest != expected_input_digest {
        return Err(operation_failure(make_redaction_error(
            SecureRedactionErrorCode::RedactionPlanStale,
            "Immutable snapshot digest expected_input_digest ile eşleşmedi",
        )));
    }

    let plan = crate::secure_redaction_inspection::inspect_and_plan_secure_redaction(
        snapshot_path,
        credential,
        content_generation,
        policy,
        acknowledgements,
        regions,
    )
    .map_err(operation_failure)?;
    crate::secure_redaction::validate_secure_redaction_plan(&plan).map_err(operation_failure)?;
    if !plan.executable || !plan.ready_for_execution || !plan.blockers.is_empty() {
        return Err(operation_failure(make_redaction_error(
            SecureRedactionErrorCode::RedactionBlockedDocumentFeature,
            "Re-inspected secure-redaction plan is not ready for execution",
        )));
    }
    if plan.plan_digest != expected_plan_digest {
        return Err(operation_failure(make_redaction_error(
            SecureRedactionErrorCode::RedactionPlanDigestMismatch,
            "Re-inspected secure-redaction plan digest expected_plan_digest ile eşleşmedi",
        )));
    }

    for page_plan in &plan.page_plans {
        if page_plan.strategy == PageRedactionStrategy::RasterizePage {
            evaluate_secure_redaction_rebuild_geometry(&page_plan.geometry)
                .map_err(operation_failure)?;
        }
    }

    let final_path = secure_redaction_output_path(job_dir)?;
    let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
    let source =
        crate::pdf_engine::open_pdfium_doc(&pdfium, &snapshot_path.to_string_lossy(), credential)
            .map_err(pdf_open_failed)?;
    // Read-only structural view of the same digest-checked snapshot, loaded exactly as the
    // planner loads it: source-page geometry is validated with the planner's page-tree
    // inheritance rules, which PDFium's box getters do not apply.
    let source_structure = lopdf::Document::load(snapshot_path).ok();
    let mut output = pdfium.create_new_pdf().map_err(|error| {
        job_failed(
            "SESSION_JOB_PDF_WRITE_FAILED",
            format!("Yeni PDF oluşturulamadı: {error}"),
        )
    })?;

    let mut affected_pages = Vec::new();
    let mut unaffected_pages = Vec::new();
    let mut raster_geometry = Vec::new();
    let mut page_feature_losses = Vec::new();
    let mut applied_regions = Vec::new();

    for page_plan in &plan.page_plans {
        let source_index = u16::try_from(page_plan.page_index).map_err(|_| {
            job_failed(
                "REDACTION_RESOURCE_LIMIT_EXCEEDED",
                "Page index PDFium limitini aşıyor",
            )
        })?;
        match page_plan.strategy {
            PageRedactionStrategy::ImportUnaffectedPage => {
                let destination = output.pages().len();
                output
                    .pages_mut()
                    .copy_page_from_document(&source, source_index, destination)
                    .map_err(|error| {
                        job_failed(
                            "SESSION_JOB_PDF_WRITE_FAILED",
                            format!("Unaffected page import failed: {error}"),
                        )
                    })?;
                unaffected_pages.push(page_plan.page_index);
            }
            PageRedactionStrategy::RasterizePage => {
                let source_page = source.pages().get(source_index).map_err(|error| {
                    job_failed(
                        "SESSION_JOB_PDF_OPEN_FAILED",
                        format!("Affected source page could not be loaded: {error}"),
                    )
                })?;
                let payload =
                    crate::secure_redaction_raster::build_lossless_raster_payload_for_page(
                        &plan,
                        &source,
                        source_structure.as_ref(),
                        page_plan.page_index,
                        None,
                    )
                    .map_err(operation_failure)?;
                let image =
                    image::RgbaImage::from_raw(payload.width, payload.height, payload.pixels)
                        .ok_or_else(|| {
                            job_failed(
                                "REDACTION_RESOURCE_LIMIT_EXCEEDED",
                                "Lossless RGBA payload length is invalid",
                            )
                        })?;
                let dynamic = image::DynamicImage::ImageRgba8(image);
                let size = PdfPagePaperSize::Custom(
                    PdfPoints::new(page_plan.geometry.media_box.width as f32),
                    PdfPoints::new(page_plan.geometry.media_box.height as f32),
                );
                let mut page = output
                    .pages_mut()
                    .create_page_at_end(size)
                    .map_err(|error| {
                        job_failed(
                            "SESSION_JOB_PDF_WRITE_FAILED",
                            format!("Raster output page could not be created: {error}"),
                        )
                    })?;
                apply_rebuilt_page_geometry(&mut page, &page_plan.geometry)?;
                let placement = crate::secure_redaction_raster::raster_image_placement_matrix(
                    &source_page,
                    &page_plan.geometry,
                    payload.width,
                    payload.height,
                )
                .map_err(operation_failure)?;
                let mut image_object = page
                    .objects_mut()
                    .create_image_object(PdfPoints::ZERO, PdfPoints::ZERO, &dynamic, None, None)
                    .map_err(|error| {
                        job_failed(
                            "SESSION_JOB_PDF_WRITE_FAILED",
                            format!("Lossless image insertion failed: {error}"),
                        )
                    })?;
                image_object.reset_matrix(placement).map_err(|error| {
                    job_failed(
                        "SESSION_JOB_PDF_WRITE_FAILED",
                        format!("Lossless image placement failed: {error}"),
                    )
                })?;
                page.regenerate_content().map_err(|error| {
                    job_failed(
                        "SESSION_JOB_PDF_WRITE_FAILED",
                        format!("Raster page content generation failed: {error}"),
                    )
                })?;
                affected_pages.push(page_plan.page_index);
                raster_geometry.push(TransformRasterPageEvidence {
                    page_index: page_plan.page_index,
                    width: payload.width,
                    height: payload.height,
                    dpi: plan.policy.raster_dpi,
                });
                applied_regions.extend(page_plan.canonical_regions.clone());
            }
        }
        page_feature_losses.push(TransformPageFeatureLoss {
            page_index: page_plan.page_index,
            feature_losses: page_plan.feature_losses.clone(),
        });
    }

    let staging = NamedTempFile::new_in(job_dir).map_err(|error| {
        job_failed(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!("Secure transform staging file oluşturulamadı: {error}"),
        )
    })?;
    output.save_to_file(staging.path()).map_err(|error| {
        job_failed(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!("Secure transform full save başarısız: {error}"),
        )
    })?;
    // Setter success is not sufficient: reopen the serialized artifact and
    // compare each rebuilt page against the canonical plan before promotion.
    let reopened =
        crate::pdf_engine::open_pdfium_doc(&pdfium, &staging.path().to_string_lossy(), None)
            .map_err(pdf_open_failed)?;
    for (output_index, page_plan) in plan.page_plans.iter().enumerate() {
        if page_plan.strategy != PageRedactionStrategy::RasterizePage {
            continue;
        }
        let reopened_page = reopened.pages().get(output_index as u16).map_err(|error| {
            job_failed(
                "SESSION_JOB_PDF_OPEN_FAILED",
                format!("Saved affected page could not be reopened: {error}"),
            )
        })?;
        crate::secure_redaction_raster::validate_pdfium_page_geometry(
            &reopened_page,
            &page_plan.geometry,
            page_plan.page_index,
        )
        .map_err(operation_failure)?;
    }
    staging.as_file().sync_all().map_err(|error| {
        job_failed(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!("Secure transform staging flush başarısız: {error}"),
        )
    })?;
    let output_size_bytes = staging
        .as_file()
        .metadata()
        .map_err(|error| {
            job_failed(
                "SESSION_JOB_OUTPUT_READ_FAILED",
                format!("Secure transform staging metadata okunamadı: {error}"),
            )
        })?
        .len();
    if output_size_bytes > MAX_SECURE_REDACTION_OUTPUT_BYTES {
        return Err(operation_failure(make_redaction_error(
            SecureRedactionErrorCode::RedactionResourceLimitExceeded,
            format!(
                "Secure transform staging artifact size ({output_size_bytes}) exceeds limit ({MAX_SECURE_REDACTION_OUTPUT_BYTES})"
            ),
        )));
    }
    let output_digest = crate::document_io::sha256_file(staging.path()).map_err(|error| {
        job_failed(
            "SESSION_JOB_OUTPUT_READ_FAILED",
            format!("Secure transform output digest hesaplanamadı: {error}"),
        )
    })?;
    staging.persist_noclobber(&final_path).map_err(|error| {
        job_failed(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!(
                "Secure transform artifact promote başarısız: {}",
                error.error
            ),
        )
    })?;

    let report = crate::secure_redaction::SecureRedactionTransformReport {
        schema_version: REDACTION_SCHEMA_VERSION.to_string(),
        job_id: job_id.to_string(),
        session_id: session_id.to_string(),
        input_digest: actual_input_digest,
        plan_digest: plan.plan_digest,
        output_relative_name: SECURE_REDACTION_TRANSFORM_OUTPUT_NAME.to_string(),
        output_digest,
        output_size_bytes,
        page_count: plan.page_plans.len() as u32,
        affected_pages,
        unaffected_pages,
        raster_dpi: plan.policy.raster_dpi,
        applied_canonical_regions: applied_regions,
        affected_page_raster_geometry: raster_geometry,
        page_feature_losses,
        background_policy: "opaque_white_v1".to_string(),
        warnings: plan.warnings.clone(),
        transform_evidence: SecureRedactionTransformEvidence {
            new_document_constructed: true,
            affected_pages_rasterized: true,
            affected_page_original_objects_not_imported: true,
            unaffected_pages_imported: true,
            full_rewrite_used: true,
            incremental_save_not_used: true,
            opaque_white_background_policy: true,
            lossless_raster_path: true,
            output_digest_calculated: true,
        },
        status: "transformed_unverified".to_string(),
    };
    crate::secure_redaction::validate_transform_report(&report).map_err(operation_failure)?;
    Ok(report)
}

fn secure_redaction_output_path(job_dir: &Path) -> Result<PathBuf, JobFailure> {
    let job_meta = fs::symlink_metadata(job_dir).map_err(|error| {
        job_failed(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            format!("Job directory doğrulanamadı: {error}"),
        )
    })?;
    if !job_meta.file_type().is_dir() || job_meta.file_type().is_symlink() {
        return Err(job_failed(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            "Secure transform job directory güvenli bir dizin değil",
        ));
    }
    let path = job_dir.join(SECURE_REDACTION_TRANSFORM_OUTPUT_NAME);
    if fs::symlink_metadata(&path).is_ok() {
        return Err(job_failed(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            "Secure transform artifact zaten mevcut veya güvenli olmayan bir dosya tipi",
        ));
    }
    Ok(path)
}

fn pdf_rect_from_canonical(rect: &crate::secure_redaction::PdfPointRect) -> PdfRect {
    PdfRect::new_from_values(
        rect.bottom as f32,
        rect.left as f32,
        (rect.bottom + rect.height) as f32,
        (rect.left + rect.width) as f32,
    )
}

fn apply_rebuilt_page_geometry(
    page: &mut PdfPage<'_>,
    geometry: &crate::secure_redaction::CanonicalPageGeometry,
) -> Result<(), JobFailure> {
    let boundaries = page.boundaries_mut();
    boundaries
        .set_media(pdf_rect_from_canonical(&geometry.media_box))
        .map_err(|error| {
            job_failed(
                "SESSION_JOB_PDF_WRITE_FAILED",
                format!("MediaBox rebuild failed: {error}"),
            )
        })?;
    if let Some(crop) = &geometry.crop_box {
        boundaries
            .set_crop(pdf_rect_from_canonical(crop))
            .map_err(|error| {
                job_failed(
                    "SESSION_JOB_PDF_WRITE_FAILED",
                    format!("CropBox rebuild failed: {error}"),
                )
            })?;
    }
    if let Some(trim) = &geometry.trim_box {
        boundaries
            .set_trim(pdf_rect_from_canonical(trim))
            .map_err(|error| {
                job_failed(
                    "SESSION_JOB_PDF_WRITE_FAILED",
                    format!("TrimBox rebuild failed: {error}"),
                )
            })?;
    }
    if let Some(bleed) = &geometry.bleed_box {
        boundaries
            .set_bleed(pdf_rect_from_canonical(bleed))
            .map_err(|error| {
                job_failed(
                    "SESSION_JOB_PDF_WRITE_FAILED",
                    format!("BleedBox rebuild failed: {error}"),
                )
            })?;
    }
    if let Some(art) = &geometry.art_box {
        boundaries
            .set_art(pdf_rect_from_canonical(art))
            .map_err(|error| {
                job_failed(
                    "SESSION_JOB_PDF_WRITE_FAILED",
                    format!("ArtBox rebuild failed: {error}"),
                )
            })?;
    }
    let rotation = match geometry.rotation {
        crate::secure_redaction::PageRotation::Deg0 => PdfPageRenderRotation::None,
        crate::secure_redaction::PageRotation::Deg90 => PdfPageRenderRotation::Degrees90,
        crate::secure_redaction::PageRotation::Deg180 => PdfPageRenderRotation::Degrees180,
        crate::secure_redaction::PageRotation::Deg270 => PdfPageRenderRotation::Degrees270,
    };
    page.set_rotation(rotation);
    Ok(())
}

fn execute_mutation(
    snapshot_path: &Path,
    credential: Option<&str>,
    output_path: &Path,
    recipe: MutationRecipe,
) -> Result<(), JobFailure> {
    let snapshot = snapshot_path.to_string_lossy().to_string();
    let output = output_path.to_string_lossy().to_string();
    let password = credential.map(str::to_string);
    let report = match recipe {
        MutationRecipe::ReorderPages { page_order } => {
            crate::manipulation::reorder_pdf_to_target_report(
                snapshot,
                page_order,
                output,
                password,
                crate::manipulation::ReorderMode::FullPermutation,
            )
        }
        MutationRecipe::ExtractPages { page_order } => {
            crate::manipulation::reorder_pdf_to_target_report(
                snapshot,
                page_order,
                output,
                password,
                crate::manipulation::ReorderMode::OrderedSubset,
            )
        }
        MutationRecipe::RotatePage {
            page_index,
            degrees,
        } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::manipulation::rotate_page_report(output, page_index, degrees, password)
        }
        MutationRecipe::DeletePages { page_indices } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::manipulation::delete_pages_report(output, page_indices, password)
        }
        MutationRecipe::InsertBlankPage {
            at_index,
            width,
            height,
        } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::manipulation::insert_blank_page_report(output, at_index, width, height, password)
        }
        MutationRecipe::AddAnnotation {
            page_index,
            annot_type,
            normalized_rect,
            ink_strokes,
            color,
            contents,
            options,
        } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::annotations::add_annotation_with_options_report(
                output,
                page_index,
                annot_type,
                normalized_rect,
                ink_strokes,
                color,
                contents,
                options.map(|boxed| *boxed),
                password,
            )
        }
        MutationRecipe::AddAnnotationReply {
            page_index,
            parent_annot_id,
            contents,
            author,
        } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::annotations::add_annotation_reply_report(
                output,
                page_index,
                parent_annot_id,
                contents,
                author,
                password,
            )
        }
        MutationRecipe::DeleteAnnotation {
            page_index,
            annot_id,
        } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::annotations::delete_annotation_report(output, page_index, annot_id, password)
        }
        MutationRecipe::FillFormFields { edits } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::forms::fill::fill_form_fields_report(output, edits, password)
        }
        MutationRecipe::ResetFormFields { pages } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::forms::reset::reset_form_fields_report(output, pages, password)
                .map(|(report, _)| report)
                .map_err(|error| {
                    error.io.map(|io| *io).unwrap_or_else(|| {
                        crate::document_io::DocumentIoError::new(
                            "reset_form_fields",
                            crate::document_io::DocumentIoStage::Preflight,
                            crate::document_io::CommitState::Prepared,
                            error.detail,
                        )
                    })
                })
        }
        MutationRecipe::FlattenFormFields { pages } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::forms::flatten::flatten_form_fields_report(output, pages, password)
                .map(|(report, _)| report)
                .map_err(|error| {
                    error.io.map(|io| *io).unwrap_or_else(|| {
                        crate::document_io::DocumentIoError::new(
                            "flatten_form_fields",
                            crate::document_io::DocumentIoStage::Preflight,
                            crate::document_io::CommitState::Prepared,
                            error.detail,
                        )
                    })
                })
        }
        MutationRecipe::AuthorFormFields { ops } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::forms::author::author_form_fields_report(output, ops, password)
        }
        MutationRecipe::DetectFormFields { pages } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::forms::author::detect_form_fields_report(output, pages, password)
        }
        MutationRecipe::ImportPages {
            source_path,
            source_pages,
            at_index,
            replace_count,
            ..
        } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::manipulation::import_pages_report(
                output,
                source_path,
                source_pages,
                at_index,
                replace_count,
                password,
            )
        }
        MutationRecipe::ImportXfdf { xfdf, .. } => {
            let xfdf =
                xfdf.ok_or_else(|| job_failed("SESSION_XFDF_INVALID", "XFDF girdisi bulunamadı"))?;
            copy_mutation_input(snapshot_path, output_path)?;
            crate::xfdf::import_report_with_summary(output, xfdf, password)
                .map(|(report, _)| report)
        }
        MutationRecipe::SetMetadata { metadata } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::document_structure::metadata::set_metadata_report(output, metadata, password)
        }
        MutationRecipe::SetPageLabels { ranges } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::document_structure::labels::set_page_labels_report(output, ranges, password)
        }
        MutationRecipe::SetOutline { tree } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::document_structure::outline::set_outline_report(output, tree, password)
        }
        MutationRecipe::PageMarks { op, pages } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::page_marks::add_page_marks_report(output, op, pages, password)
        }
        MutationRecipe::AutoTag { request } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::a11y_tagging::auto_tag_report(output, request, password)
        }
        MutationRecipe::SetReadingOrder { edit } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::a11y_tagging::reading_order::set_reading_order_report(output, edit, password)
        }
        MutationRecipe::SetPageBoxes { edit } => {
            copy_mutation_input(snapshot_path, output_path)?;
            crate::page_boxes::set_page_boxes_report(output, edit, password)
        }
    };
    report.map(|_| ()).map_err(|error| {
        JobFailure::new(
            "SESSION_MUTATION_WORKER_FAILED",
            format!("Mutation worker işlemi başarısız: {error}"),
        )
    })
}

fn copy_mutation_input(snapshot_path: &Path, output_path: &Path) -> Result<(), JobFailure> {
    fs::copy(snapshot_path, output_path).map_err(|error| {
        JobFailure::new(
            "SESSION_MUTATION_OUTPUT_WRITE_FAILED",
            format!("Mutation snapshot çıktıya kopyalanamadı: {error}"),
        )
    })?;
    Ok(())
}

/// Output file name of the `range_index`-th split range starting at `start`.
pub(crate) fn split_output_file_name(range_index: usize, start: u32) -> String {
    format!("split_{range_index}_{start}.pdf")
}

fn split_pdf(
    snapshot_path: &Path,
    credential: Option<&str>,
    job_dir: &Path,
    ranges: &[(u32, u32)],
) -> Result<(Vec<PathBuf>, crate::copy_jobs::CopySignatureReport), JobFailure> {
    if ranges.is_empty() || ranges.len() > MAX_JOB_PAGES {
        return Err(job_failed(
            "SESSION_JOB_INVALID_SPLIT_RANGES",
            "Split range listesi boş veya sınırın üzerinde",
        ));
    }
    let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
    let document =
        crate::pdf_engine::open_pdfium_doc(&pdfium, &snapshot_path.to_string_lossy(), credential)
            .map_err(pdf_open_failed)?;
    let page_count = u32::from(document.pages().len());
    // Only pages are copied: the signature fields' AcroForm and the signed bytes
    // stay behind, so no output carries a valid signature of the snapshot.
    let report = crate::copy_jobs::CopySignatureReport {
        signatures_invalidated: crate::signature_verification::discovery::copy_loses_signatures(
            pdfium.bindings(),
            snapshot_path,
            credential,
        ),
    };
    let mut outputs = Vec::with_capacity(ranges.len());
    for (range_index, &(start, end)) in ranges.iter().enumerate() {
        if start > end || end >= page_count {
            return Err(job_failed(
                "SESSION_JOB_INVALID_SPLIT_RANGES",
                format!("Split range aralık dışında: {start}..={end}, sayfa={page_count}"),
            ));
        }
        let output_path =
            checked_output_path(job_dir, &split_output_file_name(range_index, start))?;
        save_pdf_page_range(&pdfium, &document, start, end, &output_path)?;
        outputs.push(output_path);
    }
    Ok((outputs, report))
}

struct TrialFileGuard(PathBuf);

impl Drop for TrialFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn save_pdf_page_range(
    pdfium: &Pdfium,
    document: &PdfDocument<'_>,
    start: u32,
    end: u32,
    target_path: &Path,
) -> Result<u64, JobFailure> {
    let mut output = pdfium.create_new_pdf().map_err(|error| {
        job_failed(
            "SESSION_JOB_SPLIT_FAILED",
            format!("Split PDF oluşturulamadı: {error}"),
        )
    })?;
    for page_index in start..=end {
        let destination = output.pages().len();
        output
            .pages_mut()
            .copy_page_from_document(document, page_index as u16, destination)
            .map_err(|error| {
                job_failed(
                    "SESSION_JOB_SPLIT_FAILED",
                    format!("Split sayfası kopyalanamadı: {error}"),
                )
            })?;
    }
    output.save_to_file(target_path).map_err(|error| {
        job_failed(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!("Split çıktısı kaydedilemedi: {error}"),
        )
    })?;
    let metadata = fs::metadata(target_path).map_err(|error| {
        job_failed(
            "SESSION_JOB_OUTPUT_READ_FAILED",
            format!("Split çıktısı boyutu okunamadı: {error}"),
        )
    })?;
    Ok(metadata.len())
}

/// Finds the largest inclusive `end` in `start..=last_page` whose measured byte
/// size is `<= max_bytes`, using exponential probing followed by binary search.
/// Returns `(end, exceeds_limit)`. If even `[start..=start]` exceeds `max_bytes`,
/// returns `(start, true)`.
fn find_max_fitting_end(
    start: u32,
    last_page: u32,
    max_bytes: u64,
    mut measure: impl FnMut(u32, u32) -> Result<u64, JobFailure>,
) -> Result<(u32, bool), JobFailure> {
    debug_assert!(start <= last_page);
    let single_size = measure(start, start)?;
    if single_size > max_bytes {
        return Ok((start, true));
    }
    if start == last_page {
        return Ok((start, false));
    }

    let mut best_end = start;
    let mut fail_end: Option<u32> = None;
    let mut probe_count: u64 = 2;

    loop {
        let candidate_end = (u64::from(start) + probe_count - 1).min(u64::from(last_page)) as u32;
        let candidate_size = measure(start, candidate_end)?;
        if candidate_size <= max_bytes {
            best_end = candidate_end;
            if candidate_end == last_page {
                break;
            }
            probe_count = probe_count.saturating_mul(2);
        } else {
            fail_end = Some(candidate_end);
            break;
        }
    }

    if let Some(mut high) = fail_end {
        while best_end + 1 < high {
            let mid = best_end + (high - best_end) / 2;
            let mid_size = measure(start, mid)?;
            if mid_size <= max_bytes {
                best_end = mid;
            } else {
                high = mid;
            }
        }
    }

    Ok((best_end, false))
}

fn split_pdf_by_size(
    snapshot_path: &Path,
    credential: Option<&str>,
    job_dir: &Path,
    max_bytes: u64,
) -> Result<
    (
        Vec<SplitBySizeWorkerPart>,
        crate::copy_jobs::CopySignatureReport,
    ),
    JobFailure,
> {
    validate_split_max_bytes(max_bytes)
        .map_err(|message| job_failed("SESSION_JOB_INVALID_SPLIT_SIZE", message))?;
    let marker = job_dir.join(PREPRESS_CANCELLATION_MARKER);
    let check_cancelled = || {
        if marker.exists() {
            Err(job_failed(
                "SESSION_JOB_WORKER_CANCELLED",
                "Dosya boyutuna göre bölme işlemi iptal edildi",
            ))
        } else {
            Ok(())
        }
    };
    check_cancelled()?;

    let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
    let document =
        crate::pdf_engine::open_pdfium_doc(&pdfium, &snapshot_path.to_string_lossy(), credential)
            .map_err(pdf_open_failed)?;
    let page_count = usize::from(document.pages().len());
    if page_count == 0 || page_count > MAX_JOB_PAGES {
        return Err(job_failed(
            "SESSION_JOB_INVALID_SPLIT_RANGES",
            format!("PDF sayfa sayısı bölme sınırları dışında: {page_count}"),
        ));
    }
    let page_count = page_count as u32;
    let last_page = page_count - 1;

    // Only pages are copied: the signature fields' AcroForm and the signed bytes
    // stay behind, so no output carries a valid signature of the snapshot.
    let report = crate::copy_jobs::CopySignatureReport {
        signatures_invalidated: crate::signature_verification::discovery::copy_loses_signatures(
            pdfium.bindings(),
            snapshot_path,
            credential,
        ),
    };

    let trial_path = checked_output_path(job_dir, SPLIT_BY_SIZE_TRIAL_FILE_NAME)?;
    let _trial_guard = TrialFileGuard(trial_path.clone());

    let mut parts = Vec::new();
    let mut start: u32 = 0;

    while start < page_count {
        check_cancelled()?;
        let mut last_trial: Option<(u32, u32)> = None;
        let (best_end, single_exceeded) =
            find_max_fitting_end(start, last_page, max_bytes, |s, e| {
                check_cancelled()?;
                let size = save_pdf_page_range(&pdfium, &document, s, e, &trial_path)?;
                last_trial = Some((s, e));
                Ok(size)
            })?;

        let part_index = parts.len();
        let output_path = checked_output_path(job_dir, &split_output_file_name(part_index, start))?;
        let byte_size = if last_trial == Some((start, best_end)) && trial_path.is_file() {
            fs::rename(&trial_path, &output_path).map_err(|error| {
                job_failed(
                    "SESSION_JOB_OUTPUT_WRITE_FAILED",
                    format!("Split çıktısı taşınamadı: {error}"),
                )
            })?;
            fs::metadata(&output_path)
                .map_err(|error| {
                    job_failed(
                        "SESSION_JOB_OUTPUT_READ_FAILED",
                        format!("Split çıktısı boyutu okunamadı: {error}"),
                    )
                })?
                .len()
        } else {
            check_cancelled()?;
            save_pdf_page_range(&pdfium, &document, start, best_end, &output_path)?
        };

        parts.push(SplitBySizeWorkerPart {
            path: output_path,
            start_page: start,
            end_page: best_end,
            byte_size,
            exceeds_limit: single_exceeded || byte_size > max_bytes,
        });
        start = best_end + 1;
    }

    Ok((parts, report))
}

fn merge_pdf(
    snapshot_path: &Path,
    credential: Option<&str>,
    job_dir: &Path,
    additional_input_names: &[String],
    output_path: &Path,
) -> Result<crate::copy_jobs::CopySignatureReport, JobFailure> {
    if additional_input_names.len() >= MAX_JOB_PAGES {
        return Err(job_failed(
            "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
            "Merge girdi limiti aşıldı",
        ));
    }
    let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
    let mut output = pdfium.create_new_pdf().map_err(|error| {
        job_failed(
            "SESSION_JOB_MERGE_FAILED",
            format!("Merge PDF oluşturulamadı: {error}"),
        )
    })?;
    let source =
        crate::pdf_engine::open_pdfium_doc(&pdfium, &snapshot_path.to_string_lossy(), credential)
            .map_err(pdf_open_failed)?;
    // Pages are copied into a new document: no input's signatures stay valid.
    // CAP-01 canonical discovery (Prompt 11 G2), for the snapshot and every added input.
    let mut signed = crate::signature_verification::discovery::copy_loses_signatures(
        pdfium.bindings(),
        snapshot_path,
        credential,
    );
    copy_all_pages(&source, &mut output, "Session snapshot")?;
    for name in additional_input_names {
        let path = checked_existing_output_path(job_dir, name)?;
        let document = pdfium.load_pdf_from_file(&path, None).map_err(|error| {
            job_failed(
                "SESSION_JOB_MERGE_ADDITIONAL_INPUT_OPEN_FAILED",
                format!("Ek merge girdisi açılamadı: {error}"),
            )
        })?;
        signed |= crate::signature_verification::discovery::copy_loses_signatures(
            pdfium.bindings(),
            &path,
            None,
        );
        copy_all_pages(&document, &mut output, "Ek PDF")?;
    }
    if output.pages().is_empty() {
        return Err(job_failed(
            "SESSION_JOB_MERGE_FAILED",
            "Merge çıktısı en az bir sayfa içermelidir",
        ));
    }
    output.save_to_file(output_path).map_err(|error| {
        job_failed(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!("Merge çıktısı kaydedilemedi: {error}"),
        )
    })?;
    Ok(crate::copy_jobs::CopySignatureReport {
        signatures_invalidated: signed,
    })
}

fn copy_all_pages(
    source: &PdfDocument<'_>,
    output: &mut PdfDocument<'_>,
    label: &str,
) -> Result<(), JobFailure> {
    for page_index in 0..source.pages().len() {
        let destination = output.pages().len();
        output
            .pages_mut()
            .copy_page_from_document(source, page_index, destination)
            .map_err(|error| {
                job_failed(
                    "SESSION_JOB_MERGE_FAILED",
                    format!("{label} sayfası merge edilemedi: {error}"),
                )
            })?;
    }
    Ok(())
}

fn with_document<T>(
    snapshot_path: &Path,
    credential: Option<&str>,
    operation: impl FnOnce(&PdfDocument<'_>) -> Result<T, JobFailure>,
) -> Result<T, JobFailure> {
    let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
    let document =
        crate::pdf_engine::open_pdfium_doc(&pdfium, &snapshot_path.to_string_lossy(), credential)
            .map_err(pdf_open_failed)?;
    operation(&document)
}

fn get_page<'a>(document: &'a PdfDocument<'_>, page_index: u32) -> Result<PdfPage<'a>, JobFailure> {
    let page_index = u16::try_from(page_index)
        .map_err(|_| job_failed("SESSION_JOB_INVALID_PAGE", "Sayfa numarası sınır dışında"))?;
    document
        .pages()
        .get(page_index)
        .map_err(|_| job_failed("SESSION_JOB_INVALID_PAGE", "Sayfa bulunamadı"))
}

fn accumulate_text_budget(
    total_chars: &mut usize,
    total_bytes: &mut usize,
    page_text: &str,
    max_chars: usize,
    max_bytes: usize,
    message: &str,
) -> Result<(), JobFailure> {
    let next_chars = total_chars.saturating_add(page_text.chars().count());
    let next_bytes = total_bytes.saturating_add(page_text.len());
    if next_chars > max_chars || next_bytes > max_bytes {
        return Err(job_failed("SESSION_JOB_OUTPUT_LIMIT_EXCEEDED", message));
    }
    *total_chars = next_chars;
    *total_bytes = next_bytes;
    Ok(())
}

fn accumulate_semantic_text_budget(
    total_chars: &mut usize,
    total_bytes: &mut usize,
    page_text: &str,
    max_chars: usize,
    max_bytes: usize,
) -> Result<(), JobFailure> {
    accumulate_text_budget(
        total_chars,
        total_bytes,
        page_text,
        max_chars,
        max_bytes,
        "Semantic extraction metin limiti aşıldı",
    )
}

fn extract_pages_text(
    snapshot_path: &Path,
    credential: Option<&str>,
    requested_pages: &[u32],
    max_pages: usize,
    max_chars: usize,
    max_bytes: usize,
    mut check_cancelled: impl FnMut() -> Result<(), JobFailure>,
) -> Result<ExtractedPagesText, JobFailure> {
    check_cancelled()?;
    if !requested_pages.is_empty() && requested_pages.len() > max_pages {
        return Err(job_failed(
            "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
            "Metin çıkarma sayfa limiti aşıldı",
        ));
    }
    with_document(snapshot_path, credential, |document| {
        let total_page_count = u32::from(document.pages().len());
        let target_pages: Vec<u32> = if requested_pages.is_empty() {
            if usize::try_from(total_page_count).unwrap_or(usize::MAX) > max_pages {
                return Err(job_failed(
                    "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
                    "Metin çıkarma sayfa limiti aşıldı",
                ));
            }
            (0..total_page_count).collect()
        } else {
            for &page_index in requested_pages {
                if page_index >= total_page_count {
                    return Err(job_failed(
                        "SESSION_JOB_INVALID_PAGE",
                        "Sayfa numarası sınır dışında",
                    ));
                }
            }
            requested_pages.to_vec()
        };

        let mut pages = Vec::with_capacity(target_pages.len());
        let mut total_chars = 0usize;
        let mut total_bytes = 0usize;
        for page_index in target_pages {
            check_cancelled()?;
            let page = get_page(document, page_index)?;
            let text = page
                .text()
                .map(|text| crate::worker::pdfium::full_page_text(&text))
                .unwrap_or_default();
            accumulate_text_budget(
                &mut total_chars,
                &mut total_bytes,
                &text,
                max_chars,
                max_bytes,
                "Metin çıkarma çıktı limiti aşıldı",
            )?;
            pages.push(ExtractedPageText { page_index, text });
        }

        Ok(ExtractedPagesText {
            total_page_count,
            pages,
        })
    })
}

fn extract_text(
    snapshot_path: &Path,
    credential: Option<&str>,
    selected_pages: Option<&[u32]>,
    format: &str,
) -> Result<String, JobFailure> {
    with_document(snapshot_path, credential, |document| {
        let pages = selected_pages
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| (0..u32::from(document.pages().len())).collect());
        if pages.len() > MAX_JOB_PAGES {
            return Err(job_failed(
                "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
                "Text export sayfa limiti aşıldı",
            ));
        }
        let markdown = format.eq_ignore_ascii_case("markdown");
        let mut output = String::new();
        let mut total_chars = 0usize;
        for page_index in pages {
            let page = get_page(document, page_index)?;
            let page_text = page
                .text()
                .map(|text| crate::worker::pdfium::full_page_text(&text))
                .unwrap_or_default();
            let header = if markdown {
                format!("\n## Sayfa {}\n\n", page_index + 1)
            } else {
                format!("\n--- Sayfa {} ---\n\n", page_index + 1)
            };
            total_chars = total_chars
                .saturating_add(header.chars().count())
                .saturating_add(page_text.chars().count());
            if total_chars > MAX_JOB_TEXT_CHARS {
                return Err(job_failed(
                    "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
                    "Text extraction çıktı limiti aşıldı",
                ));
            }
            output.push_str(&header);
            output.push_str(&page_text);
        }
        Ok(output)
    })
}

fn prepare_print_pdf(
    snapshot_path: &Path,
    credential: Option<&str>,
    selected_pages: Option<&[u32]>,
    output_path: &Path,
) -> Result<(), JobFailure> {
    if selected_pages.is_none_or(|pages| pages.is_empty()) {
        fs::copy(snapshot_path, output_path).map_err(|error| {
            JobFailure::new(
                "SESSION_JOB_OUTPUT_WRITE_FAILED",
                format!("Print snapshot hazırlanamadı: {error}"),
            )
        })?;
        return Ok(());
    }
    let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
    let source =
        crate::pdf_engine::open_pdfium_doc(&pdfium, &snapshot_path.to_string_lossy(), credential)
            .map_err(pdf_open_failed)?;
    let mut target = pdfium.create_new_pdf().map_err(|_| {
        job_failed(
            "SESSION_JOB_PRINT_PREPARATION_FAILED",
            "Print PDF oluşturulamadı",
        )
    })?;
    for (target_index, source_index) in selected_pages.unwrap().iter().copied().enumerate() {
        let source_index = u16::try_from(source_index)
            .map_err(|_| job_failed("SESSION_JOB_INVALID_PAGE", "Print sayfa numarası geçersiz"))?;
        let target_index = u16::try_from(target_index).map_err(|_| {
            job_failed(
                "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
                "Print sayfa limiti aşıldı",
            )
        })?;
        target
            .pages_mut()
            .copy_page_from_document(&source, source_index, target_index)
            .map_err(|_| {
                job_failed(
                    "SESSION_JOB_PRINT_PREPARATION_FAILED",
                    "Print sayfası kopyalanamadı",
                )
            })?;
    }
    target.save_to_file(output_path).map_err(|_| {
        job_failed(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            "Print PDF job çıktısı yazılamadı",
        )
    })
}

fn checked_ocr_render_width(
    page_width: f32,
    page_height: f32,
    scale: f32,
) -> Result<i32, JobFailure> {
    use crate::pdf_engine::render_service::{checked_rgba_len, MAX_PIXEL_DIMENSION};

    if !scale.is_finite() || !(0.1..=8.0).contains(&scale) {
        return Err(job_failed(
            "SESSION_JOB_INVALID_RENDER_PARAMETERS",
            "Render scale sınır dışında",
        ));
    }
    let page_width = f64::from(page_width);
    let page_height = f64::from(page_height);
    if !page_width.is_finite()
        || !page_height.is_finite()
        || page_width <= 0.0
        || page_height <= 0.0
    {
        return Err(job_failed(
            "SESSION_JOB_INVALID_RENDER_PARAMETERS",
            "Sayfa boyutları geçersiz",
        ));
    }
    let max_dim = f64::from(MAX_PIXEL_DIMENSION);
    let scaled_width = page_width * f64::from(scale);
    if !scaled_width.is_finite() || !(1.0..=max_dim).contains(&scaled_width) {
        return Err(job_failed(
            "SESSION_JOB_INVALID_RENDER_PARAMETERS",
            "Render genişliği sınır dışında",
        ));
    }
    let target_width = scaled_width.round() as u32;
    let estimated_height = (f64::from(target_width) * page_height / page_width).ceil();
    if !estimated_height.is_finite() || !(1.0..=max_dim).contains(&estimated_height) {
        return Err(job_failed(
            "SESSION_JOB_INVALID_RENDER_PARAMETERS",
            "Render yüksekliği sınır dışında",
        ));
    }
    let target_height = (estimated_height as u32).max(1);
    checked_rgba_len(target_width, target_height).map_err(|_| {
        job_failed(
            "SESSION_JOB_INVALID_RENDER_PARAMETERS",
            "Render piksel/bellek sınırı aşıldı",
        )
    })?;
    Ok(target_width as i32)
}

fn checked_output_path(job_dir: &Path, name: &str) -> Result<PathBuf, JobFailure> {
    let candidate = Path::new(name);
    if candidate.components().count() != 1 || candidate.file_name().is_none() {
        return Err(job_failed(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            "Job worker çıktı adı tek bir dosya adı olmalıdır",
        ));
    }
    Ok(job_dir.join(candidate))
}

fn checked_existing_output_path(job_dir: &Path, name: &str) -> Result<PathBuf, JobFailure> {
    let path = checked_output_path(job_dir, name)?;
    let canonical_job_dir = job_dir.canonicalize().map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_OUTPUT_READ_FAILED",
            format!("Job dizini doğrulanamadı: {error}"),
        )
    })?;
    let canonical_path = path.canonicalize().map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_OUTPUT_READ_FAILED",
            format!("Job çıktısı doğrulanamadı: {error}"),
        )
    })?;
    if !canonical_path.starts_with(canonical_job_dir) || !canonical_path.is_file() {
        return Err(job_failed(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            "Mutation validation job dizini dışındaki çıktıyı reddetti",
        ));
    }
    Ok(canonical_path)
}

fn execute_mutate_pdf_command(
    job_dir: &Path,
    snapshot_path: &Path,
    credential: Option<&str>,
    recipe: MutationRecipe,
    output_name: &str,
) -> Result<JobResult, JobFailure> {
    let output_path = checked_output_path(job_dir, output_name)?;
    if let Some(unsupported_message) = recipe.encrypted_unsupported_message() {
        let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
        let revision = crate::pdf_permissions::read_file_security_revision(
            pdfium.bindings(),
            snapshot_path,
            credential,
        )
        .map_err(pdf_open_failed)?;
        if revision != crate::pdf_permissions::UNPROTECTED_SECURITY_REVISION {
            return Err(JobFailure::new(
                crate::pdf_permissions::DOCUMENT_SESSION_ENCRYPTED_UNSUPPORTED,
                unsupported_message,
            ));
        }
    }
    if let MutationRecipe::FillFormFields { edits } = recipe {
        copy_mutation_input(snapshot_path, &output_path)?;
        let (_, appearance_warnings) = crate::forms::fill::fill_form_fields_report_with_warnings(
            output_path.to_string_lossy().to_string(),
            edits,
            credential.map(str::to_string),
        )
        .map_err(|error| JobFailure::new(error.code, error.detail))?;
        return Ok(JobResult::MutatedFormFill {
            path: output_path,
            appearance_warnings,
        });
    }
    if let MutationRecipe::ResetFormFields { pages } = recipe {
        copy_mutation_input(snapshot_path, &output_path)?;
        let (_, summary) = crate::forms::reset::reset_form_fields_report(
            output_path.to_string_lossy().to_string(),
            pages,
            credential.map(str::to_string),
        )
        .map_err(|error| JobFailure::new(error.code, error.detail))?;
        return Ok(JobResult::MutatedFormReset {
            path: output_path,
            summary,
        });
    }
    if let MutationRecipe::FlattenFormFields { pages } = recipe {
        copy_mutation_input(snapshot_path, &output_path)?;
        let (_, summary) = crate::forms::flatten::flatten_form_fields_report(
            output_path.to_string_lossy().to_string(),
            pages,
            credential.map(str::to_string),
        )
        .map_err(|error| JobFailure::new(error.code, error.detail))?;
        return Ok(JobResult::MutatedFormFlatten {
            path: output_path,
            summary,
        });
    }
    if let MutationRecipe::ImportXfdf {
        input_name, xfdf, ..
    } = recipe
    {
        let input_bytes = load_xfdf_input_bytes(job_dir, input_name.as_deref(), xfdf)?;
        copy_mutation_input(snapshot_path, &output_path)?;
        let (_, summary) = crate::xfdf::import_bytes_report_with_summary(
            output_path.to_string_lossy().to_string(),
            input_bytes,
            credential.map(str::to_string),
        )
        .map_err(|error| {
            let code = if error.stage == crate::document_io::DocumentIoStage::Preflight {
                "SESSION_XFDF_INVALID"
            } else {
                "SESSION_MUTATION_WORKER_FAILED"
            };
            JobFailure::new(code, error.detail)
        })?;
        return Ok(JobResult::MutatedXfdf {
            path: output_path,
            summary,
        });
    }
    let recipe = match recipe {
        MutationRecipe::ImportPages {
            input_name: Some(name),
            source_pages,
            at_index,
            replace_count,
            ..
        } => MutationRecipe::ImportPages {
            source_path: Some(checked_existing_output_path(job_dir, &name)?),
            input_name: Some(name),
            source_pages,
            at_index,
            replace_count,
        },
        recipe => recipe,
    };
    execute_mutation(snapshot_path, credential, &output_path, recipe)?;
    Ok(JobResult::File(output_path))
}

fn stage_large_mutation_command(
    job_dir: &Path,
    command: JobCommand,
) -> Result<JobCommand, SessionJobOperationError> {
    let JobCommand::MutatePdf {
        recipe,
        output_name,
    } = command
    else {
        return Ok(command);
    };
    let bytes = serde_json::to_vec(&recipe).map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Mutation tarifi encode edilemedi: {error}"),
        )
    })?;
    if bytes.len() as u64 <= MAX_INLINE_MUTATION_RECIPE_BYTES {
        return Ok(JobCommand::MutatePdf {
            recipe,
            output_name,
        });
    }
    if bytes.len() as u64 > MAX_STAGED_MUTATION_RECIPE_BYTES {
        return Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
            "Mutation tarifi 64 MiB boyut sınırını aşıyor",
        ));
    }
    let exchange_id = NEXT_JOB_WORKER_EXCHANGE_ID.fetch_add(1, Ordering::Relaxed);
    let recipe_input_name = format!("mutation-recipe-{exchange_id}.json");
    let staged_path = job_dir.join(&recipe_input_name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&staged_path).map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Mutation tarifi geçici dosyası oluşturulamadı: {error}"),
        )
    })?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            let _ = fs::remove_file(&staged_path);
            SessionJobOperationError::failed_with_code(
                "SESSION_JOB_WORKER_PROTOCOL_ERROR",
                format!("Mutation tarifi geçici dosyaya yazılamadı: {error}"),
            )
        })?;
    Ok(JobCommand::MutatePdfStaged {
        recipe_input_name,
        output_name,
    })
}

fn load_staged_mutation_recipe(
    job_dir: &Path,
    recipe_input_name: &str,
) -> Result<MutationRecipe, JobFailure> {
    let valid_id = recipe_input_name
        .strip_prefix("mutation-recipe-")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()));
    if !valid_id {
        return Err(job_failed(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            "Mutation tarifi dosya adı geçersiz",
        ));
    }
    let staged = checked_existing_output_path(job_dir, recipe_input_name)?;
    let metadata = fs::metadata(&staged).map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Mutation tarifi dosyası okunamadı: {error}"),
        )
    })?;
    if metadata.len() > MAX_STAGED_MUTATION_RECIPE_BYTES {
        return Err(job_failed(
            "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
            "Mutation tarifi boyut limiti aşıldı",
        ));
    }
    let file = fs::File::open(&staged).map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Mutation tarifi dosyası açılamadı: {error}"),
        )
    })?;
    read_json_bounded_reader(file, MAX_STAGED_MUTATION_RECIPE_BYTES)
}

fn load_xfdf_input_bytes(
    job_dir: &Path,
    input_name: Option<&str>,
    inline: Option<String>,
) -> Result<Vec<u8>, JobFailure> {
    if let Some(name) = input_name {
        let staged = checked_existing_output_path(job_dir, name)?;
        let metadata = fs::metadata(&staged).map_err(|error| {
            JobFailure::new(
                "SESSION_XFDF_INVALID",
                format!("XFDF/FDF okunamadı: {error}"),
            )
        })?;
        if metadata.len() > crate::xfdf::MAX_XFDF_BYTES as u64 {
            return Err(job_failed(
                "SESSION_XFDF_INVALID",
                "XFDF/FDF dosyası 16 MiB sınırını aşıyor",
            ));
        }
        let mut bytes = Vec::with_capacity(metadata.len() as usize);
        fs::File::open(&staged)
            .and_then(|file| {
                file.take((crate::xfdf::MAX_XFDF_BYTES as u64).saturating_add(1))
                    .read_to_end(&mut bytes)
            })
            .map_err(|error| {
                JobFailure::new(
                    "SESSION_XFDF_INVALID",
                    format!("XFDF/FDF okunamadı: {error}"),
                )
            })?;
        if bytes.len() > crate::xfdf::MAX_XFDF_BYTES {
            return Err(job_failed(
                "SESSION_XFDF_INVALID",
                "XFDF/FDF dosyası 16 MiB sınırını aşıyor",
            ));
        }
        return Ok(bytes);
    }
    inline
        .map(String::into_bytes)
        .ok_or_else(|| job_failed("SESSION_XFDF_INVALID", "XFDF/FDF girdisi bulunamadı"))
}

fn validate_response_protocol_path(response: &Path) -> Result<(), JobFailure> {
    let response_name = response.file_name().and_then(|name| name.to_str());
    let response_id = response_name
        .and_then(|name| name.strip_prefix("worker-response-"))
        .and_then(|name| name.strip_suffix(".json"));
    if !response.is_absolute()
        || response.parent().is_none()
        || response_id.is_none()
        || response_id.is_some_and(|id| id.parse::<u64>().is_err())
    {
        return Err(job_failed(
            "SESSION_JOB_WORKER_PATH_REJECTED",
            "Job worker IPC yolları reddedildi",
        ));
    }
    Ok(())
}

fn has_flag(flag: &str) -> bool {
    std::env::args_os().any(|argument| argument == flag)
}

fn argument_path(flag: &str) -> Result<PathBuf, JobFailure> {
    let mut args = std::env::args_os();
    while let Some(argument) = args.next() {
        if argument == flag {
            return args.next().map(PathBuf::from).ok_or_else(|| {
                job_failed("SESSION_JOB_WORKER_PROTOCOL_ERROR", "Worker argümanı eksik")
            });
        }
    }
    Err(job_failed(
        "SESSION_JOB_WORKER_PROTOCOL_ERROR",
        format!("Worker argümanı bulunamadı: {flag}"),
    ))
}

fn write_worker_response(path: &Path, response: &JobResponse) -> Result<(), JobFailure> {
    let bytes = serde_json::to_vec(response).map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Worker response encode edilemedi: {error}"),
        )
    })?;
    if bytes.len() as u64 > MAX_JOB_RESPONSE_BYTES {
        return Err(job_failed(
            "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
            "Worker response boyut limiti aşıldı",
        ));
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!("Worker response dosyası oluşturulamadı: {error}"),
        )
    })?;
    file.write_all(&bytes).map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!("Worker response yazılamadı: {error}"),
        )
    })?;
    file.sync_all().map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_OUTPUT_WRITE_FAILED",
            format!("Worker response diske yazılamadı: {error}"),
        )
    })
}

#[cfg(not(test))]
fn create_cancellation_marker(path: &Path) -> Result<(), SessionJobOperationError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(file) => file.sync_all().map_err(|error| {
            SessionJobOperationError::failed_with_code(
                "SESSION_JOB_CANCELLATION_SIGNAL_FAILED",
                format!("Prepress cancellation marker diske yazılamadı: {error}"),
            )
        }),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_CANCELLATION_SIGNAL_FAILED",
            format!("Prepress cancellation marker oluşturulamadı: {error}"),
        )),
    }
}

#[cfg_attr(test, allow(dead_code))]
fn encode_request_payload<T: Serialize>(
    value: &T,
    maximum: u64,
) -> Result<zeroize::Zeroizing<Vec<u8>>, SessionJobOperationError> {
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(value).map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Job worker request encode edilemedi: {error}"),
        )
    })?);
    if bytes.len() as u64 > maximum {
        return Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
            "Job worker request boyut limiti aşıldı",
        ));
    }
    Ok(bytes)
}

#[cfg(not(test))]
fn read_json_bounded<T: for<'de> Deserialize<'de>>(
    path: &Path,
    maximum: u64,
) -> Result<T, SessionJobOperationError> {
    let metadata = fs::metadata(path).map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Job worker response bulunamadı: {error}"),
        )
    })?;
    if metadata.len() > maximum {
        return Err(SessionJobOperationError::failed_with_code(
            "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED",
            "Job worker response boyut limiti aşıldı",
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    fs::File::open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(|error| {
            SessionJobOperationError::failed_with_code(
                "SESSION_JOB_WORKER_PROTOCOL_ERROR",
                format!("Job worker response okunamadı: {error}"),
            )
        })?;
    serde_json::from_slice(&bytes).map_err(|error| {
        SessionJobOperationError::failed_with_code(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Job worker response decode edilemedi: {error}"),
        )
    })
}

fn read_json_bounded_reader<T: for<'de> Deserialize<'de>, R: Read>(
    reader: R,
    maximum: u64,
) -> Result<T, JobFailure> {
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    reader
        .take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            JobFailure::new(
                "SESSION_JOB_WORKER_PROTOCOL_ERROR",
                format!("Worker request okunamadı: {error}"),
            )
        })?;
    if bytes.len() as u64 > maximum {
        return Err(job_failed(
            "SESSION_JOB_INPUT_LIMIT_EXCEEDED",
            "Worker request boyut limiti aşıldı",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        JobFailure::new(
            "SESSION_JOB_WORKER_PROTOCOL_ERROR",
            format!("Worker request decode edilemedi: {error}"),
        )
    })
}

fn operation_failure(error: SessionJobOperationError) -> JobFailure {
    match error {
        SessionJobOperationError::Failed(failure) => JobFailure::new(failure.code, failure.message),
        SessionJobOperationError::Cancelled(_) => {
            job_failed("SESSION_JOB_WORKER_CANCELLED", "Worker işlemi iptal edildi")
        }
    }
}

fn pdfium_unavailable(message: String) -> JobFailure {
    JobFailure::new("SESSION_JOB_PDF_ENGINE_UNAVAILABLE", message)
}

pub(crate) const BATCH_INPUT_PASSWORD_REQUIRED: &str = "BATCH_INPUT_PASSWORD_REQUIRED";
pub(crate) const BATCH_INPUT_OPEN_FAILED: &str = "BATCH_INPUT_OPEN_FAILED";

fn inspect_batch_input(
    snapshot_path: &Path,
    credential: Option<&str>,
) -> Result<JobResult, JobFailure> {
    let pdfium = crate::pdf_engine::get_pdfium().map_err(pdfium_unavailable)?;
    let document = pdfium
        .load_pdf_from_file(snapshot_path, credential)
        .map_err(|error| match error {
            PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
                job_failed(
                    BATCH_INPUT_PASSWORD_REQUIRED,
                    "PDF parola korumalı; toplu işlemde parola istenmez",
                )
            }
            error => job_failed(BATCH_INPUT_OPEN_FAILED, format!("PDF açılamadı: {error}")),
        })?;
    let page_count = u32::from(document.pages().len());
    if page_count == 0 {
        return Err(job_failed(
            "SESSION_JOB_SNAPSHOT_INVALID",
            "PDF en az bir sayfa içermelidir",
        ));
    }
    // Same reading as the viewer worker: an unknown revision (AES-256 R5/R6 in
    // pdfium-render 0.8.37) is encrypted; PDFium's "unprotected" is always known.
    let protected = match document.permissions().security_handler_revision() {
        Ok(PdfSecurityHandlerRevision::Unprotected) => false,
        Ok(_) | Err(PdfiumError::UnknownPdfSecurityHandlerRevision) => true,
        Err(_) => {
            return Err(job_failed(
                BATCH_INPUT_OPEN_FAILED,
                "PDF güvenlik durumu belirlenemedi",
            ))
        }
    };
    Ok(JobResult::BatchInputInspection {
        page_count,
        protected,
    })
}

fn pdf_open_failed(message: String) -> JobFailure {
    JobFailure::new("SESSION_JOB_PDF_OPEN_FAILED", message)
}

fn job_failed(code: impl Into<String>, message: impl Into<String>) -> JobFailure {
    JobFailure::new(code, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Text on a `/Rotate` 270 page or outside a CropBox that does not start at the origin
    /// used to be missed (pdfium-render's `all()` reads only the page-size rectangle from
    /// (0, 0)), so such a page with a text layer was reported as scanned.
    #[test]
    fn scanned_page_detection_sees_text_on_rotated_and_cropped_pages() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let pages = crate::searchable_pdf::tests::fixture_page_words(pdfium);
            crate::searchable_pdf::write_searchable_copy(
                pdfium,
                &crate::searchable_pdf::tests::fixture("scanned-turkish.pdf"),
                None,
                &pages,
                &snapshot,
            )
            .map(drop)
            .map_err(|failure| failure.message)
        })
        .unwrap();
        let result = execute_command(
            directory.path(),
            &snapshot,
            None,
            "scan-detection-job",
            "scan-detection-session",
            JobCommand::DetectScannedPages,
        )
        .unwrap();
        let JobResult::ScannedPages(flags) = result else {
            panic!("unexpected result");
        };
        // Pages 0-4 now carry the OCR text layer (rotate 0/90/180/270, CropBox); 5 has text; 6 is blank (not scanned).
        assert_eq!(flags, vec![false, false, false, false, false, false, false]);
    }

    #[test]
    fn scanned_page_detection_distinguishes_scanned_text_and_blank_pages_in_worker() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        fs::copy(
            crate::searchable_pdf::tests::fixture("scanned-turkish.pdf"),
            &snapshot,
        )
        .unwrap();
        let result = execute_command(
            directory.path(),
            &snapshot,
            None,
            "scan-detection-before-ocr",
            "scan-detection-session",
            JobCommand::DetectScannedPages,
        )
        .unwrap();
        let JobResult::ScannedPages(flags) = result else {
            panic!("unexpected result");
        };
        // Pages 0-4 are scanned (rotate 0/90/180/270, CropBox); 5 has born-digital text; 6 is blank.
        assert_eq!(flags, vec![true, true, true, true, true, false, false]);
    }

    #[test]
    fn import_pages_recipe_never_carries_the_user_path_to_the_worker() {
        let recipe = MutationRecipe::ImportPages {
            source_path: Some(PathBuf::from("chosen-by-user/secret/source.pdf")),
            input_name: Some("import-input.pdf".to_string()),
            source_pages: vec![0],
            at_index: 1,
            replace_count: 0,
        };
        let wire = serde_json::to_string(&recipe).unwrap();
        assert!(!wire.contains("secret"), "{wire}");
        let MutationRecipe::ImportPages {
            source_path,
            input_name,
            ..
        } = serde_json::from_str(&wire).unwrap()
        else {
            panic!("ImportPages round-trip");
        };
        assert_eq!(source_path, None);
        assert_eq!(input_name.as_deref(), Some("import-input.pdf"));
        assert_eq!(recipe.operation_name(), "insert_pages");
    }

    #[test]
    fn output_path_rejects_parent_traversal() {
        let root = Path::new("/tmp/job");
        assert!(checked_output_path(root, "../escape.png").is_err());
        assert!(checked_output_path(root, "nested/escape.png").is_err());
        assert_eq!(
            checked_output_path(root, "page.png").unwrap(),
            root.join("page.png")
        );
    }

    #[test]
    fn protocol_response_path_must_be_absolute_and_strictly_named() {
        // temp_dir() is absolute on every platform; "/tmp" is not on Windows.
        let root = std::env::temp_dir();
        assert!(
            validate_response_protocol_path(&root.join("job").join("worker-response-1.json"))
                .is_ok()
        );
        assert!(
            validate_response_protocol_path(&root.join("job").join("worker-request-1.json"))
                .is_err()
        );
        assert!(validate_response_protocol_path(
            &root.join("job").join("worker-response-abc.json")
        )
        .is_err());
        assert!(validate_response_protocol_path(Path::new("job/worker-response-1.json")).is_err());
    }

    #[test]
    fn stdin_request_codec_transfers_credentials_without_disk_files_and_enforces_size_limit() {
        let request = JobRequest {
            protocol_version: JOB_WORKER_PROTOCOL_VERSION,
            snapshot_path: PathBuf::from("/tmp/job/snapshot.pdf"),
            credential: Some("s3cr3t-open-pass".to_string()),
            authoritative_job_id: "job-id".to_string(),
            authoritative_session_id: "session-id".to_string(),
            command: JobCommand::ValidateSnapshot,
        };
        let encoded = encode_request_payload(&request, MAX_JOB_REQUEST_BYTES).unwrap();
        let decoded: JobRequest =
            read_json_bounded_reader(encoded.as_slice(), MAX_JOB_REQUEST_BYTES).unwrap();
        assert_eq!(decoded.credential.as_deref(), Some("s3cr3t-open-pass"));

        // Requests larger than the configured byte bound are rejected both at encode and decode.
        assert!(encode_request_payload(&request, 16).is_err());
        let err = read_json_bounded_reader::<JobRequest, _>(encoded.as_slice(), 16).unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_INPUT_LIMIT_EXCEEDED");
    }

    #[test]
    fn large_mutation_recipes_stage_to_bounded_job_file_and_fit_within_request_limit() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot_path = dir.path().join("snapshot.pdf");

        // 1. Preflight-valid Ink annotation (> 1 MiB JSON when serialized inline).
        let strokes: Vec<Vec<crate::annotations::NormalizedPoint>> = (0..32)
            .map(|s| {
                (0..2_000)
                    .map(|p| crate::annotations::NormalizedPoint {
                        x: (p as f32) / 2_000.0,
                        y: (s as f32) / 32.0,
                    })
                    .collect()
            })
            .collect();
        let ink_recipe = MutationRecipe::AddAnnotation {
            page_index: 0,
            annot_type: "Ink".to_string(),
            normalized_rect: NormalizedPageRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            ink_strokes: Some(strokes),
            color: "#112233".to_string(),
            contents: None,
            options: None,
        };

        // 2. Preflight-valid SetOutline (10k nodes with 120-char titles > 1 MiB JSON).
        let outline_tree: Vec<crate::document_structure::outline::OutlineEditNode> = (0..10_000u32)
            .map(|i| crate::document_structure::outline::OutlineEditNode {
                title: format!("Section {i:05} {}", "x".repeat(120)),
                source: None,
                page_index: Some(0),
                children: Vec::new(),
            })
            .collect();
        crate::document_structure::outline::validate_request(&outline_tree).unwrap();
        let outline_recipe = MutationRecipe::SetOutline { tree: outline_tree };

        // 3. Preflight-valid SetPageLabels (10k ranges with 120-byte prefixes > 1 MiB JSON).
        let label_ranges: Vec<crate::document_structure::labels::PageLabelRange> = (0..10_000u32)
            .map(|i| crate::document_structure::labels::PageLabelRange {
                start_page: i,
                style: crate::document_structure::labels::PageLabelStyle::Decimal,
                prefix: format!("P{i:05}-{}", "a".repeat(120)),
                first_number: 1,
            })
            .collect();
        crate::document_structure::labels::validate_request(&label_ranges).unwrap();
        let labels_recipe = MutationRecipe::SetPageLabels {
            ranges: label_ranges,
        };

        for (label, recipe) in [
            ("ink", ink_recipe),
            ("outline", outline_recipe),
            ("labels", labels_recipe),
        ] {
            let inline_len = serde_json::to_vec(&recipe).unwrap().len() as u64;
            assert!(
                inline_len > MAX_JOB_REQUEST_BYTES,
                "{label} fixture should exceed 1 MiB inline limit (got {inline_len})"
            );

            let staged_cmd = stage_large_mutation_command(
                dir.path(),
                JobCommand::MutatePdf {
                    recipe,
                    output_name: "mutation-output.pdf".to_string(),
                },
            )
            .unwrap();
            let JobCommand::MutatePdfStaged {
                ref recipe_input_name,
                ref output_name,
            } = staged_cmd
            else {
                panic!("{label} should have staged to MutatePdfStaged");
            };
            assert_eq!(output_name, "mutation-output.pdf");

            // The stdin JobRequest envelope fits comfortably within MAX_JOB_REQUEST_BYTES.
            let request = JobRequest {
                protocol_version: JOB_WORKER_PROTOCOL_VERSION,
                snapshot_path: snapshot_path.clone(),
                credential: None,
                authoritative_job_id: "job-id".to_string(),
                authoritative_session_id: "session-id".to_string(),
                command: staged_cmd.clone(),
            };
            let encoded = encode_request_payload(&request, MAX_JOB_REQUEST_BYTES).unwrap();
            assert!((encoded.len() as u64) <= MAX_JOB_REQUEST_BYTES);

            // Worker reloads the staged recipe from job_dir cleanly.
            let reloaded = load_staged_mutation_recipe(dir.path(), recipe_input_name).unwrap();
            assert_eq!(
                serde_json::to_vec(&reloaded).unwrap().len() as u64,
                inline_len
            );
        }

        // Small recipes stay inline without touching disk.
        let small = stage_large_mutation_command(
            dir.path(),
            JobCommand::MutatePdf {
                recipe: MutationRecipe::RotatePage {
                    page_index: 0,
                    degrees: 90,
                },
                output_name: "mutation-output.pdf".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(small, JobCommand::MutatePdf { .. }));

        // Path traversal and non-recipe names are rejected fail-closed.
        assert_eq!(
            load_staged_mutation_recipe(dir.path(), "../mutation-recipe-1.json")
                .unwrap_err()
                .code,
            "SESSION_JOB_WORKER_PATH_REJECTED"
        );
        assert_eq!(
            load_staged_mutation_recipe(dir.path(), "snapshot.pdf")
                .unwrap_err()
                .code,
            "SESSION_JOB_WORKER_PATH_REJECTED"
        );
    }

    #[test]
    fn validation_exchange_dir_stages_inside_hardened_temp_root() {
        let custom_root = tempfile::tempdir().unwrap();
        let exchange = create_validation_exchange_dir(Some(custom_root.path())).unwrap();
        assert_eq!(exchange.path().parent(), Some(custom_root.path()));
        let exchange_path = exchange.path().to_path_buf();
        drop(exchange);
        assert!(!exchange_path.exists());
    }

    #[test]
    fn import_xfdf_recipe_never_carries_the_user_path_to_the_worker() {
        let recipe = MutationRecipe::ImportXfdf {
            source_path: Some(PathBuf::from("chosen-by-user/secret/comments.xfdf")),
            input_name: Some("import-input.xfdf".to_string()),
            xfdf: None,
        };
        let wire = serde_json::to_string(&recipe).unwrap();
        assert!(!wire.contains("secret"), "{wire}");
        let MutationRecipe::ImportXfdf {
            source_path,
            input_name,
            xfdf,
        } = serde_json::from_str(&wire).unwrap()
        else {
            panic!("ImportXfdf round-trip");
        };
        assert_eq!(source_path, None);
        assert_eq!(input_name.as_deref(), Some("import-input.xfdf"));
        assert_eq!(xfdf, None);
        assert_eq!(recipe.operation_name(), "import_xfdf");
    }

    #[test]
    fn test_worker_protocol_v3_scan_sensitive_data_request_roundtrip() {
        let request = JobRequest {
            protocol_version: JOB_WORKER_PROTOCOL_VERSION,
            snapshot_path: PathBuf::from("/tmp/job/snapshot.pdf"),
            credential: Some("pass".to_string()),
            authoritative_job_id: "job-id".to_string(),
            authoritative_session_id: "session-id".to_string(),
            command: JobCommand::ScanSensitiveData {
                patterns: vec![crate::redaction::ScanPatternSpec::Regex(
                    "\\b[0-9]{11}\\b".to_string(),
                )],
            },
        };

        let json = serde_json::to_string(&request).unwrap();
        let deserialized: JobRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.protocol_version, JOB_WORKER_PROTOCOL_VERSION);
        if let JobCommand::ScanSensitiveData { patterns } = deserialized.command {
            assert_eq!(
                patterns,
                [crate::redaction::ScanPatternSpec::Regex(
                    "\\b[0-9]{11}\\b".to_string()
                )]
            );
        } else {
            panic!("Expected ScanSensitiveData command");
        }
    }

    #[test]
    fn protocol_v9_roundtrips_explicit_prepress_identity_without_credentials_in_arguments() {
        let command = JobCommand::GenerateRgbDerivedCoveragePreview {
            content_generation: 9,
            physical_page_index: 4,
            request_id: "preview-request".to_string(),
            threshold_percent: 275.0,
            scale: 1.25,
        };
        let json = serde_json::to_string(&command).unwrap();
        assert!(!json.contains("credential"));
        let decoded: JobCommand = serde_json::from_str(&json).unwrap();
        assert!(
            matches!(decoded, JobCommand::GenerateRgbDerivedCoveragePreview {
            content_generation: 9,
            physical_page_index: 4,
            ref request_id,
            threshold_percent: 275.0,
            scale: 1.25,
        } if request_id == "preview-request")
        );
        assert_eq!(JOB_WORKER_PROTOCOL_VERSION, 12);
    }

    #[test]
    fn test_worker_protocol_v4_sensitive_report_response_and_geometry_status_serialization() {
        use crate::redaction::{
            BoxOrigin, CoordinateSpace, GeometryStatus, GeometryUnit, IntrinsicRotation,
            PageGeometry, PdfPageBox, PdfRect, SensitiveScanItem, SensitiveScanReport,
        };

        let page_geom = PageGeometry {
            coordinate_space: CoordinateSpace::PdfUserSpace,
            unit: GeometryUnit::PdfPoint,
            origin: BoxOrigin::BottomLeft,
            media_box: PdfPageBox {
                left: 0.0,
                bottom: 0.0,
                width: 400.0,
                height: 600.0,
            },
            crop_box: None,
            effective_box: PdfPageBox {
                left: 0.0,
                bottom: 0.0,
                width: 400.0,
                height: 600.0,
            },
            intrinsic_rotation: IntrinsicRotation::Deg0,
        };

        let report = SensitiveScanReport {
            schema_version: 2,
            items: vec![
                SensitiveScanItem {
                    page_index: 0,
                    pattern_index: 0,
                    text_preview: "12345678901".to_string(),
                    geometry_status: GeometryStatus::Resolved,
                    page_geometry: Some(page_geom),
                    source_rects_pdf_points: vec![PdfRect {
                        x: 10.0,
                        y: 20.0,
                        width: 30.0,
                        height: 40.0,
                    }],
                    warnings: vec![],
                },
                SensitiveScanItem {
                    page_index: 1,
                    pattern_index: 1,
                    text_preview: "test@domain.com".to_string(),
                    geometry_status: GeometryStatus::Unresolved,
                    page_geometry: None,
                    source_rects_pdf_points: vec![],
                    warnings: vec![],
                },
            ],
            warnings: vec![],
            truncated: false,
        };

        let response = JobResponse {
            protocol_version: JOB_WORKER_PROTOCOL_VERSION,
            result: Ok(JobResult::SensitiveReport(report)),
        };

        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("\"geometry_status\":\"resolved\""));
        assert!(json.contains("\"geometry_status\":\"unresolved\""));
        assert!(json.contains("\"intrinsic_rotation\":0"));

        let deserialized: JobResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.protocol_version, JOB_WORKER_PROTOCOL_VERSION);
        assert_eq!(format!("{:?}", deserialized), format!("{:?}", response));
    }

    #[test]
    fn test_worker_protocol_version_validation_helpers() {
        // Current version should succeed
        assert!(validate_request_protocol_version(JOB_WORKER_PROTOCOL_VERSION).is_ok());
        assert!(validate_response_protocol_version(JOB_WORKER_PROTOCOL_VERSION).is_ok());

        // Previous version request mismatch -> SESSION_JOB_WORKER_PROTOCOL_ERROR
        let req_err =
            validate_request_protocol_version(JOB_WORKER_PROTOCOL_VERSION - 1).unwrap_err();
        assert_eq!(req_err.code, "SESSION_JOB_WORKER_PROTOCOL_ERROR");

        // Version 2 response mismatch -> SESSION_JOB_WORKER_PROTOCOL_ERROR
        let resp_err = validate_response_protocol_version(2).unwrap_err();
        if let SessionJobOperationError::Failed(f) = resp_err {
            assert_eq!(f.code, "SESSION_JOB_WORKER_PROTOCOL_ERROR");
        } else {
            panic!("Expected SessionJobOperationError::Failed");
        }
    }

    #[test]
    fn fill_form_fields_mutation_round_trips_through_job_worker_dispatch() {
        use crate::forms::fill::{FormFieldEdit, FormFieldValue};
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        crate::forms::test_support::standard_fixture(&snapshot);
        let command = |edits: Vec<FormFieldEdit>, output_name: &str| {
            let command = JobCommand::MutatePdf {
                recipe: MutationRecipe::FillFormFields { edits },
                output_name: output_name.to_string(),
            };
            // The job IPC carries commands as JSON.
            serde_json::from_str::<JobCommand>(&serde_json::to_string(&command).unwrap()).unwrap()
        };

        let result = execute_command(
            directory.path(),
            &snapshot,
            None,
            "form-fill-job",
            "form-fill-session",
            command(
                vec![
                    FormFieldEdit {
                        page_index: 0,
                        annot_index: 0,
                        field_name: "name".to_string(),
                        value: FormFieldValue::Text {
                            text: "Grace".to_string(),
                        },
                    },
                    FormFieldEdit {
                        page_index: 0,
                        annot_index: 7,
                        field_name: "color".to_string(),
                        value: FormFieldValue::Radio,
                    },
                ],
                "filled.pdf",
            ),
        )
        .unwrap();
        let output = directory.path().join("filled.pdf");
        assert!(matches!(
            result,
            JobResult::MutatedFormFill { ref path, .. } if path == &output
        ));
        let widgets = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(&output, None)
                .map_err(|error| error.to_string())?;
            crate::forms::read_page_form_fields(&document, 0).map_err(|error| format!("{error:?}"))
        })
        .unwrap();
        assert_eq!(widgets[0].value.as_deref(), Some("Grace"));
        assert_eq!(
            widgets.iter().find(|w| w.annot_index == 7).unwrap().checked,
            Some(true)
        );

        let failure = execute_command(
            directory.path(),
            &snapshot,
            None,
            "form-fill-job",
            "form-fill-session",
            command(
                vec![FormFieldEdit {
                    page_index: 0,
                    annot_index: 3,
                    field_name: "locked".to_string(),
                    value: FormFieldValue::Text {
                        text: "x".to_string(),
                    },
                }],
                "rejected.pdf",
            ),
        )
        .unwrap_err();
        assert_eq!(failure.code, crate::forms::SESSION_FORM_FILL_INVALID);
        assert!(failure.message.contains("read-only"), "{}", failure.message);
    }

    #[test]
    fn reset_and_flatten_and_xfa_round_trip_through_job_worker_dispatch() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        crate::forms::test_support::standard_fixture(&snapshot);

        // 1. ResetFormFields dispatch
        let reset_cmd: JobCommand = serde_json::from_str(
            &serde_json::to_string(&JobCommand::MutatePdf {
                recipe: MutationRecipe::ResetFormFields { pages: vec![] },
                output_name: "reset.pdf".to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        let reset_res = execute_command(
            directory.path(),
            &snapshot,
            None,
            "form-reset-job",
            "form-reset-session",
            reset_cmd,
        )
        .unwrap();
        let JobResult::MutatedFormReset { path, summary } = reset_res else {
            panic!("expected MutatedFormReset, got {reset_res:?}");
        };
        assert_eq!(path, directory.path().join("reset.pdf"));
        assert!(summary.reset_count >= 1);
        assert_eq!(summary.skipped_read_only_count, 1);

        // 2. FlattenFormFields dispatch
        let flatten_cmd: JobCommand = serde_json::from_str(
            &serde_json::to_string(&JobCommand::MutatePdf {
                recipe: MutationRecipe::FlattenFormFields { pages: vec![] },
                output_name: "flattened.pdf".to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        let flatten_res = execute_command(
            directory.path(),
            &snapshot,
            None,
            "form-flatten-job",
            "form-flatten-session",
            flatten_cmd,
        )
        .unwrap();
        let JobResult::MutatedFormFlatten { path, summary } = flatten_res else {
            panic!("expected MutatedFormFlatten, got {flatten_res:?}");
        };
        assert_eq!(path, directory.path().join("flattened.pdf"));
        assert!(summary.flattened_widget_count >= 10);
        assert!(!summary.signatures_invalidated);

        // 3. XfaFull fails closed with FORM_XFA_UNSUPPORTED on fill, reset, and flatten
        let xfa_snapshot = directory.path().join("xfa-full.pdf");
        crate::forms::test_support::xfa_full_fixture(&xfa_snapshot);
        for recipe in [
            MutationRecipe::FillFormFields {
                edits: vec![crate::forms::fill::FormFieldEdit {
                    page_index: 0,
                    annot_index: 0,
                    field_name: "xfa_fallback".to_string(),
                    value: crate::forms::fill::FormFieldValue::Text {
                        text: "blocked".to_string(),
                    },
                }],
            },
            MutationRecipe::ResetFormFields { pages: vec![] },
            MutationRecipe::FlattenFormFields { pages: vec![] },
        ] {
            let err = execute_command(
                directory.path(),
                &xfa_snapshot,
                None,
                "xfa-job",
                "xfa-session",
                JobCommand::MutatePdf {
                    recipe,
                    output_name: "xfa-out.pdf".to_string(),
                },
            )
            .unwrap_err();
            assert_eq!(err.code, crate::forms::FORM_XFA_UNSUPPORTED);
        }
    }

    #[test]
    fn author_form_fields_mutation_round_trips_through_job_worker_dispatch() {
        use crate::forms::author::{FormAuthorOp, NewField};
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        crate::forms::test_support::standard_fixture(&snapshot);
        let command = |ops: Vec<FormAuthorOp>, output_name: &str| {
            let command = JobCommand::MutatePdf {
                recipe: MutationRecipe::AuthorFormFields { ops },
                output_name: output_name.to_string(),
            };
            serde_json::from_str::<JobCommand>(&serde_json::to_string(&command).unwrap()).unwrap()
        };
        let rect = crate::annotations::NormalizedPageRect {
            x: 0.55,
            y: 0.3,
            width: 0.3,
            height: 0.04,
        };

        let result = execute_command(
            directory.path(),
            &snapshot,
            None,
            "form-author-job",
            "form-author-session",
            command(
                vec![FormAuthorOp::Add {
                    page_index: 0,
                    normalized_rect: rect,
                    field: NewField::Text { multiline: false },
                    name: Some("Email".to_string()),
                }],
                "authored.pdf",
            ),
        )
        .unwrap();
        let output = directory.path().join("authored.pdf");
        assert!(matches!(result, JobResult::File(ref path) if path == &output));
        let widgets = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(&output, None)
                .map_err(|error| error.to_string())?;
            crate::forms::read_page_form_fields(&document, 0).map_err(|error| format!("{error:?}"))
        })
        .unwrap();
        assert!(widgets.iter().any(|widget| widget.field_name == "Email"));

        let failure = execute_command(
            directory.path(),
            &snapshot,
            None,
            "form-author-job",
            "form-author-session",
            command(
                vec![FormAuthorOp::Delete {
                    page_index: 0,
                    annot_index: 0,
                    field_name: "notes".to_string(),
                }],
                "rejected.pdf",
            ),
        )
        .unwrap_err();
        assert_eq!(failure.code, "SESSION_MUTATION_WORKER_FAILED");
        assert!(failure.message.contains("'name'"), "{}", failure.message);
    }

    #[test]
    fn author_form_fields_faz_c_ops_round_trip_through_job_worker_dispatch() {
        use crate::forms::author::{
            DuplicateNaming, FieldAppearancePatch, FieldPropsPatch, FormAuthorOp, NewField,
        };
        use crate::forms::{FormBorderStyle, FormFieldKind, FormFontFamily, PageTabOrder};
        use lopdf::dictionary;
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        let mut fixture = crate::forms::test_support::FormFixture::new();
        fixture.widget(
            dictionary! {
                "FT" => "Tx",
                "T" => crate::forms::test_support::string("fieldA"),
            },
            [50.0, 700.0, 200.0, 720.0],
        );
        fixture.widget(
            dictionary! {
                "FT" => "Tx",
                "T" => crate::forms::test_support::string("fieldB"),
            },
            [50.0, 660.0, 200.0, 680.0],
        );
        fixture.next_page();
        fixture.save(&snapshot, true);

        let command = |ops: Vec<FormAuthorOp>, output_name: &str| {
            let command = JobCommand::MutatePdf {
                recipe: MutationRecipe::AuthorFormFields { ops },
                output_name: output_name.to_string(),
            };
            serde_json::from_str::<JobCommand>(&serde_json::to_string(&command).unwrap()).unwrap()
        };
        let rect = |y: f32| crate::annotations::NormalizedPageRect {
            x: 0.5,
            y,
            width: 0.3,
            height: 0.05,
        };

        let result = execute_command(
            directory.path(),
            &snapshot,
            None,
            "faz-c-job-1",
            "faz-c-session",
            command(
                vec![
                    FormAuthorOp::Add {
                        page_index: 0,
                        normalized_rect: rect(0.2),
                        field: NewField::PushButton {
                            caption: "Onayla".to_string(),
                        },
                        name: None,
                    },
                    FormAuthorOp::Add {
                        page_index: 0,
                        normalized_rect: rect(0.3),
                        field: NewField::Signature {},
                        name: None,
                    },
                    FormAuthorOp::Add {
                        page_index: 0,
                        normalized_rect: rect(0.4),
                        field: NewField::Date {
                            format: "dd.mm.yyyy".to_string(),
                        },
                        name: None,
                    },
                    FormAuthorOp::SetProps {
                        page_index: 0,
                        annot_index: 0,
                        field_name: "fieldA".to_string(),
                        props: FieldPropsPatch {
                            appearance: Some(FieldAppearancePatch {
                                border_color: Some("#1E40AF".to_string()),
                                border_width: Some(2.0),
                                border_style: Some(FormBorderStyle::Dashed),
                                font_family: Some(FormFontFamily::Cour),
                                font_size: Some(11.0),
                                text_color: Some("#111827".to_string()),
                                fill_color: None,
                            }),
                            ..Default::default()
                        },
                    },
                    FormAuthorOp::Duplicate {
                        page_index: 0,
                        annot_index: 1,
                        field_name: "fieldB".to_string(),
                        target_pages: vec![1],
                        naming: DuplicateNaming::Unique,
                    },
                    FormAuthorOp::SetPageTabOrder {
                        page_index: 0,
                        tab_order: Some(PageTabOrder::R),
                    },
                ],
                "faz-c-step1.pdf",
            ),
        )
        .unwrap();
        let step1 = directory.path().join("faz-c-step1.pdf");
        assert!(matches!(result, JobResult::File(ref path) if path == &step1));

        // Second step: ReorderPageWidgets on page 0.
        let p0_before = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(&step1, None)
                .map_err(|error| error.to_string())?;
            crate::forms::read_page_form_fields(&document, 0).map_err(|error| format!("{error:?}"))
        })
        .unwrap();
        assert_eq!(p0_before.len(), 5);
        assert!(p0_before
            .iter()
            .any(|w| w.field_name == "Button1" && w.kind == FormFieldKind::PushButton));
        assert!(p0_before
            .iter()
            .any(|w| w.field_name == "Signature1" && w.kind == FormFieldKind::Signature));
        let reversed: Vec<u32> = p0_before.iter().rev().map(|w| w.annot_index).collect();

        execute_command(
            directory.path(),
            &step1,
            None,
            "faz-c-job-2",
            "faz-c-session",
            command(
                vec![FormAuthorOp::ReorderPageWidgets {
                    page_index: 0,
                    widget_annot_indices: reversed,
                }],
                "faz-c-step2.pdf",
            ),
        )
        .unwrap();
        let step2 = directory.path().join("faz-c-step2.pdf");
        let p0_after = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(&step2, None)
                .map_err(|error| error.to_string())?;
            crate::forms::read_page_form_fields(&document, 0).map_err(|error| format!("{error:?}"))
        })
        .unwrap();
        assert_eq!(
            p0_after.first().unwrap().field_name,
            p0_before.last().unwrap().field_name
        );
    }

    #[test]
    fn detect_form_fields_mutation_round_trips_through_job_worker_dispatch() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        std::fs::write(
            &snapshot,
            crate::forms::test_support::page_pdf(
                "BT /F1 10 Tf 50 700 Td (Email ______________________) Tj ET",
                None,
            ),
        )
        .unwrap();
        let command = |pages: Vec<u32>, output_name: &str| {
            let command = JobCommand::MutatePdf {
                recipe: MutationRecipe::DetectFormFields { pages },
                output_name: output_name.to_string(),
            };
            serde_json::from_str::<JobCommand>(&serde_json::to_string(&command).unwrap()).unwrap()
        };
        let run = |pages: Vec<u32>, output_name: &str| {
            execute_command(
                directory.path(),
                &snapshot,
                None,
                "form-detect-job",
                "form-detect-session",
                command(pages, output_name),
            )
        };

        let result = run(vec![0], "detected.pdf").unwrap();
        let output = directory.path().join("detected.pdf");
        assert!(matches!(result, JobResult::File(ref path) if path == &output));
        let widgets = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
            let document = pdfium
                .load_pdf_from_file(&output, None)
                .map_err(|error| error.to_string())?;
            crate::forms::read_page_form_fields(&document, 0).map_err(|error| format!("{error:?}"))
        })
        .unwrap();
        assert_eq!(
            widgets
                .iter()
                .map(|widget| widget.field_name.as_str())
                .collect::<Vec<_>>(),
            ["Email"]
        );

        let failure = run(vec![1], "rejected.pdf").unwrap_err();
        assert_eq!(failure.code, "SESSION_MUTATION_WORKER_FAILED");
        assert!(
            failure.message.contains("Sayfa 1 yok"),
            "{}",
            failure.message
        );
    }

    #[test]
    fn add_annotation_mutation_round_trips_rect_through_job_worker_dispatch() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/annotations.pdf"),
            &snapshot,
        )
        .unwrap();
        // Asimetrik rect: x≠y ve width≠height olmalı ki eksen takası yakalansın.
        // 612x792 sayfada user space [100 500 150 520]'ye denk gelir.
        let rect = crate::annotations::NormalizedPageRect {
            x: 100.0 / 612.0,
            y: 272.0 / 792.0,
            width: 50.0 / 612.0,
            height: 20.0 / 792.0,
        };

        for (index, annot_type) in ["Highlight", "Underline", "Text"].into_iter().enumerate() {
            let output_name = format!("annotation-{index}.pdf");
            let result = execute_command(
                directory.path(),
                &snapshot,
                None,
                "annotation-round-trip-job",
                "annotation-round-trip-session",
                JobCommand::MutatePdf {
                    recipe: MutationRecipe::AddAnnotation {
                        page_index: 0,
                        annot_type: annot_type.to_string(),
                        normalized_rect: rect.clone(),
                        ink_strokes: None,
                        color: "#FFCC00".to_string(),
                        contents: Some(format!("{annot_type} worker round-trip")),
                        options: None,
                    },
                    output_name: output_name.clone(),
                },
            )
            .unwrap_or_else(|error| panic!("{annot_type} mutation başarısız: {error:?}"));
            let output = directory.path().join(&output_name);
            assert!(matches!(result, JobResult::File(ref path) if path == &output));

            let annotations = crate::pdf_engine::with_pdfium(|pdfium| -> Result<_, String> {
                let document = pdfium
                    .load_pdf_from_file(&output, None)
                    .map_err(|error| error.to_string())?;
                crate::annotations::read_page_annotations(&document, 0)
            })
            .unwrap();
            let added = annotations.last().unwrap();
            assert_eq!(added.annot_type, annot_type);
            let read = added.normalized_rect.as_ref().unwrap();
            for (field, read, written) in [
                ("x", read.x, rect.x),
                ("y", read.y, rect.y),
                ("width", read.width, rect.width),
                ("height", read.height, rect.height),
            ] {
                assert!(
                    (read - written).abs() <= 1e-5,
                    "{annot_type} {field}: okunan {read}, yazılan {written}"
                );
            }
        }
    }

    #[test]
    fn compare_job_reads_only_its_own_input_and_names_password_protected_files() {
        use crate::compare::{text_pdf, ChangeKind, CompareMode, TestPage};
        let page = |lines| TestPage {
            lines,
            crop_box: None,
            rotate: 0,
        };
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        fs::write(&snapshot, text_pdf(&[page(&["version two text"])])).unwrap();
        fs::write(
            directory.path().join("compare-input.pdf"),
            text_pdf(&[page(&["version one text"])]),
        )
        .unwrap();
        let compare = |other_input_name: &str, mode: CompareMode| {
            let command = JobCommand::CompareDocuments {
                other_input_name: other_input_name.to_string(),
                current_is_old: false,
                mode,
            };
            // The job IPC carries commands and results as JSON.
            let command = serde_json::from_str(&serde_json::to_string(&command).unwrap()).unwrap();
            execute_command(
                directory.path(),
                &snapshot,
                None,
                "compare-job",
                "compare-session",
                command,
            )
            .map(|result| {
                serde_json::from_str::<JobResult>(&serde_json::to_string(&result).unwrap()).unwrap()
            })
        };

        let JobResult::Comparison(comparison) =
            compare("compare-input.pdf", CompareMode::Both).unwrap()
        else {
            panic!("compare job returned another result");
        };
        assert_eq!(comparison.mode, CompareMode::Both);
        assert!(!comparison.current_is_old);
        assert_eq!(comparison.changes.len(), 1);
        let change = &comparison.changes[0];
        assert_eq!(change.kind, ChangeKind::Replaced);
        assert_eq!(
            (change.old.text.as_str(), change.new.text.as_str()),
            ("one", "two")
        );
        assert!(comparison.visual.as_ref().unwrap().total_regions >= 1);

        assert_eq!(
            compare("../compare-input.pdf", CompareMode::Both)
                .unwrap_err()
                .code,
            "SESSION_JOB_WORKER_PATH_REJECTED"
        );
        assert_eq!(
            compare("missing.pdf", CompareMode::Both).unwrap_err().code,
            "SESSION_JOB_OUTPUT_READ_FAILED"
        );
        fs::write(directory.path().join("not-a-pdf.pdf"), b"not a pdf").unwrap();
        assert_eq!(
            compare("not-a-pdf.pdf", CompareMode::Both)
                .unwrap_err()
                .code,
            "SESSION_JOB_COMPARE_INPUT_OPEN_FAILED"
        );
        let encrypted =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/encrypted.pdf");
        fs::copy(encrypted, directory.path().join("encrypted.pdf")).unwrap();
        assert_eq!(
            compare("encrypted.pdf", CompareMode::Both)
                .unwrap_err()
                .code,
            "SESSION_JOB_COMPARE_INPUT_PASSWORD_REQUIRED"
        );
    }

    #[test]
    fn compare_job_supports_modes_defaults_missing_mode_to_both_and_honors_cancellation() {
        use crate::compare::{text_pdf, CompareMode, TestPage};
        assert_eq!(JOB_WORKER_PROTOCOL_VERSION, 12);

        let page = |lines| TestPage {
            lines,
            crop_box: None,
            rotate: 0,
        };
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        fs::write(&snapshot, text_pdf(&[page(&["alpha beta"])])).unwrap();
        fs::write(
            directory.path().join("other.pdf"),
            text_pdf(&[page(&["alpha gamma"])]),
        )
        .unwrap();

        // Missing `mode` field in v12 JSON deserializes to CompareMode::Both.
        let legacy_cmd: JobCommand = serde_json::from_value(serde_json::json!({
            "CompareDocuments": {
                "other_input_name": "other.pdf",
                "current_is_old": true
            }
        }))
        .unwrap();
        let JobResult::Comparison(legacy_cmp) = execute_command(
            directory.path(),
            &snapshot,
            None,
            "compare-job-legacy",
            "compare-session",
            legacy_cmd,
        )
        .unwrap() else {
            panic!("expected comparison result");
        };
        assert_eq!(legacy_cmp.mode, CompareMode::Both);
        assert_eq!(legacy_cmp.total_changes, 1);
        assert!(legacy_cmp.visual.as_ref().unwrap().total_regions >= 1);

        // Text-only mode omits visual comparison.
        let text_cmd = JobCommand::CompareDocuments {
            other_input_name: "other.pdf".to_string(),
            current_is_old: true,
            mode: CompareMode::Text,
        };
        let JobResult::Comparison(text_cmp) = execute_command(
            directory.path(),
            &snapshot,
            None,
            "compare-job-text",
            "compare-session",
            text_cmd,
        )
        .unwrap() else {
            panic!("expected comparison result");
        };
        assert_eq!(text_cmp.mode, CompareMode::Text);
        assert_eq!(text_cmp.total_changes, 1);
        assert!(text_cmp.visual.is_none());

        // Visual-only mode skips text extraction.
        let visual_cmd = JobCommand::CompareDocuments {
            other_input_name: "other.pdf".to_string(),
            current_is_old: true,
            mode: CompareMode::Visual,
        };
        let JobResult::Comparison(visual_cmp) = execute_command(
            directory.path(),
            &snapshot,
            None,
            "compare-job-visual",
            "compare-session",
            visual_cmd,
        )
        .unwrap() else {
            panic!("expected comparison result");
        };
        assert_eq!(visual_cmp.mode, CompareMode::Visual);
        assert!(visual_cmp.changes.is_empty());
        assert_eq!((visual_cmp.old_words, visual_cmp.new_words), (0, 0));
        assert!(visual_cmp.visual.as_ref().unwrap().total_regions >= 1);

        // Cooperative cancellation marker aborts before processing.
        fs::write(directory.path().join(PREPRESS_CANCELLATION_MARKER), b"").unwrap();
        for mode in [CompareMode::Both, CompareMode::Text, CompareMode::Visual] {
            let err = execute_command(
                directory.path(),
                &snapshot,
                None,
                "compare-job-cancel",
                "compare-session",
                JobCommand::CompareDocuments {
                    other_input_name: "other.pdf".to_string(),
                    current_is_old: true,
                    mode,
                },
            )
            .unwrap_err();
            assert_eq!(err.code, "SESSION_JOB_WORKER_CANCELLED");
        }
    }

    #[test]
    fn optimized_copy_job_writes_the_copy_and_its_report_into_the_job_directory() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/minimal.pdf"),
            &snapshot,
        )
        .unwrap();
        let images = serde_json::json!({
            "downsample": true, "targetPpi": 150.0, "abovePpi": 225.0,
            "compression": { "kind": "jpeg", "quality": 60 },
        });
        let optimize = |output_name: &str| {
            // The job IPC carries commands as JSON.
            let command = serde_json::from_value(serde_json::json!({
                "OptimizedCopy": {
                    "settings": {
                        "color": images, "gray": images,
                        "removeUnusedXobjects": true, "discardThumbnails": true,
                        "discardAlternateImages": true, "flateUnencoded": true,
                        "objectStreams": true,
                    },
                    "output_name": output_name,
                }
            }))
            .unwrap();
            execute_command(
                directory.path(),
                &snapshot,
                None,
                "optimize-job",
                "optimize-session",
                command,
            )
        };
        let result = optimize("optimized-copy.pdf").unwrap();
        let output = directory.path().join("optimized-copy.pdf");
        let JobResult::OptimizedCopy { path, report } = result else {
            panic!("expected an optimized copy");
        };
        assert_eq!(path, output);
        assert_eq!(report.output_bytes, fs::metadata(&output).unwrap().len());
        assert!(fs::read(&output).unwrap().starts_with(b"%PDF-"));
        assert_eq!(
            optimize("../outside.pdf").unwrap_err().code,
            "SESSION_JOB_WORKER_PATH_REJECTED"
        );
    }

    #[test]
    fn export_document_job_writes_the_office_file_into_the_job_directory() {
        use crate::document_export::{sample_pdf, DocumentExportFormat};
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        fs::write(&snapshot, sample_pdf(0)).unwrap();
        let export_pages = |format, pages: Vec<u32>, output_name: &str| {
            let command = JobCommand::ExportDocument {
                format,
                title: "Rapor".to_string(),
                pages,
                output_name: output_name.to_string(),
            };
            // The job IPC carries commands as JSON.
            let command = serde_json::from_str(&serde_json::to_string(&command).unwrap()).unwrap();
            execute_command(
                directory.path(),
                &snapshot,
                None,
                "export-job",
                "export-session",
                command,
            )
        };
        let export = |format, output_name: &str| export_pages(format, vec![0], output_name);

        let result = export(DocumentExportFormat::Docx, "document-export.docx").unwrap();
        let output = directory.path().join("document-export.docx");
        assert!(matches!(result, JobResult::File(ref path) if path == &output));
        assert!(fs::read(&output).unwrap().starts_with(b"PK\x03\x04"));
        let html = export(DocumentExportFormat::Html, "document-export.html").unwrap();
        assert!(matches!(html, JobResult::File(_)));
        assert!(
            fs::read_to_string(directory.path().join("document-export.html"))
                .unwrap()
                .contains("Quarterly Report")
        );
        assert_eq!(
            export(DocumentExportFormat::Rtf, "../outside.rtf")
                .unwrap_err()
                .code,
            "SESSION_JOB_WORKER_PATH_REJECTED"
        );
        for pages in [vec![], vec![1]] {
            assert_eq!(
                export_pages(DocumentExportFormat::Rtf, pages, "document-export.rtf")
                    .unwrap_err()
                    .code,
                "SESSION_JOB_INVALID_PAGE_SELECTION"
            );
        }
        assert_eq!(
            serde_json::to_value(DocumentExportFormat::Pptx).unwrap(),
            serde_json::json!("pptx")
        );
    }

    fn notes_header() -> crate::notes_export::NotesHeader {
        crate::notes_export::NotesHeader {
            title: "notlar.pdf".to_string(),
            created_at_unix_ms: 1_794_308_580_000,
            utc_offset_minutes: 180,
        }
    }

    fn export_notes(directory: &Path, snapshot: &Path) -> Result<JobResult, JobFailure> {
        let command = JobCommand::ExportNotesMarkdown {
            header: notes_header(),
            output_name: crate::notes_export::NOTES_OUTPUT_NAME.to_string(),
        };
        // The job IPC carries commands as JSON.
        let command = serde_json::from_str(&serde_json::to_string(&command).unwrap()).unwrap();
        execute_command(
            directory,
            snapshot,
            None,
            "notes-job",
            "notes-session",
            command,
        )
    }

    #[test]
    fn export_notes_job_writes_markdown_and_refuses_empty_or_cancelled_jobs() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        let output = directory
            .path()
            .join(crate::notes_export::NOTES_OUTPUT_NAME);
        fs::write(&snapshot, crate::notes_export::notes_fixture_pdf()).unwrap();

        let result = export_notes(directory.path(), &snapshot).unwrap();
        assert!(matches!(result, JobResult::File(ref path) if path == &output));
        let markdown = fs::read_to_string(&output).unwrap();
        assert!(markdown.starts_with(
            "# Notlar: notlar.pdf\n\n*Oluşturulma tarihi: 2026-11-10 14:03 (UTC+03:00)*"
        ));
        assert!(markdown.contains("\n## Sayfa i (1)\n"));
        assert!(markdown.contains("> Highlighted passage"));
        assert!(markdown.contains("\n## Sayfa 1 (2)\n"));

        // A document without annotations: typed error, no file.
        fs::remove_file(&output).unwrap();
        fs::write(&snapshot, crate::document_export::sample_pdf(0)).unwrap();
        assert_eq!(
            export_notes(directory.path(), &snapshot).unwrap_err().code,
            crate::notes_export::NOTES_EXPORT_EMPTY
        );
        assert!(!output.exists());

        // The cooperative cancellation marker stops the worker before any page; no file.
        fs::write(&snapshot, crate::notes_export::notes_fixture_pdf()).unwrap();
        fs::write(directory.path().join(PREPRESS_CANCELLATION_MARKER), b"").unwrap();
        assert_eq!(
            export_notes(directory.path(), &snapshot).unwrap_err().code,
            "SESSION_JOB_WORKER_CANCELLED"
        );
        assert!(!output.exists());
    }

    #[test]
    fn notes_export_job_reads_the_corpus_annotation_fixture_and_rejects_annotation_free_pdfs() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf");
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        let output = directory
            .path()
            .join(crate::notes_export::NOTES_OUTPUT_NAME);

        fs::copy(fixtures.join("annotations.pdf"), &snapshot).unwrap();
        assert!(matches!(
            export_notes(directory.path(), &snapshot).unwrap(),
            JobResult::File(ref path) if path == &output
        ));
        let markdown = fs::read_to_string(&output).unwrap();
        assert!(markdown.contains("1 açıklama, 1 sayfa."));
        assert!(markdown.contains("\n## Sayfa 1\n\n**1. Metin notu**"));
        assert!(markdown.contains("\nFixture note\n"));

        fs::remove_file(&output).unwrap();
        fs::copy(fixtures.join("minimal.pdf"), &snapshot).unwrap();
        assert_eq!(
            export_notes(directory.path(), &snapshot).unwrap_err().code,
            crate::notes_export::NOTES_EXPORT_EMPTY
        );
        assert!(!output.exists());
    }

    #[test]
    fn notes_export_job_publishes_the_validated_file_atomically_and_honours_cancellation() {
        use crate::document_session::{run_notes_export_job, SessionJobContext};
        let job_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let snapshot = job_dir.path().join("snapshot.pdf");
        fs::write(&snapshot, crate::notes_export::notes_fixture_pdf()).unwrap();
        let target = target_dir.path().join("Notlar.md");

        let context = SessionJobContext::detached(snapshot.clone(), None, "notes-session");
        run_notes_export_job(&context, notes_header(), &target).unwrap();
        let published = fs::read_to_string(&target).unwrap();
        assert_eq!(
            published,
            fs::read_to_string(job_dir.path().join(crate::notes_export::NOTES_OUTPUT_NAME))
                .unwrap()
        );
        assert!(published.contains("Highlighted passage"));

        // An annotation-free document leaves an existing target untouched.
        fs::write(&target, "eski").unwrap();
        fs::write(&snapshot, crate::document_export::sample_pdf(0)).unwrap();
        let empty = run_notes_export_job(&context, notes_header(), &target).unwrap_err();
        assert!(matches!(
            empty,
            SessionJobOperationError::Failed(ref failure)
                if failure.code == crate::notes_export::NOTES_EXPORT_EMPTY
        ));
        assert_eq!(fs::read_to_string(&target).unwrap(), "eski");

        // A cancelled job never publishes.
        fs::write(&snapshot, crate::notes_export::notes_fixture_pdf()).unwrap();
        let cancelled_target = target_dir.path().join("iptal.md");
        let cancelled = SessionJobContext::detached(snapshot, None, "notes-session");
        cancelled.cancellation.token().cancel();
        assert!(matches!(
            run_notes_export_job(&cancelled, notes_header(), &cancelled_target),
            Err(SessionJobOperationError::Cancelled(_))
        ));
        assert!(!cancelled_target.exists());
    }

    #[test]
    fn text_job_output_validation_rejects_invalid_utf8_empty_and_oversized_files() {
        use crate::document_session::{validate_job_text_output, SessionJobContext};
        let job_dir = tempfile::tempdir().unwrap();
        let context =
            SessionJobContext::detached(job_dir.path().join("snapshot.pdf"), None, "notes");
        let check = |name: &str, bytes: &[u8], max: u64| {
            let path = job_dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            validate_job_text_output(&context, &path, max).map(drop)
        };
        let code = |result: Result<(), SessionJobOperationError>| match result {
            Err(SessionJobOperationError::Failed(failure)) => failure.code,
            other => panic!("expected a failure, got {other:?}"),
        };
        assert!(check("ok.md", "# Notlar\n".as_bytes(), 64).is_ok());
        assert_eq!(
            code(check("bad.md", &[b'#', 0xff, 0xfe], 64)),
            "SESSION_JOB_OUTPUT_INVALID"
        );
        assert_eq!(
            code(check("empty.md", b"", 64)),
            "SESSION_JOB_OUTPUT_INVALID"
        );
        assert_eq!(
            code(check("big.md", &[b'a'; 65], 64)),
            "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED"
        );
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), "x").unwrap();
        assert_eq!(
            code(validate_job_text_output(&context, outside.path(), 64).map(drop)),
            "SESSION_JOB_WORKER_PATH_REJECTED"
        );
    }

    #[test]
    fn prepare_print_lays_out_sheets_when_a_layout_is_given() {
        use crate::print_imposition::{
            PrintBookletSides, PrintLabelFill, PrintLabelOrder, PrintLayoutRequest, PrintMode,
            PrintOrientation,
        };
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        crate::forms::test_support::standard_fixture(&snapshot);
        let prepare = |pages: Option<Vec<u32>>, layout: Option<PrintLayoutRequest>| {
            let command = JobCommand::PreparePrint {
                pages,
                layout,
                output_name: "print-ready.pdf".to_string(),
            };
            // The job IPC carries commands as JSON.
            let command = serde_json::from_str(&serde_json::to_string(&command).unwrap()).unwrap();
            execute_command(
                directory.path(),
                &snapshot,
                None,
                "print-job",
                "print-session",
                command,
            )
        };
        let sheets = || {
            let pdfium = crate::pdf_engine::get_pdfium().unwrap();
            let document = pdfium
                .load_pdf_from_file(&directory.path().join("print-ready.pdf"), None)
                .unwrap();
            let page = document.pages().get(0).unwrap();
            (
                usize::from(document.pages().len()),
                page.width().value > page.height().value,
            )
        };
        let booklet = PrintLayoutRequest {
            paper: "A4".into(),
            orientation: PrintOrientation::Auto,
            duplex: None,
            mode: PrintMode::Booklet {
                sides: PrintBookletSides::Both,
                right_binding: false,
            },
        };
        assert!(matches!(
            prepare(None, Some(booklet.clone())).unwrap(),
            JobResult::File(_)
        ));
        // One page pads to four: one sheet, both sides, landscape.
        assert_eq!(sheets(), (2, true));

        // Labels layout roundtrips through job IPC and produces portrait A4 label sheet.
        let labels = PrintLayoutRequest {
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
        };
        assert!(matches!(
            prepare(Some(vec![0]), Some(labels)).unwrap(),
            JobResult::File(_)
        ));
        assert_eq!(sheets(), (1, false));

        // Invalid label grid is rejected cleanly by the worker.
        let invalid_labels = PrintLayoutRequest {
            paper: "A4".into(),
            orientation: PrintOrientation::Auto,
            duplex: None,
            mode: PrintMode::Labels {
                columns: 0,
                rows: 7,
                margin_top_points: 0.0,
                margin_bottom_points: 0.0,
                margin_left_points: 0.0,
                margin_right_points: 0.0,
                horizontal_gap_points: 0.0,
                vertical_gap_points: 0.0,
                order: PrintLabelOrder::Horizontal,
                fill: PrintLabelFill::PerPage,
                start_position: 1,
                border: false,
                auto_rotate: true,
            },
        };
        assert_eq!(
            prepare(Some(vec![0]), Some(invalid_labels))
                .unwrap_err()
                .code,
            "SESSION_JOB_PRINT_LAYOUT_INVALID"
        );

        // Without a layout the selected pages are copied as they are.
        assert!(matches!(
            prepare(Some(vec![0]), None).unwrap(),
            JobResult::File(_)
        ));
        assert_eq!(sheets().0, 1);
        // The old wire shape, without `layout`, still reads.
        let old: JobCommand = serde_json::from_value(serde_json::json!({
            "PreparePrint": { "pages": null, "output_name": "print-ready.pdf" }
        }))
        .unwrap();
        assert!(matches!(old, JobCommand::PreparePrint { layout: None, .. }));
        assert_eq!(
            prepare(Some(vec![5]), Some(booklet)).unwrap_err().code,
            "SESSION_JOB_INVALID_PAGE_SELECTION"
        );
    }

    fn signature_fixture(directory: &Path, relative: &str, as_name: &str) -> PathBuf {
        let target = directory.join(as_name);
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(relative),
            &target,
        )
        .unwrap();
        target
    }

    /// The worker answers over JSON IPC; the report must survive the round trip.
    fn through_ipc(result: JobResult) -> JobResult {
        serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap()
    }

    fn pdfium_signature_count(path: &Path) -> usize {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let document =
            crate::pdf_engine::open_pdfium_doc(&pdfium, &path.to_string_lossy(), None).unwrap();
        usize::from(document.signatures().len())
    }

    const SIGNED: &str = "sanitization/signature.pdf";
    const UNSIGNED: &str = "pdf/minimal.pdf";

    #[test]
    fn split_reports_that_the_snapshot_signatures_do_not_survive() {
        for (source, expected) in [(SIGNED, true), (UNSIGNED, false)] {
            let directory = tempfile::tempdir().unwrap();
            let snapshot = signature_fixture(directory.path(), source, "snapshot.pdf");
            let result = execute_command(
                directory.path(),
                &snapshot,
                None,
                "split-signature-job",
                "split-signature-session",
                JobCommand::SplitPdf {
                    ranges: vec![(0, 0)],
                },
            )
            .unwrap();
            let JobResult::SplitCopies { paths, report } = through_ipc(result) else {
                panic!("expected split copies");
            };
            assert_eq!(report.signatures_invalidated, expected, "{source}");
            assert_eq!(paths.len(), 1);
            assert_eq!(pdfium_signature_count(&paths[0]), 0, "{source}");
        }
    }

    #[test]
    fn merge_reports_signatures_of_the_snapshot_and_of_added_inputs() {
        for (snapshot_source, added_source, expected) in [
            (SIGNED, UNSIGNED, true),
            (UNSIGNED, SIGNED, true),
            (UNSIGNED, UNSIGNED, false),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let snapshot = signature_fixture(directory.path(), snapshot_source, "snapshot.pdf");
            signature_fixture(directory.path(), added_source, "merge-input-0.pdf");
            let result = execute_command(
                directory.path(),
                &snapshot,
                None,
                "merge-signature-job",
                "merge-signature-session",
                JobCommand::MergePdf {
                    additional_input_names: vec!["merge-input-0.pdf".to_string()],
                    output_name: "merge-output.pdf".to_string(),
                },
            )
            .unwrap();
            let JobResult::MergedCopy { path, report } = through_ipc(result) else {
                panic!("expected a merged copy");
            };
            let case = format!("{snapshot_source} + {added_source}");
            assert_eq!(report.signatures_invalidated, expected, "{case}");
            assert_eq!(pdfium_signature_count(&path), 0, "{case}");
        }
    }

    #[test]
    fn security_copy_job_reports_invalidated_signatures() {
        use crate::document_security::{
            EncryptionMethod, PermissionSet, PrintPermission, ProtectionSettings, SecurityOp,
        };
        let protect = SecurityOp::Protect {
            settings: ProtectionSettings {
                user_password: zeroize::Zeroizing::new("acma".to_string()),
                owner_password: zeroize::Zeroizing::new(String::new()),
                method: EncryptionMethod::Aes256,
                permissions: PermissionSet {
                    print: PrintPermission::HighResolution,
                    modify: true,
                    copy: true,
                    annotate: true,
                    fill_forms: true,
                    assemble: true,
                },
                encrypt_metadata: true,
            },
        };
        for (source, expected) in [(SIGNED, true), (UNSIGNED, false)] {
            let directory = tempfile::tempdir().unwrap();
            let snapshot = signature_fixture(directory.path(), source, "snapshot.pdf");
            let result = execute_command(
                directory.path(),
                &snapshot,
                None,
                "security-signature-job",
                "security-signature-session",
                JobCommand::SecurityCopy {
                    op: protect.clone(),
                    output_name: "security-copy.pdf".to_string(),
                },
            )
            .unwrap();
            let JobResult::SecurityCopy { path, report } = through_ipc(result) else {
                panic!("expected a security copy");
            };
            assert_eq!(path, directory.path().join("security-copy.pdf"));
            assert_eq!(report.signatures_invalidated, expected, "{source}");
        }
    }

    #[test]
    fn checked_ocr_render_width_enforces_height_and_rgba_limits() {
        assert_eq!(checked_ocr_render_width(612.0, 792.0, 2.0).unwrap(), 1224);
        // Tall narrow page whose width * scale <= 16_384 but height * scale >> 16_384.
        let err = checked_ocr_render_width(2_000.0, 100_000.0, 2.0).unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_INVALID_RENDER_PARAMETERS");
        // Both scaled dimensions <= 16_384, but total RGBA > 256 MiB.
        let err = checked_ocr_render_width(6_000.0, 6_000.0, 2.0).unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_INVALID_RENDER_PARAMETERS");
    }

    #[test]
    fn semantic_text_budget_enforces_cumulative_char_and_byte_caps() {
        let mut chars = 0usize;
        let mut bytes = 0usize;
        accumulate_semantic_text_budget(&mut chars, &mut bytes, "merhaba", 10, 20).unwrap();
        assert_eq!(chars, 7);
        assert_eq!(bytes, 7);

        let err =
            accumulate_semantic_text_budget(&mut chars, &mut bytes, "dunya", 10, 100).unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED");

        let mut chars_mb = 0usize;
        let mut bytes_mb = 0usize;
        // 3 four-byte chars = 3 chars (under 10), 12 bytes (over 10 bytes cap).
        let err = accumulate_semantic_text_budget(&mut chars_mb, &mut bytes_mb, "🎉🎉🎉", 10, 10)
            .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED");
    }

    fn write_sized_test_pdf(path: &Path, page_payload_bytes: &[usize]) {
        use lopdf::{dictionary, Document, Object, Stream};

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(page_payload_bytes.len());
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
        for &payload_size in page_payload_bytes {
            let width: i64 = 64;
            let height: i64 = ((payload_size / (64 * 3)).max(1)) as i64;
            let pixel_len = (width * height * 3) as usize;
            let mut pixels = Vec::with_capacity(pixel_len);
            for _ in 0..pixel_len {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                pixels.push((rng & 0xFF) as u8);
            }
            let image_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => width,
                    "Height" => height,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                },
                pixels,
            ));
            let resources_id = doc.add_object(dictionary! {
                "XObject" => dictionary! {
                    "Im0" => image_id,
                },
            });
            let content_id = doc.add_object(Stream::new(
                dictionary! {},
                b"q 200 0 0 200 50 50 cm /Im0 Do Q\n".to_vec(),
            ));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => resources_id,
                "Contents" => content_id,
            });
            kids.push(Object::Reference(page_id));
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_payload_bytes.len() as i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    fn pdfium_page_count(path: &Path) -> u32 {
        let pdfium = crate::pdf_engine::get_pdfium().unwrap();
        let document =
            crate::pdf_engine::open_pdfium_doc(&pdfium, &path.to_string_lossy(), None).unwrap();
        u32::from(document.pages().len())
    }

    #[test]
    fn validate_split_max_bytes_enforces_bounds() {
        assert!(validate_split_max_bytes(0).is_err());
        assert!(validate_split_max_bytes(MIN_SPLIT_MAX_BYTES - 1).is_err());
        assert!(validate_split_max_bytes(MIN_SPLIT_MAX_BYTES).is_ok());
        assert!(validate_split_max_bytes(10 * 1024 * 1024).is_ok());
        assert!(validate_split_max_bytes(MAX_SPLIT_MAX_BYTES).is_ok());
        assert!(validate_split_max_bytes(MAX_SPLIT_MAX_BYTES + 1).is_err());
    }

    #[test]
    fn find_max_fitting_end_uses_logarithmic_trials_and_handles_edge_cases() {
        // 10_000 pages of 100 bytes each + 500 byte overhead, limit allows 731 pages.
        let mut trials = 0usize;
        let (end, exceeds) = find_max_fitting_end(0, 9_999, 500 + 731 * 100, |s, e| {
            trials += 1;
            Ok(500 + u64::from(e - s + 1) * 100)
        })
        .unwrap();
        assert_eq!(end, 730);
        assert!(!exceeds);
        assert!(trials <= 25, "expected O(log k) trials, got {trials}");

        // Single oversized page.
        let (end, exceeds) = find_max_fitting_end(3, 10, 10_240, |s, e| {
            assert_eq!((s, e), (3, 3));
            Ok(20_000)
        })
        .unwrap();
        assert_eq!(end, 3);
        assert!(exceeds);

        // Single remaining page that fits.
        let (end, exceeds) = find_max_fitting_end(5, 5, 10_240, |_, _| Ok(5_000)).unwrap();
        assert_eq!(end, 5);
        assert!(!exceeds);

        // All remaining pages fit.
        let (end, exceeds) =
            find_max_fitting_end(2, 9, 100_000, |s, e| Ok(u64::from(e - s + 1) * 1_000)).unwrap();
        assert_eq!(end, 9);
        assert!(!exceeds);
    }

    #[test]
    fn split_by_size_packs_multiple_parts_and_removes_trial_file() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        // 6 pages * ~5 KB each => total > 30 KB; with 14 KB limit we get multiple chunks.
        write_sized_test_pdf(&snapshot, &[5_000, 5_000, 5_000, 5_000, 5_000, 5_000]);
        let max_bytes = 14 * 1024;

        let result = execute_command(
            directory.path(),
            &snapshot,
            None,
            "split-size-job",
            "split-size-session",
            JobCommand::SplitPdfBySize { max_bytes },
        )
        .unwrap();
        let JobResult::SplitBySizeCopies { parts, report } = through_ipc(result) else {
            panic!("expected SplitBySizeCopies");
        };
        assert!(!report.signatures_invalidated);
        assert!(
            parts.len() > 1,
            "expected multiple parts, got {}",
            parts.len()
        );
        assert!(
            !directory
                .path()
                .join(SPLIT_BY_SIZE_TRIAL_FILE_NAME)
                .exists(),
            "trial file must be removed before returning"
        );

        let mut expected_start = 0u32;
        for (idx, part) in parts.iter().enumerate() {
            assert_eq!(part.start_page, expected_start);
            assert!(part.end_page >= part.start_page);
            assert!(!part.exceeds_limit);
            assert!(
                part.byte_size <= max_bytes,
                "part {idx} exceeded max_bytes: {} > {max_bytes}",
                part.byte_size
            );
            assert_eq!(
                part.path.file_name().unwrap().to_str().unwrap(),
                split_output_file_name(idx, part.start_page)
            );
            assert_eq!(fs::metadata(&part.path).unwrap().len(), part.byte_size);
            assert_eq!(
                pdfium_page_count(&part.path),
                part.end_page - part.start_page + 1
            );
            expected_start = part.end_page + 1;
        }
        assert_eq!(expected_start, 6);
    }

    #[test]
    fn split_by_size_marks_single_oversized_page_and_continues() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = directory.path().join("snapshot.pdf");
        // Page 0: ~2 KB, Page 1: ~20 KB (> 12 KB limit), Page 2: ~2 KB
        write_sized_test_pdf(&snapshot, &[2_000, 20_000, 2_000]);
        let max_bytes = 12 * 1024;

        let result = execute_command(
            directory.path(),
            &snapshot,
            None,
            "split-size-oversized-job",
            "split-size-oversized-session",
            JobCommand::SplitPdfBySize { max_bytes },
        )
        .unwrap();
        let JobResult::SplitBySizeCopies { parts, .. } = through_ipc(result) else {
            panic!("expected SplitBySizeCopies");
        };
        assert_eq!(parts.len(), 3);
        assert_eq!(
            (
                parts[0].start_page,
                parts[0].end_page,
                parts[0].exceeds_limit
            ),
            (0, 0, false)
        );
        assert!(parts[0].byte_size <= max_bytes);
        assert_eq!(
            (
                parts[1].start_page,
                parts[1].end_page,
                parts[1].exceeds_limit
            ),
            (1, 1, true)
        );
        assert!(parts[1].byte_size > max_bytes);
        assert_eq!(
            (
                parts[2].start_page,
                parts[2].end_page,
                parts[2].exceeds_limit
            ),
            (2, 2, false)
        );
        assert!(parts[2].byte_size <= max_bytes);
        assert!(!directory
            .path()
            .join(SPLIT_BY_SIZE_TRIAL_FILE_NAME)
            .exists());
    }

    #[test]
    fn split_by_size_rejects_invalid_max_bytes_and_honors_cancellation() {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = signature_fixture(directory.path(), UNSIGNED, "snapshot.pdf");

        for invalid in [0, MIN_SPLIT_MAX_BYTES - 1, MAX_SPLIT_MAX_BYTES + 1] {
            let err = execute_command(
                directory.path(),
                &snapshot,
                None,
                "split-size-invalid-job",
                "split-size-invalid-session",
                JobCommand::SplitPdfBySize { max_bytes: invalid },
            )
            .unwrap_err();
            assert_eq!(err.code, "SESSION_JOB_INVALID_SPLIT_SIZE");
        }

        fs::write(directory.path().join(PREPRESS_CANCELLATION_MARKER), b"").unwrap();
        let err = execute_command(
            directory.path(),
            &snapshot,
            None,
            "split-size-cancel-job",
            "split-size-cancel-session",
            JobCommand::SplitPdfBySize {
                max_bytes: MIN_SPLIT_MAX_BYTES,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_WORKER_CANCELLED");
        assert!(!directory
            .path()
            .join(SPLIT_BY_SIZE_TRIAL_FILE_NAME)
            .exists());
    }

    #[test]
    fn split_by_size_reports_signature_invalidation_for_signed_snapshots() {
        for (source, expected) in [(SIGNED, true), (UNSIGNED, false)] {
            let directory = tempfile::tempdir().unwrap();
            let snapshot = signature_fixture(directory.path(), source, "snapshot.pdf");
            let result = execute_command(
                directory.path(),
                &snapshot,
                None,
                "split-size-sig-job",
                "split-size-sig-session",
                JobCommand::SplitPdfBySize {
                    max_bytes: 1024 * 1024,
                },
            )
            .unwrap();
            let JobResult::SplitBySizeCopies { parts, report } = through_ipc(result) else {
                panic!("expected SplitBySizeCopies");
            };
            assert_eq!(report.signatures_invalidated, expected, "{source}");
            assert_eq!(parts.len(), 1);
            assert_eq!(pdfium_signature_count(&parts[0].path), 0, "{source}");
        }
    }

    #[test]
    fn mutation_recipe_required_permission_and_encrypted_support_match_blueprint() {
        use crate::pdf_permissions::RequiredPermission;

        let rect = NormalizedPageRect {
            x: 0.1,
            y: 0.1,
            width: 0.2,
            height: 0.2,
        };
        assert_eq!(
            MutationRecipe::RotatePage {
                page_index: 0,
                degrees: 90
            }
            .required_permission(),
            RequiredPermission::Assemble
        );
        assert_eq!(
            MutationRecipe::DeletePages {
                page_indices: vec![0]
            }
            .required_permission(),
            RequiredPermission::Assemble
        );
        assert_eq!(
            MutationRecipe::ReorderPages {
                page_order: vec![0]
            }
            .required_permission(),
            RequiredPermission::Assemble
        );
        assert_eq!(
            MutationRecipe::InsertBlankPage {
                at_index: 0,
                width: 612.0,
                height: 792.0
            }
            .required_permission(),
            RequiredPermission::Assemble
        );
        assert_eq!(
            MutationRecipe::ImportPages {
                source_path: None,
                input_name: None,
                source_pages: vec![0],
                at_index: 0,
                replace_count: 0,
            }
            .required_permission(),
            RequiredPermission::Assemble
        );
        assert_eq!(
            MutationRecipe::SetOutline { tree: vec![] }.required_permission(),
            RequiredPermission::Assemble
        );
        assert_eq!(
            MutationRecipe::AddAnnotation {
                page_index: 0,
                annot_type: "Text".into(),
                normalized_rect: rect,
                ink_strokes: None,
                color: "#ff0000".into(),
                contents: None,
                options: None,
            }
            .required_permission(),
            RequiredPermission::Annotate
        );
        assert_eq!(
            MutationRecipe::AddAnnotationReply {
                page_index: 0,
                parent_annot_id: "0".into(),
                contents: "hi".into(),
                author: None,
            }
            .required_permission(),
            RequiredPermission::Annotate
        );
        assert_eq!(
            MutationRecipe::DeleteAnnotation {
                page_index: 0,
                annot_id: "0".into(),
            }
            .required_permission(),
            RequiredPermission::Annotate
        );
        assert_eq!(
            MutationRecipe::FillFormFields { edits: vec![] }.required_permission(),
            RequiredPermission::FillForms
        );
        assert_eq!(
            MutationRecipe::ResetFormFields { pages: vec![] }.required_permission(),
            RequiredPermission::FillForms
        );
        assert_eq!(
            MutationRecipe::ImportXfdf {
                source_path: None,
                input_name: None,
                xfdf: None,
            }
            .required_permission(),
            RequiredPermission::FillForms
        );
        assert_eq!(
            MutationRecipe::AuthorFormFields { ops: vec![] }.required_permission(),
            RequiredPermission::AuthorForms
        );
        assert_eq!(
            MutationRecipe::DetectFormFields { pages: vec![] }.required_permission(),
            RequiredPermission::AuthorForms
        );
        assert_eq!(
            MutationRecipe::SetMetadata {
                metadata: Default::default()
            }
            .required_permission(),
            RequiredPermission::Modify
        );
        assert_eq!(
            MutationRecipe::SetPageLabels { ranges: vec![] }.required_permission(),
            RequiredPermission::Modify
        );
        assert_eq!(
            MutationRecipe::ExtractPages {
                page_order: vec![0]
            }
            .required_permission(),
            RequiredPermission::Modify
        );
        assert_eq!(
            MutationRecipe::FlattenFormFields { pages: vec![] }.required_permission(),
            RequiredPermission::Modify
        );

        assert!(!MutationRecipe::ExtractPages {
            page_order: vec![0]
        }
        .supports_encrypted_documents());
        assert!(!MutationRecipe::FlattenFormFields { pages: vec![] }.supports_encrypted_documents());
        assert!(MutationRecipe::RotatePage {
            page_index: 0,
            degrees: 90
        }
        .supports_encrypted_documents());
    }

    #[test]
    fn validate_mutation_output_uses_credential_and_rejects_stripped_encryption() {
        let dir = tempfile::tempdir().unwrap();
        let encrypted_src =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/encrypted.pdf");
        let plain_src =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/minimal.pdf");
        let snapshot = dir.path().join("snapshot.pdf");
        let encrypted_out = dir.path().join("encrypted-out.pdf");
        let decrypted_out = dir.path().join("decrypted-out.pdf");
        fs::copy(&encrypted_src, &snapshot).unwrap();
        fs::copy(&encrypted_src, &encrypted_out).unwrap();
        fs::copy(&plain_src, &decrypted_out).unwrap();

        // Matching encrypted output with valid credential passes.
        let ok = execute_command(
            dir.path(),
            &snapshot,
            Some("fixture-password"),
            "val-enc-ok",
            "val-enc-session",
            JobCommand::ValidateMutationOutput {
                output_name: "encrypted-out.pdf".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(ok, JobResult::MutationValidated));

        // Silently decrypted output is rejected.
        let err = execute_command(
            dir.path(),
            &snapshot,
            Some("fixture-password"),
            "val-enc-strip",
            "val-enc-session",
            JobCommand::ValidateMutationOutput {
                output_name: "decrypted-out.pdf".to_string(),
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_MUTATION_VALIDATION_INVARIANT_FAILED");
        assert!(
            err.message.contains("şifrelemesini kaybetti"),
            "{}",
            err.message
        );
    }

    #[test]
    fn encrypted_extract_pages_and_flatten_form_fields_fail_closed_in_job_worker() {
        let dir = tempfile::tempdir().unwrap();
        let encrypted_src =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/encrypted.pdf");
        let snapshot = dir.path().join("snapshot.pdf");
        fs::copy(&encrypted_src, &snapshot).unwrap();

        for recipe in [
            MutationRecipe::ExtractPages {
                page_order: vec![0],
            },
            MutationRecipe::FlattenFormFields { pages: vec![] },
        ] {
            let err = execute_command(
                dir.path(),
                &snapshot,
                Some("fixture-password"),
                "enc-unsupported-job",
                "enc-unsupported-session",
                JobCommand::MutatePdf {
                    recipe,
                    output_name: "out.pdf".to_string(),
                },
            )
            .unwrap_err();
            assert_eq!(
                err.code,
                crate::pdf_permissions::DOCUMENT_SESSION_ENCRYPTED_UNSUPPORTED
            );
            assert!(err.message.contains("desteklenmiyor"), "{}", err.message);
            assert!(!dir.path().join("out.pdf").exists());
        }
    }

    #[test]
    fn extract_pages_text_preserves_order_all_pages_and_camel_case_json() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("snapshot.pdf");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/reorder-rich.pdf"),
            &snapshot,
        )
        .unwrap();

        let JobResult::ExtractedPagesText(all_pages) = execute_command(
            dir.path(),
            &snapshot,
            None,
            "extract-pages-all",
            "extract-pages-session",
            JobCommand::ExtractPagesText { pages: vec![] },
        )
        .unwrap() else {
            panic!("expected ExtractedPagesText");
        };

        assert_eq!(all_pages.total_page_count, 3);
        assert_eq!(all_pages.pages.len(), 3);
        assert_eq!(
            all_pages
                .pages
                .iter()
                .map(|entry| entry.page_index)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert!(all_pages.pages[0].text.contains("PAGE-ONE"));
        assert!(all_pages.pages[1].text.contains("PAGE-TWO"));
        assert!(all_pages.pages[2].text.contains("PAGE-THREE"));
        for entry in &all_pages.pages {
            assert!(!entry.text.trim().is_empty());
            assert!(
                !entry.text.contains("--- Sayfa"),
                "structured text must not inject page delimiters: {:?}",
                entry.text
            );
        }

        // Non-empty pages preserves exact requested order (e.g. reordered viewer pages).
        let JobResult::ExtractedPagesText(subset) = execute_command(
            dir.path(),
            &snapshot,
            None,
            "extract-pages-subset",
            "extract-pages-session",
            JobCommand::ExtractPagesText { pages: vec![2, 0] },
        )
        .unwrap() else {
            panic!("expected ExtractedPagesText");
        };
        assert_eq!(subset.total_page_count, 3);
        assert_eq!(subset.pages.len(), 2);
        assert_eq!(subset.pages[0].page_index, 2);
        assert_eq!(subset.pages[0].text, all_pages.pages[2].text);
        assert_eq!(subset.pages[1].page_index, 0);
        assert_eq!(subset.pages[1].text, all_pages.pages[0].text);

        // Verify exact camelCase IPC JSON keys (and absence of snake_case keys).
        let json = serde_json::to_value(&subset).unwrap();
        let object = json.as_object().unwrap();
        assert_eq!(
            object.get("totalPageCount").and_then(|v| v.as_u64()),
            Some(3)
        );
        assert!(object.get("total_page_count").is_none());
        let first_page = object["pages"][0].as_object().unwrap();
        assert_eq!(
            first_page.get("pageIndex").and_then(|v| v.as_u64()),
            Some(2)
        );
        assert!(first_page.get("page_index").is_none());
        assert_eq!(
            first_page.get("text").and_then(|v| v.as_str()),
            Some(all_pages.pages[2].text.as_str())
        );
    }

    #[test]
    fn extract_pages_text_preserves_rotated_cropped_and_empty_scanned_pages() {
        let dir = tempfile::tempdir().unwrap();

        // 1. Rotated (/Rotate 90), offset/inverted CropBox, and /UserUnit 2 pages preserve
        //    canonical PDFium full_page_text (page-boxes.pdf has 4 pages: "Box one".."Box four").
        let page_boxes = dir.path().join("page-boxes.pdf");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/page-boxes.pdf"),
            &page_boxes,
        )
        .unwrap();
        let JobResult::ExtractedPagesText(boxes_result) = execute_command(
            dir.path(),
            &page_boxes,
            None,
            "extract-rotated-cropped",
            "extract-session",
            JobCommand::ExtractPagesText { pages: vec![] },
        )
        .unwrap() else {
            panic!("expected ExtractedPagesText");
        };
        assert_eq!(boxes_result.total_page_count, 4);
        assert_eq!(boxes_result.pages.len(), 4);
        for (index, expected) in ["Box one", "Box two", "Box three", "Box four"]
            .iter()
            .enumerate()
        {
            assert_eq!(boxes_result.pages[index].page_index, index as u32);
            assert!(
                boxes_result.pages[index].text.contains(expected),
                "page {index} expected {expected:?}, got {:?}",
                boxes_result.pages[index].text
            );
        }

        // 2. Scanned & blank pages are preserved as empty strings rather than dropped.
        let scanned = dir.path().join("scanned-turkish.pdf");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/scanned-turkish.pdf"),
            &scanned,
        )
        .unwrap();
        let JobResult::ExtractedPagesText(scanned_result) = execute_command(
            dir.path(),
            &scanned,
            None,
            "extract-scanned",
            "extract-session",
            JobCommand::ExtractPagesText { pages: vec![] },
        )
        .unwrap() else {
            panic!("expected ExtractedPagesText");
        };
        // Fixture layout: pages 0..=4 scanned (no text layer), page 5 born-digital text, page 6 blank.
        assert_eq!(scanned_result.total_page_count, 7);
        assert_eq!(scanned_result.pages.len(), 7);
        for index in 0..5usize {
            assert_eq!(scanned_result.pages[index].page_index, index as u32);
            assert!(
                scanned_result.pages[index].text.trim().is_empty(),
                "scanned page {index} should have empty text"
            );
        }
        assert_eq!(scanned_result.pages[5].page_index, 5);
        assert!(
            !scanned_result.pages[5].text.trim().is_empty(),
            "born-digital page 5 should have non-empty text"
        );
        assert_eq!(scanned_result.pages[6].page_index, 6);
        assert!(
            scanned_result.pages[6].text.trim().is_empty(),
            "blank page 6 should be preserved with empty text"
        );
    }

    #[test]
    fn extract_pages_text_enforces_limits_invalid_pages_and_cooperative_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("snapshot.pdf");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/reorder-rich.pdf"),
            &snapshot,
        )
        .unwrap();

        // Out-of-range page index fails cleanly with SESSION_JOB_INVALID_PAGE.
        for bad_pages in [vec![3], vec![0, 99], vec![u32::MAX]] {
            let err = execute_command(
                dir.path(),
                &snapshot,
                None,
                "extract-invalid-page",
                "extract-session",
                JobCommand::ExtractPagesText { pages: bad_pages },
            )
            .unwrap_err();
            assert_eq!(err.code, "SESSION_JOB_INVALID_PAGE");
        }

        // Explicit pages exceeding MAX_JOB_PAGES fails with SESSION_JOB_INPUT_LIMIT_EXCEEDED.
        let err = execute_command(
            dir.path(),
            &snapshot,
            None,
            "extract-too-many-input",
            "extract-session",
            JobCommand::ExtractPagesText {
                pages: vec![0; MAX_JOB_PAGES + 1],
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_INPUT_LIMIT_EXCEEDED");

        // Empty pages exceeding page limit fails with SESSION_JOB_OUTPUT_LIMIT_EXCEEDED.
        let err = extract_pages_text(
            &snapshot,
            None,
            &[],
            2,
            MAX_JOB_TEXT_CHARS,
            MAX_JOB_TEXT_BYTES,
            || Ok(()),
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED");

        // Char budget limit fails with SESSION_JOB_OUTPUT_LIMIT_EXCEEDED (no silent truncation).
        let err = extract_pages_text(
            &snapshot,
            None,
            &[],
            MAX_JOB_PAGES,
            1,
            MAX_JOB_TEXT_BYTES,
            || Ok(()),
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED");

        // Byte budget limit fails with SESSION_JOB_OUTPUT_LIMIT_EXCEEDED.
        let err = extract_pages_text(
            &snapshot,
            None,
            &[],
            MAX_JOB_PAGES,
            MAX_JOB_TEXT_CHARS,
            1,
            || Ok(()),
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED");

        // Mid-loop cooperative cancellation aborts between pages.
        let mut checks = 0usize;
        let err = extract_pages_text(
            &snapshot,
            None,
            &[0, 1, 2],
            MAX_JOB_PAGES,
            MAX_JOB_TEXT_CHARS,
            MAX_JOB_TEXT_BYTES,
            || {
                checks += 1;
                if checks >= 3 {
                    Err(job_failed(
                        "SESSION_JOB_WORKER_CANCELLED",
                        "Sayfa metin çıkarma iptal edildi",
                    ))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_WORKER_CANCELLED");
        assert_eq!(checks, 3);

        // Pre-existing cooperative cancellation marker aborts before extraction.
        fs::write(dir.path().join(PREPRESS_CANCELLATION_MARKER), b"").unwrap();
        let err = execute_command(
            dir.path(),
            &snapshot,
            None,
            "extract-cancelled",
            "extract-session",
            JobCommand::ExtractPagesText { pages: vec![] },
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_WORKER_CANCELLED");
    }

    #[test]
    fn extract_pages_text_handles_encrypted_snapshot_with_credential() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join("snapshot.pdf");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/encrypted.pdf"),
            &snapshot,
        )
        .unwrap();

        let JobResult::ExtractedPagesText(extracted) = execute_command(
            dir.path(),
            &snapshot,
            Some("fixture-password"),
            "extract-enc-ok",
            "extract-enc-session",
            JobCommand::ExtractPagesText { pages: vec![] },
        )
        .unwrap() else {
            panic!("expected ExtractedPagesText");
        };
        assert!(extracted.total_page_count >= 1);
        assert_eq!(extracted.pages.len(), extracted.total_page_count as usize);
        assert_eq!(extracted.pages[0].page_index, 0);

        // Missing credential fails cleanly without panic.
        let err = execute_command(
            dir.path(),
            &snapshot,
            None,
            "extract-enc-missing-pw",
            "extract-enc-session",
            JobCommand::ExtractPagesText { pages: vec![0] },
        )
        .unwrap_err();
        assert_eq!(err.code, "SESSION_JOB_PDF_OPEN_FAILED");
    }

    #[test]
    fn inspect_print_resources_worker_handles_owner_only_and_user_password_encrypted_snapshots() {
        let dir = tempfile::tempdir().unwrap();

        // Owner-only encrypted snapshot (no credential needed).
        let owner_snapshot = dir.path().join("owner-only.pdf");
        fs::write(
            &owner_snapshot,
            crate::lopdf_compat::owner_only_encrypted_pdf(1),
        )
        .unwrap();
        let JobResult::PrintResourceInspection(owner_report) = execute_command(
            dir.path(),
            &owner_snapshot,
            None,
            "inspect-owner",
            "inspect-session",
            JobCommand::InspectPrintResources {
                content_generation: 2,
                physical_page_index: 0,
                request_id: "req-owner".to_string(),
            },
        )
        .unwrap() else {
            panic!("expected PrintResourceInspection");
        };
        assert_eq!(
            owner_report.schema_version,
            crate::prepress::PRINT_INSPECTION_SCHEMA_VERSION
        );
        assert!(owner_report.document_facts.encrypted);
        assert_eq!(
            owner_report.document_facts.encryption_status,
            "decrypted_owner_only"
        );
        assert!(!owner_report.conformance_claim);

        // User-password encrypted snapshot.
        let enc_snapshot = dir.path().join("encrypted.pdf");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf/encrypted.pdf"),
            &enc_snapshot,
        )
        .unwrap();

        // Valid credential.
        let JobResult::PrintResourceInspection(ok_report) = execute_command(
            dir.path(),
            &enc_snapshot,
            Some("fixture-password"),
            "inspect-enc-ok",
            "inspect-session",
            JobCommand::InspectPrintResources {
                content_generation: 2,
                physical_page_index: 0,
                request_id: "req-enc-ok".to_string(),
            },
        )
        .unwrap() else {
            panic!("expected PrintResourceInspection");
        };
        assert!(ok_report.document_facts.encrypted);
        assert_eq!(
            ok_report.document_facts.encryption_status,
            "decrypted_with_credential"
        );
        assert!(ok_report.document_facts.page_count >= 1);
        let serialized_ok = serde_json::to_string(&ok_report).unwrap();
        assert!(!serialized_ok.contains("fixture-password"));
        assert!(!serialized_ok.contains(&enc_snapshot.to_string_lossy().to_string()));

        // Missing credential -> fail-closed encrypted report.
        let JobResult::PrintResourceInspection(missing_report) = execute_command(
            dir.path(),
            &enc_snapshot,
            None,
            "inspect-enc-missing",
            "inspect-session",
            JobCommand::InspectPrintResources {
                content_generation: 2,
                physical_page_index: 0,
                request_id: "req-enc-missing".to_string(),
            },
        )
        .unwrap() else {
            panic!("expected PrintResourceInspection");
        };
        assert_eq!(missing_report.summary_status, "inspection_incomplete");
        assert!(missing_report.document_facts.encrypted);
        assert_eq!(
            missing_report.document_facts.encryption_status,
            "credential_required"
        );
        assert_eq!(
            missing_report.coverage.incomplete_areas,
            vec!["encryption".to_string()]
        );

        // Wrong credential -> fail-closed without password leak.
        let JobResult::PrintResourceInspection(wrong_report) = execute_command(
            dir.path(),
            &enc_snapshot,
            Some("wrong-worker-secret"),
            "inspect-enc-wrong",
            "inspect-session",
            JobCommand::InspectPrintResources {
                content_generation: 2,
                physical_page_index: 0,
                request_id: "req-enc-wrong".to_string(),
            },
        )
        .unwrap() else {
            panic!("expected PrintResourceInspection");
        };
        assert_eq!(wrong_report.summary_status, "inspection_incomplete");
        assert!(wrong_report.document_facts.encrypted);
        assert_eq!(
            wrong_report.document_facts.encryption_status,
            "credential_rejected"
        );
        let serialized_wrong = serde_json::to_string(&wrong_report).unwrap();
        assert!(!serialized_wrong.contains("wrong-worker-secret"));
    }
}
