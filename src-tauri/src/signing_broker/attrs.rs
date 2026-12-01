//! The CMS `SignedAttributes` the broker signs (design §5.1 step 3, §8; v1.4.0).
//!
//! The broker encodes them itself, from values it computed or owns: `content-type` (id-data),
//! `message-digest` (its own hash of the staged ByteRange) and `signing-certificate-v2` (its
//! own certificate). PAdES baseline (ETSI EN 319 142-1) forbids the CMS `signing-time`
//! attribute: the claimed time is the `/M` entry of the signature dictionary, which the
//! broker supplies and the ByteRange covers (user decision 2026-11-29). Nothing a worker sends
//! is signed as-is.

use super::error::{BrokerError, SIGNATURE_SIGNING_FAILED};
use const_oid::ObjectIdentifier;
use der::asn1::{Any, OctetString, SetOfVec};
use der::{Decode, Encode, Sequence};
use sha2::Digest;
use x509_cert::attr::Attribute;
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::serial_number::SerialNumber;
use x509_cert::Certificate;

pub const ID_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.1");
pub const ID_CONTENT_TYPE: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.3");
pub const ID_MESSAGE_DIGEST: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.4");
pub const ID_SIGNING_TIME: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.5");
pub const ID_SIGNING_CERTIFICATE_V2: ObjectIdentifier =
    ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.2.47");

/// RFC 5035 `SigningCertificateV2` without policies.
#[derive(Sequence)]
struct SigningCertificateV2 {
    certs: Vec<EssCertIdV2>,
}

/// RFC 5035 `ESSCertIDv2`; `hashAlgorithm` omitted = SHA-256 (DER omits the default).
#[derive(Sequence)]
struct EssCertIdV2 {
    cert_hash: OctetString,
    issuer_serial: IssuerSerial,
}

#[derive(Sequence)]
struct IssuerSerial {
    issuer: Vec<GeneralName>,
    serial_number: SerialNumber,
}

fn failed() -> BrokerError {
    BrokerError::new(SIGNATURE_SIGNING_FAILED, "İmzalı nitelikler kodlanamadı")
}

fn attribute(oid: ObjectIdentifier, value: Any) -> Result<Attribute, BrokerError> {
    Ok(Attribute {
        oid,
        values: SetOfVec::try_from(vec![value]).map_err(|_| failed())?,
    })
}

/// DER of the `SET OF Attribute` (tag 0x31): the exact bytes the key signs (RFC 5652 §5.4).
pub fn encode_signed_attributes(
    message_digest: &[u8],
    certificate_der: &[u8],
) -> Result<Vec<u8>, BrokerError> {
    let certificate = Certificate::from_der(certificate_der).map_err(|_| failed())?;
    let tbs = certificate.tbs_certificate();
    let ess = SigningCertificateV2 {
        certs: vec![EssCertIdV2 {
            cert_hash: OctetString::new(sha2::Sha256::digest(certificate_der).to_vec())
                .map_err(|_| failed())?,
            issuer_serial: IssuerSerial {
                issuer: vec![GeneralName::DirectoryName(tbs.issuer().clone())],
                serial_number: tbs.serial_number().clone(),
            },
        }],
    };
    let attributes = vec![
        attribute(
            ID_CONTENT_TYPE,
            Any::encode_from(&ID_DATA).map_err(|_| failed())?,
        )?,
        attribute(
            ID_MESSAGE_DIGEST,
            Any::encode_from(&OctetString::new(message_digest.to_vec()).map_err(|_| failed())?)
                .map_err(|_| failed())?,
        )?,
        attribute(
            ID_SIGNING_CERTIFICATE_V2,
            Any::encode_from(&ess).map_err(|_| failed())?,
        )?,
    ];
    SetOfVec::try_from(attributes)
        .map_err(|_| failed())?
        .to_der()
        .map_err(|_| failed())
}

/// The `/M` value of the signature dictionary: `D:YYYYMMDDHHmmSSZ` at the broker's clock.
pub fn pdf_date(time: std::time::SystemTime) -> Result<String, BrokerError> {
    let seconds = time
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| failed())?
        .as_secs();
    let date = der::DateTime::from_unix_duration(std::time::Duration::from_secs(seconds))
        .map_err(|_| failed())?;
    Ok(format!(
        "D:{:04}{:02}{:02}{:02}{:02}{:02}Z",
        date.year(),
        date.month(),
        date.day(),
        date.hour(),
        date.minutes(),
        date.seconds()
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::signing_broker::pkcs12::{decode, tests::fixture, tests::PASS};
    use crate::signing_broker::secret::Password;

    fn certificate() -> Vec<u8> {
        decode(&fixture("rsa.p12"), &Password::new(PASS.into()))
            .unwrap()
            .certificates
            .into_iter()
            .find(|der| {
                Certificate::from_der(der)
                    .unwrap()
                    .tbs_certificate()
                    .subject()
                    .to_string()
                    .contains("Signer RSA")
            })
            .unwrap()
    }

    #[test]
    fn signed_attributes_are_canonical_der_with_exactly_three_attributes() {
        let digest = [0xabu8; 32];
        let der = encode_signed_attributes(&digest, &certificate()).unwrap();
        assert_eq!(der[0], 0x31);
        let decoded = SetOfVec::<Attribute>::from_der(&der).unwrap();
        assert_eq!(decoded.to_der().unwrap(), der, "canonical DER");
        let oids: Vec<_> = decoded.iter().map(|attribute| attribute.oid).collect();
        assert_eq!(oids.len(), 3);
        assert!(oids.contains(&ID_CONTENT_TYPE));
        assert!(oids.contains(&ID_MESSAGE_DIGEST));
        assert!(oids.contains(&ID_SIGNING_CERTIFICATE_V2));
        assert!(
            !oids.contains(&ID_SIGNING_TIME),
            "PAdES forbids signing-time"
        );
        let message_digest = decoded
            .iter()
            .find(|attribute| attribute.oid == ID_MESSAGE_DIGEST)
            .unwrap();
        let value = message_digest.values.iter().next().unwrap();
        assert_eq!(value.decode_as::<OctetString>().unwrap().as_bytes(), digest);
    }

    #[test]
    fn pdf_dates_are_utc_with_seconds() {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_795_910_400 + 3_723);
        assert_eq!(pdf_date(time).unwrap(), "D:20261129010203Z");
    }
}
