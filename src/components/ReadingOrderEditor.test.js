import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { getSessionReadingOrder } from "../services/backend/session.js";
import { setReadingOrder } from "../pdfState.js";
import { readingOrderState } from "../stores/readingOrderState.svelte.js";
import ReadingOrderEditor from "./ReadingOrderEditor.svelte";

vi.mock("../services/backend/session.js", () => ({ getSessionReadingOrder: vi.fn() }));
vi.mock("../pdfState.js", () => ({ setReadingOrder: vi.fn() }));
vi.mock("./FeatureNotice.svelte", () => ({ default: vi.fn() }));

const item = (id, structureType, order, previousSibling, nextSibling, depth = 0) => ({
  id, parentId: "1 0", structureType, mappedType: structureType, depth, order, previousSibling, nextSibling,
  rects: [{ x: 0.1, y: 0.1 * order, width: 0.5, height: 0.05 }], unplacedContent: false,
});
const layout = (editable = true) => ({
  schemaVersion: "reading-order-layout/1",
  editable,
  reason: editable ? null : "Yapı ağacında sorun var; düzenleme kapalı: x",
  truncated: false,
  pages: [
    { pageIndex: 0, tabs: "S", items: [item("2 0", "H1", 1, null, "3 0"), item("3 0", "P", 2, "2 0", null)] },
    { pageIndex: 1, tabs: null, items: [item("4 0", "Figure", 1, null, null)] },
  ],
});

afterEach(() => { cleanup(); vi.clearAllMocks(); readingOrderState.hide(); });

const labels = (view) => [...view.container.querySelectorAll('[role="option"]')].map((row) => row.getAttribute("aria-label"));

describe("ReadingOrderEditor (Prompt 13B)", () => {
  it("lists the current page in reading order and publishes the boxes", async () => {
    getSessionReadingOrder.mockResolvedValue(layout());
    const view = render(ReadingOrderEditor, { props: { sessionId: "s", contentGeneration: 3, currentPageIndex: 0 } });
    await waitFor(() => expect(labels(view)).toEqual(["1. H1", "2. P"]));
    expect(getSessionReadingOrder).toHaveBeenCalledWith("s", 3);
    expect(readingOrderState.itemsFor("s", 3, 0).map((entry) => entry.id)).toEqual(["2 0", "3 0"]);
    expect(readingOrderState.itemsFor("s", 4, 0)).toBeNull();
    expect(view.getByTestId("reading-order-editor").textContent).toMatch(/not a conformance claim/);
  });

  it("moves with Alt+arrow keys and buttons, then applies one edit", async () => {
    getSessionReadingOrder.mockResolvedValue(layout());
    setReadingOrder.mockResolvedValue({ contentGeneration: 4 });
    const onsessionmutation = vi.fn();
    const view = render(ReadingOrderEditor, { props: { sessionId: "s", contentGeneration: 3, currentPageIndex: 0, onsessionmutation } });
    await waitFor(() => expect(labels(view)).toHaveLength(2));
    const heading = view.container.querySelector('[data-item-id="2 0"]');
    await fireEvent.keyDown(heading, { key: "ArrowDown", altKey: true });
    expect(labels(view)).toEqual(["1. P", "2. H1"]);
    expect(readingOrderState.itemsFor("s", 3, 0).map((entry) => entry.id)).toEqual(["3 0", "2 0"]);
    expect(view.getByTestId("reading-order-pending").textContent).toMatch(/1 move/);
    await fireEvent.change(view.getByLabelText("Tab order for this page"), { target: { value: "R" } });
    await fireEvent.click(view.getByText("Apply order"));
    await waitFor(() => expect(onsessionmutation).toHaveBeenCalledWith({ contentGeneration: 4 }));
    expect(setReadingOrder).toHaveBeenCalledWith("s", 3, {
      moves: [{ parent: "1 0", first: "2 0", second: "3 0" }],
      tabs: [{ pageIndex: 0, order: "R" }],
    });
  });

  it("discards the draft and keeps the first item from moving up", async () => {
    getSessionReadingOrder.mockResolvedValue(layout());
    const view = render(ReadingOrderEditor, { props: { sessionId: "s", contentGeneration: 3, currentPageIndex: 0 } });
    await waitFor(() => expect(labels(view)).toHaveLength(2));
    expect(view.getByLabelText("Move H1 up").disabled).toBe(true);
    await fireEvent.click(view.getByLabelText("Move H1 down"));
    expect(labels(view)).toEqual(["1. P", "2. H1"]);
    await fireEvent.click(view.getByText("Discard"));
    expect(labels(view)).toEqual(["1. H1", "2. P"]);
    expect(view.getByText("Apply order").disabled).toBe(true);
  });

  it("is read-only with the reason when the structure cannot be edited", async () => {
    getSessionReadingOrder.mockResolvedValue(layout(false));
    const view = render(ReadingOrderEditor, { props: { sessionId: "s", contentGeneration: 3, currentPageIndex: 0 } });
    await waitFor(() => expect(view.getByTestId("reading-order-reason").textContent).toMatch(/düzenleme kapalı/));
    expect(view.getByLabelText("Move H1 down").disabled).toBe(true);
    expect(view.queryByText("Apply order")).toBeNull();
  });

  it("shows a refusal and keeps the draft", async () => {
    getSessionReadingOrder.mockResolvedValue(layout());
    setReadingOrder.mockRejectedValue(new Error("Yalnız bitişik kardeş öğeler yer değiştirebilir"));
    const view = render(ReadingOrderEditor, { props: { sessionId: "s", contentGeneration: 3, currentPageIndex: 0 } });
    await waitFor(() => expect(labels(view)).toHaveLength(2));
    await fireEvent.click(view.getByLabelText("Move P up"));
    await fireEvent.click(view.getByText("Apply order"));
    await waitFor(() => expect(view.getByRole("alert").textContent).toMatch(/bitişik/));
    expect(labels(view)).toEqual(["1. P", "2. H1"]);
  });
});
