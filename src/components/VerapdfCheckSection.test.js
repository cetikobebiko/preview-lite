import { beforeEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render } from "@testing-library/svelte";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { tick } from "svelte";
import {
  FORBIDDEN_CLAIM_PATTERN,
  HUMAN_CHECKS_NOTE,
  VERAPDF_RESULTS,
  normalizeVerapdfReport,
} from "../features/accessibility/verapdfReport.js";
import { rawVerapdfReport } from "../features/accessibility/verapdfReportTestData.js";

const startVerapdfCheckAction = vi.hoisted(() => vi.fn());
vi.mock("../services/actions.js", () => ({ startVerapdfCheckAction }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("../configManager.js", () => ({
  getVerapdfPath: () => "",
  setVerapdfPath: vi.fn(),
}));

import VerapdfCheckSection from "./VerapdfCheckSection.svelte";

function respondWith(raw) {
  const cancel = vi.fn();
  startVerapdfCheckAction.mockImplementation(() => ({
    jobId: "job-1",
    promise: Promise.resolve(normalizeVerapdfReport(raw)),
    cancel,
  }));
  return cancel;
}

async function settle() {
  for (let index = 0; index < 6; index += 1) {
    await Promise.resolve();
    await tick();
  }
}

const runButton = (view) => view.getByRole("button", { name: "veraPDF ile denetle" });

describe("VerapdfCheckSection (Prompt 12)", () => {
  beforeEach(() => startVerapdfCheckAction.mockReset());

  it("preselects the audit's reference profile and runs the guarded action", async () => {
    respondWith(rawVerapdfReport());
    const view = render(VerapdfCheckSection, {
      sessionId: "sid",
      contentGeneration: 3,
      referenceProfile: "pdf_ua1_reference",
    });
    expect(view.getByLabelText("PDF/UA-1").checked).toBe(true);
    await fireEvent.click(runButton(view));
    await settle();
    expect(startVerapdfCheckAction).toHaveBeenCalledWith("sid", 3, "ua1", expect.any(Object));
    expect(view.getByText("PDF/UA makine kontrolleri geçti; insan kontrolleri gerekli.")).toBeTruthy();
    expect(view.getByTestId("verapdf-human-checks").textContent).toBe(HUMAN_CHECKS_NOTE);
    expect(view.getByTestId("verapdf-section").textContent).not.toMatch(FORBIDDEN_CLAIM_PATTERN);
  });

  it("requires an explicit profile when the audit cannot determine one, with a warning", async () => {
    respondWith(rawVerapdfReport({ profile: "ua2", profileName: "PDF/UA-2 validation profile" }));
    const view = render(VerapdfCheckSection, {
      sessionId: "sid",
      contentGeneration: 3,
      referenceProfile: "undetermined",
    });
    expect(runButton(view).disabled).toBe(true);
    await fireEvent.click(view.getByLabelText("PDF/UA-2"));
    await tick();
    expect(runButton(view).disabled).toBe(false);
    expect(view.getByText(/belirlemiyor veya çelişiyor/)).toBeTruthy();
  });

  it.each(VERAPDF_RESULTS.filter((state) => state !== "machine_checks_passed" && state !== "machine_checks_failed"))(
    "shows %s as a non-passing state with human checks outstanding",
    async (state) => {
      respondWith(rawVerapdfReport({ machineValidationResult: state, reportDigest: null, passedRuleCount: 0, detail: "Ayrıntı." }));
      const view = render(VerapdfCheckSection, {
        sessionId: "sid",
        contentGeneration: 3,
        referenceProfile: "pdf_ua1_reference",
      });
      await fireEvent.click(runButton(view));
      await settle();
      const box = view.container.querySelector(`[data-result="${state}"]`);
      expect(box).toBeTruthy();
      expect(box.textContent).not.toMatch(/geçti/);
      expect(view.getByTestId("verapdf-human-checks")).toBeTruthy();
      expect(view.getByTestId("verapdf-section").textContent).not.toMatch(FORBIDDEN_CLAIM_PATTERN);
      const guidance = view.queryByText(/brew install verapdf/);
      const expectsGuidance = ["tool_not_found", "java_unavailable", "version_unsupported", "profile_unavailable"].includes(state);
      expect(Boolean(guidance)).toBe(expectsGuidance);
    },
  );

  it("lists failed rules as plain text", async () => {
    respondWith(
      rawVerapdfReport({
        machineValidationResult: "machine_checks_failed",
        failedRuleCount: 2,
        failedCheckCount: 5,
        failedRules: [
          { specification: "ISO 14289-1:2014", clause: "7.1", testNumber: 3, description: "<img src=x onerror=alert(1)>", failedChecks: 4 },
          { specification: "ISO 14289-1:2014", clause: "7.18.1", testNumber: 2, description: "Annotation", failedChecks: 1 },
        ],
      }),
    );
    const view = render(VerapdfCheckSection, { sessionId: "sid", contentGeneration: 3, referenceProfile: "pdf_ua1_reference" });
    await fireEvent.click(runButton(view));
    await settle();
    expect(view.getByText("PDF/UA makine kontrollerinde 2 kural başarısız; insan kontrolleri gerekli.")).toBeTruthy();
    expect(view.getByText("<img src=x onerror=alert(1)>")).toBeTruthy();
    expect(view.container.querySelector("img")).toBeNull();
  });

  it("hides a finished report once the document generation changes", async () => {
    respondWith(rawVerapdfReport());
    const view = render(VerapdfCheckSection, { sessionId: "sid", contentGeneration: 3, referenceProfile: "pdf_ua1_reference" });
    await fireEvent.click(runButton(view));
    await settle();
    await view.rerender({ sessionId: "sid", contentGeneration: 4, referenceProfile: "pdf_ua1_reference" });
    await settle();
    expect(view.getByText("Belge değişti; yeniden çalıştırın.")).toBeTruthy();
    expect(view.queryByText(/makine kontrolleri geçti/)).toBeNull();
  });

  it("cancels a running check from the cancel button and on generation change", async () => {
    const cancel = vi.fn();
    startVerapdfCheckAction.mockImplementation(() => ({ jobId: "j", promise: new Promise(() => {}), cancel }));
    const view = render(VerapdfCheckSection, { sessionId: "sid", contentGeneration: 3, referenceProfile: "pdf_ua1_reference" });
    await fireEvent.click(runButton(view));
    await tick();
    expect(view.getByText("veraPDF çalışıyor…")).toBeTruthy();
    await fireEvent.click(view.getByRole("button", { name: "İptal" }));
    await tick();
    expect(cancel).toHaveBeenCalledTimes(1);
    expect(view.getByText("Doğrulama iptal edildi.")).toBeTruthy();

    await fireEvent.click(runButton(view));
    await tick();
    await view.rerender({ sessionId: "sid", contentGeneration: 5, referenceProfile: "pdf_ua1_reference" });
    await settle();
    expect(cancel).toHaveBeenCalledTimes(2);
  });

  it("never renders validator text as HTML", () => {
    const source = readFileSync(resolve(process.cwd(), "src/components/VerapdfCheckSection.svelte"), "utf8");
    expect(source).not.toContain("{@html");
    expect(source).not.toMatch(FORBIDDEN_CLAIM_PATTERN);
  });
});
