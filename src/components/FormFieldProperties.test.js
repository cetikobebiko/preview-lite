import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import FormFieldProperties from "./FormFieldProperties.svelte";

afterEach(() => cleanup());

function makeDesign({ widget = null, widgets = null, activePage = null } = {}) {
  const list = widgets ?? (widget ? [widget] : []);
  const selection =
    list.length > 0
      ? { sessionId: "s", contentGeneration: 1, pageIndex: 0, widget: widget ?? list[0], widgets: list }
      : null;
  return {
    selection,
    selectedWidgets: list,
    selectedCount: list.length,
    activePage,
    busy: false,
    error: "",
    setActivePageIndex: vi.fn(),
    updateSelected: vi.fn(async () => ({ contentGeneration: 2 })),
    deleteSelected: vi.fn(async () => ({ contentGeneration: 2 })),
    duplicateSelected: vi.fn(async () => ({ contentGeneration: 2 })),
    moveMany: vi.fn(async () => ({ contentGeneration: 2 })),
    setPageTabOrder: vi.fn(async () => ({ contentGeneration: 2 })),
    reorderPageWidgets: vi.fn(async () => ({ contentGeneration: 2 })),
  };
}

const TEXT = {
  annot_index: 0,
  field_name: "form.email",
  kind: "Text",
  required: false,
  read_only: false,
  multiline: false,
  tooltip: "Eski ipucu",
  max_len: 32,
  date_format: null,
  caption: null,
  appearance: {
    border_color: "#808080",
    fill_color: "#FFFFFF",
    border_width: 1,
    border_style: "solid",
    font_family: "Helv",
    font_size: 12,
    text_color: "#000000",
  },
  normalized_rect: { x: 0.1, y: 0.1, width: 0.3, height: 0.05 },
  options: [],
};

describe("FormFieldProperties", () => {
  it("opens the Genel tab, prefills tooltip/maxLen, and commits name, flags, limits, and dateFormat", async () => {
    const store = makeDesign({ widget: TEXT });
    const { getByLabelText, getByRole } = render(FormFieldProperties, { props: { design: store } });

    await fireEvent.click(getByRole("button", { name: "Alan özellikleri" }));

    const name = await waitFor(() => getByLabelText("Alan adı"));
    expect(name.value).toBe("email");
    await fireEvent.input(name, { target: { value: "eposta" } });
    await fireEvent.keyDown(name, { key: "Enter" });
    expect(store.updateSelected).toHaveBeenLastCalledWith({ name: "eposta" });

    await fireEvent.click(getByLabelText("Zorunlu"));
    expect(store.updateSelected).toHaveBeenLastCalledWith({ required: true });
    await fireEvent.click(getByLabelText("Çok satırlı"));
    expect(store.updateSelected).toHaveBeenLastCalledWith({ multiline: true });

    const maxLen = getByLabelText("En fazla karakter");
    expect(maxLen.value).toBe("32");
    await fireEvent.input(maxLen, { target: { value: "10" } });
    await fireEvent.blur(maxLen);
    expect(store.updateSelected).toHaveBeenLastCalledWith({ maxLen: 10 });

    const tooltip = getByLabelText("İpucu");
    expect(tooltip.value).toBe("Eski ipucu");
    await fireEvent.blur(tooltip);
    expect(store.updateSelected).toHaveBeenCalledTimes(4);
    await fireEvent.input(tooltip, { target: { value: "E-posta adresiniz" } });
    await fireEvent.blur(tooltip);
    expect(store.updateSelected).toHaveBeenLastCalledWith({ tooltip: "E-posta adresiniz" });

    const dateFmt = getByLabelText("Tarih biçimi");
    await fireEvent.change(dateFmt, { target: { value: "dd.mm.yyyy" } });
    expect(store.updateSelected).toHaveBeenLastCalledWith({ dateFormat: "dd.mm.yyyy" });

    await fireEvent.click(getByLabelText("Alanı sil"));
    expect(store.deleteSelected).toHaveBeenCalledTimes(1);
  });

  it("supports Görünüm tab appearance patches including transparent toggles and Auto font size", async () => {
    const store = makeDesign({ widget: TEXT });
    const { getByLabelText, getByRole } = render(FormFieldProperties, { props: { design: store } });

    await fireEvent.click(getByRole("button", { name: "Alan özellikleri" }));
    await fireEvent.click(await waitFor(() => getByRole("tab", { name: "Görünüm" })));

    const borderColor = await waitFor(() => getByLabelText("Kenarlık rengi"));
    await fireEvent.change(borderColor, { target: { value: "#ff0000" } });
    expect(store.updateSelected).toHaveBeenLastCalledWith({ appearance: { borderColor: "#FF0000" } });

    await fireEvent.click(getByLabelText("Kenarlık yok"));
    expect(store.updateSelected).toHaveBeenLastCalledWith({ appearance: { borderColor: "" } });

    await fireEvent.click(getByLabelText("Zemin yok"));
    expect(store.updateSelected).toHaveBeenLastCalledWith({ appearance: { fillColor: "" } });

    const borderWidth = getByLabelText("Kenarlık kalınlığı");
    await fireEvent.input(borderWidth, { target: { value: "2" } });
    await fireEvent.blur(borderWidth);
    expect(store.updateSelected).toHaveBeenLastCalledWith({ appearance: { borderWidth: 2 } });

    await fireEvent.change(getByLabelText("Kenarlık stili"), { target: { value: "dashed" } });
    expect(store.updateSelected).toHaveBeenLastCalledWith({ appearance: { borderStyle: "dashed" } });

    await fireEvent.change(getByLabelText("Yazı tipi"), { target: { value: "TiRo" } });
    expect(store.updateSelected).toHaveBeenLastCalledWith({ appearance: { fontFamily: "TiRo" } });

    await fireEvent.click(getByLabelText("Otomatik yazı boyutu"));
    expect(store.updateSelected).toHaveBeenLastCalledWith({ appearance: { fontSize: 0 } });

    await fireEvent.change(getByLabelText("Metin rengi"), { target: { value: "#123456" } });
    expect(store.updateSelected).toHaveBeenLastCalledWith({ appearance: { textColor: "#123456" } });
  });

  it("shows PushButton caption editor and Choice options editor appropriately", async () => {
    const btnStore = makeDesign({
      widget: { ...TEXT, field_name: "Button1", kind: "PushButton", caption: "Gönder" },
    });
    const view1 = render(FormFieldProperties, { props: { design: btnStore } });
    await fireEvent.click(view1.getByRole("button", { name: "Alan özellikleri" }));
    const caption = await waitFor(() => view1.getByLabelText("Düğme metni"));
    expect(caption.value).toBe("Gönder");
    await fireEvent.input(caption, { target: { value: "Temizle" } });
    await fireEvent.blur(caption);
    expect(btnStore.updateSelected).toHaveBeenLastCalledWith({ caption: "Temizle" });
    view1.unmount();

    const choiceStore = makeDesign({
      widget: { ...TEXT, field_name: "country", kind: "ComboBox", options: [{ label: "TR", selected: true }] },
    });
    const view2 = render(FormFieldProperties, { props: { design: choiceStore } });
    await fireEvent.click(view2.getByRole("button", { name: "Alan özellikleri" }));
    await waitFor(() => expect(view2.getByLabelText("Seçenekler")).toBeTruthy());
    expect(view2.queryByLabelText("Çok satırlı")).toBeNull();
    expect(view2.queryByLabelText("En fazla karakter")).toBeNull();
  });

  it("dispatches duplicate op and disables linked naming for Signature fields", async () => {
    const store = makeDesign({ widget: TEXT });
    const view = render(FormFieldProperties, { props: { design: store, pageCount: 4 } });
    await fireEvent.click(view.getByRole("button", { name: "Sayfalara çoğalt" }));
    const scope = await waitFor(() => view.getByLabelText("Çoğaltma kapsamı"));
    await fireEvent.change(scope, { target: { value: "range" } });
    const rangeInput = await waitFor(() => view.getByLabelText("Hedef sayfa aralığı"));
    await fireEvent.input(rangeInput, { target: { value: "2-4" } });
    await fireEvent.change(view.getByLabelText("Çoğaltma adlandırması"), { target: { value: "linked" } });
    await fireEvent.click(view.getByRole("button", { name: "Çoğalt" }));
    expect(store.duplicateSelected).toHaveBeenCalledWith([1, 2, 3], "linked");
    view.unmount();

    const sigStore = makeDesign({ widget: { ...TEXT, field_name: "Signature1", kind: "Signature" } });
    const sigView = render(FormFieldProperties, { props: { design: sigStore, pageCount: 3 } });
    await fireEvent.click(sigView.getByRole("button", { name: "Sayfalara çoğalt" }));
    const naming = await waitFor(() => sigView.getByLabelText("Çoğaltma adlandırması"));
    expect(naming.disabled).toBe(true);
    expect(naming.value).toBe("unique");
  });

  it("dispatches batched alignment move ops when multiple widgets are selected", async () => {
    const w0 = { ...TEXT, annot_index: 0, field_name: "A", normalized_rect: { x: 0.1, y: 0.1, width: 0.2, height: 0.05 } };
    const w1 = { ...TEXT, annot_index: 1, field_name: "B", normalized_rect: { x: 0.5, y: 0.3, width: 0.3, height: 0.05 } };
    const store = makeDesign({ widget: w0, widgets: [w0, w1] });
    const { getByRole } = render(FormFieldProperties, { props: { design: store } });

    await fireEvent.click(getByRole("button", { name: "Hizala ve dağıt" }));
    await fireEvent.click(await waitFor(() => getByRole("button", { name: "Sola" })));
    expect(store.moveMany).toHaveBeenCalledTimes(1);
    expect(store.moveMany.mock.calls[0][0]).toEqual([
      { op: "move", pageIndex: 0, annotIndex: 1, fieldName: "B", normalizedRect: { x: 0.1, y: 0.3, width: 0.3, height: 0.05 } },
    ]);
  });

  it("changes page /Tabs order and reorders page widgets via Sekme sırası popover", async () => {
    const w0 = { ...TEXT, annot_index: 2, field_name: "First" };
    const w1 = { ...TEXT, annot_index: 5, field_name: "Second" };
    const activePage = { sessionId: "s", contentGeneration: 1, pageIndex: 0, widgets: [w0, w1], tabOrder: "R" };
    const store = makeDesign({ activePage });
    const { getByRole, getByLabelText } = render(FormFieldProperties, { props: { design: store } });

    await fireEvent.click(getByRole("button", { name: "Sekme sırası" }));
    const tabSelect = await waitFor(() => getByLabelText("Sayfa sekme sırası"));
    expect(tabSelect.value).toBe("R");
    await fireEvent.change(tabSelect, { target: { value: "S" } });
    expect(store.setPageTabOrder).toHaveBeenCalledWith(activePage, "S");

    await fireEvent.click(getByLabelText("Second yukarı taşı"));
    expect(store.reorderPageWidgets).toHaveBeenCalledWith(activePage, [5, 2]);
  });

  it("does not send an unchanged name", async () => {
    const store = makeDesign({ widget: TEXT });
    const { getByLabelText, getByRole } = render(FormFieldProperties, { props: { design: store } });
    await fireEvent.click(getByRole("button", { name: "Alan özellikleri" }));
    await fireEvent.blur(await waitFor(() => getByLabelText("Alan adı")));
    expect(store.updateSelected).not.toHaveBeenCalled();
  });
});
