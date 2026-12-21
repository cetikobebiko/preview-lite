import { callBackend } from "./client.js";
import { runSessionJob } from "./sessionJob.js";

// PAdES signing (Prompt 11 G3/G5). The password is handed to the backend in exactly one
// call each time and is not stored, logged or returned. Only public data comes back.

export function inspectSigningIdentity(pkcs12Path, password) {
  return callBackend("inspectPkcs12SigningIdentity", { pkcs12Path, password });
}

// G3b: identities of the macOS Keychain. Listing opens no key and shows no system prompt.
export function listKeychainIdentities() {
  return callBackend("listKeychainSigningIdentities");
}

function applySigningOptions(payload, options) {
  if (!options || typeof options !== "object") return payload;
  if (options.padesLevel !== undefined) {
    payload.padesLevel = options.padesLevel;
  }
  if (options.tsaEndpointId !== undefined) {
    payload.tsaEndpointId = options.tsaEndpointId;
  }
  return payload;
}

export function startPadesKeychainSigning(
  sessionId,
  expectedContentGeneration,
  certificateSha256,
  targetPath,
  options = null,
) {
  const handle = runSessionJob(sessionId, (jobId) =>
    callBackend(
      "createSessionPadesSignatureKeychain",
      applySigningOptions(
        {
          jobId,
          sessionId,
          expectedContentGeneration,
          certificateSha256,
          targetPath,
        },
        options,
      ),
    ),
  );
  return Object.freeze({
    jobId: handle.jobId,
    promise: handle.promise,
    cancel: handle.cancel,
  });
}

export function startPadesSigning(
  sessionId,
  expectedContentGeneration,
  pkcs12Path,
  password,
  targetPath,
  options = null,
) {
  const handle = runSessionJob(sessionId, (jobId) =>
    callBackend(
      "createSessionPadesSignature",
      applySigningOptions(
        {
          jobId,
          sessionId,
          expectedContentGeneration,
          pkcs12Path,
          password,
          targetPath,
        },
        options,
      ),
    ),
  );
  return Object.freeze({
    jobId: handle.jobId,
    promise: handle.promise,
    cancel: handle.cancel,
  });
}
