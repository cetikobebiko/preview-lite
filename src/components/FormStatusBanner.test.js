import { afterEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/svelte";
import { createFormDraftState } from "../stores/formDraftState.svelte.js";
import { DOCUMENT_SESSION_CONTEXT } from "../stores/documentSession.svelte.js";
import FormStatusBanner from "./FormStatusBanner.svelte";

afterEach(() => cleanup());

describe("FormStatusBanner", () => {
  it("renders nothing for normal AcroForm or non-form documents without glyph warnings", () => {
    const drafts = createFormDraftState();
    drafts.bindSession("s1");
    drafts.setFormInfo({ form_type: "AcroForm", signature_count: 0, signatures_forbid_changes: false });
    const { queryByTestId } = render(FormStatusBanner, { props: { formDrafts: drafts } });
    expect(queryByTestId("form-status-banners")).toBeNull();
  });

  it("shows a dismissible read-only notice for dynamic XfaFull documents", async () => {
    const drafts = createFormDraftState();
    drafts.bindSession("s1");
    drafts.setFormInfo({ form_type: "XfaFull", signature_count: 0, signatures_forbid_changes: false });

    const { getByTestId, getByLabelText, queryByTestId } = render(FormStatusBanner, {
      props: { formDrafts: drafts },
    });
    const banner = getByTestId("xfa-full-banner");
    expect(banner.textContent).toContain("Dinamik XFA");
    expect(banner.textContent).toContain("salt okunur");

    await fireEvent.click(getByLabelText("XFA bildirimini kapat"));
    expect(queryByTestId("xfa-full-banner")).toBeNull();
  });

  it("shows a dismissible AcroForm-only notice for hybrid XfaForeground documents", async () => {
    const drafts = createFormDraftState();
    drafts.bindSession("s1");
    drafts.setFormInfo({ form_type: "XfaForeground", signature_count: 0, signatures_forbid_changes: false });

    const { getByTestId, getByLabelText, queryByTestId } = render(FormStatusBanner, {
      props: { formDrafts: drafts },
    });
    const banner = getByTestId("xfa-hybrid-banner");
    expect(banner.textContent).toContain("Karma XFA / AcroForm");
    expect(banner.textContent).toContain("Yalnızca AcroForm katmanı");

    await fireEvent.click(getByLabelText("XFA bildirimini kapat"));
    expect(queryByTestId("xfa-hybrid-banner")).toBeNull();
  });

  it("shows deduplicated undrawn chars in a dismissible warning banner and re-shows on new warnings", async () => {
    const drafts = createFormDraftState();
    drafts.bindSession("s1");
    drafts.applyAppearanceWarnings(3, ["a", "b"], [
      { pageIndex: 0, annotIndex: 0, fieldName: "a", undrawnChars: ["ğ", "ı"], storedValue: "Çağrı" },
      { pageIndex: 0, annotIndex: 1, fieldName: "b", undrawnChars: ["ı", "İ"], storedValue: "İstanbul" },
    ]);

    const { getByTestId, getByLabelText, queryByTestId } = render(FormStatusBanner, {
      props: { formDrafts: drafts },
    });
    const banner = getByTestId("glyph-loss-banner");
    expect(banner.textContent).toContain("ğ, ı, İ");
    expect(banner.textContent).toContain("/V");

    await fireEvent.click(getByLabelText("Görünüm karakter uyarısını kapat"));
    expect(queryByTestId("glyph-loss-banner")).toBeNull();

    // A new warning re-surfaces the banner.
    drafts.applyAppearanceWarnings(4, ["c"], [
      { pageIndex: 0, annotIndex: 2, fieldName: "c", undrawnChars: ["Ğ"], storedValue: "Ğ" },
    ]);
    await Promise.resolve();
    expect(getByTestId("glyph-loss-banner").textContent).toContain("Ğ");
  });

  it("shows a dismissible banner when fillForms permission is denied on an AcroForm document", async () => {
    const drafts = createFormDraftState();
    drafts.bindSession("enc-form");
    drafts.setFormInfo({ form_type: "AcroForm", signature_count: 0, signatures_forbid_changes: false });
    const documentSession = {
      activeSessionId: "enc-form",
      active: {
        id: "enc-form",
        encrypted: true,
        editable: true,
        permissions: {
          modify: true,
          annotate: true,
          fillForms: false,
          assemble: true,
          authorForms: false,
          print: true,
          copy: true,
        },
      },
    };
    const { getByTestId, getByLabelText, queryByTestId } = render(FormStatusBanner, {
      props: { formDrafts: drafts },
      context: new Map([[DOCUMENT_SESSION_CONTEXT, documentSession]]),
    });

    const banner = getByTestId("form-permission-banner");
    expect(banner.textContent).toContain("Form doldurma kapalı");

    await fireEvent.click(getByLabelText("Form izin bildirimini kapat"));
    expect(queryByTestId("form-permission-banner")).toBeNull();
  });
});
