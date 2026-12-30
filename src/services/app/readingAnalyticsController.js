import {
  containsVisitedPage,
  countVisitedPageIntervals,
  encodeVisitedPageRanges,
  getReadingAnalytics,
  mergeVisitedPageIntervals,
  parseVisitedPageIntervals,
  resetReadingAnalytics,
  saveReadingAnalytics,
} from "../../configManager.js";
import { createInitialReadingAnalyticsState } from "../../stores/viewerState.svelte.js";

export const DEFAULT_IDLE_THRESHOLD_MS = 60_000;
export const DEFAULT_FLUSH_INTERVAL_SECONDS = 20;
export const DEFAULT_TICK_INTERVAL_MS = 1_000;

/**
 * Idle, visibility, and focus-aware reading analytics controller with bounded
 * periodic persistence and immediate flushes on pause, document switch, reset,
 * modal open, and shutdown.
 */
export function createReadingAnalyticsController({
  viewer,
  getAnalytics = getReadingAnalytics,
  saveAnalytics = saveReadingAnalytics,
  resetAnalytics = resetReadingAnalytics,
  win = globalThis.window,
  doc = globalThis.document,
  now = () => Date.now(),
  setIntervalFn = globalThis.setInterval,
  clearIntervalFn = globalThis.clearInterval,
  idleThresholdMs = DEFAULT_IDLE_THRESHOLD_MS,
  flushIntervalSeconds = DEFAULT_FLUSH_INTERVAL_SECONDS,
  tickIntervalMs = DEFAULT_TICK_INTERVAL_MS,
  onError = (message, error) => console.warn(message, error),
}) {
  let running = false;
  let intervalId = null;
  let activePath = "";
  let totalPages = 0;
  let currentPageIndex = -1;
  let isDocumentLoading = false;

  let persistedBaselineSeconds = 0;
  let persistedSessionCount = 0;
  let persistedVisitedIntervals = [];
  let persistedVisitedPageCount = 0;
  let extraPersistedPages = 0;
  let lastReadAt = null;
  let isPersisted = false;

  let sessionSeconds = 0;
  let sessionVisitedPages = new Set();
  let hasRecordedSession = false;
  let unsavedSeconds = 0;
  let dirty = false;
  let mutationEpoch = 0;

  let windowFocused = true;
  let pageHidden = false;
  let lastActivityAt = now();

  function computeUnionVisitedIntervals() {
    if (sessionVisitedPages.size === 0) return persistedVisitedIntervals;
    const combined = [...persistedVisitedIntervals];
    for (const page of sessionVisitedPages) {
      combined.push([page, page]);
    }
    return mergeVisitedPageIntervals(combined);
  }

  function computeVisitedPageCount() {
    const unionSize = countVisitedPageIntervals(computeUnionVisitedIntervals());
    const rawCount = unionSize + extraPersistedPages;
    const bounded = totalPages > 0 ? Math.min(totalPages, rawCount) : rawCount;
    return Math.max(persistedVisitedPageCount, bounded);
  }

  function computeTotalSeconds() {
    return persistedBaselineSeconds + sessionSeconds;
  }

  function computeSessionCount() {
    return persistedSessionCount + (hasRecordedSession ? 1 : 0);
  }

  function computePauseReason() {
    if (!running) return "stopped";
    if (!activePath) return "no_document";
    if (pageHidden) return "hidden";
    if (!windowFocused) return "unfocused";
    if (now() - lastActivityAt >= idleThresholdMs) return "idle";
    return "none";
  }

  function publishState() {
    const pauseReason = computePauseReason();
    const snapshot = {
      documentPath: activePath,
      sessionSeconds,
      totalSeconds: computeTotalSeconds(),
      sessionCount: computeSessionCount(),
      visitedPageCount: computeVisitedPageCount(),
      sessionVisitedPageCount: sessionVisitedPages.size,
      status: pauseReason === "none" ? "active" : "paused",
      pauseReason,
      lastReadAt,
      isPersisted,
    };
    viewer.readingTimeSeconds = sessionSeconds;
    if ("readingAnalytics" in viewer) {
      viewer.readingAnalytics = snapshot;
    }
    return snapshot;
  }

  function buildPersistencePayload(timestampIso) {
    const unionIntervals = computeUnionVisitedIntervals();
    const visitedPageRanges = encodeVisitedPageRanges(unionIntervals);
    const visitedPageCount = computeVisitedPageCount();
    return {
      totalReadingSeconds: computeTotalSeconds(),
      sessionCount: computeSessionCount(),
      visitedPageCount,
      visitedPageRanges,
      lastReadAt: timestampIso,
    };
  }

  function flushPathSnapshot(path, payload, epoch, flushedUnsavedSeconds) {
    if (!path) return Promise.resolve(false);
    let pending;
    try {
      pending = Promise.resolve(saveAnalytics(path, payload));
    } catch (error) {
      pending = Promise.reject(error);
    }
    return pending
      .then(() => {
        if (activePath === path && mutationEpoch === epoch) {
          isPersisted = true;
          lastReadAt = payload.lastReadAt;
          publishState();
        }
        return true;
      })
      .catch((error) => {
        onError("Okuma istatistikleri kaydedilemedi", error);
        if (activePath === path && mutationEpoch === epoch) {
          dirty = true;
          unsavedSeconds += flushedUnsavedSeconds;
          publishState();
        }
        return false;
      });
  }

  function flush() {
    if (!activePath || !dirty) return Promise.resolve(false);
    const timestampIso = new Date(now()).toISOString();
    const payload = buildPersistencePayload(timestampIso);
    const pathToSave = activePath;
    const epoch = mutationEpoch;
    const flushedUnsavedSeconds = unsavedSeconds;
    dirty = false;
    unsavedSeconds = 0;
    return flushPathSnapshot(pathToSave, payload, epoch, flushedUnsavedSeconds);
  }

  function loadPersistedForActivePath({ preserveSession = false } = {}) {
    const saved = activePath ? getAnalytics(activePath) : null;
    if (saved) {
      persistedBaselineSeconds = saved.totalReadingSeconds;
      persistedSessionCount = saved.sessionCount;
      persistedVisitedIntervals = parseVisitedPageIntervals(saved.visitedPageRanges);
      persistedVisitedPageCount = saved.visitedPageCount;
      extraPersistedPages = Math.max(0, persistedVisitedPageCount - countVisitedPageIntervals(persistedVisitedIntervals));
      lastReadAt = saved.lastReadAt;
      isPersisted = true;
    } else {
      persistedBaselineSeconds = 0;
      persistedSessionCount = 0;
      persistedVisitedIntervals = [];
      persistedVisitedPageCount = 0;
      extraPersistedPages = 0;
      lastReadAt = null;
      isPersisted = false;
    }

    if (!preserveSession) {
      sessionSeconds = 0;
      sessionVisitedPages = new Set();
      hasRecordedSession = false;
      unsavedSeconds = 0;
      dirty = false;
    }
  }

  function recordCurrentPageVisit() {
    if (!activePath || isDocumentLoading || totalPages <= 0) return;
    if (!Number.isInteger(currentPageIndex) || currentPageIndex < 0) return;
    const clampedPage = Math.min(currentPageIndex, totalPages - 1);
    const alreadyKnown = containsVisitedPage(persistedVisitedIntervals, clampedPage) || sessionVisitedPages.has(clampedPage);
    if (!sessionVisitedPages.has(clampedPage)) {
      sessionVisitedPages.add(clampedPage);
    }
    if (!alreadyKnown) {
      dirty = true;
    }
  }

  function syncDocument({
    documentPath = "",
    pageIndex = 0,
    totalPages: nextTotalPages = 0,
    isDocumentLoading: nextLoading = false,
  } = {}) {
    const normalizedPath = typeof documentPath === "string" ? documentPath.trim() : "";
    const normalizedTotal = Number.isInteger(nextTotalPages) && nextTotalPages > 0 ? nextTotalPages : 0;
    const normalizedPage = Number.isInteger(pageIndex) && pageIndex >= 0 ? pageIndex : -1;
    const pathChanged = normalizedPath !== activePath;
    const pageChanged = normalizedPage !== currentPageIndex;

    if (pathChanged) {
      if (activePath && dirty) {
        void flush();
      }
      mutationEpoch += 1;
      activePath = normalizedPath;
      totalPages = normalizedTotal;
      currentPageIndex = normalizedPage;
      isDocumentLoading = Boolean(nextLoading);
      loadPersistedForActivePath({ preserveSession: false });
      if (activePath) {
        lastActivityAt = now();
        recordCurrentPageVisit();
      }
      publishState();
      return;
    }

    totalPages = normalizedTotal;
    currentPageIndex = normalizedPage;
    isDocumentLoading = Boolean(nextLoading);

    if (activePath) {
      if (pageChanged) {
        lastActivityAt = now();
      }
      recordCurrentPageVisit();
    }
    publishState();
  }

  function hydrateFromConfig() {
    if (!activePath) return;
    loadPersistedForActivePath({ preserveSession: true });
    recordCurrentPageVisit();
    publishState();
  }

  function recordActivity() {
    lastActivityAt = now();
    if (running && activePath && !pageHidden && windowFocused) {
      publishState();
    }
  }

  function handleVisibilityChange() {
    pageHidden = Boolean(doc?.hidden || doc?.visibilityState === "hidden");
    if (pageHidden) {
      publishState();
      void flush();
    } else {
      lastActivityAt = now();
      publishState();
    }
  }

  function handleWindowBlur() {
    windowFocused = false;
    publishState();
    void flush();
  }

  function handleWindowFocus() {
    windowFocused = true;
    lastActivityAt = now();
    publishState();
  }

  function handlePageHide() {
    void flush();
  }

  function tick() {
    if (!running) return;
    const pauseReason = computePauseReason();
    if (pauseReason !== "none") {
      publishState();
      if (pauseReason === "idle" && dirty) {
        void flush();
      }
      return;
    }

    sessionSeconds += 1;
    unsavedSeconds += 1;
    hasRecordedSession = true;
    dirty = true;
    recordCurrentPageVisit();
    publishState();

    if (unsavedSeconds >= flushIntervalSeconds) {
      void flush();
    }
  }

  function attachListeners() {
    pageHidden = Boolean(doc?.hidden || doc?.visibilityState === "hidden");
    windowFocused = typeof doc?.hasFocus === "function" ? doc.hasFocus() : true;
    lastActivityAt = now();

    doc?.addEventListener?.("visibilitychange", handleVisibilityChange);
    win?.addEventListener?.("focus", handleWindowFocus);
    win?.addEventListener?.("blur", handleWindowBlur);
    win?.addEventListener?.("pagehide", handlePageHide);
    win?.addEventListener?.("beforeunload", handlePageHide);
    win?.addEventListener?.("pointerdown", recordActivity, { passive: true });
    win?.addEventListener?.("pointermove", recordActivity, { passive: true });
    win?.addEventListener?.("keydown", recordActivity, { passive: true });
    win?.addEventListener?.("wheel", recordActivity, { passive: true });
    win?.addEventListener?.("scroll", recordActivity, { passive: true, capture: true });
  }

  function detachListeners() {
    doc?.removeEventListener?.("visibilitychange", handleVisibilityChange);
    win?.removeEventListener?.("focus", handleWindowFocus);
    win?.removeEventListener?.("blur", handleWindowBlur);
    win?.removeEventListener?.("pagehide", handlePageHide);
    win?.removeEventListener?.("beforeunload", handlePageHide);
    win?.removeEventListener?.("pointerdown", recordActivity, { passive: true });
    win?.removeEventListener?.("pointermove", recordActivity, { passive: true });
    win?.removeEventListener?.("keydown", recordActivity, { passive: true });
    win?.removeEventListener?.("wheel", recordActivity, { passive: true });
    win?.removeEventListener?.("scroll", recordActivity, { passive: true, capture: true });
  }

  function start() {
    if (running) return;
    running = true;
    attachListeners();
    hydrateFromConfig();
    intervalId = setIntervalFn(tick, tickIntervalMs);
    publishState();
  }

  function stop() {
    if (!running) return Promise.resolve(false);
    const flushPromise = flush();
    running = false;
    if (intervalId !== null && intervalId !== undefined) {
      clearIntervalFn(intervalId);
      intervalId = null;
    }
    detachListeners();
    publishState();
    return flushPromise;
  }

  async function resetCurrentDocument() {
    const pathToReset = activePath;
    // Invalidate any in-flight flush and zero live state synchronously before awaiting persistence.
    mutationEpoch += 1;
    persistedBaselineSeconds = 0;
    persistedSessionCount = 0;
    persistedVisitedIntervals = [];
    persistedVisitedPageCount = 0;
    extraPersistedPages = 0;
    lastReadAt = null;
    isPersisted = false;

    sessionSeconds = 0;
    sessionVisitedPages = new Set();
    hasRecordedSession = false;
    unsavedSeconds = 0;
    dirty = false;
    publishState();

    if (!pathToReset) return false;
    try {
      await resetAnalytics(pathToReset);
      return true;
    } catch (error) {
      onError("Okuma istatistikleri sıfırlanamadı", error);
      return false;
    }
  }

  if ("readingAnalytics" in viewer && !viewer.readingAnalytics) {
    viewer.readingAnalytics = createInitialReadingAnalyticsState();
  }

  return Object.freeze({
    start,
    stop,
    syncDocument,
    hydrateFromConfig,
    flush,
    resetCurrentDocument,
    recordActivity,
  });
}
