import { describe, expect, it } from "vitest";
import {
  ALL_DOCUMENT_PERMISSIONS,
  getDocumentPermissions,
  hasPartialEditRestrictions,
  isEncryptedSession,
  permissionDeniedReason,
} from "./documentPermissions.js";

describe("documentPermissions", () => {
  it("falls back to all permissions granted when session or fields are missing", () => {
    expect(getDocumentPermissions(null)).toEqual(ALL_DOCUMENT_PERMISSIONS);
    expect(getDocumentPermissions(undefined)).toEqual(ALL_DOCUMENT_PERMISSIONS);
    expect(getDocumentPermissions({})).toEqual(ALL_DOCUMENT_PERMISSIONS);
    expect(hasPartialEditRestrictions(null)).toBe(false);
    expect(hasPartialEditRestrictions({})).toBe(false);
    expect(isEncryptedSession(null)).toBe(false);
  });

  it("returns all permissions for an unencrypted editable document and respects editable=false", () => {
    const plain = { id: "s1", encrypted: false, editable: true };
    expect(getDocumentPermissions(plain)).toEqual(ALL_DOCUMENT_PERMISSIONS);
    expect(hasPartialEditRestrictions(plain)).toBe(false);
    expect(isEncryptedSession(plain)).toBe(false);

    const legacyReadOnly = { id: "s2", editable: false, readOnlyReason: "salt okunur" };
    expect(getDocumentPermissions(legacyReadOnly)).toEqual({
      modify: false,
      annotate: false,
      fillForms: false,
      assemble: false,
      authorForms: false,
      print: true,
      copy: true,
    });
    expect(hasPartialEditRestrictions(legacyReadOnly)).toBe(false);
  });

  it("handles encrypted documents with full permissions without reporting partial restrictions", () => {
    const fullEncrypted = {
      id: "enc-full",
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
    };
    expect(getDocumentPermissions(fullEncrypted)).toEqual(ALL_DOCUMENT_PERMISSIONS);
    expect(hasPartialEditRestrictions(fullEncrypted)).toBe(false);
    expect(isEncryptedSession(fullEncrypted)).toBe(true);

    // Non-mutation restrictions (print/copy) alone are not partial edit restrictions.
    const noCopyOnly = {
      ...fullEncrypted,
      permissions: { ...fullEncrypted.permissions, print: false, copy: false },
    };
    expect(getDocumentPermissions(noCopyOnly)).toEqual({
      ...ALL_DOCUMENT_PERMISSIONS,
      print: false,
      copy: false,
    });
    expect(hasPartialEditRestrictions(noCopyOnly)).toBe(false);
  });

  it("handles encrypted documents with partial mutation permissions", () => {
    const formFillOnly = {
      id: "enc-partial",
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
    };
    expect(getDocumentPermissions(formFillOnly)).toEqual({
      modify: false,
      annotate: false,
      fillForms: true,
      assemble: false,
      authorForms: false,
      print: true,
      copy: false,
    });
    expect(hasPartialEditRestrictions(formFillOnly)).toBe(true);

    // Missing individual fields in session.permissions fall back defensively to session.editable !== false.
    const sparseEncrypted = {
      id: "enc-sparse",
      encrypted: true,
      editable: true,
      permissions: { modify: false },
    };
    expect(getDocumentPermissions(sparseEncrypted)).toEqual({
      modify: false,
      annotate: true,
      fillForms: true,
      assemble: true,
      authorForms: true,
      print: true,
      copy: true,
    });
    expect(hasPartialEditRestrictions(sparseEncrypted)).toBe(true);
  });

  it("clamps mutation permissions to false when an encrypted document is read-only", () => {
    const readOnly = {
      id: "enc-ro",
      encrypted: true,
      editable: false,
      readOnlyReason: "Belge izinleri düzenlemeye kapalı (yalnız görüntüleme)",
      permissions: {
        modify: false,
        annotate: false,
        fillForms: false,
        assemble: false,
        authorForms: false,
        print: true,
        copy: false,
      },
    };
    expect(getDocumentPermissions(readOnly)).toEqual({
      modify: false,
      annotate: false,
      fillForms: false,
      assemble: false,
      authorForms: false,
      print: true,
      copy: false,
    });
    // Read-only documents get the read-only toast, not the partial-restrictions toast.
    expect(hasPartialEditRestrictions(readOnly)).toBe(false);

    const readOnlyMissingPerms = { id: "enc-ro-legacy", encrypted: true, editable: false };
    expect(getDocumentPermissions(readOnlyMissingPerms)).toEqual({
      modify: false,
      annotate: false,
      fillForms: false,
      assemble: false,
      authorForms: false,
      print: true,
      copy: true,
    });
    expect(hasPartialEditRestrictions(readOnlyMissingPerms)).toBe(false);
  });

  it("returns Turkish reason messages for every capability and unknown fallback", () => {
    expect(permissionDeniedReason("modify")).toContain("içeriğini değiştirmeye");
    expect(permissionDeniedReason("assemble")).toContain("sayfa düzenleme");
    expect(permissionDeniedReason("annotate")).toContain("açıklama");
    expect(permissionDeniedReason("fillForms")).toContain("form doldurma");
    expect(permissionDeniedReason("authorForms")).toContain("form alanı");
    expect(permissionDeniedReason("extractPages")).toContain("sayfa ayıklama");
    expect(permissionDeniedReason("flattenForms")).toContain("form düzleştirme");
    expect(permissionDeniedReason("unknown_cap")).toContain("güvenlik izinleri");
  });
});
