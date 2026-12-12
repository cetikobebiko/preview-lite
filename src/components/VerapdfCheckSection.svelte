<script>
  // External PDF/UA machine check with the user's own veraPDF (Prompt 12). Kept apart
  // from the basic audit: separate model, separate section, its own feature notice.
  // Validator text is rendered as plain text only.
  import { onDestroy, untrack } from "svelte";
  import { open } from "@tauri-apps/plugin-dialog";
  import { Button } from "$lib/components/ui/button";
  import FeatureNotice from "./FeatureNotice.svelte";
  import { getFeaturePresentation, getRuntimeFeatureContext } from "../featureRegistry.js";
  import { startVerapdfCheckAction } from "../services/actions.js";
  import { getVerapdfPath, setVerapdfPath } from "../configManager.js";
  import { createVerapdfCheckState } from "../stores/verapdfCheckState.svelte.js";
  import { createVerapdfCheckController } from "../services/app/verapdfCheckController.js";
  import {
    HUMAN_CHECKS_NOTE,
    INSTALL_GUIDANCE_RESULTS,
    PROFILE_LABELS,
    VERAPDF_INSTALL_URL,
    profileFromReference,
    profileWarning,
    resultHeadline,
    ruleLabel,
  } from "../features/accessibility/verapdfReport.js";

  let { sessionId = "", contentGeneration = 0, referenceProfile = null } = $props();

  const featureContext = getRuntimeFeatureContext();
  const presentation = getFeaturePresentation("pdf_ua_machine_validation", featureContext);
  const check = createVerapdfCheckState();
  const controller = createVerapdfCheckController({
    state: check,
    startCheck: (session, generation, profile) =>
      startVerapdfCheckAction(session, generation, profile, featureContext),
    getContext: () => ({ sessionId, contentGeneration }),
  });

  let chosenProfile = $state(null);
  let profileTouched = false;
  let configuredPath = $state(getVerapdfPath());
  let pathError = $state("");

  $effect(() => {
    const suggested = profileFromReference(referenceProfile);
    untrack(() => {
      if (!profileTouched) chosenProfile = suggested;
    });
  });

  $effect(() => {
    sessionId;
    contentGeneration;
    untrack(() => controller.reconcileContext());
  });

  onDestroy(() => controller.destroy());

  const report = $derived(check.report);
  const stale = $derived(check.isStaleFor(sessionId, contentGeneration));
  const warning = $derived(profileWarning(referenceProfile, chosenProfile));
  const canRun = $derived(
    presentation.runnable && Boolean(sessionId) && Boolean(chosenProfile) && !check.isRunning,
  );

  const RESOLUTION = {
    configured_path: "ayarlardaki yol",
    path_lookup: "PATH",
    known_install_location: "bilinen kurulum dizini",
    unresolved: "bulunamadı",
  };

  function chooseProfile(profile) {
    profileTouched = true;
    chosenProfile = profile;
  }

  async function chooseLauncher() {
    pathError = "";
    try {
      const selected = await open({
        multiple: false,
        directory: false,
        title: "veraPDF başlatıcısını seçin (verapdf ya da verapdf.bat)",
      });
      if (typeof selected !== "string" || !selected) return;
      await setVerapdfPath(selected);
      configuredPath = getVerapdfPath();
    } catch (error) {
      pathError = error?.message ?? String(error);
    }
  }

  async function clearLauncher() {
    pathError = "";
    await setVerapdfPath("");
    configuredPath = getVerapdfPath();
  }
</script>

<section class="verapdf-section" aria-labelledby="verapdf-section-title" data-testid="verapdf-section">
  <h3 id="verapdf-section-title" class="text-sm font-semibold mb-1">Harici makine doğrulaması (veraPDF)</h3>
  <FeatureNotice featureId="pdf_ua_machine_validation" context={featureContext} />
  <p class="text-xs text-muted-foreground mb-3">
    Belgenin değişmez kopyası, bu bilgisayarda kurulu veraPDF ile PDF/UA makine kontrollerinden
    geçirilir. Bu bölüm temel denetimden ayrıdır; veraPDF ve Java uygulamayla gelmez.
  </p>

  <fieldset class="mb-3 text-xs" disabled={check.isRunning}>
    <legend class="font-medium mb-1">Profil</legend>
    {#each ["ua1", "ua2"] as profile (profile)}
      <label class="mr-4 inline-flex items-center gap-1">
        <input
          type="radio"
          name="verapdf-profile"
          value={profile}
          checked={chosenProfile === profile}
          onchange={() => chooseProfile(profile)}
        />
        {PROFILE_LABELS[profile]}
      </label>
    {/each}
    {#if !chosenProfile}
      <p class="mt-1 text-muted-foreground">Belgenin sürümü ya da beyanı profili belirlemiyor; bir profil seçin.</p>
    {/if}
  </fieldset>
  {#if warning}
    <div class="mb-3 p-2 text-xs border border-yellow-500/30 bg-yellow-500/10 text-warning-foreground rounded-md" role="note">{warning}</div>
  {/if}

  <div class="flex flex-wrap gap-2 mb-3">
    <Button size="sm" disabled={!canRun} onclick={() => controller.run(chosenProfile)}>veraPDF ile denetle</Button>
    {#if check.isRunning}
      <Button size="sm" variant="outline" onclick={() => controller.cancel()}>İptal</Button>
    {/if}
  </div>

  <div class="mb-3 text-xs text-muted-foreground">
    <div>
      veraPDF konumu:
      {#if configuredPath}<span class="break-all text-foreground">{configuredPath}</span>{:else}otomatik arama (PATH, Homebrew, ~/verapdf){/if}
    </div>
    <div class="mt-1 flex flex-wrap gap-2">
      <Button size="sm" variant="outline" disabled={check.isRunning} onclick={chooseLauncher}>veraPDF konumunu seç…</Button>
      {#if configuredPath}
        <Button size="sm" variant="ghost" disabled={check.isRunning} onclick={clearLauncher}>Otomatik aramaya dön</Button>
      {/if}
    </div>
    {#if pathError}<div class="mt-1 text-red-700 dark:text-red-300">{pathError}</div>{/if}
  </div>

  <div aria-live="polite">
    {#if check.isRunning}
      <div class="text-xs text-muted-foreground mb-2">veraPDF çalışıyor…</div>
    {:else if check.wasCancelled}
      <div class="text-xs text-muted-foreground mb-2">Doğrulama iptal edildi.</div>
    {:else if check.error}
      <div class="p-2 mb-2 text-xs rounded-md border border-red-500/30 bg-red-500/10 text-red-700 dark:text-red-300">{check.error}</div>
    {:else if report && stale}
      <div class="p-2 mb-2 text-xs rounded-md border border-yellow-500/30 bg-yellow-500/10 text-warning-foreground">Belge değişti; yeniden çalıştırın.</div>
    {:else if report}
      {@const passed = report.machineValidationResult === "machine_checks_passed"}
      {@const failed = report.machineValidationResult === "machine_checks_failed"}
      <div
        class="p-2 mb-2 text-xs rounded-md border {passed ? 'border-blue-500/30 bg-blue-500/10 text-blue-700 dark:text-blue-300' : failed ? 'border-red-500/30 bg-red-500/10 text-red-700 dark:text-red-300' : 'border-yellow-500/30 bg-yellow-500/10 text-warning-foreground'}"
        data-result={report.machineValidationResult}
      >
        <div class="font-semibold">{resultHeadline(report)}</div>
        {#if report.detail}<div class="mt-1">{report.detail}</div>{/if}
      </div>
      <dl class="grid grid-cols-2 gap-1 text-xs mb-2">
        <dt class="text-muted-foreground">Doğrulayıcı</dt><dd>{report.validatorName} {report.validatorVersion ?? "—"}</dd>
        <dt class="text-muted-foreground">Profil</dt><dd>{PROFILE_LABELS[report.profile]}{#if report.profileName} · {report.profileName}{/if}</dd>
        <dt class="text-muted-foreground">Bulunma yolu</dt><dd>{RESOLUTION[report.toolResolution] ?? report.toolResolution}</dd>
        {#if passed || failed}
          <dt class="text-muted-foreground">Geçen / başarısız kural</dt><dd>{report.passedRuleCount} / {report.failedRuleCount}</dd>
          <dt class="text-muted-foreground">Başarısız kontrol</dt><dd>{report.failedCheckCount}</dd>
          <dt class="text-muted-foreground">Rapor özeti</dt><dd class="break-all">{report.reportDigest}</dd>
        {/if}
      </dl>
      {#if failed}
        <ul class="space-y-1 text-xs mb-2" aria-label="Başarısız veraPDF kuralları">
          {#each report.failedRules as rule, index (index)}
            <li class="p-2 bg-muted/60 rounded-md border border-border">
              <div class="font-medium">{ruleLabel(rule)}{#if rule.failedChecks !== null} · {rule.failedChecks} kontrol{/if}</div>
              {#if rule.description}<div class="text-muted-foreground">{rule.description}</div>{/if}
            </li>
          {/each}
        </ul>
        {#if report.failedRulesTruncated}
          <div class="text-xs text-muted-foreground mb-2">İlk {report.failedRules.length} kural gösteriliyor; toplam {report.failedRuleCount}.</div>
        {/if}
      {/if}
      {#if INSTALL_GUIDANCE_RESULTS.has(report.machineValidationResult)}
        <div class="text-xs text-muted-foreground mb-2">
          veraPDF'i (1.30.2 ya da daha yeni) ve gerekiyorsa bir Java çalışma ortamını kendiniz kurun:
          <span class="select-all text-foreground">{VERAPDF_INSTALL_URL}</span>. macOS'ta Homebrew ile
          <code class="select-all">brew install verapdf</code> Java'yı da getirir. Uygulama hiçbir şey indirmez.
        </div>
      {/if}
    {/if}
  </div>

  <p class="text-xs text-warning-foreground" data-testid="verapdf-human-checks">{HUMAN_CHECKS_NOTE}</p>
</section>
