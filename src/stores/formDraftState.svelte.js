import { SvelteMap } from "svelte/reactivity";

// Form alanı taslakları, görünüm glif kaybı uyarıları ve oturum form bilgisi
// (docs/engineering/form-filling-plan.md, Faz 2 + Item 16).
//
// Taslaklar bellektedir; `formCommitController` onları belgeye yazar (Faz 3). Anahtar tam nitelikli
// alan adıdır: aynı adlı widget'lar (ör. radio grubu, birden çok sayfadaki aynı alan)
// tek taslağı paylaşır. Oturum değişince taslaklar, glif uyarıları ve XFA bilgisi silinir;
// içerik generation'ı harici bir mutasyonla (Undo/Redo/Reset/Flatten/XFDF/Author) değişince
// glif uyarıları temizlenir, kendi commit'inin döndürdüğü generation'da ise korunur.
// Alan adları belgeden geldiği için düz nesne yerine Map kullanılır ("constructor" gibi
// adlar prototype ile çakışmaz).
//
// Taslak değer biçimleri; `target` yazılacak widget'tır (radio için seçilen düğme):
//   { kind: "text", value: string, target }
//   { kind: "checkbox", checked: boolean, target }
//   { kind: "radio", target }
//   { kind: "choice", selected: number[], target }
// target = { pageIndex: number, annotIndex: number }

export const FORM_DRAFTS_CONTEXT = Symbol("form-drafts");

function normalizeWarning(warning) {
  if (!warning || typeof warning !== "object") return null;
  if (typeof warning.fieldName !== "string" || !warning.fieldName) return null;
  if (!Array.isArray(warning.undrawnChars) || warning.undrawnChars.length === 0) return null;
  const undrawnChars = [];
  const seen = new Set();
  for (const ch of warning.undrawnChars) {
    if (typeof ch === "string" && ch.length > 0 && !seen.has(ch)) {
      seen.add(ch);
      undrawnChars.push(ch);
    }
  }
  if (undrawnChars.length === 0) return null;
  return {
    pageIndex: Number.isInteger(warning.pageIndex) ? warning.pageIndex : 0,
    annotIndex: Number.isInteger(warning.annotIndex) ? warning.annotIndex : 0,
    fieldName: warning.fieldName,
    undrawnChars,
    storedValue: typeof warning.storedValue === "string" ? warning.storedValue : "",
  };
}

export function createFormDraftState() {
  const drafts = new SvelteMap();
  const appearanceWarnings = new SvelteMap();
  let sessionId = $state("");
  let warningsGeneration = $state(null);
  let glyphBannerDismissed = $state(false);
  let formInfo = $state(null);
  let xfaBannerDismissed = $state(false);

  // Derived booleans ensure downstream $effects (e.g. FormLayer) only re-run when
  // the boolean actually flips, not on every FormInfo refresh of an AcroForm document.
  const formType = $derived(formInfo?.form_type ?? "None");
  const isXfaFull = $derived(formType === "XfaFull");
  const isXfaForeground = $derived(formType === "XfaForeground");
  const hasInteractiveForm = $derived(formType === "AcroForm" || formType === "XfaForeground");
  const appearanceWarningsList = $derived(Array.from(appearanceWarnings.values()));
  const undrawnCharsList = $derived.by(() => {
    const chars = [];
    const seen = new Set();
    for (const warning of appearanceWarnings.values()) {
      for (const ch of warning.undrawnChars) {
        if (!seen.has(ch)) {
          seen.add(ch);
          chars.push(ch);
        }
      }
    }
    return chars;
  });

  function clearAppearanceWarnings() {
    appearanceWarnings.clear();
    warningsGeneration = null;
    glyphBannerDismissed = false;
  }

  return {
    bindSession(nextSessionId) {
      if (sessionId === nextSessionId) return;
      sessionId = nextSessionId;
      drafts.clear();
      clearAppearanceWarnings();
      formInfo = null;
      xfaBannerDismissed = false;
    },

    reconcileGeneration(nextGeneration) {
      if (
        warningsGeneration !== null &&
        Number.isSafeInteger(nextGeneration) &&
        nextGeneration !== warningsGeneration
      ) {
        clearAppearanceWarnings();
      }
    },

    has(fieldName) {
      return drafts.has(fieldName);
    },

    get(fieldName) {
      return drafts.get(fieldName);
    },

    set(fieldName, draft) {
      drafts.set(fieldName, draft);
    },

    discard(fieldName) {
      drafts.delete(fieldName);
    },

    discardAll() {
      drafts.clear();
    },

    remapPages(mapPageIndex) {
      if (typeof mapPageIndex !== "function" || drafts.size === 0) return false;
      let changed = false;
      for (const [fieldName, draft] of Array.from(drafts.entries())) {
        const oldPageIndex = draft?.target?.pageIndex;
        if (!Number.isInteger(oldPageIndex)) continue;
        const nextPageIndex = mapPageIndex(oldPageIndex);
        if (!Number.isInteger(nextPageIndex) || nextPageIndex < 0) {
          drafts.delete(fieldName);
          changed = true;
        } else if (nextPageIndex !== oldPageIndex) {
          drafts.set(fieldName, {
            ...draft,
            target: { ...draft.target, pageIndex: nextPageIndex },
          });
          changed = true;
        }
      }
      return changed;
    },

    applyAppearanceWarnings(generation, editedFieldNames = [], nextWarnings = []) {
      for (const fieldName of editedFieldNames) {
        if (typeof fieldName === "string" && fieldName) {
          appearanceWarnings.delete(fieldName);
        }
      }
      let added = false;
      if (Array.isArray(nextWarnings)) {
        for (const raw of nextWarnings) {
          const normalized = normalizeWarning(raw);
          if (!normalized) continue;
          appearanceWarnings.set(normalized.fieldName, normalized);
          added = true;
        }
      }
      if (appearanceWarnings.size === 0) {
        warningsGeneration = null;
        glyphBannerDismissed = false;
      } else {
        if (Number.isSafeInteger(generation)) {
          warningsGeneration = generation;
        }
        if (added) {
          glyphBannerDismissed = false;
        }
      }
    },

    getAppearanceWarning(fieldName) {
      return appearanceWarnings.get(fieldName);
    },

    hasAppearanceWarning(fieldName) {
      return appearanceWarnings.has(fieldName);
    },

    clearAppearanceWarning(fieldName) {
      appearanceWarnings.delete(fieldName);
      if (appearanceWarnings.size === 0) {
        warningsGeneration = null;
        glyphBannerDismissed = false;
      }
    },

    clearAppearanceWarnings,

    dismissGlyphBanner() {
      glyphBannerDismissed = true;
    },

    setFormInfo(nextInfo) {
      formInfo = nextInfo ?? null;
    },

    dismissXfaBanner() {
      xfaBannerDismissed = true;
    },

    get sessionId() {
      return sessionId;
    },

    get count() {
      return drafts.size;
    },

    get appearanceWarnings() {
      return appearanceWarningsList;
    },

    get undrawnChars() {
      return undrawnCharsList;
    },

    get warningsGeneration() {
      return warningsGeneration;
    },

    get glyphBannerDismissed() {
      return glyphBannerDismissed;
    },

    get formInfo() {
      return formInfo;
    },

    get formType() {
      return formType;
    },

    get isXfaFull() {
      return isXfaFull;
    },

    get isXfaForeground() {
      return isXfaForeground;
    },

    get hasInteractiveForm() {
      return hasInteractiveForm;
    },

    get xfaBannerDismissed() {
      return xfaBannerDismissed;
    },

    // Canlı taslak nesneleri; denetleyici commit sonrası değişmemiş olanları bunlarla tanır.
    entries() {
      return Array.from(drafts.entries());
    },

    // Ayrık kopya.
    snapshot() {
      return Array.from(drafts, ([fieldName, draft]) => [fieldName, structuredClone(draft)]);
    },
  };
}
