import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import { render, screen, cleanup, fireEvent } from "@testing-library/svelte";
import AiSidebar from "./AiSidebar.svelte";
import { aiState } from "../stores/aiState.svelte.js";
import { aiController } from "../services/app/aiController.js";
import * as backendAi from "../services/backend/ai.js";

vi.mock("../services/backend/ai.js", () => ({
  buildSemanticIndex: vi.fn(),
  queryDocumentRag: vi.fn(),
  cancelAiRequest: vi.fn(),
}));

const originalAnimate = Element.prototype.animate;

describe("AiSidebar data-flow disclosure tests", () => {
  beforeEach(() => {
    vi.clearAllMocks();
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
  });

  afterEach(() => {
    cleanup();
    Element.prototype.animate = originalAnimate;
  });

  it("renders indexing disclosure in Loopback mode when messages are empty", () => {
    aiState.activeProfile = {
      mode: "Loopback",
      endpoint_fingerprint: "fp_loopback",
    };
    render(AiSidebar, { sessionId: "s1", contentGeneration: 1 });

    const expected =
      "Yerel AI — Loopback: Belgeden çıkarılan metin parçaları ve embedding model adı (nomic-embed-text:latest) yapılandırılan endpoint'e iletilir.";
    expect(screen.getByText(expected)).toBeTruthy();
  });

  it("renders indexing disclosure in PrivateNetwork mode when messages are empty", () => {
    aiState.activeProfile = {
      mode: "PrivateNetwork",
      endpoint_fingerprint: "fp_private",
    };
    render(AiSidebar, { sessionId: "s1", contentGeneration: 1 });

    const expected =
      "Özel Ağ AI Endpoint: Belgeden çıkarılan metin parçaları ve embedding model adı (nomic-embed-text:latest) yapılandırılan endpoint'e iletilir.";
    expect(screen.getByText(expected)).toBeTruthy();
  });

  it("renders indexing disclosure in RemotePublic mode when messages are empty", () => {
    aiState.activeProfile = {
      mode: "RemotePublic",
      endpoint_fingerprint: "fp_remote",
    };
    render(AiSidebar, { sessionId: "s1", contentGeneration: 1 });

    const expected =
      "Uzak AI Endpoint: Belgeden çıkarılan metin parçaları ve embedding model adı (nomic-embed-text:latest) yapılandırılan endpoint'e iletilir.";
    expect(screen.getByText(expected)).toBeTruthy();
  });

  it("switches to RAG chat disclosure once messages exist", async () => {
    aiState.activeProfile = {
      mode: "Loopback",
      endpoint_fingerprint: "fp_loopback",
    };
    render(AiSidebar, { sessionId: "s1", contentGeneration: 1 });

    const input = screen.getByPlaceholderText("Belge hakkında soru sorun...");
    await fireEvent.input(input, { target: { value: "Test question" } });
    await fireEvent.keyDown(input, { key: "Enter" });

    const expected =
      "Yerel AI — Loopback: Kullanıcı sorusu, getirilen belge bağlam parçaları, sınırlandırılmış sohbet geçmişi ve LLM model adı (llama3.2:latest) yapılandırılan endpoint'e iletilir; semantik erişim sırasında embedding modeli (nomic-embed-text:latest) ile iletişim kurulabilir.";
    expect(screen.getByText(expected)).toBeTruthy();
  });

  it("2.4: Cancel button triggers cancellation on active stream handle and renders cancelled label", async () => {
    aiState.activeProfile = {
      mode: "Loopback",
      endpoint_fingerprint: "fp_loopback",
    };
    aiState.setIndexedMetadata({
      sessionId: "s1",
      generation: 1,
      embedModel: "nomic-embed-text:latest",
      endpointFingerprint: "fp_loopback",
      chunkSize: 500,
      chunkOverlap: 50,
    });

    let cancelPromiseResolve;
    const cancelCalled = new Promise((resolve) => {
      cancelPromiseResolve = resolve;
    });

    let doneReject;
    const mockDone = new Promise((_, reject) => {
      doneReject = reject;
    });

    vi.spyOn(aiController, "startQueryDocumentRag").mockImplementation(() => {
      aiState.isStreaming = true;
      return {
        requestId: "req_test_cancel_ui",
        done: mockDone,
        cancel: vi.fn().mockImplementation(async () => {
          const err = new Error("AI request cancelled");
          err.code = "AI_REQUEST_CANCELLED";
          doneReject(err);
          cancelPromiseResolve();
          aiState.isStreaming = false;
        }),
      };
    });

    render(AiSidebar, { sessionId: "s1", contentGeneration: 1 });

    const input = screen.getByPlaceholderText("Belge hakkında soru sorun...");
    await fireEvent.input(input, { target: { value: "Test question to cancel" } });
    await fireEvent.keyDown(input, { key: "Enter" });

    // Stream is active, cancel button is rendered
    const cancelBtn = screen.getByText("İptal Et");
    expect(cancelBtn).toBeTruthy();

    await fireEvent.click(cancelBtn);
    await cancelCalled;

    expect(screen.getByText(/\[İptal Edildi\]/)).toBeTruthy();
  });

  it("2.5: Failed document indexing shows an inline error banner without blocking alert or false success", async () => {
    const alertMock = vi.spyOn(window, "alert").mockImplementation(() => {});
    backendAi.buildSemanticIndex.mockRejectedValueOnce({ code: "AI_ERR", message: "Ollama unavailable" });

    render(AiSidebar, { sessionId: "s1", contentGeneration: 1 });

    const indexBtn = screen.getByText("Endpoint’e Göndererek İndeksle");
    await fireEvent.click(indexBtn);

    expect(alertMock).not.toHaveBeenCalled();
    const banner = document.querySelector(".error-banner");
    expect(banner).not.toBeNull();
    expect(banner.getAttribute("role")).toBe("alert");
    expect(banner.textContent).toContain("İndeksleme başarısız oldu");
    expect(banner.textContent).toContain("Ollama unavailable");
    expect(banner.textContent).not.toContain("[object Object]");

    // Success message is NOT shown
    expect(
      screen.queryByText(/Belge başarıyla okundu ve yapay zeka hafızasına eklendi/),
    ).toBeNull();
  });

  it("M26: passes prior user and assistant turns in RAG history without duplicating the current prompt", async () => {
    const ragSpy = vi.spyOn(aiController, "startQueryDocumentRag").mockImplementation(
      (_sessionId, _gen, _prompt, _history, onChunk) => {
        onChunk?.("İlk cevap");
        return {
          requestId: "req_hist_1",
          done: Promise.resolve({}),
          cancel: vi.fn(async () => {}),
        };
      },
    );

    render(AiSidebar, { sessionId: "s1", contentGeneration: 1 });
    const input = screen.getByPlaceholderText("Belge hakkında soru sorun...");

    // Turn 1: history should be empty (not duplicating "Soru 1")
    await fireEvent.input(input, { target: { value: "Soru 1" } });
    await fireEvent.keyDown(input, { key: "Enter" });
    expect(ragSpy).toHaveBeenNthCalledWith(1, "s1", 1, "Soru 1", [], expect.any(Function));

    // Turn 2: history should include both prior user and assistant turns, excluding "Soru 2"
    await fireEvent.input(input, { target: { value: "Soru 2" } });
    await fireEvent.keyDown(input, { key: "Enter" });
    expect(ragSpy).toHaveBeenNthCalledWith(
      2,
      "s1",
      1,
      "Soru 2",
      [
        { role: "user", content: "Soru 1" },
        { role: "assistant", content: "İlk cevap" },
      ],
      expect.any(Function),
    );
  });

  it("H11: resets chat transcript and cancels active handle when sessionId changes", async () => {
    const cancel = vi.fn(async () => {});
    vi.spyOn(aiController, "startQueryDocumentRag").mockImplementation(() => ({
      requestId: "req_switch",
      done: new Promise(() => {}),
      cancel,
    }));

    const view = render(AiSidebar, { sessionId: "doc-a", contentGeneration: 1 });
    const input = screen.getByPlaceholderText("Belge hakkında soru sorun...");
    await fireEvent.input(input, { target: { value: "Doc A sorusu" } });
    await fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.getByText("Doc A sorusu")).toBeTruthy();

    await view.rerender({ sessionId: "doc-b", contentGeneration: 1 });
    expect(cancel).toHaveBeenCalledOnce();
    expect(screen.queryByText("Doc A sorusu")).toBeNull();
  });
});
