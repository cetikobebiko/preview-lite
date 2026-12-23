import { describe, expect, it } from "vitest";
import {
  clampNormalizedWidgetRect,
  computeAlignmentMoveOps,
  rectsIntersect,
  resolveDuplicateTargetPages,
  translateWidgetsInsidePage,
} from "./formAlignment.js";

function w(annot_index, field_name, x, y, width, height) {
  return { annot_index, field_name, normalized_rect: { x, y, width, height } };
}

describe("formAlignment", () => {
  it("clamps widget rectangles inside the unit page square", () => {
    expect(clampNormalizedWidgetRect({ x: -0.2, y: 0.95, width: 0.2, height: 0.1 })).toEqual({
      x: 0,
      y: 0.9,
      width: 0.2,
      height: 0.1,
    });
    expect(clampNormalizedWidgetRect({ x: 0.5, y: 0.5, width: 0, height: -1 })).toEqual({
      x: 0.5,
      y: 0.5,
      width: 0.001,
      height: 0.001,
    });
  });

  it("detects marquee intersections accurately", () => {
    const marquee = { x: 0.2, y: 0.2, width: 0.3, height: 0.3 };
    expect(rectsIntersect({ x: 0.1, y: 0.1, width: 0.15, height: 0.15 }, marquee)).toBe(true);
    expect(rectsIntersect({ x: 0.3, y: 0.3, width: 0.1, height: 0.1 }, marquee)).toBe(true);
    expect(rectsIntersect({ x: 0.6, y: 0.2, width: 0.1, height: 0.1 }, marquee)).toBe(false);
    expect(rectsIntersect({ x: 0.2, y: 0.6, width: 0.1, height: 0.1 }, marquee)).toBe(false);
  });

  it("translates a multi-selection group without collapsing spacing at page edges", () => {
    const group = [
      w(0, "a", 0.1, 0.2, 0.2, 0.1),
      w(1, "b", 0.6, 0.4, 0.2, 0.1),
    ];
    // Pushing far right stops when rightmost (0.8) hits 1.0 -> dx clamped to +0.2.
    const moved = translateWidgetsInsidePage(group, 0.5, -0.5);
    expect(moved.get(0).x).toBeCloseTo(0.3, 9);
    expect(moved.get(1).x).toBeCloseTo(0.8, 9);
    // Pushing far up stops when topmost (0.2) hits 0 -> dy clamped to -0.2.
    expect(moved.get(0).y).toBeCloseTo(0, 9);
    expect(moved.get(1).y).toBeCloseTo(0.2, 9);
  });

  it("computes all 6 alignments and omits unchanged widgets", () => {
    const widgets = [
      w(0, "a", 0.1, 0.2, 0.2, 0.1),
      w(1, "b", 0.5, 0.6, 0.3, 0.2),
    ];

    const left = computeAlignmentMoveOps(2, widgets, "left");
    expect(left).toHaveLength(1);
    expect(left[0]).toMatchObject({ op: "move", pageIndex: 2, annotIndex: 1, fieldName: "b" });
    expect(left[0].normalizedRect.x).toBeCloseTo(0.1, 9);

    const right = computeAlignmentMoveOps(2, widgets, "right");
    expect(right).toHaveLength(1);
    expect(right[0].annotIndex).toBe(0);
    expect(right[0].normalizedRect.x).toBeCloseTo(0.6, 9);

    // Bounding box X: [0.1, 0.8] -> mid = 0.45
    const centerH = computeAlignmentMoveOps(2, widgets, "center-h");
    expect(centerH).toHaveLength(2);
    expect(centerH[0].normalizedRect.x).toBeCloseTo(0.35, 9);
    expect(centerH[1].normalizedRect.x).toBeCloseTo(0.3, 9);

    const top = computeAlignmentMoveOps(2, widgets, "top");
    expect(top).toHaveLength(1);
    expect(top[0].normalizedRect.y).toBeCloseTo(0.2, 9);

    const bottom = computeAlignmentMoveOps(2, widgets, "bottom");
    expect(bottom).toHaveLength(1);
    expect(bottom[0].normalizedRect.y).toBeCloseTo(0.7, 9);

    // Bounding box Y: [0.2, 0.8] -> mid = 0.5
    const centerV = computeAlignmentMoveOps(2, widgets, "center-v");
    expect(centerV).toHaveLength(2);
    expect(centerV[0].normalizedRect.y).toBeCloseTo(0.45, 9);
    expect(centerV[1].normalizedRect.y).toBeCloseTo(0.4, 9);
  });

  it("distributes 3+ widgets evenly and ignores distribute for <3 widgets", () => {
    const two = [w(0, "a", 0.1, 0.1, 0.1, 0.1), w(1, "b", 0.7, 0.7, 0.1, 0.1)];
    expect(computeAlignmentMoveOps(0, two, "distribute-h")).toEqual([]);
    expect(computeAlignmentMoveOps(0, two, "distribute-v")).toEqual([]);

    const three = [
      w(0, "first", 0.1, 0.1, 0.1, 0.1),
      w(1, "middle", 0.25, 0.6, 0.1, 0.1),
      w(2, "last", 0.7, 0.7, 0.1, 0.1),
    ];
    // Horizontal span 0.1..0.8 (0.7), total width 0.3 -> gap 0.2 -> middle goes to 0.4
    const dh = computeAlignmentMoveOps(0, three, "distribute-h");
    expect(dh).toHaveLength(1);
    expect(dh[0].annotIndex).toBe(1);
    expect(dh[0].normalizedRect.x).toBeCloseTo(0.4, 9);

    // Vertical span 0.1..0.8 (0.7), total height 0.3 -> gap 0.2 -> middle goes to 0.4
    const dv = computeAlignmentMoveOps(0, three, "distribute-v");
    expect(dv).toHaveLength(1);
    expect(dv[0].annotIndex).toBe(1);
    expect(dv[0].normalizedRect.y).toBeCloseTo(0.4, 9);
  });

  it("matches width, height, or both anchored to the primary widget and clamps inside page", () => {
    const widgets = [
      w(0, "anchor", 0.1, 0.1, 0.3, 0.15),
      w(1, "edge", 0.85, 0.9, 0.1, 0.05),
    ];
    const sameW = computeAlignmentMoveOps(0, widgets, "same-width", 0);
    expect(sameW).toHaveLength(1);
    expect(sameW[0].normalizedRect.width).toBeCloseTo(0.3, 9);
    // Clamped so x + width <= 1
    expect(sameW[0].normalizedRect.x).toBeCloseTo(0.7, 9);

    const sameH = computeAlignmentMoveOps(0, widgets, "same-height", 0);
    expect(sameH).toHaveLength(1);
    expect(sameH[0].normalizedRect.height).toBeCloseTo(0.15, 9);
    expect(sameH[0].normalizedRect.y).toBeCloseTo(0.85, 9);

    const sameSize = computeAlignmentMoveOps(0, widgets, "same-size", 1);
    expect(sameSize).toHaveLength(1);
    expect(sameSize[0].annotIndex).toBe(0);
    expect(sameSize[0].normalizedRect.width).toBeCloseTo(0.1, 9);
    expect(sameSize[0].normalizedRect.height).toBeCloseTo(0.05, 9);
  });

  it("resolves duplicate target pages across scopes, pageOrder, and limits", () => {
    expect(resolveDuplicateTargetPages("all", { currentPageIndex: 0, pageCount: 4 })).toEqual({
      ok: true,
      pages: [1, 2, 3],
    });
    expect(resolveDuplicateTargetPages("odd", { currentPageIndex: 0, pageCount: 5 })).toEqual({
      ok: true,
      pages: [2, 4],
    });
    expect(resolveDuplicateTargetPages("even", { currentPageIndex: 1, pageCount: 5 })).toEqual({
      ok: true,
      pages: [3],
    });
    // Custom range excludes current page automatically and maps via pageOrder
    expect(
      resolveDuplicateTargetPages("range", {
        currentPageIndex: 2,
        pageCount: 4,
        pageOrder: [3, 2, 1, 0],
        rangeText: "1-3",
      }),
    ).toEqual({
      ok: true,
      pages: [3, 1],
    });
    // Empty after excluding source page
    expect(
      resolveDuplicateTargetPages("range", {
        currentPageIndex: 0,
        pageCount: 3,
        rangeText: "1",
      }).ok,
    ).toBe(false);
    // Exceeds MAX_DUPLICATE_TARGET_PAGES (500)
    expect(
      resolveDuplicateTargetPages("all", {
        currentPageIndex: 0,
        pageCount: 505,
      }).ok,
    ).toBe(false);
  });
});
