//! PAdES B-B signing broker (Prompt 11 G3; pades-architecture-design.md §5.1 Model C, v1.4.0).
//!
//! Runs in the main process and is the **only** place that touches a private key, a PKCS#12
//! file or its password (`tests/signature_surface.rs` enforces the boundary). It never parses
//! a PDF: from the preparation worker it accepts a job-local file name and four integers,
//! hashes those ranges ([`range_hash`]), encodes the `SignedAttributes` itself ([`attrs`]) and
//! signs that encoding ([`key`]). Workers get the signature value, the attributes and the
//! public certificates; they never see key material.
//!
//! Panics: release builds abort on panic, so this module does not rely on unwinding. Lints
//! below deny `unwrap`/`expect`/`panic!`/indexing outside tests; input-derived arithmetic is
//! checked or saturating.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

pub mod attrs;
pub mod error;
mod kdf;
pub mod key;
pub mod keychain;
pub mod pkcs12;
pub mod policy;
pub mod range_hash;
pub mod secret;
pub mod session;

pub use error::BrokerError;
pub use key::{SignatureAlgorithm, SigningIdentity, SigningKeyHandle};
pub use policy::{CertificateWarning, SigningCertificateSummary};
pub use secret::{Password, SecretBytes};

use std::path::Path;

/// Reads a PKCS#12 file chosen by the user: a regular file, at most
/// [`pkcs12::MAX_PKCS12_BYTES`]. The bytes go straight into [`SecretBytes`].
pub fn read_pkcs12_file(path: &Path) -> Result<SecretBytes, BrokerError> {
    use std::io::Read;
    let unreadable = || error::invalid("PKCS#12 dosyası okunamadı");
    let metadata = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !metadata.is_file() {
        return Err(error::invalid("PKCS#12 yolu bir dosya değil"));
    }
    let limit = u64::try_from(pkcs12::MAX_PKCS12_BYTES).unwrap_or(u64::MAX);
    if metadata.len() > limit {
        return Err(error::invalid("PKCS#12 dosyası çok büyük"));
    }
    let file = std::fs::File::open(path).map_err(|_| unreadable())?;
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.len() > pkcs12::MAX_PKCS12_BYTES {
        return Err(error::invalid("PKCS#12 dosyası çok büyük"));
    }
    Ok(SecretBytes::from_zeroizing(bytes))
}

/// Opens a signing identity: decode the PKCS#12, find the key's certificate, apply the
/// certificate policy at `now`. The password is consumed and zeroed.
pub fn open_identity(
    pkcs12: &SecretBytes,
    password: Password,
    now: std::time::SystemTime,
) -> Result<(SigningKeyHandle, SigningCertificateSummary), BrokerError> {
    let decoded = pkcs12::decode(pkcs12.as_bytes(), &password)?;
    drop(password);
    let handle = SigningKeyHandle::from_pkcs12(decoded)?;
    let identity = handle.identity();
    let summary = policy::evaluate(
        &identity.certificate_der,
        identity.chain_der.len(),
        identity.algorithm,
        now,
    )?;
    Ok((handle, summary))
}

/// `inspect_pkcs12_signing_identity`: the summary only; the key is dropped (zeroed) before
/// returning.
pub fn inspect_identity(
    path: &Path,
    password: Password,
) -> Result<SigningCertificateSummary, BrokerError> {
    let bytes = read_pkcs12_file(path)?;
    let (handle, summary) = open_identity(&bytes, password, std::time::SystemTime::now())?;
    drop(handle);
    Ok(summary)
}

/// TEST ONLY (`signing-test-support`): the PKCS#8 key of a PKCS#12 file, so the leak tests
/// can search job files, logs and errors for it. Not compiled into production builds.
#[cfg(feature = "signing-test-support")]
#[doc(hidden)]
pub fn private_key_der_for_leak_test(pkcs12: &[u8], password: &str) -> Option<Vec<u8>> {
    pkcs12::decode(pkcs12, &Password::new(password.to_string()))
        .ok()
        .map(|decoded| decoded.key.as_bytes().to_vec())
}

/// TEST ONLY (`signing-test-support`): the signer certificate of a PKCS#12 file, so the Keychain
/// tests can compute the fingerprint the listing reports. Not compiled into production builds.
#[cfg(feature = "signing-test-support")]
#[doc(hidden)]
pub fn signer_certificate_der_for_test(pkcs12: &[u8], password: &str) -> Option<Vec<u8>> {
    let decoded = pkcs12::decode(pkcs12, &Password::new(password.to_string())).ok()?;
    SigningKeyHandle::from_pkcs12(decoded)
        .ok()
        .map(|handle| handle.identity().certificate_der.clone())
}
