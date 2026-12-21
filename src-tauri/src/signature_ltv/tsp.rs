//! RFC 3161 Time-Stamp Protocol (TSP) request/response codec, verifier, and CMS
//! `id-aa-signatureTimeStampToken` attribute helpers.
//!
//! Security invariants:
//! - Nonce generated via OS CSPRNG (`uuid::Uuid::new_v4()` + SHA-256 whitening).
//! - Rejects weak hash/signature algorithms (MD5, SHA-1, RSA < 2048 bits).
//! - Requires TSA signer certificate to carry `id-kp-timeStamping` (`1.3.6.1.5.5.7.3.8`) EKU
//!   and to be valid at `TSTInfo.genTime`.
//! - Verifies CMS `SignedData` signature over `TSTInfo` (including canonical DER
//!   `SignedAttributes`, `content-type == id-ct-TSTInfo`, `message-digest`, and optional
//!   `signing-certificate-v2`).
//! - Refuses to attach an unverified or digest-mismatched timestamp token to a CMS `SignerInfo`.

use super::crypto::{
    cert_has_eku, cert_subject_common_name, cert_validity_contains, format_datetime_iso8601,
    generalized_time_to_unix_secs, prescan_der, raw_first_signer_signed_attrs,
    verify_prehash_signature, CryptoVerifyError, DerShapeError, LtvDigestAlgorithm,
    ID_KP_TIME_STAMPING, ID_SHA256, ID_SHA384, ID_SHA512,
};
use cms::cert::CertificateChoices;
use cms::content_info::ContentInfo;
use cms::signed_data::{SignedData, SignerIdentifier, SignerInfo, UnsignedAttributes};
use const_oid::ObjectIdentifier;
use der::asn1::{Any, GeneralizedTime, OctetString, SetOfVec, Uint};
use der::{Decode, Encode, Reader, SliceReader, Tag, TagMode, TagNumber, Tagged};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use spki::AlgorithmIdentifierOwned;
use x509_cert::attr::Attribute;
use x509_cert::Certificate;

pub const ID_SIGNED_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2");
pub const ID_CONTENT_TYPE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.3");
pub const ID_MESSAGE_DIGEST: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.4");
pub const ID_SIGNING_CERTIFICATE_V2: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.2.47");
pub const ID_CT_TST_INFO: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.1.4");
pub const ID_AA_SIGNATURE_TIMESTAMP_TOKEN: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.2.14");

pub const MAX_TSA_CMS_CERTIFICATES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TspError {
    #[error("malformed DER input: {0}")]
    MalformedDer(String),
    #[error("failed to encode RFC 3161 structure: {0}")]
    EncodeFailed(String),
    #[error("TSA rejected request with PKIStatus {status}")]
    RejectedByTsa {
        status: u32,
        status_string: Option<String>,
    },
    #[error("TSA response did not contain a timeStampToken")]
    MissingToken,
    #[error("invalid TSTInfo structure: {0}")]
    InvalidTstInfo(String),
    #[error("message imprint digest does not match expected data")]
    DigestMismatch,
    #[error("timestamp nonce does not match requested nonce")]
    NonceMismatch,
    #[error("TSA signer certificate not found or ambiguous in timeStampToken")]
    TsaCertNotFound,
    #[error("TSA signer certificate lacks required id-kp-timeStamping EKU")]
    MissingTimeStampingEku,
    #[error("TSA signer certificate is not valid at TSTInfo.genTime")]
    TsaCertNotValidAtGenTime,
    #[error("disallowed or weak cryptographic algorithm in timestamp token")]
    DisallowedAlgorithm,
    #[error("unsupported cryptographic algorithm in timestamp token")]
    UnsupportedAlgorithm,
    #[error("timestamp token cryptographic signature verification failed")]
    SignatureInvalid,
    #[error("TSTInfo contains unsupported critical extension (OID {0})")]
    UnsupportedCriticalExtension(String),
    #[error("timestamp token resource limit exceeded: {0}")]
    ResourceLimitExceeded(String),
    #[error("CMS signature structure error: {0}")]
    CmsError(String),
}

impl From<DerShapeError> for TspError {
    fn from(err: DerShapeError) -> Self {
        match err {
            DerShapeError::TooDeep | DerShapeError::TooManyElements => {
                TspError::ResourceLimitExceeded(err.to_string())
            }
            other => TspError::MalformedDer(other.to_string()),
        }
    }
}

impl From<CryptoVerifyError> for TspError {
    fn from(err: CryptoVerifyError) -> Self {
        match err {
            CryptoVerifyError::DisallowedAlgorithm | CryptoVerifyError::WeakKey => {
                TspError::DisallowedAlgorithm
            }
            CryptoVerifyError::UnsupportedAlgorithm
            | CryptoVerifyError::DigestAlgorithmMismatch => TspError::UnsupportedAlgorithm,
            CryptoVerifyError::SignatureInvalid => TspError::SignatureInvalid,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltTimestampRequest {
    pub der: Vec<u8>,
    pub digest_algorithm: LtvDigestAlgorithm,
    pub hashed_message: Vec<u8>,
    pub nonce: u64,
}

/// Full verification result for an RFC 3161 `TimeStampToken`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedTimestampToken {
    pub gen_time_unix: i64,
    pub gen_time_utc: String,
    pub policy_oid: String,
    pub serial_number_hex: String,
    pub digest_algorithm: LtvDigestAlgorithm,
    pub message_imprint_hex: String,
    pub nonce: Option<u64>,
    pub tsa_common_name: Option<String>,
    pub tsa_cert_serial_hex: String,
    pub tsa_cert_sha256_fingerprint: String,
    pub tsa_cert_der: Vec<u8>,
    pub embedded_certs_der: Vec<Vec<u8>>,
}

/// JSON-safe summary (carries no raw DER bytes) suitable for IPC / verification reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedTimestampSummary {
    pub gen_time_unix: i64,
    pub gen_time_utc: String,
    pub policy_oid: String,
    pub serial_number_hex: String,
    pub digest_algorithm: String,
    pub message_imprint_hex: String,
    pub nonce: Option<u64>,
    pub tsa_common_name: Option<String>,
    pub tsa_cert_serial_hex: String,
    pub tsa_cert_sha256_fingerprint: String,
}

impl VerifiedTimestampToken {
    pub fn summary(&self) -> VerifiedTimestampSummary {
        VerifiedTimestampSummary {
            gen_time_unix: self.gen_time_unix,
            gen_time_utc: self.gen_time_utc.clone(),
            policy_oid: self.policy_oid.clone(),
            serial_number_hex: self.serial_number_hex.clone(),
            digest_algorithm: self.digest_algorithm.name().to_string(),
            message_imprint_hex: self.message_imprint_hex.clone(),
            nonce: self.nonce,
            tsa_common_name: self.tsa_common_name.clone(),
            tsa_cert_serial_hex: self.tsa_cert_serial_hex.clone(),
            tsa_cert_sha256_fingerprint: self.tsa_cert_sha256_fingerprint.clone(),
        }
    }
}

/// Generates a non-zero random 64-bit nonce backed by the OS CSPRNG (`Uuid::new_v4` + SHA-256).
pub fn generate_nonce() -> u64 {
    let raw = uuid::Uuid::new_v4();
    let digest = sha2::Sha256::digest(raw.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    let val = u64::from_be_bytes(bytes);
    if val == 0 {
        1
    } else {
        val
    }
}

#[derive(Clone, Debug, Eq, PartialEq, der::Sequence)]
pub(crate) struct MessageImprint {
    pub(crate) hash_algorithm: AlgorithmIdentifierOwned,
    pub(crate) hashed_message: OctetString,
}

#[derive(Clone, Debug, Eq, PartialEq, der::Sequence)]
struct TimeStampReq {
    version: u8,
    message_imprint: MessageImprint,
    #[asn1(optional = "true")]
    req_policy: Option<ObjectIdentifier>,
    #[asn1(optional = "true")]
    nonce: Option<Uint>,
    cert_req: bool,
}

fn u64_to_der_uint(val: u64) -> Result<Uint, TspError> {
    let be = val.to_be_bytes();
    let first_nz = be.iter().position(|&b| b != 0).unwrap_or(be.len() - 1);
    Uint::new(&be[first_nz..]).map_err(|_| TspError::EncodeFailed("nonce INTEGER encoding".into()))
}

fn der_uint_to_u64(u: &Uint) -> Option<u64> {
    let bytes = u.as_bytes();
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut padded = [0u8; 8];
    padded[8 - bytes.len()..].copy_from_slice(bytes);
    Some(u64::from_be_bytes(padded))
}

/// Builds a DER-encoded RFC 3161 `TimeStampReq` hashing `message_bytes` with `digest_alg`,
/// a random 64-bit nonce, and `certReq = true`.
pub fn build_timestamp_request(
    message_bytes: &[u8],
    digest_alg: LtvDigestAlgorithm,
    req_policy: Option<ObjectIdentifier>,
) -> Result<BuiltTimestampRequest, TspError> {
    let hashed = digest_alg.hash(message_bytes);
    let nonce = generate_nonce();
    build_timestamp_request_from_digest(&hashed, digest_alg, nonce, req_policy)
}

/// Builds a DER-encoded RFC 3161 `TimeStampReq` from a precomputed digest and explicit nonce.
pub fn build_timestamp_request_from_digest(
    hashed_message: &[u8],
    digest_alg: LtvDigestAlgorithm,
    nonce: u64,
    req_policy: Option<ObjectIdentifier>,
) -> Result<BuiltTimestampRequest, TspError> {
    if hashed_message.len() != digest_alg.digest_len() {
        return Err(TspError::EncodeFailed(
            "hashed_message length does not match digest algorithm".into(),
        ));
    }
    let req = TimeStampReq {
        version: 1,
        message_imprint: MessageImprint {
            hash_algorithm: digest_alg.algorithm_identifier(),
            hashed_message: OctetString::new(hashed_message.to_vec())
                .map_err(|_| TspError::EncodeFailed("hashedMessage OCTET STRING".into()))?,
        },
        req_policy,
        nonce: Some(u64_to_der_uint(nonce)?),
        cert_req: true,
    };
    let der = req
        .to_der()
        .map_err(|_| TspError::EncodeFailed("TimeStampReq DER".into()))?;
    Ok(BuiltTimestampRequest {
        der,
        digest_algorithm: digest_alg,
        hashed_message: hashed_message.to_vec(),
        nonce,
    })
}

/// Parses a DER-encoded RFC 3161 `TimeStampResp`, accepting ONLY `PKIStatus` `granted` (0)
/// or `grantedWithMods` (1), and returns the embedded `timeStampToken` `ContentInfo` DER bytes.
pub fn parse_timestamp_response(resp_der: &[u8]) -> Result<Vec<u8>, TspError> {
    let outer_len = prescan_der(resp_der, false)?;
    let der = &resp_der[..outer_len];
    let mut reader = SliceReader::new(der)
        .map_err(|_| TspError::MalformedDer("failed to open TimeStampResp reader".into()))?;
    reader
        .sequence(|seq| {
            // PKIStatusInfo ::= SEQUENCE { status INTEGER, statusString OPTIONAL, failInfo OPTIONAL }
            let (status, status_string) = seq.sequence(|info| -> der::Result<_> {
                let status_u: Uint = info.decode()?;
                let status = der_uint_to_u64(&status_u)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(u32::MAX);
                let mut status_string: Option<String> = None;
                while !info.is_finished() {
                    let next: Any = info.decode()?;
                    if next.tag() == Tag::Sequence && status_string.is_none() {
                        if let Ok(strings) =
                            Vec::<Any>::from_der(&next.to_der().unwrap_or_default())
                        {
                            let joined: Vec<String> = strings
                                .iter()
                                .filter_map(|s| String::from_utf8(s.value().to_vec()).ok())
                                .collect();
                            if !joined.is_empty() {
                                status_string = Some(joined.join("; "));
                            }
                        }
                    }
                }
                Ok((status, status_string))
            })?;

            let token_any: Option<Any> = if seq.is_finished() {
                None
            } else {
                Some(seq.decode()?)
            };

            Ok((status, status_string, token_any))
        })
        .map_err(|_: der::Error| TspError::MalformedDer("invalid TimeStampResp ASN.1".into()))
        .and_then(|(status, status_string, token_any)| {
            if status != 0 && status != 1 {
                return Err(TspError::RejectedByTsa {
                    status,
                    status_string,
                });
            }
            let token = token_any.ok_or(TspError::MissingToken)?;
            token
                .to_der()
                .map_err(|_| TspError::MalformedDer("failed to serialize timeStampToken".into()))
        })
}

struct ParsedTstInfo {
    policy: ObjectIdentifier,
    message_imprint: MessageImprint,
    serial_number: Vec<u8>,
    gen_time: GeneralizedTime,
    nonce: Option<u64>,
    unsupported_critical_ext: Option<ObjectIdentifier>,
}

fn parse_tst_info(tst_der: &[u8]) -> Result<ParsedTstInfo, TspError> {
    let outer_len = prescan_der(tst_der, false)?;
    let der = &tst_der[..outer_len];
    let mut reader = SliceReader::new(der)
        .map_err(|_| TspError::InvalidTstInfo("failed to open TSTInfo reader".into()))?;
    reader
        .sequence(|seq| {
            let version: u8 = seq.decode()?;
            if version != 1 {
                return Err(der::Error::from(der::ErrorKind::Value {
                    tag: Tag::Integer,
                }));
            }
            let policy: ObjectIdentifier = seq.decode()?;
            let message_imprint: MessageImprint = seq.decode()?;
            let serial_uint: Uint = seq.decode()?;
            let gen_time: GeneralizedTime = seq.decode()?;

            let mut nonce: Option<u64> = None;
            let mut unsupported_critical_ext: Option<ObjectIdentifier> = None;
            while !seq.is_finished() {
                let tag = Tag::peek(seq)?;
                match tag {
                    // accuracy SEQUENCE (optional)
                    Tag::Sequence => {
                        let _: Any = seq.decode()?;
                    }
                    // ordering BOOLEAN DEFAULT FALSE (optional)
                    Tag::Boolean => {
                        let _: bool = seq.decode()?;
                    }
                    // nonce INTEGER (optional)
                    Tag::Integer => {
                        let n: Uint = seq.decode()?;
                        nonce = der_uint_to_u64(&n);
                        if nonce.is_none() {
                            return Err(der::Error::from(der::ErrorKind::Value {
                                tag: Tag::Integer,
                            }));
                        }
                    }
                    // tsa [0] EXPLICIT GeneralName (optional)
                    Tag::ContextSpecific {
                        constructed: true,
                        number: TagNumber(0),
                    } => {
                        let _: Any = seq.decode()?;
                    }
                    // extensions [1] IMPLICIT Extensions (optional; fail closed on critical)
                    Tag::ContextSpecific {
                        constructed: true,
                        number: TagNumber(1),
                    } => {
                        let ext_wrap: Any = seq.decode()?;
                        let mut exts_r = SliceReader::new(ext_wrap.value())?;
                        while !exts_r.is_finished() {
                            let (oid, critical) = exts_r.sequence(|ext| -> der::Result<_> {
                                let oid: ObjectIdentifier = ext.decode()?;
                                let critical = if Tag::peek(ext)? == Tag::Boolean {
                                    ext.decode()?
                                } else {
                                    false
                                };
                                let _val: OctetString = ext.decode()?;
                                Ok((oid, critical))
                            })?;
                            if critical && unsupported_critical_ext.is_none() {
                                unsupported_critical_ext = Some(oid);
                            }
                        }
                    }
                    _ => {
                        return Err(der::Error::from(der::ErrorKind::TagUnexpected {
                            expected: None,
                            actual: tag,
                        }));
                    }
                }
            }

            Ok(ParsedTstInfo {
                policy,
                message_imprint,
                serial_number: serial_uint.as_bytes().to_vec(),
                gen_time,
                nonce,
                unsupported_critical_ext,
            })
        })
        .map_err(|_| TspError::InvalidTstInfo("invalid TSTInfo ASN.1 or version != 1".into()))
}

/// Verifies an RFC 3161 `TimeStampToken` against raw `expected_message_bytes` (e.g.,
/// `SignerInfo.signature` for PAdES B-T).
pub fn verify_timestamp_token(
    token_der: &[u8],
    expected_message_bytes: &[u8],
    expected_nonce: Option<u64>,
) -> Result<VerifiedTimestampToken, TspError> {
    verify_timestamp_token_inner(
        token_der,
        ExpectedImprint::RawMessage(expected_message_bytes),
        expected_nonce,
    )
}

/// Verifies an RFC 3161 `TimeStampToken` against a precomputed digest (e.g., streamed
/// ByteRange digest for `/DocTimeStamp`).
pub fn verify_timestamp_token_against_digest(
    token_der: &[u8],
    expected_digest: &[u8],
    expected_digest_alg: LtvDigestAlgorithm,
    expected_nonce: Option<u64>,
) -> Result<VerifiedTimestampToken, TspError> {
    verify_timestamp_token_inner(
        token_der,
        ExpectedImprint::Digest {
            algorithm: expected_digest_alg,
            digest: expected_digest,
        },
        expected_nonce,
    )
}

enum ExpectedImprint<'a> {
    RawMessage(&'a [u8]),
    Digest {
        algorithm: LtvDigestAlgorithm,
        digest: &'a [u8],
    },
}

fn verify_timestamp_token_inner(
    token_der: &[u8],
    expected: ExpectedImprint<'_>,
    expected_nonce: Option<u64>,
) -> Result<VerifiedTimestampToken, TspError> {
    let outer_len = prescan_der(token_der, true)?;
    let der = &token_der[..outer_len];

    let content_info = ContentInfo::from_der(der)
        .map_err(|_| TspError::MalformedDer("invalid CMS ContentInfo".into()))?;
    if content_info.content_type != ID_SIGNED_DATA {
        return Err(TspError::MalformedDer(
            "timeStampToken ContentInfo is not SignedData".into(),
        ));
    }
    let sd_der = content_info
        .content
        .to_der()
        .map_err(|_| TspError::MalformedDer("cannot extract SignedData bytes".into()))?;
    let signed_data = SignedData::from_der(&sd_der)
        .map_err(|_| TspError::MalformedDer("invalid CMS SignedData".into()))?;

    if signed_data.encap_content_info.econtent_type != ID_CT_TST_INFO {
        return Err(TspError::InvalidTstInfo(
            "SignedData eContentType is not id-ct-TSTInfo".into(),
        ));
    }
    let econtent_any = signed_data
        .encap_content_info
        .econtent
        .as_ref()
        .ok_or_else(|| TspError::InvalidTstInfo("SignedData eContent is missing".into()))?;
    let tst_info_octet = econtent_any
        .decode_as::<OctetString>()
        .map_err(|_| TspError::InvalidTstInfo("eContent is not an OCTET STRING".into()))?;
    let tst_info_der = tst_info_octet.as_bytes();

    let tst_info = parse_tst_info(tst_info_der)?;
    if let Some(critical_oid) = tst_info.unsupported_critical_ext {
        return Err(TspError::UnsupportedCriticalExtension(
            critical_oid.to_string(),
        ));
    }

    let imprint_alg = LtvDigestAlgorithm::from_oid(&tst_info.message_imprint.hash_algorithm.oid)?;
    let actual_imprint = tst_info.message_imprint.hashed_message.as_bytes();
    match expected {
        ExpectedImprint::RawMessage(msg) => {
            let computed = imprint_alg.hash(msg);
            if computed.as_slice() != actual_imprint {
                return Err(TspError::DigestMismatch);
            }
        }
        ExpectedImprint::Digest { algorithm, digest } => {
            if algorithm != imprint_alg || digest != actual_imprint {
                return Err(TspError::DigestMismatch);
            }
        }
    }

    if let Some(req_nonce) = expected_nonce {
        if tst_info.nonce != Some(req_nonce) {
            return Err(TspError::NonceMismatch);
        }
    }

    // Collect embedded X.509 certificates.
    let certificates: Vec<&Certificate> = signed_data
        .certificates
        .as_ref()
        .map(|set| {
            set.0
                .iter()
                .filter_map(|choice| match choice {
                    CertificateChoices::Certificate(cert) => Some(cert),
                    CertificateChoices::Other(_) => None,
                })
                .collect()
        })
        .unwrap_or_default();
    if certificates.len() > MAX_TSA_CMS_CERTIFICATES {
        return Err(TspError::ResourceLimitExceeded(
            "too many certificates in timeStampToken".into(),
        ));
    }

    let signer_infos: Vec<&SignerInfo> = signed_data.signer_infos.0.iter().collect();
    let [signer] = signer_infos.as_slice() else {
        return Err(TspError::MalformedDer(
            "timeStampToken must contain exactly one SignerInfo".into(),
        ));
    };

    let tsa_cert = match match_signer_certificate(&signer.sid, &certificates).as_slice() {
        [single] => *single,
        _ => return Err(TspError::TsaCertNotFound),
    };

    // RFC 3161 §2.3: TSA certificate MUST contain extendedKeyUsage id-kp-timeStamping.
    if !cert_has_eku(tsa_cert, ID_KP_TIME_STAMPING) {
        return Err(TspError::MissingTimeStampingEku);
    }

    let gen_time_unix = generalized_time_to_unix_secs(&tst_info.gen_time);
    if !cert_validity_contains(tsa_cert, gen_time_unix) {
        return Err(TspError::TsaCertNotValidAtGenTime);
    }

    let signer_digest_alg = LtvDigestAlgorithm::from_oid(&signer.digest_alg.oid)?;
    let tst_digest = signer_digest_alg.hash(tst_info_der);

    // RFC 5652 §5.3 & RFC 3161 §2.4.2: because eContentType is id-ct-TSTInfo (not id-data),
    // signedAttrs binding content-type and message-digest MUST be present.
    let Some(attrs) = &signer.signed_attrs else {
        return Err(TspError::InvalidTstInfo(
            "timeStampToken SignerInfo must include signedAttrs (RFC 5652 §5.3)".into(),
        ));
    };
    let raw_attrs = raw_first_signer_signed_attrs(der).ok_or_else(|| {
        TspError::MalformedDer("cannot locate raw signedAttrs in timeStampToken".into())
    })?;
    let mut set_der = raw_attrs.to_vec();
    if let Some(first) = set_der.first_mut() {
        *first = 0x31;
    }
    let canonical = attrs
        .to_der()
        .map_err(|_| TspError::MalformedDer("failed to re-encode signedAttrs".into()))?;
    if canonical != set_der {
        return Err(TspError::MalformedDer(
            "timeStampToken signedAttrs are not canonical DER".into(),
        ));
    }

    let mut content_type_ok = false;
    let mut msg_digest_ok = false;
    let mut seen_oids: Vec<ObjectIdentifier> = Vec::new();
    for attr in attrs.iter() {
        if seen_oids.contains(&attr.oid) {
            return Err(TspError::MalformedDer(
                "duplicate signed attribute OID in timeStampToken".into(),
            ));
        }
        seen_oids.push(attr.oid);
        let values: Vec<&Any> = attr.values.iter().collect();
        let [val] = values.as_slice() else {
            return Err(TspError::MalformedDer(
                "signed attribute must have exactly one value".into(),
            ));
        };
        if attr.oid == ID_CONTENT_TYPE {
            content_type_ok = val
                .decode_as::<ObjectIdentifier>()
                .is_ok_and(|oid| oid == ID_CT_TST_INFO);
        } else if attr.oid == ID_MESSAGE_DIGEST {
            let md = val
                .decode_as::<OctetString>()
                .map_err(|_| TspError::MalformedDer("invalid message-digest attribute".into()))?;
            msg_digest_ok = md.as_bytes() == tst_digest.as_slice();
        } else if attr.oid == ID_SIGNING_CERTIFICATE_V2 {
            check_tsa_signing_cert_v2(val, tsa_cert)?;
        }
    }
    if !content_type_ok {
        return Err(TspError::InvalidTstInfo(
            "signedAttrs content-type is missing or not id-ct-TSTInfo".into(),
        ));
    }
    if !msg_digest_ok {
        return Err(TspError::SignatureInvalid);
    }
    let signed_digest = signer_digest_alg.hash(&set_der);

    verify_prehash_signature(
        tsa_cert,
        &signer.signature_algorithm,
        signer_digest_alg,
        &signed_digest,
        signer.signature.as_bytes(),
    )?;

    let tsa_cert_der = tsa_cert
        .to_der()
        .map_err(|_| TspError::MalformedDer("failed to encode TSA certificate".into()))?;
    let embedded_certs_der = certificates
        .iter()
        .filter_map(|c| c.to_der().ok())
        .collect();

    Ok(VerifiedTimestampToken {
        gen_time_unix,
        gen_time_utc: format_datetime_iso8601(&tst_info.gen_time.to_date_time()),
        policy_oid: tst_info.policy.to_string(),
        serial_number_hex: crate::hex_lower(&tst_info.serial_number),
        digest_algorithm: imprint_alg,
        message_imprint_hex: crate::hex_lower(actual_imprint),
        nonce: tst_info.nonce,
        tsa_common_name: cert_subject_common_name(tsa_cert),
        tsa_cert_serial_hex: crate::hex_lower(
            tsa_cert.tbs_certificate().serial_number().as_bytes(),
        ),
        tsa_cert_sha256_fingerprint: crate::hex_lower(sha2::Sha256::digest(&tsa_cert_der)),
        tsa_cert_der,
        embedded_certs_der,
    })
}

#[derive(Clone, Debug, Eq, PartialEq, der::Sequence)]
struct SigningCertificateV2 {
    certs: Vec<EssCertIdV2>,
    #[asn1(optional = "true")]
    policies: Option<Any>,
}

#[derive(Clone, Debug, Eq, PartialEq, der::Sequence)]
struct EssCertIdV2 {
    #[asn1(optional = "true")]
    hash_algorithm: Option<AlgorithmIdentifierOwned>,
    cert_hash: OctetString,
    #[asn1(optional = "true")]
    issuer_serial: Option<Any>,
}

fn check_tsa_signing_cert_v2(val: &Any, tsa_cert: &Certificate) -> Result<(), TspError> {
    let raw = val
        .to_der()
        .map_err(|_| TspError::MalformedDer("invalid signing-certificate-v2".into()))?;
    let sc = SigningCertificateV2::from_der(&raw)
        .map_err(|_| TspError::MalformedDer("invalid signing-certificate-v2 ASN.1".into()))?;
    let first = sc
        .certs
        .first()
        .ok_or_else(|| TspError::MalformedDer("empty signing-certificate-v2".into()))?;
    let alg = match first.hash_algorithm.as_ref().map(|a| a.oid) {
        None => LtvDigestAlgorithm::Sha256,
        Some(oid) if oid == ID_SHA256 => LtvDigestAlgorithm::Sha256,
        Some(oid) if oid == ID_SHA384 => LtvDigestAlgorithm::Sha384,
        Some(oid) if oid == ID_SHA512 => LtvDigestAlgorithm::Sha512,
        _ => return Err(TspError::UnsupportedAlgorithm),
    };
    let cert_der = tsa_cert
        .to_der()
        .map_err(|_| TspError::MalformedDer("cannot encode TSA cert".into()))?;
    if alg.hash(&cert_der).as_slice() != first.cert_hash.as_bytes() {
        return Err(TspError::SignatureInvalid);
    }
    Ok(())
}

fn match_signer_certificate<'a>(
    sid: &SignerIdentifier,
    certs: &[&'a Certificate],
) -> Vec<&'a Certificate> {
    let mut found = Vec::new();
    let mut seen: Vec<Vec<u8>> = Vec::new();
    for cert in certs {
        let tbs = cert.tbs_certificate();
        let matched = match sid {
            SignerIdentifier::IssuerAndSerialNumber(isn) => {
                tbs.issuer() == &isn.issuer && tbs.serial_number() == &isn.serial_number
            }
            SignerIdentifier::SubjectKeyIdentifier(ski) => tbs
                .get_extension::<x509_cert::ext::pkix::SubjectKeyIdentifier>()
                .ok()
                .flatten()
                .is_some_and(|(_, ext)| &ext == ski),
        };
        if !matched {
            continue;
        }
        let encoded = cert.to_der().unwrap_or_default();
        if !seen.contains(&encoded) {
            seen.push(encoded);
            found.push(*cert);
        }
    }
    found
}

/// Extracts the raw `SignerInfo.signature` bytes from a CMS `ContentInfo(SignedData)`
/// (this is the exact byte sequence hashed for a PAdES B-T signature timestamp).
pub fn extract_signer_signature_value(cms_der: &[u8]) -> Result<Vec<u8>, TspError> {
    let outer_len = prescan_der(cms_der, true)?;
    let ci = ContentInfo::from_der(&cms_der[..outer_len])
        .map_err(|_| TspError::CmsError("invalid CMS ContentInfo".into()))?;
    if ci.content_type != ID_SIGNED_DATA {
        return Err(TspError::CmsError(
            "CMS ContentInfo is not SignedData".into(),
        ));
    }
    let sd_der = ci
        .content
        .to_der()
        .map_err(|_| TspError::CmsError("cannot extract SignedData".into()))?;
    let sd = SignedData::from_der(&sd_der)
        .map_err(|_| TspError::CmsError("invalid CMS SignedData".into()))?;
    let signers: Vec<&SignerInfo> = sd.signer_infos.0.iter().collect();
    let [signer] = signers.as_slice() else {
        return Err(TspError::CmsError(
            "CMS must contain exactly one SignerInfo".into(),
        ));
    };
    Ok(signer.signature.as_bytes().to_vec())
}

/// Extracts all RFC 3161 `id-aa-signatureTimeStampToken` unsigned attribute values (DER
/// `ContentInfo` bytes) from a CMS `SignedData`.
pub fn extract_signature_timestamps_from_cms(cms_der: &[u8]) -> Result<Vec<Vec<u8>>, TspError> {
    let outer_len = prescan_der(cms_der, true)?;
    let ci = ContentInfo::from_der(&cms_der[..outer_len])
        .map_err(|_| TspError::CmsError("invalid CMS ContentInfo".into()))?;
    if ci.content_type != ID_SIGNED_DATA {
        return Err(TspError::CmsError(
            "CMS ContentInfo is not SignedData".into(),
        ));
    }
    let sd_der = ci
        .content
        .to_der()
        .map_err(|_| TspError::CmsError("cannot extract SignedData".into()))?;
    let sd = SignedData::from_der(&sd_der)
        .map_err(|_| TspError::CmsError("invalid CMS SignedData".into()))?;
    let signers: Vec<&SignerInfo> = sd.signer_infos.0.iter().collect();
    let [signer] = signers.as_slice() else {
        return Err(TspError::CmsError(
            "CMS must contain exactly one SignerInfo".into(),
        ));
    };

    let mut tokens = Vec::new();
    if let Some(unsigned) = &signer.unsigned_attrs {
        for attr in unsigned.iter() {
            if attr.oid == ID_AA_SIGNATURE_TIMESTAMP_TOKEN {
                for val in attr.values.iter() {
                    let der = val
                        .to_der()
                        .map_err(|_| TspError::CmsError("invalid timestamp token attr".into()))?;
                    tokens.push(der);
                }
            }
        }
    }
    Ok(tokens)
}

/// Verifies `timestamp_token_der` against the CMS `SignerInfo.signature` bytes and attaches
/// it as an unsigned `id-aa-signatureTimeStampToken` attribute (producing PAdES B-T CMS DER).
pub fn attach_signature_timestamp_to_cms(
    cms_der: &[u8],
    timestamp_token_der: &[u8],
    expected_nonce: Option<u64>,
) -> Result<(Vec<u8>, VerifiedTimestampToken), TspError> {
    let outer_len = prescan_der(cms_der, true)?;
    let ci = ContentInfo::from_der(&cms_der[..outer_len])
        .map_err(|_| TspError::CmsError("invalid CMS ContentInfo".into()))?;
    if ci.content_type != ID_SIGNED_DATA {
        return Err(TspError::CmsError(
            "CMS ContentInfo is not SignedData".into(),
        ));
    }
    let sd_der = ci
        .content
        .to_der()
        .map_err(|_| TspError::CmsError("cannot extract SignedData".into()))?;
    let mut sd = SignedData::from_der(&sd_der)
        .map_err(|_| TspError::CmsError("invalid CMS SignedData".into()))?;

    let mut signers: Vec<SignerInfo> = sd.signer_infos.0.iter().cloned().collect();
    if signers.len() != 1 {
        return Err(TspError::CmsError(
            "CMS must contain exactly one SignerInfo".into(),
        ));
    }

    let sig_bytes = signers[0].signature.as_bytes().to_vec();
    let verified = verify_timestamp_token(timestamp_token_der, &sig_bytes, expected_nonce)?;

    let token_outer_len = prescan_der(timestamp_token_der, false)?;
    let token_any = Any::from_der(&timestamp_token_der[..token_outer_len])
        .map_err(|_| TspError::MalformedDer("invalid timestamp token ContentInfo".into()))?;
    let attr = Attribute {
        oid: ID_AA_SIGNATURE_TIMESTAMP_TOKEN,
        values: SetOfVec::try_from(vec![token_any])
            .map_err(|_| TspError::EncodeFailed("unsigned attr set".into()))?,
    };

    let mut existing_attrs: Vec<Attribute> = signers[0]
        .unsigned_attrs
        .take()
        .map(|ua| ua.iter().cloned().collect())
        .unwrap_or_default();
    existing_attrs.push(attr);
    let unsigned_attrs: UnsignedAttributes = SetOfVec::try_from(existing_attrs)
        .map_err(|_| TspError::EncodeFailed("unsignedAttrs SET OF".into()))?;
    signers[0].unsigned_attrs = Some(unsigned_attrs);

    sd.signer_infos = cms::signed_data::SignerInfos(
        SetOfVec::try_from(signers)
            .map_err(|_| TspError::EncodeFailed("SignerInfos SET OF".into()))?,
    );

    let out_der = ContentInfo {
        content_type: ID_SIGNED_DATA,
        content: Any::encode_from(&sd)
            .map_err(|_| TspError::EncodeFailed("SignedData ContentInfo".into()))?,
    }
    .to_der()
    .map_err(|_| TspError::EncodeFailed("ContentInfo DER".into()))?;

    Ok((out_der, verified))
}

/// Helper to construct an explicit-tagged `[0] EXPLICIT` context-specific wrapper if needed.
#[allow(dead_code)]
pub(crate) fn _tag_mode_check() -> TagMode {
    TagMode::Explicit
}
