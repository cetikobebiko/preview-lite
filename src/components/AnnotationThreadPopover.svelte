<script>
  import MessageSquareIcon from "@lucide/svelte/icons/message-square";
  import ReplyIcon from "@lucide/svelte/icons/reply";
  import SendIcon from "@lucide/svelte/icons/send";
  import TrashIcon from "@lucide/svelte/icons/trash";
  import XIcon from "@lucide/svelte/icons/x";
  import { Button } from "$lib/components/ui/button";
  import {
    annotationDomKey,
    annotationIpcRef,
    formatAnnotationDate,
    getAnnotationDisplayLabel,
  } from "../utils/annotationThreading.js";

  let {
    annotation,
    replies = [],
    duplicateNms = null,
    defaultAuthor = "",
    busy = false,
    errorMessage = "",
    onAddReply = null,
    onDeleteAnnotation = null,
    onClose = null,
  } = $props();

  let replyContents = $state("");
  let replyAuthor = $state("");
  let initializedForId = $state("");
  let initializedForNm = $state("");

  const currentIpcRef = $derived(annotationIpcRef(annotation, duplicateNms));
  const displayLabel = $derived(getAnnotationDisplayLabel(annotation));
  const formattedDate = $derived(formatAnnotationDate(annotation?.modified_at));
  const replyCount = $derived(Array.isArray(replies) ? replies.length : 0);
  const canSubmit = $derived(!busy && replyContents.trim().length > 0 && typeof onAddReply === "function");

  $effect(() => {
    const id = String(annotation?.id ?? "");
    const nm = typeof annotation?.nm === "string" ? annotation.nm : "";
    const sameByNm = Boolean(nm && initializedForNm && nm === initializedForNm);
    const sameById = Boolean(id && initializedForId && id === initializedForId);
    if (!sameByNm && !sameById) {
      replyContents = "";
      replyAuthor = defaultAuthor ?? "";
    }
    initializedForId = id;
    initializedForNm = nm;
  });

  const popoverPositionStyle = $derived.by(() => {
    const rect = annotation?.normalized_rect;
    if (!rect) return "left: 8px; top: 8px;";
    const placeLeft = rect.x > 0.55;
    const placeAbove = rect.y + rect.height > 0.65;
    const horizontal = placeLeft
      ? `right: ${Math.max(2, (1 - rect.x) * 100)}%;`
      : `left: ${Math.min(72, Math.max(2, rect.x * 100))}%;`;
    const vertical = placeAbove
      ? `bottom: ${Math.max(2, (1 - rect.y) * 100 + 1)}%;`
      : `top: ${Math.min(82, (rect.y + rect.height) * 100 + 1)}%;`;
    return `${horizontal} ${vertical}`;
  });

  async function handleSubmit(event) {
    event.preventDefault();
    if (!canSubmit) return;
    const trimmedAuthor = replyAuthor.trim();
    const ok = await onAddReply({
      parentAnnotId: currentIpcRef,
      contents: replyContents,
      author: trimmedAuthor ? trimmedAuthor : undefined,
    });
    if (ok !== false) {
      replyContents = "";
    }
  }

  function handleKeydown(event) {
    if (event.key === "Escape") {
      event.stopPropagation();
      onClose?.();
    }
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  class="annot-thread-popover"
  style={popoverPositionStyle}
  role="dialog"
  aria-label="{displayLabel} detayları"
  tabindex="-1"
  onpointerdown={(event) => event.stopPropagation()}
  onclick={(event) => event.stopPropagation()}
  onkeydown={handleKeydown}
>
  <div class="popover-header">
    <div class="header-title-group">
      <span
        class="color-dot"
        style:background-color={annotation?.color || "#facc15"}
        aria-hidden="true"
      ></span>
      <div class="header-text">
        <span class="type-label">{displayLabel}</span>
        {#if annotation?.author || formattedDate}
          <span class="meta-line">
            {#if annotation?.author}{annotation.author}{/if}
            {#if annotation?.author && formattedDate} · {/if}
            {#if formattedDate}{formattedDate}{/if}
          </span>
        {/if}
      </div>
    </div>
    <div class="header-actions">
      {#if onDeleteAnnotation}
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          class="size-7 text-destructive hover:bg-destructive/10 hover:text-destructive"
          aria-label="Açıklamayı sil"
          title={replyCount > 0 ? `Açıklamayı ve ${replyCount} yanıtı sil` : "Açıklamayı sil"}
          disabled={busy}
          onclick={() => onDeleteAnnotation({ annotId: currentIpcRef, isParent: true, replyCount })}
        >
          <TrashIcon class="size-3.5" />
        </Button>
      {/if}
      {#if onClose}
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          class="size-7 text-muted-foreground hover:text-foreground"
          aria-label="Kapat"
          onclick={() => onClose()}
        >
          <XIcon class="size-3.5" />
        </Button>
      {/if}
    </div>
  </div>

  <div class="popover-body">
    {#if annotation?.contents}
      <p class="annot-contents">{annotation.contents}</p>
    {:else}
      <p class="annot-contents empty">İçerik notu yok.</p>
    {/if}
    {#if replyCount > 0}
      <p class="cascade-note">
        <MessageSquareIcon class="size-3 shrink-0" />
        <span>{replyCount} yanıt · Ebeveyni silmek tüm yanıtları da kaldırır.</span>
      </p>
    {/if}
  </div>

  {#if replyCount > 0}
    <ul class="reply-list" aria-label="Yanıtlar">
      {#each replies as item, replyIdx (annotationDomKey(item.annotation, replyIdx))}
        {@const reply = item.annotation}
        {@const replyRef = annotationIpcRef(reply, duplicateNms)}
        {@const replyDescendantCount = item.descendantCount ?? 0}
        {@const replyDate = formatAnnotationDate(reply.modified_at)}
        {@const indentPx = Math.min(Math.max(0, (item.depth ?? 1) - 1), 3) * 12}
        <li class="reply-item" style:margin-left="{indentPx}px">
          <div class="reply-meta">
            <span class="reply-author">
              <ReplyIcon class="size-3 shrink-0 text-muted-foreground" />
              <span>{reply.author || "Anonim"}</span>
              {#if replyDate}
                <span class="reply-date">· {replyDate}</span>
              {/if}
            </span>
            {#if onDeleteAnnotation}
              <button
                type="button"
                class="reply-delete-btn"
                aria-label="Yanıtı sil"
                title={replyDescendantCount > 0 ? `Yanıtı ve ${replyDescendantCount} alt yanıtı sil` : "Yanıtı sil"}
                disabled={busy}
                onclick={() =>
                  onDeleteAnnotation({
                    annotId: replyRef,
                    isParent: false,
                    replyCount: replyDescendantCount,
                  })}
              >
                <TrashIcon class="size-3" />
              </button>
            {/if}
          </div>
          <p class="reply-text">{reply.contents ?? ""}</p>
        </li>
      {/each}
    </ul>
  {/if}

  {#if onAddReply}
    <form class="reply-form" onsubmit={handleSubmit}>
      <input
        type="text"
        class="reply-author-input"
        aria-label="Yanıt yazarı"
        placeholder="Yazar (isteğe bağlı)"
        maxlength="255"
        bind:value={replyAuthor}
        disabled={busy}
      />
      <div class="reply-input-row">
        <textarea
          class="reply-textarea"
          rows="2"
          aria-label="Yanıt metni"
          placeholder="Yanıt yazın..."
          maxlength="32768"
          bind:value={replyContents}
          disabled={busy}
        ></textarea>
        <Button
          type="submit"
          size="sm"
          class="h-8 shrink-0 gap-1 px-2.5 text-xs"
          disabled={!canSubmit}
        >
          <SendIcon class="size-3" />
          <span>Yanıtla</span>
        </Button>
      </div>
      {#if errorMessage}
        <p class="reply-error" role="alert">{errorMessage}</p>
      {/if}
    </form>
  {/if}
</div>

<style>
  .annot-thread-popover {
    position: absolute;
    z-index: 40;
    width: 280px;
    max-width: min(280px, 92%);
    pointer-events: auto;
    border-radius: 10px;
    border: 1px solid var(--border, #e5e7eb);
    background: var(--popover, #ffffff);
    color: var(--popover-foreground, #111827);
    box-shadow: 0 10px 28px rgb(0 0 0 / 0.18);
    font-size: 12px;
    line-height: 1.4;
    overflow: hidden;
  }

  .popover-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 10px;
    border-bottom: 1px solid var(--border, #e5e7eb);
  }

  .header-title-group {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .color-dot {
    width: 10px;
    height: 10px;
    border-radius: 999px;
    flex-shrink: 0;
    border: 1px solid rgb(0 0 0 / 0.15);
  }

  .header-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .type-label {
    font-weight: 600;
    font-size: 12px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .meta-line {
    font-size: 10.5px;
    color: var(--muted-foreground, #6b7280);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .header-actions {
    display: flex;
    align-items: center;
    gap: 2px;
    flex-shrink: 0;
  }

  .popover-body {
    padding: 8px 10px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .annot-contents {
    margin: 0;
    white-space: pre-wrap;
    word-break: break-word;
    font-size: 12px;
  }

  .annot-contents.empty {
    color: var(--muted-foreground, #6b7280);
    font-style: italic;
  }

  .cascade-note {
    margin: 0;
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: 10.5px;
    color: var(--muted-foreground, #6b7280);
  }

  .reply-list {
    list-style: none;
    margin: 0;
    padding: 6px 10px;
    max-height: 180px;
    overflow-y: auto;
    border-top: 1px solid var(--border, #e5e7eb);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .reply-item {
    padding: 6px 8px;
    border-radius: 6px;
    background: var(--muted, #f3f4f6);
  }

  .reply-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    margin-bottom: 2px;
  }

  .reply-author {
    display: flex;
    align-items: center;
    gap: 4px;
    font-weight: 500;
    font-size: 11px;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .reply-date {
    font-weight: 400;
    color: var(--muted-foreground, #6b7280);
  }

  .reply-delete-btn {
    border: 0;
    background: transparent;
    padding: 2px;
    border-radius: 4px;
    color: var(--muted-foreground, #6b7280);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
  }

  .reply-delete-btn:hover:not(:disabled) {
    color: var(--destructive, #dc2626);
    background: rgb(220 38 38 / 0.1);
  }

  .reply-delete-btn:disabled {
    opacity: 0.4;
    cursor: not-allowed;
  }

  .reply-text {
    margin: 0;
    white-space: pre-wrap;
    word-break: break-word;
    font-size: 11.5px;
  }

  .reply-form {
    padding: 8px 10px;
    border-top: 1px solid var(--border, #e5e7eb);
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .reply-author-input,
  .reply-textarea {
    width: 100%;
    box-sizing: border-box;
    border-radius: 6px;
    border: 1px solid var(--border, #d1d5db);
    background: var(--background, #ffffff);
    color: var(--foreground, #111827);
    padding: 4px 8px;
    font-size: 11.5px;
    font-family: inherit;
  }

  .reply-textarea {
    resize: vertical;
    min-height: 44px;
  }

  .reply-input-row {
    display: flex;
    align-items: flex-end;
    gap: 6px;
  }

  .reply-error {
    margin: 0;
    color: var(--destructive, #dc2626);
    font-size: 11px;
  }
</style>
