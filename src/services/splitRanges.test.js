import { describe, expect, it } from "vitest";
import {
  MAX_SPLIT_MAX_BYTES,
  MIN_SPLIT_MAX_BYTES,
  bookmarkRangesText,
  everyNPagesRangesText,
  formatByteSize,
  formatSplitBySizeSummary,
  parseSplitMaxBytes,
} from "./splitRanges.js";

describe("split ranges", () => {
  it("splits every N pages, leaving the remainder last", () => {
    expect(everyNPagesRangesText(7, 3)).toBe("1-3, 4-6, 7");
    expect(everyNPagesRangesText(4, 1)).toBe("1, 2, 3, 4");
    expect(everyNPagesRangesText(2, 5)).toBe("1-2");
    expect(everyNPagesRangesText(5, 0)).toBe("");
  });

  it("splits at top-level bookmarks, keeping front matter and ignoring bad targets", () => {
    const outline = [{ page_index: 4 }, { page_index: 2 }, { page_index: 2 }, { page_index: 99 }, { page_index: -1 }];
    expect(bookmarkRangesText(outline, 8)).toBe("1-2, 3-4, 5-8");
    expect(bookmarkRangesText([{ page_index: 0 }, { page_index: 3 }], 4)).toBe("1-3, 4");
    expect(bookmarkRangesText([], 4)).toBe("");
  });

  it("maps bookmark pages through the display order", () => {
    // Physical page 0 is shown third.
    expect(bookmarkRangesText([{ page_index: 0 }], 3, [1, 2, 0])).toBe("1-2, 3");
  });
});

describe("parseSplitMaxBytes", () => {
  it("parses valid MB and KB inputs, including decimals and exact bounds", () => {
    expect(parseSplitMaxBytes("10", "MB")).toEqual({ ok: true, maxBytes: 10 * 1024 * 1024 });
    expect(parseSplitMaxBytes("2.5", "MB")).toEqual({ ok: true, maxBytes: 2_621_440 });
    expect(parseSplitMaxBytes("2,5", "MB")).toEqual({ ok: true, maxBytes: 2_621_440 });
    expect(parseSplitMaxBytes(1.5, "MB")).toEqual({ ok: true, maxBytes: 1_572_864 });
    expect(parseSplitMaxBytes("10", "KB")).toEqual({ ok: true, maxBytes: MIN_SPLIT_MAX_BYTES });
    expect(parseSplitMaxBytes("500", "kb")).toEqual({ ok: true, maxBytes: 500 * 1024 });
    expect(parseSplitMaxBytes("2048", "MB")).toEqual({ ok: true, maxBytes: MAX_SPLIT_MAX_BYTES });
    expect(parseSplitMaxBytes("2097152", "KB")).toEqual({ ok: true, maxBytes: MAX_SPLIT_MAX_BYTES });
  });

  it.each([
    ["", "MB", "Hedef dosya boyutunu girin."],
    ["   ", "MB", "Hedef dosya boyutunu girin."],
    ["abc", "MB", "geçerli bir sayı"],
    ["2.5MB", "MB", "geçerli bir sayı"],
    ["1e5", "MB", "geçerli bir sayı"],
    ["0", "MB", "0'dan büyük"],
    ["-5", "MB", "0'dan büyük"],
    [0, "KB", "0'dan büyük"],
    [Number.NaN, "MB", "0'dan büyük"],
    [Number.POSITIVE_INFINITY, "MB", "0'dan büyük"],
    ["9", "KB", "en az 10 KB"],
    ["9.99", "KB", "en az 10 KB"],
    ["0.005", "MB", "en az 10 KB"],
    ["2048.1", "MB", "en fazla 2048 MB"],
    ["2049", "MB", "en fazla 2048 MB"],
    ["2097153", "KB", "en fazla 2048 MB"],
    ["10", "GB", "Geçersiz boyut birimi"],
  ])("rejects (%j, %j) with %j", (value, unit, expectedError) => {
    const result = parseSplitMaxBytes(value, unit);
    expect(result.ok).toBe(false);
    expect(result.error).toContain(expectedError);
  });
});

describe("formatByteSize", () => {
  it("formats byte counts into B, KB, and MB", () => {
    expect(formatByteSize(0)).toBe("0 B");
    expect(formatByteSize(-10)).toBe("0 B");
    expect(formatByteSize(512)).toBe("512 B");
    expect(formatByteSize(10 * 1024)).toBe("10 KB");
    expect(formatByteSize(1536)).toBe("1.5 KB");
    expect(formatByteSize(500 * 1024)).toBe("500 KB");
    expect(formatByteSize(1024 * 1024)).toBe("1 MB");
    expect(formatByteSize(2.5 * 1024 * 1024)).toBe("2.5 MB");
    expect(formatByteSize(10 * 1024 * 1024)).toBe("10 MB");
    expect(formatByteSize(150.5 * 1024 * 1024)).toBe("150.5 MB");
  });
});

describe("formatSplitBySizeSummary", () => {
  it("summarizes a normal multi-part split", () => {
    const summary = formatSplitBySizeSummary(
      {
        outputs: ["/out/doc_sayfa_1-3.pdf", "/out/doc_sayfa_4-5.pdf"],
        parts: [
          { startPage: 0, endPage: 2, byteSize: 400_000, exceedsLimit: false, outputPath: "/out/doc_sayfa_1-3.pdf" },
          { startPage: 3, endPage: 4, byteSize: 300_000, exceedsLimit: false, outputPath: "/out/doc_sayfa_4-5.pdf" },
        ],
        signaturesInvalidated: false,
      },
      5 * 1024 * 1024,
    );
    expect(summary).toBe("PDF 2 parçaya bölündü ve klasöre kaydedildi.");
  });

  it("lists 1-based page numbers for single and multiple oversized pages", () => {
    const single = formatSplitBySizeSummary(
      {
        outputs: ["/out/p1.pdf", "/out/p2.pdf"],
        parts: [
          { startPage: 0, endPage: 0, byteSize: 100_000, exceedsLimit: false, outputPath: "/out/p1.pdf" },
          { startPage: 1, endPage: 1, byteSize: 6_000_000, exceedsLimit: true, outputPath: "/out/p2.pdf" },
        ],
        signaturesInvalidated: false,
      },
      5 * 1024 * 1024,
    );
    expect(single).toBe("PDF 2 parçaya bölündü ve klasöre kaydedildi. Hedef boyutu (5 MB) tek başına aşan sayfa: 2.");

    const multiple = formatSplitBySizeSummary(
      {
        outputs: ["/out/p1.pdf", "/out/p2.pdf", "/out/p3.pdf"],
        parts: [
          { startPage: 0, endPage: 0, byteSize: 6_000_000, exceedsLimit: true, outputPath: "/out/p1.pdf" },
          { startPage: 1, endPage: 2, byteSize: 300_000, exceedsLimit: false, outputPath: "/out/p2.pdf" },
          { startPage: 3, endPage: 3, byteSize: 7_000_000, exceedsLimit: true, outputPath: "/out/p3.pdf" },
        ],
        signaturesInvalidated: false,
      },
      5 * 1024 * 1024,
    );
    expect(multiple).toBe("PDF 3 parçaya bölündü ve klasöre kaydedildi. Hedef boyutu (5 MB) tek başına aşan sayfalar: 1, 4.");
  });
});
