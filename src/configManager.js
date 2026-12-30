import { readAppConfig, writeAppConfig } from './services/backend/platform.js';

const MAX_RECENT_FILES = 20;
// Belge başına görünüm durumu (sayfa, zoom) ve okuma analitiği için üst sınır;
// en uzun süredir güncellenmeyen düşer.
export const MAX_DOCUMENT_STATES = 200;
export const MAX_READING_SECONDS = 315_360_000; // 10 yıl üst sınırı (taşma/bozuk veri koruması)
export const MAX_SESSION_COUNT = 1_000_000;
export const MAX_TRACKED_PAGE_INDEX = 100_000;
export const MAX_VISITED_PAGE_SEGMENTS = 64;
export const MAX_VISITED_PAGE_RANGES_LENGTH = 256;

let configCache = {
  recentFiles: [],
  documentStates: {}
};

let isInitialized = false;
// Yazımlar sıraya girer ve her biri yazıldığı anki önbelleği taşır: daha eski bir anlık
// görüntü, sonra başlayan bir yazımın üzerine düşemez. Atomiklik Rust tarafındadır.
let saveQueue = Promise.resolve();

function isPlainObject(value) {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

function clampNonNegativeInt(value, max) {
  if (typeof value !== "number" || !Number.isFinite(value) || value <= 0) return 0;
  return Math.min(max, Math.floor(value));
}

function normalizeIsoTimestamp(value) {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  if (!trimmed || trimmed.length > 64) return null;
  const time = Date.parse(trimmed);
  if (!Number.isFinite(time)) return null;
  return new Date(time).toISOString();
}

/**
 * [start, end] aralıklarını ya da tekil sayfa indekslerini geçerli sınırlar içinde
 * sıralı ve birleştirilmiş aralıklara indirger — aralıkları tek tek tamsayılara açmaz.
 */
export function mergeVisitedPageIntervals(items) {
  if (!items) return [];
  const rawIntervals = [];
  for (const item of items) {
    let start;
    let end;
    if (Array.isArray(item) && item.length >= 2) {
      start = item[0];
      end = item[1];
    } else if (typeof item === "number") {
      start = item;
      end = item;
    } else {
      continue;
    }
    if (!Number.isInteger(start) || !Number.isInteger(end)) continue;
    if (start < 0 || end < start || end > MAX_TRACKED_PAGE_INDEX) continue;
    rawIntervals.push([start, end]);
  }
  if (rawIntervals.length === 0) return [];
  rawIntervals.sort((a, b) => a[0] - b[0] || a[1] - b[1]);

  const merged = [rawIntervals[0]];
  for (let i = 1; i < rawIntervals.length; i += 1) {
    const [start, end] = rawIntervals[i];
    const last = merged[merged.length - 1];
    if (start <= last[1] + 1) {
      if (end > last[1]) last[1] = end;
    } else {
      merged.push([start, end]);
    }
  }
  return merged;
}

/**
 * Birleştirilmiş [start, end] aralıklarının kapsadığı toplam benzersiz sayfa sayısını
 * O(K) sürede hesaplar.
 */
export function countVisitedPageIntervals(intervals) {
  if (!Array.isArray(intervals) || intervals.length === 0) return 0;
  let total = 0;
  for (const interval of intervals) {
    if (!Array.isArray(interval) || interval.length < 2) continue;
    const [start, end] = interval;
    if (!Number.isInteger(start) || !Number.isInteger(end) || start < 0 || end < start) continue;
    total += end - start + 1;
  }
  return Math.min(MAX_TRACKED_PAGE_INDEX + 1, total);
}

/**
 * Bir sayfa indeksinin birleştirilmiş [start, end] aralıkları içinde olup olmadığını
 * O(log K) ikili aramayla denetler.
 */
export function containsVisitedPage(intervals, page) {
  if (!Array.isArray(intervals) || intervals.length === 0 || !Number.isInteger(page)) return false;
  let low = 0;
  let high = intervals.length - 1;
  while (low <= high) {
    const mid = (low + high) >> 1;
    const [start, end] = intervals[mid];
    if (page < start) high = mid - 1;
    else if (page > end) low = mid + 1;
    else return true;
  }
  return false;
}

function formatBoundedIntervals(mergedIntervals) {
  const segments = [];
  const keptIntervals = [];
  let totalLength = 0;
  for (const [start, end] of mergedIntervals) {
    if (segments.length >= MAX_VISITED_PAGE_SEGMENTS) break;
    const segment = start === end ? `${start}` : `${start}-${end}`;
    const nextLength = totalLength + (segments.length > 0 ? 1 : 0) + segment.length;
    if (nextLength > MAX_VISITED_PAGE_RANGES_LENGTH) break;
    segments.push(segment);
    keptIntervals.push([start, end]);
    totalLength = nextLength;
  }
  return {
    ranges: segments.join(","),
    keptIntervals,
  };
}

/**
 * 0-tabanlı sayfa indekslerinden veya [start, end] aralıklarından kanonik, sıralı ve
 * sıkı sınırlı aralık metni üretir. Örnek: [0, 1, 2, 5, 6] -> "0-2,5-6".
 */
export function encodeVisitedPageRanges(pagesOrIntervals) {
  const merged = mergeVisitedPageIntervals(pagesOrIntervals);
  return formatBoundedIntervals(merged).ranges;
}

/**
 * Kanonik veya dışarıdan gelen aralık metnini tamsayı açılımı yapmadan O(K log K)
 * sürede birleştirilmiş [start, end] aralıklarına ayrıştırır.
 * Bozuk, negatif veya aşırı büyük parçalar sessizce yok sayılır.
 */
export function parseVisitedPageIntervals(ranges) {
  if (typeof ranges !== "string" || !ranges.trim()) return [];
  const boundedInput = ranges.slice(0, MAX_VISITED_PAGE_RANGES_LENGTH * 2);
  const tokens = boundedInput.split(",");
  const parsed = [];
  for (const rawToken of tokens) {
    const token = rawToken.trim();
    if (!token) continue;
    const match = /^(\d+)(?:-(\d+))?$/.exec(token);
    if (!match) continue;
    const start = Number.parseInt(match[1], 10);
    const end = match[2] !== undefined ? Number.parseInt(match[2], 10) : start;
    if (!Number.isInteger(start) || !Number.isInteger(end)) continue;
    if (start < 0 || end < start || end > MAX_TRACKED_PAGE_INDEX) continue;
    parsed.push([start, end]);
  }
  return mergeVisitedPageIntervals(parsed);
}

/**
 * Tek bir belgeye ait okuma analitiği kaydını yalnız izinli 5 alanla normalize eder.
 * Ham belge içeriği veya bilinmeyen alanlar kesinlikle saklanmaz.
 */
export function normalizeReadingAnalyticsEntry(raw) {
  if (!isPlainObject(raw)) return null;

  let mergedIntervals = [];
  if (typeof raw.visitedPageRanges === "string") {
    mergedIntervals = parseVisitedPageIntervals(raw.visitedPageRanges);
  } else if (Array.isArray(raw.visitedPages)) {
    mergedIntervals = mergeVisitedPageIntervals(raw.visitedPages.slice(0, 4096));
  }

  const { ranges: visitedPageRanges, keptIntervals } = formatBoundedIntervals(mergedIntervals);
  const parsedCount = countVisitedPageIntervals(mergedIntervals);
  const keptCount = countVisitedPageIntervals(keptIntervals);
  const rawVisitedCount = clampNonNegativeInt(raw.visitedPageCount, MAX_TRACKED_PAGE_INDEX + 1);
  const visitedPageCount = Math.max(parsedCount, keptCount, rawVisitedCount);

  return {
    totalReadingSeconds: clampNonNegativeInt(raw.totalReadingSeconds, MAX_READING_SECONDS),
    sessionCount: clampNonNegativeInt(raw.sessionCount, MAX_SESSION_COUNT),
    visitedPageCount,
    visitedPageRanges,
    lastReadAt: normalizeIsoTimestamp(raw.lastReadAt),
  };
}

export async function initConfig() {
  if (isInitialized) return;
  try {
    // Rust geçerli bir JSON nesnesi ya da null döndürür; okunamayan dosya kenara alınmıştır.
    const text = await readAppConfig();
    if (text) {
      const parsed = JSON.parse(text);
      if (isPlainObject(parsed)) {
        configCache = { ...configCache, ...parsed };
      }
    }
    trimDocumentStates();
    trimReadingAnalytics();
    isInitialized = true;
  } catch (error) {
    console.error("Config init error:", error);
  }
}

export function saveConfig() {
  saveQueue = saveQueue
    .then(() => writeAppConfig(JSON.stringify(configCache, null, 2)))
    .catch((error) => console.error("Config save error:", error));
  return saveQueue;
}

export function getConfigRecentFiles() {
  return configCache.recentFiles || [];
}

export async function addRecentFile(filePath) {
  if (!configCache.recentFiles) configCache.recentFiles = [];
  configCache.recentFiles = configCache.recentFiles.filter(f => f !== filePath);
  configCache.recentFiles.unshift(filePath);
  if (configCache.recentFiles.length > MAX_RECENT_FILES) {
    configCache.recentFiles.pop();
  }
  await saveConfig();
}

export function getDocumentState(filePath) {
  if (!configCache.documentStates) return null;
  return configCache.documentStates[filePath] || null;
}

export async function saveDocumentState(filePath, state) {
  if (!configCache.documentStates) configCache.documentStates = {};
  const previous = configCache.documentStates[filePath];
  // Silip yeniden eklemek girişi sona taşır; nesne sırası böylece güncellenme sırasıdır.
  // Yollar tamsayı biçiminde olmadığından JavaScript bu sırayı korur.
  delete configCache.documentStates[filePath];
  configCache.documentStates[filePath] = { ...previous, ...state };
  trimDocumentStates();
  await saveConfig();
}

function trimDocumentStates() {
  const states = configCache.documentStates;
  if (!states || typeof states !== "object" || Array.isArray(states)) {
    configCache.documentStates = {};
    return;
  }
  const paths = Object.keys(states);
  for (const path of paths.slice(0, Math.max(0, paths.length - MAX_DOCUMENT_STATES))) {
    delete states[path];
  }
}

function trimReadingAnalytics() {
  if (!("readingAnalytics" in configCache)) return;
  const rawMap = configCache.readingAnalytics;
  if (!isPlainObject(rawMap)) {
    delete configCache.readingAnalytics;
    return;
  }
  const sanitized = {};
  for (const [path, rawEntry] of Object.entries(rawMap)) {
    if (typeof path !== "string" || !path.trim()) continue;
    const normalized = normalizeReadingAnalyticsEntry(rawEntry);
    if (!normalized) continue;
    sanitized[path] = normalized;
  }
  const paths = Object.keys(sanitized);
  for (const path of paths.slice(0, Math.max(0, paths.length - MAX_DOCUMENT_STATES))) {
    delete sanitized[path];
  }
  configCache.readingAnalytics = sanitized;
}

export function getReadingAnalytics(filePath) {
  if (typeof filePath !== "string" || !filePath.trim()) return null;
  if (!isPlainObject(configCache.readingAnalytics)) return null;
  const normalized = normalizeReadingAnalyticsEntry(configCache.readingAnalytics[filePath]);
  return normalized ? { ...normalized } : null;
}

export async function saveReadingAnalytics(filePath, entry) {
  if (typeof filePath !== "string" || !filePath.trim()) return null;
  const normalized = normalizeReadingAnalyticsEntry(entry);
  if (!normalized) return null;
  if (!isPlainObject(configCache.readingAnalytics)) {
    configCache.readingAnalytics = {};
  }
  // Silip yeniden eklemek girişi sona taşır; LRU sırası korunur.
  delete configCache.readingAnalytics[filePath];
  configCache.readingAnalytics[filePath] = normalized;
  trimReadingAnalytics();
  await saveConfig();
  return { ...normalized };
}

export async function resetReadingAnalytics(filePath) {
  if (typeof filePath !== "string" || !filePath.trim()) return false;
  if (!isPlainObject(configCache.readingAnalytics) || !(filePath in configCache.readingAnalytics)) {
    return false;
  }
  delete configCache.readingAnalytics[filePath];
  await saveConfig();
  return true;
}

// Prompt 12: optional location of the user's veraPDF launcher. The backend reads it
// from app_config.json itself and validates it on every run; an empty value means
// automatic lookup (PATH, Homebrew, ~/verapdf).
export function getVerapdfPath() {
  const value = configCache.externalValidation?.verapdfPath;
  return typeof value === "string" ? value : "";
}

export async function setVerapdfPath(path) {
  const value = typeof path === "string" ? path.trim() : "";
  const current =
    configCache.externalValidation && typeof configCache.externalValidation === "object"
      ? { ...configCache.externalValidation }
      : {};
  if (value) current.verapdfPath = value;
  else delete current.verapdfPath;
  configCache.externalValidation = current;
  await saveConfig();
}
