# Tauri IPC Inventory

> Current-state note — 2026-07-28, Aşama 2: The detailed Prompt 0 inventory below
> is retained as historical evidence and its line numbers/counts are not the
> current public frontend matrix. The canonical active-PDF surface now uses
> `sessionId` plus `contentGeneration` (render) or
> `expectedContentGeneration` (read/job). Legacy path-native active-PDF
> contracts/wrappers/facades are removed from `contracts.js`, backend barrels,
> and `pdfState.js`.

> Current-state note — 2026-10-16: the unused `ThumbnailItem.svelte` (no importer
> since the initial project commit; the sidebar uses `Thumbnail.svelte`) and
> `SanitizationInspectionPanel.svelte` (inspection facts render inside
> `SanitizationPanel.svelte`) were deleted. Their rows below are historical.

> Current-state note — 2026-10-16: the never-registered Rust commands
> `export_pdf_page_to_image` and `burn_annotations_to_pdf` were deleted together
> with the `burnAnnotationsToPdf` contract/wrapper. Their rows in the historical
> Prompt 0 tables below are retained only as evidence of the old surface.

> Current-state note — 2026-11-06: `merge_pdfs` has no frontend caller and is
> not registered in `generate_handler!`. The `mergePdfs` contract, backend
> wrapper/barrel export, `pdfState.mergePdfs` facade and `mergePdfsDirectAction`
> were removed; the command palette "Başka Bir PDF ile Birleştir" and the
> merge/split modal both call `merge_session_pdfs` via `pdfState.mergeSessionPdfs`.
> `manipulation::merge_pdfs` stays in Rust only for `tests/b4_integration_gaps.rs`
> and `manipulation::tests`. `architecture.test.js` asserts both the missing
> handler registration and the missing frontend contract/command string.

> Current-state note — 2026-12-31, Item 37 (Recent Files: Missing/Moved Handling & At-Rest Path Privacy):
> - Existing platform config commands `read_app_config() -> Result<Option<String>, String>` (`readAppConfig`)
>   and `write_app_config(contents: String) -> Result<(), String>` (`writeAppConfig`) preserve their
>   exact wire signatures while encrypting all path-bearing sections (`recentFiles`, `documentStates`,
>   `readingAnalytics`) at rest inside the backend-owned `_privatePathsVault` envelope in `app_config.json`
>   (HKDF-SHA256 + ChaCha20 + HMAC-SHA256 Encrypt-then-MAC, 512 B block padding, `<= 1 MiB` total file
>   size, atomic write with Unix `0o600` / Windows current-user ACL; key stored in
>   `<app_data_dir>/.vault/app_config.key` with DPAPI on Windows and `0o700`/`0o600` on Unix).
>   `externalValidation.verapdfPath` remains plain JSON at top level for `external_validation/session.rs`.
>   Legacy plaintext `app_config.json` is migrated automatically on first `read_app_config`; mixed
>   vault+plaintext or tampered/unreadable configs fail closed and are quarantined as `0o600`/ACL
>   `app_config.corrupt-*.json`. Frontend `write_app_config` calls carrying `_privatePathsVault` are rejected.
> - Two new async (`spawn_blocking`) platform commands are registered in `generate_handler!` and
>   wired through `contracts.js`, `platform.js`, and `configManager.js` (no PDFium/lopdf in main process):
>   - `check_recent_files_status(paths: Vec<String>) -> Result<Vec<RecentFileStatusEntry>, String>`
>     (`checkRecentFilesStatus`, max 64 paths per call, max 4096 bytes per path; `[]` returns `[]`):
>     performs non-blocking metadata + 0-byte read access checks (`O_NOFOLLOW | O_NONBLOCK` on Unix),
>     rejects private roots (`temp_root`, `persistent_history_root`, `app_data_dir`) and direct file
>     symlinks, and returns camelCase `Array<{ path, status: "exists" | "missing" | "unreadable", sizeBytes: number | null, modifiedUnixMs: number | null }>` in input order.
>   - `relocate_recent_file(old_path: String, new_path: String) -> Result<RelocateRecentFileResult, String>`
>     (`relocateRecentFile`, JS payload `{ oldPath, newPath }`, each `1..=4096` bytes): validates `newPath`
>     as an existing readable regular non-symlink file outside private roots without opening PDF content,
>     then under the config lock atomically updates `recentFiles` (preserving order & deduplicating) and
>     transfers `documentStates[oldPath]` and `readingAnalytics[oldPath]` to `newPath` (preserving existing
>     records when `oldPath === newPath` or when `oldPath` has no state), returning camelCase
>     `{ configJson: string, transferredDocumentState: boolean, transferredReadingAnalytics: boolean }`.

> Current-state note — 2026-12-30, Item 33 (Bionic Reading — Whole-Document & Multi-Page Support):
> - A new session-native, cancellable snapshot job command
>   `extract_session_pages_text(jobId, sessionId, expectedContentGeneration, pages: u32[])`
>   (`extractSessionPagesText`, wrapper in `src/services/backend/session.js` returning a cancellable
>   `runSessionJob` handle `{ jobId, promise, cancel }`) extracts structured per-page text inside the
>   ephemeral job worker (`JobCommand::ExtractPagesText`, `copy_jobs::produce_pages_text`) using
>   canonical PDFium `full_page_text` on the immutable session snapshot (preserving encrypted session
>   credential forwarding and generation checks).
> - Payload `pages` uses 0-based physical PDF page indices: `[]` extracts all pages `0..totalPageCount`;
>   non-empty preserves the requested order (supporting viewer `pageOrder` remapping, chunked pagination,
>   and custom page ranges) and preserves blank/scanned pages as `{ pageIndex, text: "" }` without injecting
>   `--- Sayfa N ---` delimiters.
> - Returns `SessionJobOutcome<ExtractedPagesText>` with camelCase JSON
>   `{ totalPageCount: number, pages: [{ pageIndex: number, text: string }] }`.
> - Limits & cancellation: enforces `MAX_JOB_PAGES = 10_000` (`SESSION_JOB_INPUT_LIMIT_EXCEEDED` for
>   explicit `pages.len() > 10_000`; `SESSION_JOB_OUTPUT_LIMIT_EXCEEDED` for empty `pages` on >10,000-page
>   PDFs), cumulative `MAX_JOB_TEXT_CHARS = 32 * 1024 * 1024` and `MAX_JOB_TEXT_BYTES = 64 * 1024 * 1024`
>   (`SESSION_JOB_OUTPUT_LIMIT_EXCEEDED`, no silent truncation), `SESSION_JOB_INVALID_PAGE` for out-of-range
>   indices, and cooperative per-page cancellation via `cancel_session_job` (`SessionJobOutcome::Cancelled`).
> - Existing `export_session_text_content`, `export_session_text_to_file`, and standalone image Vision OCR
>   Bionic Reading (`perform_ocr_on_image`) remain 100% unchanged.

> Current-state note — 2026-12-30, Item 32 (Text-to-Speech — Linux Support):
> - `speak_text(text: String, voice: Option<String>) -> SpeechStarted { generation, voice, voice_fallback, cancelled }`
>   (`speakText`) and `stop_speaking() -> ()` (`stopSpeaking`) keep their exact wire signatures and
>   `tts://finished` (`SpeechFinished { generation, status: "completed" | "failed", message }`)
>   event contract across macOS (`say`), Windows (`powershell.exe` constant `-EncodedCommand`
>   `System.Speech` via `ANTIGRAVITY_TTS_TEXT_PATH`), and Linux (`espeak-ng` preferred, fallback
>   `espeak`, discovered strictly from absolute `PATH` directories).
> - Both commands remain protected (`PROTECTED_CONTRACT_IDS`, excluded from `services/backend/index.js`,
>   guarded by `text_to_speech` — now `experimental` on `macos | windows | linux`).
> - Security & lifecycle boundaries on all three desktop platforms: user text is never passed on
>   argv or through a shell (written to a `0600` UTF-8 `TempPath` file; Linux passes `-f <path>`),
>   `SpeechController` kills/reaps only its own spawned child process (`spd-say` and `festival` are
>   intentionally excluded), voice validation rejects unsafe/flag-like names (`MAX_VOICE_CHARS = 64`),
>   and voice discovery (`say -v '?'` / `<engine> --voices`) runs outside the cache lock with bounded
>   timeout (`3s`) and stdout (`512 KiB`). On Linux, `voice: None` uses the engine default without
>   running `--voices` (`ttsActionController.js` sends `null` on Linux/Windows and `"Yelda"` on macOS);
>   when neither `espeak-ng` nor `espeak` is installed, `speak_text` returns an actionable Turkish error.

> Current-state note — 2026-12-29, Item 31 (OCR: Language Refresh, Standalone Image Vision OCR, Unified Scanned-Page Detection):
> - `get_available_ocr_languages` (`getAvailableOcrLanguages`) now accepts an optional
>   `forceRefresh: boolean` field (`force_refresh: Option<bool>`, defaulting to `false` when omitted
>   via `{}` payload). Backend caches successful probes with a 300 s TTL and failed probes with a
>   60 s backoff using non-blocking single-flight coordination; `forceRefresh: true` bypasses both
>   TTL and backoff so newly installed Tesseract language packs can be discovered without restarting
>   the app (`OcrLayer.svelte` and `SearchablePdfModal.svelte` "Dilleri yenile" controls; automatic
>   single-refresh retry in `export_as_searchable_pdf` and `run_ocr_on_page`).
> - A new protected platform command `perform_ocr_on_image(path, rotation?, flipH?, flipV?)`
>   (`performOcrOnImage`, listed in `PROTECTED_CONTRACT_IDS`, excluded from `services/backend/index.js`,
>   guarded by `macos_vision_ocr` via `performOcrOnImageAction`) enables standalone image OCR via
>   Apple Vision on macOS while keeping `perform_ocr_on_page(jobId, sessionId, expectedContentGeneration, pageIndex)`
>   strictly session-native. It runs in `spawn_blocking`, rejects private temp/history roots before
>   and after `canonicalize()`, opens via `O_RDONLY | O_NOFOLLOW | O_NONBLOCK` on Unix, validates
>   regular file + size (`1..=256 MiB`) and decoded `Png | Jpeg | WebP | Bmp` image (`<= 16384x16384` px),
>   applies optional viewer rotation/flip into a `0o700` RAII `TempDir` PNG for `antigravity-macos-helper ocr`
>   (120 s timeout, bounded stdout/stderr), returns `""` when no text is detected, and fails closed
>   with `FEATURE_UNAVAILABLE` on non-macOS targets.
> - `detect_scanned_pages` (`SessionJobOutcome<Vec<bool>>`) and `searchable_pdf::plan` share one
>   unified PDFium classifier inside the ephemeral job worker (display-space `PageFrame`, nested
>   Form XObject image traversal up to depth 8, micro-image filtering, sweep-line union image
>   coverage, meaningful body text vs margin-band header/footer stamp detection), keeping wire types
>   (`Vec<bool>`, `SkipReason`: `has_text | no_image | ocr_failed | no_words`) backwards-compatible.

> Current-state note — 2026-12-29, Item 29 (Encrypted PDF Mutation Support & Granular Permissions):
> `DocumentSessionSnapshot` now exposes `encrypted: boolean` (default `false` when unprotected) and
> `permissions: { modify, annotate, fillForms, assemble, authorForms, print, copy }` (camelCase,
> derived from raw PDFium `FPDF_GetSecurityHandlerRevision` / `FPDF_GetDocPermissions` across RC4,
> AES-128, and AES-256 R5/R6; all `true` when unprotected) alongside `editable: boolean`
> (`!encrypted || any mutation permission`) and `readOnlyReason: string | null`.
> All 20 incremental session mutations (`RotatePage`, `DeletePages`, `ReorderPages`, `InsertBlankPage`,
> `ImportPages`, `AddAnnotation`, `AddAnnotationReply`, `DeleteAnnotation`, `FillFormFields`,
> `ResetFormFields`, `AuthorFormFields`, `DetectFormFields`, `SetMetadata`, `SetPageLabels`,
> `SetOutline`, `PageMarks`, `SetPageBoxes`, `AutoTag`, `SetReadingOrder`, `ImportXfdf`) now support
> permitted encrypted PDFs while preserving the document's original encryption and security handler
> revision. Attempting a mutation forbidden by the PDF `/P` permissions fails closed with
> `DOCUMENT_SESSION_PERMISSION_DENIED`. The two full-rewrite mutations (`ExtractPages` and
> `FlattenFormFields`) remain fail-closed on encrypted sessions with
> `DOCUMENT_SESSION_ENCRYPTED_UNSUPPORTED` to prevent silent decryption. Persistent undo history
> remains disabled for all encrypted PDFs (`state.encrypted == true`).

> Current-state note — 2026-12-29, Item 28 (Metadata: Editable Creator & Producer + XMP Creation):
> `get_session_pdf_metadata` (`getSessionPdfMetadata`) returns all 6 string fields
> `{ title, author, subject, keywords, creator, producer }` from PDFium (frontend normalizes
> missing `producer` defensively via `?? ""`). `update_session_metadata` (`updateSessionMetadata`)
> extends `documentMetadataEdit` (`DocumentMetadataEdit`) to require all 6 strings
> `{ title, author, subject, keywords, creator, producer }` (unknown keys rejected pre-invoke in
> `contracts.js`). It runs as `MutationRecipe::SetMetadata` inside the isolated job worker via
> incremental `StructureWriter`, updates `/Info` and existing XMP (or creates an uncompressed
> ISO 32000-2 `/Type /Metadata /Subtype /XML` XMP packet when absent and at least one field is
> non-empty), and verifies all 6 fields by PDFium readback.

> Current-state note — 2026-12-28, Item 27 (Split PDF by Max File Size):
> A new isolated session snapshot job command `split_session_pdf_by_size`
> (`splitSessionPdfBySize`, `PROTECTED_CONTRACT_IDS`) is registered in `generate_handler!`:
> payload `{ jobId, sessionId, expectedContentGeneration, maxBytes, outputDir, overwrite }`
> (`maxBytes` validated integer in `[10 * 1024, 2 * 1024 * 1024 * 1024]`; invalid values are
> rejected pre-invoke in `contracts.js` and on the backend with `SESSION_JOB_INVALID_SPLIT_SIZE`,
> private `outputDir` paths are rejected, and existing output files fail with
> `SESSION_JOB_OUTPUT_CONFLICT` when `overwrite` is `false`). It runs exclusively inside the
> ephemeral job worker (`JobCommand::SplitPdfBySize`) with PDFium on the immutable session
> snapshot, validates each output with `validate_job_pdf_output`, publishes atomically with
> `accept_job_output_set`, and returns `SessionJobOutcome<SplitBySizeOutcome>`
> (`{ outputs, parts: [{ startPage, endPage, byteSize, exceedsLimit, outputPath }], signaturesInvalidated }`).

> Current-state note — 2026-12-27, Item 25 (Print: Labels Layout, Duplex, and Windows Paper/Duplex Propagation):
> `print_session_pdf` (`printSessionPdf`) keeps its top-level command signature
> (`jobId, sessionId, expectedContentGeneration, pageRange?, layout?`), and extends
> `PrintLayoutRequest` (`layout`, camelCase, validated pre-invoke in `contracts.js` against all 21
> `print_layout::PAPERS` names) with:
> - optional `duplex` (`"off" | "long_edge" | "short_edge"`, defaulting to `"off"` when omitted;
>   ignored for `booklet` [which forces `short_edge` for `both` and `off` for `front`/`back`] and
>   `labels` [always `off`]); propagated to CUPS (`media=` / `sides=`) on macOS/Linux and to the
>   constant `-EncodedCommand` PowerShell script (`ANTIGRAVITY_PRINT_*` env vars, PrintTicket XML
>   with `Set-PrintConfiguration` fallback and post-print restore) on Windows;
> - new `mode.kind = "labels"` variant (`columns` 1..=20, `rows` 1..=40, `columns * rows <= 256`,
>   non-negative finite `marginTopPoints`/`marginBottomPoints`/`marginLeftPoints`/`marginRightPoints`/
>   `horizontalGapPoints`/`verticalGapPoints`, derived cell width/height `>= 12.0` pt with `"auto"`
>   orientation keeping portrait, `order` in `"horizontal" | "horizontal_reversed" | "vertical" |
>   "vertical_reversed"`, `fill` in `"per_page" | "repeat_sheet"`, optional `startPosition`
>   `1..=(columns * rows)` [default 1], optional `border` [default false], optional `autoRotate`
>   [default true]).

> Current-state note — 2026-12-27, Item 24 (XFDF/FDF Support, IRT Replies, and Rich Text):
> `export_session_xfdf` (`exportSessionXfdf`) accepts an optional validated `format` parameter
> (`"xfdf" | "fdf"`, defaulting to `"xfdf"` when omitted; invalid strings are rejected pre-invoke by
> `contracts.js` and on the backend with `SESSION_XFDF_INVALID`). `import_session_xfdf`
> (`importSessionXfdf`) keeps its exact signature; the main process only bounds/stages raw bytes
> (≤16 MiB) and the isolated job worker auto-detects `%FDF-` vs XFDF XML from file bytes. Its
> `XfdfSummary` payload adds backwards-compatible `format` (`"xfdf" | "fdf"`) and `replies` (count
> of imported `/IRT` replies included in `annotations`) fields alongside `fields`, `annotations`,
> and `skippedAnnotations`.

> Current-state note — 2026-12-26, Item 20 (Document Compare — Visual Diff Regions):
> `compare_session_pdf` (`compareSessionPdf`, `PROTECTED_CONTRACT_IDS`) accepts an optional validated
> `mode` parameter (`"both" | "text" | "visual"`, defaulting to `"both"`; invalid values are rejected
> pre-invoke by `contracts.js`). It runs read-only in the ephemeral isolated job worker
> (`JobCommand::CompareDocuments { other_input_name, current_is_old, mode }`, preserving
> `JOB_WORKER_PROTOCOL_VERSION = 12` via `#[serde(default)]` and adding per-page cooperative
> cancellation via `PREPRESS_CANCELLATION_MARKER`). The response `SessionJobOutcome<DocumentComparison>`
> includes `mode`, `oldPageCount`, `newPageCount`, text `changes`, and optional `visual: VisualComparison`
> (`pages` with PDFium display-space `NormalizedPageRect` regions, `changedPages`, `totalRegions`,
> `comparedPages`, `totalPairedPages`, `truncatedPages` [cap 200 paired pages], `truncatedRegions`,
> `sizeMismatchPages`, `extraPagesInCurrent`, `extraPagesInOther`).

> Current-state note — 2026-12-24, Item 17 (Annotations: Line, Arrow, Polygon, FreeText, Stamp, and IRT Replies):
> `add_session_annotation` (`addSessionAnnotation`, `PROTECTED_CONTRACT_IDS`) is extended to support 13
> `annotType` values (`Highlight`, `Underline`, `StrikeOut`, `Squiggly`, `Square`, `Circle`, `Ink`,
> `Text`, `Line`, `Arrow`, `Polygon`, `FreeText`, `Stamp`) and an optional validated `options` object
> (`AnnotationOptions`, camelCase, `deny_unknown_fields`): `points` (2 normalized points for `Line`/`Arrow`,
> 3..=256 for `Polygon`), `strokeWidth` (`0.5..=24.0`), `fillColor` (`""` or `#RRGGBB`), `opacity`
> (`0.05..=1.0`), `lineEnding` (`"ClosedArrow" | "OpenArrow"`, `Arrow` only), `fontSize` (`6.0..=72.0`,
> `FreeText` only), `stampName` (`"Approved" | "Draft" | "Confidential" | "Reviewed" | "Final" | "NotApproved"`,
> `Stamp` only), and `author` (`<= 255` chars, no control chars). A new isolated session mutation command
> `add_session_annotation_reply(sessionId, expectedContentGeneration, pageIndex, parentAnnotId, contents, author?)`
> (`addSessionAnnotationReply`, `PROTECTED_CONTRACT_IDS`, `MutationRecipe::AddAnnotationReply`) writes an
> `/IRT` indirect reference + `/RT /R` reply incrementally and is guarded by `guardFeatureAction("annotation", ...)`
> and `ensureSignedIncrementalEditAccepted(...)`. `get_session_page_annotations` enriches `AnnotationData` with
> `/NM`, `/IRT` (`parent_id`, `parent_nm`, `reply_type`), `author`, `modified_at`, `subject`, `stamp_name`, and
> `line_endings`; `delete_session_annotation` accepts either a 0-based index or `/NM` and cascade-deletes
> transitive `/IRT` replies and linked `/Popup` annotations in one atomic incremental save.

> Current-state note — 2026-12-23, Item 16 (Form Filling: Reset, Flatten, Glyph-Loss Option A, XFA Guards):
> Two new isolated session mutation commands are registered in `generate_handler!`:
> `reset_session_form_fields(sessionId, expectedContentGeneration, pages)` (`MutationRecipe::ResetFormFields`,
> returns `{ snapshot, resetCount, skippedReadOnlyCount, skippedSignatureCount }`, incremental save) and
> `flatten_session_form_fields(sessionId, expectedContentGeneration, pages)` (`MutationRecipe::FlattenFormFields`,
> returns `{ snapshot, flattenedWidgetCount, preservedAnnotationCount, signaturesInvalidated }`, widget-only
> flatten preserving non-widget annotations; full rewrite invalidating signatures). Both contracts are listed in
> `PROTECTED_CONTRACT_IDS` and guarded by `form_editing` + `signatureLossGuard.js` (`ensureSignedFormResetAccepted`
> / `ensureSignedFormFlattenAccepted`). Existing `fill_session_form_fields` now returns `FormFillResult`
> (`{ snapshot, appearanceWarnings: [{ pageIndex, annotIndex, fieldName, undrawnChars, storedValue }] }`) for
> Option A post-write undrawn-glyph detection & DOM fallback overlay. Dynamic XFA (`FormType::XfaFull`) fails closed
> with `FORM_XFA_UNSUPPORTED` across fill/reset/flatten and returns `[]` from `get_session_page_form_fields`;
> hybrid `FormType::XfaForeground` allows AcroForm-layer operations with an explicit frontend notice.

> Current-state note — 2026-12-21, Prompt 11 G4 + G5 (`OPTION_4`): Four new signature commands are
> registered in `generate_handler!`: `get_signature_settings()`, `save_signature_settings(settings)`,
> `import_trust_anchor_file(filePath, label?)`, and `enable_session_pades_ltv(jobId, sessionId,
> expectedContentGeneration, targetPath, tsaEndpointId?, addArchiveTimestamp?)`. Existing signing
> commands `create_session_pades_signature` and `create_session_pades_signature_keychain` now accept
> optional `padesLevel` (`"b_b" | "b_t" | "b_lt" | "b_lta"`) and `tsaEndpointId` parameters, and
> `inspect_session_signatures` evaluates G4 trust chains and G5 timestamps/revocation/DSS according
> to persisted `SignatureSettings` (fail-closed offline by default).

> Current-state note — 2026-12-15, Prompt 14B: `run_session_pdf_x_readiness_check(jobId,
> sessionId, expectedContentGeneration, requestId, target)` (snapshot job `CheckPdfXReadiness`,
> read-only, cooperative cancellation) is registered with the `runSessionPdfXReadinessCheck`
> contract (`target` only `PDF/X-4`, unknown keys rejected). Its report `pdf-x-readiness/1` is
> validated by `validatePdfXReadinessReport` (`conformanceClaim` must be false). No PDF/X export
> command exists.

> Current-state note — 2026-12-13, Prompt 14A: `get_session_page_boxes(jobId, sessionId,
> expectedContentGeneration, request: { pages, edit? })` (snapshot job `InspectPageBoxes`, read-only;
> with `edit` it returns the plan without applying it) and `set_session_page_boxes(sessionId,
> expectedContentGeneration, edit: { pages, changes })` (`MutationRecipe::SetPageBoxes` through
> `mutate_isolated`, one undo step) are registered with the `getSessionPageBoxes` /
> `setSessionPageBoxes` contracts (unknown keys rejected, MediaBox not accepted, one change per box,
> spec fields exact per `kind`).

> Current-state note — 2026-12-13, Prompt 13B: `get_session_reading_order(jobId,
> sessionId, expectedContentGeneration)` (snapshot job `InspectReadingOrder`, read-only) and
> `set_session_reading_order(sessionId, expectedContentGeneration, edit: { moves, tabs })`
> (`MutationRecipe::SetReadingOrder` through `mutate_isolated`, one undo step) are registered
> with the `getSessionReadingOrder` / `setSessionReadingOrder` contracts (unknown keys
> rejected, tab orders S/R/C only).

> Current-state note — 2026-12-12, Prompt 13A: `auto_tag_session(sessionId,
> expectedContentGeneration, request: { language? })` is registered and has the
> `autoTagSession` contract (unknown keys rejected, language ≤ 35 chars). It runs
> `MutationRecipe::AutoTag` through `mutate_isolated` (job worker, snapshot copy, one
> undo step). No alt-text or reading-order command exists.

Current path exceptions are deliberate: session-open/encryption preflight,
external operands such as merge inputs/images/batch inputs, and user-selected
output targets. Active PDF sharing remains
`share_file_macos(sessionId, expectedContentGeneration)`; independent files use
`share_external_file_macos(path)`. PDF page OCR remains
`perform_ocr_on_page(jobId, sessionId, expectedContentGeneration, pageIndex)`;
standalone image OCR on macOS uses the isolated external-file command
`perform_ocr_on_image(path, rotation?, flipH?, flipV?)`. The public session snapshot omits source
and working-copy paths. Metadata reads use PDFium; metadata, page-label and outline writes are isolated
session mutations (`SetMetadata`, `SetPageLabels`, `SetOutline`) written incrementally
with lopdf in the job worker; alt-text writes are not exposed. Page copies
(`import_session_pages`) and XFDF/FDF imports (`import_session_xfdf`) are isolated
session mutations (`ImportPages`, `ImportXfdf`); a source PDF chosen by the user
is copied into the job directory by the mutation engine, never passed to the
worker as a path. Password-protected copies (`save_session_security_copy`), optimized
copies (`save_session_optimized_copy`), XFDF/FDF
exports, embedded-image exports and Markdown notes (`export_session_notes_markdown`,
built in Rust from the snapshot's PDF annotations; the webview sends no note text)
are snapshot jobs that publish files outside the session; `create_pdf_from_images` writes a new PDF from images without
opening any PDF.

Bu envanter `src-tauri/src/**/*.rs` altındaki bütün `#[tauri::command]`
tanımlarını, `src-tauri/src/lib.rs:970-1037` içindeki
`tauri::generate_handler![...]` kaydını ve `src/**/*.{svelte,js,ts}` altındaki
`invoke()` call-site'larını statik olarak karşılaştırır.

## Özet

| Ölçüm | Sayı |
|---|---:|
| Total Registered Commands in `generate_handler!` | 65 |
| Session PDF Operation Commands | 28 |
| Legacy Unsessioned Render Commands Removed | 4 (`render_page`, `render_thumbnail`, `set_active_render_document`, `cancel_render_request`) |
| Invalid / Broken IPC Call-sites | 0 |
| Contract Schema Coverage | 100% |

Beş fiziksel çift tanım `cfg(target_os = "macos")` ve
`cfg(not(target_os = "macos"))` dallarındaki
`scan_with_continuity_camera_into_session` (2026-11-18'e kadar
`trigger_continuity_camera_scan`), `speak_text`, `stop_speaking`,
`share_file_macos` ve `perform_ocr_on_page` command'larıdır.

Tauri'nin varsayılan frontend anahtar dönüşümünde Rust `snake_case`
parametreleri JavaScript `camelCase` olarak gönderilir. Aşağıdaki karşılaştırma
bu dönüşümü hesaba katar. Rust `State` ve `AppHandle` parametreleri Tauri
tarafından enjekte edildiği için istemci payload sütunundan çıkarılmıştır.

## Rust command ve handler envanteri

| Command | Rust istemci parametreleri | Tanım / koşul | Handler | Statik frontend call-site |
|---|---|---|:---:|---|
| `get_session_structure_tree` | `session_id: String; expected_content_generation: u64` | `src-tauri/src/document_session.rs`, pub async | evet | `src/components/A11yPanel.svelte` through `session.js` |
| `audit_session_accessibility` | `session_id: String; expected_content_generation: u64` | `src-tauri/src/document_session.rs`, pub async | evet | `src/components/A11yPanel.svelte` through `session.js` |
| `get_session_page_sizes` | `session_id: String; expected_content_generation: u64` | `src-tauri/src/document_session.rs`, pub async; worker `GetPageSizes` | evet | `src/services/pageSizeStore.js` through `viewer.js` (`getPageSizes`) — PdfPage placeholder heights |
| `build_semantic_index` | `job_id: String; session_id: String; expected_content_generation: u64; chunk_size: usize; chunk_overlap: usize; embed_model: String; request_id: String` | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:39` |
| `semantic_search` | `session_id: String; expected_content_generation: u64; query: String; top_k: usize; embed_model: String; expected_chunk_size: usize; expected_chunk_overlap: usize; request_id: String` | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:60` |
| `query_document_rag` | `session_id: String; expected_content_generation: u64; prompt: String; history: Vec<ChatMessage>; llm_model: String; embed_model: String; expected_chunk_size: usize; expected_chunk_overlap: usize; request_id: String` | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:82` |
| `summarize_selection_or_page` | `text_content: String; target_length: String; llm_model: String; request_id: String; caller_attempt_id: String` | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:101` |
| `configure_ai_endpoint` | `url: String; remote_approved: bool; private_network_approved: bool` | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:7` |
| `preview_ai_endpoint` | `url: String` | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:14` |
| `get_ai_endpoint_status` | — | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:19` |
| `clear_ai_endpoint_config` | — | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:21` |
| `cancel_ai_request` | `request_id: String; session_id: Option<String>; expected_content_generation: Option<u64>; caller_attempt_id: Option<String>` | `src-tauri/src/ai.rs`, pub async | evet | `src/services/backend/ai.js:23` |
| `add_annotation` | `file_path: String; page_index: u32; annot_type: String; rect: RectData; color: String; contents: Option<String>` | `src-tauri/src/annotations.rs:104`, pub sync | evet | `src/pdfState.js:119` |
| `delete_annotation` | `file_path: String; page_index: u32; annot_id: String` | `src-tauri/src/annotations.rs:167`, pub sync | evet | `src/pdfState.js:128` |
| `save_pdf_with_annotations` | `file_path: String; output_path: String` | `src-tauri/src/annotations.rs:199`, pub sync | evet | `src/pdfState.js:137` |
| `scan_batch_inputs` | `paths: Vec<String>; recursive: bool` | `src-tauri/src/batch.rs`, pub async | evet | `src/services/backend/batch.js` |
| `start_batch` | `request: BatchRequest` (girdiler, tiplenmiş işlem, çıktı klasörü, çakışma politikası) | `src-tauri/src/batch.rs`, pub async | evet | `src/services/backend/batch.js` |
| `cancel_batch` | `batch_id: String` | `src-tauri/src/batch.rs`, pub async | evet | `src/services/backend/batch.js` |
| `get_batch_status` | `batch_id: Option<String>` | `src-tauri/src/batch.rs`, pub async | evet | `src/services/backend/batch.js` |
| `reveal_batch_output_dir` | `batch_id: String` | `src-tauri/src/batch.rs`, pub async | evet | `src/services/backend/batch.js` |
| `print_pdf` | `file_path: String; page_range: Option<Vec<u32>>` | `src-tauri/src/export.rs:9`, pub sync | evet | `src/pdfState.js:192` |
| `export_pages_as_images` | `file_path: String; pages: Vec<u32>; output_dir: String; format: String; dpi: f32` | `src-tauri/src/export.rs:78`, pub sync | evet | `src/pdfState.js:201` |
| `export_text_content` | `file_path: String; pages: Vec<u32>; format: String` | `src-tauri/src/export.rs:122`, pub sync | evet | `src/pdfState.js:210` |
| `export_pdf_page_to_image` | `path: String; page_index: u32; target_path: String; format: String` | `src-tauri/src/lib.rs:139`, private async | evet | `src/App.svelte:1127` |
| `get_pdf_metadata` | `path: String` | `src-tauri/src/lib.rs:189`, private sync | evet | `src/App.svelte:883`; `src/pdfState.js:154` |
| `set_pdf_metadata` | `source_path: String; metadata: PdfMetadata; target_path: String` | `src-tauri/src/lib.rs:216`, private sync | evet | `src/App.svelte:1097` |
| ~~`trigger_continuity_camera_scan`~~ | macOS `source_pdf_path: String`; diğer platform `_source_pdf_path: String` | ~~`src-tauri/src/lib.rs:245/308`, private sync, platform `cfg`~~ | ~~evet~~ hayır (2026-11-18: kaldırıldı; kullanıcı PDF yolu alan stub her zaman `FEATURE_UNAVAILABLE` döndürüyordu. Yerine oturum tabanlı `scan_with_continuity_camera_into_session`.) | ~~`src/App.svelte:1168`~~ yok |
| `speak_text` | macOS `text: String; voice: Option<String>`; diğer platform `text: String; _voice: Option<String>` | `src-tauri/src/lib.rs:315/336`, private sync, platform `cfg` | evet | `src/App.svelte:1198` |
| `stop_speaking` | — | `src-tauri/src/lib.rs:353/360`, private sync, platform `cfg` | evet | `src/App.svelte:1182,1468` |
| `share_file_macos` | macOS `file_path: String`; diğer platform `_file_path: String` | `src-tauri/src/lib.rs:371/400`, private sync, platform `cfg` | evet | `src/App.svelte:1209` |
| `perform_ocr_on_page` | macOS `path: String; page_index: u32`; diğer platform `_path: String; _page_index: u32` | `src-tauri/src/lib.rs:407/463`, private async/sync, platform `cfg` | evet | `src/App.svelte:1147,1193,1220` |
| `extract_pages` | `source_path: String; page_indices: Vec<u32>; target_path: String` | `src-tauri/src/lib.rs:513`, private sync | evet | `src/App.svelte:1428` |
| `read_image_file` | `path: String; rotation: i32; flip_h: bool; flip_v: bool` | `src-tauri/src/lib.rs:567`, private async (`spawn_blocking`), `render-frame/1` binary yanıt | evet | `src/services/backend/document.js:4` |
| `convert_and_save_image` | `source_path: String; target_path: String; format: String; rotation: i32; flip_h: bool; flip_v: bool` | `src-tauri/src/lib.rs:618`, private async (`spawn_blocking`) | evet | `src/services/backend/document.js:7` |
| `reorder_pdf_pages` | `source_path: String; page_order: Vec<u32>; target_path: String` | `src-tauri/src/lib.rs:687`, private sync | evet | `src/App.svelte:1834` |
| `burn_annotations_to_pdf` | `source_path: String; annotations_json: String; target_path: String` | `src-tauri/src/lib.rs:783`, private sync | evet | `src/pdfState.js:14` |
| `rotate_page` | `file_path: String; page_index: u32; degrees: i32` | `src-tauri/src/manipulation.rs:14`, pub sync | evet | `src/pdfState.js:27` |
| `delete_pages` | `file_path: String; page_indices: Vec<u32>` | `src-tauri/src/manipulation.rs:37`, pub sync | evet | `src/pdfState.js:31` |
| `insert_blank_page` | `_file_path: String; _at_index: u32; _width: f32; _height: f32` | `src-tauri/src/manipulation.rs:64`, pub sync | evet | `src/pdfState.js:39` |
| `merge_pdfs` | `file_paths: Vec<String>; output_path: String` | `src-tauri/src/manipulation.rs:69`, pub sync | ~~evet~~ hayır (2026-11-06: frontend çağıranı yok, Tauri'ye kayıtsız; yalnız Rust testleri (`tests/b4_integration_gaps.rs`, `manipulation::tests`) kullanır. Birleştirme `merge_session_pdfs` ile yapılır.) | ~~`src/App.svelte:1810`; `src/pdfState.js:43`~~ yok |
| `split_pdf` | `file_path: String; ranges: Vec<(u32,u32)>; output_dir: String` | `src-tauri/src/manipulation.rs:90`, pub sync | evet | `src/pdfState.js:47` |
| `get_form_fields` | `_file_path: String` | `src-tauri/src/manipulation.rs:130`, pub sync | evet | `src/pdfState.js:51` |
| `update_form_field` | `_file_path: String; _field_id: String; _value: String` | `src-tauri/src/manipulation.rs:135`, pub sync | evet | `src/pdfState.js:55` |
| `reorder_pages` | `file_path: String; new_order: Vec<u32>` | `src-tauri/src/manipulation.rs:140`, pub sync | evet | `src/pdfState.js:35` |
| `detect_scanned_page` | `file_path: String; page_index: u32` | `src-tauri/src/ocr.rs:20`, pub sync | evet | `src/pdfState.js:64` |
| `get_available_ocr_languages` | — | `src-tauri/src/ocr.rs:40`, pub sync | evet | `src/pdfState.js:73` |
| `run_ocr_on_page` | `file_path: String; page_index: u32; lang: String` | `src-tauri/src/ocr.rs:46`, pub sync | evet | `src/pdfState.js:81` |
| `export_as_searchable_pdf` | `_file_path: String; _output_path: String; _lang: String` | `src-tauri/src/ocr.rs:84`, pub sync | evet | `src/pdfState.js:85` |
| `check_pdf_encrypted` | `file_path: String` | `src-tauri/src/pdf_engine/mod.rs:57`, pub async | evet | `src/pdfState.js:146` |
| `authenticate_pdf_password` | `file_path: String; password: String` | `src-tauri/src/pdf_engine/mod.rs:71`, pub async | evet | `src/pdfState.js:5` |
| `get_page_count` | `path: String` | `src-tauri/src/pdf_engine/mod.rs:100`, pub async | evet | `src/App.svelte:860` |
| `render_page` | `path: String; page_index: u32; scale: f64; rotation: i32` | `src-tauri/src/pdf_engine/mod.rs:114`, pub async | evet | `src/components/PdfPage.svelte:354` |
| `render_pdf_page` | `file_path: String; page_index: u32; scale: f32; color_mode: Option<String>` | `src-tauri/src/pdf_engine/mod.rs:191`, pub async | evet | — |
| `render_thumbnail` | `path: String; page_index: u32; target_width: u32` | `src-tauri/src/pdf_engine/mod.rs:360`, pub async | evet | `src/components/PageOrganizer.svelte:94`; `src/components/ThumbnailItem.svelte:96` |
| `render_pdf_thumbnail` | `file_path: String; page_index: u32` | `src-tauri/src/pdf_engine/mod.rs:472`, pub async | evet | `src/components/Thumbnail.svelte:34` |
| `get_pdf_outline` | `file_path: String` | `src-tauri/src/pdf_engine/mod.rs:507`, pub async | evet | `src/App.svelte:871`; `src/components/Sidebar.svelte:24` |
| `clear_search_cache` | `_path: Option<String>` | `src-tauri/src/pdf_engine/mod.rs:533`, pub sync | evet | — |
| `search_pdf_text` | `path: String; query: String` | `src-tauri/src/pdf_engine/mod.rs:543`, pub async | evet | `src/pdfState.js:161` |
| `inspect_plugin_package` | `package_path: String` | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `install_plugin_package` | `package_path: String; expected_digest: String` | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `grant_plugin_consent` | `plugin_id: String; expected_package_digest: String; expected_permissions: Vec<String>` | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `uninstall_plugin` | `plugin_id: String` | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `set_plugin_enabled` | `plugin_id: String; enabled: bool` | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `list_installed_plugins` | — | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `start_plugin_execution` | `plugin_id: String; hook_name: String; payload_json: String; execution_id: String` | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `cancel_plugin_execution` | `execution_id: String` | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `get_plugin_execution_status` | `execution_id: String` | `src-tauri/src/plugins/mod.rs`, pub async | evet | `src/pluginStore.js` |
| `inspect_session_print_resources` | `job_id; session_id; expected_content_generation; physical_page_index; request_id` | `document_session.rs` → isolated worker | evet | `PrepressPanel.svelte` |
| `run_session_pdf_x_readiness_check` | `job_id; session_id; expected_content_generation; request_id; target` | `document_session.rs` → snapshot job `CheckPdfXReadiness` | evet | `PdfXReadinessSection.svelte` |
| `get_session_page_boxes` | `job_id; session_id; expected_content_generation; request: { pages, edit? }` | `document_session.rs` → snapshot job `InspectPageBoxes` | evet | `PageBoxesModal.svelte` |
| `set_session_page_boxes` | `session_id; expected_content_generation; edit: { pages, changes }` | `document_session.rs` → `mutate_isolated` `SetPageBoxes` | evet | `PageBoxesModal.svelte` via `pdfState.setPageBoxes` |
| `generate_session_rgb_derived_coverage_preview` | identity + `threshold_percent; scale` | `document_session.rs` → isolated worker | evet | `PrepressPanel.svelte` |
| `generate_session_rgb_derived_process_preview` | identity + `scale` | `document_session.rs` → isolated worker | evet | `PrepressPanel.svelte` |
| `plan_secure_redaction` | `job_id; session_id; expected_content_generation; policy; acknowledgements; regions` | `src-tauri/src/redaction.rs`, session-job + isolated planner worker | `src/services/app/secureRedactionController.js` | Canonical 8B planning operation; `redaction` feature `experimental`/enabled olduğundan production UI'da runnable'dır. |
| `execute_secure_redaction` | `job_id; session_id; expected_content_generation; policy; acknowledgements; regions; expected_plan_digest; target_path` | `src-tauri/src/redaction.rs`, session-job + isolated transform/verifier workers | `src/services/app/secureRedactionController.js` | Canonical 8B secure export operation; `redaction` feature `experimental`/enabled olduğundan production UI'da runnable'dır. |
| `inspect_session_signatures` | `job_id: String; session_id: String; expected_content_generation: u64` | `src-tauri/src/signature_verification/mod.rs`, `signature_settings::read_signature_settings_for_app` + immutable session snapshot + ephemeral `InspectSignatures` worker (protokol 12) | `SignatureVerificationPanel` → `signatureVerificationController` → guarded `startSignatureInspectionAction` (feature `signature_verification`, `experimental`) | Read-only typed `SessionJobOutcome<PdfSignatureVerificationReport>`; kalıcı `SignatureSettings` ile G4 güven zinciri (OS kökleri + kullanıcı CA'ları) ve G5 zaman damgası/iptal/DSS kanıtlarını değerlendirir (varsayılan mod çevrimdışıdır); ana süreç DER ayrıştırmaz; ham sertifika/CMS dönmez; path, credential ya da hedef kabul etmez. |
| `get_signature_settings` | — | `src-tauri/src/signature_settings.rs`, pub async (`spawn_blocking`), `<app_data_dir>/signature_settings.json` (bozuksa karantina, yoksa fail-closed varsayılan) | evet | `SignatureSettingsModal` / `SigningDialog` / `SignatureVerificationPanel` → `src/services/backend/signatures.js` (`getSignatureSettings`) → guarded `getSignatureSettingsAction` (feature `signature_settings`, `experimental`) |
| `save_signature_settings` | `settings: SignatureSettings` (`{ trust: { useSystemTrustStore, customAnchors }, ltv: { offlineOnly, allowRevocationNetwork, tsaEndpoints, defaultTsaEndpointId } }`) | `src-tauri/src/signature_settings.rs`, pub async (`spawn_blocking`), atomik yazım (Unix `0600`, ≤ 1 MiB, sıfır gizli bilgi, yalnız HTTPS TSA) | evet | `SignatureSettingsModal` → `src/services/backend/signatures.js` (`saveSignatureSettings`) → guarded `saveSignatureSettingsAction` (feature `signature_settings`, `experimental`) |
| `import_trust_anchor_file` | `file_path: String; label: Option<String>` | `src-tauri/src/signature_settings.rs`, pub async (`spawn_blocking`); symlink, private temp root ve > 512 KiB reddi; PEM/DER X.509 CA ayrıştırma (özel anahtar bloğu reddedilir) | evet | `SignatureSettingsModal` → `src/services/backend/signatures.js` (`importTrustAnchorFile`) → guarded `importTrustAnchorFileAction` (feature `signature_settings`, `experimental`) |
| `enable_session_pades_ltv` | `job_id: String; session_id: String; expected_content_generation: u64; target_path: String; tsa_endpoint_id: Option<String>; add_archive_timestamp: Option<bool>` | `src-tauri/src/signature_signing/publication.rs`, immutable session snapshot + `signature_ltv::network` + ephemeral `ExtractLtvMaterial` / `AppendDss` / `PrepareDocTimestamp` / `FinalizeDocTimestamp` / `VerifySignedOutput` worker'ları (protokol 12) → `atomic_publish_verified_artifact` | evet | `SignatureVerificationPanel` → `src/services/padesSigning.js` / `src/services/backend/signing.js` (`enableSessionPadesLtv`) → guarded `startPadesLtvUpgradeAction` (feature `ltv`, `experimental`) |
| `run_session_verapdf_check` | `job_id: String; session_id: String; expected_content_generation: u64; profile: "ua1" \| "ua2"` | `src-tauri/src/external_validation/session.rs`, pub async; immutable session snapshot job; the user's own veraPDF runs as a child process of the Tauri process on the job copy only (bare file name, job directory as cwd, fixed argv), process tree killed on cancel/timeout; one check per session (`EXTERNAL_VALIDATION_BUSY`) | `A11yPanel` → `VerapdfCheckSection` → `verapdfCheckController` → guarded `startVerapdfCheckAction` (feature `pdf_ua_machine_validation`, `experimental`) | Typed `SessionJobOutcome<ExternalPdfUaValidationReport>`; separate from the basic audit; no conformance claim, `humanChecksOutstanding` always true. Accepts no path, password or tool location: the launcher comes from PATH, Homebrew, `~/verapdf` or `externalValidation.verapdfPath` in `app_config.json`, read and validated by Rust. Password-protected documents are refused before any process starts. |
| `inspect_pkcs12_signing_identity` | `pkcs12_path: String; password: String` | `src-tauri/src/signature_signing/publication.rs` → `signing_broker::inspect_identity` (ana süreç, `spawn_blocking`) | `SigningDialog` → guarded `inspectSigningIdentityAction` (feature `pades_signing`, `experimental`) | PKCS#12'yi broker'da çözer, sertifika politikasını uygular ve yalnız genel özeti (`SigningCertificateSummary`) döndürür; anahtar dönüşten önce sıfırlanır. Parola tek argümandır, saklanmaz, loglanmaz, hata metnine girmez; PKCS#12 baytları WebView'a girmez (yalnız yol). |
| `create_session_pades_signature` | `job_id; session_id; expected_content_generation: u64; pkcs12_path: String; password: String; target_path: String; pades_level: Option<RequestedPadesLevel>; tsa_endpoint_id: Option<String>` | `src-tauri/src/signature_signing/publication.rs`, broker + `signature_ltv::network` (B-T/B-LT/B-LTA için) + immutable snapshot + ephemeral `PrepareSignature` / `FinalizeSignature` / `AppendDss` / `PrepareDocTimestamp` / `FinalizeDocTimestamp` / `VerifySignedOutput` worker'ları (protokol 12) | `SigningDialog` → guarded `startPadesSigningAction` (feature `pades_signing`, `experimental`) | `SessionJobOutcome<PadesSigningReport>`. Model C: worker istekleri gizli bilgi taşımaz; `pades_level` varsayılanı `b_b`'dir, `b_t`/`b_lt`/`b_lta` için sessiz alt-seviye düşüşü yapılmaz. Hedef `SIGNATURE_TARGET_PROTECTED_PATH` kurallarıyla denetlenir; yayın `atomic_publish_verified_artifact`. Oturum değişmez; imza başına tek eşzamanlı işlem (`SIGNATURE_SIGNING_IN_PROGRESS`). |
| `list_keychain_signing_identities` | yok | `src-tauri/src/signature_signing/publication.rs` → `signing_broker::keychain::list_identities` (ana süreç, `spawn_blocking`; macOS dışı `SIGNATURE_KEY_SOURCE_UNAVAILABLE`) | `SigningDialog` → guarded `listKeychainIdentitiesAction` (`pades_signing` + `pades_signing_keychain`, yalnız macOS) | `KeychainIdentityListing`: G3 politikasından geçen kimliklerin genel özetleri ve SHA-256 kimlikleri, elenen sayısı. Anahtar açılmaz, sistem istemi çıkmaz. |
| `create_session_pades_signature_keychain` | `job_id; session_id; expected_content_generation: u64; certificate_sha256: String; target_path: String; pades_level: Option<RequestedPadesLevel>; tsa_endpoint_id: Option<String>` | `src-tauri/src/signature_signing/publication.rs` (`KeySource::Keychain`) → broker `SecKeyCreateSignature` + G3/G5 worker zinciri (protokol 12) | `SigningDialog` → guarded `startPadesKeychainSigningAction` | Parola argümanı yoktur; kimlik imzalama anında parmak iziyle yeniden aranır; sistem izni kendisi ister. İsteğe bağlı `pades_level` ve `tsa_endpoint_id` dahil diğer her kural `create_session_pades_signature` ile aynı. |
| `inspect_document_sanitization` | `job_id: String; session_id: String; expected_content_generation: u64; policy_schema_version: String` | `src-tauri/src/sanitization.rs`, immutable session snapshot + ephemeral `InspectDocumentSanitization` worker | `sanitizationController` (feature `experimental`/enabled; Belge menüsü ve `open-sanitization` komutu) | Read-only typed `SessionJobOutcome<SanitizationInspectionReport>`; input digest + registry version bağlıdır; raw input/working/snapshot path, credential, output ve target kabul etmez. |
| `execute_document_sanitization` | `job_id: String; session_id: String; expected_content_generation: u64; policy: SanitizationPolicy; target_path: String` | `src-tauri/src/sanitization_publication.rs` | `sanitizationController` (feature `experimental`/enabled) | Versioned supported-control policy ve explicit target alır; raw input/working/snapshot path veya legacy boolean option kabul etmez. Actual immutable snapshot üzerinde inspection/policy revalidation → private transform worker → independent verifier worker → mandatory digest gate → target TOCTOU preflight → atomic publication uygular. Typed commit/recovery metadata `SessionJobOutcome` failure surface'ında korunur. |
| `scan_sensitive_data` | `job_id: String; session_id: String; expected_content_generation: u64; patterns: Vec<ScanPatternSpec>` (`{kind: "regex" \| "builtin", value}`; built-in ids: `tc-kimlik`, `iban`, `phone`, `email`, `credit-card`, `ssn`, `date`) | `src-tauri/src/redaction.rs`, `src-tauri/src/redaction/patterns.rs`, session-job (Job-Worker Protocol v3) | evet | `src/services/backend/redaction.js` (`startSensitiveDataScanAction` → cancellable handle → job worker protocol v3) |
| `scan_with_continuity_camera_into_session` | `job_id: String; session_id: String; expected_content_generation: u64; at_index: u32; page_fit: ScanPageFit` (`{ width, height }` pt, 1–14400, bilinmeyen alan reddedilir); pencere anchor'ı backend'de `WebviewWindow`'dan hesaplanır | `src-tauri/src/lib.rs` (macOS: `continuity_scan::scan_into_session`; diğer platformlar `FEATURE_UNAVAILABLE`), private async. Session-job: tek tarama kapısı (`CONTINUITY_SCAN_BUSY`) → `<instance>/scans/scan-*` (0700) → `antigravity-macos-helper scan` job çocuk süreci (iptal/kapanış/zaman aşımı öldürür) → çıktı doğrulama (yalnız `scan.pdf` / `scan-NNN.jpg\|png`, symlink yok, ≤ 100 sayfa, dosya ≤ 256 MiB, toplam ≤ 512 MiB) → görseller `images_to_pdf::build_pdf_fitted` ile yeni PDF → `ImportPages` mutasyonu (kaynak job dizinine kopyalanır; worker kullanıcı yolunu görmez). Tarama dizini her durumda silinir. Dönüş `SessionJobOutcome<ContinuityScanImport { snapshot, kind }>`; menü seçimsiz kapanırsa `cancelled`; hata kodları `CONTINUITY_SCAN_NO_DEVICE`, `_TIMEOUT`, `_UNSUPPORTED_CONTENT`, `_LIMIT_EXCEEDED`, `_OUTPUT_INVALID`, `_FAILED`; bekleme sırasında belge değiştiyse `STALE_GENERATION` | evet | `src/services/backend/platform.js` (`startContinuityCameraScan`, iptal edilebilir handle) ← `actions.js` `startContinuityCameraScanAction` ← `services/app/continuityScanController.js` |
| `export_session_notes_markdown` | `job_id: String; session_id: String; expected_content_generation: u64; target_path: String; options: NotesExportOptions` (`{ utcOffsetMinutes?: -720…840 }`, bilinmeyen alan reddedilir) | `src-tauri/src/document_session.rs`, session-job: `reject_private_target` + `.md`/`.txt` hedef → job worker `ExportNotesMarkdown` (`notes_export.rs`, PDFium) → `validate_job_text_output` (UTF-8, ≤ 16 MiB) → `accept_job_output_file` (atomik). Not yoksa `NOTES_EXPORT_EMPTY`, dosya yazılmaz | evet | `src/services/app/notesExportController.js` through `session.js` (`exportSessionNotesMarkdown`, iptal edilebilir handle) |
| `merge_session_pdfs` | `job_id: String; session_id: String; expected_content_generation: u64; additional_paths: Vec<String>; target_path: String` | `src-tauri/src/document_session.rs`, session-job: `reject_private_target` + girdi limiti (`SESSION_JOB_INPUT_LIMIT_EXCEEDED`) + otoritatif hedef-çakışma koruması (`SESSION_JOB_MERGE_TARGET_CONFLICT`: `target_path` açık oturumun `display_path`'i veya `additional_paths` içindeki herhangi bir dosyayla canonical yol, sembolik bağ veya hardlink/dosya kimliği olarak eşleşirse job worker başlamadan ve yayın öncesinde reddedilir) → job worker `MergePdf` → `validate_job_pdf_output` → `accept_job_output_file` (atomik) | evet | `src/services/app/documentTransformController.js`, `src/components/MergeSplitModal.svelte` through `pdfState.mergeSessionPdfs` / `manipulation.js` |
| `split_session_pdf_by_size` | `job_id: String; session_id: String; expected_content_generation: u64; max_bytes: u64; output_dir: String; overwrite: bool` | `src-tauri/src/document_session.rs`, session-job: `max_bytes` aralığı (`10 KiB..=2 GiB`, `SESSION_JOB_INVALID_SPLIT_SIZE`) + `reject_private_path(&output_dir)` → job worker `SplitPdfBySize` (PDFium, kooperatif iptal) → `validate_job_pdf_output` → `accept_job_output_set` (atomik; `overwrite=false` çakışmasında `SESSION_JOB_OUTPUT_CONFLICT`) | evet | `src/components/MergeSplitModal.svelte` through `pdfState.splitSessionPdfBySize` / `manipulation.js` |

## Eşleşme sınıfları

### Tanımlı, handler'a kayıtlı ve frontend'den statik çağrılan

66 benzersiz command bu sınıftadır. Yukarıdaki tabloda `Handler = evet` ve
call-site sütunu dolu olan satırlardır. Her statik frontend command adı handler
listesinde bulunur.

### Handler'da kayıtlı fakat statik frontend çağrısı olmayan

- `render_pdf_page`
- `clear_search_cache`

`src/ipc_profiler.js` herhangi bir command adını dinamik olarak alabilir; ancak
repository taramasında bu wrapper'ın bir consumer'ı bulunmadı. Bu nedenle iki
command dinamik wrapper'a varsayımsal olarak atanmadı.

### Handler'da olup tanımı çözülemeyen

Yok.

### Frontend'de statik çağrılıp handler'da bulunmayan

Yok. Bununla birlikte command adının eşleşmesi payload sözleşmesinin doğru olduğu
anlamına gelmez; kesin uyuşmazlıklar aşağıdadır.

## Frontend call-site ve payload envanteri

Tablodaki payload'lar kaynakta gönderilen nesne ifadeleridir. Tauri'nin beklenen
camelCase dönüşümü uygulanınca eşleşen anahtarlar ayrıca işaretlenmemiştir.

| Call-site | Command | Payload |
|---|---|---|
| `src/App.svelte:860` | `get_page_count` | `{ path: filePath }` |
| `src/App.svelte:871` | `get_pdf_outline` | `{ filePath }` |
| `src/App.svelte:883` | `get_pdf_metadata` | `{ path: filePath }` |
| `src/App.svelte:979` | `read_image_file` | `{ path, rotation, flipH, flipV }` |
| `src/App.svelte:1097` | `set_pdf_metadata` | `{ sourcePath, metadata, targetPath }` |
| `src/App.svelte:1127` | `export_pdf_page_to_image` | `{ path, pageIndex, targetPath, format }` |
| `src/App.svelte:1147` | `perform_ocr_on_page` | `{ path, pageIndex }` |
| ~~`src/App.svelte:1168`~~ | ~~`trigger_continuity_camera_scan`~~ | `{ sourcePdfPath }` — tarihsel; 2026-11-18: komut kaldırıldı, yerine `scan_with_continuity_camera_into_session` (`src/services/backend/platform.js`). |
| `src/App.svelte:1182` | `stop_speaking` | — |
| `src/App.svelte:1193` | `perform_ocr_on_page` | `{ path, pageIndex }` |
| `src/App.svelte:1198` | `speak_text` | `{ text, voice }` |
| `src/App.svelte:1209` | `share_file_macos` | `{ filePath }` |
| `src/App.svelte:1220` | `perform_ocr_on_page` | `{ path, pageIndex }` |
| `src/App.svelte:1428` | `extract_pages` | `{ sourcePath, pageIndices, targetPath }` |
| `src/App.svelte:1468` | `stop_speaking` | — |
| ~~`src/App.svelte:1810`~~ | `merge_pdfs` | `{ pdfPaths, targetPath }` — tarihsel; 2026-11-06: frontend çağıranı yok, Tauri'ye kayıtsız; yalnız Rust testleri (`tests/b4_integration_gaps.rs`, `manipulation::tests`) kullanır. Birleştirme `merge_session_pdfs` ile yapılır. |
| `src/App.svelte:1834` | `reorder_pdf_pages` | `{ sourcePath, pageOrder, targetPath }` |
| `src/App.svelte:1917` | `convert_and_save_image` | `{ sourcePath, targetPath, format, rotation, flipH, flipV }` |
| `src/components/A11yPanel.svelte` | `audit_session_accessibility` | `{ sessionId, expectedContentGeneration }` |
| `src/components/A11yPanel.svelte` | `get_session_structure_tree` | `{ sessionId, expectedContentGeneration }` |
| `src/components/VerapdfCheckSection.svelte` (via `startVerapdfCheckAction`) | `run_session_verapdf_check` | `{ jobId, sessionId, expectedContentGeneration, profile }` |
| `src/services/pageSizeStore.js` | `get_session_page_sizes` | `{ sessionId, expectedContentGeneration }` |
| `src/components/PageOrganizer.svelte:94` | `render_thumbnail` | `{ path, pageIndex, targetWidth }` |
| `src/components/PdfPage.svelte:278` | `get_page_text_layout` | `{ filePath, pageIndex }` |
| `src/components/PdfPage.svelte:354` | `render_page` | `{ path, pageIndex, scale, rotation }` |
| `src/services/backend/prepress.js` | `inspect_session_print_resources` | `{ jobId, sessionId, expectedContentGeneration, physicalPageIndex, requestId }` |
| `src/services/backend/prepress.js` | `generate_session_rgb_derived_process_preview` | `{ jobId, sessionId, expectedContentGeneration, physicalPageIndex, requestId, scale }` |
| `src/services/backend/prepress.js` | `generate_session_rgb_derived_coverage_preview` | `{ jobId, sessionId, expectedContentGeneration, physicalPageIndex, requestId, thresholdPercent, scale }` |
| `src/components/Sidebar.svelte:24` | `get_pdf_outline` | `{ filePath }` |
| `src/components/Thumbnail.svelte:34` | `render_pdf_thumbnail` | `{ filePath, pageIndex }` |
| `src/components/ThumbnailItem.svelte:96` | `render_thumbnail` | `{ path, pageIndex, targetWidth }` |
| `src/ipc_profiler.js:12` | dinamik `cmd` | `args` |
| `src/pdfState.js:5` | `authenticate_pdf_password` | `{ filePath, password }` |
| `src/pdfState.js:14` | `burn_annotations_to_pdf` | `{ filePath }` |
| `src/pdfState.js:27` | `rotate_page` | `{ filePath, pageIndex, degrees }` |
| `src/pdfState.js:31` | `delete_pages` | `{ filePath, pageIndices }` |
| `src/pdfState.js:35` | `reorder_pages` | `{ filePath, newOrder }` |
| `src/pdfState.js:39` | `insert_blank_page` | `{ filePath, atIndex, width, height }` |
| ~~`src/pdfState.js:43`~~ | `merge_pdfs` | `{ filePaths, outputPath }` — tarihsel; 2026-11-06: frontend çağıranı yok, Tauri'ye kayıtsız; yalnız Rust testleri (`tests/b4_integration_gaps.rs`, `manipulation::tests`) kullanır. Birleştirme `merge_session_pdfs` ile yapılır. |
| `src/pdfState.js:47` | `split_pdf` | `{ filePath, ranges, outputDir }` |
| `src/pdfState.js:51` | `get_form_fields` | `{ filePath }` |
| `src/pdfState.js:55` | `update_form_field` | `{ filePath, fieldId, value }` |
| `src/pdfState.js:64` | `detect_scanned_page` | `{ filePath, pageIndex }` |
| `src/pdfState.js:73` | `get_available_ocr_languages` | — |
| `src/pdfState.js:81` | `run_ocr_on_page` | `{ filePath, pageIndex, lang }` |
| `src/services/backend/ai.js:7` | `configure_ai_endpoint` | `{ url, remoteApproved, privateNetworkApproved }` |
| `src/services/backend/ai.js:14` | `preview_ai_endpoint` | `{ url }` |
| `src/services/backend/ai.js:19` | `get_ai_endpoint_status` | — |
| `src/services/backend/ai.js:21` | `clear_ai_endpoint_config` | — |
| `src/services/backend/ai.js:23` | `cancel_ai_request` | `{ requestId, sessionId, expectedContentGeneration, callerAttemptId }` |
| `src/services/backend/ai.js:39` | `build_semantic_index` | `{ jobId, sessionId, expectedContentGeneration, chunkSize, chunkOverlap, embedModel, requestId }` |
| `src/services/backend/ai.js:60` | `semantic_search` | `{ sessionId, expectedContentGeneration, query, topK, embedModel, expectedChunkSize, expectedChunkOverlap, requestId }` |
| `src/services/backend/ai.js:82` | `query_document_rag` | `{ sessionId, expectedContentGeneration, prompt, history, llmModel, embedModel, expectedChunkSize, expectedChunkOverlap, requestId }` |
| `src/services/backend/ai.js:101` | `summarize_selection_or_page` | `{ textContent, targetLength, llmModel, requestId, callerAttemptId }` |
| `src/pdfState.js:119` | `add_annotation` | `{ filePath, pageIndex, annotType, rect, color, contents }` |
| `src/pdfState.js:128` | `delete_annotation` | `{ filePath, pageIndex, annotId }` |
| `src/pdfState.js:137` | `save_pdf_with_annotations` | `{ filePath, outputPath }` |
| `src/pdfState.js:146` | `check_pdf_encrypted` | `{ filePath }` |
| `src/pdfState.js:154` | `get_pdf_metadata` | `{ filePath }` |
| `src/pdfState.js:161` | `search_pdf_text` | `{ path, query }` |
| `src/pdfState.js:192` | `print_pdf` | `{ filePath, pageRange }` |
| `src/pdfState.js:201` | `export_pages_as_images` | `{ filePath, pages, outputDir, format, dpi }` |
| `src/pdfState.js:210` | `export_text_content` | `{ filePath, pages, format }` |
| `src/pluginStore.js` | `inspect_plugin_package` | `{ packagePath }` |
| `src/pluginStore.js` | `install_plugin_package` | `{ packagePath, expectedDigest }` |
| `src/pluginStore.js` | `grant_plugin_consent` | `{ pluginId, expectedPackageDigest, expectedPermissions }` |
| `src/pluginStore.js` | `uninstall_plugin` | `{ pluginId }` |
| `src/pluginStore.js` | `set_plugin_enabled` | `{ pluginId, enabled }` |
| `src/pluginStore.js` | `list_installed_plugins` | — |
| `src/pluginStore.js` | `start_plugin_execution` | `{ pluginId, hookName, payloadJson, executionId }` |
| `src/pluginStore.js` | `cancel_plugin_execution` | `{ executionId }` |
| `src/pluginStore.js` | `get_plugin_execution_status` | `{ executionId }` |
| `src/services/backend/batch.js` | `scan_batch_inputs`, `start_batch`, `cancel_batch`, `get_batch_status`, `reveal_batch_output_dir` | `{ paths, recursive }`, `{ request }`, `{ batchId }` |
| `src/services/backend/platform.js` | `scan_with_continuity_camera_into_session` | `{ jobId, sessionId, expectedContentGeneration, atIndex, pageFit: { width, height } }` |
| `src/services/backend/signatures.js` | `get_signature_settings` | — |
| `src/services/backend/signatures.js` | `save_signature_settings` | `{ settings }` |
| `src/services/backend/signatures.js` | `import_trust_anchor_file` | `{ filePath, label? }` |
| `src/services/backend/signing.js` | `create_session_pades_signature` | `{ jobId, sessionId, expectedContentGeneration, pkcs12Path, password, targetPath, padesLevel?, tsaEndpointId? }` |
| `src/services/backend/signing.js` | `create_session_pades_signature_keychain` | `{ jobId, sessionId, expectedContentGeneration, certificateSha256, targetPath, padesLevel?, tsaEndpointId? }` |
| `src/services/backend/signing.js` | `enable_session_pades_ltv` | `{ jobId, sessionId, expectedContentGeneration, targetPath, tsaEndpointId?, addArchiveTimestamp? }` |

`src/configManager.js` Tauri fs pluginini doğrudan kullanır, command invoke etmez.
`src/ipc_profiler.js`
dinamik `invoke(cmd, args)` sağlar; ancak repository içinde import/consumer
bulunmadığı için üretebileceği command kümesi **unknown** kabul edildi.

## Payload uyuşmazlıkları

### Kesin uyuşmazlıklar

| Call-site | Gönderilen | Rust'ın beklediği | Etki |
|---|---|---|---|
| `src/pdfState.js:14` `burn_annotations_to_pdf` | yalnız `{ filePath }` | `sourcePath`, `annotationsJson`, `targetPath` | Wrapper çağrısı deserialize edilemez; annotation burn yolu erişilemez. |
| `src/pdfState.js:154` `get_pdf_metadata` | `{ filePath }` | `{ path }` | Wrapper hatalıdır. `src/App.svelte:883` aynı command'ı doğru `{ path }` ile çağırır. |
| `src/App.svelte:1810` `merge_pdfs` | `{ pdfPaths, targetPath }` | `{ filePaths, outputPath }` | Bu doğrudan UI yolu deserialize edilemez. `src/pdfState.js:43` wrapper payload'ı doğrudur. **Kapandı (2026-11-06):** 2026-11-06: frontend çağıranı yok, Tauri'ye kayıtsız; yalnız Rust testleri (`tests/b4_integration_gaps.rs`, `manipulation::tests`) kullanır. Birleştirme `merge_session_pdfs` ile yapılır. |

Güncel durum:
- `plan_secure_redaction` ve `execute_secure_redaction` production frontend'de yalnız canonical `secureRedactionController` üzerinden çağrılır; `redaction` feature `experimental` ve enabled'dır (macOS arm64, Linux x86_64, Windows x86_64 runtime sertifikasyonu sonrası).
- `inspect_document_sanitization` ve `execute_document_sanitization` production frontend'de yalnız canonical `sanitizationController` üzerinden çağrılır; `sanitization` feature `experimental` ve enabled'dır (macOS arm64, Linux x86_64, Windows x86_64 runtime sertifikasyonu sonrası).
- Eski `apply_redactions` ve `sanitize_pdf_document` command'ları, `RedactionArea`/`SanitizationOptions` wire tipleri ve frontend contract/wrapper/action'ları 2026-11-18'de (Prompt 09) kaldırılmıştır; handler'a kayıtlı değildirler. Yokluklarını `architecture.test.js`, `sanitizationArchitecture.test.js` ve `redactionPreconditions.test.js` doğrular.
- `scan_sensitive_data` iptal edilebilir session-job kontratı ve Job Worker Protocol v3 kullanmaktadır.

Bu bulgular statik payload anahtarlarının doğrudan karşılaştırılmasıyla kesindir;
build veya runtime gerekmez. Prompt 0 kapsamında düzeltilmediler.

### Macro çıktısı olmadan kesinleştirilemeyen anahtarlar

Aşağıdaki Rust parametrelerinin başında `_` vardır; frontend ise normal camelCase
anahtarı gönderir:

- `insert_blank_page`: `_file_path`, `_at_index`, `_width`, `_height`
- `get_form_fields`: `_file_path`
- `update_form_field`: `_file_path`, `_field_id`, `_value`
- `export_as_searchable_pdf`: `_file_path`, `_output_path`, `_lang`
- non-macOS platform stub'larındaki `_source_pdf_path`, `_voice`, `_file_path`,
  `_path`, `_page_index`

Tauri macro'sunun bu tanımlarda baştaki `_` karakterini IPC anahtarına dahil edip
etmediği compile/macro expansion olmadan doğrulanamadı. Bunlar kesin hata yerine
**potential mismatch / unknown** olarak tutuldu.

## Wrapper ve UI erişilebilirliği

| Wrapper | Bilinen consumer'lar | Not |
|---|---|---|
| `src/pdfState.js` | `App.svelte`, AI sidebar/context menu, OCR layer, export modal, page organizer, merge/split modal, annotation/form katmanları ve testler | Ana PDF/AI/OCR/export wrapper'ı; iki kesin payload hatası içerir. |
| `src/pluginStore.js` | `App.svelte`, `DeveloperConsole.svelte`, `PluginManager.svelte` | Plugin command'ları bağlıdır. |
| `src/ipc_profiler.js` | Consumer bulunmadı | Command adı dinamik; statik olarak çözülemez ve normal UI'dan erişilebilirliği kanıtlanmadı. |

Bir command'ın handler'da bulunması runtime erişilebilirliği tek başına kanıtlamaz.
Payload sözleşmesi, wrapper consumer'ı, platform `cfg`, capability/plugin kaydı ve
native runtime gereksinimleri birlikte değerlendirilmiştir.

## Event IPC

Event'ler command sayılarına dahil edilmemiştir.

| Event | Producer | Payload | Consumer | Eşleşme | Test |
|---|---|---|---|---|---|
| `ai_stream_event` | `src-tauri/src/ai/stream_parser.rs` | `AiStreamEvent` (schema v1) | `src/services/app/aiController.js` | Tam uyumlu (Canonical) | Security Acceptance suite (`security_acceptance_tests.rs`, `aiController.test.js`) |
| `batch_progress` | `src-tauri/src/batch.rs` | `BatchProgressEvent` (sıra numaralı, tek terminal) | `src/services/app/batchController.js` | bağlı | Rust event sözleşmesi + Vitest tracker testleri |
| `tauri://drag-enter`, `tauri://drag-over`, `tauri://drag-leave`, `tauri://drag-drop` | Tauri sistem event'leri (`dragDropEnabled: true`, webview hedefli) | `getCurrentWebview().onDragDropEvent` ile `{ type, paths?, position? }` | `src/services/platform/events.js` → `src/services/app/applicationLifecycleController.js` | Sistem producer'ı bekleniyor; DOM `drop` yolu kaldırıldı | `applicationLifecycleController.test.js` (mock event akışı); runtime doğrulaması ayrıca raporlanır |

### AI Streaming Event Sözleşmesi (`ai_stream_event`)
Prompt 9A kapsamında eski global eventler (`ai_chat_token`, `ai_chat_done`, `ai_summary_token`, `ai_summary_done`) tamamen kaldırılmış ve yerini request-scoped, yapılandırılmış tekil event kanalı almıştır:

* **Sözleşme Alanları (Schema v1)**:
  - `schemaVersion: number` (1)
  - `requestId: string` (`req_<uuid_v4>`)
  - `operation: string` (`"chat"` | `"summary"`)
  - `sessionId?: string` (Session-bound RAG işlemleri için)
  - `contentGeneration?: number` (Belge nesil koruması)
  - `endpointFingerprint: string` (Onaylanmış endpoint bağıntısı)
  - `sequence: number` (İstek başına kesin monoton artan sayaç, `1..5000`)
  - `kind: "started" | "delta" | "completed" | "failed" | "cancelled"`
  - `delta?: string` (Metin parçası)
  - `result?: any` (Tamamlanma sonucu)
  - `error?: { code: string, message: string }`
  - `terminal: boolean` (Sonlandırıcı event bayrağı)

* **Garanti Edilen Semantik & Güvenlik İlkeleri**:
  - **Kesin Monoton Sıralama**: `sequence` düşüş veya tekrar durumlarında frontend `AI_STREAM_SEQUENCE_ERROR` ile fail-closed olur.
  - **Tekil Terminal Teslimat**: `TerminalDeliveryState` durum makinesi (`Pending -> Delivering -> Delivered`) ile yalnızca tek bir terminal event iletilir; terminal sonrası yeni event üretilmez/kabul edilmez.
  - **Cross-Request İzolasyonu**: Frontend ve backend istekleri `requestId` ile ayrıştırır; eski veya farklı isteğe ait parçalar hedefe karışamaz.
  - **Session/Generation Stale Koruması**: Oturum veya belge jenerasyonu değiştiğinde eski isteğe ait stream verileri frontend controller seviyesinde elenir.
  - **İptal & Dinleyici Temizliği**: `cancel_ai_request` çağrıldığında backend ağ future'ını sonlandırıp `cancelled` terminal eventi iletir; `aiController.dispose()` listener aboneliğini temizler.

## Yapılandırma ve platform erişilebilirliği

- Tauri builder yalnız dialog plugin'ini kaydeder. Shell plugin (dış bağlantı
  yüzeyi yoktu) ve fs plugin'i kaldırıldı: metin export ve ayar dosyası Rust'ta
  `document_io::write_atomically` ile yazılır. `tauri-plugin-fs` crate'i
  `tauri-plugin-dialog`'un bağımlılığı olarak derlenir, ancak kayıtlı değildir;
  dialog yalnız `try_fs_scope()` kullanır.
- Capability dosyaları core pencere izinleri ile dialog open/save izinlerini içerir;
  webview'in dosya sistemi izni yoktur.
- Updater dependency'si görülür, fakat updater plugin kaydı görülmez.
- Continuity Camera, TTS, share ve macOS OCR command'larının macOS ve non-macOS
  dalları farklı davranır. Bu envanter macOS arm64 makinede çıkarılmış, runtime
  çalıştırılmamıştır.
- Bundled PDFium dylib arm64 macOS'tur. Diğer target'lardaki command
  erişilebilirliği native library bulunabilirliğine bağlıdır.

## Sonuç

İsim düzeyinde frontend–handler kapsamı yüksektir: 66 statik frontend command'ının
tamamı handler'a kayıtlıdır. Buna karşılık beş kesin payload sözleşmesi hatası,
iki kayıt dışı backend command, iki frontend consumer'ı olmayan handler ve bir
çözülemeyen dinamik wrapper vardır. Bu nedenle yalnız command adını görmek bir
özelliği `working` saymak için yeterli değildir.
## Candidate/session transition lifecycle commands

| Command | Payload | Result |
|---|---|---|
| `get_active_document_session_snapshot` | none | authoritative active snapshot or `null` |
| `probe_candidate_render` | `sessionId`, `expectedContentGeneration` | verified page count and first-page RGBA dimensions/byte length |
| `save_transition` | `token`, `targetPath: string \| null` | prepared old-session snapshot |
| `prepare_candidate_activation` | `candidateSessionId`, `previousSessionId`, `previousTransitionToken` | activation token and candidate snapshot |
| `commit_candidate_activation` | `activationToken` | `{ snapshot, cleanupWarnings }` |
| `commit_session_deactivation` | `transitionToken` | `{ previousSnapshot, cleanupWarnings }` |

The previous-session ID/token pair is either both null or both non-null. Backend
`active_session_id` is the authority for this validation.

### Snapshot-job command envelope

All commands routed through `run_snapshot_job()` additionally require a
frontend-generated `jobId`. Their terminal response is
`SessionJobOutcome<T> = completed | failed | cancelled`; all three variants
contain `jobId`, `sessionId`, captured `contentGeneration`, and cleanup status.
`cancel_session_job` requires `{ sessionId, jobId }`. Cleanup retry/deferred
warnings are path-free and do not replace the operation result.

## Page quarantine retry

| Command | Payload | Result |
|---|---|---|
| `retry_session_page` | `sessionId`, `expectedContentGeneration`, `pageIndex` | `boolean`: whether a page quarantine was lifted |

Explicit user action only (`viewer.js` `retryPage`, PdfPage "Yeniden dene"). It validates the
session lifecycle and generation (`STALE_GENERATION`), and the page index against the open worker
document (`PDFIUM_WORKER_INVALID_PAGE_INDEX`). It does not open the document or lift a document
quarantine (`PDFIUM_DOCUMENT_QUARANTINED`). Policy: `pdfium-worker-isolation.md`, "Restart and
quarantine".

## Render binary response (`render-frame/1`, Prompt 3)

`render_session_page` and `render_session_thumbnail` return their successful
result as a raw `tauri::ipc::Response` body (Tauri 2.11.5,
`InvokeResponseBody::Raw`). The webview receives an `ArrayBuffer`; there is no
JSON pixel array. Failures are unchanged: the command rejects with the JSON
`DocumentSessionError` (`{ code, message }`), including `render_cancelled`,
`render_superseded` and `render_inactive_document` messages.

| Command | Payload (unchanged) | Success body | Error body |
|---|---|---|---|
| `render_session_page` | `sessionId`, `pageIndex`, `scale`, `rotation`, `contentGeneration`, `requestId` | `render-frame/1` bytes | JSON `DocumentSessionError` |
| `render_session_thumbnail` | `sessionId`, `pageIndex`, `targetWidth`, `contentGeneration`, `requestId`, `scope` | `render-frame/1` bytes | JSON `DocumentSessionError` |

Wire format v1, all integers little-endian. Encoder:
`src-tauri/src/pdf_engine/render_wire.rs`; decoder:
`src/services/backend/renderFrame.js`. A golden frame is asserted on both sides.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 4 | magic `AGRF` (`41 47 52 46`) |
| 4 | 2 | version `u16` = 1 |
| 6 | 4 | width `u32` (> 0) |
| 10 | 4 | height `u32` (> 0) |
| 14 | 4 | pageIndex `u32` |
| 18 | 8 | generation `u64` (<= `Number.MAX_SAFE_INTEGER`) |
| 26 | 2 | requestId byte length `u16` (1..=512; <= 128 characters) |
| 28 | n | requestId, UTF-8 |
| 28 + n | width × height × 4 | RGBA pixels |

The decoder rejects short buffers, wrong magic/version, invalid metadata and
any total length other than `28 + n + width × height × 4` with
`render_invalid_rgba_payload` (normalized to `BackendCommandError` by
`callBackend`). The decoded object keeps the previous shape
`{ width, height, data, pageIndex, generation, requestId }`, so
`validateRenderResponse` stale-result checks (requestId / generation /
pageIndex) and cancellation handling are unchanged. `data` is a zero-copy
`Uint8ClampedArray` view over the IPC buffer; `transformRgbaBuffer` paints it
without copying in `normal` mode and makes exactly one copy for color modes.

Contract schema: both contracts in `contracts.js` carry
`response: { type: "binary", format: "render-frame/1", decode }`; payload
schemas are unchanged, so contract schema coverage stays 100%.

Transport note: on Tauri's postMessage fallback (used only when the custom
`ipc://` protocol fails) a raw body is delivered as a number array; the
decoder accepts it, but that path does not get the size benefit.

## Görsel komutları (Prompt 6)

`read_image_file` ve `convert_and_save_image` artık `async`; görsel
decode/transform/encode işi `run_image_job` üzerinden
`tokio::task::spawn_blocking` içinde çalışır, Tauri async runtime thread'leri
ve ana thread bloklanmaz. Payload'lar değişmedi. Hatalar eskisi gibi düz
`String` döner (`Görsel dosyası bulunamadı…`, `Görsel okunamadı…`,
`Görsel açılamadı…`, `Desteklenmeyen format…`); blocking görev panic ederse
`Görsel işlemi tamamlanamadı…` döner.

| Command | Success body | Error body |
|---|---|---|
| `read_image_file` | `render-frame/1` bytes (`tauri::ipc::Response`) | JSON string |
| `convert_and_save_image` | `null` (`()`) | JSON string |

`read_image_file` yeni format icat etmez; `render_wire::encode_render_frame`
ile yukarıdaki `render-frame/1` çerçevesini üretir. Görsel bir oturum
olmadığından `pageIndex = 0`, `generation = 0`, `requestId = "read_image_file"`
sabit yer tutuculardır. `contracts.js` içindeki `readImageFile` kontratı
`response: { type: "binary", format: "render-frame/1", decode }` taşır;
decoder `decodeRenderFrame` çıktısından yalnız `{ width, height, data }`
döndürür, böylece çağıranlar (`documentOpenController.prepareImage`,
`viewerController.renderImage` → `paintBufferToCanvas`) önceki şekli görür;
`data` artık sayı dizisi değil, IPC buffer'ı üzerinde kopyasız
`Uint8ClampedArray`'dır.

Bellek sınırı: her iki komut da görseli `open_bounded_image` ile açar ve PDF
render sınırlarını paylaşır (`render_service::MAX_PIXEL_DIMENSION`,
`MAX_RENDER_BYTES`): kenar başına en fazla 16384 px, decoder tamponu
(`total_bytes`) ve RGBA çıktısı (`width × height × 4`) için en fazla 256 MiB
(≈ 67 MP). Boyutlar yalnız başlıktan okunup piksel tamponu ayrılmadan
denetlenir; aşımda `Görsel çok büyük: en fazla 16384×16384 piksel ve 256 MiB
çözümlenmiş veri desteklenir.` hatası döner (`image::ImageError::Limits` de
aynı mesaja eşlenir). Decode sonrası rotate/flip, `to_rgba8` ve çerçeve
kodlaması sınır içindeki görsel için ek kopyalar üretir.

## AI Subsystem IPC Envanteri (Prompt 9A.11)

| Command | Payload | Result | Açıklama |
|---|---|---|---|
| `preview_ai_endpoint` | `{ url: string }` | `AiEndpointProfile` | Presentation-only endpoint URL doğrulama ve sınıflandırma |
| `configure_ai_endpoint` | `{ url: string, remoteApproved: boolean, privateNetworkApproved: boolean }` | `AiEndpointProfile` | Authoritative endpoint doğrulama, DNS sabitleme, yetkilendirme ve kaydetme |
| `get_ai_endpoint_status` | none | `AiEndpointProfile` | Aktif endpoint profilini döndürür |
| `clear_ai_endpoint_config` | none | `AiEndpointProfile` | Yapılandırmayı temizler ve loopback varsayılanına döner |
| `cancel_ai_request` | `{ requestId: string, sessionId?: string, expectedContentGeneration?: number, callerAttemptId?: string }` | `()` | AI isteğini atomik olarak iptal eder |
| `build_semantic_index` | `{ jobId: string, sessionId: string, expectedContentGeneration: number, chunkSize: number, chunkOverlap: number, embedModel: string, requestId: string }` | `SessionJobOutcome<()>` | Belge metnini parçalayıp embedding vektörlerini staging üzerinden atomik derler |
| `semantic_search` | `{ sessionId: string, expectedContentGeneration: number, query: string, topK: number, embedModel: string, expectedChunkSize: number, expectedChunkOverlap: number, requestId: string }` | `Vec<SearchResultChunk>` | Belge vektör indeksinde kosinüs benzerliği araması |
| `query_document_rag` | `{ sessionId: string, expectedContentGeneration: number, prompt: string, history: Vec<ChatMessage>, llmModel: string, embedModel: string, expectedChunkSize: number, expectedChunkOverlap: number, requestId: string }` | `()` (Stream) | Belge bağlamlı akışlı sohbet yanıtı üretir |
| `summarize_selection_or_page` | `{ textContent: string, targetLength: string, llmModel: string, requestId: string, callerAttemptId: string }` | `()` (Stream) | Metin seçimi veya sayfa özetini akışlı üretir |
