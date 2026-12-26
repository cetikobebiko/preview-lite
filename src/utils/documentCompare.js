import {
  clampNormalizedRect,
  composeRenderedPageRotation,
  rotateNormalizedRectForViewport,
} from "./pdfGeometry.js";

export const COMPARE_MODE_OPTIONS = Object.freeze([
  Object.freeze({ value: "both", label: "Metin + Görsel" }),
  Object.freeze({ value: "text", label: "Yalnız Metin" }),
  Object.freeze({ value: "visual", label: "Yalnız Görsel" }),
]);

export const COMPARE_KIND_LABELS = Object.freeze({
  inserted: "Eklendi",
  deleted: "Silindi",
  replaced: "Değişti",
  visual: "Görsel fark",
});

/** The side of a change that belongs to the open document. */
export function currentSide(change, currentIsOld) {
  return currentIsOld ? change.old : change.new;
}

/** The side of a change that belongs to the chosen file. */
export function otherSide(change, currentIsOld) {
  return currentIsOld ? change.new : change.old;
}

/**
 * Highlights on the open document's pages, keyed by physical page index.
 * - Text highlights keep `intrinsicRotation` (normalized in unrotated effective_box space).
 * - Visual region highlights are already normalized in PDFium's rendered display space
 *   (CropBox + intrinsic /Rotate already applied), so `intrinsicRotation` is always `0`.
 */
export function buildCompareHighlightsByPage(result) {
  const byPage = {};
  if (!result) return byPage;

  if (Array.isArray(result.changes)) {
    result.changes.forEach((change, changeIndex) => {
      const side = currentSide(change, result.currentIsOld);
      if (!side || typeof side.pageIndex !== "number") return;
      const rects = side.rects?.length > 0 ? side.rects : side.near ? [side.near] : [];
      const marker = !(side.rects?.length > 0);
      for (const rect of rects) {
        (byPage[side.pageIndex] ??= []).push({
          id: `text:${changeIndex}`,
          source: "text",
          x: rect.x,
          y: rect.y,
          width: rect.width,
          height: rect.height,
          intrinsicRotation: side.intrinsicRotation ?? 0,
          kind: change.kind,
          marker,
          changeIndex,
          regionIndex: null,
        });
      }
    });
  }

  if (Array.isArray(result.visual?.pages)) {
    for (const page of result.visual.pages) {
      if (!page || typeof page.pageIndex !== "number" || !Array.isArray(page.regions)) continue;
      page.regions.forEach((rect, regionIndex) => {
        (byPage[page.pageIndex] ??= []).push({
          id: `visual:${page.pageIndex}:${regionIndex}`,
          source: "visual",
          x: rect.x,
          y: rect.y,
          width: rect.width,
          height: rect.height,
          intrinsicRotation: 0,
          kind: "visual",
          marker: false,
          changeIndex: null,
          regionIndex,
        });
      });
    }
  }

  return byPage;
}

/**
 * One page's highlights in viewport space for the viewer's rotation.
 * Backward-compatible with 3-arg calls; optional 4th arg `{ filter = "all", activeId = null }`.
 */
export function selectCompareHighlights(
  highlightsByPage,
  pageIndex,
  viewerRotation = 0,
  options = {},
) {
  const logicals = highlightsByPage?.[pageIndex];
  if (!Array.isArray(logicals) || logicals.length === 0) return [];
  const filter = options?.filter ?? "all";
  const activeId = options?.activeId ?? null;
  const out = [];
  for (const rect of logicals) {
    const source = rect.source ?? (rect.kind === "visual" ? "visual" : "text");
    if (filter === "text" && source !== "text") continue;
    if (filter === "visual" && source !== "visual") continue;
    // Visual rects already include PDFium's intrinsic /Rotate + CropBox; never double-rotate.
    const rotation =
      source === "visual"
        ? composeRenderedPageRotation(0, viewerRotation)
        : composeRenderedPageRotation(rect.intrinsicRotation ?? 0, viewerRotation);
    const rotated = rotateNormalizedRectForViewport(rect, rotation);
    const clamped = rotated && clampNormalizedRect(rotated);
    if (!clamped) continue;
    const id = rect.id ?? null;
    out.push({
      ...clamped,
      id,
      source,
      kind: rect.kind,
      marker: Boolean(rect.marker),
      changeIndex: rect.changeIndex ?? null,
      regionIndex: rect.regionIndex ?? null,
      active: Boolean(activeId && id && id === activeId),
    });
  }
  return out;
}

/**
 * Unified list items for the compare panel: text changes, visual diff regions, and
 * zero-region size-mismatch pages, sorted by ascending `pageIndex` with text items
 * preceding visual items on the same page.
 */
export function buildCompareChangeItems(result) {
  if (!result) return [];
  const items = [];

  if (Array.isArray(result.changes)) {
    result.changes.forEach((change, changeIndex) => {
      const mine = currentSide(change, result.currentIsOld);
      const theirs = otherSide(change, result.currentIsOld);
      if (!mine || typeof mine.pageIndex !== "number") return;
      items.push({
        id: `text:${changeIndex}`,
        source: "text",
        kind: change.kind,
        pageIndex: mine.pageIndex,
        otherPageIndex: typeof theirs?.pageIndex === "number" ? theirs.pageIndex : mine.pageIndex,
        changeIndex,
        change,
        oldText: change.old?.text ?? "",
        newText: change.new?.text ?? "",
        regionIndex: null,
        totalPageRegions: 0,
        rect: null,
        sizeMismatch: false,
        currentPageSizePt: null,
        otherPageSizePt: null,
      });
    });
  }

  if (Array.isArray(result.visual?.pages)) {
    for (const page of result.visual.pages) {
      if (!page || typeof page.pageIndex !== "number") continue;
      const regions = Array.isArray(page.regions) ? page.regions : [];
      if (regions.length > 0) {
        regions.forEach((rect, regionIndex) => {
          items.push({
            id: `visual:${page.pageIndex}:${regionIndex}`,
            source: "visual",
            kind: "visual",
            pageIndex: page.pageIndex,
            otherPageIndex: page.pageIndex,
            changeIndex: null,
            change: null,
            oldText: "",
            newText: "",
            regionIndex,
            totalPageRegions: page.totalRegions ?? regions.length,
            rect,
            sizeMismatch: Boolean(page.sizeMismatch),
            currentPageSizePt: page.currentPageSizePt ?? null,
            otherPageSizePt: page.otherPageSizePt ?? null,
          });
        });
      } else if (page.sizeMismatch) {
        items.push({
          id: `visual:${page.pageIndex}:size`,
          source: "visual",
          kind: "visual",
          pageIndex: page.pageIndex,
          otherPageIndex: page.pageIndex,
          changeIndex: null,
          change: null,
          oldText: "",
          newText: "",
          regionIndex: null,
          totalPageRegions: page.totalRegions ?? 0,
          rect: null,
          sizeMismatch: true,
          currentPageSizePt: page.currentPageSizePt ?? null,
          otherPageSizePt: page.otherPageSizePt ?? null,
        });
      }
    }
  }

  items.sort((a, b) => {
    if (a.pageIndex !== b.pageIndex) return a.pageIndex - b.pageIndex;
    if (a.source !== b.source) return a.source === "text" ? -1 : 1;
    if (a.source === "text") return (a.changeIndex ?? 0) - (b.changeIndex ?? 0);
    return (a.regionIndex ?? -1) - (b.regionIndex ?? -1);
  });

  return items;
}
