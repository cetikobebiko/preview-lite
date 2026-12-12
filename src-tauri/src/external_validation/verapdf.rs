//! VeraPDF-specific external validation harness.
//!
//! Provides bounded invocation, structured output parsing, and tool identity tracking
//! for VeraPDF. Does not download or install VeraPDF; requires local availability.
//!
//! The command line, report schema and exit codes follow the veraPDF sources
//! (`veraPDF-apps` `VeraCliArgParser`, `CliConstants.ExitCodes`, `VeraPdfCli`;
//! `veraPDF-library` `MrrHandler` and the `processor.reports` JAXB types):
//!
//! - a built-in profile is chosen with `--flavour <id>` (`ua1`, `ua2`, `2b`…);
//!   `--profile` loads a profile *file* and is never used here;
//! - `--format mrr` writes the machine readable report
//!   `report/jobs/job/validationReport[@isCompliant,@profileName,@jobEndStatus]/details/rule`;
//! - exit code 0 means every file conforms, 1 that a file was validated and does not
//!   conform, 8 that a file is encrypted; anything else is an execution failure;
//! - the only network access of the CLI is the update check behind
//!   `--version --verbose`, which is never passed.
//!
//! Every argument comes from a fixed allowlist. The input PDF is passed by bare file
//! name with the working directory set to its folder, so no user-controlled path
//! character reaches the command line (this also keeps a Windows `verapdf.bat` from
//! re-expanding a path).

use crate::document_session::{
    ChildOutputLimits, SessionJobCancellationCheckpoint, SessionJobChildProcessOwner,
    SessionJobOperationError, CHILD_OUTPUT_TOO_LARGE_CODE, CHILD_PROGRAM_NOT_FOUND_CODE,
    CHILD_TIMEOUT_CODE,
};
use crate::external_validation::types::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// Validates input PDF path for existence, regular file, canonicalization, and injection safety.
pub fn validate_input_pdf_path(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Err(ExternalValidationError::PathSafetyViolation(format!(
            "Input PDF does not exist: {}",
            path.display()
        )));
    }
    if !path.is_file() {
        return Err(ExternalValidationError::PathSafetyViolation(format!(
            "Input PDF is not a regular file: {}",
            path.display()
        )));
    }
    let canonical = path.canonicalize().map_err(|e| {
        ExternalValidationError::PathSafetyViolation(format!(
            "Failed to canonicalize path {}: {}",
            path.display(),
            e
        ))
    })?;

    let path_str = canonical.to_string_lossy();
    if path_str.contains('\0') || path_str.contains('\n') || path_str.contains('\r') {
        return Err(ExternalValidationError::CommandInjectionBlocked);
    }

    Ok(canonical)
}

/// Checks the bare file name handed to veraPDF: `[A-Za-z0-9._-]`, ending in `.pdf`,
/// not starting with `-` or `.`. Nothing else ever reaches the command line.
pub fn validate_input_file_name(name: &str) -> Result<&str> {
    let well_formed = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(['-', '.'])
        && name.to_ascii_lowercase().ends_with(".pdf")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if well_formed {
        Ok(name)
    } else {
        Err(ExternalValidationError::CommandInjectionBlocked)
    }
}

/// VeraPDF profile identifiers (mapped from design documents).
pub mod profiles {
    pub const PDF_A_1B: &str = "PDF/A-1b";
    pub const PDF_A_2B: &str = "PDF/A-2b";
    pub const PDF_A_2U: &str = "PDF/A-2u";
    pub const PDF_A_3B: &str = "PDF/A-3b";
    pub const PDF_A_3U: &str = "PDF/A-3u";
    pub const PDF_UA_1: &str = "PDF/UA-1";
    pub const PDF_UA_2: &str = "PDF/UA-2";
    pub const PDF_X_1A_2001: &str = "PDF/X-1a:2001";
    pub const PDF_X_4: &str = "PDF/X-4";
    pub const PDF_X_4P: &str = "PDF/X-4p";
    pub const PDF_X_5N: &str = "PDF/X-5n";
    pub const PDF_X_5G: &str = "PDF/X-5g";
    pub const PDF_X_6: &str = "PDF/X-6";
    pub const PDF_X_6P: &str = "PDF/X-6p";
    pub const PDF_X_6N: &str = "PDF/X-6n";
}

/// veraPDF `--flavour` identifier of a profile. `None`: veraPDF has no built-in
/// flavour for it here (PDF/X is out of scope), which is `PROFILE_UNAVAILABLE`.
pub fn flavour_id_for_profile(profile: &str) -> Option<&'static str> {
    match profile {
        profiles::PDF_A_1B => Some("1b"),
        profiles::PDF_A_2B => Some("2b"),
        profiles::PDF_A_2U => Some("2u"),
        profiles::PDF_A_3B => Some("3b"),
        profiles::PDF_A_3U => Some("3u"),
        profiles::PDF_UA_1 => Some("ua1"),
        profiles::PDF_UA_2 => Some("ua2"),
        _ => None,
    }
}

/// The report's `profileName` must name the requested profile ("PDF/UA-1 validation
/// profile"), so a validator that silently fell back to another profile never passes.
fn profile_name_matches(profile: &str, profile_name: &str) -> bool {
    profile_name
        .to_ascii_lowercase()
        .contains(&profile.to_ascii_lowercase())
}

/// Minimum supported VeraPDF version (from pades-architecture-design.md).
pub const MIN_VERAPDF_VERSION: &str = "1.30.2";

/// Launcher file name of a veraPDF installation (installer and Homebrew).
#[cfg(windows)]
pub const VERAPDF_PROGRAM_NAME: &str = "verapdf.bat";
#[cfg(not(windows))]
pub const VERAPDF_PROGRAM_NAME: &str = "verapdf";

/// JVM options appended to every invocation. Any HTTP(S) connection the JVM might
/// open goes to a closed local port; veraPDF itself is never asked to go online.
pub const NETWORK_ISOLATION_JVM_ARGS: &[&str] = &[
    "-Djava.net.useSystemProxies=false",
    "-Dhttp.proxyHost=127.0.0.1",
    "-Dhttp.proxyPort=9",
    "-Dhttps.proxyHost=127.0.0.1",
    "-Dhttps.proxyPort=9",
];

/// Inherited variables that would inject JVM options or class path entries into the
/// launcher; `JAVA_TOOL_OPTIONS` is replaced by ours.
pub const SCRUBBED_JAVA_ENV: &[&str] = &[
    "_JAVA_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "JAVA_OPTS",
    "CLASSPATH",
    "CLASSPATH_PREFIX",
];

/// Output limits of the `--list --version` probe.
pub const PROBE_OUTPUT_LIMITS: ChildOutputLimits = ChildOutputLimits {
    max_stdout_bytes: 64 * 1024,
    max_stderr_bytes: 16 * 1024,
};

/// Timeout of the `--list --version` probe (JVM start-up included).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// Failed checks listed per rule; the `failedChecks` count stays exact.
const MAX_FAILURES_DISPLAYED: &str = "1";

/// VeraPDF CLI invocation builder and parser.
pub struct VerapdfHarness {
    config: VerapdfConfig,
    resolution_method: ToolResolutionMethod,
    java_home: Option<PathBuf>,
}

/// Configuration for VeraPDF invocation.
#[derive(Debug, Clone)]
pub struct VerapdfConfig {
    /// Explicit path to verapdf executable (or "verapdf" for PATH lookup).
    pub executable: String,
    /// Additional JVM arguments (if using JAR).
    pub jvm_args: Vec<String>,
    /// Whether to use XML output format (machine-readable).
    pub use_xml_output: bool,
    /// Timeout in seconds.
    pub timeout_secs: u64,
    /// Maximum output capture size in bytes.
    pub max_output_bytes: usize,
}

impl Default for VerapdfConfig {
    fn default() -> Self {
        Self {
            executable: "verapdf".to_string(),
            jvm_args: vec!["-Xmx1g".to_string()],
            use_xml_output: true,
            timeout_secs: 300,
            max_output_bytes: 10_485_760, // 10 MB
        }
    }
}

/// Parsed VeraPDF tool identity.
#[derive(Debug, Clone)]
pub struct VerapdfIdentity {
    pub version: String,
    pub profile_version: Option<String>,
    pub invocation_class: String,
    pub resolution_method: ToolResolutionMethod,
    /// Built-in `--flavour` identifiers listed by `--list` (lower case).
    pub flavours: Vec<String>,
}

/// Successful `--list --version` probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerapdfProbe {
    pub version: String,
    pub flavours: Vec<String>,
}

/// Why the `--list --version` probe did not identify veraPDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerapdfProbeFailure {
    /// The launcher could not find a Java runtime.
    JavaUnavailable(String),
    /// The launcher ran but printed no veraPDF version.
    Unparseable(String),
    /// Non-zero exit for another reason.
    Failed(String),
}

/// Failure of a bounded veraPDF process run.
#[derive(Debug)]
pub enum VerapdfRunError {
    NotFound(String),
    Timeout,
    OutputTooLarge,
    /// The job was cancelled; carries the session job error unchanged.
    Cancelled(SessionJobOperationError),
    Failed(String),
}

/// Counters and findings of one MRR `validationReport`.
#[derive(Debug, Clone)]
pub struct MrrSummary {
    pub result: MachineValidationResult,
    pub profile_name: Option<String>,
    pub is_compliant: bool,
    pub passed_rules: u64,
    pub failed_rules: u64,
    pub passed_checks: u64,
    pub failed_checks: u64,
}

/// A parsed MRR document (one job).
#[derive(Debug, Clone)]
pub struct MrrDocument {
    pub summary: Option<MrrSummary>,
    pub job_end_status: Option<String>,
    pub encrypted: bool,
    pub failed_to_parse: bool,
    pub out_of_memory: bool,
    pub vera_exception: bool,
    pub failed_tasks: Vec<String>,
}

/// Verdict of one validation run, from the exit code and the report together.
#[derive(Debug, Clone)]
pub enum VerapdfRunVerdict {
    Passed(MrrSummary),
    Failed(MrrSummary),
    Encrypted,
    /// The report names a different profile than requested.
    ProfileMismatch(String),
    Unparseable(String),
    ExecutionFailed(String),
}

impl VerapdfRunVerdict {
    /// Bounded availability state for evidence records. Only a consistent passed
    /// report is `Pass`.
    pub fn availability(&self) -> ToolAvailability {
        match self {
            Self::Passed(_) => ToolAvailability::Pass,
            Self::Failed(_) => ToolAvailability::Fail,
            Self::ProfileMismatch(_) => ToolAvailability::ProfileUnavailable,
            Self::Encrypted | Self::Unparseable(_) | Self::ExecutionFailed(_) => {
                ToolAvailability::ExecutionFailed
            }
        }
    }
}

// --- MRR schema (subset) -------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct MrrReportXml {
    #[serde(rename = "jobs")]
    jobs: Option<MrrJobsXml>,
    #[serde(rename = "batchSummary")]
    batch_summary: Option<MrrBatchSummaryXml>,
}

#[derive(Debug, serde::Deserialize)]
struct MrrJobsXml {
    #[serde(rename = "job", default)]
    job: Vec<MrrJobXml>,
}

#[derive(Debug, serde::Deserialize)]
struct MrrJobXml {
    #[serde(rename = "validationReport")]
    validation_report: Option<MrrValidationReportXml>,
    #[serde(rename = "taskException", default)]
    task_exception: Vec<MrrTaskExceptionXml>,
}

#[derive(Debug, serde::Deserialize)]
struct MrrValidationReportXml {
    #[serde(rename = "@jobEndStatus")]
    job_end_status: Option<String>,
    #[serde(rename = "@profileName")]
    profile_name: Option<String>,
    #[serde(rename = "@isCompliant")]
    is_compliant: Option<String>,
    #[serde(rename = "details")]
    details: Option<MrrDetailsXml>,
}

#[derive(Debug, serde::Deserialize)]
struct MrrDetailsXml {
    #[serde(rename = "@passedRules")]
    passed_rules: Option<u64>,
    #[serde(rename = "@failedRules")]
    failed_rules: Option<u64>,
    #[serde(rename = "@passedChecks")]
    passed_checks: Option<u64>,
    #[serde(rename = "@failedChecks")]
    failed_checks: Option<u64>,
    #[serde(rename = "rule", default)]
    rule: Vec<MrrRuleXml>,
}

#[derive(Debug, serde::Deserialize)]
struct MrrRuleXml {
    #[serde(rename = "@specification")]
    specification: Option<String>,
    #[serde(rename = "@clause")]
    clause: Option<String>,
    #[serde(rename = "@testNumber")]
    test_number: Option<u32>,
    #[serde(rename = "@status")]
    status: Option<String>,
    #[serde(rename = "@failedChecks")]
    failed_checks: Option<u64>,
    #[serde(rename = "description")]
    description: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct MrrTaskExceptionXml {
    #[serde(rename = "@type")]
    task_type: Option<String>,
    #[serde(rename = "@isSuccess")]
    is_success: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct MrrBatchSummaryXml {
    #[serde(rename = "@failedToParse")]
    failed_to_parse: Option<u64>,
    #[serde(rename = "@encrypted")]
    encrypted: Option<u64>,
    #[serde(rename = "@outOfMemory")]
    out_of_memory: Option<u64>,
    #[serde(rename = "@veraExceptions")]
    vera_exceptions: Option<u64>,
}

fn parse_bool_attribute(value: Option<&str>) -> Option<bool> {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("true") => Some(true),
        Some(v) if v.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// Root element name of an XML document (after the declaration and comments).
fn xml_root_name(xml: &str) -> Option<&str> {
    let mut rest = xml.trim_start_matches('\u{feff}').trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("<?") {
            rest = after.split_once("?>")?.1.trim_start();
        } else if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.split_once("-->")?.1.trim_start();
        } else {
            break;
        }
    }
    let name = rest.strip_prefix('<')?;
    let end = name
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(name.len());
    Some(&name[..end])
}

fn bounded_text(value: Option<String>, max_chars: usize) -> Option<String> {
    value.map(|text| {
        let cleaned = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>();
        let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        if trimmed.chars().count() > max_chars {
            let mut cut = trimmed.chars().take(max_chars).collect::<String>();
            cut.push('…');
            cut
        } else {
            trimmed
        }
    })
}

/// Parses a veraPDF machine readable report (`--format mrr`) holding one job.
pub fn parse_mrr_report(xml: &str) -> Result<MrrDocument> {
    let trimmed = xml.trim();
    if trimmed.is_empty() {
        return Err(ExternalValidationError::ResultUnparseable(
            "Empty XML report".to_string(),
        ));
    }
    if xml_root_name(trimmed) != Some("report") {
        return Err(ExternalValidationError::ResultUnparseable(
            "Report root element is not <report>".to_string(),
        ));
    }
    let report: MrrReportXml = quick_xml::de::from_str(trimmed).map_err(|e| {
        ExternalValidationError::ResultUnparseable(format!("XML parse error: {}", e))
    })?;
    let mut jobs = report.jobs.map(|jobs| jobs.job).unwrap_or_default();
    if jobs.len() != 1 {
        return Err(ExternalValidationError::ResultUnparseable(format!(
            "Expected exactly one job, found {}",
            jobs.len()
        )));
    }
    let job = jobs.remove(0);
    let batch = report.batch_summary;
    let counter = |pick: fn(&MrrBatchSummaryXml) -> Option<u64>| {
        batch.as_ref().and_then(pick).unwrap_or(0) > 0
    };
    let failed_tasks = job
        .task_exception
        .iter()
        .filter(|task| parse_bool_attribute(task.is_success.as_deref()) != Some(true))
        .map(|task| {
            task.task_type
                .clone()
                .unwrap_or_else(|| "UNKNOWN".to_string())
        })
        .collect::<Vec<_>>();

    let mut job_end_status = None;
    let summary = match job.validation_report {
        None => None,
        Some(report) => {
            job_end_status = report.job_end_status.clone();
            let is_compliant =
                parse_bool_attribute(report.is_compliant.as_deref()).ok_or_else(|| {
                    ExternalValidationError::ResultUnparseable(
                        "validationReport has no isCompliant".to_string(),
                    )
                })?;
            let details = report.details.ok_or_else(|| {
                ExternalValidationError::ResultUnparseable(
                    "validationReport has no details".to_string(),
                )
            })?;
            let failed_rules = details.failed_rules.ok_or_else(|| {
                ExternalValidationError::ResultUnparseable("details has no failedRules".to_string())
            })?;
            let mut rules = Vec::with_capacity(details.rule.len());
            for rule in details.rule {
                let status = match rule
                    .status
                    .as_deref()
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("passed") => RuleFindingStatus::Pass,
                    Some("failed") => RuleFindingStatus::Fail,
                    Some("warning") => RuleFindingStatus::Warning,
                    Some("notapplicable") => RuleFindingStatus::NotApplicable,
                    _ => RuleFindingStatus::NotChecked,
                };
                let clause = bounded_text(rule.clause, 40);
                let rule_id = match (&clause, rule.test_number) {
                    (Some(clause), Some(test)) => format!("{clause}-{test}"),
                    (Some(clause), None) => clause.clone(),
                    _ => String::new(),
                };
                rules.push(ValidationRuleFinding {
                    rule_id,
                    spec_reference: bounded_text(rule.specification, 120),
                    status,
                    message: bounded_text(rule.description, 500),
                    clause,
                    test_number: rule.test_number,
                    failed_checks: rule.failed_checks,
                });
            }
            let any_failed_rule = rules
                .iter()
                .any(|rule| rule.status == RuleFindingStatus::Fail);
            let overall_status = match (is_compliant, failed_rules, any_failed_rule) {
                (true, 0, false) => ValidatorVerdict::Pass,
                (false, n, _) if n > 0 => ValidatorVerdict::Fail,
                _ => ValidatorVerdict::Unparseable,
            };
            let profile_name = bounded_text(report.profile_name, 200);
            let mut metadata = BTreeMap::new();
            if let Some(name) = &profile_name {
                metadata.insert(
                    "profile_name".to_string(),
                    serde_json::Value::String(name.clone()),
                );
            }
            if let Some(status) = &job_end_status {
                metadata.insert(
                    "job_end_status".to_string(),
                    serde_json::Value::String(status.clone()),
                );
            }
            Some(MrrSummary {
                result: MachineValidationResult {
                    overall_status,
                    rules,
                    report_digest: None,
                    metadata,
                },
                profile_name,
                is_compliant,
                passed_rules: details.passed_rules.unwrap_or(0),
                failed_rules,
                passed_checks: details.passed_checks.unwrap_or(0),
                failed_checks: details.failed_checks.unwrap_or(0),
            })
        }
    };

    Ok(MrrDocument {
        summary,
        job_end_status,
        encrypted: counter(|b| b.encrypted),
        failed_to_parse: counter(|b| b.failed_to_parse),
        out_of_memory: counter(|b| b.out_of_memory),
        vera_exception: counter(|b| b.vera_exceptions),
        failed_tasks,
    })
}

/// Classifies a finished validation run. A verdict needs the exit code and the
/// report to agree: exit 0 with a compliant report is `Passed`, exit 1 with a
/// non-compliant one `Failed`; every disagreement is `Unparseable`.
pub fn classify_validation(
    exit_code: Option<i32>,
    stdout: &[u8],
    profile: &str,
) -> VerapdfRunVerdict {
    let text = String::from_utf8_lossy(stdout);
    let parsed = parse_mrr_report(&text);
    match exit_code {
        Some(8) => return VerapdfRunVerdict::Encrypted,
        Some(3) => {
            return VerapdfRunVerdict::ExecutionFailed(
                "veraPDF ran out of Java heap memory (exit 3)".to_string(),
            )
        }
        Some(7) => {
            return VerapdfRunVerdict::ExecutionFailed(
                "veraPDF could not parse the document (exit 7)".to_string(),
            )
        }
        Some(0) | Some(1) => {}
        Some(code) => {
            return VerapdfRunVerdict::ExecutionFailed(format!("veraPDF exited with code {code}"))
        }
        None => {
            return VerapdfRunVerdict::ExecutionFailed(
                "veraPDF was terminated by a signal".to_string(),
            )
        }
    }
    let document = match parsed {
        Ok(document) => document,
        Err(error) => return VerapdfRunVerdict::Unparseable(error.to_string()),
    };
    if document.encrypted {
        return VerapdfRunVerdict::Encrypted;
    }
    if document.out_of_memory || document.failed_to_parse || document.vera_exception {
        return VerapdfRunVerdict::ExecutionFailed(
            "veraPDF reported a parse, memory or processing failure".to_string(),
        );
    }
    if !document.failed_tasks.is_empty() {
        return VerapdfRunVerdict::ExecutionFailed(format!(
            "veraPDF task failed: {}",
            document.failed_tasks.join(", ")
        ));
    }
    if let Some(status) = &document.job_end_status {
        if !status.eq_ignore_ascii_case("normal") {
            return VerapdfRunVerdict::ExecutionFailed(format!(
                "veraPDF job ended with status {status}"
            ));
        }
    }
    let Some(summary) = document.summary else {
        return VerapdfRunVerdict::Unparseable("Report has no validationReport".to_string());
    };
    match summary.profile_name.as_deref() {
        Some(name) if profile_name_matches(profile, name) => {}
        Some(name) => {
            return VerapdfRunVerdict::ProfileMismatch(format!(
                "Report profile '{name}' is not {profile}"
            ))
        }
        None => {
            return VerapdfRunVerdict::Unparseable("Report names no profile".to_string());
        }
    }
    match (exit_code, summary.result.overall_status) {
        (Some(0), ValidatorVerdict::Pass) => VerapdfRunVerdict::Passed(summary),
        (Some(1), ValidatorVerdict::Fail) => VerapdfRunVerdict::Failed(summary),
        (code, verdict) => VerapdfRunVerdict::Unparseable(format!(
            "Exit code {code:?} contradicts report verdict {verdict:?}"
        )),
    }
}

/// Markers of a launcher that found no Java runtime (veraPDF `verapdf.sh`, the
/// macOS `/usr/bin/java` stub, POSIX shells).
const JAVA_MISSING_MARKERS: &[&str] = &[
    "JAVA_HOME is not defined correctly",
    "Unable to locate a Java Runtime",
    "No Java runtime present",
    "java: not found",
    "java: command not found",
];

/// Parses `--list --version` output: the `veraPDF <version>` line and the
/// `  <id> - <profile name>` flavour lines.
pub fn parse_probe_output(stdout: &str) -> Option<VerapdfProbe> {
    let mut version = None;
    let mut flavours = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("veraPDF ") {
            let candidate = rest.trim();
            let version_like = !candidate.is_empty()
                && candidate.len() <= 40
                && candidate.starts_with(|c: char| c.is_ascii_digit())
                && candidate
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'));
            if version_like && version.is_none() {
                version = Some(candidate.to_string());
            }
            continue;
        }
        if line.starts_with(char::is_whitespace) {
            if let Some((id, _name)) = trimmed.split_once(" - ") {
                let id = id.trim();
                if !id.is_empty()
                    && id.len() <= 16
                    && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    flavours.push(id.to_ascii_lowercase());
                }
            }
        }
    }
    version.map(|version| VerapdfProbe { version, flavours })
}

/// Classifies a finished `--list --version` probe.
pub fn classify_probe(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
) -> std::result::Result<VerapdfProbe, VerapdfProbeFailure> {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    if JAVA_MISSING_MARKERS
        .iter()
        .any(|marker| out.contains(marker) || err.contains(marker))
    {
        return Err(VerapdfProbeFailure::JavaUnavailable(
            "The veraPDF launcher found no Java runtime".to_string(),
        ));
    }
    // cmd.exe: "'java' is not recognized as an internal or external command".
    if cfg!(windows) && exit_code == Some(9009) {
        return Err(VerapdfProbeFailure::JavaUnavailable(
            "The veraPDF launcher could not start java".to_string(),
        ));
    }
    match exit_code {
        Some(0) => {}
        Some(code) => {
            return Err(VerapdfProbeFailure::Failed(format!(
                "veraPDF --version exited with code {code}"
            )))
        }
        None => {
            return Err(VerapdfProbeFailure::Failed(
                "veraPDF --version was terminated by a signal".to_string(),
            ))
        }
    }
    parse_probe_output(&out).ok_or_else(|| {
        VerapdfProbeFailure::Unparseable("veraPDF printed no version line".to_string())
    })
}

/// Maps a session child-runner error to a veraPDF run error.
pub fn run_error_from_session(error: SessionJobOperationError) -> VerapdfRunError {
    match error {
        SessionJobOperationError::Cancelled(_) => VerapdfRunError::Cancelled(error),
        SessionJobOperationError::Failed(failure) => match failure.code.as_str() {
            CHILD_TIMEOUT_CODE => VerapdfRunError::Timeout,
            CHILD_OUTPUT_TOO_LARGE_CODE => VerapdfRunError::OutputTooLarge,
            CHILD_PROGRAM_NOT_FOUND_CODE => VerapdfRunError::NotFound(failure.message),
            _ => VerapdfRunError::Failed(failure.message),
        },
    }
}

/// Runs a veraPDF command bounded in time and output; on cancel, timeout or
/// overflow the launcher's whole process tree is killed.
pub fn run_bounded(
    command: &mut Command,
    timeout: Duration,
    limits: ChildOutputLimits,
    children: &SessionJobChildProcessOwner,
    cancellation: &SessionJobCancellationCheckpoint,
) -> std::result::Result<Output, VerapdfRunError> {
    children
        .run_process_tree_with_bounded_output_timeout(command, timeout, cancellation, limits)
        .map_err(run_error_from_session)
}

impl VerapdfHarness {
    /// Create a new VeraPDF harness with default configuration.
    pub fn new() -> Self {
        Self::with_config(VerapdfConfig::default())
    }

    /// Create a new VeraPDF harness with custom configuration.
    pub fn with_config(config: VerapdfConfig) -> Self {
        Self {
            config,
            resolution_method: ToolResolutionMethod::PathLookup,
            java_home: None,
        }
    }

    /// Records how the executable was located (evidence only).
    pub fn with_resolution(mut self, method: ToolResolutionMethod) -> Self {
        self.resolution_method = method;
        self
    }

    /// Hands the launcher an explicit `JAVA_HOME` (macOS: from `/usr/libexec/java_home`,
    /// so the `/usr/bin/java` stub is never reached).
    pub fn with_java_home(mut self, java_home: Option<PathBuf>) -> Self {
        self.java_home = java_home;
        self
    }

    pub fn config(&self) -> &VerapdfConfig {
        &self.config
    }

    pub fn resolution_method(&self) -> ToolResolutionMethod {
        self.resolution_method.clone()
    }

    /// Base command: allowlisted environment, closed stdin, no console window.
    fn base_command(&self) -> Command {
        let mut command = Command::new(&self.config.executable);
        for variable in SCRUBBED_JAVA_ENV {
            command.env_remove(variable);
        }
        let mut jvm_args = self.config.jvm_args.clone();
        jvm_args.extend(NETWORK_ISOLATION_JVM_ARGS.iter().map(|arg| arg.to_string()));
        match Self::build_java_tool_options(None, &jvm_args) {
            Some(options) => command.env("JAVA_TOOL_OPTIONS", options),
            None => command.env_remove("JAVA_TOOL_OPTIONS"),
        };
        if let Some(java_home) = &self.java_home {
            command.env("JAVA_HOME", java_home);
        }
        command.stdin(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }

    /// `verapdf --list --version`: one JVM start prints the built-in flavours and the
    /// version. Never `--verbose`, which would contact the update service.
    pub fn probe_command(&self) -> Command {
        let mut command = self.base_command();
        command.args(["--list", "--version"]);
        command
    }

    /// Validation command for `input` against built-in flavour `flavour_id`. The
    /// working directory is the input's folder; only its file name is an argument.
    pub fn validation_command(&self, flavour_id: &str, input: &Path) -> Result<Command> {
        if !flavour_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
            || flavour_id.is_empty()
        {
            return Err(ExternalValidationError::CommandInjectionBlocked);
        }
        let file_name = input
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(ExternalValidationError::CommandInjectionBlocked)?;
        let file_name = validate_input_file_name(file_name)?;
        let directory = input
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(|| {
                ExternalValidationError::PathSafetyViolation(
                    "Input PDF has no parent directory".to_string(),
                )
            })?;
        let mut command = self.base_command();
        command.current_dir(directory);
        command.arg("--format");
        command.arg(if self.config.use_xml_output {
            "mrr"
        } else {
            "text"
        });
        command.args([
            "--flavour",
            flavour_id,
            "--maxfailuresdisplayed",
            MAX_FAILURES_DISPLAYED,
            file_name,
        ]);
        Ok(command)
    }

    /// Detect VeraPDF tool identity (version, built-in flavours).
    pub fn detect_identity(&self) -> Result<VerapdfIdentity> {
        let children = SessionJobChildProcessOwner::default();
        let cancellation =
            SessionJobCancellationCheckpoint::new(tokio_util::sync::CancellationToken::new());
        let output = run_bounded(
            &mut self.probe_command(),
            PROBE_TIMEOUT,
            PROBE_OUTPUT_LIMITS,
            &children,
            &cancellation,
        )
        .map_err(|error| match error {
            VerapdfRunError::NotFound(message) => ExternalValidationError::ToolUnavailable(message),
            VerapdfRunError::Timeout => ExternalValidationError::Timeout(PROBE_TIMEOUT.as_secs()),
            VerapdfRunError::OutputTooLarge => {
                ExternalValidationError::OutputTooLarge(PROBE_OUTPUT_LIMITS.max_stdout_bytes)
            }
            VerapdfRunError::Cancelled(_) => {
                ExternalValidationError::ExecutionFailed("Probe cancelled".to_string())
            }
            VerapdfRunError::Failed(message) => ExternalValidationError::ExecutionFailed(message),
        })?;
        let probe = classify_probe(output.status.code(), &output.stdout, &output.stderr).map_err(
            |failure| match failure {
                VerapdfProbeFailure::JavaUnavailable(message) => {
                    ExternalValidationError::ToolUnavailable(message)
                }
                VerapdfProbeFailure::Unparseable(message) => {
                    ExternalValidationError::ResultUnparseable(message)
                }
                VerapdfProbeFailure::Failed(message) => {
                    ExternalValidationError::ExecutionFailed(message)
                }
            },
        )?;
        Ok(VerapdfIdentity {
            version: probe.version,
            profile_version: None,
            invocation_class: self.invocation_class(),
            resolution_method: self.resolution_method.clone(),
            flavours: probe.flavours,
        })
    }

    /// Validate a PDF file against a profile.
    pub fn validate(&self, pdf_path: &Path, profile: &str) -> Result<ValidationOutcome> {
        let validator_id = ValidatorId(format!("verapdf-{}", profile.replace(['/', ':'], "-")));
        let profile_id = ProfileId(profile.to_string());
        let start = Instant::now();
        let outcome = |status: ToolAvailability,
                       tool_identity: Option<ToolIdentity>,
                       machine_result: Option<MachineValidationResult>,
                       stdout: Option<String>,
                       stderr: Option<String>,
                       error: Option<String>| ValidationOutcome {
            validator_id: validator_id.clone(),
            tool_identity,
            status,
            profile: profile_id.clone(),
            machine_result,
            stdout_truncated: stdout,
            stderr_truncated: stderr,
            duration_ms: start.elapsed().as_millis() as u64,
            error,
            is_mock: false,
        };

        // 1. Enforce strict input path safety
        let canonical_pdf_path = match validate_input_pdf_path(pdf_path) {
            Ok(path) => path,
            Err(e) => {
                return Ok(outcome(
                    ToolAvailability::ExecutionFailed,
                    None,
                    None,
                    None,
                    Some(e.to_string()),
                    Some(e.to_string()),
                ));
            }
        };

        // 2. Check tool availability (fail-closed offline status)
        let identity = match self.detect_identity() {
            Ok(identity) => identity,
            Err(e) => {
                return Ok(outcome(
                    ToolAvailability::ToolUnavailableOffline,
                    None,
                    None,
                    None,
                    Some(e.to_string()),
                    Some(e.to_string()),
                ));
            }
        };
        let tool_identity = Some(ToolIdentity {
            name: "verapdf".to_string(),
            version: identity.version.clone(),
            profile_version: identity.profile_version.clone(),
            invocation_class: identity.invocation_class.clone(),
            resolution_method: identity.resolution_method.clone(),
        });

        // 3. Check version compatibility
        if !Self::version_satisfies(&identity.version, MIN_VERAPDF_VERSION) {
            let message = format!(
                "VeraPDF version {} < minimum {}",
                identity.version, MIN_VERAPDF_VERSION
            );
            return Ok(outcome(
                ToolAvailability::VersionUnsupported,
                tool_identity,
                None,
                None,
                Some(message.clone()),
                Some(message),
            ));
        }

        // 4. Check the built-in profile
        let flavour = match flavour_id_for_profile(profile) {
            Some(flavour) if identity.flavours.iter().any(|known| known == flavour) => flavour,
            _ => {
                let message = format!("VeraPDF offers no built-in profile for {profile}");
                return Ok(outcome(
                    ToolAvailability::ProfileUnavailable,
                    tool_identity,
                    None,
                    None,
                    Some(message.clone()),
                    Some(message),
                ));
            }
        };

        // 5. Run, bounded in time and output
        let mut command = match self.validation_command(flavour, &canonical_pdf_path) {
            Ok(command) => command,
            Err(e) => {
                return Ok(outcome(
                    ToolAvailability::ExecutionFailed,
                    tool_identity,
                    None,
                    None,
                    Some(e.to_string()),
                    Some(e.to_string()),
                ));
            }
        };
        let children = SessionJobChildProcessOwner::default();
        let cancellation =
            SessionJobCancellationCheckpoint::new(tokio_util::sync::CancellationToken::new());
        let limits = ChildOutputLimits {
            max_stdout_bytes: self.config.max_output_bytes,
            max_stderr_bytes: self.config.max_output_bytes.min(64 * 1024),
        };
        let output = match run_bounded(
            &mut command,
            Duration::from_secs(self.config.timeout_secs),
            limits,
            &children,
            &cancellation,
        ) {
            Ok(output) => output,
            Err(error) => {
                let (status, message) = match error {
                    VerapdfRunError::Timeout => (
                        ToolAvailability::Timeout,
                        format!("VeraPDF timed out after {} s", self.config.timeout_secs),
                    ),
                    VerapdfRunError::NotFound(message) => {
                        (ToolAvailability::ToolUnavailableOffline, message)
                    }
                    VerapdfRunError::OutputTooLarge => (
                        ToolAvailability::ExecutionFailed,
                        format!(
                            "VeraPDF report exceeds {} bytes",
                            self.config.max_output_bytes
                        ),
                    ),
                    VerapdfRunError::Cancelled(_) => (
                        ToolAvailability::ExecutionFailed,
                        "VeraPDF run cancelled".to_string(),
                    ),
                    VerapdfRunError::Failed(message) => {
                        (ToolAvailability::ExecutionFailed, message)
                    }
                };
                return Ok(outcome(
                    status,
                    tool_identity,
                    None,
                    None,
                    Some(message.clone()),
                    Some(message),
                ));
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        let stdout_truncated = Some(Self::truncate_output(&stdout, self.config.max_output_bytes));
        let stderr_truncated = Some(Self::truncate_output(&stderr, self.config.max_output_bytes));

        if !self.config.use_xml_output {
            let verdict = Self::parse_text_report(&stdout)
                .map(|result| result.overall_status)
                .unwrap_or(ValidatorVerdict::Unparseable);
            let status = match (output.status.code(), verdict) {
                (Some(0), ValidatorVerdict::Pass) => ToolAvailability::Pass,
                (Some(1), ValidatorVerdict::Fail) => ToolAvailability::Fail,
                _ => ToolAvailability::ExecutionFailed,
            };
            let error = (!status.is_pass() && status != ToolAvailability::Fail)
                .then(|| format!("VeraPDF exited with status: {:?}", output.status.code()));
            return Ok(outcome(
                status,
                tool_identity,
                None,
                stdout_truncated,
                stderr_truncated,
                error,
            ));
        }

        let verdict = classify_validation(output.status.code(), &output.stdout, profile);
        let status = verdict.availability();
        let (machine_result, error) = match verdict {
            VerapdfRunVerdict::Passed(summary) | VerapdfRunVerdict::Failed(summary) => {
                let mut result = summary.result;
                result.report_digest = Some(sha256_digest(&output.stdout));
                (Some(result), None)
            }
            VerapdfRunVerdict::Encrypted => (
                None,
                Some("VeraPDF reported an encrypted document".to_string()),
            ),
            VerapdfRunVerdict::ProfileMismatch(message)
            | VerapdfRunVerdict::Unparseable(message)
            | VerapdfRunVerdict::ExecutionFailed(message) => (None, Some(message)),
        };
        Ok(outcome(
            status,
            tool_identity,
            machine_result,
            stdout_truncated,
            stderr_truncated,
            error,
        ))
    }

    /// Combine any existing `JAVA_TOOL_OPTIONS` with configured JVM args without overwriting.
    fn build_java_tool_options(existing: Option<&str>, jvm_args: &[String]) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        if let Some(existing) = existing {
            let trimmed = existing.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
        for arg in jvm_args {
            let trimmed = arg.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed);
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }

    /// Check if version satisfies minimum (simple semver comparison).
    pub fn version_satisfies(current: &str, minimum: &str) -> bool {
        let current_parts: Vec<u32> = current.split('.').filter_map(|s| s.parse().ok()).collect();
        let min_parts: Vec<u32> = minimum.split('.').filter_map(|s| s.parse().ok()).collect();

        for (c, m) in current_parts.iter().zip(min_parts.iter()) {
            if c > m {
                return true;
            }
            if c < m {
                return false;
            }
        }
        current_parts.len() >= min_parts.len()
    }

    /// Get invocation class string.
    fn invocation_class(&self) -> String {
        if self.config.use_xml_output {
            "CLI --format mrr".to_string()
        } else {
            "CLI".to_string()
        }
    }

    /// Truncate output to max bytes on a valid UTF-8 character boundary.
    fn truncate_output(output: &str, max_bytes: usize) -> String {
        if output.len() <= max_bytes {
            output.to_string()
        } else {
            let mut cut = max_bytes;
            while cut > 0 && !output.is_char_boundary(cut) {
                cut -= 1;
            }
            format!(
                "{}... [TRUNCATED {} bytes]",
                &output[..cut],
                output.len() - cut
            )
        }
    }

    /// Parse a VeraPDF machine readable report into a machine-readable result.
    /// The verdict needs a consistent report (`isCompliant`, `failedRules`, rule
    /// statuses); see `classify_validation` for the exit-code cross-check.
    pub fn parse_xml_report(xml: &str) -> Result<MachineValidationResult> {
        let document = parse_mrr_report(xml)?;
        let summary = document.summary.ok_or_else(|| {
            ExternalValidationError::ResultUnparseable("Report has no validationReport".to_string())
        })?;
        Ok(summary.result)
    }

    /// Parse VeraPDF text report (fallback).
    pub fn parse_text_report(text: &str) -> Result<MachineValidationResult> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(ExternalValidationError::ResultUnparseable(
                "Empty text report".to_string(),
            ));
        }

        // Strict line-level marker detection per Rule 21 (avoid brittle substring scraping)
        let has_passed = text.lines().any(|l| {
            let line = l.trim();
            line == "Validation result: PASSED" || line.starts_with("Validation result: PASSED")
        });
        let has_failed = text.lines().any(|l| {
            let line = l.trim();
            line == "Validation result: FAILED" || line.starts_with("Validation result: FAILED")
        });

        let overall_status = if has_passed && !has_failed {
            ValidatorVerdict::Pass
        } else if has_failed {
            ValidatorVerdict::Fail
        } else {
            ValidatorVerdict::Unparseable
        };

        Ok(MachineValidationResult {
            overall_status,
            rules: Vec::new(),
            report_digest: None,
            metadata: BTreeMap::new(),
        })
    }
}

/// `sha256:<hex>` of raw bytes.
pub fn sha256_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("sha256:{}", crate::hex_lower(hasher.finalize()))
}

impl Default for VerapdfHarness {
    fn default() -> Self {
        Self::new()
    }
}

/// Validate an exact artifact-produced PDF output against configured requirements.
pub fn validate_artifact_output(
    pdf_path: &Path,
    operation_type: &str,
    source_fixture_id: &str,
    config: &ExternalValidationConfig,
    harness: &VerapdfHarness,
) -> Result<ExternalValidationEvidence> {
    let canonical = validate_input_pdf_path(pdf_path)?;
    let bytes = std::fs::read(&canonical)
        .map_err(|e| ExternalValidationError::PathSafetyViolation(e.to_string()))?;
    let byte_length = bytes.len() as u64;

    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let output_sha256 = crate::hex_lower(hasher.finalize());

    let mut outcomes = Vec::new();
    for req in &config.requirements {
        if req.validator == "verapdf" {
            let outcome = harness.validate(&canonical, &req.profile.0)?;
            outcomes.push(outcome);
        } else {
            outcomes.push(ValidationOutcome {
                validator_id: req.id.clone(),
                tool_identity: None,
                status: ToolAvailability::ToolUnavailableOffline,
                profile: req.profile.clone(),
                machine_result: None,
                stdout_truncated: None,
                stderr_truncated: Some(format!(
                    "Validator '{}' unsupported offline",
                    req.validator
                )),
                duration_ms: 0,
                error: Some(format!("Validator '{}' unsupported offline", req.validator)),
                is_mock: false,
            });
        }
    }

    Ok(ExternalValidationEvidence::new(
        operation_type,
        source_fixture_id,
        output_sha256,
        byte_length,
        &config.requirements,
        outcomes,
        None,
    ))
}

/// Mock VeraPDF harness for FAST_LOCAL tests.
pub struct MockVerapdfHarness {
    pub should_pass: bool,
    pub should_timeout: bool,
    pub should_fail_launch: bool,
    pub should_be_offline: bool,
    pub custom_output: Option<String>,
    pub version: String,
}

impl Default for MockVerapdfHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl MockVerapdfHarness {
    pub fn new() -> Self {
        Self {
            should_pass: true,
            should_timeout: false,
            should_fail_launch: false,
            should_be_offline: false,
            custom_output: None,
            version: MIN_VERAPDF_VERSION.to_string(),
        }
    }

    pub fn validate(&self, _pdf_path: &Path, profile: &str) -> Result<ValidationOutcome> {
        let validator_id =
            ValidatorId(format!("mock-verapdf-{}", profile.replace(['/', ':'], "-")));
        let profile_id = ProfileId(profile.to_string());
        let start = Instant::now();

        if self.should_be_offline {
            return Ok(ValidationOutcome {
                validator_id,
                tool_identity: None,
                status: ToolAvailability::ToolUnavailableOffline,
                profile: profile_id,
                machine_result: None,
                stdout_truncated: None,
                stderr_truncated: Some(
                    "Mock: tool unavailable in strict offline environment".to_string(),
                ),
                duration_ms: start.elapsed().as_millis() as u64,
                error: Some("Mock: tool unavailable in strict offline environment".to_string()),
                is_mock: true,
            });
        }

        if self.should_fail_launch {
            return Ok(ValidationOutcome {
                validator_id,
                tool_identity: None,
                status: ToolAvailability::ToolUnavailable,
                profile: profile_id,
                machine_result: None,
                stdout_truncated: None,
                stderr_truncated: Some("Mock: executable not found".to_string()),
                duration_ms: start.elapsed().as_millis() as u64,
                error: Some("Mock: executable not found".to_string()),
                is_mock: true,
            });
        }

        let tool_identity = Some(ToolIdentity {
            name: "verapdf".to_string(),
            version: self.version.clone(),
            profile_version: None,
            invocation_class: "MOCK".to_string(),
            resolution_method: ToolResolutionMethod::ConfiguredPath,
        });

        if !VerapdfHarness::version_satisfies(&self.version, MIN_VERAPDF_VERSION) {
            return Ok(ValidationOutcome {
                validator_id,
                tool_identity,
                status: ToolAvailability::VersionUnsupported,
                profile: profile_id,
                machine_result: None,
                stdout_truncated: None,
                stderr_truncated: Some(format!(
                    "Mock: version {} < minimum {}",
                    self.version, MIN_VERAPDF_VERSION
                )),
                duration_ms: start.elapsed().as_millis() as u64,
                error: Some(format!(
                    "Mock: version {} < minimum {}",
                    self.version, MIN_VERAPDF_VERSION
                )),
                is_mock: true,
            });
        }

        if self.should_timeout {
            return Ok(ValidationOutcome {
                validator_id,
                tool_identity,
                status: ToolAvailability::Timeout,
                profile: profile_id,
                machine_result: None,
                stdout_truncated: None,
                stderr_truncated: Some("Mock: timeout".to_string()),
                duration_ms: start.elapsed().as_millis() as u64,
                error: Some("Mock: timeout".to_string()),
                is_mock: true,
            });
        }

        let finding = |status, message: &str| ValidationRuleFinding {
            rule_id: "MOCK_RULE".to_string(),
            spec_reference: Some("MOCK".to_string()),
            status,
            message: Some(message.to_string()),
            clause: None,
            test_number: None,
            failed_checks: None,
        };
        let machine_result = if self.should_pass {
            MachineValidationResult {
                overall_status: ValidatorVerdict::Pass,
                rules: vec![finding(RuleFindingStatus::Pass, "Mock validation passed")],
                report_digest: Some("mock-digest".to_string()),
                metadata: BTreeMap::new(),
            }
        } else {
            MachineValidationResult {
                overall_status: ValidatorVerdict::Fail,
                rules: vec![finding(RuleFindingStatus::Fail, "Mock validation failed")],
                report_digest: Some("mock-digest".to_string()),
                metadata: BTreeMap::new(),
            }
        };

        Ok(ValidationOutcome {
            validator_id,
            tool_identity,
            status: if self.should_pass {
                ToolAvailability::Pass
            } else {
                ToolAvailability::Fail
            },
            profile: profile_id,
            machine_result: Some(machine_result),
            stdout_truncated: self.custom_output.clone(),
            stderr_truncated: None,
            duration_ms: start.elapsed().as_millis() as u64,
            error: None,
            is_mock: true,
        })
    }
}

/// Realistic MRR documents for tests (shape of veraPDF 1.30 `--format mrr`).
#[doc(hidden)]
pub mod test_reports {
    /// A passed PDF/UA-1 report.
    pub fn passed(profile_name: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<report>
  <buildInformation><releaseDetails id="core" version="1.30.4" buildDate="2025-09-01T00:00:00Z"/></buildInformation>
  <jobs>
    <job>
      <item size="4520"><name>snapshot.pdf</name></item>
      <validationReport jobEndStatus="normal" profileName="{profile_name}" statement="PDF file is compliant with Validation Profile requirements." isCompliant="true">
        <details passedRules="106" failedRules="0" passedChecks="2310" failedChecks="0"></details>
      </validationReport>
      <duration start="1" finish="2">00:00:00.100</duration>
    </job>
  </jobs>
  <batchSummary totalJobs="1" failedToParse="0" encrypted="0" outOfMemory="0" veraExceptions="0">
    <validationReports compliant="1" nonCompliant="0" failedJobs="0">1</validationReports>
  </batchSummary>
</report>"#
        )
    }

    /// A failed report with `count` failed rules.
    pub fn failed(profile_name: &str, count: usize) -> String {
        let rules = (0..count)
            .map(|index| {
                format!(
                    r#"<rule specification="ISO 14289-1:2014" clause="7.{clause}" testNumber="{test}" status="failed" failedChecks="{checks}"><description>Rule &lt;{index}&gt; description</description><object>SEFigure</object><test>Alt != null</test><check status="failed"><context>root/doc[0]</context></check></rule>"#,
                    clause = index / 3 + 1,
                    test = index % 3 + 1,
                    checks = index + 2,
                )
            })
            .collect::<String>();
        format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<report>
  <jobs>
    <job>
      <item size="4520"><name>snapshot.pdf</name></item>
      <validationReport jobEndStatus="normal" profileName="{profile_name}" statement="PDF file is not compliant with Validation Profile requirements." isCompliant="false">
        <details passedRules="100" failedRules="{count}" passedChecks="2000" failedChecks="{count}">{rules}</details>
      </validationReport>
    </job>
  </jobs>
  <batchSummary totalJobs="1" failedToParse="0" encrypted="0" outOfMemory="0" veraExceptions="0"/>
</report>"#
        )
    }

    /// An encrypted-document report.
    pub fn encrypted() -> String {
        r#"<?xml version="1.0" encoding="utf-8"?>
<report><jobs><job><item><name>snapshot.pdf</name></item><taskException type="PARSE" isExecuted="true" isSuccess="false"><exceptionMessage>encrypted</exceptionMessage></taskException></job></jobs>
<batchSummary totalJobs="1" failedToParse="0" encrypted="1" outOfMemory="0" veraExceptions="0"/></report>"#
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn mock_pass_produces_pass_and_mock_marker() {
        let harness = MockVerapdfHarness::new();
        let outcome = harness
            .validate(Path::new("/tmp/fixture.pdf"), "PDF/A-2b")
            .unwrap();
        assert_eq!(outcome.status, ToolAvailability::Pass);
        assert!(outcome.is_mock);
        assert!(outcome.machine_result.is_some());
    }

    #[test]
    fn mock_fail_produces_fail() {
        let mut harness = MockVerapdfHarness::new();
        harness.should_pass = false;
        let outcome = harness
            .validate(Path::new("/tmp/fixture.pdf"), "PDF/A-2b")
            .unwrap();
        assert_eq!(outcome.status, ToolAvailability::Fail);
    }

    #[test]
    fn mock_timeout_and_unavailable_are_distinct_fail_closed_states() {
        let mut timeout = MockVerapdfHarness::new();
        timeout.should_timeout = true;
        assert_eq!(
            timeout.validate(Path::new("x"), "PDF/A-2b").unwrap().status,
            ToolAvailability::Timeout
        );

        let mut unavailable = MockVerapdfHarness::new();
        unavailable.should_fail_launch = true;
        assert_eq!(
            unavailable
                .validate(Path::new("x"), "PDF/A-2b")
                .unwrap()
                .status,
            ToolAvailability::ToolUnavailable
        );
    }

    #[test]
    fn mock_version_gate_is_fail_closed() {
        let mut old = MockVerapdfHarness::new();
        old.version = "1.0.0".to_string();
        assert_eq!(
            old.validate(Path::new("x"), "PDF/A-2b").unwrap().status,
            ToolAvailability::VersionUnsupported
        );
    }

    #[test]
    fn version_satisfies_compares_minimum() {
        assert!(VerapdfHarness::version_satisfies("1.30.2", "1.30.2"));
        assert!(VerapdfHarness::version_satisfies("2.0.0", "1.30.2"));
        assert!(VerapdfHarness::version_satisfies("1.31.257", "1.30.2"));
        assert!(!VerapdfHarness::version_satisfies("1.30.1", "1.30.2"));
        assert!(!VerapdfHarness::version_satisfies("1.28.2", "1.30.2"));
        // A pre-release suffix drops the patch component and fails closed.
        assert!(!VerapdfHarness::version_satisfies("1.30.0-RC1", "1.30.2"));
    }

    #[test]
    fn text_report_parser_distinguishes_pass_fail_unparseable() {
        assert_eq!(
            VerapdfHarness::parse_text_report("Validation result: PASSED")
                .unwrap()
                .overall_status,
            ValidatorVerdict::Pass
        );
        assert_eq!(
            VerapdfHarness::parse_text_report("Validation result: FAILED")
                .unwrap()
                .overall_status,
            ValidatorVerdict::Fail
        );
        assert_eq!(
            VerapdfHarness::parse_text_report("unexpected output")
                .unwrap()
                .overall_status,
            ValidatorVerdict::Unparseable
        );
    }

    #[test]
    fn xml_report_parser_reads_verapdf_mrr_schema() {
        let passed =
            parse_mrr_report(&test_reports::passed("PDF/UA-1 validation profile")).unwrap();
        let summary = passed.summary.unwrap();
        assert_eq!(summary.result.overall_status, ValidatorVerdict::Pass);
        assert_eq!(summary.passed_rules, 106);
        assert_eq!(summary.failed_rules, 0);
        assert_eq!(
            summary.profile_name.as_deref(),
            Some("PDF/UA-1 validation profile")
        );

        let failed = VerapdfHarness::parse_xml_report(&test_reports::failed(
            "PDF/UA-1 validation profile",
            4,
        ))
        .unwrap();
        assert_eq!(failed.overall_status, ValidatorVerdict::Fail);
        assert_eq!(failed.rules.len(), 4);
        let first = &failed.rules[0];
        assert_eq!(first.status, RuleFindingStatus::Fail);
        assert_eq!(first.rule_id, "7.1-1");
        assert_eq!(first.clause.as_deref(), Some("7.1"));
        assert_eq!(first.test_number, Some(1));
        assert_eq!(first.failed_checks, Some(2));
        assert_eq!(first.spec_reference.as_deref(), Some("ISO 14289-1:2014"));
        assert_eq!(first.message.as_deref(), Some("Rule <0> description"));
    }

    #[test]
    fn xml_report_parser_rejects_the_former_fictional_schema() {
        let fictional = r#"<report version="1.0"><profile name="PDF/A-2b" version="1.0"/><validationResult status="passed"/><rules><rule id="6.2.11.4" specification="ISO 19005-2" status="passed" message="ok"/></rules></report>"#;
        assert!(parse_mrr_report(fictional).is_err());
        assert!(matches!(
            classify_validation(Some(0), fictional.as_bytes(), profiles::PDF_UA_1),
            VerapdfRunVerdict::Unparseable(_)
        ));
    }

    #[test]
    fn inconsistent_reports_are_unparseable() {
        let lying = test_reports::passed("PDF/UA-1 validation profile")
            .replace(r#"failedRules="0""#, r#"failedRules="3""#);
        assert_eq!(
            parse_mrr_report(&lying)
                .unwrap()
                .summary
                .unwrap()
                .result
                .overall_status,
            ValidatorVerdict::Unparseable
        );
        let no_details = test_reports::passed("PDF/UA-1 validation profile").replace(
            r#"<details passedRules="106" failedRules="0" passedChecks="2310" failedChecks="0"></details>"#,
            "",
        );
        assert!(parse_mrr_report(&no_details).is_err());
        let two_jobs = test_reports::passed("PDF/UA-1 validation profile")
            .replace("</job>", "</job><job></job>");
        assert!(parse_mrr_report(&two_jobs).is_err());
        let wrong_root = "<validationReport isCompliant=\"true\"/>";
        assert!(parse_mrr_report(wrong_root).is_err());
    }

    #[test]
    fn classify_validation_requires_exit_code_and_report_to_agree() {
        let passed = test_reports::passed("PDF/UA-1 validation profile");
        let failed = test_reports::failed("PDF/UA-1 validation profile", 2);
        assert!(matches!(
            classify_validation(Some(0), passed.as_bytes(), profiles::PDF_UA_1),
            VerapdfRunVerdict::Passed(_)
        ));
        assert!(matches!(
            classify_validation(Some(1), failed.as_bytes(), profiles::PDF_UA_1),
            VerapdfRunVerdict::Failed(_)
        ));
        assert!(matches!(
            classify_validation(Some(1), passed.as_bytes(), profiles::PDF_UA_1),
            VerapdfRunVerdict::Unparseable(_)
        ));
        assert!(matches!(
            classify_validation(Some(0), failed.as_bytes(), profiles::PDF_UA_1),
            VerapdfRunVerdict::Unparseable(_)
        ));
        assert!(matches!(
            classify_validation(Some(0), passed.as_bytes(), profiles::PDF_UA_2),
            VerapdfRunVerdict::ProfileMismatch(_)
        ));
        assert!(matches!(
            classify_validation(Some(8), b"", profiles::PDF_UA_1),
            VerapdfRunVerdict::Encrypted
        ));
        assert!(matches!(
            classify_validation(
                Some(1),
                test_reports::encrypted().as_bytes(),
                profiles::PDF_UA_1
            ),
            VerapdfRunVerdict::Encrypted
        ));
        for code in [2, 3, 4, 6, 7, 9, 12, 143] {
            assert!(
                matches!(
                    classify_validation(Some(code), passed.as_bytes(), profiles::PDF_UA_1),
                    VerapdfRunVerdict::ExecutionFailed(_)
                ),
                "exit {code}"
            );
        }
        assert!(matches!(
            classify_validation(None, passed.as_bytes(), profiles::PDF_UA_1),
            VerapdfRunVerdict::ExecutionFailed(_)
        ));
        let aborted = passed.replace(r#"jobEndStatus="normal""#, r#"jobEndStatus="timeout""#);
        assert!(matches!(
            classify_validation(Some(0), aborted.as_bytes(), profiles::PDF_UA_1),
            VerapdfRunVerdict::ExecutionFailed(_)
        ));
        for verdict in [
            classify_validation(Some(0), b"", profiles::PDF_UA_1),
            classify_validation(Some(0), b"<unclosed", profiles::PDF_UA_1),
        ] {
            assert!(!verdict.availability().is_pass());
        }
    }

    #[test]
    fn xml_report_parser_rejects_empty_and_malformed() {
        assert!(VerapdfHarness::parse_xml_report("").is_err());
        assert!(VerapdfHarness::parse_xml_report("<unclosed tag").is_err());
    }

    #[test]
    fn probe_output_parsing_reads_version_and_flavours() {
        let stdout = "veraPDF supported PDF/A and PDF/UA profiles:\n  1b - PDF/A-1B validation profile\n  ua1 - PDF/UA-1 validation profile\n  ua2 - PDF/UA-2 validation profile\nveraPDF 1.30.4\nBuilt: 2025-09-01\nveraPDF Consortium\n";
        let probe = classify_probe(Some(0), stdout.as_bytes(), b"").unwrap();
        assert_eq!(probe.version, "1.30.4");
        assert_eq!(probe.flavours, vec!["1b", "ua1", "ua2"]);

        assert!(matches!(
            classify_probe(
                Some(1),
                b"",
                b"Error: JAVA_HOME is not defined correctly.\n  We cannot execute "
            ),
            Err(VerapdfProbeFailure::JavaUnavailable(_))
        ));
        assert!(matches!(
            classify_probe(
                Some(1),
                b"",
                "The operation couldn\u{2019}t be completed. Unable to locate a Java Runtime."
                    .as_bytes()
            ),
            Err(VerapdfProbeFailure::JavaUnavailable(_))
        ));
        assert!(matches!(
            classify_probe(Some(0), b"hello", b""),
            Err(VerapdfProbeFailure::Unparseable(_))
        ));
        assert!(matches!(
            classify_probe(Some(2), stdout.as_bytes(), b""),
            Err(VerapdfProbeFailure::Failed(_))
        ));
    }

    #[test]
    fn validation_command_uses_flavour_and_bare_file_name_only() {
        let harness = VerapdfHarness::new();
        let dir = std::env::temp_dir().join("job dir & %USERNAME%");
        let command = harness
            .validation_command("ua1", &dir.join("snapshot.pdf"))
            .unwrap();
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            args,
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
        assert_eq!(command.get_current_dir(), Some(dir.as_path()));
        for forbidden in [
            "--profile",
            "-p",
            "--password",
            "-v",
            "--verbose",
            "--fixmetadata",
        ] {
            assert!(!args.iter().any(|arg| arg == forbidden), "{forbidden}");
        }
        for bad in [
            "-x.pdf",
            ".hidden.pdf",
            "a b.pdf",
            "a&b.pdf",
            "a%b.pdf",
            "x.txt",
            "ä.pdf",
        ] {
            assert!(
                harness.validation_command("ua1", &dir.join(bad)).is_err(),
                "{bad}"
            );
        }
        assert!(harness
            .validation_command("ua1;rm", &dir.join("snapshot.pdf"))
            .is_err());
    }

    #[test]
    fn launcher_environment_is_scrubbed_and_offline() {
        let harness = VerapdfHarness::new().with_java_home(Some(PathBuf::from("/jdk")));
        let command = harness.probe_command();
        let envs = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().to_string(),
                    value.map(|v| v.to_string_lossy().to_string()),
                )
            })
            .collect::<BTreeMap<_, _>>();
        for variable in SCRUBBED_JAVA_ENV {
            assert_eq!(envs.get(*variable), Some(&None), "{variable}");
        }
        let options = envs["JAVA_TOOL_OPTIONS"].clone().unwrap();
        assert!(options.starts_with("-Xmx1g "));
        for flag in NETWORK_ISOLATION_JVM_ARGS {
            assert!(options.contains(flag));
        }
        assert_eq!(envs["JAVA_HOME"].as_deref(), Some("/jdk"));
        let args = command
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect::<Vec<_>>();
        assert_eq!(args, vec!["--list", "--version"]);
    }

    #[test]
    fn mock_offline_produces_tool_unavailable_offline() {
        let mut harness = MockVerapdfHarness::new();
        harness.should_be_offline = true;
        let outcome = harness
            .validate(Path::new("dummy.pdf"), "PDF/A-2b")
            .unwrap();
        assert_eq!(outcome.status, ToolAvailability::ToolUnavailableOffline);
        assert!(outcome.status.is_unavailable());
        assert!(!outcome.status.is_pass());
        assert!(outcome.is_mock);
    }

    #[test]
    fn path_safety_validation_rejects_nonexistent_and_directories() {
        // Non-existent path
        let non_existent = Path::new("/definitely/non/existent/file_12345.pdf");
        assert!(validate_input_pdf_path(non_existent).is_err());

        // Directory
        let temp_dir = std::env::temp_dir();
        assert!(validate_input_pdf_path(&temp_dir).is_err());
    }

    #[test]
    fn java_tool_options_appends_to_existing_value_and_joins_all_jvm_args() {
        let args = vec!["-Xmx512m".to_string(), "-Dfile.encoding=UTF-8".to_string()];
        assert_eq!(
            VerapdfHarness::build_java_tool_options(Some("-Dexisting=1"), &args).as_deref(),
            Some("-Dexisting=1 -Xmx512m -Dfile.encoding=UTF-8")
        );
        assert_eq!(
            VerapdfHarness::build_java_tool_options(None, &args).as_deref(),
            Some("-Xmx512m -Dfile.encoding=UTF-8")
        );
        assert_eq!(
            VerapdfHarness::build_java_tool_options(Some("  "), &[]),
            None
        );
    }

    #[test]
    fn truncate_output_respects_utf8_char_boundaries() {
        let sample = "Şğüöçı🚀PDF";
        for max_bytes in 0..=sample.len() {
            let truncated = VerapdfHarness::truncate_output(sample, max_bytes);
            if max_bytes == sample.len() {
                assert_eq!(truncated, sample);
            } else {
                assert!(truncated.contains("[TRUNCATED"), "max_bytes={max_bytes}");
            }
        }
    }
}
