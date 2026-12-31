import { decodeRenderFrame } from "./renderFrame.js";

const stringType = Object.freeze({ type: "string" });
const booleanType = Object.freeze({ type: "boolean" });
const numberType = Object.freeze({ type: "number" });
const u32Type = Object.freeze({
  type: "number",
  integer: true,
  min: 0,
  max: 4_294_967_295,
});
const usizeType = Object.freeze({
  type: "number",
  integer: true,
  min: 0,
  max: Number.MAX_SAFE_INTEGER,
});
const i32Type = Object.freeze({
  type: "number",
  integer: true,
  min: -2_147_483_648,
  max: 2_147_483_647,
});
const safeIntegerType = Object.freeze({
  type: "number",
  integer: true,
  min: 0,
  max: Number.MAX_SAFE_INTEGER,
});
const renderIdentifierType = Object.freeze({
  type: "string",
  minLength: 1,
  maxLength: 128,
});
const transitionKindType = Object.freeze({
  type: "string",
  enum: Object.freeze(["document_switch", "document_close", "window_close"]),
});
const renderScopeType = Object.freeze({
  type: "string",
  enum: Object.freeze([
    "main_page",
    "sidebar_thumbnail",
    "organizer_thumbnail",
  ]),
});
// Diagnostic only; mirrors `RenderCancelReason` in render_service.rs.
const renderCancelReasonType = Object.freeze({
  type: "string",
  enum: Object.freeze([
    "superseded",
    "viewport_exit",
    "zoom",
    "rerender",
    "timeout",
    "destroy",
    "unspecified",
  ]),
});
const renderScaleType = Object.freeze({
  type: "number",
  min: Number.MIN_VALUE,
  max: 16,
});
const renderTargetWidthType = Object.freeze({
  type: "number",
  integer: true,
  min: 1,
  max: 16_384,
});

const scanPatternKindType = Object.freeze({
  type: "string",
  enum: Object.freeze(["regex", "builtin"]),
});
export const SCAN_BUILTIN_PATTERN_IDS = Object.freeze([
  "tc-kimlik",
  "iban",
  "credit-card",
  "email",
  "phone",
  "date",
  "ssn",
]);
const nullable = (schema) => Object.freeze({ ...schema, nullable: true });
const arrayOf = (items) => Object.freeze({ type: "array", items });
const tupleOf = (...items) => Object.freeze({ type: "tuple", items });
const objectOf = (required = {}, optional = {}, validate = null) =>
  Object.freeze({
    type: "object",
    required: Object.freeze(required),
    optional: Object.freeze(optional),
    unknownKeys: "reject",
    validate,
  });
const scanPatternSpec = objectOf(
  { kind: scanPatternKindType, value: stringType },
  {},
  (spec) => {
    if (spec.kind === "builtin" && !SCAN_BUILTIN_PATTERN_IDS.includes(spec.value)) {
      return `builtin pattern value must be one of: ${SCAN_BUILTIN_PATTERN_IDS.join(", ")}`;
    }
    return null;
  },
);

const chatMessage = objectOf({
  role: stringType,
  content: stringType,
});

// Sayfanın görüntü uzayında (page /Rotate ve CropBox uygulanmış, viewer rotation
// kaldırılmış) sol-üst kökenli normalize dikdörtgen. PDF user space'e dönüşüm job
// worker'da PDFium ile yapılır; bkz. `NormalizedPageRect` (src-tauri/src/annotations.rs).
const NORMALIZED_RECT_EPSILON = 1e-4;
const unitIntervalType = Object.freeze({ type: "number", min: 0, max: 1 });
const unitExtentType = Object.freeze({
  type: "number",
  min: Number.MIN_VALUE,
  max: 1,
});
const normalizedPageRect = objectOf(
  {
    x: unitIntervalType,
    y: unitIntervalType,
    width: unitExtentType,
    height: unitExtentType,
  },
  {},
  (rect) =>
    rect.x + rect.width > 1 + NORMALIZED_RECT_EPSILON ||
    rect.y + rect.height > 1 + NORMALIZED_RECT_EPSILON
      ? "normalized rect must stay inside the unit page square"
      : null,
);

const enumOf = (...values) => Object.freeze({ type: "string", enum: Object.freeze(values) });

// Annotation validation bounds (Madde 17; mirrors `annotations.rs` preflight).
const ANNOTATION_HEX_COLOR_PATTERN = /^#[0-9A-Fa-f]{6}$/;
const ANNOTATION_TEXT_CONTROL_CHAR_PATTERN = /[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/;
const ANNOTATION_AUTHOR_CONTROL_CHAR_PATTERN = /[\u0000-\u001F\u007F]/;
const ANNOTATION_TEXT_MAX_LENGTH = 32_768;
const ANNOTATION_AUTHOR_MAX_LENGTH = 255;
const ANNOTATION_MAX_POLYGON_VERTICES = 256;
const annotationTypeEnum = enumOf(
  "Highlight",
  "Underline",
  "StrikeOut",
  "Squiggly",
  "Square",
  "Circle",
  "Ink",
  "Text",
  "Line",
  "Arrow",
  "Polygon",
  "FreeText",
  "Stamp",
);
const annotationLineEndingEnum = enumOf("ClosedArrow", "OpenArrow");
const annotationStampNameEnum = enumOf(
  "Approved",
  "Draft",
  "Confidential",
  "Reviewed",
  "Final",
  "NotApproved",
);
const annotationPointCoordType = Object.freeze({
  type: "number",
  min: -NORMALIZED_RECT_EPSILON,
  max: 1 + NORMALIZED_RECT_EPSILON,
});
const annotationNormalizedPoint = objectOf({
  x: annotationPointCoordType,
  y: annotationPointCoordType,
});
const annotationOptionsWire = objectOf(
  {},
  {
    points: nullable(
      Object.freeze({
        type: "array",
        items: annotationNormalizedPoint,
        maxItems: ANNOTATION_MAX_POLYGON_VERTICES,
      }),
    ),
    strokeWidth: nullable(Object.freeze({ type: "number", min: 0.5, max: 24 })),
    fillColor: nullable(Object.freeze({ type: "string", maxLength: 7 })),
    opacity: nullable(Object.freeze({ type: "number", min: 0.05, max: 1 })),
    lineEnding: nullable(annotationLineEndingEnum),
    fontSize: nullable(Object.freeze({ type: "number", min: 6, max: 72 })),
    stampName: nullable(annotationStampNameEnum),
    author: nullable(
      Object.freeze({ type: "string", maxLength: ANNOTATION_AUTHOR_MAX_LENGTH }),
    ),
  },
  (options) => {
    if (
      options.fillColor !== undefined &&
      options.fillColor !== null &&
      options.fillColor !== "" &&
      !ANNOTATION_HEX_COLOR_PATTERN.test(options.fillColor)
    ) {
      return "fillColor must be empty or #RRGGBB";
    }
    if (
      options.author !== undefined &&
      options.author !== null &&
      ANNOTATION_AUTHOR_CONTROL_CHAR_PATTERN.test(options.author)
    ) {
      return "author must not contain control characters";
    }
    return null;
  },
);

// Mirrors `print_layout::PAPERS` (points, portrait `(width, height)`).
export const PRINT_PAPER_DIMENSIONS = Object.freeze({
  "US Letter": Object.freeze([612.0, 792.0]),
  "US Legal": Object.freeze([612.0, 1008.0]),
  Tabloid: Object.freeze([792.0, 1224.0]),
  A3: Object.freeze([841.89, 1190.55]),
  A4: Object.freeze([595.28, 841.89]),
  A5: Object.freeze([419.53, 595.28]),
  A6: Object.freeze([297.64, 419.53]),
  "ARCH A (9 x 12 in)": Object.freeze([648.0, 864.0]),
  "ARCH B (12 x 18 in)": Object.freeze([864.0, 1296.0]),
  "ARCH C (18 x 24 in)": Object.freeze([1296.0, 1728.0]),
  "ARCH D (24 x 36 in)": Object.freeze([1728.0, 2592.0]),
  "ARCH E1 (30 x 42 in)": Object.freeze([2160.0, 3024.0]),
  "ARCH E (36 x 48 in)": Object.freeze([2592.0, 3456.0]),
  "ANSI C (17 x 22 in)": Object.freeze([1224.0, 1584.0]),
  "ANSI D (22 x 34 in)": Object.freeze([1584.0, 2448.0]),
  "ANSI E (34 x 44 in)": Object.freeze([2448.0, 3168.0]),
  A2: Object.freeze([1190.55, 1683.78]),
  A1: Object.freeze([1683.78, 2383.94]),
  A0: Object.freeze([2383.94, 3370.39]),
  "4 x 6 in label (101.6 x 152.4 mm)": Object.freeze([288.0, 432.0]),
  "US #10 Envelope (4.125 x 9.5 in)": Object.freeze([297.0, 684.0]),
});

export const PRINT_LABEL_BOUNDS = Object.freeze({
  minColumns: 1,
  maxColumns: 20,
  minRows: 1,
  maxRows: 40,
  maxCellsPerSheet: 256,
  minCellPoints: 12.0,
  maxSheets: 10_000,
});

/**
 * Computes sheet and single-label cell dimensions in points for a `labels` print layout.
 * Mirrors `print_layout::layout`: `"auto"` keeps the sheet portrait so physical sticker grids never flip unexpectedly.
 */
export function computeLabelCellSizePoints(paper, orientation, mode) {
  const dims = PRINT_PAPER_DIMENSIONS[paper];
  if (!dims) return null;
  const [portraitW, portraitH] = dims;
  const sheetW = orientation === "landscape" ? portraitH : portraitW;
  const sheetH = orientation === "landscape" ? portraitW : portraitH;
  const cellW =
    (sheetW -
      mode.marginLeftPoints -
      mode.marginRightPoints -
      mode.horizontalGapPoints * (mode.columns - 1)) /
    mode.columns;
  const cellH =
    (sheetH -
      mode.marginTopPoints -
      mode.marginBottomPoints -
      mode.verticalGapPoints * (mode.rows - 1)) /
    mode.rows;
  return { sheetW, sheetH, cellW, cellH };
}

const PRINT_MODE_REQUIRED_FIELDS = Object.freeze({
  fit: Object.freeze([]),
  actual: Object.freeze([]),
  shrink: Object.freeze([]),
  scale: Object.freeze(["percent"]),
  multiple: Object.freeze(["perSheet", "order", "border"]),
  booklet: Object.freeze(["sides", "rightBinding"]),
  poster: Object.freeze(["percent", "overlapPoints", "cutMarks"]),
  labels: Object.freeze([
    "columns",
    "rows",
    "marginTopPoints",
    "marginBottomPoints",
    "marginLeftPoints",
    "marginRightPoints",
    "horizontalGapPoints",
    "verticalGapPoints",
    "order",
    "fill",
  ]),
});
const PRINT_MODE_OPTIONAL_FIELDS = Object.freeze({
  labels: Object.freeze(["startPosition", "border", "autoRotate"]),
});
const PRINT_LABEL_ORDERS = Object.freeze([
  "horizontal",
  "horizontal_reversed",
  "vertical",
  "vertical_reversed",
]);
const nonNegativeNumberType = Object.freeze({ type: "number", min: 0 });
const printPaperEnum = enumOf(...Object.keys(PRINT_PAPER_DIMENSIONS));
const printDuplexEnum = enumOf("off", "long_edge", "short_edge");

// print_imposition::PrintLayoutRequest: paper by print_layout::PAPERS name, optional duplex, mode tagged by kind.
const printLayoutWire = objectOf(
  {
    paper: printPaperEnum,
    orientation: enumOf("auto", "portrait", "landscape"),
    mode: objectOf(
      { kind: enumOf("fit", "actual", "shrink", "scale", "multiple", "booklet", "poster", "labels") },
      {
        percent: numberType,
        perSheet: u32Type,
        order: enumOf("horizontal", "horizontal_reversed", "vertical", "vertical_reversed", "cut_stack"),
        border: booleanType,
        sides: enumOf("both", "front", "back"),
        rightBinding: booleanType,
        overlapPoints: nonNegativeNumberType,
        cutMarks: booleanType,
        columns: Object.freeze({
          type: "number",
          integer: true,
          min: PRINT_LABEL_BOUNDS.minColumns,
          max: PRINT_LABEL_BOUNDS.maxColumns,
        }),
        rows: Object.freeze({
          type: "number",
          integer: true,
          min: PRINT_LABEL_BOUNDS.minRows,
          max: PRINT_LABEL_BOUNDS.maxRows,
        }),
        marginTopPoints: nonNegativeNumberType,
        marginBottomPoints: nonNegativeNumberType,
        marginLeftPoints: nonNegativeNumberType,
        marginRightPoints: nonNegativeNumberType,
        horizontalGapPoints: nonNegativeNumberType,
        verticalGapPoints: nonNegativeNumberType,
        fill: enumOf("per_page", "repeat_sheet"),
        startPosition: Object.freeze({
          type: "number",
          integer: true,
          min: 1,
          max: PRINT_LABEL_BOUNDS.maxCellsPerSheet,
        }),
        autoRotate: booleanType,
      },
      (mode) => {
        const required = PRINT_MODE_REQUIRED_FIELDS[mode.kind];
        const optional = PRINT_MODE_OPTIONAL_FIELDS[mode.kind] ?? [];
        const keys = Object.keys(mode).filter((key) => key !== "kind");
        if (
          !required.every((key) => keys.includes(key)) ||
          !keys.every((key) => required.includes(key) || optional.includes(key))
        ) {
          return `print mode ${mode.kind} must carry required fields (${required.join(", ") || "none"}) and only allowed optional fields (${optional.join(", ") || "none"})`;
        }
        if ((mode.kind === "scale" || mode.kind === "poster") && mode.percent <= 0) {
          return `print mode ${mode.kind} percent must be > 0`;
        }
        if (mode.kind === "multiple" && (mode.perSheet < 1 || mode.perSheet > 256)) {
          return "print mode multiple perSheet must be between 1 and 256";
        }
        if (mode.kind === "labels") {
          if (!PRINT_LABEL_ORDERS.includes(mode.order)) {
            return `labels order must be one of: ${PRINT_LABEL_ORDERS.join(", ")}`;
          }
          const cellsPerSheet = mode.columns * mode.rows;
          if (cellsPerSheet > PRINT_LABEL_BOUNDS.maxCellsPerSheet) {
            return `labels columns * rows must be <= ${PRINT_LABEL_BOUNDS.maxCellsPerSheet}`;
          }
          if (mode.startPosition !== undefined && mode.startPosition > cellsPerSheet) {
            return `labels startPosition must be between 1 and ${cellsPerSheet}`;
          }
        }
        return null;
      },
    ),
  },
  {
    duplex: printDuplexEnum,
  },
  (layout) => {
    if (layout.mode.kind === "labels") {
      const cell = computeLabelCellSizePoints(layout.paper, layout.orientation, layout.mode);
      if (
        !cell ||
        cell.cellW < PRINT_LABEL_BOUNDS.minCellPoints ||
        cell.cellH < PRINT_LABEL_BOUNDS.minCellPoints
      ) {
        return `labels cell width and height must each be >= ${PRINT_LABEL_BOUNDS.minCellPoints} points`;
      }
    }
    return null;
  },
);

const sanitizationAcknowledgementsWire = objectOf({
  acknowledgeSignatureInvalidation: booleanType,
});

const sanitizationPolicyWire = objectOf({
  schemaVersion: stringType,
  profile: stringType,
  controls: arrayOf(stringType),
  acknowledgements: sanitizationAcknowledgementsWire,
  expectedInspectionVersion: stringType,
});

const redactionAppearancePolicyWire = objectOf({
  kind: stringType,
  color: stringType,
  opacity: numberType,
});

const secureRedactionPolicyWire = objectOf({
  schema_version: stringType,
  profile: stringType,
  strategy: stringType,
  raster_dpi: u32Type,
  appearance: redactionAppearancePolicyWire,
  safety_margin_points: numberType,
  interactive_content_policy: stringType,
  signature_policy: stringType,
  encryption_policy: stringType,
});

const redactionAcknowledgementsWire = objectOf({
  schema_version: stringType,
  rasterized_pages_accepted: booleanType,
  text_search_loss_accepted: booleanType,
  accessibility_loss_accepted: booleanType,
  annotation_loss_accepted: booleanType,
  form_loss_accepted: booleanType,
  signature_invalidation_accepted: booleanType,
  encryption_change_accepted: booleanType,
});

const normalizedTopLeftRectWire = objectOf({
  x: numberType,
  y: numberType,
  width: numberType,
  height: numberType,
});

const redactionRegionInputWire = objectOf({
  id: stringType,
  page_index: u32Type,
  normalized_top_left_rect: normalizedTopLeftRectWire,
  source: stringType,
});

// Form taslağı yazımı (Faz 3); bkz. `FormFieldEdit` (src-tauri/src/forms/fill.rs).
// Kurallar backend'de de uygulanır; burada yalnız biçim denetlenir.
const FORM_TEXT_MAX_LENGTH = 32768;
const formFieldEdit = objectOf(
  {
    pageIndex: u32Type,
    annotIndex: u32Type,
    fieldName: Object.freeze({ type: "string", minLength: 1, maxLength: FORM_TEXT_MAX_LENGTH }),
    kind: Object.freeze({ type: "string", enum: Object.freeze(["text", "checkbox", "radio", "choice"]) }),
  },
  {
    text: Object.freeze({ type: "string", maxLength: FORM_TEXT_MAX_LENGTH }),
    checked: booleanType,
    selected: Object.freeze({ type: "array", items: u32Type }),
  },
  (edit) => {
    const present = ["text", "checked", "selected"].filter((key) => edit[key] !== undefined);
    const expected = { text: ["text"], checkbox: ["checked"], radio: [], choice: ["selected"] }[edit.kind];
    return present.length === expected.length && present.every((key, index) => key === expected[index])
      ? null
      : `form edit of kind ${edit.kind} must carry exactly: ${expected.join(", ") || "no value"}`;
  },
);

// Form alanı tasarımı (form-authoring-plan.md); bkz. `FormAuthorOp`
// (src-tauri/src/forms/author.rs). Kurallar backend'de de uygulanır.
const FORM_HEX_COLOR_PATTERN = /^#[0-9A-Fa-f]{6}$/;
const FORM_DATE_FORMAT_PATTERN = /^[A-Za-z0-9 ./:,-]{1,64}$/;
const FORM_CONTROL_CHAR_PATTERN = /[\u0000-\u001F\u007F]/;
const formLabelType = Object.freeze({ type: "string", minLength: 1, maxLength: 1024 });
const formOptionsType = Object.freeze({ type: "array", items: formLabelType });
const formDateFormatType = Object.freeze({ type: "string", minLength: 1, maxLength: 64 });
const pageTabOrderType = enumOf("R", "C", "S", "A", "W");
const formBorderStyleType = enumOf("solid", "dashed", "beveled", "inset", "underline");
const formFontFamilyType = enumOf("Helv", "TiRo", "Cour");
const duplicateNamingType = enumOf("unique", "linked");

const newFormField = objectOf(
  {
    kind: enumOf(
      "text",
      "checkbox",
      "radio",
      "combo",
      "list",
      "push_button",
      "signature",
      "date",
    ),
  },
  {
    multiline: booleanType,
    group: formLabelType,
    export: formLabelType,
    options: formOptionsType,
    editable: booleanType,
    multi: booleanType,
    caption: formLabelType,
    format: formDateFormatType,
  },
  (field) => {
    const allowed = {
      text: ["multiline"],
      checkbox: [],
      radio: ["group", "export"],
      combo: ["options", "editable"],
      list: ["options", "multi"],
      push_button: ["caption"],
      signature: [],
      date: ["format"],
    }[field.kind];
    const present = [
      "multiline",
      "group",
      "export",
      "options",
      "editable",
      "multi",
      "caption",
      "format",
    ].filter((key) => field[key] !== undefined);
    if (present.length !== allowed.length || !allowed.every((key) => present.includes(key))) {
      return `form field of kind ${field.kind} must carry exactly: ${allowed.join(", ") || "nothing else"}`;
    }
    if (field.kind === "push_button" && FORM_CONTROL_CHAR_PATTERN.test(field.caption)) {
      return "push_button caption must not contain control characters";
    }
    if (field.kind === "date" && !FORM_DATE_FORMAT_PATTERN.test(field.format)) {
      return "date format must contain only ASCII date format characters";
    }
    return null;
  },
);

const fieldAppearancePatch = objectOf(
  {},
  {
    borderColor: Object.freeze({ type: "string", maxLength: 7 }),
    fillColor: Object.freeze({ type: "string", maxLength: 7 }),
    borderWidth: Object.freeze({ type: "number", min: 0, max: 12 }),
    borderStyle: formBorderStyleType,
    fontFamily: formFontFamilyType,
    fontSize: Object.freeze({ type: "number", min: 0, max: 72 }),
    textColor: Object.freeze({ type: "string", minLength: 7, maxLength: 7 }),
  },
  (appearance) => {
    if (
      appearance.borderColor !== undefined &&
      appearance.borderColor !== "" &&
      !FORM_HEX_COLOR_PATTERN.test(appearance.borderColor)
    ) {
      return "borderColor must be empty or #RRGGBB";
    }
    if (
      appearance.fillColor !== undefined &&
      appearance.fillColor !== "" &&
      !FORM_HEX_COLOR_PATTERN.test(appearance.fillColor)
    ) {
      return "fillColor must be empty or #RRGGBB";
    }
    if (
      appearance.fontSize !== undefined &&
      appearance.fontSize !== 0 &&
      (appearance.fontSize < 4 || appearance.fontSize > 72)
    ) {
      return "fontSize must be 0 (auto) or between 4 and 72";
    }
    if (
      appearance.textColor !== undefined &&
      !FORM_HEX_COLOR_PATTERN.test(appearance.textColor)
    ) {
      return "textColor must be #RRGGBB";
    }
    return null;
  },
);

const formFieldPropsPatch = objectOf(
  {},
  {
    name: formLabelType,
    tooltip: Object.freeze({ type: "string", maxLength: 1024 }),
    required: booleanType,
    readOnly: booleanType,
    multiline: booleanType,
    maxLen: u32Type,
    options: formOptionsType,
    caption: Object.freeze({ type: "string", maxLength: 1024 }),
    dateFormat: Object.freeze({ type: "string", maxLength: 64 }),
    appearance: fieldAppearancePatch,
  },
  (props) => {
    if (props.caption !== undefined && FORM_CONTROL_CHAR_PATTERN.test(props.caption)) {
      return "caption must not contain control characters";
    }
    if (
      props.dateFormat !== undefined &&
      props.dateFormat !== "" &&
      !FORM_DATE_FORMAT_PATTERN.test(props.dateFormat)
    ) {
      return "dateFormat must be empty or ASCII date format characters";
    }
    return null;
  },
);
// Mirrors `document_structure::metadata::DocumentMetadataEdit`.
const documentMetadataEdit = objectOf({
  title: stringType,
  author: stringType,
  subject: stringType,
  keywords: stringType,
  creator: stringType,
  producer: stringType,
});
// Mirrors `document_structure::labels::PageLabelRange`.
const pageLabelRange = objectOf({
  startPage: u32Type,
  style: Object.freeze({
    type: "string",
    enum: Object.freeze(["decimal", "upper_roman", "lower_roman", "upper_alpha", "lower_alpha", "none"]),
  }),
  prefix: Object.freeze({ type: "string", maxLength: 1024 }),
  firstNumber: Object.freeze({ type: "number", integer: true, min: 1, max: 4_294_967_295 }),
});
// Mirrors `document_structure::outline::OutlineEditNode`; `children` refers back to the node schema.
const outlineEditNode = {
  type: "object",
  required: {
    title: Object.freeze({ type: "string", minLength: 1, maxLength: 1024 }),
  },
  optional: Object.freeze({
    source: nullable(objectOf({ path: arrayOf(u32Type), title: stringType })),
    pageIndex: nullable(u32Type),
  }),
  unknownKeys: "reject",
  validate: null,
};
outlineEditNode.required.children = arrayOf(outlineEditNode);
Object.freeze(outlineEditNode.required);
Object.freeze(outlineEditNode);

// Mirrors `a11y_tagging::AutoTagRequest`: only the document language, never guessed.
const autoTagRequest = objectOf({}, {
  language: nullable(Object.freeze({ type: "string", maxLength: 35 })),
});

// Mirrors `a11y_tagging::reading_order::ReadingOrderEdit`: adjacent sibling swaps and page tab
// orders. Element ids are "<object> <generation>"; the structure root is "root".
const structureElementId = Object.freeze({ type: "string", minLength: 3, maxLength: 24 });
const readingOrderEdit = objectOf({}, {
  moves: arrayOf(objectOf({
    parent: structureElementId,
    first: structureElementId,
    second: structureElementId,
  })),
  tabs: arrayOf(objectOf({
    pageIndex: u32Type,
    order: Object.freeze({ type: "string", enum: Object.freeze(["S", "R", "C"]) }),
  })),
});

// Mirrors `page_boxes::PageBoxEdit`: the pages (physical, 0-based) and one change per box. A
// spec is tagged by `kind`; margins and rectangles are in the page's displayed frame before the
// edit (see `page_boxes.rs`); values are user units. MediaBox is not editable.
const PAGE_BOX_SPEC_FIELDS = Object.freeze({
  margins: Object.freeze(["top", "right", "bottom", "left"]),
  normalized: Object.freeze(["x", "y", "width", "height"]),
  contentBounds: Object.freeze(["margin"]),
  clear: Object.freeze([]),
});
const pageBoxMarginType = Object.freeze({ type: "number", min: -1_000_000, max: 1_000_000 });
const pageBoxSpec = objectOf(
  { kind: enumOf("margins", "normalized", "contentBounds", "clear") },
  {
    top: pageBoxMarginType,
    right: pageBoxMarginType,
    bottom: pageBoxMarginType,
    left: pageBoxMarginType,
    x: unitIntervalType,
    y: unitIntervalType,
    width: unitExtentType,
    height: unitExtentType,
    margin: Object.freeze({ type: "number", min: 0, max: 1000 }),
  },
  (spec) => {
    const fields = PAGE_BOX_SPEC_FIELDS[spec.kind];
    const keys = Object.keys(spec).filter((key) => key !== "kind");
    if (!(fields.every((key) => keys.includes(key)) && keys.every((key) => fields.includes(key)))) {
      return `${spec.kind} spec must carry exactly: ${fields.join(", ") || "nothing"}`;
    }
    if (spec.kind === "normalized" && (spec.x + spec.width > 1 + NORMALIZED_RECT_EPSILON || spec.y + spec.height > 1 + NORMALIZED_RECT_EPSILON)) {
      return "normalized rect must stay inside the unit page square";
    }
    return null;
  },
);
const pageBoxEdit = objectOf(
  {
    pages: arrayOf(u32Type),
    changes: arrayOf(objectOf({ box: enumOf("crop", "bleed", "trim", "art"), spec: pageBoxSpec })),
  },
  {},
  (edit) => {
    if (edit.pages.length === 0 || edit.pages.length > 10_000) return "pages must list 1 to 10000 pages";
    if (new Set(edit.pages).size !== edit.pages.length) return "pages must not repeat";
    if (edit.changes.length === 0 || edit.changes.length > 4) return "changes must list 1 to 4 boxes";
    if (new Set(edit.changes.map((change) => change.box)).size !== edit.changes.length) return "a box may change once";
    return null;
  },
);
const pageBoxInspectRequest = objectOf({ pages: arrayOf(u32Type) }, { edit: pageBoxEdit }, (request) =>
  request.pages.length > 10_000 ? "pages must list at most 10000 pages" : null);

// Mirrors `page_marks::PageMarkOp` (tagged by `op`). `spec` takes the union of the spec fields;
// the op's validator requires exactly the fields of its own spec.
const markColorType = Object.freeze({ type: "string", minLength: 7, maxLength: 7 });
const markTextType = Object.freeze({ type: "string", maxLength: 1024 });
const opacityType = Object.freeze({ type: "number", min: 0.01, max: 1 });
const pageMarkKindType = Object.freeze({
  type: "string",
  enum: Object.freeze(["header_footer", "watermark", "background"]),
});
const PAGE_MARK_SPEC_FIELDS = Object.freeze({
  header_footer: Object.freeze(["texts", "fontSize", "color", "margins", "startNumber", "date"]),
  watermark: Object.freeze(["text", "fontSize", "color", "opacity", "rotation", "offset", "behind"]),
  background: Object.freeze(["color", "opacity"]),
});
const pageMarkSpec = objectOf({}, {
  texts: arrayOf(markTextType),
  text: markTextType,
  fontSize: Object.freeze({ type: "number", min: 0, max: 500 }),
  color: markColorType,
  margins: tupleOf(numberType, numberType, numberType, numberType),
  startNumber: u32Type,
  date: objectOf({ year: i32Type, month: u32Type, day: u32Type }),
  opacity: opacityType,
  rotation: numberType,
  offset: tupleOf(numberType, numberType),
  behind: booleanType,
});
const pageMarkOp = objectOf(
  {
    op: Object.freeze({ type: "string", enum: Object.freeze(["header_footer", "watermark", "background", "remove"]) }),
  },
  {
    spec: pageMarkSpec,
    replace: booleanType,
    kinds: arrayOf(pageMarkKindType),
  },
  (op) => {
    if (op.op === "remove") {
      return op.kinds !== undefined && op.spec === undefined && op.replace === undefined
        ? null
        : "remove op must carry exactly: kinds";
    }
    if (op.spec === undefined || op.replace === undefined || op.kinds !== undefined) {
      return `${op.op} op must carry exactly: spec, replace`;
    }
    const fields = PAGE_MARK_SPEC_FIELDS[op.op];
    const keys = Object.keys(op.spec);
    return fields.every((key) => keys.includes(key)) && keys.every((key) => fields.includes(key))
      ? null
      : `${op.op} spec must carry exactly: ${fields.join(", ")}`;
  },
);

// Mirrors `document_security::SecurityOp` (tagged by `op`).
const permissionSet = objectOf({
  print: Object.freeze({ type: "string", enum: Object.freeze(["none", "low_resolution", "high_resolution"]) }),
  modify: booleanType,
  copy: booleanType,
  annotate: booleanType,
  fillForms: booleanType,
  assemble: booleanType,
});
const securityPasswordType = Object.freeze({ type: "string", maxLength: 127 });
const securityOp = objectOf(
  { op: Object.freeze({ type: "string", enum: Object.freeze(["protect", "remove"]) }) },
  {
    settings: objectOf({
      userPassword: securityPasswordType,
      ownerPassword: securityPasswordType,
      method: Object.freeze({ type: "string", enum: Object.freeze(["aes256", "aes128", "rc4_128"]) }),
      permissions: permissionSet,
      encryptMetadata: booleanType,
    }),
  },
  (op) => ((op.op === "protect") === (op.settings !== undefined)
    ? null
    : "protect op must carry settings; remove op must not"),
);

// Mirrors `pdf_optimizer::OptimizeSettings`; the backend also checks the ranges.
const optimizePpiType = Object.freeze({ type: "number", min: 9, max: 2400 });
const optimizeImageCompression = objectOf(
  { kind: Object.freeze({ type: "string", enum: Object.freeze(["jpeg", "flate", "retain"]) }) },
  { quality: Object.freeze({ type: "number", integer: true, min: 1, max: 100 }) },
  (compression) => ((compression.kind === "jpeg") === (compression.quality !== undefined)
    ? null
    : "jpeg compression must carry quality; flate and retain must not"),
);
const optimizeImageSettings = objectOf({
  downsample: booleanType,
  targetPpi: optimizePpiType,
  abovePpi: optimizePpiType,
  compression: optimizeImageCompression,
});
const optimizeSettings = objectOf({
  color: optimizeImageSettings,
  gray: optimizeImageSettings,
  removeUnusedXobjects: booleanType,
  discardThumbnails: booleanType,
  discardAlternateImages: booleanType,
  flateUnencoded: booleanType,
  objectStreams: booleanType,
});

// Mirrors `batch::BatchOperation`: one tagged operation, typed settings only.
const batchOperation = objectOf(
  {
    kind: Object.freeze({
      type: "string",
      enum: Object.freeze(["optimize", "export_document", "export_text", "export_images", "security"]),
    }),
  },
  {
    settings: optimizeSettings,
    format: stringType,
    dpi: Object.freeze({ type: "number", min: 1, max: 2400 }),
    op: securityOp,
  },
  (operation) => {
    const fields = {
      optimize: ["settings"],
      export_document: ["format"],
      export_text: ["format"],
      export_images: ["format", "dpi"],
      security: ["op"],
    }[operation.kind];
    const formats = {
      export_document: ["docx", "pptx", "html", "rtf", "md"],
      export_text: ["txt", "md"],
      export_images: ["png", "jpeg"],
    }[operation.kind];
    const present = ["settings", "format", "dpi", "op"].filter((key) => operation[key] !== undefined);
    if (present.length !== fields.length || !fields.every((key) => present.includes(key))) {
      return `batch operation ${operation.kind} must carry exactly: ${fields.join(", ")}`;
    }
    if (formats && !formats.includes(operation.format)) {
      return `batch operation ${operation.kind} format must be one of: ${formats.join(", ")}`;
    }
    return null;
  },
);
const batchRequest = objectOf({
  inputs: Object.freeze({ type: "array", items: stringType, maxItems: 500 }),
  operation: batchOperation,
  outputDir: stringType,
  conflictPolicy: Object.freeze({ type: "string", enum: Object.freeze(["number", "skip", "overwrite"]) }),
});

const formAuthorOp = objectOf(
  {
    op: enumOf(
      "add",
      "delete",
      "move",
      "set_props",
      "duplicate",
      "set_page_tab_order",
      "reorder_page_widgets",
    ),
    pageIndex: u32Type,
  },
  {
    normalizedRect: normalizedPageRect,
    field: newFormField,
    name: Object.freeze({ type: "string", minLength: 1, maxLength: 255, nullable: true }),
    annotIndex: u32Type,
    fieldName: formLabelType,
    props: formFieldPropsPatch,
    targetPages: Object.freeze({ type: "array", items: u32Type, maxItems: 500 }),
    naming: duplicateNamingType,
    tabOrder: nullable(pageTabOrderType),
    widgetAnnotIndices: Object.freeze({ type: "array", items: u32Type, maxItems: 2000 }),
  },
  (op) => {
    const required = {
      add: ["normalizedRect", "field"],
      delete: ["annotIndex", "fieldName"],
      move: ["annotIndex", "fieldName", "normalizedRect"],
      set_props: ["annotIndex", "fieldName", "props"],
      duplicate: ["annotIndex", "fieldName", "targetPages", "naming"],
      set_page_tab_order: ["tabOrder"],
      reorder_page_widgets: ["widgetAnnotIndices"],
    }[op.op];
    const optional = op.op === "add" ? ["name"] : [];
    const present = [
      "normalizedRect",
      "field",
      "name",
      "annotIndex",
      "fieldName",
      "props",
      "targetPages",
      "naming",
      "tabOrder",
      "widgetAnnotIndices",
    ].filter((key) => op[key] !== undefined);
    const ok =
      required.every((key) => present.includes(key)) &&
      present.every((key) => required.includes(key) || optional.includes(key));
    if (!ok) {
      return `form op ${op.op} must carry exactly: ${required.join(", ")}`;
    }
    if (op.op === "duplicate") {
      if (op.targetPages.length === 0) {
        return "duplicate targetPages must not be empty";
      }
      if (new Set(op.targetPages).size !== op.targetPages.length) {
        return "duplicate targetPages must not contain duplicates";
      }
      if (op.targetPages.includes(op.pageIndex)) {
        return "duplicate targetPages must not include source pageIndex";
      }
    }
    if (op.op === "reorder_page_widgets") {
      if (op.widgetAnnotIndices.length === 0) {
        return "reorder_page_widgets widgetAnnotIndices must not be empty";
      }
      if (new Set(op.widgetAnnotIndices).size !== op.widgetAnnotIndices.length) {
        return "reorder_page_widgets widgetAnnotIndices must not contain duplicates";
      }
    }
    return null;
  },
);

const splitMaxBytesType = Object.freeze({
  type: "number",
  integer: true,
  min: 10 * 1024,
  max: 2 * 1024 * 1024 * 1024,
});
const compareModeType = enumOf("text", "visual", "both");

const padesSigningLevelType = enumOf("pades_b_b", "pades_b_t", "pades_b_l_t", "pades_b_l_t_a");

// Mirrors `signature_trust::settings::CustomTrustAnchor` (G4). Public X.509 cert metadata + DER only.
const customTrustAnchorWire = objectOf({
  id: Object.freeze({ type: "string", minLength: 1, maxLength: 64 }),
  label: Object.freeze({ type: "string", minLength: 1, maxLength: 128 }),
  fingerprint_sha256: Object.freeze({ type: "string", minLength: 64, maxLength: 64 }),
  subject: Object.freeze({ type: "string", maxLength: 256 }),
  not_before: Object.freeze({ type: "string", maxLength: 64 }),
  not_after: Object.freeze({ type: "string", maxLength: 64 }),
  der_b64: Object.freeze({ type: "string", minLength: 1, maxLength: 131_072 }),
});

// Mirrors `signature_ltv::settings::TsaEndpointConfig` (G5). User-configured HTTPS TSA only.
const tsaEndpointConfigWire = objectOf({
  id: Object.freeze({ type: "string", minLength: 1, maxLength: 64 }),
  label: Object.freeze({ type: "string", minLength: 1, maxLength: 128 }),
  url: Object.freeze({ type: "string", minLength: 1, maxLength: 2048 }),
  timeout_secs: Object.freeze({ type: "number", integer: true, min: 1, max: 30 }),
  enabled: booleanType,
});

// Mirrors `SignatureSettings { trust: SignatureTrustSettings, ltv: SignatureLtvSettings }` (G4/G5).
const signatureSettingsWire = objectOf({
  trust: objectOf({
    use_platform_trust_store: booleanType,
    custom_trust_anchors_pem: Object.freeze({
      type: "array",
      items: customTrustAnchorWire,
      maxItems: 64,
    }),
  }),
  ltv: objectOf({
    tsa_endpoints: Object.freeze({
      type: "array",
      items: tsaEndpointConfigWire,
      maxItems: 32,
    }),
    default_tsa_id: nullable(Object.freeze({ type: "string", minLength: 1, maxLength: 64 })),
    offline_only: booleanType,
    allow_revocation_network: booleanType,
    allow_http_for_ocsp_crl: booleanType,
  }),
});

const command = (name, required = {}, optional = {}, validate = null) =>
  Object.freeze({
    command: name,
    payload: objectOf(required, optional, validate),
  });

// Raw `tauri::ipc::Response` bodies (ArrayBuffer); errors remain JSON.
const binaryRenderFrameResponse = Object.freeze({
  type: "binary",
  format: "render-frame/1",
  decode: decodeRenderFrame,
});
// `read_image_file` reuses render-frame/1; its page/generation/request ID
// fields are fixed placeholders, so only the image dimensions and pixels
// are exposed.
const binaryImageFrameResponse = Object.freeze({
  type: "binary",
  format: "render-frame/1",
  decode: (raw) => {
    const { width, height, data } = decodeRenderFrame(raw);
    return { width, height, data };
  },
});
const withResponse = (contract, response) =>
  Object.freeze({ ...contract, response });

const commandWithoutPayload = (name) =>
  Object.freeze({
    command: name,
    payload: null,
  });

export const CONTRACTS = Object.freeze({
  openDocumentSession: command("open_document_session", {
    path: stringType,
  }),
  authenticateDocumentSession: command("authenticate_document_session", {
    sessionId: renderIdentifierType,
    password: stringType,
  }),
  getDocumentSessionSnapshot: command("get_document_session_snapshot", {
    sessionId: renderIdentifierType,
  }),
  getActiveDocumentSessionSnapshot: commandWithoutPayload(
    "get_active_document_session_snapshot",
  ),
  probeCandidateRender: command("probe_candidate_render", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  recoverDocumentSession: command("recover_document_session", {
    sessionId: renderIdentifierType,
  }),
  cancelSessionJob: command("cancel_session_job", {
    sessionId: renderIdentifierType,
    jobId: renderIdentifierType,
  }),
  exportSessionPageToImage: command("export_session_page_to_image", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
    targetPath: stringType,
    format: Object.freeze({ type: "string", enum: Object.freeze(["png", "jpeg"]) }),
  }),
  exportSessionPagesAsImages: command("export_session_pages_as_images", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pages: arrayOf(u32Type),
    outputDir: stringType,
    format: Object.freeze({ type: "string", enum: Object.freeze(["png", "jpeg"]) }),
    dpi: numberType,
    // false: an existing file with a planned name fails the job with
    // SESSION_JOB_OUTPUT_CONFLICT and `conflictingNames`; nothing is written.
    overwrite: booleanType,
  }),
  exportSessionEmbeddedImages: command("export_session_embedded_images", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    // Empty: every page.
    pages: arrayOf(u32Type),
    outputDir: stringType,
    overwrite: booleanType,
  }),
  exportSessionXfdf: command(
    "export_session_xfdf",
    {
      jobId: renderIdentifierType,
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
      includeComments: booleanType,
      includeFields: booleanType,
      targetPath: stringType,
    },
    {
      format: enumOf("xfdf", "fdf"),
    },
  ),
  importSessionXfdf: command("import_session_xfdf", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    sourcePath: stringType,
  }),
  exportSessionTextContent: command("export_session_text_content", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pages: arrayOf(u32Type),
    format: stringType,
  }),
  // Structured per-page PDFium text extraction inside the ephemeral job worker; `pages` empty
  // extracts all pages, non-empty preserves requested order and keeps scanned/blank pages as "".
  extractSessionPagesText: command("extract_session_pages_text", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pages: arrayOf(u32Type),
  }),
  // Rust writes the file through document_io::write_atomically; the target must be .txt or .md.
  exportSessionTextToFile: command("export_session_text_to_file", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pages: arrayOf(u32Type),
    format: stringType,
    targetPath: stringType,
  }),
  // PdfCraft's writers in the job worker; the target is published atomically.
  exportSessionDocument: command("export_session_document", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pages: arrayOf(u32Type),
    format: Object.freeze({ type: "string", enum: Object.freeze(["docx", "pptx", "html", "rtf", "md"]) }),
    targetPath: stringType,
  }),
  // Notes from the document's PDF annotations, read with PDFium in the job worker; the target
  // (.md/.txt) is published atomically. Options carry no free text: only the time zone offset
  // of the "created at" line.
  exportSessionNotesMarkdown: command("export_session_notes_markdown", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    targetPath: stringType,
    options: objectOf({}, {
      utcOffsetMinutes: Object.freeze({ type: "number", integer: true, min: -720, max: 840 }),
    }),
  }),
  saveSessionSecurityCopy: command("save_session_security_copy", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    op: securityOp,
    targetPath: stringType,
  }),
  saveSessionOptimizedCopy: command("save_session_optimized_copy", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    settings: optimizeSettings,
    targetPath: stringType,
  }),
  printSessionPdf: command(
    "print_session_pdf",
    {
      jobId: renderIdentifierType,
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
    },
    {
      pageRange: nullable(arrayOf(u32Type)),
      layout: nullable(printLayoutWire),
    },
  ),
  runSessionPdfXReadinessCheck: command("run_session_pdf_x_readiness_check", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    requestId: renderIdentifierType,
    target: Object.freeze({ type: "string", enum: Object.freeze(["PDF/X-4"]) }),
  }),
  inspectSessionPrintResources: command("inspect_session_print_resources", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    physicalPageIndex: u32Type,
    requestId: renderIdentifierType,
  }),
  generateSessionRgbDerivedCoveragePreview: command("generate_session_rgb_derived_coverage_preview", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    physicalPageIndex: u32Type,
    requestId: renderIdentifierType,
    thresholdPercent: numberType,
    scale: numberType,
  }),
  generateSessionRgbDerivedProcessPreview: command("generate_session_rgb_derived_process_preview", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    physicalPageIndex: u32Type,
    requestId: renderIdentifierType,
    scale: numberType,
  }),
  extractSessionPages: command("extract_session_pages", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndices: arrayOf(u32Type),
    targetPath: stringType,
  }),
  discardCandidateSession: command("discard_candidate_session", {
    sessionId: renderIdentifierType,
  }),
  getSessionPageCount: command("get_session_page_count", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  getSessionPageSizes: command("get_session_page_sizes", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  getSessionPdfOutline: command("get_session_pdf_outline", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  getSessionPdfMetadata: command("get_session_pdf_metadata", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  getSessionStructureTree: command("get_session_structure_tree", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  auditSessionAccessibility: command("audit_session_accessibility", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  searchSessionPdfText: command("search_session_pdf_text", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    query: stringType,
  }),
  getSessionPageTextLayout: command("get_session_page_text_layout", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
  }),
  retrySessionPage: command("retry_session_page", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
  }),
  renderSessionPage: withResponse(command(
    "render_session_page",
    {
      sessionId: renderIdentifierType,
      pageIndex: u32Type,
      scale: renderScaleType,
      rotation: i32Type,
      contentGeneration: safeIntegerType,
      requestId: renderIdentifierType,
    },
    {},
    (value) =>
      [0, 90, 180, 270].includes(value.rotation)
        ? null
        : "rotation must be 0, 90, 180, or 270",
  ), binaryRenderFrameResponse),
  renderSessionThumbnail: withResponse(command(
    "render_session_thumbnail",
    {
      sessionId: renderIdentifierType,
      pageIndex: u32Type,
      targetWidth: renderTargetWidthType,
      contentGeneration: safeIntegerType,
      requestId: renderIdentifierType,
      scope: renderScopeType,
    },
    {},
    (value) =>
      value.scope === "sidebar_thumbnail" ||
      value.scope === "organizer_thumbnail"
        ? null
        : "thumbnail consumer scope must be sidebar_thumbnail or organizer_thumbnail",
  ), binaryRenderFrameResponse),
  setActiveSessionRenderDocument: command(
    "set_active_session_render_document",
    {
      sessionId: nullable(renderIdentifierType),
      contentGeneration: safeIntegerType,
    },
  ),
  cancelSessionRenderRequest: command("cancel_session_render_request", {
    sessionId: renderIdentifierType,
    pageIndex: u32Type,
    contentGeneration: safeIntegerType,
    requestId: renderIdentifierType,
    scope: renderScopeType,
  }, {
    reason: renderCancelReasonType,
  }),
  rotateSessionPage: command("rotate_session_page", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
    degrees: i32Type,
  }),
  undoSessionMutation: command("undo_session_mutation", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  redoSessionMutation: command("redo_session_mutation", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  deleteSessionPages: command("delete_session_pages", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndices: arrayOf(u32Type),
  }),
  importSessionPages: command(
    "import_session_pages",
    {
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
      sourcePages: arrayOf(u32Type),
      atIndex: u32Type,
      replaceCount: u32Type,
    },
    { sourcePath: nullable(stringType) },
  ),
  reorderSessionPages: command("reorder_session_pages", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    newOrder: arrayOf(u32Type),
  }),
  insertSessionBlankPage: command("insert_session_blank_page", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    atIndex: u32Type,
    width: numberType,
    height: numberType,
  }),
  getSessionPageAnnotations: command("get_session_page_annotations", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
  }),
  getSessionFormInfo: command("get_session_form_info", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  getSessionPageFormFields: command("get_session_page_form_fields", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
  }),
  getSessionPageTabOrder: command("get_session_page_tab_order", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
  }),
  authorSessionFormFields: command("author_session_form_fields", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    ops: Object.freeze({ type: "array", items: formAuthorOp, maxItems: 200 }),
  }),
  detectSessionFormFields: command("detect_session_form_fields", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pages: arrayOf(u32Type),
  }),
  fillSessionFormFields: command("fill_session_form_fields", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    edits: Object.freeze({ type: "array", items: formFieldEdit }),
  }),
  resetSessionFormFields: command("reset_session_form_fields", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pages: arrayOf(u32Type),
  }),
  flattenSessionFormFields: command("flatten_session_form_fields", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pages: arrayOf(u32Type),
  }),
  addSessionAnnotation: command(
    "add_session_annotation",
    {
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
      pageIndex: u32Type,
      annotType: annotationTypeEnum,
      normalizedRect: normalizedPageRect,
      color: Object.freeze({ type: "string", minLength: 7, maxLength: 7 }),
    },
    {
      contents: nullable(
        Object.freeze({ type: "string", maxLength: ANNOTATION_TEXT_MAX_LENGTH }),
      ),
      // Ink only: strokes of display-space points, as `annotations::NormalizedPoint`.
      inkStrokes: nullable(arrayOf(arrayOf(objectOf({ x: numberType, y: numberType })))),
      options: nullable(annotationOptionsWire),
    },
    (payload) => {
      if (!ANNOTATION_HEX_COLOR_PATTERN.test(payload.color)) {
        return "color must be #RRGGBB";
      }
      if (
        payload.contents !== undefined &&
        payload.contents !== null &&
        ANNOTATION_TEXT_CONTROL_CHAR_PATTERN.test(payload.contents)
      ) {
        return "contents must not contain control characters";
      }
      const opts = payload.options ?? null;
      const points = opts?.points ?? null;
      if (payload.annotType === "Line" || payload.annotType === "Arrow") {
        if (!Array.isArray(points) || points.length !== 2) {
          return `${payload.annotType} requires options.points with exactly 2 points`;
        }
      } else if (payload.annotType === "Polygon") {
        if (
          !Array.isArray(points) ||
          points.length < 3 ||
          points.length > ANNOTATION_MAX_POLYGON_VERTICES
        ) {
          return `Polygon requires options.points with 3 to ${ANNOTATION_MAX_POLYGON_VERTICES} points`;
        }
      } else if (points !== null) {
        return "options.points is only allowed for Line, Arrow, and Polygon";
      }
      if (opts?.lineEnding != null && payload.annotType !== "Arrow") {
        return "options.lineEnding is only allowed for Arrow";
      }
      if (opts?.fontSize != null && payload.annotType !== "FreeText") {
        return "options.fontSize is only allowed for FreeText";
      }
      if (payload.annotType === "FreeText") {
        if (typeof payload.contents !== "string" || payload.contents.trim().length === 0) {
          return "FreeText requires non-empty contents";
        }
      }
      if (payload.annotType === "Stamp") {
        if (!opts?.stampName) {
          return "Stamp requires options.stampName";
        }
      } else if (opts?.stampName != null) {
        return "options.stampName is only allowed for Stamp";
      }
      return null;
    },
  ),
  addSessionAnnotationReply: command(
    "add_session_annotation_reply",
    {
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
      pageIndex: u32Type,
      parentAnnotId: Object.freeze({ type: "string", minLength: 1, maxLength: 256 }),
      contents: Object.freeze({
        type: "string",
        minLength: 1,
        maxLength: ANNOTATION_TEXT_MAX_LENGTH,
      }),
    },
    {
      author: nullable(
        Object.freeze({ type: "string", maxLength: ANNOTATION_AUTHOR_MAX_LENGTH }),
      ),
    },
    (payload) => {
      if (payload.parentAnnotId.trim().length === 0) {
        return "parentAnnotId must not be empty";
      }
      if (payload.contents.trim().length === 0) {
        return "contents must not be empty";
      }
      if (ANNOTATION_TEXT_CONTROL_CHAR_PATTERN.test(payload.contents)) {
        return "contents must not contain control characters";
      }
      if (
        payload.author !== undefined &&
        payload.author !== null &&
        ANNOTATION_AUTHOR_CONTROL_CHAR_PATTERN.test(payload.author)
      ) {
        return "author must not contain control characters";
      }
      return null;
    },
  ),
  deleteSessionAnnotation: command("delete_session_annotation", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
    annotId: stringType,
  }),
  updateSessionMetadata: command("update_session_metadata", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    metadata: documentMetadataEdit,
  }),
  setSessionPageLabels: command("set_session_page_labels", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    ranges: arrayOf(pageLabelRange),
  }),
  applySessionPageMarks: command("apply_session_page_marks", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    op: pageMarkOp,
    pages: arrayOf(u32Type),
  }),
  setSessionOutline: command("set_session_outline", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    tree: arrayOf(outlineEditNode),
  }),
  getSessionPageBoxes: command("get_session_page_boxes", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    request: pageBoxInspectRequest,
  }),
  setSessionPageBoxes: command("set_session_page_boxes", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    edit: pageBoxEdit,
  }),
  getSessionReadingOrder: command("get_session_reading_order", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  setSessionReadingOrder: command("set_session_reading_order", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    edit: readingOrderEdit,
  }),
  autoTagSession: command("auto_tag_session", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    request: autoTagRequest,
  }),
  getSessionPageLabels: command("get_session_page_labels", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  saveDocumentSession: command("save_document_session", {
    sessionId: renderIdentifierType,
    expectedStateRevision: safeIntegerType,
  }),
  saveDocumentSessionAs: command("save_document_session_as", {
    sessionId: renderIdentifierType,
    targetPath: stringType,
    expectedStateRevision: safeIntegerType,
  }),
  beginSessionTransition: command("begin_session_transition", {
    sessionId: renderIdentifierType,
    kind: transitionKindType,
  }),
  saveTransition: command("save_transition", {
    token: renderIdentifierType,
    targetPath: nullable(stringType),
  }),
  discardTransition: command("discard_transition", {
    token: renderIdentifierType,
  }),
  cancelTransition: command("cancel_transition", {
    token: renderIdentifierType,
  }),
  prepareCandidateActivation: command("prepare_candidate_activation", {
    candidateSessionId: renderIdentifierType,
    previousSessionId: nullable(renderIdentifierType),
    previousTransitionToken: nullable(renderIdentifierType),
  }, {}, (value) =>
    (value.previousSessionId === null) !== (value.previousTransitionToken === null)
      ? "previousSessionId and previousTransitionToken must both be null or both be strings"
      : null),
  commitCandidateActivation: command("commit_candidate_activation", {
    activationToken: renderIdentifierType,
  }),
  rollbackCandidateActivation: command("rollback_candidate_activation", {
    activationToken: renderIdentifierType,
  }),
  closeAllDocumentSessions: commandWithoutPayload("close_all_document_sessions"),
  readImageFile: withResponse(command("read_image_file", {
    path: stringType,
    rotation: i32Type,
    flipH: booleanType,
    flipV: booleanType,
  }), binaryImageFrameResponse),
  convertAndSaveImage: command("convert_and_save_image", {
    sourcePath: stringType,
    targetPath: stringType,
    format: stringType,
    rotation: i32Type,
    flipH: booleanType,
    flipV: booleanType,
  }),
  createPdfFromImages: command("create_pdf_from_images", {
    sourcePaths: arrayOf(stringType),
    targetPath: stringType,
    // Mirrors `images_to_pdf::ImagesToPdfOptions`.
    options: objectOf({
      pageSize: Object.freeze({ type: "string", enum: Object.freeze(["image", "a4", "letter"]) }),
      margin: Object.freeze({ type: "number", min: 0, max: 144 }),
    }),
  }),
  mergeSessionPdfs: command("merge_session_pdfs", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    additionalPaths: arrayOf(stringType),
    targetPath: stringType,
  }),
  // Read-only: Rust copies otherPath into the job directory and compares text and/or visual regions in the job worker.
  compareSessionPdf: command(
    "compare_session_pdf",
    {
      jobId: renderIdentifierType,
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
      otherPath: stringType,
      currentIsOld: booleanType,
    },
    {
      mode: compareModeType,
    },
  ),
  splitSessionPdf: command("split_session_pdf", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    ranges: arrayOf(tupleOf(u32Type, u32Type)),
    outputDir: stringType,
    // See exportSessionPagesAsImages.
    overwrite: booleanType,
  }),
  splitSessionPdfBySize: command("split_session_pdf_by_size", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    maxBytes: splitMaxBytesType,
    outputDir: stringType,
    // See exportSessionPagesAsImages.
    overwrite: booleanType,
  }),
  detectScannedPages: command("detect_scanned_pages", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  getAvailableOcrLanguages: command(
    "get_available_ocr_languages",
    {},
    {
      forceRefresh: booleanType,
    },
  ),
  runOcrOnPage: command("run_ocr_on_page", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
    lang: stringType,
  }),
  exportAsSearchablePdf: command("export_as_searchable_pdf", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    outputPath: stringType,
    lang: stringType,
    pages: nullable(arrayOf(u32Type)),
  }),

  configureAiEndpoint: command("configure_ai_endpoint", {
    url: stringType,
    remoteApproved: booleanType,
    privateNetworkApproved: booleanType,
  }),
  previewAiEndpoint: command("preview_ai_endpoint", {
    url: stringType,
  }),
  getAiEndpointStatus: commandWithoutPayload("get_ai_endpoint_status"),
  clearAiEndpointConfig: commandWithoutPayload("clear_ai_endpoint_config"),
  cancelAiRequest: command(
    "cancel_ai_request",
    { requestId: stringType },
    {
      sessionId: nullable(renderIdentifierType),
      expectedContentGeneration: nullable(safeIntegerType),
      callerAttemptId: nullable(stringType),
    },
  ),

  buildSemanticIndex: command("build_semantic_index", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    chunkSize: usizeType,
    chunkOverlap: usizeType,
    embedModel: stringType,
    requestId: stringType,
  }),
  semanticSearch: command("semantic_search", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    query: stringType,
    topK: usizeType,
    embedModel: stringType,
    expectedChunkSize: usizeType,
    expectedChunkOverlap: usizeType,
    requestId: stringType,
  }),
  queryDocumentRag: command("query_document_rag", {
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    prompt: stringType,
    history: arrayOf(chatMessage),
    llmModel: stringType,
    embedModel: stringType,
    expectedChunkSize: usizeType,
    expectedChunkOverlap: usizeType,
    requestId: stringType,
  }),
  summarizeSelectionOrPage: command("summarize_selection_or_page", {
    textContent: stringType,
    targetLength: stringType,
    llmModel: stringType,
    requestId: stringType,
    callerAttemptId: stringType,
  }),

  inspectPluginPackage: command("inspect_plugin_package", {
    packagePath: stringType,
  }),
  installPluginPackage: command("install_plugin_package", {
    packagePath: stringType,
    expectedDigest: stringType,
  }),
  grantPluginConsent: command("grant_plugin_consent", {
    pluginId: stringType,
    expectedPackageDigest: stringType,
    expectedPermissions: arrayOf(stringType),
  }),
  uninstallPlugin: command("uninstall_plugin", {
    pluginId: stringType,
  }),
  setPluginEnabled: command("set_plugin_enabled", {
    pluginId: stringType,
    enabled: booleanType,
  }),
  listInstalledPlugins: commandWithoutPayload("list_installed_plugins"),
  getPluginFeatureStatus: commandWithoutPayload("get_plugin_feature_status"),
  startPluginExecution: command("start_plugin_execution", {
    pluginId: stringType,
    hookName: stringType,
    payloadJson: stringType,
    executionId: stringType,
  }),
  cancelPluginExecution: command("cancel_plugin_execution", {
    executionId: stringType,
  }),
  getPluginExecutionStatus: command("get_plugin_execution_status", {
    executionId: stringType,
  }),
  scanBatchInputs: command("scan_batch_inputs", {
    paths: Object.freeze({ type: "array", items: stringType, maxItems: 5000 }),
    recursive: booleanType,
  }),
  startBatch: command("start_batch", { request: batchRequest }),
  cancelBatch: command("cancel_batch", { batchId: renderIdentifierType }),
  getBatchStatus: command("get_batch_status", { batchId: nullable(renderIdentifierType) }),
  revealBatchOutputDir: command("reveal_batch_output_dir", { batchId: renderIdentifierType }),

  inspectSessionSignatures: command("inspect_session_signatures", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  // Prompt 12: the user's own veraPDF checks the session snapshot copy against
  // PDF/UA-1 or PDF/UA-2 (experimental). No path, password or tool location crosses
  // this boundary; the backend resolves the launcher itself.
  runSessionVerapdfCheck: command("run_session_verapdf_check", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    profile: enumOf("ua1", "ua2"),
  }),
  // Signature settings (Prompt 11 G4/G5): trust anchors and user-configured TSA/LTV preferences.
  // Default mode is fail-closed offline; zero hardcoded TSA URLs, zero secret/key fields.
  getSignatureSettings: commandWithoutPayload("get_signature_settings"),
  saveSignatureSettings: command("save_signature_settings", {
    settings: signatureSettingsWire,
  }),
  importTrustAnchorFile: command(
    "import_trust_anchor_file",
    {
      filePath: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
    },
    {
      label: nullable(Object.freeze({ type: "string", maxLength: 128 })),
    },
  ),
  // PAdES B-LT / B-LTA incremental LTV upgrade (Prompt 11 G5): appends /DSS + /VRI (and
  // optionally /DocTimeStamp) to a copy of the session snapshot.
  enableSessionPadesLtv: command(
    "enable_session_pades_ltv",
    {
      jobId: renderIdentifierType,
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
      targetPath: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
    },
    {
      tsaEndpointId: nullable(Object.freeze({ type: "string", minLength: 1, maxLength: 64 })),
      addArchiveTimestamp: booleanType,
    },
  ),
  // PAdES signing (Prompt 11 G3/G5). The PKCS#12 password crosses this boundary once per
  // call and goes straight to the main-process broker; the PKCS#12 file is passed by path,
  // its bytes never enter the WebView. Validation errors name the field, never the value.
  inspectPkcs12SigningIdentity: command("inspect_pkcs12_signing_identity", {
    pkcs12Path: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
    password: Object.freeze({ type: "string", maxLength: 1024 }),
  }),
  createSessionPadesSignature: command(
    "create_session_pades_signature",
    {
      jobId: renderIdentifierType,
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
      pkcs12Path: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
      password: Object.freeze({ type: "string", maxLength: 1024 }),
      targetPath: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
    },
    {
      padesLevel: nullable(padesSigningLevelType),
      tsaEndpointId: nullable(Object.freeze({ type: "string", minLength: 1, maxLength: 64 })),
    },
  ),
  // G3b: macOS Keychain identities. No password crosses this boundary: the system asks for
  // authorization itself. The identity is the SHA-256 of its certificate (64 lowercase hex).
  listKeychainSigningIdentities: commandWithoutPayload("list_keychain_signing_identities"),
  createSessionPadesSignatureKeychain: command(
    "create_session_pades_signature_keychain",
    {
      jobId: renderIdentifierType,
      sessionId: renderIdentifierType,
      expectedContentGeneration: safeIntegerType,
      certificateSha256: Object.freeze({ type: "string", minLength: 64, maxLength: 64 }),
      targetPath: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
    },
    {
      padesLevel: nullable(padesSigningLevelType),
      tsaEndpointId: nullable(Object.freeze({ type: "string", minLength: 1, maxLength: 64 })),
    },
  ),
  inspectDocumentSanitization: command("inspect_document_sanitization", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    policySchemaVersion: stringType,
  }),
  executeDocumentSanitization: command("execute_document_sanitization", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    policy: sanitizationPolicyWire,
    targetPath: stringType,
  }),
  // A pattern is a regex, or a built-in Rust matcher by id (redaction::patterns: TC Kimlik
  // 10th/11th digit checksum, IBAN ISO 13616 + ISO 7064 Mod-97-10 checksum, card numbers with
  // a Luhn check, e-mail, phone, date, US SSN).
  scanSensitiveData: command("scan_sensitive_data", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    patterns: arrayOf(scanPatternSpec),
  }),
  planSecureRedaction: command("plan_secure_redaction", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    policy: secureRedactionPolicyWire,
    acknowledgements: redactionAcknowledgementsWire,
    regions: arrayOf(redactionRegionInputWire),
  }),
  executeSecureRedaction: command("execute_secure_redaction", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    policy: secureRedactionPolicyWire,
    acknowledgements: redactionAcknowledgementsWire,
    regions: arrayOf(redactionRegionInputWire),
    expectedPlanDigest: stringType,
    targetPath: stringType,
  }),

  speakText: command(
    "speak_text",
    {
      text: stringType,
    },
    {
      voice: nullable(stringType),
    },
  ),
  stopSpeaking: commandWithoutPayload("stop_speaking"),
  // app_config.json in AppData; Rust encrypts path-bearing sections at rest and writes atomically.
  readAppConfig: commandWithoutPayload("read_app_config"),
  writeAppConfig: command("write_app_config", {
    contents: stringType,
  }),
  // Non-blocking metadata + 0-byte access check for recent files (no PDF parsing; max 64 paths).
  checkRecentFilesStatus: command("check_recent_files_status", {
    paths: Object.freeze({
      type: "array",
      items: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
      maxItems: 64,
    }),
  }),
  // Atomically rebinds a moved/renamed recent file and transfers its documentStates/readingAnalytics.
  relocateRecentFile: command("relocate_recent_file", {
    oldPath: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
    newPath: Object.freeze({ type: "string", minLength: 1, maxLength: 4096 }),
  }),
  shareFileMacos: command("share_file_macos", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
  }),
  // macOS Continuity Camera: tarar ve atIndex'e ekler; görseller pageFit kâğıdına sığar.
  scanWithContinuityCamera: command("scan_with_continuity_camera_into_session", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    atIndex: u32Type,
    pageFit: objectOf({ width: numberType, height: numberType }),
  }),
  shareExternalFileMacos: command("share_external_file_macos", {
    path: stringType,
  }),
  performOcrOnPage: command("perform_ocr_on_page", {
    jobId: renderIdentifierType,
    sessionId: renderIdentifierType,
    expectedContentGeneration: safeIntegerType,
    pageIndex: u32Type,
  }),
  performOcrOnImage: command(
    "perform_ocr_on_image",
    {
      path: stringType,
    },
    {
      rotation: i32Type,
      flipH: booleanType,
      flipV: booleanType,
    },
  ),
});

export const PROTECTED_CONTRACT_IDS = Object.freeze([
  "insertSessionBlankPage",
  "getSessionPageFormFields",
  "getSessionPageTabOrder",
  "authorSessionFormFields",
  "detectSessionFormFields",
  "fillSessionFormFields",
  "resetSessionFormFields",
  "flattenSessionFormFields",
  "exportAsSearchablePdf",
  "getSessionPageAnnotations",
  "addSessionAnnotation",
  "addSessionAnnotationReply",
  "deleteSessionAnnotation",
  "planSecureRedaction",
  "executeSecureRedaction",
  "inspectDocumentSanitization",
  "executeDocumentSanitization",
  "inspectSessionSignatures",
  "getSignatureSettings",
  "saveSignatureSettings",
  "importTrustAnchorFile",
  "enableSessionPadesLtv",
  "runSessionVerapdfCheck",
  "inspectPkcs12SigningIdentity",
  "createSessionPadesSignature",
  "listKeychainSigningIdentities",
  "createSessionPadesSignatureKeychain",
  "scanSensitiveData",
  "inspectPluginPackage",
  "installPluginPackage",
  "grantPluginConsent",
  "uninstallPlugin",
  "setPluginEnabled",
  "listInstalledPlugins",
  "getPluginFeatureStatus",
  "startPluginExecution",
  "cancelPluginExecution",
  "getPluginExecutionStatus",
  "scanBatchInputs",
  "startBatch",
  "cancelBatch",
  "getBatchStatus",
  "revealBatchOutputDir",
  "speakText",
  "stopSpeaking",
  "shareFileMacos",
  "shareExternalFileMacos",
  "scanWithContinuityCamera",
  "performOcrOnPage",
  "performOcrOnImage",
  "mergeSessionPdfs",
  "splitSessionPdf",
  "splitSessionPdfBySize",
  "compareSessionPdf",
]);

const contractEntries = Object.entries(CONTRACTS);

export function getContract(contractId) {
  return CONTRACTS[contractId] ?? null;
}

export function getContractByCommand(commandName) {
  return (
    contractEntries.find(([, contract]) => contract.command === commandName) ??
    null
  );
}
