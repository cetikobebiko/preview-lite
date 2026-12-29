#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod macos_arm64 {
    use parking_lot::{Mutex, RwLock};
    use preview_alternative_lib::document_session;
    use preview_alternative_lib::pdf_engine::render_service::{
        RenderResponse, RenderScope, RenderService,
    };
    use preview_alternative_lib::pdf_engine::render_wire::decode_render_frame;
    use preview_alternative_lib::pdf_engine::subprocess_manager::{
        PdfiumWorkerBroker, WorkerLauncher,
    };
    use preview_alternative_lib::{
        ActiveRenderTasks, ActiveSearchId, PasswordCache, SearchCache, TextLayoutCache,
    };
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::sync::Arc;
    use tauri::ipc::{InvokeResponseBody, IpcResponse};
    use tauri::Manager;

    /// Render commands answer with a raw `render-frame/1` body, never JSON.
    fn decode_render(response: tauri::ipc::Response) -> RenderResponse {
        match response.body().unwrap() {
            InvokeResponseBody::Raw(bytes) => decode_render_frame(&bytes).unwrap(),
            InvokeResponseBody::Json(json) => panic!("render returned JSON: {json:.64}"),
        }
    }

    fn fixture(name: &str) -> String {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/pdf")
            .join(name)
            .to_string_lossy()
            .to_string()
    }

    /// Owner password "owner", empty user password: viewers open it without asking.
    fn owner_only_encrypted_pdf(page_count: usize, permissions: lopdf::Permissions) -> Vec<u8> {
        use lopdf::{
            dictionary, Document, EncryptionState, EncryptionVersion, Object, Stream,
        };
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let kids = (0..page_count)
            .map(|index| {
                let content = format!("BT /F1 12 Tf 20 100 Td (page {index}) Tj ET");
                let content_id =
                    document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
                Object::Reference(document.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                    "Contents" => content_id,
                }))
            })
            .collect::<Vec<_>>();
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_count as i64,
            }),
        );
        let catalog_id =
            document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        document.trailer.set("Root", catalog_id);
        let id = Object::string_literal("owner-only-id");
        document
            .trailer
            .set("ID", Object::Array(vec![id.clone(), id]));
        let state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &document,
            owner_password: "owner",
            user_password: "",
            key_length: 128,
            permissions,
        })
        .unwrap();
        document.encrypt(&state).unwrap();
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    }

    #[tokio::test]
    async fn production_session_commands_use_worker_identity_and_preserve_frontend_contracts() {
        let source_path = fixture("reorder-rich.pdf");
        let original_bytes = std::fs::read(&source_path).unwrap();
        let broker = PdfiumWorkerBroker::with_launcher(Ok(WorkerLauncher::for_test(
            PathBuf::from(env!("CARGO_BIN_EXE_preview-alternative")),
            vec![OsString::from("--run-worker")],
        )));
        let password_cache = Arc::new(Mutex::new(HashMap::new()));
        let store =
            document_session::DocumentSessionStore::initialize_with_password_cache_and_broker(
                Arc::clone(&password_cache),
                broker.clone(),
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

        let opened = document_session::open_document_session(source_path.clone(), app.state())
            .await
            .unwrap();
        assert_eq!(opened.status, "candidate_ready");
        let candidate = opened.snapshot.unwrap();
        assert_eq!(candidate.content_generation, 1);

        let probe = document_session::probe_candidate_render(
            opened.session_id.clone(),
            candidate.content_generation,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(probe.page_count, 3);
        assert_eq!(
            probe.byte_length,
            probe.width as usize * probe.height as usize * 4
        );

        let activation = document_session::prepare_candidate_activation(
            opened.session_id.clone(),
            None,
            None,
            app.state(),
        )
        .await
        .unwrap();
        let committed = document_session::commit_candidate_activation(
            activation.activation_token,
            app.state(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(committed.snapshot.content_generation, 1);

        document_session::set_active_session_render_document(
            Some(opened.session_id.clone()),
            1,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        let rendered = decode_render(
            document_session::render_session_page(
                opened.session_id.clone(),
                0,
                1.0,
                90,
                1,
                "session-render-request".to_string(),
                app.state(),
                app.state(),
                app.state(),
            )
            .await
            .unwrap(),
        );
        assert_eq!(rendered.page_index, 0);
        assert_eq!(rendered.generation, 1);
        assert_eq!(rendered.request_id, "session-render-request");
        assert_eq!(
            rendered.data.len(),
            rendered.width as usize * rendered.height as usize * 4
        );

        let thumbnail = decode_render(
            document_session::render_session_thumbnail(
                opened.session_id.clone(),
                0,
                180,
                1,
                "thumbnail-request".to_string(),
                RenderScope::SidebarThumbnail,
                app.state(),
                app.state(),
                app.state(),
            )
            .await
            .unwrap(),
        );
        assert_eq!(thumbnail.width, 180);
        assert_eq!(thumbnail.request_id, "thumbnail-request");

        let layout = document_session::get_session_page_text_layout(
            opened.session_id.clone(),
            1,
            0,
            app.state(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(layout.iter().any(|item| item.text.contains("PAGE-ONE")));

        // A retry of a page that is not quarantined is a validated no-op.
        let released =
            document_session::retry_session_page(opened.session_id.clone(), 1, 0, app.state())
                .await
                .unwrap();
        assert!(!released);
        let stale =
            document_session::retry_session_page(opened.session_id.clone(), 2, 0, app.state())
                .await
                .unwrap_err();
        assert_eq!(stale.code, "STALE_GENERATION");
        let out_of_range =
            document_session::retry_session_page(opened.session_id.clone(), 1, 3, app.state())
                .await
                .unwrap_err();
        assert_eq!(out_of_range.code, "PDFIUM_WORKER_INVALID_PAGE_INDEX");
        let unknown =
            document_session::retry_session_page("missing".to_string(), 1, 0, app.state())
                .await
                .unwrap_err();
        assert_eq!(unknown.code, "DOCUMENT_SESSION_NOT_FOUND");

        let search = document_session::search_session_pdf_text(
            opened.session_id.clone(),
            1,
            "page-one".to_string(),
            app.state(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(search.total_matches, 1);
        assert_eq!(search.matches[0].page_index, 0);

        assert_eq!(
            document_session::get_session_page_count(
                opened.session_id.clone(),
                1,
                app.state(),
                app.state(),
            )
            .await
            .unwrap(),
            3
        );
        let outline = document_session::get_session_pdf_outline(
            opened.session_id.clone(),
            1,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(outline.is_empty());
        let metadata =
            document_session::get_session_pdf_metadata(opened.session_id.clone(), 1, app.state())
                .await
                .unwrap();
        assert!(metadata.title.is_empty());
        assert!(metadata.author.is_empty());
        let annotations = document_session::get_session_page_annotations(
            opened.session_id.clone(),
            1,
            2,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(annotations.len(), 1);
        assert_eq!(
            annotations[0].contents.as_deref(),
            Some("Reorder fixture annotation")
        );
        let audit = document_session::audit_session_accessibility(
            opened.session_id.clone(),
            1,
            app.state(),
        )
        .await
        .unwrap();
        assert!(!audit.document_facts.has_structure_tree);
        assert!(audit.checks.iter().all(|check| !check.conformance_claim));
        let structure =
            document_session::get_session_structure_tree(opened.session_id.clone(), 1, app.state())
                .await
                .unwrap();
        assert!(structure.root.is_none());

        let mutated = document_session::rotate_session_page(
            committed.snapshot.id,
            1,
            0,
            90,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(mutated.content_generation, 2);
        assert!(mutated.dirty);
        assert_eq!(std::fs::read(&source_path).unwrap(), original_bytes);

        let stale_audit =
            document_session::audit_session_accessibility(mutated.id.clone(), 1, app.state())
                .await
                .unwrap_err();
        assert_eq!(stale_audit.code, "STALE_GENERATION");
        let audit_generation_two =
            document_session::audit_session_accessibility(mutated.id.clone(), 2, app.state())
                .await
                .unwrap();
        assert!(audit_generation_two
            .checks
            .iter()
            .all(|check| !check.conformance_claim));
        let after_audit =
            document_session::get_document_session_snapshot(mutated.id.clone(), app.state())
                .await
                .unwrap();
        assert_eq!(after_audit.content_generation, 2);
        assert!(after_audit.dirty);

        document_session::set_active_session_render_document(
            Some(mutated.id.clone()),
            2,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        let reopened_after_mutation = decode_render(
            document_session::render_session_page(
                mutated.id.clone(),
                1,
                1.0,
                0,
                2,
                "post-mutation-render".to_string(),
                app.state(),
                app.state(),
                app.state(),
            )
            .await
            .unwrap(),
        );
        assert_eq!(reopened_after_mutation.generation, 2);

        let epoch_before_crash = broker.worker_epoch().await.unwrap();
        broker.kill_process_for_test().await.unwrap();
        let crashed = document_session::render_session_page(
            mutated.id.clone(),
            2,
            1.1,
            0,
            2,
            "crashed-render".to_string(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .err()
        .expect("render must fail after the worker crash");
        assert_eq!(
            crashed.code, "PDFIUM_WORKER_CRASHED",
            "unexpected render error message: {}",
            crashed.message
        );
        let after_crash =
            document_session::get_document_session_snapshot(mutated.id.clone(), app.state())
                .await
                .unwrap();
        assert_eq!(after_crash.content_generation, 2);
        assert!(after_crash.dirty);

        let retried = decode_render(
            document_session::render_session_page(
                mutated.id,
                2,
                1.2,
                0,
                2,
                "explicit-retry-render".to_string(),
                app.state(),
                app.state(),
                app.state(),
            )
            .await
            .unwrap(),
        );
        assert_eq!(retried.generation, 2);
        assert_ne!(broker.worker_epoch().await.unwrap(), epoch_before_crash);

        let encrypted =
            document_session::open_document_session(fixture("encrypted.pdf"), app.state())
                .await
                .unwrap();
        assert_eq!(encrypted.status, "password_required");
        let authenticated = document_session::authenticate_document_session(
            encrypted.session_id.clone(),
            "fixture-password".to_string(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(authenticated.content_generation, 1);
        let encrypted_probe = document_session::probe_candidate_render(
            encrypted.session_id.clone(),
            1,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(encrypted_probe.page_count, 1);
        document_session::discard_candidate_session(
            encrypted.session_id,
            app.state(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();

        // An empty user password with restricted permissions opens without a prompt, read-only.
        let owner_only_dir = tempfile::tempdir().unwrap();
        let owner_only_path = owner_only_dir.path().join("owner-only-restricted.pdf");
        std::fs::write(
            &owner_only_path,
            owner_only_encrypted_pdf(2, lopdf::Permissions::PRINTABLE),
        )
        .unwrap();
        let owner_only = document_session::open_document_session(
            owner_only_path.to_string_lossy().to_string(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(owner_only.status, "candidate_ready");
        let owner_only_snapshot = owner_only.snapshot.unwrap();
        assert!(owner_only_snapshot.encrypted);
        assert!(!owner_only_snapshot.editable);
        assert!(owner_only_snapshot.read_only_reason.is_some());
        let owner_only_probe = document_session::probe_candidate_render(
            owner_only.session_id.clone(),
            1,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(owner_only_probe.page_count, 2);
        document_session::discard_candidate_session(
            owner_only.session_id,
            app.state(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();

        // An empty user password with edit permissions opens without a prompt, editable & encrypted.
        let owner_permitted_path = owner_only_dir.path().join("owner-only-permitted.pdf");
        std::fs::write(
            &owner_permitted_path,
            owner_only_encrypted_pdf(2, lopdf::Permissions::all()),
        )
        .unwrap();
        let owner_permitted = document_session::open_document_session(
            owner_permitted_path.to_string_lossy().to_string(),
            app.state(),
        )
        .await
        .unwrap();
        assert_eq!(owner_permitted.status, "candidate_ready");
        let owner_permitted_snapshot = owner_permitted.snapshot.unwrap();
        assert!(owner_permitted_snapshot.encrypted);
        assert!(owner_permitted_snapshot.editable);
        assert!(owner_permitted_snapshot.read_only_reason.is_none());
        document_session::discard_candidate_session(
            owner_permitted.session_id,
            app.state(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();

        document_session::close_all_document_sessions(
            app.state(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        broker.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn test_mutation_failure_triggers_worker_lazy_reopen() {
        let source_path = fixture("minimal.pdf");
        let broker = PdfiumWorkerBroker::with_launcher(Ok(WorkerLauncher::for_test(
            PathBuf::from(env!("CARGO_BIN_EXE_preview-alternative")),
            vec![OsString::from("--run-worker")],
        )));
        let password_cache = Arc::new(Mutex::new(HashMap::new()));
        let store =
            document_session::DocumentSessionStore::initialize_with_password_cache_and_broker(
                Arc::clone(&password_cache),
                broker.clone(),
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

        let opened = document_session::open_document_session(source_path.clone(), app.state())
            .await
            .unwrap();
        let activation = document_session::prepare_candidate_activation(
            opened.session_id.clone(),
            None,
            None,
            app.state(),
        )
        .await
        .unwrap();
        let committed = document_session::commit_candidate_activation(
            activation.activation_token,
            app.state(),
            app.state(),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();

        // Render page generation 1
        document_session::set_active_session_render_document(
            Some(committed.snapshot.id.clone()),
            1,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        let render1 = decode_render(
            document_session::render_session_page(
                committed.snapshot.id.clone(),
                0,
                1.0,
                0,
                1,
                "pre-mutation-render".to_string(),
                app.state(),
                app.state(),
                app.state(),
            )
            .await
            .unwrap(),
        );
        assert_eq!(render1.generation, 1);

        // Intentionally pass an invalid recipe / failure to trigger worker document invalidation
        let mut invalid_recipe_json = HashMap::new();
        invalid_recipe_json.insert("type", "invalid_op");

        let err = document_session::rotate_session_page(
            committed.snapshot.id.clone(),
            1,
            9999, // invalid page index
            90,
            app.state(),
            app.state(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "MUTATION_WORKER_FAILED");

        // Next render must succeed via lazy reopen
        let render2 = decode_render(
            document_session::render_session_page(
                committed.snapshot.id.clone(),
                0,
                1.0,
                0,
                1,
                "lazy-reopen-render".to_string(),
                app.state(),
                app.state(),
                app.state(),
            )
            .await
            .unwrap(),
        );
        assert_eq!(render2.generation, 1);

        broker.shutdown().await.unwrap();
    }
}
