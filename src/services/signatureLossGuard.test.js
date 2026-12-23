import { describe, expect, it, vi } from "vitest";
import {
  createSignatureLossGuard,
  formFlattenSignatureMessage,
  formResetSignatureMessage,
  isSignatureLossDeclined,
  signedIncrementalEditMessage,
  SignatureLossDeclinedError,
} from "./signatureLossGuard.js";

vi.mock("@tauri-apps/plugin-dialog", () => ({ confirm: vi.fn() }));
vi.mock("./backend/session.js", () => ({ getSessionFormInfo: vi.fn() }));

function guard(signatureCount, answers = []) {
  const getFormInfo = vi.fn(async () => ({ form_type: "AcroForm", signature_count: signatureCount }));
  const confirm = vi.fn(async () => answers.shift() ?? false);
  return {
    ensure: createSignatureLossGuard({ getFormInfo, confirm, message: signedIncrementalEditMessage }),
    getFormInfo,
    confirm,
  };
}

describe("signature loss guard", () => {
  it("lets unsigned documents through without asking and checks once per session", async () => {
    const { ensure, getFormInfo, confirm } = guard(0);
    await ensure("s1", 1, "Sayfa döndürme");
    await ensure("s1", 2, "Sayfa silme");
    expect(getFormInfo).toHaveBeenCalledTimes(1);
    expect(getFormInfo).toHaveBeenCalledWith("s1", 1);
    expect(confirm).not.toHaveBeenCalled();
  });

  it("asks once on a signed document, naming the operation", async () => {
    const { ensure, confirm } = guard(2, [true]);
    await ensure("s1", 3, "Açıklama ekleme");
    expect(confirm).toHaveBeenCalledWith(signedIncrementalEditMessage("Açıklama ekleme"));
    await ensure("s1", 4, "Sayfa silme");
    expect(confirm).toHaveBeenCalledTimes(1);
  });

  it("throws a recognizable cancellation when declined and asks again next time", async () => {
    const { ensure, confirm } = guard(1, [false, true]);
    const error = await ensure("s1", 1, "Sayfa silme").catch((caught) => caught);
    expect(error).toBeInstanceOf(SignatureLossDeclinedError);
    expect(isSignatureLossDeclined(error)).toBe(true);
    expect(isSignatureLossDeclined(new Error("other"))).toBe(false);
    await ensure("s1", 1, "Sayfa silme");
    expect(confirm).toHaveBeenCalledTimes(2);
  });

  it("propagates a failed signature lookup instead of guessing", async () => {
    const getFormInfo = vi.fn(async () => {
      throw new Error("worker unavailable");
    });
    const ensure = createSignatureLossGuard({
      getFormInfo,
      confirm: vi.fn(),
      message: signedIncrementalEditMessage,
    });
    await expect(ensure("s1", 1, "Sayfa döndürme")).rejects.toThrow("worker unavailable");
  });

  it("tells signed-document users an incremental edit keeps signed content", () => {
    const message = signedIncrementalEditMessage("Sayfa döndürme");
    expect(message).toContain("Sayfa döndürme belgenin sonuna eklenir");
    expect(message).toContain("imzalı içerik korunur");
    expect(message).toContain("değiştirilmiş olarak gösterir");
    expect(message).not.toContain("geçersiz");
  });

  it("asks with the guard's own message", async () => {
    const getFormInfo = vi.fn(async () => ({ signature_count: 1 }));
    const confirm = vi.fn(async () => true);
    const ensure = createSignatureLossGuard({ getFormInfo, confirm, message: signedIncrementalEditMessage });
    await ensure("s1", 1, "Açıklama ekleme");
    expect(confirm).toHaveBeenCalledWith(signedIncrementalEditMessage("Açıklama ekleme"));
  });

  it("distinguishes DocMDP P=1 reset warning and full-rewrite flatten warning, and supports remember: false", async () => {
    expect(formResetSignatureMessage("Form sıfırlama", { signatures_forbid_changes: false }))
      .toContain("imzalar korunur");
    expect(formResetSignatureMessage("Form sıfırlama", { signatures_forbid_changes: true }))
      .toContain("sertifikayı geçersiz kılar");

    const flattenMsg = formFlattenSignatureMessage();
    expect(flattenMsg).toContain("belgeyi baştan yazar");
    expect(flattenMsg).toContain("dijital imzaları geçersiz kılar");
    expect(flattenMsg).not.toContain("sonuna eklenir");

    const getFormInfo = vi.fn(async () => ({ signature_count: 1, signatures_forbid_changes: false }));
    const confirm = vi.fn(async () => true);
    const ensureFlatten = createSignatureLossGuard({
      getFormInfo,
      confirm,
      message: formFlattenSignatureMessage,
      remember: false,
    });
    await ensureFlatten("s1", 1, "Form düzleştirme");
    await ensureFlatten("s1", 2, "Form düzleştirme");
    expect(confirm).toHaveBeenCalledTimes(2);
  });
});
