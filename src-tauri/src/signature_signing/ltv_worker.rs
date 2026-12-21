//! Ephemeral job-worker operations for PAdES LTV (`/DSS` + `/VRI`), `/DocTimeStamp`,
//! and existing-signature certificate extraction for `enable_session_pades_ltv`.
//!
//! All PDF structural parsing and append-only incremental serialization stays inside the
//! ephemeral job worker, never in the main process.

use super::prepare::Failure;
use super::*;
use crate::signature_ltv::dss::{DssStore, VriEntry, MAX_DSS_TOTAL_BYTES};
use crate::signature_ltv::{
    append_dss_incremental, finalize_doc_timestamp, prepare_doc_timestamp, DocTimestampError,
    LtvDigestAlgorithm, PreparedDocTimestamp,
};
use crate::signature_settings::SignatureSettings;
use crate::signature_verification::report::{InspectionStatus, RevocationStatus, SignatureKind};
use crate::signing_broker::range_hash::{is_job_file_name, open_job_file};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::Path;

fn failure(code: &str, message: &str) -> Failure {
    (code.to_string(), message.to_string())
}

fn protocol(message: &str) -> Failure {
    failure(SIGNATURE_PROTOCOL_ERROR, message)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StagedVriInput {
    pub certs_b64: Vec<String>,
    pub ocsps_b64: Vec<String>,
    pub crls_b64: Vec<String>,
    pub tu: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StagedDssInput {
    pub certs_b64: Vec<String>,
    pub ocsps_b64: Vec<String>,
    pub crls_b64: Vec<String>,
    pub vri: BTreeMap<String, StagedVriInput>,
}

impl StagedDssInput {
    pub fn into_dss_store(self) -> Result<DssStore, Failure> {
        let decode_vec = |items: Vec<String>| -> Result<Vec<Vec<u8>>, Failure> {
            items
                .into_iter()
                .map(|s| {
                    base64_decode(&s)
                        .ok_or_else(|| protocol("DSS girdi verisi base64 çözümlenemedi"))
                })
                .collect()
        };
        let certs = decode_vec(self.certs_b64)?;
        let ocsps = decode_vec(self.ocsps_b64)?;
        let crls = decode_vec(self.crls_b64)?;
        let mut vri = BTreeMap::new();
        for (key, entry) in self.vri {
            vri.insert(
                key,
                VriEntry {
                    certs: decode_vec(entry.certs_b64)?,
                    ocsps: decode_vec(entry.ocsps_b64)?,
                    crls: decode_vec(entry.crls_b64)?,
                    tu: entry.tu,
                },
            );
        }
        Ok(DssStore {
            certs,
            ocsps,
            crls,
            vri,
        })
    }
}

fn read_source_pdf(
    snapshot: &Path,
    job_dir: &Path,
    input_name: Option<&str>,
) -> Result<Vec<u8>, Failure> {
    let max_bytes = crate::signature_verification::limits::MAX_STRUCTURAL_INPUT_BYTES;
    let file = match input_name {
        Some(name) => {
            let (file, _) = open_job_file(job_dir, name, FINAL_PREFIX)
                .map_err(|err| failure(err.code, err.message))?;
            file
        }
        None => std::fs::File::open(snapshot)
            .map_err(|_| failure("SESSION_JOB_PDF_OPEN_FAILED", "Snapshot açılamadı"))?,
    };
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| failure("SESSION_JOB_PDF_OPEN_FAILED", "PDF okunamadı"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "Belge yapısal boyut sınırını aşıyor",
        ));
    }
    Ok(bytes)
}

fn write_job_output(job_dir: &Path, name: &str, prefix: &str, bytes: &[u8]) -> Result<(), Failure> {
    if !is_job_file_name(name, prefix) {
        return Err(protocol("İş çıktı dosya adı geçersiz"));
    }
    let path = job_dir.join(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| {
            failure(
                "SESSION_JOB_OUTPUT_WRITE_FAILED",
                "İş çıktı dosyası oluşturulamadı",
            )
        })?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|_| {
            failure(
                "SESSION_JOB_OUTPUT_WRITE_FAILED",
                "İş çıktı dosyası yazılamadı",
            )
        })
}

/// `JobCommand::AppendDss`: reads staged `StagedDssInput` from `job_dir`, appends an
/// incremental `/DSS` + `/VRI` revision onto `input_name` (or `snapshot`), and writes
/// `output_name`.
pub fn append_dss_in_worker(
    snapshot: &Path,
    job_dir: &Path,
    input_name: Option<&str>,
    dss_input_name: &str,
    output_name: &str,
) -> Result<DssAppendOutcome, Failure> {
    if !is_job_file_name(output_name, FINAL_PREFIX) {
        return Err(protocol("DSS çıktı dosya adı geçersiz"));
    }
    if !dss_input_name.starts_with(DSS_INPUT_PREFIX)
        || !dss_input_name.ends_with(".json")
        || dss_input_name.contains(['/', '\\'])
        || dss_input_name.contains("..")
    {
        return Err(protocol("DSS girdi dosya adı geçersiz"));
    }
    let dss_path = job_dir.join(dss_input_name);
    let dss_file =
        std::fs::File::open(&dss_path).map_err(|_| protocol("DSS girdi dosyası açılamadı"))?;
    let max_json = (MAX_DSS_TOTAL_BYTES as u64).saturating_mul(2);
    let mut raw_json = Vec::new();
    dss_file
        .take(max_json.saturating_add(1))
        .read_to_end(&mut raw_json)
        .map_err(|_| protocol("DSS girdi dosyası okunamadı"))?;
    if raw_json.len() as u64 > max_json {
        return Err(protocol("DSS girdi dosyası boyut sınırını aşıyor"));
    }
    let staged: StagedDssInput = serde_json::from_slice(&raw_json)
        .map_err(|_| protocol("DSS girdi dosyası ayrıştırılamadı"))?;
    let store = staged.into_dss_store()?;

    let dss_certs_added = store.certs.len();
    let dss_ocsps_added = store.ocsps.len();
    let dss_crls_added = store.crls.len();
    let vri_entries_added = store.vri.len();

    let pdf_bytes = read_source_pdf(snapshot, job_dir, input_name)?;
    let updated = append_dss_incremental(&pdf_bytes, &store).map_err(|err| match err {
        crate::signature_ltv::DssError::EncryptedInputUnsupported => failure(
            SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED,
            "Şifreli PDF belgelerine DSS eklenemez",
        ),
        crate::signature_ltv::DssError::InconsistentXref
        | crate::signature_ltv::DssError::PdfParseFailed(_)
        | crate::signature_ltv::DssError::IncrementalInvariantViolated(_) => failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "Belge yapısına artımlı DSS revizyonu eklenemedi",
        ),
        crate::signature_ltv::DssError::ResourceLimitExceeded(_) => failure(
            crate::signature_verification::limits::SIGNATURE_RESOURCE_LIMIT_EXCEEDED,
            "DSS kaynak sınırı aşıldı",
        ),
        crate::signature_ltv::DssError::InvalidVriKey(_) => protocol("Geçersiz VRI anahtarı"),
    })?;

    write_job_output(job_dir, output_name, FINAL_PREFIX, &updated)?;
    Ok(DssAppendOutcome {
        output_name: output_name.to_string(),
        dss_certs_added,
        dss_ocsps_added,
        dss_crls_added,
        vri_entries_added,
    })
}

/// `JobCommand::PrepareDocTimestamp`: appends an incremental `/DocTimeStamp` revision with
/// fixed-width `/ByteRange` and `/Contents` placeholder into `job_dir/staged_name`.
pub fn prepare_doc_timestamp_in_worker(
    snapshot: &Path,
    job_dir: &Path,
    input_name: Option<&str>,
    staged_name: &str,
    placeholder_bytes: u64,
) -> Result<PreparedDocTimestampOutcome, Failure> {
    if !is_job_file_name(staged_name, STAGED_PREFIX) {
        return Err(protocol("Belge zaman damgası hazırlık dosya adı geçersiz"));
    }
    let pdf_bytes = read_source_pdf(snapshot, job_dir, input_name)?;
    let prepared = prepare_doc_timestamp(&pdf_bytes, LtvDigestAlgorithm::Sha256, placeholder_bytes)
        .map_err(|err| match err {
            DocTimestampError::EncryptedInputUnsupported => failure(
                SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED,
                "Şifreli PDF belgelerine belge zaman damgası eklenemez",
            ),
            DocTimestampError::InvalidPlaceholderSize { .. } => {
                protocol("Belge zaman damgası yer tutucusu sınırların dışında")
            }
            _ => failure(
                SIGNATURE_INPUT_UNSUPPORTED,
                "Belge zaman damgası revizyonu hazırlanamadı",
            ),
        })?;

    write_job_output(job_dir, staged_name, STAGED_PREFIX, &prepared.staged_pdf)?;
    Ok(PreparedDocTimestampOutcome {
        staged_name: staged_name.to_string(),
        byte_range: prepared.byte_range,
        field_name: prepared.field_name,
        placeholder_bytes: prepared.placeholder_bytes,
        byte_range_digest_b64: base64_encode(&prepared.byte_range_digest),
    })
}

/// `JobCommand::FinalizeDocTimestamp`: verifies the RFC 3161 `TimeStampToken` against the
/// ByteRange digest and splices it into `/Contents` of `staged_name` → `output_name`.
#[allow(clippy::too_many_arguments)]
pub fn finalize_doc_timestamp_in_worker(
    job_dir: &Path,
    staged_name: &str,
    byte_range: [u64; 4],
    placeholder_bytes: u64,
    byte_range_digest_b64: &str,
    timestamp_token_der_b64: &str,
    expected_nonce: Option<u64>,
    output_name: &str,
) -> Result<FinalizedDocTimestampOutcome, Failure> {
    if !is_job_file_name(output_name, FINAL_PREFIX) {
        return Err(protocol("Belge zaman damgası çıktı adı geçersiz"));
    }
    let (mut file, _) = open_job_file(job_dir, staged_name, STAGED_PREFIX)
        .map_err(|err| failure(err.code, err.message))?;
    let mut staged_pdf = Vec::new();
    file.read_to_end(&mut staged_pdf).map_err(|_| {
        failure(
            "SESSION_JOB_OUTPUT_READ_FAILED",
            "Belge zaman damgası hazırlık dosyası okunamadı",
        )
    })?;
    let byte_range_digest = base64_decode(byte_range_digest_b64)
        .ok_or_else(|| protocol("ByteRange özeti base64 çözümlenemedi"))?;
    let token_der = base64_decode(timestamp_token_der_b64)
        .ok_or_else(|| protocol("Zaman damgası belirteci base64 çözümlenemedi"))?;

    let prepared = PreparedDocTimestamp {
        staged_pdf,
        byte_range,
        field_name: String::new(),
        placeholder_bytes,
        digest_algorithm: LtvDigestAlgorithm::Sha256,
        byte_range_digest,
    };

    match finalize_doc_timestamp(&prepared, &token_der, expected_nonce) {
        Ok((finalized_pdf, verified)) => {
            write_job_output(job_dir, output_name, FINAL_PREFIX, &finalized_pdf)?;
            Ok(FinalizedDocTimestampOutcome::Finalized {
                output_name: output_name.to_string(),
                output_len: u64::try_from(finalized_pdf.len()).unwrap_or(u64::MAX),
                token_len: u64::try_from(token_der.len()).unwrap_or(u64::MAX),
                gen_time_unix: verified.gen_time_unix,
                gen_time_utc: verified.gen_time_utc,
            })
        }
        Err(DocTimestampError::PlaceholderTooSmall { required_bytes, .. }) => {
            Ok(FinalizedDocTimestampOutcome::PlaceholderTooSmall { required_bytes })
        }
        Err(DocTimestampError::TimestampVerificationFailed(_)) => Err(failure(
            SIGNATURE_TSA_FAILED,
            "Belge zaman damgası belirteci kriptografik doğrulamadan geçmedi",
        )),
        Err(_) => Err(failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "Belge zaman damgası sonlandırılamadı",
        )),
    }
}

/// `JobCommand::ExtractLtvMaterial`: inspects the unencrypted snapshot offline and extracts
/// public certificate DERs + `/VRI` keys for every signature so `enable_session_pades_ltv`
/// can fetch revocation material without ever opening the PDF in the main process.
pub fn extract_ltv_material_in_worker(
    snapshot: &Path,
    credential: Option<&str>,
    session_id: &str,
    content_generation: u64,
    settings: &SignatureSettings,
) -> Result<ExtractedLtvMaterial, Failure> {
    if credential.is_some() {
        return Err(failure(
            SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED,
            "Şifreli ya da izin kısıtlı PDF'lere LTV eklenemez",
        ));
    }
    let pdfium = crate::pdf_engine::get_pdfium()
        .map_err(|message| failure("SESSION_JOB_PDF_ENGINE_UNAVAILABLE", &message))?;
    {
        let document =
            crate::pdf_engine::open_pdfium_doc(&pdfium, &snapshot.to_string_lossy(), None)
                .map_err(|_| {
                    failure(SIGNATURE_INPUT_UNSUPPORTED, "Belge PDF motoruyla açılamadı")
                })?;
        crate::document_io::ensure_unprotected(&document).map_err(|_| {
            failure(
                SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED,
                "Şifreli ya da izin kısıtlı PDF'lere LTV eklenemez",
            )
        })?;
    }
    drop(pdfium);

    let pdf_bytes = std::fs::read(snapshot)
        .map_err(|_| failure("SESSION_JOB_PDF_OPEN_FAILED", "Snapshot okunamadı"))?;
    if crate::incremental_save::find_xref_inconsistency(&pdf_bytes).is_some() {
        return Err(failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "Belgenin xref zinciri tutarsız; LTV eklenemez",
        ));
    }
    let doc = lopdf::Document::load_mem(&pdf_bytes)
        .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "Belge yapısı okunamadı"))?;
    if crate::lopdf_compat::was_encrypted(&doc) || doc.trailer.get(b"Encrypt").is_ok() {
        return Err(failure(
            SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED,
            "Şifreli PDF'lere LTV eklenemez",
        ));
    }

    let mut offline_settings = settings.clone();
    offline_settings.ltv.offline_only = true;
    offline_settings.ltv.allow_revocation_network = false;

    let baseline = crate::signature_verification::inspect::inspect_signatures_with_settings(
        snapshot,
        None,
        session_id,
        content_generation,
        &offline_settings,
    )?;
    if baseline.inspection_status != InspectionStatus::Complete {
        return Err(failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "Belgenin imza yapısı tam okunamadı; LTV ekleme güvenli değil",
        ));
    }

    let regular_signatures: Vec<_> = baseline
        .signatures
        .iter()
        .filter(|sig| sig.kind == SignatureKind::Signature)
        .collect();
    if regular_signatures.is_empty() {
        return Err(failure(
            SIGNATURE_NO_SIGNATURES_FOR_LTV,
            "LTV eklemek için belgede en az bir dijital imza bulunmalıdır",
        ));
    }

    let structure = crate::signature_verification::structure::read_structure(&pdf_bytes, None)
        .map_err(|_| {
            failure(
                SIGNATURE_INPUT_UNSUPPORTED,
                "Belge imza sözlükleri okunamadı",
            )
        })?;
    let mut entries = Vec::with_capacity(regular_signatures.len());

    for sig in regular_signatures {
        let matched = structure
            .signed
            .iter()
            .chain(structure.unreferenced.iter())
            .find(|s| {
                !s.is_document_timestamp
                    && s.byte_range.as_deref() == Some(sig.byte_range.as_slice())
            });
        let contents_bytes = matched.and_then(|s| s.contents.as_deref()).unwrap_or(&[]);
        let vri_key = crate::signature_ltv::vri_key_for_signature_contents(contents_bytes);
        let cms_outcome =
            crate::signature_verification::cms_verify::verify_cms(contents_bytes, &mut |_| {
                Err(crate::signature_verification::cms_verify::DigestUnavailable::ByteRangeUnusable)
            });

        let mut tsa_certs = Vec::new();
        if let (Ok(tokens), Some(sig_val)) = (
            crate::signature_ltv::extract_signature_timestamps_from_cms(contents_bytes),
            cms_outcome.signature_value.as_deref(),
        ) {
            for raw_token in &tokens {
                if let Ok(verified) =
                    crate::signature_ltv::verify_timestamp_token(raw_token, sig_val, None)
                {
                    tsa_certs.push(base64_encode(&verified.tsa_cert_der));
                    for c in &verified.embedded_certs_der {
                        tsa_certs.push(base64_encode(c));
                    }
                }
            }
        }

        entries.push(ExtractedLtvEntry {
            signature_id: sig.signature_id.clone(),
            vri_key,
            signer_cert_der_b64: cms_outcome.signer_cert_der.as_deref().map(base64_encode),
            embedded_certs_der_b64: cms_outcome
                .embedded_certs_der
                .iter()
                .map(|c| base64_encode(c))
                .collect(),
            tsa_certs_der_b64: tsa_certs,
            already_has_good_revocation: sig.revocation_status == RevocationStatus::Good,
        });
    }

    Ok(ExtractedLtvMaterial { baseline, entries })
}
