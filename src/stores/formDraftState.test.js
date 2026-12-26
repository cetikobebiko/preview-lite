import { describe, expect, it } from "vitest";
import { createFormDraftState } from "./formDraftState.svelte.js";

describe("form draft state", () => {
  it("keeps drafts per field name and clears them when the session changes", () => {
    const drafts = createFormDraftState();
    drafts.bindSession("session-a");
    drafts.set("name", { kind: "text", value: "Ada" });
    drafts.set("agree", { kind: "checkbox", checked: true });
    expect(drafts.count).toBe(2);
    expect(drafts.get("name")).toEqual({ kind: "text", value: "Ada" });

    drafts.bindSession("session-a");
    expect(drafts.count).toBe(2);

    drafts.bindSession("session-b");
    expect(drafts.count).toBe(0);
    expect(drafts.sessionId).toBe("session-b");
  });

  it("treats document field names as plain keys", () => {
    const drafts = createFormDraftState();
    expect(drafts.has("constructor")).toBe(false);
    expect(drafts.get("__proto__")).toBeUndefined();
    drafts.set("__proto__", { kind: "text", value: "x" });
    expect(drafts.get("__proto__")).toEqual({ kind: "text", value: "x" });
    drafts.discard("__proto__");
    expect(drafts.count).toBe(0);
  });

  it("returns a detached snapshot", () => {
    const drafts = createFormDraftState();
    drafts.set("langs", { kind: "choice", selected: [0, 2] });
    const snapshot = drafts.snapshot();
    snapshot[0][1].selected.push(9);
    expect(drafts.get("langs").selected).toEqual([0, 2]);
    drafts.discardAll();
    expect(drafts.count).toBe(0);
  });

  it("tracks appearance warnings per field, preserves them on own generation, and clears on external generation or session change", () => {
    const drafts = createFormDraftState();
    drafts.bindSession("session-a");

    drafts.applyAppearanceWarnings(5, ["ad_soyad"], [
      {
        pageIndex: 0,
        annotIndex: 1,
        fieldName: "ad_soyad",
        undrawnChars: ["ğ", "ı", "ğ", "İ"],
        storedValue: "Çağrı Yılmaz İstanbul",
      },
    ]);
    expect(drafts.hasAppearanceWarning("ad_soyad")).toBe(true);
    expect(drafts.undrawnChars).toEqual(["ğ", "ı", "İ"]);
    expect(drafts.warningsGeneration).toBe(5);

    // Same generation (from commit's own snapshot) keeps warnings intact.
    drafts.reconcileGeneration(5);
    expect(drafts.hasAppearanceWarning("ad_soyad")).toBe(true);

    // Editing another field cleanly preserves ad_soyad's warning and advances warningsGeneration.
    drafts.dismissGlyphBanner();
    expect(drafts.glyphBannerDismissed).toBe(true);
    drafts.applyAppearanceWarnings(6, ["other_field"], []);
    expect(drafts.hasAppearanceWarning("ad_soyad")).toBe(true);
    expect(drafts.warningsGeneration).toBe(6);
    expect(drafts.glyphBannerDismissed).toBe(true);

    // Re-editing ad_soyad cleanly removes its warning.
    drafts.applyAppearanceWarnings(7, ["ad_soyad"], []);
    expect(drafts.hasAppearanceWarning("ad_soyad")).toBe(false);
    expect(drafts.undrawnChars).toEqual([]);
    expect(drafts.warningsGeneration).toBeNull();

    // New warning re-opens dismissed banner, and external generation (e.g. Undo) clears it.
    drafts.applyAppearanceWarnings(8, ["city"], [
      { pageIndex: 0, annotIndex: 2, fieldName: "city", undrawnChars: ["ı"], storedValue: "Iğdır" },
    ]);
    expect(drafts.glyphBannerDismissed).toBe(false);
    drafts.reconcileGeneration(9);
    expect(drafts.appearanceWarnings).toEqual([]);
    expect(drafts.warningsGeneration).toBeNull();
  });

  it("tracks FormInfo XFA state and resets dismissals on session switch", () => {
    const drafts = createFormDraftState();
    drafts.bindSession("s1");
    expect(drafts.formType).toBe("None");
    expect(drafts.isXfaFull).toBe(false);
    expect(drafts.isXfaForeground).toBe(false);
    expect(drafts.hasInteractiveForm).toBe(false);

    drafts.setFormInfo({ form_type: "XfaFull", signature_count: 0, signatures_forbid_changes: false });
    expect(drafts.isXfaFull).toBe(true);
    expect(drafts.hasInteractiveForm).toBe(false);
    drafts.dismissXfaBanner();
    expect(drafts.xfaBannerDismissed).toBe(true);

    drafts.setFormInfo({ form_type: "XfaForeground", signature_count: 1, signatures_forbid_changes: false });
    expect(drafts.isXfaFull).toBe(false);
    expect(drafts.isXfaForeground).toBe(true);
    expect(drafts.hasInteractiveForm).toBe(true);

    drafts.bindSession("s2");
    expect(drafts.formInfo).toBeNull();
    expect(drafts.xfaBannerDismissed).toBe(false);
  });

  it("remaps draft target page indices on page mutations and drops drafts on replaced/deleted pages", () => {
    const drafts = createFormDraftState();
    drafts.bindSession("session-a");
    drafts.set("keepBefore", { kind: "text", value: "A", target: { pageIndex: 0, annotIndex: 1 } });
    drafts.set("replaced", { kind: "checkbox", checked: true, target: { pageIndex: 1, annotIndex: 2 } });
    drafts.set("shiftAfter", { kind: "radio", target: { pageIndex: 3, annotIndex: 4 } });

    // Replace page 1 with 2 pages: 0 -> 0, 1 -> -1, 2 -> 3, 3 -> 4
    const changed = drafts.remapPages((idx) => (idx === 0 ? 0 : idx === 1 ? -1 : idx + 1));
    expect(changed).toBe(true);
    expect(drafts.get("keepBefore")?.target).toEqual({ pageIndex: 0, annotIndex: 1 });
    expect(drafts.has("replaced")).toBe(false);
    expect(drafts.get("shiftAfter")?.target).toEqual({ pageIndex: 4, annotIndex: 4 });
    expect(drafts.count).toBe(2);

    // Identity mapping reports no change.
    expect(drafts.remapPages((idx) => idx)).toBe(false);
  });
});
