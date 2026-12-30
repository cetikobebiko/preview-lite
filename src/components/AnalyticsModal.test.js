import { afterEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import AnalyticsModal from "./AnalyticsModal.svelte";

afterEach(() => {
  cleanup();
});

describe("AnalyticsModal", () => {
  it("contains no {@html} and renders nothing while closed", () => {
    const source = readFileSync(resolve(process.cwd(), "src/components/AnalyticsModal.svelte"), "utf8");
    expect(source).not.toContain("@html");

    render(AnalyticsModal, { props: { isOpen: false, fileName: "rapor.pdf" } });
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows session time, persisted total, accurate average per visited page, progress, and active status", () => {
    render(AnalyticsModal, {
      props: {
        isOpen: true,
        fileName: "rapor.pdf",
        totalPages: 100,
        currentPage: 50,
        scale: 1.25,
        analytics: {
          documentPath: "/docs/rapor.pdf",
          sessionSeconds: 75,
          totalSeconds: 3665,
          sessionCount: 4,
          visitedPageCount: 2,
          sessionVisitedPageCount: 1,
          status: "active",
          pauseReason: "none",
          lastReadAt: "2026-12-30T10:00:00.000Z",
          isPersisted: true,
        },
      },
    });

    expect(screen.getByTestId("analytics-tracking-status").textContent).toContain("Aktif takip");
    expect(screen.getByTestId("analytics-persistence-status").textContent).toContain("Kayıtlı");
    expect(screen.getByTestId("analytics-progress-percent").textContent).toBe("50%");
    expect(screen.getByTestId("analytics-page-progress").textContent.trim()).toBe("Sayfa 50 / 100");
    expect(screen.getByTestId("analytics-session-time").textContent).toBe("1 dk 15 sn");
    expect(screen.getByTestId("analytics-total-time").textContent).toBe("1 sa 1 dk 5 sn");
    expect(screen.getByTestId("analytics-visited-pages").textContent.trim()).toBe("2 / 100");
    // 3665 / 2 = 1833s -> 30 dk 33 sn (NOT 3665 / 50!).
    expect(screen.getByTestId("analytics-avg-time").textContent).toBe("30 dk 33 sn");
    expect(screen.getByTestId("analytics-session-count").textContent).toBe("4");
    expect(screen.getByTestId("analytics-zoom").textContent).toBe("%125");
  });

  it.each([
    ["idle", "Duraklatıldı (boşta)"],
    ["hidden", "Duraklatıldı (arka plan)"],
    ["unfocused", "Duraklatıldı (pencere odaksız)"],
    ["no_document", "Belge açık değil"],
  ])("shows paused tracking status for reason %s", (pauseReason, expectedLabel) => {
    render(AnalyticsModal, {
      props: {
        isOpen: true,
        fileName: "rapor.pdf",
        totalPages: 10,
        currentPage: 1,
        analytics: {
          sessionSeconds: 0,
          totalSeconds: 0,
          sessionCount: 0,
          visitedPageCount: 0,
          status: "paused",
          pauseReason,
          isPersisted: false,
        },
      },
    });

    expect(screen.getByTestId("analytics-tracking-status").textContent).toContain(expectedLabel);
    expect(screen.getByTestId("analytics-persistence-status").textContent).toContain("Henüz kayıt yok");
    expect(screen.getByTestId("analytics-avg-time").textContent).toBe("—");
  });

  it("shows honest unpersisted status when analytics.isPersisted is false even with active seconds", () => {
    render(AnalyticsModal, {
      props: {
        isOpen: true,
        fileName: "rapor.pdf",
        totalPages: 10,
        currentPage: 1,
        analytics: {
          sessionSeconds: 12,
          totalSeconds: 12,
          sessionCount: 1,
          visitedPageCount: 1,
          status: "active",
          pauseReason: "none",
          isPersisted: false,
        },
      },
    });

    expect(screen.getByTestId("analytics-persistence-status").textContent).toContain("Kaydedilmedi");
    expect(screen.getByTestId("analytics-persistence-status").textContent).not.toContain("Kayıtlı");
  });

  it("requires explicit inline confirmation before resetting active document statistics", async () => {
    const onreset = vi.fn(async () => {});
    const onclose = vi.fn();
    render(AnalyticsModal, {
      props: {
        isOpen: true,
        fileName: "rapor.pdf",
        totalPages: 10,
        currentPage: 3,
        analytics: {
          sessionSeconds: 30,
          totalSeconds: 90,
          sessionCount: 2,
          visitedPageCount: 3,
          status: "active",
          pauseReason: "none",
          isPersisted: true,
        },
        onreset,
        onclose,
      },
    });

    const resetTrigger = screen.getByRole("button", { name: "İstatistikleri Sıfırla" });
    expect(resetTrigger.disabled).toBe(false);

    // Step 1: clicking opens inline confirmation, does not reset yet.
    await fireEvent.click(resetTrigger);
    expect(onreset).not.toHaveBeenCalled();
    expect(screen.getByTestId("analytics-reset-confirm")).toBeTruthy();

    // Cancel dismisses confirmation without resetting.
    await fireEvent.click(screen.getByRole("button", { name: "Vazgeç" }));
    expect(onreset).not.toHaveBeenCalled();
    expect(screen.queryByTestId("analytics-reset-confirm")).toBeNull();

    // Confirm executes onreset.
    await fireEvent.click(screen.getByRole("button", { name: "İstatistikleri Sıfırla" }));
    await fireEvent.click(screen.getByRole("button", { name: "Evet, Sıfırla" }));
    expect(onreset).toHaveBeenCalledOnce();

    // Close button invokes onclose.
    await fireEvent.click(screen.getByRole("button", { name: "Kapat" }));
    expect(onclose).toHaveBeenCalledOnce();
  });

  it("disables reset button when there are no recorded statistics", () => {
    render(AnalyticsModal, {
      props: {
        isOpen: true,
        fileName: "bos.pdf",
        totalPages: 5,
        currentPage: 1,
        analytics: {
          sessionSeconds: 0,
          totalSeconds: 0,
          sessionCount: 0,
          visitedPageCount: 0,
          status: "paused",
          pauseReason: "idle",
          isPersisted: false,
        },
        onreset: vi.fn(),
      },
    });

    expect(screen.getByRole("button", { name: "İstatistikleri Sıfırla" }).disabled).toBe(true);
  });
});
