import { beforeEach, describe, expect, it, vi } from "vitest";

const platform = vi.hoisted(() => ({
  readAppConfig: vi.fn(),
  writeAppConfig: vi.fn(),
}));
vi.mock("./services/backend/platform.js", () => platform);

// configManager keeps its cache at module level, so every test loads a fresh copy.
async function loadConfig(stored = null) {
  vi.resetModules();
  platform.readAppConfig.mockResolvedValue(stored === null ? null : JSON.stringify(stored));
  const config = await import("./configManager.js");
  await config.initConfig();
  return config;
}

const lastWritten = () => JSON.parse(platform.writeAppConfig.mock.calls.at(-1)[0]);

describe("configManager", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    platform.writeAppConfig.mockResolvedValue(undefined);
  });

  it("loads stored settings through the backend and writes no file on startup", async () => {
    const config = await loadConfig({ recentFiles: ["/a.pdf"], documentStates: { "/a.pdf": { page: 3 } } });

    expect(config.getConfigRecentFiles()).toEqual(["/a.pdf"]);
    expect(config.getDocumentState("/a.pdf")).toEqual({ page: 3 });
    expect(platform.writeAppConfig).not.toHaveBeenCalled();
  });

  it("starts from defaults when the backend has no config", async () => {
    const config = await loadConfig(null);

    expect(config.getConfigRecentFiles()).toEqual([]);
    expect(config.getDocumentState("/a.pdf")).toBeNull();
  });

  it("merges a document state and writes the whole config", async () => {
    const config = await loadConfig({ recentFiles: [], documentStates: { "/a.pdf": { page: 1, zoom: 1.5 } } });

    await config.saveDocumentState("/a.pdf", { page: 4 });

    expect(lastWritten()).toEqual({ recentFiles: [], documentStates: { "/a.pdf": { page: 4, zoom: 1.5 } } });
  });

  it("evicts the least recently updated document states beyond the limit", async () => {
    const { MAX_DOCUMENT_STATES } = await loadConfig(null);
    const states = Object.fromEntries(
      Array.from({ length: MAX_DOCUMENT_STATES }, (_, index) => [`/doc-${index}.pdf`, { page: index }]),
    );
    const config = await loadConfig({ recentFiles: [], documentStates: states });

    // Touching the oldest entry makes it the newest, so the next insert evicts doc-1 instead.
    await config.saveDocumentState("/doc-0.pdf", { page: 99 });
    await config.saveDocumentState("/new.pdf", { page: 1 });

    const written = Object.keys(lastWritten().documentStates);
    expect(written).toHaveLength(MAX_DOCUMENT_STATES);
    expect(written).not.toContain("/doc-1.pdf");
    expect(written.slice(-2)).toEqual(["/doc-0.pdf", "/new.pdf"]);
    expect(config.getDocumentState("/doc-0.pdf")).toEqual({ page: 99 });
  });

  it("trims an oversized stored map on load", async () => {
    const { MAX_DOCUMENT_STATES } = await loadConfig(null);
    const states = Object.fromEntries(
      Array.from({ length: MAX_DOCUMENT_STATES + 5 }, (_, index) => [`/doc-${index}.pdf`, { page: index }]),
    );
    const config = await loadConfig({ recentFiles: [], documentStates: states });

    expect(config.getDocumentState("/doc-4.pdf")).toBeNull();
    expect(config.getDocumentState("/doc-5.pdf")).toEqual({ page: 5 });
  });

  it("serializes overlapping saves so the last write carries the newest state", async () => {
    const config = await loadConfig(null);
    let releaseFirst;
    platform.writeAppConfig.mockImplementationOnce(() => new Promise((resolve) => { releaseFirst = resolve; }));

    const first = config.addRecentFile("/a.pdf");
    const second = config.saveDocumentState("/a.pdf", { page: 2 });
    await Promise.resolve();
    expect(platform.writeAppConfig).toHaveBeenCalledTimes(1);

    releaseFirst();
    await Promise.all([first, second]);

    expect(platform.writeAppConfig).toHaveBeenCalledTimes(2);
    expect(lastWritten()).toEqual({ recentFiles: ["/a.pdf"], documentStates: { "/a.pdf": { page: 2 } } });
  });

  it("keeps later saves working after a failed write", async () => {
    const config = await loadConfig(null);
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    platform.writeAppConfig.mockRejectedValueOnce(new Error("disk full"));

    await config.addRecentFile("/a.pdf");
    await config.addRecentFile("/b.pdf");

    expect(consoleError).toHaveBeenCalledWith("Config save error:", expect.any(Error));
    expect(lastWritten().recentFiles).toEqual(["/b.pdf", "/a.pdf"]);
    consoleError.mockRestore();
  });

  describe("reading analytics persistence", () => {
    it("encodes and parses visited page intervals canonically while enforcing segment and length caps", async () => {
      const config = await loadConfig(null);

      expect(config.encodeVisitedPageRanges([5, 0, 1, 2, 2, -1, 1.5, NaN, 6, 10])).toBe("0-2,5-6,10");
      expect(config.parseVisitedPageIntervals("0-2, 5-6, 10, bad, -3, 9999999")).toEqual([[0, 2], [5, 6], [10, 10]]);
      expect(config.countVisitedPageIntervals([[0, 2], [5, 6], [10, 10]])).toBe(6);
      expect(config.containsVisitedPage([[0, 2], [5, 6], [10, 10]], 6)).toBe(true);
      expect(config.containsVisitedPage([[0, 2], [5, 6], [10, 10]], 4)).toBe(false);

      const disjointPages = Array.from({ length: 120 }, (_, i) => i * 2);
      const bounded = config.encodeVisitedPageRanges(disjointPages);
      expect(bounded.length).toBeLessThanOrEqual(config.MAX_VISITED_PAGE_RANGES_LENGTH);
      expect(bounded.split(",").length).toBeLessThanOrEqual(config.MAX_VISITED_PAGE_SEGMENTS);
    });

    it("normalizes 200 wide-range entries (0-100000) in O(K log K) without expanding integers", async () => {
      const wideAnalytics = Object.fromEntries(
        Array.from({ length: 200 }, (_, index) => [
          `/wide-${index}.pdf`,
          {
            totalReadingSeconds: 600,
            sessionCount: 2,
            visitedPageCount: 1,
            visitedPageRanges: "0-100000",
            lastReadAt: "2026-12-30T10:00:00.000Z",
          },
        ]),
      );

      const startMs = performance.now();
      const config = await loadConfig({
        recentFiles: [],
        documentStates: {},
        readingAnalytics: wideAnalytics,
      });
      const elapsedMs = performance.now() - startMs;

      expect(config.getReadingAnalytics("/wide-0.pdf")).toEqual({
        totalReadingSeconds: 600,
        sessionCount: 2,
        visitedPageCount: 100001,
        visitedPageRanges: "0-100000",
        lastReadAt: "2026-12-30T10:00:00.000Z",
      });
      // Interval math avoids ~40M iterations; 200 wide entries complete well under 500ms.
      expect(elapsedMs).toBeLessThan(500);
    });

    it("sanitizes malformed/corrupt analytics entries and strips unknown keys", async () => {
      const config = await loadConfig({
        recentFiles: [],
        documentStates: {},
        readingAnalytics: {
          "/corrupt.pdf": {
            totalReadingSeconds: -50,
            sessionCount: Number.NaN,
            visitedPageCount: -3,
            visitedPageRanges: "abc,2-4,-1,4",
            lastReadAt: "not-a-date",
            rawPdfContent: "NEVER STORE THIS",
          },
          "/bad-shape.pdf": ["not", "an", "object"],
          "": { totalReadingSeconds: 10 },
        },
      });

      expect(config.getReadingAnalytics("/bad-shape.pdf")).toBeNull();
      expect(config.getReadingAnalytics("/corrupt.pdf")).toEqual({
        totalReadingSeconds: 0,
        sessionCount: 0,
        visitedPageCount: 3,
        visitedPageRanges: "2-4",
        lastReadAt: null,
      });
    });

    it("round-trips reading analytics through saveConfig and supports per-document reset", async () => {
      const config = await loadConfig(null);

      const saved = await config.saveReadingAnalytics("/book.pdf", {
        totalReadingSeconds: 185.9,
        sessionCount: 2,
        visitedPageCount: 4,
        visitedPageRanges: "0-2,9",
        lastReadAt: "2026-12-30T10:15:00.000Z",
        extraField: "ignored",
      });

      expect(saved).toEqual({
        totalReadingSeconds: 185,
        sessionCount: 2,
        visitedPageCount: 4,
        visitedPageRanges: "0-2,9",
        lastReadAt: "2026-12-30T10:15:00.000Z",
      });
      expect(config.getReadingAnalytics("/book.pdf")).toEqual(saved);
      expect(lastWritten().readingAnalytics["/book.pdf"]).toEqual(saved);
      expect(lastWritten().readingAnalytics["/book.pdf"]).not.toHaveProperty("extraField");

      expect(await config.resetReadingAnalytics("/missing.pdf")).toBe(false);
      expect(await config.resetReadingAnalytics("/book.pdf")).toBe(true);
      expect(config.getReadingAnalytics("/book.pdf")).toBeNull();
      expect(lastWritten().readingAnalytics).toEqual({});
    });

    it("evicts least-recently-updated reading analytics beyond MAX_DOCUMENT_STATES and stays well below 1 MiB", async () => {
      const { MAX_DOCUMENT_STATES } = await loadConfig(null);
      const maxRanges = Array.from({ length: 100 }, (_, i) => i * 2).join(",");
      const analytics = Object.fromEntries(
        Array.from({ length: MAX_DOCUMENT_STATES }, (_, index) => [
          `/docs/folder/long-document-name-${index}.pdf`,
          {
            totalReadingSeconds: 100 + index,
            sessionCount: 3,
            visitedPageCount: 100,
            visitedPageRanges: maxRanges,
            lastReadAt: "2026-12-30T10:00:00.000Z",
          },
        ]),
      );
      const config = await loadConfig({ recentFiles: [], documentStates: {}, readingAnalytics: analytics });

      await config.saveReadingAnalytics("/docs/folder/long-document-name-0.pdf", {
        totalReadingSeconds: 999,
        sessionCount: 4,
        visitedPageCount: 101,
        visitedPageRanges: maxRanges,
        lastReadAt: "2026-12-30T11:00:00.000Z",
      });
      await config.saveReadingAnalytics("/docs/folder/new-doc.pdf", {
        totalReadingSeconds: 12,
        sessionCount: 1,
        visitedPageCount: 1,
        visitedPageRanges: "0",
        lastReadAt: "2026-12-30T11:05:00.000Z",
      });

      const rawJson = platform.writeAppConfig.mock.calls.at(-1)[0];
      const writtenKeys = Object.keys(JSON.parse(rawJson).readingAnalytics);
      expect(writtenKeys).toHaveLength(MAX_DOCUMENT_STATES);
      expect(writtenKeys).not.toContain("/docs/folder/long-document-name-1.pdf");
      expect(writtenKeys.slice(-2)).toEqual([
        "/docs/folder/long-document-name-0.pdf",
        "/docs/folder/new-doc.pdf",
      ]);
      // Must stay far under Rust app_config::MAX_CONFIG_BYTES (1 MiB).
      expect(rawJson.length).toBeLessThan(200 * 1024);
    });

    it("recovers cleanly when readingAnalytics in stored config is not an object", async () => {
      const config = await loadConfig({
        recentFiles: ["/a.pdf"],
        documentStates: {},
        readingAnalytics: "corrupted-string",
      });

      expect(config.getReadingAnalytics("/a.pdf")).toBeNull();
      await config.saveReadingAnalytics("/a.pdf", { totalReadingSeconds: 5, sessionCount: 1, visitedPageCount: 1, visitedPageRanges: "0" });
      expect(config.getReadingAnalytics("/a.pdf")?.totalReadingSeconds).toBe(5);
    });
  });
});
