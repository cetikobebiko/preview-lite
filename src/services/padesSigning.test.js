import { describe, expect, it, vi } from "vitest";

const clientMocks = vi.hoisted(() => ({ callBackend: vi.fn() }));
vi.mock("./backend/client.js", () => clientMocks);

import {
  SIGNING_RESULT_TEXT,
  SIGNING_SCOPE_TEXT,
  certificateSummaryRows,
  certificateWarnings,
  signedFileName,
  signingErrorMessage,
  signingResultDetails,
  keychainListingNote,
} from "./padesSigning.js";
import {
  inspectSigningIdentity,
  listKeychainIdentities,
  startPadesKeychainSigning,
  startPadesSigning,
} from "./backend/signing.js";
import {
  inspectSigningIdentityAction,
  listKeychainIdentitiesAction,
  startPadesKeychainSigningAction,
  startPadesSigningAction,
} from "./actions.js";
import { FeatureUnavailableError } from "../featureActionGuard.js";

describe("PAdES signing texts", () => {
  it("never claims a timestamp, LTV or trusted signature", () => {
    for (const text of [SIGNING_RESULT_TEXT, SIGNING_SCOPE_TEXT]) {
      expect(text).not.toMatch(/zaman damgalı|güvenilir imza|LTV etkin/i);
    }
    expect(SIGNING_RESULT_TEXT).toBe(
      "İmza oluşturuldu ve kriptografik olarak doğrulandı; güven zinciri değerlendirilmedi.",
    );
  });

  it("maps every typed backend error and falls back without echoing the message", () => {
    expect(signingErrorMessage({ code: "SIGNATURE_PKCS12_LEGACY_UNSUPPORTED" })).toContain("yeniden dışa aktarın");
    expect(signingErrorMessage({ code: "SIGNATURE_TARGET_PROTECTED_PATH" })).toContain("Başka bir hedef");
    expect(signingErrorMessage({ code: "SIGNATURE_SOURCE_CHANGED" })).toContain("hiçbir dosya yazılmadı");
    const unknown = signingErrorMessage({ code: "SOMETHING_NEW", message: "secret-in-message" });
    expect(unknown).not.toContain("secret-in-message");
  });

  it("formats the summary, warnings, result and default file name", () => {
    const rows = certificateSummaryRows({
      subject: "CN=A",
      issuer: "CN=B",
      not_before: "x",
      not_after: "y",
      algorithm: "ECDSA-P384",
      digest_algorithm: "SHA-384",
      sha256_fingerprint: "f",
    });
    expect(rows.map(([label]) => label)).toEqual(["Konu", "Düzenleyen", "Geçerlilik", "Algoritma", "SHA-256 parmak izi"]);
    expect(certificateWarnings({ warnings: ["self_issued"] })[0]).toContain("kendinden imzalı");
    expect(signingResultDetails({ field_name: "Signature1", signature_algorithm: "ECDSA-P256", digest_algorithm: "SHA-256", preserved_signature_count: 0 })).toHaveLength(1);
    expect(signedFileName("rapor.PDF")).toBe("rapor_imzali.pdf");
    expect(signedFileName("")).toBe("belge_imzali.pdf");
  });
});

describe("PAdES signing backend wrappers and guarded actions", () => {
  it("sends the password in exactly one call each and returns only the outcome", async () => {
    clientMocks.callBackend.mockReset().mockResolvedValue({ subject: "CN=A" });
    await inspectSigningIdentity("/k.p12", "pw");
    expect(clientMocks.callBackend).toHaveBeenCalledTimes(1);
    expect(clientMocks.callBackend).toHaveBeenCalledWith("inspectPkcs12SigningIdentity", { pkcs12Path: "/k.p12", password: "pw" });

    clientMocks.callBackend.mockReset().mockResolvedValue({ status: "completed", value: { field_name: "Signature1" }, cleanup: null });
    const handle = startPadesSigning("session-1", 7, "/k.p12", "pw", "/out.pdf");
    await expect(handle.promise).resolves.toEqual({ field_name: "Signature1" });
    expect(clientMocks.callBackend).toHaveBeenCalledTimes(1);
    expect(clientMocks.callBackend).toHaveBeenCalledWith("createSessionPadesSignature", {
      jobId: handle.jobId,
      sessionId: "session-1",
      expectedContentGeneration: 7,
      pkcs12Path: "/k.p12",
      password: "pw",
      targetPath: "/out.pdf",
    });
  });

  it("refuses before IPC when the feature cannot run", async () => {
    clientMocks.callBackend.mockReset();
    const blocked = { build: "production", platform: "unknown" };
    await expect(inspectSigningIdentityAction("/k.p12", "pw", blocked)).rejects.toBeInstanceOf(FeatureUnavailableError);
    expect(() => startPadesSigningAction("s", 1, "/k.p12", "pw", "/o.pdf", blocked)).toThrow(FeatureUnavailableError);
    expect(clientMocks.callBackend).not.toHaveBeenCalled();
  });

  it("G3b: Keychain wrappers carry no password and are gated on macOS", async () => {
    clientMocks.callBackend.mockReset().mockResolvedValue({ identities: [], skipped_count: 0 });
    await listKeychainIdentities();
    expect(clientMocks.callBackend).toHaveBeenCalledWith("listKeychainSigningIdentities");
    clientMocks.callBackend.mockReset().mockResolvedValue({ status: "completed", value: {}, cleanup: null });
    const handle = startPadesKeychainSigning("s", 3, "ab".repeat(32), "/o.pdf");
    await handle.promise;
    const [, payload] = clientMocks.callBackend.mock.calls[0];
    expect(payload).toEqual({ jobId: handle.jobId, sessionId: "s", expectedContentGeneration: 3, certificateSha256: "ab".repeat(32), targetPath: "/o.pdf" });
    expect(JSON.stringify(payload)).not.toMatch(/password/i);

    clientMocks.callBackend.mockReset();
    const windows = { build: "production", platform: "windows" };
    await expect(listKeychainIdentitiesAction(windows)).rejects.toBeInstanceOf(FeatureUnavailableError);
    expect(() => startPadesKeychainSigningAction("s", 1, "ab".repeat(32), "/o.pdf", windows)).toThrow(FeatureUnavailableError);
    expect(clientMocks.callBackend).not.toHaveBeenCalled();
    const mac = { build: "production", platform: "macos" };
    clientMocks.callBackend.mockResolvedValue({ identities: [], skipped_count: 2 });
    await expect(listKeychainIdentitiesAction(mac)).resolves.toEqual({ identities: [], skipped_count: 2 });
  });

  it("G3b: explains the Keychain listing", () => {
    expect(keychainListingNote({ identities: [], skipped_count: 0 })).toContain("bulunamadı");
    expect(keychainListingNote({ identities: [], skipped_count: 3 })).toContain("3 kimlik");
    expect(keychainListingNote({ identities: [{}], skipped_count: 0 })).toBe("");
  });
});
