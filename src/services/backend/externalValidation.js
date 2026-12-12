import { normalizeVerapdfReport } from "../../features/accessibility/verapdfReport.js";
import { callBackend } from "./client.js";
import { runSessionJob } from "./sessionJob.js";

// Prompt 12: the user's own veraPDF checks the job copy of the session snapshot
// against PDF/UA-1 or PDF/UA-2. Only a bounded, typed report comes back.
export function startVerapdfCheck(sessionId, expectedContentGeneration, profile) {
  const handle = runSessionJob(sessionId, (jobId) =>
    callBackend("runSessionVerapdfCheck", {
      jobId,
      sessionId,
      expectedContentGeneration,
      profile,
    }),
  );
  return Object.freeze({
    jobId: handle.jobId,
    promise: handle.promise.then(normalizeVerapdfReport),
    cancel: handle.cancel,
  });
}
