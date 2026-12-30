import { describe, expect, it, vi } from "vitest";
import { createDocumentScopedStateReconciler } from "./documentScopedState.js";

function setup() {
  const viewer = { documentTextContext: "", documentTextPageIndex: -1, documentTextImageKey: "", bionicText: "", bionicSource: null };
  const annotation = { annotationsMap: {}, isDrawing: false, currentPoints: [], currentAnnoItem: null };
  const closeDocumentModals = vi.fn();
  const reconciler = createDocumentScopedStateReconciler({ viewer, annotation, closeDocumentModals });
  return { viewer, annotation, closeDocumentModals, reconciler };
}

function draw(annotation) {
  annotation.annotationsMap = { 0: [{ page_index: 0, tool_type: "pen" }] };
  annotation.isDrawing = true;
  annotation.currentPoints = [{ x: 1, y: 1 }];
  annotation.currentAnnoItem = { page_index: 0, tool_type: "pen" };
}

function fillText(viewer, text) {
  viewer.documentTextContext = text;
  viewer.bionicText = text;
}

describe("document-scoped state reconciler", () => {
  it("clears OCR/Bionic text when another PDF becomes active", () => {
    const { viewer, reconciler } = setup();
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    fillText(viewer, "A belgesinin metni");

    expect(reconciler.reconcile({ sessionId: "doc-b", contentGeneration: 1, imagePath: "" })).toBe(true);
    expect(viewer.documentTextContext).toBe("");
    expect(viewer.bionicText).toBe("");
  });

  it("keeps text while the same document and generation stay active", () => {
    const { viewer, reconciler } = setup();
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    fillText(viewer, "A metni");
    expect(reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" })).toBe(false);
    expect(viewer.documentTextContext).toBe("A metni");
  });

  it("drops text produced from an older content generation of the same document", () => {
    const { viewer, reconciler } = setup();
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    fillText(viewer, "silinen sayfanın OCR metni");
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 2, imagePath: "" });
    expect(viewer.documentTextContext).toBe("");
    expect(viewer.bionicText).toBe("");
  });

  it("clears on close and on switching between standalone images", () => {
    const { viewer, reconciler } = setup();
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    fillText(viewer, "A metni");
    reconciler.reconcile({ sessionId: null, contentGeneration: 0, imagePath: "" });
    expect(viewer.bionicText).toBe("");

    reconciler.reconcile({ sessionId: null, contentGeneration: 0, imagePath: "/a.png" });
    fillText(viewer, "görsel metni");
    viewer.documentTextImageKey = "/a.png\u00000\u00000\u00000";
    reconciler.reconcile({ sessionId: null, contentGeneration: 0, imagePath: "/b.png" });
    expect(viewer.documentTextContext).toBe("");
    expect(viewer.documentTextImageKey).toBe("");
  });

  it("drops canvas drawings and any in-progress gesture when another document becomes active", () => {
    const { annotation, reconciler } = setup();
    reconciler.reconcile({ sessionId: null, contentGeneration: 0, imagePath: "/a.png" });
    draw(annotation);
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    expect(annotation).toEqual({ annotationsMap: {}, isDrawing: false, currentPoints: [], currentAnnoItem: null });

    draw(annotation);
    reconciler.reconcile({ sessionId: null, contentGeneration: 0, imagePath: "/b.png" });
    expect(annotation.annotationsMap).toEqual({});
  });

  it("keeps drawings across a content-generation change of the same document", () => {
    const { annotation, reconciler } = setup();
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    draw(annotation);
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 2, imagePath: "" });
    expect(annotation.annotationsMap[0]).toHaveLength(1);
  });

  it("closes document modals and clears text provenance only when the document changes", () => {
    const { viewer, closeDocumentModals, reconciler } = setup();
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    viewer.documentTextPageIndex = 3;
    viewer.bionicSource = { pageNumber: 4, method: "ocr" };
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 2, imagePath: "" });
    expect(closeDocumentModals).toHaveBeenCalledTimes(1);
    expect(viewer).toMatchObject({ documentTextPageIndex: -1, bionicSource: null });
    reconciler.reconcile({ sessionId: "doc-b", contentGeneration: 1, imagePath: "" });
    expect(closeDocumentModals).toHaveBeenCalledTimes(2);
  });

  it("applies page renumbering to drawings of the active session only", () => {
    const { annotation, reconciler } = setup();
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    annotation.annotationsMap = { 2: [{ page_index: 2 }] };
    const mapPageIndex = (index) => (index === 2 ? 1 : -1);

    expect(reconciler.applyPageMutation("doc-b", { mapPageIndex })).toBe(false);
    expect(annotation.annotationsMap).toEqual({ 2: [{ page_index: 2 }] });

    expect(reconciler.applyPageMutation("doc-a", { mapPageIndex })).toBe(true);
    expect(annotation.annotationsMap).toEqual({ 1: [{ page_index: 1 }] });
  });

  it("H11 & M21: cancels AI and reconciles form/compare stores on session or generation change", () => {
    const viewer = { documentTextContext: "", documentTextPageIndex: -1, bionicText: "", bionicSource: null };
    const annotation = { annotationsMap: {}, isDrawing: false, currentPoints: [], currentAnnoItem: null };
    const aiController = { cancelActiveRequest: vi.fn() };
    const formDrafts = { bindSession: vi.fn(), reconcileGeneration: vi.fn() };
    const formCommits = { reconcileContext: vi.fn() };
    const formDesign = { reconcileContext: vi.fn() };
    const documentCompareState = { reset: vi.fn() };
    const reconciler = createDocumentScopedStateReconciler({
      viewer, annotation, aiController, formDrafts, formCommits, formDesign, documentCompareState,
    });

    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 2, imagePath: "" });
    reconciler.reconcile({ sessionId: null, contentGeneration: 0, imagePath: "/photo.png" });

    expect(aiController.cancelActiveRequest).toHaveBeenCalledTimes(3);
    expect(documentCompareState.reset).toHaveBeenCalledTimes(3);
    expect(formDrafts.bindSession).toHaveBeenLastCalledWith("");
    expect(formDrafts.reconcileGeneration).toHaveBeenCalledTimes(1);
    expect(formDrafts.reconcileGeneration).toHaveBeenCalledWith(2);
    expect(formCommits.reconcileContext).toHaveBeenLastCalledWith({ sessionId: "", contentGeneration: 0 });
    expect(formDesign.reconcileContext).toHaveBeenLastCalledWith({ sessionId: "", contentGeneration: 0 });
  });

  it("remaps form drafts and resets form design state on page mutations, cancelling pending commits when drafts empty", () => {
    const viewer = { documentTextContext: "", documentTextPageIndex: -1, bionicText: "", bionicSource: null };
    const annotation = { annotationsMap: { 0: [{ page_index: 0 }], 2: [{ page_index: 2 }] }, isDrawing: false, currentPoints: [], currentAnnoItem: null };
    let draftCount = 1;
    const formDrafts = {
      bindSession: vi.fn(),
      reconcileGeneration: vi.fn(),
      get count() { return draftCount; },
      remapPages: vi.fn((map) => {
        if (map(0) < 0) draftCount = 0;
        return true;
      }),
    };
    const formCommits = { reconcileContext: vi.fn(), cancelPending: vi.fn() };
    const formDesign = { reconcileContext: vi.fn(), remapPages: vi.fn() };
    const reconciler = createDocumentScopedStateReconciler({
      viewer, annotation, formDrafts, formCommits, formDesign,
    });

    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });

    // Insert 2 pages after page 0 (0 stays 0, 2 shifts to 4): draft survives, pending commit not cancelled.
    const insertMap = (idx) => (idx === 0 ? 0 : idx + 2);
    expect(reconciler.applyPageMutation("doc-a", { mapPageIndex: insertMap })).toBe(true);
    expect(formDrafts.remapPages).toHaveBeenCalledWith(insertMap);
    expect(formDesign.remapPages).toHaveBeenCalledWith(insertMap);
    expect(formCommits.cancelPending).not.toHaveBeenCalled();

    // Replace page 0 (0 -> -1): draft is dropped (count becomes 0) -> pending commit cancelled.
    const replaceMap = (idx) => (idx === 0 ? -1 : idx);
    expect(reconciler.applyPageMutation("doc-a", { mapPageIndex: replaceMap })).toBe(true);
    expect(formDrafts.remapPages).toHaveBeenCalledWith(replaceMap);
    expect(formDesign.remapPages).toHaveBeenCalledWith(replaceMap);
    expect(formCommits.cancelPending).toHaveBeenCalledTimes(1);
  });

  it("resets structured bionicReading state on document switch and contentGeneration change", () => {
    const viewer = {
      documentTextContext: "",
      documentTextPageIndex: -1,
      documentTextImageKey: "",
      bionicText: "",
      bionicSource: null,
      bionicReading: { mode: "all", pages: [{ pageNumber: 1, text: "A" }], loadedCount: 1, hasMore: true },
    };
    const annotation = { annotationsMap: {}, isDrawing: false, currentPoints: [], currentAnnoItem: null };
    const reconciler = createDocumentScopedStateReconciler({ viewer, annotation });

    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 1, imagePath: "" });
    viewer.bionicReading = { mode: "all", pages: [{ pageNumber: 1, text: "A" }], loadedCount: 1, hasMore: true };
    reconciler.reconcile({ sessionId: "doc-a", contentGeneration: 2, imagePath: "" });
    expect(viewer.bionicReading).toMatchObject({ mode: "current", pages: [], loadedCount: 0, hasMore: false });
  });
});
