<script>
  import { getContext, untrack } from "svelte";
  import { getPageFormFields } from "../pdfState.js";
  import {
    createFormDraftState,
    FORM_DRAFTS_CONTEXT,
  } from "../stores/formDraftState.svelte.js";
  import { formCommitControllerFor } from "../stores/formCommitController.svelte.js";
  import { DOCUMENT_SESSION_CONTEXT } from "../stores/documentSession.svelte.js";
  import { getDocumentPermissions, permissionDeniedReason } from "../services/documentPermissions.js";

  // Koordinat sözleşmesi AnnotationLayer ile aynıdır: katmanın yerel kutusu sayfanın
  // görüntü uzayıdır ve widget dikdörtgenleri sol-üst kökenli normalize [0..1]
  // değerlerdir. Kullanıcının girdiği değerler önce taslaktır; metin alanı odaktan
  // çıkınca ya da düğme/seçim değişince paylaşılan denetleyici taslakları belgeye yazar
  // (docs/engineering/form-filling-plan.md, Faz 3).
  //
  // Değişmemiş bir alanın görünümünü PDFium bitmap'i zaten çizer; kontrol o yüzden
  // şeffaftır ve yalnız odakta, taslak varken ya da glif kaybı uyarısı (.glyph-fallback)
  // bulunduğunda opak çizilir. Böylece metin iki kez görünmez ve PDFium /AP'ye çizemediği
  // karakterler (ör. yamasız Linux/Windows PDFium'da ğ, ı, İ) uygulama içinde her zaman
  // doğru görünür. PushButton ve Signature alanları doldurulmaz; yalnız görsel yer tutucu
  // olarak gösterilir ve taslak oluşturmaz. Dinamik XFA belgelerinde (`XfaFull`) katman
  // devre dışıdır.
  let {
    sessionId = "",
    contentGeneration = 0,
    pageIndex = 0,
    canFillForms = null,
    onsessionSnapshot,
    onAppearanceWarnings = null,
  } = $props();

  const EDITABLE_KINDS = new Set(["Text", "Checkbox", "RadioButton", "ComboBox", "ListBox"]);
  const PASSIVE_KINDS = new Set(["PushButton", "Signature"]);
  // Tek satırlık alanda font, alan yüksekliğinin bu oranı; üst sınır sayfa yüksekliğine göre.
  const SINGLE_LINE_FONT_RATIO = 0.62;
  const MAX_FONT_CQH = 2.2;
  const MULTILINE_FONT_CQH = 1.5;

  const drafts = getContext(FORM_DRAFTS_CONTEXT) ?? createFormDraftState();
  const commits = formCommitControllerFor(drafts);
  const documentSession = getContext(DOCUMENT_SESSION_CONTEXT);
  const effectiveCanFillForms = $derived(
    canFillForms ?? getDocumentPermissions(documentSession?.active).fillForms,
  );

  let widgets = $state([]);

  $effect(() => {
    const request = {
      sessionId,
      contentGeneration,
      pageIndex,
      xfaFull: drafts.isXfaFull,
    };
    widgets = [];
    if (!request.sessionId || request.pageIndex < 0) return;
    untrack(() => drafts.bindSession(request.sessionId));
    if (request.xfaFull) return;
    let current = true;
    getPageFormFields(request.sessionId, request.contentGeneration, request.pageIndex)
      .then((result) => {
        if (current) widgets = Array.isArray(result) ? result : [];
      })
      .catch((error) => {
        if (current) console.error("Form alanları yüklenemedi", error);
      });
    return () => {
      current = false;
    };
  });

  const fields = $derived(
    drafts.isXfaFull
      ? []
      : widgets.filter(
          (widget) => !widget.hidden && widget.normalized_rect && EDITABLE_KINDS.has(widget.kind),
        ),
  );

  const passiveFields = $derived(
    drafts.isXfaFull
      ? []
      : widgets.filter(
          (widget) => !widget.hidden && widget.normalized_rect && PASSIVE_KINDS.has(widget.kind),
        ),
  );

  function targetOf(widget) {
    return { pageIndex, annotIndex: widget.annot_index };
  }

  function isTarget(target, widget) {
    return target?.pageIndex === pageIndex && target?.annotIndex === widget.annot_index;
  }

  function requestCommit() {
    if (!effectiveCanFillForms || drafts.count === 0) return;
    commits.request({
      sessionId,
      contentGeneration,
      onsessionSnapshot,
      onAppearanceWarnings,
    });
  }

  function warningFor(widget) {
    if (widget.password) return undefined;
    if (widget.kind !== "Text" && widget.kind !== "ComboBox") return undefined;
    return drafts.getAppearanceWarning(widget.field_name);
  }

  function fieldStyle(widget) {
    const rect = widget.normalized_rect;
    const fontCqh = widget.multiline || widget.kind === "ListBox"
      ? MULTILINE_FONT_CQH
      : Math.min(rect.height * 100 * SINGLE_LINE_FONT_RATIO, MAX_FONT_CQH);
    return `left: ${rect.x * 100}%; top: ${rect.y * 100}%; width: ${rect.width * 100}%; height: ${rect.height * 100}%; font-size: ${fontCqh}cqh;`;
  }

  function fieldTitle(widget, dirty, warning) {
    if (!effectiveCanFillForms) return permissionDeniedReason("fillForms");
    if (dirty && commits.status === "error") return commits.error;
    if (warning) {
      return `Bazı karakterler (${warning.undrawnChars.join(", ")}) PDF görünüm katmanına çizilemedi; gerçek değer belgede (/V) saklandı ve uygulama içinde gösteriliyor.`;
    }
    if (widget.date_format) return `Tarih biçimi: ${widget.date_format}`;
    return widget.tooltip || undefined;
  }

  function originalSelection(widget) {
    return widget.options.flatMap((option, index) => (option.selected ? [index] : []));
  }

  function textValue(widget, warning) {
    const draft = drafts.get(widget.field_name);
    if (draft?.kind === "text") return draft.value;
    if (warning && typeof warning.storedValue === "string" && warning.storedValue.length > 0) {
      return warning.storedValue;
    }
    return widget.value ?? "";
  }

  function isChecked(widget) {
    const draft = drafts.get(widget.field_name);
    if (widget.kind === "RadioButton") {
      return draft?.kind === "radio" ? isTarget(draft.target, widget) : Boolean(widget.checked);
    }
    return draft?.kind === "checkbox" ? draft.checked : Boolean(widget.checked);
  }

  function selection(widget) {
    const draft = drafts.get(widget.field_name);
    return draft?.kind === "choice" ? draft.selected : originalSelection(widget);
  }

  function sameSelection(left, right) {
    return left.length === right.length && left.every((value, index) => value === right[index]);
  }

  function setText(widget, value) {
    if (!effectiveCanFillForms) return;
    if (value === (widget.value ?? "")) drafts.discard(widget.field_name);
    else drafts.set(widget.field_name, { kind: "text", value, target: targetOf(widget) });
  }

  function setCheckbox(widget, checked) {
    if (!effectiveCanFillForms) return;
    if (checked === Boolean(widget.checked)) drafts.discard(widget.field_name);
    else drafts.set(widget.field_name, { kind: "checkbox", checked, target: targetOf(widget) });
    requestCommit();
  }

  function selectRadio(widget) {
    if (!effectiveCanFillForms) return;
    // Grubun belgede seçili düğmesine geri dönmek taslağı kaldırır.
    if (widget.checked) drafts.discard(widget.field_name);
    else drafts.set(widget.field_name, { kind: "radio", target: targetOf(widget) });
    requestCommit();
  }

  function setSelection(widget, selected) {
    if (!effectiveCanFillForms) return;
    if (sameSelection(selected, originalSelection(widget))) drafts.discard(widget.field_name);
    else drafts.set(widget.field_name, { kind: "choice", selected, target: targetOf(widget) });
    requestCommit();
  }

  function commitOnEnter(event) {
    if (event.key === "Enter") event.currentTarget.blur();
  }

  function selectedIndices(select) {
    return Array.from(select.selectedOptions, (option) => Number(option.value)).filter(
      (value) => Number.isInteger(value) && value >= 0,
    );
  }
</script>

<div class="form-layer" role="group" aria-label="PDF form alanları" data-read-only={!effectiveCanFillForms ? "true" : undefined}>
  {#each fields as widget (widget.annot_index)}
    {@const dirty = drafts.has(widget.field_name)}
    {@const warning = warningFor(widget)}
    {@const hasGlyphFallback = Boolean(warning)}
    {@const label = widget.field_name || "Form alanı"}
    {@const fieldReadOnly = widget.read_only || !effectiveCanFillForms}
    <div
      class="form-field kind-{widget.kind.toLowerCase()}"
      class:kind-date={widget.kind === "Text" && Boolean(widget.date_format)}
      class:dirty
      class:glyph-fallback={hasGlyphFallback}
      class:saving={dirty && commits.status === "saving"}
      class:commit-failed={dirty && commits.status === "error"}
      class:read-only={fieldReadOnly}
      style={fieldStyle(widget)}
      title={fieldTitle(widget, dirty, warning)}
      data-annot-index={widget.annot_index}
      data-rotation={widget.rotation ?? 0}
      data-undrawn-chars={warning ? warning.undrawnChars.join(",") : undefined}
    >
      {#if widget.kind === "Text" && widget.multiline}
        <textarea
          aria-label={label}
          aria-required={widget.required}
          disabled={fieldReadOnly}
          value={textValue(widget, warning)}
          oninput={(event) => setText(widget, event.currentTarget.value)}
          onblur={requestCommit}
        ></textarea>
      {:else if widget.kind === "Text"}
        <input
          type={widget.password ? "password" : "text"}
          aria-label={label}
          aria-required={widget.required}
          disabled={fieldReadOnly}
          placeholder={widget.date_format || undefined}
          value={textValue(widget, warning)}
          oninput={(event) => setText(widget, event.currentTarget.value)}
          onblur={requestCommit}
          onkeydown={commitOnEnter}
        />
      {:else if widget.kind === "Checkbox"}
        <input
          type="checkbox"
          aria-label={label}
          aria-required={widget.required}
          disabled={fieldReadOnly}
          checked={isChecked(widget)}
          onchange={(event) => setCheckbox(widget, event.currentTarget.checked)}
        />
      {:else if widget.kind === "RadioButton"}
        <input
          type="radio"
          name={`form:${pageIndex}:${widget.field_name}`}
          aria-label={label}
          disabled={fieldReadOnly}
          checked={isChecked(widget)}
          onchange={() => selectRadio(widget)}
        />
      {:else}
        {@const selected = selection(widget)}
        {@const multiple = widget.kind === "ListBox" || widget.multi_select}
        <select
          aria-label={label}
          aria-required={widget.required}
          disabled={fieldReadOnly}
          multiple={multiple}
          size={widget.kind === "ListBox" ? Math.max(2, widget.options.length) : undefined}
          onchange={(event) => setSelection(widget, selectedIndices(event.currentTarget))}
        >
          {#if !multiple && selected.length === 0}
            <option value="-1" selected disabled>{warning?.storedValue ?? ""}</option>
          {/if}
          {#each widget.options as option, index (index)}
            <option value={index} selected={selected.includes(index)}>{option.label}</option>
          {/each}
        </select>
      {/if}
    </div>
  {/each}

  {#each passiveFields as widget (widget.annot_index)}
    <div
      class="form-field-passive kind-{widget.kind.toLowerCase()}"
      style={fieldStyle(widget)}
      title={widget.tooltip || (widget.kind === "Signature" ? "İmza alanı" : (widget.caption || widget.field_name))}
      data-annot-index={widget.annot_index}
      data-rotation={widget.rotation ?? 0}
    >
      {#if widget.kind === "PushButton"}
        <button
          type="button"
          class="passive-button"
          disabled
          aria-label={widget.caption || widget.field_name || "Düğme"}
        >
          {widget.caption || widget.field_name || "Düğme"}
        </button>
      {:else if widget.kind === "Signature"}
        <span class="passive-signature" aria-label={widget.field_name || "İmza alanı"}>
          İmza alanı
        </span>
      {/if}
    </div>
  {/each}
</div>

<style>
  .form-layer {
    position: absolute;
    inset: 0;
    container-type: size;
    pointer-events: none;
  }

  .form-field {
    position: absolute;
    box-sizing: border-box;
    pointer-events: auto;
    background: rgba(59, 130, 246, 0.08);
    outline: 1px solid rgba(59, 130, 246, 0.25);
  }

  .form-field:hover {
    outline-color: rgba(59, 130, 246, 0.7);
  }

  .form-field.read-only {
    background: transparent;
    outline: none;
  }

  .form-field input,
  .form-field textarea,
  .form-field select {
    box-sizing: border-box;
    width: 100%;
    height: 100%;
    margin: 0;
    padding: 0 0.15em;
    border: 0;
    border-radius: 0;
    background: transparent;
    font: inherit;
    color: transparent;
    caret-color: #111827;
    appearance: none;
    outline: none;
  }

  .form-field input::placeholder {
    color: transparent;
  }

  .form-field input:focus::placeholder {
    color: #9ca3af;
  }

  /* Liste kutusunda WebKit seçenek metnini ve seçim vurgusunu `color` ile gizlemiyor;
     değişmemiş liste kutusu tamamen saydamdır (etkileşim sürer), görünümü bitmap çizer. */
  .form-field.kind-listbox select {
    opacity: 0;
    padding: 0;
  }

  .form-field textarea {
    resize: none;
    padding-top: 0.1em;
    line-height: 1.15;
  }

  .form-field input:focus,
  .form-field textarea:focus,
  .form-field select:focus,
  .form-field.dirty input,
  .form-field.dirty textarea,
  .form-field.dirty select,
  .form-field.glyph-fallback input,
  .form-field.glyph-fallback textarea,
  .form-field.glyph-fallback select {
    opacity: 1;
    background: #ffffff;
    color: #111827;
  }

  .form-field:focus-within {
    outline: 2px solid #2563eb;
  }

  /* PDFium /AP akışına çizilemeyen karakterler için opak DOM katmanı:
     gerçek değer (/V) bitmap'in üstünde okunaklı biçimde gösterilir. */
  .form-field.glyph-fallback {
    background: #ffffff;
    outline: 1.5px solid #d97706;
  }

  /* Taslakta widget dikdörtgeninin tamamı örtülür: bitmap'teki eski görünüm
     (ör. yuvarlak radio'nun köşelerinde kalan işaret) sızmaz. */
  .form-field.dirty {
    background: #ffffff;
    outline: 2px solid #f59e0b;
  }

  .form-field.dirty.saving {
    outline-style: dashed;
  }

  .form-field.dirty.commit-failed {
    outline: 2px solid #dc2626;
  }

  .form-field input:disabled,
  .form-field textarea:disabled,
  .form-field select:disabled {
    cursor: not-allowed;
  }

  /* Checkbox ve radio: değişmemişken bitmap çizer; taslakta kendi işaretimizi çizeriz. */
  .kind-checkbox input,
  .kind-radiobutton input {
    cursor: pointer;
  }

  .form-field.dirty.kind-radiobutton input {
    border-radius: 50%;
  }

  .form-field.dirty.kind-checkbox input:checked,
  .form-field.dirty.kind-radiobutton input:checked {
    background:
      radial-gradient(circle, #111827 0 32%, transparent 34%),
      #ffffff;
  }

  .form-field.dirty.kind-checkbox input:checked {
    background:
      linear-gradient(45deg, transparent 44%, #111827 44% 56%, transparent 56%),
      linear-gradient(-45deg, transparent 44%, #111827 44% 56%, transparent 56%),
      #ffffff;
  }

  .form-field select option {
    color: #111827;
  }

  .form-field-passive {
    position: absolute;
    box-sizing: border-box;
    display: flex;
    align-items: center;
    justify-content: center;
    overflow: hidden;
    pointer-events: auto;
  }

  .passive-button {
    width: 100%;
    height: 100%;
    padding: 0 0.25em;
    border: 0;
    background: transparent;
    color: #111827;
    font: inherit;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    cursor: default;
  }

  .form-field-passive.kind-signature {
    border: 1px dashed rgba(124, 58, 237, 0.55);
    background: rgba(124, 58, 237, 0.06);
  }

  .passive-signature {
    max-width: 100%;
    padding: 0 0.25em;
    color: #5b21b6;
    font: inherit;
    font-style: italic;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
</style>
