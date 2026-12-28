import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";

const pdfStateMocks = vi.hoisted(() => ({ applyPageMarks: vi.fn() }));
const signatureGuardMocks = vi.hoisted(() => ({ isSignatureLossDeclined: vi.fn(() => false) }));

vi.mock("../pdfState.js", () => pdfStateMocks);
vi.mock("../services/signatureLossGuard.js", () => signatureGuardMocks);

import PageMarksModal from "./PageMarksModal.svelte";

describe("PageMarksModal", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    pdfStateMocks.applyPageMarks.mockReset();
    signatureGuardMocks.isSignatureLossDeclined.mockReset();
    signatureGuardMocks.isSignatureLossDeclined.mockReturnValue(false);
  });

  afterEach(() => {
    cleanup();
    Element.prototype.animate = originalAnimate;
  });

  it("inserts Bates token into the focused slot and submits header/footer with mapped pageOrder", async () => {
    const snapshot = { sessionId: "s1", contentGeneration: 2 };
    const onsaved = vi.fn();
    const onclose = vi.fn();
    pdfStateMocks.applyPageMarks.mockResolvedValueOnce(snapshot);

    render(PageMarksModal, {
      props: {
        sessionId: "s1",
        contentGeneration: 1,
        pageCount: 3,
        pageOrder: [2, 0, 1],
        editable: true,
        onsaved,
        onclose,
      },
    });

    const topRight = document.getElementById("mark-slot-2");
    await fireEvent.focus(topRight);
    await fireEvent.click(screen.getByRole("button", { name: "Bates" }));
    expect(topRight.value).toBe("<<Bates Number#6#1##>>");

    const rangeRadio = screen.getByLabelText("Aralık");
    await fireEvent.click(rangeRadio);
    await fireEvent.input(screen.getByLabelText("Sayfa aralığı"), { target: { value: "1, 3" } });

    await fireEvent.click(screen.getByRole("button", { name: "Uygula" }));

    expect(pdfStateMocks.applyPageMarks).toHaveBeenCalledTimes(1);
    const [sessionId, generation, op, pages] = pdfStateMocks.applyPageMarks.mock.calls[0];
    expect(sessionId).toBe("s1");
    expect(generation).toBe(1);
    expect(pages).toEqual([2, 1]);
    expect(op).toEqual({
      op: "header_footer",
      spec: {
        texts: ["", "", "<<Bates Number#6#1##>>", "", "<<Sayfa 1 / n>>", ""],
        fontSize: 9,
        color: "#000000",
        margins: [36, 36, 72, 72],
        startNumber: 1,
        date: expect.objectContaining({
          year: expect.any(Number),
          month: expect.any(Number),
          day: expect.any(Number),
        }),
      },
      replace: true,
    });
    expect(onsaved).toHaveBeenCalledWith(snapshot, "header_footer");
    expect(onclose).toHaveBeenCalledTimes(1);
  });

  it("submits Turkish watermark and background operations accurately", async () => {
    const snapshot = { sessionId: "s1", contentGeneration: 3 };
    const onsaved = vi.fn();
    const onclose = vi.fn();
    pdfStateMocks.applyPageMarks.mockResolvedValue(snapshot);

    render(PageMarksModal, {
      props: {
        sessionId: "s1",
        contentGeneration: 2,
        pageCount: 2,
        pageOrder: [0, 1],
        onsaved,
        onclose,
      },
    });

    await fireEvent.click(screen.getByRole("button", { name: "Filigran" }));
    await fireEvent.click(screen.getByLabelText("İçeriğin arkasına yerleştir"));
    await fireEvent.click(screen.getByRole("button", { name: "Uygula" }));

    expect(pdfStateMocks.applyPageMarks).toHaveBeenLastCalledWith(
      "s1",
      2,
      {
        op: "watermark",
        spec: {
          text: "GİZLİ",
          fontSize: 0,
          color: "#cc0000",
          opacity: 0.3,
          rotation: 45,
          offset: [0, 0],
          behind: true,
        },
        replace: true,
      },
      [],
    );
    expect(onsaved).toHaveBeenLastCalledWith(snapshot, "watermark");

    await fireEvent.click(screen.getByRole("button", { name: "Arka plan" }));
    await fireEvent.click(screen.getByRole("button", { name: "Uygula" }));

    expect(pdfStateMocks.applyPageMarks).toHaveBeenLastCalledWith(
      "s1",
      2,
      {
        op: "background",
        spec: { color: "#fff8e1", opacity: 1 },
        replace: true,
      },
      [],
    );
    expect(onsaved).toHaveBeenLastCalledWith(snapshot, "background");
  });

  it("validates remove mode selection and submits selected kinds", async () => {
    pdfStateMocks.applyPageMarks.mockResolvedValueOnce({ sessionId: "s1", contentGeneration: 2 });

    render(PageMarksModal, {
      props: { sessionId: "s1", contentGeneration: 1, pageCount: 2, pageOrder: [0, 1] },
    });

    await fireEvent.click(screen.getByRole("button", { name: "Kaldır" }));

    const headerCheckbox = screen.getByLabelText("Üstbilgi/altbilgi");
    const watermarkCheckbox = screen.getByLabelText("Filigran");
    await fireEvent.click(headerCheckbox);

    expect(screen.getByText("Kaldırılacak türü seçin.")).toBeTruthy();
    const submitButtons = screen.getAllByRole("button", { name: "Kaldır" });
    const submitButton = submitButtons[submitButtons.length - 1];
    expect(submitButton.disabled).toBe(true);

    await fireEvent.click(watermarkCheckbox);
    expect(submitButton.disabled).toBe(false);
    await fireEvent.click(submitButton);

    expect(pdfStateMocks.applyPageMarks).toHaveBeenCalledWith(
      "s1",
      1,
      { op: "remove", kinds: ["watermark"] },
      [],
    );
  });

  it("disables apply in read-only mode and validates empty header/footer text", async () => {
    const { rerender } = render(PageMarksModal, {
      props: { sessionId: "s1", contentGeneration: 1, pageCount: 2, editable: false },
    });

    expect(screen.getByText(/Belge salt okunur açıldı/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Uygula" }).disabled).toBe(true);

    await rerender({ sessionId: "s1", contentGeneration: 1, pageCount: 2, editable: true });
    await fireEvent.input(document.getElementById("mark-slot-4"), { target: { value: "   " } });

    expect(screen.getByText("En az bir kutuya metin girin.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Uygula" }).disabled).toBe(true);
  });

  it("shows backend errors in an alert and stays silent when signature loss is declined", async () => {
    const onclose = vi.fn();
    pdfStateMocks.applyPageMarks.mockRejectedValueOnce(new Error("Şifreli belge desteklenmiyor"));

    render(PageMarksModal, {
      props: { sessionId: "s1", contentGeneration: 1, pageCount: 2, onclose },
    });

    await fireEvent.click(screen.getByRole("button", { name: "Uygula" }));
    expect((await screen.findByRole("alert")).textContent).toContain("Şifreli belge desteklenmiyor");
    expect(onclose).not.toHaveBeenCalled();

    const declinedError = new Error("declined");
    signatureGuardMocks.isSignatureLossDeclined.mockReturnValueOnce(true);
    pdfStateMocks.applyPageMarks.mockRejectedValueOnce(declinedError);

    await fireEvent.click(screen.getByRole("button", { name: "Uygula" }));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(onclose).not.toHaveBeenCalled();
  });
});
