//! `SigningKeyHandle` (design §2.7): the only holder of a private key in the application.
//!
//! The key comes from a decoded PKCS#12 file, or (macOS, G3b) is a reference to a Keychain key
//! that never leaves the Keychain, and lives for one signing operation. The handle
//! exposes the public identity and one operation, [`SigningKeyHandle::sign_signed_attributes`],
//! whose input is the DER the broker built itself (`attrs`). There is no export, no `Clone`,
//! no `Debug`, no `Serialize`. The key types zero their memory on drop.
//!
//! RSA signing always uses blinding with the operating system RNG (`getrandom::SysRng`,
//! `try_sign_with_rng`); `rsa` is built without its implicit-RNG feature, so an unblinded path
//! is not compiled in. ECDSA uses RFC 6979 deterministic nonces. Every signature is verified
//! with the public key before it leaves the handle (fault check).

use super::error::{
    BrokerError, SIGNATURE_ALGORITHM_FORBIDDEN, SIGNATURE_ALGORITHM_UNSUPPORTED,
    SIGNATURE_KEY_CERT_MISMATCH, SIGNATURE_SIGNING_FAILED,
};
use super::pkcs12::DecodedPkcs12;
use const_oid::ObjectIdentifier;
use der::{Decode, Encode};
use ecdsa::signature::{RandomizedSigner, Signer, Verifier};
use rsa::pkcs8::DecodePrivateKey;
use x509_cert::Certificate;

pub const MIN_RSA_BITS: usize = crate::signature_verification::cms_verify::MIN_RSA_MODULUS_BITS;
pub const MAX_RSA_BITS: usize = crate::signature_verification::limits::MAX_RSA_MODULUS_BITS;
/// Certificates embedded in the CMS besides the signer.
pub const MAX_CHAIN_CERTIFICATES: usize = 8;

const RSA_ENCRYPTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const CURVE_P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
const CURVE_P384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");

/// The signature profile of a key (design §8, G3 profile).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureAlgorithm {
    /// RSASSA-PKCS1-v1_5 with SHA-256 (`sha256WithRSAEncryption`).
    RsaPkcs1v15Sha256 { bits: u32 },
    /// ECDSA P-256 with SHA-256.
    EcdsaP256Sha256,
    /// ECDSA P-384 with SHA-384.
    EcdsaP384Sha384,
}

impl SignatureAlgorithm {
    pub fn digest(self) -> crate::signature_verification::digest::DigestAlgorithm {
        use crate::signature_verification::digest::DigestAlgorithm;
        match self {
            Self::RsaPkcs1v15Sha256 { .. } | Self::EcdsaP256Sha256 => DigestAlgorithm::Sha256,
            Self::EcdsaP384Sha384 => DigestAlgorithm::Sha384,
        }
    }

    /// The G2 report name (`PdfSignatureReport::signature_algorithm`).
    pub fn report_name(self) -> String {
        match self {
            Self::RsaPkcs1v15Sha256 { bits } => format!("RSA-PKCS1v15-{bits}"),
            Self::EcdsaP256Sha256 => "ECDSA-P256".to_string(),
            Self::EcdsaP384Sha384 => "ECDSA-P384".to_string(),
        }
    }

    /// Upper bound of the encoded signature value in bytes.
    pub fn max_signature_len(self) -> usize {
        match self {
            Self::RsaPkcs1v15Sha256 { bits } => usize::try_from(bits).unwrap_or(MAX_RSA_BITS) / 8,
            // DER ECDSA-Sig-Value: 2 × (scalar + sign byte + 2 header) + 3 header.
            Self::EcdsaP256Sha256 => 72,
            Self::EcdsaP384Sha384 => 104,
        }
    }
}

enum KeyMaterial {
    Rsa(rsa::pkcs1v15::SigningKey<sha2::Sha256>),
    P256(ecdsa::SigningKey<p256::NistP256>),
    P384(ecdsa::SigningKey<p384::NistP384>),
    /// G3b: a Keychain key reference. The key is used through `SecKeyCreateSignature` only;
    /// it is never exported. The system performs RSA blinding and may show its own
    /// authentication prompt (Touch ID or the login password); the app never sees it.
    #[cfg(target_os = "macos")]
    Keychain(security_framework::key::SecKey),
}

// Called by the macOS Keychain source only; compiled everywhere for the shared unit tests.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// The signature algorithm of a certificate's public key, under the G2/G3 key policy.
pub(crate) fn algorithm_of_certificate(
    certificate_der: &[u8],
) -> Result<SignatureAlgorithm, BrokerError> {
    let certificate = Certificate::from_der(certificate_der)
        .map_err(|_| unsupported("İmzalayan sertifikası okunamadı"))?;
    let spki = certificate.tbs_certificate().subject_public_key_info();
    if spki.algorithm.oid == RSA_ENCRYPTION {
        let public = spki
            .to_der()
            .ok()
            .and_then(|der| {
                <rsa::PublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_der(&der).ok()
            })
            .ok_or_else(|| unsupported("RSA açık anahtarı okunamadı"))?;
        let bits = rsa::traits::PublicKeyParts::size(&public).saturating_mul(8);
        if bits < MIN_RSA_BITS {
            return Err(BrokerError::new(
                SIGNATURE_ALGORITHM_FORBIDDEN,
                "RSA anahtarı 2048 bitten kısa",
            ));
        }
        if bits > MAX_RSA_BITS {
            return Err(unsupported("RSA anahtarı 8192 bitten uzun"));
        }
        let bits = u32::try_from(bits).map_err(|_| unsupported("RSA anahtarı okunamadı"))?;
        return Ok(SignatureAlgorithm::RsaPkcs1v15Sha256 { bits });
    }
    if spki.algorithm.oid == EC_PUBLIC_KEY {
        let curve = spki
            .algorithm
            .parameters
            .as_ref()
            .and_then(|parameters| parameters.decode_as::<ObjectIdentifier>().ok());
        return match curve {
            Some(curve) if curve == CURVE_P256 => Ok(SignatureAlgorithm::EcdsaP256Sha256),
            Some(curve) if curve == CURVE_P384 => Ok(SignatureAlgorithm::EcdsaP384Sha384),
            _ => Err(unsupported("Yalnız P-256 ve P-384 eğrileri desteklenir")),
        };
    }
    Err(unsupported(
        "Yalnız RSA ve ECDSA (P-256, P-384) anahtarları desteklenir",
    ))
}

// Called by the macOS Keychain source only; compiled everywhere for the shared unit tests.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
/// Verifies `signature` over `message` with the certificate's public key (fault check of a
/// signature produced outside this process, e.g. by the Keychain).
pub(crate) fn verify_with_certificate(
    certificate_der: &[u8],
    algorithm: SignatureAlgorithm,
    message: &[u8],
    signature: &[u8],
) -> Result<(), BrokerError> {
    let certificate = Certificate::from_der(certificate_der).map_err(|_| signing_failed())?;
    let spki = certificate.tbs_certificate().subject_public_key_info();
    match algorithm {
        SignatureAlgorithm::RsaPkcs1v15Sha256 { .. } => {
            let public = spki
                .to_der()
                .ok()
                .and_then(|der| {
                    <rsa::PublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_der(&der).ok()
                })
                .ok_or_else(signing_failed)?;
            let signature =
                rsa::pkcs1v15::Signature::try_from(signature).map_err(|_| signing_failed())?;
            rsa::pkcs1v15::VerifyingKey::<sha2::Sha256>::new(public)
                .verify(message, &signature)
                .map_err(|_| signing_failed())
        }
        SignatureAlgorithm::EcdsaP256Sha256 => {
            let key = ecdsa::VerifyingKey::<p256::NistP256>::from_sec1_bytes(
                spki.subject_public_key.raw_bytes(),
            )
            .map_err(|_| signing_failed())?;
            let signature = ecdsa::der::Signature::<p256::NistP256>::try_from(signature)
                .map_err(|_| signing_failed())?;
            key.verify(message, &signature)
                .map_err(|_| signing_failed())
        }
        SignatureAlgorithm::EcdsaP384Sha384 => {
            let key = ecdsa::VerifyingKey::<p384::NistP384>::from_sec1_bytes(
                spki.subject_public_key.raw_bytes(),
            )
            .map_err(|_| signing_failed())?;
            let signature = ecdsa::der::Signature::<p384::NistP384>::try_from(signature)
                .map_err(|_| signing_failed())?;
            key.verify(message, &signature)
                .map_err(|_| signing_failed())
        }
    }
}

/// Public part of a signing identity: never secret.
#[derive(Clone)]
pub struct SigningIdentity {
    /// Canonical DER of the signer certificate (from the PKCS#12 file).
    pub certificate_der: Vec<u8>,
    /// The other certificates of the file, file order, at most [`MAX_CHAIN_CERTIFICATES`].
    pub chain_der: Vec<Vec<u8>>,
    pub algorithm: SignatureAlgorithm,
}

/// The private key of one signing operation.
pub struct SigningKeyHandle {
    material: KeyMaterial,
    identity: SigningIdentity,
}

fn private_key_algorithm(
    der: &[u8],
) -> Result<(ObjectIdentifier, Option<ObjectIdentifier>), BrokerError> {
    let info = rsa::pkcs8::PrivateKeyInfoRef::from_der(der).map_err(|_| {
        BrokerError::new(
            SIGNATURE_ALGORITHM_UNSUPPORTED,
            "PKCS#12 özel anahtarı okunamadı",
        )
    })?;
    let curve = info
        .algorithm
        .parameters
        .and_then(|parameters| parameters.decode_as::<ObjectIdentifier>().ok());
    Ok((info.algorithm.oid, curve))
}

fn mismatch() -> BrokerError {
    BrokerError::new(
        SIGNATURE_KEY_CERT_MISMATCH,
        "PKCS#12 dosyasındaki hiçbir sertifika özel anahtarla eşleşmiyor",
    )
}

fn unsupported(message: &'static str) -> BrokerError {
    BrokerError::new(SIGNATURE_ALGORITHM_UNSUPPORTED, message)
}

fn signing_failed() -> BrokerError {
    BrokerError::new(SIGNATURE_SIGNING_FAILED, "İmza değeri üretilemedi")
}

impl SigningKeyHandle {
    /// Builds the handle: decodes the key, checks its algorithm and size, and finds the
    /// certificate whose public key equals the key's.
    pub fn from_pkcs12(decoded: DecodedPkcs12) -> Result<Self, BrokerError> {
        let der = decoded.key.as_bytes();
        let (algorithm_oid, curve) = private_key_algorithm(der)?;
        let certificates: Vec<(Vec<u8>, Certificate)> = decoded
            .certificates
            .iter()
            .filter_map(|der| {
                Certificate::from_der(der)
                    .ok()
                    .map(|cert| (der.clone(), cert))
            })
            .collect();
        let (material, algorithm, signer_index) = if algorithm_oid == RSA_ENCRYPTION {
            let key = rsa::PrivateKey::from_pkcs8_der(der)
                .map_err(|_| unsupported("RSA özel anahtarı okunamadı"))?;
            let public = key.to_public_key();
            let bits = rsa::traits::PublicKeyParts::size(&public).saturating_mul(8);
            if bits < MIN_RSA_BITS {
                return Err(BrokerError::new(
                    SIGNATURE_ALGORITHM_FORBIDDEN,
                    "RSA anahtarı 2048 bitten kısa",
                ));
            }
            if bits > MAX_RSA_BITS {
                return Err(unsupported("RSA anahtarı 8192 bitten uzun"));
            }
            let index = certificates
                .iter()
                .position(|(_, cert)| {
                    cert.tbs_certificate()
                        .subject_public_key_info()
                        .to_der()
                        .ok()
                        .and_then(|spki| {
                            <rsa::PublicKey as rsa::pkcs8::DecodePublicKey>::from_public_key_der(
                                &spki,
                            )
                            .ok()
                        })
                        .is_some_and(|candidate| candidate == public)
                })
                .ok_or_else(mismatch)?;
            let bits = u32::try_from(bits).map_err(|_| unsupported("RSA anahtarı okunamadı"))?;
            (
                KeyMaterial::Rsa(rsa::pkcs1v15::SigningKey::<sha2::Sha256>::new(key)),
                SignatureAlgorithm::RsaPkcs1v15Sha256 { bits },
                index,
            )
        } else if algorithm_oid == EC_PUBLIC_KEY && curve == Some(CURVE_P256) {
            let secret = p256::SecretKey::from_pkcs8_der(der)
                .map_err(|_| unsupported("P-256 özel anahtarı okunamadı"))?;
            let key = ecdsa::SigningKey::<p256::NistP256>::from(secret);
            let public = *key.verifying_key();
            let index = certificates
                .iter()
                .position(|(_, cert)| {
                    let raw = cert
                        .tbs_certificate()
                        .subject_public_key_info()
                        .subject_public_key
                        .raw_bytes();
                    ecdsa::VerifyingKey::<p256::NistP256>::from_sec1_bytes(raw)
                        .is_ok_and(|candidate| candidate == public)
                })
                .ok_or_else(mismatch)?;
            (
                KeyMaterial::P256(key),
                SignatureAlgorithm::EcdsaP256Sha256,
                index,
            )
        } else if algorithm_oid == EC_PUBLIC_KEY && curve == Some(CURVE_P384) {
            let secret = p384::SecretKey::from_pkcs8_der(der)
                .map_err(|_| unsupported("P-384 özel anahtarı okunamadı"))?;
            let key = ecdsa::SigningKey::<p384::NistP384>::from(secret);
            let public = *key.verifying_key();
            let index = certificates
                .iter()
                .position(|(_, cert)| {
                    let raw = cert
                        .tbs_certificate()
                        .subject_public_key_info()
                        .subject_public_key
                        .raw_bytes();
                    ecdsa::VerifyingKey::<p384::NistP384>::from_sec1_bytes(raw)
                        .is_ok_and(|candidate| candidate == public)
                })
                .ok_or_else(mismatch)?;
            (
                KeyMaterial::P384(key),
                SignatureAlgorithm::EcdsaP384Sha384,
                index,
            )
        } else if algorithm_oid == EC_PUBLIC_KEY {
            return Err(unsupported("Yalnız P-256 ve P-384 eğrileri desteklenir"));
        } else {
            return Err(unsupported(
                "Yalnız RSA ve ECDSA (P-256, P-384) anahtarları desteklenir",
            ));
        };
        let certificate_der = certificates
            .get(signer_index)
            .map(|(der, _)| der.clone())
            .ok_or_else(mismatch)?;
        let chain_der = certificates
            .iter()
            .map(|(der, _)| der)
            .filter(|der| **der != certificate_der)
            .take(MAX_CHAIN_CERTIFICATES)
            .fold(Vec::new(), |mut chain: Vec<Vec<u8>>, der| {
                if !chain.contains(der) {
                    chain.push(der.clone());
                }
                chain
            });
        Ok(Self {
            material,
            identity: SigningIdentity {
                certificate_der,
                chain_der,
                algorithm,
            },
        })
    }

    /// G3b: a handle over a Keychain key whose certificate (and chain) the caller found.
    #[cfg(target_os = "macos")]
    pub(crate) fn from_keychain(
        key: security_framework::key::SecKey,
        identity: SigningIdentity,
    ) -> Self {
        Self {
            material: KeyMaterial::Keychain(key),
            identity,
        }
    }

    pub fn identity(&self) -> &SigningIdentity {
        &self.identity
    }

    /// Signs `signed_attributes_der` (the DER `SET` the broker encoded, tag 0x31) and checks
    /// the signature with the public key before returning it.
    pub fn sign_signed_attributes(
        &self,
        signed_attributes_der: &[u8],
    ) -> Result<Vec<u8>, BrokerError> {
        if signed_attributes_der.first() != Some(&0x31) {
            return Err(signing_failed());
        }
        match &self.material {
            KeyMaterial::Rsa(key) => {
                let signature: rsa::pkcs1v15::Signature = key
                    .try_sign_with_rng(&mut getrandom::SysRng, signed_attributes_der)
                    .map_err(|_| signing_failed())?;
                let verifying =
                    rsa::pkcs1v15::VerifyingKey::<sha2::Sha256>::new(key.as_ref().to_public_key());
                verifying
                    .verify(signed_attributes_der, &signature)
                    .map_err(|_| signing_failed())?;
                Ok(rsa::signature::SignatureEncoding::to_vec(&signature))
            }
            KeyMaterial::P256(key) => {
                let signature: ecdsa::der::Signature<p256::NistP256> = key
                    .try_sign(signed_attributes_der)
                    .map_err(|_| signing_failed())?;
                key.verifying_key()
                    .verify(signed_attributes_der, &signature)
                    .map_err(|_| signing_failed())?;
                Ok(signature.as_bytes().to_vec())
            }
            KeyMaterial::P384(key) => {
                let signature: ecdsa::der::Signature<p384::NistP384> = key
                    .try_sign(signed_attributes_der)
                    .map_err(|_| signing_failed())?;
                key.verifying_key()
                    .verify(signed_attributes_der, &signature)
                    .map_err(|_| signing_failed())?;
                Ok(signature.as_bytes().to_vec())
            }
            #[cfg(target_os = "macos")]
            KeyMaterial::Keychain(key) => {
                use security_framework::key::Algorithm;
                let algorithm = match self.identity.algorithm {
                    SignatureAlgorithm::RsaPkcs1v15Sha256 { .. } => {
                        Algorithm::RSASignatureMessagePKCS1v15SHA256
                    }
                    SignatureAlgorithm::EcdsaP256Sha256 => {
                        Algorithm::ECDSASignatureMessageX962SHA256
                    }
                    SignatureAlgorithm::EcdsaP384Sha384 => {
                        Algorithm::ECDSASignatureMessageX962SHA384
                    }
                };
                let signature = key
                    .create_signature(algorithm, signed_attributes_der)
                    .map_err(|error| super::keychain::signing_error(error.code()))?;
                verify_with_certificate(
                    &self.identity.certificate_der,
                    self.identity.algorithm,
                    signed_attributes_der,
                    &signature,
                )?;
                Ok(signature)
            }
        }
    }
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
    use crate::signing_broker::pkcs12::{decode, tests::fixture, tests::PASS};
    use crate::signing_broker::secret::tests::implements;
    use crate::signing_broker::secret::Password;
    use std::marker::PhantomData;

    pub(crate) fn handle(name: &str) -> Result<SigningKeyHandle, BrokerError> {
        let decoded = decode(&fixture(name), &Password::new(PASS.into()))?;
        SigningKeyHandle::from_pkcs12(decoded)
    }

    #[test]
    fn handle_is_not_clone_debug_or_serialize() {
        assert!(!implements!(SigningKeyHandle, Clone));
        assert!(!implements!(SigningKeyHandle, std::fmt::Debug));
        assert!(!implements!(SigningKeyHandle, serde::Serialize));
    }

    #[test]
    fn keys_match_their_certificate_and_carry_the_chain() {
        for (name, algorithm) in [
            (
                "rsa.p12",
                SignatureAlgorithm::RsaPkcs1v15Sha256 { bits: 2048 },
            ),
            ("p256.p12", SignatureAlgorithm::EcdsaP256Sha256),
            ("p384.p12", SignatureAlgorithm::EcdsaP384Sha384),
        ] {
            let handle = handle(name).unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(handle.identity().algorithm, algorithm, "{name}");
            assert_eq!(handle.identity().chain_der.len(), 2, "{name}");
            let certificate = Certificate::from_der(&handle.identity().certificate_der).unwrap();
            assert!(
                certificate
                    .tbs_certificate()
                    .subject()
                    .to_string()
                    .contains("TEST ONLY Signer"),
                "{name}"
            );
        }
    }

    #[test]
    fn a_key_without_its_certificate_is_a_mismatch() {
        assert_eq!(
            handle("key-without-matching-certificate.p12")
                .err()
                .map(|e| e.code),
            Some(SIGNATURE_KEY_CERT_MISMATCH)
        );
    }

    #[test]
    fn short_rsa_keys_are_forbidden() {
        assert_eq!(
            handle("weak-rsa1024.p12").err().map(|e| e.code),
            Some(SIGNATURE_ALGORITHM_FORBIDDEN)
        );
    }

    #[test]
    fn signatures_verify_and_only_der_sets_are_signed() {
        let message = [0x31, 0x03, 0x02, 0x01, 0x05];
        for name in ["rsa.p12", "p256.p12", "p384.p12"] {
            let handle = handle(name).unwrap();
            let signature = handle.sign_signed_attributes(&message).unwrap();
            assert!(signature.len() <= handle.identity().algorithm.max_signature_len());
            assert!(!signature.is_empty());
            assert_eq!(
                handle
                    .sign_signed_attributes(b"\x30\x00")
                    .err()
                    .map(|e| e.code),
                Some(SIGNATURE_SIGNING_FAILED)
            );
        }
        // RFC 6979: ECDSA signatures are deterministic; RSA PKCS#1 v1.5 is too (blinding does
        // not change the value).
        let p256 = handle("p256.p12").unwrap();
        assert_eq!(
            p256.sign_signed_attributes(&message).unwrap(),
            p256.sign_signed_attributes(&message).unwrap()
        );
        let rsa = handle("rsa.p12").unwrap();
        assert_eq!(
            rsa.sign_signed_attributes(&message).unwrap(),
            rsa.sign_signed_attributes(&message).unwrap()
        );
        let _ = PhantomData::<()>;
    }
}
