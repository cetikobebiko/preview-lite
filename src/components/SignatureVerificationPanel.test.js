import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/svelte";
import { tick } from "svelte";
import { normalizeSignatureReport } from "../features/signature/signatureReport.js";
import { rawReport, rawSignature } from "../features/signature/signatureReportTestData.js";

const actionMocks = vi.hoisted(() => ({
  startSignatureInspectionAction: vi.fn(),
  startEnablePadesLtvAction: vi.fn(),
}));
const dialogMocks = vi.hoisted(() => ({ save: vi.fn() }));

vi.mock("../services/actions.js", () => actionMocks);
vi.mock("@tauri-apps/plugin-dialog", () => dialogMocks);

import SignatureVerificationPanel from "./SignatureVerificationPanel.svelte";

function respondWith(raw) {
  actionMocks.startSignatureInspectionAction.mockImplementation(() => ({
    jobId: "job-1",
    promise: Promise.resolve(normalizeSignatureReport(raw)),
    cancel: vi.fn(),
  }));
}

async function settle() {
  for (let index = 0; index < 5; index += 1) {
    await Promise.resolve();
    await tick();
  }
}

describe("SignatureVerificationPanel", () => {
  beforeEach(() => {
    actionMocks.startSignatureInspectionAction.mockReset();
    actionMocks.startEnablePadesLtvAction.mockReset();
    dialogMocks.save.mockReset().mockResolvedValue("/tmp/belge_ltv.pdf");
  });

  afterEach(() => cleanup());

  it("shows each dimension separately and never a single valid mark", async () => {
    respondWith(rawReport({ session_id: "session-1", content_generation: 3 }));
    const { getByText, getAllByTestId, container } = render(SignatureVerificationPanel, {
      props: { sessionId: "session-1", contentGeneration: 3 },
    });
    await fireEvent.click(getByText("İmzaları denetle"));
    await settle();
    expect(actionMocks.startSignatureInspectionAction).toHaveBeenCalledWith("session-1", 3, expect.anything());
    expect(getAllByTestId("signature-card")).toHaveLength(1);
    expect(getByText("İmza kriptografik olarak bütün; imzalayanın güvenilirliği değerlendirilmedi")).toBeTruthy();
    expect(container.textContent).toContain("Güven");
    expect(container.textContent).toContain("Değerlendirilmedi");
    expect(container.textContent).not.toMatch(/✓|✔|Geçerli imza/);
    expect(container.querySelector(".text-green-600, .text-emerald-600, .bg-green-500")).toBeNull();
  });

  it("renders G4 trust detail and G5 timestamp, revocation, DSS summary and DocTimeStamp distinctly", async () => {
    respondWith(
      rawReport({
        session_id: "session-1",
        content_generation: 3,
        dss_summary: { present: true, cert_count: 2, ocsp_count: 1, crl_count: 0, vri_keys: ["B".repeat(40)] },
        doc_timestamps: [
          {
            field_name: "DocTimeStamp1",
            revision_index: 1,
            timestamp_status: "valid",
            gen_time_unix: 1797847200,
            tsa_subject: "CN=TEST ONLY Archive TSA",
            trust_status: "trusted",
          },
        ],
        signatures: [
          rawSignature({
            trust_status: "trusted",
            trust_detail: {
              overall_status: "trusted",
              chain_status: "built",
              anchor_status: { status: "trusted_root", store: "user_custom", subject: "CN=TEST ONLY Root CA" },
              validity_status: "within",
              key_usage_status: "valid",
              eku_status: "compatible",
              reasons: [],
            },
            revocation_status: "good",
            revocation_detail: {
              status: "good",
              source: "ocsp_embedded_dss",
              checked_at_unix: 1797847200,
            },
            pades_detected_level: "pades_b_l_t_a",
            pades_validated_level: "pades_b_l_t_a",
            signature_timestamp: {
              timestamp_type: "signature_timestamp",
              timestamp_status: "valid",
              gen_time_unix: 1797847200,
              tsa_subject: "CN=TEST ONLY TSA",
              policy_oid: "1.2.3.4",
              trust_status: "trusted",
            },
          }),
        ],
      }),
    );
    const onOpenSignatureSettings = vi.fn();
    const { getByText, getByTestId, container } = render(SignatureVerificationPanel, {
      props: { sessionId: "session-1", contentGeneration: 3, onOpenSignatureSettings },
    });
    await fireEvent.click(getByText("İmzaları denetle"));
    await settle();

    expect(getByTestId("signature-integrity").textContent).toContain("İmza kriptografik olarak bütün");
    expect(getByTestId("signature-trust").textContent).toContain("Güvenilen köke bağlandı");
    expect(getByTestId("signature-trust").textContent).toContain("CN=TEST ONLY Root CA");
    expect(getByTestId("signature-revocation").textContent).toContain("İptal edilmemiş");
    expect(getByTestId("signature-revocation").textContent).toContain("DSS gömülü OCSP");
    expect(getByTestId("signature-timestamp").textContent).toContain("CN=TEST ONLY TSA");
    expect(getByTestId("signature-pades-validated").textContent).toContain("PAdES B-LTA");
    expect(getByTestId("signature-dss-summary").textContent).toContain("2 sertifika");
    expect(getByTestId("signature-doc-timestamps").textContent).toContain("CN=TEST ONLY Archive TSA");
    expect(container.textContent).not.toMatch(/✓|✔|Geçerli imza/);
    expect(container.querySelector(".text-green-600, .text-emerald-600, .bg-green-500")).toBeNull();

    await fireEvent.click(getByText("İmza Ayarları…"));
    expect(onOpenSignatureSettings).toHaveBeenCalledOnce();
  });

  it("runs incremental LTV upgrade and links to Signature Settings when offline mode blocks LTV", async () => {
    respondWith(rawReport({ session_id: "session-1", content_generation: 3 }));
    actionMocks.startEnablePadesLtvAction
      .mockReturnValueOnce({
        jobId: "ltv-1",
        promise: Promise.reject(Object.assign(new Error("offline"), { code: "SIGNATURE_OFFLINE_MODE" })),
        cancel: vi.fn(),
      })
      .mockReturnValueOnce({
        jobId: "ltv-2",
        promise: Promise.resolve({
          target_path: "/tmp/belge_ltv.pdf",
          dss_certs_added: 2,
          dss_ocsps_added: 1,
          dss_crls_added: 0,
          vri_entries_added: 1,
          archive_timestamp_added: true,
          preserved_signature_count: 1,
          pades_level_achieved: "pades_b_l_t_a",
        }),
        cancel: vi.fn(),
      });

    const onOpenSignatureSettings = vi.fn();
    const onLtvAdded = vi.fn();
    const { getByText, getByLabelText, getByTestId } = render(SignatureVerificationPanel, {
      props: {
        sessionId: "session-1",
        contentGeneration: 3,
        fileName: "belge.pdf",
        ltvAvailable: true,
        onOpenSignatureSettings,
        onLtvAdded,
      },
    });
    await fireEvent.click(getByText("İmzaları denetle"));
    await settle();

    // First attempt: offline error offers link to Signature Settings
    await fireEvent.click(getByLabelText(/Arşiv zaman damgası/));
    await fireEvent.click(getByText("LTV Ekle (DSS / Arşiv Zaman Damgası)…"));
    await waitFor(() =>
      expect(actionMocks.startEnablePadesLtvAction).toHaveBeenCalledWith(
        "session-1",
        3,
        "/tmp/belge_ltv.pdf",
        { tsaEndpointId: null, addArchiveTimestamp: true },
        expect.anything(),
      ),
    );
    await settle();
    await fireEvent.click(getByText("İmza Ayarlarını Aç…"));
    expect(onOpenSignatureSettings).toHaveBeenCalledOnce();

    // Second attempt: succeeds and renders LtvUpgradeReport
    await fireEvent.click(getByText("LTV Ekle (DSS / Arşiv Zaman Damgası)…"));
    await settle();
    expect(getByTestId("signature-ltv-report").textContent).toContain("PAdES B-LTA");
    expect(getByTestId("signature-ltv-report").textContent).toContain("2 sertifika");
    expect(onLtvAdded).toHaveBeenCalledOnce();
  });

  it("marks broken signatures and a report that no longer matches the document", async () => {
    respondWith(
      rawReport({
        session_id: "session-1",
        content_generation: 3,
        signatures: [rawSignature({ cryptographic_integrity: "invalid" })],
      }),
    );
    const { getByText, getByTestId, queryByTestId, rerender } = render(SignatureVerificationPanel, {
      props: { sessionId: "session-1", contentGeneration: 3 },
    });
    await fireEvent.click(getByText("İmzaları denetle"));
    await settle();
    expect(getByTestId("signature-integrity").classList.contains("text-destructive")).toBe(true);
    expect(queryByTestId("signature-report-stale")).toBeNull();
    await rerender({ sessionId: "session-1", contentGeneration: 4 });
    await settle();
    expect(getByTestId("signature-report-stale")).toBeTruthy();
  });
});
