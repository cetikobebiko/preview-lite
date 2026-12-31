import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/svelte";
import RecentFilesList from "./RecentFilesList.svelte";

afterEach(() => cleanup());

describe("RecentFilesList", () => {
  it("renders existing and missing/unreadable entries and routes all user actions", async () => {
    const existing = { path: "/docs/rapor.pdf", fileName: "rapor.pdf", directory: "Belgeler", status: "exists" };
    const missing = { path: "/docs/eski.pdf", fileName: "eski.pdf", directory: "Arşiv", status: "missing" };
    const unreadable = { path: "/docs/gizli.pdf", fileName: "gizli.pdf", directory: "Kasa", status: "unreadable" };

    const onOpenRecentFile = vi.fn();
    const onRelocateRecentFile = vi.fn();
    const onRemoveRecentFile = vi.fn();
    const onPruneMissingRecentFiles = vi.fn();
    const onClearRecentFiles = vi.fn();
    const onRefreshRecentFiles = vi.fn();

    const view = render(RecentFilesList, {
      props: {
        recentFiles: {
          entries: [existing, missing, unreadable],
          hasMissing: true,
          missingCount: 2,
          checking: false,
          relocatingPath: null,
        },
        onOpenRecentFile,
        onRelocateRecentFile,
        onRemoveRecentFile,
        onPruneMissingRecentFiles,
        onClearRecentFiles,
        onRefreshRecentFiles,
      },
    });

    expect(view.getByText("rapor.pdf")).toBeTruthy();
    expect(view.getByText("Bulunamadı")).toBeTruthy();
    expect(view.getByText("Erişilemiyor")).toBeTruthy();

    await fireEvent.click(view.getByText("rapor.pdf"));
    expect(onOpenRecentFile).toHaveBeenCalledExactlyOnceWith(existing);

    const relocateButtons = view.getAllByRole("button", { name: "Yeniden konumlandır…" });
    expect(relocateButtons).toHaveLength(2);
    await fireEvent.click(relocateButtons[0]);
    expect(onRelocateRecentFile).toHaveBeenCalledExactlyOnceWith("/docs/eski.pdf");

    await fireEvent.click(view.getByRole("button", { name: "Listeden kaldır: eski.pdf" }));
    expect(onRemoveRecentFile).toHaveBeenCalledExactlyOnceWith("/docs/eski.pdf");

    await fireEvent.click(view.getByRole("button", { name: "Eksik olanları temizle" }));
    expect(onPruneMissingRecentFiles).toHaveBeenCalledOnce();

    await fireEvent.click(view.getByRole("button", { name: "Listeyi temizle" }));
    expect(onClearRecentFiles).toHaveBeenCalledOnce();

    await fireEvent.click(view.getByRole("button", { name: "Yenile" }));
    expect(onRefreshRecentFiles).toHaveBeenCalledOnce();
  });

  it("hides the prune-missing button when all recent files exist", () => {
    const view = render(RecentFilesList, {
      props: {
        recentFiles: {
          entries: [{ path: "/ok.pdf", fileName: "ok.pdf", directory: "Belgeler", status: "exists" }],
          hasMissing: false,
          missingCount: 0,
          checking: false,
          relocatingPath: null,
        },
      },
    });

    expect(view.queryByRole("button", { name: "Eksik olanları temizle" })).toBeNull();
    expect(view.queryByRole("button", { name: "Yeniden konumlandır…" })).toBeNull();
  });
});
