<script>
  import ArrowDownIcon from "@lucide/svelte/icons/arrow-down";
  import ArrowUpIcon from "@lucide/svelte/icons/arrow-up";
  import CopyIcon from "@lucide/svelte/icons/copy";
  import ListOrderedIcon from "@lucide/svelte/icons/list-ordered";
  import SlidersHorizontalIcon from "@lucide/svelte/icons/sliders-horizontal";
  import Trash2Icon from "@lucide/svelte/icons/trash-2";
  import { Input } from "$lib/components/ui/input";
  import { Checkbox } from "$lib/components/ui/checkbox";
  import * as Popover from "$lib/components/ui/popover";
  import * as Tabs from "$lib/components/ui/tabs";
  import { Button, buttonVariants } from "$lib/components/ui/button";
  import { Textarea } from "$lib/components/ui/textarea";
  import { cn } from "$lib/utils";
  import {
    computeAlignmentMoveOps,
    resolveDuplicateTargetPages,
  } from "../utils/formAlignment.js";

  // Seçili form alanının özellikleri ve sayfa/çoklu seçim araçları (form-authoring-plan.md, Faz B & C).
  // Kompakt araç çubuğunda taşmayı önlemek için özellikler (Genel / Görünüm sekmeleri),
  // sayfalara çoğaltma, hizalama/dağıtma ve sekme sırası açılır panellerde sunulur.
  let {
    design,
    pageCount = 0,
    pageOrder = [],
    currentPageIndex = 0,
  } = $props();

  const DATE_FORMAT_PRESETS = Object.freeze([
    { value: "", label: "Yok" },
    { value: "dd.mm.yyyy", label: "dd.mm.yyyy" },
    { value: "dd/mm/yyyy", label: "dd/mm/yyyy" },
    { value: "mm/dd/yyyy", label: "mm/dd/yyyy" },
    { value: "yyyy-mm-dd", label: "yyyy-mm-dd" },
    { value: "dd-mmm-yyyy", label: "dd-mmm-yyyy" },
    { value: "mmmm d, yyyy", label: "mmmm d, yyyy" },
    { value: "dd.mm.yyyy HH:MM", label: "dd.mm.yyyy HH:MM" },
    { value: "__custom__", label: "Özel…" },
  ]);
  const PRESET_DATE_VALUES = new Set(
    DATE_FORMAT_PRESETS.filter((item) => item.value !== "__custom__").map((item) => item.value),
  );
  const DATE_FORMAT_PATTERN = /^[A-Za-z0-9 ./:,-]{1,64}$/;

  const BORDER_STYLES = Object.freeze([
    { value: "solid", label: "Düz" },
    { value: "dashed", label: "Kesikli" },
    { value: "beveled", label: "Eğimli" },
    { value: "inset", label: "Girintili" },
    { value: "underline", label: "Altı çizili" },
  ]);

  const FONT_FAMILIES = Object.freeze([
    { value: "Helv", label: "Helvetica" },
    { value: "TiRo", label: "Times" },
    { value: "Cour", label: "Courier" },
  ]);

  const TAB_ORDER_OPTIONS = Object.freeze([
    { value: "", label: "Belirtilmemiş" },
    { value: "R", label: "Satır (R)" },
    { value: "C", label: "Sütun (C)" },
    { value: "S", label: "Yapı (S)" },
    { value: "A", label: "Açıklama (A)" },
    { value: "W", label: "Widget (W)" },
  ]);

  const ALIGN_ACTIONS = Object.freeze([
    { id: "left", label: "Sola" },
    { id: "center-h", label: "Yatay orta" },
    { id: "right", label: "Sağa" },
    { id: "top", label: "Üste" },
    { id: "center-v", label: "Dikey orta" },
    { id: "bottom", label: "Alta" },
  ]);

  const DISTRIBUTE_ACTIONS = Object.freeze([
    { id: "distribute-h", label: "Yatay dağıt" },
    { id: "distribute-v", label: "Dikey dağıt" },
  ]);

  const SIZE_ACTIONS = Object.freeze([
    { id: "same-width", label: "Aynı genişlik" },
    { id: "same-height", label: "Aynı yükseklik" },
    { id: "same-size", label: "Aynı boyut" },
  ]);

  const selection = $derived(design.selection);
  const selectedWidgets = $derived(
    selection ? (selection.widgets ?? (selection.widget ? [selection.widget] : [])) : [],
  );
  const selectedCount = $derived(selectedWidgets.length);
  const widget = $derived(selectedCount === 1 ? selection.widget : null);
  const isText = $derived(widget?.kind === "Text");
  const isChoice = $derived(widget?.kind === "ComboBox" || widget?.kind === "ListBox");
  const isRadio = $derived(widget?.kind === "RadioButton");
  const isPushButton = $derived(widget?.kind === "PushButton");
  const isSignature = $derived(widget?.kind === "Signature");
  const activePage = $derived(design.activePage ?? null);
  const canDuplicate = $derived(selectedCount === 1 && pageCount > 1);

  // Panel durumları
  let propsOpen = $state(false);
  let activeTab = $state("general");
  let duplicateOpen = $state(false);
  let alignOpen = $state(false);
  let tabOrderOpen = $state(false);

  // Genel sekme alanları
  let name = $state("");
  let tooltip = $state("");
  let maxLen = $state("");
  let optionsText = $state("");
  let caption = $state("");
  let datePreset = $state("");
  let customDateFormat = $state("");
  let dateFormatError = $state("");

  // Görünüm sekme alanları
  let borderColor = $state("#808080");
  let borderTransparent = $state(false);
  let fillColor = $state("#FFFFFF");
  let fillTransparent = $state(false);
  let borderWidth = $state("1");
  let borderStyle = $state("solid");
  let fontFamily = $state("Helv");
  let fontSizeAuto = $state(false);
  let fontSize = $state("12");
  let textColor = $state("#000000");

  // Çoğaltma paneli alanları
  let dupScope = $state("all");
  let dupRange = $state("");
  let dupNaming = $state("unique");

  const dupResolution = $derived.by(() => {
    if (!selection || !canDuplicate) return { ok: false, error: "" };
    return resolveDuplicateTargetPages(dupScope, {
      currentPageIndex: selection.pageIndex,
      pageCount,
      pageOrder,
      rangeText: dupRange,
    });
  });

  $effect(() => {
    if (Number.isInteger(currentPageIndex) && currentPageIndex >= 0) {
      design.setActivePageIndex?.(currentPageIndex);
    }
  });

  $effect(() => {
    const current = widget;
    name = current ? partialName(current.field_name) : "";
    tooltip = current?.tooltip ?? "";
    maxLen = current?.max_len != null ? String(current.max_len) : "";
    optionsText = current?.options?.map((option) => option.label).join("\n") ?? "";
    caption = current?.caption ?? "";

    const fmt = current?.date_format ?? "";
    dateFormatError = "";
    if (PRESET_DATE_VALUES.has(fmt)) {
      datePreset = fmt;
      customDateFormat = "";
    } else {
      datePreset = "__custom__";
      customDateFormat = fmt;
    }

    const app = current?.appearance;
    borderTransparent = app ? !app.border_color : false;
    borderColor = normalizeHex(app?.border_color, "#808080");
    fillTransparent = app ? !app.fill_color : false;
    fillColor = normalizeHex(app?.fill_color, "#FFFFFF");
    borderWidth = app?.border_width != null ? String(app.border_width) : "1";
    borderStyle = app?.border_style ?? "solid";
    fontFamily = app?.font_family ?? "Helv";
    const size = app?.font_size;
    fontSizeAuto = size === 0;
    fontSize = size && size > 0 ? String(size) : "12";
    textColor = normalizeHex(app?.text_color, "#000000");

    if (current?.kind === "Signature") {
      dupNaming = "unique";
    }
  });

  function partialName(fullName) {
    const dot = fullName.lastIndexOf(".");
    return dot >= 0 ? fullName.slice(dot + 1) : fullName;
  }

  function normalizeHex(value, fallback) {
    return typeof value === "string" && /^#[0-9A-Fa-f]{6}$/.test(value)
      ? value.toUpperCase()
      : fallback;
  }

  function onEnter(event, commit) {
    if (event.key === "Enter") {
      event.preventDefault();
      commit();
    }
  }

  // ── Genel sekme kaydetme yardımcıları ──

  function commitName() {
    const next = name.trim();
    if (!widget || !next || next === partialName(widget.field_name)) {
      name = widget ? partialName(widget.field_name) : "";
      return;
    }
    void design.updateSelected({ name: next });
  }

  function commitTooltip() {
    if (!widget) return;
    const original = widget.tooltip ?? "";
    if (tooltip === original) return;
    void design.updateSelected({ tooltip });
  }

  function commitMaxLen() {
    if (!widget || maxLen === "") return;
    const value = Number(maxLen);
    if (!Number.isInteger(value) || value < 0) return;
    if (widget.max_len != null && value === widget.max_len) return;
    void design.updateSelected({ maxLen: value });
  }

  function commitCaption() {
    if (!widget || !isPushButton) return;
    const original = widget.caption ?? "";
    if (caption === original) return;
    void design.updateSelected({ caption });
  }

  function handleDatePresetChange(next) {
    datePreset = next;
    dateFormatError = "";
    if (next === "__custom__") return;
    if (!widget || next === (widget.date_format ?? "")) return;
    void design.updateSelected({ dateFormat: next });
  }

  function commitCustomDateFormat() {
    if (!widget) return;
    const trimmed = customDateFormat.trim();
    if (!trimmed) {
      dateFormatError = "";
      if ((widget.date_format ?? "") !== "") {
        void design.updateSelected({ dateFormat: "" });
      }
      return;
    }
    if (!DATE_FORMAT_PATTERN.test(trimmed)) {
      dateFormatError = "Yalnız ASCII tarih biçimi karakterleri (ör. dd.mm.yyyy) kullanılabilir.";
      return;
    }
    dateFormatError = "";
    if (trimmed === (widget.date_format ?? "")) return;
    void design.updateSelected({ dateFormat: trimmed });
  }

  function commitOptions() {
    const options = optionsText
      .split("\n")
      .map((line) => line.trim())
      .filter(Boolean);
    if (!widget || options.length === 0) return;
    void design.updateSelected({ options });
  }

  // ── Görünüm sekme kaydetme yardımcıları ──

  function updateAppearance(patch) {
    if (!widget) return;
    void design.updateSelected({ appearance: patch });
  }

  function commitBorderTransparent(checked) {
    borderTransparent = checked === true;
    updateAppearance({ borderColor: borderTransparent ? "" : borderColor.toUpperCase() });
  }

  function commitBorderColor(value) {
    const hex = normalizeHex(value, "#808080");
    borderColor = hex;
    borderTransparent = false;
    updateAppearance({ borderColor: hex });
  }

  function commitFillTransparent(checked) {
    fillTransparent = checked === true;
    updateAppearance({ fillColor: fillTransparent ? "" : fillColor.toUpperCase() });
  }

  function commitFillColor(value) {
    const hex = normalizeHex(value, "#FFFFFF");
    fillColor = hex;
    fillTransparent = false;
    updateAppearance({ fillColor: hex });
  }

  function commitBorderWidth() {
    if (!widget || borderWidth === "") return;
    const value = Number(borderWidth);
    if (!Number.isFinite(value) || value < 0 || value > 12) return;
    if (widget.appearance?.border_width === value) return;
    updateAppearance({ borderWidth: value });
  }

  function commitBorderStyle(value) {
    borderStyle = value;
    updateAppearance({ borderStyle: value });
  }

  function commitFontFamily(value) {
    fontFamily = value;
    updateAppearance({ fontFamily: value });
  }

  function commitFontSizeAuto(checked) {
    fontSizeAuto = checked === true;
    if (fontSizeAuto) {
      updateAppearance({ fontSize: 0 });
    } else {
      const value = Number(fontSize);
      const next = Number.isFinite(value) && value >= 4 && value <= 72 ? value : 12;
      fontSize = String(next);
      updateAppearance({ fontSize: next });
    }
  }

  function commitFontSize() {
    if (!widget || fontSizeAuto || fontSize === "") return;
    const value = Number(fontSize);
    if (!Number.isFinite(value) || value < 4 || value > 72) return;
    if (widget.appearance?.font_size === value) return;
    updateAppearance({ fontSize: value });
  }

  function commitTextColor(value) {
    const hex = normalizeHex(value, "#000000");
    textColor = hex;
    updateAppearance({ textColor: hex });
  }

  // ── Çoğaltma, Hizalama ve Sekme Sırası yardımcıları ──

  async function submitDuplicate() {
    if (!dupResolution.ok || !widget) return;
    const naming = isSignature ? "unique" : dupNaming;
    const snapshot = await design.duplicateSelected(dupResolution.pages, naming);
    if (snapshot) duplicateOpen = false;
  }

  function applyAlignment(action) {
    if (!selection || selectedWidgets.length < 2) return;
    const ops = computeAlignmentMoveOps(
      selection.pageIndex,
      selectedWidgets,
      action,
      selection.widget?.annot_index ?? null,
    );
    if (ops.length === 0) return;
    void design.moveMany(ops);
  }

  function handleTabOrderChange(value) {
    if (!activePage) return;
    void design.setPageTabOrder(activePage, value || null);
  }

  function moveWidgetOrder(index, delta) {
    if (!activePage) return;
    const list = activePage.widgets ?? [];
    const targetIndex = index + delta;
    if (targetIndex < 0 || targetIndex >= list.length) return;
    const indices = list.map((item) => item.annot_index);
    [indices[index], indices[targetIndex]] = [indices[targetIndex], indices[index]];
    void design.reorderPageWidgets(activePage, indices);
  }
</script>

<div class="flex min-w-0 items-center gap-1.5 text-xs" role="group" aria-label="Form alanı özellikleri">
  {#if widget}
    <Popover.Root bind:open={propsOpen}>
      <Popover.Trigger
        class={cn(buttonVariants({ variant: "outline", size: "sm" }), "h-7 max-w-44 gap-1.5 px-2 text-xs")}
        aria-label="Alan özellikleri"
        disabled={design.busy}
      >
        <SlidersHorizontalIcon class="size-3.5 shrink-0" />
        <span class="truncate">{partialName(widget.field_name)}</span>
      </Popover.Trigger>
      <Popover.Content align="start" class="w-80 space-y-3 p-3 text-xs">
        <Tabs.Root bind:value={activeTab}>
          <Tabs.List class="grid w-full grid-cols-2">
            <Tabs.Trigger value="general" class="text-xs">Genel</Tabs.Trigger>
            <Tabs.Trigger value="appearance" class="text-xs">Görünüm</Tabs.Trigger>
          </Tabs.List>

          <Tabs.Content value="general" class="space-y-2.5 pt-2">
            <div class="space-y-1">
              <label class="block text-muted-foreground" for="form-prop-name">
                {isRadio ? "Radio grup adı" : "Alan adı"}
              </label>
              <Input
                id="form-prop-name"
                class="h-7 text-xs"
                aria-label="Alan adı"
                title={isRadio ? "Radio grubunun adı" : "Alan adı"}
                bind:value={name}
                disabled={design.busy}
                onblur={commitName}
                onkeydown={(event) => onEnter(event, commitName)}
              />
            </div>

            <div class="space-y-1">
              <label class="block text-muted-foreground" for="form-prop-tooltip">İpucu</label>
              <Input
                id="form-prop-tooltip"
                class="h-7 text-xs"
                aria-label="İpucu"
                placeholder="Kullanıcıya gösterilecek açıklama"
                bind:value={tooltip}
                disabled={design.busy}
                onblur={commitTooltip}
                onkeydown={(event) => onEnter(event, commitTooltip)}
              />
            </div>

            <div class="flex flex-wrap gap-3 pt-0.5">
              <label class="flex items-center gap-1.5 whitespace-nowrap">
                <Checkbox
                  checked={widget.required}
                  disabled={design.busy}
                  aria-label="Zorunlu"
                  onCheckedChange={(checked) => void design.updateSelected({ required: checked === true })}
                />
                Zorunlu
              </label>
              <label class="flex items-center gap-1.5 whitespace-nowrap">
                <Checkbox
                  checked={widget.read_only}
                  disabled={design.busy}
                  aria-label="Salt okunur"
                  onCheckedChange={(checked) => void design.updateSelected({ readOnly: checked === true })}
                />
                Salt okunur
              </label>
              {#if isText}
                <label class="flex items-center gap-1.5 whitespace-nowrap">
                  <Checkbox
                    checked={widget.multiline}
                    disabled={design.busy}
                    aria-label="Çok satırlı"
                    onCheckedChange={(checked) => void design.updateSelected({ multiline: checked === true })}
                  />
                  Çok satırlı
                </label>
              {/if}
            </div>

            {#if isText}
              <div class="space-y-1">
                <label class="block text-muted-foreground" for="form-prop-maxlen">En fazla karakter</label>
                <Input
                  id="form-prop-maxlen"
                  class="h-7 text-xs"
                  type="number"
                  min="0"
                  aria-label="En fazla karakter"
                  placeholder="0 sınırı kaldırır"
                  title="En fazla karakter (0 sınırı kaldırır)"
                  bind:value={maxLen}
                  disabled={design.busy}
                  onblur={commitMaxLen}
                  onkeydown={(event) => onEnter(event, commitMaxLen)}
                />
              </div>

              <div class="space-y-1">
                <label class="block text-muted-foreground" for="form-prop-datefmt">Tarih biçimi</label>
                <select
                  id="form-prop-datefmt"
                  class="h-7 w-full rounded-md border border-input bg-background px-2 text-xs"
                  aria-label="Tarih biçimi"
                  value={datePreset}
                  disabled={design.busy}
                  onchange={(event) => handleDatePresetChange(event.currentTarget.value)}
                >
                  {#each DATE_FORMAT_PRESETS as preset (preset.value)}
                    <option value={preset.value}>{preset.label}</option>
                  {/each}
                </select>
                {#if datePreset === "__custom__"}
                  <Input
                    class="h-7 text-xs"
                    aria-label="Özel tarih biçimi"
                    placeholder="ör. dd.mm.yyyy"
                    bind:value={customDateFormat}
                    disabled={design.busy}
                    onblur={commitCustomDateFormat}
                    onkeydown={(event) => onEnter(event, commitCustomDateFormat)}
                  />
                {/if}
                {#if dateFormatError}
                  <p class="text-[11px] text-destructive">{dateFormatError}</p>
                {/if}
              </div>
            {/if}

            {#if isChoice}
              <div class="space-y-1.5">
                <label class="block text-muted-foreground" for="form-prop-options">Seçenekler (satır başına bir)</label>
                <Textarea
                  id="form-prop-options"
                  aria-label="Seçenekler"
                  rows={5}
                  bind:value={optionsText}
                  disabled={design.busy}
                />
                <Button size="sm" class="h-7 w-full text-xs" disabled={design.busy} onclick={commitOptions}>
                  Seçenekleri kaydet
                </Button>
              </div>
            {/if}

            {#if isPushButton}
              <div class="space-y-1">
                <label class="block text-muted-foreground" for="form-prop-caption">Düğme metni</label>
                <Input
                  id="form-prop-caption"
                  class="h-7 text-xs"
                  aria-label="Düğme metni"
                  placeholder="Düğme başlığı"
                  bind:value={caption}
                  disabled={design.busy}
                  onblur={commitCaption}
                  onkeydown={(event) => onEnter(event, commitCaption)}
                />
              </div>
            {/if}

            {#if isSignature}
              <p class="rounded bg-muted/60 px-2 py-1.5 text-[11px] text-muted-foreground">
                İmzasız dijital imza alanı yer tutucusu.
              </p>
            {/if}
          </Tabs.Content>

          <Tabs.Content value="appearance" class="space-y-2.5 pt-2">
            <div class="flex items-center justify-between gap-2">
              <span class="text-muted-foreground">Kenarlık rengi</span>
              <div class="flex items-center gap-2">
                <input
                  type="color"
                  class="h-6 w-8 cursor-pointer rounded border border-input bg-transparent p-0.5"
                  aria-label="Kenarlık rengi"
                  value={borderColor}
                  disabled={design.busy}
                  onchange={(event) => commitBorderColor(event.currentTarget.value)}
                />
                <label class="flex items-center gap-1 whitespace-nowrap">
                  <Checkbox
                    checked={borderTransparent}
                    disabled={design.busy}
                    aria-label="Kenarlık yok"
                    onCheckedChange={commitBorderTransparent}
                  />
                  Saydam
                </label>
              </div>
            </div>

            <div class="flex items-center justify-between gap-2">
              <span class="text-muted-foreground">Zemin rengi</span>
              <div class="flex items-center gap-2">
                <input
                  type="color"
                  class="h-6 w-8 cursor-pointer rounded border border-input bg-transparent p-0.5"
                  aria-label="Zemin rengi"
                  value={fillColor}
                  disabled={design.busy}
                  onchange={(event) => commitFillColor(event.currentTarget.value)}
                />
                <label class="flex items-center gap-1 whitespace-nowrap">
                  <Checkbox
                    checked={fillTransparent}
                    disabled={design.busy}
                    aria-label="Zemin yok"
                    onCheckedChange={commitFillTransparent}
                  />
                  Saydam
                </label>
              </div>
            </div>

            <div class="grid grid-cols-2 gap-2">
              <div class="space-y-1">
                <label class="block text-muted-foreground" for="form-app-bw">Kenarlık kalınlığı (pt)</label>
                <Input
                  id="form-app-bw"
                  class="h-7 text-xs"
                  type="number"
                  min="0"
                  max="12"
                  step="0.5"
                  aria-label="Kenarlık kalınlığı"
                  bind:value={borderWidth}
                  disabled={design.busy}
                  onblur={commitBorderWidth}
                  onkeydown={(event) => onEnter(event, commitBorderWidth)}
                />
              </div>

              <div class="space-y-1">
                <label class="block text-muted-foreground" for="form-app-bs">Kenarlık stili</label>
                <select
                  id="form-app-bs"
                  class="h-7 w-full rounded-md border border-input bg-background px-2 text-xs"
                  aria-label="Kenarlık stili"
                  value={borderStyle}
                  disabled={design.busy}
                  onchange={(event) => commitBorderStyle(event.currentTarget.value)}
                >
                  {#each BORDER_STYLES as item (item.value)}
                    <option value={item.value}>{item.label}</option>
                  {/each}
                </select>
              </div>
            </div>

            <div class="grid grid-cols-2 gap-2">
              <div class="space-y-1">
                <label class="block text-muted-foreground" for="form-app-font">Yazı tipi</label>
                <select
                  id="form-app-font"
                  class="h-7 w-full rounded-md border border-input bg-background px-2 text-xs"
                  aria-label="Yazı tipi"
                  value={fontFamily}
                  disabled={design.busy}
                  onchange={(event) => commitFontFamily(event.currentTarget.value)}
                >
                  {#each FONT_FAMILIES as item (item.value)}
                    <option value={item.value}>{item.label}</option>
                  {/each}
                </select>
              </div>

              <div class="space-y-1">
                <div class="flex items-center justify-between">
                  <label class="text-muted-foreground" for="form-app-fsize">Boyut (pt)</label>
                  <label class="flex items-center gap-1 text-[11px]">
                    <Checkbox
                      checked={fontSizeAuto}
                      disabled={design.busy}
                      aria-label="Otomatik yazı boyutu"
                      onCheckedChange={commitFontSizeAuto}
                    />
                    Oto
                  </label>
                </div>
                <Input
                  id="form-app-fsize"
                  class="h-7 text-xs"
                  type="number"
                  min="4"
                  max="72"
                  aria-label="Yazı boyutu"
                  bind:value={fontSize}
                  disabled={design.busy || fontSizeAuto}
                  onblur={commitFontSize}
                  onkeydown={(event) => onEnter(event, commitFontSize)}
                />
              </div>
            </div>

            <div class="flex items-center justify-between gap-2">
              <span class="text-muted-foreground">Metin rengi</span>
              <input
                type="color"
                class="h-6 w-8 cursor-pointer rounded border border-input bg-transparent p-0.5"
                aria-label="Metin rengi"
                value={textColor}
                disabled={design.busy}
                onchange={(event) => commitTextColor(event.currentTarget.value)}
              />
            </div>
          </Tabs.Content>
        </Tabs.Root>
      </Popover.Content>
    </Popover.Root>

    {#if canDuplicate}
      <Popover.Root bind:open={duplicateOpen}>
        <Popover.Trigger
          class={cn(buttonVariants({ variant: "outline", size: "sm" }), "h-7 gap-1 px-2 text-xs")}
          aria-label="Sayfalara çoğalt"
          disabled={design.busy}
        >
          <CopyIcon class="size-3.5" />
          Çoğalt
        </Popover.Trigger>
        <Popover.Content align="start" class="w-72 space-y-2.5 p-3 text-xs">
          <p class="font-medium">Alanı diğer sayfalara çoğalt</p>
          <div class="space-y-1">
            <label class="block text-muted-foreground" for="form-dup-scope">Hedef sayfalar</label>
            <select
              id="form-dup-scope"
              class="h-7 w-full rounded-md border border-input bg-background px-2 text-xs"
              aria-label="Çoğaltma kapsamı"
              bind:value={dupScope}
              disabled={design.busy}
            >
              <option value="all">Tüm sayfalar</option>
              <option value="odd">Tek sayfalar</option>
              <option value="even">Çift sayfalar</option>
              <option value="range">Özel aralık</option>
            </select>
          </div>

          {#if dupScope === "range"}
            <div class="space-y-1">
              <label class="block text-muted-foreground" for="form-dup-range">Sayfa aralığı (1-{pageCount})</label>
              <Input
                id="form-dup-range"
                class="h-7 text-xs"
                aria-label="Hedef sayfa aralığı"
                placeholder="ör. 2-5, 8"
                bind:value={dupRange}
                disabled={design.busy}
              />
            </div>
          {/if}

          <div class="space-y-1">
            <label class="block text-muted-foreground" for="form-dup-naming">Adlandırma</label>
            <select
              id="form-dup-naming"
              class="h-7 w-full rounded-md border border-input bg-background px-2 text-xs"
              aria-label="Çoğaltma adlandırması"
              value={isSignature ? "unique" : dupNaming}
              disabled={design.busy || isSignature}
              onchange={(event) => (dupNaming = event.currentTarget.value)}
            >
              <option value="unique">Benzersiz ad (bağımsız alanlar)</option>
              <option value="linked" disabled={isSignature}>Bağlı alan (ortak değer)</option>
            </select>
            {#if isSignature}
              <p class="text-[11px] text-muted-foreground">İmza alanları sayfalar arasında bağlanamaz.</p>
            {/if}
          </div>

          {#if dupResolution.ok}
            <p class="text-[11px] text-muted-foreground">{dupResolution.pages.length} hedef sayfaya çoğaltılacak.</p>
          {:else if dupResolution.error}
            <p class="text-[11px] text-destructive">{dupResolution.error}</p>
          {/if}

          <Button
            size="sm"
            class="h-7 w-full text-xs"
            disabled={design.busy || !dupResolution.ok}
            onclick={() => void submitDuplicate()}
          >
            Çoğalt
          </Button>
        </Popover.Content>
      </Popover.Root>
    {/if}

    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Alanı sil"
      title="Alanı sil (Delete)"
      disabled={design.busy}
      onclick={() => void design.deleteSelected()}
    >
      <Trash2Icon />
    </Button>
  {:else if selectedCount >= 2}
    <span class="rounded bg-muted px-1.5 py-0.5 text-[11px] font-medium whitespace-nowrap">
      {selectedCount} alan seçili
    </span>
    <Popover.Root bind:open={alignOpen}>
      <Popover.Trigger
        class={cn(buttonVariants({ variant: "outline", size: "sm" }), "h-7 px-2 text-xs")}
        aria-label="Hizala ve dağıt"
        disabled={design.busy}
      >
        Hizala / Dağıt
      </Popover.Trigger>
      <Popover.Content align="start" class="w-72 space-y-2.5 p-3 text-xs">
        <div class="space-y-1">
          <p class="text-muted-foreground">Hizala</p>
          <div class="grid grid-cols-3 gap-1">
            {#each ALIGN_ACTIONS as action (action.id)}
              <Button
                variant="outline"
                size="sm"
                class="h-7 px-2 text-[11px]"
                disabled={design.busy}
                onclick={() => applyAlignment(action.id)}
              >
                {action.label}
              </Button>
            {/each}
          </div>
        </div>

        <div class="space-y-1">
          <p class="text-muted-foreground">Dağıt (en az 3 alan)</p>
          <div class="grid grid-cols-2 gap-1">
            {#each DISTRIBUTE_ACTIONS as action (action.id)}
              <Button
                variant="outline"
                size="sm"
                class="h-7 px-2 text-[11px]"
                disabled={design.busy || selectedCount < 3}
                onclick={() => applyAlignment(action.id)}
              >
                {action.label}
              </Button>
            {/each}
          </div>
        </div>

        <div class="space-y-1">
          <p class="text-muted-foreground">Boyutu eşitle</p>
          <div class="grid grid-cols-3 gap-1">
            {#each SIZE_ACTIONS as action (action.id)}
              <Button
                variant="outline"
                size="sm"
                class="h-7 px-1.5 text-[11px]"
                disabled={design.busy}
                onclick={() => applyAlignment(action.id)}
              >
                {action.label}
              </Button>
            {/each}
          </div>
        </div>
      </Popover.Content>
    </Popover.Root>

    <Button
      variant="ghost"
      size="icon-sm"
      aria-label="Seçili alanları sil"
      title="Seçili alanları sil (Delete)"
      disabled={design.busy}
      onclick={() => void design.deleteSelected()}
    >
      <Trash2Icon />
    </Button>
  {/if}

  {#if activePage}
    <Popover.Root bind:open={tabOrderOpen}>
      <Popover.Trigger
        class={cn(buttonVariants({ variant: "outline", size: "sm" }), "h-7 gap-1 px-2 text-xs")}
        aria-label="Sekme sırası"
        disabled={design.busy}
      >
        <ListOrderedIcon class="size-3.5" />
        Sekme sırası
      </Popover.Trigger>
      <Popover.Content align="start" class="w-72 space-y-2.5 p-3 text-xs">
        <p class="font-medium">Sayfa {activePage.pageIndex + 1} sekme sırası</p>
        <div class="space-y-1">
          <label class="block text-muted-foreground" for="form-tab-order">Sayfa /Tabs düzeni</label>
          <select
            id="form-tab-order"
            class="h-7 w-full rounded-md border border-input bg-background px-2 text-xs"
            aria-label="Sayfa sekme sırası"
            value={activePage.tabOrder ?? ""}
            disabled={design.busy}
            onchange={(event) => handleTabOrderChange(event.currentTarget.value)}
          >
            {#each TAB_ORDER_OPTIONS as option (option.value)}
              <option value={option.value}>{option.label}</option>
            {/each}
          </select>
        </div>

        <div class="space-y-1">
          <p class="text-muted-foreground">Alan sırası</p>
          {#if (activePage.widgets ?? []).length === 0}
            <p class="text-[11px] text-muted-foreground">Bu sayfada form alanı yok.</p>
          {:else}
            <ul class="max-h-52 space-y-1 overflow-y-auto" aria-label="Sayfa alan sırası">
              {#each activePage.widgets as item, index (item.annot_index)}
                <li class="flex items-center justify-between gap-1 rounded border border-border px-2 py-1">
                  <span class="truncate">
                    <span class="mr-1 tabular-nums text-muted-foreground">{index + 1}.</span>
                    {item.field_name}
                  </span>
                  <div class="flex shrink-0 items-center gap-0.5">
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      class="size-6"
                      aria-label="{item.field_name} yukarı taşı"
                      disabled={design.busy || index === 0}
                      onclick={() => moveWidgetOrder(index, -1)}
                    >
                      <ArrowUpIcon class="size-3.5" />
                    </Button>
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      class="size-6"
                      aria-label="{item.field_name} aşağı taşı"
                      disabled={design.busy || index === activePage.widgets.length - 1}
                      onclick={() => moveWidgetOrder(index, 1)}
                    >
                      <ArrowDownIcon class="size-3.5" />
                    </Button>
                  </div>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      </Popover.Content>
    </Popover.Root>
  {/if}

  {#if design.busy}
    <span class="text-muted-foreground whitespace-nowrap">Kaydediliyor…</span>
  {:else if design.error}
    <span class="truncate text-destructive" title={design.error}>{design.error}</span>
  {/if}
</div>
