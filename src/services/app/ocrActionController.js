import {
  imageOcrIdentityKey,
  isSameDocumentContext,
  normalizeImageTransform,
} from "./pageTextSource.js";

/** Coordinates guarded Apple Vision OCR for PDF pages and standalone images with stale-result rejection. */
export function createOcrActionController({
  getContext,
  runOcr,
  runImageOcr = null,
  guard,
  featureContext,
  reportUnavailable,
  onToast,
  present,
}) {
  let requestSequence = 0;

  async function run() {
    try {
      return await guard("macos_vision_ocr", featureContext, execute);
    } catch (error) { if (!reportUnavailable(error)) throw error; }
  }

  async function execute() {
    const context = getContext();
    const isPdfTarget = Boolean(context.isPdf && context.sessionId && context.pageIndex >= 0);
    const isImageTarget = Boolean(!context.isPdf && context.imagePath);
    if (!isPdfTarget && !isImageTarget) {
      onToast("OCR için açık bir PDF sayfası veya görsel gerekir.");
      return;
    }

    const sequence = ++requestSequence;
    const { viewer } = context;

    if (isPdfTarget) {
      const { sessionId, contentGeneration, pageIndex, displayPageIndex } = context;
      onToast("Apple Vision OCR çalıştırılıyor...");
      try {
        const text = await runOcr(sessionId, contentGeneration, pageIndex, featureContext);
        if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
        const normalized = typeof text === "string" ? text.trim() : "";
        viewer.documentTextContext = normalized;
        viewer.documentTextPageIndex = pageIndex;
        viewer.documentTextImageKey = "";
        onToast(normalized ? "OCR tamamlandı! Metin taptaze tanındı." : "OCR tamamlandı: metin bulunamadı.");
        present(displayPageIndex, normalized, { isPdf: true, fileName: context.fileName });
      } catch (error) {
        if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
        console.error("OCR hatası:", error);
        onToast("OCR yürütülemedi: " + (error?.message ?? error));
      }
      return;
    }

    if (typeof runImageOcr !== "function") {
      onToast("Bağımsız görseller için OCR bu ortamda yapılandırılmamış.");
      return;
    }

    const { imagePath } = context;
    const transform = normalizeImageTransform(context);
    const imageKey = imageOcrIdentityKey(context);
    onToast("Apple Vision OCR çalıştırılıyor...");
    try {
      const text = await runImageOcr(imagePath, transform, featureContext);
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      const normalized = typeof text === "string" ? text.trim() : "";
      viewer.documentTextContext = normalized;
      viewer.documentTextPageIndex = -1;
      viewer.documentTextImageKey = normalized ? imageKey : "";
      onToast(normalized ? "Görsel OCR tamamlandı!" : "Görsel OCR tamamlandı: metin bulunamadı.");
      present(null, normalized, { isPdf: false, fileName: context.fileName });
    } catch (error) {
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      if (reportUnavailable?.(error)) return;
      console.error("Görsel OCR hatası:", error);
      onToast("OCR yürütülemedi: " + (error?.message ?? error));
    }
  }

  return Object.freeze({ run });
}
