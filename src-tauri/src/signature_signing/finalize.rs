//! `JobCommand::FinalizeSignature` (job worker; design §5.1 step 4).
//!
//! Inputs are public: the broker's SignedAttributes DER, the signature value and the
//! certificates. The worker rebuilds nothing the broker signed: it decodes the attributes,
//! checks they re-encode to the same bytes and that their `message-digest` is the digest of
//! the staged ByteRange, assembles the detached CMS `SignedData` (RFC 5652, CAdES, design §8)
//! and writes it into the `/Contents` placeholder of a copy of the staged file. Only the gap
//! changes: every byte the ByteRange covers is copied unchanged.

use super::prepare::Failure;
use super::*;
use crate::signing_broker::attrs::{ID_DATA, ID_MESSAGE_DIGEST};
use crate::signing_broker::range_hash::open_job_file;
use crate::signing_broker::SignatureAlgorithm;
use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::{CmsVersion, ContentInfo};
use cms::signed_data::{
    CertificateSet, EncapsulatedContentInfo, SignedAttributes, SignedData, SignerIdentifier,
    SignerInfo, SignerInfos,
};
use const_oid::ObjectIdentifier;
use der::asn1::{Any, OctetString, SetOfVec};
use der::{Decode, Encode};
use spki::AlgorithmIdentifierOwned;
use std::io::{Read, Write as _};
use std::path::Path;
use x509_cert::Certificate;

const ID_SIGNED_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2");
const SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
const SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2");
const SHA256_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
const ECDSA_WITH_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
const ECDSA_WITH_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.3");

pub struct FinalizeRequest<'a> {
    pub job_dir: &'a Path,
    pub staged_name: &'a str,
    pub byte_range: [u64; 4],
    pub snapshot_len: u64,
    pub placeholder_bytes: u64,
    pub signed_attributes_der: &'a [u8],
    pub signature_value: &'a [u8],
    pub signer_certificate_der: &'a [u8],
    pub chain_der: &'a [Vec<u8>],
    pub algorithm: SignatureAlgorithm,
    pub output_name: &'a str,
    pub signature_timestamp_token_der: Option<&'a [u8]>,
    pub signature_timestamp_nonce: Option<u64>,
}

fn failure(code: &str, message: &str) -> Failure {
    (code.to_string(), message.to_string())
}

fn protocol(message: &str) -> Failure {
    failure(SIGNATURE_PROTOCOL_ERROR, message)
}

fn algorithm(oid: ObjectIdentifier, parameters: Option<Any>) -> AlgorithmIdentifierOwned {
    AlgorithmIdentifierOwned { oid, parameters }
}

fn identifiers(
    algorithm_choice: SignatureAlgorithm,
) -> (AlgorithmIdentifierOwned, AlgorithmIdentifierOwned) {
    match algorithm_choice {
        SignatureAlgorithm::RsaPkcs1v15Sha256 { .. } => (
            algorithm(SHA256, None),
            algorithm(SHA256_WITH_RSA, Some(Any::null())),
        ),
        SignatureAlgorithm::EcdsaP256Sha256 => {
            (algorithm(SHA256, None), algorithm(ECDSA_WITH_SHA256, None))
        }
        SignatureAlgorithm::EcdsaP384Sha384 => {
            (algorithm(SHA384, None), algorithm(ECDSA_WITH_SHA384, None))
        }
    }
}

/// Detached CMS `SignedData` in a `ContentInfo`.
pub fn build_cms(
    signed_attributes: SignedAttributes,
    signature_value: &[u8],
    signer_certificate_der: &[u8],
    chain_der: &[Vec<u8>],
    algorithm_choice: SignatureAlgorithm,
) -> Result<Vec<u8>, Failure> {
    let encode = |_| protocol("CMS kodlanamadı");
    let signer = Certificate::from_der(signer_certificate_der)
        .map_err(|_| protocol("İmzalayan sertifikası okunamadı"))?;
    let mut certificates = vec![CertificateChoices::Certificate(signer.clone())];
    for der in chain_der {
        let certificate =
            Certificate::from_der(der).map_err(|_| protocol("Zincir sertifikası okunamadı"))?;
        certificates.push(CertificateChoices::Certificate(certificate));
    }
    let (digest_algorithm, signature_algorithm) = identifiers(algorithm_choice);
    let tbs = signer.tbs_certificate();
    let signer_info = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: tbs.issuer().clone(),
            serial_number: tbs.serial_number().clone(),
        }),
        digest_alg: digest_algorithm.clone(),
        signed_attrs: Some(signed_attributes),
        signature_algorithm,
        signature: OctetString::new(signature_value.to_vec()).map_err(encode)?,
        unsigned_attrs: None,
    };
    let signed_data = SignedData {
        version: CmsVersion::V1,
        digest_algorithms: SetOfVec::try_from(vec![digest_algorithm]).map_err(encode)?,
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: ID_DATA,
            econtent: None,
        },
        certificates: Some(CertificateSet(
            SetOfVec::try_from(certificates).map_err(encode)?,
        )),
        crls: None,
        signer_infos: SignerInfos(SetOfVec::try_from(vec![signer_info]).map_err(encode)?),
    };
    ContentInfo {
        content_type: ID_SIGNED_DATA,
        content: Any::encode_from(&signed_data).map_err(encode)?,
    }
    .to_der()
    .map_err(encode)
}

pub fn finalize_signature(request: FinalizeRequest<'_>) -> Result<FinalizeOutcome, Failure> {
    if !crate::signing_broker::range_hash::is_job_file_name(request.output_name, FINAL_PREFIX) {
        return Err(protocol("İmzalı çıktı adı geçersiz"));
    }
    let (mut file, length) = open_job_file(request.job_dir, request.staged_name, STAGED_PREFIX)
        .map_err(|error| failure(error.code, error.message))?;
    // The prefix digest is the broker's check; the range rules are the same.
    let binding_free = crate::signing_broker::range_hash::StagedBinding {
        snapshot_len: request.snapshot_len,
        snapshot_sha256: [0; 32],
        placeholder_bytes: request.placeholder_bytes,
    };
    crate::signing_broker::range_hash::check_range(request.byte_range, length, &binding_free)
        .map_err(|error| failure(error.code, error.message))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|_| {
        failure(
            "SESSION_JOB_OUTPUT_READ_FAILED",
            "İmza hazırlık dosyası okunamadı",
        )
    })?;
    if u64::try_from(bytes.len()).ok() != Some(length) {
        return Err(protocol("İmza hazırlık dosyası okunurken değişti"));
    }
    let [_, b, c, _] = request
        .byte_range
        .map(|value| usize::try_from(value).unwrap_or(usize::MAX));

    // The attributes the broker signed: canonical DER, and a message-digest over these bytes.
    let attributes = SignedAttributes::from_der(request.signed_attributes_der)
        .map_err(|_| protocol("İmzalı nitelikler okunamadı"))?;
    if attributes.to_der().ok().as_deref() != Some(request.signed_attributes_der) {
        return Err(protocol("İmzalı nitelikler kanonik DER değil"));
    }
    let message_digest = attributes
        .iter()
        .find(|attribute| attribute.oid == ID_MESSAGE_DIGEST)
        .and_then(|attribute| attribute.values.iter().next())
        .and_then(|value| value.decode_as::<OctetString>().ok())
        .ok_or_else(|| protocol("message-digest niteliği yok"))?;
    let covered = [
        bytes
            .get(..b)
            .ok_or_else(|| protocol("ByteRange okunamadı"))?,
        bytes
            .get(c..)
            .ok_or_else(|| protocol("ByteRange okunamadı"))?,
    ];
    let digest = request.algorithm.digest();
    let actual = match digest {
        crate::signature_verification::digest::DigestAlgorithm::Sha256 => {
            use sha2::Digest as _;
            let mut hasher = sha2::Sha256::new();
            covered.iter().for_each(|part| hasher.update(part));
            hasher.finalize().to_vec()
        }
        crate::signature_verification::digest::DigestAlgorithm::Sha384 => {
            use sha2::Digest as _;
            let mut hasher = sha2::Sha384::new();
            covered.iter().for_each(|part| hasher.update(part));
            hasher.finalize().to_vec()
        }
        crate::signature_verification::digest::DigestAlgorithm::Sha512 => {
            return Err(protocol("Beklenmeyen özet algoritması"));
        }
    };
    if actual != message_digest.as_bytes() {
        return Err(failure(
            SIGNATURE_DIGEST_MISMATCH,
            "İmzalı nitelikler hazırlanan revizyonun özetini taşımıyor",
        ));
    }

    let mut cms = build_cms(
        attributes,
        request.signature_value,
        request.signer_certificate_der,
        request.chain_der,
        request.algorithm,
    )?;
    if let Some(ts_token_der) = request.signature_timestamp_token_der {
        let (cms_with_ts, _) = crate::signature_ltv::attach_signature_timestamp_to_cms(
            &cms,
            ts_token_der,
            request.signature_timestamp_nonce,
        )
        .map_err(|_| {
            failure(
                SIGNATURE_TSA_FAILED,
                "İmza zaman damgası CMS yapısına eklenemedi veya doğrulanamadı",
            )
        })?;
        cms = cms_with_ts;
    }
    let vri_key = crate::signature_ltv::vri_key_for_signature_contents(&cms);
    let cms_len = u64::try_from(cms.len()).unwrap_or(u64::MAX);
    if cms_len > request.placeholder_bytes {
        return Ok(FinalizeOutcome::PlaceholderTooSmall {
            required_bytes: cms_len,
        });
    }
    let digits = hex_upper(&cms);
    let gap = bytes
        .get_mut(b.saturating_add(1)..c.saturating_sub(1))
        .ok_or_else(|| protocol("/Contents yer tutucusu bulunamadı"))?;
    gap.fill(b'0');
    gap.get_mut(..digits.len())
        .ok_or_else(|| protocol("/Contents yer tutucusu küçük"))?
        .copy_from_slice(digits.as_bytes());

    let path = request.job_dir.join(request.output_name);
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| {
            failure(
                "SESSION_JOB_OUTPUT_WRITE_FAILED",
                "İmzalı çıktı oluşturulamadı",
            )
        })?;
    output
        .write_all(&bytes)
        .and_then(|_| output.sync_all())
        .map_err(|_| failure("SESSION_JOB_OUTPUT_WRITE_FAILED", "İmzalı çıktı yazılamadı"))?;
    Ok(FinalizeOutcome::Finalized {
        output_name: request.output_name.to_string(),
        output_len: length,
        cms_len,
        vri_key: Some(vri_key),
    })
}
