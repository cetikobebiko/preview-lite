import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import {
  cancelRenderRequest,
  getPageSizes,
  getPageTextLayout,
  renderPage,
  retryPage,
} from "../services/backend/viewer.js";
import { pageFailureRegistry } from "../services/pageFailureRegistry.svelte.js";
import PdfPage from "./PdfPage.svelte";

const renderSessionMock = vi.hoisted(() => ({
  current: {
    sessionId: "test-document",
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
  getPageTextLayout: vi.fn(),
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
  getFeaturePresentation: vi.fn(() => ({ runnable: true })),
}));

const originalImageData = globalThis.ImageData;
const originalIntersectionObserver = globalThis.IntersectionObserver;
const originalResizeObserver = globalThis.ResizeObserver;
const originalGetContext = HTMLCanvasElement.prototype.getContext;

function renderedPage(rotation = 0) {
  const sideways = rotation === 90 || rotation === 270;
  const width = sideways ? 10 : 20;
  const height = sideways ? 20 : 10;
  return {
    width,
    height,
    data: new Uint8Array(width * height * 4).fill(255),
  };
}

function textLayout(text = "word") {
  return [{ x: 0.1, y: 0.2, width: 0.3, height: 0.2, text }];
}

function textRequestCount() {
  return getPageTextLayout.mock.calls.length;
}

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

function renderPdfPage(options) {
  renderSessionMock.current = {
    sessionId: options.props.sessionId,
    contentGeneration: options.props.documentGenerationId,
  };
  return render(PdfPage, options);
}

beforeEach(() => {
  pageFailureRegistry.reset();
  renderSessionMock.current = {
    sessionId: "test-document",
    contentGeneration: 1,
  };
  globalThis.ImageData = class ImageDataMock {
    constructor(data, width, height) {
      this.data = data;
      this.width = width;
      this.height = height;
    }
  };

  globalThis.IntersectionObserver = class IntersectionObserverMock {
    observe() {}
    disconnect() {}
  };
  globalThis.ResizeObserver = class ResizeObserverMock {
    observe() {}
    unobserve() {}
    disconnect() {}
  };

  HTMLCanvasElement.prototype.getContext = vi.fn(() => ({
    fillStyle: "",
    font: "",
    fillRect: vi.fn(),
    putImageData: vi.fn(),
    measureText: vi.fn((text) => ({ width: Math.max(text.length * 5, 1) })),
  }));

  renderPage.mockImplementation(async (request) => ({
    ...renderedPage(request.rotation),
    pageIndex: request.pageIndex,
    generation: request.contentGeneration,
    requestId: request.requestId,
  }));
  getPageTextLayout.mockResolvedValue(textLayout());
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  globalThis.ImageData = originalImageData;
  globalThis.IntersectionObserver = originalIntersectionObserver;
  globalThis.ResizeObserver = originalResizeObserver;
  HTMLCanvasElement.prototype.getContext = originalGetContext;
});

describe("PdfPage PDFium text layer", () => {
  it("does not let a stale worker failure overwrite a newer successful render", async () => {
    const oldRender = createDeferred();
    const newRender = createDeferred();
    renderPage
      .mockImplementationOnce(() => oldRender.promise)
      .mockImplementationOnce(() => newRender.promise);

    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));

    await rerender({ scale: 1.25 });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    const newRequest = renderPage.mock.calls[1][0];
    newRender.resolve({
      ...renderedPage(newRequest.rotation),
      pageIndex: newRequest.pageIndex,
      generation: newRequest.contentGeneration,
      requestId: newRequest.requestId,
    });
    await waitFor(() => expect(container.querySelector(".page-error")).toBeNull());

    oldRender.reject(new Error("PDF worker restart budget was exhausted"));
    await Promise.resolve();
    await Promise.resolve();

    expect(container.querySelector(".page-error")).toBeNull();
  });

  it("clears a transient worker failure when a newer request succeeds", async () => {
    const failedRender = createDeferred();
    const recoveredRender = createDeferred();
    renderPage
      .mockImplementationOnce(() => failedRender.promise)
      .mockImplementationOnce(() => recoveredRender.promise);

    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));

    failedRender.reject(new Error("PDF worker restart budget was exhausted"));
    await waitFor(() => {
      expect(container.querySelector(".page-error")?.textContent).toContain(
        "PDF worker restart budget was exhausted",
      );
    });

    await rerender({ scale: 1.25 });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    expect(container.querySelector(".page-error")).toBeNull();
    const recoveredRequest = renderPage.mock.calls[1][0];
    recoveredRender.resolve({
      ...renderedPage(recoveredRequest.rotation),
      pageIndex: recoveredRequest.pageIndex,
      generation: recoveredRequest.contentGeneration,
      requestId: recoveredRequest.requestId,
    });

    await waitFor(() => expect(container.querySelector(".page-error")).toBeNull());
  });

  it("PDFium sırasını koruyan güvenli span metni ve kontrollü boşluk üretir", async () => {
    getPageTextLayout.mockResolvedValue([
      { x: 0.1, y: 0.1, width: 0.2, height: 0.1, text: "<first&>" },
      { x: 0.4, y: 0.1, width: 0.2, height: 0.1, text: "second" },
    ]);

    const { container } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });

    await waitFor(() => {
      expect(container.querySelectorAll(".textLayer span")).toHaveLength(2);
    });

    const layer = container.querySelector(".textLayer");
    const spans = Array.from(layer.querySelectorAll("span"));
    expect(layer.textContent).toBe("<first&> second");
    expect(spans.map((span) => span.textContent)).toEqual(["<first&> ", "second"]);
    expect(layer.querySelector("a")).toBeNull();
    expect(layer.querySelector("first")).toBeNull();
    expect(layer.classList.contains("is-interactive")).toBe(true);
  });

  it("scale, rotasyon, renk ve görünüm nesli değişiminde metni yeniden istemez", async () => {
    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 3,
      },
    });

    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    expect(textRequestCount()).toBe(1);

    await rerender({
      scale: 1.5,
      rotation: 90,
      colorMode: "dark",
      generationId: 1,
    });
    await waitFor(() => {
      expect(container.querySelector(".textLayer span").style.transform).toContain("rotate(90deg)");
    });

    expect(textRequestCount()).toBe(1);

    await rerender({ rotation: 270 });
    await waitFor(() => {
      expect(container.querySelector(".textLayer span").style.transform).toContain("rotate(270deg)");
    });
    expect(textRequestCount()).toBe(1);
  });

  it("belge nesli değiştiğinde aynı dosya ve sayfa için yeni metin isteği yapar", async () => {
    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 7,
      },
    });

    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    expect(textRequestCount()).toBe(1);

    renderSessionMock.current = {
      ...renderSessionMock.current,
      contentGeneration: 8,
    };
    await rerender({ documentGenerationId: 8 });
    await waitFor(() => expect(textRequestCount()).toBe(2));
  });

  it("eski dosyanın geciken metin yanıtını yeni katmana yazmaz", async () => {
    const oldText = createDeferred();
    const newText = createDeferred();

    getPageTextLayout.mockImplementation((sessionId) =>
      sessionId === "old-session" ? oldText.promise : newText.promise
    );

    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "old-session",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });

    await waitFor(() => expect(textRequestCount()).toBe(1));

    renderSessionMock.current = {
      sessionId: "new-session",
      contentGeneration: 2,
    };
    await rerender({ sessionId: "new-session", documentGenerationId: 2 });
    await waitFor(() => expect(textRequestCount()).toBe(2));

    newText.resolve(textLayout("new"));
    await waitFor(() => expect(container.querySelector(".textLayer")?.textContent).toBe("new"));

    oldText.resolve(textLayout("old"));
    await tick();
    expect(container.querySelector(".textLayer").textContent).toBe("new");
  });

  it("görünmezlikte DOM katmanını kaldırır ve tekrar görünürlükte normalize veriyi kullanır", async () => {
    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });

    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    expect(textRequestCount()).toBe(1);

    await rerender({ currentPage: 1 });
    await tick();
    expect(container.querySelector(".textLayer")).toBeNull();

    await rerender({ currentPage: 0 });
    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    expect(textRequestCount()).toBe(1);
  });

  it("pointer modunda seçimi açar, annotation araçlarında kapatır; redaction katmanı render etmez", async () => {
    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });

    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    expect(container.querySelector(".textLayer").classList.contains("is-interactive")).toBe(true);
    expect(container.querySelector(".redaction-layer")).toBeNull();

    await rerender({ activeTool: "highlight" });
    await tick();
    expect(container.querySelector(".textLayer").classList.contains("is-interactive")).toBe(false);
    expect(container.querySelector(".annotation-layer").classList.contains("drawing")).toBe(true);
    expect(container.querySelector(".redaction-layer")).toBeNull();

    await rerender({ activeTool: "pointer" });
    await tick();
    expect(container.querySelector(".textLayer").classList.contains("is-interactive")).toBe(true);
    expect(container.querySelector(".redaction-layer")).toBeNull();

    const pdfPageSource = readFileSync(resolve(process.cwd(), "src/components/PdfPage.svelte"), "utf8");
    expect(pdfPageSource).not.toContain("export let redactionMode");
    expect(pdfPageSource).not.toContain("export let pageRedactionRects");
  });

  it("mantıksal eşleşmenin çoklu kutularını korur ve aktifi farklı çizer", async () => {
    const { container } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
        searchRequestId: 12,
        searchMatches: [
          {
            index: 0,
            pageIndex: 0,
            isActive: true,
            text: "active",
            boxes: [
              { x: 0.1, y: 0.2, width: 0.3, height: 0.2 },
              { x: 0.5, y: 0.2, width: 0.2, height: 0.2 },
            ],
          },
          {
            index: 1,
            pageIndex: 0,
            isActive: false,
            text: "passive",
            boxes: [{ x: 0.2, y: 0.6, width: 0.2, height: 0.1 }],
          },
        ],
      },
    });

    await waitFor(() => {
      expect(container.querySelectorAll(".highlight-rect")).toHaveLength(3);
    });

    const activeBoxes = container.querySelectorAll(
      '[data-search-match-index="0"].is-active',
    );
    const passiveBoxes = container.querySelectorAll(
      '[data-search-match-index="1"]:not(.is-active)',
    );
    expect(activeBoxes).toHaveLength(2);
    expect(passiveBoxes).toHaveLength(1);
    expect(activeBoxes[0].style.left).toBe("2px");
    expect(activeBoxes[0].style.top).toBe("2px");
    expect(activeBoxes[0].style.width).toBe("6px");
    expect(activeBoxes[0].style.height).toBe("2px");
    expect(
      getComputedStyle(container.querySelector(".search-highlight-layer")).pointerEvents,
    ).toBe("none");
  });

  it("aktif highlight hazır olayını request, frontend index ve sayfayla bildirir", async () => {
    const ready = vi.fn();
    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
        searchRequestId: 20,
        searchMatches: [],
        onsearchHighlightReady: ready,
      },
    });
    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());

    await rerender({
      searchMatches: [
        {
          index: 3,
          pageIndex: 0,
          isActive: true,
          text: "ready",
          boxes: [{ x: 0.1, y: 0.2, width: 0.3, height: 0.2 }],
        },
      ],
    });

    await waitFor(() => expect(ready).toHaveBeenCalledOnce());
    expect(ready.mock.calls[0][0]).toMatchObject({
      searchRequestId: 20,
      matchIndex: 3,
      pageIndex: 0,
    });
    expect(ready.mock.calls[0][0].element).toBe(
      container.querySelector('[data-search-match-index="3"]'),
    );
  });

  it("görünmezlikte highlight DOM'unu kaldırır ve dönüşte mevcut sonucu kullanır", async () => {
    const { container, rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
        searchRequestId: 30,
        searchMatches: [
          {
            index: 0,
            pageIndex: 0,
            isActive: true,
            text: "persist",
            boxes: [{ x: 0.1, y: 0.2, width: 0.3, height: 0.2 }],
          },
        ],
      },
    });

    await waitFor(() => {
      expect(container.querySelector(".search-highlight-layer")).not.toBeNull();
    });

    await rerender({ currentPage: 1 });
    await tick();
    expect(container.querySelector(".search-highlight-layer")).toBeNull();

    await rerender({ currentPage: 0 });
    await waitFor(() => {
      expect(container.querySelectorAll(".highlight-rect")).toHaveLength(1);
    });
  });

  it("renders a separate amber review-highlight-layer only when paintedRenderKey exists and sensitiveDataHighlights are present", async () => {
    const highlights = [
      { x: 0.1, y: 0.2, width: 0.3, height: 0.4 },
      { x: 0.5, y: 0.6, width: 0.2, height: 0.1 },
    ];
    const { container } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
        sensitiveDataHighlights: highlights,
      },
    });

    // Negative verification before PDF render promise completes / paintedRenderKey exists
    expect(container.querySelector(".review-highlight-layer")).toBeNull();

    await waitFor(() => {
      expect(container.querySelector(".review-highlight-layer")).not.toBeNull();
    });

    const layer = container.querySelector(".review-highlight-layer");
    expect(layer.getAttribute("aria-hidden")).toBe("true");
    expect(layer.style.pointerEvents).toBe("none");
    expect(layer.style.transform).toBe("");

    const rects = layer.querySelectorAll(".review-highlight-rect");
    expect(rects).toHaveLength(2);
    expect(rects[0].style.left).toBe("10%");
    expect(rects[0].style.top).toBe("20%");
    expect(rects[0].style.width).toBe("30%");
    expect(rects[0].style.height).toBe("40%");
    expect(rects[0].style.transform).toBe("");

    expect(rects[1].style.left).toBe("50%");
    expect(rects[1].style.top).toBe("60%");

    // No redaction mask classes or mutation callsites
    expect(container.querySelector(".redaction-layer")).toBeNull();
  });

  it("does NOT render review-highlight-layer when sensitiveDataHighlights are non-empty but paintedRenderKey is absent", () => {
    const highlights = [{ x: 0.1, y: 0.2, width: 0.3, height: 0.4 }];
    const { container } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
        sensitiveDataHighlights: highlights,
      },
    });

    // Synchronously check before render completes
    expect(container.querySelector(".review-highlight-layer")).toBeNull();
  });
});

describe("PdfPage zoom gestures", () => {
  const props = { sessionId: "test-document", pageIndex: 0, isSinglePageMode: true, currentPage: 0, documentGenerationId: 1 };

  it("does not start a render while a zoom gesture is shown as a CSS transform", async () => {
    const { rerender } = renderPdfPage({ props: { ...props, isZooming: true } });
    await tick();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(renderPage).not.toHaveBeenCalled();

    await rerender({ isZooming: false });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));
  });

  it("renders once at the committed scale, not at the scale the gesture started from", async () => {
    const { rerender } = renderPdfPage({ props });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));
    const firstScale = renderPage.mock.calls[0][0].scale;

    await rerender({ isZooming: true });
    await rerender({ scale: 4, isZooming: false });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    expect(renderPage.mock.calls[1][0].scale).toBeCloseTo(firstScale * 4);
  });
});

describe("PdfPage secure-redaction review selection", () => {
  const pendingRegion = {
    id: "region-1",
    pageIndex: 0,
    normalizedTopLeftRect: { x: 0.1, y: 0.2, width: 0.3, height: 0.25 },
    source: "manual_selection",
  };

  it("does not install review interaction when selection mode is disabled", async () => {
    const { container } = renderPdfPage({
      props: {
        sessionId: "test-document", pageIndex: 0, isSinglePageMode: true, currentPage: 0,
        documentGenerationId: 1, secureRedactionEnabled: true,
      },
    });
    await waitFor(() => expect(container.querySelector(".pdf-canvas")).not.toBeNull());
    expect(container.querySelector(".pending-redaction-review-layer")).toBeNull();
  });

  it.each([
    [0, { x: 0.1, y: 0.2, width: 0.3, height: 0.4 }],
    [90, { x: 0.2, y: 0.6, width: 0.4, height: 0.3 }],
    [180, { x: 0.6, y: 0.4, width: 0.3, height: 0.4 }],
    [270, { x: 0.4, y: 0.1, width: 0.4, height: 0.3 }],
  ])("emits strict logical normalized rectangles at rotation %i", async (rotation, expected) => {
    const onRedactionRegionSelected = vi.fn();
    const { container } = renderPdfPage({
      props: {
        sessionId: "test-document", pageIndex: 4, isSinglePageMode: true, currentPage: 4,
        documentGenerationId: 1, rotation, secureRedactionEnabled: true,
        secureRedactionSelectionMode: true, onRedactionRegionSelected,
      },
    });
    const layer = await waitFor(() => {
      const element = container.querySelector(".pending-redaction-review-layer");
      expect(element).not.toBeNull();
      return element;
    });
    layer.getBoundingClientRect = () => ({ left: 0, top: 0, right: 200, bottom: 100, width: 200, height: 100, x: 0, y: 0, toJSON() {} });
    await fireEvent.pointerDown(layer, { pointerId: 7, button: 0, clientX: 20, clientY: 20 });
    await fireEvent.pointerMove(layer, { pointerId: 7, clientX: 80, clientY: 60 });
    await fireEvent.pointerUp(layer, { pointerId: 7, button: 0, clientX: 80, clientY: 60 });
    expect(onRedactionRegionSelected).toHaveBeenCalledTimes(1);
    expect(onRedactionRegionSelected).toHaveBeenCalledWith({
      pageIndex: 4,
      normalizedTopLeftRect: expect.objectContaining(expected),
    });
  });

  it("rejects tiny drags and presents pending regions as a dashed non-black review tint", async () => {
    const callback = vi.fn();
    const { container } = renderPdfPage({
      props: {
        sessionId: "test-document", pageIndex: 0, isSinglePageMode: true, currentPage: 0,
        documentGenerationId: 1, secureRedactionEnabled: true, secureRedactionSelectionMode: true,
        pendingRedactionRegions: [pendingRegion], onRedactionRegionSelected: callback,
      },
    });
    const layer = await waitFor(() => container.querySelector(".pending-redaction-review-layer"));
    layer.getBoundingClientRect = () => ({ left: 0, top: 0, right: 200, bottom: 100, width: 200, height: 100, x: 0, y: 0, toJSON() {} });
    await fireEvent.pointerDown(layer, { pointerId: 2, button: 0, clientX: 10, clientY: 10 });
    await fireEvent.pointerUp(layer, { pointerId: 2, button: 0, clientX: 11, clientY: 11 });
    expect(callback).not.toHaveBeenCalled();
    const region = layer.querySelector(".pending-redaction-region");
    expect(region).not.toBeNull();
    expect(region.textContent).toContain("PENDING");
    expect(container.querySelector(".redaction-layer")).toBeNull();
    const source = readFileSync(resolve(process.cwd(), "src/components/PdfPage.svelte"), "utf8");
    expect(source).not.toMatch(/pending-redaction-region[^}]*background:\s*(?:#000|black|rgb\(0,\s*0,\s*0\))/s);
  });
});

describe("PdfPage console output", () => {
  it("renders and drops stale results without console.log", async () => {
    const log = vi.spyOn(console, "log").mockImplementation(() => {});
    const staleRender = createDeferred();
    renderPage.mockImplementationOnce(() => staleRender.promise);
    try {
      const { container, rerender } = renderPdfPage({
        props: {
          sessionId: "test-document",
          pageIndex: 0,
          isSinglePageMode: true,
          currentPage: 0,
          documentGenerationId: 1,
        },
      });
      await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));
      const staleRequest = renderPage.mock.calls[0][0];

      await rerender({ scale: 1.25 });
      await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
      await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
      staleRender.resolve({
        ...renderedPage(staleRequest.rotation),
        pageIndex: staleRequest.pageIndex,
        generation: staleRequest.contentGeneration,
        requestId: staleRequest.requestId,
      });
      await Promise.resolve();
      await Promise.resolve();

      expect(log).not.toHaveBeenCalled();
    } finally {
      log.mockRestore();
    }
  });
});

describe("PdfPage render cancellation", () => {
  it("lets an in-flight render finish during a zoom gesture and cancels once when it settles", async () => {
    const zoomRender = createDeferred();
    renderPage
      .mockImplementationOnce(async (request) => ({
        ...renderedPage(request.rotation),
        pageIndex: request.pageIndex,
        generation: request.contentGeneration,
        requestId: request.requestId,
      }))
      .mockImplementationOnce(() => zoomRender.promise);

    const { rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));
    await tick();

    await rerender({ scale: 1.25 });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));

    // Further gesture steps while the 1.25 render is still in flight.
    for (const scale of [1.5, 1.75, 2]) {
      await rerender({ scale });
    }
    expect(cancelRenderRequest).not.toHaveBeenCalled();

    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(3));
    expect(cancelRenderRequest).toHaveBeenCalledOnce();
    expect(cancelRenderRequest).toHaveBeenCalledWith(
      expect.objectContaining({
        requestId: renderPage.mock.calls[1][0].requestId,
        scope: "main_page",
      }),
      "zoom",
    );
    expect(renderPage.mock.calls[2][0].scale).toBe(
      renderPage.mock.calls[0][0].scale * 2,
    );
    zoomRender.reject(new Error("render_cancelled"));
  });

  it("tags cancellation of a page leaving the render buffer", async () => {
    const pendingRender = createDeferred();
    renderPage.mockImplementationOnce(() => pendingRender.promise);

    const { rerender } = renderPdfPage({
      props: {
        sessionId: "test-document",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));

    await rerender({ currentPage: 1 });
    expect(cancelRenderRequest).toHaveBeenCalledWith(
      expect.objectContaining({
        requestId: renderPage.mock.calls[0][0].requestId,
      }),
      "viewport_exit",
    );
    pendingRender.reject(new Error("render_cancelled"));
  });
});

describe("PdfPage render buffer", () => {
  it("prefetches 1.5 viewport heights above and below and reads the newest batched buffer entry", async () => {
    const observers = [];
    globalThis.IntersectionObserver = class IntersectionObserverMock {
      constructor(callback, observerOptions) {
        observers.push({ callback, options: observerOptions });
      }
      observe() {}
      disconnect() {}
    };
    renderPdfPage({ props: { sessionId: "test-document", pageIndex: 0, documentGenerationId: 1 } });

    expect(observers.map((o) => o.options.rootMargin)).toContain("150% 0px 150% 0px");
    const bufferObs = observers.find((o) => o.options.rootMargin === "150% 0px 150% 0px");
    // Batched leave -> enter should render because the last entry is intersecting.
    bufferObs.callback([{ isIntersecting: false }, { isIntersecting: true }]);
    await waitFor(() => expect(renderPage).toHaveBeenCalled());
  });
});

describe("PdfPage visibility reporting", () => {
  it("reports the newest intersection ratio and zero when hidden or destroyed", async () => {
    const callbacks = [];
    globalThis.IntersectionObserver = class IntersectionObserverMock {
      constructor(callback) { callbacks.push(callback); }
      observe() {}
      disconnect() {}
    };
    const onIntersect = vi.fn();
    const { unmount } = renderPdfPage({
      props: { sessionId: "test-document", pageIndex: 3, documentGenerationId: 1, onIntersect },
    });
    const visibility = callbacks[0];
    visibility([{ isIntersecting: true, intersectionRatio: 0.2 }, { isIntersecting: true, intersectionRatio: 0.6 }]);
    expect(onIntersect).toHaveBeenLastCalledWith(3, 0.6);
    visibility([{ isIntersecting: false, intersectionRatio: 0 }]);
    expect(onIntersect).toHaveBeenLastCalledWith(3, 0);
    onIntersect.mockClear();
    unmount();
    expect(onIntersect).toHaveBeenCalledWith(3, 0);
  });
});

describe("PdfPage placeholder geometry and single-page mode", () => {
  const LETTER = { widthPt: 612, heightPt: 792 };
  const A4_LANDSCAPE = { widthPt: 841.89, heightPt: 595.276 };

  function pageContainer(container) {
    return container.querySelector(".pdf-page-container");
  }

  it("sizes unrendered pages from the worker page size of each page", async () => {
    getPageSizes.mockResolvedValueOnce([LETTER, A4_LANDSCAPE]);
    const { container: first } = renderPdfPage({
      props: { sessionId: "mixed-sizes", pageIndex: 0, documentGenerationId: 1 },
    });
    const { container: second } = renderPdfPage({
      props: { sessionId: "mixed-sizes", pageIndex: 1, documentGenerationId: 1, scale: 1.3 },
    });

    await waitFor(() => expect(pageContainer(first).style.height).toBe("792px"));
    // trunc(841.89 * 1.3) = 1094 px wide; round(595.276 * 1094 / 841.89) = 774 px high.
    await waitFor(() => expect(pageContainer(second).style.height).toBe("774px"));
    expect(getPageSizes).toHaveBeenCalledTimes(1);
    expect(getPageSizes).toHaveBeenCalledWith("mixed-sizes", 1);
  });

  it("requests a high-zoom render within the page pixel budget at the reserved CSS size", async () => {
    const A3 = { widthPt: 841.89, heightPt: 1190.55 };
    const originalRatio = window.devicePixelRatio;
    Object.defineProperty(window, "devicePixelRatio", { configurable: true, value: 2 });
    try {
      getPageSizes.mockResolvedValueOnce([A3]);
      const { container } = renderPdfPage({
        props: {
          sessionId: "budget-a3",
          pageIndex: 0,
          isSinglePageMode: true,
          currentPage: 0,
          documentGenerationId: 1,
          scale: 4,
        },
      });
      await waitFor(() => expect(pageContainer(container).style.height).not.toBe(""));
      await waitFor(() => expect(renderPage).toHaveBeenCalled());
      const requested = renderPage.mock.calls.at(-1)[0].scale;
      // Uncapped would be 4 * 2 = 8: a 64 Mpx (256 MB) bitmap.
      expect(requested).toBeLessThan(8);
      expect(A3.widthPt * requested * A3.heightPt * requested).toBeLessThanOrEqual(16 * 1024 * 1024 * 1.0001);
      // The placeholder still reserves the zoomed point height.
      expect(parseFloat(pageContainer(container).style.height)).toBeCloseTo(A3.heightPt * 4, -0.5);
    } finally {
      Object.defineProperty(window, "devicePixelRatio", { configurable: true, value: originalRatio });
    }
  });

  it("asks for page sizes again when the content generation changes", async () => {
    getPageSizes
      .mockResolvedValueOnce([LETTER])
      .mockResolvedValueOnce([A4_LANDSCAPE]);
    const { container, rerender } = renderPdfPage({
      props: { sessionId: "generation-sizes", pageIndex: 0, documentGenerationId: 1 },
    });
    await waitFor(() => expect(pageContainer(container).style.height).toBe("792px"));

    await rerender({ documentGenerationId: 2 });
    await waitFor(() => expect(pageContainer(container).style.height).toBe("595px"));
    expect(getPageSizes).toHaveBeenLastCalledWith("generation-sizes", 2);
  });

  it("reports no layout shift when the placeholder matched the rendered page", async () => {
    getPageSizes.mockResolvedValueOnce([LETTER]);
    renderPage.mockImplementationOnce(async (request) => ({
      width: 612,
      height: 792,
      data: new Uint8Array(612 * 792 * 4).fill(255),
      pageIndex: request.pageIndex,
      generation: request.contentGeneration,
      requestId: request.requestId,
    }));
    const { container } = renderPdfPage({
      props: {
        sessionId: "delta-matched",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });
    await waitFor(() => expect(pageContainer(container).style.height).toBe("792px"));
    await waitFor(() =>
      expect(pageContainer(container).dataset.placeholderHeightDelta).toBe("0"),
    );
  });

  it("measures the layout shift when the placeholder had to guess", async () => {
    const { container } = renderPdfPage({
      props: {
        sessionId: "delta-guessed",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });
    // No worker size: A4 fallback (841 px) before the 20x10 render arrives.
    await waitFor(() =>
      expect(pageContainer(container).dataset.placeholderHeightDelta).toBe(String(10 - 841)),
    );
    expect(pageContainer(container).style.height).toBe("10px");
  });

  it("forgets the measured fallback size when another document is shown", async () => {
    const { container: rendered } = renderPdfPage({
      props: {
        sessionId: "fallback-a",
        pageIndex: 0,
        isSinglePageMode: true,
        currentPage: 0,
        documentGenerationId: 1,
      },
    });
    await waitFor(() => expect(pageContainer(rendered).style.height).toBe("10px"));

    // Same document: the measured 20x10 page is reused for unrendered pages.
    const { container: sameDocument } = renderPdfPage({
      props: { sessionId: "fallback-a", pageIndex: 1, documentGenerationId: 1 },
    });
    expect(pageContainer(sameDocument).style.height).toBe("10px");

    // Other document: back to the A4 default instead of the previous document's ratio.
    const { container: otherDocument } = renderPdfPage({
      props: { sessionId: "fallback-b", pageIndex: 1, documentGenerationId: 1 },
    });
    expect(pageContainer(otherDocument).style.height).toBe("841px");
  });

  it("renders only the active page in single-page mode and leaves the others empty", async () => {
    getPageSizes.mockResolvedValueOnce([LETTER, LETTER, A4_LANDSCAPE]);
    const pages = [0, 1, 2].map((pageIndex) =>
      renderPdfPage({
        props: {
          sessionId: "single-page",
          pageIndex,
          isSinglePageMode: true,
          currentPage: 1,
          documentGenerationId: 1,
        },
      }).container,
    );

    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));
    expect(renderPage.mock.calls[0][0].pageIndex).toBe(1);
    for (const index of [0, 2]) {
      const shell = pageContainer(pages[index]);
      expect(shell.children).toHaveLength(0);
      expect(shell.textContent).not.toContain("Yükleniyor");
      expect(shell.getAttribute("aria-hidden")).toBe("true");
    }
    expect(pageContainer(pages[1]).querySelector("canvas")).not.toBeNull();
    // Inactive pages keep their real height so page navigation can still scroll to them.
    await waitFor(() => expect(pageContainer(pages[2]).style.height).toBe("595px"));
  });

  it("keeps the loading placeholder for off-screen pages in continuous mode", () => {
    const { container } = renderPdfPage({
      props: { sessionId: "continuous", pageIndex: 4, documentGenerationId: 1 },
    });
    expect(pageContainer(container).textContent).toContain("Sayfa 5 Yükleniyor");
    expect(pageContainer(container).hasAttribute("aria-hidden")).toBe(false);
  });
});

function workerFailure(code, message = "worker failure") {
  return Object.assign(new Error(message), { code });
}

function resolvedRender(request) {
  return {
    ...renderedPage(request.rotation),
    pageIndex: request.pageIndex,
    generation: request.contentGeneration,
    requestId: request.requestId,
  };
}

describe("PdfPage worker-safety failures", () => {
  const singlePage = {
    sessionId: "test-document",
    pageIndex: 0,
    isSinglePageMode: true,
    currentPage: 0,
    documentGenerationId: 1,
  };

  it("does not request a timed-out page again on zoom or when it comes back into view", async () => {
    renderPage.mockRejectedValueOnce(workerFailure("PDFIUM_WORKER_TIMEOUT"));
    const { container, rerender } = renderPdfPage({ props: singlePage });
    await waitFor(() => {
      expect(container.querySelector(".page-error")?.textContent).toContain(
        "Sayfa 1 işlenirken zaman aşımı oluştu.",
      );
    });

    await rerender({ scale: 1.5 });
    await rerender({ currentPage: 1 });
    await rerender({ currentPage: 0 });
    await tick();

    expect(renderPage).toHaveBeenCalledTimes(1);
    expect(container.querySelector(".page-error")?.textContent).toContain(
      "zaman aşımı",
    );
    expect(container.querySelector(".page-retry")).not.toBeNull();
  });

  it("retries a failed page with exactly one request and recovers on success", async () => {
    renderPage.mockRejectedValueOnce(workerFailure("PDFIUM_PAGE_QUARANTINED"));
    const { container } = renderPdfPage({ props: singlePage });
    const retry = await waitFor(() => {
      const button = container.querySelector(".page-retry");
      expect(button).not.toBeNull();
      return button;
    });
    expect(container.querySelector(".page-error")?.textContent).toContain(
      "tekrarlanan zaman aşımı ya da bellek aşımı",
    );

    renderPage.mockImplementationOnce(async (request) => resolvedRender(request));
    await fireEvent.click(retry);

    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    expect(retryPage).toHaveBeenCalledWith("test-document", 1, 0);
    await waitFor(() => expect(container.querySelector(".page-error")).toBeNull());
    await tick();
    expect(renderPage).toHaveBeenCalledTimes(2);
  });

  it("stops after a failed retry instead of retrying automatically", async () => {
    renderPage
      .mockRejectedValueOnce(workerFailure("PDFIUM_WORKER_TIMEOUT"))
      .mockRejectedValueOnce(workerFailure("PDFIUM_PAGE_QUARANTINED"));
    const { container } = renderPdfPage({ props: singlePage });
    const retry = await waitFor(() => {
      const button = container.querySelector(".page-retry");
      expect(button).not.toBeNull();
      return button;
    });

    await fireEvent.click(retry);
    await waitFor(() => {
      expect(container.querySelector(".page-error")?.textContent).toContain(
        "askıya alındı",
      );
    });
    await tick();
    expect(renderPage).toHaveBeenCalledTimes(2);
  });

  it("ignores retryPage completion if the page identity changed while awaiting retryPage", async () => {
    let resolveRetry;
    retryPage.mockImplementationOnce(() => new Promise((resolve) => { resolveRetry = resolve; }));
    renderPage.mockRejectedValueOnce(workerFailure("PDFIUM_PAGE_QUARANTINED"));
    const view = renderPdfPage({ props: singlePage });
    const retry = await waitFor(() => {
      const button = view.container.querySelector(".page-retry");
      expect(button).not.toBeNull();
      return button;
    });

    await fireEvent.click(retry);
    await waitFor(() => expect(retryPage).toHaveBeenCalledTimes(1));

    await view.rerender({ ...singlePage, sessionId: "other-doc", documentGenerationId: 2 });
    resolveRetry(true);
    await tick();

    // Old document failure entry was NOT cleared for the old identity because the component switched.
    expect(pageFailureRegistry.failure({ sessionId: "test-document", contentGeneration: 1, pageIndex: 0, surface: "render" }))
      .toBe("PDFIUM_PAGE_QUARANTINED");
  });

  it("blocks every page of a quarantined document and offers no page retry", async () => {
    renderPage.mockRejectedValueOnce(workerFailure("PDFIUM_DOCUMENT_QUARANTINED"));
    const { container } = renderPdfPage({ props: singlePage });
    await waitFor(() => {
      expect(container.querySelector(".page-error")?.textContent).toContain(
        "Belge PDF motorunu tekrar tekrar durdurduğu için askıya alındı.",
      );
    });
    expect(container.querySelector(".page-retry")).toBeNull();

    const other = render(PdfPage, {
      props: { ...singlePage, pageIndex: 1, currentPage: 1 },
    });
    await tick();
    expect(renderPage).toHaveBeenCalledTimes(1);
    expect(other.container.querySelector(".page-error")?.textContent).toContain(
      "askıya alındı",
    );
  });

  it("does not request a timed-out text layout again after the page comes back", async () => {
    getPageTextLayout.mockRejectedValueOnce(workerFailure("PDFIUM_WORKER_TIMEOUT"));
    const { rerender } = renderPdfPage({ props: singlePage });
    await waitFor(() => expect(textRequestCount()).toBe(1));
    await tick();

    await rerender({ currentPage: 1 });
    await rerender({ currentPage: 0 });
    await tick();

    expect(textRequestCount()).toBe(1);
  });

  it("requests the page again for a new content generation", async () => {
    renderPage.mockRejectedValueOnce(workerFailure("PDFIUM_WORKER_TIMEOUT"));
    const { container, rerender } = renderPdfPage({ props: singlePage });
    await waitFor(() => expect(container.querySelector(".page-retry")).not.toBeNull());

    renderSessionMock.current = { sessionId: "test-document", contentGeneration: 2 };
    await rerender({ documentGenerationId: 2 });

    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    expect(renderPage.mock.calls[1][0].contentGeneration).toBe(2);
  });

  it("keeps ordinary failures retryable by a later request", async () => {
    renderPage.mockRejectedValueOnce(new Error("PDF worker restart budget was exhausted"));
    const { container, rerender } = renderPdfPage({ props: singlePage });
    await waitFor(() => expect(container.querySelector(".page-error")).not.toBeNull());
    expect(container.querySelector(".page-retry")).toBeNull();

    await rerender({ scale: 1.5 });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
  });
});

describe("PdfPage effect ordering", () => {
  const props = {
    sessionId: "test-document",
    pageIndex: 0,
    isSinglePageMode: true,
    currentPage: 0,
    documentGenerationId: 1,
  };
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

  it("requests the text layout once per page or session change", async () => {
    const { container, rerender } = renderPdfPage({ props });
    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    expect(textRequestCount()).toBe(1);

    await rerender({ pageIndex: 1, currentPage: 1 });
    await settle();
    expect(textRequestCount()).toBe(2);
    expect(getPageTextLayout.mock.calls[1]).toEqual(["test-document", 1, 1]);

    renderSessionMock.current = { sessionId: "other-document", contentGeneration: 1 };
    await rerender({ sessionId: "other-document" });
    await settle();
    expect(textRequestCount()).toBe(3);
    expect(getPageTextLayout.mock.calls[2]).toEqual(["other-document", 1, 1]);
  });

  it("renders once and queues nothing more while the render key is unchanged", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const { container, rerender } = renderPdfPage({ props });
    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    expect(renderPage).toHaveBeenCalledTimes(1);

    await rerender({ activeColor: "#ff0000", searchRequestId: 4, scale: 1 });
    await settle();
    await settle();
    expect(renderPage).toHaveBeenCalledTimes(1);
    expect(warn).not.toHaveBeenCalled();
    warn.mockRestore();
  });

  it("shrinks the canvas while it is still mounted when the page leaves the render buffer", async () => {
    const { container, rerender } = renderPdfPage({ props });
    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    const canvas = container.querySelector("canvas");
    const widthDescriptor = Object.getOwnPropertyDescriptor(HTMLCanvasElement.prototype, "width");
    const widthWrites = [];
    const widthSpy = vi.spyOn(HTMLCanvasElement.prototype, "width", "set").mockImplementation(function (value) {
      widthWrites.push({ canvas: this, value, connected: this.isConnected });
      widthDescriptor.set.call(this, value);
    });

    await rerender({ currentPage: 1 });
    widthSpy.mockRestore();
    expect(container.querySelector("canvas")).toBeNull();
    expect(widthWrites).toContainEqual({ canvas, value: 1, connected: true });
  });

  it("passes annotation session snapshots to the callback prop", () => {
    const source = readFileSync(resolve(process.cwd(), "src/components/PdfPage.svelte"), "utf8");
    expect(source).toMatch(/<AnnotationLayer[^>]*\{onsessionSnapshot\}/s);
    expect(source).not.toMatch(/export let|createEventDispatcher|\bon:[a-z]+=/);
  });

  it("renders visual and active compare highlights with distinct attributes and active class", async () => {
    const { container } = renderPdfPage({
      props: {
        ...props,
        compareHighlights: [
          { id: "text:0", source: "text", kind: "replaced", marker: false, active: false, x: 0.1, y: 0.2, width: 0.3, height: 0.05 },
          { id: "visual:0:0", source: "visual", kind: "visual", marker: false, active: true, x: 0.5, y: 0.4, width: 0.25, height: 0.2 },
        ],
      },
    });

    await waitFor(() => {
      expect(container.querySelectorAll(".compare-highlight-rect")).toHaveLength(2);
    });

    const rects = Array.from(container.querySelectorAll(".compare-highlight-rect"));
    expect(rects[0].getAttribute("data-source")).toBe("text");
    expect(rects[0].getAttribute("data-kind")).toBe("replaced");
    expect(rects[0].classList.contains("is-active")).toBe(false);

    expect(rects[1].getAttribute("data-source")).toBe("visual");
    expect(rects[1].getAttribute("data-kind")).toBe("visual");
    expect(rects[1].getAttribute("data-compare-id")).toBe("visual:0:0");
    expect(rects[1].classList.contains("is-active")).toBe(true);
    expect(rects[1].style.left).toBe("50%");
    expect(rects[1].style.top).toBe("40%");
  });

  it("cancels an in-flight render immediately with document_switch and clears painted state on sessionId change", async () => {
    const firstRender = createDeferred();
    const secondRender = createDeferred();
    renderPage
      .mockImplementationOnce(() => firstRender.promise)
      .mockImplementationOnce(() => secondRender.promise);

    const { container, rerender } = renderPdfPage({ props });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(1));
    const firstReq = renderPage.mock.calls[0][0];

    renderSessionMock.current = { sessionId: "second-document", contentGeneration: 1 };
    await rerender({ sessionId: "second-document", scale: 1.75 });

    expect(cancelRenderRequest).toHaveBeenCalledWith(
      expect.objectContaining({ requestId: firstReq.requestId, sessionId: "test-document" }),
      "document_switch",
    );
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    expect(renderPage.mock.calls[1][0].sessionId).toBe("second-document");
    expect(container.querySelector(".page-loading-state")).not.toBeNull();
    firstRender.reject(new Error("render_cancelled"));
  });

  it("reflects colorMode on data-color-mode without applying CSS invert filters to overlays", async () => {
    const { container, rerender } = renderPdfPage({
      props: { ...props, colorMode: "normal" },
    });
    await waitFor(() => expect(container.querySelector(".textLayer")).not.toBeNull());
    expect(container.querySelector(".pdf-page-container").getAttribute("data-color-mode")).toBe("normal");

    await rerender({ colorMode: "dark" });
    await waitFor(() => expect(renderPage).toHaveBeenCalledTimes(2));
    expect(container.querySelector(".pdf-page-container").getAttribute("data-color-mode")).toBe("dark");
  });
});
