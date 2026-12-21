// Signature verification report normalizer (Prompt 11 G2/G4/G5; pades-architecture-design.md).
// The job worker builds it and the main process bound-checks it; this is the UI-side shape
// check. Every dimension (cryptographic integrity, trust evaluation, timestamp verification,
// revocation status, and PAdES detected vs validated level) stays strictly separated.

export const SIGNATURE_REPORT_SCHEMA_VERSION = 1;

const INTEGRITY = ["valid", "invalid", "indeterminate", "unsupported_algorithm", "malformed"];
const BYTE_RANGE = ["valid", "invalid", "indeterminate"];
const TRUST_STATUS = ["trusted", "untrusted", "indeterminate", "not_checked"];
const REVOCATION_STATUS = [
  "good",
  "revoked",
  "unknown",
  "not_checked",
  "indeterminate",
  "network_failed",
  "evidence_expired",
  "malformed_evidence",
];
const TIMESTAMP_TYPE = ["signature_timestamp", "document_timestamp"];
const TIMESTAMP_STATUS = [
  "valid",
  "invalid",
  "expired",
  "untrusted_tsa",
  "digest_mismatch",
  "indeterminate",
  "not_verified",
];
const MODIFICATION_SCOPE = [
  "no_later_revision",
  "later_revision_permitted",
  "later_revision_not_permitted",
  "later_revision_unclassified",
  "byte_range_invalid",
];
const DOCUMENT_MODIFICATION = [
  "no_modifications",
  "permitted_modifications_only",
  "unauthorized_modifications_detected",
  "indeterminate",
];
const PADES = ["none", "pades_b_b", "pades_b_t", "pades_b_l_t", "pades_b_l_t_a"];
const INSPECTION = ["complete", "partial", "indeterminate"];
const CERTIFICATE = ["found", "missing", "ambiguous", "not_evaluated"];
const KIND = ["signature", "document_timestamp"];

function fail(message) {
  const error = new Error(`İmza raporu geçersiz: ${message}`);
  error.code = "SIGNATURE_REPORT_INVALID";
  throw error;
}

function oneOf(value, allowed, field) {
  if (!allowed.includes(value)) fail(`${field}=${String(value)}`);
  return value;
}

function text(value, field, { optional = false, max = 1024 } = {}) {
  if (value === null || value === undefined) {
    if (optional) return null;
    fail(`${field} eksik`);
  }
  if (typeof value !== "string" || value.length > max) fail(`${field} metin değil`);
  return value;
}

function optionalFiniteNumber(value, field) {
  if (value === null || value === undefined) return null;
  if (typeof value !== "number" || !Number.isFinite(value)) fail(`${field} sayı değil`);
  return value;
}

function stringList(list, field, { maxItems = 32, maxChars = 256 } = {}) {
  if (list === null || list === undefined) return Object.freeze([]);
  if (!Array.isArray(list) || list.length > maxItems) fail(`${field} listesi`);
  return Object.freeze(
    list.map((entry, index) => text(entry, `${field}[${index}]`, { max: maxChars })),
  );
}

function findings(list, field) {
  if (!Array.isArray(list) || list.length > 64) fail(`${field} listesi`);
  return Object.freeze(
    list.map((finding, index) =>
      Object.freeze({
        code: text(finding?.code, `${field}[${index}].code`, { max: 64 }),
        severity: oneOf(finding?.severity, ["info", "warning", "error", "fatal"], `${field}[${index}].severity`),
        message: text(finding?.message, `${field}[${index}].message`),
        context: text(finding?.context, `${field}[${index}].context`, { optional: true }),
      }),
    ),
  );
}

function identity(value) {
  if (value === null || value === undefined) return null;
  return Object.freeze({
    commonName: text(value.common_name, "common_name", { optional: true }),
    organization: text(value.organization, "organization", { optional: true }),
    country: text(value.country, "country", { optional: true }),
    serial: text(value.certificate_serial, "certificate_serial", { max: 128 }),
    issuer: text(value.certificate_issuer, "certificate_issuer"),
    validFrom: text(value.certificate_validity_start, "certificate_validity_start", { max: 64 }),
    validTo: text(value.certificate_validity_end, "certificate_validity_end", { max: 64 }),
    fingerprint: text(value.certificate_sha256_fingerprint, "certificate_sha256_fingerprint", { max: 64 }),
  });
}

function normalizeAnchorStatus(value, field) {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") {
    return Object.freeze({
      status: text(value, field, { max: 64 }),
      store: null,
      subject: null,
      fingerprint: null,
    });
  }
  if (typeof value !== "object") fail(field);
  return Object.freeze({
    status: text(value.status, `${field}.status`, { optional: true, max: 64 }),
    store: text(value.store, `${field}.store`, { optional: true, max: 64 }),
    subject: text(value.subject, `${field}.subject`, { optional: true, max: 256 }),
    fingerprint: text(value.fingerprint_sha256 ?? value.fingerprint, `${field}.fingerprint`, {
      optional: true,
      max: 64,
    }),
  });
}

function normalizePlatformStoreStatus(value, field) {
  if (value === null || value === undefined) return null;
  if (typeof value === "string") {
    return Object.freeze({
      status: text(value, field, { max: 64 }),
      source: null,
      anchorCount: null,
      reason: null,
    });
  }
  if (typeof value !== "object") fail(field);
  return Object.freeze({
    status: text(value.status, `${field}.status`, { optional: true, max: 64 }),
    source: text(value.source, `${field}.source`, { optional: true, max: 64 }),
    anchorCount: Number.isInteger(value.anchor_count) ? value.anchor_count : null,
    reason: text(value.reason, `${field}.reason`, { optional: true, max: 256 }),
  });
}

function normalizeEvaluatedAt(value, field) {
  if (value === null || value === undefined) return null;
  if (typeof value !== "object") fail(field);
  return Object.freeze({
    kind: text(value.kind, `${field}.kind`, { optional: true, max: 64 }),
    unixSecs: optionalFiniteNumber(value.unix_secs, `${field}.unix_secs`),
  });
}

function normalizeTrustDetail(value, field) {
  if (value === null || value === undefined) return null;
  if (typeof value !== "object") fail(field);
  const anchorStatus = normalizeAnchorStatus(value.anchor_status, `${field}.anchor_status`);
  const platformStoreStatus = normalizePlatformStoreStatus(
    value.platform_store_status,
    `${field}.platform_store_status`,
  );
  return Object.freeze({
    overallStatus:
      value.overall_status !== undefined && value.overall_status !== null
        ? oneOf(value.overall_status, TRUST_STATUS, `${field}.overall_status`)
        : null,
    chainStatus: text(value.chain_status, `${field}.chain_status`, { optional: true, max: 64 }),
    anchorStatus,
    validityStatus: text(value.validity_status, `${field}.validity_status`, {
      optional: true,
      max: 64,
    }),
    keyUsageStatus: text(value.key_usage_status, `${field}.key_usage_status`, {
      optional: true,
      max: 64,
    }),
    ekuStatus: text(value.eku_status, `${field}.eku_status`, { optional: true, max: 64 }),
    policyStatus: text(value.policy_status, `${field}.policy_status`, { optional: true, max: 64 }),
    storeSource: text(
      value.store_source ?? anchorStatus?.store ?? platformStoreStatus?.source,
      `${field}.store_source`,
      { optional: true, max: 64 },
    ),
    platformStoreStatus,
    evaluatedAt: normalizeEvaluatedAt(value.evaluated_at, `${field}.evaluated_at`),
    chainSubjects: stringList(value.chain_subjects, `${field}.chain_subjects`, {
      maxItems: 32,
      maxChars: 256,
    }),
    chainFingerprints: stringList(
      value.chain_fingerprints_sha256,
      `${field}.chain_fingerprints_sha256`,
      { maxItems: 32, maxChars: 64 },
    ),
    reasons: stringList(value.reasons, `${field}.reasons`, { maxItems: 32, maxChars: 256 }),
  });
}

function normalizeRevocationDetail(value, field) {
  if (value === null || value === undefined) return null;
  if (typeof value !== "object") fail(field);
  return Object.freeze({
    status:
      value.status !== undefined && value.status !== null
        ? oneOf(value.status, REVOCATION_STATUS, `${field}.status`)
        : null,
    source: text(value.source, `${field}.source`, { optional: true, max: 64 }),
    checkedAtUnix: optionalFiniteNumber(value.checked_at_unix, `${field}.checked_at_unix`),
    thisUpdateUnix: optionalFiniteNumber(value.this_update_unix, `${field}.this_update_unix`),
    nextUpdateUnix: optionalFiniteNumber(value.next_update_unix, `${field}.next_update_unix`),
    revocationTimeUnix: optionalFiniteNumber(
      value.revocation_time_unix,
      `${field}.revocation_time_unix`,
    ),
    reason: text(value.reason, `${field}.reason`, { optional: true, max: 256 }),
  });
}

function normalizeTimestamp(value, field) {
  if (value === null || value === undefined) return null;
  if (typeof value !== "object") fail(field);
  return Object.freeze({
    type: oneOf(value.timestamp_type, TIMESTAMP_TYPE, `${field}.timestamp_type`),
    status: oneOf(value.timestamp_status, TIMESTAMP_STATUS, `${field}.timestamp_status`),
    genTimeUnix: optionalFiniteNumber(value.gen_time_unix, `${field}.gen_time_unix`),
    genTimeUtc: text(value.gen_time_utc, `${field}.gen_time_utc`, { optional: true, max: 64 }),
    tsaSubject: text(value.tsa_subject ?? value.tsa_common_name, `${field}.tsa_subject`, {
      optional: true,
      max: 256,
    }),
    policyOid: text(value.policy_oid, `${field}.policy_oid`, { optional: true, max: 128 }),
    trustStatus:
      value.trust_status !== undefined && value.trust_status !== null
        ? oneOf(value.trust_status, TRUST_STATUS, `${field}.trust_status`)
        : null,
  });
}

function normalizeDssSummary(value) {
  if (value === null || value === undefined) return null;
  if (typeof value !== "object") fail("dss_summary");
  const vriKeys = stringList(value.vri_keys, "dss_summary.vri_keys", {
    maxItems: 256,
    maxChars: 64,
  });
  return Object.freeze({
    present: value.present === true,
    certCount: Number(value.cert_count) || 0,
    ocspCount: Number(value.ocsp_count) || 0,
    crlCount: Number(value.crl_count) || 0,
    vriKeys,
    vriCount: Number.isInteger(value.vri_count) ? value.vri_count : vriKeys.length,
  });
}

function normalizeDocTimestamps(list) {
  if (list === null || list === undefined) return Object.freeze([]);
  if (!Array.isArray(list) || list.length > 64) fail("doc_timestamps");
  return Object.freeze(
    list.map((entry, index) => {
      const field = `doc_timestamps[${index}]`;
      if (!entry || typeof entry !== "object") fail(field);
      const rawStatus = entry.timestamp_status ?? entry.status ?? "not_verified";
      return Object.freeze({
        fieldName: text(entry.field_name, `${field}.field_name`, { optional: true, max: 256 }),
        revisionIndex: Number.isInteger(entry.revision_index) ? entry.revision_index : null,
        coversFullRevision:
          typeof entry.covers_full_revision === "boolean" ? entry.covers_full_revision : null,
        status: oneOf(rawStatus, TIMESTAMP_STATUS, `${field}.status`),
        genTimeUnix: optionalFiniteNumber(entry.gen_time_unix, `${field}.gen_time_unix`),
        genTimeUtc: text(entry.gen_time_utc, `${field}.gen_time_utc`, { optional: true, max: 64 }),
        tsaSubject: text(entry.tsa_subject ?? entry.tsa_common_name, `${field}.tsa_subject`, {
          optional: true,
          max: 256,
        }),
        policyOid: text(entry.policy_oid, `${field}.policy_oid`, { optional: true, max: 128 }),
        digestAlgorithm: text(entry.digest_algorithm, `${field}.digest_algorithm`, {
          optional: true,
          max: 64,
        }),
        trustStatus:
          entry.trust_status !== undefined && entry.trust_status !== null
            ? oneOf(entry.trust_status, TRUST_STATUS, `${field}.trust_status`)
            : null,
      });
    }),
  );
}

function signature(value, index) {
  const field = `signatures[${index}]`;
  if (!value || typeof value !== "object") fail(field);
  const trustStatus = oneOf(value.trust_status, TRUST_STATUS, `${field}.trust_status`);
  const revocationStatus = oneOf(
    value.revocation_status,
    REVOCATION_STATUS,
    `${field}.revocation_status`,
  );
  const padesValidated = oneOf(
    value.pades_validated_level,
    PADES,
    `${field}.pades_validated_level`,
  );
  const docmdp = value.docmdp
    ? Object.freeze({
        permission: value.docmdp.permission ?? null,
        certification: value.docmdp.certification_signature === true,
        fieldMdp: value.docmdp.field_mdp
          ? Object.freeze({
              action: text(value.docmdp.field_mdp.action, "field_mdp.action", { max: 64 }),
              fieldCount: Number(value.docmdp.field_mdp.field_count) || 0,
            })
          : null,
      })
    : null;
  return Object.freeze({
    id: text(value.signature_id, `${field}.signature_id`, { max: 32 }),
    fieldName: text(value.field_name, `${field}.field_name`, { optional: true }),
    kind: oneOf(value.kind, KIND, `${field}.kind`),
    revisionIndex: Number.isInteger(value.revision_index) ? value.revision_index : null,
    byteRangeStatus: oneOf(value.byte_range_status, BYTE_RANGE, `${field}.byte_range_status`),
    integrity: oneOf(value.cryptographic_integrity, INTEGRITY, `${field}.cryptographic_integrity`),
    modification: oneOf(value.document_modification, MODIFICATION_SCOPE, `${field}.document_modification`),
    laterRevisions: Object.freeze(
      (Array.isArray(value.later_revisions) ? value.later_revisions : []).map((revision) =>
        Object.freeze({
          index: revision.revision_index,
          kind: oneOf(revision.kind, ["signed", "document_timestamp", "unsigned"], `${field}.later_revisions`),
        }),
      ),
    ),
    subFilter: text(value.sub_filter, `${field}.sub_filter`, { optional: true }),
    digestAlgorithm: text(value.digest_algorithm, `${field}.digest_algorithm`, { optional: true, max: 64 }),
    signatureAlgorithm: text(value.signature_algorithm, `${field}.signature_algorithm`, { optional: true, max: 64 }),
    digestPolicy: value.algorithm_policy?.digest_policy?.policy_status ?? "not_evaluated",
    signaturePolicy: value.algorithm_policy?.signature_policy?.policy_status ?? "not_evaluated",
    signer: identity(value.signer_identity),
    signerCertificate: oneOf(value.signer_certificate, CERTIFICATE, `${field}.signer_certificate`),
    claimedTime: Object.freeze({
      pdf: text(value.claimed_signing_time?.pdf_m, `${field}.pdf_m`, { optional: true, max: 64 }),
      cms: text(value.claimed_signing_time?.cms_signing_time, `${field}.cms_signing_time`, { optional: true, max: 64 }),
    }),
    timestamp: normalizeTimestamp(value.signature_timestamp, `${field}.signature_timestamp`),
    trustStatus,
    trustDetail: normalizeTrustDetail(value.trust_detail, `${field}.trust_detail`),
    revocationStatus,
    revocationDetail: normalizeRevocationDetail(
      value.revocation_detail,
      `${field}.revocation_detail`,
    ),
    padesDetected: oneOf(value.pades_detected_level, PADES, `${field}.pades_detected_level`),
    padesValidated,
    docmdp,
    reason: text(value.reason, `${field}.reason`, { optional: true }),
    findings: findings(value.findings ?? [], `${field}.findings`),
  });
}

export function normalizeSignatureReport(raw) {
  if (!raw || typeof raw !== "object") fail("rapor nesne değil");
  if (raw.schema_version !== SIGNATURE_REPORT_SCHEMA_VERSION) fail("şema sürümü");
  if (!Array.isArray(raw.signatures) || raw.signatures.length > 256) fail("signatures");
  return Object.freeze({
    sessionId: text(raw.session_id, "session_id"),
    contentGeneration: raw.content_generation,
    inspectionStatus: oneOf(raw.inspection_status, INSPECTION, "inspection_status"),
    totalSignatures: raw.total_signatures,
    emptyFieldCount: raw.discovery?.empty_signature_field_count ?? 0,
    unreferencedCount: raw.discovery?.unreferenced_signature_dictionary_count ?? 0,
    revisionCount: raw.revisions?.revision_count ?? 0,
    trailingBytes: raw.revisions?.trailing_bytes ?? 0,
    documentModification: oneOf(raw.document_modification_status, DOCUMENT_MODIFICATION, "document_modification_status"),
    certificationPermission: raw.certification_permission ?? null,
    signatures: Object.freeze(raw.signatures.map(signature)),
    dssSummary: normalizeDssSummary(raw.dss_summary),
    docTimestamps: normalizeDocTimestamps(raw.doc_timestamps),
    findings: findings(raw.global_findings ?? [], "global_findings"),
  });
}
