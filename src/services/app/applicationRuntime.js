import { getCurrentWindow } from "../platform/window.js";
import { aiController } from "./aiController.js";
import { createApplicationLifecycleController } from "./applicationLifecycleController.js";
import { createKeyboardController } from "./keyboardController.js";
import { createReadingAnalyticsController } from "./readingAnalyticsController.js";
import { parsePageInput } from "./viewerNavigationModel.js";
import { configurePluginHookDispatcher, primePluginCommands } from "./pluginHookDispatcher.js";
import { createWindowLifecycleController } from "./windowLifecycleController.js";
import { confirmRunningBatchStop } from "./batchController.js";

const INTERACTIVE_KEYBOARD_ROLES = new Set([
  "slider",
  "menuitem",
  "listbox",
  "option",
  "combobox",
]);

const INTERACTIVE_KEYBOARD_SELECTOR =
  'select, [role="slider"], [role="menuitem"], [role="listbox"], [role="option"], [role="combobox"]';

export function isInteractiveKeyboardTarget(target = globalThis.document?.activeElement) {
  if (!target) return false;
  const tag = target.tagName?.toLowerCase();
  if (tag === "input" || tag === "textarea" || tag === "select" || target.isContentEditable) {
    return true;
  }
  const role = target.getAttribute?.("role")?.toLowerCase();
  if (role && INTERACTIVE_KEYBOARD_ROLES.has(role)) return true;
  if (typeof target.closest === "function") {
    return Boolean(target.closest(INTERACTIVE_KEYBOARD_SELECTOR));
  }
  return false;
}

/** Owns global startup, input routing and deterministic mount/unmount ordering. */
export function createApplicationRuntime({
  viewer,
  ui,
  documentSession,
  recentFilesState = null,
  asyncPrompt,
  presentationController,
  documentRuntime,
  viewerRuntime,
  featureRuntime,
  callbacks,
  getViewerArea,
  setMounted,
  windowApi = getCurrentWindow(),
  createLifecycleController = createApplicationLifecycleController,
  createAnalyticsController = createReadingAnalyticsController,
  createWindowController = createWindowLifecycleController,
  confirmBatchStop = confirmRunningBatchStop,
  createKeyboard = createKeyboardController,
  pluginHookBindings = Object.freeze({ configure: configurePluginHookDispatcher, prime: primePluginCommands }),
}) {
  // Plugin hooks: on_document_open results are kept only while this document identity is
  // current; plugin notifications go through the dispatcher's toast limiter.
  pluginHookBindings.configure({
    getDocumentContext: () => ({
      sessionId: documentSession.activeSessionId,
      contentGeneration: documentSession.contentGeneration,
    }),
    showToast: presentationController.showToast,
  });
  aiController.init({
    getGuard: ({ targetSessionId } = {}) => {
      return {
        sessionId: targetSessionId || documentSession.activeSessionId,
        contentGeneration: documentSession.contentGeneration,
      };
    },
    isGuardCurrent: (guard) => {
      if (!guard) return false;
      return (
        documentSession.activeSessionId === guard.sessionId &&
        documentSession.contentGeneration === guard.contentGeneration
      );
    },
  });

  const readingAnalytics = createAnalyticsController({
    viewer,
    onError: (message, error) => console.warn(message, error),
  });

  const lifecycleController = createLifecycleController({
    viewer,
    ui,
    onOpenFile: documentRuntime.openFile,
    onToast: presentationController.showToast,
    onError: (message, error) => console.warn(message, error),
    readingAnalytics,
    recentFilesState,
  });
  callbacks.saveSettings = lifecycleController.saveViewerSettings;

  const transitions = documentRuntime.transitionApi;
  const windowLifecycleController = createWindowController({
    windowApi,
    documentOpenCoordinator: documentRuntime.coordinator,
    getActiveSessionId: () => documentSession.activeSessionId,
    beginSessionTransition: transitions.beginSessionTransition,
    chooseTransition: documentRuntime.chooseDocumentTransition,
    saveTransition: transitions.saveTransition,
    discardTransition: transitions.discardTransition,
    cancelTransition: transitions.cancelTransition,
    closeSession: (sessionId) => documentSession.closeSession(sessionId),
    closeAllDocumentSessions: async () => {
      await Promise.resolve(readingAnalytics.flush?.()).catch(() => {});
      return transitions.closeAllDocumentSessions();
    },
    confirmBatchStop: () => confirmBatchStop(),
    onError: (error) => presentationController.setError("Pencere kapatılamadı: " + error.toString()),
  });

  const keyboardController = createKeyboard({
    hasDocument: () => Boolean(documentRuntime.activeDisplayPath || viewer.activeImageSourcePath),
    isModalOpen: () => Boolean(ui.activeModal || asyncPrompt?.active),
    isEditableTarget: (event) =>
      isInteractiveKeyboardTarget(globalThis.document?.activeElement) ||
      isInteractiveKeyboardTarget(event?.target),
    save: documentRuntime.save,
    saveAs: documentRuntime.saveAs,
    undo: documentRuntime.undo,
    redo: documentRuntime.redo,
    toggleSidebar: () => ui.togglePanel("sidebar"),
    openFile: documentRuntime.selectFile,
    toggleCommandPalette: () => featureRuntime.runUiAction("command_palette", () => {
      if (ui.isModalOpen("command_palette")) ui.closeModal("command_palette");
      else ui.openModal("command_palette");
    }),
    openSearch: () => featureRuntime.runUiAction("search", () => ui.setPanel("search", true)),
    openExport: () => {
      if (documentRuntime.isPdf) ui.openModal("export");
    },
    requestPage: async () => {
      const page = await asyncPrompt.request({
        title: "Sayfaya Git",
        label: "Gitmek istediğiniz sayfa numarası",
        placeholder: `1-${viewer.pageOrder.length}`,
      });
      const index = parsePageInput(page, viewer.pageOrder.length);
      if (index >= 0) await viewerRuntime.navigation.jumpToPage(index);
    },
    goToPage: viewerRuntime.navigation.jumpToPage,
    adjustZoom: viewerRuntime.navigation.adjustZoom,
    toggleShortcuts: () => {
      if (ui.isModalOpen("shortcuts")) ui.closeModal("shortcuts");
      else ui.openModal("shortcuts");
    },
    nextPage: viewerRuntime.navigation.goToNextPage,
    previousPage: viewerRuntime.navigation.goToPrevPage,
  });

  function mount() {
    setMounted(true);
    featureRuntime.start();
    void pluginHookBindings.prime();
    void aiController.fetchEndpointStatus().catch(() => {});
    void lifecycleController.start()
      .catch((error) => console.error("Uygulama yaşam döngüsü başlatılamadı:", error));
    void windowLifecycleController.start()
      .catch((error) => console.error("Close listener kurulamadı:", error));
    viewerRuntime.start(getViewerArea());

    return () => {
      setMounted(false);
      const closedGeneration = documentSession.contentGeneration;
      const coordinatorStop = documentRuntime.coordinator.stop();
      aiController.dispose();
      featureRuntime.destroy();
      documentRuntime.lifecycleController.destroy();
      lifecycleController.stop();
      recentFilesState?.destroy?.();
      windowLifecycleController.destroy();
      asyncPrompt.cancel();
      presentationController.destroy();
      viewerRuntime.stop();
      void coordinatorStop.then((result) => {
        if (result.status !== "stopped") return;
        void viewerRuntime.deactivatePdf(closedGeneration).catch(() => {
          console.warn("Render document deactivation failed.");
        });
      });
    };
  }

  return Object.freeze({
    mount,
    handleKeyDown: keyboardController.handleKeyDown,
    saveViewerSettings: lifecycleController.saveViewerSettings,
    readingAnalytics,
    windowLifecycleController,
  });
}
