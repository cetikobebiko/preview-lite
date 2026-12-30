<script>
  import AppDialog from "./AppDialog.svelte";

  let {
    isOpen = false,
    fileName = "",
    totalPages = 1,
    currentPage = 1,
    readingTimeSeconds = 0,
    analytics = null,
    scale = 1.0,
    onreset = null,
    onclose,
  } = $props();

  let confirmingReset = $state(false);
  let resetting = $state(false);

  $effect(() => {
    if (!isOpen) {
      confirmingReset = false;
      resetting = false;
    }
  });

  function close() {
    confirmingReset = false;
    onclose?.();
  }

  function formatTime(totalSecs) {
    const safe = Number.isFinite(totalSecs) && totalSecs > 0 ? Math.floor(totalSecs) : 0;
    const hours = Math.floor(safe / 3600);
    const mins = Math.floor((safe % 3600) / 60);
    const secs = safe % 60;
    if (hours > 0) {
      return `${hours} sa ${mins} dk ${secs} sn`;
    }
    if (mins > 0) {
      return `${mins} dk ${secs} sn`;
    }
    return `${secs} sn`;
  }

  function pauseReasonLabel(reason) {
    switch (reason) {
      case "idle":
        return "Duraklatıldı (boşta)";
      case "hidden":
        return "Duraklatıldı (arka plan)";
      case "unfocused":
        return "Duraklatıldı (pencere odaksız)";
      case "no_document":
        return "Belge açık değil";
      default:
        return "Duraklatıldı";
    }
  }

  const safeTotalPages = $derived(Number.isFinite(totalPages) && totalPages > 0 ? Math.floor(totalPages) : 0);
  const safeCurrentPage = $derived(
    safeTotalPages > 0
      ? Math.min(Math.max(1, Number.isFinite(currentPage) ? Math.floor(currentPage) : 1), safeTotalPages)
      : 0,
  );
  const progressPercent = $derived(
    safeTotalPages > 0 ? Math.round((safeCurrentPage / safeTotalPages) * 100) : 0,
  );

  const sessionSeconds = $derived(
    analytics && Number.isFinite(analytics.sessionSeconds)
      ? Math.max(0, Math.floor(analytics.sessionSeconds))
      : Math.max(0, Number.isFinite(readingTimeSeconds) ? Math.floor(readingTimeSeconds) : 0),
  );
  const totalSeconds = $derived(
    analytics && Number.isFinite(analytics.totalSeconds)
      ? Math.max(0, Math.floor(analytics.totalSeconds))
      : sessionSeconds,
  );
  const sessionCount = $derived(
    analytics && Number.isFinite(analytics.sessionCount)
      ? Math.max(0, Math.floor(analytics.sessionCount))
      : (sessionSeconds > 0 ? 1 : 0),
  );
  const visitedPageCount = $derived(
    analytics && Number.isFinite(analytics.visitedPageCount)
      ? Math.max(0, Math.floor(analytics.visitedPageCount))
      : (safeTotalPages > 0 ? Math.min(safeCurrentPage, safeTotalPages) : 0),
  );
  const avgTimePerVisitedPage = $derived(
    visitedPageCount > 0 ? formatTime(Math.round(totalSeconds / visitedPageCount)) : "—",
  );
  const isTrackingActive = $derived(analytics?.status === "active");
  const trackingStatusText = $derived(
    isTrackingActive ? "Aktif takip" : pauseReasonLabel(analytics?.pauseReason),
  );
  const persistenceText = $derived.by(() => {
    if (analytics) {
      if (analytics.isPersisted) return "Kayıtlı";
      if (totalSeconds > 0 || visitedPageCount > 0) return "Kaydedilmedi";
      return "Henüz kayıt yok";
    }
    return totalSeconds > 0 ? "Kayıtlı" : "Henüz kayıt yok";
  });
  const hasStatsToReset = $derived(
    Boolean(onreset)
      && (totalSeconds > 0 || sessionSeconds > 0 || visitedPageCount > 0 || sessionCount > 0 || Boolean(analytics?.isPersisted)),
  );

  async function confirmReset() {
    if (!onreset || resetting) return;
    resetting = true;
    try {
      await onreset();
      confirmingReset = false;
    } finally {
      resetting = false;
    }
  }
</script>

{#if isOpen}
  <AppDialog title="Oturum ve Okuma İstatistikleri" description={fileName} onclose={close}>
    <div class="grid gap-3">
      <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border bg-card px-3 py-2 text-xs">
        <div class="flex items-center gap-2" data-testid="analytics-tracking-status">
          <span
            class="inline-block size-2 rounded-full {isTrackingActive ? 'bg-emerald-500' : 'bg-amber-500'}"
            aria-hidden="true"
          ></span>
          <span class="font-medium text-foreground">{trackingStatusText}</span>
        </div>
        <span class="text-muted-foreground" data-testid="analytics-persistence-status">
          Kalıcılık: <strong class="font-medium text-foreground">{persistenceText}</strong>
        </span>
      </div>

      <div class="rounded-lg border bg-card p-3">
        <div class="mb-2 flex items-center justify-between text-xs text-muted-foreground">
          <span>Okuma İlerlemesi</span>
          <span class="font-semibold text-foreground tabular-nums" data-testid="analytics-progress-percent">{progressPercent}%</span>
        </div>
        <div class="h-1.5 overflow-hidden rounded-full bg-muted">
          <div class="h-full rounded-full bg-primary" style="width: {progressPercent}%;"></div>
        </div>
        <span class="mt-2 block text-xs text-muted-foreground tabular-nums" data-testid="analytics-page-progress">
          Sayfa {safeCurrentPage} / {safeTotalPages}
        </span>
      </div>

      <div class="grid grid-cols-2 gap-3">
        <div class="flex flex-col gap-1 rounded-lg border bg-card p-3">
          <span class="text-xs text-muted-foreground">Bu Oturum</span>
          <span class="text-lg font-semibold tabular-nums" data-testid="analytics-session-time">{formatTime(sessionSeconds)}</span>
        </div>
        <div class="flex flex-col gap-1 rounded-lg border bg-card p-3">
          <span class="text-xs text-muted-foreground">Toplam Kayıtlı Süre</span>
          <span class="text-lg font-semibold tabular-nums" data-testid="analytics-total-time">{formatTime(totalSeconds)}</span>
        </div>
        <div class="flex flex-col gap-1 rounded-lg border bg-card p-3">
          <span class="text-xs text-muted-foreground">Ziyaret Edilen Sayfa</span>
          <span class="text-lg font-semibold tabular-nums" data-testid="analytics-visited-pages">
            {safeTotalPages > 0 ? `${visitedPageCount} / ${safeTotalPages}` : `${visitedPageCount}`}
          </span>
        </div>
        <div class="flex flex-col gap-1 rounded-lg border bg-card p-3">
          <span class="text-xs text-muted-foreground">Sayfa Başına Ortalama Süre</span>
          <span class="text-lg font-semibold tabular-nums" data-testid="analytics-avg-time">{avgTimePerVisitedPage}</span>
        </div>
        <div class="flex flex-col gap-1 rounded-lg border bg-card p-3">
          <span class="text-xs text-muted-foreground">Oturum Sayısı</span>
          <span class="text-lg font-semibold tabular-nums" data-testid="analytics-session-count">{sessionCount}</span>
        </div>
        <div class="flex flex-col gap-1 rounded-lg border bg-card p-3">
          <span class="text-xs text-muted-foreground">Hatırlanan Ölçek (Zoom)</span>
          <span class="text-lg font-semibold tabular-nums" data-testid="analytics-zoom">%{Math.round((Number.isFinite(scale) ? scale : 1) * 100)}</span>
        </div>
      </div>

      {#if onreset}
        <div class="rounded-lg border bg-muted/30 p-3">
          {#if confirmingReset}
            <div class="flex flex-wrap items-center justify-between gap-2" data-testid="analytics-reset-confirm">
              <span class="text-xs text-foreground">Bu belgenin kayıtlı okuma istatistikleri sıfırlansın mı?</span>
              <div class="flex items-center gap-2">
                <button
                  type="button"
                  class="rounded-md border bg-background px-2.5 py-1 text-xs font-medium text-foreground hover:bg-muted disabled:opacity-50"
                  disabled={resetting}
                  onclick={() => { confirmingReset = false; }}
                >Vazgeç</button>
                <button
                  type="button"
                  class="rounded-md bg-destructive px-2.5 py-1 text-xs font-medium text-destructive-foreground hover:bg-destructive/90 disabled:opacity-50"
                  disabled={resetting}
                  onclick={confirmReset}
                >{resetting ? "Sıfırlanıyor..." : "Evet, Sıfırla"}</button>
              </div>
            </div>
          {:else}
            <div class="flex items-center justify-between gap-2">
              <span class="text-xs text-muted-foreground">Aktif belgeye ait kayıtlı süre ve sayfa geçmişini temizler.</span>
              <button
                type="button"
                class="rounded-md border px-2.5 py-1 text-xs font-medium text-destructive hover:bg-destructive/10 disabled:cursor-not-allowed disabled:opacity-50"
                disabled={!hasStatsToReset}
                onclick={() => { confirmingReset = true; }}
              >İstatistikleri Sıfırla</button>
            </div>
          {/if}
        </div>
      {/if}
    </div>
  </AppDialog>
{/if}
