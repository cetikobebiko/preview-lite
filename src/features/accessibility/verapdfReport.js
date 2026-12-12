// External PDF/UA machine check with the user's veraPDF (Prompt 12). The report is
// a separate model from the basic accessibility audit. Only `machine_checks_passed`
// is a passing state, and even then human checks remain: nothing here may read as a
// conformance statement.

export const VERAPDF_REPORT_SCHEMA_VERSION = 1;
export const MAX_LISTED_FAILED_RULES = 50;

export const VERAPDF_RESULTS = Object.freeze([
  "machine_checks_passed",
  "machine_checks_failed",
  "tool_not_found",
  "java_unavailable",
  "version_unsupported",
  "profile_unavailable",
  "encrypted_unsupported",
  "timeout",
  "report_unparseable",
  "output_too_large",
  "execution_failed",
]);

export const VERAPDF_PROFILES = Object.freeze(["ua1", "ua2"]);
export const PROFILE_LABELS = Object.freeze({ ua1: "PDF/UA-1", ua2: "PDF/UA-2" });

export const HUMAN_CHECKS_NOTE =
  "İnsan kontrolleri gerekli: makine kontrolleri PDF/UA'nın insan değerlendirmesi isteyen gereksinimlerini kapsamaz.";

export const VERAPDF_INSTALL_URL = "https://verapdf.org/software/";

/** Headline per result. Fixed text; the validator's own statements are never shown. */
export const RESULT_TEXT = Object.freeze({
  machine_checks_passed: "PDF/UA makine kontrolleri geçti; insan kontrolleri gerekli.",
  machine_checks_failed: "PDF/UA makine kontrollerinde kural başarısız; insan kontrolleri gerekli.",
  tool_not_found: "veraPDF bulunamadı. veraPDF uygulamayla gelmez.",
  java_unavailable: "veraPDF için Java çalışma ortamı bulunamadı.",
  version_unsupported: "Bu veraPDF sürümü desteklenmiyor.",
  profile_unavailable: "Bu veraPDF sürümü seçilen profili sunmuyor.",
  encrypted_unsupported: "Parolalı ya da şifreli belgeler harici doğrulamadan geçirilmez.",
  timeout: "veraPDF süre sınırı içinde bitmedi; sonuç yok.",
  report_unparseable: "veraPDF raporu okunamadı; sonuç yok.",
  output_too_large: "veraPDF raporu boyut sınırını aştı; sonuç yok.",
  execution_failed: "veraPDF çalıştırılamadı; sonuç yok.",
});

/** Results after which installing or locating veraPDF/Java is the next step. */
export const INSTALL_GUIDANCE_RESULTS = Object.freeze(
  new Set(["tool_not_found", "java_unavailable", "version_unsupported", "profile_unavailable"]),
);

/**
 * Wording that would claim conformance. The section's own strings are tested
 * against it; the existing "does not establish conformance" disclaimers elsewhere
 * are not in scope.
 */
export const FORBIDDEN_CLAIM_PATTERN =
  /\b(?:compliant|compliance|conformant|conforms|certified|uyumlu|uyumludur|uygundur|sertifikal)/i;

const MAX_TEXT = 600;

const text = (value) => {
  if (value === null || value === undefined) return null;
  const string = String(value).replace(/[\u0000-\u001f\u007f]/g, " ").trim();
  return string.length > MAX_TEXT ? `${string.slice(0, MAX_TEXT)}…` : string;
};

const count = (value) => (Number.isSafeInteger(value) && value >= 0 ? value : 0);

function invalid(message) {
  const error = new Error(`veraPDF raporu geçersiz: ${message}`);
  error.code = "EXTERNAL_VALIDATION_REPORT_INVALID";
  return error;
}

/**
 * Validates and freezes a backend report. Anything inconsistent fails closed:
 * an unknown state, a missing human-checks flag, or a "passed" report that still
 * lists failed rules.
 */
export function normalizeVerapdfReport(raw) {
  if (!raw || typeof raw !== "object") throw invalid("boş yanıt");
  if (raw.schemaVersion !== VERAPDF_REPORT_SCHEMA_VERSION) throw invalid("şema sürümü");
  if (!VERAPDF_RESULTS.includes(raw.machineValidationResult)) throw invalid("bilinmeyen durum");
  if (!VERAPDF_PROFILES.includes(raw.profile)) throw invalid("bilinmeyen profil");
  if (raw.humanChecksOutstanding !== true) throw invalid("insan kontrolleri işareti yok");
  if (typeof raw.sessionId !== "string" || !Number.isSafeInteger(raw.contentGeneration)) {
    throw invalid("belge kimliği");
  }
  const failedRules = (Array.isArray(raw.failedRules) ? raw.failedRules : [])
    .slice(0, MAX_LISTED_FAILED_RULES)
    .map((rule) =>
      Object.freeze({
        specification: text(rule?.specification),
        clause: text(rule?.clause),
        testNumber: Number.isSafeInteger(rule?.testNumber) ? rule.testNumber : null,
        description: text(rule?.description),
        failedChecks: Number.isSafeInteger(rule?.failedChecks) ? rule.failedChecks : null,
      }),
    );
  const failedRuleCount = count(raw.failedRuleCount);
  if (
    raw.machineValidationResult === "machine_checks_passed" &&
    (failedRuleCount > 0 || failedRules.length > 0)
  ) {
    throw invalid("geçti durumu başarısız kural taşıyor");
  }
  return Object.freeze({
    schemaVersion: raw.schemaVersion,
    sessionId: raw.sessionId,
    contentGeneration: raw.contentGeneration,
    validatorName: text(raw.validatorName) ?? "veraPDF",
    validatorVersion: text(raw.validatorVersion),
    toolResolution: text(raw.toolResolution),
    profile: raw.profile,
    profileName: text(raw.profileName),
    machineValidationResult: raw.machineValidationResult,
    failedRules: Object.freeze(failedRules),
    failedRuleCount,
    failedCheckCount: count(raw.failedCheckCount),
    passedRuleCount: count(raw.passedRuleCount),
    failedRulesTruncated: raw.failedRulesTruncated === true || failedRuleCount > failedRules.length,
    reportDigest: text(raw.reportDigest),
    humanChecksOutstanding: true,
    warnings: Object.freeze((Array.isArray(raw.warnings) ? raw.warnings : []).map(text)),
    detail: text(raw.detail),
    durationMs: count(raw.durationMs),
  });
}

/** Profile suggested by the basic audit's reference profile; `null` when the user must choose. */
export function profileFromReference(referenceProfile) {
  if (referenceProfile === "pdf_ua1_reference") return "ua1";
  if (referenceProfile === "pdf_ua2_reference") return "ua2";
  return null;
}

/** Warning when the chosen profile is not what the document's version/declaration indicate. */
export function profileWarning(referenceProfile, chosenProfile) {
  if (!chosenProfile) return null;
  const suggested = profileFromReference(referenceProfile);
  if (suggested === chosenProfile) return null;
  if (suggested) {
    return `Belgenin sürümü ve beyanı ${PROFILE_LABELS[suggested]} profilini gösteriyor; sonuç yalnız seçilen ${PROFILE_LABELS[chosenProfile]} profiline karşı makine kontrolüdür.`;
  }
  return `Belgenin sürümü ya da beyanı bir PDF/UA profilini belirlemiyor veya çelişiyor; sonuç yalnız seçilen ${PROFILE_LABELS[chosenProfile]} profiline karşı makine kontrolüdür.`;
}

/** One-line headline for a report, with counts where they apply. */
export function resultHeadline(report) {
  if (report.machineValidationResult === "machine_checks_failed") {
    return `PDF/UA makine kontrollerinde ${report.failedRuleCount} kural başarısız; insan kontrolleri gerekli.`;
  }
  return RESULT_TEXT[report.machineValidationResult];
}

export function ruleLabel(rule) {
  const clause = rule.clause ?? "?";
  const test = rule.testNumber === null ? "" : `-${rule.testNumber}`;
  return `${rule.specification ?? ""} ${clause}${test}`.trim();
}
