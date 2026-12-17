<script>
  import { getContext, onDestroy } from "svelte";
  import { cancelRenderRequest, renderThumbnail } from "../services/backend/viewer.js";
  import { RENDER_SESSION_CONTEXT, requireActiveRenderSession } from "../services/renderSession.js";
  import { paintBufferToCanvas } from "../utils/canvasUtils.js";
  import {
    createRenderRequestCoordinator,
    isExpectedRenderCancellation,
    validateRenderResponse,
  } from "../utils/renderRequestCoordinator.js";

  // The page as it displays (its /Rotate and effective box), with the boxes drawn over it.
  // Box rectangles are normalized [x, y, width, height] in that displayed frame (top-left
  // origin); they may reach outside [0, 1] when a box is larger than the displayed page.
  let {
    sessionId = "",
    contentGeneration = 0,
    pageIndex = 0,
    boxes = {},
    proposed = null,
    highlight = "crop",
    drawEnabled = false,
    ondraw = null,
  } = $props();

  const COLORS = { media: "#6b7280", crop: "#111827", bleed: "#dc2626", trim: "#2563eb", art: "#16a34a" };
  const KINDS = ["media", "crop", "bleed", "trim", "art"];
  const TARGET_WIDTH = 360;

  const renderSession = getContext(RENDER_SESSION_CONTEXT);
  const coordinator = createRenderRequestCoordinator({
    scope: "organizer_thumbnail",
    cancel: (request, reason) => cancelRenderRequest({
      sessionId: request.sessionId,
      pageIndex: request.pageIndex,
      contentGeneration: request.contentGeneration,
      requestId: request.requestId,
      scope: request.scope,
    }, reason),
  });

  let canvas = $state();
  let surface = $state();
  let status = $state("loading");
  let dragStart = $state(null);
  let dragRect = $state(null);

  $effect(() => {
    const request = { sessionId, contentGeneration, pageIndex };
    if (!canvas || !request.sessionId) return;
    let cancelled = false;
    status = "loading";
    (async () => {
      try {
        const session = requireActiveRenderSession(renderSession, request.sessionId, request.contentGeneration);
        const handle = coordinator.begin({
          sessionId: session.sessionId,
          pageIndex: request.pageIndex,
          targetWidth: TARGET_WIDTH,
          contentGeneration: session.contentGeneration,
        });
        const rendered = validateRenderResponse(await handle.wait(renderThumbnail(handle.snapshot)), handle.snapshot);
        if (cancelled || !coordinator.isCurrent(handle.snapshot)) return;
        paintBufferToCanvas(canvas, rendered);
        status = "ready";
      } catch (error) {
        if (!cancelled && !isExpectedRenderCancellation(error)) status = "error";
      }
    })();
    return () => { cancelled = true; };
  });

  onDestroy(() => coordinator.destroy());

  function pointFrom(event) {
    const bounds = surface?.getBoundingClientRect();
    if (!bounds || bounds.width <= 0 || bounds.height <= 0) return null;
    const clamp = (value) => Math.min(1, Math.max(0, value));
    return { x: clamp((event.clientX - bounds.left) / bounds.width), y: clamp((event.clientY - bounds.top) / bounds.height) };
  }

  function between(start, end) {
    return { x: Math.min(start.x, end.x), y: Math.min(start.y, end.y), width: Math.abs(end.x - start.x), height: Math.abs(end.y - start.y) };
  }

  function pointerDown(event) {
    if (!drawEnabled || (typeof event.button === "number" && event.button !== 0)) return;
    const point = pointFrom(event);
    if (!point) return;
    event.currentTarget.setPointerCapture?.(event.pointerId);
    dragStart = point;
    dragRect = between(point, point);
  }

  function pointerMove(event) {
    if (!dragStart) return;
    const point = pointFrom(event);
    if (point) dragRect = between(dragStart, point);
  }

  function pointerUp() {
    if (!dragStart) return;
    const rect = dragRect;
    dragStart = null;
    dragRect = null;
    if (rect && rect.width > 0.005 && rect.height > 0.005) ondraw?.(rect);
  }

  function pointerCancel() {
    dragStart = null;
    dragRect = null;
  }

  $effect(() => {
    if (!drawEnabled) {
      dragStart = null;
      dragRect = null;
    }
  });
</script>

<div class="grid gap-1.5">
  <div
    bind:this={surface}
    class="relative w-full overflow-visible rounded border border-border bg-white"
    class:cursor-crosshair={drawEnabled}
    class:touch-none={drawEnabled}
    role="img"
    aria-label="Sayfa kutusu önizlemesi"
    data-testid="page-box-preview"
    onpointerdown={pointerDown}
    onpointermove={pointerMove}
    onpointerup={pointerUp}
    onpointercancel={pointerCancel}
  >
    <canvas bind:this={canvas} class="block h-auto w-full"></canvas>
    <svg class="pointer-events-none absolute inset-0 h-full w-full overflow-visible" viewBox="0 0 1 1" preserveAspectRatio="none" aria-hidden="true">
      {#each KINDS as kind (kind)}
        {@const rect = boxes?.[kind]}
        {#if Array.isArray(rect)}
          <rect data-box={kind} x={rect[0]} y={rect[1]} width={rect[2]} height={rect[3]} fill="none" stroke={COLORS[kind]} stroke-width={kind === highlight ? 2 : 1} stroke-dasharray={kind === "media" ? "4 3" : null} opacity={kind === highlight ? 1 : 0.6} vector-effect="non-scaling-stroke" />
        {/if}
      {/each}
      {#if Array.isArray(proposed)}
        <rect data-box="proposed" x={proposed[0]} y={proposed[1]} width={proposed[2]} height={proposed[3]} fill={COLORS[highlight]} fill-opacity="0.08" stroke={COLORS[highlight]} stroke-width="2" stroke-dasharray="6 3" vector-effect="non-scaling-stroke" />
      {/if}
      {#if dragRect}
        <rect x={dragRect.x} y={dragRect.y} width={dragRect.width} height={dragRect.height} fill="none" stroke={COLORS[highlight]} stroke-width="1.5" vector-effect="non-scaling-stroke" />
      {/if}
    </svg>
    {#if status === "loading"}
      <span class="absolute inset-0 grid place-items-center text-[11px] text-muted-foreground">Önizleme yükleniyor…</span>
    {:else if status === "error"}
      <span class="absolute inset-0 grid place-items-center text-[11px] text-muted-foreground">Önizleme çizilemedi.</span>
    {/if}
  </div>
  <div class="flex flex-wrap gap-x-3 gap-y-1 text-[10px] text-muted-foreground">
    {#each KINDS as kind (kind)}
      <span class="flex items-center gap-1"><span class="inline-block h-2 w-3 border" style:border-color={COLORS[kind]}></span>{kind === "media" ? "MediaBox" : `${kind[0].toUpperCase()}${kind.slice(1)}Box`}</span>
    {/each}
  </div>
</div>
