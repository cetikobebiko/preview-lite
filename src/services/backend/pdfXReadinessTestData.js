/** A small, well-formed `pdf-x-readiness/1` report for tests. */
export function readinessReport() {
  const source = {
    name: "PDF/X Format Family (PDF for Prepress Graphics File Exchange)",
    publisher: "Library of Congress, Sustainability of Digital Formats",
    url: "https://www.loc.gov/preservation/digital/formats/fdd/fdd000124.shtml",
    section: "Description > Key constraints for blind exchange",
    quote: "Trapping status must be explicit.",
  };
  return {
    schemaVersion: "pdf-x-readiness/1",
    methodologyVersion: "pdf-x-readiness/1.0",
    policyId: "pdf-x-4",
    policyVersion: "1.0.0",
    target: "PDF/X-4",
    identity: { sessionId: "sid", contentGeneration: 2, requestId: "req-1" },
    documentSha256: `sha256:${"a".repeat(64)}`,
    conformanceClaim: false,
    summary: { passedMachineCheck: 1, failed: 1, notChecked: 1, sourceRequired: 1 },
    checks: [
      { ruleId: "PDFX4-ENCRYPTION", title: "Şifreleme yok", status: "passed_machine_check", sourceStatus: "public_secondary", source: { ...source }, reason: "Trailer'da /Encrypt yok", evidence: [] },
      { ruleId: "PDFX4-TRAPPED", title: "Tuzaklama (trapping) durumu açık", status: "failed", sourceStatus: "public_secondary", source: { ...source }, reason: "XMP'de pdf:Trapped yok", evidence: [] },
      { ruleId: "PDFX4-TRIM-ART-EXCLUSIVE", title: "TrimBox ve ArtBox birlikte değil", status: "not_checked", sourceStatus: "SOURCE_REQUIRED", source: null, reason: "Herkese açık bir kaynağa bağlanmadı (SOURCE_REQUIRED)", evidence: ["Sayfa 2"] },
    ],
    limitations: ["Bu bir uygunluk sonucu değildir."],
  };
}
