import { normalizeSignatureReport } from "../../features/signature/signatureReport.js";
import { callBackend } from "./client.js";
import { runSessionJob } from "./sessionJob.js";

// Read-only signature verification of the session snapshot (Prompt 11 G2/G4/G5). The
// job worker parses the PDF and CMS; only a bounded, typed report comes back.
export function startSignatureInspection(sessionId, expectedContentGeneration) {
  const handle = runSessionJob(sessionId, (jobId) =>
    callBackend("inspectSessionSignatures", {
      jobId,
      sessionId,
      expectedContentGeneration,
    }),
  );
  return Object.freeze({
    jobId: handle.jobId,
    promise: handle.promise.then(normalizeSignatureReport),
    cancel: handle.cancel,
  });
}

// Persistent signature trust & LTV settings (Prompt 11 G4/G5).
export function getSignatureSettings() {
  return callBackend("getSignatureSettings");
}

export function saveSignatureSettings(settings) {
  return callBackend("saveSignatureSettings", { settings });
}

export function importTrustAnchorFile(filePath, label = null) {
  const payload = label !== null && label !== undefined ? { filePath, label } : { filePath };
  return callBackend("importTrustAnchorFile", payload);
}

// Incremental PAdES LTV upgrade (Prompt 11 G5): appends /DSS + /VRI (and optionally
// /DocTimeStamp) to a copy of the session snapshot without mutating the open document.
export function startEnablePadesLtv(
  sessionId,
  expectedContentGeneration,
  targetPath,
  options = null,
) {
  const handle = runSessionJob(sessionId, (jobId) => {
    const payload = {
      jobId,
      sessionId,
      expectedContentGeneration,
      targetPath,
    };
    if (options && options.tsaEndpointId !== undefined) {
      payload.tsaEndpointId = options.tsaEndpointId;
    }
    if (options && typeof options.addArchiveTimestamp === "boolean") {
      payload.addArchiveTimestamp = options.addArchiveTimestamp;
    }
    return callBackend("enableSessionPadesLtv", payload);
  });
  return Object.freeze({
    jobId: handle.jobId,
    promise: handle.promise,
    cancel: handle.cancel,
  });
}
