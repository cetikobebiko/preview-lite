import { describe, expect, it, vi } from "vitest";
import { createAnnotationCanvasController } from "./annotationCanvasController.js";

function setup(tool = "pen", { pageOrder = [0, 1, 2], currentPageIndex = 2 } = {}) {
  const annotation = {
    activeTool: tool, isDrawing: false, startPos: null, currentPoints: [], currentAnnoItem: null,
    annotationsMap: {}, strokeColor: "#fff", strokeSize: 2,
  };
  const viewer = { currentPageIndex, pageOrder, isBookMode: false };
  const canvas = { width: 400, height: 200, getBoundingClientRect: () => ({ left: 10, top: 20, width: 200, height: 100 }) };
  const render = vi.fn();
  const controller = createAnnotationCanvasController({
    annotation, viewer, getCanvases: () => ({ left: canvas, right: null }), promptText: vi.fn(async () => "Not"), render,
  });
  const event = (x, y) => ({ target: canvas, clientX: x, clientY: y });
  return { annotation, viewer, controller, render, event };
}

describe("annotationCanvasController", () => {
  it("keeps the in-progress pen annotation in the store and commits it on pointer up", async () => {
    const { annotation, controller, render, event } = setup();
    await controller.handleMouseDown(event(20, 30));
    controller.handleMouseMove(event(30, 40));
    controller.handleMouseUp();
    expect(annotation.annotationsMap[2]).toEqual([expect.objectContaining({ tool_type: "pen", points: [{ x: 20, y: 20 }, { x: 40, y: 40 }] })]);
    expect(annotation.currentAnnoItem).toBeNull();
    expect(render).toHaveBeenCalledTimes(2);
  });

  it("uses the text prompt as an async boundary without a second annotation state copy", async () => {
    const { annotation, controller, event } = setup("text");
    await controller.handleMouseDown(event(20, 30));
    expect(annotation.annotationsMap[2]).toEqual([expect.objectContaining({ tool_type: "text", text: "Not" })]);
    expect(annotation.isDrawing).toBe(false);
  });

  it("keys drawings and their page_index by physical page, not display position", async () => {
    const { annotation, controller, event } = setup("pen", { pageOrder: [2, 0, 1], currentPageIndex: 0 });
    await controller.handleMouseDown(event(20, 30));
    controller.handleMouseMove(event(30, 40));
    controller.handleMouseUp();
    expect(Object.keys(annotation.annotationsMap)).toEqual(["2"]);
    expect(annotation.annotationsMap[2][0].page_index).toBe(2);
  });

  it("does not start a drawing when the current page has no valid physical index", async () => {
    const { annotation, controller, event } = setup("pen", { pageOrder: [], currentPageIndex: 0 });
    await controller.handleMouseDown(event(20, 30));
    controller.handleMouseUp();
    expect(annotation.isDrawing).toBe(false);
    expect(annotation.annotationsMap).toEqual({});
  });

  it("maps MarkupToolbar tool IDs (ink, highlight, square) to canvas renderer tool types", async () => {
    const ink = setup("ink");
    await ink.controller.handleMouseDown(ink.event(20, 30));
    ink.controller.handleMouseMove(ink.event(30, 40));
    ink.controller.handleMouseUp();
    expect(ink.annotation.annotationsMap[2][0].tool_type).toBe("pen");

    const hl = setup("highlight");
    await hl.controller.handleMouseDown(hl.event(20, 30));
    hl.controller.handleMouseMove(hl.event(30, 40));
    hl.controller.handleMouseUp();
    expect(hl.annotation.annotationsMap[2][0].tool_type).toBe("highlighter");

    const sq = setup("square");
    await sq.controller.handleMouseDown(sq.event(20, 30));
    sq.controller.handleMouseMove(sq.event(40, 50));
    sq.controller.handleMouseUp();
    expect(sq.annotation.annotationsMap[2][0]).toMatchObject({ tool_type: "rectangle", w: 40, h: 40 });
  });

  it("ignores unsupported PDF-only tools without starting drawing or firing render on mousemove", async () => {
    for (const tool of ["underline", "strikeout", "squiggly", "circle", "form-text"]) {
      const { annotation, controller, render, event } = setup(tool);
      await controller.handleMouseDown(event(20, 30));
      controller.handleMouseMove(event(40, 50));
      controller.handleMouseUp();
      expect(annotation.isDrawing).toBe(false);
      expect(render).not.toHaveBeenCalled();
      expect(annotation.annotationsMap).toEqual({});
    }
  });
});
