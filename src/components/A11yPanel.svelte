<script>
  import { auditSessionAccessibility, getSessionStructureTree } from "../services/backend/session.js";
  import FeatureNotice from "./FeatureNotice.svelte";
  import TagTreeExplorer from "./TagTreeExplorer.svelte";
  import VerapdfCheckSection from "./VerapdfCheckSection.svelte";
  import ReadingOrderEditor from "./ReadingOrderEditor.svelte";

  let { sessionId = "", contentGeneration = 0, onrequestautotag = null, readingOrderEnabled = false, editable = true, currentPageIndex = 0, onsessionmutation = null } = $props();
  let activeTab = $state("summary");
  let isLoading = $state(false);
  let errorMsg = $state("");
  let report = $state(null);
  let inspection = $state(null);
  let selectedNode = $state(null);
  let checkStatusFilter = $state("all");
  let checkCategoryFilter = $state("all");
  let requestSequence = 0;
  let mounted = true;

  const resultLabels = {
    pass: "No finding",
    fail: "Finding",
    warning: "Warning",
    not_applicable: "Not applicable",
    not_checked: "Not checked",
    indeterminate: "Indeterminate",
    human_review_required: "Human review",
  };
  const summaryLabels = {
    findings_detected: "Findings detected",
    no_findings_in_implemented_checks: "No findings in implemented checks",
    audit_incomplete: "Audit incomplete",
    audit_failed: "Audit failed",
  };
  const categoryLabels = {
    document: "Document",
    metadata: "Metadata",
    language: "Language",
    structure: "Structure & MCID",
    annotations: "Annotations",
    forms: "Forms",
    text: "Text & Unicode",
    encryption: "Security",
  };
  const coverageStatusLabels = {
    implemented: "Implemented",
    partial: "Partial",
    incomplete: "Incomplete",
    not_checked: "Not checked",
  };
  const statusFilters = [
    ["all", "All"],
    ["issues", "Findings & warnings"],
    ["indeterminate", "Indeterminate"],
    ["not_checked", "Not checked"],
  ];

  $effect(() => {
    mounted = true;
    const requestedSession = sessionId;
    const requestedGeneration = contentGeneration;
    const sequence = ++requestSequence;
    report = null;
    inspection = null;
    selectedNode = null;
    checkStatusFilter = "all";
    checkCategoryFilter = "all";
    errorMsg = "";
    if (!requestedSession) {
      isLoading = false;
      return () => { mounted = false; requestSequence += 1; };
    }
    void refresh(requestedSession, requestedGeneration, sequence);
    return () => { mounted = false; requestSequence += 1; };
  });

  async function refresh(requestedSession, requestedGeneration, sequence) {
    isLoading = true;
    const [auditResult, structureResult] = await Promise.allSettled([
      auditSessionAccessibility(requestedSession, requestedGeneration),
      getSessionStructureTree(requestedSession, requestedGeneration),
    ]);
    if (!mounted || sequence !== requestSequence || requestedSession !== sessionId || requestedGeneration !== contentGeneration) return;
    if (auditResult.status === "fulfilled") report = auditResult.value;
    else errorMsg = auditResult.reason?.toString?.() ?? String(auditResult.reason);
    if (structureResult.status === "fulfilled") inspection = structureResult.value;
    else if (!errorMsg) errorMsg = structureResult.reason?.toString?.() ?? String(structureResult.reason);
    isLoading = false;
  }

  const tabs = $derived([
    ["summary", "Summary"],
    ["checks", "Checks"],
    ["structure", "Structure"],
    ...(readingOrderEnabled ? [["readingOrder", "Reading order"]] : []),
    ["review", "Review"],
    ["external", "veraPDF"],
    ["coverage", "Coverage"],
  ]);
  const checkCategories = $derived.by(() => {
    const seen = [];
    for (const item of report?.checks ?? []) {
      if (item.category && !seen.includes(item.category)) seen.push(item.category);
    }
    return seen;
  });
  const filteredChecks = $derived.by(() => {
    const list = report?.checks ?? [];
    return list.filter((item) => {
      if (checkCategoryFilter !== "all" && item.category !== checkCategoryFilter) return false;
      if (checkStatusFilter === "issues") return item.result === "fail" || item.result === "warning";
      if (checkStatusFilter === "indeterminate") return item.result === "indeterminate";
      if (checkStatusFilter === "not_checked") return item.result === "not_checked";
      return true;
    });
  });
  const indeterminateCount = $derived(
    (report?.checks ?? []).filter((item) => item.result === "indeterminate").length,
  );
  let tabListRef = $state(null);

  function handleTabKeydown(event, index) {
    let nextIndex = null;
    if (event.key === "ArrowRight") nextIndex = (index + 1) % tabs.length;
    else if (event.key === "ArrowLeft") nextIndex = (index - 1 + tabs.length) % tabs.length;
    else if (event.key === "Home") nextIndex = 0;
    else if (event.key === "End") nextIndex = tabs.length - 1;
    if (nextIndex === null) return;
    event.preventDefault();
    activeTab = tabs[nextIndex][0];
    const buttons = tabListRef?.querySelectorAll?.('[role="tab"]');
    buttons?.[nextIndex]?.focus?.();
  }

  function statusClass(status) {
    if (status === "findings_detected" || status === "audit_failed") return "text-red-700 dark:text-red-300 border-red-500/30 bg-red-500/10";
    if (status === "audit_incomplete") return "text-warning-foreground border-yellow-500/30 bg-yellow-500/10";
    return "text-blue-700 dark:text-blue-300 border-blue-500/30 bg-blue-500/10";
  }

  function resultBadgeClass(result) {
    if (result === "fail") return "text-red-700 dark:text-red-300 border-red-500/30 bg-red-500/10";
    if (result === "warning" || result === "indeterminate") return "text-warning-foreground border-yellow-500/30 bg-yellow-500/10";
    if (result === "not_checked") return "text-muted-foreground border-dashed border-border bg-background";
    if (result === "human_review_required") return "text-amber-700 dark:text-amber-300 border-amber-500/30 bg-amber-500/10";
    if (result === "pass") return "text-blue-700 dark:text-blue-300 border-blue-500/30 bg-blue-500/10";
    return "text-muted-foreground border-border bg-background";
  }

  function evidenceMetaParts(item) {
    const parts = [];
    if (Number.isSafeInteger(item.pageIndex)) parts.push(`Page ${item.pageIndex + 1}`);
    if (item.field) parts.push(`Field ${item.field}`);
    if (item.objectId) parts.push(`Object ${item.objectId}`);
    if (item.structurePath) parts.push(item.structurePath);
    return parts;
  }
</script>

<div class="flex h-full flex-col text-[13px]">
  <div
    bind:this={tabListRef}
    class="flex shrink-0 gap-0.5 overflow-x-auto border-b px-2 py-1.5 text-xs"
    role="tablist"
    aria-label="Accessibility audit sections"
  >
    {#each tabs as tab, index (tab[0])}
      <button
        type="button"
        role="tab"
        id="a11y-tab-{tab[0]}"
        aria-controls="a11y-tabpanel-{tab[0]}"
        aria-selected={activeTab === tab[0]}
        tabindex={activeTab === tab[0] ? 0 : -1}
        class="rounded-md px-2 py-1 font-medium whitespace-nowrap {activeTab === tab[0] ? 'bg-accent text-foreground' : 'text-muted-foreground hover:bg-muted hover:text-foreground'}"
        onclick={() => (activeTab = tab[0])}
        onkeydown={(event) => handleTabKeydown(event, index)}
      >{tab[1]}</button>
    {/each}
  </div>

  <div
    class="min-h-0 flex-1 overflow-y-auto p-4"
    role="tabpanel"
    id="a11y-tabpanel-{activeTab}"
    aria-labelledby="a11y-tab-{activeTab}"
  >
    {#if activeTab === "readingOrder" && readingOrderEnabled}
      <!-- Separate component: the read-only TagTreeExplorer never edits. -->
      <ReadingOrderEditor {sessionId} {contentGeneration} {currentPageIndex} {editable} {onsessionmutation} />
    {:else if activeTab === "external"}
      <!-- Separate model and section: the external check never feeds the basic audit. -->
      <VerapdfCheckSection {sessionId} {contentGeneration} referenceProfile={report?.referenceProfile ?? null} />
    {:else}
    <FeatureNotice featureId="basic_accessibility_audit" />
    {#if isLoading}<div class="text-center text-muted-foreground py-4">Running bounded audit…</div>{/if}
    {#if errorMsg}<div class="bg-red-500/20 text-red-700 dark:text-red-300 p-3 rounded-md mb-4 text-sm border border-red-500/30">Audit could not be completed: {errorMsg}</div>{/if}

    {#if report}
      {#if activeTab === "summary"}
        <div class="p-3 rounded-md border mb-4 {statusClass(report.summaryStatus)}">
          <div class="font-semibold">{summaryLabels[report.summaryStatus]}</div>
          <div class="text-xs mt-1">Reference: {report.referenceProfile}</div>
        </div>
        <p class="text-xs text-muted-foreground mb-4">This basic audit covers only implemented machine checks. It does not establish PDF/UA conformance or document accessibility.</p>
        {#if report.summaryStatus === "no_findings_in_implemented_checks"}
          <p class="text-xs text-blue-700 dark:text-blue-300 mb-4">No issues were found in the implemented checks. Unchecked areas and items requiring human review remain.</p>
        {/if}
        {#if report.truncated}
          <div class="p-2 mb-4 text-xs border border-yellow-500/30 bg-yellow-500/10 text-warning-foreground rounded-md" data-testid="a11y-truncated-notice">
            Audit output was truncated by a safety limit; results are incomplete.
          </div>
        {/if}
        {#if !report.documentFacts.hasStructureTree && !report.documentFacts.marked && onrequestautotag}
          <!-- Only for untagged documents; the generated tree is heuristic and needs human review. -->
          <div class="p-3 rounded-md border border-border bg-muted/60 mb-4 text-xs" data-testid="a11y-untagged-action">
            <div class="mb-2">This document has no structure tree. A heuristic tree can be added without changing how the pages look; the result needs human review and is not a conformance claim.</div>
            <button type="button" class="rounded-md border border-border bg-background px-2 py-1 font-medium hover:bg-muted" onclick={() => onrequestautotag()}>Add structure tags…</button>
          </div>
        {/if}
        <div class="grid grid-cols-2 gap-2 text-xs mb-4">
          <div class="p-2 bg-muted/60 rounded-md">Findings: {report.checks.filter((item) => item.result === "fail").length}</div>
          <div class="p-2 bg-muted/60 rounded-md">Warnings: {report.checks.filter((item) => item.result === "warning").length}</div>
          <div class="p-2 bg-muted/60 rounded-md">Indeterminate: {indeterminateCount}</div>
          <div class="p-2 bg-muted/60 rounded-md">Not checked: {report.coverage.notImplementedCheckIds.length}</div>
          <div class="p-2 bg-muted/60 rounded-md col-span-2">Human review: {report.humanReview.length}</div>
        </div>
        <dl class="grid grid-cols-2 gap-2 text-xs">
          <dt class="text-muted-foreground">PDF version</dt><dd>{report.documentFacts.effectiveVersion ?? "unknown"}</dd>
          <dt class="text-muted-foreground">Pages</dt><dd>{report.documentFacts.pageCount}</dd>
          <dt class="text-muted-foreground">Structure tree</dt><dd>{report.documentFacts.hasStructureTree ? "present" : "missing"}</dd>
          <dt class="text-muted-foreground">MarkInfo dictionary</dt><dd>{report.documentFacts.hasMarkInfo ? "present" : "missing"}</dd>
          <dt class="text-muted-foreground">Marked entry</dt><dd>{report.documentFacts.hasMarkedEntry ? "present" : "missing"}</dd>
          <dt class="text-muted-foreground">Marked value</dt><dd>{report.documentFacts.marked ? "true" : "not true"}</dd>
          <dt class="text-muted-foreground">XMP title</dt><dd>{report.documentFacts.xmpTitle}</dd>
        </dl>
        {#each report.warnings as warning}<div class="mt-2 p-2 text-xs border border-yellow-500/20 bg-yellow-500/5 text-warning-foreground rounded-md">{warning}</div>{/each}
      {:else if activeTab === "checks"}
        {#if report.checks.length > 0}
          <div class="flex flex-wrap gap-1 mb-2 text-xs" role="group" aria-label="Filter checks by result">
            {#each statusFilters as [filterId, label] (filterId)}
              <button
                type="button"
                aria-pressed={checkStatusFilter === filterId}
                class="rounded-md border px-2 py-0.5 {checkStatusFilter === filterId ? 'bg-accent text-foreground border-border font-medium' : 'border-transparent bg-muted/60 text-muted-foreground hover:text-foreground'}"
                onclick={() => { checkStatusFilter = filterId; }}
              >{label}</button>
            {/each}
          </div>
          {#if checkCategories.length > 1}
            <div class="flex flex-wrap gap-1 mb-3 text-xs" role="group" aria-label="Filter checks by category">
              <button
                type="button"
                aria-pressed={checkCategoryFilter === "all"}
                class="rounded-md border px-2 py-0.5 {checkCategoryFilter === 'all' ? 'bg-accent text-foreground border-border font-medium' : 'border-transparent bg-muted/60 text-muted-foreground hover:text-foreground'}"
                onclick={() => { checkCategoryFilter = "all"; }}
              >All categories</button>
              {#each checkCategories as category (category)}
                <button
                  type="button"
                  aria-pressed={checkCategoryFilter === category}
                  class="rounded-md border px-2 py-0.5 {checkCategoryFilter === category ? 'bg-accent text-foreground border-border font-medium' : 'border-transparent bg-muted/60 text-muted-foreground hover:text-foreground'}"
                  onclick={() => { checkCategoryFilter = category; }}
                >{categoryLabels[category] ?? category}</button>
              {/each}
            </div>
          {/if}
        {/if}
        <div class="space-y-2">
          {#each filteredChecks as check (check.id)}
            <details class="p-3 bg-muted/60 rounded-md border border-border text-sm">
              <summary class="cursor-pointer flex items-center justify-between gap-2">
                <span class="font-medium">{check.title}</span>
                <span class="shrink-0 rounded border px-1.5 py-0.5 text-[11px] {resultBadgeClass(check.result)}">{resultLabels[check.result] ?? check.result}</span>
              </summary>
              <div class="text-xs text-muted-foreground mt-2">
                {check.id} · {categoryLabels[check.category] ?? check.category} · {check.automation} · {check.severity}
              </div>
              <div class="text-xs text-muted-foreground mt-1">Evidence: {check.evidence?.length ?? 0}</div>
              {#each check.evidence ?? [] as item}
                {@const meta = evidenceMetaParts(item)}
                <div class="mt-2 text-xs border-l border-border pl-2 break-words">
                  {#if meta.length > 0}
                    <div class="text-[11px] text-muted-foreground font-mono mb-0.5">{meta.join(" · ")}</div>
                  {/if}
                  <div>{item.message}{#if item.valuePreview}: <span class="font-mono">{item.valuePreview}</span>{/if}</div>
                </div>
              {/each}
              {#each check.notes ?? [] as note}<div class="mt-2 text-xs text-warning-foreground">{note}</div>{/each}
              {#each check.standardReferences ?? [] as reference}<div class="mt-1 text-xs text-muted-foreground">{reference.standard} · {reference.clause}</div>{/each}
            </details>
          {:else}
            <div class="text-center text-xs text-muted-foreground py-6">No checks match the selected filter.</div>
          {/each}
        </div>
      {:else if activeTab === "structure"}
        {#if inspection?.root}
          <div class="text-xs text-warning-foreground mb-3">Read-only structural inspection; this is not a screen-reader preview or reading-order verification.</div>
          <div class="bg-muted/60 rounded-md border border-border p-2 overflow-x-auto">
            <TagTreeExplorer node={inspection.root} isRoot onnodeSelected={(node) => selectedNode = node} />
          </div>
          {#if selectedNode}
            <div class="mt-3 bg-muted/60 p-3 rounded-md border border-border text-xs space-y-1">
              <div class="font-semibold">{selectedNode.rawType ?? selectedNode.kind}</div>
              <div class="text-muted-foreground break-all">{selectedNode.id}</div>
              {#if selectedNode.mappedType && selectedNode.mappedType !== selectedNode.rawType}
                <div>Mapped role: {selectedNode.mappedType}</div>
              {/if}
              {#if selectedNode.objectId}
                <div>Object: {selectedNode.objectId}</div>
              {/if}
              {#if Number.isSafeInteger(selectedNode.pageIndex)}
                <div>Page: {selectedNode.pageIndex + 1}</div>
              {/if}
              {#if Number.isSafeInteger(selectedNode.mcid)}
                <div>MCID: {selectedNode.mcid}</div>
              {/if}
              <div class="pt-1">Alt: {selectedNode.altTextState}{#if selectedNode.altTextPreview} — {selectedNode.altTextPreview}{/if}</div>
              {#if selectedNode.actualTextState && selectedNode.actualTextState !== "missing"}
                <div>ActualText: {selectedNode.actualTextState}{#if selectedNode.actualTextPreview} — {selectedNode.actualTextPreview}{/if}</div>
              {/if}
              <div>Language: {selectedNode.languageState}{#if selectedNode.languagePreview} — {selectedNode.languagePreview}{/if}</div>
              <div>Association: {selectedNode.associationStatus}</div>
              {#if selectedNode.findings?.length > 0}
                <div class="pt-1 text-warning-foreground">
                  {#each selectedNode.findings as finding}<div>• {finding}</div>{/each}
                </div>
              {/if}
            </div>
          {/if}
        {:else}<div class="text-center text-muted-foreground mt-10">No structure tree is available.</div>{/if}
      {:else if activeTab === "review"}
        <p class="text-xs text-muted-foreground mb-3">These items require a qualified human review.</p>
        {#each report.humanReview as item (item.id)}
          <div class="p-3 mb-2 bg-muted/60 rounded-md border border-border text-sm">
            <div class="flex items-center justify-between gap-2">
              <span>{item.title}</span>
              <span class="shrink-0 rounded border px-1.5 py-0.5 text-[11px] text-amber-700 dark:text-amber-300 border-amber-500/30 bg-amber-500/10">Human review</span>
            </div>
            <div class="text-xs text-muted-foreground">{item.category}</div>
            {#each item.notes ?? [] as note}
              <div class="mt-1 text-xs text-muted-foreground">{note}</div>
            {/each}
          </div>
        {/each}
      {:else if activeTab === "coverage"}
        <div class="text-sm mb-2">Implemented checks: {report.coverage.implementedCheckIds.length}</div>
        <div class="text-sm mb-2">Not implemented: {report.coverage.notImplementedCheckIds.length}</div>
        <div class="text-sm mb-4">Incomplete: {report.coverage.incompleteCheckIds.length}</div>
        <div class="text-xs text-muted-foreground mb-4">Audit version: {report.auditVersion}</div>
        {#if report.coverage.incompleteCheckIds.length > 0}
          <div class="p-2 mb-3 text-xs border border-yellow-500/30 bg-yellow-500/10 text-warning-foreground rounded-md">
            <div class="font-medium mb-1">Incomplete checks</div>
            <div class="font-mono break-all">{report.coverage.incompleteCheckIds.join(", ")}</div>
          </div>
        {/if}
        {#each report.coverage.categories ?? [] as category (category.category)}
          <div class="p-2 mb-2 text-xs bg-muted/60 border border-border rounded-md">
            <div class="flex items-center justify-between gap-2">
              <span><span class="font-medium">{category.category}</span> · {category.status}</span>
              <span class="text-[11px] text-muted-foreground">{coverageStatusLabels[category.status] ?? category.status}</span>
            </div>
            {#if category.limitations?.length > 0}
              <ul class="mt-1 list-disc pl-4 text-muted-foreground space-y-0.5">
                {#each category.limitations as item}<li>{item}</li>{/each}
              </ul>
            {/if}
          </div>
        {/each}
        {#each report.coverage.limitations ?? [] as limitation}<div class="p-2 mb-2 text-xs bg-muted/60 border border-border rounded-md">{limitation}</div>{/each}
        {#if report.truncated}<div class="p-2 mb-2 text-xs bg-yellow-500/10 border border-yellow-500/30 text-warning-foreground rounded-md">Audit output was truncated by a safety budget.</div>{/if}
        {#if inspection?.truncated}<div class="p-2 text-xs bg-yellow-500/10 border border-yellow-500/30 text-warning-foreground rounded-md">Structure output was truncated by a safety budget.</div>{/if}
      {/if}
    {:else if !isLoading && !errorMsg}
      <div class="text-center text-muted-foreground mt-10">Open a PDF to run the basic audit.</div>
    {/if}
    {/if}
  </div>
</div>
