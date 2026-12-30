<script>
  import { untrack } from "svelte";
  import ReadingRuler from "./ReadingRuler.svelte";
  import BionicReadingModal from "./BionicReadingModal.svelte";
  import AnalyticsModal from "./AnalyticsModal.svelte";
  import MetadataModal from "./MetadataModal.svelte";
  import ExportModal from "./ExportModal.svelte";
  import ShortcutsModal from "./ShortcutsModal.svelte";
  import PageOrganizer from "./PageOrganizer.svelte";
  import MergeSplitModal from "./MergeSplitModal.svelte";
  import PageLabelsModal from "./PageLabelsModal.svelte";
  import OutlineEditorModal from "./OutlineEditorModal.svelte";
  import PageMarksModal from "./PageMarksModal.svelte";
  import PageBoxesModal from "./PageBoxesModal.svelte";
  import AutoTagModal from "./AutoTagModal.svelte";
  import SecurityModal from "./SecurityModal.svelte";
  import OptimizeModal from "./OptimizeModal.svelte";
  import XfdfModal from "./XfdfModal.svelte";
  import SearchablePdfModal from "./SearchablePdfModal.svelte";
  import BatchProcessingModal from "./BatchProcessingModal.svelte";
  import SigningDialog from "./SigningDialog.svelte";
  import SignatureSettingsModal from "./SignatureSettingsModal.svelte";
  import {
    getDocumentPermissions,
    isEncryptedSession,
    permissionDeniedReason,
  } from "../services/documentPermissions.js";

  let { ui, viewer, documentSession, featureUi, activePdfDisplayPath, fileName, bionicReading = null, readingAnalytics = null, onToast, onSessionMutation, onOpenFile = null } = $props();

  const permissions = $derived(getDocumentPermissions(documentSession.active));
  const encrypted = $derived(isEncryptedSession(documentSession.active));
  const canModify = $derived(permissions.modify);
  const canAssemble = $derived(permissions.assemble);
  const canAnnotate = $derived(permissions.annotate);
  const canFillForms = $derived(permissions.fillForms);
  const modifyReadOnlyMessage = $derived(
    !canModify && encrypted && documentSession.active?.editable !== false
      ? permissionDeniedReason("modify")
      : "",
  );
  const assembleReadOnlyMessage = $derived(
    !canAssemble && encrypted && documentSession.active?.editable !== false
      ? permissionDeniedReason("assemble")
      : "",
  );
  const physicalPageIndex = $derived(viewer.pageOrder[viewer.currentPageIndex] ?? viewer.currentPageIndex);
  const analyticsDocumentPath = $derived(activePdfDisplayPath || viewer.activeImageSourcePath || "");
  const analyticsTotalPages = $derived(
    activePdfDisplayPath ? viewer.pageOrder.length : (viewer.activeImageSourcePath ? 1 : 0),
  );
  const analyticsPageIndex = $derived(
    activePdfDisplayPath ? viewer.currentPageIndex : (viewer.activeImageSourcePath ? 0 : -1),
  );

  $effect(() => {
    documentSession.activeSessionId;
    documentSession.contentGeneration;
    viewer.activeImageSourcePath;
    viewer.rotation;
    viewer.flipH;
    viewer.flipV;
    untrack(() => {
      bionicReading?.reconcileContext?.();
    });
  });

  $effect(() => {
    const documentPath = analyticsDocumentPath;
    const pageIndex = analyticsPageIndex;
    const totalPages = analyticsTotalPages;
    const isDocumentLoading = viewer.isDocumentLoading;
    untrack(() => {
      readingAnalytics?.syncDocument?.({
        documentPath,
        pageIndex,
        totalPages,
        isDocumentLoading,
      });
    });
  });

  $effect(() => {
    if (ui.isModalOpen("analytics")) {
      untrack(() => {
        void readingAnalytics?.flush?.();
      });
    }
  });
</script>

{#if ui.isModalOpen("export")}<ExportModal sessionId={documentSession.activeSessionId ?? ""} contentGeneration={documentSession.contentGeneration} maxPages={viewer.pageOrder.length} pageOrder={viewer.pageOrder} onclose={() => ui.closeModal("export")} onsuccess={(message) => onToast(message)} />{/if}
{#if ui.isModalOpen("shortcuts")}<ShortcutsModal onclose={() => ui.closeModal("shortcuts")} />{/if}
{#if ui.isModalOpen("page_organizer") && featureUi("page_manipulation").visible}<PageOrganizer sessionId={documentSession.activeSessionId ?? ""} contentGeneration={documentSession.contentGeneration} pageCount={viewer.pageOrder.length} {canAssemble} {encrypted} onclose={() => ui.closeModal("page_organizer")} onorderSaved={(detail) => onSessionMutation(detail.snapshot, detail)} onpageMutated={(detail) => onSessionMutation(detail.snapshot, detail)} />{/if}
{#if ui.isModalOpen("merge_split") && featureUi("page_manipulation").visible}<MergeSplitModal currentFilePath={activePdfDisplayPath} maxPages={viewer.pageOrder.length} pageOrder={viewer.pageOrder} outline={viewer.outlineList} sessionId={documentSession.activeSessionId ?? ""} contentGeneration={documentSession.contentGeneration} onclose={() => ui.closeModal("merge_split")} onsuccess={(message) => onToast(message)} />{/if}
<ReadingRuler isActive={ui.panels.readingRuler} scale={viewer.scale} onclose={() => ui.setPanel("readingRuler", false)} />
<MetadataModal isOpen={ui.isModalOpen("metadata")} metadata={viewer.pdfMetadata} sessionId={documentSession.activeSessionId ?? ""} contentGeneration={documentSession.contentGeneration} editable={canModify} readOnlyMessage={modifyReadOnlyMessage} onsaved={(snapshot, metadata) => { viewer.pdfMetadata = metadata; onToast("Meta veriler kaydedildi."); onSessionMutation(snapshot); }} onclose={() => ui.closeModal("metadata")} />
{#if ui.isModalOpen("page_labels") && documentSession.activeSessionId}<PageLabelsModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} pageCount={viewer.pageOrder.length} editable={canModify} readOnlyMessage={modifyReadOnlyMessage} onsaved={(snapshot) => { onToast("Sayfa etiketleri kaydedildi."); onSessionMutation(snapshot); }} onclose={() => ui.closeModal("page_labels")} />{/if}
{#if ui.isModalOpen("page_marks") && documentSession.activeSessionId}<PageMarksModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} pageCount={viewer.pageOrder.length} pageOrder={viewer.pageOrder} editable={canModify} readOnlyMessage={modifyReadOnlyMessage} onsaved={(snapshot) => { onToast("Sayfa işaretleri uygulandı."); onSessionMutation(snapshot); }} onclose={() => ui.closeModal("page_marks")} />{/if}
{#if ui.isModalOpen("page_boxes") && documentSession.activeSessionId && featureUi("page_box_editing").runnable}<PageBoxesModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} pageCount={viewer.pageOrder.length} pageOrder={viewer.pageOrder} currentPageIndex={physicalPageIndex} editable={canModify} readOnlyMessage={modifyReadOnlyMessage} onsaved={(snapshot) => { onToast("Sayfa kutuları güncellendi."); onSessionMutation(snapshot); }} onclose={() => ui.closeModal("page_boxes")} />{/if}
{#if ui.isModalOpen("auto_tag") && documentSession.activeSessionId && featureUi("pdf_auto_tag").visible}<AutoTagModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} editable={canModify} readOnlyMessage={modifyReadOnlyMessage} onsaved={(snapshot) => { onToast("Etiketlendi; insan incelemesi gerekli."); onSessionMutation(snapshot); }} onclose={() => ui.closeModal("auto_tag")} />{/if}
{#if ui.isModalOpen("outline_editor") && documentSession.activeSessionId}<OutlineEditorModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} currentPageIndex={physicalPageIndex} pageCount={viewer.pageOrder.length} editable={canAssemble} readOnlyMessage={assembleReadOnlyMessage} onsaved={(snapshot) => { onToast("Yer imleri kaydedildi."); onSessionMutation(snapshot); }} onclose={() => ui.closeModal("outline_editor")} />{/if}
{#if ui.isModalOpen("security") && documentSession.activeSessionId}<SecurityModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} {fileName} onsaved={(message) => onToast(message)} onclose={() => ui.closeModal("security")} />{/if}
{#if ui.isModalOpen("optimize") && documentSession.activeSessionId}<OptimizeModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} {fileName} pageCount={viewer.pageOrder.length} onsaved={(message) => onToast(message)} onclose={() => ui.closeModal("optimize")} />{/if}
{#if ui.isModalOpen("searchable_pdf") && documentSession.activeSessionId && featureUi("searchable_pdf_export").runnable}<SearchablePdfModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} {fileName} pageCount={viewer.pageOrder.length} pageOrder={viewer.pageOrder} onsaved={(message) => onToast(message)} onopen={onOpenFile} onclose={() => ui.closeModal("searchable_pdf")} />{/if}
{#if ui.isModalOpen("pades_signing") && documentSession.activeSessionId && featureUi("pades_signing").runnable}<SigningDialog sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} {fileName} keychainAvailable={featureUi("pades_signing_keychain").runnable} ltvAvailable={featureUi("ltv").runnable} onOpenSignatureSettings={featureUi("signature_settings").runnable ? () => ui.openModal("signature_settings", { returnTo: "pades_signing" }) : null} onsigned={(message) => onToast(message)} onopen={onOpenFile ? async (path) => { await onOpenFile(path); ui.setPanel("signatureVerification", true); } : null} onclose={() => ui.closeModal("pades_signing")} />{/if}
{#if ui.isModalOpen("signature_settings") && featureUi("signature_settings").runnable}<SignatureSettingsModal onsaved={() => onToast("İmza ayarları kaydedildi.")} onclose={() => { const returnTo = ui.activeModal?.props?.returnTo; ui.closeModal("signature_settings"); if (returnTo) ui.openModal(returnTo); }} />{/if}
{#if ui.isModalOpen("batch") && featureUi("batch_processing").visible}<BatchProcessingModal {onToast} onclose={() => ui.closeModal("batch")} />{/if}
{#if ui.isModalOpen("xfdf") && documentSession.activeSessionId}<XfdfModal sessionId={documentSession.activeSessionId} contentGeneration={documentSession.contentGeneration} {fileName} editable={canAnnotate || canFillForms} {canAnnotate} {canFillForms} onexported={(message) => onToast(message)} onimported={(snapshot, message) => { onToast(message); onSessionMutation(snapshot); }} onclose={() => ui.closeModal("xfdf")} />{/if}
<BionicReadingModal
  isOpen={ui.isModalOpen("bionic")}
  text={viewer.bionicText}
  source={viewer.bionicSource}
  reading={viewer.bionicReading}
  canRunOcr={featureUi("macos_vision_ocr").runnable}
  onSelectScope={(scope) => void bionicReading?.setScope?.(scope)}
  onApplyRange={(rangeText) => void bionicReading?.applyPageRange?.(rangeText)}
  onLoadMore={() => void bionicReading?.loadMorePages?.()}
  onNavigatePage={(displayIndex) => void bionicReading?.goToSinglePage?.(displayIndex)}
  onJumpToPage={(displayIndex) => bionicReading?.jumpToPage?.(displayIndex)}
  onRunPageOcr={(displayIndex) => void bionicReading?.runPageOcr?.(displayIndex)}
  onCancelLoading={() => bionicReading?.cancelLoading?.()}
  onclose={() => {
    bionicReading?.close?.();
    ui.closeModal("bionic");
  }}
/>
<AnalyticsModal
  isOpen={ui.isModalOpen("analytics")}
  {fileName}
  totalPages={analyticsTotalPages}
  currentPage={analyticsTotalPages > 0 ? analyticsPageIndex + 1 : 0}
  readingTimeSeconds={viewer.readingTimeSeconds}
  analytics={viewer.readingAnalytics}
  scale={viewer.scale}
  onreset={readingAnalytics ? async () => {
    await readingAnalytics.resetCurrentDocument();
    onToast("Okuma istatistikleri sıfırlandı.");
  } : null}
  onclose={() => ui.closeModal("analytics")}
/>
