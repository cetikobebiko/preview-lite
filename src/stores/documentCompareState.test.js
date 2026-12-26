import { describe, expect, it, vi } from "vitest";
import { createDocumentCompareState } from "./documentCompareState.svelte.js";

const comparison = {
  mode: "both",
  currentIsOld: false,
  oldPageCount: 2,
  newPageCount: 2,
  totalChanges: 1,
  oldWords: 2,
  newWords: 2,
  changes: [{
    kind: "replaced",
    old: { text: "a", textTruncated: false, pageIndex: 0, intrinsicRotation: 0, rects: [], near: null },
    new: { text: "b", textTruncated: false, pageIndex: 0, intrinsicRotation: 0, rects: [{ x: 0.1, y: 0.1, width: 0.1, height: 0.1 }], near: null },
  }],
  visual: {
    pages: [{
      pageIndex: 1,
      regions: [{ x: 0.2, y: 0.3, width: 0.2, height: 0.1 }],
      totalRegions: 1,
      sizeMismatch: false,
      currentPageSizePt: [595, 842],
      otherPageSizePt: [595, 842],
    }],
    changedPages: 1,
    totalRegions: 1,
    comparedPages: 2,
    totalPairedPages: 2,
    truncatedPages: false,
    truncatedRegions: false,
    sizeMismatchPages: 0,
    extraPagesInCurrent: 0,
    extraPagesInOther: 0,
  },
};

const job = (promise) => ({ jobId: "job", promise, cancel: vi.fn() });

describe("document compare state", () => {
  it("keeps a result only for the document version it was computed for and passes mode", async () => {
    const state = createDocumentCompareState();
    expect(state.mode).toBe("both");
    expect(state.filter).toBe("all");
    expect(state.activeItemId).toBeNull();

    state.otherPath = "/v1.pdf";
    state.currentIsOld = false;
    state.mode = "visual";
    state.filter = "text";
    state.selectItem("text:0");

    const start = vi.fn(() => job(Promise.resolve(comparison)));
    await state.run(start, "session-1", 3);
    expect(start).toHaveBeenCalledWith("session-1", 3, "/v1.pdf", false, "visual");
    expect(state.filter).toBe("all");
    expect(state.activeItemId).toBeNull();
    expect(state.resultFor("session-1", 3)).toEqual(comparison);
    expect(Object.keys(state.highlightsFor("session-1", 3))).toEqual(["0", "1"]);
    expect(state.resultFor("session-1", 4)).toBeNull();
    expect(state.highlightsFor("session-2", 3)).toBeNull();
    expect(state.isComparing).toBe(false);
  });

  it("validates mode and filter values and manages activeItemId selection", () => {
    const state = createDocumentCompareState();
    state.mode = "invalid";
    expect(state.mode).toBe("both");
    state.mode = "text";
    expect(state.mode).toBe("text");

    state.filter = "bogus";
    expect(state.filter).toBe("all");
    state.filter = "visual";
    expect(state.filter).toBe("visual");

    state.selectItem("visual:1:0");
    expect(state.activeItemId).toBe("visual:1:0");
    state.selectItem(null);
    expect(state.activeItemId).toBeNull();
  });

  it("does not start without a file and reports failures but not cancellations", async () => {
    const state = createDocumentCompareState();
    const start = vi.fn();
    await state.run(start, "session-1", 1);
    expect(start).not.toHaveBeenCalled();

    state.otherPath = "/v1.pdf";
    const failure = Object.assign(new Error("Seçilen PDF açılamadı"), { code: "SESSION_JOB_COMPARE_INPUT_OPEN_FAILED" });
    await state.run(() => job(Promise.reject(failure)), "session-1", 1);
    expect(state.error).toBe("Seçilen PDF açılamadı");

    const cancelled = Object.assign(new Error("iptal"), { code: "SESSION_JOB_CANCELLED" });
    await state.run(() => job(Promise.reject(cancelled)), "session-1", 1);
    expect(state.error).toBe("");
    expect(state.resultFor("session-1", 1)).toBeNull();
  });

  it("ignores a result that arrives after a reset, cancels the running job, and clears filter/activeItemId", async () => {
    const state = createDocumentCompareState();
    state.otherPath = "/v1.pdf";
    state.filter = "visual";
    state.selectItem("visual:0:0");
    let resolve;
    const running = job(new Promise((r) => { resolve = r; }));
    const done = state.run(() => running, "session-1", 1);
    expect(state.isComparing).toBe(true);
    state.filter = "text";
    state.selectItem("text:0");
    state.reset();
    expect(running.cancel).toHaveBeenCalled();
    expect(state.filter).toBe("all");
    expect(state.activeItemId).toBeNull();
    resolve(comparison);
    await done;
    expect(state.resultFor("session-1", 1)).toBeNull();
    expect(state.isComparing).toBe(false);
  });
});
