//! Comprehensive offline & local-loopback unit tests for `signature_ltv`.
//!
//! Zero external network calls, zero bundled root CAs, deterministic synthetic
//! P-256 / P-384 keys and certificates.

use super::*;
use crate::signature_ltv::crypto::{
    sha1_digest_non_crypto, CURVE_P256, CURVE_P384, ECDSA_WITH_SHA256, ECDSA_WITH_SHA384,
    EC_PUBLIC_KEY, ID_AD_OCSP, ID_CE_CRL_DISTRIBUTION_POINTS, ID_CE_EXT_KEY_USAGE, ID_CE_KEY_USAGE,
    ID_KP_OCSP_SIGNING, ID_KP_TIME_STAMPING, ID_PE_AUTHORITY_INFO_ACCESS, ID_SHA256,
};
use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
use cms::content_info::{CmsVersion, ContentInfo};
use cms::signed_data::{
    CertificateSet, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo, SignerInfos,
};
use const_oid::ObjectIdentifier;
use der::asn1::{Any, BitString, GeneralizedTime, OctetString, SetOfVec, Uint, UtcTime};
use der::{DateTime, Decode, Encode};
use lopdf::{dictionary, Document, Object, Stream};
use sha2::Digest as _;
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};
use std::net::SocketAddr;
use std::str::FromStr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::Duration;
use x509_cert::attr::Attribute;
use x509_cert::name::Name;
use x509_cert::time::Time;
use x509_cert::Certificate;

// ===========================================================================
// Deterministic pure-Rust P-256 / P-384 test signer (zero external binaries)
// ===========================================================================

use p256::elliptic_curve::ops::Reduce;
use p256::elliptic_curve::sec1::ToSec1Point;

fn scalar_p256_from_be(bytes: &[u8]) -> p256::Scalar {
    let uint = p256::U256::from_be_slice(bytes);
    <p256::Scalar as Reduce<p256::U256>>::reduce(&uint)
}

fn scalar_p384_from_be(bytes: &[u8]) -> p384::Scalar {
    let uint = p384::U384::from_be_slice(bytes);
    <p384::Scalar as Reduce<p384::U384>>::reduce(&uint)
}

#[derive(Clone)]
enum TestKey {
    P256(p256::Scalar),
    P384(p384::Scalar),
}

impl TestKey {
    fn p256(label: &str) -> Self {
        let digest = sha2::Sha256::digest(format!("LTV-TEST-P256:{label}").as_bytes());
        Self::P256(scalar_p256_from_be(&digest))
    }

    fn p384(label: &str) -> Self {
        let digest = sha2::Sha384::digest(format!("LTV-TEST-P384:{label}").as_bytes());
        Self::P384(scalar_p384_from_be(&digest))
    }

    fn spki(&self) -> SubjectPublicKeyInfoOwned {
        match self {
            Self::P256(d) => {
                let pt = (p256::ProjectivePoint::GENERATOR * *d).to_affine();
                let sec1 = pt.to_sec1_point(false);
                SubjectPublicKeyInfoOwned {
                    algorithm: AlgorithmIdentifierOwned {
                        oid: EC_PUBLIC_KEY,
                        parameters: Some(Any::encode_from(&CURVE_P256).unwrap()),
                    },
                    subject_public_key: BitString::from_bytes(sec1.as_bytes()).unwrap(),
                }
            }
            Self::P384(d) => {
                let pt = (p384::ProjectivePoint::GENERATOR * *d).to_affine();
                let sec1 = pt.to_sec1_point(false);
                SubjectPublicKeyInfoOwned {
                    algorithm: AlgorithmIdentifierOwned {
                        oid: EC_PUBLIC_KEY,
                        parameters: Some(Any::encode_from(&CURVE_P384).unwrap()),
                    },
                    subject_public_key: BitString::from_bytes(sec1.as_bytes()).unwrap(),
                }
            }
        }
    }

    fn sig_alg(&self) -> AlgorithmIdentifierOwned {
        match self {
            Self::P256(_) => AlgorithmIdentifierOwned {
                oid: ECDSA_WITH_SHA256,
                parameters: None,
            },
            Self::P384(_) => AlgorithmIdentifierOwned {
                oid: ECDSA_WITH_SHA384,
                parameters: None,
            },
        }
    }

    fn digest_alg(&self) -> LtvDigestAlgorithm {
        match self {
            Self::P256(_) => LtvDigestAlgorithm::Sha256,
            Self::P384(_) => LtvDigestAlgorithm::Sha384,
        }
    }

    fn sign_bytes(&self, msg: &[u8]) -> Vec<u8> {
        let digest = self.digest_alg().hash(msg);
        self.sign_digest(&digest)
    }

    fn sign_digest(&self, digest: &[u8]) -> Vec<u8> {
        match self {
            Self::P256(d) => {
                let z = scalar_p256_from_be(&digest[..32]);
                let mut k_input = Vec::new();
                k_input.extend_from_slice(b"det-k-p256");
                k_input.extend_from_slice(&d.to_bytes());
                k_input.extend_from_slice(&digest[..32]);
                let k_hash = sha2::Sha256::digest(&k_input);
                let k = scalar_p256_from_be(&k_hash);
                let r_pt = (p256::ProjectivePoint::GENERATOR * k)
                    .to_affine()
                    .to_sec1_point(false);
                let r = scalar_p256_from_be(r_pt.x().unwrap().as_slice());
                let k_inv = k.invert().unwrap();
                let s = k_inv * (z + r * *d);
                encode_ecdsa_der_sig(&r.to_bytes(), &s.to_bytes())
            }
            Self::P384(d) => {
                let z = scalar_p384_from_be(&digest[..48]);
                let mut k_input = Vec::new();
                k_input.extend_from_slice(b"det-k-p384");
                k_input.extend_from_slice(&d.to_bytes());
                k_input.extend_from_slice(&digest[..48]);
                let k_hash = sha2::Sha384::digest(&k_input);
                let k = scalar_p384_from_be(&k_hash);
                let r_pt = (p384::ProjectivePoint::GENERATOR * k)
                    .to_affine()
                    .to_sec1_point(false);
                let r = scalar_p384_from_be(r_pt.x().unwrap().as_slice());
                let k_inv = k.invert().unwrap();
                let s = k_inv * (z + r * *d);
                encode_ecdsa_der_sig(&r.to_bytes(), &s.to_bytes())
            }
        }
    }
}

fn encode_ecdsa_der_sig(r_be: &[u8], s_be: &[u8]) -> Vec<u8> {
    #[derive(der::Sequence)]
    struct EcdsaSig {
        r: Uint,
        s: Uint,
    }
    fn trim(b: &[u8]) -> &[u8] {
        let i = b.iter().position(|&x| x != 0).unwrap_or(b.len() - 1);
        &b[i..]
    }
    EcdsaSig {
        r: Uint::new(trim(r_be)).unwrap(),
        s: Uint::new(trim(s_be)).unwrap(),
    }
    .to_der()
    .unwrap()
}

// ===========================================================================
// Synthetic X.509 Certificate, TSA Token, OCSP, CRL & PDF Builders
// ===========================================================================

#[derive(der::Sequence)]
struct RawExt {
    oid: ObjectIdentifier,
    critical: bool,
    value: OctetString,
}

#[allow(clippy::too_many_arguments)]
fn build_cert(
    serial: u8,
    subject_cn: &str,
    issuer_cn: &str,
    subject_key: &TestKey,
    issuer_key: &TestKey,
    not_before: DateTime,
    not_after: DateTime,
    extensions: Vec<RawExt>,
) -> (Vec<u8>, Certificate) {
    #[derive(der::Sequence)]
    struct ValiditySeq {
        nb: Time,
        na: Time,
    }
    #[derive(der::Sequence)]
    struct TbsCert {
        #[asn1(context_specific = "0", tag_mode = "EXPLICIT")]
        version: u8,
        serial: Uint,
        signature: AlgorithmIdentifierOwned,
        issuer: Name,
        validity: ValiditySeq,
        subject: Name,
        spki: SubjectPublicKeyInfoOwned,
        #[asn1(context_specific = "3", tag_mode = "EXPLICIT", optional = "true")]
        extensions: Option<Vec<RawExt>>,
    }
    #[derive(der::Sequence)]
    struct CertDer {
        tbs: Any,
        sig_alg: AlgorithmIdentifierOwned,
        sig: BitString,
    }

    let sig_alg = issuer_key.sig_alg();
    let tbs = TbsCert {
        version: 2,
        serial: Uint::new(&[serial]).unwrap(),
        signature: sig_alg.clone(),
        issuer: Name::from_str(&format!("CN={issuer_cn}")).unwrap(),
        validity: ValiditySeq {
            nb: Time::UtcTime(UtcTime::from_date_time(not_before).unwrap()),
            na: Time::UtcTime(UtcTime::from_date_time(not_after).unwrap()),
        },
        subject: Name::from_str(&format!("CN={subject_cn}")).unwrap(),
        spki: subject_key.spki(),
        extensions: if extensions.is_empty() {
            None
        } else {
            Some(extensions)
        },
    };
    let tbs_der = tbs.to_der().unwrap();
    let sig_bytes = issuer_key.sign_bytes(&tbs_der);
    let cert_der = CertDer {
        tbs: Any::from_der(&tbs_der).unwrap(),
        sig_alg,
        sig: BitString::from_bytes(&sig_bytes).unwrap(),
    }
    .to_der()
    .unwrap();
    let cert = Certificate::from_der(&cert_der).unwrap();
    (cert_der, cert)
}

fn ext_eku(oids: &[ObjectIdentifier]) -> RawExt {
    let der = oids.to_vec().to_der().unwrap();
    RawExt {
        oid: ID_CE_EXT_KEY_USAGE,
        critical: true,
        value: OctetString::new(der).unwrap(),
    }
}

fn ext_key_usage(first_byte: u8) -> RawExt {
    let bits = BitString::from_bytes(&[first_byte]).unwrap();
    RawExt {
        oid: ID_CE_KEY_USAGE,
        critical: true,
        value: OctetString::new(bits.to_der().unwrap()).unwrap(),
    }
}

fn encode_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if content.len() < 0x80 {
        out.push(content.len() as u8);
    } else if content.len() <= 0xFF {
        out.push(0x81);
        out.push(content.len() as u8);
    } else {
        out.push(0x82);
        out.extend_from_slice(&(content.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(content);
    out
}

fn ext_aia_ocsp(urls: &[&str]) -> RawExt {
    let mut entries = Vec::new();
    for url in urls {
        let mut ad = ID_AD_OCSP.to_der().unwrap();
        ad.extend_from_slice(&encode_tlv(0x86, url.as_bytes()));
        entries.extend_from_slice(&encode_tlv(0x30, &ad));
    }
    let seq = encode_tlv(0x30, &entries);
    RawExt {
        oid: ID_PE_AUTHORITY_INFO_ACCESS,
        critical: false,
        value: OctetString::new(seq).unwrap(),
    }
}

fn ext_cdp_crl(urls: &[&str]) -> RawExt {
    let mut dps = Vec::new();
    for url in urls {
        let uri = encode_tlv(0x86, url.as_bytes());
        let full_name = encode_tlv(0xA0, &uri);
        let dp_name = encode_tlv(0xA0, &full_name);
        let dp = encode_tlv(0x30, &dp_name);
        dps.extend_from_slice(&dp);
    }
    let seq = encode_tlv(0x30, &dps);
    RawExt {
        oid: ID_CE_CRL_DISTRIBUTION_POINTS,
        critical: false,
        value: OctetString::new(seq).unwrap(),
    }
}

fn dt(y: u16, m: u8, d: u8, h: u8, min: u8, s: u8) -> DateTime {
    DateTime::new(y, m, d, h, min, s).unwrap()
}

fn build_mock_timestamp_token(
    digest_alg: LtvDigestAlgorithm,
    hashed_message: &[u8],
    nonce: Option<u64>,
    gen_time: DateTime,
    tsa_key: &TestKey,
    tsa_cert: &Certificate,
) -> Vec<u8> {
    #[derive(der::Sequence)]
    struct MsgImprint {
        alg: AlgorithmIdentifierOwned,
        hash: OctetString,
    }
    #[derive(der::Sequence)]
    struct TstInfoDer {
        version: u8,
        policy: ObjectIdentifier,
        imprint: MsgImprint,
        serial: Uint,
        gen_time: GeneralizedTime,
        #[asn1(optional = "true")]
        nonce: Option<Uint>,
    }

    let nonce_uint = nonce.map(|n| {
        let be = n.to_be_bytes();
        let i = be.iter().position(|&b| b != 0).unwrap_or(7);
        Uint::new(&be[i..]).unwrap()
    });
    let tst = TstInfoDer {
        version: 1,
        policy: ObjectIdentifier::new_unwrap("1.2.3.4.5.6.7"),
        imprint: MsgImprint {
            alg: digest_alg.algorithm_identifier(),
            hash: OctetString::new(hashed_message.to_vec()).unwrap(),
        },
        serial: Uint::new(&[0x01, 0x02, 0x03]).unwrap(),
        gen_time: GeneralizedTime::from_date_time(gen_time),
        nonce: nonce_uint,
    };
    let tst_der = tst.to_der().unwrap();

    let signer_digest = tsa_key.digest_alg();
    let tst_hash = signer_digest.hash(&tst_der);

    let ct_attr = Attribute {
        oid: tsp::ID_CONTENT_TYPE,
        values: SetOfVec::try_from(vec![Any::encode_from(&tsp::ID_CT_TST_INFO).unwrap()]).unwrap(),
    };
    let md_attr = Attribute {
        oid: tsp::ID_MESSAGE_DIGEST,
        values: SetOfVec::try_from(vec![
            Any::encode_from(&OctetString::new(tst_hash).unwrap()).unwrap()
        ])
        .unwrap(),
    };
    let signed_attrs = SetOfVec::try_from(vec![ct_attr, md_attr]).unwrap();
    let signed_attrs_der = signed_attrs.to_der().unwrap();
    let sig_bytes = tsa_key.sign_bytes(&signed_attrs_der);

    let tbs = tsa_cert.tbs_certificate();
    let signer_info = SignerInfo {
        version: CmsVersion::V1,
        sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
            issuer: tbs.issuer().clone(),
            serial_number: tbs.serial_number().clone(),
        }),
        digest_alg: signer_digest.algorithm_identifier(),
        signed_attrs: Some(signed_attrs),
        signature_algorithm: tsa_key.sig_alg(),
        signature: OctetString::new(sig_bytes).unwrap(),
        unsigned_attrs: None,
    };
    let sd = SignedData {
        version: CmsVersion::V3,
        digest_algorithms: SetOfVec::try_from(vec![signer_digest.algorithm_identifier()]).unwrap(),
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: tsp::ID_CT_TST_INFO,
            econtent: Some(Any::encode_from(&OctetString::new(tst_der).unwrap()).unwrap()),
        },
        certificates: Some(CertificateSet(
            SetOfVec::try_from(vec![CertificateChoices::Certificate(tsa_cert.clone())]).unwrap(),
        )),
        crls: None,
        signer_infos: SignerInfos(SetOfVec::try_from(vec![signer_info]).unwrap()),
    };
    ContentInfo {
        content_type: tsp::ID_SIGNED_DATA,
        content: Any::encode_from(&sd).unwrap(),
    }
    .to_der()
    .unwrap()
}

fn wrap_timestamp_resp(status: u8, token_der: Option<&[u8]>) -> Vec<u8> {
    let status_int = Uint::new(&[status]).unwrap().to_der().unwrap();
    let pki_info = encode_tlv(0x30, &status_int);
    let mut body = pki_info;
    if let Some(tok) = token_der {
        body.extend_from_slice(tok);
    }
    encode_tlv(0x30, &body)
}

enum TestOcspStatus {
    Good,
    Revoked {
        rev_time: DateTime,
        reason: Option<u8>,
    },
    Unknown,
}

#[allow(clippy::too_many_arguments)]
fn build_mock_ocsp_response(
    subject_cert: &Certificate,
    issuer_cert: &Certificate,
    responder_key: &TestKey,
    responder_cert: &Certificate,
    attach_responder_cert: bool,
    status: TestOcspStatus,
    this_update: DateTime,
    next_update: Option<DateTime>,
    produced_at: DateTime,
) -> Vec<u8> {
    let issuer_name_der = issuer_cert.tbs_certificate().subject().to_der().unwrap();
    let issuer_key_bits = issuer_cert
        .tbs_certificate()
        .subject_public_key_info()
        .subject_public_key
        .raw_bytes();
    let name_hash = sha2::Sha256::digest(&issuer_name_der).to_vec();
    let key_hash = sha2::Sha256::digest(issuer_key_bits).to_vec();

    let mut cert_id_inner = Vec::new();
    cert_id_inner.extend_from_slice(
        &AlgorithmIdentifierOwned {
            oid: ID_SHA256,
            parameters: Some(Any::null()),
        }
        .to_der()
        .unwrap(),
    );
    cert_id_inner.extend_from_slice(&OctetString::new(name_hash).unwrap().to_der().unwrap());
    cert_id_inner.extend_from_slice(&OctetString::new(key_hash).unwrap().to_der().unwrap());
    cert_id_inner.extend_from_slice(
        &Uint::new(subject_cert.tbs_certificate().serial_number().as_bytes())
            .unwrap()
            .to_der()
            .unwrap(),
    );
    let cert_id_der = encode_tlv(0x30, &cert_id_inner);

    let cert_status_der = match status {
        TestOcspStatus::Good => vec![0x80, 0x00],
        TestOcspStatus::Unknown => vec![0x82, 0x00],
        TestOcspStatus::Revoked { rev_time, reason } => {
            let mut inner = GeneralizedTime::from_date_time(rev_time).to_der().unwrap();
            if let Some(code) = reason {
                let enum_tlv = encode_tlv(0x0A, &[code]);
                inner.extend_from_slice(&encode_tlv(0xA0, &enum_tlv));
            }
            encode_tlv(0xA1, &inner)
        }
    };

    let mut single_inner = Vec::new();
    single_inner.extend_from_slice(&cert_id_der);
    single_inner.extend_from_slice(&cert_status_der);
    single_inner.extend_from_slice(
        &GeneralizedTime::from_date_time(this_update)
            .to_der()
            .unwrap(),
    );
    if let Some(nu) = next_update {
        let nu_der = GeneralizedTime::from_date_time(nu).to_der().unwrap();
        single_inner.extend_from_slice(&encode_tlv(0xA0, &nu_der));
    }
    let single_der = encode_tlv(0x30, &single_inner);
    let responses_der = encode_tlv(0x30, &single_der);

    let resp_name_der = responder_cert.tbs_certificate().subject().to_der().unwrap();
    let responder_id_der = encode_tlv(0xA1, &resp_name_der);
    let produced_der = GeneralizedTime::from_date_time(produced_at)
        .to_der()
        .unwrap();

    let mut tbs_inner = Vec::new();
    tbs_inner.extend_from_slice(&responder_id_der);
    tbs_inner.extend_from_slice(&produced_der);
    tbs_inner.extend_from_slice(&responses_der);
    let tbs_der = encode_tlv(0x30, &tbs_inner);

    let sig_bytes = responder_key.sign_bytes(&tbs_der);
    let sig_alg_der = responder_key.sig_alg().to_der().unwrap();
    let sig_bits_der = BitString::from_bytes(&sig_bytes).unwrap().to_der().unwrap();

    let mut basic_inner = Vec::new();
    basic_inner.extend_from_slice(&tbs_der);
    basic_inner.extend_from_slice(&sig_alg_der);
    basic_inner.extend_from_slice(&sig_bits_der);
    if attach_responder_cert {
        let cert_der = responder_cert.to_der().unwrap();
        let certs_seq = encode_tlv(0x30, &cert_der);
        basic_inner.extend_from_slice(&encode_tlv(0xA0, &certs_seq));
    }
    let basic_der = encode_tlv(0x30, &basic_inner);

    let mut rb_inner = Vec::new();
    rb_inner.extend_from_slice(&ocsp::ID_PKIX_OCSP_BASIC.to_der().unwrap());
    rb_inner.extend_from_slice(&OctetString::new(basic_der).unwrap().to_der().unwrap());
    let rb_seq = encode_tlv(0x30, &rb_inner);
    let rb_wrapped = encode_tlv(0xA0, &rb_seq);

    let mut ocsp_inner = encode_tlv(0x0A, &[0]); // successful (0)
    ocsp_inner.extend_from_slice(&rb_wrapped);
    encode_tlv(0x30, &ocsp_inner)
}

fn build_mock_crl(
    issuer_key: &TestKey,
    issuer_cert: &Certificate,
    this_update: DateTime,
    next_update: Option<DateTime>,
    revoked: &[(u8, DateTime, Option<u8>)],
) -> Vec<u8> {
    let mut tbs_inner = Vec::new();
    // version v2 (INTEGER 1)
    tbs_inner.extend_from_slice(&Uint::new(&[1]).unwrap().to_der().unwrap());
    tbs_inner.extend_from_slice(&issuer_key.sig_alg().to_der().unwrap());
    tbs_inner.extend_from_slice(&issuer_cert.tbs_certificate().subject().to_der().unwrap());
    tbs_inner.extend_from_slice(
        &GeneralizedTime::from_date_time(this_update)
            .to_der()
            .unwrap(),
    );
    if let Some(nu) = next_update {
        tbs_inner.extend_from_slice(&GeneralizedTime::from_date_time(nu).to_der().unwrap());
    }
    if !revoked.is_empty() {
        let mut entries = Vec::new();
        for &(serial, rev_dt, reason) in revoked {
            let mut entry = Uint::new(&[serial]).unwrap().to_der().unwrap();
            entry.extend_from_slice(&GeneralizedTime::from_date_time(rev_dt).to_der().unwrap());
            if let Some(code) = reason {
                let enum_tlv = encode_tlv(0x0A, &[code]);
                let mut ext_inner = crl::ID_CE_CRL_REASONS.to_der().unwrap();
                ext_inner.extend_from_slice(&OctetString::new(enum_tlv).unwrap().to_der().unwrap());
                let ext = encode_tlv(0x30, &ext_inner);
                entry.extend_from_slice(&encode_tlv(0x30, &ext));
            }
            entries.extend_from_slice(&encode_tlv(0x30, &entry));
        }
        tbs_inner.extend_from_slice(&encode_tlv(0x30, &entries));
    }
    let tbs_der = encode_tlv(0x30, &tbs_inner);
    let sig_bytes = issuer_key.sign_bytes(&tbs_der);
    let mut crl_inner = Vec::new();
    crl_inner.extend_from_slice(&tbs_der);
    crl_inner.extend_from_slice(&issuer_key.sig_alg().to_der().unwrap());
    crl_inner.extend_from_slice(&BitString::from_bytes(&sig_bytes).unwrap().to_der().unwrap());
    encode_tlv(0x30, &crl_inner)
}

fn minimal_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf (Hello) Tj ET".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![Object::Integer(0), Object::Integer(0), Object::Integer(612), Object::Integer(792)],
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![Object::Reference(page_id)],
            "Count" => 1,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

// ===========================================================================
// 1. SHA-1 (RFC 3174) & VRI Key Tests
// ===========================================================================

#[test]
fn sha1_matches_rfc3174_vectors_and_vri_key_is_uppercase_40_hex() {
    assert_eq!(
        crypto::hex_upper(&sha1_digest_non_crypto(b"")),
        "DA39A3EE5E6B4B0D3255BFEF95601890AFD80709"
    );
    assert_eq!(
        crypto::hex_upper(&sha1_digest_non_crypto(b"abc")),
        "A9993E364706816ABA3E25717850C26C9CD0D89D"
    );
    assert_eq!(
        crypto::hex_upper(&sha1_digest_non_crypto(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "84983E441C3BD26EBAAE4AA1F95129E5E54670F1"
    );
    let key = vri_key_for_signature_contents(b"abc");
    assert_eq!(key, "A9993E364706816ABA3E25717850C26C9CD0D89D");
    assert_eq!(key.len(), 40);
}

// ===========================================================================
// 2. Settings & URL Validation Tests
// ===========================================================================

#[test]
fn settings_defaults_are_fail_closed_and_validation_enforces_rules() {
    let defaults = SignatureLtvSettings::default();
    assert!(defaults.offline_only);
    assert!(!defaults.allow_revocation_network);
    assert!(defaults.allow_http_for_ocsp_crl);
    assert!(defaults.validate().is_ok());

    let valid_tsa = TsaEndpointConfig {
        id: "primary".into(),
        label: "Corp TSA".into(),
        url: "https://tsa.example.org/tsr".into(),
        timeout_secs: 10,
        enabled: true,
    };
    assert!(validate_tsa_endpoint(&valid_tsa).is_ok());

    // HTTP forbidden for TSA
    let mut http_tsa = valid_tsa.clone();
    http_tsa.url = "http://tsa.example.org/tsr".into();
    assert!(matches!(
        validate_tsa_endpoint(&http_tsa),
        Err(SettingsValidationError::SchemeNotAllowed { .. })
    ));

    // file:// forbidden everywhere
    assert!(matches!(
        parse_and_validate_url("file:///etc/passwd", true),
        Err(SettingsValidationError::SchemeNotAllowed { .. })
    ));

    // Credentials forbidden
    assert!(matches!(
        parse_and_validate_url("https://user:pass@tsa.example.org/tsr", false),
        Err(SettingsValidationError::CredentialsNotAllowed)
    ));
    assert!(matches!(
        parse_and_validate_url("https://user%40evil.com/tsr", false),
        Err(SettingsValidationError::CredentialsNotAllowed)
    ));

    // Control chars / CRLF injection forbidden
    assert!(matches!(
        parse_and_validate_url("https://tsa.example.org/\r\nX-Injected: 1", false),
        Err(SettingsValidationError::ControlCharsNotAllowed)
    ));

    // Timeout out of bounds
    let mut bad_timeout = valid_tsa.clone();
    bad_timeout.timeout_secs = 0;
    assert!(matches!(
        validate_tsa_endpoint(&bad_timeout),
        Err(SettingsValidationError::TimeoutOutOfRange { .. })
    ));
    bad_timeout.timeout_secs = 31;
    assert!(matches!(
        validate_tsa_endpoint(&bad_timeout),
        Err(SettingsValidationError::TimeoutOutOfRange { .. })
    ));

    // OCSP/CRL allows http when allow_http=true, rejects when false
    assert!(validate_ocsp_crl_url("http://ocsp.example.org/ocsp", true).is_ok());
    assert!(validate_ocsp_crl_url("http://ocsp.example.org/ocsp", false).is_err());

    // Duplicate IDs and unknown default_tsa_id rejected
    let dup = SignatureLtvSettings {
        tsa_endpoints: vec![valid_tsa.clone(), valid_tsa.clone()],
        default_tsa_id: Some("primary".into()),
        ..Default::default()
    };
    assert!(matches!(
        dup.validate(),
        Err(SettingsValidationError::DuplicateEndpointId(_))
    ));
    let bad_default = SignatureLtvSettings {
        tsa_endpoints: vec![valid_tsa],
        default_tsa_id: Some("missing".into()),
        ..Default::default()
    };
    assert!(matches!(
        bad_default.validate(),
        Err(SettingsValidationError::UnknownDefaultTsaId(_))
    ));
}

// ===========================================================================
// 3. SSRF Policy & Offline-Mode Enforcement Tests
// ===========================================================================

#[test]
fn ssrf_ip_classification_and_address_validation_blocks_all_non_public_ips() {
    let prod_policy = NetworkPolicy {
        offline_only: false,
        allow_revocation_network: true,
        allow_http_for_ocsp_crl: true,
        connect_timeout: Duration::from_secs(3),
        total_timeout: Duration::from_secs(5),
        allow_loopback_for_test: false,
    };

    for blocked in [
        "127.0.0.1",
        "127.10.20.30",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.10",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "::1",
        "::",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "ff02::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "::ffff:169.254.169.254",
        "64:ff9b::169.254.169.254",
        "2002:7f00:0001::1",
    ] {
        let ip: std::net::IpAddr = blocked.parse().unwrap();
        assert_ne!(classify_ip(&ip), IpClass::PublicRoutable, "{blocked}");
        let sa = SocketAddr::new(ip, 443);
        assert!(
            matches!(
                validate_resolved_addresses(&[sa], &prod_policy),
                Err(LtvNetworkError::PolicyViolation(_))
            ),
            "expected {blocked} to be rejected by SSRF policy"
        );
    }

    // Public routable IPs are allowed
    for allowed in [
        "8.8.8.8",
        "1.1.1.1",
        "2606:4700:4700::1111",
        "::ffff:8.8.8.8",
    ] {
        let ip: std::net::IpAddr = allowed.parse().unwrap();
        assert_eq!(classify_ip(&ip), IpClass::PublicRoutable, "{allowed}");
        let sa = SocketAddr::new(ip, 443);
        assert!(validate_resolved_addresses(&[sa], &prod_policy).is_ok());
    }

    // Dual-record DNS rebinding (public + private) must be rejected
    let mixed = [
        SocketAddr::new("8.8.8.8".parse().unwrap(), 443),
        SocketAddr::new("10.0.0.5".parse().unwrap(), 443),
    ];
    assert!(matches!(
        validate_resolved_addresses(&mixed, &prod_policy),
        Err(LtvNetworkError::PolicyViolation(_))
    ));
}

#[tokio::test]
async fn offline_mode_and_disabled_revocation_refuse_before_connecting() {
    let offline = NetworkPolicy::offline();
    assert_eq!(
        fetch_timestamp_token("https://127.0.0.1:1/tsa", b"req", &offline).await,
        Err(LtvNetworkError::OfflineMode)
    );
    assert_eq!(
        fetch_ocsp_response("http://127.0.0.1:1/ocsp", b"req", &offline).await,
        Err(LtvNetworkError::OfflineMode)
    );
    assert_eq!(
        fetch_crl("http://127.0.0.1:1/ca.crl", &offline).await,
        Err(LtvNetworkError::OfflineMode)
    );

    let online_no_rev = NetworkPolicy {
        offline_only: false,
        allow_revocation_network: false,
        allow_http_for_ocsp_crl: true,
        connect_timeout: Duration::from_secs(2),
        total_timeout: Duration::from_secs(2),
        allow_loopback_for_test: false,
    };
    assert_eq!(
        fetch_ocsp_response("http://127.0.0.1:1/ocsp", b"req", &online_no_rev).await,
        Err(LtvNetworkError::RevocationNetworkDisabled)
    );
    assert_eq!(
        fetch_crl("http://127.0.0.1:1/ca.crl", &online_no_rev).await,
        Err(LtvNetworkError::RevocationNetworkDisabled)
    );

    // Production policy (allow_loopback_for_test = false) blocks loopback URL even when online!
    let prod_online = NetworkPolicy {
        offline_only: false,
        allow_revocation_network: true,
        allow_http_for_ocsp_crl: true,
        connect_timeout: Duration::from_secs(2),
        total_timeout: Duration::from_secs(2),
        allow_loopback_for_test: false,
    };
    assert!(matches!(
        fetch_ocsp_response("http://127.0.0.1:9/ocsp", b"req", &prod_online).await,
        Err(LtvNetworkError::PolicyViolation(_))
    ));
    assert!(matches!(
        fetch_crl("http://169.254.169.254/latest/meta-data", &prod_online).await,
        Err(LtvNetworkError::PolicyViolation(_))
    ));
    assert!(matches!(
        fetch_crl("file:///etc/passwd", &prod_online).await,
        Err(LtvNetworkError::PolicyViolation(_))
    ));
}

// ===========================================================================
// 4. Local Loopback Mock HTTP Server Tests (TSA, OCSP, CRL, Redirect, Limits)
// ===========================================================================

async fn spawn_one_shot_http_server(
    status_line: &'static str,
    extra_headers: &'static str,
    body: Vec<u8>,
    delay: Duration,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut req_buf = vec![0u8; 4096];
            let _ = stream.read(&mut req_buf).await;
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let header = format!(
                "HTTP/1.1 {status_line}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(&body).await;
            let _ = stream.shutdown().await;
        }
    });
    (addr, handle)
}

#[tokio::test]
async fn local_mock_http_server_fetches_tsa_ocsp_crl_and_enforces_limits() {
    let ca_key = TestKey::p256("mock-ca");
    let (_, ca_cert) = build_cert(
        1,
        "Mock CA",
        "Mock CA",
        &ca_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![ext_key_usage(0x06)], // keyCertSign + cRLSign
    );
    let tsa_key = TestKey::p256("mock-tsa");
    let (_, tsa_cert) = build_cert(
        2,
        "Mock TSA",
        "Mock CA",
        &tsa_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![ext_eku(&[ID_KP_TIME_STAMPING])],
    );
    let leaf_key = TestKey::p256("mock-leaf");
    let (_, leaf_cert) = build_cert(
        42,
        "Leaf Signer",
        "Mock CA",
        &leaf_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![],
    );

    let policy = NetworkPolicy::for_loopback_test(Duration::from_secs(3));

    // A. TSA fetch + verify round-trip
    let built_req =
        build_timestamp_request(b"signature-bytes", LtvDigestAlgorithm::Sha256, None).unwrap();
    let token_der = build_mock_timestamp_token(
        LtvDigestAlgorithm::Sha256,
        &built_req.hashed_message,
        Some(built_req.nonce),
        dt(2026, 6, 15, 12, 0, 0),
        &tsa_key,
        &tsa_cert,
    );
    let tsr_der = wrap_timestamp_resp(0, Some(&token_der));
    let (addr, handle) = spawn_one_shot_http_server(
        "200 OK",
        "Content-Type: application/timestamp-reply\r\n",
        tsr_der,
        Duration::ZERO,
    )
    .await;
    let resp = fetch_timestamp_token(&format!("http://{addr}/tsa"), &built_req.der, &policy)
        .await
        .unwrap();
    handle.await.unwrap();
    let extracted = parse_timestamp_response(&resp).unwrap();
    let verified =
        verify_timestamp_token(&extracted, b"signature-bytes", Some(built_req.nonce)).unwrap();
    assert_eq!(verified.tsa_common_name.as_deref(), Some("Mock TSA"));
    assert_eq!(verified.nonce, Some(built_req.nonce));

    // B. OCSP fetch + verify round-trip
    let ocsp_req = build_ocsp_request(&leaf_cert, &ca_cert, CertIdHashAlgorithm::Sha256).unwrap();
    let ocsp_resp_der = build_mock_ocsp_response(
        &leaf_cert,
        &ca_cert,
        &ca_key,
        &ca_cert,
        false,
        TestOcspStatus::Good,
        dt(2026, 6, 15, 11, 0, 0),
        Some(dt(2026, 6, 16, 11, 0, 0)),
        dt(2026, 6, 15, 11, 0, 0),
    );
    let (addr, handle) = spawn_one_shot_http_server(
        "200 OK",
        "Content-Type: application/ocsp-response\r\n",
        ocsp_resp_der,
        Duration::ZERO,
    )
    .await;
    let resp = fetch_ocsp_response(&format!("http://{addr}/ocsp"), &ocsp_req, &policy)
        .await
        .unwrap();
    handle.await.unwrap();
    let check_time = crypto::datetime_to_unix_secs(&dt(2026, 6, 15, 12, 0, 0));
    let ocsp_status = verify_ocsp_response(
        &resp,
        &leaf_cert,
        &ca_cert,
        check_time,
        None,
        RevocationSource::OcspOnline,
    )
    .unwrap();
    assert!(matches!(
        ocsp_status,
        RevocationStatus::Good {
            source: RevocationSource::OcspOnline,
            ..
        }
    ));

    // C. CRL fetch + verify round-trip
    let crl_der = build_mock_crl(
        &ca_key,
        &ca_cert,
        dt(2026, 6, 15, 0, 0, 0),
        Some(dt(2026, 6, 22, 0, 0, 0)),
        &[],
    );
    let (addr, handle) = spawn_one_shot_http_server(
        "200 OK",
        "Content-Type: application/pkix-crl\r\n",
        crl_der,
        Duration::ZERO,
    )
    .await;
    let fetched_crl = fetch_crl(&format!("http://{addr}/ca.crl"), &policy)
        .await
        .unwrap();
    handle.await.unwrap();
    let crl_status = verify_crl_for_cert(
        &fetched_crl,
        &leaf_cert,
        &ca_cert,
        check_time,
        RevocationSource::CrlOnline,
    )
    .unwrap();
    assert!(matches!(
        crl_status,
        RevocationStatus::Good {
            source: RevocationSource::CrlOnline,
            ..
        }
    ));

    // D. Redirect MUST be rejected
    let (addr, handle) = spawn_one_shot_http_server(
        "302 Found",
        "Location: http://127.0.0.1:9999/evil\r\n",
        Vec::new(),
        Duration::ZERO,
    )
    .await;
    let redir_err = fetch_crl(&format!("http://{addr}/redirect"), &policy)
        .await
        .unwrap_err();
    handle.await.unwrap();
    assert_eq!(redir_err, LtvNetworkError::RedirectRejected { status: 302 });

    // E. Oversized response (> 100 KiB for TSA) MUST be rejected
    let oversized = vec![0x41u8; MAX_TSA_RESPONSE_BYTES + 1024];
    let (addr, handle) = spawn_one_shot_http_server("200 OK", "", oversized, Duration::ZERO).await;
    let size_err = fetch_timestamp_token(&format!("http://{addr}/big"), &built_req.der, &policy)
        .await
        .unwrap_err();
    let _ = handle.await;
    assert_eq!(
        size_err,
        LtvNetworkError::ResponseTooLarge {
            max_bytes: MAX_TSA_RESPONSE_BYTES
        }
    );

    // F. Timeout MUST be enforced
    let fast_policy = NetworkPolicy::for_loopback_test(Duration::from_millis(150));
    let (addr, handle) =
        spawn_one_shot_http_server("200 OK", "", b"late".to_vec(), Duration::from_millis(800))
            .await;
    let timeout_err = fetch_crl(&format!("http://{addr}/slow"), &fast_policy)
        .await
        .unwrap_err();
    handle.abort();
    assert_eq!(timeout_err, LtvNetworkError::Timeout);
}

// ===========================================================================
// 5. RFC 3161 TSP Verification & CMS Unsigned Attribute Tests
// ===========================================================================

#[test]
fn tsp_round_trip_p256_and_p384_and_negative_cases() {
    let ca_key = TestKey::p384("tsa-ca");
    let (_, _ca_cert) = build_cert(
        1,
        "TSA Root CA",
        "TSA Root CA",
        &ca_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![],
    );
    let tsa_key = TestKey::p384("tsa-p384");
    let (_, tsa_cert) = build_cert(
        10,
        "P384 TSA",
        "TSA Root CA",
        &tsa_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2028, 1, 1, 0, 0, 0),
        vec![ext_eku(&[ID_KP_TIME_STAMPING])],
    );

    let msg = b"hello timestamp payload";
    let req = build_timestamp_request(msg, LtvDigestAlgorithm::Sha384, None).unwrap();
    let tok = build_mock_timestamp_token(
        LtvDigestAlgorithm::Sha384,
        &req.hashed_message,
        Some(req.nonce),
        dt(2026, 5, 1, 10, 30, 0),
        &tsa_key,
        &tsa_cert,
    );

    // Valid P-384 / SHA-384 token
    let verified = verify_timestamp_token(&tok, msg, Some(req.nonce)).unwrap();
    assert_eq!(verified.gen_time_utc, "2026-05-01T10:30:00Z");
    assert_eq!(verified.digest_algorithm, LtvDigestAlgorithm::Sha384);
    assert_eq!(verified.summary().digest_algorithm, "SHA-384");

    // Rejected PKIStatus
    let rejected_resp = wrap_timestamp_resp(2, None);
    assert!(matches!(
        parse_timestamp_response(&rejected_resp),
        Err(TspError::RejectedByTsa { status: 2, .. })
    ));

    // Wrong digest
    assert_eq!(
        verify_timestamp_token(&tok, b"different payload", Some(req.nonce)),
        Err(TspError::DigestMismatch)
    );

    // Wrong nonce
    assert_eq!(
        verify_timestamp_token(&tok, msg, Some(req.nonce.wrapping_add(1))),
        Err(TspError::NonceMismatch)
    );

    // Missing id-kp-timeStamping EKU
    let (_, no_eku_cert) = build_cert(
        11,
        "No EKU TSA",
        "TSA Root CA",
        &tsa_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2028, 1, 1, 0, 0, 0),
        vec![],
    );
    let no_eku_tok = build_mock_timestamp_token(
        LtvDigestAlgorithm::Sha384,
        &req.hashed_message,
        Some(req.nonce),
        dt(2026, 5, 1, 10, 30, 0),
        &tsa_key,
        &no_eku_cert,
    );
    assert_eq!(
        verify_timestamp_token(&no_eku_tok, msg, Some(req.nonce)),
        Err(TspError::MissingTimeStampingEku)
    );

    // Expired TSA cert at genTime
    let expired_tok = build_mock_timestamp_token(
        LtvDigestAlgorithm::Sha384,
        &req.hashed_message,
        Some(req.nonce),
        dt(2029, 1, 1, 0, 0, 0), // after 2028-01-01
        &tsa_key,
        &tsa_cert,
    );
    assert_eq!(
        verify_timestamp_token(&expired_tok, msg, Some(req.nonce)),
        Err(TspError::TsaCertNotValidAtGenTime)
    );

    // Tampered token signature fails
    let mut tampered = tok.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    assert!(matches!(
        verify_timestamp_token(&tampered, msg, Some(req.nonce)),
        Err(TspError::SignatureInvalid | TspError::MalformedDer(_))
    ));

    // Attach to CMS SignerInfo as id-aa-signatureTimeStampToken & extract back
    let signer_key = TestKey::p256("doc-signer");
    let (_, signer_cert) = build_cert(
        20,
        "Doc Signer",
        "TSA Root CA",
        &signer_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2028, 1, 1, 0, 0, 0),
        vec![],
    );
    let dummy_sig = signer_key.sign_bytes(b"doc-hash");
    let tbs = signer_cert.tbs_certificate();
    let cms_sd = SignedData {
        version: CmsVersion::V1,
        digest_algorithms: SetOfVec::try_from(vec![
            LtvDigestAlgorithm::Sha256.algorithm_identifier()
        ])
        .unwrap(),
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.1"),
            econtent: None,
        },
        certificates: Some(CertificateSet(
            SetOfVec::try_from(vec![CertificateChoices::Certificate(signer_cert.clone())]).unwrap(),
        )),
        crls: None,
        signer_infos: SignerInfos(
            SetOfVec::try_from(vec![SignerInfo {
                version: CmsVersion::V1,
                sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                    issuer: tbs.issuer().clone(),
                    serial_number: tbs.serial_number().clone(),
                }),
                digest_alg: LtvDigestAlgorithm::Sha256.algorithm_identifier(),
                signed_attrs: None,
                signature_algorithm: signer_key.sig_alg(),
                signature: OctetString::new(dummy_sig.clone()).unwrap(),
                unsigned_attrs: None,
            }])
            .unwrap(),
        ),
    };
    let cms_der = ContentInfo {
        content_type: tsp::ID_SIGNED_DATA,
        content: Any::encode_from(&cms_sd).unwrap(),
    }
    .to_der()
    .unwrap();

    // Attaching a token that covers wrong bytes MUST fail
    assert_eq!(
        attach_signature_timestamp_to_cms(&cms_der, &tok, Some(req.nonce)),
        Err(TspError::DigestMismatch)
    );

    // Build a token over SignerInfo.signature and attach
    let sig_req = build_timestamp_request(&dummy_sig, LtvDigestAlgorithm::Sha256, None).unwrap();
    let sig_tok = build_mock_timestamp_token(
        LtvDigestAlgorithm::Sha256,
        &sig_req.hashed_message,
        Some(sig_req.nonce),
        dt(2026, 5, 1, 10, 30, 0),
        &tsa_key,
        &tsa_cert,
    );
    let (bt_cms, verified_bt) =
        attach_signature_timestamp_to_cms(&cms_der, &sig_tok, Some(sig_req.nonce)).unwrap();
    assert_eq!(verified_bt.tsa_common_name.as_deref(), Some("P384 TSA"));
    let extracted_sig = extract_signer_signature_value(&bt_cms).unwrap();
    assert_eq!(extracted_sig, dummy_sig);
    let extracted_tokens = extract_signature_timestamps_from_cms(&bt_cms).unwrap();
    assert_eq!(extracted_tokens.len(), 1);
    let re_verified =
        verify_timestamp_token(&extracted_tokens[0], &extracted_sig, Some(sig_req.nonce)).unwrap();
    assert_eq!(re_verified.gen_time_utc, "2026-05-01T10:30:00Z");

    // TimeStampToken without signedAttrs MUST fail closed (RFC 5652 §5.3)
    let mut tst_inner = Vec::new();
    tst_inner.extend_from_slice(&Uint::new(&[1]).unwrap().to_der().unwrap());
    tst_inner.extend_from_slice(&ObjectIdentifier::new_unwrap("1.2.3.4").to_der().unwrap());
    let mut imp = LtvDigestAlgorithm::Sha384
        .algorithm_identifier()
        .to_der()
        .unwrap();
    imp.extend_from_slice(
        &OctetString::new(req.hashed_message.clone())
            .unwrap()
            .to_der()
            .unwrap(),
    );
    tst_inner.extend_from_slice(&encode_tlv(0x30, &imp));
    tst_inner.extend_from_slice(&Uint::new(&[7]).unwrap().to_der().unwrap());
    tst_inner.extend_from_slice(
        &GeneralizedTime::from_date_time(dt(2026, 5, 1, 10, 30, 0))
            .to_der()
            .unwrap(),
    );
    let raw_tst = encode_tlv(0x30, &tst_inner);
    let raw_sig = tsa_key.sign_bytes(&raw_tst);
    let tsa_tbs = tsa_cert.tbs_certificate();
    let no_attrs_sd = SignedData {
        version: CmsVersion::V3,
        digest_algorithms: SetOfVec::try_from(vec![tsa_key.digest_alg().algorithm_identifier()])
            .unwrap(),
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: tsp::ID_CT_TST_INFO,
            econtent: Some(Any::encode_from(&OctetString::new(raw_tst).unwrap()).unwrap()),
        },
        certificates: Some(CertificateSet(
            SetOfVec::try_from(vec![CertificateChoices::Certificate(tsa_cert.clone())]).unwrap(),
        )),
        crls: None,
        signer_infos: SignerInfos(
            SetOfVec::try_from(vec![SignerInfo {
                version: CmsVersion::V1,
                sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                    issuer: tsa_tbs.issuer().clone(),
                    serial_number: tsa_tbs.serial_number().clone(),
                }),
                digest_alg: tsa_key.digest_alg().algorithm_identifier(),
                signed_attrs: None,
                signature_algorithm: tsa_key.sig_alg(),
                signature: OctetString::new(raw_sig).unwrap(),
                unsigned_attrs: None,
            }])
            .unwrap(),
        ),
    };
    let no_attrs_tok = ContentInfo {
        content_type: tsp::ID_SIGNED_DATA,
        content: Any::encode_from(&no_attrs_sd).unwrap(),
    }
    .to_der()
    .unwrap();
    assert!(matches!(
        verify_timestamp_token(&no_attrs_tok, msg, None),
        Err(TspError::InvalidTstInfo(_))
    ));

    // TSTInfo with critical [1] IMPLICIT extension MUST fail closed (RFC 3161 §2.4.2)
    let crit_oid = ObjectIdentifier::new_unwrap("1.2.3.4.5.99");
    let mut ext_inner = crit_oid.to_der().unwrap();
    ext_inner.extend_from_slice(&true.to_der().unwrap());
    ext_inner.extend_from_slice(
        &OctetString::new(vec![0x05, 0x00])
            .unwrap()
            .to_der()
            .unwrap(),
    );
    let crit_ext_seq = encode_tlv(0x30, &ext_inner);
    let mut tst_crit_inner = tst_inner;
    tst_crit_inner.extend_from_slice(&encode_tlv(0xA1, &crit_ext_seq));
    let crit_tst_der = encode_tlv(0x30, &tst_crit_inner);
    let crit_tst_hash = tsa_key.digest_alg().hash(&crit_tst_der);
    let crit_attrs = SetOfVec::try_from(vec![
        Attribute {
            oid: tsp::ID_CONTENT_TYPE,
            values: SetOfVec::try_from(vec![Any::encode_from(&tsp::ID_CT_TST_INFO).unwrap()])
                .unwrap(),
        },
        Attribute {
            oid: tsp::ID_MESSAGE_DIGEST,
            values: SetOfVec::try_from(vec![Any::encode_from(
                &OctetString::new(crit_tst_hash).unwrap(),
            )
            .unwrap()])
            .unwrap(),
        },
    ])
    .unwrap();
    let crit_sig = tsa_key.sign_bytes(&crit_attrs.to_der().unwrap());
    let crit_sd = SignedData {
        version: CmsVersion::V3,
        digest_algorithms: SetOfVec::try_from(vec![tsa_key.digest_alg().algorithm_identifier()])
            .unwrap(),
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: tsp::ID_CT_TST_INFO,
            econtent: Some(Any::encode_from(&OctetString::new(crit_tst_der).unwrap()).unwrap()),
        },
        certificates: Some(CertificateSet(
            SetOfVec::try_from(vec![CertificateChoices::Certificate(tsa_cert.clone())]).unwrap(),
        )),
        crls: None,
        signer_infos: SignerInfos(
            SetOfVec::try_from(vec![SignerInfo {
                version: CmsVersion::V1,
                sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                    issuer: tsa_tbs.issuer().clone(),
                    serial_number: tsa_tbs.serial_number().clone(),
                }),
                digest_alg: tsa_key.digest_alg().algorithm_identifier(),
                signed_attrs: Some(crit_attrs),
                signature_algorithm: tsa_key.sig_alg(),
                signature: OctetString::new(crit_sig).unwrap(),
                unsigned_attrs: None,
            }])
            .unwrap(),
        ),
    };
    let crit_tok = ContentInfo {
        content_type: tsp::ID_SIGNED_DATA,
        content: Any::encode_from(&crit_sd).unwrap(),
    }
    .to_der()
    .unwrap();
    assert_eq!(
        verify_timestamp_token(&crit_tok, msg, None),
        Err(TspError::UnsupportedCriticalExtension(
            "1.2.3.4.5.99".into()
        ))
    );
}

// ===========================================================================
// 6. RFC 6960 OCSP & AIA Extraction Tests
// ===========================================================================

#[test]
fn ocsp_aia_extraction_and_verification_states() {
    let ca_key = TestKey::p256("ocsp-ca");
    let (_, ca_cert) = build_cert(
        1,
        "OCSP CA",
        "OCSP CA",
        &ca_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![ext_key_usage(0x06)],
    );
    let rogue_key = TestKey::p256("rogue-ca");
    let (_, rogue_cert) = build_cert(
        99,
        "Rogue CA",
        "Rogue CA",
        &rogue_key,
        &rogue_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![],
    );
    let leaf_key = TestKey::p256("ocsp-leaf");
    let (_, leaf_cert) = build_cert(
        7,
        "OCSP Leaf",
        "OCSP CA",
        &leaf_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![
            ext_aia_ocsp(&[
                "http://ocsp.example.org/status",
                "ldap://ignored.example.org",
            ]),
            ext_cdp_crl(&[
                "http://crl.example.org/ca.crl",
                "https://crl2.example.org/ca.crl",
            ]),
        ],
    );

    // AIA & CDP URL extraction
    assert_eq!(
        extract_ocsp_urls_from_cert(&leaf_cert),
        vec!["http://ocsp.example.org/status".to_string()]
    );
    assert_eq!(
        extract_crl_urls_from_cert(&leaf_cert),
        vec![
            "http://crl.example.org/ca.crl".to_string(),
            "https://crl2.example.org/ca.crl".to_string(),
        ]
    );

    // Both SHA-256 and SHA-1 OCSPRequest DER encode cleanly
    assert!(build_ocsp_request(&leaf_cert, &ca_cert, CertIdHashAlgorithm::Sha256).is_ok());
    assert!(build_ocsp_request(&leaf_cert, &ca_cert, CertIdHashAlgorithm::Sha1).is_ok());

    let now = crypto::datetime_to_unix_secs(&dt(2026, 6, 15, 12, 0, 0));

    // Delegated responder with id-kp-OCSPSigning EKU -> Good
    let del_key = TestKey::p256("delegated-ocsp");
    let (del_cert_der, del_cert) = build_cert(
        50,
        "Delegated OCSP",
        "OCSP CA",
        &del_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![ext_eku(&[ID_KP_OCSP_SIGNING])],
    );
    assert!(
        crypto::cert_has_eku(&del_cert, ID_KP_OCSP_SIGNING),
        "del_cert EKU"
    );
    assert_eq!(
        del_cert.to_der().unwrap(),
        del_cert_der,
        "del_cert roundtrip DER"
    );
    crypto::verify_cert_issued_by(&del_cert_der, &del_cert, &ca_cert)
        .expect("del_cert must verify under ca_cert");
    let good_resp = build_mock_ocsp_response(
        &leaf_cert,
        &ca_cert,
        &del_key,
        &del_cert,
        true,
        TestOcspStatus::Good,
        dt(2026, 6, 15, 0, 0, 0),
        Some(dt(2026, 6, 16, 0, 0, 0)),
        dt(2026, 6, 15, 1, 0, 0),
    );
    let good_res = verify_ocsp_response(
        &good_resp,
        &leaf_cert,
        &ca_cert,
        now,
        None,
        RevocationSource::OcspEmbeddedDss,
    )
    .expect("delegated OCSP response should verify as Good");
    assert!(
        matches!(
            good_res,
            RevocationStatus::Good {
                source: RevocationSource::OcspEmbeddedDss,
                ..
            }
        ),
        "unexpected status: {good_res:?}"
    );

    // Revoked with KeyCompromise
    let rev_dt = dt(2026, 6, 10, 8, 0, 0);
    let rev_resp = build_mock_ocsp_response(
        &leaf_cert,
        &ca_cert,
        &del_key,
        &del_cert,
        true,
        TestOcspStatus::Revoked {
            rev_time: rev_dt,
            reason: Some(1),
        },
        dt(2026, 6, 15, 0, 0, 0),
        Some(dt(2026, 6, 16, 0, 0, 0)),
        dt(2026, 6, 15, 1, 0, 0),
    );
    assert_eq!(
        verify_ocsp_response(
            &rev_resp,
            &leaf_cert,
            &ca_cert,
            now,
            None,
            RevocationSource::OcspOnline,
        )
        .unwrap(),
        RevocationStatus::Revoked {
            source: RevocationSource::OcspOnline,
            revocation_time_unix: crypto::datetime_to_unix_secs(&rev_dt),
            reason: Some(CrlReason::KeyCompromise),
        }
    );

    // Unknown status
    let unk_resp = build_mock_ocsp_response(
        &leaf_cert,
        &ca_cert,
        &ca_key,
        &ca_cert,
        false,
        TestOcspStatus::Unknown,
        dt(2026, 6, 15, 0, 0, 0),
        Some(dt(2026, 6, 16, 0, 0, 0)),
        dt(2026, 6, 15, 1, 0, 0),
    );
    assert!(matches!(
        verify_ocsp_response(
            &unk_resp,
            &leaf_cert,
            &ca_cert,
            now,
            None,
            RevocationSource::OcspOnline,
        ),
        Ok(RevocationStatus::Unknown { .. })
    ));

    // Expired OCSP response -> Indeterminate (NEVER Good!)
    let expired_time = crypto::datetime_to_unix_secs(&dt(2026, 6, 17, 0, 0, 0));
    assert!(matches!(
        verify_ocsp_response(
            &good_resp,
            &leaf_cert,
            &ca_cert,
            expired_time,
            None,
            RevocationSource::OcspOnline,
        ),
        Ok(RevocationStatus::Indeterminate { .. })
    ));

    // Delegated responder WITHOUT id-kp-OCSPSigning EKU -> UnauthorizedResponder
    let (_, no_eku_del) = build_cert(
        51,
        "No EKU Responder",
        "OCSP CA",
        &del_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![],
    );
    let bad_eku_resp = build_mock_ocsp_response(
        &leaf_cert,
        &ca_cert,
        &del_key,
        &no_eku_del,
        true,
        TestOcspStatus::Good,
        dt(2026, 6, 15, 0, 0, 0),
        Some(dt(2026, 6, 16, 0, 0, 0)),
        dt(2026, 6, 15, 1, 0, 0),
    );
    assert_eq!(
        verify_ocsp_response(
            &bad_eku_resp,
            &leaf_cert,
            &ca_cert,
            now,
            None,
            RevocationSource::OcspOnline,
        ),
        Err(OcspError::UnauthorizedResponder)
    );

    // Wrong responder signature (signed with rogue key, claiming CA responder) -> SignatureInvalid
    let forged_resp = build_mock_ocsp_response(
        &leaf_cert,
        &ca_cert,
        &rogue_key,
        &ca_cert,
        false,
        TestOcspStatus::Good,
        dt(2026, 6, 15, 0, 0, 0),
        Some(dt(2026, 6, 16, 0, 0, 0)),
        dt(2026, 6, 15, 1, 0, 0),
    );
    assert!(matches!(
        verify_ocsp_response(
            &forged_resp,
            &leaf_cert,
            &ca_cert,
            now,
            None,
            RevocationSource::OcspOnline,
        ),
        Err(OcspError::SignatureInvalid(_))
    ));

    // Non-successful OCSPResponseStatus (tryLater = 3)
    let try_later = encode_tlv(0x30, &encode_tlv(0x0A, &[3]));
    assert_eq!(
        verify_ocsp_response(
            &try_later,
            &leaf_cert,
            &ca_cert,
            now,
            None,
            RevocationSource::OcspOnline,
        ),
        Err(OcspError::ResponseStatus { status: 3 })
    );

    // Critical extension in responseExtensions OR singleExtensions MUST fail closed (RFC 6960 §4.4)
    let build_ocsp_with_critical_ext = |in_single: bool| -> Vec<u8> {
        let issuer_name_der = ca_cert.tbs_certificate().subject().to_der().unwrap();
        let issuer_key_bits = ca_cert
            .tbs_certificate()
            .subject_public_key_info()
            .subject_public_key
            .raw_bytes();
        let mut cid = AlgorithmIdentifierOwned {
            oid: ID_SHA256,
            parameters: Some(Any::null()),
        }
        .to_der()
        .unwrap();
        cid.extend_from_slice(
            &OctetString::new(sha2::Sha256::digest(&issuer_name_der).to_vec())
                .unwrap()
                .to_der()
                .unwrap(),
        );
        cid.extend_from_slice(
            &OctetString::new(sha2::Sha256::digest(issuer_key_bits).to_vec())
                .unwrap()
                .to_der()
                .unwrap(),
        );
        cid.extend_from_slice(
            &Uint::new(leaf_cert.tbs_certificate().serial_number().as_bytes())
                .unwrap()
                .to_der()
                .unwrap(),
        );
        let crit_oid = ObjectIdentifier::new_unwrap("1.2.3.4.5.88");
        let mut ext_inner = crit_oid.to_der().unwrap();
        ext_inner.extend_from_slice(&true.to_der().unwrap());
        ext_inner.extend_from_slice(
            &OctetString::new(vec![0x05, 0x00])
                .unwrap()
                .to_der()
                .unwrap(),
        );
        let exts_seq = encode_tlv(0x30, &encode_tlv(0x30, &ext_inner));
        let exts_tagged = encode_tlv(0xA1, &exts_seq);

        let mut single_inner = encode_tlv(0x30, &cid);
        single_inner.extend_from_slice(&[0x80, 0x00]); // good
        single_inner.extend_from_slice(
            &GeneralizedTime::from_date_time(dt(2026, 6, 15, 0, 0, 0))
                .to_der()
                .unwrap(),
        );
        if in_single {
            single_inner.extend_from_slice(&exts_tagged);
        }
        let responses_der = encode_tlv(0x30, &encode_tlv(0x30, &single_inner));
        let mut tbs_inner = encode_tlv(0xA1, &issuer_name_der);
        tbs_inner.extend_from_slice(
            &GeneralizedTime::from_date_time(dt(2026, 6, 15, 1, 0, 0))
                .to_der()
                .unwrap(),
        );
        tbs_inner.extend_from_slice(&responses_der);
        if !in_single {
            tbs_inner.extend_from_slice(&exts_tagged);
        }
        let tbs_der = encode_tlv(0x30, &tbs_inner);
        let sig = ca_key.sign_bytes(&tbs_der);
        let mut basic_inner = tbs_der;
        basic_inner.extend_from_slice(&ca_key.sig_alg().to_der().unwrap());
        basic_inner.extend_from_slice(&BitString::from_bytes(&sig).unwrap().to_der().unwrap());
        let basic_der = encode_tlv(0x30, &basic_inner);
        let mut rb = ocsp::ID_PKIX_OCSP_BASIC.to_der().unwrap();
        rb.extend_from_slice(&OctetString::new(basic_der).unwrap().to_der().unwrap());
        let mut ocsp_inner = encode_tlv(0x0A, &[0]);
        ocsp_inner.extend_from_slice(&encode_tlv(0xA0, &encode_tlv(0x30, &rb)));
        encode_tlv(0x30, &ocsp_inner)
    };
    assert_eq!(
        verify_ocsp_response(
            &build_ocsp_with_critical_ext(false),
            &leaf_cert,
            &ca_cert,
            now,
            None,
            RevocationSource::OcspOnline,
        ),
        Err(OcspError::UnsupportedCriticalExtension(
            "1.2.3.4.5.88".into()
        ))
    );
    assert_eq!(
        verify_ocsp_response(
            &build_ocsp_with_critical_ext(true),
            &leaf_cert,
            &ca_cert,
            now,
            None,
            RevocationSource::OcspOnline,
        ),
        Err(OcspError::UnsupportedCriticalExtension(
            "1.2.3.4.5.88".into()
        ))
    );
    let _ = rogue_cert;
}

// ===========================================================================
// 7. RFC 5280 CRL Verification Tests
// ===========================================================================

#[test]
fn crl_verification_good_revoked_expired_wrong_sig_and_missing_key_usage() {
    let ca_key = TestKey::p256("crl-ca");
    let (_, ca_cert) = build_cert(
        1,
        "CRL CA",
        "CRL CA",
        &ca_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![ext_key_usage(0x06)], // keyCertSign + cRLSign
    );
    let (_, ca_no_crl_ku) = build_cert(
        2,
        "CRL CA",
        "CRL CA",
        &ca_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![ext_key_usage(0x04)], // keyCertSign ONLY, no cRLSign
    );
    let leaf_key = TestKey::p256("crl-leaf");
    let (_, leaf_good) = build_cert(
        10,
        "Good Leaf",
        "CRL CA",
        &leaf_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![],
    );
    let (_, leaf_revoked) = build_cert(
        11,
        "Revoked Leaf",
        "CRL CA",
        &leaf_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![],
    );

    let rev_dt = dt(2026, 6, 1, 9, 0, 0);
    let crl_der = build_mock_crl(
        &ca_key,
        &ca_cert,
        dt(2026, 6, 10, 0, 0, 0),
        Some(dt(2026, 6, 20, 0, 0, 0)),
        &[(11, rev_dt, Some(4))], // Superseded
    );

    let now = crypto::datetime_to_unix_secs(&dt(2026, 6, 15, 0, 0, 0));

    // Not revoked -> Good
    assert!(matches!(
        verify_crl_for_cert(
            &crl_der,
            &leaf_good,
            &ca_cert,
            now,
            RevocationSource::CrlEmbeddedDss,
        ),
        Ok(RevocationStatus::Good {
            source: RevocationSource::CrlEmbeddedDss,
            ..
        })
    ));

    // Revoked serial -> Revoked with Superseded
    assert_eq!(
        verify_crl_for_cert(
            &crl_der,
            &leaf_revoked,
            &ca_cert,
            now,
            RevocationSource::CrlEmbeddedDss,
        )
        .unwrap(),
        RevocationStatus::Revoked {
            source: RevocationSource::CrlEmbeddedDss,
            revocation_time_unix: crypto::datetime_to_unix_secs(&rev_dt),
            reason: Some(CrlReason::Superseded),
        }
    );

    // Expired CRL -> Indeterminate (NEVER Good!)
    let after_next = crypto::datetime_to_unix_secs(&dt(2026, 6, 21, 0, 0, 0));
    assert!(matches!(
        verify_crl_for_cert(
            &crl_der,
            &leaf_good,
            &ca_cert,
            after_next,
            RevocationSource::CrlOnline,
        ),
        Ok(RevocationStatus::Indeterminate { .. })
    ));

    // Missing cRLSign KeyUsage on issuer -> error
    assert_eq!(
        verify_crl_for_cert(
            &crl_der,
            &leaf_good,
            &ca_no_crl_ku,
            now,
            RevocationSource::CrlOnline,
        ),
        Err(CrlError::IssuerMissingCrlSignKeyUsage)
    );

    // Wrong signature -> SignatureInvalid
    let other_key = TestKey::p256("other-crl-key");
    let forged_crl = build_mock_crl(
        &other_key,
        &ca_cert,
        dt(2026, 6, 10, 0, 0, 0),
        Some(dt(2026, 6, 20, 0, 0, 0)),
        &[],
    );
    assert_eq!(
        verify_crl_for_cert(
            &forged_crl,
            &leaf_good,
            &ca_cert,
            now,
            RevocationSource::CrlOnline,
        ),
        Err(CrlError::SignatureInvalid)
    );

    // Critical deltaCRLIndicator (2.5.29.27) MUST fail closed (never treat delta CRL as Good)
    let mut delta_tbs = Vec::new();
    delta_tbs.extend_from_slice(&Uint::new(&[1]).unwrap().to_der().unwrap());
    delta_tbs.extend_from_slice(&ca_key.sig_alg().to_der().unwrap());
    delta_tbs.extend_from_slice(&ca_cert.tbs_certificate().subject().to_der().unwrap());
    delta_tbs.extend_from_slice(
        &GeneralizedTime::from_date_time(dt(2026, 6, 10, 0, 0, 0))
            .to_der()
            .unwrap(),
    );
    delta_tbs.extend_from_slice(
        &GeneralizedTime::from_date_time(dt(2026, 6, 20, 0, 0, 0))
            .to_der()
            .unwrap(),
    );
    let delta_oid = ObjectIdentifier::new_unwrap("2.5.29.27");
    let mut ext_inner = delta_oid.to_der().unwrap();
    ext_inner.extend_from_slice(&true.to_der().unwrap());
    ext_inner.extend_from_slice(
        &OctetString::new(Uint::new(&[1]).unwrap().to_der().unwrap())
            .unwrap()
            .to_der()
            .unwrap(),
    );
    let exts_seq = encode_tlv(0x30, &encode_tlv(0x30, &ext_inner));
    delta_tbs.extend_from_slice(&encode_tlv(0xA0, &exts_seq));
    let delta_tbs_der = encode_tlv(0x30, &delta_tbs);
    let delta_sig = ca_key.sign_bytes(&delta_tbs_der);
    let mut delta_crl_inner = Vec::new();
    delta_crl_inner.extend_from_slice(&delta_tbs_der);
    delta_crl_inner.extend_from_slice(&ca_key.sig_alg().to_der().unwrap());
    delta_crl_inner
        .extend_from_slice(&BitString::from_bytes(&delta_sig).unwrap().to_der().unwrap());
    let delta_crl_der = encode_tlv(0x30, &delta_crl_inner);
    assert_eq!(
        verify_crl_for_cert(
            &delta_crl_der,
            &leaf_good,
            &ca_cert,
            now,
            RevocationSource::CrlOnline,
        ),
        Err(CrlError::UnsupportedCriticalExtension("2.5.29.27".into()))
    );
}

// ===========================================================================
// 8. PDF /DSS & /VRI Incremental Append, Deduplication & Read-Back Tests
// ===========================================================================

#[test]
fn dss_and_vri_incremental_append_preserves_prefix_and_deduplicates() {
    let base_pdf = minimal_pdf();
    assert_eq!(read_dss_from_bytes(&base_pdf).unwrap(), None);

    let vri_key_1 = vri_key_for_signature_contents(b"fake-cms-signature-1");
    let mut update1 = DssStore::default();
    update1.certs.push(b"cert-A-der".to_vec());
    update1.certs.push(b"cert-B-der".to_vec());
    update1.ocsps.push(b"ocsp-1-der".to_vec());
    update1.crls.push(b"crl-1-der".to_vec());
    update1.vri.insert(
        vri_key_1.clone(),
        VriEntry {
            certs: vec![b"cert-A-der".to_vec()],
            ocsps: vec![b"ocsp-1-der".to_vec()],
            crls: vec![],
            tu: Some("D:20260615120000Z".into()),
        },
    );

    let pdf_v1 = append_dss_incremental(&base_pdf, &update1).unwrap();
    // Exact original byte prefix MUST be preserved verbatim!
    assert!(pdf_v1.starts_with(&base_pdf));
    assert!(pdf_v1.len() > base_pdf.len());

    let read1 = read_dss_from_bytes(&pdf_v1).unwrap().unwrap();
    assert_eq!(
        read1.certs,
        vec![b"cert-A-der".to_vec(), b"cert-B-der".to_vec()]
    );
    assert_eq!(read1.ocsps, vec![b"ocsp-1-der".to_vec()]);
    assert_eq!(read1.crls, vec![b"crl-1-der".to_vec()]);
    assert_eq!(
        read1.vri.get(&vri_key_1).unwrap().tu.as_deref(),
        Some("D:20260615120000Z")
    );
    assert_eq!(read1.summary().vri_keys, vec![vri_key_1.clone()]);

    // Second incremental update with duplicate cert-A + new cert-C + new VRI key
    let vri_key_2 = vri_key_for_signature_contents(b"fake-cms-signature-2");
    let mut update2 = DssStore::default();
    update2.certs.push(b"cert-A-der".to_vec()); // duplicate!
    update2.certs.push(b"cert-C-der".to_vec()); // new
    update2.vri.insert(
        vri_key_2.clone(),
        VriEntry {
            certs: vec![b"cert-C-der".to_vec()],
            ocsps: vec![],
            crls: vec![b"crl-1-der".to_vec()], // reuse existing stream!
            tu: None,
        },
    );

    let pdf_v2 = append_dss_incremental(&pdf_v1, &update2).unwrap();
    assert!(pdf_v2.starts_with(&pdf_v1));

    let read2 = read_dss_from_bytes(&pdf_v2).unwrap().unwrap();
    assert_eq!(
        read2.certs,
        vec![
            b"cert-A-der".to_vec(),
            b"cert-B-der".to_vec(),
            b"cert-C-der".to_vec(),
        ]
    );
    assert_eq!(read2.vri.len(), 2);
    assert!(read2.vri.contains_key(&vri_key_1));
    assert!(read2.vri.contains_key(&vri_key_2));

    // Invalid VRI key rejected
    let mut bad_vri = DssStore::default();
    bad_vri
        .vri
        .insert("not-a-valid-sha1-key".into(), VriEntry::default());
    assert!(matches!(
        append_dss_incremental(&base_pdf, &bad_vri),
        Err(DssError::InvalidVriKey(_))
    ));

    // FlateDecode decompression bomb in /DSS /Certs MUST fail closed via bounded decompression
    let mut bomb_doc = Document::load_mem(&base_pdf).unwrap();
    let payload = vec![0x41u8; dss::MAX_DSS_CERT_STREAM_BYTES + 4096];
    let mut bomb_stream = Stream::new(dictionary! {}, payload);
    bomb_stream.compress().unwrap();
    assert!(bomb_stream.is_compressed());
    assert!(bomb_stream.content.len() < 4096); // tiny compressed input, > 64 KiB inflated
    let bomb_id = bomb_doc.add_object(bomb_stream);
    let dss_id = bomb_doc.add_object(dictionary! {
        "Certs" => Object::Array(vec![Object::Reference(bomb_id)]),
    });
    let catalog_id = bomb_doc
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    bomb_doc
        .get_object_mut(catalog_id)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("DSS", Object::Reference(dss_id));
    let mut bomb_pdf = Vec::new();
    bomb_doc.save_to(&mut bomb_pdf).unwrap();
    assert!(matches!(
        read_dss_from_bytes(&bomb_pdf),
        Err(DssError::ResourceLimitExceeded(_))
    ));
}

// ===========================================================================
// 9. PDF /DocTimeStamp Prepare -> Mock TSA -> Finalize -> Offline Verify
// ===========================================================================

#[test]
fn doc_timestamp_prepare_finalize_chain_and_offline_verify() {
    let ca_key = TestKey::p256("dts-ca");
    let (_, _ca_cert) = build_cert(
        1,
        "DTS Root CA",
        "DTS Root CA",
        &ca_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![],
    );
    let tsa_key = TestKey::p256("dts-tsa");
    let (tsa_cert_der, tsa_cert) = build_cert(
        5,
        "Archive TSA",
        "DTS Root CA",
        &tsa_key,
        &ca_key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![ext_eku(&[ID_KP_TIME_STAMPING])],
    );

    // Start with a PDF that already contains a /DSS revision
    let base_pdf = minimal_pdf();
    let mut dss_update = DssStore::default();
    dss_update.certs.push(tsa_cert_der);
    let pdf_with_dss = append_dss_incremental(&base_pdf, &dss_update).unwrap();

    // 1. Prepare /DocTimeStamp #1
    let prep1 = prepare_doc_timestamp(
        &pdf_with_dss,
        LtvDigestAlgorithm::Sha256,
        DEFAULT_DOC_TIMESTAMP_PLACEHOLDER_BYTES,
    )
    .unwrap();
    assert_eq!(prep1.field_name, "DocTimeStamp1");
    assert!(prep1.staged_pdf.starts_with(&pdf_with_dss));

    // Reject finalizing with a mismatched digest token BEFORE splicing!
    let wrong_tok = build_mock_timestamp_token(
        LtvDigestAlgorithm::Sha256,
        &sha2::Sha256::digest(b"wrong-doc-bytes"),
        Some(12345),
        dt(2026, 6, 15, 12, 0, 0),
        &tsa_key,
        &tsa_cert,
    );
    assert!(matches!(
        finalize_doc_timestamp(&prep1, &wrong_tok, Some(12345)),
        Err(DocTimestampError::TimestampVerificationFailed(
            TspError::DigestMismatch
        ))
    ));

    // Finalize with valid mock TSA token over prep1.byte_range_digest
    let nonce1 = generate_nonce();
    let tok1 = build_mock_timestamp_token(
        LtvDigestAlgorithm::Sha256,
        &prep1.byte_range_digest,
        Some(nonce1),
        dt(2026, 6, 15, 12, 0, 0),
        &tsa_key,
        &tsa_cert,
    );
    let (lta_pdf1, ver1) = finalize_doc_timestamp(&prep1, &tok1, Some(nonce1)).unwrap();
    assert_eq!(ver1.gen_time_utc, "2026-06-15T12:00:00Z");
    // Prior bytes (base PDF + DSS) MUST be intact!
    assert!(lta_pdf1.starts_with(&pdf_with_dss));
    // /DSS MUST still be readable!
    assert_eq!(
        read_dss_from_bytes(&lta_pdf1).unwrap().unwrap().certs.len(),
        1
    );

    // Offline verification of /DocTimeStamp #1
    let verified_list1 = verify_doc_timestamps_offline(&lta_pdf1).unwrap();
    assert_eq!(verified_list1.len(), 1);
    assert_eq!(
        verified_list1[0].field_name.as_deref(),
        Some("DocTimeStamp1")
    );
    assert!(verified_list1[0].covers_full_revision);
    assert_eq!(verified_list1[0].token.gen_time_utc, "2026-06-15T12:00:00Z");

    // 2. Chain a second /DocTimeStamp (PAdES B-LTA renewal)
    let prep2 = prepare_doc_timestamp(
        &lta_pdf1,
        LtvDigestAlgorithm::Sha256,
        DEFAULT_DOC_TIMESTAMP_PLACEHOLDER_BYTES,
    )
    .unwrap();
    assert_eq!(prep2.field_name, "DocTimeStamp2");
    assert!(prep2.staged_pdf.starts_with(&lta_pdf1));

    let nonce2 = generate_nonce();
    let tok2 = build_mock_timestamp_token(
        LtvDigestAlgorithm::Sha256,
        &prep2.byte_range_digest,
        Some(nonce2),
        dt(2027, 6, 15, 12, 0, 0),
        &tsa_key,
        &tsa_cert,
    );
    let (lta_pdf2, _) = finalize_doc_timestamp(&prep2, &tok2, Some(nonce2)).unwrap();
    assert!(lta_pdf2.starts_with(&lta_pdf1));

    // BOTH chained /DocTimeStamp revisions verify offline!
    let verified_list2 = verify_doc_timestamps_offline(&lta_pdf2).unwrap();
    assert_eq!(verified_list2.len(), 2);
    assert!(verified_list2.iter().all(|v| v.covers_full_revision));

    // 3. Tampering a byte in the base PDF invalidates offline /DocTimeStamp verification!
    let mut tampered = lta_pdf1.clone();
    // Flip a byte inside the content stream ("Hello" -> "Iello")
    let pos = tampered.windows(5).position(|w| w == b"Hello").unwrap();
    tampered[pos] = b'I';
    assert!(matches!(
        verify_doc_timestamps_offline(&tampered),
        Err(DocTimestampError::TimestampVerificationFailed(
            TspError::DigestMismatch
        ))
    ));
}

#[test]
fn weak_algorithms_and_rsa_below_2048_bits_are_rejected() {
    use crate::signature_ltv::crypto::{
        verify_x509_signature, CryptoVerifyError, ECDSA_WITH_SHA1, ID_MD5, ID_SHA1, MD5_WITH_RSA,
        RSA_ENCRYPTION, SHA1_WITH_RSA, SHA256_WITH_RSA,
    };
    assert_eq!(
        LtvDigestAlgorithm::from_oid(&ID_SHA1),
        Err(CryptoVerifyError::DisallowedAlgorithm)
    );
    assert_eq!(
        LtvDigestAlgorithm::from_oid(&ID_MD5),
        Err(CryptoVerifyError::DisallowedAlgorithm)
    );

    let key = TestKey::p256("weak-check");
    let (_, cert) = build_cert(
        1,
        "Weak Check",
        "Weak Check",
        &key,
        &key,
        dt(2025, 1, 1, 0, 0, 0),
        dt(2030, 1, 1, 0, 0, 0),
        vec![],
    );
    for disallowed_oid in [MD5_WITH_RSA, SHA1_WITH_RSA, ECDSA_WITH_SHA1] {
        let alg = AlgorithmIdentifierOwned {
            oid: disallowed_oid,
            parameters: None,
        };
        assert_eq!(
            verify_x509_signature(&cert, &alg, None, b"tbs", b"sig"),
            Err(CryptoVerifyError::DisallowedAlgorithm)
        );
    }

    // Construct a cert carrying a 1024-bit RSA SPKI -> MUST be rejected with WeakKey!
    let mut mod1024 = vec![0x81u8; 128];
    mod1024[127] = 0x01;
    let rsa_pkcs1 = rsa::pkcs1::RsaPublicKey {
        modulus: der::asn1::UintRef::new(&mod1024).unwrap(),
        public_exponent: der::asn1::UintRef::new(&[0x01, 0x00, 0x01]).unwrap(),
    }
    .to_der()
    .unwrap();
    let weak_spki = SubjectPublicKeyInfoOwned {
        algorithm: AlgorithmIdentifierOwned {
            oid: RSA_ENCRYPTION,
            parameters: Some(Any::null()),
        },
        subject_public_key: BitString::from_bytes(&rsa_pkcs1).unwrap(),
    };
    #[derive(der::Sequence)]
    struct WeakValidity {
        nb: Time,
        na: Time,
    }
    #[derive(der::Sequence)]
    struct WeakTbs {
        #[asn1(context_specific = "0", tag_mode = "EXPLICIT")]
        version: u8,
        serial: Uint,
        signature: AlgorithmIdentifierOwned,
        issuer: Name,
        validity: WeakValidity,
        subject: Name,
        spki: SubjectPublicKeyInfoOwned,
    }
    #[derive(der::Sequence)]
    struct WeakCert {
        tbs: Any,
        sig_alg: AlgorithmIdentifierOwned,
        sig: BitString,
    }
    let tbs_der = WeakTbs {
        version: 2,
        serial: Uint::new(&[9]).unwrap(),
        signature: key.sig_alg(),
        issuer: Name::from_str("CN=Weak").unwrap(),
        validity: WeakValidity {
            nb: Time::UtcTime(UtcTime::from_date_time(dt(2025, 1, 1, 0, 0, 0)).unwrap()),
            na: Time::UtcTime(UtcTime::from_date_time(dt(2030, 1, 1, 0, 0, 0)).unwrap()),
        },
        subject: Name::from_str("CN=Weak").unwrap(),
        spki: weak_spki,
    }
    .to_der()
    .unwrap();
    let weak_cert_der = WeakCert {
        tbs: Any::from_der(&tbs_der).unwrap(),
        sig_alg: key.sig_alg(),
        sig: BitString::from_bytes(&key.sign_bytes(&tbs_der)).unwrap(),
    }
    .to_der()
    .unwrap();
    let weak_cert = Certificate::from_der(&weak_cert_der).unwrap();
    let sha256_rsa = AlgorithmIdentifierOwned {
        oid: SHA256_WITH_RSA,
        parameters: Some(Any::null()),
    };
    assert_eq!(
        verify_x509_signature(&weak_cert, &sha256_rsa, None, b"tbs", b"sig"),
        Err(CryptoVerifyError::WeakKey)
    );
}
