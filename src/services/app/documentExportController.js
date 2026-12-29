import { parsePageRanges, toPhysicalPages } from "../../utils/pageRanges.js";
import { exportErrorMessage } from "./exportErrorMessage.js";

/** Coordinates output-file dialogs, native exports, and stale session-result protection. */
export function createDocumentExportController({
  getContext, saveFile, requestInput, exportPage, extractPages, convertImage, onToast, onError,
  // Plugin on_export_complete (fire-and-forget): (format, pageCount) after a written output.
  onExportComplete = () => {},
}) {
  function isCurrent(context) {
    const current = getContext();
    return current.sessionId === context.sessionId && current.contentGeneration === context.contentGeneration && current.imagePath === context.imagePath;
  }

  function baseName(fileName) {
    const index = fileName.lastIndexOf(".");
    return index > 0 ? fileName.substring(0, index) : fileName;
  }

  function normalizePageImageFormat(savePath) {
    const fileName = String(savePath).split(/[\\/]/).pop() ?? "";
    const dotIndex = fileName.lastIndexOf(".");
    if (dotIndex <= 0 || dotIndex === fileName.length - 1) return "png";
    const extension = fileName.slice(dotIndex + 1).toLowerCase();
    if (extension === "jpg" || extension === "jpeg") return "jpeg";
    if (extension === "png") return "png";
    throw new Error(`Desteklenmeyen görsel formatı: .${extension}. Yalnızca PNG ve JPEG desteklenir.`);
  }

  async function exportCurrentPageImage() {
    const context = getContext();
    if (!context.sessionId || context.pageIndex < 0) return;
    const pageNumber = context.displayPageIndex + 1;
    try {
      const savePath = await saveFile({
        title: `Sayfa ${pageNumber} Görsel (PNG / JPEG) Olarak Aktar`,
        defaultPath: `${baseName(context.fileName)}_sayfa_${pageNumber}.png`,
        filters: [
          { name: "PNG Görsel (*.png)", extensions: ["png"] },
          { name: "JPEG Görsel (*.jpg, *.jpeg)", extensions: ["jpg", "jpeg"] },
        ],
      });
      if (!savePath) return;
      const format = normalizePageImageFormat(savePath);
      await exportPage(context.sessionId, context.contentGeneration, context.pageIndex, savePath, format);
      onExportComplete(format, 1);
      if (isCurrent(context)) onToast(`Sayfa ${pageNumber} ${format.toUpperCase()} olarak aktarıldı!`);
    } catch (error) {
      console.error("Dışa aktarma hatası:", error);
      onToast("Dışa aktarma hatası: " + error.toString());
    }
  }

  async function exportPdfStructure() {
    const context = getContext();
    if (!context.isPdf) return exportImage();
    if (!context.sessionId) return;
    try {
      const savePath = await saveFile({
        title: "Düzenlenen PDF Belgesini Dışa Aktar", defaultPath: `${baseName(context.fileName)}_düzenlendi.pdf`,
        filters: [{ name: "PDF Belgesi (*.pdf)", extensions: ["pdf"] }],
      });
      if (!savePath) return;
      await extractPages(context.sessionId, context.contentGeneration, context.pageOrder, savePath);
      onExportComplete("pdf", context.pageOrder.length);
      if (isCurrent(context)) onToast("Yeni PDF belgesi başarıyla dışa aktarıldı!");
    } catch (error) {
      console.error("Dışa aktarma hatası:", error);
      if (isCurrent(context)) onError("Dışa aktarma başarısız: " + exportErrorMessage(error));
    }
  }

  async function exportImage() {
    const context = getContext();
    if (!context.imagePath) return;
    try {
      const savePath = await saveFile({
        title: "Farklı Kaydet ve Format Dönüştür", defaultPath: `${baseName(context.fileName)}_dönüştürüldü`,
        filters: [{ name: "WebP Görsel (*.webp)", extensions: ["webp"] }, { name: "PNG Görsel (*.png)", extensions: ["png"] }, { name: "JPEG Görsel (*.jpg)", extensions: ["jpg"] }, { name: "PDF Belgesi (*.pdf)", extensions: ["pdf"] }],
      });
      if (!savePath) return;
      const extension = savePath.split(".").pop()?.toLowerCase() || "png";
      await convertImage(context.imagePath, savePath, extension, context.rotation, context.flipH, context.flipV);
      onExportComplete(extension, 1);
      if (isCurrent(context)) onToast(`Dosya başarıyla ${extension.toUpperCase()} formatında kaydedildi!`);
    } catch (error) {
      console.error("Dönüştürme hatası:", error);
      if (isCurrent(context)) onError("Dönüştürme başarısız: " + error.toString());
    }
  }

  async function splitPdf() {
    const input = await requestInput({ title: "Sayfaları Dışa Aktar", label: "Sayfa numaraları", placeholder: "Örn: 1, 2, 5 veya 1-3" });
    if (!input) return;
    const context = getContext();
    if (!context.sessionId) return;
    // Typed order is the output order; the user types page numbers as displayed and
    // the backend extracts physical pages.
    const parsed = parsePageRanges(input, context.pageOrder.length, { mode: "sequence" });
    if (!parsed.ok) { onToast(parsed.error); return; }
    const pageIndices = toPhysicalPages(parsed.pages, context.pageOrder);
    try {
      const savePath = await saveFile({
        title: "Bölünen Sayfaları Yeni PDF Olarak Kaydet", defaultPath: `${baseName(context.fileName)}_Bölünmüş.pdf`,
        filters: [{ name: "PDF Belgesi (*.pdf)", extensions: ["pdf"] }],
      });
      if (!savePath) return;
      await extractPages(context.sessionId, context.contentGeneration, pageIndices, savePath);
      onExportComplete("pdf", pageIndices.length);
      if (isCurrent(context)) onToast(`${pageIndices.length} sayfa yeni PDF belgesine bölündü!`);
    } catch (error) {
      console.error("Bölme hatası:", error);
      if (isCurrent(context)) onError("Sayfa bölme başarısız: " + exportErrorMessage(error));
    }
  }

  return Object.freeze({ exportCurrentPageImage, exportPdfStructure, exportImage, splitPdf });
}
