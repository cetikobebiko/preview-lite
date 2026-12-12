import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, cleanup, fireEvent } from "@testing-library/svelte";
import AiContextMenu from "./AiContextMenu.svelte";
import { aiState } from "../stores/aiState.svelte.js";
import * as backendAi from "../services/backend/ai.js";

vi.mock("../services/backend/ai.js", () => ({
  summarizeSelectionOrPage: vi.fn(),
  cancelAiRequest: vi.fn(),
}));

const originalAnimate = Element.prototype.animate;

describe("AiContextMenu data-flow disclosure tests", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.useFakeTimers();
    Element.prototype.animate = vi.fn(() => ({
      cancel: vi.fn(),
      finished: Promise.resolve(),
    }));
    aiState.llmModel = "llama3.2:latest";
    aiState.embedModel = "nomic-embed-text:latest";
    aiState.activeProfile = {
      policy_version: 1,
      mode: "Loopback",
      scheme: "http",
      canonical_host: "127.0.0.1",
      effective_port: 11434,
      canonical_origin: "http://127.0.0.1:11434",
      endpoint_fingerprint: "fp_test",
      created_at_ms: 1000,
    };

    window.getSelection = vi.fn(() => ({
      toString: () => "Selected sample text for summary",
      getRangeAt: () => ({
        getBoundingClientRect: () => ({
          left: 100,
          bottom: 200,
        }),
      }),
    }));
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    Element.prototype.animate = originalAnimate;
  });

  it("renders selection summary disclosure in Loopback mode", async () => {
    aiState.activeProfile = {
      mode: "Loopback",
      endpoint_fingerprint: "fp_loopback",
    };
    render(AiContextMenu);

    await fireEvent.mouseUp(document);
    await vi.advanceTimersByTimeAsync(150);

    const expected =
      "Yerel AI — Loopback: Seçili metin, özetleme/açıklama talimatı ve LLM model adı (llama3.2:latest) yapılandırılan endpoint'e iletilir.";
    expect(screen.getByText(expected)).toBeTruthy();
  });

  it("renders selection summary disclosure in PrivateNetwork mode", async () => {
    aiState.activeProfile = {
      mode: "PrivateNetwork",
      endpoint_fingerprint: "fp_private",
    };
    render(AiContextMenu);

    await fireEvent.mouseUp(document);
    await vi.advanceTimersByTimeAsync(150);

    const expected =
      "Özel Ağ AI Endpoint: Seçili metin, özetleme/açıklama talimatı ve LLM model adı (llama3.2:latest) yapılandırılan endpoint'e iletilir.";
    expect(screen.getByText(expected)).toBeTruthy();
  });

  it("renders selection summary disclosure in RemotePublic mode", async () => {
    aiState.activeProfile = {
      mode: "RemotePublic",
      endpoint_fingerprint: "fp_remote",
    };
    render(AiContextMenu);

    await fireEvent.mouseUp(document);
    await vi.advanceTimersByTimeAsync(150);

    const expected =
      "Uzak AI Endpoint: Seçili metin, özetleme/açıklama talimatı ve LLM model adı (llama3.2:latest) yapılandırılan endpoint'e iletilir.";
    expect(screen.getByText(expected)).toBeTruthy();
  });

  it("M25: ignores mouseup selections inside .ai-context-menu and input fields", async () => {
    render(AiContextMenu);

    // Selection inside an input must not open the context menu
    const input = document.createElement("input");
    document.body.append(input);
    await fireEvent.mouseUp(input);
    await vi.advanceTimersByTimeAsync(150);
    expect(document.querySelector(".ai-context-menu")).toBeNull();
    input.remove();

    // Open menu via document selection
    await fireEvent.mouseUp(document);
    await vi.advanceTimersByTimeAsync(150);
    const menu = document.querySelector(".ai-context-menu");
    expect(menu).not.toBeNull();

    // Trigger summary and verify mouseup inside .ai-context-menu does not wipe aiResponse
    const { aiController } = await import("../services/app/aiController.js");
    vi.spyOn(aiController, "startSummary").mockImplementationOnce((_text, _len, onChunk) => {
      onChunk?.("Özet sonucu");
      return { requestId: "req_ctx_1", done: Promise.resolve({}), cancel: vi.fn(async () => {}) };
    });

    await fireEvent.click(screen.getByText("✨ Özetle"));
    expect(screen.getByText("Özet sonucu")).toBeTruthy();

    await fireEvent.mouseUp(menu);
    await vi.advanceTimersByTimeAsync(150);
    expect(screen.getByText("Özet sonucu")).toBeTruthy();
  });

  it("M25: cancelled earlier summary does not overwrite a newer summary response", async () => {
    const { aiController } = await import("../services/app/aiController.js");
    let rejectFirst;
    let firstChunkCb;
    let secondChunkCb;
    const summarySpy = vi
      .spyOn(aiController, "startSummary")
      .mockImplementationOnce((_text, _len, onChunk) => {
        firstChunkCb = onChunk;
        return {
          requestId: "req_1",
          done: new Promise((_res, rej) => { rejectFirst = rej; }),
          cancel: vi.fn(async () => {
            rejectFirst({ code: "AI_REQUEST_CANCELLED", message: "cancelled" });
          }),
        };
      })
      .mockImplementationOnce((_text, _len, onChunk) => {
        secondChunkCb = onChunk;
        return {
          requestId: "req_2",
          done: new Promise(() => {}),
          cancel: vi.fn(async () => {}),
        };
      });

    render(AiContextMenu);
    await fireEvent.mouseUp(document);
    await vi.advanceTimersByTimeAsync(150);
    await fireEvent.click(screen.getByText("✨ Özetle"));
    firstChunkCb?.("Eski ");

    // New selection starts a second summary while first rejects asynchronously
    await fireEvent.mouseUp(document);
    await vi.advanceTimersByTimeAsync(150);
    await fireEvent.click(screen.getByText("📚 Açıkla"));
    secondChunkCb?.("Yeni özet");
    await Promise.resolve();

    expect(summarySpy).toHaveBeenCalledTimes(2);
    expect(screen.getByText("Yeni özet")).toBeTruthy();
    expect(screen.queryByText(/İptal Edildi/)).toBeNull();
  });
});
