//! Comprehensive unit tests for `signature_trust` (RFC 5280 chain building & validation,
//! trust settings validation, Linux PEM bundle loading, and macOS read-only platform store).
//!
//! All synthetic certificates are generated deterministically in-memory using pure ECDSA scalar
//! arithmetic (`p256`/`p384`) or read from committed TEST-ONLY fixtures; real OS keychains/trust
//! stores are NEVER mutated.

use super::chain::{
    evaluate_chain, EvaluationTime, TrustAnchorStatus, TrustChainBuildStatus, TrustEkuStatus,
    TrustEvaluationDetail, TrustKeyUsageStatus, TrustOverallStatus, TrustPolicyLimits,
    TrustPolicyStatus, TrustRevocationStatus, TrustValidityStatus,
};
#[cfg(target_os = "macos")]
use super::platform_store::load_platform_trust_anchors;
use super::platform_store::{
    load_anchors_from_pem_bundle_bytes, load_anchors_from_pem_bundle_file, PlatformStoreStatus,
    TrustAnchor, TrustStoreSource,
};
use super::settings::{
    parse_trust_anchor_bytes, validate_settings, SignatureTrustSettings, TrustSettingsError,
    MAX_CUSTOM_TRUST_ANCHORS,
};
use super::{evaluate_trust_with_settings, evaluate_trust_with_test_anchors};
use const_oid::ObjectIdentifier;
use der::asn1::{Any, BitString, OctetString, Uint, UtcTime};
use der::{Decode, Encode, Sequence};
use p256::elliptic_curve::ops::Reduce as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use sha2::Digest;
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};
use std::str::FromStr;
use x509_cert::ext::pkix::{
    AuthorityKeyIdentifier, BasicConstraints, ExtendedKeyUsage, KeyUsage, KeyUsages,
    SubjectKeyIdentifier,
};
use x509_cert::ext::Extension;
use x509_cert::name::Name;
use x509_cert::time::Time;

const EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const CURVE_P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
const CURVE_P384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");
const ECDSA_WITH_SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.1");
const ECDSA_WITH_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2");
const ECDSA_WITH_SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.3");

const EXT_SKI: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.14");
const EXT_KEY_USAGE: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.15");
const EXT_BASIC_CONSTRAINTS: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.19");
const EXT_CRL_DISTRIBUTION_POINTS: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.31");
const EXT_CERTIFICATE_POLICIES: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.32");
const EXT_AKI: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.35");
const EXT_EKU: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.5.29.37");
const EXT_AUTHORITY_INFO_ACCESS: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.1.1");
const EXT_UNKNOWN_CUSTOM: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.3.4.5.6.7.8.9");

const EKU_SERVER_AUTH: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.1");
const EKU_EMAIL_PROTECTION: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.4");
const EKU_DOCUMENT_SIGNING: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.3.36");
const EKU_ADOBE_DOCS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113583.1.1.5");

/// 2027-06-01T00:00:00Z — comfortably inside 2026..2046 validity windows.
const T_VALID_NOW: u64 = 1_811_808_000;
/// 2025-01-01T00:00:00Z — before 2026-01-01.
const T_BEFORE_2026: u64 = 1_735_689_600;
/// 2048-01-01T00:00:00Z — after 2046-01-01.
const T_AFTER_2046: u64 = 2_461_449_600;

// ---------------------------------------------------------------------------
// Deterministic synthetic X.509 certificate generator (P-256 / P-384)
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum TestKeyPair {
    P256 {
        scalar_bytes: [u8; 32],
        pub_sec1: Vec<u8>,
    },
    P384 {
        scalar_bytes: [u8; 48],
        pub_sec1: Vec<u8>,
    },
}

impl TestKeyPair {
    fn p256(label: &str) -> Self {
        let digest = sha2::Sha256::digest(format!("G4-TEST-P256:{label}").as_bytes());
        let mut scalar_bytes = [0u8; 32];
        scalar_bytes.copy_from_slice(&digest);
        let d = p256::Scalar::reduce(&p256::FieldBytes::from(scalar_bytes));
        let affine = (p256::ProjectivePoint::GENERATOR * d).to_affine();
        let pk = p256::PublicKey::from_affine(affine).unwrap();
        let pub_sec1 = pk.to_sec1_point(false).as_bytes().to_vec();
        Self::P256 {
            scalar_bytes,
            pub_sec1,
        }
    }

    fn p384(label: &str) -> Self {
        let digest = sha2::Sha384::digest(format!("G4-TEST-P384:{label}").as_bytes());
        let mut scalar_bytes = [0u8; 48];
        scalar_bytes.copy_from_slice(&digest);
        let d = p384::Scalar::reduce(&p384::FieldBytes::from(scalar_bytes));
        let affine = (p384::ProjectivePoint::GENERATOR * d).to_affine();
        let pk = p384::PublicKey::from_affine(affine).unwrap();
        let pub_sec1 = pk.to_sec1_point(false).as_bytes().to_vec();
        Self::P384 {
            scalar_bytes,
            pub_sec1,
        }
    }

    fn spki(&self) -> SubjectPublicKeyInfoOwned {
        let (curve, point) = match self {
            Self::P256 { pub_sec1, .. } => (CURVE_P256, pub_sec1.as_slice()),
            Self::P384 { pub_sec1, .. } => (CURVE_P384, pub_sec1.as_slice()),
        };
        SubjectPublicKeyInfoOwned {
            algorithm: AlgorithmIdentifierOwned {
                oid: EC_PUBLIC_KEY,
                parameters: Some(Any::encode_from(&curve).unwrap()),
            },
            subject_public_key: BitString::from_bytes(point).unwrap(),
        }
    }

    fn key_id(&self) -> Vec<u8> {
        let raw = match self {
            Self::P256 { pub_sec1, .. } | Self::P384 { pub_sec1, .. } => pub_sec1.as_slice(),
        };
        sha2::Sha256::digest(raw)[..20].to_vec()
    }

    fn default_sig_alg(&self) -> AlgorithmIdentifierOwned {
        let oid = match self {
            Self::P256 { .. } => ECDSA_WITH_SHA256,
            Self::P384 { .. } => ECDSA_WITH_SHA384,
        };
        AlgorithmIdentifierOwned {
            oid,
            parameters: None,
        }
    }

    fn sign_tbs(&self, tbs: &[u8]) -> Vec<u8> {
        #[derive(Sequence)]
        struct EcdsaDerSig {
            r: Uint,
            s: Uint,
        }

        match self {
            Self::P256 { scalar_bytes, .. } => {
                let d = p256::Scalar::reduce(&p256::FieldBytes::from(*scalar_bytes));
                let z_hash = sha2::Sha256::digest(tbs);
                let mut z_arr = [0u8; 32];
                z_arr.copy_from_slice(&z_hash);
                let z = p256::Scalar::reduce(&p256::FieldBytes::from(z_arr));

                // Deterministic nonce k = H(d || z || "nonce")
                let mut k_hasher = sha2::Sha256::new();
                k_hasher.update(scalar_bytes);
                k_hasher.update(z_arr);
                k_hasher.update(b"g4-test-nonce");
                let k_digest = k_hasher.finalize();
                let mut k_arr = [0u8; 32];
                k_arr.copy_from_slice(&k_digest);
                let k = p256::Scalar::reduce(&p256::FieldBytes::from(k_arr));

                let r_affine = (p256::ProjectivePoint::GENERATOR * k).to_affine();
                let r_pk = p256::PublicKey::from_affine(r_affine).unwrap();
                let r_sec1 = r_pk.to_sec1_point(false);
                let mut rx = [0u8; 32];
                rx.copy_from_slice(&r_sec1.as_bytes()[1..33]);
                let r = p256::Scalar::reduce(&p256::FieldBytes::from(rx));
                let k_inv = k.invert().unwrap();
                let s = k_inv * (z + r * d);

                EcdsaDerSig {
                    r: Uint::new(&r.to_bytes()).unwrap(),
                    s: Uint::new(&s.to_bytes()).unwrap(),
                }
                .to_der()
                .unwrap()
            }
            Self::P384 { scalar_bytes, .. } => {
                let d = p384::Scalar::reduce(&p384::FieldBytes::from(*scalar_bytes));
                let z_hash = sha2::Sha384::digest(tbs);
                let mut z_arr = [0u8; 48];
                z_arr.copy_from_slice(&z_hash);
                let z = p384::Scalar::reduce(&p384::FieldBytes::from(z_arr));

                let mut k_hasher = sha2::Sha384::new();
                k_hasher.update(scalar_bytes);
                k_hasher.update(z_arr);
                k_hasher.update(b"g4-test-nonce");
                let k_digest = k_hasher.finalize();
                let mut k_arr = [0u8; 48];
                k_arr.copy_from_slice(&k_digest);
                let k = p384::Scalar::reduce(&p384::FieldBytes::from(k_arr));

                let r_affine = (p384::ProjectivePoint::GENERATOR * k).to_affine();
                let r_pk = p384::PublicKey::from_affine(r_affine).unwrap();
                let r_sec1 = r_pk.to_sec1_point(false);
                let mut rx = [0u8; 48];
                rx.copy_from_slice(&r_sec1.as_bytes()[1..49]);
                let r = p384::Scalar::reduce(&p384::FieldBytes::from(rx));
                let k_inv = k.invert().unwrap();
                let s = k_inv * (z + r * d);

                EcdsaDerSig {
                    r: Uint::new(&r.to_bytes()).unwrap(),
                    s: Uint::new(&s.to_bytes()).unwrap(),
                }
                .to_der()
                .unwrap()
            }
        }
    }
}

#[derive(Sequence)]
struct RawValidity {
    not_before: Time,
    not_after: Time,
}

#[derive(Sequence)]
struct RawTbs {
    #[asn1(context_specific = "0", tag_mode = "EXPLICIT")]
    version: u8,
    serial: Uint,
    signature: AlgorithmIdentifierOwned,
    issuer: Name,
    validity: RawValidity,
    subject: Name,
    spki: SubjectPublicKeyInfoOwned,
    #[asn1(context_specific = "3", tag_mode = "EXPLICIT", optional = "true")]
    extensions: Option<Vec<Extension>>,
}

#[derive(Sequence)]
struct RawCert {
    tbs: Any,
    sig_alg: AlgorithmIdentifierOwned,
    sig: BitString,
}

struct CertSpec {
    subject_cn: String,
    issuer_cn: String,
    serial: u8,
    not_before_year: u16,
    not_after_year: u16,
    basic_constraints: Option<(bool, Option<u8>, bool)>, // (ca, path_len, critical)
    key_usage: Option<KeyUsage>,
    eku: Option<Vec<ObjectIdentifier>>,
    extra_extensions: Vec<Extension>,
    override_sig_oid: Option<ObjectIdentifier>,
    include_aki: bool,
}

impl CertSpec {
    fn root(cn: &str, serial: u8) -> Self {
        Self {
            subject_cn: cn.into(),
            issuer_cn: cn.into(),
            serial,
            not_before_year: 2026,
            not_after_year: 2046,
            basic_constraints: Some((true, None, true)),
            key_usage: Some(KeyUsage(KeyUsages::KeyCertSign | KeyUsages::CRLSign)),
            eku: None,
            extra_extensions: Vec::new(),
            override_sig_oid: None,
            include_aki: false,
        }
    }

    fn intermediate(cn: &str, issuer_cn: &str, serial: u8, path_len: Option<u8>) -> Self {
        Self {
            subject_cn: cn.into(),
            issuer_cn: issuer_cn.into(),
            serial,
            not_before_year: 2026,
            not_after_year: 2046,
            basic_constraints: Some((true, path_len, true)),
            key_usage: Some(KeyUsage(KeyUsages::KeyCertSign | KeyUsages::CRLSign)),
            eku: None,
            extra_extensions: Vec::new(),
            override_sig_oid: None,
            include_aki: true,
        }
    }

    fn leaf(cn: &str, issuer_cn: &str, serial: u8) -> Self {
        Self {
            subject_cn: cn.into(),
            issuer_cn: issuer_cn.into(),
            serial,
            not_before_year: 2026,
            not_after_year: 2046,
            basic_constraints: Some((false, None, true)),
            key_usage: Some(KeyUsage(
                KeyUsages::DigitalSignature | KeyUsages::NonRepudiation,
            )),
            eku: None,
            extra_extensions: Vec::new(),
            override_sig_oid: None,
            include_aki: true,
        }
    }
}

fn utc_jan1(year: u16) -> Time {
    Time::UtcTime(
        UtcTime::from_date_time(der::DateTime::new(year, 1, 1, 0, 0, 0).unwrap()).unwrap(),
    )
}

fn make_cert(spec: &CertSpec, subject_key: &TestKeyPair, issuer_key: &TestKeyPair) -> Vec<u8> {
    let mut exts = Vec::new();
    if let Some((ca, path_len_constraint, critical)) = spec.basic_constraints {
        let bc = BasicConstraints {
            ca,
            path_len_constraint,
        };
        exts.push(Extension {
            extn_id: EXT_BASIC_CONSTRAINTS,
            critical,
            extn_value: OctetString::new(bc.to_der().unwrap()).unwrap(),
        });
    }
    if let Some(ku) = &spec.key_usage {
        exts.push(Extension {
            extn_id: EXT_KEY_USAGE,
            critical: true,
            extn_value: OctetString::new(ku.to_der().unwrap()).unwrap(),
        });
    }
    if let Some(eku_oids) = &spec.eku {
        exts.push(Extension {
            extn_id: EXT_EKU,
            critical: false,
            extn_value: OctetString::new(ExtendedKeyUsage(eku_oids.clone()).to_der().unwrap())
                .unwrap(),
        });
    }
    let ski = SubjectKeyIdentifier(OctetString::new(subject_key.key_id()).unwrap());
    exts.push(Extension {
        extn_id: EXT_SKI,
        critical: false,
        extn_value: OctetString::new(ski.to_der().unwrap()).unwrap(),
    });
    if spec.include_aki {
        let aki = AuthorityKeyIdentifier {
            key_identifier: Some(OctetString::new(issuer_key.key_id()).unwrap()),
            authority_cert_issuer: None,
            authority_cert_serial_number: None,
        };
        exts.push(Extension {
            extn_id: EXT_AKI,
            critical: false,
            extn_value: OctetString::new(aki.to_der().unwrap()).unwrap(),
        });
    }
    exts.extend(spec.extra_extensions.clone());

    let sig_alg = match spec.override_sig_oid {
        Some(oid) => AlgorithmIdentifierOwned {
            oid,
            parameters: None,
        },
        None => issuer_key.default_sig_alg(),
    };

    let tbs = RawTbs {
        version: 2,
        serial: Uint::new(&[spec.serial]).unwrap(),
        signature: sig_alg.clone(),
        issuer: Name::from_str(&format!("CN={},O=TEST ONLY,C=TR", spec.issuer_cn)).unwrap(),
        validity: RawValidity {
            not_before: utc_jan1(spec.not_before_year),
            not_after: utc_jan1(spec.not_after_year),
        },
        subject: Name::from_str(&format!("CN={},O=TEST ONLY,C=TR", spec.subject_cn)).unwrap(),
        spki: subject_key.spki(),
        extensions: if exts.is_empty() { None } else { Some(exts) },
    };
    let tbs_der = tbs.to_der().unwrap();
    let sig_bytes = issuer_key.sign_tbs(&tbs_der);

    RawCert {
        tbs: Any::from_der(&tbs_der).unwrap(),
        sig_alg,
        sig: BitString::from_bytes(&sig_bytes).unwrap(),
    }
    .to_der()
    .unwrap()
}

fn anchor_of(der: Vec<u8>) -> TrustAnchor {
    TrustAnchor::from_der(der, TrustStoreSource::TestOverride).unwrap()
}

fn pem_to_der(pem: &str) -> Vec<u8> {
    use base64::Engine as _;
    let b64: String = pem
        .lines()
        .filter(|line| !line.trim().starts_with("-----"))
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .unwrap()
}

// ---------------------------------------------------------------------------
// 1. Valid chains (RSA 3-level, ECDSA P-256 2-level & 3-level, ECDSA P-384 3-level)
// ---------------------------------------------------------------------------

#[test]
fn valid_rsa_3_level_chain_is_trusted() {
    let root_der = pem_to_der(include_str!(
        "../../tests/fixtures/signing/TEST-ONLY-root-ca.crt"
    ));
    let int_der = pem_to_der(include_str!(
        "../../tests/fixtures/signing/TEST-ONLY-intermediate-ca.crt"
    ));
    let leaf_der = pem_to_der(include_str!(
        "../../tests/fixtures/signing/TEST-ONLY-signer-rsa.crt"
    ));

    let detail = evaluate_trust_with_test_anchors(
        &leaf_der,
        &[int_der],
        &[anchor_of(root_der)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );

    assert_eq!(
        detail.overall_status,
        TrustOverallStatus::Trusted,
        "{detail:?}"
    );
    assert_eq!(detail.chain_status, TrustChainBuildStatus::Built);
    assert_eq!(detail.validity_status, TrustValidityStatus::Within);
    assert_eq!(detail.key_usage_status, TrustKeyUsageStatus::Valid);
    assert_eq!(detail.eku_status, TrustEkuStatus::NotPresent);
    assert_eq!(detail.policy_status, TrustPolicyStatus::Ok);
    assert_eq!(detail.revocation_status, TrustRevocationStatus::NotChecked);
    assert_eq!(detail.chain_subjects.len(), 3);
    assert_eq!(detail.chain_fingerprints_sha256.len(), 3);
    assert!(matches!(
        detail.anchor_status,
        TrustAnchorStatus::TrustedRoot {
            store: TrustStoreSource::TestOverride,
            ..
        }
    ));
}

#[test]
fn valid_ecdsa_p256_2_level_and_3_level_chains_are_trusted() {
    let root_key = TestKeyPair::p256("root-256");
    let int_key = TestKeyPair::p256("int-256");
    let leaf_key = TestKeyPair::p256("leaf-256");

    let root = make_cert(&CertSpec::root("Test Root P256", 1), &root_key, &root_key);
    // 2-level chain: leaf directly issued by root.
    let leaf_2 = make_cert(
        &CertSpec::leaf("Test Leaf 2L", "Test Root P256", 2),
        &leaf_key,
        &root_key,
    );
    let detail_2 = evaluate_trust_with_test_anchors(
        &leaf_2,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(
        detail_2.overall_status,
        TrustOverallStatus::Trusted,
        "{detail_2:?}"
    );
    assert_eq!(detail_2.chain_subjects.len(), 2);

    // 3-level chain with duplicate intermediate in input (must deduplicate cleanly).
    let inter = make_cert(
        &CertSpec::intermediate("Test Int P256", "Test Root P256", 3, Some(0)),
        &int_key,
        &root_key,
    );
    let mut leaf_spec = CertSpec::leaf("Test Leaf 3L", "Test Int P256", 4);
    leaf_spec.eku = Some(vec![EKU_DOCUMENT_SIGNING]);
    let leaf_3 = make_cert(&leaf_spec, &leaf_key, &int_key);

    let detail_3 = evaluate_trust_with_test_anchors(
        &leaf_3,
        &[inter.clone(), inter],
        &[anchor_of(root)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(
        detail_3.overall_status,
        TrustOverallStatus::Trusted,
        "{detail_3:?}"
    );
    assert_eq!(detail_3.eku_status, TrustEkuStatus::Compatible);
    assert_eq!(detail_3.chain_subjects.len(), 3);
}

#[test]
fn valid_ecdsa_p384_3_level_chain_is_trusted() {
    let root_key = TestKeyPair::p384("root-384");
    let int_key = TestKeyPair::p384("int-384");
    let leaf_key = TestKeyPair::p384("leaf-384");

    let root = make_cert(&CertSpec::root("Test Root P384", 1), &root_key, &root_key);
    let inter = make_cert(
        &CertSpec::intermediate("Test Int P384", "Test Root P384", 2, Some(0)),
        &int_key,
        &root_key,
    );
    let mut leaf_spec = CertSpec::leaf("Test Leaf P384", "Test Int P384", 3);
    leaf_spec.eku = Some(vec![EKU_ADOBE_DOCS, EKU_EMAIL_PROTECTION]);
    let leaf = make_cert(&leaf_spec, &leaf_key, &int_key);

    let detail = evaluate_trust_with_test_anchors(
        &leaf,
        &[inter],
        &[anchor_of(root)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(
        detail.overall_status,
        TrustOverallStatus::Trusted,
        "{detail:?}"
    );
    assert_eq!(detail.eku_status, TrustEkuStatus::Compatible);
    assert_eq!(detail.chain_subjects.len(), 3);
}

// ---------------------------------------------------------------------------
// 2. Self-signed, untrusted root, missing intermediate
// ---------------------------------------------------------------------------

#[test]
fn self_signed_untrusted_leaf_is_untrusted() {
    let key = TestKeyPair::p256("self-signed");
    let leaf = make_cert(
        &CertSpec::leaf("Self Signed Signer", "Self Signed Signer", 1),
        &key,
        &key,
    );
    let other_root_key = TestKeyPair::p256("other-root");
    let other_root = make_cert(
        &CertSpec::root("Other Trusted Root", 2),
        &other_root_key,
        &other_root_key,
    );

    let detail = evaluate_trust_with_test_anchors(
        &leaf,
        &[],
        &[anchor_of(other_root)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(detail.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(detail.anchor_status, TrustAnchorStatus::SelfSignedUntrusted);
}

#[test]
fn chain_to_untrusted_root_in_cms_is_untrusted_root() {
    let root_key = TestKeyPair::p256("untrusted-root");
    let int_key = TestKeyPair::p256("untrusted-int");
    let leaf_key = TestKeyPair::p256("untrusted-leaf");

    let root = make_cert(&CertSpec::root("Rogue Root CA", 1), &root_key, &root_key);
    let inter = make_cert(
        &CertSpec::intermediate("Rogue Int CA", "Rogue Root CA", 2, Some(0)),
        &int_key,
        &root_key,
    );
    let leaf = make_cert(
        &CertSpec::leaf("Rogue Signer", "Rogue Int CA", 3),
        &leaf_key,
        &int_key,
    );

    // Trust store has a different root.
    let trusted_key = TestKeyPair::p256("trusted-other");
    let trusted = make_cert(
        &CertSpec::root("Real Root CA", 9),
        &trusted_key,
        &trusted_key,
    );

    let detail = evaluate_trust_with_test_anchors(
        &leaf,
        &[inter, root],
        &[anchor_of(trusted)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(detail.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(detail.chain_status, TrustChainBuildStatus::Built);
    assert_eq!(detail.anchor_status, TrustAnchorStatus::UntrustedRoot);
}

#[test]
fn missing_intermediate_is_indeterminate_incomplete() {
    let root_key = TestKeyPair::p256("root-missing");
    let int_key = TestKeyPair::p256("int-missing");
    let leaf_key = TestKeyPair::p256("leaf-missing");

    let root = make_cert(
        &CertSpec::root("Root Missing Test", 1),
        &root_key,
        &root_key,
    );
    let _inter = make_cert(
        &CertSpec::intermediate("Int Missing Test", "Root Missing Test", 2, Some(0)),
        &int_key,
        &root_key,
    );
    let leaf = make_cert(
        &CertSpec::leaf("Leaf Missing Int", "Int Missing Test", 3),
        &leaf_key,
        &int_key,
    );

    let detail = evaluate_trust_with_test_anchors(
        &leaf,
        &[],
        &[anchor_of(root)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(detail.overall_status, TrustOverallStatus::Indeterminate);
    assert_eq!(detail.chain_status, TrustChainBuildStatus::Incomplete);
    assert_eq!(detail.anchor_status, TrustAnchorStatus::None);
}

// ---------------------------------------------------------------------------
// 3. Validity windows, trusted timestamp vs now, claimed signing time
// ---------------------------------------------------------------------------

#[test]
fn expired_and_not_yet_valid_certs_and_trusted_timestamp_vs_now() {
    let root_key = TestKeyPair::p256("time-root");
    let leaf_key = TestKeyPair::p256("time-leaf");

    let root = make_cert(&CertSpec::root("Time Root", 1), &root_key, &root_key);
    let mut leaf_spec = CertSpec::leaf("Short Lived Leaf", "Time Root", 2);
    leaf_spec.not_before_year = 2026;
    leaf_spec.not_after_year = 2028;
    let leaf = make_cert(&leaf_spec, &leaf_key, &root_key);

    // 1. Expired at 2048 (`Now`).
    let expired = evaluate_trust_with_test_anchors(
        &leaf,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_AFTER_2046),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(expired.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(expired.validity_status, TrustValidityStatus::Expired);

    // 2. Same cert evaluated at a verified TrustedTimestamp in 2027 -> Trusted!
    let at_tsa = evaluate_trust_with_test_anchors(
        &leaf,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::TrustedTimestamp(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(at_tsa.overall_status, TrustOverallStatus::Trusted);
    assert_eq!(at_tsa.validity_status, TrustValidityStatus::Within);

    // 3. ClaimedSigningTime in 2027 (unverified) MUST NEVER make it Trusted!
    let at_claimed = evaluate_trust_with_test_anchors(
        &leaf,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::ClaimedSigningTime(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(at_claimed.overall_status, TrustOverallStatus::Indeterminate);
    assert_eq!(
        at_claimed.validity_status,
        TrustValidityStatus::Indeterminate
    );

    // 4. Not-yet-valid at 2025.
    let not_yet = evaluate_trust_with_test_anchors(
        &leaf,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_BEFORE_2026),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(not_yet.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(not_yet.validity_status, TrustValidityStatus::NotYetValid);

    // 5. Expired root CA with valid leaf -> Untrusted (Expired).
    let mut exp_root_spec = CertSpec::root("Expired Root", 10);
    exp_root_spec.not_before_year = 2020;
    exp_root_spec.not_after_year = 2025;
    let exp_root = make_cert(&exp_root_spec, &root_key, &root_key);
    let leaf_under_exp = make_cert(
        &CertSpec::leaf("Valid Leaf Under Exp Root", "Expired Root", 11),
        &leaf_key,
        &root_key,
    );
    let exp_ca = evaluate_trust_with_test_anchors(
        &leaf_under_exp,
        &[],
        &[anchor_of(exp_root)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(exp_ca.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(exp_ca.validity_status, TrustValidityStatus::Expired);
}

// ---------------------------------------------------------------------------
// 4. BasicConstraints, pathLenConstraint, KeyUsage, EKU, Critical Extensions
// ---------------------------------------------------------------------------

#[test]
fn intermediate_with_ca_false_or_violated_path_len_is_rejected() {
    let root_key = TestKeyPair::p256("bc-root");
    let int1_key = TestKeyPair::p256("bc-int1");
    let int2_key = TestKeyPair::p256("bc-int2");
    let leaf_key = TestKeyPair::p256("bc-leaf");

    // Case A: intermediate has cA=false.
    let root = make_cert(&CertSpec::root("BC Root", 1), &root_key, &root_key);
    let mut bad_int_spec = CertSpec::intermediate("Not A CA", "BC Root", 2, None);
    bad_int_spec.basic_constraints = Some((false, None, true));
    let bad_int = make_cert(&bad_int_spec, &int1_key, &root_key);
    let leaf_a = make_cert(
        &CertSpec::leaf("Leaf A", "Not A CA", 3),
        &leaf_key,
        &int1_key,
    );

    let res_a = evaluate_trust_with_test_anchors(
        &leaf_a,
        &[bad_int],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_a.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(
        res_a.policy_status,
        TrustPolicyStatus::BasicConstraintsViolation
    );

    // Case B: int1 has pathLen=0, yet int2 sits between int1 and leaf -> PathLenViolation.
    let int1 = make_cert(
        &CertSpec::intermediate("Int1 PathLen0", "BC Root", 4, Some(0)),
        &int1_key,
        &root_key,
    );
    let int2 = make_cert(
        &CertSpec::intermediate("Int2 Below", "Int1 PathLen0", 5, Some(0)),
        &int2_key,
        &int1_key,
    );
    let leaf_b = make_cert(
        &CertSpec::leaf("Leaf B", "Int2 Below", 6),
        &leaf_key,
        &int2_key,
    );
    let res_b = evaluate_trust_with_test_anchors(
        &leaf_b,
        &[int2, int1],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_b.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(res_b.policy_status, TrustPolicyStatus::PathLenViolation);

    // Case C: root has pathLen=0, yet intermediate sits between root and leaf -> PathLenViolation.
    let mut root_p0_spec = CertSpec::root("BC Root P0", 7);
    root_p0_spec.basic_constraints = Some((true, Some(0), true));
    let root_p0 = make_cert(&root_p0_spec, &root_key, &root_key);
    let int_under_p0 = make_cert(
        &CertSpec::intermediate("Int Under P0", "BC Root P0", 8, None),
        &int1_key,
        &root_key,
    );
    let leaf_c = make_cert(
        &CertSpec::leaf("Leaf C", "Int Under P0", 9),
        &leaf_key,
        &int1_key,
    );
    let res_c = evaluate_trust_with_test_anchors(
        &leaf_c,
        &[int_under_p0],
        &[anchor_of(root_p0)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_c.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(res_c.policy_status, TrustPolicyStatus::PathLenViolation);
    let _ = root;
}

#[test]
fn missing_key_cert_sign_and_wrong_leaf_key_usage_and_eku_are_rejected() {
    let root_key = TestKeyPair::p256("ku-root");
    let int_key = TestKeyPair::p256("ku-int");
    let leaf_key = TestKeyPair::p256("ku-leaf");

    let root = make_cert(&CertSpec::root("KU Root", 1), &root_key, &root_key);

    // Case A: intermediate CA lacks keyCertSign.
    let mut bad_int_spec = CertSpec::intermediate("Int No CertSign", "KU Root", 2, Some(0));
    bad_int_spec.key_usage = Some(KeyUsage(KeyUsages::DigitalSignature.into()));
    let bad_int = make_cert(&bad_int_spec, &int_key, &root_key);
    let leaf_a = make_cert(
        &CertSpec::leaf("Leaf Under Bad Int", "Int No CertSign", 3),
        &leaf_key,
        &int_key,
    );
    let res_a = evaluate_trust_with_test_anchors(
        &leaf_a,
        &[bad_int],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_a.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(res_a.key_usage_status, TrustKeyUsageStatus::Invalid);

    // Case B: leaf has wrong KeyUsage (keyEncipherment only).
    let mut bad_leaf_ku = CertSpec::leaf("Leaf Wrong KU", "KU Root", 4);
    bad_leaf_ku.key_usage = Some(KeyUsage(KeyUsages::KeyEncipherment.into()));
    let leaf_b = make_cert(&bad_leaf_ku, &leaf_key, &root_key);
    let res_b = evaluate_trust_with_test_anchors(
        &leaf_b,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_b.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(res_b.key_usage_status, TrustKeyUsageStatus::Invalid);

    // Case C: leaf has incompatible EKU (serverAuth only).
    let mut bad_leaf_eku = CertSpec::leaf("Leaf ServerAuth EKU", "KU Root", 5);
    bad_leaf_eku.eku = Some(vec![EKU_SERVER_AUTH]);
    let leaf_c = make_cert(&bad_leaf_eku, &leaf_key, &root_key);
    let res_c = evaluate_trust_with_test_anchors(
        &leaf_c,
        &[],
        &[anchor_of(root)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_c.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(res_c.eku_status, TrustEkuStatus::Incompatible);
    assert_eq!(res_c.key_usage_status, TrustKeyUsageStatus::Invalid);
}

#[test]
fn unknown_critical_extension_fails_closed_while_non_critical_is_allowed() {
    let root_key = TestKeyPair::p256("crit-root");
    let leaf_key = TestKeyPair::p256("crit-leaf");
    let root = make_cert(&CertSpec::root("Crit Root", 1), &root_key, &root_key);

    // Critical unknown extension -> fail closed (Indeterminate + UnsupportedCriticalExtension).
    let mut crit_spec = CertSpec::leaf("Leaf Crit Ext", "Crit Root", 2);
    crit_spec.extra_extensions.push(Extension {
        extn_id: EXT_UNKNOWN_CUSTOM,
        critical: true,
        extn_value: OctetString::new(vec![0x05, 0x00]).unwrap(),
    });
    let leaf_crit = make_cert(&crit_spec, &leaf_key, &root_key);
    let res_crit = evaluate_trust_with_test_anchors(
        &leaf_crit,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_crit.overall_status, TrustOverallStatus::Indeterminate);
    assert_eq!(
        res_crit.policy_status,
        TrustPolicyStatus::UnsupportedCriticalExtension
    );

    // Non-critical unknown extension -> Trusted.
    let mut non_crit_spec = CertSpec::leaf("Leaf NonCrit Ext", "Crit Root", 3);
    non_crit_spec.extra_extensions.push(Extension {
        extn_id: EXT_UNKNOWN_CUSTOM,
        critical: false,
        extn_value: OctetString::new(vec![0x05, 0x00]).unwrap(),
    });
    let leaf_non_crit = make_cert(&non_crit_spec, &leaf_key, &root_key);
    let res_ok = evaluate_trust_with_test_anchors(
        &leaf_non_crit,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_ok.overall_status, TrustOverallStatus::Trusted);
    assert_eq!(res_ok.policy_status, TrustPolicyStatus::Ok);

    // Unenforced standard extensions marked critical (cRLDistributionPoints, certificatePolicies,
    // authorityInfoAccess) MUST fail closed per RFC 5280 §4.2.
    for (serial, oid) in [
        (4u8, EXT_CRL_DISTRIBUTION_POINTS),
        (5u8, EXT_CERTIFICATE_POLICIES),
        (6u8, EXT_AUTHORITY_INFO_ACCESS),
    ] {
        let mut spec = CertSpec::leaf("Leaf Crit Unenforced", "Crit Root", serial);
        spec.extra_extensions.push(Extension {
            extn_id: oid,
            critical: true,
            extn_value: OctetString::new(vec![0x30, 0x00]).unwrap(),
        });
        let leaf = make_cert(&spec, &leaf_key, &root_key);
        let res = evaluate_trust_with_test_anchors(
            &leaf,
            &[],
            &[anchor_of(root.clone())],
            EvaluationTime::Now(T_VALID_NOW),
            &TrustPolicyLimits::default(),
        );
        assert_eq!(
            res.overall_status,
            TrustOverallStatus::Indeterminate,
            "critical {oid} must fail closed"
        );
        assert_eq!(
            res.policy_status,
            TrustPolicyStatus::UnsupportedCriticalExtension,
            "critical {oid} must report UnsupportedCriticalExtension"
        );
    }

    // Same unenforced standard extensions marked non-critical remain Trusted.
    let mut non_crit_std = CertSpec::leaf("Leaf NonCrit Std", "Crit Root", 7);
    non_crit_std.extra_extensions.push(Extension {
        extn_id: EXT_CRL_DISTRIBUTION_POINTS,
        critical: false,
        extn_value: OctetString::new(vec![0x30, 0x00]).unwrap(),
    });
    non_crit_std.extra_extensions.push(Extension {
        extn_id: EXT_CERTIFICATE_POLICIES,
        critical: false,
        extn_value: OctetString::new(vec![0x30, 0x00]).unwrap(),
    });
    let leaf_non_crit_std = make_cert(&non_crit_std, &leaf_key, &root_key);
    let res_std_ok = evaluate_trust_with_test_anchors(
        &leaf_non_crit_std,
        &[],
        &[anchor_of(root)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_std_ok.overall_status, TrustOverallStatus::Trusted);
    assert_eq!(res_std_ok.policy_status, TrustPolicyStatus::Ok);
}

// ---------------------------------------------------------------------------
// 5. Weak algorithm, tampered TBS, cycle (Loop), depth exceeded (TooDeep)
// ---------------------------------------------------------------------------

#[test]
fn weak_sha1_algorithm_and_tampered_tbs_are_rejected() {
    let root_key = TestKeyPair::p256("weak-root");
    let leaf_key = TestKeyPair::p256("weak-leaf");
    let root = make_cert(&CertSpec::root("Weak Algo Root", 1), &root_key, &root_key);

    // Weak SHA-1 signature algorithm OID.
    let mut sha1_spec = CertSpec::leaf("Leaf SHA1", "Weak Algo Root", 2);
    sha1_spec.override_sig_oid = Some(ECDSA_WITH_SHA1);
    let leaf_sha1 = make_cert(&sha1_spec, &leaf_key, &root_key);
    let res_sha1 = evaluate_trust_with_test_anchors(
        &leaf_sha1,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_sha1.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(res_sha1.chain_status, TrustChainBuildStatus::WeakAlgorithm);

    // Valid cert whose TBS is tampered by 1 bit -> SignatureFailed.
    let mut leaf_tampered = make_cert(
        &CertSpec::leaf("Leaf Tampered", "Weak Algo Root", 3),
        &leaf_key,
        &root_key,
    );
    // Flip a character inside the subject CN ("Leaf Tampered" -> "Leaf Uampered").
    let needle = b"Leaf Tampered";
    let offset = leaf_tampered
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap();
    leaf_tampered[offset + 5] = b'U';

    let res_tampered = evaluate_trust_with_test_anchors(
        &leaf_tampered,
        &[],
        &[anchor_of(root.clone())],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_tampered.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(
        res_tampered.chain_status,
        TrustChainBuildStatus::SignatureFailed
    );

    // Weak RSA-1024 public key in a signed leaf -> WeakAlgorithm.
    let mut weak_mod = vec![0x81u8; 128]; // 1024 bits
    weak_mod[127] = 0x01;
    let weak_pkcs1 = rsa::pkcs1::RsaPublicKey {
        modulus: der::asn1::UintRef::new(&weak_mod).unwrap(),
        public_exponent: der::asn1::UintRef::new(&[0x01, 0x00, 0x01]).unwrap(),
    }
    .to_der()
    .unwrap();
    let weak_rsa_spki = SubjectPublicKeyInfoOwned {
        algorithm: AlgorithmIdentifierOwned {
            oid: ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1"),
            parameters: Some(Any::null()),
        },
        subject_public_key: BitString::from_bytes(&weak_pkcs1).unwrap(),
    };
    let weak_tbs = RawTbs {
        version: 2,
        serial: Uint::new(&[99]).unwrap(),
        signature: root_key.default_sig_alg(),
        issuer: Name::from_str("CN=Weak Algo Root,O=TEST ONLY,C=TR").unwrap(),
        validity: RawValidity {
            not_before: utc_jan1(2026),
            not_after: utc_jan1(2046),
        },
        subject: Name::from_str("CN=Weak RSA 1024 Leaf,O=TEST ONLY,C=TR").unwrap(),
        spki: weak_rsa_spki,
        extensions: None,
    }
    .to_der()
    .unwrap();
    let weak_sig = root_key.sign_tbs(&weak_tbs);
    let weak_leaf_der = RawCert {
        tbs: Any::from_der(&weak_tbs).unwrap(),
        sig_alg: root_key.default_sig_alg(),
        sig: BitString::from_bytes(&weak_sig).unwrap(),
    }
    .to_der()
    .unwrap();
    let res_weak_rsa = evaluate_trust_with_test_anchors(
        &weak_leaf_der,
        &[],
        &[anchor_of(root)],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_weak_rsa.overall_status, TrustOverallStatus::Untrusted);
    assert_eq!(
        res_weak_rsa.chain_status,
        TrustChainBuildStatus::WeakAlgorithm
    );
}

#[test]
fn chain_cycle_and_depth_limit_are_detected() {
    // 1. Cycle: Leaf -> CA-A -> CA-B -> CA-A (no anchor).
    let key_a = TestKeyPair::p256("loop-a");
    let key_b = TestKeyPair::p256("loop-b");
    let leaf_key = TestKeyPair::p256("loop-leaf");

    let ca_a = make_cert(
        &CertSpec::intermediate("Loop CA A", "Loop CA B", 1, None),
        &key_a,
        &key_b,
    );
    let ca_b = make_cert(
        &CertSpec::intermediate("Loop CA B", "Loop CA A", 2, None),
        &key_b,
        &key_a,
    );
    let leaf = make_cert(
        &CertSpec::leaf("Loop Leaf", "Loop CA A", 3),
        &leaf_key,
        &key_a,
    );

    let res_loop = evaluate_trust_with_test_anchors(
        &leaf,
        &[ca_a, ca_b],
        &[],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(res_loop.overall_status, TrustOverallStatus::Indeterminate);
    assert_eq!(res_loop.chain_status, TrustChainBuildStatus::Loop);

    // 2. Depth > max_chain_depth: 4-cert chain with max_chain_depth = 3 -> TooDeep.
    let k0 = TestKeyPair::p256("deep-0");
    let k1 = TestKeyPair::p256("deep-1");
    let k2 = TestKeyPair::p256("deep-2");
    let k3 = TestKeyPair::p256("deep-3");

    let c0 = make_cert(&CertSpec::root("Deep Root", 10), &k0, &k0);
    let c1 = make_cert(
        &CertSpec::intermediate("Deep Int 1", "Deep Root", 11, None),
        &k1,
        &k0,
    );
    let c2 = make_cert(
        &CertSpec::intermediate("Deep Int 2", "Deep Int 1", 12, None),
        &k2,
        &k1,
    );
    let c3 = make_cert(&CertSpec::leaf("Deep Leaf", "Deep Int 2", 13), &k3, &k2);

    let tight_limits = TrustPolicyLimits {
        max_chain_depth: 3,
        ..TrustPolicyLimits::default()
    };
    let res_deep = evaluate_trust_with_test_anchors(
        &c3,
        &[c2, c1],
        &[anchor_of(c0)],
        EvaluationTime::Now(T_VALID_NOW),
        &tight_limits,
    );
    assert_eq!(res_deep.overall_status, TrustOverallStatus::Indeterminate);
    assert_eq!(res_deep.chain_status, TrustChainBuildStatus::TooDeep);
}

#[test]
fn platform_store_unavailable_or_unsupported_is_indeterminate_never_trusted() {
    let root_key = TestKeyPair::p256("store-err-root");
    let leaf_key = TestKeyPair::p256("store-err-leaf");
    let _root = make_cert(&CertSpec::root("Store Err Root", 1), &root_key, &root_key);
    let leaf = make_cert(
        &CertSpec::leaf("Store Err Leaf", "Store Err Root", 2),
        &leaf_key,
        &root_key,
    );

    for status in [
        PlatformStoreStatus::PlatformUnavailable {
            reason: "simulated store failure".into(),
        },
        PlatformStoreStatus::PlatformUnsupported {
            reason: "unsupported target".into(),
        },
    ] {
        let detail = evaluate_chain(
            &leaf,
            &[],
            &[],
            &status,
            EvaluationTime::Now(T_VALID_NOW),
            &TrustPolicyLimits::default(),
        );
        assert_eq!(detail.overall_status, TrustOverallStatus::Indeterminate);
        assert_eq!(detail.platform_store_status, status);
    }
}

// ---------------------------------------------------------------------------
// 6. Trust settings parsing, validation, rejection of keys & non-CA certs
// ---------------------------------------------------------------------------

#[test]
fn settings_parse_valid_pem_and_der_and_reject_invalid_inputs() {
    let root_pem = include_bytes!("../../tests/fixtures/signing/TEST-ONLY-root-ca.crt");
    let parsed = parse_trust_anchor_bytes(root_pem, Some("Corporate Test Root")).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].label, "Corporate Test Root");
    assert_eq!(parsed[0].fingerprint_sha256.len(), 64);
    assert!(parsed[0].subject.contains("TEST ONLY Root CA"));

    // Raw DER CA cert also parses cleanly.
    let root_der = pem_to_der(std::str::from_utf8(root_pem).unwrap());
    let parsed_der = parse_trust_anchor_bytes(&root_der, None).unwrap();
    assert_eq!(
        parsed_der[0].fingerprint_sha256,
        parsed[0].fingerprint_sha256
    );

    // End-entity leaf cert (cA=false) is rejected.
    let leaf_pem = include_bytes!("../../tests/fixtures/signing/TEST-ONLY-signer-rsa.crt");
    assert_eq!(
        parse_trust_anchor_bytes(leaf_pem, None),
        Err(TrustSettingsError::NotCaCertificate)
    );

    // PEM private key block is rejected.
    let fake_key_pem = format!(
        "-----{}-----\nAAAA\n-----{}-----\n",
        "BEGIN PRIVATE KEY", "END PRIVATE KEY"
    );
    assert_eq!(
        parse_trust_anchor_bytes(fake_key_pem.as_bytes(), None),
        Err(TrustSettingsError::KeyMaterialRejected)
    );

    // Raw DER PKCS#8-shaped key structure is rejected.
    // SEQUENCE (len 10 = 0x0a) { INTEGER 0, SEQUENCE { NULL }, OCTET STRING { 0x01 } }
    let pkcs8_like_der = [
        0x30, 0x0a, 0x02, 0x01, 0x00, 0x30, 0x02, 0x05, 0x00, 0x04, 0x01, 0x01,
    ];
    assert_eq!(
        parse_trust_anchor_bytes(&pkcs8_like_der, None),
        Err(TrustSettingsError::KeyMaterialRejected)
    );

    // Malformed leaf DER fails closed as Indeterminate without panicking.
    let malformed = evaluate_trust_with_test_anchors(
        &[0x30, 0x03, 0x02, 0x01, 0x05],
        &[],
        &[],
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(malformed.overall_status, TrustOverallStatus::Indeterminate);

    // Tampered fingerprint in settings is rejected.
    let mut bad_settings = SignatureTrustSettings {
        use_platform_trust_store: false,
        custom_trust_anchors_pem: parsed.clone(),
    };
    bad_settings.custom_trust_anchors_pem[0].fingerprint_sha256 = "0".repeat(64);
    assert!(matches!(
        validate_settings(&bad_settings),
        Err(TrustSettingsError::InvalidMetadata(_))
    ));

    // Duplicate custom anchors are rejected.
    let dup_settings = SignatureTrustSettings {
        use_platform_trust_store: false,
        custom_trust_anchors_pem: vec![parsed[0].clone(), parsed[0].clone()],
    };
    assert!(matches!(
        validate_settings(&dup_settings),
        Err(TrustSettingsError::DuplicateAnchor { .. })
    ));

    // Excessive anchor count is rejected.
    let too_many = SignatureTrustSettings {
        use_platform_trust_store: false,
        custom_trust_anchors_pem: vec![parsed[0].clone(); MAX_CUSTOM_TRUST_ANCHORS + 1],
    };
    assert_eq!(
        validate_settings(&too_many),
        Err(TrustSettingsError::TooManyAnchors {
            max: MAX_CUSTOM_TRUST_ANCHORS
        })
    );

    // End-to-end evaluation with custom anchor and platform store disabled -> Trusted (UserCustom).
    let settings = SignatureTrustSettings {
        use_platform_trust_store: false,
        custom_trust_anchors_pem: parsed,
    };
    let int_der = pem_to_der(include_str!(
        "../../tests/fixtures/signing/TEST-ONLY-intermediate-ca.crt"
    ));
    let leaf_der = pem_to_der(include_str!(
        "../../tests/fixtures/signing/TEST-ONLY-signer-rsa.crt"
    ));
    let detail = evaluate_trust_with_settings(
        &leaf_der,
        &[int_der],
        &settings,
        EvaluationTime::Now(T_VALID_NOW),
        &TrustPolicyLimits::default(),
    );
    assert_eq!(
        detail.overall_status,
        TrustOverallStatus::Trusted,
        "{detail:?}"
    );
    assert_eq!(detail.platform_store_status, PlatformStoreStatus::Disabled);
    assert!(matches!(
        detail.anchor_status,
        TrustAnchorStatus::TrustedRoot {
            store: TrustStoreSource::UserCustom,
            ..
        }
    ));

    // JSON round-trip of TrustEvaluationDetail & SignatureTrustSettings.
    let json = serde_json::to_string(&detail).unwrap();
    let decoded: TrustEvaluationDetail = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, detail);
    let settings_json = serde_json::to_string(&settings).unwrap();
    let decoded_settings: SignatureTrustSettings = serde_json::from_str(&settings_json).unwrap();
    assert_eq!(decoded_settings, settings);
}

// ---------------------------------------------------------------------------
// 7. Linux PEM bundle loader & macOS read-only platform trust store smoke test
// ---------------------------------------------------------------------------

#[test]
fn pem_bundle_loader_deduplicates_and_handles_missing_files() {
    let root_pem = include_str!("../../tests/fixtures/signing/TEST-ONLY-root-ca.crt");
    let int_pem = include_str!("../../tests/fixtures/signing/TEST-ONLY-intermediate-ca.crt");
    let bundle = format!("{root_pem}\n{root_pem}\n{int_pem}\n");

    let (anchors, skipped) =
        load_anchors_from_pem_bundle_bytes(bundle.as_bytes(), TrustStoreSource::PlatformLinux)
            .unwrap();
    assert_eq!(anchors.len(), 2);
    assert_eq!(skipped, 0);

    let dir = tempfile::tempdir().unwrap();
    let bundle_path = dir.path().join("ca-bundle.crt");
    std::fs::write(&bundle_path, bundle.as_bytes()).unwrap();
    let snap = load_anchors_from_pem_bundle_file(&bundle_path, TrustStoreSource::PlatformLinux);
    assert_eq!(snap.anchors.len(), 2);
    assert_eq!(
        snap.status,
        PlatformStoreStatus::Loaded {
            source: TrustStoreSource::PlatformLinux,
            anchor_count: 2
        }
    );

    let missing_snap = load_anchors_from_pem_bundle_file(
        &dir.path().join("does-not-exist.pem"),
        TrustStoreSource::PlatformLinux,
    );
    assert!(matches!(
        missing_snap.status,
        PlatformStoreStatus::PlatformUnavailable { .. }
    ));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_platform_trust_store_reads_system_roots_readonly() {
    let snapshot = load_platform_trust_anchors();
    match &snapshot.status {
        PlatformStoreStatus::Loaded {
            source,
            anchor_count,
        } => {
            assert_eq!(*source, TrustStoreSource::PlatformMacOs);
            assert!(*anchor_count > 0, "expected >0 macOS system root CAs");
            assert_eq!(snapshot.anchors.len(), *anchor_count);
            for anchor in &snapshot.anchors {
                assert_eq!(anchor.source, TrustStoreSource::PlatformMacOs);
                assert_eq!(anchor.fingerprint_sha256.len(), 64);
                assert!(!anchor.der.is_empty());
                assert!(!anchor.subject.is_empty());
            }
        }
        other => panic!("expected macOS trust store to load system roots, got {other:?}"),
    }
}
