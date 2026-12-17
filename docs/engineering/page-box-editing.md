# Page-Box Editing (Prompt 14A)

`page_box_editing` is an experimental session mutation that sets or clears the `/CropBox`,
`/BleedBox`, `/TrimBox` and `/ArtBox` of selected pages. `/MediaBox` is not editable. Page
content, resources and annotations are never written. The result is not a PDF/X conformance,
print-readiness or bleed-generation claim: a larger BleedBox does not create bleed content.

## Surfaces

| Layer | Entry |
| --- | --- |
| UI | Command palette "Sayfa Kutularını Düzenle" → `PageBoxesModal.svelte` (+ `PageBoxPreview.svelte`), gated by `featureUi("page_box_editing").runnable` |
| Helpers | `src/services/pageBoxes.js` (page scopes, pt/mm/user units, building the edit) |
| Read IPC | `get_session_page_boxes(jobId, sessionId, expectedContentGeneration, request: { pages, edit? })` → snapshot job `InspectPageBoxes` (read-only; with `edit` it returns the plan without applying it) |
| Write IPC | `set_session_page_boxes(sessionId, expectedContentGeneration, edit)` → `MutationRecipe::SetPageBoxes` through `mutate_isolated` (one undo step) |
| Worker | `src-tauri/src/page_boxes.rs` (lopdf structure + PDFium geometry/verification), job worker only |

The edit: `{ pages: [physical 0-based], changes: [{ box: crop|bleed|trim|art, spec }] }`, one change
per box. A spec is one of:

- `margins { top, right, bottom, left }`: inward margins from the edges of the page as displayed
  before the edit; negative values extend outwards (still inside the MediaBox).
- `normalized { x, y, width, height }`: a rectangle drawn on the displayed page (top-left origin).
- `contentBounds { margin }`: "trim whitespace": the bounds of non-white pixels of a PDFium render of
  the page **without annotations and form fields**, plus `margin`, clipped to the displayed page.
  Each page is measured separately (render long side 2000 px; one-pixel pad).
- `clear`: removes the page's own key; CropBox falls back to the inherited value or MediaBox, the
  others to CropBox.

Every page is converted with its own displayed frame (`PageFrame`: PDFium `FPDF_GetPageBoundingBox`
and `/Rotate`), so a batch over pages with different rotations and crops stays correct. Values are
user units (`/UserUnit` is not applied); the UI converts pt/mm with the page's `/UserUnit`.

## Rules and their sources

Normative text for page boxes is ISO 32000. Section numbers below are from the publicly available
ISO 32000-1:2008 copy (Adobe "PDF32000_2008"); they were **not** re-read for this change and are
marked `SOURCE_REQUIRED` until checked against that copy. Nothing here comes from ISO 15930 (PDF/X).

| Rule | Behaviour | Source (status) |
| --- | --- | --- |
| Only `/MediaBox` and `/CropBox` are inheritable; Bleed/Trim/Art default to CropBox | Model and defaults | ISO 32000-1 §7.7.3.3 Table 30 (`SOURCE_REQUIRED`) |
| A rectangle may be given by any two opposite corners | Read normalized, written `[llx lly urx ury]` | ISO 32000-1 §7.9.5 (`SOURCE_REQUIRED`) |
| Boxes outside the MediaBox are effectively reduced to the intersection | **Rejected** instead (no silent clipping) | ISO 32000-1 §14.11.2 (`SOURCE_REQUIRED`) |
| Non-finite values, zero or negative size | Rejected | Implementation rule |
| Bleed/Trim/Art on a page-tree node (not inheritable; PDFium reading unclear) | Edit of that page rejected | Implementation rule |
| A malformed box that the edit does not replace or clear (including clearing CropBox onto a malformed inherited CropBox) | Rejected | Implementation rule |
| Displayed area (CropBox ∩ MediaBox) empty | Rejected | Implementation rule |
| TrimBox outside BleedBox; Bleed/Trim/Art outside CropBox | Warning | Print-production practice; no normative claim |
| Box smaller than 3 or larger than 14 400 units | Warning | ISO 32000-1 Annex C (informative; `SOURCE_REQUIRED`) |
| `/UserUnit` ≠ 1 | Warning (values are user units) | ISO 32000-1 Table 30 (`SOURCE_REQUIRED`) |
| TrimBox and ArtBox both present | **No check** in 14A | PDF/X rule; `SOURCE_REQUIRED` (14B) |

A rejected edit is all-or-nothing over its pages and the document stays byte-identical.

## Write pipeline and verification

1. `StructureWriter::load` (256 MiB bound, xref check, encrypted documents rejected) and the
   PDFium/lopdf page-count check.
2. Plan every selected page: resolve inheritance with a bounded, cycle-safe walk; convert the spec
   with the page's frame; quantize to 0.001; apply the rules above. Only keys that actually change
   are written; an edit with no change is refused.
3. Write the edited page dictionaries in one incremental update. Before saving, the new revision
   must contain exactly the edited page dictionaries, and each must differ from its previous version
   only in box keys.
4. `atomic_write_pdf` reopens the temp file with PDFium. For **every** page the raw boxes
   (`FPDFPage_Get{Media,Crop,Bleed,Trim,Art}Box`), the displayed box (`FPDF_GetPageBoundingBox`) and
   `/Rotate` must match: new values on edited pages, the previous values elsewhere. Edited pages
   must also yield a consistent `PageFrame`. Any mismatch refuses the mutation.

Signed documents show the incremental-edit notice (`ensureSignedIncrementalEditAccepted`); the
original bytes are kept. Undo/redo restores the previous bytes through `MutationTransactionKind::Restore`.

## PDFium observations (real PDFium, this repository's runtime)

- `FPDFPage_GetCropBox` / `FPDFPage_GetMediaBox` read only the page's own dictionary: on a page that
  inherits its boxes they report nothing. `FPDF_GetPageBoundingBox` resolves inheritance.
  Consequence fixed here: `print_imposition::display_size` measured inherited-box pages as 0 × 0;
  it now uses `PageFrame` (test `display_size_is_the_displayed_box_with_inherited_and_inverted_boxes`).
- PDFium does not apply `/UserUnit` to boxes or page sizes (`user_unit_page_boxes_stay_in_user_units`).

## Consumers after a CropBox change

The commit advances the content generation; every frontend cache below is keyed by it.

| Consumer | How it stays current | Evidence |
| --- | --- | --- |
| Render, thumbnails, page sizes | Generation-keyed requests; `FPDF_GetPageSizeByIndexF` | Same path as page rotation |
| Text layer, search highlights | `PageNormalizer`/`PageFrame` from PDFium | `text_layer_and_annotations_follow_the_new_crop_box` |
| Annotations | `read_page_annotations` (display transform from PDFium) | same test |
| Forms, OCR, reading order, sensitive scan, compare | Generation-bound results; display frame from PDFium | existing generation guards |
| Secure redaction plan | Bound to document digest and per-page geometry; re-planned after a change | existing plan stale checks |
| Print layout | `PageFrame` (fixed in 14A) | `display_size_is_the_displayed_box_with_inherited_and_inverted_boxes` |
| Sanitization transform | `page_box_size` reads inherited Crop-or-Media with lopdf without MediaBox intersection | Not changed; noted limitation |

## Limits

- At most 10 000 pages per edit and per inspection; 256 MiB input.
- Content bounds count every non-white pixel (white-filled shapes are not content; light colours
  above the threshold are). Hidden OCR text is not drawn and therefore not counted.
- No bleed generation, imposition change, PDF/X conversion or validation.
