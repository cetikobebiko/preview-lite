<script>
  import { onMount, setContext, tick, untrack } from "svelte";
  import AppModalHost from "./components/AppModalHost.svelte";
  import AppOverlayHost from "./components/AppOverlayHost.svelte";
  import AppPresentationHost from "./components/AppPresentationHost.svelte";
  import AppToolbar from "./components/AppToolbar.svelte";
  import FormStatusBanner from "./components/FormStatusBanner.svelte";
  import MarkupToolbar from "./components/MarkupToolbar.svelte";
  import SearchHost from "./components/SearchHost.svelte";
  import ViewerShell from "./components/ViewerShell.svelte";
  import WorkspacePanels from "./components/WorkspacePanels.svelte";
  import {
    ASYNC_PROMPT_CONTEXT,
    createAsyncPromptCoordinator,
  } from "./services/asyncPrompt.svelte.js";
  import { createApplicationRuntime } from "./services/app/applicationRuntime.js";
  import { aiController } from "./services/app/aiController.js";
  import { createDocumentRuntime } from "./services/app/documentRuntime.js";
  import { createDocumentScopedStateReconciler } from "./services/app/documentScopedState.js";
  import { createFeatureRuntime } from "./services/app/featureRuntime.js";
  import { createPresentationController } from "./services/app/presentationController.js";
  import { createViewerRuntime } from "./services/app/viewerRuntime.js";
  import {
    createRenderSession,
    RENDER_SESSION_CONTEXT,
  } from "./services/renderSession.js";
  import { createAnnotationState } from "./stores/annotationState.svelte.js";
  import { createFormDraftState, FORM_DRAFTS_CONTEXT } from "./stores/formDraftState.svelte.js";
  import { formCommitControllerFor } from "./stores/formCommitController.svelte.js";
  import { createFormDesignState, FORM_DESIGN_CONTEXT } from "./stores/formDesignState.svelte.js";
  import { createDocumentSessionStore, DOCUMENT_SESSION_CONTEXT } from "./stores/documentSession.svelte.js";
  import { createPrepressState } from "./stores/prepressState.svelte.js";
  import { createSearchState } from "./stores/searchState.svelte.js";
  import { createSensitiveDataScanState } from "./stores/sensitiveDataScanState.svelte.js";
  import { createDocumentCompareState } from "./stores/documentCompareState.svelte.js";
  import { createSecureRedactionState } from "./stores/secureRedactionState.svelte.js";
  import { createSanitizationState } from "./stores/sanitizationState.svelte.js";
  import { createRecentFilesState } from "./stores/recentFilesState.svelte.js";
  import { createUiState } from "./stores/uiState.svelte.js";
  import { createViewerState } from "./stores/viewerState.svelte.js";

  const renderSession = createRenderSession();
  setContext(RENDER_SESSION_CONTEXT, renderSession);
  const documentSession = createDocumentSessionStore();
  setContext(DOCUMENT_SESSION_CONTEXT, documentSession);
  const asyncPrompt = createAsyncPromptCoordinator();
  setContext(ASYNC_PROMPT_CONTEXT, asyncPrompt);
  const formDrafts = createFormDraftState();
  setContext(FORM_DRAFTS_CONTEXT, formDrafts);
  const formCommits = formCommitControllerFor(formDrafts);
  const formDesign = createFormDesignState();
  setContext(FORM_DESIGN_CONTEXT, formDesign);

  const ui = createUiState();
  const viewer = createViewerState();
  const annotation = createAnnotationState();
  const searchState = createSearchState();
  const sensitiveScanState = createSensitiveDataScanState();
  const documentCompareState = createDocumentCompareState();
  const secureRedactionState = createSecureRedactionState();
  const sanitizationState = createSanitizationState();
  const recentFilesState = createRecentFilesState();
  const prepress = createPrepressState();
  const presentation = createPresentationController({ ui });

  let canvasRefLeft = $state();
  let viewerAreaRef = $state();
  let isComponentMounted = false;
  const callbacks = {
    isMounted: () => isComponentMounted,
    saveSettings: () => {},
    savePosition: () => {},
    invalidateSearch: () => {},
  };

  const viewerRuntime = createViewerRuntime({
    viewer, annotation, documentSession, renderSession, asyncPrompt, tick,
    getIsMounted: callbacks.isMounted,
    getViewerArea: () => viewerAreaRef,
    getCanvas: () => canvasRefLeft,
    callbacks,
    onToast: presentation.showToast,
    onError: presentation.setError,
  });
  const documentScopedState = createDocumentScopedStateReconciler({
    viewer, annotation, aiController, formDrafts, formCommits, formDesign, documentCompareState,
    closeDocumentModals: () => { ui.closeModal("bionic"); ui.setPanel("pageOcr", false); },
  });
  const documentRuntime = createDocumentRuntime({
    documentSession, renderSession, viewer, annotation, ui, recentFilesState, tick,
    viewerController: viewerRuntime.controller,
    getCanvas: () => canvasRefLeft,
    getIsMounted: callbacks.isMounted,
    invalidateSearch: (options) => callbacks.invalidateSearch(options),
    onToast: presentation.showToast,
    onError: presentation.setError,
    passwordPresentation: {
      show: presentation.showPasswordAttempt,
      error: presentation.showPasswordError,
      dismiss: presentation.dismissPasswordAttempt,
    },
    applyPageScopedMutation: documentScopedState.applyPageMutation,
    scrollToPhysicalPage: viewerRuntime.navigation.scrollToPhysicalPage,
  });
  callbacks.savePosition = documentRuntime.savePosition;
  const featureRuntime = createFeatureRuntime({
    viewer, annotation, documentSession, formDrafts, formCommits, searchState, sensitiveScanState, secureRedactionState, sanitizationState, ui, asyncPrompt, tick,
    viewerRuntime, documentRuntime, callbacks,
    onToast: presentation.showToast,
    onError: presentation.setError,
  });
  callbacks.invalidateSearch = featureRuntime.invalidateSearch;
  const applicationRuntime = createApplicationRuntime({
    viewer, ui, documentSession, recentFilesState, asyncPrompt,
    presentationController: presentation,
    documentRuntime, viewerRuntime, featureRuntime, callbacks,
    getViewerArea: () => viewerAreaRef,
    setMounted: (value) => { isComponentMounted = value; },
  });

  const colorPalette = ["#ff3b30", "#ffcc00", "#30d158", "#0071e3", "#ffffff", "#000000"];
  // Basılı formdaki boşluklara alan ekler: bütün sayfalar, tek geri alınabilir adım.
  async function detectFormFields() {
    const sessionId = documentSession.activeSessionId;
    if (!sessionId) return;
    const snapshot = await formDesign.detect({
      sessionId,
      contentGeneration: documentSession.contentGeneration,
      onsessionSnapshot: (next) => void documentRuntime.applyMutationSnapshot(next),
    });
    if (snapshot) presentation.showToast("Form alanları algılandı ve eklendi");
    else if (formDesign.error) presentation.showToast(formDesign.error);
  }
  const getPrepressContext = () => ({
    isLoadedPdfDocument: documentRuntime.isLoadedPdfDocument,
    sessionId: documentSession.activeSessionId,
    contentGeneration: documentSession.contentGeneration,
    physicalPageIndex: viewer.physicalPageIndex,
  });
  const applyPrepress = (method, event) => prepress[method](event.detail, getPrepressContext());
  const getActivePrepressPayload = (state, pageIndex, _sessionId, _generationId, _physicalPageIndex, payloadKey) =>
    prepress.payload(state, pageIndex, getPrepressContext(), payloadKey);

  $effect(() => {
    const titlePath = documentRuntime.isPdf
      ? (documentRuntime.isLoadedPdfDocument ? documentRuntime.activeDisplayPath : "")
      : viewer.activeImageSourcePath;
    document.title = titlePath ? `${titlePath} - Antigravity` : "Antigravity PDF Reader";
    const prepressContext = getPrepressContext();
    untrack(() => prepress.updateContext(prepressContext));
  });

  $effect(() => {
    const context = {
      sessionId: documentSession.activeSessionId,
      contentGeneration: documentSession.contentGeneration,
      imagePath: viewer.activeImageSourcePath,
    };
    untrack(() => documentScopedState.reconcile(context));
  });

  $effect(() => {
    documentRuntime.isPdf;
    documentSession.activeSessionId;
    documentSession.contentGeneration;
    untrack(() => {
      featureRuntime.sanitization?.reconcileContext?.();
      featureRuntime.reconcileFormInfo?.();
    });
  });

  $effect(() => {
    ui.panels.secureRedaction;
    documentRuntime.isPdf;
    documentSession.activeSessionId;
    documentSession.contentGeneration;

    untrack(() => {
      featureRuntime.secureRedaction?.reconcileContext?.();
    });
  });

  $effect(() => {
    ui.panels.sensitiveDataScan;
    documentRuntime.isPdf;
    documentSession.activeSessionId;
    documentSession.contentGeneration;

    untrack(() => {
      featureRuntime.reconcileSensitiveDataContext();
      featureRuntime.reconcileContinuityScanContext?.(); // belge değişirse tarama iptal
    });
  });

  onMount(applicationRuntime.mount);
</script>

<svelte:window onkeydown={applicationRuntime.handleKeyDown} />

<AppPresentationHost
  {ui}
  {viewer}
  {documentSession}
  featureUi={featureRuntime.featureUi}
  activePdfDisplayPath={documentRuntime.activeDisplayPath}
  fileName={documentRuntime.fileName}
  bionicReading={featureRuntime.bionicReading}
  readingAnalytics={applicationRuntime.readingAnalytics}
  onToast={presentation.showToast}
  onSessionMutation={(snapshot, options) => void documentRuntime.applyMutationSnapshot(snapshot, options)}
  onOpenFile={(path) => void documentRuntime.openFile(path)}
/>

<AppModalHost
  {ui}
  featureUi={featureRuntime.featureUi}
  displayPath={documentRuntime.activeDisplayPath}
  {sanitizationState}
  sanitization={featureRuntime.sanitization}
  onCommandSelect={featureRuntime.commandRouter.handleEvent}
/>

<main class="app-container">
  <AppToolbar
    isPdf={documentRuntime.isPdf} {viewer} {ui} {annotation}
    fileName={documentRuntime.fileName} activePdfDisplayPath={documentRuntime.activeDisplayPath}
    featureUi={featureRuntime.featureUi} isDirty={documentRuntime.isDirty}
    sessionId={documentSession.activeSessionId ?? ""} contentGeneration={documentSession.contentGeneration}
    formInfo={formDrafts.formInfo} recentFiles={recentFilesState}
    onFeatureAction={featureRuntime.runUiAction} onSelectFile={documentRuntime.selectFile}
    onOpenRecentFile={documentRuntime.openRecentFile}
    onSelectMissingRecentFile={documentRuntime.handleMissingRecentFile}
    onPruneMissingRecentFiles={documentRuntime.pruneMissingRecentFiles}
    onClearRecentFiles={documentRuntime.clearRecentFiles}
    onRefreshRecentFiles={documentRuntime.refreshRecentFiles}
    onGoBack={viewerRuntime.navigation.goBack} onGoForward={viewerRuntime.navigation.goForward}
    onPreviousPage={viewerRuntime.navigation.goToPrevPage} onNextPage={viewerRuntime.navigation.goToNextPage} onPageInputChange={viewerRuntime.navigation.handlePageInputChange}
    onRotateLeft={viewerRuntime.edits.rotateLeft} onRotateRight={viewerRuntime.edits.rotateRight} onFlipH={viewerRuntime.edits.toggleFlipH} onFlipV={viewerRuntime.edits.toggleFlipV}
    onZoomOut={viewerRuntime.navigation.zoomOut} onResetZoom={viewerRuntime.navigation.resetZoom} onZoomIn={viewerRuntime.navigation.zoomIn} onToggleSinglePage={viewerRuntime.navigation.toggleSinglePageMode}
    onToggleBookMode={viewerRuntime.navigation.toggleBookMode} onToggleDarkMode={featureRuntime.toggleDarkMode} onOpenBionic={featureRuntime.openBionicReading}
    onRunOcr={featureRuntime.runOcr} onSpeak={featureRuntime.speak} onStopSpeaking={featureRuntime.stopSpeaking}
    onSave={documentRuntime.save} onExportImage={featureRuntime.exportImage}
    onResetForm={featureRuntime.resetForm} onFlattenForm={featureRuntime.flattenForm}
  />

  {#if ui.panels.markup && (documentRuntime.isPdf || viewer.activeImageSourcePath) && featureRuntime.featureUi("annotation").visible}
    <MarkupToolbar isPdf={documentRuntime.isPdf} {annotation} {ui} featureUi={featureRuntime.featureUi} {colorPalette} {formDesign} formInfo={formDrafts.formInfo} onDetectFormFields={detectFormFields} onResetForm={featureRuntime.resetForm} onFlattenForm={featureRuntime.flattenForm} pageCount={viewer.pageOrder.length} pageOrder={viewer.pageOrder} currentPageIndex={viewer.physicalPageIndex} />
  {/if}

  {#if documentRuntime.isPdf && featureRuntime.featureUi("form_editing").runnable}
    <FormStatusBanner {formDrafts} />
  {/if}

  <div class="workspace-body">
    <SearchHost
      {ui}
      {searchState}
      featureUi={featureRuntime.featureUi}
      onSearch={featureRuntime.handleSearchQuery}
      onSemanticSearch={featureRuntime.handleSemanticSearch}
      onNext={featureRuntime.searchNext}
      onPrevious={featureRuntime.searchPrevious}
    />

    <WorkspacePanels
      isPdf={documentRuntime.isPdf}
      {ui}
      {viewer}
      {documentSession}
      {sensitiveScanState}
      {documentCompareState}
      {secureRedactionState}
      featureUi={featureRuntime.featureUi}
      fileName={documentRuntime.fileName}
      onToast={presentation.showToast}
      onOpenFile={(path) => void documentRuntime.openFile(path)}
      physicalPageIndex={viewer.physicalPageIndex}
      isLoadedPdfDocument={documentRuntime.isLoadedPdfDocument}
      onJump={viewerRuntime.navigation.jumpToPage}
      onJumpPhysical={viewerRuntime.navigation.jumpToPhysicalPage}
      onScanSensitiveData={featureRuntime.scanSensitiveData}
      secureRedaction={featureRuntime.secureRedaction}
      onSessionSnapshot={documentRuntime.applyBackendSessionSnapshot}
      onSessionMutation={(snapshot) => void documentRuntime.applyMutationSnapshot(snapshot)}
      onProcessPreview={(event) => applyPrepress("applyProcessPreview", event)}
      onCoveragePreview={(event) => applyPrepress("applyCoveragePreview", event)}
      onChannels={(event) => applyPrepress("applyChannels", event)}
    >
      <ViewerShell
        isPdf={documentRuntime.isPdf}
        {viewer}
        {annotation}
        {documentSession}
        {searchState}
        spreads={viewer.spreads}
        physicalPageIndex={viewer.physicalPageIndex}
        {prepress}
        featureUi={featureRuntime.featureUi}
        errorMsg={ui.error}
        {getActivePrepressPayload}
        getSensitiveDataHighlights={featureRuntime.getSensitiveDataHighlightsForPage}
        {documentCompareState}
        showCompareHighlights={ui.panels.documentCompare}
        showOcrBanner={ui.panels.pageOcr}
        onDismissOcrBanner={() => ui.setPanel("pageOcr", false)}
        {secureRedactionState}
        secureRedaction={featureRuntime.secureRedaction}
        onSelectFile={documentRuntime.selectFile}
        recentFiles={recentFilesState}
        onOpenRecentFile={documentRuntime.openRecentFile}
        onRelocateRecentFile={documentRuntime.relocateRecentFile}
        onRemoveRecentFile={documentRuntime.removeRecentFile}
        onPruneMissingRecentFiles={documentRuntime.pruneMissingRecentFiles}
        onClearRecentFiles={documentRuntime.clearRecentFiles}
        onRefreshRecentFiles={documentRuntime.refreshRecentFiles}
        onReopenDocument={() => void documentRuntime.openFile(documentRuntime.activeDisplayPath)}
        onOpenSearchablePdf={() => ui.openModal("searchable_pdf")}
        onPageIntersect={viewerRuntime.navigation.handlePageIntersect}
        onSearchHighlightReady={featureRuntime.handleSearchHighlight}
        onSessionSnapshot={(snapshot) => void documentRuntime.applyMutationSnapshot(snapshot)}
        onAppearanceWarnings={featureRuntime.handleAppearanceWarnings}
        onCanvasMouseDown={viewerRuntime.annotationCanvas.handleMouseDown}
        onCanvasMouseMove={viewerRuntime.annotationCanvas.handleMouseMove}
        onCanvasMouseUp={viewerRuntime.annotationCanvas.handleMouseUp}
        bind:viewerAreaRef
        bind:canvasRefLeft
      />
    </WorkspacePanels>
  </div>

  <AppOverlayHost
    {ui}
    toastMsg={ui.toast}
    onPasswordSubmit={documentRuntime.lifecycleController.submitPassword}
    onPasswordCancel={documentRuntime.lifecycleController.cancelPassword}
    {asyncPrompt}
  />
</main>
