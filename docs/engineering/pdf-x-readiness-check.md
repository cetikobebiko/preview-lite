# PDF/X Readiness Check (Prompt 14B)

`pdf_x_readiness_check` is an experimental, **read-only** checklist for one target, PDF/X-4. It is
not a conformance result and never says a file is PDF/X, compliant or ready to print: every
report carries `conformanceClaim: false`, and the report validator, the section and the Rust
tests refuse the phrases "PDF/X uyumlu", "baskıya hazır", "compliant" and "conformant".
`pdf_x_export` stays disabled.

## Surfaces

| Layer | Entry |
| --- | --- |
| UI | `PrepressPanel.svelte` → `PdfXReadinessSection.svelte` ("PDF/X-4 hazırlık denetimini çalıştır"), gated by the feature registry |
| IPC | `run_session_pdf_x_readiness_check(jobId, sessionId, expectedContentGeneration, requestId, target)` → snapshot job `CheckPdfXReadiness` (cooperative cancellation marker, like prepress) |
| Worker | `src-tauri/src/pdf_x_readiness/` (`mod.rs`, embedded `pdf-x-4.policy.json`, tests) |
| Schema | `pdf-x-readiness/1`, validated by `validatePdfXReadinessReport` (`prepressSchemas.js`) |

The report is bound to the session, the content generation, the request id and
`documentSha256` (`sha256:` of the snapshot bytes). A result that arrives after the generation
changed is dropped.

## Sources

ISO 15930-7 (PDF/X-4) is licensed and not in the repository; no rule is taken from it. Rules cite
**public secondary sources** by name, section and a quote of at most 12 words:

| Source | Status in this policy |
| --- | --- |
| Library of Congress, *PDF/X Format Family* (fdd000124, last significant update 2024-05-08), read 2026-12-15 | Basis of every machine-checked rule |
| Global Graphics / ECI, *PDF/X Frequently Asked Questions* (Nov 2005), section 37 | Covers PDF/X-1a:2001 and X-3:2002 only and says it is not complete enough to implement a verifier; used only as a secondary note (box names), never as a rule's only source |
| PDF Association, *PDF/X in a Nutshell* and "PDF/X: The key facts" | **Not read**: the site refused automated access (HTTP 403) |

A rule without a public source is `SOURCE_REQUIRED`: its status is always `not_checked` and it only
lists observations.

## Rules (policy `pdf-x-4` 1.0.0)

| Rule | Check | Status values |
| --- | --- | --- |
| `PDFX4-ENCRYPTION` | No `/Encrypt` | passed / failed |
| `PDFX4-OUTPUT-INTENT` | At least one OutputIntent | passed / failed |
| `PDFX4-OUTPUT-PROFILE-EMBEDDED` | An embedded `DestOutputProfile` (a `DestOutputProfileRef` alone is the X-4p approach) | passed / failed |
| `PDFX4-FONTS-EMBEDDED` | Every font dictionary has a font program (Type0 via its descendant; Type3 counts as embedded) — definition level, unused fonts included | passed / failed |
| `PDFX4-XMP-METADATA` | Catalog `/Metadata` holds an XMP packet | passed / failed / not_checked (undecodable) |
| `PDFX4-XMP-REQUIRED-PROPERTIES` | `xmp:CreateDate`, `xmp:ModifyDate`, `xmp:MetadataDate`, `dc:title`, `xmpMM:DocumentID`, `xmpMM:VersionID` (by namespace) | passed / failed / not_checked |
| `PDFX4-VERSION-IDENTIFIER` | `pdfxid:GTS_PDFXVersion` = `PDF/X-4` (a producer's declaration, not evidence) | passed / failed / not_checked |
| `PDFX4-INFO-MATCHES-XMP` | Info `Title`, `Trapped`, `GTS_PDFXVersion` equal their XMP counterparts | passed / failed / not_checked |
| `PDFX4-TRAPPED` | `pdf:Trapped` is True or False (`Unknown` → not_checked) | passed / failed / not_checked |
| `PDFX4-PAGE-BOXES` | Every page has its own TrimBox or ArtBox | passed / failed / not_checked |
| `PDFX4-NO-SCRIPTING` | No JavaScript action, `/JS`, JavaScript name tree or JS OpenAction | passed / failed |
| `PDFX4-NO-MULTIMEDIA` | No Screen/Movie/Sound/RichMedia/3D annotation, Sound object or Rendition/Movie/Sound action | passed / failed |
| `PDFX4-NO-EXTERNAL-CONTENT` | No external stream data (`/F`), reference XObject or OPI | passed / failed |
| `PDFX4-OUTPUT-INTENT-SUBTYPE`, `-OUTPUT-CONDITION-IDENTIFIER`, `-TRIM-ART-EXCLUSIVE`, `-BLEED-RELATION`, `-ANNOTATION-PLACEMENT`, `-EMBEDDED-FILES`, `-HEADER-VERSION`, `-SPOT-ALTERNATE` | `SOURCE_REQUIRED`: observations only | always not_checked |
| `PDFX4-CONTENT-COLOUR-USAGE`, `PDFX4-FONT-GLYPH-COVERAGE` | Not inspectable (content usage and glyph coverage are not read) | always not_checked |

An encrypted document fails `PDFX4-ENCRYPTION`; every other rule is `not_checked`.

## Inputs and limits

Snapshot bytes (256 MiB bound, SHA-256), lopdf (opened with the session credential),
`print-resource-inspection/1` for OutputIntents, ICC headers and spot colours, and the Prompt 14A
page-box model. The object scan walks indirect objects and nested direct dictionaries/arrays
(bounded depth), including unused objects. The XMP
reader is bounded and finds simple element and attribute properties by namespace; it is not a full
XML parser. No independent PDF/X validator is run (`EXTERNAL PDF/X VALIDATION: NOT RUN`); see
`pdf-x-conversion-and-validation-design.md`.

## Related fixes in 14B

- `prepress.rs` now normalizes box arrays written with inverted corners (ISO 32000-1 §7.9.5), so
  such boxes are observed as valid geometry.
- `prepress.rs` reported Type0 (CID) fonts as not embedded (the descriptor is in the descendant)
  and Type3 fonts as not embedded; both are now observed correctly.
