import {
  assertFeatureRunnable,
  guardFeatureAction,
} from "../featureActionGuard.js";
import { getRuntimeFeatureContext } from "../featureRegistry.js";
import { startSensitiveDataScan } from "./backend/redaction.js";
import { startSignatureInspection } from "./backend/signatures.js";
import { startVerapdfCheck } from "./backend/externalValidation.js";
import {
  inspectSigningIdentity,
  listKeychainIdentities,
  startPadesKeychainSigning,
  startPadesSigning,
} from "./backend/signing.js";
import {
  performOcrOnPage,
  shareExternalFileMacos,
  shareFileMacos,
  speakText,
  startContinuityCameraScan,
  stopSpeaking,
} from "./backend/platform.js";

const runtimeContext = (context) => context ?? getRuntimeFeatureContext();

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

// Offline signature verification (Prompt 11 G2): trust is never evaluated (OPTION 1).
export const startSignatureInspectionAction = (
  sessionId,
  expectedContentGeneration,
  context,
) => {
  assertFeatureRunnable("signature_verification", runtimeContext(context));
  return startSignatureInspection(sessionId, expectedContentGeneration);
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

// PAdES B-B invisible approval signing (Prompt 11 G3). No trust, timestamp or LTV claim.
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
  context,
) => {
  assertFeatureRunnable("pades_signing", runtimeContext(context));
  assertFeatureRunnable("pades_signing_keychain", runtimeContext(context));
  return startPadesKeychainSigning(
    sessionId,
    expectedContentGeneration,
    certificateSha256,
    targetPath,
  );
};

export const startPadesSigningAction = (
  sessionId,
  expectedContentGeneration,
  pkcs12Path,
  password,
  targetPath,
  context,
) => {
  assertFeatureRunnable("pades_signing", runtimeContext(context));
  return startPadesSigning(
    sessionId,
    expectedContentGeneration,
    pkcs12Path,
    password,
    targetPath,
  );
};

export const scanSensitiveDataAction = (
  sessionId,
  expectedContentGeneration,
  patterns,
  context,
) => {
  try {
    return startSensitiveDataScanAction(
      sessionId,
      expectedContentGeneration,
      patterns,
      context,
    ).promise;
  } catch (error) {
    return Promise.reject(error);
  }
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

export const stopSpeakingAction = (context) =>
  guardFeatureAction(
    "text_to_speech",
    runtimeContext(context),
    () => stopSpeaking(),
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
