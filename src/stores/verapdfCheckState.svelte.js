// External veraPDF check state (Prompt 12). A report belongs to the session and
// content generation it was produced for; `isStaleFor` tells the section when the
// document has changed since.
export function createVerapdfCheckState() {
  const state = $state({ isRunning: false, report: null, error: null, cancelled: false });

  return {
    begin() {
      state.isRunning = true;
      state.error = null;
      state.report = null;
      state.cancelled = false;
    },
    complete(report) {
      state.isRunning = false;
      state.error = null;
      state.cancelled = false;
      state.report = report ?? null;
    },
    fail(error) {
      state.isRunning = false;
      state.report = null;
      state.cancelled = false;
      state.error =
        typeof error === "string" ? error : error?.message || "veraPDF doğrulaması tamamlanamadı.";
    },
    cancelled() {
      state.isRunning = false;
      state.report = null;
      state.error = null;
      state.cancelled = true;
    },
    reset() {
      state.isRunning = false;
      state.report = null;
      state.error = null;
      state.cancelled = false;
    },
    isStaleFor(sessionId, contentGeneration) {
      const report = state.report;
      return Boolean(
        report && (report.sessionId !== sessionId || report.contentGeneration !== contentGeneration),
      );
    },
    get isRunning() {
      return state.isRunning;
    },
    get report() {
      return state.report;
    },
    get error() {
      return state.error;
    },
    get wasCancelled() {
      return state.cancelled;
    },
  };
}
