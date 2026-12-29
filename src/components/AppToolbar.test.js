import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/svelte";
import AppToolbar from "./AppToolbar.svelte";
import MarkupToolbar from "./MarkupToolbar.svelte";
import { createUiState } from "../stores/uiState.svelte.js";
import { DOCUMENT_SESSION_CONTEXT } from "../stores/documentSession.svelte.js";

afterEach(() => cleanup());

const feature = (visibleIds = []) => (id) => ({
  visible: visibleIds.includes(id),
  runnable: visibleIds.includes(id),
  warning: "",
  badge: "",
});

function props(overrides = {}) {
  return {
    isPdf: true,
    viewer: {
      activeImageSourcePath: "", fileExt: "pdf", pageOrder: [0, 1, 2], currentPageIndex: 1, scale: 1, visualScale: 1.5,
      historyStack: [], forwardStack: [], isSinglePageMode: false, isBookMode: false, coverMode: false,
      isSmartDarkMode: false, isSpeaking: false, flipH: false, flipV: false,
    },
    ui: createUiState(),
    annotation: { activeTool: "pointer", activeColor: "#ffcc00", strokeColor: "#ffffff", strokeSize: 2 },
    fileName: "rapor.pdf", activePdfDisplayPath: "/belgeler/rapor.pdf", featureUi: feature([]), isDirty: false,
    onFeatureAction: vi.fn((_id, run) => run()), onSelectFile: vi.fn(), onGoBack: vi.fn(), onGoForward: vi.fn(),
    onPreviousPage: vi.fn(), onNextPage: vi.fn(), onPageInputChange: vi.fn(), onRotateLeft: vi.fn(), onRotateRight: vi.fn(),
    onFlipH: vi.fn(), onFlipV: vi.fn(), onZoomOut: vi.fn(), onResetZoom: vi.fn(), onZoomIn: vi.fn(),
    onToggleSinglePage: vi.fn(), onToggleBookMode: vi.fn(), onToggleDarkMode: vi.fn(), onOpenBionic: vi.fn(),
    onRunOcr: vi.fn(), onSpeak: vi.fn(), onStopSpeaking: vi.fn(), onSave: vi.fn(), onExportImage: vi.fn(),
    ...overrides,
  };
}

describe("AppToolbar", () => {
  it("shows the document title, page position and zoom for a PDF", async () => {
    const p = props();
    const view = render(AppToolbar, { props: p });

    expect(view.getByText("rapor.pdf").getAttribute("title")).toBe("/belgeler/rapor.pdf");
    expect(view.getByRole("spinbutton", { name: "Sayfa numarası" }).value).toBe("2");
    await fireEvent.click(view.getByRole("button", { name: "Yakınlaştırmayı sıfırla (150%)" }));
    expect(p.onResetZoom).toHaveBeenCalledOnce();
    await fireEvent.click(view.getByRole("button", { name: "Sonraki sayfa" }));
    expect(p.onNextPage).toHaveBeenCalledOnce();
    expect(view.queryByRole("button", { name: "Sola döndür" })).toBeNull();
  });

  it("shows the current page's PDF label next to its position", () => {
    const p = props();
    p.viewer.pageLabels = ["i", "1", "2"];
    const view = render(AppToolbar, { props: p });
    expect(view.getByTitle("Sayfa etiketi").textContent).toBe("(1)");
  });

  it("omits the label when the document has none or it matches the position", () => {
    const p = props();
    p.viewer.pageLabels = ["1", "2", "3"];
    const view = render(AppToolbar, { props: p });
    expect(view.queryByTitle("Sayfa etiketi")).toBeNull();
  });

  it("routes search through the feature guard", async () => {
    const p = props({ featureUi: feature(["search"]) });
    const view = render(AppToolbar, { props: p });

    await fireEvent.click(view.getByRole("button", { name: "Ara" }));
    expect(p.onFeatureAction).toHaveBeenCalledWith("search", expect.any(Function));
    expect(p.ui.panels.search).toBe(true);
  });

  it("disarms the drawing tool when the markup row is hidden", async () => {
    const p = props({ featureUi: feature(["annotation"]) });
    const view = render(AppToolbar, { props: p });
    const markup = view.getByRole("button", { name: "İşaretleme" });

    await fireEvent.click(markup);
    expect(p.ui.panels.markup).toBe(true);
    p.annotation.activeTool = "highlight";
    await fireEvent.click(markup);
    expect(p.ui.panels.markup).toBe(false);
    expect(p.annotation.activeTool).toBe("pointer");
  });

  it("offers image transforms instead of page navigation for images", () => {
    const p = props({ isPdf: false, viewer: { ...props().viewer, activeImageSourcePath: "/a.png", fileExt: "png" } });
    const view = render(AppToolbar, { props: p });

    expect(view.getByText("PNG görseli")).toBeTruthy();
    expect(view.getByRole("button", { name: "Sola döndür" })).toBeTruthy();
    expect(view.getByRole("button", { name: "Görseli dönüştür" })).toBeTruthy();
    expect(view.queryByRole("button", { name: "Dışa aktar" })).toBeNull();
    expect(view.queryByRole("button", { name: "Kenar çubuğu" })).toBeNull();
    expect(view.queryByRole("button", { name: "Sonraki sayfa" })).toBeNull();
  });

  it("offers opening a file when nothing is loaded", async () => {
    const p = props({ isPdf: false });
    const view = render(AppToolbar, { props: p });

    await fireEvent.click(view.getByRole("button", { name: "Aç" }));
    expect(p.onSelectFile).toHaveBeenCalledOnce();
    expect(view.queryByRole("button", { name: "Dışa aktar" })).toBeNull();
  });
});

describe("MarkupToolbar", () => {
  it("selects annotation tools and keeps one tool armed", async () => {
    const annotation = { activeTool: "pointer", activeColor: "#ffcc00", strokeColor: "#ffffff", strokeSize: 2 };
    const view = render(MarkupToolbar, {
      props: { annotation, ui: createUiState(), featureUi: feature(["annotation"]), colorPalette: ["#ffffff"] },
    });

    await fireEvent.click(view.getByRole("radio", { name: "Vurgula" }));
    expect(annotation.activeTool).toBe("highlight");
    await fireEvent.click(view.getByRole("radio", { name: "Vurgula" }));
    expect(annotation.activeTool).toBe("highlight");
  });

  it("disables annotation tools whose feature cannot run", () => {
    const featureUi = (id) => ({ visible: id === "annotation", runnable: false, warning: "Kapalı", badge: "EXPERIMENTAL" });
    const view = render(MarkupToolbar, {
      props: { annotation: { activeTool: "pointer", activeColor: "#000000", strokeColor: "#000000", strokeSize: 2 }, ui: createUiState(), featureUi, colorPalette: [] },
    });

    expect(view.getByRole("radio", { name: "Vurgula" }).disabled).toBe(true);
    expect(view.getByRole("radio", { name: "Seçim" }).disabled).toBe(false);
    expect(view.getByText("Deneysel")).toBeTruthy();
  });

  it("hides PDF-only markup tools when isPdf is false", () => {
    const annotation = { activeTool: "pointer", activeColor: "#ffcc00", strokeColor: "#ffffff", strokeSize: 2 };
    const view = render(MarkupToolbar, {
      props: { isPdf: false, annotation, ui: createUiState(), featureUi: feature(["annotation", "form_authoring"]), colorPalette: ["#ffffff"], formDesign: { busy: false } },
    });

    expect(view.getByRole("radio", { name: "Seçim" })).toBeTruthy();
    expect(view.getByRole("radio", { name: "Vurgula" })).toBeTruthy();
    expect(view.getByRole("radio", { name: "Dikdörtgen" })).toBeTruthy();
    expect(view.getByRole("radio", { name: "Serbest çizim" })).toBeTruthy();
    expect(view.getByRole("radio", { name: "Metin notu" })).toBeTruthy();
    expect(view.queryByRole("radio", { name: "Altını çiz" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Üstünü çiz" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Dalgalı altı çizili" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Elips" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Çizgi" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Ok" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Çokgen" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Serbest metin" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Damga" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Metin alanı ekle" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Tarih alanı ekle" })).toBeNull();
    expect(view.queryByRole("radio", { name: "Düğme ekle" })).toBeNull();
    expect(view.queryByRole("radio", { name: "İmza alanı ekle" })).toBeNull();
  });

  it("shows Faz C form authoring tools (Date, PushButton, Signature) for PDF documents", async () => {
    const annotation = { activeTool: "pointer", activeColor: "#ffcc00", strokeColor: "#ffffff", strokeSize: 2 };
    const view = render(MarkupToolbar, {
      props: {
        isPdf: true,
        annotation,
        ui: createUiState(),
        featureUi: feature(["annotation", "form_authoring"]),
        colorPalette: ["#ffffff"],
        formDesign: { selection: null, activePage: null, busy: false, error: "" },
        pageCount: 3,
      },
    });

    await fireEvent.click(view.getByRole("radio", { name: "Tarih alanı ekle" }));
    expect(annotation.activeTool).toBe("form-date");
    await fireEvent.click(view.getByRole("radio", { name: "Düğme ekle" }));
    expect(annotation.activeTool).toBe("form-button");
    await fireEvent.click(view.getByRole("radio", { name: "İmza alanı ekle" }));
    expect(annotation.activeTool).toBe("form-signature");
  });

  it("wires Formu sıfırla and Formu düzleştir buttons in MarkupToolbar and disables them for XfaFull", async () => {
    const annotation = { activeTool: "pointer", activeColor: "#ffcc00", strokeColor: "#ffffff", strokeSize: 2 };
    const onResetForm = vi.fn();
    const onFlattenForm = vi.fn();
    const view = render(MarkupToolbar, {
      props: {
        isPdf: true,
        annotation,
        ui: createUiState(),
        featureUi: feature(["annotation", "form_editing"]),
        colorPalette: ["#ffffff"],
        formInfo: { form_type: "AcroForm", signature_count: 0 },
        onResetForm,
        onFlattenForm,
      },
    });

    await fireEvent.click(view.getByRole("button", { name: "Formu sıfırla" }));
    await fireEvent.click(view.getByRole("button", { name: "Formu düzleştir" }));
    expect(onResetForm).toHaveBeenCalledOnce();
    expect(onFlattenForm).toHaveBeenCalledOnce();

    cleanup();
    const xfaView = render(MarkupToolbar, {
      props: {
        isPdf: true,
        annotation,
        ui: createUiState(),
        featureUi: feature(["annotation", "form_editing"]),
        colorPalette: ["#ffffff"],
        formInfo: { form_type: "XfaFull", signature_count: 0 },
        onResetForm,
        onFlattenForm,
      },
    });
    expect(xfaView.getByRole("button", { name: "Formu sıfırla" }).disabled).toBe(true);
    expect(xfaView.getByRole("button", { name: "Formu düzleştir" }).disabled).toBe(true);
  });

  it("shows Madde 17 PDF-only tools and contextual options (Arrow, FreeText, Stamp)", async () => {
    const annotation = {
      activeTool: "pointer",
      activeColor: "#ef4444",
      strokeColor: "#ef4444",
      strokeSize: 3,
      fillColor: "",
      opacity: 1,
      fontSize: 12,
      stampName: "Approved",
      arrowStyle: "ClosedArrow",
      author: "",
    };
    const view = render(MarkupToolbar, {
      props: {
        isPdf: true,
        annotation,
        ui: createUiState(),
        featureUi: feature(["annotation"]),
        colorPalette: ["#ef4444"],
      },
    });

    for (const label of ["Çizgi", "Ok", "Çokgen", "Serbest metin", "Damga"]) {
      expect(view.getByRole("radio", { name: label })).toBeTruthy();
    }

    await fireEvent.click(view.getByRole("radio", { name: "Ok" }));
    expect(annotation.activeTool).toBe("arrow");
    await view.rerender({ annotation: { ...annotation } });
    const arrowSelect = view.getByRole("combobox", { name: "Ok ucu stili" });
    await fireEvent.change(arrowSelect, { target: { value: "OpenArrow" } });

    await fireEvent.click(view.getByRole("radio", { name: "Serbest metin" }));
    await view.rerender({ annotation: { ...annotation, activeTool: "freetext" } });
    expect(view.getByRole("combobox", { name: "Yazı boyutu" })).toBeTruthy();

    await fireEvent.click(view.getByRole("radio", { name: "Damga" }));
    await view.rerender({ annotation: { ...annotation, activeTool: "stamp" } });
    expect(view.getByRole("combobox", { name: "Damga türü" })).toBeTruthy();
  });

  it("enforces granular encrypted PDF permissions and disables FlattenFormFields on encrypted documents", () => {
    const annotation = { activeTool: "pointer", activeColor: "#ffcc00", strokeColor: "#ffffff", strokeSize: 2 };
    const documentSession = {
      active: {
        id: "enc-1",
        encrypted: true,
        editable: true,
        permissions: {
          modify: false,
          annotate: false,
          fillForms: true,
          assemble: false,
          authorForms: false,
          print: true,
          copy: false,
        },
      },
    };
    const view = render(MarkupToolbar, {
      props: {
        isPdf: true,
        annotation,
        ui: createUiState(),
        featureUi: feature(["annotation", "form_authoring", "form_editing"]),
        colorPalette: ["#ffffff"],
        formDesign: { selection: null, activePage: null, busy: false, error: "" },
        formInfo: { form_type: "AcroForm", signature_count: 0 },
        onDetectFormFields: vi.fn(),
        onResetForm: vi.fn(),
        onFlattenForm: vi.fn(),
      },
      context: new Map([[DOCUMENT_SESSION_CONTEXT, documentSession]]),
    });

    expect(view.getByRole("radio", { name: "Seçim" }).disabled).toBe(false);
    expect(view.getByRole("radio", { name: "Vurgula" }).disabled).toBe(true);
    expect(view.getByRole("radio", { name: "Metin alanı ekle" }).disabled).toBe(true);
    expect(view.getByRole("button", { name: "Alanları otomatik algıla" }).disabled).toBe(true);
    // fillForms is true, so Formu sıfırla remains enabled; encrypted disables Formu düzleştir.
    expect(view.getByRole("button", { name: "Formu sıfırla" }).disabled).toBe(false);
    const flattenBtn = view.getByRole("button", { name: "Formu düzleştir" });
    expect(flattenBtn.disabled).toBe(true);
    expect(flattenBtn.getAttribute("title")).toContain("Şifreli PDF belgelerinde form düzleştirme desteklenmiyor");

    cleanup();
    // Even with full permissions on an encrypted PDF, FlattenFormFields stays disabled with a clear note.
    const fullEncSession = {
      active: {
        id: "enc-2",
        encrypted: true,
        editable: true,
        permissions: {
          modify: true,
          annotate: true,
          fillForms: true,
          assemble: true,
          authorForms: true,
          print: true,
          copy: true,
        },
      },
    };
    const fullView = render(MarkupToolbar, {
      props: {
        isPdf: true,
        annotation,
        ui: createUiState(),
        featureUi: feature(["annotation", "form_authoring", "form_editing"]),
        colorPalette: ["#ffffff"],
        formDesign: { selection: null, activePage: null, busy: false, error: "" },
        formInfo: { form_type: "AcroForm", signature_count: 0 },
        onResetForm: vi.fn(),
        onFlattenForm: vi.fn(),
      },
      context: new Map([[DOCUMENT_SESSION_CONTEXT, fullEncSession]]),
    });
    expect(fullView.getByRole("radio", { name: "Vurgula" }).disabled).toBe(false);
    expect(fullView.getByRole("radio", { name: "Metin alanı ekle" }).disabled).toBe(false);
    expect(fullView.getByRole("button", { name: "Formu sıfırla" }).disabled).toBe(false);
    expect(fullView.getByRole("button", { name: "Formu düzleştir" }).disabled).toBe(true);
  });
});
