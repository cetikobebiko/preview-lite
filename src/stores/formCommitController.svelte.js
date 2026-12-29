import { confirm as confirmDialog } from "@tauri-apps/plugin-dialog";
import { fillFormFields, getFormInfo } from "../pdfState.js";
import { permissionDeniedReason } from "../services/documentPermissions.js";

// Form taslaklarını belgeye yazan paylaşılan denetleyici (form-filling-plan.md, Faz 3).
//
// Taslak store'u başına tek denetleyici vardır; tüm sayfaların FormLayer'ları aynı kuyruğu
// kullanır. İstekler kısa bir gecikmeyle toplanır ve tüm taslaklar tek mutasyonla gider.
// Uçuşta bir commit varken gelen istek, o bitince yeni generation ile yeniden çalışır.
// Başarıda yalnız gönderildiğinden beri değişmemiş taslaklar silinir; hatada taslaklar
// korunur.

const COMMIT_DELAY_MS = 350;

const controllers = new WeakMap();

// Form yazımı artımlıdır: imzalı baytlar korunur ve imzalar kendi revizyonları için geçerli
// kalır, ama görüntüleyiciler belgeyi imzadan sonra değiştirilmiş gösterir. DocMDP P=1 ile
// sertifikalanmış belgede her değişiklik sertifikayı bozar.
export function signatureWarning(info) {
  return info?.signatures_forbid_changes
    ? "Bu belge değişikliğe kapalı olarak sertifikalanmış. Form alanlarını kaydetmek sertifikayı geçersiz kılar. Devam edilsin mi?"
    : "Bu belge dijital imza içeriyor. Değişiklikler imzalı içeriğin sonuna eklenir; imzalar korunur, ancak belge imzadan sonra değiştirilmiş olarak görünür. Devam edilsin mi?";
}

const defaultDependencies = Object.freeze({
  fill: fillFormFields,
  getFormInfo,
  confirmSignatureInvalidation: (info) =>
    confirmDialog(signatureWarning(info), { title: "İmzalı belge", kind: "warning" }),
  delay: (callback) => setTimeout(callback, COMMIT_DELAY_MS),
  cancelDelay: (handle) => clearTimeout(handle),
});

export function formCommitControllerFor(drafts, dependencies = defaultDependencies) {
  let controller = controllers.get(drafts);
  if (!controller) {
    controller = createFormCommitController(drafts, dependencies);
    controllers.set(drafts, controller);
  }
  return controller;
}

export function draftToEdit(fieldName, draft) {
  const base = {
    pageIndex: draft.target.pageIndex,
    annotIndex: draft.target.annotIndex,
    fieldName,
    kind: draft.kind,
  };
  switch (draft.kind) {
    case "text":
      return { ...base, text: draft.value };
    case "checkbox":
      return { ...base, checked: draft.checked };
    case "radio":
      return base;
    case "choice":
      return { ...base, selected: [...draft.selected] };
    default:
      throw new TypeError(`Unknown form draft kind: ${draft.kind}`);
  }
}

function unwrapFillResult(result) {
  if (result && typeof result === "object" && "snapshot" in result) {
    return {
      snapshot: result.snapshot,
      appearanceWarnings: Array.isArray(result.appearanceWarnings)
        ? result.appearanceWarnings
        : [],
    };
  }
  return {
    snapshot: result,
    appearanceWarnings: [],
  };
}

export function createFormCommitController(drafts, dependencies = defaultDependencies) {
  const state = $state({ status: "idle", error: "" });
  let request = null;
  let timer = null;
  let running = false;
  let inflightPromise = null;
  let rerun = false;
  // İmza denetiminden geçmiş oturum: imzası yok ya da kullanıcı uyarıyı kabul etti.
  let signaturesClearedFor = "";

  async function inspectBeforeFill(sessionId, contentGeneration) {
    if (signaturesClearedFor === sessionId) return { allowed: true, reason: "" };
    const info = await dependencies.getFormInfo(sessionId, contentGeneration);
    if (drafts.sessionId === sessionId) {
      drafts.setFormInfo?.(info);
    }
    if (info?.form_type === "XfaFull") {
      return { allowed: false, reason: "Dinamik XFA formları düzenlenemez." };
    }
    if (info?.signature_count && !(await dependencies.confirmSignatureInvalidation(info))) {
      return {
        allowed: false,
        reason: "İmzalı belge kaydedilmedi; taslaklar korunuyor.",
      };
    }
    signaturesClearedFor = sessionId;
    return { allowed: true, reason: "" };
  }

  async function executeRun() {
    if (running) {
      rerun = true;
      return;
    }
    const current = request;
    const pending = drafts.entries();
    if (!current?.sessionId || pending.length === 0 || drafts.sessionId !== current.sessionId) {
      return;
    }
    running = true;
    state.status = "saving";
    state.error = "";
    try {
      const check = await inspectBeforeFill(current.sessionId, current.contentGeneration);
      if (drafts.sessionId !== current.sessionId) {
        state.status = "idle";
        state.error = "";
        return;
      }
      if (!check.allowed) {
        state.status = "error";
        state.error = check.reason;
        return;
      }
      const rawResult = await dependencies.fill(
        current.sessionId,
        current.contentGeneration,
        pending.map(([fieldName, draft]) => draftToEdit(fieldName, draft)),
      );
      if (drafts.sessionId !== current.sessionId) {
        state.status = "idle";
        state.error = "";
        return;
      }
      const { snapshot, appearanceWarnings } = unwrapFillResult(rawResult);
      const editedFieldNames = pending.map(([fieldName]) => fieldName);
      for (const [fieldName, draft] of pending) {
        if (drafts.get(fieldName) === draft) drafts.discard(fieldName);
      }
      // The write moved the session to a new generation; a request queued meanwhile still
      // carries the generation its page saw before the write.
      const generation = snapshot?.contentGeneration;
      if (
        Number.isSafeInteger(generation) &&
        request?.sessionId === current.sessionId &&
        generation > request.contentGeneration
      ) {
        request = { ...request, contentGeneration: generation };
      }
      // Record warnings BEFORE notifying snapshot so generation reconciliation preserves
      // warnings produced by this commit while clearing them on later external mutations.
      drafts.applyAppearanceWarnings?.(
        Number.isSafeInteger(generation) ? generation : null,
        editedFieldNames,
        appearanceWarnings,
      );
      state.status = "idle";
      current.onsessionSnapshot?.(snapshot);
      if (appearanceWarnings.length > 0) {
        current.onAppearanceWarnings?.(appearanceWarnings);
      }
    } catch (error) {
      if (drafts.sessionId !== current.sessionId) {
        state.status = "idle";
        state.error = "";
        return;
      }
      const code = error?.code || error?.cause?.code;
      state.status = "error";
      state.error =
        code === "FORM_XFA_UNSUPPORTED"
          ? "Dinamik XFA formları düzenlenemez."
          : code === "DOCUMENT_SESSION_PERMISSION_DENIED"
            ? error?.message || permissionDeniedReason("fillForms")
            : error?.message || String(error || "Form alanları kaydedilemedi.");
      console.error("Form alanları kaydedilemedi", error);
    } finally {
      running = false;
      inflightPromise = null;
      if (rerun) {
        rerun = false;
        if (request?.sessionId && request.sessionId === drafts.sessionId) {
          startRun();
        }
      }
    }
  }

  function startRun() {
    if (running) {
      rerun = true;
      return inflightPromise;
    }
    const promise = executeRun();
    inflightPromise = promise;
    return promise;
  }

  return {
    // `contentGeneration`, isteği yapan katmanın gördüğü son generation'dır.
    request(next) {
      const sameSession = request?.sessionId === next.sessionId;
      request = {
        ...next,
        contentGeneration:
          sameSession && request.contentGeneration > next.contentGeneration
            ? request.contentGeneration
            : next.contentGeneration,
      };
      if (timer !== null) dependencies.cancelDelay(timer);
      timer = dependencies.delay(() => {
        timer = null;
        void startRun();
      });
    },

    // Reset / Flatten öncesi bekleyen debounce zamanlayıcısını iptal eder ve
    // uçuşta bir commit varsa tamamlanmasını bekler; böylece generation yarışı oluşmaz.
    async cancelPendingAndWait() {
      if (timer !== null) {
        dependencies.cancelDelay(timer);
        timer = null;
      }
      rerun = false;
      request = null;
      if (inflightPromise) {
        await inflightPromise;
      }
      if (!running && state.status === "error") {
        state.status = "idle";
        state.error = "";
      }
    },

    cancelPending() {
      if (timer !== null) {
        dependencies.cancelDelay(timer);
        timer = null;
      }
      rerun = false;
      if (!running) {
        request = null;
        if (state.status === "error") {
          state.status = "idle";
          state.error = "";
        }
      }
    },

    reconcileContext({ sessionId = "", contentGeneration = 0 } = {}) {
      const normalizedSession = sessionId || "";
      if (request?.sessionId && request.sessionId !== normalizedSession) {
        if (timer !== null) {
          dependencies.cancelDelay(timer);
          timer = null;
        }
        request = null;
        rerun = false;
      } else if (
        request?.sessionId &&
        request.sessionId === normalizedSession &&
        Number.isSafeInteger(contentGeneration) &&
        contentGeneration > request.contentGeneration
      ) {
        if (drafts.count === 0) {
          if (timer !== null) {
            dependencies.cancelDelay(timer);
            timer = null;
          }
          request = null;
          rerun = false;
        } else {
          request = { ...request, contentGeneration };
        }
      }
      if (signaturesClearedFor && signaturesClearedFor !== normalizedSession) {
        signaturesClearedFor = "";
      }
      if (!running || request?.sessionId !== normalizedSession) {
        if (state.status === "error" || !normalizedSession) {
          state.status = "idle";
          state.error = "";
        }
      }
    },

    reset() {
      if (timer !== null) {
        dependencies.cancelDelay(timer);
        timer = null;
      }
      request = null;
      rerun = false;
      signaturesClearedFor = "";
      state.status = "idle";
      state.error = "";
    },

    get status() {
      return state.status;
    },

    get error() {
      return state.error;
    },

    get isBusy() {
      return running || timer !== null;
    },
  };
}
