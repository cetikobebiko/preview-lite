import { describe, expect, it, vi } from "vitest";
import { FeatureUnavailableError } from "../../featureActionGuard.js";
import { createInitialBionicReadingState } from "../../stores/viewerState.svelte.js";
import { createReadingPresentationController } from "./readingPresentationController.js";

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function setup(overrides = {}) {
  const viewer = {
    documentTextContext: "",
    documentTextPageIndex: -1,
    documentTextImageKey: "",
    bionicText: "",
    bionicSource: null,
    bionicReading: createInitialBionicReadingState(),
    pageOrder: [],
    pageLabels: [],
    ...overrides.viewer,
  };
  const ui = {
    isBionicModalOpen: false,
    closeModal: vi.fn((id) => {
      if (id === "bionic") ui.isBionicModalOpen = false;
    }),
    ...overrides.ui,
  };
  // Physical page 4 is shown at display position 1.
  const context = {
    isPdf: true,
    sessionId: "session-a",
    contentGeneration: 2,
    pageIndex: 4,
    displayPageIndex: 1,
    pageOrder: [],
    pageLabels: [],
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
  const onJumpToPage = vi.fn();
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
    onJumpToPage,
    onToast,
    ...overrides,
  });
  return {
    controller,
    context,
    viewer,
    ui,
    extractText,
    performOcr,
    performImageOcr,
    onToast,
    onJumpToPage,
    reportUnavailable,
  };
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
    extractText.mockImplementationOnce(async () => {
      context.contentGeneration += 1;
      return "Eski metin";
    });
    await controller.openBionicReading();
    expect(viewer.bionicText).toBe("");
    expect(ui.isBionicModalOpen).toBe(false);
  });

  it("runs standalone image Vision OCR, reuses cache for same orientation, and re-runs on rotation", async () => {
    const { controller, context, viewer, ui, extractText, performOcr, performImageOcr } = setup({
      context: {
        isPdf: false,
        sessionId: null,
        contentGeneration: 0,
        pageIndex: -1,
        imagePath: "/scans/page.png",
        rotation: 90,
        flipH: false,
        flipV: true,
      },
    });

    await controller.openBionicReading();
    expect(extractText).not.toHaveBeenCalled();
    expect(performOcr).not.toHaveBeenCalled();
    expect(performImageOcr).toHaveBeenCalledWith(
      "/scans/page.png",
      { rotation: 90, flipH: false, flipV: true },
      {},
    );
    expect(viewer.bionicText).toBe("Görsel OCR metni");
    expect(viewer.bionicSource).toEqual({ pageNumber: null, scope: "image", method: "ocr" });
    expect(viewer.bionicReading.mode).toBe("image");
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

  it("loads whole-document PDF text in bounded chunks respecting reordered pageOrder and pageLabels", async () => {
    const cancelSpy = vi.fn();
    const pageTexts = {
      0: "Fiziksel 0 metni",
      1: "   ", // scanned/empty
      2: "Fiziksel 2 metni",
      3: "Fiziksel 3 metni",
      4: "Fiziksel 4 metni",
    };
    const extractPagesText = vi.fn((_sid, _gen, pages) => ({
      jobId: `job-${pages.join("-")}`,
      cancel: cancelSpy,
      promise: Promise.resolve({
        totalPageCount: 5,
        pages: pages.map((pageIndex) => ({ pageIndex, text: pageTexts[pageIndex] })),
      }),
    }));

    const { controller, viewer } = setup({
      extractPagesText,
      chunkSize: 2,
      context: {
        pageOrder: [2, 0, 1, 4, 3],
        pageLabels: ["A", "B", "i", "D", "E"],
        displayPageIndex: 0,
        pageIndex: 2,
      },
    });
    viewer.documentTextContext = "Önbellekteki OCR";
    viewer.documentTextPageIndex = 1;

    await controller.openBionicReading();
    expect(extractPagesText).toHaveBeenLastCalledWith("session-a", 2, [2]);
    expect(viewer.bionicReading.pages).toHaveLength(1);
    expect(viewer.bionicReading.pages[0]).toMatchObject({
      displayPageIndex: 0,
      pageNumber: 1,
      physicalPageIndex: 2,
      pageLabel: "i",
      text: "Fiziksel 2 metni",
      method: "pdf",
    });

    // Switch to whole-document mode: loads first chunk of 2 display pages -> physical [2, 0].
    await controller.setScope("all");
    expect(extractPagesText).toHaveBeenLastCalledWith("session-a", 2, [2, 0]);
    expect(viewer.bionicReading.mode).toBe("all");
    expect(viewer.bionicReading.loadedCount).toBe(2);
    expect(viewer.bionicReading.hasMore).toBe(true);
    expect(viewer.bionicReading.pages.map((p) => p.physicalPageIndex)).toEqual([2, 0]);

    // Load second chunk: display [2, 3] -> physical [1, 4]; physical 1 reuses cached OCR.
    await controller.loadMorePages();
    expect(extractPagesText).toHaveBeenLastCalledWith("session-a", 2, [1, 4]);
    expect(viewer.bionicReading.loadedCount).toBe(4);
    expect(viewer.bionicReading.hasMore).toBe(true);
    expect(viewer.bionicReading.pages[2]).toMatchObject({
      pageNumber: 3,
      physicalPageIndex: 1,
      pageLabel: "B",
      text: "Önbellekteki OCR",
      method: "ocr",
    });

    // Load final chunk: display [4] -> physical [3].
    await controller.loadMorePages();
    expect(extractPagesText).toHaveBeenLastCalledWith("session-a", 2, [3]);
    expect(viewer.bionicReading.loadedCount).toBe(5);
    expect(viewer.bionicReading.hasMore).toBe(false);
  });

  it("validates custom page ranges and loads valid ranges via extractPagesText", async () => {
    const extractPagesText = vi.fn((_sid, _gen, pages) => ({
      jobId: "job-range",
      cancel: vi.fn(),
      promise: Promise.resolve({
        totalPageCount: 6,
        pages: pages.map((pageIndex) => ({ pageIndex, text: `Sayfa fiziksel ${pageIndex}` })),
      }),
    }));
    const { controller, viewer } = setup({
      extractPagesText,
      chunkSize: 2,
      context: {
        pageOrder: [0, 1, 2, 3, 4, 5],
        displayPageIndex: 0,
        pageIndex: 0,
      },
    });

    await controller.setScope("range");
    const invalid = await controller.applyPageRange("5-2");
    expect(invalid.ok).toBe(false);
    expect(viewer.bionicReading.rangeError).toContain("ters aralık");
    expect(extractPagesText).not.toHaveBeenCalled();

    const outOfBounds = await controller.applyPageRange("1, 99");
    expect(outOfBounds.ok).toBe(false);
    expect(viewer.bionicReading.rangeError).toContain("sınır dışında");
    expect(extractPagesText).not.toHaveBeenCalled();

    const valid = await controller.applyPageRange("1-2, 5");
    expect(valid.ok).toBe(true);
    expect(extractPagesText).toHaveBeenCalledWith("session-a", 2, [0, 1]);
    expect(viewer.bionicReading.targetDisplayPages).toEqual([0, 1, 4]);
    expect(viewer.bionicReading.loadedCount).toBe(2);
    expect(viewer.bionicReading.hasMore).toBe(true);

    await controller.loadMorePages();
    expect(extractPagesText).toHaveBeenLastCalledWith("session-a", 2, [4]);
    expect(viewer.bionicReading.loadedCount).toBe(3);
    expect(viewer.bionicReading.hasMore).toBe(false);
  });

  it("opens PDF scanned page gracefully when Vision OCR is unavailable (non-macOS) and supports explicit per-page OCR", async () => {
    const extractPagesText = vi.fn((_sid, _gen, pages) => ({
      jobId: "job-empty",
      cancel: vi.fn(),
      promise: Promise.resolve({
        totalPageCount: 2,
        pages: pages.map((pageIndex) => ({ pageIndex, text: "" })),
      }),
    }));
    const { controller, viewer, ui, performOcr } = setup({
      extractPagesText,
      isOcrAvailable: () => false,
      context: { pageOrder: [0, 1], displayPageIndex: 0, pageIndex: 0 },
    });

    await controller.openBionicReading();
    expect(performOcr).not.toHaveBeenCalled();
    expect(ui.isBionicModalOpen).toBe(true);
    expect(viewer.bionicReading.pages[0]).toMatchObject({
      pageNumber: 1,
      text: "",
      method: "empty",
    });

    // Explicit per-page OCR button updates that page entry and caches text.
    performOcr.mockResolvedValueOnce("Elle OCR sonucu");
    await controller.runPageOcr(0);
    expect(performOcr).toHaveBeenCalledWith("session-a", 2, 0, {});
    expect(viewer.bionicReading.pages[0]).toMatchObject({
      text: "Elle OCR sonucu",
      method: "ocr",
      ocrLoading: false,
    });
    expect(viewer.documentTextContext).toBe("Elle OCR sonucu");
    expect(viewer.documentTextPageIndex).toBe(0);
  });

  it("cancels in-flight backend extraction on close, scope switch, document switch, and generation change without spurious errors", async () => {
    const firstJob = deferred();
    const cancelFirst = vi.fn();
    const secondJob = deferred();
    const cancelSecond = vi.fn();
    let callCount = 0;

    const extractPagesText = vi.fn(() => {
      callCount += 1;
      if (callCount === 1) {
        return { jobId: "job-1", promise: firstJob.promise, cancel: cancelFirst };
      }
      return { jobId: "job-2", promise: secondJob.promise, cancel: cancelSecond };
    });

    const { controller, context, viewer, ui, onToast } = setup({
      extractPagesText,
      context: { pageOrder: [0, 1, 2], displayPageIndex: 0, pageIndex: 0 },
    });

    // Start "all" load and immediately close -> cancels job-1.
    const loadAllPromise = controller.setScope("all");
    expect(viewer.bionicReading.loading).toBe(true);
    controller.close();
    expect(cancelFirst).toHaveBeenCalledOnce();
    expect(ui.closeModal).toHaveBeenCalledWith("bionic");

    const cancelErr = Object.assign(new Error("Session job iptal edildi"), {
      code: "SESSION_JOB_CANCELLED",
    });
    firstJob.reject(cancelErr);
    await loadAllPromise;
    expect(viewer.bionicReading.error).toBe("");
    expect(onToast).not.toHaveBeenCalled();

    // Start second job and simulate contentGeneration change -> cancels job-2 and drops stale completion.
    const loadRangePromise = controller.applyPageRange("1-2");
    context.contentGeneration = 3;
    controller.reconcileContext();
    expect(cancelSecond).toHaveBeenCalledOnce();

    secondJob.resolve({
      totalPageCount: 3,
      pages: [
        { pageIndex: 0, text: "Eski nesil metni" },
        { pageIndex: 1, text: "Eski nesil metni 2" },
      ],
    });
    await loadRangePromise;
    expect(viewer.bionicReading.pages).toEqual([]);
    expect(viewer.bionicText).toBe("");
  });

  it("navigates single pages via goToSinglePage, jumps via jumpToPage, and formats output limit errors", async () => {
    const extractPagesText = vi.fn((_sid, _gen, pages) => {
      if (pages[0] === 2) {
        const err = Object.assign(new Error("limit"), { code: "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED" });
        return { jobId: "job-limit", cancel: vi.fn(), promise: Promise.reject(err) };
      }
      return {
        jobId: `job-${pages[0]}`,
        cancel: vi.fn(),
        promise: Promise.resolve({
          totalPageCount: 3,
          pages: [{ pageIndex: pages[0], text: `Metin ${pages[0]}` }],
        }),
      };
    });

    const { controller, viewer, onJumpToPage } = setup({
      extractPagesText,
      context: { pageOrder: [0, 1, 2], displayPageIndex: 0, pageIndex: 0 },
    });

    await controller.goToSinglePage(1);
    expect(viewer.bionicReading.pages[0]).toMatchObject({ pageNumber: 2, text: "Metin 1" });

    controller.jumpToPage(1);
    expect(onJumpToPage).toHaveBeenCalledWith(1);

    await controller.goToSinglePage(2);
    expect(viewer.bionicReading.error).toContain("tek seferlik sınırı aştı");
  });
});
