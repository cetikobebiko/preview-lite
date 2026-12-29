import { describe, expect, it, vi } from "vitest";
import { FeatureUnavailableError } from "../../featureActionGuard.js";
import { createOcrActionController } from "./ocrActionController.js";

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

function setup(overrides = {}) {
  const viewer = {
    documentTextContext: "",
    documentTextPageIndex: -1,
    documentTextImageKey: "",
  };
  const context = {
    isPdf: true,
    sessionId: "session-a",
    contentGeneration: 2,
    pageIndex: 3,
    displayPageIndex: 1,
    imagePath: "",
    rotation: 0,
    flipH: false,
    flipV: false,
    fileName: "rapor.pdf",
    viewer,
    ...overrides.context,
  };
  const runOcr = vi.fn(async () => "PDF OCR metni");
  const runImageOcr = vi.fn(async () => "Görsel OCR metni");
  const guard = vi.fn(async (_feature, _runtime, action) => action());
  const reportUnavailable = vi.fn((error) => error instanceof FeatureUnavailableError);
  const onToast = vi.fn();
  const present = vi.fn();
  const controller = createOcrActionController({
    getContext: () => ({ ...context }),
    runOcr,
    runImageOcr,
    guard,
    featureContext: { build: "production", platform: "macos" },
    reportUnavailable,
    onToast,
    present,
    ...overrides,
  });
  return { controller, context, viewer, runOcr, runImageOcr, guard, reportUnavailable, onToast, present };
}

describe("ocrActionController", () => {
  it("runs PDF Vision OCR through session identity and presents display page output", async () => {
    const { controller, viewer, runOcr, runImageOcr, present } = setup();
    await controller.run();

    expect(runOcr).toHaveBeenCalledWith("session-a", 2, 3, { build: "production", platform: "macos" });
    expect(runImageOcr).not.toHaveBeenCalled();
    expect(viewer.documentTextContext).toBe("PDF OCR metni");
    expect(viewer.documentTextPageIndex).toBe(3);
    expect(viewer.documentTextImageKey).toBe("");
    expect(present).toHaveBeenCalledWith(1, "PDF OCR metni", { isPdf: true, fileName: "rapor.pdf" });
  });

  it("runs standalone image Vision OCR with current orientation and caches by image key", async () => {
    const { controller, viewer, runOcr, runImageOcr, present } = setup({
      context: {
        isPdf: false,
        sessionId: null,
        contentGeneration: 0,
        pageIndex: -1,
        displayPageIndex: 0,
        imagePath: "/scans/receipt.png",
        rotation: 90,
        flipH: true,
        flipV: false,
        fileName: "receipt.png",
      },
    });
    await controller.run();

    expect(runOcr).not.toHaveBeenCalled();
    expect(runImageOcr).toHaveBeenCalledWith(
      "/scans/receipt.png",
      { rotation: 90, flipH: true, flipV: false },
      { build: "production", platform: "macos" },
    );
    expect(viewer.documentTextContext).toBe("Görsel OCR metni");
    expect(viewer.documentTextPageIndex).toBe(-1);
    expect(viewer.documentTextImageKey).toBe("/scans/receipt.png\u000090\u00001\u00000");
    expect(present).toHaveBeenCalledWith(null, "Görsel OCR metni", { isPdf: false, fileName: "receipt.png" });
  });

  it("handles empty standalone image OCR result cleanly without polluting context cache", async () => {
    const { controller, viewer, runImageOcr, onToast, present } = setup({
      context: { isPdf: false, sessionId: null, contentGeneration: 0, pageIndex: -1, imagePath: "/scans/blank.png", fileName: "blank.png" },
    });
    runImageOcr.mockResolvedValueOnce("   ");
    await controller.run();

    expect(viewer.documentTextContext).toBe("");
    expect(viewer.documentTextImageKey).toBe("");
    expect(onToast).toHaveBeenCalledWith("Görsel OCR tamamlandı: metin bulunamadı.");
    expect(present).toHaveBeenCalledWith(null, "", { isPdf: false, fileName: "blank.png" });
  });

  it("drops stale standalone image OCR results when switching images or rotating mid-flight", async () => {
    const deferredA = createDeferred();
    const { controller, context, viewer, runImageOcr, present } = setup({
      context: { isPdf: false, sessionId: null, contentGeneration: 0, pageIndex: -1, imagePath: "/scans/a.png", rotation: 0 },
    });
    runImageOcr.mockReturnValueOnce(deferredA.promise);

    const pendingA = controller.run();
    context.imagePath = "/scans/b.png";
    deferredA.resolve("Eski A metni");
    await pendingA;
    expect(viewer.documentTextContext).toBe("");
    expect(present).not.toHaveBeenCalled();

    const deferredRot = createDeferred();
    runImageOcr.mockReturnValueOnce(deferredRot.promise);
    const pendingRot = controller.run();
    context.rotation = 90;
    deferredRot.resolve("Dönmeden önceki metin");
    await pendingRot;
    expect(viewer.documentTextContext).toBe("");
    expect(present).not.toHaveBeenCalled();
  });

  it("reports cleanly when no document or image is open", async () => {
    const { controller, runOcr, runImageOcr, onToast } = setup({
      context: { isPdf: false, sessionId: null, contentGeneration: 0, pageIndex: -1, imagePath: "" },
    });
    await controller.run();

    expect(runOcr).not.toHaveBeenCalled();
    expect(runImageOcr).not.toHaveBeenCalled();
    expect(onToast).toHaveBeenCalledWith("OCR için açık bir PDF sayfası veya görsel gerekir.");
  });

  it("reports platform unavailability cleanly when macos_vision_ocr is blocked", async () => {
    const unavailable = new FeatureUnavailableError("macos_vision_ocr", {
      warning: "Yalnız macOS üzerinde kullanılabilir.",
      reason: "Apple Vision OCR bu platformda kullanılamaz.",
    });
    const { controller, runOcr, runImageOcr, reportUnavailable } = setup({
      guard: vi.fn(async () => { throw unavailable; }),
    });
    await controller.run();

    expect(reportUnavailable).toHaveBeenCalledWith(unavailable);
    expect(runOcr).not.toHaveBeenCalled();
    expect(runImageOcr).not.toHaveBeenCalled();
  });
});
