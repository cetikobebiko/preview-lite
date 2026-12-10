<script>
  // PAdES B-B görünmez onay imzası (Prompt 11 G3; G3b: macOS Anahtar Zinciri kaynağı).
  //
  // Parola kuralları (PKCS#12): parola yalnız bu bileşenin yerel `$state`'inde durur; store'a,
  // kalıcı state'e ya da loga yazılmaz. Her backend çağrısına tek argüman olarak gider (özet
  // ve imza) ve imza tamamlanınca, iptal edilince, dosya değişince ya da diyalog kapanınca
  // temizlenir. PKCS#12 dosyasının baytları WebView'a girmez; yalnız yolu gönderilir.
  // Anahtar Zinciri kaynağında uygulama parola görmez: izni sistem kendisi ister.
  import AppDialog from "./AppDialog.svelte";
  import { Input } from "$lib/components/ui/input";
  import { Label } from "$lib/components/ui/label";
  import { Button } from "$lib/components/ui/button";
  import { open, save } from "@tauri-apps/plugin-dialog";
  import {
    inspectSigningIdentityAction,
    listKeychainIdentitiesAction,
    startPadesKeychainSigningAction,
    startPadesSigningAction,
  } from "../services/actions.js";
  import {
    SIGNING_RESULT_TEXT,
    SIGNING_SCOPE_TEXT,
    certificateSummaryRows,
    certificateWarnings,
    keychainListingNote,
    signedFileName,
    signingErrorMessage,
    signingResultDetails,
  } from "../services/padesSigning.js";

  let {
    sessionId = "",
    contentGeneration = 0,
    fileName = "",
    keychainAvailable = false,
    onsigned = null,
    onopen = null,
    onclose,
  } = $props();

  // svelte-ignore state_referenced_locally
  let source = $state(keychainAvailable ? "keychain" : "pkcs12");
  let pkcs12Path = $state("");
  let password = $state("");
  let pkcs12Summary = $state(null);
  let listing = $state(null);
  let selectedIdentityId = $state("");
  let loadingKeychain = $state(false);
  let inspecting = $state(false);
  let running = $state(false);
  let error = $state("");
  let notice = $state("");
  let report = $state(null);
  /** Çalışan imza işi ve başlatıldığı (oturum, generation). */
  let activeJob = null;

  const pkcs12Name = $derived(pkcs12Path ? pkcs12Path.split(/[\\/]/).pop() : "");
  const selectedIdentity = $derived(
    listing?.identities?.find((identity) => identity.id === selectedIdentityId) ?? null,
  );
  const summary = $derived(source === "keychain" ? selectedIdentity?.certificate ?? null : pkcs12Summary);
  const busy = $derived(running || inspecting || loadingKeychain);
  const canInspect = $derived(Boolean(pkcs12Path) && !busy && !report);
  const canSign = $derived(Boolean(sessionId) && Boolean(summary) && !busy && !report);
  const listingNote = $derived(listing ? keychainListingNote(listing) : "");

  function clearSecret() {
    password = "";
  }

  // Diyalog kapanınca (unmount) parola bellekteki state'ten silinir.
  $effect(() => () => clearSecret());

  // Belge iş sürerken değişirse iş iptal edilir; eski belgenin sonucu gösterilmez.
  $effect(() => {
    const currentSession = sessionId;
    const currentGeneration = contentGeneration;
    if (activeJob && (activeJob.sessionId !== currentSession || activeJob.generation !== currentGeneration)) {
      activeJob.stale = true;
      void Promise.resolve(activeJob.handle?.cancel()).catch(() => {});
    }
  });

  function chooseSource(next) {
    if (busy || report || source === next) return;
    source = next;
    error = "";
    clearSecret();
  }

  async function loadKeychain() {
    error = "";
    loadingKeychain = true;
    try {
      listing = await listKeychainIdentitiesAction();
      const ids = listing?.identities?.map((identity) => identity.id) ?? [];
      if (!ids.includes(selectedIdentityId)) selectedIdentityId = ids.length === 1 ? ids[0] : "";
    } catch (cause) {
      listing = null;
      error = signingErrorMessage(cause);
    } finally {
      loadingKeychain = false;
    }
  }

  async function choosePkcs12() {
    const chosen = await open({
      title: "İmza kimliği (PKCS#12) seç",
      multiple: false,
      directory: false,
      filters: [{ name: "PKCS#12", extensions: ["p12", "pfx"] }],
    });
    if (typeof chosen !== "string" || !chosen) return;
    pkcs12Path = chosen;
    pkcs12Summary = null;
    error = "";
    clearSecret();
  }

  async function inspect() {
    error = "";
    notice = "";
    pkcs12Summary = null;
    inspecting = true;
    try {
      pkcs12Summary = await inspectSigningIdentityAction(pkcs12Path, password);
    } catch (cause) {
      error = signingErrorMessage(cause);
      if (cause?.code === "SIGNATURE_PKCS12_PASSWORD_INVALID") clearSecret();
    } finally {
      inspecting = false;
    }
  }

  async function sign() {
    if (!canSign) return;
    error = "";
    notice = "";
    const requestSessionId = sessionId;
    const requestGeneration = contentGeneration;
    const requestSource = source;
    const requestIdentityId = selectedIdentityId;
    const requestPkcs12Path = pkcs12Path;
    const requestPassword = password;
    running = true;
    const job = { sessionId: requestSessionId, generation: requestGeneration, stale: false, handle: null };
    activeJob = job;
    try {
      const target = await save({
        title: "İmzalı dosyayı kaydet",
        defaultPath: signedFileName(fileName),
        filters: [{ name: "PDF", extensions: ["pdf"] }],
      });
      if (!target) return;
      if (job.stale || requestSessionId !== sessionId || requestGeneration !== contentGeneration) {
        notice = "Belge imzalama sırasında değişti; işlem başlatılmadı.";
        return;
      }
      job.handle = requestSource === "keychain"
        ? startPadesKeychainSigningAction(requestSessionId, requestGeneration, requestIdentityId, target)
        : startPadesSigningAction(requestSessionId, requestGeneration, requestPkcs12Path, requestPassword, target);
      // The request has left the WebView: nothing here needs the password any more.
      clearSecret();
      const result = await job.handle.promise;
      if (job.stale) {
        notice = "Belge imzalama sırasında değişti; sonuç gösterilmiyor.";
        return;
      }
      report = result;
      onsigned?.(SIGNING_RESULT_TEXT);
    } catch (cause) {
      error = job.stale
        ? "Belge imzalama sırasında değiştiği için işlem iptal edildi; hiçbir dosya yazılmadı."
        : signingErrorMessage(cause);
    } finally {
      if (job.handle || job.stale) clearSecret();
      if (activeJob === job) activeJob = null;
      running = false;
    }
  }

  function cancel() {
    if (activeJob) void Promise.resolve(activeJob.handle?.cancel()).catch(() => {});
  }

  function close() {
    if (running) return;
    clearSecret();
    onclose?.();
  }

  function openSigned() {
    const target = report?.target_path;
    clearSecret();
    onclose?.();
    if (target) onopen?.(target);
  }
</script>

<AppDialog title="Belgeyi İmzala" description={SIGNING_SCOPE_TEXT} size="md" dismissible={!running} onclose={close}>
  <div class="grid gap-3">
    {#if keychainAvailable && !report}
      <fieldset class="grid gap-1.5 text-xs" disabled={busy}>
        <legend class="mb-1 text-[11px] text-muted-foreground">İmza kimliğinin kaynağı</legend>
        <label class="flex items-center gap-2"><input type="radio" name="signing-source" value="keychain" checked={source === "keychain"} onchange={() => chooseSource("keychain")} /> Anahtar Zinciri</label>
        <label class="flex items-center gap-2"><input type="radio" name="signing-source" value="pkcs12" checked={source === "pkcs12"} onchange={() => chooseSource("pkcs12")} /> PKCS#12 dosyası (.p12/.pfx)</label>
      </fieldset>
    {/if}

    {#if source === "keychain" && !report}
      <div class="grid gap-1.5" data-testid="keychain-identities">
        <div class="flex items-center gap-2">
          <Button variant="outline" size="sm" onclick={loadKeychain} disabled={busy}>{loadingKeychain ? "Yükleniyor…" : listing ? "Listeyi yenile" : "Kimlikleri yükle"}</Button>
          <span class="text-[11px] text-muted-foreground">Özel anahtar Anahtar Zinciri'nden çıkmaz; erişim izni sistemin penceresiyle istenir.</span>
        </div>
        {#if listing}
          {#each listing.identities as identity (identity.id)}
            <label class="flex items-start gap-2 rounded-md border px-2 py-1.5 text-xs">
              <input type="radio" name="keychain-identity" value={identity.id} bind:group={selectedIdentityId} disabled={busy} />
              <span class="grid">
                <span class="font-medium break-all">{identity.certificate.subject}</span>
                <span class="text-muted-foreground break-all">{identity.certificate.issuer} · {identity.certificate.algorithm}</span>
              </span>
            </label>
          {/each}
          {#if listingNote}
            <p class="text-[11px] text-muted-foreground" role="note">{listingNote}</p>
          {/if}
        {/if}
      </div>
    {/if}

    {#if source === "pkcs12" && !report}
      <div class="grid gap-1.5">
        <Label class="text-[11px] text-muted-foreground">İmza kimliği (PKCS#12)</Label>
        <div class="flex items-center gap-2">
          <Button variant="outline" size="sm" onclick={choosePkcs12} disabled={busy}>Dosya seç…</Button>
          <span class="truncate text-xs" title={pkcs12Name}>{pkcs12Name || "Seçilmedi"}</span>
        </div>
      </div>
      {#if pkcs12Path}
        <div class="grid gap-1.5">
          <Label for="pkcs12-password" class="text-[11px] text-muted-foreground">PKCS#12 parolası</Label>
          <Input
            id="pkcs12-password"
            type="password"
            autocomplete="off"
            spellcheck="false"
            bind:value={password}
            disabled={busy}
            onkeydown={(event) => { if (event.key === "Enter" && canInspect && !pkcs12Summary) inspect(); }}
          />
          {#if !pkcs12Summary}
            <div><Button variant="outline" size="sm" onclick={inspect} disabled={!canInspect}>{inspecting ? "Açılıyor…" : "Sertifikayı göster"}</Button></div>
          {/if}
        </div>
      {/if}
    {/if}

    {#if summary && !report}
      <div class="grid gap-1 rounded-md bg-black/5 px-3 py-2 text-xs dark:bg-white/10" role="group" aria-label="Sertifika özeti">
        {#each certificateSummaryRows(summary) as [label, value] (label)}
          <p><span class="text-muted-foreground">{label}:</span> <span class="break-all">{value}</span></p>
        {/each}
        {#each certificateWarnings(summary) as warning (warning)}
          <p class="text-amber-700 dark:text-amber-400">{warning}</p>
        {/each}
        <p class="text-muted-foreground">Sertifikanın güven zinciri ve iptal durumu değerlendirilmez.</p>
      </div>
    {/if}

    {#if running}
      <div class="grid gap-1.5" role="status">
        <p class="text-xs">{source === "keychain" ? "İmzalanıyor (sistem izin isteyebilir) ve bağımsız olarak doğrulanıyor…" : "İmzalanıyor ve bağımsız olarak doğrulanıyor…"}</p>
        <div class="h-1.5 w-full overflow-hidden rounded bg-black/10 dark:bg-white/10"><div class="signing-progress h-full w-1/3 rounded bg-primary"></div></div>
      </div>
    {/if}
    {#if report}
      <div class="grid gap-1 rounded-md bg-black/5 px-3 py-2 text-xs dark:bg-white/10" role="status">
        <p class="font-medium">{SIGNING_RESULT_TEXT}</p>
        {#each signingResultDetails(report) as line, index (index)}
          <p class="text-muted-foreground">{line}</p>
        {/each}
      </div>
    {/if}
    {#if notice}
      <p class="rounded-md bg-black/5 px-3 py-2 text-xs dark:bg-white/10" role="status">{notice}</p>
    {/if}
    {#if error}
      <p class="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert">{error}</p>
    {/if}
  </div>
  {#snippet footer()}
    {#if running}
      <Button variant="outline" size="sm" onclick={cancel}>İptal</Button>
    {:else}
      <Button variant="outline" size="sm" onclick={close}>Kapat</Button>
      {#if report && onopen}
        <Button variant="outline" size="sm" onclick={openSigned}>İmzalı dosyayı aç</Button>
      {/if}
    {/if}
    {#if !report}
      <Button size="sm" onclick={sign} disabled={!canSign}>{running ? "İmzalanıyor…" : "İmzala ve kaydet…"}</Button>
    {/if}
  {/snippet}
</AppDialog>

<style>
  .signing-progress {
    animation: signing-indeterminate 1.2s ease-in-out infinite;
  }
  @keyframes signing-indeterminate {
    from { transform: translateX(-100%); }
    to { transform: translateX(300%); }
  }
  @media (prefers-reduced-motion: reduce) {
    .signing-progress { animation: none; width: 100%; opacity: 0.5; }
  }
</style>
