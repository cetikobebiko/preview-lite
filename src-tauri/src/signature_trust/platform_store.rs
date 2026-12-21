//! Read-only, strictly offline OS platform trust store reader.
//!
//! # Design rationale
//! Rather than delegating full chain evaluation to opaque OS evaluators (which vary in semantics,
//! may perform implicit OCSP/AIA network fetches, and require mutating OS keychains to test),
//! this module reads **only** the OS root CA trust anchor DER certificates in read-only mode and
//! feeds them into our deterministic, pure-Rust RFC 5280 evaluator ([`super::chain`]).
//!
//! Platform coverage:
//! - **macOS:** Reads system root anchors via `SecTrustCopyAnchorCertificates` and user/admin
//!   trust settings via `SecTrustSettingsCopyCertificates` + `SecTrustSettingsCopyTrustSettings`
//!   (respecting explicit `Deny` overrides and accepting only `TrustRoot`/`TrustAsRoot` CA
//!   anchors). Read-only, offline, zero keychain mutations.
//! - **Linux:** Reads standard system CA PEM bundle files in priority order, bounded by size and
//!   anchor count, deduplicated by SHA-256 fingerprint.
//! - **Windows:** Reads the `ROOT` system certificate store via `CertOpenSystemStoreW` /
//!   `CertEnumCertificatesInStore` / `CertCloseStore` (`windows-sys` `Win32_Security_Cryptography`),
//!   read-only, bounded, deduplicated by SHA-256 fingerprint.
//! - **Other targets:** Cleanly returns [`PlatformStoreStatus::PlatformUnsupported`].

use super::chain::prescan_der;
use super::settings::extract_pem_certificates;
use der::Decode;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use x509_cert::Certificate;

/// Maximum number of platform root anchors loaded from an OS trust store.
pub const MAX_PLATFORM_ANCHORS: usize = 2048;
/// Maximum DER byte size accepted for a single platform root certificate (64 KiB).
pub const MAX_PLATFORM_CERT_BYTES: usize = 64 * 1024;
/// Maximum size of a Linux system CA PEM bundle file read into memory (8 MiB).
pub const MAX_LINUX_BUNDLE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ANCHOR_SUBJECT_CHARS: usize = 256;

/// Standard Linux system CA bundle locations checked in priority order.
pub const LINUX_CA_BUNDLE_PATHS: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

/// Provenance of a trust anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustStoreSource {
    PlatformMacOs,
    PlatformLinux,
    PlatformWindows,
    UserCustom,
    /// Strictly compiled only in test / `signing-test-support` builds so production builds can
    /// never represent or inject test trust anchors.
    #[cfg(any(test, feature = "signing-test-support"))]
    TestOverride,
}

/// One loaded trust anchor certificate (backend-only; never serialized raw to the frontend).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAnchor {
    pub source: TrustStoreSource,
    pub fingerprint_sha256: String,
    pub subject: String,
    pub der: Vec<u8>,
}

impl TrustAnchor {
    /// Parses and validates a DER certificate into a [`TrustAnchor`].
    pub fn from_der(der: Vec<u8>, source: TrustStoreSource) -> Result<Self, String> {
        if der.is_empty() || der.len() > MAX_PLATFORM_CERT_BYTES {
            return Err("anchor DER size out of bounds".into());
        }
        let end = prescan_der(&der).map_err(|e| format!("anchor DER pre-scan failed: {e:?}"))?;
        if end != der.len() {
            return Err("trailing bytes after anchor DER".into());
        }
        let cert = Certificate::from_der(&der)
            .map_err(|_| "failed to parse anchor X.509 certificate".to_string())?;
        let fingerprint_sha256 = crate::hex_lower(sha2::Sha256::digest(&der));
        let subject = crate::signature_verification::limits::trim(
            &cert.tbs_certificate().subject().to_string(),
            MAX_ANCHOR_SUBJECT_CHARS,
        );
        Ok(Self {
            source,
            fingerprint_sha256,
            subject,
            der,
        })
    }
}

/// Explicitly distinguishes platform store availability from certificate untrustedness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PlatformStoreStatus {
    Loaded {
        source: TrustStoreSource,
        anchor_count: usize,
    },
    PlatformUnavailable {
        reason: String,
    },
    PlatformUnsupported {
        reason: String,
    },
    Disabled,
}

/// Snapshot of anchors loaded from the host platform trust store.
#[derive(Debug, Clone)]
pub struct PlatformTrustStoreSnapshot {
    pub status: PlatformStoreStatus,
    pub anchors: Vec<TrustAnchor>,
    pub skipped_count: usize,
}

/// Loads root CA trust anchors from the host OS trust store (read-only, strictly offline).
pub fn load_platform_trust_anchors() -> PlatformTrustStoreSnapshot {
    #[cfg(target_os = "macos")]
    {
        macos::load_macos_anchors()
    }
    #[cfg(target_os = "linux")]
    {
        linux::load_linux_anchors()
    }
    #[cfg(target_os = "windows")]
    {
        windows::load_windows_anchors()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        PlatformTrustStoreSnapshot {
            status: PlatformStoreStatus::PlatformUnsupported {
                reason: "Platform trust store reader is not supported on this OS".into(),
            },
            anchors: Vec::new(),
            skipped_count: 0,
        }
    }
}

/// Shared pure PEM-bundle loader (used on Linux and directly unit-tested on all platforms).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn load_anchors_from_pem_bundle_bytes(
    bytes: &[u8],
    source: TrustStoreSource,
) -> Result<(Vec<TrustAnchor>, usize), String> {
    if bytes.len() > MAX_LINUX_BUNDLE_BYTES {
        return Err(format!(
            "CA bundle exceeds maximum size ({MAX_LINUX_BUNDLE_BYTES} bytes)"
        ));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "CA bundle is not valid UTF-8 PEM text".to_string())?;
    let raw_certs = extract_pem_certificates(
        text,
        MAX_PLATFORM_ANCHORS,
        MAX_PLATFORM_CERT_BYTES,
        false,
    )
    .map_err(|e| e.to_string())?;

    let mut seen = HashSet::new();
    let mut anchors = Vec::new();
    let mut skipped = 0usize;

    for der in raw_certs {
        if anchors.len() >= MAX_PLATFORM_ANCHORS {
            skipped = skipped.saturating_add(1);
            continue;
        }
        match TrustAnchor::from_der(der, source) {
            Ok(anchor) => {
                if seen.insert(anchor.fingerprint_sha256.clone()) {
                    anchors.push(anchor);
                }
            }
            Err(_) => {
                skipped = skipped.saturating_add(1);
            }
        }
    }
    Ok((anchors, skipped))
}

/// Reads and parses a PEM CA bundle file with strict size bounds (used on Linux and tested
/// cross-platform with temporary files).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn load_anchors_from_pem_bundle_file(
    path: &Path,
    source: TrustStoreSource,
) -> PlatformTrustStoreSnapshot {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            return PlatformTrustStoreSnapshot {
                status: PlatformStoreStatus::PlatformUnavailable {
                    reason: format!("Failed to open CA bundle {}: {err}", path.display()),
                },
                anchors: Vec::new(),
                skipped_count: 0,
            };
        }
    };
    let mut buffer = Vec::new();
    let limit = (MAX_LINUX_BUNDLE_BYTES as u64).saturating_add(1);
    if let Err(err) = file.take(limit).read_to_end(&mut buffer) {
        return PlatformTrustStoreSnapshot {
            status: PlatformStoreStatus::PlatformUnavailable {
                reason: format!("Failed to read CA bundle {}: {err}", path.display()),
            },
            anchors: Vec::new(),
            skipped_count: 0,
        };
    }
    if buffer.len() > MAX_LINUX_BUNDLE_BYTES {
        return PlatformTrustStoreSnapshot {
            status: PlatformStoreStatus::PlatformUnavailable {
                reason: format!(
                    "CA bundle {} exceeds maximum size ({MAX_LINUX_BUNDLE_BYTES} bytes)",
                    path.display()
                ),
            },
            anchors: Vec::new(),
            skipped_count: 0,
        };
    }
    match load_anchors_from_pem_bundle_bytes(&buffer, source) {
        Ok((anchors, skipped_count)) if !anchors.is_empty() => PlatformTrustStoreSnapshot {
            status: PlatformStoreStatus::Loaded {
                source,
                anchor_count: anchors.len(),
            },
            anchors,
            skipped_count,
        },
        Ok((_, skipped_count)) => PlatformTrustStoreSnapshot {
            status: PlatformStoreStatus::PlatformUnavailable {
                reason: format!("CA bundle {} contained no valid certificates", path.display()),
            },
            anchors: Vec::new(),
            skipped_count,
        },
        Err(reason) => PlatformTrustStoreSnapshot {
            status: PlatformStoreStatus::PlatformUnavailable { reason },
            anchors: Vec::new(),
            skipped_count: 0,
        },
    }
}

// ---------------------------------------------------------------------------
// macOS read-only trust store reader (Security.framework + CoreFoundation FFI)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use core::ffi::c_void;
    use x509_cert::ext::pkix::BasicConstraints;

    type CFArrayRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFNumberRef = *const c_void;
    type CFStringRef = *const c_void;
    type SecCertificateRef = *const c_void;
    type OSStatus = i32;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_NO_TRUST_SETTINGS: OSStatus = -25263;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;

    const K_SEC_TRUST_SETTINGS_DOMAIN_USER: u32 = 0;
    const K_SEC_TRUST_SETTINGS_DOMAIN_ADMIN: u32 = 1;

    const K_SEC_TRUST_SETTINGS_RESULT_TRUST_ROOT: i32 = 1;
    const K_SEC_TRUST_SETTINGS_RESULT_TRUST_AS_ROOT: i32 = 2;
    const K_SEC_TRUST_SETTINGS_RESULT_DENY: i32 = 3;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CF_NUMBER_SINT32_TYPE: isize = 3;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecTrustCopyAnchorCertificates(anchors: *mut CFArrayRef) -> OSStatus;
        fn SecTrustSettingsCopyCertificates(
            domain: u32,
            cert_array: *mut CFArrayRef,
        ) -> OSStatus;
        fn SecTrustSettingsCopyTrustSettings(
            cert_ref: SecCertificateRef,
            domain: u32,
            trust_settings: *mut CFArrayRef,
        ) -> OSStatus;
        fn SecCertificateCopyData(certificate: SecCertificateRef) -> CFDataRef;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFArrayGetCount(the_array: CFArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: isize) -> *const c_void;
        fn CFDataGetLength(the_data: CFDataRef) -> isize;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
        fn CFNumberGetValue(
            number: CFNumberRef,
            the_type: isize,
            value_ptr: *mut c_void,
        ) -> bool;
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: bool,
        ) -> CFStringRef;
        fn CFRelease(cf: *const c_void);
    }

    struct CfOwned(*const c_void);

    impl CfOwned {
        fn as_ptr(&self) -> *const c_void {
            self.0
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an owned CoreFoundation object created/copied by a
                // `Create` or `Copy` API and has not yet been released.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn copy_cert_der(cert_ref: SecCertificateRef) -> Option<Vec<u8>> {
        if cert_ref.is_null() {
            return None;
        }
        // SAFETY: `cert_ref` is a valid borrowed `SecCertificateRef` from a CoreFoundation array.
        let data_ref = unsafe { SecCertificateCopyData(cert_ref) };
        if data_ref.is_null() {
            return None;
        }
        let data = CfOwned(data_ref);
        // SAFETY: `data` is a non-null owned `CFDataRef`.
        let len = unsafe { CFDataGetLength(data.as_ptr()) };
        if len <= 0 || (len as usize) > MAX_PLATFORM_CERT_BYTES {
            return None;
        }
        // SAFETY: `data` is a non-null owned `CFDataRef` with positive `len`.
        let ptr = unsafe { CFDataGetBytePtr(data.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` points to `len` valid bytes owned by `data` until `data` is dropped.
        let slice = unsafe { core::slice::from_raw_parts(ptr, len as usize) };
        Some(slice.to_vec())
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DomainTrustDecision {
        TrustRoot,
        Deny,
        Other,
    }

    struct TrustSettingsKeys {
        result: CfOwned,
        policy: CfOwned,
        policy_string: CfOwned,
        allowed_error: CfOwned,
        key_usage: CfOwned,
    }

    impl TrustSettingsKeys {
        fn cf_str(bytes: &[u8]) -> Option<CfOwned> {
            // SAFETY: `bytes` is valid UTF-8 and lives for the duration of this call.
            let raw = unsafe {
                CFStringCreateWithBytes(
                    core::ptr::null(),
                    bytes.as_ptr(),
                    bytes.len() as isize,
                    K_CF_STRING_ENCODING_UTF8,
                    false,
                )
            };
            if raw.is_null() {
                None
            } else {
                Some(CfOwned(raw))
            }
        }

        fn create() -> Option<Self> {
            Some(Self {
                result: Self::cf_str(b"kSecTrustSettingsResult")?,
                policy: Self::cf_str(b"kSecTrustSettingsPolicy")?,
                policy_string: Self::cf_str(b"kSecTrustSettingsPolicyString")?,
                allowed_error: Self::cf_str(b"kSecTrustSettingsAllowedError")?,
                key_usage: Self::cf_str(b"kSecTrustSettingsKeyUsage")?,
            })
        }
    }

    fn evaluate_domain_trust_settings(
        cert_ref: SecCertificateRef,
        domain: u32,
        keys: &TrustSettingsKeys,
    ) -> DomainTrustDecision {
        let mut settings_ref: CFArrayRef = core::ptr::null();
        // SAFETY: `cert_ref` is a valid borrowed `SecCertificateRef` and `settings_ref` is a valid out-pointer.
        let status =
            unsafe { SecTrustSettingsCopyTrustSettings(cert_ref, domain, &mut settings_ref) };
        if status != ERR_SEC_SUCCESS || settings_ref.is_null() {
            return DomainTrustDecision::Other;
        }
        let settings = CfOwned(settings_ref);
        // SAFETY: `settings` is a non-null owned `CFArrayRef`.
        let count = unsafe { CFArrayGetCount(settings.as_ptr()) };
        if count <= 0 {
            // Per Apple SecTrustSettings documentation, an empty trust settings array means
            // "always trust this certificate" unconditionally.
            return DomainTrustDecision::TrustRoot;
        }

        let mut saw_unscoped_trust_root = false;
        for idx in 0..count {
            // SAFETY: `idx` is within `0..count` of `settings`.
            let dict = unsafe { CFArrayGetValueAtIndex(settings.as_ptr(), idx) };
            if dict.is_null() {
                continue;
            }
            // SAFETY: `dict` is a borrowed `CFDictionaryRef` entry of trust settings; `keys.*` are valid `CFStringRef`s.
            let val = unsafe { CFDictionaryGetValue(dict, keys.result.as_ptr()) };
            let is_trust_root_result = if val.is_null() {
                // Omitted `kSecTrustSettingsResult` defaults to `kSecTrustSettingsResultTrustRoot`
                // per Apple SecTrustSettings documentation.
                true
            } else {
                let mut numeric: i32 = 0;
                // SAFETY: `val` is the CFNumber stored under `kSecTrustSettingsResult`.
                let ok = unsafe {
                    CFNumberGetValue(
                        val,
                        K_CF_NUMBER_SINT32_TYPE,
                        (&mut numeric as *mut i32).cast::<c_void>(),
                    )
                };
                if !ok {
                    continue;
                }
                if numeric == K_SEC_TRUST_SETTINGS_RESULT_DENY {
                    // Fail closed: any explicit Deny entry rejects the certificate.
                    return DomainTrustDecision::Deny;
                }
                numeric == K_SEC_TRUST_SETTINGS_RESULT_TRUST_ROOT
                    || numeric == K_SEC_TRUST_SETTINGS_RESULT_TRUST_AS_ROOT
            };

            if is_trust_root_result {
                // Only promote to a global TrustRoot when the trust settings entry is NOT scoped
                // to a specific policy (e.g. TLS/SSL), policy string, key usage, or allowed-error bypass.
                // SAFETY: `dict` and `keys.*` are valid CoreFoundation references.
                let has_policy = unsafe { !CFDictionaryGetValue(dict, keys.policy.as_ptr()).is_null() };
                let has_policy_string =
                    unsafe { !CFDictionaryGetValue(dict, keys.policy_string.as_ptr()).is_null() };
                let has_allowed_error =
                    unsafe { !CFDictionaryGetValue(dict, keys.allowed_error.as_ptr()).is_null() };
                let has_key_usage =
                    unsafe { !CFDictionaryGetValue(dict, keys.key_usage.as_ptr()).is_null() };
                if !has_policy && !has_policy_string && !has_allowed_error && !has_key_usage {
                    saw_unscoped_trust_root = true;
                }
            }
        }
        if saw_unscoped_trust_root {
            DomainTrustDecision::TrustRoot
        } else {
            DomainTrustDecision::Other
        }
    }

    fn collect_domain_settings(
        domain: u32,
        keys: &TrustSettingsKeys,
        denied: &mut HashSet<String>,
        trusted_out: &mut Vec<TrustAnchor>,
        seen: &mut HashSet<String>,
        skipped: &mut usize,
    ) {
        let mut array_ref: CFArrayRef = core::ptr::null();
        // SAFETY: `array_ref` is a valid out-pointer.
        let status = unsafe { SecTrustSettingsCopyCertificates(domain, &mut array_ref) };
        if status == ERR_SEC_NO_TRUST_SETTINGS || status == ERR_SEC_ITEM_NOT_FOUND {
            return;
        }
        if status != ERR_SEC_SUCCESS || array_ref.is_null() {
            return;
        }
        let array = CfOwned(array_ref);
        // SAFETY: `array` is a non-null owned `CFArrayRef`.
        let count = unsafe { CFArrayGetCount(array.as_ptr()) };
        for idx in 0..count {
            // SAFETY: `idx` is within `0..count`.
            let cert_ref = unsafe { CFArrayGetValueAtIndex(array.as_ptr(), idx) };
            let Some(der) = copy_cert_der(cert_ref) else {
                *skipped = skipped.saturating_add(1);
                continue;
            };
            let fp = crate::hex_lower(sha2::Sha256::digest(&der));
            match evaluate_domain_trust_settings(cert_ref, domain, keys) {
                DomainTrustDecision::Deny => {
                    denied.insert(fp);
                }
                DomainTrustDecision::TrustRoot => {
                    if denied.contains(&fp) || trusted_out.len() >= MAX_PLATFORM_ANCHORS {
                        continue;
                    }
                    // Only accept user/admin anchors that are actual CA certificates.
                    if let Ok(parsed) = Certificate::from_der(&der) {
                        let is_ca = parsed
                            .tbs_certificate()
                            .get_extension::<BasicConstraints>()
                            .ok()
                            .flatten()
                            .is_some_and(|(_, bc)| bc.ca);
                        if !is_ca {
                            continue;
                        }
                    } else {
                        *skipped = skipped.saturating_add(1);
                        continue;
                    }
                    if seen.insert(fp) {
                        match TrustAnchor::from_der(der, TrustStoreSource::PlatformMacOs) {
                            Ok(anchor) => trusted_out.push(anchor),
                            Err(_) => *skipped = skipped.saturating_add(1),
                        }
                    }
                }
                DomainTrustDecision::Other => {}
            }
        }
    }

    pub fn load_macos_anchors() -> PlatformTrustStoreSnapshot {
        let mut denied: HashSet<String> = HashSet::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut anchors: Vec<TrustAnchor> = Vec::new();
        let mut skipped: usize = 0;

        // 1. Inspect user and admin trust settings first so any explicit Deny overrides exclude
        //    even built-in system roots, and unscoped CA TrustRoot/TrustAsRoot entries are included.
        if let Some(keys) = TrustSettingsKeys::create() {
            // User domain takes precedence over Admin domain.
            collect_domain_settings(
                K_SEC_TRUST_SETTINGS_DOMAIN_USER,
                &keys,
                &mut denied,
                &mut anchors,
                &mut seen,
                &mut skipped,
            );
            collect_domain_settings(
                K_SEC_TRUST_SETTINGS_DOMAIN_ADMIN,
                &keys,
                &mut denied,
                &mut anchors,
                &mut seen,
                &mut skipped,
            );
        }

        // 2. Load macOS built-in system root trust anchors via `SecTrustCopyAnchorCertificates`.
        let mut sys_array_ref: CFArrayRef = core::ptr::null();
        // SAFETY: `sys_array_ref` is a valid out-pointer.
        let status = unsafe { SecTrustCopyAnchorCertificates(&mut sys_array_ref) };
        if status != ERR_SEC_SUCCESS || sys_array_ref.is_null() {
            if anchors.is_empty() {
                return PlatformTrustStoreSnapshot {
                    status: PlatformStoreStatus::PlatformUnavailable {
                        reason: format!(
                            "macOS SecTrustCopyAnchorCertificates failed (OSStatus {status})"
                        ),
                    },
                    anchors: Vec::new(),
                    skipped_count: skipped,
                };
            }
        } else {
            let sys_array = CfOwned(sys_array_ref);
            // SAFETY: `sys_array` is a non-null owned `CFArrayRef`.
            let count = unsafe { CFArrayGetCount(sys_array.as_ptr()) };
            for idx in 0..count {
                if anchors.len() >= MAX_PLATFORM_ANCHORS {
                    skipped = skipped.saturating_add(1);
                    continue;
                }
                // SAFETY: `idx` is within `0..count`.
                let cert_ref = unsafe { CFArrayGetValueAtIndex(sys_array.as_ptr(), idx) };
                let Some(der) = copy_cert_der(cert_ref) else {
                    skipped = skipped.saturating_add(1);
                    continue;
                };
                match TrustAnchor::from_der(der, TrustStoreSource::PlatformMacOs) {
                    Ok(anchor) => {
                        if !denied.contains(&anchor.fingerprint_sha256)
                            && seen.insert(anchor.fingerprint_sha256.clone())
                        {
                            anchors.push(anchor);
                        }
                    }
                    Err(_) => {
                        skipped = skipped.saturating_add(1);
                    }
                }
            }
        }

        if anchors.is_empty() {
            PlatformTrustStoreSnapshot {
                status: PlatformStoreStatus::PlatformUnavailable {
                    reason: "macOS trust store returned no root certificates".into(),
                },
                anchors,
                skipped_count: skipped,
            }
        } else {
            PlatformTrustStoreSnapshot {
                status: PlatformStoreStatus::Loaded {
                    source: TrustStoreSource::PlatformMacOs,
                    anchor_count: anchors.len(),
                },
                anchors,
                skipped_count: skipped,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Linux system CA bundle reader
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod linux {
    use super::*;

    pub fn load_linux_anchors() -> PlatformTrustStoreSnapshot {
        for candidate in LINUX_CA_BUNDLE_PATHS {
            let path = Path::new(candidate);
            if path.is_file() {
                let snapshot =
                    load_anchors_from_pem_bundle_file(path, TrustStoreSource::PlatformLinux);
                if matches!(snapshot.status, PlatformStoreStatus::Loaded { .. }) {
                    return snapshot;
                }
            }
        }
        PlatformTrustStoreSnapshot {
            status: PlatformStoreStatus::PlatformUnavailable {
                reason: "No readable system CA bundle found in standard Linux paths".into(),
            },
            anchors: Vec::new(),
            skipped_count: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// Windows ROOT system certificate store reader (`windows-sys`)
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod windows {
    use super::*;
    use windows_sys::Win32::Security::Cryptography::{
        CertCloseStore, CertEnumCertificatesInStore, CertFreeCertificateContext,
        CertOpenSystemStoreW, CERT_CONTEXT, HCERTSTORE, X509_ASN_ENCODING,
    };

    struct CertStoreGuard(HCERTSTORE);

    impl Drop for CertStoreGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an open handle returned by `CertOpenSystemStoreW`.
                unsafe {
                    CertCloseStore(self.0, 0);
                }
            }
        }
    }

    pub fn load_windows_anchors() -> PlatformTrustStoreSnapshot {
        // UTF-16 null-terminated "ROOT".
        let store_name: [u16; 5] = [b'R' as u16, b'O' as u16, b'O' as u16, b'T' as u16, 0];
        // SAFETY: `store_name` is a valid null-terminated UTF-16 string; `hprov = 0` uses default provider.
        let handle = unsafe { CertOpenSystemStoreW(0, store_name.as_ptr()) };
        if handle.is_null() {
            return PlatformTrustStoreSnapshot {
                status: PlatformStoreStatus::PlatformUnavailable {
                    reason: "Windows CertOpenSystemStoreW(\"ROOT\") failed".into(),
                },
                anchors: Vec::new(),
                skipped_count: 0,
            };
        }
        let _store_guard = CertStoreGuard(handle);

        let mut seen = HashSet::new();
        let mut anchors = Vec::new();
        let mut skipped = 0usize;
        let mut prev: *mut CERT_CONTEXT = core::ptr::null_mut();

        loop {
            // SAFETY: `handle` is open and `prev` is either null or the previous context returned
            // by `CertEnumCertificatesInStore` (which frees `prev` automatically).
            let ctx = unsafe { CertEnumCertificatesInStore(handle, prev) };
            if ctx.is_null() {
                break;
            }
            prev = ctx;

            if anchors.len() >= MAX_PLATFORM_ANCHORS {
                skipped = skipped.saturating_add(1);
                // Free the current context before breaking early.
                // SAFETY: `ctx` is a valid non-null context not yet freed.
                unsafe {
                    CertFreeCertificateContext(ctx);
                }
                break;
            }

            // SAFETY: `ctx` is a valid non-null `CERT_CONTEXT` pointer returned by CryptoAPI.
            let cert_ctx = unsafe { &*ctx };
            if (cert_ctx.dwCertEncodingType & X509_ASN_ENCODING) == 0
                || cert_ctx.pbCertEncoded.is_null()
                || cert_ctx.cbCertEncoded == 0
                || (cert_ctx.cbCertEncoded as usize) > MAX_PLATFORM_CERT_BYTES
            {
                skipped = skipped.saturating_add(1);
                continue;
            }

            // SAFETY: `pbCertEncoded` is valid for `cbCertEncoded` bytes for the lifetime of `ctx`.
            let der = unsafe {
                core::slice::from_raw_parts(
                    cert_ctx.pbCertEncoded,
                    cert_ctx.cbCertEncoded as usize,
                )
            }
            .to_vec();

            match TrustAnchor::from_der(der, TrustStoreSource::PlatformWindows) {
                Ok(anchor) => {
                    if seen.insert(anchor.fingerprint_sha256.clone()) {
                        anchors.push(anchor);
                    }
                }
                Err(_) => {
                    skipped = skipped.saturating_add(1);
                }
            }
        }

        if anchors.is_empty() {
            PlatformTrustStoreSnapshot {
                status: PlatformStoreStatus::PlatformUnavailable {
                    reason: "Windows ROOT certificate store returned no valid certificates".into(),
                },
                anchors,
                skipped_count: skipped,
            }
        } else {
            PlatformTrustStoreSnapshot {
                status: PlatformStoreStatus::Loaded {
                    source: TrustStoreSource::PlatformWindows,
                    anchor_count: anchors.len(),
                },
                anchors,
                skipped_count: skipped,
            }
        }
    }
}
