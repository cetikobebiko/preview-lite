import { describe, expect, it } from "vitest";
import {
  validatePrintResourceInspectionReport,
  validateRgbDerivedCoveragePreview,
  validateRgbDerivedProcessPreview,
} from "./prepressSchemas.js";

const expected = { sessionId: "s", contentGeneration: 3, physicalPageIndex: 1, requestId: "r" };
const identity = { ...expected, methodologyVersion: "naive-rgb-to-cmyk/1" };
const metadata = { schemaVersion: "rgb-derived-print-preview/1", methodology: "naive-rgb-to-cmyk/1", sourceColorModel: "pdfium_display_rgb", approximate: true, colorManaged: false, outputIntentApplied: false, spotColorsPreserved: false, overprintSimulated: false, renderingIntent: "not_applied", warnings: [] };
const observedBox = (coordinates, source, validGeometry) => ({ coordinates, source, validGeometry, nonZeroOrigin: false, negativeOrigin: false });
const makeResourceCounts = () => ({
  visitedObjects: 4,
  resourceReferences: 3,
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
  contentOperatorsInspected: 24,
  formXobjectInvocations: 1,
  inlineImages: 1,
});
const makeReport = () => ({
  schemaVersion: "print-resource-inspection/2",
  inspectionVersion: "print-resource-inspection/2.0",
  identity: { ...identity, methodologyVersion: "print-resource-inspection/2.0" },
  summaryStatus: "findings_detected",
  documentFacts: { pdfVersion: "1.7", pageCount: 2, encrypted: false, encryptionStatus: "not_encrypted" },
  colorSpaces: [
    {
      id: "direct:DeviceRGB",
      objectId: null,
      resourceName: null,
      family: "device_rgb",
      definitionCount: 0,
      referenceCount: 0,
      affectedPages: [1],
      alternateFamily: null,
      usageStatus: "used_in_content",
      usageCount: 2,
      usedPages: [1],
    },
    {
      id: "10 0 R",
      objectId: "10 0 R",
      resourceName: "CS1",
      family: "device_cmyk",
      definitionCount: 1,
      referenceCount: 1,
      affectedPages: [0],
      alternateFamily: null,
      usageStatus: "defined_not_observed_used",
      usageCount: 0,
      usedPages: [],
    },
  ],
  iccProfiles: [],
  outputIntents: [],
  spotColors: [
    {
      objectId: "12 0 R",
      resourceName: "Spot1",
      family: "separation",
      colorantNames: ["PANTONE 185 C"],
      containsAll: false,
      containsNone: false,
      alternateFamily: "device_cmyk",
      tintTransformPresent: true,
      attributesPresent: false,
      affectedPages: [1],
      usageStatus: "used_in_content",
      usageCount: 1,
      usedPages: [1],
      warnings: [],
    },
  ],
  transparency: [
    {
      objectId: "14 0 R",
      resourceName: "GS1",
      kind: "ext_g_state",
      keys: ["ca", "OP"],
      affectedPages: [1],
      usageStatus: "usage_incomplete",
      usageCount: 0,
      usedPages: [],
    },
  ],
  fonts: [
    {
      objectId: "16 0 R",
      resourceName: "F1",
      subtype: "Type1",
      baseFont: "Helvetica",
      embeddedStreamPresent: false,
      subsetNameIndication: false,
      affectedPages: [1],
      usageStatus: "used_in_content",
      usageCount: 3,
      usedPages: [1],
      warnings: [],
    },
  ],
  pageBoxes: [
    {
      physicalPageIndex: 1,
      rotationDegrees: 0,
      mediaBox: observedBox([0, 0, 10, 10], "explicit", true),
      cropBox: observedBox(null, "not_present", false),
      bleedBox: observedBox(null, "not_present", false),
      trimBox: observedBox(null, "not_present", false),
      artBox: observedBox(null, "not_present", false),
    },
  ],
  coverage: {
    inspectedAreas: ["catalog", "content_stream_usage", "inline_images"],
    notInspectedAreas: ["annotations", "optional_content", "external_references"],
    incompleteAreas: [],
    limitations: [],
    resourceCounts: makeResourceCounts(),
    pagesInspected: 2,
    areas: [
      { area: "catalog", status: "inspected", limitation: null },
      { area: "content_stream_usage", status: "inspected", limitation: null },
    ],
  },
  warnings: [],
  truncated: false,
  conformanceClaim: false,
});

describe("prepress runtime trust boundary", () => {
  it("accepts the v2 inspection schema with usage-level fields, content counts, and finite read-only boxes", () => {
    const report = makeReport();
    expect(validatePrintResourceInspectionReport(report, expected)).toBe(report);
  });

  it("accepts decrypted encrypted reports and fail-closed undecrypted reports", () => {
    const decrypted = makeReport();
    decrypted.documentFacts = { pdfVersion: "1.7", pageCount: 2, encrypted: true, encryptionStatus: "decrypted_with_credential" };
    expect(validatePrintResourceInspectionReport(decrypted, expected)).toBe(decrypted);

    const ownerOnly = makeReport();
    ownerOnly.documentFacts = { pdfVersion: "1.7", pageCount: 2, encrypted: true, encryptionStatus: "decrypted_owner_only" };
    expect(validatePrintResourceInspectionReport(ownerOnly, expected)).toBe(ownerOnly);

    for (const status of ["credential_required", "credential_rejected", "decryption_unsupported"]) {
      const undecrypted = {
        ...makeReport(),
        summaryStatus: "inspection_incomplete",
        documentFacts: { pdfVersion: "1.7", pageCount: 0, encrypted: true, encryptionStatus: status },
        colorSpaces: [],
        spotColors: [],
        transparency: [],
        fonts: [],
        pageBoxes: [],
        coverage: {
          inspectedAreas: [],
          notInspectedAreas: ["annotations"],
          incompleteAreas: ["encryption"],
          limitations: ["Şifreli belge çözülemedi"],
          resourceCounts: { ...makeResourceCounts(), contentStreamsInspected: 0, contentOperatorsInspected: 0, formXobjectInvocations: 0, inlineImages: 0 },
          pagesInspected: 0,
          areas: [{ area: "encryption", status: "incomplete", limitation: status }],
        },
        warnings: ["Şifreli belge çözülemedi"],
      };
      expect(validatePrintResourceInspectionReport(undecrypted, expected)).toBe(undecrypted);
    }
  });

  it("rejects unknown/v1 schemas, conformance claims, stale identity, and non-finite boxes", () => {
    const report = makeReport();
    expect(() => validatePrintResourceInspectionReport({ ...report, schemaVersion: "print-resource-inspection/1" }, expected)).toThrow(/bilinmeyen inspection schema/);
    expect(() => validatePrintResourceInspectionReport({ ...report, inspectionVersion: "print-resource-inspection/1.0" }, expected)).toThrow(/inspectionVersion/);
    expect(() => validatePrintResourceInspectionReport({ ...report, conformanceClaim: true }, expected)).toThrow(/conformanceClaim/);
    expect(() => validatePrintResourceInspectionReport({ ...report, identity: { ...report.identity, requestId: "stale" } }, expected)).toThrow(/identity/);
    const brokenBoxes = structuredClone(report);
    brokenBoxes.pageBoxes[0].mediaBox.coordinates[1] = Number.NaN;
    expect(() => validatePrintResourceInspectionReport(brokenBoxes, expected)).toThrow(/finite/);
  });

  it("enforces usageStatus, usageCount, and usedPages invariants across all observation lists", () => {
    const usedZeroCount = makeReport();
    usedZeroCount.colorSpaces[0].usageCount = 0;
    expect(() => validatePrintResourceInspectionReport(usedZeroCount, expected)).toThrow(/used_in_content/);

    const usedEmptyPages = makeReport();
    usedEmptyPages.fonts[0].usedPages = [];
    expect(() => validatePrintResourceInspectionReport(usedEmptyPages, expected)).toThrow(/used_in_content/);

    const unusedWithCount = makeReport();
    unusedWithCount.colorSpaces[1].usageCount = 1;
    expect(() => validatePrintResourceInspectionReport(unusedWithCount, expected)).toThrow(/defined_not_observed_used/);

    const incompleteWithPages = makeReport();
    incompleteWithPages.transparency[0].usedPages = [1];
    expect(() => validatePrintResourceInspectionReport(incompleteWithPages, expected)).toThrow(/usage_incomplete/);

    const unknownStatus = makeReport();
    unknownStatus.spotColors[0].usageStatus = "maybe_used";
    expect(() => validatePrintResourceInspectionReport(unknownStatus, expected)).toThrow(/usageStatus/);

    const missingResourceCount = makeReport();
    delete missingResourceCount.coverage.resourceCounts.contentOperatorsInspected;
    expect(() => validatePrintResourceInspectionReport(missingResourceCount, expected)).toThrow(/contentOperatorsInspected/);
  });

  it("enforces encryptionStatus consistency and fail-closed incomplete invariants", () => {
    const unencryptedMismatch = makeReport();
    unencryptedMismatch.documentFacts = { pdfVersion: "1.7", pageCount: 1, encrypted: false, encryptionStatus: "decrypted_owner_only" };
    expect(() => validatePrintResourceInspectionReport(unencryptedMismatch, expected)).toThrow(/not_encrypted/);

    const encryptedMismatch = makeReport();
    encryptedMismatch.documentFacts = { pdfVersion: "1.7", pageCount: 1, encrypted: true, encryptionStatus: "not_encrypted" };
    expect(() => validatePrintResourceInspectionReport(encryptedMismatch, expected)).toThrow(/not_encrypted/);

    const undecryptedCleanClaim = makeReport();
    undecryptedCleanClaim.documentFacts = { pdfVersion: "1.7", pageCount: 0, encrypted: true, encryptionStatus: "credential_required" };
    undecryptedCleanClaim.summaryStatus = "no_findings_in_implemented_checks";
    undecryptedCleanClaim.coverage.incompleteAreas = ["encryption"];
    expect(() => validatePrintResourceInspectionReport(undecryptedCleanClaim, expected)).toThrow(/inspection_incomplete/);

    const undecryptedMissingArea = makeReport();
    undecryptedMissingArea.documentFacts = { pdfVersion: "1.7", pageCount: 0, encrypted: true, encryptionStatus: "decryption_unsupported" };
    undecryptedMissingArea.summaryStatus = "inspection_incomplete";
    undecryptedMissingArea.coverage.incompleteAreas = [];
    expect(() => validatePrintResourceInspectionReport(undecryptedMissingArea, expected)).toThrow(/encryption/);
  });

  it("requires honest preview semantics and matching encoded-size metadata", () => {
    const coverage = { identity, metadata, pageIndex: 1, width: 1, height: 1, thresholdPercent: 300, heatmapPngBase64: "AAAA", encodedPngBytes: 3, pixelStatistics: { pixelsAboveThreshold: 0, totalPixels: 1, maximumEstimatedChannelSumPercent: 0, averageEstimatedChannelSumPercent: 0 }, truncated: false };
    expect(validateRgbDerivedCoveragePreview(coverage, expected)).toBe(coverage);
    expect(() => validateRgbDerivedCoveragePreview({ ...coverage, metadata: { ...metadata, colorManaged: true } }, expected)).toThrow(/colorManaged/);
    expect(() => validateRgbDerivedCoveragePreview({ ...coverage, encodedPngBytes: 4 }, expected)).toThrow(/size metadata/);

    const process = { identity, metadata, pageIndex: 1, width: 1, height: 1, cPreviewPngBase64: "AAAA", mPreviewPngBase64: "AAAA", yPreviewPngBase64: "AAAA", kPreviewPngBase64: "AAAA", encodedPngBytes: [3, 3, 3, 3], totalEncodedPngBytes: 12, truncated: false };
    expect(validateRgbDerivedProcessPreview(process, expected)).toBe(process);
    expect(() => validateRgbDerivedProcessPreview({ ...process, totalEncodedPngBytes: 11 }, expected)).toThrow(/totalEncoded/);
  });
});
