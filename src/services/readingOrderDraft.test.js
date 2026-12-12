import { describe, expect, it } from "vitest";
import { itemLabel, moveOnto, readingOrderEdit, swapWithSibling } from "./readingOrderDraft.js";

// Document "1 0" (not listed) → H1 "2 0", L "3 0" (→ LI "4 0", LI "5 0"), P "6 0".
// "6 0"'s next sibling "9 0" is on another page, so it is not linked.
const page = () => [
  { id: "2 0", parentId: "1 0", structureType: "H1", mappedType: "H1", depth: 0, order: 1, previousSibling: null, nextSibling: "3 0", rects: [] },
  { id: "3 0", parentId: "1 0", structureType: "L", mappedType: "L", depth: 0, order: 2, previousSibling: "2 0", nextSibling: "6 0", rects: [] },
  { id: "4 0", parentId: "3 0", structureType: "LI", mappedType: "LI", depth: 1, order: 3, previousSibling: null, nextSibling: "5 0", rects: [] },
  { id: "5 0", parentId: "3 0", structureType: "LI", mappedType: "LI", depth: 1, order: 4, previousSibling: "4 0", nextSibling: null, rects: [] },
  { id: "6 0", parentId: "1 0", structureType: "P", mappedType: "P", depth: 0, order: 5, previousSibling: "3 0", nextSibling: null, rects: [] },
];
const ids = (items) => items.map((item) => item.id);

describe("swapWithSibling", () => {
  it("moves a whole subtree past its sibling and records one backend move", () => {
    const result = swapWithSibling(page(), "6 0", -1);
    expect(ids(result.items)).toEqual(["2 0", "6 0", "3 0", "4 0", "5 0"]);
    expect(result.items.map((item) => item.order)).toEqual([1, 2, 3, 4, 5]);
    expect(result.move).toEqual({ parent: "1 0", first: "3 0", second: "6 0" });
    const byId = Object.fromEntries(result.items.map((item) => [item.id, item]));
    expect(byId["6 0"]).toMatchObject({ previousSibling: "2 0", nextSibling: "3 0" });
    expect(byId["3 0"]).toMatchObject({ previousSibling: "6 0", nextSibling: null });
    expect(byId["2 0"].nextSibling).toBe("6 0");
  });

  it("swaps nested siblings inside their parent only", () => {
    const result = swapWithSibling(page(), "4 0", 1);
    expect(ids(result.items)).toEqual(["2 0", "3 0", "5 0", "4 0", "6 0"]);
    expect(result.move).toEqual({ parent: "3 0", first: "4 0", second: "5 0" });
  });

  it("refuses at the ends and for unknown items", () => {
    expect(swapWithSibling(page(), "2 0", -1)).toBeNull();
    expect(swapWithSibling(page(), "6 0", 1)).toBeNull();
    expect(swapWithSibling(page(), "4 0", -1)).toBeNull();
    expect(swapWithSibling(page(), "99 0", 1)).toBeNull();
  });

  it("is undone by the opposite move", () => {
    const there = swapWithSibling(page(), "2 0", 1);
    const back = swapWithSibling(there.items, "2 0", -1);
    expect(back.items).toEqual(page());
  });
});

describe("moveOnto", () => {
  it("drags an item onto a sibling through adjacent swaps", () => {
    const result = moveOnto(page(), "6 0", "2 0");
    expect(ids(result.items)).toEqual(["6 0", "2 0", "3 0", "4 0", "5 0"]);
    expect(result.moves).toEqual([
      { parent: "1 0", first: "3 0", second: "6 0" },
      { parent: "1 0", first: "2 0", second: "6 0" },
    ]);
  });

  it("does not move onto an item of another parent", () => {
    expect(moveOnto(page(), "4 0", "6 0")).toBeNull();
    expect(moveOnto(page(), "2 0", "2 0")).toBeNull();
  });
});

describe("readingOrderEdit", () => {
  it("builds the backend edit with tab orders sorted by page", () => {
    expect(readingOrderEdit([{ parent: "1 0", first: "2 0", second: "3 0", extra: true }], { 3: "R", 0: "S" })).toEqual({
      moves: [{ parent: "1 0", first: "2 0", second: "3 0" }],
      tabs: [{ pageIndex: 0, order: "S" }, { pageIndex: 3, order: "R" }],
    });
  });

  it("labels role-mapped items with both types", () => {
    expect(itemLabel({ structureType: "Text body", mappedType: "P" })).toBe("P (Text body)");
    expect(itemLabel({ structureType: "H1", mappedType: "H1" })).toBe("H1");
    expect(itemLabel({ structureType: "Custom", mappedType: null })).toBe("Custom");
  });
});
