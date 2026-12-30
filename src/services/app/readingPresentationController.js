import { FeatureUnavailableError } from "../../featureActionGuard.js";
import { parsePageRanges, toPhysicalPages } from "../../utils/pageRanges.js";
import { createInitialBionicReadingState } from "../../stores/viewerState.svelte.js";
import {
  imageOcrIdentityKey,
  isSameDocumentContext,
  readPageText,
  stripExtractedPageHeader,
} from "./pageTextSource.js";

export const BIONIC_CHUNK_SIZE = 20;

function isJobCancelledError(error) {
  return (
    error?.code === "SESSION_JOB_CANCELLED" ||
    error?.code === "SESSION_JOB_WORKER_CANCELLED"
  );
}

function formatExtractionError(error) {
  if (error?.code === "SESSION_JOB_OUTPUT_LIMIT_EXCEEDED") {
    return "Bu sayfa grubunun metin boyutu tek seferlik sınırı aştı. Daha dar bir sayfa aralığı deneyin.";
  }
  if (error?.code === "SESSION_JOB_INPUT_LIMIT_EXCEEDED") {
    return "Seçilen sayfa sayısı tek seferlik sınırı aştı. Daha küçük bir aralık seçin.";
  }
  if (error?.code === "SESSION_JOB_INVALID_PAGE") {
    return "İstenen sayfa belge sınırları dışında.";
  }
  return error?.message ?? String(error);
}

function resolvePageOrder(context) {
  if (Array.isArray(context?.pageOrder) && context.pageOrder.length > 0) {
    return context.pageOrder;
  }
  if (Array.isArray(context?.viewer?.pageOrder) && context.viewer.pageOrder.length > 0) {
    return context.viewer.pageOrder;
  }
  return null;
}

function resolveTotalPageCount(context, fallbackTotal = 0) {
  const order = resolvePageOrder(context);
  if (order) return order.length;
  if (Number.isInteger(fallbackTotal) && fallbackTotal > 0) return fallbackTotal;
  if (Number.isInteger(context?.displayPageIndex) && context.displayPageIndex >= 0) {
    return context.displayPageIndex + 1;
  }
  return 0;
}

function resolvePhysicalIndex(context, displayPageIndex) {
  const order = resolvePageOrder(context);
  if (order) {
    const physical = order[displayPageIndex];
    return Number.isInteger(physical) && physical >= 0 ? physical : -1;
  }
  if (
    displayPageIndex === context?.displayPageIndex &&
    Number.isInteger(context?.pageIndex) &&
    context.pageIndex >= 0
  ) {
    return context.pageIndex;
  }
  return displayPageIndex;
}

function resolvePageLabel(context, physicalPageIndex) {
  const labels = context?.pageLabels ?? context?.viewer?.pageLabels;
  if (!Array.isArray(labels) || physicalPageIndex < 0) return "";
  const label = labels[physicalPageIndex];
  return typeof label === "string" ? label.trim() : "";
}

function summarizeMultiPageSource(mode, pages, totalCount) {
  const methods = new Set(pages.map((page) => page.method));
  let method = "empty";
  if (methods.has("pdf") && methods.has("ocr")) method = "mixed";
  else if (methods.has("pdf")) method = "pdf";
  else if (methods.has("ocr")) method = "ocr";
  return {
    pageNumber: null,
    scope: mode,
    loadedCount: pages.length,
    totalCount,
    method,
  };
}

/**
 * Coordinates Bionic Reading text preparation for PDFs (single page, whole document in
 * bounded chunks, custom page ranges) and standalone images (Apple Vision OCR on macOS),
 * with active job cancellation and stale-result protection.
 */
export function createReadingPresentationController({
  getContext,
  extractPagesText = null,
  extractText = null,
  performOcr,
  performImageOcr = null,
  featureContext,
  isOcrAvailable = () => true,
  reportUnavailable = () => false,
  onJumpToPage = null,
  onToast,
  chunkSize = BIONIC_CHUNK_SIZE,
}) {
  const safeChunkSize = Number.isInteger(chunkSize) && chunkSize > 0 ? chunkSize : BIONIC_CHUNK_SIZE;
  let requestSequence = 0;
  let activeJob = null;
  let lastContextKey = "";

  function contextKey(context) {
    if (!context) return "";
    if (context.isPdf) {
      return `pdf:${context.sessionId ?? ""}:${context.contentGeneration ?? 0}`;
    }
    return `img:${imageOcrIdentityKey(context)}`;
  }

  function cancelActiveJob() {
    const job = activeJob;
    activeJob = null;
    if (job && typeof job.cancel === "function") {
      void Promise.resolve(job.cancel()).catch(() => {});
    }
  }

  function invalidateRequests() {
    requestSequence += 1;
    cancelActiveJob();
  }

  function writeState(viewer, nextReading) {
    if (!viewer) return nextReading;
    viewer.bionicReading = nextReading;
    return nextReading;
  }

  function currentReading(viewer) {
    return viewer?.bionicReading ?? createInitialBionicReadingState();
  }

  function runStructuredExtraction(context, physicalPages) {
    if (typeof extractPagesText === "function") {
      const result = extractPagesText(
        context.sessionId,
        context.contentGeneration,
        physicalPages,
      );
      if (result && typeof result.promise?.then === "function") {
        activeJob = result;
        return result.promise.finally(() => {
          if (activeJob === result) activeJob = null;
        });
      }
      return Promise.resolve(result);
    }
    if (typeof extractText === "function") {
      return (async () => {
        const pages = [];
        for (const physicalIndex of physicalPages) {
          const raw = await extractText(
            context.sessionId,
            context.contentGeneration,
            [physicalIndex],
            "text",
          );
          pages.push({
            pageIndex: physicalIndex,
            text: stripExtractedPageHeader(raw),
          });
        }
        return {
          totalPageCount: resolveTotalPageCount(context),
          pages,
        };
      })();
    }
    return Promise.reject(new Error("Metin çıkarma işleyicisi yapılandırılmamış."));
  }

  function buildPageEntries(context, displayPages, physicalPages, extractedPages) {
    const byPhysical = new Map();
    for (const item of Array.isArray(extractedPages) ? extractedPages : []) {
      if (item && Number.isInteger(item.pageIndex)) {
        byPhysical.set(item.pageIndex, typeof item.text === "string" ? item.text : "");
      }
    }
    const viewer = context.viewer;
    return displayPages.map((displayIndex, position) => {
      const physicalIndex = physicalPages[position];
      const extractedText = (
        extractedPages?.[position]?.pageIndex === physicalIndex
          ? extractedPages[position]?.text
          : byPhysical.get(physicalIndex)
      ) ?? "";
      const trimmed = typeof extractedText === "string" ? extractedText.trim() : "";
      const pageLabel = resolvePageLabel(context, physicalIndex);
      if (trimmed) {
        return {
          displayPageIndex: displayIndex,
          pageNumber: displayIndex + 1,
          physicalPageIndex: physicalIndex,
          pageLabel,
          text: trimmed,
          method: "pdf",
          ocrLoading: false,
          ocrError: "",
        };
      }
      if (viewer?.documentTextContext && viewer.documentTextPageIndex === physicalIndex) {
        return {
          displayPageIndex: displayIndex,
          pageNumber: displayIndex + 1,
          physicalPageIndex: physicalIndex,
          pageLabel,
          text: viewer.documentTextContext,
          method: "ocr",
          ocrLoading: false,
          ocrError: "",
        };
      }
      return {
        displayPageIndex: displayIndex,
        pageNumber: displayIndex + 1,
        physicalPageIndex: physicalIndex,
        pageLabel,
        text: "",
        method: "empty",
        ocrLoading: false,
        ocrError: "",
      };
    });
  }

  async function loadSinglePdfPage(context, displayPageIndex, { openModalOnSuccess = false, showToastOnError = false } = {}) {
    const { viewer, ui } = context;
    const physicalPageIndex = resolvePhysicalIndex(context, displayPageIndex);
    if (physicalPageIndex < 0) return;

    invalidateRequests();
    const sequence = requestSequence;
    const prev = currentReading(viewer);
    const totalPageCount = resolveTotalPageCount(context, prev.totalPageCount);

    if (!openModalOnSuccess) {
      writeState(viewer, {
        ...prev,
        mode: "current",
        rangeError: "",
        totalPageCount,
        targetDisplayPages: [displayPageIndex],
        loadedCount: 0,
        hasMore: false,
        loading: true,
        loadingMore: false,
        error: "",
      });
    }

    try {
      const result = await runStructuredExtraction(context, [physicalPageIndex]);
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;

      const resolvedTotal = resolveTotalPageCount(context, result?.totalPageCount ?? totalPageCount);
      let [entry] = buildPageEntries(context, [displayPageIndex], [physicalPageIndex], result?.pages ?? []);

      if (entry.method === "empty" && isOcrAvailable() && typeof performOcr === "function") {
        try {
          const ocrText = await performOcr(
            context.sessionId,
            context.contentGeneration,
            physicalPageIndex,
            featureContext,
          );
          if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
          const trimmedOcr = typeof ocrText === "string" ? ocrText.trim() : "";
          if (trimmedOcr) {
            entry = { ...entry, text: trimmedOcr, method: "ocr" };
            if (viewer) {
              viewer.documentTextContext = trimmedOcr;
              viewer.documentTextPageIndex = physicalPageIndex;
              viewer.documentTextImageKey = "";
            }
          }
        } catch (ocrError) {
          if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
          if (!(ocrError instanceof FeatureUnavailableError)) {
            throw ocrError;
          }
        }
      }

      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      viewer.bionicText = entry.text;
      viewer.bionicSource = { pageNumber: entry.pageNumber, method: entry.method };
      writeState(viewer, {
        ...currentReading(viewer),
        mode: "current",
        rangeError: "",
        totalPageCount: resolvedTotal,
        targetDisplayPages: [displayPageIndex],
        loadedCount: 1,
        hasMore: false,
        loading: false,
        loadingMore: false,
        error: "",
        pages: [entry],
      });
      if (openModalOnSuccess && ui) {
        ui.isBionicModalOpen = true;
      }
    } catch (error) {
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      if (isJobCancelledError(error)) {
        writeState(viewer, {
          ...currentReading(viewer),
          loading: false,
          loadingMore: false,
        });
        return;
      }
      if (reportUnavailable?.(error)) {
        writeState(viewer, {
          ...currentReading(viewer),
          loading: false,
          loadingMore: false,
        });
        return;
      }
      console.error("Biyonik metin hatası:", error);
      const message = formatExtractionError(error);
      if (showToastOnError) {
        onToast("Biyonik metin hazırlanamadı: " + message);
      } else {
        writeState(viewer, {
          ...currentReading(viewer),
          loading: false,
          loadingMore: false,
          error: "Biyonik metin hazırlanamadı: " + message,
        });
      }
    }
  }

  async function loadChunk(context, { mode, targetDisplayPages, existingPages, rangeInput = "" }) {
    const { viewer } = context;
    const start = existingPages.length;
    const nextDisplayPages = targetDisplayPages.slice(start, start + safeChunkSize);
    if (nextDisplayPages.length === 0) return;

    const order = resolvePageOrder(context);
    const physicalPages = order
      ? toPhysicalPages(nextDisplayPages, order)
      : [...nextDisplayPages];

    invalidateRequests();
    const sequence = requestSequence;
    const totalPageCount = resolveTotalPageCount(context, currentReading(viewer).totalPageCount);
    const isInitial = start === 0;

    writeState(viewer, {
      ...currentReading(viewer),
      mode,
      rangeInput,
      rangeError: "",
      totalPageCount,
      targetDisplayPages,
      loadedCount: existingPages.length,
      hasMore: existingPages.length < targetDisplayPages.length,
      loading: isInitial,
      loadingMore: !isInitial,
      error: "",
      pages: existingPages,
    });

    try {
      const result = await runStructuredExtraction(context, physicalPages);
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;

      const resolvedTotal = resolveTotalPageCount(context, result?.totalPageCount ?? totalPageCount);
      const newEntries = buildPageEntries(context, nextDisplayPages, physicalPages, result?.pages ?? []);
      const combinedPages = [...existingPages, ...newEntries];
      const hasMore = combinedPages.length < targetDisplayPages.length;

      viewer.bionicText = combinedPages
        .map((page) => page.text)
        .filter(Boolean)
        .join("\n\n");
      viewer.bionicSource = summarizeMultiPageSource(mode, combinedPages, targetDisplayPages.length);

      writeState(viewer, {
        ...currentReading(viewer),
        mode,
        rangeInput,
        rangeError: "",
        totalPageCount: resolvedTotal,
        targetDisplayPages,
        loadedCount: combinedPages.length,
        hasMore,
        loading: false,
        loadingMore: false,
        error: "",
        pages: combinedPages,
      });
    } catch (error) {
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      if (isJobCancelledError(error)) {
        writeState(viewer, {
          ...currentReading(viewer),
          loading: false,
          loadingMore: false,
        });
        return;
      }
      if (reportUnavailable?.(error)) {
        writeState(viewer, {
          ...currentReading(viewer),
          loading: false,
          loadingMore: false,
        });
        return;
      }
      console.error("Biyonik çoklu sayfa metin hatası:", error);
      writeState(viewer, {
        ...currentReading(viewer),
        loading: false,
        loadingMore: false,
        error: formatExtractionError(error),
      });
    }
  }

  async function openBionicReading() {
    const context = getContext();
    const { viewer, ui } = context;
    const isPdfTarget = Boolean(context.isPdf && context.sessionId && context.pageIndex >= 0);
    const isImageTarget = Boolean(!context.isPdf && context.imagePath);
    if (!isPdfTarget && !isImageTarget) {
      onToast("Biyonik okuma için açık bir PDF sayfası veya görsel gerekir.");
      return;
    }

    lastContextKey = contextKey(context);
    onToast("Biyonik okuma metni hazırlanıyor...");

    if (isPdfTarget) {
      await loadSinglePdfPage(context, context.displayPageIndex, {
        openModalOnSuccess: true,
        showToastOnError: true,
      });
      return;
    }

    invalidateRequests();
    const sequence = requestSequence;
    try {
      const { text, method } = await readPageText(context, {
        extractText,
        performOcr,
        performImageOcr,
        featureContext,
      });
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      if (text) {
        viewer.documentTextContext = text;
        viewer.documentTextPageIndex = -1;
        viewer.documentTextImageKey = imageOcrIdentityKey(context);
      }
      viewer.bionicText = text;
      viewer.bionicSource = { pageNumber: null, scope: "image", method };
      writeState(viewer, {
        ...createInitialBionicReadingState(),
        mode: "image",
      });
      ui.isBionicModalOpen = true;
    } catch (error) {
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      if (reportUnavailable?.(error)) return;
      console.error("Biyonik metin hatası:", error);
      onToast("Biyonik metin hazırlanamadı: " + (error?.message ?? error.toString()));
    }
  }

  async function setScope(nextScope) {
    const context = getContext();
    if (!context.isPdf || !context.sessionId) return;
    const { viewer } = context;
    const prev = currentReading(viewer);
    const totalPageCount = resolveTotalPageCount(context, prev.totalPageCount);

    if (nextScope === "current") {
      await loadSinglePdfPage(context, context.displayPageIndex, {
        openModalOnSuccess: false,
        showToastOnError: false,
      });
      return;
    }

    if (nextScope === "all") {
      if (totalPageCount <= 0) return;
      const allDisplayPages = Array.from({ length: totalPageCount }, (_, index) => index);
      await loadChunk(context, {
        mode: "all",
        targetDisplayPages: allDisplayPages,
        existingPages: [],
        rangeInput: prev.rangeInput,
      });
      return;
    }

    if (nextScope === "range") {
      invalidateRequests();
      writeState(viewer, {
        ...prev,
        mode: "range",
        totalPageCount,
        rangeError: "",
        error: "",
        loading: false,
        loadingMore: false,
        pages: prev.mode === "range" ? prev.pages : [],
        targetDisplayPages: prev.mode === "range" ? prev.targetDisplayPages : [],
        loadedCount: prev.mode === "range" ? prev.loadedCount : 0,
        hasMore: prev.mode === "range" ? prev.hasMore : false,
      });
    }
  }

  async function applyPageRange(rangeText) {
    const context = getContext();
    if (!context.isPdf || !context.sessionId) return { ok: false, error: "Açık PDF yok." };
    const { viewer } = context;
    const prev = currentReading(viewer);
    const totalPageCount = resolveTotalPageCount(context, prev.totalPageCount);
    const parsed = parsePageRanges(rangeText, totalPageCount, { mode: "pages" });

    if (!parsed.ok) {
      writeState(viewer, {
        ...prev,
        mode: "range",
        rangeInput: typeof rangeText === "string" ? rangeText : "",
        rangeError: parsed.error,
        totalPageCount,
      });
      return parsed;
    }

    await loadChunk(context, {
      mode: "range",
      targetDisplayPages: parsed.pages,
      existingPages: [],
      rangeInput: rangeText.trim(),
    });
    return parsed;
  }

  async function loadMorePages() {
    const context = getContext();
    if (!context.isPdf || !context.sessionId) return;
    const state = currentReading(context.viewer);
    if (state.loading || state.loadingMore || !state.hasMore) return;
    if (state.mode !== "all" && state.mode !== "range") return;

    await loadChunk(context, {
      mode: state.mode,
      targetDisplayPages: state.targetDisplayPages,
      existingPages: state.pages,
      rangeInput: state.rangeInput,
    });
  }

  async function goToSinglePage(displayPageIndex) {
    const context = getContext();
    if (!context.isPdf || !context.sessionId) return;
    const totalPageCount = resolveTotalPageCount(context, currentReading(context.viewer).totalPageCount);
    if (!Number.isInteger(displayPageIndex) || displayPageIndex < 0 || displayPageIndex >= totalPageCount) {
      return;
    }
    await loadSinglePdfPage(context, displayPageIndex, {
      openModalOnSuccess: false,
      showToastOnError: false,
    });
  }

  function jumpToPage(displayPageIndex) {
    const context = getContext();
    if (!context.isPdf || !context.sessionId) return;
    const totalPageCount = resolveTotalPageCount(context, currentReading(context.viewer).totalPageCount);
    if (!Number.isInteger(displayPageIndex) || displayPageIndex < 0 || displayPageIndex >= totalPageCount) {
      return;
    }
    onJumpToPage?.(displayPageIndex);
  }

  async function runPageOcr(displayPageIndex) {
    const context = getContext();
    if (!context.isPdf || !context.sessionId || typeof performOcr !== "function") return;
    const { viewer } = context;
    const state = currentReading(viewer);
    const target = state.pages.find((page) => page.displayPageIndex === displayPageIndex);
    if (!target || target.ocrLoading) return;

    const sequence = requestSequence;
    const updatePage = (patch) => {
      const latest = currentReading(viewer);
      const nextPages = latest.pages.map((page) =>
        page.displayPageIndex === displayPageIndex ? { ...page, ...patch } : page,
      );
      writeState(viewer, { ...latest, pages: nextPages });
      if (latest.mode === "current" && nextPages[0]) {
        viewer.bionicText = nextPages[0].text;
        viewer.bionicSource = { pageNumber: nextPages[0].pageNumber, method: nextPages[0].method };
      } else if (latest.mode === "all" || latest.mode === "range") {
        viewer.bionicText = nextPages.map((page) => page.text).filter(Boolean).join("\n\n");
        viewer.bionicSource = summarizeMultiPageSource(latest.mode, nextPages, latest.targetDisplayPages.length);
      }
    };

    updatePage({ ocrLoading: true, ocrError: "" });
    try {
      const recognized = await performOcr(
        context.sessionId,
        context.contentGeneration,
        target.physicalPageIndex,
        featureContext,
      );
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      const trimmed = typeof recognized === "string" ? recognized.trim() : "";
      if (trimmed) {
        viewer.documentTextContext = trimmed;
        viewer.documentTextPageIndex = target.physicalPageIndex;
        viewer.documentTextImageKey = "";
        updatePage({ text: trimmed, method: "ocr", ocrLoading: false, ocrError: "" });
      } else {
        updatePage({
          text: "",
          method: "empty",
          ocrLoading: false,
          ocrError: "Bu sayfada tanınabilir metin bulunamadı.",
        });
      }
    } catch (error) {
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      if (reportUnavailable?.(error)) {
        updatePage({ ocrLoading: false, ocrError: "" });
        return;
      }
      updatePage({
        ocrLoading: false,
        ocrError: "OCR başarısız: " + (error?.message ?? String(error)),
      });
    }
  }

  function cancelLoading() {
    invalidateRequests();
    const context = getContext();
    if (context?.viewer?.bionicReading) {
      writeState(context.viewer, {
        ...currentReading(context.viewer),
        loading: false,
        loadingMore: false,
      });
    }
  }

  function close() {
    invalidateRequests();
    const context = getContext();
    if (context?.viewer?.bionicReading) {
      writeState(context.viewer, {
        ...currentReading(context.viewer),
        loading: false,
        loadingMore: false,
      });
    }
    if (context?.ui) {
      if (typeof context.ui.closeModal === "function") {
        context.ui.closeModal("bionic");
      } else {
        context.ui.isBionicModalOpen = false;
      }
    }
  }

  function reconcileContext() {
    const context = getContext();
    const nextKey = contextKey(context);
    if (nextKey === lastContextKey) return;
    const hadPreviousContext = Boolean(lastContextKey);
    lastContextKey = nextKey;
    invalidateRequests();
    if (context?.viewer && "bionicReading" in context.viewer) {
      writeState(context.viewer, createInitialBionicReadingState());
    }
    if (hadPreviousContext && context?.ui) {
      if (typeof context.ui.closeModal === "function") {
        context.ui.closeModal("bionic");
      } else {
        context.ui.isBionicModalOpen = false;
      }
    }
  }

  function destroy() {
    invalidateRequests();
  }

  return Object.freeze({
    openBionicReading,
    setScope,
    applyPageRange,
    loadMorePages,
    goToSinglePage,
    jumpToPage,
    runPageOcr,
    cancelLoading,
    close,
    reconcileContext,
    destroy,
  });
}
