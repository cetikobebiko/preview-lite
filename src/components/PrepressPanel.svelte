<script>
  import { onDestroy, untrack } from "svelte";
  import {
    generateSessionRgbDerivedCoveragePreview,
    generateSessionRgbDerivedProcessPreview,
    inspectSessionPrintResources,
  } from "../services/backend/prepress.js";
  import FeatureNotice from "./FeatureNotice.svelte";
  import PdfXReadinessSection from "./PdfXReadinessSection.svelte";

  const SUMMARY_STATUS_LABELS = Object.freeze({
    findings_detected: "Gözlem saptandı",
    no_findings_in_implemented_checks: "Uygulanan kontrollerde gözlem yok",
    inspection_incomplete: "İnceleme eksik tamamlandı",
    inspection_failed: "İnceleme başarısız",
  });

  const USAGE_STATUS_LABELS = Object.freeze({
    used_in_content: "İçerikte kullanıldı",
    defined_not_observed_used: "Yalnız tanımlı (kullanım gözlenmedi)",
    usage_incomplete: "Kullanım eksik",
    usage_not_checked: "Kullanım denetlenmedi",
  });

  const ENCRYPTION_STATUS_LABELS = Object.freeze({
    not_encrypted: "Şifresiz",
    decrypted_owner_only: "Şifreli (sahip parolalı — çözüldü)",
    decrypted_with_credential: "Şifreli (oturum parolasıyla çözüldü)",
    credential_required: "Şifreli — parola gerekli (inceleme eksik)",
    credential_rejected: "Şifreli — parola reddedildi (inceleme eksik)",
    decryption_unsupported: "Şifreli — desteklenmeyen şifreleme (inceleme eksik)",
  });

  const UNDECRYPTED_STATUSES = new Set([
    "credential_required",
    "credential_rejected",
    "decryption_unsupported",
  ]);

  const USAGE_FILTERS = Object.freeze([
    { id: "all", label: "Tümü" },
    { id: "used_in_content", label: "İçerikte kullanılan" },
    { id: "defined_not_observed_used", label: "Yalnız tanımlı" },
    { id: "incomplete_or_unchecked", label: "Eksik / denetlenmedi" },
  ]);

  let {
    scale = 1.5, sessionId = "", pageIndex = -1, contentGeneration = 0, isDocumentReady = false,
    onprocessPreviewReady, oncoveragePreviewReady, onchannelsChanged,
  } = $props();
  let report = $state(null), reportError = $state(""), reportHandle = $state(null), reportRequestId = $state("");
  let processResult = $state(null), processError = $state(""), processHandle = $state(null), processRequestId = $state("");
  let coverageResult = $state(null), coverageError = $state(""), coverageHandle = $state(null), coverageRequestId = $state("");
  let thresholdPercent = $state(300);
  let channels = $state({ c: true, m: true, y: true, k: true });
  let usageFilter = $state("all");
  let observedContext = "";
  let destroyed = false;
  let fallbackRequestSequence = 0;

  function matchesUsageFilter(status, filter) {
    if (filter === "all") return true;
    if (filter === "incomplete_or_unchecked") {
      return status === "usage_incomplete" || status === "usage_not_checked";
    }
    return status === filter;
  }

  function formatPages(pages) {
    if (!Array.isArray(pages) || pages.length === 0) return "";
    const shown = pages.slice(0, 6).map((index) => index + 1).join(", ");
    const remaining = pages.length - 6;
    return remaining > 0 ? `s. ${shown} (+${remaining})` : `s. ${shown}`;
  }

  function usageDetail(item) {
    if (item.usageStatus === "used_in_content") {
      const pages = formatPages(item.usedPages);
      return pages ? `${item.usageCount} kullanım · ${pages}` : `${item.usageCount} kullanım`;
    }
    const pages = formatPages(item.affectedPages);
    return pages ? `tanım ${pages}` : "";
  }

  const canUsePage = $derived(isDocumentReady && typeof sessionId === "string" && sessionId.length > 0 && Number.isSafeInteger(contentGeneration) && contentGeneration >= 0 && Number.isInteger(pageIndex) && pageIndex >= 0);
  const currentPageBoxes = $derived(report?.pageBoxes?.find((entry) => entry.physicalPageIndex === pageIndex) ?? null);
  const encryptionStatus = $derived(report?.documentFacts?.encryptionStatus ?? "not_encrypted");
  const isUndecrypted = $derived(UNDECRYPTED_STATUSES.has(encryptionStatus));
  const isIncomplete = $derived(Boolean(report && (report.truncated || report.summaryStatus === "inspection_incomplete" || (report.coverage?.incompleteAreas?.length ?? 0) > 0)));
  const filteredColorSpaces = $derived((report?.colorSpaces ?? []).filter((item) => matchesUsageFilter(item.usageStatus, usageFilter)));
  const filteredSpotColors = $derived((report?.spotColors ?? []).filter((item) => matchesUsageFilter(item.usageStatus, usageFilter)));
  const filteredTransparency = $derived((report?.transparency ?? []).filter((item) => matchesUsageFilter(item.usageStatus, usageFilter)));
  const filteredFonts = $derived((report?.fonts ?? []).filter((item) => matchesUsageFilter(item.usageStatus, usageFilter)));
  const usageCounts = $derived.by(() => {
    const items = [
      ...(report?.colorSpaces ?? []),
      ...(report?.spotColors ?? []),
      ...(report?.transparency ?? []),
      ...(report?.fonts ?? []),
    ];
    let used = 0, definedOnly = 0, incompleteOrUnchecked = 0;
    for (const item of items) {
      if (item.usageStatus === "used_in_content") used += 1;
      else if (item.usageStatus === "defined_not_observed_used") definedOnly += 1;
      else incompleteOrUnchecked += 1;
    }
    return { total: items.length, used, definedOnly, incompleteOrUnchecked };
  });

  $effect(() => {
    const context = canUsePage ? `${sessionId}\u0000${contentGeneration}\u0000${pageIndex}` : "";
    if (context !== observedContext) {
      observedContext = context;
      untrack(() => resetAll());
    }
  });

  function nextRequestId(prefix) {
    fallbackRequestSequence += 1;
    return globalThis.crypto?.randomUUID?.() ?? `${prefix}-${Date.now()}-${fallbackRequestSequence}`;
  }
  function snapshot(requestId) { return { sessionId, contentGeneration, physicalPageIndex: pageIndex, requestId }; }
  function isCurrent(expected, currentRequestId) {
    return !destroyed && canUsePage && expected.requestId === currentRequestId && expected.sessionId === sessionId && expected.contentGeneration === contentGeneration && expected.physicalPageIndex === pageIndex;
  }
  function cancelHandle(handle) { if (handle?.cancel) void handle.cancel().catch(() => {}); }
  function clearProcess(emit = true) {
    const clearIdentity = processResult?.identity ?? null;
    cancelHandle(processHandle); processHandle = null; processRequestId = ""; processResult = null;
    channels = { c: true, m: true, y: true, k: true };
    if (emit && clearIdentity) onprocessPreviewReady?.({ ...clearIdentity, result: null });
  }
  function clearCoverage(emit = true) {
    const clearIdentity = coverageResult?.identity ?? null;
    cancelHandle(coverageHandle); coverageHandle = null; coverageRequestId = ""; coverageResult = null;
    if (emit && clearIdentity) oncoveragePreviewReady?.({ ...clearIdentity, result: null });
  }
  function resetAll() {
    cancelHandle(reportHandle); reportHandle = null; reportRequestId = ""; report = null; reportError = ""; usageFilter = "all";
    processError = ""; coverageError = ""; clearProcess(); clearCoverage();
  }

  async function inspectResources() {
    if (!canUsePage) return;
    cancelHandle(reportHandle);
    const requestId = nextRequestId("inspection"), expected = snapshot(requestId);
    reportRequestId = requestId; reportError = "";
    reportHandle = inspectSessionPrintResources(sessionId, contentGeneration, pageIndex, requestId);
    const handle = reportHandle;
    try { const value = await handle.promise; if (isCurrent(expected, reportRequestId)) report = value; }
    catch (error) { if (isCurrent(expected, reportRequestId)) reportError = error instanceof Error ? error.message : String(error); }
    finally { if (isCurrent(expected, reportRequestId)) reportHandle = null; }
  }

  async function generateProcessPreview() {
    if (!canUsePage) return;
    clearCoverage(); cancelHandle(processHandle);
    const requestId = nextRequestId("process"), expected = snapshot(requestId);
    processRequestId = requestId; processError = "";
    processHandle = generateSessionRgbDerivedProcessPreview(sessionId, contentGeneration, pageIndex, requestId, scale);
    const handle = processHandle;
    try {
      const value = await handle.promise;
      if (!isCurrent(expected, processRequestId)) return;
      processResult = value; onprocessPreviewReady?.({ result: value, channels, ...expected });
    } catch (error) { if (isCurrent(expected, processRequestId)) processError = error instanceof Error ? error.message : String(error); }
    finally { if (isCurrent(expected, processRequestId)) processHandle = null; }
  }

  async function generateCoveragePreview() {
    if (!canUsePage) return;
    clearProcess(); cancelHandle(coverageHandle);
    const requestId = nextRequestId("coverage"), expected = snapshot(requestId);
    coverageRequestId = requestId; coverageError = "";
    coverageHandle = generateSessionRgbDerivedCoveragePreview(sessionId, contentGeneration, pageIndex, requestId, Number(thresholdPercent), scale);
    const handle = coverageHandle;
    try {
      const value = await handle.promise;
      if (!isCurrent(expected, coverageRequestId)) return;
      coverageResult = value; oncoveragePreviewReady?.({ result: value, ...expected });
    } catch (error) { if (isCurrent(expected, coverageRequestId)) coverageError = error instanceof Error ? error.message : String(error); }
    finally { if (isCurrent(expected, coverageRequestId)) coverageHandle = null; }
  }

  function toggleChannel(channel) {
    if (!processResult) return;
    channels = { ...channels, [channel]: !channels[channel] };
    onchannelsChanged?.({ channels, sessionId, contentGeneration, physicalPageIndex: pageIndex, requestId: processResult.identity.requestId });
  }
  function filterCount(id) {
    if (id === "all") return usageCounts.total;
    if (id === "used_in_content") return usageCounts.used;
    if (id === "defined_not_observed_used") return usageCounts.definedOnly;
    return usageCounts.incompleteOrUnchecked;
  }
  const boxText = (box) => box?.coordinates ? box.coordinates.map((value) => value.toFixed(2)).join(", ") : "Yok";

  onDestroy(() => { destroyed = true; resetAll(); });
</script>

<div class="prepress-panel">
  <section>
    <h4>Print Resource Inspection</h4>
    <FeatureNotice featureId="print_resource_inspection" />
    <button type="button" onclick={inspectResources} disabled={!canUsePage || Boolean(reportHandle)}>{reportHandle ? "İnceleniyor..." : "PDF kaynaklarını incele"}</button>
    {#if reportError}<p class="error" role="alert">{reportError}</p>{/if}
    {#if report}
      <div class="report" data-summary-status={report.summaryStatus} data-encryption-status={encryptionStatus}>
        <p>
          <strong>Özet:</strong>
          {SUMMARY_STATUS_LABELS[report.summaryStatus] ?? report.summaryStatus}
          <span class="code-tag">{report.summaryStatus}</span>
        </p>
        <p>
          <strong>PDF:</strong> {report.documentFacts.pdfVersion} · {report.documentFacts.pageCount} sayfa ·
          <span class="encryption-badge" class:encrypted-ok={report.documentFacts.encrypted && !isUndecrypted} class:encrypted-blocked={isUndecrypted}>
            {ENCRYPTION_STATUS_LABELS[encryptionStatus] ?? encryptionStatus}
          </span>
        </p>
        <p><strong>Conformance claim:</strong> false</p>
        <p class="disclaimer">
          İçerik akışı kullanımı ve kaynak tanımları gözlemlenir; RIP/CMM, görünürlük/kırpma, gerçek mürekkep ölçümü veya PDF/X uygunluk doğrulaması değildir.
        </p>

        {#if isUndecrypted}
          <div class="incomplete-banner" role="status" data-testid="encryption-incomplete-banner">
            Şifreli PDF çözülemediği için yapısal ve içerik akışı incelemesi tamamlanamadı ({ENCRYPTION_STATUS_LABELS[encryptionStatus] ?? encryptionStatus}). Boş liste temiz sonuç anlamına gelmez.
          </div>
        {:else if isIncomplete}
          <div class="incomplete-banner" role="status" data-testid="inspection-incomplete-banner">
            İnceleme bütçe sınırı, döngü veya ayrıştırma hatası nedeniyle eksik tamamlandı{#if report.truncated} (kısaltıldı){/if}. Eksik alanlar nedeniyle kaynak kullanım durumu kesin değildir.
          </div>
        {/if}

        <div class="filter-bar" role="group" aria-label="Kullanım durumu filtresi">
          {#each USAGE_FILTERS as option (option.id)}
            <button
              type="button"
              class="filter-chip"
              class:active={usageFilter === option.id}
              aria-pressed={usageFilter === option.id}
              onclick={() => { usageFilter = option.id; }}
            >
              {option.label} ({filterCount(option.id)})
            </button>
          {/each}
        </div>

        <h5>Renk uzayları ({filteredColorSpaces.length}/{report.colorSpaces.length})</h5>
        {#if filteredColorSpaces.length}
          <ul class="resource-list" data-testid="color-spaces-list">
            {#each filteredColorSpaces as item, index (item.id ?? index)}
              <li data-usage-status={item.usageStatus}>
                <div class="item-head">
                  <strong>{item.family}</strong>
                  {#if item.resourceName}<span class="code-tag">/{item.resourceName}</span>{/if}
                  <span class="usage-badge {item.usageStatus}">{USAGE_STATUS_LABELS[item.usageStatus] ?? item.usageStatus}</span>
                </div>
                <p class="item-meta">
                  {#if usageDetail(item)}{usageDetail(item)} · {/if}
                  {#if item.definitionCount === 0}doğrudan içerik akışı{:else}{item.definitionCount} tanım · {item.referenceCount} referans{/if}
                  {#if item.alternateFamily} · alternatif: {item.alternateFamily}{/if}
                </p>
              </li>
            {/each}
          </ul>
        {:else}
          <p class="empty">{report.colorSpaces.length ? "Seçili filtrede renk uzayı yok." : "Uygulanan kontrollerde tanım veya kullanım gözlenmedi."}</p>
        {/if}

        <h5>Spot renkler ({filteredSpotColors.length}/{report.spotColors.length})</h5>
        {#if filteredSpotColors.length}
          <ul class="resource-list" data-testid="spot-colors-list">
            {#each filteredSpotColors as item, index (index)}
              <li data-usage-status={item.usageStatus}>
                <div class="item-head">
                  <strong>{item.colorantNames.length ? item.colorantNames.join(", ") : "(adsız)"}</strong>
                  <span class="code-tag">{item.family}</span>
                  {#if item.resourceName}<span class="code-tag">/{item.resourceName}</span>{/if}
                  <span class="usage-badge {item.usageStatus}">{USAGE_STATUS_LABELS[item.usageStatus] ?? item.usageStatus}</span>
                </div>
                {#if usageDetail(item)}<p class="item-meta">{usageDetail(item)}</p>{/if}
              </li>
            {/each}
          </ul>
        {:else}
          <p class="empty">{report.spotColors.length ? "Seçili filtrede spot renk yok." : "Spot renk gözlenmedi."}</p>
        {/if}

        <h5>Şeffaflık / overprint ({filteredTransparency.length}/{report.transparency.length})</h5>
        {#if filteredTransparency.length}
          <ul class="resource-list" data-testid="transparency-list">
            {#each filteredTransparency as item, index (index)}
              <li data-usage-status={item.usageStatus}>
                <div class="item-head">
                  <strong>{item.kind}</strong>
                  {#if item.resourceName}<span class="code-tag">/{item.resourceName}</span>{/if}
                  <span class="usage-badge {item.usageStatus}">{USAGE_STATUS_LABELS[item.usageStatus] ?? item.usageStatus}</span>
                </div>
                <p class="item-meta">
                  {item.keys.join(", ")}
                  {#if usageDetail(item)} · {usageDetail(item)}{/if}
                </p>
              </li>
            {/each}
          </ul>
        {:else}
          <p class="empty">{report.transparency.length ? "Seçili filtrede şeffaflık/overprint gözlemi yok." : "Şeffaflık/overprint kaynağı gözlenmedi."}</p>
        {/if}

        <h5>Fontlar ({filteredFonts.length}/{report.fonts.length})</h5>
        {#if filteredFonts.length}
          <ul class="resource-list" data-testid="fonts-list">
            {#each filteredFonts as item, index (index)}
              <li data-usage-status={item.usageStatus}>
                <div class="item-head">
                  <strong>{item.baseFont ?? item.resourceName}</strong>
                  {#if item.baseFont}<span class="code-tag">/{item.resourceName}</span>{/if}
                  <span class="usage-badge {item.usageStatus}">{USAGE_STATUS_LABELS[item.usageStatus] ?? item.usageStatus}</span>
                </div>
                <p class="item-meta">
                  {item.subtype ?? "bilinmeyen tür"} · {item.embeddedStreamPresent ? "gömülü akış var" : "gömülü akış yok"}{#if item.subsetNameIndication} · alt küme{/if}
                  {#if usageDetail(item)} · {usageDetail(item)}{/if}
                </p>
              </li>
            {/each}
          </ul>
        {:else}
          <p class="empty">{report.fonts.length ? "Seçili filtrede font yok." : "Font kaynağı gözlenmedi."}</p>
        {/if}

        <p><strong>ICC basic_header_only:</strong> {report.iccProfiles.length}</p>
        <p><strong>OutputIntent dictionary:</strong> {report.outputIntents.length} (tam profil/PDF/X policy doğrulanmadı)</p>

        <h5>Sayfa {pageIndex + 1} kutuları (PDF point, salt okunur)</h5>
        {#if currentPageBoxes}
          <dl class="boxes"><dt>MediaBox</dt><dd>{boxText(currentPageBoxes.mediaBox)}</dd><dt>CropBox</dt><dd>{boxText(currentPageBoxes.cropBox)}</dd><dt>BleedBox</dt><dd>{boxText(currentPageBoxes.bleedBox)}</dd><dt>TrimBox</dt><dd>{boxText(currentPageBoxes.trimBox)}</dd><dt>ArtBox</dt><dd>{boxText(currentPageBoxes.artBox)}</dd><dt>Rotate</dt><dd>{currentPageBoxes.rotationDegrees}°</dd></dl>
        {:else}<p>Bu sayfa için kutu gözlemi yok.</p>{/if}

        {#if report.warnings?.length}
          <h5>Uyarılar</h5>
          <ul data-testid="report-warnings">{#each report.warnings as warning, index (index)}<li>{warning}</li>{/each}</ul>
        {/if}

        <h5>Coverage / limitations</h5>
        {#if report.coverage.resourceCounts}
          <p class="item-meta" data-testid="content-stream-counts">
            İçerik akışı: {report.coverage.resourceCounts.contentStreamsInspected} akış · {report.coverage.resourceCounts.contentOperatorsInspected} operatör · {report.coverage.resourceCounts.formXobjectInvocations} Form XObject · {report.coverage.resourceCounts.inlineImages} satır içi görsel
          </p>
        {/if}
        <p>İncelenen: {report.coverage.inspectedAreas.length ? report.coverage.inspectedAreas.join(", ") : "Yok"}</p>
        <p>İncelenmeyen: {report.coverage.notInspectedAreas.length ? report.coverage.notInspectedAreas.join(", ") : "Yok"}</p>
        {#if report.coverage.incompleteAreas.length}<p>Eksik: {report.coverage.incompleteAreas.join(", ")}</p>{/if}
        {#if report.coverage.limitations.length}
          <ul>{#each report.coverage.limitations as limitation, index (index)}<li>{limitation}</li>{/each}</ul>
        {/if}
      </div>
    {/if}
  </section>

  <PdfXReadinessSection {sessionId} {contentGeneration} {isDocumentReady} />

  <section>
    <h4>RGB-türevli tahmini C/M/Y/K görünümü</h4>
    <FeatureNotice featureId="rgb_derived_print_preview" />
    <p class="permanent-warning">Bu görsel ekran RGB render'ından türetilir. Gerçek separasyon, spot plate, ICC transform veya RIP çıktısı değildir.</p>
    <button type="button" onclick={generateProcessPreview} disabled={!canUsePage || Boolean(processHandle)}>{processHandle ? "Hazırlanıyor..." : "Tahmini C/M/Y/K görünümü üret"}</button>
    {#if processError}<p class="error" role="alert">{processError}</p>{/if}
    {#if processResult}
      <div class="legend">APPROXIMATE RGB-DERIVED PREVIEW</div>
      <div class="channels">{#each ["c", "m", "y", "k"] as channel}<label class:active={channels[channel]}><input type="checkbox" checked={channels[channel]} onchange={() => toggleChannel(channel)} />{channel.toUpperCase()}</label>{/each}</div>
      <p>Methodology: {processResult.metadata.methodology}</p>
      <p>colorManaged: false · outputIntentApplied: false · spotColorsPreserved: false</p>
      <button type="button" class="secondary" onclick={() => clearProcess()}>Önizlemeyi kapat</button>
    {/if}
  </section>

  <section>
    <h4>RGB-türevli tahmini kanal toplamı</h4>
    <p class="permanent-warning">Bu değer gerçek Total Area Coverage veya mürekkep tüketimi değildir.</p>
    <label class="threshold">Tahmini eşik (%) <input type="number" bind:value={thresholdPercent} min="0" max="400" step="10" /></label>
    <button type="button" onclick={generateCoveragePreview} disabled={!canUsePage || Boolean(coverageHandle)}>{coverageHandle ? "Hazırlanıyor..." : "Tahmini eşik ısı haritası üret"}</button>
    {#if coverageError}<p class="error" role="alert">{coverageError}</p>{/if}
    {#if coverageResult}
      <div class="legend">APPROXIMATE RGB-DERIVED PREVIEW</div>
      <p>{coverageResult.pixelStatistics.pixelsAboveThreshold} / {coverageResult.pixelStatistics.totalPixels} piksel eşik üstünde</p>
      <p>Ortalama tahmini kanal toplamı: {coverageResult.pixelStatistics.averageEstimatedChannelSumPercent.toFixed(1)}%</p>
      <button type="button" class="secondary" onclick={() => clearCoverage()}>Önizlemeyi kapat</button>
    {/if}
  </section>
</div>

<style>
  .prepress-panel { padding: 12px; color: var(--foreground); font-size: 12px; }
  section { margin-bottom: 12px; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--card); }
  h4, h5 { margin: 0 0 8px; font-weight: 600; }
  h4 { font-size: 13px; }
  h5 { margin-top: 12px; font-size: 11px; color: var(--muted-foreground); }
  p { margin: 4px 0; }
  button { width: 100%; margin-top: 8px; padding: 6px 10px; border: 1px solid transparent; border-radius: calc(var(--radius) * 0.8); background: var(--primary); color: var(--primary-foreground); font-weight: 500; cursor: pointer; }
  button:hover:not(:disabled) { filter: brightness(1.08); }
  button:disabled { opacity: .5; cursor: not-allowed; }
  button.secondary { border-color: var(--border); background: var(--secondary); color: var(--secondary-foreground); }
  .permanent-warning, .incomplete-banner { margin: 6px 0; padding: 8px 10px; border-radius: calc(var(--radius) * 0.8); background: var(--warning); color: var(--warning-foreground); }
  .disclaimer, .item-meta, .empty { color: var(--muted-foreground); font-size: 11px; }
  .error { color: var(--destructive); overflow-wrap: anywhere; }
  .legend { margin: 8px 0; padding: 4px 8px; border-radius: 999px; background: #ffcc00; color: #1d1d1f; font-size: 11px; font-weight: 600; text-align: center; }
  .report { overflow-wrap: anywhere; }
  .code-tag { font-family: var(--font-code); font-size: 10px; color: var(--muted-foreground); }
  .encryption-badge, .usage-badge { display: inline-block; padding: 1px 6px; border-radius: 999px; font-size: 10px; font-weight: 600; border: 1px solid var(--border); }
  .encryption-badge.encrypted-ok { color: #166534; border-color: #16653455; }
  .encryption-badge.encrypted-blocked { color: var(--destructive); border-color: color-mix(in srgb, var(--destructive) 40%, transparent); }
  .usage-badge.used_in_content { color: #166534; border-color: #16653455; }
  .usage-badge.defined_not_observed_used { color: var(--muted-foreground); }
  .usage-badge.usage_incomplete { color: #92400e; border-color: #92400e55; }
  .usage-badge.usage_not_checked { color: var(--muted-foreground); border-style: dashed; }
  .filter-bar { display: flex; flex-wrap: wrap; gap: 4px; margin: 8px 0; }
  .filter-chip { width: auto; margin-top: 0; padding: 3px 7px; font-size: 10px; border-color: var(--border); background: var(--secondary); color: var(--secondary-foreground); }
  .filter-chip.active { border-color: var(--primary); background: var(--primary); color: var(--primary-foreground); }
  .resource-list { list-style: none; padding: 0; margin: 0; }
  .resource-list > li { padding: 5px 0; border-top: 1px solid var(--border); }
  .item-head { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; }
  ul { padding-left: 18px; list-style: disc; }
  .boxes { display: grid; grid-template-columns: auto 1fr; gap: 4px 8px; }
  .boxes dt { color: var(--muted-foreground); }
  .boxes dd { margin: 0; font-family: var(--font-code); font-variant-numeric: tabular-nums; }
  .channels { display: flex; gap: 4px; }
  .channels label { position: relative; flex: 1; padding: 4px; border: 1px solid var(--border); border-radius: calc(var(--radius) * 0.6); text-align: center; color: var(--muted-foreground); cursor: pointer; }
  .channels label.active { border-color: var(--primary); color: var(--foreground); background: color-mix(in srgb, var(--primary) 10%, transparent); }
  .channels label:has(input:focus-visible) { outline: 2px solid var(--ring, var(--primary)); outline-offset: 1px; }
  .channels input { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0; }
  .threshold { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
  .threshold input { width: 70px; padding: 2px 6px; border: 1px solid var(--input); border-radius: calc(var(--radius) * 0.6); background: var(--background); }
</style>
