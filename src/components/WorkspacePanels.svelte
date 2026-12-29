<script>
  import Settings2Icon from "@lucide/svelte/icons/settings-2";
  import Sidebar from "./Sidebar.svelte";
  import Inspector from "./Inspector.svelte";
  import SensitiveDataScanPanel from "./SensitiveDataScanPanel.svelte";
  import DocumentComparePanel from "./DocumentComparePanel.svelte";
  import SecureRedactionPanel from "./SecureRedactionPanel.svelte";
  import A11yPanel from "./A11yPanel.svelte";
  import PrepressPanel from "./PrepressPanel.svelte";
  import SignatureVerificationPanel from "./SignatureVerificationPanel.svelte";
  import AiSidebar from "./AiSidebar.svelte";
  import { getDocumentPermissions } from "../services/documentPermissions.js";

  let {
    isPdf, ui, viewer, documentSession, sensitiveScanState, documentCompareState, secureRedactionState, secureRedaction, featureUi, physicalPageIndex, isLoadedPdfDocument,
    fileName = "", onToast = null, onOpenFile = null,
    onJump, onJumpPhysical, onScanSensitiveData, onSessionSnapshot, onSessionMutation = null, onProcessPreview, onCoveragePreview, onChannels, children,
  } = $props();

  const inspectorPanels = $derived([
    ui.panels.secureRedaction && isPdf && featureUi("redaction").visible
      && { id: "secureRedaction", title: "Güvenli redaksiyon" },
    ui.panels.sensitiveDataScan && isPdf && featureUi("sensitive_data_scan").visible
      && { id: "sensitiveDataScan", title: "Hassas veri tespiti" },
    ui.panels.signatureVerification && isPdf && featureUi("signature_verification").visible
      && { id: "signatureVerification", title: "İmzalar", actions: featureUi("signature_settings").runnable ? signatureActions : undefined },
    ui.panels.documentCompare && isPdf && documentCompareState && featureUi("document_compare").visible
      && { id: "documentCompare", title: "Belge karşılaştırma" },
    ui.panels.a11y && isPdf && featureUi("basic_accessibility_audit").visible
      && { id: "a11y", title: "Basic accessibility audit" },
    ui.panels.prepress && isPdf && (featureUi("print_resource_inspection").visible || featureUi("rgb_derived_print_preview").visible)
      && { id: "prepress", title: "Print Inspection & Approximate Preview" },
    ui.panels.aiAssistant && featureUi("local_ai").visible
      && { id: "aiAssistant", title: "Yapay Zeka (Ollama)", actions: aiActions },
  ].filter(Boolean));

  function closePanel(id) {
    ui.setPanel(id, false);
  }

  const permissions = $derived(getDocumentPermissions(documentSession?.active));
  const canModify = $derived(permissions.modify);

  const toDisplayIndex = (pageIndex) => viewer.pageOrder.indexOf(pageIndex);
</script>

{#snippet aiActions()}
  <button
    type="button"
    class="inline-flex size-7 items-center justify-center rounded-md text-muted-foreground hover:bg-muted hover:text-foreground"
    title="Ayarlar"
    aria-label="Yapay zekâ ayarları"
    onclick={() => ui.openModal("ai_settings")}
  ><Settings2Icon class="size-4" /></button>
{/snippet}

{#snippet signatureActions()}
  <button
    type="button"
    class="inline-flex size-7 items-center justify-center rounded-md text-muted-foreground hover:bg-muted hover:text-foreground"
    title="İmza Ayarları"
    aria-label="İmza ayarları"
    onclick={() => ui.openModal("signature_settings")}
  ><Settings2Icon class="size-4" /></button>
{/snippet}

{#snippet panelContent(id)}
  {#if id === "secureRedaction"}
    <SecureRedactionPanel
      state={secureRedactionState}
      onPlan={secureRedaction.plan}
      onExecute={secureRedaction.execute}
      onCancelPlan={secureRedaction.cancelPlanning}
      onCancelExecution={secureRedaction.cancelExecution}
      onToggleSelection={secureRedaction.setSelectionMode}
      onRemoveRegion={secureRedaction.removeRegion}
      onClearRegions={secureRedaction.clearRegions}
      onPolicyChange={secureRedaction.updatePolicy}
      onAcknowledgementChange={secureRedaction.setAcknowledgement}
      onNewRedaction={secureRedaction.newRedaction}
      onNavigate={(pageIndex) => {
        const displayIndex = toDisplayIndex(pageIndex);
        if (displayIndex >= 0) onJump(displayIndex, true);
      }}
    />
  {:else if id === "sensitiveDataScan"}
    <SensitiveDataScanPanel
      scanState={sensitiveScanState}
      onScan={onScanSensitiveData}
      canPromote={featureUi("redaction").runnable}
      onPromote={secureRedaction?.promoteSensitiveScanItem}
      onNavigate={(physicalPageIndex) => {
        const displayIndex = toDisplayIndex(physicalPageIndex);
        if (displayIndex >= 0) {
          onJump(displayIndex, true);
        }
      }}
    />
  {:else if id === "documentCompare"}
    <DocumentComparePanel
      compareState={documentCompareState}
      sessionId={documentSession.activeSessionId ?? ""}
      contentGeneration={documentSession.contentGeneration}
      onNavigate={(physicalPageIndex) => {
        const displayIndex = toDisplayIndex(physicalPageIndex);
        if (displayIndex >= 0) onJump(displayIndex, true);
      }}
    />
  {:else if id === "signatureVerification"}
    <SignatureVerificationPanel
      {isPdf}
      {fileName}
      sessionId={documentSession.activeSessionId ?? ""}
      contentGeneration={documentSession.contentGeneration}
      ltvAvailable={featureUi("ltv").runnable}
      onOpenSignatureSettings={featureUi("signature_settings").runnable ? () => ui.openModal("signature_settings") : null}
      onLtvAdded={(message) => onToast?.(message)}
      onOpenFile={onOpenFile}
    />
  {:else if id === "a11y"}
    <A11yPanel sessionId={documentSession.activeSessionId ?? ""} contentGeneration={documentSession.contentGeneration} onrequestautotag={featureUi("pdf_auto_tag").visible && canModify ? () => ui.openModal("auto_tag") : null} readingOrderEnabled={featureUi("reading_order_editing").visible} editable={canModify} currentPageIndex={physicalPageIndex} onsessionmutation={onSessionMutation} />
  {:else if id === "prepress"}
    <PrepressPanel scale={viewer.scale} sessionId={documentSession.activeSessionId ?? ""} pageIndex={physicalPageIndex} contentGeneration={documentSession.contentGeneration} isDocumentReady={isLoadedPdfDocument} onprocessPreviewReady={(detail) => onProcessPreview({ detail })} oncoveragePreviewReady={(detail) => onCoveragePreview({ detail })} onchannelsChanged={(detail) => onChannels({ detail })} />
  {:else if id === "aiAssistant"}
    {#key documentSession.activeSessionId ?? ""}
      <AiSidebar sessionId={documentSession.activeSessionId ?? ""} contentGeneration={documentSession.contentGeneration} />
    {/key}
  {/if}
{/snippet}

{#if isPdf && ui.panels.sidebar}
  <Sidebar sessionId={documentSession.activeSessionId ?? ""} contentGeneration={documentSession.contentGeneration} pageOrder={viewer.pageOrder} pageLabels={viewer.pageLabels} currentPageIndex={viewer.currentPageIndex} onJump={onJump} onJumpPhysical={onJumpPhysical} onEditOutline={featureUi("page_manipulation").visible ? () => ui.openModal("outline_editor") : null} />
{/if}

{@render children?.()}

{#if inspectorPanels.length > 0}
  <Inspector panels={inspectorPanels} onclose={closePanel} content={panelContent} />
{/if}
