import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { autoTagDocument } from "../pdfState.js";
import AutoTagModal from "./AutoTagModal.svelte";

vi.mock("../pdfState.js", () => ({ autoTagDocument: vi.fn() }));
vi.mock("./FeatureNotice.svelte", () => ({ default: vi.fn() }));

afterEach(() => { cleanup(); vi.clearAllMocks(); });

const props = (extra = {}) => ({ sessionId: "s", contentGeneration: 4, onsaved: vi.fn(), onclose: vi.fn(), ...extra });

describe("AutoTagModal (Prompt 13A)", () => {
  it("tags through one session mutation with an optional, never guessed language", async () => {
    const snapshot = { contentGeneration: 5 };
    autoTagDocument.mockResolvedValue(snapshot);
    const p = props();
    const view = render(AutoTagModal, { props: p });
    expect(document.body.textContent).toMatch(/insan incelemesi gerektirir/);
    expect(document.body.textContent).toMatch(/alt metin yazılmaz/);
    expect(document.body.textContent).not.toMatch(/PDF\/UA uyumlu|erişilebilir hale/i);
    await fireEvent.click(view.getByText("Etiketle"));
    await waitFor(() => expect(p.onsaved).toHaveBeenCalledWith(snapshot));
    expect(autoTagDocument).toHaveBeenCalledWith("s", 4, "");
    expect(p.onclose).toHaveBeenCalled();
  });

  it("passes a valid language tag and blocks an invalid one", async () => {
    autoTagDocument.mockResolvedValue({});
    const view = render(AutoTagModal, { props: props() });
    const input = document.getElementById("auto-tag-language");
    await fireEvent.input(input, { target: { value: "en_US" } });
    expect(view.getByText(/BCP 47 etiketi olmalı/)).toBeTruthy();
    expect(view.getByText("Etiketle").closest("button").disabled).toBe(true);
    await fireEvent.input(input, { target: { value: " tr " } });
    await fireEvent.click(view.getByText("Etiketle"));
    await waitFor(() => expect(autoTagDocument).toHaveBeenCalledWith("s", 4, "tr"));
  });

  it("shows a refusal and keeps the dialog open", async () => {
    autoTagDocument.mockRejectedValue(new Error("Belge zaten etiketli"));
    const p = props();
    const view = render(AutoTagModal, { props: p });
    await fireEvent.click(view.getByText("Etiketle"));
    await waitFor(() => expect(view.getByRole("alert").textContent).toMatch(/zaten etiketli/));
    expect(p.onsaved).not.toHaveBeenCalled();
    expect(p.onclose).not.toHaveBeenCalled();
  });

  it("cannot tag a read-only document", () => {
    const view = render(AutoTagModal, { props: props({ editable: false }) });
    expect(view.getByText("Etiketle").closest("button").disabled).toBe(true);
    expect(view.getByText(/salt okunur/)).toBeTruthy();
  });
});
