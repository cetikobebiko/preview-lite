// Raw backend report shape of `run_session_verapdf_check` (Prompt 12), for tests.
export function rawVerapdfReport(overrides = {}) {
  return {
    schemaVersion: 1,
    sessionId: "sid",
    contentGeneration: 3,
    validatorName: "veraPDF",
    validatorVersion: "1.30.4",
    toolResolution: "path_lookup",
    profile: "ua1",
    profileName: "PDF/UA-1 validation profile",
    machineValidationResult: "machine_checks_passed",
    failedRules: [],
    failedRuleCount: 0,
    failedCheckCount: 0,
    passedRuleCount: 106,
    failedRulesTruncated: false,
    reportDigest: "sha256:abc",
    humanChecksOutstanding: true,
    warnings: [],
    detail: null,
    durationMs: 12,
    ...overrides,
  };
}
