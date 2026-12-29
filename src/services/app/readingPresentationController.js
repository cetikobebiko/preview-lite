import {
  imageOcrIdentityKey,
  isSameDocumentContext,
  readPageText,
} from "./pageTextSource.js";

/**
 * Coordinates Bionic Reading text preparation without becoming a reactive text owner.
 * Bionic Reading covers the current PDF page or standalone image and labels where the text came from.
 */
export function createReadingPresentationController({
  getContext,
  extractText,
  performOcr,
  performImageOcr = null,
  featureContext,
  reportUnavailable = () => false,
  onToast,
}) {
  let requestSequence = 0;

  async function openBionicReading() {
    const context = getContext();
    const { viewer, ui } = context;
    const isPdfTarget = Boolean(context.isPdf && context.sessionId && context.pageIndex >= 0);
    const isImageTarget = Boolean(!context.isPdf && context.imagePath);
    if (!isPdfTarget && !isImageTarget) {
      onToast("Biyonik okuma için açık bir PDF sayfası veya görsel gerekir.");
      return;
    }
    const sequence = ++requestSequence;
    onToast("Biyonik okuma metni hazırlanıyor...");
    try {
      const { text, method } = await readPageText(context, {
        extractText,
        performOcr,
        performImageOcr,
        featureContext,
      });
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      if (!isPdfTarget && text) {
        viewer.documentTextContext = text;
        viewer.documentTextPageIndex = -1;
        viewer.documentTextImageKey = imageOcrIdentityKey(context);
      }
      viewer.bionicText = text;
      viewer.bionicSource = isPdfTarget
        ? { pageNumber: context.displayPageIndex + 1, method }
        : { pageNumber: null, scope: "image", method };
      ui.isBionicModalOpen = true;
    } catch (error) {
      if (sequence !== requestSequence || !isSameDocumentContext(context, getContext())) return;
      if (reportUnavailable?.(error)) return;
      console.error("Biyonik metin hatası:", error);
      onToast("Biyonik metin hazırlanamadı: " + (error?.message ?? error.toString()));
    }
  }

  return Object.freeze({ openBionicReading });
}
