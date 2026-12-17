<script>
  import { onDestroy, untrack } from "svelte";
  import { runSessionPdfXReadinessCheck } from "../services/backend/prepress.js";
  import { getFeaturePresentation, getRuntimeFeatureContext } from "../featureRegistry.js";
  import FeatureNotice from "./FeatureNotice.svelte";

  // Read-only PDF/X-4 readiness checklist (Prompt 14B). Results are bound to the session,
  // content generation and request; nothing here is a conformance result.
  let { sessionId = "", contentGeneration = 0, isDocumentReady = false } = $props();

  const STATUS_LABELS = Object.freeze({
    passed_machine_check: "Makine kontrolü geçti",
    failed: "Başarısız",
    not_checked: "Denetlenmedi",
  });

  const presentation = getFeaturePresentation("pdf_x_readiness_check", getRuntimeFeatureContext());
  let report = $state(null);
  let error = $state("");
  let handle = $state(null);
  let requestId = $state("");
  let observedContext = "";
  let destroyed = false;
  let sequence = 0;

  const canRun = $derived(
    presentation.runnable && isDocumentReady && typeof sessionId === "string" && sessionId.length > 0
      && Number.isSafeInteger(contentGeneration) && contentGeneration >= 0,
  );

  $effect(() => {
    const context = canRun ? `${sessionId}\u0000${contentGeneration}` : "";
    if (context !== observedContext) {
      observedContext = context;
      untrack(() => reset());
    }
  });

  function cancel() {
    if (handle?.cancel) void handle.cancel().catch(() => {});
  }

  function reset() {
    cancel();
    handle = null;
    requestId = "";
    report = null;
    error = "";
  }

  function nextRequestId() {
    sequence += 1;
    return globalThis.crypto?.randomUUID?.() ?? `readiness-${Date.now()}-${sequence}`;
  }

  async function run() {
    if (!canRun) return;
    cancel();
    const expected = { sessionId, contentGeneration, requestId: nextRequestId() };
    const isCurrent = () => !destroyed && requestId === expected.requestId
      && sessionId === expected.sessionId && contentGeneration === expected.contentGeneration;
    requestId = expected.requestId;
    error = "";
    report = null;
    handle = runSessionPdfXReadinessCheck(expected.sessionId, expected.contentGeneration, expected.requestId);
    const current = handle;
    try {
      const value = await current.promise;
      if (isCurrent()) report = value;
    } catch (cause) {
      if (isCurrent()) error = cause instanceof Error ? cause.message : String(cause);
    } finally {
      if (isCurrent()) handle = null;
    }
  }

  onDestroy(() => {
    destroyed = true;
    reset();
  });
</script>

<section class="readiness" data-testid="pdf-x-readiness">
  <h4>PDF/X-4 hazırlık denetimi</h4>
  <FeatureNotice featureId="pdf_x_readiness_check" />
  <p class="permanent-warning">
    Bu bir uygunluk sonucu değildir. Kurallar lisanslı ISO 15930-7 metninden değil, herkese açık ikincil kaynaklardan
    alınmıştır; kaynağı olmayan kurallar sonuç üretmez. Bağımsız bir PDF/X doğrulayıcısı çalıştırılmaz.
  </p>
  <button type="button" onclick={run} disabled={!canRun || Boolean(handle)}>{handle ? "Denetleniyor..." : "PDF/X-4 hazırlık denetimini çalıştır"}</button>
  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if report}
    <div class="summary" data-testid="readiness-summary">
      <span class="badge passed">{report.summary.passedMachineCheck} makine kontrolü geçti</span>
      <span class="badge failed">{report.summary.failed} başarısız</span>
      <span class="badge unchecked">{report.summary.notChecked} denetlenmedi</span>
      <span class="badge required">{report.summary.sourceRequired} kaynak gerekli</span>
    </div>
    <p class="meta">Hedef: {report.target} · politika {report.policyId} {report.policyVersion} · conformanceClaim: false</p>
    <p class="meta digest">Belge: {report.documentSha256}</p>
    <ul class="checks">
      {#each report.checks as item (item.ruleId)}
        <li data-rule={item.ruleId} data-status={item.status}>
          <div class="row">
            <span class="status {item.status}">{STATUS_LABELS[item.status] ?? item.status}</span>
            {#if item.sourceStatus === "SOURCE_REQUIRED"}<span class="status required">Kaynak gerekli</span>{/if}
            <strong>{item.title}</strong>
          </div>
          <p>{item.reason}</p>
          {#if item.source}
            <p class="source">Kaynak: {item.source.publisher} — {item.source.section}: “{item.source.quote}”</p>
          {/if}
          {#if item.evidence.length}
            <ul class="evidence">{#each item.evidence as line, index (index)}<li>{line}</li>{/each}</ul>
          {:else if item.sourceStatus === "SOURCE_REQUIRED"}
            <p class="evidence-empty">Gözlem kaydı yok.</p>
          {/if}
        </li>
      {/each}
    </ul>
    <h5>Sınırlar</h5>
    <ul>{#each report.limitations as limitation, index (index)}<li>{limitation}</li>{/each}</ul>
  {/if}
</section>

<style>
  .readiness { margin-bottom: 12px; padding: 12px; border: 1px solid var(--border); border-radius: var(--radius); background: var(--card); overflow-wrap: anywhere; }
  h4, h5 { margin: 0 0 8px; font-weight: 600; }
  h4 { font-size: 13px; }
  h5 { margin-top: 12px; font-size: 11px; color: var(--muted-foreground); }
  p { margin: 4px 0; }
  button { width: 100%; margin-top: 8px; padding: 6px 10px; border: 1px solid transparent; border-radius: calc(var(--radius) * 0.8); background: var(--primary); color: var(--primary-foreground); font-weight: 500; cursor: pointer; }
  button:disabled { opacity: .5; cursor: not-allowed; }
  .permanent-warning { padding: 8px 10px; border-radius: calc(var(--radius) * 0.8); background: var(--warning); color: var(--warning-foreground); }
  .error { color: var(--destructive); }
  .summary { display: flex; flex-wrap: wrap; gap: 4px; margin-top: 8px; }
  .badge, .status { padding: 1px 6px; border-radius: 999px; font-size: 10px; font-weight: 600; border: 1px solid var(--border); }
  .passed, .status.passed_machine_check { color: #166534; border-color: #16653455; }
  .failed, .status.failed { color: var(--destructive); border-color: color-mix(in srgb, var(--destructive) 40%, transparent); }
  .unchecked, .status.not_checked { color: var(--muted-foreground); }
  .required, .status.required { color: #92400e; border-color: #92400e55; }
  .meta { color: var(--muted-foreground); font-size: 11px; }
  .digest { font-family: var(--font-code); font-size: 10px; }
  .checks { list-style: none; padding: 0; }
  .checks > li { padding: 6px 0; border-top: 1px solid var(--border); }
  .row { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; }
  .source { color: var(--muted-foreground); font-size: 11px; }
  ul { padding-left: 18px; list-style: disc; }
  .evidence { font-size: 11px; }
  .evidence-empty { color: var(--muted-foreground); font-size: 11px; }
</style>
