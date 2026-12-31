import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, render } from "@testing-library/svelte";
import { flushSync } from "svelte";
import ViewerShell from "./ViewerShell.svelte";
import { probeLog, probeValues } from "./ViewerShell.pdfPageProbe.svelte";
import { createViewerState } from "../stores/viewerState.svelte.js";
import { createSearchState } from "../stores/searchState.svelte.js";
import { createDocumentCompareState } from "../stores/documentCompareState.svelte.js";

vi.mock("./PdfPage.svelte", async () => import("./ViewerShell.pdfPageProbe.svelte"));

const PAGE_COUNT = 4;

function setup({ isPdf = true, documentCompareState = null, showCompareHighlights = false, showOcrBanner = false } = {}) {
  const viewer = createViewerState();
  viewer.pageOrder = Array.from({ length: PAGE_COUNT }, (_, index) => index);
  const searchState = createSearchState();
  const redaction = $state({ selectionMode: false, pendingRegions: [] });
  const sensitive = $state({ byPage: {} });
  const prepress = $state({ coveragePreview: null, processPreview: null, channels: {} });
  const documentSession = { activeSessionId: "session-1", contentGeneration: 1 };
  const getActivePrepressPayload = vi.fn((value, pageIndex, _s, _g, physicalPageIndex, key) =>
    value?.physicalPageIndex === physicalPageIndex && value.physicalPageIndex === pageIndex
      ? value[key] ?? null
      : null);

  render(ViewerShell, {
    props: {
      isPdf,
      viewer,
      annotation: { activeTool: "pointer", activeColor: "#fff" },
      documentSession,
      searchState,
      get spreads() { return viewer.spreads; },
      get physicalPageIndex() { return viewer.physicalPageIndex; },
      prepress,
      featureUi: () => ({ visible: true, runnable: true }),
      errorMsg: "",
      getActivePrepressPayload,
      getSensitiveDataHighlights: (pageIndex) => sensitive.byPage[pageIndex] ?? [],
      documentCompareState,
      showCompareHighlights,
      showOcrBanner,
      secureRedactionState: redaction,
      onSelectFile: vi.fn(), onPageIntersect: vi.fn(), onSearchHighlightReady: vi.fn(),
      onSessionSnapshot: vi.fn(), onCanvasMouseDown: vi.fn(), onCanvasMouseMove: vi.fn(), onCanvasMouseUp: vi.fn(),
    },
  });
  flushSync();
  return { viewer, searchState, redaction, sensitive, prepress, getActivePrepressPayload };
}

function latest(pageIndex, name) {
  return probeValues.get(`${pageIndex}:${name}`);
}

function updatesAfter(mutate) {
  probeLog.length = 0;
  mutate();
  flushSync();
  return probeLog.map(({ pageIndex, name }) => `${pageIndex}:${name}`).sort();
}

afterEach(() => {
  cleanup();
  probeLog.length = 0;
  probeValues.clear();
});

describe("ViewerShell per-page props", () => {
  it("gives pages without data one shared empty array", () => {
    setup();
    for (const name of ["searchMatches", "sensitiveDataHighlights", "pendingRedactionRegions"]) {
      const empty = latest(0, name);
      expect(empty).toEqual([]);
      for (let page = 1; page < PAGE_COUNT; page += 1) expect(latest(page, name)).toBe(empty);
    }
  });

  it("does not touch any page prop when only the current page changes in continuous mode", () => {
    const { viewer, getActivePrepressPayload } = setup();
    getActivePrepressPayload.mockClear();

    expect(updatesAfter(() => { viewer.currentPageIndex = 2; })).toEqual([]);
    expect(getActivePrepressPayload).toHaveBeenCalledTimes(2);
  });

  it("passes the current page in single-page mode", () => {
    const { viewer } = setup();

    updatesAfter(() => { viewer.isSinglePageMode = true; });
    expect(latest(0, "currentPage")).toBe(0);
    expect(updatesAfter(() => { viewer.currentPageIndex = 3; })).toEqual(
      Array.from({ length: PAGE_COUNT }, (_, page) => `${page}:currentPage`),
    );
    expect(latest(1, "currentPage")).toBe(3);
  });

  it("updates only the pages whose search matches changed", () => {
    const { searchState } = setup();
    const match = (index, isActive) => ({ index, isActive, pageIndex: 1, boxes: [] });

    expect(updatesAfter(() => { searchState.matchesByPage = { 1: [match(0, true)] }; }))
      .toEqual(["1:searchMatches"]);
    expect(latest(1, "searchMatches")).toEqual([match(0, true)]);

    expect(updatesAfter(() => {
      searchState.matchesByPage = { ...searchState.matchesByPage, 3: [match(1, false)] };
    })).toEqual(["3:searchMatches"]);

    expect(updatesAfter(() => { searchState.matchesByPage = {}; }))
      .toEqual(["1:searchMatches", "3:searchMatches"]);
    expect(latest(1, "searchMatches")).toBe(latest(0, "searchMatches"));
  });

  it("routes pending redaction regions and sensitive highlights to their pages", () => {
    const { redaction, sensitive } = setup();
    const region = {
      id: "r-1",
      pageIndex: 2,
      normalizedTopLeftRect: { x: 0.1, y: 0.1, width: 0.2, height: 0.1 },
      source: "manual_selection",
    };

    expect(updatesAfter(() => { redaction.pendingRegions = [region]; }))
      .toEqual(["2:pendingRedactionRegions"]);
    expect(latest(2, "pendingRedactionRegions")).toEqual([region]);

    const highlight = { x: 0.1, y: 0.2, width: 0.3, height: 0.05 };
    expect(updatesAfter(() => { sensitive.byPage = { 3: [highlight] }; }))
      .toEqual(["3:sensitiveDataHighlights"]);
    expect(latest(3, "sensitiveDataHighlights")).toEqual([highlight]);
  });

  it("gives a prepress preview only to the current physical page", () => {
    const { viewer, prepress } = setup();
    const result = { heatmapPngBase64: "AA==" };

    updatesAfter(() => {
      viewer.currentPageIndex = 1;
      prepress.coveragePreview = { physicalPageIndex: 1, result };
    });
    expect(latest(1, "approximateCoveragePreview")).toEqual(result);
    expect(latest(0, "approximateCoveragePreview")).toBeNull();
    expect(latest(2, "approximateCoveragePreview")).toBeNull();

    // Moving away from the previewed page drops it everywhere.
    updatesAfter(() => { viewer.currentPageIndex = 2; });
    for (let page = 0; page < PAGE_COUNT; page += 1) {
      expect(latest(page, "approximateCoveragePreview")).toBeNull();
    }
  });

  it("shows the opt-in OCR banner only on the active spread when requested", () => {
    const hidden = setup({ showOcrBanner: false });
    for (let page = 0; page < PAGE_COUNT; page += 1) {
      expect(latest(page, "showOcrBanner")).toBe(false);
    }
    expect(updatesAfter(() => { hidden.viewer.currentPageIndex = 2; })).toEqual([]);
    cleanup();
    probeLog.length = 0;
    probeValues.clear();

    const { viewer } = setup({ showOcrBanner: true });
    expect([0, 1, 2, 3].map((page) => latest(page, "showOcrBanner"))).toEqual([true, false, false, false]);

    expect(updatesAfter(() => { viewer.currentPageIndex = 2; })).toEqual(["0:showOcrBanner", "2:showOcrBanner"]);
    expect([0, 1, 2, 3].map((page) => latest(page, "showOcrBanner"))).toEqual([false, false, true, false]);
  });

  it("forwards compare filter and activeItemId while preserving EMPTY identity on unaffected pages", async () => {
    const compareState = createDocumentCompareState();
    compareState.otherPath = "/other.pdf";
    await compareState.run(
      () => ({
        jobId: "job",
        cancel: vi.fn(),
        promise: Promise.resolve({
          mode: "both",
          currentIsOld: false,
          totalChanges: 1,
          oldWords: 2,
          newWords: 2,
          changes: [{
            kind: "replaced",
            old: { text: "a", textTruncated: false, pageIndex: 1, intrinsicRotation: 0, rects: [], near: null },
            new: { text: "b", textTruncated: false, pageIndex: 1, intrinsicRotation: 0, rects: [{ x: 0.1, y: 0.1, width: 0.2, height: 0.05 }], near: null },
          }],
          visual: {
            pages: [{
              pageIndex: 1,
              regions: [{ x: 0.4, y: 0.5, width: 0.2, height: 0.1 }],
              totalRegions: 1,
              sizeMismatch: false,
              currentPageSizePt: [595, 842],
              otherPageSizePt: [595, 842],
            }],
          },
        }),
      }),
      "session-1",
      1,
    );

    setup({ documentCompareState: compareState, showCompareHighlights: true });

    const empty = latest(0, "compareHighlights");
    expect(empty).toEqual([]);
    expect(latest(2, "compareHighlights")).toBe(empty);
    expect(latest(3, "compareHighlights")).toBe(empty);
    expect(latest(1, "compareHighlights")).toHaveLength(2);

    // Selecting an active item updates only page 1; empty pages keep EMPTY identity.
    expect(updatesAfter(() => { compareState.selectItem("visual:1:0"); }))
      .toEqual(["1:compareHighlights"]);
    expect(latest(1, "compareHighlights").find((h) => h.id === "visual:1:0")?.active).toBe(true);
    expect(latest(1, "compareHighlights").find((h) => h.id === "text:0")?.active).toBe(false);
    expect(latest(0, "compareHighlights")).toBe(empty);

    // Filtering to "visual" leaves only visual highlights on page 1 and keeps page 0 untouched.
    expect(updatesAfter(() => { compareState.filter = "visual"; }))
      .toEqual(["1:compareHighlights"]);
    expect(latest(1, "compareHighlights")).toHaveLength(1);
    expect(latest(1, "compareHighlights")[0]).toMatchObject({ id: "visual:1:0", source: "visual", active: true });
    expect(latest(0, "compareHighlights")).toBe(empty);
  });
});

describe("ViewerShell image canvas", () => {
  it("lays out the image canvas at its bitmap size times the committed scale", () => {
    const { viewer } = setup({ isPdf: false });
    viewer.activeImageSourcePath = "photo.png";
    flushSync();
    const canvas = document.querySelector(".page-wrapper canvas");
    expect(canvas.style.width).toBe("");

    viewer.imagePixelSize = { width: 800, height: 600 };
    flushSync();
    expect([canvas.style.width, canvas.style.height]).toEqual(["800px", "600px"]);

    viewer.scale = 1.5;
    flushSync();
    expect([canvas.style.width, canvas.style.height]).toEqual(["1200px", "900px"]);
  });
});

describe("ViewerShell zoom transform", () => {
  it("snaps the gesture transform back to scale(1) without a transition when the zoom commits", () => {
    const { viewer } = setup();
    const container = document.querySelector(".canvas-container");

    viewer.visualScale = 1.3;
    viewer.isZooming = true;
    flushSync();
    expect(container.style.transform).toBe("scale(1.3)");

    // Commit: the new scale is laid out in the same update that drops the transform.
    viewer.scale = 1.3;
    viewer.visualScale = 1;
    viewer.isZooming = false;
    flushSync();
    expect(container.style.transform).toBe("scale(1)");
    expect(container.style.transition).toBe("");
  });
});

describe("ViewerShell empty-state recent files", () => {
  it("shows RecentFilesList in empty state when recent entries are present", () => {
    const viewer = createViewerState();
    const view = render(ViewerShell, {
      props: {
        isPdf: false,
        viewer,
        annotation: { activeTool: "pointer", activeColor: "#fff" },
        documentSession: { activeSessionId: null, contentGeneration: 0 },
        searchState: createSearchState(),
        spreads: [],
        physicalPageIndex: 0,
        prepress: { coveragePreview: null, processPreview: null, channels: {} },
        featureUi: () => ({ visible: true, runnable: true }),
        errorMsg: "",
        getActivePrepressPayload: () => null,
        secureRedactionState: { selectionMode: false, pendingRegions: [] },
        recentFiles: {
          entries: [{ path: "/moved.pdf", fileName: "moved.pdf", directory: "Belgeler", status: "missing" }],
          hasMissing: true,
          missingCount: 1,
          checking: false,
          relocatingPath: null,
        },
        onSelectFile: vi.fn(),
        onPageIntersect: vi.fn(),
        onSearchHighlightReady: vi.fn(),
        onSessionSnapshot: vi.fn(),
        onCanvasMouseDown: vi.fn(),
        onCanvasMouseMove: vi.fn(),
        onCanvasMouseUp: vi.fn(),
      },
    });
    flushSync();

    expect(view.getByText("Son dosyalar")).toBeTruthy();
    expect(view.getByText("moved.pdf")).toBeTruthy();
    expect(view.getByText("Bulunamadı")).toBeTruthy();
  });
});
