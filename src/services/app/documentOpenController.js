import { createDocumentOpenCoordinator } from "../documentOpenCoordinator.js";
import { hasPartialEditRestrictions } from "../documentPermissions.js";

export function isCurrentDocumentSnapshot(documentSession, snapshot) {
  return documentSession.activeSessionId === snapshot.id
    && documentSession.contentGeneration === snapshot.contentGeneration;
}

const MISSING_FILE_ERROR_CODES = new Set([
  "FILE_NOT_FOUND",
  "DOCUMENT_SESSION_SOURCE_NOT_FOUND",
  "TARGET_NOT_FOUND",
  "ENOENT",
]);

export function isMissingFileError(error) {
  if (!error) return false;
  const code = error?.cause?.code ?? error?.code ?? "";
  if (typeof code === "string" && MISSING_FILE_ERROR_CODES.has(code)) return true;
  const message = String(error?.userMessage ?? error?.message ?? error ?? "").toLowerCase();
  return (
    message.includes("bulunamadı") ||
    message.includes("not found") ||
    message.includes("no such file") ||
    message.includes("os error 2") ||
    message.includes("os error 3")
  );
}

/** Owns document-open transaction wiring, recovery retries, and viewer activation sequencing. */
export function createDocumentOpenController({
  backend, documentSession, documentLifecycleController, viewer, annotation, viewerController,
  renderSession, getCanvas, getIsMounted, tick, applyBackendSessionSnapshot,
  chooseTransition, chooseTransitionSaveRecovery, invalidateSearch, restoreDocumentPosition,
  addRecentFile, getOutline, getMetadata, getPageLabels = async () => [], setError, chooseFile,
  onWarning = console.warn, onToast = () => {},
  onFileNotFound = () => {},
  // Plugin on_document_open (fire-and-forget): { sessionId, contentGeneration, pageCount }.
  onDocumentOpened = () => {},
}) {
  let automaticCommitRetryAttemptId = null;
  let automaticRecoveryRetryAttemptId = null;
  let activeRequestId = 0;

  const coordinator = createDocumentOpenCoordinator({
    ...backend,
    readImageFile: backend.readImageFile,
    requestPassword: documentLifecycleController.requestPassword,
    dismissAttemptDialog: documentLifecycleController.dismissPasswordAttempt,
    chooseTransition,
    onTransitionSaveError: chooseTransitionSaveRecovery,
    onPasswordError: documentLifecycleController.reportPasswordError,
    prepareImage: ({ decoded }) => {
      if (!decoded || !Number.isInteger(decoded.width) || decoded.width < 1 || !Number.isInteger(decoded.height) || decoded.height < 1 || decoded.data?.length !== decoded.width * decoded.height * 4) {
        throw new Error("IMAGE_VALIDATION_FAILED");
      }
    },
    prepareImageActivation: async () => {
      await tick();
      if (!getIsMounted()) throw new Error("VIEWER_UNAVAILABLE");
    },
    applyAuthoritativeActiveSnapshot: (snapshot) => applyBackendSessionSnapshot(snapshot),
    commitDocumentSnapshot: (snapshot) => {
      documentSession.commitCandidate(snapshot);
      viewer.activeImageSourcePath = "";
      viewer.fileExt = "pdf";
    },
    reconcileCommittedDocumentSnapshot: async (snapshot) => {
      documentSession.commitCandidate(snapshot);
      viewer.activeImageSourcePath = "";
      viewer.fileExt = "pdf";
    },
    activateCommittedPdfRender: (snapshot) => viewerController.activatePdf(snapshot),
    afterPdfCommit: async ({ snapshot, pageCount }) => {
      viewerController.cancelPendingZoom?.();
      viewer.isZooming = false;
      viewer.pageOrder = Array.from({ length: pageCount }, (_, index) => index);
      viewer.currentPageIndex = 0;
      viewer.scale = 1;
      viewer.visualScale = 1;
      viewer.rotation = 0;
      viewer.flipH = false;
      viewer.flipV = false;
      annotation.activeTool = "pointer";
      viewer.outlineList = [];
      viewer.pageLabels = [];
      viewer.pdfMetadata = { title: "", author: "", subject: "", keywords: "", creator: "", producer: "" };
      try {
        onDocumentOpened({ sessionId: snapshot.id, contentGeneration: snapshot.contentGeneration, pageCount });
      } catch (error) {
        onWarning("Eklenti belge açma kancası başlatılamadı:", error);
      }
      void getPageLabels(snapshot.id, snapshot.contentGeneration, pageCount)
        .then((labels) => { if (getIsMounted() && isCurrentDocumentSnapshot(documentSession, snapshot)) viewer.pageLabels = labels; })
        .catch((error) => onWarning("Sayfa etiketleri yüklenemedi:", error));
      void getOutline(snapshot.id, snapshot.contentGeneration)
        .then((outline) => { if (getIsMounted() && isCurrentDocumentSnapshot(documentSession, snapshot)) viewer.outlineList = Array.isArray(outline) ? outline : []; })
        .catch((error) => onWarning("PDF outline yüklenemedi:", error));
      void getMetadata(snapshot.id, snapshot.contentGeneration)
        .then((metadata) => {
          if (getIsMounted() && isCurrentDocumentSnapshot(documentSession, snapshot)) {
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
        .catch((error) => onWarning("PDF metadata yüklenemedi:", error));
      // An encrypted PDF may open read-only or with partial edit restrictions; inform the user upfront.
      if (snapshot.editable === false) {
        onToast(`Belge salt okunur açıldı: ${snapshot.readOnlyReason || "düzenleme desteklenmiyor"}.`);
      } else if (hasPartialEditRestrictions(snapshot)) {
        onToast("Şifreli belge kısmi düzenleme izinleriyle açıldı.");
      }
      restoreDocumentPosition(snapshot.displayPath);
      await addRecentFile(snapshot.displayPath);
    },
    publishCommittedImage: ({ path }) => {
      const previousSessionId = documentSession.activeSessionId;
      if (previousSessionId) documentSession.closeSession(previousSessionId);
      viewer.activeImageSourcePath = path;
      viewer.fileExt = path.split(".").pop()?.toLowerCase() || "";
      viewer.pageOrder = [0];
      viewer.currentPageIndex = 0;
    },
    reconcileCommittedImage: ({ path }) => {
      const previousSessionId = documentSession.activeSessionId;
      if (previousSessionId) documentSession.closeSession(previousSessionId);
      viewer.activeImageSourcePath = path;
      viewer.fileExt = path.split(".").pop()?.toLowerCase() || "";
      viewer.pageOrder = [0];
      viewer.currentPageIndex = 0;
    },
    activateCommittedImageViewer: async () => {
      await viewerController.deactivatePdf(renderSession.snapshot().contentGeneration);
    },
    afterImageCommit: async ({ path, decoded }) => {
      viewerController.cancelPendingZoom?.();
      viewer.isZooming = false;
      await tick();
      const canvas = getCanvas();
      if (canvas) viewerController.paintImage(canvas, decoded);
      restoreDocumentPosition(path);
      await addRecentFile(path);
    },
    onViewerActivationError: ({ error }) => setError("Belge açıldı; görüntüleyici etkinleştirmesi yeniden denenmeli: " + error.toString()),
    onCommitOutcomeUnknown: ({ attemptId }) => {
      setError("Belge geçiş sonucu doğrulanamadı. Yeni açma istekleri bekletiliyor.");
      if (automaticCommitRetryAttemptId === attemptId) return;
      automaticCommitRetryAttemptId = attemptId;
      const requestId = activeRequestId;
      void Promise.resolve().then(() => coordinator.retryReconciliation()).then((result) => {
        if (result.status === "committed" || result.status === "rolled_back") {
          setError("");
          if (requestId === activeRequestId) viewer.isRendering = false;
        }
      });
    },
    onPrecommitRecoveryRequired: ({ attemptId }) => {
      setError("Belge geçiş temizliği yeniden doğrulanmalı.");
      if (automaticRecoveryRetryAttemptId === attemptId) return;
      automaticRecoveryRetryAttemptId = attemptId;
      void Promise.resolve().then(() => coordinator.retryPrecommitRecovery()).then((result) => {
        if (result.status === "recovered") setError("");
      });
    },
    onCleanupWarnings: (warnings) => { if (warnings.length > 0) onWarning("Session cleanup ertelendi:", warnings); },
    onSecondaryError: (error) => onWarning("Belge sonrası ikincil işlem başarısız:", error),
    onError: ({ error }) => setError("Belge yüklenemedi: " + error.toString()),
    onStateChange: ({ phase }) => {
      viewer.isDocumentLoading = !["idle", "commit_outcome_unknown"].includes(phase);
      if (phase !== "idle") invalidateSearch({ clearQuery: true });
    },
  });

  async function requestFile(filePath) {
    if (!getIsMounted() || typeof filePath !== "string" || !filePath.trim()) return;
    const requestId = ++activeRequestId;
    viewer.isRendering = true;
    setError("");
    const extension = filePath.split(".").pop()?.toLowerCase() || "";
    const result = extension === "pdf" ? await coordinator.requestPdf(filePath) : await coordinator.requestImage(filePath);
    if (requestId === activeRequestId && result.status !== "commit_outcome_unknown") {
      viewer.isRendering = false;
    }
    if (result.status === "failed" && isMissingFileError(result.error)) {
      onFileNotFound(filePath, result.error);
    }
    return result;
  }

  async function selectFile() {
    setError("");
    try {
      const selected = await chooseFile?.();
      if (!selected) return;
      const filePath = typeof selected === "string" ? selected : selected.path;
      return requestFile(filePath);
    } catch (error) {
      onWarning("Dosya seçimi hatası:", error);
      setError("Dosya açılırken hata oluştu: " + error.toString());
    }
  }

  return Object.freeze({ coordinator, requestFile, selectFile });
}
