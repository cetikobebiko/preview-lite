//! `JobCommand::VerifySignedOutput` (a separate job worker process; design §12).
//!
//! Reopens the finalized file from disk and runs the G2 verifier on it: this is not the
//! signing code checking its own arithmetic. It also hashes the output's prefix against the
//! snapshot. The main process decides acceptance ([`super::publication::accept`]).

use super::prepare::Failure;
use super::*;
use crate::signing_broker::range_hash::open_job_file;
use sha2::Digest as _;
use std::io::Read;
use std::path::Path;

pub fn verify_signed_output(
    snapshot: &Path,
    job_dir: &Path,
    output_name: &str,
    session_id: &str,
    content_generation: u64,
) -> Result<SignedOutputVerification, Failure> {
    let (mut file, _) = open_job_file(job_dir, output_name, FINAL_PREFIX)
        .map_err(|error| (error.code.to_string(), error.message.to_string()))?;
    let snapshot_len = std::fs::metadata(snapshot)
        .map_err(|_| {
            (
                "SESSION_JOB_PDF_OPEN_FAILED".to_string(),
                "Snapshot okunamadı".to_string(),
            )
        })?
        .len();
    let snapshot_digest = crate::document_io::sha256_file(snapshot).map_err(|_| {
        (
            "SESSION_JOB_PDF_OPEN_FAILED".to_string(),
            "Snapshot okunamadı".to_string(),
        )
    })?;
    let mut prefix = vec![0u8; usize::try_from(snapshot_len).unwrap_or(0)];
    let prefix_matches_snapshot = file.read_exact(&mut prefix).is_ok()
        && crate::hex_lower(sha2::Sha256::digest(&prefix)) == snapshot_digest;
    drop(prefix);
    drop(file);
    let path = job_dir.join(output_name);
    let output_sha256 = crate::document_io::sha256_file(&path).map_err(|_| {
        (
            "SESSION_JOB_OUTPUT_READ_FAILED".to_string(),
            "İmzalı çıktı okunamadı".to_string(),
        )
    })?;
    let report = crate::signature_verification::inspect::inspect_signatures(
        &path,
        None,
        session_id,
        content_generation,
    )?;
    Ok(SignedOutputVerification {
        report,
        prefix_matches_snapshot,
        output_sha256,
    })
}
