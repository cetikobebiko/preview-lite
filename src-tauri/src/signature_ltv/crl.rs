//! RFC 5280 Certificate Revocation List (CRL) parser & verifier.
//!
//! Security invariants:
//! - Verifies `issuer_cert` carries `cRLSign` KeyUsage.
//! - Verifies `tbsCertList.issuer == issuer_cert.subject` and `tbsCertList.signature ==
//!   CertificateList.signatureAlgorithm`.
//! - Cryptographically verifies `signatureValue` over exact raw DER `tbsCertList` bytes
//!   (rejecting MD5/SHA-1/RSA<2048).
//! - Enforces `thisUpdate` / `nextUpdate` freshness: expired or not-yet-valid CRLs return
//!   `RevocationStatus::Indeterminate`, NEVER `Good`.
//! - Bounded revoked entry count prevents DoS on adversarial CRLs.

use super::crypto::{
    cert_has_crl_sign_key_usage, extract_cdp_crl_urls, first_sequence_child_raw, prescan_der,
    verify_x509_signature, x509_time_to_unix_secs, CryptoVerifyError, DerShapeError,
};
use super::ocsp::{
    strip_leading_zero_bytes, CrlReason, RevocationSource, RevocationStatus, CLOCK_SKEW_SECS,
};
use const_oid::ObjectIdentifier;
use der::asn1::{Any, BitString, Uint};
use der::{Decode, Reader, SliceReader, Tag, TagNumber, Tagged};
use serde::{Deserialize, Serialize};
use spki::AlgorithmIdentifierOwned;
use x509_cert::name::Name;
use x509_cert::time::Time;
use x509_cert::Certificate;

pub const ID_CE_CRL_REASONS: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.21");
pub const MAX_CRL_REVOKED_ENTRIES: usize = 250_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CrlError {
    #[error("malformed CRL DER: {0}")]
    MalformedDer(String),
    #[error("issuer certificate lacks cRLSign KeyUsage")]
    IssuerMissingCrlSignKeyUsage,
    #[error("CRL issuer DN does not match issuer certificate subject DN")]
    IssuerMismatch,
    #[error("CRL tbsCertList.signature does not match outer signatureAlgorithm")]
    SignatureAlgorithmMismatch,
    #[error("disallowed weak algorithm in CRL signature")]
    DisallowedAlgorithm,
    #[error("unsupported algorithm in CRL signature")]
    UnsupportedAlgorithm,
    #[error("CRL cryptographic signature verification failed")]
    SignatureInvalid,
    #[error("CRL contains unsupported critical extension (OID {0})")]
    UnsupportedCriticalExtension(String),
    #[error("CRL resource limit exceeded: {0}")]
    ResourceLimitExceeded(String),
}

impl From<DerShapeError> for CrlError {
    fn from(err: DerShapeError) -> Self {
        match err {
            DerShapeError::TooDeep | DerShapeError::TooManyElements => {
                CrlError::ResourceLimitExceeded(err.to_string())
            }
            other => CrlError::MalformedDer(other.to_string()),
        }
    }
}

impl From<CryptoVerifyError> for CrlError {
    fn from(err: CryptoVerifyError) -> Self {
        match err {
            CryptoVerifyError::DisallowedAlgorithm | CryptoVerifyError::WeakKey => {
                CrlError::DisallowedAlgorithm
            }
            CryptoVerifyError::UnsupportedAlgorithm
            | CryptoVerifyError::DigestAlgorithmMismatch => CrlError::UnsupportedAlgorithm,
            CryptoVerifyError::SignatureInvalid => CrlError::SignatureInvalid,
        }
    }
}

/// Extracts `http://` and `https://` CRL Distribution Point URLs from `cert`.
pub fn extract_crl_urls_from_cert(cert: &Certificate) -> Vec<String> {
    extract_cdp_crl_urls(cert)
}

struct RevokedEntry {
    serial: Vec<u8>,
    revocation_date_unix: i64,
    reason: Option<CrlReason>,
}

struct ParsedTbsCertList {
    signature: AlgorithmIdentifierOwned,
    issuer: Name,
    this_update_unix: i64,
    next_update_unix: Option<i64>,
    revoked: Vec<RevokedEntry>,
    unsupported_critical_ext: Option<ObjectIdentifier>,
}

/// Parses and cryptographically verifies an RFC 5280 `CertificateList` (CRL) DER against
/// `issuer_cert`, checking the revocation status of `subject_cert` at `validation_time_unix`.
pub fn verify_crl_for_cert(
    crl_der: &[u8],
    subject_cert: &Certificate,
    issuer_cert: &Certificate,
    validation_time_unix: i64,
    source: RevocationSource,
) -> Result<RevocationStatus, CrlError> {
    let outer_len = prescan_der(crl_der, false)?;
    let der = &crl_der[..outer_len];

    if !cert_has_crl_sign_key_usage(issuer_cert) {
        return Err(CrlError::IssuerMissingCrlSignKeyUsage);
    }

    let raw_tbs = first_sequence_child_raw(der)
        .ok_or_else(|| CrlError::MalformedDer("cannot locate tbsCertList".into()))?;
    let (outer_sig_alg, sig_bits) = parse_crl_envelope(der)?;
    let tbs = parse_tbs_cert_list(raw_tbs)?;

    if tbs.issuer != *issuer_cert.tbs_certificate().subject() {
        return Err(CrlError::IssuerMismatch);
    }
    if tbs.signature != outer_sig_alg {
        return Err(CrlError::SignatureAlgorithmMismatch);
    }

    if let Some(critical_oid) = tbs.unsupported_critical_ext {
        return Err(CrlError::UnsupportedCriticalExtension(
            critical_oid.to_string(),
        ));
    }

    verify_x509_signature(
        issuer_cert,
        &outer_sig_alg,
        None,
        raw_tbs,
        sig_bits.raw_bytes(),
    )?;

    // Freshness check
    if let Some(next_update) = tbs.next_update_unix {
        if next_update < tbs.this_update_unix {
            return Ok(RevocationStatus::Indeterminate {
                reason: "CRL has inverted validity window (nextUpdate < thisUpdate)".into(),
            });
        }
    }
    if validation_time_unix + CLOCK_SKEW_SECS < tbs.this_update_unix {
        return Ok(RevocationStatus::Indeterminate {
            reason: "CRL is not yet valid (thisUpdate in the future)".into(),
        });
    }
    if let Some(next_update) = tbs.next_update_unix {
        if validation_time_unix > next_update {
            return Ok(RevocationStatus::Indeterminate {
                reason: "CRL has expired (past nextUpdate)".into(),
            });
        }
    }

    let target_serial =
        strip_leading_zero_bytes(subject_cert.tbs_certificate().serial_number().as_bytes());
    for entry in &tbs.revoked {
        if strip_leading_zero_bytes(&entry.serial) == target_serial {
            return Ok(RevocationStatus::Revoked {
                source,
                revocation_time_unix: entry.revocation_date_unix,
                reason: entry.reason,
            });
        }
    }

    Ok(RevocationStatus::Good {
        source,
        checked_at_unix: validation_time_unix,
        this_update_unix: tbs.this_update_unix,
        next_update_unix: tbs.next_update_unix,
    })
}

fn parse_crl_envelope(der: &[u8]) -> Result<(AlgorithmIdentifierOwned, BitString), CrlError> {
    let mut reader = SliceReader::new(der)
        .map_err(|_| CrlError::MalformedDer("CertificateList reader failed".into()))?;
    reader
        .sequence(|seq| {
            let _tbs: Any = seq.decode()?;
            let sig_alg: AlgorithmIdentifierOwned = seq.decode()?;
            let sig_bits: BitString = seq.decode()?;
            Ok((sig_alg, sig_bits))
        })
        .map_err(|_: der::Error| CrlError::MalformedDer("invalid CertificateList ASN.1".into()))
}

fn parse_tbs_cert_list(raw_tbs: &[u8]) -> Result<ParsedTbsCertList, CrlError> {
    let mut reader = SliceReader::new(raw_tbs)
        .map_err(|_| CrlError::MalformedDer("TBSCertList reader failed".into()))?;
    reader
        .sequence(|seq| {
            // Optional version INTEGER (v2 = 1)
            if Tag::peek(seq)? == Tag::Integer {
                let version: u8 = seq.decode()?;
                if version != 1 {
                    return Err(der::Error::from(der::ErrorKind::Value {
                        tag: Tag::Integer,
                    }));
                }
            }
            let signature: AlgorithmIdentifierOwned = seq.decode()?;
            let issuer: Name = seq.decode()?;
            let this_update: Time = seq.decode()?;
            let this_update_unix = x509_time_to_unix_secs(&this_update);

            let mut next_update_unix: Option<i64> = None;
            if !seq.is_finished() {
                let tag = Tag::peek(seq)?;
                if matches!(tag, Tag::UtcTime | Tag::GeneralizedTime) {
                    let next_update: Time = seq.decode()?;
                    next_update_unix = Some(x509_time_to_unix_secs(&next_update));
                }
            }

            let mut revoked = Vec::new();
            if !seq.is_finished() && Tag::peek(seq)? == Tag::Sequence {
                seq.sequence(|list| {
                    while !list.is_finished() {
                        if revoked.len() >= MAX_CRL_REVOKED_ENTRIES {
                            return Err(der::Error::from(der::ErrorKind::Overlength));
                        }
                        let entry = list.sequence(parse_revoked_entry)?;
                        revoked.push(entry);
                    }
                    Ok(())
                })?;
            }

            // Optional [0] EXPLICIT crlExtensions: fail closed on any critical extension
            // (e.g. deltaCRLIndicator or issuingDistributionPoint restricting CRL scope).
            let mut unsupported_critical_ext: Option<ObjectIdentifier> = None;
            while !seq.is_finished() {
                let next: Any = seq.decode()?;
                if next.tag()
                    != (Tag::ContextSpecific {
                        constructed: true,
                        number: TagNumber(0),
                    })
                {
                    return Err(der::Error::from(der::ErrorKind::TagUnexpected {
                        expected: None,
                        actual: next.tag(),
                    }));
                }
                let mut exts_r = SliceReader::new(next.value())?;
                exts_r.sequence(|exts| -> der::Result<()> {
                    while !exts.is_finished() {
                        let (oid, critical) = exts.sequence(|ext| -> der::Result<_> {
                            let oid: ObjectIdentifier = ext.decode()?;
                            let critical = if Tag::peek(ext)? == Tag::Boolean {
                                ext.decode()?
                            } else {
                                false
                            };
                            let _val: der::asn1::OctetString = ext.decode()?;
                            Ok((oid, critical))
                        })?;
                        if critical && unsupported_critical_ext.is_none() {
                            unsupported_critical_ext = Some(oid);
                        }
                    }
                    Ok(())
                })?;
            }

            Ok(ParsedTbsCertList {
                signature,
                issuer,
                this_update_unix,
                next_update_unix,
                revoked,
                unsupported_critical_ext,
            })
        })
        .map_err(|_| CrlError::MalformedDer("invalid TBSCertList ASN.1".into()))
}

fn parse_revoked_entry<'a>(seq: &mut SliceReader<'a>) -> der::Result<RevokedEntry> {
    let serial: Uint = seq.decode()?;
    let rev_date: Time = seq.decode()?;
    let revocation_date_unix = x509_time_to_unix_secs(&rev_date);
    let mut reason: Option<CrlReason> = None;

    if !seq.is_finished() && Tag::peek(seq)? == Tag::Sequence {
        // crlEntryExtensions ::= SEQUENCE OF Extension
        seq.sequence(|exts| -> der::Result<()> {
            while !exts.is_finished() {
                let ext_res = exts.sequence(|ext| -> der::Result<_> {
                    let oid: ObjectIdentifier = ext.decode()?;
                    // optional critical BOOLEAN
                    if Tag::peek(ext)? == Tag::Boolean {
                        let _: bool = ext.decode()?;
                    }
                    let val: der::asn1::OctetString = ext.decode()?;
                    Ok((oid, val))
                })?;
                if ext_res.0 == ID_CE_CRL_REASONS {
                    if let Ok(enum_any) = Any::from_der(ext_res.1.as_bytes()) {
                        if enum_any.tag() == Tag::Enumerated && enum_any.value().len() == 1 {
                            reason = CrlReason::from_code(enum_any.value()[0]);
                        }
                    }
                }
            }
            Ok(())
        })?;
    }

    Ok(RevokedEntry {
        serial: serial.as_bytes().to_vec(),
        revocation_date_unix,
        reason,
    })
}
