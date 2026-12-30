import { describe, expect, it } from "vitest";
import { normalizeAccessibilityAuditReport, normalizeAccessibilityStructureInspection } from "./accessibilitySchemas.js";

const check = (id, category, result, overrides = {}) => ({
  id,
  title: id,
  category,
  result,
  severity: result === "not_checked" ? "info" : "major",
  automation: "machine",
  evidence: [],
  standardReferences: [],
  conformanceClaim: false,
  notes: [],
  ...overrides,
});

const audit = () => ({
  schemaVersion: "accessibility-audit/2", auditVersion: "basic-accessibility-audit/2",
  referenceProfile: "pdf_ua1_reference", summaryStatus: "findings_detected",
  documentFacts: {
    headerVersion: "1.7", catalogVersion: null, effectiveVersion: "1.7",
    pdfuaDeclaration: { part: null, revision: null, state: "missing" }, pageCount: 1,
    encrypted: false, hasStructureTree: false, hasMarkInfo: false, hasMarkedEntry: false, marked: false, displayDocumentTitle: false,
    documentLanguage: "missing", xmpTitle: "missing", infoTitle: "missing",
  },
  checks: [check("tagging.structure-tree-root", "structure", "fail", { title: "Structure", severity: "critical" })],
  coverage: { implementedCheckIds: ["tagging.structure-tree-root"], notImplementedCheckIds: [], incompleteCheckIds: [], machineCheckCount: 1, humanReviewCount: 0, categories: [], limitations: [] },
  humanReview: [], warnings: [], truncated: false,
});

describe("accessibility report trust boundary", () => {
  it("accepts the pinned audit and structure schemas including Madde 35 checks and evidence", () => {
    const full = audit();
    full.summaryStatus = "audit_incomplete";
    full.checks = [
      check("structure.content-association", "structure", "fail", {
        evidence: [{
          objectId: "12 0 R",
          pageIndex: 0,
          structurePath: "StructTreeRoot/K[0]",
          field: "MCID",
          message: "Unmarked content painting operator detected",
          valuePreview: "Tj",
        }],
      }),
      check("annotations.inventory", "annotations", "pass"),
      check("annotations.structure-association", "annotations", "fail", {
        evidence: [{
          objectId: "24 0 R",
          pageIndex: 1,
          structurePath: null,
          field: "/StructParent",
          message: "Active Link annotation is missing /StructParent",
          valuePreview: "/Link",
        }],
      }),
      check("annotations.alternative-description", "annotations", "fail", { automation: "mixed" }),
      check("annotations.tab-order", "annotations", "fail", {
        evidence: [{
          objectId: "4 0 R",
          pageIndex: 1,
          structurePath: null,
          field: "/Tabs",
          message: "Page containing active annotations does not set /Tabs /S",
          valuePreview: "/R",
        }],
      }),
      check("forms.inventory", "forms", "indeterminate"),
      check("forms.widget-association", "forms", "fail"),
      check("forms.accessible-name", "forms", "fail", {
        automation: "mixed",
        evidence: [{
          objectId: "31 0 R",
          pageIndex: 0,
          structurePath: null,
          field: "/TU",
          message: "Widget has internal /T but is missing accessible /TU",
          valuePreview: "email_field",
        }],
      }),
      check("forms.tab-order", "forms", "pass"),
      check("text.availability", "text", "not_checked"),
      check("security.accessibility-permission", "encryption", "not_checked"),
    ];
    full.coverage = {
      implementedCheckIds: [
        "structure.content-association",
        "annotations.inventory",
        "annotations.structure-association",
        "annotations.alternative-description",
        "annotations.tab-order",
        "forms.inventory",
        "forms.widget-association",
        "forms.accessible-name",
        "forms.tab-order",
      ],
      notImplementedCheckIds: ["text.availability", "security.accessibility-permission"],
      incompleteCheckIds: ["forms.inventory"],
      machineCheckCount: 9,
      humanReviewCount: 1,
      categories: [
        { category: "structure", status: "partial", limitations: ["Nested Form XObject content streams are not fully traversed"] },
        { category: "annotations", status: "partial", limitations: ["Link purpose requires human review"] },
        { category: "forms", status: "partial", limitations: ["XFA forms are not audited"] },
        { category: "text", status: "not_checked", limitations: ["Text availability and Unicode mapping are not implemented"] },
        { category: "encryption", status: "not_checked", limitations: ["Accessibility extraction permission is not implemented"] },
      ],
      limitations: ["Human review is required"],
    };
    full.humanReview = [{
      id: "human.form-interaction",
      title: "Interactive form usability",
      category: "forms",
      result: "human_review_required",
      applies: true,
      notes: ["Requires manual keyboard and screen-reader testing"],
    }];

    const normalized = normalizeAccessibilityAuditReport(full);
    expect(normalized.schemaVersion).toBe("accessibility-audit/2");
    expect(normalized.auditVersion).toBe("basic-accessibility-audit/2");
    expect(normalized.coverage.categories[2].status).toBe("partial");
    expect(normalized.checks.find((item) => item.id === "forms.tab-order")?.result).toBe("pass");
    expect(normalizeAccessibilityStructureInspection({ schemaVersion: "accessibility-structure/1", inspectionVersion: "bounded-structure-inspection/1", root: null, findings: [], warnings: [], truncated: false, limitations: [] }).root).toBeNull();
  });

  it("rejects unknown fields, conformance claims, and unknown check ids", () => {
    expect(() => normalizeAccessibilityAuditReport({ ...audit(), score: 100 })).toThrow(/unknown field/);
    const claimed = audit(); claimed.checks[0].conformanceClaim = true;
    expect(() => normalizeAccessibilityAuditReport(claimed)).toThrow(/must be false/);
    const unknown = audit(); unknown.coverage.incompleteCheckIds = ["unknown"];
    expect(() => normalizeAccessibilityAuditReport(unknown)).toThrow(/unknown check id/);
  });

  it("rejects coverage mismatches, duplicates, bad category statuses, and oversized evidence strings", () => {
    const duplicateIncomplete = audit();
    duplicateIncomplete.coverage.incompleteCheckIds = ["tagging.structure-tree-root", "tagging.structure-tree-root"];
    expect(() => normalizeAccessibilityAuditReport(duplicateIncomplete)).toThrow(/duplicate check id/);

    const badCategoryStatus = audit();
    badCategoryStatus.coverage.categories = [{ category: "forms", status: "compliant", limitations: [] }];
    expect(() => normalizeAccessibilityAuditReport(badCategoryStatus)).toThrow(/unknown enum value/);

    const misclassifiedNotChecked = audit();
    misclassifiedNotChecked.checks.push(check("text.availability", "text", "not_checked"));
    misclassifiedNotChecked.coverage.implementedCheckIds.push("text.availability");
    misclassifiedNotChecked.coverage.machineCheckCount = 2;
    expect(() => normalizeAccessibilityAuditReport(misclassifiedNotChecked)).toThrow(/not_checked/);

    const missingPartition = audit();
    missingPartition.checks.push(check("text.availability", "text", "not_checked"));
    expect(() => normalizeAccessibilityAuditReport(missingPartition)).toThrow(/partition all checks/);

    const badHumanReviewCount = audit();
    badHumanReviewCount.coverage.humanReviewCount = 1;
    expect(() => normalizeAccessibilityAuditReport(badHumanReviewCount)).toThrow(/human review count mismatch/);

    const oversizedEvidence = audit();
    oversizedEvidence.checks[0].evidence = [{
      objectId: null,
      pageIndex: 0,
      structurePath: null,
      field: "/TU",
      message: "oversized",
      valuePreview: "ğ".repeat(1025),
    }];
    expect(() => normalizeAccessibilityAuditReport(oversizedEvidence)).toThrow(/bounded string/);

    const negativePage = audit();
    negativePage.checks[0].evidence = [{
      objectId: null,
      pageIndex: -1,
      structurePath: null,
      field: "/Tabs",
      message: "bad page",
      valuePreview: null,
    }];
    expect(() => normalizeAccessibilityAuditReport(negativePage)).toThrow(/non-negative integer/);
  });

  it("rejects unknown schema versions and malformed mandatory report enums", () => {
    const unknownSchema = audit(); unknownSchema.schemaVersion = "accessibility-audit/999";
    expect(() => normalizeAccessibilityAuditReport(unknownSchema)).toThrow(/unknown schema version/);
    const badSummary = audit(); badSummary.summaryStatus = "passed";
    expect(() => normalizeAccessibilityAuditReport(badSummary)).toThrow(/unknown enum value/);
    const badResult = audit(); badResult.checks[0].result = "success";
    expect(() => normalizeAccessibilityAuditReport(badResult)).toThrow(/unknown enum value/);
    const missingCoverage = audit(); delete missingCoverage.coverage;
    expect(() => normalizeAccessibilityAuditReport(missingCoverage)).toThrow(/missing field/);
    const malformedCoverage = audit(); malformedCoverage.coverage = [];
    expect(() => normalizeAccessibilityAuditReport(malformedCoverage)).toThrow(/expected object/);
  });

  it("requires the three distinct MarkInfo facts", () => {
    for (const field of ["hasMarkInfo", "hasMarkedEntry", "marked"]) {
      const value = audit(); delete value.documentFacts[field];
      expect(() => normalizeAccessibilityAuditReport(value)).toThrow(/missing field/);
    }
    const value = audit(); value.documentFacts.hasMarkInfo = "true";
    expect(() => normalizeAccessibilityAuditReport(value)).toThrow(/expected boolean/);
  });

  it("rejects malformed structures and unknown structure enums", () => {
    const base = { schemaVersion: "accessibility-structure/1", inspectionVersion: "bounded-structure-inspection/1", root: null, findings: [], warnings: [], truncated: false, limitations: [] };
    expect(() => normalizeAccessibilityStructureInspection({ ...base, schemaVersion: "accessibility-structure/2" })).toThrow(/unknown schema version/);
    expect(() => normalizeAccessibilityStructureInspection({ ...base, root: [] })).toThrow(/expected object/);
    const root = { id: "node", kind: "mystery", rawType: null, mappedType: null, objectId: null, pageIndex: null, mcid: null, altTextState: "missing", altTextPreview: null, actualTextState: "missing", actualTextPreview: null, languageState: "missing", languagePreview: null, associationStatus: "unresolved", children: [], findings: [], truncated: false };
    expect(() => normalizeAccessibilityStructureInspection({ ...base, root })).toThrow(/unknown enum value/);
  });

  it("rejects structures deeper than the frontend budget", () => {
    let root = { id: "leaf", kind: "structure_element", rawType: null, mappedType: null, objectId: null, pageIndex: null, mcid: null, altTextState: "missing", altTextPreview: null, actualTextState: "missing", actualTextPreview: null, languageState: "missing", languagePreview: null, associationStatus: "not_applicable", children: [], findings: [], truncated: false };
    for (let i = 0; i < 130; i += 1) root = { ...root, id: `node-${i}`, children: [root] };
    expect(() => normalizeAccessibilityStructureInspection({ schemaVersion: "accessibility-structure/1", inspectionVersion: "bounded-structure-inspection/1", root, findings: [], warnings: [], truncated: false, limitations: [] })).toThrow(/structure budget/);
  });
});
