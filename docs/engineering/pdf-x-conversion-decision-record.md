# PDF/X Conversion — Decision Record (Prompt 14C)

| | |
| --- | --- |
| Status | **PROPOSED — no approval given.** `pdf_x_export` stays `disabled`; no CMM, ICC profile or validator is added. |
| Date | 2026-12-15 |
| Scope | Evidence-based comparison of what real PDF/X conversion needs: a colour-management engine (CMM), ICC output profiles, an independent PDF/X validator and a controlled full rewrite; the phase order and the approvals each phase needs. No code. |
| Related | `pdf-x-conversion-and-validation-design.md` (architecture, phases X2–X8, selection criteria); Prompt 14A page-box editing (PR #45); Prompt 14B PDF/X-4 readiness checklist (PR #46) |

## How this record was sourced

Every fact below cites a public page read on 2026-12-15 (name, URL, section; quotes of at most 15
words). Anything not read from a source is `METADATA_REQUIRED`. Following the Prompt 14 rules,
nothing was downloaded or installed: no ICC profile, crate, tool or runtime. ISO 15930 (PDF/X) and
ISO 12647 are licensed and were not read.

Pages that could not be read: PDF Association "PDF/X in a Nutshell" and "PDF/X: The key facts"
(HTTP 403 to automated access); `littlecms.com/tags/lcms2-2.17` (404); NVD and cve.org search
(JavaScript-only results); the Debian `icc-profiles` copyright file (404).

## 1. Colour-management engine (CMM)

Selection criteria are those of the design document (ICC version coverage, DeviceN/spot
behaviour, deterministic transforms, rendering intents, thread/process safety, Rust FFI risk, CVE
response, licence, binary provenance, output equivalence on macOS arm64, Linux x64 and Windows x64).

| Candidate | Evidence | Open items |
| --- | --- | --- |
| **Little CMS 2** (C library) | Licence: "MIT License" — `github.com/mm2/Little-CMS` LICENSE file. A separate commercial product, LittleCMS PRO, is "offered under this commercial license" (littlecms.com/license, §5.3). Debian security tracker (`security-tracker.debian.org/tracker/source-package/lcms2`) lists 8 resolved CVEs (most recent CVE-2026-42798, CVE-2026-41254; older CVE-2018-16435, CVE-2016-10165, CVE-2013-7455, CVE-2013-4276, CVE-2013-4160, CVE-2014-0459) and 1 open issue marked unimportant (CVE-2025-29070); packaged version 2.19.1 in Debian forky/sid. | CVSS scores and dates: `METADATA_REQUIRED` (not on the tracker page). Behaviour for DeviceN/spot, black-point compensation and rendering intents against our corpus: `METADATA_REQUIRED` (needs a spike after approval). |
| **`lcms2` / `lcms2-sys` crates** (Rust bindings) | crates.io API: `lcms2` 6.3.0, licence "MIT", repository `github.com/kornelski/rust-lcms2`; `lcms2-sys` 4.2.0, licence "MIT", "support for Linux, macOS, and Windows". docs.rs (`lcms2-sys`, "Dynamic vs static linking configuration"): links a system library through pkg-config by default and builds "bundled LCMS 2.19.1 from source" when pkg-config fails (e.g. Windows) or the `static` feature is on. `lcms2` requires Rust 1.89 or later (docs.rs). | Needs a C toolchain on all three targets (cc build dependency) and a decision on static vs system linking; RustSec status of both crates: `METADATA_REQUIRED`; reproducible builds and binary provenance per platform: `METADATA_REQUIRED`. |
| **`qcms`** (pure Rust) | crates.io API: licence "MIT", repository `github.com/FirefoxGraphics/qcms`, description "lightweight color management", version 0.3.0. | CMYK output and print rendering intents: `METADATA_REQUIRED`; nothing read shows it targets prepress conversion. |
| **Platform colour systems** (ColorSync on macOS, Windows colour APIs, none built in on Linux) | No source read in this record. | Everything `METADATA_REQUIRED`. The design document already rejects them unless behaviour can be made equivalent and tested on all targets; with no Linux system CMM that bar looks hard to meet. |
| **Commercial CMMs** (e.g. LittleCMS PRO) | LittleCMS PRO commercial licence exists (littlecms.com/license); terms are subscription-based (§1.1). | Price, redistribution, CMYK/DeviceN feature set: `METADATA_REQUIRED`. |

**Proposal:** if conversion is pursued, evaluate `lcms2` with the bundled, statically linked LCMS
2.19.1 in a time-boxed spike (worker process only, never the main process), because it is the only
candidate with a published MIT licence, Rust bindings for all three targets and a visible CVE
record. Approval is required before the crate is added (AGENTS.md).

## 2. ICC output profiles

No profile was downloaded, so **no SHA-256 is known for any profile** (`METADATA_REQUIRED` for all).
The ICC registry (`registry.color.org/profile-registry/`) lists registered profiles and says the ICC
"accepts no responsibility for the performance of these profiles".

| Candidate | Characterization | Provider / copyright | Redistribution terms (registry "License:" field) | Version | SHA-256 |
| --- | --- | --- | --- | --- | --- |
| `PSOcoated_v3.icc` | FOGRA51 (ISO 12647-2:2013, PS1) | ECI / Heidelberger Druckmaschinen AG | "may be used, embedded and exchanged without restriction"; "may not be distributed, sold or altered without written permission" of ECI | ECI package `pso-coated_v3.zip` dated 2015-09-30 (eci.org downloads) | `METADATA_REQUIRED` |
| `PSOuncoated_v3_FOGRA52.icc` | FOGRA52 (ISO 12647-2:2013, PS5) | ECI / Heidelberger Druckmaschinen AG | Same wording as PSO Coated v3 | Package dated 2015-09-30 | `METADATA_REQUIRED` |
| `GRACoL2013_CRPC6.icc` | CGATS21-2-CRPC6 (ISO DIS 15339-2, CGATS.21-2) | Idealliance / X-Rite, Inc | "may be used, embedded, exchanged, and shared without restriction"; not "altered, or sold without written permission of IDEAlliance". Registry notes it "contains CXF data that some automated software programs may not recognize". | `METADATA_REQUIRED` (registry gives a Profile ID, not a version or checksum) | `METADATA_REQUIRED` |
| Adobe `U.S. Web Coated (SWOP) v2` and other Adobe CMYK profiles | `METADATA_REQUIRED` | Adobe | Adobe "ICC Profiles – Bundling license agreement" page holds two agreements. Exhibit A lists "Web Coated (SWOP) v2" and allows distribution standalone, embedded in image files, in hardware, or "as bundled with your own application software", with end-user licence and copyright-notice conditions. Exhibit B allows only embedded and standalone distribution and forbids bundling with application software. Both forbid modification. Which agreement applies to which download is not stated. | `METADATA_REQUIRED` | `METADATA_REQUIRED` |
| `eciCMYK v2` (FOGRA59 exchange space) | `METADATA_REQUIRED` | ECI (package `eci_cmyk_v2.zip`, 2021-07-05) | `METADATA_REQUIRED` (eci.org says details are "inside each download package") | Package 2021-07-05 | `METADATA_REQUIRED` |

Consequences:

- Shipping PSO Coated v3 or PSO Uncoated v3 inside the application is "distribution" and needs
  **written permission from ECI**.
- GRACoL2013 CRPC6 allows sharing without restriction (no alteration or sale), which makes it the
  most likely first candidate. Counsel must still confirm that bundling counts as sharing.
- Adobe profiles: whether embedding in a PDF counts as "embedded within digital image files" is a
  legal question (`METADATA_REQUIRED`).
- Every bundled profile needs the per-platform packaging record from the design document (licence,
  version, SHA-256 pin, target resource, digest smoke test, replacement owner).

## 3. Independent PDF/X validator

| Candidate | Evidence | Open items |
| --- | --- | --- |
| **veraPDF** | docs.verapdf.org/validation: implements "PDF/A-1, PDF/A-2, PDF/A-3, PDF/A-4, PDF/UA-1, PDF/UA-2 and WTPDF 1.0". None of `docs.verapdf.org/validation/`, `verapdf.org/home/`, `verapdf.org/` mentions PDF/X or ISO 15930. Licence: dual GPLv3+ / MPLv2+ (verapdf.org/home). Its Policy Checker "can be used to check for almost any quality in a PDF". | **Not a PDF/X validator** today; this matches the repository harness (`flavour_id_for_profile` → `PROFILE_UNAVAILABLE`). A custom policy profile would be our own rule set, not an independent PDF/X oracle. |
| **callas pdfToolbox CLI** (commercial) | Docker Hub `callassoftware/pdftoolbox-cli`: "command-line version of callas pdfToolbox for checking, fixing and converting PDF files"; runs need `--licenseserver=<license-server>`. A search-result snippet of the PDF Association product listing says its profiles cover "All ISO PDF standards: PDF/X, PDF/A, PDF/E and PDF/VT" (page itself not fetched). | Licence terms, price, CI/offline use, redistribution, exact PDF/X profiles and versions: `METADATA_REQUIRED`. Needs a licence server, so offline CI needs a vendor agreement. |
| Other commercial preflight tools (e.g. Enfocus PitStop Server, Acrobat Preflight) | No source read. | All `METADATA_REQUIRED`. Acrobat Preflight is interactive, not a CI tool. |
| **Ghostscript** | Licensing is handled by Artifex (ghostscript.com/licensing); Artifex products are "dual-licensed under open source with the GNU AGPLv3" with a commercial licence for those who cannot comply (artifex.com/licensing). Ghostscript docs (VectorDevices, pdfwrite) describe **creating** PDF/X with `-dPDFX`; the page is contradictory on versions (one place says versions 1, 3 and 4, another says only PDF/X-1 and PDF/X-3) and describes no validation. | It is a **converter, not a validator**. AGPLv3 is incompatible with shipping it in this application without a commercial licence. Not recommended in either role. |
| Test corpus (e.g. Ghent Workgroup test suites) | No source read. | `METADATA_REQUIRED`. The design document requires conforming and deliberately non-conforming fixtures regardless of the validator. |

**Proposal:** no validator can be chosen on open-source terms from what was read. X2 (independent
validation) needs either a commercial validator agreement that allows offline CI on macOS arm64,
Linux x64 and Windows x64, or an explicit decision to stay at the Prompt 14B readiness checklist.

## 4. Controlled full rewrite

Findings that constrain any content-stream conversion:

- Prompt 13 Gate 0 showed that PDFium `FPDFPageObj_AddMark` + `FPDFPage_GenerateContent` changes
  rendering (inline images dropped, colour leaks), while splicing operators into the original
  content stream with lopdf left every render byte-identical. **PDFium `GenerateContent` must not
  be used for conversion.**
- Precedents in the repository: `a11y_tagging` (lopdf BDC/EMC splicing with an appearance
  invariant), `page_marks` (appended streams), `StructureWriter` (incremental structure writes),
  `pdf_optimizer` (full rewrite of a copy with PDFium-verified page count, sizes and object counts).

Proposed shape (for approval, not implemented):

1. Work on a private copy in the job worker; the session document changes only through atomic
   publication.
2. Parse each content stream, Form XObject, pattern and annotation appearance with lopdf; rewrite
   only colour operators (`g/G`, `rg/RG`, `k/K`, `cs/CS`, `sc/SC`, `scn/SCN`), colour-space
   resources, image samples and shading functions through the CMM; leave every other operator
   byte-identical.
3. Invariants verified with PDFium before publication: identical geometry (non-white coverage
   masks), identical text extraction and positions, identical page boxes and annotation set,
   and colour error within a stated ΔE budget against the CMM's own soft proof.
4. Transparency groups, blend colour spaces, soft masks and overprint (X7) need their own design;
   anything not handled refuses the conversion instead of producing a partial file.
5. A conversion that writes a new document invalidates signatures; it must use the copy-path
   signature-loss report (`signaturesInvalidated`).
6. Only a pass from the independent validator (section 3) on the exact output SHA-256 may publish
   a file called PDF/X.

## 5. Recommendation: approvals and phases

| Phase (design document) | Needs approval of | Unblocked by | Recommendation |
| --- | --- | --- | --- |
| Readiness checklist (Prompt 14B) | — | done (PR #46) | Keep as the only PDF/X surface until X2 exists. |
| **X2** independent validation | A validator licence that allows offline CI on all three platforms (commercial, e.g. callas — terms `METADATA_REQUIRED`) | Vendor terms + platform smoke runs | **First.** Without an independent oracle no later phase can be accepted. |
| **X3** ICC asset management | Each profile: licence confirmation (ECI written permission for PSO v3; counsel review for GRACoL2013 sharing and Adobe agreements), version, SHA-256 pin, packaging record | Legal confirmation + pinned bytes | After X2; start with GRACoL2013 CRPC6 if counsel agrees. |
| **X4** OutputIntent remediation (only when content already fits the printing condition) | X2 and X3 approvals; proof that content needs no conversion, from the validator | X2 report on the exact digest | After X3. |
| **X5** fonts and forbidden features | Full-rewrite design (section 4) | — | After X4. |
| **X6** colour conversion | CMM crate (`lcms2`, C toolchain on three platforms), conversion design, ΔE budget | CMM spike results | After X5. |
| **X7** transparency and complex graphics | Separate design approval | X6 corpus results | After X6. |
| **X8** activation of `pdf_x_export` | All of the above with cross-platform runtime smoke tests | — | Last. |

Until an approval is recorded here (date, scope, approver), `pdf_x_export` stays disabled and
`gap-pdf-x-export-pipeline` stays open.
