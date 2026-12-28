// Builds range text for the split dialog ("1-3, 4-6, 7"), in display positions (1-based),
// and parses/formats file-size targets for size-based PDF splitting.

export const MIN_SPLIT_MAX_BYTES = 10 * 1024; // 10 KB
export const MAX_SPLIT_MAX_BYTES = 2 * 1024 * 1024 * 1024; // 2048 MB (2 GB)

export const SPLIT_SIZE_UNITS = Object.freeze({
  KB: 1024,
  MB: 1024 * 1024,
});

export const SPLIT_SIZE_PRESETS = Object.freeze([
  Object.freeze({ value: "5", unit: "MB", label: "5 MB" }),
  Object.freeze({ value: "10", unit: "MB", label: "10 MB" }),
  Object.freeze({ value: "25", unit: "MB", label: "25 MB" }),
]);

const DECIMAL_NUMBER_PATTERN = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)$/;

const rangeText = (start, end) => (start === end ? String(start) : `${start}-${end}`);

function rangesFromStarts(starts, pageCount) {
  return starts
    .map((start, index) => rangeText(start, (starts[index + 1] ?? pageCount + 1) - 1))
    .join(", ");
}

/** One range per `size` pages; the last range takes what is left. */
export function everyNPagesRangesText(pageCount, size) {
  const step = Math.floor(Number(size));
  if (!Number.isInteger(pageCount) || pageCount < 1 || !Number.isInteger(step) || step < 1) return "";
  const starts = [];
  for (let start = 1; start <= pageCount; start += step) starts.push(start);
  return rangesFromStarts(starts, pageCount);
}

/**
 * One range per top-level bookmark, from its page up to the next one's. Pages before the
 * first bookmark form a range of their own. `outline` nodes carry physical `page_index`;
 * `pageOrder` maps display positions to physical pages (null: identity).
 */
export function bookmarkRangesText(outline, pageCount, pageOrder = null) {
  if (!Number.isInteger(pageCount) || pageCount < 1) return "";
  const toDisplay = (physical) => (pageOrder ? pageOrder.indexOf(physical) : physical);
  const starts = [...new Set((outline ?? [])
    .map((node) => toDisplay(node?.page_index))
    .filter((position) => Number.isInteger(position) && position >= 0 && position < pageCount)
    .map((position) => position + 1))]
    .sort((a, b) => a - b);
  if (starts.length === 0) return "";
  if (starts[0] !== 1) starts.unshift(1);
  return rangesFromStarts(starts, pageCount);
}

/**
 * Parses and validates a target maximum file size input (`rawValue` in `unit`: "MB" | "KB")
 * into an integer byte limit in `[MIN_SPLIT_MAX_BYTES, MAX_SPLIT_MAX_BYTES]`.
 * Accepts both `.` and `,` decimal separators (e.g. "2.5" or "2,5").
 */
export function parseSplitMaxBytes(rawValue, unit = "MB") {
  const normalizedUnit = typeof unit === "string" ? unit.trim().toUpperCase() : "";
  const multiplier = SPLIT_SIZE_UNITS[normalizedUnit];
  if (!multiplier) {
    return { ok: false, error: "Geçersiz boyut birimi. MB veya KB seçin." };
  }

  let numericValue;
  if (typeof rawValue === "number") {
    numericValue = rawValue;
  } else {
    const trimmed = typeof rawValue === "string" ? rawValue.trim() : "";
    if (!trimmed) {
      return { ok: false, error: "Hedef dosya boyutunu girin." };
    }
    const normalized = trimmed.replace(",", ".");
    if (!DECIMAL_NUMBER_PATTERN.test(normalized)) {
      return { ok: false, error: "Hedef dosya boyutu geçerli bir sayı olmalıdır." };
    }
    numericValue = Number(normalized);
  }

  if (!Number.isFinite(numericValue) || numericValue <= 0) {
    return { ok: false, error: "Hedef dosya boyutu 0'dan büyük bir sayı olmalıdır." };
  }

  const maxBytes = Math.floor(numericValue * multiplier);
  if (!Number.isFinite(maxBytes) || maxBytes < MIN_SPLIT_MAX_BYTES) {
    return { ok: false, error: "Hedef dosya boyutu en az 10 KB olmalıdır." };
  }
  if (maxBytes > MAX_SPLIT_MAX_BYTES) {
    return { ok: false, error: "Hedef dosya boyutu en fazla 2048 MB (2 GB) olabilir." };
  }

  return { ok: true, maxBytes };
}

/** Formats a byte count into a concise human-readable `B` / `KB` / `MB` string. */
export function formatByteSize(bytes) {
  if (typeof bytes !== "number" || !Number.isFinite(bytes) || bytes <= 0) {
    return "0 B";
  }
  if (bytes < SPLIT_SIZE_UNITS.KB) {
    return `${Math.round(bytes)} B`;
  }
  if (bytes < SPLIT_SIZE_UNITS.MB) {
    const kb = bytes / SPLIT_SIZE_UNITS.KB;
    const text = Number.isInteger(kb) ? String(kb) : kb.toFixed(1).replace(/\.0$/, "");
    return `${text} KB`;
  }
  const mb = bytes / SPLIT_SIZE_UNITS.MB;
  const decimals = mb >= 100 ? 1 : 2;
  const text = mb.toFixed(decimals).replace(/\.?0+$/, "");
  return `${text} MB`;
}

/**
 * Formats the completion summary for `split_session_pdf_by_size`, noting the total part count
 * and any 1-based physical page numbers that individually exceeded `targetMaxBytes`.
 */
export function formatSplitBySizeSummary(outcome, targetMaxBytes = null) {
  const parts = Array.isArray(outcome?.parts) ? outcome.parts : [];
  const partCount = parts.length || (Array.isArray(outcome?.outputs) ? outcome.outputs.length : 0);
  const base = `PDF ${partCount} parçaya bölündü ve klasöre kaydedildi.`;
  const oversized = parts.filter((part) => Boolean(part?.exceedsLimit));
  if (oversized.length === 0) return base;

  const pageLabels = oversized.map((part) => {
    const start = Number(part.startPage) + 1;
    const end = Number(part.endPage) + 1;
    return start === end ? String(start) : `${start}-${end}`;
  });
  const limitText = typeof targetMaxBytes === "number" && targetMaxBytes > 0
    ? ` (${formatByteSize(targetMaxBytes)})`
    : "";
  const noun = oversized.length === 1 ? "sayfa" : "sayfalar";
  return `${base} Hedef boyutu${limitText} tek başına aşan ${noun}: ${pageLabels.join(", ")}.`;
}
