import { authorFormFields, detectFormFields } from "../pdfState.js";
import {
  ensureSignedFormAuthoringAccepted,
  isSignatureLossDeclined,
} from "../services/signatureLossGuard.js";

// Form tasarım modu durumu (docs/engineering/form-authoring-plan.md, Faz B & C).
//
// Sayfa katmanları (FormDesignLayer) ve araç çubuğu aynı durumu paylaşır: seçili widget(lar),
// aktif sayfa verisi (widget sırası ve `/Tabs`), işlem sürüyor mu, son hata. Her işlem bir
// mutasyondur; başarıda yeni oturum anlık görüntüsü katmanın `onsessionSnapshot`'ına iletilir
// ve seçim, sayfa yeniden okunduktan sonra ada/indekse göre yeniden kurulur.

export const FORM_DESIGN_CONTEXT = Symbol("form-design");

export const FORM_TOOLS = Object.freeze([
  "form-select",
  "form-text",
  "form-date",
  "form-checkbox",
  "form-radio",
  "form-combo",
  "form-list",
  "form-button",
  "form-signature",
]);

export function isFormTool(tool) {
  return FORM_TOOLS.includes(tool);
}

// Job worker'ın preflight hataları kullanıcıya yazılmış metinlerdir ("'Email' adında bir alan
// zaten var"); önlerindeki worker ve DOCUMENT_IO_ERROR ekleri gösterilmez. Diğer hatalar olduğu
// gibi kalır.
export function formDesignErrorMessage(error) {
  const message = error?.userMessage ?? error?.message ?? String(error || "");
  const preflight = /DOCUMENT_IO_ERROR operation=\S+ stage=preflight state=\S+: (.+?)(?:; (?:recovery_path|cleanup_failed)=.*)?$/s.exec(message);
  return preflight?.[1]?.trim() || message || "Form alanı değiştirilemedi.";
}

const defaultDependencies = Object.freeze({
  author: authorFormFields,
  detect: detectFormFields,
  ensureSigned: ensureSignedFormAuthoringAccepted,
});

export function createFormDesignState(dependencies = defaultDependencies) {
  // selection: { sessionId, contentGeneration, pageIndex, widget, widgets, onsessionSnapshot }
  // pendingSelect:
  //   { sessionId, pageIndex, fieldName }
  //   | { sessionId, pageIndex, newest: true }
  //   | { sessionId, pageIndex, annotIndices: number[], primaryAnnotIndex: number }
  const state = $state({
    selection: null,
    pendingSelect: null,
    busy: false,
    error: "",
    pagesByIndex: {},
    activePageIndex: 0,
  });
  let trackedContext = null;

  function isContextStale(context) {
    if (!trackedContext) return false;
    return (
      trackedContext.sessionId !== (context?.sessionId || "") ||
      trackedContext.contentGeneration !== context?.contentGeneration
    );
  }

  function normalizeSelection(input) {
    if (!input) return null;
    const list = Array.isArray(input.widgets)
      ? input.widgets.filter(Boolean)
      : input.widget
        ? [input.widget]
        : [];
    if (list.length === 0) return null;
    const primary =
      (input.widget && list.find((item) => item.annot_index === input.widget.annot_index)) ||
      list[0];
    return {
      sessionId: input.sessionId,
      contentGeneration: input.contentGeneration,
      pageIndex: input.pageIndex,
      widget: primary,
      widgets: list,
      onsessionSnapshot: input.onsessionSnapshot,
    };
  }

  function resolveActivePage() {
    const preferredIndex = state.selection?.pageIndex ?? state.activePageIndex;
    const direct = state.pagesByIndex[preferredIndex];
    if (direct && !isContextStale(direct)) return direct;
    for (const entry of Object.values(state.pagesByIndex)) {
      if (entry && !isContextStale(entry)) return entry;
    }
    return null;
  }

  async function run(context, ops, pendingSelect = null) {
    return mutate(
      context,
      () => dependencies.author(context.sessionId, context.contentGeneration, ops),
      pendingSelect,
    );
  }

  async function mutate(context, write, pendingSelect = null) {
    if (state.busy) return null;
    state.busy = true;
    state.error = "";
    try {
      await dependencies.ensureSigned(
        context.sessionId,
        context.contentGeneration,
        "Form alanı değişikliği",
      );
      if (isContextStale(context)) return null;
      const snapshot = await write();
      if (isContextStale(context)) return null;
      state.selection = null;
      state.pendingSelect = pendingSelect
        ? { sessionId: context.sessionId, ...pendingSelect }
        : null;
      context.onsessionSnapshot?.(snapshot);
      return snapshot;
    } catch (error) {
      if (!isSignatureLossDeclined(error) && !isContextStale(context)) {
        state.error = formDesignErrorMessage(error);
        console.error("Form alanı değiştirilemedi", error);
      }
      return null;
    } finally {
      state.busy = false;
    }
  }

  function selectedOp(op, extra = {}, widget = state.selection?.widget) {
    const selection = state.selection;
    return {
      op,
      pageIndex: selection.pageIndex,
      annotIndex: widget.annot_index,
      fieldName: widget.field_name,
      ...extra,
    };
  }

  return {
    get selection() {
      return state.selection;
    },
    get selectedWidgets() {
      return state.selection?.widgets ?? [];
    },
    get selectedCount() {
      return state.selection?.widgets?.length ?? 0;
    },
    get pendingSelect() {
      return state.pendingSelect;
    },
    get busy() {
      return state.busy;
    },
    get error() {
      return state.error;
    },
    get activePage() {
      return resolveActivePage();
    },

    select(selection) {
      const normalized = normalizeSelection(selection);
      state.selection = normalized;
      if (normalized) state.activePageIndex = normalized.pageIndex;
      state.error = "";
    },

    toggleSelect(context, pageIndex, widget) {
      if (!widget) return;
      const current = state.selection;
      const samePage =
        current &&
        current.sessionId === context.sessionId &&
        current.contentGeneration === context.contentGeneration &&
        current.pageIndex === pageIndex;
      if (!samePage) {
        state.selection = normalizeSelection({ ...context, pageIndex, widget, widgets: [widget] });
        state.activePageIndex = pageIndex;
        state.error = "";
        return;
      }
      const exists = current.widgets.some((item) => item.annot_index === widget.annot_index);
      const nextWidgets = exists
        ? current.widgets.filter((item) => item.annot_index !== widget.annot_index)
        : [...current.widgets, widget];
      state.selection = normalizeSelection({
        ...context,
        pageIndex,
        widget: exists ? current.widget : current.widget,
        widgets: nextWidgets,
      });
      state.activePageIndex = pageIndex;
      state.error = "";
    },

    selectMany(context, pageIndex, widgets, primaryWidget = null) {
      const list = Array.isArray(widgets) ? widgets.filter(Boolean) : [];
      state.selection = normalizeSelection({
        ...context,
        pageIndex,
        widget: primaryWidget ?? list[0] ?? null,
        widgets: list,
      });
      if (list.length > 0) state.activePageIndex = pageIndex;
      state.error = "";
    },

    clearSelection() {
      state.selection = null;
    },

    clearPendingSelect() {
      state.pendingSelect = null;
    },

    setActivePageIndex(pageIndex) {
      if (Number.isInteger(pageIndex) && pageIndex >= 0) {
        state.activePageIndex = pageIndex;
      }
    },

    registerPageData(pageData) {
      if (!pageData || !Number.isInteger(pageData.pageIndex) || pageData.pageIndex < 0) return;
      if (isContextStale(pageData)) return;
      state.pagesByIndex = {
        ...state.pagesByIndex,
        [pageData.pageIndex]: {
          sessionId: pageData.sessionId,
          contentGeneration: pageData.contentGeneration,
          pageIndex: pageData.pageIndex,
          widgets: Array.isArray(pageData.widgets) ? pageData.widgets : [],
          tabOrder: pageData.tabOrder ?? null,
          onsessionSnapshot: pageData.onsessionSnapshot,
        },
      };
    },

    getPageData(pageIndex) {
      const entry = state.pagesByIndex[pageIndex];
      return entry && !isContextStale(entry) ? entry : null;
    },

    reconcileContext({ sessionId = "", contentGeneration = 0 } = {}) {
      const normalizedSession = sessionId || "";
      const changed =
        !trackedContext ||
        trackedContext.sessionId !== normalizedSession ||
        trackedContext.contentGeneration !== contentGeneration;
      trackedContext = { sessionId: normalizedSession, contentGeneration };
      if (
        state.selection &&
        (state.selection.sessionId !== normalizedSession ||
          state.selection.contentGeneration !== contentGeneration)
      ) {
        state.selection = null;
      }
      if (state.pendingSelect && state.pendingSelect.sessionId !== normalizedSession) {
        state.pendingSelect = null;
      }
      if (changed) {
        state.pagesByIndex = {};
      }
      state.error = "";
    },

    remapPages(mapPageIndex) {
      state.selection = null;
      state.pendingSelect = null;
      state.pagesByIndex = {};
      state.error = "";
      if (typeof mapPageIndex === "function") {
        const mapped = mapPageIndex(state.activePageIndex);
        state.activePageIndex = Number.isInteger(mapped) && mapped >= 0 ? mapped : 0;
      }
    },

    reset() {
      trackedContext = null;
      state.selection = null;
      state.pendingSelect = null;
      state.pagesByIndex = {};
      state.activePageIndex = 0;
      state.error = "";
    },

    run,

    add(context, op) {
      return run(context, [op], { pageIndex: op.pageIndex, newest: true });
    },

    // Basılı formdaki boşluklara alan ekler (tek geri alınabilir adım); `pages` boşsa tümü.
    detect(context, pages = []) {
      return mutate(context, () =>
        dependencies.detect(context.sessionId, context.contentGeneration, pages),
      );
    },

    moveSelected(normalizedRect) {
      const selection = state.selection;
      if (!selection) return Promise.resolve(null);
      return run(selection, [selectedOp("move", { normalizedRect })], {
        pageIndex: selection.pageIndex,
        fieldName: selection.widget.field_name,
      });
    },

    // Çoklu seçim sürükleme veya hizalama/dağıtma: tek toplu `move` mutasyonu.
    moveMany(ops) {
      const selection = state.selection;
      if (!selection || !Array.isArray(ops) || ops.length === 0) return Promise.resolve(null);
      return run(selection, ops, {
        pageIndex: selection.pageIndex,
        annotIndices: selection.widgets.map((item) => item.annot_index),
        primaryAnnotIndex: selection.widget.annot_index,
      });
    },

    updateSelected(props) {
      const selection = state.selection;
      if (!selection) return Promise.resolve(null);
      const fieldName = props.name ?? selection.widget.field_name;
      return run(selection, [selectedOp("set_props", { props })], {
        pageIndex: selection.pageIndex,
        fieldName,
      });
    },

    deleteSelected() {
      const selection = state.selection;
      if (!selection) return Promise.resolve(null);
      const ops = selection.widgets.map((widget) => selectedOp("delete", {}, widget));
      return run(selection, ops);
    },

    duplicateSelected(targetPages, naming) {
      const selection = state.selection;
      if (!selection || selection.widgets.length !== 1) return Promise.resolve(null);
      return run(
        selection,
        [selectedOp("duplicate", { targetPages, naming })],
        {
          pageIndex: selection.pageIndex,
          fieldName: selection.widget.field_name,
        },
      );
    },

    setPageTabOrder(pageContext, tabOrder) {
      const target = pageContext ?? resolveActivePage();
      if (!target) return Promise.resolve(null);
      const pending =
        state.selection && state.selection.pageIndex === target.pageIndex
          ? state.selection.widgets.length > 1
            ? {
                pageIndex: target.pageIndex,
                annotIndices: state.selection.widgets.map((item) => item.annot_index),
                primaryAnnotIndex: state.selection.widget.annot_index,
              }
            : { pageIndex: target.pageIndex, fieldName: state.selection.widget.field_name }
          : null;
      return run(
        target,
        [{ op: "set_page_tab_order", pageIndex: target.pageIndex, tabOrder }],
        pending,
      );
    },

    reorderPageWidgets(pageContext, widgetAnnotIndices) {
      const target = pageContext ?? resolveActivePage();
      if (!target || !Array.isArray(widgetAnnotIndices) || widgetAnnotIndices.length === 0) {
        return Promise.resolve(null);
      }
      const pending =
        state.selection &&
        state.selection.pageIndex === target.pageIndex &&
        state.selection.widgets.length === 1
          ? { pageIndex: target.pageIndex, fieldName: state.selection.widget.field_name }
          : null;
      return run(
        target,
        [{ op: "reorder_page_widgets", pageIndex: target.pageIndex, widgetAnnotIndices }],
        pending,
      );
    },
  };
}
