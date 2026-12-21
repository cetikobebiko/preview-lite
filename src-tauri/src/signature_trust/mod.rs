//! Offline X.509 trust evaluation, platform trust store reader, and trust anchor settings
//! (Prompt 11 G4 / CAP-09, `pades-architecture-design.md` §2.3, §9, §17.1 P6a).
//!
//! # Architectural invariants
//! - **Strictly offline:** zero network I/O (no AIA, no OCSP, no CRL download, no remote trust).
//! - **No embedded root CA bundles:** trust anchors come exclusively from the host OS trust store
//!   (read-only) and/or explicitly configured user trust anchors (`SignatureTrustSettings`).
//! - **Read-only platform access:** never mutates the user's or system's keychain / trust store.
//! - **Deterministic RFC 5280 evaluation:** platform readers extract root anchor DER certificates
//!   into our pure-Rust RFC 5280 path builder and validator (`chain.rs`), guaranteeing identical,
//!   auditable, multi-dimensional evaluation semantics across macOS, Linux, and Windows.
//! - **Test-only overrides are compile-time gated:** any test anchor injection API is strictly
//!   gated under `#[cfg(any(test, feature = "signing-test-support"))]`.

pub mod chain;
pub mod platform_store;
pub mod settings;

#[cfg(test)]
mod tests;

pub use chain::{
    evaluate_chain, evaluate_chain_for_purpose, EvaluationTime, TrustAnchorStatus,
    TrustChainBuildStatus, TrustEkuStatus, TrustEvaluationDetail, TrustKeyUsageStatus,
    TrustOverallStatus, TrustPolicyLimits, TrustPolicyStatus, TrustPurpose, TrustRevocationStatus,
    TrustValidityStatus,
};
pub use platform_store::{
    load_platform_trust_anchors, PlatformStoreStatus, PlatformTrustStoreSnapshot, TrustAnchor,
    TrustStoreSource,
};
pub use settings::{
    parse_trust_anchor_bytes, validate_settings, CustomTrustAnchor, SignatureTrustSettings,
    TrustSettingsError,
};

/// Evaluates X.509 trust for `leaf_der` (with optional CMS/DSS `intermediates_der`) using the
/// provided `SignatureTrustSettings`, `eval_time`, and `limits` for document signing.
///
/// Combines validated user custom trust anchors with read-only OS platform trust anchors (when
/// `settings.use_platform_trust_store` is true). Never makes network requests and never mutates
/// any OS store.
pub fn evaluate_trust_with_settings(
    leaf_der: &[u8],
    intermediates_der: &[Vec<u8>],
    settings: &SignatureTrustSettings,
    eval_time: EvaluationTime,
    limits: &TrustPolicyLimits,
) -> TrustEvaluationDetail {
    evaluate_trust_with_settings_for_purpose(
        leaf_der,
        intermediates_der,
        settings,
        eval_time,
        limits,
        TrustPurpose::DocumentSigning,
    )
}

/// Evaluates X.509 trust for an RFC 3161 TSA certificate (`id-kp-timeStamping` EKU required)
/// using the provided `SignatureTrustSettings`, `eval_time`, and `limits`.
pub fn evaluate_tsa_trust_with_settings(
    tsa_cert_der: &[u8],
    intermediates_der: &[Vec<u8>],
    settings: &SignatureTrustSettings,
    eval_time: EvaluationTime,
    limits: &TrustPolicyLimits,
) -> TrustEvaluationDetail {
    evaluate_trust_with_settings_for_purpose(
        tsa_cert_der,
        intermediates_der,
        settings,
        eval_time,
        limits,
        TrustPurpose::TimeStamping,
    )
}

/// Evaluates X.509 trust for an explicit [`TrustPurpose`].
pub fn evaluate_trust_with_settings_for_purpose(
    leaf_der: &[u8],
    intermediates_der: &[Vec<u8>],
    settings: &SignatureTrustSettings,
    eval_time: EvaluationTime,
    limits: &TrustPolicyLimits,
    purpose: TrustPurpose,
) -> TrustEvaluationDetail {
    let mut anchors = Vec::new();
    let mut extra_reasons = Vec::new();

    let platform_status = if settings.use_platform_trust_store {
        let snapshot = load_platform_trust_anchors();
        anchors.extend(snapshot.anchors);
        snapshot.status
    } else {
        PlatformStoreStatus::Disabled
    };

    match validate_settings(settings) {
        Ok(custom_anchors) => {
            for custom in custom_anchors {
                if !anchors
                    .iter()
                    .any(|existing: &TrustAnchor| existing.fingerprint_sha256 == custom.fingerprint_sha256)
                {
                    anchors.push(custom);
                }
            }
        }
        Err(error) => {
            extra_reasons.push(format!("Custom trust settings invalid: {error}"));
            let mut detail = evaluate_chain_for_purpose(
                leaf_der,
                intermediates_der,
                &[],
                &PlatformStoreStatus::PlatformUnavailable {
                    reason: format!("Invalid custom trust settings: {error}"),
                },
                eval_time,
                limits,
                purpose,
            );
            detail.overall_status = TrustOverallStatus::Indeterminate;
            detail.reasons.extend(extra_reasons);
            return detail;
        }
    }

    evaluate_chain_for_purpose(
        leaf_der,
        intermediates_der,
        &anchors,
        &platform_status,
        eval_time,
        limits,
        purpose,
    )
}

/// Evaluates X.509 trust against an explicit list of test trust anchors without consulting the
/// host OS trust store.
///
/// Strictly gated under `#[cfg(any(test, feature = "signing-test-support"))]` so production
/// builds can never inject test trust roots.
#[cfg(any(test, feature = "signing-test-support"))]
pub fn evaluate_trust_with_test_anchors(
    leaf_der: &[u8],
    intermediates_der: &[Vec<u8>],
    test_anchors: &[TrustAnchor],
    eval_time: EvaluationTime,
    limits: &TrustPolicyLimits,
) -> TrustEvaluationDetail {
    let status = PlatformStoreStatus::Loaded {
        source: TrustStoreSource::TestOverride,
        anchor_count: test_anchors.len(),
    };
    evaluate_chain(
        leaf_der,
        intermediates_der,
        test_anchors,
        &status,
        eval_time,
        limits,
    )
}
