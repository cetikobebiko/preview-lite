<script>
  import { open } from "@tauri-apps/plugin-dialog";
  import FeatureNotice from "./FeatureNotice.svelte";
  import { getFeaturePresentation, getRuntimeFeatureContext } from "../featureRegistry.js";
  import { startDocumentCompare } from "../pdfState.js";
  import {
    buildCompareChangeItems,
    COMPARE_KIND_LABELS,
    COMPARE_MODE_OPTIONS,
  } from "../utils/documentCompare.js";

  let { compareState, sessionId = "", contentGeneration = 0, onNavigate = () => {} } = $props();

  const presentation = getFeaturePresentation("document_compare", getRuntimeFeatureContext());
  const result = $derived(compareState.resultFor(sessionId, contentGeneration));
  const resultMode = $derived(result?.mode ?? (result?.visual ? "both" : "text"));
  const allItems = $derived(result ? buildCompareChangeItems(result) : []);
  const textItemCount = $derived(allItems.filter((item) => item.source === "text").length);
  const visualItemCount = $derived(allItems.filter((item) => item.source === "visual").length);
  const showFilterTabs = $derived(Boolean(result && resultMode === "both" && allItems.length > 0));
  const visibleItems = $derived(
    showFilterTabs && compareState.filter !== "all"
      ? allItems.filter((item) => item.source === compareState.filter)
      : allItems,
  );
  const fileName = $derived(compareState.otherPath.split(/[\\/]/).pop() ?? "");
  let pickError = $state("");

  async function chooseFile() {
    pickError = "";
    try {
      const selected = await open({ multiple: false, filters: [{ name: "PDF", extensions: ["pdf"] }] });
      if (typeof selected === "string") compareState.otherPath = selected;
    } catch (error) {
      pickError = `Dosya seçilemedi: ${error?.message ?? error}`;
    }
  }

  function compare() {
    void compareState.run(startDocumentCompare, sessionId, contentGeneration);
  }

  function count(kind) {
    return result?.changes?.filter((change) => change.kind === kind).length ?? 0;
  }

  function formatSizeHint(currentPt, otherPt) {
    if (!Array.isArray(currentPt) || !Array.isArray(otherPt)) return "";
    const cur = `${Math.round(currentPt[0])}×${Math.round(currentPt[1])} pt`;
    const oth = `${Math.round(otherPt[0])}×${Math.round(otherPt[1])} pt`;
    return ` (${cur} ↔ ${oth})`;
  }

  function activateItem(item) {
    compareState.selectItem(item.id);
    onNavigate(item.pageIndex);
  }
</script>

<div class="flex h-full flex-col gap-3 p-3 text-[13px]">
  <FeatureNotice featureId="document_compare" compact />

  <div class="flex flex-col gap-2 rounded-md border bg-card p-3">
    <div class="flex items-center gap-2">
      <button type="button" class="rounded-md border px-2 py-1 text-xs hover:bg-muted" onclick={chooseFile} disabled={compareState.isComparing}>
        PDF seç…
      </button>
      <span class="min-w-0 flex-1 truncate text-xs text-muted-foreground" title={compareState.otherPath}>
        {fileName || "Karşılaştırılacak dosya seçilmedi"}
      </span>
    </div>
    <fieldset class="flex flex-col gap-1 text-xs" disabled={compareState.isComparing}>
      <legend class="mb-1 text-muted-foreground">Açık belge</legend>
      <label class="flex items-center gap-2">
        <input type="radio" name="compare-role" checked={!compareState.currentIsOld} onchange={() => (compareState.currentIsOld = false)} />
        Yeni sürüm (seçilen dosya eski)
      </label>
      <label class="flex items-center gap-2">
        <input type="radio" name="compare-role" checked={compareState.currentIsOld} onchange={() => (compareState.currentIsOld = true)} />
        Eski sürüm (seçilen dosya yeni)
      </label>
    </fieldset>
    <fieldset class="flex flex-col gap-1 text-xs" disabled={compareState.isComparing}>
      <legend class="mb-1 text-muted-foreground">Karşılaştırma türü</legend>
      {#each COMPARE_MODE_OPTIONS as option (option.value)}
        <label class="flex items-center gap-2">
          <input
            type="radio"
            name="compare-mode"
            value={option.value}
            checked={compareState.mode === option.value}
            onchange={() => (compareState.mode = option.value)}
          />
          {option.label}
        </label>
      {/each}
    </fieldset>
    {#if compareState.isComparing}
      <button type="button" class="rounded-md border px-2 py-1.5 text-xs font-medium hover:bg-muted" onclick={() => compareState.cancel()}>
        Karşılaştırılıyor… İptal et
      </button>
    {:else}
      <button
        type="button"
        class="rounded-md bg-primary px-2 py-1.5 text-xs font-medium text-primary-foreground disabled:opacity-50"
        onclick={compare}
        disabled={!compareState.otherPath || !sessionId || !presentation.runnable}
      >Karşılaştır</button>
    {/if}
  </div>

  {#if pickError || compareState.error}
    <p class="rounded-md border border-destructive/30 bg-destructive/10 p-2 text-xs text-destructive">{pickError || compareState.error}</p>
  {/if}

  {#if result}
    <div class="flex flex-col gap-1.5 text-xs">
      {#if resultMode !== "visual"}
        <div>
          {#if result.totalChanges === 0}
            <p class="font-medium">Metin farkı bulunamadı.</p>
          {:else}
            <p class="font-medium">{result.totalChanges} değişiklik: {count("replaced")} değişti, {count("inserted")} eklendi, {count("deleted")} silindi{result.totalChanges > result.changes.length ? " (gösterilenler)" : ""}.</p>
          {/if}
          {#if result.oldWords === 0 || result.newWords === 0}
            <p class="mt-1 text-warning-foreground">
              {#if resultMode === "text"}
                {result.oldWords === 0 ? "Eski" : "Yeni"} sürümde metin bulunamadı; belge taranmış olabilir. Görsel farkları görmek için "Metin + Görsel" veya "Yalnız Görsel" modunu deneyin.
              {:else}
                {result.oldWords === 0 ? "Eski" : "Yeni"} sürümde metin bulunamadı; belge taranmış olabilir. Görsel karşılaştırma sonuçları aşağıda raporlandı.
              {/if}
            </p>
          {/if}
          {#if result.totalChanges > result.changes.length}
            <p class="mt-1 text-warning-foreground">İlk {result.changes.length} değişiklik gösteriliyor.</p>
          {/if}
        </div>
      {/if}

      {#if result.visual}
        <div class="compare-visual-summary">
          {#if result.visual.totalRegions === 0 && result.visual.sizeMismatchPages === 0}
            <p class="font-medium">Görsel fark bulunamadı ({result.visual.comparedPages} eşleşen sayfa incelendi).</p>
          {:else if result.visual.totalRegions === 0 && result.visual.sizeMismatchPages > 0}
            <p class="font-medium">Piksel fark bölgesi bulunamadı; {result.visual.sizeMismatchPages} sayfada boyut farkı var.</p>
          {:else}
            <p class="font-medium">{result.visual.changedPages} sayfada {result.visual.totalRegions} görsel fark bölgesi bulundu.</p>
          {/if}
          {#if result.visual.sizeMismatchPages > 0}
            <p class="mt-1 text-warning-foreground">{result.visual.sizeMismatchPages} sayfada sayfa boyutu uyuşmazlığı tespit edildi.</p>
          {/if}
          {#if result.visual.extraPagesInCurrent > 0}
            <p class="mt-1 flex flex-wrap items-center gap-1.5 text-muted-foreground">
              <span>Açık belgede eşleşmeyen {result.visual.extraPagesInCurrent} fazla sayfa var.</span>
              <button
                type="button"
                class="rounded border px-1.5 py-0.5 text-[11px] font-medium text-foreground hover:bg-muted"
                onclick={() => onNavigate(result.visual.totalPairedPages)}
              >
                Sayfa {result.visual.totalPairedPages + 1}'e git
              </button>
            </p>
          {/if}
          {#if result.visual.extraPagesInOther > 0}
            <p class="mt-1 text-muted-foreground">Seçilen dosyada eşleşmeyen {result.visual.extraPagesInOther} fazla sayfa var.</p>
          {/if}
          {#if result.visual.truncatedPages}
            <p class="mt-1 text-warning-foreground">Görsel karşılaştırma ilk {result.visual.comparedPages} eşleşen sayfa (üst sınır 200) ile sınırlandı; toplam {result.visual.totalPairedPages} eşleşen sayfa var.</p>
          {/if}
          {#if result.visual.truncatedRegions}
            <p class="mt-1 text-warning-foreground">Görsel fark bölgeleri üst sınıra ulaştığı için kısaltıldı (toplam {result.visual.totalRegions} bölge).</p>
          {/if}
        </div>
      {/if}
    </div>

    {#if showFilterTabs}
      <div class="flex gap-1" role="group" aria-label="Fark filtresi">
        <button
          type="button"
          class="compare-filter-tab flex-1 rounded-md border px-2 py-1 text-xs font-medium"
          class:is-selected={compareState.filter === "all"}
          aria-pressed={compareState.filter === "all" ? "true" : "false"}
          onclick={() => (compareState.filter = "all")}
        >Tümü ({allItems.length})</button>
        <button
          type="button"
          class="compare-filter-tab flex-1 rounded-md border px-2 py-1 text-xs font-medium"
          class:is-selected={compareState.filter === "text"}
          aria-pressed={compareState.filter === "text" ? "true" : "false"}
          onclick={() => (compareState.filter = "text")}
        >Metin ({textItemCount})</button>
        <button
          type="button"
          class="compare-filter-tab flex-1 rounded-md border px-2 py-1 text-xs font-medium"
          class:is-selected={compareState.filter === "visual"}
          aria-pressed={compareState.filter === "visual" ? "true" : "false"}
          onclick={() => (compareState.filter = "visual")}
        >Görsel ({visualItemCount})</button>
      </div>
    {/if}

    <ol class="flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto">
      {#each visibleItems as item (item.id)}
        {@const isActive = compareState.activeItemId === item.id}
        <li>
          <button
            type="button"
            class="compare-change w-full rounded-md border p-2 text-left hover:bg-muted"
            class:is-active={isActive}
            data-source={item.source}
            data-kind={item.kind}
            aria-pressed={isActive ? "true" : "false"}
            onclick={() => activateItem(item)}
          >
            <span class="flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
              <span class="flex flex-wrap items-center gap-1.5">
                <span class="kind font-medium">{COMPARE_KIND_LABELS[item.kind]}</span>
                {#if item.source === "visual" && item.sizeMismatch}
                  <span class="size-badge">Boyut farkı</span>
                {/if}
              </span>
              {#if item.source === "text"}
                <span>Sayfa {item.pageIndex + 1}{item.otherPageIndex !== item.pageIndex ? ` · seçilen dosyada ${item.otherPageIndex + 1}` : ""}</span>
              {:else}
                <span>Sayfa {item.pageIndex + 1}{item.regionIndex !== null ? ` · Bölge ${item.regionIndex + 1}` : ""}</span>
              {/if}
            </span>
            {#if item.source === "text"}
              {#if item.oldText}<span class="block break-words line-through decoration-red-500/70">{item.oldText}</span>{/if}
              {#if item.newText}<span class="block break-words text-green-700 dark:text-green-400">{item.newText}</span>{/if}
            {:else if item.regionIndex !== null}
              <span class="mt-0.5 block text-xs text-muted-foreground">
                Piksel fark bölgesi {item.regionIndex + 1} / {item.totalPageRegions}{item.sizeMismatch ? formatSizeHint(item.currentPageSizePt, item.otherPageSizePt) : ""}
              </span>
            {:else if item.sizeMismatch}
              <span class="mt-0.5 block text-xs text-muted-foreground">
                Sayfa boyutu farklı{formatSizeHint(item.currentPageSizePt, item.otherPageSizePt)}
              </span>
            {/if}
          </button>
        </li>
      {/each}
    </ol>
  {/if}
</div>

<style>
  .compare-change[data-kind="inserted"] .kind { color: rgb(22 163 74); }
  .compare-change[data-kind="deleted"] .kind { color: rgb(220 38 38); }
  .compare-change[data-kind="replaced"] .kind { color: rgb(37 99 235); }
  .compare-change[data-kind="visual"] .kind {
    display: inline-block;
    padding: 1px 6px;
    border-radius: 9999px;
    background: rgb(147 51 234 / 0.14);
    color: rgb(126 34 206);
  }
  .size-badge {
    display: inline-block;
    padding: 1px 6px;
    border-radius: 9999px;
    background: rgb(245 158 11 / 0.16);
    color: rgb(180 83 9);
    font-size: 10px;
    font-weight: 600;
  }
  .compare-change.is-active {
    border-color: rgb(37 99 235);
    box-shadow: 0 0 0 1px rgb(37 99 235 / 0.4);
    background: rgb(37 99 235 / 0.06);
  }
  .compare-change[data-source="visual"].is-active {
    border-color: rgb(147 51 234);
    box-shadow: 0 0 0 1px rgb(147 51 234 / 0.45);
    background: rgb(147 51 234 / 0.08);
  }
  .compare-filter-tab.is-selected {
    border-color: var(--primary, rgb(37 99 235));
    background: rgb(37 99 235 / 0.1);
    color: var(--primary, rgb(37 99 235));
  }
</style>
