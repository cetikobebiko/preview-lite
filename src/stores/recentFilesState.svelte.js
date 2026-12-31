import {
  checkRecentFilesStatus,
  clearRecentFiles,
  getConfigRecentFiles,
  pruneMissingRecentFiles,
  relocateRecentFileEntry,
  removeRecentFile,
  subscribeRecentFiles,
} from "../configManager.js";
import { fileBaseName } from "../services/app/openableFiles.js";

const VALID_STATUSES = new Set(["exists", "missing", "unreadable", "unknown"]);

/**
 * Produces a compact parent-folder hint for the UI without exposing full home
 * directory prefixes like `/Users/<name>` or `C:\Users\<name>`.
 */
export function compactParentDirectory(filePath) {
  if (typeof filePath !== "string" || !filePath) return "";
  const normalized = filePath.replace(/\\/g, "/");
  const lastSlash = normalized.lastIndexOf("/");
  if (lastSlash <= 0) return "";
  const dirPart = normalized.slice(0, lastSlash);
  const segments = dirPart.split("/").filter(Boolean);
  if (segments.length === 0) return "/";
  // Avoid leaking OS usernames directly under /Users/<name> or /home/<name>.
  const last = segments[segments.length - 1];
  const prev = segments.length >= 2 ? segments[segments.length - 2] : "";
  const prevLower = prev.toLowerCase();
  if (segments.length === 1) return last;
  if (
    segments.length === 2 &&
    (prevLower === "users" || prevLower === "home")
  ) {
    return "~";
  }
  if (
    segments.length === 3 &&
    /^[a-z]:$/i.test(segments[0]) &&
    prevLower === "users"
  ) {
    return "~";
  }
  const grandPrevLower =
    segments.length >= 3 ? segments[segments.length - 3].toLowerCase() : "";
  if (grandPrevLower === "users" || grandPrevLower === "home") {
    return last;
  }
  return segments.length > 2 ? `…/${prev}/${last}` : `${prev}/${last}`;
}

/**
 * Svelte 5 reactive store for recent files and their live filesystem status.
 * Guards against stale async status responses via a monotonic epoch counter.
 */
export function createRecentFilesState({
  getRecentFiles = getConfigRecentFiles,
  checkStatus = checkRecentFilesStatus,
  removeFile = removeRecentFile,
  pruneMissing = pruneMissingRecentFiles,
  clearAll = clearRecentFiles,
  relocateFile = relocateRecentFileEntry,
  subscribe = subscribeRecentFiles,
  onError = console.warn,
} = {}) {
  let paths = $state([...(getRecentFiles() || [])]);
  let statusByPath = $state({});
  let checking = $state(false);
  let relocatingPath = $state(null);
  let refreshEpoch = 0;
  let destroyed = false;

  function pruneStatusCache(activePaths) {
    const allowed = new Set(activePaths);
    const next = {};
    for (const [key, value] of Object.entries(statusByPath)) {
      if (allowed.has(key)) next[key] = value;
    }
    statusByPath = next;
  }

  function syncFromConfig(nextPaths = getRecentFiles()) {
    if (destroyed) return [];
    const normalized = Array.isArray(nextPaths)
      ? nextPaths.filter((p) => typeof p === "string" && p.length > 0)
      : [];
    paths = normalized;
    pruneStatusCache(normalized);
    return normalized;
  }

  const unsubscribe = typeof subscribe === "function"
    ? subscribe((nextPaths) => {
        syncFromConfig(nextPaths);
      })
    : () => {};

  const entries = $derived(
    paths.map((path) => {
      const info = statusByPath[path];
      return {
        path,
        fileName: fileBaseName(path) || path,
        directory: compactParentDirectory(path),
        status: info && VALID_STATUSES.has(info.status) ? info.status : "unknown",
        sizeBytes: info?.sizeBytes ?? null,
        modifiedUnixMs: info?.modifiedUnixMs ?? null,
      };
    }),
  );

  const missingEntries = $derived(
    entries.filter((entry) => entry.status === "missing" || entry.status === "unreadable"),
  );
  const missingCount = $derived(missingEntries.length);
  const hasMissing = $derived(missingCount > 0);

  function markStatus(filePath, status, meta = {}) {
    if (destroyed || typeof filePath !== "string" || !filePath) return;
    if (!VALID_STATUSES.has(status)) return;
    if (!paths.includes(filePath)) return;
    statusByPath = {
      ...statusByPath,
      [filePath]: {
        status,
        sizeBytes: meta.sizeBytes ?? statusByPath[filePath]?.sizeBytes ?? null,
        modifiedUnixMs: meta.modifiedUnixMs ?? statusByPath[filePath]?.modifiedUnixMs ?? null,
      },
    };
  }

  async function refresh() {
    if (destroyed) return [];
    const currentPaths = syncFromConfig();
    if (currentPaths.length === 0) {
      refreshEpoch += 1;
      checking = false;
      statusByPath = {};
      return [];
    }
    const epoch = ++refreshEpoch;
    checking = true;
    try {
      const results = await checkStatus(currentPaths);
      if (destroyed || epoch !== refreshEpoch) return entries;
      const activeSet = new Set(paths);
      const nextMap = { ...statusByPath };
      for (const item of Array.isArray(results) ? results : []) {
        if (!item || typeof item.path !== "string" || !activeSet.has(item.path)) continue;
        nextMap[item.path] = {
          status: VALID_STATUSES.has(item.status) ? item.status : "unreadable",
          sizeBytes: typeof item.sizeBytes === "number" ? item.sizeBytes : null,
          modifiedUnixMs: typeof item.modifiedUnixMs === "number" ? item.modifiedUnixMs : null,
        };
      }
      statusByPath = nextMap;
      return entries;
    } catch (error) {
      onError("Son dosyaların durumu denetlenemedi:", error);
      return entries;
    } finally {
      if (!destroyed && epoch === refreshEpoch) {
        checking = false;
      }
    }
  }

  async function remove(filePath) {
    const removed = await removeFile(filePath);
    syncFromConfig();
    return removed;
  }

  async function prune() {
    const knownMissing = entries
      .filter((entry) => entry.status === "missing" || entry.status === "unreadable")
      .map((entry) => entry.path);
    const hasUnknown = entries.some((entry) => entry.status === "unknown");
    const result = await pruneMissing(hasUnknown ? null : knownMissing);
    syncFromConfig();
    return result;
  }

  async function clear() {
    const cleared = await clearAll();
    syncFromConfig();
    statusByPath = {};
    return cleared;
  }

  async function relocate(oldPath, newPath) {
    relocatingPath = oldPath;
    try {
      const result = await relocateFile(oldPath, newPath);
      syncFromConfig();
      markStatus(newPath, "exists");
      return result;
    } finally {
      if (relocatingPath === oldPath) {
        relocatingPath = null;
      }
    }
  }

  function destroy() {
    destroyed = true;
    refreshEpoch += 1;
    checking = false;
    relocatingPath = null;
    unsubscribe?.();
  }

  return Object.freeze({
    get entries() { return entries; },
    get missingEntries() { return missingEntries; },
    get missingCount() { return missingCount; },
    get hasMissing() { return hasMissing; },
    get checking() { return checking; },
    get relocatingPath() { return relocatingPath; },
    syncFromConfig,
    refresh,
    markStatus,
    remove,
    pruneMissing: prune,
    clear,
    relocate,
    destroy,
  });
}
