import { callBackend } from "./client.js";
import { runSessionJob } from "./sessionJob.js";
import {
  normalizeAccessibilityAuditReport,
  normalizeAccessibilityStructureInspection,
} from "../../features/accessibility/accessibilitySchemas.js";

const sessionSaveInProgress = new Map();

export const openDocumentSession = (path) =>
  callBackend("openDocumentSession", { path });

export const authenticateDocumentSession = (sessionId, password) =>
  callBackend("authenticateDocumentSession", { sessionId, password });

export const getDocumentSessionSnapshot = (sessionId) =>
  callBackend("getDocumentSessionSnapshot", { sessionId });

export const getActiveDocumentSessionSnapshot = () =>
  callBackend("getActiveDocumentSessionSnapshot");

export const probeCandidateRender = (sessionId, expectedContentGeneration) =>
  callBackend("probeCandidateRender", { sessionId, expectedContentGeneration });

export const recoverDocumentSession = (sessionId) =>
  callBackend("recoverDocumentSession", { sessionId });

export const cancelSessionJob = (sessionId, jobId) =>
  callBackend("cancelSessionJob", { sessionId, jobId });

export const exportSessionPageToImage = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
  targetPath,
  format,
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("exportSessionPageToImage", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pageIndex,
      targetPath,
      format,
    }),
  ).promise;

export const exportSessionPagesAsImages = (
  sessionId,
  expectedContentGeneration,
  pages,
  outputDir,
  format,
  dpi,
  overwrite = false,
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("exportSessionPagesAsImages", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pages,
      outputDir,
      format,
      dpi,
      overwrite,
    }),
  ).promise;

// Writes each distinct embedded image on `pages` (empty: all) as PNG into `outputDir`.
export const exportSessionEmbeddedImages = (
  sessionId,
  expectedContentGeneration,
  pages,
  outputDir,
  overwrite = false,
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("exportSessionEmbeddedImages", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pages,
      outputDir,
      overwrite,
    }),
  ).promise;

export const exportSessionXfdf = (
  sessionId,
  expectedContentGeneration,
  includeComments,
  includeFields,
  targetPath,
  format = "xfdf",
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("exportSessionXfdf", {
      jobId,
      sessionId,
      expectedContentGeneration,
      includeComments,
      includeFields,
      targetPath,
      format,
    }),
  ).promise;

// Imports comments and form values from an XFDF or FDF file (auto-detected from file bytes in the job worker).
// Resolves to `{ snapshot, summary: { fields, annotations, skippedAnnotations, format, replies } }`.
export const importSessionXfdf = (sessionId, expectedContentGeneration, sourcePath) =>
  callBackend("importSessionXfdf", { sessionId, expectedContentGeneration, sourcePath });

export const exportSessionTextContent = (
  sessionId,
  expectedContentGeneration,
  pages,
  format,
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("exportSessionTextContent", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pages,
      format,
    }),
  ).promise;

// Structured per-page PDFium text extraction inside the ephemeral job worker; returns the
// cancellable job handle `{ jobId, promise, cancel }`. `pages` empty = all pages; non-empty
// preserves requested order and keeps scanned/blank pages as `{ pageIndex, text: "" }`.
export const extractSessionPagesText = (
  sessionId,
  expectedContentGeneration,
  pages = [],
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("extractSessionPagesText", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pages,
    }),
  );

export const exportSessionTextToFile = (
  sessionId,
  expectedContentGeneration,
  pages,
  format,
  targetPath,
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("exportSessionTextToFile", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pages,
      format,
      targetPath,
    }),
  ).promise;

// Word, PowerPoint, HTML, RTF or Markdown of the given physical pages; Rust writes targetPath atomically.
export const exportSessionDocument = (
  sessionId,
  expectedContentGeneration,
  pages,
  format,
  targetPath,
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("exportSessionDocument", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pages,
      format,
      targetPath,
    }),
  ).promise;

// Markdown notes from the document's PDF annotations (the session's unsaved state); Rust writes
// targetPath atomically. Returns the cancellable job handle `{ jobId, promise, cancel }`; the
// promise rejects with code NOTES_EXPORT_EMPTY, and writes nothing, when there are no notes.
export const exportSessionNotesMarkdown = (sessionId, expectedContentGeneration, targetPath, options = {}) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("exportSessionNotesMarkdown", {
      jobId,
      sessionId,
      expectedContentGeneration,
      targetPath,
      options,
    }),
  );

// Writes a smaller copy (see `pdf_optimizer`); resolves to the backend's report. The session's
// file is not changed.
export const saveSessionOptimizedCopy = (sessionId, expectedContentGeneration, settings, targetPath) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("saveSessionOptimizedCopy", {
      jobId,
      sessionId,
      expectedContentGeneration,
      settings,
      targetPath,
    }),
  ).promise;

// `op` is `{ op: "protect", settings }` or `{ op: "remove" }`; the session's file is not changed.
export const saveSessionSecurityCopy = (sessionId, expectedContentGeneration, op, targetPath) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("saveSessionSecurityCopy", {
      jobId,
      sessionId,
      expectedContentGeneration,
      op,
      targetPath,
    }),
  ).promise;

// `layout` (paper, orientation, optional duplex, mode including labels) lays the pages out on
// sheets; null prints them as they are.
export const printSessionPdf = (
  sessionId,
  expectedContentGeneration,
  pageRange = null,
  layout = null,
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("printSessionPdf", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pageRange,
      layout,
    }),
  ).promise;

export const extractSessionPages = (
  sessionId,
  expectedContentGeneration,
  pageIndices,
  targetPath,
) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("extractSessionPages", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pageIndices,
      targetPath,
    }),
  ).promise;

export const discardCandidateSession = (sessionId) =>
  callBackend("discardCandidateSession", { sessionId });

export const getSessionPageCount = (sessionId, expectedContentGeneration) =>
  callBackend("getSessionPageCount", { sessionId, expectedContentGeneration });

export const getSessionPdfOutline = (sessionId, expectedContentGeneration) =>
  callBackend("getSessionPdfOutline", { sessionId, expectedContentGeneration });

export const getSessionPdfMetadata = (sessionId, expectedContentGeneration) =>
  callBackend("getSessionPdfMetadata", { sessionId, expectedContentGeneration });

export const getSessionStructureTree = (sessionId, expectedContentGeneration) =>
  callBackend("getSessionStructureTree", {
    sessionId,
    expectedContentGeneration,
  }).then(normalizeAccessibilityStructureInspection);

export const auditSessionAccessibility = (sessionId, expectedContentGeneration) =>
  callBackend("auditSessionAccessibility", {
    sessionId,
    expectedContentGeneration,
  }).then(normalizeAccessibilityAuditReport);

export const searchSessionPdfText = (
  sessionId,
  expectedContentGeneration,
  query,
) =>
  callBackend("searchSessionPdfText", {
    sessionId,
    expectedContentGeneration,
    query,
  });

export const getSessionPageTextLayout = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
) =>
  callBackend("getSessionPageTextLayout", {
    sessionId,
    expectedContentGeneration,
    pageIndex,
  });

export const renderSessionPage = (request) =>
  callBackend("renderSessionPage", request);

export const renderSessionThumbnail = (request) =>
  callBackend("renderSessionThumbnail", request);

export const setActiveSessionRenderDocument = (
  sessionId,
  contentGeneration,
) =>
  callBackend("setActiveSessionRenderDocument", {
    sessionId,
    contentGeneration,
  });

export const cancelSessionRenderRequest = (request) =>
  callBackend("cancelSessionRenderRequest", request);

export const rotateSessionPage = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
  degrees,
) =>
  callBackend("rotateSessionPage", {
    sessionId,
    expectedContentGeneration,
    pageIndex,
    degrees,
  });

export const undoSessionMutation = (sessionId, expectedContentGeneration) =>
  callBackend("undoSessionMutation", { sessionId, expectedContentGeneration });

export const redoSessionMutation = (sessionId, expectedContentGeneration) =>
  callBackend("redoSessionMutation", { sessionId, expectedContentGeneration });

// `sourcePath` null duplicates the document's own `sourcePages`; otherwise copies that PDF's
// pages (`sourcePages` empty = all). `replaceCount` pages from `atIndex` on are replaced.
export const importSessionPages = (
  sessionId,
  expectedContentGeneration,
  sourcePath,
  sourcePages,
  atIndex,
  replaceCount = 0,
) =>
  callBackend("importSessionPages", {
    sessionId,
    expectedContentGeneration,
    sourcePath,
    sourcePages,
    atIndex,
    replaceCount,
  });

export const deleteSessionPages = (
  sessionId,
  expectedContentGeneration,
  pageIndices,
) =>
  callBackend("deleteSessionPages", {
    sessionId,
    expectedContentGeneration,
    pageIndices,
  });

export const reorderSessionPages = (
  sessionId,
  expectedContentGeneration,
  newOrder,
) =>
  callBackend("reorderSessionPages", {
    sessionId,
    expectedContentGeneration,
    newOrder,
  });

export const insertSessionBlankPage = (
  sessionId,
  expectedContentGeneration,
  atIndex,
  width,
  height,
) =>
  callBackend("insertSessionBlankPage", {
    sessionId,
    expectedContentGeneration,
    atIndex,
    width,
    height,
  });

export const getSessionPageAnnotations = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
) =>
  callBackend("getSessionPageAnnotations", {
    sessionId,
    expectedContentGeneration,
    pageIndex,
  });

export const getSessionFormInfo = (sessionId, expectedContentGeneration) =>
  callBackend("getSessionFormInfo", {
    sessionId,
    expectedContentGeneration,
  });

export const getSessionPageFormFields = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
) =>
  callBackend("getSessionPageFormFields", {
    sessionId,
    expectedContentGeneration,
    pageIndex,
  });

export const getSessionPageTabOrder = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
) =>
  callBackend("getSessionPageTabOrder", {
    sessionId,
    expectedContentGeneration,
    pageIndex,
  });

export const authorSessionFormFields = (sessionId, expectedContentGeneration, ops) =>
  callBackend("authorSessionFormFields", {
    sessionId,
    expectedContentGeneration,
    ops,
  });

export const detectSessionFormFields = (sessionId, expectedContentGeneration, pages) =>
  callBackend("detectSessionFormFields", {
    sessionId,
    expectedContentGeneration,
    pages,
  });

export const fillSessionFormFields = (sessionId, expectedContentGeneration, edits) =>
  callBackend("fillSessionFormFields", {
    sessionId,
    expectedContentGeneration,
    edits,
  });

export const resetSessionFormFields = (sessionId, expectedContentGeneration, pages = []) =>
  callBackend("resetSessionFormFields", {
    sessionId,
    expectedContentGeneration,
    pages,
  });

export const flattenSessionFormFields = (sessionId, expectedContentGeneration, pages = []) =>
  callBackend("flattenSessionFormFields", {
    sessionId,
    expectedContentGeneration,
    pages,
  });

export const addSessionAnnotation = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
  annotType,
  normalizedRect,
  color,
  contents,
  inkStrokes = undefined,
  options = undefined,
) =>
  callBackend("addSessionAnnotation", {
    sessionId,
    expectedContentGeneration,
    pageIndex,
    annotType,
    normalizedRect,
    color,
    contents,
    inkStrokes,
    options,
  });

export const addSessionAnnotationReply = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
  parentAnnotId,
  contents,
  author = undefined,
) =>
  callBackend("addSessionAnnotationReply", {
    sessionId,
    expectedContentGeneration,
    pageIndex,
    parentAnnotId,
    contents,
    author,
  });

export const deleteSessionAnnotation = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
  annotId,
) =>
  callBackend("deleteSessionAnnotation", {
    sessionId,
    expectedContentGeneration,
    pageIndex,
    annotId,
  });

export const updateSessionMetadata = (
  sessionId,
  expectedContentGeneration,
  metadata,
) =>
  callBackend("updateSessionMetadata", {
    sessionId,
    expectedContentGeneration,
    metadata,
  });

export const setSessionPageLabels = (sessionId, expectedContentGeneration, ranges) =>
  callBackend("setSessionPageLabels", {
    sessionId,
    expectedContentGeneration,
    ranges,
  });

export const setSessionOutline = (sessionId, expectedContentGeneration, tree) =>
  callBackend("setSessionOutline", {
    sessionId,
    expectedContentGeneration,
    tree,
  });

/** Adds a structure tree to an untagged document (one undoable mutation; needs human review). */
export const autoTagSession = (sessionId, expectedContentGeneration, request) =>
  callBackend("autoTagSession", {
    sessionId,
    expectedContentGeneration,
    request,
  });

/**
 * Page boxes of the listed pages and, with `request.edit`, the plan of a box edit without
 * applying it (read-only snapshot job).
 */
export const getSessionPageBoxes = (sessionId, expectedContentGeneration, request) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("getSessionPageBoxes", {
      jobId,
      sessionId,
      expectedContentGeneration,
      request,
    }),
  ).promise;

/** Sets or clears the Crop/Bleed/Trim/Art boxes of pages (one undoable mutation). */
export const setSessionPageBoxes = (sessionId, expectedContentGeneration, edit) =>
  callBackend("setSessionPageBoxes", {
    sessionId,
    expectedContentGeneration,
    edit,
  });

/** Every page's structure elements in reading order with their boxes (read-only snapshot job). */
export const getSessionReadingOrder = (sessionId, expectedContentGeneration) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("getSessionReadingOrder", {
      jobId,
      sessionId,
      expectedContentGeneration,
    }),
  ).promise;

/** Swaps adjacent structure siblings and sets page tab orders (one undoable mutation). */
export const setSessionReadingOrder = (sessionId, expectedContentGeneration, edit) =>
  callBackend("setSessionReadingOrder", {
    sessionId,
    expectedContentGeneration,
    edit,
  });

export const applySessionPageMarks = (sessionId, expectedContentGeneration, op, pages) =>
  callBackend("applySessionPageMarks", {
    sessionId,
    expectedContentGeneration,
    op,
    pages,
  });

export const getSessionPageLabels = (sessionId, expectedContentGeneration) =>
  runSessionJob(sessionId, (jobId) =>
    callBackend("getSessionPageLabels", {
      jobId,
      sessionId,
      expectedContentGeneration,
    }),
  ).promise;

export const saveDocumentSession = async (sessionId, expectedStateRevision) => {
  if (sessionSaveInProgress.get(sessionId)) {
    throw new Error("Save operation is already in progress for this session.");
  }
  sessionSaveInProgress.set(sessionId, true);
  try {
    return await callBackend("saveDocumentSession", { sessionId, expectedStateRevision });
  } finally {
    sessionSaveInProgress.set(sessionId, false);
  }
};

export const saveDocumentSessionAs = async (sessionId, targetPath, expectedStateRevision) => {
  if (sessionSaveInProgress.get(sessionId)) {
    throw new Error("Save operation is already in progress for this session.");
  }
  sessionSaveInProgress.set(sessionId, true);
  try {
    return await callBackend("saveDocumentSessionAs", { sessionId, targetPath, expectedStateRevision });
  } finally {
    sessionSaveInProgress.set(sessionId, false);
  }
};

export const beginSessionTransition = (sessionId, kind) =>
  callBackend("beginSessionTransition", { sessionId, kind });

export const saveTransition = (token, targetPath = null) =>
  callBackend("saveTransition", { token, targetPath });

export const discardTransition = (token) =>
  callBackend("discardTransition", { token });

export const cancelTransition = (token) =>
  callBackend("cancelTransition", { token });

export const prepareCandidateActivation = (
  candidateSessionId,
  previousSessionId,
  previousTransitionToken = null,
) =>
  callBackend("prepareCandidateActivation", {
    candidateSessionId,
    previousSessionId,
    previousTransitionToken,
  });

export const commitCandidateActivation = (activationToken) =>
  callBackend("commitCandidateActivation", { activationToken });

export const rollbackCandidateActivation = (activationToken) =>
  callBackend("rollbackCandidateActivation", { activationToken });

export const closeAllDocumentSessions = () =>
  callBackend("closeAllDocumentSessions");
