import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/svelte";
import { readingOrderState } from "../stores/readingOrderState.svelte.js";
import ReadingOrderLayer from "./ReadingOrderLayer.svelte";

afterEach(() => { cleanup(); readingOrderState.hide(); });

const items = [
  { id: "2 0", parentId: "1 0", structureType: "H1", mappedType: "H1", depth: 0, order: 1, rects: [{ x: 0.1, y: 0.2, width: 0.5, height: 0.1 }] },
  { id: "3 0", parentId: "1 0", structureType: "P", mappedType: "P", depth: 0, order: 2, rects: [{ x: 0.1, y: 0.4, width: 0.8, height: 0.2 }, { x: 0.1, y: 0.7, width: 0.3, height: 0.1 }] },
];

describe("ReadingOrderLayer (Prompt 13B)", () => {
  it("draws numbered boxes only for the active session, generation and page", async () => {
    const view = render(ReadingOrderLayer, { props: { sessionId: "s", contentGeneration: 2, pageIndex: 0 } });
    expect(view.queryByTestId("reading-order-layer")).toBeNull();
    readingOrderState.show("s", 2, { 0: items });
    await Promise.resolve();
    const boxes = view.container.querySelectorAll(".reading-order-box");
    expect(boxes).toHaveLength(3);
    expect([...view.container.querySelectorAll(".reading-order-number")].map((n) => n.textContent)).toEqual(["1", "2"]);
    expect(boxes[0].getAttribute("style")).toContain("left: 10%");
    expect(boxes[0].getAttribute("style")).toContain("top: 20%");
    await fireEvent.click(boxes[2]);
    expect(readingOrderState.selectedId).toBe("3 0");

    readingOrderState.show("s", 3, { 0: items });
    await Promise.resolve();
    expect(view.queryByTestId("reading-order-layer")).toBeNull();
  });
});
