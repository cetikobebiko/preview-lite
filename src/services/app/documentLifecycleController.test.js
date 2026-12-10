import { describe, expect, it, vi } from "vitest";
import { createDocumentSessionStore } from "../../stores/documentSession.svelte.js";
import { createDocumentLifecycleController } from "./documentLifecycleController.js";
import { createMutationHistoryController } from "./mutationHistoryController.js";

const backendMocks = vi.hoisted(() => ({
  saveDocumentSession: vi.fn(),
  saveDocumentSessionAs: vi.fn(),
}));

vi.mock("../backend/index.js", () => ({
  saveDocumentSession: backendMocks.saveDocumentSession,
  saveDocumentSessionAs: backendMocks.saveDocumentSessionAs,
  undoSessionMutation: vi.fn(),
  redoSessionMutation: vi.fn(),
}));

describe("document lifecycle controller", () => {
  it("keeps one password resolver and dismisses a superseded prompt", async () => {
    const prompts = [];
    const dismissals = [];
    const controller = createDocumentLifecycleController({
      documentSession: {}, applySnapshot: () => true, chooseSavePath: async () => null,
      askSaveConflict: async () => false, getDefaultFileName: () => "document.pdf",
      onPasswordPrompt: (payload) => prompts.push(payload),
      onPasswordDismiss: (payload) => dismissals.push(payload),
    });
    const first = controller.requestPassword({ attemptId: 1, path: "first.pdf" });
    const second = controller.requestPassword({ attemptId: 2, path: "second.pdf" });
    expect(await first).toBe(false);
    expect(prompts).toEqual([
      { attemptId: 1, candidateName: "first.pdf", error: "" },
      { attemptId: 2, candidateName: "second.pdf", error: "" },
    ]);
    expect(dismissals).toContainEqual({ attemptId: 1 });
    expect(controller.submitPassword("stale", 1)).toBe(false);
    expect(controller.submitPassword("secret", 2)).toBe(true);
    await expect(second).resolves.toBe("secret");
  });

  it("keeps authentication errors scoped to the authoritative attempt", async () => {
    const errors = [];
    const prompts = [];
    const controller = createDocumentLifecycleController({
      documentSession: {}, applySnapshot: () => true, chooseSavePath: async () => null,
      askSaveConflict: async () => false, getDefaultFileName: () => "document.pdf",
      onPasswordPrompt: (payload) => prompts.push(payload),
      onPasswordError: (payload) => errors.push(payload),
    });

    const firstPrompt = controller.requestPassword({ attemptId: 4, path: "/tmp/candidate.pdf" });
    expect(controller.submitPassword("wrong", 4)).toBe(true);
    await expect(firstPrompt).resolves.toBe("wrong");
    expect(controller.reportPasswordError({ attemptId: 3 })).toBe(false);
    expect(controller.reportPasswordError({ attemptId: 4 })).toBe(true);
    expect(errors).toEqual([{
      attemptId: 4,
      candidateName: "candidate.pdf",
      error: "Parola geçersiz. Yeniden deneyin.",
    }]);

    const retry = controller.requestPassword({ attemptId: 4, path: "/tmp/candidate.pdf" });
    expect(prompts.at(-1).error).toBe("Parola geçersiz. Yeniden deneyin.");
    expect(controller.cancelPassword(9)).toBe(false);
    expect(controller.cancelPassword(4)).toBe(true);
    await expect(retry).resolves.toBe(false);
  });

  it("does not invent a document identity when no session is active", async () => {
    const session = { activeSessionId: null, stateRevision: 4 };
    const controller = createDocumentLifecycleController({
      documentSession: session, applySnapshot: () => true, chooseSavePath: async () => null,
      askSaveConflict: async () => false, getDefaultFileName: () => "document.pdf",
    });
    const result = await controller.save();
    expect(result.status).toBe("unavailable");
  });

  it("M19: acquires save lock across save/saveAs, blocks concurrent save and undo, and clears error on success", async () => {
    const documentSession = createDocumentSessionStore();
    documentSession.commitCandidate({
      id: "doc-1",
      lifecycle: "open",
      contentGeneration: 1,
      stateRevision: 1,
      dirty: true,
      displayPath: "/doc.pdf",
      fileName: "doc.pdf",
      undoOperation: "rotate_page",
    });

    let resolveSave;
    backendMocks.saveDocumentSession.mockImplementationOnce(
      () => new Promise((resolve) => { resolveSave = resolve; }),
    );
    const onSaved = vi.fn();
    const onError = vi.fn();
    const onClearError = vi.fn();
    const controller = createDocumentLifecycleController({
      documentSession,
      applySnapshot: (snap) => documentSession.applySnapshot(snap),
      chooseSavePath: vi.fn(async () => "/saved-copy.pdf"),
      askSaveConflict: vi.fn(async () => true),
      getDefaultFileName: () => "doc.pdf",
      onSaved,
      onError,
      onClearError,
    });
    const history = createMutationHistoryController({
      documentSession,
      applyMutationSnapshot: vi.fn(),
      onToast: vi.fn(),
      onError: vi.fn(),
      restore: { undo: vi.fn(), redo: vi.fn() },
    });

    const inFlight = controller.save();
    expect(documentSession.isSaveInProgress("doc-1")).toBe(true);
    await expect(controller.save()).resolves.toEqual({ status: "busy" });
    await expect(controller.saveAs()).resolves.toEqual({ status: "busy" });
    await expect(history.undo()).resolves.toBe(false);

    resolveSave({
      id: "doc-1",
      lifecycle: "open",
      contentGeneration: 1,
      stateRevision: 2,
      dirty: false,
      displayPath: "/doc.pdf",
      fileName: "doc.pdf",
    });
    await expect(inFlight).resolves.toMatchObject({ status: "saved" });
    expect(documentSession.isSaveInProgress("doc-1")).toBe(false);
    expect(onClearError).toHaveBeenCalledTimes(1);

    // Conflict recovery into fallback saveAs clears error and releases lock cleanly
    const conflictErr = Object.assign(new Error("conflict"), { code: "DOCUMENT_SESSION_CONFLICT" });
    backendMocks.saveDocumentSession.mockRejectedValueOnce(conflictErr);
    backendMocks.saveDocumentSessionAs.mockResolvedValueOnce({
      id: "doc-1",
      lifecycle: "open",
      contentGeneration: 1,
      stateRevision: 3,
      dirty: false,
      displayPath: "/saved-copy.pdf",
      fileName: "saved-copy.pdf",
    });
    await expect(controller.save()).resolves.toMatchObject({ status: "saved" });
    expect(documentSession.isSaveInProgress("doc-1")).toBe(false);
    expect(onError).toHaveBeenCalledWith({ kind: "save", error: conflictErr });
    expect(onClearError).toHaveBeenCalledTimes(2);
    expect(onSaved).toHaveBeenLastCalledWith(expect.objectContaining({ kind: "save_as" }));
  });
});
