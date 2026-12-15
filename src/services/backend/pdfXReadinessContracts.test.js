import { beforeEach, describe, expect, it, vi } from "vitest";
import { callBackend } from "./client.js";
import { validatePdfXReadinessReport } from "./prepressSchemas.js";
import { readinessReport } from "./pdfXReadinessTestData.js";

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeMock }));

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockResolvedValue({ status: "completed" });
});

const expected = { sessionId: "sid", contentGeneration: 2, requestId: "req-1" };

describe("PDF/X readiness contract and schema", () => {
  it("sends only PDF/X-4 as a target", async () => {
    const payload = { jobId: "job", sessionId: "sid", expectedContentGeneration: 2, requestId: "req-1", target: "PDF/X-4" };
    await callBackend("runSessionPdfXReadinessCheck", payload);
    expect(invokeMock).toHaveBeenCalledWith("run_session_pdf_x_readiness_check", payload);
    await expect(callBackend("runSessionPdfXReadinessCheck", { ...payload, target: "PDF/X-1a" })).rejects.toThrow();
    await expect(callBackend("runSessionPdfXReadinessCheck", { ...payload, extra: true })).rejects.toThrow();
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });

  it("accepts a well-formed report bound to the request", () => {
    expect(validatePdfXReadinessReport(readinessReport(), expected).summary.failed).toBe(1);
  });

  it("refuses conformance claims, results for SOURCE_REQUIRED rules and mismatched reports", () => {
    const cases = [
      (report) => { report.conformanceClaim = true; },
      (report) => { report.checks[2].status = "passed_machine_check"; report.summary.passedMachineCheck += 1; report.summary.notChecked -= 1; },
      (report) => { report.checks[2].source = report.checks[0].source; },
      (report) => { report.checks[0].reason = "Belge PDF/X uyumlu"; },
      (report) => { report.limitations.push("This file is compliant"); },
      (report) => { report.summary.failed = 0; },
      (report) => { report.identity.requestId = "other"; },
      (report) => { report.identity.contentGeneration = 3; },
      (report) => { report.documentSha256 = "abc"; },
      (report) => { report.target = "PDF/X-1a"; },
      (report) => { report.checks[0].status = "passed"; },
      (report) => { report.checks[0].source.url = "http://example.test"; },
    ];
    for (const mutate of cases) {
      const report = readinessReport();
      mutate(report);
      expect(() => validatePdfXReadinessReport(report, expected)).toThrow();
    }
  });
});
