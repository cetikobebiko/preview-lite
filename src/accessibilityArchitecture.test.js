import { describe, expect, it } from "vitest";
import { readFileSync, existsSync } from "node:fs";
import { resolve } from "node:path";
import { getFeature, getFeaturePresentation } from "./featureRegistry.js";
import { CONTRACTS, PROTECTED_CONTRACT_IDS } from "./services/backend/contracts.js";

const root = process.cwd();
const read = (path) => readFileSync(resolve(root, path), "utf8");

describe("basic accessibility audit architecture", () => {
  it("keeps public naming and feature states honest", () => {
    expect(getFeature("basic_accessibility_audit")).toMatchObject({ status: "experimental", enabled: true });
    expect(getFeature("pdf_ua_validation")).toBeNull();
    // Prompt 12: the user's own veraPDF, experimental; the warning denies any conformance claim.
    expect(getFeature("pdf_ua_machine_validation")).toMatchObject({ status: "experimental", enabled: true });
    expect(getFeature("pdf_ua_machine_validation").warning).toMatch(/uygunluk beyanı değildir; insan kontrolleri gerekir/);
    expect(getFeaturePresentation("pdf_ua_machine_validation", { platform: "macos", build: "production" }).runnable).toBe(true);
    // Prompt 13A: automatic tagging is real but heuristic; its warning denies any conformance
    // claim and asks for human review. Prompt 13B: reading-order editing likewise.
    expect(getFeature("pdf_auto_tag")).toMatchObject({ status: "experimental", enabled: true });
    expect(getFeature("pdf_auto_tag").warning).toMatch(/insan incelemesi gerektirir ve uygunluk beyanı değildir/);
    expect(getFeature("pdf_auto_tag").warning).toMatch(/alt metin yazılmaz/);
    expect(getFeaturePresentation("pdf_auto_tag", { platform: "macos", build: "production" }).runnable).toBe(true);
    expect(getFeature("reading_order_editing")).toMatchObject({ status: "experimental", enabled: true });
    expect(getFeature("reading_order_editing").warning).toMatch(/görünümü değişmez/);
    expect(getFeature("reading_order_editing").warning).toMatch(/insan incelemesi gerektirir ve uygunluk beyanı değildir/);
    expect(getFeaturePresentation("reading_order_editing", { platform: "macos", build: "production" }).runnable).toBe(true);
  });

  it("removes misleading production commands and editing affordances", () => {
    const a11y = read("src-tauri/src/a11y.rs");
    const session = read("src-tauri/src/document_session.rs");
    const ipc = read("src-tauri/src/worker/ipc.rs");
    const panel = read("src/components/A11yPanel.svelte");
    const tree = read("src/components/TagTreeExplorer.svelte");
    const workspacePanels = read("src/components/WorkspacePanels.svelte");
    expect(a11y).not.toMatch(/fn update_alt_text|fn update_reading_order|struct AccessibilityReport/);
    expect(session).not.toMatch(/fn validate_session_pdf_ua|fn update_session_alt_text/);
    expect(ipc).not.toMatch(/ValidatePdfUa|PdfUaValidation/);
    expect(panel).not.toMatch(/report\.score|\/100|Screen Reader Preview|Save Changes|Auto-Tag/);
    expect(panel).not.toMatch(/\{@html\b|^\s*\$:|export\s+let\b/m);
    expect(tree).not.toMatch(/draggable|dragstart|dragover|drop|nodeReorder|canReorder/);
    expect(tree).not.toMatch(/\{@html\b|^\s*\$:|export\s+let\b/m);
    const schemas = read("src/features/accessibility/accessibilitySchemas.js");
    expect(schemas).toMatch(/conformanceClaim !== false/);
    expect(schemas).toMatch(/categoryStatuses/);
    expect(existsSync(resolve(root, "src/components/ReadingOrderOverlay.svelte"))).toBe(false);
    expect(workspacePanels).toMatch(/ui\.panels\.a11y && isPdf/);
  });

  it("adds structure tags only through one worker-isolated session mutation, with honest wording (Prompt 13A)", () => {
    const session = read("src-tauri/src/document_session.rs");
    const lib = read("src-tauri/src/lib.rs");
    const worker = read("src-tauri/src/job_worker.rs");
    const tagging = ["mod.rs", "content.rs", "writer.rs", "verify.rs", "roles.rs", "analysis.rs"]
      .map((file) => read(`src-tauri/src/a11y_tagging/${file}`))
      .join("\n");
    const modal = read("src/components/AutoTagModal.svelte");
    const panel = read("src/components/A11yPanel.svelte");
    const host = read("src/components/AppPresentationHost.svelte");

    // One recipe, one undo step, run by the job worker on the snapshot copy.
    expect(lib).toMatch(/document_session::auto_tag_session/);
    const start = session.indexOf("pub async fn auto_tag_session");
    const body = session.slice(start, start + 1200);
    expect(start).toBeGreaterThanOrEqual(0);
    expect(body).toMatch(/validate_request/);
    expect(body).toMatch(/\.mutate_isolated\(/);
    expect(body).toMatch(/MutationRecipe::AutoTag \{ request \}/);
    expect(worker).toMatch(/MutationRecipe::AutoTag \{ request \} => \{\s*copy_mutation_input/);
    expect(worker).toMatch(/Self::AutoTag \{ \.\. \} => "auto_tag"/);

    // Marking never goes through PDFium's lossy content regeneration; it is verified by PDFium.
    expect(tagging).not.toMatch(/\.FPDFPage_GenerateContent\(|\.FPDFPageObj_AddMark\(/);
    expect(tagging).toMatch(/atomic_write_pdf/);
    expect(tagging).toMatch(/fn verify_appearance/);
    expect(tagging).toMatch(/FPDFPageObj_GetMarkedContentID/);
    expect(tagging).toMatch(/FPDF_StructTree_GetForPage/);
    // No alternative text is ever written, and nothing claims conformance.
    expect(tagging).not.toMatch(/"Alt"|b"Alt"|"ActualText"/);
    for (const source of [modal, panel, tagging]) {
      expect(source).not.toMatch(/PDF\/UA uyumlu|erişilebilir hale|is accessible|PDF\/UA compliant|conformant/i);
    }
    expect(modal).toMatch(/insan incelemesi/);
    expect(modal).toMatch(/autoTagDocument\(/);
    expect(modal).not.toMatch(/report\.score|\/100|Screen Reader Preview/);
    // The panel only offers the action for documents without a structure tree.
    expect(panel).toMatch(/!report\.documentFacts\.hasStructureTree && !report\.documentFacts\.marked && onrequestautotag/);
    expect(host).toMatch(/isModalOpen\("auto_tag"\)[^\n]*featureUi\("pdf_auto_tag"\)\.visible/);
    expect(host).toMatch(/Etiketlendi; insan incelemesi gerekli\./);
  });

  it("edits reading order only through a snapshot read and one session mutation (Prompt 13B)", () => {
    const session = read("src-tauri/src/document_session.rs");
    const lib = read("src-tauri/src/lib.rs");
    const worker = read("src-tauri/src/job_worker.rs");
    const order = read("src-tauri/src/a11y_tagging/reading_order.rs");
    const editor = read("src/components/ReadingOrderEditor.svelte");
    const layer = read("src/components/ReadingOrderLayer.svelte");
    const panel = read("src/components/A11yPanel.svelte");
    const tree = read("src/components/TagTreeExplorer.svelte");

    expect(lib).toMatch(/document_session::get_session_reading_order/);
    expect(lib).toMatch(/document_session::set_session_reading_order/);
    const read_ = session.slice(session.indexOf("pub async fn get_session_reading_order"), session.indexOf("pub async fn get_session_reading_order") + 1400);
    expect(read_).toMatch(/run_snapshot_job/);
    expect(read_).toMatch(/JobCommand::InspectReadingOrder/);
    const write = session.slice(session.indexOf("pub async fn set_session_reading_order"), session.indexOf("pub async fn set_session_reading_order") + 1000);
    expect(write).toMatch(/validate_request/);
    expect(write).toMatch(/\.mutate_isolated\(/);
    expect(write).toMatch(/MutationRecipe::SetReadingOrder \{ edit \}/);
    expect(worker).toMatch(/Self::SetReadingOrder \{ \.\. \} => "set_reading_order"/);

    // Only /K order and /Tabs are written; content, MCIDs and ParentTree are verified unchanged.
    expect(order).toMatch(/atomic_write_pdf/);
    expect(order).toMatch(/içerik akışını değiştirdi/);
    expect(order).toMatch(/ParentTree'yi değiştirdi/);
    expect(order).toMatch(/MCID'leri değiştirdi/);
    expect(order).not.toMatch(/\.FPDFPage_GenerateContent\(|\.FPDFPageObj_AddMark\(|"Alt"|b"Alt"/);

    // The editor is its own component; the tag tree explorer stays read-only, the old mock overlay
    // stays gone, and the layer only draws worker boxes.
    expect(panel).toMatch(/<ReadingOrderEditor /);
    expect(tree).not.toMatch(/draggable|dragstart|dragover|drop|nodeReorder|canReorder/);
    expect(editor).toMatch(/setReadingOrder\(/);
    expect(editor).toMatch(/event\.altKey && \(event\.key === "ArrowUp" \|\| event\.key === "ArrowDown"\)/);
    expect(editor).toMatch(/role="listbox"/);
    expect(editor).toMatch(/not a conformance claim/);
    expect(layer).not.toMatch(/invoke|callBackend|services\/backend/);
    for (const source of [editor, layer, order]) {
      expect(source).not.toMatch(/PDF\/UA uyumlu|erişilebilir hale|is accessible|PDF\/UA compliant|conformant|Screen Reader Preview|\/100/i);
    }
  });

  it("keeps the audit session-native, worker-owned, bounded and read-only", () => {
    const session = read("src-tauri/src/document_session.rs");
    const worker = read("src-tauri/src/worker/pdfium.rs");
    const audit = read("src-tauri/src/a11y.rs");
    const start = session.indexOf("pub async fn audit_session_accessibility");
    const body = session.slice(start, start + 1800);
    expect(start).toBeGreaterThanOrEqual(0);
    expect(body).toMatch(/acquire_worker_read/);
    expect(body).toMatch(/WorkerCommand::AuditAccessibility/);
    expect(body).not.toMatch(/Document::load|mutate|save\(/);
    expect(worker).toMatch(/document\.accessibility(?:_document\(\)|\.as_ref)/);
    expect(audit).toMatch(/MAX_STRUCTURE_DEPTH|MAX_STRUCTURE_NODES|MAX_ROLE_MAP_ENTRIES|MAX_PARENT_TREE_ENTRIES|MAX_REPORT_BYTES/);
    expect(audit).toMatch(/HashSet<ObjectId>/);
  });

  it("runs veraPDF only on the snapshot copy with a fixed, pathless, password-free command line (Prompt 12)", () => {
    // Windows checkouts use CRLF; markers below are written with LF.
    const production = (source, marker) => {
      const text = source.replace(/\r\n/g, "\n");
      const cut = text.indexOf(marker);
      expect(cut, `marker ${JSON.stringify(marker)}`).toBeGreaterThan(0);
      return text.slice(0, cut);
    };
    const fnBody = (source, signature) => {
      const start = source.indexOf(signature);
      expect(start, signature).toBeGreaterThanOrEqual(0);
      const open = source.indexOf("{", source.indexOf(")", start));
      let depth = 0;
      for (let end = open; end < source.length; end += 1) {
        if (source[end] === "{") depth += 1;
        if (source[end] === "}" && --depth === 0) return source.slice(start, end + 1);
      }
      return source.slice(start);
    };
    const session = production(read("src-tauri/src/external_validation/session.rs"), "#[cfg(all(test, unix))]");
    const harness = production(read("src-tauri/src/external_validation/verapdf.rs"), "#[doc(hidden)]\npub mod test_reports");
    const lib = read("src-tauri/src/lib.rs");

    // The command is a snapshot job, one per session, registered with Tauri.
    const command = fnBody(session, "pub async fn run_session_verapdf_check");
    expect(command).toMatch(/ActiveCheckGuard::acquire/);
    expect(command).toMatch(/run_snapshot_job/);
    expect(command).not.toMatch(/session_snapshot\(|display_path|working_path|original_path/);
    expect(lib).toMatch(/external_validation::session::run_session_verapdf_check/);

    // The operation hands veraPDF only the job copy, and never a password.
    const operation = fnBody(session, "pub fn run_verapdf_check");
    expect(operation).toMatch(/validation_command\(flavour, &context\.snapshot_path\)/);
    expect(operation).toMatch(/context\.credential\.is_some\(\)/);
    for (const forbidden of ["display_path", "working_path", "original_path", "credential.as_deref", "--password", "MockVerapdfHarness", "Document::load", "with_pdfium("]) {
      expect(session, forbidden).not.toContain(forbidden);
    }

    // Fixed argv: built-in flavour, MRR, bare file name in the job directory.
    const validation = fnBody(harness, "pub fn validation_command");
    expect(validation).toMatch(/"--flavour"/);
    expect(validation).toMatch(/"mrr"/);
    expect(validation).toMatch(/current_dir\(directory\)/);
    expect(validation).toMatch(/validate_input_file_name/);
    for (const forbidden of ['"--password"', '"--verbose"', '"-v"', '"--profile"', '"--fixmetadata"', "to_string_lossy"]) {
      expect(validation, forbidden).not.toContain(forbidden);
    }
    expect(fnBody(harness, "pub fn probe_command")).toMatch(/\["--list", "--version"\]/);
    expect(harness).toMatch(/run_process_tree_with_bounded_output_timeout/);
    expect(harness).not.toMatch(/"--password"|"--verbose"/);

    // The frontend contract carries no path and is reachable only through the guarded action.
    expect(Object.keys(CONTRACTS.runSessionVerapdfCheck.payload.required).sort()).toEqual(
      ["expectedContentGeneration", "jobId", "profile", "sessionId"],
    );
    expect(PROTECTED_CONTRACT_IDS).toContain("runSessionVerapdfCheck");
    const sectionSource = read("src/components/VerapdfCheckSection.svelte");
    expect(sectionSource).toMatch(/startVerapdfCheckAction/);
    expect(sectionSource).not.toMatch(/services\/backend\//);
    expect(read("src/services/actions.js")).toMatch(/assertFeatureRunnable\("pdf_ua_machine_validation"/);
  });
});
