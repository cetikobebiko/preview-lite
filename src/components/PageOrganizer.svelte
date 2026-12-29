<script>
  import { getContext, onMount, onDestroy, tick, untrack } from "svelte";
  import {
    cancelRenderRequest,
    renderThumbnail as renderThumbnailBackend,
  } from "../services/backend/viewer.js";
  import {
    RENDER_SESSION_CONTEXT,
    requireActiveRenderSession,
  } from "../services/renderSession.js";
  import {
    createRenderRequestCoordinator,
    isExpectedRenderCancellation,
    validateRenderResponse,
  } from "../utils/renderRequestCoordinator.js";
  import { findScrollRoot } from "../utils/scrollRoot.js";
  import RotateCcwIcon from "@lucide/svelte/icons/rotate-ccw";
  import RotateCwIcon from "@lucide/svelte/icons/rotate-cw";
  import Trash2Icon from "@lucide/svelte/icons/trash-2";
  import CopyPlusIcon from "@lucide/svelte/icons/copy-plus";
  import FilePlusIcon from "@lucide/svelte/icons/file-plus";
  import ChevronLeftIcon from "@lucide/svelte/icons/chevron-left";
  import ChevronRightIcon from "@lucide/svelte/icons/chevron-right";
  import XIcon from "@lucide/svelte/icons/x";
  import AppDialog from "./AppDialog.svelte";
  import { Button } from "$lib/components/ui/button";
  import { SvelteMap } from "svelte/reactivity";
  import { confirm as confirmDialog, open as openDialog } from "@tauri-apps/plugin-dialog";
  import { Input } from "$lib/components/ui/input";
  import { rotatePage, deletePages, reorderPages, importPages, insertBlankPage } from "../pdfState.js";
  import { getFeaturePresentation, getRuntimeFeatureContext } from "../featureRegistry.js";
  import { resolveBlankPageSize } from "../services/app/blankPageSize.js";
  import { getSessionPageCount } from "../services/backend/session.js";
  import { parsePageRanges } from "../utils/pageRanges.js";
  import { isSignatureLossDeclined } from "../services/signatureLossGuard.js";
  import { paintBufferToCanvas } from "../utils/canvasUtils.js";
  import {
    pageFailureMessage,
    pageFailureRegistry,
  } from "../services/pageFailureRegistry.svelte.js";
  import { pageMappingAfterDelete, pageMappingAfterImport, pageMappingAfterReorder } from "../services/app/pageIndexMapping.js";
  import { DOCUMENT_SESSION_CONTEXT } from "../stores/documentSession.svelte.js";
  import {
    getDocumentPermissions,
    isEncryptedSession,
    permissionDeniedReason,
  } from "../services/documentPermissions.js";
  import FeatureNotice from "./FeatureNotice.svelte";

  const LOAD_MARGIN = "200px";
  const RELEASE_MARGIN = "800px";

  let {
    sessionId = "",
    contentGeneration = 0,
    pageCount = 0,
    canAssemble = null,
    encrypted = null,
    onclose,
    onpageMutated,
    onorderSaved,
  } = $props();

  // Local overrides allow standalone callers/tests that do not immediately re-pass updated props
  // to stay in sync without mutating non-$bindable props directly.
  let localGenerationOverride = $state(null);
  let localPageCountOverride = $state(null);

  const activeGeneration = $derived(
    localGenerationOverride &&
      localGenerationOverride.sessionId === sessionId &&
      localGenerationOverride.baseGeneration === contentGeneration
      ? localGenerationOverride.generation
      : contentGeneration,
  );
  const activePageCount = $derived(
    localPageCountOverride &&
      localPageCountOverride.sessionId === sessionId &&
      localPageCountOverride.baseGeneration === contentGeneration
      ? localPageCountOverride.pageCount
      : pageCount,
  );

  let pages = $state([]); // { id, index, canvas, rotation, status, error, visible }
  let gridContainer = $state(null);
  // Copying pages works on physical positions, so it waits until a drag reorder is saved.
  const orderDirty = $derived(pages.some((page, position) => page.index !== position));
  // Blank-page buttons are only shown while the feature can actually run.
  const blankPagePresentation = getFeaturePresentation("page_insert_blank", getRuntimeFeatureContext());
  // Insert or replace with another PDF's pages: chosen file, its pages, and where they go.
  const IMPORT_SOURCE_PAGE_LIMIT = 10_000;
  let importFile = $state(null);
  let importPagesText = $state("");
  let importMode = $state("end"); // "start", "end", "after", "replace"
  let importAfter = $state(1);
  let replaceText = $state("");
  let importError = $state("");
  let draggedIndex = $state(null);
  let isSaving = $state(false);
  let isMounted = $state(false);
  let loadedIdentityKey = "";
  let loadGeneration = 0;
  let thumbnailGeneration = 0;
  const pageRequestIds = new SvelteMap();
  const pageCoordinators = new SvelteMap();
  const cardToPage = new Map();
  const pendingRenderQueue = [];
  let isPumpingQueue = false;
  let activePumpToken = 0;
  let loadObserver = null;
  let releaseObserver = null;
  const renderSession = getContext(RENDER_SESSION_CONTEXT);
  const documentSession = getContext(DOCUMENT_SESSION_CONTEXT);
  const sessionPermissions = $derived(getDocumentPermissions(documentSession?.active));
  const effectiveCanAssemble = $derived(canAssemble ?? sessionPermissions.assemble);
  const effectiveEncrypted = $derived(encrypted ?? isEncryptedSession(documentSession?.active));
  const mutationsDisabled = $derived(isSaving || !effectiveCanAssemble);

  function applyLocalSessionUpdate(sourceSessionId, baseGeneration, nextGeneration, nextPageCount) {
    if (Number.isSafeInteger(nextGeneration)) {
      localGenerationOverride = {
        sessionId: sourceSessionId,
        baseGeneration,
        generation: nextGeneration,
      };
    }
    if (Number.isSafeInteger(nextPageCount)) {
      localPageCountOverride = {
        sessionId: sourceSessionId,
        baseGeneration,
        pageCount: Math.max(0, nextPageCount),
      };
    }
  }

  function coordinatorFor(pageIndex) {
    if (!pageCoordinators.has(pageIndex)) {
      pageCoordinators.set(pageIndex, createRenderRequestCoordinator({
        scope: "organizer_thumbnail",
        cancel: (request, reason) => cancelRenderRequest({
          sessionId: request.sessionId,
          pageIndex: request.pageIndex,
          contentGeneration: request.contentGeneration,
          requestId: request.requestId,
          scope: request.scope,
        }, reason),
      }));
    }
    return pageCoordinators.get(pageIndex);
  }

  function destroyCoordinatorFor(pageIndex) {
    const existing = pageCoordinators.get(pageIndex);
    if (!existing) return;
    existing.destroy();
    pageCoordinators.delete(pageIndex);
  }

  function disconnectObservers() {
    loadObserver?.disconnect();
    loadObserver = null;
    releaseObserver?.disconnect();
    releaseObserver = null;
  }

  function removeFromRenderQueue(page) {
    const idx = pendingRenderQueue.indexOf(page);
    if (idx >= 0) pendingRenderQueue.splice(idx, 1);
  }

  function enqueuePageRender(page) {
    if (!page || !pages.includes(page)) return;
    if (page.status === "ready") return;
    if (!pendingRenderQueue.includes(page)) {
      pendingRenderQueue.push(page);
    }
    void pumpRenderQueue();
  }

  async function pumpRenderQueue() {
    if (isPumpingQueue) return;
    const token = activePumpToken;
    isPumpingQueue = true;
    try {
      while (pendingRenderQueue.length > 0 && token === activePumpToken) {
        const page = pendingRenderQueue.shift();
        if (!isMounted || !page || !pages.includes(page)) continue;
        if (typeof IntersectionObserver !== "undefined" && !page.visible) continue;
        if (page.status === "ready") continue;
        await renderThumbnail(page, sessionId, activeGeneration);
      }
    } finally {
      if (token === activePumpToken) {
        isPumpingQueue = false;
        if (isMounted && pendingRenderQueue.length > 0) {
          void pumpRenderQueue();
        }
      }
    }
  }

  function latestEntriesByTarget(entries) {
    const latest = new Map();
    for (const entry of entries) {
      if (entry?.target) latest.set(entry.target, entry);
    }
    return latest;
  }

  function setupObservers() {
    disconnectObservers();
    if (typeof IntersectionObserver === "undefined") {
      for (const page of pages) {
        page.visible = true;
        enqueuePageRender(page);
      }
      return;
    }

    const root = findScrollRoot(gridContainer);
    loadObserver = new IntersectionObserver((entries) => {
      for (const [target, entry] of latestEntriesByTarget(entries)) {
        const page = cardToPage.get(target);
        if (!page || !pages.includes(page)) continue;
        const intersecting = entry.isIntersecting === true;
        page.visible = intersecting;
        if (intersecting) {
          if (page.status === "idle") {
            enqueuePageRender(page);
          }
        } else {
          removeFromRenderQueue(page);
          if (page.status === "loading") {
            pageCoordinators.get(page.index)?.cancelActive("viewport_exit");
            updatePageStatus(page, "idle");
          }
        }
      }
    }, { root, rootMargin: LOAD_MARGIN });

    releaseObserver = new IntersectionObserver((entries) => {
      for (const [target, entry] of latestEntriesByTarget(entries)) {
        if (entry.isIntersecting === true) continue;
        const page = cardToPage.get(target);
        if (!page || !pages.includes(page)) continue;
        page.visible = false;
        removeFromRenderQueue(page);
        destroyCoordinatorFor(page.index);
        pageRequestIds.delete(page.index);
        releaseCanvasBackingStore(page.canvas);
        if (page.status !== "idle") {
          updatePageStatus(page, "idle");
        }
      }
    }, { root, rootMargin: RELEASE_MARGIN });

    for (const [element, page] of cardToPage) {
      if (pages.includes(page)) {
        loadObserver.observe(element);
        releaseObserver.observe(element);
      }
    }
  }

  function observeCard(page) {
    return (element) => {
      cardToPage.set(element, page);
      if (loadObserver && releaseObserver) {
        loadObserver.observe(element);
        releaseObserver.observe(element);
      }
      return () => {
        cardToPage.delete(element);
        removeFromRenderQueue(page);
        loadObserver?.unobserve(element);
        releaseObserver?.unobserve(element);
      };
    };
  }

  // Release a thumbnail canvas when its element is removed. The canvases live
  // inside the dialog's snippet, which tears down before onDestroy runs, so
  // their bound references are already null by then.
  function releaseOnRemoval(canvas) {
    return () => releaseCanvasBackingStore(canvas);
  }

  function releaseCanvasBackingStore(canvas) {
    if (!canvas) return;
    canvas.width = 0;
    canvas.height = 0;
  }

  function invalidatePageThumbnail(page) {
    removeFromRenderQueue(page);
    pageCoordinators.get(page.index)?.cancelActive("rerender");
    const requestId = ++thumbnailGeneration;
    pageRequestIds.set(page.index, requestId);
    releaseCanvasBackingStore(page.canvas);
    return requestId;
  }

  function invalidateAllThumbnails() {
    loadGeneration += 1;
    thumbnailGeneration += 1;
    activePumpToken += 1;
    isPumpingQueue = false;
    pendingRenderQueue.length = 0;
    disconnectObservers();
    pageRequestIds.clear();
    pages.forEach((page) => releaseCanvasBackingStore(page.canvas));
    pageCoordinators.forEach((coordinator) => coordinator.destroy());
    pageCoordinators.clear();
  }

  function isValidRgbaPayload(rendered) {
    const width = Number(rendered?.width);
    const height = Number(rendered?.height);
    const data = rendered?.data;
    const hasPixelData = Array.isArray(data) || ArrayBuffer.isView(data);
    const dataLength = Number(data?.length);
    const expectedLength = width * height * 4;

    return (
      hasPixelData &&
      Number.isInteger(width) &&
      Number.isInteger(height) &&
      width > 0 &&
      height > 0 &&
      Number.isSafeInteger(expectedLength) &&
      expectedLength > 0 &&
      Number.isInteger(dataLength) &&
      dataLength === expectedLength
    );
  }

  function requestIsCurrent(
    page,
    sourceSessionId,
    sourceContentGeneration,
    requestId,
    canvas,
  ) {
    return (
      isMounted &&
      sessionId === sourceSessionId &&
      activeGeneration === sourceContentGeneration &&
      pageRequestIds.get(page.index) === requestId &&
      pages.includes(page) &&
      page.canvas === canvas
    );
  }

  function updatePageStatus(page, status, error = "") {
    if (!pages.includes(page)) return;
    page.status = status;
    page.error = error;
    pages = [...pages];
  }

  async function renderThumbnail(
    page,
    sourceSessionId = sessionId,
    sourceContentGeneration = activeGeneration,
  ) {
    const requestId = ++thumbnailGeneration;
    pageRequestIds.set(page.index, requestId);
    const canvas = page.canvas;
    const coordinator = coordinatorFor(page.index);
    let requestSnapshot;

    const source = {
      sessionId: sourceSessionId,
      contentGeneration: sourceContentGeneration,
      pageIndex: page.index,
      surface: "thumbnail",
    };
    const blockedBy = pageFailureRegistry.failure(source);
    if (blockedBy) {
      // Not requested again: each repeat would kill the shared PDF worker.
      updatePageStatus(page, "error", pageFailureMessage(blockedBy, page.index));
      return false;
    }

    updatePageStatus(page, "loading");
    if (!canvas) {
      if (
        requestIsCurrent(
          page,
          sourceSessionId,
          sourceContentGeneration,
          requestId,
          canvas,
        )
      ) {
        updatePageStatus(page, "error", "Minyatür canvas'ı hazırlanamadı.");
      }
      return false;
    }

    try {
      const session = requireActiveRenderSession(
        renderSession,
        sourceSessionId,
        sourceContentGeneration,
      );
      const requestHandle = coordinator.begin({
        sessionId: session.sessionId,
        pageIndex: page.index,
        targetWidth: 180,
        contentGeneration: session.contentGeneration,
      });
      requestSnapshot = requestHandle.snapshot;
      const rendered = validateRenderResponse(
        await requestHandle.wait(renderThumbnailBackend(requestSnapshot)),
        requestSnapshot,
      );
      if (
        !requestIsCurrent(
          page,
          sourceSessionId,
          sourceContentGeneration,
          requestId,
          canvas,
        ) ||
        !coordinator.isCurrent(requestSnapshot)
      ) return false;

      if (!isValidRgbaPayload(rendered)) {
        releaseCanvasBackingStore(canvas);
        updatePageStatus(page, "error", "Geçersiz minyatür verisi.");
        return false;
      }

      paintBufferToCanvas(canvas, rendered);
      if (
        !requestIsCurrent(
          page,
          sourceSessionId,
          sourceContentGeneration,
          requestId,
          canvas,
        )
      ) {
        releaseCanvasBackingStore(canvas);
        return false;
      }

      updatePageStatus(page, "ready");
      return true;
    } catch (error) {
      const recorded = pageFailureRegistry.record(source, error);
      if (
        requestIsCurrent(
          page,
          sourceSessionId,
          sourceContentGeneration,
          requestId,
          canvas,
        ) &&
        !isExpectedRenderCancellation(error)
      ) {
        releaseCanvasBackingStore(canvas);
        updatePageStatus(
          page,
          "error",
          recorded
            ? pageFailureMessage(error.code, page.index)
            : error?.message || String(error) || "Minyatür yüklenemedi.",
        );
      }
      return false;
    } finally {
      if (requestSnapshot) coordinator.settle(requestSnapshot);
    }
  }

  onMount(() => {
    isMounted = true;
    loadedIdentityKey = `${sessionId}:${activeGeneration}`;
    void loadThumbnails();
  });

  onDestroy(() => {
    isMounted = false;
    invalidateAllThumbnails();
    cardToPage.clear();
  });

  async function loadThumbnails() {
    invalidateAllThumbnails();
    const currentLoadGeneration = loadGeneration;
    const sourceSessionId = sessionId;
    const sourceContentGeneration = activeGeneration;
    const sourcePageCount = activePageCount;
    pages = Array.from({ length: sourcePageCount }, (_, index) => ({
      id: `${sourceSessionId}:${sourceContentGeneration}:${index}`,
      index,
      canvas: null,
      rotation: 0,
      status: "idle",
      error: "",
      visible: false,
    }));
    await tick();
    if (
      !isMounted ||
      sessionId !== sourceSessionId ||
      activeGeneration !== sourceContentGeneration ||
      currentLoadGeneration !== loadGeneration
    ) {
      return;
    }

    setupObservers();
  }

  $effect(() => {
    const identityKey = `${sessionId}:${activeGeneration}`;
    untrack(() => {
      if (isMounted && identityKey !== loadedIdentityKey) {
        loadedIdentityKey = identityKey;
        void loadThumbnails();
      }
    });
  });

  function handleDragStart(e, index) {
    if (mutationsDisabled) return;
    draggedIndex = index;
    e.dataTransfer.effectAllowed = "move";
  }

  function handleDragOver(e, index) {
    if (mutationsDisabled) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
  }

  function handleDrop(e, index) {
    if (mutationsDisabled) return;
    e.preventDefault();
    if (draggedIndex !== null && draggedIndex !== index) {
      const newPages = [...pages];
      const [draggedItem] = newPages.splice(draggedIndex, 1);
      newPages.splice(index, 0, draggedItem);
      pages = newPages;
    }
    draggedIndex = null;
  }

  function movePage(index, delta) {
    if (mutationsDisabled) return;
    const targetIndex = index + delta;
    if (targetIndex < 0 || targetIndex >= pages.length) return;
    importError = "";
    const newPages = [...pages];
    const [movedItem] = newPages.splice(index, 1);
    newPages.splice(targetIndex, 0, movedItem);
    pages = newPages;
  }

  async function handleRotate(index, degrees) {
    if (mutationsDisabled) return;
    const page = pages[index];
    if (!page) return;

    const sourceSessionId = sessionId;
    const sourceContentGeneration = activeGeneration;
    const baseGeneration = contentGeneration;
    importError = "";
    invalidatePageThumbnail(page);
    updatePageStatus(page, "loading");
    isSaving = true;
    try {
      const sessionSnapshot = await rotatePage(
        sourceSessionId,
        sourceContentGeneration,
        page.index,
        degrees,
      );
      if (
        !isMounted ||
        sessionId !== sourceSessionId ||
        activeGeneration !== sourceContentGeneration ||
        !pages.includes(page)
      ) return;

      page.rotation = ((page.rotation + degrees) % 360 + 360) % 360;
      applyLocalSessionUpdate(
        sourceSessionId,
        baseGeneration,
        sessionSnapshot?.contentGeneration,
        null,
      );
      onpageMutated?.({ snapshot: sessionSnapshot });
    } catch (e) {
      if (
        isMounted &&
        sessionId === sourceSessionId &&
        activeGeneration === sourceContentGeneration &&
        pages.includes(page)
      ) {
        if (isSignatureLossDeclined(e)) {
          // Nothing changed; bring back the thumbnail the rotation released.
          void renderThumbnail(page, sourceSessionId, sourceContentGeneration);
          return;
        }
        releaseCanvasBackingStore(page.canvas);
        updatePageStatus(page, "error", e?.message || String(e));
        importError = "Döndürme hatası: " + (e?.message ?? String(e));
      }
    } finally {
      if (isMounted) isSaving = false;
    }
  }

  async function handleDelete(index) {
    if (mutationsDisabled) return;
    const page = pages[index];
    if (!page) return;

    const sourceSessionId = sessionId;
    const sourceContentGeneration = activeGeneration;
    const baseGeneration = contentGeneration;
    const targetPageIndex = page.index;

    const confirmed = await confirmDialog(
      "Bu sayfayı silmek istediğinizden emin misiniz?",
      { title: "Sayfayı Sil", kind: "warning" },
    );
    if (
      !confirmed ||
      !isMounted ||
      isSaving ||
      sessionId !== sourceSessionId ||
      activeGeneration !== sourceContentGeneration ||
      !pages.includes(page)
    ) return;

    importError = "";
    isSaving = true;
    invalidatePageThumbnail(page);
    updatePageStatus(page, "loading");
    try {
      const sessionSnapshot = await deletePages(
        sourceSessionId,
        sourceContentGeneration,
        [targetPageIndex],
      );
      if (
        !isMounted ||
        sessionId !== sourceSessionId ||
        activeGeneration !== sourceContentGeneration
      ) return;

      const currentIdx = pages.indexOf(page);
      releaseCanvasBackingStore(page.canvas);
      destroyCoordinatorFor(targetPageIndex);
      if (currentIdx >= 0) {
        pages.splice(currentIdx, 1);
        pages = [...pages];
      }
      applyLocalSessionUpdate(
        sourceSessionId,
        baseGeneration,
        sessionSnapshot?.contentGeneration,
        activePageCount - 1,
      );
      onpageMutated?.({ snapshot: sessionSnapshot, mapPageIndex: pageMappingAfterDelete([targetPageIndex]) });
    } catch (e) {
      if (
        isMounted &&
        sessionId === sourceSessionId &&
        activeGeneration === sourceContentGeneration &&
        pages.includes(page)
      ) {
        if (isSignatureLossDeclined(e)) {
          // Nothing changed; restore the thumbnail that was released before delete.
          void renderThumbnail(page, sourceSessionId, sourceContentGeneration);
          return;
        }
        void renderThumbnail(page, sourceSessionId, sourceContentGeneration);
        importError = "Silme hatası: " + (e?.message ?? String(e));
      }
    } finally {
      if (isMounted) isSaving = false;
    }
  }

  // Runs a page-adding mutation, then reloads the grid for the new page count.
  // `mappingFor(addedCount)` gives the old-to-new page index mapping.
  async function applyPageInsertion(mutate, mappingFor) {
    if (isSaving) return false;
    const sourceSessionId = sessionId;
    const sourceContentGeneration = activeGeneration;
    const baseGeneration = contentGeneration;
    const oldCount = activePageCount;
    isSaving = true;
    try {
      const sessionSnapshot = await mutate(sourceSessionId, sourceContentGeneration);
      if (
        !isMounted ||
        sessionId !== sourceSessionId ||
        activeGeneration !== sourceContentGeneration
      ) return false;

      const newCount = await getSessionPageCount(sessionSnapshot.id, sessionSnapshot.contentGeneration);
      if (
        !isMounted ||
        sessionId !== sourceSessionId ||
        activeGeneration !== sourceContentGeneration
      ) return false;

      applyLocalSessionUpdate(
        sourceSessionId,
        baseGeneration,
        sessionSnapshot.contentGeneration,
        newCount,
      );
      onpageMutated?.({ snapshot: sessionSnapshot, mapPageIndex: mappingFor(newCount - oldCount) });
      return true;
    } catch (e) {
      if (
        isMounted &&
        sessionId === sourceSessionId &&
        activeGeneration === sourceContentGeneration &&
        !isSignatureLossDeclined(e)
      ) {
        importError = e?.message ?? String(e);
      }
      return false;
    } finally {
      if (isMounted) isSaving = false;
    }
  }

  // Applies a page copy or another PDF's pages.
  function applyImport(request) {
    return applyPageInsertion(
      (sourceSessionId, sourceContentGeneration) => importPages(sourceSessionId, sourceContentGeneration, request),
      (added) => pageMappingAfterImport(request.atIndex, added + request.replaceCount, request.replaceCount),
    );
  }

  async function handleDuplicate(index) {
    const page = pages[index];
    if (!page || orderDirty || mutationsDisabled) return;
    importError = "";
    await applyImport({ sourcePages: [page.index], atIndex: page.index + 1, replaceCount: 0 });
  }

  // Inserts a blank page at `atIndex`, sized like the page at `neighborIndex` (see blankPageSize.js).
  async function handleInsertBlank(atIndex, neighborIndex) {
    if (orderDirty || mutationsDisabled || !blankPagePresentation.runnable) return;
    importError = "";
    await applyPageInsertion(
      async (sourceSessionId, sourceContentGeneration) => {
        const { width, height } = await resolveBlankPageSize(sourceSessionId, sourceContentGeneration, neighborIndex);
        return await insertBlankPage(sourceSessionId, sourceContentGeneration, atIndex, width, height);
      },
      () => pageMappingAfterImport(atIndex, 1, 0),
    );
  }

  async function chooseImportFile() {
    if (mutationsDisabled) return;
    const selected = await openDialog({ multiple: false, filters: [{ name: "PDF", extensions: ["pdf"] }] });
    if (!isMounted) return;
    const path = Array.isArray(selected) ? selected[0] : selected;
    if (!path) return;
    importFile = path;
    importError = "";
  }

  // Source pages in typed order (repeats allowed); empty text means every page.
  function importSourcePages() {
    if (!importPagesText.trim()) return { ok: true, pages: [] };
    const parsed = parsePageRanges(importPagesText, IMPORT_SOURCE_PAGE_LIMIT, { mode: "ranges" });
    if (!parsed.ok) return parsed;
    const list = [];
    for (const [start, end] of parsed.ranges) for (let page = start; page <= end; page += 1) list.push(page);
    return list.length > IMPORT_SOURCE_PAGE_LIMIT
      ? { ok: false, error: `En fazla ${IMPORT_SOURCE_PAGE_LIMIT} sayfa eklenebilir.` }
      : { ok: true, pages: list };
  }

  function importTarget() {
    if (importMode === "start") return { ok: true, atIndex: 0, replaceCount: 0 };
    if (importMode === "end") return { ok: true, atIndex: activePageCount, replaceCount: 0 };
    if (importMode === "after") {
      const after = Number(importAfter);
      return Number.isInteger(after) && after >= 1 && after <= activePageCount
        ? { ok: true, atIndex: after, replaceCount: 0 }
        : { ok: false, error: `Sayfa numarası 1-${activePageCount} arasında olmalı.` };
    }
    const parsed = parsePageRanges(replaceText, activePageCount, { mode: "ranges" });
    if (!parsed.ok) return parsed;
    if (parsed.ranges.length !== 1) return { ok: false, error: "Değiştirilecek sayfaları tek bir aralık olarak yazın (ör. 2-4)." };
    const [[start, end]] = parsed.ranges;
    return { ok: true, atIndex: start, replaceCount: end - start + 1 };
  }

  async function runImport() {
    if (mutationsDisabled) return;
    importError = "";
    const sourceSessionId = sessionId;
    const sourceContentGeneration = activeGeneration;
    const source = importSourcePages();
    const target = importTarget();
    const failure = [source, target].find((result) => !result.ok);
    if (failure) {
      importError = failure.error;
      return;
    }
    if (target.replaceCount > 0) {
      const confirmed = await confirmDialog(
        `${target.atIndex + 1}-${target.atIndex + target.replaceCount}. sayfalar seçilen PDF'in sayfalarıyla değiştirilecek.`,
        { title: "Sayfaları Değiştir", kind: "warning" },
      );
      if (
        !confirmed ||
        !isMounted ||
        isSaving ||
        sessionId !== sourceSessionId ||
        activeGeneration !== sourceContentGeneration
      ) return;
    }
    const done = await applyImport({
      sourcePath: importFile,
      sourcePages: source.pages,
      atIndex: target.atIndex,
      replaceCount: target.replaceCount,
    });
    if (done && isMounted) {
      importFile = null;
      importPagesText = "";
      replaceText = "";
    }
  }

  async function handleSaveOrder() {
    if (mutationsDisabled) return;
    const sourceSessionId = sessionId;
    const sourceContentGeneration = activeGeneration;
    const baseGeneration = contentGeneration;
    const newOrder = pages.map(p => p.index);
    importError = "";
    isSaving = true;
    try {
      const sessionSnapshot = await reorderPages(
        sourceSessionId,
        sourceContentGeneration,
        newOrder,
      );
      if (
        !isMounted ||
        sessionId !== sourceSessionId ||
        activeGeneration !== sourceContentGeneration
      ) return;

      applyLocalSessionUpdate(
        sourceSessionId,
        baseGeneration,
        sessionSnapshot?.contentGeneration,
        null,
      );
      onorderSaved?.({ snapshot: sessionSnapshot, mapPageIndex: pageMappingAfterReorder(newOrder) });
    } catch(e) {
      if (
        isMounted &&
        sessionId === sourceSessionId &&
        activeGeneration === sourceContentGeneration &&
        !isSignatureLossDeclined(e)
      ) {
        importError = "Sıralama kaydedilemedi: " + (e?.message ?? String(e));
      }
    } finally {
      if (isMounted) isSaving = false;
    }
  }
</script>

<AppDialog
  title="Sayfa Düzenleyici (Organizer)"
  description="Sıralamak için sayfaları sürükleyin veya taşıma düğmelerini kullanın."
  size="xl"
  class="h-[85vh] sm:max-w-[min(1100px,92vw)]"
  bodyClass="pt-1"
  dismissible={!isSaving}
  onclose={() => onclose?.()}
>
  <FeatureNotice featureId="page_manipulation" compact />

  {#if !effectiveCanAssemble}
    <p class="mb-2 rounded-md bg-warning px-3 py-2 text-xs text-warning-foreground" role="status">
      {permissionDeniedReason("assemble")}
    </p>
  {/if}
  {#if effectiveEncrypted}
    <p class="mb-2 rounded-md bg-muted px-3 py-2 text-xs text-muted-foreground" role="note">
      {permissionDeniedReason("extractPages")}
    </p>
  {/if}

  <div class="mb-2 grid gap-2 text-xs">
    <div class="flex flex-wrap items-center gap-2">
      <Button variant="outline" size="sm" onclick={chooseImportFile} disabled={mutationsDisabled || orderDirty}>Dosyadan sayfa ekle / değiştir…</Button>
      {#if blankPagePresentation.runnable && pages.length > 0}
        <Button variant="outline" size="sm" onclick={() => handleInsertBlank(0, 0)} disabled={mutationsDisabled || orderDirty} title="İlk sayfanın boyutunda boş sayfa ekler">
          <FilePlusIcon class="size-3.5" />Başa boş sayfa ekle
        </Button>
      {/if}
      {#if orderDirty}<span class="text-muted-foreground">Sayfa eklemek ve çoğaltmak için önce sıralamayı kaydedin.</span>{/if}
    </div>
    {#if importFile}
      <div class="flex flex-wrap items-end gap-2 rounded-md border bg-card p-2">
        <span class="max-w-[16rem] truncate self-center font-medium" title={importFile}>{importFile.split(/[\\/]/).pop()}</span>
        <label class="grid gap-1">
          <span class="text-[11px] text-muted-foreground">Kaynak sayfalar</span>
          <Input class="h-8 w-32" type="text" placeholder="Tümü" bind:value={importPagesText} disabled={isSaving} />
        </label>
        <label class="grid gap-1">
          <span class="text-[11px] text-muted-foreground">Konum</span>
          <select class="h-8 rounded-md border border-input bg-background px-2 text-xs" bind:value={importMode} disabled={isSaving}>
            <option value="start">Başa ekle</option>
            <option value="end">Sona ekle</option>
            <option value="after">Şu sayfadan sonra ekle</option>
            <option value="replace">Şu sayfaları değiştir</option>
          </select>
        </label>
        {#if importMode === "after"}
          <Input class="h-8 w-20" type="number" min="1" max={activePageCount} aria-label="Eklenecek konumdaki sayfa" bind:value={importAfter} disabled={isSaving} />
        {:else if importMode === "replace"}
          <Input class="h-8 w-24" type="text" placeholder="ör. 2-4" aria-label="Değiştirilecek sayfalar" bind:value={replaceText} disabled={isSaving} />
        {/if}
        <Button size="sm" onclick={runImport} disabled={isSaving}>Uygula</Button>
        <Button variant="ghost" size="sm" onclick={() => { importFile = null; importError = ""; }} disabled={isSaving}>Vazgeç</Button>
      </div>
    {/if}
    {#if importError}
      <div class="flex items-start justify-between gap-2 rounded-md bg-destructive/10 px-3 py-2 text-destructive" role="alert">
        <p class="min-w-0 flex-1">{importError}</p>
        <button
          type="button"
          class="inline-flex size-5 shrink-0 items-center justify-center rounded text-destructive/80 hover:bg-destructive/15 hover:text-destructive"
          aria-label="Hata bildirimini kapat"
          onclick={() => (importError = "")}
        ><XIcon class="size-3.5" /></button>
      </div>
    {/if}
  </div>

  <div class="grid-container" role="list" bind:this={gridContainer}>
    {#each pages as page, i (page.id)}
      <div
        class="page-card"
        role="listitem"
        {@attach observeCard(page)}
        draggable={!mutationsDisabled}
        ondragstart={(e) => handleDragStart(e, i)}
        ondragover={(e) => handleDragOver(e, i)}
        ondrop={(e) => handleDrop(e, i)}
        ondragend={() => draggedIndex = null}
        class:dragging={draggedIndex === i}
      >
        <div class="thumbnail-frame">
          <canvas
            bind:this={page.canvas}
            {@attach releaseOnRemoval}
            class:hidden={page.status !== "ready"}
            aria-label="Sayfa {page.index + 1} minyatürü"
          ></canvas>
          {#if page.status !== "ready"}
            <div class="thumbnail-placeholder" class:error={page.status === "error"} title={page.error || undefined}>
              <span>{page.status === "error" ? "Önizleme yüklenemedi" : "Yükleniyor…"}</span>
            </div>
          {/if}
        </div>

        <div class="card-footer">
          <span class="card-number">{i + 1}</span>
          <div class="card-actions">
            <button type="button" class="icon-btn" onclick={() => movePage(i, -1)} disabled={mutationsDisabled || i === 0} title="Önceye Taşı" aria-label="Sayfa {i + 1} önceye taşı"><ChevronLeftIcon class="size-3.5" /></button>
            <button type="button" class="icon-btn" onclick={() => movePage(i, 1)} disabled={mutationsDisabled || i === pages.length - 1} title="Sonraya Taşı" aria-label="Sayfa {i + 1} sonraya taşı"><ChevronRightIcon class="size-3.5" /></button>
            <button type="button" class="icon-btn" onclick={() => handleRotate(i, -90)} disabled={mutationsDisabled} title="Sola Döndür" aria-label="Sola Döndür"><RotateCcwIcon class="size-3.5" /></button>
            <button type="button" class="icon-btn" onclick={() => handleRotate(i, 90)} disabled={mutationsDisabled} title="Sağa Döndür" aria-label="Sağa Döndür"><RotateCwIcon class="size-3.5" /></button>
            <button type="button" class="icon-btn" onclick={() => handleDuplicate(i)} disabled={mutationsDisabled || orderDirty} title="Sayfayı Çoğalt" aria-label="Sayfayı Çoğalt"><CopyPlusIcon class="size-3.5" /></button>
            {#if blankPagePresentation.runnable}
              <button type="button" class="icon-btn" onclick={() => handleInsertBlank(page.index + 1, page.index)} disabled={mutationsDisabled || orderDirty} title="Sonrasına boş sayfa ekle" aria-label="Sayfa {i + 1} sonrasına boş sayfa ekle"><FilePlusIcon class="size-3.5" /></button>
            {/if}
            <button type="button" class="icon-btn delete-btn" onclick={() => handleDelete(i)} disabled={mutationsDisabled} title="Sayfayı Sil" aria-label="Sayfayı Sil"><Trash2Icon class="size-3.5" /></button>
          </div>
        </div>
      </div>
    {/each}
  </div>

  {#snippet footer()}
    <Button variant="outline" size="sm" onclick={() => onclose?.()} disabled={isSaving}>Kapat</Button>
    <Button size="sm" onclick={handleSaveOrder} disabled={mutationsDisabled}>
      {isSaving ? 'Kaydediliyor...' : 'Sıralamayı Kaydet'}
    </Button>
  {/snippet}
</AppDialog>

<style>
  .grid-container {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(150px, 1fr));
    gap: 16px;
    padding: 4px 2px;
  }

  .page-card {
    position: relative;
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    padding: 10px 10px 8px;
    border-radius: var(--radius);
    cursor: grab;
    transition: background-color 0.1s;
  }

  .page-card:hover {
    background: var(--muted);
  }

  .page-card:active {
    cursor: grabbing;
  }

  .dragging {
    opacity: 0.4;
  }

  .thumbnail-frame {
    position: relative;
    width: 100%;
    height: 180px;
    display: flex;
    align-items: center;
    justify-content: center;
  }

  .thumbnail-frame canvas {
    max-width: 100%;
    max-height: 180px;
    object-fit: contain;
    background: #ffffff;
    box-shadow: 0 0 0 1px rgb(0 0 0 / 0.1), 0 1px 3px rgb(0 0 0 / 0.12);
  }

  .thumbnail-frame canvas.hidden {
    visibility: hidden;
  }

  .thumbnail-placeholder {
    position: absolute;
    inset: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    border-radius: calc(var(--radius) * 0.6);
    background: var(--muted);
    color: var(--muted-foreground);
    font-size: 10px;
    text-align: center;
  }

  .thumbnail-placeholder.error {
    color: var(--destructive);
    background: color-mix(in srgb, var(--destructive) 8%, transparent);
  }

  .card-footer {
    display: flex;
    align-items: center;
    justify-content: space-between;
    width: 100%;
    min-height: 26px;
  }

  .card-number {
    min-width: 20px;
    padding: 0 6px;
    border-radius: 999px;
    color: var(--muted-foreground);
    font-size: 11px;
    line-height: 18px;
    text-align: center;
    font-variant-numeric: tabular-nums;
  }

  .card-actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: 2px;
    opacity: 0;
    transition: opacity 0.1s;
  }

  .page-card:hover .card-actions,
  .page-card:focus-within .card-actions {
    opacity: 1;
  }

  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    border-radius: calc(var(--radius) * 0.8);
    color: var(--muted-foreground);
    cursor: pointer;
  }

  .icon-btn:hover:not(:disabled) {
    background: var(--accent);
    color: var(--foreground);
  }

  .icon-btn:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }

  .delete-btn:hover:not(:disabled) {
    background: color-mix(in srgb, var(--destructive) 12%, transparent);
    color: var(--destructive);
  }
</style>
