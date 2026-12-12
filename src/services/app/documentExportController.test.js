import { describe, expect, it, vi } from "vitest";
import { createDocumentExportController } from "./documentExportController.js";

function setup(overrides = {}) {
  const context = { isPdf: true, sessionId: "session-a", contentGeneration: 5, imagePath: "", pageIndex: 1, displayPageIndex: 1, pageOrder: [0, 1, 2], fileName: "report.pdf", rotation: 0, flipH: false, flipV: false };
  const extractPages = vi.fn(async () => undefined);
  const controller = createDocumentExportController({
    getContext: () => ({ ...context }), saveFile: vi.fn(async () => "/tmp/out.pdf"), requestInput: vi.fn(async () => "1-2, 3"),
    exportPage: vi.fn(async () => undefined), extractPages, convertImage: vi.fn(async () => undefined),
    onToast: vi.fn(), onError: vi.fn(), ...overrides,
  });
  return { controller, context, extractPages };
}

describe("documentExportController", () => {
  it("parses a split request and exports the captured PDF page indices", async () => {
    const { controller, extractPages } = setup();
    await controller.splitPdf();
    expect(extractPages).toHaveBeenCalledWith("session-a", 5, [0, 1, 2], "/tmp/out.pdf");
  });

  it("does not report a stale page-export completion", async () => {
    const context = { isPdf: true, sessionId: "session-a", contentGeneration: 5, imagePath: "", pageIndex: 1, displayPageIndex: 1, pageOrder: [0, 1], fileName: "report.pdf", rotation: 0, flipH: false, flipV: false };
    const onToast = vi.fn();
    const controller = createDocumentExportController({
      getContext: () => ({ ...context }), saveFile: vi.fn(async () => "/tmp/page.png"), requestInput: vi.fn(),
      exportPage: vi.fn(async () => { context.contentGeneration += 1; }), extractPages: vi.fn(), convertImage: vi.fn(),
      onToast, onError: vi.fn(),
    });
    await controller.exportCurrentPageImage();
    expect(onToast).not.toHaveBeenCalled();
  });

  it("exports the physical page while labelling it with its displayed number", async () => {
    const exportPage = vi.fn(async () => undefined);
    const saveFile = vi.fn(async () => "/tmp/page.png");
    const onToast = vi.fn();
    const { controller, context } = setup({ exportPage, saveFile, onToast });
    context.pageIndex = 2;
    context.displayPageIndex = 0;
    await controller.exportCurrentPageImage();
    expect(saveFile).toHaveBeenCalledWith(expect.objectContaining({
      defaultPath: "report_sayfa_1.png",
      filters: [
        { name: "PNG Görsel (*.png)", extensions: ["png"] },
        { name: "JPEG Görsel (*.jpg, *.jpeg)", extensions: ["jpg", "jpeg"] },
      ],
    }));
    expect(exportPage).toHaveBeenCalledWith("session-a", 5, 2, "/tmp/page.png", "png");
    expect(onToast).toHaveBeenCalledWith("Sayfa 1 PNG olarak aktarıldı!");
  });

  it("normalizes .jpg and .jpeg extensions to jpeg before invoking exportPage", async () => {
    const exportPage = vi.fn(async () => undefined);
    const onToast = vi.fn();
    const onExportComplete = vi.fn();
    const saveFile = vi
      .fn()
      .mockResolvedValueOnce("/tmp/page.jpg")
      .mockResolvedValueOnce("/tmp/page.JPEG");
    const { controller } = setup({ exportPage, saveFile, onToast, onExportComplete });

    await controller.exportCurrentPageImage();
    expect(exportPage).toHaveBeenNthCalledWith(1, "session-a", 5, 1, "/tmp/page.jpg", "jpeg");
    expect(onExportComplete).toHaveBeenNthCalledWith(1, "jpeg", 1);
    expect(onToast).toHaveBeenNthCalledWith(1, "Sayfa 2 JPEG olarak aktarıldı!");

    await controller.exportCurrentPageImage();
    expect(exportPage).toHaveBeenNthCalledWith(2, "session-a", 5, 1, "/tmp/page.JPEG", "jpeg");
    expect(onExportComplete).toHaveBeenNthCalledWith(2, "jpeg", 1);
    expect(onToast).toHaveBeenNthCalledWith(2, "Sayfa 2 JPEG olarak aktarıldı!");
  });

  it.each(["/tmp/page.svg", "/tmp/page.webp"])("rejects unsupported page image format %s without invoking backend", async (savePath) => {
    const exportPage = vi.fn(async () => undefined);
    const onToast = vi.fn();
    const onExportComplete = vi.fn();
    const saveFile = vi.fn(async () => savePath);
    const { controller } = setup({ exportPage, saveFile, onToast, onExportComplete });

    await controller.exportCurrentPageImage();
    expect(exportPage).not.toHaveBeenCalled();
    expect(onExportComplete).not.toHaveBeenCalled();
    expect(onToast).toHaveBeenCalledWith(expect.stringContaining("Desteklenmeyen görsel formatı"));
  });

  it("maps typed (displayed) page numbers to physical pages when splitting", async () => {
    const extractPages = vi.fn(async () => undefined);
    const { controller, context } = setup({ extractPages, requestInput: vi.fn(async () => "1, 3") });
    context.pageOrder = [2, 0, 1];
    await controller.splitPdf();
    expect(extractPages).toHaveBeenCalledWith("session-a", 5, [2, 1], "/tmp/out.pdf");
  });

  it("keeps the typed order when extracting", async () => {
    const extractPages = vi.fn(async () => undefined);
    const { controller } = setup({ extractPages, requestInput: vi.fn(async () => "3, 1-2") });
    await controller.splitPdf();
    expect(extractPages).toHaveBeenCalledWith("session-a", 5, [2, 0, 1], "/tmp/out.pdf");
  });

  it.each([
    ["5", '"5" sınır dışında'],
    ["0", '"0" sınır dışında'],
    ["3-1", '"3-1" ters aralık'],
    ["1-2-3", '"1-2-3" geçersiz'],
    ["2.5", '"2.5" geçersiz'],
    ["1,,2", "2. parça boş"],
    ["1-2, 2", '"2" sayfa 2 tekrar ediyor'],
  ])("rejects %j with the offending part instead of dropping it", async (input, message) => {
    const extractPages = vi.fn(async () => undefined);
    const saveFile = vi.fn(async () => "/tmp/out.pdf");
    const onToast = vi.fn();
    const { controller } = setup({ extractPages, saveFile, onToast, requestInput: vi.fn(async () => input) });
    await controller.splitPdf();
    expect(onToast).toHaveBeenCalledWith(expect.stringContaining(message));
    expect(saveFile).not.toHaveBeenCalled();
    expect(extractPages).not.toHaveBeenCalled();
  });
});

describe("documentExportController plugin on_export_complete", () => {
  it("reports page image, PDF structure and split exports with format and page count", async () => {
    const onExportComplete = vi.fn();
    const saveFile = vi.fn(async () => "/tmp/page.jpg");
    const { controller } = setup({ onExportComplete, saveFile });
    await controller.exportCurrentPageImage();
    expect(onExportComplete).toHaveBeenLastCalledWith("jpeg", 1);
    saveFile.mockResolvedValue("/tmp/out.pdf");
    await controller.exportPdfStructure();
    expect(onExportComplete).toHaveBeenLastCalledWith("pdf", 3);
    await controller.splitPdf();
    expect(onExportComplete).toHaveBeenLastCalledWith("pdf", 3);
  });

  it("does not report a failed or cancelled export", async () => {
    const onExportComplete = vi.fn();
    const { controller } = setup({ onExportComplete, extractPages: vi.fn(async () => { throw new Error("disk"); }) });
    await controller.splitPdf();
    await controller.exportPdfStructure();
    const cancelled = setup({ onExportComplete, saveFile: vi.fn(async () => null) }).controller;
    await cancelled.exportCurrentPageImage();
    expect(onExportComplete).not.toHaveBeenCalled();
  });
});
