<script>
  import MousePointerIcon from "@lucide/svelte/icons/mouse-pointer-2";
  import HighlighterIcon from "@lucide/svelte/icons/highlighter";
  import UnderlineIcon from "@lucide/svelte/icons/underline";
  import TypeIcon from "@lucide/svelte/icons/type";
  import StrikethroughIcon from "@lucide/svelte/icons/strikethrough";
  import SplineIcon from "@lucide/svelte/icons/spline";
  import SquareIcon from "@lucide/svelte/icons/square";
  import CircleIcon from "@lucide/svelte/icons/circle";
  import PencilIcon from "@lucide/svelte/icons/pencil";
  import SquareMousePointerIcon from "@lucide/svelte/icons/square-mouse-pointer";
  import TextCursorInputIcon from "@lucide/svelte/icons/text-cursor-input";
  import CalendarIcon from "@lucide/svelte/icons/calendar";
  import SquareCheckIcon from "@lucide/svelte/icons/square-check";
  import CircleDotIcon from "@lucide/svelte/icons/circle-dot";
  import ChevronDownIcon from "@lucide/svelte/icons/chevron-down";
  import ListIcon from "@lucide/svelte/icons/list";
  import MousePointerClickIcon from "@lucide/svelte/icons/mouse-pointer-click";
  import PenToolIcon from "@lucide/svelte/icons/pen-tool";
  import WandSparklesIcon from "@lucide/svelte/icons/wand-sparkles";
  import RotateCcwIcon from "@lucide/svelte/icons/rotate-ccw";
  import LayersIcon from "@lucide/svelte/icons/layers";
  import FormFieldProperties from "./FormFieldProperties.svelte";
  import { isFormTool } from "../stores/formDesignState.svelte.js";
  import Settings2Icon from "@lucide/svelte/icons/settings-2";
  import * as Popover from "$lib/components/ui/popover";
  import * as ToggleGroup from "$lib/components/ui/toggle-group";
  import * as Tooltip from "$lib/components/ui/tooltip";
  import { Slider } from "$lib/components/ui/slider";
  import { buttonVariants } from "$lib/components/ui/button";
  import { cn } from "$lib/utils";
  import { badgeLabel } from "../services/app/toolbarMenu.js";

  let {
    isPdf = true,
    annotation,
    ui,
    featureUi,
    colorPalette,
    formDesign = null,
    formInfo = null,
    onDetectFormFields = null,
    onResetForm = null,
    onFlattenForm = null,
    pageCount = 0,
    pageOrder = [],
    currentPageIndex = 0,
  } = $props();

  const annotationState = $derived(featureUi("annotation"));
  const formAuthoringState = $derived(featureUi("form_authoring"));
  const formEditingState = $derived(featureUi("form_editing"));
  const formActionsDisabled = $derived(
    !formEditingState.runnable ||
      formInfo?.form_type === "XfaFull" ||
      formInfo?.form_type === "None",
  );
  const formActionsHint = $derived.by(() => {
    if (!formEditingState.runnable) return formEditingState.warning;
    if (formInfo?.form_type === "XfaFull") return "Dinamik XFA formları desteklenmez.";
    if (formInfo?.form_type === "None") return "Bu belgede etkileşimli form alanı yok.";
    return "";
  });
  const formTools = [
    { value: "form-select", label: "Alan seç ve taşı", icon: SquareMousePointerIcon },
    { value: "form-text", label: "Metin alanı ekle", icon: TextCursorInputIcon },
    { value: "form-date", label: "Tarih alanı ekle", icon: CalendarIcon },
    { value: "form-checkbox", label: "Onay kutusu ekle", icon: SquareCheckIcon },
    { value: "form-radio", label: "Radio düğmesi ekle", icon: CircleDotIcon },
    { value: "form-combo", label: "Açılır liste ekle", icon: ChevronDownIcon },
    { value: "form-list", label: "Liste kutusu ekle", icon: ListIcon },
    { value: "form-button", label: "Düğme ekle", icon: MousePointerClickIcon },
    { value: "form-signature", label: "İmza alanı ekle", icon: PenToolIcon },
  ];
  const tools = [
    { value: "pointer", label: "Seçim", icon: MousePointerIcon, gated: false, imageSupported: true },
    { value: "highlight", label: "Vurgula", icon: HighlighterIcon, gated: true, imageSupported: true },
    { value: "underline", label: "Altını çiz", icon: UnderlineIcon, gated: true, imageSupported: false },
    { value: "strikeout", label: "Üstünü çiz", icon: StrikethroughIcon, gated: true, imageSupported: false },
    { value: "squiggly", label: "Dalgalı altı çizili", icon: SplineIcon, gated: true, imageSupported: false },
    { value: "square", label: "Dikdörtgen", icon: SquareIcon, gated: true, imageSupported: true },
    { value: "circle", label: "Elips", icon: CircleIcon, gated: true, imageSupported: false },
    { value: "ink", label: "Serbest çizim", icon: PencilIcon, gated: true, imageSupported: true },
    { value: "text", label: "Metin notu", icon: TypeIcon, gated: true, imageSupported: true },
  ];
  const visibleTools = $derived(
    tools.filter((tool) => (!tool.gated || annotationState.visible) && (isPdf || tool.imageSupported)),
  );
</script>

<Tooltip.Provider delayDuration={600}>
  <div class="markup-toolbar flex h-10 shrink-0 items-center gap-2 border-b bg-toolbar px-3" role="toolbar" aria-label="İşaretleme araçları">
    <ToggleGroup.Root
      type="single"
      size="sm"
      spacing={1}
      bind:value={() => annotation.activeTool, (tool) => { if (tool) annotation.activeTool = tool; }}
    >
      {#each visibleTools as tool (tool.value)}
        {@const disabled = tool.gated && !annotationState.runnable}
        <Tooltip.Root>
          <Tooltip.Trigger>
            {#snippet child({ props })}
              <ToggleGroup.Item {...props} value={tool.value} aria-label={tool.label} {disabled} class="text-foreground/75 data-[state=on]:bg-accent data-[state=on]:text-foreground">
                <tool.icon />
              </ToggleGroup.Item>
            {/snippet}
          </Tooltip.Trigger>
          <Tooltip.Content side="bottom" sideOffset={6}>{tool.gated && annotationState.warning ? annotationState.warning : tool.label}</Tooltip.Content>
        </Tooltip.Root>
      {/each}
    </ToggleGroup.Root>

    {#if isPdf && formAuthoringState.visible && formDesign}
      <div class="h-5 w-px bg-border" aria-hidden="true"></div>
      <ToggleGroup.Root
        type="single"
        size="sm"
        spacing={1}
        aria-label="Form tasarım araçları"
        bind:value={() => (isFormTool(annotation.activeTool) ? annotation.activeTool : ""), (tool) => { annotation.activeTool = tool || "pointer"; }}
      >
        {#each formTools as tool (tool.value)}
          <Tooltip.Root>
            <Tooltip.Trigger>
              {#snippet child({ props })}
                <ToggleGroup.Item {...props} value={tool.value} aria-label={tool.label} disabled={!formAuthoringState.runnable} class="text-foreground/75 data-[state=on]:bg-accent data-[state=on]:text-foreground">
                  <tool.icon />
                </ToggleGroup.Item>
              {/snippet}
            </Tooltip.Trigger>
            <Tooltip.Content side="bottom" sideOffset={6}>{formAuthoringState.runnable ? tool.label : formAuthoringState.warning}</Tooltip.Content>
          </Tooltip.Root>
        {/each}
      </ToggleGroup.Root>
      {#if onDetectFormFields}
        <Tooltip.Root>
          <Tooltip.Trigger
            class={cn(buttonVariants({ variant: "ghost", size: "icon-sm" }), "text-foreground/75 hover:text-foreground")}
            aria-label="Alanları otomatik algıla"
            disabled={!formAuthoringState.runnable || formDesign.busy}
            onclick={() => onDetectFormFields()}
          >
            <WandSparklesIcon />
          </Tooltip.Trigger>
          <Tooltip.Content side="bottom" sideOffset={6}>{formAuthoringState.runnable ? "Alanları otomatik algıla" : formAuthoringState.warning}</Tooltip.Content>
        </Tooltip.Root>
      {/if}
      {#if isFormTool(annotation.activeTool)}
        <FormFieldProperties design={formDesign} {pageCount} {pageOrder} {currentPageIndex} />
      {/if}
    {/if}

    {#if isPdf && formEditingState.visible && (onResetForm || onFlattenForm)}
      <div class="h-5 w-px bg-border" aria-hidden="true"></div>
      {#if onResetForm}
        <Tooltip.Root>
          <Tooltip.Trigger
            class={cn(buttonVariants({ variant: "ghost", size: "icon-sm" }), "text-foreground/75 hover:text-foreground")}
            aria-label="Formu sıfırla"
            disabled={formActionsDisabled}
            onclick={() => onResetForm()}
          >
            <RotateCcwIcon />
          </Tooltip.Trigger>
          <Tooltip.Content side="bottom" sideOffset={6}>{formActionsHint || "Formu sıfırla"}</Tooltip.Content>
        </Tooltip.Root>
      {/if}
      {#if onFlattenForm}
        <Tooltip.Root>
          <Tooltip.Trigger
            class={cn(buttonVariants({ variant: "ghost", size: "icon-sm" }), "text-foreground/75 hover:text-foreground")}
            aria-label="Formu düzleştir"
            disabled={formActionsDisabled}
            onclick={() => onFlattenForm()}
          >
            <LayersIcon />
          </Tooltip.Trigger>
          <Tooltip.Content side="bottom" sideOffset={6}>{formActionsHint || "Formu düzleştir"}</Tooltip.Content>
        </Tooltip.Root>
      {/if}
    {/if}

    {#if annotationState.visible && !isFormTool(annotation.activeTool)}
      <div class="h-5 w-px bg-border" aria-hidden="true"></div>

      <label
        class={cn("relative size-6 cursor-pointer rounded-full border border-black/10 shadow-xs dark:border-white/15", !annotationState.runnable && "pointer-events-none opacity-50")}
        style:background-color={annotation.activeColor}
        title="Açıklama rengi"
      >
        <input type="color" class="sr-only" aria-label="Açıklama rengi" bind:value={annotation.activeColor} disabled={!annotationState.runnable} />
      </label>

      <Popover.Root bind:open={() => ui.settingsPopover && annotationState.runnable, (open) => (ui.settingsPopover = open)}>
        <Popover.Trigger
          class={cn(buttonVariants({ variant: "ghost", size: "icon-sm" }), "text-foreground/75 hover:text-foreground")}
          aria-label="Çizim ayarları"
          disabled={!annotationState.runnable}
        >
          <Settings2Icon />
        </Popover.Trigger>
        <Popover.Content align="start" class="w-56 space-y-3">
          <div class="space-y-1.5">
            <p class="text-xs font-medium text-muted-foreground">Kalem rengi</p>
            <div class="flex gap-2">
              {#each colorPalette as color (color)}
                <button
                  type="button"
                  class={cn("size-6 rounded-full border border-black/10 dark:border-white/15", annotation.strokeColor === color && "ring-2 ring-primary ring-offset-2 ring-offset-popover")}
                  style:background-color={color}
                  aria-label="Renk {color}"
                  aria-pressed={annotation.strokeColor === color}
                  onclick={() => (annotation.strokeColor = color)}
                ></button>
              {/each}
            </div>
          </div>
          <div class="space-y-1.5">
            <p class="flex justify-between text-xs font-medium text-muted-foreground">
              Kalınlık <span class="tabular-nums">{annotation.strokeSize} px</span>
            </p>
            <Slider type="single" min={1} max={16} step={1} bind:value={annotation.strokeSize} aria-label="Kalem kalınlığı" />
          </div>
        </Popover.Content>
      </Popover.Root>

      {#if annotationState.badge}
        <span class="rounded-sm bg-muted px-1.5 text-[10px] text-muted-foreground" title={annotationState.warning}>{badgeLabel(annotationState.badge)}</span>
      {/if}
    {/if}
  </div>
</Tooltip.Provider>
