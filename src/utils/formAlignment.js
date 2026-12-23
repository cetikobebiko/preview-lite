import { parsePageRanges } from "./pageRanges.js";

// Form tasarımı Faz C saf geometri ve hedef sayfa yardımcıları:
// - Hizalama, dağıtma ve boyut eşitleme (tek toplu `move` mutasyonu üretir)
// - Çoklu seçim sürükleme sınırlandırma ve dikdörtgen kesişimi (marquee)
// - Sayfalara çoğaltma hedef sayfa çözümleme

export const MAX_DUPLICATE_TARGET_PAGES = 500;
const MIN_EXTENT = 0.001;
const RECT_CHANGE_EPSILON = 1e-4;

function clamp(value, min, max) {
  return Math.min(Math.max(value, min), max);
}

/**
 * Dikdörtgeni `[0, 1]²` birim sayfa karesi içinde tutar.
 * @param {{ x: number, y: number, width: number, height: number }} rect
 * @returns {{ x: number, y: number, width: number, height: number }}
 */
export function clampNormalizedWidgetRect(rect) {
  const width = clamp(rect.width, MIN_EXTENT, 1);
  const height = clamp(rect.height, MIN_EXTENT, 1);
  return {
    x: clamp(rect.x, 0, 1 - width),
    y: clamp(rect.y, 0, 1 - height),
    width,
    height,
  };
}

/**
 * İki normalize dikdörtgen kesişiyor mu (marquee seçimi için).
 */
export function rectsIntersect(a, b) {
  if (!a || !b) return false;
  return (
    a.x <= b.x + b.width &&
    a.x + a.width >= b.x &&
    a.y <= b.y + b.height &&
    a.y + a.height >= b.y
  );
}

/**
 * İki normalize dikdörtgen belirgin biçimde farklı mı.
 */
export function rectChanged(a, b, epsilon = RECT_CHANGE_EPSILON) {
  return (
    Math.abs(a.x - b.x) > epsilon ||
    Math.abs(a.y - b.y) > epsilon ||
    Math.abs(a.width - b.width) > epsilon ||
    Math.abs(a.height - b.height) > epsilon
  );
}

/**
 * Seçili widget grubunu sayfa sınırları içinde kalarak aynı (dx, dy) kadar öteler.
 * Grup kenara dayandığında öğeler birbirinin üstüne binmez, göreceli konum korunur.
 * @param {Array<{ annot_index: number, normalized_rect: { x: number, y: number, width: number, height: number } }>} widgets
 * @param {number} dx
 * @param {number} dy
 * @returns {Map<number, { x: number, y: number, width: number, height: number }>}
 */
export function translateWidgetsInsidePage(widgets, dx, dy) {
  const result = new Map();
  if (!Array.isArray(widgets) || widgets.length === 0) return result;
  let minX = Infinity;
  let minY = Infinity;
  let maxRight = -Infinity;
  let maxBottom = -Infinity;
  for (const widget of widgets) {
    const r = widget.normalized_rect;
    if (!r) continue;
    if (r.x < minX) minX = r.x;
    if (r.y < minY) minY = r.y;
    if (r.x + r.width > maxRight) maxRight = r.x + r.width;
    if (r.y + r.height > maxBottom) maxBottom = r.y + r.height;
  }
  if (!Number.isFinite(minX)) return result;
  const clampedDx = clamp(dx, -minX, 1 - maxRight);
  const clampedDy = clamp(dy, -minY, 1 - maxBottom);
  for (const widget of widgets) {
    const r = widget.normalized_rect;
    if (!r) continue;
    result.set(
      widget.annot_index,
      clampNormalizedWidgetRect({
        x: r.x + clampedDx,
        y: r.y + clampedDy,
        width: r.width,
        height: r.height,
      }),
    );
  }
  return result;
}

/**
 * Çoklu seçim hizalama / dağıtma / boyut eşitleme için toplu `move` işlemlerini hesaplar.
 * Yalnızca konumu veya boyutu gerçekten değişen alanlar için işlem döner.
 *
 * Desteklenen eylemler:
 * - Hizalama (2+): `"left" | "center-h" | "right" | "top" | "center-v" | "bottom"`
 * - Dağıtma (3+): `"distribute-h" | "distribute-v"`
 * - Boyut eşitleme (2+, birincil seçili alana göre): `"same-width" | "same-height" | "same-size"`
 *
 * @param {number} pageIndex
 * @param {Array<{ annot_index: number, field_name: string, normalized_rect: { x: number, y: number, width: number, height: number } }>} widgets
 * @param {string} action
 * @param {number | null} [primaryAnnotIndex]
 * @returns {Array<{ op: "move", pageIndex: number, annotIndex: number, fieldName: string, normalizedRect: { x: number, y: number, width: number, height: number } }>}
 */
export function computeAlignmentMoveOps(pageIndex, widgets, action, primaryAnnotIndex = null) {
  const valid = Array.isArray(widgets) ? widgets.filter((w) => w?.normalized_rect) : [];
  if (valid.length < 2) return [];
  if ((action === "distribute-h" || action === "distribute-v") && valid.length < 3) {
    return [];
  }

  const nextRects = new Map();
  const minX = Math.min(...valid.map((w) => w.normalized_rect.x));
  const maxRight = Math.max(...valid.map((w) => w.normalized_rect.x + w.normalized_rect.width));
  const minY = Math.min(...valid.map((w) => w.normalized_rect.y));
  const maxBottom = Math.max(...valid.map((w) => w.normalized_rect.y + w.normalized_rect.height));

  if (action === "left") {
    for (const w of valid) {
      nextRects.set(w.annot_index, clampNormalizedWidgetRect({ ...w.normalized_rect, x: minX }));
    }
  } else if (action === "center-h") {
    const midX = (minX + maxRight) / 2;
    for (const w of valid) {
      nextRects.set(
        w.annot_index,
        clampNormalizedWidgetRect({ ...w.normalized_rect, x: midX - w.normalized_rect.width / 2 }),
      );
    }
  } else if (action === "right") {
    for (const w of valid) {
      nextRects.set(
        w.annot_index,
        clampNormalizedWidgetRect({ ...w.normalized_rect, x: maxRight - w.normalized_rect.width }),
      );
    }
  } else if (action === "top") {
    for (const w of valid) {
      nextRects.set(w.annot_index, clampNormalizedWidgetRect({ ...w.normalized_rect, y: minY }));
    }
  } else if (action === "center-v") {
    const midY = (minY + maxBottom) / 2;
    for (const w of valid) {
      nextRects.set(
        w.annot_index,
        clampNormalizedWidgetRect({ ...w.normalized_rect, y: midY - w.normalized_rect.height / 2 }),
      );
    }
  } else if (action === "bottom") {
    for (const w of valid) {
      nextRects.set(
        w.annot_index,
        clampNormalizedWidgetRect({ ...w.normalized_rect, y: maxBottom - w.normalized_rect.height }),
      );
    }
  } else if (action === "distribute-h") {
    const sorted = [...valid].sort(
      (a, b) => a.normalized_rect.x - b.normalized_rect.x || a.annot_index - b.annot_index,
    );
    const first = sorted[0].normalized_rect;
    const last = sorted[sorted.length - 1].normalized_rect;
    const span = last.x + last.width - first.x;
    const totalWidth = sorted.reduce((sum, w) => sum + w.normalized_rect.width, 0);
    const gap = (span - totalWidth) / (sorted.length - 1);
    let cursor = first.x;
    for (const w of sorted) {
      nextRects.set(w.annot_index, clampNormalizedWidgetRect({ ...w.normalized_rect, x: cursor }));
      cursor += w.normalized_rect.width + gap;
    }
  } else if (action === "distribute-v") {
    const sorted = [...valid].sort(
      (a, b) => a.normalized_rect.y - b.normalized_rect.y || a.annot_index - b.annot_index,
    );
    const first = sorted[0].normalized_rect;
    const last = sorted[sorted.length - 1].normalized_rect;
    const span = last.y + last.height - first.y;
    const totalHeight = sorted.reduce((sum, w) => sum + w.normalized_rect.height, 0);
    const gap = (span - totalHeight) / (sorted.length - 1);
    let cursor = first.y;
    for (const w of sorted) {
      nextRects.set(w.annot_index, clampNormalizedWidgetRect({ ...w.normalized_rect, y: cursor }));
      cursor += w.normalized_rect.height + gap;
    }
  } else if (action === "same-width" || action === "same-height" || action === "same-size") {
    const anchor = valid.find((w) => w.annot_index === primaryAnnotIndex) ?? valid[0];
    const targetWidth = anchor.normalized_rect.width;
    const targetHeight = anchor.normalized_rect.height;
    for (const w of valid) {
      nextRects.set(
        w.annot_index,
        clampNormalizedWidgetRect({
          ...w.normalized_rect,
          width: action === "same-height" ? w.normalized_rect.width : targetWidth,
          height: action === "same-width" ? w.normalized_rect.height : targetHeight,
        }),
      );
    }
  } else {
    return [];
  }

  const ops = [];
  for (const w of valid) {
    const next = nextRects.get(w.annot_index);
    if (next && rectChanged(w.normalized_rect, next)) {
      ops.push({
        op: "move",
        pageIndex,
        annotIndex: w.annot_index,
        fieldName: w.field_name,
        normalizedRect: next,
      });
    }
  }
  return ops;
}

/**
 * Sayfalara çoğaltma için benzersiz 0-tabanlı fiziksel hedef sayfa listesini çözer.
 * Kaynak sayfa (`currentPageIndex`) otomatik olarak hariç tutulur.
 *
 * @param {"all" | "odd" | "even" | "range"} scope
 * @param {{ currentPageIndex: number, pageCount: number, pageOrder?: number[], rangeText?: string }} options
 * @returns {{ ok: true, pages: number[] } | { ok: false, error: string }}
 */
export function resolveDuplicateTargetPages(
  scope,
  { currentPageIndex = 0, pageCount = 0, pageOrder = [], rangeText = "" } = {},
) {
  if (!Number.isSafeInteger(pageCount) || pageCount < 2) {
    return { ok: false, error: "Çoğaltmak için belgede birden fazla sayfa olmalı." };
  }
  const physicalOf = (displayIndex) =>
    Array.isArray(pageOrder) && Number.isInteger(pageOrder[displayIndex])
      ? pageOrder[displayIndex]
      : displayIndex;

  let displayIndices;
  if (scope === "all") {
    displayIndices = Array.from({ length: pageCount }, (_, idx) => idx);
  } else if (scope === "odd") {
    displayIndices = Array.from({ length: pageCount }, (_, idx) => idx).filter(
      (idx) => idx % 2 === 0,
    );
  } else if (scope === "even") {
    displayIndices = Array.from({ length: pageCount }, (_, idx) => idx).filter(
      (idx) => idx % 2 === 1,
    );
  } else if (scope === "range") {
    const parsed = parsePageRanges(rangeText, pageCount, { mode: "pages" });
    if (!parsed.ok) return { ok: false, error: parsed.error };
    displayIndices = parsed.pages;
  } else {
    return { ok: false, error: "Bilinmeyen sayfa kapsamı." };
  }

  const uniquePhysical = [];
  const seen = new Set();
  for (const displayIndex of displayIndices) {
    const physical = physicalOf(displayIndex);
    if (physical === currentPageIndex || seen.has(physical)) continue;
    seen.add(physical);
    uniquePhysical.push(physical);
  }

  if (uniquePhysical.length === 0) {
    return { ok: false, error: "Kaynak sayfa dışında hedef sayfa bulunamadı." };
  }
  if (uniquePhysical.length > MAX_DUPLICATE_TARGET_PAGES) {
    return {
      ok: false,
      error: `Tek seferde en fazla ${MAX_DUPLICATE_TARGET_PAGES} hedef sayfaya çoğaltılabilir.`,
    };
  }
  return { ok: true, pages: uniquePhysical };
}
