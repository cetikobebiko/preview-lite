<script>
  import AppDialog from "./AppDialog.svelte";
  import { Button } from "$lib/components/ui/button";
  import { open, save } from "@tauri-apps/plugin-dialog";
  import { importXfdf } from "../pdfState.js";
  import { exportSessionXfdf } from "../services/backend/session.js";
  import { isSignatureLossDeclined } from "../services/signatureLossGuard.js";

  const FORMAT_META = Object.freeze({
    xfdf: Object.freeze({ label: "XFDF", extension: "xfdf", filterName: "XFDF" }),
    fdf: Object.freeze({ label: "FDF", extension: "fdf", filterName: "FDF" }),
  });

  let {
    sessionId = "",
    contentGeneration = 0,
    fileName = "",
    editable = true,
    canAnnotate = null,
    canFillForms = null,
    onimported,
    onexported,
    onclose,
  } = $props();

  let exportFormat = $state("xfdf");
  let includeComments = $state(true);
  let includeFields = $state(true);
  let busy = $state(false);
  let error = $state("");

  const selectedFormat = $derived(FORMAT_META[exportFormat] ?? FORMAT_META.xfdf);
  const effectiveCanAnnotate = $derived(canAnnotate ?? editable);
  const effectiveCanFillForms = $derived(canFillForms ?? editable);
  const canImport = $derived(editable && (effectiveCanAnnotate || effectiveCanFillForms));
  const importRestrictionNotice = $derived.by(() => {
    if (!editable || (!effectiveCanAnnotate && !effectiveCanFillForms)) {
      return "Belge salt okunur açıldı; içe aktarılamaz.";
    }
    if (!effectiveCanAnnotate && effectiveCanFillForms) {
      return "Bu belgenin güvenlik izinleri açıklama eklemeye kapalı; yalnızca form alanı değerleri içe aktarılabilir.";
    }
    if (effectiveCanAnnotate && !effectiveCanFillForms) {
      return "Bu belgenin güvenlik izinleri form doldurmaya kapalı; yalnızca açıklamalar içe aktarılabilir.";
    }
    return "";
  });

  function resolveImportFormatLabel(sourcePath, summary) {
    const rawFormat = typeof summary?.format === "string" ? summary.format.trim().toLowerCase() : "";
    if (rawFormat === "fdf") return "FDF";
    if (rawFormat === "xfdf") return "XFDF";
    if (typeof sourcePath === "string" && /\.fdf$/i.test(sourcePath)) return "FDF";
    if (typeof sourcePath === "string" && /\.(?:xfdf|xml)$/i.test(sourcePath)) return "XFDF";
    return "XFDF/FDF";
  }

  function formatImportSummary(sourcePath, summary = {}) {
    const label = resolveImportFormatLabel(sourcePath, summary);
    const parts = [];
    if (summary.annotations) {
      const replyNote = summary.replies ? ` (${summary.replies} yanıt dahil)` : "";
      parts.push(`${summary.annotations} açıklama${replyNote}`);
    } else if (summary.replies) {
      parts.push(`${summary.replies} yanıt`);
    }
    if (summary.fields) parts.push(`${summary.fields} alan değeri`);
    const skipped = summary.skippedAnnotations ? ` (${summary.skippedAnnotations} açıklama atlandı)` : "";
    if (parts.length > 0) {
      return `${label} içe aktarıldı: ${parts.join(", ")}${skipped}.`;
    }
    return `${label} içe aktarıldı${skipped}.`;
  }

  async function runExport() {
    if (busy || (!includeComments && !includeFields)) return;
    error = "";
    const format = exportFormat === "fdf" ? "fdf" : "xfdf";
    const meta = FORMAT_META[format];
    const stem = (fileName || "belge").replace(/\.pdf$/i, "");
    const target = await save({
      defaultPath: `${stem}.${meta.extension}`,
      filters: [{ name: meta.filterName, extensions: [meta.extension] }],
    });
    if (!target) return;
    busy = true;
    try {
      await exportSessionXfdf(sessionId, contentGeneration, includeComments, includeFields, target, format);
      onexported?.(`${meta.label} dışa aktarıldı.`);
      onclose?.();
    } catch (e) {
      error = e?.message ?? String(e);
    } finally {
      busy = false;
    }
  }

  async function runImport() {
    if (busy || !canImport) return;
    error = "";
    const selected = await open({
      multiple: false,
      filters: [{ name: "XFDF / FDF", extensions: ["xfdf", "fdf", "xml"] }],
    });
    const source = Array.isArray(selected) ? selected[0] : selected;
    if (!source) return;
    busy = true;
    try {
      const { snapshot, summary } = await importXfdf(sessionId, contentGeneration, source);
      onimported?.(snapshot, formatImportSummary(source, summary));
      onclose?.();
    } catch (e) {
      if (!isSignatureLossDeclined(e)) error = e?.message ?? String(e);
    } finally {
      busy = false;
    }
  }

  function close() {
    if (!busy) onclose?.();
  }
</script>

<AppDialog
  title="Açıklamalar ve Form Verisi (XFDF / FDF)"
  description="Açıklamaları ve form alanı değerlerini XFDF veya FDF dosyası olarak alıp verin."
  dismissible={!busy}
  onclose={close}
>
  <div class="grid gap-4 text-xs">
    <section class="grid gap-2">
      <h3 class="text-sm font-medium">Dışa aktar</h3>
      <fieldset class="flex flex-wrap items-center gap-4 border-0 p-0" disabled={busy}>
        <legend class="sr-only">Dışa aktarma biçimi</legend>
        <label class="flex items-center gap-1.5">
          <input type="radio" name="xfdf-export-format" value="xfdf" bind:group={exportFormat} disabled={busy} />
          XFDF (.xfdf)
        </label>
        <label class="flex items-center gap-1.5">
          <input type="radio" name="xfdf-export-format" value="fdf" bind:group={exportFormat} disabled={busy} />
          FDF (.fdf)
        </label>
      </fieldset>
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={includeComments} disabled={busy} /> Açıklamalar</label>
      <label class="flex items-center gap-2"><input type="checkbox" bind:checked={includeFields} disabled={busy} /> Form alanı değerleri</label>
      <Button variant="outline" size="sm" class="justify-self-start" onclick={runExport} disabled={busy || (!includeComments && !includeFields)}>
        {selectedFormat.label} olarak kaydet…
      </Button>
    </section>
    <section class="grid gap-2">
      <h3 class="text-sm font-medium">İçe aktar</h3>
      <p class="text-muted-foreground">XFDF ve FDF dosyaları içerikten otomatik algılanır. Alan değerleri aynı adlı alanlara yazılır; not, metin işaretlemeleri (vurgu, altı/üstü çizili, dalgalı), kare, daire, mürekkep, çizgi/ok, çokgen, serbest metin ve damga açıklamaları yanıt zincirleri (IRT) ve zengin metin içerikleriyle birlikte belgeye eklenir. Desteklenmeyen veya geçersiz açıklamalar atlanır.</p>
      {#if importRestrictionNotice}
        <p class="rounded-md bg-warning px-3 py-2 text-warning-foreground" role="status">{importRestrictionNotice}</p>
      {/if}
      <Button variant="outline" size="sm" class="justify-self-start" onclick={runImport} disabled={busy || !canImport}>XFDF / FDF dosyası seç…</Button>
    </section>
    {#if error}
      <p class="rounded-md bg-destructive/10 px-3 py-2 text-destructive" role="alert">{error}</p>
    {/if}
  </div>
  {#snippet footer()}
    <Button variant="outline" size="sm" onclick={close} disabled={busy}>Kapat</Button>
  {/snippet}
</AppDialog>
