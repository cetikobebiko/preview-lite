import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/svelte";

const dialogMocks = vi.hoisted(() => ({ open: vi.fn() }));
const pdfStateMocks = vi.hoisted(() => ({ startDocumentCompare: vi.fn() }));

vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);
vi.mock("../pdfState.js", () => pdfStateMocks);
vi.mock("../featureRegistry.js", async (importOriginal) => {
  const original = await importOriginal();
  return {
    ...original,
    getFeaturePresentation: (...args) => ({ ...original.getFeaturePresentation(...args), runnable: true }),
  };
});

import DocumentComparePanel from "./DocumentComparePanel.svelte";
import { createDocumentCompareState } from "../stores/documentCompareState.svelte.js";

const side = (text, pageIndex) => ({ text, textTruncated: false, pageIndex, intrinsicRotation: 0, rects: [], near: null });
const rect = (x, y) => ({ x, y, width: 0.2, height: 0.1 });

describe("DocumentComparePanel", () => {
  let compareState;

  beforeEach(() => {
    vi.clearAllMocks();
    compareState = createDocumentCompareState();
  });

  it("compares with selected mode, filters combined results, and tracks active item selection", async () => {
    dialogMocks.open.mockResolvedValue("/docs/v1.pdf");
    pdfStateMocks.startDocumentCompare.mockReturnValue({
      jobId: "job",
      cancel: vi.fn(),
      promise: Promise.resolve({
        mode: "both",
        currentIsOld: false,
        oldPageCount: 3,
        newPageCount: 3,
        totalChanges: 2,
        oldWords: 10,
        newWords: 11,
        changes: [
          { kind: "replaced", old: side("brown", 0), new: side("red", 0) },
          { kind: "inserted", old: side("", 2), new: side("today", 1) },
        ],
        visual: {
          pages: [
            {
              pageIndex: 0,
              regions: [rect(0.1, 0.2)],
              totalRegions: 1,
              sizeMismatch: false,
              currentPageSizePt: [595, 842],
              otherPageSizePt: [595, 842],
            },
          ],
          changedPages: 1,
          totalRegions: 1,
          comparedPages: 3,
          totalPairedPages: 3,
          truncatedPages: false,
          truncatedRegions: false,
          sizeMismatchPages: 0,
          extraPagesInCurrent: 0,
          extraPagesInOther: 0,
        },
      }),
    });
    const onNavigate = vi.fn();
    render(DocumentComparePanel, { props: { compareState, sessionId: "session-1", contentGeneration: 4, onNavigate } });

    const compare = screen.getByRole("button", { name: "Karşılaştır" });
    expect(compare.disabled).toBe(true);
    await fireEvent.click(screen.getByRole("button", { name: "PDF seç…" }));
    await waitFor(() => expect(screen.getByText("v1.pdf")).toBeTruthy());
    await fireEvent.click(screen.getByLabelText("Yeni sürüm (seçilen dosya eski)"));
    await fireEvent.click(screen.getByRole("button", { name: "Karşılaştır" }));

    expect(pdfStateMocks.startDocumentCompare).toHaveBeenCalledWith("session-1", 4, "/docs/v1.pdf", false, "both");
    await waitFor(() => expect(screen.getByText("2 değişiklik: 1 değişti, 1 eklendi, 0 silindi.")).toBeTruthy());
    expect(screen.getByText("1 sayfada 1 görsel fark bölgesi bulundu.")).toBeTruthy();
    expect(screen.getByText("brown")).toBeTruthy();
    expect(screen.getByText("Sayfa 2 · seçilen dosyada 3")).toBeTruthy();
    expect(screen.getByText("Görsel fark")).toBeTruthy();

    // Filter tabs appear in "both" mode and filter the list + store filter.
    await fireEvent.click(screen.getByRole("button", { name: "Görsel (1)" }));
    expect(compareState.filter).toBe("visual");
    expect(screen.queryByText("brown")).toBeNull();
    expect(screen.getByText("Görsel fark")).toBeTruthy();

    await fireEvent.click(screen.getByRole("button", { name: "Tümü (3)" }));
    expect(compareState.filter).toBe("all");

    const textButton = screen.getByText("today").closest("button");
    await fireEvent.click(textButton);
    expect(onNavigate).toHaveBeenCalledWith(1);
    expect(compareState.activeItemId).toBe("text:1");
    expect(textButton.getAttribute("aria-pressed")).toBe("true");

    const visualButton = screen.getByText("Görsel fark").closest("button");
    await fireEvent.click(visualButton);
    expect(onNavigate).toHaveBeenCalledWith(0);
    expect(compareState.activeItemId).toBe("visual:0:0");
    expect(visualButton.getAttribute("aria-pressed")).toBe("true");
    expect(textButton.getAttribute("aria-pressed")).toBe("false");
  });

  it("supports visual-only mode, size mismatch, extra pages jump, and truncation warnings", async () => {
    compareState.otherPath = "/docs/scan.pdf";
    const onNavigate = vi.fn();
    pdfStateMocks.startDocumentCompare.mockReturnValue({
      jobId: "job",
      cancel: vi.fn(),
      promise: Promise.resolve({
        mode: "visual",
        currentIsOld: true,
        oldPageCount: 205,
        newPageCount: 202,
        totalChanges: 0,
        oldWords: 0,
        newWords: 0,
        changes: [],
        visual: {
          pages: [
            {
              pageIndex: 0,
              regions: [rect(0.2, 0.2)],
              totalRegions: 3,
              sizeMismatch: true,
              currentPageSizePt: [595, 842],
              otherPageSizePt: [612, 792],
            },
            {
              pageIndex: 4,
              regions: [],
              totalRegions: 0,
              sizeMismatch: true,
              currentPageSizePt: [595, 842],
              otherPageSizePt: [842, 595],
            },
          ],
          changedPages: 2,
          totalRegions: 5050,
          comparedPages: 200,
          totalPairedPages: 202,
          truncatedPages: true,
          truncatedRegions: true,
          sizeMismatchPages: 2,
          extraPagesInCurrent: 3,
          extraPagesInOther: 1,
        },
      }),
    });

    render(DocumentComparePanel, { props: { compareState, sessionId: "session-1", contentGeneration: 1, onNavigate } });
    await fireEvent.click(screen.getByLabelText("Yalnız Görsel"));
    await fireEvent.click(screen.getByRole("button", { name: "Karşılaştır" }));

    expect(pdfStateMocks.startDocumentCompare).toHaveBeenCalledWith("session-1", 1, "/docs/scan.pdf", true, "visual");
    await waitFor(() => expect(screen.getByText("2 sayfada 5050 görsel fark bölgesi bulundu.")).toBeTruthy());
    expect(screen.queryByText("Metin farkı bulunamadı.")).toBeNull();
    expect(screen.queryByRole("group", { name: "Fark filtresi" })).toBeNull();
    expect(screen.getByText("2 sayfada sayfa boyutu uyuşmazlığı tespit edildi.")).toBeTruthy();
    expect(screen.getByText("Açık belgede eşleşmeyen 3 fazla sayfa var.")).toBeTruthy();
    expect(screen.getByText("Seçilen dosyada eşleşmeyen 1 fazla sayfa var.")).toBeTruthy();
    expect(screen.getByText(/üst sınır 200/)).toBeTruthy();
    expect(screen.getByText(/üst sınıra ulaştığı için kısaltıldı/)).toBeTruthy();
    expect(screen.getAllByText("Boyut farkı")).toHaveLength(2);
    expect(screen.getByText(/Sayfa boyutu farklı/)).toBeTruthy();

    await fireEvent.click(screen.getByRole("button", { name: "Sayfa 203'e git" }));
    expect(onNavigate).toHaveBeenCalledWith(202);
  });

  it("shows the backend's error, scanned-page hint in text mode, disables mode radios while comparing, and hides stale results", async () => {
    compareState.otherPath = "/docs/locked.pdf";
    pdfStateMocks.startDocumentCompare.mockReturnValue({
      jobId: "job",
      cancel: vi.fn(),
      promise: Promise.reject(Object.assign(new Error("Seçilen PDF parola korumalı"), { code: "SESSION_JOB_COMPARE_INPUT_PASSWORD_REQUIRED" })),
    });
    const { rerender } = render(DocumentComparePanel, { props: { compareState, sessionId: "session-1", contentGeneration: 1 } });
    await fireEvent.click(screen.getByRole("button", { name: "Karşılaştır" }));
    await waitFor(() => expect(screen.getByText("Seçilen PDF parola korumalı")).toBeTruthy());

    await fireEvent.click(screen.getByLabelText("Yalnız Metin"));
    let resolveCompare;
    pdfStateMocks.startDocumentCompare.mockReturnValue({
      jobId: "job-2",
      cancel: vi.fn(),
      promise: new Promise((resolve) => { resolveCompare = resolve; }),
    });
    await fireEvent.click(screen.getByRole("button", { name: "Karşılaştır" }));
    expect(screen.getByLabelText("Yalnız Görsel").closest("fieldset").disabled).toBe(true);

    resolveCompare({ mode: "text", currentIsOld: true, totalChanges: 0, oldWords: 3, newWords: 0, changes: [], visual: null });
    await waitFor(() => expect(screen.getByText("Metin farkı bulunamadı.")).toBeTruthy());
    expect(screen.getByText(/Yeni sürümde metin bulunamadı; belge taranmış olabilir\. Görsel farkları görmek için "Metin \+ Görsel"/)).toBeTruthy();

    await rerender({ compareState, sessionId: "session-1", contentGeneration: 2 });
    expect(screen.queryByText("Metin farkı bulunamadı.")).toBeNull();
  });
});
