import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor, within } from "@testing-library/svelte";
import {
  detectScannedPages,
  getAvailableOcrLanguages,
  runOcrOnPage,
} from "../pdfState.js";
import {
  OCR_FAILURE_RETRY_AFTER_MS,
  resetOcrDocumentStateForTests,
} from "../ocrDocumentState.js";
import { tick } from "svelte";
import OcrLayer from "./OcrLayer.svelte";

vi.mock("../pdfState.js", () => ({
  detectScannedPages: vi.fn(),
  getAvailableOcrLanguages: vi.fn(),
  runOcrOnPage: vi.fn(),
}));

const originalAnimate = Element.prototype.animate;
const originalAlert = globalThis.alert;

// Paylaşılan tespit promise zinciri birkaç microtask sürer; DOM'u kontrol
// etmeden önce zinciri ve Svelte flush'ını tamamen boşalt.
async function flushAsync() {
  await new Promise((resolvePromise) => setTimeout(resolvePromise, 0));
  await tick();
}

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  Element.prototype.animate = vi.fn(() => {
    let canceled = false;
    const animation = {
      cancel: vi.fn(() => { canceled = true; }),
      finished: Promise.resolve(),
      onfinish: null,
    };
    queueMicrotask(() => {
      if (!canceled) animation.onfinish?.();
    });
    return animation;
  });
  globalThis.alert = vi.fn();
  resetOcrDocumentStateForTests();
  detectScannedPages.mockResolvedValue(Array(8).fill(true));
  getAvailableOcrLanguages.mockResolvedValue(["eng"]);
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  Element.prototype.animate = originalAnimate;
  globalThis.alert = originalAlert;
});

describe("OcrLayer opt-in visibility and dismissal", () => {
  it("stays hidden and does not probe scan status or languages until requested", async () => {
    const view = render(OcrLayer, {
      props: {
        sessionId: "session-idle",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 100,
        pageHeight: 100,
      },
    });

    await flushAsync();
    expect(view.queryByRole("button", { name: "OCR Başlat" })).toBeNull();
    expect(detectScannedPages).not.toHaveBeenCalled();
    expect(getAvailableOcrLanguages).not.toHaveBeenCalled();
  });

  it("shows the banner when requested, dismisses on close, and keeps recognized text after closing", async () => {
    const onDismissBanner = vi.fn();
    runOcrOnPage.mockResolvedValue({
      words: [{ text: "TANINAN", x: 10, y: 20, width: 40, height: 12 }],
    });

    const view = render(OcrLayer, {
      props: {
        sessionId: "session-optin",
        contentGeneration: 2,
        pageIndex: 0,
        pageWidth: 100,
        pageHeight: 100,
        bannerVisible: true,
        onDismissBanner,
      },
    });

    await waitFor(() => {
      expect(view.getByText(/muhtemelen taranmış bir görsel/i)).toBeTruthy();
    });

    await fireEvent.click(view.getByRole("button", { name: "OCR şeridini kapat" }));
    expect(onDismissBanner).toHaveBeenCalledTimes(1);
    await waitFor(() => {
      expect(view.queryByRole("button", { name: "OCR Başlat" })).toBeNull();
    });

    // Kullanıcı tekrar açarsa şerit geri gelir.
    await view.rerender({
      sessionId: "session-optin",
      contentGeneration: 2,
      pageIndex: 0,
      pageWidth: 100,
      pageHeight: 100,
      bannerVisible: false,
      onDismissBanner,
    });
    await view.rerender({
      sessionId: "session-optin",
      contentGeneration: 2,
      pageIndex: 0,
      pageWidth: 100,
      pageHeight: 100,
      bannerVisible: true,
      onDismissBanner,
    });
    await fireEvent.click(view.getByRole("button", { name: "OCR Başlat" }));
    await waitFor(() => {
      expect(view.getByText("TANINAN")).toBeTruthy();
      expect(view.queryByRole("button", { name: "OCR Başlat" })).toBeNull();
    });

    // Şerit kapatılsa bile tanınan OCR metin katmanı korunur.
    await view.rerender({
      sessionId: "session-optin",
      contentGeneration: 2,
      pageIndex: 0,
      pageWidth: 100,
      pageHeight: 100,
      bannerVisible: false,
      onDismissBanner,
    });
    expect(view.getByText("TANINAN")).toBeTruthy();
  });

  it("resets inherited line-height: 0 so banner lines never overlap", () => {
    const ocrSource = readFileSync(resolve(process.cwd(), "src/components/OcrLayer.svelte"), "utf8");
    const pdfPageSource = readFileSync(resolve(process.cwd(), "src/components/PdfPage.svelte"), "utf8");
    expect(pdfPageSource).toMatch(/\.overlay-plane\s*\{[^}]*line-height:\s*normal;/s);
    expect(ocrSource).toMatch(/\.ocr-banner\s*\{[^}]*line-height:\s*1\.4;/s);
    expect(ocrSource).toMatch(/\.ocr-banner\s*\{[^}]*max-width:\s*calc\(100%\s*-\s*24px\);/s);
    expect(ocrSource).toMatch(/\.ocr-banner-actions\s*\{[^}]*flex-wrap:\s*wrap;/s);
  });
});

describe("OcrLayer session identity", () => {
  it("uses the active session and generation for scan detection and OCR", async () => {
    detectScannedPages.mockResolvedValue([false, false, false, true]);
    getAvailableOcrLanguages.mockResolvedValue(["eng", "tur"]);
    runOcrOnPage.mockResolvedValue({ words: [] });

    const { getByRole, getByText } = render(OcrLayer, {
      props: {
        sessionId: "session-ocr",
        contentGeneration: 7,
        pageIndex: 3,
        pageWidth: 100,
        pageHeight: 100,
        bannerVisible: true,
      },
    });

    await waitFor(() => {
      expect(detectScannedPages).toHaveBeenCalledWith("session-ocr", 7);
      expect(getByText(/muhtemelen taranmış bir görsel/i)).toBeTruthy();
      expect(getByRole("button", { name: "OCR Başlat" })).toBeTruthy();
    });

    await fireEvent.click(getByRole("button", { name: "OCR Başlat" }));
    await waitFor(() => {
      expect(runOcrOnPage).toHaveBeenCalledWith(
        "session-ocr",
        7,
        3,
        "tur",
      );
    });
  });

  it("does not apply a stale scan result after the session changes", async () => {
    let resolveOld;
    detectScannedPages
      .mockImplementationOnce(
        () => new Promise((resolvePromise) => {
          resolveOld = resolvePromise;
        }),
      )
      .mockResolvedValueOnce([false]);
    getAvailableOcrLanguages.mockResolvedValue(["eng"]);

    const view = render(OcrLayer, {
      props: {
        sessionId: "old-session",
        contentGeneration: 1,
        pageIndex: 0,
        bannerVisible: true,
      },
    });
    await waitFor(() => expect(detectScannedPages).toHaveBeenCalledTimes(1));

    await view.rerender({
      sessionId: "new-session",
      contentGeneration: 2,
      pageIndex: 0,
      bannerVisible: true,
    });
    await waitFor(() => expect(detectScannedPages).toHaveBeenCalledTimes(2));

    resolveOld([true]);
    await flushAsync();
    expect(view.queryByText(/muhtemelen taranmış bir görsel/i)).toBeNull();
    expect(view.getByText(/taranmış görsel olarak algılanmadı/i)).toBeTruthy();
  });

  it("ignores stale OCR success after identity changes", async () => {
    const pending = createDeferred();
    runOcrOnPage.mockReturnValue(pending.promise);
    const view = render(OcrLayer, {
      props: {
        sessionId: "old-session",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 100,
        pageHeight: 100,
        bannerVisible: true,
      },
    });
    const button = await waitFor(() =>
      view.getByRole("button", { name: "OCR Başlat" }),
    );
    await fireEvent.click(button);
    await waitFor(() =>
      expect(view.getByRole("button", { name: "Taranıyor..." })).toBeTruthy(),
    );

    await view.rerender({
      sessionId: "new-session",
      contentGeneration: 2,
      pageIndex: 0,
      pageWidth: 100,
      pageHeight: 100,
      bannerVisible: true,
    });
    pending.resolve({
      words: [{
        text: "STALE_OCR_WORD",
        x: 0,
        y: 0,
        width: 10,
        height: 10,
      }],
    });

    await Promise.resolve();
    expect(view.queryByText("STALE_OCR_WORD")).toBeNull();
  });

  it("ignores stale OCR errors without alerting", async () => {
    const pending = createDeferred();
    runOcrOnPage.mockReturnValue(pending.promise);
    const view = render(OcrLayer, {
      props: {
        sessionId: "old-session",
        contentGeneration: 1,
        pageIndex: 0,
        bannerVisible: true,
      },
    });
    await fireEvent.click(
      await waitFor(() => view.getByRole("button", { name: "OCR Başlat" })),
    );

    await view.rerender({
      sessionId: "new-session",
      contentGeneration: 2,
      pageIndex: 0,
      bannerVisible: true,
    });
    pending.reject(new Error("stale OCR failure"));
    await Promise.resolve();
    await Promise.resolve();

    expect(globalThis.alert).not.toHaveBeenCalled();
  });

  it("leaves the new identity out of loading state after stale completion", async () => {
    const pending = createDeferred();
    runOcrOnPage.mockReturnValue(pending.promise);
    const view = render(OcrLayer, {
      props: {
        sessionId: "old-session",
        contentGeneration: 1,
        pageIndex: 0,
        bannerVisible: true,
      },
    });
    await fireEvent.click(
      await waitFor(() => view.getByRole("button", { name: "OCR Başlat" })),
    );

    await view.rerender({
      sessionId: "new-session",
      contentGeneration: 2,
      pageIndex: 0,
      bannerVisible: true,
    });
    await waitFor(() => {
      const currentButton = view.getByRole("button", { name: "OCR Başlat" });
      expect(currentButton.disabled).toBe(false);
    });

    pending.resolve({ words: [] });
    await Promise.resolve();
    expect(view.queryByRole("button", { name: "Taranıyor..." })).toBeNull();
    expect(view.getByRole("button", { name: "OCR Başlat" }).disabled).toBe(false);
  });

  it("reports the current OCR error inline without alert() or macOS-only hint and clears loading", async () => {
    runOcrOnPage.mockRejectedValue(new Error("current OCR failure"));
    const view = render(OcrLayer, {
      props: {
        sessionId: "current-session",
        contentGeneration: 4,
        pageIndex: 2,
        bannerVisible: true,
      },
    });
    await fireEvent.click(
      await waitFor(() => view.getByRole("button", { name: "OCR Başlat" })),
    );

    const alertEl = await waitFor(() => view.getByRole("alert"));
    expect(alertEl.textContent).toContain("current OCR failure");
    expect(alertEl.textContent).not.toContain("brew install tesseract");
    expect(globalThis.alert).not.toHaveBeenCalled();
    expect(view.getByRole("button", { name: "OCR Başlat" }).disabled).toBe(false);
  });

  it("ignores an OCR error after the layer unmounts (scroll away)", async () => {
    const pending = createDeferred();
    runOcrOnPage.mockReturnValue(pending.promise);
    const view = render(OcrLayer, {
      props: {
        sessionId: "unmount-session",
        contentGeneration: 1,
        pageIndex: 0,
        bannerVisible: true,
      },
    });
    await fireEvent.click(
      await waitFor(() => view.getByRole("button", { name: "OCR Başlat" })),
    );

    view.unmount();
    pending.reject(new Error("late OCR failure"));
    await flushAsync();
    expect(globalThis.alert).not.toHaveBeenCalled();
  });
});

function isScannedMessageShown(view) {
  return within(view.container).queryByText(/muhtemelen taranmış bir görsel/i) !== null;
}

function renderPages(count, props = {}) {
  return Array.from({ length: count }, (_, pageIndex) =>
    render(OcrLayer, {
      props: {
        sessionId: "session-many",
        contentGeneration: 3,
        pageIndex,
        pageWidth: 100,
        pageHeight: 100,
        bannerVisible: true,
        ...props,
      },
    }),
  );
}

describe("OcrLayer document-level detection", () => {
  it("runs one detection job and one language lookup for N mounted pages", async () => {
    detectScannedPages.mockResolvedValue([true, false, true, false, false, true]);
    const views = renderPages(6);

    await waitFor(() => {
      expect(isScannedMessageShown(views[5])).toBe(true);
    });
    expect(detectScannedPages).toHaveBeenCalledTimes(1);
    expect(detectScannedPages).toHaveBeenCalledWith("session-many", 3);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(1);
    expect(
      views.map((view) => isScannedMessageShown(view)),
    ).toEqual([true, false, true, false, false, true]);
  });

  it("does not start new jobs when pages scroll out of the buffer and back", async () => {
    let views = renderPages(4);
    await waitFor(() => expect(isScannedMessageShown(views[3])).toBe(true));
    cleanup();

    views = renderPages(4);
    await waitFor(() => expect(isScannedMessageShown(views[3])).toBe(true));

    expect(detectScannedPages).toHaveBeenCalledTimes(1);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(1);
  });

  it("runs one new detection job per content generation and keeps the language cache", async () => {
    const views = renderPages(3);
    await waitFor(() => expect(isScannedMessageShown(views[2])).toBe(true));

    for (const view of views) {
      await view.rerender({ sessionId: "session-many", contentGeneration: 4, pageIndex: 0, bannerVisible: true });
    }
    await waitFor(() => expect(detectScannedPages).toHaveBeenCalledTimes(2));
    expect(detectScannedPages).toHaveBeenLastCalledWith("session-many", 4);
    expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(1);
  });

  it("ignores an old-generation detection result while the new generation is pending", async () => {
    const oldGeneration = createDeferred();
    const newGeneration = createDeferred();
    detectScannedPages
      .mockReturnValueOnce(oldGeneration.promise)
      .mockReturnValueOnce(newGeneration.promise);
    const view = render(OcrLayer, {
      props: { sessionId: "session-stale", contentGeneration: 1, pageIndex: 0, bannerVisible: true },
    });
    await waitFor(() => expect(detectScannedPages).toHaveBeenCalledTimes(1));

    await view.rerender({ sessionId: "session-stale", contentGeneration: 2, pageIndex: 0, bannerVisible: true });
    await waitFor(() => expect(detectScannedPages).toHaveBeenCalledTimes(2));
    oldGeneration.resolve([true]);
    await flushAsync();
    expect(isScannedMessageShown(view)).toBe(false);

    newGeneration.resolve([false]);
    await flushAsync();
    expect(isScannedMessageShown(view)).toBe(false);
    expect(view.getByText(/taranmış görsel olarak algılanmadı/i)).toBeTruthy();
  });

  it("caches detection failures until the retry window elapses", async () => {
    const now = vi.spyOn(Date, "now").mockReturnValue(1_000);
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    detectScannedPages.mockRejectedValueOnce(new Error("SESSION_JOB_CLEANUP_BACKPRESSURE"));

    renderPages(3);
    await waitFor(() => expect(consoleError).toHaveBeenCalledOnce());
    cleanup();
    renderPages(3);
    await flushAsync();
    expect(detectScannedPages).toHaveBeenCalledTimes(1);

    cleanup();
    now.mockReturnValue(1_000 + OCR_FAILURE_RETRY_AFTER_MS);
    const views = renderPages(3);
    await waitFor(() => expect(isScannedMessageShown(views[2])).toBe(true));
    expect(detectScannedPages).toHaveBeenCalledTimes(2);

    now.mockRestore();
    consoleError.mockRestore();
  });
});

describe("OcrLayer searchable PDF entry", () => {
  it("offers the searchable copy when banner is visible only if a handler is given", async () => {
    const onOpenSearchablePdf = vi.fn();
    const { container, unmount } = render(OcrLayer, {
      props: { sessionId: "s", contentGeneration: 1, pageIndex: 0, pageWidth: 100, pageHeight: 100, bannerVisible: true, onOpenSearchablePdf },
    });
    await flushAsync();
    const button = within(container).getByRole("button", { name: "Aranabilir PDF olarak kaydet…" });
    await fireEvent.click(button);
    expect(onOpenSearchablePdf).toHaveBeenCalledTimes(1);
    unmount();

    const without = render(OcrLayer, {
      props: { sessionId: "s", contentGeneration: 1, pageIndex: 0, pageWidth: 100, pageHeight: 100, bannerVisible: true },
    });
    await flushAsync();
    expect(within(without.container).getByRole("button", { name: "OCR Başlat" })).toBeTruthy();
    expect(within(without.container).queryByRole("button", { name: "Aranabilir PDF olarak kaydet…" })).toBeNull();
  });
});

describe("OcrLayer language refresh", () => {
  it("refreshes installed languages without restarting and preserves user selection", async () => {
    const refreshDeferred = createDeferred();
    getAvailableOcrLanguages
      .mockResolvedValueOnce(["eng", "deu"])
      .mockReturnValueOnce(refreshDeferred.promise);

    const view = render(OcrLayer, {
      props: { sessionId: "session-refresh", contentGeneration: 1, pageIndex: 0, bannerVisible: true },
    });

    const select = await waitFor(() => view.getByRole("combobox", { name: "OCR dili" }));
    await waitFor(() => expect([...select.options].map((o) => o.value)).toEqual(["eng", "deu"]));
    await fireEvent.change(select, { target: { value: "deu" } });
    expect(select.value).toBe("deu");

    await fireEvent.click(view.getByRole("button", { name: "OCR dillerini yenile" }));
    expect(getAvailableOcrLanguages).toHaveBeenLastCalledWith(true);
    expect(view.getByRole("button", { name: "OCR dillerini yenile" }).textContent).toContain("Yenileniyor");

    refreshDeferred.resolve(["deu", "eng", "osd", "tur"]);
    await waitFor(() => {
      expect([...select.options].map((o) => o.value)).toEqual(["deu", "eng", "tur"]);
    });
    expect(select.value).toBe("deu");
    expect(view.getByRole("status").textContent).toContain("Diller güncellendi (3)");
  });

  it("reports refresh errors inline while preserving existing language options", async () => {
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});
    getAvailableOcrLanguages
      .mockResolvedValueOnce(["eng", "tur"])
      .mockRejectedValueOnce(new Error("Tesseract erişilemedi"));

    const view = render(OcrLayer, {
      props: { sessionId: "session-refresh-err", contentGeneration: 1, pageIndex: 0, bannerVisible: true },
    });

    const select = await waitFor(() => view.getByRole("combobox", { name: "OCR dili" }));
    await waitFor(() => expect(select.value).toBe("tur"));

    await fireEvent.click(view.getByRole("button", { name: "OCR dillerini yenile" }));
    const alertEl = await waitFor(() => view.getByRole("alert"));
    expect(alertEl.textContent).toContain("Tesseract erişilemedi");
    expect([...select.options].map((o) => o.value)).toEqual(["eng", "tur"]);
    expect(select.value).toBe("tur");
    consoleError.mockRestore();
  });

  it("ignores a late language refresh resolution after unmount", async () => {
    const refreshDeferred = createDeferred();
    getAvailableOcrLanguages
      .mockResolvedValueOnce(["eng"])
      .mockReturnValueOnce(refreshDeferred.promise);

    const view = render(OcrLayer, {
      props: { sessionId: "session-refresh-unmount", contentGeneration: 1, pageIndex: 0, bannerVisible: true },
    });
    await waitFor(() => expect(getAvailableOcrLanguages).toHaveBeenCalledTimes(1));

    await fireEvent.click(view.getByRole("button", { name: "OCR dillerini yenile" }));
    view.unmount();
    refreshDeferred.resolve(["eng", "tur"]);
    await flushAsync();
  });
});
