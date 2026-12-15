import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { getFeature } from "./featureRegistry.js";

// CRLF on Windows checkouts: normalize so line-based slicing works the same everywhere.
const read = (path) => readFileSync(resolve(process.cwd(), path), "utf8").replace(/\r\n/g, "\n");

describe("PDF/X readiness boundary (Prompt 14B)", () => {
  it("is a read-only snapshot job registered next to a still-disabled PDF/X export", () => {
    expect(read("src-tauri/src/lib.rs")).toMatch(/document_session::run_session_pdf_x_readiness_check,/);
    const session = read("src-tauri/src/document_session.rs");
    const start = session.indexOf("pub async fn run_session_pdf_x_readiness_check");
    const end = session.indexOf("\n}\n", start);
    expect(start).toBeGreaterThan(-1);
    expect(end).toBeGreaterThan(start);
    const body = session.slice(start, end);
    expect(body).toContain("run_snapshot_job");
    expect(body).not.toContain("mutate_isolated");
    expect(getFeature("pdf_x_readiness_check")).toMatchObject({ status: "experimental", enabled: true });
    expect(getFeature("pdf_x_export")).toMatchObject({ status: "disabled", enabled: false });
  });

  it("writes nothing and offers no PDF/X output from the readiness module or section", () => {
    const module = read("src-tauri/src/pdf_x_readiness/mod.rs");
    for (const forbidden of ["atomic_write_pdf", "StructureWriter", "save_to", "GenerateContent"]) {
      expect(module).not.toContain(forbidden);
    }
    const section = read("src/components/PdfXReadinessSection.svelte");
    expect(section).not.toMatch(/export|dışa aktar|kaydet/i);
    expect(section).toContain("Bu bir uygunluk sonucu değildir");
  });
});
