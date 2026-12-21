//! Worker entry of `JobCommand::InspectSignatures` (design §6.1, G2/G4/G5): every signature
//! of the immutable snapshot is checked independently (cryptographic integrity, RFC 5280 trust
//! evaluation, RFC 3161 signature & document timestamps, and offline-first `/DSS` + optional
//! online revocation). Read-only: nothing is written and the session is never mutated.

use super::byte_range::{self, ByteRangeViolation, CheckedByteRange};
use super::cms_verify::{self, CmsOutcome, DigestUnavailable};
use super::digest::{self, DigestAlgorithm};
use super::discovery::{self, DiscoveredSignature, DiscoveryError, SignatureDiscovery};
use super::limits::{self, MAX_REVISIONS, MAX_TOTAL_HASHED_BYTES};
use super::report::*;
use super::revisions::{self, RevisionScanError, Revisions};
use crate::signature_ltv::{
    self, DssStore, NetworkPolicy, RevocationSource, RevocationStatus as LtvRevocationStatus,
    TspError, VerifiedDocTimestamp, VerifiedTimestampToken,
};
use crate::signature_settings::SignatureSettings;
use crate::signature_trust::{self, EvaluationTime, TrustOverallStatus, TrustPolicyLimits};
use der::Decode as _;
use std::collections::HashSet;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use x509_cert::Certificate;

/// A job-level failure: `(code, message)`.
pub type InspectionFailure = (String, String);

fn failure(code: &str, message: &str) -> InspectionFailure {
    (code.to_string(), message.to_string())
}

/// Options controlling G4 trust & G5 LTV verification inside the worker.
#[derive(Debug, Clone, Default)]
pub struct InspectOptions {
    pub settings: SignatureSettings,
    /// Optional fixed clock override for deterministic tests (seconds since UNIX_EPOCH).
    pub now_unix: Option<u64>,
    #[cfg(any(test, feature = "signing-test-support"))]
    pub allow_loopback_for_test: bool,
}

pub fn inspect_signatures(
    snapshot: &Path,
    credential: Option<&str>,
    session_id: &str,
    content_generation: u64,
) -> Result<PdfSignatureVerificationReport, InspectionFailure> {
    inspect_signatures_with_options(
        snapshot,
        credential,
        session_id,
        content_generation,
        &InspectOptions::default(),
    )
}

pub fn inspect_signatures_with_settings(
    snapshot: &Path,
    credential: Option<&str>,
    session_id: &str,
    content_generation: u64,
    settings: &SignatureSettings,
) -> Result<PdfSignatureVerificationReport, InspectionFailure> {
    let options = InspectOptions {
        settings: settings.clone(),
        ..InspectOptions::default()
    };
    inspect_signatures_with_options(
        snapshot,
        credential,
        session_id,
        content_generation,
        &options,
    )
}

pub fn inspect_signatures_with_options(
    snapshot: &Path,
    credential: Option<&str>,
    session_id: &str,
    content_generation: u64,
    options: &InspectOptions,
) -> Result<PdfSignatureVerificationReport, InspectionFailure> {
    let file_length = std::fs::metadata(snapshot)
        .map_err(|_| failure("SESSION_JOB_PDF_OPEN_FAILED", "Snapshot okunamadı"))?
        .len();
    let document_digest = crate::document_io::sha256_file(snapshot).map_err(|_| {
        failure(
            "SESSION_JOB_PDF_OPEN_FAILED",
            "Snapshot özeti hesaplanamadı",
        )
    })?;
    let mut file = File::open(snapshot)
        .map_err(|_| failure("SESSION_JOB_PDF_OPEN_FAILED", "Snapshot açılamadı"))?;
    let revisions =
        revisions::scan_revisions(&mut file, file_length, MAX_REVISIONS).map_err(|error| {
            match error {
                RevisionScanError::TooManyRevisions => failure(
                    limits::SIGNATURE_RESOURCE_LIMIT_EXCEEDED,
                    "Belgedeki revizyon sayısı sınırı aşıyor",
                ),
                RevisionScanError::Io => {
                    failure("SESSION_JOB_PDF_OPEN_FAILED", "Snapshot okunamadı")
                }
            }
        })?;
    let pdfium = crate::pdf_engine::get_pdfium()
        .map_err(|message| failure("SESSION_JOB_PDF_ENGINE_UNAVAILABLE", &message))?;
    let bindings = pdfium.bindings();
    let pdfium_signatures = snapshot
        .to_str()
        .and_then(|path| crate::incremental_save::RawDocument::open(bindings, path, credential))
        .map(|document| discovery::read_pdfium_signatures(bindings, document.handle))
        .transpose()
        .map_err(too_many)?;
    let discovery = discovery::combine(
        pdfium_signatures,
        discovery::read_structure_at(snapshot, credential),
    )
    .map_err(too_many)?;

    let pdf_bytes = if file_length <= limits::MAX_STRUCTURAL_INPUT_BYTES {
        let mut bytes = Vec::new();
        File::open(snapshot)
            .ok()
            .and_then(|f| {
                f.take(limits::MAX_STRUCTURAL_INPUT_BYTES.saturating_add(1))
                    .read_to_end(&mut bytes)
                    .ok()
            })
            .filter(|_| (bytes.len() as u64) <= limits::MAX_STRUCTURAL_INPUT_BYTES)
            .map(|_| bytes)
    } else {
        None
    };

    Ok(build_report_with_options(
        &mut file,
        file_length,
        document_digest,
        session_id,
        content_generation,
        &revisions,
        discovery,
        pdf_bytes.as_deref(),
        options,
    ))
}

fn too_many(_: DiscoveryError) -> InspectionFailure {
    failure(
        limits::SIGNATURE_RESOURCE_LIMIT_EXCEEDED,
        "Belgedeki imza sayısı sınırı aşıyor",
    )
}

/// Builds the report from already gathered sources using default offline settings.
/// Separate from PDFium so arithmetic, CMS, trust, and classification are testable without the engine.
pub fn build_report(
    file: &mut File,
    file_length: u64,
    document_digest: String,
    session_id: &str,
    content_generation: u64,
    revisions: &Revisions,
    discovery: SignatureDiscovery,
) -> PdfSignatureVerificationReport {
    build_report_with_options(
        file,
        file_length,
        document_digest,
        session_id,
        content_generation,
        revisions,
        discovery,
        None,
        &InspectOptions::default(),
    )
}

struct VerifiedDocTsEntry {
    revision_index: Option<u32>,
    byte_range_valid: bool,
    timestamp_status: TimestampStatus,
    gen_time_unix: Option<i64>,
    gen_time_utc: Option<String>,
    tsa_subject: Option<String>,
    policy_oid: Option<String>,
    trust_status: TrustChainStatus,
    trust_detail: Option<signature_trust::TrustEvaluationDetail>,
    cryptographic_integrity: CryptographicIntegrityStatus,
    covers_dss: bool,
    findings: Vec<ValidationFinding>,
}

#[allow(clippy::too_many_arguments)]
pub fn build_report_with_options(
    file: &mut File,
    file_length: u64,
    document_digest: String,
    session_id: &str,
    content_generation: u64,
    revisions: &Revisions,
    discovery: SignatureDiscovery,
    pdf_bytes: Option<&[u8]>,
    options: &InspectOptions,
) -> PdfSignatureVerificationReport {
    let mut global_findings = discovery.findings.clone();
    let opened = discovery.pdfium_object_count.is_some()
        || discovery.structural_status != StructuralStatus::Unavailable;
    if !opened {
        global_findings.push(ValidationFinding::new(
            "SIGNATURE_DOCUMENT_UNREADABLE",
            FindingSeverity::Error,
            "Belge açılamadı (parola ya da bozuk dosya); imzalar doğrulanmadı",
        ));
    }
    if revisions.ignored_markers > 0 {
        global_findings.push(
            ValidationFinding::new(
                "REVISION_MARKER_IGNORED",
                FindingSeverity::Info,
                "Geçerli bir startxref'e bağlanmayan %%EOF işaretleri yok sayıldı",
            )
            .with_context(format!("count={}", revisions.ignored_markers)),
        );
    }
    if revisions.trailing_bytes() > 0 {
        global_findings.push(
            ValidationFinding::new(
                "TRAILING_BYTES_AFTER_LAST_REVISION",
                FindingSeverity::Warning,
                "Son revizyondan sonra dosyada fazladan bayt var",
            )
            .with_context(format!("bytes={}", revisions.trailing_bytes())),
        );
    }

    let now_unix = options.now_unix.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    });

    // Read /DSS once from snapshot bytes (bounded, offline).
    let dss_store: Option<DssStore> = match pdf_bytes {
        Some(bytes) => match signature_ltv::read_dss_from_bytes(bytes) {
            Ok(Some(store)) => Some(store),
            Ok(None) => None,
            Err(_) => {
                if discovery.dss_present {
                    global_findings.push(ValidationFinding::new(
                        "DSS_PARSE_FAILED",
                        FindingSeverity::Warning,
                        "Belgedeki /DSS (Document Security Store) sözlüğü ayrıştırılamadı",
                    ));
                }
                None
            }
        },
        None => None,
    };
    let dss_summary = dss_store.as_ref().map(DssStore::summary);

    // Pre-verify /DocTimeStamp entries via `verify_doc_timestamps_offline` (bounded, offline).
    let bulk_verified_doc_ts: Vec<VerifiedDocTimestamp> = pdf_bytes
        .and_then(|bytes| signature_ltv::verify_doc_timestamps_offline(bytes).ok())
        .unwrap_or_default();

    // First pass: ByteRange and revision of every signature.
    let checked: Vec<(ByteRangeCheck, &DiscoveredSignature)> = discovery
        .signatures
        .iter()
        .map(|signature| {
            (
                check_byte_range(file, file_length, revisions, signature),
                signature,
            )
        })
        .collect();
    let revision_owners: Vec<(u32, SignatureKind)> = checked
        .iter()
        .filter_map(|(check, signature)| {
            check
                .revision_index
                .map(|index| (index, kind_of(signature)))
        })
        .collect();

    // Second pass: evaluate all /DocTimeStamp entries so B-LTA validation knows which
    // revisions are covered by a verified + trusted /DocTimeStamp after signature & /DSS.
    let mut doc_ts_entries: Vec<VerifiedDocTsEntry> = Vec::new();
    for (check, signature) in &checked {
        if kind_of(signature) != SignatureKind::DocumentTimestamp {
            continue;
        }
        let cms_bytes: Vec<u8> = check
            .gap_contents
            .clone()
            .or_else(|| signature.contents.clone())
            .unwrap_or_default();
        let entry = evaluate_doc_timestamp(
            signature,
            check,
            &cms_bytes,
            pdf_bytes,
            &bulk_verified_doc_ts,
            dss_store.as_ref(),
            options,
        );
        doc_ts_entries.push(entry);
    }

    // Prepare custom anchor DER cache once for issuer lookup during revocation checking.
    let custom_anchor_ders: Vec<Vec<u8>> =
        signature_trust::validate_settings(&options.settings.trust)
            .map(|anchors| anchors.into_iter().map(|a| a.der).collect())
            .unwrap_or_default();
    let mut cached_platform_anchor_ders: Option<Vec<Vec<u8>>> = None;

    let mut budget = MAX_TOTAL_HASHED_BYTES;
    let mut signatures = Vec::with_capacity(checked.len());
    let mut doc_ts_cursor = 0usize;
    for (check, signature) in &checked {
        let doc_ts_entry = if kind_of(signature) == SignatureKind::DocumentTimestamp {
            let entry = doc_ts_entries.get(doc_ts_cursor);
            doc_ts_cursor += 1;
            entry
        } else {
            None
        };
        signatures.push(signature_report(
            file,
            revisions,
            &discovery,
            signature,
            check,
            &revision_owners,
            &mut budget,
            dss_store.as_ref(),
            &doc_ts_entries,
            doc_ts_entry,
            options,
            now_unix,
            &custom_anchor_ders,
            &mut cached_platform_anchor_ders,
        ));
    }
    signatures.sort_by(|left, right| {
        (
            left.revision_index.unwrap_or(u32::MAX),
            &left.byte_range,
            &left.field_name,
        )
            .cmp(&(
                right.revision_index.unwrap_or(u32::MAX),
                &right.byte_range,
                &right.field_name,
            ))
    });

    let mut doc_timestamps: Vec<DocTimestampReportItem> = doc_ts_entries
        .iter()
        .map(|entry| DocTimestampReportItem {
            revision_index: entry.revision_index,
            byte_range_valid: entry.byte_range_valid,
            timestamp_status: entry.timestamp_status,
            gen_time_unix: entry.gen_time_unix,
            tsa_subject: entry.tsa_subject.clone(),
            trust_status: entry.trust_status,
        })
        .collect();
    doc_timestamps.sort_by_key(|item| item.revision_index.unwrap_or(u32::MAX));

    let document_modification_status = if signatures.is_empty() {
        global_findings.push(ValidationFinding::new(
            "NO_SIGNATURES",
            FindingSeverity::Info,
            "Belgede imzalı imza alanı yok",
        ));
        DocumentModificationStatus::Indeterminate
    } else if signatures.iter().any(|signature| {
        signature.byte_range_status != ByteRangeStatus::Valid
            || signature.cryptographic_integrity != CryptographicIntegrityStatus::Valid
    }) {
        DocumentModificationStatus::Indeterminate
    } else {
        let last_revision = revisions
            .ends
            .len()
            .checked_sub(1)
            .and_then(|index| u32::try_from(index).ok());
        let latest_covers_end = signatures
            .iter()
            .filter_map(|signature| signature.revision_index)
            .max()
            == last_revision;
        if latest_covers_end && revisions.trailing_bytes() == 0 {
            DocumentModificationStatus::NoModifications
        } else {
            // Whether a later change is permitted is not defined (design §2.4): not guessed.
            DocumentModificationStatus::Indeterminate
        }
    };
    let certification_permission = signatures
        .iter()
        .filter_map(|signature| signature.docmdp.as_ref())
        .find(|docmdp| docmdp.certification_signature)
        .or_else(|| {
            signatures
                .iter()
                .filter_map(|signature| signature.docmdp.as_ref())
                .next()
        })
        .and_then(|docmdp| docmdp.permission);

    let inspection_status = if !opened {
        InspectionStatus::Indeterminate
    } else if discovery.structural_status == StructuralStatus::Complete
        && discovery.pdfium_object_count.is_some()
    {
        InspectionStatus::Complete
    } else {
        InspectionStatus::Partial
    };
    global_findings.truncate(limits::MAX_GLOBAL_FINDINGS);

    PdfSignatureVerificationReport {
        schema_version: SIGNATURE_REPORT_SCHEMA_VERSION,
        session_id: session_id.to_string(),
        content_generation,
        document_digest,
        file_length,
        inspection_status,
        total_signatures: discovery.signature_count(),
        discovery: DiscoverySummary {
            signed_signature_count: discovery.signature_count()
                - discovery.document_timestamp_count(),
            document_timestamp_count: discovery.document_timestamp_count(),
            empty_signature_field_count: discovery.empty_signature_fields,
            unreferenced_signature_dictionary_count: discovery.unreferenced_signature_dictionaries,
            pdfium_signature_object_count: discovery.pdfium_object_count,
            structural_status: discovery.structural_status,
        },
        revisions: RevisionSummary {
            revision_count: u32::try_from(revisions.ends.len()).unwrap_or(u32::MAX),
            revision_ends: revisions.ends.clone(),
            trailing_bytes: revisions.trailing_bytes(),
        },
        signatures,
        document_modification_status,
        certification_permission,
        global_findings,
        dss_summary,
        doc_timestamps,
    }
}

fn map_trust_overall(status: TrustOverallStatus) -> TrustChainStatus {
    match status {
        TrustOverallStatus::Trusted => TrustChainStatus::Trusted,
        TrustOverallStatus::Untrusted => TrustChainStatus::Untrusted,
        TrustOverallStatus::Indeterminate => TrustChainStatus::Indeterminate,
        TrustOverallStatus::NotChecked => TrustChainStatus::NotChecked,
    }
}

fn map_ltv_revocation(status: &LtvRevocationStatus) -> RevocationStatus {
    match status {
        LtvRevocationStatus::Good { .. } => RevocationStatus::Good,
        LtvRevocationStatus::Revoked { .. } => RevocationStatus::Revoked,
        LtvRevocationStatus::Unknown { .. } => RevocationStatus::Unknown,
        LtvRevocationStatus::NotChecked => RevocationStatus::NotChecked,
        LtvRevocationStatus::Indeterminate { .. } => RevocationStatus::Indeterminate,
    }
}

fn map_tsp_error_to_timestamp_status(err: &TspError) -> TimestampStatus {
    match err {
        TspError::DigestMismatch => TimestampStatus::DigestMismatch,
        TspError::TsaCertNotValidAtGenTime => TimestampStatus::Expired,
        TspError::SignatureInvalid
        | TspError::DisallowedAlgorithm
        | TspError::MissingTimeStampingEku => TimestampStatus::Invalid,
        _ => TimestampStatus::Indeterminate,
    }
}

fn map_tsp_error_to_integrity(err: &TspError) -> CryptographicIntegrityStatus {
    match err {
        TspError::DigestMismatch
        | TspError::SignatureInvalid
        | TspError::MissingTimeStampingEku
        | TspError::TsaCertNotValidAtGenTime => CryptographicIntegrityStatus::Invalid,
        TspError::DisallowedAlgorithm | TspError::UnsupportedAlgorithm => {
            CryptographicIntegrityStatus::UnsupportedAlgorithm
        }
        TspError::MalformedDer(_)
        | TspError::InvalidTstInfo(_)
        | TspError::MissingToken
        | TspError::CmsError(_) => CryptographicIntegrityStatus::Malformed,
        _ => CryptographicIntegrityStatus::Indeterminate,
    }
}

fn collect_unique_certs(
    exclude_der: &[u8],
    sources: &[&[Vec<u8>]],
    max_items: usize,
) -> Vec<Vec<u8>> {
    let mut seen: HashSet<&[u8]> = HashSet::new();
    seen.insert(exclude_der);
    let mut out = Vec::new();
    for source in sources {
        for cert in *source {
            if out.len() >= max_items {
                return out;
            }
            if seen.insert(cert.as_slice()) {
                out.push(cert.clone());
            }
        }
    }
    out
}

fn evaluate_tsa_token_trust(
    token: &VerifiedTimestampToken,
    dss_store: Option<&DssStore>,
    vri_certs: &[Vec<u8>],
    options: &InspectOptions,
) -> (
    TrustChainStatus,
    signature_trust::TrustEvaluationDetail,
    Option<String>,
) {
    let limits = TrustPolicyLimits::default();
    let dss_certs: &[Vec<u8>] = dss_store.map(|s| s.certs.as_slice()).unwrap_or(&[]);
    let tsa_intermediates = collect_unique_certs(
        &token.tsa_cert_der,
        &[&token.embedded_certs_der, vri_certs, dss_certs],
        limits.max_intermediates,
    );
    let eval_time = u64::try_from(token.gen_time_unix)
        .map(EvaluationTime::TrustedTimestamp)
        .unwrap_or(EvaluationTime::Now(0));
    let detail = signature_trust::evaluate_tsa_trust_with_settings(
        &token.tsa_cert_der,
        &tsa_intermediates,
        &options.settings.trust,
        eval_time,
        &limits,
    );
    let trust_status = map_trust_overall(detail.overall_status);
    let tsa_subject = token
        .tsa_common_name
        .clone()
        .or_else(|| detail.chain_subjects.first().cloned())
        .map(|s| limits::trim(&s, limits::MAX_NAME_COMPONENT_CHARS));
    (trust_status, detail, tsa_subject)
}

fn evaluate_doc_timestamp(
    signature: &DiscoveredSignature,
    check: &ByteRangeCheck,
    cms_bytes: &[u8],
    pdf_bytes: Option<&[u8]>,
    bulk_verified: &[VerifiedDocTimestamp],
    dss_store: Option<&DssStore>,
    options: &InspectOptions,
) -> VerifiedDocTsEntry {
    let byte_range_valid = check.violations.is_empty();
    let expected_arr: Option<[u64; 4]> = check
        .range
        .map(|r| [r.first.0, r.first.1, r.second.0, r.second.1]);
    let mut findings = Vec::new();

    let verified_res: Result<VerifiedTimestampToken, String> = if let Some(arr) = expected_arr {
        if let Some(found) = bulk_verified.iter().find(|item| item.byte_range == arr) {
            Ok(found.token.clone())
        } else if let Some(bytes) = pdf_bytes {
            match signature_ltv::verify_single_doc_timestamp_offline(
                bytes,
                &signature.byte_range,
                cms_bytes,
            ) {
                Ok((token, _, _)) => Ok(token),
                Err(err) => {
                    let ts_status = match &err {
                        signature_ltv::DocTimestampError::TimestampVerificationFailed(tsp) => {
                            map_tsp_error_to_timestamp_status(tsp)
                        }
                        signature_ltv::DocTimestampError::ByteRangeInvalid(_) => {
                            TimestampStatus::Invalid
                        }
                        _ => TimestampStatus::Indeterminate,
                    };
                    let integrity = match &err {
                        signature_ltv::DocTimestampError::TimestampVerificationFailed(tsp) => {
                            map_tsp_error_to_integrity(tsp)
                        }
                        signature_ltv::DocTimestampError::ByteRangeInvalid(_) => {
                            CryptographicIntegrityStatus::Invalid
                        }
                        _ => CryptographicIntegrityStatus::Indeterminate,
                    };
                    findings.push(
                        ValidationFinding::new(
                            "DOCUMENT_TIMESTAMP_INVALID",
                            FindingSeverity::Warning,
                            "Belge zaman damgası (RFC 3161) doğrulanamadı",
                        )
                        .with_context(err.to_string()),
                    );
                    return VerifiedDocTsEntry {
                        revision_index: check.revision_index,
                        byte_range_valid,
                        timestamp_status: ts_status,
                        gen_time_unix: None,
                        gen_time_utc: None,
                        tsa_subject: None,
                        policy_oid: None,
                        trust_status: TrustChainStatus::Indeterminate,
                        trust_detail: None,
                        cryptographic_integrity: integrity,
                        covers_dss: false,
                        findings,
                    };
                }
            }
        } else {
            Err("PDF bytes unavailable for offline /DocTimeStamp verification".into())
        }
    } else {
        Err("Invalid ByteRange on /DocTimeStamp".into())
    };

    match verified_res {
        Ok(token) => {
            let vri_key = signature_ltv::vri_key_for_signature_contents(cms_bytes);
            let vri_certs = dss_store
                .and_then(|s| s.vri.get(&vri_key))
                .map(|v| v.certs.as_slice())
                .unwrap_or(&[]);
            let (trust_status, trust_detail, tsa_subject) =
                evaluate_tsa_token_trust(&token, dss_store, vri_certs, options);
            let timestamp_status = if !byte_range_valid {
                TimestampStatus::Invalid
            } else if trust_status == TrustChainStatus::Trusted {
                TimestampStatus::Valid
            } else {
                TimestampStatus::UntrustedTsa
            };
            let cryptographic_integrity = if byte_range_valid {
                CryptographicIntegrityStatus::Valid
            } else {
                CryptographicIntegrityStatus::Invalid
            };
            let covers_dss = match (pdf_bytes, check.range) {
                (Some(bytes), Some(range)) if dss_store.is_some() => {
                    let covered_end = usize::try_from(range.covered_end()).unwrap_or(0);
                    bytes
                        .get(..covered_end)
                        .and_then(|slice| signature_ltv::read_dss_from_bytes(slice).ok())
                        .flatten()
                        .is_some()
                }
                _ => false,
            };
            VerifiedDocTsEntry {
                revision_index: check.revision_index,
                byte_range_valid,
                timestamp_status,
                gen_time_unix: Some(token.gen_time_unix),
                gen_time_utc: Some(token.gen_time_utc),
                tsa_subject,
                policy_oid: Some(limits::trim(
                    &token.policy_oid,
                    limits::MAX_NAME_COMPONENT_CHARS,
                )),
                trust_status,
                trust_detail: Some(trust_detail),
                cryptographic_integrity,
                covers_dss,
                findings,
            }
        }
        Err(reason) => {
            findings.push(
                ValidationFinding::new(
                    "DOCUMENT_TIMESTAMP_INVALID",
                    FindingSeverity::Warning,
                    "Belge zaman damgası (RFC 3161) doğrulanamadı",
                )
                .with_context(reason),
            );
            VerifiedDocTsEntry {
                revision_index: check.revision_index,
                byte_range_valid,
                timestamp_status: if byte_range_valid {
                    TimestampStatus::Indeterminate
                } else {
                    TimestampStatus::Invalid
                },
                gen_time_unix: None,
                gen_time_utc: None,
                tsa_subject: None,
                policy_oid: None,
                trust_status: TrustChainStatus::Indeterminate,
                trust_detail: None,
                cryptographic_integrity: if byte_range_valid {
                    CryptographicIntegrityStatus::Indeterminate
                } else {
                    CryptographicIntegrityStatus::Invalid
                },
                covers_dss: false,
                findings,
            }
        }
    }
}

fn find_issuer_certificate(
    leaf_der: &[u8],
    leaf_cert: &Certificate,
    candidate_groups: &[&[Vec<u8>]],
) -> Option<Certificate> {
    let leaf_subject = leaf_cert.tbs_certificate().subject();
    let leaf_issuer = leaf_cert.tbs_certificate().issuer();
    for group in candidate_groups {
        for cand_der in *group {
            if cand_der.as_slice() == leaf_der {
                continue;
            }
            let Ok(cand) = Certificate::from_der(cand_der) else {
                continue;
            };
            if cand.tbs_certificate().subject() != leaf_issuer {
                continue;
            }
            // Skip self-issued certificates with identical subject/key as leaf
            if leaf_subject == leaf_issuer
                && cand.tbs_certificate().serial_number()
                    == leaf_cert.tbs_certificate().serial_number()
            {
                continue;
            }
            if signature_ltv::crypto::verify_cert_issued_by(leaf_der, leaf_cert, &cand).is_ok() {
                return Some(cand);
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn evaluate_revocation_for_signer(
    leaf_der: &[u8],
    intermediates_der: &[Vec<u8>],
    custom_anchor_ders: &[Vec<u8>],
    cached_platform_anchor_ders: &mut Option<Vec<Vec<u8>>>,
    dss_store: Option<&DssStore>,
    vri_key: &str,
    validation_time_unix: i64,
    options: &InspectOptions,
) -> (RevocationStatus, Option<LtvRevocationStatus>) {
    let Ok(leaf_cert) = Certificate::from_der(leaf_der) else {
        return (
            RevocationStatus::NotChecked,
            Some(LtvRevocationStatus::NotChecked),
        );
    };

    let mut issuer_cert = find_issuer_certificate(
        leaf_der,
        &leaf_cert,
        &[intermediates_der, custom_anchor_ders],
    );
    if issuer_cert.is_none() && options.settings.trust.use_platform_trust_store {
        let platform_ders = cached_platform_anchor_ders.get_or_insert_with(|| {
            signature_trust::load_platform_trust_anchors()
                .anchors
                .into_iter()
                .map(|a| a.der)
                .collect()
        });
        issuer_cert = find_issuer_certificate(leaf_der, &leaf_cert, &[platform_ders.as_slice()]);
    }

    let Some(issuer_cert) = issuer_cert else {
        return (
            RevocationStatus::NotChecked,
            Some(LtvRevocationStatus::NotChecked),
        );
    };

    // Step 1: Strictly offline revocation check from /DSS (VRI entry first, then top-level /DSS).
    let mut indeterminate_detail: Option<LtvRevocationStatus> = None;
    if let Some(store) = dss_store {
        let vri_ocsps = store
            .vri
            .get(vri_key)
            .map(|entry| entry.ocsps.as_slice())
            .unwrap_or(&[]);
        let mut seen_ocsp = HashSet::new();
        for ocsp_der in vri_ocsps.iter().chain(store.ocsps.iter()) {
            if !seen_ocsp.insert(ocsp_der.as_slice()) {
                continue;
            }
            match signature_ltv::verify_ocsp_response(
                ocsp_der,
                &leaf_cert,
                &issuer_cert,
                validation_time_unix,
                None,
                RevocationSource::OcspEmbeddedDss,
            ) {
                Ok(detail @ LtvRevocationStatus::Revoked { .. }) => {
                    return (RevocationStatus::Revoked, Some(detail));
                }
                Ok(detail @ LtvRevocationStatus::Good { .. }) => {
                    return (RevocationStatus::Good, Some(detail));
                }
                Ok(detail @ LtvRevocationStatus::Indeterminate { .. })
                | Ok(detail @ LtvRevocationStatus::Unknown { .. }) => {
                    if indeterminate_detail.is_none() {
                        indeterminate_detail = Some(detail);
                    }
                }
                Ok(LtvRevocationStatus::NotChecked) | Err(_) => {}
            }
        }

        let vri_crls = store
            .vri
            .get(vri_key)
            .map(|entry| entry.crls.as_slice())
            .unwrap_or(&[]);
        let mut seen_crl = HashSet::new();
        for crl_der in vri_crls.iter().chain(store.crls.iter()) {
            if !seen_crl.insert(crl_der.as_slice()) {
                continue;
            }
            match signature_ltv::verify_crl_for_cert(
                crl_der,
                &leaf_cert,
                &issuer_cert,
                validation_time_unix,
                RevocationSource::CrlEmbeddedDss,
            ) {
                Ok(detail @ LtvRevocationStatus::Revoked { .. }) => {
                    return (RevocationStatus::Revoked, Some(detail));
                }
                Ok(detail @ LtvRevocationStatus::Good { .. }) => {
                    return (RevocationStatus::Good, Some(detail));
                }
                Ok(detail @ LtvRevocationStatus::Indeterminate { .. })
                | Ok(detail @ LtvRevocationStatus::Unknown { .. }) => {
                    if indeterminate_detail.is_none() {
                        indeterminate_detail = Some(detail);
                    }
                }
                Ok(LtvRevocationStatus::NotChecked) | Err(_) => {}
            }
        }
    }

    // Step 2: Optional online AIA OCSP / CDP CRL fallback ONLY when explicitly permitted.
    if !options.settings.ltv.offline_only && options.settings.ltv.allow_revocation_network {
        #[allow(unused_mut)]
        let mut policy = NetworkPolicy::from_settings(&options.settings.ltv);
        #[cfg(any(test, feature = "signing-test-support"))]
        {
            policy.allow_loopback_for_test = options.allow_loopback_for_test;
        }
        let outcome = signature_ltv::network::query_revocation_online_blocking(
            &leaf_cert,
            &issuer_cert,
            validation_time_unix,
            &policy,
        );
        let mapped = map_ltv_revocation(&outcome.status);
        return (mapped, Some(outcome.status));
    }

    if let Some(detail) = indeterminate_detail {
        let mapped = map_ltv_revocation(&detail);
        return (mapped, Some(detail));
    }

    (
        RevocationStatus::NotChecked,
        Some(LtvRevocationStatus::NotChecked),
    )
}

fn kind_of(signature: &DiscoveredSignature) -> SignatureKind {
    if signature.is_document_timestamp {
        SignatureKind::DocumentTimestamp
    } else {
        SignatureKind::Signature
    }
}

struct ByteRangeCheck {
    range: Option<CheckedByteRange>,
    violations: Vec<ByteRangeViolation>,
    /// The `/Contents` bytes read from the ByteRange gap.
    gap_contents: Option<Vec<u8>>,
    revision_index: Option<u32>,
}

fn check_byte_range(
    file: &mut File,
    file_length: u64,
    revisions: &Revisions,
    signature: &DiscoveredSignature,
) -> ByteRangeCheck {
    let mut check = ByteRangeCheck {
        range: None,
        violations: Vec::new(),
        gap_contents: None,
        revision_index: None,
    };
    if signature.has_duplicate_byte_range || signature.has_duplicate_contents {
        check.violations.push(ByteRangeViolation::DuplicateKey);
        return check;
    }
    let range = match byte_range::check_arithmetic(&signature.byte_range, file_length) {
        Ok(range) => range,
        Err(violation) => {
            check.violations.push(violation);
            return check;
        }
    };
    check.range = Some(range);
    match byte_range::read_contents_gap(file, &range, limits::MAX_CONTENTS_BYTES) {
        Ok(decoded) => {
            let consistent = match &signature.contents {
                Some(reported) => {
                    !reported.is_empty()
                        && decoded.starts_with(reported)
                        && decoded[reported.len()..].iter().all(|byte| *byte == 0)
                }
                None => false,
            };
            if consistent {
                check.gap_contents = Some(decoded);
            } else {
                check.violations.push(ByteRangeViolation::ContentsMismatch);
            }
        }
        Err(violation) => check.violations.push(violation),
    }
    match revisions.index_ending_at(range.covered_end()) {
        Some(index) => check.revision_index = u32::try_from(index).ok(),
        None => check.violations.push(ByteRangeViolation::NotAtRevisionEnd),
    }
    check
}

#[allow(clippy::too_many_arguments)]
fn signature_report(
    file: &mut File,
    revisions: &Revisions,
    discovery: &SignatureDiscovery,
    signature: &DiscoveredSignature,
    check: &ByteRangeCheck,
    revision_owners: &[(u32, SignatureKind)],
    budget: &mut u64,
    dss_store: Option<&DssStore>,
    all_doc_timestamps: &[VerifiedDocTsEntry],
    this_doc_ts: Option<&VerifiedDocTsEntry>,
    options: &InspectOptions,
    now_unix: u64,
    custom_anchor_ders: &[Vec<u8>],
    cached_platform_anchor_ders: &mut Option<Vec<Vec<u8>>>,
) -> PdfSignatureReport {
    let mut findings: Vec<ValidationFinding> = check
        .violations
        .iter()
        .map(|violation| {
            ValidationFinding::new(
                violation.code(),
                FindingSeverity::Error,
                violation.message(),
            )
        })
        .collect();
    let byte_range_status = if check.violations.is_empty() {
        ByteRangeStatus::Valid
    } else {
        ByteRangeStatus::Invalid
    };
    let kind = kind_of(signature);
    let cms_bytes: Vec<u8> = check
        .gap_contents
        .clone()
        .or_else(|| signature.contents.clone())
        .unwrap_or_default();

    let mut cms = if kind == SignatureKind::DocumentTimestamp {
        let mut outcome = not_verified_cms();
        if let Some(entry) = this_doc_ts {
            outcome.integrity = entry.cryptographic_integrity;
            outcome.findings.extend(entry.findings.clone());
        } else {
            outcome.findings.push(ValidationFinding::new(
                "DOCUMENT_TIMESTAMP_INVALID",
                FindingSeverity::Warning,
                "Belge zaman damgası (RFC 3161) doğrulanamadı",
            ));
        }
        outcome
    } else {
        match signature.sub_filter.as_deref() {
            Some("adbe.pkcs7.detached" | "ETSI.CAdES.detached") => {
                let range = check.range;
                let mut document_digest =
                    |algorithm: DigestAlgorithm| -> Result<Vec<u8>, DigestUnavailable> {
                        let range = range.ok_or(DigestUnavailable::ByteRangeUnusable)?;
                        digest::digest_ranges(file, &range.ranges(), algorithm, budget)
                            .map_err(DigestUnavailable::Digest)
                    };
                cms_verify::verify_cms(&cms_bytes, &mut document_digest)
            }
            Some("adbe.pkcs7.sha1") => {
                let mut outcome = not_verified_cms();
                outcome.integrity = CryptographicIntegrityStatus::UnsupportedAlgorithm;
                outcome.digest_algorithm = Some("SHA-1".into());
                outcome.algorithm_policy.digest_policy = SingleAlgorithmPolicy {
                    algorithm_identifier: "SHA-1".into(),
                    policy_status: AlgorithmPolicyStatus::Disallowed,
                    normative_references: Vec::new(),
                };
                outcome.findings.push(ValidationFinding::new(
                    "SIGNATURE_ALGORITHM_FORBIDDEN",
                    FindingSeverity::Warning,
                    "adbe.pkcs7.sha1 SHA-1 kullanır; doğrulanmadı",
                ));
                outcome
            }
            other => {
                let mut outcome = not_verified_cms();
                outcome.integrity = CryptographicIntegrityStatus::UnsupportedAlgorithm;
                outcome.findings.push(
                    ValidationFinding::new(
                        "SIGNATURE_SUBFILTER_UNSUPPORTED",
                        FindingSeverity::Warning,
                        "İmzanın SubFilter değeri desteklenmiyor",
                    )
                    .with_context(other.unwrap_or("(none)")),
                );
                outcome
            }
        }
    };
    if signature.sub_filter.as_deref() == Some("ETSI.CAdES.detached") {
        cms.algorithm_policy
            .format_specifications
            .push(FormatSpecificationReference::EtsiEn319142_1Pades);
    }
    if kind == SignatureKind::DocumentTimestamp {
        cms.algorithm_policy
            .format_specifications
            .push(FormatSpecificationReference::Rfc3161Tsp);
    }
    findings.append(&mut cms.findings);

    let later_revisions: Vec<LaterRevision> = match check.revision_index {
        Some(own) => (own + 1..u32::try_from(revisions.ends.len()).unwrap_or(u32::MAX))
            .map(|index| LaterRevision {
                revision_index: index,
                kind: match revision_owners.iter().find(|(owner, _)| *owner == index) {
                    Some((_, SignatureKind::DocumentTimestamp)) => {
                        LaterRevisionKind::DocumentTimestamp
                    }
                    Some((_, SignatureKind::Signature)) => LaterRevisionKind::Signed,
                    None => LaterRevisionKind::Unsigned,
                },
            })
            .collect(),
        None => Vec::new(),
    };
    if later_revisions
        .iter()
        .any(|revision| revision.kind == LaterRevisionKind::Unsigned)
    {
        findings.push(ValidationFinding::new(
            "UNSIGNED_LATER_REVISION",
            FindingSeverity::Warning,
            "İmzadan sonra imzasız bir revizyon eklenmiş; bu imzayı kriptografik olarak geçersiz kılmaz",
        ));
    }
    let document_modification = if byte_range_status != ByteRangeStatus::Valid {
        ModificationScope::ByteRangeInvalid
    } else if later_revisions.is_empty() && revisions.trailing_bytes() == 0 {
        ModificationScope::NoLaterRevision
    } else {
        ModificationScope::LaterRevisionUnclassified
    };

    let docmdp = docmdp_report(signature, &mut findings);
    if docmdp.as_ref().and_then(|docmdp| docmdp.permission)
        == Some(CertificationPermission::NoChangesPermitted)
        && document_modification == ModificationScope::LaterRevisionUnclassified
    {
        findings.push(ValidationFinding::new(
            "DOCMDP_P1_LATER_REVISION",
            FindingSeverity::Warning,
            "Sertifika imzası değişikliğe izin vermiyor (P=1) ama sonrasında revizyon var; izin durumu sınıflandırılmadı",
        ));
    }

    let pades_detected_level = if kind == SignatureKind::Signature
        && signature.sub_filter.as_deref() == Some("ETSI.CAdES.detached")
        && cms.pades_signed_attributes
    {
        if !cms.signature_timestamp_present {
            PadesLevel::PadesBB
        } else if !discovery.dss_present && dss_store.is_none() {
            PadesLevel::PadesBT
        } else if later_revisions
            .iter()
            .any(|revision| revision.kind == LaterRevisionKind::DocumentTimestamp)
        {
            PadesLevel::PadesBLTA
        } else {
            PadesLevel::PadesBLT
        }
    } else {
        PadesLevel::None
    };

    let vri_key = signature_ltv::vri_key_for_signature_contents(&cms_bytes);
    let vri_certs = dss_store
        .and_then(|s| s.vri.get(&vri_key))
        .map(|entry| entry.certs.as_slice())
        .unwrap_or(&[]);

    // G5: Signature timestamp or DocumentTimestamp verification
    let mut trusted_sig_ts_gen_time: Option<i64> = None;
    let signature_timestamp: Option<TimestampReport> = match kind {
        SignatureKind::DocumentTimestamp => {
            let entry = this_doc_ts;
            Some(TimestampReport {
                timestamp_type: TimestampType::DocumentTimestamp,
                timestamp_status: entry
                    .map(|e| e.timestamp_status)
                    .unwrap_or(TimestampStatus::Indeterminate),
                gen_time_unix: entry.and_then(|e| e.gen_time_unix),
                gen_time_utc: entry.and_then(|e| e.gen_time_utc.clone()),
                tsa_subject: entry.and_then(|e| e.tsa_subject.clone()),
                policy_oid: entry.and_then(|e| e.policy_oid.clone()),
                trust_status: entry.map(|e| e.trust_status),
            })
        }
        SignatureKind::Signature => {
            if !cms.signature_timestamp_present {
                None
            } else {
                let tokens = signature_ltv::extract_signature_timestamps_from_cms(&cms_bytes);
                let sig_val = cms.signature_value.as_deref();
                match (tokens, sig_val) {
                    (Ok(token_list), Some(sig_bytes)) if !token_list.is_empty() => {
                        let mut first_err: Option<TspError> = None;
                        let mut verified_tok: Option<VerifiedTimestampToken> = None;
                        for raw_token in &token_list {
                            match signature_ltv::verify_timestamp_token(raw_token, sig_bytes, None)
                            {
                                Ok(tok) => {
                                    verified_tok = Some(tok);
                                    break;
                                }
                                Err(err) => {
                                    if first_err.is_none() {
                                        first_err = Some(err);
                                    }
                                }
                            }
                        }
                        if let Some(token) = verified_tok {
                            let (tsa_trust, _tsa_detail, tsa_subject) =
                                evaluate_tsa_token_trust(&token, dss_store, vri_certs, options);
                            let ts_status = if tsa_trust == TrustChainStatus::Trusted {
                                trusted_sig_ts_gen_time = Some(token.gen_time_unix);
                                TimestampStatus::Valid
                            } else {
                                TimestampStatus::UntrustedTsa
                            };
                            Some(TimestampReport {
                                timestamp_type: TimestampType::SignatureTimestamp,
                                timestamp_status: ts_status,
                                gen_time_unix: Some(token.gen_time_unix),
                                gen_time_utc: Some(token.gen_time_utc),
                                tsa_subject,
                                policy_oid: Some(limits::trim(
                                    &token.policy_oid,
                                    limits::MAX_NAME_COMPONENT_CHARS,
                                )),
                                trust_status: Some(tsa_trust),
                            })
                        } else {
                            let err = first_err.unwrap_or(TspError::MissingToken);
                            findings.push(
                                ValidationFinding::new(
                                    "SIGNATURE_TIMESTAMP_INVALID",
                                    FindingSeverity::Warning,
                                    "İmza zaman damgası (RFC 3161) doğrulanamadı",
                                )
                                .with_context(err.to_string()),
                            );
                            Some(TimestampReport {
                                timestamp_type: TimestampType::SignatureTimestamp,
                                timestamp_status: map_tsp_error_to_timestamp_status(&err),
                                gen_time_unix: None,
                                gen_time_utc: None,
                                tsa_subject: None,
                                policy_oid: None,
                                trust_status: Some(TrustChainStatus::Indeterminate),
                            })
                        }
                    }
                    _ => {
                        findings.push(ValidationFinding::new(
                            "SIGNATURE_TIMESTAMP_INVALID",
                            FindingSeverity::Warning,
                            "İmza zaman damgası niteliği ayrıştırılamadı",
                        ));
                        Some(TimestampReport {
                            timestamp_type: TimestampType::SignatureTimestamp,
                            timestamp_status: TimestampStatus::Indeterminate,
                            gen_time_unix: None,
                            gen_time_utc: None,
                            tsa_subject: None,
                            policy_oid: None,
                            trust_status: Some(TrustChainStatus::Indeterminate),
                        })
                    }
                }
            }
        }
    };

    // G4: Certificate trust evaluation & G5: Offline-first revocation check
    let (trust_status, trust_detail, revocation_status, revocation_detail) = match kind {
        SignatureKind::DocumentTimestamp => {
            let t_status = this_doc_ts
                .map(|e| e.trust_status)
                .unwrap_or(TrustChainStatus::Indeterminate);
            let t_detail = this_doc_ts.and_then(|e| e.trust_detail.clone());
            (
                t_status,
                t_detail,
                RevocationStatus::NotChecked,
                Some(LtvRevocationStatus::NotChecked),
            )
        }
        SignatureKind::Signature => {
            if let Some(leaf_der) = cms.signer_cert_der.as_deref() {
                let limits = TrustPolicyLimits::default();
                let dss_certs: &[Vec<u8>] = dss_store.map(|s| s.certs.as_slice()).unwrap_or(&[]);
                let intermediates = collect_unique_certs(
                    leaf_der,
                    &[&cms.embedded_certs_der, vri_certs, dss_certs],
                    limits.max_intermediates,
                );
                let eval_time =
                    match trusted_sig_ts_gen_time.and_then(|secs| u64::try_from(secs).ok()) {
                        Some(ts_secs) => EvaluationTime::TrustedTimestamp(ts_secs),
                        None => EvaluationTime::Now(now_unix),
                    };
                let detail = signature_trust::evaluate_trust_with_settings(
                    leaf_der,
                    &intermediates,
                    &options.settings.trust,
                    eval_time,
                    &limits,
                );
                let t_status = map_trust_overall(detail.overall_status);
                let validation_time_unix = trusted_sig_ts_gen_time
                    .unwrap_or_else(|| i64::try_from(now_unix).unwrap_or(i64::MAX));
                let (rev_status, rev_detail) = evaluate_revocation_for_signer(
                    leaf_der,
                    &intermediates,
                    custom_anchor_ders,
                    cached_platform_anchor_ders,
                    dss_store,
                    &vri_key,
                    validation_time_unix,
                    options,
                );
                (t_status, Some(detail), rev_status, rev_detail)
            } else {
                (
                    TrustChainStatus::NotChecked,
                    None,
                    RevocationStatus::NotChecked,
                    Some(LtvRevocationStatus::NotChecked),
                )
            }
        }
    };

    // Strict PAdES validated level (NEVER overclaim!).
    let pades_validated_level = if kind == SignatureKind::Signature
        && pades_detected_level != PadesLevel::None
        && byte_range_status == ByteRangeStatus::Valid
        && cms.integrity == CryptographicIntegrityStatus::Valid
        && trust_status == TrustChainStatus::Trusted
    {
        let sig_ts_valid_and_trusted = signature_timestamp.as_ref().is_some_and(|ts| {
            ts.timestamp_type == TimestampType::SignatureTimestamp
                && ts.timestamp_status == TimestampStatus::Valid
                && ts.trust_status == Some(TrustChainStatus::Trusted)
        });
        if !sig_ts_valid_and_trusted {
            PadesLevel::PadesBB
        } else if dss_store.is_none() || revocation_status != RevocationStatus::Good {
            PadesLevel::PadesBT
        } else {
            let has_valid_trusted_doc_ts_after_sig_and_dss =
                check.revision_index.is_some_and(|sig_rev| {
                    all_doc_timestamps.iter().any(|dts| {
                        dts.byte_range_valid
                            && dts.timestamp_status == TimestampStatus::Valid
                            && dts.trust_status == TrustChainStatus::Trusted
                            && dts.covers_dss
                            && dts.revision_index.is_some_and(|ts_rev| ts_rev > sig_rev)
                    })
                });
            if has_valid_trusted_doc_ts_after_sig_and_dss {
                PadesLevel::PadesBLTA
            } else {
                PadesLevel::PadesBLT
            }
        }
    } else {
        PadesLevel::None
    };

    let contents_digest = crate::hex_lower(DigestAlgorithm::Sha256.hash(&cms_bytes));
    let signature_id = signature_identity(
        signature.field_name.as_deref(),
        check.revision_index,
        &signature.byte_range,
        &contents_digest,
    );
    findings.truncate(limits::MAX_FINDINGS_PER_SIGNATURE);
    PdfSignatureReport {
        signature_id,
        field_name: signature.field_name.clone(),
        kind,
        revision_index: check.revision_index,
        byte_range: signature.byte_range.iter().copied().take(8).collect(),
        byte_range_status,
        contents_digest,
        sub_filter: signature.sub_filter.clone(),
        cryptographic_integrity: cms.integrity,
        digest_algorithm: cms.digest_algorithm,
        signature_algorithm: cms.signature_algorithm,
        document_modification,
        later_revisions,
        signer_identity: cms.signer_identity,
        signer_certificate: cms.signer_certificate,
        claimed_signing_time: ClaimedSigningTime {
            pdf_m: signature.pdf_m.clone(),
            cms_signing_time: cms.cms_signing_time,
        },
        signature_timestamp,
        pades_detected_level,
        pades_validated_level,
        algorithm_policy: cms.algorithm_policy,
        revocation_status,
        trust_status,
        trust_detail,
        revocation_detail,
        docmdp,
        reason: signature.reason.clone(),
        findings,
    }
}

fn not_verified_cms() -> CmsOutcome {
    let mut outcome =
        cms_verify::verify_cms(&[], &mut |_| Err(DigestUnavailable::ByteRangeUnusable));
    outcome.integrity = CryptographicIntegrityStatus::Indeterminate;
    outcome.findings.clear();
    outcome
}

fn permission(value: i64) -> Option<CertificationPermission> {
    match value {
        1 => Some(CertificationPermission::NoChangesPermitted),
        2 => Some(CertificationPermission::FormFillAndSigningPermitted),
        3 => Some(CertificationPermission::FormFillSigningAndAnnotations),
        _ => None,
    }
}

fn docmdp_report(
    signature: &DiscoveredSignature,
    findings: &mut Vec<ValidationFinding>,
) -> Option<DocMdpReport> {
    let from_pdfium = signature
        .pdfium_docmdp
        .filter(|value| *value != 0)
        .and_then(|value| permission(i64::from(value)));
    let from_structure = signature.structural_docmdp_p.map(permission);
    if from_pdfium.is_none()
        && from_structure.is_none()
        && signature.field_mdp.is_none()
        && !signature.certification
    {
        return None;
    }
    let permission = match (from_pdfium, from_structure) {
        (Some(pdfium), Some(Some(structure))) if pdfium != structure => {
            findings.push(ValidationFinding::new(
                "DOCMDP_SOURCE_MISMATCH",
                FindingSeverity::Warning,
                "PDFium ve belge yapısı farklı DocMDP izni bildiriyor",
            ));
            None
        }
        (Some(pdfium), _) => Some(pdfium),
        (None, Some(structure)) => {
            if structure.is_none() {
                findings.push(ValidationFinding::new(
                    "DOCMDP_PERMISSION_UNKNOWN",
                    FindingSeverity::Warning,
                    "DocMDP /P değeri tanımlı değil",
                ));
            }
            structure
        }
        (None, None) => None,
    };
    Some(DocMdpReport {
        permission,
        certification_signature: signature.certification,
        field_mdp: signature.field_mdp.clone(),
    })
}

fn signature_identity(
    field_name: Option<&str>,
    revision_index: Option<u32>,
    byte_range: &[i64],
    contents_digest: &str,
) -> String {
    let mut input = Vec::new();
    input.extend_from_slice(field_name.unwrap_or("").as_bytes());
    input.push(0);
    input.extend_from_slice(&revision_index.map_or(-1i64, i64::from).to_be_bytes());
    for value in byte_range {
        input.extend_from_slice(&value.to_be_bytes());
    }
    input.extend_from_slice(contents_digest.as_bytes());
    let digest = DigestAlgorithm::Sha256.hash(&input);
    crate::hex_lower(&digest[..16])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signature_verification::discovery::{
        combine, DiscoveredSignature, PdfiumSignature, SignatureDiscovery, SignatureSource,
    };
    use crate::signature_verification::structure::Structure;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn write_gap_fixture(hex_contents: &str) -> (NamedTempFile, u64, Vec<i64>, Revisions) {
        let mut temp = NamedTempFile::new().unwrap();
        let prefix = b"%PDF-1.7\n1 0 obj\n<< /Type /Sig /SubFilter /adbe.pkcs7.detached /Contents <> >>\nendobj\n% decoy ";
        let gap = format!("<{hex_contents}>");
        let suffix = b"\nstartxref\n0\n%%EOF\n";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(prefix);
        let b = prefix.len() as i64;
        bytes.extend_from_slice(gap.as_bytes());
        let c = bytes.len() as i64;
        bytes.extend_from_slice(suffix);
        let d = suffix.len() as i64;
        temp.write_all(&bytes).unwrap();
        temp.flush().unwrap();
        let file_length = bytes.len() as u64;
        let revisions = Revisions {
            ends: vec![file_length],
            marker_ends: vec![file_length],
            ignored_markers: 0,
            file_length,
        };
        (temp, file_length, vec![0, b, c, d], revisions)
    }

    #[test]
    fn missing_reported_contents_with_non_empty_byte_range_gap_fails_closed() {
        let (temp, file_length, byte_range, revisions) = write_gap_fixture("30820102deadbeef");
        let discovery = combine(
            Some(vec![PdfiumSignature {
                byte_range: byte_range.clone(),
                contents: None,
                contents_length: 0,
                sub_filter: Some("adbe.pkcs7.detached".to_string()),
                ..PdfiumSignature::default()
            }]),
            Ok(Structure::default()),
        )
        .unwrap();
        assert!(discovery
            .findings
            .iter()
            .any(|finding| finding.code == "SIGNATURE_CONTENTS_MISSING"));

        let mut file = File::open(temp.path()).unwrap();
        let report = build_report(
            &mut file,
            file_length,
            "0".repeat(64),
            "session-h4",
            1,
            &revisions,
            discovery,
        );
        assert_eq!(report.signatures.len(), 1);
        let sig = &report.signatures[0];
        assert_eq!(sig.byte_range_status, ByteRangeStatus::Invalid);
        assert_eq!(
            sig.document_modification,
            ModificationScope::ByteRangeInvalid
        );
        assert_eq!(
            sig.cryptographic_integrity,
            CryptographicIntegrityStatus::Malformed
        );
        assert!(sig
            .findings
            .iter()
            .any(|finding| finding.code == "SIGNATURE_BYTE_RANGE_INVALID"));
        assert_eq!(
            report.document_modification_status,
            DocumentModificationStatus::Indeterminate
        );
    }

    #[test]
    fn empty_structural_contents_with_non_empty_byte_range_gap_fails_closed() {
        let (temp, file_length, byte_range, revisions) = write_gap_fixture("30820102deadbeef");
        let discovery = SignatureDiscovery {
            signatures: vec![DiscoveredSignature {
                source: SignatureSource::Structure,
                field_name: Some("Sig1".to_string()),
                byte_range,
                contents: Some(Vec::new()),
                sub_filter: Some("adbe.pkcs7.detached".to_string()),
                is_document_timestamp: false,
                pdf_m: None,
                reason: None,
                pdfium_docmdp: None,
                structural_docmdp_p: None,
                field_mdp: None,
                certification: false,
                has_duplicate_byte_range: false,
                has_duplicate_contents: false,
            }],
            pdfium_object_count: Some(0),
            empty_signature_fields: 0,
            unreferenced_signature_dictionaries: 0,
            structural_status: StructuralStatus::Complete,
            dss_present: false,
            findings: Vec::new(),
        };

        let mut file = File::open(temp.path()).unwrap();
        let report = build_report(
            &mut file,
            file_length,
            "0".repeat(64),
            "session-h4-empty",
            1,
            &revisions,
            discovery,
        );
        assert_eq!(report.signatures.len(), 1);
        let sig = &report.signatures[0];
        assert_eq!(sig.byte_range_status, ByteRangeStatus::Invalid);
        assert_eq!(
            sig.document_modification,
            ModificationScope::ByteRangeInvalid
        );
        assert_eq!(
            sig.cryptographic_integrity,
            CryptographicIntegrityStatus::Malformed
        );
        assert!(sig
            .findings
            .iter()
            .any(|finding| finding.code == "SIGNATURE_BYTE_RANGE_INVALID"));
    }

    #[test]
    fn invalid_cryptographic_integrity_never_reports_no_modifications() {
        let (temp, file_length, byte_range, revisions) = write_gap_fixture("30820102deadbeef");
        let reported_bytes = vec![0x30, 0x82, 0x01, 0x02, 0xde, 0xad, 0xbe, 0xef];
        let discovery = SignatureDiscovery {
            signatures: vec![DiscoveredSignature {
                source: SignatureSource::Structure,
                field_name: Some("SigTampered".to_string()),
                byte_range,
                contents: Some(reported_bytes),
                sub_filter: Some("adbe.pkcs7.detached".to_string()),
                is_document_timestamp: false,
                pdf_m: None,
                reason: None,
                pdfium_docmdp: None,
                structural_docmdp_p: None,
                field_mdp: None,
                certification: false,
                has_duplicate_byte_range: false,
                has_duplicate_contents: false,
            }],
            pdfium_object_count: Some(1),
            empty_signature_fields: 0,
            unreferenced_signature_dictionaries: 0,
            structural_status: StructuralStatus::Complete,
            dss_present: false,
            findings: Vec::new(),
        };

        let mut file = File::open(temp.path()).unwrap();
        let report = build_report(
            &mut file,
            file_length,
            "0".repeat(64),
            "session-m4",
            1,
            &revisions,
            discovery,
        );
        assert_eq!(report.signatures.len(), 1);
        let sig = &report.signatures[0];
        assert_eq!(sig.byte_range_status, ByteRangeStatus::Valid);
        assert_ne!(
            sig.cryptographic_integrity,
            CryptographicIntegrityStatus::Valid
        );
        assert_eq!(
            report.document_modification_status,
            DocumentModificationStatus::Indeterminate
        );
    }
}
