//! Main-process side of PAdES B-B signing (design §5.1, §6.6, §11, §12; v1.4.0).
//!
//! Order: open the identity (broker) → export guard and target preflight → broker slot →
//! snapshot job: prepare (worker) → nonce redemption, range hash, SignedAttributes, signature
//! (broker) → finalize (worker; one placeholder resize at most) → verify (separate worker) →
//! acceptance ([`accept`]) → generation re-check → `atomic_publish_verified_artifact`.
//!
//! Either a verified signed file is published or nothing changes: the session, its
//! `working.pdf` and the source file are never written, and the job directory (snapshot,
//! staged and final files) is removed by the snapshot job on every terminal outcome.
//!
//! Logging: nothing here logs. Error messages are fixed strings; the target path appears
//! only in the success report the user asked for.

use super::*;
use crate::document_session::{
    DocumentSessionError, DocumentSessionStore, SessionJobFailure, SessionJobOperationError,
    SessionJobOutcome, VerifiedArtifactExportPaths,
};
use crate::signature_verification::report::*;
use crate::signing_broker::range_hash::{hash_staged, StagedBinding};
use crate::signing_broker::{self, Password, SigningCertificateSummary, SigningIdentity};
use sha2::Digest as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const PREPARE_TIMEOUT: Duration = Duration::from_secs(180);
const FINALIZE_TIMEOUT: Duration = Duration::from_secs(120);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(180);

/// `create_session_pades_signature` success value. Public data only.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PadesSigningReport {
    pub schema_version: u32,
    pub target_path: String,
    pub published_digest: String,
    pub field_name: String,
    pub signature_id: String,
    pub byte_range: [u64; 4],
    pub digest_algorithm: String,
    pub signature_algorithm: String,
    pub signing_time_pdf: String,
    pub certificate: SigningCertificateSummary,
    pub preserved_signature_count: u32,
    pub placeholder_bytes: u64,
    pub placeholder_resized: bool,
    /// Always `not_checked` (G4).
    pub trust_status: TrustChainStatus,
}

/// Phases a test can observe (`signing-test-support`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningTestPhase {
    AfterSnapshot,
    AfterPrepare,
    AfterBrokerSign,
    AfterFinalize,
    AfterVerify,
    BeforePublication,
}

pub type PhaseHook = Arc<dyn Fn(SigningTestPhase, &Path) + Send + Sync>;
pub type PreparedHook = Arc<dyn Fn(&mut PreparedSignature) + Send + Sync>;

/// Test seams. Only the `_with_test_support` entry point (feature `signing-test-support`)
/// accepts one; production always passes `None`.
#[doc(hidden)]
#[derive(Default)]
pub struct SigningTestSupport {
    /// Called with the phase and the job directory.
    pub phase_hook: Option<PhaseHook>,
    pub initial_placeholder_bytes: Option<u64>,
    pub nonce_ttl: Option<Duration>,
    pub prepared_hook: Option<PreparedHook>,
    pub finalize_crash: bool,
    pub drift_generation_before_publication: bool,
    pub now: Option<SystemTime>,
    /// G3b: search only these keychains (a temporary TEST ONLY keychain).
    pub keychain_scope: Option<signing_broker::keychain::KeychainScope>,
}

/// Where the private key of one signing operation comes from.
pub enum KeySource {
    /// A PKCS#12 file chosen by the user and its password (G3).
    Pkcs12 { path: String, password: Password },
    /// A macOS Keychain identity, by the SHA-256 fingerprint of its certificate (G3b).
    Keychain { certificate_sha256: String },
}

fn operation_error(code: &str, message: &str) -> SessionJobOperationError {
    SessionJobOperationError::failed_with_code(code, message)
}

fn protocol(message: &str) -> SessionJobOperationError {
    operation_error(SIGNATURE_PROTOCOL_ERROR, message)
}

fn verification_failed() -> SessionJobOperationError {
    operation_error(
        SIGNATURE_OUTPUT_VERIFICATION_FAILED,
        "İmzalı çıktı bağımsız doğrulamayı geçmedi; hiçbir dosya yazılmadı",
    )
}

struct Target {
    canonical: PathBuf,
    expectation: crate::document_io::VerifiedArtifactTargetExpectation,
}

/// §6.6 rule 2: never `working.pdf`, the source file, the session or job directories.
fn target_preflight(
    target_path: &str,
    paths: &VerifiedArtifactExportPaths,
) -> Result<Target, DocumentSessionError> {
    if target_path.trim().is_empty() || target_path.len() > 4096 || target_path.contains('\0') {
        return Err(DocumentSessionError::new(
            SIGNATURE_TARGET_INVALID,
            "İmzalı dosyanın hedefi geçerli bir yol olmalıdır",
        ));
    }
    let preflight =
        |message: &str| DocumentSessionError::new(SIGNATURE_TARGET_PREFLIGHT_FAILED, message);
    let (canonical, expectation) =
        crate::document_io::capture_verified_artifact_target_expectation(Path::new(target_path))
            .map_err(|_| preflight("İmzalı dosyanın hedefi doğrulanamadı"))?;
    for protected in [&paths.original_path, &paths.working_path] {
        let same = crate::document_io::same_persistence_target(&canonical, protected)
            .map_err(|_| preflight("Oturum dosyasının kimliği doğrulanamadı"))?;
        if same {
            return Err(DocumentSessionError::new(
                SIGNATURE_TARGET_PROTECTED_PATH,
                "İmzalı dosya açık belgenin ya da çalışma kopyasının üzerine yazılamaz",
            ));
        }
    }
    for private_root in [&paths.temp_root, &paths.session_dir, &paths.jobs_root] {
        let root = private_root
            .canonicalize()
            .map_err(|_| preflight("Oturum dizini çözümlenemedi"))?;
        if canonical.starts_with(&root) {
            return Err(DocumentSessionError::new(
                SIGNATURE_TARGET_PROTECTED_PATH,
                "İmzalı dosya oturumun ya da işin özel dizinine yazılamaz",
            ));
        }
    }
    let parent = canonical
        .parent()
        .ok_or_else(|| preflight("Hedef dizini belirlenemedi"))?;
    let metadata = std::fs::metadata(parent).map_err(|_| preflight("Hedef dizini okunamadı"))?;
    if !metadata.is_dir() || metadata.permissions().readonly() {
        return Err(preflight("Hedef dizini yazılabilir değil"));
    }
    Ok(Target {
        canonical,
        expectation,
    })
}

/// Placeholder size from the certificate sizes and the algorithm, rounded to 1 KiB.
pub fn estimate_placeholder(identity: &SigningIdentity) -> u64 {
    let certificates = identity
        .chain_der
        .iter()
        .fold(identity.certificate_der.len(), |sum, der| {
            sum.saturating_add(der.len())
        });
    let raw = certificates
        .saturating_add(identity.algorithm.max_signature_len())
        .saturating_add(4096);
    let rounded = raw.div_ceil(1024).saturating_mul(1024);
    u64::try_from(rounded)
        .unwrap_or(MAX_PLACEHOLDER_BYTES)
        .clamp(MIN_PLACEHOLDER_BYTES, MAX_PLACEHOLDER_BYTES)
}

fn random_job_file(prefix: &str) -> String {
    format!("{prefix}{}.pdf", uuid::Uuid::new_v4().simple())
}

/// What the published file must satisfy (design §12; Gate 1 §F). Everything here is read
/// from the separate verification worker's typed report or hashed from disk.
pub struct Expectation<'a> {
    pub prepared: &'a PreparedSignature,
    pub identity: &'a SigningIdentity,
    pub signing_time_pdf: &'a str,
    pub snapshot_len: u64,
    pub snapshot_sha256: &'a str,
}

/// Returns the new signature's report. Any deviation is a verification failure.
pub fn accept<'r>(
    verification: &'r SignedOutputVerification,
    expectation: &Expectation<'_>,
) -> Result<&'r PdfSignatureReport, &'static str> {
    let report = &verification.report;
    let baseline = &expectation.prepared.baseline;
    if !verification.prefix_matches_snapshot {
        return Err("prefix");
    }
    if report.inspection_status != InspectionStatus::Complete {
        return Err("inspection status");
    }
    if report.total_signatures != baseline.total_signatures.saturating_add(1)
        || report.signatures.len() != baseline.signatures.len().saturating_add(1)
    {
        return Err("signature count");
    }
    if report.certification_permission != baseline.certification_permission {
        return Err("certification permission");
    }
    let expected_range: Vec<i64> = expectation
        .prepared
        .byte_range
        .iter()
        .map(|value| i64::try_from(*value).unwrap_or(-1))
        .collect();
    let mut new = report
        .signatures
        .iter()
        .filter(|signature| signature.byte_range == expected_range);
    let signature = new.next().ok_or("new signature missing")?;
    if new.next().is_some() {
        return Err("new signature ambiguous");
    }
    let [_, _, c, d] = expectation.prepared.byte_range;
    let fingerprint = crate::hex_lower(sha2::Sha256::digest(&expectation.identity.certificate_der));
    let algorithm = expectation.identity.algorithm;
    let checks = [
        signature.kind == SignatureKind::Signature,
        signature.byte_range_status == ByteRangeStatus::Valid,
        signature.cryptographic_integrity == CryptographicIntegrityStatus::Valid,
        signature.signer_certificate == CertificateMatch::Found,
        signature
            .signer_identity
            .as_ref()
            .is_some_and(|identity| identity.certificate_sha256_fingerprint == fingerprint),
        signature.digest_algorithm.as_deref() == Some(algorithm.digest().name()),
        signature.signature_algorithm.as_deref() == Some(algorithm.report_name().as_str()),
        signature.sub_filter.as_deref() == Some(SUB_FILTER),
        signature.pades_detected_level == PadesLevel::PadesBB,
        signature.document_modification == ModificationScope::NoLaterRevision,
        signature.field_name.as_deref() == Some(expectation.prepared.field_name.as_str()),
        signature.claimed_signing_time.pdf_m.as_deref() == Some(expectation.signing_time_pdf),
        signature.claimed_signing_time.cms_signing_time.is_none(),
        signature
            .docmdp
            .as_ref()
            .is_none_or(|docmdp| !docmdp.certification_signature),
        signature.trust_status == TrustChainStatus::NotChecked,
        c.checked_add(d) == Some(report.file_length),
        signature.findings.iter().all(|finding| {
            !matches!(
                finding.severity,
                FindingSeverity::Error | FindingSeverity::Fatal
            )
        }),
    ];
    if checks.iter().any(|ok| !ok) {
        return Err("new signature");
    }
    // Every earlier signature: same cryptographic result; its only change is the later,
    // signed revision this operation appended.
    for before in &baseline.signatures {
        let after = report
            .signatures
            .iter()
            .find(|candidate| candidate.signature_id == before.signature_id)
            .ok_or("earlier signature missing")?;
        let same = after.kind == before.kind
            && after.field_name == before.field_name
            && after.revision_index == before.revision_index
            && after.byte_range == before.byte_range
            && after.byte_range_status == before.byte_range_status
            && after.contents_digest == before.contents_digest
            && after.cryptographic_integrity == before.cryptographic_integrity
            && after.digest_algorithm == before.digest_algorithm
            && after.signature_algorithm == before.signature_algorithm
            && after.signer_certificate == before.signer_certificate
            && after.signer_identity == before.signer_identity
            && after.pades_detected_level == before.pades_detected_level
            && after.docmdp == before.docmdp;
        let revisions_extended = after.later_revisions.len()
            == before.later_revisions.len().saturating_add(1)
            && after.later_revisions.starts_with(&before.later_revisions)
            && after
                .later_revisions
                .last()
                .is_some_and(|revision| revision.kind == LaterRevisionKind::Signed);
        let modification_ok = match before.document_modification {
            ModificationScope::NoLaterRevision => {
                after.document_modification == ModificationScope::LaterRevisionUnclassified
            }
            other => after.document_modification == other,
        };
        if !same || !revisions_extended || !modification_ok {
            return Err("earlier signature changed");
        }
    }
    if verification.output_sha256.len() != 64 || expectation.snapshot_sha256.len() != 64 {
        return Err("digests");
    }
    let _ = expectation.snapshot_len;
    Ok(signature)
}

/// Main-process prefix check of the output (hash only).
fn prefix_digest(path: &Path, length: u64) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut hasher = sha2::Sha256::new();
    let mut reader = file.take(length);
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(buffer.get(..read)?);
        total = total.saturating_add(read as u64);
    }
    (total == length).then(|| crate::hex_lower(hasher.finalize()))
}

#[allow(clippy::too_many_arguments)]
async fn create_signature_internal(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    source: KeySource,
    target_path: String,
    store: &DocumentSessionStore,
    test_support: Option<Arc<SigningTestSupport>>,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    let now = test_support
        .as_ref()
        .and_then(|support| support.now)
        .unwrap_or_else(SystemTime::now);
    let scope = test_support
        .as_ref()
        .and_then(|support| support.keychain_scope.clone())
        .unwrap_or_default();
    let (handle, summary) = tokio::task::spawn_blocking(move || match source {
        KeySource::Pkcs12 { path, password } => {
            let bytes = signing_broker::read_pkcs12_file(Path::new(&path))?;
            signing_broker::open_identity(&bytes, password, now)
        }
        KeySource::Keychain { certificate_sha256 } => {
            if !signing_broker::keychain::is_fingerprint(&certificate_sha256) {
                return Err(signing_broker::BrokerError::new(
                    signing_broker::keychain::SIGNATURE_SIGNER_NOT_FOUND,
                    "İmza kimliği geçersiz",
                ));
            }
            signing_broker::keychain::open_identity(&scope, &certificate_sha256, now)
        }
    })
    .await
    .map_err(|_| DocumentSessionError::new(SIGNATURE_PROTOCOL_ERROR, "İmza kimliği açılamadı"))??;

    let export_guard = store
        .acquire_verified_artifact_export_guard(&session_id, expected_content_generation)
        .await?;
    let target = target_preflight(&target_path, &export_guard.paths)?;
    let slot = signing_broker::session::broker().acquire(&session_id, &job_id)?;
    let probe = store.session_generation_probe(&session_id)?;
    let signing_time_pdf = signing_broker::attrs::pdf_date(now)?;
    let job = job_id.clone();

    let outcome = store
        .run_snapshot_job(
            &job_id,
            &session_id,
            expected_content_generation,
            move |context| {
                let phase = |phase: SigningTestPhase, dir: &Path| {
                    if let Some(hook) = test_support.as_ref().and_then(|s| s.phase_hook.as_ref()) {
                        hook(phase, dir);
                    }
                };
                let generation = context.captured_content_generation;
                let owner = context.owner_session_id.clone();
                let job_dir = context
                    .snapshot_path
                    .parent()
                    .ok_or_else(|| protocol("Job dizini çözümlenemedi"))?
                    .to_path_buf();
                let snapshot_len = std::fs::metadata(&context.snapshot_path)
                    .map_err(|_| protocol("Snapshot okunamadı"))?
                    .len();
                let snapshot_sha256 = crate::document_io::sha256_file(&context.snapshot_path)
                    .map_err(|_| protocol("Snapshot özeti hesaplanamadı"))?;
                let snapshot_digest: [u8; 32] = (0..32)
                    .map(|index| {
                        u8::from_str_radix(snapshot_sha256.get(index * 2..index * 2 + 2)?, 16).ok()
                    })
                    .collect::<Option<Vec<u8>>>()
                    .and_then(|bytes| bytes.try_into().ok())
                    .ok_or_else(|| protocol("Snapshot özeti çözülemedi"))?;
                phase(SigningTestPhase::AfterSnapshot, &job_dir);

                let identity = handle.identity().clone();
                let algorithm = identity.algorithm;
                let mut placeholder = test_support
                    .as_ref()
                    .and_then(|support| support.initial_placeholder_bytes)
                    .unwrap_or_else(|| estimate_placeholder(&identity));
                let ttl = test_support
                    .as_ref()
                    .and_then(|support| support.nonce_ttl)
                    .unwrap_or(signing_broker::session::NONCE_TTL);
                let mut resized = false;
                let mut attempt = 0u8;
                let (prepared, output_name) = loop {
                    context.cancellation.check_cancelled()?;
                    let nonce = slot.issue_nonce_with_ttl(ttl)?;
                    let staged_name = random_job_file(STAGED_PREFIX);
                    let result = crate::job_worker::run_job(
                        &context,
                        crate::job_worker::JobCommand::PrepareSignature {
                            content_generation: generation,
                            nonce,
                            placeholder_bytes: placeholder,
                            signing_time_pdf: signing_time_pdf.clone(),
                            staged_name: staged_name.clone(),
                        },
                        PREPARE_TIMEOUT,
                    )?;
                    let crate::job_worker::JobResult::SignaturePrepared(mut prepared) = result
                    else {
                        return Err(protocol(
                            "İmza hazırlık worker'ı beklenmeyen sonuç döndürdü",
                        ));
                    };
                    if let Some(hook) = test_support.as_ref().and_then(|s| s.prepared_hook.as_ref())
                    {
                        hook(&mut prepared);
                    }
                    crate::signature_verification::validate_report(
                        &prepared.baseline,
                        &owner,
                        generation,
                    )?;
                    slot.redeem(&job, &prepared.nonce)?;
                    if prepared.staged_name != staged_name {
                        return Err(protocol("İmza hazırlık worker'ı başka bir dosya bildirdi"));
                    }
                    phase(SigningTestPhase::AfterPrepare, &job_dir);

                    // Broker: hash the declared ranges, encode and sign its own attributes.
                    let binding = StagedBinding {
                        snapshot_len,
                        snapshot_sha256: snapshot_digest,
                        placeholder_bytes: placeholder,
                    };
                    let message_digest = hash_staged(
                        &job_dir,
                        &prepared.staged_name,
                        prepared.byte_range,
                        &binding,
                        algorithm.digest(),
                    )?;
                    let attributes = signing_broker::attrs::encode_signed_attributes(
                        &message_digest,
                        &identity.certificate_der,
                    )?;
                    let signature_value = handle.sign_signed_attributes(&attributes)?;
                    phase(SigningTestPhase::AfterBrokerSign, &job_dir);

                    let output_name = random_job_file(FINAL_PREFIX);
                    let result = crate::job_worker::run_job(
                        &context,
                        crate::job_worker::JobCommand::FinalizeSignature {
                            staged_name: prepared.staged_name.clone(),
                            byte_range: prepared.byte_range,
                            snapshot_len,
                            placeholder_bytes: placeholder,
                            signed_attributes_der: base64_encode(&attributes),
                            signature_value: base64_encode(&signature_value),
                            signer_certificate_der: base64_encode(&identity.certificate_der),
                            chain_der: identity
                                .chain_der
                                .iter()
                                .map(|der| base64_encode(der))
                                .collect(),
                            algorithm,
                            output_name: output_name.clone(),
                            #[cfg(feature = "signing-test-support")]
                            test_behavior: if test_support
                                .as_ref()
                                .is_some_and(|s| s.finalize_crash)
                            {
                                SigningWorkerTestBehavior::Crash
                            } else {
                                SigningWorkerTestBehavior::Real
                            },
                        },
                        FINALIZE_TIMEOUT,
                    )?;
                    let crate::job_worker::JobResult::SignatureFinalized(outcome) = result else {
                        return Err(protocol(
                            "İmza sonlandırma worker'ı beklenmeyen sonuç döndürdü",
                        ));
                    };
                    match outcome {
                        FinalizeOutcome::Finalized {
                            output_name: name, ..
                        } if name == output_name => {
                            break (prepared, output_name);
                        }
                        FinalizeOutcome::PlaceholderTooSmall { required_bytes } if attempt == 0 => {
                            let _ = std::fs::remove_file(job_dir.join(&prepared.staged_name));
                            let grown = required_bytes
                                .saturating_add(4096)
                                .div_ceil(1024)
                                .saturating_mul(1024);
                            if grown > MAX_PLACEHOLDER_BYTES {
                                return Err(operation_error(
                                    SIGNATURE_PLACEHOLDER_TOO_SMALL,
                                    "İmza, izin verilen en büyük yer tutucuya sığmıyor",
                                ));
                            }
                            placeholder = grown.max(PROTOCOL_MIN_PLACEHOLDER_BYTES);
                            resized = true;
                            attempt = 1;
                        }
                        FinalizeOutcome::PlaceholderTooSmall { .. } => {
                            return Err(operation_error(
                                SIGNATURE_PLACEHOLDER_TOO_SMALL,
                                "İmza yer tutucusu yeniden boyutlandırmadan sonra da küçük kaldı",
                            ));
                        }
                        FinalizeOutcome::Finalized { .. } => {
                            return Err(protocol(
                                "İmza sonlandırma worker'ı başka bir dosya bildirdi",
                            ));
                        }
                    }
                };
                // The key is no longer needed: zero it before verification and publication.
                drop(handle);
                phase(SigningTestPhase::AfterFinalize, &job_dir);

                let output_path = job_dir.join(&output_name);
                let fail_verification = |path: &Path| {
                    let _ = std::fs::remove_file(path);
                    verification_failed()
                };
                let result = crate::job_worker::run_job(
                    &context,
                    crate::job_worker::JobCommand::VerifySignedOutput {
                        content_generation: generation,
                        output_name: output_name.clone(),
                    },
                    VERIFY_TIMEOUT,
                )
                .map_err(|_| fail_verification(&output_path))?;
                let crate::job_worker::JobResult::SignedOutputVerification(verification) = result
                else {
                    return Err(fail_verification(&output_path));
                };
                if crate::signature_verification::validate_report(
                    &verification.report,
                    &owner,
                    generation,
                )
                .is_err()
                {
                    return Err(fail_verification(&output_path));
                }
                let expectation = Expectation {
                    prepared: &prepared,
                    identity: &identity,
                    signing_time_pdf: &signing_time_pdf,
                    snapshot_len,
                    snapshot_sha256: &snapshot_sha256,
                };
                let new_signature = match accept(&verification, &expectation) {
                    Ok(signature) => signature.clone(),
                    Err(_) => return Err(fail_verification(&output_path)),
                };
                // Independent of the worker: the main process hashes the prefix itself.
                if prefix_digest(&output_path, snapshot_len).as_deref()
                    != Some(snapshot_sha256.as_str())
                    || crate::document_io::sha256_file(&output_path)
                        .ok()
                        .as_deref()
                        != Some(verification.output_sha256.as_str())
                {
                    return Err(fail_verification(&output_path));
                }
                phase(SigningTestPhase::AfterVerify, &job_dir);

                context.cancellation.check_cancelled()?;
                #[cfg(feature = "signing-test-support")]
                if test_support
                    .as_ref()
                    .is_some_and(|s| s.drift_generation_before_publication)
                {
                    probe.drift_for_test();
                }
                phase(SigningTestPhase::BeforePublication, &job_dir);
                // §6.6 rule 5: immediately before publication.
                if probe.check(generation).is_err() {
                    return Err(operation_error(
                        SIGNATURE_SOURCE_CHANGED,
                        "Belge imzalama sırasında değişti; imzalı dosya yazılmadı",
                    ));
                }
                let commit = crate::document_io::atomic_publish_verified_artifact(
                    "pades_signature_publish",
                    &context.snapshot_path,
                    &target.canonical,
                    &output_path,
                    &verification.output_sha256,
                    target.expectation.clone(),
                    crate::document_io::PublicationErrorCodes {
                        conflict_code: SIGNATURE_TARGET_CONFLICT,
                        digest_mismatch_code: SIGNATURE_OUTPUT_DIGEST_MISMATCH,
                    },
                )
                .map_err(|error| {
                    let code = if error.detail.contains(SIGNATURE_TARGET_CONFLICT)
                        || error.detail.contains("PRECONDITION_TARGET_CHANGED")
                    {
                        SIGNATURE_TARGET_CONFLICT
                    } else if error.detail.contains(SIGNATURE_OUTPUT_DIGEST_MISMATCH) {
                        SIGNATURE_OUTPUT_DIGEST_MISMATCH
                    } else {
                        SIGNATURE_PUBLICATION_FAILED
                    };
                    SessionJobOperationError::Failed(SessionJobFailure::publication_failure(
                        code, error,
                    ))
                })?;
                if commit.committed_digest != verification.output_sha256 {
                    return Err(operation_error(
                        SIGNATURE_OUTPUT_DIGEST_MISMATCH,
                        "Yayınlanan dosya doğrulanan dosyayla aynı değil",
                    ));
                }
                Ok(PadesSigningReport {
                    schema_version: SIGNING_REPORT_SCHEMA_VERSION,
                    target_path: target.canonical.to_string_lossy().into_owned(),
                    published_digest: commit.committed_digest,
                    field_name: prepared.field_name.clone(),
                    signature_id: new_signature.signature_id.clone(),
                    byte_range: prepared.byte_range,
                    digest_algorithm: algorithm.digest().name().to_string(),
                    signature_algorithm: algorithm.report_name(),
                    signing_time_pdf: signing_time_pdf.clone(),
                    certificate: summary,
                    preserved_signature_count: prepared.baseline.total_signatures,
                    placeholder_bytes: placeholder,
                    placeholder_resized: resized,
                    trust_status: TrustChainStatus::NotChecked,
                })
            },
        )
        .await;
    drop(export_guard);
    outcome
}

/// Inspects a PKCS#12 identity: the certificate summary under the G3 policy. The key is
/// decoded, matched and dropped; nothing is kept.
#[tauri::command]
pub async fn inspect_pkcs12_signing_identity(
    pkcs12_path: String,
    password: String,
) -> Result<SigningCertificateSummary, DocumentSessionError> {
    let password = Password::new(password);
    tokio::task::spawn_blocking(move || {
        signing_broker::inspect_identity(Path::new(&pkcs12_path), password)
    })
    .await
    .map_err(|_| DocumentSessionError::new(SIGNATURE_PROTOCOL_ERROR, "İmza kimliği açılamadı"))?
    .map_err(Into::into)
}

/// Signs the session's current document into a new file at `target_path` (PAdES B-B,
/// invisible approval signature). The session is not changed.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_session_pades_signature(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    pkcs12_path: String,
    password: String,
    target_path: String,
    store: tauri::State<'_, DocumentSessionStore>,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    create_signature_internal(
        job_id,
        session_id,
        expected_content_generation,
        KeySource::Pkcs12 {
            path: pkcs12_path,
            password: Password::new(password),
        },
        target_path,
        &store,
        None,
    )
    .await
}

pub async fn create_session_pades_signature_core(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    pkcs12_path: String,
    password: Password,
    target_path: String,
    store: &DocumentSessionStore,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    create_signature_internal(
        job_id,
        session_id,
        expected_content_generation,
        KeySource::Pkcs12 {
            path: pkcs12_path,
            password,
        },
        target_path,
        store,
        None,
    )
    .await
}

#[cfg(feature = "signing-test-support")]
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn create_session_pades_signature_with_test_support(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    pkcs12_path: String,
    password: Password,
    target_path: String,
    store: &DocumentSessionStore,
    test_support: Arc<SigningTestSupport>,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    create_signature_internal(
        job_id,
        session_id,
        expected_content_generation,
        KeySource::Pkcs12 {
            path: pkcs12_path,
            password,
        },
        target_path,
        store,
        Some(test_support),
    )
    .await
}

/// G3b: the usable signing identities of the user's Keychain (certificate summaries under the
/// G3 policy). No key is opened; the system shows no prompt for listing.
#[tauri::command]
pub async fn list_keychain_signing_identities(
) -> Result<signing_broker::keychain::KeychainIdentityListing, DocumentSessionError> {
    list_keychain_identities_in(signing_broker::keychain::KeychainScope::default()).await
}

async fn list_keychain_identities_in(
    scope: signing_broker::keychain::KeychainScope,
) -> Result<signing_broker::keychain::KeychainIdentityListing, DocumentSessionError> {
    tokio::task::spawn_blocking(move || {
        signing_broker::keychain::list_identities(&scope, SystemTime::now())
    })
    .await
    .map_err(|_| DocumentSessionError::new(SIGNATURE_PROTOCOL_ERROR, "Anahtar Zinciri okunamadı"))?
    .map_err(Into::into)
}

/// G3b: signs with a Keychain identity (by certificate SHA-256). No password crosses IPC;
/// the system asks for authorization itself when the key requires it.
#[tauri::command]
pub async fn create_session_pades_signature_keychain(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    certificate_sha256: String,
    target_path: String,
    store: tauri::State<'_, DocumentSessionStore>,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    create_signature_internal(
        job_id,
        session_id,
        expected_content_generation,
        KeySource::Keychain { certificate_sha256 },
        target_path,
        &store,
        None,
    )
    .await
}

#[cfg(feature = "signing-test-support")]
#[doc(hidden)]
pub async fn list_keychain_signing_identities_with_test_support(
    scope: signing_broker::keychain::KeychainScope,
) -> Result<signing_broker::keychain::KeychainIdentityListing, DocumentSessionError> {
    list_keychain_identities_in(scope).await
}

#[cfg(feature = "signing-test-support")]
#[doc(hidden)]
pub async fn create_session_pades_signature_with_source_and_test_support(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    source: KeySource,
    target_path: String,
    store: &DocumentSessionStore,
    test_support: Arc<SigningTestSupport>,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    create_signature_internal(
        job_id,
        session_id,
        expected_content_generation,
        source,
        target_path,
        store,
        Some(test_support),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_target_rejects_sibling_session_under_temp_root() {
        let root = tempfile::tempdir().unwrap();
        let temp_root = root.path().join("temp-root");
        let active_session = temp_root.join("instance-a").join("sessions").join("s1");
        let sibling_session = temp_root.join("instance-a").join("sessions").join("s2");
        let jobs_root = temp_root.join("instance-a").join("jobs");
        let user_dir = root.path().join("user");
        std::fs::create_dir_all(&active_session).unwrap();
        std::fs::create_dir_all(&sibling_session).unwrap();
        std::fs::create_dir_all(&jobs_root).unwrap();
        std::fs::create_dir_all(&user_dir).unwrap();

        let original_path = user_dir.join("orig.pdf");
        let working_path = active_session.join("working.pdf");
        std::fs::write(&original_path, b"%PDF-1.4\n").unwrap();
        std::fs::write(&working_path, b"%PDF-1.4\n").unwrap();

        let paths = VerifiedArtifactExportPaths {
            original_path,
            working_path,
            session_dir: active_session,
            jobs_root,
            temp_root: temp_root.clone(),
        };

        let sibling_target = sibling_session.join("working.pdf");
        let err = target_preflight(sibling_target.to_str().unwrap(), &paths)
            .err()
            .expect("sibling session target must be rejected");
        assert_eq!(err.code, SIGNATURE_TARGET_PROTECTED_PATH);

        let manifest_target = temp_root.join("instance-a").join("manifest.json");
        let err = target_preflight(manifest_target.to_str().unwrap(), &paths)
            .err()
            .expect("temp_root manifest target must be rejected");
        assert_eq!(err.code, SIGNATURE_TARGET_PROTECTED_PATH);
    }
}
