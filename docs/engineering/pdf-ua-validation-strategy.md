# PDF/UA Validation Strategy

## Capability boundary

The built-in Basic Accessibility Audit is not a PDF/UA validator. Full machine validation must be a separately named, disabled capability (`pdf_ua_machine_validation`) with a separate result model and dependency lifecycle. Human checks must remain separate even after machine validation succeeds.

## Profile selection

- PDF/UA-1: ISO 14289-1:2014, based on PDF 1.7.
- PDF/UA-2: ISO 14289-2:2024, based on PDF 2.0 and including namespace-era semantics.
- Header version, Catalog `/Version`, XMP part/revision and contradictions are all inputs. The basic audit selects the UA-1 reference only for effective PDF 1.7 and UA-2 only for effective PDF 2.0 with the supported revision declaration; mismatches remain undetermined.
- A declaration selects or informs a validation profile but never proves conformance.
- Unknown revisions, conflicting declarations and unsupported PDF versions fail closed.

## Validator candidates

| Candidate | UA profiles and output | Packaging/runtime | Decision |
|---|---|---|---|
| veraPDF | Built-in `ua1`/`ua2` flavours and the CLI machine readable report (`--format mrr`) | User-installed (A1): nothing bundled, so no redistribution licensing, JVM bundle or JVM CVE tracking in this app; minimum 1.30.2 pinned; Java runtime required (Homebrew `verapdf` brings `openjdk`) | Integrated as an experimental, user-installed external check (Prompt 12, `run_session_verapdf_check`); bundling (A2) not decided |
| PAC 2026 | PDF/UA/WCAG desktop inspection with human-review tooling | Windows/.NET; no public CLI/batch and no macOS production version | Manual cross-check only |
| axesSense | Commercial validation/service options | Contract, network/privacy, offline and profile-version guarantees require vendor confirmation | Enterprise evaluation only |
| Acrobat Preflight | Commercial desktop validation workflows | No verified redistributable headless structured API for this application | Not an embedded candidate |

An integration must use an immutable session snapshot rather than the active display path, work offline by default, have memory/time/process limits, protect encrypted-document credentials, pin the validator and ruleset version, and pass license/security review. No validator executable or runtime is added by Prompt 10B.

Prompt 12 meets these for the user-installed veraPDF: the job copy of the snapshot only, bare file name and fixed argv, no update check and HTTP(S) proxied to a closed port, 300 s timeout, bounded report size, `-Xmx1g`, process-tree kill on cancel/timeout, password-protected documents refused, minimum version 1.30.2 and the profile name in the report checked. Details: `external-validation-contract.md` §4 "Production Path". The exact-artifact evidence gap `gap-pdf-ua-machine-validator` stays open until a real veraPDF run is recorded.

## Separate result model

A future result should be shaped independently from the basic audit:

```text
ExternalPdfUaValidationReport {
  validatorName,
  validatorVersion,
  profile,
  machineValidationResult,
  failedRules,
  reportDigest,
  humanChecksOutstanding,
  warnings
}
```

Machine success may be described only as “PDF/UA machine checks passed.” It must not produce a full conformance statement while required human checks remain.

## Human-review record design

A future `AccessibilityHumanReview` may bind the audit version and document digest to reviewer identity, timestamp, item decisions and notes. Reviewer authentication, signed attestation, persistence, certificate generation and compliance claims are not part of the Basic Accessibility Audit.

## Remaining blockers

- Complete PDF/UA-2 namespace, associated-files and MathML rules
- Full ParentTree/MCID/content-stream and Form XObject validation
- Unicode, ToUnicode and glyph-semantic validation
- Reliable annotation/form identity correlation
- Validator/runtime packaging (A2), licensing and update policy; a credential transport for password-protected documents (refused today)
- Recorded real-veraPDF evidence on each platform (`gap-pdf-ua-machine-validator`) and a CI job (11I-F5)
- A recorded and reviewable human-assessment workflow

## Sources

- [ISO 14289-1:2014](https://www.iso.org/standard/64599.html)
- [ISO 14289-2:2024](https://www.iso.org/standard/82278.html)
- [Matterhorn Protocol 1.1](https://pdfa.org/resource/the-matterhorn-protocol/)
- [veraPDF validation documentation](https://docs.verapdf.org/validation/)
- [veraPDF CLI profiles and reports](https://docs.verapdf.org/cli/validation/)
- [PAC download and platform support](https://pac.pdf-accessibility.org/en/download)
- [PAC FAQ](https://pac.pdf-accessibility.org/en/resources/faq)
