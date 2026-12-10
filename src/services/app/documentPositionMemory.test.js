import { describe, expect, it, vi } from "vitest";
import { createDocumentPositionMemory } from "./documentPositionMemory.js";

function setup(overrides = {}) {
  const viewer = {
    currentPageIndex: 1,
    pageOrder: [0, 1, 2],
    scale: 1,
    isBookMode: false,
    isSinglePageMode: false,
  };
  const saveState = vi.fn(async () => undefined);
  const getState = vi.fn(() => null);
  const scrollToPage = vi.fn();
  const schedule = vi.fn((callback) => callback());
  const positionMemory = createDocumentPositionMemory({
    viewer,
    getPath: () => "/tmp/document.pdf",
    getState,
    saveState,
    scrollToPage,
    schedule,
    ...overrides,
  });
  return { viewer, saveState, getState, scrollToPage, schedule, positionMemory };
}

describe("documentPositionMemory", () => {
  it("persists a viewer snapshot without retaining a second state copy", async () => {
    const { positionMemory, saveState } = setup();
    positionMemory.save();
    await Promise.resolve();

    expect(saveState).toHaveBeenCalledWith("/tmp/document.pdf", {
      pageIndex: 1,
      scale: 1,
      isBookMode: false,
      isSinglePageMode: false,
    });
  });

  it("clamps a restored state and schedules its page scroll", () => {
    const getState = vi.fn(() => ({ pageIndex: 99, scale: 9, isBookMode: true, isSinglePageMode: true }));
    const { viewer, positionMemory, scrollToPage, schedule } = setup({ getState });

    expect(positionMemory.restore("/tmp/document.pdf")).toBe(true);
    expect(viewer).toMatchObject({ currentPageIndex: 2, scale: 4, isBookMode: true, isSinglePageMode: true });
    expect(schedule).toHaveBeenCalledWith(expect.any(Function), 300);
    expect(scrollToPage).toHaveBeenCalledWith(2);
  });

  it("M22: cancels prior scroll timer and ignores firing after switching documents or unmount", () => {
    let activePath = "/tmp/doc-a.pdf";
    let mounted = true;
    const scheduled = [];
    const cancelSchedule = vi.fn();
    const getState = vi.fn(() => ({ pageIndex: 2, scale: 1.5, isBookMode: false, isSinglePageMode: false }));
    const { positionMemory, scrollToPage } = setup({
      getPath: () => activePath,
      getIsMounted: () => mounted,
      getState,
      schedule: (cb) => {
        const id = scheduled.length + 1;
        scheduled.push({ id, cb });
        return id;
      },
      cancelSchedule,
    });

    positionMemory.restore("/tmp/doc-a.pdf");
    expect(scheduled).toHaveLength(1);

    // Switching to another file before the 300ms timer fires suppresses stale scroll
    activePath = "/tmp/doc-b.pdf";
    scheduled[0].cb();
    expect(scrollToPage).not.toHaveBeenCalled();

    // Restoring doc-b and then cancelling/unmounting cancels timer and suppresses scroll
    positionMemory.restore("/tmp/doc-b.pdf");
    positionMemory.restore("/tmp/doc-b.pdf");
    expect(cancelSchedule).toHaveBeenCalledWith(2);

    mounted = false;
    scheduled[2].cb();
    expect(scrollToPage).not.toHaveBeenCalled();
  });
});
