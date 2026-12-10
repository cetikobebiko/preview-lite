<script>
  import { onDestroy, untrack } from "svelte";
  import { confirm as confirmDialog } from "@tauri-apps/plugin-dialog";
  import { getPageAnnotations, addAnnotation, addInkAnnotation, deleteAnnotation } from "../pdfState.js";
  import { requireAsyncPromptCoordinator } from "../services/asyncPrompt.svelte.js";
  import { isSignatureLossDeclined } from "../services/signatureLossGuard.js";
  import {
    clientPointToLayerNormalized,
    fixedSizeNormalizedRect,
    normalizedRectBetween,
  } from "../utils/pdfGeometry.js";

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
    // Görüntü uzayında sayfa boyutu (pt); yalnız sabit boyutlu not için.
    pageWidth = 0,
    pageHeight = 0,
    activeTool = "pointer",
    activeColor = "#facc15",
    onsessionSnapshot,
  } = $props();

  const NOTE_SIZE_PT = 24;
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
  };
  const drawing = $derived(Object.hasOwn(ANNOT_TYPES, activeTool));
  const MIN_DRAG_PX = 5;
  // Mürekkep: bu kadar normalize mesafeden yakın noktalar atlanır; backend sınırı 4096 nokta.
  const INK_MIN_STEP = 0.002;
  const INK_MAX_POINTS = 4096;

  const asyncPrompt = requireAsyncPromptCoordinator();

  let annotations = $state([]);
  let isDrawing = $state(false);
  let startPoint = $state(null);
  let currentRect = $state(null);
  let inkPoints = $state([]);

  let layerRef = $state();
  let destroyed = false;
  let loadSequence = 0;
  let lastSessionId = "";
  let lastPageIndex = -1;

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

  function resetDrawingState(pointerId) {
    isDrawing = false;
    startPoint = null;
    currentRect = null;
    inkPoints = [];
    if (pointerId != null) {
      try {
        layerRef?.releasePointerCapture?.(pointerId);
      } catch {
        // Ignore if capture was already released.
      }
    }
  }

  $effect(() => {
    const request = { sessionId, contentGeneration, pageIndex };
    untrack(() => {
      if (!request.sessionId || request.pageIndex < 0) {
        loadSequence += 1;
        annotations = [];
        lastSessionId = "";
        lastPageIndex = -1;
        return;
      }
      if (request.sessionId !== lastSessionId || request.pageIndex !== lastPageIndex) {
        annotations = [];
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

  function handlePointerDown(e) {
    if (!drawing) return;
    if (e.button !== 0) return; // Sadece sol tık

    const point = localPoint(e);
    if (!point) return;
    startPoint = point;
    isDrawing = true;
    currentRect = normalizedRectBetween(point, point);
    inkPoints = activeTool === "ink" ? [point] : [];
    layerRef.setPointerCapture?.(e.pointerId);
  }

  function handlePointerMove(e) {
    if (!isDrawing || !drawing) return;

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

  async function handlePointerUp(e) {
    if (!isDrawing) return;
    const identity = snapshotIdentity();
    const tool = activeTool;
    const color = activeColor;
    const dragStart = startPoint;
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

    const isDrag =
      dragRect &&
      dragRect.width * layerRef.offsetWidth > MIN_DRAG_PX &&
      dragRect.height * layerRef.offsetHeight > MIN_DRAG_PX;
    startPoint = null;

    if (isDrag) {
      const normalizedRect = { ...dragRect };
      const annotType = ANNOT_TYPES[tool];
      currentRect = null;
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
      currentRect = null;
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
    } else {
      currentRect = null;
    }
  }

  async function removeAnnotation(id) {
    const identity = snapshotIdentity();
    if (!identity.sessionId) return;
    const confirmed = await confirmDialog(
      "Bu açıklamayı silmek istediğinize emin misiniz?",
      { title: "Açıklamayı Sil", kind: "warning" },
    );
    if (!confirmed || !isSameIdentity(identity)) return;
    try {
      const sessionSnapshot = await deleteAnnotation(
        identity.sessionId,
        identity.contentGeneration,
        identity.pageIndex,
        id,
      );
      if (!destroyed && identity.sessionId === sessionId) {
        onsessionSnapshot?.(sessionSnapshot);
      }
    } catch (e) {
      if (!isSignatureLossDeclined(e)) console.error(e);
    }
  }

</script>

<div 
  bind:this={layerRef}
  role="application"
  aria-label="PDF açıklama katmanı"
  class="annotation-layer {drawing ? 'drawing' : ''}"
  onpointerdown={handlePointerDown}
  onpointermove={handlePointerMove}
  onpointerup={handlePointerUp}
  onpointercancel={handlePointerCancel}
>
  {#each annotations as ann (ann.id)}
    <button
      type="button"
      class="annot-item {ann.annot_type.toLowerCase()}"
      style="{percentStyle(ann.normalized_rect)} --annot-color: {ann.color}"
      title={ann.contents || ann.annot_type}
      onclick={(event) => {
        event.stopPropagation();
        void removeAnnotation(ann.id);
      }}
    >
      {#if ann.annot_type === 'Text'}
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
           <path stroke-linecap="round" stroke-linejoin="round" d="M8 10h.01M12 10h.01M16 10h.01M9 16H5a2 2 0 01-2-2V6a2 2 0 012-2h14a2 2 0 012 2v8a2 2 0 01-2 2h-5l-5 5v-5z"/>
        </svg>
      {/if}
    </button>
  {/each}

  {#if activeTool === "ink" && inkPoints.length > 1}
    <svg class="ink-preview" viewBox="0 0 1 1" preserveAspectRatio="none" aria-hidden="true">
      <polyline points={inkPoints.map((p) => `${p.x},${p.y}`).join(" ")} fill="none" stroke={activeColor} stroke-width="2" vector-effect="non-scaling-stroke" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  {:else if currentRect && activeTool !== "ink"}
    <div 
      class="annot-preview {activeTool}"
      style="{percentStyle(currentRect)} --annot-color: {activeColor}"
    ></div>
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
    pointer-events: auto; /* Annotation'lara tıklanabilsin (silmek için) */
    cursor: pointer;
    transition: opacity 0.2s;
  }
  .annot-item:hover {
    opacity: 0.7;
    outline: 2px dashed #ef4444;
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
    box-shadow: 0 2px 5px rgba(0,0,0,0.3);
    opacity: 0.9;
  }
  .annot-item.text svg {
    width: 60%;
    height: 60%;
    color: #000;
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
  .annot-item.ink {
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

  .ink-preview {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    pointer-events: none;
    overflow: visible;
  }
</style>
