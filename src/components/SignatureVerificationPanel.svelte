<script>
  // Signature verification panel (Prompt 11 G2/G4/G5).
  // Every dimension (cryptographic integrity, trust evaluation, timestamp verification,
  // revocation status, and PAdES detected vs validated level) is shown on its own; there
  // is deliberately no single green "valid" mark.
  import { onDestroy, untrack } from "svelte";
  import { Button } from "$lib/components/ui/button";
  import { save } from "@tauri-apps/plugin-dialog";
  import FeatureNotice from "./FeatureNotice.svelte";
  import { getFeaturePresentation, getRuntimeFeatureContext } from "../featureRegistry.js";
  import {
    startEnablePadesLtvAction,
    startSignatureInspectionAction,
  } from "../services/actions.js";
  import {
    isTsaSettingsError,
    ltvFileName,
    ltvResultDetails,
    signingErrorMessage,
  } from "../services/padesSigning.js";
  import { createSignatureVerificationState } from "../stores/signatureVerificationState.svelte.js";
  import { createSignatureVerificationController } from "../services/app/signatureVerificationController.js";

  let {
    sessionId = "",
    contentGeneration = 0,
    isPdf = true,
    fileName = "",
    ltvAvailable = null,
    onOpenSignatureSettings = null,
    onLtvAdded = null,
    onOpenFile = null,
  } = $props();

  const featureContext = getRuntimeFeatureContext();
  const presentation = getFeaturePresentation("signature_verification", featureContext);
  const ltvPresentation = getFeaturePresentation("ltv", featureContext);
  const verification = createSignatureVerificationState();
  const controller = createSignatureVerificationController({
    state: verification,
    startInspection: (session, generation) =>
      startSignatureInspectionAction(session, generation, featureContext),
    getContext: () => ({ sessionId, contentGeneration, isPdf }),
  });

  // LTV upgrade local state (Prompt 11 G5)
  let addArchiveTimestamp = $state(false);
  let ltvRunning = $state(false);
  let ltvError = $state("");
  let ltvErrorNeedsSettings = $state(false);
  let ltvReport = $state(null);
  let activeLtvJob = null;

  function cancelActiveLtv(markStale = false) {
    if (!activeLtvJob) return;
    if (markStale) activeLtvJob.stale = true;
    void Promise.resolve(activeLtvJob.handle?.cancel()).catch(() => {});
  }

  $effect(() => {
    const currentSession = sessionId;
    const currentGeneration = contentGeneration;
    isPdf;
    untrack(() => {
      controller.reconcileContext();
      if (
        activeLtvJob &&
        (activeLtvJob.sessionId !== currentSession || activeLtvJob.generation !== currentGeneration)
      ) {
        cancelActiveLtv(true);
      }
      ltvReport = null;
      ltvError = "";
      ltvErrorNeedsSettings = false;
    });
  });

  onDestroy(() => {
    controller.destroy();
    cancelActiveLtv(true);
  });

  const report = $derived(verification.report);
  const stale = $derived(verification.isStaleFor(sessionId, contentGeneration));
  const canRunLtv = $derived(
    (ltvAvailable ?? ltvPresentation.runnable) &&
      Boolean(report && report.totalSignatures >= 1 && isPdf && sessionId),
  );

  const INTEGRITY = {
    valid: "İmza kriptografik olarak bütün",
    valid_no_trust: "İmza kriptografik olarak bütün; imzalayanın güvenilirliği değerlendirilmedi",
    invalid: "Bütün değil: imzalı baytlar ya da imza değeri tutmuyor",
    indeterminate: "Belirlenemedi",
    unsupported_algorithm: "Desteklenmeyen ya da yasaklı algoritma; doğrulanmadı",
    malformed: "İmza verisi bozuk; doğrulanamadı",
  };
  const BYTE_RANGE = {
    valid: "Kurallara uygun",
    invalid: "Geçersiz",
    indeterminate: "Belirlenemedi",
  };
  const TRUST_STATUS = {
    trusted: "Güvenilen köke bağlandı",
    untrusted: "Güvenilmiyor",
    indeterminate: "Belirlenemedi",
    not_checked: "Değerlendirilmedi",
  };
  const CHAIN_STATUS = {
    built: "Zincir kuruldu",
    incomplete: "Eksik ara sertifika",
    loop: "Sertifika döngüsü",
    too_deep: "Zincir çok derin",
    signature_failed: "Sertifika imzası geçersiz",
    weak_algorithm: "Zayıf veya yasaklı algoritma",
  };
  const VALIDITY_STATUS = {
    within: "Geçerlilik süresi içinde",
    expired: "Süresi dolmuş",
    not_yet_valid: "Henüz geçerli değil",
    indeterminate: "Belirlenemedi",
  };
  const KEY_USAGE_STATUS = {
    valid: "Uygun",
    invalid: "Uygun değil",
    indeterminate: "Belirlenemedi",
  };
  const EKU_STATUS = {
    compatible: "Belge imzalamaya uygun",
    not_present: "Belirtilmemiş",
    incompatible: "Belge imzalamaya uygun değil",
    invalid: "Geçersiz",
  };
  const STORE_SOURCE = {
    platform_mac_os: "macOS sistem güven deposu",
    platform_linux: "Linux sistem güven deposu",
    platform_windows: "Windows sistem güven deposu",
    user_custom: "Özel kök deposu",
    test_override: "Test güven deposu",
  };
  const REVOCATION_STATUS = {
    good: "İptal edilmemiş",
    revoked: "İptal edilmiş",
    unknown: "Bilinmiyor",
    indeterminate: "Belirlenemedi",
    not_checked: "Değerlendirilmedi",
    network_failed: "Ağ hatası nedeniyle denetlenemedi",
    evidence_expired: "İptal kanıtının süresi dolmuş",
    malformed_evidence: "İptal kanıtı bozuk",
  };
  const REVOCATION_SOURCE = {
    ocsp_embedded_dss: "DSS gömülü OCSP",
    ocsp_online: "Çevrimiçi OCSP",
    crl_embedded_dss: "DSS gömülü CRL",
    crl_online: "Çevrimiçi CRL",
  };
  const TIMESTAMP_STATUS = {
    valid: "Doğrulandı",
    invalid: "Geçersiz",
    expired: "Süresi dolmuş",
    untrusted_tsa: "TSA güvenilmiyor",
    digest_mismatch: "Özet uyuşmuyor",
    indeterminate: "Belirlenemedi",
    not_verified: "Var, doğrulanmadı",
  };
  const MODIFICATION = {
    no_later_revision: "İmzadan sonra değişiklik yok",
    later_revision_permitted: "Sonraki revizyonlar izinli",
    later_revision_not_permitted: "Sonraki revizyonlar izinsiz",
    later_revision_unclassified: "İmzadan sonra revizyon var (izin durumu sınıflandırılmadı)",
    byte_range_invalid: "ByteRange geçersiz olduğu için değerlendirilemedi",
  };
  const DOCUMENT_MODIFICATION = {
    no_modifications: "Son imzadan sonra değişiklik yok",
    permitted_modifications_only: "Yalnız izinli değişiklikler",
    unauthorized_modifications_detected: "İzinsiz değişiklik var",
    indeterminate: "Belirlenemedi",
  };
  const PADES_DETECTED = {
    none: "PAdES işareti yok",
    pades_b_b: "B-B (yapısal işaretlere göre)",
    pades_b_t: "B-T (yapısal işaretlere göre)",
    pades_b_l_t: "B-LT (yapısal işaretlere göre)",
    pades_b_l_t_a: "B-LTA (yapısal işaretlere göre)",
  };
  const PADES_VALIDATED = {
    none: "Doğrulanmadı",
    pades_b_b: "PAdES B-B",
    pades_b_t: "PAdES B-T",
    pades_b_l_t: "PAdES B-LT",
    pades_b_l_t_a: "PAdES B-LTA",
  };
  const PERMISSION = {
    no_changes_permitted: "P=1: değişikliğe izin yok",
    form_fill_and_signing_permitted: "P=2: form doldurma ve imzalama",
    form_fill_signing_and_annotations: "P=3: form, imzalama ve açıklamalar",
  };
  const POLICY = {
    allowed: "izinli",
    deprecated: "eskimiş",
    disallowed: "yasaklı",
    indeterminate: "belirsiz",
    not_evaluated: "değerlendirilmedi",
  };
  const CERTIFICATE = {
    missing: "İmzalayan sertifikası CMS içinde yok",
    ambiguous: "Birden çok aday sertifika var",
    not_evaluated: "Değerlendirilemedi",
  };

  const negative = (value) => value === "invalid" || value === "malformed";
  const negativeTrust = (value) => value === "untrusted";
  const negativeRevocation = (value) => value === "revoked" || value === "malformed_evidence";
  const negativeTimestamp = (value) =>
    value === "invalid" || value === "digest_mismatch" || value === "untrusted_tsa";

  function integrityLabel(signature) {
    if (signature.integrity === "valid" && signature.trustStatus === "not_checked") {
      return INTEGRITY.valid_no_trust;
    }
    return INTEGRITY[signature.integrity] ?? signature.integrity;
  }

  function signerText(signature) {
    if (!signature.signer) return CERTIFICATE[signature.signerCertificate] ?? "—";
    const { commonName, organization, country } = signature.signer;
    return [commonName, organization, country].filter(Boolean).join(" · ") || signature.signer.issuer;
  }

  function formatUnixTime(unixSecs) {
    if (typeof unixSecs !== "number" || !Number.isFinite(unixSecs)) return null;
    try {
      return new Date(unixSecs * 1000).toISOString();
    } catch {
      return null;
    }
  }

  function trustSummaryParts(detail) {
    if (!detail) return [];
    const parts = [];
    if (detail.chainStatus) {
      parts.push(`Zincir: ${CHAIN_STATUS[detail.chainStatus] ?? detail.chainStatus}`);
    }
    if (detail.anchorStatus?.subject) {
      const storeLabel = detail.anchorStatus.store
        ? STORE_SOURCE[detail.anchorStatus.store] ?? detail.anchorStatus.store
        : null;
      parts.push(
        storeLabel
          ? `Kök: ${detail.anchorStatus.subject} (${storeLabel})`
          : `Kök: ${detail.anchorStatus.subject}`,
      );
    } else if (detail.storeSource) {
      parts.push(`Depo: ${STORE_SOURCE[detail.storeSource] ?? detail.storeSource}`);
    }
    if (detail.validityStatus) {
      parts.push(`Geçerlilik: ${VALIDITY_STATUS[detail.validityStatus] ?? detail.validityStatus}`);
    }
    if (detail.keyUsageStatus) {
      parts.push(`Anahtar kullanımı: ${KEY_USAGE_STATUS[detail.keyUsageStatus] ?? detail.keyUsageStatus}`);
    }
    if (detail.ekuStatus) {
      parts.push(`EKU: ${EKU_STATUS[detail.ekuStatus] ?? detail.ekuStatus}`);
    }
    return parts;
  }

  function revocationSummaryParts(detail) {
    if (!detail) return [];
    const parts = [];
    if (detail.source) {
      parts.push(`Kaynak: ${REVOCATION_SOURCE[detail.source] ?? detail.source}`);
    }
    const revokedAt = formatUnixTime(detail.revocationTimeUnix);
    if (revokedAt) {
      parts.push(`İptal zamanı: ${revokedAt}`);
    }
    const checkedAt = formatUnixTime(detail.checkedAtUnix);
    if (checkedAt) {
      parts.push(`Denetim zamanı: ${checkedAt}`);
    }
    if (detail.reason) {
      parts.push(`Neden: ${detail.reason}`);
    }
    return parts;
  }

  async function runEnableLtv() {
    if (!canRunLtv || ltvRunning) return;
    ltvError = "";
    ltvErrorNeedsSettings = false;
    ltvReport = null;
    const reqSession = sessionId;
    const reqGeneration = contentGeneration;
    const reqArchive = addArchiveTimestamp;
    ltvRunning = true;
    const job = { sessionId: reqSession, generation: reqGeneration, stale: false, handle: null };
    activeLtvJob = job;
    try {
      const targetPath = await save({
        title: "LTV eklenmiş dosyayı kaydet",
        defaultPath: ltvFileName(fileName),
        filters: [{ name: "PDF", extensions: ["pdf"] }],
      });
      if (!targetPath) return;
      if (job.stale || reqSession !== sessionId || reqGeneration !== contentGeneration) {
        ltvError = "Belge işlem sırasında değişti; LTV ekleme başlatılmadı.";
        return;
      }
      job.handle = startEnablePadesLtvAction(
        reqSession,
        reqGeneration,
        targetPath,
        { tsaEndpointId: null, addArchiveTimestamp: reqArchive },
        featureContext,
      );
      const outcome = await job.handle.promise;
      if (job.stale) return;
      ltvReport = outcome;
      onLtvAdded?.("LTV doğrulama verileri yeni dosyaya eklendi.");
    } catch (cause) {
      if (job.stale) return;
      ltvError = signingErrorMessage(cause);
      ltvErrorNeedsSettings = isTsaSettingsError(cause);
    } finally {
      if (activeLtvJob === job) activeLtvJob = null;
      ltvRunning = false;
    }
  }
</script>

<div class="flex flex-col gap-3 p-3 text-sm" data-testid="signature-verification-panel">
  <FeatureNotice featureId="signature_verification" compact />

  <p class="text-xs text-muted-foreground">
    Kriptografik bütünlük, sertifika güven değerlendirmesi, zaman damgası, iptal durumu ve PAdES seviyesi birbirinden ayrı raporlanır.
  </p>

  <div class="flex flex-wrap items-center gap-2">
    <Button
      size="sm"
      onclick={() => controller.run()}
      disabled={verification.isRunning || !presentation.runnable || !isPdf || !sessionId}
    >
      {verification.isRunning ? "Denetleniyor…" : report ? "Yeniden denetle" : "İmzaları denetle"}
    </Button>
    {#if verification.isRunning}
      <Button size="sm" variant="outline" onclick={() => controller.cancel()}>İptal</Button>
    {/if}
    {#if onOpenSignatureSettings}
      <Button size="sm" variant="outline" onclick={() => onOpenSignatureSettings()}>
        İmza Ayarları…
      </Button>
    {/if}
  </div>

  {#if verification.error}
    <p class="text-xs text-destructive" role="alert">{verification.error}</p>
  {/if}

  {#if report}
    {#if stale}
      <p class="rounded-md border px-2 py-1 text-xs" role="status" data-testid="signature-report-stale">
        Belge bu rapordan sonra değişti; rapor eski. Yeniden denetleyin.
      </p>
    {/if}

    <section class="flex flex-col gap-1" aria-label="Belge özeti">
      <p>
        {report.totalSignatures} imza · {report.revisionCount} revizyon
        {#if report.emptyFieldCount > 0}· {report.emptyFieldCount} boş imza alanı{/if}
      </p>
      <p class="text-xs text-muted-foreground">
        Belge değişikliği: {DOCUMENT_MODIFICATION[report.documentModification]}
      </p>
      {#if report.certificationPermission}
        <p class="text-xs text-muted-foreground">Sertifika izni: {PERMISSION[report.certificationPermission]}</p>
      {/if}
      {#if report.inspectionStatus !== "complete"}
        <p class="text-xs text-destructive">
          {report.inspectionStatus === "indeterminate"
            ? "Belge açılamadı; imzalar denetlenmedi."
            : "Denetim kısmi: bazı yapısal kaynaklar okunamadı."}
        </p>
      {/if}
      {#each report.findings as finding (finding.code + (finding.context ?? ""))}
        <p class="text-xs text-muted-foreground">• {finding.message}</p>
      {/each}
    </section>

    {#if report.dssSummary?.present}
      <section
        class="rounded-md border px-2.5 py-2 text-xs"
        aria-label="DSS Özeti"
        data-testid="signature-dss-summary"
      >
        <h3 class="font-medium">Belge Güvenlik Deposu (/DSS)</h3>
        <p class="mt-0.5 text-muted-foreground">
          {report.dssSummary.certCount} sertifika · {report.dssSummary.ocspCount} OCSP ·
          {report.dssSummary.crlCount} CRL · {report.dssSummary.vriCount} VRI
        </p>
      </section>
    {/if}

    {#if report.docTimestamps.length > 0}
      <section
        class="flex flex-col gap-1.5 rounded-md border px-2.5 py-2 text-xs"
        aria-label="Belge Zaman Damgaları"
        data-testid="signature-doc-timestamps"
      >
        <h3 class="font-medium">Belge Zaman Damgaları (/DocTimeStamp)</h3>
        {#each report.docTimestamps as docTs, index (index)}
          <div class="grid gap-0.5 border-t pt-1 first:border-t-0 first:pt-0">
            <div class="flex items-baseline justify-between gap-2">
              <span class="font-medium">{docTs.fieldName ?? `DocTimeStamp #${index + 1}`}</span>
              {#if docTs.revisionIndex !== null}
                <span class="text-muted-foreground">Revizyon {docTs.revisionIndex + 1}</span>
              {/if}
            </div>
            <p class:text-destructive={negativeTimestamp(docTs.status)}>
              Durum: {TIMESTAMP_STATUS[docTs.status] ?? docTs.status}
            </p>
            {#if docTs.genTimeUtc || docTs.genTimeUnix !== null}
              <p class="text-muted-foreground">
                Zaman (UTC): {docTs.genTimeUtc ?? formatUnixTime(docTs.genTimeUnix)}
              </p>
            {/if}
            {#if docTs.tsaSubject}
              <p class="break-words text-muted-foreground">TSA: {docTs.tsaSubject}</p>
            {/if}
            {#if docTs.trustStatus}
              <p class:text-destructive={negativeTrust(docTs.trustStatus)}>
                TSA güveni: {TRUST_STATUS[docTs.trustStatus] ?? docTs.trustStatus}
              </p>
            {/if}
          </div>
        {/each}
      </section>
    {/if}

    {#each report.signatures as signature (signature.id)}
      <article class="flex flex-col gap-1 rounded-md border p-2" data-testid="signature-card">
        <header class="flex items-baseline justify-between gap-2">
          <h3 class="truncate font-medium">{signature.fieldName ?? "(adsız alan)"}</h3>
          <span class="shrink-0 text-xs text-muted-foreground">
            {signature.kind === "document_timestamp" ? "Belge zaman damgası" : `Revizyon ${(signature.revisionIndex ?? -1) + 1}`}
          </span>
        </header>
        <dl class="grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-xs">
          <dt class="text-muted-foreground">Kriptografik bütünlük</dt>
          <dd class:text-destructive={negative(signature.integrity)} data-testid="signature-integrity">
            {integrityLabel(signature)}
          </dd>
          <dt class="text-muted-foreground">Bayt aralığı</dt>
          <dd class:text-destructive={negative(signature.byteRangeStatus)}>{BYTE_RANGE[signature.byteRangeStatus]}</dd>
          <dt class="text-muted-foreground">Sonraki değişiklikler</dt>
          <dd>{MODIFICATION[signature.modification]}</dd>
          <dt class="text-muted-foreground">Algoritma</dt>
          <dd>
            {signature.digestAlgorithm ?? "?"} ({POLICY[signature.digestPolicy] ?? "?"}) ·
            {signature.signatureAlgorithm ?? "?"} ({POLICY[signature.signaturePolicy] ?? "?"})
          </dd>
          <dt class="text-muted-foreground">
            {signature.trustStatus === "trusted" ? "İmzalayan" : "İmzalayan (doğrulanmadı)"}
          </dt>
          <dd class="break-words">{signerText(signature)}</dd>

          <dt class="text-muted-foreground">Güven</dt>
          <dd class="grid gap-0.5" data-testid="signature-trust">
            <span class:text-destructive={negativeTrust(signature.trustStatus)}>
              {TRUST_STATUS[signature.trustStatus] ?? signature.trustStatus}
            </span>
            {#if signature.trustDetail}
              {#each trustSummaryParts(signature.trustDetail) as part, partIdx (partIdx)}
                <span class="break-words text-[11px] text-muted-foreground">{part}</span>
              {/each}
              {#each signature.trustDetail.reasons as reason, reasonIdx (reasonIdx)}
                <span class="break-words text-[11px] text-muted-foreground">• {reason}</span>
              {/each}
            {/if}
          </dd>

          <dt class="text-muted-foreground">İptal durumu</dt>
          <dd class="grid gap-0.5" data-testid="signature-revocation">
            <span class:text-destructive={negativeRevocation(signature.revocationStatus)}>
              {REVOCATION_STATUS[signature.revocationStatus] ?? signature.revocationStatus}
            </span>
            {#if signature.revocationDetail}
              {#each revocationSummaryParts(signature.revocationDetail) as part, partIdx (partIdx)}
                <span class="break-words text-[11px] text-muted-foreground">{part}</span>
              {/each}
            {/if}
          </dd>

          <dt class="text-muted-foreground">PAdES (algılanan)</dt>
          <dd>{PADES_DETECTED[signature.padesDetected]}</dd>
          <dt class="text-muted-foreground">PAdES (doğrulanan)</dt>
          <dd data-testid="signature-pades-validated">{PADES_VALIDATED[signature.padesValidated]}</dd>

          {#if signature.timestamp}
            <dt class="text-muted-foreground">Zaman damgası</dt>
            <dd class="grid gap-0.5" data-testid="signature-timestamp">
              <span class:text-destructive={negativeTimestamp(signature.timestamp.status)}>
                {TIMESTAMP_STATUS[signature.timestamp.status] ?? signature.timestamp.status}
              </span>
              {#if signature.timestamp.genTimeUtc || signature.timestamp.genTimeUnix !== null}
                <span class="text-[11px] text-muted-foreground">
                  Zaman (UTC): {signature.timestamp.genTimeUtc ?? formatUnixTime(signature.timestamp.genTimeUnix)}
                </span>
              {/if}
              {#if signature.timestamp.tsaSubject}
                <span class="break-words text-[11px] text-muted-foreground">
                  TSA: {signature.timestamp.tsaSubject}
                </span>
              {/if}
              {#if signature.timestamp.policyOid}
                <span class="font-mono text-[11px] text-muted-foreground">
                  Politika OID: {signature.timestamp.policyOid}
                </span>
              {/if}
              {#if signature.timestamp.trustStatus}
                <span
                  class="text-[11px]"
                  class:text-destructive={negativeTrust(signature.timestamp.trustStatus)}
                >
                  TSA güveni: {TRUST_STATUS[signature.timestamp.trustStatus] ?? signature.timestamp.trustStatus}
                </span>
              {/if}
            </dd>
          {/if}
          {#if signature.claimedTime.cms || signature.claimedTime.pdf}
            <dt class="text-muted-foreground">Beyan edilen zaman</dt>
            <dd>{signature.claimedTime.cms ?? signature.claimedTime.pdf} (imzalayanın iddiası)</dd>
          {/if}
          {#if signature.docmdp?.permission}
            <dt class="text-muted-foreground">DocMDP</dt>
            <dd>{PERMISSION[signature.docmdp.permission]}</dd>
          {/if}
          {#if signature.reason}
            <dt class="text-muted-foreground">Neden</dt>
            <dd class="break-words">{signature.reason}</dd>
          {/if}
        </dl>
        {#if signature.findings.length > 0}
          <ul class="mt-1 flex flex-col gap-0.5 text-xs text-muted-foreground">
            {#each signature.findings as finding, index (index)}
              <li>• {finding.message}</li>
            {/each}
          </ul>
        {/if}
      </article>
    {/each}

    {#if canRunLtv}
      <section class="grid gap-2 rounded-md border p-2.5 text-xs" aria-label="LTV Yükseltme" data-testid="signature-ltv-section">
        <h3 class="font-medium">Uzun Süreli Doğrulama (LTV)</h3>
        <p class="text-[11px] text-muted-foreground">
          Mevcut imzaları bozmadan yeni bir dosyaya /DSS doğrulama verileri ve isteğe bağlı arşiv zaman damgası eklenir.
        </p>
        <label class="flex items-center gap-2">
          <input
            type="checkbox"
            class="accent-primary"
            bind:checked={addArchiveTimestamp}
            disabled={ltvRunning}
          />
          <span>Arşiv zaman damgası (/DocTimeStamp, B-LTA) ekle</span>
        </label>
        <div class="flex flex-wrap items-center gap-2">
          <Button size="sm" variant="outline" onclick={runEnableLtv} disabled={ltvRunning}>
            {ltvRunning ? "LTV ekleniyor…" : "LTV Ekle (DSS / Arşiv Zaman Damgası)…"}
          </Button>
          {#if ltvRunning}
            <Button size="sm" variant="outline" onclick={() => cancelActiveLtv(false)}>İptal</Button>
          {/if}
        </div>
        {#if ltvError}
          <div class="grid gap-1.5 rounded-md bg-destructive/10 px-2.5 py-2 text-destructive" role="alert">
            <p>{ltvError}</p>
            {#if ltvErrorNeedsSettings && onOpenSignatureSettings}
              <div>
                <Button size="sm" variant="outline" onclick={() => onOpenSignatureSettings()}>
                  İmza Ayarlarını Aç…
                </Button>
              </div>
            {/if}
          </div>
        {/if}
        {#if ltvReport}
          <div class="grid gap-1 rounded-md bg-black/5 px-2.5 py-2 dark:bg-white/10" role="status" data-testid="signature-ltv-report">
            <p class="font-medium">LTV verileri eklendi ve doğrulandı.</p>
            {#each ltvResultDetails(ltvReport) as line, idx (idx)}
              <p class="text-muted-foreground">{line}</p>
            {/each}
            {#if ltvReport.target_path && onOpenFile}
              <div class="pt-1">
                <Button size="sm" variant="outline" onclick={() => onOpenFile(ltvReport.target_path)}>
                  LTV dosyasını aç
                </Button>
              </div>
            {/if}
          </div>
        {/if}
      </section>
    {/if}
  {/if}
</div>
