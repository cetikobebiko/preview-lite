//! Signer certificate policy (G3 Gate 1 §A, approved 2026-11-29).
//!
//! Refused: a certificate outside its validity period at the broker's clock
//! (`SIGNATURE_CERTIFICATE_NOT_VALID_NOW`), and a `KeyUsage` extension without
//! `digitalSignature` and without `nonRepudiation` (`SIGNATURE_CERTIFICATE_KEY_USAGE`).
//! Warned only: no `KeyUsage`, an `ExtendedKeyUsage` without a document-signing purpose, a
//! self-issued certificate. Trust is **not** evaluated (G4): the summary says so.

use super::error::{
    invalid, BrokerError, SIGNATURE_CERTIFICATE_KEY_USAGE, SIGNATURE_CERTIFICATE_NOT_VALID_NOW,
};
use super::key::SignatureAlgorithm;
use const_oid::ObjectIdentifier;
use der::Decode;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::time::SystemTime;
use x509_cert::ext::pkix::{ExtendedKeyUsage, KeyUsage, KeyUsages};
use x509_cert::Certificate;

const MAX_DISPLAY_CHARS: usize = 256;

const ANY_EXTENDED_KEY_USAGE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37.0");
const EMAIL_PROTECTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.4");
const DOCUMENT_SIGNING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.36");
const ADOBE_AUTHENTIC_DOCUMENTS: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113583.1.1.5");
const MICROSOFT_DOCUMENT_SIGNING: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.3.6.1.4.1.311.10.3.12");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertificateWarning {
    NoKeyUsage,
    ExtendedKeyUsageNotForDocuments,
    SelfIssued,
}

/// What the UI shows before signing. Public data only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningCertificateSummary {
    pub subject: String,
    pub issuer: String,
    pub serial_hex: String,
    pub not_before: String,
    pub not_after: String,
    /// G2 report name, e.g. `RSA-PKCS1v15-2048`.
    pub algorithm: String,
    pub digest_algorithm: String,
    pub sha256_fingerprint: String,
    pub chain_certificate_count: u32,
    pub warnings: Vec<CertificateWarning>,
    /// Always false in G3: the summary is the signer's claim (G4 evaluates trust).
    pub trust_evaluated: bool,
}

fn trim(value: String) -> String {
    crate::signature_verification::limits::trim(&value, MAX_DISPLAY_CHARS)
}

/// Applies the policy at `now` and returns the summary.
pub fn evaluate(
    certificate_der: &[u8],
    chain_certificate_count: usize,
    algorithm: SignatureAlgorithm,
    now: SystemTime,
) -> Result<SigningCertificateSummary, BrokerError> {
    let certificate = Certificate::from_der(certificate_der)
        .map_err(|_| invalid("İmzalayan sertifikası okunamadı"))?;
    let tbs = certificate.tbs_certificate();
    let validity = tbs.validity();
    let now = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| invalid("Sistem saati okunamadı"))?;
    let not_before = validity.not_before.to_date_time().unix_duration();
    let not_after = validity.not_after.to_date_time().unix_duration();
    if now < not_before || now > not_after {
        return Err(BrokerError::new(
            SIGNATURE_CERTIFICATE_NOT_VALID_NOW,
            "İmzalayan sertifikası şu an geçerlilik süresi içinde değil",
        ));
    }

    let mut warnings = Vec::new();
    match tbs.get_extension::<KeyUsage>() {
        Ok(Some((_, usage))) => {
            if !usage.0.contains(KeyUsages::DigitalSignature)
                && !usage.0.contains(KeyUsages::NonRepudiation)
            {
                return Err(BrokerError::new(
                    SIGNATURE_CERTIFICATE_KEY_USAGE,
                    "Sertifikanın anahtar kullanımı imzalamaya izin vermiyor",
                ));
            }
        }
        Ok(None) => warnings.push(CertificateWarning::NoKeyUsage),
        Err(_) => return Err(invalid("Sertifikanın anahtar kullanımı okunamadı")),
    }
    match tbs.get_extension::<ExtendedKeyUsage>() {
        Ok(Some((_, usage))) => {
            let document_purpose = usage.0.iter().any(|oid| {
                [
                    ANY_EXTENDED_KEY_USAGE,
                    EMAIL_PROTECTION,
                    DOCUMENT_SIGNING,
                    ADOBE_AUTHENTIC_DOCUMENTS,
                    MICROSOFT_DOCUMENT_SIGNING,
                ]
                .contains(oid)
            });
            if !document_purpose {
                warnings.push(CertificateWarning::ExtendedKeyUsageNotForDocuments);
            }
        }
        Ok(None) => {}
        Err(_) => {
            return Err(invalid(
                "Sertifikanın genişletilmiş anahtar kullanımı okunamadı",
            ))
        }
    }
    if tbs.subject() == tbs.issuer() {
        warnings.push(CertificateWarning::SelfIssued);
    }

    Ok(SigningCertificateSummary {
        subject: trim(tbs.subject().to_string()),
        issuer: trim(tbs.issuer().to_string()),
        serial_hex: trim(crate::hex_lower(tbs.serial_number().as_bytes())),
        not_before: validity.not_before.to_string(),
        not_after: validity.not_after.to_string(),
        algorithm: algorithm.report_name(),
        digest_algorithm: algorithm.digest().name().to_string(),
        sha256_fingerprint: crate::hex_lower(sha2::Sha256::digest(certificate_der)),
        chain_certificate_count: u32::try_from(chain_certificate_count).unwrap_or(u32::MAX),
        warnings,
        trust_evaluated: false,
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;
    use crate::signing_broker::error::*;
    use crate::signing_broker::key::SigningKeyHandle;
    use crate::signing_broker::pkcs12::{decode, tests::fixture, tests::PASS};
    use crate::signing_broker::secret::Password;
    use std::time::{Duration, UNIX_EPOCH};

    /// 2026-11-29T00:00:00Z: inside 2026-01-01 … 2046-01-01.
    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_795_910_400)
    }

    fn summary_of(name: &str) -> Result<SigningCertificateSummary, BrokerError> {
        let handle =
            SigningKeyHandle::from_pkcs12(decode(&fixture(name), &Password::new(PASS.into()))?)?;
        let identity = handle.identity();
        evaluate(
            &identity.certificate_der,
            identity.chain_der.len(),
            identity.algorithm,
            now(),
        )
    }

    #[test]
    fn a_signing_certificate_is_summarised_without_trust_claims() {
        let summary = summary_of("rsa.p12").unwrap();
        assert!(summary.subject.contains("TEST ONLY Signer RSA"));
        assert!(summary.issuer.contains("TEST ONLY Intermediate CA"));
        assert_eq!(summary.algorithm, "RSA-PKCS1v15-2048");
        assert_eq!(summary.digest_algorithm, "SHA-256");
        assert_eq!(summary.chain_certificate_count, 2);
        assert!(summary.warnings.is_empty(), "{:?}", summary.warnings);
        assert!(!summary.trust_evaluated);
        assert_eq!(summary.sha256_fingerprint.len(), 64);
        assert_eq!(summary_of("p384.p12").unwrap().digest_algorithm, "SHA-384");
    }

    #[test]
    fn validity_and_key_usage_are_enforced() {
        assert_eq!(
            summary_of("expired.p12").err().map(|e| e.code),
            Some(SIGNATURE_CERTIFICATE_NOT_VALID_NOW)
        );
        assert_eq!(
            summary_of("not-yet-valid.p12").err().map(|e| e.code),
            Some(SIGNATURE_CERTIFICATE_NOT_VALID_NOW)
        );
        assert_eq!(
            summary_of("certsign-only.p12").err().map(|e| e.code),
            Some(SIGNATURE_CERTIFICATE_KEY_USAGE)
        );
        assert_eq!(
            summary_of("no-key-usage.p12").unwrap().warnings,
            vec![CertificateWarning::NoKeyUsage]
        );
    }
}
