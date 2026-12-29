import {
  assertFeatureRunnable,
  guardFeatureAction,
} from "../featureActionGuard.js";
import { getRuntimeFeatureContext } from "../featureRegistry.js";
import { startSensitiveDataScan } from "./backend/redaction.js";
import {
  getSignatureSettings,
  importTrustAnchorFile,
  saveSignatureSettings,
  startEnablePadesLtv,
  startSignatureInspection,
} from "./backend/signatures.js";
import { startVerapdfCheck } from "./backend/externalValidation.js";
import {
  inspectSigningIdentity,
  listKeychainIdentities,
  startPadesKeychainSigning,
  startPadesSigning,
} from "./backend/signing.js";
import {
  performOcrOnImage,
  performOcrOnPage,
  shareExternalFileMacos,
  shareFileMacos,
  speakText,
  startContinuityCameraScan,
} from "./backend/platform.js";

const runtimeContext = (context) => context ?? getRuntimeFeatureContext();

function isSigningOptions(value) {
  return Boolean(
    value &&
      typeof value === "object" &&
      ("padesLevel" in value || "tsaEndpointId" in value),
  );
}

function splitSigningArgs(optionsOrContext, maybeContext) {
  if (maybeContext !== undefined) {
    return { options: optionsOrContext ?? null, context: maybeContext };
  }
  if (isSigningOptions(optionsOrContext)) {
    return { options: optionsOrContext, context: undefined };
  }
  return { options: null, context: optionsOrContext };
}

function requiresLtvFeature(options) {
  return Boolean(options?.padesLevel && options.padesLevel !== "pades_b_b");
}

export const startSensitiveDataScanAction = (
  sessionId,
  expectedContentGeneration,
  patterns,
  context,
) => {
  assertFeatureRunnable("sensitive_data_scan", runtimeContext(context));
  return startSensitiveDataScan(
    sessionId,
    expectedContentGeneration,
    patterns,
  );
};

// Signature verification (Prompt 11 G2/G4/G5): cryptographic integrity, trust, timestamp
// and revocation dimensions are reported separately.
export const startSignatureInspectionAction = (
  sessionId,
  expectedContentGeneration,
  context,
) => {
  assertFeatureRunnable("signature_verification", runtimeContext(context));
  return startSignatureInspection(sessionId, expectedContentGeneration);
};

// Persistent signature trust store & TSA/LTV configuration (Prompt 11 G4/G5).
export const getSignatureSettingsAction = (context) =>
  guardFeatureAction("signature_settings", runtimeContext(context), () =>
    getSignatureSettings(),
  );

export const saveSignatureSettingsAction = (settings, context) =>
  guardFeatureAction("signature_settings", runtimeContext(context), () =>
    saveSignatureSettings(settings),
  );

export const importTrustAnchorFileAction = (filePath, label = null, context) =>
  guardFeatureAction("signature_settings", runtimeContext(context), () =>
    importTrustAnchorFile(filePath, label),
  );

// Incremental PAdES LTV upgrade (Prompt 11 G5): appends /DSS + /VRI (and optionally
// /DocTimeStamp) to a copy of the session snapshot.
export const startEnablePadesLtvAction = (
  sessionId,
  expectedContentGeneration,
  targetPath,
  options = null,
  context = undefined,
) => {
  assertFeatureRunnable("ltv", runtimeContext(context));
  return startEnablePadesLtv(
    sessionId,
    expectedContentGeneration,
    targetPath,
    options,
  );
};

// External PDF/UA machine check with the user's veraPDF (Prompt 12, experimental).
// The result never claims conformance; human checks stay outstanding.
export const startVerapdfCheckAction = (
  sessionId,
  expectedContentGeneration,
  profile,
  context,
) => {
  assertFeatureRunnable("pdf_ua_machine_validation", runtimeContext(context));
  return startVerapdfCheck(sessionId, expectedContentGeneration, profile);
};

// PAdES invisible approval signing (Prompt 11 G3/G5).
export const inspectSigningIdentityAction = (pkcs12Path, password, context) =>
  guardFeatureAction("pades_signing", runtimeContext(context), () =>
    inspectSigningIdentity(pkcs12Path, password),
  );

// G3b: macOS Keychain key source; both gates must allow it.
export const listKeychainIdentitiesAction = async (context) => {
  assertFeatureRunnable("pades_signing", runtimeContext(context));
  return guardFeatureAction("pades_signing_keychain", runtimeContext(context), () =>
    listKeychainIdentities(),
  );
};

export const startPadesKeychainSigningAction = (
  sessionId,
  expectedContentGeneration,
  certificateSha256,
  targetPath,
  optionsOrContext,
  maybeContext,
) => {
  const { options, context } = splitSigningArgs(optionsOrContext, maybeContext);
  const ctx = runtimeContext(context);
  assertFeatureRunnable("pades_signing", ctx);
  assertFeatureRunnable("pades_signing_keychain", ctx);
  if (requiresLtvFeature(options)) {
    assertFeatureRunnable("ltv", ctx);
  }
  return startPadesKeychainSigning(
    sessionId,
    expectedContentGeneration,
    certificateSha256,
    targetPath,
    options,
  );
};

export const startPadesSigningAction = (
  sessionId,
  expectedContentGeneration,
  pkcs12Path,
  password,
  targetPath,
  optionsOrContext,
  maybeContext,
) => {
  const { options, context } = splitSigningArgs(optionsOrContext, maybeContext);
  const ctx = runtimeContext(context);
  assertFeatureRunnable("pades_signing", ctx);
  if (requiresLtvFeature(options)) {
    assertFeatureRunnable("ltv", ctx);
  }
  return startPadesSigning(
    sessionId,
    expectedContentGeneration,
    pkcs12Path,
    password,
    targetPath,
    options,
  );
};

export const startContinuityCameraScanAction = (
  sessionId,
  expectedContentGeneration,
  atIndex,
  pageFit,
  context,
) => {
  assertFeatureRunnable("macos_continuity_camera", runtimeContext(context));
  return startContinuityCameraScan(
    sessionId,
    expectedContentGeneration,
    atIndex,
    pageFit,
  );
};

export const speakTextAction = (text, voice, context) =>
  guardFeatureAction(
    "text_to_speech",
    runtimeContext(context),
    () => speakText(text, voice),
  );

export const shareFileMacosAction = (
  sessionId,
  expectedContentGeneration,
  context,
) =>
  guardFeatureAction(
    "macos_share",
    runtimeContext(context),
    () => shareFileMacos(sessionId, expectedContentGeneration),
  );

export const shareExternalFileMacosAction = (path, context) =>
  guardFeatureAction(
    "macos_share",
    runtimeContext(context),
    () => shareExternalFileMacos(path),
  );

export const performOcrOnPageAction = (
  sessionId,
  expectedContentGeneration,
  pageIndex,
  context,
) =>
  guardFeatureAction(
    "macos_vision_ocr",
    runtimeContext(context),
    () => performOcrOnPage(
      sessionId,
      expectedContentGeneration,
      pageIndex,
    ),
  );

export const performOcrOnImageAction = (
  path,
  optionsOrContext = undefined,
  maybeContext = undefined,
) => {
  const isTransformOptions =
    maybeContext !== undefined ||
    (optionsOrContext != null &&
      typeof optionsOrContext === "object" &&
      ("rotation" in optionsOrContext ||
        "flipH" in optionsOrContext ||
        "flipV" in optionsOrContext));
  const options = isTransformOptions ? (optionsOrContext ?? undefined) : undefined;
  const context = isTransformOptions ? maybeContext : optionsOrContext;
  return guardFeatureAction(
    "macos_vision_ocr",
    runtimeContext(context),
    () => performOcrOnImage(path, options),
  );
};
