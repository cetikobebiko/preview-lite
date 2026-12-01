//! PAdES B-B invisible approval signing (Prompt 11 G3; pades-architecture-design.md v1.4.0).
//!
//! Model C (§5.1) as a job chain on the immutable session snapshot (§6.1, §6.6):
//!
//! 1. [`prepare`] (`JobCommand::PrepareSignature`, job worker): refuses encrypted input,
//!    DocMDP P=1 and inconsistent xref chains, records the G2 report of the existing
//!    signatures, appends one incremental revision with an invisible signature field and a
//!    fixed-size `/Contents` placeholder, and reports the staged file name and ByteRange.
//! 2. Broker (`crate::signing_broker`, main process): redeems the nonce, **hashes** the
//!    declared ranges (prefix bound to the snapshot), encodes and signs the SignedAttributes.
//! 3. [`finalize`] (`JobCommand::FinalizeSignature`, job worker): builds the CMS
//!    `SignedData` and writes it into the placeholder; nothing else changes.
//! 4. [`verify_output`] (`JobCommand::VerifySignedOutput`, a separate job worker process):
//!    reopens the output from disk and runs the G2 verifier on it.
//! 5. [`publication`] (main process): acceptance rules, generation re-check, atomic publish.
//!
//! The session is never mutated: signing is a copy job (no `content_generation`,
//! `state_revision`, `dirty` or `working.pdf` change, no undo entry).

pub mod finalize;
pub mod prepare;
pub mod publication;
pub mod verify_output;

use crate::signature_verification::PdfSignatureVerificationReport;
use serde::{Deserialize, Serialize};

pub const SIGNING_REPORT_SCHEMA_VERSION: u32 = 1;
pub const SUB_FILTER: &str = "ETSI.CAdES.detached";
pub const STAGED_PREFIX: &str = crate::signing_broker::range_hash::STAGED_PREFIX;
pub const FINAL_PREFIX: &str = "signing-final-";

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

/// `JobResult::SignaturePrepared`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedSignature {
    /// The broker's nonce, echoed.
    pub nonce: String,
    pub staged_name: String,
    pub byte_range: [u64; 4],
    pub field_name: String,
    /// G2 report of the snapshot: the signatures that must survive unchanged.
    pub baseline: PdfSignatureVerificationReport,
}

/// `JobResult::SignatureFinalized`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum FinalizeOutcome {
    Finalized {
        output_name: String,
        output_len: u64,
        cms_len: u64,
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
