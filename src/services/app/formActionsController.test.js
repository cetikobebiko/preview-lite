import { describe, expect, it, vi } from "vitest";
import { createFormDraftState } from "../../stores/formDraftState.svelte.js";
import { SignatureLossDeclinedError } from "../signatureLossGuard.js";
import {
  createFormActionsController,
  formatAppearanceWarningsToast,
  formatFlattenFormToast,
  formatResetFormToast,
} from "./formActionsController.js";

function setup(overrides = {}) {
  const formDrafts = createFormDraftState();
  formDrafts.bindSession("session-1");
  const context = { isPdf: true, sessionId: "session-1", contentGeneration: 3, ...overrides.context };
  const formCommits = {
    cancelPendingAndWait: vi.fn(async () => {}),
    reconcileContext: vi.fn(),
  };
  const getFormInfo = overrides.getFormInfo ?? vi.fn(async () => ({
    form_type: "AcroForm",
    signature_count: 0,
    signatures_forbid_changes: false,
  }));
  const resetForm = overrides.resetForm ?? vi.fn(async () => ({
    snapshot: { id: "session-1", contentGeneration: 4 },
    resetCount: 5,
    skippedReadOnlyCount: 1,
    skippedSignatureCount: 0,
  }));
  const flattenForm = overrides.flattenForm ?? vi.fn(async () => ({
    snapshot: { id: "session-1", contentGeneration: 4 },
    flattenedWidgetCount: 6,
    preservedAnnotationCount: 2,
    signaturesInvalidated: false,
  }));
  const confirmDialog = overrides.confirmDialog ?? vi.fn(async () => true);
  const applyMutationSnapshot = overrides.applyMutationSnapshot ?? vi.fn(async () => {});
  const onToast = overrides.onToast ?? vi.fn();
  const onError = overrides.onError ?? vi.fn();
  const guard = overrides.guard ?? vi.fn(async (_featureId, _ctx, fn) => fn());
  const reportUnavailable = overrides.reportUnavailable ?? vi.fn(() => false);

  const controller = createFormActionsController({
    getContext: () => context,
    formDrafts,
    formCommits,
    getFormInfo,
    resetForm,
    flattenForm,
    confirmDialog,
    applyMutationSnapshot,
    guard,
    featureContext: { build: "production", platform: "macos" },
    reportUnavailable,
    onToast,
    onError,
    ...overrides,
  });

  return {
    context,
    formDrafts,
    formCommits,
    getFormInfo,
    resetForm,
    flattenForm,
    confirmDialog,
    applyMutationSnapshot,
    onToast,
    onError,
    controller,
  };
}

describe("formActionsController", () => {
  it("formats honest Turkish toasts for reset, flatten, and appearance warnings", () => {
    expect(formatResetFormToast({ resetCount: 4, skippedReadOnlyCount: 0, skippedSignatureCount: 0 }))
      .toBe("4 form alanı sıfırlandı. ⌘Z ile geri alabilirsiniz.");
    expect(formatResetFormToast({ resetCount: 3, skippedReadOnlyCount: 2, skippedSignatureCount: 1 }))
      .toContain("2 salt okunur, 1 imza alan korundu");

    expect(formatFlattenFormToast({
      flattenedWidgetCount: 7,
      preservedAnnotationCount: 3,
      signaturesInvalidated: true,
    })).toBe(
      "7 form alanı sayfa içeriğine düzleştirildi. 3 açıklama korundu. Dijital imzalar geçersiz kılındı. ⌘Z ile geri alabilirsiniz.",
    );

    expect(formatAppearanceWarningsToast([
      { undrawnChars: ["ğ", "ı"] },
      { undrawnChars: ["ı", "İ"] },
    ])).toContain("ğ, ı, İ");
    expect(formatAppearanceWarningsToast([])).toBe("");
  });

  it("resets form fields after awaiting pending commits, confirms drafts, clears overlays, and applies snapshot", async () => {
    const env = setup();
    env.formDrafts.set("name", { kind: "text", value: "Ada", target: { pageIndex: 0, annotIndex: 0 } });
    env.formDrafts.applyAppearanceWarnings(3, ["name"], [
      { pageIndex: 0, annotIndex: 0, fieldName: "name", undrawnChars: ["ğ"], storedValue: "Çağrı" },
    ]);
    env.formCommits.cancelPendingAndWait.mockImplementationOnce(async () => {
      // Simulate an in-flight fill advancing contentGeneration before reset reads it.
      env.context.contentGeneration = 4;
    });

    await env.controller.resetForm();

    expect(env.formCommits.cancelPendingAndWait).toHaveBeenCalled();
    expect(env.getFormInfo).toHaveBeenCalledWith("session-1", 4);
    expect(env.confirmDialog.mock.calls[0][0]).toContain("Kaydedilmemiş taslaklar silinecek");
    expect(env.confirmDialog.mock.calls[0][0]).toContain("⌘Z");
    expect(env.resetForm).toHaveBeenCalledWith("session-1", 4, []);
    expect(env.formDrafts.count).toBe(0);
    expect(env.formDrafts.appearanceWarnings).toEqual([]);
    expect(env.applyMutationSnapshot).toHaveBeenCalledWith({ id: "session-1", contentGeneration: 4 });
    expect(env.onToast).toHaveBeenCalledWith(expect.stringContaining("5 form alanı sıfırlandı"));
    expect(env.onToast).toHaveBeenCalledWith(expect.stringContaining("⌘Z"));
  });

  it("does not call resetForm when cancelled, XfaFull, None, or signature guard declined", async () => {
    const cancelled = setup({ confirmDialog: vi.fn(async () => false) });
    await cancelled.controller.resetForm();
    expect(cancelled.resetForm).not.toHaveBeenCalled();

    const xfa = setup({
      getFormInfo: vi.fn(async () => ({ form_type: "XfaFull", signature_count: 0, signatures_forbid_changes: false })),
    });
    await xfa.controller.resetForm();
    expect(xfa.resetForm).not.toHaveBeenCalled();
    expect(xfa.onToast).toHaveBeenCalledWith("Dinamik XFA formları sıfırlanamaz.");

    const noForm = setup({
      getFormInfo: vi.fn(async () => ({ form_type: "None", signature_count: 0, signatures_forbid_changes: false })),
    });
    await noForm.controller.resetForm();
    expect(noForm.resetForm).not.toHaveBeenCalled();
    expect(noForm.onToast).toHaveBeenCalledWith(expect.stringContaining("etkileşimli form alanı yok"));

    const sigDeclined = setup({
      resetForm: vi.fn(async () => {
        throw new SignatureLossDeclinedError();
      }),
    });
    await sigDeclined.controller.resetForm();
    expect(sigDeclined.onError).not.toHaveBeenCalled();
    expect(sigDeclined.onToast).not.toHaveBeenCalled();
  });

  it("maps typed backend reset error codes to friendly Turkish toasts", async () => {
    for (const [code, expected] of [
      ["FORM_XFA_UNSUPPORTED", "Dinamik XFA"],
      ["SESSION_FORM_RESET_NO_FIELDS", "varsayılanından farklı"],
      ["SESSION_FORM_RESET_INVALID", "etkileşimli form alanı yok"],
    ]) {
      const err = Object.assign(new Error("fail"), { code });
      const env = setup({ resetForm: vi.fn(async () => { throw err; }) });
      await env.controller.resetForm();
      expect(env.onToast).toHaveBeenCalledWith(expect.stringContaining(expected));
      expect(env.onError).not.toHaveBeenCalled();
    }
  });

  it("flattens form fields with explicit confirmation, clears drafts/overlays, and reports counts", async () => {
    const env = setup({
      flattenForm: vi.fn(async () => ({
        snapshot: { id: "session-1", contentGeneration: 5 },
        flattenedWidgetCount: 11,
        preservedAnnotationCount: 3,
        signaturesInvalidated: true,
      })),
    });
    env.formDrafts.set("name", { kind: "text", value: "draft", target: { pageIndex: 0, annotIndex: 0 } });
    env.formDrafts.applyAppearanceWarnings(3, ["name"], [
      { pageIndex: 0, annotIndex: 0, fieldName: "name", undrawnChars: ["ı"], storedValue: "Iğdır" },
    ]);

    await env.controller.flattenForm();

    expect(env.confirmDialog.mock.calls[0][0]).toContain("sabit sayfa içeriğine");
    expect(env.confirmDialog.mock.calls[0][0]).toContain("diğer açıklamalar korunur");
    expect(env.confirmDialog.mock.calls[0][0]).toContain("Kaydedilmemiş taslaklar");
    expect(env.flattenForm).toHaveBeenCalledWith("session-1", 3, []);
    expect(env.formDrafts.count).toBe(0);
    expect(env.formDrafts.appearanceWarnings).toEqual([]);
    expect(env.applyMutationSnapshot).toHaveBeenCalledWith({ id: "session-1", contentGeneration: 5 });
    expect(env.onToast).toHaveBeenCalledWith(expect.stringContaining("11 form alanı"));
    expect(env.onToast).toHaveBeenCalledWith(expect.stringContaining("3 açıklama korundu"));
    expect(env.onToast).toHaveBeenCalledWith(expect.stringContaining("Dijital imzalar geçersiz kılındı"));
  });

  it("handles flatten cancellation, XFA/None/typed errors, and session switches during confirm", async () => {
    const xfa = setup({
      getFormInfo: vi.fn(async () => ({ form_type: "XfaFull", signature_count: 0, signatures_forbid_changes: false })),
    });
    await xfa.controller.flattenForm();
    expect(xfa.flattenForm).not.toHaveBeenCalled();
    expect(xfa.onToast).toHaveBeenCalledWith("Dinamik XFA formları düzleştirilemez.");

    const noFieldsErr = Object.assign(new Error("none"), { code: "SESSION_FORM_FLATTEN_NO_FIELDS" });
    const noFields = setup({ flattenForm: vi.fn(async () => { throw noFieldsErr; }) });
    await noFields.controller.flattenForm();
    expect(noFields.onToast).toHaveBeenCalledWith("Düzleştirilecek form alanı bulunamadı.");

    // Session switches while confirm dialog is open: must abort without mutating new session.
    const switched = setup();
    switched.confirmDialog.mockImplementationOnce(async () => {
      switched.context.sessionId = "session-2";
      return true;
    });
    await switched.controller.flattenForm();
    expect(switched.flattenForm).not.toHaveBeenCalled();
  });

  it("reconciles FormInfo with stale-request protection and emits glyph-loss toast", async () => {
    let resolveFirst;
    const getFormInfo = vi.fn()
      .mockImplementationOnce(() => new Promise((r) => { resolveFirst = r; }))
      .mockResolvedValueOnce({ form_type: "XfaFull", signature_count: 0, signatures_forbid_changes: false });
    const env = setup({ getFormInfo });

    env.controller.reconcileFormInfo();
    env.context.contentGeneration = 4;
    env.controller.reconcileFormInfo();
    await vi.waitFor(() => expect(env.formDrafts.isXfaFull).toBe(true));

    // Late response from generation 3 must not overwrite generation 4's FormInfo.
    resolveFirst({ form_type: "AcroForm", signature_count: 0, signatures_forbid_changes: false });
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(env.formDrafts.isXfaFull).toBe(true);

    env.controller.handleAppearanceWarnings([{ undrawnChars: ["ğ", "ı"] }]);
    expect(env.onToast).toHaveBeenCalledWith(expect.stringContaining("ğ, ı"));
  });

  it("ignores stale FormInfo response if contentGeneration advanced before next reconcile call", async () => {
    let resolveStale;
    const getFormInfo = vi.fn(() => new Promise((r) => { resolveStale = r; }));
    const env = setup({ getFormInfo });

    env.formDrafts.setFormInfo({ form_type: "AcroForm", signature_count: 0, signatures_forbid_changes: false });
    env.controller.reconcileFormInfo();
    await Promise.resolve();
    // Generation advances (e.g., importPages applied) before the earlier getFormInfo resolves.
    env.context.contentGeneration = 4;
    resolveStale({ form_type: "None", signature_count: 0, signatures_forbid_changes: false });
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(env.formDrafts.formType).toBe("AcroForm");
  });

  it("maps DOCUMENT_SESSION_PERMISSION_DENIED and DOCUMENT_SESSION_ENCRYPTED_UNSUPPORTED to clear toasts", async () => {
    const resetDenied = Object.assign(new Error(""), { code: "DOCUMENT_SESSION_PERMISSION_DENIED" });
    const envReset = setup({ resetForm: vi.fn(async () => { throw resetDenied; }) });
    await envReset.controller.resetForm();
    expect(envReset.onToast).toHaveBeenCalledWith(expect.stringContaining("form doldurma"));
    expect(envReset.onError).not.toHaveBeenCalled();

    const flattenEncrypted = Object.assign(new Error(""), { code: "DOCUMENT_SESSION_ENCRYPTED_UNSUPPORTED" });
    const envFlattenEnc = setup({ flattenForm: vi.fn(async () => { throw flattenEncrypted; }) });
    await envFlattenEnc.controller.flattenForm();
    expect(envFlattenEnc.onToast).toHaveBeenCalledWith(expect.stringContaining("form düzleştirme desteklenmiyor"));
    expect(envFlattenEnc.onError).not.toHaveBeenCalled();

    const flattenDenied = Object.assign(new Error("İzin kapalı"), { code: "DOCUMENT_SESSION_PERMISSION_DENIED" });
    const envFlattenDenied = setup({ flattenForm: vi.fn(async () => { throw flattenDenied; }) });
    await envFlattenDenied.controller.flattenForm();
    expect(envFlattenDenied.onToast).toHaveBeenCalledWith("İzin kapalı");
    expect(envFlattenDenied.onError).not.toHaveBeenCalled();
  });
});
