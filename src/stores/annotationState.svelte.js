export const STANDARD_STAMP_OPTIONS = Object.freeze([
  Object.freeze({ value: "Approved", label: "Onaylandı", stampText: "APPROVED" }),
  Object.freeze({ value: "Draft", label: "Taslak", stampText: "DRAFT" }),
  Object.freeze({ value: "Confidential", label: "Gizli", stampText: "CONFIDENTIAL" }),
  Object.freeze({ value: "Reviewed", label: "İncelendi", stampText: "REVIEWED" }),
  Object.freeze({ value: "Final", label: "Nihai", stampText: "FINAL" }),
  Object.freeze({ value: "NotApproved", label: "Onaylanmadı", stampText: "NOT APPROVED" }),
]);

export const ARROW_STYLE_OPTIONS = Object.freeze([
  Object.freeze({ value: "ClosedArrow", label: "Kapalı ok" }),
  Object.freeze({ value: "OpenArrow", label: "Açık ok" }),
]);

export function createAnnotationState() {
  const state = $state({
    activeTool: "pointer",
    activeColor: "#facc15",
    strokeColor: "#ff3b30",
    strokeSize: 3,
    fillColor: "",
    opacity: 1,
    fontSize: 12,
    stampName: "Approved",
    arrowStyle: "ClosedArrow",
    author: "",
    annotationsMap: {},
    isDrawing: false,
    currentPoints: [],
    startPos: { x: 0, y: 0 },
    currentAnnoItem: null,
  });
  const fields = [
    "activeTool",
    "activeColor",
    "strokeColor",
    "strokeSize",
    "fillColor",
    "opacity",
    "fontSize",
    "stampName",
    "arrowStyle",
    "author",
    "annotationsMap",
    "isDrawing",
    "currentPoints",
    "startPos",
    "currentAnnoItem",
  ];
  const api = {};
  for (const field of fields) {
    Object.defineProperty(api, field, {
      enumerable: true,
      get: () => state[field],
      set: (value) => {
        state[field] = value;
      },
    });
  }
  return api;
}
