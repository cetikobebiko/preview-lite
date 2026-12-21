//! Signature verification (Prompt 11 G2/G4/G5; pades-architecture-design.md).
//!
//! Placement (§6.1): everything that parses the PDF, CMS, X.509 trust chain, `/DSS`,
//! `/DocTimeStamp`, or OCSP/CRL evidence runs in the ephemeral job worker
//! (`JobCommand::InspectSignatures`). The main process reads persisted `SignatureSettings`,
//! passes them into the job worker, bound-checks the typed report ([`validate_report`]), and
//! forwards it to the UI without ever parsing PDF or DER bytes.

pub mod byte_range;
pub mod cms_verify;
pub mod digest;
pub mod discovery;
pub mod inspect;
pub mod limits;
pub mod report;
pub mod revisions;
pub mod structure;

pub use report::*;

use crate::document_session::{SessionJobOperationError, SessionJobOutcome};
use crate::signature_settings::SignatureSettings;

fn invalid_report(message: impl Into<String>) -> SessionJobOperationError {
    SessionJobOperationError::failed_with_code("SIGNATURE_REPORT_INVALID", message)
}

/// Main-process check of the worker's report: identity, schema, bounds, and strict
/// anti-overclaiming invariants. Anything outside the limits means the worker misbehaved;
/// the report is rejected, not trimmed.
pub fn validate_report(
    report: &PdfSignatureVerificationReport,
    session_id: &str,
    content_generation: u64,
) -> Result<(), SessionJobOperationError> {
    if report.schema_version != SIGNATURE_REPORT_SCHEMA_VERSION {
        return Err(invalid_report("İmza raporu şema sürümü eşleşmedi"));
    }
    if report.session_id != session_id || report.content_generation != content_generation {
        return Err(invalid_report(
            "İmza raporu başka bir oturuma ya da sürüme ait",
        ));
    }
    if report.signatures.len() > limits::MAX_SIGNATURES
        || report.doc_timestamps.len() > limits::MAX_SIGNATURES
        || report.global_findings.len() > limits::MAX_GLOBAL_FINDINGS
        || report.revisions.revision_ends.len() > limits::MAX_REVISIONS
        || report.total_signatures as usize != report.signatures.len()
    {
        return Err(invalid_report("İmza raporu sınırların dışında"));
    }
    let hex_ok = |value: &str, length: usize| {
        value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    if !hex_ok(&report.document_digest, 64) {
        return Err(invalid_report("İmza raporunda belge özeti geçersiz"));
    }
    let short = |value: &Option<String>, max: usize| {
        value
            .as_ref()
            .is_none_or(|value| value.chars().count() <= max + 1)
    };
    let findings_ok = |findings: &[ValidationFinding]| {
        findings.iter().all(|finding| {
            finding.code.len() <= 64
                && finding.message.chars().count() <= limits::MAX_CONTEXT_CHARS
                && short(&finding.context, limits::MAX_CONTEXT_CHARS)
        })
    };
    if !findings_ok(&report.global_findings) {
        return Err(invalid_report("İmza raporu bulguları sınırların dışında"));
    }
    if let Some(dss) = &report.dss_summary {
        if dss.vri_keys.len() > crate::signature_ltv::dss::MAX_DSS_VRI_ENTRIES
            || !dss.vri_keys.iter().all(|key| key.len() <= 64)
        {
            return Err(invalid_report(
                "İmza raporundaki DSS özeti sınırların dışında",
            ));
        }
    }
    for dts in &report.doc_timestamps {
        if !short(&dts.tsa_subject, limits::MAX_NAME_COMPONENT_CHARS) {
            return Err(invalid_report(
                "İmza raporundaki belge zaman damgası sınırların dışında",
            ));
        }
    }

    let dss_present = report.dss_summary.as_ref().is_some_and(|dss| dss.present);
    let has_valid_trusted_doc_ts = report.doc_timestamps.iter().any(|dts| {
        dts.byte_range_valid
            && dts.timestamp_status == TimestampStatus::Valid
            && dts.trust_status == TrustChainStatus::Trusted
    });

    for signature in &report.signatures {
        let identity_ok = signature.signer_identity.as_ref().is_none_or(|identity| {
            short(&identity.common_name, limits::MAX_NAME_COMPONENT_CHARS)
                && short(&identity.organization, limits::MAX_NAME_COMPONENT_CHARS)
                && short(&identity.country, limits::MAX_NAME_COMPONENT_CHARS)
                && identity.certificate_issuer.chars().count() <= limits::MAX_CONTEXT_CHARS + 1
                && identity.certificate_serial.len() <= 128
                && hex_ok(&identity.certificate_sha256_fingerprint, 64)
        });
        let ts_ok = signature.signature_timestamp.as_ref().is_none_or(|ts| {
            short(&ts.tsa_subject, limits::MAX_NAME_COMPONENT_CHARS)
                && short(&ts.policy_oid, limits::MAX_NAME_COMPONENT_CHARS)
                && short(&ts.gen_time_utc, 64)
        });
        let trust_detail_ok = signature.trust_detail.as_ref().is_none_or(|detail| {
            detail.chain_subjects.len() <= 32
                && detail.chain_fingerprints_sha256.len() <= 32
                && detail.reasons.len() <= 64
                && detail
                    .chain_fingerprints_sha256
                    .iter()
                    .all(|fp| hex_ok(fp, 64))
        });
        if !hex_ok(&signature.signature_id, 32)
            || !hex_ok(&signature.contents_digest, 64)
            || signature.byte_range.len() > 8
            || signature.findings.len() > limits::MAX_FINDINGS_PER_SIGNATURE
            || !findings_ok(&signature.findings)
            || !short(&signature.field_name, limits::MAX_FIELD_NAME_CHARS)
            || !short(&signature.reason, limits::MAX_REASON_CHARS)
            || !short(&signature.sub_filter, limits::MAX_NAME_COMPONENT_CHARS)
            || !identity_ok
            || !ts_ok
            || !trust_detail_ok
            || signature.later_revisions.len() > limits::MAX_REVISIONS
        {
            return Err(invalid_report(
                "İmza raporundaki bir imza sınırların dışında",
            ));
        }

        // Strict anti-overclaiming invariants for G4/G5 validated PAdES levels.
        if signature.pades_validated_level != PadesLevel::None {
            if signature.kind != SignatureKind::Signature
                || signature.byte_range_status != ByteRangeStatus::Valid
                || signature.cryptographic_integrity != CryptographicIntegrityStatus::Valid
                || signature.trust_status != TrustChainStatus::Trusted
            {
                return Err(invalid_report(
                    "İmza raporu doğrulanmamış bir PAdES düzeyi iddia ediyor",
                ));
            }
            if matches!(
                signature.pades_validated_level,
                PadesLevel::PadesBT | PadesLevel::PadesBLT | PadesLevel::PadesBLTA
            ) {
                let ts_ok = signature.signature_timestamp.as_ref().is_some_and(|ts| {
                    ts.timestamp_status == TimestampStatus::Valid
                        && ts.trust_status == Some(TrustChainStatus::Trusted)
                });
                if !ts_ok {
                    return Err(invalid_report(
                        "İmza raporu güvenilir zaman damgası olmadan B-T+ iddia ediyor",
                    ));
                }
            }
            if matches!(
                signature.pades_validated_level,
                PadesLevel::PadesBLT | PadesLevel::PadesBLTA
            ) && (!dss_present || signature.revocation_status != RevocationStatus::Good)
            {
                return Err(invalid_report(
                    "İmza raporu DSS/iptal kanıtı olmadan B-LT+ iddia ediyor",
                ));
            }
            if signature.pades_validated_level == PadesLevel::PadesBLTA && !has_valid_trusted_doc_ts
            {
                return Err(invalid_report(
                    "İmza raporu güvenilir belge zaman damgası olmadan B-LTA iddia ediyor",
                ));
            }
        }
    }
    let encoded =
        serde_json::to_vec(report).map_err(|_| invalid_report("İmza raporu kodlanamadı"))?;
    if encoded.len() > limits::MAX_REPORT_JSON_BYTES {
        return Err(invalid_report("İmza raporu boyut sınırını aşıyor"));
    }
    Ok(())
}

/// Read-only inspection of the session snapshot's signatures (G2/G4/G5).
#[tauri::command]
pub async fn inspect_session_signatures(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    app: tauri::AppHandle,
    store: tauri::State<'_, crate::document_session::DocumentSessionStore>,
) -> Result<
    SessionJobOutcome<PdfSignatureVerificationReport>,
    crate::document_session::DocumentSessionError,
> {
    let settings = crate::signature_settings::read_signature_settings_for_app(&app)?;
    inspect_session_signatures_with_settings(
        job_id,
        session_id,
        expected_content_generation,
        &store,
        settings,
        std::time::Duration::from_secs(180),
    )
    .await
}

pub async fn inspect_session_signatures_core(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    store: &crate::document_session::DocumentSessionStore,
    timeout: std::time::Duration,
) -> Result<
    SessionJobOutcome<PdfSignatureVerificationReport>,
    crate::document_session::DocumentSessionError,
> {
    inspect_session_signatures_with_settings(
        job_id,
        session_id,
        expected_content_generation,
        store,
        SignatureSettings::default(),
        timeout,
    )
    .await
}

pub async fn inspect_session_signatures_with_settings(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    store: &crate::document_session::DocumentSessionStore,
    settings: SignatureSettings,
    timeout: std::time::Duration,
) -> Result<
    SessionJobOutcome<PdfSignatureVerificationReport>,
    crate::document_session::DocumentSessionError,
> {
    inspect_session_signatures_internal(
        job_id,
        session_id,
        expected_content_generation,
        store,
        settings,
        timeout,
        #[cfg(feature = "signing-test-support")]
        false,
    )
    .await
}

#[cfg(feature = "signing-test-support")]
#[doc(hidden)]
pub async fn inspect_session_signatures_with_test_support(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    store: &crate::document_session::DocumentSessionStore,
    settings: SignatureSettings,
    allow_loopback_for_test: bool,
    timeout: std::time::Duration,
) -> Result<
    SessionJobOutcome<PdfSignatureVerificationReport>,
    crate::document_session::DocumentSessionError,
> {
    inspect_session_signatures_internal(
        job_id,
        session_id,
        expected_content_generation,
        store,
        settings,
        timeout,
        allow_loopback_for_test,
    )
    .await
}

async fn inspect_session_signatures_internal(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    store: &crate::document_session::DocumentSessionStore,
    settings: SignatureSettings,
    timeout: std::time::Duration,
    #[cfg(feature = "signing-test-support")] allow_loopback_for_test: bool,
) -> Result<
    SessionJobOutcome<PdfSignatureVerificationReport>,
    crate::document_session::DocumentSessionError,
> {
    store
        .run_snapshot_job(
            &job_id,
            &session_id,
            expected_content_generation,
            move |context| {
                let generation = context.captured_content_generation;
                let owner = context.owner_session_id.clone();
                let result = crate::job_worker::run_job(
                    &context,
                    crate::job_worker::JobCommand::InspectSignatures {
                        schema_version: SIGNATURE_REPORT_SCHEMA_VERSION,
                        content_generation: generation,
                        settings: settings.clone(),
                        #[cfg(feature = "signing-test-support")]
                        allow_loopback_for_test,
                    },
                    timeout,
                )
                .map_err(|error| match error {
                    // A panic aborts the worker (release `panic = "abort"`): typed outcome.
                    SessionJobOperationError::Failed(failure)
                        if failure.code == "SESSION_JOB_WORKER_CRASHED" =>
                    {
                        SessionJobOperationError::failed_with_code(
                            limits::SIGNATURE_INPUT_UNSUPPORTED,
                            "İmza doğrulayıcısı bu belgede beklenmedik biçimde durdu",
                        )
                    }
                    other => other,
                })?;
                let crate::job_worker::JobResult::SignatureInspection(report) = result else {
                    return Err(invalid_report("İmza worker'ı beklenmeyen sonuç döndürdü"));
                };
                validate_report(&report, &owner, generation)?;
                Ok(report)
            },
        )
        .await
}
