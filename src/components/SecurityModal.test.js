import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";

const dialogMocks = vi.hoisted(() => ({ save: vi.fn() }));
const sessionMocks = vi.hoisted(() => ({
  getSessionFormInfo: vi.fn(),
  saveSessionSecurityCopy: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);
vi.mock("../services/backend/session.js", () => sessionMocks);

import SecurityModal from "./SecurityModal.svelte";

// The backend values mirror document_security::tests and the session command test:
// sanitization/signature.pdf → signature_count 1 / signaturesInvalidated true,
// minimal.pdf → 0 / false.
const SIGNED = { info: { form_type: "AcroForm", signature_count: 1 }, report: { signaturesInvalidated: true } };
const UNSIGNED = { info: { form_type: "None", signature_count: 0 }, report: { signaturesInvalidated: false } };
const NOTE = /Bu belge dijital imza içeriyor\. Kopya baştan yazılır/;

describe("SecurityModal signatures", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    vi.clearAllMocks();
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    dialogMocks.save.mockResolvedValue("/çıktı/belge_korumasiz.pdf");
  });

  afterEach(() => {
    cleanup();
    Element.prototype.animate = originalAnimate;
  });

  function renderModal(document) {
    sessionMocks.getSessionFormInfo.mockResolvedValue(document.info);
    sessionMocks.saveSessionSecurityCopy.mockResolvedValue(document.report);
    const onsaved = vi.fn();
    render(SecurityModal, { props: { sessionId: "session-1", contentGeneration: 2, fileName: "belge.pdf", onsaved, onclose: vi.fn() } });
    return { onsaved };
  }

  it.each(["Parola ile koru", "Güvenliği kaldır"])("warns before saving a signed document (%s)", async (mode) => {
    renderModal(SIGNED);
    await fireEvent.click(screen.getByRole("button", { name: mode }));
    expect(await screen.findByText(NOTE)).toBeTruthy();
    expect(sessionMocks.getSessionFormInfo).toHaveBeenCalledWith("session-1", 2);
  });

  it("shows no note for an unsigned document", async () => {
    renderModal(UNSIGNED);
    await waitFor(() => expect(sessionMocks.getSessionFormInfo).toHaveBeenCalled());
    await Promise.resolve();
    expect(screen.queryByText(NOTE)).toBeNull();
  });

  it.each([
    ["signed", SIGNED, "Korumasız kopya kaydedildi. Belgedeki dijital imzalar kopyada geçersizdir."],
    ["unsigned", UNSIGNED, "Korumasız kopya kaydedildi."],
  ])("reports the backend's signature result after saving (%s)", async (_label, document, message) => {
    const { onsaved } = renderModal(document);
    await fireEvent.click(screen.getByRole("button", { name: "Güvenliği kaldır" }));
    await fireEvent.click(screen.getByRole("button", { name: "Kopyayı kaydet…" }));
    await waitFor(() => expect(onsaved).toHaveBeenCalledWith(message));
    expect(sessionMocks.saveSessionSecurityCopy).toHaveBeenCalledWith("session-1", 2, { op: "remove" }, "/çıktı/belge_korumasiz.pdf");
  });

  it("clears user and owner password inputs immediately after IPC invocation (even on failure)", async () => {
    sessionMocks.getSessionFormInfo.mockResolvedValue(UNSIGNED.info);
    sessionMocks.saveSessionSecurityCopy.mockRejectedValue(new Error("Yazma hatası"));
    render(SecurityModal, { props: { sessionId: "session-1", contentGeneration: 2, fileName: "belge.pdf", onsaved: vi.fn(), onclose: vi.fn() } });

    const userInput = screen.getByLabelText("Açma parolası (isteğe bağlı)");
    const userConfirm = screen.getByLabelText("Açma parolası (tekrar)");
    const ownerInput = screen.getByLabelText("İzin parolası");
    const ownerConfirm = screen.getByLabelText("İzin parolası (tekrar)");

    await fireEvent.input(userInput, { target: { value: "UserSecret!123" } });
    await fireEvent.input(userConfirm, { target: { value: "UserSecret!123" } });
    await fireEvent.input(ownerInput, { target: { value: "OwnerSecret!456" } });
    await fireEvent.input(ownerConfirm, { target: { value: "OwnerSecret!456" } });

    await fireEvent.click(screen.getByRole("button", { name: "Kopyayı kaydet…" }));

    await waitFor(() => expect(sessionMocks.saveSessionSecurityCopy).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toContain("Yazma hatası"));
    expect(userInput.value).toBe("");
    expect(userConfirm.value).toBe("");
    expect(ownerInput.value).toBe("");
    expect(ownerConfirm.value).toBe("");
  });

  it("clears password inputs when closing the modal", async () => {
    sessionMocks.getSessionFormInfo.mockResolvedValue(UNSIGNED.info);
    const onclose = vi.fn();
    render(SecurityModal, { props: { sessionId: "session-1", contentGeneration: 2, fileName: "belge.pdf", onsaved: vi.fn(), onclose } });

    const userInput = screen.getByLabelText("Açma parolası (isteğe bağlı)");
    const ownerInput = screen.getByLabelText("İzin parolası");
    await fireEvent.input(userInput, { target: { value: "TempUser1!" } });
    await fireEvent.input(ownerInput, { target: { value: "TempOwner1!" } });

    await fireEvent.click(screen.getAllByRole("button", { name: "Kapat" }).at(-1));
    expect(onclose).toHaveBeenCalledTimes(1);
    expect(userInput.value).toBe("");
    expect(ownerInput.value).toBe("");
  });
});
