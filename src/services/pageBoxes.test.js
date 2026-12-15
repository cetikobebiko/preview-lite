import { describe, expect, it } from "vitest";
import {
  buildPageBoxEdit,
  formatBox,
  fromUserUnits,
  marginsFromNormalized,
  pagesForScope,
  toUserUnits,
} from "./pageBoxes.js";

describe("page-box editing helpers", () => {
  it("converts between pt, mm and user units", () => {
    expect(toUserUnits(25.4, "mm")).toBeCloseTo(72);
    expect(fromUserUnits(72, "mm")).toBeCloseTo(25.4);
    expect(toUserUnits(10, "pt", 2)).toBe(5);
    expect(fromUserUnits(5, "pt", 2)).toBe(10);
    expect(fromUserUnits(36, "mm", 2)).toBeCloseTo(25.4);
  });

  it("selects physical pages for the current page, all, odd, even and a range", () => {
    const pageOrder = [2, 0, 1, 3];
    const options = { current: 1, pageCount: 4, pageOrder, rangeText: "2-3" };
    expect(pagesForScope("current", options)).toEqual({ ok: true, pages: [1] });
    expect(pagesForScope("all", options)).toEqual({ ok: true, pages: [2, 0, 1, 3] });
    // Odd/even count displayed pages from 1.
    expect(pagesForScope("odd", options)).toEqual({ ok: true, pages: [2, 1] });
    expect(pagesForScope("even", options)).toEqual({ ok: true, pages: [0, 3] });
    expect(pagesForScope("range", options)).toEqual({ ok: true, pages: [0, 1] });
    expect(pagesForScope("range", { ...options, rangeText: "9" }).ok).toBe(false);
    expect(pagesForScope("even", { pageCount: 1 }).ok).toBe(false);
    expect(pagesForScope("all", { pageCount: 0 }).ok).toBe(false);
  });

  it("derives margins from a box's displayed rectangle", () => {
    const margins = marginsFromNormalized([0.1, 0.2, 0.5, 0.6], [200, 100]);
    expect(margins.top).toBeCloseTo(20);
    expect(margins.right).toBeCloseTo(80);
    expect(margins.bottom).toBeCloseTo(20);
    expect(margins.left).toBeCloseTo(20);
  });

  it("builds one change per edit for every mode", () => {
    const pages = [0, 2];
    const margins = { top: 10, right: 0, bottom: "5", left: 2.5 };
    expect(buildPageBoxEdit({ pages, box: "crop", mode: "margins", margins })).toEqual({
      ok: true,
      edit: { pages, changes: [{ box: "crop", spec: { kind: "margins", top: 10, right: 0, bottom: 5, left: 2.5 } }] },
    });
    const mm = buildPageBoxEdit({ pages, box: "trim", mode: "margins", margins: { top: 25.4, right: 0, bottom: 0, left: 0 }, unit: "mm", userUnit: 2 });
    expect(mm.edit.changes[0].spec.top).toBeCloseTo(36);
    expect(buildPageBoxEdit({ pages, box: "art", mode: "draw", rect: { x: 0.1, y: 0.2, width: 0.95, height: 0.3 } }).edit.changes[0].spec)
      .toEqual({ kind: "normalized", x: 0.1, y: 0.2, width: 0.9, height: 0.3 });
    expect(buildPageBoxEdit({ pages, box: "crop", mode: "content", contentMargin: 3 }).edit.changes[0].spec)
      .toEqual({ kind: "contentBounds", margin: 3 });
    expect(buildPageBoxEdit({ pages, box: "bleed", mode: "clear" }).edit.changes[0].spec).toEqual({ kind: "clear" });
  });

  it("refuses incomplete forms before anything is sent", () => {
    expect(buildPageBoxEdit({ pages: [], box: "crop", mode: "clear" }).ok).toBe(false);
    expect(buildPageBoxEdit({ pages: [0], box: "media", mode: "clear" }).ok).toBe(false);
    expect(buildPageBoxEdit({ pages: [0], box: "crop", mode: "margins", margins: { top: "x", right: 0, bottom: 0, left: 0 } }).ok).toBe(false);
    expect(buildPageBoxEdit({ pages: [0], box: "crop", mode: "draw", rect: null }).ok).toBe(false);
    expect(buildPageBoxEdit({ pages: [0], box: "crop", mode: "content", contentMargin: -1 }).ok).toBe(false);
  });

  it("formats a box in the chosen unit", () => {
    expect(formatBox([0, 0, 612, 792])).toBe("0, 0 – 612, 792 (612 × 792 pt)");
    expect(formatBox([0, 0, 72, 72], "mm")).toBe("0, 0 – 25.4, 25.4 (25.4 × 25.4 mm)");
    expect(formatBox(null)).toBe("—");
  });
});
