use pdfium_render::prelude::*;
use preview_alternative_lib::job_worker::JOB_WORKER_PROTOCOL_VERSION;
use preview_alternative_lib::secure_redaction::{
    SecureRedactionPlan, GEOMETRY_EPSILON, MAX_PIXELS_PER_PAGE, MAX_RASTER_DPI, MIN_RASTER_DPI,
    REQUIRED_SECURE_REDACTION_VERIFICATION_CHECKS,
};
use preview_alternative_lib::secure_redaction_raster::{
    build_lossless_raster_payload_for_page, calculate_raster_dimensions,
    map_pdf_rect_to_device_pixel_rect, render_affected_page_raster, verify_opaque_black_overwrite,
    RedactionAnnotationPolicy, RedactionBackgroundPolicy, RedactionRasterSpec,
    RedactionWidgetFormPolicy, MAX_RENDER_BYTES,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;

// Each high-DPI worker independently holds several bounded raster buffers.
// Keep the two characterizations from racing each other in Rust's default
// parallel test runner; production worker concurrency is unchanged.
static HIGH_DPI_WORKER_TEST_MUTEX: Mutex<()> = Mutex::new(());

fn run_worker(
    directory: &std::path::Path,
    id: u64,
    mut request_body: serde_json::Value,
) -> serde_json::Value {
    // Production requests are authoritative job envelopes. Keep older process
    // test fixtures focused on their command under test while exercising the
    // same required envelope shape.
    if let Some(request) = request_body.as_object_mut() {
        request
            .entry("authoritative_job_id")
            .or_insert_with(|| json!(format!("test-job-{id}")));
        request
            .entry("authoritative_session_id")
            .or_insert_with(|| json!(format!("test-session-{id}")));
    }
    let response = directory.join(format!("worker-response-{id}.json"));
    let request_bytes = serde_json::to_vec(&request_body).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_preview-alternative"))
        .arg("--run-job-worker")
        .arg("--job-request-stdin")
        .arg("--job-response")
        .arg(&response)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&request_bytes)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    serde_json::from_slice(&fs::read(response).unwrap()).unwrap()
}

#[test]
fn ephemeral_job_worker_validates_an_immutable_snapshot_and_exits() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pdf/minimal.pdf"
        ),
        &snapshot,
    )
    .unwrap();
    let response = run_worker(
        directory.path(),
        1,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": "ValidateSnapshot"
        }),
    );
    assert_eq!(response["protocol_version"], JOB_WORKER_PROTOCOL_VERSION);
    assert_eq!(response["result"]["Ok"], "SnapshotValid");
}

#[test]
fn sanitization_inspection_worker_returns_a_bounded_read_only_report_without_output_artifact() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/sanitization/unsupported-active-content.pdf"
        ),
        &snapshot,
    )
    .unwrap();
    let before = fs::read(&snapshot).unwrap();
    let response = run_worker(
        directory.path(),
        2,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "InspectDocumentSanitization": {
                "schema_version": "1.1.0",
                "policy_schema_version": "sanitization-policy-v1",
                "inspection_profile": "minimum-profile-inspection-v1"
            }}
        }),
    );
    let report = &response["result"]["Ok"]["SanitizationInspection"];
    assert_eq!(report["inspectionVersion"], "sanitization-inspection-v1");
    assert_eq!(report["documentFacts"]["xfaDetected"], true);
    assert_eq!(report["documentFacts"]["optionalContentDetected"], true);
    assert_eq!(report["documentFacts"]["richMediaDetected"], true);
    assert!(report["blockingFindings"].as_array().unwrap().len() >= 3);
    let encoded = serde_json::to_vec(report).unwrap();
    for marker in [
        b"SANITIZATION_XFA_PAYLOAD_001".as_slice(),
        b"SANITIZATION_RICHMEDIA_PAYLOAD_001".as_slice(),
        b"SANITIZATION_OPTIONAL_CONTENT_001".as_slice(),
    ] {
        assert!(!encoded.windows(marker.len()).any(|window| window == marker));
    }
    assert_eq!(fs::read(&snapshot).unwrap(), before);
    let file_names: Vec<_> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(file_names.iter().all(|name| {
        let name = name.to_string_lossy();
        name == "snapshot.pdf" || name.starts_with("worker-response-")
    }));
}

#[test]
fn mutation_and_reopen_validation_run_as_separate_ephemeral_workers() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pdf/minimal.pdf"
        ),
        &snapshot,
    )
    .unwrap();

    let mutation = run_worker(
        directory.path(),
        10,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "authoritative_job_id": "worker-test-job",
            "authoritative_session_id": "worker-test-session",
            "command": {
                "MutatePdf": {
                    "recipe": {
                        "RotatePage": {
                            "page_index": 0,
                            "degrees": 90
                        }
                    },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    assert_eq!(
        mutation["result"]["Ok"]["File"],
        directory
            .path()
            .join("mutation-output.pdf")
            .to_string_lossy()
            .as_ref()
    );

    let validation = run_worker(
        directory.path(),
        11,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "ValidateMutationOutput": {
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    assert_eq!(validation["result"]["Ok"], "MutationValidated");
}

#[test]
fn split_and_merge_outputs_are_worker_owned_and_reopen_validated() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    let additional = directory.path().join("merge-input-0.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pdf/minimal.pdf"
        ),
        &snapshot,
    )
    .unwrap();
    fs::copy(&snapshot, &additional).unwrap();

    let split = run_worker(
        directory.path(),
        20,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "SplitPdf": {
                    "ranges": [[0, 0]]
                }
            }
        }),
    );
    let split_path = split["result"]["Ok"]["SplitCopies"]["paths"][0]
        .as_str()
        .unwrap();
    assert_eq!(
        split["result"]["Ok"]["SplitCopies"]["report"]["signaturesInvalidated"],
        false
    );
    assert!(std::path::Path::new(split_path).is_file());
    let split_validation = run_worker(
        directory.path(),
        21,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "ValidateMutationOutput": {
                    "output_name": "split_0_0.pdf"
                }
            }
        }),
    );
    assert_eq!(split_validation["result"]["Ok"], "MutationValidated");

    let merged = run_worker(
        directory.path(),
        22,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MergePdf": {
                    "additional_input_names": ["merge-input-0.pdf"],
                    "output_name": "merge-output.pdf"
                }
            }
        }),
    );
    assert_eq!(
        merged["result"]["Ok"]["MergedCopy"]["path"],
        directory
            .path()
            .join("merge-output.pdf")
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(
        merged["result"]["Ok"]["MergedCopy"]["report"]["signaturesInvalidated"],
        false
    );
    let merge_validation = run_worker(
        directory.path(),
        23,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "ValidateMutationOutput": {
                    "output_name": "merge-output.pdf"
                }
            }
        }),
    );
    assert_eq!(merge_validation["result"]["Ok"], "MutationValidated");
}

/// Over the real worker IPC, split and merge of a signed snapshot say that its
/// signatures are not valid in the outputs.
#[test]
fn split_and_merge_of_a_signed_snapshot_report_lost_signatures() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/sanitization/signature.pdf"
        ),
        &snapshot,
    )
    .unwrap();
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pdf/minimal.pdf"
        ),
        directory.path().join("merge-input-0.pdf"),
    )
    .unwrap();
    let request = |command: serde_json::Value| {
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": command,
        })
    };
    let split = run_worker(
        directory.path(),
        30,
        request(json!({ "SplitPdf": { "ranges": [[0, 0]] } })),
    );
    assert_eq!(
        split["result"]["Ok"]["SplitCopies"]["report"]["signaturesInvalidated"], true,
        "{split}"
    );
    let merged = run_worker(
        directory.path(),
        31,
        request(json!({
            "MergePdf": {
                "additional_input_names": ["merge-input-0.pdf"],
                "output_name": "merge-output.pdf"
            }
        })),
    );
    assert_eq!(
        merged["result"]["Ok"]["MergedCopy"]["report"]["signaturesInvalidated"], true,
        "{merged}"
    );
}

#[test]
fn ephemeral_job_worker_scans_sensitive_data_with_page_geometry_v2() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pdf/reorder-rich.pdf"
        ),
        &snapshot,
    )
    .unwrap();

    let response = run_worker(
        directory.path(),
        30,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "ScanSensitiveData": {
                    "patterns": [{ "kind": "regex", "value": "\\w+" }]
                }
            }
        }),
    );

    assert_eq!(response["protocol_version"], JOB_WORKER_PROTOCOL_VERSION);
    let report = &response["result"]["Ok"]["SensitiveReport"];
    assert_eq!(report["schema_version"], 2);
    let items = report["items"]
        .as_array()
        .expect("items should be an array");
    assert!(!items.is_empty());
    let first = &items[0];
    assert_eq!(first["geometry_status"], "resolved");
    assert!(first["page_geometry"].is_object());
    assert_eq!(first["page_geometry"]["coordinate_space"], "pdf_user_space");
    assert_eq!(first["page_geometry"]["unit"], "pdf_point");
    assert_eq!(first["page_geometry"]["origin"], "bottom_left");
    assert!(!first["source_rects_pdf_points"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn ephemeral_job_worker_rejects_protocol_version_mismatch() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pdf/minimal.pdf"
        ),
        &snapshot,
    )
    .unwrap();

    let old_version = JOB_WORKER_PROTOCOL_VERSION - 1;
    let response = run_worker(
        directory.path(),
        40,
        json!({
            "protocol_version": old_version,
            "snapshot_path": snapshot,
            "credential": null,
            "command": "ValidateSnapshot"
        }),
    );

    assert_eq!(response["protocol_version"], JOB_WORKER_PROTOCOL_VERSION);
    assert_eq!(
        response["result"]["Err"]["code"],
        "SESSION_JOB_WORKER_PROTOCOL_ERROR"
    );
}

#[test]
fn ephemeral_job_worker_executes_plan_secure_redaction() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pdf/minimal.pdf"
        ),
        &snapshot,
    )
    .unwrap();

    let policy = json!({
        "schema_version": "1.0.0",
        "profile": "secure_rasterized_pages_v1",
        "strategy": "rasterized_pages",
        "raster_dpi": 300,
        "appearance": {
            "kind": "solid",
            "color": "black",
            "opacity": 1.0
        },
        "safety_margin_points": 0.0,
        "interactive_content_policy": "strip",
        "signature_policy": "block",
        "encryption_policy": "block"
    });

    let acknowledgements = json!({
        "schema_version": "1.0.0",
        "rasterized_pages_accepted": true,
        "text_search_loss_accepted": true,
        "accessibility_loss_accepted": true,
        "annotation_loss_accepted": true,
        "form_loss_accepted": true,
        "signature_invalidation_accepted": true,
        "encryption_change_accepted": true
    });

    let region = json!({
        "id": "r1",
        "page_index": 0,
        "normalized_top_left_rect": {
            "x": 0.1,
            "y": 0.1,
            "width": 0.2,
            "height": 0.2
        },
        "source": "manual"
    });

    let response = run_worker(
        directory.path(),
        41,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "authoritative_job_id": "worker-test-job",
            "authoritative_session_id": "worker-test-session",
            "command": {
                "PlanSecureRedaction": {
                    "content_generation": 1,
                    "policy": policy.clone(),
                    "acknowledgements": acknowledgements.clone(),
                    "regions": [region.clone()]
                }
            }
        }),
    );

    assert_eq!(response["protocol_version"], JOB_WORKER_PROTOCOL_VERSION);
    let plan = &response["result"]["Ok"]["SecureRedactionPlan"];
    assert_eq!(plan["schema_version"], "1.0.0");
    assert_eq!(plan["plan_version"], "secure_redaction_plan_v2");
    assert_eq!(plan["content_generation"], 1);
    assert!(plan["executable"].as_bool().unwrap());
    assert!(plan["ready_for_execution"].as_bool().unwrap());

    let input_digest = hex_sha256(&snapshot);
    let transform = run_worker(
        directory.path(),
        42,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "authoritative_job_id": "worker-test-job",
            "authoritative_session_id": "worker-test-session",
            "command": {
                "ApplySecureRedaction": {
                    "content_generation": 1,
                    "policy": policy.clone(),
                    "acknowledgements": acknowledgements.clone(),
                    "regions": [region.clone()],
                    "expected_input_digest": input_digest,
                    "expected_plan_digest": plan["plan_digest"],
                    "output_name": "secure-redaction-transform.pdf"
                }
            }
        }),
    );
    let report = &transform["result"]["Ok"]["SecureRedactionTransform"];
    assert_eq!(report["status"], "transformed_unverified");
    assert_eq!(report["affected_pages"], json!([0]));
    assert!(directory
        .path()
        .join("secure-redaction-transform.pdf")
        .is_file());

    // The payload is written as the only PDF image object without a lossy
    // encoder or an implicit resize. Inspect the reopened object itself so a
    // later page-render failure can be localized to placement/sampling rather
    // than payload conversion.
    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let typed_plan: SecureRedactionPlan =
            serde_json::from_value(plan.clone()).map_err(|error| error.to_string())?;
        let source = pdfium
            .load_pdf_from_file(&snapshot, None)
            .map_err(|error| error.to_string())?;
        let expected = build_lossless_raster_payload_for_page(&typed_plan, &source, None, 0, None)
            .map_err(|error| error.to_string())?;
        let output = pdfium
            .load_pdf_from_file(
                &directory.path().join("secure-redaction-transform.pdf"),
                None,
            )
            .map_err(|error| error.to_string())?;
        let page = output.pages().get(0).map_err(|error| error.to_string())?;
        let object = page.objects().get(0).map_err(|error| error.to_string())?;
        let image = object
            .as_image_object()
            .ok_or_else(|| "reopened object is not an image".to_string())?;
        let raw = image
            .get_raw_image()
            .map_err(|error| error.to_string())?
            .to_rgba8();
        assert_eq!(
            (raw.width(), raw.height()),
            (expected.width, expected.height)
        );
        let rect = &expected.region_mappings[0].device_pixel_rect;
        let pixel = raw.get_pixel(
            rect.left as u32 + rect.width / 2,
            rect.top as u32 + rect.height / 2,
        );
        assert_eq!(pixel.0, [0, 0, 0, 255]);
        Ok::<(), String>(())
    })
    .unwrap();

    // A second, terminal worker process has no access to transform PDFium
    // handles or in-memory state. It must reopen the artifact independently.
    let verification = run_worker(
        directory.path(),
        43,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "authoritative_job_id": "worker-test-job",
            "authoritative_session_id": "worker-test-session",
            "command": { "VerifySecureRedaction": {
                "content_generation": 1,
                "policy": policy,
                "acknowledgements": acknowledgements,
                "regions": [region],
                "transform_report": report
            }}
        }),
    );
    let verification_report = &verification["result"]["Ok"]["SecureRedactionVerification"];
    assert_eq!(
        verification_report["verification_version"],
        "secure_redaction_verifier_v1"
    );
    assert_eq!(
        verification_report["is_verified"], true,
        "independent verification diagnostics: {verification_report}"
    );
    assert_eq!(
        verification_report["verification_checks"]
            .as_array()
            .unwrap()[11]["status"],
        "passed"
    );
    assert_eq!(
        verification_report["verification_checks"]
            .as_array()
            .unwrap()
            .len(),
        14
    );
}

fn hex_sha256(path: &std::path::Path) -> String {
    let bytes = fs::read(path).unwrap();
    preview_alternative_lib::hex_lower(Sha256::digest(bytes))
}

fn secure_redaction_request_parts() -> (Value, Value, Value) {
    (
        json!({
            "schema_version": "1.0.0", "profile": "secure_rasterized_pages_v1", "strategy": "rasterized_pages", "raster_dpi": 72,
            "appearance": { "kind": "solid", "color": "black", "opacity": 1.0 }, "safety_margin_points": 0.0,
            "interactive_content_policy": "strip", "signature_policy": "block", "encryption_policy": "block"
        }),
        json!({
            "schema_version": "1.0.0", "rasterized_pages_accepted": true, "text_search_loss_accepted": true,
            "accessibility_loss_accepted": true, "annotation_loss_accepted": true, "form_loss_accepted": true,
            "signature_invalidation_accepted": true, "encryption_change_accepted": true
        }),
        json!([{ "id": "r0", "page_index": 0, "normalized_top_left_rect": { "x": 0.1, "y": 0.1, "width": 0.1, "height": 0.1 }, "source": "manual" }]),
    )
}

#[test]
fn secure_redaction_worker_rejects_stale_digests_and_never_clobbers_artifacts() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/redaction/simple-text.pdf"),
        &snapshot,
    )
    .unwrap();
    let (policy, acknowledgements, regions) = secure_redaction_request_parts();
    let plan_response = run_worker(
        directory.path(),
        160,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "command": { "PlanSecureRedaction": { "content_generation": 1, "policy": policy.clone(), "acknowledgements": acknowledgements.clone(), "regions": regions.clone() } }
        }),
    );
    let plan_digest = plan_response["result"]["Ok"]["SecureRedactionPlan"]["plan_digest"]
        .as_str()
        .unwrap()
        .to_string();
    let actual_input_digest = hex_sha256(&snapshot);
    let apply_request = |expected_input_digest: String, expected_plan_digest: String| {
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "command": { "ApplySecureRedaction": {
                "content_generation": 1, "policy": policy.clone(), "acknowledgements": acknowledgements.clone(), "regions": regions.clone(),
                "expected_input_digest": expected_input_digest, "expected_plan_digest": expected_plan_digest, "output_name": "secure-redaction-transform.pdf"
            }}
        })
    };

    let stale = run_worker(
        directory.path(),
        161,
        apply_request("b".repeat(64), plan_digest.clone()),
    );
    assert_eq!(stale["result"]["Err"]["code"], "REDACTION_PLAN_STALE");
    let final_path = directory.path().join("secure-redaction-transform.pdf");
    assert!(!final_path.exists());

    let mismatched_plan = run_worker(
        directory.path(),
        162,
        apply_request(actual_input_digest.clone(), "c".repeat(64)),
    );
    assert_eq!(
        mismatched_plan["result"]["Err"]["code"],
        "REDACTION_PLAN_DIGEST_MISMATCH"
    );
    assert!(!final_path.exists());

    let preserved = b"must-not-be-overwritten";
    fs::write(&final_path, preserved).unwrap();
    let existing = run_worker(
        directory.path(),
        163,
        apply_request(actual_input_digest.clone(), plan_digest.clone()),
    );
    assert_eq!(
        existing["result"]["Err"]["code"],
        "SESSION_JOB_WORKER_PATH_REJECTED"
    );
    assert_eq!(fs::read(&final_path).unwrap(), preserved);
    fs::remove_file(&final_path).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = directory.path().join("symlink-target.pdf");
        let target_bytes = b"symlink-target-must-remain-unchanged";
        fs::write(&target, target_bytes).unwrap();
        symlink(&target, &final_path).unwrap();
        let symlink_response = run_worker(
            directory.path(),
            164,
            apply_request(actual_input_digest, plan_digest),
        );
        assert_eq!(
            symlink_response["result"]["Err"]["code"],
            "SESSION_JOB_WORKER_PATH_REJECTED"
        );
        assert_eq!(fs::read(&target).unwrap(), target_bytes);
    }

    assert!(fs::read_dir(directory.path()).unwrap().all(|entry| entry
        .unwrap()
        .path()
        .extension()
        .is_none_or(|ext| ext != "tmp")));
}

#[test]
fn secure_redaction_worker_mixes_rasterized_and_imported_pages_in_one_artifact() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/redaction/mixed-secure-redaction-pages.pdf"),
        &snapshot,
    )
    .unwrap();
    let (policy, acknowledgements, regions) = secure_redaction_request_parts();
    let plan_response = run_worker(
        directory.path(),
        170,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "authoritative_job_id": "mixed-transform-job", "authoritative_session_id": "mixed-transform-session",
            "command": { "PlanSecureRedaction": {
                "content_generation": 1, "policy": policy.clone(), "acknowledgements": acknowledgements.clone(), "regions": regions.clone()
            }}
        }),
    );
    let plan = plan_response["result"]["Ok"]["SecureRedactionPlan"].clone();
    assert!(plan["executable"].as_bool().unwrap());
    assert!(plan["ready_for_execution"].as_bool().unwrap());
    assert_eq!(plan["page_plans"][0]["strategy"], "rasterize_page");
    assert_eq!(plan["page_plans"][1]["strategy"], "import_unaffected_page");

    let transform = run_worker(
        directory.path(),
        171,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "authoritative_job_id": "mixed-transform-job", "authoritative_session_id": "mixed-transform-session",
            "command": { "ApplySecureRedaction": {
                "content_generation": 1, "policy": policy, "acknowledgements": acknowledgements, "regions": regions,
                "expected_input_digest": hex_sha256(&snapshot), "expected_plan_digest": plan["plan_digest"],
                "output_name": "secure-redaction-transform.pdf"
            }}
        }),
    );
    let report = &transform["result"]["Ok"]["SecureRedactionTransform"];
    assert_eq!(report["status"], "transformed_unverified");
    assert_eq!(report["affected_pages"], json!([0]));
    assert_eq!(report["unaffected_pages"], json!([1]));
    assert_eq!(report["page_count"], 2);
    assert_eq!(
        report["transform_evidence"]["affected_page_original_objects_not_imported"],
        true
    );
    assert_eq!(
        report["transform_evidence"]["unaffected_pages_imported"],
        true
    );

    let output_path = directory.path().join("secure-redaction-transform.pdf");
    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let typed_plan: SecureRedactionPlan = serde_json::from_value(plan.clone())
            .map_err(|error| error.to_string())?;
        let source = pdfium
            .load_pdf_from_file(&snapshot, None)
            .map_err(|error| error.to_string())?;
        let output = pdfium
            .load_pdf_from_file(&output_path, None)
            .map_err(|error| error.to_string())?;
        assert_eq!(source.pages().len(), 2);
        assert_eq!(output.pages().len(), source.pages().len());

        let source_affected = source.pages().get(0).map_err(|error| error.to_string())?;
        let output_affected = output.pages().get(0).map_err(|error| error.to_string())?;
        assert!(source_affected.text().map_err(|error| error.to_string())?.all().contains("AFFECTED ORIGINAL TEXT MARKER"));
        assert!(source_affected
            .objects()
            .iter()
            .any(|object| object.object_type() == PdfPageObjectType::Text));
        assert!(
            !source_affected.annotations().is_empty(),
            "fixture must retain its controlled link annotation before transform"
        );
        assert!(output_affected
            .text()
            .map_err(|error| error.to_string())?
            .all()
            .trim()
            .is_empty());
        let output_object_types: Vec<_> = output_affected
            .objects()
            .iter()
            .map(|object| object.object_type())
            .collect();
        assert_eq!(output_object_types, vec![PdfPageObjectType::Image]);
        assert!(output_affected.annotations().is_empty());

        let expected = build_lossless_raster_payload_for_page(&typed_plan, &source, None, 0, None)
            .map_err(|error| error.to_string())?;
        let spec = RedactionRasterSpec {
            page_index: 0,
            dpi: typed_plan.policy.raster_dpi,
            rotation: typed_plan.page_plans[0].geometry.rotation,
            viewport_width: expected.width,
            viewport_height: expected.height,
            background_policy: RedactionBackgroundPolicy::OpaqueWhiteV1,
            annotation_policy: RedactionAnnotationPolicy::DoNotRender,
            widget_form_policy: RedactionWidgetFormPolicy::BlockedIfPresent,
        };
        let (actual, _) = render_affected_page_raster(&output_affected, &spec, None)
            .map_err(|error| error.to_string())?;
        for mapping in &expected.region_mappings {
            let rect = &mapping.device_pixel_rect;
            for y in rect.top as u32..rect.top as u32 + rect.height {
                for x in rect.left as u32..rect.left as u32 + rect.width {
                    let offset = ((y * actual.width + x) * 4) as usize;
                    assert_eq!(
                        &actual.pixels[offset..offset + 4],
                        &[0, 0, 0, 255],
                        "saved affected page must retain opaque-black redaction coverage at ({x}, {y})"
                    );
                }
            }
        }

        let source_unaffected = source.pages().get(1).map_err(|error| error.to_string())?;
        let output_unaffected = output.pages().get(1).map_err(|error| error.to_string())?;
        assert!(output_unaffected
            .text()
            .map_err(|error| error.to_string())?
            .all()
            .contains("UNTOUCHED PAGE TEXT MARKER"));
        assert_eq!(source_unaffected.rotation().map_err(|error| error.to_string())?, output_unaffected.rotation().map_err(|error| error.to_string())?);
        for (source_box, output_box) in [
            (
                source_unaffected.boundaries().media().map_err(|error| error.to_string())?,
                output_unaffected.boundaries().media().map_err(|error| error.to_string())?,
            ),
            (
                source_unaffected.boundaries().crop().map_err(|error| error.to_string())?,
                output_unaffected.boundaries().crop().map_err(|error| error.to_string())?,
            ),
        ] {
            assert!((source_box.bounds.left().value - output_box.bounds.left().value).abs() <= 1e-6);
            assert!((source_box.bounds.bottom().value - output_box.bounds.bottom().value).abs() <= 1e-6);
            assert!((source_box.bounds.right().value - output_box.bounds.right().value).abs() <= 1e-6);
            assert!((source_box.bounds.top().value - output_box.bounds.top().value).abs() <= 1e-6);
        }
        let landmark = output_unaffected
            .render(600, 800, None)
            .map_err(|error| error.to_string())?
            .as_rgba_bytes();
        let landmark_offset = ((630 * 600 + 470) * 4) as usize;
        assert!(
            landmark[landmark_offset] < 30
                && landmark[landmark_offset + 1] > 220
                && landmark[landmark_offset + 2] < 30,
            "unaffected page's deterministic green landmark must survive import"
        );
        Ok::<(), String>(())
    })
    .unwrap();
}

#[test]
fn secure_redaction_worker_emits_a_full_rewrite_without_a_prev_chain() {
    // The source deliberately contains the literal `/Prev` inside a stream;
    // inspect the parsed trailer instead of treating byte presence as proof.
    let (directory, _) = transform_single_page_geometry_fixture("stream-literal-prev.pdf", 180);
    let source = fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/redaction/stream-literal-prev.pdf"),
    )
    .unwrap();
    let output_path = directory.path().join("secure-redaction-transform.pdf");
    let output = fs::read(&output_path).unwrap();
    assert!(output.starts_with(b"%PDF-"));
    assert!(!output.starts_with(&source));
    assert!(!output.windows(source.len()).any(|window| window == source));

    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        pdfium
            .load_pdf_from_file(&output_path, None)
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
    .unwrap();
    let output_doc = lopdf::Document::load(&output_path).expect("lopdf must reopen full rewrite");
    assert!(
        output_doc.trailer.get(b"Prev").is_err(),
        "output trailer must not retain a prior-revision chain"
    );
}

#[test]
fn secure_redaction_worker_full_rewrite_drops_incremental_unreachable_objects() {
    let source_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/redaction/incremental-revision.pdf");
    let source = fs::read(&source_path).unwrap();
    assert!(source
        .windows(b"UNREACHABLE_OLD_OBJECT_MARKER".len())
        .any(|window| window == b"UNREACHABLE_OLD_OBJECT_MARKER"));

    let (directory, plan) = transform_single_page_geometry_fixture("incremental-revision.pdf", 190);
    assert!(plan["executable"].as_bool().unwrap());
    assert!(plan["ready_for_execution"].as_bool().unwrap());
    let output_path = directory.path().join("secure-redaction-transform.pdf");
    let output = fs::read(&output_path).unwrap();
    assert!(output.starts_with(b"%PDF-"));
    assert!(!output.windows(source.len()).any(|window| window == source));
    assert!(
        !output
            .windows(b"UNREACHABLE_OLD_OBJECT_MARKER".len())
            .any(|window| window == b"UNREACHABLE_OLD_OBJECT_MARKER"),
        "unreachable payload from the source revision must not be carried into the new document"
    );

    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let output_doc = pdfium
            .load_pdf_from_file(&output_path, None)
            .map_err(|error| error.to_string())?;
        assert_eq!(output_doc.pages().len(), 1);
        Ok::<(), String>(())
    })
    .unwrap();
    let output_doc = lopdf::Document::load(&output_path).expect("lopdf must reopen full rewrite");
    assert!(
        output_doc.trailer.get(b"Prev").is_err(),
        "output trailer must not retain a prior-revision chain"
    );
}

/// Test-only record of a production worker protocol pipeline. In particular,
/// verification is deliberately not part of the transform worker invocation:
/// callers must invoke `verify()` after the transform process has exited.
struct SecureRedactionWorkerPipeline {
    directory: tempfile::TempDir,
    snapshot: PathBuf,
    policy: Value,
    acknowledgements: Value,
    regions: Value,
    plan: Value,
    transform_report: Value,
    raster_characterization: Option<(u32, u32, u64, usize)>,
    job_id: String,
    session_id: String,
}

impl SecureRedactionWorkerPipeline {
    fn output_path(&self) -> PathBuf {
        self.directory
            .path()
            .join(preview_alternative_lib::job_worker::SECURE_REDACTION_TRANSFORM_OUTPUT_NAME)
    }

    fn verify(&self, id: u64, transform_report: Value) -> Value {
        let response = run_worker(
            self.directory.path(),
            id,
            json!({
                "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
                "snapshot_path": self.snapshot,
                "credential": null,
                "authoritative_job_id": self.job_id,
                "authoritative_session_id": self.session_id,
                "command": { "VerifySecureRedaction": {
                    "content_generation": 1,
                    "policy": self.policy,
                    "acknowledgements": self.acknowledgements,
                    "regions": self.regions,
                    "transform_report": transform_report
                }}
            }),
        );
        response["result"]["Ok"]["SecureRedactionVerification"].clone()
    }

    fn verify_untouched(&self, id: u64) -> Value {
        self.verify(id, self.transform_report.clone())
    }
}

fn assert_all_required_verification_checks_passed(verification: &Value) {
    assert_eq!(
        verification["verification_version"], "secure_redaction_verifier_v1",
        "verification report: {verification}"
    );
    assert_eq!(
        verification["is_verified"], true,
        "verification report: {verification}"
    );
    assert!(
        verification["blockers"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "verification report: {verification}"
    );
    let checks = verification["verification_checks"]
        .as_array()
        .expect("production verifier must return checks");
    assert_eq!(
        checks.len(),
        REQUIRED_SECURE_REDACTION_VERIFICATION_CHECKS.len(),
        "verification report: {verification}"
    );
    for (check, expected_code) in checks
        .iter()
        .zip(REQUIRED_SECURE_REDACTION_VERIFICATION_CHECKS)
    {
        assert_eq!(
            check["code"], expected_code,
            "verification report: {verification}"
        );
        assert_eq!(
            check["status"], "passed",
            "verification report: {verification}"
        );
    }
}

/// Characterizes the bounded, non-sensitive dimensions that the production
/// planner and raster authority derive for the simple fixture before its
/// transform worker is started.
fn assert_simple_fixture_runnable_at_dpi(plan: &Value, dpi: u32) -> (u32, u32, u64, usize) {
    let typed_plan: SecureRedactionPlan =
        serde_json::from_value(plan.clone()).expect("worker plan must deserialize");
    assert_eq!(typed_plan.policy.raster_dpi, dpi, "plan: {plan}");
    let affected_page = typed_plan
        .page_plans
        .iter()
        .find(|page| page.page_index == 0)
        .expect("simple fixture must plan page zero");
    let (width, height) = calculate_raster_dimensions(&affected_page.geometry, dpi)
        .expect("simple fixture must fit the production raster resource policy");
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .expect("simple fixture pixel count must not overflow");
    let rgba_bytes = usize::try_from(pixels)
        .expect("simple fixture pixel count must fit usize")
        .checked_mul(4)
        .expect("simple fixture RGBA byte count must not overflow");
    assert!(
        pixels <= MAX_PIXELS_PER_PAGE,
        "DPI {dpi}: {width}x{height} = {pixels} pixels exceeds production per-page limit {MAX_PIXELS_PER_PAGE}"
    );
    assert!(
        rgba_bytes <= MAX_RENDER_BYTES,
        "DPI {dpi}: {rgba_bytes} RGBA bytes exceeds production render limit {MAX_RENDER_BYTES}"
    );
    (width, height, pixels, rgba_bytes)
}

/// Reads only PDF geometry and raster metadata from the serialized artifact.
/// Its diagnostic intentionally contains no document text or image payload.
fn high_dpi_observation_diagnostics(
    pipeline: &SecureRedactionWorkerPipeline,
    dpi: u32,
    expected_width: u32,
    expected_height: u32,
    pixels: u64,
    rgba_bytes: usize,
) -> String {
    let typed_plan: SecureRedactionPlan =
        serde_json::from_value(pipeline.plan.clone()).expect("worker plan must deserialize");
    let geometry = &typed_plan.page_plans[0].geometry;
    let expected = &geometry.effective_box;
    let output_size = fs::metadata(pipeline.output_path())
        .expect("transformed artifact metadata must be available")
        .len();
    let (actual, embedded_width, embedded_height) =
        preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
            let output = pdfium
                .load_pdf_from_file(&pipeline.output_path(), None)
                .map_err(|error| error.to_string())?;
            let page = output.pages().get(0).map_err(|error| error.to_string())?;
            let object = page.objects().get(0).map_err(|error| error.to_string())?;
            let bounds = object
                .bounds()
                .map_err(|error| error.to_string())?
                .to_rect();
            let image = object
                .as_image_object()
                .ok_or_else(|| "affected output object must be an image".to_string())?;
            let raw = image
                .get_raw_image()
                .map_err(|error| error.to_string())?
                .to_rgba8();
            Ok::<_, String>((
                (
                    bounds.left().value as f64,
                    bounds.bottom().value as f64,
                    bounds.right().value as f64,
                    bounds.top().value as f64,
                ),
                raw.width(),
                raw.height(),
            ))
        })
        .expect("artifact must expose its affected PDFium image observation");
    assert_eq!(
        (embedded_width, embedded_height),
        (expected_width, expected_height),
        "DPI {dpi}: actual embedded dimensions must equal calculate_raster_dimensions()"
    );

    let expected_edges = [
        expected.left,
        expected.bottom,
        expected.left + expected.width,
        expected.bottom + expected.height,
    ];
    let actual_edges = [actual.0, actual.1, actual.2, actual.3];
    let page_coordinate_scale = expected_edges
        .into_iter()
        .chain([expected.width, expected.height, 1.0])
        .map(f64::abs)
        .fold(1.0_f64, f64::max);
    let f32_scale = page_coordinate_scale as f32;
    let ulp_tolerance = (f32::from_bits(f32_scale.to_bits() + 1) as f64) - f32_scale as f64;
    let deltas: Vec<f64> = actual_edges
        .iter()
        .zip(expected_edges.iter())
        .map(|(actual, expected)| actual - expected)
        .collect();
    let ratios: Vec<f64> = deltas
        .iter()
        .map(|delta| delta.abs() / ulp_tolerance)
        .collect();
    format!(
        "DPI={dpi}; page_coordinate_scale={page_coordinate_scale:.12}; expected left/bottom/right/top=({:.12}, {:.12}, {:.12}, {:.12}); actual left/bottom/right/top=({:.12}, {:.12}, {:.12}, {:.12}); delta per edge=({:.12}, {:.12}, {:.12}, {:.12}); derived_f32_ulp_tolerance={ulp_tolerance:.12}; delta/tolerance ratio=({:.3}, {:.3}, {:.3}, {:.3}); raster width={expected_width}; raster height={expected_height}; pixels/page={pixels}; raw RGBA bytes={rgba_bytes}; output artifact size={output_size}; rotation={:?}",
        expected_edges[0], expected_edges[1], expected_edges[2], expected_edges[3],
        actual_edges[0], actual_edges[1], actual_edges[2], actual_edges[3],
        deltas[0], deltas[1], deltas[2], deltas[3],
        ratios[0], ratios[1], ratios[2], ratios[3],
        geometry.rotation,
    )
}

fn verification_check<'a>(verification: &'a Value, code: &str) -> &'a Value {
    verification["verification_checks"]
        .as_array()
        .expect("production verifier must return checks")
        .iter()
        .find(|check| check["code"] == code)
        .unwrap_or_else(|| panic!("missing production verification check {code}: {verification}"))
}

fn run_secure_redaction_worker_pipeline(
    fixture: &str,
    regions: Value,
    id: u64,
) -> SecureRedactionWorkerPipeline {
    run_secure_redaction_worker_pipeline_at_dpi(fixture, regions, id, 72)
}

fn run_secure_redaction_worker_pipeline_at_dpi(
    fixture: &str,
    regions: Value,
    id: u64,
    raster_dpi: u32,
) -> SecureRedactionWorkerPipeline {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/redaction")
            .join(fixture),
        &snapshot,
    )
    .unwrap();
    let (mut policy, acknowledgements, _) = secure_redaction_request_parts();
    policy["raster_dpi"] = json!(raster_dpi);
    let job_id = format!("acceptance-job-{id}");
    let session_id = format!("acceptance-session-{id}");
    let plan_response = run_worker(
        directory.path(),
        id,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "authoritative_job_id": job_id,
            "authoritative_session_id": session_id,
            "command": { "PlanSecureRedaction": {
                "content_generation": 1,
                "policy": policy,
                "acknowledgements": acknowledgements,
                "regions": regions
            }}
        }),
    );
    let plan = plan_response["result"]["Ok"]["SecureRedactionPlan"].clone();
    assert!(plan["executable"].as_bool().unwrap(), "plan: {plan}");
    assert!(
        plan["ready_for_execution"].as_bool().unwrap(),
        "plan: {plan}"
    );
    // This must happen before the transform worker begins: the high-DPI
    // acceptance fixture is only run when its real planned geometry fits the
    // current production resource envelope.
    let raster_characterization = (fixture == "simple-text.pdf"
        && (raster_dpi == 450 || raster_dpi == MAX_RASTER_DPI))
        .then(|| assert_simple_fixture_runnable_at_dpi(&plan, raster_dpi));
    let transform_response = run_worker(
        directory.path(),
        id + 1,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "authoritative_job_id": job_id,
            "authoritative_session_id": session_id,
            "command": { "ApplySecureRedaction": {
                "content_generation": 1,
                "policy": policy,
                "acknowledgements": acknowledgements,
                "regions": regions,
                "expected_input_digest": hex_sha256(&snapshot),
                "expected_plan_digest": plan["plan_digest"],
                "output_name": preview_alternative_lib::job_worker::SECURE_REDACTION_TRANSFORM_OUTPUT_NAME
            }}
        }),
    );
    let transform_report = transform_response["result"]["Ok"]["SecureRedactionTransform"].clone();
    assert_eq!(transform_report["status"], "transformed_unverified");
    assert!(directory
        .path()
        .join(preview_alternative_lib::job_worker::SECURE_REDACTION_TRANSFORM_OUTPUT_NAME)
        .is_file());
    SecureRedactionWorkerPipeline {
        directory,
        snapshot,
        policy,
        acknowledgements,
        regions,
        plan,
        transform_report,
        raster_characterization,
        job_id,
        session_id,
    }
}

fn single_page_acceptance_regions() -> Value {
    json!([{
        "id": "r0",
        "page_index": 0,
        "normalized_top_left_rect": { "x": 0.1, "y": 0.1, "width": 0.1, "height": 0.1 },
        "source": "manual"
    }])
}

/// Changes exactly one opaque-black pixel in the affected page's embedded
/// raster. The coordinate is derived from the canonical plan payload rather
/// than being a hard-coded PDF/device coordinate.
fn corrupt_one_covered_raster_pixel(pipeline: &SecureRedactionWorkerPipeline) -> (u32, u32) {
    let typed_plan: SecureRedactionPlan = serde_json::from_value(pipeline.plan.clone()).unwrap();
    let output_path = pipeline.output_path();
    let staging_path = pipeline
        .directory
        .path()
        .join("corrupted-raster-artifact.pdf");
    let coordinate = preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let source = pdfium
            .load_pdf_from_file(&pipeline.snapshot, None)
            .map_err(|error| error.to_string())?;
        let expected = build_lossless_raster_payload_for_page(&typed_plan, &source, None, 0, None)
            .map_err(|error| error.to_string())?;
        let rect = &expected.region_mappings[0].device_pixel_rect;
        assert!(
            rect.width >= 3 && rect.height >= 3,
            "coverage rect must have an interior pixel"
        );
        let x = rect.left as u32 + rect.width / 2;
        let y = rect.top as u32 + rect.height / 2;
        assert!(
            x > rect.left as u32
                && x < rect.left as u32 + rect.width - 1
                && y > rect.top as u32
                && y < rect.top as u32 + rect.height - 1,
            "mutation coordinate must be strictly inside canonical coverage"
        );

        let output = pdfium
            .load_pdf_from_file(&output_path, None)
            .map_err(|error| error.to_string())?;
        let mut page = output.pages().get(0).map_err(|error| error.to_string())?;
        let mut object = page
            .objects_mut()
            .get(0)
            .map_err(|error| error.to_string())?;
        let image = object
            .as_image_object_mut()
            .ok_or_else(|| "affected output object must be an image".to_string())?;
        let mut raw = image
            .get_raw_image()
            .map_err(|error| error.to_string())?
            .to_rgba8();
        assert_eq!(
            (raw.width(), raw.height()),
            (expected.width, expected.height)
        );
        assert_eq!(raw.get_pixel(x, y).0, [0, 0, 0, 255]);
        raw.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
        image
            .set_image(&image::DynamicImage::ImageRgba8(raw))
            .map_err(|error| error.to_string())?;
        page.regenerate_content()
            .map_err(|error| error.to_string())?;
        output
            .save_to_file(&staging_path)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>((x, y))
    })
    .unwrap();
    fs::rename(&staging_path, &output_path).unwrap();
    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let output = pdfium
            .load_pdf_from_file(&output_path, None)
            .map_err(|error| error.to_string())?;
        let page = output.pages().get(0).map_err(|error| error.to_string())?;
        let object = page.objects().get(0).map_err(|error| error.to_string())?;
        let image = object
            .as_image_object()
            .ok_or_else(|| "serialized affected output object must be an image".to_string())?;
        assert_eq!(
            image
                .get_raw_image()
                .map_err(|error| error.to_string())?
                .to_rgba8()
                .get_pixel(coordinate.0, coordinate.1)
                .0,
            [255, 255, 255, 255],
            "serialized embedded raster must retain the one-pixel mutation"
        );
        Ok::<_, String>(())
    })
    .unwrap();
    coordinate
}

/// Mirrors the sole affected-page image about the effective page's vertical
/// center. The axis-aligned bounds and embedded bytes remain unchanged, but
/// asymmetric canonical content moves in the reopened render.
fn mirror_affected_image_placement(pipeline: &SecureRedactionWorkerPipeline) {
    let output_path = pipeline.output_path();
    let staging_path = pipeline
        .directory
        .path()
        .join("mirrored-placement-artifact.pdf");
    let original_pixels = preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let output = pdfium
            .load_pdf_from_file(&output_path, None)
            .map_err(|error| error.to_string())?;
        let mut page = output.pages().get(0).map_err(|error| error.to_string())?;
        let mut object = page
            .objects_mut()
            .get(0)
            .map_err(|error| error.to_string())?;
        let bounds = object
            .bounds()
            .map_err(|error| error.to_string())?
            .to_rect();
        let raw = object
            .as_image_object()
            .ok_or_else(|| "affected output object must be an image".to_string())?
            .get_raw_image()
            .map_err(|error| error.to_string())?
            .to_rgba8()
            .into_raw();
        object
            .transform(
                -1.0,
                0.0,
                0.0,
                1.0,
                bounds.left().value + bounds.right().value,
                0.0,
            )
            .map_err(|error| error.to_string())?;
        let mirrored_bounds = object
            .bounds()
            .map_err(|error| error.to_string())?
            .to_rect();
        assert!((mirrored_bounds.left().value - bounds.left().value).abs() <= 1e-6);
        assert!((mirrored_bounds.right().value - bounds.right().value).abs() <= 1e-6);
        assert!((mirrored_bounds.bottom().value - bounds.bottom().value).abs() <= 1e-6);
        assert!((mirrored_bounds.top().value - bounds.top().value).abs() <= 1e-6);
        page.regenerate_content()
            .map_err(|error| error.to_string())?;
        output
            .save_to_file(&staging_path)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(raw)
    })
    .unwrap();
    fs::rename(&staging_path, &output_path).unwrap();
    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let output = pdfium
            .load_pdf_from_file(&output_path, None)
            .map_err(|error| error.to_string())?;
        let page = output.pages().get(0).map_err(|error| error.to_string())?;
        let object = page.objects().get(0).map_err(|error| error.to_string())?;
        let serialized_pixels = object
            .as_image_object()
            .ok_or_else(|| "serialized affected output object must be an image".to_string())?
            .get_raw_image()
            .map_err(|error| error.to_string())?
            .to_rgba8()
            .into_raw();
        assert_eq!(serialized_pixels, original_pixels);
        Ok::<_, String>(())
    })
    .unwrap();
}

/// Moves the affected image by a value intentionally far beyond the f32 ULP
/// observation budget. The embedded raster remains intact; this isolates the
/// structural page-object placement check.
fn translate_affected_image_placement(
    pipeline: &SecureRedactionWorkerPipeline,
    delta_x: f32,
    delta_y: f32,
) {
    let output_path = pipeline.output_path();
    let staging_path = pipeline
        .directory
        .path()
        .join("translated-placement-artifact.pdf");
    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let output = pdfium
            .load_pdf_from_file(&output_path, None)
            .map_err(|error| error.to_string())?;
        let mut page = output.pages().get(0).map_err(|error| error.to_string())?;
        let mut object = page
            .objects_mut()
            .get(0)
            .map_err(|error| error.to_string())?;
        object
            .transform(1.0, 0.0, 0.0, 1.0, delta_x, delta_y)
            .map_err(|error| error.to_string())?;
        page.regenerate_content()
            .map_err(|error| error.to_string())?;
        output
            .save_to_file(&staging_path)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(())
    })
    .unwrap();
    fs::rename(&staging_path, &output_path).unwrap();
}

fn transform_single_page_geometry_fixture(fixture: &str, id: u64) -> (tempfile::TempDir, Value) {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/redaction")
            .join(fixture),
        &snapshot,
    )
    .unwrap();
    let policy = json!({
        "schema_version": "1.0.0", "profile": "secure_rasterized_pages_v1", "strategy": "rasterized_pages", "raster_dpi": 72,
        "appearance": { "kind": "solid", "color": "black", "opacity": 1.0 }, "safety_margin_points": 0.0,
        "interactive_content_policy": "strip", "signature_policy": "block", "encryption_policy": "block"
    });
    let acknowledgements = json!({
        "schema_version": "1.0.0", "rasterized_pages_accepted": true, "text_search_loss_accepted": true,
        "accessibility_loss_accepted": true, "annotation_loss_accepted": true, "form_loss_accepted": true,
        "signature_invalidation_accepted": true, "encryption_change_accepted": true
    });
    let regions = json!([{ "id": "r0", "page_index": 0, "normalized_top_left_rect": { "x": 0.1, "y": 0.1, "width": 0.1, "height": 0.1 }, "source": "manual" }]);
    let plan_response = run_worker(
        directory.path(),
        id,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "authoritative_job_id": "geometry-test-job", "authoritative_session_id": "geometry-test-session",
            "command": { "PlanSecureRedaction": { "content_generation": 1, "policy": policy.clone(), "acknowledgements": acknowledgements.clone(), "regions": regions.clone() } }
        }),
    );
    let plan = plan_response["result"]["Ok"]["SecureRedactionPlan"].clone();
    assert!(plan["executable"].as_bool().unwrap());
    let expected_plan_digest = plan["plan_digest"].as_str().unwrap().to_string();
    let transformed = run_worker(
        directory.path(),
        id + 1,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "authoritative_job_id": "geometry-test-job", "authoritative_session_id": "geometry-test-session",
            "command": { "ApplySecureRedaction": {
                "content_generation": 1, "policy": policy, "acknowledgements": acknowledgements, "regions": regions,
                "expected_input_digest": hex_sha256(&snapshot), "expected_plan_digest": expected_plan_digest, "output_name": "secure-redaction-transform.pdf"
            }}
        }),
    );
    assert_eq!(
        transformed["result"]["Ok"]["SecureRedactionTransform"]["status"],
        "transformed_unverified"
    );
    (directory, plan)
}

#[test]
fn secure_redaction_worker_round_trips_rotated_page_geometry() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/redaction/rotations.pdf"
        ),
        &snapshot,
    )
    .unwrap();
    let policy = json!({
        "schema_version": "1.0.0", "profile": "secure_rasterized_pages_v1", "strategy": "rasterized_pages", "raster_dpi": 72,
        "appearance": { "kind": "solid", "color": "black", "opacity": 1.0 }, "safety_margin_points": 0.0,
        "interactive_content_policy": "strip", "signature_policy": "block", "encryption_policy": "block"
    });
    let acknowledgements = json!({
        "schema_version": "1.0.0", "rasterized_pages_accepted": true, "text_search_loss_accepted": true,
        "accessibility_loss_accepted": true, "annotation_loss_accepted": true, "form_loss_accepted": true,
        "signature_invalidation_accepted": true, "encryption_change_accepted": true
    });
    let regions: Vec<_> = (0..4)
        .map(|page_index| json!({
            "id": format!("r{page_index}"), "page_index": page_index,
            "normalized_top_left_rect": { "x": 0.7, "y": 0.7, "width": 0.1, "height": 0.1 }, "source": "manual"
        }))
        .collect();
    let plan_response = run_worker(
        directory.path(),
        50,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "authoritative_job_id": "rotation-test-job", "authoritative_session_id": "rotation-test-session",
            "command": { "PlanSecureRedaction": { "content_generation": 1, "policy": policy.clone(), "acknowledgements": acknowledgements.clone(), "regions": regions.clone() } }
        }),
    );
    let plan = &plan_response["result"]["Ok"]["SecureRedactionPlan"];
    assert!(plan["executable"].as_bool().unwrap());
    let transform_response = run_worker(
        directory.path(),
        51,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "authoritative_job_id": "rotation-test-job", "authoritative_session_id": "rotation-test-session",
            "command": { "ApplySecureRedaction": {
                "content_generation": 1, "policy": policy.clone(), "acknowledgements": acknowledgements.clone(), "regions": regions.clone(),
                "expected_input_digest": hex_sha256(&snapshot), "expected_plan_digest": plan["plan_digest"], "output_name": "secure-redaction-transform.pdf"
            }}
        }),
    );
    assert_eq!(
        transform_response["result"]["Ok"]["SecureRedactionTransform"]["status"],
        "transformed_unverified"
    );
    let verification_response = run_worker(
        directory.path(),
        52,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION, "snapshot_path": snapshot, "credential": null,
            "authoritative_job_id": "rotation-test-job", "authoritative_session_id": "rotation-test-session",
            "command": { "VerifySecureRedaction": {
                "content_generation": 1, "policy": policy, "acknowledgements": acknowledgements, "regions": regions,
                "transform_report": transform_response["result"]["Ok"]["SecureRedactionTransform"]
            }}
        }),
    );
    let verification = &verification_response["result"]["Ok"]["SecureRedactionVerification"];
    assert_eq!(verification["is_verified"], true, "{verification}");

    let output_path = directory.path().join("secure-redaction-transform.pdf");
    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
        let typed_plan: SecureRedactionPlan = serde_json::from_value(plan.clone())
            .map_err(|error| error.to_string())?;
        let source = pdfium
            .load_pdf_from_file(&snapshot, None)
            .map_err(|error| error.to_string())?;
        let output = pdfium
            .load_pdf_from_file(&output_path, None)
            .map_err(|error| error.to_string())?;
        for (page_index, rotation) in [
            PdfPageRenderRotation::None,
            PdfPageRenderRotation::Degrees90,
            PdfPageRenderRotation::Degrees180,
            PdfPageRenderRotation::Degrees270,
        ]
        .into_iter()
        .enumerate()
        {
            let page = output
                .pages()
                .get(page_index as u16)
                .map_err(|error| error.to_string())?;
            let media = page
                .boundaries()
                .media()
                .map_err(|error| error.to_string())?;
            assert!((media.bounds.left().value - 0.0).abs() <= 1e-6);
            assert!((media.bounds.bottom().value - 0.0).abs() <= 1e-6);
            assert!((media.bounds.right().value - 600.0).abs() <= 1e-6);
            assert!((media.bounds.top().value - 800.0).abs() <= 1e-6);
            assert_eq!(
                page.rotation().map_err(|error| error.to_string())?,
                rotation
            );

            let expected = build_lossless_raster_payload_for_page(&typed_plan, &source, None,
                page_index as u32,
                None,
            )
            .map_err(|error| error.to_string())?;
            let spec = RedactionRasterSpec {
                page_index: page_index as u32,
                dpi: typed_plan.policy.raster_dpi,
                rotation: typed_plan.page_plans[page_index].geometry.rotation,
                viewport_width: expected.width,
                viewport_height: expected.height,
                background_policy: RedactionBackgroundPolicy::OpaqueWhiteV1,
                annotation_policy: RedactionAnnotationPolicy::DoNotRender,
                widget_form_policy: RedactionWidgetFormPolicy::BlockedIfPresent,
            };
            let (actual, output_config) = render_affected_page_raster(&page, &spec, None)
                .map_err(|error| error.to_string())?;
            for mapping in &expected.region_mappings {
                let canonical = typed_plan.page_plans[page_index]
                    .canonical_regions
                    .iter()
                    .find(|region| region.region_id == mapping.canonical_region_id)
                    .expect("canonical mapping must remain plan-bound");
                let (output_rect, _) = map_pdf_rect_to_device_pixel_rect(
                    &page,
                    &canonical.applied_pdf_point_rect,
                    &output_config,
                    actual.width,
                    actual.height,
                )
                .map_err(|error| error.to_string())?;
                verify_opaque_black_overwrite(&actual, &[output_rect])
                    .map_err(|error| error.to_string())?;
                let rect = &canonical.applied_pdf_point_rect;
                for (x, y) in [
                    (rect.left, rect.bottom),
                    (rect.left + rect.width, rect.bottom),
                    (rect.left, rect.bottom + rect.height),
                    (rect.left + rect.width, rect.bottom + rect.height),
                ] {
                    let (pixel_x, pixel_y) = page
                        .points_to_pixels(
                            PdfPoints::new(x as f32),
                            PdfPoints::new(y as f32),
                            &output_config,
                        )
                        .map_err(|error| error.to_string())?;
                    let (roundtrip_x, roundtrip_y) = page
                        .pixels_to_points(pixel_x, pixel_y, &output_config)
                        .map_err(|error| error.to_string())?;
                    assert!((roundtrip_x.value as f64 - x).abs() <= 1e-3);
                    assert!((roundtrip_y.value as f64 - y).abs() <= 1e-3);
                }
                let rect = &mapping.device_pixel_rect;
                for y in rect.top as u32..(rect.top as u32 + rect.height) {
                    for x in rect.left as u32..(rect.left as u32 + rect.width) {
                        let offset = ((y * actual.width + x) * 4) as usize;
                        assert_eq!(
                            &actual.pixels[offset..offset + 4],
                            &[0, 0, 0, 255],
                            "saved artifact must preserve opaque-black coverage for page {page_index} at ({x}, {y})"
                        );
                    }
                }
            }
            let landmark = (0..expected.height)
                .flat_map(|y| (0..expected.width).map(move |x| (x, y)))
                .find(|(x, y)| {
                    let in_redaction = expected.region_mappings.iter().any(|mapping| {
                        let rect = &mapping.device_pixel_rect;
                        *x >= rect.left as u32
                            && *x < rect.left as u32 + rect.width
                            && *y >= rect.top as u32
                            && *y < rect.top as u32 + rect.height
                    });
                    let offset = ((*y * expected.width + *x) * 4) as usize;
                    !in_redaction && expected.pixels[offset] < 128
                })
                .expect("source fixture must contain a non-redacted dark landmark");
            let offset = ((landmark.1 * expected.width + landmark.0) * 4) as usize;
            for channel in 0..3 {
                assert!(
                    (actual.pixels[offset + channel] as i16 - expected.pixels[offset + channel] as i16)
                        .abs()
                        <= 8,
                    "saved output changed rotation/orientation at page {page_index}, landmark {landmark:?}"
                );
            }
        }
        Ok::<(), String>(())
    })
    .unwrap();
}

#[test]
fn secure_redaction_worker_round_trips_crop_and_nonzero_origins() {
    for (offset, fixture) in [
        "cropbox-mediabox-diff.pdf",
        "explicit-print-boxes.pdf",
        "nonzero-origin.pdf",
        "negative-origin.pdf",
    ]
    .into_iter()
    .enumerate()
    {
        let (directory, plan) =
            transform_single_page_geometry_fixture(fixture, 70 + (offset as u64 * 2));
        let expected = &plan["page_plans"][0]["geometry"];
        let output_path = directory.path().join("secure-redaction-transform.pdf");
        preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| {
            let output = pdfium
                .load_pdf_from_file(&output_path, None)
                .map_err(|error| error.to_string())?;
            let page = output.pages().get(0).map_err(|error| error.to_string())?;
            let media = page
                .boundaries()
                .media()
                .map_err(|error| error.to_string())?;
            let assert_box = |actual: PdfRect, expected: &Value| {
                assert!(
                    (actual.left().value as f64 - expected["left"].as_f64().unwrap()).abs() <= 1e-6
                );
                assert!(
                    (actual.bottom().value as f64 - expected["bottom"].as_f64().unwrap()).abs()
                        <= 1e-6
                );
                assert!(
                    (actual.right().value as f64
                        - (expected["left"].as_f64().unwrap()
                            + expected["width"].as_f64().unwrap()))
                    .abs()
                        <= 1e-6
                );
                assert!(
                    (actual.top().value as f64
                        - (expected["bottom"].as_f64().unwrap()
                            + expected["height"].as_f64().unwrap()))
                    .abs()
                        <= 1e-6
                );
            };
            assert_box(media.bounds, &expected["media_box"]);
            match (&expected["crop_box"], page.boundaries().crop()) {
                (Value::Null, Err(_)) => {}
                (expected_crop, Ok(actual_crop)) => assert_box(actual_crop.bounds, expected_crop),
                _ => panic!("saved CropBox presence must match canonical geometry"),
            }
            for (name, expected_box, actual_box) in [
                ("TrimBox", &expected["trim_box"], page.boundaries().trim()),
                (
                    "BleedBox",
                    &expected["bleed_box"],
                    page.boundaries().bleed(),
                ),
                ("ArtBox", &expected["art_box"], page.boundaries().art()),
            ] {
                match (expected_box, actual_box) {
                    (Value::Null, Err(_)) => {}
                    (expected, Ok(actual)) => assert_box(actual.bounds, expected),
                    _ => panic!("saved {name} presence must match canonical geometry"),
                }
            }
            Ok::<(), String>(())
        })
        .unwrap();
    }
}

#[test]
fn secure_redaction_supported_geometry_fixtures_pass_separate_verifier_acceptance() {
    // Exercise each rotation as its own Plan -> Transform -> terminal Verify
    // pipeline. The remaining pages are intentionally retained as unaffected
    // pages, so this also keeps the import-equivalence verifier path covered.
    for (offset, (rotation, page_index)) in [(0, 0), (90, 1), (180, 2), (270, 3)]
        .into_iter()
        .enumerate()
    {
        let pipeline = run_secure_redaction_worker_pipeline(
            "rotations.pdf",
            json!([
                {
                    "id": format!("rotation-{rotation}"),
                    "page_index": page_index,
                    "normalized_top_left_rect": { "x": 0.7, "y": 0.7, "width": 0.1, "height": 0.1 },
                    "source": "manual"
                },
                {
                    "id": format!("rotation-{rotation}-edge"),
                    "page_index": page_index,
                    "normalized_top_left_rect": { "x": 0.82, "y": 0.03, "width": 0.16, "height": 0.08 },
                    "source": "manual"
                }
            ]),
            300 + (offset as u64 * 10),
        );
        assert_eq!(
            pipeline.plan["page_plans"][page_index]["geometry"]["rotation"], rotation,
            "fixture page must retain its claimed rotation"
        );
        assert_all_required_verification_checks_passed(
            &pipeline.verify_untouched(302 + (offset as u64 * 10)),
        );
    }

    for (offset, fixture) in [
        "cropbox-mediabox-diff.pdf",
        "nonzero-origin.pdf",
        "negative-origin.pdf",
    ]
    .into_iter()
    .enumerate()
    {
        let pipeline = run_secure_redaction_worker_pipeline(
            fixture,
            single_page_acceptance_regions(),
            400 + (offset as u64 * 10),
        );
        let geometry = &pipeline.plan["page_plans"][0]["geometry"];
        match fixture {
            "cropbox-mediabox-diff.pdf" => {
                assert_ne!(geometry["media_box"], geometry["crop_box"]);
            }
            "nonzero-origin.pdf" => {
                assert!(
                    geometry["media_box"]["left"].as_f64().unwrap() != 0.0
                        || geometry["media_box"]["bottom"].as_f64().unwrap() != 0.0
                );
            }
            "negative-origin.pdf" => {
                assert!(
                    geometry["media_box"]["left"].as_f64().unwrap() < 0.0
                        || geometry["media_box"]["bottom"].as_f64().unwrap() < 0.0
                );
            }
            _ => unreachable!(),
        }
        let verification = pipeline.verify_untouched(402 + (offset as u64 * 10));
        assert_all_required_verification_checks_passed(&verification);
        assert_eq!(
            verification_check(&verification, "PAGE_GEOMETRY")["status"],
            "passed"
        );
        assert_eq!(
            verification_check(&verification, "AFFECTED_PAGE_REDACTION_PIXEL_COVERAGE")["status"],
            "passed"
        );
    }
}

#[test]
fn secure_redaction_object_bounds_observation_passes_representative_dpis() {
    // Object bounds are in page points, so their f32 precision budget must not
    // be coupled to raster density. These are separate plan, transform, and
    // verifier workers; the high-DPI characterizations below exercise the
    // same protocol at 450 and the policy maximum.
    for (offset, dpi) in [MIN_RASTER_DPI, 300].into_iter().enumerate() {
        let pipeline = run_secure_redaction_worker_pipeline_at_dpi(
            "simple-text.pdf",
            single_page_acceptance_regions(),
            550 + (offset as u64 * 10),
            dpi,
        );
        let verification = pipeline.verify_untouched(552 + (offset as u64 * 10));
        assert_eq!(
            verification_check(&verification, "AFFECTED_PAGE_IMAGE_ONLY")["status"],
            "passed",
            "DPI {dpi}: {verification}"
        );
    }
}

fn assert_high_dpi_worker_acceptance(dpi: u32, id: u64) {
    assert_eq!(GEOMETRY_EPSILON, 1e-6, "canonical geometry epsilon changed");
    let pipeline = run_secure_redaction_worker_pipeline_at_dpi(
        "simple-text.pdf",
        single_page_acceptance_regions(),
        id,
        dpi,
    );
    let (width, height, pixels, rgba_bytes) = pipeline
        .raster_characterization
        .expect("high-DPI simple fixture must have been preflighted before transform");
    // Do not retain a high-DPI raw image in the test process while the separate
    // verifier worker performs its own exact embedded and reopened-render
    // observations. The verifier response is available even when a required
    // check fails, so we can still attach the complete bounded diagnostics
    // below before making acceptance assertions.
    let verification = pipeline.verify_untouched(id + 2);
    let diagnostics =
        high_dpi_observation_diagnostics(&pipeline, dpi, width, height, pixels, rgba_bytes);
    eprintln!("secure-redaction high-DPI characterization: {diagnostics}");
    assert_all_required_verification_checks_passed(&verification);
    for code in [
        "AFFECTED_PAGE_IMAGE_ONLY",
        "AFFECTED_PAGE_REDACTION_PIXEL_COVERAGE",
        "PAGE_GEOMETRY",
        "ARTIFACT_FINAL_DIGEST_STABILITY",
    ] {
        assert_eq!(
            verification_check(&verification, code)["status"],
            "passed",
            "{diagnostics}; verification={verification}"
        );
    }
}

#[test]
fn secure_redaction_worker_accepts_high_dpi_450() {
    let _guard = HIGH_DPI_WORKER_TEST_MUTEX.lock().unwrap();
    assert_high_dpi_worker_acceptance(450, 570);
}

#[test]
fn secure_redaction_worker_accepts_policy_max_dpi_600() {
    let _guard = HIGH_DPI_WORKER_TEST_MUTEX.lock().unwrap();
    assert_high_dpi_worker_acceptance(MAX_RASTER_DPI, 580);
}

#[test]
fn secure_redaction_explicit_print_boxes_pass_separate_verifier_when_supported() {
    let pipeline = run_secure_redaction_worker_pipeline(
        "explicit-print-boxes.pdf",
        single_page_acceptance_regions(),
        500,
    );
    let geometry = &pipeline.plan["page_plans"][0]["geometry"];
    assert!(!geometry["trim_box"].is_null());
    assert!(!geometry["bleed_box"].is_null());
    assert!(!geometry["art_box"].is_null());
    let verification = pipeline.verify_untouched(502);
    assert_all_required_verification_checks_passed(&verification);
    assert_eq!(
        verification_check(&verification, "PAGE_GEOMETRY")["status"],
        "passed"
    );
}

#[test]
fn secure_redaction_verifier_rejects_a_stale_digest_after_artifact_tamper() {
    let pipeline = run_secure_redaction_worker_pipeline(
        "simple-text.pdf",
        single_page_acceptance_regions(),
        600,
    );
    assert_all_required_verification_checks_passed(&pipeline.verify_untouched(602));

    // Appending a PDF comment changes only the serialized artifact bytes. The
    // transform report deliberately retains its original digest and size.
    use std::io::Write;
    let mut artifact = fs::OpenOptions::new()
        .append(true)
        .open(pipeline.output_path())
        .unwrap();
    artifact
        .write_all(b"\n% integration-test digest tamper\n")
        .unwrap();
    drop(artifact);

    let verification = pipeline.verify_untouched(603);
    assert_eq!(verification["is_verified"], false, "{verification}");
    assert_eq!(
        verification_check(&verification, "ARTIFACT_DIGEST_AND_SIZE")["status"],
        "failed",
        "{verification}"
    );
}

#[test]
fn secure_redaction_verifier_rejects_one_pixel_coverage_corruption_after_digest_rebinding() {
    let pipeline = run_secure_redaction_worker_pipeline(
        "simple-text.pdf",
        single_page_acceptance_regions(),
        700,
    );
    assert_all_required_verification_checks_passed(&pipeline.verify_untouched(702));

    let (x, y) = corrupt_one_covered_raster_pixel(&pipeline);
    let mut rebound_report = pipeline.transform_report.clone();
    rebound_report["output_digest"] = json!(hex_sha256(&pipeline.output_path()));
    rebound_report["output_size_bytes"] =
        json!(fs::metadata(pipeline.output_path()).unwrap().len());

    let verification = pipeline.verify(703, rebound_report);
    assert_eq!(verification["is_verified"], false, "{verification}");
    assert_eq!(
        verification_check(&verification, "ARTIFACT_DIGEST_AND_SIZE")["status"],
        "passed",
        "{verification}"
    );
    assert_eq!(
        verification_check(&verification, "AFFECTED_PAGE_REDACTION_PIXEL_COVERAGE")["status"],
        "failed",
        "{verification}"
    );
    let coverage = verification_check(&verification, "AFFECTED_PAGE_REDACTION_PIXEL_COVERAGE");
    assert!(
        coverage["message"].as_str().is_some_and(|message| {
            message.contains("observation=embedded_raster")
                && message.contains("page_index 0")
                && message.contains("canonical_region_id")
                && message.contains("expected [0, 0, 0, 255]")
                && message.contains(&format!("({x}, {y})"))
        }),
        "coverage diagnostic must identify the mutated canonical pixel: {coverage}"
    );
}

#[test]
fn secure_redaction_verifier_rejects_reopened_placement_corruption_with_embedded_pixels_unchanged()
{
    let pipeline = run_secure_redaction_worker_pipeline(
        "simple-text.pdf",
        single_page_acceptance_regions(),
        800,
    );
    assert_all_required_verification_checks_passed(&pipeline.verify_untouched(802));

    mirror_affected_image_placement(&pipeline);
    let mut rebound_report = pipeline.transform_report.clone();
    rebound_report["output_digest"] = json!(hex_sha256(&pipeline.output_path()));
    rebound_report["output_size_bytes"] =
        json!(fs::metadata(pipeline.output_path()).unwrap().len());

    let verification = pipeline.verify(803, rebound_report);
    assert_eq!(verification["is_verified"], false, "{verification}");
    assert_eq!(
        verification_check(&verification, "ARTIFACT_DIGEST_AND_SIZE")["status"],
        "passed",
        "{verification}"
    );
    assert_eq!(
        verification_check(&verification, "AFFECTED_PAGE_IMAGE_ONLY")["status"],
        "passed",
        "placement mirror must preserve the structural page bounds: {verification}"
    );
    let coverage = verification_check(&verification, "AFFECTED_PAGE_REDACTION_PIXEL_COVERAGE");
    assert_eq!(coverage["status"], "failed", "{verification}");
    assert!(
        coverage["message"].as_str().is_some_and(|message| {
            message.contains("observation=reopened_render")
                && message.contains("page_index 0")
                && message.contains("canonical_region_id")
                && message.contains("mapped_output_device_rect")
                && message.contains("expected [0, 0, 0, 255]")
        }),
        "coverage diagnostic must prove the reopened observation rejected unchanged embedded pixels: {coverage}"
    );
}

#[test]
fn secure_redaction_verifier_rejects_large_object_bounds_placement_translation() {
    let pipeline = run_secure_redaction_worker_pipeline(
        "simple-text.pdf",
        single_page_acceptance_regions(),
        900,
    );
    assert_all_required_verification_checks_passed(&pipeline.verify_untouched(902));

    // 0.01 point is orders of magnitude above one f32 ULP at this fixture's
    // page scale, while preserving the embedded image bytes.
    translate_affected_image_placement(&pipeline, 0.01, 0.0);
    let mut rebound_report = pipeline.transform_report.clone();
    rebound_report["output_digest"] = json!(hex_sha256(&pipeline.output_path()));
    rebound_report["output_size_bytes"] =
        json!(fs::metadata(pipeline.output_path()).unwrap().len());

    let verification = pipeline.verify(903, rebound_report);
    assert_eq!(verification["is_verified"], false, "{verification}");
    assert_eq!(
        verification_check(&verification, "ARTIFACT_DIGEST_AND_SIZE")["status"],
        "passed",
        "{verification}"
    );
    let placement = verification_check(&verification, "AFFECTED_PAGE_IMAGE_ONLY");
    assert_eq!(placement["status"], "failed", "{verification}");
    assert!(
        placement["message"].as_str().is_some_and(|message| {
            message.contains("actual left=")
                && message.contains("absolute delta left=")
                && message.contains("inward")
                && message.contains("f32 observation tolerance=")
        }),
        "placement diagnostic must characterize the rejected object-bounds translation: {placement}"
    );
}

/// Runs one job worker and returns its response plus the worker's own peak
/// resident set size in bytes (`wait4` rusage of that child only).
#[cfg(unix)]
fn run_worker_with_peak_rss(
    directory: &std::path::Path,
    id: u64,
    request_body: serde_json::Value,
) -> (serde_json::Value, u64) {
    let response = directory.join(format!("worker-response-{id}.json"));
    let request_bytes = serde_json::to_vec(&request_body).unwrap();
    // Reaped below with `wait4`, which also returns this child's rusage.
    #[allow(clippy::zombie_processes)]
    let mut child = Command::new(env!("CARGO_BIN_EXE_preview-alternative"))
        .arg("--run-job-worker")
        .arg("--job-request-stdin")
        .arg("--job-response")
        .arg(&response)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&request_bytes)
        .unwrap();
    let mut status = 0;
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let waited = unsafe { libc::wait4(child.id() as libc::pid_t, &mut status, 0, &mut usage) };
    assert_eq!(waited, child.id() as libc::pid_t);
    assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
    // macOS reports ru_maxrss in bytes, Linux in KiB.
    let peak_rss = if cfg!(target_os = "macos") {
        usage.ru_maxrss as u64
    } else {
        usage.ru_maxrss as u64 * 1024
    };
    (
        serde_json::from_slice(&fs::read(response).unwrap()).unwrap(),
        peak_rss,
    )
}

fn image_export_request(snapshot: &std::path::Path, pages: Value, dpi: f64) -> Value {
    json!({
        "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
        "snapshot_path": snapshot,
        "credential": null,
        "authoritative_job_id": "image-export-test-job",
        "authoritative_session_id": "image-export-test-session",
        "command": { "ExportPagesAsImages": { "pages": pages, "format": "png", "dpi": dpi } }
    })
}

fn copy_fixture_snapshot(directory: &std::path::Path, fixture: &str) -> PathBuf {
    let snapshot = directory.join("snapshot.pdf");
    fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture),
        &snapshot,
    )
    .unwrap();
    snapshot
}

#[cfg(unix)]
#[test]
fn image_export_worker_rejects_large_page_at_600_dpi_without_allocating_the_bitmap() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/large-page-dimensions.pdf");
    // 7200×7200 pt × 600/72 = 60000×60000 px ≈ 14.4 GB RGBA if unbounded.
    let (response, peak_rss) = run_worker_with_peak_rss(
        directory.path(),
        1,
        image_export_request(&snapshot, json!([0]), 600.0),
    );
    let failure = &response["result"]["Err"];
    assert_eq!(failure["code"], "SESSION_JOB_RENDER_LIMIT_EXCEEDED");
    let message = failure["message"].as_str().unwrap();
    assert!(message.contains("60000×60000"), "{message}");
    assert!(message.contains("en fazla 81 DPI"), "{message}");
    let output_dir = directory.path().join("worker-output-images");
    assert_eq!(fs::read_dir(output_dir).unwrap().count(), 0);
    // A single bounded bitmap is at most MAX_RENDER_BYTES; the rejected worker
    // must stay below even that.
    assert!(
        peak_rss < MAX_RENDER_BYTES as u64,
        "worker peak RSS {peak_rss} bytes"
    );
}

#[test]
fn image_export_worker_renders_a4_at_300_dpi_dedupes_pages_and_rotates_sizes() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/release-smoke.pdf");
    // A repeated page is exported once, not written twice under one name.
    let response = run_worker(
        directory.path(),
        1,
        image_export_request(&snapshot, json!([0, 0]), 300.0),
    );
    let files = response["result"]["Ok"]["Files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    // 595×842 pt × 300/72.
    let image = image::open(files[0].as_str().unwrap()).unwrap();
    assert_eq!((image.width(), image.height()), (2479, 3508));

    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "redaction/rotations.pdf");
    let response = run_worker(
        directory.path(),
        2,
        image_export_request(&snapshot, json!([0, 1, 2, 3]), 300.0),
    );
    let files = response["result"]["Ok"]["Files"].as_array().unwrap();
    // MediaBox 600×800 pt with /Rotate 0, 90, 180, 270.
    let sizes: Vec<(u32, u32)> = files
        .iter()
        .map(|file| {
            let image = image::open(file.as_str().unwrap()).unwrap();
            (image.width(), image.height())
        })
        .collect();
    assert_eq!(
        sizes,
        vec![(2500, 3333), (3333, 2500), (2500, 3333), (3333, 2500)]
    );
}

#[test]
fn image_export_worker_rejects_invalid_dpi_and_out_of_range_pages() {
    // Each worker run creates its own output directory, so each case gets a
    // fresh job directory.
    for (id, dpi) in [(1, -300.0), (2, 0.0), (3, 1e30), (4, 1200.5)] {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = copy_fixture_snapshot(directory.path(), "pdf/release-smoke.pdf");
        let response = run_worker(
            directory.path(),
            id,
            image_export_request(&snapshot, json!([0]), dpi),
        );
        assert_eq!(
            response["result"]["Err"]["code"], "SESSION_JOB_INVALID_EXPORT_DPI",
            "dpi {dpi}"
        );
    }
    // release-smoke.pdf has two pages. Out-of-range pages used to be skipped
    // silently; 65536 would wrap to 0 under an `as u16` cast.
    for (id, page) in [(5, 2_u64), (6, 65_536), (7, u64::from(u32::MAX))] {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = copy_fixture_snapshot(directory.path(), "pdf/release-smoke.pdf");
        let response = run_worker(
            directory.path(),
            id,
            image_export_request(&snapshot, json!([0, page]), 150.0),
        );
        assert_eq!(
            response["result"]["Err"]["code"], "SESSION_JOB_INVALID_PAGE",
            "page {page}"
        );
        let output_dir = directory.path().join("worker-output-images");
        assert_eq!(fs::read_dir(output_dir).unwrap().count(), 0);
    }
}

#[cfg(unix)]
#[test]
fn image_export_worker_keeps_near_limit_jpeg_within_two_bitmap_buffers() {
    let _guard = HIGH_DPI_WORKER_TEST_MUTEX
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/large-page-dimensions.pdf");
    // 81 DPI is the suggested maximum for 7200×7200 pt: 8100×8100 px, 250 MiB RGBA.
    let mut request = image_export_request(&snapshot, json!([0]), 81.0);
    request["command"]["ExportPagesAsImages"]["format"] = json!("jpeg");
    let (response, peak_rss) = run_worker_with_peak_rss(directory.path(), 1, request);
    let files = response["result"]["Ok"]["Files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(
        image::image_dimensions(files[0].as_str().unwrap()).unwrap(),
        (8100, 8100)
    );
    // PDFium bitmap + its copy, plus process headroom. Converting RGBA to RGB
    // in a separate buffer (or keeping the bitmap alive while encoding) would
    // push the peak to roughly 2.75 bitmaps.
    let budget = 2 * MAX_RENDER_BYTES as u64 + 64 * 1024 * 1024;
    assert!(
        peak_rss < budget,
        "worker peak RSS {peak_rss} bytes exceeds {budget}"
    );
}

/// Searchable copy through real worker processes: plan, OCR render, then the text layer
/// written from Tesseract-style TSV the main process would have produced.
#[test]
fn searchable_copy_worker_writes_an_invisible_turkish_text_layer() {
    let fixture_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/pdf");
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(format!("{fixture_dir}/scanned-turkish.pdf"), &snapshot).unwrap();
    let request = |command: Value| {
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": command,
        })
    };

    let plan = run_worker(
        directory.path(),
        70,
        request(json!({ "PlanSearchableCopy": { "pages": [1, 5, 6] } })),
    );
    let pages = &plan["result"]["Ok"]["SearchablePlan"]["pages"];
    assert_eq!(pages[0], json!({ "page_index": 1, "skip": null }));
    assert_eq!(pages[1], json!({ "page_index": 5, "skip": "has_text" }));
    assert_eq!(pages[2], json!({ "page_index": 6, "skip": "no_image" }));

    let render = run_worker(
        directory.path(),
        71,
        request(
            json!({ "RenderOcrPage": { "page_index": 1, "output_name": "ocr-1.png", "scale": 2.0 } }),
        ),
    );
    let png = PathBuf::from(render["result"]["Ok"]["File"].as_str().unwrap());
    let decoded = image::open(&png).unwrap();
    let (width, height) = (decoded.width(), decoded.height());

    let words: Value = serde_json::from_slice(
        &fs::read(format!("{fixture_dir}/scanned-turkish.words.json")).unwrap(),
    )
    .unwrap();
    let mut tsv = String::from(
        "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n",
    );
    let mut expected = String::new();
    for word in words["scannedPages"][1]["words"].as_array().unwrap() {
        let b: Vec<f64> = word["box"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let text = word["text"].as_str().unwrap();
        tsv.push_str(&format!(
            "5\t1\t1\t1\t1\t1\t{}\t{}\t{}\t{}\t95\t{text}\n",
            (b[0] * 2.0).floor(),
            (b[1] * 2.0).floor(),
            ((b[2] - b[0]) * 2.0).ceil(),
            ((b[3] - b[1]) * 2.0).ceil()
        ));
        expected.push_str(text);
    }
    fs::write(directory.path().join("ocr-1.tsv"), tsv).unwrap();

    let copy = run_worker(
        directory.path(),
        72,
        request(json!({ "SearchableCopy": {
            "pages": [{ "page_index": 1, "bitmap_width": width, "bitmap_height": height, "tsv_name": "ocr-1.tsv" }],
            "output_name": "searchable-copy.pdf",
        } })),
    );
    let result = &copy["result"]["Ok"]["SearchableCopy"];
    assert_eq!(result["report"]["pagesWritten"], 1);
    assert_eq!(result["report"]["wordsSkipped"], 0);
    let output = PathBuf::from(result["path"].as_str().unwrap());
    assert!(output.starts_with(directory.path()));

    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
        let document = pdfium.load_pdf_from_file(&output, None).unwrap();
        let page = document.pages().get(1).unwrap();
        let text = page.text().unwrap();
        let chars = text.chars();
        let extracted: String = chars
            .iter()
            .filter_map(|c| c.unicode_char())
            .filter(|c| !c.is_whitespace())
            .collect();
        assert_eq!(extracted, expected);
        assert!(extracted.contains("Çalışma") && extracted.contains("öğüt"));
        Ok(())
    })
    .unwrap();
}

/// Prompt 11 G2: `InspectSignatures` runs in a fresh worker process (protocol 12 since G3), returns
/// the typed JSON report and writes nothing but its response.
#[test]
fn signature_inspection_worker_returns_a_typed_read_only_report() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("signature")
            .join("sig-16-two-signatures.pdf"),
        &snapshot,
    )
    .unwrap();
    let before = fs::read(&snapshot).unwrap();
    let response = run_worker(
        directory.path(),
        41,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "authoritative_session_id": "signature-session",
            "command": { "InspectSignatures": { "schema_version": 1, "content_generation": 5 } }
        }),
    );
    assert_eq!(JOB_WORKER_PROTOCOL_VERSION, 12);
    assert_eq!(response["protocol_version"], 12);
    let report = &response["result"]["Ok"]["SignatureInspection"];
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["session_id"], "signature-session");
    assert_eq!(report["content_generation"], 5);
    assert_eq!(report["total_signatures"], 2);
    for signature in report["signatures"].as_array().unwrap() {
        assert_eq!(signature["cryptographic_integrity"], "valid");
        assert_ne!(signature["trust_status"], "trusted");
        assert!(signature["trust_detail"].is_object());
        assert_eq!(signature["revocation_status"], "not_checked");
        assert_eq!(signature["pades_validated_level"], "none");
        // Display fields only: no certificate or CMS bytes cross the boundary.
        let text = signature.to_string();
        assert!(!text.contains("MII"), "{text}");
    }
    assert_eq!(fs::read(&snapshot).unwrap(), before);
    let mut names: Vec<String> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["snapshot.pdf", "worker-response-41.json"]);

    // A schema mismatch is a protocol error, not a report.
    let response = run_worker(
        directory.path(),
        42,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "InspectSignatures": { "schema_version": 99, "content_generation": 5 } }
        }),
    );
    assert_eq!(
        response["result"]["Err"]["code"],
        "SESSION_JOB_WORKER_PROTOCOL_ERROR"
    );
}

/// Prompt 11 G3: `PrepareSignature` runs in a fresh worker process, appends one incremental
/// revision to a copy of the snapshot and writes only the named staged file. The request
/// carries no secret (nonce, sizes, a date and a file name).
#[test]
fn signature_preparation_worker_writes_only_the_staged_revision() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("signature")
            .join("sig-01-unsigned.pdf"),
        &snapshot,
    )
    .unwrap();
    let before = fs::read(&snapshot).unwrap();
    let nonce = "ab".repeat(32);
    let staged = "signing-staged-0123456789abcdef0123456789abcdef.pdf";
    let response = run_worker(
        directory.path(),
        51,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "authoritative_session_id": "signing-session",
            "command": { "PrepareSignature": {
                "content_generation": 3,
                "nonce": nonce,
                "placeholder_bytes": 8192,
                "signing_time_pdf": "D:20261129010203Z",
                "staged_name": staged
            } }
        }),
    );
    let prepared = &response["result"]["Ok"]["SignaturePrepared"];
    assert_eq!(prepared["nonce"], nonce.as_str(), "{response}");
    assert_eq!(prepared["staged_name"], staged);
    assert_eq!(prepared["field_name"], "Signature1");
    assert_eq!(prepared["baseline"]["total_signatures"], 0);
    let range: Vec<u64> = prepared["byte_range"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_u64().unwrap())
        .collect();
    let output = fs::read(directory.path().join(staged)).unwrap();
    assert!(output.starts_with(&before), "append-only");
    assert_eq!(range[0], 0);
    assert_eq!(range[2] - range[1], 8192 * 2 + 2);
    assert_eq!(range[2] + range[3], output.len() as u64);
    assert_eq!(output[range[1] as usize], b'<');
    assert_eq!(fs::read(&snapshot).unwrap(), before);
    let mut names: Vec<String> = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [staged, "snapshot.pdf", "worker-response-51.json"]);

    // A staged name outside the pattern is refused before anything is written.
    let response = run_worker(
        directory.path(),
        52,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "PrepareSignature": {
                "content_generation": 3,
                "nonce": "ab".repeat(32),
                "placeholder_bytes": 8192,
                "signing_time_pdf": "D:20261129010203Z",
                "staged_name": "../escape.pdf"
            } }
        }),
    );
    assert_eq!(
        response["result"]["Err"]["code"],
        "SIGNATURE_PROTOCOL_ERROR"
    );
}

#[test]
fn job_worker_passes_credentials_and_protection_passwords_over_stdin_without_disk_request_json() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/minimal.pdf");
    let user_secret = "stdin-only-user-password-9f8e7d";
    let owner_secret = "stdin-only-owner-password-1a2b3c";
    let response = run_worker(
        directory.path(),
        91,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "SecurityCopy": {
                    "op": {
                        "op": "protect",
                        "settings": {
                            "userPassword": user_secret,
                            "ownerPassword": owner_secret,
                            "method": "aes256",
                            "permissions": {
                                "print": "high_resolution",
                                "modify": true,
                                "copy": true,
                                "annotate": true,
                                "fillForms": true,
                                "assemble": true
                            },
                            "encryptMetadata": true
                        }
                    },
                    "output_name": "protected.pdf"
                }
            }
        }),
    );
    assert!(
        response["result"]["Ok"]["SecurityCopy"].is_object(),
        "{response}"
    );
    // No worker-request-*.json and no `.plain` intermediate may exist on disk, and no file in
    // the job directory may contain plaintext passwords.
    for entry in fs::read_dir(directory.path()).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with("worker-request-"), "unexpected {name}");
        assert!(!name.ends_with(".plain"), "unexpected {name}");
        let bytes = fs::read(entry.path()).unwrap();
        assert!(
            !bytes
                .windows(user_secret.len())
                .any(|w| w == user_secret.as_bytes()),
            "user password leaked in {name}"
        );
        assert!(
            !bytes
                .windows(owner_secret.len())
                .any(|w| w == owner_secret.as_bytes()),
            "owner password leaked in {name}"
        );
    }

    // Now reopen the protected PDF as snapshot using credential over stdin and verify ValidateSnapshot.
    let reopen_dir = tempfile::tempdir().unwrap();
    let protected_snapshot = reopen_dir.path().join("snapshot.pdf");
    fs::copy(directory.path().join("protected.pdf"), &protected_snapshot).unwrap();
    let validate = run_worker(
        reopen_dir.path(),
        92,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": protected_snapshot,
            "credential": user_secret,
            "command": "ValidateSnapshot"
        }),
    );
    assert_eq!(validate["result"]["Ok"], "SnapshotValid");
    for entry in fs::read_dir(reopen_dir.path()).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with("worker-request-"), "unexpected {name}");
        let bytes = fs::read(entry.path()).unwrap();
        assert!(
            !bytes
                .windows(user_secret.len())
                .any(|w| w == user_secret.as_bytes()),
            "credential leaked in {name}"
        );
    }
}

#[test]
fn image_export_worker_rejects_unsupported_formats_like_svg_and_webp() {
    for (id, format) in [(93, "svg"), (94, "webp"), (95, "SVG")] {
        let directory = tempfile::tempdir().unwrap();
        let snapshot = copy_fixture_snapshot(directory.path(), "pdf/release-smoke.pdf");
        let mut request = image_export_request(&snapshot, json!([0]), 144.0);
        request["command"]["ExportPagesAsImages"]["format"] = json!(format);
        let response = run_worker(directory.path(), id, request);
        assert_eq!(
            response["result"]["Err"]["code"], "SESSION_JOB_INVALID_EXPORT_FORMAT",
            "format {format}"
        );
        let output_dir = directory.path().join("worker-output-images");
        assert_eq!(fs::read_dir(output_dir).unwrap().count(), 0);
    }
}

#[test]
fn xfdf_import_worker_parses_staged_file_and_rejects_hostile_payloads_isolated() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/minimal.pdf");
    // Crafted 6-byte non-ASCII color + deeply nested fields must not panic or abort the worker.
    let mut deep = String::from("<xfdf><fields>");
    for index in 0..70 {
        deep.push_str(&format!("<field name=\"f{index}\">"));
    }
    deep.push_str("<value>x</value>");
    for _ in 0..70 {
        deep.push_str("</field>");
    }
    deep.push_str("</fields></xfdf>");
    fs::write(directory.path().join("import-input.xfdf"), deep).unwrap();
    let response = run_worker(
        directory.path(),
        96,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": {
                        "ImportXfdf": {
                            "input_name": "import-input.xfdf"
                        }
                    },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    assert_eq!(response["result"]["Err"]["code"], "SESSION_XFDF_INVALID");

    // Non-ASCII color attribute `#a€bc` in staged XFDF imports cleanly with color=None.
    let directory2 = tempfile::tempdir().unwrap();
    let snapshot2 = copy_fixture_snapshot(directory2.path(), "pdf/minimal.pdf");
    let xfdf =
        r##"<xfdf><annots><square page="0" rect="10,10,50,50" color="#a€bc"/></annots></xfdf>"##;
    fs::write(directory2.path().join("import-input.xfdf"), xfdf).unwrap();
    let response2 = run_worker(
        directory2.path(),
        97,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot2,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": {
                        "ImportXfdf": {
                            "input_name": "import-input.xfdf"
                        }
                    },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    let mutated = &response2["result"]["Ok"]["MutatedXfdf"];
    assert_eq!(mutated["summary"]["annotations"], 1, "{response2}");
    assert_eq!(mutated["summary"]["fields"], 0);
}

#[test]
fn fdf_export_and_import_worker_round_trips_binary_fdf_irt_and_richtext() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/minimal.pdf");

    // Binary FDF with %FDF-1.2 binary header comment, UTF-16BE Turkish chars, /IRT reply, /RC & /DS.
    let fdf_bytes: Vec<u8> = b"%FDF-1.2\n%\xE2\xE3\xCF\xD3\n\
1 0 obj\n<< /FDF << /F (doc.pdf) /Annots [ 2 0 R 3 0 R ] >> >>\nendobj\n\
2 0 obj\n<< /Type /Annot /Subtype /Highlight /Page 0 /Rect [40 600 200 620] /C [1 0.8 0] \
/NM (p-worker-1) /Contents <FEFF00D6006E0065006D006C0069> \
/RC (<body xmlns=\"http://www.w3.org/1999/xhtml\"><p><b>Zengin</b> metin</p></body>) \
/DS (font-size: 12pt) >>\nendobj\n\
3 0 obj\n<< /Type /Annot /Subtype /Text /Page 0 /Rect [40 600 200 620] \
/NM (r-worker-1) /IRT 2 0 R /RT /R /T (Reviewer) /Contents (Yanit) >>\nendobj\n\
trailer\n<< /Root 1 0 R >>\n%%EOF\n"
        .to_vec();
    // Staged under .xfdf name to prove worker auto-detects strictly from bytes, not extension!
    fs::write(directory.path().join("import-input.xfdf"), &fdf_bytes).unwrap();

    let import_resp = run_worker(
        directory.path(),
        98,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": {
                        "ImportXfdf": {
                            "input_name": "import-input.xfdf"
                        }
                    },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    let mutated = &import_resp["result"]["Ok"]["MutatedXfdf"];
    assert_eq!(mutated["summary"]["annotations"], 2, "{import_resp}");
    assert_eq!(mutated["summary"]["replies"], 1, "{import_resp}");
    assert_eq!(mutated["summary"]["format"], "fdf", "{import_resp}");

    let export_dir = tempfile::tempdir().unwrap();
    let export_snapshot = export_dir.path().join("snapshot.pdf");
    fs::copy(
        directory.path().join("mutation-output.pdf"),
        &export_snapshot,
    )
    .unwrap();
    // Export back as FDF via JobCommand::ExportXfdf with format="fdf".
    let export_resp = run_worker(
        export_dir.path(),
        99,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": export_snapshot,
            "credential": null,
            "command": {
                "ExportXfdf": {
                    "include_comments": true,
                    "include_fields": false,
                    "file_name": "doc.pdf",
                    "output_name": "export.fdf",
                    "format": "fdf"
                }
            }
        }),
    );
    assert!(
        export_resp["result"]["Ok"]["File"].is_string(),
        "{export_resp}"
    );
    let exported_bytes = fs::read(export_dir.path().join("export.fdf")).unwrap();
    assert!(exported_bytes.starts_with(b"%FDF-1.2\n"));
    let reparsed = preview_alternative_lib::xfdf::parse_bytes(&exported_bytes).unwrap();
    assert_eq!(reparsed.annotations.len(), 2);
    assert_eq!(reparsed.annotations[0].contents.as_deref(), Some("Önemli"));
    assert!(reparsed.annotations[0]
        .rich_text
        .as_deref()
        .unwrap()
        .contains("<b>Zengin</b>"));
    assert_eq!(
        reparsed.annotations[1].in_reply_to.as_deref(),
        Some("p-worker-1")
    );
}

/// Prompt 13A: the real job worker tags an untagged snapshot in a `MutatePdf` job; a separate
/// worker reopen-validates the output, which carries a structure tree, and every page renders
/// exactly as before.
#[test]
fn auto_tag_worker_tags_an_untagged_snapshot_without_changing_its_appearance() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/a11y-untagged-mixed.pdf");
    let original = fs::read(&snapshot).unwrap();
    let response = run_worker(
        directory.path(),
        130,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": { "AutoTag": { "request": { "language": "en" } } },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    let output = directory.path().join("mutation-output.pdf");
    assert_eq!(
        response["result"]["Ok"]["File"],
        output.to_string_lossy().as_ref(),
        "{response}"
    );
    assert_eq!(
        fs::read(&snapshot).unwrap(),
        original,
        "the snapshot is immutable"
    );
    let tagged = fs::read(&output).unwrap();
    assert!(tagged.starts_with(&original), "one incremental update");

    let validation = run_worker(
        directory.path(),
        131,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "ValidateMutationOutput": { "output_name": "mutation-output.pdf" } }
        }),
    );
    assert_eq!(
        validation["result"]["Ok"], "MutationValidated",
        "{validation}"
    );

    let document = lopdf::Document::load(&output).unwrap();
    let catalog = document.catalog().unwrap();
    assert!(catalog.has(b"StructTreeRoot"));
    assert_eq!(catalog.get(b"Lang").unwrap().as_str().unwrap(), b"en");
    for page_id in document.get_pages().values() {
        let page = document.get_dictionary(*page_id).unwrap();
        assert!(page.has(b"StructParents"));
        assert_eq!(page.get(b"Tabs").unwrap().as_name().unwrap(), b"S");
    }

    preview_alternative_lib::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
        let config = PdfRenderConfig::new()
            .scale_page_by_factor(1.0)
            .render_annotations(true)
            .render_form_data(true);
        let before = pdfium
            .load_pdf_from_file(&snapshot, None)
            .map_err(|e| e.to_string())?;
        let after = pdfium
            .load_pdf_from_file(&output, None)
            .map_err(|e| e.to_string())?;
        assert_eq!(before.pages().len(), after.pages().len());
        for (old, new) in before.pages().iter().zip(after.pages().iter()) {
            assert_eq!(
                old.render_with_config(&config).unwrap().as_raw_bytes(),
                new.render_with_config(&config).unwrap().as_raw_bytes()
            );
        }
        Ok(())
    })
    .unwrap();
}

/// Prompt 13A: an already tagged snapshot is refused with a clear message and nothing is written.
#[test]
fn auto_tag_worker_refuses_a_tagged_snapshot_and_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/a11y-tagged-simple.pdf");
    let response = run_worker(
        directory.path(),
        132,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": { "AutoTag": { "request": {} } },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    let error = &response["result"]["Err"];
    assert_eq!(
        error["code"], "SESSION_MUTATION_WORKER_FAILED",
        "{response}"
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("zaten etiketli"),
        "{response}"
    );
    let output = directory.path().join("mutation-output.pdf");
    let unchanged = !output.exists() || fs::read(&output).unwrap() == fs::read(&snapshot).unwrap();
    assert!(unchanged, "a refused job must not produce a tagged output");
}

/// Prompt 13B: the real job worker lists a tagged snapshot's reading order, swaps two siblings in a
/// `MutatePdf` job and leaves every content stream as it was; a separate worker reopen-validates.
#[test]
fn reading_order_worker_reads_and_reorders_a_tagged_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/a11y-tagged-simple.pdf");
    let original = fs::read(&snapshot).unwrap();
    let inspect = |id: u64, snapshot: &std::path::Path| {
        run_worker(
            directory.path(),
            id,
            json!({
                "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
                "snapshot_path": snapshot,
                "credential": null,
                "command": "InspectReadingOrder"
            }),
        )
    };
    let types = |response: &Value| -> Vec<String> {
        response["result"]["Ok"]["ReadingOrder"]["pages"][0]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["structureType"].as_str().unwrap().to_string())
            .collect()
    };
    let before = inspect(140, &snapshot);
    assert_eq!(types(&before), ["H1", "P"], "{before}");
    assert_eq!(before["result"]["Ok"]["ReadingOrder"]["editable"], true);

    let response = run_worker(
        directory.path(),
        141,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": { "SetReadingOrder": { "edit": {
                        "moves": [{ "parent": "7 0", "first": "8 0", "second": "9 0" }],
                        "tabs": [{ "pageIndex": 0, "order": "R" }]
                    } } },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    let output = directory.path().join("mutation-output.pdf");
    assert_eq!(
        response["result"]["Ok"]["File"],
        output.to_string_lossy().as_ref(),
        "{response}"
    );
    assert_eq!(
        fs::read(&snapshot).unwrap(),
        original,
        "the snapshot is immutable"
    );
    assert!(
        fs::read(&output).unwrap().starts_with(&original),
        "one incremental update"
    );
    let validation = run_worker(
        directory.path(),
        142,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "ValidateMutationOutput": { "output_name": "mutation-output.pdf" } }
        }),
    );
    assert_eq!(
        validation["result"]["Ok"], "MutationValidated",
        "{validation}"
    );

    let (old, new) = (
        lopdf::Document::load(&snapshot).unwrap(),
        lopdf::Document::load(&output).unwrap(),
    );
    let contents = |document: &lopdf::Document| -> Vec<Vec<u8>> {
        document
            .get_pages()
            .values()
            .map(|page| document.get_page_content(*page))
            .collect()
    };
    assert_eq!(
        contents(&old),
        contents(&new),
        "content streams are unchanged"
    );

    let reordered_dir = tempfile::tempdir().unwrap();
    let reordered = reordered_dir.path().join("snapshot.pdf");
    fs::copy(&output, &reordered).unwrap();
    let after = run_worker(
        reordered_dir.path(),
        143,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": reordered,
            "credential": null,
            "command": "InspectReadingOrder"
        }),
    );
    assert_eq!(types(&after), ["P", "H1"], "{after}");
    assert_eq!(
        after["result"]["Ok"]["ReadingOrder"]["pages"][0]["tabs"],
        "R"
    );
}

/// Prompt 13B: an untagged snapshot has no reading order to edit; the job is refused.
#[test]
fn reading_order_worker_refuses_an_untagged_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/a11y-untagged-mixed.pdf");
    let response = run_worker(
        directory.path(),
        144,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": { "SetReadingOrder": { "edit": { "tabs": [{ "pageIndex": 0, "order": "S" }] } } },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    let error = &response["result"]["Err"];
    assert_eq!(
        error["code"], "SESSION_MUTATION_WORKER_FAILED",
        "{response}"
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("yapı ağacı yok"),
        "{response}"
    );
}

/// Prompt 14A: the real job worker lists page boxes and plans an edit without applying it, then
/// writes one CropBox in a `MutatePdf` job as one incremental update; the other pages, the
/// content streams and the snapshot stay as they were, and a separate worker reopen-validates.
#[test]
fn page_box_worker_inspects_plans_and_writes_a_crop_box() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/page-boxes.pdf");
    let original = fs::read(&snapshot).unwrap();
    let crop_edit = json!({
        "pages": [0],
        "changes": [{ "box": "crop", "spec": { "kind": "margins", "top": 52, "right": 72, "bottom": 20, "left": 80 } }]
    });
    let inspected = run_worker(
        directory.path(),
        150,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "InspectPageBoxes": { "request": { "pages": [0, 2], "edit": crop_edit } } }
        }),
    );
    let layout = &inspected["result"]["Ok"]["PageBoxes"];
    assert_eq!(layout["editable"], true, "{inspected}");
    assert_eq!(layout["pageCount"], 4);
    assert_eq!(layout["pages"][0]["crop"]["source"], "inherited");
    assert_eq!(layout["pages"][1]["rotationDegrees"], 90);
    assert_eq!(layout["plan"]["accepted"], true, "{inspected}");
    assert_eq!(
        layout["plan"]["pages"][0]["crop"]["rect"],
        json!([100.0, 40.0, 520.0, 720.0])
    );
    assert_eq!(
        fs::read(&snapshot).unwrap(),
        original,
        "inspection is read-only"
    );

    let response = run_worker(
        directory.path(),
        151,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": { "SetPageBoxes": { "edit": crop_edit } },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    let output = directory.path().join("mutation-output.pdf");
    assert_eq!(
        response["result"]["Ok"]["File"],
        output.to_string_lossy().as_ref(),
        "{response}"
    );
    assert_eq!(
        fs::read(&snapshot).unwrap(),
        original,
        "the snapshot is immutable"
    );
    assert!(
        fs::read(&output).unwrap().starts_with(&original),
        "one incremental update"
    );
    let validation = run_worker(
        directory.path(),
        152,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "ValidateMutationOutput": { "output_name": "mutation-output.pdf" } }
        }),
    );
    assert_eq!(
        validation["result"]["Ok"], "MutationValidated",
        "{validation}"
    );

    let (old, new) = (
        lopdf::Document::load(&snapshot).unwrap(),
        lopdf::Document::load(&output).unwrap(),
    );
    let contents = |document: &lopdf::Document| -> Vec<Vec<u8>> {
        document
            .get_pages()
            .values()
            .map(|page| document.get_page_content(*page))
            .collect()
    };
    assert_eq!(
        contents(&old),
        contents(&new),
        "content streams are unchanged"
    );

    let edited_dir = tempfile::tempdir().unwrap();
    let edited = edited_dir.path().join("snapshot.pdf");
    fs::copy(&output, &edited).unwrap();
    let after = run_worker(
        edited_dir.path(),
        153,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": edited,
            "credential": null,
            "command": { "InspectPageBoxes": { "request": { "pages": [0, 1] } } }
        }),
    );
    let pages = &after["result"]["Ok"]["PageBoxes"]["pages"];
    assert_eq!(pages[0]["crop"]["source"], "page", "{after}");
    assert_eq!(pages[0]["crop"]["rect"], json!([100.0, 40.0, 520.0, 720.0]));
    assert_eq!(pages[1]["crop"]["rect"], json!([40.0, 30.0, 560.0, 750.0]));
}

/// Prompt 14A: a CropBox outside the MediaBox is refused by the worker and no output is
/// published.
#[test]
fn page_box_worker_refuses_a_crop_box_outside_the_media_box() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/page-boxes.pdf");
    let response = run_worker(
        directory.path(),
        154,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": { "SetPageBoxes": { "edit": {
                        "pages": [0],
                        "changes": [{ "box": "crop", "spec": { "kind": "margins", "top": -40, "right": 0, "bottom": 0, "left": 0 } }]
                    } } },
                    "output_name": "mutation-output.pdf"
                }
            }
        }),
    );
    let error = &response["result"]["Err"];
    assert_eq!(
        error["code"], "SESSION_MUTATION_WORKER_FAILED",
        "{response}"
    );
    assert!(
        error["message"].as_str().unwrap().contains("MediaBox"),
        "{response}"
    );
    let output = directory.path().join("mutation-output.pdf");
    let unchanged = !output.exists() || fs::read(&output).unwrap() == fs::read(&snapshot).unwrap();
    assert!(unchanged, "a refused job must not produce an edited output");
}

/// Prompt 14B: the real job worker runs the PDF/X-4 readiness checklist on a snapshot; the report
/// is digest-bound, makes no conformance claim and the snapshot does not change.
#[test]
fn pdf_x_readiness_worker_checks_a_snapshot_without_changing_it() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/pdfx4-readiness-marked.pdf");
    let original = fs::read(&snapshot).unwrap();
    let response = run_worker(
        directory.path(),
        160,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "CheckPdfXReadiness": {
                "content_generation": 4, "request_id": "readiness-1", "target": "PDF/X-4"
            } }
        }),
    );
    let report = &response["result"]["Ok"]["PdfXReadiness"];
    assert_eq!(report["schemaVersion"], "pdf-x-readiness/1", "{response}");
    assert_eq!(report["conformanceClaim"], false);
    assert_eq!(report["target"], "PDF/X-4");
    assert_eq!(report["identity"]["contentGeneration"], 4);
    assert_eq!(report["identity"]["requestId"], "readiness-1");
    assert!(report["documentSha256"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(report["summary"]["passedMachineCheck"], 13, "{response}");
    assert_eq!(report["summary"]["failed"], 0);
    assert_eq!(report["summary"]["sourceRequired"], 8);
    assert_eq!(
        fs::read(&snapshot).unwrap(),
        original,
        "the snapshot is immutable"
    );
}

/// Prompt 14B: only PDF/X-4 is a readiness target; others are refused by the worker.
#[test]
fn pdf_x_readiness_worker_refuses_an_unsupported_target() {
    let directory = tempfile::tempdir().unwrap();
    let snapshot = copy_fixture_snapshot(directory.path(), "pdf/pdfx4-readiness-gaps.pdf");
    let response = run_worker(
        directory.path(),
        161,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "CheckPdfXReadiness": {
                "content_generation": 1, "request_id": "readiness-2", "target": "PDF/X-1a"
            } }
        }),
    );
    let error = &response["result"]["Err"];
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("Desteklenmeyen hedef"),
        "{response}"
    );
}

#[test]
fn job_worker_executes_structured_annotations_replies_and_cascade_delete() {
    let stage = |src: &std::path::Path| -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let snap = dir.path().join("snapshot.pdf");
        fs::copy(src, &snap).unwrap();
        (dir, snap)
    };

    // 1. Add FreeText with Turkish text + options
    let dir1 = tempfile::tempdir().unwrap();
    let snap1 = copy_fixture_snapshot(dir1.path(), "pdf/minimal.pdf");
    let resp_ft = run_worker(
        dir1.path(),
        201,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snap1,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": {
                        "AddAnnotation": {
                            "page_index": 0,
                            "annot_type": "FreeText",
                            "normalized_rect": { "x": 0.1, "y": 0.1, "width": 0.4, "height": 0.12 },
                            "ink_strokes": null,
                            "color": "#1122AA",
                            "contents": "İğne, Şişe, Çığlık",
                            "options": {
                                "fontSize": 14.0,
                                "author": "WorkerAuthor"
                            }
                        }
                    },
                    "output_name": "step1-freetext.pdf"
                }
            }
        }),
    );
    let step1 = PathBuf::from(resp_ft["result"]["Ok"]["File"].as_str().unwrap_or_else(|| {
        panic!("FreeText failed: {resp_ft}");
    }));

    // 2. Add Stamp
    let (dir2, snap2) = stage(&step1);
    let resp_stamp = run_worker(
        dir2.path(),
        202,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snap2,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": {
                        "AddAnnotation": {
                            "page_index": 0,
                            "annot_type": "Stamp",
                            "normalized_rect": { "x": 0.55, "y": 0.1, "width": 0.3, "height": 0.08 },
                            "ink_strokes": null,
                            "color": "#1E7E34",
                            "contents": null,
                            "options": {
                                "stampName": "Approved"
                            }
                        }
                    },
                    "output_name": "step2-stamp.pdf"
                }
            }
        }),
    );
    let step2 = PathBuf::from(
        resp_stamp["result"]["Ok"]["File"]
            .as_str()
            .unwrap_or_else(|| {
                panic!("Stamp failed: {resp_stamp}");
            }),
    );

    // 3. Add IRT Reply to FreeText (index 0)
    let (dir3, snap3) = stage(&step2);
    let resp_reply = run_worker(
        dir3.path(),
        203,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snap3,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": {
                        "AddAnnotationReply": {
                            "page_index": 0,
                            "parent_annot_id": "0",
                            "contents": "Onaylandı",
                            "author": "Reviewer"
                        }
                    },
                    "output_name": "step3-reply.pdf"
                }
            }
        }),
    );
    let step3 = PathBuf::from(
        resp_reply["result"]["Ok"]["File"]
            .as_str()
            .unwrap_or_else(|| {
                panic!("Reply failed: {resp_reply}");
            }),
    );

    // Extract FreeText /NM from step3 so we can cascade-delete by /NM
    let doc = lopdf::Document::load(&step3).unwrap();
    let page_id = *doc.get_pages().get(&1).unwrap();
    let annots = doc
        .get_dictionary(page_id)
        .unwrap()
        .get(b"Annots")
        .and_then(|o| doc.dereference(o))
        .and_then(|(_, o)| o.as_array())
        .unwrap();
    assert_eq!(annots.len(), 3);
    let ft_nm = doc
        .get_dictionary(annots[0].as_reference().unwrap())
        .unwrap()
        .get(b"NM")
        .and_then(lopdf::Object::as_str)
        .map(|b| std::str::from_utf8(b).unwrap().to_string())
        .unwrap();

    // 4. Cascade delete FreeText by /NM -> removes FreeText + its Reply, leaves Stamp (1 annot)
    let (dir4, snap4) = stage(&step3);
    let resp_del = run_worker(
        dir4.path(),
        204,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snap4,
            "credential": null,
            "command": {
                "MutatePdf": {
                    "recipe": {
                        "DeleteAnnotation": {
                            "page_index": 0,
                            "annot_id": ft_nm
                        }
                    },
                    "output_name": "step4-deleted.pdf"
                }
            }
        }),
    );
    let step4 = PathBuf::from(
        resp_del["result"]["Ok"]["File"]
            .as_str()
            .unwrap_or_else(|| {
                panic!("Cascade delete failed: {resp_del}");
            }),
    );
    let final_doc = lopdf::Document::load(&step4).unwrap();
    let final_page_id = *final_doc.get_pages().get(&1).unwrap();
    let final_annots = final_doc
        .get_dictionary(final_page_id)
        .unwrap()
        .get(b"Annots")
        .and_then(|o| final_doc.dereference(o))
        .and_then(|(_, o)| o.as_array())
        .unwrap();
    assert_eq!(final_annots.len(), 1, "only the Stamp should remain");
}

#[test]
fn ephemeral_job_worker_compares_documents_across_modes_and_v12_backward_compat() {
    use lopdf::content::{Content, Operation};
    use lopdf::{dictionary, Document, Object, Stream, StringFormat};

    assert_eq!(JOB_WORKER_PROTOCOL_VERSION, 12);

    let make_pdf = |text: &str, rgb: [f32; 3]| {
        let mut document = Document::with_version("1.7");
        let pages_id = document.new_object_id();
        let font_id = document.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let operations = vec![
            Operation::new("rg", vec![rgb[0].into(), rgb[1].into(), rgb[2].into()]),
            Operation::new("re", vec![300.into(), 250.into(), 120.into(), 90.into()]),
            Operation::new("f", vec![]),
            Operation::new("rg", vec![0.0_f32.into(), 0.0_f32.into(), 0.0_f32.into()]),
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new(
                "Tj",
                vec![Object::String(
                    text.as_bytes().to_vec(),
                    StringFormat::Literal,
                )],
            ),
            Operation::new("ET", vec![]),
        ];
        let content_id = document.add_object(Stream::new(
            dictionary! {},
            Content { operations }.encode().unwrap(),
        ));
        let page_id = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        });
        document.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id =
            document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        document.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        document.save_to(&mut bytes).unwrap();
        bytes
    };

    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    let other = directory.path().join("compare-input.pdf");
    fs::write(&snapshot, make_pdf("version one draft", [0.1, 0.2, 0.9])).unwrap();
    fs::write(&other, make_pdf("version two final", [0.9, 0.1, 0.1])).unwrap();

    // 1. mode = "both"
    let both = run_worker(
        directory.path(),
        301,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "CompareDocuments": {
                    "other_input_name": "compare-input.pdf",
                    "current_is_old": true,
                    "mode": "both"
                }
            }
        }),
    );
    assert_eq!(both["protocol_version"], 12);
    let both_cmp = &both["result"]["Ok"]["Comparison"];
    assert_eq!(both_cmp["mode"], "both");
    assert_eq!(both_cmp["currentIsOld"], true);
    assert_eq!(both_cmp["oldPageCount"], 1);
    assert_eq!(both_cmp["newPageCount"], 1);
    assert_eq!(both_cmp["totalChanges"], 1);
    assert_eq!(both_cmp["visual"]["changedPages"], 1);
    assert!(both_cmp["visual"]["totalRegions"].as_u64().unwrap() >= 1);

    // 2. mode = "visual"
    let visual = run_worker(
        directory.path(),
        302,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "CompareDocuments": {
                    "other_input_name": "compare-input.pdf",
                    "current_is_old": true,
                    "mode": "visual"
                }
            }
        }),
    );
    let visual_cmp = &visual["result"]["Ok"]["Comparison"];
    assert_eq!(visual_cmp["mode"], "visual");
    assert_eq!(visual_cmp["changes"].as_array().unwrap().len(), 0);
    assert_eq!(visual_cmp["oldWords"], 0);
    assert_eq!(visual_cmp["newWords"], 0);
    assert_eq!(visual_cmp["visual"]["changedPages"], 1);
    assert!(visual_cmp["visual"]["totalRegions"].as_u64().unwrap() >= 1);

    // 3. mode = "text"
    let text = run_worker(
        directory.path(),
        303,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "CompareDocuments": {
                    "other_input_name": "compare-input.pdf",
                    "current_is_old": true,
                    "mode": "text"
                }
            }
        }),
    );
    let text_cmp = &text["result"]["Ok"]["Comparison"];
    assert_eq!(text_cmp["mode"], "text");
    assert_eq!(text_cmp["totalChanges"], 1);
    assert!(text_cmp["visual"].is_null());

    // 4. Backward-compatible JSON without `mode` defaults to "both"
    let compat = run_worker(
        directory.path(),
        304,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "CompareDocuments": {
                    "other_input_name": "compare-input.pdf",
                    "current_is_old": false
                }
            }
        }),
    );
    let compat_cmp = &compat["result"]["Ok"]["Comparison"];
    assert_eq!(compat_cmp["mode"], "both");
    assert_eq!(compat_cmp["currentIsOld"], false);
    assert_eq!(compat_cmp["totalChanges"], 1);
    assert!(compat_cmp["visual"]["totalRegions"].as_u64().unwrap() >= 1);

    // 5. Cooperative cancellation via PREPRESS_CANCELLATION_MARKER
    fs::write(directory.path().join("prepress-cancel.requested"), b"").unwrap();
    let cancelled = run_worker(
        directory.path(),
        305,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "CompareDocuments": {
                    "other_input_name": "compare-input.pdf",
                    "current_is_old": true,
                    "mode": "both"
                }
            }
        }),
    );
    assert_eq!(
        cancelled["result"]["Err"]["code"],
        "SESSION_JOB_WORKER_CANCELLED"
    );
}

#[test]
fn split_by_size_worker_splits_validates_and_cancels_over_ipc() {
    use lopdf::{dictionary, Document, Object, Stream};

    fn write_sized_pdf(path: &std::path::Path, page_payload_bytes: &[usize]) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::with_capacity(page_payload_bytes.len());
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
        for &payload_size in page_payload_bytes {
            let width: i64 = 64;
            let height: i64 = ((payload_size / (64 * 3)).max(1)) as i64;
            let pixel_len = (width * height * 3) as usize;
            let mut pixels = Vec::with_capacity(pixel_len);
            for _ in 0..pixel_len {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                pixels.push((rng & 0xFF) as u8);
            }
            let image_id = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Image",
                    "Width" => width,
                    "Height" => height,
                    "ColorSpace" => "DeviceRGB",
                    "BitsPerComponent" => 8,
                },
                pixels,
            ));
            let resources_id = doc.add_object(dictionary! {
                "XObject" => dictionary! {
                    "Im0" => image_id,
                },
            });
            let content_id = doc.add_object(Stream::new(
                dictionary! {},
                b"q 200 0 0 200 50 50 cm /Im0 Do Q\n".to_vec(),
            ));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => resources_id,
                "Contents" => content_id,
            });
            kids.push(Object::Reference(page_id));
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_payload_bytes.len() as i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    // 1. Multi-part split + oversized middle page over real subprocess IPC
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    write_sized_pdf(&snapshot, &[4_000, 4_000, 20_000, 4_000]);
    let max_bytes = 12 * 1024u64;

    let response = run_worker(
        directory.path(),
        401,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "SplitPdfBySize": {
                    "max_bytes": max_bytes
                }
            }
        }),
    );
    let split = &response["result"]["Ok"]["SplitBySizeCopies"];
    assert_eq!(split["report"]["signaturesInvalidated"], false);
    let parts = split["parts"].as_array().expect("parts array");
    assert_eq!(parts.len(), 3, "expected 3 parts: {parts:?}");
    assert_eq!(parts[0]["startPage"], 0);
    assert_eq!(parts[0]["endPage"], 1);
    assert_eq!(parts[0]["exceedsLimit"], false);
    assert!(parts[0]["byteSize"].as_u64().unwrap() <= max_bytes);

    assert_eq!(parts[1]["startPage"], 2);
    assert_eq!(parts[1]["endPage"], 2);
    assert_eq!(parts[1]["exceedsLimit"], true);
    assert!(parts[1]["byteSize"].as_u64().unwrap() > max_bytes);

    assert_eq!(parts[2]["startPage"], 3);
    assert_eq!(parts[2]["endPage"], 3);
    assert_eq!(parts[2]["exceedsLimit"], false);
    assert!(parts[2]["byteSize"].as_u64().unwrap() <= max_bytes);

    // Scratch trial file must be cleaned up.
    assert!(!directory.path().join("split-size-trial.pdf").exists());

    // Every produced file must reopen cleanly in a separate validation worker.
    for (idx, part) in parts.iter().enumerate() {
        let path = std::path::Path::new(part["path"].as_str().unwrap());
        assert!(path.is_file());
        assert_eq!(
            fs::metadata(path).unwrap().len(),
            part["byteSize"].as_u64().unwrap()
        );
        let file_name = path.file_name().unwrap().to_str().unwrap();
        let validation = run_worker(
            directory.path(),
            410 + idx as u64,
            json!({
                "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
                "snapshot_path": snapshot,
                "credential": null,
                "command": {
                    "ValidateMutationOutput": {
                        "output_name": file_name
                    }
                }
            }),
        );
        assert_eq!(validation["result"]["Ok"], "MutationValidated");
    }

    // 2. Signed PDF reports signaturesInvalidated = true
    let signed_dir = tempfile::tempdir().unwrap();
    let signed_snapshot = signed_dir.path().join("snapshot.pdf");
    fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/sanitization/signature.pdf"
        ),
        &signed_snapshot,
    )
    .unwrap();
    let signed_resp = run_worker(
        signed_dir.path(),
        420,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": signed_snapshot,
            "credential": null,
            "command": {
                "SplitPdfBySize": {
                    "max_bytes": 1024 * 1024
                }
            }
        }),
    );
    assert_eq!(
        signed_resp["result"]["Ok"]["SplitBySizeCopies"]["report"]["signaturesInvalidated"], true,
        "{signed_resp}"
    );

    // 3. Invalid max_bytes returns SESSION_JOB_INVALID_SPLIT_SIZE
    let invalid_resp = run_worker(
        directory.path(),
        421,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "SplitPdfBySize": {
                    "max_bytes": 512
                }
            }
        }),
    );
    assert_eq!(
        invalid_resp["result"]["Err"]["code"],
        "SESSION_JOB_INVALID_SPLIT_SIZE"
    );

    // 4. Cooperative cancellation via PREPRESS_CANCELLATION_MARKER
    fs::write(directory.path().join("prepress-cancel.requested"), b"").unwrap();
    let cancelled = run_worker(
        directory.path(),
        422,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": {
                "SplitPdfBySize": {
                    "max_bytes": max_bytes
                }
            }
        }),
    );
    assert_eq!(
        cancelled["result"]["Err"]["code"],
        "SESSION_JOB_WORKER_CANCELLED"
    );
    assert!(!directory.path().join("split-size-trial.pdf").exists());
}

#[test]
fn ephemeral_job_worker_extracts_structured_pages_text_with_limits_credentials_and_cancellation() {
    let fixture_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");

    // 1. Multi-page extraction (empty = all pages, explicit reordered subset, camelCase wire keys).
    let directory = tempfile::tempdir().unwrap();
    let snapshot = directory.path().join("snapshot.pdf");
    fs::copy(fixture_root.join("pdf/reorder-rich.pdf"), &snapshot).unwrap();

    let all_resp = run_worker(
        directory.path(),
        430,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "ExtractPagesText": { "pages": [] } }
        }),
    );
    assert_eq!(all_resp["protocol_version"], JOB_WORKER_PROTOCOL_VERSION);
    let all_payload = &all_resp["result"]["Ok"]["ExtractedPagesText"];
    assert_eq!(all_payload["totalPageCount"], 3);
    assert!(all_payload.get("total_page_count").is_none());
    let all_pages = all_payload["pages"].as_array().unwrap();
    assert_eq!(all_pages.len(), 3);
    for (idx, entry) in all_pages.iter().enumerate() {
        assert_eq!(entry["pageIndex"], idx);
        assert!(entry.get("page_index").is_none());
        let text = entry["text"].as_str().unwrap();
        assert!(!text.trim().is_empty());
        assert!(!text.contains("--- Sayfa"));
    }

    assert!(all_pages[0]["text"].as_str().unwrap().contains("PAGE-ONE"));
    assert!(all_pages[1]["text"].as_str().unwrap().contains("PAGE-TWO"));
    assert!(all_pages[2]["text"]
        .as_str()
        .unwrap()
        .contains("PAGE-THREE"));

    let subset_resp = run_worker(
        directory.path(),
        431,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "ExtractPagesText": { "pages": [2, 0] } }
        }),
    );
    let subset_payload = &subset_resp["result"]["Ok"]["ExtractedPagesText"];
    assert_eq!(subset_payload["totalPageCount"], 3);
    let subset_pages = subset_payload["pages"].as_array().unwrap();
    assert_eq!(subset_pages.len(), 2);
    assert_eq!(subset_pages[0]["pageIndex"], 2);
    assert_eq!(subset_pages[0]["text"], all_pages[2]["text"]);
    assert_eq!(subset_pages[1]["pageIndex"], 0);
    assert_eq!(subset_pages[1]["text"], all_pages[0]["text"]);

    // 2. Out-of-range page index & MAX_JOB_PAGES input limit.
    let invalid_resp = run_worker(
        directory.path(),
        432,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "ExtractPagesText": { "pages": [0, 99] } }
        }),
    );
    assert_eq!(
        invalid_resp["result"]["Err"]["code"],
        "SESSION_JOB_INVALID_PAGE"
    );

    let oversized_pages = vec![0u32; 10_001];
    let limit_resp = run_worker(
        directory.path(),
        433,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "ExtractPagesText": { "pages": oversized_pages } }
        }),
    );
    assert_eq!(
        limit_resp["result"]["Err"]["code"],
        "SESSION_JOB_INPUT_LIMIT_EXCEEDED"
    );

    // 3. Cooperative cancellation via PREPRESS_CANCELLATION_MARKER.
    fs::write(directory.path().join("prepress-cancel.requested"), b"").unwrap();
    let cancelled = run_worker(
        directory.path(),
        434,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": snapshot,
            "credential": null,
            "command": { "ExtractPagesText": { "pages": [] } }
        }),
    );
    assert_eq!(
        cancelled["result"]["Err"]["code"],
        "SESSION_JOB_WORKER_CANCELLED"
    );

    // 4. Scanned/blank page preservation over worker IPC.
    let scanned_dir = tempfile::tempdir().unwrap();
    let scanned_snapshot = scanned_dir.path().join("snapshot.pdf");
    fs::copy(
        fixture_root.join("pdf/scanned-turkish.pdf"),
        &scanned_snapshot,
    )
    .unwrap();
    let scanned_resp = run_worker(
        scanned_dir.path(),
        435,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": scanned_snapshot,
            "credential": null,
            "command": { "ExtractPagesText": { "pages": [] } }
        }),
    );
    let scanned_payload = &scanned_resp["result"]["Ok"]["ExtractedPagesText"];
    assert_eq!(scanned_payload["totalPageCount"], 7);
    let scanned_pages = scanned_payload["pages"].as_array().unwrap();
    assert_eq!(scanned_pages.len(), 7);
    assert!(scanned_pages[0]["text"].as_str().unwrap().trim().is_empty());
    assert!(!scanned_pages[5]["text"].as_str().unwrap().trim().is_empty());
    assert!(scanned_pages[6]["text"].as_str().unwrap().trim().is_empty());

    // 5. Rotated & cropped page text over worker IPC.
    for (fixture_rel, id) in [
        ("redaction/rotations.pdf", 436u64),
        ("redaction/cropbox-mediabox-diff.pdf", 437u64),
    ] {
        let geom_dir = tempfile::tempdir().unwrap();
        let geom_snapshot = geom_dir.path().join("snapshot.pdf");
        fs::copy(fixture_root.join(fixture_rel), &geom_snapshot).unwrap();
        let geom_resp = run_worker(
            geom_dir.path(),
            id,
            json!({
                "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
                "snapshot_path": geom_snapshot,
                "credential": null,
                "command": { "ExtractPagesText": { "pages": [] } }
            }),
        );
        let geom_payload = &geom_resp["result"]["Ok"]["ExtractedPagesText"];
        let geom_pages = geom_payload["pages"].as_array().unwrap();
        assert!(!geom_pages.is_empty(), "{fixture_rel}");
        assert!(
            geom_pages
                .iter()
                .any(|p| !p["text"].as_str().unwrap().trim().is_empty()),
            "{fixture_rel} should extract text"
        );
    }

    // 6. Encrypted snapshot with credential succeeds; without credential fails cleanly.
    let enc_dir = tempfile::tempdir().unwrap();
    let enc_snapshot = enc_dir.path().join("snapshot.pdf");
    fs::copy(fixture_root.join("pdf/encrypted.pdf"), &enc_snapshot).unwrap();
    let enc_ok = run_worker(
        enc_dir.path(),
        438,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": enc_snapshot,
            "credential": "fixture-password",
            "command": { "ExtractPagesText": { "pages": [] } }
        }),
    );
    let enc_payload = &enc_ok["result"]["Ok"]["ExtractedPagesText"];
    assert!(enc_payload["totalPageCount"].as_u64().unwrap() >= 1);
    assert_eq!(
        enc_payload["pages"].as_array().unwrap().len(),
        enc_payload["totalPageCount"].as_u64().unwrap() as usize
    );

    let enc_missing = run_worker(
        enc_dir.path(),
        439,
        json!({
            "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
            "snapshot_path": enc_snapshot,
            "credential": null,
            "command": { "ExtractPagesText": { "pages": [0] } }
        }),
    );
    assert_eq!(
        enc_missing["result"]["Err"]["code"],
        "SESSION_JOB_PDF_OPEN_FAILED"
    );
}
