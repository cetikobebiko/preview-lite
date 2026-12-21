//! Main-process side of PAdES B-B / B-T / B-LT / B-LTA signing and LTV upgrade
//! (design §5.1, §6.6, §11, §12; G3/G4/G5).
//!
//! Order: open the identity (broker) → LTV/TSA preflight (no silent downgrade) → export guard
//! and target preflight → broker slot → snapshot job: prepare (worker) → nonce redemption,
//! range hash, SignedAttributes, signature (broker) → optional RFC 3161 signature timestamp
//! (B-T+) → finalize (worker; one placeholder resize at most) → optional `/DSS` + `/VRI`
//! (B-LT+, worker) → optional `/DocTimeStamp` (B-LTA, worker) → independent offline verify
//! (separate worker) → acceptance ([`accept`]) → generation re-check →
//! `atomic_publish_verified_artifact`.
//!
//! Either a verified signed file is published or nothing changes: the session, its
//! `working.pdf` and the source file are never written, and the job directory is removed by
//! the snapshot job on every terminal outcome.

use super::ltv_worker::{StagedDssInput, StagedVriInput};
use super::*;
use crate::document_session::{
    DocumentSessionError, DocumentSessionStore, SessionJobFailure, SessionJobOperationError,
    SessionJobOutcome, VerifiedArtifactExportPaths,
};
use crate::signature_ltv::{
    self, LtvDigestAlgorithm, NetworkPolicy, RevocationStatus as LtvRevocationStatus,
    TsaEndpointConfig, DEFAULT_DOC_TIMESTAMP_PLACEHOLDER_BYTES,
    MAX_DOC_TIMESTAMP_PLACEHOLDER_BYTES, MIN_DOC_TIMESTAMP_PLACEHOLDER_BYTES,
};
use crate::signature_settings::SignatureSettings;
use crate::signature_verification::report::*;
use crate::signing_broker::range_hash::{hash_staged, StagedBinding};
use crate::signing_broker::{self, Password, SigningCertificateSummary, SigningIdentity};
use der::Decode as _;
use sha2::Digest as _;
use std::collections::{BTreeMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use x509_cert::Certificate;

const PREPARE_TIMEOUT: Duration = Duration::from_secs(180);
const FINALIZE_TIMEOUT: Duration = Duration::from_secs(120);
const LTV_WORKER_TIMEOUT: Duration = Duration::from_secs(180);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(180);

/// `create_session_pades_signature` / `create_session_pades_signature_keychain` success value.
/// Public data only.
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
    pub trust_status: TrustChainStatus,
    pub pades_level: PadesLevel,
    pub timestamp_gen_time: Option<String>,
    pub dss_embedded: bool,
    pub archive_timestamp_embedded: bool,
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

/// Test seams. Only the `_with_test_support` entry points (feature `signing-test-support`)
/// accept one; production always passes `None`.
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
    /// G4/G5: explicit SignatureSettings override for deterministic tests.
    pub settings: Option<SignatureSettings>,
    /// G5: requested PAdES level override for test helpers.
    pub pades_level: Option<RequestedPadesLevel>,
    /// G5: explicit TSA endpoint id override for test helpers.
    pub tsa_endpoint_id: Option<String>,
    /// G5: allows local loopback mock TSA/OCSP/CRL servers in integration tests only.
    #[cfg(feature = "signing-test-support")]
    pub allow_loopback_for_test: bool,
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

/// Resolves an enabled TSA endpoint for `pades_b_t`+ or archive timestamping.
/// Enforces fail-closed offline mode and no silent downgrade.
fn resolve_tsa_endpoint(
    settings: &SignatureSettings,
    tsa_endpoint_id: Option<&str>,
) -> Result<TsaEndpointConfig, DocumentSessionError> {
    if settings.ltv.offline_only {
        return Err(DocumentSessionError::new(
            SIGNATURE_OFFLINE_MODE,
            "Çevrimdışı mod etkin; zaman damgası veya LTV işlemi yapılamaz",
        ));
    }
    let target_id = tsa_endpoint_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .or(settings.ltv.default_tsa_id.as_deref());
    let Some(id) = target_id else {
        return Err(DocumentSessionError::new(
            SIGNATURE_TSA_NOT_CONFIGURED,
            "Etkin bir zaman damgası sunucusu (TSA) yapılandırılmamış",
        ));
    };
    settings
        .ltv
        .tsa_endpoints
        .iter()
        .find(|ep| ep.id == id && ep.enabled)
        .cloned()
        .ok_or_else(|| {
            DocumentSessionError::new(
                SIGNATURE_TSA_NOT_CONFIGURED,
                "Seçilen zaman damgası sunucusu (TSA) bulunamadı veya devre dışı",
            )
        })
}

/// Placeholder size from the certificate sizes and the algorithm, rounded to 1 KiB.
pub fn estimate_placeholder(identity: &SigningIdentity) -> u64 {
    estimate_placeholder_for_level(identity, RequestedPadesLevel::PadesBB)
}

/// Placeholder size accounting for optional RFC 3161 signature timestamp headroom (`B-T`+).
pub fn estimate_placeholder_for_level(
    identity: &SigningIdentity,
    level: RequestedPadesLevel,
) -> u64 {
    let certificates = identity
        .chain_der
        .iter()
        .fold(identity.certificate_der.len(), |sum, der| {
            sum.saturating_add(der.len())
        });
    let ts_headroom = if level.requires_timestamp() {
        16 * 1024
    } else {
        0
    };
    let raw = certificates
        .saturating_add(identity.algorithm.max_signature_len())
        .saturating_add(4096)
        .saturating_add(ts_headroom);
    let rounded = raw.div_ceil(1024).saturating_mul(1024);
    u64::try_from(rounded)
        .unwrap_or(MAX_PLACEHOLDER_BYTES)
        .clamp(MIN_PLACEHOLDER_BYTES, MAX_PLACEHOLDER_BYTES)
}

fn random_job_file(prefix: &str) -> String {
    format!("{prefix}{}.pdf", uuid::Uuid::new_v4().simple())
}

fn random_dss_input_file() -> String {
    format!("{DSS_INPUT_PREFIX}{}.json", uuid::Uuid::new_v4().simple())
}

fn write_staged_dss_input(
    job_dir: &Path,
    input: &StagedDssInput,
) -> Result<String, SessionJobOperationError> {
    let name = random_dss_input_file();
    let encoded =
        serde_json::to_vec(input).map_err(|_| protocol("DSS girdi verisi kodlanamadı"))?;
    let path = job_dir.join(&name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| protocol("DSS girdi dosyası oluşturulamadı"))?;
    file.write_all(&encoded)
        .and_then(|_| file.sync_all())
        .map_err(|_| protocol("DSS girdi dosyası yazılamadı"))?;
    Ok(name)
}

fn build_network_policy(
    settings: &SignatureSettings,
    tsa_timeout_secs: Option<u64>,
    #[cfg(feature = "signing-test-support")] allow_loopback: bool,
) -> NetworkPolicy {
    #[allow(unused_mut)]
    let mut policy = NetworkPolicy::from_settings(&settings.ltv);
    if let Some(secs) = tsa_timeout_secs {
        let clamped = secs.clamp(1, 30);
        policy.total_timeout = Duration::from_secs(clamped);
        policy.connect_timeout = Duration::from_secs(clamped.min(3));
    }
    #[cfg(feature = "signing-test-support")]
    {
        policy.allow_loopback_for_test = allow_loopback;
    }
    policy
}

fn find_issuer_der(
    leaf_der: &[u8],
    leaf_cert: &Certificate,
    pool: &[Vec<u8>],
) -> Option<(Vec<u8>, Certificate)> {
    let leaf_subject = leaf_cert.tbs_certificate().subject();
    let leaf_issuer = leaf_cert.tbs_certificate().issuer();
    for cand_der in pool {
        if cand_der.as_slice() == leaf_der {
            continue;
        }
        let Ok(cand) = Certificate::from_der(cand_der) else {
            continue;
        };
        if cand.tbs_certificate().subject() != leaf_issuer {
            continue;
        }
        if leaf_subject == leaf_issuer
            && cand.tbs_certificate().serial_number() == leaf_cert.tbs_certificate().serial_number()
        {
            continue;
        }
        if signature_ltv::crypto::verify_cert_issued_by(leaf_der, leaf_cert, &cand).is_ok() {
            return Some((cand_der.clone(), cand));
        }
    }
    None
}

fn build_anchor_cert_pool(extra_certs: &[Vec<u8>], settings: &SignatureSettings) -> Vec<Vec<u8>> {
    let mut pool: Vec<Vec<u8>> = Vec::new();
    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    for der in extra_certs {
        if seen.insert(der.clone()) {
            pool.push(der.clone());
        }
    }
    if let Ok(custom) = crate::signature_trust::validate_settings(&settings.trust) {
        for anchor in custom {
            if seen.insert(anchor.der.clone()) {
                pool.push(anchor.der);
            }
        }
    }
    if settings.trust.use_platform_trust_store {
        let snapshot = crate::signature_trust::load_platform_trust_anchors();
        for anchor in snapshot.anchors {
            if seen.insert(anchor.der.clone()) {
                pool.push(anchor.der);
            }
        }
    }
    pool
}

struct CollectedRevocation {
    issuer_der: Option<Vec<u8>>,
    ocsp_der: Option<Vec<u8>>,
    crl_der: Option<Vec<u8>>,
}

fn fetch_and_verify_revocation_for_cert(
    leaf_der: &[u8],
    cert_pool: &[Vec<u8>],
    validation_time_unix: i64,
    policy: &NetworkPolicy,
) -> Result<CollectedRevocation, SessionJobOperationError> {
    let leaf_cert = Certificate::from_der(leaf_der).map_err(|_| {
        operation_error(
            SIGNATURE_LTV_DATA_UNAVAILABLE,
            "Sertifika iptal denetimi için çözümlenemedi",
        )
    })?;
    let Some((issuer_der, issuer_cert)) = find_issuer_der(leaf_der, &leaf_cert, cert_pool) else {
        return Err(operation_error(
            SIGNATURE_LTV_DATA_UNAVAILABLE,
            "İptal verisi toplanamadı: düzenleyen (issuer) sertifikası bulunamadı",
        ));
    };
    let outcome = signature_ltv::network::query_revocation_online_blocking(
        &leaf_cert,
        &issuer_cert,
        validation_time_unix,
        policy,
    );
    match outcome.status {
        LtvRevocationStatus::Good { .. } => Ok(CollectedRevocation {
            issuer_der: Some(issuer_der),
            ocsp_der: outcome.ocsp_der,
            crl_der: outcome.crl_der,
        }),
        LtvRevocationStatus::Revoked { .. } => Err(operation_error(
            SIGNATURE_LTV_DATA_UNAVAILABLE,
            "Sertifika iptal edilmiş; LTV verisi eklenemedi",
        )),
        _ => Err(operation_error(
            SIGNATURE_LTV_DATA_UNAVAILABLE,
            "Çevrimiçi OCSP/CRL iptal verisi alınamadı veya doğrulanamadı",
        )),
    }
}

fn fetch_and_verify_timestamp_over_data(
    tsa: &TsaEndpointConfig,
    data: &[u8],
    policy: &NetworkPolicy,
) -> Result<(Vec<u8>, u64, signature_ltv::VerifiedTimestampToken), SessionJobOperationError> {
    let built = signature_ltv::build_timestamp_request(data, LtvDigestAlgorithm::Sha256, None)
        .map_err(|_| {
            operation_error(
                SIGNATURE_TSA_FAILED,
                "RFC 3161 zaman damgası isteği oluşturulamadı",
            )
        })?;
    let tsr_der =
        signature_ltv::network::fetch_timestamp_token_blocking(&tsa.url, &built.der, policy)
            .map_err(|_| {
                operation_error(
                    SIGNATURE_TSA_FAILED,
                    "Zaman damgası sunucusuna (TSA) erişilemedi",
                )
            })?;
    let token_der = signature_ltv::parse_timestamp_response(&tsr_der).map_err(|_| {
        operation_error(
            SIGNATURE_TSA_FAILED,
            "Zaman damgası sunucusu (TSA) geçerli bir yanıt döndürmedi",
        )
    })?;
    let verified = signature_ltv::verify_timestamp_token(&token_der, data, Some(built.nonce))
        .map_err(|_| {
            operation_error(
                SIGNATURE_TSA_FAILED,
                "Zaman damgası belirteci kriptografik doğrulamadan geçmedi",
            )
        })?;
    Ok((token_der, built.nonce, verified))
}

fn fetch_and_verify_timestamp_over_digest(
    tsa: &TsaEndpointConfig,
    digest: &[u8],
    policy: &NetworkPolicy,
) -> Result<(Vec<u8>, u64, signature_ltv::VerifiedTimestampToken), SessionJobOperationError> {
    let nonce = signature_ltv::generate_nonce();
    let built = signature_ltv::build_timestamp_request_from_digest(
        digest,
        LtvDigestAlgorithm::Sha256,
        nonce,
        None,
    )
    .map_err(|_| {
        operation_error(
            SIGNATURE_TSA_FAILED,
            "Belge zaman damgası isteği oluşturulamadı",
        )
    })?;
    let tsr_der =
        signature_ltv::network::fetch_timestamp_token_blocking(&tsa.url, &built.der, policy)
            .map_err(|_| {
                operation_error(
                    SIGNATURE_TSA_FAILED,
                    "Zaman damgası sunucusuna (TSA) erişilemedi",
                )
            })?;
    let token_der = signature_ltv::parse_timestamp_response(&tsr_der).map_err(|_| {
        operation_error(
            SIGNATURE_TSA_FAILED,
            "Zaman damgası sunucusu (TSA) geçerli bir yanıt döndürmedi",
        )
    })?;
    let verified = signature_ltv::verify_timestamp_token_against_digest(
        &token_der,
        digest,
        LtvDigestAlgorithm::Sha256,
        Some(nonce),
    )
    .map_err(|_| {
        operation_error(
            SIGNATURE_TSA_FAILED,
            "Belge zaman damgası belirteci kriptografik doğrulamadan geçmedi",
        )
    })?;
    Ok((token_der, nonce, verified))
}

/// Appends `/DocTimeStamp` to `input_name` (or snapshot if `None`) inside the job worker,
/// with one automatic placeholder resize retry if needed.
#[allow(clippy::too_many_arguments)]
fn run_doc_timestamp_chain(
    context: &crate::document_session::SessionJobContext,
    job_dir: &Path,
    input_name: Option<&str>,
    tsa: &TsaEndpointConfig,
    policy: &NetworkPolicy,
) -> Result<(String, String), SessionJobOperationError> {
    let mut placeholder = DEFAULT_DOC_TIMESTAMP_PLACEHOLDER_BYTES;
    let mut attempt = 0u8;
    loop {
        context.cancellation.check_cancelled()?;
        let staged_name = random_job_file(STAGED_PREFIX);
        let prep_res = crate::job_worker::run_job(
            context,
            crate::job_worker::JobCommand::PrepareDocTimestamp {
                input_name: input_name.map(ToString::to_string),
                staged_name: staged_name.clone(),
                placeholder_bytes: placeholder,
            },
            LTV_WORKER_TIMEOUT,
        )?;
        let crate::job_worker::JobResult::DocTimestampPrepared(prepared) = prep_res else {
            return Err(protocol(
                "Belge zaman damgası hazırlık worker'ı beklenmeyen sonuç döndürdü",
            ));
        };
        if prepared.staged_name != staged_name {
            return Err(protocol(
                "Belge zaman damgası hazırlık worker'ı başka bir dosya bildirdi",
            ));
        }
        let digest = base64_decode(&prepared.byte_range_digest_b64)
            .ok_or_else(|| protocol("Belge zaman damgası özeti çözülemedi"))?;
        let (token_der, nonce, _verified) =
            fetch_and_verify_timestamp_over_digest(tsa, &digest, policy)?;

        let out_name = random_job_file(FINAL_PREFIX);
        let fin_res = crate::job_worker::run_job(
            context,
            crate::job_worker::JobCommand::FinalizeDocTimestamp {
                staged_name: prepared.staged_name.clone(),
                byte_range: prepared.byte_range,
                placeholder_bytes: prepared.placeholder_bytes,
                byte_range_digest_b64: prepared.byte_range_digest_b64.clone(),
                timestamp_token_der_b64: base64_encode(&token_der),
                expected_nonce: Some(nonce),
                output_name: out_name.clone(),
            },
            LTV_WORKER_TIMEOUT,
        )?;
        let crate::job_worker::JobResult::DocTimestampFinalized(outcome) = fin_res else {
            return Err(protocol(
                "Belge zaman damgası sonlandırma worker'ı beklenmeyen sonuç döndürdü",
            ));
        };
        match outcome {
            FinalizedDocTimestampOutcome::Finalized {
                output_name,
                gen_time_utc,
                ..
            } if output_name == out_name => {
                return Ok((output_name, gen_time_utc));
            }
            FinalizedDocTimestampOutcome::PlaceholderTooSmall { required_bytes }
                if attempt == 0 =>
            {
                let _ = std::fs::remove_file(job_dir.join(&prepared.staged_name));
                let grown = required_bytes
                    .saturating_add(4096)
                    .div_ceil(1024)
                    .saturating_mul(1024);
                if grown > MAX_DOC_TIMESTAMP_PLACEHOLDER_BYTES {
                    return Err(operation_error(
                        SIGNATURE_PLACEHOLDER_TOO_SMALL,
                        "Belge zaman damgası yer tutucu sınırını aşıyor",
                    ));
                }
                placeholder = grown.max(MIN_DOC_TIMESTAMP_PLACEHOLDER_BYTES);
                attempt = 1;
            }
            FinalizedDocTimestampOutcome::PlaceholderTooSmall { .. } => {
                return Err(operation_error(
                    SIGNATURE_PLACEHOLDER_TOO_SMALL,
                    "Belge zaman damgası yer tutucusu yeniden boyutlandırmadan sonra da küçük kaldı",
                ));
            }
            FinalizedDocTimestampOutcome::Finalized { .. } => {
                return Err(protocol(
                    "Belge zaman damgası sonlandırma worker'ı başka bir dosya bildirdi",
                ));
            }
        }
    }
}

/// What the published file must satisfy (design §12; Gate 1 §F; G5). Everything here is read
/// from the separate verification worker's typed report or hashed from disk.
pub struct Expectation<'a> {
    pub prepared: &'a PreparedSignature,
    pub identity: &'a SigningIdentity,
    pub signing_time_pdf: &'a str,
    pub snapshot_len: u64,
    pub snapshot_sha256: &'a str,
    pub requested_level: RequestedPadesLevel,
}

/// Returns the new signature's report. Any deviation from the requested level or baseline
/// preservation is a verification failure.
pub fn accept<'r>(
    verification: &'r SignedOutputVerification,
    expectation: &Expectation<'_>,
) -> Result<&'r PdfSignatureReport, &'static str> {
    let report = &verification.report;
    let baseline = &expectation.prepared.baseline;
    let level = expectation.requested_level;
    if !verification.prefix_matches_snapshot {
        return Err("prefix");
    }
    if report.inspection_status != InspectionStatus::Complete {
        return Err("inspection status");
    }
    let expected_added_sigs = if level.requires_archive_timestamp() {
        2usize
    } else {
        1usize
    };
    if report.total_signatures as usize
        != (baseline.total_signatures as usize).saturating_add(expected_added_sigs)
        || report.signatures.len()
            != baseline
                .signatures
                .len()
                .saturating_add(expected_added_sigs)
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
    let base_checks = [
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
        signature.pades_detected_level == level.as_pades_level(),
        signature.field_name.as_deref() == Some(expectation.prepared.field_name.as_str()),
        signature.claimed_signing_time.pdf_m.as_deref() == Some(expectation.signing_time_pdf),
        signature.claimed_signing_time.cms_signing_time.is_none(),
        signature
            .docmdp
            .as_ref()
            .is_none_or(|docmdp| !docmdp.certification_signature),
        signature.findings.iter().all(|finding| {
            !matches!(
                finding.severity,
                FindingSeverity::Error | FindingSeverity::Fatal
            )
        }),
    ];
    if base_checks.iter().any(|ok| !ok) {
        return Err("new signature");
    }

    // Level-specific independent verification checks (NO silent downgrade).
    match level {
        RequestedPadesLevel::PadesBB => {
            if signature.document_modification != ModificationScope::NoLaterRevision
                || c.checked_add(d) != Some(report.file_length)
            {
                return Err("b-b revision scope");
            }
        }
        RequestedPadesLevel::PadesBT => {
            if signature.document_modification != ModificationScope::NoLaterRevision
                || c.checked_add(d) != Some(report.file_length)
            {
                return Err("b-t revision scope");
            }
            let ts_ok = signature.signature_timestamp.as_ref().is_some_and(|ts| {
                ts.timestamp_type == TimestampType::SignatureTimestamp
                    && ts.gen_time_unix.is_some()
                    && matches!(
                        ts.timestamp_status,
                        TimestampStatus::Valid | TimestampStatus::UntrustedTsa
                    )
            });
            if !ts_ok {
                return Err("b-t timestamp missing or invalid");
            }
        }
        RequestedPadesLevel::PadesBLT => {
            let ts_ok = signature.signature_timestamp.as_ref().is_some_and(|ts| {
                ts.timestamp_type == TimestampType::SignatureTimestamp
                    && ts.gen_time_unix.is_some()
                    && matches!(
                        ts.timestamp_status,
                        TimestampStatus::Valid | TimestampStatus::UntrustedTsa
                    )
            });
            let dss_ok = report.dss_summary.as_ref().is_some_and(|d| d.present);
            let rev_ok = signature.revocation_status == RevocationStatus::Good;
            let later_ok = signature.later_revisions.len() == 1
                && signature.later_revisions[0].kind == LaterRevisionKind::Unsigned;
            if !ts_ok || !dss_ok || !rev_ok || !later_ok {
                return Err("b-lt requirements not met");
            }
        }
        RequestedPadesLevel::PadesBLTA => {
            let ts_ok = signature.signature_timestamp.as_ref().is_some_and(|ts| {
                ts.timestamp_type == TimestampType::SignatureTimestamp
                    && ts.gen_time_unix.is_some()
                    && matches!(
                        ts.timestamp_status,
                        TimestampStatus::Valid | TimestampStatus::UntrustedTsa
                    )
            });
            let dss_ok = report.dss_summary.as_ref().is_some_and(|d| d.present);
            let rev_ok = signature.revocation_status == RevocationStatus::Good;
            let later_ok = signature.later_revisions.len() == 2
                && signature.later_revisions[0].kind == LaterRevisionKind::Unsigned
                && signature.later_revisions[1].kind == LaterRevisionKind::DocumentTimestamp;
            let last_rev = report.revisions.revision_count.checked_sub(1);
            let doc_ts_ok = report.doc_timestamps.iter().any(|dts| {
                dts.revision_index == last_rev
                    && dts.byte_range_valid
                    && dts.gen_time_unix.is_some()
                    && matches!(
                        dts.timestamp_status,
                        TimestampStatus::Valid | TimestampStatus::UntrustedTsa
                    )
            });
            if !ts_ok || !dss_ok || !rev_ok || !later_ok || !doc_ts_ok {
                return Err("b-lta requirements not met");
            }
        }
    }

    // If signer + TSA(s) are trusted under active settings, validated level MUST match requested!
    if signature.trust_status == TrustChainStatus::Trusted {
        let sig_ts_trusted = !level.requires_timestamp()
            || signature
                .signature_timestamp
                .as_ref()
                .is_some_and(|ts| ts.trust_status == Some(TrustChainStatus::Trusted));
        let last_rev = report.revisions.revision_count.checked_sub(1);
        let doc_ts_trusted = !level.requires_archive_timestamp()
            || report.doc_timestamps.iter().any(|dts| {
                dts.revision_index == last_rev && dts.trust_status == TrustChainStatus::Trusted
            });
        if sig_ts_trusted
            && doc_ts_trusted
            && signature.pades_validated_level != level.as_pades_level()
        {
            return Err("validated level mismatch");
        }
    }

    // Every earlier signature: same cryptographic result; its only change is the later
    // revision(s) this operation appended.
    let expected_suffix: &[LaterRevisionKind] = match level {
        RequestedPadesLevel::PadesBB | RequestedPadesLevel::PadesBT => &[LaterRevisionKind::Signed],
        RequestedPadesLevel::PadesBLT => &[LaterRevisionKind::Signed, LaterRevisionKind::Unsigned],
        RequestedPadesLevel::PadesBLTA => &[
            LaterRevisionKind::Signed,
            LaterRevisionKind::Unsigned,
            LaterRevisionKind::DocumentTimestamp,
        ],
    };
    for before in &baseline.signatures {
        let after = report
            .signatures
            .iter()
            .find(|candidate| candidate.signature_id == before.signature_id)
            .ok_or("earlier signature missing")?;
        let detected_ok = if !level.requires_dss() {
            after.pades_detected_level == before.pades_detected_level
        } else {
            after.pades_detected_level == before.pades_detected_level
                || matches!(
                    (before.pades_detected_level, after.pades_detected_level),
                    (
                        PadesLevel::PadesBT,
                        PadesLevel::PadesBLT | PadesLevel::PadesBLTA
                    ) | (PadesLevel::PadesBLT, PadesLevel::PadesBLTA)
                )
        };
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
            && detected_ok
            && after.docmdp == before.docmdp;
        let expected_len = before
            .later_revisions
            .len()
            .saturating_add(expected_suffix.len());
        let suffix_matches = after.later_revisions.len() == expected_len
            && after.later_revisions.starts_with(&before.later_revisions)
            && after.later_revisions[before.later_revisions.len()..]
                .iter()
                .map(|r| r.kind)
                .eq(expected_suffix.iter().copied());
        let modification_ok = match before.document_modification {
            ModificationScope::NoLaterRevision => {
                after.document_modification == ModificationScope::LaterRevisionUnclassified
            }
            other => after.document_modification == other,
        };
        if !same || !suffix_matches || !modification_ok {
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
    pades_level: Option<RequestedPadesLevel>,
    tsa_endpoint_id: Option<String>,
    settings: SignatureSettings,
    store: &DocumentSessionStore,
    test_support: Option<Arc<SigningTestSupport>>,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    let settings = test_support
        .as_ref()
        .and_then(|s| s.settings.clone())
        .unwrap_or(settings);
    let requested_level = pades_level
        .or_else(|| test_support.as_ref().and_then(|s| s.pades_level))
        .unwrap_or_default();
    let tsa_endpoint_id = tsa_endpoint_id.or_else(|| {
        test_support
            .as_ref()
            .and_then(|s| s.tsa_endpoint_id.clone())
    });

    // Fail-closed preflight BEFORE opening any key or spawning workers: NO silent downgrade!
    let tsa_config = if requested_level.requires_timestamp() {
        Some(resolve_tsa_endpoint(&settings, tsa_endpoint_id.as_deref())?)
    } else {
        None
    };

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
                #[cfg(feature = "signing-test-support")]
                let allow_loopback = test_support
                    .as_ref()
                    .is_some_and(|s| s.allow_loopback_for_test);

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
                    .unwrap_or_else(|| estimate_placeholder_for_level(&identity, requested_level));
                let ttl = test_support
                    .as_ref()
                    .and_then(|support| support.nonce_ttl)
                    .unwrap_or(signing_broker::session::NONCE_TTL);
                let mut resized = false;
                let mut attempt = 0u8;
                let (prepared, mut current_output_name, sig_vri_key, verified_sig_ts) = loop {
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

                    // B-T+: fetch and locally verify RFC 3161 signature timestamp over signature_value.
                    let (ts_token_b64, ts_nonce, verified_ts) = if let Some(tsa) = &tsa_config {
                        let policy = build_network_policy(
                            &settings,
                            Some(tsa.timeout_secs),
                            #[cfg(feature = "signing-test-support")]
                            allow_loopback,
                        );
                        let (token_der, req_nonce, verified) =
                            fetch_and_verify_timestamp_over_data(tsa, &signature_value, &policy)?;
                        (
                            Some(base64_encode(&token_der)),
                            Some(req_nonce),
                            Some(verified),
                        )
                    } else {
                        (None, None, None)
                    };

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
                            signature_timestamp_token_der: ts_token_b64,
                            signature_timestamp_nonce: ts_nonce,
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
                            output_name: name,
                            vri_key,
                            ..
                        } if name == output_name => {
                            break (prepared, output_name, vri_key, verified_ts);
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
                // The key is no longer needed: zero it before LTV/verification/publication.
                drop(handle);
                phase(SigningTestPhase::AfterFinalize, &job_dir);

                let timestamp_gen_time = verified_sig_ts.as_ref().map(|t| t.gen_time_utc.clone());
                let mut dss_embedded = false;
                let mut archive_timestamp_embedded = false;

                // B-LT+: collect signer chain + TSA chain + OCSP/CRL revocation proofs and append
                // incremental /DSS + /VRI inside the job worker. Fail closed if unavailable.
                if requested_level.requires_dss() {
                    context.cancellation.check_cancelled()?;
                    let mut extra_certs = vec![identity.certificate_der.clone()];
                    extra_certs.extend(identity.chain_der.iter().cloned());
                    if let Some(ts) = &verified_sig_ts {
                        extra_certs.push(ts.tsa_cert_der.clone());
                        extra_certs.extend(ts.embedded_certs_der.iter().cloned());
                    }
                    let cert_pool = build_anchor_cert_pool(&extra_certs, &settings);
                    let rev_policy = build_network_policy(
                        &settings,
                        None,
                        #[cfg(feature = "signing-test-support")]
                        allow_loopback,
                    );
                    let validation_time_unix = verified_sig_ts
                        .as_ref()
                        .map(|ts| ts.gen_time_unix)
                        .unwrap_or_else(|| {
                            now.duration_since(UNIX_EPOCH)
                                .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
                                .unwrap_or(0)
                        });
                    let CollectedRevocation {
                        issuer_der,
                        ocsp_der,
                        crl_der,
                    } = fetch_and_verify_revocation_for_cert(
                        &identity.certificate_der,
                        &cert_pool,
                        validation_time_unix,
                        &rev_policy,
                    )?;
                    if ocsp_der.is_none() && crl_der.is_none() {
                        return Err(operation_error(
                            SIGNATURE_LTV_DATA_UNAVAILABLE,
                            "PAdES B-LT/B-LTA için geçerli iptal verisi (OCSP/CRL) alınamadı",
                        ));
                    }

                    let mut dss_certs: Vec<Vec<u8>> = Vec::new();
                    let mut seen = HashSet::new();
                    for cert in extra_certs.into_iter().chain(issuer_der) {
                        if seen.insert(cert.clone()) {
                            dss_certs.push(cert);
                        }
                    }
                    let mut dss_ocsps: Vec<Vec<u8>> = Vec::new();
                    let mut dss_crls: Vec<Vec<u8>> = Vec::new();
                    if let Some(ocsp) = ocsp_der {
                        dss_ocsps.push(ocsp);
                    }
                    if let Some(crl) = crl_der {
                        dss_crls.push(crl);
                    }

                    let mut vri_map = BTreeMap::new();
                    if let Some(vri_key) = sig_vri_key {
                        vri_map.insert(
                            vri_key,
                            StagedVriInput {
                                certs_b64: dss_certs.iter().map(|c| base64_encode(c)).collect(),
                                ocsps_b64: dss_ocsps.iter().map(|o| base64_encode(o)).collect(),
                                crls_b64: dss_crls.iter().map(|c| base64_encode(c)).collect(),
                                tu: Some(signing_time_pdf.clone()),
                            },
                        );
                    }
                    let staged_dss = StagedDssInput {
                        certs_b64: dss_certs.iter().map(|c| base64_encode(c)).collect(),
                        ocsps_b64: dss_ocsps.iter().map(|o| base64_encode(o)).collect(),
                        crls_b64: dss_crls.iter().map(|c| base64_encode(c)).collect(),
                        vri: vri_map,
                    };
                    let dss_input_name = write_staged_dss_input(&job_dir, &staged_dss)?;
                    let dss_output_name = random_job_file(FINAL_PREFIX);
                    let dss_res = crate::job_worker::run_job(
                        &context,
                        crate::job_worker::JobCommand::AppendDss {
                            input_name: Some(current_output_name.clone()),
                            dss_input_name,
                            output_name: dss_output_name.clone(),
                        },
                        LTV_WORKER_TIMEOUT,
                    )?;
                    let crate::job_worker::JobResult::DssAppended(dss_out) = dss_res else {
                        return Err(protocol("DSS ekleme worker'ı beklenmeyen sonuç döndürdü"));
                    };
                    if dss_out.output_name != dss_output_name {
                        return Err(protocol("DSS ekleme worker'ı başka bir dosya bildirdi"));
                    }
                    current_output_name = dss_output_name;
                    dss_embedded = true;
                }

                // B-LTA: append incremental /DocTimeStamp covering the signature & /DSS.
                if requested_level.requires_archive_timestamp() {
                    let Some(tsa) = &tsa_config else {
                        return Err(operation_error(
                            SIGNATURE_TSA_NOT_CONFIGURED,
                            "Arşiv zaman damgası için TSA yapılandırılmamış",
                        ));
                    };
                    let policy = build_network_policy(
                        &settings,
                        Some(tsa.timeout_secs),
                        #[cfg(feature = "signing-test-support")]
                        allow_loopback,
                    );
                    let (lta_output_name, _doc_ts_utc) = run_doc_timestamp_chain(
                        &context,
                        &job_dir,
                        Some(&current_output_name),
                        tsa,
                        &policy,
                    )?;
                    current_output_name = lta_output_name;
                    archive_timestamp_embedded = true;
                }

                let output_path = job_dir.join(&current_output_name);
                let fail_verification = |path: &Path| {
                    let _ = std::fs::remove_file(path);
                    verification_failed()
                };
                let result = crate::job_worker::run_job(
                    &context,
                    crate::job_worker::JobCommand::VerifySignedOutput {
                        content_generation: generation,
                        output_name: current_output_name.clone(),
                        settings: settings.clone(),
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
                    requested_level,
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
                    trust_status: new_signature.trust_status,
                    pades_level: new_signature.pades_detected_level,
                    timestamp_gen_time,
                    dss_embedded,
                    archive_timestamp_embedded,
                })
            },
        )
        .await;
    drop(export_guard);
    outcome
}

fn pades_rank(level: PadesLevel) -> u8 {
    match level {
        PadesLevel::None => 0,
        PadesLevel::PadesBB => 1,
        PadesLevel::PadesBT => 2,
        PadesLevel::PadesBLT => 3,
        PadesLevel::PadesBLTA => 4,
    }
}

#[allow(clippy::too_many_arguments)]
async fn enable_ltv_internal(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    target_path: String,
    tsa_endpoint_id: Option<String>,
    add_archive_timestamp: Option<bool>,
    settings: SignatureSettings,
    store: &DocumentSessionStore,
    #[cfg(feature = "signing-test-support")] allow_loopback: bool,
) -> Result<SessionJobOutcome<LtvUpgradeReport>, DocumentSessionError> {
    let add_archive = add_archive_timestamp.unwrap_or(false);
    if settings.ltv.offline_only {
        return Err(DocumentSessionError::new(
            SIGNATURE_OFFLINE_MODE,
            "Çevrimdışı mod etkin; LTV verisi veya arşiv zaman damgası eklenemez",
        ));
    }
    let tsa_config = if add_archive {
        Some(resolve_tsa_endpoint(&settings, tsa_endpoint_id.as_deref())?)
    } else {
        None
    };

    let export_guard = store
        .acquire_verified_artifact_export_guard(&session_id, expected_content_generation)
        .await?;
    let target = target_preflight(&target_path, &export_guard.paths)?;
    let _slot = signing_broker::session::broker().acquire(&session_id, &job_id)?;
    let probe = store.session_generation_probe(&session_id)?;
    let now = SystemTime::now();
    let tu_pdf = signing_broker::attrs::pdf_date(now)?;

    let outcome = store
        .run_snapshot_job(
            &job_id,
            &session_id,
            expected_content_generation,
            move |context| {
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

                // Step 1: Extract existing signatures' public certs & VRI keys in job worker.
                let extract_res = crate::job_worker::run_job(
                    &context,
                    crate::job_worker::JobCommand::ExtractLtvMaterial {
                        content_generation: generation,
                        settings: settings.clone(),
                    },
                    LTV_WORKER_TIMEOUT,
                )?;
                let crate::job_worker::JobResult::LtvMaterialExtracted(material) = extract_res
                else {
                    return Err(protocol(
                        "LTV malzeme çıkarım worker'ı beklenmeyen sonuç döndürdü",
                    ));
                };
                crate::signature_verification::validate_report(
                    &material.baseline,
                    &owner,
                    generation,
                )?;

                // Step 2: Collect revocation data (OCSP/CRL) for each signature.
                let rev_policy = build_network_policy(
                    &settings,
                    None,
                    #[cfg(feature = "signing-test-support")]
                    allow_loopback,
                );
                let validation_time_unix = now
                    .duration_since(UNIX_EPOCH)
                    .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
                    .unwrap_or(0);

                let mut all_certs: Vec<Vec<u8>> = Vec::new();
                let mut seen_certs: HashSet<Vec<u8>> = HashSet::new();
                let mut all_ocsps: Vec<Vec<u8>> = Vec::new();
                let mut seen_ocsps: HashSet<Vec<u8>> = HashSet::new();
                let mut all_crls: Vec<Vec<u8>> = Vec::new();
                let mut seen_crls: HashSet<Vec<u8>> = HashSet::new();
                let mut vri_map: BTreeMap<String, StagedVriInput> = BTreeMap::new();

                for entry in &material.entries {
                    context.cancellation.check_cancelled()?;
                    let mut entry_certs: Vec<Vec<u8>> = Vec::new();
                    if let Some(signer_b64) = &entry.signer_cert_der_b64 {
                        if let Some(der) = base64_decode(signer_b64) {
                            entry_certs.push(der);
                        }
                    }
                    for c_b64 in entry
                        .embedded_certs_der_b64
                        .iter()
                        .chain(entry.tsa_certs_der_b64.iter())
                    {
                        if let Some(der) = base64_decode(c_b64) {
                            if !entry_certs.contains(&der) {
                                entry_certs.push(der);
                            }
                        }
                    }
                    let cert_pool = build_anchor_cert_pool(&entry_certs, &settings);

                    let mut entry_ocsps: Vec<Vec<u8>> = Vec::new();
                    let mut entry_crls: Vec<Vec<u8>> = Vec::new();

                    if !entry.already_has_good_revocation {
                        let signer_der = entry
                            .signer_cert_der_b64
                            .as_deref()
                            .and_then(base64_decode)
                            .ok_or_else(|| {
                                operation_error(
                                    SIGNATURE_LTV_DATA_UNAVAILABLE,
                                    "İmzalayan sertifikası LTV için bulunamadı",
                                )
                            })?;
                        let CollectedRevocation {
                            issuer_der,
                            ocsp_der,
                            crl_der,
                        } = fetch_and_verify_revocation_for_cert(
                            &signer_der,
                            &cert_pool,
                            validation_time_unix,
                            &rev_policy,
                        )?;
                        if ocsp_der.is_none() && crl_der.is_none() {
                            return Err(operation_error(
                                SIGNATURE_LTV_DATA_UNAVAILABLE,
                                "LTV eklemek için geçerli OCSP/CRL iptal verisi alınamadı",
                            ));
                        }
                        if let Some(issuer) = issuer_der {
                            if !entry_certs.contains(&issuer) {
                                entry_certs.push(issuer);
                            }
                        }
                        if let Some(ocsp) = ocsp_der {
                            entry_ocsps.push(ocsp);
                        }
                        if let Some(crl) = crl_der {
                            entry_crls.push(crl);
                        }
                    }

                    for cert in &entry_certs {
                        if seen_certs.insert(cert.clone()) {
                            all_certs.push(cert.clone());
                        }
                    }
                    for ocsp in &entry_ocsps {
                        if seen_ocsps.insert(ocsp.clone()) {
                            all_ocsps.push(ocsp.clone());
                        }
                    }
                    for crl in &entry_crls {
                        if seen_crls.insert(crl.clone()) {
                            all_crls.push(crl.clone());
                        }
                    }
                    vri_map.insert(
                        entry.vri_key.clone(),
                        StagedVriInput {
                            certs_b64: entry_certs.iter().map(|c| base64_encode(c)).collect(),
                            ocsps_b64: entry_ocsps.iter().map(|o| base64_encode(o)).collect(),
                            crls_b64: entry_crls.iter().map(|c| base64_encode(c)).collect(),
                            tu: Some(tu_pdf.clone()),
                        },
                    );
                }

                // Step 3: Append incremental /DSS + /VRI inside job worker.
                let staged_dss = StagedDssInput {
                    certs_b64: all_certs.iter().map(|c| base64_encode(c)).collect(),
                    ocsps_b64: all_ocsps.iter().map(|o| base64_encode(o)).collect(),
                    crls_b64: all_crls.iter().map(|c| base64_encode(c)).collect(),
                    vri: vri_map,
                };
                let dss_input_name = write_staged_dss_input(&job_dir, &staged_dss)?;
                let dss_output_name = random_job_file(FINAL_PREFIX);
                let dss_res = crate::job_worker::run_job(
                    &context,
                    crate::job_worker::JobCommand::AppendDss {
                        input_name: None,
                        dss_input_name,
                        output_name: dss_output_name.clone(),
                    },
                    LTV_WORKER_TIMEOUT,
                )?;
                let crate::job_worker::JobResult::DssAppended(dss_out) = dss_res else {
                    return Err(protocol("DSS ekleme worker'ı beklenmeyen sonuç döndürdü"));
                };
                if dss_out.output_name != dss_output_name {
                    return Err(protocol("DSS ekleme worker'ı başka bir dosya bildirdi"));
                }

                // Step 4: Optional incremental /DocTimeStamp.
                let mut current_output_name = dss_output_name;
                let mut archive_timestamp_added = false;
                if let Some(tsa) = &tsa_config {
                    let tsa_policy = build_network_policy(
                        &settings,
                        Some(tsa.timeout_secs),
                        #[cfg(feature = "signing-test-support")]
                        allow_loopback,
                    );
                    let (lta_output_name, _) = run_doc_timestamp_chain(
                        &context,
                        &job_dir,
                        Some(&current_output_name),
                        tsa,
                        &tsa_policy,
                    )?;
                    current_output_name = lta_output_name;
                    archive_timestamp_added = true;
                }

                // Step 5: Independent offline verification of the upgraded output.
                let output_path = job_dir.join(&current_output_name);
                let fail_verification = |path: &Path| {
                    let _ = std::fs::remove_file(path);
                    verification_failed()
                };
                let verify_res = crate::job_worker::run_job(
                    &context,
                    crate::job_worker::JobCommand::VerifySignedOutput {
                        content_generation: generation,
                        output_name: current_output_name.clone(),
                        settings: settings.clone(),
                    },
                    VERIFY_TIMEOUT,
                )
                .map_err(|_| fail_verification(&output_path))?;
                let crate::job_worker::JobResult::SignedOutputVerification(verification) =
                    verify_res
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

                let report = &verification.report;
                let expected_added_sigs = if archive_timestamp_added {
                    1usize
                } else {
                    0usize
                };
                let count_ok = report.signatures.len()
                    == material
                        .baseline
                        .signatures
                        .len()
                        .saturating_add(expected_added_sigs);
                let dss_ok = report.dss_summary.as_ref().is_some_and(|d| d.present);
                let archive_ok = !archive_timestamp_added || {
                    let last_rev = report.revisions.revision_count.checked_sub(1);
                    report.doc_timestamps.iter().any(|dts| {
                        dts.revision_index == last_rev
                            && dts.byte_range_valid
                            && dts.gen_time_unix.is_some()
                            && matches!(
                                dts.timestamp_status,
                                TimestampStatus::Valid | TimestampStatus::UntrustedTsa
                            )
                    })
                };
                let all_prior_preserved = material.baseline.signatures.iter().all(|before| {
                    report.signatures.iter().any(|after| {
                        after.signature_id == before.signature_id
                            && after.kind == before.kind
                            && after.byte_range == before.byte_range
                            && after.byte_range_status == before.byte_range_status
                            && after.contents_digest == before.contents_digest
                            && after.cryptographic_integrity == before.cryptographic_integrity
                            && after.signer_identity == before.signer_identity
                            && (before.kind != SignatureKind::Signature
                                || after.revocation_status == RevocationStatus::Good)
                    })
                });
                let prefix_ok = verification.prefix_matches_snapshot
                    && prefix_digest(&output_path, snapshot_len).as_deref()
                        == Some(snapshot_sha256.as_str())
                    && crate::document_io::sha256_file(&output_path)
                        .ok()
                        .as_deref()
                        == Some(verification.output_sha256.as_str());

                if report.inspection_status != InspectionStatus::Complete
                    || !count_ok
                    || !dss_ok
                    || !archive_ok
                    || !all_prior_preserved
                    || !prefix_ok
                {
                    return Err(fail_verification(&output_path));
                }

                // Compute achieved PAdES level honestly from verified output.
                let max_validated = report
                    .signatures
                    .iter()
                    .filter(|s| s.kind == SignatureKind::Signature)
                    .map(|s| s.pades_validated_level)
                    .max_by_key(|l| pades_rank(*l))
                    .unwrap_or(PadesLevel::None);
                let max_detected = report
                    .signatures
                    .iter()
                    .filter(|s| s.kind == SignatureKind::Signature)
                    .map(|s| s.pades_detected_level)
                    .max_by_key(|l| pades_rank(*l))
                    .unwrap_or(PadesLevel::None);
                let pades_level_achieved = if max_validated != PadesLevel::None {
                    max_validated
                } else {
                    max_detected
                };

                // Step 6: Generation re-check and atomic publication.
                context.cancellation.check_cancelled()?;
                if probe.check(generation).is_err() {
                    return Err(operation_error(
                        SIGNATURE_SOURCE_CHANGED,
                        "Belge LTV ekleme sırasında değişti; hiçbir dosya yazılmadı",
                    ));
                }
                let commit = crate::document_io::atomic_publish_verified_artifact(
                    "pades_ltv_publish",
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

                Ok(LtvUpgradeReport {
                    target_path: target.canonical.to_string_lossy().into_owned(),
                    dss_certs_added: dss_out.dss_certs_added,
                    dss_ocsps_added: dss_out.dss_ocsps_added,
                    dss_crls_added: dss_out.dss_crls_added,
                    vri_entries_added: dss_out.vri_entries_added,
                    archive_timestamp_added,
                    preserved_signature_count: material.baseline.total_signatures,
                    pades_level_achieved,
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

/// Signs the session's current document into a new file at `target_path` (PAdES B-B default,
/// or B-T / B-LT / B-LTA when requested with configured TSA & online policy). The session is
/// never mutated.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_session_pades_signature(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    pkcs12_path: String,
    password: String,
    target_path: String,
    pades_level: Option<RequestedPadesLevel>,
    tsa_endpoint_id: Option<String>,
    app: tauri::AppHandle,
    store: tauri::State<'_, DocumentSessionStore>,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    let settings = crate::signature_settings::read_signature_settings_for_app(&app)?;
    create_signature_internal(
        job_id,
        session_id,
        expected_content_generation,
        KeySource::Pkcs12 {
            path: pkcs12_path,
            password: Password::new(password),
        },
        target_path,
        pades_level,
        tsa_endpoint_id,
        settings,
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
        None,
        None,
        SignatureSettings::default(),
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
        None,
        None,
        SignatureSettings::default(),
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

/// G3b/G5: signs with a Keychain identity (by certificate SHA-256). No password crosses IPC;
/// the system asks for authorization itself when the key requires it.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn create_session_pades_signature_keychain(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    certificate_sha256: String,
    target_path: String,
    pades_level: Option<RequestedPadesLevel>,
    tsa_endpoint_id: Option<String>,
    app: tauri::AppHandle,
    store: tauri::State<'_, DocumentSessionStore>,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    let settings = crate::signature_settings::read_signature_settings_for_app(&app)?;
    create_signature_internal(
        job_id,
        session_id,
        expected_content_generation,
        KeySource::Keychain { certificate_sha256 },
        target_path,
        pades_level,
        tsa_endpoint_id,
        settings,
        &store,
        None,
    )
    .await
}

/// G5: Upgrades an already-signed PDF copy with incremental `/DSS` + `/VRI` and optional
/// `/DocTimeStamp` (archive timestamp). Independently verifies all prior signatures remain
/// intact before atomic publication.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn enable_session_pades_ltv(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    target_path: String,
    tsa_endpoint_id: Option<String>,
    add_archive_timestamp: Option<bool>,
    app: tauri::AppHandle,
    store: tauri::State<'_, DocumentSessionStore>,
) -> Result<SessionJobOutcome<LtvUpgradeReport>, DocumentSessionError> {
    let settings = crate::signature_settings::read_signature_settings_for_app(&app)?;
    enable_ltv_internal(
        job_id,
        session_id,
        expected_content_generation,
        target_path,
        tsa_endpoint_id,
        add_archive_timestamp,
        settings,
        &store,
        #[cfg(feature = "signing-test-support")]
        false,
    )
    .await
}

#[cfg(feature = "signing-test-support")]
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn enable_session_pades_ltv_with_test_support(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    target_path: String,
    tsa_endpoint_id: Option<String>,
    add_archive_timestamp: Option<bool>,
    settings: SignatureSettings,
    allow_loopback: bool,
    store: &DocumentSessionStore,
) -> Result<SessionJobOutcome<LtvUpgradeReport>, DocumentSessionError> {
    enable_ltv_internal(
        job_id,
        session_id,
        expected_content_generation,
        target_path,
        tsa_endpoint_id,
        add_archive_timestamp,
        settings,
        store,
        allow_loopback,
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
        None,
        None,
        SignatureSettings::default(),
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

    #[test]
    fn resolve_tsa_enforces_offline_mode_and_configured_endpoint() {
        let mut settings = SignatureSettings::default();
        let err = resolve_tsa_endpoint(&settings, None).unwrap_err();
        assert_eq!(err.code, SIGNATURE_OFFLINE_MODE);

        settings.ltv.offline_only = false;
        let err = resolve_tsa_endpoint(&settings, None).unwrap_err();
        assert_eq!(err.code, SIGNATURE_TSA_NOT_CONFIGURED);

        settings.ltv.tsa_endpoints.push(TsaEndpointConfig {
            id: "tsa-a".into(),
            label: "TSA A".into(),
            url: "https://tsa.example.org/tsr".into(),
            timeout_secs: 10,
            enabled: false,
        });
        settings.ltv.default_tsa_id = Some("tsa-a".into());
        let err = resolve_tsa_endpoint(&settings, None).unwrap_err();
        assert_eq!(err.code, SIGNATURE_TSA_NOT_CONFIGURED);

        settings.ltv.tsa_endpoints[0].enabled = true;
        let resolved = resolve_tsa_endpoint(&settings, None).unwrap();
        assert_eq!(resolved.id, "tsa-a");
    }
}
