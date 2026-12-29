<script>
  import { getContext, untrack } from "svelte";
  import { getPageFormFields, getPageTabOrder } from "../pdfState.js";
  import {
    createFormDesignState,
    FORM_DESIGN_CONTEXT,
  } from "../stores/formDesignState.svelte.js";
  import {
    clampNormalizedWidgetRect,
    rectChanged,
    rectsIntersect,
    translateWidgetsInsidePage,
  } from "../utils/formAlignment.js";
  import { clientPointToLayerNormalized, normalizedRectBetween } from "../utils/pdfGeometry.js";
  import { DOCUMENT_SESSION_CONTEXT } from "../stores/documentSession.svelte.js";
  import { getDocumentPermissions, permissionDeniedReason } from "../services/documentPermissions.js";

  // Form tasarım katmanı (docs/engineering/form-authoring-plan.md, Faz B & C). Koordinat
  // sözleşmesi AnnotationLayer ile aynıdır: katmanın yerel kutusu sayfanın görüntü uzayıdır,
  // dikdörtgenler sol-üst kökenli normalize [0..1] değerlerdir. Her bitmiş hareket (çizim,
  // tekli/çoklu taşıma, boyutlandırma, silme) tek bir mutasyon olarak gönderilir.
  let {
    sessionId = "",
    contentGeneration = 0,
    pageIndex = 0,
    // Üst kaba uygulanan CSS rotate() açısı (viewer rotation).
    rotation = 0,
    // Görüntü uzayında sayfa boyutu (pt); tıklamayla eklenen alanların varsayılan boyutu için.
    pageWidth = 0,
    pageHeight = 0,
    activeTool = "form-select",
    canAuthorForms = null,
    onsessionSnapshot,
  } = $props();

  // Tıklamayla (sürüklemeden) eklenen alanların boyutu, pt.
  const DEFAULT_SIZES = Object.freeze({
    "form-text": [180, 22],
    "form-date": [120, 22],
    "form-checkbox": [14, 14],
    "form-radio": [14, 14],
    "form-combo": [150, 22],
    "form-list": [150, 60],
    "form-button": [100, 26],
    "form-signature": [180, 50],
  });
  const MIN_DRAG_PX = 6;
  const DEFAULT_OPTIONS = Object.freeze(["Seçenek 1", "Seçenek 2", "Seçenek 3"]);
  const DEFAULT_DATE_FORMAT = "dd.mm.yyyy";
  const DEFAULT_BUTTON_CAPTION = "Düğme";

  const design = getContext(FORM_DESIGN_CONTEXT) ?? createFormDesignState();
  const documentSession = getContext(DOCUMENT_SESSION_CONTEXT);
  const effectiveCanAuthorForms = $derived(
    canAuthorForms ?? getDocumentPermissions(documentSession?.active).authorForms,
  );

  let widgets = $state([]);
  let layerRef = $state();
  // Sürüklenen işlem:
  // - draw: { mode: "draw", start, rect }
  // - marquee: { mode: "marquee", start, rect, additive }
  // - move: { mode: "move", start, widgets, rects: Map<number, Rect>, collapseToWidget }
  // - resize: { mode: "resize", start, origin, rect, widget }
  let gesture = $state(null);

  $effect(() => {
    const request = { sessionId, contentGeneration, pageIndex };
    widgets = [];
    if (!request.sessionId || request.pageIndex < 0) {
      untrack(() => {
        if (design.selection && design.selection.sessionId !== request.sessionId) {
          design.clearSelection();
        }
      });
      return;
    }
    let current = true;
    Promise.all([
      getPageFormFields(request.sessionId, request.contentGeneration, request.pageIndex),
      typeof getPageTabOrder === "function"
        ? getPageTabOrder(request.sessionId, request.contentGeneration, request.pageIndex).catch(
            () => null,
          )
        : Promise.resolve(null),
    ])
      .then(([result, tabOrder]) => {
        if (!current) return;
        const allWidgets = Array.isArray(result) ? result : [];
        const loaded = allWidgets.filter((widget) => widget.normalized_rect);
        widgets = loaded;
        untrack(() => {
          design.registerPageData?.({
            sessionId: request.sessionId,
            contentGeneration: request.contentGeneration,
            pageIndex: request.pageIndex,
            widgets: allWidgets,
            tabOrder: tabOrder ?? null,
            onsessionSnapshot,
          });
          reselect(request);
        });
      })
      .catch((error) => {
        if (current) console.error("Form alanları yüklenemedi", error);
      });
    return () => {
      current = false;
    };
  });

  function reselect(request) {
    const pending = design.pendingSelect;
    const selection = design.selection;
    if (pending?.sessionId === request.sessionId && pending.pageIndex === request.pageIndex) {
      design.clearPendingSelect();
      if (Array.isArray(pending.annotIndices)) {
        const indexSet = new Set(pending.annotIndices);
        const matched = widgets.filter((item) => indexSet.has(item.annot_index));
        const primary =
          matched.find((item) => item.annot_index === pending.primaryAnnotIndex) ?? matched[0] ?? null;
        if (matched.length > 0) {
          design.selectMany(context(), pageIndex, matched, primary);
        }
        return;
      }
      const widget = pending.newest
        ? widgets.reduce(
            (last, item) => (!last || item.annot_index > last.annot_index ? item : last),
            null,
          )
        : widgets.find((item) => item.field_name === pending.fieldName);
      if (widget) selectWidget(widget);
      return;
    }
    // Seçim başka bir oturuma ya da bu sayfanın eski bir generation'ına aitse geçersizdir.
    if (
      selection &&
      (selection.sessionId !== request.sessionId ||
        (selection.pageIndex === request.pageIndex &&
          selection.contentGeneration !== request.contentGeneration))
    ) {
      design.clearSelection();
    }
  }

  function context() {
    return { sessionId, contentGeneration, onsessionSnapshot };
  }

  function selectWidget(widget) {
    design.select({ sessionId, contentGeneration, pageIndex, widget, onsessionSnapshot });
  }

  function selectedWidgetsOnPage() {
    const selection = design.selection;
    if (!selection || selection.sessionId !== sessionId || selection.pageIndex !== pageIndex) {
      return [];
    }
    return selection.widgets ?? (selection.widget ? [selection.widget] : []);
  }

  function isSelected(widget) {
    return selectedWidgetsOnPage().some((item) => item.annot_index === widget.annot_index);
  }

  function isPrimarySelected(widget) {
    const selection = design.selection;
    return (
      selection?.sessionId === sessionId &&
      selection.pageIndex === pageIndex &&
      selection.widget?.annot_index === widget.annot_index
    );
  }

  function percentStyle(rect) {
    return `left: ${rect.x * 100}%; top: ${rect.y * 100}%; width: ${rect.width * 100}%; height: ${rect.height * 100}%;`;
  }

  function localPoint(event) {
    if (!layerRef) return null;
    return clientPointToLayerNormalized(event.clientX, event.clientY, {
      boundingRect: layerRef.getBoundingClientRect(),
      localWidth: layerRef.offsetWidth,
      localHeight: layerRef.offsetHeight,
      rotation,
    });
  }

  function sizedRect(point, [widthPt, heightPt]) {
    if (!(pageWidth > 0) || !(pageHeight > 0)) return null;
    return clampNormalizedWidgetRect({
      x: point.x,
      y: point.y,
      width: widthPt / pageWidth,
      height: heightPt / pageHeight,
    });
  }

  function largeEnough(rect) {
    return (
      layerRef &&
      rect.width * layerRef.offsetWidth >= MIN_DRAG_PX &&
      rect.height * layerRef.offsetHeight >= MIN_DRAG_PX
    );
  }

  function radioDefaults() {
    const selected = design.selection?.widget;
    const names = new Set(widgets.map((widget) => widget.field_name));
    let group = selected?.kind === "RadioButton" ? selected.field_name : null;
    if (!group) {
      let n = 1;
      while (names.has(`Group${n}`)) n += 1;
      group = `Group${n}`;
    }
    const members = widgets.filter(
      (widget) => widget.kind === "RadioButton" && widget.field_name === group,
    ).length;
    return { group, export: `Choice${members + 1}` };
  }

  function newField(tool) {
    switch (tool) {
      case "form-text":
        return { kind: "text", multiline: false };
      case "form-date":
        return { kind: "date", format: DEFAULT_DATE_FORMAT };
      case "form-checkbox":
        return { kind: "checkbox" };
      case "form-radio":
        return { kind: "radio", ...radioDefaults() };
      case "form-combo":
        return { kind: "combo", options: [...DEFAULT_OPTIONS], editable: false };
      case "form-list":
        return { kind: "list", options: [...DEFAULT_OPTIONS], multi: false };
      case "form-button":
        return { kind: "push_button", caption: DEFAULT_BUTTON_CAPTION };
      case "form-signature":
        return { kind: "signature" };
      default:
        return null;
    }
  }

  function handlePointerDown(event) {
    if (!effectiveCanAuthorForms || event.button !== 0 || design.busy) return;
    design.setActivePageIndex?.(pageIndex);
    const point = localPoint(event);
    if (!point) return;
    const box = event.target.closest?.("[data-annot-index]");
    if (activeTool === "form-select") {
      if (!box) {
        if (!event.shiftKey) design.clearSelection();
        gesture = {
          mode: "marquee",
          start: point,
          rect: normalizedRectBetween(point, point),
          additive: Boolean(event.shiftKey),
        };
      } else {
        const widget = widgets.find((item) => String(item.annot_index) === box.dataset.annotIndex);
        if (!widget) return;
        if (event.shiftKey) {
          design.toggleSelect(context(), pageIndex, widget);
          event.preventDefault();
          return;
        }
        const alreadyMulti = isSelected(widget) && selectedWidgetsOnPage().length > 1;
        if (!alreadyMulti) {
          selectWidget(widget);
        }
        if (event.target.dataset.handle === "resize") {
          gesture = {
            mode: "resize",
            start: point,
            origin: { ...widget.normalized_rect },
            rect: { ...widget.normalized_rect },
            widget,
          };
        } else {
          const moving = alreadyMulti ? selectedWidgetsOnPage() : [widget];
          const rects = new Map(moving.map((item) => [item.annot_index, { ...item.normalized_rect }]));
          gesture = {
            mode: "move",
            start: point,
            widgets: moving,
            rects,
            collapseToWidget: alreadyMulti ? widget : null,
          };
        }
      }
    } else if (newField(activeTool)) {
      gesture = { mode: "draw", start: point, rect: normalizedRectBetween(point, point) };
    } else {
      return;
    }
    layerRef.setPointerCapture?.(event.pointerId);
    event.preventDefault();
  }

  function handlePointerMove(event) {
    if (!gesture) return;
    const point = localPoint(event);
    if (!point) return;
    const dx = point.x - gesture.start.x;
    const dy = point.y - gesture.start.y;
    if (gesture.mode === "draw" || gesture.mode === "marquee") {
      gesture.rect = normalizedRectBetween(gesture.start, point);
    } else if (gesture.mode === "move") {
      gesture.rects = translateWidgetsInsidePage(gesture.widgets, dx, dy);
    } else if (gesture.mode === "resize") {
      gesture.rect = clampNormalizedWidgetRect({
        ...gesture.origin,
        width: Math.max(gesture.origin.width + dx, 0.005),
        height: Math.max(gesture.origin.height + dy, 0.005),
      });
    }
  }

  function handlePointerUp(event) {
    const finished = gesture;
    gesture = null;
    layerRef?.releasePointerCapture?.(event.pointerId);
    if (!finished) return;
    if (finished.mode === "draw") {
      const field = newField(activeTool);
      const rect = largeEnough(finished.rect)
        ? clampNormalizedWidgetRect(finished.rect)
        : sizedRect(finished.start, DEFAULT_SIZES[activeTool]);
      if (!field || !rect) return;
      void design.add(context(), { op: "add", pageIndex, normalizedRect: rect, field, name: null });
      return;
    }
    if (finished.mode === "marquee") {
      if (!largeEnough(finished.rect)) return;
      const hit = widgets.filter((item) => rectsIntersect(item.normalized_rect, finished.rect));
      if (finished.additive) {
        const existing = selectedWidgetsOnPage();
        const merged = [...existing];
        for (const item of hit) {
          if (!merged.some((candidate) => candidate.annot_index === item.annot_index)) {
            merged.push(item);
          }
        }
        design.selectMany(context(), pageIndex, merged, existing[0] ?? merged[0] ?? null);
      } else {
        design.selectMany(context(), pageIndex, hit);
      }
      return;
    }
    if (finished.mode === "resize") {
      if (rectChanged(finished.rect, finished.origin)) {
        void design.moveSelected(finished.rect);
      }
      return;
    }
    if (finished.mode === "move") {
      const moveOps = [];
      for (const item of finished.widgets) {
        const nextRect = finished.rects.get(item.annot_index);
        if (nextRect && rectChanged(nextRect, item.normalized_rect)) {
          moveOps.push({
            op: "move",
            pageIndex,
            annotIndex: item.annot_index,
            fieldName: item.field_name,
            normalizedRect: nextRect,
          });
        }
      }
      if (moveOps.length === 0) {
        if (finished.collapseToWidget) selectWidget(finished.collapseToWidget);
        return;
      }
      if (finished.widgets.length === 1) {
        void design.moveSelected(moveOps[0].normalizedRect);
      } else {
        void design.moveMany(moveOps);
      }
    }
  }

  function handleKeyDown(event) {
    if (!effectiveCanAuthorForms) return;
    if (event.key !== "Delete" && event.key !== "Backspace") return;
    if (activeTool !== "form-select" || !design.selection || design.busy) return;
    const editing = event.target?.closest?.("input, textarea, select, [contenteditable='true']");
    if (editing) return;
    if (design.selection.sessionId !== sessionId || design.selection.pageIndex !== pageIndex) return;
    event.preventDefault();
    void design.deleteSelected();
  }

  function displayRect(widget) {
    if (gesture?.mode === "resize" && gesture.widget?.annot_index === widget.annot_index) {
      return gesture.rect;
    }
    if (gesture?.mode === "move" && gesture.rects?.has(widget.annot_index)) {
      return gesture.rects.get(widget.annot_index);
    }
    return widget.normalized_rect;
  }

  function widgetKindLabel(widget) {
    if (widget.kind === "Text" && widget.date_format) return "Tarih";
    return KIND_LABELS[widget.kind] ?? "Alan";
  }

  function widgetTitle(widget) {
    const parts = [`${widgetKindLabel(widget)}: ${widget.field_name}`];
    if (widget.date_format) parts.push(`(${widget.date_format})`);
    if (widget.rotation) parts.push(`${widget.rotation}°`);
    return parts.join(" ");
  }

  const KIND_LABELS = Object.freeze({
    Text: "Metin",
    Checkbox: "Onay kutusu",
    RadioButton: "Radio",
    ComboBox: "Açılır liste",
    ListBox: "Liste",
    PushButton: "Düğme",
    Signature: "İmza",
    Unknown: "Alan",
  });
</script>

<svelte:window onkeydown={handleKeyDown} />

<div
  bind:this={layerRef}
  class="form-design-layer"
  class:creating={effectiveCanAuthorForms && activeTool !== "form-select"}
  class:read-only={!effectiveCanAuthorForms}
  class:busy={design.busy}
  role="application"
  aria-label="Form tasarım katmanı"
  data-read-only={!effectiveCanAuthorForms ? "true" : undefined}
  title={!effectiveCanAuthorForms ? permissionDeniedReason("authorForms") : undefined}
  onpointerdown={handlePointerDown}
  onpointermove={handlePointerMove}
  onpointerup={handlePointerUp}
  onpointercancel={() => (gesture = null)}
>
  {#each widgets as widget (widget.annot_index)}
    {@const selected = isSelected(widget)}
    {@const primary = isPrimarySelected(widget)}
    {@const singleSelected = selected && selectedWidgetsOnPage().length === 1}
    <div
      class="design-field kind-{widget.kind.toLowerCase()}"
      class:selected
      class:primary-selected={primary && selectedWidgetsOnPage().length > 1}
      class:hidden-field={widget.hidden}
      class:date-field={widget.kind === "Text" && Boolean(widget.date_format)}
      style={percentStyle(displayRect(widget))}
      data-annot-index={widget.annot_index}
      data-rotation={widget.rotation ?? 0}
      title={widgetTitle(widget)}
    >
      <span class="design-label">
        {widget.field_name}
        {#if widget.kind === "Text" && widget.date_format}
          <span class="design-tag">Tarih</span>
        {/if}
      </span>
      {#if widget.kind === "PushButton"}
        <span class="design-preview-button">{widget.caption || widget.field_name}</span>
      {:else if widget.kind === "Signature"}
        <span class="design-preview-signature">İmza alanı</span>
      {:else if widget.kind === "Text" && widget.date_format}
        <span class="design-preview-date">{widget.date_format}</span>
      {/if}
      {#if effectiveCanAuthorForms && singleSelected && activeTool === "form-select"}
        <span class="resize-handle" data-handle="resize" aria-label="Boyutlandır"></span>
      {/if}
    </div>
  {/each}

  {#if gesture?.mode === "draw"}
    <div class="draw-preview" style={percentStyle(gesture.rect)}></div>
  {:else if gesture?.mode === "marquee"}
    <div class="marquee-preview" style={percentStyle(gesture.rect)}></div>
  {/if}
</div>

<style>
  .form-design-layer {
    position: absolute;
    inset: 0;
    z-index: 25;
    pointer-events: auto;
    cursor: default;
    touch-action: none;
    user-select: none;
  }

  .form-design-layer.creating {
    cursor: crosshair;
  }

  .form-design-layer.busy {
    cursor: progress;
  }

  .design-field {
    position: absolute;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    justify-content: center;
    border: 1px solid #2563eb;
    background: rgba(37, 99, 235, 0.12);
    cursor: move;
  }

  .form-design-layer.creating .design-field {
    cursor: crosshair;
  }

  .design-field.hidden-field {
    border-style: dashed;
    opacity: 0.6;
  }

  .design-field.kind-signature {
    border-style: dashed;
    border-color: #7c3aed;
    background: rgba(124, 58, 237, 0.1);
  }

  .design-field.kind-pushbutton {
    border-color: #475569;
    background: rgba(148, 163, 184, 0.25);
  }

  .design-field.selected {
    border: 2px solid #f59e0b;
    background: rgba(245, 158, 11, 0.15);
  }

  .design-field.primary-selected {
    outline: 2px solid #d97706;
    outline-offset: 1px;
  }

  .design-label {
    position: absolute;
    left: 0;
    bottom: 100%;
    display: inline-flex;
    align-items: center;
    gap: 3px;
    max-width: 100%;
    overflow: hidden;
    padding: 0 3px;
    border-radius: 2px 2px 0 0;
    background: #2563eb;
    color: #ffffff;
    font: 10px/14px system-ui, sans-serif;
    white-space: nowrap;
    text-overflow: ellipsis;
    pointer-events: none;
  }

  .design-field.kind-signature .design-label {
    background: #7c3aed;
  }

  .design-field.selected .design-label {
    background: #f59e0b;
  }

  .design-tag {
    padding: 0 2px;
    border-radius: 2px;
    background: rgba(255, 255, 255, 0.22);
    font-size: 9px;
  }

  .design-preview-button,
  .design-preview-signature,
  .design-preview-date {
    max-width: 100%;
    padding: 0 4px;
    overflow: hidden;
    font: 10px/1.2 system-ui, sans-serif;
    white-space: nowrap;
    text-overflow: ellipsis;
    pointer-events: none;
  }

  .design-preview-button {
    color: #1e293b;
    font-weight: 600;
  }

  .design-preview-signature {
    color: #5b21b6;
    font-style: italic;
  }

  .design-preview-date {
    color: #1d4ed8;
    opacity: 0.75;
  }

  .resize-handle {
    position: absolute;
    right: -5px;
    bottom: -5px;
    width: 10px;
    height: 10px;
    border: 1px solid #ffffff;
    border-radius: 2px;
    background: #f59e0b;
    cursor: nwse-resize;
  }

  .draw-preview {
    position: absolute;
    box-sizing: border-box;
    border: 1px dashed #2563eb;
    background: rgba(37, 99, 235, 0.1);
    pointer-events: none;
  }

  .marquee-preview {
    position: absolute;
    box-sizing: border-box;
    border: 1px dashed #f59e0b;
    background: rgba(245, 158, 11, 0.12);
    pointer-events: none;
  }
</style>
