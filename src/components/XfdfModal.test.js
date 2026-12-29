import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";

const dialogMocks = vi.hoisted(() => ({
  open: vi.fn(),
  save: vi.fn(),
}));
const sessionMocks = vi.hoisted(() => ({
  exportSessionXfdf: vi.fn(),
}));
const pdfStateMocks = vi.hoisted(() => ({
  importXfdf: vi.fn(),
}));
const signatureGuardMocks = vi.hoisted(() => ({
  isSignatureLossDeclined: vi.fn(() => false),
}));

vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);
vi.mock("../services/backend/session.js", () => sessionMocks);
vi.mock("../pdfState.js", () => pdfStateMocks);
vi.mock("../services/signatureLossGuard.js", () => signatureGuardMocks);

import XfdfModal from "./XfdfModal.svelte";

describe("XfdfModal", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    Element.prototype.animate = vi.fn(() => ({
      finished: Promise.resolve(),
      cancel: vi.fn(),
      onfinish: null,
    }));
    dialogMocks.open.mockReset();
    dialogMocks.save.mockReset();
    sessionMocks.exportSessionXfdf.mockReset();
    pdfStateMocks.importXfdf.mockReset();
    signatureGuardMocks.isSignatureLossDeclined.mockReset();
    signatureGuardMocks.isSignatureLossDeclined.mockReturnValue(false);
  });

  afterEach(() => {
    cleanup();
    Element.prototype.animate = originalAnimate;
  });

  it("exports XFDF by default with .xfdf save filter, format='xfdf', and XFDF toast", async () => {
    const onexported = vi.fn();
    const onclose = vi.fn();
    dialogMocks.save.mockResolvedValueOnce("/tmp/rapor.xfdf");
    sessionMocks.exportSessionXfdf.mockResolvedValueOnce(undefined);

    render(XfdfModal, {
      props: {
        sessionId: "sess-1",
        contentGeneration: 4,
        fileName: "rapor.pdf",
        onexported,
        onclose,
      },
    });

    const saveBtn = screen.getByRole("button", { name: "XFDF olarak kaydet…" });
    await fireEvent.click(saveBtn);

    await waitFor(() => expect(onclose).toHaveBeenCalledOnce());
    expect(dialogMocks.save).toHaveBeenCalledWith({
      defaultPath: "rapor.xfdf",
      filters: [{ name: "XFDF", extensions: ["xfdf"] }],
    });
    expect(sessionMocks.exportSessionXfdf).toHaveBeenCalledWith(
      "sess-1",
      4,
      true,
      true,
      "/tmp/rapor.xfdf",
      "xfdf",
    );
    expect(onexported).toHaveBeenCalledWith("XFDF dışa aktarıldı.");
  });

  it("exports FDF when FDF format is selected, updating defaultPath, filter, button label, and toast", async () => {
    const onexported = vi.fn();
    const onclose = vi.fn();
    dialogMocks.save.mockResolvedValueOnce("/tmp/sozlesme.fdf");
    sessionMocks.exportSessionXfdf.mockResolvedValueOnce(undefined);

    render(XfdfModal, {
      props: {
        sessionId: "sess-2",
        contentGeneration: 9,
        fileName: "sozlesme.PDF",
        onexported,
        onclose,
      },
    });

    await fireEvent.click(screen.getByLabelText("FDF (.fdf)"));
    await fireEvent.click(screen.getByLabelText("Form alanı değerleri"));

    const saveBtn = screen.getByRole("button", { name: "FDF olarak kaydet…" });
    await fireEvent.click(saveBtn);

    await waitFor(() => expect(onclose).toHaveBeenCalledOnce());
    expect(dialogMocks.save).toHaveBeenCalledWith({
      defaultPath: "sozlesme.fdf",
      filters: [{ name: "FDF", extensions: ["fdf"] }],
    });
    expect(sessionMocks.exportSessionXfdf).toHaveBeenCalledWith(
      "sess-2",
      9,
      true,
      false,
      "/tmp/sozlesme.fdf",
      "fdf",
    );
    expect(onexported).toHaveBeenCalledWith("FDF dışa aktarıldı.");
  });

  it("disables export when both comments and form fields are unchecked", async () => {
    render(XfdfModal, {
      props: { sessionId: "sess-1", contentGeneration: 1 },
    });

    const saveBtn = screen.getByRole("button", { name: "XFDF olarak kaydet…" });
    expect(saveBtn.disabled).toBe(false);

    await fireEvent.click(screen.getByLabelText("Açıklamalar"));
    await fireEvent.click(screen.getByLabelText("Form alanı değerleri"));

    expect(saveBtn.disabled).toBe(true);
    await fireEvent.click(saveBtn);
    expect(dialogMocks.save).not.toHaveBeenCalled();
  });

  it("imports XFDF and FDF files with .xfdf/.fdf/.xml filter and formats summary toast with replies", async () => {
    const onimported = vi.fn();
    const onclose = vi.fn();
    const snapshot = { id: "sess-1", contentGeneration: 5 };
    dialogMocks.open.mockResolvedValueOnce("/tmp/yorumlar.fdf");
    pdfStateMocks.importXfdf.mockResolvedValueOnce({
      snapshot,
      summary: {
        format: "fdf",
        annotations: 3,
        replies: 2,
        fields: 4,
        skippedAnnotations: 1,
      },
    });

    render(XfdfModal, {
      props: {
        sessionId: "sess-1",
        contentGeneration: 4,
        editable: true,
        onimported,
        onclose,
      },
    });

    await fireEvent.click(screen.getByRole("button", { name: "XFDF / FDF dosyası seç…" }));

    await waitFor(() => expect(onclose).toHaveBeenCalledOnce());
    expect(dialogMocks.open).toHaveBeenCalledWith({
      multiple: false,
      filters: [{ name: "XFDF / FDF", extensions: ["xfdf", "fdf", "xml"] }],
    });
    expect(pdfStateMocks.importXfdf).toHaveBeenCalledWith("sess-1", 4, "/tmp/yorumlar.fdf");
    expect(onimported).toHaveBeenCalledWith(
      snapshot,
      "FDF içe aktarıldı: 3 açıklama (2 yanıt dahil), 4 alan değeri (1 açıklama atlandı).",
    );
  });

  it("prefers backend-detected summary.format over file extension and handles array dialog result", async () => {
    const onimported = vi.fn();
    const onclose = vi.fn();
    const snapshot = { id: "sess-1", contentGeneration: 2 };
    dialogMocks.open.mockResolvedValueOnce(["/tmp/notlar.xml"]);
    pdfStateMocks.importXfdf.mockResolvedValueOnce({
      snapshot,
      summary: { format: "fdf", annotations: 2, replies: 0, fields: 0, skippedAnnotations: 0 },
    });

    render(XfdfModal, {
      props: { sessionId: "sess-1", contentGeneration: 1, onimported, onclose },
    });

    await fireEvent.click(screen.getByRole("button", { name: "XFDF / FDF dosyası seç…" }));

    await waitFor(() => expect(onclose).toHaveBeenCalledOnce());
    expect(onimported).toHaveBeenCalledWith(snapshot, "FDF içe aktarıldı: 2 açıklama.");
  });

  it("describes all supported annotation types, IRT replies, and rich text", () => {
    render(XfdfModal, {
      props: { sessionId: "sess-1", contentGeneration: 1 },
    });

    const desc = screen.getByText(/XFDF ve FDF dosyaları içerikten otomatik algılanır/);
    expect(desc.textContent).toContain("çizgi/ok");
    expect(desc.textContent).toContain("çokgen");
    expect(desc.textContent).toContain("serbest metin");
    expect(desc.textContent).toContain("damga");
    expect(desc.textContent).toContain("yanıt zincirleri (IRT)");
    expect(desc.textContent).toContain("zengin metin");
  });

  it("guards read-only documents from importing", async () => {
    render(XfdfModal, {
      props: { sessionId: "sess-1", contentGeneration: 1, editable: false },
    });

    expect(screen.getByText("Belge salt okunur açıldı; içe aktarılamaz.")).toBeTruthy();
    const importBtn = screen.getByRole("button", { name: "XFDF / FDF dosyası seç…" });
    expect(importBtn.disabled).toBe(true);
    await fireEvent.click(importBtn);
    expect(dialogMocks.open).not.toHaveBeenCalled();
  });

  it("reflects granular canAnnotate and canFillForms permissions on import", async () => {
    const view = render(XfdfModal, {
      props: {
        sessionId: "sess-1",
        contentGeneration: 1,
        editable: true,
        canAnnotate: false,
        canFillForms: true,
      },
    });
    expect(screen.getByRole("status").textContent).toContain("yalnızca form alanı değerleri");
    expect(screen.getByRole("button", { name: "XFDF / FDF dosyası seç…" }).disabled).toBe(false);

    await view.rerender({
      sessionId: "sess-1",
      contentGeneration: 1,
      editable: true,
      canAnnotate: true,
      canFillForms: false,
    });
    expect(screen.getByRole("status").textContent).toContain("yalnızca açıklamalar");
    expect(screen.getByRole("button", { name: "XFDF / FDF dosyası seç…" }).disabled).toBe(false);

    await view.rerender({
      sessionId: "sess-1",
      contentGeneration: 1,
      editable: true,
      canAnnotate: false,
      canFillForms: false,
    });
    expect(screen.getByText("Belge salt okunur açıldı; içe aktarılamaz.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "XFDF / FDF dosyası seç…" }).disabled).toBe(true);
  });

  it("disables controls and blocks closing while an export is in progress", async () => {
    let resolveExport;
    dialogMocks.save.mockResolvedValueOnce("/tmp/out.xfdf");
    sessionMocks.exportSessionXfdf.mockReturnValueOnce(
      new Promise((resolve) => {
        resolveExport = resolve;
      }),
    );
    const onclose = vi.fn();
    const onexported = vi.fn();

    render(XfdfModal, {
      props: { sessionId: "sess-1", contentGeneration: 1, onclose, onexported },
    });

    await fireEvent.click(screen.getByRole("button", { name: "XFDF olarak kaydet…" }));
    await waitFor(() => expect(sessionMocks.exportSessionXfdf).toHaveBeenCalledOnce());

    expect(screen.getByRole("button", { name: "Kapat" }).disabled).toBe(true);
    expect(screen.getByRole("button", { name: "XFDF olarak kaydet…" }).disabled).toBe(true);
    expect(screen.getByRole("button", { name: "XFDF / FDF dosyası seç…" }).disabled).toBe(true);
    expect(screen.getByLabelText("FDF (.fdf)").disabled).toBe(true);

    await fireEvent.click(screen.getByRole("button", { name: "Kapat" }));
    expect(onclose).not.toHaveBeenCalled();

    resolveExport();
    await waitFor(() => expect(onclose).toHaveBeenCalledOnce());
    expect(onexported).toHaveBeenCalledWith("XFDF dışa aktarıldı.");
  });

  it("displays backend errors in alert role and stays open; suppresses declined signature notice", async () => {
    const onclose = vi.fn();
    dialogMocks.save.mockResolvedValueOnce("/tmp/out.fdf");
    sessionMocks.exportSessionXfdf.mockRejectedValueOnce(new Error("Diske yazılamadı"));

    render(XfdfModal, {
      props: { sessionId: "sess-1", contentGeneration: 1, onclose },
    });

    await fireEvent.click(screen.getByRole("button", { name: "XFDF olarak kaydet…" }));
    expect((await screen.findByRole("alert")).textContent).toContain("Diske yazılamadı");
    expect(onclose).not.toHaveBeenCalled();

    const declinedErr = new Error("declined");
    signatureGuardMocks.isSignatureLossDeclined.mockReturnValueOnce(true);
    dialogMocks.open.mockResolvedValueOnce("/tmp/in.fdf");
    pdfStateMocks.importXfdf.mockRejectedValueOnce(declinedErr);

    await fireEvent.click(screen.getByRole("button", { name: "XFDF / FDF dosyası seç…" }));
    await waitFor(() => expect(pdfStateMocks.importXfdf).toHaveBeenCalledOnce());
    expect(screen.queryByRole("alert")).toBeNull();
    expect(onclose).not.toHaveBeenCalled();
  });
});
