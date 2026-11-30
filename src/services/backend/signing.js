import { callBackend } from "./client.js";
import { runSessionJob } from "./sessionJob.js";

// PAdES B-B signing (Prompt 11 G3). The password is handed to the backend in exactly one
// call each time and is not stored, logged or returned. Only public data comes back.

export function inspectSigningIdentity(pkcs12Path, password) {
  return callBackend("inspectPkcs12SigningIdentity", { pkcs12Path, password });
}

export function startPadesSigning(
  sessionId,
  expectedContentGeneration,
  pkcs12Path,
  password,
  targetPath,
) {
  const handle = runSessionJob(sessionId, (jobId) =>
    callBackend("createSessionPadesSignature", {
      jobId,
      sessionId,
      expectedContentGeneration,
      pkcs12Path,
      password,
      targetPath,
    }),
  );
  return Object.freeze({
    jobId: handle.jobId,
    promise: handle.promise,
    cancel: handle.cancel,
  });
}
