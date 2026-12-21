import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";

// UI tests only: the cryptography is exercised for real in
// src-tauri/tests/signature_signing_native.rs. Here the guarded actions are mocked.
const actionMocks = vi.hoisted(() => ({
  getSignatureSettingsAction: vi.fn(),
  inspectSigningIdentityAction: vi.fn(),
  startPadesSigningAction: vi.fn(),
  listKeychainIdentitiesAction: vi.fn(),
  startPadesKeychainSigningAction: vi.fn(),
}));
const dialogMocks = vi.hoisted(() => ({ open: vi.fn(), save: vi.fn() }));

vi.mock("../services/actions.js", () => actionMocks);
vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);

import SigningDialog from "./SigningDialog.svelte";
import { SIGNING_RESULT_TEXT } from "../services/padesSigning.js";

const SECRET = "TEST-ONLY-ui-secret";

const SUMMARY = {
  subject: "CN=TEST ONLY Signer RSA,O=TEST ONLY,C=TR",
  issuer: "CN=TEST ONLY Intermediate CA,O=TEST ONLY,C=TR",
  serial_hex: "01",
  not_before: "2026-01-01T00:00:00Z",
  not_after: "2046-01-01T00:00:00Z",
  algorithm: "RSA-PKCS1v15-2048",
  digest_algorithm: "SHA-256",
  sha256_fingerprint: "ab".repeat(32),
  chain_certificate_count: 2,
  warnings: ["no_key_usage"],
  trust_evaluated: false,
};

const REPORT = {
  schema_version: 1,
  target_path: "/tmp/rapor_imzali.pdf",
  field_name: "Signature2",
  signature_algorithm: "RSA-PKCS1v15-2048",
  digest_algorithm: "SHA-256",
  preserved_signature_count: 1,
  trust_status: "not_checked",
};

const KEYCHAIN_ID = "cd".repeat(32);
const LISTING = {
  identities: [
    { id: KEYCHAIN_ID, certificate: { ...SUMMARY, subject: "CN=TEST ONLY Keychain Signer,O=TEST ONLY,C=TR", warnings: [] } },
  ],
  skipped_count: 1,
};

function deferredJob() {
  let resolve;
  let reject;
  const promise = new Promise((resolvePromise, rejectPromise) => {
    resolve = resolvePromise;
    reject = rejectPromise;
  });
  return { handle: { jobId: "job", promise, cancel: vi.fn(() => Promise.resolve()) }, resolve, reject };
}

const passwordInput = () => document.getElementById("pkcs12-password");

async function chooseAndInspect() {
  await fireEvent.click(screen.getByRole("button", { name: "Dosya seç…" }));
  await waitFor(() => expect(passwordInput()).toBeTruthy());
  await fireEvent.input(passwordInput(), { target: { value: SECRET } });
  await fireEvent.click(screen.getByRole("button", { name: "Sertifikayı göster" }));
}

describe("SigningDialog", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    actionMocks.getSignatureSettingsAction.mockReset().mockResolvedValue({
      trust: { use_platform_trust_store: true, custom_trust_anchors_pem: [] },
      ltv: { tsa_endpoints: [], default_tsa_id: null, offline_only: true, allow_revocation_network: false, allow_http_for_ocsp_crl: true },
    });
    actionMocks.inspectSigningIdentityAction.mockReset().mockResolvedValue(SUMMARY);
    actionMocks.startPadesSigningAction.mockReset();
    actionMocks.listKeychainIdentitiesAction.mockReset().mockResolvedValue(LISTING);
    actionMocks.startPadesKeychainSigningAction.mockReset();
    dialogMocks.open.mockReset().mockResolvedValue("/keys/TEST-ONLY.p12");
    dialogMocks.save.mockReset().mockResolvedValue("/tmp/rapor_imzali.pdf");
  });

  afterEach(() => {
    cleanup();
    Element.prototype.animate = originalAnimate;
  });

  it("shows the certificate summary, signs, clears the password and offers to open the result", async () => {
    const job = deferredJob();
    actionMocks.startPadesSigningAction.mockReturnValue(job.handle);
    const onsigned = vi.fn();
    const onopen = vi.fn();
    const onclose = vi.fn();
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 4, fileName: "rapor.pdf", onsigned, onopen, onclose } });

    await chooseAndInspect();
    expect(actionMocks.inspectSigningIdentityAction).toHaveBeenCalledWith("/keys/TEST-ONLY.p12", SECRET);
    expect(await screen.findByText("CN=TEST ONLY Signer RSA,O=TEST ONLY,C=TR")).toBeTruthy();
    expect(screen.getByText(/anahtar kullanımı \(KeyUsage\) belirtilmemiş/)).toBeTruthy();
    expect(screen.getByText(/güven zinciri ve iptal durumu değerlendirilmez/)).toBeTruthy();

    await fireEvent.click(screen.getByRole("button", { name: "İmzala ve kaydet…" }));
    await waitFor(() =>
      expect(actionMocks.startPadesSigningAction).toHaveBeenCalledWith("s", 4, "/keys/TEST-ONLY.p12", SECRET, "/tmp/rapor_imzali.pdf"),
    );
    expect(dialogMocks.save).toHaveBeenCalledWith(expect.objectContaining({ defaultPath: "rapor_imzali.pdf" }));
    // The request has left: the field no longer holds the password while the job runs.
    expect(passwordInput().value).toBe("");
    job.resolve(REPORT);

    expect(await screen.findByText(SIGNING_RESULT_TEXT)).toBeTruthy();
    expect(screen.getByText(/Önceki 1 imza korundu/)).toBeTruthy();
    expect(onsigned).toHaveBeenCalledWith(SIGNING_RESULT_TEXT);
    expect(document.body.textContent).not.toContain(SECRET);
    await fireEvent.click(screen.getByRole("button", { name: "İmzalı dosyayı aç" }));
    expect(onclose).toHaveBeenCalled();
    expect(onopen).toHaveBeenCalledWith("/tmp/rapor_imzali.pdf");
  });

  it("maps a wrong password to a typed message without echoing it and clears the field", async () => {
    actionMocks.inspectSigningIdentityAction.mockRejectedValue(
      Object.assign(new Error(`ignored ${SECRET}`), { code: "SIGNATURE_PKCS12_PASSWORD_INVALID" }),
    );
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 1 } });
    await chooseAndInspect();
    expect(await screen.findByRole("alert")).toHaveProperty("textContent", "PKCS#12 parolası yanlış.");
    expect(passwordInput().value).toBe("");
    expect(document.body.textContent).not.toContain(SECRET);
    expect(screen.getByRole("button", { name: "İmzala ve kaydet…" }).disabled).toBe(true);
  });

  it("explains a refused signature (DocMDP P=1) and writes nothing", async () => {
    const job = deferredJob();
    actionMocks.startPadesSigningAction.mockReturnValue(job.handle);
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 1 } });
    await chooseAndInspect();
    await screen.findByText("CN=TEST ONLY Signer RSA,O=TEST ONLY,C=TR");
    await fireEvent.click(screen.getByRole("button", { name: "İmzala ve kaydet…" }));
    await waitFor(() => expect(actionMocks.startPadesSigningAction).toHaveBeenCalled());
    job.reject(Object.assign(new Error("x"), { code: "SIGNATURE_PERMISSION_DENIED" }));
    expect((await screen.findByRole("alert")).textContent).toContain("DocMDP P=1");
    expect(passwordInput().value).toBe("");
  });

  it("cancels a running job when the document changes and drops its result", async () => {
    const job = deferredJob();
    actionMocks.startPadesSigningAction.mockReturnValue(job.handle);
    const { rerender } = render(SigningDialog, { props: { sessionId: "s", contentGeneration: 1 } });
    await chooseAndInspect();
    await screen.findByText("CN=TEST ONLY Signer RSA,O=TEST ONLY,C=TR");
    await fireEvent.click(screen.getByRole("button", { name: "İmzala ve kaydet…" }));
    await waitFor(() => expect(actionMocks.startPadesSigningAction).toHaveBeenCalled());
    await rerender({ sessionId: "s", contentGeneration: 2 });
    await waitFor(() => expect(job.handle.cancel).toHaveBeenCalled());
    job.reject(Object.assign(new Error("cancelled"), { code: "SESSION_JOB_CANCELLED" }));
    expect((await screen.findByRole("alert")).textContent).toContain("hiçbir dosya yazılmadı");
    expect(screen.queryByText(SIGNING_RESULT_TEXT)).toBeNull();
  });

  it("does nothing when no target is chosen", async () => {
    dialogMocks.save.mockResolvedValue(null);
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 1 } });
    await chooseAndInspect();
    await screen.findByText("CN=TEST ONLY Signer RSA,O=TEST ONLY,C=TR");
    await fireEvent.click(screen.getByRole("button", { name: "İmzala ve kaydet…" }));
    await waitFor(() => expect(dialogMocks.save).toHaveBeenCalled());
    expect(actionMocks.startPadesSigningAction).not.toHaveBeenCalled();
    expect(passwordInput().value).toBe(SECRET);
  });

  it("offers the Keychain when available, signs without any password and opens the result", async () => {
    const job = deferredJob();
    actionMocks.startPadesKeychainSigningAction.mockReturnValue(job.handle);
    const onopen = vi.fn();
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 2, fileName: "rapor.pdf", keychainAvailable: true, onopen, onclose: vi.fn() } });

    // Keychain is the default source; there is no password field.
    expect(screen.getByLabelText("Anahtar Zinciri").checked).toBe(true);
    expect(document.getElementById("pkcs12-password")).toBeNull();
    await fireEvent.click(screen.getByRole("button", { name: "Kimlikleri yükle" }));
    // Listed once as a choice and once in the summary of the preselected identity.
    expect((await screen.findAllByText("CN=TEST ONLY Keychain Signer,O=TEST ONLY,C=TR")).length).toBe(2);
    expect(screen.getByText(/1 kimlik imza politikasına uymadığı için listelenmedi/)).toBeTruthy();
    // A single usable identity is preselected and summarised.
    expect(await screen.findByRole("group", { name: "Sertifika özeti" })).toBeTruthy();

    await fireEvent.click(screen.getByRole("button", { name: "İmzala ve kaydet…" }));
    await waitFor(() =>
      expect(actionMocks.startPadesKeychainSigningAction).toHaveBeenCalledWith("s", 2, KEYCHAIN_ID, "/tmp/rapor_imzali.pdf"),
    );
    expect(actionMocks.startPadesSigningAction).not.toHaveBeenCalled();
    expect(actionMocks.inspectSigningIdentityAction).not.toHaveBeenCalled();
    job.resolve(REPORT);
    expect(await screen.findByText(SIGNING_RESULT_TEXT)).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "İmzalı dosyayı aç" }));
    expect(onopen).toHaveBeenCalledWith("/tmp/rapor_imzali.pdf");
  });

  it("explains a cancelled Keychain prompt and an empty Keychain", async () => {
    const job = deferredJob();
    actionMocks.startPadesKeychainSigningAction.mockReturnValue(job.handle);
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 1, keychainAvailable: true } });
    await fireEvent.click(screen.getByRole("button", { name: "Kimlikleri yükle" }));
    await screen.findByRole("group", { name: "Sertifika özeti" });
    await fireEvent.click(screen.getByRole("button", { name: "İmzala ve kaydet…" }));
    await waitFor(() => expect(actionMocks.startPadesKeychainSigningAction).toHaveBeenCalled());
    job.reject(Object.assign(new Error("x"), { code: "SIGNATURE_USER_CANCELLED" }));
    expect((await screen.findByRole("alert")).textContent).toContain("iptal edildi");

    cleanup();
    actionMocks.listKeychainIdentitiesAction.mockResolvedValue({ identities: [], skipped_count: 0 });
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 1, keychainAvailable: true } });
    await fireEvent.click(screen.getByRole("button", { name: "Kimlikleri yükle" }));
    expect(await screen.findByText(/imzalamaya uygun bir kimlik bulunamadı/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "İmzala ve kaydet…" }).disabled).toBe(true);
  });

  it("switches to a PKCS#12 file on request and hides the Keychain where it is not available", async () => {
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 1, keychainAvailable: true } });
    await fireEvent.click(screen.getByLabelText("PKCS#12 dosyası (.p12/.pfx)"));
    expect(screen.getByRole("button", { name: "Dosya seç…" })).toBeTruthy();
    expect(actionMocks.listKeychainIdentitiesAction).not.toHaveBeenCalled();
    cleanup();
    render(SigningDialog, { props: { sessionId: "s", contentGeneration: 1, keychainAvailable: false } });
    expect(screen.queryByLabelText("Anahtar Zinciri")).toBeNull();
    expect(screen.getByRole("button", { name: "Dosya seç…" })).toBeTruthy();
  });

  it("locks buttons before save() resolves and aborts signing if session changes during Save picker", async () => {
    let resolveSave;
    dialogMocks.save.mockImplementationOnce(() => new Promise((resolve) => { resolveSave = resolve; }));
    const view = render(SigningDialog, { props: { sessionId: "doc-a", contentGeneration: 1 } });
    await chooseAndInspect();
    await screen.findByText("CN=TEST ONLY Signer RSA,O=TEST ONLY,C=TR");

    await fireEvent.click(screen.getByRole("button", { name: "İmzala ve kaydet…" }));
    await waitFor(() => expect(dialogMocks.save).toHaveBeenCalledOnce());
    expect(screen.getByRole("button", { name: "İmzalanıyor…" }).disabled).toBe(true);
    expect(screen.queryByRole("button", { name: "Kapat" })).toBeNull();

    await view.rerender({ sessionId: "doc-b", contentGeneration: 1 });
    resolveSave("/tmp/switched_signed.pdf");

    expect(await screen.findByText(/değişti; işlem başlatılmadı/)).toBeTruthy();
    expect(actionMocks.startPadesSigningAction).not.toHaveBeenCalled();
    expect(passwordInput().value).toBe("");
  });

  it("loads TSA settings for PAdES B-T/B-LT/B-LTA, warns on offline mode, and passes padesLevel + tsaEndpointId", async () => {
    const onOpenSignatureSettings = vi.fn();
    render(SigningDialog, {
      props: {
        sessionId: "s",
        contentGeneration: 4,
        fileName: "rapor.pdf",
        ltvAvailable: true,
        onOpenSignatureSettings,
      },
    });
    await chooseAndInspect();
    await screen.findByText("CN=TEST ONLY Signer RSA,O=TEST ONLY,C=TR");

    // Switching to PAdES B-T while offline_only is true blocks signing and warns no silent downgrade
    await fireEvent.click(screen.getByLabelText(/PAdES B-T/));
    await waitFor(() => expect(actionMocks.getSignatureSettingsAction).toHaveBeenCalledOnce());
    expect(await screen.findByText(/sessizce B-B seviyesine düşülmez/i)).toBeTruthy();
    expect(screen.getByRole("button", { name: "İmzala ve kaydet…" }).disabled).toBe(true);
    await fireEvent.click(screen.getByRole("button", { name: "İmza Ayarlarını Aç…" }));
    expect(onOpenSignatureSettings).toHaveBeenCalledOnce();

    // Now simulate online mode with a configured TSA endpoint and sign at B-LTA
    cleanup();
    actionMocks.getSignatureSettingsAction.mockResolvedValue({
      trust: { use_platform_trust_store: true, custom_trust_anchors_pem: [] },
      ltv: {
        tsa_endpoints: [
          { id: "tsa-1", label: "Kurumsal TSA", url: "https://tsa.example.invalid/tsp", timeout_secs: 10, enabled: true },
        ],
        default_tsa_id: "tsa-1",
        offline_only: false,
        allow_revocation_network: true,
        allow_http_for_ocsp_crl: true,
      },
    });
    const job = deferredJob();
    actionMocks.startPadesSigningAction.mockReturnValue(job.handle);
    render(SigningDialog, {
      props: { sessionId: "s", contentGeneration: 4, fileName: "rapor.pdf", ltvAvailable: true },
    });
    await chooseAndInspect();
    await screen.findByText("CN=TEST ONLY Signer RSA,O=TEST ONLY,C=TR");

    await fireEvent.click(screen.getByLabelText(/PAdES B-LTA/));
    expect(await screen.findByLabelText("Zaman damgası sunucusu (TSA)")).toBeTruthy();
    await fireEvent.click(screen.getByRole("button", { name: "İmzala ve kaydet…" }));
    await waitFor(() =>
      expect(actionMocks.startPadesSigningAction).toHaveBeenCalledWith(
        "s",
        4,
        "/keys/TEST-ONLY.p12",
        SECRET,
        "/tmp/rapor_imzali.pdf",
        { padesLevel: "pades_b_l_t_a", tsaEndpointId: "tsa-1" },
      ),
    );
    job.resolve({
      ...REPORT,
      pades_level: "pades_b_l_t_a",
      timestamp_gen_time: "2026-12-21T10:00:00Z",
      dss_embedded: true,
      archive_timestamp_embedded: true,
    });
    expect(await screen.findByText(/PAdES seviyesi: PAdES B-LTA/)).toBeTruthy();
    expect(screen.getByText(/2026-12-21T10:00:00Z/)).toBeTruthy();
    expect(screen.getByText(/Doğrulama verileri \(\/DSS\) belgeye gömüldü/)).toBeTruthy();
    expect(screen.getByText(/Arşiv zaman damgası \(\/DocTimeStamp\) eklendi/)).toBeTruthy();
  });
});
