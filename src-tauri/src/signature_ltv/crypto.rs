//! Shared bounded DER prescanning, X.509 cryptographic signature verification,
//! time conversion, extension parsing, and digest helpers for `signature_ltv`.
//!
//! Security policy:
//! - Cryptographic signatures & digests strictly allow SHA-256, SHA-384, SHA-512
//!   with RSA PKCS#1 v1.5 (>= 2048..=8192 bits), RSA-PSS (>= 2048..=8192 bits, MGF1
//!   matching hash, trailer 1), ECDSA P-256, and ECDSA P-384.
//! - MD5, SHA-1, and RSA < 2048 bits are strictly rejected for cryptographic signatures
//!   and timestamp/document digests.
//! - `sha1_digest_non_crypto` is strictly limited to:
//!   1. ISO 32000-2 §12.8.4.3 PDF `/VRI` dictionary lookup key (mandated by the PDF spec),
//!   2. RFC 6960 OCSP `CertID` identifier matching / responder `byKey` keyHash matching.

use const_oid::ObjectIdentifier;
use der::asn1::{Any, GeneralizedTime};
use der::{DateTime, Decode, Encode, Tag, Tagged};
use ecdsa::signature::hazmat::PrehashVerifier;
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use spki::AlgorithmIdentifierOwned;
use x509_cert::Certificate;

pub const ID_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");
pub const ID_MD5: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.2.5");
pub const ID_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
pub const ID_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2");
pub const ID_SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.3");

pub const RSA_ENCRYPTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
pub const MD5_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.4");
pub const SHA1_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.5");
pub const SHA256_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.11");
pub const SHA384_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.12");
pub const SHA512_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.13");
pub const RSASSA_PSS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10");
pub const ID_MGF1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.8");

pub const EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
pub const ECDSA_WITH_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.1");
pub const ECDSA_WITH_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
pub const ECDSA_WITH_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.3");
pub const ECDSA_WITH_SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.4");
pub const CURVE_P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
pub const CURVE_P384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");

pub const ID_COMMON_NAME: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.4.3");
pub const ID_CE_KEY_USAGE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.15");
pub const ID_CE_EXT_KEY_USAGE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37");
pub const ID_CE_CRL_DISTRIBUTION_POINTS: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("2.5.29.31");
pub const ID_PE_AUTHORITY_INFO_ACCESS: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.1.1");
pub const ID_AD_OCSP: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1");
pub const ID_KP_TIME_STAMPING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.8");
pub const ID_KP_OCSP_SIGNING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.9");

pub const MIN_RSA_MODULUS_BITS: usize = 2048;
pub const MAX_RSA_MODULUS_BITS: usize = 8192;
pub const MAX_DER_DEPTH: usize = 64;
pub const MAX_DER_ELEMENTS: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LtvDigestAlgorithm {
    Sha256,
    Sha384,
    Sha512,
}

impl LtvDigestAlgorithm {
    pub fn oid(self) -> ObjectIdentifier {
        match self {
            Self::Sha256 => ID_SHA256,
            Self::Sha384 => ID_SHA384,
            Self::Sha512 => ID_SHA512,
        }
    }

    pub fn from_oid(oid: &ObjectIdentifier) -> Result<Self, CryptoVerifyError> {
        if *oid == ID_SHA256 {
            Ok(Self::Sha256)
        } else if *oid == ID_SHA384 {
            Ok(Self::Sha384)
        } else if *oid == ID_SHA512 {
            Ok(Self::Sha512)
        } else if *oid == ID_SHA1 || *oid == ID_MD5 {
            Err(CryptoVerifyError::DisallowedAlgorithm)
        } else {
            Err(CryptoVerifyError::UnsupportedAlgorithm)
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Sha256 => "SHA-256",
            Self::Sha384 => "SHA-384",
            Self::Sha512 => "SHA-512",
        }
    }

    pub fn digest_len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }

    pub fn hash(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha256 => sha2::Sha256::digest(data).to_vec(),
            Self::Sha384 => sha2::Sha384::digest(data).to_vec(),
            Self::Sha512 => sha2::Sha512::digest(data).to_vec(),
        }
    }

    pub fn algorithm_identifier(self) -> AlgorithmIdentifierOwned {
        AlgorithmIdentifierOwned {
            oid: self.oid(),
            parameters: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum DerShapeError {
    #[error("DER input is empty")]
    Empty,
    #[error("DER input is truncated or malformed")]
    Truncated,
    #[error("indefinite-length BER encoding is not permitted")]
    IndefiniteLength,
    #[error("DER nesting exceeds maximum depth")]
    TooDeep,
    #[error("DER element count exceeds maximum bound")]
    TooManyElements,
    #[error("unexpected trailing bytes after outer DER element")]
    TrailingData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum CryptoVerifyError {
    #[error("disallowed weak cryptographic algorithm (MD5/SHA-1)")]
    DisallowedAlgorithm,
    #[error("weak RSA key (< 2048 bits)")]
    WeakKey,
    #[error("unsupported cryptographic algorithm or key parameters")]
    UnsupportedAlgorithm,
    #[error("digest algorithm mismatch between signer and signature algorithm")]
    DigestAlgorithmMismatch,
    #[error("cryptographic signature verification failed")]
    SignatureInvalid,
}

/// Non-recursive, bounded DER TLV validator. Returns the byte length of the outer element.
pub fn prescan_der(bytes: &[u8], allow_trailing_zeros: bool) -> Result<usize, DerShapeError> {
    if bytes.is_empty() || (allow_trailing_zeros && bytes.iter().all(|b| *b == 0)) {
        return Err(DerShapeError::Empty);
    }
    let (outer_hdr, outer_len, _) = tlv_header(bytes, 0)?;
    let outer_end = outer_hdr
        .checked_add(outer_len)
        .filter(|end| *end <= bytes.len())
        .ok_or(DerShapeError::Truncated)?;
    if outer_end < bytes.len() {
        let trailing = &bytes[outer_end..];
        if !allow_trailing_zeros || trailing.iter().any(|b| *b != 0) {
            return Err(DerShapeError::TrailingData);
        }
    }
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
        if elements > MAX_DER_ELEMENTS {
            return Err(DerShapeError::TooManyElements);
        }
        let (hdr_len, len, constructed) = tlv_header(bytes, pos)?;
        let content_start = pos.checked_add(hdr_len).ok_or(DerShapeError::Truncated)?;
        let end = content_start
            .checked_add(len)
            .ok_or(DerShapeError::Truncated)?;
        let parent_end = stack.last().copied().unwrap_or(outer_end);
        if end > parent_end {
            return Err(DerShapeError::Truncated);
        }
        if constructed {
            stack.push(end);
            if stack.len() > MAX_DER_DEPTH {
                return Err(DerShapeError::TooDeep);
            }
            pos = content_start;
        } else {
            pos = end;
        }
    }
    Ok(outer_end)
}

pub(crate) fn tlv_header(bytes: &[u8], pos: usize) -> Result<(usize, usize, bool), DerShapeError> {
    let tag = *bytes.get(pos).ok_or(DerShapeError::Truncated)?;
    let constructed = (tag & 0x20) != 0;
    let mut cursor = pos + 1;
    if (tag & 0x1f) == 0x1f {
        let mut count = 0usize;
        loop {
            let b = *bytes.get(cursor).ok_or(DerShapeError::Truncated)?;
            cursor += 1;
            count += 1;
            if count > 4 {
                return Err(DerShapeError::Truncated);
            }
            if (b & 0x80) == 0 {
                break;
            }
        }
    }
    let first = *bytes.get(cursor).ok_or(DerShapeError::Truncated)?;
    cursor += 1;
    let len = if first < 0x80 {
        usize::from(first)
    } else if first == 0x80 {
        return Err(DerShapeError::IndefiniteLength);
    } else {
        let count = usize::from(first & 0x7f);
        if count > 4 {
            return Err(DerShapeError::Truncated);
        }
        let mut val = 0usize;
        for _ in 0..count {
            let b = *bytes.get(cursor).ok_or(DerShapeError::Truncated)?;
            cursor += 1;
            val = val.checked_mul(256).ok_or(DerShapeError::Truncated)? | usize::from(b);
        }
        val
    };
    Ok((cursor - pos, len, constructed))
}

/// Returns `(start, end)` byte slices of each direct child of a constructed DER element.
pub(crate) fn tlv_children(der: &[u8], pos: usize) -> Option<Vec<(usize, usize)>> {
    let (hdr_len, len, constructed) = tlv_header(der, pos).ok()?;
    if !constructed {
        return None;
    }
    let mut cursor = pos.checked_add(hdr_len)?;
    let end = cursor.checked_add(len)?;
    if end > der.len() {
        return None;
    }
    let mut out = Vec::new();
    while cursor < end {
        let (child_hdr, child_len, _) = tlv_header(der, cursor).ok()?;
        let child_end = cursor.checked_add(child_hdr)?.checked_add(child_len)?;
        if child_end > end {
            return None;
        }
        out.push((cursor, child_end));
        cursor = child_end;
        if out.len() > 64 {
            return None;
        }
    }
    Some(out)
}

/// Extracts the raw `[0] IMPLICIT SignedAttributes` TLV of the first `SignerInfo`
/// inside a CMS `ContentInfo(SignedData)`. Requires a prior `prescan_der`.
pub(crate) fn raw_first_signer_signed_attrs(cms_der: &[u8]) -> Option<&[u8]> {
    let ci = tlv_children(cms_der, 0)?;
    let explicit = *ci.get(1)?;
    let sd_start = tlv_children(cms_der, explicit.0)?.first()?.0;
    let sd_fields = tlv_children(cms_der, sd_start)?;
    let signer_infos = *sd_fields.last()?;
    if cms_der.get(signer_infos.0) != Some(&0x31) {
        return None;
    }
    let signer_info = *tlv_children(cms_der, signer_infos.0)?.first()?;
    let fields = tlv_children(cms_der, signer_info.0)?;
    let candidate = *fields.get(3)?;
    (cms_der.get(candidate.0) == Some(&0xA0)).then(|| &cms_der[candidate.0..candidate.1])
}

/// Extracts the raw DER bytes of the first child of a SEQUENCE (e.g., `tbsCertificate`,
/// `tbsResponseData`, `tbsCertList`). Requires a prior `prescan_der`.
pub(crate) fn first_sequence_child_raw(der: &[u8]) -> Option<&[u8]> {
    let children = tlv_children(der, 0)?;
    let (start, end) = *children.first()?;
    der.get(start..end)
}

/// FIPS 180-4 / RFC 3174 SHA-1.
///
/// STRICTLY FOR NON-CRYPTOGRAPHIC SPEC IDENTIFIERS ONLY:
/// - ISO 32000-2 §12.8.4.3 PDF `/VRI` dictionary key (uppercase hex of `/Contents`)
/// - RFC 6960 OCSP `CertID` (`issuerNameHash` / `issuerKeyHash`) & `ResponderID::byKey`
///
/// NEVER use this for cryptographic signature verification or document digest checks!
pub(crate) fn sha1_digest_non_crypto(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC_u32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn hex_upper(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02X}");
    }
    out
}

/// Converts a `der::DateTime` (UTC) into Unix seconds using Howard Hinnant's civil calendar algorithm.
pub fn datetime_to_unix_secs(dt: &DateTime) -> i64 {
    let year = i64::from(dt.year());
    let month = i64::from(dt.month());
    let day = i64::from(dt.day());
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days_since_epoch = era * 146_097 + doe - 719_468;
    days_since_epoch * 86_400
        + i64::from(dt.hour()) * 3600
        + i64::from(dt.minutes()) * 60
        + i64::from(dt.seconds())
}

pub fn format_datetime_iso8601(dt: &DateTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minutes(),
        dt.seconds()
    )
}

pub fn generalized_time_to_unix_secs(gt: &GeneralizedTime) -> i64 {
    datetime_to_unix_secs(&gt.to_date_time())
}

pub fn x509_time_to_unix_secs(t: &x509_cert::time::Time) -> i64 {
    match t {
        x509_cert::time::Time::UtcTime(u) => datetime_to_unix_secs(&u.to_date_time()),
        x509_cert::time::Time::GeneralTime(g) => datetime_to_unix_secs(&g.to_date_time()),
    }
}

pub fn cert_validity_contains(cert: &Certificate, unix_secs: i64) -> bool {
    let v = cert.tbs_certificate().validity();
    let nb = x509_time_to_unix_secs(&v.not_before);
    let na = x509_time_to_unix_secs(&v.not_after);
    unix_secs >= nb && unix_secs <= na
}

/// Checks whether the X.509 certificate contains the Extended Key Usage extension with `target_oid`.
pub fn cert_has_eku(cert: &Certificate, target_oid: ObjectIdentifier) -> bool {
    let Some(exts) = cert.tbs_certificate().extensions() else {
        return false;
    };
    for ext in exts {
        if ext.extn_id == ID_CE_EXT_KEY_USAGE {
            if let Ok(oids) = Vec::<ObjectIdentifier>::from_der(ext.extn_value.as_bytes()) {
                if oids.contains(&target_oid) {
                    return true;
                }
            }
        }
    }
    false
}

/// Checks whether the X.509 certificate has a `KeyUsage` extension with `cRLSign` (bit 6) set.
pub fn cert_has_crl_sign_key_usage(cert: &Certificate) -> bool {
    let Some(exts) = cert.tbs_certificate().extensions() else {
        return false;
    };
    for ext in exts {
        if ext.extn_id == ID_CE_KEY_USAGE {
            if let Ok(bits) = der::asn1::BitString::from_der(ext.extn_value.as_bytes()) {
                // RFC 5280 §4.2.1.3: bit 6 (0-indexed from MSB of first octet) is cRLSign (0x02).
                if let Some(&first_byte) = bits.raw_bytes().first() {
                    let bit_len = bits
                        .raw_bytes()
                        .len()
                        .saturating_mul(8)
                        .saturating_sub(usize::from(bits.unused_bits()));
                    if bit_len > 6 && (first_byte & 0x02) != 0 {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub fn cert_subject_common_name(cert: &Certificate) -> Option<String> {
    cert.tbs_certificate().subject().iter().find_map(|attr| {
        if attr.oid != ID_COMMON_NAME {
            return None;
        }
        directory_string(&attr.value)
    })
}

fn directory_string(value: &Any) -> Option<String> {
    let bytes = value.value();
    match value.tag() {
        Tag::Utf8String | Tag::PrintableString | Tag::Ia5String | Tag::VisibleString => {
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
        Tag::TeletexString => Some(bytes.iter().map(|b| char::from(*b)).collect()),
        Tag::BmpString => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_be_bytes(*p))
                .collect();
            Some(String::from_utf16_lossy(&units))
        }
        _ => None,
    }
}

/// Verifies a cryptographic signature over raw `tbs_bytes` (hashes internally according
/// to `sig_alg` / `digest_hint`). Rejects MD5, SHA-1, and RSA < 2048 bits.
pub fn verify_x509_signature(
    cert: &Certificate,
    sig_alg: &AlgorithmIdentifierOwned,
    digest_hint: Option<LtvDigestAlgorithm>,
    tbs_bytes: &[u8],
    sig_bytes: &[u8],
) -> Result<(), CryptoVerifyError> {
    let scheme = resolve_verify_scheme(cert, sig_alg, digest_hint)?;
    let digest = scheme.digest_alg.hash(tbs_bytes);
    scheme.verify_prehash(&digest, sig_bytes)
}

/// Verifies a cryptographic signature over a precomputed `prehash_digest` (e.g., CMS `SignedData`
/// where `SignedAttributes` was already hashed with `digest_hint`).
pub fn verify_prehash_signature(
    cert: &Certificate,
    sig_alg: &AlgorithmIdentifierOwned,
    digest_alg: LtvDigestAlgorithm,
    prehash_digest: &[u8],
    sig_bytes: &[u8],
) -> Result<(), CryptoVerifyError> {
    if prehash_digest.len() != digest_alg.digest_len() {
        return Err(CryptoVerifyError::DigestAlgorithmMismatch);
    }
    let scheme = resolve_verify_scheme(cert, sig_alg, Some(digest_alg))?;
    if scheme.digest_alg != digest_alg {
        return Err(CryptoVerifyError::DigestAlgorithmMismatch);
    }
    scheme.verify_prehash(prehash_digest, sig_bytes)
}

/// Verifies a child X.509 certificate's signature against its issuer certificate.
pub fn verify_cert_issued_by(
    child_der: &[u8],
    child: &Certificate,
    issuer: &Certificate,
) -> Result<(), CryptoVerifyError> {
    if child.tbs_certificate().issuer() != issuer.tbs_certificate().subject() {
        return Err(CryptoVerifyError::SignatureInvalid);
    }
    if child.tbs_certificate().signature() != child.signature_algorithm() {
        return Err(CryptoVerifyError::SignatureInvalid);
    }
    let tbs_raw = first_sequence_child_raw(child_der).ok_or(CryptoVerifyError::SignatureInvalid)?;
    verify_x509_signature(
        issuer,
        child.signature_algorithm(),
        None,
        tbs_raw,
        child.signature().raw_bytes(),
    )
}

enum VerifyKeyKind {
    RsaPkcs1v15(rsa::PublicKey),
    RsaPss {
        key: rsa::PublicKey,
        salt_len: usize,
    },
    EcdsaP256(Vec<u8>),
    EcdsaP384(Vec<u8>),
}

struct ResolvedScheme {
    key: VerifyKeyKind,
    digest_alg: LtvDigestAlgorithm,
}

impl ResolvedScheme {
    fn verify_prehash(&self, digest: &[u8], sig_bytes: &[u8]) -> Result<(), CryptoVerifyError> {
        use rsa::{pkcs1v15, pss};
        match &self.key {
            VerifyKeyKind::RsaPkcs1v15(key) => {
                let sig = pkcs1v15::Signature::try_from(sig_bytes)
                    .map_err(|_| CryptoVerifyError::SignatureInvalid)?;
                match self.digest_alg {
                    LtvDigestAlgorithm::Sha256 => {
                        pkcs1v15::VerifyingKey::<sha2::Sha256>::new(key.clone())
                            .verify_prehash(digest, &sig)
                    }
                    LtvDigestAlgorithm::Sha384 => {
                        pkcs1v15::VerifyingKey::<sha2::Sha384>::new(key.clone())
                            .verify_prehash(digest, &sig)
                    }
                    LtvDigestAlgorithm::Sha512 => {
                        pkcs1v15::VerifyingKey::<sha2::Sha512>::new(key.clone())
                            .verify_prehash(digest, &sig)
                    }
                }
                .map_err(|_| CryptoVerifyError::SignatureInvalid)
            }
            VerifyKeyKind::RsaPss { key, salt_len } => {
                let sig = pss::Signature::try_from(sig_bytes)
                    .map_err(|_| CryptoVerifyError::SignatureInvalid)?;
                match self.digest_alg {
                    LtvDigestAlgorithm::Sha256 => {
                        pss::VerifyingKey::<sha2::Sha256>::new_with_salt_len(key.clone(), *salt_len)
                            .verify_prehash(digest, &sig)
                    }
                    LtvDigestAlgorithm::Sha384 => {
                        pss::VerifyingKey::<sha2::Sha384>::new_with_salt_len(key.clone(), *salt_len)
                            .verify_prehash(digest, &sig)
                    }
                    LtvDigestAlgorithm::Sha512 => {
                        pss::VerifyingKey::<sha2::Sha512>::new_with_salt_len(key.clone(), *salt_len)
                            .verify_prehash(digest, &sig)
                    }
                }
                .map_err(|_| CryptoVerifyError::SignatureInvalid)
            }
            VerifyKeyKind::EcdsaP256(point) => {
                let vk = ecdsa::VerifyingKey::<p256::NistP256>::from_sec1_bytes(point)
                    .map_err(|_| CryptoVerifyError::SignatureInvalid)?;
                let sig = ecdsa::der::Signature::<p256::NistP256>::from_bytes(sig_bytes)
                    .map_err(|_| CryptoVerifyError::SignatureInvalid)?;
                vk.verify_prehash(digest, &sig)
                    .map_err(|_| CryptoVerifyError::SignatureInvalid)
            }
            VerifyKeyKind::EcdsaP384(point) => {
                let vk = ecdsa::VerifyingKey::<p384::NistP384>::from_sec1_bytes(point)
                    .map_err(|_| CryptoVerifyError::SignatureInvalid)?;
                let sig = ecdsa::der::Signature::<p384::NistP384>::from_bytes(sig_bytes)
                    .map_err(|_| CryptoVerifyError::SignatureInvalid)?;
                vk.verify_prehash(digest, &sig)
                    .map_err(|_| CryptoVerifyError::SignatureInvalid)
            }
        }
    }
}

fn resolve_verify_scheme(
    cert: &Certificate,
    sig_alg: &AlgorithmIdentifierOwned,
    digest_hint: Option<LtvDigestAlgorithm>,
) -> Result<ResolvedScheme, CryptoVerifyError> {
    let oid = sig_alg.oid;
    if oid == MD5_WITH_RSA || oid == SHA1_WITH_RSA || oid == ECDSA_WITH_SHA1 {
        return Err(CryptoVerifyError::DisallowedAlgorithm);
    }

    let spki = cert.tbs_certificate().subject_public_key_info();
    let key_bits = spki.subject_public_key.raw_bytes();

    let is_rsa_pkcs1 = oid == RSA_ENCRYPTION
        || oid == SHA256_WITH_RSA
        || oid == SHA384_WITH_RSA
        || oid == SHA512_WITH_RSA;
    let is_ecdsa = oid == EC_PUBLIC_KEY
        || oid == ECDSA_WITH_SHA256
        || oid == ECDSA_WITH_SHA384
        || oid == ECDSA_WITH_SHA512;

    if is_rsa_pkcs1 || oid == RSASSA_PSS {
        if spki.algorithm.oid != RSA_ENCRYPTION {
            return Err(CryptoVerifyError::UnsupportedAlgorithm);
        }
        let bits = rsa_modulus_bits(key_bits).ok_or(CryptoVerifyError::UnsupportedAlgorithm)?;
        if bits < MIN_RSA_MODULUS_BITS {
            return Err(CryptoVerifyError::WeakKey);
        }
        if bits > MAX_RSA_MODULUS_BITS {
            return Err(CryptoVerifyError::UnsupportedAlgorithm);
        }
        let spki_der = spki
            .to_der()
            .map_err(|_| CryptoVerifyError::UnsupportedAlgorithm)?;
        let key = <rsa::PublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_der(&spki_der)
            .map_err(|_| CryptoVerifyError::UnsupportedAlgorithm)?;

        if oid == RSASSA_PSS {
            let (digest_alg, salt_len) = parse_pss_params(sig_alg.parameters.as_ref())?;
            if let Some(hint) = digest_hint {
                if hint != digest_alg {
                    return Err(CryptoVerifyError::DigestAlgorithmMismatch);
                }
            }
            return Ok(ResolvedScheme {
                key: VerifyKeyKind::RsaPss { key, salt_len },
                digest_alg,
            });
        }

        let digest_alg = if oid == SHA256_WITH_RSA {
            LtvDigestAlgorithm::Sha256
        } else if oid == SHA384_WITH_RSA {
            LtvDigestAlgorithm::Sha384
        } else if oid == SHA512_WITH_RSA {
            LtvDigestAlgorithm::Sha512
        } else {
            digest_hint.ok_or(CryptoVerifyError::UnsupportedAlgorithm)?
        };
        if let Some(hint) = digest_hint {
            if hint != digest_alg {
                return Err(CryptoVerifyError::DigestAlgorithmMismatch);
            }
        }
        return Ok(ResolvedScheme {
            key: VerifyKeyKind::RsaPkcs1v15(key),
            digest_alg,
        });
    }

    if is_ecdsa {
        if spki.algorithm.oid != EC_PUBLIC_KEY {
            return Err(CryptoVerifyError::UnsupportedAlgorithm);
        }
        let curve = spki
            .algorithm
            .parameters
            .as_ref()
            .and_then(|p| p.decode_as::<ObjectIdentifier>().ok())
            .ok_or(CryptoVerifyError::UnsupportedAlgorithm)?;

        let digest_alg = if oid == ECDSA_WITH_SHA256 {
            LtvDigestAlgorithm::Sha256
        } else if oid == ECDSA_WITH_SHA384 {
            LtvDigestAlgorithm::Sha384
        } else if oid == ECDSA_WITH_SHA512 {
            LtvDigestAlgorithm::Sha512
        } else {
            digest_hint.ok_or(CryptoVerifyError::UnsupportedAlgorithm)?
        };
        if let Some(hint) = digest_hint {
            if hint != digest_alg {
                return Err(CryptoVerifyError::DigestAlgorithmMismatch);
            }
        }
        let key = if curve == CURVE_P256 {
            VerifyKeyKind::EcdsaP256(key_bits.to_vec())
        } else if curve == CURVE_P384 {
            VerifyKeyKind::EcdsaP384(key_bits.to_vec())
        } else {
            return Err(CryptoVerifyError::UnsupportedAlgorithm);
        };
        return Ok(ResolvedScheme { key, digest_alg });
    }

    Err(CryptoVerifyError::UnsupportedAlgorithm)
}

fn rsa_modulus_bits(key_bits: &[u8]) -> Option<usize> {
    let key = rsa::pkcs1::RsaPublicKeyRef::try_from(key_bits).ok()?;
    let modulus = key.modulus.as_bytes();
    let first = modulus.iter().position(|b| *b != 0)?;
    let sig = &modulus[first..];
    Some(sig.len() * 8 - sig[0].leading_zeros() as usize)
}

fn parse_pss_params(
    params: Option<&Any>,
) -> Result<(LtvDigestAlgorithm, usize), CryptoVerifyError> {
    let encoded = params
        .and_then(|p| p.to_der().ok())
        .ok_or(CryptoVerifyError::UnsupportedAlgorithm)?;
    let pss: rsa::pkcs1::RsaPssParams<der::Any> =
        rsa::pkcs1::RsaPssParams::try_from(encoded.as_slice())
            .map_err(|_| CryptoVerifyError::UnsupportedAlgorithm)?;
    let hash = LtvDigestAlgorithm::from_oid(&pss.hash.oid)?;
    if pss.mask_gen.oid != ID_MGF1 {
        return Err(CryptoVerifyError::UnsupportedAlgorithm);
    }
    let mgf_hash = pss
        .mask_gen
        .parameters
        .as_ref()
        .map(|p| p.oid)
        .ok_or(CryptoVerifyError::UnsupportedAlgorithm)?;
    if mgf_hash != pss.hash.oid {
        return Err(CryptoVerifyError::UnsupportedAlgorithm);
    }
    if pss.trailer_field != rsa::pkcs1::TrailerField::BC {
        return Err(CryptoVerifyError::UnsupportedAlgorithm);
    }
    Ok((hash, usize::from(pss.salt_len)))
}

// ---------------------------------------------------------------------------
// X.509 AIA (OCSP) and CDP (CRL) URI extraction
// ---------------------------------------------------------------------------

#[derive(der::Sequence)]
struct AccessDescription {
    access_method: ObjectIdentifier,
    access_location: Any,
}

/// Extracts `http://` / `https://` OCSP responder URIs from a certificate's
/// `id-pe-authorityInfoAccess` (`1.3.6.1.5.5.7.1.1`) extension.
pub fn extract_aia_ocsp_urls(cert: &Certificate) -> Vec<String> {
    let Some(exts) = cert.tbs_certificate().extensions() else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for ext in exts {
        if ext.extn_id != ID_PE_AUTHORITY_INFO_ACCESS {
            continue;
        }
        let Ok(entries) = Vec::<AccessDescription>::from_der(ext.extn_value.as_bytes()) else {
            continue;
        };
        for entry in entries.into_iter().take(16) {
            if entry.access_method == ID_AD_OCSP {
                if let Some(uri) = decode_general_name_uri(&entry.access_location) {
                    if is_http_or_https_prefix(&uri) && !urls.contains(&uri) {
                        urls.push(uri);
                    }
                }
            }
        }
    }
    urls
}

/// Extracts `http://` / `https://` CRL Distribution Point URIs from a certificate's
/// `id-ce-cRLDistributionPoints` (`2.5.29.31`) extension.
pub fn extract_cdp_crl_urls(cert: &Certificate) -> Vec<String> {
    let Some(exts) = cert.tbs_certificate().extensions() else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for ext in exts {
        if ext.extn_id != ID_CE_CRL_DISTRIBUTION_POINTS {
            continue;
        }
        let raw = ext.extn_value.as_bytes();
        if prescan_der(raw, false).is_err() {
            continue;
        }
        // CRLDistributionPoints ::= SEQUENCE OF DistributionPoint
        let Some(points) = tlv_children(raw, 0) else {
            continue;
        };
        for (dp_start, dp_end) in points.into_iter().take(16) {
            // DistributionPoint ::= SEQUENCE {
            //   distributionPoint [0] DistributionPointName OPTIONAL, ...
            // }
            let Some(dp_fields) = tlv_children(raw, dp_start) else {
                continue;
            };
            for (f_start, f_end) in dp_fields {
                if f_end > dp_end {
                    break;
                }
                // [0] EXPLICIT DistributionPointName -> tag 0xA0
                if raw.get(f_start) != Some(&0xA0) {
                    continue;
                }
                let Some(dpn_children) = tlv_children(raw, f_start) else {
                    continue;
                };
                for (dpn_start, _) in dpn_children {
                    // fullName [0] IMPLICIT GeneralNames -> tag 0xA0
                    if raw.get(dpn_start) != Some(&0xA0) {
                        continue;
                    }
                    let Some(names) = tlv_children(raw, dpn_start) else {
                        continue;
                    };
                    for (gn_start, gn_end) in names.into_iter().take(16) {
                        if let Ok(any) = Any::from_der(&raw[gn_start..gn_end]) {
                            if let Some(uri) = decode_general_name_uri(&any) {
                                if is_http_or_https_prefix(&uri) && !urls.contains(&uri) {
                                    urls.push(uri);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    urls
}

/// Decodes `GeneralName ::= CHOICE { ..., uniformResourceIdentifier [6] IA5String, ... }`
/// (primitive context-specific tag 6 = `0x86`).
fn decode_general_name_uri(any: &Any) -> Option<String> {
    if any.tag()
        != (Tag::ContextSpecific {
            constructed: false,
            number: der::TagNumber(6),
        })
    {
        return None;
    }
    let bytes = any.value();
    if bytes.is_empty() || bytes.len() > super::settings::MAX_URL_LENGTH {
        return None;
    }
    if !bytes.iter().all(|b| b.is_ascii() && !b.is_ascii_control()) {
        return None;
    }
    String::from_utf8(bytes.to_vec()).ok()
}

fn is_http_or_https_prefix(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}
