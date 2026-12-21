import { describe, expect, it, vi } from "vitest";
import {
  FeatureUnavailableError,
  guardFeatureAction,
} from "./featureActionGuard.js";

const developmentMac = { build: "development", platform: "macos" };

// No shipped feature is a mock. The guard reads presentations by id, so the
// synthetic mock id is routed to the record-based presentation; every other id
// still resolves against the real registry.
const syntheticMock = vi.hoisted(() => Object.freeze({
  id: "synthetic_mock",
  label: "Synthetic mock",
  status: "mock",
  enabled: false,
  warning: "Yalnız taslaktır; gerçek işlem yapılmaz.",
  platform: ["macos", "windows", "linux"],
  documentation: "docs/engineering/feature-matrix.md",
}));

vi.mock("./featureRegistry.js", async (importOriginal) => {
  const actual = await importOriginal();
  return {
    ...actual,
    getFeaturePresentation: (featureId, context) =>
      featureId === syntheticMock.id
        ? actual.getFeatureRecordPresentation(syntheticMock, context)
        : actual.getFeaturePresentation(featureId, context),
  };
});

describe("feature action guard", () => {
  it("rejects with a typed error before IPC or success state can run", async () => {
    const invoke = vi.fn();
    const showSuccessToast = vi.fn();
    const closeModal = vi.fn();
    const state = { dirty: true, completed: false };

    await expect(
      guardFeatureAction("pdf_x_export", developmentMac, async () => {
        await invoke("export_pdf_x");
        showSuccessToast("PDF/X dışa aktarıldı");
        closeModal();
        state.dirty = false;
        state.completed = true;
      }),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);

    expect(invoke).not.toHaveBeenCalled();
    expect(showSuccessToast).not.toHaveBeenCalled();
    expect(closeModal).not.toHaveBeenCalled();
    expect(state).toEqual({ dirty: true, completed: false });
  });

  it("runs an enabled feature and preserves its return value", async () => {
    const callback = vi.fn().mockResolvedValue("done");
    await expect(
      guardFeatureAction("search", developmentMac, callback),
    ).resolves.toBe("done");
    expect(callback).toHaveBeenCalledOnce();
  });

  it.each([
    ["development", developmentMac],
    ["production", { build: "production", platform: "macos" }],
    ["default build", { platform: "macos" }],
  ])("rejects a mock feature in %s and never runs its callback", async (_label, context) => {
    const callback = vi.fn();
    await expect(
      guardFeatureAction("synthetic_mock", context, callback),
    ).rejects.toSatisfy((error) =>
      error instanceof FeatureUnavailableError &&
      error.code === "FEATURE_UNAVAILABLE" &&
      error.featureId === "synthetic_mock" &&
      error.message.includes("gerçek işlem yapılmaz"),
    );
    expect(callback).not.toHaveBeenCalled();
  });

  it("fails closed for an unknown feature id", async () => {
    const callback = vi.fn();
    await expect(
      guardFeatureAction("missing_feature", developmentMac, callback),
    ).rejects.toMatchObject({
      name: "FeatureUnavailableError",
      code: "FEATURE_UNAVAILABLE",
      featureId: "missing_feature",
    });
    expect(callback).not.toHaveBeenCalled();
  });
});
