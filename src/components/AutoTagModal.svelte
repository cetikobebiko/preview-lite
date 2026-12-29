<script>
  import AppDialog from "./AppDialog.svelte";
  import FeatureNotice from "./FeatureNotice.svelte";
  import { Button } from "$lib/components/ui/button";
  import { Input } from "$lib/components/ui/input";
  import { autoTagDocument } from "../pdfState.js";
  import { isSignatureLossDeclined } from "../services/signatureLossGuard.js";

  // Adds a structure tree to an untagged document through one session mutation (undoable).
  // The roles are heuristic: the copy never claims accessibility or PDF/UA conformance, and
  // figures get no alternative text (the audit lists them for human review).
  let { sessionId, contentGeneration, editable = true, readOnlyMessage = "", onsaved, onclose } = $props();

  let language = $state("");
  let running = $state(false);
  let error = $state("");

  // Same shape as the backend check (BCP 47 primary tag + subtags); empty means "not set".
  const LANGUAGE_PATTERN = /^[A-Za-z]{2,8}(-[A-Za-z0-9]{1,8})*$/;
  const trimmed = $derived(language.trim());
  const languageValid = $derived(trimmed === "" || (trimmed.length <= 35 && LANGUAGE_PATTERN.test(trimmed)));
  const canRun = $derived(editable && !running && languageValid && Boolean(sessionId));

  async function run() {
    if (!canRun) return;
    running = true;
    error = "";
    try {
      const snapshot = await autoTagDocument(sessionId, contentGeneration, trimmed);
      onsaved?.(snapshot);
      onclose?.();
    } catch (e) {
      if (!isSignatureLossDeclined(e)) error = e?.message ?? String(e);
    } finally {
      running = false;
    }
  }

  function close() {
    if (!running) onclose?.();
  }
</script>

<AppDialog title="Otomatik etiketleme" description="Etiketsiz belgeye görünümü değiştirmeden bir yapı ağacı eklenir. Sonuç sezgiseldir ve insan incelemesi gerektirir." dismissible={!running} onclose={close}>
  <div class="grid gap-3 text-[13px]">
    <FeatureNotice featureId="pdf_auto_tag" compact />
    {#if !editable}
      <p class="rounded-md bg-warning px-3 py-2 text-xs text-warning-foreground">{readOnlyMessage || "Belge salt okunur açıldı; etiketlenemez."}</p>
    {/if}
    <ul class="list-disc space-y-1 pl-5 text-xs text-muted-foreground">
      <li>Başlıklar, paragraflar, listeler, tablolar ve görseller sezgisel olarak etiketlenir; tekrarlanan üst/alt bilgi ve çizimler dekoratif (Artifact) sayılır.</li>
      <li>Okuma sırası içerik akışı sırasıdır; çok sütunlu sayfaları ve tabloları gözden geçirin.</li>
      <li>Görsellere alt metin yazılmaz; denetim bunları "insan incelemesi gerekli" olarak gösterir.</li>
      <li>Her sayfanın görünümü önce ve sonra karşılaştırılır; fark olursa belge değiştirilmez. İşlem tek adımda geri alınabilir.</li>
      <li>Zaten etiketli, kısmen etiketli ve düzenleme izni kapalı belgeler etiketlenmez.</li>
    </ul>
    <label class="grid gap-1 text-xs" for="auto-tag-language">
      <span class="font-medium">Belge dili (isteğe bağlı)</span>
      <Input id="auto-tag-language" type="text" placeholder="ör. tr, en-US" maxlength={35} bind:value={language} disabled={!editable || running} aria-invalid={!languageValid} aria-describedby="auto-tag-language-help" />
      <span id="auto-tag-language-help" class="text-muted-foreground">Boş bırakılırsa dil yazılmaz; uygulama dili tahmin etmez.</span>
    </label>
    {#if !languageValid}
      <p class="text-xs text-destructive">Dil bir BCP 47 etiketi olmalı (ör. tr, en-US).</p>
    {/if}
    {#if running}
      <p class="text-xs text-muted-foreground" role="status">Etiketleniyor ve görünüm doğrulanıyor…</p>
    {/if}
    {#if error}
      <p class="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert">{error}</p>
    {/if}
  </div>
  {#snippet footer()}
    <Button variant="outline" size="sm" onclick={close} disabled={running}>Kapat</Button>
    <Button size="sm" onclick={run} disabled={!canRun}>{running ? "Etiketleniyor…" : "Etiketle"}</Button>
  {/snippet}
</AppDialog>
