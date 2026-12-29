<script>
  import { onDestroy, untrack } from "svelte";
  import { runOcrOnPage } from "../pdfState.js";
  import { getOcrLanguages, isPageScanned } from "../ocrDocumentState.js";
  import { fade } from "svelte/transition";

  let {
    sessionId = "",
    contentGeneration = 0,
    pageIndex = 0,
    pageWidth = 0,
    pageHeight = 0,
    bannerVisible = false,
    onDismissBanner = null,
    onOpenSearchablePdf = null,
  } = $props();

  let scanStatus = $state("idle");
  let ocrData = $state(null);
  let isProcessing = $state(false);
  let ocrError = $state("");
  let isDismissed = $state(false);
  let availableLangs = $state(["eng", "tur"]);
  let selectedLang = $state("eng");
  let inspectSequence = 0;
  let ocrSequence = 0;
  let lastIdentityKey = "";
  let destroyed = false;

  const showBanner = $derived(bannerVisible && !isDismissed && !ocrData);
  const bannerMessage = $derived(
    scanStatus === "scanned"
      ? "Bu sayfa muhtemelen taranmış bir görsel. Metin seçimi için OCR çalıştırabilirsiniz."
      : scanStatus === "text"
        ? "Bu sayfada gömülü metin algılandı; yine de görsel alanlar için OCR çalıştırabilirsiniz."
        : "Bu sayfada metin seçimi için OCR çalıştırabilirsiniz.",
  );

  onDestroy(() => {
    destroyed = true;
    inspectSequence += 1;
    ocrSequence += 1;
  });

  function identityMatches(
    requestSessionId,
    requestGeneration,
    requestPageIndex,
  ) {
    return (
      !destroyed &&
      requestSessionId === sessionId &&
      requestGeneration === contentGeneration &&
      requestPageIndex === pageIndex
    );
  }

  function inspectIsCurrent(
    sequence,
    requestSessionId,
    requestGeneration,
    requestPageIndex,
  ) {
    return (
      sequence === inspectSequence &&
      identityMatches(requestSessionId, requestGeneration, requestPageIndex)
    );
  }

  function ocrIsCurrent(
    sequence,
    requestSessionId,
    requestGeneration,
    requestPageIndex,
  ) {
    return (
      sequence === ocrSequence &&
      identityMatches(requestSessionId, requestGeneration, requestPageIndex)
    );
  }

  // Belge, sürüm veya sayfa değiştiğinde sayfa-bazlı OCR durumunu sıfırla.
  $effect(() => {
    const nextIdentityKey = `${sessionId}\0${contentGeneration}\0${pageIndex}`;
    if (nextIdentityKey === lastIdentityKey) return;
    lastIdentityKey = nextIdentityKey;
    inspectSequence += 1;
    ocrSequence += 1;
    ocrData = null;
    ocrError = "";
    scanStatus = "idle";
    isProcessing = false;
    isDismissed = false;
  });

  // Tarama tespiti ve dil listesi yalnız kullanıcı OCR şeridini istediğinde çalışır.
  $effect(() => {
    const requestSessionId = sessionId;
    const requestGeneration = contentGeneration;
    const requestPageIndex = pageIndex;
    const visible = bannerVisible;
    const sequence = ++inspectSequence;
    if (!visible) {
      return () => {
        inspectSequence += 1;
      };
    }
    isDismissed = false;
    ocrError = "";
    const hasOcrResult = untrack(() => Boolean(ocrData));
    if (requestSessionId && !hasOcrResult) {
      scanStatus = "checking";
      void inspectPage(
        requestSessionId,
        requestGeneration,
        requestPageIndex,
        sequence,
      );
    }
    return () => {
      inspectSequence += 1;
    };
  });

  async function inspectPage(
    requestSessionId,
    requestGeneration,
    requestPageIndex,
    sequence,
  ) {
    try {
      // Tespit belge başına tek job, dil listesi uygulama düzeyinde cache'lenir;
      // sayfa mount/unmount döngüsü yeni job veya tesseract süreci başlatmaz.
      const [scanned, langs] = await Promise.all([
        isPageScanned(
          requestSessionId,
          requestGeneration,
          requestPageIndex,
        ),
        getOcrLanguages(),
      ]);
      if (!inspectIsCurrent(
        sequence,
        requestSessionId,
        requestGeneration,
        requestPageIndex,
      )) return;
      scanStatus = scanned ? "scanned" : "text";
      if (langs && langs.length > 0) {
        availableLangs = langs;
        if (langs.includes("tur")) selectedLang = "tur"; // Türkçe öncelikli
        else if (!langs.includes(selectedLang)) selectedLang = langs[0];
      }
    } catch (e) {
      if (inspectIsCurrent(
        sequence,
        requestSessionId,
        requestGeneration,
        requestPageIndex,
      )) {
        scanStatus = "unknown";
        console.warn("OCR kontrol hatası:", e);
      }
    }
  }

  function handleDismiss() {
    isDismissed = true;
    onDismissBanner?.();
  }

  async function handleRunOcr() {
    if (!sessionId || isProcessing) return;
    const requestSessionId = sessionId;
    const requestGeneration = contentGeneration;
    const requestPageIndex = pageIndex;
    const sequence = ++ocrSequence;
    ocrError = "";
    isProcessing = true;
    try {
      const result = await runOcrOnPage(
        requestSessionId,
        requestGeneration,
        requestPageIndex,
        selectedLang,
      );
      if (!ocrIsCurrent(
        sequence,
        requestSessionId,
        requestGeneration,
        requestPageIndex,
      )) return;
      ocrData = result;
    } catch (e) {
      if (ocrIsCurrent(
        sequence,
        requestSessionId,
        requestGeneration,
        requestPageIndex,
      )) {
        const message = e?.message || String(e);
        ocrError = `OCR işlemi başarısız: ${message} (Tesseract OCR sisteminizde kurulu ve erişilebilir olmalıdır.)`;
      }
    } finally {
      if (ocrIsCurrent(
        sequence,
        requestSessionId,
        requestGeneration,
        requestPageIndex,
      )) {
        isProcessing = false;
      }
    }
  }
</script>

<!-- Kullanıcı İstediğinde Açılan Sayfa OCR Şeridi -->
{#if showBanner}
  <div class="ocr-banner" transition:fade>
    <div class="ocr-banner-header">
      <p class="ocr-banner-message">{bannerMessage}</p>
      <button
        type="button"
        class="ocr-banner-close"
        aria-label="OCR şeridini kapat"
        title="Kapat"
        onclick={handleDismiss}
      >
        ×
      </button>
    </div>
    <div class="ocr-banner-actions">
      <select bind:value={selectedLang} class="lang-select" aria-label="OCR dili">
        {#each availableLangs as lang (lang)}
          <option value={lang}>{lang}</option>
        {/each}
      </select>
      <button type="button" class="tech-button primary" onclick={handleRunOcr} disabled={isProcessing}>
        {isProcessing ? 'Taranıyor...' : 'OCR Başlat'}
      </button>
      {#if onOpenSearchablePdf}
        <button type="button" class="tech-button" onclick={() => onOpenSearchablePdf()} disabled={isProcessing}>Aranabilir PDF olarak kaydet…</button>
      {/if}
    </div>
    {#if ocrError}
      <p class="ocr-error" role="alert">{ocrError}</p>
    {/if}
  </div>
{/if}

<!-- OCR Metin Katmanı (Görünmez, Seçilebilir) -->
{#if ocrData}
  <div class="ocr-layer">
    {#each ocrData.words as word, index (`${index}:${word.x}:${word.y}:${word.text}`)}
      <!-- 
        OCR'ı 2.0 scale ile aldığımız için resim boyutları pageWidth * 2, pageHeight * 2. 
        Yüzdelik hesaplama: (x / (pageWidth * 2)) * 100
      -->
      <span 
        class="ocr-word"
        style="
          left: {(word.x / (pageWidth * 2)) * 100}%;
          top: {(word.y / (pageHeight * 2)) * 100}%;
          width: {(word.width / (pageWidth * 2)) * 100}%;
          height: {(word.height / (pageHeight * 2)) * 100}%;
        "
      >
        {word.text}
      </span>
    {/each}
  </div>
{/if}

<style>
  .ocr-banner {
    position: absolute;
    top: 12px;
    left: 50%;
    transform: translateX(-50%);
    z-index: 100;
    box-sizing: border-box;
    width: max-content;
    max-width: calc(100% - 24px);
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px 14px;
    border-radius: 8px;
    background: var(--card);
    border: 1px solid var(--border);
    box-shadow: 0 4px 16px rgb(0 0 0 / 0.18);
    font-family: var(--font-ui);
    font-size: 13px;
    line-height: 1.4;
    color: var(--foreground);
    pointer-events: auto; /* Tıklanabilir olsun */
  }

  .ocr-banner-header {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 10px;
  }

  .ocr-banner-message {
    margin: 0;
    line-height: 1.4;
    color: var(--foreground);
  }

  .ocr-banner-close {
    flex-shrink: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 24px;
    height: 24px;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: var(--muted-foreground);
    font-size: 16px;
    line-height: 1;
    cursor: pointer;
    transition: background-color 0.12s, color 0.12s;
  }

  .ocr-banner-close:hover {
    background: var(--accent);
    color: var(--foreground);
  }

  .ocr-banner-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
  }

  .ocr-error {
    margin: 0;
    padding: 6px 10px;
    border-radius: 6px;
    background: color-mix(in srgb, var(--destructive) 12%, transparent);
    color: var(--destructive);
    font-size: 12px;
    line-height: 1.4;
  }

  .lang-select {
    height: 28px;
    background: var(--secondary);
    border: 1px solid var(--border);
    color: var(--foreground);
    padding: 0 8px;
    border-radius: 6px;
    font-size: 12px;
    line-height: 1.2;
  }

  .tech-button {
    height: 28px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: var(--secondary);
    border: 1px solid var(--border);
    border-radius: 6px;
    color: var(--foreground);
    padding: 0 10px;
    font-size: 12px;
    font-weight: 600;
    line-height: 1.2;
    white-space: nowrap;
    cursor: pointer;
    transition: background-color 0.12s, border-color 0.12s, color 0.12s;
  }

  .tech-button:hover:not(:disabled) {
    background: var(--accent);
  }

  .tech-button.primary {
    background: var(--primary);
    border-color: var(--primary);
    color: var(--primary-foreground);
  }

  .tech-button.primary:hover:not(:disabled) {
    filter: brightness(1.08);
  }

  .tech-button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .ocr-layer {
    position: absolute;
    top: 0; left: 0;
    width: 100%; height: 100%;
    pointer-events: auto; /* Kullanıcı metni seçebilsin */
  }

  .ocr-word {
    position: absolute;
    color: transparent;
    cursor: text;
    user-select: text;
    -webkit-user-select: text;
    font-size: 100%;
    line-height: 1;
    white-space: nowrap;
    overflow: hidden;
  }

  /* Seçim, PDF metin katmanıyla aynı sistem vurgu rengini kullanır */
  .ocr-word::selection {
    background: var(--text-selection);
    color: transparent;
  }
</style>
