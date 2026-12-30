import { describe, expect, it } from "vitest";
import {
  getFeatureRecordPresentation,
  isFeatureRunnable,
  isFeatureVisible,
} from "./featureRegistry.js";

describe("platform-limited feature visibility", () => {
  it("shows and runs a macOS feature on macOS", () => {
    const context = { build: "production", platform: "macos" };
    expect(isFeatureVisible("macos_share", context)).toBe(true);
    expect(isFeatureRunnable("macos_share", context)).toBe(true);
  });

  it.each(["windows", "linux"])(
    "hides a macOS feature on %s",
    (platform) => {
      const context = { build: "development", platform };
      expect(isFeatureVisible("macos_share", context)).toBe(false);
      expect(isFeatureRunnable("macos_share", context)).toBe(false);
    },
  );

  it("hides a platform-limited feature on an unknown platform", () => {
    const context = { build: "development", platform: "unknown" };
    expect(isFeatureVisible("macos_share", context)).toBe(false);
    expect(isFeatureRunnable("macos_share", context)).toBe(false);
  });

  it.each(["macos", "windows", "linux"])(
    "shows and runs text_to_speech on %s in production",
    (platform) => {
      const context = { build: "production", platform };
      expect(isFeatureVisible("text_to_speech", context)).toBe(true);
      expect(isFeatureRunnable("text_to_speech", context)).toBe(true);
    },
  );

  it("hides and blocks text_to_speech on an unknown platform", () => {
    const context = { build: "production", platform: "unknown" };
    expect(isFeatureVisible("text_to_speech", context)).toBe(false);
    expect(isFeatureRunnable("text_to_speech", context)).toBe(false);
  });

  it("shows a platform-compatible mock disabled in development", () => {
    const presentation = getFeatureRecordPresentation({
      id: "synthetic_mock",
      label: "Synthetic mock",
      status: "mock",
      enabled: false,
      warning: "Yalnız taslaktır; gerçek işlem yapılmaz.",
      platform: ["macos", "windows", "linux"],
      documentation: "docs/engineering/feature-matrix.md",
    }, {
      build: "development",
      platform: "macos",
    });
    expect(presentation.visible).toBe(true);
    expect(presentation.runnable).toBe(false);
    expect(presentation.badge).toBe("MOCK");
  });
});
