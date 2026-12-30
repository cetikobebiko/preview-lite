import { getCommandById } from "../../commandRegistry.js";
import {
  FeatureUnavailableError,
  guardFeatureAction,
} from "../../featureActionGuard.js";
import {
  getFeaturePresentation,
  getRuntimeFeatureContext,
} from "../../featureRegistry.js";
import { stopSpeaking } from "../../ttsActions.js";
import { insertBlankPage, mergeSessionPdfs } from "../../pdfState.js";
import { ensureSignedIncrementalEditAccepted, isSignatureLossDeclined } from "../signatureLossGuard.js";
import {
  performOcrOnImageAction,
  performOcrOnPageAction,
  shareExternalFileMacosAction,
  shareFileMacosAction,
  speakTextAction,
  startContinuityCameraScanAction,
  startSensitiveDataScanAction,
} from "../actions.js";
import {
  exportSessionNotesMarkdown,
  exportSessionPageToImage,
  exportSessionTextContent,
  extractSessionPages,
  extractSessionPagesText,
  getSessionPageCount,
  searchSessionPdfText,
} from "../backend/session.js";
import { convertAndSaveImage } from "../backend/document.js";
import { selectViewportHighlights } from "../../utils/pdfGeometry.js";
import { open, save } from "../platform/dialogs.js";
import { listen } from "../platform/events.js";
import { resolveBlankPageSize } from "./blankPageSize.js";
import { pageMappingAfterImport } from "./pageIndexMapping.js";
import { toPhysicalPageIndex } from "./viewerNavigationModel.js";
import { createCommandActionRouter } from "./commandActionRouter.js";
import { pluginIdFromCommandId } from "./pluginCommands.svelte.js";
import { notifyPluginExportCompleted, runPluginCustomCommand } from "./pluginHookDispatcher.js";
import { describePluginError } from "../../pluginErrors.js";
import { createDocumentExportController } from "./documentExportController.js";
import { createNotesExportController } from "./notesExportController.js";
import { createDocumentTransformController } from "./documentTransformController.js";
import { createOcrActionController } from "./ocrActionController.js";
import { createReadingPresentationController } from "./readingPresentationController.js";
import { createSearchController } from "./searchController.js";
import { aiController } from "./aiController.js";
import { createSensitiveDataScanController } from "./sensitiveDataScanController.js";
import { createSecureRedactionController } from "./secureRedactionController.js";
import { createSanitizationController } from "./sanitizationController.js";
import { createShareActionController } from "./shareActionController.js";
import { createContinuityScanController } from "./continuityScanController.js";
import { createFormActionsController } from "./formActionsController.js";
import { createTtsActionController } from "./ttsActionController.js";

const defaultExportActions = Object.freeze({
  exportPage: exportSessionPageToImage,
  extractPages: extractSessionPages,
  convertImage: convertAndSaveImage,
});

const defaultBlankPageActions = Object.freeze({
  resolveSize: resolveBlankPageSize,
  insert: insertBlankPage,
});

const defaultContinuityScanActions = Object.freeze({
  confirmSignedEdit: ensureSignedIncrementalEditAccepted,
  // Görsel taramalar, eklendikleri yerin komşu sayfası boyutundaki kâğıda sığdırılır.
  resolvePageFit: resolveBlankPageSize,
  start: startContinuityCameraScanAction,
  getPageCount: getSessionPageCount,
});

/** Composes feature workflows and search without owning document lifecycle state. */
export function createFeatureRuntime({
  viewer,
  annotation,
  documentSession,
  formDrafts = null,
  formCommits = null,
  searchState,
  sensitiveScanState,
  secureRedactionState,
  sanitizationState,
  ui,
  asyncPrompt,
  viewerRuntime,
  documentRuntime,
  callbacks,
  tick,
  onToast,
  onError,
  exportActions = defaultExportActions,
  blankPageActions = defaultBlankPageActions,
  continuityScanActions = defaultContinuityScanActions,
  formActions = {},
  exportNotes = exportSessionNotesMarkdown,
  createExportController = createDocumentExportController,
  createSearchController: createSearch = createSearchController,
  createSensitiveDataScanController: createSensitiveScan = createSensitiveDataScanController,
  createSecureRedactionController: createSecureRedaction = createSecureRedactionController,
  createSanitizationController: createSanitization = createSanitizationController,
  listenToEvent = listen,
  pluginHooks = Object.freeze({ runCustomCommand: runPluginCustomCommand, exportCompleted: notifyPluginExportCompleted }),
}) {
  const featureContext = getRuntimeFeatureContext();
  const featureUi = (featureId) => getFeaturePresentation(featureId, featureContext);
  function reportUnavailable(error) {
    if (!(error instanceof FeatureUnavailableError)) return false;
    onToast(error.presentation?.warning || error.presentation?.reason || error.message);
    return true;
  }

  function runUiAction(featureId, callback) {
    void guardFeatureAction(featureId, featureContext, callback)
      .catch((error) => { if (!reportUnavailable(error)) throw error; });
  }

  const searchController = createSearch({
    state: searchState,
    search: searchSessionPdfText,
    semanticSearch: (sessionId, contentGeneration, query) =>
      aiController.semanticSearch(sessionId, contentGeneration, query),
    getContext: () => ({
      mounted: callbacks.isMounted(),
      isPdf: documentRuntime.isPdf,
      sessionId: documentSession.activeSessionId,
      contentGeneration: documentSession.contentGeneration,
    }),
    getPageOrder: () => viewer.pageOrder,
    setPageIndex: (index) => { viewer.currentPageIndex = index; },
    tick,
    scrollToPage: (pageIndex) => {
      viewerRuntime.navigation.scrollToPhysicalPage(pageIndex, { block: "center" });
    },
    onDroppedMatches: (count) => console.warn(`${count} PDF arama eşleşmesi geçerli kutusu olmadığı için gösterilmedi.`),
    onError: (error) => console.error("Arama hatası:", error),
  });

  const sensitiveScanController = createSensitiveScan({
    state: sensitiveScanState,
    startScan: (sessionId, contentGeneration, patterns) =>
      startSensitiveDataScanAction(
        sessionId,
        contentGeneration,
        patterns,
        featureContext,
      ),
    getContext: () => ({
      panelOpen: !!ui.panels.sensitiveDataScan,
      isPdf: documentRuntime.isPdf,
      sessionId: documentSession.activeSessionId,
      contentGeneration: documentSession.contentGeneration,
    }),
  });

  const secureRedactionController = secureRedactionState
    ? createSecureRedaction({
        state: secureRedactionState,
        getContext: () => ({
          panelOpen: !!ui.panels.secureRedaction,
          isPdf: documentRuntime.isPdf,
          sessionId: documentSession.activeSessionId,
          contentGeneration: documentSession.contentGeneration,
          displayPath: documentRuntime.activeDisplayPath,
          fileName: documentRuntime.fileName,
        }),
      })
    : Object.freeze({
        start() {}, destroy() {}, plan() {}, execute() {}, cancelPlanning() {}, cancelExecution() {},
        reconcileContext() {}, addManualRegion() {}, promoteSensitiveScanItem() {}, removeRegion() {},
        clearRegions() {}, updatePolicy() {}, setAcknowledgement() {}, setSelectionMode() {}, newRedaction() {},
      });

  const sanitizationController = sanitizationState
    ? createSanitization({
        state: sanitizationState,
        getContext: () => ({
          panelOpen: !!ui.isModalOpen?.("sanitization"),
          isPdf: documentRuntime.isPdf,
          sessionId: documentSession.activeSessionId,
          contentGeneration: documentSession.contentGeneration,
          fileName: documentRuntime.fileName,
        }),
      })
    : Object.freeze({
        start() {}, destroy() {}, inspect() {}, updatePolicy() {}, setAcknowledgement() {}, execute() {},
        cancel() {}, cancelInspection() {}, cancelExecution() {}, reconcileContext() {}, reset() {},
      });

  function start() {
    searchController.start();
    sensitiveScanController.start();
    secureRedactionController.start();
    sanitizationController.start();
    tts.start();
  }

  function destroy() {
    searchController.destroy();
    sensitiveScanController.destroy();
    secureRedactionController.destroy();
    sanitizationController.destroy();
    tts.destroy();
    reading.destroy();
    notesExport.destroy();
    continuityScan.cancel();
  }

  const featureRequestContext = () => ({
    isPdf: documentRuntime.isPdf,
    sessionId: documentSession.activeSessionId,
    contentGeneration: documentSession.contentGeneration,
    // Backend commands take physical page indices; labels use the display position.
    pageIndex: toPhysicalPageIndex(viewer.pageOrder, viewer.currentPageIndex),
    displayPageIndex: viewer.currentPageIndex,
    pageOrder: viewer.pageOrder,
    pageLabels: viewer.pageLabels,
    imagePath: viewer.activeImageSourcePath,
    rotation: viewer.rotation,
    flipH: viewer.flipH,
    flipV: viewer.flipV,
    fileName: documentRuntime.fileName,
    viewer,
    ui,
  });

  const ocr = createOcrActionController({
    getContext: featureRequestContext,
    runOcr: performOcrOnPageAction,
    runImageOcr: performOcrOnImageAction,
    guard: guardFeatureAction,
    featureContext,
    reportUnavailable,
    onToast,
    present: (displayPageIndex, text, target = null) => {
      const normalized = typeof text === "string" ? text.replace(/\s+/g, " ").trim() : "";
      const label = target?.isPdf === false || displayPageIndex === null
        ? "Görsel"
        : `Sayfa ${displayPageIndex + 1}`;
      const message = normalized
        ? `${label} OCR sonucu: ${normalized.length > 140 ? `${normalized.slice(0, 140)}…` : normalized}`
        : `${label} OCR tamamlandı: metin bulunamadı.`;
      if (typeof onToast === "function") onToast(message);
      else ui?.showToast?.(message);
    },
  });
  const share = createShareActionController({
    getContext: featureRequestContext,
    shareSession: shareFileMacosAction,
    sharePath: shareExternalFileMacosAction,
    guard: guardFeatureAction,
    featureContext,
    reportUnavailable,
    onToast,
  });
  const continuityScan = createContinuityScanController({
    getContext: () => ({
      ...featureRequestContext(),
      pageCount: viewer.pageOrder?.length ?? 0,
    }),
    guard: guardFeatureAction,
    featureContext,
    reportUnavailable,
    confirmSignedEdit: continuityScanActions.confirmSignedEdit,
    resolvePageFit: continuityScanActions.resolvePageFit,
    startScan: continuityScanActions.start,
    getPageCount: continuityScanActions.getPageCount,
    applyMutationSnapshot: (snapshot, options) => documentRuntime.applyMutationSnapshot(snapshot, options),
    ui,
    onToast,
    onError,
  });
  const tts = createTtsActionController({
    getContext: featureRequestContext,
    extractText: exportSessionTextContent,
    performOcr: performOcrOnPageAction,
    performImageOcr: performOcrOnImageAction,
    speak: speakTextAction,
    stop: stopSpeaking,
    guard: guardFeatureAction,
    featureContext,
    reportUnavailable,
    onToast,
    listenToEvent,
  });
  const reading = createReadingPresentationController({
    getContext: featureRequestContext,
    extractPagesText: extractSessionPagesText,
    extractText: exportSessionTextContent,
    performOcr: performOcrOnPageAction,
    performImageOcr: performOcrOnImageAction,
    featureContext,
    isOcrAvailable: () => featureUi("macos_vision_ocr").runnable,
    reportUnavailable,
    onJumpToPage: (displayPageIndex) => {
      const physicalIndex = toPhysicalPageIndex(viewer.pageOrder, displayPageIndex);
      if (physicalIndex < 0) return;
      viewer.currentPageIndex = displayPageIndex;
      viewerRuntime.navigation.scrollToPhysicalPage?.(physicalIndex, { block: "start" });
    },
    onToast,
  });
  const transform = createDocumentTransformController({
    getContext: () => ({
      sessionId: documentSession.activeSessionId,
      contentGeneration: documentSession.contentGeneration,
      pageCount: viewer.pageOrder.length,
    }),
    // Only used to refuse the open document's own file as the merge target.
    getDocumentPath: () => documentRuntime.activeDisplayPath,
    openFile: open,
    saveFile: save,
    merge: mergeSessionPdfs,
    openDocument: documentRuntime.openFile,
    guard: guardFeatureAction,
    featureContext,
    reportUnavailable,
    onToast,
    onError,
    onExportComplete: pluginHooks.exportCompleted,
  });
  const documentExportController = createExportController({
    getContext: () => ({
      isPdf: documentRuntime.isPdf,
      sessionId: documentSession.activeSessionId,
      contentGeneration: documentSession.contentGeneration,
      imagePath: viewer.activeImageSourcePath,
      pageIndex: toPhysicalPageIndex(viewer.pageOrder, viewer.currentPageIndex),
      displayPageIndex: viewer.currentPageIndex,
      pageOrder: viewer.pageOrder,
      fileName: documentRuntime.fileName,
      rotation: viewer.rotation,
      flipH: viewer.flipH,
      flipV: viewer.flipV,
    }),
    saveFile: save,
    requestInput: (options) => asyncPrompt.request(options),
    onToast,
    onError,
    onExportComplete: pluginHooks.exportCompleted,
    ...exportActions,
  });

  const formController = createFormActionsController({
    getContext: () => ({
      isPdf: documentRuntime.isPdf,
      sessionId: documentSession.activeSessionId,
      contentGeneration: documentSession.contentGeneration,
    }),
    formDrafts,
    formCommits,
    applyMutationSnapshot: (snapshot, options) => documentRuntime.applyMutationSnapshot(snapshot, options),
    guard: guardFeatureAction,
    featureContext,
    isFormEditingRunnable: () => featureUi("form_editing").runnable,
    reportUnavailable,
    onToast,
    onError,
    tick,
    ...formActions,
  });

  // Notes come from the document's PDF annotations (Rust job worker, session snapshot). The
  // canvas drawing layer (annotation.annotationsMap) is only drawn on image documents, so it is
  // never part of a PDF's notes.
  const notesExport = createNotesExportController({
    getContext: () => ({
      isPdf: documentRuntime.isPdf,
      sessionId: documentSession.activeSessionId,
      contentGeneration: documentSession.contentGeneration,
      fileName: documentRuntime.fileName,
      pageCount: viewer.pageOrder.length,
    }),
    saveFile: save,
    exportNotes,
    onToast,
    onError,
    onExportComplete: pluginHooks.exportCompleted,
  });

  // Inserts a blank page after the viewer's current page, sized like it (blankPageSize.js).
  async function insertBlankPageAfterCurrent() {
    const sessionId = documentSession.activeSessionId;
    const contentGeneration = documentSession.contentGeneration;
    // Backend commands take physical page indices; currentPageIndex is the display position.
    const displayPageIndex = viewer.currentPageIndex;
    const pageIndex = toPhysicalPageIndex(viewer.pageOrder, displayPageIndex);
    if (!documentRuntime.isPdf || !sessionId || pageIndex < 0) {
      onToast("Boş sayfa eklemek için açık bir PDF sayfası gerekir.");
      return;
    }
    const atIndex = pageIndex + 1;
    try {
      const { width, height } = await blankPageActions.resolveSize(sessionId, contentGeneration, pageIndex);
      const snapshot = await blankPageActions.insert(sessionId, contentGeneration, atIndex, width, height);
      await documentRuntime.applyMutationSnapshot(snapshot, { mapPageIndex: pageMappingAfterImport(atIndex, 1, 0) });
      onToast(`Sayfa ${displayPageIndex + 1} sonrasına boş sayfa eklendi.`);
    } catch (error) {
      if (isSignatureLossDeclined(error) || reportUnavailable(error)) return;
      onError("Boş sayfa eklenemedi: " + (error?.message ?? String(error)));
    }
  }

  function toggleDarkMode() {
    viewer.isSmartDarkMode = !viewer.isSmartDarkMode;
    onToast(viewer.isSmartDarkMode ? "Akıllı Gece Modu Açıldı" : "Normal Mod");
    callbacks.saveSettings();
  }

  async function exportNotesMarkdown() {
    try {
      return await guardFeatureAction("markdown_notes_export", featureContext, notesExport.exportNotesMarkdown);
    } catch (error) { if (!reportUnavailable(error)) throw error; }
  }

  const baseCommandRouter = createCommandActionRouter({
    getCommand: getCommandById,
    guard: guardFeatureAction,
    featureContext,
    reportUnavailable,
    onUnknown: () => onToast("Bilinmeyen komut çalıştırılmadı."),
    actions: {
      "open-metadata": () => ui.openModal("metadata"),
      "open-security": () => ui.openModal("security"),
      "open-optimize": () => ui.openModal("optimize"),
      "open-searchable-pdf": () => ui.openModal("searchable_pdf"),
      "open-xfdf": () => ui.openModal("xfdf"),
      "reset-form-fields": formController.resetForm,
      "flatten-form-fields": formController.flattenForm,
      "open-batch": () => ui.openModal("batch"),
      "open-sanitization": () => ui.openModal("sanitization"),
      "open-signature-settings": () => ui.openModal("signature_settings"),
      "open-page-labels": () => ui.openModal("page_labels"),
      "open-outline-editor": () => ui.openModal("outline_editor"),
      "open-page-marks": () => ui.openModal("page_marks"),
      "open-page-boxes": () => ui.openModal("page_boxes"),
      "export-page-image": documentExportController.exportCurrentPageImage,
      "open-bionic": reading.openBionicReading,
      "toggle-ruler": () => { ui.togglePanel("readingRuler"); onToast(ui.panels.readingRuler ? "Odak Cetveli (Line Focus) Açıldı" : "Odak Cetveli Kapatıldı"); },
      "open-analytics": () => ui.openModal("analytics"),
      "camera-scan": () => continuityScan.scan(),
      "speak-page": tts.speakCurrentPage,
      "stop-speak": tts.stopSpeaking,
      "share-macos": share.share,
      "open-ai-assistant": () => ui.setPanel("aiAssistant", true),
      "toggle-ocr-banner": () => ui.togglePanel("pageOcr"),
      "run-ocr-page": ocr.run,
      "toggle-dark-mode": toggleDarkMode,
      "toggle-book-mode": viewerRuntime.navigation.toggleBookMode,
      "toggle-sidebar": () => ui.togglePanel("sidebar"),
      "open-search": () => ui.setPanel("search", true),
      "export-notes-md": exportNotesMarkdown,
      "undo-mutation": documentRuntime.undo,
      "redo-mutation": documentRuntime.redo,
      "insert-blank-page-after-current": insertBlankPageAfterCurrent,
      "split-pdf": documentExportController.splitPdf,
      "merge-pdf": transform.mergePdf,
      "reset-zoom": viewerRuntime.navigation.resetZoom,
    },
  });

  // "Eklenti: <ad>" palette commands run the plugin's on_custom_command. User-started,
  // so a failure is shown as a toast (automatic hooks only log to the Plugin Manager).
  async function dispatchCommand(commandId) {
    const pluginId = pluginIdFromCommandId(commandId);
    if (!pluginId) {
      const command = getCommandById(commandId);
      if (command?.requiresPdf && (!documentRuntime.isPdf || !documentSession.activeSessionId)) {
        onToast("Bu işlem için açık bir PDF belgesi gerekir.");
        return { status: "unavailable" };
      }
      return await baseCommandRouter.dispatch(commandId);
    }
    try {
      await guardFeatureAction("plugin_system", featureContext, () => {
        pluginHooks.runCustomCommand(pluginId, {
          onError: (error) => onToast(`Eklenti komutu başarısız: ${describePluginError(error)}`),
        });
      });
      return { status: "handled" };
    } catch (error) {
      if (!reportUnavailable(error)) throw error;
      return { status: "unavailable" };
    }
  }

  const commandRouter = Object.freeze({
    dispatch: dispatchCommand,
    handleEvent: (event) => dispatchCommand(event?.detail),
    commandIds: baseCommandRouter.commandIds,
  });

  const secureRedaction = Object.freeze({
    plan: () => runUiAction("redaction", secureRedactionController.plan),
    execute: () => runUiAction("redaction", secureRedactionController.execute),
    cancelPlanning: secureRedactionController.cancelPlanning,
    cancelExecution: secureRedactionController.cancelExecution,
    addManualRegion: (detail) => runUiAction("redaction", () => secureRedactionController.addManualRegion(detail)),
    promoteSensitiveScanItem: (item) =>
      guardFeatureAction("redaction", featureContext, () => {
        ui.setPanel("secureRedaction", true);
        return secureRedactionController.promoteSensitiveScanItem(item);
      }).catch((error) => {
        if (reportUnavailable(error)) return [];
        onToast(error?.message || String(error));
        return [];
      }),
    removeRegion: (id) => runUiAction("redaction", () => secureRedactionController.removeRegion(id)),
    clearRegions: () => runUiAction("redaction", secureRedactionController.clearRegions),
    updatePolicy: (patch) => runUiAction("redaction", () => secureRedactionController.updatePolicy(patch)),
    setAcknowledgement: (name, value) => runUiAction("redaction", () => secureRedactionController.setAcknowledgement(name, value)),
    setSelectionMode: (value) => runUiAction("redaction", () => secureRedactionController.setSelectionMode(value)),
    newRedaction: () => runUiAction("redaction", secureRedactionController.newRedaction),
    reconcileContext: secureRedactionController.reconcileContext,
  });

  const sanitization = Object.freeze({
    inspect: () => runUiAction("sanitization", sanitizationController.inspect),
    updatePolicy: (patch) => runUiAction("sanitization", () => sanitizationController.updatePolicy(patch)),
    setAcknowledgement: (name, value) => runUiAction("sanitization", () => sanitizationController.setAcknowledgement(name, value)),
    execute: () => runUiAction("sanitization", sanitizationController.execute),
    cancel: sanitizationController.cancel,
    cancelInspection: sanitizationController.cancelInspection,
    cancelExecution: sanitizationController.cancelExecution,
    reconcileContext: sanitizationController.reconcileContext,
    reset: sanitizationController.reset,
  });

  return Object.freeze({
    featureUi,
    runUiAction,
    commandRouter,
    searchController,
    start,
    destroy,
    scanSensitiveData: (patterns) => sensitiveScanController.scan(patterns),
    reconcileSensitiveDataContext: () => sensitiveScanController.reconcileContext(),
    secureRedaction,
    sanitization,
    getSensitiveDataHighlightsForPage: (pageIndex, viewerRotation) =>
      selectViewportHighlights(
        sensitiveScanState?.logicalHighlightsByPage,
        pageIndex,
        viewerRotation,
      ),
    invalidateSearch: searchController.invalidate,
    handleSearchQuery: (event) => runUiAction("search", () => searchController.handleQueryEvent(event)),
    handleSemanticSearch: (event) => runUiAction("local_ai", () => searchController.runSemanticSearch(event)),
    handleSearchHighlight: (event) => searchController.handleHighlight(event?.detail || {}),
    searchNext: searchController.next,
    searchPrevious: searchController.previous,
    toggleDarkMode,
    openBionicReading: reading.openBionicReading,
    bionicReading: reading,
    runOcr: ocr.run,
    speak: tts.speakCurrentPage,
    stopSpeaking: tts.stopSpeaking,
    share: share.share,
    continuityScan,
    reconcileContinuityScanContext: () => continuityScan.reconcileContext(),
    mergePdf: transform.mergePdf,
    exportCurrentPageImage: documentExportController.exportCurrentPageImage,
    exportPdfStructure: documentExportController.exportPdfStructure,
    exportImage: documentExportController.exportImage,
    splitPdf: documentExportController.splitPdf,
    resetForm: formController.resetForm,
    flattenForm: formController.flattenForm,
    reconcileFormInfo: formController.reconcileFormInfo,
    handleAppearanceWarnings: formController.handleAppearanceWarnings,
  });
}
