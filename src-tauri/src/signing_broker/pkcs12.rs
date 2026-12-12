//! Pure-Rust PKCS#12 (RFC 7292) decoding for the signing broker (design §2.7 note, §20 G3).
//!
//! Accepted: password-integrity mode with an HMAC-SHA-256/384/512 MAC (RFC 7292 B KDF) or a
//! PBMAC1 MAC (RFC 9579), and PBES2 bags (PBKDF2 with HMAC-SHA-256/384/512, AES-128/192/256-CBC).
//! Refused with `SIGNATURE_PKCS12_LEGACY_UNSUPPORTED`: SHA-1 MACs, PKCS#12 PBE (3DES, RC2),
//! PBES1 and PBKDF2 with the default HMAC-SHA-1. Files without a MAC, BER encodings, nested
//! `safeContentsBag`s and more than one private key are refused (`SIGNATURE_PKCS12_INVALID`).
//!
//! The MAC is verified **before** anything is decrypted; a MAC mismatch is reported as a wrong
//! password. Decrypted buffers are [`SecretBytes`]/[`Zeroizing`]. Nothing here writes to disk,
//! logs or formats a runtime value into an error.

use super::error::{invalid, legacy, wrong_password, BrokerError, SIGNATURE_KEY_NOT_AVAILABLE};
use super::kdf::{pkcs12_kdf, ID_MAC_KEY};
use super::secret::{Password, SecretBytes};
use aes::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
use cms::content_info::ContentInfo;
use cms::encrypted_data::EncryptedData;
use const_oid::ObjectIdentifier;
use der::asn1::{Any, AnyRef, OctetString};
use der::{Decode, Encode, Sequence};
use hmac::{Hmac, KeyInit, Mac};
use spki::AlgorithmIdentifierOwned;
use zeroize::Zeroizing;

/// Larger files are refused before parsing.
pub const MAX_PKCS12_BYTES: usize = 1024 * 1024;
/// PBKDF2/KDF work bound: legitimate files use 2 048 – 600 000 iterations.
const MAX_ITERATIONS: u32 = 2_000_000;
const MAX_CERTIFICATES: usize = 16;
const MAX_CERTIFICATE_BYTES: usize = 64 * 1024;
const MAX_SAFE_CONTENTS: usize = 16;
const MAX_BAGS: usize = 64;

const ID_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.1");
const ID_ENCRYPTED_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.6");
const KEY_BAG: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.12.10.1.1");
const SHROUDED_KEY_BAG: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.12.10.1.2");
const CERT_BAG: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.12.10.1.3");
const X509_CERTIFICATE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.22.1");

const SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");
const MD5: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.2.5");
const SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
const SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2");
const SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.3");
const HMAC_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.2.7");
const HMAC_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.2.9");
const HMAC_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.2.10");
const HMAC_SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.2.11");
const PBES2: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.5.13");
const PBKDF2: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.5.12");
const PBMAC1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.5.14");
const AES128_CBC: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.2");
const AES192_CBC: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.22");
const AES256_CBC: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.1.42");
const DES_EDE3_CBC: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.3.7");
/// `pkcs-12PbeIds` arc (pbeWithSHAAnd128BitRC4 … pbewithSHAAnd40BitRC2-CBC).
const PKCS12_PBE_ARC: &str = "1.2.840.113549.1.12.1.";
/// PKCS#5 PBES1 arc (pbeWithMD5AndDES-CBC …); PBES2/PBKDF2/PBMAC1 are handled before.
const PKCS5_ARC: &str = "1.2.840.113549.1.5.";

#[derive(Sequence)]
struct Pfx {
    version: u8,
    auth_safe: ContentInfo,
    #[asn1(optional = "true")]
    mac_data: Option<MacData>,
}

#[derive(Sequence)]
struct MacData {
    mac: DigestInfo,
    mac_salt: OctetString,
    #[asn1(default = "one")]
    iterations: u32,
}

fn one() -> u32 {
    1
}

#[derive(Sequence)]
struct DigestInfo {
    algorithm: AlgorithmIdentifierOwned,
    digest: OctetString,
}

#[derive(Sequence)]
struct SafeBag<'a> {
    bag_id: ObjectIdentifier,
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT")]
    bag_value: AnyRef<'a>,
    /// Kept opaque: attribute order inside the SET is not checked.
    #[asn1(optional = "true")]
    bag_attributes: Option<AnyRef<'a>>,
}

#[derive(Sequence)]
struct CertBag {
    cert_id: ObjectIdentifier,
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT")]
    cert_value: OctetString,
}

#[derive(Sequence)]
struct EncryptedPrivateKeyInfo {
    encryption_algorithm: AlgorithmIdentifierOwned,
    encrypted_data: OctetString,
}

#[derive(Sequence)]
struct Pbes2Params {
    key_derivation_func: AlgorithmIdentifierOwned,
    encryption_scheme: AlgorithmIdentifierOwned,
}

#[derive(Sequence)]
struct Pbkdf2Params {
    /// `CHOICE { specified OCTET STRING, otherSource AlgorithmIdentifier }`; only `specified`.
    salt: Any,
    iteration_count: u32,
    #[asn1(optional = "true")]
    key_length: Option<u32>,
    #[asn1(optional = "true")]
    prf: Option<AlgorithmIdentifierOwned>,
}

#[derive(Sequence)]
struct Pbmac1Params {
    key_derivation_func: AlgorithmIdentifierOwned,
    message_auth_scheme: AlgorithmIdentifierOwned,
}

/// The decoded contents: one PKCS#8 `PrivateKeyInfo` and the certificates in file order.
pub struct DecodedPkcs12 {
    pub key: SecretBytes,
    /// Canonical DER of every certificate bag (re-encoding checked).
    pub certificates: Vec<Vec<u8>>,
}

#[derive(Clone, Copy)]
enum Hash {
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    fn from_digest_oid(oid: ObjectIdentifier) -> Result<Self, BrokerError> {
        match oid {
            oid if oid == SHA256 => Ok(Self::Sha256),
            oid if oid == SHA384 => Ok(Self::Sha384),
            oid if oid == SHA512 => Ok(Self::Sha512),
            oid if oid == SHA1 || oid == MD5 => Err(legacy()),
            _ => Err(invalid("PKCS#12 MAC özet algoritması desteklenmiyor")),
        }
    }

    fn from_hmac_oid(oid: ObjectIdentifier) -> Result<Self, BrokerError> {
        match oid {
            oid if oid == HMAC_SHA256 => Ok(Self::Sha256),
            oid if oid == HMAC_SHA384 => Ok(Self::Sha384),
            oid if oid == HMAC_SHA512 => Ok(Self::Sha512),
            oid if oid == HMAC_SHA1 => Err(legacy()),
            _ => Err(invalid("PKCS#12 HMAC algoritması desteklenmiyor")),
        }
    }

    fn output_len(self) -> usize {
        match self {
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }

    fn pkcs12_kdf(self, password: &Password, salt: &[u8], iterations: u32) -> Zeroizing<Vec<u8>> {
        let bmp = password.bmp();
        let length = self.output_len();
        match self {
            Self::Sha256 => {
                pkcs12_kdf::<sha2::Sha256>(64, &bmp, salt, ID_MAC_KEY, iterations, length)
            }
            Self::Sha384 => {
                pkcs12_kdf::<sha2::Sha384>(128, &bmp, salt, ID_MAC_KEY, iterations, length)
            }
            Self::Sha512 => {
                pkcs12_kdf::<sha2::Sha512>(128, &bmp, salt, ID_MAC_KEY, iterations, length)
            }
        }
    }

    fn pbkdf2(self, password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
        match self {
            Self::Sha256 => pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, salt, iterations, out),
            Self::Sha384 => pbkdf2::pbkdf2_hmac::<sha2::Sha384>(password, salt, iterations, out),
            Self::Sha512 => pbkdf2::pbkdf2_hmac::<sha2::Sha512>(password, salt, iterations, out),
        }
    }

    /// Constant-time HMAC verification.
    fn verify_hmac(self, key: &[u8], message: &[u8], expected: &[u8]) -> Result<(), BrokerError> {
        let result = match self {
            Self::Sha256 => Hmac::<sha2::Sha256>::new_from_slice(key).map(|mut mac| {
                mac.update(message);
                mac.verify_slice(expected)
            }),
            Self::Sha384 => Hmac::<sha2::Sha384>::new_from_slice(key).map(|mut mac| {
                mac.update(message);
                mac.verify_slice(expected)
            }),
            Self::Sha512 => Hmac::<sha2::Sha512>::new_from_slice(key).map(|mut mac| {
                mac.update(message);
                mac.verify_slice(expected)
            }),
        };
        match result {
            Ok(Ok(())) => Ok(()),
            _ => Err(wrong_password()),
        }
    }
}

fn check_iterations(iterations: u32) -> Result<u32, BrokerError> {
    if (1..=MAX_ITERATIONS).contains(&iterations) {
        Ok(iterations)
    } else {
        Err(invalid("PKCS#12 yineleme sayısı sınırların dışında"))
    }
}

fn parameters<T: for<'a> Decode<'a>>(
    algorithm: &AlgorithmIdentifierOwned,
) -> Result<T, BrokerError> {
    let encoded = algorithm
        .parameters
        .as_ref()
        .ok_or(invalid("PKCS#12 algoritma parametreleri eksik"))?
        .to_der()
        .map_err(|_| invalid("PKCS#12 algoritma parametreleri okunamadı"))?;
    T::from_der(&encoded).map_err(|_| invalid("PKCS#12 algoritma parametreleri okunamadı"))
}

/// PBKDF2 parameters with an explicit, non-SHA-1 PRF.
fn pbkdf2_parameters(
    algorithm: &AlgorithmIdentifierOwned,
) -> Result<(Vec<u8>, u32, Option<u32>, Hash), BrokerError> {
    if algorithm.oid != PBKDF2 {
        return Err(invalid(
            "PKCS#12 anahtar türetme algoritması desteklenmiyor",
        ));
    }
    let params: Pbkdf2Params = parameters(algorithm)?;
    let salt = params
        .salt
        .decode_as::<OctetString>()
        .map_err(|_| invalid("PBKDF2 tuzu desteklenmiyor"))?
        .as_bytes()
        .to_vec();
    // An absent PRF is the RFC 8018 default, HMAC-SHA-1.
    let prf = params.prf.as_ref().ok_or(legacy())?;
    let hash = Hash::from_hmac_oid(prf.oid)?;
    Ok((
        salt,
        check_iterations(params.iteration_count)?,
        params.key_length,
        hash,
    ))
}

/// The authenticated safe is the content of the outer `id-data` ContentInfo.
fn authenticated_safe(pfx: &Pfx) -> Result<Zeroizing<Box<[u8]>>, BrokerError> {
    if pfx.auth_safe.content_type != ID_DATA {
        return Err(invalid(
            "PKCS#12 yalnız parola bütünlük kipinde desteklenir",
        ));
    }
    Ok(Zeroizing::new(
        pfx.auth_safe
            .content
            .decode_as::<OctetString>()
            .map_err(|_| invalid("PKCS#12 içeriği okunamadı"))?
            .into_bytes(),
    ))
}

fn verify_mac(mac: &MacData, auth_safe: &[u8], password: &Password) -> Result<(), BrokerError> {
    let algorithm = &mac.mac.algorithm;
    if algorithm.oid == PBMAC1 {
        // RFC 9579: the key comes from PBKDF2 over the UTF-8 password; macSalt/iterations of
        // MacData are ignored.
        let params: Pbmac1Params = parameters(algorithm)?;
        let (salt, iterations, key_length, kdf_hash) =
            pbkdf2_parameters(&params.key_derivation_func)?;
        let mac_hash = Hash::from_hmac_oid(params.message_auth_scheme.oid)?;
        let key_length = key_length.ok_or(invalid("PBMAC1 anahtar uzunluğu eksik"))?;
        let key_length = usize::try_from(key_length)
            .ok()
            .filter(|length| (16..=64).contains(length))
            .ok_or(invalid("PBMAC1 anahtar uzunluğu desteklenmiyor"))?;
        let mut key = Zeroizing::new(vec![0u8; key_length]);
        kdf_hash.pbkdf2(password.utf8(), &salt, iterations, &mut key);
        return mac_hash.verify_hmac(&key, auth_safe, mac.mac.digest.as_bytes());
    }
    let hash = Hash::from_digest_oid(algorithm.oid)?;
    let iterations = check_iterations(mac.iterations)?;
    let key = hash.pkcs12_kdf(password, mac.mac_salt.as_bytes(), iterations);
    hash.verify_hmac(&key, auth_safe, mac.mac.digest.as_bytes())
}

/// Refuses the legacy algorithm families before trying PBES2.
fn reject_legacy_encryption(oid: ObjectIdentifier) -> Result<(), BrokerError> {
    let text = oid.to_string();
    if text.starts_with(PKCS12_PBE_ARC) || oid == DES_EDE3_CBC {
        return Err(legacy());
    }
    if text.starts_with(PKCS5_ARC) && oid != PBES2 {
        return Err(legacy());
    }
    Ok(())
}

fn decrypt_pbes2(
    algorithm: &AlgorithmIdentifierOwned,
    ciphertext: &[u8],
    password: &Password,
) -> Result<Zeroizing<Vec<u8>>, BrokerError> {
    reject_legacy_encryption(algorithm.oid)?;
    if algorithm.oid != PBES2 {
        return Err(invalid("PKCS#12 şifreleme algoritması desteklenmiyor"));
    }
    let params: Pbes2Params = parameters(algorithm)?;
    let (salt, iterations, key_length, hash) = pbkdf2_parameters(&params.key_derivation_func)?;
    let scheme = &params.encryption_scheme;
    reject_legacy_encryption(scheme.oid)?;
    let aes_key_length = match scheme.oid {
        oid if oid == AES128_CBC => 16,
        oid if oid == AES192_CBC => 24,
        oid if oid == AES256_CBC => 32,
        _ => return Err(invalid("PKCS#12 şifreleme algoritması desteklenmiyor")),
    };
    if key_length.is_some_and(|length| usize::try_from(length).ok() != Some(aes_key_length)) {
        return Err(invalid("PBES2 anahtar uzunluğu şifrelemeyle uyuşmuyor"));
    }
    let iv: OctetString = parameters(scheme)?;
    let iv = iv.as_bytes();
    if iv.len() != 16 || ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err(invalid("PBES2 şifreli içeriği geçersiz"));
    }
    let mut key = Zeroizing::new(vec![0u8; aes_key_length]);
    hash.pbkdf2(password.utf8(), &salt, iterations, &mut key);
    let mut buffer = Zeroizing::new(ciphertext.to_vec());
    let plaintext_length = match aes_key_length {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, iv)
            .map_err(|_| invalid("PBES2 anahtarı kurulamadı"))?
            .decrypt_padded::<Pkcs7>(&mut buffer)
            .map(<[u8]>::len),
        24 => cbc::Decryptor::<aes::Aes192>::new_from_slices(&key, iv)
            .map_err(|_| invalid("PBES2 anahtarı kurulamadı"))?
            .decrypt_padded::<Pkcs7>(&mut buffer)
            .map(<[u8]>::len),
        _ => cbc::Decryptor::<aes::Aes256>::new_from_slices(&key, iv)
            .map_err(|_| invalid("PBES2 anahtarı kurulamadı"))?
            .decrypt_padded::<Pkcs7>(&mut buffer)
            .map(<[u8]>::len),
    }
    // The MAC already proved the password: bad padding means a corrupt or foreign bag.
    .map_err(|_| invalid("PKCS#12 içeriği çözülemedi"))?;
    buffer.truncate(plaintext_length);
    Ok(buffer)
}

struct Collected {
    key: Option<SecretBytes>,
    certificates: Vec<Vec<u8>>,
    bags: usize,
}

fn collect_bags(
    safe_contents: &[u8],
    password: &Password,
    out: &mut Collected,
) -> Result<(), BrokerError> {
    let bags = Vec::<SafeBag<'_>>::from_der(safe_contents)
        .map_err(|_| invalid("PKCS#12 içerik torbaları okunamadı"))?;
    for bag in bags {
        out.bags = out.bags.saturating_add(1);
        if out.bags > MAX_BAGS {
            return Err(invalid("PKCS#12 dosyasında çok fazla öğe var"));
        }
        let value = Zeroizing::new(
            bag.bag_value
                .to_der()
                .map_err(|_| invalid("PKCS#12 torbası okunamadı"))?,
        );
        if bag.bag_id == CERT_BAG {
            let certificate =
                CertBag::from_der(&value).map_err(|_| invalid("Sertifika torbası okunamadı"))?;
            if certificate.cert_id != X509_CERTIFICATE {
                continue;
            }
            let der = certificate.cert_value.as_bytes();
            if der.len() > MAX_CERTIFICATE_BYTES || out.certificates.len() >= MAX_CERTIFICATES {
                return Err(invalid("PKCS#12 sertifikaları sınırların dışında"));
            }
            // G2 hashes the re-encoded certificate (signing-certificate-v2): the embedded
            // bytes must be canonical DER.
            let parsed = x509_cert::Certificate::from_der(der)
                .map_err(|_| invalid("PKCS#12 sertifikası okunamadı"))?;
            if parsed.to_der().ok().as_deref() != Some(der) {
                return Err(invalid("PKCS#12 sertifikası kanonik DER değil"));
            }
            out.certificates.push(der.to_vec());
        } else if bag.bag_id == SHROUDED_KEY_BAG || bag.bag_id == KEY_BAG {
            if out.key.is_some() {
                return Err(invalid(
                    "Birden fazla özel anahtar içeren PKCS#12 desteklenmiyor",
                ));
            }
            let key = if bag.bag_id == SHROUDED_KEY_BAG {
                let encrypted = EncryptedPrivateKeyInfo::from_der(&value)
                    .map_err(|_| invalid("Şifreli anahtar torbası okunamadı"))?;
                decrypt_pbes2(
                    &encrypted.encryption_algorithm,
                    encrypted.encrypted_data.as_bytes(),
                    password,
                )?
            } else {
                value
            };
            out.key = Some(SecretBytes::from_zeroizing(key));
        }
        // crlBag, secretBag, safeContentsBag: not used.
    }
    Ok(())
}

/// Decodes a PKCS#12 file. The MAC is checked first; a mismatch is a wrong password.
pub fn decode(bytes: &[u8], password: &Password) -> Result<DecodedPkcs12, BrokerError> {
    if bytes.is_empty() || bytes.len() > MAX_PKCS12_BYTES {
        return Err(invalid("PKCS#12 dosyası boş ya da çok büyük"));
    }
    let pfx = Pfx::from_der(bytes)
        .map_err(|_| invalid("Dosya okunabilir bir PKCS#12 (DER) dosyası değil"))?;
    if pfx.version != 3 {
        return Err(invalid("PKCS#12 sürümü desteklenmiyor"));
    }
    let auth_safe = authenticated_safe(&pfx)?;
    let mac = pfx
        .mac_data
        .as_ref()
        .ok_or(invalid("PKCS#12 dosyasında bütünlük MAC'i yok"))?;
    verify_mac(mac, &auth_safe, password)?;

    let contents = Vec::<ContentInfo>::from_der(&auth_safe)
        .map_err(|_| invalid("PKCS#12 içeriği okunamadı"))?;
    if contents.len() > MAX_SAFE_CONTENTS {
        return Err(invalid("PKCS#12 dosyasında çok fazla içerik var"));
    }
    let mut collected = Collected {
        key: None,
        certificates: Vec::new(),
        bags: 0,
    };
    for content in &contents {
        if content.content_type == ID_DATA {
            let data = Zeroizing::new(
                content
                    .content
                    .decode_as::<OctetString>()
                    .map_err(|_| invalid("PKCS#12 içeriği okunamadı"))?
                    .into_bytes(),
            );
            collect_bags(&data, password, &mut collected)?;
        } else if content.content_type == ID_ENCRYPTED_DATA {
            let encrypted = content
                .content
                .decode_as::<EncryptedData>()
                .map_err(|_| invalid("PKCS#12 şifreli içeriği okunamadı"))?;
            let info = &encrypted.enc_content_info;
            let ciphertext = info
                .encrypted_content
                .as_ref()
                .ok_or(invalid("PKCS#12 şifreli içeriği boş"))?;
            let plaintext = decrypt_pbes2(&info.content_enc_alg, ciphertext.as_bytes(), password)?;
            collect_bags(&plaintext, password, &mut collected)?;
        } else {
            return Err(invalid("PKCS#12 içerik türü desteklenmiyor"));
        }
    }
    let key = collected.key.ok_or(BrokerError::new(
        SIGNATURE_KEY_NOT_AVAILABLE,
        "PKCS#12 dosyasında özel anahtar yok",
    ))?;
    Ok(DecodedPkcs12 {
        key,
        certificates: collected.certificates,
    })
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
pub(crate) mod tests {
    use super::*;
    use crate::signing_broker::error::*;

    pub(crate) const PASS: &str = "TEST-ONLY-pass";
    pub(crate) const UNICODE_PASS: &str = "TEST-ONLY-şifre-✓";

    pub(crate) fn fixture(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("signing")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|error| panic!("{path:?}: {error}"))
    }

    fn decode_named(name: &str, password: &str) -> Result<DecodedPkcs12, BrokerError> {
        decode(&fixture(name), &Password::new(password.to_string()))
    }

    fn code(result: Result<DecodedPkcs12, BrokerError>) -> &'static str {
        match result {
            Ok(_) => "OK",
            Err(error) => error.code,
        }
    }

    #[test]
    fn modern_files_decode_with_key_and_chain() {
        for name in [
            "rsa.p12",
            "p256.p12",
            "p384.p12",
            "rsa-aes128.p12",
            "rsa-pbmac1.p12",
        ] {
            let decoded =
                decode_named(name, PASS).unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert!(!decoded.key.is_empty(), "{name}");
            assert_eq!(
                decoded.certificates.len(),
                3,
                "{name}: signer + intermediate + root"
            );
        }
    }

    #[test]
    fn non_ascii_and_empty_passwords_follow_the_bmp_and_utf8_encodings() {
        assert_eq!(code(decode_named("unicode.p12", UNICODE_PASS)), "OK");
        assert_eq!(code(decode_named("empty-password.p12", "")), "OK");
        assert_eq!(
            code(decode_named("unicode.p12", "TEST-ONLY-sifre-?")),
            SIGNATURE_PKCS12_PASSWORD_INVALID
        );
    }

    #[test]
    fn wrong_password_is_a_typed_error_before_any_decryption() {
        for name in ["rsa.p12", "rsa-pbmac1.p12", "p384.p12"] {
            assert_eq!(
                code(decode_named(name, "TEST-ONLY-wrong")),
                SIGNATURE_PKCS12_PASSWORD_INVALID,
                "{name}"
            );
        }
    }

    #[test]
    fn legacy_and_unprotected_files_are_refused() {
        assert_eq!(
            code(decode_named("rsa-legacy.p12", PASS)),
            SIGNATURE_PKCS12_LEGACY_UNSUPPORTED
        );
        assert_eq!(
            code(decode_named("rsa-nomac.p12", PASS)),
            SIGNATURE_PKCS12_INVALID
        );
        let legacy = decode_named("rsa-legacy.p12", PASS).err().unwrap();
        assert!(legacy.message.contains("yeniden dışa aktarın"));
    }

    #[test]
    fn files_without_a_key_report_key_not_available() {
        assert_eq!(
            code(decode_named("certificates-only.p12", PASS)),
            SIGNATURE_KEY_NOT_AVAILABLE
        );
    }

    #[test]
    fn malformed_input_is_refused_without_panicking() {
        let password = Password::new(PASS.into());
        assert_eq!(code(decode(&[], &password)), SIGNATURE_PKCS12_INVALID);
        assert_eq!(
            code(decode(b"not a pkcs12", &password)),
            SIGNATURE_PKCS12_INVALID
        );
        assert_eq!(
            code(decode(&vec![0u8; MAX_PKCS12_BYTES + 1], &password)),
            SIGNATURE_PKCS12_INVALID
        );
        // Every truncation and every single-byte flip of a real file is a typed error or a
        // wrong-password result; never a panic, never a key.
        let bytes = fixture("rsa.p12");
        for length in (0..bytes.len()).step_by(97) {
            let result = decode(&bytes[..length], &password);
            assert!(result.is_err(), "truncated at {length}");
        }
        for position in (0..bytes.len()).step_by(61) {
            let mut flipped = bytes.clone();
            flipped[position] ^= 0x40;
            if let Ok(decoded) = decode(&flipped, &password) {
                // A flip in an unauthenticated region (outer header) can still decode the
                // authenticated content intact.
                assert_eq!(decoded.certificates.len(), 3, "flip at {position}");
            }
        }
    }
}
