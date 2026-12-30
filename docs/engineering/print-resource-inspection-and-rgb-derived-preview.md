# Print Resource Inspection and RGB-Derived Preview

## Capability boundary

`print_resource_inspection` (`schemaVersion: "print-resource-inspection/2"`, `inspectionVersion: "print-resource-inspection/2.0"`) is a read-only, experimental observation of PDF resource definitions and bounded content-stream resource usage. It does not prove final visual visibility (clipping, overdraw, optional content), RIP/CMM behavior, printing outcome, print readiness, or PDF/X conformance. Every report sets `conformanceClaim: false` and exposes inspected, not-inspected, incomplete, and limited areas.

`rgb_derived_print_preview` is an experimental display aid. PDFium renders display RGB pixels; the worker then applies deterministic naive RGB-to-C/M/Y/K math. Metadata always states `approximate: true`, `colorManaged: false`, `outputIntentApplied: false`, `spotColorsPreserved: false`, and `overprintSimulated: false`. It is not a plate, real separation, RIP simulation, Total Area Coverage measurement, or ink-consumption estimate.

Page boxes are observations here; editing them is a separate experimental feature
(`page_box_editing`, `PageBoxesModal.svelte`, see `page-box-editing.md`) and the inspection panel
has no box controls. Box arrays written with inverted corners (ISO 32000-1 §7.9.5 allows any two
opposite corners) are normalized before observation (Prompt 14B). Font embedding is observed in the
descendant CIDFont of a Type0 font, and Type3 fonts count as embedded (Prompt 14B). The PDF/X-4
readiness checklist (`pdf-x-readiness-check.md`) builds on this inspection and stays separate from
it.

## Session and worker lifecycle

Both operations require `jobId`, `sessionId`, `expectedContentGeneration`, `physicalPageIndex`, and `requestId`. The main process creates an immutable private snapshot and launches the existing isolated job worker. The worker constructs result identity from the authoritative session context. Frontend runtime validation (`src/services/backend/prepressSchemas.js`) rejects unknown schemas, malformed arrays/numbers/base64 sizes, unsupported methodology metadata, inconsistent usage/encryption invariants, and stale identity.

Replacement, page/session/generation change, panel close, document transition, and unmount cancel the active job and invalidate its request ID. Inspection and preview workers receive a private cancellation marker and check it across pages, content streams, bounded scanline groups, PNG encodes, and serialization. A cancelled job does not emit a ready event.

## Inspection coverage and usage-level analysis

The bounded, deterministic, cycle-safe traversal covers direct and inherited page resources, nested Form XObjects, Image XObjects, Patterns, Shadings, ColorSpace dictionaries, alternate color spaces, OutputIntents, Font resources, ExtGState, effective page boxes, and page/Form/Pattern content streams (`Content::decode_strict`). Definitions, unique indirect objects, references, affected pages, usage counts, and used pages are distinct concepts.

Every `colorSpaces`, `spotColors`, `transparency`, and `fonts` observation carries `usageStatus`, `usageCount`, and `usedPages` (0-based, sorted, unique):

- `used_in_content`: active usage was observed in page `/Contents` or a `Do`-invoked Form XObject / Pattern content stream (`usageCount >= 1`, `usedPages.length >= 1`). Direct content-stream color spaces (`g`/`G`/`rg`/`RG`/`k`/`K`, default painting, or `BI` inline images) not defined in `/Resources/ColorSpace` are recorded with `definitionCount: 0`, `referenceCount: 0`, and `usageStatus: "used_in_content"`.
- `defined_not_observed_used`: defined in a resource dictionary, content-stream traversal completed for its affected pages, and no active usage was observed (`usageCount: 0`, `usedPages: []`). This is not an absolute "unused" proof because annotations, optional content visibility, and Type3 `CharProcs` are outside content-stream scope.
- `usage_incomplete`: no active usage was observed, but content-stream scanning did not complete on at least one affected page/stream due to budget exhaustion, decompression/parse error, or Form XObject cycle (`usageCount: 0`, `usedPages: []`).
- `usage_not_checked`: content-stream traversal could not run at all (for example, an encrypted document that could not be decrypted) (`usageCount: 0`, `usedPages: []`).

Tracked content-stream operators include graphics state stack (`q`/`Q`), color spaces and painting (`g`/`G`/`rg`/`RG`/`k`/`K` including `/DefaultGray`/`/DefaultRGB`/`/DefaultCMYK`, `cs`/`CS`, `sc`/`SC`/`scn`/`SCN`, `S`/`s`/`f`/`F`/`f*`/`B`/`B*`/`b`/`b*`), inline images (`BI`), XObjects (`Do` for Image color space and `/SMask`/`/Mask`, Form `/Group` and recursive `/Resources` inheritance), shadings (`sh`), extended graphics states (`gs`), and font selection + text painting (`Tf` with `Tj`/`TJ`/`'`/`"`).

When content-stream traversal finishes cleanly, `coverage.inspectedAreas` includes `"content_stream_usage"` and `"inline_images"`; otherwise `"content_stream_usage"` moves to `coverage.incompleteAreas`, `truncated` becomes `true`, and `summaryStatus` becomes `"inspection_incomplete"`. `coverage.resourceCounts` reports `contentStreamsInspected`, `contentOperatorsInspected`, `formXobjectInvocations`, and `inlineImages`. Annotations, optional content (`OCG`), external references, Type3 `CharProcs`, and clipping/overdraw visibility remain `not_inspected` or documented limitations.

ICCBased streams receive bounded `basic_header_only` inspection: presence, encoded/decoded size, digest, component count, alternate, declared size, `acsp`, version, device class, input space, and PCS where available. Tag correctness and transform usability are not checked.

## Encrypted PDF support

Structural and usage-level inspection runs inside the isolated job worker using `lopdf_compat` and worker-private session credentials (never in the main process, and never leaking passwords or temporary paths into reports, warnings, or errors). `documentFacts.encrypted` is paired with `documentFacts.encryptionStatus`:

- `not_encrypted` (`encrypted: false`)
- `decrypted_owner_only` (`encrypted: true`, empty user password)
- `decrypted_with_credential` (`encrypted: true`, decrypted with active session credential; PDFium page geometry also uses the worker-private credential)
- `credential_required`, `credential_rejected`, `decryption_unsupported` (`encrypted: true`): fail-closed report with `summaryStatus: "inspection_incomplete"`, `coverage.incompleteAreas` containing `"encryption"`, empty observation lists, and explicit warnings; never reported as clean.

## Limits

Inspection limits cover pages (`10_000`), objects (`100_000`), traversal depth (`64`), resource references (`200_000`), color spaces (`20_000`), ICC count (`256`) and bytes (`16 MiB` single / `64 MiB` total), OutputIntents (`64`), spots (`4_096`), fonts (`20_000`), transparency observations (`20_000`), content-stream decompressed bytes (`8 MiB`/stream, `64 MiB` total), content streams (`20_000`), content operators (`250_000`/stream, `2_000_000` total), graphics-state stack (`128`), Form XObject recursion depth (`16` + cycle set), Form invocations (`500`/page, `5_000` total), content-scan duration (`15_000 ms`), findings (`4_096`), and report/worker response size. Preview validates finite scale and threshold, page bounds, dimensions, overflow-safe pixel count, each PNG size, combined encoded size, and runtime timeout. Limit exhaustion is an incomplete/typed failure, never a clean result.
