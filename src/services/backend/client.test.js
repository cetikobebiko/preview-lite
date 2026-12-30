import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  BackendCommandError,
  callBackend,
  callBackendProfiled,
  invokeProfiled,
} from "./client.js";
import { encodeRenderFrame } from "./renderFrameTestUtils.js";

const invokeMock = vi.hoisted(() => vi.fn());
const JOB_ID = "00000000-0000-4000-8000-000000000001";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

beforeEach(() => {
  invokeMock.mockReset();
});

describe("validated backend client", () => {
  it("rejects missing required fields before invoke", async () => {
    await expect(
      callBackend("mergeSessionPdfs", {
        jobId: JOB_ID,
        sessionId: "sid",
        expectedContentGeneration: 1,
        additionalPaths: ["/tmp/a.pdf"],
        targetPath: undefined,
      }),
    ).rejects.toMatchObject({
      command: "merge_session_pdfs",
      message: expect.stringContaining("targetPath"),
      cause: expect.any(TypeError),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("rejects unknown top-level and validated nested fields", async () => {
    await expect(
      callBackend("executeDocumentSanitization", {
        jobId: JOB_ID,
        sessionId: "sid",
        expectedContentGeneration: 1,
        targetPath: "/tmp/b.pdf",
        policy: {
          schemaVersion: "sanitization-policy-v1",
          profile: "custom_supported_v1",
          controls: ["incremental_revisions"],
          expectedInspectionVersion: "sanitization-inspection-v1",
          acknowledgements: {
            acknowledgeSignatureInvalidation: false,
            unexpected: true,
          },
        },
      }),
    ).rejects.toMatchObject({
      command: "execute_document_sanitization",
      message: expect.stringContaining("unexpected"),
    });

    await expect(
      callBackend("mergeSessionPdfs", {
        jobId: JOB_ID,
        sessionId: "sid",
        expectedContentGeneration: 1,
        additionalPaths: ["/tmp/a.pdf"],
        targetPath: "/tmp/b.pdf",
        alias: "not allowed",
      }),
    ).rejects.toMatchObject({
      command: "merge_session_pdfs",
      message: expect.stringContaining("alias"),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("removes optional undefined fields and preserves allowed null", async () => {
    invokeMock.mockResolvedValueOnce("ok");
    await callBackend("printSessionPdf", {
      jobId: JOB_ID,
      sessionId: "sid",
      expectedContentGeneration: 1,
      pageRange: null,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("print_session_pdf", {
      jobId: JOB_ID,
      sessionId: "sid",
      expectedContentGeneration: 1,
      pageRange: null,
    });
  });

  it("validates printSessionPdf labels layout, duplex, and paper bounds before invoke", async () => {
    const base = {
      jobId: JOB_ID,
      sessionId: "sid",
      expectedContentGeneration: 1,
      pageRange: [0, 1],
    };
    const validLabelsMode = {
      kind: "labels",
      columns: 2,
      rows: 7,
      marginTopPoints: 42.94,
      marginBottomPoints: 42.94,
      marginLeftPoints: 13.18,
      marginRightPoints: 13.18,
      horizontalGapPoints: 7.09,
      verticalGapPoints: 0,
      order: "horizontal",
      fill: "per_page",
      startPosition: 1,
      border: false,
      autoRotate: true,
    };

    invokeMock.mockResolvedValue("ok");
    await callBackend("printSessionPdf", {
      ...base,
      layout: { paper: "A4", orientation: "auto", mode: validLabelsMode },
    });
    await callBackend("printSessionPdf", {
      ...base,
      layout: {
        paper: "4 x 6 in label (101.6 x 152.4 mm)",
        orientation: "portrait",
        mode: {
          kind: "labels",
          columns: 1,
          rows: 1,
          marginTopPoints: 0,
          marginBottomPoints: 0,
          marginLeftPoints: 0,
          marginRightPoints: 0,
          horizontalGapPoints: 0,
          verticalGapPoints: 0,
          order: "vertical_reversed",
          fill: "repeat_sheet",
        },
      },
    });
    await callBackend("printSessionPdf", {
      ...base,
      layout: { paper: "US Letter", orientation: "landscape", duplex: "short_edge", mode: { kind: "fit" } },
    });
    expect(invokeMock).toHaveBeenCalledTimes(3);
    invokeMock.mockReset();

    const invalidLayouts = [
      [{ paper: "B7", orientation: "auto", mode: { kind: "fit" } }, "expected one of"],
      [{ paper: "A4", orientation: "auto", duplex: "both", mode: { kind: "fit" } }, "expected one of: off, long_edge, short_edge"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, columns: 0 } }, "expected value >= 1"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, columns: 21 } }, "expected value <= 20"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, rows: 41 } }, "expected value <= 40"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, columns: 16, rows: 17 } }, "columns * rows must be <= 256"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, marginTopPoints: -1 } }, "expected value >= 0"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, horizontalGapPoints: -0.5 } }, "expected value >= 0"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, order: "cut_stack" } }, "labels order must be one of"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, fill: "tile" } }, "expected one of: per_page, repeat_sheet"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, startPosition: 0 } }, "expected value >= 1"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, startPosition: 15 } }, "startPosition must be between 1 and 14"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, marginLeftPoints: 300, marginRightPoints: 300 } }, ">= 12 points"],
      // `auto` keeps A4 portrait (595.28 x 841.89 pt), so 585 pt horizontal margin shrinks cell width below 12 pt even if landscape would fit.
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, columns: 1, rows: 1, marginLeftPoints: 292, marginRightPoints: 292, horizontalGapPoints: 0, verticalGapPoints: 0 } }, ">= 12 points"],
      [{ paper: "A4", orientation: "auto", mode: { ...validLabelsMode, perSheet: 4 } }, "only allowed optional fields"],
      [{ paper: "A4", orientation: "auto", mode: { kind: "fit", columns: 2 } }, "only allowed optional fields"],
    ];

    for (const [layout, message] of invalidLayouts) {
      await expect(
        callBackend("printSessionPdf", { ...base, layout }),
      ).rejects.toMatchObject({
        command: "print_session_pdf",
        message: expect.stringContaining(message),
      });
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("rejects null for non-Option fields and malformed tuples", async () => {
    await expect(
      callBackend("getSessionPageCount", {
        sessionId: null,
        expectedContentGeneration: 1,
      }),
    ).rejects.toMatchObject({
      command: "get_session_page_count",
      message: expect.stringContaining("null is not allowed"),
    });

    await expect(
      callBackend("splitSessionPdf", {
        jobId: JOB_ID,
        sessionId: "sid",
        expectedContentGeneration: 1,
        ranges: [[0, 1, 2]],
        outputDir: "/tmp",
        overwrite: false,
      }),
    ).rejects.toMatchObject({
      command: "split_session_pdf",
      message: expect.stringContaining("tuple of length 2"),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates splitSessionPdfBySize maxBytes bounds and payload fields before invoke", async () => {
    const base = {
      jobId: JOB_ID,
      sessionId: "sid",
      expectedContentGeneration: 1,
      outputDir: "/tmp",
      overwrite: false,
    };
    invokeMock.mockResolvedValue("ok");
    await callBackend("splitSessionPdfBySize", { ...base, maxBytes: 10 * 1024 });
    await callBackend("splitSessionPdfBySize", { ...base, maxBytes: 2 * 1024 * 1024 * 1024, overwrite: true });
    expect(invokeMock).toHaveBeenCalledTimes(2);
    invokeMock.mockReset();

    for (const [payload, message] of [
      [{ ...base, maxBytes: 10 * 1024 - 1 }, "expected value >= 10240"],
      [{ ...base, maxBytes: 2 * 1024 * 1024 * 1024 + 1 }, "expected value <= 2147483648"],
      [{ ...base, maxBytes: 0 }, "expected value >= 10240"],
      [{ ...base, maxBytes: 10_240.5 }, "expected integer"],
      [{ ...base, maxBytes: null }, "null is not allowed"],
      [{ ...base, maxBytes: 10_240, extra: true }, "extra: unknown field"],
    ]) {
      await expect(callBackend("splitSessionPdfBySize", payload)).rejects.toMatchObject({
        command: "split_session_pdf_by_size",
        message: expect.stringContaining(message),
      });
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("rejects integer values outside the Rust type range", async () => {
    await expect(
      callBackend("renderSessionThumbnail", {
        sessionId: "document",
        pageIndex: 4_294_967_296,
        targetWidth: 180,
        contentGeneration: 1,
        requestId: "request",
        scope: "sidebar_thumbnail",
      }),
    ).rejects.toMatchObject({
      command: "render_session_thumbnail",
      message: expect.stringContaining("4294967295"),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it.each([
    ["generation", { contentGeneration: Number.MAX_SAFE_INTEGER + 1 }, "9007199254740991"],
    ["request ID length", { requestId: "r".repeat(129) }, "string length <= 128"],
    ["scope enum", { scope: "unknown" }, "expected one of"],
    ["target width maximum", { targetWidth: 16_385 }, "16384"],
  ])("rejects render boundary: %s", async (_label, override, message) => {
    await expect(
      callBackend("renderSessionThumbnail", {
        sessionId: "document",
        pageIndex: 0,
        targetWidth: 180,
        contentGeneration: 1,
        requestId: "request",
        scope: "sidebar_thumbnail",
        ...override,
      }),
    ).rejects.toMatchObject({
      command: "render_session_thumbnail",
      message: expect.stringContaining(message),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("enforces scale, rotation and thumbnail consumer boundaries", async () => {
    const base = {
      sessionId: "document",
      pageIndex: 0,
      scale: 1,
      rotation: 0,
      contentGeneration: 1,
      requestId: "request",
    };
    await expect(
      callBackend("renderSessionPage", { ...base, scale: 16.01 }),
    ).rejects.toMatchObject({ message: expect.stringContaining("16") });
    await expect(
      callBackend("renderSessionPage", { ...base, rotation: 45 }),
    ).rejects.toMatchObject({ message: expect.stringContaining("rotation") });
    await expect(
      callBackend("renderSessionThumbnail", {
        sessionId: base.sessionId,
        pageIndex: base.pageIndex,
        targetWidth: 180,
        contentGeneration: base.contentGeneration,
        requestId: base.requestId,
        scope: "main_page",
      }),
    ).rejects.toMatchObject({ message: expect.stringContaining("thumbnail consumer") });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("accepts only unit-square display-space annotation rects", async () => {
    const base = {
      sessionId: "document",
      expectedContentGeneration: 1,
      pageIndex: 0,
      annotType: "Highlight",
      color: "#FFCC00",
    };
    invokeMock.mockResolvedValue({});
    await callBackend("addSessionAnnotation", {
      ...base,
      normalizedRect: { x: 0.25, y: 0.5, width: 0.75, height: 0.5 },
    });
    expect(invokeMock).toHaveBeenCalledWith("add_session_annotation", {
      ...base,
      normalizedRect: { x: 0.25, y: 0.5, width: 0.75, height: 0.5 },
    });
    invokeMock.mockReset();

    for (const [normalizedRect, field] of [
      // Eski sözleşmenin PDF point değerleri.
      [{ x: 100, y: 500, width: 50, height: 20 }, "x"],
      [{ x: -0.1, y: 0.1, width: 0.2, height: 0.2 }, "x"],
      [{ x: 0.1, y: 0.1, width: 0, height: 0.2 }, "width"],
      [{ x: 0.9, y: 0.1, width: 0.2, height: 0.2 }, "unit page square"],
      [{ x: 0.1, y: 0.9, width: 0.2, height: 0.2 }, "unit page square"],
    ]) {
      await expect(
        callBackend("addSessionAnnotation", { ...base, normalizedRect }),
      ).rejects.toMatchObject({ message: expect.stringContaining(field) });
    }
    await expect(
      callBackend("addSessionAnnotation", {
        ...base,
        rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.2 },
      }),
    ).rejects.toMatchObject({ message: expect.stringContaining("rect: unknown field") });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates Madde 17 annotation types, options bounds, and IRT replies", async () => {
    const base = {
      sessionId: "document",
      expectedContentGeneration: 1,
      pageIndex: 0,
      normalizedRect: { x: 0.1, y: 0.1, width: 0.3, height: 0.2 },
      color: "#2563EB",
    };
    invokeMock.mockResolvedValue({ id: "document", contentGeneration: 2 });

    await callBackend("addSessionAnnotation", {
      ...base,
      annotType: "Line",
      contents: null,
      options: {
        points: [{ x: 0.1, y: 0.2 }, { x: 0.4, y: 0.2 }],
        strokeWidth: 2.5,
        opacity: 0.85,
        author: "Umut",
      },
    });
    await callBackend("addSessionAnnotation", {
      ...base,
      annotType: "Arrow",
      options: {
        points: [{ x: 0.1, y: 0.1 }, { x: 0.4, y: 0.3 }],
        strokeWidth: 3,
        lineEnding: "OpenArrow",
      },
    });
    await callBackend("addSessionAnnotation", {
      ...base,
      annotType: "Polygon",
      options: {
        points: [{ x: 0.1, y: 0.1 }, { x: 0.4, y: 0.1 }, { x: 0.25, y: 0.3 }],
        fillColor: "#FEF08A",
        strokeWidth: 1.5,
        opacity: 0.7,
      },
    });
    await callBackend("addSessionAnnotation", {
      ...base,
      annotType: "FreeText",
      contents: "İğne, Şişe, Çığlık, Özgür Ülke",
      options: { fontSize: 14, fillColor: "", opacity: 1 },
    });
    await callBackend("addSessionAnnotation", {
      ...base,
      annotType: "Stamp",
      options: { stampName: "Confidential", opacity: 0.9 },
    });
    await callBackend("addSessionAnnotationReply", {
      sessionId: "document",
      expectedContentGeneration: 1,
      pageIndex: 0,
      parentAnnotId: "ag-1234",
      contents: "Katılıyorum, güncellendi.",
      author: "Denetçi",
    });
    expect(invokeMock).toHaveBeenCalledTimes(6);
    invokeMock.mockReset();

    const invalidAnnotations = [
      [{ ...base, annotType: "Popup" }, "expected one of"],
      [{ ...base, annotType: "Highlight", color: "red" }, "color"],
      [{ ...base, annotType: "Highlight", color: "#GGGGGG" }, "color must be #RRGGBB"],
      [{ ...base, annotType: "Line" }, "exactly 2 points"],
      [{ ...base, annotType: "Arrow", options: { points: [{ x: 0.1, y: 0.1 }] } }, "exactly 2 points"],
      [{ ...base, annotType: "Polygon", options: { points: [{ x: 0.1, y: 0.1 }, { x: 0.2, y: 0.2 }] } }, "3 to 256"],
      [
        {
          ...base,
          annotType: "Polygon",
          options: { points: Array.from({ length: 257 }, (_, i) => ({ x: i / 300, y: 0.1 })) },
        },
        "at most 256",
      ],
      [{ ...base, annotType: "Square", options: { points: [{ x: 0.1, y: 0.1 }, { x: 0.2, y: 0.2 }] } }, "only allowed for Line"],
      [{ ...base, annotType: "Line", options: { points: [{ x: 0.1, y: 0.1 }, { x: 0.2, y: 0.2 }], lineEnding: "ClosedArrow" } }, "only allowed for Arrow"],
      [{ ...base, annotType: "Arrow", options: { points: [{ x: 0.1, y: 0.1 }, { x: 0.2, y: 0.2 }], lineEnding: "Diamond" } }, "expected one of"],
      [{ ...base, annotType: "Line", options: { points: [{ x: 0.1, y: 0.1 }, { x: 0.2, y: 0.2 }], fontSize: 12 } }, "only allowed for FreeText"],
      [{ ...base, annotType: "FreeText", contents: "   " }, "non-empty contents"],
      [{ ...base, annotType: "FreeText", contents: "abc\u0007def" }, "control characters"],
      [{ ...base, annotType: "FreeText", contents: "a".repeat(32_769) }, "32768"],
      [{ ...base, annotType: "FreeText", contents: "ok", options: { fontSize: 5 } }, "fontSize"],
      [{ ...base, annotType: "FreeText", contents: "ok", options: { fontSize: 73 } }, "fontSize"],
      [{ ...base, annotType: "Stamp" }, "options.stampName"],
      [{ ...base, annotType: "Stamp", options: { stampName: "CustomStamp" } }, "expected one of"],
      [{ ...base, annotType: "Highlight", options: { stampName: "Approved" } }, "only allowed for Stamp"],
      [{ ...base, annotType: "Highlight", options: { strokeWidth: 0.4 } }, "strokeWidth"],
      [{ ...base, annotType: "Highlight", options: { strokeWidth: 25 } }, "strokeWidth"],
      [{ ...base, annotType: "Highlight", options: { opacity: 0.04 } }, "opacity"],
      [{ ...base, annotType: "Highlight", options: { fillColor: "#12345G" } }, "fillColor"],
      [{ ...base, annotType: "Highlight", options: { author: "bad\nauthor" } }, "control characters"],
      [{ ...base, annotType: "Highlight", options: { author: "a".repeat(256) } }, "255"],
      [{ ...base, annotType: "Highlight", options: { unexpected: 1 } }, "unknown field"],
    ];
    for (const [payload, message] of invalidAnnotations) {
      await expect(callBackend("addSessionAnnotation", payload)).rejects.toMatchObject({
        command: "add_session_annotation",
        message: expect.stringContaining(message),
      });
    }

    const replyBase = {
      sessionId: "document",
      expectedContentGeneration: 1,
      pageIndex: 0,
      parentAnnotId: "0",
      contents: "Yanıt",
    };
    for (const [payload, message] of [
      [{ ...replyBase, parentAnnotId: "   " }, "parentAnnotId"],
      [{ ...replyBase, contents: "   " }, "contents"],
      [{ ...replyBase, contents: "bad\u0000text" }, "control characters"],
      [{ ...replyBase, contents: "x".repeat(32_769) }, "32768"],
      [{ ...replyBase, author: "bad\tauthor" }, "control characters"],
      [{ ...replyBase, author: "x".repeat(256) }, "255"],
      [{ ...replyBase, extra: true }, "unknown field"],
    ]) {
      await expect(callBackend("addSessionAnnotationReply", payload)).rejects.toMatchObject({
        command: "add_session_annotation_reply",
        message: expect.stringContaining(message),
      });
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates form authoring ops before invoking the backend", async () => {
    const base = { sessionId: "document", expectedContentGeneration: 2 };
    const rect = { x: 0.1, y: 0.1, width: 0.2, height: 0.05 };
    const ops = [
      { op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "radio", group: "G", export: "A" }, name: null },
      { op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "list", options: ["a"], multi: true } },
      { op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "push_button", caption: "Gönder" }, name: null },
      { op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "signature" }, name: null },
      { op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "date", format: "dd.mm.yyyy" }, name: null },
      { op: "move", pageIndex: 0, annotIndex: 1, fieldName: "x", normalizedRect: rect },
      {
        op: "set_props",
        pageIndex: 0,
        annotIndex: 2,
        fieldName: "y",
        props: {
          required: true,
          maxLen: 4,
          caption: "Tamam",
          dateFormat: "yyyy-mm-dd",
          appearance: {
            borderColor: "#808080",
            fillColor: "",
            borderWidth: 1.5,
            borderStyle: "dashed",
            fontFamily: "TiRo",
            fontSize: 0,
            textColor: "#112233",
          },
        },
      },
      { op: "delete", pageIndex: 0, annotIndex: 3, fieldName: "z" },
      { op: "duplicate", pageIndex: 0, annotIndex: 4, fieldName: "d", targetPages: [1, 2], naming: "unique" },
      { op: "set_page_tab_order", pageIndex: 0, tabOrder: "R" },
      { op: "set_page_tab_order", pageIndex: 1, tabOrder: null },
      { op: "reorder_page_widgets", pageIndex: 0, widgetAnnotIndices: [2, 1, 0] },
    ];
    invokeMock.mockResolvedValue({});
    await callBackend("authorSessionFormFields", { ...base, ops });
    expect(invokeMock).toHaveBeenCalledWith("author_session_form_fields", { ...base, ops });
    await callBackend("getSessionPageTabOrder", { ...base, pageIndex: 0 });
    expect(invokeMock).toHaveBeenLastCalledWith("get_session_page_tab_order", { ...base, pageIndex: 0 });
    invokeMock.mockReset();

    for (const [op, message] of [
      [{ op: "add", pageIndex: 0, field: { kind: "checkbox" } }, "exactly: normalizedRect, field"],
      [{ op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "checkbox", multiline: true } }, "nothing else"],
      [{ op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "radio", group: "G" } }, "group, export"],
      [{ op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "push_button", caption: "bad\nline" } }, "control"],
      [{ op: "add", pageIndex: 0, normalizedRect: rect, field: { kind: "date", format: "dd.mm.yyyy;alert(1)" } }, "ASCII"],
      [{ op: "set_props", pageIndex: 0, annotIndex: 1, fieldName: "x", props: { appearance: { borderColor: "red" } } }, "borderColor"],
      [{ op: "set_props", pageIndex: 0, annotIndex: 1, fieldName: "x", props: { appearance: { fontSize: 2 } } }, "fontSize"],
      [{ op: "set_props", pageIndex: 0, annotIndex: 1, fieldName: "x", props: { appearance: { textColor: "#12345G" } } }, "textColor"],
      [{ op: "duplicate", pageIndex: 0, annotIndex: 1, fieldName: "x", targetPages: [], naming: "unique" }, "not be empty"],
      [{ op: "duplicate", pageIndex: 1, annotIndex: 1, fieldName: "x", targetPages: [1, 2], naming: "unique" }, "source pageIndex"],
      [{ op: "duplicate", pageIndex: 0, annotIndex: 1, fieldName: "x", targetPages: [1, 1], naming: "unique" }, "duplicates"],
      [{ op: "set_page_tab_order", pageIndex: 0 }, "exactly: tabOrder"],
      [{ op: "set_page_tab_order", pageIndex: 0, tabOrder: "X" }, "expected one of"],
      [{ op: "reorder_page_widgets", pageIndex: 0, widgetAnnotIndices: [] }, "not be empty"],
      [{ op: "reorder_page_widgets", pageIndex: 0, widgetAnnotIndices: [1, 1] }, "duplicates"],
      [{ op: "delete", pageIndex: 0, annotIndex: 1, fieldName: "x", normalizedRect: rect }, "exactly: annotIndex, fieldName"],
      [{ op: "move", pageIndex: 0, annotIndex: 1, fieldName: "x" }, "normalizedRect"],
      [{ op: "rename", pageIndex: 0 }, "op"],
    ]) {
      await expect(
        callBackend("authorSessionFormFields", { ...base, ops: [op] }),
      ).rejects.toMatchObject({ message: expect.stringContaining(message) });
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("sends form field detection pages as u32 indices", async () => {
    const base = { sessionId: "document", expectedContentGeneration: 2 };
    invokeMock.mockResolvedValue({});
    await callBackend("detectSessionFormFields", { ...base, pages: [] });
    expect(invokeMock).toHaveBeenCalledWith("detect_session_form_fields", { ...base, pages: [] });
    invokeMock.mockReset();
    for (const pages of [[-1], [1.5], ["0"], null]) {
      await expect(callBackend("detectSessionFormFields", { ...base, pages })).rejects.toThrow();
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates optimizer settings before invoking the backend", async () => {
    const images = { downsample: true, targetPpi: 150, abovePpi: 225, compression: { kind: "jpeg", quality: 60 } };
    const settings = {
      color: images,
      gray: { ...images, compression: { kind: "flate" } },
      removeUnusedXobjects: true,
      discardThumbnails: true,
      discardAlternateImages: true,
      flateUnencoded: true,
      objectStreams: true,
    };
    const base = { jobId: JOB_ID, sessionId: "document", expectedContentGeneration: 2, targetPath: "/tmp/out.pdf" };
    invokeMock.mockResolvedValue({ status: "completed", value: {} });
    await callBackend("saveSessionOptimizedCopy", { ...base, settings });
    expect(invokeMock).toHaveBeenCalledWith("save_session_optimized_copy", { ...base, settings });
    invokeMock.mockReset();

    for (const [bad, message] of [
      [{ ...settings, color: { ...images, targetPpi: 5 } }, "targetPpi"],
      [{ ...settings, color: { ...images, compression: { kind: "jpeg" } } }, "quality"],
      [{ ...settings, gray: { ...images, compression: { kind: "flate", quality: 60 } } }, "quality"],
      [{ ...settings, color: { ...images, compression: { kind: "jpeg", quality: 60.5 } } }, "quality"],
      [{ ...settings, lzwToFlate: true }, "lzwToFlate"],
    ]) {
      await expect(
        callBackend("saveSessionOptimizedCopy", { ...base, settings: bad }),
      ).rejects.toMatchObject({ message: expect.stringContaining(message) });
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates form fill edits by kind before invoking the backend", async () => {
    const base = { sessionId: "document", expectedContentGeneration: 4 };
    const edits = [
      { pageIndex: 0, annotIndex: 1, fieldName: "name", kind: "text", text: "Ada" },
      { pageIndex: 0, annotIndex: 2, fieldName: "agree", kind: "checkbox", checked: true },
      { pageIndex: 1, annotIndex: 0, fieldName: "color", kind: "radio" },
      { pageIndex: 1, annotIndex: 3, fieldName: "langs", kind: "choice", selected: [0, 2] },
    ];
    invokeMock.mockResolvedValue({});
    await callBackend("fillSessionFormFields", { ...base, edits });
    expect(invokeMock).toHaveBeenCalledWith("fill_session_form_fields", { ...base, edits });
    invokeMock.mockReset();

    for (const [edit, message] of [
      [{ pageIndex: 0, annotIndex: 1, fieldName: "name", kind: "text" }, "exactly: text"],
      [{ pageIndex: 0, annotIndex: 1, fieldName: "name", kind: "text", text: "a", checked: true }, "exactly: text"],
      [{ pageIndex: 0, annotIndex: 1, fieldName: "color", kind: "radio", checked: true }, "no value"],
      [{ pageIndex: 0, annotIndex: 1, fieldName: "", kind: "text", text: "a" }, "fieldName"],
      [{ pageIndex: 0, annotIndex: -1, fieldName: "a", kind: "text", text: "a" }, "annotIndex"],
      [{ pageIndex: 0, annotIndex: 1, fieldName: "a", kind: "date", text: "a" }, "kind"],
    ]) {
      await expect(
        callBackend("fillSessionFormFields", { ...base, edits: [edit] }),
      ).rejects.toMatchObject({ message: expect.stringContaining(message) });
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates exportSessionXfdf optional format and importSessionXfdf payloads before invoking", async () => {
    const base = {
      jobId: JOB_ID,
      sessionId: "doc",
      expectedContentGeneration: 2,
      includeComments: true,
      includeFields: true,
      targetPath: "/tmp/out.xfdf",
    };
    invokeMock.mockResolvedValue({ status: "completed", value: null });

    await callBackend("exportSessionXfdf", base);
    expect(invokeMock).toHaveBeenLastCalledWith("export_session_xfdf", base);

    await callBackend("exportSessionXfdf", { ...base, format: "xfdf" });
    expect(invokeMock).toHaveBeenLastCalledWith("export_session_xfdf", { ...base, format: "xfdf" });

    await callBackend("exportSessionXfdf", { ...base, targetPath: "/tmp/out.fdf", format: "fdf" });
    expect(invokeMock).toHaveBeenLastCalledWith("export_session_xfdf", {
      ...base,
      targetPath: "/tmp/out.fdf",
      format: "fdf",
    });

    await callBackend("importSessionXfdf", {
      sessionId: "doc",
      expectedContentGeneration: 2,
      sourcePath: "/tmp/in.fdf",
    });
    expect(invokeMock).toHaveBeenLastCalledWith("import_session_xfdf", {
      sessionId: "doc",
      expectedContentGeneration: 2,
      sourcePath: "/tmp/in.fdf",
    });

    invokeMock.mockReset();

    await expect(
      callBackend("exportSessionXfdf", { ...base, format: "xml" }),
    ).rejects.toMatchObject({
      command: "export_session_xfdf",
      message: expect.stringContaining("expected one of: xfdf, fdf"),
    });
    await expect(
      callBackend("exportSessionXfdf", { ...base, format: null }),
    ).rejects.toMatchObject({
      command: "export_session_xfdf",
      message: expect.stringContaining("null is not allowed"),
    });
    await expect(
      callBackend("importSessionXfdf", {
        sessionId: "doc",
        expectedContentGeneration: 2,
        sourcePath: "/tmp/in.fdf",
        format: "fdf",
      }),
    ).rejects.toMatchObject({
      command: "import_session_xfdf",
      message: expect.stringContaining("format: unknown field"),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates resetSessionFormFields and flattenSessionFormFields payloads before invoking the backend", async () => {
    invokeMock.mockResolvedValue({});
    await callBackend("resetSessionFormFields", {
      sessionId: "doc",
      expectedContentGeneration: 2,
      pages: [0, 1],
    });
    expect(invokeMock).toHaveBeenCalledWith("reset_session_form_fields", {
      sessionId: "doc",
      expectedContentGeneration: 2,
      pages: [0, 1],
    });
    await callBackend("flattenSessionFormFields", {
      sessionId: "doc",
      expectedContentGeneration: 3,
      pages: [],
    });
    expect(invokeMock).toHaveBeenCalledWith("flatten_session_form_fields", {
      sessionId: "doc",
      expectedContentGeneration: 3,
      pages: [],
    });
    invokeMock.mockReset();

    await expect(
      callBackend("resetSessionFormFields", {
        sessionId: "doc",
        expectedContentGeneration: 2,
        pages: [-1],
      }),
    ).rejects.toMatchObject({ message: expect.stringContaining("pages[0]") });
    await expect(
      callBackend("flattenSessionFormFields", {
        sessionId: "doc",
        expectedContentGeneration: 2,
        pages: [],
        extra: true,
      }),
    ).rejects.toMatchObject({ message: expect.stringContaining("extra") });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("requires a valid session identifier and allows idempotent deactivation", async () => {
    await expect(
      callBackend("setActiveSessionRenderDocument", {
        sessionId: 42,
        contentGeneration: 1,
      }),
    ).rejects.toMatchObject({
      command: "set_active_session_render_document",
      message: expect.stringContaining("expected string"),
    });
    expect(invokeMock).not.toHaveBeenCalled();

    invokeMock.mockResolvedValueOnce({ changed: false });
    await expect(
      callBackend("setActiveSessionRenderDocument", {
        sessionId: null,
        contentGeneration: 2,
      }),
    ).resolves.toEqual({ changed: false });
  });

  it("enforces required nested fields and rejects unknown nested metadata fields", async () => {
    await expect(
      callBackend("updateSessionMetadata", {
        sessionId: "sid",
        expectedContentGeneration: 1,
        metadata: {
          title: "Title",
          author: "Author",
          subject: "Subject",
        },
      }),
    ).rejects.toMatchObject({
      command: "update_session_metadata",
      message: expect.stringContaining("metadata.keywords"),
    });

    await expect(
      callBackend("updateSessionMetadata", {
        sessionId: "sid",
        expectedContentGeneration: 1,
        metadata: {
          title: "Title",
          author: "Author",
          subject: "Subject",
          keywords: "keywords",
        },
      }),
    ).rejects.toMatchObject({
      command: "update_session_metadata",
      message: expect.stringContaining("metadata.creator"),
    });

    await expect(
      callBackend("updateSessionMetadata", {
        sessionId: "sid",
        expectedContentGeneration: 1,
        metadata: {
          title: "Title",
          author: "Author",
          subject: "Subject",
          keywords: "keywords",
          creator: "Creator",
        },
      }),
    ).rejects.toMatchObject({
      command: "update_session_metadata",
      message: expect.stringContaining("metadata.producer"),
    });

    await expect(
      callBackend("updateSessionMetadata", {
        sessionId: "sid",
        expectedContentGeneration: 1,
        metadata: {
          title: "Title",
          author: "Author",
          subject: "Subject",
          keywords: "keywords",
          creator: "Creator",
          producer: "Producer",
          unsupported: true,
        },
      }),
    ).rejects.toMatchObject({
      command: "update_session_metadata",
      message: expect.stringContaining("unsupported"),
    });
    expect(invokeMock).not.toHaveBeenCalled();

    const validMetadata = {
      title: "Title",
      author: "Author",
      subject: "Subject",
      keywords: "keywords",
      creator: "Creator",
      producer: "Producer",
    };
    invokeMock.mockResolvedValueOnce({ id: "sid", contentGeneration: 2 });
    await expect(
      callBackend("updateSessionMetadata", {
        sessionId: "sid",
        expectedContentGeneration: 1,
        metadata: validMetadata,
      }),
    ).resolves.toEqual({ id: "sid", contentGeneration: 2 });
    expect(invokeMock).toHaveBeenCalledWith("update_session_metadata", {
      sessionId: "sid",
      expectedContentGeneration: 1,
      metadata: validMetadata,
    });
  });

  it.each([
    ["backend string", "backend string"],
    [new Error("backend Error"), "backend Error"],
    [{ message: "backend object", code: 500 }, "backend object"],
  ])("normalizes transport failures without losing cause", async (cause, message) => {
    invokeMock.mockRejectedValueOnce(cause);

    const error = await callBackend("getSessionPageCount", {
      sessionId: "sid",
      expectedContentGeneration: 1,
    }).catch((caught) => caught);

    expect(error).toBeInstanceOf(BackendCommandError);
    expect(error).toMatchObject({
      command: "get_session_page_count",
      message,
      cause,
    });
  });

  it("does not wrap an already normalized error again", async () => {
    const normalized = new BackendCommandError(
      "get_session_page_count",
      "already normalized",
      "original",
    );
    invokeMock.mockRejectedValueOnce(normalized);

    const caught = await callBackend("getSessionPageCount", {
      sessionId: "sid",
      expectedContentGeneration: 1,
    }).catch((error) => error);

    expect(caught).toBe(normalized);
  });

  it.each([
    "PDFIUM_WORKER_UNAVAILABLE",
    "PDFIUM_WORKER_SPAWN_FAILED",
    "PDFIUM_WORKER_INTERNAL",
    "PDFIUM_WORKER_LOAD_FAILED",
    "PDFIUM_WORKER_RENDER_FAILED",
    "PDFIUM_WORKER_CRASHED",
    "PDFIUM_WORKER_TIMEOUT",
    "PDFIUM_WORKER_PROTOCOL_MISMATCH",
    "PDFIUM_WORKER_MESSAGE_TOO_LARGE",
    "PDFIUM_DOCUMENT_QUARANTINED",
    "PDFIUM_PAGE_QUARANTINED",
  ])("preserves typed worker failure code and message: %s", async (code) => {
    const cause = {
      code,
      message: "Belge güvenli şekilde işlenemedi; işlem tamamlanmadı.",
    };
    invokeMock.mockRejectedValueOnce(cause);

    const caught = await callBackend("getSessionPageCount", {
      sessionId: "sid",
      expectedContentGeneration: 1,
    }).catch((error) => error);

    expect(caught).toMatchObject({
      command: "get_session_page_count",
      code,
      message: cause.message,
      cause,
    });
    expect(caught.toString()).toContain(
      "Belge güvenli şekilde işlenemedi ve işlem tamamlanmadı.",
    );
  });

  it("treats normal worker cancellation as cancellation rather than a safety failure", async () => {
    const cause = {
      code: "PDFIUM_WORKER_CANCELLED",
      message: "İşlem kullanıcı tarafından iptal edildi.",
    };
    invokeMock.mockRejectedValueOnce(cause);

    const caught = await callBackend("getSessionPageCount", {
      sessionId: "sid",
      expectedContentGeneration: 1,
    }).catch((error) => error);

    expect(caught.code).toBe("PDFIUM_WORKER_CANCELLED");
    expect(caught.message).toBe(cause.message);
    expect(caught.userMessage).toBe(cause.message);
  });

  it("does not copy sensitive payload fields onto normalized errors", async () => {
    invokeMock.mockRejectedValueOnce("backend rejected authentication");

    const caught = await callBackend("authenticateDocumentSession", {
      sessionId: "sid",
      password: "secret-password",
    }).catch((error) => error);

    expect(caught).toMatchObject({
      command: "authenticate_document_session",
      message: "backend rejected authentication",
      cause: "backend rejected authentication",
    });
    expect(caught).not.toHaveProperty("payload");
    expect(caught).not.toHaveProperty("password");
    expect(JSON.stringify(caught)).not.toContain("secret-password");
  });

  it("profiles only registered commands through normal validation", async () => {
    await expect(
      invokeProfiled("unknown_command", {}),
    ).rejects.toMatchObject({
      command: "unknown_command",
      message: expect.stringContaining("Unknown backend command"),
    });
    expect(invokeMock).not.toHaveBeenCalled();

    await expect(
      invokeProfiled("merge_session_pdfs", {
        jobId: JOB_ID,
        sessionId: "sid",
        expectedContentGeneration: 1,
        additionalPaths: "not-an-array",
        targetPath: "/tmp/out.pdf",
      }),
    ).rejects.toMatchObject({
      command: "merge_session_pdfs",
      message: expect.stringContaining("expected array"),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });
});

describe("binary render frame responses", () => {
  const pageRequest = {
    sessionId: "document",
    pageIndex: 1,
    scale: 2,
    rotation: 0,
    contentGeneration: 4,
    requestId: "main_page-request",
  };
  const thumbnailRequest = {
    sessionId: "document",
    pageIndex: 1,
    targetWidth: 1,
    contentGeneration: 4,
    requestId: "sidebar-request",
    scope: "sidebar_thumbnail",
  };

  it.each([
    ["renderSessionPage", pageRequest],
    ["renderSessionThumbnail", thumbnailRequest],
  ])("%s decodes the raw frame without a JSON pixel array", async (contractId, request) => {
    const buffer = encodeRenderFrame({
      width: 1,
      height: 1,
      data: new Uint8Array([10, 20, 30, 255]),
      pageIndex: request.pageIndex,
      generation: request.contentGeneration,
      requestId: request.requestId,
    });
    invokeMock.mockResolvedValueOnce(buffer);

    const result = await callBackend(contractId, request);

    expect(result).toMatchObject({
      width: 1,
      height: 1,
      pageIndex: 1,
      generation: 4,
      requestId: request.requestId,
    });
    expect(result.data).toBeInstanceOf(Uint8ClampedArray);
    expect(result.data.buffer).toBe(buffer);
  });

  it("profiled render calls do not log on success", async () => {
    const log = vi.spyOn(console, "log").mockImplementation(() => {});
    invokeMock.mockResolvedValueOnce(encodeRenderFrame({
      width: 1,
      height: 1,
      data: new Uint8Array([10, 20, 30, 255]),
      pageIndex: pageRequest.pageIndex,
      generation: pageRequest.contentGeneration,
      requestId: pageRequest.requestId,
    }));

    try {
      await expect(callBackendProfiled("renderSessionPage", pageRequest)).resolves.toMatchObject({
        width: 1,
        requestId: pageRequest.requestId,
      });
      expect(log).not.toHaveBeenCalled();
    } finally {
      log.mockRestore();
    }
  });

  it("reports a malformed frame through the existing invalid payload error", async () => {
    invokeMock.mockResolvedValueOnce(new ArrayBuffer(8));

    await expect(callBackend("renderSessionPage", pageRequest)).rejects.toMatchObject({
      name: "BackendCommandError",
      command: "render_session_page",
      message: "render_invalid_rgba_payload",
    });
  });

  it("keeps the JSON DocumentSessionError contract for failures", async () => {
    const backendError = {
      code: "PDFIUM_WORKER_RENDER_FAILED",
      message: "render failed",
    };
    invokeMock.mockRejectedValueOnce(backendError);

    await expect(callBackend("renderSessionThumbnail", thumbnailRequest)).rejects.toMatchObject({
      command: "render_session_thumbnail",
      code: "PDFIUM_WORKER_RENDER_FAILED",
      message: "render failed",
      cause: backendError,
    });
  });

  it("keeps render cancellation messages recognizable", async () => {
    invokeMock.mockRejectedValueOnce({
      code: "DOCUMENT_SESSION_PDF_ENGINE_ERROR",
      message: "render_cancelled",
    });

    await expect(callBackend("renderSessionPage", pageRequest)).rejects.toMatchObject({
      message: "render_cancelled",
    });
  });
});

describe("binary image frame responses", () => {
  const imageRequest = { path: "/a.png", rotation: 0, flipH: false, flipV: false };

  it("decodes read_image_file frames to width/height/pixels only", async () => {
    const buffer = encodeRenderFrame({
      width: 2,
      height: 1,
      data: new Uint8Array([1, 2, 3, 255, 4, 5, 6, 255]),
      pageIndex: 0,
      generation: 0,
      requestId: "read_image_file",
    });
    invokeMock.mockResolvedValueOnce(buffer);

    const result = await callBackend("readImageFile", imageRequest);

    expect(Object.keys(result)).toEqual(["width", "height", "data"]);
    expect(result).toMatchObject({ width: 2, height: 1 });
    expect(result.data).toBeInstanceOf(Uint8ClampedArray);
    expect(Array.from(result.data)).toEqual([1, 2, 3, 255, 4, 5, 6, 255]);
    expect(result.data.buffer).toBe(buffer);
  });

  it("rejects a legacy JSON pixel array response", async () => {
    invokeMock.mockResolvedValueOnce({ width: 1, height: 1, data: [1, 2, 3, 255] });

    await expect(callBackend("readImageFile", imageRequest)).rejects.toMatchObject({
      command: "read_image_file",
      message: "render_invalid_rgba_payload",
    });
  });

  it("keeps string errors for missing or corrupt images", async () => {
    invokeMock.mockRejectedValueOnce("Görsel okunamadı: Format error decoding Png");

    await expect(callBackend("readImageFile", imageRequest)).rejects.toMatchObject({
      name: "BackendCommandError",
      command: "read_image_file",
      code: null,
      message: "Görsel okunamadı: Format error decoding Png",
    });
  });
});

describe("exportSessionPageToImage format contract", () => {
  const basePayload = {
    jobId: JOB_ID,
    sessionId: "sid",
    expectedContentGeneration: 1,
    pageIndex: 0,
    targetPath: "/tmp/page.png",
  };

  it.each(["png", "jpeg"])("accepts supported raster format %j", async (format) => {
    invokeMock.mockResolvedValueOnce({ status: "completed" });
    await callBackend("exportSessionPageToImage", { ...basePayload, format });
    expect(invokeMock).toHaveBeenLastCalledWith("export_session_page_to_image", {
      ...basePayload,
      format,
    });
  });

  it.each(["svg", "webp", "jpg", "PNG"])("rejects unsupported or unnormalized format %j before invoke", async (format) => {
    await expect(
      callBackend("exportSessionPageToImage", { ...basePayload, format }),
    ).rejects.toMatchObject({
      command: "export_session_page_to_image",
      message: expect.stringContaining("format"),
      cause: expect.any(TypeError),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });
});

describe("exportSessionPagesAsImages format contract", () => {
  const basePayload = {
    jobId: JOB_ID,
    sessionId: "sid",
    expectedContentGeneration: 1,
    pages: [0, 1],
    outputDir: "/tmp/out",
    dpi: 150,
    overwrite: false,
  };

  it.each(["png", "jpeg"])("accepts supported raster format %j", async (format) => {
    invokeMock.mockResolvedValueOnce({ status: "completed" });
    await callBackend("exportSessionPagesAsImages", { ...basePayload, format });
    expect(invokeMock).toHaveBeenLastCalledWith("export_session_pages_as_images", {
      ...basePayload,
      format,
    });
  });

  it.each(["svg", "webp", "jpg", "PNG"])("rejects unsupported or unnormalized format %j before invoke", async (format) => {
    await expect(
      callBackend("exportSessionPagesAsImages", { ...basePayload, format }),
    ).rejects.toMatchObject({
      command: "export_session_pages_as_images",
      message: expect.stringContaining("format"),
      cause: expect.any(TypeError),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });
});

describe("compareSessionPdf mode contract", () => {
  const basePayload = {
    jobId: JOB_ID,
    sessionId: "sid",
    expectedContentGeneration: 1,
    otherPath: "/tmp/other.pdf",
    currentIsOld: true,
  };

  it("allows omitting optional mode for backward compatibility", async () => {
    invokeMock.mockResolvedValueOnce({ status: "completed" });
    await callBackend("compareSessionPdf", basePayload);
    expect(invokeMock).toHaveBeenLastCalledWith("compare_session_pdf", basePayload);
  });

  it.each(["both", "text", "visual"])("accepts supported compare mode %j", async (mode) => {
    invokeMock.mockResolvedValueOnce({ status: "completed" });
    await callBackend("compareSessionPdf", { ...basePayload, mode });
    expect(invokeMock).toHaveBeenLastCalledWith("compare_session_pdf", {
      ...basePayload,
      mode,
    });
  });

  it.each(["pixel", "BOTH", "", null, 42])("rejects invalid compare mode %j before invoke", async (mode) => {
    await expect(
      callBackend("compareSessionPdf", { ...basePayload, mode }),
    ).rejects.toMatchObject({
      command: "compare_session_pdf",
      message: expect.stringContaining("mode"),
      cause: expect.any(TypeError),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("rejects unknown keys on compareSessionPdf before invoke", async () => {
    await expect(
      callBackend("compareSessionPdf", { ...basePayload, mode: "visual", tolerance: 16 }),
    ).rejects.toMatchObject({
      command: "compare_session_pdf",
      message: expect.stringContaining("tolerance"),
      cause: expect.any(TypeError),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });
});

describe("scanSensitiveData pattern contract", () => {
  const basePayload = {
    jobId: JOB_ID,
    sessionId: "sid",
    expectedContentGeneration: 1,
  };

  it.each([
    "tc-kimlik",
    "iban",
    "credit-card",
    "email",
    "phone",
    "date",
    "ssn",
  ])("accepts supported built-in matcher id %j", async (builtinId) => {
    invokeMock.mockResolvedValueOnce({ status: "completed" });
    const patterns = [{ kind: "builtin", value: builtinId }];
    await callBackend("scanSensitiveData", { ...basePayload, patterns });
    expect(invokeMock).toHaveBeenLastCalledWith("scan_sensitive_data", {
      ...basePayload,
      patterns,
    });
  });

  it("accepts regex pattern specs alongside tc-kimlik and iban built-ins", async () => {
    invokeMock.mockResolvedValueOnce({ status: "completed" });
    const patterns = [
      { kind: "builtin", value: "tc-kimlik" },
      { kind: "builtin", value: "iban" },
      { kind: "regex", value: "SECRET-\\d+" },
    ];
    await callBackend("scanSensitiveData", { ...basePayload, patterns });
    expect(invokeMock).toHaveBeenLastCalledWith("scan_sensitive_data", {
      ...basePayload,
      patterns,
    });
  });

  it.each(["passport", "TC-KIMLIK", "IBAN", ""])(
    "rejects unsupported built-in matcher id %j before invoke",
    async (builtinId) => {
      await expect(
        callBackend("scanSensitiveData", {
          ...basePayload,
          patterns: [{ kind: "builtin", value: builtinId }],
        }),
      ).rejects.toMatchObject({
        command: "scan_sensitive_data",
        message: expect.stringContaining("builtin pattern value must be one of"),
        cause: expect.any(TypeError),
      });
      expect(invokeMock).not.toHaveBeenCalled();
    },
  );

  it("rejects invalid pattern kind and unknown pattern fields before invoke", async () => {
    await expect(
      callBackend("scanSensitiveData", {
        ...basePayload,
        patterns: [{ kind: "checksum", value: "tc-kimlik" }],
      }),
    ).rejects.toMatchObject({
      command: "scan_sensitive_data",
      message: expect.stringContaining("expected one of: regex, builtin"),
      cause: expect.any(TypeError),
    });

    await expect(
      callBackend("scanSensitiveData", {
        ...basePayload,
        patterns: [{ kind: "builtin", value: "iban", extra: true }],
      }),
    ).rejects.toMatchObject({
      command: "scan_sensitive_data",
      message: expect.stringContaining("extra: unknown field"),
      cause: expect.any(TypeError),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates getAvailableOcrLanguages optional forceRefresh and rejects bad payloads", async () => {
    invokeMock.mockResolvedValue(["eng", "tur"]);
    await callBackend("getAvailableOcrLanguages", {});
    expect(invokeMock).toHaveBeenLastCalledWith("get_available_ocr_languages", {});
    await callBackend("getAvailableOcrLanguages", { forceRefresh: true });
    expect(invokeMock).toHaveBeenLastCalledWith("get_available_ocr_languages", { forceRefresh: true });
    invokeMock.mockReset();

    await expect(
      callBackend("getAvailableOcrLanguages", { forceRefresh: "yes" }),
    ).rejects.toMatchObject({
      command: "get_available_ocr_languages",
      message: expect.stringContaining("expected boolean"),
    });
    await expect(
      callBackend("getAvailableOcrLanguages", { extra: true }),
    ).rejects.toMatchObject({
      command: "get_available_ocr_languages",
      message: expect.stringContaining("extra: unknown field"),
    });
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates performOcrOnImage path and optional orientation transforms before invoke", async () => {
    invokeMock.mockResolvedValue("Tanınan metin");
    await callBackend("performOcrOnImage", { path: "/scans/a.png" });
    expect(invokeMock).toHaveBeenLastCalledWith("perform_ocr_on_image", { path: "/scans/a.png" });
    await callBackend("performOcrOnImage", {
      path: "/scans/a.png",
      rotation: 90,
      flipH: true,
      flipV: false,
    });
    expect(invokeMock).toHaveBeenLastCalledWith("perform_ocr_on_image", {
      path: "/scans/a.png",
      rotation: 90,
      flipH: true,
      flipV: false,
    });
    invokeMock.mockReset();

    for (const [payload, message] of [
      [{}, "path: required field is missing"],
      [{ path: null }, "null is not allowed"],
      [{ path: "/a.png", rotation: 1.5 }, "expected integer"],
      [{ path: "/a.png", flipH: "true" }, "expected boolean"],
      [{ path: "/a.png", sessionId: "sid" }, "sessionId: unknown field"],
    ]) {
      await expect(callBackend("performOcrOnImage", payload)).rejects.toMatchObject({
        command: "perform_ocr_on_image",
        message: expect.stringContaining(message),
      });
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it("validates extractSessionPagesText session-native payload and page index bounds before invoke", async () => {
    const base = {
      jobId: JOB_ID,
      sessionId: "sid",
      expectedContentGeneration: 3,
    };
    invokeMock.mockResolvedValue({ status: "completed", value: { totalPageCount: 2, pages: [] } });
    await callBackend("extractSessionPagesText", { ...base, pages: [] });
    expect(invokeMock).toHaveBeenLastCalledWith("extract_session_pages_text", { ...base, pages: [] });
    await callBackend("extractSessionPagesText", { ...base, pages: [2, 0] });
    expect(invokeMock).toHaveBeenLastCalledWith("extract_session_pages_text", { ...base, pages: [2, 0] });
    invokeMock.mockReset();

    for (const [payload, message] of [
      [{ ...base }, "pages: required field is missing"],
      [{ ...base, pages: [-1] }, "expected value >= 0"],
      [{ ...base, pages: [1.5] }, "expected integer"],
      [{ ...base, pages: ["0"] }, "expected finite number"],
      [{ ...base, pages: [], filePath: "/tmp/a.pdf" }, "filePath: unknown field"],
      [{ jobId: JOB_ID, expectedContentGeneration: 3, pages: [] }, "sessionId: required field is missing"],
    ]) {
      await expect(callBackend("extractSessionPagesText", payload)).rejects.toMatchObject({
        command: "extract_session_pages_text",
        message: expect.stringContaining(message),
      });
    }
    expect(invokeMock).not.toHaveBeenCalled();
  });
});
