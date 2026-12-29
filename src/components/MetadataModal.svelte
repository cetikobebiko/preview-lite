<script>
  import AppDialog from "./AppDialog.svelte";
  import { Input } from "$lib/components/ui/input";
  import { Label } from "$lib/components/ui/label";
  import { Button } from "$lib/components/ui/button";
  import { updateDocumentMetadata } from "../pdfState.js";
  import { isSignatureLossDeclined } from "../services/signatureLossGuard.js";

  let {
    isOpen = false,
    metadata = {
      title: "",
      author: "",
      subject: "",
      keywords: "",
      creator: "",
      producer: "",
    },
    sessionId = "",
    contentGeneration = 0,
    editable = true,
    readOnlyMessage = "",
    onsaved,
    onclose,
  } = $props();

  const FIELDS = [
    { key: "title", label: "Belge Başlığı (Title)" },
    { key: "author", label: "Yazar (Author)" },
    { key: "subject", label: "Konu (Subject)" },
    { key: "keywords", label: "Anahtar Kelimeler (Keywords)" },
    { key: "creator", label: "Oluşturan Uygulama (Creator)" },
    { key: "producer", label: "PDF Üreticisi (Producer)" },
  ];

  let draft = $state({
    title: "",
    author: "",
    subject: "",
    keywords: "",
    creator: "",
    producer: "",
  });
  let saving = $state(false);
  let error = $state("");

  // Each opening starts from the document's current values.
  $effect(() => {
    if (!isOpen) return;
    draft = {
      title: metadata?.title ?? "",
      author: metadata?.author ?? "",
      subject: metadata?.subject ?? "",
      keywords: metadata?.keywords ?? "",
      creator: metadata?.creator ?? "",
      producer: metadata?.producer ?? "",
    };
    error = "";
  });

  const changed = $derived(
    FIELDS.some(({ key }) => draft[key].trim() !== (metadata?.[key] ?? "").trim()),
  );
  const canSave = $derived(editable && Boolean(sessionId) && changed && !saving);

  function close() {
    if (!saving) onclose?.();
  }

  async function handleSave() {
    if (!canSave) return;
    saving = true;
    error = "";
    const edit = {
      title: draft.title.trim(),
      author: draft.author.trim(),
      subject: draft.subject.trim(),
      keywords: draft.keywords.trim(),
      creator: draft.creator.trim(),
      producer: draft.producer.trim(),
    };
    try {
      const snapshot = await updateDocumentMetadata(sessionId, contentGeneration, edit);
      onsaved?.(snapshot, edit);
      onclose?.();
    } catch (e) {
      if (!isSignatureLossDeclined(e)) error = e?.message ?? String(e);
    } finally {
      saving = false;
    }
  }
</script>

{#if isOpen}
  <AppDialog
    title="PDF Meta Verileri"
    description="Başlık, yazar, konu, anahtar kelimeler, oluşturan ve üretici belgeye artımlı olarak yazılır; XMP paketi güncellenir veya eklenir."
    dismissible={!saving}
    onclose={close}
  >
    <div class="grid gap-3">
      {#if !editable}
        <p class="rounded-md bg-warning px-3 py-2 text-xs text-warning-foreground">{readOnlyMessage || "Belge salt okunur açıldı; meta veri değiştirilemez."}</p>
      {/if}
      {#each FIELDS as field (field.key)}
        <div class="grid gap-1.5">
          <Label for="meta-{field.key}" class="text-xs text-muted-foreground">{field.label}</Label>
          <Input id="meta-{field.key}" type="text" bind:value={draft[field.key]} disabled={!editable || saving} />
        </div>
      {/each}
      {#if error}
        <p class="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert">{error}</p>
      {/if}
    </div>
    {#snippet footer()}
      <Button variant="outline" size="sm" onclick={close} disabled={saving}>Kapat</Button>
      <Button size="sm" onclick={handleSave} disabled={!canSave}>{saving ? "Kaydediliyor…" : "Kaydet"}</Button>
    {/snippet}
  </AppDialog>
{/if}
