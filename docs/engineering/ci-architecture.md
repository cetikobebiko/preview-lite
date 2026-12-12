# CI Architecture — 11I-F

Source-of-truth for the GitHub Actions CI taxonomy, job DAG, execution-class
mapping, and evidence contract. The machine-readable execution class registry is
`docs/engineering/test-execution-registry.json`; this document records how those
layers map onto CI jobs.

## 1. Execution classes (canonical, from 11I-B)

```
FAST_LOCAL        — no PDFium runtime, no native OS API, no artifact, no network
NATIVE_PLATFORM   — real PDFium runtime / real worker / native OS behavior
EXACT_ARTIFACT    — packaged release artifact (.dmg/.app/.deb/.msi/.nsis)
```

CI does not invent new, conflicting test classifications.

## 2. Job taxonomy

| Job class | Execution class | Runner | Status |
|---|---|---|---|
| `FAST_LOCAL` | FAST_LOCAL | `ubuntu-22.04` (single, platform-independent) | implemented (`fast-local.yml`; stages SHA-256-pinned `libpdfium.so` for `tauri-build` resource check, executes zero PDFium tests) |
| `MACOS_NATIVE` | NATIVE_PLATFORM | `macos-15` (arm64) | implemented (`atomic-document-io.yml`, `secure-redaction-acceptance.yml`; repo-committed `libpdfium.dylib`) |
| `LINUX_NATIVE` | NATIVE_PLATFORM | `ubuntu-22.04` (x64) | runtime SHA-256 pinned (`platform-support.json`, `supplyChainStatus: COMPLETE`), provisioned via `scripts/provision-pdfium-runtime.mjs` |
| `WINDOWS_NATIVE` | NATIVE_PLATFORM | `windows-latest` (x64) | runtime SHA-256 pinned (`platform-support.json`, `supplyChainStatus: COMPLETE`), provisioned via `scripts/provision-pdfium-runtime.mjs` |
| `MACOS_ARTIFACT_BUILD` | EXACT_ARTIFACT | `macos-15` | `release.yml` (`publish-release`) |
| `LINUX_ARTIFACT_BUILD` | EXACT_ARTIFACT | `ubuntu-22.04` | `release.yml` (`publish-release`) |
| `WINDOWS_ARTIFACT_BUILD` | EXACT_ARTIFACT | `windows-latest` | `build-windows.yml` / `release.yml` (`publish-release`) |
| `MACOS_ARTIFACT_SMOKE` | EXACT_ARTIFACT | `macos-15` | F3+ (offline harness self-tests wired in CI) |
| `LINUX_ARTIFACT_SMOKE` | EXACT_ARTIFACT | `ubuntu-22.04` | F3+ (offline harness self-tests wired in CI) |
| `WINDOWS_ARTIFACT_SMOKE` | EXACT_ARTIFACT | `windows-latest` | F3+ (offline harness self-tests wired in CI) |
| `EXTERNAL_VALIDATION` | optional diagnostic | — | not required (disabled) |
| `DEPENDENCY_AUDIT` | supply-chain check (no test class) | `ubuntu-22.04` | implemented: `dependency-audit.yml` (`cargo audit` + `npm audit` on PRs, `main`, and weekly) |
| `RELEASE_GATE` | signing/publish | — | `release.yml` splits read-only `verify` from `contents: write` `publish-release` |

## 3. CI DAG

```
FAST_LOCAL
   │
   ├───────────────┐
   ↓               ↓
MACOS_NATIVE   LINUX_NATIVE / WINDOWS_NATIVE   (parallel)
   │               │
   ↓               ↓
MACOS_ARTIFACT_BUILD  LINUX/WINDOWS_ARTIFACT_BUILD
        ...               ...
   ↓               ↓
MACOS_ARTIFACT_SMOKE  LINUX/WINDOWS_ARTIFACT_SMOKE
        ...               ...
        (EXTERNAL_VALIDATION — optional, never release-blocking)
   ↓
RELEASE_GATE
```

`FAST_LOCAL` executes no PDFium runtime tests and requires no packaged artifact.
Because `tauri-build` checks `tauri.linux.conf.json` `bundle.resources` (`lib/libpdfium.so`)
at compile time, `fast-local.yml` stages the SHA-256-pinned Linux library via
`scripts/provision-pdfium-runtime.mjs` before compiling Rust `FAST_LOCAL` test binaries;
no `FAST_LOCAL` test loads PDFium at runtime.

## 4. F2 deliverables

- `scripts/compute-artifact-manifest.mjs` — producer SHA-256 identity manifest.
- `scripts/verify-artifact-identity.mjs` — consumer byte-identity re-hash (fail-closed on mismatch/missing/extra).
- `scripts/collect-test-evidence.mjs` — runs FAST_LOCAL registry targets, captures
  per-target observed test count + exit code + vitest aggregate counts, and emits
  evidence JSON consumed by `verify-test-evidence.mjs`.
- `.github/workflows/fast-local.yml` — the FAST_LOCAL job class (least-privilege,
  bounded timeout, concurrency, validator + evidence wiring).

## 5. Artifact identity contract

Producer builds once; consumer re-hashes and compares unconditionally. SHA-256
match is required; filename alone is never trusted (11i-f-handoff §2/§9).

```
producer: build → compute-artifact-manifest.mjs (sha256 + byteLength) → upload artifact + manifest
consumer: download → verify-artifact-identity.mjs (re-hash == producer hash) → smoke exact bytes
```

## 6. Permissions (default deny / least privilege)

- `FAST_LOCAL`, `atomic-document-io.yml`, `build-windows.yml`, `dependency-audit.yml`, and `release.yml` (`verify` job): `contents: read` only, with explicit `concurrency` and `timeout-minutes`.
- Artifact build/smoke: `contents: read` (+ `actions: read` where cross-job download is used).
- `RELEASE_GATE` (`release.yml` `publish-release` job): `contents: write` scoped strictly to the publish job (gated on `needs: [verify]`), tag push / manual dispatch only.
- No top-level `write-all` or workflow-wide `contents: write`.

## 7. Untrusted PR boundary

- No `pull_request_target` anywhere (audited F1). Untrusted PR code runs with
  default `contents: read` in `fast-local.yml`, `atomic-document-io.yml`, and `dependency-audit.yml`.
- Signing/release credentials are never exposed to `pull_request` events.
- `release.yml` runs `verify` with `contents: read` before `publish-release` (`contents: write`),
  and does not pass unused updater signing secrets (`tauri-plugin-updater` is not configured).

## 8. False-green contract (B5)

Command exit 0 alone is never PASS. Every job verifies expected target count
(via `collect-test-evidence.mjs` + `verify-test-evidence.mjs`) and expected
evidence files. Vitest runs with `passWithNoTests: false` and `allowOnly: false`.

## 9. Network model (per job)

| Job | Network |
|---|---|
| FAST_LOCAL | `DEPENDENCY_PROVISIONING_ONLY` (npm ci, cargo --locked fetch, plus SHA-256-pinned Linux `libpdfium.so` archive staging for `tauri-build` resource check; no PDFium execution) |
| NATIVE (macOS) | `NONE_REQUIRED` for runtime (repo-committed dylib) + dependency provisioning |
| NATIVE (linux/windows) | `RUNTIME_PROVISIONING` via `scripts/provision-pdfium-runtime.mjs` (SHA-256 pinned in `platform-support.json`, `supplyChainStatus: COMPLETE`) |
| ARTIFACT_BUILD | `DEPENDENCY_PROVISIONING_ONLY` + `RUNTIME_PROVISIONING` (non-macOS) |
| ARTIFACT_SMOKE | `ARTIFACT_TRANSFER` (download-artifact; runtime bundled in artifact) |
| RELEASE_GATE | `EXTERNAL_SERVICE_REQUIRED` (trusted publish) |
| DEPENDENCY_AUDIT | `ADVISORY_DB_FETCH` (crates.io for pinned `cargo-audit`, RustSec advisory-db, and npm registry for `npm audit`) |

## 10. Known gaps

```
CI_ACTION_PIN_REQUIRED                — actions pinned by major/version tags (@v4/@v0/@1.99.1); commit SHAs not yet pinned
EXACT_ARTIFACT_SMOKE_CI_DEFERRED      — offline harness self-tests run in CI; live packaged-artifact smoke jobs remain F3+
BRANCH_PROTECTION_REQUIREMENTS: UNKNOWN — not visible from codebase
CI EXECUTION: NOT RUN                 — local agent is strict-offline; no workflow dispatch
```

## 11. Dependency audit

`dependency-audit.yml` runs two read-only jobs on every pull request, on `main`, and
every Monday:
- `cargo-audit`: runs `cargo audit` (cargo-audit 0.22.2, Rust 1.99.1) in `src-tauri/`
  against `Cargo.lock`. A RustSec vulnerability fails the job; unmaintained/unsound
  warnings are reported only. Ignored advisories live in `src-tauri/.cargo/audit.toml`,
  each with its containment and exit condition (currently empty).
- `npm-audit`: runs `npm audit` against `package-lock.json` (Node 22.16.0, npm 10.9.2).

Both are kept out of `FAST_LOCAL` because fetching advisory databases is outside that
job's network model.
