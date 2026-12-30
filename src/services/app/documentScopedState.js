import { remapPageKeyedDrawings } from "./pageIndexMapping.js";
import { createInitialBionicReadingState } from "../../stores/viewerState.svelte.js";

/**
 * Single owner for document-scoped transient viewer data: clears it when the active
 * document changes and keeps it on the right page when the backend renumbers pages.
 * Text (OCR-derived context and Bionic text) is tied to the (document, contentGeneration)
 * it was produced from; canvas drawings are tied to the document and survive generation
 * changes, since page mutations are applied explicitly.
 * Drawings must never reach another document's notes export.
 */
export function createDocumentScopedStateReconciler({
  viewer,
  annotation,
  closeDocumentModals = () => {},
  aiController = null,
  formDrafts = null,
  formCommits = null,
  formDesign = null,
  documentCompareState = null,
  onContextChange = () => {},
}) {
  let documentKey;
  let contentGeneration;

  const keyFor = (sessionId, imagePath) => sessionId ? `session:${sessionId}` : `image:${imagePath ?? ""}`;

  function reconcile({ sessionId, contentGeneration: nextGeneration, imagePath }) {
    const nextKey = keyFor(sessionId, imagePath);
    if (nextKey === documentKey && nextGeneration === contentGeneration) return false;
    const documentChanged = nextKey !== documentKey;
    documentKey = nextKey;
    contentGeneration = nextGeneration;
    viewer.documentTextContext = "";
    viewer.documentTextPageIndex = -1;
    viewer.documentTextImageKey = "";
    viewer.bionicText = "";
    viewer.bionicSource = null;
    if ("bionicReading" in viewer) {
      viewer.bionicReading = createInitialBionicReadingState();
    }
    if (documentChanged) {
      clearDrawings();
      closeDocumentModals();
    }
    const normalizedSession = sessionId ?? "";
    void aiController?.cancelActiveRequest?.();
    formDrafts?.bindSession?.(normalizedSession);
    if (!documentChanged) {
      formDrafts?.reconcileGeneration?.(nextGeneration);
    }
    formCommits?.reconcileContext?.({ sessionId: normalizedSession, contentGeneration: nextGeneration });
    formDesign?.reconcileContext?.({ sessionId: normalizedSession, contentGeneration: nextGeneration });
    documentCompareState?.reset?.();
    onContextChange({ sessionId, contentGeneration: nextGeneration, imagePath, documentChanged });
    return true;
  }

  function clearDrawings() {
    annotation.annotationsMap = {};
    annotation.isDrawing = false;
    annotation.currentPoints = [];
    annotation.currentAnnoItem = null;
  }

  /** Applies a backend page mutation of the active session to page-scoped state. */
  function applyPageMutation(sessionId, { mapPageIndex = null } = {}) {
    if (!sessionId || keyFor(sessionId) !== documentKey) return false;
    if (typeof mapPageIndex === "function") {
      annotation.annotationsMap = remapPageKeyedDrawings(annotation.annotationsMap, mapPageIndex);
      formDrafts?.remapPages?.(mapPageIndex);
      formDesign?.remapPages?.(mapPageIndex);
      if ((formDrafts?.count ?? 0) === 0) {
        formCommits?.cancelPending?.();
      }
    }
    return true;
  }

  return Object.freeze({ reconcile, applyPageMutation });
}
