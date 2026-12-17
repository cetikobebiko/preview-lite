import { beforeEach, describe, expect, it, vi } from "vitest";
import { callBackend } from "./client.js";

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

beforeEach(() => {
  invokeMock.mockReset();
  invokeMock.mockResolvedValue({ id: "sid", contentGeneration: 2 });
});

const base = { sessionId: "sid", expectedContentGeneration: 1 };
const crop = (spec) => ({ pages: [0], changes: [{ box: "crop", spec }] });

describe("page-box contracts", () => {
  it("passes edits in the shape `page_boxes::PageBoxEdit` reads", async () => {
    const edit = {
      pages: [0, 2],
      changes: [
        { box: "crop", spec: { kind: "margins", top: 1, right: 2, bottom: 3, left: -4 } },
        { box: "trim", spec: { kind: "normalized", x: 0.1, y: 0.2, width: 0.3, height: 0.4 } },
        { box: "art", spec: { kind: "contentBounds", margin: 6 } },
        { box: "bleed", spec: { kind: "clear" } },
      ],
    };
    await callBackend("setSessionPageBoxes", { ...base, edit });
    expect(invokeMock).toHaveBeenCalledWith("set_session_page_boxes", { ...base, edit });
    const request = { pages: [0], edit };
    await callBackend("getSessionPageBoxes", { ...base, jobId: "job", request });
    expect(invokeMock).toHaveBeenLastCalledWith("get_session_page_boxes", { ...base, jobId: "job", request });
  });

  it("rejects MediaBox, mixed spec fields and malformed page lists before invoking", async () => {
    const rejected = [
      { pages: [0], changes: [{ box: "media", spec: { kind: "clear" } }] },
      crop({ kind: "margins", top: 1, right: 2, bottom: 3 }),
      crop({ kind: "clear", margin: 2 }),
      crop({ kind: "normalized", x: 0.6, y: 0, width: 0.5, height: 0.5 }),
      crop({ kind: "contentBounds", margin: -1 }),
      { pages: [], changes: [{ box: "crop", spec: { kind: "clear" } }] },
      { pages: [1, 1], changes: [{ box: "crop", spec: { kind: "clear" } }] },
      { pages: [0], changes: [] },
      { pages: [0], changes: [{ box: "crop", spec: { kind: "clear" } }, { box: "crop", spec: { kind: "clear" } }] },
      { pages: [0], changes: [{ box: "crop", spec: { kind: "clear" } }], extra: true },
    ];
    for (const edit of rejected) {
      await expect(callBackend("setSessionPageBoxes", { ...base, edit })).rejects.toThrow();
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });
});
