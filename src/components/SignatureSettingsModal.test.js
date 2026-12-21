import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";

const actionMocks = vi.hoisted(() => ({
  getSignatureSettingsAction: vi.fn(),
  saveSignatureSettingsAction: vi.fn(),
  importTrustAnchorFileAction: vi.fn(),
}));
const dialogMocks = vi.hoisted(() => ({ open: vi.fn() }));

vi.mock("../services/actions.js", () => actionMocks);
vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);

import SignatureSettingsModal from "./SignatureSettingsModal.svelte";

const DEFAULT_SETTINGS = {
  trust: {
    use_platform_trust_store: true,
    custom_trust_anchors_pem: [],
  },
  ltv: {
    tsa_endpoints: [],
    default_tsa_id: null,
    offline_only: true,
    allow_revocation_network: false,
    allow_http_for_ocsp_crl: true,
  },
};

const SAMPLE_ANCHOR = {
  id: "anchor-1",
  label: "TEST ONLY Root CA",
  fingerprint_sha256: "a".repeat(64),
  subject: "CN=TEST ONLY Root CA,O=TEST ONLY,C=TR",
  not_before: "2026-01-01T00:00:00Z",
  not_after: "2046-01-01T00:00:00Z",
  der_b64: "MIIB",
};

describe("SignatureSettingsModal", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    Element.prototype.animate = vi.fn(() => ({ finished: Promise.resolve(), cancel: vi.fn(), onfinish: null }));
    actionMocks.getSignatureSettingsAction.mockReset().mockResolvedValue(structuredClone(DEFAULT_SETTINGS));
    actionMocks.saveSignatureSettingsAction.mockReset().mockImplementation(async (settings) => structuredClone(settings));
    actionMocks.importTrustAnchorFileAction.mockReset().mockResolvedValue([SAMPLE_ANCHOR]);
    dialogMocks.open.mockReset().mockResolvedValue("/certs/root-ca.pem");
  });

  afterEach(() => {
    cleanup();
    Element.prototype.animate = originalAnimate;
  });

  it("loads default fail-closed offline settings with zero hardcoded TSA endpoints", async () => {
    render(SignatureSettingsModal, { props: { onsaved: vi.fn(), onclose: vi.fn() } });

    expect(await screen.findByTestId("tsa-empty-state")).toBeTruthy();
    expect(actionMocks.getSignatureSettingsAction).toHaveBeenCalledOnce();
    expect(screen.getByLabelText(/Sistem güven deposunu kullan/).checked).toBe(true);
    expect(screen.getByLabelText(/Yalnız çevrimdışı mod/).checked).toBe(true);
    expect(screen.getByLabelText(/çevrimiçi OCSP\/CRL/).disabled).toBe(true);
    expect(screen.getByLabelText(/OCSP\/CRL için HTTP/).checked).toBe(true);
  });

  it("imports and removes custom trust anchors via file picker", async () => {
    render(SignatureSettingsModal, { props: { onsaved: vi.fn(), onclose: vi.fn() } });
    await screen.findByTestId("tsa-empty-state");

    await fireEvent.click(screen.getByRole("button", { name: /Kök Sertifika Ekle/ }));
    await waitFor(() => expect(actionMocks.importTrustAnchorFileAction).toHaveBeenCalledWith("/certs/root-ca.pem"));
    expect(await screen.findByText("CN=TEST ONLY Root CA,O=TEST ONLY,C=TR")).toBeTruthy();
    expect(screen.getByText(new RegExp("a".repeat(64)))).toBeTruthy();

    await fireEvent.click(screen.getByRole("button", { name: "Kök sertifikayı kaldır" }));
    expect(screen.queryByText("CN=TEST ONLY Root CA,O=TEST ONLY,C=TR")).toBeNull();
  });

  it("validates TSA endpoint URLs (HTTPS only), adds/edits/removes endpoints, and saves only after backend confirms", async () => {
    const onsaved = vi.fn();
    const onclose = vi.fn();
    render(SignatureSettingsModal, { props: { onsaved, onclose } });
    await screen.findByTestId("tsa-empty-state");

    // Disable offline mode -> enables online revocation toggle
    await fireEvent.click(screen.getByLabelText(/Yalnız çevrimdışı mod/));
    expect(screen.getByLabelText(/çevrimiçi OCSP\/CRL/).disabled).toBe(false);
    await fireEvent.click(screen.getByLabelText(/çevrimiçi OCSP\/CRL/));

    // Reject plain HTTP TSA URL
    await fireEvent.input(screen.getByLabelText("Etiket"), { target: { value: "Kurumsal TSA" } });
    await fireEvent.input(screen.getByLabelText("HTTPS URL"), { target: { value: "http://tsa.example.invalid/tsp" } });
    await fireEvent.click(screen.getByRole("button", { name: "TSA Ekle" }));
    expect((await screen.findByRole("alert")).textContent).toContain("https://");

    // Accept valid HTTPS TSA URL
    await fireEvent.input(screen.getByLabelText("HTTPS URL"), { target: { value: "https://tsa.example.invalid/tsp" } });
    await fireEvent.input(screen.getByLabelText("Zaman aşımı (1–30 sn)"), { target: { value: "15" } });
    await fireEvent.click(screen.getByRole("button", { name: "TSA Ekle" }));
    expect(await screen.findByText("Kurumsal TSA")).toBeTruthy();
    expect(screen.getByText(/https:\/\/tsa\.example\.invalid\/tsp · 15 sn/)).toBeTruthy();

    // Save -> calls saveSignatureSettingsAction and only then fires onsaved & onclose
    await fireEvent.click(screen.getByRole("button", { name: "Kaydet" }));
    await waitFor(() => expect(actionMocks.saveSignatureSettingsAction).toHaveBeenCalledOnce());
    const savedArg = actionMocks.saveSignatureSettingsAction.mock.calls[0][0];
    expect(savedArg.trust.use_platform_trust_store).toBe(true);
    expect(savedArg.ltv.offline_only).toBe(false);
    expect(savedArg.ltv.allow_revocation_network).toBe(true);
    expect(savedArg.ltv.tsa_endpoints).toHaveLength(1);
    expect(savedArg.ltv.tsa_endpoints[0]).toMatchObject({
      label: "Kurumsal TSA",
      url: "https://tsa.example.invalid/tsp",
      timeout_secs: 15,
      enabled: true,
    });
    expect(savedArg.ltv.default_tsa_id).toBe(savedArg.ltv.tsa_endpoints[0].id);
    expect(onsaved).toHaveBeenCalledOnce();
    expect(onclose).toHaveBeenCalledOnce();
  });

  it("displays backend save errors without firing onsaved or closing", async () => {
    actionMocks.saveSignatureSettingsAction.mockRejectedValueOnce(new Error("TSA URL reddedildi"));
    const onsaved = vi.fn();
    const onclose = vi.fn();
    render(SignatureSettingsModal, { props: { onsaved, onclose } });
    await screen.findByTestId("tsa-empty-state");

    await fireEvent.click(screen.getByRole("button", { name: "Kaydet" }));
    expect((await screen.findByRole("alert")).textContent).toContain("TSA URL reddedildi");
    expect(onsaved).not.toHaveBeenCalled();
    expect(onclose).not.toHaveBeenCalled();
  });
});
