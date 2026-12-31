import { describe, expect, it, vi } from "vitest";

vi.mock("../platform/dialogs.js", () => ({ ask: vi.fn(), open: vi.fn(), save: vi.fn() }));
vi.mock("../../configManager.js", () => ({
  addRecentFile: vi.fn(async () => undefined),
  checkRecentFilesStatus: vi.fn(async () => []),
  clearRecentFiles: vi.fn(async () => true),
  getDocumentState: vi.fn(() => null),
  pruneMissingRecentFiles: vi.fn(async () => ({ removed: [], remaining: [] })),
  relocateRecentFileEntry: vi.fn(async (oldPath, newPath) => ({
    oldPath,
    newPath,
    transferredDocumentState: true,
    transferredReadingAnalytics: false,
    recentFiles: [newPath],
  })),
  removeRecentFile: vi.fn(async () => true),
  saveDocumentState: vi.fn(async () => undefined),
}));
vi.mock("../backend/index.js", async (importOriginal) => ({
  ...(await importOriginal()),
  getSessionPageCount: vi.fn(async () => 3),
  getSessionPdfMetadata: vi.fn(async () => ({ title: "", author: "", subject: "", keywords: "", creator: "", producer: "" })),
  getSessionPageLabels: vi.fn(async () => [
    { startPage: 0, style: "lower_roman", prefix: "", firstNumber: 1 },
    { startPage: 1, style: "decimal", prefix: "", firstNumber: 1 },
  ]),
}));

const { createDocumentRuntime } = await import("./documentRuntime.js");
const { ask, open } = await import("../platform/dialogs.js");
const { checkRecentFilesStatus } = await import("../../configManager.js");
const { getSessionPageLabels, getSessionPdfMetadata } = await import("../backend/index.js");

function setup(activeSessionId = "doc-a", overrides = {}) {
  const documentSession = {
    activeSessionId,
    contentGeneration: 2,
    applySnapshot: vi.fn(() => true),
    get active() { return null; },
  };
  const viewer = { pageOrder: [0, 1, 2, 3], currentPageIndex: 3, historyStack: [1], forwardStack: [2], activeImageSourcePath: "" };
  const applyPageScopedMutation = vi.fn();
  const onToast = vi.fn();
  const onError = vi.fn();
  const runtime = createDocumentRuntime({
    documentSession,
    renderSession: { snapshot: () => ({}) },
    viewer,
    annotation: {},
    viewerController: { activatePdf: vi.fn(async () => undefined) },
    ui: { closeModal: vi.fn() },
    tick: async () => undefined,
    getCanvas: () => null,
    getIsMounted: () => true,
    invalidateSearch: vi.fn(),
    onToast,
    onError,
    passwordPresentation: { show: vi.fn(), error: vi.fn(), dismiss: vi.fn() },
    applyPageScopedMutation,
    ...overrides,
  });
  return { runtime, viewer, documentSession, applyPageScopedMutation, onToast, onError };
}

describe("documentRuntime.applyMutationSnapshot page remapping", () => {
  it("remaps page-scoped state for the active session before refreshing the page order", async () => {
    const { runtime, viewer, applyPageScopedMutation } = setup();
    const mapPageIndex = vi.fn();
    await runtime.applyMutationSnapshot({ id: "doc-a", contentGeneration: 2, stateRevision: 5 }, { mapPageIndex });
    expect(applyPageScopedMutation).toHaveBeenCalledWith("doc-a", { mapPageIndex });
    expect(viewer.pageOrder).toEqual([0, 1, 2]);
  });

  it("does not remap for mutations without a page mapping or for another session", async () => {
    const { runtime, applyPageScopedMutation } = setup();
    await runtime.applyMutationSnapshot({ id: "doc-a", contentGeneration: 2, stateRevision: 5 });
    await runtime.applyMutationSnapshot({ id: "doc-b", contentGeneration: 2, stateRevision: 5 }, { mapPageIndex: vi.fn() });
    expect(applyPageScopedMutation).not.toHaveBeenCalled();
  });

  it("still remaps when a newer snapshot already superseded this mutation's snapshot", async () => {
    const { runtime, documentSession, applyPageScopedMutation } = setup();
    documentSession.applySnapshot.mockReturnValue(false);
    await runtime.applyMutationSnapshot({ id: "doc-a", contentGeneration: 2, stateRevision: 5 }, { mapPageIndex: vi.fn() });
    expect(applyPageScopedMutation).toHaveBeenCalledTimes(1);
  });

  it("refreshes page labels for the snapshot it applied", async () => {
    const { runtime, viewer } = setup();
    await runtime.applyMutationSnapshot({ id: "doc-a", contentGeneration: 2, stateRevision: 5 });
    await vi.waitFor(() => expect(viewer.pageLabels).toEqual(["i", "1", "2"]));
  });

  it("drops page labels that arrive after the generation moved on", async () => {
    const { runtime, viewer, documentSession } = setup();
    let release;
    getSessionPageLabels.mockReturnValueOnce(new Promise((resolve) => { release = resolve; }));
    await runtime.applyMutationSnapshot({ id: "doc-a", contentGeneration: 2, stateRevision: 5 });
    documentSession.contentGeneration = 3;
    release([{ startPage: 0, style: "upper_alpha", prefix: "", firstNumber: 1 }]);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(viewer.pageLabels).toBeUndefined();
  });

  it("refreshes pdfMetadata with creator and producer and defaults missing producer to empty string", async () => {
    const { runtime, viewer } = setup();
    getSessionPdfMetadata.mockResolvedValueOnce({
      title: "T",
      author: "A",
      subject: "S",
      keywords: "K",
      creator: "C",
      producer: "P",
    });
    await runtime.applyMutationSnapshot({ id: "doc-a", contentGeneration: 2, stateRevision: 5 });
    await vi.waitFor(() => expect(viewer.pdfMetadata).toEqual({
      title: "T",
      author: "A",
      subject: "S",
      keywords: "K",
      creator: "C",
      producer: "P",
    }));

    getSessionPdfMetadata.mockResolvedValueOnce({
      title: "T2",
      author: "A2",
      subject: "S2",
      keywords: "K2",
      creator: "C2",
    });
    await runtime.applyMutationSnapshot({ id: "doc-a", contentGeneration: 2, stateRevision: 6 });
    await vi.waitFor(() => expect(viewer.pdfMetadata).toEqual({
      title: "T2",
      author: "A2",
      subject: "S2",
      keywords: "K2",
      creator: "C2",
      producer: "",
    }));
  });
});

describe("documentRuntime recent-file actions", () => {
  it("offers relocate or remove when opening a recent file that has gone missing", async () => {
    const recentFilesState = {
      markStatus: vi.fn(),
      remove: vi.fn(async () => true),
      relocate: vi.fn(async (oldPath, newPath) => ({
        oldPath,
        newPath,
        transferredDocumentState: true,
        transferredReadingAnalytics: false,
      })),
      pruneMissing: vi.fn(async () => ({ removed: ["/gone.pdf"], remaining: [] })),
      clear: vi.fn(async () => true),
      refresh: vi.fn(async () => []),
    };
    const { runtime, onToast } = setup("doc-a", { recentFilesState });

    // User chooses NOT to relocate, then confirms removal from list.
    checkRecentFilesStatus.mockResolvedValueOnce([
      { path: "/gone.pdf", status: "missing", sizeBytes: null, modifiedUnixMs: null },
    ]);
    ask.mockResolvedValueOnce(false).mockResolvedValueOnce(true);

    const res = await runtime.openRecentFile("/gone.pdf");
    expect(res).toEqual({ status: "removed", path: "/gone.pdf" });
    expect(recentFilesState.markStatus).toHaveBeenCalledWith(
      "/gone.pdf",
      "missing",
      expect.objectContaining({ path: "/gone.pdf", status: "missing" }),
    );
    expect(recentFilesState.remove).toHaveBeenCalledWith("/gone.pdf");
    expect(onToast).toHaveBeenCalledWith("Son dosyalardan kaldırıldı: gone.pdf");
  });

  it("relocates a missing file, preserves state, and reports the toast", async () => {
    const recentFilesState = {
      markStatus: vi.fn(),
      relocate: vi.fn(async (oldPath, newPath) => ({
        oldPath,
        newPath,
        transferredDocumentState: true,
        transferredReadingAnalytics: true,
      })),
    };
    const { runtime, onToast, onError } = setup("doc-a", { recentFilesState });
    open.mockResolvedValueOnce("/moved/rapor.pdf");

    const res = await runtime.relocateRecentFile("/old/rapor.pdf");
    expect(res.status).toBe("relocated");
    expect(recentFilesState.relocate).toHaveBeenCalledWith("/old/rapor.pdf", "/moved/rapor.pdf");
    expect(onToast).toHaveBeenCalledWith("Dosya yeni konumuna bağlandı (durum korundu): rapor.pdf");
    expect(onError).toHaveBeenCalledWith("");
  });

  it("prunes missing entries and requires confirmation before clearing the recent list", async () => {
    const recentFilesState = {
      pruneMissing: vi.fn(async () => ({ removed: ["/a.pdf", "/b.pdf"], remaining: ["/c.pdf"] })),
      clear: vi.fn(async () => true),
    };
    const { runtime, onToast } = setup("doc-a", { recentFilesState });

    await runtime.pruneMissingRecentFiles();
    expect(onToast).toHaveBeenCalledWith("2 eksik dosya listeden temizlendi.");

    ask.mockResolvedValueOnce(false);
    expect(await runtime.clearRecentFiles()).toBe(false);
    expect(recentFilesState.clear).not.toHaveBeenCalled();

    ask.mockResolvedValueOnce(true);
    expect(await runtime.clearRecentFiles()).toBe(true);
    expect(recentFilesState.clear).toHaveBeenCalledOnce();
    expect(onToast).toHaveBeenCalledWith("Son dosyalar listesi temizlendi.");
  });
});
