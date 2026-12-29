<script>
  import AppDialog from "./AppDialog.svelte";
  import PageBoxPreview from "./PageBoxPreview.svelte";
  import { Input } from "$lib/components/ui/input";
  import { Label } from "$lib/components/ui/label";
  import { Button } from "$lib/components/ui/button";
  import { setPageBoxes } from "../pdfState.js";
  import { getSessionPageBoxes } from "../services/backend/session.js";
  import { isSignatureLossDeclined } from "../services/signatureLossGuard.js";
  import {
    PAGE_BOX_KINDS,
    PAGE_BOX_SOURCES,
    buildPageBoxEdit,
    formatBox,
    fromUserUnits,
    marginsFromNormalized,
    pagesForScope,
    roundForInput,
  } from "../services/pageBoxes.js";

  let {
    sessionId = "",
    contentGeneration = 0,
    pageCount = 0,
    pageOrder = [],
    currentPageIndex = 0,
    editable = true,
    readOnlyMessage = "",
    onsaved,
    onclose,
  } = $props();

  const segmentClass = "rounded-[5px] py-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-xs";
  const MODES = [
    { value: "margins", label: "Kenar payı" },
    { value: "draw", label: "Çiz" },
    { value: "content", label: "Boşluğu kırp" },
    { value: "clear", label: "Kalıtılana dön" },
  ];
  const SCOPES = [
    { value: "current", label: "Bu sayfa" },
    { value: "all", label: "Tümü" },
    { value: "odd", label: "Tek" },
    { value: "even", label: "Çift" },
    { value: "range", label: "Aralık" },
  ];
  // Plans that measure content render every page; beyond this many pages only the preview page
  // is planned before applying (the worker still checks every page when the edit is applied).
  const CONTENT_PLAN_PAGE_LIMIT = 20;
  const PLAN_DEBOUNCE_MS = 300;

  let box = $state("crop");
  let mode = $state("margins");
  let scope = $state("current");
  let rangeText = $state("1");
  let unit = $state("pt");
  let margins = $state({ top: 0, right: 0, bottom: 0, left: 0 });
  let drawnRect = $state(null);
  let contentMargin = $state(0);

  let layout = $state(null);
  let loadError = $state("");
  let plan = $state(null);
  let planning = $state(false);
  let planError = $state("");
  let saving = $state(false);
  let error = $state("");

  const selection = $derived(pagesForScope(scope, { current: currentPageIndex, pageCount, pageOrder, rangeText }));
  const previewPage = $derived(
    selection.ok && !selection.pages.includes(currentPageIndex) ? selection.pages[0] : currentPageIndex,
  );
  const info = $derived(layout?.pages?.find((page) => page.pageIndex === previewPage) ?? null);
  const userUnit = $derived(info?.userUnit ?? 1);
  const built = $derived(
    selection.ok
      ? buildPageBoxEdit({ pages: selection.pages, box, mode, margins, unit, userUnit, rect: drawnRect, contentMargin })
      : { ok: false, error: selection.error },
  );
  const currentBoxes = $derived(info ? {
    media: info.media.normalized,
    crop: info.crop.normalized,
    bleed: info.bleed.normalized,
    trim: info.trim.normalized,
    art: info.art.normalized,
  } : {});
  const previewPlan = $derived(plan?.pages?.find((page) => page.pageIndex === previewPage) ?? null);
  const proposed = $derived(previewPlan?.[box]?.normalized ?? (mode === "draw" && drawnRect ? [drawnRect.x, drawnRect.y, drawnRect.width, drawnRect.height] : null));
  const warnings = $derived([...new Set((plan?.pages ?? []).flatMap((page) => page.warnings.map((warning) => `Sayfa ${page.pageIndex + 1}: ${warning}`)))]);
  const planLimited = $derived(mode === "content" && selection.ok && selection.pages.length > CONTENT_PLAN_PAGE_LIMIT);
  const documentEditable = $derived(editable && layout?.editable === true);
  const canApply = $derived(
    documentEditable && Boolean(sessionId) && built.ok && !saving && !planning && plan?.accepted === true,
  );

  // The preview page's boxes.
  $effect(() => {
    const request = { sessionId, contentGeneration, page: previewPage };
    layout = null;
    if (!request.sessionId || !Number.isInteger(request.page)) return;
    let cancelled = false;
    loadError = "";
    getSessionPageBoxes(request.sessionId, request.contentGeneration, { pages: [request.page] })
      .then((result) => { if (!cancelled) layout = result; })
      .catch((e) => {
        if (!cancelled) {
          layout = null;
          loadError = `Sayfa kutuları okunamadı: ${e?.message ?? e}`;
        }
      });
    return () => { cancelled = true; };
  });

  // Margin fields start from the edited box's current place on the preview page.
  $effect(() => {
    const current = info?.[box];
    if (!current?.normalized || !info) return;
    const from = marginsFromNormalized(current.normalized, info.displaySize);
    const convert = (value) => roundForInput(fromUserUnits(value, unit, info.userUnit));
    margins = { top: convert(from.top), right: convert(from.right), bottom: convert(from.bottom), left: convert(from.left) };
  });

  // The plan of the edit (not applied): accepted, errors, warnings, resulting boxes.
  $effect(() => {
    const request = { sessionId, contentGeneration, built, previewPage, limited: planLimited };
    plan = null;
    planError = "";
    if (!request.sessionId || !request.built.ok || !documentEditable) {
      planning = false;
      return;
    }
    const edit = request.limited ? { ...request.built.edit, pages: [request.previewPage] } : request.built.edit;
    let cancelled = false;
    planning = true;
    const timer = setTimeout(() => {
      getSessionPageBoxes(request.sessionId, request.contentGeneration, { pages: [request.previewPage], edit })
        .then((result) => { if (!cancelled) plan = result?.plan ?? null; })
        .catch((e) => { if (!cancelled) planError = `Önizleme hesaplanamadı: ${e?.message ?? e}`; })
        .finally(() => { if (!cancelled) planning = false; });
    }, PLAN_DEBOUNCE_MS);
    return () => { cancelled = true; clearTimeout(timer); };
  });

  function selectBox(value) {
    box = value;
    drawnRect = null;
    error = "";
  }

  function selectMode(value) {
    mode = value;
    drawnRect = null;
    error = "";
  }

  async function apply() {
    if (!canApply) return;
    saving = true;
    error = "";
    try {
      const snapshot = await setPageBoxes(sessionId, contentGeneration, built.edit);
      onsaved?.(snapshot);
      onclose?.();
    } catch (e) {
      if (!isSignatureLossDeclined(e)) error = e?.message ?? String(e);
    } finally {
      saving = false;
    }
  }

  function close() {
    if (!saving) onclose?.();
  }
</script>

<AppDialog title="Sayfa Kutuları" description="CropBox, BleedBox, TrimBox ve ArtBox; belgeye artımlı yazılır, içerik değişmez. MediaBox düzenlenmez." size="lg" dismissible={!saving} onclose={close}>
  <div class="grid gap-4 md:grid-cols-[minmax(0,1fr)_minmax(0,1.2fr)]">
    <div class="grid content-start gap-2">
      <PageBoxPreview
        {sessionId}
        {contentGeneration}
        pageIndex={previewPage}
        boxes={currentBoxes}
        {proposed}
        highlight={box}
        drawEnabled={mode === "draw" && documentEditable}
        ondraw={(rect) => { drawnRect = rect; }}
      />
      <p class="text-[11px] text-muted-foreground">Önizleme: sayfa {previewPage + 1}{info && info.userUnit !== 1 ? ` · /UserUnit ${info.userUnit}` : ""}</p>
      {#if info}
        <table class="w-full text-[11px]" aria-label="Geçerli kutular">
          <tbody>
            {#each [{ value: "media", label: "MediaBox" }, ...PAGE_BOX_KINDS] as kind (kind.value)}
              <tr class:font-semibold={kind.value === box}>
                <td class="pr-2">{kind.label}</td>
                <td class="pr-2 text-muted-foreground">{PAGE_BOX_SOURCES[info[kind.value].source] ?? info[kind.value].source}</td>
                <td>{formatBox(info[kind.value].rect, unit, info.userUnit)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {/if}
    </div>

    <div class="grid content-start gap-3">
      {#if !editable}
        <p class="rounded-md bg-warning px-3 py-2 text-xs text-warning-foreground">{readOnlyMessage || "Belge salt okunur açıldı; sayfa kutuları değiştirilemez."}</p>
      {:else if layout && !layout.editable}
        <p class="rounded-md bg-warning px-3 py-2 text-xs text-warning-foreground">{layout.reason}</p>
      {/if}
      {#if loadError}
        <p class="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert">{loadError}</p>
      {/if}

      <div class="grid grid-cols-4 gap-0.5 rounded-md bg-black/5 p-0.5 dark:bg-white/10" role="group" aria-label="Kutu">
        {#each PAGE_BOX_KINDS as kind (kind.value)}
          <button type="button" class={segmentClass} aria-pressed={box === kind.value} title={kind.hint} onclick={() => selectBox(kind.value)}>{kind.label}</button>
        {/each}
      </div>
      <div class="grid grid-cols-4 gap-0.5 rounded-md bg-black/5 p-0.5 dark:bg-white/10" role="group" aria-label="Düzenleme türü">
        {#each MODES as item (item.value)}
          <button type="button" class={segmentClass} aria-pressed={mode === item.value} onclick={() => selectMode(item.value)}>{item.label}</button>
        {/each}
      </div>

      <div class="flex items-center gap-3 text-xs">
        <span class="text-[11px] text-muted-foreground">Birim</span>
        <label class="flex items-center gap-1"><input type="radio" name="box-unit" checked={unit === "pt"} onchange={() => { unit = "pt"; }} /> pt</label>
        <label class="flex items-center gap-1"><input type="radio" name="box-unit" checked={unit === "mm"} onchange={() => { unit = "mm"; }} /> mm</label>
      </div>

      {#if mode === "margins"}
        <p class="text-[11px] text-muted-foreground">Görüntülenen sayfanın kenarlarından içeri doğru pay; negatif değer dışarı taşar (MediaBox içinde kalmalı).</p>
        <div class="grid grid-cols-4 gap-2">
          {#each [["top", "Üst"], ["right", "Sağ"], ["bottom", "Alt"], ["left", "Sol"]] as [side, label] (side)}
            <div class="grid gap-1">
              <Label for="box-margin-{side}" class="text-[11px] text-muted-foreground">{label} ({unit})</Label>
              <Input id="box-margin-{side}" type="number" step="0.5" bind:value={margins[side]} disabled={saving} />
            </div>
          {/each}
        </div>
      {:else if mode === "draw"}
        <p class="text-[11px] text-muted-foreground">Önizlemede sürükleyerek {PAGE_BOX_KINDS.find((kind) => kind.value === box)?.label} dikdörtgenini çizin. Toplu uygulamada her sayfada aynı göreli konum kullanılır.</p>
      {:else if mode === "content"}
        <p class="text-[11px] text-muted-foreground">Kutu, sayfada boş olmayan piksellerin sınırına çekilir; açıklamalar ve form alanları sayılmaz. Her sayfa ayrı ölçülür.</p>
        <div class="grid max-w-40 gap-1">
          <Label for="box-content-margin" class="text-[11px] text-muted-foreground">İçerik çevresinde pay ({unit})</Label>
          <Input id="box-content-margin" type="number" min="0" step="0.5" bind:value={contentMargin} disabled={saving} />
        </div>
      {:else}
        <p class="text-[11px] text-muted-foreground">Sayfanın kendi değeri kaldırılır: CropBox kalıtılan değere ya da MediaBox'a, diğerleri CropBox'a döner.</p>
      {/if}

      <div class="grid gap-1.5">
        <span class="text-[11px] text-muted-foreground">Sayfalar</span>
        <div class="flex flex-wrap items-center gap-3 text-xs">
          {#each SCOPES as item (item.value)}
            <label class="flex items-center gap-1"><input type="radio" name="box-pages" checked={scope === item.value} onchange={() => { scope = item.value; }} /> {item.label}</label>
          {/each}
          <Input class="h-8 max-w-40" type="text" bind:value={rangeText} placeholder="1-3, 5" disabled={scope !== "range"} aria-label="Sayfa aralığı" />
        </div>
      </div>

      {#if !built.ok}
        <p class="text-xs text-muted-foreground">{built.error}</p>
      {/if}
      {#if planning}
        <p class="text-xs text-muted-foreground">Önizleme hesaplanıyor…</p>
      {/if}
      {#if planLimited}
        <p class="text-[11px] text-muted-foreground">Önizleme yalnız bu sayfa için; uygulama seçilen bütün sayfaları ölçer ve denetler.</p>
      {/if}
      {#if planError}
        <p class="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert">{planError}</p>
      {/if}
      {#if plan && !plan.accepted}
        <ul class="grid gap-1 rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert" aria-label="Reddedilme nedenleri">
          {#each plan.errors as message, index (index)}<li>{message}</li>{/each}
        </ul>
      {/if}
      {#if warnings.length}
        <ul class="grid max-h-28 gap-1 overflow-auto rounded-md bg-warning px-3 py-2 text-xs text-warning-foreground" aria-label="Uyarılar">
          {#each warnings.slice(0, 20) as message, index (index)}<li>{message}</li>{/each}
        </ul>
      {/if}
      {#if error}
        <p class="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert">{error}</p>
      {/if}
    </div>
  </div>
  {#snippet footer()}
    <Button variant="outline" size="sm" onclick={close} disabled={saving}>Kapat</Button>
    <Button size="sm" onclick={apply} disabled={!canApply}>{saving ? "Uygulanıyor…" : "Uygula"}</Button>
  {/snippet}
</AppDialog>
