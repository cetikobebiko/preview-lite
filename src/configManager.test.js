import { beforeEach, describe, expect, it, vi } from "vitest";

const platform = vi.hoisted(() => ({
  readAppConfig: vi.fn(),
  writeAppConfig: vi.fn(),
  checkRecentFilesStatus: vi.fn(),
  relocateRecentFile: vi.fn(),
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
    platform.checkRecentFilesStatus.mockResolvedValue([]);
    platform.relocateRecentFile.mockResolvedValue({
      configJson: JSON.stringify({ recentFiles: [], documentStates: {} }),
      transferredDocumentState: false,
      transferredReadingAnalytics: false,
    });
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

  describe("recent files lifecycle and privacy (Item 37)", () => {
    it("strips _privatePathsVault on load and never serializes it on write", async () => {
      const config = await loadConfig({
        recentFiles: ["/a.pdf"],
        documentStates: { "/a.pdf": { pageIndex: 2 } },
        _privatePathsVault: { v: 1, ciphertext: "leak" },
      });

      await config.addRecentFile("/b.pdf");
      const written = lastWritten();
      expect(written).not.toHaveProperty("_privatePathsVault");
      expect(written.recentFiles).toEqual(["/b.pdf", "/a.pdf"]);
    });

    it("checks recent file statuses with empty short-circuit, normalization, and 64-path cap", async () => {
      const config = await loadConfig({ recentFiles: [] });

      expect(await config.checkRecentFilesStatus([])).toEqual([]);
      expect(platform.checkRecentFilesStatus).not.toHaveBeenCalled();

      platform.checkRecentFilesStatus.mockResolvedValueOnce([
        { path: "/ok.pdf", status: "exists", sizeBytes: 1024, modifiedUnixMs: 1700000000000 },
        { path: "/gone.pdf", status: "missing", sizeBytes: null, modifiedUnixMs: null },
        { path: "/weird.pdf", status: "unexpected", sizeBytes: Number.NaN, modifiedUnixMs: null },
      ]);
      const statuses = await config.checkRecentFilesStatus(["/ok.pdf", "", "/gone.pdf", "/weird.pdf"]);
      expect(platform.checkRecentFilesStatus).toHaveBeenCalledWith(["/ok.pdf", "/gone.pdf", "/weird.pdf"]);
      expect(statuses).toEqual([
        { path: "/ok.pdf", status: "exists", sizeBytes: 1024, modifiedUnixMs: 1700000000000 },
        { path: "/gone.pdf", status: "missing", sizeBytes: null, modifiedUnixMs: null },
        { path: "/weird.pdf", status: "unreadable", sizeBytes: null, modifiedUnixMs: null },
      ]);

      const oversized = Array.from({ length: 80 }, (_, index) => `/doc-${index}.pdf`);
      platform.checkRecentFilesStatus.mockResolvedValueOnce([]);
      await config.checkRecentFilesStatus(oversized);
      expect(platform.checkRecentFilesStatus.mock.calls.at(-1)[0]).toHaveLength(config.MAX_STATUS_CHECK_PATHS);
    });

    it("supports removing a single recent file, pruning missing entries, and clearing the list", async () => {
      const config = await loadConfig({ recentFiles: ["/a.pdf", "/missing.pdf", "/unreadable.pdf", "/b.pdf"] });
      const events = [];
      const unsubscribe = config.subscribeRecentFiles((list) => events.push(list));

      expect(await config.removeRecentFile("/not-in-list.pdf")).toBe(false);
      expect(platform.writeAppConfig).not.toHaveBeenCalled();

      expect(await config.removeRecentFile("/b.pdf")).toBe(true);
      expect(config.getConfigRecentFiles()).toEqual(["/a.pdf", "/missing.pdf", "/unreadable.pdf"]);
      expect(lastWritten().recentFiles).toEqual(["/a.pdf", "/missing.pdf", "/unreadable.pdf"]);

      platform.checkRecentFilesStatus.mockResolvedValueOnce([
        { path: "/a.pdf", status: "exists", sizeBytes: 10, modifiedUnixMs: 1 },
        { path: "/missing.pdf", status: "missing", sizeBytes: null, modifiedUnixMs: null },
        { path: "/unreadable.pdf", status: "unreadable", sizeBytes: null, modifiedUnixMs: null },
      ]);
      const pruned = await config.pruneMissingRecentFiles();
      expect(pruned).toEqual({
        removed: ["/missing.pdf", "/unreadable.pdf"],
        remaining: ["/a.pdf"],
      });
      expect(lastWritten().recentFiles).toEqual(["/a.pdf"]);

      expect(await config.clearRecentFiles()).toBe(true);
      expect(config.getConfigRecentFiles()).toEqual([]);
      expect(await config.clearRecentFiles()).toBe(false);
      expect(events).toEqual([
        ["/a.pdf", "/missing.pdf", "/unreadable.pdf"],
        ["/a.pdf"],
        [],
      ]);
      unsubscribe();
    });

    it("serializes relocateRecentFileEntry on saveQueue, syncs transferred state, and recovers after error", async () => {
      const config = await loadConfig({
        recentFiles: ["/old.pdf", "/other.pdf"],
        documentStates: { "/old.pdf": { pageIndex: 7, scale: 1.5 } },
        readingAnalytics: {
          "/old.pdf": {
            totalReadingSeconds: 420,
            sessionCount: 3,
            visitedPageCount: 8,
            visitedPageRanges: "0-7",
            lastReadAt: "2026-12-30T10:00:00.000Z",
          },
        },
      });

      let releasePendingWrite;
      platform.writeAppConfig.mockImplementationOnce(
        () => new Promise((resolve) => { releasePendingWrite = resolve; }),
      );
      platform.relocateRecentFile.mockResolvedValueOnce({
        configJson: JSON.stringify({
          recentFiles: ["/moved/new.pdf", "/other.pdf"],
          documentStates: { "/moved/new.pdf": { pageIndex: 7, scale: 1.5 } },
          readingAnalytics: {
            "/moved/new.pdf": {
              totalReadingSeconds: 420,
              sessionCount: 3,
              visitedPageCount: 8,
              visitedPageRanges: "0-7",
              lastReadAt: "2026-12-30T10:00:00.000Z",
            },
          },
        }),
        transferredDocumentState: true,
        transferredReadingAnalytics: true,
      });

      // Start a write, queue relocate behind it, and queue another write after relocate.
      const pendingSave = config.saveDocumentState("/other.pdf", { pageIndex: 2 });
      const relocating = config.relocateRecentFileEntry("/old.pdf", "/moved/new.pdf");
      await Promise.resolve();
      expect(platform.relocateRecentFile).not.toHaveBeenCalled();

      releasePendingWrite();
      const [_, result] = await Promise.all([pendingSave, relocating]);

      expect(platform.relocateRecentFile).toHaveBeenCalledExactlyOnceWith("/old.pdf", "/moved/new.pdf");
      expect(result).toEqual({
        oldPath: "/old.pdf",
        newPath: "/moved/new.pdf",
        transferredDocumentState: true,
        transferredReadingAnalytics: true,
        recentFiles: ["/moved/new.pdf", "/other.pdf"],
      });
      expect(config.getDocumentState("/old.pdf")).toBeNull();
      expect(config.getDocumentState("/moved/new.pdf")).toEqual({ pageIndex: 7, scale: 1.5 });
      expect(config.getReadingAnalytics("/moved/new.pdf")?.totalReadingSeconds).toBe(420);

      // A failed relocate must propagate its error and keep later saves functional.
      platform.relocateRecentFile.mockRejectedValueOnce(new Error("TARGET_UNREADABLE"));
      await expect(config.relocateRecentFileEntry("/other.pdf", "/bad.pdf")).rejects.toThrow("TARGET_UNREADABLE");

      await config.addRecentFile("/fresh.pdf");
      expect(lastWritten().recentFiles[0]).toBe("/fresh.pdf");
    });
  });
});
