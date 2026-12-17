import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";
import { readinessReport } from "../services/backend/pdfXReadinessTestData.js";

const prepressMocks = vi.hoisted(() => ({ runSessionPdfXReadinessCheck: vi.fn() }));
vi.mock("../services/backend/prepress.js", () => prepressMocks);

import PdfXReadinessSection from "./PdfXReadinessSection.svelte";

const FORBIDDEN = /PDF\/X uyumlu|baskıya hazır|compliant|conformant/i;

describe("PdfXReadinessSection", () => {
  beforeEach(() => {
    prepressMocks.runSessionPdfXReadinessCheck.mockReset();
    vi.spyOn(globalThis.crypto, "randomUUID").mockReturnValue("req-1");
  });
  afterEach(() => { cleanup(); vi.restoreAllMocks(); });

  it("runs the read-only check and shows statuses, sources and SOURCE_REQUIRED rules honestly", async () => {
    prepressMocks.runSessionPdfXReadinessCheck.mockReturnValue({ promise: Promise.resolve(readinessReport()), cancel: vi.fn(async () => {}) });
    const { container } = render(PdfXReadinessSection, { props: { sessionId: "sid", contentGeneration: 2, isDocumentReady: true } });
    expect(screen.getByText(/Bu bir uygunluk sonucu değildir/)).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "PDF/X-4 hazırlık denetimini çalıştır" }));
    expect(prepressMocks.runSessionPdfXReadinessCheck).toHaveBeenCalledWith("sid", 2, "req-1");
    await screen.findByTestId("readiness-summary");
    expect(screen.getByText("1 makine kontrolü geçti")).toBeTruthy();
    expect(screen.getByText("1 kaynak gerekli")).toBeTruthy();
    expect(container.querySelector('[data-rule="PDFX4-TRAPPED"]').dataset.status).toBe("failed");
    const required = container.querySelector('[data-rule="PDFX4-TRIM-ART-EXCLUSIVE"]');
    expect(required.textContent).toContain("Kaynak gerekli");
    expect(required.textContent).toContain("Denetlenmedi");
    expect(required.textContent).not.toContain("Kaynak:");
    expect(container.querySelector('[data-rule="PDFX4-ENCRYPTION"]').textContent).toContain("Library of Congress");
    expect(container.textContent).toContain("conformanceClaim: false");
    expect(FORBIDDEN.test(container.textContent)).toBe(false);
  });

  it("drops a result that arrives after the document generation changed", async () => {
    let resolve;
    const cancel = vi.fn(async () => {});
    prepressMocks.runSessionPdfXReadinessCheck.mockReturnValue({ promise: new Promise((done) => { resolve = done; }), cancel });
    const { rerender } = render(PdfXReadinessSection, { props: { sessionId: "sid", contentGeneration: 2, isDocumentReady: true } });
    await fireEvent.click(screen.getByRole("button", { name: "PDF/X-4 hazırlık denetimini çalıştır" }));
    await rerender({ sessionId: "sid", contentGeneration: 3, isDocumentReady: true });
    expect(cancel).toHaveBeenCalled();
    resolve(readinessReport());
    await new Promise((done) => setTimeout(done, 0));
    expect(screen.queryByTestId("readiness-summary")).toBeNull();
  });

  it("shows the error of a failed check and stays disabled without a document", async () => {
    prepressMocks.runSessionPdfXReadinessCheck.mockReturnValue({ promise: Promise.reject(new Error("worker failed")), cancel: vi.fn(async () => {}) });
    const { rerender } = render(PdfXReadinessSection, { props: { sessionId: "sid", contentGeneration: 2, isDocumentReady: true } });
    await fireEvent.click(screen.getByRole("button", { name: "PDF/X-4 hazırlık denetimini çalıştır" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("worker failed"));
    await rerender({ sessionId: "", contentGeneration: 0, isDocumentReady: false });
    expect(screen.getByRole("button", { name: "PDF/X-4 hazırlık denetimini çalıştır" }).disabled).toBe(true);
  });

  it("shows empty observation state for SOURCE_REQUIRED rules and cancels on unmount", async () => {
    const emptyReport = readinessReport();
    emptyReport.checks[2].evidence = [];
    prepressMocks.runSessionPdfXReadinessCheck.mockReturnValueOnce({
      promise: Promise.resolve(emptyReport),
      cancel: vi.fn(async () => {}),
    });
    const { container, unmount } = render(PdfXReadinessSection, {
      props: { sessionId: "sid", contentGeneration: 2, isDocumentReady: true },
    });
    await fireEvent.click(screen.getByRole("button", { name: "PDF/X-4 hazırlık denetimini çalıştır" }));
    await screen.findByTestId("readiness-summary");
    const required = container.querySelector('[data-rule="PDFX4-TRIM-ART-EXCLUSIVE"]');
    expect(required.textContent).toContain("Gözlem kaydı yok.");
    expect(FORBIDDEN.test(container.textContent)).toBe(false);

    const cancel = vi.fn(async () => {});
    prepressMocks.runSessionPdfXReadinessCheck.mockReturnValueOnce({
      promise: new Promise(() => {}),
      cancel,
    });
    await fireEvent.click(screen.getByRole("button", { name: "PDF/X-4 hazırlık denetimini çalıştır" }));
    unmount();
    expect(cancel).toHaveBeenCalledTimes(1);
  });
});
