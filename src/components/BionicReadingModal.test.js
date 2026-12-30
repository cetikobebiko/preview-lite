import { afterEach, describe, expect, it, vi } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import BionicReadingModal from "./BionicReadingModal.svelte";
import {
  formatBionicPageHeading,
  splitBionicWord,
  toBionicLines,
} from "../utils/bionicText.js";

afterEach(() => {
  cleanup();
});

function renderModal(props) {
  const result = render(BionicReadingModal, { props: { isOpen: true, ...props } });
  return { ...result, content: result.getByTestId("bionic-text") };
}

describe("BionicReadingModal XSS hardening", () => {
  it("does not use {@html} in BionicReadingModal or BionicTextBlock", () => {
    const modalSource = readFileSync(
      resolve(process.cwd(), "src/components/BionicReadingModal.svelte"),
      "utf8",
    );
    const blockSource = readFileSync(
      resolve(process.cwd(), "src/components/BionicTextBlock.svelte"),
      "utf8",
    );
    expect(modalSource).not.toContain("@html");
    expect(blockSource).not.toContain("@html");
  });

  it("renders an <img onerror> payload as literal text", () => {
    const payload = "<img src=x onerror=alert(1)>";
    const { content } = renderModal({ text: payload });

    expect(document.body.querySelector("img")).toBeNull();
    expect(content.textContent).toBe(payload);
  });

  it("renders a <script> payload as literal text", () => {
    const payload = "<script>alert(1)</script>";
    const { content } = renderModal({ text: payload });

    expect(document.body.querySelector("script")).toBeNull();
    expect(content.textContent).toBe(payload);
  });

  it("only creates <b> and <br> elements inside the text content", () => {
    const { content } = renderModal({ text: "<i>a</i> <svg onload=x>\n<iframe src=x>" });
    const tags = new Set(Array.from(content.querySelectorAll("*"), (el) => el.tagName));

    expect([...tags].sort()).toEqual(["B", "BR"]);
  });
});

describe("BionicReadingModal rendering & accessibility", () => {
  it("bolds ceil(len * 0.4) characters and keeps the rest as plain text", () => {
    const { content } = renderModal({ text: "okuma hızı" });
    const bolds = Array.from(content.querySelectorAll("b"), (el) => el.textContent);

    expect(bolds).toEqual(["ok", "hı"]);
    expect(content.textContent).toBe("okuma hızı");
  });

  it("exposes intact words to screen readers via a sibling sr-only block and hides split visual markup", () => {
    const { content, getByTestId } = renderModal({ text: "okuma hızı\nikinci satır" });
    const accessible = getByTestId("bionic-accessible-text");

    expect(content.getAttribute("aria-hidden")).toBe("true");
    expect(accessible.className).toContain("sr-only");
    expect(accessible.className).toContain("select-none");
    expect(accessible.textContent).toBe("okuma hızı\nikinci satır");
    expect(content.contains(accessible)).toBe(false);
    expect(accessible.querySelector("b")).toBeNull();
  });

  it("bolds single-character words completely", () => {
    const { content } = renderModal({ text: "a b" });
    expect(Array.from(content.querySelectorAll("b"), (el) => el.textContent)).toEqual(["a", "b"]);
  });

  it("renders each source line on its own line", () => {
    const { content } = renderModal({ text: "ilk satır\nikinci satır" });

    expect(content.querySelectorAll("br")).toHaveLength(1);
    expect(content.querySelectorAll("b")).toHaveLength(4);
  });

  it("shows the empty-text message without hiding it from screen readers", () => {
    const { content, queryByTestId } = renderModal({ text: "" });

    expect(content.textContent.trim()).toBe("Metin yüklenmedi...");
    expect(content.querySelector("b")).toBeNull();
    expect(content.getAttribute("aria-hidden")).toBeNull();
    expect(queryByTestId("bionic-accessible-text")).toBeNull();
  });

  it("calls onclose from the close button and Escape, but not the dialog body", async () => {
    const onclose = vi.fn();
    const { content } = renderModal({ text: "metin", onclose });

    await fireEvent.click(content);
    expect(onclose).not.toHaveBeenCalled();

    await fireEvent.click(screen.getByRole("button", { name: "Kapat" }));
    expect(onclose).toHaveBeenCalledTimes(1);

    await fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    expect(onclose).toHaveBeenCalledTimes(2);
  });

  it("renders nothing while closed", () => {
    render(BionicReadingModal, { props: { isOpen: false, text: "metin" } });
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("BionicReadingModal multi-page PDF & standalone image UX", () => {
  it("hides PDF scope controls for standalone image mode", () => {
    const result = render(BionicReadingModal, {
      props: {
        isOpen: true,
        text: "Görsel metni",
        source: { pageNumber: null, scope: "image", method: "ocr" },
        reading: {
          mode: "image",
          rangeInput: "",
          rangeError: "",
          totalPageCount: 0,
          targetDisplayPages: [],
          loadedCount: 0,
          hasMore: false,
          loading: false,
          loadingMore: false,
          error: "",
          pages: [],
        },
      },
    });
    expect(result.queryByRole("tablist")).toBeNull();
    expect(result.getByTestId("bionic-source").textContent).toBe("Görsel · OCR ile tanınan metin");
    expect(result.getByTestId("bionic-text").textContent).toBe("Görsel metni");
  });

  it("renders PDF scope switcher with keyboard navigation and Prev/Next single-page controls", async () => {
    const onSelectScope = vi.fn();
    const onNavigatePage = vi.fn();
    const onJumpToPage = vi.fn();
    const result = render(BionicReadingModal, {
      props: {
        isOpen: true,
        reading: {
          mode: "current",
          rangeInput: "",
          rangeError: "",
          totalPageCount: 5,
          targetDisplayPages: [1],
          loadedCount: 1,
          hasMore: false,
          loading: false,
          loadingMore: false,
          error: "",
          pages: [
            {
              displayPageIndex: 1,
              pageNumber: 2,
              physicalPageIndex: 1,
              pageLabel: "ii",
              text: "İkinci sayfa",
              method: "pdf",
              ocrLoading: false,
              ocrError: "",
            },
          ],
        },
        onSelectScope,
        onNavigatePage,
        onJumpToPage,
      },
    });

    expect(result.getByTestId("bionic-source").textContent).toBe("Sayfa 2 (ii) / 5 · PDF metin katmanı");
    expect(result.getByRole("tab", { name: "Geçerli sayfa" }).getAttribute("aria-selected")).toBe("true");

    await fireEvent.keyDown(result.getByTestId("bionic-scope-current"), { key: "ArrowRight" });
    expect(onSelectScope).toHaveBeenCalledWith("all");

    await fireEvent.click(result.getByRole("button", { name: "Önceki sayfa" }));
    expect(onNavigatePage).toHaveBeenCalledWith(0);

    await fireEvent.click(result.getByRole("button", { name: "Sonraki sayfa" }));
    expect(onNavigatePage).toHaveBeenCalledWith(2);

    await fireEvent.click(result.getByTestId("bionic-page-jump-2"));
    expect(onJumpToPage).toHaveBeenCalledWith(1);
  });

  it("renders whole-document chunked pages with per-page source attribution, OCR button, and load-more bar", async () => {
    const onLoadMore = vi.fn();
    const onRunPageOcr = vi.fn();
    const result = render(BionicReadingModal, {
      props: {
        isOpen: true,
        canRunOcr: true,
        reading: {
          mode: "all",
          rangeInput: "",
          rangeError: "",
          totalPageCount: 25,
          targetDisplayPages: Array.from({ length: 25 }, (_, i) => i),
          loadedCount: 3,
          hasMore: true,
          loading: false,
          loadingMore: false,
          error: "",
          pages: [
            {
              displayPageIndex: 0,
              pageNumber: 1,
              physicalPageIndex: 0,
              pageLabel: "i",
              text: "Birinci sayfa",
              method: "pdf",
              ocrLoading: false,
              ocrError: "",
            },
            {
              displayPageIndex: 1,
              pageNumber: 2,
              physicalPageIndex: 1,
              pageLabel: "",
              text: "Taranmış metin",
              method: "ocr",
              ocrLoading: false,
              ocrError: "",
            },
            {
              displayPageIndex: 2,
              pageNumber: 3,
              physicalPageIndex: 2,
              pageLabel: "3",
              text: "",
              method: "empty",
              ocrLoading: false,
              ocrError: "",
            },
          ],
        },
        onLoadMore,
        onRunPageOcr,
      },
    });

    expect(result.getByTestId("bionic-source").textContent).toBe("Tüm belge · Yüklenen: 3 / 25 sayfa");
    expect(result.getByTestId("bionic-page-source-1").textContent.trim()).toBe("PDF metin katmanı");
    expect(result.getByTestId("bionic-page-source-2").textContent.trim()).toBe("OCR ile tanınan metin");
    expect(result.getByTestId("bionic-page-source-3").textContent.trim()).toBe("Bu sayfada gömülü metin yok");

    expect(result.getByTestId("bionic-page-text-1").getAttribute("aria-hidden")).toBe("true");
    expect(result.getByTestId("bionic-page-accessible-text-1").textContent).toBe("Birinci sayfa");
    expect(result.getByTestId("bionic-page-text-3").textContent).toBe("Bu sayfada gömülü metin yok.");

    // OCR button appears only for empty pages when canRunOcr is true.
    expect(result.queryByTestId("bionic-page-ocr-1")).toBeNull();
    await fireEvent.click(result.getByTestId("bionic-page-ocr-3"));
    expect(onRunPageOcr).toHaveBeenCalledWith(2);

    const loadMoreBtn = result.getByTestId("bionic-load-more");
    expect(loadMoreBtn.textContent.trim()).toBe("Daha fazla sayfa yükle (+20)");
    await fireEvent.click(loadMoreBtn);
    expect(onLoadMore).toHaveBeenCalledOnce();
  });

  it("renders range input with validation error and submits range cleanly", async () => {
    const onApplyRange = vi.fn();
    const result = render(BionicReadingModal, {
      props: {
        isOpen: true,
        reading: {
          mode: "range",
          rangeInput: "5-2",
          rangeError: '"5-2" ters aralık; başlangıç bitişten büyük olamaz.',
          totalPageCount: 10,
          targetDisplayPages: [],
          loadedCount: 0,
          hasMore: false,
          loading: false,
          loadingMore: false,
          error: "",
          pages: [],
        },
        onApplyRange,
      },
    });

    const input = result.getByLabelText("Sayfa aralığı (1-10)");
    expect(input.getAttribute("aria-invalid")).toBe("true");
    expect(input.getAttribute("aria-describedby")).toBe("bionic-range-error");
    expect(result.getByRole("alert").textContent).toContain("ters aralık");

    await fireEvent.input(input, { target: { value: "1-3, 7" } });
    await fireEvent.submit(result.getByTestId("bionic-range-form"));
    expect(onApplyRange).toHaveBeenCalledWith("1-3, 7");
  });

  it("renders loading status with cancel button when extraction is in-flight", async () => {
    const onCancelLoading = vi.fn();
    const result = render(BionicReadingModal, {
      props: {
        isOpen: true,
        reading: {
          mode: "all",
          rangeInput: "",
          rangeError: "",
          totalPageCount: 40,
          targetDisplayPages: Array.from({ length: 40 }, (_, i) => i),
          loadedCount: 0,
          hasMore: true,
          loading: true,
          loadingMore: false,
          error: "",
          pages: [],
        },
        onCancelLoading,
      },
    });

    expect(result.getByTestId("bionic-loading").textContent).toContain("Metin sayfaları yükleniyor");
    await fireEvent.click(result.getByRole("button", { name: "İptal" }));
    expect(onCancelLoading).toHaveBeenCalledOnce();
  });
});

describe("bionic word splitting & heading formatting", () => {
  it("uses ceil(len * 0.4) for the bold part", () => {
    expect(splitBionicWord("okuma")).toEqual({ bold: "ok", rest: "uma" });
    expect(splitBionicWord("ab")).toEqual({ bold: "a", rest: "b" });
    expect(splitBionicWord("x")).toEqual({ bold: "x", rest: "" });
  });

  it("never splits a surrogate pair", () => {
    // "😀" is two UTF-16 units; the old slice() split it into lone surrogates.
    expect(splitBionicWord("😀")).toEqual({ bold: "😀", rest: "" });
    const { bold, rest } = splitBionicWord("😀😀a");
    expect(bold).toBe("😀😀");
    expect(rest).toBe("a");
    expect(bold + rest).toBe("😀😀a");
  });

  it("keeps combining marks and ZWJ emoji with their base character", () => {
    const decomposedE = "é"; // é as base + combining acute
    expect(splitBionicWord(decomposedE)).toEqual({ bold: decomposedE, rest: "" });
    expect(splitBionicWord(`${decomposedE}${decomposedE}`)).toEqual({ bold: decomposedE, rest: decomposedE });

    const family = "👨‍👩‍👧";
    expect(splitBionicWord(`${family}ok`)).toEqual({ bold: `${family}o`, rest: "k" });
    expect(splitBionicWord(`${family}a`)).toEqual({ bold: family, rest: "a" });
  });

  it("returns no lines for empty input", () => {
    expect(toBionicLines("")).toEqual([]);
    expect(toBionicLines(null)).toEqual([]);
    expect(toBionicLines(undefined)).toEqual([]);
  });

  it("formats page headings with optional PDF page labels", () => {
    expect(formatBionicPageHeading(3, "")).toBe("Sayfa 3");
    expect(formatBionicPageHeading(3, "3")).toBe("Sayfa 3");
    expect(formatBionicPageHeading(3, "iii")).toBe("Sayfa 3 (iii)");
    expect(formatBionicPageHeading(1, "  A-1  ")).toBe("Sayfa 1 (A-1)");
  });

  it("renders emoji and combining characters intact in the DOM", () => {
    const text = "été 😀mutlu";
    const { content } = renderModal({ text });

    expect(content.textContent).toBe(text);
    for (const node of content.querySelectorAll("b")) {
      expect(node.textContent).not.toMatch(/^[̀-ͯ]|[\uD800-\uDBFF]$/);
    }
  });

  it("labels the text as a single page and names its source", () => {
    const pdf = renderModal({ text: "Merhaba dünya", source: { pageNumber: 3, method: "pdf" } });
    expect(pdf.getByTestId("bionic-source").textContent).toBe("Yalnız sayfa 3 · PDF metin katmanı");
    cleanup();
    const ocr = renderModal({ text: "Merhaba", source: { pageNumber: 7, method: "ocr" } });
    expect(ocr.getByTestId("bionic-source").textContent).toBe("Yalnız sayfa 7 · OCR ile tanınan metin");
    cleanup();
    const imageOcr = renderModal({ text: "Merhaba", source: { pageNumber: null, scope: "image", method: "ocr" } });
    expect(imageOcr.getByTestId("bionic-source").textContent).toBe("Görsel · OCR ile tanınan metin");
    cleanup();
    const none = renderModal({ text: "Merhaba" });
    expect(none.queryByTestId("bionic-source")).toBeNull();
  });
});
