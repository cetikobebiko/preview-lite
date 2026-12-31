import { describe, expect, it, vi } from "vitest";
import { getFeaturePresentation } from "../../featureRegistry.js";
import { badgeLabel, buildToolbarMenu } from "./toolbarMenu.js";

const gates = (states = {}) => (id) => ({ visible: false, runnable: false, warning: "", badge: "", ...states[id] });
const on = (badge = "") => ({ visible: true, runnable: true, warning: "", badge });

function menu(overrides = {}) {
  const ui = { panels: { a11y: false, prepress: false, sensitiveDataScan: false, readingRuler: false, aiAssistant: false }, togglePanel: vi.fn(), openModal: vi.fn() };
  const onFeatureAction = vi.fn((_id, run) => run());
  const options = {
    isPdf: true,
    hasDocument: true,
    viewer: { historyStack: [], forwardStack: [1], isSinglePageMode: false, isBookMode: false, coverMode: false, isSmartDarkMode: false, isSpeaking: false },
    ui,
    featureUi: gates(),
    onFeatureAction,
    actions: {},
    ...overrides,
  };
  const sections = buildToolbarMenu(options);
  const items = sections.flatMap((section) => section.items);
  return { sections, items, find: (id) => items.find((item) => item.id === id), ui: options.ui, onFeatureAction };
}

describe("toolbar overflow menu", () => {
  it("routes the sensitive data scan entry through the feature guard to its panel", () => {
    const { find, ui, onFeatureAction } = menu({ featureUi: gates({ sensitive_data_scan: on() }) });
    const scan = find("sensitive_data_scan");
    expect(scan).toMatchObject({ label: "Hassas veri taraması", checked: false, disabled: false });

    scan.onSelect();
    expect(onFeatureAction).toHaveBeenCalledWith("sensitive_data_scan", expect.any(Function));
    expect(ui.togglePanel).toHaveBeenCalledWith("sensitiveDataScan");
  });

  it("lists the sanitization entry in Belge only while sanitization can run", () => {
    const { sections, ui, onFeatureAction } = menu({ featureUi: gates({ sanitization: on("EXPERIMENTAL") }) });
    const documentSection = sections.find((section) => section.id === "document");
    const entry = documentSection.items.find((item) => item.id === "sanitization");
    expect(entry).toMatchObject({
      label: "Belgeyi temizle (gizli içerik ve metadata)…",
      disabled: false,
      badge: "Deneysel",
    });

    entry.onSelect();
    expect(onFeatureAction).toHaveBeenCalledWith("sanitization", expect.any(Function));
    expect(ui.openModal).toHaveBeenCalledWith("sanitization");

    // Disabled feature (registry default today): absent.
    expect(menu().find("sanitization")).toBeUndefined();
    // Visible but not runnable (e.g. development preview of a disabled feature): still absent,
    // never a disabled entry.
    const preview = { visible: true, runnable: false, warning: "kapalı", badge: "DISABLED" };
    expect(menu({ featureUi: gates({ sanitization: preview }) }).find("sanitization")).toBeUndefined();
    // Needs an open PDF session.
    expect(menu({ isPdf: false, featureUi: gates({ sanitization: on() }) }).find("sanitization")).toBeUndefined();
  });

  it("routes the secure redaction entry through the redaction feature guard to its panel", () => {
    const { find, ui, onFeatureAction } = menu({ featureUi: gates({ redaction: on("EXPERIMENTAL") }) });
    const redaction = find("redaction");
    expect(redaction).toMatchObject({ label: "Güvenli redaksiyon", checked: false, disabled: false, badge: "Deneysel" });

    redaction.onSelect();
    expect(onFeatureAction).toHaveBeenCalledWith("redaction", expect.any(Function));
    expect(ui.togglePanel).toHaveBeenCalledWith("secureRedaction");

    expect(menu().find("redaction")).toBeUndefined();
    expect(menu({ isPdf: false, featureUi: gates({ redaction: on() }) }).find("redaction")).toBeUndefined();
  });

  it("omits invisible features and disables visible ones that cannot run", () => {
    const { find } = menu({
      featureUi: gates({ local_ai: { visible: true, runnable: false, warning: "Ollama yok", badge: "EXPERIMENTAL" } }),
    });
    expect(find("plugin_system")).toBeUndefined();
    expect(find("local_ai")).toMatchObject({ disabled: true, hint: "Ollama yok", badge: "Deneysel" });
  });

  it("shows prepress when either prepress feature is visible but gates it by resource inspection", () => {
    const { find, onFeatureAction } = menu({
      featureUi: gates({ rgb_derived_print_preview: on(), print_resource_inspection: { visible: false, runnable: false } }),
    });
    const prepress = find("print_resource_inspection");
    expect(prepress.disabled).toBe(true);
    prepress.onSelect();
    expect(onFeatureAction).toHaveBeenCalledWith("print_resource_inspection", expect.any(Function));
  });

  it("keeps page and inspection entries to PDFs and only file entries without a document", () => {
    const image = menu({ isPdf: false, featureUi: gates({ sensitive_data_scan: on(), page_manipulation: on() }) });
    expect(image.find("single-page")).toBeUndefined();
    expect(image.find("go-back")).toBeUndefined();
    expect(image.find("sensitive_data_scan")).toBeUndefined();
    expect(image.find("page_organizer")).toBeUndefined();
    expect(menu({ featureUi: gates({ page_manipulation: on() }) }).find("page_organizer")).toBeDefined();
    expect(image.find("security")).toBeUndefined();
    expect(menu().find("security")).toBeDefined();
    expect(image.find("optimize")).toBeUndefined();
    expect(menu().find("optimize")).toBeDefined();
    expect(image.find("xfdf")).toBeUndefined();
    expect(menu().find("xfdf")).toMatchObject({ label: "Açıklamalar ve form verisi (XFDF / FDF)…", disabled: false });
    expect(image.find("smart-dark")).toBeDefined();

    const idle = menu({ isPdf: false, hasDocument: false, featureUi: gates({ command_palette: on(), page_manipulation: on() }) });
    expect(idle.find("page_organizer")).toBeUndefined();
    expect(idle.sections.map((section) => section.id)).toEqual(["document", "app"]);
  });

  it("toggles the aiAssistant panel instead of opening a modal", () => {
    const { find, ui, onFeatureAction } = menu({ featureUi: gates({ local_ai: on("EXPERIMENTAL") }) });
    const ai = find("local_ai");
    expect(ai).toMatchObject({ label: "Yapay zekâ asistanı", checked: false, disabled: false });
    ai.onSelect();
    expect(onFeatureAction).toHaveBeenCalledWith("local_ai", expect.any(Function));
    expect(ui.togglePanel).toHaveBeenCalledWith("aiAssistant");
    expect(ui.openModal).not.toHaveBeenCalled();
  });

  it("reflects navigation history and view state", () => {
    const { find } = menu();
    expect(find("go-back").disabled).toBe(true);
    expect(find("go-forward").disabled).toBe(false);
    expect(find("single-page").checked).toBe(false);
    expect(find("cover-mode")).toBeUndefined();
  });

  it("swaps speech for a stop entry while speaking, including on Linux feature context", () => {
    const onSpeak = vi.fn();
    const onStopSpeaking = vi.fn();
    const linuxFeatureUi = (id) => getFeaturePresentation(id, { build: "production", platform: "linux" });

    const idle = menu({
      viewer: { historyStack: [], forwardStack: [], isSpeaking: false },
      featureUi: linuxFeatureUi,
      actions: { onSpeak, onStopSpeaking },
    });
    const speakItem = idle.find("text_to_speech");
    expect(speakItem).toMatchObject({
      label: "Sesli oku",
      badge: "Deneysel",
      disabled: false,
    });
    speakItem.onSelect();
    expect(onSpeak).toHaveBeenCalledOnce();

    const active = menu({
      viewer: { historyStack: [], forwardStack: [], isSpeaking: true },
      featureUi: linuxFeatureUi,
      actions: { onSpeak, onStopSpeaking },
    });
    const stopItem = active.find("text_to_speech");
    expect(stopItem).toMatchObject({ label: "Okumayı durdur", disabled: false });
    stopItem.onSelect();
    expect(onStopSpeaking).toHaveBeenCalledOnce();
  });

  it("labels feature badges in Turkish", () => {
    expect(badgeLabel("EXPERIMENTAL")).toBe("Deneysel");
    expect(badgeLabel("")).toBe("");
    expect(badgeLabel("UNKNOWN")).toBe("UNKNOWN");
  });

  it("wires reset and flatten form actions and disables them for XfaFull and None documents", () => {
    const onResetForm = vi.fn();
    const onFlattenForm = vi.fn();
    const acro = menu({
      featureUi: gates({ form_editing: on("EXPERIMENTAL") }),
      formInfo: { form_type: "AcroForm", signature_count: 0 },
      actions: { onResetForm, onFlattenForm },
    });
    const resetItem = acro.find("reset_form_fields");
    const flattenItem = acro.find("flatten_form_fields");
    expect(resetItem).toMatchObject({ label: "Formu sıfırla…", disabled: false });
    expect(flattenItem).toMatchObject({ label: "Formu düzleştir…", disabled: false });
    resetItem.onSelect();
    flattenItem.onSelect();
    expect(onResetForm).toHaveBeenCalledOnce();
    expect(onFlattenForm).toHaveBeenCalledOnce();

    const xfa = menu({
      featureUi: gates({ form_editing: on() }),
      formInfo: { form_type: "XfaFull", signature_count: 0 },
      actions: { onResetForm, onFlattenForm },
    });
    expect(xfa.find("reset_form_fields")).toMatchObject({ disabled: true, hint: "Dinamik XFA formları desteklenmez." });
    expect(xfa.find("flatten_form_fields")).toMatchObject({ disabled: true, hint: "Dinamik XFA formları desteklenmez." });

    const none = menu({
      featureUi: gates({ form_editing: on() }),
      formInfo: { form_type: "None", signature_count: 0 },
      actions: { onResetForm, onFlattenForm },
    });
    expect(none.find("reset_form_fields").disabled).toBe(true);
    expect(none.find("flatten_form_fields").disabled).toBe(true);
  });

  it("toggles the opt-in page OCR banner in Araçlar for PDFs only", () => {
    const { find, ui, onFeatureAction } = menu({ featureUi: gates({ ocr: on("EXPERIMENTAL") }) });
    const entry = find("ocr");
    expect(entry).toMatchObject({ label: "Sayfa OCR şeridi", checked: false, disabled: false, badge: "Deneysel" });

    entry.onSelect();
    expect(onFeatureAction).toHaveBeenCalledWith("ocr", expect.any(Function));
    expect(ui.togglePanel).toHaveBeenCalledWith("pageOcr");

    expect(menu({ isPdf: false, featureUi: gates({ ocr: on() }) }).find("ocr")).toBeUndefined();
  });

  it("builds the Son dosyalar submenu with status badges and missing-file actions", () => {
    const onOpenRecentFile = vi.fn();
    const onSelectMissingRecentFile = vi.fn();
    const onPruneMissingRecentFiles = vi.fn();
    const onClearRecentFiles = vi.fn();

    const empty = menu({
      recentFiles: { entries: [], hasMissing: false, missingCount: 0 },
      actions: { onOpenRecentFile, onSelectMissingRecentFile, onPruneMissingRecentFiles, onClearRecentFiles },
    });
    const emptySub = empty.find("recent-files");
    expect(emptySub.label).toBe("Son dosyalar");
    expect(emptySub.submenu).toHaveLength(1);
    expect(emptySub.submenu[0]).toMatchObject({ id: "recent-empty", disabled: true });

    const existingEntry = { path: "/ok.pdf", fileName: "ok.pdf", directory: "Belgeler", status: "exists" };
    const missingEntry = { path: "/gone.pdf", fileName: "gone.pdf", directory: "Eski", status: "missing" };
    const unreadableEntry = { path: "/locked.pdf", fileName: "locked.pdf", directory: "Gizli", status: "unreadable" };
    const populated = menu({
      recentFiles: {
        entries: [existingEntry, missingEntry, unreadableEntry],
        hasMissing: true,
        missingCount: 2,
      },
      actions: { onOpenRecentFile, onSelectMissingRecentFile, onPruneMissingRecentFiles, onClearRecentFiles },
    });
    const sub = populated.find("recent-files");
    expect(sub.badge).toBe("2 eksik");
    expect(sub.submenu.map((item) => [item.label, item.badge])).toEqual([
      ["ok.pdf", ""],
      ["gone.pdf", "Bulunamadı"],
      ["locked.pdf", "Erişilemiyor"],
      ["Eksik olanları temizle", ""],
      ["Listeyi temizle", ""],
    ]);

    sub.submenu[0].onSelect();
    expect(onOpenRecentFile).toHaveBeenCalledExactlyOnceWith(existingEntry);

    sub.submenu[1].onSelect();
    sub.submenu[2].onSelect();
    expect(onSelectMissingRecentFile).toHaveBeenNthCalledWith(1, missingEntry);
    expect(onSelectMissingRecentFile).toHaveBeenNthCalledWith(2, unreadableEntry);

    sub.submenu[3].onSelect();
    expect(onPruneMissingRecentFiles).toHaveBeenCalledOnce();

    sub.submenu[4].onSelect();
    expect(onClearRecentFiles).toHaveBeenCalledOnce();
  });
});
