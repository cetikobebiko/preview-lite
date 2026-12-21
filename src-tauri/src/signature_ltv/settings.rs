//! LTV & TSA user configuration and strict manual URL validation.
//!
//! Security invariants:
//! - Default settings are fail-closed offline (`offline_only = true`,
//!   `allow_revocation_network = false`).
//! - TSA endpoint URLs come strictly from user configuration and require `https://`
//!   (never extracted from PDF documents).
//! - OCSP/CRL URLs allow `http://` or `https://` depending on `allow_http_for_ocsp_crl`
//!   (RFC 6960 / RFC 5280 AIA/CDP URIs are commonly HTTP).
//! - URLs reject control characters, whitespace, embedded credentials (`user:pass@`),
//!   backslashes, fragments, excessive lengths, and invalid hosts/ports.

use core::net::Ipv6Addr;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const MAX_URL_LENGTH: usize = 2048;
pub const MIN_TIMEOUT_SECS: u64 = 1;
pub const MAX_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_TIMEOUT_SECS: u64 = 10;
pub const MAX_TSA_ENDPOINTS: usize = 32;
pub const MAX_ID_CHARS: usize = 64;
pub const MAX_LABEL_CHARS: usize = 128;
pub const MAX_HOST_LENGTH: usize = 253;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TsaEndpointConfig {
    pub id: String,
    pub label: String,
    pub url: String,
    pub timeout_secs: u64,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureLtvSettings {
    pub tsa_endpoints: Vec<TsaEndpointConfig>,
    pub default_tsa_id: Option<String>,
    /// Fail-closed offline by default: refuses all TSA/OCSP/CRL network traffic
    /// unless explicitly disabled by user configuration.
    pub offline_only: bool,
    /// Must be explicitly enabled by user to fetch OCSP/CRL revocation status online.
    pub allow_revocation_network: bool,
    /// RFC 6960 / RFC 5280 AIA/CDP endpoints are frequently plain HTTP; TSA still requires HTTPS.
    pub allow_http_for_ocsp_crl: bool,
}

impl Default for SignatureLtvSettings {
    fn default() -> Self {
        Self {
            tsa_endpoints: Vec::new(),
            default_tsa_id: None,
            offline_only: true,
            allow_revocation_network: false,
            allow_http_for_ocsp_crl: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SettingsValidationError {
    #[error("URL length exceeds maximum of {max} bytes")]
    UrlTooLong { max: usize },
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
    #[error("URL scheme '{scheme}' is not allowed (allowed: {allowed})")]
    SchemeNotAllowed { scheme: String, allowed: String },
    #[error("embedded credentials (userinfo) are not allowed in endpoint URLs")]
    CredentialsNotAllowed,
    #[error("control characters or whitespace are not allowed in configuration values")]
    ControlCharsNotAllowed,
    #[error("timeout {value}s is out of allowed range ({min}..={max}s)")]
    TimeoutOutOfRange { value: u64, min: u64, max: u64 },
    #[error("required field '{field}' cannot be empty")]
    EmptyField { field: String },
    #[error("field '{field}' exceeds maximum of {max} characters")]
    FieldTooLong { field: String, max: usize },
    #[error("duplicate TSA endpoint id '{0}'")]
    DuplicateEndpointId(String),
    #[error("too many TSA endpoints (max {max})")]
    TooManyEndpoints { max: usize },
    #[error("default_tsa_id '{0}' does not match any configured TSA endpoint")]
    UnknownDefaultTsaId(String),
}

/// Canonicalized, manually validated HTTP(S) URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEndpointUrl {
    pub scheme: String,
    /// Canonical lowercase host (IPv6 without brackets, trailing dot stripped).
    pub host: String,
    /// Bracketed for IPv6 literals, otherwise equal to `host`.
    pub authority_host: String,
    pub port: u16,
    pub path_and_query: String,
    pub canonical_url: String,
    pub is_ipv6_literal: bool,
}

impl ParsedEndpointUrl {
    pub fn socket_target(&self) -> String {
        if self.is_ipv6_literal {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// Strictly parses and validates a URL without relying on external URL crates.
///
/// Rejects:
/// - empty or > `MAX_URL_LENGTH` bytes
/// - ASCII control chars, whitespace, backslashes, and `#` fragments
/// - non-HTTP(S) schemes (`file://`, `ftp://`, `data:`, etc.), and `http://` when `!allow_http`
/// - embedded credentials (`user:pass@` or `%40` in authority)
/// - malformed hostnames, malformed IPv6 literals, port 0, or non-numeric ports
pub fn parse_and_validate_url(
    raw: &str,
    allow_http: bool,
) -> Result<ParsedEndpointUrl, SettingsValidationError> {
    if raw.is_empty() {
        return Err(SettingsValidationError::InvalidUrl("URL is empty".into()));
    }
    if raw.len() > MAX_URL_LENGTH {
        return Err(SettingsValidationError::UrlTooLong {
            max: MAX_URL_LENGTH,
        });
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(SettingsValidationError::ControlCharsNotAllowed);
    }
    if !raw.is_ascii() {
        return Err(SettingsValidationError::InvalidUrl(
            "URL must contain only ASCII characters".into(),
        ));
    }
    if raw.contains('#') {
        return Err(SettingsValidationError::InvalidUrl(
            "URL fragments are not allowed".into(),
        ));
    }
    if raw.contains('\\') {
        return Err(SettingsValidationError::InvalidUrl(
            "backslashes are not allowed in URLs".into(),
        ));
    }

    let Some((raw_scheme, rest)) = raw.split_once("://") else {
        if let Some((prefix, _)) = raw.split_once(':') {
            let lower = prefix.to_ascii_lowercase();
            if !lower.is_empty()
                && lower
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            {
                return Err(SettingsValidationError::SchemeNotAllowed {
                    scheme: lower,
                    allowed: allowed_scheme_label(allow_http).into(),
                });
            }
        }
        return Err(SettingsValidationError::InvalidUrl(
            "URL must contain '://'".into(),
        ));
    };

    let scheme = raw_scheme.to_ascii_lowercase();
    match (scheme.as_str(), allow_http) {
        ("https", _) => {}
        ("http", true) => {}
        _ => {
            return Err(SettingsValidationError::SchemeNotAllowed {
                scheme,
                allowed: allowed_scheme_label(allow_http).into(),
            });
        }
    }

    let (authority, raw_tail) = match rest.find(['/', '?']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };

    if authority.is_empty() {
        return Err(SettingsValidationError::InvalidUrl(
            "URL authority is empty".into(),
        ));
    }
    if authority.contains('@') || authority.to_ascii_lowercase().contains("%40") {
        return Err(SettingsValidationError::CredentialsNotAllowed);
    }

    let (host, authority_host, explicit_port, is_ipv6_literal) = parse_authority(authority)?;
    let default_port: u16 = if scheme == "https" { 443 } else { 80 };
    let port = explicit_port.unwrap_or(default_port);

    let path_and_query = if raw_tail.is_empty() {
        "/".to_string()
    } else if raw_tail.starts_with('?') {
        format!("/{raw_tail}")
    } else {
        raw_tail.to_string()
    };

    let include_port = port != default_port;
    let canonical_url = if include_port {
        format!("{scheme}://{authority_host}:{port}{path_and_query}")
    } else {
        format!("{scheme}://{authority_host}{path_and_query}")
    };

    Ok(ParsedEndpointUrl {
        scheme,
        host,
        authority_host,
        port,
        path_and_query,
        canonical_url,
        is_ipv6_literal,
    })
}

fn allowed_scheme_label(allow_http: bool) -> &'static str {
    if allow_http {
        "http, https"
    } else {
        "https"
    }
}

fn parse_authority(
    authority: &str,
) -> Result<(String, String, Option<u16>, bool), SettingsValidationError> {
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6_raw, tail)) = after_open.split_once(']') else {
            return Err(SettingsValidationError::InvalidUrl(
                "unterminated IPv6 host literal".into(),
            ));
        };
        let parsed: Ipv6Addr = ipv6_raw
            .parse()
            .map_err(|_| SettingsValidationError::InvalidUrl("invalid IPv6 host literal".into()))?;
        let port = if tail.is_empty() {
            None
        } else if let Some(port_str) = tail.strip_prefix(':') {
            Some(parse_port(port_str)?)
        } else {
            return Err(SettingsValidationError::InvalidUrl(
                "unexpected characters after IPv6 literal".into(),
            ));
        };
        let host = parsed.to_string();
        let authority_host = format!("[{host}]");
        return Ok((host, authority_host, port, true));
    }

    if authority.contains('[') || authority.contains(']') {
        return Err(SettingsValidationError::InvalidUrl(
            "unexpected bracket in host".into(),
        ));
    }

    let (raw_host, port) = match authority.split_once(':') {
        Some((h, p)) => {
            if p.contains(':') {
                return Err(SettingsValidationError::InvalidUrl(
                    "multiple colons in authority".into(),
                ));
            }
            (h, Some(parse_port(p)?))
        }
        None => (authority, None),
    };

    let host = canonicalize_and_validate_host(raw_host)?;
    Ok((host.clone(), host, port, false))
}

fn parse_port(port_str: &str) -> Result<u16, SettingsValidationError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(SettingsValidationError::InvalidUrl(
            "invalid port number".into(),
        ));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| SettingsValidationError::InvalidUrl("port out of range".into()))?;
    if port == 0 {
        return Err(SettingsValidationError::InvalidUrl(
            "port 0 is not allowed".into(),
        ));
    }
    Ok(port)
}

fn canonicalize_and_validate_host(raw_host: &str) -> Result<String, SettingsValidationError> {
    if raw_host.is_empty() {
        return Err(SettingsValidationError::InvalidUrl("host is empty".into()));
    }
    let mut host = raw_host.to_ascii_lowercase();
    if host.ends_with('.') {
        host.pop();
    }
    if host.is_empty() || host.len() > MAX_HOST_LENGTH {
        return Err(SettingsValidationError::InvalidUrl(
            "host length is invalid".into(),
        ));
    }
    if host.starts_with('.') || host.contains("..") {
        return Err(SettingsValidationError::InvalidUrl(
            "host contains empty label".into(),
        ));
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(SettingsValidationError::InvalidUrl(
                "invalid DNS label length".into(),
            ));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(SettingsValidationError::InvalidUrl(
                "DNS label cannot start or end with '-'".into(),
            ));
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(SettingsValidationError::InvalidUrl(
                "host contains forbidden characters".into(),
            ));
        }
    }
    Ok(host)
}

/// Validates a user-configured RFC 3161 TSA endpoint. Enforces `https://` and bounded timeout.
pub fn validate_tsa_endpoint(
    cfg: &TsaEndpointConfig,
) -> Result<ParsedEndpointUrl, SettingsValidationError> {
    validate_non_empty_text("id", &cfg.id, MAX_ID_CHARS)?;
    validate_non_empty_text("label", &cfg.label, MAX_LABEL_CHARS)?;
    if !(MIN_TIMEOUT_SECS..=MAX_TIMEOUT_SECS).contains(&cfg.timeout_secs) {
        return Err(SettingsValidationError::TimeoutOutOfRange {
            value: cfg.timeout_secs,
            min: MIN_TIMEOUT_SECS,
            max: MAX_TIMEOUT_SECS,
        });
    }
    parse_and_validate_url(&cfg.url, false)
}

/// Validates an OCSP or CRL URL extracted from a certificate extension.
pub fn validate_ocsp_crl_url(
    raw: &str,
    allow_http: bool,
) -> Result<ParsedEndpointUrl, SettingsValidationError> {
    parse_and_validate_url(raw, allow_http)
}

fn validate_non_empty_text(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), SettingsValidationError> {
    if value.chars().any(char::is_control) {
        return Err(SettingsValidationError::ControlCharsNotAllowed);
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(SettingsValidationError::EmptyField {
            field: field.into(),
        });
    }
    if trimmed.chars().count() > max_chars {
        return Err(SettingsValidationError::FieldTooLong {
            field: field.into(),
            max: max_chars,
        });
    }
    Ok(())
}

impl SignatureLtvSettings {
    pub fn validate(&self) -> Result<(), SettingsValidationError> {
        if self.tsa_endpoints.len() > MAX_TSA_ENDPOINTS {
            return Err(SettingsValidationError::TooManyEndpoints {
                max: MAX_TSA_ENDPOINTS,
            });
        }
        let mut ids = HashSet::with_capacity(self.tsa_endpoints.len());
        for ep in &self.tsa_endpoints {
            validate_tsa_endpoint(ep)?;
            if !ids.insert(ep.id.as_str()) {
                return Err(SettingsValidationError::DuplicateEndpointId(ep.id.clone()));
            }
        }
        if let Some(default_id) = &self.default_tsa_id {
            if !ids.contains(default_id.as_str()) {
                return Err(SettingsValidationError::UnknownDefaultTsaId(
                    default_id.clone(),
                ));
            }
        }
        Ok(())
    }

    /// Returns the enabled default TSA endpoint if configured and enabled.
    pub fn active_default_tsa(&self) -> Option<&TsaEndpointConfig> {
        let id = self.default_tsa_id.as_deref()?;
        self.tsa_endpoints
            .iter()
            .find(|ep| ep.id == id && ep.enabled)
    }
}
