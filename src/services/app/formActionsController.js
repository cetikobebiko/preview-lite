import { confirm as tauriConfirm } from "@tauri-apps/plugin-dialog";
import {
  flattenFormFields as defaultFlattenFormFields,
  getFormInfo as defaultGetFormInfo,
  resetFormFields as defaultResetFormFields,
} from "../../pdfState.js";
import { isSignatureLossDeclined } from "../signatureLossGuard.js";
import { permissionDeniedReason } from "../documentPermissions.js";

function errorCodeOf(error) {
  return error?.code || error?.cause?.code || null;
}

export function formatResetFormToast(result) {
  const resetCount = Number(result?.resetCount ?? 0);
  const skippedReadOnly = Number(result?.skippedReadOnlyCount ?? 0);
  const skippedSig = Number(result?.skippedSignatureCount ?? 0);
  const skippedParts = [];
  if (skippedReadOnly > 0) skippedParts.push(`${skippedReadOnly} salt okunur`);
  if (skippedSig > 0) skippedParts.push(`${skippedSig} imza`);
  const summary = skippedParts.length > 0
    ? `${resetCount} form alanı sıfırlandı (${skippedParts.join(", ")} alan korundu).`
    : `${resetCount} form alanı sıfırlandı.`;
  return `${summary} ⌘Z ile geri alabilirsiniz.`;
}

export function formatFlattenFormToast(result) {
  const flattened = Number(result?.flattenedWidgetCount ?? 0);
  const preserved = Number(result?.preservedAnnotationCount ?? 0);
  const parts = [`${flattened} form alanı sayfa içeriğine düzleştirildi.`];
  if (preserved > 0) {
    parts.push(`${preserved} açıklama korundu.`);
  }
  if (result?.signaturesInvalidated) {
    parts.push("Dijital imzalar geçersiz kılındı.");
  }
  parts.push("⌘Z ile geri alabilirsiniz.");
  return parts.join(" ");
}

export function formatAppearanceWarningsToast(warnings) {
  if (!Array.isArray(warnings) || warnings.length === 0) return "";
  const chars = [];
  const seen = new Set();
  for (const warning of warnings) {
    for (const ch of warning?.undrawnChars ?? []) {
      if (typeof ch === "string" && ch.length > 0 && !seen.has(ch)) {
        seen.add(ch);
        chars.push(ch);
      }
    }
  }
  if (chars.length === 0) return "";
  return `Bazı karakterler (${chars.join(", ")}) PDF görünüm katmanına çizilemedi; gerçek değer belgede saklandı ve uygulama içinde gösteriliyor.`;
}

/**
 * Coordinates interactive form Reset, Flatten, FormInfo freshness, and glyph-loss
 * toast feedback with draft/commit synchronization, XFA guards, and signature warnings.
 */
export function createFormActionsController({
  getContext,
  formDrafts = null,
  formCommits = null,
  getFormInfo = defaultGetFormInfo,
  resetForm = defaultResetFormFields,
  flattenForm = defaultFlattenFormFields,
  confirmDialog = (message, options) => tauriConfirm(message, options),
  applyMutationSnapshot,
  guard,
  featureContext,
  isFormEditingRunnable = () => true,
  reportUnavailable,
  onToast,
  onError,
  tick = async () => {},
}) {
  let busy = false;
  let formInfoSeq = 0;

  function readSnapshotContext() {
    const raw = getContext();
    return {
      isPdf: Boolean(raw?.isPdf),
      sessionId: raw?.sessionId || "",
      contentGeneration: raw?.contentGeneration ?? 0,
    };
  }

  async function syncAndReadContext() {
    await formCommits?.cancelPendingAndWait?.();
    await tick();
    return readSnapshotContext();
  }

  function reconcileFormInfo() {
    const { isPdf, sessionId, contentGeneration } = readSnapshotContext();
    const seq = ++formInfoSeq;
    if (!isPdf || !sessionId || !isFormEditingRunnable()) {
      formDrafts?.setFormInfo?.(null);
      return;
    }
    void Promise.resolve()
      .then(() => getFormInfo(sessionId, contentGeneration))
      .then((info) => {
        const latest = readSnapshotContext();
        if (
          seq === formInfoSeq &&
          latest.sessionId === sessionId &&
          latest.contentGeneration === contentGeneration
        ) {
          formDrafts?.setFormInfo?.(info);
        }
      })
      .catch(() => {
        // Form info okunamazsa UI varsayılan durumda kalır; eylemler kendi kontrollerini yapar.
      });
  }

  function handleAppearanceWarnings(warnings) {
    const message = formatAppearanceWarningsToast(warnings);
    if (message) onToast(message);
  }

  async function resetFormAction() {
    if (busy) return;
    try {
      await guard("form_editing", featureContext, async () => {
        const initial = readSnapshotContext();
        if (!initial.isPdf || !initial.sessionId) {
          onToast("Formu sıfırlamak için açık bir PDF belgesi gerekir.");
          return;
        }
        const targetSessionId = initial.sessionId;
        busy = true;
        try {
          const current = await syncAndReadContext();
          if (!current.isPdf || current.sessionId !== targetSessionId) {
            return;
          }
          const info = await getFormInfo(current.sessionId, current.contentGeneration);
          if (readSnapshotContext().sessionId !== targetSessionId) return;
          formDrafts?.setFormInfo?.(info);
          if (info?.form_type === "XfaFull") {
            onToast("Dinamik XFA formları sıfırlanamaz.");
            return;
          }
          if (info?.form_type === "None") {
            onToast("Bu belgede sıfırlanabilecek etkileşimli form alanı yok.");
            return;
          }

          const hasDrafts = (formDrafts?.count ?? 0) > 0;
          const confirmMessage = hasDrafts
            ? "Kaydedilmemiş taslaklar silinecek ve formdaki tüm düzenlenebilir alanlar varsayılan değerlerine sıfırlanacak (salt okunur ve imza alanları korunur). Bu işlem ⌘Z ile geri alınabilir. Devam edilsin mi?"
            : "Formdaki tüm düzenlenebilir alanlar varsayılan değerlerine sıfırlanacak (salt okunur ve imza alanları korunur). Bu işlem ⌘Z ile geri alınabilir. Devam edilsin mi?";
          const accepted = await confirmDialog(confirmMessage, {
            title: "Formu Sıfırla",
            kind: "warning",
          });
          if (!accepted) return;

          const active = await syncAndReadContext();
          if (!active.isPdf || active.sessionId !== targetSessionId) return;

          const result = await resetForm(active.sessionId, active.contentGeneration, []);
          if (readSnapshotContext().sessionId !== targetSessionId) return;

          formDrafts?.discardAll?.();
          formDrafts?.clearAppearanceWarnings?.();
          formCommits?.reconcileContext?.({
            sessionId: targetSessionId,
            contentGeneration: result?.snapshot?.contentGeneration ?? active.contentGeneration,
          });
          if (result?.snapshot) {
            await applyMutationSnapshot(result.snapshot);
          }
          onToast(formatResetFormToast(result));
        } finally {
          busy = false;
        }
      });
    } catch (error) {
      if (isSignatureLossDeclined(error) || reportUnavailable(error)) return;
      const code = errorCodeOf(error);
      if (code === "FORM_XFA_UNSUPPORTED") {
        onToast("Dinamik XFA formları sıfırlanamaz.");
        return;
      }
      if (code === "SESSION_FORM_RESET_NO_FIELDS") {
        onToast("Sıfırlanabilecek veya varsayılanından farklı form alanı bulunamadı.");
        return;
      }
      if (code === "SESSION_FORM_RESET_INVALID") {
        onToast("Bu belgede sıfırlanabilecek etkileşimli form alanı yok.");
        return;
      }
      if (code === "DOCUMENT_SESSION_PERMISSION_DENIED") {
        onToast(error?.message || permissionDeniedReason("fillForms"));
        return;
      }
      onError("Form sıfırlanamadı: " + (error?.message ?? String(error)));
    }
  }

  async function flattenFormAction() {
    if (busy) return;
    try {
      await guard("form_editing", featureContext, async () => {
        const initial = readSnapshotContext();
        if (!initial.isPdf || !initial.sessionId) {
          onToast("Formu düzleştirmek için açık bir PDF belgesi gerekir.");
          return;
        }
        const targetSessionId = initial.sessionId;
        busy = true;
        try {
          const current = await syncAndReadContext();
          if (!current.isPdf || current.sessionId !== targetSessionId) {
            return;
          }
          const info = await getFormInfo(current.sessionId, current.contentGeneration);
          if (readSnapshotContext().sessionId !== targetSessionId) return;
          formDrafts?.setFormInfo?.(info);
          if (info?.form_type === "XfaFull") {
            onToast("Dinamik XFA formları düzleştirilemez.");
            return;
          }
          if (info?.form_type === "None") {
            onToast("Bu belgede düzleştirilebilecek etkileşimli form alanı yok.");
            return;
          }

          const hasDrafts = (formDrafts?.count ?? 0) > 0;
          const draftNotice = hasDrafts
            ? " Not: Kaydedilmemiş taslaklar düzleştirmeye dahil edilmez ve silinir."
            : "";
          const confirmMessage =
            "Tüm form alanları sabit sayfa içeriğine dönüştürülecek ve artık düzenlenemeyecek. Vurgular, notlar ve çizimler gibi diğer açıklamalar korunur. Bu işlem kaydetmeden önce ⌘Z ile geri alınabilir." +
            draftNotice +
            " Devam edilsin mi?";
          const accepted = await confirmDialog(confirmMessage, {
            title: "Formu Düzleştir",
            kind: "warning",
          });
          if (!accepted) return;

          const active = await syncAndReadContext();
          if (!active.isPdf || active.sessionId !== targetSessionId) return;

          const result = await flattenForm(active.sessionId, active.contentGeneration, []);
          if (readSnapshotContext().sessionId !== targetSessionId) return;

          formDrafts?.discardAll?.();
          formDrafts?.clearAppearanceWarnings?.();
          formCommits?.reconcileContext?.({
            sessionId: targetSessionId,
            contentGeneration: result?.snapshot?.contentGeneration ?? active.contentGeneration,
          });
          if (result?.snapshot) {
            await applyMutationSnapshot(result.snapshot);
          }
          onToast(formatFlattenFormToast(result));
        } finally {
          busy = false;
        }
      });
    } catch (error) {
      if (isSignatureLossDeclined(error) || reportUnavailable(error)) return;
      const code = errorCodeOf(error);
      if (code === "FORM_XFA_UNSUPPORTED") {
        onToast("Dinamik XFA formları düzleştirilemez.");
        return;
      }
      if (code === "SESSION_FORM_FLATTEN_NO_FIELDS") {
        onToast("Düzleştirilecek form alanı bulunamadı.");
        return;
      }
      if (code === "SESSION_FORM_FLATTEN_INVALID") {
        onToast("Bu belgede düzleştirilebilecek etkileşimli form alanı yok.");
        return;
      }
      if (code === "DOCUMENT_SESSION_ENCRYPTED_UNSUPPORTED") {
        onToast(error?.message || permissionDeniedReason("flattenForms"));
        return;
      }
      if (code === "DOCUMENT_SESSION_PERMISSION_DENIED") {
        onToast(error?.message || permissionDeniedReason("modify"));
        return;
      }
      onError("Form düzleştirilemedi: " + (error?.message ?? String(error)));
    }
  }

  return Object.freeze({
    resetForm: resetFormAction,
    flattenForm: flattenFormAction,
    reconcileFormInfo,
    handleAppearanceWarnings,
  });
}
