import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";

const dialogMocks = vi.hoisted(() => ({
  ask: vi.fn(),
  open: vi.fn(),
  save: vi.fn(),
}));
const pdfStateMocks = vi.hoisted(() => ({
  mergeSessionPdfs: vi.fn(),
  splitSessionPdf: vi.fn(),
  splitSessionPdfBySize: vi.fn(),
}));

const sessionMocks = vi.hoisted(() => ({
  getSessionFormInfo: vi.fn(async () => ({ form_type: "None", signature_count: 0 })),
}));
vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);
vi.mock("../pdfState.js", () => pdfStateMocks);
vi.mock("../services/backend/session.js", () => sessionMocks);
const pluginHookMocks = vi.hoisted(() => ({ notifyPluginExportCompleted: vi.fn() }));
vi.mock("../services/app/pluginHookDispatcher.js", () => pluginHookMocks);
vi.mock("../featureRegistry.js", async (importOriginal) => {
  const original = await importOriginal();
  return {
    ...original,
    getFeaturePresentation: (...args) => ({ ...original.getFeaturePresentation(...args), runnable: true }),
  };
});

import MergeSplitModal from "./MergeSplitModal.svelte";

describe("MergeSplitModal split ranges", () => {
  const originalAnimate = Element.prototype.animate;
  const originalAlert = window.alert;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    window.alert = vi.fn();
    dialogMocks.open.mockResolvedValue("/out");
    pdfStateMocks.splitSessionPdf.mockResolvedValue({ outputs: ["/out/a.pdf"], signaturesInvalidated: false });
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
    window.alert = originalAlert;
  });

  async function submitSplit(text, extraProps = {}) {
    const onclose = vi.fn();
    const onsuccess = vi.fn();
    render(MergeSplitModal, { props: { currentFilePath: "/doc.pdf", maxPages: 10, sessionId: "session-1", contentGeneration: 4, onclose, onsuccess, ...extraProps } });
    await fireEvent.click(screen.getByText("Böl", { selector: "button" }));
    await fireEvent.input(screen.getByLabelText(/Bölünecek Aralıklar/), { target: { value: text } });
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));
    return { onclose, onsuccess };
  }

  it.each([
    ["5-3", '"5-3" ters aralık'],
    ["1-3-5", '"1-3-5" geçersiz'],
    ["2.5", '"2.5" geçersiz'],
    ["3a", '"3a" geçersiz'],
    [", ,", "1. parça boş"],
    ["11", '"11" sınır dışında'],
    ["", "Sayfa aralığı boş."],
  ])("shows %j inline without calling the backend", async (text, message) => {
    await submitSplit(text);

    expect(screen.getByRole("alert").textContent).toContain(message);
    expect(window.alert).not.toHaveBeenCalled();
    expect(dialogMocks.open).not.toHaveBeenCalled();
    expect(pdfStateMocks.splitSessionPdf).not.toHaveBeenCalled();
  });

  it("sends 0-based inclusive ranges in input order", async () => {
    const { onclose, onsuccess } = await submitSplit(" 8-10 , 1 - 3, 5 ");

    await waitFor(() => expect(onclose).toHaveBeenCalled());
    expect(onsuccess).toHaveBeenCalledWith("PDF başarıyla bölündü ve klasöre kaydedildi!");
    expect(window.alert).not.toHaveBeenCalled();
    expect(pdfStateMocks.splitSessionPdf).toHaveBeenCalledWith("session-1", 4, [[7, 9], [0, 2], [4, 4]], "/out", false);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("clears the previous error on a valid retry", async () => {
    await submitSplit("5-3");
    expect(screen.getByRole("alert")).toBeTruthy();

    await fireEvent.input(screen.getByLabelText(/Bölünecek Aralıklar/), { target: { value: "3-5" } });
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));

    await waitFor(() => expect(pdfStateMocks.splitSessionPdf).toHaveBeenCalledWith("session-1", 4, [[2, 4]], "/out", false));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("maps displayed page numbers to physical ranges", async () => {
    // Display 1-3 shows physical 4-6, display 4-6 shows physical 1-3.
    const { onclose } = await submitSplit("1-3, 4-6", { maxPages: 6, pageOrder: [3, 4, 5, 0, 1, 2] });

    await waitFor(() => expect(onclose).toHaveBeenCalled());
    expect(pdfStateMocks.splitSessionPdf).toHaveBeenCalledWith("session-1", 4, [[3, 5], [0, 2]], "/out", false);
  });

  it("rejects a displayed range that is not contiguous in the file", async () => {
    await submitSplit("1-2", { maxPages: 3, pageOrder: [1, 0, 2] });

    expect(screen.getByRole("alert").textContent).toContain('"1-2" ekranda ardışık ama belgede ardışık değil');
    expect(pdfStateMocks.splitSessionPdf).not.toHaveBeenCalled();
  });

  it("shows backend split failures inline", async () => {
    pdfStateMocks.splitSessionPdf.mockRejectedValueOnce(Object.assign(new Error("Split range aralık dışında"), { code: "SESSION_JOB_INVALID_SPLIT_RANGES" }));
    const { onclose } = await submitSplit("1-3");

    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("Bölme hatası: Split range aralık dışında"));
    expect(window.alert).not.toHaveBeenCalled();
    expect(onclose).not.toHaveBeenCalled();
  });

  it("keeps the modal open when the user declines overwriting", async () => {
    pdfStateMocks.splitSessionPdf.mockRejectedValueOnce(Object.assign(new Error("conflict"), {
      code: "SESSION_JOB_OUTPUT_CONFLICT",
      jobOutcome: { status: "failed", error: { code: "SESSION_JOB_OUTPUT_CONFLICT", conflictingNames: ["doc_sayfa_1-3.pdf"] } },
    }));
    dialogMocks.ask.mockResolvedValue(false);
    const { onclose, onsuccess } = await submitSplit("1-3");

    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("mevcut dosyalara dokunulmadı"));
    expect(onclose).not.toHaveBeenCalled();
    expect(onsuccess).not.toHaveBeenCalled();
  });

  it("clears the error when switching tabs", async () => {
    await submitSplit("5-3");
    await fireEvent.click(screen.getByText("Birleştir", { selector: "button" }));

    expect(screen.queryByRole("alert")).toBeNull();
  });
});

describe("MergeSplitModal merge feedback", () => {
  const originalAnimate = Element.prototype.animate;
  const originalAlert = window.alert;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    window.alert = vi.fn();
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
    window.alert = originalAlert;
  });

  function renderMerge() {
    const onclose = vi.fn();
    const onsuccess = vi.fn();
    render(MergeSplitModal, { props: { currentFilePath: "/doc.pdf", maxPages: 10, sessionId: "session-1", contentGeneration: 4, onclose, onsuccess } });
    return { onclose, onsuccess };
  }

  it("asks for a second file inline", async () => {
    renderMerge();
    await fireEvent.click(screen.getByText("Birleştir ve Kaydet", { selector: "button" }));

    expect(screen.getByRole("alert").textContent).toBe("En az iki dosya seçmelisiniz.");
    expect(window.alert).not.toHaveBeenCalled();
    expect(dialogMocks.save).not.toHaveBeenCalled();
  });

  it("locks the active session file at the top of filesToMerge while allowing added files to be removed", async () => {
    dialogMocks.open.mockResolvedValue(["/other.pdf"]);
    renderMerge();

    expect(screen.getByText("doc.pdf")).toBeTruthy();
    expect(screen.getByText("Açık belge")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Listeden çıkar" })).toBeNull();

    await fireEvent.click(screen.getByText("+ Dosya Ekle", { selector: "button" }));
    await waitFor(() => expect(screen.getByText("other.pdf")).toBeTruthy());

    const removeButtons = screen.getAllByRole("button", { name: "Listeden çıkar" });
    expect(removeButtons).toHaveLength(1);
    await fireEvent.click(removeButtons[0]);
    expect(screen.queryByText("other.pdf")).toBeNull();
    expect(screen.getByText("doc.pdf")).toBeTruthy();
  });

  it("reports success through onsuccess and backend failures inline", async () => {
    dialogMocks.open.mockResolvedValue(["/other.pdf"]);
    dialogMocks.save.mockResolvedValue("/merged.pdf");
    pdfStateMocks.mergeSessionPdfs.mockRejectedValueOnce(new Error("disk dolu")).mockResolvedValueOnce(undefined);
    const { onclose, onsuccess } = renderMerge();

    await fireEvent.click(screen.getByText("+ Dosya Ekle", { selector: "button" }));
    await waitFor(() => expect(screen.getByText("other.pdf")).toBeTruthy());
    await fireEvent.click(screen.getByText("Birleştir ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("Birleştirme hatası: disk dolu"));
    expect(onclose).not.toHaveBeenCalled();

    await fireEvent.click(screen.getByText("Birleştir ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(onsuccess).toHaveBeenCalledWith("Dosyalar başarıyla birleştirildi!"));
    expect(pdfStateMocks.mergeSessionPdfs).toHaveBeenLastCalledWith("session-1", 4, ["/other.pdf"], "/merged.pdf");
    expect(onclose).toHaveBeenCalled();
    expect(window.alert).not.toHaveBeenCalled();
  });

  it.each([
    ["the open document", "/doc.pdf", "açık belgenin kendi dosyasına"],
    ["an added PDF", "/other.pdf", "birleştirilen PDF dosyalarından birinin"],
  ])("refuses %s as the merge target", async (_label, target, message) => {
    dialogMocks.open.mockResolvedValue(["/other.pdf"]);
    dialogMocks.save.mockResolvedValue(target);
    const { onclose, onsuccess } = renderMerge();

    await fireEvent.click(screen.getByText("+ Dosya Ekle", { selector: "button" }));
    await waitFor(() => expect(screen.getByText("other.pdf")).toBeTruthy());
    await fireEvent.click(screen.getByText("Birleştir ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain(message));
    expect(pdfStateMocks.mergeSessionPdfs).not.toHaveBeenCalled();
    expect(onsuccess).not.toHaveBeenCalled();
    expect(onclose).not.toHaveBeenCalled();
  });
});

describe("MergeSplitModal plugin on_export_complete", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
  });

  it("reports a merge as pdf with the open document's page count", async () => {
    dialogMocks.open.mockResolvedValue(["/other.pdf"]);
    dialogMocks.save.mockResolvedValue("/merged.pdf");
    pdfStateMocks.mergeSessionPdfs.mockResolvedValue(undefined);
    const onsuccess = vi.fn();
    render(MergeSplitModal, { props: { currentFilePath: "/doc.pdf", maxPages: 10, sessionId: "session-1", contentGeneration: 4, onclose: vi.fn(), onsuccess } });
    await fireEvent.click(screen.getByText("+ Dosya Ekle", { selector: "button" }));
    await waitFor(() => expect(screen.getByText("other.pdf")).toBeTruthy());
    await fireEvent.click(screen.getByText("Birleştir ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(onsuccess).toHaveBeenCalled());
    expect(pluginHookMocks.notifyPluginExportCompleted).toHaveBeenCalledWith("pdf", 10);
  });

  it("reports a split as pdf with the number of pages written, not on failure", async () => {
    dialogMocks.open.mockResolvedValue("/out");
    pdfStateMocks.splitSessionPdf.mockRejectedValueOnce(new Error("disk dolu")).mockResolvedValueOnce({ outputs: ["/out/a.pdf"], signaturesInvalidated: false });
    const onsuccess = vi.fn();
    render(MergeSplitModal, { props: { currentFilePath: "/doc.pdf", maxPages: 10, sessionId: "session-1", contentGeneration: 4, onclose: vi.fn(), onsuccess } });
    await fireEvent.click(screen.getByText("Böl", { selector: "button" }));
    await fireEvent.input(screen.getByLabelText(/Bölünecek Aralıklar/), { target: { value: "1-3, 8" } });
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());
    expect(pluginHookMocks.notifyPluginExportCompleted).not.toHaveBeenCalled();
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(onsuccess).toHaveBeenCalled());
    expect(pluginHookMocks.notifyPluginExportCompleted).toHaveBeenCalledWith("pdf", 4);
  });
});

// Backend values mirror job_worker::tests (split/merge) and the session command test:
// sanitization/signature.pdf → signature_count 1 / signaturesInvalidated true, minimal.pdf → 0 / false.
describe("MergeSplitModal signatures", () => {
  const originalAnimate = Element.prototype.animate;
  const NOTE = /Bu belge dijital imza içeriyor\./;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
  });

  function renderModal(signatureCount, initialMode = "merge") {
    sessionMocks.getSessionFormInfo.mockResolvedValue({ form_type: "AcroForm", signature_count: signatureCount });
    const onsuccess = vi.fn();
    render(MergeSplitModal, { props: { currentFilePath: "/doc.pdf", maxPages: 10, sessionId: "session-1", contentGeneration: 4, initialMode, onclose: vi.fn(), onsuccess } });
    return { onsuccess };
  }

  it.each([
    ["merge", /Birleştirilen dosyaya yalnız sayfalar kopyalanır/],
    ["split", /Bölünen dosyalara yalnız sayfalar kopyalanır/],
  ])("warns in %s mode when the open document is signed", async (mode, text) => {
    renderModal(1, mode);
    expect(await screen.findByText(text)).toBeTruthy();
    expect(sessionMocks.getSessionFormInfo).toHaveBeenCalledWith("session-1", 4);
  });

  it("shows no note for an unsigned document", async () => {
    renderModal(0, "split");
    await waitFor(() => expect(sessionMocks.getSessionFormInfo).toHaveBeenCalled());
    await Promise.resolve();
    expect(screen.queryByText(NOTE)).toBeNull();
  });

  it.each([
    [true, "Dosyalar başarıyla birleştirildi! Kaynak belgelerdeki dijital imzalar birleştirilen dosyada geçerli değildir."],
    [false, "Dosyalar başarıyla birleştirildi!"],
  ])("reports the merge result's signature loss (%s)", async (signaturesInvalidated, message) => {
    dialogMocks.open.mockResolvedValue(["/other.pdf"]);
    dialogMocks.save.mockResolvedValue("/merged.pdf");
    pdfStateMocks.mergeSessionPdfs.mockResolvedValue({ signaturesInvalidated });
    const { onsuccess } = renderModal(0);
    await fireEvent.click(screen.getByText("+ Dosya Ekle", { selector: "button" }));
    await waitFor(() => expect(screen.getByText("other.pdf")).toBeTruthy());
    await fireEvent.click(screen.getByText("Birleştir ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(onsuccess).toHaveBeenCalledWith(message));
  });

  it.each([
    [true, "PDF başarıyla bölündü ve klasöre kaydedildi! Belgedeki dijital imzalar bölünen dosyalarda geçerli değildir."],
    [false, "PDF başarıyla bölündü ve klasöre kaydedildi!"],
  ])("reports the split result's signature loss (%s)", async (signaturesInvalidated, message) => {
    dialogMocks.open.mockResolvedValue("/out");
    pdfStateMocks.splitSessionPdf.mockResolvedValue({ outputs: ["/out/doc_sayfa_1.pdf"], signaturesInvalidated });
    const { onsuccess } = renderModal(signaturesInvalidated ? 1 : 0, "split");
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(onsuccess).toHaveBeenCalledWith(message));
  });
});

describe("MergeSplitModal split by size", () => {
  const originalAnimate = Element.prototype.animate;
  const originalAlert = window.alert;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    window.alert = vi.fn();
    sessionMocks.getSessionFormInfo.mockResolvedValue({ form_type: "None", signature_count: 0 });
    dialogMocks.open.mockResolvedValue("/out");
    pdfStateMocks.splitSessionPdfBySize.mockResolvedValue({
      outputs: ["/out/doc_sayfa_1-5.pdf", "/out/doc_sayfa_6-10.pdf"],
      parts: [
        { startPage: 0, endPage: 4, byteSize: 4_000_000, exceedsLimit: false, outputPath: "/out/doc_sayfa_1-5.pdf" },
        { startPage: 5, endPage: 9, byteSize: 3_500_000, exceedsLimit: false, outputPath: "/out/doc_sayfa_6-10.pdf" },
      ],
      signaturesInvalidated: false,
    });
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
    window.alert = originalAlert;
  });

  async function openSplitBySize(extraProps = {}) {
    const onclose = vi.fn();
    const onsuccess = vi.fn();
    render(MergeSplitModal, {
      props: {
        currentFilePath: "/doc.pdf",
        maxPages: 10,
        sessionId: "session-1",
        contentGeneration: 4,
        initialMode: "split",
        onclose,
        onsuccess,
        ...extraProps,
      },
    });
    const sizeTab = screen.getByRole("button", { name: "Dosya boyutuna göre" });
    await fireEvent.click(sizeTab);
    return { onclose, onsuccess };
  }

  it("switches to size mode with 10 MB default and preserves range mode switching", async () => {
    await openSplitBySize();

    expect(screen.getByRole("button", { name: "Dosya boyutuna göre" }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByRole("button", { name: "Sayfa aralıkları" }).getAttribute("aria-pressed")).toBe("false");
    expect(screen.getByLabelText(/Hedef azami dosya boyutu/).value).toBe("10");
    expect(screen.getByLabelText("Boyut birimi").value).toBe("MB");
    expect(screen.getByText(/Tek bir sayfa hedef boyutu tek başına aşıyorsa/)).toBeTruthy();

    await fireEvent.click(screen.getByRole("button", { name: "Sayfa aralıkları" }));
    expect(screen.getByLabelText(/Bölünecek Aralıklar/)).toBeTruthy();
  });

  it.each([
    ["", "MB", "Hedef dosya boyutunu girin."],
    ["abc", "MB", "geçerli bir sayı"],
    ["0", "MB", "0'dan büyük"],
    ["-5", "MB", "0'dan büyük"],
    ["9", "KB", "en az 10 KB"],
    ["2049", "MB", "en fazla 2048 MB"],
  ])("shows inline validation error for (%j, %j) without calling the backend", async (value, unit, message) => {
    await openSplitBySize();
    await fireEvent.change(screen.getByLabelText("Boyut birimi"), { target: { value: unit } });
    await fireEvent.input(screen.getByLabelText(/Hedef azami dosya boyutu/), { target: { value } });
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));

    expect(screen.getByRole("alert").textContent).toContain(message);
    expect(dialogMocks.open).not.toHaveBeenCalled();
    expect(pdfStateMocks.splitSessionPdfBySize).not.toHaveBeenCalled();
  });

  it("applies preset buttons (5 MB, 10 MB, 25 MB) and resets unit to MB", async () => {
    const { onclose } = await openSplitBySize();
    await fireEvent.change(screen.getByLabelText("Boyut birimi"), { target: { value: "KB" } });
    await fireEvent.input(screen.getByLabelText(/Hedef azami dosya boyutu/), { target: { value: "5" } });
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));
    expect(screen.getByRole("alert").textContent).toContain("en az 10 KB");

    await fireEvent.click(screen.getByRole("button", { name: "25 MB" }));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByLabelText(/Hedef azami dosya boyutu/).value).toBe("25");
    expect(screen.getByLabelText("Boyut birimi").value).toBe("MB");

    await fireEvent.click(screen.getByRole("button", { name: "5 MB" }));
    expect(screen.getByLabelText(/Hedef azami dosya boyutu/).value).toBe("5");

    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));
    await waitFor(() => expect(onclose).toHaveBeenCalled());
    expect(pdfStateMocks.splitSessionPdfBySize).toHaveBeenCalledWith(
      "session-1",
      4,
      5 * 1024 * 1024,
      "/out",
      false,
    );
  });

  it("supports decimal MB and KB targets and reports normal split success + plugin hook", async () => {
    const { onclose, onsuccess } = await openSplitBySize();
    await fireEvent.input(screen.getByLabelText(/Hedef azami dosya boyutu/), { target: { value: "2.5" } });
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));

    await waitFor(() => expect(onclose).toHaveBeenCalled());
    expect(pdfStateMocks.splitSessionPdfBySize).toHaveBeenCalledWith(
      "session-1",
      4,
      2_621_440,
      "/out",
      false,
    );
    expect(pluginHookMocks.notifyPluginExportCompleted).toHaveBeenCalledWith("pdf", 10);
    expect(onsuccess).toHaveBeenCalledWith("PDF 2 parçaya bölündü ve klasöre kaydedildi.");
  });

  it("reports oversized single pages (1-based) in onsuccess summary", async () => {
    pdfStateMocks.splitSessionPdfBySize.mockResolvedValueOnce({
      outputs: ["/out/doc_sayfa_1-2.pdf", "/out/doc_sayfa_3.pdf", "/out/doc_sayfa_4-5.pdf"],
      parts: [
        { startPage: 0, endPage: 1, byteSize: 4_000_000, exceedsLimit: false, outputPath: "/out/doc_sayfa_1-2.pdf" },
        { startPage: 2, endPage: 2, byteSize: 12_500_000, exceedsLimit: true, outputPath: "/out/doc_sayfa_3.pdf" },
        { startPage: 3, endPage: 4, byteSize: 3_000_000, exceedsLimit: false, outputPath: "/out/doc_sayfa_4-5.pdf" },
      ],
      signaturesInvalidated: false,
    });
    const { onclose, onsuccess } = await openSplitBySize({ maxPages: 5 });
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));

    await waitFor(() => expect(onclose).toHaveBeenCalled());
    expect(pluginHookMocks.notifyPluginExportCompleted).toHaveBeenCalledWith("pdf", 5);
    expect(onsuccess).toHaveBeenCalledWith(
      "PDF 3 parçaya bölündü ve klasöre kaydedildi. Hedef boyutu (10 MB) tek başına aşan sayfa: 3.",
    );
  });

  it("handles overwrite conflict confirmation and decline cleanly", async () => {
    const conflictError = Object.assign(new Error("conflict"), {
      code: "SESSION_JOB_OUTPUT_CONFLICT",
      jobOutcome: {
        status: "failed",
        error: {
          code: "SESSION_JOB_OUTPUT_CONFLICT",
          conflictingNames: ["doc_sayfa_1-5.pdf"],
        },
      },
    });

    // Decline first
    pdfStateMocks.splitSessionPdfBySize.mockRejectedValueOnce(conflictError);
    dialogMocks.ask.mockResolvedValueOnce(false);
    const { onclose, onsuccess } = await openSplitBySize();
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));

    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("mevcut dosyalara dokunulmadı"));
    expect(onclose).not.toHaveBeenCalled();
    expect(onsuccess).not.toHaveBeenCalled();
    expect(pluginHookMocks.notifyPluginExportCompleted).not.toHaveBeenCalled();

    // Confirm on retry
    pdfStateMocks.splitSessionPdfBySize.mockRejectedValueOnce(conflictError);
    dialogMocks.ask.mockResolvedValueOnce(true);
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));

    await waitFor(() => expect(onclose).toHaveBeenCalled());
    expect(pdfStateMocks.splitSessionPdfBySize).toHaveBeenLastCalledWith(
      "session-1",
      4,
      10 * 1024 * 1024,
      "/out",
      true,
    );
    expect(onsuccess).toHaveBeenCalledWith("PDF 2 parçaya bölündü ve klasöre kaydedildi.");
  });

  it("maps SESSION_JOB_INVALID_SPLIT_SIZE backend errors inline", async () => {
    pdfStateMocks.splitSessionPdfBySize.mockRejectedValueOnce(
      Object.assign(new Error("Boyut 10 KB ile 2048 MB arasında olmalıdır."), {
        code: "SESSION_JOB_INVALID_SPLIT_SIZE",
      }),
    );
    const { onclose } = await openSplitBySize();
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));

    await waitFor(() =>
      expect(screen.getByRole("alert").textContent).toBe(
        "Bölme hatası: Geçersiz hedef dosya boyutu. Boyut 10 KB ile 2048 MB arasında olmalıdır.",
      ),
    );
    expect(onclose).not.toHaveBeenCalled();
  });

  it("shows signature note in size mode and appends signature loss to onsuccess", async () => {
    sessionMocks.getSessionFormInfo.mockResolvedValue({ form_type: "AcroForm", signature_count: 2 });
    pdfStateMocks.splitSessionPdfBySize.mockResolvedValueOnce({
      outputs: ["/out/doc_sayfa_1.pdf", "/out/doc_sayfa_2-3.pdf"],
      parts: [
        { startPage: 0, endPage: 0, byteSize: 15_000_000, exceedsLimit: true, outputPath: "/out/doc_sayfa_1.pdf" },
        { startPage: 1, endPage: 2, byteSize: 2_000_000, exceedsLimit: false, outputPath: "/out/doc_sayfa_2-3.pdf" },
      ],
      signaturesInvalidated: true,
    });
    const { onsuccess } = await openSplitBySize({ maxPages: 3 });

    expect(await screen.findByText(/Bölünen dosyalara yalnız sayfalar kopyalanır/)).toBeTruthy();
    await fireEvent.click(screen.getByText("Böl ve Kaydet", { selector: "button" }));

    await waitFor(() =>
      expect(onsuccess).toHaveBeenCalledWith(
        "PDF 2 parçaya bölündü ve klasöre kaydedildi. Hedef boyutu (10 MB) tek başına aşan sayfa: 1. Belgedeki dijital imzalar bölünen dosyalarda geçerli değildir.",
      ),
    );
  });

  it("notes physical page order when pageOrder differs from document order", async () => {
    await openSplitBySize({ maxPages: 3, pageOrder: [2, 0, 1] });
    expect(screen.getByText(/belgenin fiziksel sayfa sırasını kullanır/)).toBeTruthy();
  });
});
