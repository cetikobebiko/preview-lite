import { existsSync, readFileSync, readdirSync } from "node:fs";
import { extname, join, relative, resolve, sep } from "node:path";
import { describe, expect, it } from "vitest";
import {
  CONTRACTS,
  PROTECTED_CONTRACT_IDS,
} from "./contracts.js";
import {
  REDACTION_ERROR_CODES,
  REDACTION_LIMITS,
  REDACTION_SCHEMA_VERSION,
  U32_MIN,
  U32_MAX,
  I32_MIN,
  I32_MAX,
} from "../../features/redaction/redactionSchemas.js";

const sourceRoot = resolve(process.cwd(), "src");
const clientPath = resolve(sourceRoot, "services/backend/client.js");
const rustLibPath = resolve(process.cwd(), "src-tauri/src/lib.rs");
const rustSourceRoot = resolve(process.cwd(), "src-tauri/src");
const documentSessionPath = resolve(rustSourceRoot, "document_session.rs");

// Windows checkout'ları CRLF ve `\` ayırıcı üretir; sözleşmeler LF metin ve
// POSIX yollarla yazıldığı için kaynak her platformda aynı biçime getirilir.
function readSource(path) {
  return readFileSync(path, "utf8").replace(/\r\n/g, "\n");
}

function relativePosix(from, to) {
  return relative(from, to).split(sep).join("/");
}

function sourceFiles(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return sourceFiles(path);
    return [path];
  }).filter((path) => [".js", ".ts", ".svelte"].includes(extname(path)));
}

function rustSourceFiles(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return rustSourceFiles(path);
    return extname(path) === ".rs" ? [path] : [];
  });
}

function sourceRustFiles(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return sourceRustFiles(path);
    return extname(path) === ".rs" ? [path] : [];
  });
}

function rustFunctionBody(source, functionName) {
  const signature = new RegExp(
    `\\b(?:pub(?:\\(crate\\))?\\s+)?(?:async\\s+)?fn\\s+${functionName}\\b`,
    "g",
  );
  for (const match of source.matchAll(signature)) {
    let paren = 0;
    let bracket = 0;
    let opening = -1;
    for (let i = match.index + match[0].length; i < source.length; i += 1) {
      const ch = source[i];
      if (ch === "(") paren += 1;
      else if (ch === ")") paren -= 1;
      else if (ch === "[") bracket += 1;
      else if (ch === "]") bracket -= 1;
      else if (paren === 0 && bracket === 0) {
        if (ch === ";") break; // Trait method declaration without a body.
        if (ch === "{") {
          opening = i;
          break;
        }
      }
    }
    if (opening < 0) continue;
    let depth = 0;
    for (let index = opening; index < source.length; index += 1) {
      if (source[index] === "{") depth += 1;
      if (source[index] === "}") {
        depth -= 1;
        if (depth === 0) return source.slice(opening, index + 1);
      }
    }
    throw new Error(`Rust function body is unbalanced: ${functionName}`);
  }
  throw new Error(`Rust function not found: ${functionName}`);
}

describe("backend service boundaries", () => {
  it("allows the Tauri invoke import only in client.js", () => {
    const coreImport =
      /import\s+(?:(?!\bfrom\b)[\s\S])*?\bfrom\s*["']@tauri-apps\/api\/core["']|import\s*["']@tauri-apps\/api\/core["']/;
    const offenders = sourceFiles(sourceRoot)
      .filter((path) => path !== clientPath)
      .filter((path) => coreImport.test(readSource(path)))
      .map((path) => relativePosix(sourceRoot, path));

    expect(offenders).toEqual([]);
  });

  it("keeps PROTECTED_CONTRACT_IDS aligned with active CONTRACTS (no stale IDs)", () => {
    for (const id of PROTECTED_CONTRACT_IDS) {
      expect(CONTRACTS, `stale protected contract id: ${id}`).toHaveProperty(id);
    }

    for (const staleId of [
      "insertBlankPage",
      "getFormFields",
      "updateFormField",
      "getPageAnnotations",
      "addAnnotation",
      "deleteAnnotation",
      "savePdfWithAnnotations",
    ]) {
      expect(PROTECTED_CONTRACT_IDS).not.toContain(staleId);
    }

    for (const requiredId of [
      "getBatchStatus",
      "insertSessionBlankPage",
      "getSessionPageFormFields",
      "getSessionPageTabOrder",
      "authorSessionFormFields",
      "detectSessionFormFields",
      "fillSessionFormFields",
      "resetSessionFormFields",
      "flattenSessionFormFields",
      "getSessionPageAnnotations",
      "addSessionAnnotation",
      "addSessionAnnotationReply",
      "deleteSessionAnnotation",
      "performOcrOnPage",
      "performOcrOnImage",
    ]) {
      expect(PROTECTED_CONTRACT_IDS).toContain(requiredId);
    }
  });

  it("passes an explicit busy-guarded dismissible prop to AppDialog on long-running modals", () => {
    const busyModals = [
      "components/PageMarksModal.svelte",
      "components/OutlineEditorModal.svelte",
      "components/PageLabelsModal.svelte",
      "components/MetadataModal.svelte",
      "components/OptimizeModal.svelte",
      "components/XfdfModal.svelte",
      "components/SanitizationPanel.svelte",
      "components/SignatureSettingsModal.svelte",
    ];
    for (const relPath of busyModals) {
      const source = readSource(resolve(sourceRoot, relPath));
      expect(source, `${relPath} must bind dismissible on AppDialog`).toMatch(
        /<AppDialog[\s\S]*?dismissible=\{![a-zA-Z0-9_]+\}/,
      );
    }
  });

  it("does not expose protected raw wrappers from the public barrel", () => {
    const barrel = readSource(
      resolve(sourceRoot, "services/backend/index.js"),
    );

    for (const name of PROTECTED_CONTRACT_IDS) {
      expect(barrel).not.toMatch(new RegExp(`\\b${name}\\b`));
    }
  });

  it("prevents components from importing protected raw wrappers", () => {
    const protectedNames = PROTECTED_CONTRACT_IDS.join("|");
    const protectedImport = new RegExp(
      `import\\s*\\{[^}]*\\b(?:${protectedNames})\\b[^}]*\\}\\s*from\\s*["'][^"']*services/backend/`,
      "s",
    );
    const offenders = sourceFiles(resolve(sourceRoot, "components"))
      .filter((path) => path.endsWith(".svelte"))
      .filter((path) => protectedImport.test(readSource(path)))
      .map((path) => relativePosix(sourceRoot, path));

    expect(offenders).toEqual([]);
  });

  it("ensures old render commands are absent from executable public handlers and session render commands are used", () => {
    const handlerRegistry = readSource(rustLibPath);

    // Old render commands must NOT be registered in Tauri generate_handler!
    expect(handlerRegistry).not.toMatch(/^\s*render_page\s*,/m);
    expect(handlerRegistry).not.toMatch(/^\s*render_thumbnail\s*,/m);
    expect(handlerRegistry).not.toMatch(/^\s*set_active_render_document\s*,/m);
    expect(handlerRegistry).not.toMatch(/^\s*cancel_render_request\s*,/m);

    // Session render commands must be present in handler registry
    expect(handlerRegistry).toMatch(/document_session::render_session_page/);
    expect(handlerRegistry).toMatch(/document_session::render_session_thumbnail/);
    expect(handlerRegistry).toMatch(/document_session::set_active_session_render_document/);
    expect(handlerRegistry).toMatch(/document_session::cancel_session_render_request/);
  });

  it("keeps every interactive session PDF read command on the worker broker boundary", () => {
    const source = readSource(documentSessionPath);
    const functions = [
      "open_document_session",
      "authenticate_document_session",
      "probe_candidate_render",
      "get_session_page_count",
      "get_session_page_sizes",
      "get_session_pdf_outline",
      "get_session_pdf_metadata",
      "get_session_structure_tree",
      "audit_session_accessibility",
      "get_session_page_annotations",
      "get_session_form_info",
      "get_session_page_form_fields",
      "get_session_page_tab_order",
      "render_session_page",
      "render_session_thumbnail",
      "get_session_page_text_layout",
      "search_session_pdf_text",
    ];
    const forbidden = [
      "with_pdfium(",
      "get_pdfium(",
      "load_pdf_from_file(",
      "render_page_rgba(",
      "search_pdf_text(",
      "get_page_text_layout(",
    ];

    for (const functionName of functions) {
      const body = rustFunctionBody(source, functionName);
      for (const call of forbidden) {
        expect(body, `${functionName} must not call ${call}`).not.toContain(call);
      }
      expect(body, `${functionName} must use the worker/session boundary`).toMatch(
        /worker_broker|acquire_worker_read|render_viewer_request_with_renderer/,
      );
    }
  });

  it("does not retain raw-path interactive PDF read handlers or helpers", () => {
    const handlerRegistry = readSource(rustLibPath);
    const rustSource = rustSourceFiles(rustSourceRoot)
      .map((path) => readSource(path))
      .join("\n");
    const legacyFunctions = [
      "check_pdf_encrypted",
      "authenticate_pdf_password",
      "get_page_count",
      "get_pdf_outline",
      "get_page_text_layout",
      "search_pdf_text",
      "get_page_annotations",
      "get_structure_tree",
      "validate_pdf_ua",
    ];

    for (const functionName of legacyFunctions) {
      expect(handlerRegistry).not.toMatch(
        new RegExp(`^\\s*(?:[a-z_]+::)*${functionName}\\s*,`, "m"),
      );
      expect(rustSource).not.toMatch(
        new RegExp(`\\b(?:pub\\s+)?(?:async\\s+)?fn\\s+${functionName}\\b`),
      );
    }
  });

  it("rejects unauthorized filePath arguments for session PDF operations in frontend contracts", () => {
    const sessionContractKeys = [
      "undoSessionMutation",
      "redoSessionMutation",
      "rotateSessionPage",
      "deleteSessionPages",
      "reorderSessionPages",
      "insertSessionBlankPage",
      "addSessionAnnotation",
      "addSessionAnnotationReply",
      "deleteSessionAnnotation",
      "fillSessionFormFields",
      "resetSessionFormFields",
      "flattenSessionFormFields",
    ];

    for (const key of sessionContractKeys) {
      const contract = CONTRACTS[key];
      expect(contract).toBeDefined();
      if (contract && contract.payload && contract.payload.required) {
        const requiredKeys = Object.keys(contract.payload.required);
        expect(requiredKeys).toContain("sessionId");
        expect(requiredKeys).not.toContain("filePath");
        expect(requiredKeys).not.toContain("displayPath");
      }
    }
  });

  it("keeps legacy active-PDF path contracts out of the public frontend surface", () => {
    const forbidden = [
      "renderPage",
      "renderThumbnail",
      "setActiveRenderDocument",
      "cancelRenderRequest",
      "getPageCount",
      "getPdfOutline",
      "searchPdfText",
      "getPageTextLayout",
      "getPdfMetadata",
      "setPdfMetadata",
      "getStructureTree",
      "updateAltText",
      "validatePdfUa",
      "rotatePage",
      "deletePages",
      "insertBlankPage",
      "reorderPages",
      "getPageAnnotations",
      "addAnnotation",
      "deleteAnnotation",
      "savePdfWithAnnotations",
      "analyzeColorSpaces",
      "calculateInkCoverage",
      "renderSeparationChannels",
      "exportPdfX",
    ];
    for (const key of forbidden) {
      expect(CONTRACTS).not.toHaveProperty(key);
    }
  });

  it("removes unregistered legacy frontend command surfaces", () => {
    for (const key of [
      "checkPdfEncrypted",
      "authenticatePdfPassword",
      "createSessionJobSnapshot",
      "askLocalAi",
      // `manipulation::merge_pdfs` is not registered; merges run through merge_session_pdfs.
      "mergePdfs",
    ]) {
      expect(CONTRACTS).not.toHaveProperty(key);
    }

    const frontendSource = sourceFiles(sourceRoot)
      .filter((path) => !path.endsWith(".test.js"))
      .map((path) => readSource(path))
      .join("\n");
    for (const command of [
      "check_pdf_encrypted",
      "authenticate_pdf_password",
      "create_session_job_snapshot",
      "ask_local_ai",
      "merge_pdfs",
    ]) {
      expect(frontendSource).not.toContain(command);
    }
  });

  it("uses session identity for PDF OCR, signature verification and PDF share while isolating external share and standalone image OCR", () => {
    for (const key of [
      "detectScannedPages",
      "runOcrOnPage",
      "performOcrOnPage",
      "shareFileMacos",
      "scanWithContinuityCamera",
    ]) {
      const required = Object.keys(CONTRACTS[key].payload.required);
      expect(required).toContain("sessionId");
      expect(required).toContain("expectedContentGeneration");
      expect(required).not.toContain("path");
      expect(required).not.toContain("filePath");
    }
    expect(Object.keys(CONTRACTS.shareExternalFileMacos.payload.required))
      .toEqual(["path"]);
    expect(Object.keys(CONTRACTS.performOcrOnImage.payload.required))
      .toEqual(["path"]);
    expect(Object.keys(CONTRACTS.performOcrOnImage.payload.optional).sort())
      .toEqual(["flipH", "flipV", "rotation"]);
    expect(CONTRACTS.extractSessionPagesText.command).toBe("extract_session_pages_text");
    expect(Object.keys(CONTRACTS.extractSessionPagesText.payload.required)).toEqual([
      "jobId",
      "sessionId",
      "expectedContentGeneration",
      "pages",
    ]);
  });

  it("does not expose working-copy paths or path-based render identity in frontend source", () => {
    const contractSource = readSource(
      resolve(sourceRoot, "services/backend/contracts.js"),
    );
    const renderSessionSource = readSource(
      resolve(sourceRoot, "services/renderSession.js"),
    );
    const annotationLayerSource = readSource(
      resolve(sourceRoot, "components/AnnotationLayer.svelte"),
    );

    expect(contractSource).not.toMatch(/\bworkingPath\b|\bworking_path\b/);
    expect(renderSessionSource).not.toMatch(/\bpath\b|\bdocumentId\b|\bgeneration\b/);
    expect(annotationLayerSource).not.toMatch(/\bfilePath\b/);
  });

  it("keeps prepress and search active identity pathless", () => {
    const prepressSource = readSource(
      resolve(sourceRoot, "components/PrepressPanel.svelte"),
    );
    const searchSource = readSource(
      resolve(sourceRoot, "utils/searchCoordinator.js"),
    );
    const prepressStateSource = readSource(
      resolve(sourceRoot, "stores/prepressState.svelte.js"),
    );
    expect(prepressSource).not.toMatch(/\bfilePath\b/);
    expect(searchSource).not.toMatch(/\bfilePath\b|\bdocumentGenerationId\b/);
    expect(prepressStateSource).toMatch(/createPrepressContextKey/);
    expect(prepressStateSource).toMatch(/isCurrentPrepressEvent/);
    expect(prepressStateSource).not.toMatch(/\bactivePdfDisplayPath\b|\bfilePath\b/);
  });

  it("registers existing session-native OCR names and separate external-file share and image OCR", () => {
    const handlerRegistry = readSource(rustLibPath);
    const handlerBlock = handlerRegistry.match(/generate_handler!\[([\s\S]*?)\]/)?.[1] ?? "";
    expect(handlerBlock).toMatch(/ocr::detect_scanned_pages\b/);
    expect(handlerBlock).not.toMatch(/ocr::detect_scanned_page\b/);
    expect(handlerBlock).toMatch(/ocr::run_ocr_on_page\b/);
    expect(handlerBlock).toMatch(/\bperform_ocr_on_page\b/);
    expect(handlerBlock).toMatch(/\bperform_ocr_on_image\b/);
    expect(handlerBlock).toMatch(/\bshare_file_macos\b/);
    expect(handlerBlock).toMatch(/\bshare_external_file_macos\b/);
    expect(handlerRegistry).not.toMatch(/\bperform_session_ocr_on_page\b/);
    expect(handlerRegistry).not.toMatch(/\bshare_session_macos\b/);
    expect(handlerRegistry).toMatch(
      /#\[cfg\(target_os = "macos"\)\]\s*#\[tauri::command\]\s*async fn perform_ocr_on_image\(/,
    );
    expect(handlerRegistry).toMatch(
      /#\[cfg\(not\(target_os = "macos"\)\)\]\s*#\[tauri::command\]\s*async fn perform_ocr_on_image\(/,
    );
  });

  it("replaces the path-based Continuity Camera stub with a session job command", () => {
    const handlerRegistry = readSource(rustLibPath);
    expect(handlerRegistry).toMatch(/\bscan_with_continuity_camera_into_session\b/);
    expect(handlerRegistry).toMatch(/async fn scan_with_continuity_camera_into_session\(/);
    // The old command took the user's PDF path; neither it nor its payload may come back.
    expect(handlerRegistry).not.toMatch(/\btrigger_continuity_camera_scan\b/);
    const frontendSource = sourceFiles(sourceRoot)
      .filter((path) => !path.endsWith(".test.js"))
      .map((path) => readSource(path))
      .join("\n");
    expect(frontendSource).not.toMatch(/\btrigger_continuity_camera_scan\b|\bsourcePdfPath\b/);
    const required = Object.keys(CONTRACTS.scanWithContinuityCamera.payload.required);
    expect(required).toEqual(["jobId", "sessionId", "expectedContentGeneration", "atIndex", "pageFit"]);
    expect(PROTECTED_CONTRACT_IDS).toContain("scanWithContinuityCamera");
  });

  it("keeps synchronous Tauri commands to an audited, non-blocking allowlist", () => {
    // Senkron Tauri komutları ana (UI) thread'de çalışır. Yeni komutlar async olmalı;
    // senkron kalanlar yalnız hızlı, bloklamayan işler yapar ve burada gerekçelendirilir.
    const syncCommandAllowlist = {
      // Yalnız bellek içi mutex/LRU işlemleri; generate_handler! içinde kayıtlı değiller.
      set_active_render_document: "pdf_engine/mod.rs",
      cancel_render_request: "pdf_engine/mod.rs",
      clear_search_cache: "pdf_engine/mod.rs",
    };
    const blockingCall =
      /std::thread::sleep|std::fs::|std::process::Command|\.try_wait\(|\.wait\(|\.join\(\)|run_child_with_timeout|run_with_timeout|reqwest::blocking|block_on\(/;
    const commandDefinition =
      /#\[tauri::command\]\s*(?:#\[[^\]]*\]\s*|\/\/[^\n]*\n\s*)*(?:pub(?:\([^)]*\))?\s+)?(async\s+)?fn\s+(\w+)/g;

    let attributeCount = 0;
    const commands = rustSourceFiles(rustSourceRoot).flatMap((path) => {
      const source = readSource(path);
      attributeCount += (source.match(/#\[tauri::command\]/g) ?? []).length;
      return [...source.matchAll(commandDefinition)].map((match) => {
        const opening = source.indexOf("{", match.index + match[0].length);
        let depth = 0;
        let end = opening;
        for (; end < source.length; end += 1) {
          if (source[end] === "{") depth += 1;
          if (source[end] === "}" && --depth === 0) break;
        }
        return {
          file: relativePosix(rustSourceRoot, path),
          name: match[2],
          isAsync: Boolean(match[1]),
          body: source.slice(opening, end + 1),
        };
      });
    });

    // Ayrıştırıcı her komut özniteliğini bir fonksiyona bağlayabilmeli.
    expect(commands.length).toBe(attributeCount);
    expect(commands.length).toBeGreaterThan(0);

    const syncCommands = commands.filter((command) => !command.isAsync);
    const unexpectedSyncCommands = syncCommands
      .filter((command) => syncCommandAllowlist[command.name] !== command.file)
      .map((command) => `${command.file}:${command.name}`);
    expect(unexpectedSyncCommands).toEqual([]);

    const blockingSyncCommands = syncCommands
      .filter((command) => blockingCall.test(command.body))
      .map((command) => `${command.file}:${command.name}`);
    expect(blockingSyncCommands).toEqual([]);

    const externalShare = commands.filter(
      (command) => command.name === "share_external_file_macos",
    );
    expect(externalShare).toHaveLength(2);
    expect(externalShare.every((command) => command.isAsync)).toBe(true);
    expect(externalShare.some((command) => /spawn_blocking/.test(command.body))).toBe(true);

    const imageVisionOcr = commands.filter(
      (command) => command.name === "perform_ocr_on_image",
    );
    expect(imageVisionOcr).toHaveLength(2);
    expect(imageVisionOcr.every((command) => command.isAsync)).toBe(true);
    expect(imageVisionOcr.some((command) => /spawn_blocking/.test(command.body))).toBe(true);
    expect(
      imageVisionOcr.some((command) =>
        /FEATURE_UNAVAILABLE|non_macos_vision_ocr_unavailable_error/.test(command.body),
      ),
    ).toBe(true);
  });

  it("routes document structure writes through isolated session mutations and removes accessibility write bypasses", () => {
    const handlerRegistry = readSource(rustLibPath);
    const sessionSource = readSource(
      resolve(rustSourceRoot, "document_session.rs"),
    );
    expect(handlerRegistry).toMatch(/document_session::update_session_metadata/);
    expect(handlerRegistry).not.toMatch(/document_session::update_session_alt_text/);
    expect(handlerRegistry).not.toMatch(/^\s*set_pdf_metadata\s*,/m);
    expect(handlerRegistry).not.toMatch(/^\s*update_alt_text\s*,/m);
    expect(sessionSource).not.toMatch(/fn update_session_alt_text/);
    for (const [handler, recipe] of [
      ["update_session_metadata", "SetMetadata"],
      ["set_session_page_labels", "SetPageLabels"],
      ["set_session_outline", "SetOutline"],
      ["auto_tag_session", "AutoTag"],
      ["set_session_reading_order", "SetReadingOrder"],
      ["set_session_page_boxes", "SetPageBoxes"],
    ]) {
      expect(handlerRegistry).toMatch(new RegExp(`document_session::${handler}`));
      const start = sessionSource.indexOf(`fn ${handler}`);
      const body = sessionSource.slice(start, start + 900);
      expect(start).toBeGreaterThanOrEqual(0);
      expect(body).toMatch(/\.mutate_isolated\(/);
      expect(body).toMatch(new RegExp(`MutationRecipe::${recipe}`));
      expect(body).not.toMatch(/dirty\s*=|bump_revision/);
    }
    expect(sessionSource).not.toMatch(/fn reject_unsupported_session_write/);
  });

  it("does not re-export legacy active-PDF path facades from pdfState or the backend barrel", () => {
    const pdfStateSource = readSource(
      resolve(sourceRoot, "pdfState.js"),
    );
    const barrelSource = readSource(
      resolve(sourceRoot, "services/backend/index.js"),
    );
    const forbiddenNames = [
      "getPdfMetadata",
      "setPdfMetadata",
      "savePdfWithAnnotations",
      "reorderPdfPages",
      "printPdf",
      "exportPagesAsPdfX",
      "getFormFields",
      "updateFormField",
    ];

    for (const name of forbiddenNames) {
      expect(pdfStateSource).not.toMatch(
        new RegExp(`export\\s+(?:async\\s+)?function\\s+${name}\\b|export\\s+const\\s+${name}\\b`),
      );
      expect(barrelSource).not.toMatch(new RegExp(`\\b${name}\\b`));
    }
  });

  it("ensures legacy mock signature UI components remain absent from the component tree", () => {
    for (const file of [
      "components/SignaturePanel.svelte",
      "components/SignatureWizardModal.svelte",
    ]) {
      expect(existsSync(resolve(sourceRoot, file))).toBe(false);
    }
  });

  it("isolates every active snapshot PDF job from the Tauri process", () => {
    const rustLib = readSource(rustLibPath);
    const mainSource = readSource(resolve(rustSourceRoot, "main.rs"));
    const jobWorkerSource = readSource(
      resolve(rustSourceRoot, "job_worker.rs"),
    );
    const sources = {
      documentSession: readSource(documentSessionPath),
      ocr: readSource(resolve(rustSourceRoot, "ocr.rs")),
      ai: readSource(resolve(rustSourceRoot, "ai.rs")),
      redaction: readSource(resolve(rustSourceRoot, "redaction.rs")),
    };
    const forbidden = [
      "with_pdfium(",
      "get_pdfium(",
      "load_pdf_from_file(",
      "open_pdfium_doc(",
      "render_page_rgba(",
      "Document::load(",
    ];
    const isolated = [
      [sources.documentSession, "recover_document_session"],
      [sources.documentSession, "export_session_page_to_image"],
      [sources.documentSession, "export_session_pages_as_images"],
      [sources.documentSession, "export_session_text_content"],
      [sources.documentSession, "extract_session_pages_text"],
      [sources.documentSession, "export_session_text_to_file"],
      [sources.documentSession, "export_session_document"],
      [sources.documentSession, "print_session_pdf"],
      [sources.documentSession, "inspect_session_print_resources"],
      [sources.documentSession, "generate_session_rgb_derived_coverage_preview"],
      [sources.documentSession, "generate_session_rgb_derived_process_preview"],
      [sources.documentSession, "split_session_pdf"],
      [sources.documentSession, "merge_session_pdfs"],
      [sources.documentSession, "compare_session_pdf"],
      [sources.documentSession, "extract_session_pages"],
      [sources.ocr, "detect_scanned_pages_for_session"],
      [sources.ocr, "run_ocr_on_page_for_session"],
      [sources.ai, "extract_semantic_page_texts"],
      [sources.redaction, "scan_sensitive_data"],
      [sources.redaction, "plan_secure_redaction"],
      [rustLib, "perform_ocr_on_page"],
    ];

    for (const [source, functionName] of isolated) {
      const body = rustFunctionBody(source, functionName);
      for (const call of forbidden) {
        expect(body, `${functionName} must not call ${call}`).not.toContain(call);
      }
      expect(body, `${functionName} must dispatch an ephemeral job worker`).toMatch(
        /job_worker::(?:run_job|JobCommand)|copy_jobs::produce_/,
      );
    }

    // Shared copy-job steps (session commands and batch runner) only dispatch the job worker.
    const copyJobs = readSource(resolve(rustSourceRoot, "copy_jobs.rs"));
    for (const functionName of [
      "produce_optimized_copy",
      "produce_security_copy",
      "produce_document_export",
      "produce_text",
      "produce_pages_text",
      "produce_page_images",
    ]) {
      const body = rustFunctionBody(copyJobs, functionName);
      for (const call of forbidden) {
        expect(body, `${functionName} must not call ${call}`).not.toContain(call);
      }
      expect(body, `${functionName} must dispatch an ephemeral job worker`).toMatch(/run_job\(/);
    }

    // The batch runner never opens a user PDF in the Tauri process: inputs are
    // copied to a private snapshot and only the job worker parses them.
    for (const file of ["batch.rs", "batch/input.rs", "batch/output.rs"]) {
      const source = readSource(resolve(rustSourceRoot, file));
      for (const call of forbidden) {
        expect(source, `${file} must not call ${call}`).not.toContain(call);
      }
    }
    const batchFile = rustFunctionBody(
      readSource(resolve(rustSourceRoot, "batch.rs")),
      "try_process_file",
    );
    expect(batchFile).toMatch(/copy_source_consistent/);
    expect(batchFile).toMatch(/JobCommand::InspectBatchInput/);
    expect(batchFile).toMatch(/copy_jobs::produce_/);
    expect(batchFile).toMatch(/accept_job_output_set/);
    expect(batchFile).not.toMatch(/write_atomically/);

    const snapshotRunner = rustFunctionBody(
      sources.documentSession,
      "run_snapshot_job",
    );
    for (const call of forbidden) {
      expect(snapshotRunner, `run_snapshot_job must not call ${call}`).not.toContain(
        call,
      );
    }
    expect(snapshotRunner).toMatch(/JobCommand::ValidateSnapshot/);
    expect(snapshotRunner).toMatch(/session_job_context/);
    expect(mainSource).toMatch(/--run-job-worker/);
    expect(mainSource).toMatch(/--run-worker/);
    expect(jobWorkerSource).toMatch(/std::env::current_exe/);
    expect(jobWorkerSource).toMatch(/child_processes\.run_with_timeout/);
    expect(jobWorkerSource).toMatch(/validate_output_file/);
    expect(jobWorkerSource).toMatch(/MAX_JOB_REQUEST_BYTES:\s*u64\s*=\s*1024 \* 1024/);
    expect(jobWorkerSource).toMatch(/MAX_JOB_RESPONSE_BYTES:\s*u64\s*=\s*256 \* 1024 \* 1024/);

    const shareStart = rustLib.indexOf("fn share_file_macos");
    expect(shareStart).toBeGreaterThanOrEqual(0);
    expect(rustLib.slice(shareStart, shareStart + 900)).toMatch(
      /share_session_snapshot_with/,
    );
    const shareHelperStart = rustLib.indexOf("fn share_session_snapshot_with");
    expect(shareHelperStart).toBeGreaterThanOrEqual(0);
    expect(rustLib.slice(shareHelperStart, shareHelperStart + 900)).toMatch(
      /run_snapshot_job/,
    );

  });

  it("keeps session mutations and production atomic validation behind ephemeral workers", () => {
    const sessionSource = readSource(documentSessionPath);
    const documentIoSource = readSource(
      resolve(rustSourceRoot, "document_io.rs"),
    );
    const forbidden = [
      "with_pdfium(",
      "get_pdfium(",
      "load_pdf_from_file(",
      "open_pdfium_doc(",
    ];
    const handlers = [
      "rotate_session_page",
      "delete_session_pages",
      "reorder_session_pages",
      "insert_session_blank_page",
      "add_session_annotation",
      "add_session_annotation_reply",
      "delete_session_annotation",
      "fill_session_form_fields",
      "reset_session_form_fields",
      "flatten_session_form_fields",
      "author_session_form_fields",
      "detect_session_form_fields",
    ];

    for (const functionName of handlers) {
      const body = rustFunctionBody(sessionSource, functionName);
      for (const call of forbidden) {
        expect(body, `${functionName} must not call ${call}`).not.toContain(call);
      }
      expect(body, `${functionName} must use isolated mutation orchestration`)
        .toContain("mutate_isolated");
      expect(body, `${functionName} must carry a typed mutation recipe`)
        .toContain("MutationRecipe::");
    }

    // Undo/redo carry no recipe: they restore a history entry through the same isolated
    // transaction (commit, cancellation and recovery), so the same PDFium ban applies.
    for (const functionName of ["undo_session_mutation", "redo_session_mutation"]) {
      const body = rustFunctionBody(sessionSource, functionName);
      for (const call of forbidden) {
        expect(body, `${functionName} must not call ${call}`).not.toContain(call);
      }
      expect(body, `${functionName} must use isolated mutation orchestration`)
        .toContain("mutate_isolated_restore");
      expect(body, `${functionName} must name its history direction`)
        .toContain("HistoryDirection::");
    }
    const restore = rustFunctionBody(sessionSource, "mutate_isolated_restore");
    expect(restore).toContain("run_mutation_transaction");
    for (const call of forbidden) {
      expect(restore, `mutate_isolated_restore must not call ${call}`).not.toContain(call);
    }

    const orchestration =
      rustFunctionBody(sessionSource, "mutate_isolated") +
      rustFunctionBody(sessionSource, "execute_mutation_transaction") +
      rustFunctionBody(sessionSource, "run_mutation_worker") +
      rustFunctionBody(sessionSource, "run_validation_worker") +
      rustFunctionBody(sessionSource, "commit_prevalidated_pdf");
    expect(orchestration).toMatch(/admit_exclusive/);
    expect(orchestration).toMatch(/write_owned/);
    expect(orchestration).toMatch(/invalidate_document/);
    expect(orchestration).toMatch(/JobCommand::MutatePdf/);
    expect(orchestration).toMatch(/JobCommand::ValidateMutationOutput/);
    expect(orchestration).toMatch(/atomic_commit_prevalidated_pdf/);
    for (const call of forbidden) {
      expect(orchestration, `mutate_isolated must not call ${call}`).not.toContain(call);
    }

    const commit = rustFunctionBody(
      documentIoSource,
      "atomic_commit_prevalidated_pdf",
    );
    expect(commit).toMatch(/atomic_write_with/);
    expect(commit).toMatch(/validated_digest/);
    for (const call of forbidden) {
      expect(commit, `atomic commit must not call ${call}`).not.toContain(call);
    }

    const saveCopy = rustFunctionBody(documentIoSource, "atomic_copy_pdf");
    expect(saveCopy).toMatch(/#\[cfg\(not\(test\)\)\]/);
    expect(saveCopy).toMatch(/validate_pdf_file_isolated/);
  });
  it("keeps legacy redaction/sanitization commands absent and snapshot jobs off the main-process parser", () => {
    const redactionSource = readSource(resolve(rustSourceRoot, "redaction.rs"));

    // Legacy apply_redactions / sanitize_pdf_document were removed (Prompt 09,
    // 2026-11-18): secure redaction and document sanitization replaced them, so no
    // command, helper or wire type of theirs exists to fail closed.
    const rustSources = sourceRustFiles(rustSourceRoot);
    for (const name of [
      "apply_redactions",
      "apply_redactions_unavailable",
      "sanitize_pdf_document",
      "sanitize_pdf_document_unavailable",
    ]) {
      for (const path of rustSources) {
        expect(readSource(path), `${relativePosix(process.cwd(), path)} must not define fn ${name}`)
          .not.toMatch(new RegExp(`\\bfn\\s+${name}\\s*[<(]`));
      }
    }
    for (const typeName of ["RedactionArea", "SanitizationOptions"]) {
      expect(redactionSource).not.toMatch(new RegExp(`\\bstruct\\s+${typeName}\\b`));
    }
    const handlerBlock = readSource(rustLibPath).match(/generate_handler!\[([\s\S]*?)\]/)?.[1] ?? "";
    expect(handlerBlock).toContain("redaction::plan_secure_redaction");
    expect(handlerBlock).toContain("sanitization_publication::execute_document_sanitization");
    expect(handlerBlock).not.toMatch(/\bapply_redactions\b/);
    expect(handlerBlock).not.toMatch(/\bsanitize_pdf_document\b/);

    // scan_sensitive_data negative & positive assertions
    const scanBody = rustFunctionBody(redactionSource, "scan_sensitive_data");
    const scanForbidden = [
      "get_pdfium(",
      "with_pdfium(",
      "load_pdf_from_file(",
      "Document::load(",
      "scan_sensitive_file(",
    ];
    for (const forbidden of scanForbidden) {
      expect(scanBody, `scan_sensitive_data must not contain ${forbidden}`).not.toContain(forbidden);
    }
    expect(scanBody).toContain("run_snapshot_job");
    expect(scanBody).toContain("job_worker::run_job");
    expect(scanBody).toContain("JobCommand::ScanSensitiveData");

    // Searchable PDF export runs as a session snapshot job: the command and its job body never
    // open the user's PDF in the main process; PDF work happens in job worker commands.
    const ocrSource = readSource(resolve(rustSourceRoot, "ocr.rs"));
    const searchableCommand = rustFunctionBody(ocrSource, "export_as_searchable_pdf");
    const searchableJob = rustFunctionBody(ocrSource, "searchable_export_job");
    const searchablePage = rustFunctionBody(ocrSource, "ocr_searchable_page");
    expect(searchableCommand).toContain("run_snapshot_job");
    expect(searchableJob).toContain("JobCommand::PlanSearchableCopy");
    expect(searchableJob).toContain("JobCommand::SearchableCopy");
    expect(searchableJob).toContain("accept_job_output_file");
    expect(searchablePage).toContain("JobCommand::RenderOcrPage");
    for (const body of [searchableCommand, searchableJob, searchablePage]) {
      expect(body).not.toMatch(/with_pdfium\(|get_pdfium\(|load_pdf_from_file\(|Document::load\(|FPDF_LoadDocument/);
    }

    const handlerRegistry = readSource(rustLibPath);
    expect(handlerRegistry).not.toContain("export_session_pages_as_pdf_x");
    expect(readSource(documentSessionPath)).not.toContain("export_session_pages_as_pdf_x");
    expect(handlerRegistry).not.toMatch(/^\s*burn_annotations_to_pdf\s*,/m);
    expect(handlerRegistry).not.toMatch(/^\s*manipulation::merge_pdfs\s*,/m);
  });

  it("secure-redaction contract manifest matches Rust serialization and frontend runtime validators", () => {
    const rustSource = readSource(resolve(rustSourceRoot, "secure_redaction.rs"));
    const manifestPath = resolve(process.cwd(), "src-tauri/tests/fixtures/contracts/secure-redaction-contract-v1.json");
    const manifest = JSON.parse(readSource(manifestPath));

    expect(REDACTION_SCHEMA_VERSION).toBe(manifest.schemaVersion);
    expect(rustSource).toContain(`pub const REDACTION_SCHEMA_VERSION: &str = "${manifest.schemaVersion}";`);

    // Verify all 15 error codes match manifest, JS, and Rust
    const manifestErrorCodes = manifest.errorCodes;
    expect(manifestErrorCodes.length).toBe(15);
    const jsErrorCodes = Object.values(REDACTION_ERROR_CODES);
    expect(jsErrorCodes).toEqual(manifestErrorCodes);
    for (const code of manifestErrorCodes) {
      expect(rustSource, `Rust secure_redaction.rs missing error code: ${code}`).toContain(code);
    }

    // Verify all limits match manifest, JS, and Rust
    for (const [limitKey, limitVal] of Object.entries(manifest.limits)) {
      expect(REDACTION_LIMITS[limitKey], `JS REDACTION_LIMITS.${limitKey} mismatch`).toBe(limitVal);
      // Check Rust constant presence
      expect(rustSource, `Rust constant for ${limitKey} missing or mismatch`).toMatch(
        new RegExp(`pub const ${limitKey}:\\s*(?:usize|u32|u64|f64)\\s*=\\s*${limitVal}(?:\\.0)?;`),
      );
    }

    // Verify numeric ranges
    expect(U32_MIN).toBe(manifest.numericRanges.u32Min);
    expect(U32_MAX).toBe(manifest.numericRanges.u32Max);
    expect(I32_MIN).toBe(manifest.numericRanges.i32Min);
    expect(I32_MAX).toBe(manifest.numericRanges.i32Max);

    // Verify rotations and status enums in manifest match JS/Rust expectations
    expect(manifest.rotations).toEqual([0, 90, 180, 270]);
    expect(manifest.verificationStatuses).toEqual(["passed", "failed", "not_run"]);
  });

  it("enforces plan_secure_redaction boundary and isolation rules", () => {
    const redactionSource = readSource(resolve(rustSourceRoot, "redaction.rs"));
    const planBody = rustFunctionBody(redactionSource, "plan_secure_redaction");
    const forbidden = [
      "with_pdfium(",
      "get_pdfium(",
      "load_pdf_from_file(",
      "open_pdfium_doc(",
      "Document::load(",
    ];
    for (const call of forbidden) {
      expect(planBody, `plan_secure_redaction must not contain ${call}`).not.toContain(call);
    }
    expect(planBody).toContain("run_snapshot_job");
    expect(planBody).toContain("job_worker::run_job");
    expect(planBody).toContain("JobCommand::PlanSecureRedaction");

    const planContract = CONTRACTS.planSecureRedaction;
    expect(planContract).toBeDefined();
    expect(planContract.command).toBe("plan_secure_redaction");
    const payloadKeys = Object.keys(planContract.payload.required);
    expect(payloadKeys).toEqual([
      "jobId",
      "sessionId",
      "expectedContentGeneration",
      "policy",
      "acknowledgements",
      "regions",
    ]);

    const planCallsites = sourceFiles(sourceRoot)
      .filter((path) => readSource(path).includes("startSecureRedactionPlan"))
      .map((path) => relativePosix(sourceRoot, path))
      .filter((path) => !path.endsWith(".test.js") && path !== "services/backend/redaction.js");
    expect(planCallsites).toEqual(["services/app/secureRedactionController.js"]);
  });

  it("keeps secure execution worker-isolated and publication digest-bound", () => {
    const redactionSource = readSource(resolve(rustSourceRoot, "redaction.rs"));
    const workerSource = readSource(resolve(rustSourceRoot, "job_worker.rs"));
    const documentIoSource = readSource(resolve(rustSourceRoot, "document_io.rs"));
    const publicExecutionBody = rustFunctionBody(redactionSource, "execute_secure_redaction_core");
    const executionBody = rustFunctionBody(
      redactionSource,
      "execute_secure_redaction_core_internal",
    );

    expect(publicExecutionBody).toContain("execute_secure_redaction_core_internal");
    expect(publicExecutionBody).toContain("None");
    expect(executionBody).toContain("run_snapshot_job");
    expect(executionBody).toContain("JobCommand::ApplySecureRedaction");
    expect(executionBody).toContain("JobCommand::VerifySecureRedaction");
    expect(executionBody).toContain("validate_verification_report");
    expect(executionBody).toContain("atomic_publish_prevalidated_pdf");
    expect(executionBody).not.toMatch(/with_pdfium\(|load_pdf_from_file\(|Document::load\(/);
    const applyVariant = workerSource.match(
      /ApplySecureRedaction\s*\{([\s\S]*?)\n\s*\},\n\s*\/\/\/ Private worker-only verifier/,
    )?.[1];
    const verifyVariant = workerSource.match(
      /VerifySecureRedaction\s*\{([\s\S]*?)\n\s*\},\n\}/,
    )?.[1];
    expect(applyVariant).toContain("output_name:");
    expect(verifyVariant).toContain("transform_report:");
    expect(applyVariant).not.toMatch(/(?:target_path|targetPath|output_path):/);
    expect(verifyVariant).not.toMatch(/(?:target_path|targetPath|output_path):/);
    expect(documentIoSource).toContain("REDACTION_VERIFIED_ARTIFACT_DIGEST_MISMATCH");
    expect(documentIoSource).toContain("REDACTION_TARGET_CONFLICT");

    const executionContract = CONTRACTS.executeSecureRedaction;
    expect(executionContract?.command).toBe("execute_secure_redaction");
    expect(Object.keys(executionContract.payload.required)).toEqual([
      "jobId",
      "sessionId",
      "expectedContentGeneration",
      "policy",
      "acknowledgements",
      "regions",
      "expectedPlanDigest",
      "targetPath",
    ]);

    const executionCallsites = sourceFiles(sourceRoot)
      .filter((path) => readSource(path).includes("startSecureRedactionExecution"))
      .map((path) => relativePosix(sourceRoot, path))
      .filter((path) => !path.endsWith(".test.js") && path !== "services/backend/redaction.js");
    expect(executionCallsites).toEqual(["services/app/secureRedactionController.js"]);

    const controllerSource = readSource(
      resolve(sourceRoot, "services/app/secureRedactionController.js"),
    );
    expect(controllerSource).not.toContain("callBackend");
    expect(controllerSource).not.toContain("execute_secure_redaction");
  });

  it("keeps secure-redaction acceptance seams out of default production builds", () => {
    const redactionSource = readSource(resolve(rustSourceRoot, "redaction.rs"));
    const documentIoSource = readSource(resolve(rustSourceRoot, "document_io.rs"));
    const workerSource = readSource(resolve(rustSourceRoot, "job_worker.rs"));
    const cargoSource = readSource(resolve(rustSourceRoot, "../Cargo.toml"));

    expect(cargoSource).toMatch(/\[features\][\s\S]*?default\s*=\s*\[\]/);
    expect(cargoSource).toContain("secure-redaction-test-support = []");
    expect(redactionSource).toMatch(
      /#\[cfg\(feature = "secure-redaction-test-support"\)\][\s\S]{0,180}pub async fn execute_secure_redaction_core_with_test_support/,
    );
    expect(redactionSource).toMatch(
      /#\[cfg\(feature = "secure-redaction-test-support"\)\][\s\S]{0,180}pub struct SecureRedactionExecutionTestSupport/,
    );
    expect(documentIoSource).toMatch(
      /#\[cfg\(feature = "secure-redaction-test-support"\)\][\s\S]{0,180}atomic_publish_prevalidated_pdf_for_acceptance/,
    );
    expect(redactionSource).not.toMatch(/std::env::(?:var|var_os)\(/);
    expect(workerSource).not.toContain("WHOLE_OBJECT_DESTROY_PROBE");

    // The Save lease observation hook and the private-path accessor are shared
    // with the sanitization acceptance suites; every declaration and use must
    // sit directly under the opt-in acceptance feature gate.
    const sessionSource = readSource(resolve(rustSourceRoot, "document_session.rs")).replace(/\r\n/g, "\n");
    const acceptanceGate =
      /#\[cfg\(any\(\s*feature = "secure-redaction-test-support",\s*feature = "sanitization-test-support"\s*\)\)\]\s*(?:#\[doc\(hidden\)\]\s*)?$/;
    const seamUses = [
      ...sessionSource.matchAll(
        /^[ \t]*(?:type SecureRedactionSaveLeaseTestHook\b|secure_redaction_save_lease_test_hook:|if let Some\(hook\) = self\.secure_redaction_save_lease_test_hook\b|pub fn (?:secure_redaction_export_paths_for_acceptance|set_secure_redaction_save_lease_test_hook|set_verified_artifact_save_lease_test_hook)\b)/gm,
      ),
    ];
    // type alias, field, initializer, two Save hook calls, three accessors
    expect(seamUses).toHaveLength(8);
    for (const use of seamUses) {
      expect(sessionSource.slice(0, use.index), `ungated seam: ${use[0].trim()}`).toMatch(acceptanceGate);
    }
    const allHookReferences = sessionSource.match(/(?<!set_)secure_redaction_save_lease_test_hook\b|SecureRedactionSaveLeaseTestHook\b/g);
    // alias, field name + type, initializer, two Save calls, the setter's body
    expect(allHookReferences).toHaveLength(7);
  });

  it("keeps app_config and recent-files IPC contracts aligned with platform wrappers and active callers", () => {
    expect(CONTRACTS.readAppConfig.command).toBe("read_app_config");
    expect(CONTRACTS.readAppConfig.payload).toBeNull();

    expect(CONTRACTS.writeAppConfig.command).toBe("write_app_config");
    expect(Object.keys(CONTRACTS.writeAppConfig.payload.required)).toEqual(["contents"]);

    expect(CONTRACTS.checkRecentFilesStatus.command).toBe("check_recent_files_status");
    expect(Object.keys(CONTRACTS.checkRecentFilesStatus.payload.required)).toEqual(["paths"]);
    expect(CONTRACTS.checkRecentFilesStatus.payload.required.paths).toMatchObject({
      type: "array",
      maxItems: 64,
      items: { type: "string", minLength: 1, maxLength: 4096 },
    });

    expect(CONTRACTS.relocateRecentFile.command).toBe("relocate_recent_file");
    expect(Object.keys(CONTRACTS.relocateRecentFile.payload.required)).toEqual(["oldPath", "newPath"]);
    expect(CONTRACTS.relocateRecentFile.payload.required.oldPath).toMatchObject({
      type: "string",
      minLength: 1,
      maxLength: 4096,
    });
    expect(CONTRACTS.relocateRecentFile.payload.required.newPath).toMatchObject({
      type: "string",
      minLength: 1,
      maxLength: 4096,
    });

    const platformSource = readSource(resolve(sourceRoot, "services/backend/platform.js"));
    const configManagerSource = readSource(resolve(sourceRoot, "configManager.js"));
    for (const wrapperName of [
      "readAppConfig",
      "writeAppConfig",
      "checkRecentFilesStatus",
      "relocateRecentFile",
    ]) {
      expect(platformSource, `platform.js must export ${wrapperName}`).toMatch(
        new RegExp(`export\\s+const\\s+${wrapperName}\\b`),
      );
      expect(configManagerSource, `configManager.js must invoke ${wrapperName}`).toMatch(
        new RegExp(`\\b${wrapperName}\\b`),
      );
    }

    // The encrypted vault envelope is backend-owned; frontend must never serialize it directly.
    const frontendNonConfigSources = sourceFiles(sourceRoot)
      .filter((path) => !path.endsWith(".test.js") && relativePosix(sourceRoot, path) !== "configManager.js")
      .map((path) => readSource(path))
      .join("\n");
    expect(frontendNonConfigSources).not.toContain("_privatePathsVault");
    expect(configManagerSource).not.toMatch(/_privatePathsVault\s*[:=]/);
  });

  it("CLOSURE-3: locks absence of TLS certificate/hostname verification bypass in production AI code", () => {
    const aiFiles = rustSourceFiles(resolve(rustSourceRoot, "ai"));
    const forbiddenTlsPatterns = [
      "danger_accept_invalid_certs",
      "danger_accept_invalid_hostnames",
      "accept_invalid_certs",
      "accept_invalid_hostnames",
      "min_tls_version",
      "tls_built_in_root_certs(false)",
    ];

    for (const file of aiFiles) {
      const isTestFile = file.includes("test") || file.includes("mock");
      if (!isTestFile) {
        const content = readSource(file);
        for (const pattern of forbiddenTlsPatterns) {
          expect(
            content,
            `Production AI file ${relativePosix(rustSourceRoot, file)} must not contain TLS bypass pattern: ${pattern}`,
          ).not.toContain(pattern);
        }
      }
    }
  });
});
