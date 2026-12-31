import { ask, open, save } from "../platform/dialogs.js";
import { fileBaseName, OPENABLE_FILE_EXTENSIONS } from "./openableFiles.js";
import {
  addRecentFile as addConfigRecentFile,
  checkRecentFilesStatus,
  clearRecentFiles as clearConfigRecentFiles,
  getDocumentState,
  pruneMissingRecentFiles as pruneConfigMissingRecentFiles,
  relocateRecentFileEntry,
  removeRecentFile as removeConfigRecentFile,
  saveDocumentState,
} from "../../configManager.js";
import {
  authenticateDocumentSession,
  beginSessionTransition,
  cancelTransition,
  closeAllDocumentSessions,
  commitCandidateActivation,
  discardCandidateSession,
  discardTransition,
  getActiveDocumentSessionSnapshot,
  getDocumentSessionSnapshot,
  getSessionPageCount,
  getSessionPageLabels,
  getSessionPdfMetadata,
  getSessionPdfOutline,
  openDocumentSession,
  prepareCandidateActivation,
  probeCandidateRender,
  readImageFile,
  rollbackCandidateActivation,
  saveTransition,
} from "../backend/index.js";
import { createDocumentLifecycleController } from "./documentLifecycleController.js";
import { createDocumentOpenController } from "./documentOpenController.js";
import { notifyPluginDocumentOpened } from "./pluginHookDispatcher.js";
import { createDocumentPositionMemory } from "./documentPositionMemory.js";
import { createMutationHistoryController } from "./mutationHistoryController.js";
import { toPhysicalPageIndex } from "./viewerNavigationModel.js";
import { pageLabelsFor } from "../documentStructure.js";

const transitionApi = Object.freeze({
  beginSessionTransition,
  saveTransition,
  discardTransition,
  cancelTransition,
  closeAllDocumentSessions,
});

/** Owns document open/transition/save/recovery and post-mutation document refresh. */
export function createDocumentRuntime({
  documentSession,
  renderSession,
  viewer,
  annotation,
  viewerController,
  ui,
  recentFilesState = null,
  tick,
  getCanvas,
  getIsMounted,
  invalidateSearch,
  onToast,
  onError,
  passwordPresentation,
  applyPageScopedMutation = () => {},
  // Plugin on_document_open; fire-and-forget, never awaited by the open flow.
  onDocumentOpened = notifyPluginDocumentOpened,
  // viewerRuntime.navigation.scrollToPhysicalPage; also reaches pages that are not mounted.
  scrollToPhysicalPage = (physicalIndex, options) => {
    globalThis.document?.getElementById(`page-${physicalIndex}`)?.scrollIntoView(options);
  },
}) {
  async function recordRecentFile(filePath) {
    await addConfigRecentFile(filePath);
    recentFilesState?.markStatus?.(filePath, "exists");
  }
  const isPdf = () => Boolean(documentSession.active);
  const activeDisplayPath = () => documentSession.active?.displayPath ?? "";
  const fileName = () => isPdf()
    ? (documentSession.active?.fileName ?? "")
    : (viewer.activeImageSourcePath.split("/").pop() || "Dosya");
  const isLoadedPdfDocument = () => isPdf()
    && !viewer.isDocumentLoading
    && viewer.pageOrder.length > 0;

  function applyBackendSessionSnapshot(snapshot, { activateRender = false } = {}) {
    if (!snapshot || snapshot.id !== documentSession.activeSessionId) return false;
    if (!documentSession.applySnapshot(snapshot)) return false;
    if (activateRender) {
      void viewerController.activatePdf(snapshot).catch(() => {
        console.warn("Render document activation failed.");
      });
    }
    return true;
  }

  const positionMemory = createDocumentPositionMemory({
    viewer,
    getPath: () => activeDisplayPath() || viewer.activeImageSourcePath,
    getIsMounted,
    getState: getDocumentState,
    saveState: saveDocumentState,
    onToast,
    scrollToPage: (displayIndex) => {
      const physicalIndex = toPhysicalPageIndex(viewer.pageOrder, displayIndex);
      if (physicalIndex < 0) return;
      scrollToPhysicalPage(physicalIndex, { behavior: "auto", block: "start" });
    },
  });

  async function chooseDocumentTransition({ snapshot }) {
    if (!snapshot.dirty) return { action: "discard" };
    const shouldSave = await ask(
      "Kaydedilmemiş değişiklikleri kaydetmek ister misiniz?",
      { title: "Kaydedilmemiş Değişiklikler", kind: "warning", okLabel: "Kaydet", cancelLabel: "Diğer Seçenekler" },
    );
    if (shouldSave) return { action: "save" };
    const shouldDiscard = await ask(
      "Değişiklikler kalıcı olarak atılsın mı?",
      { title: "Değişiklikleri At", kind: "warning", okLabel: "Vazgeç", cancelLabel: "İptal" },
    );
    return shouldDiscard ? { action: "discard" } : { action: "cancel" };
  }

  async function chooseTransitionSaveRecovery({ error }) {
    const code = error?.cause?.code;
    if (code === "TARGET_NOT_FOUND" || code === "DOCUMENT_SESSION_CONFLICT") {
      const useSaveAs = await ask(
        "Kayıt hedefi değişti veya silindi. Farklı Kaydet açılsın mı?",
        { title: "Kayıt Çakışması", kind: "warning", okLabel: "Farklı Kaydet", cancelLabel: "İptal" },
      );
      if (!useSaveAs) return { action: "cancel" };
      const targetPath = await save({
        title: "PDF Belgesini Farklı Kaydet",
        defaultPath: fileName(),
        filters: [{ name: "PDF Belgesi (*.pdf)", extensions: ["pdf"] }],
      });
      return targetPath ? { action: "save_as", targetPath } : { action: "cancel" };
    }
    const retry = await ask(
      "Belge kaydedilemedi. Aynı transition ile yeniden denensin mi?",
      { title: "Kayıt Başarısız", kind: "error", okLabel: "Yeniden Dene", cancelLabel: "İptal" },
    );
    return retry ? { action: "save" } : { action: "cancel" };
  }

  const lifecycleController = createDocumentLifecycleController({
    documentSession,
    applySnapshot: applyBackendSessionSnapshot,
    chooseSavePath: ({ defaultPath }) => save({
      title: "PDF Belgesini Farklı Kaydet",
      defaultPath,
      filters: [{ name: "PDF Belgesi (*.pdf)", extensions: ["pdf"] }],
    }),
    askSaveConflict: () => ask(
      "Kayıt hedefi haricen değişti veya silindi. Farklı Kaydet açılsın mı?",
      { title: "Kayıt Çakışması", kind: "warning", okLabel: "Farklı Kaydet", cancelLabel: "İptal" },
    ),
    getDefaultFileName: fileName,
    addRecentFile: recordRecentFile,
    onSaved: ({ kind }) => onToast(kind === "save_as" ? "Belge farklı kaydedildi." : "Belge kaydedildi."),
    onClearError: () => onError(""),
    onError: ({ kind, error }) => onError(`${kind === "save_as" ? "Farklı kaydetme" : "Kayıt"} başarısız: ${error}`),
    onPasswordPrompt: passwordPresentation.show,
    onPasswordError: passwordPresentation.error,
    onPasswordDismiss: passwordPresentation.dismiss,
  });

  const openController = createDocumentOpenController({
    backend: {
      openDocumentSession,
      authenticateDocumentSession,
      getDocumentSessionSnapshot,
      getActiveDocumentSessionSnapshot,
      probeCandidateRender,
      discardCandidateSession,
      beginSessionTransition,
      saveTransition,
      discardTransition,
      cancelTransition,
      prepareCandidateActivation,
      commitCandidateActivation,
      rollbackCandidateActivation,
      readImageFile,
    },
    documentSession,
    documentLifecycleController: lifecycleController,
    viewer,
    annotation,
    viewerController,
    renderSession,
    getCanvas,
    getIsMounted,
    tick,
    applyBackendSessionSnapshot,
    chooseTransition: chooseDocumentTransition,
    chooseTransitionSaveRecovery,
    invalidateSearch,
    restoreDocumentPosition: positionMemory.restore,
    addRecentFile: recordRecentFile,
    getOutline: getSessionPdfOutline,
    getMetadata: getSessionPdfMetadata,
    getPageLabels: loadPageLabels,
    chooseFile: () => open({
      multiple: false,
      filters: [{
        name: "Desteklenen Belgeler ve Görseller",
        extensions: [...OPENABLE_FILE_EXTENSIONS],
      }],
    }),
    setError: onError,
    onToast,
    onFileNotFound: (missingPath) => {
      recentFilesState?.markStatus?.(missingPath, "missing");
    },
    onDocumentOpened,
  });

  async function removeRecentFileAction(filePath) {
    if (typeof filePath !== "string" || !filePath) return false;
    const removed = recentFilesState
      ? await recentFilesState.remove(filePath)
      : await removeConfigRecentFile(filePath);
    if (removed) {
      onToast(`Son dosyalardan kaldırıldı: ${fileBaseName(filePath) || filePath}`);
    }
    return removed;
  }

  async function relocateRecentFileAction(oldPath) {
    if (typeof oldPath !== "string" || !oldPath) return { status: "invalid" };
    onError("");
    let selected;
    try {
      selected = await open({
        title: "Taşınan Dosyayı Seç",
        multiple: false,
        filters: [{
          name: "Desteklenen Belgeler ve Görseller",
          extensions: [...OPENABLE_FILE_EXTENSIONS],
        }],
      });
    } catch (error) {
      onError(`Dosya seçimi başarısız: ${error}`);
      return { status: "error", error };
    }
    if (!selected) return { status: "cancelled" };
    const newPath = typeof selected === "string" ? selected : selected.path;
    if (!newPath) return { status: "cancelled" };

    try {
      const relocated = recentFilesState
        ? await recentFilesState.relocate(oldPath, newPath)
        : await relocateRecentFileEntry(oldPath, newPath);
      const preserved = relocated.transferredDocumentState || relocated.transferredReadingAnalytics;
      const name = fileBaseName(newPath) || newPath;
      onToast(
        preserved
          ? `Dosya yeni konumuna bağlandı (durum korundu): ${name}`
          : `Dosya yeni konumuna bağlandı: ${name}`,
      );
      const openResult = await openController.requestFile(newPath);
      return { status: "relocated", ...relocated, openResult };
    } catch (error) {
      onError(`Dosya yeniden konumlandırılamadı: ${error}`);
      return { status: "error", error };
    }
  }

  async function handleMissingRecentFile(entry) {
    const filePath = typeof entry === "string" ? entry : entry?.path;
    if (!filePath) return { status: "invalid" };
    const status = typeof entry === "object" && entry?.status ? entry.status : "missing";
    const name = fileBaseName(filePath) || filePath;
    const promptMessage = status === "unreadable"
      ? `"${name}" dosyasına erişilemiyor. Yeni konumunu seçmek ister misiniz?`
      : `"${name}" bulunamadı (taşınmış veya silinmiş olabilir). Yeni konumunu seçmek ister misiniz?`;
    const shouldRelocate = await ask(promptMessage, {
      title: "Dosya Bulunamadı",
      kind: "warning",
      okLabel: "Yeniden konumlandır…",
      cancelLabel: "Diğer Seçenekler",
    });
    if (shouldRelocate) {
      return await relocateRecentFileAction(filePath);
    }
    const shouldRemove = await ask(
      `"${name}" son dosyalar listesinden kaldırılsın mı?`,
      {
        title: "Listeden Kaldır",
        kind: "warning",
        okLabel: "Listeden kaldır",
        cancelLabel: "İptal",
      },
    );
    if (shouldRemove) {
      await removeRecentFileAction(filePath);
      return { status: "removed", path: filePath };
    }
    return { status: "cancelled", path: filePath };
  }

  async function openRecentFileAction(pathOrEntry) {
    const filePath = typeof pathOrEntry === "string" ? pathOrEntry : pathOrEntry?.path;
    if (!filePath) return { status: "invalid" };
    let liveStatus = "exists";
    try {
      const results = await checkRecentFilesStatus([filePath]);
      if (Array.isArray(results) && results.length > 0) {
        liveStatus = results[0].status;
        recentFilesState?.markStatus?.(filePath, liveStatus, results[0]);
      }
    } catch (error) {
      console.warn("Son dosya durumu denetlenemedi:", error);
    }
    if (liveStatus === "missing" || liveStatus === "unreadable") {
      return await handleMissingRecentFile({ path: filePath, status: liveStatus });
    }
    return await openController.requestFile(filePath);
  }

  async function pruneMissingRecentFilesAction() {
    const result = recentFilesState
      ? await recentFilesState.pruneMissing()
      : await pruneConfigMissingRecentFiles();
    if (result.removed.length > 0) {
      onToast(`${result.removed.length} eksik dosya listeden temizlendi.`);
    } else {
      onToast("Temizlenecek eksik dosya yok.");
    }
    return result;
  }

  async function clearRecentFilesAction() {
    const confirmed = await ask(
      "Son dosyalar listesindeki tüm kayıtlar temizlensin mi?",
      {
        title: "Son Dosyaları Temizle",
        kind: "warning",
        okLabel: "Listeyi temizle",
        cancelLabel: "İptal",
      },
    );
    if (!confirmed) return false;
    const cleared = recentFilesState
      ? await recentFilesState.clear()
      : await clearConfigRecentFiles();
    if (cleared) {
      onToast("Son dosyalar listesi temizlendi.");
    }
    return cleared;
  }

  async function refreshRecentFilesAction() {
    return recentFilesState ? await recentFilesState.refresh() : [];
  }

  async function loadPageLabels(sessionId, contentGeneration, pageCount) {
    return pageLabelsFor(await getSessionPageLabels(sessionId, contentGeneration), pageCount);
  }

  async function applyMutationSnapshot(snapshot, { mapPageIndex = null } = {}) {
    // The backend already renumbered the pages; apply even if a newer snapshot won the race.
    if (mapPageIndex && snapshot?.id && snapshot.id === documentSession.activeSessionId) {
      applyPageScopedMutation(snapshot.id, { mapPageIndex });
    }
    if (!applyBackendSessionSnapshot(snapshot, { activateRender: true })) return;
    // Metadata edits, and undo/redo across them, change what the metadata dialog shows.
    void getSessionPdfMetadata(snapshot.id, snapshot.contentGeneration)
      .then((metadata) => {
        if (documentSession.activeSessionId === snapshot.id
          && documentSession.contentGeneration === snapshot.contentGeneration) {
          viewer.pdfMetadata = {
            title: metadata?.title ?? "",
            author: metadata?.author ?? "",
            subject: metadata?.subject ?? "",
            keywords: metadata?.keywords ?? "",
            creator: metadata?.creator ?? "",
            producer: metadata?.producer ?? "",
          };
        }
      })
      .catch((error) => console.warn("PDF metadata yenilenemedi:", error));
    const pageCount = await getSessionPageCount(snapshot.id, snapshot.contentGeneration);
    if (documentSession.activeSessionId !== snapshot.id
      || documentSession.contentGeneration !== snapshot.contentGeneration) return;
    viewer.pageOrder = Array.from({ length: pageCount }, (_, index) => index);
    viewer.currentPageIndex = Math.min(viewer.currentPageIndex, Math.max(0, pageCount - 1));
    // Label edits, page moves and undo/redo across them all change which page carries which label.
    void loadPageLabels(snapshot.id, snapshot.contentGeneration, pageCount)
      .then((labels) => {
        if (documentSession.activeSessionId === snapshot.id
          && documentSession.contentGeneration === snapshot.contentGeneration) viewer.pageLabels = labels;
      })
      .catch((error) => console.warn("Sayfa etiketleri yenilenemedi:", error));
    // Physical indices were renumbered by the backend; history entries no longer name the same pages.
    viewer.historyStack = [];
    viewer.forwardStack = [];
    ui.closeModal("page_organizer");
  }

  const mutationHistory = createMutationHistoryController({
    documentSession,
    applyMutationSnapshot,
    onToast,
    onError,
  });

  return Object.freeze({
    get isPdf() { return isPdf(); },
    get activeDisplayPath() { return activeDisplayPath(); },
    get fileName() { return fileName(); },
    get isLoadedPdfDocument() { return isLoadedPdfDocument(); },
    get isDirty() { return documentSession.dirty; },
    lifecycleController,
    openController,
    coordinator: openController.coordinator,
    transitionApi,
    chooseDocumentTransition,
    applyBackendSessionSnapshot,
    applyMutationSnapshot,
    undo: mutationHistory.undo,
    redo: mutationHistory.redo,
    save: lifecycleController.save,
    saveAs: lifecycleController.saveAs,
    selectFile: openController.selectFile,
    openFile: openController.requestFile,
    openRecentFile: openRecentFileAction,
    handleMissingRecentFile,
    relocateRecentFile: relocateRecentFileAction,
    removeRecentFile: removeRecentFileAction,
    pruneMissingRecentFiles: pruneMissingRecentFilesAction,
    clearRecentFiles: clearRecentFilesAction,
    refreshRecentFiles: refreshRecentFilesAction,
    savePosition: positionMemory.save,
  });
}
