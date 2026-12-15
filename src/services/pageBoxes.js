/**
 * Page-box editing helpers (Prompt 14A). Pure functions: the worker owns the box geometry
 * (`page_boxes.rs`); these turn the editor's form into a `PageBoxEdit` and the worker's values
 * into what the editor shows.
 *
 * Margins and rectangles are in the page's displayed frame before the edit (`/Rotate` applied,
 * top-left origin), in user units: the page's `/UserUnit` (1 when absent) times 1/72 inch.
 */
import { parsePageRanges } from "../utils/pageRanges.js";

export const PAGE_BOX_KINDS = Object.freeze([
  Object.freeze({ value: "crop", label: "CropBox", hint: "Görüntülenen ve yazdırılan alan" }),
  Object.freeze({ value: "bleed", label: "BleedBox", hint: "Üretimde taşma payıyla kırpılacak alan" }),
  Object.freeze({ value: "trim", label: "TrimBox", hint: "Kesimden sonraki sayfa" }),
  Object.freeze({ value: "art", label: "ArtBox", hint: "Anlamlı içeriğin alanı" }),
]);

export const PAGE_BOX_SOURCES = Object.freeze({
  page: "sayfada",
  inherited: "kalıtılan",
  default: "varsayılan",
  malformed: "bozuk",
});

export const PAGE_SCOPES = Object.freeze(["current", "all", "odd", "even", "range"]);

const MM_PER_INCH = 25.4;
const POINTS_PER_INCH = 72;

/** User units → the chosen unit ("pt" or "mm") of a page with `userUnit`. */
export function fromUserUnits(value, unit, userUnit = 1) {
  const points = value * userUnit;
  return unit === "mm" ? (points * MM_PER_INCH) / POINTS_PER_INCH : points;
}

/** The chosen unit ("pt" or "mm") → user units of a page with `userUnit`. */
export function toUserUnits(value, unit, userUnit = 1) {
  const points = unit === "mm" ? (value * POINTS_PER_INCH) / MM_PER_INCH : value;
  return points / userUnit;
}

/** Rounded for an input field: pt to 0.01, mm to 0.01. */
export function roundForInput(value) {
  return Math.round(value * 100) / 100;
}

/**
 * The physical pages a scope selects. `current` is the physical index of the current page;
 * `pageOrder` maps displayed positions to physical indices (ranges are typed as displayed
 * page numbers). Odd/even count displayed pages from 1.
 */
export function pagesForScope(scope, { current = 0, pageCount = 0, pageOrder = [], rangeText = "" } = {}) {
  const physical = (display) => pageOrder[display] ?? display;
  if (!Number.isSafeInteger(pageCount) || pageCount < 1) return { ok: false, error: "Belgede sayfa yok." };
  if (scope === "current") return { ok: true, pages: [current] };
  const all = Array.from({ length: pageCount }, (_, display) => display);
  if (scope === "all") return { ok: true, pages: all.map(physical) };
  if (scope === "odd") return { ok: true, pages: all.filter((display) => display % 2 === 0).map(physical) };
  if (scope === "even") {
    const pages = all.filter((display) => display % 2 === 1).map(physical);
    return pages.length ? { ok: true, pages } : { ok: false, error: "Belgede çift numaralı sayfa yok." };
  }
  if (scope === "range") {
    const parsed = parsePageRanges(rangeText, pageCount, { mode: "pages" });
    if (!parsed.ok) return { ok: false, error: parsed.error };
    return { ok: true, pages: parsed.pages.map(physical) };
  }
  return { ok: false, error: "Bilinmeyen sayfa kapsamı." };
}

/**
 * Margins (user units) of a box from the displayed frame's edges, from the box's normalized
 * displayed rectangle `[x, y, width, height]` and the displayed size `[width, height]`.
 */
export function marginsFromNormalized(normalized, displaySize) {
  if (!Array.isArray(normalized) || !Array.isArray(displaySize)) return { top: 0, right: 0, bottom: 0, left: 0 };
  const [x, y, width, height] = normalized;
  const [displayWidth, displayHeight] = displaySize;
  return {
    top: y * displayHeight,
    right: (1 - x - width) * displayWidth,
    bottom: (1 - y - height) * displayHeight,
    left: x * displayWidth,
  };
}

const finite = (value) => typeof value === "number" && Number.isFinite(value);

/**
 * The `PageBoxEdit` for one box. `mode`: "margins" (margins in `unit`, converted with the
 * preview page's `userUnit`), "draw" (`rect` normalized `{ x, y, width, height }`),
 * "content" (content bounds plus `contentMargin` in `unit`) or "clear".
 * Returns `{ ok: true, edit }` or `{ ok: false, error }`.
 */
export function buildPageBoxEdit({ pages, box, mode, margins, unit = "pt", userUnit = 1, rect = null, contentMargin = 0 }) {
  if (!Array.isArray(pages) || pages.length === 0) return { ok: false, error: "Sayfa seçin." };
  if (!PAGE_BOX_KINDS.some((kind) => kind.value === box)) return { ok: false, error: "Kutu seçin." };
  let spec;
  if (mode === "margins") {
    const values = ["top", "right", "bottom", "left"].map((side) => Number(margins?.[side]));
    if (!values.every(finite)) return { ok: false, error: "Payları sayı olarak girin." };
    const [top, right, bottom, left] = values.map((value) => toUserUnits(value, unit, userUnit));
    spec = { kind: "margins", top, right, bottom, left };
  } else if (mode === "draw") {
    if (!rect || !(rect.width > 0) || !(rect.height > 0)) return { ok: false, error: "Önizlemede bir dikdörtgen çizin." };
    const clamp = (value) => Math.min(1, Math.max(0, value));
    const x = clamp(rect.x);
    const y = clamp(rect.y);
    spec = { kind: "normalized", x, y, width: Math.min(rect.width, 1 - x), height: Math.min(rect.height, 1 - y) };
  } else if (mode === "content") {
    const margin = toUserUnits(Number(contentMargin), unit, userUnit);
    if (!finite(margin) || margin < 0 || margin > 1000) return { ok: false, error: "İçerik payı 0 ile 1000 birim arasında olmalı." };
    spec = { kind: "contentBounds", margin };
  } else if (mode === "clear") {
    spec = { kind: "clear" };
  } else {
    return { ok: false, error: "Bilinmeyen düzenleme türü." };
  }
  return { ok: true, edit: { pages: [...pages], changes: [{ box, spec }] } };
}

/** `[x0, y0, x1, y1]` in user units → "x0, y0 – x1, y1 (w × h unit)". */
export function formatBox(rect, unit = "pt", userUnit = 1) {
  if (!Array.isArray(rect)) return "—";
  const value = (number) => roundForInput(fromUserUnits(number, unit, userUnit));
  const [x0, y0, x1, y1] = rect;
  return `${value(x0)}, ${value(y0)} – ${value(x1)}, ${value(y1)} (${value(x1 - x0)} × ${value(y1 - y0)} ${unit})`;
}
