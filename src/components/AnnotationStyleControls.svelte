<script>
  import Settings2Icon from "@lucide/svelte/icons/settings-2";
  import * as Popover from "$lib/components/ui/popover";
  import { Slider } from "$lib/components/ui/slider";
  import { buttonVariants } from "$lib/components/ui/button";
  import { cn } from "$lib/utils";
  import {
    ARROW_STYLE_OPTIONS,
    STANDARD_STAMP_OPTIONS,
  } from "../stores/annotationState.svelte.js";

  let {
    isPdf = true,
    annotation,
    ui,
    runnable = true,
    colorPalette = [],
  } = $props();

  const FONT_SIZES = [8, 10, 12, 14, 16, 18, 24, 36, 48, 72];
  const opacityPercent = $derived(Math.round((annotation.opacity ?? 1) * 100));
  const hasFill = $derived(typeof annotation.fillColor === "string" && annotation.fillColor.length === 7);
</script>

{#if isPdf && annotation.activeTool === "arrow"}
  <select
    class="h-7 rounded-md border bg-background px-2 text-xs text-foreground"
    aria-label="Ok ucu stili"
    disabled={!runnable}
    value={annotation.arrowStyle ?? "ClosedArrow"}
    onchange={(event) => {
      annotation.arrowStyle = event.currentTarget.value;
    }}
  >
    {#each ARROW_STYLE_OPTIONS as option (option.value)}
      <option value={option.value}>{option.label}</option>
    {/each}
  </select>
{/if}

{#if isPdf && annotation.activeTool === "freetext"}
  <select
    class="h-7 rounded-md border bg-background px-2 text-xs tabular-nums text-foreground"
    aria-label="Yazı boyutu"
    disabled={!runnable}
    value={String(annotation.fontSize ?? 12)}
    onchange={(event) => {
      const parsed = Number(event.currentTarget.value);
      if (Number.isFinite(parsed)) annotation.fontSize = Math.min(72, Math.max(6, parsed));
    }}
  >
    {#each FONT_SIZES as size (size)}
      <option value={String(size)}>{size} pt</option>
    {/each}
  </select>
{/if}

{#if isPdf && annotation.activeTool === "stamp"}
  <select
    class="h-7 rounded-md border bg-background px-2 text-xs text-foreground"
    aria-label="Damga türü"
    disabled={!runnable}
    value={annotation.stampName ?? "Approved"}
    onchange={(event) => {
      annotation.stampName = event.currentTarget.value;
    }}
  >
    {#each STANDARD_STAMP_OPTIONS as stamp (stamp.value)}
      <option value={stamp.value}>{stamp.label}</option>
    {/each}
  </select>
{/if}

<label
  class={cn("relative size-6 cursor-pointer rounded-full border border-black/10 shadow-xs dark:border-white/15", !runnable && "pointer-events-none opacity-50")}
  style:background-color={annotation.activeColor}
  title="Açıklama rengi"
>
  <input
    type="color"
    class="sr-only"
    aria-label="Açıklama rengi"
    value={annotation.activeColor}
    oninput={(event) => {
      annotation.activeColor = event.currentTarget.value;
    }}
    disabled={!runnable}
  />
</label>

<Popover.Root bind:open={() => ui.settingsPopover && runnable, (open) => (ui.settingsPopover = open)}>
  <Popover.Trigger
    class={cn(buttonVariants({ variant: "ghost", size: "icon-sm" }), "text-foreground/75 hover:text-foreground")}
    aria-label="Çizim ayarları"
    disabled={!runnable}
  >
    <Settings2Icon />
  </Popover.Trigger>
  <Popover.Content align="start" class="w-64 space-y-3">
    <div class="space-y-1.5">
      <p class="text-xs font-medium text-muted-foreground">Kalem rengi</p>
      <div class="flex flex-wrap gap-2">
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
      <Slider
        type="single"
        min={1}
        max={24}
        step={1}
        value={annotation.strokeSize}
        onValueChange={(value) => {
          annotation.strokeSize = Number(value);
        }}
        aria-label="Kalem kalınlığı"
      />
    </div>

    {#if isPdf}
      <div class="space-y-1.5">
        <div class="flex items-center justify-between text-xs font-medium text-muted-foreground">
          <span>Dolgu rengi</span>
          {#if hasFill}
            <button
              type="button"
              class="text-[11px] text-primary hover:underline"
              onclick={() => (annotation.fillColor = "")}
            >
              Temizle
            </button>
          {/if}
        </div>
        <div class="flex items-center gap-2">
          <input
            type="color"
            class="h-6 w-8 cursor-pointer rounded border border-border bg-transparent p-0"
            aria-label="Dolgu rengi"
            value={hasFill ? annotation.fillColor : "#ffffff"}
            oninput={(event) => {
              annotation.fillColor = event.currentTarget.value;
            }}
          />
          <span class="text-xs text-muted-foreground">
            {hasFill ? annotation.fillColor : "Dolgusuz (şeffaf)"}
          </span>
        </div>
      </div>

      <div class="space-y-1.5">
        <p class="flex justify-between text-xs font-medium text-muted-foreground">
          Opaklık <span class="tabular-nums">{opacityPercent}%</span>
        </p>
        <Slider
          type="single"
          min={5}
          max={100}
          step={5}
          value={opacityPercent}
          onValueChange={(value) => {
            annotation.opacity = Math.min(1, Math.max(0.05, Number(value) / 100));
          }}
          aria-label="Opaklık"
        />
      </div>

      <div class="space-y-1.5">
        <label class="block text-xs font-medium text-muted-foreground" for="annot-author-input">
          Yazar (isteğe bağlı)
        </label>
        <input
          id="annot-author-input"
          type="text"
          class="h-7 w-full rounded-md border bg-background px-2 text-xs text-foreground"
          aria-label="Açıklama yazarı"
          placeholder="Adınız"
          maxlength="255"
          value={annotation.author ?? ""}
          oninput={(event) => {
            annotation.author = event.currentTarget.value;
          }}
        />
      </div>
    {/if}
  </Popover.Content>
</Popover.Root>
