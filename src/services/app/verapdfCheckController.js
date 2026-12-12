// Request lifecycle of the external veraPDF check (Prompt 12): one job at a time; a
// result of a superseded, cancelled or stale request never reaches the state. A change
// of document or generation cancels a running job (the backend kills veraPDF's whole
// process tree).
export function createVerapdfCheckController({ state, startCheck, getContext }) {
  let token = 0;
  let active = null;

  function cancelActive() {
    token += 1;
    const handle = active;
    active = null;
    if (typeof handle?.cancel === "function") {
      try {
        const result = handle.cancel();
        if (typeof result?.catch === "function") result.catch(() => {});
      } catch {
        // Best effort: the job may already be finished.
      }
    }
  }

  function current() {
    return typeof getContext === "function" ? getContext() : {};
  }

  function run(profile) {
    cancelActive();
    const { sessionId, contentGeneration } = current();
    if (!sessionId) {
      state.fail("Harici doğrulama için açık bir PDF gerekir.");
      return;
    }
    if (profile !== "ua1" && profile !== "ua2") {
      state.fail("Önce bir PDF/UA profili seçin.");
      return;
    }
    const mine = ++token;
    state.begin();
    let handle;
    try {
      handle = startCheck(sessionId, contentGeneration, profile);
    } catch (error) {
      if (mine === token) state.fail(error);
      return;
    }
    if (!handle || typeof handle.promise?.then !== "function") {
      state.fail("veraPDF doğrulaması başlatılamadı.");
      return;
    }
    active = handle;
    const stillCurrent = () => {
      const latest = current();
      return (
        mine === token &&
        latest.sessionId === sessionId &&
        latest.contentGeneration === contentGeneration
      );
    };
    handle.promise
      .then((report) => {
        if (!stillCurrent()) return;
        if (report.sessionId !== sessionId || report.contentGeneration !== contentGeneration) return;
        state.complete(report);
      })
      .catch((error) => {
        if (!stillCurrent()) return;
        if (error?.code === "SESSION_JOB_CANCELLED") {
          state.cancelled();
          return;
        }
        state.fail(error);
      })
      .finally(() => {
        if (mine === token) active = null;
      });
  }

  function cancel() {
    const wasRunning = Boolean(active);
    cancelActive();
    if (wasRunning) state.cancelled();
  }

  // The document or its generation changed: a running job is cancelled; a finished
  // report stays and the section marks it stale (state.isStaleFor) instead of showing it.
  function reconcileContext() {
    const { sessionId } = current();
    if (!sessionId) {
      cancelActive();
      state.reset();
      return;
    }
    if (active) cancel();
  }

  function destroy() {
    cancelActive();
    state.reset();
  }

  return Object.freeze({ run, cancel, reconcileContext, destroy });
}
