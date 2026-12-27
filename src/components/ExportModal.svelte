<script>
  import AppDialog from "./AppDialog.svelte";
  import { Button } from "$lib/components/ui/button";
  import { Input } from "$lib/components/ui/input";
  import { Label } from "$lib/components/ui/label";
  import { ask, open, save } from "@tauri-apps/plugin-dialog";
  import {
    exportSessionDocument,
    exportSessionEmbeddedImages,
    exportSessionPagesAsImages,
    exportSessionTextToFile,
    printSessionPdf,
  } from "../services/backend/index.js";
  import {
    PRINT_LABEL_BOUNDS,
    computeLabelCellSizePoints,
  } from "../services/backend/contracts.js";
  import { exportErrorMessage } from "../services/app/exportErrorMessage.js";
  import {
    outputConflictMessage,
    publishWithOverwriteConfirmation,
  } from "../services/app/outputConflict.js";
  import { parsePageRanges, toPhysicalPages } from "../utils/pageRanges.js";
  import { notifyPluginExportCompleted } from "../services/app/pluginHookDispatcher.js";

  let {
    sessionId = "",
    contentGeneration = 0,
    maxPages = 1,
    // Display order (viewer.pageOrder); typed numbers are display positions.
    pageOrder = null,
    onclose,
    onsuccess,
  } = $props();
  
  let pageRange = $state("");
  let exportType = $state("image"); // "image", "text", "document", "print"
  
  // Image options: render whole pages, or save the images embedded in them as they are.
  let imgSource = $state("pages"); // "pages" | "embedded"
  let imgFormat = $state("png");
  let imgDpi = $state(300);
  
  // Text options
  let txtFormat = $state("markdown");

  // Document options: Word, PowerPoint, HTML, RTF or Markdown, written by the job worker. Each
  // key is also the file extension. Unlike the Text tab's Markdown (page text as it is), this one
  // keeps headings, bold/italic and tables.
  const DOCUMENT_FORMATS = {
    docx: { label: "Word (.docx)", filter: "Word" },
    pptx: { label: "PowerPoint (.pptx)", filter: "PowerPoint" },
    html: { label: "Web sayfası (.html)", filter: "HTML" },
    rtf: { label: "Zengin metin (.rtf)", filter: "RTF" },
    md: { label: "Markdown, başlık ve tablolarla (.md)", filter: "Markdown" },
  };
  let docFormat = $state("docx");
  
  // Print layout (print_layout in Rust): "as_is" sends the pages unchanged.
  const MM_PER_INCH = 25.4;
  const PT_PER_INCH = 72;
  const mmToPoints = (mm) => (mm * PT_PER_INCH) / MM_PER_INCH;
  const pointsToMm = (pt) => (pt * MM_PER_INCH) / PT_PER_INCH;
  const parseNumericInput = (raw) =>
    raw === "" || raw === null || raw === undefined ? Number.NaN : Number(raw);

  const PRINT_PAPERS = [
    { value: "A4", label: "A4" },
    { value: "A3", label: "A3" },
    { value: "A5", label: "A5" },
    { value: "A6", label: "A6" },
    { value: "US Letter", label: "US Letter" },
    { value: "US Legal", label: "US Legal" },
    { value: "4 x 6 in label (101.6 x 152.4 mm)", label: "4 × 6 inç etiket (101,6 × 152,4 mm)" },
    { value: "US #10 Envelope (4.125 x 9.5 in)", label: "US #10 Zarf (4,125 × 9,5 inç)" },
  ];
  const PRINT_MODES = {
    as_is: "Olduğu gibi",
    fit: "Kağıda sığdır",
    actual: "Gerçek boyut",
    shrink: "Büyük sayfaları küçült",
    multiple: "Tabakaya birden çok sayfa",
    booklet: "Kitapçık",
    poster: "Poster",
    labels: "Etiket düzeni",
  };
  const PRINT_DUPLEX_OPTIONS = [
    { value: "off", label: "Tek yüz" },
    { value: "long_edge", label: "Çift yüz (uzun kenar)" },
    { value: "short_edge", label: "Çift yüz (kısa kenar)" },
  ];
  const LABEL_PRESETS = {
    a4_2x7: {
      label: "A4 — 2×7 (14 etiket · 99,1 × 38,1 mm)",
      paper: "A4",
      orientation: "portrait",
      columns: 2,
      rows: 7,
      marginTopMm: 15.15,
      marginBottomMm: 15.15,
      marginLeftMm: 4.65,
      marginRightMm: 4.65,
      horizontalGapMm: 2.5,
      verticalGapMm: 0,
    },
    a4_3x7: {
      label: "A4 — 3×7 (21 etiket · 63,5 × 38,1 mm)",
      paper: "A4",
      orientation: "portrait",
      columns: 3,
      rows: 7,
      marginTopMm: 15.15,
      marginBottomMm: 15.15,
      marginLeftMm: 7.25,
      marginRightMm: 7.25,
      horizontalGapMm: 2.5,
      verticalGapMm: 0,
    },
    a4_3x8: {
      label: "A4 — 3×8 (24 etiket · 70 × 37 mm)",
      paper: "A4",
      orientation: "portrait",
      columns: 3,
      rows: 8,
      marginTopMm: 0.5,
      marginBottomMm: 0.5,
      marginLeftMm: 0,
      marginRightMm: 0,
      horizontalGapMm: 0,
      verticalGapMm: 0,
    },
    letter_3x10: {
      label: "US Letter — 3×10 (30 etiket · 66,7 × 25,4 mm)",
      paper: "US Letter",
      orientation: "portrait",
      columns: 3,
      rows: 10,
      marginTopMm: 12.7,
      marginBottomMm: 12.7,
      marginLeftMm: 4.76,
      marginRightMm: 4.76,
      horizontalGapMm: 3.18,
      verticalGapMm: 0,
    },
    shipping_4x6: {
      label: "4 × 6 inç kargo etiketi (1×1)",
      paper: "4 x 6 in label (101.6 x 152.4 mm)",
      orientation: "portrait",
      columns: 1,
      rows: 1,
      marginTopMm: 0,
      marginBottomMm: 0,
      marginLeftMm: 0,
      marginRightMm: 0,
      horizontalGapMm: 0,
      verticalGapMm: 0,
    },
  };

  let printMode = $state("as_is");
  let printPaper = $state("A4");
  let printOrientation = $state("auto");
  let printDuplex = $state("off");
  let perSheet = $state(2);
  let sheetOrder = $state("horizontal");
  let sheetBorder = $state(false);
  let bookletSides = $state("both");
  let bookletRightBinding = $state(false);
  let posterPercent = $state(200);
  let posterOverlapMm = $state(10);
  let posterCutMarks = $state(true);

  let labelPreset = $state("a4_2x7");
  let labelColumns = $state(2);
  let labelRows = $state(7);
  let labelMarginTopMm = $state(15.15);
  let labelMarginBottomMm = $state(15.15);
  let labelMarginLeftMm = $state(4.65);
  let labelMarginRightMm = $state(4.65);
  let labelHorizontalGapMm = $state(2.5);
  let labelVerticalGapMm = $state(0);
  let labelOrder = $state("horizontal");
  let labelFill = $state("per_page");
  let labelStartPosition = $state(1);
  let labelBorder = $state(false);
  let labelAutoRotate = $state(true);

  function applyLabelPreset(presetId) {
    labelPreset = presetId;
    const preset = LABEL_PRESETS[presetId];
    if (!preset) return;
    printPaper = preset.paper;
    printOrientation = preset.orientation;
    labelColumns = preset.columns;
    labelRows = preset.rows;
    labelMarginTopMm = preset.marginTopMm;
    labelMarginBottomMm = preset.marginBottomMm;
    labelMarginLeftMm = preset.marginLeftMm;
    labelMarginRightMm = preset.marginRightMm;
    labelHorizontalGapMm = preset.horizontalGapMm;
    labelVerticalGapMm = preset.verticalGapMm;
    const maxStart = preset.columns * preset.rows;
    if (!Number.isInteger(Number(labelStartPosition)) || Number(labelStartPosition) > maxStart || Number(labelStartPosition) < 1) {
      labelStartPosition = 1;
    }
  }

  function markCustomLabelPreset() {
    if (printMode === "labels") {
      labelPreset = "custom";
    }
  }

  function evaluateLabelLayout(pageCount) {
    const columns = parseNumericInput(labelColumns);
    const rows = parseNumericInput(labelRows);
    if (!Number.isInteger(columns) || columns < PRINT_LABEL_BOUNDS.minColumns || columns > PRINT_LABEL_BOUNDS.maxColumns) {
      return { ok: false, error: `Sütun sayısı ${PRINT_LABEL_BOUNDS.minColumns} ile ${PRINT_LABEL_BOUNDS.maxColumns} arasında tam sayı olmalıdır.` };
    }
    if (!Number.isInteger(rows) || rows < PRINT_LABEL_BOUNDS.minRows || rows > PRINT_LABEL_BOUNDS.maxRows) {
      return { ok: false, error: `Satır sayısı ${PRINT_LABEL_BOUNDS.minRows} ile ${PRINT_LABEL_BOUNDS.maxRows} arasında tam sayı olmalıdır.` };
    }
    const cellsPerSheet = columns * rows;
    if (cellsPerSheet > PRINT_LABEL_BOUNDS.maxCellsPerSheet) {
      return { ok: false, error: `Tabaka başına etiket sayısı en fazla ${PRINT_LABEL_BOUNDS.maxCellsPerSheet} olabilir (${columns}×${rows} = ${cellsPerSheet}).` };
    }

    const marginTopMm = parseNumericInput(labelMarginTopMm);
    const marginBottomMm = parseNumericInput(labelMarginBottomMm);
    const marginLeftMm = parseNumericInput(labelMarginLeftMm);
    const marginRightMm = parseNumericInput(labelMarginRightMm);
    const horizontalGapMm = parseNumericInput(labelHorizontalGapMm);
    const verticalGapMm = parseNumericInput(labelVerticalGapMm);
    const measurements = [
      marginTopMm,
      marginBottomMm,
      marginLeftMm,
      marginRightMm,
      horizontalGapMm,
      verticalGapMm,
    ];
    if (measurements.some((value) => !Number.isFinite(value) || value < 0)) {
      return { ok: false, error: "Kenar boşlukları ve etiket aralıkları 0 veya daha büyük olmalıdır." };
    }

    const startPosition = parseNumericInput(labelStartPosition);
    if (!Number.isInteger(startPosition) || startPosition < 1 || startPosition > cellsPerSheet) {
      return { ok: false, error: `Başlangıç konumu 1 ile ${cellsPerSheet} arasında tam sayı olmalıdır.` };
    }

    const mode = {
      kind: "labels",
      columns,
      rows,
      marginTopPoints: mmToPoints(marginTopMm),
      marginBottomPoints: mmToPoints(marginBottomMm),
      marginLeftPoints: mmToPoints(marginLeftMm),
      marginRightPoints: mmToPoints(marginRightMm),
      horizontalGapPoints: mmToPoints(horizontalGapMm),
      verticalGapPoints: mmToPoints(verticalGapMm),
      order: labelOrder,
      fill: labelFill,
      startPosition,
      border: labelBorder,
      autoRotate: labelAutoRotate,
    };

    const cell = computeLabelCellSizePoints(printPaper, printOrientation, mode);
    if (!cell || cell.cellW < PRINT_LABEL_BOUNDS.minCellPoints || cell.cellH < PRINT_LABEL_BOUNDS.minCellPoints) {
      return {
        ok: false,
        error: "Her etiket en az 4,2 mm (12 pt) genişlik ve yüksekliğe sahip olmalıdır; kenar boşluğu, aralık veya ızgarayı küçültün.",
      };
    }

    const effectivePages = Math.max(1, pageCount);
    const firstSheetCapacity = cellsPerSheet - (startPosition - 1);
    const sheetCount =
      labelFill === "repeat_sheet"
        ? effectivePages
        : effectivePages <= firstSheetCapacity
          ? 1
          : 1 + Math.ceil((effectivePages - firstSheetCapacity) / cellsPerSheet);
    if (sheetCount > PRINT_LABEL_BOUNDS.maxSheets) {
      return { ok: false, error: `Yazdırma tabaka sayısı sınırı (${PRINT_LABEL_BOUNDS.maxSheets}) aşıldı.` };
    }

    return {
      ok: true,
      mode,
      cellsPerSheet,
      cellWidthMm: pointsToMm(cell.cellW),
      cellHeightMm: pointsToMm(cell.cellH),
      sheetCount,
    };
  }

  let selectedPageCountForPreview = $derived.by(() => {
    const selection = selectPages();
    return selection.ok && selection.pages.length > 0 ? selection.pages.length : maxPages;
  });

  let labelFeedback = $derived.by(() => {
    if (printMode !== "labels") return null;
    return evaluateLabelLayout(selectedPageCountForPreview);
  });

  let labelMaxStartPosition = $derived.by(() => {
    const c = parseNumericInput(labelColumns);
    const r = parseNumericInput(labelRows);
    if (!Number.isInteger(c) || !Number.isInteger(r) || c < 1 || r < 1) {
      return PRINT_LABEL_BOUNDS.maxCellsPerSheet;
    }
    return Math.min(c * r, PRINT_LABEL_BOUNDS.maxCellsPerSheet);
  });

  function formatMm(mm) {
    return mm.toFixed(1).replace(".", ",");
  }

  function printLayout(selectedPageCount = maxPages) {
    if (printMode === "as_is") return null;
    if (printMode === "labels") {
      const evaluated = evaluateLabelLayout(selectedPageCount);
      if (!evaluated.ok) return null;
      return {
        paper: printPaper,
        orientation: printOrientation,
        mode: evaluated.mode,
      };
    }
    const mode = { kind: printMode };
    if (printMode === "multiple") Object.assign(mode, { perSheet: Number(perSheet), order: sheetOrder, border: sheetBorder });
    if (printMode === "booklet") Object.assign(mode, { sides: bookletSides, rightBinding: bookletRightBinding });
    if (printMode === "poster") {
      Object.assign(mode, { percent: Number(posterPercent), overlapPoints: mmToPoints(Number(posterOverlapMm)), cutMarks: posterCutMarks });
    }
    const layout = {
      paper: printPaper,
      orientation: printMode === "booklet" ? "auto" : printOrientation,
      mode,
    };
    if (printMode !== "booklet" && printDuplex !== "off") {
      layout.duplex = printDuplex;
    }
    return layout;
  }

  let isExporting = $state(false);
  let errorMsg = $state("");

  // Empty input means every page; anything else must parse cleanly or nothing is exported.
  function selectPages() {
      if (!pageRange.trim()) {
          return { ok: true, pages: Array.from({ length: maxPages }, (_, i) => i) };
      }
      return parsePageRanges(pageRange, maxPages, { mode: "pages" });
  }

  async function handleExport() {
      errorMsg = "";
      const selection = selectPages();
      if (!selection.ok) {
          errorMsg = selection.error;
          return;
      }
      // The backend addresses physical PDF pages.
      const selectedPages = toPhysicalPages(selection.pages, pageOrder);
      if (selectedPages.length === 0) {
          errorMsg = "Belgede dışa aktarılacak sayfa yok.";
          return;
      }
      
      isExporting = true;
      
      try {
          if (exportType === "image") {
              const outputDir = await open({
                  directory: true,
                  title: "Görsellerin Kaydedileceği Klasörü Seçin"
              });
              
              if (outputDir) {
                  const result = await publishWithOverwriteConfirmation(
                    (overwrite) =>
                      imgSource === "embedded"
                        ? exportSessionEmbeddedImages(sessionId, contentGeneration, selectedPages, outputDir, overwrite)
                        : exportSessionPagesAsImages(
                            sessionId,
                            contentGeneration,
                            selectedPages,
                            outputDir,
                            imgFormat,
                            imgDpi,
                            overwrite,
                          ),
                    (names) =>
                      ask(outputConflictMessage(names), {
                        title: "Dosyalar Zaten Var",
                        kind: "warning",
                        okLabel: "Üzerine Yaz",
                        cancelLabel: "İptal",
                      }),
                  );
                  if (result.status === "declined") {
                      errorMsg = "Dışa aktarma iptal edildi; mevcut dosyalara dokunulmadı.";
                      return;
                  }
                  notifyPluginExportCompleted(imgSource === "embedded" ? "png" : imgFormat, selectedPages.length);
                  onsuccess?.("Görseller başarıyla dışa aktarıldı!");
                  onclose?.();
              }
          } else if (exportType === "text") {
              const savePath = await save({
                  title: "Metin Olarak Kaydet",
                  defaultPath: `disa_aktarim.${txtFormat === "markdown" ? "md" : "txt"}`,
                  filters: [{ name: "Text File", extensions: ["txt", "md"] }]
              });
              
              if (savePath) {
                  await exportSessionTextToFile(
                    sessionId,
                    contentGeneration,
                    selectedPages,
                    txtFormat,
                    savePath,
                  );
                  notifyPluginExportCompleted(txtFormat === "markdown" ? "md" : "txt", selectedPages.length);
                  onsuccess?.("Metin başarıyla dışa aktarıldı!");
                  onclose?.();
              }
          } else if (exportType === "document") {
              const { filter } = DOCUMENT_FORMATS[docFormat];
              const savePath = await save({
                  title: "Belge Olarak Kaydet",
                  defaultPath: `disa_aktarim.${docFormat}`,
                  filters: [{ name: filter, extensions: [docFormat] }]
              });

              if (savePath) {
                  await exportSessionDocument(
                    sessionId,
                    contentGeneration,
                    selectedPages,
                    docFormat,
                    savePath,
                  );
                  notifyPluginExportCompleted(docFormat, selectedPages.length);
                  onsuccess?.("Belge başarıyla dışa aktarıldı!");
                  onclose?.();
              }
          } else if (exportType === "print") {
              if (printMode === "labels") {
                  const evaluated = evaluateLabelLayout(selectedPages.length);
                  if (!evaluated.ok) {
                      errorMsg = evaluated.error;
                      return;
                  }
              } else if (printMode === "poster") {
                  const pct = parseNumericInput(posterPercent);
                  const overlap = parseNumericInput(posterOverlapMm);
                  if (!Number.isFinite(pct) || pct <= 0 || !Number.isFinite(overlap) || overlap < 0) {
                      errorMsg = "Poster ölçeği 0'dan büyük, bindirme payı 0 veya daha büyük olmalıdır.";
                      return;
                  }
              }
              const ranges = pageRange.trim() ? selectedPages : null;
              await printSessionPdf(sessionId, contentGeneration, ranges, printLayout(selectedPages.length));
              onsuccess?.("Yazdırma işlemi başlatıldı!");
              onclose?.();
          }
      } catch (err) {
          errorMsg = exportErrorMessage(err);
      } finally {
          isExporting = false;
      }
  }
</script>

<AppDialog title="Dışa Aktar (Export)" dismissible={!isExporting} onclose={() => onclose?.()}>
  <div class="grid gap-4">
    {#if errorMsg}
      <div class="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" role="alert">{errorMsg}</div>
    {/if}

    <div class="grid gap-1.5">
      <Label for="export-page-range" class="text-xs text-muted-foreground">Sayfa Aralığı (Tümü için boş bırakın)</Label>
      <Input id="export-page-range" type="text" bind:value={pageRange} placeholder="Örn: 1-5, 8, 11-13" />
      <small class="text-xs text-muted-foreground">Toplam Sayfa: {maxPages}</small>
    </div>

    <div class="grid grid-cols-4 gap-0.5 rounded-md bg-black/5 p-0.5 dark:bg-white/10" role="group" aria-label="Dışa aktarma türü">
      <button type="button" class="rounded-[5px] py-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-xs" aria-pressed={exportType === 'print'} onclick={() => exportType = 'print'}>Yazdır</button>
      <button type="button" class="rounded-[5px] py-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-xs" aria-pressed={exportType === 'image'} onclick={() => exportType = 'image'}>Resim (Görsel)</button>
      <button type="button" class="rounded-[5px] py-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-xs" aria-pressed={exportType === 'text'} onclick={() => exportType = 'text'}>Metin (StExt)</button>
      <button type="button" class="rounded-[5px] py-1 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground aria-pressed:bg-background aria-pressed:text-foreground aria-pressed:shadow-xs" aria-pressed={exportType === 'document'} onclick={() => exportType = 'document'}>Belge</button>
    </div>

    {#if exportType === 'image'}
      <div class="grid gap-1.5">
        <Label for="export-image-source" class="text-xs text-muted-foreground">Ne aktarılsın?</Label>
        <select id="export-image-source" bind:value={imgSource} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
          <option value="pages">Sayfaların görüntüsü</option>
          <option value="embedded">Sayfalardaki gömülü görseller (PNG, özgün çözünürlük)</option>
        </select>
      </div>
      {#if imgSource === 'pages'}
      <div class="grid grid-cols-2 gap-3">
        <div class="grid gap-1.5">
          <Label for="export-image-format" class="text-xs text-muted-foreground">Format</Label>
          <select id="export-image-format" bind:value={imgFormat} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
            <option value="png">PNG (Yüksek Kalite)</option>
            <option value="jpeg">JPEG (Daha Küçük Boyut)</option>
          </select>
        </div>
        <div class="grid gap-1.5">
          <Label for="export-image-dpi" class="text-xs text-muted-foreground">Çözünürlük (DPI)</Label>
          <select id="export-image-dpi" bind:value={imgDpi} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
            <option value={150}>150 DPI (Standart Okuma)</option>
            <option value={300}>300 DPI (Baskı Kalitesi)</option>
            <option value={600}>600 DPI (Yüksek Detay)</option>
          </select>
        </div>
      </div>
      {:else}
      <p class="text-xs text-muted-foreground">Her görsel belgede saklandığı çözünürlükte bir kez kaydedilir; maske ve kırpma uygulanmaz.</p>
      {/if}
    {:else if exportType === 'text'}
      <div class="grid gap-1.5">
        <Label for="export-text-format" class="text-xs text-muted-foreground">Metin Formatı</Label>
        <select id="export-text-format" bind:value={txtFormat} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
          <option value="markdown">Markdown (.md)</option>
          <option value="txt">Düz Metin (.txt)</option>
        </select>
      </div>
    {:else if exportType === 'document'}
      <div class="grid gap-1.5">
        <Label for="export-document-format" class="text-xs text-muted-foreground">Belge Formatı</Label>
        <select id="export-document-format" bind:value={docFormat} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
          {#each Object.entries(DOCUMENT_FORMATS) as [value, { label }] (value)}
            <option {value}>{label}</option>
          {/each}
        </select>
        <small class="text-xs text-muted-foreground">Metin, başlıklar, tablolar ve görseller düzenlenebilir olarak aktarılır; sayfa düzeni birebir korunmaz. Taranmış sayfalar yalnız görsel olarak çıkar.{docFormat === "md" ? " Markdown görselleri içermez." : ""}</small>
      </div>
    {:else}
      <div class="grid gap-3">
        <div class="grid gap-1.5">
          <Label for="print-mode" class="text-xs text-muted-foreground">Sayfa Düzeni</Label>
          <select
            id="print-mode"
            bind:value={printMode}
            onchange={(event) => {
              if (event.currentTarget.value === "labels" && labelPreset !== "custom") {
                applyLabelPreset(labelPreset);
              }
            }}
            class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
          >
            {#each Object.entries(PRINT_MODES) as [value, label] (value)}
              <option {value}>{label}</option>
            {/each}
          </select>
        </div>
        {#if printMode !== "as_is"}
          <div class="grid grid-cols-2 gap-3">
            <div class="grid gap-1.5">
              <Label for="print-paper" class="text-xs text-muted-foreground">Kağıt</Label>
              <select
                id="print-paper"
                bind:value={printPaper}
                onchange={markCustomLabelPreset}
                class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
              >
                {#each PRINT_PAPERS as paper (paper.value)}<option value={paper.value}>{paper.label}</option>{/each}
              </select>
            </div>
            {#if printMode !== "booklet"}
              <div class="grid gap-1.5">
                <Label for="print-orientation" class="text-xs text-muted-foreground">Yön</Label>
                <select
                  id="print-orientation"
                  bind:value={printOrientation}
                  onchange={markCustomLabelPreset}
                  class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
                >
                  <option value="auto">{printMode === "labels" ? "Otomatik (Dikey)" : "Otomatik"}</option>
                  <option value="portrait">Dikey</option>
                  <option value="landscape">Yatay</option>
                </select>
              </div>
            {/if}
          </div>
          {#if printMode !== "booklet" && printMode !== "labels"}
            <div class="grid gap-1.5">
              <Label for="print-duplex" class="text-xs text-muted-foreground">Çift yüz</Label>
              <select id="print-duplex" bind:value={printDuplex} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
                {#each PRINT_DUPLEX_OPTIONS as opt (opt.value)}<option value={opt.value}>{opt.label}</option>{/each}
              </select>
            </div>
          {/if}
        {/if}
        {#if printMode === "multiple"}
          <div class="grid grid-cols-2 gap-3">
            <div class="grid gap-1.5">
              <Label for="print-per-sheet" class="text-xs text-muted-foreground">Tabaka başına sayfa</Label>
              <select id="print-per-sheet" bind:value={perSheet} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
                {#each [2, 4, 6, 9, 16] as count (count)}<option value={count}>{count}</option>{/each}
              </select>
            </div>
            <div class="grid gap-1.5">
              <Label for="print-order" class="text-xs text-muted-foreground">Sayfa sırası</Label>
              <select id="print-order" bind:value={sheetOrder} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
                <option value="horizontal">Yatay</option>
                <option value="horizontal_reversed">Yatay (ters)</option>
                <option value="vertical">Dikey</option>
                <option value="vertical_reversed">Dikey (ters)</option>
                <option value="cut_stack">Kes ve diz</option>
              </select>
            </div>
          </div>
          <label class="flex items-center gap-2 text-xs"><input type="checkbox" bind:checked={sheetBorder} /> Sayfa kenarlığı çiz</label>
        {:else if printMode === "booklet"}
          <div class="grid grid-cols-2 gap-3">
            <div class="grid gap-1.5">
              <Label for="print-booklet-sides" class="text-xs text-muted-foreground">Yüzler</Label>
              <select id="print-booklet-sides" bind:value={bookletSides} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
                <option value="both">İki yüz</option>
                <option value="front">Yalnız ön yüz</option>
                <option value="back">Yalnız arka yüz</option>
              </select>
            </div>
            <div class="grid gap-1.5">
              <Label for="print-booklet-binding" class="text-xs text-muted-foreground">Ciltleme</Label>
              <select id="print-booklet-binding" bind:value={bookletRightBinding} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
                <option value={false}>Sol</option>
                <option value={true}>Sağ</option>
              </select>
            </div>
          </div>
          <small class="text-xs text-muted-foreground">İki yüz seçiliyken macOS, Linux ve Windows'ta kısa kenardan çift taraflı yazdırma istenir.</small>
        {:else if printMode === "poster"}
          <div class="grid grid-cols-2 gap-3">
            <div class="grid gap-1.5">
              <Label for="print-poster-percent" class="text-xs text-muted-foreground">Ölçek (%)</Label>
              <Input id="print-poster-percent" type="number" min="10" max="1000" bind:value={posterPercent} />
            </div>
            <div class="grid gap-1.5">
              <Label for="print-poster-overlap" class="text-xs text-muted-foreground">Bindirme (mm)</Label>
              <Input id="print-poster-overlap" type="number" min="0" max="50" bind:value={posterOverlapMm} />
            </div>
          </div>
          <label class="flex items-center gap-2 text-xs"><input type="checkbox" bind:checked={posterCutMarks} /> Kesim işaretleri</label>
        {:else if printMode === "labels"}
          <div class="grid gap-3">
            <div class="grid gap-1.5">
              <Label for="print-label-preset" class="text-xs text-muted-foreground">Etiket Şablonu</Label>
              <select
                id="print-label-preset"
                value={labelPreset}
                onchange={(event) => applyLabelPreset(event.currentTarget.value)}
                class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50"
              >
                {#each Object.entries(LABEL_PRESETS) as [id, preset] (id)}
                  <option value={id}>{preset.label}</option>
                {/each}
                <option value="custom">Özel düzen</option>
              </select>
            </div>

            <div class="grid grid-cols-2 gap-3">
              <div class="grid gap-1.5">
                <Label for="print-label-columns" class="text-xs text-muted-foreground">Sütun (1–20)</Label>
                <Input
                  id="print-label-columns"
                  type="number"
                  min={PRINT_LABEL_BOUNDS.minColumns}
                  max={PRINT_LABEL_BOUNDS.maxColumns}
                  step="1"
                  bind:value={labelColumns}
                  oninput={markCustomLabelPreset}
                />
              </div>
              <div class="grid gap-1.5">
                <Label for="print-label-rows" class="text-xs text-muted-foreground">Satır (1–40)</Label>
                <Input
                  id="print-label-rows"
                  type="number"
                  min={PRINT_LABEL_BOUNDS.minRows}
                  max={PRINT_LABEL_BOUNDS.maxRows}
                  step="1"
                  bind:value={labelRows}
                  oninput={markCustomLabelPreset}
                />
              </div>
            </div>

            <div class="grid grid-cols-4 gap-2">
              <div class="grid gap-1.5">
                <Label for="print-label-margin-top" class="text-xs text-muted-foreground">Üst (mm)</Label>
                <Input id="print-label-margin-top" type="number" min="0" step="0.1" bind:value={labelMarginTopMm} oninput={markCustomLabelPreset} />
              </div>
              <div class="grid gap-1.5">
                <Label for="print-label-margin-bottom" class="text-xs text-muted-foreground">Alt (mm)</Label>
                <Input id="print-label-margin-bottom" type="number" min="0" step="0.1" bind:value={labelMarginBottomMm} oninput={markCustomLabelPreset} />
              </div>
              <div class="grid gap-1.5">
                <Label for="print-label-margin-left" class="text-xs text-muted-foreground">Sol (mm)</Label>
                <Input id="print-label-margin-left" type="number" min="0" step="0.1" bind:value={labelMarginLeftMm} oninput={markCustomLabelPreset} />
              </div>
              <div class="grid gap-1.5">
                <Label for="print-label-margin-right" class="text-xs text-muted-foreground">Sağ (mm)</Label>
                <Input id="print-label-margin-right" type="number" min="0" step="0.1" bind:value={labelMarginRightMm} oninput={markCustomLabelPreset} />
              </div>
            </div>

            <div class="grid grid-cols-2 gap-3">
              <div class="grid gap-1.5">
                <Label for="print-label-gap-h" class="text-xs text-muted-foreground">Yatay aralık (mm)</Label>
                <Input id="print-label-gap-h" type="number" min="0" step="0.1" bind:value={labelHorizontalGapMm} oninput={markCustomLabelPreset} />
              </div>
              <div class="grid gap-1.5">
                <Label for="print-label-gap-v" class="text-xs text-muted-foreground">Dikey aralık (mm)</Label>
                <Input id="print-label-gap-v" type="number" min="0" step="0.1" bind:value={labelVerticalGapMm} oninput={markCustomLabelPreset} />
              </div>
            </div>

            <div class="grid grid-cols-2 gap-3">
              <div class="grid gap-1.5">
                <Label for="print-label-fill" class="text-xs text-muted-foreground">Doldurma modu</Label>
                <select id="print-label-fill" bind:value={labelFill} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
                  <option value="per_page">Sıralı (her sayfaya bir etiket)</option>
                  <option value="repeat_sheet">Tabakaya tekrarla (aynı sayfa)</option>
                </select>
              </div>
              <div class="grid gap-1.5">
                <Label for="print-label-order" class="text-xs text-muted-foreground">Etiket sırası</Label>
                <select id="print-label-order" bind:value={labelOrder} class="h-9 w-full rounded-md border border-input bg-background px-2.5 text-sm outline-none focus-visible:ring-3 focus-visible:ring-ring/50">
                  <option value="horizontal">Yatay</option>
                  <option value="horizontal_reversed">Yatay (ters)</option>
                  <option value="vertical">Dikey</option>
                  <option value="vertical_reversed">Dikey (ters)</option>
                </select>
              </div>
            </div>

            <div class="grid grid-cols-2 items-end gap-3">
              <div class="grid gap-1.5">
                <Label for="print-label-start" class="text-xs text-muted-foreground">Başlangıç konumu (1–{labelMaxStartPosition})</Label>
                <Input
                  id="print-label-start"
                  type="number"
                  min="1"
                  max={labelMaxStartPosition}
                  step="1"
                  bind:value={labelStartPosition}
                />
              </div>
              <div class="flex flex-col gap-1.5 pb-1">
                <label class="flex items-center gap-2 text-xs"><input type="checkbox" bind:checked={labelBorder} /> Etiket kenarlığı çiz</label>
                <label class="flex items-center gap-2 text-xs"><input type="checkbox" bind:checked={labelAutoRotate} /> Etikete sığdırmak için döndür</label>
              </div>
            </div>

            {#if labelFeedback}
              {#if labelFeedback.ok}
                <div class="rounded-md bg-muted/60 px-3 py-2 text-xs text-muted-foreground" data-testid="label-layout-summary">
                  Etiket boyutu: {formatMm(labelFeedback.cellWidthMm)} × {formatMm(labelFeedback.cellHeightMm)} mm · Tabakada {labelFeedback.cellsPerSheet} etiket · Tahmini {labelFeedback.sheetCount} tabaka{Number(labelStartPosition) > 1 ? ` · İlk tabakada ${labelStartPosition}. konumdan başlar` : ""}
                </div>
              {:else}
                <div class="rounded-md bg-destructive/10 px-3 py-2 text-xs text-destructive" data-testid="label-layout-error">
                  {labelFeedback.error}
                </div>
              {/if}
            {/if}
            <small class="text-xs text-muted-foreground">Etiket düzeni tek yüzlü yazdırılır; otomatik yön kağıdı dikey tutar.</small>
          </div>
        {/if}
        <p class="text-center text-xs text-muted-foreground">Belge doğrudan işletim sisteminin varsayılan yazdırma kuyruğuna gönderilecektir.{printMode !== "as_is" ? " Seçili kağıt boyutu ve çift yüz ayarı yazıcı sürücüsüne iletilir." : ""}</p>
      </div>
    {/if}
  </div>

  {#snippet footer()}
    <Button variant="outline" size="sm" disabled={isExporting} onclick={() => onclose?.()}>İptal</Button>
    <Button size="sm" disabled={isExporting} onclick={handleExport}>
      {isExporting ? 'İşleniyor...' : (exportType === 'print' ? 'Yazdır' : 'Dışa Aktar')}
    </Button>
  {/snippet}
</AppDialog>
