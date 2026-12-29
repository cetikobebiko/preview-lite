<script>
  import { getContext, onDestroy, untrack } from "svelte";
  import { confirm as confirmDialog } from "@tauri-apps/plugin-dialog";
  import {
    getPageAnnotations,
    addAnnotation,
    addAnnotationReply,
    addInkAnnotation,
    deleteAnnotation,
  } from "../pdfState.js";
  import { requireAsyncPromptCoordinator } from "../services/asyncPrompt.svelte.js";
  import { isSignatureLossDeclined } from "../services/signatureLossGuard.js";
  import {
    clampNormalizedPoint,
    clientPointToLayerNormalized,
    fixedBoxNormalizedRect,
    fixedSizeNormalizedRect,
    normalizedRectBetween,
    paddedNormalizedRectForPoints,
  } from "../utils/pdfGeometry.js";
  import {
    annotationDomKey,
    computeArrowheadGeometry,
    getStampPreviewText,
    isArrowAnnotation,
    partitionPageAnnotations,
  } from "../utils/annotationThreading.js";
  import AnnotationThreadPopover from "./AnnotationThreadPopover.svelte";
  import { DOCUMENT_SESSION_CONTEXT } from "../stores/documentSession.svelte.js";
  import { getDocumentPermissions } from "../services/documentPermissions.js";

  // Koordinat sözleşmesi: bu katmanın yerel kutusu sayfanın görüntü uzayıdır (page
  // /Rotate uygulanmış, viewer rotation kaldırılmış). Çizim, önizleme ve backend'e
  // giden/gelen dikdörtgenler bu uzayda sol-üst kökenli normalize [0..1] değerlerdir;
  // PDF user space'e dönüşüm job worker'da PDFium ile yapılır.
  let {
    sessionId = "",
    contentGeneration = 0,
    pageIndex = 0,
    // Üst kaba uygulanan CSS rotate() açısı (viewer rotation).
    rotation = 0,
    // Görüntü uzayında sayfa boyutu (pt); sabit boyutlu not/damga/metin için.
    pageWidth = 0,
    pageHeight = 0,
    activeTool = "pointer",
    activeColor = "#facc15",
    strokeWidth = 2,
    fillColor = "",
    opacity = 1,
    fontSize = 12,
    stampName = "Approved",
    arrowStyle = "ClosedArrow",
    author = "",
    canAnnotate = null,
    onsessionSnapshot,
  } = $props();

  const NOTE_SIZE_PT = 24;
  const FREETEXT_DEFAULT_WIDTH_PT = 180;
  const FREETEXT_DEFAULT_HEIGHT_PT = 48;
  const STAMP_DEFAULT_WIDTH_PT = 140;
  const STAMP_DEFAULT_HEIGHT_PT = 44;
  const HEX_COLOR_RE = /^#[0-9A-Fa-f]{6}$/;
  const AUTHOR_CTRL_RE = /[\u0000-\u001F\u007F]/;
  const VALID_STAMP_NAMES = new Set([
    "Approved",
    "Draft",
    "Confidential",
    "Reviewed",
    "Final",
    "NotApproved",
  ]);
  // Araç → backend açıklama tipi. Yalnız bu araçlar çizer; diğerleri (seçim, form tasarım
  // araçları) olayları geçirir.
  const ANNOT_TYPES = {
    highlight: "Highlight",
    underline: "Underline",
    strikeout: "StrikeOut",
    squiggly: "Squiggly",
    square: "Square",
    circle: "Circle",
    ink: "Ink",
    text: "Text",
    line: "Line",
    arrow: "Arrow",
    polygon: "Polygon",
    freetext: "FreeText",
    stamp: "Stamp",
  };
  const documentSession = getContext(DOCUMENT_SESSION_CONTEXT);
  const effectiveCanAnnotate = $derived(
    canAnnotate ?? getDocumentPermissions(documentSession?.active).annotate,
  );
  const drawing = $derived(effectiveCanAnnotate && Object.hasOwn(ANNOT_TYPES, activeTool));
  const MIN_DRAG_PX = 5;
  const POLYGON_CLOSE_RADIUS_PX = 10;
  const POLYGON_DUPLICATE_EPS_PX = 4;
  const POLYGON_MAX_VERTICES = 256;
  // Mürekkep: bu kadar normalize mesafeden yakın noktalar atlanır; backend sınırı 4096 nokta.
  const INK_MIN_STEP = 0.002;
  const INK_MAX_POINTS = 4096;

  const asyncPrompt = requireAsyncPromptCoordinator();

  let annotations = $state([]);
  let isDrawing = $state(false);
  let startPoint = $state(null);
  let endPoint = $state(null);
  let currentRect = $state(null);
  let inkPoints = $state([]);
  let polygonPoints = $state([]);
  let polygonHoverPoint = $state(null);

  // Tracks both `/NM` (if present and safe) and fallback 0-based `id` so selection
  // stays open when the first reply backfills `/NM` on a previously `/NM`-less parent.
  let selectedAnnotRef = $state(null);
  let popoverBusy = $state(false);
  let popoverError = $state("");

  let layerRef = $state();
  let destroyed = false;
  let loadSequence = 0;
  let lastSessionId = "";
  let lastPageIndex = -1;

  const partitioned = $derived(partitionPageAnnotations(annotations));
  const topLevelAnnotations = $derived(partitioned.topLevel);
  const repliesByParent = $derived(partitioned.repliesByParent);
  const duplicateNms = $derived(partitioned.duplicateNms);
  const selectedAnnotation = $derived.by(() => {
    if (!selectedAnnotRef) return null;
    if (selectedAnnotRef.nm && !duplicateNms.has(selectedAnnotRef.nm)) {
      const byNm = topLevelAnnotations.find((ann) => ann.nm === selectedAnnotRef.nm);
      if (byNm) return byNm;
    }
    return (
      topLevelAnnotations.find((ann) => String(ann.id ?? "") === selectedAnnotRef.id) ?? null
    );
  });
  const selectedReplies = $derived(
    selectedAnnotation ? repliesByParent.get(selectedAnnotation) ?? [] : [],
  );

  // Sync `/NM` into `selectedAnnotRef` once the backend backfills `/NM` on a parent.
  $effect(() => {
    const ann = selectedAnnotation;
    untrack(() => {
      if (!ann || !selectedAnnotRef) return;
      const resolvedNm =
        typeof ann.nm === "string" && ann.nm.length > 0 && !duplicateNms.has(ann.nm)
          ? ann.nm
          : null;
      const resolvedId = String(ann.id ?? "");
      if (selectedAnnotRef.nm !== resolvedNm || selectedAnnotRef.id !== resolvedId) {
        selectedAnnotRef = { nm: resolvedNm, id: resolvedId };
      }
    });
  });

  const previewWidth = $derived(
    layerRef?.offsetWidth > 0 ? layerRef.offsetWidth : pageWidth > 0 ? pageWidth : 600,
  );
  const previewHeight = $derived(
    layerRef?.offsetHeight > 0 ? layerRef.offsetHeight : pageHeight > 0 ? pageHeight : 800,
  );
  const arrowPreviewGeometry = $derived.by(() => {
    if (activeTool !== "arrow" || !isDrawing || !startPoint || !endPoint) return null;
    return computeArrowheadGeometry(
      startPoint.x * previewWidth,
      startPoint.y * previewHeight,
      endPoint.x * previewWidth,
      endPoint.y * previewHeight,
      clampStrokeWidth(strokeWidth),
    );
  });

  onDestroy(() => {
    destroyed = true;
    loadSequence += 1;
  });

  function snapshotIdentity() {
    return {
      sessionId,
      contentGeneration,
      pageIndex,
    };
  }

  function isSameIdentity(snapshot) {
    return (
      !destroyed &&
      snapshot.sessionId === sessionId &&
      snapshot.contentGeneration === contentGeneration &&
      snapshot.pageIndex === pageIndex
    );
  }

  function clampStrokeWidth(value) {
    const n = Number(value);
    if (!Number.isFinite(n)) return 2;
    return Math.min(24, Math.max(0.5, n));
  }

  function clampOpacity(value) {
    const n = Number(value);
    if (!Number.isFinite(n)) return 1;
    return Math.min(1, Math.max(0.05, n));
  }

  function clampFontSize(value) {
    const n = Number(value);
    if (!Number.isFinite(n)) return 12;
    return Math.min(72, Math.max(6, n));
  }

  function cleanAuthor(value) {
    if (typeof value !== "string") return undefined;
    const trimmed = value.trim();
    if (!trimmed || trimmed.length > 255 || AUTHOR_CTRL_RE.test(trimmed)) return undefined;
    return trimmed;
  }

  function cleanFillColor(value) {
    return typeof value === "string" && HEX_COLOR_RE.test(value) ? value : undefined;
  }

  function resetDrawingState(pointerId) {
    isDrawing = false;
    startPoint = null;
    endPoint = null;
    currentRect = null;
    inkPoints = [];
    polygonPoints = [];
    polygonHoverPoint = null;
    if (pointerId != null) {
      try {
        layerRef?.releasePointerCapture?.(pointerId);
      } catch {
        // Ignore if capture was already released.
      }
    }
  }

  $effect(() => {
    const tool = activeTool;
    untrack(() => {
      if (tool !== "polygon") {
        polygonPoints = [];
        polygonHoverPoint = null;
      }
      if (Object.hasOwn(ANNOT_TYPES, tool)) {
        selectedAnnotRef = null;
        popoverError = "";
      }
    });
  });

  $effect(() => {
    const request = { sessionId, contentGeneration, pageIndex };
    untrack(() => {
      if (!request.sessionId || request.pageIndex < 0) {
        loadSequence += 1;
        annotations = [];
        selectedAnnotRef = null;
        popoverError = "";
        resetDrawingState();
        lastSessionId = "";
        lastPageIndex = -1;
        return;
      }
      if (request.sessionId !== lastSessionId || request.pageIndex !== lastPageIndex) {
        annotations = [];
        selectedAnnotRef = null;
        popoverError = "";
        resetDrawingState();
        lastSessionId = request.sessionId;
        lastPageIndex = request.pageIndex;
      }
      void loadAnnotations(request);
    });
  });

  async function loadAnnotations(request = snapshotIdentity()) {
    const sequence = ++loadSequence;
    try {
      const result = await getPageAnnotations(
        request.sessionId,
        request.contentGeneration,
        request.pageIndex,
      );
      if (sequence === loadSequence && isSameIdentity(request)) {
        annotations = Array.isArray(result) ? result : [];
      }
    } catch (err) {
      if (sequence === loadSequence && isSameIdentity(request)) {
        console.error("Açıklamalar yüklenemedi", err);
      }
    }
  }

  function percentStyle(rect) {
    if (!rect) return "left: 0%; top: 0%; width: 0%; height: 0%;";
    return `left: ${rect.x * 100}%; top: ${rect.y * 100}%; width: ${rect.width * 100}%; height: ${rect.height * 100}%;`;
  }

  function localPoint(event) {
    return clientPointToLayerNormalized(event.clientX, event.clientY, {
      boundingRect: layerRef.getBoundingClientRect(),
      localWidth: layerRef.offsetWidth,
      localHeight: layerRef.offsetHeight,
      rotation,
    });
  }

  function pixelDistance(a, b) {
    return Math.hypot(
      (a.x - b.x) * (layerRef?.offsetWidth || 1),
      (a.y - b.y) * (layerRef?.offsetHeight || 1),
    );
  }

  async function commitPolygon(identity) {
    if (!effectiveCanAnnotate) return;
    const rawPoints = polygonPoints.slice();
    polygonPoints = [];
    polygonHoverPoint = null;
    if (rawPoints.length < 3 || !identity.sessionId) return;

    const normalizedRect = paddedNormalizedRectForPoints(rawPoints);
    if (!normalizedRect) return;

    const options = {
      points: rawPoints,
      strokeWidth: clampStrokeWidth(strokeWidth),
      opacity: clampOpacity(opacity),
    };
    const fill = cleanFillColor(fillColor);
    if (fill) options.fillColor = fill;
    const authorName = cleanAuthor(author);
    if (authorName) options.author = authorName;

    try {
      const sessionSnapshot = await addAnnotation(
        identity.sessionId,
        identity.contentGeneration,
        identity.pageIndex,
        "Polygon",
        normalizedRect,
        activeColor,
        null,
        options,
      );
      if (!destroyed && identity.sessionId === sessionId) {
        onsessionSnapshot?.(sessionSnapshot);
      }
    } catch (err) {
      if (!isSignatureLossDeclined(err)) console.error("Açıklama kaydedilemedi", err);
    }
  }

  function handleWindowKeydown(event) {
    if (activeTool === "polygon" && polygonPoints.length > 0) {
      if (event.key === "Escape") {
        event.preventDefault();
        polygonPoints = [];
        polygonHoverPoint = null;
      } else if (event.key === "Enter" && polygonPoints.length >= 3) {
        event.preventDefault();
        void commitPolygon(snapshotIdentity());
      }
    } else if (event.key === "Escape" && selectedAnnotRef) {
      selectedAnnotRef = null;
      popoverError = "";
    }
  }

  function handlePointerDown(e) {
    if (!drawing) return;
    if (e.button !== 0) return; // Sadece sol tık

    const rawPoint = localPoint(e);
    if (!rawPoint) return;

    if (activeTool === "polygon") {
      const point = clampNormalizedPoint(rawPoint);
      if (!point) return;

      if (polygonPoints.length >= 3 && pixelDistance(point, polygonPoints[0]) <= POLYGON_CLOSE_RADIUS_PX) {
        void commitPolygon(snapshotIdentity());
        return;
      }

      const last = polygonPoints[polygonPoints.length - 1];
      const isDuplicateClick = last && pixelDistance(point, last) <= POLYGON_DUPLICATE_EPS_PX;
      if (e.detail >= 2 && polygonPoints.length >= 3) {
        void commitPolygon(snapshotIdentity());
        return;
      }
      if (!isDuplicateClick && polygonPoints.length < POLYGON_MAX_VERTICES) {
        polygonPoints = [...polygonPoints, point];
      }
      polygonHoverPoint = point;
      return;
    }

    startPoint = rawPoint;
    endPoint = clampNormalizedPoint(rawPoint);
    isDrawing = true;
    currentRect = normalizedRectBetween(rawPoint, rawPoint);
    inkPoints = activeTool === "ink" ? [rawPoint] : [];
    layerRef.setPointerCapture?.(e.pointerId);
  }

  function handleDblClick() {
    if (activeTool === "polygon" && polygonPoints.length >= 3) {
      void commitPolygon(snapshotIdentity());
    }
  }

  function handlePointerMove(e) {
    if (!drawing) return;

    if (activeTool === "polygon") {
      if (polygonPoints.length > 0) {
        const pt = clampNormalizedPoint(localPoint(e));
        if (pt) polygonHoverPoint = pt;
      }
      return;
    }

    if (!isDrawing) return;

    const point = localPoint(e);
    if (!point) return;
    if (activeTool === "ink") {
      const last = inkPoints[inkPoints.length - 1];
      if (inkPoints.length < INK_MAX_POINTS && Math.hypot(point.x - last.x, point.y - last.y) >= INK_MIN_STEP) {
        inkPoints = [...inkPoints, point];
      }
      const xs = inkPoints.map((p) => p.x);
      const ys = inkPoints.map((p) => p.y);
      currentRect = normalizedRectBetween(
        { x: Math.min(...xs), y: Math.min(...ys) },
        { x: Math.max(...xs), y: Math.max(...ys) },
      );
      return;
    }
    endPoint = clampNormalizedPoint(point);
    currentRect = normalizedRectBetween(startPoint, point);
  }

  function handlePointerCancel(e) {
    if (!isDrawing) return;
    resetDrawingState(e?.pointerId);
  }

  async function finishInk(identity, color) {
    const strokes = [inkPoints.map(({ x, y }) => ({ x, y }))];
    const rect = currentRect;
    inkPoints = [];
    currentRect = null;
    startPoint = null;
    endPoint = null;
    if (strokes[0].length < 2 || !rect || !identity.sessionId) return;
    try {
      const sessionSnapshot = await addInkAnnotation(
        identity.sessionId,
        identity.contentGeneration,
        identity.pageIndex,
        { ...rect },
        color,
        strokes,
      );
      if (!destroyed && identity.sessionId === sessionId) {
        onsessionSnapshot?.(sessionSnapshot);
      }
    } catch (err) {
      if (!isSignatureLossDeclined(err)) console.error("Açıklama kaydedilemedi", err);
    }
  }

  async function finishLineOrArrow(identity, tool, color, dragStart, dragEnd) {
    startPoint = null;
    endPoint = null;
    currentRect = null;
    if (!identity.sessionId || !dragStart || !dragEnd) return;
    const p1 = clampNormalizedPoint(dragStart);
    const p2 = clampNormalizedPoint(dragEnd);
    if (!p1 || !p2) return;
    if (pixelDistance(p1, p2) < MIN_DRAG_PX) return;
    if (pageWidth > 0 && pageHeight > 0) {
      const lengthPt = Math.hypot((p2.x - p1.x) * pageWidth, (p2.y - p1.y) * pageHeight);
      if (lengthPt < 1.0) return;
    }
    const normalizedRect = paddedNormalizedRectForPoints([p1, p2]);
    if (!normalizedRect) return;

    const annotType = tool === "arrow" ? "Arrow" : "Line";
    const options = {
      points: [p1, p2],
      strokeWidth: clampStrokeWidth(strokeWidth),
      opacity: clampOpacity(opacity),
    };
    if (tool === "arrow") {
      options.lineEnding = arrowStyle === "OpenArrow" ? "OpenArrow" : "ClosedArrow";
    }
    const authorName = cleanAuthor(author);
    if (authorName) options.author = authorName;

    try {
      const sessionSnapshot = await addAnnotation(
        identity.sessionId,
        identity.contentGeneration,
        identity.pageIndex,
        annotType,
        normalizedRect,
        color,
        null,
        options,
      );
      if (!destroyed && identity.sessionId === sessionId) {
        onsessionSnapshot?.(sessionSnapshot);
      }
    } catch (err) {
      if (!isSignatureLossDeclined(err)) console.error("Açıklama kaydedilemedi", err);
    }
  }

  async function finishFreeText(identity, color, normalizedRect) {
    if (!normalizedRect || !identity.sessionId) return;
    const contents = await asyncPrompt.request({
      title: "Serbest Metin",
      label: "Metin içeriği",
      placeholder: "Metin yazın...",
    });
    if (!contents || !contents.trim() || !isSameIdentity(identity)) return;

    const options = {
      fontSize: clampFontSize(fontSize),
      opacity: clampOpacity(opacity),
    };
    const fill = cleanFillColor(fillColor);
    if (fill) options.fillColor = fill;
    const authorName = cleanAuthor(author);
    if (authorName) options.author = authorName;

    try {
      const sessionSnapshot = await addAnnotation(
        identity.sessionId,
        identity.contentGeneration,
        identity.pageIndex,
        "FreeText",
        normalizedRect,
        color,
        contents,
        options,
      );
      if (!destroyed && identity.sessionId === sessionId) {
        onsessionSnapshot?.(sessionSnapshot);
      }
    } catch (err) {
      if (!isSignatureLossDeclined(err)) console.error("Açıklama kaydedilemedi", err);
    }
  }

  async function finishStamp(identity, color, normalizedRect) {
    if (!normalizedRect || !identity.sessionId) return;
    const options = {
      stampName: VALID_STAMP_NAMES.has(stampName) ? stampName : "Approved",
      opacity: clampOpacity(opacity),
    };
    const authorName = cleanAuthor(author);
    if (authorName) options.author = authorName;

    try {
      const sessionSnapshot = await addAnnotation(
        identity.sessionId,
        identity.contentGeneration,
        identity.pageIndex,
        "Stamp",
        normalizedRect,
        color,
        null,
        options,
      );
      if (!destroyed && identity.sessionId === sessionId) {
        onsessionSnapshot?.(sessionSnapshot);
      }
    } catch (err) {
      if (!isSignatureLossDeclined(err)) console.error("Açıklama kaydedilemedi", err);
    }
  }

  async function handlePointerUp(e) {
    if (activeTool === "polygon") return;
    if (!isDrawing) return;
    const identity = snapshotIdentity();
    const tool = activeTool;
    const color = activeColor;
    const dragStart = startPoint;
    const dragEnd = endPoint;
    const dragRect = currentRect;

    isDrawing = false;
    if (e?.pointerId != null) {
      try {
        layerRef?.releasePointerCapture?.(e.pointerId);
      } catch {
        // Ignore if capture was already released.
      }
    }
    if (tool === "ink") {
      await finishInk(identity, color);
      return;
    }
    if (tool === "line" || tool === "arrow") {
      await finishLineOrArrow(identity, tool, color, dragStart, dragEnd);
      return;
    }

    const isDrag =
      dragRect &&
      dragRect.width * layerRef.offsetWidth > MIN_DRAG_PX &&
      dragRect.height * layerRef.offsetHeight > MIN_DRAG_PX;
    startPoint = null;
    endPoint = null;
    currentRect = null;

    if (tool === "freetext") {
      const boxRect = isDrag
        ? { ...dragRect }
        : dragStart
          ? fixedBoxNormalizedRect(
              dragStart,
              FREETEXT_DEFAULT_WIDTH_PT,
              FREETEXT_DEFAULT_HEIGHT_PT,
              pageWidth || 612,
              pageHeight || 792,
            )
          : null;
      await finishFreeText(identity, color, boxRect);
      return;
    }

    if (tool === "stamp") {
      const boxRect = isDrag
        ? { ...dragRect }
        : dragStart
          ? fixedBoxNormalizedRect(
              dragStart,
              STAMP_DEFAULT_WIDTH_PT,
              STAMP_DEFAULT_HEIGHT_PT,
              pageWidth || 612,
              pageHeight || 792,
            )
          : null;
      await finishStamp(identity, color, boxRect);
      return;
    }

    if (isDrag) {
      const normalizedRect = { ...dragRect };
      const annotType = ANNOT_TYPES[tool];
      if (!annotType || !identity.sessionId) return;

      let contents = null;
      if (annotType === "Text") {
        contents = await asyncPrompt.request({
          title: "Not Açıklaması",
          label: "Notunuz",
        });
        if (!contents || !isSameIdentity(identity)) {
          return;
        }
      }

      try {
        const sessionSnapshot = await addAnnotation(
          identity.sessionId,
          identity.contentGeneration,
          identity.pageIndex,
          annotType,
          normalizedRect,
          color,
          contents,
        );
        if (!destroyed && identity.sessionId === sessionId) {
          onsessionSnapshot?.(sessionSnapshot);
        }
      } catch (err) {
        if (!isSignatureLossDeclined(err)) console.error("Açıklama kaydedilemedi", err);
      }
    } else if (tool === "text") {
      if (!identity.sessionId || !dragStart) return;
      // Küçük tıklama ise sabit boyutlu not ekle
      const normalizedRect = fixedSizeNormalizedRect(
        dragStart,
        NOTE_SIZE_PT,
        pageWidth,
        pageHeight,
      );
      const contents = normalizedRect
        ? await asyncPrompt.request({
            title: "Not Açıklaması",
            label: "Notunuz",
          })
        : null;
      if (!contents || !isSameIdentity(identity)) return;
      try {
        const sessionSnapshot = await addAnnotation(
          identity.sessionId,
          identity.contentGeneration,
          identity.pageIndex,
          "Text",
          normalizedRect,
          color,
          contents,
        );
        if (!destroyed && identity.sessionId === sessionId) {
          onsessionSnapshot?.(sessionSnapshot);
        }
      } catch (err) {
        if (!isSignatureLossDeclined(err)) console.error("Açıklama kaydedilemedi", err);
      }
    }
  }

  async function handleAddReply({ parentAnnotId, contents, author: replyAuthor }) {
    if (!effectiveCanAnnotate) return false;
    const identity = snapshotIdentity();
    if (!identity.sessionId) return false;
    popoverBusy = true;
    popoverError = "";
    try {
      const sessionSnapshot = await addAnnotationReply(
        identity.sessionId,
        identity.contentGeneration,
        identity.pageIndex,
        parentAnnotId,
        contents,
        replyAuthor,
      );
      if (!destroyed && identity.sessionId === sessionId) {
        onsessionSnapshot?.(sessionSnapshot);
      }
      return true;
    } catch (err) {
      if (!isSignatureLossDeclined(err) && isSameIdentity(identity)) {
        popoverError = err?.message || "Yanıt eklenemedi.";
      }
      return false;
    } finally {
      if (!destroyed) popoverBusy = false;
    }
  }

  async function handleDeleteAnnotation({ annotId, isParent, replyCount }) {
    if (!effectiveCanAnnotate) return;
    const identity = snapshotIdentity();
    if (!identity.sessionId) return;
    const message =
      isParent && replyCount > 0
        ? `Bu açıklamayı ve bağlı ${replyCount} yanıtı silmek istediğinize emin misiniz?`
        : !isParent && replyCount > 0
          ? `Bu yanıtı ve bağlı ${replyCount} alt yanıtı silmek istediğinize emin misiniz?`
          : isParent
            ? "Bu açıklamayı silmek istediğinize emin misiniz?"
            : "Bu yanıtı silmek istediğinize emin misiniz?";
    const confirmed = await confirmDialog(message, {
      title: isParent ? "Açıklamayı Sil" : "Yanıtı Sil",
      kind: "warning",
    });
    if (!confirmed || !isSameIdentity(identity)) return;
    popoverBusy = true;
    popoverError = "";
    try {
      const sessionSnapshot = await deleteAnnotation(
        identity.sessionId,
        identity.contentGeneration,
        identity.pageIndex,
        annotId,
      );
      if (!destroyed && identity.sessionId === sessionId) {
        if (isParent) selectedAnnotRef = null;
        onsessionSnapshot?.(sessionSnapshot);
      }
    } catch (err) {
      if (!isSignatureLossDeclined(err) && isSameIdentity(identity)) {
        console.error(err);
        popoverError = err?.message || "Açıklama silinemedi.";
      }
    } finally {
      if (!destroyed) popoverBusy = false;
    }
  }
</script>

<svelte:window onkeydown={handleWindowKeydown} />

<div
  bind:this={layerRef}
  role="application"
  aria-label="PDF açıklama katmanı"
  class="annotation-layer {drawing ? 'drawing' : ''}"
  onpointerdown={handlePointerDown}
  onpointermove={handlePointerMove}
  onpointerup={handlePointerUp}
  onpointercancel={handlePointerCancel}
  ondblclick={handleDblClick}
>
  {#each topLevelAnnotations as ann, annIdx (annotationDomKey(ann, annIdx))}
    {@const replies = repliesByParent.get(ann) ?? []}
    {@const isSelected = selectedAnnotation === ann}
    {#if ann.normalized_rect}
      <button
        type="button"
        class="annot-item {ann.annot_type.toLowerCase()} {isSelected ? 'selected' : ''}"
        data-annot-subtype={isArrowAnnotation(ann) ? "arrow" : ann.annot_type.toLowerCase()}
        style="{percentStyle(ann.normalized_rect)} --annot-color: {ann.color}"
        title={ann.contents || ann.annot_type}
        onclick={(event) => {
          if (drawing) return;
          event.stopPropagation();
          selectedAnnotRef = isSelected
            ? null
            : {
                nm: typeof ann.nm === "string" && ann.nm.length > 0 && !duplicateNms.has(ann.nm) ? ann.nm : null,
                id: String(ann.id ?? ""),
              };
          popoverError = "";
        }}
      >
        {#if ann.annot_type === "Text"}
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
            <path stroke-linecap="round" stroke-linejoin="round" d="M8 10h.01M12 10h.01M16 10h.01M9 16H5a2 2 0 01-2-2V6a2 2 0 012-2h14a2 2 0 012 2v8a2 2 0 01-2 2h-5l-5 5v-5z"/>
          </svg>
        {/if}
        {#if replies.length > 0}
          <span class="reply-badge" aria-label="{replies.length} yanıt">{replies.length}</span>
        {/if}
      </button>
    {/if}
  {/each}

  {#if activeTool === "ink" && inkPoints.length > 1}
    <svg class="vector-preview ink-preview" viewBox="0 0 1 1" preserveAspectRatio="none" aria-hidden="true">
      <polyline
        points={inkPoints.map((p) => `${p.x},${p.y}`).join(" ")}
        fill="none"
        stroke={activeColor}
        stroke-width="2"
        vector-effect="non-scaling-stroke"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  {:else if activeTool === "line" && isDrawing && startPoint && endPoint}
    <svg class="vector-preview line-preview" viewBox="0 0 {previewWidth} {previewHeight}" aria-hidden="true">
      <line
        x1={startPoint.x * previewWidth}
        y1={startPoint.y * previewHeight}
        x2={endPoint.x * previewWidth}
        y2={endPoint.y * previewHeight}
        stroke={activeColor}
        stroke-width={clampStrokeWidth(strokeWidth)}
        stroke-linecap="round"
        opacity={clampOpacity(opacity)}
      />
    </svg>
  {:else if activeTool === "arrow" && isDrawing && startPoint && endPoint}
    <svg class="vector-preview arrow-preview" viewBox="0 0 {previewWidth} {previewHeight}" aria-hidden="true">
      {#if arrowPreviewGeometry}
        <line
          x1={startPoint.x * previewWidth}
          y1={startPoint.y * previewHeight}
          x2={arrowStyle === "OpenArrow" ? arrowPreviewGeometry.tip.x : arrowPreviewGeometry.base.x}
          y2={arrowStyle === "OpenArrow" ? arrowPreviewGeometry.tip.y : arrowPreviewGeometry.base.y}
          stroke={activeColor}
          stroke-width={clampStrokeWidth(strokeWidth)}
          stroke-linecap="round"
          opacity={clampOpacity(opacity)}
        />
        {#if arrowStyle === "OpenArrow"}
          <polyline
            points={`${arrowPreviewGeometry.leftWing.x},${arrowPreviewGeometry.leftWing.y} ${arrowPreviewGeometry.tip.x},${arrowPreviewGeometry.tip.y} ${arrowPreviewGeometry.rightWing.x},${arrowPreviewGeometry.rightWing.y}`}
            fill="none"
            stroke={activeColor}
            stroke-width={clampStrokeWidth(strokeWidth)}
            stroke-linecap="round"
            stroke-linejoin="round"
            opacity={clampOpacity(opacity)}
          />
        {:else}
          <polygon
            points={`${arrowPreviewGeometry.tip.x},${arrowPreviewGeometry.tip.y} ${arrowPreviewGeometry.leftWing.x},${arrowPreviewGeometry.leftWing.y} ${arrowPreviewGeometry.rightWing.x},${arrowPreviewGeometry.rightWing.y}`}
            fill={activeColor}
            opacity={clampOpacity(opacity)}
          />
        {/if}
      {:else}
        <line
          x1={startPoint.x * previewWidth}
          y1={startPoint.y * previewHeight}
          x2={endPoint.x * previewWidth}
          y2={endPoint.y * previewHeight}
          stroke={activeColor}
          stroke-width={clampStrokeWidth(strokeWidth)}
          stroke-linecap="round"
          opacity={clampOpacity(opacity)}
        />
      {/if}
    </svg>
  {:else if activeTool === "polygon" && polygonPoints.length > 0}
    {@const previewVertices = polygonHoverPoint ? [...polygonPoints, polygonHoverPoint] : polygonPoints}
    <svg class="vector-preview polygon-preview" viewBox="0 0 {previewWidth} {previewHeight}" aria-hidden="true">
      {#if cleanFillColor(fillColor) && previewVertices.length >= 3}
        <polygon
          points={previewVertices.map((p) => `${p.x * previewWidth},${p.y * previewHeight}`).join(" ")}
          fill={fillColor}
          opacity={clampOpacity(opacity) * 0.4}
        />
      {/if}
      <polyline
        points={polygonPoints.map((p) => `${p.x * previewWidth},${p.y * previewHeight}`).join(" ")}
        fill="none"
        stroke={activeColor}
        stroke-width={clampStrokeWidth(strokeWidth)}
        stroke-linejoin="round"
        stroke-linecap="round"
        opacity={clampOpacity(opacity)}
      />
      {#if polygonHoverPoint}
        {@const lastPt = polygonPoints[polygonPoints.length - 1]}
        <line
          x1={lastPt.x * previewWidth}
          y1={lastPt.y * previewHeight}
          x2={polygonHoverPoint.x * previewWidth}
          y2={polygonHoverPoint.y * previewHeight}
          stroke={activeColor}
          stroke-width={clampStrokeWidth(strokeWidth)}
          stroke-dasharray="4 4"
          opacity={clampOpacity(opacity)}
        />
      {/if}
      {#each polygonPoints as pt, idx (idx)}
        <circle
          cx={pt.x * previewWidth}
          cy={pt.y * previewHeight}
          r={idx === 0 && polygonPoints.length >= 3 ? 5 : 3.5}
          fill={idx === 0 && polygonPoints.length >= 3 ? "#16a34a" : "#ffffff"}
          stroke={activeColor}
          stroke-width="1.5"
        />
      {/each}
    </svg>
  {:else if currentRect && activeTool === "stamp"}
    <div
      class="annot-preview stamp"
      style="{percentStyle(currentRect)} --annot-color: {activeColor}; opacity: {clampOpacity(opacity)};"
    >
      <span class="stamp-preview-text">{getStampPreviewText(stampName)}</span>
    </div>
  {:else if currentRect && activeTool === "freetext"}
    <div
      class="annot-preview freetext"
      style="{percentStyle(currentRect)} --annot-color: {activeColor}; background-color: {cleanFillColor(fillColor) || 'rgba(255, 255, 255, 0.7)'}; opacity: {clampOpacity(opacity)};"
    >
      <span class="freetext-preview-text" style:font-size="{Math.min(20, clampFontSize(fontSize))}px">Aa</span>
    </div>
  {:else if currentRect && activeTool !== "ink"}
    <div
      class="annot-preview {activeTool}"
      style="{percentStyle(currentRect)} --annot-color: {activeColor}"
    ></div>
  {/if}

  {#if selectedAnnotation}
    <AnnotationThreadPopover
      annotation={selectedAnnotation}
      replies={selectedReplies}
      {duplicateNms}
      defaultAuthor={author}
      busy={popoverBusy}
      errorMessage={popoverError}
      onAddReply={effectiveCanAnnotate ? handleAddReply : null}
      onDeleteAnnotation={effectiveCanAnnotate ? handleDeleteAnnotation : null}
      onClose={() => {
        selectedAnnotRef = null;
        popoverError = "";
      }}
    />
  {/if}
</div>

<style>
  .annotation-layer {
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    height: 100%;
    z-index: 20;
    pointer-events: none; /* Pointer modunda alt katman tıklamalarına izin ver */
  }
  .annotation-layer.drawing {
    pointer-events: auto; /* Çizim modunda eventleri yakala */
    cursor: crosshair;
  }

  .annot-item {
    position: absolute;
    padding: 0;
    border: 0;
    background: transparent;
    pointer-events: auto; /* Annotation'lara tıklanabilsin (detay & yanıt) */
    cursor: pointer;
    transition: opacity 0.2s;
  }
  .annot-item:hover,
  .annot-item.selected {
    opacity: 0.85;
    outline: 2px dashed var(--primary, #2563eb);
  }

  .annot-item.highlight {
    background-color: var(--annot-color);
    opacity: 0.4;
    mix-blend-mode: multiply;
  }

  .annot-item.underline {
    border-bottom: 2px solid var(--annot-color);
  }

  .annot-item.text {
    background-color: var(--annot-color);
    border-radius: 50%;
    display: flex;
    align-items: center;
    justify-content: center;
    box-shadow: 0 2px 5px rgba(0, 0, 0, 0.3);
    opacity: 0.9;
  }
  .annot-item.text svg {
    width: 60%;
    height: 60%;
    color: #000;
  }

  .reply-badge {
    position: absolute;
    top: -8px;
    right: -8px;
    min-width: 16px;
    height: 16px;
    padding: 0 4px;
    border-radius: 999px;
    background: var(--primary, #2563eb);
    color: var(--primary-foreground, #ffffff);
    font-size: 10px;
    font-weight: 700;
    line-height: 16px;
    text-align: center;
    box-shadow: 0 1px 3px rgb(0 0 0 / 0.3);
    pointer-events: none;
  }

  .annot-preview {
    position: absolute;
    background-color: var(--annot-color);
    opacity: 0.3;
    pointer-events: none;
    border: 1px dashed var(--annot-color);
  }

  .annot-preview.underline {
    background: transparent;
    border: none;
    border-bottom: 2px solid var(--annot-color);
    opacity: 1.0;
  }

  /* PDFium draws these from their saved appearance; the overlay is only a hit target. */
  .annot-item.strikeout,
  .annot-item.squiggly,
  .annot-item.square,
  .annot-item.circle,
  .annot-item.ink,
  .annot-item.line,
  .annot-item.polygon,
  .annot-item.freetext,
  .annot-item.stamp {
    background: transparent;
  }

  .annot-preview.strikeout {
    background: linear-gradient(transparent calc(50% - 1px), var(--annot-color) calc(50% - 1px), var(--annot-color) calc(50% + 1px), transparent calc(50% + 1px));
    border: none;
    opacity: 1.0;
  }
  .annot-preview.squiggly {
    background: transparent;
    border: none;
    border-bottom: 2px dotted var(--annot-color);
    opacity: 1.0;
  }
  .annot-preview.square,
  .annot-preview.circle {
    background: transparent;
    border: 2px solid var(--annot-color);
    opacity: 1.0;
  }
  .annot-preview.circle {
    border-radius: 50%;
  }

  .annot-preview.freetext {
    display: flex;
    align-items: flex-start;
    justify-content: flex-start;
    padding: 2px 4px;
    box-sizing: border-box;
    border: 1.5px dashed var(--annot-color);
  }
  .freetext-preview-text {
    color: var(--annot-color);
    font-weight: 600;
    line-height: 1.2;
  }

  .annot-preview.stamp {
    display: flex;
    align-items: center;
    justify-content: center;
    box-sizing: border-box;
    border: 2px double var(--annot-color);
    border-radius: 6px;
    background: rgb(255 255 255 / 0.55);
  }
  .stamp-preview-text {
    color: var(--annot-color);
    font-size: 11px;
    font-weight: 800;
    letter-spacing: 0.08em;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    padding: 0 4px;
  }

  .vector-preview {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    pointer-events: none;
    overflow: visible;
  }
</style>
