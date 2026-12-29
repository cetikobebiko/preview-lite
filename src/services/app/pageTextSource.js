// export_session_text_content prefixes every page with this header in "text" format.
const PAGE_HEADER = /^\s*--- Sayfa \d+ ---\s*/;

export function stripExtractedPageHeader(text) {
  return typeof text === "string" ? text.replace(PAGE_HEADER, "") : "";
}

export function normalizeImageTransform(context) {
  const rawRotation = context?.rotation ?? context?.viewer?.rotation ?? 0;
  const rotation = Number.isInteger(rawRotation)
    ? ((rawRotation % 360) + 360) % 360
    : 0;
  const flipH = Boolean(context?.flipH ?? context?.viewer?.flipH ?? false);
  const flipV = Boolean(context?.flipV ?? context?.viewer?.flipV ?? false);
  return { rotation, flipH, flipV };
}

export function imageOcrIdentityKey(context) {
  const imagePath = typeof context?.imagePath === "string" ? context.imagePath : "";
  if (!imagePath) return "";
  const { rotation, flipH, flipV } = normalizeImageTransform(context);
  return `${imagePath}\u0000${rotation}\u0000${flipH ? 1 : 0}\u0000${flipV ? 1 : 0}`;
}

export function isSameDocumentContext(captured, current) {
  if (!captured || !current) return false;
  if (Boolean(captured.isPdf) !== Boolean(current.isPdf)) return false;
  if (captured.isPdf) {
    return (
      Boolean(captured.sessionId) &&
      current.sessionId === captured.sessionId &&
      current.contentGeneration === captured.contentGeneration
    );
  }
  const capturedKey = imageOcrIdentityKey(captured);
  return Boolean(capturedKey) && imageOcrIdentityKey(current) === capturedKey;
}

/**
 * Reads the text of one physical PDF page or a standalone image:
 * - PDF: PDFium text extraction first; for pages without a text layer (scans) it reuses
 *   OCR text cached for that same page or runs PDF Vision OCR.
 * - Standalone image: reuses OCR text cached for that same image path + orientation or runs
 *   standalone image Vision OCR.
 * Returns { text, method: "pdf" | "ocr" }.
 */
export async function readPageText(
  context,
  { extractText, performOcr, performImageOcr = null, featureContext },
) {
  const { viewer, isPdf, sessionId, contentGeneration, pageIndex, imagePath } = context;
  if (!isPdf) {
    if (!imagePath) return { text: "", method: "ocr" };
    const imageKey = imageOcrIdentityKey(context);
    if (viewer?.documentTextContext && viewer.documentTextImageKey === imageKey) {
      return { text: viewer.documentTextContext, method: "ocr" };
    }
    if (typeof performImageOcr !== "function") {
      throw new Error("Görsel OCR işleyicisi yapılandırılmamış.");
    }
    const transform = normalizeImageTransform(context);
    const recognized = await performImageOcr(imagePath, transform, featureContext);
    return {
      text: typeof recognized === "string" ? recognized.trim() : "",
      method: "ocr",
    };
  }
  const extracted = stripExtractedPageHeader(await extractText(sessionId, contentGeneration, [pageIndex], "text"));
  if (extracted.trim()) return { text: extracted.trim(), method: "pdf" };
  if (viewer.documentTextContext && viewer.documentTextPageIndex === pageIndex) {
    return { text: viewer.documentTextContext, method: "ocr" };
  }
  return { text: await performOcr(sessionId, contentGeneration, pageIndex, featureContext), method: "ocr" };
}
