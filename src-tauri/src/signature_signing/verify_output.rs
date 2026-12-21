//! `JobCommand::VerifySignedOutput` (a separate job worker process; design §12).
//!
//! Reopens the finalized file from disk and runs the G2/G4/G5 verifier offline on it: this is
//! not the signing code checking its own arithmetic. It also hashes the output's prefix against
//! the snapshot. The main process decides acceptance ([`super::publication::accept`]).

use super::prepare::Failure;
use super::*;
use crate::signature_settings::SignatureSettings;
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
    settings: &SignatureSettings,
) -> Result<SignedOutputVerification, Failure> {
    let (file, _) = open_job_file(job_dir, output_name, FINAL_PREFIX)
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
    let mut hasher = sha2::Sha256::new();
    let mut reader = file.take(snapshot_len);
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    let mut read_ok = true;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                hasher.update(&buffer[..read]);
                total = total.saturating_add(read as u64);
            }
            Err(_) => {
                read_ok = false;
                break;
            }
        }
    }
    let prefix_matches_snapshot =
        read_ok && total == snapshot_len && crate::hex_lower(hasher.finalize()) == snapshot_digest;
    drop(reader);
    let path = job_dir.join(output_name);
    let output_sha256 = crate::document_io::sha256_file(&path).map_err(|_| {
        (
            "SESSION_JOB_OUTPUT_READ_FAILED".to_string(),
            "İmzalı çıktı okunamadı".to_string(),
        )
    })?;
    // Strictly offline verification: proves embedded timestamps and /DSS revocation data are
    // self-contained without relying on any network call during verification.
    let mut offline_settings = settings.clone();
    offline_settings.ltv.offline_only = true;
    offline_settings.ltv.allow_revocation_network = false;

    let report = crate::signature_verification::inspect::inspect_signatures_with_settings(
        &path,
        None,
        session_id,
        content_generation,
        &offline_settings,
    )?;
    Ok(SignedOutputVerification {
        report,
        prefix_matches_snapshot,
        output_sha256,
    })
}
