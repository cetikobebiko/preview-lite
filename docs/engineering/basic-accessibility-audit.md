# Basic Accessibility Audit

## Purpose

`basic_accessibility_audit` is a bounded, read-only inspection of selected PDF accessibility signals. It does not establish PDF/UA conformance, simulate assistive technology, remediate the PDF, or replace a qualified human review.

The public session command is `audit_session_accessibility`. The structure endpoint remains `get_session_structure_tree` because it returns a read-only structural inspection rather than a validation or editing capability.

## Out of scope

- Full PDF/UA-1 or PDF/UA-2 machine validation
- WCAG conformance
- Reading-order verification (editing is a separate mutation, see `auto-tagging-and-reading-order.md`)
- Alternative-text editing (automatic tagging is a separate mutation, see `auto-tagging-and-reading-order.md`; this audit only re-reads its result)
- XFA form semantics (detected and reported fail-closed as `indeterminate` / `audit_incomplete`)
- Unicode/ToUnicode conformance
- Color contrast, multimedia, mathematical and cognitive accessibility
- Persistence or attestation of human-review decisions

## Terminology and profiles

`pdf_ua1_reference` uses ISO 14289-1:2014/PDF 1.7 as the audit lens. `pdf_ua2_reference` uses ISO 14289-2:2024/PDF 2.0. A reference profile is not a conformance claim. An XMP declaration is evidence about the document's claim, not proof that the claim is true.

PDF/UA-2 namespace and MathML semantics are not fully implemented. A PDF/UA-2 or ambiguous profile therefore makes the affected coverage incomplete.

## Report schema

`AccessibilityAuditReport`, schema `accessibility-audit/2` (`auditVersion: "basic-accessibility-audit/2"`), contains:

- `referenceProfile` and `summaryStatus`
- bounded `documentFacts`
- stable, individually classified `checks`
- explicit `coverage`, including disjoint `implementedCheckIds` and `notImplementedCheckIds`, deduplicated `incompleteCheckIds`, category statuses (`implemented`, `partial`, `incomplete`, `not_checked`) with per-category limitations, and report-level limitations
- separate `humanReview` items
- bounded warnings and `truncated`

Summary states are `findings_detected`, `no_findings_in_implemented_checks`, `audit_incomplete`, and `audit_failed`. There is no percentage, grade, aggregate pass boolean, or conformance claim.

Check results are `pass`, `fail`, `warning`, `not_applicable`, `not_checked`, `indeterminate`, and `human_review_required`. A `pass` applies only to the narrow condition named by that check. Severity is triage metadata, not a score.

Frontend wrappers strictly validate schema versions, enums (including category coverage statuses), unknown fields, collection sizes, UTF-8 string byte bounds (`<= 2048` bytes), unique check IDs, coverage partition/deduplication/count invariants, and the invariant `conformanceClaim === false` before committing results to UI state.

## Implemented document checks

20 machine checks are implemented in `basic-accessibility-audit/2`:

- PDF header version, Catalog `/Version`, effective version and reference-profile selection (`document.pdf-version`)
- Namespace-aware XMP `pdfuaid:part`, `pdfuaid:rev`, and `dc:title` (`document.pdfua-declaration`, `metadata.document-title`)
- StructTreeRoot presence/readability (`tagging.structure-tree-root`)
- `/MarkInfo` dictionary presence, `/Marked` entry presence, `/Marked == true`, and their consistency with StructTreeRoot as separate facts (`tagging.mark-info`)
- Catalog `/Lang` decode, non-empty state, and bounded language-tag syntax (`document.language`)
- XMP title, separately from supplemental Document Info `/Title` (`metadata.document-title`)
- `/ViewerPreferences/DisplayDocTitle`, separately from title metadata (`metadata.display-document-title`)
- Bounded structure integrity and Figure `/Alt` state (`structure.integrity`, `structure.figure-alternative-description`)
- Basic RoleMap resolution and cycles (`structure.role-mapping`)
- Deepened ParentTree number-tree, page `/StructParents` array, annotation/widget `/StructParent` `StructElem` resolution, and basic MCID consistency (`structure.parent-tree`)
- Bounded page content-stream MCID sequence and marked-content association (`structure.content-association`)
- Non-Widget annotation inventory, structure association (`OBJR` / `Link` / `Annot`), alternative descriptions (`/Contents` or linked `StructElem` `/Alt`), and page tab order (`/Tabs /S`) (`annotations.inventory`, `annotations.structure-association`, `annotations.alternative-description`, `annotations.tab-order`)
- Interactive form inventory (including pure/hybrid `/XFA` fail-closed separation), widget structure association (`Form` `StructElem` → `OBJR`), accessible names (inherited `/TU` vs internal `/T`), and form page tab order (`/Tabs /S`) (`forms.inventory`, `forms.widget-association`, `forms.accessible-name`, `forms.tab-order`)

6 checks remain explicit `not_checked` controls: `structure.heading-consistency`, `structure.list-consistency`, `structure.table-consistency`, `text.availability`, `text.unicode-mapping`, and `security.accessibility-permission`. Their absence from implementation is never treated as a pass.

## Structure parser

The cached worker-owned `lopdf::Document` is traversed with centralized depth, node, visited-object, child, string, evidence and deadline budgets. Active-path object IDs distinguish a cycle from a repeated occurrence. Every occurrence has a unique ID based on indirect object identity plus path, or a deterministic direct-object path.

`/K` supports integer MCID, indirect/direct StructElem, arrays, MCR, OBJR and mixed arrays. Unsupported objects, dangling references, MCR `/Pg` and OBJR `/Obj` failures are reported rather than silently omitted. A dangling `/K` reference is also retained as a deterministic `unknown`/`unresolved` child node. PDF strings use the PDF string decoder; invalid or oversized values do not become lossy display text.

The structure response, schema `accessibility-structure/1`, is a read-only summary. It is not a screen-reader preview, reading-order verification or PDF/UA result.

## RoleMap and namespaces

RoleMap dictionaries are bounded to 4,096 entries. Custom roles are followed through bounded chains; cycles, invalid targets, missing `/S`, and unresolved custom roles become findings. The implementation recognizes the common PDF 1.7 standard structure set. PDF 2.0 namespace semantics are not assumed from a matching name and remain incomplete.

## ParentTree and content association

The number tree is bounded and checks `Nums`, `Kids`, non-negative and duplicate integer keys, dangling values, cycles/duplicate nodes, child-count truncation, page `/StructParents` arrays, and annotation/widget `/StructParent` `StructElem` lookups. MCR and OBJR dictionaries are inventoried and their direct references are checked.

`structure.content-association` performs a bounded scan of page `/Contents` streams (using bounded decompression):

- Tracks `BMC`/`BDC`..`EMC` marked-content nesting (resolving inline `<< /MCID n >>` and `/Resources/Properties`), `/Artifact` scopes, and painting operators (`Tj`/`TJ`/`'`/`"`, path painting `S`/`s`/`f`/`F`/`f*`/`B`/`B*`/`b`/`b*`, `BI`, `sh`, `Do`).
- Reports unbalanced `BMC`/`BDC`..`EMC`, invalid/negative/nested MCIDs, MCIDs inside `/Artifact`, duplicate MCIDs on a page, orphan content MCIDs (in stream but absent from `StructTreeRoot`), missing content MCIDs (referenced by `StructTreeRoot` `/K` or `MCR` but absent from the page stream), unmarked painting operators outside both an MCID and `/Artifact`, and `ParentTree` `/Nums` ↔ `/StructParents` ↔ `StructElem` mismatches.
- Non-MCID `BMC`/`BDC` scopes (such as `/Span` or `/OC`) nested inside an active MCID remain valid; painting inside a non-MCID scope outside any MCID or `/Artifact` is still flagged as unmarked content.
- Distinguishes `/Image` vs `/Form` XObjects on `Do`: an unmarked `/Image` XObject is a finding; unmarked `/Form` XObject streams or `MCR /Stm` streams that are not fully traversed fail closed as `indeterminate` + `incompleteCheckIds` (never a false pass or false fail).
- Budget exhaustion or cooperative deadline expiry sets `indeterminate`, adds the check to `incompleteCheckIds`, sets `truncated: true`, and yields `audit_incomplete`. Malformed or undecodable content streams likewise fail closed to `indeterminate`, `incompleteCheckIds`, and `audit_incomplete` (without setting `truncated: true`).
- A passing `structure.content-association` result verifies only structural MCID pairing in scanned page streams; it is not a human reading-order verification.

## Figures, annotations, forms and text

Figure `/Alt` states distinguish missing, empty, whitespace-only, present and invalid. `/ActualText` is reported independently and does not satisfy the `/Alt` check. Alternative-text quality remains `human.figure-alt-quality`.

### Annotations (`annotations` category: `partial`)

Non-Widget page `/Annots` are inspected under bounded per-page and document totals. `Popup`, `Hidden` (`F & 2`), and `NoView` (`F & 32`) annotations are counted separately in `annotations.inventory` and excluded from structure/alternative-description/tab-order requirements.

- `annotations.inventory`: counts non-Widget, active, filtered, and subtype breakdown; fails on malformed/dangling `/Annots` entries.
- `annotations.structure-association`: verifies indirect annotation object identity, `/StructParent` → `ParentTree` → RoleMap-resolved `StructElem` (`Link` for `Link` annotations, `Annot` for other active non-Widget annotations) → `OBJR` (`/Obj` matching the annotation `ObjectId`, and `/Pg` matching when present).
- `annotations.alternative-description`: checks that each active non-Widget annotation has a `present` annotation `/Contents` or linked `StructElem` `/Alt`. Semantic link purpose remains `human.link-purpose`.
- `annotations.tab-order`: checks that every page containing active non-Widget annotations specifies `/Tabs /S`.

### Forms (`forms` category: `partial`)

`/AcroForm` and page `Widget` annotations are inspected with cycle-safe `/Fields` and `/Parent` traversal. `Hidden` (`F & 2`) and `NoView` (`F & 32`) widgets are excluded from active widget requirements.

- `forms.inventory`: inventories AcroForm fields and page widgets; warns if page widgets exist without `/AcroForm`. If `/AcroForm /XFA` is present, fails closed to `indeterminate` + `incompleteCheckIds` (`audit_incomplete`): pure XFA marks all `forms.*` checks `indeterminate`, while hybrid XFA + AcroForm still runs the remaining `forms.*` checks against the AcroForm widgets.
- `forms.widget-association`: verifies indirect widget object identity, `/StructParent` → `ParentTree` → RoleMap-resolved `Form` `StructElem` → `OBJR` (`/Obj` matching the widget `ObjectId`, and `/Pg` matching when present).
- `forms.accessible-name`: inspects `/TU` and `/T` along the cycle-safe `/Parent` inheritance chain. Requires `present` `/TU`; explicitly distinguishes internal-`/T`-only (missing `/TU`) from missing both `/TU` and `/T` in evidence. Interactive form usability remains `human.form-interaction`.
- `forms.tab-order`: checks that every page containing active form widgets specifies `/Tabs /S`.

### Text and encryption (`text`, `encryption` categories: `not_checked`)

Text/Unicode (`text.availability`, `text.unicode-mapping`) and accessibility extraction permission (`security.accessibility-permission`) remain explicit `not_checked` controls and category coverage entries until implemented safely against the worker-owned PDFium document.

## Human review

Every report lists logical reading order, semantic tag accuracy, alternative-text quality, artifact use, headings, tables, link purpose, language accuracy and changes, color/contrast, form interaction, OCR, math, multimedia and cognitive accessibility as human-review work. None is represented as passed.

## Resource limits

| Resource | Limit |
|---|---:|
| Accessibility source | 64 MiB |
| PDF objects for audit coverage | 100,000 |
| Structure depth | 128 |
| Structure nodes | 10,000 |
| Unique visited structure objects | 8,192 |
| Children per node | 4,096 |
| RoleMap entries | 4,096 |
| ParentTree entries | 50,000 |
| Number-tree depth | 64 |
| Content-stream pages | 512 |
| Content streams per page | 128 |
| Decoded content stream bytes per page | 4 MiB |
| Total decoded content stream bytes | 16 MiB |
| Content operators per page | 250,000 |
| Marked-content nesting depth | 256 |
| MCIDs per page | 16,384 |
| Annotations per page | 4,096 |
| Total annotations | 20,000 |
| Form field `/Parent` depth | 64 |
| AcroForm fields | 10,000 |
| PDF string | 64 KiB |
| Display preview | 512 characters (<= 2048 UTF-8 bytes) |
| Evidence per check | 32 |
| XMP compressed/decoded | 1 MiB each |
| Serialized audit report | 1 MiB |
| Serialized structure response | 4 MiB at the frontend boundary |
| Cooperative audit deadline | 12 seconds |
| Parent document-read timeout | 15 seconds |

Limit exhaustion sets `truncated`, records a bounded warning, adds affected checks to `incompleteCheckIds`, and produces `audit_incomplete`; it never produces “no findings.” The initial `lopdf` load is protected by the worker process source, memory and hard-timeout boundaries but is not cooperatively interruptible internally.

## Worker and session architecture

The frontend sends only `sessionId` and `expectedContentGeneration`. The document-session broker resolves the already-open viewer worker record. That worker owns the PDFium document and a cached accessibility source. The active PDF is not reopened in the main Tauri process and credentials are not added to the audit payload.

The operation is read-only: it does not alter dirty state, revision, content generation, a working file, or an output file. Worker protocol v3 contains `AuditAccessibility`/`AccessibilityAudit` and `AccessibilityStructure`.

The UI commits a result only while its request sequence, session ID, content generation and mounted state still match.

## UI wording

The panel uses Summary, Checks, Structure, Human Review and Coverage. It does not show a score, pass badge, editing form, drag/drop, or screen-reader simulation. Summary displays distinct counts for Findings, Warnings, Indeterminate, Not checked, and Human review, plus a truncation banner when any safety budget is reached. Checks supports filtering by result (`All`, `Findings & warnings`, `Indeterminate`, `Not checked`) and category, renders structured evidence locations (`Page N`, `Field`, `Object`, `structurePath`) and bounded `valuePreview` values strictly as plain text (never `{@html}`), and visually distinguishes `not_checked` and `indeterminate` from `No finding`. Coverage displays incomplete check IDs and per-category status and limitations. For a document without a structure tree (and not marked) the Summary offers one action, "Add structure tags…", which opens the automatic-tagging dialog (Prompt 13A); the tagging is a separate session mutation and the audit simply re-runs on the new generation. For PDFs, a "Reading order" tab hosts the separate `ReadingOrderEditor` (Prompt 13B); the Structure tab's tree stays read-only. Even a no-findings result is phrased only in terms of implemented checks.

## Test corpus

Small PDFs already used by worker integration tests cover normal, encrypted, credential, deleted-source-path, malformed-structure, restart, close-cleanup, lifecycle and worker ownership cases. Unit-generated deterministic object graphs cover document facts, declaration/profile matching, mixed `/K`, direct siblings, MCID/MCR/OBJR, dangling references, self- and multi-node cycles, non-cycle duplicate references, limits, RoleMap, ParentTree, page content-stream MCID sequences (orphan/missing/duplicate/unmarked/`/Artifact`/nested/Form XObject/budget limits), non-Widget annotations (`Link`/`Annot`, `OBJR`, `/Contents`/`/Alt`, `/Tabs /S`, `Popup`/`Hidden`/`NoView`), AcroForm/Widget semantics (`Form` `OBJR`, inherited `/TU` vs `/T`, `/Tabs /S`, pure/hybrid `/XFA`, `/Parent` cycles), XMP and Figure alternative states. The broker test helper supplies deterministic audit timeout, crash, protocol-mismatch and oversized-response modes. No fixture is downloaded at test time.

### Programmatic fixture matrix

| Fixture family | Purpose and expected checks | Expected summary/coverage | Human review |
|---|---|---|---|
| Untagged and MarkInfo combinations | Separate StructTreeRoot, MarkInfo dictionary, Marked entry and boolean value facts | Findings, or incomplete for unsupported PDF version; unchecked categories remain visible | Always outstanding |
| Complete implemented-check document | Valid PDF 1.7/UA-1 declaration, language, XMP title, DisplayDocTitle, structure, ParentTree, clean MCID sequence | `no_findings_in_implemented_checks`; explicitly not full conformance | Always outstanding |
| Language/title variants | Missing, empty, invalid syntax, oversized string, title/preference cross-products | Relevant narrow check fails or is indeterminate; unrelated check remains independent | Language accuracy remains outstanding |
| Structure child corpus | Direct/indirect StructElem, MCID, MCR, OBJR, mixed arrays and dangling child | Finding for malformed/unresolved nodes; limits become `audit_incomplete` | Semantic structure and reading order remain outstanding |
| Cycle/duplicate corpus | Self-cycle, multi-node cycle and repeated non-active reference | Cycles are bounded findings; non-cycle duplicate occurrence is retained with a unique UI key | Reading order remains outstanding |
| RoleMap/ParentTree corpus | Valid mapping, missing `/S`, unmapped/cyclic/oversized RoleMap; valid, duplicate, dangling and oversized ParentTree | Findings or `audit_incomplete` | Semantic accuracy remains outstanding |
| Content-stream MCID corpus | Balanced `BDC`/`BMC`..`EMC`, `/Resources/Properties`, `/Artifact`, orphan/missing/duplicate/nested MCID, unmarked painting, Form XObject/`MCR /Stm`, stream/operator limits | Findings for MCID/unmarked mismatches; `indeterminate` + `audit_incomplete` on Form XObject/limits/corrupt streams | Reading order and artifact appropriateness remain outstanding |
| Annotation semantics corpus | Active `Link` and non-Widget annotations, `OBJR`, RoleMap custom role, `/Contents` vs `/Alt`, `/Tabs /S`, `Popup`/`Hidden`/`NoView` filtering, dangling `/Annots` | Findings for missing structure/description/tab order; `not_applicable` when no active annotations; `annotations` category is `partial` | Link purpose remains outstanding |
| Form semantics corpus | AcroForm + `Widget` `OBJR`, inherited `/TU` vs `/T`-only vs neither, `/Tabs /S`, `Hidden`/`NoView` filtering, `/Parent` cycles, pure vs hybrid `/XFA` | Findings for missing `Form` association/`/TU`/`/Tabs /S`; `indeterminate` + `audit_incomplete` for XFA/limits; `forms` category is `partial` | Form interaction remains outstanding |
| Figure corpus | Missing, empty, whitespace, valid, oversized-invalid Alt; ActualText-only; many Figures | Narrow Alt-presence check only; no score | Alt quality remains outstanding |
| Worker malformed/lifecycle corpus | Cached source, encrypted/wrong credential, malformed structure, timeout, crash, protocol mismatch, oversized response, restart and close | Findings return a normal audit; operation/protocol failures return typed errors | Unchanged |

## Known limitations

- PDF/UA-2 namespaces and MathML are incomplete.
- Nested Form XObject content streams and `MCR /Stm` streams are not fully traversed and fail closed as `indeterminate` / incomplete.
- Heading, list, and table structural consistency checks (`structure.heading-consistency`, `structure.list-consistency`, `structure.table-consistency`) remain `not_checked`.
- XFA form semantics are not audited and fail closed as `indeterminate` / `audit_incomplete`.
- Visual annotation/form correlation with PDFium is not implemented.
- Text availability, scanned-page likelihood, Unicode mapping and encryption permission remain `not_checked`.
- Independent machine validation and human-review persistence are separate capabilities.
- `lopdf` decodes all representable PDF string byte sequences used by the deterministic language corpus; an artificial decode-failure fixture is therefore not asserted. Oversized strings remain deterministic `invalid` inputs.
