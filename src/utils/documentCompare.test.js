import { describe, expect, it } from "vitest";
import {
  buildCompareChangeItems,
  buildCompareHighlightsByPage,
  COMPARE_KIND_LABELS,
  COMPARE_MODE_OPTIONS,
  currentSide,
  otherSide,
  selectCompareHighlights,
} from "./documentCompare.js";

const rect = (x, y, width = 0.1, height = 0.02) => ({ x, y, width, height });
const side = (pageIndex, rects, near = null, intrinsicRotation = 0) => ({
  text: "",
  textTruncated: false,
  pageIndex,
  intrinsicRotation,
  rects,
  near,
});

const result = (currentIsOld, extra = {}) => ({
  mode: "both",
  currentIsOld,
  oldPageCount: 4,
  newPageCount: 4,
  totalChanges: 2,
  oldWords: 4,
  newWords: 5,
  changes: [
    { kind: "replaced", old: side(0, [rect(0.1, 0.1)]), new: side(1, [rect(0.2, 0.2)]) },
    { kind: "inserted", old: side(2, [], rect(0.3, 0.3)), new: side(3, [rect(0.4, 0.4)]) },
  ],
  visual: null,
  ...extra,
});

describe("document compare constants", () => {
  it("exposes mode options and visual kind label", () => {
    expect(COMPARE_MODE_OPTIONS.map((o) => o.value)).toEqual(["both", "text", "visual"]);
    expect(COMPARE_KIND_LABELS.visual).toBe("Görsel fark");
  });
});

describe("document compare highlights", () => {
  it("picks the open document's side of each change", () => {
    const change = result(true).changes[0];
    expect(currentSide(change, true)).toBe(change.old);
    expect(otherSide(change, true)).toBe(change.new);
    expect(currentSide(change, false)).toBe(change.new);
  });

  it("highlights the open document's words, marks other-file words, and includes visual regions", () => {
    const withVisual = result(false, {
      visual: {
        pages: [
          {
            pageIndex: 1,
            regions: [rect(0.5, 0.6, 0.2, 0.15)],
            totalRegions: 1,
            sizeMismatch: false,
            currentPageSizePt: [595, 842],
            otherPageSizePt: [595, 842],
          },
        ],
        changedPages: 1,
        totalRegions: 1,
        comparedPages: 4,
        totalPairedPages: 4,
        truncatedPages: false,
        truncatedRegions: false,
        sizeMismatchPages: 0,
        extraPagesInCurrent: 0,
        extraPagesInOther: 0,
      },
    });
    expect(buildCompareHighlightsByPage(withVisual)).toEqual({
      1: [
        {
          id: "text:0",
          source: "text",
          ...rect(0.2, 0.2),
          intrinsicRotation: 0,
          kind: "replaced",
          marker: false,
          changeIndex: 0,
          regionIndex: null,
        },
        {
          id: "visual:1:0",
          source: "visual",
          ...rect(0.5, 0.6, 0.2, 0.15),
          intrinsicRotation: 0,
          kind: "visual",
          marker: false,
          changeIndex: null,
          regionIndex: 0,
        },
      ],
      3: [
        {
          id: "text:1",
          source: "text",
          ...rect(0.4, 0.4),
          intrinsicRotation: 0,
          kind: "inserted",
          marker: false,
          changeIndex: 1,
          regionIndex: null,
        },
      ],
    });

    const asOld = buildCompareHighlightsByPage(result(true));
    expect(asOld[2]).toEqual([
      {
        id: "text:1",
        source: "text",
        ...rect(0.3, 0.3),
        intrinsicRotation: 0,
        kind: "inserted",
        marker: true,
        changeIndex: 1,
        regionIndex: null,
      },
    ]);
    expect(buildCompareHighlightsByPage(null)).toEqual({});
  });

  it("rotates text highlights with intrinsic + viewer rotation and NEVER double-rotates visual regions on /Rotate pages", () => {
    const byPage = {
      0: [
        {
          id: "text:0",
          source: "text",
          ...rect(0.1, 0.2),
          intrinsicRotation: 90,
          kind: "deleted",
          marker: false,
          changeIndex: 4,
          regionIndex: null,
        },
        {
          id: "visual:0:0",
          source: "visual",
          ...rect(0.1, 0.2, 0.3, 0.1),
          // Even if a caller accidentally sets intrinsicRotation, visual rects are in
          // PDFium display space so only viewerRotation applies.
          intrinsicRotation: 90,
          kind: "visual",
          marker: false,
          changeIndex: null,
          regionIndex: 0,
        },
      ],
    };

    // Viewer rotation 0: text gets intrinsic 90, visual stays unrotated (display space).
    const at0 = selectCompareHighlights(byPage, 0, 0);
    expect(at0[0]).toMatchObject({
      id: "text:0",
      source: "text",
      x: 0.78,
      y: 0.1,
      width: 0.02,
      height: 0.1,
      kind: "deleted",
      changeIndex: 4,
      active: false,
    });
    expect(at0[1]).toMatchObject({
      id: "visual:0:0",
      source: "visual",
      x: 0.1,
      y: 0.2,
      width: 0.3,
      height: 0.1,
      kind: "visual",
      regionIndex: 0,
      active: false,
    });

    // Viewer rotation 90: visual rotates ONCE by 90° (not 180°).
    const at90 = selectCompareHighlights(byPage, 0, 90);
    expect(at90[1]).toMatchObject({
      id: "visual:0:0",
      source: "visual",
      x: 0.7,
      y: 0.1,
      width: 0.1,
      height: 0.3,
    });

    // Viewer rotation 270: text (90+270=0) returns to original; visual rotates by 270°.
    const at270 = selectCompareHighlights(byPage, 0, 270);
    expect(at270[0]).toMatchObject({ x: 0.1, y: 0.2, kind: "deleted", changeIndex: 4 });
    expect(at270[1]).toMatchObject({ x: 0.2, y: 0.6, width: 0.1, height: 0.3 });

    expect(selectCompareHighlights(byPage, 1, 0)).toEqual([]);
  });

  it("filters highlights by source and marks only the activeId item", () => {
    const byPage = buildCompareHighlightsByPage(
      result(false, {
        visual: {
          pages: [
            {
              pageIndex: 1,
              regions: [rect(0.5, 0.5, 0.2, 0.1), rect(0.1, 0.8, 0.2, 0.1)],
              totalRegions: 2,
              sizeMismatch: false,
              currentPageSizePt: [595, 842],
              otherPageSizePt: [595, 842],
            },
          ],
        },
      }),
    );

    const textOnly = selectCompareHighlights(byPage, 1, 0, { filter: "text", activeId: "text:0" });
    expect(textOnly).toHaveLength(1);
    expect(textOnly[0]).toMatchObject({ id: "text:0", source: "text", active: true });

    const visualOnly = selectCompareHighlights(byPage, 1, 0, { filter: "visual", activeId: "visual:1:1" });
    expect(visualOnly).toHaveLength(2);
    expect(visualOnly[0]).toMatchObject({ id: "visual:1:0", source: "visual", active: false });
    expect(visualOnly[1]).toMatchObject({ id: "visual:1:1", source: "visual", active: true });

    const all = selectCompareHighlights(byPage, 1, 0, { filter: "all", activeId: "visual:1:0" });
    expect(all.map((h) => [h.id, h.active])).toEqual([
      ["text:0", false],
      ["visual:1:0", true],
      ["visual:1:1", false],
    ]);
  });
});

describe("buildCompareChangeItems", () => {
  it("merges text changes, visual regions, and zero-region size-mismatch pages sorted by pageIndex with text first", () => {
    const comparison = {
      mode: "both",
      currentIsOld: false,
      totalChanges: 2,
      oldWords: 10,
      newWords: 10,
      changes: [
        {
          kind: "inserted",
          old: { ...side(2, []), text: "" },
          new: { ...side(2, [rect(0.1, 0.1)]), text: "later" },
        },
        {
          kind: "replaced",
          old: { ...side(0, []), text: "old" },
          new: { ...side(0, [rect(0.2, 0.2)]), text: "new" },
        },
      ],
      visual: {
        pages: [
          {
            pageIndex: 0,
            regions: [rect(0.3, 0.3, 0.2, 0.2), rect(0.6, 0.6, 0.1, 0.1)],
            totalRegions: 2,
            sizeMismatch: true,
            currentPageSizePt: [595, 842],
            otherPageSizePt: [612, 792],
          },
          {
            pageIndex: 1,
            regions: [],
            totalRegions: 0,
            sizeMismatch: true,
            currentPageSizePt: [595, 842],
            otherPageSizePt: [842, 595],
          },
          {
            pageIndex: 2,
            regions: [rect(0.1, 0.5, 0.2, 0.2)],
            totalRegions: 1,
            sizeMismatch: false,
            currentPageSizePt: [595, 842],
            otherPageSizePt: [595, 842],
          },
        ],
      },
    };

    const items = buildCompareChangeItems(comparison);
    expect(items.map((item) => ({ id: item.id, source: item.source, pageIndex: item.pageIndex, sizeMismatch: item.sizeMismatch }))).toEqual([
      { id: "text:1", source: "text", pageIndex: 0, sizeMismatch: false },
      { id: "visual:0:0", source: "visual", pageIndex: 0, sizeMismatch: true },
      { id: "visual:0:1", source: "visual", pageIndex: 0, sizeMismatch: true },
      { id: "visual:1:size", source: "visual", pageIndex: 1, sizeMismatch: true },
      { id: "text:0", source: "text", pageIndex: 2, sizeMismatch: false },
      { id: "visual:2:0", source: "visual", pageIndex: 2, sizeMismatch: false },
    ]);
    expect(buildCompareChangeItems(null)).toEqual([]);
  });
});
