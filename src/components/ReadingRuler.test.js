import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, fireEvent, render } from "@testing-library/svelte";
import { tick } from "svelte";
import ReadingRuler from "./ReadingRuler.svelte";

const originalInnerHeight = Object.getOwnPropertyDescriptor(window, "innerHeight");

function setViewportHeight(height) {
  Object.defineProperty(window, "innerHeight", {
    configurable: true,
    writable: true,
    value: height,
  });
}

function readGeometry(container) {
  const region = container.querySelector(".ruler-container");
  const topMask = container.querySelector(".ruler-mask-top");
  const focus = container.querySelector(".ruler-focus-line");
  const bottomMask = container.querySelector(".ruler-mask-bottom");
  return {
    region,
    topMask,
    focus,
    bottomMask,
    topHeight: Number.parseFloat(topMask.style.height),
    focusTop: Number.parseFloat(focus.style.top),
    focusHeight: Number.parseFloat(focus.style.height),
    bottomTop: Number.parseFloat(bottomMask.style.top),
    bottomHeight: Number.parseFloat(bottomMask.style.height),
  };
}

beforeEach(() => {
  setViewportHeight(800);
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  if (originalInnerHeight) {
    Object.defineProperty(window, "innerHeight", originalInnerHeight);
  }
});

describe("ReadingRuler", () => {
  it("renders nothing and registers no window listeners when inactive, and cleans up on deactivation", async () => {
    const addSpy = vi.spyOn(window, "addEventListener");
    const removeSpy = vi.spyOn(window, "removeEventListener");

    const { container, rerender, unmount } = render(ReadingRuler, {
      props: { isActive: false, scale: 1.0 },
    });

    expect(container.querySelector(".ruler-container")).toBeNull();
    expect(addSpy).not.toHaveBeenCalled();

    await rerender({ isActive: true, scale: 1.0 });
    await tick();
    expect(container.querySelector(".ruler-container")).not.toBeNull();
    expect(addSpy).toHaveBeenCalledWith("mousemove", expect.any(Function), { passive: true });
    expect(addSpy).toHaveBeenCalledWith("pointermove", expect.any(Function), { passive: true });
    expect(addSpy).toHaveBeenCalledWith("resize", expect.any(Function), { passive: true });
    expect(addSpy).toHaveBeenCalledWith("keydown", expect.any(Function), true);

    await rerender({ isActive: false, scale: 1.0 });
    await tick();
    expect(container.querySelector(".ruler-container")).toBeNull();
    expect(removeSpy).toHaveBeenCalledWith("mousemove", expect.any(Function));
    expect(removeSpy).toHaveBeenCalledWith("pointermove", expect.any(Function));
    expect(removeSpy).toHaveBeenCalledWith("resize", expect.any(Function));
    expect(removeSpy).toHaveBeenCalledWith("keydown", expect.any(Function), true);

    // Re-activating after user pointer movement must not track mouseY or re-attach listeners on moves
    await rerender({ isActive: true, scale: 1.0 });
    await tick();
    await fireEvent.mouseMove(window, { clientY: 220 });
    await rerender({ isActive: false, scale: 1.0 });
    await tick();
    await rerender({ isActive: true, scale: 1.0 });
    await tick();

    addSpy.mockClear();
    removeSpy.mockClear();
    await fireEvent.mouseMove(window, { clientY: 260 });
    await fireEvent.pointerMove(window, { clientY: 310 });
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true }));
    await tick();
    expect(addSpy).not.toHaveBeenCalled();
    expect(removeSpy).not.toHaveBeenCalled();

    unmount();
  });

  it("provides non-intrusive accessibility attributes and preserves pointer-events: none", () => {
    const { container } = render(ReadingRuler, {
      props: { isActive: true },
    });

    const { region, topMask, focus, bottomMask } = readGeometry(container);
    expect(region.getAttribute("role")).toBe("region");
    expect(region.getAttribute("aria-label")).toBe("Okuma cetveli");
    expect(topMask.getAttribute("aria-hidden")).toBe("true");
    expect(focus.getAttribute("aria-hidden")).toBe("true");
    expect(bottomMask.getAttribute("aria-hidden")).toBe("true");

    const source = readFileSync(resolve(process.cwd(), "src/components/ReadingRuler.svelte"), "utf8");
    expect(source).toMatch(/\.ruler-container\s*\{[^}]*pointer-events:\s*none;/s);
    expect(source).not.toContain("export let");
    expect(source).not.toMatch(/^\s*\$:/m);
  });

  it("tracks pointer position and clamps masks within viewport bounds across move and resize", async () => {
    const { container } = render(ReadingRuler, {
      props: { isActive: true, scale: 1.0 },
    });

    // Centered on initial activation (viewport 800, band 44 -> center 400, top 378)
    let geom = readGeometry(container);
    expect(geom.focusHeight).toBe(44);
    expect(geom.focusTop).toBe(378);
    expect(geom.topHeight).toBe(378);
    expect(geom.bottomTop).toBe(422);
    expect(geom.bottomHeight).toBe(378);

    // Track normal mousemove
    await fireEvent.mouseMove(window, { clientY: 250 });
    geom = readGeometry(container);
    expect(geom.topHeight).toBe(228);
    expect(geom.focusTop).toBe(228);
    expect(geom.bottomTop).toBe(272);
    expect(geom.bottomHeight).toBe(528);

    // Clamp at top edge (negative clientY must never yield negative heights)
    await fireEvent.pointerMove(window, { clientY: -40 });
    geom = readGeometry(container);
    expect(geom.topHeight).toBe(0);
    expect(geom.focusTop).toBe(0);
    expect(geom.bottomTop).toBe(44);
    expect(geom.bottomHeight).toBe(756);

    // Clamp at bottom edge (clientY beyond window.innerHeight)
    await fireEvent.mouseMove(window, { clientY: 1200 });
    geom = readGeometry(container);
    expect(geom.topHeight).toBe(756);
    expect(geom.focusTop).toBe(756);
    expect(geom.bottomTop).toBe(800);
    expect(geom.bottomHeight).toBe(0);

    // Viewport shrinks on resize -> ruler stays clamped inside new viewport
    setViewportHeight(300);
    await fireEvent(window, new Event("resize"));
    geom = readGeometry(container);
    expect(geom.topHeight).toBe(256);
    expect(geom.focusTop).toBe(256);
    expect(geom.bottomTop).toBe(300);
    expect(geom.bottomHeight).toBe(0);

    // Extreme small viewport (< MIN_RULER_HEIGHT) still produces non-negative masks
    setViewportHeight(16);
    await fireEvent(window, new Event("resize"));
    geom = readGeometry(container);
    expect(geom.topHeight).toBeGreaterThanOrEqual(0);
    expect(geom.focusTop).toBeGreaterThanOrEqual(0);
    expect(geom.bottomHeight).toBeGreaterThanOrEqual(0);
  });

  it("scales band height with zoom and clamps to sensible min/max bounds", async () => {
    const { container, rerender } = render(ReadingRuler, {
      props: { isActive: true, scale: 1.0 },
    });
    expect(readGeometry(container).focusHeight).toBe(44);

    await rerender({ isActive: true, scale: 2.0 });
    await tick();
    expect(readGeometry(container).focusHeight).toBe(88);

    // Very small scale clamps to 24px
    await rerender({ isActive: true, scale: 0.25 });
    await tick();
    expect(readGeometry(container).focusHeight).toBe(24);

    // Very large scale clamps to 220px
    await rerender({ isActive: true, scale: 10 });
    await tick();
    expect(readGeometry(container).focusHeight).toBe(220);

    // Invalid scale values fall back cleanly to 1.0 (44px)
    await rerender({ isActive: true, scale: Number.NaN });
    await tick();
    expect(readGeometry(container).focusHeight).toBe(44);
  });

  it("supports keyboard vertical navigation, Shift coarse steps, height adjustment, and Escape close", async () => {
    const onclose = vi.fn();
    const bubbleKeyDown = vi.fn();
    window.addEventListener("keydown", bubbleKeyDown);

    try {
      const { container } = render(ReadingRuler, {
        props: { isActive: true, scale: 1.0, onclose },
      });

      // Start centered at 400 (top 378)
      expect(readGeometry(container).focusTop).toBe(378);

      // ArrowDown moves by +12 and prevents default before bubble listeners (e.g. keyboardController)
      const downEvent = new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true });
      window.dispatchEvent(downEvent);
      await tick();
      expect(downEvent.defaultPrevented).toBe(true);
      expect(bubbleKeyDown.mock.calls.at(-1)[0].defaultPrevented).toBe(true);
      expect(readGeometry(container).focusTop).toBe(390);

      // Shift+ArrowUp moves by -48
      const coarseUp = new KeyboardEvent("keydown", { key: "ArrowUp", shiftKey: true, bubbles: true, cancelable: true });
      window.dispatchEvent(coarseUp);
      await tick();
      expect(coarseUp.defaultPrevented).toBe(true);
      expect(readGeometry(container).focusTop).toBe(342);

      // ']' and '+' grow band height by 8px each; '[' and '-' shrink by 8px each
      const growEvent = new KeyboardEvent("keydown", { key: "]", bubbles: true, cancelable: true });
      window.dispatchEvent(growEvent);
      await tick();
      expect(growEvent.defaultPrevented).toBe(true);
      expect(readGeometry(container).focusHeight).toBe(52);

      window.dispatchEvent(new KeyboardEvent("keydown", { key: "+", bubbles: true, cancelable: true }));
      await tick();
      expect(readGeometry(container).focusHeight).toBe(60);

      window.dispatchEvent(new KeyboardEvent("keydown", { key: "[", bubbles: true, cancelable: true }));
      await tick();
      expect(readGeometry(container).focusHeight).toBe(52);

      window.dispatchEvent(new KeyboardEvent("keydown", { key: "-", bubbles: true, cancelable: true }));
      await tick();
      expect(readGeometry(container).focusHeight).toBe(44);

      // Shrink down to min (24px) — no dead offset accumulation past floor
      for (let i = 0; i < 10; i += 1) {
        window.dispatchEvent(new KeyboardEvent("keydown", { key: "[", bubbles: true, cancelable: true }));
      }
      await tick();
      expect(readGeometry(container).focusHeight).toBe(24);
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "]", bubbles: true, cancelable: true }));
      await tick();
      expect(readGeometry(container).focusHeight).toBe(32);

      // Escape invokes onclose
      const escEvent = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
      window.dispatchEvent(escEvent);
      await tick();
      expect(escEvent.defaultPrevented).toBe(true);
      expect(onclose).toHaveBeenCalledTimes(1);
    } finally {
      window.removeEventListener("keydown", bubbleKeyDown);
    }
  });

  it("ignores keystrokes when focus is inside inputs/textareas/selects/contentEditable, modifiers are pressed, or a dialog is open", async () => {
    const onclose = vi.fn();
    const { container } = render(ReadingRuler, {
      props: { isActive: true, scale: 1.0, onclose },
    });
    const initialTop = readGeometry(container).focusTop;
    const initialHeight = readGeometry(container).focusHeight;

    // Modifier combos (e.g., Cmd+= / Ctrl+- zoom) must pass through untouched
    for (const init of [
      { key: "=", metaKey: true },
      { key: "-", ctrlKey: true },
      { key: "ArrowDown", altKey: true },
    ]) {
      const event = new KeyboardEvent("keydown", { ...init, bubbles: true, cancelable: true });
      window.dispatchEvent(event);
      expect(event.defaultPrevented).toBe(false);
    }
    await tick();
    expect(readGeometry(container).focusTop).toBe(initialTop);
    expect(readGeometry(container).focusHeight).toBe(initialHeight);

    // Editable elements: input, textarea, select, contentEditable
    const controls = [
      document.createElement("input"),
      document.createElement("textarea"),
      document.createElement("select"),
      Object.assign(document.createElement("div"), { contentEditable: "true" }),
    ];
    // jsdom does not always populate isContentEditable from contentEditable string
    Object.defineProperty(controls[3], "isContentEditable", { value: true });

    for (const control of controls) {
      document.body.appendChild(control);
      control.focus();
      for (const key of ["ArrowDown", "]", "[", "Escape"]) {
        const event = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true });
        control.dispatchEvent(event);
        expect(event.defaultPrevented).toBe(false);
      }
      control.remove();
    }
    await tick();
    expect(onclose).not.toHaveBeenCalled();
    expect(readGeometry(container).focusTop).toBe(initialTop);
    expect(readGeometry(container).focusHeight).toBe(initialHeight);

    // Open modal dialog blocks ReadingRuler Escape / Arrow keys so modal keeps priority
    const dialog = document.createElement("div");
    dialog.setAttribute("role", "dialog");
    document.body.appendChild(dialog);
    try {
      const escInDialog = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
      window.dispatchEvent(escInDialog);
      expect(escInDialog.defaultPrevented).toBe(false);
      expect(onclose).not.toHaveBeenCalled();

      const arrowInDialog = new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true, cancelable: true });
      window.dispatchEvent(arrowInDialog);
      expect(arrowInDialog.defaultPrevented).toBe(false);
      await tick();
      expect(readGeometry(container).focusTop).toBe(initialTop);
    } finally {
      dialog.remove();
    }

    // Already-defaultPrevented events are ignored
    const prevented = new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });
    prevented.preventDefault();
    window.dispatchEvent(prevented);
    expect(onclose).not.toHaveBeenCalled();
  });
});
