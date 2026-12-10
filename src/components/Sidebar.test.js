import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { getSessionPdfOutline } from "../services/backend/session.js";
import Sidebar from "./Sidebar.svelte";
import Thumbnail from "./Thumbnail.svelte";
import OutlineItem from "./OutlineItem.svelte";

vi.mock("../services/backend/session.js", () => ({
  getSessionPdfOutline: vi.fn(),
}));
vi.mock("./Thumbnail.svelte", () => ({
  default: vi.fn(),
}));
vi.mock("./OutlineItem.svelte", () => ({
  default: vi.fn(),
}));

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

describe("Sidebar page order", () => {
  it("lists thumbnails in display order and marks the current display page active", () => {
    const onJump = vi.fn();
    render(Sidebar, {
      props: { sessionId: "s", contentGeneration: 1, pageOrder: [2, 0, 1], currentPageIndex: 1, onJump },
    });
    const props = Thumbnail.mock.calls.map((call) => call[1]);
    expect(props.map((entry) => [entry.pageIndex, entry.pageNumber, entry.isActive])).toEqual([
      [2, 1, false],
      [0, 2, true],
      [1, 3, false],
    ]);
    props[2].onSelect();
    expect(onJump).toHaveBeenCalledWith(2);
  });

  it("captions thumbnails with the physical page's PDF label", () => {
    render(Sidebar, {
      props: { sessionId: "s", contentGeneration: 1, pageOrder: [2, 0, 1], pageLabels: ["i", "1", "2"] },
    });
    expect(Thumbnail.mock.calls.map((call) => call[1].pageLabel)).toEqual(["2", "i", "1"]);
  });

  it("routes outline page_index (physical) through the physical jump", async () => {
    getSessionPdfOutline.mockResolvedValue([{ title: "Bölüm", page_index: 2, children: [] }]);
    const onJump = vi.fn();
    const onJumpPhysical = vi.fn();
    const view = render(Sidebar, {
      props: { sessionId: "s", contentGeneration: 1, pageOrder: [2, 0, 1], onJump, onJumpPhysical },
    });
    await fireEvent.click(view.getByRole("button", { name: "İçindekiler" }));
    await waitFor(() => expect(OutlineItem).toHaveBeenCalled());
    const outlineProps = OutlineItem.mock.calls.at(-1)[1];
    outlineProps.onJump(outlineProps.node.page_index);
    expect(onJumpPhysical).toHaveBeenCalledWith(2);
    expect(onJump).not.toHaveBeenCalled();
  });
});

describe("Sidebar outline identity", () => {
  it("loads outline with sessionId and content generation", async () => {
    getSessionPdfOutline.mockResolvedValue([]);
    const view = render(Sidebar, {
      props: {
        sessionId: "outline-session",
        contentGeneration: 4,
        pageCount: 1,
      },
    });

    await fireEvent.click(view.getByRole("button", { name: "İçindekiler" }));
    await waitFor(() => {
      expect(getSessionPdfOutline).toHaveBeenCalledWith("outline-session", 4);
    });
  });

  it("ignores an outline response from the previous session", async () => {
    let resolveOld;
    getSessionPdfOutline
      .mockImplementationOnce(
        () => new Promise((resolve) => {
          resolveOld = resolve;
        }),
      )
      .mockResolvedValueOnce([]);

    const view = render(Sidebar, {
      props: {
        sessionId: "old-session",
        contentGeneration: 1,
      },
    });
    await fireEvent.click(view.getByRole("button", { name: "İçindekiler" }));
    await waitFor(() => expect(getSessionPdfOutline).toHaveBeenCalledTimes(1));

    await view.rerender({
      sessionId: "new-session",
      contentGeneration: 2,
    });
    resolveOld([{ title: "Old outline", page_index: 0, children: [] }]);
    await waitFor(() => expect(getSessionPdfOutline).toHaveBeenCalledTimes(2));
    expect(view.queryByText("Old outline")).toBeNull();
  });

  it("does not loop IPC calls when getSessionPdfOutline rejects, and retries on new generation", async () => {
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      getSessionPdfOutline.mockRejectedValueOnce(new Error("corrupt outline"));

      const view = render(Sidebar, {
        props: {
          sessionId: "broken-session",
          contentGeneration: 1,
        },
      });

      await fireEvent.click(view.getByRole("button", { name: "İçindekiler" }));
      await waitFor(() => expect(getSessionPdfOutline).toHaveBeenCalledTimes(1));

      // Wait several microtask ticks and toggle tabs to confirm no retry loop occurs for the same key.
      await new Promise((resolve) => setTimeout(resolve, 25));
      expect(getSessionPdfOutline).toHaveBeenCalledTimes(1);
      await fireEvent.click(view.getByRole("button", { name: "Sayfalar" }));
      await fireEvent.click(view.getByRole("button", { name: "İçindekiler" }));
      await new Promise((resolve) => setTimeout(resolve, 15));
      expect(getSessionPdfOutline).toHaveBeenCalledTimes(1);

      // Generation bump resets failedOutlineKey and fetches again.
      getSessionPdfOutline.mockResolvedValueOnce([{ title: "Yeni Bölüm", page_index: 0, children: [] }]);
      await view.rerender({
        sessionId: "broken-session",
        contentGeneration: 2,
      });
      await waitFor(() => expect(getSessionPdfOutline).toHaveBeenCalledTimes(2));
      await waitFor(() => expect(OutlineItem).toHaveBeenCalled());
      expect(OutlineItem.mock.calls.at(-1)[1].node.title).toBe("Yeni Bölüm");
    } finally {
      errorSpy.mockRestore();
    }
  });

  it("clears previous outlineNodes immediately when switching documents", async () => {
    getSessionPdfOutline
      .mockResolvedValueOnce([{ title: "İlk Belge", page_index: 0, children: [] }])
      .mockImplementationOnce(() => new Promise(() => {}));

    const view = render(Sidebar, {
      props: {
        sessionId: "doc-a",
        contentGeneration: 1,
      },
    });

    await fireEvent.click(view.getByRole("button", { name: "İçindekiler" }));
    await waitFor(() => expect(OutlineItem).toHaveBeenCalledTimes(1));

    await view.rerender({
      sessionId: "doc-b",
      contentGeneration: 1,
    });
    expect(view.getByText("Yükleniyor…")).toBeTruthy();
  });
});
