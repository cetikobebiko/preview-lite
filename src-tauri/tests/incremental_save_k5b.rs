//! NATIVE_PLATFORM integration tests for K5-B incremental save compaction
//! ("PDFium düzenlesin, lopdf yalnız değişen nesneleri artımlı yazsın";
//! `docs/engineering/undo-redo-and-incremental-save-design.md` §9.1).

use lopdf::{
    dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream,
};
use parking_lot::{Mutex, RwLock};
use pdfium_render::prelude::*;
use preview_alternative_lib::annotations::NormalizedPageRect;
use preview_alternative_lib::document_session;
use preview_alternative_lib::forms::fill::{FormFieldEdit, FormFieldValue};
use preview_alternative_lib::incremental_save::{
    find_xref_inconsistency, save_mutation_for_pages_checked as save_mutation_for_pages,
    validate_append_only_checked as validate_append_only, RawDocument, WriteMode,
};
use preview_alternative_lib::job_worker::{
    JobCommand, MutationRecipe, JOB_WORKER_PROTOCOL_VERSION,
};
use preview_alternative_lib::page_marks::{HeaderFooterSpec, MarkDate, PageMarkOp, WatermarkSpec};
use preview_alternative_lib::pdf_engine::render_service::RenderService;
use preview_alternative_lib::pdf_engine::subprocess_manager::{PdfiumWorkerBroker, WorkerLauncher};
use preview_alternative_lib::signature_verification::inspect::inspect_signatures;
use preview_alternative_lib::signature_verification::{
    validate_report, ByteRangeStatus, CryptographicIntegrityStatus,
};
use preview_alternative_lib::{
    get_pdfium, hex_lower, ActiveRenderTasks, ActiveSearchId, PasswordCache, SearchCache,
    TextLayoutCache,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::ffi::{c_void, OsString};
use std::fs;
use std::io::Write;
use std::os::raw::{c_int, c_ulong};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use tauri::Manager;

static PDFIUM_TEST_MUTEX: Mutex<()> = Mutex::new(());

fn fixture(relative: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(relative)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(Sha256::digest(bytes))
}

fn find_first(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn find_last(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

/// Runs a real `--run-job-worker` subprocess for `MutationRecipe`, returning the mutated bytes.
fn run_mutation_worker(dir: &Path, id: u64, input_bytes: &[u8], recipe: MutationRecipe) -> Vec<u8> {
    let job_dir = dir.join(format!("job-{id}"));
    fs::create_dir_all(&job_dir).unwrap();
    let snapshot = job_dir.join("snapshot.pdf");
    fs::write(&snapshot, input_bytes).unwrap();
    let output_name = format!("mutated-{id}.pdf");
    let response_path = job_dir.join(format!("worker-response-{id}.json"));
    let request = json!({
        "protocol_version": JOB_WORKER_PROTOCOL_VERSION,
        "authoritative_job_id": format!("k5b-test-job-{id}"),
        "authoritative_session_id": format!("k5b-test-session-{id}"),
        "snapshot_path": snapshot,
        "credential": null,
        "command": JobCommand::MutatePdf {
            recipe,
            output_name: output_name.clone(),
        }
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_preview-alternative"))
        .arg("--run-job-worker")
        .arg("--job-request-stdin")
        .arg("--job-response")
        .arg(&response_path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&request).unwrap())
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "job worker failed with status {status}");
    let response: Value = serde_json::from_slice(&fs::read(&response_path).unwrap()).unwrap();
    assert!(
        response["result"].get("Ok").is_some(),
        "job worker returned error: {response}"
    );
    fs::read(job_dir.join(&output_name)).unwrap()
}

/// Raw `FPDF_SaveAsCopy(FPDF_INCREMENTAL)` helper for measuring raw PDFium tail and render parity.
#[repr(C)]
struct VecWriter {
    base: FPDF_FILEWRITE,
    bytes: Vec<u8>,
}

unsafe extern "C" fn vec_write_block(
    this: *mut FPDF_FILEWRITE,
    data: *const c_void,
    size: c_ulong,
) -> c_int {
    let writer = unsafe { &mut *this.cast::<VecWriter>() };
    if size > 0 && !data.is_null() {
        let slice = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
        writer.bytes.extend_from_slice(slice);
    }
    1
}

fn save_raw_pdfium_incremental(
    bindings: &dyn PdfiumLibraryBindings,
    doc_handle: FPDF_DOCUMENT,
) -> Vec<u8> {
    let mut writer = Box::new(VecWriter {
        base: FPDF_FILEWRITE {
            version: 1,
            WriteBlock: Some(vec_write_block),
        },
        bytes: Vec::new(),
    });
    let ok = bindings.FPDF_SaveAsCopy(doc_handle, &mut writer.base, 1 /* FPDF_INCREMENTAL */);
    assert!(bindings.is_true(ok), "raw FPDF_SaveAsCopy failed");
    writer.bytes
}

fn render_page_sha256(
    bindings: &dyn PdfiumLibraryBindings,
    doc: &RawDocument<'_>,
    page_index: i32,
) -> String {
    let page = bindings.FPDF_LoadPage(doc.handle, page_index);
    assert!(!page.is_null(), "failed to load page {page_index}");
    let w_pt = bindings.FPDF_GetPageWidthF(page);
    let h_pt = bindings.FPDF_GetPageHeightF(page);
    let scale = 400.0 / f64::from(w_pt.max(h_pt).max(1.0));
    let bw = (f64::from(w_pt) * scale).round().clamp(1.0, 400.0) as i32;
    let bh = (f64::from(h_pt) * scale).round().clamp(1.0, 400.0) as i32;
    let bmp = bindings.FPDFBitmap_Create(bw, bh, 0);
    assert!(!bmp.is_null());
    bindings.FPDFBitmap_FillRect(bmp, 0, 0, bw, bh, 0xFFFF_FFFF);
    bindings.FPDF_RenderPageBitmap(bmp, page, 0, 0, bw, bh, 0, 1 /* FPDF_ANNOT */);
    let stride = bindings.FPDFBitmap_GetStride(bmp) as usize;
    let buf = bindings.FPDFBitmap_GetBuffer(bmp) as *const u8;
    let row_bytes = (bw as usize) * 4;
    let pixels = unsafe { std::slice::from_raw_parts(buf, stride * bh as usize) };
    let mut hasher = Sha256::new();
    for row in 0..(bh as usize) {
        let start = row * stride;
        hasher.update(&pixels[start..start + row_bytes]);
    }
    bindings.FPDFBitmap_Destroy(bmp);
    bindings.FPDF_ClosePage(page);
    hex_lower(hasher.finalize())
}

/// Builds a 2-page PDF with >512 KB FlateDecode RGB image XObjects per page and an editable
/// AcroForm text field on page 0. When `indirect_length == true`, each image stream's `/Length`
/// is an indirect reference (`N 0 R`) to a separate integer object.
fn build_image_heavy_form_pdf(indirect_length: bool) -> Vec<u8> {
    use miniz_oxide::deflate::compress_to_vec_zlib;

    const IMG_W: usize = 512;
    const IMG_H: usize = 360;
    // Deterministic high-entropy pixels so the Flate-compressed stream itself is >512 KB.
    let make_compressed_pixels = |seed: u64| -> Vec<u8> {
        let mut raw = Vec::with_capacity(IMG_W * IMG_H * 3);
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        for _ in 0..(IMG_W * IMG_H * 3) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            raw.push((state >> 56) as u8);
        }
        compress_to_vec_zlib(&raw, 1)
    };

    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let helv_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });

    let img0_pixels = make_compressed_pixels(17);
    let img1_pixels = make_compressed_pixels(91);
    assert!(
        img0_pixels.len() > 500_000 && img1_pixels.len() > 500_000,
        "compressed image streams should exceed 500 KB (got {}, {})",
        img0_pixels.len(),
        img1_pixels.len()
    );
    let img0_len_id = if indirect_length {
        Some(doc.add_object(Object::Integer(img0_pixels.len() as i64)))
    } else {
        None
    };
    let img1_len_id = if indirect_length {
        Some(doc.add_object(Object::Integer(img1_pixels.len() as i64)))
    } else {
        None
    };

    let make_image = |pixels: Vec<u8>, len_ref: Option<(u32, u16)>| {
        let d = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => IMG_W as i64,
            "Height" => IMG_H as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "FlateDecode",
        };
        let mut stream = Stream::new(d, pixels);
        if let Some(id) = len_ref {
            stream.dict.set("Length", Object::Reference(id));
        }
        stream
    };

    let img0_id = doc.add_object(make_image(img0_pixels, img0_len_id));
    let img1_id = doc.add_object(make_image(img1_pixels, img1_len_id));

    let content0_id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 300 0 0 400 72 180 cm /Im0 Do Q BT /Helv 14 Tf 72 740 Td (Page 1 sample text) Tj ET"
            .to_vec(),
    ));
    let content1_id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 300 0 0 400 72 180 cm /Im1 Do Q BT /Helv 14 Tf 72 740 Td (Page 2 sample text) Tj ET"
            .to_vec(),
    ));

    let page0_id = doc.new_object_id();
    let page1_id = doc.new_object_id();

    let field_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Tx",
        "T" => Object::string_literal("FullName"),
        "DV" => Object::string_literal("DefaultUser"),
        "V" => Object::string_literal("InitialUser"),
        "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
        "Rect" => vec![72.into(), 660.into(), 300.into(), 690.into()],
        "P" => page0_id,
        "F" => 4,
    });

    doc.objects.insert(
        page0_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "Helv" => helv_id },
                "XObject" => dictionary! { "Im0" => img0_id },
            },
            "Contents" => content0_id,
            "Annots" => vec![field_id.into()],
        }),
    );
    doc.objects.insert(
        page1_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "Helv" => helv_id },
                "XObject" => dictionary! { "Im1" => img1_id },
            },
            "Contents" => content1_id,
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page0_id.into(), page1_id.into()],
            "Count" => 2,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => dictionary! {
            "Fields" => vec![field_id.into()],
            "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv_id } },
            "DA" => Object::string_literal("/Helv 12 Tf 0 g"),
            "NeedAppearances" => true,
        },
    });
    doc.trailer.set("Root", catalog_id);

    if !indirect_length {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        return bytes;
    }

    // lopdf::Document::save_to rewrites direct /Length; write indirect /Length streams manually
    // so `/Length N 0 R` is genuinely preserved on disk.
    let mut bytes = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets: std::collections::BTreeMap<u32, usize> = Default::default();
    for (&(obj_num, gen_num), obj) in &doc.objects {
        offsets.insert(obj_num, bytes.len());
        bytes.extend_from_slice(format!("{obj_num} {gen_num} obj\n").as_bytes());
        match obj {
            Object::Stream(stream) => {
                let mut d = stream.dict.clone();
                if !d.has(b"Length") {
                    d.set("Length", stream.content.len() as i64);
                }
                let mut tmp = Vec::new();
                let mut single = Document::new();
                single.objects.insert((1, 0), Object::Dictionary(d));
                single.save_to(&mut tmp).unwrap();
                let start = find_first(&tmp, b"<<").unwrap();
                let end = find_first(&tmp[start..], b"endobj").unwrap() + start;
                bytes.extend_from_slice(tmp[start..end].trim_ascii_end());
                bytes.extend_from_slice(b"\nstream\n");
                bytes.extend_from_slice(&stream.content);
                bytes.extend_from_slice(b"\nendstream\nendobj\n");
            }
            _ => {
                let mut tmp = Vec::new();
                let mut single = Document::new();
                single.objects.insert((1, 0), obj.clone());
                single.save_to(&mut tmp).unwrap();
                let start = find_first(&tmp, b"1 0 obj").unwrap() + b"1 0 obj".len();
                let end = find_first(&tmp[start..], b"endobj").unwrap() + start;
                bytes.extend_from_slice(tmp[start..end].trim_ascii());
                bytes.extend_from_slice(b"\nendobj\n");
            }
        }
    }
    let xref_offset = bytes.len();
    let size = doc.max_id + 1;
    bytes.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for num in 1..size {
        if let Some(&off) = offsets.get(&num) {
            bytes.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        } else {
            bytes.extend_from_slice(b"0000000000 65535 f \n");
        }
    }
    bytes.extend_from_slice(
        format!(
            "trailer\n<</Size {size} /Root {} 0 R>>\nstartxref\n{xref_offset}\n%%EOF\n",
            catalog_id.0
        )
        .as_bytes(),
    );
    assert_eq!(find_xref_inconsistency(&bytes), None);
    let expected_indirect = format!("/Length {} 0 R", img0_len_id.unwrap().0);
    assert!(
        find_first(&bytes, expected_indirect.as_bytes()).is_some(),
        "indirect /Length fixture must serialize `{expected_indirect}` on disk"
    );
    bytes
}

/// Validates an append-only output that may contain 1 or more chained incremental revisions
/// (e.g., `page_marks` with `behind: true`, which appends a K5-B revision followed by a tiny
/// `/Contents` reorder revision).
fn assert_append_only_chain(input: &[u8], input_digest: &str, output: &[u8], label: &str) {
    assert!(
        output.len() > input.len(),
        "{label}: output must be longer than input"
    );
    assert_eq!(
        sha256_hex(&output[..input.len()]),
        input_digest,
        "{label}: original prefix bytes must be untouched"
    );
    assert_eq!(find_xref_inconsistency(output), None, "{label}");
    // Verify the appended tail starts with a revision whose /Prev chains onto input's startxref.
    let input_startxref_pos = find_last(input, b"startxref").unwrap();
    let input_xref: usize = String::from_utf8_lossy(&input[input_startxref_pos + 9..])
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap();
    let tail = &output[input.len()..];
    let expected_prev = format!("/Prev {input_xref}");
    assert!(
        find_first(tail, expected_prev.as_bytes()).is_some(),
        "{label}: appended revision chain must link /Prev {input_xref}"
    );
}

#[test]
fn image_heavy_bloat_reduction_across_all_five_callers_direct_and_indirect_length() {
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let dir = tempfile::tempdir().unwrap();

    for (variant, indirect_length) in [("direct-length", false), ("indirect-length", true)] {
        let input = build_image_heavy_form_pdf(indirect_length);
        let input_digest = sha256_hex(&input);

        // Measure raw PDFium incremental tail for rotating page 0 (bloated with 537 KB image).
        let raw_rotate_tail = {
            let source = dir.path().join(format!("raw-{variant}.pdf"));
            fs::write(&source, &input).unwrap();
            let pdfium = get_pdfium().unwrap();
            let bindings = pdfium.bindings();
            let doc = RawDocument::open(bindings, source.to_str().unwrap(), None).unwrap();
            let page = bindings.FPDF_LoadPage(doc.handle, 0);
            bindings.FPDFPage_SetRotation(page, 1);
            bindings.FPDF_ClosePage(page);
            let raw = save_raw_pdfium_incremental(bindings, doc.handle);
            raw.len() - input.len()
        };
        assert!(
            raw_rotate_tail > 500_000,
            "{variant}: expected raw PDFium tail > 500 KB, got {raw_rotate_tail}"
        );

        // Direct save_mutation_for_pages check asserting WriteMode::Appended.
        {
            let source = dir.path().join(format!("direct-{variant}.pdf"));
            let temp = dir.path().join(format!("direct-{variant}-temp.pdf"));
            fs::write(&source, &input).unwrap();
            let mode = {
                let pdfium = get_pdfium().unwrap();
                let bindings = pdfium.bindings();
                let doc = RawDocument::open(bindings, source.to_str().unwrap(), None).unwrap();
                let page = bindings.FPDF_LoadPage(doc.handle, 0);
                bindings.FPDFPage_SetRotation(page, 1);
                bindings.FPDF_ClosePage(page);
                save_mutation_for_pages(&doc, &source, &temp, &[0]).unwrap()
            };
            assert_eq!(mode, WriteMode::Appended, "{variant}: direct save_mutation");
            let out = fs::read(&temp).unwrap();
            let k5b_tail = out.len() - input.len();
            assert!(
                k5b_tail * 10 < raw_rotate_tail && k5b_tail < 10_000,
                "{variant}: direct rotate tail={k5b_tail} vs raw={raw_rotate_tail}"
            );
            validate_append_only(&input, &input_digest, &out).unwrap();
            assert_eq!(find_xref_inconsistency(&out), None);
        }

        // All 5 callers via real job-worker subprocesses:
        let xfdf = r##"<?xml version="1.0" encoding="UTF-8"?>
<xfdf xmlns="http://ns.adobe.com/xfdf/" xml:space="preserve">
  <annots>
    <highlight page="0" color="#FFCC00" rect="72,730,220,755" coords="72,755,220,755,72,730,220,730">
      <contents>Imported highlight</contents>
    </highlight>
  </annots>
</xfdf>"##;

        let cases: Vec<(&str, MutationRecipe, usize, bool)> = vec![
            (
                "manipulation::rotate_page",
                MutationRecipe::RotatePage {
                    page_index: 0,
                    degrees: 90,
                },
                10_000,
                false,
            ),
            (
                "manipulation::delete_pages",
                MutationRecipe::DeletePages {
                    page_indices: vec![1],
                },
                10_000,
                false,
            ),
            (
                "manipulation::insert_blank_page",
                MutationRecipe::InsertBlankPage {
                    at_index: 1,
                    width: 612.0,
                    height: 792.0,
                },
                10_000,
                false,
            ),
            (
                "annotations::add_highlight",
                MutationRecipe::AddAnnotation {
                    page_index: 0,
                    annot_type: "Highlight".to_string(),
                    normalized_rect: NormalizedPageRect {
                        x: 0.1,
                        y: 0.1,
                        width: 0.3,
                        height: 0.05,
                    },
                    ink_strokes: None,
                    color: "#FFCC00".to_string(),
                    contents: Some("K5B highlight".to_string()),
                    options: None,
                },
                10_000,
                false,
            ),
            (
                "annotations::add_text",
                MutationRecipe::AddAnnotation {
                    page_index: 0,
                    annot_type: "Text".to_string(),
                    normalized_rect: NormalizedPageRect {
                        x: 0.2,
                        y: 0.2,
                        width: 0.05,
                        height: 0.05,
                    },
                    ink_strokes: None,
                    color: "#FFCC00".to_string(),
                    contents: Some("K5B note".to_string()),
                    options: None,
                },
                10_000,
                false,
            ),
            (
                "annotations::import_xfdf",
                MutationRecipe::ImportXfdf {
                    source_path: None,
                    input_name: None,
                    xfdf: Some(xfdf.to_string()),
                },
                10_000,
                false,
            ),
            (
                "forms::fill",
                MutationRecipe::FillFormFields {
                    edits: vec![FormFieldEdit {
                        page_index: 0,
                        annot_index: 0,
                        field_name: "FullName".to_string(),
                        value: FormFieldValue::Text {
                            text: "Ada Lovelace".to_string(),
                        },
                    }],
                },
                15_000,
                false,
            ),
            (
                "forms::reset",
                MutationRecipe::ResetFormFields { pages: vec![0] },
                15_000,
                false,
            ),
            (
                "page_marks::header_footer",
                MutationRecipe::PageMarks {
                    op: PageMarkOp::HeaderFooter {
                        spec: HeaderFooterSpec {
                            texts: vec![
                                "Header".to_string(),
                                String::new(),
                                "Page <<1>>".to_string(),
                                String::new(),
                                String::new(),
                                String::new(),
                            ],
                            font_size: 10.0,
                            color: "#333333".to_string(),
                            margins: [24.0, 24.0, 24.0, 24.0],
                            start_number: 1,
                            date: MarkDate {
                                year: 2026,
                                month: 12,
                                day: 24,
                            },
                        },
                        replace: false,
                    },
                    pages: vec![0],
                },
                15_000,
                false,
            ),
            (
                "page_marks::watermark_behind",
                MutationRecipe::PageMarks {
                    op: PageMarkOp::Watermark {
                        spec: WatermarkSpec {
                            text: "DRAFT".to_string(),
                            font_size: 36.0,
                            color: "#888888".to_string(),
                            opacity: 0.3,
                            rotation: 45.0,
                            offset: [0.0, 0.0],
                            behind: true,
                        },
                        replace: false,
                    },
                    pages: vec![0],
                },
                15_000,
                true,
            ),
        ];

        let mut job_seq = if indirect_length { 100 } else { 1 };
        for (label, recipe, max_tail_bytes, multi_revision) in cases {
            job_seq += 1;
            let output = run_mutation_worker(dir.path(), job_seq, &input, recipe);
            if multi_revision {
                assert_append_only_chain(
                    &input,
                    &input_digest,
                    &output,
                    &format!("{variant}/{label}"),
                );
            } else {
                validate_append_only(&input, &input_digest, &output)
                    .unwrap_or_else(|e| panic!("{variant}/{label}: {e}"));
                assert_eq!(find_xref_inconsistency(&output), None, "{variant}/{label}");
            }
            let tail = output.len() - input.len();
            let reduction_pct = 100.0 * (1.0 - (tail as f64 / raw_rotate_tail as f64));
            println!(
                "K5B_BLOAT\t{variant}\t{label}\traw_tail={raw_rotate_tail}\tk5b_tail={tail}\treduction={reduction_pct:.2}%"
            );
            assert!(
                reduction_pct > 90.0 && tail < max_tail_bytes,
                "{variant}/{label}: tail={tail} bytes (raw={raw_rotate_tail}, reduction={reduction_pct:.2}%)"
            );
        }
    }
}

/// Synthesizes a valid minimal PDF containing a `/Linearized 1` parameter dictionary.
fn build_linearized_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let _lin_id = doc.add_object(dictionary! {
        "Linearized" => 1,
        "L" => 1024,
        "H" => vec![0.into(), 0.into()],
        "O" => 4,
        "E" => 512,
        "N" => 1,
        "T" => 800,
    });
    let pages_id = doc.new_object_id();
    let img_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 128,
            "Height" => 128,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        vec![0x5Au8; 128 * 128 * 3],
    ));
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 100 0 0 100 50 50 cm /Im0 Do Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => img_id } },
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
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn xref_and_pdf_structure_matrix_including_chained_saves_and_linearized() {
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let dir = tempfile::tempdir().unwrap();
    let pdfium = get_pdfium().unwrap();
    let bindings = pdfium.bindings();

    let matrix: Vec<(&str, Vec<u8>)> = vec![
        (
            "classic-three-pages",
            fs::read(fixture("pdf/three-distinct-pages.pdf")).unwrap(),
        ),
        (
            "classic-incremental-revision",
            fs::read(fixture("sanitization/incremental-revision.pdf")).unwrap(),
        ),
        (
            "xref-stream-objstm",
            fs::read(fixture("sanitization/object-xref-stream.pdf")).unwrap(),
        ),
        (
            "xref-stream-chain",
            fs::read(fixture("sanitization/incremental-xref-stream-chain.pdf")).unwrap(),
        ),
        (
            "redaction-objstm",
            fs::read(fixture("redaction/object-stream.pdf")).unwrap(),
        ),
        (
            "hybrid-xrefstm",
            fs::read(fixture("sanitization/hybrid-xref.pdf")).unwrap(),
        ),
        ("linearized-synthetic", build_linearized_pdf()),
    ];

    for (label, input) in matrix {
        let source = dir.path().join(format!("{label}-src.pdf"));
        let temp = dir.path().join(format!("{label}-out.pdf"));
        fs::write(&source, &input).unwrap();
        let doc = RawDocument::open(bindings, source.to_str().unwrap(), None).unwrap();
        let page = bindings.FPDF_LoadPage(doc.handle, 0);
        let prev_rot = bindings.FPDFPage_GetRotation(page);
        let new_rot = (prev_rot + 1) % 4;
        bindings.FPDFPage_SetRotation(page, new_rot);
        bindings.FPDF_ClosePage(page);
        let mode = save_mutation_for_pages(&doc, &source, &temp, &[0])
            .unwrap_or_else(|e| panic!("{label}: {e}"));
        drop(doc);
        assert_eq!(mode, WriteMode::Appended, "{label}");

        let output = fs::read(&temp).unwrap();
        validate_append_only(&input, &sha256_hex(&input), &output)
            .unwrap_or_else(|e| panic!("{label}: {e}"));
        assert_eq!(find_xref_inconsistency(&output), None, "{label}");

        let reopened = RawDocument::open(bindings, temp.to_str().unwrap(), None)
            .unwrap_or_else(|| panic!("{label}: PDFium failed to reopen"));
        let page = bindings.FPDF_LoadPage(reopened.handle, 0);
        assert_eq!(bindings.FPDFPage_GetRotation(page), new_rot, "{label}");
        bindings.FPDF_ClosePage(page);
    }

    // Multi-step chained K5-B incremental saves (3 consecutive mutations on same file).
    let base = build_image_heavy_form_pdf(false);
    let rev1 = run_mutation_worker(
        dir.path(),
        301,
        &base,
        MutationRecipe::RotatePage {
            page_index: 0,
            degrees: 90,
        },
    );
    validate_append_only(&base, &sha256_hex(&base), &rev1).unwrap();
    assert_eq!(find_xref_inconsistency(&rev1), None);

    let rev2 = run_mutation_worker(
        dir.path(),
        302,
        &rev1,
        MutationRecipe::AddAnnotation {
            page_index: 0,
            annot_type: "Highlight".to_string(),
            normalized_rect: NormalizedPageRect {
                x: 0.1,
                y: 0.1,
                width: 0.25,
                height: 0.05,
            },
            ink_strokes: None,
            color: "#FFCC00".to_string(),
            contents: Some("Chain step 2".to_string()),
            options: None,
        },
    );
    validate_append_only(&rev1, &sha256_hex(&rev1), &rev2).unwrap();
    assert_eq!(find_xref_inconsistency(&rev2), None);

    let rev3 = run_mutation_worker(
        dir.path(),
        303,
        &rev2,
        MutationRecipe::PageMarks {
            op: PageMarkOp::Watermark {
                spec: WatermarkSpec {
                    text: "CHAINED".to_string(),
                    font_size: 28.0,
                    color: "#666666".to_string(),
                    opacity: 0.4,
                    rotation: 30.0,
                    offset: [0.0, 0.0],
                    behind: false,
                },
                replace: false,
            },
            pages: vec![0],
        },
    );
    validate_append_only(&rev2, &sha256_hex(&rev2), &rev3).unwrap();
    assert_eq!(find_xref_inconsistency(&rev3), None);
    assert!(rev3.starts_with(&base));
    let total_growth = rev3.len() - base.len();
    assert!(
        total_growth < 30_000,
        "3 chained K5-B saves on 1 MB image PDF grew only {total_growth} bytes"
    );

    let final_path = dir.path().join("chained-final.pdf");
    fs::write(&final_path, &rev3).unwrap();
    let reopened = RawDocument::open(bindings, final_path.to_str().unwrap(), None).unwrap();
    let page = bindings.FPDF_LoadPage(reopened.handle, 0);
    assert_eq!(bindings.FPDFPage_GetRotation(page), 1);
    assert!(bindings.FPDFPage_GetAnnotCount(page) >= 2); // Form widget + Highlight
    bindings.FPDF_ClosePage(page);
}

#[test]
fn signed_pdf_preserves_byte_prefix_passes_g2_and_refuses_inconsistent_xref() {
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let dir = tempfile::tempdir().unwrap();

    let signed_fixture = fixture("signature/sig-09-rsa-pkcs1-sha256.pdf");
    let before_report = inspect_signatures(&signed_fixture, None, "k5b-sig-before", 1).unwrap();
    validate_report(&before_report, "k5b-sig-before", 1).unwrap();
    assert_eq!(before_report.signatures.len(), 1);
    let before_revisions = before_report.revisions.revision_ends.len();

    let input = fs::read(&signed_fixture).unwrap();
    let source = dir.path().join("signed-src.pdf");
    let temp = dir.path().join("signed-out.pdf");
    fs::write(&source, &input).unwrap();

    let sig_before = {
        let pdfium = get_pdfium().unwrap();
        let bindings = pdfium.bindings();
        let doc = RawDocument::open(bindings, source.to_str().unwrap(), None).unwrap();
        let sig_before = bindings.FPDF_GetSignatureCount(doc.handle);
        assert_eq!(sig_before, 1);
        let page = bindings.FPDF_LoadPage(doc.handle, 0);
        bindings.FPDFPage_SetRotation(page, 1);
        bindings.FPDF_ClosePage(page);

        let mode = save_mutation_for_pages(&doc, &source, &temp, &[0]).unwrap();
        drop(doc);
        assert_eq!(mode, WriteMode::Appended);

        let output = fs::read(&temp).unwrap();
        assert!(output.starts_with(&input));
        validate_append_only(&input, &sha256_hex(&input), &output).unwrap();
        assert_eq!(find_xref_inconsistency(&output), None);

        let reopened = RawDocument::open(bindings, temp.to_str().unwrap(), None).unwrap();
        assert_eq!(bindings.FPDF_GetSignatureCount(reopened.handle), sig_before);
        drop(reopened);
        sig_before
    };
    assert_eq!(sig_before, 1);

    // G2 offline cryptographic signature verification MUST still pass over untouched ByteRange
    // with exactly 1 later revision!
    let after_report = inspect_signatures(&temp, None, "k5b-sig-after", 2).unwrap();
    validate_report(&after_report, "k5b-sig-after", 2).unwrap();
    assert_eq!(after_report.signatures.len(), 1);
    let sig = &after_report.signatures[0];
    assert_eq!(sig.byte_range_status, ByteRangeStatus::Valid, "{sig:#?}");
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid,
        "{sig:#?}"
    );
    assert_eq!(
        after_report.revisions.revision_ends.len(),
        before_revisions + 1,
        "K5-B compaction should add exactly 1 incremental revision"
    );

    let pdfium = get_pdfium().unwrap();
    let bindings = pdfium.bindings();

    // Also verify sanitization/signature.pdf preserves byte prefix + WriteMode::Appended.
    let san_sig_input = fs::read(fixture("sanitization/signature.pdf")).unwrap();
    let san_src = dir.path().join("san-sig-src.pdf");
    let san_out = dir.path().join("san-sig-out.pdf");
    fs::write(&san_src, &san_sig_input).unwrap();
    let san_doc = RawDocument::open(bindings, san_src.to_str().unwrap(), None).unwrap();
    let san_sigs = bindings.FPDF_GetSignatureCount(san_doc.handle);
    let p0 = bindings.FPDF_LoadPage(san_doc.handle, 0);
    bindings.FPDFPage_SetRotation(p0, 1);
    bindings.FPDF_ClosePage(p0);
    let san_mode = save_mutation_for_pages(&san_doc, &san_src, &san_out, &[0]).unwrap();
    drop(san_doc);
    assert_eq!(san_mode, WriteMode::Appended);
    let san_bytes = fs::read(&san_out).unwrap();
    validate_append_only(&san_sig_input, &sha256_hex(&san_sig_input), &san_bytes).unwrap();
    let san_reopened = RawDocument::open(bindings, san_out.to_str().unwrap(), None).unwrap();
    assert_eq!(
        bindings.FPDF_GetSignatureCount(san_reopened.handle),
        san_sigs
    );
    drop(san_reopened);

    // Inconsistent-xref signed PDF MUST still be refused (never silently rewritten).
    let startxref_pos = find_last(&input, b"startxref").unwrap();
    let offset_str: String = String::from_utf8_lossy(&input[startxref_pos + 9..])
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let offset: usize = offset_str.parse().unwrap();
    let mut broken = input[..startxref_pos].to_vec();
    broken.extend_from_slice(format!("startxref\n{}\n%%EOF\n", offset + 5).as_bytes());
    assert!(find_xref_inconsistency(&broken).is_some());
    let broken_src = dir.path().join("broken-signed.pdf");
    let broken_out = dir.path().join("broken-signed-out.pdf");
    fs::write(&broken_src, &broken).unwrap();
    let broken_doc = RawDocument::open(bindings, broken_src.to_str().unwrap(), None).unwrap();
    let p = bindings.FPDF_LoadPage(broken_doc.handle, 0);
    bindings.FPDFPage_SetRotation(p, 1);
    bindings.FPDF_ClosePage(p);
    let err = save_mutation_for_pages(&broken_doc, &broken_src, &broken_out, &[0]).unwrap_err();
    assert!(
        err.contains("imzaları korumak"),
        "expected signed-PDF refusal, got: {err}"
    );
}

/// Builds a 3-page PDF with `/Rotate` 90, 180, 270, an offset `/CropBox`, and an embedded RGB
/// image on every page so K5-B genuinely compacts the incremental tail.
fn build_rotated_cropped_image_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let helv_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });

    let mut kids = Vec::new();
    for (idx, rotation) in [90i64, 180, 270].into_iter().enumerate() {
        use miniz_oxide::deflate::compress_to_vec_zlib;
        let mut raw = Vec::with_capacity(160 * 160 * 3);
        let mut state = ((idx as u64 + 1) * 0x517C_C1B7_2722_0A95) | 1;
        for _ in 0..(160 * 160 * 3) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            raw.push((state >> 56) as u8);
        }
        let pixels = compress_to_vec_zlib(&raw, 1);
        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 160,
                "Height" => 160,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "FlateDecode",
            },
            pixels,
        ));
        let content = format!(
            "q 200 0 0 200 100 150 cm /Im0 Do Q BT /Helv 16 Tf 90 600 Td (Rotated {rotation} cropped) Tj ET"
        );
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "CropBox" => vec![36.into(), 48.into(), 540.into(), 720.into()],
            "Rotate" => rotation,
            "Resources" => dictionary! {
                "Font" => dictionary! { "Helv" => helv_id },
                "XObject" => dictionary! { "Im0" => img_id },
            },
            "Contents" => content_id,
        });
        kids.push(Object::Reference(page_id));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => 3,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn rotated_and_cropped_pages_preserve_pixel_exact_render_parity() {
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let dir = tempfile::tempdir().unwrap();
    let pdfium = get_pdfium().unwrap();
    let bindings = pdfium.bindings();

    let input = build_rotated_cropped_image_pdf();
    let input_digest = sha256_hex(&input);

    // 1. Direct PDFium Highlight + Text + Rotate vs raw PDFium incremental output on all 3 pages.
    let source = dir.path().join("rotcrop-src.pdf");
    let raw_path = dir.path().join("rotcrop-raw.pdf");
    let comp_path = dir.path().join("rotcrop-comp.pdf");
    fs::write(&source, &input).unwrap();

    let doc = RawDocument::open(bindings, source.to_str().unwrap(), None).unwrap();
    for page_idx in 0..3 {
        let page = bindings.FPDF_LoadPage(doc.handle, page_idx);
        let hl = bindings.FPDFPage_CreateAnnot(page, 9 /* FPDF_ANNOT_HIGHLIGHT */);
        let rect = FS_RECTF {
            left: 80.0,
            top: 630.0,
            right: 260.0,
            bottom: 590.0,
        };
        bindings.FPDFAnnot_SetRect(hl, &rect);
        bindings.FPDFAnnot_SetColor(hl, 0 /* FPDFANNOT_COLORTYPE_Color */, 255, 220, 0, 200);
        let qp = FS_QUADPOINTSF {
            x1: 80.0,
            y1: 630.0,
            x2: 260.0,
            y2: 630.0,
            x3: 80.0,
            y3: 590.0,
            x4: 260.0,
            y4: 590.0,
        };
        bindings.FPDFAnnot_AppendAttachmentPoints(hl, &qp);
        bindings.FPDFPage_CloseAnnot(hl);

        let note = bindings.FPDFPage_CreateAnnot(page, 1 /* FPDF_ANNOT_TEXT */);
        let note_rect = FS_RECTF {
            left: 100.0,
            top: 500.0,
            right: 124.0,
            bottom: 476.0,
        };
        bindings.FPDFAnnot_SetRect(note, &note_rect);
        bindings.FPDFPage_CloseAnnot(note);

        // Trigger AP generation via render just like production annotations.rs.
        let bmp = bindings.FPDFBitmap_Create(200, 200, 0);
        bindings.FPDFBitmap_FillRect(bmp, 0, 0, 200, 200, 0xFFFF_FFFF);
        bindings.FPDF_RenderPageBitmap(bmp, page, 0, 0, 200, 200, 0, 1);
        bindings.FPDFBitmap_Destroy(bmp);

        // Also rotate page 2 by +90°.
        if page_idx == 2 {
            let cur = bindings.FPDFPage_GetRotation(page);
            bindings.FPDFPage_SetRotation(page, (cur + 1) % 4);
        }
        bindings.FPDF_ClosePage(page);
    }

    let raw_bytes = save_raw_pdfium_incremental(bindings, doc.handle);
    fs::write(&raw_path, &raw_bytes).unwrap();
    let mode = save_mutation_for_pages(&doc, &source, &comp_path, &[0, 1, 2]).unwrap();
    drop(doc);
    assert_eq!(mode, WriteMode::Appended);

    let comp_bytes = fs::read(&comp_path).unwrap();
    validate_append_only(&input, &input_digest, &comp_bytes).unwrap();
    assert_eq!(find_xref_inconsistency(&comp_bytes), None);
    assert!(
        comp_bytes.len() - input.len() < 20_000 && comp_bytes.len() < raw_bytes.len(),
        "compacted tail {} should be much smaller than raw tail {}",
        comp_bytes.len() - input.len(),
        raw_bytes.len() - input.len()
    );

    let raw_doc = RawDocument::open(bindings, raw_path.to_str().unwrap(), None).unwrap();
    let comp_doc = RawDocument::open(bindings, comp_path.to_str().unwrap(), None).unwrap();
    for page_idx in 0..3 {
        assert_eq!(
            render_page_sha256(bindings, &raw_doc, page_idx),
            render_page_sha256(bindings, &comp_doc, page_idx),
            "pixel-exact render parity mismatch on rotated/cropped page {page_idx}"
        );
    }
    drop((raw_doc, comp_doc));

    // 2. Watermark via real worker on rotated/cropped pages must also compact cleanly and stay valid.
    drop(pdfium);
    let watermarked = run_mutation_worker(
        dir.path(),
        401,
        &input,
        MutationRecipe::PageMarks {
            op: PageMarkOp::Watermark {
                spec: WatermarkSpec {
                    text: "CONFIDENTIAL".to_string(),
                    font_size: 24.0,
                    color: "#CC0000".to_string(),
                    opacity: 0.35,
                    rotation: 45.0,
                    offset: [0.0, 0.0],
                    behind: true,
                },
                replace: false,
            },
            pages: vec![0, 1, 2],
        },
    );
    assert_append_only_chain(
        &input,
        &input_digest,
        &watermarked,
        "rotated_cropped/watermark_behind",
    );
    assert!(
        watermarked.len() - input.len() < 30_000,
        "watermark on rotated/cropped image PDF should stay compacted: {} bytes",
        watermarked.len() - input.len()
    );
}

fn build_owner_only_encrypted_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"BT /F1 12 Tf 20 100 Td (owner-encrypted) Tj ET".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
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
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set(
        "ID",
        Object::Array(vec![
            Object::string_literal("k5b-owner-id"),
            Object::string_literal("k5b-owner-id"),
        ]),
    );
    let state = EncryptionState::try_from(EncryptionVersion::V2 {
        document: &doc,
        owner_password: "owner-secret",
        user_password: "",
        key_length: 128,
        permissions: Permissions::all(),
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn encrypted_pdfs_bypass_k5b_and_remain_encrypted() {
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let dir = tempfile::tempdir().unwrap();
    let pdfium = get_pdfium().unwrap();
    let bindings = pdfium.bindings();

    let cases: Vec<(&str, Vec<u8>, Option<&str>, bool)> = vec![
        (
            "user-password",
            fs::read(fixture("pdf/encrypted.pdf")).unwrap(),
            Some("fixture-password"),
            true,
        ),
        ("owner-only", build_owner_only_encrypted_pdf(), None, false),
    ];

    for (label, input, password, reject_without_password) in cases {
        let src = dir.path().join(format!("{label}-src.pdf"));
        let out = dir.path().join(format!("{label}-out.pdf"));
        fs::write(&src, &input).unwrap();
        let doc = RawDocument::open(bindings, src.to_str().unwrap(), password).unwrap();
        let page = bindings.FPDF_LoadPage(doc.handle, 0);
        bindings.FPDFPage_SetRotation(page, 1);
        bindings.FPDF_ClosePage(page);

        let mode = save_mutation_for_pages(&doc, &src, &out, &[0]).unwrap();
        drop(doc);
        assert_eq!(mode, WriteMode::AppendedUnminimized, "{label}");

        let output = fs::read(&out).unwrap();
        validate_append_only(&input, &sha256_hex(&input), &output).unwrap();
        assert_eq!(find_xref_inconsistency(&output), None, "{label}");

        if reject_without_password {
            assert!(
                RawDocument::open(bindings, out.to_str().unwrap(), None).is_none(),
                "{label}: user-password PDF must not open without password"
            );
        }
        let reopened = RawDocument::open(bindings, out.to_str().unwrap(), password)
            .unwrap_or_else(|| panic!("{label}: failed to reopen with password"));
        assert_ne!(
            bindings.FPDF_GetSecurityHandlerRevision(reopened.handle),
            -1,
            "{label}: output must stay encrypted"
        );
        let p0 = bindings.FPDF_LoadPage(reopened.handle, 0);
        assert_eq!(bindings.FPDFPage_GetRotation(p0), 1, "{label}");
        bindings.FPDF_ClosePage(p0);
    }
}

#[tokio::test]
async fn session_undo_redo_round_trip_restores_exact_sha256_and_clean_dirty_state() {
    let dir = tempfile::tempdir().unwrap();
    let original_path = dir.path().join("session-k5b.pdf");
    let original_bytes = build_image_heavy_form_pdf(false);
    let original_digest = sha256_hex(&original_bytes);
    fs::write(&original_path, &original_bytes).unwrap();

    let broker = PdfiumWorkerBroker::with_launcher(Ok(WorkerLauncher::for_test(
        PathBuf::from(env!("CARGO_BIN_EXE_preview-alternative")),
        vec![OsString::from("--run-worker")],
    )));
    let password_cache = Arc::new(Mutex::new(HashMap::new()));
    let store = document_session::DocumentSessionStore::initialize_with_password_cache_and_broker(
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

    // Always shut down the PDFium worker before dropping the #[tokio::test] runtime:
    // on Windows tokio reads the worker's anonymous pipes on blocking-pool threads and
    // would otherwise wait forever when dropping the runtime.
    use futures_util::FutureExt as _;
    let outcome = std::panic::AssertUnwindSafe(async {
        let opened = document_session::open_document_session(
            original_path.to_string_lossy().to_string(),
            app.state(),
        )
        .await
        .unwrap();
        let session_id = opened.session_id;
        let activation = document_session::prepare_candidate_activation(
            session_id.clone(),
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
        let snap0 = committed.snapshot;
        assert!(!snap0.dirty);

        // 1. K5-B compacted mutation via session store.
        let snap_mut = document_session::rotate_session_page(
            session_id.clone(),
            snap0.content_generation,
            0,
            90,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(snap_mut.dirty);
        assert!(snap_mut.undo_operation.is_some());
        assert!(snap_mut.redo_operation.is_none());

        // 2. Undo returns to clean state (`dirty == false`).
        let snap_undo = document_session::undo_session_mutation(
            session_id.clone(),
            snap_mut.content_generation,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(!snap_undo.dirty, "undo to original state must clear dirty");
        assert!(snap_undo.undo_operation.is_none());
        assert!(snap_undo.redo_operation.is_some());

        // 3. Redo re-applies the K5-B compacted revision (`dirty == true`).
        let snap_redo = document_session::redo_session_mutation(
            session_id.clone(),
            snap_undo.content_generation,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(snap_redo.dirty);
        assert!(snap_redo.undo_operation.is_some());
        assert!(snap_redo.redo_operation.is_none());

        // Save As after redo to verify K5-B compaction (small tail on >1 MB image PDF).
        let redone_copy = dir.path().join("redone-copy.pdf");
        let snap_saved = document_session::save_document_session_as(
            session_id.clone(),
            snap_redo.state_revision,
            redone_copy.to_string_lossy().to_string(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(!snap_saved.dirty);
        let redone_bytes = fs::read(&redone_copy).unwrap();
        assert!(redone_bytes.starts_with(&original_bytes));
        assert!(
            redone_bytes.len() - original_bytes.len() < 10_000,
            "session K5-B rotate tail should be < 10 KB, got {} bytes",
            redone_bytes.len() - original_bytes.len()
        );

        // Undo again and Save As to verify exact original SHA-256 byte-for-byte restoration.
        let snap_undo2 = document_session::undo_session_mutation(
            session_id.clone(),
            snap_saved.content_generation,
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        let undone_copy = dir.path().join("undone-copy.pdf");
        let _ = document_session::save_document_session_as(
            session_id,
            snap_undo2.state_revision,
            undone_copy.to_string_lossy().to_string(),
            app.state(),
        )
        .await
        .unwrap();
        let undone_bytes = fs::read(&undone_copy).unwrap();
        assert_eq!(
            sha256_hex(&undone_bytes),
            original_digest,
            "undo after K5-B mutation must restore exact original SHA-256"
        );
    })
    .catch_unwind()
    .await;

    let store = app.state::<document_session::DocumentSessionStore>();
    let active_tasks = app.state::<ActiveRenderTasks>();
    let render_service = app.state::<RenderService>();
    let shutdown = store.shutdown_all_resources(&active_tasks, &render_service);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(60), shutdown)
            .await
            .is_ok(),
        "PDFium worker shutdown timed out"
    );

    if let Err(payload) = outcome {
        std::panic::resume_unwind(payload);
    }
}
