import { detectScannedPages, getAvailableOcrLanguages } from "./pdfState.js";

// Uygulama düzeyi OCR keşif cache'i.
//
// - Dil listesi: başarılı sonuç OCR_LANGUAGE_CACHE_TTL_MS (300 sn) boyunca tutulur;
//   hata sonucu OCR_FAILURE_RETRY_AFTER_MS (60 sn) boyunca fallback ["eng"] olarak
//   cache'lenir. Eşzamanlı istekler tek çağrıyı paylaşır.
//   `refreshOcrLanguages()` hem frontend hem backend cache'ini atlayarak taze liste
//   alır, eşzamanlı yenilemeleri birleştirir, epoch ile eski yanıtların yeni sonucu
//   ezmesini engeller ve yenileme hatalarını yutmadan çağırana iletir (mevcut geçerli
//   önbelleği bozmaz).
// - Taranmış sayfa tespiti: (sessionId, contentGeneration) başına tek session job.
//   Hata sonucu aynı bekleme süresiyle cache'lenir; sayfa "taranmamış" sayılır.
export const OCR_FAILURE_RETRY_AFTER_MS = 60_000;
export const OCR_LANGUAGE_CACHE_TTL_MS = 300_000;
export const OCR_FALLBACK_LANGUAGES = Object.freeze(["eng"]);
const MAX_CACHED_SESSIONS = 8;

let languageEntry = null;
let inFlightRefresh = null;
let languageEpoch = 0;
const scannedPagesBySession = new Map();

function failureExpired(entry, now) {
  return entry.failedAt !== null && now - entry.failedAt >= OCR_FAILURE_RETRY_AFTER_MS;
}

function languageCacheExpired(entry, now) {
  if (entry.failedAt !== null) {
    return now - entry.failedAt >= OCR_FAILURE_RETRY_AFTER_MS;
  }
  if (entry.resolvedAt !== null) {
    return now - entry.resolvedAt >= OCR_LANGUAGE_CACHE_TTL_MS;
  }
  return false;
}

function validateLanguageList(langs) {
  if (!Array.isArray(langs) || langs.some((lang) => typeof lang !== "string")) {
    throw new Error("OCR dil listesi beklenmeyen biçimde döndü");
  }
  return [...langs];
}

export function getOcrLanguages() {
  if (inFlightRefresh) {
    return inFlightRefresh.promise.catch(() =>
      languageEntry?.languages ? [...languageEntry.languages] : [...OCR_FALLBACK_LANGUAGES],
    );
  }
  const now = Date.now();
  if (languageEntry && !languageCacheExpired(languageEntry, now)) {
    return languageEntry.promise;
  }
  const epoch = ++languageEpoch;
  const entry = {
    epoch,
    promise: null,
    resolvedAt: null,
    failedAt: null,
    languages: null,
  };
  entry.promise = Promise.resolve()
    .then(() => getAvailableOcrLanguages())
    .then((langs) => {
      const normalized = validateLanguageList(langs);
      if (epoch === languageEpoch) {
        entry.resolvedAt = Date.now();
        entry.languages = normalized;
      }
      return normalized;
    })
    .catch((error) => {
      if (epoch === languageEpoch) {
        entry.failedAt = Date.now();
      }
      console.error("OCR dilleri okunamadı:", error);
      return [...OCR_FALLBACK_LANGUAGES];
    });
  languageEntry = entry;
  return entry.promise;
}

/**
 * Kurulu Tesseract dillerini uygulama yeniden başlatılmadan backend'den yeniden tarar.
 * Eşzamanlı çağrılar tek backend isteğini paylaşır; hata durumunda mevcut geçerli
 * önbellek korunur ve hata çağırana iletilir.
 */
export function refreshOcrLanguages() {
  if (inFlightRefresh) {
    return inFlightRefresh.promise;
  }
  const epoch = ++languageEpoch;
  const validPreviousEntry =
    languageEntry?.languages && languageEntry.resolvedAt !== null
      ? languageEntry
      : null;
  if (!validPreviousEntry) {
    languageEntry = null;
  }
  const promise = Promise.resolve()
    .then(() => getAvailableOcrLanguages(true))
    .then((langs) => {
      const normalized = validateLanguageList(langs);
      if (epoch === languageEpoch) {
        languageEntry = {
          epoch,
          promise: Promise.resolve(normalized),
          resolvedAt: Date.now(),
          failedAt: null,
          languages: normalized,
        };
      }
      return normalized;
    })
    .catch((error) => {
      console.error("OCR dilleri yenilenemedi:", error);
      if (epoch === languageEpoch) {
        languageEntry = validPreviousEntry;
      }
      throw error;
    })
    .finally(() => {
      if (inFlightRefresh?.epoch === epoch) {
        inFlightRefresh = null;
      }
    });
  inFlightRefresh = { epoch, promise };
  return promise;
}

function scannedPagesFor(sessionId, contentGeneration) {
  const now = Date.now();
  const cached = scannedPagesBySession.get(sessionId);
  if (
    cached &&
    cached.contentGeneration === contentGeneration &&
    !failureExpired(cached, now)
  ) {
    // LRU sırası için yeniden ekle.
    scannedPagesBySession.delete(sessionId);
    scannedPagesBySession.set(sessionId, cached);
    return cached.promise;
  }

  // Session başına yalnız son generation tutulur; eski generation sonucu atılır.
  scannedPagesBySession.delete(sessionId);
  const entry = { contentGeneration, promise: null, failedAt: null };
  entry.promise = Promise.resolve()
    .then(() => detectScannedPages(sessionId, contentGeneration))
    .then((flags) => {
      if (!Array.isArray(flags) || flags.some((flag) => typeof flag !== "boolean")) {
        throw new Error("Taranmış sayfa tespiti beklenmeyen biçimde döndü");
      }
      return flags;
    })
    .catch((error) => {
      entry.failedAt = Date.now();
      console.error("Scanned page tespiti hatası:", error);
      return null;
    });
  scannedPagesBySession.set(sessionId, entry);
  while (scannedPagesBySession.size > MAX_CACHED_SESSIONS) {
    scannedPagesBySession.delete(scannedPagesBySession.keys().next().value);
  }
  return entry.promise;
}

export async function isPageScanned(sessionId, contentGeneration, pageIndex) {
  if (!sessionId) return false;
  const flags = await scannedPagesFor(sessionId, contentGeneration);
  return flags?.[pageIndex] === true;
}

export function resetOcrDocumentStateForTests() {
  languageEntry = null;
  inFlightRefresh = null;
  languageEpoch = 0;
  scannedPagesBySession.clear();
}
