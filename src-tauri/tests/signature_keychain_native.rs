//! NATIVE_PLATFORM (macOS arm64): PAdES B-B signing with a macOS Keychain identity (Prompt 11
//! G3b) through the real chain: session store, real job worker processes, real PDFium, the real
//! Keychain (`SecItemCopyMatching`, `SecKeyCreateSignature`).
//!
//! TEST ONLY exception (user approval 2026-12-01): each test creates its own temporary keychain
//! file in a temp directory with `security create-keychain`, imports TEST ONLY PKCS#12 files
//! into it, and deletes it at the end. The user's keychain search list is saved before and
//! restored right after creation and again at the end; the broker searches only the temporary
//! keychain (`signing-test-support` scope). The application itself never creates, imports
//! into, unlocks or deletes a keychain (`signature_surface.rs`).

#![cfg(all(
    feature = "signing-test-support",
    target_os = "macos",
    target_arch = "aarch64"
))]

use parking_lot::{Mutex, RwLock};
use preview_alternative_lib::document_session::{
    self, DocumentSessionError, SessionJobCleanupOutcome, SessionJobOutcome,
};
use preview_alternative_lib::pdf_engine::render_service::RenderService;
use preview_alternative_lib::pdf_engine::subprocess_manager::{PdfiumWorkerBroker, WorkerLauncher};
use preview_alternative_lib::signature_signing::publication::{
    self, KeySource, PadesSigningReport, SigningTestSupport,
};
use preview_alternative_lib::signature_verification::inspect::inspect_signatures;
use preview_alternative_lib::signature_verification::*;
use preview_alternative_lib::signing_broker::keychain::KeychainScope;
use preview_alternative_lib::{
    ActiveRenderTasks, ActiveSearchId, PasswordCache, SearchCache, TextLayoutCache,
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;
use tauri::Manager;

const PASS: &str = "TEST-ONLY-pass";
const KEYCHAIN_PASSWORD: &str = "TEST-ONLY-keychain";
static SUITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

type TestApp = tauri::App<tauri::test::MockRuntime>;

fn signing_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("signing")
        .join(name)
}

fn signature_fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("signature")
        .join(name)
}

fn security(args: &[&str]) -> String {
    let output = Command::new("/usr/bin/security")
        .args(args)
        .output()
        .expect("/usr/bin/security could not be started");
    assert!(
        output.status.success(),
        "security {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The user's keychain search list, as `security list-keychains -d user` prints it.
fn search_list() -> Vec<String> {
    security(&["list-keychains", "-d", "user"])
        .lines()
        .map(|line| line.trim().trim_matches('"').to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

fn restore_search_list(saved: &[String]) {
    let mut args = vec!["list-keychains", "-d", "user", "-s"];
    args.extend(saved.iter().map(String::as_str));
    security(&args);
}

/// A temporary TEST ONLY keychain; deleted (and the search list restored) on drop.
struct TestKeychain {
    _dir: tempfile::TempDir,
    path: PathBuf,
    saved_search_list: Vec<String>,
}

impl TestKeychain {
    fn with(p12_files: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("TEST-ONLY-signing.keychain-db");
        let saved_search_list = search_list();
        let keychain = path.to_str().unwrap();
        security(&["create-keychain", "-p", KEYCHAIN_PASSWORD, keychain]);
        // Not in the user's search list while the test runs.
        restore_search_list(&saved_search_list);
        security(&["set-keychain-settings", keychain]);
        security(&["unlock-keychain", "-p", KEYCHAIN_PASSWORD, keychain]);
        for name in p12_files {
            let file = signing_fixture(name);
            security(&[
                "import",
                file.to_str().unwrap(),
                "-k",
                keychain,
                "-P",
                PASS,
                "-f",
                "pkcs12",
                "-A",
            ]);
        }
        // No authorization prompt for this unsigned test binary.
        security(&[
            "set-key-partition-list",
            "-S",
            "apple-tool:,apple:,unsigned:",
            "-s",
            "-k",
            KEYCHAIN_PASSWORD,
            keychain,
        ]);
        Self {
            _dir: dir,
            path,
            saved_search_list,
        }
    }

    fn scope(&self) -> KeychainScope {
        KeychainScope {
            keychain_paths: vec![self.path.clone()],
        }
    }
}

impl Drop for TestKeychain {
    fn drop(&mut self) {
        let _ = Command::new("/usr/bin/security")
            .args(["delete-keychain", self.path.to_str().unwrap_or_default()])
            .output();
        let mut args = vec!["list-keychains", "-d", "user", "-s"];
        args.extend(self.saved_search_list.iter().map(String::as_str));
        let _ = Command::new("/usr/bin/security").args(&args).output();
    }
}

fn digest(path: &Path) -> String {
    preview_alternative_lib::hex_lower(Sha256::digest(std::fs::read(path).unwrap()))
}

fn certificate_sha256(p12: &str) -> String {
    // The fingerprint the Keychain listing reports for the signer of a TEST ONLY file.
    let bytes = std::fs::read(signing_fixture(p12)).unwrap();
    let der =
        preview_alternative_lib::signing_broker::signer_certificate_der_for_test(&bytes, PASS)
            .unwrap();
    preview_alternative_lib::hex_lower(Sha256::digest(der))
}

fn app() -> Rc<TestApp> {
    let broker = PdfiumWorkerBroker::with_launcher(Ok(WorkerLauncher::for_test(
        PathBuf::from(env!("CARGO_BIN_EXE_preview-alternative")),
        vec![OsString::from("--run-worker")],
    )));
    let password_cache = Arc::new(Mutex::new(HashMap::new()));
    let store = document_session::DocumentSessionStore::initialize_with_password_cache_and_broker(
        Arc::clone(&password_cache),
        broker,
    )
    .unwrap();
    let capacity = std::num::NonZeroUsize::new(16).unwrap();
    let app = tauri::test::mock_builder()
        .manage(store)
        .manage(PasswordCache(password_cache))
        .manage(SearchCache(Mutex::new(lru::LruCache::new(capacity))))
        .manage(TextLayoutCache(Mutex::new(lru::LruCache::new(capacity))))
        .manage(ActiveSearchId(Arc::new(AtomicU64::new(0))))
        .manage(ActiveRenderTasks(Mutex::new(HashMap::new())))
        .manage(preview_alternative_lib::ai::VectorStore(RwLock::new(
            HashMap::new(),
        )))
        .manage(RenderService::new())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    Rc::new(app)
}

async fn shutdown(app: &TestApp) {
    let store = app.state::<document_session::DocumentSessionStore>();
    let _ = tokio::time::timeout(
        Duration::from_secs(60),
        store.shutdown_all_resources(&app.state(), &app.state()),
    )
    .await;
}

async fn session_for(
    app: &TestApp,
    source: &Path,
    dir: &Path,
) -> (document_session::DocumentSessionSnapshot, PathBuf) {
    let user_file = dir.join("input.pdf");
    std::fs::copy(source, &user_file).unwrap();
    let opened = document_session::open_document_session(
        user_file.to_string_lossy().into_owned(),
        app.state(),
    )
    .await
    .unwrap();
    let prepared =
        document_session::prepare_candidate_activation(opened.session_id, None, None, app.state())
            .await
            .unwrap();
    let snapshot = document_session::commit_candidate_activation(
        prepared.activation_token,
        app.state(),
        app.state(),
        app.state(),
        app.state(),
    )
    .await
    .unwrap()
    .snapshot;
    (snapshot, user_file)
}

async fn sign(
    app: &TestApp,
    session: &document_session::DocumentSessionSnapshot,
    keychain: &TestKeychain,
    certificate_sha256: String,
    target: &Path,
) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
    tokio::time::timeout(
        Duration::from_secs(240),
        publication::create_session_pades_signature_with_source_and_test_support(
            uuid::Uuid::new_v4().to_string(),
            session.id.clone(),
            session.content_generation,
            KeySource::Keychain { certificate_sha256 },
            target.to_string_lossy().into_owned(),
            &app.state::<document_session::DocumentSessionStore>(),
            Arc::new(SigningTestSupport {
                keychain_scope: Some(keychain.scope()),
                ..Default::default()
            }),
        ),
    )
    .await
    .expect("HANG: keychain signing did not return within 240 s")
}

fn verify(path: &Path) -> PdfSignatureVerificationReport {
    let report = inspect_signatures(path, None, "verify", 1)
        .unwrap_or_else(|(code, message)| panic!("{code} {message}"));
    validate_report(&report, "verify", 1).unwrap();
    report
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keychain_identities_are_listed_under_the_signing_policy() {
    let _suite = SUITE.lock().await;
    let keychain = TestKeychain::with(&["rsa.p12", "p256.p12", "expired.p12", "certsign-only.p12"]);
    let listing = publication::list_keychain_signing_identities_with_test_support(keychain.scope())
        .await
        .unwrap();
    let ids: Vec<&str> = listing
        .identities
        .iter()
        .map(|identity| identity.id.as_str())
        .collect();
    assert!(
        ids.contains(&certificate_sha256("rsa.p12").as_str()),
        "{listing:#?}"
    );
    assert!(
        ids.contains(&certificate_sha256("p256.p12").as_str()),
        "{listing:#?}"
    );
    assert_eq!(listing.identities.len(), 2, "{listing:#?}");
    assert_eq!(
        listing.skipped_count, 2,
        "expired and certSign-only are refused"
    );
    for identity in &listing.identities {
        assert!(identity.certificate.subject.contains("TEST ONLY Signer"));
        assert!(!identity.certificate.trust_evaluated);
        assert_eq!(
            identity.certificate.chain_certificate_count, 2,
            "intermediate + root found by issuer"
        );
    }
    // The broker's scope is the temporary keychain only: the user's search list is unchanged.
    assert!(!search_list()
        .iter()
        .any(|entry| entry.contains("TEST-ONLY-signing")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsigned_documents_are_signed_with_keychain_keys() {
    let _suite = SUITE.lock().await;
    let keychain = TestKeychain::with(&["rsa.p12", "p256.p12"]);
    for (p12, algorithm, digest_name) in [
        ("rsa.p12", "RSA-PKCS1v15-2048", "SHA-256"),
        ("p256.p12", "ECDSA-P256", "SHA-256"),
    ] {
        // One app per document: a second open would need a session transition.
        let app = app();
        let dir = tempfile::tempdir().unwrap();
        let (session, user_file) =
            session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
        let user_digest = digest(&user_file);
        let target = dir.path().join("signed.pdf");
        let outcome = sign(&app, &session, &keychain, certificate_sha256(p12), &target).await;
        let report = match outcome {
            Ok(SessionJobOutcome::Completed { value, cleanup, .. }) => {
                assert!(matches!(cleanup, SessionJobCleanupOutcome::Cleaned));
                value
            }
            other => panic!("{p12}: expected a published signature, got {other:?}"),
        };
        assert_eq!(report.signature_algorithm, algorithm);
        assert_eq!(report.certificate.chain_certificate_count, 2);
        let verified = verify(&target);
        assert_eq!(verified.total_signatures, 1);
        let signature = &verified.signatures[0];
        assert_eq!(
            signature.cryptographic_integrity,
            CryptographicIntegrityStatus::Valid
        );
        assert_eq!(signature.byte_range_status, ByteRangeStatus::Valid);
        assert_eq!(signature.pades_detected_level, PadesLevel::PadesBB);
        assert_eq!(signature.signature_algorithm.as_deref(), Some(algorithm));
        assert_eq!(signature.digest_algorithm.as_deref(), Some(digest_name));
        assert_eq!(
            signature
                .signer_identity
                .as_ref()
                .map(|identity| identity.certificate_sha256_fingerprint.as_str()),
            Some(certificate_sha256(p12).as_str())
        );
        assert_eq!(signature.trust_status, TrustChainStatus::NotChecked);
        // The session and the user's file are unchanged.
        let after =
            document_session::get_document_session_snapshot(session.id.clone(), app.state())
                .await
                .unwrap();
        assert_eq!(after.content_generation, session.content_generation);
        assert_eq!(after.state_revision, session.state_revision);
        assert_eq!(after.dirty, session.dirty);
        assert_eq!(digest(&user_file), user_digest);
        shutdown(&app).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_or_malformed_identity_is_refused_before_any_job() {
    let _suite = SUITE.lock().await;
    let keychain = TestKeychain::with(&["rsa.p12"]);
    let app = app();
    let dir = tempfile::tempdir().unwrap();
    let (session, _) =
        session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
    let target = dir.path().join("signed.pdf");
    for fingerprint in [
        certificate_sha256("p384.p12"),
        "not-a-fingerprint".to_string(),
        certificate_sha256("rsa.p12").to_uppercase(),
    ] {
        match sign(&app, &session, &keychain, fingerprint.clone(), &target).await {
            Err(error) => assert_eq!(error.code, "SIGNATURE_SIGNER_NOT_FOUND", "{fingerprint}"),
            other => panic!("{fingerprint}: expected a refusal, got {other:?}"),
        }
    }
    assert!(!target.exists());
    shutdown(&app).await;
}
