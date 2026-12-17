//! NATIVE_PLATFORM: PAdES B-B signing (Prompt 11 G3) through the real chain: session store,
//! real job worker processes, real PDFium, real cryptography with TEST ONLY credentials.
//! Nothing is mocked except the seams of `signing-test-support` (phase hooks, a crashing
//! finalization worker, a generation drift).
//!
//! The suite runs where a PDFium runtime ships (docs/engineering/platform-support.json).

#![cfg(feature = "signing-test-support")]

mod signature_support;

#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "windows", target_arch = "x86_64"),
))]
mod pdfium_runtime_targets {
    use super::signature_support;

    use parking_lot::{Mutex, RwLock};
    use preview_alternative_lib::document_session::{
        self, DocumentSessionError, SessionJobCleanupOutcome, SessionJobOutcome,
    };
    use preview_alternative_lib::pdf_engine::render_service::RenderService;
    use preview_alternative_lib::pdf_engine::subprocess_manager::{
        PdfiumWorkerBroker, WorkerLauncher,
    };
    use preview_alternative_lib::signature_signing::publication::{
        self, PadesSigningReport, SigningTestPhase, SigningTestSupport,
    };
    use preview_alternative_lib::signature_verification::inspect::inspect_signatures;
    use preview_alternative_lib::signature_verification::*;
    use preview_alternative_lib::signing_broker::Password;
    use preview_alternative_lib::{
        ActiveRenderTasks, ActiveSearchId, PasswordCache, SearchCache, TextLayoutCache,
    };
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;
    use std::time::Duration;
    use tauri::Manager;

    const PASS: &str = "TEST-ONLY-pass";
    static SUITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    type TestApp = tauri::App<tauri::test::MockRuntime>;

    thread_local! {
        static TEST_APPS: std::cell::RefCell<Vec<Rc<TestApp>>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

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

    fn digest(path: &Path) -> String {
        preview_alternative_lib::hex_lower(Sha256::digest(std::fs::read(path).unwrap()))
    }

    fn app() -> Rc<TestApp> {
        let broker = PdfiumWorkerBroker::with_launcher(Ok(WorkerLauncher::for_test(
            PathBuf::from(env!("CARGO_BIN_EXE_preview-alternative")),
            vec![OsString::from("--run-worker")],
        )));
        let password_cache = Arc::new(Mutex::new(HashMap::new()));
        let store =
            document_session::DocumentSessionStore::initialize_with_password_cache_and_broker(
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
        let app = Rc::new(app);
        TEST_APPS.with(|apps| apps.borrow_mut().push(Rc::clone(&app)));
        app
    }

    /// Shuts every app of the test down (the worker must not outlive the runtime), then
    /// re-raises a panic of the body.
    async fn with_worker_shutdown(body: impl std::future::Future<Output = ()>) {
        use futures_util::FutureExt as _;
        let _suite = SUITE.lock().await;
        let outcome = std::panic::AssertUnwindSafe(body).catch_unwind().await;
        let apps = TEST_APPS.with(|apps| std::mem::take(&mut *apps.borrow_mut()));
        for app in apps {
            let store = app.state::<document_session::DocumentSessionStore>();
            let _ = within(
                "shutdown_all_resources",
                store.shutdown_all_resources(&app.state(), &app.state()),
            )
            .await;
        }
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    async fn within<T>(phase: &str, future: impl std::future::Future<Output = T>) -> T {
        match tokio::time::timeout(Duration::from_secs(240), future).await {
            Ok(value) => value,
            Err(_) => panic!("HANG: {phase} did not return within 240 s"),
        }
    }

    async fn activate(
        app: &TestApp,
        session_id: String,
    ) -> document_session::DocumentSessionSnapshot {
        let prepared = within(
            "prepare_candidate_activation",
            document_session::prepare_candidate_activation(session_id, None, None, app.state()),
        )
        .await
        .unwrap();
        within(
            "commit_candidate_activation",
            document_session::commit_candidate_activation(
                prepared.activation_token,
                app.state(),
                app.state(),
                app.state(),
                app.state(),
            ),
        )
        .await
        .unwrap()
        .snapshot
    }

    /// Copies `source` into `dir` (the user's file) and opens it as the active session.
    async fn session_for(
        app: &TestApp,
        source: &Path,
        dir: &Path,
    ) -> (document_session::DocumentSessionSnapshot, PathBuf) {
        let user_file = dir.join("input.pdf");
        std::fs::copy(source, &user_file).unwrap();
        let opened = within(
            "open_document_session",
            document_session::open_document_session(
                user_file.to_string_lossy().into_owned(),
                app.state(),
            ),
        )
        .await
        .unwrap();
        (activate(app, opened.session_id).await, user_file)
    }

    async fn current(
        app: &TestApp,
        session: &document_session::DocumentSessionSnapshot,
    ) -> document_session::DocumentSessionSnapshot {
        document_session::get_document_session_snapshot(session.id.clone(), app.state())
            .await
            .unwrap()
    }

    #[allow(clippy::too_many_arguments)]
    async fn sign(
        app: &TestApp,
        session: &document_session::DocumentSessionSnapshot,
        p12: &str,
        password: &str,
        target: &Path,
        support: SigningTestSupport,
    ) -> Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError> {
        within(
            "create_session_pades_signature",
            publication::create_session_pades_signature_with_test_support(
                uuid::Uuid::new_v4().to_string(),
                session.id.clone(),
                session.content_generation,
                signing_fixture(p12).to_string_lossy().into_owned(),
                Password::new(password.to_string()),
                target.to_string_lossy().into_owned(),
                &app.state::<document_session::DocumentSessionStore>(),
                Arc::new(support),
            ),
        )
        .await
    }

    fn completed(
        outcome: Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError>,
    ) -> PadesSigningReport {
        match outcome {
            Ok(SessionJobOutcome::Completed { value, cleanup, .. }) => {
                assert!(matches!(cleanup, SessionJobCleanupOutcome::Cleaned));
                value
            }
            other => panic!("expected a published signature, got {other:?}"),
        }
    }

    /// A typed job failure with the job directory cleaned.
    fn job_failed(
        outcome: Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError>,
        code: &str,
    ) -> String {
        match outcome {
            Ok(SessionJobOutcome::Failed { error, cleanup, .. }) => {
                assert_eq!(error.code, code, "{error:?}");
                assert!(matches!(cleanup, SessionJobCleanupOutcome::Cleaned));
                error.message
            }
            other => panic!("expected typed failure {code}, got {other:?}"),
        }
    }

    /// A failure before the job starts (identity, preflight, broker admission).
    fn refused(
        outcome: Result<SessionJobOutcome<PadesSigningReport>, DocumentSessionError>,
        code: &str,
    ) -> String {
        match outcome {
            Err(error) => {
                assert_eq!(error.code, code, "{error:?}");
                error.message
            }
            other => panic!("expected refusal {code}, got {other:?}"),
        }
    }

    fn verify(path: &Path) -> PdfSignatureVerificationReport {
        let report = inspect_signatures(path, None, "verify", 1)
            .unwrap_or_else(|(code, message)| panic!("{code} {message}"));
        validate_report(&report, "verify", 1).unwrap();
        report
    }

    fn assert_valid_bb(signature: &PdfSignatureReport, algorithm: &str, digest: &str) {
        assert_eq!(
            signature.byte_range_status,
            ByteRangeStatus::Valid,
            "{signature:#?}"
        );
        assert_eq!(
            signature.cryptographic_integrity,
            CryptographicIntegrityStatus::Valid,
            "{signature:#?}"
        );
        assert_eq!(signature.signature_algorithm.as_deref(), Some(algorithm));
        assert_eq!(signature.digest_algorithm.as_deref(), Some(digest));
        assert_eq!(signature.sub_filter.as_deref(), Some("ETSI.CAdES.detached"));
        assert_eq!(signature.pades_detected_level, PadesLevel::PadesBB);
        assert_eq!(signature.pades_validated_level, PadesLevel::None);
        assert_eq!(signature.trust_status, TrustChainStatus::NotChecked);
        assert_eq!(signature.signer_certificate, CertificateMatch::Found);
        assert!(signature.claimed_signing_time.cms_signing_time.is_none());
        assert!(signature.claimed_signing_time.pdf_m.is_some());
    }

    /// §6.6: the session and the user's file are byte-for-byte and generation-for-generation
    /// what they were.
    async fn assert_session_untouched(
        app: &TestApp,
        before: &document_session::DocumentSessionSnapshot,
        user_file: &Path,
        user_digest: &str,
    ) {
        let after = current(app, before).await;
        assert_eq!(after.content_generation, before.content_generation);
        assert_eq!(after.state_revision, before.state_revision);
        assert_eq!(after.dirty, before.dirty);
        assert_eq!(after.undo_operation, before.undo_operation);
        assert_eq!(digest(user_file), user_digest);
    }

    /// `(session dir, jobs dir)` of `session_id`: `<temp>/instance-*/sessions/session-<id>`
    /// and its instance's `jobs`.
    fn private_dirs(temp_root: &Path, session_id: &str) -> (PathBuf, PathBuf) {
        let wanted = format!("session-{session_id}");
        for instance in std::fs::read_dir(temp_root).unwrap().flatten() {
            let session_dir = instance.path().join("sessions").join(&wanted);
            if session_dir.is_dir() {
                return (session_dir, instance.path().join("jobs"));
            }
        }
        panic!("no session directory for {session_id} under {temp_root:?}");
    }

    fn files_under(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    out.extend(files_under(&path));
                } else {
                    out.push(path);
                }
            }
        }
        out
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn unsigned_documents_are_signed_and_verify_with_every_algorithm() {
        with_worker_shutdown(async {
            for (p12, algorithm, digest_name) in [
                ("rsa.p12", "RSA-PKCS1v15-2048", "SHA-256"),
                ("p256.p12", "ECDSA-P256", "SHA-256"),
                ("p384.p12", "ECDSA-P384", "SHA-384"),
            ] {
                let app = app();
                let dir = tempfile::tempdir().unwrap();
                let (session, user_file) =
                    session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
                let user_digest = digest(&user_file);
                let target = dir.path().join("signed.pdf");
                let report = completed(
                    sign(
                        &app,
                        &session,
                        p12,
                        PASS,
                        &target,
                        SigningTestSupport::default(),
                    )
                    .await,
                );
                assert_eq!(report.signature_algorithm, algorithm);
                assert_eq!(report.digest_algorithm, digest_name);
                assert_eq!(report.field_name, "Signature1");
                assert_eq!(report.preserved_signature_count, 0);
                assert_eq!(report.trust_status, TrustChainStatus::NotChecked);
                assert!(!report.certificate.trust_evaluated);
                assert_eq!(report.published_digest, digest(&target));
                // Append-only over the user's bytes.
                let signed = std::fs::read(&target).unwrap();
                assert!(signed.starts_with(&std::fs::read(&user_file).unwrap()));
                // Reopened from disk by the G2 verifier, outside the chain.
                let verified = verify(&target);
                assert_eq!(verified.total_signatures, 1, "{p12}");
                assert_valid_bb(&verified.signatures[0], algorithm, digest_name);
                assert_eq!(
                    verified.signatures[0].claimed_signing_time.pdf_m.as_deref(),
                    Some(report.signing_time_pdf.as_str())
                );
                assert_session_untouched(&app, &session, &user_file, &user_digest).await;
            }
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_second_signature_preserves_the_first() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, _) = session_for(
                &app,
                &signature_fixture("sig-09-rsa-pkcs1-sha256.pdf"),
                dir.path(),
            )
            .await;
            let before = verify(&signature_fixture("sig-09-rsa-pkcs1-sha256.pdf"));
            let first_target = dir.path().join("signed-once.pdf");
            let report = completed(
                sign(
                    &app,
                    &session,
                    "p256.p12",
                    PASS,
                    &first_target,
                    SigningTestSupport::default(),
                )
                .await,
            );
            assert_eq!(report.preserved_signature_count, 1);
            assert_eq!(report.field_name, "Signature2", "Signature1 is taken");

            // The signed output opened as a new session and signed again.
            let second_app = self::app();
            let second_dir = tempfile::tempdir().unwrap();
            let (second, _) = session_for(&second_app, &first_target, second_dir.path()).await;
            let second_target = second_dir.path().join("signed-twice.pdf");
            let report = completed(
                sign(
                    &second_app,
                    &second,
                    "rsa.p12",
                    PASS,
                    &second_target,
                    SigningTestSupport::default(),
                )
                .await,
            );
            assert_eq!(report.preserved_signature_count, 2);
            let after = verify(&second_target);
            assert_eq!(after.total_signatures, 3);
            let original = &before.signatures[0];
            let kept = after
                .signatures
                .iter()
                .find(|signature| signature.signature_id == original.signature_id)
                .expect("the first signature is still there");
            assert_eq!(
                kept.cryptographic_integrity,
                CryptographicIntegrityStatus::Valid
            );
            assert_eq!(kept.byte_range, original.byte_range);
            assert!(after
                .signatures
                .iter()
                .all(|signature| signature.cryptographic_integrity
                    == CryptographicIntegrityStatus::Valid));
        })
        .await;
    }

    /// A certified document (DocMDP) generated with the TEST ONLY G2 writer.
    fn certified(permission: u8) -> Vec<u8> {
        use signature_support::*;
        let signers = signers();
        let mut base = Base::new(Layout::Signed);
        base.signature_extra = format!(
            " /Reference [<< /Type /SigRef /TransformMethod /DocMDP /TransformParams << /Type /TransformParams /P {permission} /V /1.2 >> >>]"
        );
        base.catalog_extra = " /Perms << /DocMDP 5 0 R >>".into();
        let mut pdf = base.build();
        let spec = CmsSpec::new(signers.rsa.clone(), signers.rsa_certificate.clone());
        sign_last(&mut pdf.bytes, |covered| build_cms(&spec, covered));
        pdf.bytes
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn docmdp_p1_is_refused_and_p2_accepts_an_approval_signature() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, user_file) =
                session_for(&app, &signature_fixture("sig-39-docmdp-p1.pdf"), dir.path()).await;
            let user_digest = digest(&user_file);
            let target = dir.path().join("refused.pdf");
            job_failed(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target,
                    SigningTestSupport::default(),
                )
                .await,
                "SIGNATURE_PERMISSION_DENIED",
            );
            assert!(!target.exists());
            assert_session_untouched(&app, &session, &user_file, &user_digest).await;

            let p2_app = self::app();
            let p2_dir = tempfile::tempdir().unwrap();
            let p2_source = p2_dir.path().join("docmdp-p2-source.pdf");
            std::fs::write(&p2_source, certified(2)).unwrap();
            let (session, _) = session_for(&p2_app, &p2_source, p2_dir.path()).await;
            let target = p2_dir.path().join("approved.pdf");
            completed(
                sign(
                    &p2_app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target,
                    SigningTestSupport::default(),
                )
                .await,
            );
            let after = verify(&target);
            assert_eq!(after.total_signatures, 2);
            assert_eq!(
                after.certification_permission,
                Some(CertificationPermission::FormFillAndSigningPermitted)
            );
            assert!(after.signatures.iter().all(|signature| {
                signature.cryptographic_integrity == CryptographicIntegrityStatus::Valid
            }));
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn encrypted_input_is_refused() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let user_file = dir.path().join("input.pdf");
            std::fs::copy(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("tests")
                    .join("fixtures")
                    .join("pdf")
                    .join("encrypted.pdf"),
                &user_file,
            )
            .unwrap();
            let opened = document_session::open_document_session(
                user_file.to_string_lossy().into_owned(),
                app.state(),
            )
            .await
            .unwrap();
            document_session::authenticate_document_session(
                opened.session_id.clone(),
                "fixture-password".to_string(),
                app.state(),
                app.state(),
            )
            .await
            .unwrap();
            let session = activate(&app, opened.session_id).await;
            let target = dir.path().join("signed.pdf");
            job_failed(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target,
                    SigningTestSupport::default(),
                )
                .await,
                "SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED",
            );
            assert!(!target.exists());

            // Class 46 reinforcement: owner-password-only PDF (empty user password, opens without
            // prompt) must also be refused fail-closed with SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED.
            let owner_app = self::app();
            let owner_dir = tempfile::tempdir().unwrap();
            let owner_src = owner_dir.path().join("owner-only.pdf");
            {
                use lopdf::{
                    dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions,
                    Stream,
                };
                let mut doc = Document::with_version("1.7");
                let pages_id = doc.new_object_id();
                let content_id = doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));
                let page_id = doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                    "Contents" => content_id,
                });
                doc.objects.insert(
                    pages_id,
                    Object::Dictionary(dictionary! {
                        "Type" => "Pages",
                        "Kids" => vec![page_id.into()],
                        "Count" => 1,
                    }),
                );
                let catalog_id = doc.add_object(dictionary! {
                    "Type" => "Catalog",
                    "Pages" => pages_id,
                });
                doc.trailer.set("Root", catalog_id);
                doc.trailer.set(
                    "ID",
                    Object::Array(vec![
                        Object::string_literal("owner-only-class46"),
                        Object::string_literal("owner-only-class46"),
                    ]),
                );
                let state = EncryptionState::try_from(EncryptionVersion::V2 {
                    document: &doc,
                    owner_password: "owner-only-password",
                    user_password: "",
                    key_length: 128,
                    permissions: Permissions::PRINTABLE,
                })
                .unwrap();
                doc.encrypt(&state).unwrap();
                let mut bytes = Vec::new();
                doc.save_to(&mut bytes).unwrap();
                std::fs::write(&owner_src, bytes).unwrap();
            }
            let (owner_session, _) = session_for(&owner_app, &owner_src, owner_dir.path()).await;
            let owner_target = owner_dir.path().join("signed-owner.pdf");
            job_failed(
                sign(
                    &owner_app,
                    &owner_session,
                    "rsa.p12",
                    PASS,
                    &owner_target,
                    SigningTestSupport::default(),
                )
                .await,
                "SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED",
            );
            assert!(!owner_target.exists());
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn bad_credentials_are_refused_before_any_job_starts() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, user_file) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let user_digest = digest(&user_file);
            let target = dir.path().join("signed.pdf");
            for (p12, password, code) in [
                (
                    "rsa-legacy.p12",
                    PASS,
                    "SIGNATURE_PKCS12_LEGACY_UNSUPPORTED",
                ),
                (
                    "rsa.p12",
                    "TEST-ONLY-wrong",
                    "SIGNATURE_PKCS12_PASSWORD_INVALID",
                ),
                (
                    "key-without-matching-certificate.p12",
                    PASS,
                    "SIGNATURE_KEY_CERT_MISMATCH",
                ),
                ("expired.p12", PASS, "SIGNATURE_CERTIFICATE_NOT_VALID_NOW"),
                ("certsign-only.p12", PASS, "SIGNATURE_CERTIFICATE_KEY_USAGE"),
                ("weak-rsa1024.p12", PASS, "SIGNATURE_ALGORITHM_FORBIDDEN"),
            ] {
                let message = refused(
                    sign(
                        &app,
                        &session,
                        p12,
                        password,
                        &target,
                        SigningTestSupport::default(),
                    )
                    .await,
                    code,
                );
                assert!(!message.contains(password), "{p12}: password in message");
            }
            assert!(!target.exists());
            assert_session_untouched(&app, &session, &user_file, &user_digest).await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn protected_targets_are_refused() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, user_file) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let user_digest = digest(&user_file);
            refused(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &user_file,
                    SigningTestSupport::default(),
                )
                .await,
                "SIGNATURE_TARGET_PROTECTED_PATH",
            );
            let store = app.state::<document_session::DocumentSessionStore>();
            let (session_dir, jobs) = private_dirs(&store.temp_root, &session.id);
            let working = session_dir.join("working.pdf");
            let working_digest = digest(&working);
            for target in [
                working.clone(),
                session_dir.join("signed.pdf"),
                jobs.join("signed.pdf"),
            ] {
                refused(
                    sign(
                        &app,
                        &session,
                        "rsa.p12",
                        PASS,
                        &target,
                        SigningTestSupport::default(),
                    )
                    .await,
                    "SIGNATURE_TARGET_PROTECTED_PATH",
                );
            }
            assert_eq!(digest(&working), working_digest);
            assert_eq!(digest(&user_file), user_digest);
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_small_placeholder_is_resized_once() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, _) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let target = dir.path().join("signed.pdf");
            let report = completed(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target,
                    SigningTestSupport {
                        initial_placeholder_bytes: Some(1024),
                        ..Default::default()
                    },
                )
                .await,
            );
            assert!(report.placeholder_resized);
            assert!(report.placeholder_bytes > 1024);
            assert_valid_bb(
                &verify(&target).signatures[0],
                "RSA-PKCS1v15-2048",
                "SHA-256",
            );
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_broker_refuses_replays_foreign_nonces_late_nonces_and_bad_ranges() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, user_file) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let user_digest = digest(&user_file);
            let target = dir.path().join("signed.pdf");
            type Hook = Arc<
                dyn Fn(&mut preview_alternative_lib::signature_signing::PreparedSignature)
                    + Send
                    + Sync,
            >;
            let cases: Vec<(&str, Hook, &str)> = vec![
                (
                    "foreign nonce",
                    Arc::new(|prepared| prepared.nonce = "00".repeat(32)),
                    "SIGNATURE_NONCE_REPLAY",
                ),
                (
                    "range not to end of file",
                    Arc::new(|prepared| prepared.byte_range[3] -= 1),
                    "SIGNATURE_BYTE_RANGE_INVALID",
                ),
                (
                    "range inside the snapshot",
                    Arc::new(|prepared| {
                        let [_, b, c, d] = prepared.byte_range;
                        prepared.byte_range = [0, 10, 10 + (c - b), d + (b - 10)];
                    }),
                    "SIGNATURE_BYTE_RANGE_INVALID",
                ),
                (
                    "staged file swapped",
                    Arc::new(|prepared| {
                        prepared.staged_name =
                            "signing-staged-00000000000000000000000000000000.pdf".into()
                    }),
                    "SIGNATURE_PROTOCOL_ERROR",
                ),
            ];
            for (label, hook, code) in cases {
                let support = SigningTestSupport {
                    prepared_hook: Some(hook),
                    ..Default::default()
                };
                job_failed(
                    sign(&app, &session, "rsa.p12", PASS, &target, support).await,
                    code,
                );
                assert!(!target.exists(), "{label}");
            }
            // Replay: the same nonce presented twice in one operation.
            let support = SigningTestSupport {
                nonce_ttl: Some(Duration::ZERO),
                ..Default::default()
            };
            job_failed(
                sign(&app, &session, "rsa.p12", PASS, &target, support).await,
                "SIGNATURE_JOB_EXPIRED",
            );
            assert!(!target.exists());
            assert_session_untouched(&app, &session, &user_file, &user_digest).await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn one_signing_operation_per_session() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, _) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let slot = preview_alternative_lib::signing_broker::session::broker()
                .acquire(&session.id, "another-job")
                .unwrap();
            let target = dir.path().join("signed.pdf");
            refused(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target,
                    SigningTestSupport::default(),
                )
                .await,
                "SIGNATURE_SIGNING_IN_PROGRESS",
            );
            drop(slot);
            completed(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target,
                    SigningTestSupport::default(),
                )
                .await,
            );
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_generation_change_before_publication_publishes_nothing() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, user_file) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let user_digest = digest(&user_file);
            let target = dir.path().join("signed.pdf");
            job_failed(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target,
                    SigningTestSupport {
                        drift_generation_before_publication: true,
                        ..Default::default()
                    },
                )
                .await,
                "SIGNATURE_SOURCE_CHANGED",
            );
            assert!(!target.exists());
            assert_eq!(digest(&user_file), user_digest);
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_mutation_waits_for_the_signing_job_and_does_not_change_its_result() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, _) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let target = dir.path().join("signed.pdf");
            let (reached_tx, reached_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let release_rx = std::sync::Mutex::new(release_rx);
            let support = SigningTestSupport {
                phase_hook: Some(Arc::new(move |phase, _| {
                    if phase == SigningTestPhase::AfterBrokerSign {
                        let _ = reached_tx.send(());
                        let _ = release_rx
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(60));
                    }
                })),
                ..Default::default()
            };
            let store = app.state::<document_session::DocumentSessionStore>();
            let signing = publication::create_session_pades_signature_with_test_support(
                uuid::Uuid::new_v4().to_string(),
                session.id.clone(),
                session.content_generation,
                signing_fixture("rsa.p12").to_string_lossy().into_owned(),
                Password::new(PASS.into()),
                target.to_string_lossy().into_owned(),
                &store,
                Arc::new(support),
            );
            let rotate = async {
                tokio::task::spawn_blocking(move || {
                    reached_rx.recv_timeout(Duration::from_secs(120)).unwrap()
                })
                .await
                .unwrap();
                let rotation = document_session::rotate_session_page(
                    session.id.clone(),
                    session.content_generation,
                    0,
                    90,
                    app.state(),
                    app.state(),
                );
                // The rotation needs the operation write lease: it cannot finish while the
                // signing job holds the read lease.
                let blocked = tokio::time::timeout(Duration::from_millis(500), rotation).await;
                assert!(blocked.is_err(), "a mutation ran during the signing job");
                release_tx.send(()).unwrap();
            };
            let (outcome, ()) = tokio::join!(signing, rotate);
            let report = completed(outcome);
            assert_eq!(report.published_digest, digest(&target));
            let verified = verify(&target);
            assert_valid_bb(&verified.signatures[0], "RSA-PKCS1v15-2048", "SHA-256");
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancellation_and_worker_crash_clean_up_and_publish_nothing() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, user_file) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let user_digest = digest(&user_file);
            let target = dir.path().join("signed.pdf");
            let store = app.state::<document_session::DocumentSessionStore>();
            let jobs_root = store.temp_root.clone();

            // Worker crash in finalization.
            job_failed(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target,
                    SigningTestSupport {
                        finalize_crash: true,
                        ..Default::default()
                    },
                )
                .await,
                "SESSION_JOB_WORKER_CRASHED",
            );
            assert!(!target.exists());

            // User cancellation after preparation.
            let job_id = uuid::Uuid::new_v4().to_string();
            let cancel_job = job_id.clone();
            let cancel_session = session.id.clone();
            let handle = tokio::runtime::Handle::current();
            let app_for_cancel = Rc::clone(&app);
            let (cancel_tx, cancel_rx) = std::sync::mpsc::channel::<()>();
            let support = SigningTestSupport {
                phase_hook: Some(Arc::new(move |phase, _| {
                    if phase == SigningTestPhase::AfterPrepare {
                        let _ = cancel_tx.send(());
                        std::thread::sleep(Duration::from_millis(300));
                    }
                })),
                ..Default::default()
            };
            let signing = publication::create_session_pades_signature_with_test_support(
                job_id,
                session.id.clone(),
                session.content_generation,
                signing_fixture("rsa.p12").to_string_lossy().into_owned(),
                Password::new(PASS.into()),
                target.to_string_lossy().into_owned(),
                &store,
                Arc::new(support),
            );
            let cancel = async {
                tokio::task::spawn_blocking(move || {
                    cancel_rx.recv_timeout(Duration::from_secs(120)).unwrap()
                })
                .await
                .unwrap();
                document_session::cancel_session_job(
                    cancel_session,
                    cancel_job,
                    app_for_cancel.state(),
                )
                .await
                .unwrap();
            };
            let _ = handle;
            let (outcome, ()) = tokio::join!(signing, cancel);
            match outcome {
                Ok(SessionJobOutcome::Cancelled { cleanup, .. }) => {
                    assert!(matches!(cleanup, SessionJobCleanupOutcome::Cleaned));
                }
                other => panic!("expected a cancelled job, got {other:?}"),
            }
            assert!(!target.exists());
            // No staged or final file survives anywhere under the jobs root.
            let leftovers: Vec<_> = files_under(&jobs_root)
                .into_iter()
                .filter(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("signing-"))
                })
                .collect();
            assert!(leftovers.is_empty(), "{leftovers:?}");
            assert_session_untouched(&app, &session, &user_file, &user_digest).await;
        })
        .await;
    }

    /// Captures every tracing event of this test binary.
    #[derive(Clone, Default)]
    struct Captured(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty()
            && haystack
                .windows(needle.len())
                .any(|window| window == needle)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn no_secret_reaches_job_files_requests_logs_or_errors() {
        let captured = Captured::default();
        let writer = captured.clone();
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .try_init();
        with_worker_shutdown(async {
            let p12 = std::fs::read(signing_fixture("unicode.p12")).unwrap();
            let password = "TEST-ONLY-şifre-✓";
            let key = preview_alternative_lib::signing_broker::private_key_der_for_leak_test(
                &p12, password,
            )
            .unwrap();
            let utf16: Vec<u8> = password.encode_utf16().flat_map(u16::to_be_bytes).collect();
            let secrets: Vec<(&str, Vec<u8>)> = vec![
                ("password utf-8", password.as_bytes().to_vec()),
                ("password utf-16", utf16),
                ("private key der", key.clone()),
                (
                    "private key hex",
                    preview_alternative_lib::hex_lower(&key).into_bytes(),
                ),
                ("pkcs12 bytes", p12.get(..64).unwrap().to_vec()),
            ];
            let seen = Arc::new(std::sync::Mutex::new(Vec::<(String, Vec<u8>)>::new()));
            let seen_hook = Arc::clone(&seen);
            let support = SigningTestSupport {
                phase_hook: Some(Arc::new(move |phase, dir| {
                    for path in files_under(dir) {
                        if let Ok(bytes) = std::fs::read(&path) {
                            seen_hook
                                .lock()
                                .unwrap()
                                .push((format!("{phase:?} {path:?}"), bytes));
                        }
                    }
                })),
                ..Default::default()
            };
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, _) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let target = dir.path().join("signed.pdf");
            completed(sign(&app, &session, "unicode.p12", password, &target, support).await);
            // A failing run too: its error message must not carry the password.
            let message = refused(
                sign(
                    &app,
                    &session,
                    "unicode.p12",
                    "TEST-ONLY-şifre-x",
                    &target,
                    SigningTestSupport::default(),
                )
                .await,
                "SIGNATURE_PKCS12_PASSWORD_INVALID",
            );
            let seen = seen.lock().unwrap();
            let request_files = seen
                .iter()
                .filter(|(name, _)| name.contains("worker-request-"))
                .count();
            assert_eq!(
                request_files, 0,
                "worker requests must travel over stdin, never persisted to disk"
            );
            let response_files = seen
                .iter()
                .filter(|(name, _)| name.contains("worker-response-"))
                .count();
            assert!(response_files > 0, "the scan saw the worker responses");
            for (label, secret) in &secrets {
                for (name, bytes) in seen.iter() {
                    assert!(!contains(bytes, secret), "{label} found in {name}");
                }
                assert!(
                    !contains(&std::fs::read(&target).unwrap(), secret),
                    "{label} in output"
                );
                assert!(!contains(message.as_bytes(), secret), "{label} in error");
            }
            let log = captured.0.lock().unwrap().clone();
            for (label, secret) in &secrets {
                assert!(!contains(&log, secret), "{label} in logs");
            }
        })
        .await;
    }

    /// External check (Gate 1 §H): OpenSSL verifies the CMS of a signed output against the
    /// ByteRange bytes and the TEST ONLY chain. Needs `openssl` (set `OPENSSL`); run with
    /// `--ignored`. It is not part of the default run, so a missing OpenSSL is never a pass.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs an OpenSSL binary; run explicitly with --ignored"]
    async fn openssl_cms_verify_accepts_every_signed_output() {
        with_worker_shutdown(async {
            let openssl = std::env::var("OPENSSL").unwrap_or_else(|_| "openssl".into());
            for p12 in ["rsa.p12", "p256.p12", "p384.p12"] {
                let app = app();
                let dir = tempfile::tempdir().unwrap();
                let (session, _) =
                    session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
                let target = dir.path().join("signed.pdf");
                let report = completed(
                    sign(
                        &app,
                        &session,
                        p12,
                        PASS,
                        &target,
                        SigningTestSupport::default(),
                    )
                    .await,
                );
                let bytes = std::fs::read(&target).unwrap();
                let [_, b, c, _] = report.byte_range.map(|value| value as usize);
                let mut content = bytes[..b].to_vec();
                content.extend_from_slice(&bytes[c..]);
                let hex = std::str::from_utf8(&bytes[b + 1..c - 1]).unwrap();
                let mut cms: Vec<u8> = (0..hex.len() / 2)
                    .map(|index| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap())
                    .collect();
                // DER length of the outer SEQUENCE: 0x30 0x82 hi lo.
                assert_eq!(cms[0], 0x30);
                assert_eq!(cms[1], 0x82);
                let length = 4 + ((cms[2] as usize) << 8 | cms[3] as usize);
                cms.truncate(length);
                std::fs::write(dir.path().join("content.bin"), &content).unwrap();
                std::fs::write(dir.path().join("signature.der"), &cms).unwrap();
                let output = std::process::Command::new(&openssl)
                    .args([
                        "cms", "-verify", "-binary", "-inform", "DER", "-purpose", "any",
                    ])
                    .arg("-in")
                    .arg(dir.path().join("signature.der"))
                    .arg("-content")
                    .arg(dir.path().join("content.bin"))
                    .arg("-CAfile")
                    .arg(signing_fixture("TEST-ONLY-root-ca.crt"))
                    .arg("-out")
                    .arg(dir.path().join("verified.bin"))
                    .output()
                    .expect("openssl could not be started");
                let stderr = String::from_utf8_lossy(&output.stderr);
                assert!(output.status.success(), "{p12}: {stderr}");
                assert!(
                    stderr.contains("Verification successful"),
                    "{p12}: {stderr}"
                );
            }
        })
        .await;
    }
}
