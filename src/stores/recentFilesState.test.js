import { describe, expect, it, vi } from "vitest";
import { compactParentDirectory, createRecentFilesState } from "./recentFilesState.svelte.js";

describe("compactParentDirectory", () => {
  it("hides OS user home prefixes while keeping helpful parent context", () => {
    const macHome = ["", "Users", "alice", "report.pdf"].join("/");
    const linuxHome = ["", "home", "alice", "report.pdf"].join("/");
    const winHome = ["C:", "Users", "alice", "report.pdf"].join("\\");
    const macDocs = ["", "Users", "alice", "Documents", "report.pdf"].join("/");
    const macNested = ["", "Users", "alice", "Documents", "2026", "report.pdf"].join("/");

    expect(compactParentDirectory(macHome)).toBe("~");
    expect(compactParentDirectory(linuxHome)).toBe("~");
    expect(compactParentDirectory(winHome)).toBe("~");
    expect(compactParentDirectory(macDocs)).toBe("Documents");
    expect(compactParentDirectory(macNested)).toBe("…/Documents/2026");
    expect(compactParentDirectory("/report.pdf")).toBe("");
  });
});

describe("createRecentFilesState", () => {
  it("refreshes statuses, computes missing counts, and drops stale async probe responses", async () => {
    let paths = ["/a.pdf", "/missing.pdf", "/denied.pdf"];
    let resolveFirst;
    let resolveSecond;
    const checkStatus = vi.fn()
      .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve; }))
      .mockImplementationOnce(() => new Promise((resolve) => { resolveSecond = resolve; }));

    const store = createRecentFilesState({
      getRecentFiles: () => paths,
      checkStatus,
      subscribe: () => () => {},
    });

    const first = store.refresh();
    expect(store.checking).toBe(true);
    const second = store.refresh();

    // Newer check resolves first.
    resolveSecond([
      { path: "/a.pdf", status: "exists", sizeBytes: 100, modifiedUnixMs: 1 },
      { path: "/missing.pdf", status: "missing", sizeBytes: null, modifiedUnixMs: null },
      { path: "/denied.pdf", status: "unreadable", sizeBytes: null, modifiedUnixMs: null },
    ]);
    await second;
    expect(store.checking).toBe(false);
    expect(store.hasMissing).toBe(true);
    expect(store.missingCount).toBe(2);

    // Older slow response arrives late and must be ignored.
    resolveFirst([
      { path: "/a.pdf", status: "missing", sizeBytes: null, modifiedUnixMs: null },
      { path: "/missing.pdf", status: "exists", sizeBytes: 1, modifiedUnixMs: 1 },
      { path: "/denied.pdf", status: "exists", sizeBytes: 1, modifiedUnixMs: 1 },
    ]);
    await first;

    expect(store.entries.map((entry) => [entry.path, entry.status])).toEqual([
      ["/a.pdf", "exists"],
      ["/missing.pdf", "missing"],
      ["/denied.pdf", "unreadable"],
    ]);
    store.destroy();
  });

  it("supports remove, pruneMissing, relocate, and clear while syncing config subscriptions", async () => {
    let paths = ["/old.pdf", "/ok.pdf"];
    let listener = null;
    const removeFile = vi.fn(async (target) => {
      paths = paths.filter((p) => p !== target);
      listener?.(paths);
      return true;
    });
    const relocateFile = vi.fn(async (oldPath, newPath) => {
      paths = paths.map((p) => (p === oldPath ? newPath : p));
      listener?.(paths);
      return {
        oldPath,
        newPath,
        transferredDocumentState: true,
        transferredReadingAnalytics: false,
      };
    });
    const pruneMissing = vi.fn(async (missingPaths) => {
      const set = new Set(missingPaths);
      const removed = paths.filter((p) => set.has(p));
      paths = paths.filter((p) => !set.has(p));
      listener?.(paths);
      return { removed, remaining: paths };
    });
    const clearAll = vi.fn(async () => {
      paths = [];
      listener?.(paths);
      return true;
    });

    const store = createRecentFilesState({
      getRecentFiles: () => paths,
      checkStatus: vi.fn(async () => [
        { path: "/old.pdf", status: "missing", sizeBytes: null, modifiedUnixMs: null },
        { path: "/ok.pdf", status: "exists", sizeBytes: 50, modifiedUnixMs: 2 },
      ]),
      removeFile,
      pruneMissing,
      clearAll,
      relocateFile,
      subscribe: (fn) => {
        listener = fn;
        return () => { listener = null; };
      },
    });

    await store.refresh();
    expect(store.missingCount).toBe(1);

    const relocated = await store.relocate("/old.pdf", "/moved/new.pdf");
    expect(relocated.transferredDocumentState).toBe(true);
    expect(store.relocatingPath).toBeNull();
    expect(store.entries.find((e) => e.path === "/moved/new.pdf")?.status).toBe("exists");
    expect(store.hasMissing).toBe(false);

    store.markStatus("/ok.pdf", "missing");
    expect(store.missingCount).toBe(1);

    await store.pruneMissing();
    expect(pruneMissing).toHaveBeenCalledWith(["/ok.pdf"]);
    expect(store.entries.map((e) => e.path)).toEqual(["/moved/new.pdf"]);

    await store.remove("/moved/new.pdf");
    expect(store.entries).toEqual([]);

    paths = ["/x.pdf"];
    store.syncFromConfig();
    await store.clear();
    expect(store.entries).toEqual([]);
    store.destroy();
  });
});
