import { describe, expect, it, vi } from "vitest";
import { createVerapdfCheckController } from "./verapdfCheckController.js";

function fakeState() {
  return {
    calls: [],
    begin() { this.calls.push(["begin"]); },
    complete(report) { this.calls.push(["complete", report]); },
    fail(error) { this.calls.push(["fail", typeof error === "string" ? error : error?.message]); },
    cancelled() { this.calls.push(["cancelled"]); },
    reset() { this.calls.push(["reset"]); },
  };
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const flush = async () => {
  for (let index = 0; index < 4; index += 1) await Promise.resolve();
};

describe("veraPDF check controller (Prompt 12)", () => {
  it("commits a result only for the session and generation it was started for", async () => {
    const state = fakeState();
    const job = deferred();
    const context = { sessionId: "sid", contentGeneration: 1 };
    const cancel = vi.fn();
    const controller = createVerapdfCheckController({
      state,
      startCheck: vi.fn(() => ({ promise: job.promise, cancel })),
      getContext: () => context,
    });
    controller.run("ua1");
    context.contentGeneration = 2;
    controller.reconcileContext();
    expect(cancel).toHaveBeenCalledTimes(1);
    job.resolve({ sessionId: "sid", contentGeneration: 1 });
    await flush();
    expect(state.calls.some(([name]) => name === "complete")).toBe(false);
  });

  it("drops a superseded run and keeps the newest one", async () => {
    const state = fakeState();
    const first = deferred();
    const second = deferred();
    const jobs = [first, second];
    const context = { sessionId: "sid", contentGeneration: 4 };
    const controller = createVerapdfCheckController({
      state,
      startCheck: vi.fn(() => ({ promise: jobs.shift().promise, cancel: vi.fn() })),
      getContext: () => context,
    });
    controller.run("ua1");
    controller.run("ua2");
    first.resolve({ sessionId: "sid", contentGeneration: 4, profile: "ua1" });
    second.resolve({ sessionId: "sid", contentGeneration: 4, profile: "ua2" });
    await flush();
    const completed = state.calls.filter(([name]) => name === "complete");
    expect(completed).toHaveLength(1);
    expect(completed[0][1].profile).toBe("ua2");
  });

  it("reports cancellation as cancelled, not as a failure or a result", async () => {
    const state = fakeState();
    const job = deferred();
    const context = { sessionId: "sid", contentGeneration: 1 };
    const controller = createVerapdfCheckController({
      state,
      startCheck: () => ({ promise: job.promise, cancel: vi.fn() }),
      getContext: () => context,
    });
    controller.run("ua1");
    job.reject(Object.assign(new Error("iptal"), { code: "SESSION_JOB_CANCELLED" }));
    await flush();
    expect(state.calls.at(-1)).toEqual(["cancelled"]);
  });

  it("refuses to start without a document or a profile", () => {
    const state = fakeState();
    const startCheck = vi.fn();
    const context = { sessionId: "", contentGeneration: 0 };
    const controller = createVerapdfCheckController({ state, startCheck, getContext: () => context });
    controller.run("ua1");
    context.sessionId = "sid";
    controller.run(null);
    expect(startCheck).not.toHaveBeenCalled();
    expect(state.calls.map(([name]) => name)).toEqual(["fail", "fail"]);
  });

  it("cancels the running job when destroyed", () => {
    const state = fakeState();
    const cancel = vi.fn();
    const controller = createVerapdfCheckController({
      state,
      startCheck: () => ({ promise: new Promise(() => {}), cancel }),
      getContext: () => ({ sessionId: "sid", contentGeneration: 1 }),
    });
    controller.run("ua2");
    controller.destroy();
    expect(cancel).toHaveBeenCalledTimes(1);
  });
});
