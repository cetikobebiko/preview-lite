//! PAdES B-B / B-T / B-LT / B-LTA invisible approval signing and LTV upgrade
//! (Prompt 11 G3/G4/G5; pades-architecture-design.md).
//!
//! Model C (§5.1) as a job chain on the immutable session snapshot (§6.1, §6.6):
//!
//! 1. [`prepare`] (`JobCommand::PrepareSignature`, job worker): refuses encrypted input,
//!    DocMDP P=1 and inconsistent xref chains, records the baseline report of existing
//!    signatures, appends one incremental revision with an invisible signature field and a
//!    fixed-size `/Contents` placeholder, and reports the staged file name and ByteRange.
//! 2. Broker (`crate::signing_broker`, main process): redeems the nonce, **hashes** the
//!    declared ranges (prefix bound to the snapshot), encodes and signs the SignedAttributes.
//! 3. Optional RFC 3161 signature timestamp (`B-T`+): main process requests timestamp over
//!    signature value via `signature_ltv::network` and verifies it locally.
//! 4. [`finalize`] (`JobCommand::FinalizeSignature`, job worker): builds the CMS `SignedData`,
//!    attaches optional verified `id-aa-signatureTimeStampToken`, and writes it into `/Contents`.
//! 5. Optional `/DSS` + `/VRI` (`B-LT`+) via [`ltv_worker`] (`JobCommand::AppendDss`).
//! 6. Optional `/DocTimeStamp` (`B-LTA`) via [`ltv_worker`] (`JobCommand::PrepareDocTimestamp` +
//!    `JobCommand::FinalizeDocTimestamp`).
//! 7. [`verify_output`] (`JobCommand::VerifySignedOutput`, a separate job worker process):
//!    reopens the output from disk and runs the G2/G4/G5 verifier offline.
//! 8. [`publication`] (main process): acceptance rules, generation re-check, atomic publish.

pub mod finalize;
pub mod ltv_worker;
pub mod prepare;
pub mod publication;
pub mod verify_output;

use crate::signature_verification::{PadesLevel, PdfSignatureVerificationReport};
use serde::{Deserialize, Serialize};

pub const SIGNING_REPORT_SCHEMA_VERSION: u32 = 1;
pub const SUB_FILTER: &str = "ETSI.CAdES.detached";
pub const STAGED_PREFIX: &str = crate::signing_broker::range_hash::STAGED_PREFIX;
pub const FINAL_PREFIX: &str = "signing-final-";
pub const DSS_INPUT_PREFIX: &str = "signing-dss-in-";

/// `/Contents` placeholder bounds in bytes (hex digits = 2×). The estimate never goes below
/// [`MIN_PLACEHOLDER_BYTES`]; the worker accepts down to [`PROTOCOL_MIN_PLACEHOLDER_BYTES`] so
/// the single resize path is testable with real certificates.
pub const MIN_PLACEHOLDER_BYTES: u64 = 8 * 1024;
pub const PROTOCOL_MIN_PLACEHOLDER_BYTES: u64 = 1024;
pub const MAX_PLACEHOLDER_BYTES: u64 = 256 * 1024;

pub const SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED: &str = "SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED";
pub const SIGNATURE_PERMISSION_DENIED: &str = "SIGNATURE_PERMISSION_DENIED";
pub const SIGNATURE_INPUT_UNSUPPORTED: &str = "SIGNATURE_INPUT_UNSUPPORTED";
pub const SIGNATURE_PLACEHOLDER_TOO_SMALL: &str = "SIGNATURE_PLACEHOLDER_TOO_SMALL";
pub const SIGNATURE_DIGEST_MISMATCH: &str = "SIGNATURE_DIGEST_MISMATCH";
pub const SIGNATURE_OUTPUT_VERIFICATION_FAILED: &str = "SIGNATURE_OUTPUT_VERIFICATION_FAILED";
pub const SIGNATURE_SOURCE_CHANGED: &str = "SIGNATURE_SOURCE_CHANGED";
pub const SIGNATURE_TARGET_INVALID: &str = "SIGNATURE_TARGET_INVALID";
pub const SIGNATURE_TARGET_PREFLIGHT_FAILED: &str = "SIGNATURE_TARGET_PREFLIGHT_FAILED";
pub const SIGNATURE_TARGET_PROTECTED_PATH: &str = "SIGNATURE_TARGET_PROTECTED_PATH";
pub const SIGNATURE_TARGET_CONFLICT: &str = "SIGNATURE_TARGET_CONFLICT";
pub const SIGNATURE_OUTPUT_DIGEST_MISMATCH: &str = "SIGNATURE_OUTPUT_DIGEST_MISMATCH";
pub const SIGNATURE_PUBLICATION_FAILED: &str = "SIGNATURE_PUBLICATION_FAILED";
pub const SIGNATURE_PROTOCOL_ERROR: &str = "SIGNATURE_PROTOCOL_ERROR";

// G5 LTV / TSA error codes (no silent downgrade)
pub const SIGNATURE_OFFLINE_MODE: &str = "SIGNATURE_OFFLINE_MODE";
pub const SIGNATURE_TSA_NOT_CONFIGURED: &str = "SIGNATURE_TSA_NOT_CONFIGURED";
pub const SIGNATURE_TSA_FAILED: &str = "SIGNATURE_TSA_FAILED";
pub const SIGNATURE_LTV_DATA_UNAVAILABLE: &str = "SIGNATURE_LTV_DATA_UNAVAILABLE";
pub const SIGNATURE_NO_SIGNATURES_FOR_LTV: &str = "SIGNATURE_NO_SIGNATURES_FOR_LTV";

/// Requested PAdES signature profile (default: `pades_b_b`, strictly offline).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestedPadesLevel {
    #[default]
    #[serde(rename = "pades_b_b")]
    PadesBB,
    #[serde(rename = "pades_b_t")]
    PadesBT,
    #[serde(rename = "pades_b_l_t")]
    PadesBLT,
    #[serde(rename = "pades_b_l_t_a")]
    PadesBLTA,
}

impl RequestedPadesLevel {
    pub fn as_pades_level(self) -> PadesLevel {
        match self {
            Self::PadesBB => PadesLevel::PadesBB,
            Self::PadesBT => PadesLevel::PadesBT,
            Self::PadesBLT => PadesLevel::PadesBLT,
            Self::PadesBLTA => PadesLevel::PadesBLTA,
        }
    }

    pub fn requires_timestamp(self) -> bool {
        !matches!(self, Self::PadesBB)
    }

    pub fn requires_dss(self) -> bool {
        matches!(self, Self::PadesBLT | Self::PadesBLTA)
    }

    pub fn requires_archive_timestamp(self) -> bool {
        matches!(self, Self::PadesBLTA)
    }
}

/// `JobResult::SignaturePrepared`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedSignature {
    /// The broker's nonce, echoed.
    pub nonce: String,
    pub staged_name: String,
    pub byte_range: [u64; 4],
    pub field_name: String,
    /// Baseline report of the snapshot: the signatures that must survive unchanged.
    pub baseline: PdfSignatureVerificationReport,
}

/// `JobResult::SignatureFinalized`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum FinalizeOutcome {
    Finalized {
        output_name: String,
        output_len: u64,
        cms_len: u64,
        /// ISO 32000-2 `/VRI` key (40-char uppercase SHA-1 hex of `/Contents` DER).
        #[serde(default)]
        vri_key: Option<String>,
    },
    /// The CMS does not fit: the chain retries once with a larger placeholder.
    PlaceholderTooSmall { required_bytes: u64 },
}

/// `JobResult::SignedOutputVerification`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedOutputVerification {
    pub report: PdfSignatureVerificationReport,
    /// The first `snapshot_len` bytes of the output hash to the snapshot's SHA-256.
    pub prefix_matches_snapshot: bool,
    pub output_sha256: String,
}

/// `JobResult::DssAppended`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DssAppendOutcome {
    pub output_name: String,
    pub dss_certs_added: usize,
    pub dss_ocsps_added: usize,
    pub dss_crls_added: usize,
    pub vri_entries_added: usize,
}

/// `JobResult::DocTimestampPrepared`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreparedDocTimestampOutcome {
    pub staged_name: String,
    pub byte_range: [u64; 4],
    pub field_name: String,
    pub placeholder_bytes: u64,
    pub byte_range_digest_b64: String,
}

/// `JobResult::DocTimestampFinalized`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum FinalizedDocTimestampOutcome {
    Finalized {
        output_name: String,
        output_len: u64,
        token_len: u64,
        gen_time_unix: i64,
        gen_time_utc: String,
    },
    PlaceholderTooSmall {
        required_bytes: u64,
    },
}

/// Public certificate & VRI metadata for one existing signature extracted by the worker
/// for `enable_session_pades_ltv`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtractedLtvEntry {
    pub signature_id: String,
    pub vri_key: String,
    pub signer_cert_der_b64: Option<String>,
    pub embedded_certs_der_b64: Vec<String>,
    pub tsa_certs_der_b64: Vec<String>,
    pub already_has_good_revocation: bool,
}

/// `JobResult::LtvMaterialExtracted`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtractedLtvMaterial {
    pub baseline: PdfSignatureVerificationReport,
    pub entries: Vec<ExtractedLtvEntry>,
}

/// `enable_session_pades_ltv` success value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LtvUpgradeReport {
    pub target_path: String,
    pub dss_certs_added: usize,
    pub dss_ocsps_added: usize,
    pub dss_crls_added: usize,
    pub vri_entries_added: usize,
    pub archive_timestamp_added: bool,
    pub preserved_signature_count: u32,
    pub pades_level_achieved: PadesLevel,
}

#[cfg(feature = "signing-test-support")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SigningWorkerTestBehavior {
    #[default]
    Real,
    /// The worker process aborts (a crash without a typed outcome).
    Crash,
}

pub(crate) fn hex_upper(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02X}");
            out
        })
}

pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub(crate) fn base64_decode(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(text).ok()
}
