import { describe, expect, it, vi } from "vitest";
import {
  COMMANDS,
  filterCommands,
  getCommandById,
  getCommandPresentation,
  moveCommandSelection,
  selectCommand,
  validateCommandFeatureMappings,
} from "./commandRegistry.js";
import { FeatureUnavailableError } from "./featureActionGuard.js";
import { getFeature, isFeatureRunnable } from "./featureRegistry.js";

const productionMac = { build: "production", platform: "macos" };
const developmentMac = { build: "development", platform: "macos" };

describe("Command Palette policy", () => {
  it("maps every command explicitly to a valid feature or null", () => {
    expect(validateCommandFeatureMappings(COMMANDS)).toBe(true);
    expect(COMMANDS.every((command) => Object.hasOwn(command, "featureId"))).toBe(true);
    expect(() => validateCommandFeatureMappings([
      { id: "bad", featureId: "missing_feature" },
    ])).toThrow(/unknown feature/);
    expect(getCommandById("burn-in-pdf")).toBeNull();
  });

  it("filters by query and hides production mock or disabled commands", () => {
    // A disabled feature's command is hidden in production (probe: pdf_x_export is disabled).
    const disabledProbe = [{ id: "probe-disabled", title: "Süreklilik probe", category: "x", featureId: "pdf_x_export" }];
    expect(filterCommands("Süreklilik", productionMac, disabledProbe)).toEqual([]);
    // Continuity Camera ships as experimental on macOS: listed in production.
    expect(filterCommands("Continuity", productionMac).map((command) => command.id)).toEqual(["camera-scan"]);
    expect(filterCommands("Continuity", { build: "production", platform: "windows" })).toEqual([]);
    // Notes export is a real backend job now (experimental), so production lists it.
    expect(filterCommands("markdown", productionMac).map((command) => command.id)).toEqual(["export-notes-md"]);
    const ocrCommands = filterCommands("OCR", productionMac);
    expect(ocrCommands.map((command) => command.id)).toContain("run-ocr-page");
    expect(ocrCommands.map((command) => command.id)).toContain("toggle-ocr-banner");
  });

  it("maps the sanitization command to the sanitization feature and lists it only while runnable", () => {
    const command = getCommandById("open-sanitization");
    expect(command).toMatchObject({ featureId: "sanitization", hideUnlessRunnable: true });
    expect(command.title).toContain("Temizle");

    const runnable = (context) => getFeature("sanitization").enabled && isFeatureRunnable("sanitization", context);
    for (const context of [productionMac, developmentMac]) {
      const listed = filterCommands("temizle", context).map((entry) => entry.id).includes("open-sanitization");
      expect(listed).toBe(runnable(context));
    }

    // The rule itself, independent of today's registry state: a visible but not runnable
    // feature (development preview) hides the command, a runnable one lists it.
    const runnableProbe = [{ id: "probe-runnable", title: "probe", category: "x", featureId: "search", hideUnlessRunnable: true }];
    expect(filterCommands("", productionMac, runnableProbe).map((entry) => entry.id)).toEqual(["probe-runnable"]);
    const previewProbe = [{ id: "probe-preview", title: "probe", category: "x", featureId: "pdf_x_export", hideUnlessRunnable: true }];
    expect(getCommandPresentation(previewProbe[0], developmentMac)).toMatchObject({ visible: true, runnable: false });
    expect(filterCommands("", developmentMac, previewProbe)).toEqual([]);
    expect(filterCommands("", developmentMac, [{ ...previewProbe[0], hideUnlessRunnable: false }])).toHaveLength(1);
  });

  it("wraps keyboard navigation in both directions", () => {
    const commands = filterCommands("", productionMac);
    expect(moveCommandSelection(commands.length - 1, "down", commands)).toBe(0);
    expect(moveCommandSelection(0, "up", commands)).toBe(commands.length - 1);
  });

  it("does not emit select for a disabled developer command", async () => {
    const onSelect = vi.fn();
    const command = { id: "probe-disabled", title: "probe", category: "x", featureId: "pdf_x_export" };
    // Precondition: the probe's feature is still disabled; pick another one if it ships.
    expect(getFeature(command.featureId)).toMatchObject({ status: "disabled", enabled: false });
    expect(getCommandPresentation(command, developmentMac).visible).toBe(true);
    await expect(
      selectCommand(command, developmentMac, onSelect),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("selects a runnable command", async () => {
    const onSelect = vi.fn().mockReturnValue("selected");
    const command = getCommandById("open-search");
    await expect(selectCommand(command, productionMac, onSelect)).resolves.toBe("selected");
    expect(onSelect).toHaveBeenCalledWith("open-search");
  });

  it("selects the experimental merge-pdf command in production", async () => {
    const onSelect = vi.fn();
    const command = getCommandById("merge-pdf");
    expect(command.featureId).toBe("page_merge_direct");
    expect(getCommandPresentation(command, productionMac)).toMatchObject({ visible: true, runnable: true });
    await selectCommand(command, productionMac, onSelect);
    expect(onSelect).toHaveBeenCalledWith("merge-pdf");
  });

  it("fails closed for unknown command input", async () => {
    const onSelect = vi.fn();
    await expect(selectCommand(null, developmentMac, onSelect)).rejects.toBeInstanceOf(FeatureUnavailableError);
    expect(onSelect).not.toHaveBeenCalled();
  });

  it("advertises supported raster formats (PNG / JPEG) rather than SVG for export-page-image", () => {
    const command = getCommandById("export-page-image");
    expect(command).not.toBeNull();
    expect(command.title).toContain("PNG");
    expect(command.title).toContain("JPEG");
    expect(command.title.toUpperCase()).not.toContain("SVG");
  });

  it("M24: removes the no-op toggle-split-view command and gates PDF-only commands when isPdf is false", async () => {
    expect(getCommandById("toggle-split-view")).toBeNull();

    const imageContext = { ...productionMac, isPdf: false };
    const metadata = getCommandById("open-metadata");
    expect(metadata?.requiresPdf).toBe(true);
    expect(getCommandPresentation(metadata, imageContext)).toMatchObject({
      visible: true,
      runnable: false,
    });
    const onSelect = vi.fn();
    await expect(selectCommand(metadata, imageContext, onSelect)).rejects.toBeInstanceOf(
      FeatureUnavailableError,
    );
    expect(onSelect).not.toHaveBeenCalled();

    // Non-PDF commands stay runnable in image mode
    const darkMode = getCommandById("toggle-dark-mode");
    expect(getCommandPresentation(darkMode, imageContext)).toMatchObject({
      visible: true,
      runnable: true,
    });

    const sigSettings = getCommandById("open-signature-settings");
    expect(sigSettings).toMatchObject({
      id: "open-signature-settings",
      title: "İmza Ayarları (TSA ve Güven Deposu)",
      featureId: "signature_settings",
    });
    expect(getCommandPresentation(sigSettings, imageContext)).toMatchObject({
      visible: true,
      runnable: true,
    });
  });

  it("registers reset-form-fields and flatten-form-fields gated by form_editing and requiresPdf", () => {
    const resetCmd = getCommandById("reset-form-fields");
    const flattenCmd = getCommandById("flatten-form-fields");
    expect(resetCmd).toMatchObject({ featureId: "form_editing", requiresPdf: true });
    expect(flattenCmd).toMatchObject({ featureId: "form_editing", requiresPdf: true });
    expect(getCommandPresentation(resetCmd, productionMac)).toMatchObject({ visible: true, runnable: true });
    expect(getCommandPresentation(flattenCmd, { ...productionMac, isPdf: false })).toMatchObject({
      visible: true,
      runnable: false,
    });
  });

  it("advertises XFDF and FDF support for open-xfdf and requires an open PDF", () => {
    const xfdfCmd = getCommandById("open-xfdf");
    expect(xfdfCmd).toMatchObject({ id: "open-xfdf", requiresPdf: true, featureId: null });
    expect(xfdfCmd.title).toContain("XFDF");
    expect(xfdfCmd.title).toContain("FDF");
    expect(filterCommands("fdf", productionMac).map((command) => command.id)).toContain("open-xfdf");
    expect(getCommandPresentation(xfdfCmd, { ...productionMac, isPdf: false })).toMatchObject({
      visible: true,
      runnable: false,
    });
  });

  it("allows Apple Vision OCR (run-ocr-page) in standalone image mode on macOS while keeping platform gating", () => {
    const visionCmd = getCommandById("run-ocr-page");
    expect(visionCmd).toMatchObject({ id: "run-ocr-page", featureId: "macos_vision_ocr" });
    expect(visionCmd.requiresPdf).toBeUndefined();
    expect(visionCmd.title).toContain("Apple Vision");
    expect(visionCmd.title).toContain("OCR");

    expect(getCommandPresentation(visionCmd, { ...productionMac, isPdf: false })).toMatchObject({
      visible: true,
      runnable: true,
    });
    expect(getCommandPresentation(visionCmd, { build: "production", platform: "windows", isPdf: false })).toMatchObject({
      visible: false,
      runnable: false,
    });
  });

  it("exposes speak-page and stop-speak as runnable on macOS, Windows, and Linux and hides them on unknown platforms", async () => {
    const speakCmd = getCommandById("speak-page");
    const stopCmd = getCommandById("stop-speak");
    expect(speakCmd).toMatchObject({ id: "speak-page", featureId: "text_to_speech" });
    expect(stopCmd).toMatchObject({ id: "stop-speak", featureId: "text_to_speech" });

    for (const platform of ["macos", "windows", "linux"]) {
      const ctx = { build: "production", platform };
      expect(getCommandPresentation(speakCmd, ctx)).toMatchObject({
        visible: true,
        runnable: true,
        status: "experimental",
        badge: "EXPERIMENTAL",
      });
      expect(getCommandPresentation(stopCmd, ctx)).toMatchObject({
        visible: true,
        runnable: true,
      });
      const ids = filterCommands("Sesli", ctx).map((command) => command.id);
      expect(ids).toContain("speak-page");
      expect(ids).toContain("stop-speak");
    }

    const onSelect = vi.fn();
    await selectCommand(speakCmd, { build: "production", platform: "linux" }, onSelect);
    expect(onSelect).toHaveBeenCalledWith("speak-page");

    expect(getCommandPresentation(speakCmd, { build: "production", platform: "unknown" })).toMatchObject({
      visible: false,
      runnable: false,
    });
  });
});
