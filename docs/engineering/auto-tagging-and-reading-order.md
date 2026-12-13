# Automatic tagging (Prompt 13A) and reading-order editing (13B)

Status: 13A implemented (`pdf_auto_tag`, `experimental`). 13B implemented
(`reading_order_editing`, `experimental`).

Nothing here claims accessibility or PDF/UA conformance. A tagged document is reported as
"tagged; human review required". Figures never get invented or empty alternative text.

## What 13A writes

For an untagged document, one session mutation (`MutationRecipe::AutoTag`, one undo step)
adds, as a single incremental update:

- marked content in every page content stream: `/<role> <</MCID n>> BDC … EMC` around each
  painted unit, `/Artifact BMC … EMC` around decorative units;
- `StructTreeRoot` → `Document` → one element per paragraph, heading, list, table, figure and
  annotation, each with `/Pg` and `/K` (MCIDs, child elements or an `OBJR`);
- `ParentTree` (`/Nums`: page key → array MCID → element; annotation key → element),
  `ParentTreeNextKey`, `/StructParents` on pages with MCIDs, `/StructParent` on annotations;
- `/Tabs /S` on every page, `MarkInfo /Marked true`, `/Lang` only when the user gives one
  (never guessed), `ViewerPreferences /DisplayDocTitle true` only when an `/Info /Title` exists.

Command: `auto_tag_session(sessionId, expectedContentGeneration, request: { language? })` →
`MutationRecipe::AutoTag` → job worker on the snapshot copy → `a11y_tagging::auto_tag_report`
(`atomic_write_pdf`). The UI entry is the A11y panel's "Add structure tags…" (only for
documents without a structure tree and not marked) → `AutoTagModal.svelte` →
`pdfState.autoTagDocument` (signed documents go through `ensureSignedIncrementalEditAccepted`).

## Why marked content is inserted with lopdf, not PDFium (Gate 0 finding)

PDFium has no API that writes a structure tree. It can mark page objects
(`FPDFPageObj_AddMark` + `FPDFPageObjMark_SetIntParam`) and regenerate the page
(`FPDFPage_GenerateContent`), which writes inline `/P <</MCID n>> BDC`. Gate 0 measured this
on real PDFium, rendering every page before and after at 1.5×:

| Input | PDFium marking + GenerateContent | lopdf BDC/EMC insertion |
|---|---|---|
| synthetic (rotated + CropBox, Form XObject, transparency, inline image) | 3600 px/page differ: inline image dropped | identical |
| WeasyPrint HTML | 4862 px differ | identical |
| WebKit HTML | 1,941,482 px differ | identical |
| release-smoke.pdf | 1737 px differ: fill colour leaks onto text; MCIDs lost on reload | identical |
| ai-text-rich, reorder fixtures, scanned page, page_marks, OCR copy | identical | identical |

`GenerateContent` alone (no marks) was identical on all four failing inputs: the loss comes
from regenerating marked (dirty) objects from PDFium's object model. Marks on objects inside
Form XObjects return success but are never written. The PDFium path also re-wrote image
XObjects (a scanned 105 KB document grew to 211 KB).

So 13A inserts only marked-content operators around the original operator bytes, with lopdf
(`a11y_tagging::content`).

### Boundaries of this lopdf use (AGENTS.md)

- PDFium stays the authority for objects, text, geometry and rendering. The tokenizer
  (`content.rs`) does not interpret graphics or render; it only knows byte ranges of
  operators and which operators become PDFium page objects (`Tj TJ ' "` → text, path painting
  → path, `Do` image/form, `BI…EI` → image, `sh` → shading).
- Per page, the unit kinds must equal PDFium's object kinds in order (`FPDFPage_GetObject`),
  or the whole operation is refused with the page number. The original document is never
  partially tagged.
- It runs only in the job worker, on the snapshot copy, inside `atomic_write_pdf`. The main
  process never opens the user's PDF. Encrypted inputs are refused (`StructureWriter` and the
  mutation password check).
- Security assessment: bounded input (`MAX_CONTENT_BYTES` 64 MiB decoded per page, bomb-safe
  `decompressed_content_with_limit`, 4 M operators, 20,000 units per page, mark depth 256,
  500 pages, 200,000 elements); no recursion; fail closed on an unterminated string or hex
  string, a stray `)`/`>`, an unmatched `EMC`, `BI` without `ID`/`EI`, an undecodable filter.
  Inserted bytes are fixed ASCII role names and integers only.
- Direct tests: `content::tests` (operator → unit mapping, escapes, malformed input, byte
  preservation, re-scan of spliced output, limits) and the PDFium-backed `a11y_tagging::tests`.

### Verification before anything is published (`verify.rs`)

On the written temp file, against the snapshot copy:

1. page count, object count and every object's type unchanged (PDFium);
2. every object's MCID (`FPDFPageObj_GetMarkedContentID`) equals the plan; MCIDs unique; every
   planned artifact carries an `Artifact` mark; **no unmarked object** (else failure);
3. the page's structure tree as PDFium builds it (`FPDF_StructTree_GetForPage`) holds exactly the
   content's MCIDs;
4. ParentTree (lopdf): each page entry has one slot per MCID, pointing at the element whose `/K`
   holds that MCID and whose `/Pg` is the page; `a11y::inspect_structure_tree_from_document`
   has no findings;
5. every page renders byte-identical before and after (annotations and form data on, longest
   edge ≤ 2000 px).

Any failure discards the output; the session document does not change.

## Role inference (`roles.rs`)

Sources are PDFium page objects (`analysis.rs`) and the document export's own decisions,
shared without changing the export:

- `document_export::paragraph_members` (the export's paragraph rule, now also returning which
  segments made each block), `writers::paragraphs`, `writers::para_level`, `writers::body_size`,
  `writers::tables_with_sources` (the export's table detection, now also returning each cell's
  source blocks). The export tests are unchanged.
- Same-line, same-style text objects form one segment; a gap wider than 1.5 em starts a new one
  (table cells, columns). A line that starts with a list label starts its own block.

Mapping: headings → `H1`…`H6` by the document's heading sizes, largest first; paragraphs →
`P`; label lines → `L`/`LI`/(`Lbl` when the label is its own block)/`LBody`, with continuation
lines joined to the item; tables → `Table`/`TR`/`TD`, `TH` for a bold first row over non-bold
rows; image XObjects and inline images → `Figure` (no `/Alt`); Form XObjects → one unit
(`Figure` if they hold an image, `P` if only text, else `Artifact`); paths and shadings →
`Artifact`; text in the top/bottom 8 % repeated on two or more pages (digits ignored) and page
numbers → `Artifact`; a page-covering image under text (a scanned page with an OCR layer) →
`Artifact`; content already inside an `/Artifact` sequence (e.g. `page_marks` Pagination) is
kept as is. Invisible text (render mode 3, the searchable-PDF OCR layer) is plain text: no
headings or tables are inferred from it. A unit belongs to exactly one element (the first
claim wins when the export's table detection hands a band row to two tables). Link → `Link`,
widget → `Form`, other visible non-popup annotations → `Annot`, each with an `OBJR`, appended
after the page's content elements.

Reading order inside a page is content-stream order. Pages with side-by-side text are counted
(`Summary::multi_column_pages`) and the UI tells the user to review multi-column pages and
tables; reading-order editing (13B) is the way to fix them.

## Accepted inputs

| Input | 13A |
|---|---|
| No `StructTreeRoot`, `MarkInfo /Marked` absent or false, no MCIDs, no `/StructParents` | tagged |
| `StructTreeRoot` present | refused: "zaten etiketli" |
| `/Marked true` without a tree, inline or `/Properties` MCIDs, `/StructParents`, annotation `/StructParent` | refused: "kısmen etiketli" |
| Encrypted | refused |
| Signed | allowed after the existing signed-edit notice; the update is incremental, signed bytes are kept, signature panels show the document as changed after signing |
| Over the limits above, unmappable content | refused with the reason; nothing changes |

## File growth (K5)

Measured 2026-12-12 with the real job worker (`MutatePdf` / `AutoTag`, new content streams
Flate-compressed, one incremental update), output size against the snapshot:

| Input | Before | After | Growth |
|---|---|---|---|
| scanned-turkish.pdf (7 pages, images) | 105,085 | 108,497 | +3.2 % |
| WeasyPrint HTML page | 63,219 | 67,738 | +7.1 % |
| WebKit HTML page | 34,717 | 39,592 | +14.0 % |
| searchable (OCR) copy of scanned-turkish | 113,888 | 131,885 | +15.8 % |
| release-smoke.pdf | 4,520 | 6,872 | +52.0 % |
| synthetic Gate 0 page set | 2,106 | 4,692 | +122.8 % |
| ai-text-rich.pdf | 2,793 | 6,809 | +143.8 % |
| a11y-untagged-mixed.pdf | 4,406 | 11,005 | +149.8 % |

Small files grow by a fixed 2–7 KB (tree, ParentTree, new streams). The PDFium marking path
measured in Gate 0 grew every input by ≈ +100 % because it re-wrote images. The growth is not
shown in the UI (the session's save already reports the file it writes).

## Evidence

- Rust (real PDFium): `a11y_tagging::tests` (11), `a11y_tagging::roles::tests` (7),
  `a11y_tagging::content::tests` (8), `document_session::auto_tag_is_one_undoable_isolated_mutation`.
- Real job worker: `job_worker_process::auto_tag_worker_tags_an_untagged_snapshot_without_changing_its_appearance`,
  `auto_tag_worker_refuses_a_tagged_snapshot_and_writes_nothing` (closes `gap-pdf-auto-tag`).
- Frontend: `AutoTagModal.test.js`, `A11yPanel.test.js`, `accessibilityArchitecture.test.js`,
  `architecture.test.js`, `documentStructureContracts.test.js`.
- Fixtures: `a11y-untagged-mixed.pdf`, `a11y-tagged-simple.pdf`
  (`generate_a11y_tagging_fixtures.py`, standard library only).
- External: a real veraPDF run is NOT RUN on this machine (no veraPDF/Java). With veraPDF
  installed, the user can run Prompt 12's check on the tagged document; its result is still
  not a conformance claim.

## 13B: reading-order editing

For a tagged document, the A11y panel's "Reading order" tab (`ReadingOrderEditor.svelte`) lists
the current page's structure elements in reading order, and `ReadingOrderLayer.svelte` draws them
on the page as numbered boxes. `TagTreeExplorer` stays read-only.

- Read: `get_session_reading_order` → snapshot job `JobCommand::InspectReadingOrder` →
  `a11y_tagging::reading_order::inspect_snapshot`. The structure tree is walked with lopdf
  (bounded: 200,000 nodes, depth 128, cycle-safe; `/Pg` is inherited; RoleMap gives the mapped
  type). For every page, the elements with content there are listed depth-first; top-level
  elements that only group others (Document, …) are not listed. Boxes come from PDFium: the
  bounds of the page objects carrying each MCID (`FPDFPageObj_GetMarkedContentID`), and an
  annotation's `/Rect` for an `OBJR`, normalized to the displayed page with `PageDisplayTransform`.
  Content that cannot be placed (an MCR into a Form XObject stream, a missing annotation) is
  flagged as "some content has no box". The layout says whether the structure is editable: not
  for encrypted documents or when the `a11y` inspection has findings.
- Edit: in the draft, `Alt+↑/↓` (or the row buttons, or dragging a row onto a sibling) swaps an
  element with its adjacent sibling. Only siblings that are next to each other in the parent's
  `/K` and have content on the same page can swap, so v1 never moves an element to another parent
  or another page. The page's tab order (`/Tabs` S/R/C) is chosen per page. "Apply order" sends
  the whole draft as one `set_session_reading_order` → `MutationRecipe::SetReadingOrder`
  mutation (one undo step).
- Write (`set_reading_order_report`, job worker, `atomic_write_pdf`, one incremental update with
  `StructureWriter`): only the changed `/K` arrays (inline or indirect) and `/Tabs` are written.
  Each swap is checked against the document as it is; a stale, non-sibling or non-adjacent swap
  refuses the whole edit. Before publishing, the output is verified: every page's decoded content
  is byte-equal, the ParentTree is unchanged, PDFium reads the same MCID on every object, every
  changed `/K` is a permutation of the old one in the requested order, `/Tabs` is written, and
  the `a11y` inspection has no findings.
- Refused unchanged: no structure tree, structure with findings, encrypted, empty or unchanged
  edits, pages that do not exist. Signed documents go through the signed-edit notice.

Evidence: `a11y_tagging::reading_order::tests` (6, real PDFium: layout, swap + tabs with
identical renders/MCIDs/ParentTree/content, auto-tagged document reordered page by page,
refusals, adjacency), `document_session::reading_order_edit_is_one_undoable_isolated_mutation`,
`job_worker_process::reading_order_worker_reads_and_reorders_a_tagged_snapshot` and
`…_refuses_an_untagged_snapshot` (real worker, closes `gap-reading-order-editing`),
`readingOrderDraft.test.js`, `ReadingOrderEditor.test.js`, `ReadingOrderLayer.test.js`.

Not in 13B: moving an element to another parent or page, reordering MCIDs inside an element,
editing nested Form XObject content order, screen-reader preview.

## Not in 13A

Figure alternative text (separate item), re-tagging an already tagged document, MathML /
PDF/UA-2 namespaces / associated files, OCR-specific heuristics, marking inside Form XObjects
(the whole `Do` is one unit), link text nested with its `OBJR`, reading-order editing (13B).
