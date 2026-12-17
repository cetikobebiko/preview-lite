import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";

vi.mock("../services/backend/viewer.js", () => ({
  renderThumbnail: vi.fn(() => new Promise(() => {})),
  cancelRenderRequest: vi.fn(),
}));

import PageBoxPreview from "./PageBoxPreview.svelte";

afterEach(() => cleanup());

describe("PageBoxPreview", () => {
  it("draws every box and the proposed box in the displayed frame", () => {
    const { container } = render(PageBoxPreview, {
      props: {
        sessionId: "s",
        boxes: { media: [-0.1, -0.1, 1.2, 1.2], crop: [0, 0, 1, 1], trim: [0.1, 0.1, 0.8, 0.8] },
        proposed: [0.2, 0.2, 0.5, 0.5],
        highlight: "trim",
      },
    });
    const trim = container.querySelector('[data-box="trim"]');
    expect(trim.getAttribute("x")).toBe("0.1");
    expect(trim.getAttribute("stroke-width")).toBe("2");
    expect(container.querySelector('[data-box="media"]').getAttribute("width")).toBe("1.2");
    expect(container.querySelector('[data-box="proposed"]').getAttribute("width")).toBe("0.5");
    expect(container.querySelector('[data-box="bleed"]')).toBeNull();
  });

  it("reports a dragged rectangle normalized to the preview only while drawing", async () => {
    const ondraw = vi.fn();
    const { rerender } = render(PageBoxPreview, { props: { sessionId: "s", drawEnabled: false, ondraw } });
    const surface = screen.getByTestId("page-box-preview");
    surface.getBoundingClientRect = () => ({ left: 100, top: 50, width: 200, height: 400, right: 300, bottom: 450 });
    await fireEvent.pointerDown(surface, { clientX: 120, clientY: 90, pointerId: 1 });
    await fireEvent.pointerUp(surface, { clientX: 220, clientY: 290, pointerId: 1 });
    expect(ondraw).not.toHaveBeenCalled();

    await rerender({ sessionId: "s", drawEnabled: true, ondraw });
    await fireEvent.pointerDown(surface, { clientX: 220, clientY: 290, pointerId: 1 });
    await fireEvent.pointerMove(surface, { clientX: 120, clientY: 90, pointerId: 1 });
    await fireEvent.pointerUp(surface, { clientX: 120, clientY: 90, pointerId: 1 });
    expect(ondraw).toHaveBeenCalledTimes(1);
    const rect = ondraw.mock.calls[0][0];
    expect(rect.x).toBeCloseTo(0.1);
    expect(rect.y).toBeCloseTo(0.1);
    expect(rect.width).toBeCloseTo(0.5);
    expect(rect.height).toBeCloseTo(0.5);
  });

  it("discards a cancelled drag and ignores non-primary pointer buttons", async () => {
    const ondraw = vi.fn();
    render(PageBoxPreview, { props: { sessionId: "s", drawEnabled: true, ondraw } });
    const surface = screen.getByTestId("page-box-preview");
    surface.getBoundingClientRect = () => ({ left: 100, top: 50, width: 200, height: 400, right: 300, bottom: 450 });

    await fireEvent.pointerDown(surface, { clientX: 120, clientY: 90, pointerId: 1, button: 2 });
    await fireEvent.pointerMove(surface, { clientX: 220, clientY: 290, pointerId: 1, button: 2 });
    await fireEvent.pointerUp(surface, { clientX: 220, clientY: 290, pointerId: 1, button: 2 });
    expect(ondraw).not.toHaveBeenCalled();

    await fireEvent.pointerDown(surface, { clientX: 120, clientY: 90, pointerId: 1, button: 0 });
    await fireEvent.pointerMove(surface, { clientX: 220, clientY: 290, pointerId: 1, button: 0 });
    await fireEvent.pointerCancel(surface, { clientX: 220, clientY: 290, pointerId: 1 });
    expect(ondraw).not.toHaveBeenCalled();
  });
});
