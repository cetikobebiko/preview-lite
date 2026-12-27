import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it, vi } from "vitest";
import {
  createMutationHistoryController,
  historyOperationLabel,
} from "./mutationHistoryController.js";

vi.mock("../backend/index.js", () => ({
  undoSessionMutation: vi.fn(),
  redoSessionMutation: vi.fn(),
}));

const EXPECTED_BACKEND_OPERATIONS = Object.freeze([
  "rotate_page",
  "delete_pages",
  "reorder_pages",
  "extract_pages",
  "insert_blank_page",
  "add_annotation",
  "add_annotation_reply",
  "delete_annotation",
  "fill_form_fields",
  "reset_form_fields",
  "flatten_form_fields",
  "author_form_fields",
  "detect_form_fields",
  "duplicate_pages",
  "insert_pages",
  "replace_pages",
  "import_xfdf",
  "set_document_metadata",
  "set_page_labels",
  "set_outline",
  "add_page_marks",
  "auto_tag",
  "set_reading_order",
  "set_page_boxes",
]);

function extractRustOperationNames() {
  const source = readFileSync(
    resolve(process.cwd(), "src-tauri/src/job_worker.rs"),
    "utf8",
  ).replace(/\r\n/g, "\n");
  const start = source.indexOf("pub fn operation_name(&self) -> &'static str");
  if (start < 0) throw new Error("MutationRecipe::operation_name not found");
  const open = source.indexOf("{", start);
  let depth = 0;
  let end = -1;
  for (let i = open; i < source.length; i += 1) {
    if (source[i] === "{") depth += 1;
    else if (source[i] === "}") {
      depth -= 1;
      if (depth === 0) {
        end = i;
        break;
      }
    }
  }
  const body = source.slice(open, end + 1);
  return [...body.matchAll(/=>\s*"([a-z0-9_]+)"/g)].map((match) => match[1]);
}

function setup(active, { saving = false } = {}) {
  const documentSession = {
    active,
    isSaveInProgress: vi.fn(() => saving),
  };
  const restore = { undo: vi.fn(), redo: vi.fn() };
  const applyMutationSnapshot = vi.fn(async (nextSnapshot) => {
    if (nextSnapshot) documentSession.active = nextSnapshot;
  });
  const onToast = vi.fn();
  const onError = vi.fn();
  const controller = createMutationHistoryController({
    documentSession,
    applyMutationSnapshot,
    onToast,
    onError,
    restore,
  });
  return { controller, documentSession, restore, applyMutationSnapshot, onToast, onError };
}

const session = (overrides = {}) => ({
  id: "s1",
  contentGeneration: 4,
  undoOperation: "rotate_page",
  redoOperation: null,
  ...overrides,
});

describe("mutation history controller", () => {
  it("undoes through the backend, applies the snapshot like a mutation and names the step", async () => {
    const { controller, restore, applyMutationSnapshot, onToast } = setup(session());
    const snapshot = { id: "s1", contentGeneration: 5 };
    restore.undo.mockResolvedValueOnce(snapshot);

    await expect(controller.undo()).resolves.toBe(true);

    expect(restore.undo).toHaveBeenCalledWith("s1", 4);
    expect(applyMutationSnapshot).toHaveBeenCalledWith(snapshot);
    expect(onToast).toHaveBeenCalledWith("Geri alındı: Sayfa döndürme");
  });

  it("redoes with the redo operation's name", async () => {
    const { controller, restore, onToast } = setup(session({ undoOperation: null, redoOperation: "add_annotation" }));
    restore.redo.mockResolvedValueOnce({ id: "s1", contentGeneration: 5 });
    await expect(controller.redo()).resolves.toBe(true);
    expect(restore.redo).toHaveBeenCalledWith("s1", 4);
    expect(onToast).toHaveBeenCalledWith("Yinelendi: Açıklama ekleme");
  });

  it("undoes and redoes persisted history on a freshly reopened clean session", async () => {
    const reopened = session({
      id: "reopened-1",
      dirty: false,
      contentGeneration: 1,
      undoOperation: "set_page_labels",
      redoOperation: "add_page_marks",
    });
    const { controller, documentSession, restore, applyMutationSnapshot, onToast } = setup(reopened);

    const afterUndo = {
      id: "reopened-1",
      dirty: true,
      contentGeneration: 2,
      undoOperation: "flatten_form_fields",
      redoOperation: "set_page_labels",
    };
    const afterRedo = {
      id: "reopened-1",
      dirty: false,
      contentGeneration: 3,
      undoOperation: "set_page_labels",
      redoOperation: "add_page_marks",
    };
    const afterSecondRedo = {
      id: "reopened-1",
      dirty: true,
      contentGeneration: 4,
      undoOperation: "add_page_marks",
      redoOperation: null,
    };

    restore.undo.mockResolvedValueOnce(afterUndo);
    restore.redo.mockResolvedValueOnce(afterRedo).mockResolvedValueOnce(afterSecondRedo);

    await expect(controller.undo()).resolves.toBe(true);
    expect(restore.undo).toHaveBeenCalledWith("reopened-1", 1);
    expect(applyMutationSnapshot).toHaveBeenNthCalledWith(1, afterUndo);
    expect(onToast).toHaveBeenNthCalledWith(1, "Geri alındı: Sayfa etiketi düzenleme");
    expect(documentSession.active.dirty).toBe(true);

    await expect(controller.redo()).resolves.toBe(true);
    expect(restore.redo).toHaveBeenNthCalledWith(1, "reopened-1", 2);
    expect(applyMutationSnapshot).toHaveBeenNthCalledWith(2, afterRedo);
    expect(onToast).toHaveBeenNthCalledWith(2, "Yinelendi: Sayfa etiketi düzenleme");
    expect(documentSession.active.dirty).toBe(false);

    await expect(controller.redo()).resolves.toBe(true);
    expect(restore.redo).toHaveBeenNthCalledWith(2, "reopened-1", 3);
    expect(applyMutationSnapshot).toHaveBeenNthCalledWith(3, afterSecondRedo);
    expect(onToast).toHaveBeenNthCalledWith(3, "Yinelendi: Sayfa işaretleri");
  });

  it("does not call the backend when there is nothing to restore", async () => {
    const { controller, restore, onToast } = setup(session({ undoOperation: null }));
    await expect(controller.undo()).resolves.toBe(false);
    await expect(controller.redo()).resolves.toBe(false);
    expect(restore.undo).not.toHaveBeenCalled();
    expect(restore.redo).not.toHaveBeenCalled();
    expect(onToast).toHaveBeenCalledWith("Geri alınacak adım yok.");
    expect(onToast).toHaveBeenCalledWith("Yinelenecek adım yok.");
  });

  it("waits for a running save and for its own previous request", async () => {
    const saving = setup(session(), { saving: true });
    await expect(saving.controller.undo()).resolves.toBe(false);
    expect(saving.restore.undo).not.toHaveBeenCalled();

    const { controller, restore } = setup(session());
    let release;
    restore.undo.mockReturnValueOnce(new Promise((resolve) => { release = resolve; }));
    const first = controller.undo();
    await expect(controller.undo()).resolves.toBe(false);
    release({ id: "s1", contentGeneration: 5 });
    await expect(first).resolves.toBe(true);
    expect(restore.undo).toHaveBeenCalledTimes(1);
  });

  it("reports a backend failure without applying anything", async () => {
    const { controller, restore, applyMutationSnapshot, onError } = setup(session());
    restore.undo.mockRejectedValueOnce(new Error("Geçmiş dosyası kayıtlı içerikle eşleşmiyor"));
    await expect(controller.undo()).resolves.toBe(false);
    expect(applyMutationSnapshot).not.toHaveBeenCalled();
    expect(onError).toHaveBeenCalledWith("Geri alma başarısız: Geçmiş dosyası kayıtlı içerikle eşleşmiyor");
  });

  it("ignores requests without an active PDF session", async () => {
    const { controller, restore } = setup(null);
    await expect(controller.undo()).resolves.toBe(false);
    expect(restore.undo).not.toHaveBeenCalled();
  });

  it("names every backend MutationRecipe::operation_name value and falls back for unknown ones", () => {
    const rustOperationNames = extractRustOperationNames();
    expect([...rustOperationNames].sort()).toEqual([...EXPECTED_BACKEND_OPERATIONS].sort());

    for (const operation of rustOperationNames) {
      const label = historyOperationLabel(operation);
      expect(label, `missing Turkish label for ${operation}`).not.toBe("Son değişiklik");
      expect(label.trim().length).toBeGreaterThan(0);
    }

    expect(historyOperationLabel("add_annotation_reply")).toBe("Açıklama yanıtı ekleme");
    expect(historyOperationLabel("reset_form_fields")).toBe("Formu sıfırlama");
    expect(historyOperationLabel("flatten_form_fields")).toBe("Formu düzleştirme");
    expect(historyOperationLabel("duplicate_pages")).toBe("Sayfa çoğaltma");
    expect(historyOperationLabel("insert_pages")).toBe("Dosyadan sayfa ekleme");
    expect(historyOperationLabel("replace_pages")).toBe("Sayfa değiştirme");
    expect(historyOperationLabel("import_xfdf")).toBe("XFDF/FDF içe aktarma");
    expect(historyOperationLabel("set_document_metadata")).toBe("Meta veri düzenleme");
    expect(historyOperationLabel("set_page_labels")).toBe("Sayfa etiketi düzenleme");
    expect(historyOperationLabel("set_outline")).toBe("Yer imi düzenleme");
    expect(historyOperationLabel("add_page_marks")).toBe("Sayfa işaretleri");
    expect(historyOperationLabel("something_new")).toBe("Son değişiklik");
  });
});
