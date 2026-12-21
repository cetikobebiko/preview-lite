//! SSRF-hardened HTTP(S) client for RFC 3161 TSA, RFC 6960 OCSP, and RFC 5280 CRL.
//!
//! Mirrors and strengthens the IP classification and DNS-pinning controls from
//! `crate::ai::endpoint`:
//! - Strict `offline_only` enforcement BEFORE any DNS lookup or socket creation.
//! - Rejects loopback, RFC 1918 private, link-local, CGNAT, unspecified, multicast,
//!   reserved, NAT64, 6to4, Teredo, IPv4-translated, IPv4-compatible, and IPv4-mapped
//!   IPv6 equivalents (`::ffff:...`).
//! - Pins resolved IP addresses into `reqwest::ClientBuilder::resolve_to_addrs` to
//!   prevent DNS rebinding.
//! - Disables HTTP redirects (`reqwest::redirect::Policy::none()`) and explicitly
//!   errors on any 3xx redirect status.
//! - Disables system proxy bypass (`no_proxy()`) so requests cannot escape IP pinning.
//! - Enforces hard connect/total timeouts and streaming response byte caps (100 KiB
//!   for TSA and OCSP, 4 MiB for CRL).
//! - Production builds NEVER allow loopback; `#[cfg(test)]` provides an explicit
//!   loopback opt-in strictly for local mock Tokio HTTP servers.

use super::settings::{
    parse_and_validate_url, ParsedEndpointUrl, SettingsValidationError, SignatureLtvSettings,
};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use tokio::time::{timeout, timeout_at, Duration, Instant};

pub const MAX_TSA_RESPONSE_BYTES: usize = 100 * 1024;
pub const MAX_OCSP_RESPONSE_BYTES: usize = 100 * 1024;
pub const MAX_CRL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

pub const DNS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_TOTAL_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_HTTP2_HEADER_LIST_BYTES: u32 = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpClass {
    PublicRoutable,
    Loopback,
    Private,
    LinkLocal,
    Cgnat,
    Unspecified,
    Multicast,
    Reserved,
}

/// Classifies an IPv4 or IPv6 address (normalizing `::ffff:a.b.c.d` IPv4-mapped IPv6
/// addresses through the IPv4 rules) to enforce SSRF isolation.
pub fn classify_ip(ip: &IpAddr) -> IpClass {
    match ip {
        IpAddr::V4(ipv4) => {
            let octets = ipv4.octets();
            if octets[0] == 127 {
                return IpClass::Loopback;
            }
            if octets[0] == 0 {
                return IpClass::Unspecified;
            }
            // RFC 1918 private networks
            if octets[0] == 10
                || (octets[0] == 172 && (16..=31).contains(&octets[1]))
                || (octets[0] == 192 && octets[1] == 168)
            {
                return IpClass::Private;
            }
            // Link-local 169.254.0.0/16
            if octets[0] == 169 && octets[1] == 254 {
                return IpClass::LinkLocal;
            }
            // CGNAT 100.64.0.0/10
            if octets[0] == 100 && (64..=127).contains(&octets[1]) {
                return IpClass::Cgnat;
            }
            // IETF protocol assignments 192.0.0.0/24
            if octets[0] == 192 && octets[1] == 0 && octets[2] == 0 {
                return IpClass::Reserved;
            }
            // Documentation ranges 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24
            if (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
                || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
                || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
            {
                return IpClass::Reserved;
            }
            // 6to4 relay anycast 192.88.99.0/24
            if octets[0] == 192 && octets[1] == 88 && octets[2] == 99 {
                return IpClass::Reserved;
            }
            // Benchmarking 198.18.0.0/15
            if octets[0] == 198 && (18..=19).contains(&octets[1]) {
                return IpClass::Reserved;
            }
            // Multicast 224.0.0.0/4
            if (224..=239).contains(&octets[0]) {
                return IpClass::Multicast;
            }
            // Reserved / broadcast 240.0.0.0/4
            if octets[0] >= 240 {
                return IpClass::Reserved;
            }
            IpClass::PublicRoutable
        }
        IpAddr::V6(ipv6) => {
            if let Some(ipv4) = ipv6.to_ipv4_mapped() {
                return classify_ip(&IpAddr::V4(ipv4));
            }
            if ipv6.is_loopback() {
                return IpClass::Loopback;
            }
            if ipv6.is_unspecified() {
                return IpClass::Unspecified;
            }
            let segments = ipv6.segments();
            // IPv4-compatible ::/96
            if segments[0] == 0
                && segments[1] == 0
                && segments[2] == 0
                && segments[3] == 0
                && segments[4] == 0
                && segments[5] == 0
            {
                return IpClass::Reserved;
            }
            // IPv4-translated ::ffff:0:0:0/96 (RFC 2765)
            if segments[0] == 0
                && segments[1] == 0
                && segments[2] == 0
                && segments[3] == 0
                && segments[4] == 0xffff
                && segments[5] == 0
            {
                return IpClass::Reserved;
            }
            // NAT64 well-known 64:ff9b::/96 and local-use 64:ff9b:1::/48
            if segments[0] == 0x0064
                && segments[1] == 0xff9b
                && ((segments[2] == 0
                    && segments[3] == 0
                    && segments[4] == 0
                    && segments[5] == 0)
                    || segments[2] == 0x0001)
            {
                return IpClass::Reserved;
            }
            // Discard-only 100::/64
            if segments[0] == 0x0100 && segments[1] == 0 && segments[2] == 0 && segments[3] == 0 {
                return IpClass::Reserved;
            }
            // Teredo 2001::/32
            if segments[0] == 0x2001 && segments[1] == 0 {
                return IpClass::Reserved;
            }
            // Benchmarking 2001:2::/48
            if segments[0] == 0x2001 && segments[1] == 0x0002 && segments[2] == 0 {
                return IpClass::Reserved;
            }
            // ORCHIDv2 2001:20::/28
            if segments[0] == 0x2001 && (segments[1] & 0xfff0) == 0x0020 {
                return IpClass::Reserved;
            }
            // Documentation 2001:db8::/32
            if segments[0] == 0x2001 && segments[1] == 0x0db8 {
                return IpClass::Reserved;
            }
            // 6to4 2002::/16
            if segments[0] == 0x2002 {
                return IpClass::Reserved;
            }
            // Unique Local Addresses fc00::/7
            if (segments[0] & 0xfe00) == 0xfc00 {
                return IpClass::Private;
            }
            // Link-local fe80::/10
            if (segments[0] & 0xffc0) == 0xfe80 {
                return IpClass::LinkLocal;
            }
            // Deprecated site-local fec0::/10
            if (segments[0] & 0xffc0) == 0xfec0 {
                return IpClass::Reserved;
            }
            // Multicast ff00::/8
            if (segments[0] & 0xff00) == 0xff00 {
                return IpClass::Multicast;
            }
            IpClass::PublicRoutable
        }
    }
}

#[derive(Debug, Clone)]
pub struct NetworkPolicy {
    pub offline_only: bool,
    pub allow_revocation_network: bool,
    pub allow_http_for_ocsp_crl: bool,
    pub connect_timeout: Duration,
    pub total_timeout: Duration,
    #[cfg(any(test, feature = "signing-test-support"))]
    pub allow_loopback_for_test: bool,
}

impl Default for NetworkPolicy {
    fn default() -> Self {
        Self::offline()
    }
}

impl NetworkPolicy {
    /// Fail-closed offline policy (refuses all network traffic).
    pub fn offline() -> Self {
        Self {
            offline_only: true,
            allow_revocation_network: false,
            allow_http_for_ocsp_crl: true,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            total_timeout: DEFAULT_TOTAL_TIMEOUT,
            #[cfg(any(test, feature = "signing-test-support"))]
            allow_loopback_for_test: false,
        }
    }

    pub fn from_settings(settings: &SignatureLtvSettings) -> Self {
        let total_secs = settings
            .active_default_tsa()
            .map(|ep| ep.timeout_secs.clamp(1, 30))
            .unwrap_or(DEFAULT_TOTAL_TIMEOUT.as_secs());
        let connect_secs = total_secs.min(DEFAULT_CONNECT_TIMEOUT.as_secs());
        Self {
            offline_only: settings.offline_only,
            allow_revocation_network: settings.allow_revocation_network,
            allow_http_for_ocsp_crl: settings.allow_http_for_ocsp_crl,
            connect_timeout: Duration::from_secs(connect_secs),
            total_timeout: Duration::from_secs(total_secs),
            #[cfg(any(test, feature = "signing-test-support"))]
            allow_loopback_for_test: false,
        }
    }

    #[cfg(any(test, feature = "signing-test-support"))]
    pub fn for_loopback_test(total_timeout: Duration) -> Self {
        Self {
            offline_only: false,
            allow_revocation_network: true,
            allow_http_for_ocsp_crl: true,
            connect_timeout: total_timeout.min(Duration::from_secs(2)),
            total_timeout,
            allow_loopback_for_test: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LtvNetworkError {
    #[error("network access refused: signature LTV is in offline-only mode")]
    OfflineMode,
    #[error("network access refused: online revocation checking is disabled")]
    RevocationNetworkDisabled,
    #[error("invalid endpoint URL: {0}")]
    InvalidUrl(String),
    #[error("network policy violation: {0}")]
    PolicyViolation(String),
    #[error("DNS resolution failed: {0}")]
    DnsResolutionFailed(String),
    #[error("DNS resolution timed out")]
    DnsTimeout,
    #[error("HTTP redirect (status {status}) is forbidden by signature network policy")]
    RedirectRejected { status: u16 },
    #[error("unexpected HTTP status {status}")]
    HttpStatus { status: u16 },
    #[error("response body exceeds maximum allowed size of {max_bytes} bytes")]
    ResponseTooLarge { max_bytes: usize },
    #[error("network request timed out")]
    Timeout,
    #[error("HTTP transport error: {0}")]
    Transport(String),
}

impl From<SettingsValidationError> for LtvNetworkError {
    fn from(err: SettingsValidationError) -> Self {
        match err {
            SettingsValidationError::SchemeNotAllowed { .. }
            | SettingsValidationError::CredentialsNotAllowed
            | SettingsValidationError::ControlCharsNotAllowed => {
                LtvNetworkError::PolicyViolation(err.to_string())
            }
            other => LtvNetworkError::InvalidUrl(other.to_string()),
        }
    }
}

/// Ensures every resolved IP address satisfies the SSRF policy.
/// In production builds, ONLY `IpClass::PublicRoutable` is accepted.
pub fn validate_resolved_addresses(
    addrs: &[SocketAddr],
    policy: &NetworkPolicy,
) -> Result<(), LtvNetworkError> {
    if addrs.is_empty() {
        return Err(LtvNetworkError::DnsResolutionFailed(
            "no IP addresses resolved".into(),
        ));
    }
    for addr in addrs {
        let class = classify_ip(&addr.ip());
        let allowed = match class {
            IpClass::PublicRoutable => true,
            #[cfg(any(test, feature = "signing-test-support"))]
            IpClass::Loopback if policy.allow_loopback_for_test => true,
            _ => false,
        };
        if !allowed {
            let _ = policy;
            return Err(LtvNetworkError::PolicyViolation(format!(
                "resolved address belongs to forbidden IP class ({class:?})"
            )));
        }
    }
    Ok(())
}

async fn resolve_and_pin_client(
    parsed: &ParsedEndpointUrl,
    policy: &NetworkPolicy,
) -> Result<reqwest::Client, LtvNetworkError> {
    let target = parsed.socket_target();
    let addrs: Vec<SocketAddr> = match timeout(DNS_LOOKUP_TIMEOUT, tokio::net::lookup_host(&target))
        .await
    {
        Ok(Ok(iter)) => iter.collect(),
        Ok(Err(_)) => {
            return Err(LtvNetworkError::DnsResolutionFailed(
                "host lookup failed".into(),
            ));
        }
        Err(_) => return Err(LtvNetworkError::DnsTimeout),
    };

    validate_resolved_addresses(&addrs, policy)?;

    reqwest::Client::builder()
        .resolve_to_addrs(&parsed.host, &addrs)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .http2_max_header_list_size(MAX_HTTP2_HEADER_LIST_BYTES)
        .connect_timeout(policy.connect_timeout)
        .timeout(policy.total_timeout)
        .build()
        .map_err(|_| LtvNetworkError::Transport("failed to construct HTTP client".into()))
}

async fn read_bounded_response(
    mut response: reqwest::Response,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, LtvNetworkError> {
    let status = response.status();
    if status.is_redirection() {
        return Err(LtvNetworkError::RedirectRejected {
            status: status.as_u16(),
        });
    }
    if !status.is_success() {
        return Err(LtvNetworkError::HttpStatus {
            status: status.as_u16(),
        });
    }
    if let Some(declared) = response.content_length() {
        if declared > max_bytes as u64 {
            return Err(LtvNetworkError::ResponseTooLarge { max_bytes });
        }
    }

    let read_fut = async {
        let mut buf = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| LtvNetworkError::Transport("failed to read response body".into()))?
        {
            if buf.len().saturating_add(chunk.len()) > max_bytes {
                return Err(LtvNetworkError::ResponseTooLarge { max_bytes });
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    };

    match timeout_at(deadline, read_fut).await {
        Ok(result) => result,
        Err(_) => Err(LtvNetworkError::Timeout),
    }
}

fn send_error_to_ltv(err: reqwest::Error) -> LtvNetworkError {
    if err.is_timeout() {
        LtvNetworkError::Timeout
    } else if err.is_redirect() {
        LtvNetworkError::RedirectRejected { status: 300 }
    } else {
        LtvNetworkError::Transport("HTTP request failed".into())
    }
}

/// Sends a DER-encoded RFC 3161 `TimeStampReq` via HTTP POST and returns the bounded
/// `TimeStampResp` DER bytes (capped at `MAX_TSA_RESPONSE_BYTES` = 100 KiB).
pub async fn fetch_timestamp_token(
    tsa_url: &str,
    tsq_der: &[u8],
    policy: &NetworkPolicy,
) -> Result<Vec<u8>, LtvNetworkError> {
    if policy.offline_only {
        return Err(LtvNetworkError::OfflineMode);
    }
    #[cfg(any(test, feature = "signing-test-support"))]
    let allow_http = policy.allow_loopback_for_test;
    #[cfg(not(any(test, feature = "signing-test-support")))]
    let allow_http = false;

    let parsed = parse_and_validate_url(tsa_url, allow_http)?;
    let client = resolve_and_pin_client(&parsed, policy).await?;
    let deadline = Instant::now() + policy.total_timeout;

    let send_fut = client
        .post(&parsed.canonical_url)
        .header(reqwest::header::CONTENT_TYPE, "application/timestamp-query")
        .header(reqwest::header::ACCEPT, "application/timestamp-reply")
        .body(tsq_der.to_vec())
        .send();

    let response = match timeout_at(deadline, send_fut).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) => return Err(send_error_to_ltv(err)),
        Err(_) => return Err(LtvNetworkError::Timeout),
    };

    read_bounded_response(response, MAX_TSA_RESPONSE_BYTES, deadline).await
}

/// Sends a DER-encoded RFC 6960 `OCSPRequest` via HTTP POST and returns the bounded
/// `OCSPResponse` DER bytes (capped at `MAX_OCSP_RESPONSE_BYTES` = 100 KiB).
pub async fn fetch_ocsp_response(
    ocsp_url: &str,
    ocsp_req_der: &[u8],
    policy: &NetworkPolicy,
) -> Result<Vec<u8>, LtvNetworkError> {
    if policy.offline_only {
        return Err(LtvNetworkError::OfflineMode);
    }
    if !policy.allow_revocation_network {
        return Err(LtvNetworkError::RevocationNetworkDisabled);
    }
    let parsed = parse_and_validate_url(ocsp_url, policy.allow_http_for_ocsp_crl)?;
    let client = resolve_and_pin_client(&parsed, policy).await?;
    let deadline = Instant::now() + policy.total_timeout;

    let send_fut = client
        .post(&parsed.canonical_url)
        .header(reqwest::header::CONTENT_TYPE, "application/ocsp-request")
        .header(reqwest::header::ACCEPT, "application/ocsp-response")
        .body(ocsp_req_der.to_vec())
        .send();

    let response = match timeout_at(deadline, send_fut).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) => return Err(send_error_to_ltv(err)),
        Err(_) => return Err(LtvNetworkError::Timeout),
    };

    read_bounded_response(response, MAX_OCSP_RESPONSE_BYTES, deadline).await
}

/// Fetches a DER-encoded RFC 5280 CRL via HTTP GET (capped at `MAX_CRL_RESPONSE_BYTES` = 4 MiB).
pub async fn fetch_crl(crl_url: &str, policy: &NetworkPolicy) -> Result<Vec<u8>, LtvNetworkError> {
    if policy.offline_only {
        return Err(LtvNetworkError::OfflineMode);
    }
    if !policy.allow_revocation_network {
        return Err(LtvNetworkError::RevocationNetworkDisabled);
    }
    let parsed = parse_and_validate_url(crl_url, policy.allow_http_for_ocsp_crl)?;
    let client = resolve_and_pin_client(&parsed, policy).await?;
    let deadline = Instant::now() + policy.total_timeout;

    let send_fut = client
        .get(&parsed.canonical_url)
        .header(reqwest::header::ACCEPT, "application/pkix-crl")
        .send();

    let response = match timeout_at(deadline, send_fut).await {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) => return Err(send_error_to_ltv(err)),
        Err(_) => return Err(LtvNetworkError::Timeout),
    };

    read_bounded_response(response, MAX_CRL_RESPONSE_BYTES, deadline).await
}

/// Result of an online revocation lookup (AIA OCSP first, then CDP CRL).
/// Network failures, SSRF rejections, timeouts, and expired/malformed responses
/// NEVER produce `RevocationStatus::Good`.
#[derive(Debug, Clone)]
pub struct OnlineRevocationOutcome {
    pub status: super::ocsp::RevocationStatus,
    pub ocsp_der: Option<Vec<u8>>,
    pub crl_der: Option<Vec<u8>>,
}

const MAX_REVOCATION_URLS_PER_CERT: usize = 4;

/// Queries online revocation status for `subject_cert` (issued by `issuer_cert`) using
/// AIA OCSP responders first and falling back to CDP CRL endpoints.
///
/// Strictly enforces `policy.offline_only` and `policy.allow_revocation_network` before
/// any network activity.
pub async fn query_revocation_online(
    subject_cert: &x509_cert::Certificate,
    issuer_cert: &x509_cert::Certificate,
    validation_time_unix: i64,
    policy: &NetworkPolicy,
) -> OnlineRevocationOutcome {
    use super::crl::{extract_crl_urls_from_cert, verify_crl_for_cert};
    use super::ocsp::{
        build_ocsp_request, extract_ocsp_urls_from_cert, verify_ocsp_response, CertIdHashAlgorithm,
        RevocationSource, RevocationStatus,
    };

    if policy.offline_only || !policy.allow_revocation_network {
        return OnlineRevocationOutcome {
            status: RevocationStatus::NotChecked,
            ocsp_der: None,
            crl_der: None,
        };
    }

    let ocsp_urls = extract_ocsp_urls_from_cert(subject_cert);
    let crl_urls = extract_crl_urls_from_cert(subject_cert);
    if ocsp_urls.is_empty() && crl_urls.is_empty() {
        return OnlineRevocationOutcome {
            status: RevocationStatus::Indeterminate {
                reason: "Certificate contains no AIA OCSP or CDP CRL endpoints".into(),
            },
            ocsp_der: None,
            crl_der: None,
        };
    }

    let mut last_reason = String::new();

    for url in ocsp_urls.iter().take(MAX_REVOCATION_URLS_PER_CERT) {
        for hash_alg in [CertIdHashAlgorithm::Sha256, CertIdHashAlgorithm::Sha1] {
            let req_der = match build_ocsp_request(subject_cert, issuer_cert, hash_alg) {
                Ok(der) => der,
                Err(err) => {
                    last_reason = format!("OCSP request build failed: {err}");
                    continue;
                }
            };
            match fetch_ocsp_response(url, &req_der, policy).await {
                Ok(resp_der) => {
                    match verify_ocsp_response(
                        &resp_der,
                        subject_cert,
                        issuer_cert,
                        validation_time_unix,
                        Some(24 * 60 * 60),
                        RevocationSource::OcspOnline,
                    ) {
                        Ok(status @ RevocationStatus::Good { .. })
                        | Ok(status @ RevocationStatus::Revoked { .. }) => {
                            return OnlineRevocationOutcome {
                                status,
                                ocsp_der: Some(resp_der),
                                crl_der: None,
                            };
                        }
                        Ok(RevocationStatus::Unknown { reason })
                        | Ok(RevocationStatus::Indeterminate { reason }) => {
                            last_reason = reason;
                        }
                        Ok(RevocationStatus::NotChecked) => {}
                        Err(err) => {
                            last_reason = format!("OCSP verification failed: {err}");
                        }
                    }
                }
                Err(err) => {
                    last_reason = format!("OCSP network request failed: {err}");
                    break;
                }
            }
        }
    }

    for url in crl_urls.iter().take(MAX_REVOCATION_URLS_PER_CERT) {
        match fetch_crl(url, policy).await {
            Ok(crl_der) => {
                match verify_crl_for_cert(
                    &crl_der,
                    subject_cert,
                    issuer_cert,
                    validation_time_unix,
                    RevocationSource::CrlOnline,
                ) {
                    Ok(status @ RevocationStatus::Good { .. })
                    | Ok(status @ RevocationStatus::Revoked { .. }) => {
                        return OnlineRevocationOutcome {
                            status,
                            ocsp_der: None,
                            crl_der: Some(crl_der),
                        };
                    }
                    Ok(RevocationStatus::Unknown { reason })
                    | Ok(RevocationStatus::Indeterminate { reason }) => {
                        last_reason = reason;
                    }
                    Ok(RevocationStatus::NotChecked) => {}
                    Err(err) => {
                        last_reason = format!("CRL verification failed: {err}");
                    }
                }
            }
            Err(err) => {
                last_reason = format!("CRL network request failed: {err}");
            }
        }
    }

    OnlineRevocationOutcome {
        status: RevocationStatus::Indeterminate {
            reason: if last_reason.is_empty() {
                "Online revocation check did not return a decisive status".into()
            } else {
                last_reason
            },
        },
        ocsp_der: None,
        crl_der: None,
    }
}

/// Blocking helper for synchronous callers (e.g. ephemeral job worker verification).
pub fn query_revocation_online_blocking(
    subject_cert: &x509_cert::Certificate,
    issuer_cert: &x509_cert::Certificate,
    validation_time_unix: i64,
    policy: &NetworkPolicy,
) -> OnlineRevocationOutcome {
    if policy.offline_only || !policy.allow_revocation_network {
        return OnlineRevocationOutcome {
            status: super::ocsp::RevocationStatus::NotChecked,
            ocsp_der: None,
            crl_der: None,
        };
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return tokio::task::block_in_place(|| {
            handle.block_on(query_revocation_online(
                subject_cert,
                issuer_cert,
                validation_time_unix,
                policy,
            ))
        });
    }
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(query_revocation_online(
            subject_cert,
            issuer_cert,
            validation_time_unix,
            policy,
        )),
        Err(_) => OnlineRevocationOutcome {
            status: super::ocsp::RevocationStatus::Indeterminate {
                reason: "Failed to initialize async runtime for online revocation check".into(),
            },
            ocsp_der: None,
            crl_der: None,
        },
    }
}

/// Blocking helper to fetch an RFC 3161 timestamp response over HTTP(S).
pub fn fetch_timestamp_token_blocking(
    tsa_url: &str,
    tsq_der: &[u8],
    policy: &NetworkPolicy,
) -> Result<Vec<u8>, LtvNetworkError> {
    if policy.offline_only {
        return Err(LtvNetworkError::OfflineMode);
    }
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return tokio::task::block_in_place(|| {
            handle.block_on(fetch_timestamp_token(tsa_url, tsq_der, policy))
        });
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| LtvNetworkError::Transport("failed to initialize async runtime".into()))?;
    rt.block_on(fetch_timestamp_token(tsa_url, tsq_der, policy))
}
