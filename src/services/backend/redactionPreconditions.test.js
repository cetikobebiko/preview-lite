import { describe, it, expect } from "vitest";
import { readFileSync, readdirSync, existsSync } from "node:fs";
import { extname, join, relative, resolve, sep } from "node:path";
import { featureRegistry } from "../../featureRegistry.js";
import { CONTRACTS, PROTECTED_CONTRACT_IDS } from "./contracts.js";

// Every non-test frontend source file under src/ (backend wrappers, contracts and
// actions included).
function productionSourceFiles(directory) {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) return productionSourceFiles(path);
    if (![".js", ".ts", ".svelte"].includes(extname(path))) return [];
    if (/\.(test|spec)\.[jt]s$/.test(entry.name) || /TestUtils?\.[jt]s$/.test(entry.name)) return [];
    return [path];
  });
}

describe("Prompt 8B-1 — Redaction Preconditions & Capability Invariants", () => {
  const root = process.cwd();

  it("keeps secure redaction experimental (never stable) and the only redaction-named feature", () => {
    const feature = featureRegistry.redaction;
    expect(feature).toBeDefined();
    expect(feature.enabled).toBe(true);
    expect(feature.status).toBe("experimental");
    expect(feature.warning).toContain("kalıcı olarak kaldırılır");

    // A visual mask that removes nothing must never be offered as "redaction":
    // the only registry record about redaction or masking is the destructive one.
    const redactionLike = Object.values(featureRegistry)
      .filter((record) => /redact|redaksiyon|mask|maske/i.test(`${record.id} ${record.label}`))
      .map((record) => record.id);
    expect(redactionLike).toEqual(["redaction"]);
  });

  it("verifies 8A precondition: sensitive_data_scan is separate from redaction and is enabled", () => {
    const scanFeature = featureRegistry.sensitive_data_scan;
    expect(scanFeature).toBeDefined();
    expect(scanFeature.enabled).toBe(true);
    expect(scanFeature.status).not.toBe("disabled");
  });

  it("removed the legacy apply_redactions action, wrapper and contract", async () => {
    const actions = await import("../actions.js");
    const redactionService = await import("./redaction.js");
    expect(actions).not.toHaveProperty("applyRedactionsAction");
    expect(redactionService).not.toHaveProperty("applyRedactions");
    expect(CONTRACTS).not.toHaveProperty("applyRedactions");
    expect(PROTECTED_CONTRACT_IDS).not.toContain("applyRedactions");
    const commands = Object.values(CONTRACTS).map((contract) => contract.command);
    expect(commands).not.toContain("apply_redactions");
    expect(commands).not.toContain("sanitize_pdf_document");
    expect(commands).toEqual(expect.arrayContaining([
      "plan_secure_redaction",
      "execute_secure_redaction",
      "inspect_document_sanitization",
      "execute_document_sanitization",
    ]));
  });

  it("no production source presents a non-destructive visual mask or legacy redaction command", () => {
    // "redaction_mask" / "redactionMask" also cover the removed mock feature id and
    // the old PdfPage `redactionMaskPresentation` overlay.
    const forbidden = [
      "redaction_mask",
      "redactionMask",
      "redaction-mask",
      "apply_redactions",
      "applyRedactions",
      "sanitize_pdf_document",
      "sanitizePdfDocument",
    ];
    const files = productionSourceFiles(resolve(root, "src"));
    expect(files.length).toBeGreaterThan(50);
    expect(files.some((path) => path.endsWith(`services${sep}backend${sep}contracts.js`))).toBe(true);
    for (const path of files) {
      const source = readFileSync(path, "utf-8");
      for (const symbol of forbidden) {
        expect(source, `${relative(root, path)} must not contain '${symbol}'`).not.toContain(symbol);
      }
    }
  });

  it("verifies 8A precondition: production UI files contain no apply_redactions callsite or visual mask overlay", () => {
    const pdfPageSource = readFileSync(
      resolve(root, "src/components/PdfPage.svelte"),
      "utf-8"
    );
    expect(pdfPageSource).not.toContain("redactionMaskPresentation");
    expect(pdfPageSource).not.toContain("apply_redactions");
    expect(pdfPageSource).not.toContain("applyRedactions");

    const appSource = readFileSync(resolve(root, "src/App.svelte"), "utf-8");
    expect(appSource).not.toContain("applyRedactions");
    expect(appSource).not.toContain("apply_redactions");
  });

  it("verifies docs/engineering/secure-redaction.md exists and contains capability matrix & initial safe profile", () => {
    const docPath = resolve(root, "docs/engineering/secure-redaction.md");
    expect(existsSync(docPath)).toBe(true);

    const docContent = readFileSync(docPath, "utf-8");
    expect(docContent).toContain("Capability Matrisi");
    expect(docContent).toContain("secure_rasterized_pages_v1");
    expect(docContent).toContain("pdfium-render");
    expect(docContent).toContain("lopdf");
    expect(docContent).toContain("FPDF_ANNOT_REDACT");
  });

  it("verifies redaction fixture manifest completeness", () => {
    const manifestPath = resolve(
      root,
      "src-tauri/tests/fixtures/redaction/manifest.json"
    );
    expect(existsSync(manifestPath)).toBe(true);

    const manifest = JSON.parse(readFileSync(manifestPath, "utf-8"));
    expect(manifest.version).toBe(1);
    expect(manifest.fixtures.length).toBe(26);

    const requiredFixtureIds = [
      "simple-text",
      "rotations",
      "same-size-same-rotation-pages",
      "mixed-secure-redaction-pages",
      "cropbox-mediabox-diff",
      "explicit-print-boxes",
      "nonzero-origin",
      "negative-origin",
      "image-only",
      "text-image",
      "annotations-fixture",
      "acroform-widget",
      "xfa-fixture",
      "encrypted-redaction",
      "signature-marked-byterange",
      "incremental-revision",
      "object-stream",
      "inherited-geometry",
      "inherited-resources",
      "embedded-files",
      "non-js-openaction",
      "js-action",
      "stream-literal-prev",
      "unresolved-acroform",
      "unresolved-resources",
      "whole-object-adversarial",
    ];

    const fixtureMap = new Map(manifest.fixtures.map((f) => [f.id, f]));

    for (const id of requiredFixtureIds) {
      const fixture = fixtureMap.get(id);
      expect(fixture, `Missing fixture entry for ${id}`).toBeDefined();
      expect(fixture.purpose).toBeTruthy();
      expect(fixture.expected_planning_outcome).toBeTruthy();
      expect(fixture.expected_profile).toBe("secure_rasterized_pages_v1");
      expect(fixture.expected_strategy).toBe("rasterized_pages");
      expect(fixture.expected_verification_outcome).toBeTruthy();
      expect(fixture.semantic_assertions).toBeInstanceOf(Array);
      expect(fixture.semantic_assertions.length).toBeGreaterThan(0);

      const fixtureFile = resolve(
        root,
        "src-tauri/tests/fixtures/redaction",
        fixture.filename
      );
      expect(
        existsSync(fixtureFile),
        `Missing fixture file ${fixture.filename}`
      ).toBe(true);
    }
  });
});
