import { describe, expect, it } from "vitest";
import {
  FORBIDDEN_CLAIM_PATTERN,
  HUMAN_CHECKS_NOTE,
  RESULT_TEXT,
  VERAPDF_RESULTS,
  normalizeVerapdfReport,
  profileFromReference,
  profileWarning,
  resultHeadline,
  ruleLabel,
} from "./verapdfReport.js";
import { rawVerapdfReport } from "./verapdfReportTestData.js";

describe("veraPDF report model (Prompt 12)", () => {
  it("normalizes a passed report and keeps human checks outstanding", () => {
    const report = normalizeVerapdfReport(rawVerapdfReport());
    expect(report.machineValidationResult).toBe("machine_checks_passed");
    expect(report.humanChecksOutstanding).toBe(true);
    expect(Object.isFrozen(report)).toBe(true);
    expect(resultHeadline(report)).toBe("PDF/UA makine kontrolleri geçti; insan kontrolleri gerekli.");
  });

  it("fails closed on unknown states, missing human-check flag and inconsistent passes", () => {
    for (const bad of [
      rawVerapdfReport({ machineValidationResult: "compliant" }),
      rawVerapdfReport({ machineValidationResult: "pass" }),
      rawVerapdfReport({ humanChecksOutstanding: false }),
      rawVerapdfReport({ humanChecksOutstanding: undefined }),
      rawVerapdfReport({ schemaVersion: 2 }),
      rawVerapdfReport({ profile: "ua3" }),
      rawVerapdfReport({ failedRuleCount: 1 }),
      rawVerapdfReport({ failedRules: [{ clause: "7.1" }] }),
      rawVerapdfReport({ sessionId: 5 }),
      null,
    ]) {
      expect(() => normalizeVerapdfReport(bad)).toThrow(/veraPDF raporu geçersiz/);
    }
  });

  it("bounds failed rules and strips control characters from validator text", () => {
    const rules = Array.from({ length: 70 }, (_, index) => ({
      specification: "ISO 14289-1:2014",
      clause: "7.1",
      testNumber: index,
      description: `line\u0000break\u0007 ${"x".repeat(900)}`,
      failedChecks: 2,
    }));
    const report = normalizeVerapdfReport(
      rawVerapdfReport({
        machineValidationResult: "machine_checks_failed",
        failedRules: rules,
        failedRuleCount: 70,
      }),
    );
    expect(report.failedRules).toHaveLength(50);
    expect(report.failedRulesTruncated).toBe(true);
    expect(report.failedRules[0].description).not.toMatch(/[\u0000-\u001f]/);
    expect(report.failedRules[0].description.length).toBeLessThanOrEqual(601);
    expect(ruleLabel(report.failedRules[1])).toBe("ISO 14289-1:2014 7.1-1");
    expect(resultHeadline(report)).toBe(
      "PDF/UA makine kontrollerinde 70 kural başarısız; insan kontrolleri gerekli.",
    );
  });

  it("never uses conformance wording in any state text", () => {
    expect(Object.keys(RESULT_TEXT).sort()).toEqual([...VERAPDF_RESULTS].sort());
    for (const value of [...Object.values(RESULT_TEXT), HUMAN_CHECKS_NOTE]) {
      expect(value).not.toMatch(FORBIDDEN_CLAIM_PATTERN);
    }
    for (const word of ["PDF/UA compliant", "conformant", "uyumludur", "PDF/UA uyumlu", "certified"]) {
      expect(word).toMatch(FORBIDDEN_CLAIM_PATTERN);
    }
    // Only the passed state reads as passing.
    for (const state of VERAPDF_RESULTS.filter((value) => value !== "machine_checks_passed")) {
      expect(RESULT_TEXT[state]).not.toMatch(/geçti/);
    }
  });

  it("derives the profile from the basic audit and warns on contradictions", () => {
    expect(profileFromReference("pdf_ua1_reference")).toBe("ua1");
    expect(profileFromReference("pdf_ua2_reference")).toBe("ua2");
    expect(profileFromReference("undetermined")).toBeNull();
    expect(profileFromReference("unsupported_pdf_version")).toBeNull();
    expect(profileWarning("pdf_ua1_reference", "ua1")).toBeNull();
    expect(profileWarning("pdf_ua1_reference", "ua2")).toMatch(/PDF\/UA-1 profilini gösteriyor/);
    expect(profileWarning("undetermined", "ua1")).toMatch(/belirlemiyor veya çelişiyor/);
    expect(profileWarning(null, null)).toBeNull();
  });
});
