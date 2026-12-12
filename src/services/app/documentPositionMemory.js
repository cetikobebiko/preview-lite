import { normalizeScale } from "./zoomLimits.js";

function clamp(value, min, max) {
  return Math.min(Math.max(value, min), max);
}

/**
 * Persists the small, per-document viewer preference without owning viewer state.
 * The viewer store remains the sole reactive owner; this helper only coordinates
 * storage and deferred scroll restoration.
 */
export function createDocumentPositionMemory({
  viewer,
  getPath,
  getIsMounted = () => true,
  getState,
  saveState,
  onToast = () => {},
  schedule = globalThis.setTimeout,
  cancelSchedule = globalThis.clearTimeout,
  scrollToPage = () => {},
  onError = console.warn,
}) {
  let pendingTimer = null;
  let restoreSequence = 0;

  function cancel() {
    restoreSequence += 1;
    if (pendingTimer !== null && pendingTimer !== undefined) {
      cancelSchedule(pendingTimer);
      pendingTimer = null;
    }
  }

  function save() {
    const path = getPath();
    if (!path) return;

    const state = {
      pageIndex: viewer.currentPageIndex,
      scale: viewer.scale,
      isBookMode: viewer.isBookMode,
      isSinglePageMode: viewer.isSinglePageMode,
    };
    Promise.resolve(saveState(path, state)).catch(onError);
  }

  function restore(filePath) {
    cancel();
    const state = getState(filePath);
    if (!state) return false;

    if (Number.isInteger(state.pageIndex) && viewer.pageOrder.length > 0) {
      viewer.currentPageIndex = clamp(state.pageIndex, 0, viewer.pageOrder.length - 1);
    }
    if (Number.isFinite(state.scale)) {
      viewer.scale = normalizeScale(state.scale);
    }
    if (typeof state.isBookMode === "boolean") viewer.isBookMode = state.isBookMode;
    if (typeof state.isSinglePageMode === "boolean") viewer.isSinglePageMode = state.isSinglePageMode;

    onToast(`Son kalınan konum hatırlandı (Sayfa ${viewer.currentPageIndex + 1})`);
    // Capture now: intersection updates may move currentPageIndex before the deferred scroll runs.
    const restoredPageIndex = viewer.currentPageIndex;
    const expectedPath = filePath;
    const seq = ++restoreSequence;
    let fired = false;
    const handle = schedule(() => {
      fired = true;
      pendingTimer = null;
      if (seq !== restoreSequence) return;
      if (!getIsMounted()) return;
      if (getPath() !== expectedPath) return;
      scrollToPage(restoredPageIndex);
    }, 300);
    if (!fired) pendingTimer = handle ?? null;
    return true;
  }

  return Object.freeze({ save, restore, cancel });
}
