import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { detectScannedPages, getAvailableOcrLanguages } from "./pdfState.js";
import {
  OCR_FAILURE_RETRY_AFTER_MS,
  OCR_LANGUAGE_CACHE_TTL_MS,
  getOcrLanguages,
  isPageScanned,
  refreshOcrLanguages,
  resetOcrDocumentStateForTests,
} from "./ocrDocumentState.js";

vi.mock("./pdfState.js", () => ({
  detectScannedPages: vi.fn(),
  getAvailableOcrLanguages: vi.fn(),
}));

let now;
let consoleError;

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  resetOcrDocumentStateForTests();
  now = vi.spyOn(Date, "now").mockReturnValue(10_000);
  consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
});

afterEach(() => {
  vi.clearAllMocks();
  now.mockRestore();
  consoleError.mockRestore();
});

describe("getOcrLanguages", () => {
  it("shares one backend call between concurrent and later callers within TTL", async () => {
    getAvailableOcrLanguages.mockResolvedValue(["eng", "tur"]);

    const results = await Promise.all([getOcrLanguages(), getOcrLanguages(), getOcrLanguages()]);
    expect(await getOcrLanguages()).toEqual(["eng", "tur"]);

    expect(results).toEqual([["eng", "tur"], ["eng", "tur"], ["eng", "tur"]]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(1);
    expect(getAvailableOcrLanguages).toHaveBeenCalledWith();
  });

  it("re-probes after OCR_LANGUAGE_CACHE_TTL_MS elapses", async () => {
    getAvailableOcrLanguages
      .mockResolvedValueOnce(["eng"])
      .mockResolvedValueOnce(["eng", "tur"]);

    expect(await getOcrLanguages()).toEqual(["eng"]);
    now.mockReturnValue(10_000 + OCR_LANGUAGE_CACHE_TTL_MS - 1);
    expect(await getOcrLanguages()).toEqual(["eng"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(1);

    now.mockReturnValue(10_000 + OCR_LANGUAGE_CACHE_TTL_MS);
    expect(await getOcrLanguages()).toEqual(["eng", "tur"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(2);
  });

  it("caches the failure fallback and retries once after the retry window", async () => {
    getAvailableOcrLanguages
      .mockRejectedValueOnce("Tesseract bulunamadı")
      .mockResolvedValueOnce(["eng", "deu"]);

    expect(await getOcrLanguages()).toEqual(["eng"]);
    now.mockReturnValue(10_000 + OCR_FAILURE_RETRY_AFTER_MS - 1);
    expect(await getOcrLanguages()).toEqual(["eng"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(1);

    now.mockReturnValue(10_000 + OCR_FAILURE_RETRY_AFTER_MS);
    expect(await getOcrLanguages()).toEqual(["eng", "deu"]);
    now.mockReturnValue(10_000 + OCR_FAILURE_RETRY_AFTER_MS * 5);
    expect(await getOcrLanguages()).toEqual(["eng", "deu"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(2);
  });

  it("treats a malformed language payload as a failure", async () => {
    getAvailableOcrLanguages.mockResolvedValue({ langs: ["eng"] });
    expect(await getOcrLanguages()).toEqual(["eng"]);
    expect(consoleError).toHaveBeenCalledOnce();
  });
});

describe("refreshOcrLanguages", () => {
  it("bypasses cache TTL and failure backoff, updates the shared cache, and deduplicates concurrent refreshes", async () => {
    const deferred = createDeferred();
    getAvailableOcrLanguages
      .mockResolvedValueOnce(["eng"])
      .mockReturnValueOnce(deferred.promise);

    expect(await getOcrLanguages()).toEqual(["eng"]);

    const refreshA = refreshOcrLanguages();
    const refreshB = refreshOcrLanguages();
    const concurrentRead = getOcrLanguages();
    await Promise.resolve();
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(2);
    expect(getAvailableOcrLanguages).toHaveBeenLastCalledWith(true);

    deferred.resolve(["eng", "tur", "deu"]);
    expect(await Promise.all([refreshA, refreshB, concurrentRead])).toEqual([
      ["eng", "tur", "deu"],
      ["eng", "tur", "deu"],
      ["eng", "tur", "deu"],
    ]);

    expect(await getOcrLanguages()).toEqual(["eng", "tur", "deu"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(2);
  });

  it("does not allow a slow stale initial probe to overwrite a newer refresh result", async () => {
    const slowInitial = createDeferred();
    const fastRefresh = createDeferred();
    getAvailableOcrLanguages
      .mockReturnValueOnce(slowInitial.promise)
      .mockReturnValueOnce(fastRefresh.promise);

    const initialPromise = getOcrLanguages();
    const refreshPromise = refreshOcrLanguages();
    fastRefresh.resolve(["eng", "tur"]);
    expect(await refreshPromise).toEqual(["eng", "tur"]);

    slowInitial.resolve(["eng"]);
    await initialPromise;

    expect(await getOcrLanguages()).toEqual(["eng", "tur"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(2);
  });

  it("propagates refresh errors without silently falling back or corrupting the prior valid cache", async () => {
    getAvailableOcrLanguages
      .mockResolvedValueOnce(["eng", "tur"])
      .mockRejectedValueOnce(new Error("Tesseract zaman aşımı"))
      .mockResolvedValueOnce(["eng", "tur", "fra"]);

    expect(await getOcrLanguages()).toEqual(["eng", "tur"]);
    await expect(refreshOcrLanguages()).rejects.toThrow("Tesseract zaman aşımı");

    // Previous valid cache remains intact for passive callers.
    expect(await getOcrLanguages()).toEqual(["eng", "tur"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(2);

    // Immediate manual retry bypasses backoff and succeeds.
    expect(await refreshOcrLanguages()).toEqual(["eng", "tur", "fra"]);
    expect(await getOcrLanguages()).toEqual(["eng", "tur", "fra"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(3);
  });

  it("rejects malformed refresh payloads and lets passive callers recover cleanly", async () => {
    const deferred = createDeferred();
    getAvailableOcrLanguages
      .mockResolvedValueOnce(["eng", "tur"])
      .mockReturnValueOnce(deferred.promise);

    expect(await getOcrLanguages()).toEqual(["eng", "tur"]);
    const refreshPromise = refreshOcrLanguages();
    const passiveRead = getOcrLanguages();
    deferred.resolve({ bad: true });

    await expect(refreshPromise).rejects.toThrow(/beklenmeyen biçimde/);
    expect(await passiveRead).toEqual(["eng", "tur"]);
  });

  it("does not leave an orphaned in-flight getOcrLanguages entry stuck forever when a concurrent refresh fails", async () => {
    const slowInitial = createDeferred();
    const failingRefresh = createDeferred();
    getAvailableOcrLanguages
      .mockReturnValueOnce(slowInitial.promise)
      .mockReturnValueOnce(failingRefresh.promise)
      .mockResolvedValueOnce(["eng", "tur"]);

    const initialPromise = getOcrLanguages();
    const refreshPromise = refreshOcrLanguages();

    failingRefresh.reject(new Error("Geçici hata"));
    await expect(refreshPromise).rejects.toThrow("Geçici hata");

    slowInitial.resolve(["eng"]);
    expect(await initialPromise).toEqual(["eng"]);

    // Subsequent getOcrLanguages() must start a fresh probe instead of sticking on orphaned epoch 1.
    expect(await getOcrLanguages()).toEqual(["eng", "tur"]);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(3);
  });
});

describe("isPageScanned", () => {
  it("runs one detection job per session generation for all pages", async () => {
    detectScannedPages.mockResolvedValue([true, false, true]);

    const flags = await Promise.all([0, 1, 2, 3].map((page) => isPageScanned("s1", 1, page)));

    expect(flags).toEqual([true, false, true, false]);
    expect(detectScannedPages).toHaveBeenCalledTimes(1);
    expect(detectScannedPages).toHaveBeenCalledWith("s1", 1);
  });

  it("replaces the cached generation when the content generation changes", async () => {
    detectScannedPages.mockResolvedValueOnce([true]).mockResolvedValueOnce([false]);

    expect(await isPageScanned("s1", 1, 0)).toBe(true);
    expect(await isPageScanned("s1", 2, 0)).toBe(false);
    expect(await isPageScanned("s1", 2, 0)).toBe(false);

    expect(detectScannedPages.mock.calls).toEqual([["s1", 1], ["s1", 2]]);
  });

  it("keeps sessions independent and bounds the cache", async () => {
    detectScannedPages.mockResolvedValue([true]);

    for (let index = 0; index < 9; index += 1) {
      await isPageScanned(`s${index}`, 1, 0);
    }
    await isPageScanned("s8", 1, 0);
    expect(detectScannedPages).toHaveBeenCalledTimes(9);

    // En eski session LRU sınırı nedeniyle düşmüştür.
    await isPageScanned("s0", 1, 0);
    expect(detectScannedPages).toHaveBeenCalledTimes(10);
  });

  it("caches detection failures as not scanned until the retry window elapses", async () => {
    detectScannedPages
      .mockRejectedValueOnce(new Error("SESSION_JOB_FAILED"))
      .mockResolvedValueOnce([true]);

    expect(await isPageScanned("s1", 1, 0)).toBe(false);
    expect(await isPageScanned("s1", 1, 0)).toBe(false);
    expect(detectScannedPages).toHaveBeenCalledTimes(1);

    now.mockReturnValue(10_000 + OCR_FAILURE_RETRY_AFTER_MS);
    expect(await isPageScanned("s1", 1, 0)).toBe(true);
    expect(detectScannedPages).toHaveBeenCalledTimes(2);
  });

  it("rejects malformed detection payloads", async () => {
    detectScannedPages.mockResolvedValue([true, "yes"]);
    expect(await isPageScanned("s1", 1, 0)).toBe(false);
    expect(consoleError).toHaveBeenCalledOnce();
  });

  it("does not start a job without a session", async () => {
    expect(await isPageScanned("", 1, 0)).toBe(false);
    expect(detectScannedPages).not.toHaveBeenCalled();
  });
});
