import { describe, expect, it, vi } from "vitest";
import {
  createFormCommitController,
  draftToEdit,
  signatureWarning,
} from "./formCommitController.svelte.js";
import { createFormDraftState } from "./formDraftState.svelte.js";

vi.mock("../pdfState.js", () => ({ fillFormFields: vi.fn(), getFormInfo: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ confirm: vi.fn() }));

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function fillResult(contentGeneration, appearanceWarnings = []) {
  return { snapshot: { contentGeneration }, appearanceWarnings };
}

function setup({ signatureCount = 0, formType = "AcroForm", confirm = true } = {}) {
  const drafts = createFormDraftState();
  drafts.bindSession("session");
  const timers = new Map();
  let nextTimerId = 1;
  const dependencies = {
    fill: vi.fn(),
    getFormInfo: vi.fn(async () => ({ form_type: formType, signature_count: signatureCount })),
    confirmSignatureInvalidation: vi.fn(async () => confirm),
    delay: (callback) => {
      const id = nextTimerId++;
      timers.set(id, callback);
      return id;
    },
    cancelDelay: (id) => {
      timers.delete(id);
    },
  };
  const controller = createFormCommitController(drafts, dependencies);
  const flush = async () => {
    while (timers.size > 0) {
      const [[id, cb]] = timers.entries();
      timers.delete(id);
      cb();
    }
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
  };
  return { drafts, dependencies, controller, flush, timers };
}

const target = (annotIndex, pageIndex = 0) => ({ pageIndex, annotIndex });

describe("form commit controller", () => {
  it("maps every draft kind to the backend edit shape", () => {
    expect(draftToEdit("name", { kind: "text", value: "Ada", target: target(1) })).toEqual({
      pageIndex: 0, annotIndex: 1, fieldName: "name", kind: "text", text: "Ada",
    });
    expect(draftToEdit("agree", { kind: "checkbox", checked: false, target: target(2) })).toEqual({
      pageIndex: 0, annotIndex: 2, fieldName: "agree", kind: "checkbox", checked: false,
    });
    expect(draftToEdit("color", { kind: "radio", target: target(3, 2) })).toEqual({
      pageIndex: 2, annotIndex: 3, fieldName: "color", kind: "radio",
    });
    expect(draftToEdit("langs", { kind: "choice", selected: [0, 2], target: target(4) })).toEqual({
      pageIndex: 0, annotIndex: 4, fieldName: "langs", kind: "choice", selected: [0, 2],
    });
  });

  it("sends all drafts in one write and keeps a draft edited while the write was in flight", async () => {
    const { drafts, dependencies, controller, flush } = setup();
    const write = deferred();
    dependencies.fill
      .mockReturnValueOnce(write.promise)
      .mockResolvedValueOnce(fillResult(6));
    const onsessionSnapshot = vi.fn();
    drafts.set("name", { kind: "text", value: "Ada", target: target(0) });
    drafts.set("agree", { kind: "checkbox", checked: true, target: target(1) });

    controller.request({ sessionId: "session", contentGeneration: 4, onsessionSnapshot });
    await flush();
    expect(controller.status).toBe("saving");
    expect(dependencies.fill).toHaveBeenCalledTimes(1);
    expect(dependencies.fill.mock.calls[0][0]).toBe("session");
    expect(dependencies.fill.mock.calls[0][1]).toBe(4);
    expect(dependencies.fill.mock.calls[0][2].map((edit) => edit.fieldName)).toEqual(["name", "agree"]);

    // Edited during the write: must survive and be sent next with the new generation.
    drafts.set("name", { kind: "text", value: "Ada Lovelace", target: target(0) });
    controller.request({ sessionId: "session", contentGeneration: 4, onsessionSnapshot });
    await flush();
    write.resolve(fillResult(5));
    await flush();

    expect(drafts.has("agree")).toBe(false);
    expect(dependencies.fill).toHaveBeenCalledTimes(2);
    expect(dependencies.fill.mock.calls[1][1]).toBe(5);
    expect(dependencies.fill.mock.calls[1][2]).toEqual([
      { pageIndex: 0, annotIndex: 0, fieldName: "name", kind: "text", text: "Ada Lovelace" },
    ]);
    expect(drafts.count).toBe(0);
    expect(onsessionSnapshot.mock.calls).toEqual([[{ contentGeneration: 5 }], [{ contentGeneration: 6 }]]);
    expect(controller.status).toBe("idle");
  });

  it("records appearanceWarnings before snapshot callback so generation reconciliation preserves them", async () => {
    const { drafts, dependencies, controller, flush } = setup();
    const warning = {
      pageIndex: 0,
      annotIndex: 1,
      fieldName: "ad_soyad",
      undrawnChars: ["ğ", "ı", "İ"],
      storedValue: "Çağrı Yılmaz İstanbul",
    };
    dependencies.fill.mockResolvedValueOnce(fillResult(5, [warning]));
    const onAppearanceWarnings = vi.fn();
    const onsessionSnapshot = vi.fn((snapshot) => {
      // Simulate App's documentScopedState.reconcile firing immediately on snapshot apply:
      drafts.reconcileGeneration(snapshot.contentGeneration);
    });

    drafts.set("ad_soyad", { kind: "text", value: "Çağrı Yılmaz İstanbul", target: target(1) });
    controller.request({
      sessionId: "session",
      contentGeneration: 4,
      onsessionSnapshot,
      onAppearanceWarnings,
    });
    await flush();

    expect(onsessionSnapshot).toHaveBeenCalledWith({ contentGeneration: 5 });
    expect(onAppearanceWarnings).toHaveBeenCalledWith([warning]);
    expect(drafts.hasAppearanceWarning("ad_soyad")).toBe(true);
    expect(drafts.undrawnChars).toEqual(["ğ", "ı", "İ"]);

    // Subsequent clean edit of the same field clears its warning.
    dependencies.fill.mockResolvedValueOnce(fillResult(6, []));
    drafts.set("ad_soyad", { kind: "text", value: "Ada", target: target(1) });
    controller.request({
      sessionId: "session",
      contentGeneration: 5,
      onsessionSnapshot,
      onAppearanceWarnings,
    });
    await flush();

    expect(drafts.hasAppearanceWarning("ad_soyad")).toBe(false);
    expect(onAppearanceWarnings).toHaveBeenCalledTimes(1);
  });

  it("cancels pending timer and awaits an in-flight fill via cancelPendingAndWait", async () => {
    const { drafts, dependencies, controller, flush, timers } = setup();
    // 1. Cancels pending debounce before it runs
    drafts.set("a", { kind: "text", value: "1", target: target(0) });
    controller.request({ sessionId: "session", contentGeneration: 1 });
    expect(timers.size).toBe(1);
    await controller.cancelPendingAndWait();
    expect(timers.size).toBe(0);
    expect(dependencies.fill).not.toHaveBeenCalled();

    // 2. Awaits in-flight fill and suppresses any queued rerun
    const write = deferred();
    dependencies.fill.mockReturnValueOnce(write.promise);
    const onsessionSnapshot = vi.fn();
    controller.request({ sessionId: "session", contentGeneration: 1, onsessionSnapshot });
    await flush();
    expect(controller.status).toBe("saving");

    let settled = false;
    const waiter = controller.cancelPendingAndWait().then(() => {
      settled = true;
    });
    await Promise.resolve();
    expect(settled).toBe(false);

    write.resolve(fillResult(2));
    await waiter;
    expect(settled).toBe(true);
    expect(onsessionSnapshot).toHaveBeenCalledWith({ contentGeneration: 2 });
    expect(dependencies.fill).toHaveBeenCalledTimes(1);
  });

  it("refuses dynamic XfaFull documents fail-closed before calling fill", async () => {
    const { drafts, dependencies, controller, flush } = setup({ formType: "XfaFull" });
    drafts.set("x", { kind: "text", value: "test", target: target(0) });
    controller.request({ sessionId: "session", contentGeneration: 1 });
    await flush();
    expect(dependencies.fill).not.toHaveBeenCalled();
    expect(controller.status).toBe("error");
    expect(controller.error).toContain("XFA");
  });

  it("asks once before invalidating signatures and keeps drafts when declined", async () => {
    const declined = setup({ signatureCount: 1, confirm: false });
    declined.drafts.set("name", { kind: "text", value: "x", target: target(0) });
    declined.controller.request({ sessionId: "session", contentGeneration: 1 });
    await declined.flush();
    expect(declined.dependencies.confirmSignatureInvalidation).toHaveBeenCalledTimes(1);
    expect(declined.dependencies.fill).not.toHaveBeenCalled();
    expect(declined.controller.status).toBe("error");
    expect(declined.drafts.has("name")).toBe(true);

    const accepted = setup({ signatureCount: 2, confirm: true });
    accepted.dependencies.fill.mockResolvedValue(fillResult(2));
    accepted.drafts.set("name", { kind: "text", value: "x", target: target(0) });
    accepted.controller.request({ sessionId: "session", contentGeneration: 1 });
    await accepted.flush();
    accepted.drafts.set("name", { kind: "text", value: "y", target: target(0) });
    accepted.controller.request({ sessionId: "session", contentGeneration: 2 });
    await accepted.flush();
    expect(accepted.dependencies.fill).toHaveBeenCalledTimes(2);
    expect(accepted.dependencies.confirmSignatureInvalidation).toHaveBeenCalledTimes(1);
    expect(accepted.dependencies.confirmSignatureInvalidation).toHaveBeenCalledWith({
      form_type: "AcroForm",
      signature_count: 2,
    });
  });

  it("tells signed documents apart from documents certified against changes", () => {
    expect(signatureWarning({ signature_count: 1, signatures_forbid_changes: false })).toContain(
      "imzalar korunur",
    );
    expect(signatureWarning({ signature_count: 1, signatures_forbid_changes: true })).toContain(
      "sertifikayı geçersiz kılar",
    );
  });

  it("keeps drafts and reports the error when the write fails", async () => {
    const { drafts, dependencies, controller, flush } = setup();
    dependencies.fill.mockRejectedValue(new Error("'code' alanı en fazla 6 karakter kabul ediyor (MaxLen)"));
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    drafts.set("code", { kind: "text", value: "ABCDEFGH", target: target(2) });
    controller.request({ sessionId: "session", contentGeneration: 3 });
    await flush();
    expect(controller.status).toBe("error");
    expect(controller.error).toContain("MaxLen");
    expect(drafts.has("code")).toBe(true);
    errorSpy.mockRestore();
  });

  it("never sends a stale generation older than one it already learned", async () => {
    const { drafts, dependencies, controller, flush } = setup();
    dependencies.fill.mockResolvedValue(fillResult(8));
    drafts.set("a", { kind: "checkbox", checked: true, target: target(0) });
    controller.request({ sessionId: "session", contentGeneration: 7 });
    await flush();
    drafts.set("b", { kind: "checkbox", checked: true, target: target(1) });
    // The page has not re-rendered yet and still reports generation 7.
    controller.request({ sessionId: "session", contentGeneration: 7 });
    await flush();
    expect(dependencies.fill.mock.calls.map((call) => call[1])).toEqual([7, 8]);
    // An unsigned document is checked once per session.
    expect(dependencies.getFormInfo).toHaveBeenCalledTimes(1);
  });

  it("M21: drops post-await commit writes and errors when drafts moved to another session", async () => {
    const { drafts, dependencies, controller, flush } = setup();
    const write = deferred();
    dependencies.fill.mockReturnValueOnce(write.promise);
    const onsessionSnapshot = vi.fn();

    drafts.set("name", { kind: "text", value: "DocA", target: target(0) });
    controller.request({ sessionId: "session", contentGeneration: 1, onsessionSnapshot });
    await flush();
    expect(controller.status).toBe("saving");

    // User switches to DocB before fill resolves
    drafts.bindSession("session-b");
    controller.reconcileContext({ sessionId: "session-b", contentGeneration: 1 });
    drafts.set("name", { kind: "text", value: "DocB", target: target(0) });

    write.resolve(fillResult(2));
    await flush();

    // DocB's draft must not be discarded and DocA's snapshot must not fire
    expect(drafts.get("name")?.value).toBe("DocB");
    expect(onsessionSnapshot).not.toHaveBeenCalled();
    expect(controller.status).toBe("idle");
    expect(controller.error).toBe("");
  });

  it("M21: reconcileContext clears stale error state when switching documents", async () => {
    const { drafts, dependencies, controller, flush } = setup();
    dependencies.fill.mockRejectedValueOnce(new Error("Kaydedilemedi"));
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    drafts.set("x", { kind: "text", value: "1", target: target(0) });
    controller.request({ sessionId: "session", contentGeneration: 1 });
    await flush();
    expect(controller.status).toBe("error");
    expect(controller.error).toContain("Kaydedilemedi");

    drafts.bindSession("");
    controller.reconcileContext({ sessionId: "", contentGeneration: 0 });
    expect(controller.status).toBe("idle");
    expect(controller.error).toBe("");
    errorSpy.mockRestore();
  });

  it("advances pending commit generation after external page mutation and cancels if drafts were dropped", async () => {
    const { drafts, dependencies, controller, flush, timers } = setup();
    dependencies.fill.mockResolvedValueOnce(fillResult(5));

    // Pending draft on page 2 shifts to page 4 when 2 pages are inserted at start (gen 3 -> 4).
    drafts.set("shifted", { kind: "text", value: "Updated", target: target(1, 2) });
    controller.request({ sessionId: "session", contentGeneration: 3 });
    expect(timers.size).toBe(1);

    drafts.remapPages((idx) => idx + 2);
    controller.reconcileContext({ sessionId: "session", contentGeneration: 4 });
    await flush();

    expect(dependencies.fill).toHaveBeenCalledTimes(1);
    expect(dependencies.fill).toHaveBeenCalledWith("session", 4, [
      { pageIndex: 4, annotIndex: 1, fieldName: "shifted", kind: "text", text: "Updated" },
    ]);

    // Pending draft on replaced page 0 is dropped -> reconcileContext cancels timer without calling fill.
    drafts.set("gone", { kind: "text", value: "Old", target: target(0, 0) });
    controller.request({ sessionId: "session", contentGeneration: 5 });
    expect(timers.size).toBe(1);

    drafts.remapPages((idx) => (idx === 0 ? -1 : idx));
    controller.reconcileContext({ sessionId: "session", contentGeneration: 6 });
    expect(timers.size).toBe(0);
    await flush();
    expect(dependencies.fill).toHaveBeenCalledTimes(1);
  });

  it("cancels a pending debounced commit synchronously via cancelPending", async () => {
    const { drafts, dependencies, controller, flush, timers } = setup();
    drafts.set("x", { kind: "text", value: "1", target: target(0, 0) });
    controller.request({ sessionId: "session", contentGeneration: 1 });
    expect(timers.size).toBe(1);

    controller.cancelPending();
    expect(timers.size).toBe(0);
    await flush();
    expect(dependencies.fill).not.toHaveBeenCalled();
  });
});
