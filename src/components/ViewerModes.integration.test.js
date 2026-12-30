import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, render, waitFor } from "@testing-library/svelte";
import { flushSync, tick } from "svelte";
import ViewerShell from "./ViewerShell.svelte";
import { createViewerState } from "../stores/viewerState.svelte.js";
import { createSearchState } from "../stores/searchState.svelte.js";
import { createDocumentCompareState } from "../stores/documentCompareState.svelte.js";
import { createViewerNavigationController } from "../services/app/viewerNavigationController.js";
import { pageFailureRegistry } from "../services/pageFailureRegistry.svelte.js";
import {
  cancelRenderRequest,
  getPageTextLayout,
  renderPage,
} from "../services/backend/viewer.js";

const renderSessionMock = vi.hoisted(() => ({
  current: {
    sessionId: "doc-a",
    contentGeneration: 1,
  },
  snapshot() {
    return this.current;
  },
}));

vi.mock("svelte", async () => {
  const client = await import("../../node_modules/svelte/src/index-client.js");
  const { FORM_DRAFTS_CONTEXT } = await import("../stores/formDraftState.svelte.js");
  const { FORM_DESIGN_CONTEXT } = await import("../stores/formDesignState.svelte.js");
  return {
    ...client,
    getContext(key) {
      const value = client.getContext(key);
      if (value !== undefined || key === FORM_DRAFTS_CONTEXT || key === FORM_DESIGN_CONTEXT) {
        return value;
      }
      return renderSessionMock;
    },
  };
});

vi.mock("../services/backend/viewer.js", () => ({
  cancelRenderRequest: vi.fn(async () => ({ cancelled: true })),
  getPageSizes: vi.fn(async () => null),
  getPageTextLayout: vi.fn(async () => [{ x: 0.1, y: 0.2, width: 0.3, height: 0.1, text: "Hello" }]),
  renderPage: vi.fn(),
  retryPage: vi.fn(async () => true),
}));

vi.mock("../pdfState.js", () => ({
  getPageAnnotations: vi.fn(async () => []),
  addAnnotation: vi.fn(async () => undefined),
  deleteAnnotation: vi.fn(async () => undefined),
  getPageFormFields: vi.fn(async () => []),
  getFormInfo: vi.fn(async () => ({ form_type: "None", signature_count: 0 })),
  fillFormFields: vi.fn(async () => undefined),
  authorFormFields: vi.fn(async () => undefined),
  detectFormFields: vi.fn(async () => undefined),
  detectScannedPages: vi.fn(async () => []),
  runOcrOnPage: vi.fn(async () => ({ words: [] })),
  getAvailableOcrLanguages: vi.fn(async () => ["eng"]),
}));

vi.mock("../featureRegistry.js", () => ({
  getRuntimeFeatureContext: vi.fn(() => ({})),
  getFeaturePresentation: vi.fn(() => ({ visible: true, runnable: true })),
}));

const originalImageData = globalThis.ImageData;
const originalIntersectionObserver = globalThis.IntersectionObserver;
const originalResizeObserver = globalThis.ResizeObserver;
const originalGetContext = HTMLCanvasElement.prototype.getContext;
const originalScrollIntoView = Element.prototype.scrollIntoView;

// Tracks all canvas putImageData calls keyed by page container id ("page-0", ...).
const paintedPixelsByPage = new Map();
// All active IntersectionObservers so tests can simulate viewport intersection deterministically.
let intersectionObservers = [];

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeSolidBuffer(rgb = [255, 255, 255], width = 20, height = 10) {
  const data = new Uint8Array(width * height * 4);
  for (let i = 0; i < data.length; i += 4) {
    data[i] = rgb[0];
    data[i + 1] = rgb[1];
    data[i + 2] = rgb[2];
    data[i + 3] = 255;
  }
  return { width, height, data };
}

function triggerAllIntersections(isIntersecting = true, ratio = 1) {
  for (const obs of intersectionObservers) {
    const entries = [...obs.targets].map((target) => ({
      target,
      isIntersecting,
      intersectionRatio: isIntersecting ? ratio : 0,
    }));
    if (entries.length > 0) obs.callback(entries);
  }
  flushSync();
}

function setupViewer({
  pageCount = 4,
  pageOrder = null,
  isPdf = true,
  sessionId = "doc-a",
  contentGeneration = 1,
  showOcrBanner = false,
  showCompareHighlights = false,
  documentCompareState = null,
} = {}) {
  const viewer = createViewerState();
  viewer.pageOrder = pageOrder ?? Array.from({ length: pageCount }, (_, i) => i);
  const documentSession = {
    activeSessionId: isPdf ? sessionId : null,
    contentGeneration,
  };
  renderSessionMock.current = {
    sessionId,
    contentGeneration,
  };
  const searchState = createSearchState();
  const prepress = { coveragePreview: null, processPreview: null, channels: { c: true, m: true, y: true, k: true } };
  const redaction = { selectionMode: false, pendingRegions: [] };
  const sensitive = { byPage: {} };
  const onToast = vi.fn();
  const renderCallback = vi.fn();
  const saveSettings = vi.fn();

  const navigation = createViewerNavigationController({
    viewer,
    viewerController: { commitZoom: vi.fn(), cancelPendingZoom: vi.fn(() => false) },
    isPdf: () => isPdf,
    getViewerArea: () => document.querySelector(".viewer-area"),
    tick,
    render: renderCallback,
    saveSettings,
    onToast,
    getDocument: () => document,
  });

  const view = render(ViewerShell, {
    props: {
      isPdf,
      viewer,
      annotation: { activeTool: "pointer", activeColor: "#facc15" },
      documentSession,
      searchState,
      get spreads() { return viewer.spreads; },
      get physicalPageIndex() { return viewer.physicalPageIndex; },
      prepress,
      featureUi: () => ({ visible: true, runnable: true }),
      errorMsg: "",
      getActivePrepressPayload: () => null,
      getSensitiveDataHighlights: (pageIndex) => sensitive.byPage[pageIndex] ?? [],
      documentCompareState,
      showCompareHighlights,
      showOcrBanner,
      secureRedactionState: redaction,
      onSelectFile: vi.fn(),
      onPageIntersect: navigation.handlePageIntersect,
      onSearchHighlightReady: vi.fn(),
      onSessionSnapshot: vi.fn(),
      onCanvasMouseDown: vi.fn(),
      onCanvasMouseMove: vi.fn(),
      onCanvasMouseUp: vi.fn(),
    },
  });
  flushSync();

  return {
    ...view,
    viewer,
    documentSession,
    searchState,
    redaction,
    sensitive,
    navigation,
    onToast,
    renderCallback,
  };
}

beforeEach(() => {
  pageFailureRegistry.reset();
  paintedPixelsByPage.clear();
  intersectionObservers = [];

  globalThis.ImageData = class ImageDataMock {
    constructor(data, width, height) {
      this.data = data;
      this.width = width;
      this.height = height;
    }
  };

  globalThis.IntersectionObserver = class IntersectionObserverMock {
    constructor(callback, options) {
      this.callback = callback;
      this.options = options;
      this.targets = new Set();
      intersectionObservers.push(this);
    }
    observe(target) {
      this.targets.add(target);
      // Buffer observers use rootMargin; immediately report pages as in-buffer for integration tests.
      if (this.options?.rootMargin) {
        this.callback([{ target, isIntersecting: true, intersectionRatio: 1 }]);
      }
    }
    unobserve(target) {
      this.targets.delete(target);
    }
    disconnect() {
      this.targets.clear();
    }
  };

  globalThis.ResizeObserver = class ResizeObserverMock {
    observe() {}
    unobserve() {}
    disconnect() {}
  };

  Element.prototype.scrollIntoView = vi.fn();

  HTMLCanvasElement.prototype.getContext = vi.fn(function getContextMock() {
    const canvas = this;
    return {
      fillStyle: "",
      font: "",
      fillRect: vi.fn(),
      putImageData: vi.fn((imageData) => {
        const pageContainer = canvas.closest?.(".pdf-page-container");
        if (pageContainer?.id) {
          paintedPixelsByPage.set(pageContainer.id, Array.from(imageData.data.slice(0, 4)));
        }
      }),
      measureText: vi.fn((text) => ({ width: Math.max(text.length * 5, 1) })),
    };
  });

  renderPage.mockImplementation(async (request) => ({
    ...makeSolidBuffer([240, 220, 200]),
    pageIndex: request.pageIndex,
    generation: request.contentGeneration,
    requestId: request.requestId,
  }));
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  globalThis.ImageData = originalImageData;
  globalThis.IntersectionObserver = originalIntersectionObserver;
  globalThis.ResizeObserver = originalResizeObserver;
  HTMLCanvasElement.prototype.getContext = originalGetContext;
  Element.prototype.scrollIntoView = originalScrollIntoView;
});

describe("ViewerModes end-to-end integration (ViewerShell + PdfPage + navigation)", () => {
  it("single-page mode renders only the active physical page and unmounts inactive canvases on navigation", async () => {
    const { container, viewer, navigation } = setupViewer({ pageOrder: [2, 0, 1] });

    await navigation.toggleSinglePageMode();
    flushSync();

    expect(viewer.isSinglePageMode).toBe(true);
    expect(viewer.isBookMode).toBe(false);
    // Display index 0 maps to physical page 2 in pageOrder [2, 0, 1]
    await waitFor(() => {
      expect(container.querySelector("#page-2 canvas")).not.toBeNull();
    });
    expect(container.querySelector("#page-0 canvas")).toBeNull();
    expect(container.querySelector("#page-1 canvas")).toBeNull();
    expect(container.querySelector("#page-0")?.getAttribute("aria-hidden")).toBe("true");
    expect(container.querySelector("#page-2")?.getAttribute("aria-hidden")).toBeNull();

    // Navigate to next page (display index 1 -> physical page 0)
    navigation.goToNextPage();
    flushSync();

    await waitFor(() => {
      expect(container.querySelector("#page-0 canvas")).not.toBeNull();
    });
    expect(container.querySelector("#page-2 canvas")).toBeNull();
    expect(container.querySelector("#page-2")?.getAttribute("aria-hidden")).toBe("true");
  });

  it("book mode builds 2-up spreads with coverMode toggle and enforces mutual exclusion across single/book/split", async () => {
    const { container, viewer, navigation } = setupViewer({ pageCount: 4 });

    // Continuous: 4 single-page rows
    expect(container.querySelectorAll(".book-spread-row")).toHaveLength(4);
    expect(container.querySelector(".canvas-container").classList.contains("book-mode")).toBe(false);

    // Dormant split view flag applies .book-mode container class and is cleared when switching to book/single
    viewer.isSplitView = true;
    flushSync();
    expect(container.querySelector(".canvas-container").classList.contains("book-mode")).toBe(true);

    // Toggle Book Mode: coverMode=true -> [[0], [1, 2], [3]]
    await navigation.toggleBookMode();
    flushSync();
    expect(viewer.isBookMode).toBe(true);
    expect(viewer.isSinglePageMode).toBe(false);
    expect(viewer.isSplitView).toBe(false);
    expect(viewer.renderGenerationId).toBe(1);
    expect(container.querySelector(".canvas-container").classList.contains("book-mode")).toBe(true);

    const coverRows = Array.from(container.querySelectorAll(".book-spread-row.book-mode"));
    expect(coverRows.map((row) => Array.from(row.querySelectorAll(".pdf-page-container")).map((el) => el.id)))
      .toEqual([["page-0"], ["page-1", "page-2"], ["page-3"]]);

    // Turn coverMode off -> [[0, 1], [2, 3]]
    viewer.coverMode = false;
    flushSync();
    const evenRows = Array.from(container.querySelectorAll(".book-spread-row.book-mode"));
    expect(evenRows.map((row) => Array.from(row.querySelectorAll(".pdf-page-container")).map((el) => el.id)))
      .toEqual([["page-0", "page-1"], ["page-2", "page-3"]]);

    // Switch Book -> Single-Page: mutual exclusion + spreads collapse back to 1 page/row
    await navigation.toggleSinglePageMode();
    flushSync();
    expect(viewer.isSinglePageMode).toBe(true);
    expect(viewer.isBookMode).toBe(false);
    expect(viewer.isSplitView).toBe(false);
    expect(viewer.renderGenerationId).toBe(2);
    expect(container.querySelector(".canvas-container").classList.contains("book-mode")).toBe(false);
    expect(container.querySelectorAll(".book-spread-row")).toHaveLength(4);
  });

  it("smart-dark mode inverts PDF canvas RGBA pixels cleanly without CSS-inverting overlays, and keeps search highlights readable", async () => {
    const compareState = createDocumentCompareState();
    compareState.otherPath = "/other.pdf";
    await compareState.run(
      () => ({
        jobId: "cmp-1",
        cancel: vi.fn(),
        promise: Promise.resolve({
          mode: "text",
          currentIsOld: false,
          totalChanges: 1,
          oldWords: 1,
          newWords: 1,
          changes: [{
            kind: "replaced",
            old: { text: "old", textTruncated: false, pageIndex: 0, intrinsicRotation: 0, rects: [], near: null },
            new: { text: "new", textTruncated: false, pageIndex: 0, intrinsicRotation: 0, rects: [{ x: 0.1, y: 0.1, width: 0.2, height: 0.1 }], near: null },
          }],
        }),
      }),
      "doc-a",
      1,
    );

    const { container, viewer, searchState, rerender } = setupViewer({
      pageCount: 1,
      showOcrBanner: true,
      showCompareHighlights: true,
      documentCompareState: compareState,
    });
    viewer.isSinglePageMode = true;
    searchState.requestId = 5;
    searchState.matchesByPage = {
      0: [{ index: 0, pageIndex: 0, isActive: true, text: "Hello", boxes: [{ x: 0.1, y: 0.2, width: 0.3, height: 0.1 }] }],
    };
    const sensitiveByPage = { 0: [{ x: 0.2, y: 0.3, width: 0.2, height: 0.1 }] };
    const pendingRedactions = [{
      id: "red-1",
      pageIndex: 0,
      normalizedTopLeftRect: { x: 0.5, y: 0.5, width: 0.2, height: 0.1 },
      source: "manual_selection",
    }];
    await rerender({
      getSensitiveDataHighlights: (pageIndex) => sensitiveByPage[pageIndex] ?? [],
      secureRedactionState: { selectionMode: false, pendingRegions: pendingRedactions },
    });
    flushSync();

    // Normal mode paints source RGB [240, 220, 200, 255]
    await waitFor(() => {
      expect(paintedPixelsByPage.get("page-0")).toEqual([240, 220, 200, 255]);
    });
    expect(container.querySelector("#page-0").getAttribute("data-color-mode")).toBe("normal");
    expect(container.querySelector(".canvas-container").classList.contains("smart-dark-mode")).toBe(false);

    // Enable Smart Dark Mode -> RGBA pixels invert to [15, 35, 55, 255]
    viewer.isSmartDarkMode = true;
    flushSync();
    await waitFor(() => {
      expect(paintedPixelsByPage.get("page-0")).toEqual([15, 35, 55, 255]);
    });
    expect(container.querySelector(".canvas-container").classList.contains("smart-dark-mode")).toBe(true);
    expect(container.querySelector("#page-0").getAttribute("data-color-mode")).toBe("dark");

    // Overlays remain mounted and un-inverted (zero CSS filter on page or overlay layers)
    for (const selector of [
      ".search-highlight-layer",
      ".review-highlight-layer",
      ".compare-highlight-layer",
      ".pending-redaction-review-layer",
      ".overlay-plane",
      ".textLayer",
    ]) {
      const el = container.querySelector(selector);
      expect(el, `${selector} should be mounted`).not.toBeNull();
      expect(el.style.filter).toBe("");
    }

    // Source CSS verification: zero filter: invert() on .pdf-page-container or overlays;
    // dark search highlights switch to mix-blend-mode: screen; standalone image canvas gets scoped filter.
    const appCss = readFileSync(resolve(process.cwd(), "src/app.css"), "utf8");
    const pdfPageSource = readFileSync(resolve(process.cwd(), "src/components/PdfPage.svelte"), "utf8");
    expect(appCss).toMatch(/\.canvas-container\.smart-dark-mode\s+\.page-wrapper\s*>\s*canvas\s*\{[^}]*filter:\s*invert\(/s);
    expect(appCss).not.toMatch(/\.smart-dark-mode\s*\{[^}]*filter:\s*invert/s);
    expect(pdfPageSource).not.toMatch(/filter:\s*invert/i);
    expect(pdfPageSource).toMatch(/\.pdf-page-container\[data-color-mode="dark"\]\s+\.highlight-rect\s*\{[^}]*mix-blend-mode:\s*screen;/s);

    // Toggling back to Normal Mode restores un-inverted pixels
    viewer.isSmartDarkMode = false;
    flushSync();
    await waitFor(() => {
      expect(paintedPixelsByPage.get("page-0")).toEqual([240, 220, 200, 255]);
    });
  });

  it("cancels and drops stale frames across rapid mode and smart-dark switches mid-render", async () => {
    const mode0Deferred = createDeferred();
    const mode1Deferred = createDeferred();
    const darkDeferred = createDeferred();

    let callIndex = 0;
    renderPage.mockImplementation((request) => {
      const index = callIndex++;
      if (index === 0) return mode0Deferred.promise;
      if (index === 1) return mode1Deferred.promise;
      if (index === 2) return darkDeferred.promise;
      return Promise.resolve({
        ...makeSolidBuffer([200, 200, 200]),
        pageIndex: request.pageIndex,
        generation: request.contentGeneration,
        requestId: request.requestId,
      });
    });

    const { viewer, navigation } = setupViewer({ pageCount: 1 });
    viewer.isSinglePageMode = true;
    flushSync();

    // Render #0 (single-page, normal, gen=0) starts and stays in-flight
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));
    const req0 = renderPage.mock.calls[0][0];

    // Switch to Book Mode (gen=1) while #0 is still in flight -> cancels #0
    await navigation.toggleBookMode();
    flushSync();
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    const req1 = renderPage.mock.calls[1][0];
    expect(cancelRenderRequest).toHaveBeenCalledWith(
      expect.objectContaining({ requestId: req0.requestId }),
      "rerender",
    );

    // Toggle Smart Dark while #1 is still in flight -> cancels #1 and starts #2 (dark)
    viewer.isSmartDarkMode = true;
    flushSync();
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(3));
    const req2 = renderPage.mock.calls[2][0];
    expect(cancelRenderRequest).toHaveBeenCalledWith(
      expect.objectContaining({ requestId: req1.requestId }),
      "rerender",
    );

    // Resolve newest dark render (#2) with source [250, 250, 250] -> inverted [5, 5, 5, 255]
    darkDeferred.resolve({
      ...makeSolidBuffer([250, 250, 250]),
      pageIndex: req2.pageIndex,
      generation: req2.contentGeneration,
      requestId: req2.requestId,
    });
    await waitFor(() => {
      expect(paintedPixelsByPage.get("page-0")).toEqual([5, 5, 5, 255]);
    });

    // Late resolution of stale renders (#0 and #1) must be dropped and never overwrite dark pixels
    mode0Deferred.resolve({
      ...makeSolidBuffer([10, 20, 30]),
      pageIndex: req0.pageIndex,
      generation: req0.contentGeneration,
      requestId: req0.requestId,
    });
    mode1Deferred.resolve({
      ...makeSolidBuffer([40, 50, 60]),
      pageIndex: req1.pageIndex,
      generation: req1.contentGeneration,
      requestId: req1.requestId,
    });
    await tick();
    await Promise.resolve();

    expect(paintedPixelsByPage.get("page-0")).toEqual([5, 5, 5, 255]);
  });

  it("cancels and clears previous document immediately on session switch without leaking stale pixels or overlays", async () => {
    const docADeferred = createDeferred();
    const docBDeferred = createDeferred();

    renderPage.mockImplementation((request) => {
      if (request.sessionId === "doc-a") return docADeferred.promise;
      return docBDeferred.promise;
    });

    const { container, viewer, searchState, rerender } = setupViewer({
      pageCount: 1,
      sessionId: "doc-a",
      contentGeneration: 1,
    });
    viewer.isSinglePageMode = true;
    searchState.requestId = 1;
    searchState.matchesByPage = {
      0: [{ index: 0, pageIndex: 0, isActive: true, text: "A", boxes: [{ x: 0.1, y: 0.1, width: 0.2, height: 0.1 }] }],
    };
    flushSync();

    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));
    const reqA = renderPage.mock.calls[0][0];
    docADeferred.resolve({
      ...makeSolidBuffer([210, 210, 210]),
      pageIndex: reqA.pageIndex,
      generation: reqA.contentGeneration,
      requestId: reqA.requestId,
    });
    await waitFor(() => {
      expect(paintedPixelsByPage.get("page-0")).toEqual([210, 210, 210, 255]);
      expect(container.querySelector(".search-highlight-layer")).not.toBeNull();
    });

    // Switch to doc-b AND change scale simultaneously (simulating restored per-doc zoom).
    // Old document's painted state/overlays must clear immediately (no 150ms zoom debounce, no cross-doc leak).
    renderSessionMock.current = { sessionId: "doc-b", contentGeneration: 1 };
    viewer.scale = 1.5;
    await rerender({
      documentSession: { activeSessionId: "doc-b", contentGeneration: 1 },
    });
    flushSync();

    expect(container.querySelector(".search-highlight-layer")).toBeNull();
    expect(container.querySelector(".page-loading-state")).not.toBeNull();

    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    const reqB = renderPage.mock.calls[1][0];
    expect(reqB.sessionId).toBe("doc-b");

    docBDeferred.resolve({
      ...makeSolidBuffer([100, 120, 140]),
      pageIndex: reqB.pageIndex,
      generation: reqB.contentGeneration,
      requestId: reqB.requestId,
    });
    await waitFor(() => {
      expect(paintedPixelsByPage.get("page-0")).toEqual([100, 120, 140, 255]);
    });
    expect(container.querySelector(".page-loading-state")).toBeNull();
  });

  it("syncs current page from IntersectionObserver across continuous and book spreads", async () => {
    const { viewer, navigation } = setupViewer({ pageCount: 4 });
    await navigation.toggleBookMode();
    flushSync();

    navigation.handlePageIntersect(0, 0.1);
    navigation.handlePageIntersect(1, 0.9);
    navigation.handlePageIntersect(2, 0.9);
    // Tie in ratio picks the lower display index (page 1)
    expect(viewer.currentPageIndex).toBe(1);

    navigation.handlePageIntersect(1, 0);
    navigation.handlePageIntersect(2, 0.2);
    navigation.handlePageIntersect(3, 0.95);
    expect(viewer.currentPageIndex).toBe(3);

    // Ensure helper doesn't throw when broadcasting intersections to observers
    triggerAllIntersections(true, 0.5);
  });

  it("applies smart-dark-mode container class cleanly for standalone images without mounting PdfPage", () => {
    const { container, viewer } = setupViewer({ isPdf: false });
    viewer.activeImageSourcePath = "/tmp/sample.png";
    viewer.imagePixelSize = { width: 400, height: 300 };
    viewer.isSmartDarkMode = true;
    flushSync();

    expect(container.querySelector(".pdf-page-container")).toBeNull();
    expect(container.querySelector(".canvas-container.smart-dark-mode .page-wrapper > canvas")).not.toBeNull();
  });
});
