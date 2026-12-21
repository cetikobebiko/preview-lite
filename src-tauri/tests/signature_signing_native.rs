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
        assert_ne!(signature.trust_status, TrustChainStatus::Trusted);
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
                assert_ne!(report.trust_status, TrustChainStatus::Trusted);
                assert_eq!(report.pades_level, PadesLevel::PadesBB);
                assert!(report.timestamp_gen_time.is_none());
                assert!(!report.dss_embedded);
                assert!(!report.archive_timestamp_embedded);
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

    // ---------------------------------------------------------------------------------------
    // Prompt 11 G4 & G5: Native end-to-end trust evaluation, fail-closed no-silent-downgrade,
    // PAdES B-T / B-LT / B-LTA signing, and `enable_session_pades_ltv` with local loopback
    // mock RFC 3161 TSA + RFC 6960 OCSP servers.
    // ---------------------------------------------------------------------------------------

    use preview_alternative_lib::signature_signing;

    fn encode_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = value.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len <= 0xff {
            out.push(0x81);
            out.push(len as u8);
        } else if len <= 0xffff {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xff) as u8);
        } else {
            out.push(0x83);
            out.push((len >> 16) as u8);
            out.push(((len >> 8) & 0xff) as u8);
            out.push((len & 0xff) as u8);
        }
        out.extend_from_slice(value);
        out
    }

    #[derive(Clone)]
    struct TestP256Key {
        scalar: p256::Scalar,
    }

    impl TestP256Key {
        fn deterministic(label: &str) -> Self {
            use p256::elliptic_curve::ops::Reduce;
            use sha2::Digest as _;
            let digest = sha2::Sha256::digest(format!("G4G5-NATIVE-P256:{label}").as_bytes());
            let uint = p256::U256::from_be_slice(&digest);
            let scalar = <p256::Scalar as Reduce<p256::U256>>::reduce(&uint);
            Self { scalar }
        }

        fn pubkey_uncompressed(&self) -> Vec<u8> {
            use p256::elliptic_curve::sec1::ToSec1Point as _;
            let pt = (p256::ProjectivePoint::GENERATOR * self.scalar).to_affine();
            pt.to_sec1_point(false).as_bytes().to_vec()
        }

        fn spki(&self) -> spki::SubjectPublicKeyInfoOwned {
            use der::{Decode as _, Encode as _};
            let sec1 = self.pubkey_uncompressed();
            spki::SubjectPublicKeyInfoOwned {
                algorithm: spki::AlgorithmIdentifierOwned {
                    oid: const_oid::ObjectIdentifier::new_unwrap("1.2.840.10045.2.1"),
                    parameters: Some(
                        der::asn1::Any::from_der(
                            &const_oid::ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7")
                                .to_der()
                                .unwrap(),
                        )
                        .unwrap(),
                    ),
                },
                subject_public_key: der::asn1::BitString::from_bytes(&sec1).unwrap(),
            }
        }

        fn sig_alg(&self) -> spki::AlgorithmIdentifierOwned {
            spki::AlgorithmIdentifierOwned {
                oid: const_oid::ObjectIdentifier::new_unwrap("1.2.840.10045.4.3.2"),
                parameters: None,
            }
        }

        fn sign_bytes(&self, msg: &[u8]) -> Vec<u8> {
            use der::Encode as _;
            use p256::elliptic_curve::ops::Reduce;
            use p256::elliptic_curve::sec1::ToSec1Point as _;
            use sha2::Digest as _;

            let digest = sha2::Sha256::digest(msg);
            let z =
                <p256::Scalar as Reduce<p256::U256>>::reduce(&p256::U256::from_be_slice(&digest));
            let mut k_in = b"det-k-g4g5".to_vec();
            k_in.extend_from_slice(&self.scalar.to_bytes());
            k_in.extend_from_slice(&digest);
            let k_hash = sha2::Sha256::digest(&k_in);
            let k =
                <p256::Scalar as Reduce<p256::U256>>::reduce(&p256::U256::from_be_slice(&k_hash));
            let r_pt = (p256::ProjectivePoint::GENERATOR * k)
                .to_affine()
                .to_sec1_point(false);
            let r = <p256::Scalar as Reduce<p256::U256>>::reduce(&p256::U256::from_be_slice(
                r_pt.x().unwrap().as_slice(),
            ));
            let s = k.invert().unwrap() * (z + r * self.scalar);
            let r_bytes = r.to_bytes();
            let s_bytes = s.to_bytes();
            fn trim(b: &[u8]) -> &[u8] {
                &b[b.iter().position(|&x| x != 0).unwrap_or(b.len() - 1)..]
            }
            encode_tlv(
                0x30,
                &[
                    der::asn1::Uint::new(trim(&r_bytes))
                        .unwrap()
                        .to_der()
                        .unwrap(),
                    der::asn1::Uint::new(trim(&s_bytes))
                        .unwrap()
                        .to_der()
                        .unwrap(),
                ]
                .concat(),
            )
        }

        fn pkcs8_der(&self) -> Vec<u8> {
            use der::Encode as _;
            let ec_oid = const_oid::ObjectIdentifier::new_unwrap("1.2.840.10045.2.1")
                .to_der()
                .unwrap();
            let p256_oid = const_oid::ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7")
                .to_der()
                .unwrap();
            let alg_id = encode_tlv(0x30, &[ec_oid, p256_oid.clone()].concat());
            let pub_bits = der::asn1::BitString::from_bytes(&self.pubkey_uncompressed())
                .unwrap()
                .to_der()
                .unwrap();
            let sec1_ec_key = encode_tlv(
                0x30,
                &[
                    der::asn1::Uint::new(&[1]).unwrap().to_der().unwrap(),
                    der::asn1::OctetString::new(self.scalar.to_bytes().to_vec())
                        .unwrap()
                        .to_der()
                        .unwrap(),
                    encode_tlv(0xA0, &p256_oid),
                    encode_tlv(0xA1, &pub_bits),
                ]
                .concat(),
            );
            encode_tlv(
                0x30,
                &[
                    der::asn1::Uint::new(&[0]).unwrap().to_der().unwrap(),
                    alg_id,
                    der::asn1::OctetString::new(sec1_ec_key)
                        .unwrap()
                        .to_der()
                        .unwrap(),
                ]
                .concat(),
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_x509_cert(
        subject_cn: &str,
        issuer_cn: &str,
        serial: u8,
        subject_key: &TestP256Key,
        issuer_key: &TestP256Key,
        is_ca: bool,
        eku_oid: Option<&str>,
        aia_ocsp_url: Option<&str>,
    ) -> (x509_cert::Certificate, Vec<u8>) {
        use const_oid::ObjectIdentifier;
        use der::asn1::{BitString, OctetString, Uint};
        use der::{DateTime, Decode as _, Encode as _};
        use std::str::FromStr as _;

        let subject =
            x509_cert::name::Name::from_str(&format!("CN={subject_cn},O=TEST-G4G5")).unwrap();
        let issuer =
            x509_cert::name::Name::from_str(&format!("CN={issuer_cn},O=TEST-G4G5")).unwrap();
        let not_before = x509_cert::time::Time::UtcTime(
            der::asn1::UtcTime::from_date_time(DateTime::new(2025, 1, 1, 0, 0, 0).unwrap())
                .unwrap(),
        );
        let not_after = x509_cert::time::Time::UtcTime(
            der::asn1::UtcTime::from_date_time(DateTime::new(2035, 1, 1, 0, 0, 0).unwrap())
                .unwrap(),
        );
        let mut validity_inner = not_before.to_der().unwrap();
        validity_inner.extend_from_slice(&not_after.to_der().unwrap());
        let validity_der = encode_tlv(0x30, &validity_inner);

        let mut exts = Vec::new();
        let mut push_ext = |oid_str: &str, critical: bool, value: &[u8]| {
            let mut inner = ObjectIdentifier::new_unwrap(oid_str).to_der().unwrap();
            if critical {
                inner.extend_from_slice(&[0x01, 0x01, 0xFF]);
            }
            inner.extend_from_slice(&OctetString::new(value.to_vec()).unwrap().to_der().unwrap());
            exts.push(encode_tlv(0x30, &inner));
        };

        // BasicConstraints (2.5.29.19)
        let bc_val = if is_ca {
            encode_tlv(0x30, &[0x01, 0x01, 0xFF])
        } else {
            encode_tlv(0x30, &[])
        };
        push_ext("2.5.29.19", true, &bc_val);

        // KeyUsage (2.5.29.15): CA -> keyCertSign(5) | cRLSign(6); Leaf -> digitalSignature(0)
        let ku_der = if is_ca {
            // bit 5 (0x04) | bit 6 (0x02) = 0x06, unused bits = 1
            vec![0x03, 0x02, 0x01, 0x06]
        } else {
            // bit 0 (0x80), unused bits = 7
            vec![0x03, 0x02, 0x07, 0x80]
        };
        push_ext("2.5.29.15", true, &ku_der);

        if let Some(eku) = eku_oid {
            let eku_seq = encode_tlv(0x30, &ObjectIdentifier::new_unwrap(eku).to_der().unwrap());
            push_ext("2.5.29.37", false, &eku_seq);
        }

        if let Some(ocsp_url) = aia_ocsp_url {
            let mut ad_inner = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1")
                .to_der()
                .unwrap();
            ad_inner.extend_from_slice(&encode_tlv(0x86, ocsp_url.as_bytes()));
            let ad_seq = encode_tlv(0x30, &ad_inner);
            let aia_seq = encode_tlv(0x30, &ad_seq);
            push_ext("1.3.6.1.5.5.7.1.1", false, &aia_seq);
        }

        let exts_seq = encode_tlv(0x30, &exts.concat());
        let exts_wrapped = encode_tlv(0xA3, &exts_seq);

        let mut tbs_inner = Vec::new();
        // version [0] EXPLICIT v3 (2)
        tbs_inner.extend_from_slice(&encode_tlv(
            0xA0,
            &Uint::new(&[2]).unwrap().to_der().unwrap(),
        ));
        tbs_inner.extend_from_slice(&Uint::new(&[serial]).unwrap().to_der().unwrap());
        tbs_inner.extend_from_slice(&issuer_key.sig_alg().to_der().unwrap());
        tbs_inner.extend_from_slice(&issuer.to_der().unwrap());
        tbs_inner.extend_from_slice(&validity_der);
        tbs_inner.extend_from_slice(&subject.to_der().unwrap());
        tbs_inner.extend_from_slice(&subject_key.spki().to_der().unwrap());
        tbs_inner.extend_from_slice(&exts_wrapped);
        let tbs_der = encode_tlv(0x30, &tbs_inner);

        let sig = issuer_key.sign_bytes(&tbs_der);
        let mut cert_inner = Vec::new();
        cert_inner.extend_from_slice(&tbs_der);
        cert_inner.extend_from_slice(&issuer_key.sig_alg().to_der().unwrap());
        cert_inner.extend_from_slice(&BitString::from_bytes(&sig).unwrap().to_der().unwrap());
        let cert_der = encode_tlv(0x30, &cert_inner);
        let cert = x509_cert::Certificate::from_der(&cert_der).unwrap();
        assert_eq!(
            cert.to_der().unwrap(),
            cert_der,
            "test cert must be canonical DER"
        );
        (cert, cert_der)
    }

    fn build_test_pkcs12_pbmac1(
        key: &TestP256Key,
        certs_der: &[Vec<u8>],
        password: &str,
    ) -> Vec<u8> {
        use const_oid::ObjectIdentifier;
        use der::asn1::{OctetString, Uint};
        use der::Encode as _;
        use hmac::{Hmac, KeyInit as _, Mac as _};

        let id_data = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.1");
        let key_bag = ObjectIdentifier::new_unwrap("1.2.840.113549.1.12.10.1.1");
        let cert_bag = ObjectIdentifier::new_unwrap("1.2.840.113549.1.12.10.1.3");
        let x509_cert_oid = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.22.1");
        let pbmac1_oid = ObjectIdentifier::new_unwrap("1.2.840.113549.1.5.14");
        let pbkdf2_oid = ObjectIdentifier::new_unwrap("1.2.840.113549.1.5.12");
        let hmac_sha256_oid = ObjectIdentifier::new_unwrap("1.2.840.113549.2.9");

        let mut bags = Vec::new();
        let mut kb = key_bag.to_der().unwrap();
        kb.extend_from_slice(&encode_tlv(0xA0, &key.pkcs8_der()));
        bags.push(encode_tlv(0x30, &kb));

        for cert_der in certs_der {
            let mut cb_inner = x509_cert_oid.to_der().unwrap();
            cb_inner.extend_from_slice(&encode_tlv(
                0xA0,
                &OctetString::new(cert_der.clone())
                    .unwrap()
                    .to_der()
                    .unwrap(),
            ));
            let cb_val = encode_tlv(0x30, &cb_inner);
            let mut sb = cert_bag.to_der().unwrap();
            sb.extend_from_slice(&encode_tlv(0xA0, &cb_val));
            bags.push(encode_tlv(0x30, &sb));
        }
        let safe_contents = encode_tlv(0x30, &bags.concat());
        let mut inner_ci = id_data.to_der().unwrap();
        inner_ci.extend_from_slice(&encode_tlv(
            0xA0,
            &OctetString::new(safe_contents).unwrap().to_der().unwrap(),
        ));
        let auth_safe_bytes = encode_tlv(0x30, &encode_tlv(0x30, &inner_ci));

        let mut outer_ci = id_data.to_der().unwrap();
        outer_ci.extend_from_slice(&encode_tlv(
            0xA0,
            &OctetString::new(auth_safe_bytes.clone())
                .unwrap()
                .to_der()
                .unwrap(),
        ));
        let auth_safe_ci = encode_tlv(0x30, &outer_ci);

        let salt = b"0123456789abcdef";
        let iterations: u32 = 2048;
        let mut mac_key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password.as_bytes(), salt, iterations, &mut mac_key);
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&mac_key).unwrap();
        mac.update(&auth_safe_bytes);
        let mac_digest = mac.finalize().into_bytes().to_vec();

        let prf_alg = encode_tlv(
            0x30,
            &[hmac_sha256_oid.to_der().unwrap(), vec![0x05, 0x00]].concat(),
        );
        let pbkdf2_params = encode_tlv(
            0x30,
            &[
                OctetString::new(salt.to_vec()).unwrap().to_der().unwrap(),
                Uint::new(&iterations.to_be_bytes()[2..])
                    .unwrap()
                    .to_der()
                    .unwrap(),
                Uint::new(&[32]).unwrap().to_der().unwrap(),
                prf_alg.clone(),
            ]
            .concat(),
        );
        let kdf_alg = encode_tlv(
            0x30,
            &[pbkdf2_oid.to_der().unwrap(), pbkdf2_params].concat(),
        );
        let pbmac1_params = encode_tlv(0x30, &[kdf_alg, prf_alg].concat());
        let pbmac1_alg = encode_tlv(
            0x30,
            &[pbmac1_oid.to_der().unwrap(), pbmac1_params].concat(),
        );
        let digest_info = encode_tlv(
            0x30,
            &[
                pbmac1_alg,
                OctetString::new(mac_digest).unwrap().to_der().unwrap(),
            ]
            .concat(),
        );
        let mac_data = encode_tlv(
            0x30,
            &[
                digest_info,
                OctetString::new(salt.to_vec()).unwrap().to_der().unwrap(),
            ]
            .concat(),
        );
        encode_tlv(
            0x30,
            &[
                Uint::new(&[3]).unwrap().to_der().unwrap(),
                auth_safe_ci,
                mac_data,
            ]
            .concat(),
        )
    }

    fn build_mock_tsr_for_request(
        tsq_der: &[u8],
        tsa_key: &TestP256Key,
        tsa_cert: &x509_cert::Certificate,
        gen_time: der::DateTime,
    ) -> Vec<u8> {
        use cms::cert::{CertificateChoices, IssuerAndSerialNumber};
        use cms::content_info::{CmsVersion, ContentInfo};
        use cms::signed_data::{
            CertificateSet, EncapsulatedContentInfo, SignedData, SignerIdentifier, SignerInfo,
            SignerInfos,
        };
        use const_oid::ObjectIdentifier;
        use der::asn1::{Any, GeneralizedTime, OctetString, SetOfVec, Uint};
        use der::{Decode as _, Encode as _, Reader as _, SliceReader, Tagged as _};
        use sha2::Digest as _;
        use spki::AlgorithmIdentifierOwned;
        use x509_cert::attr::Attribute;

        // Parse messageImprint + optional nonce from TimeStampReq
        let mut reader = SliceReader::new(tsq_der).unwrap();
        let (imprint_alg, imprint_hash, nonce): (
            AlgorithmIdentifierOwned,
            OctetString,
            Option<Uint>,
        ) = reader
            .sequence(|seq| -> der::Result<_> {
                let _ver: u8 = seq.decode()?;
                let (alg, hash) = seq.sequence(|mi| -> der::Result<_> {
                    let alg: AlgorithmIdentifierOwned = mi.decode()?;
                    let hash: OctetString = mi.decode()?;
                    Ok((alg, hash))
                })?;
                let mut nonce = None;
                while !seq.is_finished() {
                    let item: Any = seq.decode()?;
                    if item.tag() == der::Tag::Integer {
                        nonce = Some(Uint::from_der(&item.to_der()?)?);
                    }
                }
                Ok((alg, hash, nonce))
            })
            .unwrap();

        let policy_oid = ObjectIdentifier::new_unwrap("1.2.3.4.5.6.7.8.1");
        let id_ct_tst_info = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.16.1.4");
        let id_signed_data = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2");
        let id_content_type = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.3");
        let id_message_digest = ObjectIdentifier::new_unwrap("1.2.840.113549.1.9.4");
        let id_sha256 = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");

        let mi_der = encode_tlv(
            0x30,
            &[
                imprint_alg.to_der().unwrap(),
                imprint_hash.to_der().unwrap(),
            ]
            .concat(),
        );
        let mut tst_inner = Vec::new();
        tst_inner.extend_from_slice(&Uint::new(&[1]).unwrap().to_der().unwrap());
        tst_inner.extend_from_slice(&policy_oid.to_der().unwrap());
        tst_inner.extend_from_slice(&mi_der);
        tst_inner.extend_from_slice(&Uint::new(&[0x42]).unwrap().to_der().unwrap());
        tst_inner.extend_from_slice(&GeneralizedTime::from_date_time(gen_time).to_der().unwrap());
        if let Some(n) = nonce {
            tst_inner.extend_from_slice(&n.to_der().unwrap());
        }
        let tst_info_der = encode_tlv(0x30, &tst_inner);

        let econtent_digest = sha2::Sha256::digest(&tst_info_der).to_vec();
        let ct_attr = Attribute {
            oid: id_content_type,
            values: SetOfVec::try_from(vec![Any::encode_from(&id_ct_tst_info).unwrap()]).unwrap(),
        };
        let md_attr = Attribute {
            oid: id_message_digest,
            values: SetOfVec::try_from(vec![Any::encode_from(
                &OctetString::new(econtent_digest).unwrap(),
            )
            .unwrap()])
            .unwrap(),
        };
        let signed_attrs = SetOfVec::try_from(vec![ct_attr, md_attr]).unwrap();
        let signed_attrs_der = signed_attrs.to_der().unwrap();
        let sig_bytes = tsa_key.sign_bytes(&signed_attrs_der);

        let sha256_alg = AlgorithmIdentifierOwned {
            oid: id_sha256,
            parameters: None,
        };
        let tbs = tsa_cert.tbs_certificate();
        let signer_info = SignerInfo {
            version: CmsVersion::V1,
            sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                issuer: tbs.issuer().clone(),
                serial_number: tbs.serial_number().clone(),
            }),
            digest_alg: sha256_alg.clone(),
            signed_attrs: Some(signed_attrs),
            signature_algorithm: tsa_key.sig_alg(),
            signature: OctetString::new(sig_bytes).unwrap(),
            unsigned_attrs: None,
        };
        let sd = SignedData {
            version: CmsVersion::V3,
            digest_algorithms: SetOfVec::try_from(vec![sha256_alg]).unwrap(),
            encap_content_info: EncapsulatedContentInfo {
                econtent_type: id_ct_tst_info,
                econtent: Some(Any::encode_from(&OctetString::new(tst_info_der).unwrap()).unwrap()),
            },
            certificates: Some(CertificateSet(
                SetOfVec::try_from(vec![CertificateChoices::Certificate(tsa_cert.clone())])
                    .unwrap(),
            )),
            crls: None,
            signer_infos: SignerInfos(SetOfVec::try_from(vec![signer_info]).unwrap()),
        };
        let token_der = ContentInfo {
            content_type: id_signed_data,
            content: Any::encode_from(&sd).unwrap(),
        }
        .to_der()
        .unwrap();
        let pki_status = encode_tlv(0x30, &Uint::new(&[0]).unwrap().to_der().unwrap());
        encode_tlv(0x30, &[pki_status, token_der].concat())
    }

    fn build_mock_good_ocsp(
        subject_cert: &x509_cert::Certificate,
        issuer_cert: &x509_cert::Certificate,
        issuer_key: &TestP256Key,
        now_dt: der::DateTime,
        next_dt: der::DateTime,
    ) -> Vec<u8> {
        use const_oid::ObjectIdentifier;
        use der::asn1::{Any, BitString, GeneralizedTime, OctetString, Uint};
        use der::Encode as _;
        use sha2::Digest as _;
        use spki::AlgorithmIdentifierOwned;

        let id_sha256 = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
        let id_basic = ObjectIdentifier::new_unwrap("1.3.6.1.5.5.7.48.1.1");

        let issuer_name_der = issuer_cert.tbs_certificate().subject().to_der().unwrap();
        let issuer_key_bits = issuer_cert
            .tbs_certificate()
            .subject_public_key_info()
            .subject_public_key
            .raw_bytes();
        let cert_id = encode_tlv(
            0x30,
            &[
                AlgorithmIdentifierOwned {
                    oid: id_sha256,
                    parameters: Some(Any::null()),
                }
                .to_der()
                .unwrap(),
                OctetString::new(sha2::Sha256::digest(&issuer_name_der).to_vec())
                    .unwrap()
                    .to_der()
                    .unwrap(),
                OctetString::new(sha2::Sha256::digest(issuer_key_bits).to_vec())
                    .unwrap()
                    .to_der()
                    .unwrap(),
                Uint::new(subject_cert.tbs_certificate().serial_number().as_bytes())
                    .unwrap()
                    .to_der()
                    .unwrap(),
            ]
            .concat(),
        );
        let single = encode_tlv(
            0x30,
            &[
                cert_id,
                vec![0x80, 0x00], // good
                GeneralizedTime::from_date_time(now_dt).to_der().unwrap(),
                encode_tlv(
                    0xA0,
                    &GeneralizedTime::from_date_time(next_dt).to_der().unwrap(),
                ),
            ]
            .concat(),
        );
        let tbs = encode_tlv(
            0x30,
            &[
                encode_tlv(0xA1, &issuer_name_der),
                GeneralizedTime::from_date_time(now_dt).to_der().unwrap(),
                encode_tlv(0x30, &single),
            ]
            .concat(),
        );
        let sig = issuer_key.sign_bytes(&tbs);
        let basic = encode_tlv(
            0x30,
            &[
                tbs,
                issuer_key.sig_alg().to_der().unwrap(),
                BitString::from_bytes(&sig).unwrap().to_der().unwrap(),
            ]
            .concat(),
        );
        let resp_bytes = encode_tlv(
            0x30,
            &[
                id_basic.to_der().unwrap(),
                OctetString::new(basic).unwrap().to_der().unwrap(),
            ]
            .concat(),
        );
        encode_tlv(
            0x30,
            &[encode_tlv(0x0A, &[0]), encode_tlv(0xA0, &resp_bytes)].concat(),
        )
    }

    async fn spawn_loopback_tsa_ocsp_server(
        tsa_key: TestP256Key,
        tsa_cert: x509_cert::Certificate,
        ocsp_response_der: Option<Vec<u8>>,
        gen_time: der::DateTime,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let tsa_key = tsa_key.clone();
                let tsa_cert = tsa_cert.clone();
                let ocsp_resp = ocsp_response_der.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    while let Ok(n) = sock.read(&mut tmp).await {
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let headers = String::from_utf8_lossy(&buf[..pos]);
                                for line in headers.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("content-length") {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(end) = header_end {
                            if buf.len() >= end + content_len {
                                break;
                            }
                        }
                    }
                    let Some(end) = header_end else { return };
                    let req_line = String::from_utf8_lossy(&buf[..end])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let body = &buf[end..buf.len().min(end + content_len)];
                    let (status, ctype, resp_body) = if req_line.contains(" /tsa ") {
                        let tsr = build_mock_tsr_for_request(body, &tsa_key, &tsa_cert, gen_time);
                        ("200 OK", "application/timestamp-reply", tsr)
                    } else if req_line.contains(" /ocsp ") {
                        if let Some(ocsp) = ocsp_resp {
                            ("200 OK", "application/ocsp-response", ocsp)
                        } else {
                            ("404 Not Found", "text/plain", b"no ocsp".to_vec())
                        }
                    } else {
                        ("404 Not Found", "text/plain", b"not found".to_vec())
                    };
                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&resp_body).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (addr, handle)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn g4_custom_trust_anchor_promotes_untrusted_signature_to_trusted_pades_b_b() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, _) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;
            let target = dir.path().join("signed-g4.pdf");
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

            // Reopen signed output in a fresh session/app and inspect via real job worker.
            let verify_app = self::app();
            let (signed_session, _) = session_for(&verify_app, &target, dir.path()).await;

            // 1. Without custom root CA anchor -> Untrusted, validated level None.
            let untrusted_settings = preview_alternative_lib::signature_settings::SignatureSettings {
                trust: preview_alternative_lib::signature_trust::SignatureTrustSettings {
                    use_platform_trust_store: false,
                    custom_trust_anchors_pem: Vec::new(),
                },
                ltv: preview_alternative_lib::signature_ltv::SignatureLtvSettings::default(),
            };
            let untrusted_report = match preview_alternative_lib::signature_verification::inspect_session_signatures_with_settings(
                uuid::Uuid::new_v4().to_string(),
                signed_session.id.clone(),
                signed_session.content_generation,
                &verify_app.state::<document_session::DocumentSessionStore>(),
                untrusted_settings,
                Duration::from_secs(60),
            )
            .await
            .unwrap()
            {
                SessionJobOutcome::Completed { value, .. } => value,
                other => panic!("unexpected outcome: {other:?}"),
            };
            assert_eq!(untrusted_report.signatures.len(), 1);
            assert_eq!(
                untrusted_report.signatures[0].trust_status,
                TrustChainStatus::Untrusted
            );
            assert_eq!(
                untrusted_report.signatures[0].pades_validated_level,
                PadesLevel::None
            );

            // 2. With TEST-ONLY-root-ca.crt imported as custom trust anchor -> Trusted PAdES B-B!
            let root_pem = std::fs::read(signing_fixture("TEST-ONLY-root-ca.crt")).unwrap();
            let anchors = preview_alternative_lib::signature_trust::parse_trust_anchor_bytes(
                &root_pem,
                Some("TEST ONLY Root"),
            )
            .unwrap();
            assert_eq!(anchors.len(), 1);
            let trusted_settings = preview_alternative_lib::signature_settings::SignatureSettings {
                trust: preview_alternative_lib::signature_trust::SignatureTrustSettings {
                    use_platform_trust_store: false,
                    custom_trust_anchors_pem: anchors,
                },
                ltv: preview_alternative_lib::signature_ltv::SignatureLtvSettings::default(),
            };
            let trusted_report = match preview_alternative_lib::signature_verification::inspect_session_signatures_with_settings(
                uuid::Uuid::new_v4().to_string(),
                signed_session.id.clone(),
                signed_session.content_generation,
                &verify_app.state::<document_session::DocumentSessionStore>(),
                trusted_settings,
                Duration::from_secs(60),
            )
            .await
            .unwrap()
            {
                SessionJobOutcome::Completed { value, .. } => value,
                other => panic!("unexpected outcome: {other:?}"),
            };
            let sig = &trusted_report.signatures[0];
            assert_eq!(sig.trust_status, TrustChainStatus::Trusted, "{sig:#?}");
            assert_eq!(sig.pades_validated_level, PadesLevel::PadesBB);
            assert!(sig.trust_detail.is_some());
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn g5_no_silent_downgrade_on_offline_missing_tsa_or_unavailable_ltv() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();
            let (session, _) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;

            // 1. B-T with offline_only == true -> SIGNATURE_OFFLINE_MODE, zero output written.
            let target_offline = dir.path().join("offline-bt.pdf");
            refused(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target_offline,
                    SigningTestSupport {
                        pades_level: Some(signature_signing::RequestedPadesLevel::PadesBT),
                        ..SigningTestSupport::default()
                    },
                )
                .await,
                signature_signing::SIGNATURE_OFFLINE_MODE,
            );
            assert!(!target_offline.exists());

            // 2. B-T with offline_only == false but no configured TSA -> SIGNATURE_TSA_NOT_CONFIGURED.
            let mut online_no_tsa =
                preview_alternative_lib::signature_settings::SignatureSettings::default();
            online_no_tsa.ltv.offline_only = false;
            let target_notsa = dir.path().join("notsa-bt.pdf");
            refused(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target_notsa,
                    SigningTestSupport {
                        settings: Some(online_no_tsa.clone()),
                        pades_level: Some(signature_signing::RequestedPadesLevel::PadesBT),
                        ..SigningTestSupport::default()
                    },
                )
                .await,
                signature_signing::SIGNATURE_TSA_NOT_CONFIGURED,
            );
            assert!(!target_notsa.exists());

            // 3. B-LT with live loopback TSA but no revocation network -> SIGNATURE_LTV_DATA_UNAVAILABLE
            // (MUST NOT silently downgrade to B-T!).
            let root_key = TestP256Key::deterministic("downgrade-root");
            let (_, _root_der) = build_x509_cert(
                "Mock Root",
                "Mock Root",
                1,
                &root_key,
                &root_key,
                true,
                None,
                None,
            );
            let tsa_key = TestP256Key::deterministic("downgrade-tsa");
            let (tsa_cert, _) = build_x509_cert(
                "Mock TSA",
                "Mock Root",
                2,
                &tsa_key,
                &root_key,
                false,
                Some("1.3.6.1.5.5.7.3.8"),
                None,
            );
            let now_dt = der::DateTime::new(2026, 12, 21, 10, 0, 0).unwrap();
            let (addr, server) =
                spawn_loopback_tsa_ocsp_server(tsa_key, tsa_cert, None, now_dt).await;
            let mut settings_no_rev = online_no_tsa.clone();
            settings_no_rev.ltv.allow_revocation_network = false;
            settings_no_rev.ltv.tsa_endpoints.push(
                preview_alternative_lib::signature_ltv::TsaEndpointConfig {
                    id: "local-tsa".into(),
                    label: "Local TSA".into(),
                    url: format!("http://{addr}/tsa"),
                    timeout_secs: 5,
                    enabled: true,
                },
            );
            settings_no_rev.ltv.default_tsa_id = Some("local-tsa".into());
            let target_blt = dir.path().join("no-downgrade-blt.pdf");
            job_failed(
                sign(
                    &app,
                    &session,
                    "rsa.p12",
                    PASS,
                    &target_blt,
                    SigningTestSupport {
                        settings: Some(settings_no_rev),
                        pades_level: Some(signature_signing::RequestedPadesLevel::PadesBLT),
                        allow_loopback_for_test: true,
                        ..SigningTestSupport::default()
                    },
                )
                .await,
                signature_signing::SIGNATURE_LTV_DATA_UNAVAILABLE,
            );
            assert!(!target_blt.exists());
            server.abort();

            // 4. enable_session_pades_ltv on unsigned PDF -> SIGNATURE_NO_SIGNATURES_FOR_LTV.
            let target_ltv = dir.path().join("unsigned-ltv.pdf");
            let res = publication::enable_session_pades_ltv_with_test_support(
                uuid::Uuid::new_v4().to_string(),
                session.id.clone(),
                session.content_generation,
                target_ltv.to_string_lossy().into_owned(),
                None,
                Some(false),
                online_no_tsa,
                true,
                &app.state::<document_session::DocumentSessionStore>(),
            )
            .await;
            match res {
                Ok(SessionJobOutcome::Failed { error, .. }) => {
                    assert_eq!(
                        error.code,
                        signature_signing::SIGNATURE_NO_SIGNATURES_FOR_LTV
                    );
                }
                other => panic!("expected SIGNATURE_NO_SIGNATURES_FOR_LTV, got {other:?}"),
            }
            assert!(!target_ltv.exists());
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn g5_full_pades_b_t_b_lt_b_lta_and_ltv_upgrade_with_loopback_tsa_and_ocsp() {
        with_worker_shutdown(async {
            let app = app();
            let dir = tempfile::tempdir().unwrap();

            // Build ephemeral PKI: Root CA -> Signer (with AIA OCSP) + TSA (with id-kp-timeStamping)
            let root_key = TestP256Key::deterministic("full-root");
            let (root_cert, root_der) = build_x509_cert(
                "G5 Loopback Root CA",
                "G5 Loopback Root CA",
                1,
                &root_key,
                &root_key,
                true,
                None,
                None,
            );
            let tsa_key = TestP256Key::deterministic("full-tsa");
            let (tsa_cert, _tsa_der) = build_x509_cert(
                "G5 Loopback TSA",
                "G5 Loopback Root CA",
                2,
                &tsa_key,
                &root_key,
                false,
                Some("1.3.6.1.5.5.7.3.8"),
                None,
            );
            let signer_key = TestP256Key::deterministic("full-signer");

            // Pick a free port for the loopback server, then build signer cert with AIA pointing to it.
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            drop(listener);
            let ocsp_url = format!("http://{addr}/ocsp");
            let (signer_cert, signer_der) = build_x509_cert(
                "G5 Loopback Signer",
                "G5 Loopback Root CA",
                3,
                &signer_key,
                &root_key,
                false,
                Some("1.3.6.1.5.5.7.3.36"),
                Some(&ocsp_url),
            );

            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let now_dt = der::DateTime::from_unix_duration(Duration::from_secs(now_secs)).unwrap();
            let next_dt =
                der::DateTime::from_unix_duration(Duration::from_secs(now_secs + 3600)).unwrap();
            let good_ocsp =
                build_mock_good_ocsp(&signer_cert, &root_cert, &root_key, now_dt, next_dt);

            // Re-bind the exact loopback port and start serving /tsa + /ocsp.
            // (If another process grabbed the port, re-bind ephemeral and rebuild cert.)
            let (live_addr, server) = match tokio::net::TcpListener::bind(addr).await {
                Ok(bound) => {
                    drop(bound);
                    // Small race-free dedicated server on exact addr:
                    let l = tokio::net::TcpListener::bind(addr).await.unwrap();
                    let a = l.local_addr().unwrap();
                    let tsa_k = tsa_key.clone();
                    let tsa_c = tsa_cert.clone();
                    let ocsp_b = good_ocsp.clone();
                    let h = tokio::spawn(async move {
                        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
                        loop {
                            let Ok((mut sock, _)) = l.accept().await else { break };
                            let tsa_k = tsa_k.clone();
                            let tsa_c = tsa_c.clone();
                            let ocsp_b = ocsp_b.clone();
                            tokio::spawn(async move {
                                let mut buf = Vec::new();
                                let mut tmp = [0u8; 4096];
                                let mut header_end = None;
                                let mut content_len = 0usize;
                                while let Ok(n) = sock.read(&mut tmp).await {
                                    if n == 0 { break; }
                                    buf.extend_from_slice(&tmp[..n]);
                                    if header_end.is_none() {
                                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                            header_end = Some(pos + 4);
                                            for line in String::from_utf8_lossy(&buf[..pos]).lines() {
                                                if let Some((k, v)) = line.split_once(':') {
                                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                                        content_len = v.trim().parse().unwrap_or(0);
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    if let Some(end) = header_end {
                                        if buf.len() >= end + content_len { break; }
                                    }
                                }
                                let Some(end) = header_end else { return };
                                let req_line = String::from_utf8_lossy(&buf[..end])
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .to_string();
                                let body = &buf[end..buf.len().min(end + content_len)];
                                let (ctype, resp_body) = if req_line.contains(" /tsa ") {
                                    (
                                        "application/timestamp-reply",
                                        build_mock_tsr_for_request(body, &tsa_k, &tsa_c, now_dt),
                                    )
                                } else {
                                    ("application/ocsp-response", ocsp_b)
                                };
                                let header = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    resp_body.len()
                                );
                                let _ = sock.write_all(header.as_bytes()).await;
                                let _ = sock.write_all(&resp_body).await;
                                let _ = sock.shutdown().await;
                            });
                        }
                    });
                    (a, h)
                }
                Err(_) => {
                    spawn_loopback_tsa_ocsp_server(tsa_key, tsa_cert, Some(good_ocsp), now_dt).await
                }
            };

            let p12_bytes =
                build_test_pkcs12_pbmac1(&signer_key, &[signer_der, root_der.clone()], PASS);
            let p12_path = dir.path().join("g5-signer.p12");
            std::fs::write(&p12_path, &p12_bytes).unwrap();

            let custom_anchors = preview_alternative_lib::signature_trust::parse_trust_anchor_bytes(
                &root_der,
                Some("G5 Loopback Root CA"),
            )
            .unwrap();
            let settings = preview_alternative_lib::signature_settings::SignatureSettings {
                trust: preview_alternative_lib::signature_trust::SignatureTrustSettings {
                    use_platform_trust_store: false,
                    custom_trust_anchors_pem: custom_anchors,
                },
                ltv: preview_alternative_lib::signature_ltv::SignatureLtvSettings {
                    tsa_endpoints: vec![
                        preview_alternative_lib::signature_ltv::TsaEndpointConfig {
                            id: "mock-tsa".into(),
                            label: "Mock Loopback TSA".into(),
                            url: format!("http://{live_addr}/tsa"),
                            timeout_secs: 5,
                            enabled: true,
                        },
                    ],
                    default_tsa_id: Some("mock-tsa".into()),
                    offline_only: false,
                    allow_revocation_network: true,
                    allow_http_for_ocsp_crl: true,
                },
            };
            let mut offline_verify_settings = settings.clone();
            offline_verify_settings.ltv.offline_only = true;
            offline_verify_settings.ltv.allow_revocation_network = false;

            let (session, _) =
                session_for(&app, &signature_fixture("sig-01-unsigned.pdf"), dir.path()).await;

            // 1. PAdES B-T signing
            let bt_path = dir.path().join("signed-bt.pdf");
            let bt_report = completed(
                publication::create_session_pades_signature_with_test_support(
                    uuid::Uuid::new_v4().to_string(),
                    session.id.clone(),
                    session.content_generation,
                    p12_path.to_string_lossy().into_owned(),
                    Password::new(PASS.to_string()),
                    bt_path.to_string_lossy().into_owned(),
                    &app.state::<document_session::DocumentSessionStore>(),
                    Arc::new(SigningTestSupport {
                        settings: Some(settings.clone()),
                        pades_level: Some(signature_signing::RequestedPadesLevel::PadesBT),
                        allow_loopback_for_test: true,
                        ..SigningTestSupport::default()
                    }),
                )
                .await,
            );
            assert_eq!(bt_report.pades_level, PadesLevel::PadesBT);
            assert_eq!(bt_report.trust_status, TrustChainStatus::Trusted);
            assert!(bt_report.timestamp_gen_time.is_some());
            assert!(!bt_report.dss_embedded);
            assert!(!bt_report.archive_timestamp_embedded);

            let bt_verified =
                preview_alternative_lib::signature_verification::inspect::inspect_signatures_with_settings(
                    &bt_path,
                    None,
                    "v-bt",
                    1,
                    &offline_verify_settings,
                )
                .unwrap();
            validate_report(&bt_verified, "v-bt", 1).unwrap();
            assert_eq!(bt_verified.signatures[0].pades_validated_level, PadesLevel::PadesBT);
            assert_eq!(
                bt_verified.signatures[0]
                    .signature_timestamp
                    .as_ref()
                    .map(|t| t.timestamp_status),
                Some(TimestampStatus::Valid)
            );

            // 2. PAdES B-LT signing (embeds /DSS + /VRI + OCSP)
            let blt_path = dir.path().join("signed-blt.pdf");
            let blt_report = completed(
                publication::create_session_pades_signature_with_test_support(
                    uuid::Uuid::new_v4().to_string(),
                    session.id.clone(),
                    session.content_generation,
                    p12_path.to_string_lossy().into_owned(),
                    Password::new(PASS.to_string()),
                    blt_path.to_string_lossy().into_owned(),
                    &app.state::<document_session::DocumentSessionStore>(),
                    Arc::new(SigningTestSupport {
                        settings: Some(settings.clone()),
                        pades_level: Some(signature_signing::RequestedPadesLevel::PadesBLT),
                        allow_loopback_for_test: true,
                        ..SigningTestSupport::default()
                    }),
                )
                .await,
            );
            assert_eq!(blt_report.pades_level, PadesLevel::PadesBLT);
            assert_eq!(blt_report.trust_status, TrustChainStatus::Trusted);
            assert!(blt_report.dss_embedded);
            assert!(!blt_report.archive_timestamp_embedded);

            let blt_verified =
                preview_alternative_lib::signature_verification::inspect::inspect_signatures_with_settings(
                    &blt_path,
                    None,
                    "v-blt",
                    1,
                    &offline_verify_settings,
                )
                .unwrap();
            validate_report(&blt_verified, "v-blt", 1).unwrap();
            assert!(blt_verified.dss_summary.as_ref().is_some_and(|d| d.present && d.ocsp_count >= 1));
            assert_eq!(blt_verified.signatures[0].revocation_status, RevocationStatus::Good);
            assert_eq!(blt_verified.signatures[0].pades_validated_level, PadesLevel::PadesBLT);

            // 3. PAdES B-LTA signing (embeds /DSS + /VRI + /DocTimeStamp)
            let blta_path = dir.path().join("signed-blta.pdf");
            let blta_report = completed(
                publication::create_session_pades_signature_with_test_support(
                    uuid::Uuid::new_v4().to_string(),
                    session.id.clone(),
                    session.content_generation,
                    p12_path.to_string_lossy().into_owned(),
                    Password::new(PASS.to_string()),
                    blta_path.to_string_lossy().into_owned(),
                    &app.state::<document_session::DocumentSessionStore>(),
                    Arc::new(SigningTestSupport {
                        settings: Some(settings.clone()),
                        pades_level: Some(signature_signing::RequestedPadesLevel::PadesBLTA),
                        allow_loopback_for_test: true,
                        ..SigningTestSupport::default()
                    }),
                )
                .await,
            );
            assert_eq!(blta_report.pades_level, PadesLevel::PadesBLTA);
            assert_eq!(blta_report.trust_status, TrustChainStatus::Trusted);
            assert!(blta_report.dss_embedded);
            assert!(blta_report.archive_timestamp_embedded);

            let blta_verified =
                preview_alternative_lib::signature_verification::inspect::inspect_signatures_with_settings(
                    &blta_path,
                    None,
                    "v-blta",
                    1,
                    &offline_verify_settings,
                )
                .unwrap();
            validate_report(&blta_verified, "v-blta", 1).unwrap();
            assert_eq!(blta_verified.doc_timestamps.len(), 1);
            assert_eq!(blta_verified.doc_timestamps[0].timestamp_status, TimestampStatus::Valid);
            assert_eq!(blta_verified.doc_timestamps[0].trust_status, TrustChainStatus::Trusted);
            let main_sig = blta_verified
                .signatures
                .iter()
                .find(|s| s.kind == SignatureKind::Signature)
                .unwrap();
            assert_eq!(main_sig.pades_validated_level, PadesLevel::PadesBLTA);

            // 4. `enable_session_pades_ltv` upgrades the B-T file to B-LTA atomically!
            let ltv_app = self::app();
            let (bt_session, _) = session_for(&ltv_app, &bt_path, dir.path()).await;
            let upgraded_path = dir.path().join("upgraded-bt-to-blta.pdf");
            let ltv_report = match publication::enable_session_pades_ltv_with_test_support(
                uuid::Uuid::new_v4().to_string(),
                bt_session.id.clone(),
                bt_session.content_generation,
                upgraded_path.to_string_lossy().into_owned(),
                Some("mock-tsa".into()),
                Some(true),
                settings.clone(),
                true,
                &ltv_app.state::<document_session::DocumentSessionStore>(),
            )
            .await
            .unwrap()
            {
                SessionJobOutcome::Completed { value, .. } => value,
                other => panic!("expected Completed LTV upgrade, got {other:?}"),
            };
            assert!(ltv_report.dss_certs_added >= 1);
            assert!(ltv_report.dss_ocsps_added >= 1);
            assert_eq!(ltv_report.vri_entries_added, 1);
            assert!(ltv_report.archive_timestamp_added);
            assert_eq!(ltv_report.preserved_signature_count, 1);
            assert_eq!(ltv_report.pades_level_achieved, PadesLevel::PadesBLTA);

            let upgraded_verified =
                preview_alternative_lib::signature_verification::inspect::inspect_signatures_with_settings(
                    &upgraded_path,
                    None,
                    "v-upgraded",
                    1,
                    &offline_verify_settings,
                )
                .unwrap();
            validate_report(&upgraded_verified, "v-upgraded", 1).unwrap();
            let upgraded_sig = upgraded_verified
                .signatures
                .iter()
                .find(|s| s.kind == SignatureKind::Signature)
                .unwrap();
            assert_eq!(upgraded_sig.revocation_status, RevocationStatus::Good);
            assert_eq!(upgraded_sig.pades_validated_level, PadesLevel::PadesBLTA);
            assert_eq!(upgraded_verified.doc_timestamps.len(), 1);

            server.abort();
        })
        .await;
    }
}
