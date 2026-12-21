import { describe, expect, it } from "vitest";
import { normalizeSignatureReport } from "./signatureReport.js";
import { rawReport, rawSignature } from "./signatureReportTestData.js";

describe("normalizeSignatureReport", () => {
  it("keeps every dimension separately and freezes the result", () => {
    const report = normalizeSignatureReport(rawReport());
    expect(report.sessionId).toBe("session-1");
    expect(report.contentGeneration).toBe(3);
    const [signature] = report.signatures;
    expect(signature.integrity).toBe("valid");
    expect(signature.byteRangeStatus).toBe("valid");
    expect(signature.modification).toBe("no_later_revision");
    expect(signature.trustStatus).toBe("not_checked");
    expect(signature.revocationStatus).toBe("not_checked");
    expect(signature.padesDetected).toBe("pades_b_b");
    expect(signature.padesValidated).toBe("none");
    expect(signature.signer.commonName).toBe("TEST ONLY RSA Signer");
    expect(Object.isFrozen(report)).toBe(true);
    expect(Object.isFrozen(signature)).toBe(true);
  });

  it("normalizes G4 trust evaluation and G5 timestamp, revocation, DSS and DocTimeStamp details", () => {
    const report = normalizeSignatureReport(
      rawReport({
        dss_summary: {
          present: true,
          cert_count: 3,
          ocsp_count: 1,
          crl_count: 1,
          vri_keys: ["A".repeat(40)],
        },
        doc_timestamps: [
          {
            field_name: "DocTimeStamp1",
            revision_index: 2,
            covers_full_revision: true,
            timestamp_status: "valid",
            gen_time_unix: 1797847200,
            tsa_subject: "CN=TEST ONLY TSA",
            policy_oid: "1.2.3.4",
            trust_status: "trusted",
          },
        ],
        signatures: [
          rawSignature({
            trust_status: "trusted",
            trust_detail: {
              overall_status: "trusted",
              chain_status: "built",
              anchor_status: {
                status: "trusted_root",
                store: "user_custom",
                subject: "CN=TEST ONLY Root CA",
                fingerprint_sha256: "f".repeat(64),
              },
              validity_status: "within",
              key_usage_status: "valid",
              eku_status: "compatible",
              policy_status: "ok",
              evaluated_at: { kind: "trusted_timestamp", unix_secs: 1797847200 },
              platform_store_status: { status: "loaded", source: "platform_mac_os", anchor_count: 120 },
              chain_subjects: ["CN=TEST ONLY RSA Signer", "CN=TEST ONLY Root CA"],
              chain_fingerprints_sha256: ["b".repeat(64), "f".repeat(64)],
              reasons: [],
            },
            revocation_status: "good",
            revocation_detail: {
              status: "good",
              source: "ocsp_embedded_dss",
              checked_at_unix: 1797847200,
              this_update_unix: 1797840000,
              next_update_unix: 1797926400,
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

    const [sig] = report.signatures;
    expect(sig.trustStatus).toBe("trusted");
    expect(sig.trustDetail.chainStatus).toBe("built");
    expect(sig.trustDetail.anchorStatus.store).toBe("user_custom");
    expect(sig.trustDetail.anchorStatus.subject).toBe("CN=TEST ONLY Root CA");
    expect(sig.revocationStatus).toBe("good");
    expect(sig.revocationDetail.source).toBe("ocsp_embedded_dss");
    expect(sig.padesValidated).toBe("pades_b_l_t_a");
    expect(sig.timestamp).toMatchObject({
      type: "signature_timestamp",
      status: "valid",
      genTimeUnix: 1797847200,
      tsaSubject: "CN=TEST ONLY TSA",
      policyOid: "1.2.3.4",
      trustStatus: "trusted",
    });
    expect(report.dssSummary).toMatchObject({
      present: true,
      certCount: 3,
      ocspCount: 1,
      crlCount: 1,
      vriCount: 1,
    });
    expect(report.docTimestamps).toHaveLength(1);
    expect(report.docTimestamps[0]).toMatchObject({
      fieldName: "DocTimeStamp1",
      status: "valid",
      tsaSubject: "CN=TEST ONLY TSA",
      trustStatus: "trusted",
    });
  });

  it("rejects unknown enum values, schema versions and oversized lists", () => {
    expect(() => normalizeSignatureReport(rawReport({ schema_version: 2 }))).toThrow();
    expect(() =>
      normalizeSignatureReport(rawReport({ signatures: [rawSignature({ cryptographic_integrity: "ok" })] })),
    ).toThrow();
    expect(() =>
      normalizeSignatureReport(rawReport({ signatures: [rawSignature({ trust_status: "valid" })] })),
    ).toThrow(/geçersiz/);
    expect(() =>
      normalizeSignatureReport(rawReport({ signatures: [rawSignature({ revocation_status: "ok" })] })),
    ).toThrow(/geçersiz/);
    expect(() =>
      normalizeSignatureReport(rawReport({ signatures: [rawSignature({ pades_validated_level: "b_lt" })] })),
    ).toThrow(/geçersiz/);
    expect(() =>
      normalizeSignatureReport(rawReport({ signatures: Array.from({ length: 257 }, () => rawSignature()) })),
    ).toThrow();
    expect(() => normalizeSignatureReport(null)).toThrow();
  });
});
