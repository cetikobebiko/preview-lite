import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { auditSessionAccessibility, getSessionStructureTree } from "../services/backend/session.js";
import A11yPanel from "./A11yPanel.svelte";

vi.mock("../services/backend/session.js", () => ({
  auditSessionAccessibility: vi.fn(),
  getSessionStructureTree: vi.fn(),
}));
vi.mock("./FeatureNotice.svelte", () => ({ default: vi.fn() }));
vi.mock("./TagTreeExplorer.svelte", () => ({ default: vi.fn() }));

const report = (summaryStatus = "findings_detected") => ({
  summaryStatus,
  referenceProfile: "pdf_ua1_reference",
  documentFacts: { effectiveVersion: "1.7", pageCount: 1, hasStructureTree: false, hasMarkInfo: false, hasMarkedEntry: false, marked: false, xmpTitle: "missing" },
  checks: [], warnings: ["This basic audit does not establish PDF/UA conformance or document accessibility"],
  coverage: { implementedCheckIds: [], notImplementedCheckIds: [], incompleteCheckIds: [], limitations: [] },
  humanReview: [], truncated: false,
});

const structure = () => ({ root: null, findings: [], warnings: [], limitations: [], truncated: false });

afterEach(() => { cleanup(); vi.clearAllMocks(); });

describe("A11yPanel session reads", () => {
  it("performs one bounded audit/tree fetch pair for a session generation", async () => {
    auditSessionAccessibility.mockResolvedValue(report());
    getSessionStructureTree.mockResolvedValue(structure());
    const view = render(A11yPanel, { props: { sessionId: "a11y-session", contentGeneration: 9 } });

    await waitFor(() => expect(view.getByText("Findings detected")).toBeTruthy());
    expect(auditSessionAccessibility).toHaveBeenCalledWith("a11y-session", 9);
    expect(getSessionStructureTree).toHaveBeenCalledWith("a11y-session", 9);
    expect(view.queryByText(/\/100/)).toBeNull();
    expect(view.queryByText(/Screen Reader Preview/)).toBeNull();
    expect(view.queryByText(/PDF\/UA compliant|PDF\/UA valid/i)).toBeNull();
    expect(view.queryByText(/Save Changes|Auto-Tag/i)).toBeNull();
  });

  it("does not show audit data returned for an old session", async () => {
    let resolveOld;
    auditSessionAccessibility
      .mockImplementationOnce(() => new Promise((resolve) => { resolveOld = resolve; }))
      .mockResolvedValueOnce(report("audit_incomplete"));
    getSessionStructureTree.mockResolvedValue(structure());
    const view = render(A11yPanel, { props: { sessionId: "old-session", contentGeneration: 1 } });
    await waitFor(() => expect(auditSessionAccessibility).toHaveBeenCalledTimes(1));

    await view.rerender({ sessionId: "new-session", contentGeneration: 2 });
    await waitFor(() => expect(view.getByText("Audit incomplete")).toBeTruthy());
    resolveOld(report("no_findings_in_implemented_checks"));
    await Promise.resolve();
    expect(view.queryByText("No findings in implemented checks")).toBeNull();
  });

  it("does not commit an audit after unmount", async () => {
    let resolveAudit;
    auditSessionAccessibility.mockImplementation(() => new Promise((resolve) => { resolveAudit = resolve; }));
    getSessionStructureTree.mockResolvedValue(structure());
    const view = render(A11yPanel, { props: { sessionId: "session", contentGeneration: 1 } });
    await waitFor(() => expect(auditSessionAccessibility).toHaveBeenCalledOnce());
    view.unmount();
    resolveAudit(report());
    await Promise.resolve();
  });

  it("renders summary counts, MarkInfo facts, coverage and scope limitations", async () => {
    const value = report();
    value.checks = [
      { id: "fail", result: "fail" },
      { id: "warn", result: "warning" },
    ];
    value.humanReview = [
      { id: "human.logical-reading-order", title: "Logical reading order", category: "reading_order" },
      { id: "human.color-contrast", title: "Color contrast and color-only information", category: "visual" },
    ];
    value.coverage = {
      implementedCheckIds: ["fail", "warn"],
      notImplementedCheckIds: ["a", "b", "c"],
      incompleteCheckIds: ["warn"],
      categories: [
        { category: "annotations", status: "not_checked" },
        { category: "forms", status: "not_checked" },
        { category: "text", status: "not_checked" },
        { category: "encryption", status: "not_checked" },
      ],
      limitations: ["Unicode mapping is not checked"],
    };
    value.documentFacts = { ...value.documentFacts, hasMarkInfo: true, hasMarkedEntry: true, marked: false };
    auditSessionAccessibility.mockResolvedValue(value);
    getSessionStructureTree.mockResolvedValue(structure());
    const view = render(A11yPanel, { props: { sessionId: "counts", contentGeneration: 1 } });
    await waitFor(() => expect(view.getByText("Findings: 1")).toBeTruthy());
    expect(view.getByText("Warnings: 1")).toBeTruthy();
    expect(view.getByText("Human review: 2")).toBeTruthy();
    expect(view.getByText("Not checked: 3")).toBeTruthy();
    expect(view.getByText("MarkInfo dictionary")).toBeTruthy();
    expect(view.getByText("Marked entry")).toBeTruthy();
    expect(view.getByText("Marked value")).toBeTruthy();
    expect(view.getAllByText(/does not establish PDF\/UA conformance/)).toHaveLength(2);

    await fireEvent.click(view.getByText("Coverage"));
    expect(view.getByText("Incomplete: 1")).toBeTruthy();
    expect(view.getByText(/annotations/)).toBeTruthy();
    expect(view.getByText(/forms/)).toBeTruthy();
    expect(view.getByText(/text/)).toBeTruthy();
    expect(view.getByText(/encryption/)).toBeTruthy();
    expect(view.getByText("Unicode mapping is not checked")).toBeTruthy();

    await fireEvent.click(view.getByText("Review"));
    expect(view.getByText("Logical reading order")).toBeTruthy();
    expect(view.getByText("Color contrast and color-only information")).toBeTruthy();
  });

  it("keeps incomplete results distinct from no-findings success wording", async () => {
    auditSessionAccessibility.mockResolvedValue(report("audit_incomplete"));
    getSessionStructureTree.mockResolvedValue(structure());
    const view = render(A11yPanel, { props: { sessionId: "incomplete", contentGeneration: 1 } });
    await waitFor(() => expect(view.getByText("Audit incomplete")).toBeTruthy());
    expect(view.queryByText(/No issues were found/)).toBeNull();
  });

  it("rejects a late result after a generation-only change", async () => {
    let resolveOld;
    auditSessionAccessibility
      .mockImplementationOnce(() => new Promise((resolve) => { resolveOld = resolve; }))
      .mockResolvedValueOnce(report("audit_incomplete"));
    getSessionStructureTree.mockResolvedValue(structure());
    const view = render(A11yPanel, { props: { sessionId: "same", contentGeneration: 4 } });
    await waitFor(() => expect(auditSessionAccessibility).toHaveBeenCalledOnce());
    await view.rerender({ sessionId: "same", contentGeneration: 5 });
    await waitFor(() => expect(view.getByText("Audit incomplete")).toBeTruthy());
    resolveOld(report("no_findings_in_implemented_checks"));
    await Promise.resolve();
    expect(view.queryByText("No findings in implemented checks")).toBeNull();
  });

  it("rejects late audit and structure results after session close", async () => {
    let resolveAudit;
    let resolveTree;
    auditSessionAccessibility.mockImplementation(() => new Promise((resolve) => { resolveAudit = resolve; }));
    getSessionStructureTree.mockImplementation(() => new Promise((resolve) => { resolveTree = resolve; }));
    const view = render(A11yPanel, { props: { sessionId: "closing", contentGeneration: 1 } });
    await waitFor(() => expect(auditSessionAccessibility).toHaveBeenCalledOnce());
    await view.rerender({ sessionId: "", contentGeneration: 0 });
    resolveAudit(report("no_findings_in_implemented_checks"));
    resolveTree({ ...structure(), root: { id: "late" } });
    await Promise.resolve();
    expect(view.queryByText("No findings in implemented checks")).toBeNull();
    expect(view.getByText("Open a PDF to run the basic audit.")).toBeTruthy();
  });

  it("shows validation failures as operation errors without committing a report", async () => {
    auditSessionAccessibility.mockRejectedValue(new TypeError("report.schemaVersion: unknown schema version"));
    getSessionStructureTree.mockRejectedValue(new TypeError("inspection.root: expected object"));
    const view = render(A11yPanel, { props: { sessionId: "malformed", contentGeneration: 1 } });
    await waitFor(() => expect(view.getByText(/Audit could not be completed/)).toBeTruthy());
    expect(view.getByText(/unknown schema version/)).toBeTruthy();
    expect(view.queryByText("No findings in implemented checks")).toBeNull();
  });

  it("labels structure output as read-only and not reading-order verification", async () => {
    auditSessionAccessibility.mockResolvedValue(report());
    getSessionStructureTree.mockResolvedValue({ ...structure(), root: { id: "root" } });
    const view = render(A11yPanel, { props: { sessionId: "tree", contentGeneration: 1 } });
    await waitFor(() => expect(view.getByText("Findings detected")).toBeTruthy());
    await fireEvent.click(view.getByText("Structure"));
    expect(view.getByText(/Read-only structural inspection/)).toBeTruthy();
    expect(view.getByText(/not a screen-reader preview or reading-order verification/)).toBeTruthy();
  });

  it("exposes accessible tablist/tab/tabpanel semantics and keyboard arrow navigation", async () => {
    auditSessionAccessibility.mockResolvedValue(report());
    getSessionStructureTree.mockResolvedValue(structure());
    const view = render(A11yPanel, { props: { sessionId: "tabs", contentGeneration: 1 } });
    await waitFor(() => expect(view.getByText("Findings detected")).toBeTruthy());

    expect(view.getByRole("tablist")).toBeTruthy();
    const summaryTab = view.getByRole("tab", { name: "Summary" });
    expect(summaryTab.getAttribute("type")).toBe("button");
    expect(summaryTab.getAttribute("aria-selected")).toBe("true");
    expect(summaryTab.getAttribute("aria-controls")).toBe("a11y-tabpanel-summary");

    const panel = view.getByRole("tabpanel");
    expect(panel.id).toBe("a11y-tabpanel-summary");
    expect(panel.getAttribute("aria-labelledby")).toBe("a11y-tab-summary");

    await fireEvent.keyDown(summaryTab, { key: "ArrowRight" });
    expect(view.getByRole("tab", { name: "Checks" }).getAttribute("aria-selected")).toBe("true");
    expect(view.getByRole("tabpanel").id).toBe("a11y-tabpanel-checks");

    await fireEvent.keyDown(view.getByRole("tab", { name: "Checks" }), { key: "End" });
    expect(view.getByRole("tab", { name: "Coverage" }).getAttribute("aria-selected")).toBe("true");
    expect(view.getByRole("tabpanel").id).toBe("a11y-tabpanel-coverage");
  });
});

describe("A11yPanel structure-tag action (Prompt 13A)", () => {
  it("offers the action only for an untagged document and only when the host allows it", async () => {
    auditSessionAccessibility.mockResolvedValue(report());
    getSessionStructureTree.mockResolvedValue(structure());
    const onrequestautotag = vi.fn();
    const view = render(A11yPanel, { props: { sessionId: "s", contentGeneration: 1, onrequestautotag } });
    await waitFor(() => expect(view.getByText("Add structure tags…")).toBeTruthy());
    expect(view.getByTestId("a11y-untagged-action").textContent).toMatch(/needs human review and is not a conformance claim/);
    await fireEvent.click(view.getByText("Add structure tags…"));
    expect(onrequestautotag).toHaveBeenCalledTimes(1);
    expect(view.queryByText(/Auto-Tag/i)).toBeNull();
  });

  it("hides the action for tagged documents and without a host callback", async () => {
    const tagged = report();
    tagged.documentFacts = { ...tagged.documentFacts, hasStructureTree: true, hasMarkInfo: true, hasMarkedEntry: true, marked: true };
    auditSessionAccessibility.mockResolvedValue(tagged);
    getSessionStructureTree.mockResolvedValue(structure());
    const view = render(A11yPanel, { props: { sessionId: "s", contentGeneration: 1, onrequestautotag: vi.fn() } });
    await waitFor(() => expect(view.getByText("Findings detected")).toBeTruthy());
    expect(view.queryByText("Add structure tags…")).toBeNull();

    cleanup();
    auditSessionAccessibility.mockResolvedValue(report());
    const readOnly = render(A11yPanel, { props: { sessionId: "s", contentGeneration: 1 } });
    await waitFor(() => expect(readOnly.getByText("Findings detected")).toBeTruthy());
    expect(readOnly.queryByText("Add structure tags…")).toBeNull();
  });
});

describe("A11yPanel MCID, annotation and form semantics (Madde 35)", () => {
  it("renders structured evidence as safe plain text, filters checks, and separates indeterminate/not_checked/human_review", async () => {
    const value = report("audit_incomplete");
    value.auditVersion = "basic-accessibility-audit/2";
    value.truncated = true;
    value.checks = [
      {
        id: "structure.content-association",
        title: "Marked-content associations",
        category: "structure",
        result: "fail",
        severity: "major",
        automation: "machine",
        evidence: [{
          objectId: "12 0 R",
          pageIndex: 1,
          structurePath: "StructTreeRoot/K[0]",
          field: "MCID",
          message: "Orphan content MCID 4 not referenced by StructTreeRoot",
          valuePreview: "<script>alert(1)</script>",
        }],
        standardReferences: [{ standard: "ISO 14289-1:2014", clause: "7.1", referenceType: "derived_requirement" }],
        conformanceClaim: false,
        notes: [],
      },
      {
        id: "annotations.tab-order",
        title: "Page annotation tab order",
        category: "annotations",
        result: "fail",
        severity: "major",
        automation: "machine",
        evidence: [{
          objectId: "4 0 R",
          pageIndex: 0,
          structurePath: null,
          field: "/Tabs",
          message: "Page does not specify /Tabs /S",
          valuePreview: "/R",
        }],
        standardReferences: [],
        conformanceClaim: false,
        notes: [],
      },
      {
        id: "forms.inventory",
        title: "Interactive form inventory",
        category: "forms",
        result: "indeterminate",
        severity: "info",
        automation: "machine",
        evidence: [{
          objectId: null,
          pageIndex: null,
          structurePath: null,
          field: "/XFA",
          message: "XFA form detected; semantic checks are incomplete",
          valuePreview: null,
        }],
        standardReferences: [],
        conformanceClaim: false,
        notes: [],
      },
      {
        id: "forms.tab-order",
        title: "Form page tab order",
        category: "forms",
        result: "pass",
        severity: "major",
        automation: "machine",
        evidence: [],
        standardReferences: [],
        conformanceClaim: false,
        notes: [],
      },
      {
        id: "text.availability",
        title: "Extractable text availability",
        category: "text",
        result: "not_checked",
        severity: "info",
        automation: "machine",
        evidence: [],
        standardReferences: [],
        conformanceClaim: false,
        notes: ["Explicitly outside implemented machine-check coverage"],
      },
    ];
    value.coverage = {
      implementedCheckIds: ["structure.content-association", "annotations.tab-order", "forms.inventory", "forms.tab-order"],
      notImplementedCheckIds: ["text.availability"],
      incompleteCheckIds: ["forms.inventory"],
      categories: [
        { category: "structure", status: "partial", limitations: ["Nested Form XObject content streams are not fully traversed"] },
        { category: "annotations", status: "partial", limitations: ["Link purpose requires human review"] },
        { category: "forms", status: "partial", limitations: ["XFA form semantics are not supported"] },
        { category: "text", status: "not_checked", limitations: ["Text availability is not implemented"] },
      ],
      limitations: ["Human review is required"],
    };
    value.humanReview = [
      { id: "human.link-purpose", title: "Link purpose", category: "annotations", result: "human_review_required", applies: true, notes: ["Verify link text describes destination"] },
    ];
    auditSessionAccessibility.mockResolvedValue(value);
    getSessionStructureTree.mockResolvedValue(structure());

    const view = render(A11yPanel, { props: { sessionId: "m35", contentGeneration: 3 } });
    await waitFor(() => expect(view.getByText("Audit incomplete")).toBeTruthy());
    expect(view.getByText("Indeterminate: 1")).toBeTruthy();
    expect(view.getByTestId("a11y-truncated-notice")).toBeTruthy();

    await fireEvent.click(view.getByRole("tab", { name: "Checks" }));
    expect(view.getByText(/Page 2 · Field MCID · Object 12 0 R · StructTreeRoot\/K\[0\]/)).toBeTruthy();
    expect(view.getByText("<script>alert(1)</script>")).toBeTruthy();
    expect(view.container.querySelector("script")).toBeNull();
    expect(view.getByText(/Page 1 · Field \/Tabs · Object 4 0 R/)).toBeTruthy();

    await fireEvent.click(view.getByRole("button", { name: "Not checked" }));
    expect(view.getByText("Extractable text availability")).toBeTruthy();
    expect(view.queryByText("Marked-content associations")).toBeNull();

    await fireEvent.click(view.getByRole("button", { name: "Indeterminate" }));
    expect(view.getByText("Interactive form inventory")).toBeTruthy();
    expect(view.queryByText("Form page tab order")).toBeNull();

    await fireEvent.click(view.getByRole("button", { name: "All" }));
    await fireEvent.click(view.getByRole("button", { name: "Forms" }));
    expect(view.getByText("Interactive form inventory")).toBeTruthy();
    expect(view.getByText("Form page tab order")).toBeTruthy();
    expect(view.queryByText("Page annotation tab order")).toBeNull();

    await fireEvent.click(view.getByRole("tab", { name: "Coverage" }));
    expect(view.getByText("Audit version: basic-accessibility-audit/2")).toBeTruthy();
    expect(view.getByText("Incomplete checks")).toBeTruthy();
    expect(view.getByText("forms.inventory")).toBeTruthy();
    expect(view.getByText("XFA form semantics are not supported")).toBeTruthy();
    expect(view.getByText("Nested Form XObject content streams are not fully traversed")).toBeTruthy();
    expect(view.getByText("Audit output was truncated by a safety budget.")).toBeTruthy();

    await fireEvent.click(view.getByRole("tab", { name: "Review" }));
    expect(view.getByText("Verify link text describes destination")).toBeTruthy();
  });
});
