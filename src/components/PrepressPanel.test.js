import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import {
  generateSessionRgbDerivedCoveragePreview,
  generateSessionRgbDerivedProcessPreview,
  inspectSessionPrintResources,
} from "../services/backend/prepress.js";
import PrepressPanel from "./PrepressPanel.svelte";

vi.mock("../services/backend/prepress.js", () => ({
  inspectSessionPrintResources: vi.fn(),
  generateSessionRgbDerivedCoveragePreview: vi.fn(),
  generateSessionRgbDerivedProcessPreview: vi.fn(),
}));

const identity = (requestId) => ({ sessionId: "session-test-1", contentGeneration: 7, physicalPageIndex: 2, requestId, methodologyVersion: "naive-rgb-to-cmyk/1" });
const metadata = { schemaVersion: "rgb-derived-print-preview/1", methodology: "naive-rgb-to-cmyk/1", sourceColorModel: "pdfium_display_rgb", approximate: true, colorManaged: false, outputIntentApplied: false, spotColorsPreserved: false, overprintSimulated: false, renderingIntent: "not_applied", warnings: [] };
const baseResourceCounts = {
  visitedObjects: 5,
  resourceReferences: 4,
  xobjects: 1,
  patterns: 0,
  shadings: 0,
  colorSpaceDefinitions: 1,
  uniqueColorSpaceObjects: 0,
  iccProfiles: 0,
  outputIntents: 0,
  spotColors: 1,
  fonts: 1,
  transparencyObservations: 1,
  contentStreamsInspected: 2,
  contentOperatorsInspected: 37,
  formXobjectInvocations: 1,
  inlineImages: 1,
};
const report = (requestId, overrides = {}) => ({
  schemaVersion: "print-resource-inspection/2",
  inspectionVersion: "print-resource-inspection/2.0",
  identity: { ...identity(requestId), methodologyVersion: "print-resource-inspection/2.0" },
  summaryStatus: "findings_detected",
  documentFacts: { pdfVersion: "1.7", pageCount: 3, encrypted: false, encryptionStatus: "not_encrypted" },
  colorSpaces: [
    { id: "direct:DeviceCMYK", objectId: null, resourceName: null, family: "device_cmyk", definitionCount: 0, referenceCount: 0, affectedPages: [2], alternateFamily: null, usageStatus: "used_in_content", usageCount: 4, usedPages: [2] },
    { id: "10 0 R", objectId: "10 0 R", resourceName: "CS1", family: "device_rgb", definitionCount: 1, referenceCount: 1, affectedPages: [0], alternateFamily: null, usageStatus: "defined_not_observed_used", usageCount: 0, usedPages: [] },
  ],
  iccProfiles: [],
  outputIntents: [],
  spotColors: [
    { objectId: "12 0 R", resourceName: "P1", family: "separation", colorantNames: ["PANTONE 185 C"], containsAll: false, containsNone: false, alternateFamily: "device_cmyk", tintTransformPresent: true, attributesPresent: false, affectedPages: [2], usageStatus: "used_in_content", usageCount: 1, usedPages: [2], warnings: [] },
  ],
  transparency: [
    { objectId: "14 0 R", resourceName: "GS1", kind: "ext_g_state", keys: ["ca", "OP"], affectedPages: [2], usageStatus: "usage_incomplete", usageCount: 0, usedPages: [] },
  ],
  fonts: [
    { objectId: "16 0 R", resourceName: "F1", subtype: "Type1", baseFont: "Helvetica", embeddedStreamPresent: false, subsetNameIndication: false, affectedPages: [2], usageStatus: "used_in_content", usageCount: 2, usedPages: [2], warnings: [] },
  ],
  pageBoxes: [{ physicalPageIndex: 2, rotationDegrees: 0, mediaBox: { coordinates: [0, 0, 100, 200] }, cropBox: { coordinates: [0, 0, 100, 200] }, bleedBox: { coordinates: null }, trimBox: { coordinates: null }, artBox: { coordinates: null } }],
  coverage: {
    inspectedAreas: ["catalog", "content_stream_usage", "inline_images"],
    notInspectedAreas: ["annotations", "optional_content", "external_references"],
    incompleteAreas: [],
    limitations: ["Type3 CharProcs ve görünürlük/clipping incelenmez"],
    resourceCounts: baseResourceCounts,
    pagesInspected: 3,
    areas: [],
  },
  warnings: [],
  truncated: false,
  conformanceClaim: false,
  ...overrides,
});
const processPreview = (requestId) => ({ identity: identity(requestId), metadata, cPreviewPngBase64: "c", mPreviewPngBase64: "m", yPreviewPngBase64: "y", kPreviewPngBase64: "k" });
const coveragePreview = (requestId) => ({ identity: identity(requestId), metadata, heatmapPngBase64: "heat", pixelStatistics: { pixelsAboveThreshold: 1, totalPixels: 2, averageEstimatedChannelSumPercent: 50 } });

function deferredHandle() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject, cancel: vi.fn().mockResolvedValue({ status: "cancel_pending" }) };
}
const resolvedHandle = (value) => ({ promise: Promise.resolve(value), cancel: vi.fn().mockResolvedValue({}) });
function renderReady(props = {}) {
  return render(PrepressPanel, { props: { sessionId: "session-test-1", pageIndex: 2, contentGeneration: 7, isDocumentReady: true, scale: 1.5, ...props } });
}

beforeEach(() => {
  vi.clearAllMocks();
  let sequence = 0;
  vi.spyOn(globalThis.crypto, "randomUUID").mockImplementation(() => `request-${++sequence}`);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe("Print inspection and approximate preview panel", () => {
  it("uses honest permanent terminology; the inspection panel has no page-box controls (editing lives in PageBoxesModal)", () => {
    const { getByText, queryByText, queryByLabelText } = renderReady();
    expect(getByText(/Gerçek separasyon, spot plate, ICC transform veya RIP çıktısı değildir/)).toBeTruthy();
    expect(getByText(/gerçek Total Area Coverage veya mürekkep tüketimi değildir/)).toBeTruthy();
    expect(queryByText("Renk Ayrımları (Separation)")).toBeNull();
    expect(queryByLabelText(/Taşırma Payı|Kesim Payı/)).toBeNull();
  });

  it("sends authoritative page identity and renders usage badges, filters, content counts, and read-only boxes", async () => {
    inspectSessionPrintResources.mockImplementation((_session, _generation, _page, requestId) => resolvedHandle(report(requestId)));
    const { getByRole, getByText, getByTestId, queryByText } = renderReady();
    await fireEvent.click(getByRole("button", { name: "PDF kaynaklarını incele" }));
    await waitFor(() => expect(getByText(/device_cmyk/)).toBeTruthy());
    expect(inspectSessionPrintResources).toHaveBeenCalledWith("session-test-1", 7, 2, "request-1");
    expect(getByText(/Conformance claim:/).parentElement.textContent).toContain("false");
    expect(getByText(/MediaBox/)).toBeTruthy();
    expect(getByText(/İncelenmeyen:/)).toBeTruthy();
    expect(getByText(/PANTONE 185 C/)).toBeTruthy();
    expect(getByText(/Helvetica/)).toBeTruthy();
    expect(getByText(/doğrudan içerik akışı/)).toBeTruthy();
    expect(getByTestId("content-stream-counts").textContent).toContain("2 akış");
    expect(getByTestId("content-stream-counts").textContent).toContain("37 operatör");

    // Filter to used_in_content: device_rgb (defined_not_observed_used) disappears, device_cmyk remains.
    await fireEvent.click(getByRole("button", { name: /İçerikte kullanılan/ }));
    expect(getByText(/device_cmyk/)).toBeTruthy();
    expect(queryByText(/device_rgb/)).toBeNull();

    // Filter to defined_not_observed_used: device_rgb appears, device_cmyk disappears.
    await fireEvent.click(getByRole("button", { name: /Yalnız tanımlı/ }));
    expect(getByText(/device_rgb/)).toBeTruthy();
    expect(queryByText(/device_cmyk/)).toBeNull();

    // Filter to incomplete_or_unchecked: ext_g_state (usage_incomplete) appears.
    await fireEvent.click(getByRole("button", { name: /Eksik \/ denetlenmedi/ }));
    expect(getByText(/ext_g_state/)).toBeTruthy();
  });

  it("renders decrypted and undecrypted encrypted PDF statuses honestly without claiming clean results", async () => {
    inspectSessionPrintResources.mockImplementation((_session, _generation, _page, requestId) => resolvedHandle(
      report(requestId, {
        documentFacts: { pdfVersion: "1.7", pageCount: 3, encrypted: true, encryptionStatus: "decrypted_with_credential" },
      }),
    ));
    const { getByRole, getByText, queryByTestId, rerender } = renderReady();
    await fireEvent.click(getByRole("button", { name: "PDF kaynaklarını incele" }));
    await waitFor(() => expect(getByText(/Şifreli \(oturum parolasıyla çözüldü\)/)).toBeTruthy());
    expect(queryByTestId("encryption-incomplete-banner")).toBeNull();

    inspectSessionPrintResources.mockImplementation((_session, _generation, _page, requestId) => resolvedHandle(
      report(requestId, {
        summaryStatus: "inspection_incomplete",
        documentFacts: { pdfVersion: "1.7", pageCount: 0, encrypted: true, encryptionStatus: "credential_required" },
        colorSpaces: [],
        spotColors: [],
        transparency: [],
        fonts: [],
        pageBoxes: [],
        coverage: {
          inspectedAreas: [],
          notInspectedAreas: ["annotations"],
          incompleteAreas: ["encryption"],
          limitations: ["Şifreli belge için parola gerekli"],
          resourceCounts: { ...baseResourceCounts, contentStreamsInspected: 0, contentOperatorsInspected: 0, formXobjectInvocations: 0, inlineImages: 0 },
          pagesInspected: 0,
          areas: [{ area: "encryption", status: "incomplete", limitation: "credential_required" }],
        },
        warnings: ["Parola sağlanmadan şifreli belge çözülemedi"],
      }),
    ));
    await rerender({ sessionId: "session-test-2", pageIndex: 0, contentGeneration: 1, isDocumentReady: true, scale: 1.5 });
    await fireEvent.click(getByRole("button", { name: "PDF kaynaklarını incele" }));
    await waitFor(() => expect(queryByTestId("encryption-incomplete-banner")).toBeTruthy());
    expect(getByText(/Boş liste temiz sonuç anlamına gelmez/)).toBeTruthy();
    expect(getByText(/Parola sağlanmadan şifreli belge çözülemedi/)).toBeTruthy();
  });

  it("shows an incomplete banner when content-stream inspection hits limits or is truncated", async () => {
    inspectSessionPrintResources.mockImplementation((_session, _generation, _page, requestId) => resolvedHandle(
      report(requestId, {
        summaryStatus: "inspection_incomplete",
        truncated: true,
        coverage: {
          inspectedAreas: ["catalog"],
          notInspectedAreas: ["annotations"],
          incompleteAreas: ["content_stream_usage"],
          limitations: ["İçerik akışı bütçesi aşıldı"],
          resourceCounts: baseResourceCounts,
          pagesInspected: 3,
          areas: [],
        },
      }),
    ));
    const { getByRole, getByTestId, getByText } = renderReady();
    await fireEvent.click(getByRole("button", { name: "PDF kaynaklarını incele" }));
    await waitFor(() => expect(getByTestId("inspection-incomplete-banner")).toBeTruthy());
    expect(getByText(/Eksik: content_stream_usage/)).toBeTruthy();
  });

  it("emits process preview with request ownership and methodology metadata", async () => {
    generateSessionRgbDerivedProcessPreview.mockImplementation((_session, _generation, _page, requestId) => resolvedHandle(processPreview(requestId)));
    const onReady = vi.fn();
    const { getByRole, getAllByText } = renderReady({ onprocessPreviewReady: onReady });
    await fireEvent.click(getByRole("button", { name: "Tahmini C/M/Y/K görünümü üret" }));
    await waitFor(() => expect(onReady.mock.calls.some(([detail]) => detail?.result)).toBe(true));
    expect(generateSessionRgbDerivedProcessPreview).toHaveBeenCalledWith("session-test-1", 7, 2, "request-1", 1.5);
    const readyDetail = onReady.mock.calls.find(([detail]) => detail?.result)[0];
    expect(readyDetail).toMatchObject({ physicalPageIndex: 2, requestId: "request-1" });
    expect(getAllByText("APPROXIMATE RGB-DERIVED PREVIEW").length).toBeGreaterThan(0);
    expect(getAllByText(/outputIntentApplied: false/).length).toBeGreaterThan(0);
  });

  it("keeps only one approximate preview mode active", async () => {
    generateSessionRgbDerivedProcessPreview.mockImplementation((_a, _b, _c, requestId) => resolvedHandle(processPreview(requestId)));
    generateSessionRgbDerivedCoveragePreview.mockImplementation((_a, _b, _c, requestId) => resolvedHandle(coveragePreview(requestId)));
    const onProcess = vi.fn(), onCoverage = vi.fn();
    const { getByRole } = renderReady({ onprocessPreviewReady: onProcess, oncoveragePreviewReady: onCoverage });
    await fireEvent.click(getByRole("button", { name: "Tahmini C/M/Y/K görünümü üret" }));
    await waitFor(() => expect(onProcess).toHaveBeenCalled());
    await fireEvent.click(getByRole("button", { name: "Tahmini eşik ısı haritası üret" }));
    await waitFor(() => expect(onCoverage).toHaveBeenCalled());
    expect(onProcess.mock.calls.some(([detail]) => detail?.result === null && detail.requestId === "request-1")).toBe(true);
  });

  it("cancels and rejects stale work after a page switch", async () => {
    const oldHandle = deferredHandle();
    generateSessionRgbDerivedProcessPreview.mockReturnValue(oldHandle);
    const onReady = vi.fn();
    const { getByRole, rerender } = renderReady({ onprocessPreviewReady: onReady });
    await fireEvent.click(getByRole("button", { name: "Tahmini C/M/Y/K görünümü üret" }));
    await rerender({ sessionId: "session-test-1", pageIndex: 3, contentGeneration: 7, isDocumentReady: true, scale: 1.5 });
    await tick();
    expect(oldHandle.cancel).toHaveBeenCalled();
    oldHandle.resolve(processPreview("request-1"));
    await tick();
    expect(onReady.mock.calls.some(([detail]) => detail?.result)).toBe(false);
  });

  it("does not call PDF operations before the session document is ready", async () => {
    const { getByRole } = renderReady({ isDocumentReady: false });
    const buttons = ["PDF kaynaklarını incele", "Tahmini C/M/Y/K görünümü üret", "Tahmini eşik ısı haritası üret"];
    for (const name of buttons) { const button = getByRole("button", { name }); expect(button.disabled).toBe(true); await fireEvent.click(button); }
    expect(inspectSessionPrintResources).not.toHaveBeenCalled();
    expect(generateSessionRgbDerivedProcessPreview).not.toHaveBeenCalled();
  });

  it("shows typed inspection failures in the error alert", async () => {
    const error = Object.assign(new Error("Print resource inspection PDF snapshot'ını ayrıştıramadı"), { code: "PRINT_INSPECTION_PARSE_FAILED" });
    inspectSessionPrintResources.mockReturnValue({ promise: Promise.reject(error), cancel: vi.fn() });
    const { getByRole, findByText } = renderReady();
    await fireEvent.click(getByRole("button", { name: "PDF kaynaklarını incele" }));
    expect(await findByText(/ayrıştıramadı/)).toBeTruthy();
  });

  it("keeps CMYK channel checkboxes accessible (visually hidden, not display:none) and interactive", async () => {
    generateSessionRgbDerivedProcessPreview.mockImplementation((_a, _b, _c, requestId) => resolvedHandle(processPreview(requestId)));
    const onChannels = vi.fn();
    const { getByRole, getByLabelText } = renderReady({ onchannelsChanged: onChannels });
    await fireEvent.click(getByRole("button", { name: "Tahmini C/M/Y/K görünümü üret" }));
    await waitFor(() => expect(getByLabelText("C")).toBeTruthy());

    const cyanCheckbox = getByLabelText("C");
    expect(cyanCheckbox.tagName).toBe("INPUT");
    expect(cyanCheckbox.getAttribute("type")).toBe("checkbox");
    expect(getComputedStyle(cyanCheckbox).display).not.toBe("none");

    await fireEvent.click(cyanCheckbox);
    expect(onChannels).toHaveBeenCalledWith(expect.objectContaining({
      channels: { c: false, m: true, y: true, k: true },
    }));
  });
});
