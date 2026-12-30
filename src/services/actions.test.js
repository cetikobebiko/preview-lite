import { beforeEach, describe, expect, it, vi } from "vitest";
import { FeatureUnavailableError } from "../featureActionGuard.js";
import * as actions from "./actions.js";
import {
  performOcrOnImageAction,
  performOcrOnPageAction,
  shareExternalFileMacosAction,
  shareFileMacosAction,
  speakTextAction,
  startContinuityCameraScanAction,
  startSensitiveDataScanAction,
} from "./actions.js";

const backend = vi.hoisted(() => ({
  startSensitiveDataScan: vi.fn(),
  startContinuityCameraScan: vi.fn(),
  performOcrOnPage: vi.fn(),
  performOcrOnImage: vi.fn(),
  shareExternalFileMacos: vi.fn(),
  shareFileMacos: vi.fn(),
  speakText: vi.fn(),
}));

vi.mock("./backend/redaction.js", () => ({
  startSensitiveDataScan: backend.startSensitiveDataScan,
}));
vi.mock("./backend/platform.js", () => ({
  performOcrOnPage: backend.performOcrOnPage,
  performOcrOnImage: backend.performOcrOnImage,
  shareExternalFileMacos: backend.shareExternalFileMacos,
  shareFileMacos: backend.shareFileMacos,
  speakText: backend.speakText,
  startContinuityCameraScan: backend.startContinuityCameraScan,
}));

const productionMac = { build: "production", platform: "macos" };

beforeEach(() => {
  vi.clearAllMocks();
});

describe("feature-aware backend actions", () => {
  it("no longer exposes the legacy apply_redactions action", () => {
    // Secure redaction runs through secureRedactionController; the legacy stub was removed.
    expect(actions).not.toHaveProperty("applyRedactionsAction");
  });

  it("no longer exposes the path-native direct merge action", () => {
    // The palette merge now runs through mergeSessionPdfs (documentTransformController).
    expect(actions).not.toHaveProperty("mergePdfsDirectAction");
  });

  it("allows enabled sensitive-data scanning and returns the job handle", () => {
    const handle = { jobId: "job-1", promise: Promise.resolve({}), cancel: vi.fn() };
    backend.startSensitiveDataScan.mockReturnValueOnce(handle);
    const result = startSensitiveDataScanAction("sid", 4, ["secret"], productionMac);
    expect(result).toBe(handle);
    expect(backend.startSensitiveDataScan).toHaveBeenCalledWith(
      "sid",
      4,
      ["secret"],
    );
  });

  it("starts a Continuity Camera scan only where the macOS feature is runnable", () => {
    const handle = { jobId: "job-1", promise: Promise.resolve({}), cancel: vi.fn() };
    backend.startContinuityCameraScan.mockReturnValueOnce(handle);
    const fit = { width: 595, height: 842 };
    expect(startContinuityCameraScanAction("sid", 4, 2, fit, productionMac)).toBe(handle);
    expect(backend.startContinuityCameraScan).toHaveBeenCalledWith("sid", 4, 2, fit);

    backend.startContinuityCameraScan.mockClear();
    for (const platform of ["windows", "linux"]) {
      expect(() =>
        startContinuityCameraScanAction("sid", 4, 2, fit, { build: "production", platform }),
      ).toThrow(FeatureUnavailableError);
    }
    expect(backend.startContinuityCameraScan).not.toHaveBeenCalled();
  });

  it("throws synchronous FeatureUnavailableError when startSensitiveDataScanAction runs on unavailable feature", () => {
    const disabledContext = { build: "production", platform: "unsupported_os" };
    expect(() =>
      startSensitiveDataScanAction("sid", 1, ["pattern"], disabledContext)
    ).toThrow(FeatureUnavailableError);
    expect(backend.startSensitiveDataScan).not.toHaveBeenCalled();
  });

  it.each([
    ["speech (macOS)", () => speakTextAction("hello", "Yelda", productionMac), backend.speakText, ["hello", "Yelda"]],
    ["speech (Linux default voice)", () => speakTextAction("merhaba", null, { build: "production", platform: "linux" }), backend.speakText, ["merhaba", null]],
    ["speech (Linux explicit voice)", () => speakTextAction("merhaba", "tr", { build: "production", platform: "linux" }), backend.speakText, ["merhaba", "tr"]],
    ["speech (Windows)", () => speakTextAction("hello", null, { build: "production", platform: "windows" }), backend.speakText, ["hello", null]],
    ["PDF share", () => shareFileMacosAction("sid", 3, productionMac), backend.shareFileMacos, ["sid", 3]],
    ["external-file share", () => shareExternalFileMacosAction("/a.png", productionMac), backend.shareExternalFileMacos, ["/a.png"]],
    ["Vision OCR", () => performOcrOnPageAction("sid", 3, 2, productionMac), backend.performOcrOnPage, ["sid", 3, 2]],
    ["Image Vision OCR", () => performOcrOnImageAction("/a.png", productionMac), backend.performOcrOnImage, ["/a.png", undefined]],
    ["Image Vision OCR with empty options", () => performOcrOnImageAction("/a.png", {}, productionMac), backend.performOcrOnImage, ["/a.png", {}]],
    ["Image Vision OCR with transform", () => performOcrOnImageAction("/a.png", { rotation: 90, flipH: true, flipV: false }, productionMac), backend.performOcrOnImage, ["/a.png", { rotation: 90, flipH: true, flipV: false }]],
  ])("allows %s only through the platform guard", async (_label, action, rawService, args) => {
    rawService.mockResolvedValueOnce("ok");
    await expect(action()).resolves.toBe("ok");
    expect(rawService).toHaveBeenCalledWith(...args);
  });

  it("blocks platform actions before the raw service on unsupported platforms", async () => {
    await expect(
      shareFileMacosAction("sid", 1, {
        build: "production",
        platform: "linux",
      }),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);
    expect(backend.shareFileMacos).not.toHaveBeenCalled();

    await expect(
      performOcrOnImageAction("/a.png", { rotation: 0, flipH: false, flipV: false }, {
        build: "production",
        platform: "windows",
      }),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);
    await expect(
      performOcrOnImageAction("/a.png", {}, {
        build: "production",
        platform: "windows",
      }),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);
    expect(backend.performOcrOnImage).not.toHaveBeenCalled();

    await expect(
      speakTextAction("merhaba", null, {
        build: "production",
        platform: "unknown",
      }),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);
    expect(backend.speakText).not.toHaveBeenCalled();
  });
});

describe("startSignatureInspectionAction (Prompt 11 G2)", () => {
  it("is guarded by the signature_verification feature", async () => {
    const { startSignatureInspectionAction } = await import("./actions.js");
    const { FeatureUnavailableError } = await import("../featureActionGuard.js");
    expect(() =>
      startSignatureInspectionAction("s1", 1, { build: "production", platform: "unknown" }),
    ).toThrow(FeatureUnavailableError);
  });
});

describe("G4/G5 signature settings and LTV actions", () => {
  it("guards settings and trust-anchor commands with signature_settings and LTV commands with ltv", async () => {
    const blocked = { build: "production", platform: "unknown" };
    await expect(actions.getSignatureSettingsAction(blocked)).rejects.toBeInstanceOf(FeatureUnavailableError);
    await expect(
      actions.saveSignatureSettingsAction({ trust: {}, ltv: {} }, blocked),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);
    await expect(
      actions.importTrustAnchorFileAction("/ca.pem", null, blocked),
    ).rejects.toBeInstanceOf(FeatureUnavailableError);
    expect(() =>
      actions.startEnablePadesLtvAction("s1", 1, "/out_ltv.pdf", { addArchiveTimestamp: true }, blocked),
    ).toThrow(FeatureUnavailableError);
    expect(() =>
      actions.startPadesSigningAction("s1", 1, "/k.p12", "pw", "/out.pdf", { padesLevel: "pades_b_t" }, blocked),
    ).toThrow(FeatureUnavailableError);
  });
});

describe("startVerapdfCheckAction (Prompt 12)", () => {
  it("is guarded by the pdf_ua_machine_validation feature", async () => {
    const backendModule = await import("./backend/externalValidation.js");
    const spy = vi.spyOn(backendModule, "startVerapdfCheck");
    const { startVerapdfCheckAction } = await import("./actions.js");
    expect(() =>
      startVerapdfCheckAction("sid", 1, "ua1", { build: "production", platform: "unsupported_os" }),
    ).toThrow(FeatureUnavailableError);
    expect(spy).not.toHaveBeenCalled();
    spy.mockRestore();
  });
});

