import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { confirm as confirmDialog } from "@tauri-apps/plugin-dialog";
import {
  addAnnotation,
  addAnnotationReply,
  deleteAnnotation,
  getPageAnnotations,
} from "../pdfState.js";
import { requireAsyncPromptCoordinator } from "../services/asyncPrompt.svelte.js";
import { DOCUMENT_SESSION_CONTEXT } from "../stores/documentSession.svelte.js";
import AnnotationLayer from "./AnnotationLayer.svelte";

const promptRequestMock = vi.hoisted(() => vi.fn());

vi.mock("../pdfState.js", () => ({
  getPageAnnotations: vi.fn(),
  addAnnotation: vi.fn(),
  addAnnotationReply: vi.fn(),
  addInkAnnotation: vi.fn(),
  deleteAnnotation: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  confirm: vi.fn(),
}));
vi.mock("../services/asyncPrompt.svelte.js", () => ({
  requireAsyncPromptCoordinator: vi.fn(() => ({
    request: promptRequestMock,
  })),
}));

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

describe("AnnotationLayer session identity", () => {
  it("loads annotations with sessionId and content generation", async () => {
    getPageAnnotations.mockResolvedValue([]);
    render(AnnotationLayer, {
      props: {
        sessionId: "annotation-session",
        contentGeneration: 5,
        pageIndex: 2,
      },
    });

    await waitFor(() => {
      expect(getPageAnnotations).toHaveBeenCalledWith(
        "annotation-session",
        5,
        2,
      );
    });
  });

  it("does not paint annotations returned for an old session", async () => {
    let resolveOld;
    getPageAnnotations
      .mockImplementationOnce(
        () => new Promise((resolve) => {
          resolveOld = resolve;
        }),
      )
      .mockResolvedValueOnce([]);

    const view = render(AnnotationLayer, {
      props: {
        sessionId: "old-session",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 100,
        pageHeight: 100,
      },
    });
    await waitFor(() => expect(getPageAnnotations).toHaveBeenCalledTimes(1));

    await view.rerender({
      sessionId: "new-session",
      contentGeneration: 2,
    });
    await waitFor(() => expect(getPageAnnotations).toHaveBeenCalledTimes(2));

    resolveOld([
      {
        id: "old-annotation",
        annot_type: "Highlight",
        normalized_rect: { x: 0, y: 0, width: 0.1, height: 0.1 },
        color: "#ffff00",
      },
    ]);
    await Promise.resolve();
    expect(view.queryByTitle("Highlight")).toBeNull();
  });
});

/**
 * jsdom layout yapmaz; katmanın transformsuz boyutu ve döndürülmüş/ölçeklenmiş
 * sınır kutusu elle verilir.
 */
function stubLayerLayout(layer, { width, height, boundingRect }) {
  Object.defineProperty(layer, "offsetWidth", { configurable: true, value: width });
  Object.defineProperty(layer, "offsetHeight", { configurable: true, value: height });
  layer.getBoundingClientRect = () => ({
    ...boundingRect,
    right: boundingRect.left + boundingRect.width,
    bottom: boundingRect.top + boundingRect.height,
    x: boundingRect.left,
    y: boundingRect.top,
  });
}

describe("AnnotationLayer tools", () => {
  it("does not draw while a form design tool is active", async () => {
    getPageAnnotations.mockResolvedValue([]);
    const { container } = render(AnnotationLayer, {
      props: { sessionId: "s", contentGeneration: 1, pageIndex: 0, pageWidth: 300, pageHeight: 500, activeTool: "form-text" },
    });
    const layer = container.querySelector(".annotation-layer");
    expect(layer.classList.contains("drawing")).toBe(false);
    stubLayerLayout(layer, { width: 300, height: 500, boundingRect: { left: 0, top: 0, width: 300, height: 500 } });
    await fireEvent.pointerDown(layer, { button: 0, clientX: 30, clientY: 50 });
    await fireEvent.pointerMove(layer, { clientX: 200, clientY: 300 });
    await fireEvent.pointerUp(layer, { clientX: 200, clientY: 300 });
    expect(addAnnotation).not.toHaveBeenCalled();
  });
});

describe("AnnotationLayer coordinates", () => {
  it("sends the drawn rect in normalized display space under viewer rotation and zoom", async () => {
    getPageAnnotations.mockResolvedValue([]);
    addAnnotation.mockResolvedValue({ contentGeneration: 6 });
    const { container } = render(AnnotationLayer, {
      props: {
        sessionId: "annotation-session",
        contentGeneration: 5,
        pageIndex: 0,
        rotation: 90,
        pageWidth: 300,
        pageHeight: 500,
        activeTool: "highlight",
      },
    });
    const layer = container.querySelector(".annotation-layer");
    // 300×500 katman, 90° döndürülmüş ve toplam 2× ölçeklenmiş: sınır kutusu 1000×600.
    stubLayerLayout(layer, {
      width: 300,
      height: 500,
      boundingRect: { left: 100, top: 50, width: 1000, height: 600 },
    });

    // 90°'de yerel (u, v) ekranda (left + 1000·(1 − v), top + 600·u) noktasındadır.
    await fireEvent.pointerDown(layer, { button: 0, clientX: 100 + 1000 * 0.8, clientY: 50 + 600 * 0.1 });
    await fireEvent.pointerMove(layer, { clientX: 100 + 1000 * 0.4, clientY: 50 + 600 * 0.5 });

    const preview = container.querySelector(".annot-preview");
    expect(parseFloat(preview.style.left)).toBeCloseTo(10, 9);
    expect(parseFloat(preview.style.top)).toBeCloseTo(20, 9);
    expect(parseFloat(preview.style.width)).toBeCloseTo(40, 9);
    expect(parseFloat(preview.style.height)).toBeCloseTo(40, 9);

    await fireEvent.pointerUp(layer, { clientX: 100 + 1000 * 0.4, clientY: 50 + 600 * 0.5 });

    await waitFor(() => expect(addAnnotation).toHaveBeenCalledTimes(1));
    const [session, generation, page, type, normalizedRect] = addAnnotation.mock.calls[0];
    expect([session, generation, page, type]).toEqual(["annotation-session", 5, 0, "Highlight"]);
    expect(normalizedRect.x).toBeCloseTo(0.1, 9);
    expect(normalizedRect.y).toBeCloseTo(0.2, 9);
    expect(normalizedRect.width).toBeCloseTo(0.4, 9);
    expect(normalizedRect.height).toBeCloseTo(0.4, 9);
  });

  it("positions stored annotations from their normalized display rect", async () => {
    getPageAnnotations.mockResolvedValue([
      {
        id: "0",
        annot_type: "Highlight",
        color: "#ffcc00",
        normalized_rect: { x: 0.25, y: 0.5, width: 0.125, height: 0.0625 },
        contents: null,
      },
    ]);
    const view = render(AnnotationLayer, {
      props: { sessionId: "annotation-session", contentGeneration: 1, pageIndex: 0 },
    });

    const item = await view.findByTitle("Highlight");
    expect(item.style.left).toBe("25%");
    expect(item.style.top).toBe("50%");
    expect(item.style.width).toBe("12.5%");
    expect(item.style.height).toBe("6.25%");
  });
});

describe("AnnotationLayer races, errors and pointercancel (M20)", () => {
  it("aborts text annotation creation when session changes while asyncPrompt is open", async () => {
    let resolvePrompt;
    promptRequestMock.mockImplementationOnce(
      () => new Promise((resolve) => {
        resolvePrompt = resolve;
      }),
    );
    getPageAnnotations.mockResolvedValue([]);

    const view = render(AnnotationLayer, {
      props: {
        sessionId: "doc-a",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 300,
        pageHeight: 500,
        activeTool: "text",
      },
    });
    const layer = view.container.querySelector(".annotation-layer");
    stubLayerLayout(layer, { width: 300, height: 500, boundingRect: { left: 0, top: 0, width: 300, height: 500 } });

    await fireEvent.pointerDown(layer, { button: 0, clientX: 60, clientY: 100 });
    await fireEvent.pointerUp(layer, { clientX: 60, clientY: 100 });
    await waitFor(() => expect(promptRequestMock).toHaveBeenCalledTimes(1));

    await view.rerender({ sessionId: "doc-b", contentGeneration: 1 });
    resolvePrompt("Not metni");
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 10));

    expect(addAnnotation).not.toHaveBeenCalled();
  });

  it("aborts annotation deletion when session changes while confirmDialog is open", async () => {
    let resolveConfirm;
    confirmDialog.mockImplementationOnce(
      () => new Promise((resolve) => {
        resolveConfirm = resolve;
      }),
    );
    getPageAnnotations.mockResolvedValueOnce([
      {
        id: "ann-1",
        annot_type: "Highlight",
        color: "#ffcc00",
        normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.1 },
        contents: null,
      },
    ]).mockResolvedValueOnce([]);

    const view = render(AnnotationLayer, {
      props: { sessionId: "doc-a", contentGeneration: 1, pageIndex: 0 },
    });
    const item = await view.findByTitle("Highlight");
    await fireEvent.click(item);
    const deleteButton = await view.findByRole("button", { name: "Açıklamayı sil" });
    await fireEvent.click(deleteButton);
    await waitFor(() => expect(confirmDialog).toHaveBeenCalledTimes(1));

    await view.rerender({ sessionId: "doc-b", contentGeneration: 1 });
    resolveConfirm(true);
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 10));

    expect(deleteAnnotation).not.toHaveBeenCalled();
  });

  it("clears annotations when sessionId changes or empties and catches loadAnnotations errors", async () => {
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      getPageAnnotations
        .mockResolvedValueOnce([
          {
            id: "ann-1",
            annot_type: "Highlight",
            color: "#ffcc00",
            normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.1 },
            contents: null,
          },
        ])
        .mockRejectedValueOnce(new Error("load failed"));

      const view = render(AnnotationLayer, {
        props: { sessionId: "doc-a", contentGeneration: 1, pageIndex: 0 },
      });
      expect(await view.findByTitle("Highlight")).toBeTruthy();

      await view.rerender({ sessionId: "doc-b", contentGeneration: 1 });
      expect(view.queryByTitle("Highlight")).toBeNull();
      await waitFor(() => expect(errorSpy).toHaveBeenCalled());

      await view.rerender({ sessionId: "", contentGeneration: 0 });
      expect(view.queryByTitle("Highlight")).toBeNull();
    } finally {
      errorSpy.mockRestore();
    }
  });

  it("does not trigger duplicate getPageAnnotations calls after addAnnotation and delegates snapshot to parent", async () => {
    getPageAnnotations.mockResolvedValue([]);
    addAnnotation.mockResolvedValue({ id: "doc-a", contentGeneration: 2 });
    const onsessionSnapshot = vi.fn();

    const { container } = render(AnnotationLayer, {
      props: {
        sessionId: "doc-a",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 300,
        pageHeight: 500,
        activeTool: "highlight",
        onsessionSnapshot,
      },
    });
    await waitFor(() => expect(getPageAnnotations).toHaveBeenCalledTimes(1));
    const layer = container.querySelector(".annotation-layer");
    stubLayerLayout(layer, { width: 300, height: 500, boundingRect: { left: 0, top: 0, width: 300, height: 500 } });

    await fireEvent.pointerDown(layer, { button: 0, clientX: 20, clientY: 20 });
    await fireEvent.pointerMove(layer, { clientX: 120, clientY: 120 });
    await fireEvent.pointerUp(layer, { clientX: 120, clientY: 120 });

    await waitFor(() => expect(onsessionSnapshot).toHaveBeenCalledWith({ id: "doc-a", contentGeneration: 2 }));
    // No duplicate local fetch before parent bumps contentGeneration.
    expect(getPageAnnotations).toHaveBeenCalledTimes(1);
    expect(requireAsyncPromptCoordinator).toHaveBeenCalled();
  });

  it("resets drawing state on pointercancel so subsequent pointerup does not add an annotation", async () => {
    getPageAnnotations.mockResolvedValue([]);
    const { container } = render(AnnotationLayer, {
      props: {
        sessionId: "doc-a",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 300,
        pageHeight: 500,
        activeTool: "highlight",
      },
    });
    const layer = container.querySelector(".annotation-layer");
    stubLayerLayout(layer, { width: 300, height: 500, boundingRect: { left: 0, top: 0, width: 300, height: 500 } });

    await fireEvent.pointerDown(layer, { button: 0, pointerId: 1, clientX: 20, clientY: 20 });
    await fireEvent.pointerMove(layer, { pointerId: 1, clientX: 150, clientY: 150 });
    expect(container.querySelector(".annot-preview")).not.toBeNull();

    await fireEvent.pointerCancel(layer, { pointerId: 1 });
    expect(container.querySelector(".annot-preview")).toBeNull();

    await fireEvent.pointerUp(layer, { pointerId: 1, clientX: 150, clientY: 150 });
    expect(addAnnotation).not.toHaveBeenCalled();
  });
});

describe("AnnotationLayer Madde 17 tools & IRT threading", () => {
  it("draws a horizontal Line with min 0.004 padded normalizedRect and line options", async () => {
    getPageAnnotations.mockResolvedValue([]);
    addAnnotation.mockResolvedValue({ contentGeneration: 2 });
    const onsessionSnapshot = vi.fn();

    const { container } = render(AnnotationLayer, {
      props: {
        sessionId: "s1",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 600,
        pageHeight: 800,
        activeTool: "line",
        activeColor: "#2563eb",
        strokeWidth: 4,
        opacity: 0.8,
        author: "Umut",
        onsessionSnapshot,
      },
    });
    const layer = container.querySelector(".annotation-layer");
    stubLayerLayout(layer, { width: 600, height: 800, boundingRect: { left: 0, top: 0, width: 600, height: 800 } });

    await fireEvent.pointerDown(layer, { button: 0, pointerId: 1, clientX: 120, clientY: 400 });
    await fireEvent.pointerMove(layer, { pointerId: 1, clientX: 480, clientY: 400 });
    expect(container.querySelector(".line-preview line")).not.toBeNull();
    await fireEvent.pointerUp(layer, { pointerId: 1, clientX: 480, clientY: 400 });

    await waitFor(() => expect(addAnnotation).toHaveBeenCalledTimes(1));
    const [, , , type, rect, color, contents, options] = addAnnotation.mock.calls[0];
    expect(type).toBe("Line");
    expect(color).toBe("#2563eb");
    expect(contents).toBeNull();
    expect(rect.x).toBeCloseTo(0.2, 6);
    expect(rect.width).toBeCloseTo(0.6, 6);
    expect(rect.height).toBeGreaterThanOrEqual(0.004);
    expect(options).toEqual({
      points: [
        { x: 0.2, y: 0.5 },
        { x: 0.8, y: 0.5 },
      ],
      strokeWidth: 4,
      opacity: 0.8,
      author: "Umut",
    });
  });

  it("draws an Arrow with OpenArrow preview and lineEnding option", async () => {
    getPageAnnotations.mockResolvedValue([]);
    addAnnotation.mockResolvedValue({ contentGeneration: 2 });

    const { container } = render(AnnotationLayer, {
      props: {
        sessionId: "s1",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 600,
        pageHeight: 800,
        activeTool: "arrow",
        activeColor: "#dc2626",
        strokeWidth: 3,
        arrowStyle: "OpenArrow",
      },
    });
    const layer = container.querySelector(".annotation-layer");
    stubLayerLayout(layer, { width: 600, height: 800, boundingRect: { left: 0, top: 0, width: 600, height: 800 } });

    await fireEvent.pointerDown(layer, { button: 0, pointerId: 1, clientX: 60, clientY: 80 });
    await fireEvent.pointerMove(layer, { pointerId: 1, clientX: 300, clientY: 320 });
    expect(container.querySelector(".arrow-preview polyline")).not.toBeNull();
    await fireEvent.pointerUp(layer, { pointerId: 1, clientX: 300, clientY: 320 });

    await waitFor(() => expect(addAnnotation).toHaveBeenCalledTimes(1));
    const [, , , type, , , , options] = addAnnotation.mock.calls[0];
    expect(type).toBe("Arrow");
    expect(options.lineEnding).toBe("OpenArrow");
    expect(options.points).toHaveLength(2);
  });

  it("draws a Polygon with click vertices, Enter/first-vertex close, and Esc cancel", async () => {
    getPageAnnotations.mockResolvedValue([]);
    addAnnotation.mockResolvedValue({ contentGeneration: 2 });

    const { container } = render(AnnotationLayer, {
      props: {
        sessionId: "s1",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 600,
        pageHeight: 800,
        activeTool: "polygon",
        activeColor: "#16a34a",
        fillColor: "#bbf7d0",
        strokeWidth: 2,
        opacity: 0.9,
      },
    });
    const layer = container.querySelector(".annotation-layer");
    stubLayerLayout(layer, { width: 600, height: 800, boundingRect: { left: 0, top: 0, width: 600, height: 800 } });

    // Start a polygon then cancel with Escape.
    await fireEvent.pointerDown(layer, { button: 0, clientX: 60, clientY: 80 });
    await fireEvent.pointerDown(layer, { button: 0, clientX: 180, clientY: 80 });
    expect(container.querySelector(".polygon-preview")).not.toBeNull();
    await fireEvent.keyDown(window, { key: "Escape" });
    expect(container.querySelector(".polygon-preview")).toBeNull();
    expect(addAnnotation).not.toHaveBeenCalled();

    // Draw 3 vertices and close by clicking the first vertex.
    await fireEvent.pointerDown(layer, { button: 0, clientX: 60, clientY: 80 });
    await fireEvent.pointerDown(layer, { button: 0, clientX: 300, clientY: 80 });
    await fireEvent.pointerDown(layer, { button: 0, clientX: 180, clientY: 320 });
    await fireEvent.pointerDown(layer, { button: 0, clientX: 62, clientY: 81 });

    await waitFor(() => expect(addAnnotation).toHaveBeenCalledTimes(1));
    const [, , , type, rect, , , options] = addAnnotation.mock.calls[0];
    expect(type).toBe("Polygon");
    expect(rect.x).toBeCloseTo(0.1, 6);
    expect(rect.y).toBeCloseTo(0.1, 6);
    expect(rect.width).toBeCloseTo(0.4, 6);
    expect(rect.height).toBeCloseTo(0.3, 6);
    expect(options.points).toHaveLength(3);
    expect(options.fillColor).toBe("#bbf7d0");
  });

  it("places FreeText with Turkish UTF-8 text and Stamp with stampName", async () => {
    getPageAnnotations.mockResolvedValue([]);
    addAnnotation.mockResolvedValue({ contentGeneration: 2 });
    promptRequestMock.mockResolvedValueOnce("İğne, Şişe, Çığlık, Özgür Ülke");

    const view = render(AnnotationLayer, {
      props: {
        sessionId: "s1",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 600,
        pageHeight: 800,
        activeTool: "freetext",
        activeColor: "#111827",
        fillColor: "#fef9c3",
        fontSize: 16,
        opacity: 1,
      },
    });
    const layer = view.container.querySelector(".annotation-layer");
    stubLayerLayout(layer, { width: 600, height: 800, boundingRect: { left: 0, top: 0, width: 600, height: 800 } });

    // Single click placement for FreeText
    await fireEvent.pointerDown(layer, { button: 0, pointerId: 1, clientX: 120, clientY: 160 });
    await fireEvent.pointerUp(layer, { pointerId: 1, clientX: 120, clientY: 160 });
    await waitFor(() => expect(addAnnotation).toHaveBeenCalledTimes(1));
    expect(addAnnotation.mock.calls[0][3]).toBe("FreeText");
    expect(addAnnotation.mock.calls[0][6]).toBe("İğne, Şişe, Çığlık, Özgür Ülke");
    expect(addAnnotation.mock.calls[0][7]).toMatchObject({ fontSize: 16, fillColor: "#fef9c3", opacity: 1 });

    // Switch to Stamp tool and click to place
    await view.rerender({ activeTool: "stamp", stampName: "Confidential", activeColor: "#dc2626", opacity: 0.9 });
    await fireEvent.pointerDown(layer, { button: 0, pointerId: 2, clientX: 180, clientY: 240 });
    await fireEvent.pointerMove(layer, { pointerId: 2, clientX: 360, clientY: 320 });
    expect(view.container.querySelector(".stamp-preview-text")?.textContent).toBe("CONFIDENTIAL");
    await fireEvent.pointerUp(layer, { pointerId: 2, clientX: 360, clientY: 320 });

    await waitFor(() => expect(addAnnotation).toHaveBeenCalledTimes(2));
    expect(addAnnotation.mock.calls[1][3]).toBe("Stamp");
    expect(addAnnotation.mock.calls[1][7]).toMatchObject({ stampName: "Confidential", opacity: 0.9 });
  });

  it("filters Popup/Widget/Link/replies, handles IRT cycles, shows reply badge, and submits/deletes replies", async () => {
    getPageAnnotations.mockResolvedValue([
      {
        id: "0",
        nm: "ag-parent",
        annot_type: "Line",
        line_endings: ["None", "ClosedArrow"],
        color: "#ef4444",
        normalized_rect: { x: 0.1, y: 0.2, width: 0.3, height: 0.05 },
        contents: "Ok notu",
        author: "Ali",
      },
      {
        id: "1",
        nm: "ag-reply-1",
        annot_type: "Text",
        color: "#ef4444",
        normalized_rect: { x: 0.1, y: 0.2, width: 0.3, height: 0.05 },
        contents: "İlk yanıt",
        parent_nm: "ag-parent",
        parent_id: "0",
        reply_type: "R",
        author: "Ayşe",
      },
      {
        id: "2",
        nm: "ag-reply-2",
        annot_type: "Text",
        color: "#ef4444",
        normalized_rect: { x: 0.1, y: 0.2, width: 0.3, height: 0.05 },
        contents: "İç içe yanıt",
        parent_nm: "ag-reply-1",
        reply_type: "R",
      },
      // Filtered non-overlay annotations
      { id: "3", annot_type: "Popup", color: "#000000", normalized_rect: { x: 0, y: 0, width: 0.1, height: 0.1 } },
      { id: "4", annot_type: "Widget", color: "#000000", normalized_rect: { x: 0, y: 0, width: 0.1, height: 0.1 } },
      { id: "5", annot_type: "XfaWidget", color: "#000000", normalized_rect: { x: 0, y: 0, width: 0.1, height: 0.1 } },
      { id: "6", annot_type: "Link", color: "#000000", normalized_rect: { x: 0, y: 0, width: 0.1, height: 0.1 } },
      // Cycle replies (must not hang or render as top-level)
      { id: "7", nm: "cyc-a", annot_type: "Text", parent_nm: "cyc-b", reply_type: "R", color: "#000000", normalized_rect: { x: 0, y: 0, width: 0.1, height: 0.1 } },
      { id: "8", nm: "cyc-b", annot_type: "Text", parent_nm: "cyc-a", reply_type: "R", color: "#000000", normalized_rect: { x: 0, y: 0, width: 0.1, height: 0.1 } },
    ]);
    addAnnotationReply.mockResolvedValue({ contentGeneration: 2 });
    deleteAnnotation.mockResolvedValue({ contentGeneration: 3 });
    confirmDialog.mockResolvedValue(true);
    const onsessionSnapshot = vi.fn();

    const view = render(AnnotationLayer, {
      props: {
        sessionId: "s1",
        contentGeneration: 1,
        pageIndex: 0,
        author: "Umut",
        onsessionSnapshot,
      },
    });

    const parentBtn = await view.findByTitle("Ok notu");
    expect(view.container.querySelectorAll(".annot-item")).toHaveLength(1);
    expect(parentBtn.getAttribute("data-annot-subtype")).toBe("arrow");
    expect(view.getByLabelText("2 yanıt").textContent).toBe("2");

    // Open thread popover
    await fireEvent.click(parentBtn);
    expect(view.getByRole("dialog", { name: "Ok detayları" })).toBeTruthy();
    expect(view.getByText("İlk yanıt")).toBeTruthy();
    expect(view.getByText("İç içe yanıt")).toBeTruthy();

    // Submit a new reply
    await fireEvent.input(view.getByLabelText("Yanıt metni"), { target: { value: "Yeni yanıt" } });
    await fireEvent.click(view.getByRole("button", { name: "Yanıtla" }));
    await waitFor(() =>
      expect(addAnnotationReply).toHaveBeenCalledWith("s1", 1, 0, "ag-parent", "Yeni yanıt", "Umut"),
    );

    // Cascade delete confirmation mentions reply count
    await fireEvent.click(view.getByRole("button", { name: "Açıklamayı sil" }));
    await waitFor(() => expect(deleteAnnotation).toHaveBeenCalledWith("s1", 1, 0, "ag-parent"));
    expect(confirmDialog.mock.calls[0][0]).toContain("2 yanıtı");
  });

  it("keeps the thread popover open after /NM backfill on first reply and warns on nested reply delete", async () => {
    getPageAnnotations
      .mockResolvedValueOnce([
        {
          id: "0",
          nm: null,
          annot_type: "Highlight",
          color: "#facc15",
          normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.05 },
          contents: "Eski vurgu",
        },
      ])
      .mockResolvedValueOnce([
        {
          id: "0",
          nm: "ag-backfilled-uuid",
          annot_type: "Highlight",
          color: "#facc15",
          normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.05 },
          contents: "Eski vurgu",
        },
        {
          id: "1",
          nm: "ag-reply-root",
          annot_type: "Text",
          color: "#facc15",
          normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.05 },
          contents: "İlk yanıt",
          parent_nm: "ag-backfilled-uuid",
          parent_id: "0",
          reply_type: "R",
        },
        {
          id: "2",
          nm: "ag-reply-child",
          annot_type: "Text",
          color: "#facc15",
          normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.05 },
          contents: "Alt yanıt",
          parent_nm: "ag-reply-root",
          parent_id: "1",
          reply_type: "R",
        },
      ]);
    addAnnotationReply.mockResolvedValue({ contentGeneration: 2 });
    deleteAnnotation.mockResolvedValue({ contentGeneration: 3 });
    confirmDialog.mockResolvedValue(true);

    const view = render(AnnotationLayer, {
      props: { sessionId: "s1", contentGeneration: 1, pageIndex: 0 },
    });
    await fireEvent.click(await view.findByTitle("Eski vurgu"));
    expect(view.getByRole("dialog", { name: "Vurgulama detayları" })).toBeTruthy();

    // First reply targets index "0" since parent had no /NM yet
    await fireEvent.input(view.getByLabelText("Yanıt metni"), { target: { value: "İlk yanıt" } });
    await fireEvent.click(view.getByRole("button", { name: "Yanıtla" }));
    await waitFor(() =>
      expect(addAnnotationReply).toHaveBeenCalledWith("s1", 1, 0, "0", "İlk yanıt", undefined),
    );

    // Parent bumps contentGeneration and backend returns backfilled /NM + replies
    await view.rerender({ contentGeneration: 2 });
    await waitFor(() => expect(view.getByText("İlk yanıt")).toBeTruthy());
    // Popover remained open across /NM backfill
    expect(view.getByRole("dialog", { name: "Vurgulama detayları" })).toBeTruthy();

    // Subsequent reply now uses the backfilled stable /NM
    await fireEvent.input(view.getByLabelText("Yanıt metni"), { target: { value: "İkinci yanıt" } });
    await fireEvent.click(view.getByRole("button", { name: "Yanıtla" }));
    await waitFor(() =>
      expect(addAnnotationReply).toHaveBeenLastCalledWith(
        "s1",
        2,
        0,
        "ag-backfilled-uuid",
        "İkinci yanıt",
        undefined,
      ),
    );

    // Deleting depth-1 reply that has 1 nested child warns about the nested reply
    const replyDeleteButtons = view.getAllByRole("button", { name: "Yanıtı sil" });
    await fireEvent.click(replyDeleteButtons[0]);
    await waitFor(() =>
      expect(deleteAnnotation).toHaveBeenCalledWith("s1", 2, 0, "ag-reply-root"),
    );
    expect(confirmDialog.mock.calls[0][0]).toContain("1 alt yanıtı");
  });

  it("handles duplicate /NM, pure-digit /NM, and untrimmed /NM without crashing Svelte #each", async () => {
    getPageAnnotations.mockResolvedValue([
      {
        id: "0",
        nm: "42",
        annot_type: "Square",
        color: "#2563eb",
        normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.1 },
        contents: "Sayısal NM",
      },
      {
        id: "1",
        nm: " spaced-nm ",
        annot_type: "Square",
        color: "#16a34a",
        normalized_rect: { x: 0.4, y: 0.1, width: 0.2, height: 0.1 },
        contents: "Boşluklu NM",
      },
      {
        id: "2",
        nm: "dup-nm",
        annot_type: "Highlight",
        color: "#facc15",
        normalized_rect: { x: 0.1, y: 0.4, width: 0.2, height: 0.05 },
        contents: "Çift NM 1",
      },
      {
        id: "3",
        nm: "dup-nm",
        annot_type: "Highlight",
        color: "#facc15",
        normalized_rect: { x: 0.4, y: 0.4, width: 0.2, height: 0.05 },
        contents: "Çift NM 2",
      },
    ]);
    addAnnotationReply.mockResolvedValue({ contentGeneration: 2 });

    const view = render(AnnotationLayer, {
      props: { sessionId: "s1", contentGeneration: 1, pageIndex: 0 },
    });

    // All 4 overlays render without Svelte each_key_duplicate error
    expect(await view.findByTitle("Sayısal NM")).toBeTruthy();
    expect(view.getByTitle("Boşluklu NM")).toBeTruthy();
    expect(view.getByTitle("Çift NM 1")).toBeTruthy();
    expect(view.getByTitle("Çift NM 2")).toBeTruthy();

    // Pure-digit /NM "42" on index "0" must send "0", not "42"
    await fireEvent.click(view.getByTitle("Sayısal NM"));
    await fireEvent.input(view.getByLabelText("Yanıt metni"), { target: { value: "r1" } });
    await fireEvent.click(view.getByRole("button", { name: "Yanıtla" }));
    await waitFor(() =>
      expect(addAnnotationReply).toHaveBeenCalledWith("s1", 1, 0, "0", "r1", undefined),
    );

    // Leading/trailing whitespace /NM must be preserved untrimmed
    await fireEvent.click(view.getByTitle("Boşluklu NM"));
    await fireEvent.input(view.getByLabelText("Yanıt metni"), { target: { value: "r2" } });
    await fireEvent.click(view.getByRole("button", { name: "Yanıtla" }));
    await waitFor(() =>
      expect(addAnnotationReply).toHaveBeenLastCalledWith("s1", 1, 0, " spaced-nm ", "r2", undefined),
    );

    // Duplicate /NM must fall back to 0-based index ("3")
    await fireEvent.click(view.getByTitle("Çift NM 2"));
    await fireEvent.input(view.getByLabelText("Yanıt metni"), { target: { value: "r3" } });
    await fireEvent.click(view.getByRole("button", { name: "Yanıtla" }));
    await waitFor(() =>
      expect(addAnnotationReply).toHaveBeenLastCalledWith("s1", 1, 0, "3", "r3", undefined),
    );
  });

  it("disables drawing and hides reply/delete controls when session annotate permission is denied", async () => {
    getPageAnnotations.mockResolvedValue([
      {
        id: "0",
        nm: "ann-1",
        annot_type: "Highlight",
        color: "#facc15",
        normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.05 },
        contents: "Salt okunur açıklama",
      },
    ]);
    const documentSession = {
      active: {
        id: "s1",
        encrypted: true,
        editable: true,
        permissions: {
          modify: false,
          annotate: false,
          fillForms: true,
          assemble: false,
          authorForms: false,
          print: true,
          copy: false,
        },
      },
    };
    const view = render(AnnotationLayer, {
      props: {
        sessionId: "s1",
        contentGeneration: 1,
        pageIndex: 0,
        pageWidth: 300,
        pageHeight: 500,
        activeTool: "highlight",
      },
      context: new Map([[DOCUMENT_SESSION_CONTEXT, documentSession]]),
    });

    const layer = view.container.querySelector(".annotation-layer");
    expect(layer.classList.contains("drawing")).toBe(false);

    // Existing annotation can still be opened for reading, without reply or delete buttons.
    const annotBtn = await view.findByTitle("Salt okunur açıklama");
    await fireEvent.click(annotBtn);
    expect(view.getByText("Salt okunur açıklama")).toBeTruthy();
    expect(view.queryByLabelText("Yanıt metni")).toBeNull();
    expect(view.queryByRole("button", { name: "Açıklamayı sil" })).toBeNull();
  });
});
