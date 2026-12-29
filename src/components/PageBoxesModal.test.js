import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";

const sessionMocks = vi.hoisted(() => ({ getSessionPageBoxes: vi.fn() }));
const stateMocks = vi.hoisted(() => ({ setPageBoxes: vi.fn() }));

vi.mock("../services/backend/session.js", () => sessionMocks);
vi.mock("../pdfState.js", () => stateMocks);
vi.mock("../services/backend/viewer.js", () => ({
  renderThumbnail: vi.fn(() => new Promise(() => {})),
  cancelRenderRequest: vi.fn(),
}));

import PageBoxesModal from "./PageBoxesModal.svelte";

const box = (rect, source, normalized) => ({ rect, source, normalized });
const page = {
  pageIndex: 0,
  rotationDegrees: 0,
  userUnit: 1,
  displaySize: [572, 752],
  media: box([0, 0, 612, 792], "inherited", [-20 / 572, -20 / 752, 612 / 572, 792 / 752]),
  crop: box([20, 20, 592, 772], "inherited", [0, 0, 1, 1]),
  bleed: box([20, 20, 592, 772], "default", [0, 0, 1, 1]),
  trim: box([20, 20, 592, 772], "default", [0, 0, 1, 1]),
  art: box([20, 20, 592, 772], "default", [0, 0, 1, 1]),
};
const layout = (overrides = {}) => ({ pageCount: 3, editable: true, reason: null, pages: [page], plan: null, ...overrides });
const acceptedPlan = {
  accepted: true,
  errors: [],
  pages: [{
    pageIndex: 0,
    changed: true,
    crop: box([30, 20, 592, 772], "page", [10 / 572, 0, 562 / 572, 1]),
    bleed: page.bleed,
    trim: page.trim,
    art: page.art,
    warnings: ["TrimBox, BleedBox'ın dışına taşıyor"],
  }],
};

function respond({ plan = acceptedPlan, base = layout() } = {}) {
  sessionMocks.getSessionPageBoxes.mockImplementation(async (_session, _generation, request) =>
    request.edit ? { ...base, plan } : base);
}

const lastPlanRequest = () => sessionMocks.getSessionPageBoxes.mock.calls.filter(([, , request]) => request.edit).at(-1)?.[2];

describe("PageBoxesModal", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    sessionMocks.getSessionPageBoxes.mockReset();
    stateMocks.setPageBoxes.mockReset();
  });

  afterEach(() => {
    cleanup();
    Element.prototype.animate = originalAnimate;
  });

  it("shows the current boxes with their sources and starts margins from the edited box", async () => {
    respond();
    render(PageBoxesModal, { props: { sessionId: "s", contentGeneration: 1, pageCount: 3, currentPageIndex: 0 } });
    expect(await screen.findByText("0, 0 – 612, 792 (612 × 792 pt)")).toBeTruthy();
    expect(screen.getAllByText("kalıtılan").length).toBe(2);
    expect(screen.getAllByText("varsayılan").length).toBe(3);
    await waitFor(() => expect(document.getElementById("box-margin-top").value).toBe("0"));
    expect(sessionMocks.getSessionPageBoxes).toHaveBeenCalledWith("s", 1, { pages: [0] });
  });

  it("plans the edit without applying it, then applies it as one mutation", async () => {
    respond();
    const onsaved = vi.fn();
    const onclose = vi.fn();
    stateMocks.setPageBoxes.mockResolvedValue({ contentGeneration: 2 });
    render(PageBoxesModal, { props: { sessionId: "s", contentGeneration: 1, pageCount: 3, currentPageIndex: 0, onsaved, onclose } });
    await waitFor(() => expect(document.getElementById("box-margin-left").value).toBe("0"));
    await fireEvent.input(document.getElementById("box-margin-left"), { target: { value: "10" } });
    await waitFor(() => expect(lastPlanRequest()?.edit.changes[0].spec.left).toBe(10));
    expect(lastPlanRequest()).toEqual({
      pages: [0],
      edit: { pages: [0], changes: [{ box: "crop", spec: { kind: "margins", top: 0, right: 0, bottom: 0, left: 10 } }] },
    });
    expect(await screen.findByText("Sayfa 1: TrimBox, BleedBox'ın dışına taşıyor")).toBeTruthy();
    const apply = screen.getByRole("button", { name: "Uygula" });
    await waitFor(() => expect(apply.disabled).toBe(false));
    expect(stateMocks.setPageBoxes).not.toHaveBeenCalled();
    await fireEvent.click(apply);
    await waitFor(() => expect(stateMocks.setPageBoxes).toHaveBeenCalledTimes(1));
    expect(stateMocks.setPageBoxes).toHaveBeenCalledWith("s", 1, lastPlanRequest().edit);
    expect(onsaved).toHaveBeenCalledWith({ contentGeneration: 2 });
    expect(onclose).toHaveBeenCalled();
  });

  it("shows why a plan is refused and keeps Apply disabled", async () => {
    respond({ plan: { accepted: false, errors: ["Sayfa 1: CropBox MediaBox'ın dışına taşıyor"], pages: [] } });
    render(PageBoxesModal, { props: { sessionId: "s", contentGeneration: 1, pageCount: 3, currentPageIndex: 0 } });
    await waitFor(() => expect(document.getElementById("box-margin-top").value).toBe("0"));
    await fireEvent.input(document.getElementById("box-margin-top"), { target: { value: "-40" } });
    expect(await screen.findByText("Sayfa 1: CropBox MediaBox'ın dışına taşıyor")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Uygula" }).disabled).toBe(true);
  });

  it("sends content bounds and clear edits for the chosen pages and box", async () => {
    respond();
    render(PageBoxesModal, { props: { sessionId: "s", contentGeneration: 1, pageCount: 3, pageOrder: [0, 1, 2], currentPageIndex: 0 } });
    await screen.findByText("0, 0 – 612, 792 (612 × 792 pt)");
    await fireEvent.click(screen.getByRole("button", { name: "ArtBox" }));
    await fireEvent.click(screen.getByRole("button", { name: "Boşluğu kırp" }));
    await fireEvent.click(screen.getByLabelText("Tümü"));
    await waitFor(() => expect(lastPlanRequest()?.edit).toEqual({
      pages: [0, 1, 2],
      changes: [{ box: "art", spec: { kind: "contentBounds", margin: 0 } }],
    }));
    await fireEvent.click(screen.getByRole("button", { name: "TrimBox" }));
    await fireEvent.click(screen.getByRole("button", { name: "Kalıtılana dön" }));
    await waitFor(() => expect(lastPlanRequest()?.edit.changes).toEqual([{ box: "trim", spec: { kind: "clear" } }]));
  });

  it("does not plan or apply on a document that cannot be edited", async () => {
    respond({ base: layout({ editable: false, reason: "Şifreli PDF'lerde sayfa kutusu düzenleme desteklenmiyor" }) });
    render(PageBoxesModal, { props: { sessionId: "s", contentGeneration: 1, pageCount: 3, currentPageIndex: 0 } });
    expect(await screen.findByText("Şifreli PDF'lerde sayfa kutusu düzenleme desteklenmiyor")).toBeTruthy();
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(lastPlanRequest()).toBeUndefined();
    expect(screen.getByRole("button", { name: "Uygula" }).disabled).toBe(true);
  });

  it("shows granular permission reason and disables planning when editable=false is passed by host", async () => {
    respond({ base: layout({ editable: true }) });
    const reason = "Bu belgenin güvenlik izinleri belge içeriğini değiştirmeye izin vermiyor.";
    render(PageBoxesModal, {
      props: {
        sessionId: "s",
        contentGeneration: 1,
        pageCount: 3,
        currentPageIndex: 0,
        editable: false,
        readOnlyMessage: reason,
      },
    });
    expect(await screen.findByText(reason)).toBeTruthy();
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(lastPlanRequest()).toBeUndefined();
    expect(screen.getByRole("button", { name: "Uygula" }).disabled).toBe(true);
  });

  it("shows load errors without scheduling a plan request", async () => {
    sessionMocks.getSessionPageBoxes.mockRejectedValueOnce(new Error("worker unavailable"));
    render(PageBoxesModal, { props: { sessionId: "s", contentGeneration: 1, pageCount: 3, currentPageIndex: 0 } });
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByRole("alert").textContent).toContain("worker unavailable");
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(lastPlanRequest()).toBeUndefined();
    expect(screen.getByRole("button", { name: "Uygula" }).disabled).toBe(true);
  });

  it("drops stale layout responses when contentGeneration changes", async () => {
    let resolveFirst;
    const secondPage = { ...page, media: box([0, 0, 300, 400], "page", [0, 0, 1, 1]) };
    sessionMocks.getSessionPageBoxes
      .mockImplementationOnce(() => new Promise((resolve) => { resolveFirst = resolve; }))
      .mockResolvedValueOnce(layout({ pages: [secondPage] }));
    const { rerender } = render(PageBoxesModal, { props: { sessionId: "s", contentGeneration: 1, pageCount: 3, currentPageIndex: 0 } });
    await rerender({ sessionId: "s", contentGeneration: 2, pageCount: 3, currentPageIndex: 0 });
    expect(await screen.findByText("0, 0 – 300, 400 (300 × 400 pt)")).toBeTruthy();
    resolveFirst(layout());
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(screen.queryByText("0, 0 – 612, 792 (612 × 792 pt)")).toBeNull();
    expect(screen.getByText("0, 0 – 300, 400 (300 × 400 pt)")).toBeTruthy();
  });
});
