<script>
  import AppDialog from "./AppDialog.svelte";
  import BionicTextBlock from "./BionicTextBlock.svelte";
  import { Button } from "$lib/components/ui/button";
  import { Input } from "$lib/components/ui/input";
  import { Label } from "$lib/components/ui/label";
  import { BIONIC_CHUNK_SIZE } from "../services/app/readingPresentationController.js";
  import {
    BIONIC_EMPTY_MESSAGE,
    BIONIC_EMPTY_PAGE_MESSAGE,
    formatBionicPageHeading,
  } from "../utils/bionicText.js";

  const SCOPE_TABS = Object.freeze([
    { id: "current", label: "Geçerli sayfa" },
    { id: "all", label: "Tüm belge" },
    { id: "range", label: "Sayfa aralığı" },
  ]);

  let {
    isOpen = false,
    text = "",
    source = null,
    reading = null,
    canRunOcr = false,
    onSelectScope = null,
    onApplyRange = null,
    onLoadMore = null,
    onNavigatePage = null,
    onJumpToPage = null,
    onRunPageOcr = null,
    onCancelLoading = null,
    onclose,
  } = $props();

  let rangeDraft = $state("");
  let syncedRangeInput = "";

  $effect(() => {
    const incoming = typeof reading?.rangeInput === "string" ? reading.rangeInput : "";
    if (incoming !== syncedRangeInput) {
      syncedRangeInput = incoming;
      rangeDraft = incoming;
    }
  });

  const isImageMode = $derived(source?.scope === "image" || reading?.mode === "image");
  const isPdfStructuredMode = $derived(
    Boolean(reading && !isImageMode && (reading.mode === "current" || reading.mode === "all" || reading.mode === "range")),
  );
  const mode = $derived(isPdfStructuredMode ? reading.mode : "current");
  const pages = $derived(isPdfStructuredMode && Array.isArray(reading.pages) ? reading.pages : []);
  const totalPageCount = $derived(isPdfStructuredMode ? (reading.totalPageCount ?? 0) : 0);
  const targetCount = $derived(
    isPdfStructuredMode && Array.isArray(reading.targetDisplayPages)
      ? reading.targetDisplayPages.length
      : 0,
  );
  const loadedCount = $derived(isPdfStructuredMode ? (reading.loadedCount ?? pages.length) : 0);
  const remainingCount = $derived(Math.max(0, targetCount - loadedCount));
  const nextBatchCount = $derived(Math.min(BIONIC_CHUNK_SIZE, remainingCount));
  const currentSinglePage = $derived(mode === "current" ? (pages[0] ?? null) : null);
  const canPrevPage = $derived(
    Boolean(
      mode === "current" &&
        currentSinglePage &&
        currentSinglePage.displayPageIndex > 0 &&
        !reading?.loading,
    ),
  );
  const canNextPage = $derived(
    Boolean(
      mode === "current" &&
        currentSinglePage &&
        currentSinglePage.displayPageIndex + 1 < totalPageCount &&
        !reading?.loading,
    ),
  );

  function pageMethodLabel(method) {
    if (method === "pdf") return "PDF metin katmanı";
    if (method === "ocr") return "OCR ile tanınan metin";
    return "Bu sayfada gömülü metin yok";
  }

  // Bionic Reading covers a PDF scope (single page, whole document, or range) or standalone image.
  const sourceLabel = $derived.by(() => {
    if (isPdfStructuredMode) {
      if (mode === "current" && currentSinglePage) {
        const heading = formatBionicPageHeading(
          currentSinglePage.pageNumber,
          currentSinglePage.pageLabel,
        );
        const totalSuffix = totalPageCount > 1 ? ` / ${totalPageCount}` : "";
        return `${heading}${totalSuffix} · ${pageMethodLabel(currentSinglePage.method)}`;
      }
      if (mode === "all") {
        return `Tüm belge · Yüklenen: ${loadedCount} / ${totalPageCount} sayfa`;
      }
      if (mode === "range") {
        if (targetCount > 0) {
          return `Sayfa aralığı (${reading.rangeInput}) · Yüklenen: ${loadedCount} / ${targetCount} sayfa`;
        }
        return totalPageCount > 0
          ? `Sayfa aralığı · Belgede ${totalPageCount} sayfa var`
          : "Sayfa aralığı";
      }
      return "";
    }
    if (source && Number.isInteger(source.pageNumber)) {
      const methodText =
        source.method === "ocr"
          ? "OCR ile tanınan metin"
          : source.method === "empty"
            ? "Bu sayfada gömülü metin yok"
            : "PDF metin katmanı";
      return `Yalnız sayfa ${source.pageNumber} · ${methodText}`;
    }
    if (source?.scope === "image") {
      return `Görsel · ${source.method === "ocr" ? "OCR ile tanınan metin" : "Metin"}`;
    }
    return "";
  });

  function close() {
    onclose?.();
  }

  function selectScope(nextScope) {
    if (nextScope === mode) return;
    onSelectScope?.(nextScope);
  }

  function handleTabKeyDown(event, index) {
    let nextIndex = -1;
    if (event.key === "ArrowRight") nextIndex = (index + 1) % SCOPE_TABS.length;
    else if (event.key === "ArrowLeft") nextIndex = (index - 1 + SCOPE_TABS.length) % SCOPE_TABS.length;
    else if (event.key === "Home") nextIndex = 0;
    else if (event.key === "End") nextIndex = SCOPE_TABS.length - 1;
    if (nextIndex < 0) return;
    event.preventDefault();
    const nextTab = SCOPE_TABS[nextIndex];
    selectScope(nextTab.id);
    const button = event.currentTarget?.parentElement?.querySelector?.(`[data-scope-tab="${nextTab.id}"]`);
    button?.focus?.();
  }

  function submitRange(event) {
    event.preventDefault();
    onApplyRange?.(rangeDraft);
  }
</script>

{#if isOpen}
  <AppDialog
    title="Biyonik Okuma Katmanı (Bionic Reading)"
    description="İlk harfleri vurgulayarak hızlı okuma ve odaklanmayı artırır"
    size="lg"
    onclose={close}
  >
    {#if isPdfStructuredMode}
      <div class="mb-3 flex flex-col gap-2.5 border-b pb-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div
            role="tablist"
            aria-label="Biyonik okuma kapsamı"
            class="inline-flex rounded-md border bg-muted/40 p-0.5"
          >
            {#each SCOPE_TABS as tab, tabIndex (tab.id)}
              <button
                type="button"
                role="tab"
                data-scope-tab={tab.id}
                data-testid={`bionic-scope-${tab.id}`}
                aria-selected={mode === tab.id}
                tabindex={mode === tab.id ? 0 : -1}
                class="rounded-sm px-2.5 py-1 text-xs font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring {mode === tab.id ? 'bg-background text-foreground shadow-xs' : 'text-muted-foreground hover:text-foreground'}"
                onclick={() => selectScope(tab.id)}
                onkeydown={(event) => handleTabKeyDown(event, tabIndex)}
              >
                {tab.label}
              </button>
            {/each}
          </div>

          {#if mode === "current" && totalPageCount > 1 && currentSinglePage}
            <div class="flex items-center gap-1.5" data-testid="bionic-page-nav">
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={!canPrevPage}
                aria-label="Önceki sayfa"
                onclick={() => onNavigatePage?.(currentSinglePage.displayPageIndex - 1)}
              >
                Önceki
              </Button>
              <span class="px-1 text-xs text-muted-foreground">
                {currentSinglePage.pageNumber} / {totalPageCount}
              </span>
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={!canNextPage}
                aria-label="Sonraki sayfa"
                onclick={() => onNavigatePage?.(currentSinglePage.displayPageIndex + 1)}
              >
                Sonraki
              </Button>
            </div>
          {/if}
        </div>

        {#if mode === "range"}
          <form class="flex flex-col gap-1.5" onsubmit={submitRange} data-testid="bionic-range-form">
            <div class="flex flex-wrap items-end gap-2">
              <div class="grid min-w-[200px] flex-1 gap-1">
                <Label for="bionic-page-range" class="text-[11px] text-muted-foreground">
                  Sayfa aralığı (1-{totalPageCount})
                </Label>
                <Input
                  id="bionic-page-range"
                  type="text"
                  bind:value={rangeDraft}
                  placeholder="Örn: 1-5, 8"
                  aria-invalid={Boolean(reading?.rangeError)}
                  aria-describedby={reading?.rangeError ? "bionic-range-error" : undefined}
                  disabled={Boolean(reading?.loading)}
                />
              </div>
              <Button type="submit" size="sm" disabled={Boolean(reading?.loading)}>
                Uygula
              </Button>
            </div>
            {#if reading?.rangeError}
              <p id="bionic-range-error" class="text-xs text-destructive" role="alert">
                {reading.rangeError}
              </p>
            {/if}
          </form>
        {/if}

        {#if sourceLabel}
          <p class="text-xs text-muted-foreground" role="status" aria-live="polite" data-testid="bionic-source">
            {sourceLabel}
          </p>
        {/if}
      </div>

      {#if reading?.error}
        <p class="mb-3 rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert" data-testid="bionic-error">
          {reading.error}
        </p>
      {/if}

      {#if reading?.loading}
        <div class="flex items-center justify-between gap-3 rounded-md border bg-muted/30 px-3 py-3 text-xs" role="status" aria-live="polite" data-testid="bionic-loading">
          <span>Metin sayfaları yükleniyor…</span>
          {#if onCancelLoading}
            <Button type="button" variant="outline" size="sm" onclick={() => onCancelLoading?.()}>
              İptal
            </Button>
          {/if}
        </div>
      {:else if mode === "range" && pages.length === 0 && !reading?.error}
        <p class="text-xs text-muted-foreground" data-testid="bionic-range-hint">
          Okumak istediğiniz sayfaları girip Uygula'ya basın (ör. 1-5, 8).
        </p>
      {:else if pages.length === 0}
        <BionicTextBlock text={text} emptyMessage={BIONIC_EMPTY_MESSAGE} />
      {:else}
        <div class="flex flex-col gap-5" data-testid="bionic-pages">
          {#each pages as page (page.displayPageIndex)}
            {@const heading = formatBionicPageHeading(page.pageNumber, page.pageLabel)}
            <section
              class="rounded-md border border-border/70 bg-background/60 p-3.5"
              aria-label={heading}
              data-testid={`bionic-page-${page.pageNumber}`}
            >
              <header class="mb-2.5 flex flex-wrap items-center justify-between gap-2 border-b border-border/50 pb-2">
                <div class="flex flex-wrap items-center gap-2">
                  <h3 class="text-xs font-semibold text-foreground">{heading}</h3>
                  <span class="rounded bg-muted px-1.5 py-0.5 text-[11px] text-muted-foreground" data-testid={`bionic-page-source-${page.pageNumber}`}>
                    {pageMethodLabel(page.method)}
                  </span>
                </div>
                <div class="flex items-center gap-1.5">
                  {#if page.method === "empty" && canRunOcr && onRunPageOcr}
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={Boolean(page.ocrLoading)}
                      data-testid={`bionic-page-ocr-${page.pageNumber}`}
                      onclick={() => onRunPageOcr?.(page.displayPageIndex)}
                    >
                      {page.ocrLoading ? "OCR çalışıyor…" : "OCR çalıştır"}
                    </Button>
                  {/if}
                  {#if onJumpToPage}
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      data-testid={`bionic-page-jump-${page.pageNumber}`}
                      onclick={() => onJumpToPage?.(page.displayPageIndex)}
                    >
                      Sayfaya git
                    </Button>
                  {/if}
                </div>
              </header>

              {#if page.ocrError}
                <p class="mb-2 rounded bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive" role="alert">
                  {page.ocrError}
                </p>
              {/if}

              <BionicTextBlock
                text={page.text}
                emptyMessage={BIONIC_EMPTY_PAGE_MESSAGE}
                testId={pages.length === 1 && mode === "current" ? "bionic-text" : `bionic-page-text-${page.pageNumber}`}
                accessibleTestId={pages.length === 1 && mode === "current" ? "bionic-accessible-text" : `bionic-page-accessible-text-${page.pageNumber}`}
              />
            </section>
          {/each}
        </div>

        {#if reading?.hasMore}
          <div class="mt-4 flex flex-wrap items-center justify-between gap-2 border-t pt-3" data-testid="bionic-load-more-bar">
            <span class="text-xs text-muted-foreground">
              Kalan: {remainingCount} sayfa
            </span>
            <div class="flex items-center gap-2">
              {#if reading.loadingMore && onCancelLoading}
                <Button type="button" variant="outline" size="sm" onclick={() => onCancelLoading?.()}>
                  İptal
                </Button>
              {/if}
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={Boolean(reading.loadingMore)}
                data-testid="bionic-load-more"
                onclick={() => onLoadMore?.()}
              >
                {reading.loadingMore ? "Sayfalar yükleniyor…" : `Daha fazla sayfa yükle (+${nextBatchCount})`}
              </Button>
            </div>
          </div>
        {/if}
      {/if}
    {:else}
      {#if sourceLabel}
        <p class="mb-3 text-xs text-muted-foreground" data-testid="bionic-source">{sourceLabel}</p>
      {/if}
      <BionicTextBlock text={text} emptyMessage={BIONIC_EMPTY_MESSAGE} />
    {/if}
  </AppDialog>
{/if}
