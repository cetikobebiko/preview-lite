import { STANDARD_STAMP_OPTIONS } from "../stores/annotationState.svelte.js";

const NON_OVERLAY_TYPES = new Set(["popup", "widget", "xfawidget", "link"]);

const STAMP_BY_VALUE = new Map(
  STANDARD_STAMP_OPTIONS.map((item) => [item.value, item]),
);

const TYPE_LABELS = Object.freeze({
  highlight: "Vurgulama",
  underline: "Altı Çizili",
  strikeout: "Üstü Çizili",
  squiggly: "Dalgalı Altı Çizili",
  square: "Dikdörtgen",
  circle: "Elips",
  ink: "Serbest Çizim",
  text: "Metin Notu",
  line: "Çizgi",
  arrow: "Ok",
  polygon: "Çokgen",
  freetext: "Serbest Metin",
  stamp: "Damga",
});

export function annotationKey(ann) {
  if (!ann || typeof ann !== "object") return "";
  return (typeof ann.nm === "string" && ann.nm.trim()) || String(ann.id ?? "");
}

export function isNonOverlayAnnotation(ann) {
  const type = typeof ann?.annot_type === "string" ? ann.annot_type.toLowerCase() : "";
  return NON_OVERLAY_TYPES.has(type);
}

export function isReplyAnnotation(ann) {
  if (!ann || typeof ann !== "object") return false;
  const hasParent = Boolean(
    (typeof ann.parent_nm === "string" && ann.parent_nm.length > 0) ||
      (typeof ann.parent_id === "string" && ann.parent_id.length > 0),
  );
  if (!hasParent) return false;
  // ISO 32000-1 §12.5.6.2: when /IRT is present and /RT is omitted, default is "R" (Reply).
  return ann.reply_type == null || ann.reply_type === "" || ann.reply_type === "R";
}

export function isArrowAnnotation(ann) {
  if (!ann || typeof ann !== "object") return false;
  const type = typeof ann.annot_type === "string" ? ann.annot_type.toLowerCase() : "";
  if (type === "arrow") return true;
  if (type !== "line") return false;
  if (!Array.isArray(ann.line_endings)) return false;
  return ann.line_endings.some(
    (ending) => typeof ending === "string" && ending.length > 0 && ending !== "None",
  );
}

export function getStampLabel(stampName) {
  return STAMP_BY_VALUE.get(stampName)?.label ?? stampName ?? "";
}

export function getStampPreviewText(stampName) {
  return STAMP_BY_VALUE.get(stampName)?.stampText ?? "APPROVED";
}

export function getAnnotationDisplayLabel(ann) {
  if (!ann || typeof ann !== "object") return "Açıklama";
  if (isArrowAnnotation(ann)) return TYPE_LABELS.arrow;
  const type = typeof ann.annot_type === "string" ? ann.annot_type.toLowerCase() : "";
  if (type === "stamp") {
    const stampLabel = ann.stamp_name ? getStampLabel(ann.stamp_name) : "";
    return stampLabel ? `${TYPE_LABELS.stamp} · ${stampLabel}` : TYPE_LABELS.stamp;
  }
  return TYPE_LABELS[type] ?? ann.annot_type ?? "Açıklama";
}

/**
 * Formats PDF date strings (`D:YYYYMMDDHHmmSS...`) or ISO timestamps into a compact
 * readable date string; falls back to the raw string if unrecognized.
 */
export function formatAnnotationDate(raw) {
  if (typeof raw !== "string" || !raw.trim()) return "";
  const trimmed = raw.trim();
  const pdfMatch = /^D:(\d{4})(\d{2})?(\d{2})?(\d{2})?(\d{2})?/.exec(trimmed);
  if (pdfMatch) {
    const [, y, m = "01", d = "01", hh, mm] = pdfMatch;
    return hh && mm ? `${d}.${m}.${y} ${hh}:${mm}` : `${d}.${m}.${y}`;
  }
  const isoDate = Date.parse(trimmed);
  if (!Number.isNaN(isoDate)) {
    const dt = new Date(isoDate);
    const pad = (n) => String(n).padStart(2, "0");
    return `${pad(dt.getDate())}.${pad(dt.getMonth() + 1)}.${dt.getFullYear()} ${pad(dt.getHours())}:${pad(dt.getMinutes())}`;
  }
  return trimmed;
}

/**
 * Filters out non-overlay annotations (`Popup`, `Widget`, `XfaWidget`, `Link`) and
 * `/RT /R` replies from top-level page overlays, then groups replies under their root
 * top-level parent (`parent_nm || parent_id`) with cycle protection.
 *
 * @param {Array<Record<string, any>>} rawAnnotations
 * @returns {{
 *   topLevel: Array<Record<string, any>>,
 *   repliesByParent: Map<string, Array<{ annotation: Record<string, any>, depth: number }>>,
 * }}
 */
export function partitionPageAnnotations(rawAnnotations) {
  const list = Array.isArray(rawAnnotations) ? rawAnnotations : [];
  const byNm = new Map();
  const byId = new Map();

  for (const ann of list) {
    if (!ann || typeof ann !== "object") continue;
    if (typeof ann.nm === "string" && ann.nm.length > 0 && !byNm.has(ann.nm)) {
      byNm.set(ann.nm, ann);
    }
    if (ann.id != null && !byId.has(String(ann.id))) {
      byId.set(String(ann.id), ann);
    }
  }

  const topLevel = [];
  const topLevelSet = new Set();
  const replyCandidates = [];

  for (const ann of list) {
    if (!ann || typeof ann !== "object") continue;
    if (isNonOverlayAnnotation(ann)) continue;
    if (isReplyAnnotation(ann)) {
      replyCandidates.push(ann);
      continue;
    }
    topLevel.push(ann);
    topLevelSet.add(ann);
  }

  const repliesByParent = new Map();

  for (const reply of replyCandidates) {
    const visited = new Set([reply]);
    let current = reply;
    let depth = 0;
    let rootParent = null;

    while (current) {
      const parent =
        (typeof current.parent_nm === "string" && current.parent_nm.length > 0
          ? byNm.get(current.parent_nm)
          : undefined) ??
        (current.parent_id != null && String(current.parent_id).length > 0
          ? byId.get(String(current.parent_id))
          : undefined);

      if (!parent || visited.has(parent)) {
        // Broken reference or cycle detected — stop safely.
        rootParent = null;
        break;
      }
      visited.add(parent);
      depth += 1;

      if (topLevelSet.has(parent)) {
        rootParent = parent;
        break;
      }
      if (!isReplyAnnotation(parent)) {
        // Parent is a non-overlay annotation (e.g., Widget/Link/Popup) — do not attach.
        rootParent = null;
        break;
      }
      current = parent;
    }

    if (!rootParent) continue;
    const key = annotationKey(rootParent);
    const bucket = repliesByParent.get(key);
    const entry = { annotation: reply, depth };
    if (bucket) bucket.push(entry);
    else repliesByParent.set(key, [entry]);
  }

  return { topLevel, repliesByParent };
}

/**
 * Computes arrowhead SVG geometry in a local pixel/point space matching the backend
 * formula: `hl = clamp(w * 4.5, 8, 36).min(len * 0.6)`, `hw = hl * 0.45`.
 */
export function computeArrowheadGeometry(x1, y1, x2, y2, strokeWidth = 2) {
  const dx = x2 - x1;
  const dy = y2 - y1;
  const len = Math.hypot(dx, dy);
  if (!(len >= 1)) return null;

  const w = Number.isFinite(strokeWidth) ? Math.max(0.5, Math.min(24, strokeWidth)) : 2;
  const hl = Math.min(Math.max(8, Math.min(36, w * 4.5)), len * 0.6);
  const hw = hl * 0.45;
  const ux = dx / len;
  const uy = dy / len;
  const bx = x2 - ux * hl;
  const by = y2 - uy * hl;

  return {
    tip: { x: x2, y: y2 },
    base: { x: bx, y: by },
    leftWing: { x: bx - uy * hw, y: by + ux * hw },
    rightWing: { x: bx + uy * hw, y: by - ux * hw },
  };
}
