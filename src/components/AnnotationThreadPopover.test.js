import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import AnnotationThreadPopover from "./AnnotationThreadPopover.svelte";

afterEach(() => cleanup());

describe("AnnotationThreadPopover", () => {
  it("distinguishes Arrow from Line via line_endings and renders Stamp label, author, and PDF date", () => {
    const view = render(AnnotationThreadPopover, {
      props: {
        annotation: {
          id: "0",
          nm: "ag-arrow",
          annot_type: "Line",
          line_endings: ["None", "ClosedArrow"],
          color: "#ef4444",
          normalized_rect: { x: 0.2, y: 0.2, width: 0.3, height: 0.05 },
          contents: "Buraya dikkat",
          author: "Umut",
          modified_at: "D:20261224153000Z",
        },
        replies: [],
      },
    });

    expect(view.getByRole("dialog", { name: "Ok detayları" })).toBeTruthy();
    expect(view.getByText("Ok")).toBeTruthy();
    expect(view.getByText("Buraya dikkat")).toBeTruthy();
    expect(view.getByText(/Umut/)).toBeTruthy();
    expect(view.getByText(/24\.12\.2026 15:30/)).toBeTruthy();

    cleanup();
    const stampView = render(AnnotationThreadPopover, {
      props: {
        annotation: {
          id: "1",
          nm: "ag-stamp",
          annot_type: "Stamp",
          stamp_name: "Confidential",
          color: "#dc2626",
          normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.1 },
          contents: null,
        },
        replies: [],
      },
    });
    expect(stampView.getByText("Damga · Gizli")).toBeTruthy();
    expect(stampView.getByText("İçerik notu yok.")).toBeTruthy();
  });

  it("renders threaded replies, submits new replies with optional author, and distinguishes reply vs parent delete", async () => {
    const onAddReply = vi.fn(async () => true);
    const onDeleteAnnotation = vi.fn();
    const onClose = vi.fn();

    const view = render(AnnotationThreadPopover, {
      props: {
        annotation: {
          id: "0",
          nm: "ag-parent",
          annot_type: "FreeText",
          color: "#111827",
          normalized_rect: { x: 0.1, y: 0.1, width: 0.3, height: 0.1 },
          contents: "Ana serbest metin",
        },
        replies: [
          {
            depth: 1,
            annotation: {
              id: "1",
              nm: "ag-r1",
              annot_type: "Text",
              contents: "Birinci yanıt",
              author: "Zeynep",
              modified_at: "D:20261224160000Z",
            },
          },
          {
            depth: 2,
            annotation: {
              id: "2",
              nm: "ag-r2",
              annot_type: "Text",
              contents: "İkinci seviye yanıt",
            },
          },
        ],
        defaultAuthor: "Denetçi",
        onAddReply,
        onDeleteAnnotation,
        onClose,
      },
    });

    expect(view.getByText(/Ebeveyni silmek tüm yanıtları da kaldırır/)).toBeTruthy();
    expect(view.getByText("Birinci yanıt")).toBeTruthy();
    expect(view.getByText("İkinci seviye yanıt")).toBeTruthy();

    const submitBtn = view.getByRole("button", { name: "Yanıtla" });
    expect(submitBtn.disabled).toBe(true);

    const textarea = view.getByLabelText("Yanıt metni");
    await fireEvent.input(textarea, { target: { value: "Türkçe yanıt: ğüşiöç" } });
    expect(submitBtn.disabled).toBe(false);

    await fireEvent.click(submitBtn);
    await waitFor(() =>
      expect(onAddReply).toHaveBeenCalledWith({
        parentAnnotId: "ag-parent",
        contents: "Türkçe yanıt: ğüşiöç",
        author: "Denetçi",
      }),
    );
    expect(textarea.value).toBe("");

    // Individual reply delete
    const replyDeleteButtons = view.getAllByRole("button", { name: "Yanıtı sil" });
    expect(replyDeleteButtons).toHaveLength(2);
    await fireEvent.click(replyDeleteButtons[0]);
    expect(onDeleteAnnotation).toHaveBeenCalledWith({
      annotId: "ag-r1",
      isParent: false,
      replyCount: 0,
    });

    // Parent delete carries replyCount for cascade confirmation
    await fireEvent.click(view.getByRole("button", { name: "Açıklamayı sil" }));
    expect(onDeleteAnnotation).toHaveBeenCalledWith({
      annotId: "ag-parent",
      isParent: true,
      replyCount: 2,
    });

    // Escape closes popover
    await fireEvent.keyDown(view.getByRole("dialog"), { key: "Escape" });
    expect(onClose).toHaveBeenCalledOnce();
  });
});
