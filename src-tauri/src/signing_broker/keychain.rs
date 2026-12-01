//! macOS Keychain key source of the signing broker (Prompt 11 G3b; design §2.8, v1.5.0).
//!
//! Identities (certificate + private key) are searched with `SecItemCopyMatching`. The private
//! key is a `SecKey` reference that never leaves the Keychain: it is used only through
//! `SecKeyCreateSignature` over the SignedAttributes DER the broker built
//! ([`super::key::SigningKeyHandle::sign_signed_attributes`]). The system shows its own
//! authentication prompt when the key's access control asks for it; the app never sees a
//! password or PIN (§2.9, first priority). Nothing is imported, exported, added or deleted.
//!
//! The certificate chain is the signer plus the Keychain certificates found by walking issuer
//! names (at most [`super::key::MAX_CHAIN_CERTIFICATES`]); no trust evaluation is made (G4).
//! Searches are not cached: listing and signing each search again; signing finds the identity by
//! the SHA-256 fingerprint of its certificate.
//!
//! On other platforms every entry point returns `SIGNATURE_KEY_SOURCE_UNAVAILABLE`.

use super::error::BrokerError;
use super::policy::SigningCertificateSummary;
use serde::{Deserialize, Serialize};

pub const SIGNATURE_KEY_SOURCE_UNAVAILABLE: &str = "SIGNATURE_KEY_SOURCE_UNAVAILABLE";
pub const SIGNATURE_SIGNER_NOT_FOUND: &str = "SIGNATURE_SIGNER_NOT_FOUND";
pub const SIGNATURE_USER_CANCELLED: &str = "SIGNATURE_USER_CANCELLED";
pub const SIGNATURE_PIN_INVALID: &str = "SIGNATURE_PIN_INVALID";

/// Identities listed at most (the Keychain can hold many unrelated certificates).
pub const MAX_LISTED_IDENTITIES: usize = 64;

/// Which keychains are searched. Production: the user's keychain search list.
#[derive(Clone, Debug, Default)]
pub struct KeychainScope {
    /// TEST ONLY (`signing-test-support`): search only these keychain files.
    #[cfg(feature = "signing-test-support")]
    pub keychain_paths: Vec<std::path::PathBuf>,
}

/// One usable identity: its id is the SHA-256 fingerprint of the certificate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeychainIdentitySummary {
    pub id: String,
    pub certificate: SigningCertificateSummary,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeychainIdentityListing {
    pub identities: Vec<KeychainIdentitySummary>,
    /// Identities found but refused by the policy (validity, KeyUsage, algorithm, encoding).
    pub skipped_count: u32,
}

fn unavailable() -> BrokerError {
    BrokerError::new(
        SIGNATURE_KEY_SOURCE_UNAVAILABLE,
        "Anahtar Zinciri bu platformda ya da şu an kullanılamıyor",
    )
}

// Called by the macOS Keychain source only; compiled everywhere for the shared unit tests.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn not_found() -> BrokerError {
    BrokerError::new(
        SIGNATURE_SIGNER_NOT_FOUND,
        "Seçilen imza kimliği Anahtar Zinciri'nde bulunamadı ya da artık kullanılamıyor",
    )
}

// Called by the macOS Keychain source only; compiled everywhere for the shared unit tests.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// Maps a `SecKeyCreateSignature` error code to a typed broker error.
pub(crate) fn signing_error(code: isize) -> BrokerError {
    match code {
        // errSecUserCanceled
        -128 => BrokerError::new(
            SIGNATURE_USER_CANCELLED,
            "Anahtar Zinciri erişimi kullanıcı tarafından iptal edildi",
        ),
        // errSecAuthFailed
        -25293 => BrokerError::new(
            SIGNATURE_PIN_INVALID,
            "Anahtar Zinciri kimlik doğrulaması başarısız oldu",
        ),
        // errSecInteractionNotAllowed
        -25308 => BrokerError::new(
            super::error::SIGNATURE_KEY_NOT_AVAILABLE,
            "Anahtar Zinciri şu an kullanıcı etkileşimine izin vermiyor (kilitli olabilir)",
        ),
        _ => BrokerError::new(
            super::error::SIGNATURE_SIGNING_FAILED,
            "Anahtar Zinciri imza değeri üretemedi",
        ),
    }
}

// Called by the macOS Keychain source only; compiled everywhere for the shared unit tests.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// The issuer-name chain of `signer_der` among `candidates` (DER), signer excluded.
pub(crate) fn issuer_chain(signer_der: &[u8], candidates: &[Vec<u8>]) -> Vec<Vec<u8>> {
    use der::Decode;
    use x509_cert::Certificate;
    let parsed: Vec<(&Vec<u8>, Certificate)> = candidates
        .iter()
        .filter_map(|der| Certificate::from_der(der).ok().map(|cert| (der, cert)))
        .collect();
    let Ok(mut current) = Certificate::from_der(signer_der) else {
        return Vec::new();
    };
    let mut chain: Vec<Vec<u8>> = Vec::new();
    while chain.len() < super::key::MAX_CHAIN_CERTIFICATES {
        let tbs = current.tbs_certificate();
        if tbs.subject() == tbs.issuer() {
            break;
        }
        let next = parsed.iter().find(|(der, candidate)| {
            candidate.tbs_certificate().subject() == tbs.issuer()
                && der.as_slice() != signer_der
                && !chain.contains(der)
        });
        let Some((der, candidate)) = next else {
            break;
        };
        chain.push((*der).clone());
        current = candidate.clone();
    }
    chain
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use crate::signing_broker::key::{algorithm_of_certificate, SigningIdentity, SigningKeyHandle};
    use crate::signing_broker::policy;
    use security_framework::identity::SecIdentity;
    use security_framework::item::{ItemClass, ItemSearchOptions, Limit, Reference, SearchResult};
    use sha2::Digest;
    use std::time::SystemTime;

    /// errSecItemNotFound: an empty search, not a failure.
    const ITEM_NOT_FOUND: i32 = -25300;

    fn search(scope: &KeychainScope, class: ItemClass) -> Result<Vec<Reference>, BrokerError> {
        let mut options = ItemSearchOptions::new();
        options.class(class).load_refs(true).limit(Limit::All);
        #[cfg(feature = "signing-test-support")]
        let keychains = scope
            .keychain_paths
            .iter()
            .map(security_framework::os::macos::keychain::SecKeychain::open)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| unavailable())?;
        #[cfg(feature = "signing-test-support")]
        if !keychains.is_empty() {
            options.keychains(&keychains);
        }
        #[cfg(not(feature = "signing-test-support"))]
        let _ = scope;
        match options.search() {
            Ok(results) => Ok(results
                .into_iter()
                .filter_map(|result| match result {
                    SearchResult::Ref(reference) => Some(reference),
                    _ => None,
                })
                .collect()),
            Err(error) if error.code() == ITEM_NOT_FOUND => Ok(Vec::new()),
            Err(_) => Err(unavailable()),
        }
    }

    /// `(fingerprint, certificate DER, identity)` of every identity whose certificate is
    /// canonical DER (G2 hashes the re-encoded certificate). Deduplicated by fingerprint.
    fn find_identities(
        scope: &KeychainScope,
    ) -> Result<Vec<(String, Vec<u8>, SecIdentity)>, BrokerError> {
        use der::{Decode, Encode};
        let mut out: Vec<(String, Vec<u8>, SecIdentity)> = Vec::new();
        for reference in search(scope, ItemClass::identity())? {
            let Reference::Identity(identity) = reference else {
                continue;
            };
            let Ok(certificate) = identity.certificate() else {
                continue;
            };
            let der = certificate.to_der();
            let canonical = x509_cert::Certificate::from_der(&der)
                .ok()
                .and_then(|parsed| parsed.to_der().ok())
                .is_some_and(|encoded| encoded == der);
            if !canonical {
                continue;
            }
            let fingerprint = crate::hex_lower(sha2::Sha256::digest(&der));
            if out.iter().any(|(existing, _, _)| *existing == fingerprint) {
                continue;
            }
            out.push((fingerprint, der, identity));
        }
        Ok(out)
    }

    fn certificates(scope: &KeychainScope) -> Result<Vec<Vec<u8>>, BrokerError> {
        Ok(search(scope, ItemClass::certificate())?
            .into_iter()
            .filter_map(|reference| match reference {
                Reference::Certificate(certificate) => Some(certificate.to_der()),
                _ => None,
            })
            .collect())
    }

    pub fn list_identities(
        scope: &KeychainScope,
        now: SystemTime,
    ) -> Result<KeychainIdentityListing, BrokerError> {
        let all_certificates = certificates(scope)?;
        let mut identities = Vec::new();
        let mut skipped: u32 = 0;
        for (fingerprint, der, _) in find_identities(scope)? {
            let summary = algorithm_of_certificate(&der).and_then(|algorithm| {
                let chain = issuer_chain(&der, &all_certificates);
                policy::evaluate(&der, chain.len(), algorithm, now)
            });
            match summary {
                Ok(certificate) if identities.len() < MAX_LISTED_IDENTITIES => {
                    identities.push(KeychainIdentitySummary {
                        id: fingerprint,
                        certificate,
                    });
                }
                _ => skipped = skipped.saturating_add(1),
            }
        }
        identities.sort_by(|left, right| left.certificate.subject.cmp(&right.certificate.subject));
        Ok(KeychainIdentityListing {
            identities,
            skipped_count: skipped,
        })
    }

    pub fn open_identity(
        scope: &KeychainScope,
        fingerprint: &str,
        now: SystemTime,
    ) -> Result<(SigningKeyHandle, SigningCertificateSummary), BrokerError> {
        let (_, der, identity) = find_identities(scope)?
            .into_iter()
            .find(|(candidate, _, _)| candidate == fingerprint)
            .ok_or_else(not_found)?;
        let algorithm = algorithm_of_certificate(&der)?;
        let chain = issuer_chain(&der, &certificates(scope)?);
        let summary = policy::evaluate(&der, chain.len(), algorithm, now)?;
        let key = identity.private_key().map_err(|_| not_found())?;
        let handle = SigningKeyHandle::from_keychain(
            key,
            SigningIdentity {
                certificate_der: der,
                chain_der: chain,
                algorithm,
            },
        );
        Ok((handle, summary))
    }
}

#[cfg(target_os = "macos")]
pub use platform::{list_identities, open_identity};

#[cfg(not(target_os = "macos"))]
pub fn list_identities(
    _scope: &KeychainScope,
    _now: std::time::SystemTime,
) -> Result<KeychainIdentityListing, BrokerError> {
    Err(unavailable())
}

#[cfg(not(target_os = "macos"))]
pub fn open_identity(
    _scope: &KeychainScope,
    _fingerprint: &str,
    _now: std::time::SystemTime,
) -> Result<(super::key::SigningKeyHandle, SigningCertificateSummary), BrokerError> {
    Err(unavailable())
}

/// A fingerprint as the UI sends it: 64 lowercase hex.
pub fn is_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;
    use crate::signing_broker::pkcs12::{decode, tests::fixture, tests::PASS};
    use crate::signing_broker::secret::Password;

    fn certificates(name: &str) -> Vec<Vec<u8>> {
        decode(&fixture(name), &Password::new(PASS.into()))
            .unwrap()
            .certificates
    }

    fn subject(der: &[u8]) -> String {
        use der::Decode;
        x509_cert::Certificate::from_der(der)
            .unwrap()
            .tbs_certificate()
            .subject()
            .to_string()
    }

    #[test]
    fn the_chain_walks_issuer_names_up_to_the_root() {
        let all = certificates("rsa.p12");
        let signer = all
            .iter()
            .find(|der| subject(der).contains("Signer RSA"))
            .unwrap()
            .clone();
        // Unrelated certificates in the Keychain are ignored.
        let mut keychain = certificates("p256.p12");
        keychain.extend(all.clone());
        let chain = issuer_chain(&signer, &keychain);
        assert_eq!(chain.len(), 2);
        assert!(subject(&chain[0]).contains("Intermediate CA"));
        assert!(subject(&chain[1]).contains("Root CA"));
        // Without the intermediate the walk stops: no gap is bridged.
        let without: Vec<Vec<u8>> = keychain
            .into_iter()
            .filter(|der| !subject(der).contains("Intermediate"))
            .collect();
        assert!(issuer_chain(&signer, &without).is_empty());
        // A self-issued signer has no chain.
        let root = all
            .iter()
            .find(|der| subject(der).contains("Root CA"))
            .unwrap();
        assert!(issuer_chain(root, &all).is_empty());
    }

    #[test]
    fn keychain_errors_are_typed_and_fingerprints_are_checked() {
        assert_eq!(signing_error(-128).code, SIGNATURE_USER_CANCELLED);
        assert_eq!(signing_error(-25293).code, SIGNATURE_PIN_INVALID);
        assert_eq!(
            signing_error(-25308).code,
            crate::signing_broker::error::SIGNATURE_KEY_NOT_AVAILABLE
        );
        assert_eq!(
            signing_error(-1).code,
            crate::signing_broker::error::SIGNATURE_SIGNING_FAILED
        );
        assert!(is_fingerprint(&"ab".repeat(32)));
        assert!(!is_fingerprint(&"AB".repeat(32)));
        assert!(!is_fingerprint("ab"));
    }

    #[test]
    fn verify_with_certificate_rejects_a_foreign_signature() {
        use crate::signing_broker::key::{verify_with_certificate, SigningKeyHandle};
        let handle = SigningKeyHandle::from_pkcs12(
            decode(&fixture("p256.p12"), &Password::new(PASS.into())).unwrap(),
        )
        .unwrap();
        let message = [0x31, 0x00];
        let signature = handle.sign_signed_attributes(&message).unwrap();
        let identity = handle.identity();
        verify_with_certificate(
            &identity.certificate_der,
            identity.algorithm,
            &message,
            &signature,
        )
        .unwrap();
        let other = SigningKeyHandle::from_pkcs12(
            decode(&fixture("rsa.p12"), &Password::new(PASS.into())).unwrap(),
        )
        .unwrap();
        assert!(verify_with_certificate(
            &other.identity().certificate_der,
            other.identity().algorithm,
            &message,
            &signature
        )
        .is_err());
    }
}
