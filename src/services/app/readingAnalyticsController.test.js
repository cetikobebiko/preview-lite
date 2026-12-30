import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createReadingAnalyticsController } from "./readingAnalyticsController.js";
import { createInitialReadingAnalyticsState } from "../../stores/viewerState.svelte.js";

function createEventTargetHost() {
  const listeners = new Map();
  return {
    addEventListener(type, handler, options) {
      const key = `${type}:${Boolean(typeof options === "object" ? options?.capture : options)}`;
      if (!listeners.has(key)) listeners.set(key, new Set());
      listeners.get(key).add(handler);
    },
    removeEventListener(type, handler, options) {
      const key = `${type}:${Boolean(typeof options === "object" ? options?.capture : options)}`;
      listeners.get(key)?.delete(handler);
    },
    dispatch(type, { capture = false } = {}) {
      const key = `${type}:${Boolean(capture)}`;
      for (const handler of [...(listeners.get(key) ?? [])]) {
        handler({ type });
      }
    },
    listenerCount() {
      let total = 0;
      for (const set of listeners.values()) total += set.size;
      return total;
    },
  };
}

function createHarness(overrides = {}) {
  let currentTime = Date.parse("2026-12-30T10:00:00.000Z");
  const storage = new Map();
  const viewer = {
    readingTimeSeconds: 0,
    readingAnalytics: createInitialReadingAnalyticsState(),
  };
  const win = createEventTargetHost();
  const docTarget = createEventTargetHost();
  const doc = {
    hidden: false,
    visibilityState: "visible",
    hasFocus: () => true,
    addEventListener: docTarget.addEventListener,
    removeEventListener: docTarget.removeEventListener,
    dispatch: docTarget.dispatch,
    listenerCount: docTarget.listenerCount,
  };

  const getAnalytics = vi.fn((path) => {
    const entry = storage.get(path);
    return entry ? { ...entry } : null;
  });
  const saveAnalytics = vi.fn(async (path, entry) => {
    storage.set(path, { ...entry });
    return { ...entry };
  });
  const resetAnalytics = vi.fn(async (path) => {
    const existed = storage.delete(path);
    return existed;
  });
  const onError = vi.fn();

  const controller = createReadingAnalyticsController({
    viewer,
    getAnalytics,
    saveAnalytics,
    resetAnalytics,
    win,
    doc,
    now: () => currentTime,
    idleThresholdMs: 60_000,
    flushIntervalSeconds: 20,
    tickIntervalMs: 1_000,
    onError,
    ...overrides,
  });

  function advanceSeconds(seconds) {
    for (let i = 0; i < seconds; i += 1) {
      currentTime += 1_000;
      vi.advanceTimersByTime(1_000);
    }
  }

  return {
    controller,
    viewer,
    win,
    doc,
    storage,
    getAnalytics,
    saveAnalytics,
    resetAnalytics,
    onError,
    advanceSeconds,
    advanceClockMs: (ms) => { currentTime += ms; },
  };
}

describe("readingAnalyticsController", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("tracks active reading time, unique visited pages, and bounded periodic flushes (never every 1s)", () => {
    const { controller, viewer, saveAnalytics, advanceSeconds } = createHarness();
    controller.start();
    controller.syncDocument({ documentPath: "/docs/a.pdf", pageIndex: 49, totalPages: 100 });

    // Jumping straight to page 50 counts 1 unique visited page, not 50.
    expect(viewer.readingAnalytics.visitedPageCount).toBe(1);
    expect(viewer.readingAnalytics.status).toBe("active");

    advanceSeconds(19);
    expect(viewer.readingTimeSeconds).toBe(19);
    expect(viewer.readingAnalytics).toMatchObject({
      sessionSeconds: 19,
      totalSeconds: 19,
      sessionCount: 1,
      visitedPageCount: 1,
      status: "active",
      pauseReason: "none",
    });
    expect(saveAnalytics).not.toHaveBeenCalled();

    // 20th active second triggers the bounded periodic flush.
    advanceSeconds(1);
    expect(saveAnalytics).toHaveBeenCalledTimes(1);
    expect(saveAnalytics).toHaveBeenLastCalledWith("/docs/a.pdf", expect.objectContaining({
      totalReadingSeconds: 20,
      sessionCount: 1,
      visitedPageCount: 1,
      visitedPageRanges: "49",
    }));

    // Visiting a second unique page + revisiting page 49 does not double-count.
    controller.syncDocument({ documentPath: "/docs/a.pdf", pageIndex: 50, totalPages: 100 });
    controller.syncDocument({ documentPath: "/docs/a.pdf", pageIndex: 49, totalPages: 100 });
    expect(viewer.readingAnalytics.visitedPageCount).toBe(2);

    advanceSeconds(20);
    expect(saveAnalytics).toHaveBeenCalledTimes(2);
    expect(saveAnalytics).toHaveBeenLastCalledWith("/docs/a.pdf", expect.objectContaining({
      totalReadingSeconds: 40,
      visitedPageCount: 2,
      visitedPageRanges: "49-50",
    }));

    controller.stop();
  });

  it("pauses on hidden visibility and window blur, flushes immediately, and resumes on focus/visible", () => {
    const { controller, viewer, win, doc, saveAnalytics, advanceSeconds } = createHarness();
    controller.start();
    controller.syncDocument({ documentPath: "/docs/a.pdf", pageIndex: 0, totalPages: 10 });

    advanceSeconds(5);
    expect(viewer.readingTimeSeconds).toBe(5);
    expect(saveAnalytics).not.toHaveBeenCalled();

    // Window hidden -> pauses and flushes immediately.
    doc.hidden = true;
    doc.visibilityState = "hidden";
    doc.dispatch("visibilitychange");
    expect(viewer.readingAnalytics).toMatchObject({ status: "paused", pauseReason: "hidden" });
    expect(saveAnalytics).toHaveBeenCalledTimes(1);

    advanceSeconds(15);
    expect(viewer.readingTimeSeconds).toBe(5);

    // Visible again -> resumes.
    doc.hidden = false;
    doc.visibilityState = "visible";
    doc.dispatch("visibilitychange");
    expect(viewer.readingAnalytics).toMatchObject({ status: "active", pauseReason: "none" });

    advanceSeconds(3);
    expect(viewer.readingTimeSeconds).toBe(8);

    // Window blur -> pauses and flushes immediately.
    win.dispatch("blur");
    expect(viewer.readingAnalytics).toMatchObject({ status: "paused", pauseReason: "unfocused" });
    expect(saveAnalytics).toHaveBeenCalledTimes(2);

    advanceSeconds(10);
    expect(viewer.readingTimeSeconds).toBe(8);

    win.dispatch("focus");
    advanceSeconds(2);
    expect(viewer.readingTimeSeconds).toBe(10);

    controller.stop();
  });

  it("pauses after the idle threshold, flushes once, and resumes on pointer/keyboard/wheel/scroll activity", () => {
    const { controller, viewer, win, saveAnalytics, advanceSeconds } = createHarness();
    controller.start();
    controller.syncDocument({ documentPath: "/docs/a.pdf", pageIndex: 0, totalPages: 10 });

    // 59 active seconds (flushes at 20s and 40s), then 60th second hits idle threshold.
    advanceSeconds(59);
    expect(viewer.readingTimeSeconds).toBe(59);
    expect(saveAnalytics).toHaveBeenCalledTimes(2);

    advanceSeconds(1);
    expect(viewer.readingTimeSeconds).toBe(59);
    expect(viewer.readingAnalytics).toMatchObject({ status: "paused", pauseReason: "idle" });
    // Flushed remaining 19s once upon entering idle.
    expect(saveAnalytics).toHaveBeenCalledTimes(3);

    // Staying idle does not tick or spam disk.
    advanceSeconds(30);
    expect(viewer.readingTimeSeconds).toBe(59);
    expect(saveAnalytics).toHaveBeenCalledTimes(3);

    // Capture-phase scroll inside viewer container wakes analytics immediately.
    win.dispatch("scroll", { capture: true });
    expect(viewer.readingAnalytics).toMatchObject({ status: "active", pauseReason: "none" });
    advanceSeconds(2);
    expect(viewer.readingTimeSeconds).toBe(61);

    controller.stop();
  });

  it("flushes previous document on switch, loads persisted totals for the next document, and handles standalone images", () => {
    const { controller, viewer, storage, saveAnalytics, advanceSeconds } = createHarness();
    storage.set("/docs/b.pdf", {
      totalReadingSeconds: 120,
      sessionCount: 3,
      visitedPageCount: 2,
      visitedPageRanges: "0,5",
      lastReadAt: "2026-12-29T09:00:00.000Z",
    });

    controller.start();
    controller.syncDocument({ documentPath: "/docs/a.pdf", pageIndex: 0, totalPages: 10 });
    advanceSeconds(7);

    // Switch to B -> A flushes immediately, B loads persisted baseline.
    controller.syncDocument({ documentPath: "/docs/b.pdf", pageIndex: 5, totalPages: 20 });
    expect(saveAnalytics).toHaveBeenCalledWith("/docs/a.pdf", expect.objectContaining({
      totalReadingSeconds: 7,
      sessionCount: 1,
      visitedPageCount: 1,
    }));
    expect(viewer.readingTimeSeconds).toBe(0);
    expect(viewer.readingAnalytics).toMatchObject({
      documentPath: "/docs/b.pdf",
      sessionSeconds: 0,
      totalSeconds: 120,
      sessionCount: 3,
      visitedPageCount: 2,
      isPersisted: true,
    });

    advanceSeconds(4);
    expect(viewer.readingAnalytics).toMatchObject({
      sessionSeconds: 4,
      totalSeconds: 124,
      sessionCount: 4,
      visitedPageCount: 2,
    });

    // Switch to standalone image (1 page, index 0).
    controller.syncDocument({ documentPath: "/images/scan.png", pageIndex: 0, totalPages: 1 });
    expect(saveAnalytics).toHaveBeenCalledWith("/docs/b.pdf", expect.objectContaining({
      totalReadingSeconds: 124,
      sessionCount: 4,
    }));
    advanceSeconds(3);
    expect(viewer.readingAnalytics).toMatchObject({
      documentPath: "/images/scan.png",
      sessionSeconds: 3,
      totalSeconds: 3,
      visitedPageCount: 1,
    });

    controller.stop();
  });

  it("does not record page 0 prematurely while document loading/position-restore is still in progress", () => {
    const { controller, viewer } = createHarness();
    controller.start();

    controller.syncDocument({ documentPath: "/docs/pos.pdf", pageIndex: 0, totalPages: 50, isDocumentLoading: true });
    expect(viewer.readingAnalytics.visitedPageCount).toBe(0);

    // Position memory restores page 12 before loading finishes.
    controller.syncDocument({ documentPath: "/docs/pos.pdf", pageIndex: 11, totalPages: 50, isDocumentLoading: false });
    expect(viewer.readingAnalytics.visitedPageCount).toBe(1);

    controller.stop();
  });

  it("keeps visitedPageCount monotonic when visitedPageRanges hits the 64-segment / 256-char cap", async () => {
    const { controller, viewer, storage, advanceSeconds } = createHarness();
    controller.start();
    controller.syncDocument({ documentPath: "/docs/huge.pdf", pageIndex: 0, totalPages: 500 });

    // Visit 75 disjoint pages (exceeding MAX_VISITED_PAGE_SEGMENTS = 64).
    for (let i = 0; i < 75; i += 1) {
      controller.syncDocument({ documentPath: "/docs/huge.pdf", pageIndex: i * 2, totalPages: 500 });
    }
    advanceSeconds(2);
    await controller.flush();

    expect(storage.get("/docs/huge.pdf").visitedPageCount).toBe(75);
    expect(storage.get("/docs/huge.pdf").visitedPageRanges.length).toBeLessThanOrEqual(256);

    // Switch away and back (simulating app restart / reopen).
    controller.syncDocument({ documentPath: "", pageIndex: -1, totalPages: 0 });
    controller.syncDocument({ documentPath: "/docs/huge.pdf", pageIndex: 0, totalPages: 500 });

    // Must never shrink from 75 down to 64!
    expect(viewer.readingAnalytics.visitedPageCount).toBe(75);

    // Visiting another unvisited page grows monotonically to 76.
    controller.syncDocument({ documentPath: "/docs/huge.pdf", pageIndex: 499, totalPages: 500 });
    expect(viewer.readingAnalytics.visitedPageCount).toBe(76);

    controller.stop();
  });

  it("clears both live and persisted state on resetCurrentDocument and ignores stale in-flight flushes", async () => {
    let releaseSlowFlush;
    const slowSave = vi.fn(() => new Promise((resolve) => { releaseSlowFlush = resolve; }));
    const { controller, viewer, resetAnalytics, advanceSeconds } = createHarness({
      saveAnalytics: slowSave,
    });

    controller.start();
    controller.syncDocument({ documentPath: "/docs/reset.pdf", pageIndex: 3, totalPages: 20 });
    advanceSeconds(10);

    // Kick off a slow flush right before the user clicks Reset.
    const pendingFlush = controller.flush();
    expect(slowSave).toHaveBeenCalledTimes(1);

    await controller.resetCurrentDocument();
    expect(resetAnalytics).toHaveBeenCalledExactlyOnceWith("/docs/reset.pdf");
    expect(viewer.readingTimeSeconds).toBe(0);
    expect(viewer.readingAnalytics).toMatchObject({
      sessionSeconds: 0,
      totalSeconds: 0,
      sessionCount: 0,
      visitedPageCount: 0,
      isPersisted: false,
      lastReadAt: null,
    });

    // Late resolution of the pre-reset flush must NOT mark isPersisted back to true.
    releaseSlowFlush();
    await pendingFlush;
    expect(viewer.readingAnalytics.isPersisted).toBe(false);
    expect(viewer.readingAnalytics.totalSeconds).toBe(0);

    controller.stop();
  });

  it("hydrates persisted totals after late initConfig without losing accrued session time", () => {
    const { controller, viewer, storage, advanceSeconds } = createHarness();
    controller.syncDocument({ documentPath: "/docs/early.pdf", pageIndex: 0, totalPages: 10 });
    // Config arrives slightly later (when applicationLifecycleController finishes initConfig).
    storage.set("/docs/early.pdf", {
      totalReadingSeconds: 50,
      sessionCount: 2,
      visitedPageCount: 3,
      visitedPageRanges: "0,2,4",
      lastReadAt: "2026-12-29T12:00:00.000Z",
    });

    controller.start();
    advanceSeconds(5);
    expect(viewer.readingAnalytics).toMatchObject({
      sessionSeconds: 5,
      totalSeconds: 55,
      sessionCount: 3,
      visitedPageCount: 3,
    });

    controller.stop();
  });

  it("flushes on pagehide/beforeunload/stop and detaches all listeners on stop", () => {
    const { controller, win, doc, saveAnalytics, advanceSeconds } = createHarness();
    controller.start();
    expect(win.listenerCount()).toBeGreaterThan(0);
    expect(doc.listenerCount()).toBeGreaterThan(0);

    controller.syncDocument({ documentPath: "/docs/exit.pdf", pageIndex: 0, totalPages: 5 });
    advanceSeconds(4);
    win.dispatch("pagehide");
    expect(saveAnalytics).toHaveBeenCalledTimes(1);

    advanceSeconds(3);
    controller.stop();
    expect(saveAnalytics).toHaveBeenCalledTimes(2);
    expect(win.listenerCount()).toBe(0);
    expect(doc.listenerCount()).toBe(0);

    // No further ticking after stop.
    advanceSeconds(10);
    expect(saveAnalytics).toHaveBeenCalledTimes(2);
  });

  it("keeps isPersisted false on flush failure and retries saving unsaved time on next flush", async () => {
    const saveAnalytics = vi.fn()
      .mockRejectedValueOnce(new Error("disk full"))
      .mockResolvedValueOnce({ totalReadingSeconds: 8 });
    const { controller, viewer, onError, advanceSeconds } = createHarness({ saveAnalytics });

    controller.start();
    controller.syncDocument({ documentPath: "/docs/retry.pdf", pageIndex: 0, totalPages: 5 });
    advanceSeconds(5);

    expect(viewer.readingAnalytics.isPersisted).toBe(false);
    await expect(controller.flush()).resolves.toBe(false);
    expect(onError).toHaveBeenCalledTimes(1);
    expect(viewer.readingAnalytics.isPersisted).toBe(false);

    // Next flush retries cleanly without losing the prior 5 seconds.
    advanceSeconds(3);
    await expect(controller.flush()).resolves.toBe(true);
    expect(saveAnalytics).toHaveBeenCalledTimes(2);
    expect(saveAnalytics).toHaveBeenLastCalledWith("/docs/retry.pdf", expect.objectContaining({
      totalReadingSeconds: 8,
    }));
    expect(viewer.readingAnalytics.isPersisted).toBe(true);

    controller.stop();
  });
});
