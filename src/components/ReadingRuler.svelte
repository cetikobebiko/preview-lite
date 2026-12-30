<script>
  import { untrack } from "svelte";

  const BASE_RULER_HEIGHT = 44;
  const MIN_RULER_HEIGHT = 24;
  const MAX_RULER_HEIGHT = 220;
  const HEIGHT_STEP = 8;
  const MOVE_STEP = 12;
  const MOVE_STEP_COARSE = 48;
  const DEFAULT_VIEWPORT_HEIGHT = 800;

  const INTERACTIVE_ROLES = new Set([
    "slider",
    "menuitem",
    "listbox",
    "option",
    "combobox",
  ]);
  const INTERACTIVE_SELECTOR =
    'select, [role="slider"], [role="menuitem"], [role="listbox"], [role="option"], [role="combobox"]';

  let { isActive = false, scale = 1.0, onclose = null } = $props();

  function clamp(value, min, max) {
    return Math.min(Math.max(value, min), max);
  }

  function readViewportHeight() {
    if (typeof window === "undefined") return DEFAULT_VIEWPORT_HEIGHT;
    const height = window.innerHeight;
    return typeof height === "number" && Number.isFinite(height) && height > 0
      ? height
      : DEFAULT_VIEWPORT_HEIGHT;
  }

  function isEditableOrInteractiveTarget(target) {
    if (!target) return false;
    const tag = target.tagName?.toLowerCase();
    if (tag === "input" || tag === "textarea" || tag === "select" || target.isContentEditable) {
      return true;
    }
    const role = target.getAttribute?.("role")?.toLowerCase();
    if (role && INTERACTIVE_ROLES.has(role)) return true;
    if (typeof target.closest === "function") {
      return Boolean(target.closest(INTERACTIVE_SELECTOR));
    }
    return false;
  }

  function hasOpenDialog() {
    if (typeof document === "undefined") return false;
    return Boolean(document.querySelector('[role="dialog"], [aria-modal="true"]'));
  }

  let viewportHeight = $state(readViewportHeight());
  let mouseY = $state(Math.round(readViewportHeight() / 2));
  let heightOffset = $state(0);
  let hasUserPosition = false;

  const safeScale = $derived(
    typeof scale === "number" && Number.isFinite(scale) && scale > 0 ? scale : 1.0,
  );
  const maxAllowedHeight = $derived(
    Math.max(MIN_RULER_HEIGHT, Math.min(MAX_RULER_HEIGHT, viewportHeight)),
  );
  const baseScaledHeight = $derived(Math.round(BASE_RULER_HEIGHT * safeScale));
  const rulerHeight = $derived(
    clamp(baseScaledHeight + heightOffset, MIN_RULER_HEIGHT, maxAllowedHeight),
  );
  const halfHeight = $derived(rulerHeight / 2);
  const clampedY = $derived(
    viewportHeight <= rulerHeight
      ? viewportHeight / 2
      : clamp(mouseY, halfHeight, viewportHeight - halfHeight),
  );
  const topMaskHeight = $derived(Math.max(0, clampedY - halfHeight));
  const focusTop = $derived(topMaskHeight);
  const bottomMaskTop = $derived(Math.min(viewportHeight, topMaskHeight + rulerHeight));
  const bottomMaskHeight = $derived(Math.max(0, viewportHeight - bottomMaskTop));

  $effect(() => {
    if (!isActive || typeof window === "undefined") return;

    untrack(() => {
      const currentHeight = readViewportHeight();
      viewportHeight = currentHeight;
      if (!hasUserPosition) {
        mouseY = Math.round(currentHeight / 2);
      } else {
        mouseY = clamp(mouseY, 0, currentHeight);
      }
    });

    const handlePointerMove = (event) => {
      if (typeof event?.clientY !== "number" || !Number.isFinite(event.clientY)) return;
      hasUserPosition = true;
      const vh = readViewportHeight();
      viewportHeight = vh;
      mouseY = clamp(event.clientY, 0, vh);
    };

    const handleResize = () => {
      const vh = readViewportHeight();
      viewportHeight = vh;
      mouseY = clamp(mouseY, 0, vh);
    };

    const handleKeyDown = (event) => {
      if (!event || event.defaultPrevented) return;
      if (event.ctrlKey || event.metaKey || event.altKey) return;
      if (hasOpenDialog()) return;
      if (
        isEditableOrInteractiveTarget(document?.activeElement) ||
        isEditableOrInteractiveTarget(event.target)
      ) {
        return;
      }

      if (event.key === "Escape") {
        event.preventDefault();
        onclose?.();
        return;
      }

      if (event.key === "ArrowUp" || event.key === "ArrowDown") {
        event.preventDefault();
        const vh = readViewportHeight();
        viewportHeight = vh;
        const step = event.shiftKey ? MOVE_STEP_COARSE : MOVE_STEP;
        const delta = event.key === "ArrowUp" ? -step : step;
        const minCenter = Math.min(halfHeight, vh / 2);
        const maxCenter = Math.max(minCenter, vh - halfHeight);
        hasUserPosition = true;
        mouseY = clamp(clampedY + delta, minCenter, maxCenter);
        return;
      }

      if (event.key === "]" || event.key === "+" || event.key === "=") {
        event.preventDefault();
        const nextHeight = clamp(rulerHeight + HEIGHT_STEP, MIN_RULER_HEIGHT, maxAllowedHeight);
        heightOffset = nextHeight - baseScaledHeight;
        return;
      }

      if (event.key === "[" || event.key === "-") {
        event.preventDefault();
        const nextHeight = clamp(rulerHeight - HEIGHT_STEP, MIN_RULER_HEIGHT, maxAllowedHeight);
        heightOffset = nextHeight - baseScaledHeight;
      }
    };

    window.addEventListener("mousemove", handlePointerMove, { passive: true });
    window.addEventListener("pointermove", handlePointerMove, { passive: true });
    window.addEventListener("resize", handleResize, { passive: true });
    window.addEventListener("keydown", handleKeyDown, true);

    return () => {
      window.removeEventListener("mousemove", handlePointerMove);
      window.removeEventListener("pointermove", handlePointerMove);
      window.removeEventListener("resize", handleResize);
      window.removeEventListener("keydown", handleKeyDown, true);
    };
  });
</script>

{#if isActive}
  <div
    class="ruler-container"
    role="region"
    aria-label="Okuma cetveli"
    data-ruler-height={rulerHeight}
    data-ruler-center={Math.round(clampedY)}
  >
    <div
      class="ruler-mask-top"
      aria-hidden="true"
      style="height: {topMaskHeight}px;"
    ></div>
    <div
      class="ruler-focus-line"
      aria-hidden="true"
      style="top: {focusTop}px; height: {rulerHeight}px;"
    >
      <div class="ruler-guide-line"></div>
    </div>
    <div
      class="ruler-mask-bottom"
      aria-hidden="true"
      style="top: {bottomMaskTop}px; height: {bottomMaskHeight}px;"
    ></div>
  </div>
{/if}

<style>
  .ruler-container {
    position: fixed;
    top: 0;
    left: 0;
    right: 0;
    bottom: 0;
    pointer-events: none;
    z-index: 80;
  }

  .ruler-mask-top,
  .ruler-mask-bottom {
    position: absolute;
    left: 0;
    right: 0;
    background: rgba(10, 10, 14, 0.65);
    transition: height 0.05s ease-out, top 0.05s ease-out;
  }

  .ruler-mask-bottom {
    bottom: 0;
  }

  .ruler-focus-line {
    position: absolute;
    left: 0;
    right: 0;
    border-top: 1px solid var(--primary);
    border-bottom: 1px solid var(--primary);
    pointer-events: none;
    transition: top 0.05s ease-out, height 0.05s ease-out;
  }

  .ruler-guide-line {
    width: 100%;
    height: 100%;
    background: color-mix(in srgb, var(--primary) 6%, transparent);
  }
</style>
