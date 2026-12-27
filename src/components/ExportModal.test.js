import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";

const dialogMocks = vi.hoisted(() => ({
  ask: vi.fn(),
  open: vi.fn(),
  save: vi.fn(),
}));
const backendMocks = vi.hoisted(() => ({
  exportSessionDocument: vi.fn(),
  exportSessionPagesAsImages: vi.fn(),
  exportSessionTextToFile: vi.fn(),
  printSessionPdf: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);
vi.mock("../services/backend/index.js", () => backendMocks);
const pluginHookMocks = vi.hoisted(() => ({ notifyPluginExportCompleted: vi.fn() }));
vi.mock("../services/app/pluginHookDispatcher.js", () => pluginHookMocks);

import ExportModal from "./ExportModal.svelte";

const conflictError = (names) =>
  Object.assign(new Error("Hedef klasörde aynı adlı dosya zaten var"), {
    code: "SESSION_JOB_OUTPUT_CONFLICT",
    jobOutcome: { status: "failed", error: { code: "SESSION_JOB_OUTPUT_CONFLICT", conflictingNames: names } },
  });

describe("ExportModal image export overwrite confirmation", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    dialogMocks.open.mockResolvedValue("/out");
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
  });

  function renderModal() {
    const onsuccess = vi.fn();
    const onclose = vi.fn();
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 2, onsuccess, onclose } });
    return { onsuccess, onclose };
  }

  it("retries with overwrite after the user confirms the conflicting names", async () => {
    backendMocks.exportSessionPagesAsImages
      .mockRejectedValueOnce(conflictError(["sayfa_1.png"]))
      .mockResolvedValueOnce(["/out/sayfa_1.png", "/out/sayfa_2.png"]);
    dialogMocks.ask.mockResolvedValue(true);
    const { onsuccess, onclose } = renderModal();

    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));

    await waitFor(() => expect(onsuccess).toHaveBeenCalledWith("Görseller başarıyla dışa aktarıldı!"));
    expect(dialogMocks.ask).toHaveBeenCalledWith(expect.stringContaining("• sayfa_1.png"), expect.objectContaining({ okLabel: "Üzerine Yaz" }));
    expect(backendMocks.exportSessionPagesAsImages.mock.calls.map((call) => call.at(-1))).toEqual([false, true]);
    expect(onclose).toHaveBeenCalled();
  });

  it("keeps existing files when the user declines", async () => {
    backendMocks.exportSessionPagesAsImages.mockRejectedValueOnce(conflictError(["sayfa_1.png"]));
    dialogMocks.ask.mockResolvedValue(false);
    const { onsuccess, onclose } = renderModal();

    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));

    await waitFor(() => expect(screen.getByText(/mevcut dosyalara dokunulmadı/)).toBeTruthy());
    expect(backendMocks.exportSessionPagesAsImages).toHaveBeenCalledTimes(1);
    expect(onsuccess).not.toHaveBeenCalled();
    expect(onclose).not.toHaveBeenCalled();
  });
});

describe("ExportModal page range validation", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    dialogMocks.open.mockResolvedValue("/out");
    backendMocks.exportSessionPagesAsImages.mockResolvedValue([]);
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
  });

  async function submitImageExport(text, extraProps = {}) {
    const onsuccess = vi.fn();
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 10, onsuccess, onclose: vi.fn(), ...extraProps } });
    await fireEvent.input(screen.getByLabelText(/Sayfa Aralığı/), { target: { value: text } });
    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));
    return { onsuccess };
  }

  it.each([
    ["5-3", '"5-3" ters aralık'],
    ["1, 11", '"11" sınır dışında'],
    ["0", '"0" sınır dışında'],
    ["2.5", '"2.5" geçersiz'],
    ["1,,2", "2. parça boş"],
  ])("rejects %j instead of silently fixing it", async (text, message) => {
    await submitImageExport(text);

    expect(screen.getByRole("alert").textContent).toContain(message);
    expect(dialogMocks.open).not.toHaveBeenCalled();
    expect(backendMocks.exportSessionPagesAsImages).not.toHaveBeenCalled();
  });

  it("exports sorted unique 0-based pages", async () => {
    const { onsuccess } = await submitImageExport("8-9, 2, 1-3");

    await waitFor(() => expect(onsuccess).toHaveBeenCalled());
    expect(backendMocks.exportSessionPagesAsImages.mock.calls[0][2]).toEqual([0, 1, 2, 7, 8]);
  });

  it("exports every page when the range is blank", async () => {
    const { onsuccess } = await submitImageExport("   ");

    await waitFor(() => expect(onsuccess).toHaveBeenCalled());
    expect(backendMocks.exportSessionPagesAsImages.mock.calls[0][2]).toEqual([0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
  });

  it("maps displayed page numbers through pageOrder", async () => {
    const { onsuccess } = await submitImageExport("1, 3", { maxPages: 3, pageOrder: [2, 0, 1] });

    await waitFor(() => expect(onsuccess).toHaveBeenCalled());
    expect(backendMocks.exportSessionPagesAsImages.mock.calls[0][2]).toEqual([2, 1]);
  });

  it("exports all pages in display order when blank and reordered", async () => {
    const { onsuccess } = await submitImageExport("", { maxPages: 3, pageOrder: [2, 0, 1] });

    await waitFor(() => expect(onsuccess).toHaveBeenCalled());
    expect(backendMocks.exportSessionPagesAsImages.mock.calls[0][2]).toEqual([2, 0, 1]);
  });
});

describe("ExportModal text export", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
  });

  async function submitTextExport() {
    const onsuccess = vi.fn();
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 3, onsuccess } });
    await fireEvent.click(screen.getByText("Metin (StExt)"));
    await fireEvent.input(screen.getByLabelText(/Sayfa Aralığı/), { target: { value: "1, 3" } });
    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));
    return { onsuccess };
  }

  it("hands the chosen path to the backend instead of writing from the webview", async () => {
    dialogMocks.save.mockResolvedValue("/out/notes.md");
    backendMocks.exportSessionTextToFile.mockResolvedValue(null);
    const { onsuccess } = await submitTextExport();

    await waitFor(() => expect(onsuccess).toHaveBeenCalledWith("Metin başarıyla dışa aktarıldı!"));
    expect(backendMocks.exportSessionTextToFile).toHaveBeenCalledWith("session-1", 7, [0, 2], "markdown", "/out/notes.md");
  });

  it("shows the backend error and reports no success when the write is rejected", async () => {
    dialogMocks.save.mockResolvedValue("/out/notes.pdf");
    backendMocks.exportSessionTextToFile.mockRejectedValue(
      Object.assign(new Error("Metin dışa aktarma hedefi .txt veya .md uzantılı olmalı"), { code: "TEXT_EXPORT_TARGET_INVALID" }),
    );
    const { onsuccess } = await submitTextExport();

    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain(".txt veya .md"));
    expect(onsuccess).not.toHaveBeenCalled();
  });

  it("does nothing when the save dialog is cancelled", async () => {
    dialogMocks.save.mockResolvedValue(null);
    const { onsuccess } = await submitTextExport();

    await waitFor(() => expect(dialogMocks.save).toHaveBeenCalled());
    expect(backendMocks.exportSessionTextToFile).not.toHaveBeenCalled();
    expect(onsuccess).not.toHaveBeenCalled();
  });
});

describe("ExportModal document export", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
  });

  it("asks for a file of the chosen format and exports the selected pages", async () => {
    dialogMocks.save.mockResolvedValue("/out/rapor.pptx");
    backendMocks.exportSessionDocument.mockResolvedValue(null);
    const onsuccess = vi.fn();
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 3, onsuccess } });
    await fireEvent.click(screen.getByText("Belge"));
    await fireEvent.change(screen.getByLabelText("Belge Formatı"), { target: { value: "pptx" } });
    await fireEvent.input(screen.getByLabelText(/Sayfa Aralığı/), { target: { value: "2-3" } });
    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));

    await waitFor(() => expect(onsuccess).toHaveBeenCalledWith("Belge başarıyla dışa aktarıldı!"));
    expect(dialogMocks.save).toHaveBeenCalledWith(expect.objectContaining({
      defaultPath: "disa_aktarim.pptx",
      filters: [{ name: "PowerPoint", extensions: ["pptx"] }],
    }));
    expect(backendMocks.exportSessionDocument).toHaveBeenCalledWith("session-1", 7, [1, 2], "pptx", "/out/rapor.pptx");
  });

  it("offers Markdown with headings and tables, named after its extension", async () => {
    dialogMocks.save.mockResolvedValue("/out/rapor.md");
    backendMocks.exportSessionDocument.mockResolvedValue(null);
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 1 } });
    await fireEvent.click(screen.getByText("Belge"));
    await fireEvent.change(screen.getByLabelText("Belge Formatı"), { target: { value: "md" } });
    expect(screen.getByText(/Markdown görselleri içermez/)).toBeTruthy();
    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));

    await waitFor(() => expect(backendMocks.exportSessionDocument).toHaveBeenCalledWith("session-1", 7, [0], "md", "/out/rapor.md"));
    expect(dialogMocks.save).toHaveBeenCalledWith(expect.objectContaining({
      defaultPath: "disa_aktarim.md",
      filters: [{ name: "Markdown", extensions: ["md"] }],
    }));
  });

  it("does nothing when the save dialog is cancelled and shows backend errors", async () => {
    dialogMocks.save.mockResolvedValueOnce(null);
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 1 } });
    await fireEvent.click(screen.getByText("Belge"));
    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));
    await waitFor(() => expect(dialogMocks.save).toHaveBeenCalled());
    expect(backendMocks.exportSessionDocument).not.toHaveBeenCalled();

    dialogMocks.save.mockResolvedValueOnce("/out/a.docx");
    backendMocks.exportSessionDocument.mockRejectedValue(
      Object.assign(new Error("Belgenin metni dışa aktarma sınırını aşıyor"), { code: "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED" }),
    );
    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("Belgenin metni dışa aktarma sınırını aşıyor"));
  });
});

describe("ExportModal print layout", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    backendMocks.printSessionPdf.mockResolvedValue(null);
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
  });

  async function openPrint() {
    const onsuccess = vi.fn();
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 6, onsuccess } });
    await fireEvent.click(screen.getByText("Yazdır", { selector: "[role=group] button" }));
    return { onsuccess };
  }

  async function print() {
    await fireEvent.click(screen.getByText("Yazdır", { selector: "button:not([aria-pressed])" }));
  }

  it("prints the pages as they are by default", async () => {
    const { onsuccess } = await openPrint();
    expect(screen.queryByLabelText("Kağıt")).toBeNull();
    await print();
    await waitFor(() => expect(onsuccess).toHaveBeenCalledWith("Yazdırma işlemi başlatıldı!"));
    expect(backendMocks.printSessionPdf).toHaveBeenCalledWith("session-1", 7, null, null);
  });

  it("sends a booklet without an orientation choice", async () => {
    await openPrint();
    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "booklet" } });
    expect(screen.queryByLabelText("Yön")).toBeNull();
    await fireEvent.change(screen.getByLabelText("Kağıt"), { target: { value: "A3" } });
    await fireEvent.change(screen.getByLabelText("Yüzler"), { target: { value: "front" } });
    await print();
    await waitFor(() => expect(backendMocks.printSessionPdf).toHaveBeenCalled());
    expect(backendMocks.printSessionPdf).toHaveBeenCalledWith("session-1", 7, null, {
      paper: "A3",
      orientation: "auto",
      mode: { kind: "booklet", sides: "front", rightBinding: false },
    });
  });

  it("sends pages per sheet and posters with their options", async () => {
    await openPrint();
    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "multiple" } });
    await fireEvent.change(screen.getByLabelText("Tabaka başına sayfa"), { target: { value: "4" } });
    await fireEvent.change(screen.getByLabelText("Yön"), { target: { value: "landscape" } });
    await fireEvent.input(screen.getByLabelText(/Sayfa Aralığı/), { target: { value: "2-3" } });
    await print();
    await waitFor(() => expect(backendMocks.printSessionPdf).toHaveBeenCalledTimes(1));
    expect(backendMocks.printSessionPdf).toHaveBeenLastCalledWith("session-1", 7, [1, 2], {
      paper: "A4",
      orientation: "landscape",
      mode: { kind: "multiple", perSheet: 4, order: "horizontal", border: false },
    });
  });

  it("converts the poster overlap from millimetres to points", async () => {
    await openPrint();
    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "poster" } });
    await fireEvent.input(screen.getByLabelText("Bindirme (mm)"), { target: { value: "25.4" } });
    await print();
    await waitFor(() => expect(backendMocks.printSessionPdf).toHaveBeenCalled());
    const layout = backendMocks.printSessionPdf.mock.calls[0][3];
    expect(layout.mode).toEqual({ kind: "poster", percent: 200, overlapPoints: 72, cutMarks: true });
  });

  it("sends duplex option when chosen for non-booklet, non-label layouts and hides it for booklet/labels", async () => {
    await openPrint();
    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "fit" } });
    await fireEvent.change(screen.getByLabelText("Çift yüz"), { target: { value: "long_edge" } });
    await print();
    await waitFor(() => expect(backendMocks.printSessionPdf).toHaveBeenCalledTimes(1));
    expect(backendMocks.printSessionPdf).toHaveBeenLastCalledWith("session-1", 7, null, {
      paper: "A4",
      orientation: "auto",
      duplex: "long_edge",
      mode: { kind: "fit" },
    });

    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "booklet" } });
    expect(screen.queryByLabelText("Çift yüz")).toBeNull();
    expect(screen.getByText(/macOS, Linux ve Windows'ta kısa kenardan çift taraflı/)).toBeTruthy();

    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "labels" } });
    expect(screen.queryByLabelText("Çift yüz")).toBeNull();
  });

  it("renders Labels layout with default A4 2x7 preset, live summary, and exact wire payload", async () => {
    await openPrint();
    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "labels" } });

    const summary = screen.getByTestId("label-layout-summary");
    expect(summary.textContent).toContain("99,1 × 38,1 mm");
    expect(summary.textContent).toContain("Tabakada 14 etiket");
    expect(summary.textContent).toContain("Tahmini 1 tabaka");

    await print();
    await waitFor(() => expect(backendMocks.printSessionPdf).toHaveBeenCalledTimes(1));
    const [sid, gen, range, layout] = backendMocks.printSessionPdf.mock.calls[0];
    expect(sid).toBe("session-1");
    expect(gen).toBe(7);
    expect(range).toBeNull();
    expect(layout.paper).toBe("A4");
    expect(layout.orientation).toBe("portrait");
    expect(layout.duplex).toBeUndefined();
    expect(layout.mode.kind).toBe("labels");
    expect(layout.mode.columns).toBe(2);
    expect(layout.mode.rows).toBe(7);
    expect(layout.mode.marginTopPoints).toBeCloseTo((15.15 * 72) / 25.4, 5);
    expect(layout.mode.marginBottomPoints).toBeCloseTo((15.15 * 72) / 25.4, 5);
    expect(layout.mode.marginLeftPoints).toBeCloseTo((4.65 * 72) / 25.4, 5);
    expect(layout.mode.marginRightPoints).toBeCloseTo((4.65 * 72) / 25.4, 5);
    expect(layout.mode.horizontalGapPoints).toBeCloseTo((2.5 * 72) / 25.4, 5);
    expect(layout.mode.verticalGapPoints).toBe(0);
    expect(layout.mode.order).toBe("horizontal");
    expect(layout.mode.fill).toBe("per_page");
    expect(layout.mode.startPosition).toBe(1);
    expect(layout.mode.border).toBe(false);
    expect(layout.mode.autoRotate).toBe(true);
  });

  it("applies label presets and supports custom repeat_sheet, startPosition, border, and autoRotate", async () => {
    await openPrint();
    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "labels" } });
    await fireEvent.change(screen.getByLabelText("Etiket Şablonu"), { target: { value: "shipping_4x6" } });
    expect(screen.getByLabelText("Kağıt").value).toBe("4 x 6 in label (101.6 x 152.4 mm)");
    expect(screen.getByTestId("label-layout-summary").textContent).toContain("101,6 × 152,4 mm");
    expect(screen.getByTestId("label-layout-summary").textContent).toContain("Tahmini 6 tabaka");

    await fireEvent.change(screen.getByLabelText("Etiket Şablonu"), { target: { value: "letter_3x10" } });
    expect(screen.getByLabelText("Kağıt").value).toBe("US Letter");
    expect(screen.getByTestId("label-layout-summary").textContent).toContain("Tabakada 30 etiket");

    await fireEvent.input(screen.getByLabelText("Sütun (1–20)"), { target: { value: "2" } });
    expect(screen.getByLabelText("Etiket Şablonu").value).toBe("custom");
    await fireEvent.change(screen.getByLabelText("Doldurma modu"), { target: { value: "repeat_sheet" } });
    await fireEvent.change(screen.getByLabelText("Etiket sırası"), { target: { value: "vertical_reversed" } });
    await fireEvent.input(screen.getByLabelText(/Başlangıç konumu/), { target: { value: "4" } });
    await fireEvent.click(screen.getByLabelText("Etiket kenarlığı çiz"));
    await fireEvent.click(screen.getByLabelText("Etikete sığdırmak için döndür"));
    await fireEvent.input(screen.getByLabelText(/Sayfa Aralığı/), { target: { value: "1-2" } });

    expect(screen.getByTestId("label-layout-summary").textContent).toContain("İlk tabakada 4. konumdan başlar");
    expect(screen.getByTestId("label-layout-summary").textContent).toContain("Tahmini 2 tabaka");

    await print();
    await waitFor(() => expect(backendMocks.printSessionPdf).toHaveBeenCalledTimes(1));
    const [, , range, layout] = backendMocks.printSessionPdf.mock.calls[0];
    expect(range).toEqual([0, 1]);
    expect(layout.paper).toBe("US Letter");
    expect(layout.mode).toMatchObject({
      kind: "labels",
      columns: 2,
      rows: 10,
      order: "vertical_reversed",
      fill: "repeat_sheet",
      startPosition: 4,
      border: true,
      autoRotate: false,
    });
  });

  it.each([
    ["columns above max", "Sütun (1–20)", "21", "1 ile 20 arasında"],
    ["rows above max", "Satır (1–40)", "41", "1 ile 40 arasında"],
    ["negative margin", "Üst (mm)", "-1", "0 veya daha büyük"],
    ["start position above cell count", /Başlangıç konumu/, "15", "1 ile 14 arasında"],
    ["cell smaller than 12 pt", "Sol (mm)", "200", "en az 4,2 mm"],
  ])("blocks invalid label layout before IPC: %s", async (_name, label, value, expectedError) => {
    await openPrint();
    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "labels" } });
    await fireEvent.input(screen.getByLabelText(label), { target: { value } });

    expect(screen.getByTestId("label-layout-error").textContent).toContain(expectedError);
    await print();
    expect(screen.getByRole("alert").textContent).toContain(expectedError);
    expect(backendMocks.printSessionPdf).not.toHaveBeenCalled();
  });

  it("blocks label grid exceeding 256 cells per sheet", async () => {
    await openPrint();
    await fireEvent.change(screen.getByLabelText("Sayfa Düzeni"), { target: { value: "labels" } });
    await fireEvent.input(screen.getByLabelText("Sütun (1–20)"), { target: { value: "16" } });
    await fireEvent.input(screen.getByLabelText("Satır (1–40)"), { target: { value: "17" } });

    expect(screen.getByTestId("label-layout-error").textContent).toContain("en fazla 256");
    await print();
    expect(screen.getByRole("alert").textContent).toContain("en fazla 256");
    expect(backendMocks.printSessionPdf).not.toHaveBeenCalled();
  });
});

describe("ExportModal plugin on_export_complete", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
  });

  afterEach(() => {
    Element.prototype.animate = originalAnimate;
  });

  async function exportAs(tab, select, value, range = "1-2") {
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 3, onsuccess: vi.fn(), onclose: vi.fn() } });
    await fireEvent.click(screen.getByText(tab));
    if (select) await fireEvent.change(screen.getByLabelText(select), { target: { value } });
    await fireEvent.input(screen.getByLabelText(/Sayfa Aralığı/), { target: { value: range } });
    await fireEvent.click(screen.getByText("Dışa Aktar", { selector: "button" }));
  }

  it.each(["docx", "pptx", "html", "rtf", "md"])("reports a %s document export with its page count", async (format) => {
    dialogMocks.save.mockResolvedValue(`/out/x.${format}`);
    backendMocks.exportSessionDocument.mockResolvedValue(null);
    await exportAs("Belge", "Belge Formatı", format);
    await waitFor(() => expect(pluginHookMocks.notifyPluginExportCompleted).toHaveBeenCalledWith(format, 2));
  });

  it("reports text exports as md or txt", async () => {
    dialogMocks.save.mockResolvedValue("/out/x.md");
    backendMocks.exportSessionTextToFile.mockResolvedValue(null);
    await exportAs("Metin (StExt)", null, null, "1");
    await waitFor(() => expect(pluginHookMocks.notifyPluginExportCompleted).toHaveBeenCalledWith("md", 1));
  });

  it("reports image exports with the chosen image format", async () => {
    dialogMocks.open.mockResolvedValue("/out");
    backendMocks.exportSessionPagesAsImages.mockResolvedValue(null);
    await exportAs("Resim (Görsel)", "Format", "jpeg", "1-3");
    await waitFor(() => expect(pluginHookMocks.notifyPluginExportCompleted).toHaveBeenCalledWith("jpeg", 3));
  });

  it("does not report a failed or cancelled export, nor printing", async () => {
    dialogMocks.save.mockResolvedValueOnce(null);
    await exportAs("Belge", "Belge Formatı", "docx");
    await waitFor(() => expect(dialogMocks.save).toHaveBeenCalled());
    cleanup();
    dialogMocks.save.mockResolvedValue("/out/x.docx");
    backendMocks.exportSessionDocument.mockRejectedValue(new Error("disk dolu"));
    await exportAs("Belge", "Belge Formatı", "docx");
    await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());
    cleanup();
    backendMocks.printSessionPdf.mockResolvedValue(null);
    render(ExportModal, { props: { sessionId: "session-1", contentGeneration: 7, maxPages: 3, onsuccess: vi.fn(), onclose: vi.fn() } });
    await fireEvent.click(screen.getByText("Yazdır", { selector: "[role=group] button" }));
    await fireEvent.click(screen.getByText("Yazdır", { selector: "button:not([aria-pressed])" }));
    await waitFor(() => expect(backendMocks.printSessionPdf).toHaveBeenCalled());
    expect(pluginHookMocks.notifyPluginExportCompleted).not.toHaveBeenCalled();
  });
});
