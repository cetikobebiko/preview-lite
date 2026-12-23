import { describe, expect, it, vi } from "vitest";
import { createFeatureRuntime } from "./featureRuntime.js";
import { createDocumentScopedStateReconciler } from "./documentScopedState.js";
import { createAnnotationState } from "../../stores/annotationState.svelte.js";
import { SignatureLossDeclinedError } from "../signatureLossGuard.js";

const dialogMocks = vi.hoisted(() => ({ save: vi.fn(), open: vi.fn(), ask: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);

describe("featureRuntime lifecycle & façade assertions", () => {
  function setupTestRuntime(overrides = {}) {
    const searchControllerMock = {
      start: vi.fn(),
      destroy: vi.fn(),
      invalidate: vi.fn(),
      handleQueryEvent: vi.fn(),
      handleHighlight: vi.fn(),
    };
    const sensitiveScanControllerMock = {
      start: vi.fn(),
      scan: vi.fn(),
      reconcileContext: vi.fn(),
      destroy: vi.fn(),
    };
    const secureRedactionControllerMock = {
      start: vi.fn(), destroy: vi.fn(), plan: vi.fn(), execute: vi.fn(), cancelPlanning: vi.fn(),
      cancelExecution: vi.fn(), reconcileContext: vi.fn(), addManualRegion: vi.fn(),
      promoteSensitiveScanItem: vi.fn(), removeRegion: vi.fn(), clearRegions: vi.fn(),
      updatePolicy: vi.fn(), setAcknowledgement: vi.fn(), setSelectionMode: vi.fn(), newRedaction: vi.fn(),
    };
    const sanitizationControllerMock = {
      start: vi.fn(), destroy: vi.fn(), inspect: vi.fn(), updatePolicy: vi.fn(), setAcknowledgement: vi.fn(),
      execute: vi.fn(), cancel: vi.fn(), cancelInspection: vi.fn(), cancelExecution: vi.fn(),
      reconcileContext: vi.fn(), reset: vi.fn(),
    };

    const createExportController = vi.fn(() => ({ exportCurrentPageImage: vi.fn() }));
    const createSearchControllerMock = vi.fn(() => searchControllerMock);
    const createSensitiveScanControllerMock = vi.fn(() => sensitiveScanControllerMock);
    const createSecureRedactionControllerMock = vi.fn(() => secureRedactionControllerMock);
    const createSanitizationControllerMock = vi.fn(() => sanitizationControllerMock);

    const exportActions = {
      exportPage: vi.fn(),
      extractPages: vi.fn(),
      convertImage: vi.fn(),
    };

    const unlistenTts = vi.fn();
    const listenToEvent = vi.fn(async () => unlistenTts);

    const runtime = createFeatureRuntime({
      viewer: { activeImageSourcePath: "", currentPageIndex: 0, pageOrder: [], rotation: 0, flipH: false, flipV: false },
      annotation: { annotationsMap: {} },
      documentSession: { activeSessionId: "session-1", contentGeneration: 1 },
      searchState: { clearHighlightScroll: vi.fn(), reset: vi.fn() },
      sensitiveScanState: {
        logicalHighlightsByPage: {
          0: [{ x: 0.1, y: 0.2, width: 0.3, height: 0.4 }],
        },
        reset: vi.fn(),
      },
      secureRedactionState: { pendingRegions: [], reset: vi.fn() },
      sanitizationState: { reset: vi.fn() },
      ui: { openModal: vi.fn(), closeModal: vi.fn(), togglePanel: vi.fn(), setPanel: vi.fn(), isModalOpen: vi.fn(() => true), panels: { sensitiveDataScan: true } },
      asyncPrompt: { request: vi.fn() },
      viewerRuntime: { navigation: { toggleBookMode: vi.fn(), resetZoom: vi.fn() }, render: vi.fn() },
      documentRuntime: { isPdf: true, isLoadedPdfDocument: true, activeDisplayPath: "/test.pdf", fileName: "document.pdf", openFile: vi.fn() },
      callbacks: { isMounted: () => true, saveSettings: vi.fn() },
      tick: async () => {},
      onToast: vi.fn(),
      onError: vi.fn(),
      exportActions,
      createExportController,
      createSearchController: createSearchControllerMock,
      createSensitiveDataScanController: createSensitiveScanControllerMock,
      createSecureRedactionController: createSecureRedactionControllerMock,
      createSanitizationController: createSanitizationControllerMock,
      listenToEvent,
      ...overrides,
    });

    return {
      runtime,
      listenToEvent,
      unlistenTts,
      searchControllerMock,
      sensitiveScanControllerMock,
      secureRedactionControllerMock,
      sanitizationControllerMock,
      createExportController,
    };
  }

  describe("insert-blank-page-after-current command", () => {
    function setupBlankPageRuntime({ resolveSize, insert, viewer, documentRuntime } = {}) {
      const onToast = vi.fn();
      const onError = vi.fn();
      const blankPageActions = {
        resolveSize: resolveSize ?? vi.fn(async () => ({ width: 792, height: 612 })),
        insert: insert ?? vi.fn(async () => ({ id: "session-1", contentGeneration: 2 })),
      };
      const applyMutationSnapshot = vi.fn(async () => {});
      const { runtime } = setupTestRuntime({
        viewer: { activeImageSourcePath: "", currentPageIndex: 1, pageOrder: [0, 2, 1], rotation: 0, flipH: false, flipV: false, ...viewer },
        documentRuntime: { isPdf: true, isLoadedPdfDocument: true, activeDisplayPath: "/test.pdf", fileName: "document.pdf", openFile: vi.fn(), applyMutationSnapshot, ...documentRuntime },
        blankPageActions,
        onToast,
        onError,
      });
      return { runtime, blankPageActions, applyMutationSnapshot, onToast, onError };
    }

    it("inserts after the current page's physical index with its size and maps later pages", async () => {
      const { runtime, blankPageActions, applyMutationSnapshot, onToast } = setupBlankPageRuntime();

      await expect(runtime.commandRouter.dispatch("insert-blank-page-after-current")).resolves.toEqual({ status: "handled" });

      // Display position 1 is physical page 2 in pageOrder [0, 2, 1].
      expect(blankPageActions.resolveSize).toHaveBeenCalledWith("session-1", 1, 2);
      expect(blankPageActions.insert).toHaveBeenCalledWith("session-1", 1, 3, 792, 612);
      const [snapshot, { mapPageIndex }] = applyMutationSnapshot.mock.calls[0];
      expect(snapshot).toEqual({ id: "session-1", contentGeneration: 2 });
      expect([0, 1, 2, 3].map(mapPageIndex)).toEqual([0, 1, 2, 4]);
      expect(onToast).toHaveBeenCalledWith("Sayfa 2 sonrasına boş sayfa eklendi.");
    });

    it("stays silent when the signature notice is declined and reports other failures", async () => {
      const insert = vi.fn()
        .mockRejectedValueOnce(new SignatureLossDeclinedError())
        .mockRejectedValueOnce(new Error("worker gone"));
      const { runtime, applyMutationSnapshot, onError } = setupBlankPageRuntime({ insert });

      await runtime.commandRouter.dispatch("insert-blank-page-after-current");
      expect(onError).not.toHaveBeenCalled();

      await runtime.commandRouter.dispatch("insert-blank-page-after-current");
      expect(onError).toHaveBeenCalledWith("Boş sayfa eklenemedi: worker gone");
      expect(applyMutationSnapshot).not.toHaveBeenCalled();
    });

    it("does nothing without an open PDF page", async () => {
      const { runtime, blankPageActions, onToast } = setupBlankPageRuntime({ viewer: { pageOrder: [] } });

      await runtime.commandRouter.dispatch("insert-blank-page-after-current");
      expect(blankPageActions.insert).not.toHaveBeenCalled();
      expect(onToast).toHaveBeenCalledWith("Boş sayfa eklemek için açık bir PDF sayfası gerekir.");
    });
  });

  it("starts search, sensitive scan, and secure redaction controllers", () => {
    const { runtime, searchControllerMock, sensitiveScanControllerMock, secureRedactionControllerMock } = setupTestRuntime();

    expect(searchControllerMock.start).not.toHaveBeenCalled();
    expect(sensitiveScanControllerMock.start).not.toHaveBeenCalled();

    runtime.start();

    expect(searchControllerMock.start).toHaveBeenCalledTimes(1);
    expect(sensitiveScanControllerMock.start).toHaveBeenCalledTimes(1);
    expect(secureRedactionControllerMock.start).toHaveBeenCalledTimes(1);
  });

  it("destroys search, sensitive scan, and secure redaction controllers", () => {
    const { runtime, searchControllerMock, sensitiveScanControllerMock, secureRedactionControllerMock } = setupTestRuntime();

    runtime.destroy();

    expect(searchControllerMock.destroy).toHaveBeenCalledTimes(1);
    expect(sensitiveScanControllerMock.destroy).toHaveBeenCalledTimes(1);
    expect(secureRedactionControllerMock.destroy).toHaveBeenCalledTimes(1);
  });

  it("subscribes to TTS finished events on start and unsubscribes on destroy", async () => {
    const { runtime, listenToEvent, unlistenTts } = setupTestRuntime();

    runtime.start();
    runtime.start();
    await vi.waitFor(() => expect(listenToEvent).toHaveBeenCalledOnce());
    expect(listenToEvent).toHaveBeenCalledWith("tts://finished", expect.any(Function));

    runtime.destroy();
    await vi.waitFor(() => expect(unlistenTts).toHaveBeenCalledOnce());
  });

  it("delegates scanSensitiveData to sensitiveScanController.scan with exact pattern arguments", () => {
    const { runtime, sensitiveScanControllerMock } = setupTestRuntime();
    const patterns = [{ label: "TC", regex: "\\d{11}", active: true }];

    runtime.scanSensitiveData(patterns);

    expect(sensitiveScanControllerMock.scan).toHaveBeenCalledTimes(1);
    expect(sensitiveScanControllerMock.scan).toHaveBeenCalledWith(patterns);
  });

  it("delegates reconcileSensitiveDataContext to sensitiveScanController.reconcileContext", () => {
    const { runtime, sensitiveScanControllerMock } = setupTestRuntime();

    runtime.reconcileSensitiveDataContext();

    expect(sensitiveScanControllerMock.reconcileContext).toHaveBeenCalledTimes(1);
  });

  it("exposes a semantic secure-redaction façade and context reconciliation", () => {
    const { runtime, secureRedactionControllerMock } = setupTestRuntime();
    expect(runtime.secureRedaction).toBeDefined();
    runtime.secureRedaction.reconcileContext();
    expect(secureRedactionControllerMock.reconcileContext).toHaveBeenCalledTimes(1);
    expect(runtime.secureRedactionController).toBeUndefined();
  });

  it("exposes the canonical sanitization façade without a legacy transform action", () => {
    const { runtime, sanitizationControllerMock } = setupTestRuntime();
    expect(runtime.sanitization).toBeDefined();
    runtime.sanitization.reconcileContext();
    runtime.sanitization.cancelExecution();
    expect(sanitizationControllerMock.reconcileContext).toHaveBeenCalledTimes(1);
    expect(sanitizationControllerMock.cancelExecution).toHaveBeenCalledTimes(1);
    expect(runtime.sanitize).toBeUndefined();
    expect(runtime.sanitizationController).toBeUndefined();
  });

  it("passes pageIndex and viewerRotation to highlight façade selector and returns logical highlights", () => {
    const { runtime } = setupTestRuntime();

    const highlightsPage0 = runtime.getSensitiveDataHighlightsForPage(0, 90);
    expect(highlightsPage0).toBeDefined();
    expect(Array.isArray(highlightsPage0)).toBe(true);

    const highlightsPage1 = runtime.getSensitiveDataHighlightsForPage(1, 0);
    expect(highlightsPage1).toEqual([]);
  });

  it("does NOT expose raw sensitiveScanController on the runtime object", () => {
    const { runtime } = setupTestRuntime();

    expect(runtime.sensitiveScanController).toBeUndefined();
    expect(runtime.sensitiveController).toBeUndefined();
    expect(runtime.rawSensitiveScanController).toBeUndefined();

    // Verify allowed façade methods exist
    expect(typeof runtime.scanSensitiveData).toBe("function");
    expect(typeof runtime.reconcileSensitiveDataContext).toBe("function");
    expect(typeof runtime.getSensitiveDataHighlightsForPage).toBe("function");
  });

  it("exports notes for the active PDF session from the backend, never from the drawing layer", async () => {
    const annotation = createAnnotationState();
    const viewer = { activeImageSourcePath: "", currentPageIndex: 0, pageOrder: [0], rotation: 0, flipH: false, flipV: false, documentTextContext: "", bionicText: "" };
    const documentSession = { activeSessionId: null, contentGeneration: 0 };
    const exportNotes = vi.fn(() => ({ jobId: "job-1", promise: Promise.resolve(null), cancel: vi.fn() }));
    dialogMocks.save.mockResolvedValue("/out/b_Notlar.md");
    const onToast = vi.fn();
    const { runtime } = setupTestRuntime({
      annotation, viewer, documentSession, exportNotes, onToast,
      documentRuntime: { isPdf: true, isLoadedPdfDocument: true, activeDisplayPath: "/b.pdf", fileName: "b.pdf", openFile: vi.fn() },
    });
    const reconciler = createDocumentScopedStateReconciler({ viewer, annotation });

    // A drawing made on an image document stays out of the next PDF's notes.
    viewer.activeImageSourcePath = "/scan.png";
    reconciler.reconcile({ sessionId: null, contentGeneration: 0, imagePath: "/scan.png" });
    annotation.annotationsMap = { 0: [{ page_index: 0, tool_type: "text", text: "görsel notu", color: "#fff" }] };
    viewer.activeImageSourcePath = "";
    documentSession.activeSessionId = "pdf-b";
    documentSession.contentGeneration = 3;
    reconciler.reconcile({ sessionId: "pdf-b", contentGeneration: 3, imagePath: "" });
    expect(annotation.annotationsMap).toEqual({});

    await runtime.commandRouter.dispatch("export-notes-md");
    await vi.waitFor(() => expect(exportNotes).toHaveBeenCalled());
    const [sessionId, contentGeneration, , options] = exportNotes.mock.calls[0];
    expect([sessionId, contentGeneration]).toEqual(["pdf-b", 3]);
    expect(Object.keys(options)).toEqual(["utcOffsetMinutes"]);
    expect(JSON.stringify(exportNotes.mock.calls[0])).not.toContain("görsel notu");
    await vi.waitFor(() => expect(onToast).toHaveBeenCalledWith("Notlar Markdown olarak dışa aktarıldı."));
  });

  it("passes the physical page to page-level backend exports while keeping the displayed number", () => {
    let exportContext;
    setupTestRuntime({
      viewer: { activeImageSourcePath: "", currentPageIndex: 0, pageOrder: [2, 0, 1], rotation: 0, flipH: false, flipV: false },
      createExportController: vi.fn(({ getContext }) => { exportContext = getContext; return { exportCurrentPageImage: vi.fn() }; }),
    });
    expect(exportContext()).toMatchObject({ pageIndex: 2, displayPageIndex: 0 });
  });

  it("M18: auto-opens the secureRedaction panel before promoting a sensitive scan item and catches errors cleanly", async () => {
    const ui = { openModal: vi.fn(), closeModal: vi.fn(), togglePanel: vi.fn(), setPanel: vi.fn(), isModalOpen: vi.fn(() => false), panels: { sensitiveDataScan: true, secureRedaction: false } };
    const onToast = vi.fn();
    const { runtime, secureRedactionControllerMock } = setupTestRuntime({ ui, onToast });
    const item = { pageIndex: 0, geometryStatus: "resolved" };

    await runtime.secureRedaction.promoteSensitiveScanItem(item);
    expect(ui.setPanel).toHaveBeenCalledWith("secureRedaction", true);
    expect(secureRedactionControllerMock.promoteSensitiveScanItem).toHaveBeenCalledWith(item);

    secureRedactionControllerMock.promoteSensitiveScanItem.mockImplementationOnce(() => {
      throw new Error("Redaksiyon adayı eklenemedi");
    });
    await expect(runtime.secureRedaction.promoteSensitiveScanItem(item)).resolves.toEqual([]);
    expect(onToast).toHaveBeenCalledWith("Redaksiyon adayı eklenemedi");
  });

  it("M24: keeps 1:1 command parity with COMMANDS, removes toggle-split-view, and blocks PDF-only commands without a PDF session", async () => {
    const { COMMANDS } = await import("../../commandRegistry.js");
    const ui = { openModal: vi.fn(), closeModal: vi.fn(), togglePanel: vi.fn(), setPanel: vi.fn(), isModalOpen: vi.fn(() => false), panels: {} };
    const onToast = vi.fn();
    const { runtime } = setupTestRuntime({
      ui,
      onToast,
      documentSession: { activeSessionId: null, contentGeneration: 0 },
      documentRuntime: { isPdf: false, isLoadedPdfDocument: false, activeDisplayPath: "", fileName: "photo.png", openFile: vi.fn() },
    });

    expect(runtime.commandRouter.commandIds).not.toContain("toggle-split-view");
    expect([...runtime.commandRouter.commandIds].sort()).toEqual(COMMANDS.map((c) => c.id).sort());

    await expect(runtime.commandRouter.dispatch("open-metadata")).resolves.toEqual({ status: "unavailable" });
    expect(ui.openModal).not.toHaveBeenCalled();
    expect(onToast).toHaveBeenCalledWith("Bu işlem için açık bir PDF belgesi gerekir.");

    await expect(runtime.commandRouter.dispatch("open-ai-assistant")).resolves.toEqual({ status: "handled" });
    expect(ui.setPanel).toHaveBeenCalledWith("aiAssistant", true);
  });

  it("dispatches reset-form-fields and flatten-form-fields through formActionsController", async () => {
    const onToast = vi.fn();
    const applyMutationSnapshot = vi.fn(async () => {});
    const resetForm = vi.fn(async () => ({
      snapshot: { id: "session-1", contentGeneration: 2 },
      resetCount: 2,
      skippedReadOnlyCount: 0,
      skippedSignatureCount: 0,
    }));
    const flattenForm = vi.fn(async () => ({
      snapshot: { id: "session-1", contentGeneration: 3 },
      flattenedWidgetCount: 3,
      preservedAnnotationCount: 1,
      signaturesInvalidated: false,
    }));
    const { runtime } = setupTestRuntime({
      onToast,
      documentRuntime: { isPdf: true, isLoadedPdfDocument: true, activeDisplayPath: "/test.pdf", fileName: "document.pdf", openFile: vi.fn(), applyMutationSnapshot },
      formActions: {
        getFormInfo: vi.fn(async () => ({ form_type: "AcroForm", signature_count: 0, signatures_forbid_changes: false })),
        confirmDialog: vi.fn(async () => true),
        resetForm,
        flattenForm,
      },
    });

    await expect(runtime.commandRouter.dispatch("reset-form-fields")).resolves.toEqual({ status: "handled" });
    expect(resetForm).toHaveBeenCalledWith("session-1", 1, []);
    expect(applyMutationSnapshot).toHaveBeenCalledWith({ id: "session-1", contentGeneration: 2 }, undefined);

    await expect(runtime.commandRouter.dispatch("flatten-form-fields")).resolves.toEqual({ status: "handled" });
    expect(flattenForm).toHaveBeenCalledWith("session-1", 1, []);
    expect(applyMutationSnapshot).toHaveBeenCalledWith({ id: "session-1", contentGeneration: 3 }, undefined);
  });

  it("does not invoke blocking globalThis.alert anywhere in featureRuntime", async () => {
    const { readFileSync } = await import("node:fs");
    const { resolve } = await import("node:path");
    const source = readFileSync(resolve(process.cwd(), "src/services/app/featureRuntime.js"), "utf8");
    expect(source).not.toMatch(/\balert\s*\(|\balert\?\.\(/);
  });
});
