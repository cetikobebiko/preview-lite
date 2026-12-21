//! Deterministic offline RFC 5280 X.509 certificate path building and validation
//! (Prompt 11 G4 / CAP-09).
//!
//! Pure Rust, zero network I/O, bounded depth & candidate count, loop detection by certificate
//! SHA-256 fingerprint, strict algorithm policy (rejects MD5, SHA-1, RSA < 2048), BasicConstraints
//! & `pathLenConstraint` enforcement, KeyUsage & ExtendedKeyUsage checks, and fail-closed unknown
//! critical extension handling.

use super::platform_store::{PlatformStoreStatus, TrustAnchor, TrustStoreSource};
use const_oid::ObjectIdentifier;
use der::asn1::Any;
use der::{Decode, Encode};
use ecdsa::signature::hazmat::PrehashVerifier;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use spki::SubjectPublicKeyInfoOwned;
use std::collections::HashSet;
use x509_cert::ext::pkix::{
    AuthorityKeyIdentifier, BasicConstraints, ExtendedKeyUsage, KeyUsage, KeyUsages,
    SubjectKeyIdentifier,
};
use x509_cert::Certificate;

// ---------------------------------------------------------------------------
// OIDs
// ---------------------------------------------------------------------------

const ID_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");
const ID_MD5: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.2.5");
const ID_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
const ID_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2");
const ID_SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.3");

const RSA_ENCRYPTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const MD2_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.2");
const MD5_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.4");
const SHA1_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.5");
const ID_MGF1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.8");
const RSASSA_PSS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10");
const SHA256_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
const SHA384_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12");
const SHA512_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13");

const EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const ECDSA_WITH_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.1");
const ECDSA_WITH_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
const ECDSA_WITH_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.3");
const ECDSA_WITH_SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.4");
const CURVE_P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
const CURVE_P384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");

// Standard X.509 v3 extension OIDs handled by this evaluator
const EXT_SUBJECT_KEY_IDENTIFIER: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.14");
const EXT_KEY_USAGE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.15");
const EXT_SUBJECT_ALT_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.17");
const EXT_BASIC_CONSTRAINTS: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.19");
const EXT_AUTHORITY_KEY_IDENTIFIER: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.35");
const EXT_EXTENDED_KEY_USAGE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37");

// Compatible document-signing EKU OIDs (aligned with `signing_broker::policy`)
const EKU_ANY: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37.0");
const EKU_EMAIL_PROTECTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.4");
const EKU_DOCUMENT_SIGNING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.36");
const EKU_ADOBE_AUTHENTIC_DOCUMENTS: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113583.1.1.5");
const EKU_MICROSOFT_DOCUMENT_SIGNING: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.3.6.1.4.1.311.10.3.12");
const EKU_TIME_STAMPING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.8");

/// Intended cryptographic purpose for leaf EKU evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrustPurpose {
    #[default]
    DocumentSigning,
    TimeStamping,
}

/// Maximum ASN.1 nesting depth for certificate DER pre-scan.
const MAX_CERT_DER_DEPTH: usize = 64;
/// Maximum ASN.1 elements for certificate DER pre-scan.
const MAX_CERT_DER_ELEMENTS: usize = 20_000;
/// Maximum DFS node expansions during path building (prevents graph explosion).
const MAX_PATH_BUILD_STEPS: usize = 128;
/// Maximum display length for subject DNs and reason strings.
const MAX_SUBJECT_DISPLAY_CHARS: usize = 256;
const MAX_REASON_CHARS: usize = 256;
const MAX_REASONS: usize = 32;

// ---------------------------------------------------------------------------
// Public model types
// ---------------------------------------------------------------------------

/// Clock reference used for X.509 certificate validity evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "unix_secs", rename_all = "snake_case")]
pub enum EvaluationTime {
    /// Current system time (seconds since UNIX_EPOCH).
    Now(u64),
    /// Cryptographically verified RFC 3161 trusted timestamp time (seconds since UNIX_EPOCH).
    TrustedTimestamp(u64),
    /// Advisory signer-claimed time (from `/M` or CMS `signing-time`).
    /// NEVER trusted: cannot turn an expired or untrusted certificate into `Trusted`.
    ClaimedSigningTime(u64),
}

/// Bounded resource and cryptographic policy limits for X.509 trust evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustPolicyLimits {
    /// Maximum total certificates in a chain (leaf + intermediates + anchor). Default: 10.
    pub max_chain_depth: usize,
    /// Maximum number of candidate intermediates inspected from CMS/DSS. Default: 32.
    pub max_intermediates: usize,
    /// Maximum byte length of any single certificate DER. Default: 64 KiB.
    pub max_cert_bytes: usize,
    /// Minimum allowed RSA modulus size in bits. Default: 2048.
    pub min_rsa_bits: usize,
    /// Maximum allowed RSA modulus size in bits. Default: 8192.
    pub max_rsa_bits: usize,
}

impl Default for TrustPolicyLimits {
    fn default() -> Self {
        Self {
            max_chain_depth: 10,
            max_intermediates: 32,
            max_cert_bytes: 64 * 1024,
            min_rsa_bits: 2048,
            max_rsa_bits: 8192,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustOverallStatus {
    Trusted,
    Untrusted,
    Indeterminate,
    NotChecked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustChainBuildStatus {
    Built,
    Incomplete,
    Loop,
    TooDeep,
    SignatureFailed,
    WeakAlgorithm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TrustAnchorStatus {
    TrustedRoot {
        store: TrustStoreSource,
        subject: String,
        fingerprint_sha256: String,
    },
    UntrustedRoot,
    SelfSignedUntrusted,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustValidityStatus {
    Within,
    Expired,
    NotYetValid,
    Indeterminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustKeyUsageStatus {
    Valid,
    Invalid,
    Indeterminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustEkuStatus {
    Compatible,
    NotPresent,
    Incompatible,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustPolicyStatus {
    Ok,
    BasicConstraintsViolation,
    PathLenViolation,
    UnsupportedCriticalExtension,
    NameConstraintViolation,
    InvalidExtension,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustRevocationStatus {
    /// Revocation checking is out of scope for G4 (handled in G5).
    NotChecked,
}

/// Structured, multi-dimensional, UI-safe offline trust evaluation result (G4 §1).
/// Never carries raw DER bytes or private data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustEvaluationDetail {
    pub overall_status: TrustOverallStatus,
    pub chain_status: TrustChainBuildStatus,
    pub anchor_status: TrustAnchorStatus,
    pub validity_status: TrustValidityStatus,
    pub key_usage_status: TrustKeyUsageStatus,
    pub eku_status: TrustEkuStatus,
    pub policy_status: TrustPolicyStatus,
    pub revocation_status: TrustRevocationStatus,
    pub evaluated_at: EvaluationTime,
    pub platform_store_status: PlatformStoreStatus,
    pub chain_subjects: Vec<String>,
    pub chain_fingerprints_sha256: Vec<String>,
    pub reasons: Vec<String>,
}

// ---------------------------------------------------------------------------
// Bounded iterative DER pre-scanner (hostile input protection)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DerScanError {
    Empty,
    Truncated,
    IndefiniteLength,
    TooDeep,
    TooManyElements,
}

/// Parses one ASN.1 DER TLV header at `pos`, returning `(header_len, content_len, constructed)`.
pub(crate) fn der_tlv_header(
    bytes: &[u8],
    pos: usize,
) -> Result<(usize, usize, bool), DerScanError> {
    let tag = *bytes.get(pos).ok_or(DerScanError::Truncated)?;
    let constructed = (tag & 0x20) != 0;
    let mut cursor = pos + 1;
    if (tag & 0x1f) == 0x1f {
        let mut count = 0usize;
        loop {
            let byte = *bytes.get(cursor).ok_or(DerScanError::Truncated)?;
            cursor += 1;
            count += 1;
            if count > 4 {
                return Err(DerScanError::Truncated);
            }
            if (byte & 0x80) == 0 {
                break;
            }
        }
    }
    let first = *bytes.get(cursor).ok_or(DerScanError::Truncated)?;
    cursor += 1;
    let length = if first < 0x80 {
        usize::from(first)
    } else if first == 0x80 {
        return Err(DerScanError::IndefiniteLength);
    } else {
        let count = usize::from(first & 0x7f);
        if count > 4 {
            return Err(DerScanError::Truncated);
        }
        let mut value = 0usize;
        for _ in 0..count {
            let byte = *bytes.get(cursor).ok_or(DerScanError::Truncated)?;
            cursor += 1;
            value = value.checked_mul(256).ok_or(DerScanError::Truncated)? | usize::from(byte);
        }
        value
    };
    Ok((cursor - pos, length, constructed))
}

/// Iterative DER tree pre-scan; returns the outer TLV end offset.
pub(crate) fn prescan_der(bytes: &[u8]) -> Result<usize, DerScanError> {
    if bytes.is_empty() {
        return Err(DerScanError::Empty);
    }
    let (outer_hdr, outer_len, _) = der_tlv_header(bytes, 0)?;
    let outer_end = outer_hdr
        .checked_add(outer_len)
        .filter(|end| *end <= bytes.len())
        .ok_or(DerScanError::Truncated)?;

    let mut stack: Vec<usize> = Vec::new();
    let mut pos = 0usize;
    let mut elements = 0usize;
    while pos < outer_end {
        while stack.last().is_some_and(|end| *end == pos) {
            stack.pop();
        }
        if pos >= outer_end {
            break;
        }
        elements += 1;
        if elements > MAX_CERT_DER_ELEMENTS {
            return Err(DerScanError::TooManyElements);
        }
        let (hdr_len, content_len, constructed) = der_tlv_header(bytes, pos)?;
        let content_start = pos.checked_add(hdr_len).ok_or(DerScanError::Truncated)?;
        let end = content_start
            .checked_add(content_len)
            .ok_or(DerScanError::Truncated)?;
        let parent_end = stack.last().copied().unwrap_or(outer_end);
        if end > parent_end {
            return Err(DerScanError::Truncated);
        }
        if constructed {
            stack.push(end);
            if stack.len() > MAX_CERT_DER_DEPTH {
                return Err(DerScanError::TooDeep);
            }
            pos = content_start;
        } else {
            pos = end;
        }
    }
    Ok(outer_end)
}

/// Extracts the exact raw DER slice of `tbsCertificate` (the first child of the outer
/// `Certificate` SEQUENCE) so signature verification hashes the exact bytes signed by the CA.
fn extract_raw_tbs_der(cert_der: &[u8]) -> Option<&[u8]> {
    if cert_der.first() != Some(&0x30) {
        return None;
    }
    let (outer_hdr, outer_len, true) = der_tlv_header(cert_der, 0).ok()? else {
        return None;
    };
    let outer_end = outer_hdr.checked_add(outer_len)?;
    if outer_end > cert_der.len() {
        return None;
    }
    let (tbs_hdr, tbs_len, true) = der_tlv_header(cert_der, outer_hdr).ok()? else {
        return None;
    };
    let tbs_end = outer_hdr.checked_add(tbs_hdr)?.checked_add(tbs_len)?;
    if tbs_end > outer_end {
        return None;
    }
    Some(&cert_der[outer_hdr..tbs_end])
}

// ---------------------------------------------------------------------------
// Cryptographic public key & signature verification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CertHashAlg {
    Sha256,
    Sha384,
    Sha512,
}

impl CertHashAlg {
    fn hash(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha256 => sha2::Sha256::digest(data).to_vec(),
            Self::Sha384 => sha2::Sha384::digest(data).to_vec(),
            Self::Sha512 => sha2::Sha512::digest(data).to_vec(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CertSigVerifyError {
    WeakAlgorithm(String),
    SignatureFailed(String),
}

fn rsa_modulus_bits(key_bits: &[u8]) -> Option<usize> {
    let key = rsa::pkcs1::RsaPublicKeyRef::try_from(key_bits).ok()?;
    let modulus = key.modulus.as_bytes();
    let first = modulus.iter().position(|byte| *byte != 0)?;
    let significant = &modulus[first..];
    Some(significant.len() * 8 - significant[0].leading_zeros() as usize)
}

/// Validates that a certificate's SubjectPublicKeyInfo meets minimum cryptographic policy
/// (RSA >= `limits.min_rsa_bits` and <= `limits.max_rsa_bits`, or ECDSA P-256 / P-384).
pub(crate) fn check_public_key_strength(
    spki: &SubjectPublicKeyInfoOwned,
    limits: &TrustPolicyLimits,
) -> Result<(), String> {
    if spki.algorithm.oid == RSA_ENCRYPTION {
        let Some(bits) = rsa_modulus_bits(spki.subject_public_key.raw_bytes()) else {
            return Err("malformed RSA public key".into());
        };
        if bits < limits.min_rsa_bits {
            return Err(format!(
                "RSA key size {bits} bits is below minimum {} bits",
                limits.min_rsa_bits
            ));
        }
        if bits > limits.max_rsa_bits {
            return Err(format!(
                "RSA key size {bits} bits exceeds maximum {} bits",
                limits.max_rsa_bits
            ));
        }
        let spki_der = spki
            .to_der()
            .map_err(|_| "failed to encode RSA SPKI".to_string())?;
        <rsa::PublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_der(&spki_der)
            .map_err(|_| "invalid RSA public key".to_string())?;
        return Ok(());
    }
    if spki.algorithm.oid == EC_PUBLIC_KEY {
        let curve = spki
            .algorithm
            .parameters
            .as_ref()
            .and_then(|p| p.decode_as::<ObjectIdentifier>().ok());
        let raw = spki.subject_public_key.raw_bytes();
        match curve {
            Some(c) if c == CURVE_P256 => {
                ecdsa::VerifyingKey::<p256::NistP256>::from_sec1_bytes(raw)
                    .map_err(|_| "invalid ECDSA P-256 public key".to_string())?;
                return Ok(());
            }
            Some(c) if c == CURVE_P384 => {
                ecdsa::VerifyingKey::<p384::NistP384>::from_sec1_bytes(raw)
                    .map_err(|_| "invalid ECDSA P-384 public key".to_string())?;
                return Ok(());
            }
            Some(c) => return Err(format!("unsupported EC curve OID {c}")),
            None => return Err("missing EC curve parameter".into()),
        }
    }
    Err(format!(
        "unsupported public key algorithm OID {}",
        spki.algorithm.oid
    ))
}

fn parse_pss_params(parameters: Option<&Any>) -> Result<(CertHashAlg, usize), CertSigVerifyError> {
    let encoded = match parameters {
        Some(any) => any.to_der().map_err(|_| {
            CertSigVerifyError::SignatureFailed("malformed RSA-PSS parameters".into())
        })?,
        None => {
            // Default RSASSA-PSS parameters use SHA-1 (RFC 4055 §3.1), which is weak/disallowed.
            return Err(CertSigVerifyError::WeakAlgorithm(
                "RSA-PSS default hash algorithm is SHA-1".into(),
            ));
        }
    };
    let params: rsa::pkcs1::RsaPssParams<Any> =
        rsa::pkcs1::RsaPssParams::try_from(encoded.as_slice()).map_err(|_| {
            CertSigVerifyError::SignatureFailed("invalid RSA-PSS parameters".into())
        })?;
    let hash_oid = params.hash.oid;
    let hash_alg = match hash_oid {
        o if o == ID_SHA256 => CertHashAlg::Sha256,
        o if o == ID_SHA384 => CertHashAlg::Sha384,
        o if o == ID_SHA512 => CertHashAlg::Sha512,
        o if o == ID_SHA1 || o == ID_MD5 => {
            return Err(CertSigVerifyError::WeakAlgorithm(format!(
                "RSA-PSS uses disallowed hash algorithm {o}"
            )));
        }
        other => {
            return Err(CertSigVerifyError::SignatureFailed(format!(
                "RSA-PSS uses unsupported hash algorithm {other}"
            )));
        }
    };
    if params.mask_gen.oid != ID_MGF1 {
        return Err(CertSigVerifyError::SignatureFailed(
            "RSA-PSS mask generation function is not MGF1".into(),
        ));
    }
    let mgf_hash = params
        .mask_gen
        .parameters
        .as_ref()
        .map(|alg| alg.oid)
        .unwrap_or(ID_SHA1);
    if mgf_hash == ID_SHA1 || mgf_hash == ID_MD5 {
        return Err(CertSigVerifyError::WeakAlgorithm(format!(
            "RSA-PSS MGF1 uses disallowed hash algorithm {mgf_hash}"
        )));
    }
    if mgf_hash != hash_oid {
        return Err(CertSigVerifyError::SignatureFailed(
            "RSA-PSS MGF1 hash does not match signature hash".into(),
        ));
    }
    if params.trailer_field != rsa::pkcs1::TrailerField::BC {
        return Err(CertSigVerifyError::SignatureFailed(
            "RSA-PSS unsupported trailer field".into(),
        ));
    }
    Ok((hash_alg, usize::from(params.salt_len)))
}

/// Cryptographically verifies `child`'s X.509 certificate signature using `issuer`'s public key.
fn verify_cert_signature(
    child: &ParsedCert,
    issuer: &ParsedCert,
    limits: &TrustPolicyLimits,
) -> Result<(), CertSigVerifyError> {
    // RFC 5280 §4.1.1.2: tbsCertificate.signature MUST equal outer signatureAlgorithm.
    if child.cert.tbs_certificate().signature() != child.cert.signature_algorithm() {
        return Err(CertSigVerifyError::SignatureFailed(
            "certificate TBS signatureAlgorithm mismatches outer signatureAlgorithm".into(),
        ));
    }

    let sig_alg = child.cert.signature_algorithm();
    let oid = sig_alg.oid;

    // Explicitly reject weak signature algorithms before touching keys.
    if oid == MD2_WITH_RSA || oid == MD5_WITH_RSA || oid == SHA1_WITH_RSA || oid == ECDSA_WITH_SHA1
    {
        return Err(CertSigVerifyError::WeakAlgorithm(format!(
            "weak/disallowed certificate signature algorithm {oid}"
        )));
    }

    let issuer_spki = issuer.cert.tbs_certificate().subject_public_key_info();
    if let Err(reason) = check_public_key_strength(issuer_spki, limits) {
        if reason.contains("below minimum") {
            return Err(CertSigVerifyError::WeakAlgorithm(reason));
        }
        return Err(CertSigVerifyError::SignatureFailed(reason));
    }

    if child.cert.signature().unused_bits() != 0 {
        return Err(CertSigVerifyError::SignatureFailed(
            "certificate signature BIT STRING has non-zero unused bits".into(),
        ));
    }
    let sig_bytes = child.cert.signature().raw_bytes();
    let Some(tbs_bytes) = extract_raw_tbs_der(&child.der) else {
        return Err(CertSigVerifyError::SignatureFailed(
            "failed to extract raw tbsCertificate DER".into(),
        ));
    };

    if oid == SHA256_WITH_RSA || oid == SHA384_WITH_RSA || oid == SHA512_WITH_RSA {
        if issuer_spki.algorithm.oid != RSA_ENCRYPTION {
            return Err(CertSigVerifyError::SignatureFailed(
                "RSA signature algorithm with non-RSA issuer key".into(),
            ));
        }
        let hash_alg = if oid == SHA256_WITH_RSA {
            CertHashAlg::Sha256
        } else if oid == SHA384_WITH_RSA {
            CertHashAlg::Sha384
        } else {
            CertHashAlg::Sha512
        };
        let spki_der = issuer_spki.to_der().map_err(|_| {
            CertSigVerifyError::SignatureFailed("failed to encode issuer SPKI".into())
        })?;
        let key = <rsa::PublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_der(&spki_der)
            .map_err(|_| {
            CertSigVerifyError::SignatureFailed("invalid issuer RSA public key".into())
        })?;
        let sig = rsa::pkcs1v15::Signature::try_from(sig_bytes).map_err(|_| {
            CertSigVerifyError::SignatureFailed("malformed RSA PKCS#1 v1.5 signature".into())
        })?;
        let digest = hash_alg.hash(tbs_bytes);
        let ok =
            match hash_alg {
                CertHashAlg::Sha256 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha256>::new(key)
                    .verify_prehash(&digest, &sig),
                CertHashAlg::Sha384 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha384>::new(key)
                    .verify_prehash(&digest, &sig),
                CertHashAlg::Sha512 => rsa::pkcs1v15::VerifyingKey::<sha2::Sha512>::new(key)
                    .verify_prehash(&digest, &sig),
            };
        return ok.map_err(|_| {
            CertSigVerifyError::SignatureFailed(
                "RSA PKCS#1 v1.5 certificate signature invalid".into(),
            )
        });
    }

    if oid == RSASSA_PSS {
        if issuer_spki.algorithm.oid != RSA_ENCRYPTION {
            return Err(CertSigVerifyError::SignatureFailed(
                "RSA-PSS signature algorithm with non-RSA issuer key".into(),
            ));
        }
        let (hash_alg, salt_len) = parse_pss_params(sig_alg.parameters.as_ref())?;
        let spki_der = issuer_spki.to_der().map_err(|_| {
            CertSigVerifyError::SignatureFailed("failed to encode issuer SPKI".into())
        })?;
        let key = <rsa::PublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_der(&spki_der)
            .map_err(|_| {
            CertSigVerifyError::SignatureFailed("invalid issuer RSA public key".into())
        })?;
        let sig = rsa::pss::Signature::try_from(sig_bytes).map_err(|_| {
            CertSigVerifyError::SignatureFailed("malformed RSA-PSS signature".into())
        })?;
        let digest = hash_alg.hash(tbs_bytes);
        let ok = match hash_alg {
            CertHashAlg::Sha256 => {
                rsa::pss::VerifyingKey::<sha2::Sha256>::new_with_salt_len(key, salt_len)
                    .verify_prehash(&digest, &sig)
            }
            CertHashAlg::Sha384 => {
                rsa::pss::VerifyingKey::<sha2::Sha384>::new_with_salt_len(key, salt_len)
                    .verify_prehash(&digest, &sig)
            }
            CertHashAlg::Sha512 => {
                rsa::pss::VerifyingKey::<sha2::Sha512>::new_with_salt_len(key, salt_len)
                    .verify_prehash(&digest, &sig)
            }
        };
        return ok.map_err(|_| {
            CertSigVerifyError::SignatureFailed("RSA-PSS certificate signature invalid".into())
        });
    }

    if oid == ECDSA_WITH_SHA256 || oid == ECDSA_WITH_SHA384 || oid == ECDSA_WITH_SHA512 {
        if issuer_spki.algorithm.oid != EC_PUBLIC_KEY {
            return Err(CertSigVerifyError::SignatureFailed(
                "ECDSA signature algorithm with non-EC issuer key".into(),
            ));
        }
        let hash_alg = if oid == ECDSA_WITH_SHA256 {
            CertHashAlg::Sha256
        } else if oid == ECDSA_WITH_SHA384 {
            CertHashAlg::Sha384
        } else {
            CertHashAlg::Sha512
        };
        let curve = issuer_spki
            .algorithm
            .parameters
            .as_ref()
            .and_then(|p| p.decode_as::<ObjectIdentifier>().ok());
        let raw_point = issuer_spki.subject_public_key.raw_bytes();
        let digest = hash_alg.hash(tbs_bytes);
        return match curve {
            Some(c) if c == CURVE_P256 => {
                let key = ecdsa::VerifyingKey::<p256::NistP256>::from_sec1_bytes(raw_point)
                    .map_err(|_| {
                        CertSigVerifyError::SignatureFailed("invalid P-256 issuer key".into())
                    })?;
                let sig = ecdsa::der::Signature::<p256::NistP256>::from_bytes(sig_bytes).map_err(
                    |_| {
                        CertSigVerifyError::SignatureFailed(
                            "malformed ECDSA P-256 signature".into(),
                        )
                    },
                )?;
                key.verify_prehash(&digest, &sig).map_err(|_| {
                    CertSigVerifyError::SignatureFailed(
                        "ECDSA P-256 certificate signature invalid".into(),
                    )
                })
            }
            Some(c) if c == CURVE_P384 => {
                let key = ecdsa::VerifyingKey::<p384::NistP384>::from_sec1_bytes(raw_point)
                    .map_err(|_| {
                        CertSigVerifyError::SignatureFailed("invalid P-384 issuer key".into())
                    })?;
                let sig = ecdsa::der::Signature::<p384::NistP384>::from_bytes(sig_bytes).map_err(
                    |_| {
                        CertSigVerifyError::SignatureFailed(
                            "malformed ECDSA P-384 signature".into(),
                        )
                    },
                )?;
                key.verify_prehash(&digest, &sig).map_err(|_| {
                    CertSigVerifyError::SignatureFailed(
                        "ECDSA P-384 certificate signature invalid".into(),
                    )
                })
            }
            _ => Err(CertSigVerifyError::SignatureFailed(
                "unsupported ECDSA issuer curve".into(),
            )),
        };
    }

    Err(CertSigVerifyError::SignatureFailed(format!(
        "unsupported certificate signature algorithm {oid}"
    )))
}

// ---------------------------------------------------------------------------
// Internal parsed certificate wrapper & candidate matching
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ParsedCert {
    cert: Certificate,
    der: Vec<u8>,
    fingerprint_sha256: String,
    subject_display: String,
    ski: Option<Vec<u8>>,
    aki_key_id: Option<Vec<u8>>,
    aki_serial: Option<Vec<u8>>,
    anchor_source: Option<TrustStoreSource>,
}

impl ParsedCert {
    fn parse(
        der: &[u8],
        max_bytes: usize,
        anchor_source: Option<TrustStoreSource>,
    ) -> Result<Self, String> {
        if der.is_empty() {
            return Err("empty certificate DER".into());
        }
        if der.len() > max_bytes {
            return Err(format!("certificate exceeds max size ({max_bytes} bytes)"));
        }
        let outer_end = prescan_der(der).map_err(|e| format!("DER pre-scan failed: {e:?}"))?;
        if outer_end != der.len() {
            return Err("trailing bytes after certificate DER".into());
        }
        let cert = Certificate::from_der(der)
            .map_err(|_| "failed to decode X.509 certificate".to_string())?;
        let tbs = cert.tbs_certificate();
        let fingerprint_sha256 = crate::hex_lower(sha2::Sha256::digest(der));
        let subject_display = crate::signature_verification::limits::trim(
            &tbs.subject().to_string(),
            MAX_SUBJECT_DISPLAY_CHARS,
        );
        let ski = tbs
            .get_extension::<SubjectKeyIdentifier>()
            .ok()
            .flatten()
            .map(|(_, ext)| ext.0.as_bytes().to_vec());
        let (aki_key_id, aki_serial) = match tbs.get_extension::<AuthorityKeyIdentifier>() {
            Ok(Some((_, aki))) => (
                aki.key_identifier.map(|o| o.as_bytes().to_vec()),
                aki.authority_cert_serial_number
                    .map(|s| s.as_bytes().to_vec()),
            ),
            _ => (None, None),
        };
        Ok(Self {
            cert,
            der: der.to_vec(),
            fingerprint_sha256,
            subject_display,
            ski,
            aki_key_id,
            aki_serial,
            anchor_source,
        })
    }

    fn is_self_issued(&self) -> bool {
        let tbs = self.cert.tbs_certificate();
        tbs.subject() == tbs.issuer()
    }
}

/// Checks whether `candidate` can be the issuer of `child` by DN + AKI/SKI matching.
/// Returns `Some(priority)` where higher priority prefers explicit AKI==SKI matches.
fn issuer_match_priority(child: &ParsedCert, candidate: &ParsedCert) -> Option<u8> {
    if child.cert.tbs_certificate().issuer() != candidate.cert.tbs_certificate().subject() {
        return None;
    }
    if let Some(expected_serial) = &child.aki_serial {
        if candidate.cert.tbs_certificate().serial_number().as_bytes() != expected_serial.as_slice()
        {
            return None;
        }
    }
    match (&child.aki_key_id, &candidate.ski) {
        (Some(aki), Some(ski)) => {
            if aki == ski {
                Some(2)
            } else {
                None
            }
        }
        _ => Some(1),
    }
}

// ---------------------------------------------------------------------------
// Path builder (bounded DFS with loop & depth detection)
// ---------------------------------------------------------------------------

enum PathBuildResult {
    Trusted {
        /// `[leaf, intermediate_1, ..., anchor]`
        chain: Vec<ParsedCert>,
        store: TrustStoreSource,
    },
    UntrustedRoot {
        /// `[leaf, intermediate_1, ..., self_signed_root]`
        chain: Vec<ParsedCert>,
    },
    SelfSignedUntrusted {
        leaf: Box<ParsedCert>,
        sig_error: Option<CertSigVerifyError>,
    },
    Failed {
        chain_status: TrustChainBuildStatus,
        partial_chain: Vec<ParsedCert>,
        reason: String,
    },
}

struct BuildFailureTracker {
    best_status: TrustChainBuildStatus,
    best_reason: String,
    best_chain: Vec<ParsedCert>,
    steps: usize,
}

impl BuildFailureTracker {
    fn new(leaf: &ParsedCert) -> Self {
        Self {
            best_status: TrustChainBuildStatus::Incomplete,
            best_reason: "Issuer certificate not found in CMS/DSS or trust store".into(),
            best_chain: vec![leaf.clone()],
            steps: 0,
        }
    }

    fn priority(status: TrustChainBuildStatus) -> u8 {
        match status {
            TrustChainBuildStatus::Incomplete => 1,
            TrustChainBuildStatus::TooDeep => 2,
            TrustChainBuildStatus::Loop => 3,
            TrustChainBuildStatus::SignatureFailed => 4,
            TrustChainBuildStatus::WeakAlgorithm => 5,
            TrustChainBuildStatus::Built => 6,
        }
    }

    fn record(
        &mut self,
        status: TrustChainBuildStatus,
        chain: &[ParsedCert],
        reason: impl Into<String>,
    ) {
        let new_prio = Self::priority(status);
        let cur_prio = Self::priority(self.best_status);
        if new_prio > cur_prio || (new_prio == cur_prio && chain.len() > self.best_chain.len()) {
            self.best_status = status;
            self.best_reason = reason.into();
            self.best_chain = chain.to_vec();
        }
    }
}

fn build_path(
    leaf: ParsedCert,
    intermediates: &[ParsedCert],
    anchors: &[ParsedCert],
    limits: &TrustPolicyLimits,
) -> PathBuildResult {
    let max_depth = limits.max_chain_depth.max(1);

    // 1. Direct trust anchor match (leaf itself is in the trust store).
    if let Some(anchor) = anchors
        .iter()
        .find(|a| a.fingerprint_sha256 == leaf.fingerprint_sha256)
    {
        return PathBuildResult::Trusted {
            chain: vec![leaf],
            store: anchor.anchor_source.unwrap_or(TrustStoreSource::UserCustom),
        };
    }

    // 2. Self-issued leaf not in trust anchors -> SelfSignedUntrusted.
    if leaf.is_self_issued() {
        let sig_error = verify_cert_signature(&leaf, &leaf, limits).err();
        return PathBuildResult::SelfSignedUntrusted {
            leaf: Box::new(leaf),
            sig_error,
        };
    }

    let mut tracker = BuildFailureTracker::new(&leaf);
    let mut untrusted_root_chain: Option<Vec<ParsedCert>> = None;
    let mut path = vec![leaf];
    let mut visited = HashSet::new();
    visited.insert(path[0].fingerprint_sha256.clone());

    if let Some((trusted_chain, store)) = dfs_build(
        &mut path,
        &mut visited,
        intermediates,
        anchors,
        limits,
        max_depth,
        &mut tracker,
        &mut untrusted_root_chain,
    ) {
        return PathBuildResult::Trusted {
            chain: trusted_chain,
            store,
        };
    }

    // If a definite cryptographic error (WeakAlgorithm / SignatureFailed) occurred on a candidate
    // issuer and we never built a valid chain to any root, report that failure rather than hiding it.
    if matches!(
        tracker.best_status,
        TrustChainBuildStatus::WeakAlgorithm | TrustChainBuildStatus::SignatureFailed
    ) && untrusted_root_chain.is_none()
    {
        return PathBuildResult::Failed {
            chain_status: tracker.best_status,
            partial_chain: tracker.best_chain,
            reason: tracker.best_reason,
        };
    }

    if let Some(chain) = untrusted_root_chain {
        return PathBuildResult::UntrustedRoot { chain };
    }

    PathBuildResult::Failed {
        chain_status: tracker.best_status,
        partial_chain: tracker.best_chain,
        reason: tracker.best_reason,
    }
}

#[allow(clippy::too_many_arguments)]
fn dfs_build(
    path: &mut Vec<ParsedCert>,
    visited: &mut HashSet<String>,
    intermediates: &[ParsedCert],
    anchors: &[ParsedCert],
    limits: &TrustPolicyLimits,
    max_depth: usize,
    tracker: &mut BuildFailureTracker,
    untrusted_root_chain: &mut Option<Vec<ParsedCert>>,
) -> Option<(Vec<ParsedCert>, TrustStoreSource)> {
    tracker.steps += 1;
    if tracker.steps > MAX_PATH_BUILD_STEPS {
        return None;
    }

    let current = path.last()?.clone();

    // First try trust anchors matching `current`'s issuer (prioritizing AKI==SKI).
    let mut anchor_candidates: Vec<(u8, &ParsedCert)> = anchors
        .iter()
        .filter_map(|anchor| issuer_match_priority(&current, anchor).map(|prio| (prio, anchor)))
        .collect();
    anchor_candidates.sort_by_key(|b| std::cmp::Reverse(b.0));

    for (_, anchor) in anchor_candidates {
        if path.len() + 1 > max_depth {
            tracker.record(
                TrustChainBuildStatus::TooDeep,
                path,
                format!("Certificate chain exceeds maximum depth ({max_depth})"),
            );
            continue;
        }
        match verify_cert_signature(&current, anchor, limits) {
            Ok(()) => {
                let mut complete = path.clone();
                complete.push(anchor.clone());
                let store = anchor.anchor_source.unwrap_or(TrustStoreSource::UserCustom);
                return Some((complete, store));
            }
            Err(CertSigVerifyError::WeakAlgorithm(msg)) => {
                tracker.record(TrustChainBuildStatus::WeakAlgorithm, path, msg);
            }
            Err(CertSigVerifyError::SignatureFailed(msg)) => {
                tracker.record(TrustChainBuildStatus::SignatureFailed, path, msg);
            }
        }
    }

    // Next try intermediate certificates (prioritizing AKI==SKI).
    let mut int_candidates: Vec<(u8, &ParsedCert)> = intermediates
        .iter()
        .filter_map(|cand| issuer_match_priority(&current, cand).map(|prio| (prio, cand)))
        .collect();
    int_candidates.sort_by_key(|b| std::cmp::Reverse(b.0));

    for (_, cand) in int_candidates {
        // Check if this candidate itself is directly in trust_anchors (e.g., CMS embedded the root
        // and the root is ALSO in the trust store, though step above already checked anchors).
        if visited.contains(&cand.fingerprint_sha256) {
            tracker.record(
                TrustChainBuildStatus::Loop,
                path,
                format!(
                    "Certificate chain loop detected at {}",
                    cand.subject_display
                ),
            );
            continue;
        }

        if path.len() + 1 > max_depth {
            tracker.record(
                TrustChainBuildStatus::TooDeep,
                path,
                format!("Certificate chain exceeds maximum depth ({max_depth})"),
            );
            continue;
        }

        match verify_cert_signature(&current, cand, limits) {
            Ok(()) => {}
            Err(CertSigVerifyError::WeakAlgorithm(msg)) => {
                tracker.record(TrustChainBuildStatus::WeakAlgorithm, path, msg);
                continue;
            }
            Err(CertSigVerifyError::SignatureFailed(msg)) => {
                tracker.record(TrustChainBuildStatus::SignatureFailed, path, msg);
                continue;
            }
        }

        // If the candidate is a self-issued root included in CMS/DSS but NOT in trust_anchors,
        // verify its self-signature and record an untrusted-root chain instead of looping.
        if cand.is_self_issued() {
            match verify_cert_signature(cand, cand, limits) {
                Ok(()) => {
                    if untrusted_root_chain.is_none() {
                        let mut complete = path.clone();
                        complete.push(cand.clone());
                        *untrusted_root_chain = Some(complete);
                    }
                }
                Err(CertSigVerifyError::WeakAlgorithm(msg)) => {
                    tracker.record(TrustChainBuildStatus::WeakAlgorithm, path, msg);
                }
                Err(CertSigVerifyError::SignatureFailed(msg)) => {
                    tracker.record(TrustChainBuildStatus::SignatureFailed, path, msg);
                }
            }
            continue;
        }

        path.push(cand.clone());
        visited.insert(cand.fingerprint_sha256.clone());

        if let Some(found) = dfs_build(
            path,
            visited,
            intermediates,
            anchors,
            limits,
            max_depth,
            tracker,
            untrusted_root_chain,
        ) {
            return Some(found);
        }

        visited.remove(&cand.fingerprint_sha256);
        path.pop();
    }

    None
}

// ---------------------------------------------------------------------------
// RFC 5280 validation checks on the assembled chain
// ---------------------------------------------------------------------------

fn push_reason(reasons: &mut Vec<String>, msg: impl Into<String>) {
    if reasons.len() < MAX_REASONS {
        reasons.push(crate::signature_verification::limits::trim(
            &msg.into(),
            MAX_REASON_CHARS,
        ));
    }
}

fn check_validity_window(
    chain: &[ParsedCert],
    eval_time: EvaluationTime,
    reasons: &mut Vec<String>,
) -> TrustValidityStatus {
    let (unix_secs, is_advisory) = match eval_time {
        EvaluationTime::Now(t) | EvaluationTime::TrustedTimestamp(t) => (t, false),
        EvaluationTime::ClaimedSigningTime(t) => (t, true),
    };

    let mut any_expired = false;
    let mut any_not_yet_valid = false;
    let mut any_invalid_window = false;

    for (idx, item) in chain.iter().enumerate() {
        let validity = item.cert.tbs_certificate().validity();
        let not_before = validity.not_before.to_date_time().unix_duration().as_secs();
        let not_after = validity.not_after.to_date_time().unix_duration().as_secs();
        let role = if idx == 0 {
            "Signer certificate"
        } else if idx + 1 == chain.len() {
            "Root certificate"
        } else {
            "Intermediate CA certificate"
        };
        if not_before > not_after {
            any_invalid_window = true;
            push_reason(
                reasons,
                format!(
                    "{role} ({}) has inverted validity window",
                    item.subject_display
                ),
            );
            continue;
        }
        if unix_secs > not_after {
            any_expired = true;
            push_reason(
                reasons,
                format!(
                    "{role} ({}) expired at {}",
                    item.subject_display, validity.not_after
                ),
            );
        } else if unix_secs < not_before {
            any_not_yet_valid = true;
            push_reason(
                reasons,
                format!(
                    "{role} ({}) is not valid before {}",
                    item.subject_display, validity.not_before
                ),
            );
        }
    }

    if any_invalid_window {
        return TrustValidityStatus::Indeterminate;
    }
    if any_expired {
        return TrustValidityStatus::Expired;
    }
    if any_not_yet_valid {
        return TrustValidityStatus::NotYetValid;
    }
    if is_advisory {
        push_reason(
            reasons,
            "Claimed signing time is unverified and cannot establish certificate validity",
        );
        return TrustValidityStatus::Indeterminate;
    }
    TrustValidityStatus::Within
}

/// Returns `true` ONLY for X.509 v3 extensions actually handled by this evaluator.
/// Per RFC 5280 §4.2, any critical extension we do not enforce (including critical
/// `certificatePolicies`, `cRLDistributionPoints`, `authorityInfoAccess`, `qcStatements`,
/// `nameConstraints`, or unknown OIDs) MUST fail closed.
fn is_supported_critical_extension(oid: &ObjectIdentifier) -> bool {
    *oid == EXT_BASIC_CONSTRAINTS
        || *oid == EXT_KEY_USAGE
        || *oid == EXT_EXTENDED_KEY_USAGE
        || *oid == EXT_SUBJECT_KEY_IDENTIFIER
        || *oid == EXT_AUTHORITY_KEY_IDENTIFIER
        || *oid == EXT_SUBJECT_ALT_NAME
}

fn check_critical_extensions(
    chain: &[ParsedCert],
    reasons: &mut Vec<String>,
) -> Option<TrustPolicyStatus> {
    for item in chain {
        if let Some(extensions) = item.cert.tbs_certificate().extensions() {
            for ext in extensions.iter() {
                if ext.critical && !is_supported_critical_extension(&ext.extn_id) {
                    push_reason(
                        reasons,
                        format!(
                            "Unsupported critical extension {} in {}",
                            ext.extn_id, item.subject_display
                        ),
                    );
                    return Some(TrustPolicyStatus::UnsupportedCriticalExtension);
                }
            }
        }
    }
    None
}

/// Validates BasicConstraints (`cA=true`) and RFC 5280 §6.1.4(m) `pathLenConstraint`
/// on every CA certificate in the chain (`chain[1..]`, ordered leaf -> ... -> root).
fn check_basic_constraints_and_path_len(
    chain: &[ParsedCert],
    is_trusted_anchor_tail: bool,
    reasons: &mut Vec<String>,
) -> Option<TrustPolicyStatus> {
    if chain.len() <= 1 {
        return None;
    }

    // Walk from leaf-parent up to root (`idx = 1..chain.len()`).
    // For certificate at index `idx`, the certificates below it toward the leaf are `chain[1..idx]`
    // (intermediates between `chain[idx]` and the leaf `chain[0]`).
    // RFC 5280 §6.1.4(l)-(m): count non-self-issued intermediate CA certs below `chain[idx]`.
    for idx in 1..chain.len() {
        let ca = &chain[idx];
        let is_root_anchor = is_trusted_anchor_tail && idx + 1 == chain.len();
        let tbs = ca.cert.tbs_certificate();

        match tbs.get_extension::<BasicConstraints>() {
            Ok(Some((_, bc))) => {
                if !bc.ca {
                    push_reason(
                        reasons,
                        format!(
                            "CA certificate ({}) has BasicConstraints cA=false",
                            ca.subject_display
                        ),
                    );
                    return Some(TrustPolicyStatus::BasicConstraintsViolation);
                }
                if let Some(path_len) = bc.path_len_constraint {
                    let non_self_issued_below = chain[1..idx]
                        .iter()
                        .filter(|intermediate| !intermediate.is_self_issued())
                        .count();
                    if non_self_issued_below > usize::from(path_len) {
                        push_reason(
                            reasons,
                            format!(
                                "CA certificate ({}) pathLenConstraint={} exceeded ({} intermediate CAs below)",
                                ca.subject_display, path_len, non_self_issued_below
                            ),
                        );
                        return Some(TrustPolicyStatus::PathLenViolation);
                    }
                }
            }
            Ok(None) => {
                // Intermediate CAs MUST carry BasicConstraints with cA=true.
                // V3 roots MUST also carry BasicConstraints; legacy v1 roots have no extensions.
                let is_v1_root = is_root_anchor
                    && tbs.version() == x509_cert::certificate::Version::V1
                    && tbs.extensions().is_none();
                if !is_v1_root {
                    push_reason(
                        reasons,
                        format!(
                            "CA certificate ({}) is missing BasicConstraints extension",
                            ca.subject_display
                        ),
                    );
                    return Some(TrustPolicyStatus::BasicConstraintsViolation);
                }
            }
            Err(_) => {
                push_reason(
                    reasons,
                    format!(
                        "CA certificate ({}) has malformed BasicConstraints extension",
                        ca.subject_display
                    ),
                );
                return Some(TrustPolicyStatus::InvalidExtension);
            }
        }
    }

    None
}

fn check_key_usage_and_eku(
    chain: &[ParsedCert],
    is_trusted_anchor_tail: bool,
    purpose: TrustPurpose,
    reasons: &mut Vec<String>,
) -> (TrustKeyUsageStatus, TrustEkuStatus) {
    let Some(leaf) = chain.first() else {
        return (TrustKeyUsageStatus::Indeterminate, TrustEkuStatus::Invalid);
    };

    let mut ku_status = TrustKeyUsageStatus::Valid;

    // 1. Leaf KeyUsage: if present, must allow digitalSignature or nonRepudiation (contentCommitment).
    match leaf.cert.tbs_certificate().get_extension::<KeyUsage>() {
        Ok(Some((_, ku))) => {
            if !ku.0.contains(KeyUsages::DigitalSignature)
                && !ku.0.contains(KeyUsages::NonRepudiation)
            {
                ku_status = TrustKeyUsageStatus::Invalid;
                push_reason(
                    reasons,
                    "Signer certificate KeyUsage lacks digitalSignature and nonRepudiation",
                );
            }
        }
        Ok(None) => {}
        Err(_) => {
            ku_status = TrustKeyUsageStatus::Invalid;
            push_reason(
                reasons,
                "Signer certificate has malformed KeyUsage extension",
            );
        }
    }

    // 2. CA KeyUsage: intermediate CAs must have keyCertSign; trust anchor roots with KeyUsage
    //    present must also have keyCertSign.
    for (idx, ca) in chain.iter().enumerate().skip(1) {
        let is_root_anchor = is_trusted_anchor_tail && idx + 1 == chain.len();
        match ca.cert.tbs_certificate().get_extension::<KeyUsage>() {
            Ok(Some((_, ku))) => {
                if !ku.0.contains(KeyUsages::KeyCertSign) {
                    ku_status = TrustKeyUsageStatus::Invalid;
                    push_reason(
                        reasons,
                        format!(
                            "CA certificate ({}) KeyUsage lacks keyCertSign",
                            ca.subject_display
                        ),
                    );
                }
            }
            Ok(None) => {
                if !is_root_anchor {
                    ku_status = TrustKeyUsageStatus::Invalid;
                    push_reason(
                        reasons,
                        format!(
                            "Intermediate CA certificate ({}) is missing KeyUsage keyCertSign",
                            ca.subject_display
                        ),
                    );
                }
            }
            Err(_) => {
                ku_status = TrustKeyUsageStatus::Invalid;
                push_reason(
                    reasons,
                    format!(
                        "CA certificate ({}) has malformed KeyUsage extension",
                        ca.subject_display
                    ),
                );
            }
        }
    }

    // 3. Leaf ExtendedKeyUsage: purpose-specific check.
    let eku_status = match leaf
        .cert
        .tbs_certificate()
        .get_extension::<ExtendedKeyUsage>()
    {
        Ok(Some((_, eku))) => match purpose {
            TrustPurpose::DocumentSigning => {
                let compatible = eku.0.iter().any(|oid| {
                    *oid == EKU_ANY
                        || *oid == EKU_EMAIL_PROTECTION
                        || *oid == EKU_DOCUMENT_SIGNING
                        || *oid == EKU_ADOBE_AUTHENTIC_DOCUMENTS
                        || *oid == EKU_MICROSOFT_DOCUMENT_SIGNING
                });
                if compatible {
                    TrustEkuStatus::Compatible
                } else {
                    ku_status = TrustKeyUsageStatus::Invalid;
                    push_reason(
                        reasons,
                        "Signer certificate ExtendedKeyUsage does not permit document signing",
                    );
                    TrustEkuStatus::Incompatible
                }
            }
            TrustPurpose::TimeStamping => {
                if eku.0.contains(&EKU_TIME_STAMPING) {
                    TrustEkuStatus::Compatible
                } else {
                    ku_status = TrustKeyUsageStatus::Invalid;
                    push_reason(
                        reasons,
                        "TSA certificate ExtendedKeyUsage lacks required id-kp-timeStamping",
                    );
                    TrustEkuStatus::Incompatible
                }
            }
        },
        Ok(None) => match purpose {
            TrustPurpose::DocumentSigning => TrustEkuStatus::NotPresent,
            TrustPurpose::TimeStamping => {
                ku_status = TrustKeyUsageStatus::Invalid;
                push_reason(
                    reasons,
                    "TSA certificate is missing required id-kp-timeStamping ExtendedKeyUsage",
                );
                TrustEkuStatus::Incompatible
            }
        },
        Err(_) => {
            ku_status = TrustKeyUsageStatus::Invalid;
            push_reason(
                reasons,
                "Signer certificate has malformed ExtendedKeyUsage extension",
            );
            TrustEkuStatus::Invalid
        }
    };

    (ku_status, eku_status)
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Evaluates X.509 certificate chain trust offline per RFC 5280 for document signing.
///
/// Always reports all trust dimensions separately (`chain_status`, `anchor_status`,
/// `validity_status`, `key_usage_status`, `eku_status`, `policy_status`, `revocation_status`).
/// `overall_status` is `Trusted` **only** when every dimension succeeds against a trusted anchor
/// at a trusted evaluation time (`Now` or `TrustedTimestamp`).
pub fn evaluate_chain(
    leaf_der: &[u8],
    intermediates_der: &[Vec<u8>],
    trust_anchors: &[TrustAnchor],
    platform_store_status: &PlatformStoreStatus,
    eval_time: EvaluationTime,
    limits: &TrustPolicyLimits,
) -> TrustEvaluationDetail {
    evaluate_chain_for_purpose(
        leaf_der,
        intermediates_der,
        trust_anchors,
        platform_store_status,
        eval_time,
        limits,
        TrustPurpose::DocumentSigning,
    )
}

/// Evaluates X.509 certificate chain trust offline per RFC 5280 for an explicit [`TrustPurpose`].
pub fn evaluate_chain_for_purpose(
    leaf_der: &[u8],
    intermediates_der: &[Vec<u8>],
    trust_anchors: &[TrustAnchor],
    platform_store_status: &PlatformStoreStatus,
    eval_time: EvaluationTime,
    limits: &TrustPolicyLimits,
    purpose: TrustPurpose,
) -> TrustEvaluationDetail {
    let mut reasons = Vec::new();

    let leaf = match ParsedCert::parse(leaf_der, limits.max_cert_bytes, None) {
        Ok(cert) => cert,
        Err(err) => {
            push_reason(&mut reasons, format!("Invalid signer certificate: {err}"));
            return TrustEvaluationDetail {
                overall_status: TrustOverallStatus::Indeterminate,
                chain_status: TrustChainBuildStatus::Incomplete,
                anchor_status: TrustAnchorStatus::None,
                validity_status: TrustValidityStatus::Indeterminate,
                key_usage_status: TrustKeyUsageStatus::Indeterminate,
                eku_status: TrustEkuStatus::Invalid,
                policy_status: TrustPolicyStatus::InvalidExtension,
                revocation_status: TrustRevocationStatus::NotChecked,
                evaluated_at: eval_time,
                platform_store_status: platform_store_status.clone(),
                chain_subjects: Vec::new(),
                chain_fingerprints_sha256: Vec::new(),
                reasons,
            };
        }
    };

    // Check leaf public key strength upfront (weak RSA < 2048 fails closed).
    let leaf_weak_key_reason = check_public_key_strength(
        leaf.cert.tbs_certificate().subject_public_key_info(),
        limits,
    )
    .err();

    // Parse & deduplicate candidate intermediates (bounded).
    let mut seen_ints = HashSet::new();
    let mut intermediates = Vec::new();
    for raw in intermediates_der.iter().take(limits.max_intermediates) {
        if let Ok(parsed) = ParsedCert::parse(raw, limits.max_cert_bytes, None) {
            if parsed.fingerprint_sha256 != leaf.fingerprint_sha256
                && seen_ints.insert(parsed.fingerprint_sha256.clone())
            {
                intermediates.push(parsed);
            }
        }
    }

    // Parse & deduplicate trust anchors.
    let mut seen_anchors = HashSet::new();
    let mut anchors = Vec::new();
    for anchor in trust_anchors {
        if seen_anchors.insert(anchor.fingerprint_sha256.clone()) {
            if let Ok(parsed) =
                ParsedCert::parse(&anchor.der, limits.max_cert_bytes, Some(anchor.source))
            {
                anchors.push(parsed);
            }
        }
    }

    let store_unavailable_and_empty = anchors.is_empty()
        && matches!(
            platform_store_status,
            PlatformStoreStatus::PlatformUnavailable { .. }
                | PlatformStoreStatus::PlatformUnsupported { .. }
        );

    let build = build_path(leaf, &intermediates, &anchors, limits);

    let (mut chain_status, anchor_status, chain, is_trusted_anchor_tail) = match build {
        PathBuildResult::Trusted { chain, store } => {
            let root = chain.last().expect("trusted chain has at least 1 cert");
            let anchor_status = TrustAnchorStatus::TrustedRoot {
                store,
                subject: root.subject_display.clone(),
                fingerprint_sha256: root.fingerprint_sha256.clone(),
            };
            (TrustChainBuildStatus::Built, anchor_status, chain, true)
        }
        PathBuildResult::UntrustedRoot { chain } => {
            push_reason(
                &mut reasons,
                "Certificate chain terminates at an untrusted root certificate",
            );
            (
                TrustChainBuildStatus::Built,
                TrustAnchorStatus::UntrustedRoot,
                chain,
                false,
            )
        }
        PathBuildResult::SelfSignedUntrusted { leaf, sig_error } => {
            let c_status = match sig_error {
                None => {
                    push_reason(
                        &mut reasons,
                        "Signer certificate is self-signed and not in trust store",
                    );
                    TrustChainBuildStatus::Built
                }
                Some(CertSigVerifyError::WeakAlgorithm(msg)) => {
                    push_reason(&mut reasons, msg);
                    TrustChainBuildStatus::WeakAlgorithm
                }
                Some(CertSigVerifyError::SignatureFailed(msg)) => {
                    push_reason(&mut reasons, msg);
                    TrustChainBuildStatus::SignatureFailed
                }
            };
            (
                c_status,
                TrustAnchorStatus::SelfSignedUntrusted,
                vec![*leaf],
                false,
            )
        }
        PathBuildResult::Failed {
            chain_status,
            partial_chain,
            reason,
        } => {
            push_reason(&mut reasons, reason);
            (chain_status, TrustAnchorStatus::None, partial_chain, false)
        }
    };

    if let Some(weak_reason) = leaf_weak_key_reason {
        if weak_reason.contains("below minimum") {
            chain_status = TrustChainBuildStatus::WeakAlgorithm;
        } else if chain_status == TrustChainBuildStatus::Built {
            chain_status = TrustChainBuildStatus::SignatureFailed;
        }
        push_reason(
            &mut reasons,
            format!("Signer public key rejected: {weak_reason}"),
        );
    }

    let chain_subjects: Vec<String> = chain.iter().map(|c| c.subject_display.clone()).collect();
    let chain_fingerprints_sha256: Vec<String> =
        chain.iter().map(|c| c.fingerprint_sha256.clone()).collect();

    // Evaluate validity, critical extensions, BasicConstraints/pathLen, KeyUsage & EKU
    // on the assembled chain so callers always get full multi-dimensional diagnostics.
    let validity_status = check_validity_window(&chain, eval_time, &mut reasons);

    let mut policy_status = TrustPolicyStatus::Ok;
    if let Some(ext_violation) = check_critical_extensions(&chain, &mut reasons) {
        policy_status = ext_violation;
    }
    if let Some(bc_violation) =
        check_basic_constraints_and_path_len(&chain, is_trusted_anchor_tail, &mut reasons)
    {
        // BasicConstraints / pathLen violations are definite policy violations.
        policy_status = bc_violation;
    }

    let (key_usage_status, eku_status) =
        check_key_usage_and_eku(&chain, is_trusted_anchor_tail, purpose, &mut reasons);

    if store_unavailable_and_empty {
        if let PlatformStoreStatus::PlatformUnavailable { reason }
        | PlatformStoreStatus::PlatformUnsupported { reason } = platform_store_status
        {
            push_reason(
                &mut reasons,
                format!("Platform trust store unavailable: {reason}"),
            );
        }
    }

    let overall_status = derive_overall_status(
        chain_status,
        &anchor_status,
        validity_status,
        key_usage_status,
        eku_status,
        policy_status,
        store_unavailable_and_empty,
    );

    TrustEvaluationDetail {
        overall_status,
        chain_status,
        anchor_status,
        validity_status,
        key_usage_status,
        eku_status,
        policy_status,
        revocation_status: TrustRevocationStatus::NotChecked,
        evaluated_at: eval_time,
        platform_store_status: platform_store_status.clone(),
        chain_subjects,
        chain_fingerprints_sha256,
        reasons,
    }
}

fn derive_overall_status(
    chain_status: TrustChainBuildStatus,
    anchor_status: &TrustAnchorStatus,
    validity_status: TrustValidityStatus,
    key_usage_status: TrustKeyUsageStatus,
    eku_status: TrustEkuStatus,
    policy_status: TrustPolicyStatus,
    store_unavailable_and_empty: bool,
) -> TrustOverallStatus {
    // Hard cryptographic, validity, KeyUsage/EKU, or BasicConstraints/pathLen failures -> Untrusted.
    if matches!(
        chain_status,
        TrustChainBuildStatus::SignatureFailed | TrustChainBuildStatus::WeakAlgorithm
    ) {
        return TrustOverallStatus::Untrusted;
    }
    if matches!(
        validity_status,
        TrustValidityStatus::Expired | TrustValidityStatus::NotYetValid
    ) {
        return TrustOverallStatus::Untrusted;
    }
    if key_usage_status == TrustKeyUsageStatus::Invalid
        || matches!(
            eku_status,
            TrustEkuStatus::Incompatible | TrustEkuStatus::Invalid
        )
    {
        return TrustOverallStatus::Untrusted;
    }
    if matches!(
        policy_status,
        TrustPolicyStatus::BasicConstraintsViolation
            | TrustPolicyStatus::PathLenViolation
            | TrustPolicyStatus::NameConstraintViolation
            | TrustPolicyStatus::InvalidExtension
    ) {
        return TrustOverallStatus::Untrusted;
    }

    // Store unavailable/unsupported with no anchors -> Indeterminate (never Trusted, distinct from Untrusted).
    if store_unavailable_and_empty
        && !matches!(anchor_status, TrustAnchorStatus::TrustedRoot { .. })
    {
        return TrustOverallStatus::Indeterminate;
    }

    // Definite untrusted anchor (self-signed or untrusted root when store is available).
    if matches!(
        anchor_status,
        TrustAnchorStatus::SelfSignedUntrusted | TrustAnchorStatus::UntrustedRoot
    ) {
        return TrustOverallStatus::Untrusted;
    }

    // Fail-closed unknown/indeterminate conditions: incomplete chain, loop, depth limit,
    // unknown critical extension, or indeterminate validity (e.g. ClaimedSigningTime).
    if matches!(
        chain_status,
        TrustChainBuildStatus::Incomplete
            | TrustChainBuildStatus::Loop
            | TrustChainBuildStatus::TooDeep
    ) {
        return TrustOverallStatus::Indeterminate;
    }
    if policy_status == TrustPolicyStatus::UnsupportedCriticalExtension {
        return TrustOverallStatus::Indeterminate;
    }
    if validity_status != TrustValidityStatus::Within
        || key_usage_status != TrustKeyUsageStatus::Valid
    {
        return TrustOverallStatus::Indeterminate;
    }

    if chain_status == TrustChainBuildStatus::Built
        && matches!(anchor_status, TrustAnchorStatus::TrustedRoot { .. })
        && validity_status == TrustValidityStatus::Within
        && key_usage_status == TrustKeyUsageStatus::Valid
        && matches!(
            eku_status,
            TrustEkuStatus::Compatible | TrustEkuStatus::NotPresent
        )
        && policy_status == TrustPolicyStatus::Ok
    {
        TrustOverallStatus::Trusted
    } else {
        TrustOverallStatus::Indeterminate
    }
}
