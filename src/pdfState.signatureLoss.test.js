import { afterEach, describe, expect, it, vi } from "vitest";
import { confirm } from "@tauri-apps/plugin-dialog";
import * as sessionBackend from "./services/backend/session.js";
import * as pdfState from "./pdfState.js";
import { isSignatureLossDeclined } from "./services/signatureLossGuard.js";

vi.mock("@tauri-apps/plugin-dialog", () => ({ confirm: vi.fn() }));
vi.mock("./services/backend/session.js", () => ({
  getSessionFormInfo: vi.fn(async () => ({ form_type: "AcroForm", signature_count: 1 })),
  rotateSessionPage: vi.fn(async () => ({ contentGeneration: 2 })),
  deleteSessionPages: vi.fn(async () => ({ contentGeneration: 2 })),
  reorderSessionPages: vi.fn(async () => ({ contentGeneration: 2 })),
  insertSessionBlankPage: vi.fn(async () => ({ contentGeneration: 2 })),
  addSessionAnnotation: vi.fn(async () => ({ contentGeneration: 2 })),
  addSessionAnnotationReply: vi.fn(async () => ({ contentGeneration: 2 })),
  deleteSessionAnnotation: vi.fn(async () => ({ contentGeneration: 2 })),
  updateSessionMetadata: vi.fn(async () => ({ contentGeneration: 2 })),
  autoTagSession: vi.fn(async () => ({ contentGeneration: 2 })),
  setSessionReadingOrder: vi.fn(async () => ({ contentGeneration: 2 })),
  setSessionPageBoxes: vi.fn(async () => ({ contentGeneration: 2 })),
  importSessionXfdf: vi.fn(async () => ({ contentGeneration: 2 })),
  resetSessionFormFields: vi.fn(async () => ({ snapshot: { contentGeneration: 2 }, resetCount: 1, skippedReadOnlyCount: 0, skippedSignatureCount: 0 })),
  flattenSessionFormFields: vi.fn(async () => ({ snapshot: { contentGeneration: 2 }, flattenedWidgetCount: 1, preservedAnnotationCount: 0, signaturesInvalidated: true })),
}));

afterEach(() => {
  confirm.mockReset();
  vi.clearAllMocks();
});

const runnable = { build: "development", platform: "macos" };
// The guards remember decisions per session, so every case uses its own session id.
const incrementalCases = [
  ["rotatePage", "rotateSessionPage", (id) => pdfState.rotatePage(id, 1, 0, 90)],
  ["insertBlankPage", "insertSessionBlankPage", (id) => pdfState.insertBlankPage(id, 1, 1, 612, 792)],
  ["deletePages", "deleteSessionPages", (id) => pdfState.deletePages(id, 1, [0])],
  ["reorderPages", "reorderSessionPages", (id) => pdfState.reorderPages(id, 1, [1, 0])],
  [
    "addAnnotation",
    "addSessionAnnotation",
    (id) => pdfState.addAnnotation(id, 1, 0, "Highlight", { x: 0, y: 0, width: 0.1, height: 0.1 }, "#ffcc00", null, runnable),
  ],
  [
    "addAnnotationWithOptions",
    "addSessionAnnotation",
    (id) =>
      pdfState.addAnnotation(
        id,
        1,
        0,
        "Stamp",
        { x: 0.1, y: 0.1, width: 0.2, height: 0.1 },
        "#15803d",
        null,
        { stampName: "Approved", opacity: 0.9 },
        runnable,
      ),
  ],
  [
    "addAnnotationReply",
    "addSessionAnnotationReply",
    (id) => pdfState.addAnnotationReply(id, 1, 0, "ag-parent", "Yanıt metni", "Umut", runnable),
  ],
  ["deleteAnnotation", "deleteSessionAnnotation", (id) => pdfState.deleteAnnotation(id, 1, 0, "0", runnable)],
  [
    "updateDocumentMetadata",
    "updateSessionMetadata",
    (id) => pdfState.updateDocumentMetadata(id, 1, { title: "T", author: "A", subject: "S", keywords: "K", creator: "C", producer: "P" }),
  ],
  ["autoTagDocument", "autoTagSession", (id) => pdfState.autoTagDocument(id, 1, " tr ")],
  ["setReadingOrder", "setSessionReadingOrder", (id) => pdfState.setReadingOrder(id, 1, { moves: [], tabs: [{ pageIndex: 0, order: "R" }] })],
  ["setPageBoxes", "setSessionPageBoxes", (id) => pdfState.setPageBoxes(id, 1, { pages: [0], changes: [{ box: "crop", spec: { kind: "clear" } }] })],
  ["importXfdf", "importSessionXfdf", (id) => pdfState.importXfdf(id, 1, "/tmp/comments.fdf")],
];

function expectDeclinedBeforeBackend() {
  return async (name, backend, run) => {
    confirm.mockResolvedValueOnce(false);
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    const error = await run(`declined-${name}`).catch((caught) => caught);
    expect(isSignatureLossDeclined(error)).toBe(true);
    expect(sessionBackend[backend]).not.toHaveBeenCalled();
    expect(errorSpy).not.toHaveBeenCalled();
    errorSpy.mockRestore();
  };
}

describe("incremental mutations on a signed document", () => {
  it.each(incrementalCases)("%s does not reach the backend when the notice is declined", expectDeclinedBeforeBackend());

  it.each(incrementalCases)("%s runs after the notice is accepted", async (name, backend, run) => {
    confirm.mockResolvedValueOnce(true);
    await expect(run(`accepted-${name}`)).resolves.toEqual({ contentGeneration: 2 });
    expect(sessionBackend[backend]).toHaveBeenCalledTimes(1);
    const message = confirm.mock.calls[0][0];
    expect(message).toContain("imzalı içerik korunur");
    expect(message).toContain("değiştirilmiş olarak gösterir");
    expect(message).not.toContain("geçersiz");
  });
});

describe("insertBlankPage", () => {
  it("asks the signed-document notice first and passes the page size through unchanged", async () => {
    confirm.mockResolvedValueOnce(true);
    await pdfState.insertBlankPage("blank-size", 4, 2, 792, 612);
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(confirm.mock.calls[0][0]).toContain("Boş sayfa ekleme");
    expect(sessionBackend.insertSessionBlankPage).toHaveBeenCalledWith("blank-size", 4, 2, 792, 612);
    expect(confirm.mock.invocationCallOrder[0]).toBeLessThan(
      sessionBackend.insertSessionBlankPage.mock.invocationCallOrder[0],
    );
  });
});

describe("one notice per signed session", () => {
  it("asks once and then lets every incremental mutation, reorder included, through", async () => {
    confirm.mockResolvedValue(true);
    await pdfState.rotatePage("shared", 1, 0, 90);
    await pdfState.reorderPages("shared", 2, [1, 0]);
    await pdfState.deletePages("shared", 3, [0]);
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(confirm.mock.calls[0][0]).toContain("imzalı içerik korunur");
  });
});

describe("autoTagDocument", () => {
  it("names the operation in the signed notice and sends only a trimmed, optional language", async () => {
    confirm.mockResolvedValueOnce(true);
    await pdfState.autoTagDocument("auto-tag-language", 3, "  ");
    expect(confirm.mock.calls[0][0]).toContain("Otomatik etiketleme");
    expect(sessionBackend.autoTagSession).toHaveBeenCalledWith("auto-tag-language", 3, {});
    await pdfState.autoTagDocument("auto-tag-language", 4, " en-US ");
    expect(sessionBackend.autoTagSession).toHaveBeenLastCalledWith("auto-tag-language", 4, { language: "en-US" });
  });
});

describe("form reset and flatten signature guards", () => {
  it("guards resetFormFields with incremental/DocMDP P=1 warning and blocks backend on decline", async () => {
    confirm.mockResolvedValueOnce(false);
    const declined = await pdfState.resetFormFields("reset-declined", 1, [], runnable).catch((e) => e);
    expect(isSignatureLossDeclined(declined)).toBe(true);
    expect(sessionBackend.resetSessionFormFields).not.toHaveBeenCalled();

    sessionBackend.getSessionFormInfo.mockResolvedValueOnce({
      form_type: "AcroForm",
      signature_count: 1,
      signatures_forbid_changes: true,
    });
    confirm.mockResolvedValueOnce(true);
    await pdfState.resetFormFields("reset-p1", 1, [], runnable);
    expect(confirm.mock.calls[1][0]).toContain("sertifikayı geçersiz kılar");
    expect(sessionBackend.resetSessionFormFields).toHaveBeenCalledWith("reset-p1", 1, []);
  });

  it("guards flattenFormFields with dedicated full-rewrite signature invalidation warning every time", async () => {
    confirm.mockResolvedValueOnce(false);
    const declined = await pdfState.flattenFormFields("flatten-declined", 1, [], runnable).catch((e) => e);
    expect(isSignatureLossDeclined(declined)).toBe(true);
    expect(sessionBackend.flattenSessionFormFields).not.toHaveBeenCalled();

    confirm.mockResolvedValue(true);
    await pdfState.flattenFormFields("flatten-accepted", 1, [], runnable);
    await pdfState.flattenFormFields("flatten-accepted", 2, [], runnable);
    expect(sessionBackend.flattenSessionFormFields).toHaveBeenCalledTimes(2);
    const message = confirm.mock.calls[1][0];
    expect(message).toContain("belgeyi baştan yazar");
    expect(message).toContain("dijital imzaları geçersiz kılar");
    expect(message).not.toContain("sonuna eklenir");
    // remember: false re-asks on subsequent flattens in the same session (e.g. after undo).
    expect(confirm).toHaveBeenCalledTimes(3);
  });
});
