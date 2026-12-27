import { describe, expect, it, vi } from "vitest";
import { createFormDesignState, formDesignErrorMessage, isFormTool } from "./formDesignState.svelte.js";
import { SignatureLossDeclinedError } from "../services/signatureLossGuard.js";

vi.mock("../pdfState.js", () => ({ authorFormFields: vi.fn(), detectFormFields: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ confirm: vi.fn() }));
vi.mock("../services/backend/session.js", () => ({ getSessionFormInfo: vi.fn() }));

function setup() {
  const author = vi.fn(async () => ({ contentGeneration: 8 }));
  const detect = vi.fn(async () => ({ contentGeneration: 9 }));
  const ensureSigned = vi.fn(async () => {});
  const design = createFormDesignState({ author, detect, ensureSigned });
  const onsessionSnapshot = vi.fn();
  const widget = { annot_index: 3, field_name: "Email", kind: "Text" };
  const select = () =>
    design.select({ sessionId: "s", contentGeneration: 7, pageIndex: 1, widget, onsessionSnapshot });
  return { design, author, detect, ensureSigned, onsessionSnapshot, select };
}

describe("form design state", () => {
  it("recognizes only form tools", () => {
    expect(isFormTool("form-text")).toBe(true);
    expect(isFormTool("form-date")).toBe(true);
    expect(isFormTool("form-button")).toBe(true);
    expect(isFormTool("form-signature")).toBe(true);
    expect(isFormTool("pointer")).toBe(false);
    expect(isFormTool("highlight")).toBe(false);
  });

  it("adds a field, reports the snapshot and asks the page to select the newest widget", async () => {
    const { design, author, ensureSigned, onsessionSnapshot } = setup();
    const op = { op: "add", pageIndex: 0, normalizedRect: { x: 0.1, y: 0.1, width: 0.2, height: 0.03 }, field: { kind: "checkbox" }, name: null };
    await design.add({ sessionId: "s", contentGeneration: 7, onsessionSnapshot }, op);
    expect(ensureSigned).toHaveBeenCalledWith("s", 7, "Form alanı değişikliği");
    expect(author).toHaveBeenCalledWith("s", 7, [op]);
    expect(onsessionSnapshot).toHaveBeenCalledWith({ contentGeneration: 8 });
    expect(design.pendingSelect).toEqual({ sessionId: "s", pageIndex: 0, newest: true });
  });

  it("detects fields on every page as one guarded mutation", async () => {
    const { design, author, detect, ensureSigned, onsessionSnapshot, select } = setup();
    select();
    await expect(design.detect({ sessionId: "s", contentGeneration: 7, onsessionSnapshot })).resolves.toEqual({ contentGeneration: 9 });
    expect(ensureSigned).toHaveBeenCalledWith("s", 7, "Form alanı değişikliği");
    expect(detect).toHaveBeenCalledWith("s", 7, []);
    expect(author).not.toHaveBeenCalled();
    expect(onsessionSnapshot).toHaveBeenCalledWith({ contentGeneration: 9 });
    expect(design.selection).toBeNull();
    expect(design.pendingSelect).toBeNull();

    detect.mockRejectedValueOnce(new Error("Seçilen sayfalarda eklenecek form alanı bulunamadı"));
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    await expect(design.detect({ sessionId: "s", contentGeneration: 9, onsessionSnapshot }, [2])).resolves.toBeNull();
    expect(detect).toHaveBeenLastCalledWith("s", 9, [2]);
    expect(design.error).toContain("bulunamadı");
    expect(design.busy).toBe(false);
    errorSpy.mockRestore();
  });

  it("shows a worker preflight error as its own message", () => {
    const wrapped = "Mutation worker hatası: Mutation worker işlemi başarısız: DOCUMENT_IO_ERROR "
      + "operation=detect_form_fields stage=preflight state=original_preserved: "
      + "Seçilen sayfalarda eklenecek form alanı bulunamadı";
    expect(formDesignErrorMessage(new Error(wrapped))).toBe("Seçilen sayfalarda eklenecek form alanı bulunamadı");
    const commit = "Mutation worker hatası: DOCUMENT_IO_ERROR operation=author_form_fields stage=commit "
      + "state=original_preserved: rename failed";
    expect(formDesignErrorMessage(new Error(commit))).toBe(commit);
    expect(formDesignErrorMessage(new Error("'Email' adında bir alan zaten var"))).toBe("'Email' adında bir alan zaten var");
    expect(formDesignErrorMessage(null)).toBe("Form alanı değiştirilemedi.");
  });

  it("builds move, set_props and delete ops for the selected widget", async () => {
    const { design, author, select } = setup();
    select();
    const rect = { x: 0.2, y: 0.2, width: 0.3, height: 0.04 };
    await design.moveSelected(rect);
    expect(author).toHaveBeenLastCalledWith("s", 7, [
      { op: "move", pageIndex: 1, annotIndex: 3, fieldName: "Email", normalizedRect: rect },
    ]);
    expect(design.pendingSelect).toEqual({ sessionId: "s", pageIndex: 1, fieldName: "Email" });
    expect(design.selection).toBeNull();

    select();
    await design.updateSelected({ name: "Eposta", required: true });
    expect(author).toHaveBeenLastCalledWith("s", 7, [
      { op: "set_props", pageIndex: 1, annotIndex: 3, fieldName: "Email", props: { name: "Eposta", required: true } },
    ]);
    expect(design.pendingSelect.fieldName).toBe("Eposta");

    select();
    await design.deleteSelected();
    expect(author).toHaveBeenLastCalledWith("s", 7, [
      { op: "delete", pageIndex: 1, annotIndex: 3, fieldName: "Email" },
    ]);
    expect(design.pendingSelect).toBeNull();
  });

  it("keeps the selection and reports the error when the write fails", async () => {
    const { design, author, select } = setup();
    author.mockRejectedValueOnce(new Error("'Email' adında bir alan zaten var"));
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    select();
    await design.updateSelected({ name: "Email2" });
    expect(design.error).toContain("zaten var");
    expect(design.selection.widget.field_name).toBe("Email");
    expect(design.busy).toBe(false);
    errorSpy.mockRestore();
  });

  it("treats a declined signature warning as a silent cancel", async () => {
    const { design, author, ensureSigned, select } = setup();
    ensureSigned.mockRejectedValueOnce(new SignatureLossDeclinedError());
    select();
    await design.deleteSelected();
    expect(author).not.toHaveBeenCalled();
    expect(design.error).toBe("");
  });

  it("M21: reconciles selection, pendingSelect, and error on document or generation change", async () => {
    const { design, author, select, onsessionSnapshot } = setup();
    author.mockRejectedValueOnce(new Error("Alan hatası"));
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    select();
    await design.updateSelected({ name: "Bad" });
    expect(design.error).toContain("Alan hatası");
    expect(design.selection).not.toBeNull();

    // Switching to another document or image clears selection, pendingSelect, and error
    design.reconcileContext({ sessionId: "doc-b", contentGeneration: 1 });
    expect(design.selection).toBeNull();
    expect(design.pendingSelect).toBeNull();
    expect(design.error).toBe("");

    // Same-session generation bump preserves pendingSelect for newly added widget while clearing stale selection
    author.mockResolvedValueOnce({ contentGeneration: 2 });
    await design.add({ sessionId: "doc-b", contentGeneration: 1, onsessionSnapshot }, { op: "add", pageIndex: 0 });
    expect(design.pendingSelect).toEqual({ sessionId: "doc-b", pageIndex: 0, newest: true });
    design.reconcileContext({ sessionId: "doc-b", contentGeneration: 2 });
    expect(design.pendingSelect).toEqual({ sessionId: "doc-b", pageIndex: 0, newest: true });

    // Switching to empty/image state clears pendingSelect too
    design.reconcileContext({ sessionId: "", contentGeneration: 0 });
    expect(design.pendingSelect).toBeNull();
    errorSpy.mockRestore();
  });

  it("supports multi-select, batched moveMany, multi-delete, duplicate, and tab order ops", async () => {
    const { design, author, onsessionSnapshot } = setup();
    const ctx = { sessionId: "s", contentGeneration: 7, onsessionSnapshot };
    const w0 = { annot_index: 0, field_name: "A", kind: "Text", normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.04 } };
    const w1 = { annot_index: 1, field_name: "B", kind: "Text", normalized_rect: { x: 0.4, y: 0.2, width: 0.2, height: 0.04 } };

    design.toggleSelect(ctx, 0, w0);
    design.toggleSelect(ctx, 0, w1);
    expect(design.selectedCount).toBe(2);
    expect(design.selectedWidgets.map((w) => w.annot_index)).toEqual([0, 1]);

    const moveOps = [
      { op: "move", pageIndex: 0, annotIndex: 0, fieldName: "A", normalizedRect: { x: 0.1, y: 0.15, width: 0.2, height: 0.04 } },
      { op: "move", pageIndex: 0, annotIndex: 1, fieldName: "B", normalizedRect: { x: 0.4, y: 0.15, width: 0.2, height: 0.04 } },
    ];
    await design.moveMany(moveOps);
    expect(author).toHaveBeenLastCalledWith("s", 7, moveOps);
    expect(design.pendingSelect).toEqual({
      sessionId: "s",
      pageIndex: 0,
      annotIndices: [0, 1],
      primaryAnnotIndex: 0,
    });

    design.selectMany(ctx, 0, [w0, w1]);
    await design.deleteSelected();
    expect(author).toHaveBeenLastCalledWith("s", 7, [
      { op: "delete", pageIndex: 0, annotIndex: 0, fieldName: "A" },
      { op: "delete", pageIndex: 0, annotIndex: 1, fieldName: "B" },
    ]);

    design.select({ ...ctx, pageIndex: 0, widget: w0 });
    await design.duplicateSelected([1, 2], "unique");
    expect(author).toHaveBeenLastCalledWith("s", 7, [
      { op: "duplicate", pageIndex: 0, annotIndex: 0, fieldName: "A", targetPages: [1, 2], naming: "unique" },
    ]);

    design.registerPageData({ ...ctx, pageIndex: 0, widgets: [w0, w1], tabOrder: "R" });
    expect(design.activePage?.tabOrder).toBe("R");

    await design.setPageTabOrder(design.activePage, "C");
    expect(author).toHaveBeenLastCalledWith("s", 7, [
      { op: "set_page_tab_order", pageIndex: 0, tabOrder: "C" },
    ]);

    await design.setPageTabOrder(design.activePage, null);
    expect(author).toHaveBeenLastCalledWith("s", 7, [
      { op: "set_page_tab_order", pageIndex: 0, tabOrder: null },
    ]);

    await design.reorderPageWidgets(design.activePage, [1, 0]);
    expect(author).toHaveBeenLastCalledWith("s", 7, [
      { op: "reorder_page_widgets", pageIndex: 0, widgetAnnotIndices: [1, 0] },
    ]);
  });

  it("clears stale selection, pendingSelect, and page cache on page mutation remapPages", async () => {
    const { design, onsessionSnapshot } = setup();
    const ctx = { sessionId: "s", contentGeneration: 7, onsessionSnapshot };
    const w0 = { annot_index: 0, field_name: "A", kind: "Text" };
    design.registerPageData({ ...ctx, pageIndex: 1, widgets: [w0], tabOrder: "R" });
    await design.add(ctx, { op: "add", pageIndex: 1 });
    design.select({ ...ctx, pageIndex: 1, widget: w0 });
    expect(design.selection).not.toBeNull();
    expect(design.pendingSelect).not.toBeNull();
    expect(design.getPageData(1)).not.toBeNull();

    // Shift page 1 -> 3 (e.g. 2 pages inserted at start)
    design.remapPages((idx) => idx + 2);
    expect(design.selection).toBeNull();
    expect(design.pendingSelect).toBeNull();
    expect(design.getPageData(1)).toBeNull();
    expect(design.error).toBe("");

    // Replace active page -> falls back cleanly without throwing
    design.remapPages(() => -1);
    expect(design.selection).toBeNull();
    expect(design.activePage).toBeNull();
  });
});
