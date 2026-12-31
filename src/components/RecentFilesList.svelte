<script>
  import FileTextIcon from "@lucide/svelte/icons/file-text";
  import FolderSearchIcon from "@lucide/svelte/icons/folder-search";
  import RefreshCwIcon from "@lucide/svelte/icons/refresh-cw";
  import TriangleAlertIcon from "@lucide/svelte/icons/triangle-alert";
  import XIcon from "@lucide/svelte/icons/x";
  import { Button } from "$lib/components/ui/button";

  let {
    recentFiles,
    onOpenRecentFile = () => {},
    onRelocateRecentFile = () => {},
    onRemoveRecentFile = () => {},
    onPruneMissingRecentFiles = () => {},
    onClearRecentFiles = () => {},
    onRefreshRecentFiles = () => {},
  } = $props();

  const entries = $derived(recentFiles?.entries ?? []);
  const hasMissing = $derived(Boolean(recentFiles?.hasMissing));
  const checking = $derived(Boolean(recentFiles?.checking));
  const relocatingPath = $derived(recentFiles?.relocatingPath ?? null);

  function statusBadgeText(status) {
    if (status === "missing") return "Bulunamadı";
    if (status === "unreadable") return "Erişilemiyor";
    return "";
  }

  function statusHintText(status) {
    if (status === "missing") return "Dosya taşınmış veya silinmiş olabilir";
    if (status === "unreadable") return "Dosyaya erişilemiyor veya okuma izni yok";
    return "";
  }

  function isUnavailable(status) {
    return status === "missing" || status === "unreadable";
  }
</script>

{#if entries.length > 0}
  <section
    class="mt-6 w-full max-w-lg rounded-lg border bg-card/60 p-3 text-left shadow-xs"
    aria-label="Son dosyalar"
  >
    <div class="mb-2 flex flex-wrap items-center justify-between gap-2">
      <div class="flex items-center gap-2">
        <h3 class="text-xs font-semibold tracking-wide text-muted-foreground uppercase">
          Son dosyalar
        </h3>
        {#if checking}
          <span class="text-[11px] text-muted-foreground" role="status">Kontrol ediliyor…</span>
        {/if}
      </div>
      <div class="flex items-center gap-1">
        <Button
          variant="ghost"
          size="sm"
          class="h-6 px-2 text-[11px]"
          disabled={checking}
          title="Dosya durumlarını yenile"
          onclick={onRefreshRecentFiles}
        >
          <RefreshCwIcon class="mr-1 size-3" />
          Yenile
        </Button>
        {#if hasMissing}
          <Button
            variant="ghost"
            size="sm"
            class="h-6 px-2 text-[11px] text-amber-700 hover:text-amber-800 dark:text-amber-400"
            onclick={onPruneMissingRecentFiles}
          >
            Eksik olanları temizle
          </Button>
        {/if}
        <Button
          variant="ghost"
          size="sm"
          class="h-6 px-2 text-[11px] text-muted-foreground"
          onclick={onClearRecentFiles}
        >
          Listeyi temizle
        </Button>
      </div>
    </div>

    <ul class="divide-y divide-border/60" role="list">
      {#each entries as entry (entry.path)}
        {@const unavailable = isUnavailable(entry.status)}
        {@const badge = statusBadgeText(entry.status)}
        {@const isRelocating = relocatingPath === entry.path}
        <li
          class="flex items-center gap-2 py-1.5 first:pt-0.5 last:pb-0.5"
          data-recent-status={entry.status}
        >
          <button
            type="button"
            class="flex min-w-0 flex-1 items-center gap-2 rounded-sm px-1.5 py-1 text-left transition-colors hover:bg-muted/70 focus-visible:ring-1 focus-visible:ring-ring focus-visible:outline-none"
            disabled={isRelocating}
            onclick={() => onOpenRecentFile(entry)}
          >
            {#if unavailable}
              <TriangleAlertIcon class="size-4 shrink-0 text-amber-600 dark:text-amber-400" />
            {:else}
              <FileTextIcon class="size-4 shrink-0 text-muted-foreground" />
            {/if}
            <span class="min-w-0 flex-1">
              <span class="flex items-center gap-1.5">
                <span
                  class="truncate text-[13px] font-medium {unavailable ? 'text-muted-foreground line-through decoration-muted-foreground/50' : ''}"
                >
                  {entry.fileName}
                </span>
                {#if badge}
                  <span
                    class="shrink-0 rounded-sm bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 dark:text-amber-300"
                    title={statusHintText(entry.status)}
                  >
                    {badge}
                  </span>
                {/if}
              </span>
              {#if entry.directory}
                <span class="block truncate text-[11px] text-muted-foreground">
                  {entry.directory}
                </span>
              {/if}
            </span>
          </button>

          {#if unavailable}
            <Button
              variant="outline"
              size="sm"
              class="h-7 shrink-0 px-2 text-[11px]"
              disabled={isRelocating}
              onclick={() => onRelocateRecentFile(entry.path)}
            >
              <FolderSearchIcon class="mr-1 size-3" />
              {isRelocating ? "Bağlanıyor…" : "Yeniden konumlandır…"}
            </Button>
          {/if}

          <button
            type="button"
            class="inline-flex size-6 shrink-0 items-center justify-center rounded-sm text-muted-foreground/75 transition-colors hover:bg-muted hover:text-foreground focus-visible:ring-1 focus-visible:ring-ring focus-visible:outline-none"
            aria-label={`Listeden kaldır: ${entry.fileName}`}
            title="Listeden kaldır"
            disabled={isRelocating}
            onclick={() => onRemoveRecentFile(entry.path)}
          >
            <XIcon class="size-3.5" />
          </button>
        </li>
      {/each}
    </ul>
  </section>
{/if}
