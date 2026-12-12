//! Session-native external PDF/UA machine check with the user's own veraPDF
//! (Prompt 12, distribution model A1).
//!
//! veraPDF only ever sees the job directory's copy of the immutable session
//! snapshot, by bare file name with the job directory as working directory: no
//! user path, display path or password reaches its command line or environment.
//! The Tauri process never opens the PDF; it hashes the report bytes only.
//!
//! The result is a separate model (`ExternalPdfUaValidationReport`) next to the
//! basic accessibility audit. Every state except `machine_checks_passed` is
//! non-passing, and even that one only means "PDF/UA machine checks passed":
//! human checks are always outstanding and no conformance is claimed.

use crate::document_session::{
    ChildOutputLimits, DocumentSessionError, DocumentSessionStore, SessionJobContext,
    SessionJobOperationError, SessionJobOutcome,
};
use crate::external_validation::types::{RuleFindingStatus, ToolResolutionMethod};
use crate::external_validation::verapdf::{
    classify_probe, classify_validation, run_bounded, sha256_digest, MrrSummary, VerapdfConfig,
    VerapdfHarness, VerapdfProbeFailure, VerapdfRunError, VerapdfRunVerdict, MIN_VERAPDF_VERSION,
    PROBE_OUTPUT_LIMITS, PROBE_TIMEOUT, VERAPDF_PROGRAM_NAME,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub const EXTERNAL_PDF_UA_REPORT_SCHEMA_VERSION: u32 = 1;
/// Failed rules listed in the report; the counts stay exact.
pub const MAX_LISTED_FAILED_RULES: usize = 50;
pub const VERAPDF_VALIDATION_TIMEOUT: Duration = Duration::from_secs(300);
pub const VERAPDF_VALIDATION_OUTPUT_LIMITS: ChildOutputLimits = ChildOutputLimits {
    max_stdout_bytes: 16 * 1024 * 1024,
    max_stderr_bytes: 64 * 1024,
};
const JAVA_HOME_TOOL_TIMEOUT: Duration = Duration::from_secs(10);
const JAVA_HOME_TOOL_LIMITS: ChildOutputLimits = ChildOutputLimits {
    max_stdout_bytes: 4 * 1024,
    max_stderr_bytes: 4 * 1024,
};
const MAX_CONFIGURED_PATH_BYTES: usize = 4096;
pub const EXTERNAL_VALIDATION_BUSY: &str = "EXTERNAL_VALIDATION_BUSY";

/// PDF/UA part to check against. There is no automatic flavour detection: the
/// user or the basic audit's reference profile chooses.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfUaMachineProfile {
    Ua1,
    Ua2,
}

impl PdfUaMachineProfile {
    pub fn profile_id(self) -> &'static str {
        match self {
            Self::Ua1 => crate::external_validation::verapdf::profiles::PDF_UA_1,
            Self::Ua2 => crate::external_validation::verapdf::profiles::PDF_UA_2,
        }
    }

    pub fn flavour_id(self) -> &'static str {
        match self {
            Self::Ua1 => "ua1",
            Self::Ua2 => "ua2",
        }
    }
}

/// Outcome of one external machine check. Only `MachineChecksPassed` is passing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalMachineCheckResult {
    MachineChecksPassed,
    MachineChecksFailed,
    ToolNotFound,
    JavaUnavailable,
    VersionUnsupported,
    ProfileUnavailable,
    EncryptedUnsupported,
    Timeout,
    ReportUnparseable,
    OutputTooLarge,
    ExecutionFailed,
}

impl ExternalMachineCheckResult {
    pub fn is_machine_pass(self) -> bool {
        matches!(self, Self::MachineChecksPassed)
    }
}

/// One failed veraPDF rule; text is validator data, shown as plain text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPdfUaFailedRule {
    pub specification: Option<String>,
    pub clause: Option<String>,
    pub test_number: Option<u32>,
    pub description: Option<String>,
    pub failed_checks: Option<u64>,
}

/// Separate result model of `pdf-ua-validation-strategy.md` ("Separate result model").
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalPdfUaValidationReport {
    pub schema_version: u32,
    pub session_id: String,
    pub content_generation: u64,
    pub validator_name: String,
    pub validator_version: Option<String>,
    pub tool_resolution: ToolResolutionMethod,
    pub profile: PdfUaMachineProfile,
    pub profile_name: Option<String>,
    pub machine_validation_result: ExternalMachineCheckResult,
    pub failed_rules: Vec<ExternalPdfUaFailedRule>,
    pub failed_rule_count: u64,
    pub failed_check_count: u64,
    pub passed_rule_count: u64,
    pub failed_rules_truncated: bool,
    /// `sha256:` of the raw report bytes veraPDF printed (provenance; a new run
    /// prints new timestamps, so it differs between runs).
    pub report_digest: Option<String>,
    /// Always true: machine checks never cover the human checks of PDF/UA.
    pub human_checks_outstanding: bool,
    pub warnings: Vec<String>,
    /// Fixed diagnostic text; never carries a file system path.
    pub detail: Option<String>,
    pub duration_ms: u64,
}

/// Where to look for veraPDF.
#[derive(Clone, Debug, Default)]
pub struct VerapdfLookup {
    /// `externalValidation.verapdfPath` from app settings. When set, it is the only
    /// candidate: an invalid value is reported, never silently replaced.
    pub configured: Option<String>,
    pub path_var: Option<OsString>,
    pub known_dirs: Vec<PathBuf>,
    /// A configured launcher may not live under these (app data, temp).
    pub forbidden_roots: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerapdfLocation {
    Found {
        program: PathBuf,
        method: ToolResolutionMethod,
    },
    NotFound(String),
}

/// Everything one check needs besides the job context.
#[derive(Clone, Debug)]
pub struct VerapdfCheckRequest {
    pub profile: PdfUaMachineProfile,
    pub lookup: VerapdfLookup,
    /// macOS `/usr/libexec/java_home`; `None` skips the Java pre-check.
    pub java_home_tool: Option<PathBuf>,
    /// The app's own `JAVA_HOME`; a usable one makes the pre-check unnecessary.
    pub inherited_java_home: Option<OsString>,
    pub validation_timeout: Duration,
    pub output_limits: ChildOutputLimits,
}

impl VerapdfCheckRequest {
    pub fn production(
        profile: PdfUaMachineProfile,
        configured: Option<String>,
        app_data_dir: Option<PathBuf>,
    ) -> Self {
        let mut forbidden_roots = vec![std::env::temp_dir()];
        forbidden_roots.extend(app_data_dir);
        Self {
            profile,
            lookup: VerapdfLookup {
                configured,
                path_var: std::env::var_os("PATH"),
                known_dirs: known_install_dirs(),
                forbidden_roots,
            },
            java_home_tool: cfg!(target_os = "macos")
                .then(|| PathBuf::from("/usr/libexec/java_home")),
            inherited_java_home: std::env::var_os("JAVA_HOME"),
            validation_timeout: VERAPDF_VALIDATION_TIMEOUT,
            output_limits: VERAPDF_VALIDATION_OUTPUT_LIMITS,
        }
    }
}

/// Documented default locations: the Homebrew prefixes (homebrew-core `verapdf`
/// formula) and the veraPDF installer default `$USER_HOME/verapdf`
/// (`installer/src/main/izpack/install.xml`, `TargetPanel.dir`).
pub fn known_install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(target_os = "macos")]
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    let home = if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        std::env::var_os("HOME")
    };
    if let Some(home) = home.filter(|home| !home.is_empty()) {
        dirs.push(PathBuf::from(home).join("verapdf"));
    }
    dirs
}

fn is_launcher(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn file_name_is_launcher(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            if cfg!(windows) {
                name.eq_ignore_ascii_case(VERAPDF_PROGRAM_NAME)
            } else {
                name == VERAPDF_PROGRAM_NAME
            }
        })
}

/// Validates a launcher path from the settings: absolute, named `verapdf`
/// (`verapdf.bat` on Windows) before and after resolving links, a regular
/// executable file that neither it nor its folder is world-writable, and not
/// inside app data or temp.
pub fn validate_configured_verapdf_path(
    raw: &str,
    forbidden_roots: &[PathBuf],
) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.len() > MAX_CONFIGURED_PATH_BYTES {
        return Err("yol boş ya da çok uzun".to_string());
    }
    if raw.chars().any(char::is_control) {
        return Err("yol denetim karakteri içeriyor".to_string());
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err("yol mutlak değil".to_string());
    }
    if !file_name_is_launcher(path) {
        return Err(format!("dosya adı {VERAPDF_PROGRAM_NAME} değil"));
    }
    let canonical = path
        .canonicalize()
        .map_err(|_| "dosya bulunamadı".to_string())?;
    if !file_name_is_launcher(&canonical) {
        return Err(format!("bağlantının hedefi {VERAPDF_PROGRAM_NAME} değil"));
    }
    if !is_launcher(&canonical) {
        return Err("çalıştırılabilir bir dosya değil".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let world_writable = |p: &Path| {
            std::fs::metadata(p)
                .map(|metadata| metadata.permissions().mode() & 0o002 != 0)
                .unwrap_or(true)
        };
        if world_writable(&canonical) {
            return Err("dosya herkes tarafından yazılabilir".to_string());
        }
        if canonical.parent().is_none_or(world_writable) {
            return Err("klasör herkes tarafından yazılabilir".to_string());
        }
    }
    for root in forbidden_roots {
        let root = root.canonicalize().unwrap_or_else(|_| root.clone());
        if canonical.starts_with(&root) {
            return Err("uygulama verisi ya da geçici klasör altında".to_string());
        }
    }
    Ok(canonical)
}

/// Resolution order: configured path (exclusive), PATH, known install dirs.
pub fn resolve_verapdf(lookup: &VerapdfLookup) -> VerapdfLocation {
    if let Some(raw) = lookup.configured.as_deref().filter(|raw| !raw.is_empty()) {
        return match validate_configured_verapdf_path(raw, &lookup.forbidden_roots) {
            Ok(program) => VerapdfLocation::Found {
                program,
                method: ToolResolutionMethod::ConfiguredPath,
            },
            Err(reason) => VerapdfLocation::NotFound(format!(
                "Ayarlardaki veraPDF yolu kullanılamıyor: {reason}."
            )),
        };
    }
    if let Some(path_var) = &lookup.path_var {
        for dir in std::env::split_paths(path_var) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(VERAPDF_PROGRAM_NAME);
            if is_launcher(&candidate) {
                return VerapdfLocation::Found {
                    program: candidate,
                    method: ToolResolutionMethod::PathLookup,
                };
            }
        }
    }
    for dir in &lookup.known_dirs {
        let candidate = dir.join(VERAPDF_PROGRAM_NAME);
        if is_launcher(&candidate) {
            return VerapdfLocation::Found {
                program: candidate,
                method: ToolResolutionMethod::KnownInstallLocation,
            };
        }
    }
    VerapdfLocation::NotFound(
        "veraPDF bulunamadı (PATH, Homebrew ve ~/verapdf arandı).".to_string(),
    )
}

/// A Homebrew `verapdf` brings its own `openjdk` (formula dependency) and sets
/// `JAVA_HOME` itself, so the Java pre-check is skipped for it.
pub fn is_homebrew_verapdf(program: &Path) -> bool {
    let canonical = program
        .canonicalize()
        .unwrap_or_else(|_| program.to_path_buf());
    let parts = canonical
        .components()
        .map(|part| part.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>();
    parts
        .windows(2)
        .any(|pair| pair[0] == "Cellar" && pair[1] == "verapdf")
}

/// Reads `externalValidation.verapdfPath` from `app_config.json` without
/// touching the file (a corrupt file is the settings reader's business).
pub fn read_configured_verapdf_path(config_dir: &Path) -> Option<String> {
    let bytes = std::fs::read(config_dir.join("app_config.json")).ok()?;
    if bytes.len() > crate::app_config::MAX_CONFIG_BYTES {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value
        .get("externalValidation")?
        .get("verapdfPath")?
        .as_str()
        .map(str::to_string)
        .filter(|path| !path.is_empty())
}

enum JavaCheck {
    Ready(Option<PathBuf>),
    Unavailable,
}

/// macOS: find a Java runtime with `java_home` before veraPDF runs, so the launcher
/// never reaches the `/usr/bin/java` stub (which fails and may open a system dialog).
fn check_java_home(
    tool: &Path,
    inherited_java_home: Option<&OsString>,
    context: &SessionJobContext,
) -> Result<JavaCheck, SessionJobOperationError> {
    if let Some(home) = inherited_java_home.filter(|home| !home.is_empty()) {
        if Path::new(&home).join("bin").join("java").is_file() {
            return Ok(JavaCheck::Ready(None));
        }
    }
    let mut command = std::process::Command::new(tool);
    let output = match context
        .child_processes
        .run_process_tree_with_bounded_output_timeout(
            &mut command,
            JAVA_HOME_TOOL_TIMEOUT,
            &context.cancellation,
            JAVA_HOME_TOOL_LIMITS,
        ) {
        Ok(output) => output,
        Err(error @ SessionJobOperationError::Cancelled(_)) => return Err(error),
        Err(_) => return Ok(JavaCheck::Unavailable),
    };
    if !output.status.success() {
        return Ok(JavaCheck::Unavailable);
    }
    let home = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let home = PathBuf::from(home);
    if home.is_absolute() && home.join("bin").join("java").is_file() {
        Ok(JavaCheck::Ready(Some(home)))
    } else {
        Ok(JavaCheck::Unavailable)
    }
}

fn clause_key(clause: Option<&str>) -> Vec<u64> {
    clause
        .unwrap_or_default()
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(u64::MAX))
        .collect()
}

fn failed_rules_of(summary: &MrrSummary) -> (Vec<ExternalPdfUaFailedRule>, usize) {
    let mut failed = summary
        .result
        .rules
        .iter()
        .filter(|rule| rule.status == RuleFindingStatus::Fail)
        .map(|rule| ExternalPdfUaFailedRule {
            specification: rule.spec_reference.clone(),
            clause: rule.clause.clone(),
            test_number: rule.test_number,
            description: rule.message.clone(),
            failed_checks: rule.failed_checks,
        })
        .collect::<Vec<_>>();
    failed.sort_by(|a, b| {
        (
            &a.specification,
            clause_key(a.clause.as_deref()),
            a.test_number,
        )
            .cmp(&(
                &b.specification,
                clause_key(b.clause.as_deref()),
                b.test_number,
            ))
    });
    let listed_total = failed.len();
    failed.truncate(MAX_LISTED_FAILED_RULES);
    (failed, listed_total)
}

/// Builds reports; every state starts non-passing with human checks outstanding.
struct ReportBuilder {
    report: ExternalPdfUaValidationReport,
    started: Instant,
}

impl ReportBuilder {
    fn new(context: &SessionJobContext, profile: PdfUaMachineProfile) -> Self {
        Self {
            report: ExternalPdfUaValidationReport {
                schema_version: EXTERNAL_PDF_UA_REPORT_SCHEMA_VERSION,
                session_id: context.owner_session_id.clone(),
                content_generation: context.captured_content_generation,
                validator_name: "veraPDF".to_string(),
                validator_version: None,
                tool_resolution: ToolResolutionMethod::Unresolved,
                profile,
                profile_name: None,
                machine_validation_result: ExternalMachineCheckResult::ExecutionFailed,
                failed_rules: Vec::new(),
                failed_rule_count: 0,
                failed_check_count: 0,
                passed_rule_count: 0,
                failed_rules_truncated: false,
                report_digest: None,
                human_checks_outstanding: true,
                warnings: Vec::new(),
                detail: None,
                duration_ms: 0,
            },
            started: Instant::now(),
        }
    }

    fn finish(
        mut self,
        result: ExternalMachineCheckResult,
        detail: Option<&str>,
    ) -> ExternalPdfUaValidationReport {
        self.report.machine_validation_result = result;
        self.report.detail = detail.map(str::to_string);
        self.report.human_checks_outstanding = true;
        self.report.duration_ms = self.started.elapsed().as_millis() as u64;
        self.report
    }
}

/// Runs one check inside a snapshot job. Cancellation propagates as the job's
/// cancellation; every other failure becomes a typed, non-passing report.
pub fn run_verapdf_check(
    context: &SessionJobContext,
    request: &VerapdfCheckRequest,
) -> Result<ExternalPdfUaValidationReport, SessionJobOperationError> {
    use ExternalMachineCheckResult as R;
    context.cancellation.check_cancelled()?;
    let mut builder = ReportBuilder::new(context, request.profile);

    // A password-protected document is never handed over: veraPDF takes the
    // password only as a command-line argument.
    if context.credential.is_some() {
        return Ok(builder.finish(
            R::EncryptedUnsupported,
            Some("Parolayla açılan belgeler harici doğrulamaya gönderilmez."),
        ));
    }

    let (program, method) = match resolve_verapdf(&request.lookup) {
        VerapdfLocation::Found { program, method } => (program, method),
        VerapdfLocation::NotFound(detail) => {
            return Ok(builder.finish(R::ToolNotFound, Some(&detail)));
        }
    };
    builder.report.tool_resolution = method.clone();
    let Some(executable) = program.to_str().map(str::to_string) else {
        return Ok(builder.finish(
            R::ToolNotFound,
            Some("veraPDF yolu UTF-8 olmadığı için kullanılamıyor."),
        ));
    };

    let java_home = match &request.java_home_tool {
        Some(tool) if !is_homebrew_verapdf(&program) => {
            match check_java_home(tool, request.inherited_java_home.as_ref(), context)? {
                JavaCheck::Ready(home) => home,
                JavaCheck::Unavailable => {
                    return Ok(builder.finish(
                        R::JavaUnavailable,
                        Some("veraPDF için Java çalışma ortamı bulunamadı."),
                    ));
                }
            }
        }
        _ => None,
    };

    let harness = VerapdfHarness::with_config(VerapdfConfig {
        executable,
        jvm_args: vec!["-Xmx1g".to_string()],
        use_xml_output: true,
        timeout_secs: request.validation_timeout.as_secs(),
        max_output_bytes: request.output_limits.max_stdout_bytes,
    })
    .with_resolution(method)
    .with_java_home(java_home);

    // 1. Identity: one JVM prints the flavour list and the version.
    let probe = match run_bounded(
        &mut harness.probe_command(),
        PROBE_TIMEOUT,
        PROBE_OUTPUT_LIMITS,
        &context.child_processes,
        &context.cancellation,
    ) {
        Ok(output) => classify_probe(output.status.code(), &output.stdout, &output.stderr),
        Err(VerapdfRunError::Cancelled(error)) => return Err(error),
        Err(VerapdfRunError::NotFound(_)) => {
            return Ok(builder.finish(R::ToolNotFound, Some("veraPDF başlatılamadı.")));
        }
        Err(VerapdfRunError::Timeout) => {
            return Ok(builder.finish(
                R::Timeout,
                Some("veraPDF sürüm sorgusu zaman aşımına uğradı."),
            ));
        }
        Err(VerapdfRunError::OutputTooLarge | VerapdfRunError::Failed(_)) => {
            return Ok(builder.finish(
                R::ExecutionFailed,
                Some("veraPDF sürüm sorgusu başarısız oldu."),
            ));
        }
    };
    let probe = match probe {
        Ok(probe) => probe,
        Err(VerapdfProbeFailure::JavaUnavailable(_)) => {
            return Ok(builder.finish(
                R::JavaUnavailable,
                Some("veraPDF için Java çalışma ortamı bulunamadı."),
            ));
        }
        Err(VerapdfProbeFailure::Unparseable(_) | VerapdfProbeFailure::Failed(_)) => {
            return Ok(builder.finish(R::ExecutionFailed, Some("veraPDF sürümü okunamadı.")));
        }
    };
    builder.report.validator_version = Some(probe.version.clone());
    if !VerapdfHarness::version_satisfies(&probe.version, MIN_VERAPDF_VERSION) {
        return Ok(builder.finish(
            R::VersionUnsupported,
            Some(&format!(
                "veraPDF {} desteklenmiyor; en az {MIN_VERAPDF_VERSION} gerekir.",
                probe.version
            )),
        ));
    }
    let flavour = request.profile.flavour_id();
    if !probe.flavours.iter().any(|known| known == flavour) {
        return Ok(builder.finish(
            R::ProfileUnavailable,
            Some(&format!(
                "Bu veraPDF sürümü {} profilini sunmuyor.",
                request.profile.profile_id()
            )),
        ));
    }

    // 2. Validation of the job copy.
    let mut command = match harness.validation_command(flavour, &context.snapshot_path) {
        Ok(command) => command,
        Err(_) => {
            return Ok(builder.finish(
                R::ExecutionFailed,
                Some("veraPDF komutu güvenli biçimde kurulamadı."),
            ));
        }
    };
    let output = match run_bounded(
        &mut command,
        request.validation_timeout,
        request.output_limits,
        &context.child_processes,
        &context.cancellation,
    ) {
        Ok(output) => output,
        Err(VerapdfRunError::Cancelled(error)) => return Err(error),
        Err(VerapdfRunError::Timeout) => {
            return Ok(builder.finish(
                R::Timeout,
                Some(&format!(
                    "veraPDF {} sn içinde bitmedi; sonuç yok.",
                    request.validation_timeout.as_secs()
                )),
            ));
        }
        Err(VerapdfRunError::OutputTooLarge) => {
            return Ok(builder.finish(
                R::OutputTooLarge,
                Some("veraPDF raporu boyut sınırını aştı; sonuç yok."),
            ));
        }
        Err(VerapdfRunError::NotFound(_)) => {
            return Ok(builder.finish(R::ToolNotFound, Some("veraPDF başlatılamadı.")));
        }
        Err(VerapdfRunError::Failed(_)) => {
            return Ok(builder.finish(R::ExecutionFailed, Some("veraPDF çalıştırılamadı.")));
        }
    };
    if stderr_has_diagnostics(&output.stderr) {
        builder.report.warnings.push("validator_stderr".to_string());
    }

    match classify_validation(
        output.status.code(),
        &output.stdout,
        request.profile.profile_id(),
    ) {
        VerapdfRunVerdict::Passed(summary) => {
            fill_summary(&mut builder, &summary);
            builder.report.report_digest = Some(sha256_digest(&output.stdout));
            Ok(builder.finish(R::MachineChecksPassed, None))
        }
        VerapdfRunVerdict::Failed(summary) => {
            fill_summary(&mut builder, &summary);
            builder.report.report_digest = Some(sha256_digest(&output.stdout));
            Ok(builder.finish(R::MachineChecksFailed, None))
        }
        VerapdfRunVerdict::Encrypted => Ok(builder.finish(
            R::EncryptedUnsupported,
            Some("veraPDF şifreli belgeyi doğrulamadı."),
        )),
        VerapdfRunVerdict::ProfileMismatch(_) => Ok(builder.finish(
            R::ProfileUnavailable,
            Some("veraPDF raporu istenen profili adlandırmıyor."),
        )),
        VerapdfRunVerdict::Unparseable(_) => Ok(builder.finish(
            R::ReportUnparseable,
            Some("veraPDF raporu okunamadı; sonuç yok."),
        )),
        VerapdfRunVerdict::ExecutionFailed(_) => Ok(builder.finish(
            R::ExecutionFailed,
            Some(&execution_failed_detail(output.status.code())),
        )),
    }
}

fn execution_failed_detail(code: Option<i32>) -> String {
    match code {
        Some(3) => "veraPDF bellek sınırına takıldı; sonuç yok.".to_string(),
        Some(7) => "veraPDF belgeyi ayrıştıramadı; sonuç yok.".to_string(),
        Some(code) => format!("veraPDF {code} çıkış koduyla bitti; sonuç yok."),
        None => "veraPDF bir sinyalle durdu; sonuç yok.".to_string(),
    }
}

/// The JVM announces `JAVA_TOOL_OPTIONS` on stderr; anything beyond that is noted.
fn stderr_has_diagnostics(stderr: &[u8]) -> bool {
    String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .any(|line| !line.is_empty() && !line.starts_with("Picked up JAVA_TOOL_OPTIONS"))
}

fn fill_summary(builder: &mut ReportBuilder, summary: &MrrSummary) {
    let (failed_rules, listed_total) = failed_rules_of(summary);
    let report = &mut builder.report;
    report.profile_name = summary.profile_name.clone();
    report.failed_rule_count = summary.failed_rules;
    report.failed_check_count = summary.failed_checks;
    report.passed_rule_count = summary.passed_rules;
    report.failed_rules_truncated =
        listed_total > failed_rules.len() || summary.failed_rules > failed_rules.len() as u64;
    if report.failed_rules_truncated {
        report.warnings.push("failed_rules_truncated".to_string());
    }
    report.failed_rules = failed_rules;
}

static ACTIVE_CHECKS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// One veraPDF check per session at a time; a second request is refused.
pub struct ActiveCheckGuard(String);

impl ActiveCheckGuard {
    pub fn acquire(session_id: &str) -> Result<Self, DocumentSessionError> {
        let active = ACTIVE_CHECKS.get_or_init(|| Mutex::new(HashSet::new()));
        if active.lock().insert(session_id.to_string()) {
            Ok(Self(session_id.to_string()))
        } else {
            Err(DocumentSessionError::new(
                EXTERNAL_VALIDATION_BUSY,
                "Bu belge için veraPDF doğrulaması zaten çalışıyor.",
            ))
        }
    }
}

impl Drop for ActiveCheckGuard {
    fn drop(&mut self) {
        if let Some(active) = ACTIVE_CHECKS.get() {
            active.lock().remove(&self.0);
        }
    }
}

/// Runs the user's veraPDF on the session snapshot copy (experimental,
/// `pdf_ua_machine_validation`).
#[tauri::command]
pub async fn run_session_verapdf_check(
    job_id: String,
    session_id: String,
    expected_content_generation: u64,
    profile: PdfUaMachineProfile,
    app: tauri::AppHandle,
    store: tauri::State<'_, DocumentSessionStore>,
) -> Result<SessionJobOutcome<ExternalPdfUaValidationReport>, DocumentSessionError> {
    use tauri::Manager;
    let _active = ActiveCheckGuard::acquire(&session_id)?;
    let app_data_dir = app.path().app_data_dir().ok();
    let config_dir = app_data_dir.clone();
    let configured = tauri::async_runtime::spawn_blocking(move || {
        config_dir.and_then(|dir| read_configured_verapdf_path(&dir))
    })
    .await
    .ok()
    .flatten();
    let request = VerapdfCheckRequest::production(profile, configured, app_data_dir);
    store
        .run_snapshot_job(
            &job_id,
            &session_id,
            expected_content_generation,
            move |context| run_verapdf_check(&context, &request),
        )
        .await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::document_session::SessionJobCancellationCheckpoint;
    use crate::external_validation::verapdf::test_reports;
    use std::os::unix::fs::PermissionsExt;
    use tokio_util::sync::CancellationToken;

    const PROBE_OK: &str = "veraPDF supported PDF/A and PDF/UA profiles:\n  2b - PDF/A-2B validation profile\n  ua1 - PDF/UA-1 validation profile\n  ua2 - PDF/UA-2 validation profile\nveraPDF 1.30.4\nBuilt: 2025-09-01\n";

    /// A fake veraPDF: `--list --version` prints `probe.txt` and exits with
    /// `probe_code`; validation records its argv/cwd/env, then runs `body`.
    struct FakeVerapdf {
        dir: tempfile::TempDir,
        job: tempfile::TempDir,
    }

    impl FakeVerapdf {
        fn new(probe: &str, probe_code: i32, body: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let job = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("probe.txt"), probe).unwrap();
            let script = format!(
                "#!/bin/sh\nD=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\nif [ \"$1\" = \"--list\" ]; then cat \"$D/probe.txt\"; printf 'Picked up JAVA_TOOL_OPTIONS: x\\n' >&2; exit {probe_code}; fi\nprintf '%s\\n' \"$@\" > \"$D/args.txt\"\npwd > \"$D/cwd.txt\"\nprintf '%s' \"$JAVA_TOOL_OPTIONS\" > \"$D/jto.txt\"\n{body}\n"
            );
            let path = dir.path().join("verapdf");
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(job.path().join("snapshot.pdf"), b"%PDF-1.7\n%%EOF\n").unwrap();
            Self { dir, job }
        }

        fn with_report(probe: &str, report: &str, code: i32) -> Self {
            let fake = Self::new(probe, 0, &format!("cat \"$D/report.xml\"\nexit {code}"));
            std::fs::write(fake.dir.path().join("report.xml"), report).unwrap();
            fake
        }

        fn program(&self) -> String {
            self.dir
                .path()
                .join("verapdf")
                .to_string_lossy()
                .to_string()
        }

        fn request(&self, profile: PdfUaMachineProfile) -> VerapdfCheckRequest {
            VerapdfCheckRequest {
                profile,
                lookup: VerapdfLookup {
                    configured: Some(self.program()),
                    ..VerapdfLookup::default()
                },
                java_home_tool: None,
                inherited_java_home: None,
                validation_timeout: Duration::from_secs(20),
                output_limits: VERAPDF_VALIDATION_OUTPUT_LIMITS,
            }
        }

        fn context(&self) -> SessionJobContext {
            SessionJobContext::detached(self.job.path().join("snapshot.pdf"), None, "session-a")
        }

        fn validation_ran(&self) -> bool {
            self.dir.path().join("args.txt").exists()
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
        }
    }

    fn check(fake: &FakeVerapdf, profile: PdfUaMachineProfile) -> ExternalPdfUaValidationReport {
        run_verapdf_check(&fake.context(), &fake.request(profile)).unwrap()
    }

    #[test]
    fn passed_report_is_only_machine_checks_passed_with_human_checks_outstanding() {
        let fake = FakeVerapdf::with_report(
            PROBE_OK,
            &test_reports::passed("PDF/UA-1 validation profile"),
            0,
        );
        let report = check(&fake, PdfUaMachineProfile::Ua1);
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::MachineChecksPassed
        );
        assert!(report.human_checks_outstanding);
        assert_eq!(report.validator_version.as_deref(), Some("1.30.4"));
        assert_eq!(report.tool_resolution, ToolResolutionMethod::ConfiguredPath);
        assert_eq!(report.passed_rule_count, 106);
        assert!(report.failed_rules.is_empty());
        assert!(report
            .report_digest
            .as_deref()
            .unwrap()
            .starts_with("sha256:"));
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.session_id, "session-a");

        // Fixed argv, bare file name, job directory as cwd, offline JVM options.
        assert_eq!(
            fake.read("args.txt").lines().collect::<Vec<_>>(),
            vec![
                "--format",
                "mrr",
                "--flavour",
                "ua1",
                "--maxfailuresdisplayed",
                "1",
                "snapshot.pdf"
            ]
        );
        assert_eq!(
            Path::new(fake.read("cwd.txt").trim())
                .canonicalize()
                .unwrap(),
            fake.job.path().canonicalize().unwrap()
        );
        assert!(!fake.read("args.txt").contains('/'));
        assert!(fake.read("jto.txt").contains("-Dhttps.proxyHost=127.0.0.1"));

        // The serialized model carries no conformance wording.
        let json = serde_json::to_string(&report).unwrap().to_ascii_lowercase();
        for word in ["compliant", "conform", "uyumlu", "certified"] {
            assert!(!json.contains(word), "{word}");
        }
    }

    #[test]
    fn failed_report_lists_bounded_sorted_rules_with_exact_counts() {
        let fake = FakeVerapdf::with_report(
            PROBE_OK,
            &test_reports::failed("PDF/UA-1 validation profile", 60),
            1,
        );
        let report = check(&fake, PdfUaMachineProfile::Ua1);
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::MachineChecksFailed
        );
        assert_eq!(report.failed_rule_count, 60);
        assert_eq!(report.failed_rules.len(), MAX_LISTED_FAILED_RULES);
        assert!(report.failed_rules_truncated);
        assert!(report
            .warnings
            .contains(&"failed_rules_truncated".to_string()));
        assert_eq!(report.failed_rules[0].clause.as_deref(), Some("7.1"));
        assert_eq!(report.failed_rules[0].test_number, Some(1));
        assert_eq!(report.failed_rules[3].clause.as_deref(), Some("7.2"));
        assert_eq!(
            report.failed_rules[0].description.as_deref(),
            Some("Rule <0> description")
        );
        assert!(report.human_checks_outstanding);
    }

    #[test]
    fn exit_code_and_report_must_agree() {
        let fake = FakeVerapdf::with_report(
            PROBE_OK,
            &test_reports::passed("PDF/UA-1 validation profile"),
            1,
        );
        assert_eq!(
            check(&fake, PdfUaMachineProfile::Ua1).machine_validation_result,
            ExternalMachineCheckResult::ReportUnparseable
        );
        let garbage = FakeVerapdf::with_report(PROBE_OK, "Validation result: PASSED", 0);
        assert_eq!(
            check(&garbage, PdfUaMachineProfile::Ua1).machine_validation_result,
            ExternalMachineCheckResult::ReportUnparseable
        );
        let wrong_profile = FakeVerapdf::with_report(
            PROBE_OK,
            &test_reports::passed("PDF/A-2B validation profile"),
            0,
        );
        assert_eq!(
            check(&wrong_profile, PdfUaMachineProfile::Ua1).machine_validation_result,
            ExternalMachineCheckResult::ProfileUnavailable
        );
        let crashed = FakeVerapdf::with_report(PROBE_OK, "", 9);
        assert_eq!(
            check(&crashed, PdfUaMachineProfile::Ua1).machine_validation_result,
            ExternalMachineCheckResult::ExecutionFailed
        );
        let encrypted = FakeVerapdf::with_report(PROBE_OK, &test_reports::encrypted(), 8);
        assert_eq!(
            check(&encrypted, PdfUaMachineProfile::Ua1).machine_validation_result,
            ExternalMachineCheckResult::EncryptedUnsupported
        );
    }

    #[test]
    fn old_version_and_missing_profile_never_run_validation() {
        let old = FakeVerapdf::with_report(
            &PROBE_OK.replace("1.30.4", "1.28.2"),
            &test_reports::passed("PDF/UA-1 validation profile"),
            0,
        );
        let report = check(&old, PdfUaMachineProfile::Ua1);
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::VersionUnsupported
        );
        assert_eq!(report.validator_version.as_deref(), Some("1.28.2"));
        assert!(!old.validation_ran());

        let no_ua2 = FakeVerapdf::with_report(
            &PROBE_OK.replace("  ua2 - PDF/UA-2 validation profile\n", ""),
            &test_reports::passed("PDF/UA-2 validation profile"),
            0,
        );
        let report = check(&no_ua2, PdfUaMachineProfile::Ua2);
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::ProfileUnavailable
        );
        assert!(!no_ua2.validation_ran());
    }

    #[test]
    fn java_stub_and_missing_java_home_are_java_unavailable() {
        let stub = FakeVerapdf::new(
            "The operation couldn't be completed. Unable to locate a Java Runtime.\n",
            1,
            "exit 0",
        );
        let report = check(&stub, PdfUaMachineProfile::Ua1);
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::JavaUnavailable
        );
        assert!(!stub.validation_ran());

        // java_home fails: veraPDF is never started at all.
        let fake = FakeVerapdf::with_report(
            PROBE_OK,
            &test_reports::passed("PDF/UA-1 validation profile"),
            0,
        );
        let java_home = fake.dir.path().join("java_home");
        std::fs::write(
            &java_home,
            "#!/bin/sh\necho 'Unable to locate a Java Runtime.' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&java_home, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut request = fake.request(PdfUaMachineProfile::Ua1);
        request.java_home_tool = Some(java_home.clone());
        let report = run_verapdf_check(&fake.context(), &request).unwrap();
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::JavaUnavailable
        );
        assert!(!fake.validation_ran());

        // java_home succeeds: its JAVA_HOME is handed to the launcher.
        let jdk = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(jdk.path().join("bin")).unwrap();
        std::fs::write(jdk.path().join("bin").join("java"), "").unwrap();
        std::fs::write(
            &java_home,
            format!("#!/bin/sh\necho '{}'\n", jdk.path().display()),
        )
        .unwrap();
        let report = run_verapdf_check(&fake.context(), &request).unwrap();
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::MachineChecksPassed
        );
        assert!(fake.validation_ran());
    }

    #[test]
    fn missing_tool_and_password_documents_never_spawn() {
        let fake = FakeVerapdf::with_report(
            PROBE_OK,
            &test_reports::passed("PDF/UA-1 validation profile"),
            0,
        );
        let mut request = fake.request(PdfUaMachineProfile::Ua1);
        request.lookup = VerapdfLookup::default();
        let report = run_verapdf_check(&fake.context(), &request).unwrap();
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::ToolNotFound
        );
        assert_eq!(report.tool_resolution, ToolResolutionMethod::Unresolved);

        let protected = SessionJobContext::detached(
            fake.job.path().join("snapshot.pdf"),
            Some("secret-password".to_string()),
            "session-a",
        );
        let report =
            run_verapdf_check(&protected, &fake.request(PdfUaMachineProfile::Ua1)).unwrap();
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::EncryptedUnsupported
        );
        assert!(!fake.validation_ran());
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("secret-password"));
    }

    #[test]
    fn oversized_report_is_output_too_large() {
        let fake = FakeVerapdf::new(
            PROBE_OK,
            0,
            "head -c 300000 /dev/zero | tr '\\0' 'x'\nexit 0",
        );
        let mut request = fake.request(PdfUaMachineProfile::Ua1);
        request.output_limits = ChildOutputLimits {
            max_stdout_bytes: 64 * 1024,
            max_stderr_bytes: 1024,
        };
        let report = run_verapdf_check(&fake.context(), &request).unwrap();
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::OutputTooLarge
        );
    }

    #[test]
    fn timeout_kills_the_launcher_and_reports_timeout() {
        let fake = FakeVerapdf::new(PROBE_OK, 0, "exec sleep 30");
        let mut request = fake.request(PdfUaMachineProfile::Ua1);
        request.validation_timeout = Duration::from_secs(1);
        let started = Instant::now();
        let report = run_verapdf_check(&fake.context(), &request).unwrap();
        assert_eq!(
            report.machine_validation_result,
            ExternalMachineCheckResult::Timeout
        );
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    fn process_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks for existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn cancellation_kills_the_whole_process_tree() {
        // The launcher starts a grandchild (like a JVM) and waits for it.
        let fake = FakeVerapdf::new(
            PROBE_OK,
            0,
            "sleep 30 &\necho $! > \"$D/grandchild.pid\"\nwait",
        );
        let token = CancellationToken::new();
        let mut context = fake.context();
        context.cancellation = SessionJobCancellationCheckpoint::new(token.clone());
        let pid_file = fake.dir.path().join("grandchild.pid");
        let canceller = {
            let pid_file = pid_file.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(15);
                while !pid_file.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::thread::sleep(Duration::from_millis(100));
                token.cancel();
            })
        };
        let result = run_verapdf_check(&context, &fake.request(PdfUaMachineProfile::Ua1));
        canceller.join().unwrap();
        assert!(matches!(
            result,
            Err(SessionJobOperationError::Cancelled(_))
        ));
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while process_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !process_alive(pid),
            "grandchild {pid} survived cancellation"
        );
        assert_eq!(context.child_processes.active_child_count(), 0);
    }

    #[test]
    fn configured_path_validation_is_strict() {
        let fake = FakeVerapdf::new(PROBE_OK, 0, "exit 0");
        let program = fake.program();
        assert!(validate_configured_verapdf_path(&program, &[]).is_ok());
        assert!(validate_configured_verapdf_path("verapdf", &[]).is_err());
        assert!(validate_configured_verapdf_path("", &[]).is_err());
        assert!(validate_configured_verapdf_path(&format!("{program}\n"), &[]).is_err());
        assert!(
            validate_configured_verapdf_path(&program, &[fake.dir.path().to_path_buf()]).is_err()
        );
        let other = fake.dir.path().join("evil");
        std::fs::copy(fake.dir.path().join("verapdf"), &other).unwrap();
        assert!(validate_configured_verapdf_path(&other.to_string_lossy(), &[]).is_err());
        // A link named verapdf pointing at another program is refused.
        let link_dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&other, link_dir.path().join("verapdf")).unwrap();
        assert!(validate_configured_verapdf_path(
            &link_dir.path().join("verapdf").to_string_lossy(),
            &[]
        )
        .is_err());
        std::fs::set_permissions(
            fake.dir.path().join("verapdf"),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(validate_configured_verapdf_path(&program, &[]).is_err());
        std::fs::set_permissions(
            fake.dir.path().join("verapdf"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(validate_configured_verapdf_path(&program, &[]).is_err());
    }

    #[test]
    fn resolution_prefers_configured_then_path_then_known_dirs() {
        let a = FakeVerapdf::new(PROBE_OK, 0, "exit 0");
        let b = FakeVerapdf::new(PROBE_OK, 0, "exit 0");
        let path_var = std::env::join_paths([a.dir.path()]).unwrap();
        let lookup = VerapdfLookup {
            configured: None,
            path_var: Some(path_var.clone()),
            known_dirs: vec![b.dir.path().to_path_buf()],
            forbidden_roots: Vec::new(),
        };
        assert_eq!(
            resolve_verapdf(&lookup),
            VerapdfLocation::Found {
                program: a.dir.path().join("verapdf"),
                method: ToolResolutionMethod::PathLookup
            }
        );
        let known_only = VerapdfLookup {
            path_var: None,
            ..lookup.clone()
        };
        assert_eq!(
            resolve_verapdf(&known_only),
            VerapdfLocation::Found {
                program: b.dir.path().join("verapdf"),
                method: ToolResolutionMethod::KnownInstallLocation
            }
        );
        // An invalid configured path is reported, not silently replaced.
        let bad_config = VerapdfLookup {
            configured: Some("/nonexistent/verapdf".to_string()),
            ..lookup
        };
        assert!(matches!(
            resolve_verapdf(&bad_config),
            VerapdfLocation::NotFound(_)
        ));
    }

    #[test]
    fn homebrew_launchers_are_recognised() {
        assert!(is_homebrew_verapdf(Path::new(
            "/opt/homebrew/Cellar/verapdf/1.30.4/bin/verapdf"
        )));
        assert!(!is_homebrew_verapdf(Path::new(
            "/opt/tools/verapdf/verapdf"
        )));
    }

    #[test]
    fn configured_path_is_read_from_app_config_without_side_effects() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_configured_verapdf_path(dir.path()), None);
        std::fs::write(
            dir.path().join("app_config.json"),
            r#"{"recentFiles":[],"externalValidation":{"verapdfPath":"/opt/verapdf/verapdf"}}"#,
        )
        .unwrap();
        assert_eq!(
            read_configured_verapdf_path(dir.path()).as_deref(),
            Some("/opt/verapdf/verapdf")
        );
        std::fs::write(dir.path().join("app_config.json"), "{not json").unwrap();
        assert_eq!(read_configured_verapdf_path(dir.path()), None);
        assert!(dir.path().join("app_config.json").exists());
    }

    #[test]
    fn a_second_check_for_the_same_session_is_refused() {
        let first = ActiveCheckGuard::acquire("busy-session").unwrap();
        let second = ActiveCheckGuard::acquire("busy-session");
        assert_eq!(second.err().unwrap().code, EXTERNAL_VALIDATION_BUSY);
        assert!(ActiveCheckGuard::acquire("other-session").is_ok());
        drop(first);
        assert!(ActiveCheckGuard::acquire("busy-session").is_ok());
    }
}
