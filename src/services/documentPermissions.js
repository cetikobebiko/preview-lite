export const ALL_DOCUMENT_PERMISSIONS = Object.freeze({
  modify: true,
  annotate: true,
  fillForms: true,
  assemble: true,
  authorForms: true,
  print: true,
  copy: true,
});

const MUTATION_PERMISSION_KEYS = Object.freeze([
  "modify",
  "annotate",
  "fillForms",
  "assemble",
  "authorForms",
]);

const PERMISSION_DENIED_REASONS = Object.freeze({
  modify: "Bu belgenin güvenlik izinleri belge içeriğini değiştirmeye izin vermiyor.",
  assemble: "Bu belgenin güvenlik izinleri sayfa düzenleme ve yer imi işlemlerine izin vermiyor.",
  annotate: "Bu belgenin güvenlik izinleri açıklama ekleme veya düzenleme işlemine izin vermiyor.",
  fillForms: "Bu belgenin güvenlik izinleri form doldurma işlemine izin vermiyor.",
  authorForms: "Bu belgenin güvenlik izinleri form alanı oluşturma veya düzenleme işlemine izin vermiyor.",
  extractPages:
    "Şifreli PDF belgelerinde sayfa ayıklama desteklenmiyor; önce güvenlik ayarlarından korumasız bir kopya oluşturun.",
  flattenForms:
    "Şifreli PDF belgelerinde form düzleştirme desteklenmiyor; önce güvenlik ayarlarından korumasız bir kopya oluşturun.",
});

const DEFAULT_PERMISSION_DENIED_REASON =
  "Bu belgenin güvenlik izinleri bu işleme izin vermiyor.";

/**
 * Returns normalized per-capability permissions for a DocumentSessionSnapshot.
 * Unencrypted or missing sessions default to all permissions granted (unless `editable === false`).
 * Encrypted sessions read `session.permissions` defensively, falling back to `session.editable !== false`
 * for mutation capabilities and `true` for non-mutation flags (`print`, `copy`) when omitted.
 */
export function getDocumentPermissions(session) {
  if (!session || typeof session !== "object") {
    return ALL_DOCUMENT_PERMISSIONS;
  }

  const sessionEditable = session.editable !== false;
  const raw =
    session.permissions && typeof session.permissions === "object"
      ? session.permissions
      : null;

  if (!session.encrypted) {
    if (sessionEditable && !raw) {
      return ALL_DOCUMENT_PERMISSIONS;
    }
    return Object.freeze({
      modify: sessionEditable && (typeof raw?.modify === "boolean" ? raw.modify : true),
      annotate: sessionEditable && (typeof raw?.annotate === "boolean" ? raw.annotate : true),
      fillForms: sessionEditable && (typeof raw?.fillForms === "boolean" ? raw.fillForms : true),
      assemble: sessionEditable && (typeof raw?.assemble === "boolean" ? raw.assemble : true),
      authorForms:
        sessionEditable && (typeof raw?.authorForms === "boolean" ? raw.authorForms : true),
      print: typeof raw?.print === "boolean" ? raw.print : true,
      copy: typeof raw?.copy === "boolean" ? raw.copy : true,
    });
  }

  const fallback = sessionEditable;
  return Object.freeze({
    modify: sessionEditable && (typeof raw?.modify === "boolean" ? raw.modify : fallback),
    annotate: sessionEditable && (typeof raw?.annotate === "boolean" ? raw.annotate : fallback),
    fillForms: sessionEditable && (typeof raw?.fillForms === "boolean" ? raw.fillForms : fallback),
    assemble: sessionEditable && (typeof raw?.assemble === "boolean" ? raw.assemble : fallback),
    authorForms:
      sessionEditable && (typeof raw?.authorForms === "boolean" ? raw.authorForms : fallback),
    print: typeof raw?.print === "boolean" ? raw.print : true,
    copy: typeof raw?.copy === "boolean" ? raw.copy : true,
  });
}

/**
 * True when an encrypted session is editable overall, yet at least one mutation capability
 * (`modify`, `annotate`, `fillForms`, `assemble`, `authorForms`) is denied by PDF `/P` permissions.
 */
export function hasPartialEditRestrictions(session) {
  if (!session || session.encrypted !== true || session.editable !== true) {
    return false;
  }
  const permissions = getDocumentPermissions(session);
  return MUTATION_PERMISSION_KEYS.some((key) => permissions[key] === false);
}

/**
 * Returns whether the active session snapshot represents an encrypted PDF.
 */
export function isEncryptedSession(session) {
  return Boolean(session?.encrypted);
}

/**
 * Returns a concise Turkish explanation when a capability or encrypted-unsupported operation is unavailable.
 */
export function permissionDeniedReason(capability) {
  if (typeof capability === "string" && Object.hasOwn(PERMISSION_DENIED_REASONS, capability)) {
    return PERMISSION_DENIED_REASONS[capability];
  }
  return DEFAULT_PERMISSION_DENIED_REASON;
}
