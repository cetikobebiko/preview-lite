<script>
  // İmza Ayarları (Prompt 11 G4/G5): Güven deposu (sistem kök deposu + özel X.509 CA
  // sertifikaları) ile zaman damgası (TSA) ve iptal denetimi (OCSP/CRL) tercihleri.
  //
  // Güvenlik kuralları:
  // - Varsayılan mod fail-closed çevrimdışıdır (offline_only: true, ağ çağrısı yok).
  // - Gömülü veya sabit kodlu TSA adresi yoktur; TSA uç noktaları yalnız kullanıcı tarafından eklenir.
  // - Hiçbir özel anahtar veya parola alanı bulunmaz; yalnızca açık X.509 CA sertifikaları eklenir.
  // - Başarı bildirimi yalnız backend kalıcı kaydı onayladıktan sonra tetiklenir.
  import { onMount } from "svelte";
  import AppDialog from "./AppDialog.svelte";
  import FeatureNotice from "./FeatureNotice.svelte";
  import { Button } from "$lib/components/ui/button";
  import { Input } from "$lib/components/ui/input";
  import { Label } from "$lib/components/ui/label";
  import { open } from "@tauri-apps/plugin-dialog";
  import {
    getSignatureSettingsAction,
    importTrustAnchorFileAction,
    saveSignatureSettingsAction,
  } from "../services/actions.js";

  let { onsaved = null, onclose = null } = $props();

  let loading = $state(true);
  let saving = $state(false);
  let importing = $state(false);
  let loadError = $state("");
  let saveError = $state("");
  let importNotice = $state("");

  // G4: Güven deposu taslağı
  let usePlatformTrustStore = $state(true);
  let customAnchors = $state([]);

  // G5: TSA ve iptal taslağı (fail-closed çevrimdışı varsayılan)
  let offlineOnly = $state(true);
  let allowRevocationNetwork = $state(false);
  let allowHttpForOcspCrl = $state(true);
  let tsaEndpoints = $state([]);
  let defaultTsaId = $state(null);

  // TSA ekle / düzenle satır içi form durumu
  let editingEndpointId = $state(null);
  let tsaLabelDraft = $state("");
  let tsaUrlDraft = $state("");
  let tsaTimeoutDraft = $state(10);
  let tsaEnabledDraft = $state(true);
  let tsaFormError = $state("");

  const busy = $derived(loading || saving || importing);

  function hydrateFromSettings(settings) {
    const trust = settings?.trust ?? {};
    const ltv = settings?.ltv ?? {};
    usePlatformTrustStore = trust.use_platform_trust_store !== false;
    customAnchors = Array.isArray(trust.custom_trust_anchors_pem)
      ? trust.custom_trust_anchors_pem.map((anchor) => ({ ...anchor }))
      : [];
    tsaEndpoints = Array.isArray(ltv.tsa_endpoints)
      ? ltv.tsa_endpoints.map((ep) => ({ ...ep }))
      : [];
    defaultTsaId = typeof ltv.default_tsa_id === "string" && ltv.default_tsa_id ? ltv.default_tsa_id : null;
    offlineOnly = ltv.offline_only !== false;
    allowRevocationNetwork = Boolean(ltv.allow_revocation_network);
    allowHttpForOcspCrl = ltv.allow_http_for_ocsp_crl !== false;
  }

  async function loadSettings() {
    loading = true;
    loadError = "";
    try {
      const settings = await getSignatureSettingsAction();
      hydrateFromSettings(settings);
    } catch (cause) {
      loadError = cause?.userMessage || cause?.message || "İmza ayarları yüklenemedi.";
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    void loadSettings();
  });

  async function handleImportAnchor() {
    if (busy) return;
    saveError = "";
    importNotice = "";
    const chosen = await open({
      title: "Kök CA sertifikası ekle (.pem / .crt / .der)",
      multiple: false,
      directory: false,
      filters: [{ name: "X.509 Sertifika", extensions: ["pem", "crt", "cer", "der"] }],
    });
    if (typeof chosen !== "string" || !chosen) return;
    importing = true;
    try {
      const imported = await importTrustAnchorFileAction(chosen);
      const list = Array.isArray(imported) ? imported : [];
      if (list.length === 0) {
        importNotice = "Dosyada içe aktarılabilir CA sertifikası bulunamadı.";
        return;
      }
      const existingFingerprints = new Set(customAnchors.map((anchor) => anchor.fingerprint_sha256));
      const added = [];
      let skippedDuplicates = 0;
      for (const anchor of list) {
        if (existingFingerprints.has(anchor.fingerprint_sha256)) {
          skippedDuplicates += 1;
          continue;
        }
        existingFingerprints.add(anchor.fingerprint_sha256);
        added.push({ ...anchor });
      }
      if (added.length > 0) {
        customAnchors = [...customAnchors, ...added];
      }
      if (added.length > 0 && skippedDuplicates > 0) {
        importNotice = `${added.length} kök sertifika eklendi; ${skippedDuplicates} yinelenen sertifika atlandı.`;
      } else if (added.length > 0) {
        importNotice = `${added.length} kök sertifika taslağa eklendi. Kalıcı olması için Kaydet'e basın.`;
      } else {
        importNotice = "Seçilen sertifika zaten listede bulunuyor.";
      }
    } catch (cause) {
      saveError = cause?.userMessage || cause?.message || "Kök sertifika içe aktarılamadı.";
    } finally {
      importing = false;
    }
  }

  function removeAnchor(fingerprint) {
    if (busy) return;
    customAnchors = customAnchors.filter((anchor) => anchor.fingerprint_sha256 !== fingerprint);
    importNotice = "";
  }

  function resetTsaDraft() {
    editingEndpointId = null;
    tsaLabelDraft = "";
    tsaUrlDraft = "";
    tsaTimeoutDraft = 10;
    tsaEnabledDraft = true;
    tsaFormError = "";
  }

  function startEditEndpoint(endpoint) {
    if (busy) return;
    editingEndpointId = endpoint.id;
    tsaLabelDraft = endpoint.label;
    tsaUrlDraft = endpoint.url;
    tsaTimeoutDraft = endpoint.timeout_secs;
    tsaEnabledDraft = endpoint.enabled;
    tsaFormError = "";
  }

  function validateTsaDraft() {
    const label = tsaLabelDraft.trim();
    const url = tsaUrlDraft.trim();
    const timeout = Number(tsaTimeoutDraft);
    if (!label) return "TSA etiketi boş olamaz.";
    if (label.length > 128) return "TSA etiketi en fazla 128 karakter olabilir.";
    if (!url) return "TSA URL adresi boş olamaz.";
    if (!url.toLowerCase().startsWith("https://")) {
      return "TSA sunucu adresi yalnızca https:// ile başlamalıdır.";
    }
    if (/[\s\\#]/.test(url)) {
      return "TSA URL adresi boşluk, ters eğik çizgi veya parça (#) içeremez.";
    }
    const afterScheme = url.slice("https://".length);
    const authority = afterScheme.split(/[/?]/, 1)[0];
    if (!authority || authority.includes("@") || authority.toLowerCase().includes("%40")) {
      return "TSA URL adresi geçerli bir ana makine içermeli ve gömülü kimlik bilgisi taşımamalıdır.";
    }
    if (!Number.isInteger(timeout) || timeout < 1 || timeout > 30) {
      return "Zaman aşımı 1 ile 30 saniye arasında tam sayı olmalıdır.";
    }
    return "";
  }

  function createEndpointId() {
    if (typeof globalThis.crypto?.randomUUID === "function") {
      return `tsa-${globalThis.crypto.randomUUID().slice(0, 12)}`;
    }
    return `tsa-${Date.now()}-${Math.floor(Math.random() * 10000)}`;
  }

  function submitTsaDraft() {
    if (busy) return;
    const validation = validateTsaDraft();
    if (validation) {
      tsaFormError = validation;
      return;
    }
    tsaFormError = "";
    saveError = "";
    const entry = {
      id: editingEndpointId ?? createEndpointId(),
      label: tsaLabelDraft.trim(),
      url: tsaUrlDraft.trim(),
      timeout_secs: Number(tsaTimeoutDraft),
      enabled: Boolean(tsaEnabledDraft),
    };
    if (editingEndpointId) {
      tsaEndpoints = tsaEndpoints.map((ep) => (ep.id === editingEndpointId ? entry : ep));
    } else {
      if (tsaEndpoints.length >= 32) {
        tsaFormError = "En fazla 32 TSA uç noktası eklenebilir.";
        return;
      }
      tsaEndpoints = [...tsaEndpoints, entry];
      if (!defaultTsaId && entry.enabled) {
        defaultTsaId = entry.id;
      }
    }
    resetTsaDraft();
  }

  function toggleEndpointEnabled(id) {
    if (busy) return;
    tsaEndpoints = tsaEndpoints.map((ep) => (ep.id === id ? { ...ep, enabled: !ep.enabled } : ep));
  }

  function removeEndpoint(id) {
    if (busy) return;
    tsaEndpoints = tsaEndpoints.filter((ep) => ep.id !== id);
    if (defaultTsaId === id) {
      const fallback = tsaEndpoints.find((ep) => ep.enabled) ?? tsaEndpoints[0] ?? null;
      defaultTsaId = fallback ? fallback.id : null;
    }
    if (editingEndpointId === id) {
      resetTsaDraft();
    }
  }

  function buildPayload() {
    const validDefault =
      defaultTsaId && tsaEndpoints.some((ep) => ep.id === defaultTsaId) ? defaultTsaId : null;
    return {
      trust: {
        use_platform_trust_store: Boolean(usePlatformTrustStore),
        custom_trust_anchors_pem: customAnchors.map((anchor) => ({
          id: anchor.id,
          label: anchor.label,
          fingerprint_sha256: anchor.fingerprint_sha256,
          subject: anchor.subject,
          not_before: anchor.not_before,
          not_after: anchor.not_after,
          der_b64: anchor.der_b64,
        })),
      },
      ltv: {
        tsa_endpoints: tsaEndpoints.map((ep) => ({
          id: ep.id,
          label: ep.label,
          url: ep.url,
          timeout_secs: Number(ep.timeout_secs),
          enabled: Boolean(ep.enabled),
        })),
        default_tsa_id: validDefault,
        offline_only: Boolean(offlineOnly),
        allow_revocation_network: Boolean(allowRevocationNetwork),
        allow_http_for_ocsp_crl: Boolean(allowHttpForOcspCrl),
      },
    };
  }

  async function handleSave() {
    if (busy) return;
    saveError = "";
    saving = true;
    try {
      const saved = await saveSignatureSettingsAction(buildPayload());
      hydrateFromSettings(saved);
      onsaved?.(saved);
      onclose?.();
    } catch (cause) {
      saveError = cause?.userMessage || cause?.message || "İmza ayarları kaydedilemedi.";
    } finally {
      saving = false;
    }
  }

  function handleCancel() {
    if (saving || importing) return;
    onclose?.();
  }
</script>

<AppDialog
  title="İmza Ayarları (TSA ve Güven Deposu)"
  description="Doğrulama güven deposu kök sertifikalarını ve PAdES B-T/B-LT/B-LTA zaman damgası / iptal tercihlerini yönetin."
  size="lg"
  dismissible={!busy}
  onclose={handleCancel}
>
  <div class="grid max-h-[68vh] gap-4 overflow-y-auto pr-1 text-xs" data-testid="signature-settings-modal">
    <FeatureNotice featureId="signature_settings" compact />

    {#if loading}
      <p class="text-muted-foreground" role="status">İmza ayarları yükleniyor…</p>
    {:else}
      {#if loadError}
        <div class="rounded-md bg-destructive/10 px-3 py-2 text-destructive" role="alert">
          {loadError}
        </div>
      {/if}

      {#if saveError}
        <div class="rounded-md bg-destructive/10 px-3 py-2 text-destructive" role="alert">
          {saveError}
        </div>
      {/if}

      <!-- G4: Güven Deposu -->
      <section class="grid gap-2.5 rounded-md border p-3" aria-label="Güven Deposu">
        <header class="grid gap-0.5">
          <h3 class="text-sm font-semibold">Güven Deposu (G4)</h3>
          <p class="text-[11px] text-muted-foreground">
            Kök CA sertifikaları yalnızca çevrimdışı X.509 zincir doğrulamasında kullanılır; özel anahtar dosyaları reddedilir.
          </p>
        </header>

        <label class="flex items-center gap-2">
          <input
            type="checkbox"
            class="accent-primary"
            bind:checked={usePlatformTrustStore}
            disabled={busy}
          />
          <span>Sistem güven deposunu kullan (macOS / Linux / Windows)</span>
        </label>

        <div class="flex items-center justify-between gap-2 pt-1">
          <span class="font-medium text-muted-foreground">
            Özel Kök Sertifikalar ({customAnchors.length})
          </span>
          <Button variant="outline" size="sm" onclick={handleImportAnchor} disabled={busy}>
            {importing ? "İçe aktarılıyor…" : "Kök Sertifika Ekle (.pem / .crt / .der)…"}
          </Button>
        </div>

        {#if importNotice}
          <p class="rounded-md bg-black/5 px-2.5 py-1.5 text-[11px] text-muted-foreground dark:bg-white/10" role="status">
            {importNotice}
          </p>
        {/if}

        {#if customAnchors.length === 0}
          <p class="text-[11px] text-muted-foreground">Özel kök sertifika eklenmemiş.</p>
        {:else}
          <ul class="grid gap-2" data-testid="custom-trust-anchors-list">
            {#each customAnchors as anchor (anchor.fingerprint_sha256)}
              <li class="flex items-start justify-between gap-2 rounded-md border px-2.5 py-2">
                <div class="grid min-w-0 gap-0.5">
                  <span class="font-medium break-all">{anchor.subject || anchor.label}</span>
                  <span class="text-[11px] text-muted-foreground">
                    Geçerlilik: {anchor.not_before} – {anchor.not_after}
                  </span>
                  <span class="font-mono text-[10px] break-all text-muted-foreground">
                    SHA-256: {anchor.fingerprint_sha256}
                  </span>
                </div>
                <Button
                  variant="outline"
                  size="sm"
                  onclick={() => removeAnchor(anchor.fingerprint_sha256)}
                  disabled={busy}
                  aria-label="Kök sertifikayı kaldır"
                >
                  Kaldır
                </Button>
              </li>
            {/each}
          </ul>
        {/if}
      </section>

      <!-- G5: Zaman Damgası (TSA) ve İptal -->
      <section class="grid gap-2.5 rounded-md border p-3" aria-label="Zaman Damgası ve İptal">
        <header class="grid gap-0.5">
          <h3 class="text-sm font-semibold">Zaman Damgası (TSA) ve İptal (G5)</h3>
          <p class="text-[11px] text-muted-foreground">
            Varsayılan mod çevrimdışıdır. PAdES B-T / B-LT / B-LTA zaman damgası veya çevrimiçi iptal sorgusu için çevrimdışı modu kapatmanız gerekir.
          </p>
        </header>

        <div class="grid gap-1.5">
          <label class="flex items-center gap-2">
            <input
              type="checkbox"
              class="accent-primary"
              bind:checked={offlineOnly}
              disabled={busy}
            />
            <span>Yalnız çevrimdışı mod (ağ çağrısı yok)</span>
          </label>
          {#if offlineOnly}
            <p class="pl-5 text-[11px] text-muted-foreground">
              Çevrimdışı mod etkin: TSA istekleri ve çevrimiçi OCSP/CRL sorguları yapılmaz. B-T/B-LT/B-LTA kullanmak için bu seçeneği kapatın.
            </p>
          {/if}

          <label class="flex items-center gap-2" class:opacity-60={offlineOnly}>
            <input
              type="checkbox"
              class="accent-primary"
              bind:checked={allowRevocationNetwork}
              disabled={offlineOnly || busy}
            />
            <span>İptal denetimi için çevrimiçi OCSP/CRL sorgularına izin ver</span>
          </label>

          <label class="flex items-center gap-2">
            <input
              type="checkbox"
              class="accent-primary"
              bind:checked={allowHttpForOcspCrl}
              disabled={busy}
            />
            <span>OCSP/CRL için HTTP bağlantılarına izin ver</span>
          </label>
          <p class="pl-5 text-[11px] text-muted-foreground">
            OCSP/CRL adresleri (AIA/CDP) genellikle düz HTTP kullanır; zaman damgası (TSA) sunucuları her zaman HTTPS gerektirir.
          </p>
        </div>

        <div class="grid gap-2 border-t pt-2.5">
          <span class="font-medium text-muted-foreground">
            Kullanıcı Yapılandırmalı TSA Sunucuları ({tsaEndpoints.length})
          </span>

          {#if tsaEndpoints.length === 0}
            <p class="text-[11px] text-muted-foreground" data-testid="tsa-empty-state">
              Yapılandırılmış TSA sunucusu yok. TSA adresleri yalnız kullanıcı tarafından eklenir; varsayılan veya sabit kodlu sunucu bulunmaz.
            </p>
          {:else}
            <ul class="grid gap-2" data-testid="tsa-endpoints-list">
              {#each tsaEndpoints as endpoint (endpoint.id)}
                <li class="flex flex-wrap items-center justify-between gap-2 rounded-md border px-2.5 py-2">
                  <div class="grid min-w-0 flex-1 gap-0.5">
                    <div class="flex items-center gap-2">
                      <span class="font-medium">{endpoint.label}</span>
                      {#if defaultTsaId === endpoint.id}
                        <span class="rounded bg-primary/10 px-1.5 py-0.5 text-[10px] font-medium text-primary">
                          Varsayılan
                        </span>
                      {/if}
                      {#if !endpoint.enabled}
                        <span class="rounded bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground">
                          Devre dışı
                        </span>
                      {/if}
                    </div>
                    <span class="font-mono text-[11px] break-all text-muted-foreground">
                      {endpoint.url} · {endpoint.timeout_secs} sn
                    </span>
                  </div>
                  <div class="flex flex-wrap items-center gap-1.5">
                    <label class="flex items-center gap-1 text-[11px]">
                      <input
                        type="radio"
                        name="default-tsa-endpoint"
                        value={endpoint.id}
                        checked={defaultTsaId === endpoint.id}
                        onchange={() => (defaultTsaId = endpoint.id)}
                        disabled={busy || !endpoint.enabled}
                      />
                      Varsayılan
                    </label>
                    <Button
                      variant="outline"
                      size="sm"
                      onclick={() => toggleEndpointEnabled(endpoint.id)}
                      disabled={busy}
                    >
                      {endpoint.enabled ? "Devre dışı bırak" : "Etkinleştir"}
                    </Button>
                    <Button
                      variant="outline"
                      size="sm"
                      onclick={() => startEditEndpoint(endpoint)}
                      disabled={busy}
                    >
                      Düzenle
                    </Button>
                    <Button
                      variant="outline"
                      size="sm"
                      onclick={() => removeEndpoint(endpoint.id)}
                      disabled={busy}
                    >
                      Kaldır
                    </Button>
                  </div>
                </li>
              {/each}
            </ul>
          {/if}

          <!-- TSA Ekle / Düzenle formu -->
          <div class="grid gap-2 rounded-md bg-black/5 p-2.5 dark:bg-white/10" data-testid="tsa-endpoint-form">
            <span class="font-medium">
              {editingEndpointId ? "TSA Sunucusunu Düzenle" : "Yeni TSA Sunucusu Ekle"}
            </span>
            <div class="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <div class="grid gap-1">
                <Label for="tsa-label" class="text-[11px] text-muted-foreground">Etiket</Label>
                <Input
                  id="tsa-label"
                  type="text"
                  bind:value={tsaLabelDraft}
                  placeholder="Kurumsal TSA"
                  disabled={busy}
                />
              </div>
              <div class="grid gap-1">
                <Label for="tsa-timeout" class="text-[11px] text-muted-foreground">Zaman aşımı (1–30 sn)</Label>
                <Input
                  id="tsa-timeout"
                  type="number"
                  min={1}
                  max={30}
                  bind:value={tsaTimeoutDraft}
                  disabled={busy}
                />
              </div>
            </div>
            <div class="grid gap-1">
              <Label for="tsa-url" class="text-[11px] text-muted-foreground">HTTPS URL</Label>
              <Input
                id="tsa-url"
                type="url"
                bind:value={tsaUrlDraft}
                placeholder="https://tsa.ornek.invalid/tsp"
                disabled={busy}
              />
            </div>
            <label class="flex items-center gap-2 text-[11px]">
              <input type="checkbox" class="accent-primary" bind:checked={tsaEnabledDraft} disabled={busy} />
              <span>Etkin</span>
            </label>
            {#if tsaFormError}
              <p class="text-[11px] text-destructive" role="alert">{tsaFormError}</p>
            {/if}
            <div class="flex items-center gap-2">
              <Button variant="outline" size="sm" onclick={submitTsaDraft} disabled={busy}>
                {editingEndpointId ? "Uç Noktayı Güncelle" : "TSA Ekle"}
              </Button>
              {#if editingEndpointId}
                <Button variant="ghost" size="sm" onclick={resetTsaDraft} disabled={busy}>
                  Düzenlemeyi İptal Et
                </Button>
              {/if}
            </div>
          </div>
        </div>
      </section>
    {/if}
  </div>

  {#snippet footer()}
    <Button variant="outline" size="sm" onclick={handleCancel} disabled={saving || importing}>
      İptal
    </Button>
    <Button size="sm" onclick={handleSave} disabled={busy}>
      {saving ? "Kaydediliyor…" : "Kaydet"}
    </Button>
  {/snippet}
</AppDialog>
