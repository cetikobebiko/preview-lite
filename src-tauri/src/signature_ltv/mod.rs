//! PAdES Long-Term Validation (LTV), RFC 3161 TSA, RFC 6960 OCSP, RFC 5280 CRL,
//! SSRF-hardened network transport, PDF `/DSS` + `/VRI`, and `/DocTimeStamp` core
//! (Prompt 11 Item G5; `docs/engineering/pades-architecture-design.md` §2.6, §9, §13).
//!
//! Architectural boundaries:
//! - Fail-closed offline by default (`SignatureLtvSettings::offline_only == true`,
//!   `allow_revocation_network == false`).
//! - TSA URLs come ONLY from validated user configuration, never from the PDF.
//! - OCSP/CRL URLs extracted from certificates (AIA/CDP) are untrusted inputs and
//!   always pass through strict URL validation, IP classification, DNS pinning,
//!   no-redirect policy, strict timeouts, and hard response byte caps.
//! - Offline / network failure / expired / malformed evidence NEVER yields `Good`.
//! - PDF `/DSS` and `/DocTimeStamp` writes are strictly append-only incremental
//!   updates preserving every prior byte verbatim.
//! - Production code contains zero embedded root CA bundles and zero private-key APIs.
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

pub mod crl;
pub mod crypto;
pub mod doc_timestamp;
pub mod dss;
pub mod network;
pub mod ocsp;
pub mod settings;
pub mod tsp;

#[cfg(test)]
mod tests;

pub use crl::{extract_crl_urls_from_cert, verify_crl_for_cert, CrlError};
pub use crypto::{CryptoVerifyError, DerShapeError, LtvDigestAlgorithm};
pub use doc_timestamp::{
    finalize_doc_timestamp, prepare_doc_timestamp, verify_doc_timestamps_offline,
    verify_single_doc_timestamp_offline, DocTimestampError, PreparedDocTimestamp,
    VerifiedDocTimestamp, DEFAULT_DOC_TIMESTAMP_PLACEHOLDER_BYTES, DOC_TIMESTAMP_SUB_FILTER,
    MAX_DOC_TIMESTAMP_PLACEHOLDER_BYTES, MIN_DOC_TIMESTAMP_PLACEHOLDER_BYTES,
};
pub use dss::{
    append_dss_incremental, read_dss_from_bytes, read_dss_from_document,
    vri_key_for_signature_contents, DssError, DssStore, DssSummary, VriEntry,
};
pub use network::{
    classify_ip, fetch_crl, fetch_ocsp_response, fetch_timestamp_token,
    fetch_timestamp_token_blocking, query_revocation_online, query_revocation_online_blocking,
    validate_resolved_addresses, IpClass, LtvNetworkError, NetworkPolicy, OnlineRevocationOutcome,
    MAX_CRL_RESPONSE_BYTES, MAX_OCSP_RESPONSE_BYTES, MAX_TSA_RESPONSE_BYTES,
};
pub use ocsp::{
    build_ocsp_request, extract_ocsp_urls_from_cert, verify_ocsp_response, CertIdHashAlgorithm,
    CrlReason, OcspError, RevocationSource, RevocationStatus,
};
pub use settings::{
    parse_and_validate_url, validate_ocsp_crl_url, validate_tsa_endpoint, ParsedEndpointUrl,
    SettingsValidationError, SignatureLtvSettings, TsaEndpointConfig,
};
pub use tsp::{
    attach_signature_timestamp_to_cms, build_timestamp_request,
    build_timestamp_request_from_digest, extract_signature_timestamps_from_cms,
    extract_signer_signature_value, generate_nonce, parse_timestamp_response,
    verify_timestamp_token, verify_timestamp_token_against_digest, BuiltTimestampRequest, TspError,
    VerifiedTimestampSummary, VerifiedTimestampToken,
};
