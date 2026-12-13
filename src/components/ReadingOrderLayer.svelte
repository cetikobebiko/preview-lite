<script>
  import { readingOrderState } from "../stores/readingOrderState.svelte.js";
  import { itemLabel } from "../services/readingOrderDraft.js";

  // Numbered boxes of a page's structure elements in reading order (Prompt 13B). The boxes come
  // from the worker in normalized display space; this layer only draws them and reports clicks.
  let { sessionId = "", contentGeneration = 0, pageIndex = 0 } = $props();

  const items = $derived(readingOrderState.itemsFor(sessionId, contentGeneration, pageIndex));
  const pct = (value) => `${(value * 100).toFixed(3)}%`;
</script>

{#if items}
  <div class="reading-order-layer" data-testid="reading-order-layer" data-page-index={pageIndex} aria-hidden="true">
    {#each items as item (item.id ?? `${item.order}`)}
      {#each item.rects as rect, rectIndex (rectIndex)}
        <button
          type="button"
          tabindex="-1"
          class="reading-order-box"
          class:selected={item.id && item.id === readingOrderState.selectedId}
          class:nested={item.depth > 0}
          style="left: {pct(rect.x)}; top: {pct(rect.y)}; width: {pct(rect.width)}; height: {pct(rect.height)};"
          title="{item.order}. {itemLabel(item)}"
          data-order={item.order}
          onclick={() => readingOrderState.select(item.id)}
        >
          {#if rectIndex === 0}<span class="reading-order-number">{item.order}</span>{/if}
        </button>
      {/each}
    {/each}
  </div>
{/if}

<style>
  .reading-order-layer { position: absolute; inset: 0; pointer-events: none; z-index: 30; }
  .reading-order-box {
    position: absolute;
    pointer-events: auto;
    padding: 0;
    border: 2px solid rgb(37 99 235 / 0.85);
    background: rgb(37 99 235 / 0.06);
    border-radius: 2px;
    cursor: pointer;
  }
  .reading-order-box.nested { border-width: 1px; border-style: dashed; }
  .reading-order-box.selected { border-color: rgb(234 88 12); background: rgb(234 88 12 / 0.12); }
  .reading-order-number {
    position: absolute;
    left: -2px;
    top: -2px;
    transform: translate(-50%, -50%);
    min-width: 1.25rem;
    height: 1.25rem;
    padding: 0 0.2rem;
    border-radius: 9999px;
    background: rgb(37 99 235);
    color: white;
    font: 600 11px/1.25rem system-ui, sans-serif;
    text-align: center;
  }
  .reading-order-box.selected .reading-order-number { background: rgb(234 88 12); }
</style>
