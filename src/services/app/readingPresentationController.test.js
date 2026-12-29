import { describe, expect, it, vi } from "vitest";
import { FeatureUnavailableError } from "../../featureActionGuard.js";
import { createReadingPresentationController } from "./readingPresentationController.js";

function setup(overrides = {}) {
  const viewer = {
    documentTextContext: "",
    documentTextPageIndex: -1,
    documentTextImageKey: "",
    bionicText: "",
    bionicSource: null,
  };
  const ui = { isBionicModalOpen: false };
  // Physical page 4 is shown at display position 1.
  const context = {
    isPdf: true,
    sessionId: "session-a",
    contentGeneration: 2,
    pageIndex: 4,
    displayPageIndex: 1,
    imagePath: "",
    rotation: 0,
    flipH: false,
    flipV: false,
    viewer,
    ui,
    ...overrides.context,
  };
  const extractText = vi.fn(async () => "\n--- Sayfa 5 ---\n\nSayfanın PDF metni");
  const performOcr = vi.fn(async () => "OCR metni");
  const performImageOcr = vi.fn(async () => "Görsel OCR metni");
  const onToast = vi.fn();
  const reportUnavailable = vi.fn((error) => {
    if (!(error instanceof FeatureUnavailableError)) return false;
    onToast(error.presentation?.warning || error.message);
    return true;
  });
  const controller = createReadingPresentationController({
    getContext: () => ({ ...context }),
    extractText,
    performOcr,
    performImageOcr,
    featureContext: {},
    reportUnavailable,
    onToast,
    ...overrides,
  });
  return { controller, context, viewer, ui, extractText, performOcr, performImageOcr, onToast, reportUnavailable };
}

describe("readingPresentationController", () => {
  it("shows the current physical page's PDF text and labels it as that single page", async () => {
    const { controller, viewer, ui, extractText, performOcr } = setup();
    await controller.openBionicReading();
    expect(extractText).toHaveBeenCalledWith("session-a", 2, [4], "text");
    expect(performOcr).not.toHaveBeenCalled();
    expect(viewer.bionicText).toBe("Sayfanın PDF metni");
    expect(viewer.bionicSource).toEqual({ pageNumber: 2, method: "pdf" });
    expect(ui.isBionicModalOpen).toBe(true);
  });

  it("does not reuse OCR text recognized from another page", async () => {
    const { controller, viewer, extractText, performOcr } = setup();
    extractText.mockResolvedValue("\n--- Sayfa 5 ---\n\n  ");
    viewer.documentTextContext = "Sayfa 1'in OCR metni";
    viewer.documentTextPageIndex = 0;
    await controller.openBionicReading();
    expect(performOcr).toHaveBeenCalledWith("session-a", 2, 4, {});
    expect(viewer.bionicText).toBe("OCR metni");
    expect(viewer.bionicSource).toEqual({ pageNumber: 2, method: "ocr" });
  });

  it("reuses OCR text already recognized from the same scanned page", async () => {
    const { controller, viewer, extractText, performOcr } = setup();
    extractText.mockResolvedValue("");
    viewer.documentTextContext = "Bu sayfanın OCR metni";
    viewer.documentTextPageIndex = 4;
    await controller.openBionicReading();
    expect(performOcr).not.toHaveBeenCalled();
    expect(viewer.bionicText).toBe("Bu sayfanın OCR metni");
  });

  it("does not open the modal when the text belongs to an older generation", async () => {
    const { controller, context, viewer, ui, extractText } = setup();
    extractText.mockImplementationOnce(async () => { context.contentGeneration += 1; return "Eski metin"; });
    await controller.openBionicReading();
    expect(viewer.bionicText).toBe("");
    expect(ui.isBionicModalOpen).toBe(false);
  });

  it("runs standalone image Vision OCR, reuses cache for same orientation, and re-runs on rotation", async () => {
    const { controller, context, viewer, ui, extractText, performOcr, performImageOcr } = setup({
      context: { isPdf: false, sessionId: null, contentGeneration: 0, pageIndex: -1, imagePath: "/scans/page.png", rotation: 90, flipH: false, flipV: true },
    });

    await controller.openBionicReading();
    expect(extractText).not.toHaveBeenCalled();
    expect(performOcr).not.toHaveBeenCalled();
    expect(performImageOcr).toHaveBeenCalledWith("/scans/page.png", { rotation: 90, flipH: false, flipV: true }, {});
    expect(viewer.bionicText).toBe("Görsel OCR metni");
    expect(viewer.bionicSource).toEqual({ pageNumber: null, scope: "image", method: "ocr" });
    expect(ui.isBionicModalOpen).toBe(true);

    // Same orientation reuses cached OCR text.
    ui.isBionicModalOpen = false;
    await controller.openBionicReading();
    expect(performImageOcr).toHaveBeenCalledTimes(1);
    expect(ui.isBionicModalOpen).toBe(true);

    // Rotating the image invalidates the image key and re-runs Vision OCR.
    context.rotation = 180;
    performImageOcr.mockResolvedValueOnce("Döndürülmüş metin");
    await controller.openBionicReading();
    expect(performImageOcr).toHaveBeenCalledTimes(2);
    expect(viewer.bionicText).toBe("Döndürülmüş metin");
  });

  it("drops stale standalone image results when another image opens mid-flight", async () => {
    const { controller, context, viewer, ui, performImageOcr } = setup({
      context: { isPdf: false, sessionId: null, contentGeneration: 0, pageIndex: -1, imagePath: "/scans/a.png" },
    });
    performImageOcr.mockImplementationOnce(async () => {
      context.imagePath = "/scans/b.png";
      return "Eski görsel metni";
    });
    await controller.openBionicReading();
    expect(viewer.bionicText).toBe("");
    expect(ui.isBionicModalOpen).toBe(false);
  });

  it("reports non-macOS platform unavailability cleanly for standalone images and refuses when no document is open", async () => {
    const unavailable = new FeatureUnavailableError("macos_vision_ocr", {
      warning: "Yalnız macOS üzerinde kullanılabilir.",
      reason: "Apple Vision OCR bu platformda kullanılamaz.",
    });
    const { controller, context, performImageOcr, ui, onToast, reportUnavailable } = setup({
      context: { isPdf: false, sessionId: null, contentGeneration: 0, pageIndex: -1, imagePath: "/scans/a.png" },
    });
    performImageOcr.mockRejectedValueOnce(unavailable);
    await controller.openBionicReading();
    expect(reportUnavailable).toHaveBeenCalledWith(unavailable);
    expect(onToast).toHaveBeenLastCalledWith("Yalnız macOS üzerinde kullanılabilir.");
    expect(ui.isBionicModalOpen).toBe(false);

    context.imagePath = "";
    await controller.openBionicReading();
    expect(onToast).toHaveBeenLastCalledWith("Biyonik okuma için açık bir PDF sayfası veya görsel gerekir.");
  });
});
