//! Trust store configuration and user-provided custom trust anchor parsing/validation.
//!
//! Zero secret fields: private keys (PEM or DER) are explicitly rejected. All inputs are
//! size-bounded, DER pre-scanned, and validated as X.509 CA certificates before acceptance.

use super::chain::{check_public_key_strength, der_tlv_header, prescan_der, TrustPolicyLimits};
use super::platform_store::{TrustAnchor, TrustStoreSource};
use base64::Engine as _;
use der::Decode;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::HashSet;
use x509_cert::ext::pkix::{BasicConstraints, KeyUsage, KeyUsages};
use x509_cert::Certificate;

/// Maximum number of custom user trust anchors permitted in settings.
pub const MAX_CUSTOM_TRUST_ANCHORS: usize = 64;
/// Maximum encoded DER size of a single trust anchor certificate (64 KiB).
pub const MAX_TRUST_ANCHOR_CERT_BYTES: usize = 64 * 1024;
/// Maximum input size when importing a PEM/DER trust anchor file (512 KiB).
pub const MAX_TRUST_ANCHOR_INPUT_BYTES: usize = 512 * 1024;
/// Maximum display characters for a custom anchor label.
pub const MAX_LABEL_CHARS: usize = 128;
/// Maximum display characters for a certificate subject DN.
pub const MAX_SUBJECT_CHARS: usize = 256;

const PEM_BEGIN_PREFIX: &str = "-----BEGIN ";
const PEM_END_PREFIX: &str = "-----END ";
const PEM_DASHES: &str = "-----";
const PEM_LABEL_CERTIFICATE: &str = "CERTIFICATE";

/// One user-configured custom trust anchor. Public X.509 certificate metadata + DER only;
/// never carries any key or secret material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomTrustAnchor {
    pub id: String,
    pub label: String,
    pub fingerprint_sha256: String,
    pub subject: String,
    pub not_before: String,
    pub not_after: String,
    pub der_b64: String,
}

/// Persistent trust-store configuration for offline PDF signature verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureTrustSettings {
    /// Whether to load root CA trust anchors from the host OS trust store (read-only).
    pub use_platform_trust_store: bool,
    /// User-imported custom root CA trust anchors (validated CA certificates only).
    pub custom_trust_anchors_pem: Vec<CustomTrustAnchor>,
}

impl Default for SignatureTrustSettings {
    fn default() -> Self {
        Self {
            use_platform_trust_store: true,
            custom_trust_anchors_pem: Vec::new(),
        }
    }
}

/// Validation and parsing errors for trust settings and custom trust anchor imports.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TrustSettingsError {
    #[error("too many custom trust anchors (maximum {max})")]
    TooManyAnchors { max: usize },
    #[error("trust anchor input exceeds maximum allowed size ({max} bytes)")]
    InputTooLarge { max: usize },
    #[error("private key material is not permitted as a trust anchor")]
    KeyMaterialRejected,
    #[error("malformed X.509 certificate: {0}")]
    MalformedCertificate(String),
    #[error("certificate is not a CA certificate (BasicConstraints cA=true required)")]
    NotCaCertificate,
    #[error("CA certificate KeyUsage does not permit certificate signing (keyCertSign)")]
    MissingKeyCertSign,
    #[error("certificate public key does not meet cryptographic policy: {0}")]
    WeakPublicKey(String),
    #[error("duplicate trust anchor certificate ({fingerprint_sha256})")]
    DuplicateAnchor { fingerprint_sha256: String },
    #[error("invalid trust anchor metadata: {0}")]
    InvalidMetadata(String),
}

fn trim_display(value: &str, max: usize) -> String {
    crate::signature_verification::limits::trim(value, max)
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_forbidden_pem_label(label: &str) -> bool {
    let upper = label.to_ascii_uppercase();
    upper.contains("PRIVATE")
        || upper.contains("KEY")
        || upper.contains("ENCRYPTED")
        || upper.contains("SECRET")
}

/// Extracts DER certificate blocks from a PEM document while rejecting any key-material or
/// non-certificate PEM blocks.
pub(crate) fn extract_pem_certificates(
    text: &str,
    max_certs: usize,
    max_cert_bytes: usize,
    strict_unknown_blocks: bool,
) -> Result<Vec<Vec<u8>>, TrustSettingsError> {
    let mut certs = Vec::new();
    let mut in_cert = false;
    let mut current_b64 = String::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix(PEM_BEGIN_PREFIX) {
            if let Some(label) = rest.strip_suffix(PEM_DASHES) {
                let label = label.trim();
                if is_forbidden_pem_label(label) {
                    return Err(TrustSettingsError::KeyMaterialRejected);
                }
                if label != PEM_LABEL_CERTIFICATE {
                    if strict_unknown_blocks {
                        return Err(TrustSettingsError::MalformedCertificate(format!(
                            "unsupported PEM block type: {label}"
                        )));
                    }
                    continue;
                }
                if in_cert {
                    return Err(TrustSettingsError::MalformedCertificate(
                        "nested PEM certificate header".into(),
                    ));
                }
                if certs.len() >= max_certs {
                    return Err(TrustSettingsError::TooManyAnchors { max: max_certs });
                }
                in_cert = true;
                current_b64.clear();
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix(PEM_END_PREFIX) {
            if let Some(label) = rest.strip_suffix(PEM_DASHES) {
                let label = label.trim();
                if is_forbidden_pem_label(label) {
                    return Err(TrustSettingsError::KeyMaterialRejected);
                }
                if !in_cert {
                    if strict_unknown_blocks {
                        return Err(TrustSettingsError::MalformedCertificate(
                            "unexpected PEM footer".into(),
                        ));
                    }
                    continue;
                }
                if label != PEM_LABEL_CERTIFICATE {
                    return Err(TrustSettingsError::MalformedCertificate(
                        "mismatched PEM footer".into(),
                    ));
                }
                let der = base64::engine::general_purpose::STANDARD
                    .decode(current_b64.as_bytes())
                    .map_err(|_| {
                        TrustSettingsError::MalformedCertificate(
                            "invalid base64 inside PEM certificate".into(),
                        )
                    })?;
                if der.len() > max_cert_bytes {
                    return Err(TrustSettingsError::InputTooLarge {
                        max: max_cert_bytes,
                    });
                }
                certs.push(der);
                current_b64.clear();
                in_cert = false;
                continue;
            }
        }
        if in_cert && !line.is_empty() {
            let max_b64_len = (max_cert_bytes / 3 + 2) * 4;
            if current_b64.len().saturating_add(line.len()) > max_b64_len {
                return Err(TrustSettingsError::InputTooLarge {
                    max: max_cert_bytes,
                });
            }
            current_b64.push_str(line);
        }
    }

    if in_cert {
        return Err(TrustSettingsError::MalformedCertificate(
            "unterminated PEM certificate block".into(),
        ));
    }

    Ok(certs)
}

/// Checks whether raw DER bytes structurally match PKCS#8 (`SEQUENCE { INTEGER, SEQUENCE,
/// OCTET STRING }`) or PKCS#1/SEC1 key structures (`SEQUENCE { INTEGER, ... }`), so key
/// material is rejected with [`TrustSettingsError::KeyMaterialRejected`] rather than a generic
/// decode error.
fn looks_like_der_key_material(der: &[u8]) -> bool {
    if der.first() != Some(&0x30) {
        return false;
    }
    let Ok((outer_hdr, outer_len, true)) = der_tlv_header(der, 0) else {
        return false;
    };
    let Some(outer_end) = outer_hdr.checked_add(outer_len) else {
        return false;
    };
    if outer_end > der.len() {
        return false;
    }

    // Collect top-level child tags of the outer SEQUENCE.
    // An X.509 Certificate ALWAYS has tags [0x30 (TBSCertificate), 0x30 (AlgId), 0x03 (BitString)].
    // Key encodings start with an INTEGER version (0x02) or EncryptedPKCS8 [0x30 (AlgId), 0x04 (OctetString)].
    let mut tags = Vec::new();
    let mut pos = outer_hdr;
    while pos < outer_end && tags.len() < 10 {
        let Ok((hdr, len, _)) = der_tlv_header(der, pos) else {
            return false;
        };
        tags.push(der[pos]);
        let Some(next) = pos.checked_add(hdr).and_then(|v| v.checked_add(len)) else {
            return false;
        };
        if next > outer_end {
            return false;
        }
        pos = next;
    }

    // PKCS#8 OneAsymmetricKey: [INTEGER, SEQUENCE, OCTET STRING, ...]
    if tags.len() >= 3 && tags[0] == 0x02 && tags[1] == 0x30 && tags[2] == 0x04 {
        return true;
    }
    // Encrypted PKCS#8: [SEQUENCE (AlgId), OCTET STRING]
    if tags.len() == 2 && tags[0] == 0x30 && tags[1] == 0x04 {
        return true;
    }
    // SEC1 EC key: [INTEGER 1, OCTET STRING, ...]
    if tags.len() >= 2 && tags[0] == 0x02 && tags[1] == 0x04 {
        return true;
    }
    // PKCS#1 RSA key: >= 6 consecutive INTEGERs starting with version 0.
    if tags.len() >= 6 && tags.iter().take(6).all(|&t| t == 0x02) {
        return true;
    }
    false
}

/// Validates a single DER-encoded X.509 CA certificate and returns its parsed metadata.
pub(crate) fn validate_ca_certificate_der(
    der: &[u8],
    limits: &TrustPolicyLimits,
) -> Result<(Certificate, String, String, String, String), TrustSettingsError> {
    if der.is_empty() {
        return Err(TrustSettingsError::MalformedCertificate(
            "empty certificate".into(),
        ));
    }
    if der.len() > MAX_TRUST_ANCHOR_CERT_BYTES {
        return Err(TrustSettingsError::InputTooLarge {
            max: MAX_TRUST_ANCHOR_CERT_BYTES,
        });
    }
    if looks_like_der_key_material(der) {
        return Err(TrustSettingsError::KeyMaterialRejected);
    }
    let der_len = prescan_der(der)
        .map_err(|err| TrustSettingsError::MalformedCertificate(format!("{err:?}")))?;
    if der_len != der.len() {
        return Err(TrustSettingsError::MalformedCertificate(
            "trailing bytes after DER certificate".into(),
        ));
    }
    let cert = Certificate::from_der(der)
        .map_err(|_| TrustSettingsError::MalformedCertificate("invalid X.509 DER".into()))?;
    let tbs = cert.tbs_certificate();

    // Must be a CA certificate (`BasicConstraints.cA == true`).
    match tbs.get_extension::<BasicConstraints>() {
        Ok(Some((_, bc))) if bc.ca => {}
        Ok(Some(_)) | Ok(None) => return Err(TrustSettingsError::NotCaCertificate),
        Err(_) => {
            return Err(TrustSettingsError::MalformedCertificate(
                "invalid BasicConstraints extension".into(),
            ))
        }
    }

    // If KeyUsage is present on the CA anchor, it must include keyCertSign.
    match tbs.get_extension::<KeyUsage>() {
        Ok(Some((_, ku))) => {
            if !ku.0.contains(KeyUsages::KeyCertSign) {
                return Err(TrustSettingsError::MissingKeyCertSign);
            }
        }
        Ok(None) => {}
        Err(_) => {
            return Err(TrustSettingsError::MalformedCertificate(
                "invalid KeyUsage extension".into(),
            ))
        }
    }

    // Enforce minimum cryptographic key strength on trust anchors.
    if let Err(reason) = check_public_key_strength(tbs.subject_public_key_info(), limits) {
        return Err(TrustSettingsError::WeakPublicKey(reason));
    }

    let fingerprint_sha256 = crate::hex_lower(sha2::Sha256::digest(der));
    let subject = trim_display(&tbs.subject().to_string(), MAX_SUBJECT_CHARS);
    let not_before = tbs.validity().not_before.to_string();
    let not_after = tbs.validity().not_after.to_string();
    Ok((cert, fingerprint_sha256, subject, not_before, not_after))
}

/// Pure helper that parses user-provided PEM (single or bundle) or raw DER trust anchor bytes
/// into validated [`CustomTrustAnchor`] entries.
///
/// Rejects key material, non-CA certificates, weak public keys, oversized inputs, and malformed
/// DER/PEM. Deduplicates identical certificates by SHA-256 fingerprint.
pub fn parse_trust_anchor_bytes(
    input: &[u8],
    label: Option<&str>,
) -> Result<Vec<CustomTrustAnchor>, TrustSettingsError> {
    if input.is_empty() {
        return Err(TrustSettingsError::MalformedCertificate(
            "empty trust anchor input".into(),
        ));
    }
    if input.len() > MAX_TRUST_ANCHOR_INPUT_BYTES {
        return Err(TrustSettingsError::InputTooLarge {
            max: MAX_TRUST_ANCHOR_INPUT_BYTES,
        });
    }

    let limits = TrustPolicyLimits::default();
    let der_certs: Vec<Vec<u8>> = if let Ok(text) = std::str::from_utf8(input) {
        if text.contains(PEM_BEGIN_PREFIX) {
            let parsed = extract_pem_certificates(
                text,
                MAX_CUSTOM_TRUST_ANCHORS,
                MAX_TRUST_ANCHOR_CERT_BYTES,
                true,
            )?;
            if parsed.is_empty() {
                return Err(TrustSettingsError::MalformedCertificate(
                    "no certificate found in PEM input".into(),
                ));
            }
            parsed
        } else {
            vec![input.to_vec()]
        }
    } else {
        vec![input.to_vec()]
    };

    if der_certs.len() > MAX_CUSTOM_TRUST_ANCHORS {
        return Err(TrustSettingsError::TooManyAnchors {
            max: MAX_CUSTOM_TRUST_ANCHORS,
        });
    }

    let custom_label = label
        .map(|raw| trim_display(raw.trim(), MAX_LABEL_CHARS))
        .filter(|trimmed| !trimmed.is_empty());

    let mut seen = HashSet::new();
    let mut anchors = Vec::with_capacity(der_certs.len());

    for der in der_certs {
        let (_, fingerprint_sha256, subject, not_before, not_after) =
            validate_ca_certificate_der(&der, &limits)?;
        if !seen.insert(fingerprint_sha256.clone()) {
            continue;
        }
        let anchor_label = match (&custom_label, anchors.len()) {
            (Some(base), 0) => base.clone(),
            (Some(base), idx) => trim_display(&format!("{base} ({})", idx + 1), MAX_LABEL_CHARS),
            (None, _) => trim_display(&subject, MAX_LABEL_CHARS),
        };
        anchors.push(CustomTrustAnchor {
            id: fingerprint_sha256.clone(),
            label: anchor_label,
            fingerprint_sha256,
            subject,
            not_before,
            not_after,
            der_b64: base64::engine::general_purpose::STANDARD.encode(&der),
        });
    }

    Ok(anchors)
}

/// Validates a complete [`SignatureTrustSettings`] payload and returns the decoded custom
/// [`TrustAnchor`] entries tagged with [`TrustStoreSource::UserCustom`].
pub fn validate_settings(
    settings: &SignatureTrustSettings,
) -> Result<Vec<TrustAnchor>, TrustSettingsError> {
    if settings.custom_trust_anchors_pem.len() > MAX_CUSTOM_TRUST_ANCHORS {
        return Err(TrustSettingsError::TooManyAnchors {
            max: MAX_CUSTOM_TRUST_ANCHORS,
        });
    }

    let limits = TrustPolicyLimits::default();
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(settings.custom_trust_anchors_pem.len());

    for entry in &settings.custom_trust_anchors_pem {
        if entry.id.is_empty()
            || entry.id.len() > 64
            || entry.id.chars().any(char::is_control)
        {
            return Err(TrustSettingsError::InvalidMetadata(
                "anchor id must be 1..=64 printable characters".into(),
            ));
        }
        if entry.label.trim().is_empty()
            || entry.label.chars().count() > MAX_LABEL_CHARS
            || entry.label.chars().any(char::is_control)
        {
            return Err(TrustSettingsError::InvalidMetadata(
                "anchor label is empty, too long, or contains control characters".into(),
            ));
        }
        if !is_lower_hex_64(&entry.fingerprint_sha256) {
            return Err(TrustSettingsError::InvalidMetadata(
                "anchor fingerprint_sha256 must be 64 lowercase hex characters".into(),
            ));
        }
        let max_b64_len = (MAX_TRUST_ANCHOR_CERT_BYTES / 3 + 2) * 4;
        if entry.der_b64.is_empty() || entry.der_b64.len() > max_b64_len {
            return Err(TrustSettingsError::InputTooLarge {
                max: MAX_TRUST_ANCHOR_CERT_BYTES,
            });
        }
        let der = base64::engine::general_purpose::STANDARD
            .decode(entry.der_b64.as_bytes())
            .map_err(|_| {
                TrustSettingsError::MalformedCertificate("invalid base64 in der_b64".into())
            })?;
        let (_, computed_fp, subject, _, _) = validate_ca_certificate_der(&der, &limits)?;
        if computed_fp != entry.fingerprint_sha256 {
            return Err(TrustSettingsError::InvalidMetadata(
                "anchor fingerprint_sha256 does not match DER certificate".into(),
            ));
        }
        if !seen.insert(computed_fp.clone()) {
            return Err(TrustSettingsError::DuplicateAnchor {
                fingerprint_sha256: computed_fp,
            });
        }
        out.push(TrustAnchor {
            source: TrustStoreSource::UserCustom,
            fingerprint_sha256: computed_fp,
            subject,
            der,
        });
    }

    Ok(out)
}
