import { assertFeatureRunnable, guardFeatureAction } from "./featureActionGuard.js";
import { getRuntimeFeatureContext } from "./featureRegistry.js";
import * as manipulationBackend from "./services/backend/manipulation.js";
import * as ocrBackend from "./services/backend/ocr.js";
import * as sessionBackend from "./services/backend/session.js";
import {
  ensureSignedFormFlattenAccepted,
  ensureSignedFormResetAccepted,
  ensureSignedIncrementalEditAccepted,
} from "./services/signatureLossGuard.js";

// ==========================================
// AŞAMA 9: Belge Manipülasyonu
// ==========================================
//
// Döndürme, silme, sıralama, boş sayfa ve annotation ekleme/silme artımlı yazılır (imzalı
// baytlar korunur); imzalı belgede önce `ensureSignedIncrementalEditAccepted` bilgilendirir
// (bkz. signatureLossGuard.js).

export async function rotatePage(sessionId, generation, pageIndex, degrees) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Sayfa döndürme");
  return await sessionBackend.rotateSessionPage(
    sessionId,
    generation,
    pageIndex,
    degrees,
  );
}

export async function deletePages(sessionId, generation, pageIndices) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Sayfa silme");
  return await sessionBackend.deleteSessionPages(
    sessionId,
    generation,
    pageIndices,
  );
}

/** Duplicate pages (`sourcePath` null) or insert/replace with another PDF's pages. */
export async function importPages(sessionId, generation, { sourcePath = null, sourcePages = [], atIndex, replaceCount = 0 }) {
  const label = replaceCount > 0 ? "Sayfa değiştirme" : sourcePath ? "Dosyadan sayfa ekleme" : "Sayfa çoğaltma";
  await ensureSignedIncrementalEditAccepted(sessionId, generation, label);
  return await sessionBackend.importSessionPages(sessionId, generation, sourcePath, sourcePages, atIndex, replaceCount);
}

export async function reorderPages(sessionId, generation, newOrder) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Sayfa sıralaması");
  return await sessionBackend.reorderSessionPages(
    sessionId,
    generation,
    newOrder,
  );
}

export async function insertBlankPage(sessionId, generation, atIndex, width = 595.0, height = 842.0) {
  return await guardFeatureAction(
    "page_insert_blank",
    getRuntimeFeatureContext(),
    async () => {
      await ensureSignedIncrementalEditAccepted(sessionId, generation, "Boş sayfa ekleme");
      return await sessionBackend.insertSessionBlankPage(
        sessionId,
        generation,
        atIndex,
        width,
        height,
      );
    },
  );
}

export async function mergeSessionPdfs(sessionId, expectedContentGeneration, additionalPaths, targetPath) {
  return await manipulationBackend.mergeSessionPdfs(sessionId, expectedContentGeneration, additionalPaths, targetPath);
}

export async function splitSessionPdf(sessionId, expectedContentGeneration, ranges, outputDir, overwrite = false) {
  return await manipulationBackend.splitSessionPdf(sessionId, expectedContentGeneration, ranges, outputDir, overwrite);
}

export async function splitSessionPdfBySize(sessionId, expectedContentGeneration, maxBytes, outputDir, overwrite = false) {
  return await manipulationBackend.splitSessionPdfBySize(sessionId, expectedContentGeneration, maxBytes, outputDir, overwrite);
}

// Read-only text and/or visual comparison with another PDF; returns { jobId, promise, cancel }.
export function startDocumentCompare(
  sessionId,
  expectedContentGeneration,
  otherPath,
  currentIsOld,
  mode = "both",
) {
  assertFeatureRunnable("document_compare", getRuntimeFeatureContext());
  return manipulationBackend.startDocumentCompare(
    sessionId,
    expectedContentGeneration,
    otherPath,
    currentIsOld,
    mode,
  );
}

// ==========================================
// AŞAMA 10: Optik Karakter Tanıma (OCR)
// ==========================================

// Belge başına tek job; sayfa başına bool vektörü döner. Hata yutulmaz:
// cache/fallback politikası ocrDocumentState.js içindedir.
export async function detectScannedPages(sessionId, expectedContentGeneration) {
  return await ocrBackend.detectScannedPages(sessionId, expectedContentGeneration);
}

// Hata yutulmaz; fallback, TTL ve yenileme politikası ocrDocumentState.js içindedir.
export async function getAvailableOcrLanguages(forceRefresh = false) {
  return await ocrBackend.getAvailableOcrLanguages(forceRefresh);
}

export async function runOcrOnPage(
  sessionId,
  expectedContentGeneration,
  pageIndex,
  lang,
) {
  return await ocrBackend.runOcrOnPage(
    sessionId,
    expectedContentGeneration,
    pageIndex,
    lang,
  );
}

// Job handle'ı (`{ jobId, promise, cancel }`) döner; özellik çalıştırılamıyorsa job başlamadan atar.
export function startSearchablePdfExport(sessionId, expectedContentGeneration, outputPath, lang, pages = null) {
  assertFeatureRunnable("searchable_pdf_export", getRuntimeFeatureContext());
  return ocrBackend.startSearchablePdfExport(sessionId, expectedContentGeneration, outputPath, lang, pages);
}


export async function getPageAnnotations(
  sessionId,
  generation,
  pageIndex,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction(
    "annotation",
    context,
    async () => {
      try {
        return await sessionBackend.getSessionPageAnnotations(
          sessionId,
          generation,
          pageIndex,
        );
      } catch (error) {
        console.error("Açıklama okuma hatası:", error);
        return [];
      }
    },
  );
}

// Salt-okunur form widget'ları (Faz 1); `normalized_rect` annotation'larla aynı uzaydadır.
export async function getPageFormFields(
  sessionId,
  generation,
  pageIndex,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction(
    "form_editing",
    context,
    async () => {
      try {
        return await sessionBackend.getSessionPageFormFields(
          sessionId,
          generation,
          pageIndex,
        );
      } catch (error) {
        console.error("Form alanı okuma hatası:", error);
        return [];
      }
    },
  );
}

export async function getFormInfo(
  sessionId,
  generation,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction("form_editing", context, async () =>
    sessionBackend.getSessionFormInfo(sessionId, generation),
  );
}

// Sayfanın `/Tabs` sekme sırasını okur (Faz C); yoksa veya okunamazsa `null` döner.
export async function getPageTabOrder(
  sessionId,
  generation,
  pageIndex,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction("form_authoring", context, async () => {
    try {
      return await sessionBackend.getSessionPageTabOrder(
        sessionId,
        generation,
        pageIndex,
      );
    } catch (error) {
      console.error("Sayfa sekme sırası okuma hatası:", error);
      return null;
    }
  });
}

// Form alanı ekler, siler, taşır ya da özelliklerini değiştirir (form-authoring-plan.md).
export async function authorFormFields(
  sessionId,
  generation,
  ops,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction("form_authoring", context, async () =>
    sessionBackend.authorSessionFormFields(sessionId, generation, ops),
  );
}

// Basılı formun yanıt beklediği yerlerde form alanı algılar ve ekler; `pages` boşsa tümü.
export async function detectFormFields(
  sessionId,
  generation,
  pages = [],
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction("form_authoring", context, async () =>
    sessionBackend.detectSessionFormFields(sessionId, generation, pages),
  );
}

// Form taslaklarını yazar (Faz 3). Hatalar çağırana iletilir: taslaklar korunmalıdır.
export async function fillFormFields(
  sessionId,
  generation,
  edits,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction("form_editing", context, async () =>
    sessionBackend.fillSessionFormFields(sessionId, generation, edits),
  );
}

// Form alanlarını varsayılan değerlerine (/DV) veya boş/işaretsiz duruma sıfırlar (artımlı, geri alınabilir).
export async function resetFormFields(
  sessionId,
  generation,
  pages = [],
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction("form_editing", context, async () => {
    await ensureSignedFormResetAccepted(sessionId, generation, "Form sıfırlama");
    return await sessionBackend.resetSessionFormFields(sessionId, generation, pages);
  });
}

// Form widget'larını sabit sayfa içeriğine düzleştirir (tam yeniden yazım; imzaları geçersiz kılar, geri alınabilir).
export async function flattenFormFields(
  sessionId,
  generation,
  pages = [],
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction("form_editing", context, async () => {
    await ensureSignedFormFlattenAccepted(sessionId, generation, "Form düzleştirme");
    return await sessionBackend.flattenSessionFormFields(sessionId, generation, pages);
  });
}

function isFeatureContextArg(value) {
  return (
    value != null &&
    typeof value === "object" &&
    ("build" in value || "platform" in value)
  );
}

// `normalizedRect`: sayfa görüntü uzayında normalize dikdörtgen (bkz. contracts.js).
export async function addAnnotation(
  sessionId,
  generation,
  pageIndex,
  annotType,
  normalizedRect,
  color,
  contents,
  optionsOrContext = undefined,
  context = undefined,
) {
  const hasExplicitContext = context !== undefined;
  const annotOptions =
    !hasExplicitContext && isFeatureContextArg(optionsOrContext)
      ? undefined
      : optionsOrContext;
  const effectiveContext = hasExplicitContext
    ? context
    : isFeatureContextArg(optionsOrContext)
      ? optionsOrContext
      : getRuntimeFeatureContext();

  return await guardFeatureAction(
    "annotation",
    effectiveContext,
    async () => {
      await ensureSignedIncrementalEditAccepted(sessionId, generation, "Açıklama ekleme");
      try {
        if (annotOptions !== undefined) {
          return await sessionBackend.addSessionAnnotation(
            sessionId,
            generation,
            pageIndex,
            annotType,
            normalizedRect,
            color,
            contents,
            undefined,
            annotOptions,
          );
        }
        return await sessionBackend.addSessionAnnotation(
          sessionId,
          generation,
          pageIndex,
          annotType,
          normalizedRect,
          color,
          contents,
        );
      } catch (error) {
        console.error("Açıklama ekleme hatası:", error);
        throw error;
      }
    },
  );
}

export async function addAnnotationReply(
  sessionId,
  generation,
  pageIndex,
  parentAnnotId,
  contents,
  author = undefined,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction(
    "annotation",
    context,
    async () => {
      await ensureSignedIncrementalEditAccepted(sessionId, generation, "Açıklama yanıtı ekleme");
      try {
        return await sessionBackend.addSessionAnnotationReply(
          sessionId,
          generation,
          pageIndex,
          parentAnnotId,
          contents,
          author,
        );
      } catch (error) {
        console.error("Açıklama yanıtı ekleme hatası:", error);
        throw error;
      }
    },
  );
}

/** Freehand (Ink) annotation: `strokes` are arrays of display-space normalized points. */
export async function addInkAnnotation(
  sessionId,
  generation,
  pageIndex,
  normalizedRect,
  color,
  strokes,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction(
    "annotation",
    context,
    async () => {
      await ensureSignedIncrementalEditAccepted(sessionId, generation, "Açıklama ekleme");
      return await sessionBackend.addSessionAnnotation(
        sessionId,
        generation,
        pageIndex,
        "Ink",
        normalizedRect,
        color,
        null,
        strokes,
      );
    },
  );
}

export async function deleteAnnotation(
  sessionId,
  generation,
  pageIndex,
  annotId,
  context = getRuntimeFeatureContext(),
) {
  return await guardFeatureAction(
    "annotation",
    context,
    async () => {
      await ensureSignedIncrementalEditAccepted(sessionId, generation, "Açıklama silme");
      try {
        return await sessionBackend.deleteSessionAnnotation(
          sessionId,
          generation,
          pageIndex,
          annotId,
        );
      } catch (error) {
        console.error("Açıklama silme hatası:", error);
        throw error;
      }
    },
  );
}

// Meta veri, sayfa etiketi ve yer imi düzenlemeleri de artımlı yazılır (document_structure).

export async function updateDocumentMetadata(sessionId, generation, metadata) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Meta veri düzenleme");
  return await sessionBackend.updateSessionMetadata(sessionId, generation, metadata);
}

export async function setPageLabels(sessionId, generation, ranges) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Sayfa etiketi düzenleme");
  return await sessionBackend.setSessionPageLabels(sessionId, generation, ranges);
}

export async function setOutline(sessionId, generation, tree) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Yer imi düzenleme");
  return await sessionBackend.setSessionOutline(sessionId, generation, tree);
}

/**
 * Adds a structure tree to an untagged document. The result is heuristic: it needs human review
 * and is never a conformance claim. `language` is optional and never guessed.
 */
export async function autoTagDocument(sessionId, generation, language) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Otomatik etiketleme");
  const trimmed = typeof language === "string" ? language.trim() : "";
  return await sessionBackend.autoTagSession(sessionId, generation, trimmed ? { language: trimmed } : {});
}

/**
 * Applies a reading-order draft: adjacent sibling swaps and page tab orders. Content, MCIDs and
 * appearance do not change; the structure order does.
 */
export async function setReadingOrder(sessionId, generation, edit) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Okuma sırası düzenleme");
  return await sessionBackend.setSessionReadingOrder(sessionId, generation, edit);
}

/**
 * Sets or clears the Crop/Bleed/Trim/Art boxes of pages (`edit`, see `page_boxes::PageBoxEdit`).
 * Content does not change; the pages display (and print) a different area.
 */
export async function setPageBoxes(sessionId, generation, edit) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Sayfa kutusu düzenleme");
  return await sessionBackend.setSessionPageBoxes(sessionId, generation, edit);
}

/** Header/footer, watermark or background (`op`, see `page_marks::PageMarkOp`); `pages` empty = all. */
export async function applyPageMarks(sessionId, generation, op, pages) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "Sayfa işaretleri");
  return await sessionBackend.applySessionPageMarks(sessionId, generation, op, pages);
}

/** Fills form values and adds comments from an XFDF or FDF file (incremental). */
export async function importXfdf(sessionId, generation, sourcePath) {
  await ensureSignedIncrementalEditAccepted(sessionId, generation, "XFDF/FDF içe aktarma");
  return await sessionBackend.importSessionXfdf(sessionId, generation, sourcePath);
}

import {
  checkRecentFilesStatus as checkConfigRecentFilesStatus,
  clearRecentFiles as clearConfigRecentFiles,
  getConfigRecentFiles,
  pruneMissingRecentFiles as pruneConfigMissingRecentFiles,
  relocateRecentFileEntry,
  removeRecentFile as removeConfigRecentFile,
} from "./configManager.js";

export async function getRecentFiles() {
  return getConfigRecentFiles();
}

export async function checkRecentFilesStatus(paths = getConfigRecentFiles()) {
  return await checkConfigRecentFilesStatus(paths);
}

export async function removeRecentFile(filePath) {
  return await removeConfigRecentFile(filePath);
}

export async function pruneMissingRecentFiles(missingPaths = null) {
  return await pruneConfigMissingRecentFiles(missingPaths);
}

export async function clearRecentFiles() {
  return await clearConfigRecentFiles();
}

export async function relocateRecentFile(oldPath, newPath) {
  return await relocateRecentFileEntry(oldPath, newPath);
}
