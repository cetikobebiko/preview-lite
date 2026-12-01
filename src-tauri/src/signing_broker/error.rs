//! Typed broker failures (pades-architecture-design.md §14, v1.4.0).
//!
//! Every message is a `&'static str`: a broker error can never carry a password, key byte,
//! file path or any other runtime value, so no error path can leak a secret.

pub const SIGNATURE_PKCS12_INVALID: &str = "SIGNATURE_PKCS12_INVALID";
pub const SIGNATURE_PKCS12_LEGACY_UNSUPPORTED: &str = "SIGNATURE_PKCS12_LEGACY_UNSUPPORTED";
pub const SIGNATURE_PKCS12_PASSWORD_INVALID: &str = "SIGNATURE_PKCS12_PASSWORD_INVALID";
pub const SIGNATURE_KEY_NOT_AVAILABLE: &str = "SIGNATURE_KEY_NOT_AVAILABLE";
pub const SIGNATURE_KEY_CERT_MISMATCH: &str = "SIGNATURE_KEY_CERT_MISMATCH";
pub const SIGNATURE_ALGORITHM_UNSUPPORTED: &str = "SIGNATURE_ALGORITHM_UNSUPPORTED";
pub const SIGNATURE_ALGORITHM_FORBIDDEN: &str = "SIGNATURE_ALGORITHM_FORBIDDEN";
pub const SIGNATURE_CERTIFICATE_NOT_VALID_NOW: &str = "SIGNATURE_CERTIFICATE_NOT_VALID_NOW";
pub const SIGNATURE_CERTIFICATE_KEY_USAGE: &str = "SIGNATURE_CERTIFICATE_KEY_USAGE";
pub const SIGNATURE_SIGNING_IN_PROGRESS: &str = "SIGNATURE_SIGNING_IN_PROGRESS";
pub const SIGNATURE_NONCE_REPLAY: &str = "SIGNATURE_NONCE_REPLAY";
pub const SIGNATURE_JOB_EXPIRED: &str = "SIGNATURE_JOB_EXPIRED";
pub const SIGNATURE_BROKER_REQUEST_INVALID: &str = "SIGNATURE_BROKER_REQUEST_INVALID";
pub const SIGNATURE_BYTE_RANGE_INVALID: &str = "SIGNATURE_BYTE_RANGE_INVALID";
pub const SIGNATURE_SIGNING_FAILED: &str = "SIGNATURE_SIGNING_FAILED";

/// A broker failure: a stable code and a fixed Turkish message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrokerError {
    pub code: &'static str,
    pub message: &'static str,
}

impl BrokerError {
    pub const fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
}

impl From<BrokerError> for crate::document_session::SessionJobOperationError {
    fn from(error: BrokerError) -> Self {
        Self::failed_with_code(error.code, error.message)
    }
}

impl From<BrokerError> for crate::document_session::DocumentSessionError {
    fn from(error: BrokerError) -> Self {
        Self::new(error.code, error.message)
    }
}

pub(crate) const fn invalid(message: &'static str) -> BrokerError {
    BrokerError::new(SIGNATURE_PKCS12_INVALID, message)
}

pub(crate) const fn legacy() -> BrokerError {
    BrokerError::new(
        SIGNATURE_PKCS12_LEGACY_UNSUPPORTED,
        "Bu PKCS#12 dosyası eski şifreleme kullanıyor (3DES/RC2/SHA-1). Dosyayı modern \
         şifrelemeyle (AES-256, SHA-256) yeniden dışa aktarın.",
    )
}

pub(crate) const fn wrong_password() -> BrokerError {
    BrokerError::new(
        SIGNATURE_PKCS12_PASSWORD_INVALID,
        "PKCS#12 parolası yanlış ya da dosya bozuk",
    )
}

pub(crate) const fn request_invalid(message: &'static str) -> BrokerError {
    BrokerError::new(SIGNATURE_BROKER_REQUEST_INVALID, message)
}
