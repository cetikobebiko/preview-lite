<script>
  import { onDestroy, tick } from "svelte";
  import FeatureNotice from "./FeatureNotice.svelte";
  import { getSessionReadingOrder } from "../services/backend/session.js";
  import { setReadingOrder } from "../pdfState.js";
  import { isSignatureLossDeclined } from "../services/signatureLossGuard.js";
  import { itemLabel, moveOnto, readingOrderEdit, swapWithSibling } from "../services/readingOrderDraft.js";
  import { readingOrderState } from "../stores/readingOrderState.svelte.js";

  // Reading-order editor (Prompt 13B). The worker lists each page's structure elements in reading
  // order; moves swap adjacent siblings in a local draft (keyboard, buttons or drag and drop),
  // "Apply order" sends the whole draft as one session mutation (one undo step). Content and
  // appearance do not change, and nothing here claims conformance.
  let { sessionId = "", contentGeneration = 0, currentPageIndex = 0, editable = true, onsessionmutation = null } = $props();

  const TAB_ORDERS = [
    ["S", "Structure"],
    ["R", "Row"],
    ["C", "Column"],
  ];

  let layout = $state(null);
  let loading = $state(false);
  let error = $state("");
  let pages = $state({});
  let moves = $state([]);
  let tabs = $state({});
  let applying = $state(false);
  let showBoxes = $state(true);
  let draggedId = $state(null);
  let listRef = $state(null);
  let requestSequence = 0;
  let destroyed = false;

  const page = $derived(pages[currentPageIndex] ?? null);
  const pageTabs = $derived(layout?.pages?.find((entry) => entry.pageIndex === currentPageIndex)?.tabs ?? null);
  const selectedTabs = $derived(tabs[currentPageIndex] ?? pageTabs ?? "");
  const canEdit = $derived(Boolean(editable && layout?.editable && !applying));
  const pending = $derived(moves.length + Object.keys(tabs).length);
  const selectedId = $derived(readingOrderState.selectedId);

  function draftFrom(source) {
    return Object.fromEntries((source?.pages ?? []).map((entry) => [entry.pageIndex, entry.items]));
  }

  function publish() {
    if (showBoxes && layout?.editable !== undefined) readingOrderState.show(sessionId, contentGeneration, pages);
    else readingOrderState.hide();
  }

  $effect(() => {
    const requestedSession = sessionId;
    const requestedGeneration = contentGeneration;
    const sequence = ++requestSequence;
    layout = null;
    pages = {};
    moves = [];
    tabs = {};
    error = "";
    readingOrderState.hide();
    if (!requestedSession) return;
    loading = true;
    getSessionReadingOrder(requestedSession, requestedGeneration)
      .then((result) => {
        if (destroyed || sequence !== requestSequence) return;
        layout = result;
        pages = draftFrom(result);
        publish();
      })
      .catch((caught) => {
        if (destroyed || sequence !== requestSequence) return;
        error = caught?.message ?? String(caught);
      })
      .finally(() => {
        if (!destroyed && sequence === requestSequence) loading = false;
      });
  });

  onDestroy(() => {
    destroyed = true;
    requestSequence += 1;
    readingOrderState.hide();
  });

  async function focusRow(id) {
    await tick();
    listRef?.querySelector(`[data-item-id="${String(id).replace(/["\\]/g, "\\$&")}"]`)?.focus();
  }

  function applyResult(result, recorded) {
    pages = { ...pages, [currentPageIndex]: result.items };
    moves = [...moves, ...recorded];
    readingOrderState.update(pages);
  }

  function move(id, direction) {
    if (!canEdit || !page) return;
    const result = swapWithSibling(page, id, direction);
    if (!result) return;
    applyResult(result, [result.move]);
    readingOrderState.select(id);
    void focusRow(id);
  }

  function drop(targetId) {
    const dragged = draggedId;
    draggedId = null;
    if (!canEdit || !page || !dragged) return;
    const result = moveOnto(page, dragged, targetId);
    if (!result) return;
    applyResult(result, result.moves);
    readingOrderState.select(dragged);
  }

  function handleKeydown(event, item, index) {
    if (event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      event.preventDefault();
      move(item.id, event.key === "ArrowUp" ? -1 : 1);
      return;
    }
    const rows = listRef?.querySelectorAll("[data-item-id]") ?? [];
    let next = null;
    if (event.key === "ArrowDown") next = rows[Math.min(index + 1, rows.length - 1)];
    else if (event.key === "ArrowUp") next = rows[Math.max(index - 1, 0)];
    else if (event.key === "Home") next = rows[0];
    else if (event.key === "End") next = rows[rows.length - 1];
    if (!next) return;
    event.preventDefault();
    next.focus();
  }

  function setTabs(order) {
    const next = { ...tabs };
    if (!order || order === pageTabs) delete next[currentPageIndex];
    else next[currentPageIndex] = order;
    tabs = next;
  }

  function discard() {
    pages = draftFrom(layout);
    moves = [];
    tabs = {};
    readingOrderState.update(pages);
  }

  function toggleBoxes() {
    showBoxes = !showBoxes;
    publish();
  }

  async function apply() {
    if (!canEdit || pending === 0) return;
    applying = true;
    error = "";
    try {
      const snapshot = await setReadingOrder(sessionId, contentGeneration, readingOrderEdit(moves, tabs));
      onsessionmutation?.(snapshot);
    } catch (caught) {
      if (!isSignatureLossDeclined(caught)) error = caught?.message ?? String(caught);
    } finally {
      applying = false;
    }
  }
</script>

<div class="text-xs" data-testid="reading-order-editor">
  <FeatureNotice featureId="reading_order_editing" compact />
  <p class="text-muted-foreground mb-3">
    Changes the order in which the structure is read and the page's tab order. The page content and its appearance do not change. The result needs human review and is not a conformance claim.
  </p>
  {#if loading}<div class="text-muted-foreground py-2">Reading the structure…</div>{/if}
  {#if error}<div class="bg-red-500/20 text-red-700 dark:text-red-300 p-2 rounded-md mb-3 border border-red-500/30" role="alert">{error}</div>{/if}
  {#if layout}
    {#if !layout.editable}
      <div class="p-2 mb-3 rounded-md border border-yellow-500/30 bg-yellow-500/10 text-warning-foreground" data-testid="reading-order-reason">{layout.reason}</div>
    {/if}
    {#if layout.truncated}<div class="p-2 mb-3 rounded-md border border-yellow-500/30 bg-yellow-500/10 text-warning-foreground">The structure was larger than the inspection budget; some elements are not listed.</div>{/if}
    {#if layout.editable || page?.length}
      <div class="flex flex-wrap items-center gap-2 mb-2">
        <span class="font-medium">Page {currentPageIndex + 1}</span>
        <label class="flex items-center gap-1">
          <span class="text-muted-foreground">Tab order</span>
          <select class="rounded border border-border bg-background px-1 py-0.5" value={selectedTabs} disabled={!canEdit} onchange={(event) => setTabs(event.currentTarget.value)} aria-label="Tab order for this page">
            {#if !selectedTabs}<option value="">Not set</option>{/if}
            {#each TAB_ORDERS as [value, label] (value)}<option {value}>{label} ({value})</option>{/each}
          </select>
        </label>
        <button type="button" class="ml-auto rounded-md border border-border px-2 py-0.5 hover:bg-muted" aria-pressed={showBoxes} onclick={toggleBoxes}>{showBoxes ? "Hide boxes on page" : "Show boxes on page"}</button>
      </div>
      {#if !page || page.length === 0}
        <div class="text-muted-foreground py-2">No structure elements have content on this page.</div>
      {:else}
        <p class="text-muted-foreground mb-1" id="reading-order-help">Alt+↑ / Alt+↓ moves the focused element before or after its neighbour; ↑ / ↓ moves the focus. Elements can also be dragged onto a sibling.</p>
        <ol class="rounded-md border border-border" role="listbox" bind:this={listRef} aria-label="Reading order of page {currentPageIndex + 1}" aria-describedby="reading-order-help">
          {#each page as item, index (item.id ?? `${item.order}-${index}`)}
            <li
              class="flex items-center gap-2 border-b border-border px-2 py-1 last:border-b-0 outline-none focus-visible:ring-2 focus-visible:ring-ring {item.id && item.id === selectedId ? 'bg-accent' : ''} {draggedId === item.id ? 'opacity-50' : ''}"
              style="padding-left: {0.5 + item.depth * 1}rem"
              role="option"
              aria-selected={Boolean(item.id) && item.id === selectedId}
              tabindex="0"
              data-item-id={item.id ?? ""}
              aria-label="{item.order}. {itemLabel(item)}"
              draggable={canEdit && Boolean(item.id)}
              onfocus={() => readingOrderState.select(item.id)}
              onkeydown={(event) => handleKeydown(event, item, index)}
              ondragstart={(event) => { draggedId = item.id; event.dataTransfer?.setData("text/plain", item.id ?? ""); }}
              ondragend={() => { draggedId = null; }}
              ondragover={(event) => { if (draggedId && draggedId !== item.id) event.preventDefault(); }}
              ondrop={(event) => { event.preventDefault(); drop(item.id); }}
            >
              <span class="w-6 shrink-0 text-right tabular-nums font-semibold">{item.order}</span>
              <span class="min-w-0 flex-1 truncate">{itemLabel(item)}{#if item.unplacedContent} <span class="text-muted-foreground">(some content has no box)</span>{/if}</span>
              <button type="button" class="rounded px-1 hover:bg-muted disabled:opacity-40" aria-label="Move {itemLabel(item)} up" disabled={!canEdit || !item.previousSibling} onclick={() => move(item.id, -1)}>↑</button>
              <button type="button" class="rounded px-1 hover:bg-muted disabled:opacity-40" aria-label="Move {itemLabel(item)} down" disabled={!canEdit || !item.nextSibling} onclick={() => move(item.id, 1)}>↓</button>
            </li>
          {/each}
        </ol>
      {/if}
      {#if layout.editable}
        <div class="mt-3 flex items-center gap-2">
          <span class="text-muted-foreground" data-testid="reading-order-pending">{pending === 0 ? "No pending changes" : `${moves.length} move(s), ${Object.keys(tabs).length} tab-order change(s) pending`}</span>
          <button type="button" class="ml-auto rounded-md border border-border px-2 py-1 hover:bg-muted disabled:opacity-40" disabled={pending === 0 || applying} onclick={discard}>Discard</button>
          <button type="button" class="rounded-md bg-primary px-2 py-1 font-medium text-primary-foreground disabled:opacity-40" disabled={!canEdit || pending === 0} onclick={apply}>{applying ? "Applying…" : "Apply order"}</button>
        </div>
      {/if}
    {/if}
  {/if}
</div>
