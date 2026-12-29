import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { importPages, insertBlankPage, rotatePage, deletePages, reorderPages } from "../pdfState.js";
import { confirm as confirmDialog, open as openDialog } from "@tauri-apps/plugin-dialog";
import { getPageSizes, renderThumbnail } from "../services/backend/viewer.js";
import { getSessionPageCount } from "../services/backend/session.js";
import { paintBufferToCanvas } from "../utils/canvasUtils.js";
import { pageFailureRegistry } from "../services/pageFailureRegistry.svelte.js";
import PageOrganizer from "./PageOrganizer.svelte";
import { SignatureLossDeclinedError } from "../services/signatureLossGuard.js";

const renderSessionMock = vi.hoisted(() => ({
  current: {
    sessionId: "test-document",
    contentGeneration: 1,
  },
  snapshot() {
    return this.current;
  },
}));

vi.mock("svelte", async () => {
  const client = await import("../../node_modules/svelte/src/index-client.js");
  const { RENDER_SESSION_CONTEXT } = await import("../services/renderSession.js");
  return {
    ...client,
    // Only the render session is stubbed; other contexts (bits-ui's own) stay real.
    getContext(key) {
      const value = client.getContext(key);
      return value === undefined && key === RENDER_SESSION_CONTEXT ? renderSessionMock : value;
    },
  };
});

vi.mock("../services/backend/viewer.js", () => ({
  cancelRenderRequest: vi.fn(async () => ({ cancelled: true })),
  renderThumbnail: vi.fn(),
  getPageSizes: vi.fn(),
}));

vi.mock("../services/backend/session.js", () => ({
  getSessionPageCount: vi.fn(),
}));

vi.mock("../pdfState.js", () => ({
  rotatePage: vi.fn(async () => undefined),
  deletePages: vi.fn(async () => undefined),
  reorderPages: vi.fn(async () => undefined),
  importPages: vi.fn(async () => undefined),
  insertBlankPage: vi.fn(async () => undefined),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  confirm: vi.fn(async () => true),
  open: vi.fn(async () => null),
}));

// Lets a test turn `page_insert_blank` into a visible-but-not-runnable feature, which is
// how a disabled feature is presented in a development build.
const featureOverride = vi.hoisted(() => ({ blankPageRunnable: true }));
vi.mock("../featureRegistry.js", async (importOriginal) => {
  const actual = await importOriginal();
  return {
    ...actual,
    getFeaturePresentation(featureId, context) {
      const presentation = actual.getFeaturePresentation(featureId, context);
      return featureId === "page_insert_blank" && !featureOverride.blankPageRunnable
        ? { ...presentation, status: "disabled", visible: true, runnable: false }
        : presentation;
    },
  };
});

vi.mock("../utils/canvasUtils.js", () => ({
  paintBufferToCanvas: vi.fn((canvas, rendered) => {
    canvas.width = rendered.width;
    canvas.height = rendered.height;
    return { width: rendered.width, height: rendered.height };
  }),
}));

function renderedThumbnail(marker = 255, request = {}) {
  return {
    width: 2,
    height: 1,
    data: new Uint8Array(8).fill(marker),
    pageIndex: request.pageIndex ?? 0,
    generation: request.contentGeneration ?? 1,
    requestId: request.requestId ?? "request",
  };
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

async function flushAsyncWork() {
  await Promise.resolve();
  await tick();
  await new Promise((resolve) => setTimeout(resolve, 0));
}

function renderOrganizer(options) {
  renderSessionMock.current = {
    sessionId: options.props.sessionId,
    contentGeneration: options.props.contentGeneration ?? 1,
  };
  return render(PageOrganizer, options);
}

const originalAlert = globalThis.alert;
const originalConfirm = globalThis.confirm;
const originalAnimate = Element.prototype.animate;

beforeEach(() => {
  featureOverride.blankPageRunnable = true;
  pageFailureRegistry.reset();
  globalThis.alert = vi.fn();
  globalThis.confirm = vi.fn(() => true);
  Element.prototype.animate = vi.fn(() => ({
    cancel: vi.fn(),
    finished: Promise.resolve(),
  }));
  renderSessionMock.current = {
    sessionId: "test-document",
    contentGeneration: 1,
  };
  renderThumbnail.mockImplementation(async (request) =>
    renderedThumbnail(255, request)
  );
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
  globalThis.alert = originalAlert;
  globalThis.confirm = originalConfirm;
  Element.prototype.animate = originalAnimate;
});

describe("PageOrganizer PDFium thumbnails", () => {
  it("render_thumbnail IPC sözleşmesini doğru argümanlarla kullanır", async () => {
    renderOrganizer({
      props: {
        sessionId: "test-document",
        contentGeneration: 1,
        pageCount: 1,
      },
    });

    await waitFor(() => {
      expect(renderThumbnail).toHaveBeenCalledWith(expect.objectContaining({
        sessionId: "test-document",
        pageIndex: 0,
        targetWidth: 180,
        contentGeneration: 1,
        scope: "organizer_thumbnail",
        requestId: expect.any(String),
      }));
    });
    await waitFor(() => expect(paintBufferToCanvas).toHaveBeenCalledOnce());
  });

  it("bozuk RGBA payload'ını boyamaz ve hata placeholder'ını korur", async () => {
    renderThumbnail.mockResolvedValue({
      width: 2,
      height: 2,
      data: new Uint8Array(3),
    });

    const { getByText, getByLabelText } = renderOrganizer({
      props: {
        sessionId: "broken-session",
        contentGeneration: 1,
        pageCount: 1,
      },
    });

    await waitFor(() => expect(getByText("Önizleme yüklenemedi")).toBeTruthy());
    expect(paintBufferToCanvas).not.toHaveBeenCalled();
    expect(getByLabelText("Sayfa 1 minyatürü").width).toBe(0);
    expect(getByLabelText("Sayfa 1 minyatürü").height).toBe(0);
  });

  it("aynı session ve sayfada döndürme öncesi geciken sonucu eler", async () => {
    const beforeRotation = createDeferred();
    const afterRotation = createDeferred();
    let renderCall = 0;

    renderThumbnail.mockImplementation(() => {
      renderCall += 1;
      return renderCall === 1 ? beforeRotation.promise : afterRotation.promise;
    });

    const { getByTitle } = renderOrganizer({
      props: {
        sessionId: "session-rotate",
        contentGeneration: 4,
        pageCount: 1,
      },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(1));

    rotatePage.mockResolvedValueOnce({ contentGeneration: 5 });
    renderSessionMock.current = {
      sessionId: "session-rotate",
      contentGeneration: 5,
    };
    await fireEvent.click(getByTitle("Sağa Döndür"));
    await waitFor(() =>
      expect(rotatePage).toHaveBeenCalledWith("session-rotate", 4, 0, 90),
    );
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(2));

    const newPayload = renderedThumbnail(22, renderThumbnail.mock.calls[1][0]);
    afterRotation.resolve(newPayload);
    await waitFor(() => {
      expect(paintBufferToCanvas).toHaveBeenCalledOnce();
      expect(paintBufferToCanvas.mock.calls[0][1]).toBe(newPayload);
    });

    const oldPayload = renderedThumbnail(11, renderThumbnail.mock.calls[0][0]);
    beforeRotation.resolve(oldPayload);
    await flushAsyncWork();
    expect(paintBufferToCanvas).toHaveBeenCalledOnce();
  });

  it("imza uyarısı reddedilen döndürmede hata göstermez ve minyatürü geri getirir", async () => {
    renderThumbnail.mockImplementation(async (request) => renderedThumbnail(7, request));
    const { getByTitle } = renderOrganizer({
      props: { sessionId: "session-signed", contentGeneration: 2, pageCount: 1 },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(1));

    rotatePage.mockRejectedValueOnce(new SignatureLossDeclinedError());
    await fireEvent.click(getByTitle("Sağa Döndür"));
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(2));
    expect(globalThis.alert).not.toHaveBeenCalled();
  });

  it("kaynak değişince önceki kaynağın geciken sonucunu uygulamaz", async () => {
    const oldSource = createDeferred();
    renderThumbnail
      .mockImplementationOnce(() => oldSource.promise)
      .mockImplementationOnce(async (request) => renderedThumbnail(33, request));

    const { rerender } = renderOrganizer({
      props: {
        sessionId: "old-session",
        contentGeneration: 1,
        pageCount: 1,
      },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(1));

    renderSessionMock.current = {
      sessionId: "new-session",
      contentGeneration: 2,
    };
    await rerender({ sessionId: "new-session", contentGeneration: 2 });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(2));
    const newPayload = await renderThumbnail.mock.results[1].value;
    await waitFor(() => {
      expect(paintBufferToCanvas).toHaveBeenCalledOnce();
      expect(paintBufferToCanvas.mock.calls[0][1]).toBe(newPayload);
    });

    oldSource.resolve(renderedThumbnail(44, renderThumbnail.mock.calls[0][0]));
    await flushAsyncWork();
    expect(paintBufferToCanvas).toHaveBeenCalledOnce();
  });

  it("aynı session içinde generation değişince yeniden yükler ve eski canvas sonucunu uygulamaz", async () => {
    const oldGeneration = createDeferred();
    renderThumbnail
      .mockImplementationOnce(() => oldGeneration.promise)
      .mockImplementationOnce(async (request) => renderedThumbnail(66, request));

    const { rerender } = renderOrganizer({
      props: {
        sessionId: "same-session",
        contentGeneration: 1,
        pageCount: 1,
      },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(1));

    renderSessionMock.current = {
      sessionId: "same-session",
      contentGeneration: 2,
    };
    await rerender({
      sessionId: "same-session",
      contentGeneration: 2,
      pageCount: 1,
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(2));
    const currentPayload = await renderThumbnail.mock.results[1].value;
    await waitFor(() => {
      expect(paintBufferToCanvas).toHaveBeenCalledOnce();
      expect(paintBufferToCanvas.mock.calls[0][1]).toBe(currentPayload);
    });

    oldGeneration.resolve(
      renderedThumbnail(77, renderThumbnail.mock.calls[0][0]),
    );
    await flushAsyncWork();
    expect(paintBufferToCanvas).toHaveBeenCalledOnce();
  });

  it("unmount sonrası geciken sonucu uygulamaz ve canvas backing store'u boşaltır", async () => {
    const pending = createDeferred();
    renderThumbnail.mockReturnValue(pending.promise);

    const { getByLabelText, unmount } = renderOrganizer({
      props: {
        sessionId: "unmount-session",
        contentGeneration: 1,
        pageCount: 1,
      },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(1));

    const canvas = getByLabelText("Sayfa 1 minyatürü");
    unmount();
    expect(canvas.width).toBe(0);
    expect(canvas.height).toBe(0);

    pending.resolve(renderedThumbnail(55, renderThumbnail.mock.calls[0][0]));
    await flushAsyncWork();
    expect(paintBufferToCanvas).not.toHaveBeenCalled();
  });

  it("IPC hatasında kartı kaldırmak yerine hata placeholder'ı gösterir", async () => {
    renderThumbnail.mockRejectedValue(new Error("thumbnail failed"));

    const { getByText } = renderOrganizer({
      props: {
        sessionId: "error-session",
        contentGeneration: 1,
        pageCount: 1,
      },
    });

    await waitFor(() => expect(getByText("Önizleme yüklenemedi")).toBeTruthy());
    expect(paintBufferToCanvas).not.toHaveBeenCalled();
  });
});

describe("PageOrganizer worker-safety failures", () => {
  it("skips a timed-out page on reload and keeps rendering the others", async () => {
    renderThumbnail.mockImplementation(async (request) => {
      if (request.pageIndex === 1) {
        throw Object.assign(new Error("timed out"), { code: "PDFIUM_WORKER_TIMEOUT" });
      }
      return renderedThumbnail(255, request);
    });
    const props = { sessionId: "test-document", contentGeneration: 1, pageCount: 3 };
    const first = renderOrganizer({ props });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));
    await flushAsyncWork();
    first.unmount();

    const { container } = renderOrganizer({ props });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(5));
    await flushAsyncWork();
    expect(renderThumbnail.mock.calls.slice(3).map(([request]) => request.pageIndex))
      .toEqual([0, 2]);
    const failed = document.querySelectorAll(".thumbnail-placeholder.error");
    expect(failed).toHaveLength(1);
    expect(failed[0].getAttribute("title")).toBe("Sayfa 2 işlenirken zaman aşımı oluştu.");
  });

  it("stops requesting pages once the document is quarantined", async () => {
    renderThumbnail.mockImplementation(async () => {
      throw Object.assign(new Error("quarantined"), { code: "PDFIUM_DOCUMENT_QUARANTINED" });
    });
    renderOrganizer({
      props: { sessionId: "test-document", contentGeneration: 1, pageCount: 4 },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledOnce());
    await flushAsyncWork();
    await flushAsyncWork();
    expect(renderThumbnail).toHaveBeenCalledOnce();
  });
});

describe("PageOrganizer blank page insert", () => {
  const LETTER = { widthPt: 612, heightPt: 792 };
  // A portrait page with /Rotate 90: the worker reports its displayed (landscape) size.
  const ROTATED_LETTER = { widthPt: 792, heightPt: 612 };
  const props = { sessionId: "blank-doc", contentGeneration: 1, pageCount: 3 };

  function renderBlankOrganizer(extraProps = {}) {
    getPageSizes.mockResolvedValue([LETTER, ROTATED_LETTER, LETTER]);
    insertBlankPage.mockResolvedValue({ id: "blank-doc", contentGeneration: 2 });
    getSessionPageCount.mockResolvedValue(4);
    return renderOrganizer({ props: { ...props, ...extraProps } });
  }

  it("inserts after a card with that page's displayed size and maps later pages by one", async () => {
    const onpageMutated = vi.fn();
    const { getByLabelText } = renderBlankOrganizer({ onpageMutated });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));

    await fireEvent.click(getByLabelText("Sayfa 2 sonrasına boş sayfa ekle"));
    await waitFor(() => expect(onpageMutated).toHaveBeenCalledOnce());

    expect(getPageSizes).toHaveBeenCalledWith("blank-doc", 1);
    expect(insertBlankPage).toHaveBeenCalledWith("blank-doc", 1, 2, 792, 612);
    expect(getSessionPageCount).toHaveBeenCalledWith("blank-doc", 2);
    const { snapshot, mapPageIndex } = onpageMutated.mock.calls[0][0];
    expect(snapshot).toEqual({ id: "blank-doc", contentGeneration: 2 });
    expect([0, 1, 2].map(mapPageIndex)).toEqual([0, 1, 3]);
    // The dialog renders in a portal, outside the render container.
    await waitFor(() => expect(document.querySelectorAll(".page-card")).toHaveLength(4));
  });

  it("inserts at the start with the first page's size", async () => {
    const onpageMutated = vi.fn();
    const { getByRole } = renderBlankOrganizer({ onpageMutated });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));

    await fireEvent.click(getByRole("button", { name: "Başa boş sayfa ekle" }));
    await waitFor(() => expect(onpageMutated).toHaveBeenCalledOnce());

    expect(insertBlankPage).toHaveBeenCalledWith("blank-doc", 1, 0, 612, 792);
    const { mapPageIndex } = onpageMutated.mock.calls[0][0];
    expect([0, 1, 2].map(mapPageIndex)).toEqual([1, 2, 3]);
  });

  it("falls back to A4 when the page sizes cannot be loaded", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const onpageMutated = vi.fn();
    const { getByLabelText } = renderBlankOrganizer({ onpageMutated });
    getPageSizes.mockRejectedValue(new Error("worker gone"));
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));

    await fireEvent.click(getByLabelText("Sayfa 1 sonrasına boş sayfa ekle"));
    await waitFor(() => expect(onpageMutated).toHaveBeenCalledOnce());

    expect(insertBlankPage).toHaveBeenCalledWith("blank-doc", 1, 1, 595, 842);
    warn.mockRestore();
  });

  it("disables both buttons while a drag reorder is unsaved", async () => {
    const { getByLabelText, getByRole } = renderBlankOrganizer();
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));
    const startButton = getByRole("button", { name: "Başa boş sayfa ekle" });
    expect(startButton.disabled).toBe(false);

    const cards = document.querySelectorAll(".page-card");
    const dataTransfer = { effectAllowed: "", dropEffect: "" };
    await fireEvent.dragStart(cards[0], { dataTransfer });
    await fireEvent.drop(cards[2], { dataTransfer });

    expect(startButton.disabled).toBe(true);
    for (const page of [1, 2, 3]) {
      expect(getByLabelText(`Sayfa ${page} sonrasına boş sayfa ekle`).disabled).toBe(true);
    }
    await fireEvent.click(startButton);
    expect(insertBlankPage).not.toHaveBeenCalled();
  });

  it("shows no blank-page buttons when the feature cannot run", async () => {
    featureOverride.blankPageRunnable = false;
    const { queryByLabelText, queryAllByLabelText, queryByRole } = renderBlankOrganizer();
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));

    expect(queryByRole("button", { name: "Başa boş sayfa ekle" })).toBeNull();
    expect(queryByLabelText("Sayfa 1 sonrasına boş sayfa ekle")).toBeNull();
    expect(queryAllByLabelText("Sayfayı Çoğalt")).toHaveLength(3);
  });

  it("stays silent when the signature notice is declined and shows other errors", async () => {
    const onpageMutated = vi.fn();
    const { getByRole, queryByRole } = renderBlankOrganizer({ onpageMutated });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));
    const startButton = getByRole("button", { name: "Başa boş sayfa ekle" });

    insertBlankPage.mockRejectedValueOnce(new SignatureLossDeclinedError());
    await fireEvent.click(startButton);
    await waitFor(() => expect(startButton.disabled).toBe(false));
    expect(queryByRole("alert")).toBeNull();

    insertBlankPage.mockRejectedValueOnce(new Error("Ekleme indeksi aralık dışında"));
    await fireEvent.click(startButton);
    await waitFor(() => expect(getByRole("alert").textContent).toContain("Ekleme indeksi aralık dışında"));
    expect(onpageMutated).not.toHaveBeenCalled();
    expect(globalThis.alert).not.toHaveBeenCalled();
  });
});

describe("PageOrganizer lazy rendering & concurrent mutation guards (M23)", () => {
  const originalIO = globalThis.IntersectionObserver;

  afterEach(() => {
    globalThis.IntersectionObserver = originalIO;
  });

  it("lazy-renders only intersecting cards and releases offscreen canvases", async () => {
    const observers = [];
    globalThis.IntersectionObserver = class IntersectionObserverMock {
      constructor(callback, options = {}) {
        this.callback = callback;
        this.options = options;
        this.elements = new Set();
        observers.push(this);
      }
      observe(element) {
        this.elements.add(element);
      }
      unobserve(element) {
        this.elements.delete(element);
      }
      disconnect() {
        this.elements.clear();
      }
    };

    const { getByLabelText } = renderOrganizer({
      props: { sessionId: "large-doc", contentGeneration: 1, pageCount: 10 },
    });
    await flushAsyncWork();
    expect(renderThumbnail).not.toHaveBeenCalled();

    const loadObs = observers.find((o) => o.options.rootMargin === "200px");
    const releaseObs = observers.find((o) => o.options.rootMargin === "800px");
    const cards = Array.from(document.querySelectorAll(".page-card"));
    expect(cards).toHaveLength(10);

    // Only pages 0 and 1 intersect.
    loadObs.callback([
      { target: cards[0], isIntersecting: true },
      { target: cards[1], isIntersecting: true },
    ]);
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(2));
    expect(renderThumbnail.mock.calls.map(([req]) => req.pageIndex)).toEqual([0, 1]);

    const firstCanvas = getByLabelText("Sayfa 1 minyatürü");
    expect(firstCanvas.width).toBe(2);

    // Page 0 leaves release zone -> backing store released.
    loadObs.callback([{ target: cards[0], isIntersecting: false }]);
    releaseObs.callback([{ target: cards[0], isIntersecting: false }]);
    await flushAsyncWork();
    expect(firstCanvas.width).toBe(0);
    expect(firstCanvas.height).toBe(0);

    // Scrolling back re-renders page 0.
    releaseObs.callback([{ target: cards[0], isIntersecting: true }]);
    loadObs.callback([{ target: cards[0], isIntersecting: true }]);
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));
    expect(renderThumbnail.mock.calls[2][0].pageIndex).toBe(0);
  });

  it("disables rotate and delete buttons while isSaving and restores thumbnail when delete signature warning is declined", async () => {
    const pendingRotate = createDeferred();
    rotatePage.mockReturnValueOnce(pendingRotate.promise);

    const { getByTitle } = renderOrganizer({
      props: { sessionId: "busy-doc", contentGeneration: 1, pageCount: 1 },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(1));

    const rotateLeft = getByTitle("Sola Döndür");
    const rotateRight = getByTitle("Sağa Döndür");
    const deleteBtn = getByTitle("Sayfayı Sil");

    await fireEvent.click(rotateRight);
    await waitFor(() => expect(rotateRight.disabled).toBe(true));
    expect(rotateLeft.disabled).toBe(true);
    expect(deleteBtn.disabled).toBe(true);

    pendingRotate.resolve({ contentGeneration: 2 });
    renderSessionMock.current = { sessionId: "busy-doc", contentGeneration: 2 };
    await waitFor(() => expect(getByTitle("Sağa Döndür").disabled).toBe(false));
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(2));

    confirmDialog.mockResolvedValueOnce(true);
    deletePages.mockRejectedValueOnce(new SignatureLossDeclinedError());
    await fireEvent.click(getByTitle("Sayfayı Sil"));
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));
    expect(globalThis.alert).not.toHaveBeenCalled();
  });

  it("supports accessible keyboard reorder controls, disables them while saving, and allows dismissing error banners", async () => {
    const pendingSave = createDeferred();
    reorderPages.mockReturnValueOnce(pendingSave.promise);
    const onorderSaved = vi.fn();

    const { getByLabelText, getByRole, queryByRole } = renderOrganizer({
      props: { sessionId: "reorder-doc", contentGeneration: 1, pageCount: 3, onorderSaved },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));

    const firstEarlier = getByLabelText("Sayfa 1 önceye taşı");
    const lastLater = getByLabelText("Sayfa 3 sonraya taşı");
    expect(firstEarlier.disabled).toBe(true);
    expect(lastLater.disabled).toBe(true);

    await fireEvent.click(getByLabelText("Sayfa 2 önceye taşı"));
    await fireEvent.click(getByRole("button", { name: "Sıralamayı Kaydet" }));

    expect(reorderPages).toHaveBeenCalledWith("reorder-doc", 1, [1, 0, 2]);
    await waitFor(() => expect(getByLabelText("Sayfa 2 önceye taşı").disabled).toBe(true));
    expect(getByLabelText("Sayfa 1 sonraya taşı").disabled).toBe(true);

    pendingSave.reject(new Error("Sıralama hatası"));
    await waitFor(() => expect(getByRole("alert").textContent).toContain("Sıralama hatası"));
    expect(globalThis.alert).not.toHaveBeenCalled();

    await fireEvent.click(getByLabelText("Hata bildirimini kapat"));
    expect(queryByRole("alert")).toBeNull();
  });
});

describe("PageOrganizer importPages (duplicate, insert, replace)", () => {
  it("duplicates a page and emits exact shifted mapPageIndex while reloading thumbnails", async () => {
    const onpageMutated = vi.fn();
    importPages.mockResolvedValueOnce({ id: "dup-doc", contentGeneration: 2 });
    getSessionPageCount.mockResolvedValueOnce(4);

    const { getAllByTitle } = renderOrganizer({
      props: { sessionId: "dup-doc", contentGeneration: 1, pageCount: 3, onpageMutated },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(3));

    renderSessionMock.current = { sessionId: "dup-doc", contentGeneration: 2 };
    await fireEvent.click(getAllByTitle("Sayfayı Çoğalt")[1]);
    await waitFor(() => expect(onpageMutated).toHaveBeenCalledOnce());

    expect(importPages).toHaveBeenCalledWith("dup-doc", 1, {
      sourcePages: [1],
      atIndex: 2,
      replaceCount: 0,
    });
    const { snapshot, mapPageIndex } = onpageMutated.mock.calls[0][0];
    expect(snapshot).toEqual({ id: "dup-doc", contentGeneration: 2 });
    expect([0, 1, 2].map(mapPageIndex)).toEqual([0, 1, 3]);
    await waitFor(() => expect(document.querySelectorAll(".page-card")).toHaveLength(4));
  });

  it("imports pages from another PDF to insert or replace and drops replaced indices in mapPageIndex", async () => {
    const onpageMutated = vi.fn();
    openDialog.mockResolvedValueOnce("/tmp/source-form.pdf");
    confirmDialog.mockResolvedValueOnce(true);
    // Replace pages 2-3 (indices 1..=2, replaceCount=2) with 1 page from source -> total 4 -> 3.
    importPages.mockResolvedValueOnce({ id: "rep-doc", contentGeneration: 2 });
    getSessionPageCount.mockResolvedValueOnce(3);

    const { getByRole, getByLabelText, queryByText } = renderOrganizer({
      props: { sessionId: "rep-doc", contentGeneration: 1, pageCount: 4, onpageMutated },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(4));

    await fireEvent.click(getByRole("button", { name: "Dosyadan sayfa ekle / değiştir…" }));
    await waitFor(() => expect(getByLabelText("Konum")).toBeTruthy());

    await fireEvent.input(getByLabelText("Kaynak sayfalar"), { target: { value: "1" } });
    await fireEvent.change(getByLabelText("Konum"), { target: { value: "replace" } });
    await fireEvent.input(getByLabelText("Değiştirilecek sayfalar"), { target: { value: "2-3" } });

    renderSessionMock.current = { sessionId: "rep-doc", contentGeneration: 2 };
    await fireEvent.click(getByRole("button", { name: "Uygula" }));
    await waitFor(() => expect(onpageMutated).toHaveBeenCalledOnce());

    expect(confirmDialog).toHaveBeenCalledWith(
      expect.stringContaining("2-3. sayfalar"),
      expect.objectContaining({ title: "Sayfaları Değiştir" }),
    );
    expect(importPages).toHaveBeenCalledWith("rep-doc", 1, {
      sourcePath: "/tmp/source-form.pdf",
      sourcePages: [0],
      atIndex: 1,
      replaceCount: 2,
    });
    const { mapPageIndex } = onpageMutated.mock.calls[0][0];
    expect([0, 1, 2, 3].map(mapPageIndex)).toEqual([0, -1, -1, 2]);
    await waitFor(() => expect(queryByText("source-form.pdf")).toBeNull());
    await waitFor(() => expect(document.querySelectorAll(".page-card")).toHaveLength(3));
  });
});

describe("PageOrganizer encrypted PDF permissions (Madde 29)", () => {
  it("disables all page-assembly mutations and displays a warning banner when canAssemble is false", async () => {
    const { getByRole, getByText, getAllByTitle, getByLabelText } = renderOrganizer({
      props: {
        sessionId: "restricted-doc",
        contentGeneration: 1,
        pageCount: 2,
        canAssemble: false,
        encrypted: true,
      },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(2));

    expect(getByRole("status").textContent).toContain("sayfa düzenleme");
    expect(getByText(/sayfa ayıklama desteklenmiyor/)).toBeTruthy();
    expect(getByRole("button", { name: "Dosyadan sayfa ekle / değiştir…" }).disabled).toBe(true);
    expect(getByRole("button", { name: "Başa boş sayfa ekle" }).disabled).toBe(true);
    expect(getByRole("button", { name: "Sıralamayı Kaydet" }).disabled).toBe(true);
    expect(getByLabelText("Sayfa 2 önceye taşı").disabled).toBe(true);
    expect(getAllByTitle("Sağa Döndür")[0].disabled).toBe(true);
    expect(getAllByTitle("Sayfayı Sil")[0].disabled).toBe(true);

    await fireEvent.click(getAllByTitle("Sağa Döndür")[0]);
    await fireEvent.click(getByRole("button", { name: "Sıralamayı Kaydet" }));
    expect(rotatePage).not.toHaveBeenCalled();
    expect(reorderPages).not.toHaveBeenCalled();
  });

  it("shows the ExtractPages note on permitted encrypted PDFs while keeping assembly controls enabled", async () => {
    const { getByRole, getByText, queryByRole, getAllByTitle } = renderOrganizer({
      props: {
        sessionId: "enc-allowed-doc",
        contentGeneration: 1,
        pageCount: 2,
        canAssemble: true,
        encrypted: true,
      },
    });
    await waitFor(() => expect(renderThumbnail).toHaveBeenCalledTimes(2));

    expect(queryByRole("status")).toBeNull();
    expect(getByText(/sayfa ayıklama desteklenmiyor/)).toBeTruthy();
    expect(getByRole("button", { name: "Sıralamayı Kaydet" }).disabled).toBe(false);
    expect(getAllByTitle("Sağa Döndür")[0].disabled).toBe(false);
  });
});
