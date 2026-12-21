//! RFC 6960 Online Certificate Status Protocol (OCSP) request/response codec,
//! responder authorization, cryptographic verification, and unified `RevocationStatus`.
//!
//! Security invariants:
//! - Only `OCSPResponseStatus::successful (0)` with `id-pkix-ocsp-basic` is accepted.
//! - Cryptographic signature of `BasicOCSPResponse` is verified over exact raw DER
//!   `tbsResponseData` bytes (rejecting MD5/SHA-1/RSA<2048).
//! - Responder must be either the `issuer_cert` itself OR a delegated responder cert
//!   present in `BasicOCSPResponse.certs` carrying `id-kp-OCSPSigning` EKU and
//!   cryptographically issued by `issuer_cert` and valid at `producedAt` & `validation_time`.
//! - Freshness (`thisUpdate`, `nextUpdate`) is strictly enforced: expired or not-yet-valid
//!   OCSP responses return `RevocationStatus::Indeterminate`, NEVER `Good`.
//! - Offline/network errors NEVER produce `Good`.

use super::crypto::{
    cert_has_eku, cert_validity_contains, extract_aia_ocsp_urls, first_sequence_child_raw,
    generalized_time_to_unix_secs, prescan_der, sha1_digest_non_crypto, verify_cert_issued_by,
    verify_x509_signature, CryptoVerifyError, DerShapeError, LtvDigestAlgorithm,
    ID_KP_OCSP_SIGNING, ID_SHA1, ID_SHA256, ID_SHA384, ID_SHA512,
};
use const_oid::ObjectIdentifier;
use der::asn1::{Any, BitString, GeneralizedTime, OctetString, Uint};
use der::{Decode, Encode, Reader, SliceReader, Tag, TagNumber, Tagged};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use spki::AlgorithmIdentifierOwned;
use x509_cert::name::Name;
use x509_cert::Certificate;

pub const ID_PKIX_OCSP_BASIC: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1.1");
pub const MAX_OCSP_RESPONSES: usize = 64;
pub const MAX_OCSP_CERTS: usize = 16;
/// Clock skew allowance in seconds for `thisUpdate` checks.
pub const CLOCK_SKEW_SECS: i64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevocationSource {
    OcspEmbeddedDss,
    OcspOnline,
    CrlEmbeddedDss,
    CrlOnline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CrlReason {
    Unspecified,
    KeyCompromise,
    CaCompromise,
    AffiliationChanged,
    Superseded,
    CessationOfOperation,
    CertificateHold,
    RemoveFromCrl,
    PrivilegeWithdrawn,
    AaCompromise,
}

impl CrlReason {
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Unspecified),
            1 => Some(Self::KeyCompromise),
            2 => Some(Self::CaCompromise),
            3 => Some(Self::AffiliationChanged),
            4 => Some(Self::Superseded),
            5 => Some(Self::CessationOfOperation),
            6 => Some(Self::CertificateHold),
            8 => Some(Self::RemoveFromCrl),
            9 => Some(Self::PrivilegeWithdrawn),
            10 => Some(Self::AaCompromise),
            _ => None,
        }
    }
}

/// Unified revocation status for OCSP and CRL verification.
/// Offline / network failures / expired evidence NEVER return `Good`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RevocationStatus {
    Good {
        source: RevocationSource,
        checked_at_unix: i64,
        this_update_unix: i64,
        next_update_unix: Option<i64>,
    },
    Revoked {
        source: RevocationSource,
        revocation_time_unix: i64,
        reason: Option<CrlReason>,
    },
    Unknown {
        reason: String,
    },
    NotChecked,
    Indeterminate {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertIdHashAlgorithm {
    Sha256,
    Sha1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OcspError {
    #[error("malformed OCSP DER: {0}")]
    MalformedDer(String),
    #[error("failed to encode OCSP request: {0}")]
    EncodeFailed(String),
    #[error("OCSP responder returned non-successful status {status}")]
    ResponseStatus { status: u8 },
    #[error("OCSP response missing responseBytes")]
    MissingResponseBytes,
    #[error("unsupported OCSP responseType OID {0}")]
    UnsupportedResponseType(String),
    #[error("OCSP responder is not authorized (issuer or delegated id-kp-OCSPSigning cert)")]
    UnauthorizedResponder,
    #[error("OCSP response signature verification failed: {0}")]
    SignatureInvalid(String),
    #[error("disallowed weak algorithm in OCSP response signature")]
    DisallowedAlgorithm,
    #[error("unsupported algorithm in OCSP response signature")]
    UnsupportedAlgorithm,
    #[error("OCSP response does not contain a SingleResponse matching target certificate")]
    CertNotFoundInResponse,
    #[error("OCSP response contains unsupported critical extension (OID {0})")]
    UnsupportedCriticalExtension(String),
    #[error("OCSP resource limit exceeded: {0}")]
    ResourceLimitExceeded(String),
}

impl From<DerShapeError> for OcspError {
    fn from(err: DerShapeError) -> Self {
        match err {
            DerShapeError::TooDeep | DerShapeError::TooManyElements => {
                OcspError::ResourceLimitExceeded(err.to_string())
            }
            other => OcspError::MalformedDer(other.to_string()),
        }
    }
}

impl From<CryptoVerifyError> for OcspError {
    fn from(err: CryptoVerifyError) -> Self {
        match err {
            CryptoVerifyError::DisallowedAlgorithm | CryptoVerifyError::WeakKey => {
                OcspError::DisallowedAlgorithm
            }
            CryptoVerifyError::UnsupportedAlgorithm
            | CryptoVerifyError::DigestAlgorithmMismatch => OcspError::UnsupportedAlgorithm,
            CryptoVerifyError::SignatureInvalid => {
                OcspError::SignatureInvalid("signature verification failed".into())
            }
        }
    }
}

/// Extracts `http://` and `https://` OCSP responder URLs from `cert`'s AIA extension.
pub fn extract_ocsp_urls_from_cert(cert: &Certificate) -> Vec<String> {
    extract_aia_ocsp_urls(cert)
}

#[derive(Clone, Debug, Eq, PartialEq, der::Sequence)]
struct CertId {
    hash_algorithm: AlgorithmIdentifierOwned,
    issuer_name_hash: OctetString,
    issuer_key_hash: OctetString,
    serial_number: Uint,
}

#[derive(Clone, Debug, Eq, PartialEq, der::Sequence)]
struct OcspSingleRequest {
    req_cert: CertId,
}

#[derive(Clone, Debug, Eq, PartialEq, der::Sequence)]
struct TbsRequest {
    request_list: Vec<OcspSingleRequest>,
}

#[derive(Clone, Debug, Eq, PartialEq, der::Sequence)]
struct OcspRequest {
    tbs_request: TbsRequest,
}

fn hash_for_cert_id(oid: &ObjectIdentifier, data: &[u8]) -> Option<Vec<u8>> {
    if *oid == ID_SHA256 {
        Some(sha2::Sha256::digest(data).to_vec())
    } else if *oid == ID_SHA384 {
        Some(sha2::Sha384::digest(data).to_vec())
    } else if *oid == ID_SHA512 {
        Some(sha2::Sha512::digest(data).to_vec())
    } else if *oid == ID_SHA1 {
        // RFC 6960 §4.1.1: CertID identifier hash (non-cryptographic lookup key).
        Some(sha1_digest_non_crypto(data).to_vec())
    } else {
        None
    }
}

fn build_cert_id(
    subject_cert: &Certificate,
    issuer_cert: &Certificate,
    hash_alg: CertIdHashAlgorithm,
) -> Result<CertId, OcspError> {
    let issuer_name_der = issuer_cert
        .tbs_certificate()
        .subject()
        .to_der()
        .map_err(|_| OcspError::EncodeFailed("issuer subject DN".into()))?;
    let issuer_key_bits = issuer_cert
        .tbs_certificate()
        .subject_public_key_info()
        .subject_public_key
        .raw_bytes();

    let (oid, name_hash, key_hash) = match hash_alg {
        CertIdHashAlgorithm::Sha256 => (
            ID_SHA256,
            sha2::Sha256::digest(&issuer_name_der).to_vec(),
            sha2::Sha256::digest(issuer_key_bits).to_vec(),
        ),
        CertIdHashAlgorithm::Sha1 => (
            ID_SHA1,
            sha1_digest_non_crypto(&issuer_name_der).to_vec(),
            sha1_digest_non_crypto(issuer_key_bits).to_vec(),
        ),
    };

    let serial_bytes = subject_cert.tbs_certificate().serial_number().as_bytes();
    let serial_uint = Uint::new(serial_bytes)
        .map_err(|_| OcspError::EncodeFailed("subject serialNumber".into()))?;

    Ok(CertId {
        hash_algorithm: AlgorithmIdentifierOwned {
            oid,
            parameters: Some(Any::null()),
        },
        issuer_name_hash: OctetString::new(name_hash)
            .map_err(|_| OcspError::EncodeFailed("issuerNameHash".into()))?,
        issuer_key_hash: OctetString::new(key_hash)
            .map_err(|_| OcspError::EncodeFailed("issuerKeyHash".into()))?,
        serial_number: serial_uint,
    })
}

/// Builds a DER-encoded RFC 6960 `OCSPRequest` for `(subject_cert, issuer_cert)`.
pub fn build_ocsp_request(
    subject_cert: &Certificate,
    issuer_cert: &Certificate,
    hash_alg: CertIdHashAlgorithm,
) -> Result<Vec<u8>, OcspError> {
    let cert_id = build_cert_id(subject_cert, issuer_cert, hash_alg)?;
    let req = OcspRequest {
        tbs_request: TbsRequest {
            request_list: vec![OcspSingleRequest { req_cert: cert_id }],
        },
    };
    req.to_der()
        .map_err(|_| OcspError::EncodeFailed("OCSPRequest DER".into()))
}

enum ResponderId {
    ByName(Name),
    ByKey(Vec<u8>),
}

enum ParsedCertStatus {
    Good,
    Revoked {
        revocation_time_unix: i64,
        reason: Option<CrlReason>,
    },
    Unknown,
}

struct ParsedSingleResponse {
    cert_id: CertId,
    cert_status: ParsedCertStatus,
    this_update_unix: i64,
    next_update_unix: Option<i64>,
    unsupported_critical_ext: Option<ObjectIdentifier>,
}

struct ParsedResponseData {
    responder_id: ResponderId,
    produced_at_unix: i64,
    responses: Vec<ParsedSingleResponse>,
    unsupported_critical_ext: Option<ObjectIdentifier>,
}

/// Parses and cryptographically verifies an RFC 6960 `OCSPResponse` DER for
/// `(subject_cert, issuer_cert)` evaluated at `validation_time_unix`.
///
/// If `nextUpdate` is absent and `max_age_secs` is `Some(max_age)`, responses older than
/// `max_age` seconds relative to `validation_time_unix` return `RevocationStatus::Indeterminate`.
pub fn verify_ocsp_response(
    resp_der: &[u8],
    subject_cert: &Certificate,
    issuer_cert: &Certificate,
    validation_time_unix: i64,
    max_age_secs: Option<i64>,
    source: RevocationSource,
) -> Result<RevocationStatus, OcspError> {
    let outer_len = prescan_der(resp_der, false)?;
    let der = &resp_der[..outer_len];

    // 1. Parse outer OCSPResponse ::= SEQUENCE { responseStatus ENUMERATED, responseBytes [0] EXPLICIT OPTIONAL }
    let (status_code, response_bytes_opt) = parse_outer_ocsp_response(der)?;
    if status_code != 0 {
        return Err(OcspError::ResponseStatus {
            status: status_code,
        });
    }
    let (resp_type, basic_der) = response_bytes_opt.ok_or(OcspError::MissingResponseBytes)?;
    if resp_type != ID_PKIX_OCSP_BASIC {
        return Err(OcspError::UnsupportedResponseType(resp_type.to_string()));
    }

    // 2. Prescan and parse BasicOCSPResponse, keeping EXACT raw tbsResponseData bytes!
    let basic_len = prescan_der(&basic_der, false)?;
    let basic_slice = &basic_der[..basic_len];
    let raw_tbs = first_sequence_child_raw(basic_slice)
        .ok_or_else(|| OcspError::MalformedDer("cannot locate tbsResponseData".into()))?;

    let (sig_alg, sig_bits, attached_certs) = parse_basic_ocsp_envelope(basic_slice)?;
    let response_data = parse_response_data(raw_tbs)?;

    // 3. Locate and authorize responder certificate, then verify signature over raw_tbs.
    let responder_cert = authorize_ocsp_responder(
        &response_data.responder_id,
        issuer_cert,
        &attached_certs,
        response_data.produced_at_unix,
        validation_time_unix,
    )?;

    verify_x509_signature(
        responder_cert,
        &sig_alg,
        None,
        raw_tbs,
        sig_bits.raw_bytes(),
    )?;

    if let Some(critical_oid) = response_data.unsupported_critical_ext {
        return Err(OcspError::UnsupportedCriticalExtension(
            critical_oid.to_string(),
        ));
    }

    // 4. Find SingleResponse matching (subject_cert, issuer_cert).
    let single = find_matching_single_response(&response_data.responses, subject_cert, issuer_cert)
        .ok_or(OcspError::CertNotFoundInResponse)?;
    if let Some(critical_oid) = single.unsupported_critical_ext {
        return Err(OcspError::UnsupportedCriticalExtension(
            critical_oid.to_string(),
        ));
    }

    // 5. Freshness check (thisUpdate / nextUpdate).
    if let Some(next_update) = single.next_update_unix {
        if next_update < single.this_update_unix {
            return Ok(RevocationStatus::Indeterminate {
                reason: "OCSP response has inverted validity window (nextUpdate < thisUpdate)"
                    .into(),
            });
        }
    }
    if validation_time_unix + CLOCK_SKEW_SECS < single.this_update_unix {
        return Ok(RevocationStatus::Indeterminate {
            reason: "OCSP response is not yet valid (thisUpdate in the future)".into(),
        });
    }
    if let Some(next_update) = single.next_update_unix {
        if validation_time_unix > next_update {
            return Ok(RevocationStatus::Indeterminate {
                reason: "OCSP response has expired (past nextUpdate)".into(),
            });
        }
    } else if let Some(max_age) = max_age_secs {
        if validation_time_unix.saturating_sub(single.this_update_unix) > max_age {
            return Ok(RevocationStatus::Indeterminate {
                reason: "OCSP response without nextUpdate exceeds maximum age".into(),
            });
        }
    }

    // 6. Map CertStatus to unified RevocationStatus.
    match &single.cert_status {
        ParsedCertStatus::Good => Ok(RevocationStatus::Good {
            source,
            checked_at_unix: validation_time_unix,
            this_update_unix: single.this_update_unix,
            next_update_unix: single.next_update_unix,
        }),
        ParsedCertStatus::Revoked {
            revocation_time_unix,
            reason,
        } => Ok(RevocationStatus::Revoked {
            source,
            revocation_time_unix: *revocation_time_unix,
            reason: *reason,
        }),
        ParsedCertStatus::Unknown => Ok(RevocationStatus::Unknown {
            reason: "OCSP responder returned certStatus=unknown".into(),
        }),
    }
}

type OuterOcspResponse = (u8, Option<(ObjectIdentifier, Vec<u8>)>);
type BasicOcspEnvelope = (
    AlgorithmIdentifierOwned,
    BitString,
    Vec<(Vec<u8>, Certificate)>,
);

fn parse_outer_ocsp_response(der: &[u8]) -> Result<OuterOcspResponse, OcspError> {
    let mut reader = SliceReader::new(der)
        .map_err(|_| OcspError::MalformedDer("OCSPResponse reader failed".into()))?;
    reader
        .sequence(|seq| {
            // ENUMERATED (tag 0x0A)
            let status_any: Any = seq.decode()?;
            if status_any.tag() != Tag::Enumerated || status_any.value().len() != 1 {
                return Err(der::Error::from(der::ErrorKind::TagUnexpected {
                    expected: Some(Tag::Enumerated),
                    actual: status_any.tag(),
                }));
            }
            let status = status_any.value()[0];

            let resp_bytes = if seq.is_finished() {
                None
            } else {
                // [0] EXPLICIT ResponseBytes ::= SEQUENCE { responseType OID, response OCTET STRING }
                let wrapped: Any = seq.decode()?;
                if wrapped.tag()
                    != (Tag::ContextSpecific {
                        constructed: true,
                        number: TagNumber(0),
                    })
                {
                    return Err(der::Error::from(der::ErrorKind::TagUnexpected {
                        expected: None,
                        actual: wrapped.tag(),
                    }));
                }
                let mut inner_r = SliceReader::new(wrapped.value())?;
                let pair = inner_r.sequence(|rb| -> der::Result<_> {
                    let oid: ObjectIdentifier = rb.decode()?;
                    let octets: OctetString = rb.decode()?;
                    Ok((oid, octets.as_bytes().to_vec()))
                })?;
                Some(pair)
            };
            Ok((status, resp_bytes))
        })
        .map_err(|_: der::Error| OcspError::MalformedDer("invalid OCSPResponse ASN.1".into()))
}

fn parse_basic_ocsp_envelope(basic_der: &[u8]) -> Result<BasicOcspEnvelope, OcspError> {
    let mut reader = SliceReader::new(basic_der)
        .map_err(|_| OcspError::MalformedDer("BasicOCSPResponse reader failed".into()))?;
    reader
        .sequence(|seq| {
            let _tbs: Any = seq.decode()?;
            let sig_alg: AlgorithmIdentifierOwned = seq.decode()?;
            let sig_bits: BitString = seq.decode()?;
            let mut certs = Vec::new();
            if !seq.is_finished() {
                // certs [0] EXPLICIT SEQUENCE OF Certificate OPTIONAL
                let wrapped: Any = seq.decode()?;
                if wrapped.tag()
                    == (Tag::ContextSpecific {
                        constructed: true,
                        number: TagNumber(0),
                    })
                {
                    let mut inner_r = SliceReader::new(wrapped.value())?;
                    inner_r.sequence(|cert_seq| {
                        while !cert_seq.is_finished() {
                            if certs.len() >= MAX_OCSP_CERTS {
                                return Err(der::Error::from(der::ErrorKind::Overlength));
                            }
                            let cert_any: Any = cert_seq.decode()?;
                            let cert_der = cert_any.to_der()?;
                            let cert = Certificate::from_der(&cert_der)?;
                            certs.push((cert_der, cert));
                        }
                        Ok(())
                    })?;
                }
            }
            Ok((sig_alg, sig_bits, certs))
        })
        .map_err(|_: der::Error| OcspError::MalformedDer("invalid BasicOCSPResponse ASN.1".into()))
}

fn parse_response_data(tbs_der: &[u8]) -> Result<ParsedResponseData, OcspError> {
    let mut reader = SliceReader::new(tbs_der)
        .map_err(|_| OcspError::MalformedDer("ResponseData reader failed".into()))?;
    reader
        .sequence(|seq| {
            // Optional [0] EXPLICIT version (INTEGER DEFAULT v1(0))
            if Tag::peek(seq)?
                == (Tag::ContextSpecific {
                    constructed: true,
                    number: TagNumber(0),
                })
            {
                let v_wrap: Any = seq.decode()?;
                let mut vr = SliceReader::new(v_wrap.value())?;
                let version: u8 = vr.decode()?;
                if version != 0 {
                    return Err(der::Error::from(der::ErrorKind::Value {
                        tag: Tag::Integer,
                    }));
                }
            }

            // ResponderID CHOICE { byName [1] EXPLICIT Name, byKey [2] EXPLICIT KeyHash }
            let rid_any: Any = seq.decode()?;
            let responder_id = match rid_any.tag() {
                Tag::ContextSpecific {
                    constructed: true,
                    number: TagNumber(1),
                } => {
                    let name = Name::from_der(rid_any.value())?;
                    ResponderId::ByName(name)
                }
                Tag::ContextSpecific {
                    constructed: true,
                    number: TagNumber(2),
                } => {
                    let key_hash = OctetString::from_der(rid_any.value())?;
                    ResponderId::ByKey(key_hash.as_bytes().to_vec())
                }
                actual => {
                    return Err(der::Error::from(der::ErrorKind::TagUnexpected {
                        expected: None,
                        actual,
                    }));
                }
            };

            let produced_at: GeneralizedTime = seq.decode()?;
            let produced_at_unix = generalized_time_to_unix_secs(&produced_at);

            let mut responses = Vec::new();
            seq.sequence(|list| {
                while !list.is_finished() {
                    if responses.len() >= MAX_OCSP_RESPONSES {
                        return Err(der::Error::from(der::ErrorKind::Overlength));
                    }
                    let single = list.sequence(parse_single_response)?;
                    responses.push(single);
                }
                Ok(())
            })?;

            // Optional [1] EXPLICIT responseExtensions: fail closed on any critical extension.
            let mut unsupported_critical_ext: Option<ObjectIdentifier> = None;
            while !seq.is_finished() {
                let next: Any = seq.decode()?;
                if next.tag()
                    != (Tag::ContextSpecific {
                        constructed: true,
                        number: TagNumber(1),
                    })
                {
                    return Err(der::Error::from(der::ErrorKind::TagUnexpected {
                        expected: None,
                        actual: next.tag(),
                    }));
                }
                if let Some(oid) = scan_explicit_extensions_for_critical(next.value())? {
                    if unsupported_critical_ext.is_none() {
                        unsupported_critical_ext = Some(oid);
                    }
                }
            }

            Ok(ParsedResponseData {
                responder_id,
                produced_at_unix,
                responses,
                unsupported_critical_ext,
            })
        })
        .map_err(|_: der::Error| OcspError::MalformedDer("invalid OCSP ResponseData ASN.1".into()))
}

fn parse_single_response<'a>(seq: &mut SliceReader<'a>) -> der::Result<ParsedSingleResponse> {
    let cert_id: CertId = seq.decode()?;

    // CertStatus ::= CHOICE {
    //   good     [0] IMPLICIT NULL,
    //   revoked  [1] IMPLICIT RevokedInfo,
    //   unknown  [2] IMPLICIT UnknownInfo (NULL)
    // }
    let status_any: Any = seq.decode()?;
    let cert_status = match status_any.tag() {
        Tag::ContextSpecific {
            constructed: false,
            number: TagNumber(0),
        } => ParsedCertStatus::Good,
        Tag::ContextSpecific {
            constructed: true,
            number: TagNumber(1),
        } => {
            let mut rr = SliceReader::new(status_any.value())?;
            let rev_time: GeneralizedTime = rr.decode()?;
            let rev_time_unix = generalized_time_to_unix_secs(&rev_time);
            let mut reason: Option<CrlReason> = None;
            if !rr.is_finished() {
                let reason_wrap: Any = rr.decode()?;
                if reason_wrap.tag()
                    == (Tag::ContextSpecific {
                        constructed: true,
                        number: TagNumber(0),
                    })
                {
                    if let Ok(enum_any) = Any::from_der(reason_wrap.value()) {
                        if enum_any.tag() == Tag::Enumerated && enum_any.value().len() == 1 {
                            reason = CrlReason::from_code(enum_any.value()[0]);
                        }
                    }
                }
            }
            ParsedCertStatus::Revoked {
                revocation_time_unix: rev_time_unix,
                reason,
            }
        }
        Tag::ContextSpecific {
            constructed: false,
            number: TagNumber(2),
        } => ParsedCertStatus::Unknown,
        actual => {
            return Err(der::Error::from(der::ErrorKind::TagUnexpected {
                expected: None,
                actual,
            }));
        }
    };

    let this_update: GeneralizedTime = seq.decode()?;
    let this_update_unix = generalized_time_to_unix_secs(&this_update);
    let mut next_update_unix: Option<i64> = None;
    let mut unsupported_critical_ext: Option<ObjectIdentifier> = None;

    while !seq.is_finished() {
        let next: Any = seq.decode()?;
        if next.tag()
            == (Tag::ContextSpecific {
                constructed: true,
                number: TagNumber(0),
            })
        {
            let gt = GeneralizedTime::from_der(next.value())?;
            next_update_unix = Some(generalized_time_to_unix_secs(&gt));
        } else if next.tag()
            == (Tag::ContextSpecific {
                constructed: true,
                number: TagNumber(1),
            })
        {
            // [1] EXPLICIT singleExtensions OPTIONAL: fail closed on any critical extension.
            if let Some(oid) = scan_explicit_extensions_for_critical(next.value())? {
                if unsupported_critical_ext.is_none() {
                    unsupported_critical_ext = Some(oid);
                }
            }
        } else {
            return Err(der::Error::from(der::ErrorKind::TagUnexpected {
                expected: None,
                actual: next.tag(),
            }));
        }
    }

    Ok(ParsedSingleResponse {
        cert_id,
        cert_status,
        this_update_unix,
        next_update_unix,
        unsupported_critical_ext,
    })
}

/// Parses an RFC 5280 `Extensions ::= SEQUENCE OF Extension` and returns the OID of the
/// first critical extension found (fail-closed per RFC 6960 §4.4).
fn scan_explicit_extensions_for_critical(
    exts_seq_der: &[u8],
) -> der::Result<Option<ObjectIdentifier>> {
    let mut r = SliceReader::new(exts_seq_der)?;
    let mut found: Option<ObjectIdentifier> = None;
    r.sequence(|exts| -> der::Result<()> {
        while !exts.is_finished() {
            let (oid, critical) = exts.sequence(|ext| -> der::Result<_> {
                let oid: ObjectIdentifier = ext.decode()?;
                let critical = if Tag::peek(ext)? == Tag::Boolean {
                    ext.decode()?
                } else {
                    false
                };
                let _val: OctetString = ext.decode()?;
                Ok((oid, critical))
            })?;
            if critical && found.is_none() {
                found = Some(oid);
            }
        }
        Ok(())
    })?;
    Ok(found)
}

fn cert_matches_responder_id(cert: &Certificate, responder_id: &ResponderId) -> bool {
    match responder_id {
        ResponderId::ByName(name) => cert.tbs_certificate().subject() == name,
        ResponderId::ByKey(key_hash) => {
            let key_bits = cert
                .tbs_certificate()
                .subject_public_key_info()
                .subject_public_key
                .raw_bytes();
            // RFC 6960 §4.2.1: ResponderID byKey is SHA-1 (20 bytes) of subjectPublicKey bits
            // (also tolerate SHA-256 32-byte key hash if a responder uses it).
            if key_hash.len() == 20 {
                sha1_digest_non_crypto(key_bits).as_slice() == key_hash.as_slice()
            } else if key_hash.len() == 32 {
                sha2::Sha256::digest(key_bits).as_slice() == key_hash.as_slice()
            } else {
                false
            }
        }
    }
}

fn authorize_ocsp_responder<'a>(
    responder_id: &ResponderId,
    issuer_cert: &'a Certificate,
    attached_certs: &'a [(Vec<u8>, Certificate)],
    produced_at_unix: i64,
    validation_time_unix: i64,
) -> Result<&'a Certificate, OcspError> {
    // Case 1: The CA issuer itself signed the OCSP response.
    if cert_matches_responder_id(issuer_cert, responder_id) {
        return Ok(issuer_cert);
    }

    // Case 2: Delegated OCSP responder certificate issued by `issuer_cert` with id-kp-OCSPSigning EKU.
    for (cert_der, cert) in attached_certs {
        if !cert_matches_responder_id(cert, responder_id) {
            continue;
        }
        if !cert_has_eku(cert, ID_KP_OCSP_SIGNING) {
            continue;
        }
        if !cert_validity_contains(cert, produced_at_unix)
            || !cert_validity_contains(cert, validation_time_unix)
        {
            continue;
        }
        if verify_cert_issued_by(cert_der, cert, issuer_cert).is_ok() {
            return Ok(cert);
        }
    }

    Err(OcspError::UnauthorizedResponder)
}

fn find_matching_single_response<'a>(
    responses: &'a [ParsedSingleResponse],
    subject_cert: &Certificate,
    issuer_cert: &Certificate,
) -> Option<&'a ParsedSingleResponse> {
    let issuer_name_der = issuer_cert.tbs_certificate().subject().to_der().ok()?;
    let issuer_key_bits = issuer_cert
        .tbs_certificate()
        .subject_public_key_info()
        .subject_public_key
        .raw_bytes();
    let subject_serial =
        strip_leading_zero_bytes(subject_cert.tbs_certificate().serial_number().as_bytes());

    for single in responses {
        let single_serial = strip_leading_zero_bytes(single.cert_id.serial_number.as_bytes());
        if single_serial != subject_serial {
            continue;
        }
        let oid = &single.cert_id.hash_algorithm.oid;
        let Some(expected_name_hash) = hash_for_cert_id(oid, &issuer_name_der) else {
            continue;
        };
        let Some(expected_key_hash) = hash_for_cert_id(oid, issuer_key_bits) else {
            continue;
        };
        if single.cert_id.issuer_name_hash.as_bytes() == expected_name_hash.as_slice()
            && single.cert_id.issuer_key_hash.as_bytes() == expected_key_hash.as_slice()
        {
            return Some(single);
        }
    }
    None
}

pub(crate) fn strip_leading_zero_bytes(bytes: &[u8]) -> &[u8] {
    let first_nz = bytes
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(bytes.len().saturating_sub(1));
    &bytes[first_nz..]
}

#[allow(dead_code)]
fn _digest_alg_ref() -> LtvDigestAlgorithm {
    LtvDigestAlgorithm::Sha256
}
