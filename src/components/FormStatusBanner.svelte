<script>
  import AlertTriangleIcon from "@lucide/svelte/icons/triangle-alert";
  import InfoIcon from "@lucide/svelte/icons/info";
  import XIcon from "@lucide/svelte/icons/x";

  // XFA bildirimleri ve Türkçe/Unicode glif kaybı uyarılarını belge görünümünün üstünde
  // engelleyici olmayan (dismissible) şeritler olarak gösterir.
  let { formDrafts } = $props();

  const showXfaFull = $derived(
    Boolean(formDrafts?.isXfaFull) && !formDrafts?.xfaBannerDismissed,
  );
  const showXfaHybrid = $derived(
    Boolean(formDrafts?.isXfaForeground) && !formDrafts?.xfaBannerDismissed,
  );
  const undrawnChars = $derived(formDrafts?.undrawnChars ?? []);
  const showGlyphWarning = $derived(
    undrawnChars.length > 0 && !formDrafts?.glyphBannerDismissed,
  );
</script>

{#if showXfaFull || showXfaHybrid || showGlyphWarning}
  <div class="form-status-banners flex shrink-0 flex-col border-b" data-testid="form-status-banners">
    {#if showXfaFull}
      <div
        class="flex items-center gap-2 bg-amber-50 px-3 py-1.5 text-xs text-amber-950 dark:bg-amber-950/40 dark:text-amber-100"
        role="status"
        data-testid="xfa-full-banner"
      >
        <AlertTriangleIcon class="size-4 shrink-0 text-amber-600 dark:text-amber-400" />
        <p class="min-w-0 flex-1 leading-snug">
          <strong class="font-semibold">Dinamik XFA formu desteklenmiyor:</strong>
          Bu belge dinamik XFA formu içeriyor ve yalnızca salt okunur olarak görüntülenir. Form doldurma, sıfırlama ve düzleştirme devre dışıdır.
        </p>
        <button
          type="button"
          class="inline-flex size-6 shrink-0 items-center justify-center rounded-sm text-amber-800 hover:bg-amber-200/60 dark:text-amber-200 dark:hover:bg-amber-900/60"
          aria-label="XFA bildirimini kapat"
          onclick={() => formDrafts.dismissXfaBanner()}
        >
          <XIcon class="size-3.5" />
        </button>
      </div>
    {:else if showXfaHybrid}
      <div
        class="flex items-center gap-2 bg-blue-50 px-3 py-1.5 text-xs text-blue-950 dark:bg-blue-950/40 dark:text-blue-100"
        role="status"
        data-testid="xfa-hybrid-banner"
      >
        <InfoIcon class="size-4 shrink-0 text-blue-600 dark:text-blue-400" />
        <p class="min-w-0 flex-1 leading-snug">
          <strong class="font-semibold">Karma XFA / AcroForm belgesi:</strong>
          Yalnızca AcroForm katmanı etkileşimli olarak düzenlenebilir; XFA dinamik kuralları ve betikleri çalıştırılmaz.
        </p>
        <button
          type="button"
          class="inline-flex size-6 shrink-0 items-center justify-center rounded-sm text-blue-800 hover:bg-blue-200/60 dark:text-blue-200 dark:hover:bg-blue-900/60"
          aria-label="XFA bildirimini kapat"
          onclick={() => formDrafts.dismissXfaBanner()}
        >
          <XIcon class="size-3.5" />
        </button>
      </div>
    {/if}

    {#if showGlyphWarning}
      <div
        class="flex items-center gap-2 border-t border-amber-200/70 bg-amber-50 px-3 py-1.5 text-xs text-amber-950 first:border-t-0 dark:border-amber-800/60 dark:bg-amber-950/40 dark:text-amber-100"
        role="status"
        data-testid="glyph-loss-banner"
      >
        <AlertTriangleIcon class="size-4 shrink-0 text-amber-600 dark:text-amber-400" />
        <p class="min-w-0 flex-1 leading-snug">
          <strong class="font-semibold">Görünüm katmanı karakter uyarısı:</strong>
          Bazı karakterler (<code class="rounded bg-amber-200/60 px-1 font-mono dark:bg-amber-900/70">{undrawnChars.join(", ")}</code>) PDF görünüm akışına çizilemedi. Gerçek değer belgede (<code class="font-mono">/V</code>) saklandı ve uygulama içinde doğru gösterilir; ancak yalnızca görünüm katmanını kullanan diğer PDF görüntüleyiciler bu karakterleri eksik gösterebilir.
        </p>
        <button
          type="button"
          class="inline-flex size-6 shrink-0 items-center justify-center rounded-sm text-amber-800 hover:bg-amber-200/60 dark:text-amber-200 dark:hover:bg-amber-900/60"
          aria-label="Görünüm karakter uyarısını kapat"
          onclick={() => formDrafts.dismissGlyphBanner()}
        >
          <XIcon class="size-3.5" />
        </button>
      </div>
    {/if}
  </div>
{/if}
