import { describe, expect, it } from "vitest";
import {
  ARROW_STYLE_OPTIONS,
  STANDARD_STAMP_OPTIONS,
  createAnnotationState,
} from "./annotationState.svelte.js";

describe("annotation state", () => {
  it("owns local tool and gesture state without inferring session dirty state", () => {
    const state = createAnnotationState();
    state.activeTool = "highlight";
    state.isDrawing = true;
    expect(state.activeTool).toBe("highlight");
    expect(state.isDrawing).toBe(true);
    expect(state).not.toHaveProperty("dirty");
    expect(state).not.toHaveProperty("activeSessionId");
    expect(state).not.toHaveProperty("redactionMode");
    expect(state).not.toHaveProperty("redactionRects");
  });

  it("initializes and updates Madde 17 style fields with contract defaults", () => {
    const state = createAnnotationState();
    expect(state.fillColor).toBe("");
    expect(state.opacity).toBe(1);
    expect(state.fontSize).toBe(12);
    expect(state.stampName).toBe("Approved");
    expect(state.arrowStyle).toBe("ClosedArrow");
    expect(state.author).toBe("");

    state.fillColor = "#fef08a";
    state.opacity = 0.75;
    state.fontSize = 18;
    state.stampName = "Confidential";
    state.arrowStyle = "OpenArrow";
    state.author = "Umut";

    expect(state.fillColor).toBe("#fef08a");
    expect(state.opacity).toBe(0.75);
    expect(state.fontSize).toBe(18);
    expect(state.stampName).toBe("Confidential");
    expect(state.arrowStyle).toBe("OpenArrow");
    expect(state.author).toBe("Umut");

    expect(STANDARD_STAMP_OPTIONS.map((o) => o.value)).toEqual([
      "Approved",
      "Draft",
      "Confidential",
      "Reviewed",
      "Final",
      "NotApproved",
    ]);
    expect(ARROW_STYLE_OPTIONS.map((o) => o.value)).toEqual([
      "ClosedArrow",
      "OpenArrow",
    ]);
  });
});
