// PAdES B-B görünmez onay imzası (Prompt 11 G3): sertifika özeti, sonuç metni ve hata
// metinleri. Hiçbir metin "zaman damgalı", "LTV" ya da "güvenilir" iddiası taşımaz: güven
// zinciri değerlendirilmez (G4).

export const SIGNING_RESULT_TEXT =
  "İmza oluşturuldu ve kriptografik olarak doğrulandı; güven zinciri değerlendirilmedi.";

export const SIGNING_SCOPE_TEXT =
  "Görünmez bir PAdES B-B onay imzası eklenir ve sonuç ayrı bir dosyaya kaydedilir; açık belge değişmez. Zaman damgası ve uzun süreli doğrulama (LTV) eklenmez.";

const WARNING_TEXT = Object.freeze({
  no_key_usage: "Sertifikada anahtar kullanımı (KeyUsage) belirtilmemiş.",
  extended_key_usage_not_for_documents:
    "Sertifikanın genişletilmiş kullanım amacı belge imzalamayı içermiyor.",
  self_issued: "Sertifika kendinden imzalı (kendi kendine düzenlenmiş).",
});

const ERROR_TEXT = Object.freeze({
  SIGNATURE_PKCS12_PASSWORD_INVALID: "PKCS#12 parolası yanlış.",
  SIGNATURE_PKCS12_LEGACY_UNSUPPORTED:
    "Bu PKCS#12 dosyası eski şifreleme kullanıyor (3DES/RC2/SHA-1). Dosyayı modern şifrelemeyle (AES-256, SHA-256) yeniden dışa aktarın.",
  SIGNATURE_PKCS12_INVALID: "Dosya kullanılabilir bir PKCS#12 (.p12/.pfx) dosyası değil.",
  SIGNATURE_KEY_NOT_AVAILABLE: "Özel anahtar kullanılamıyor (PKCS#12 dosyasında yok ya da Anahtar Zinciri kilitli).",
  SIGNATURE_KEY_CERT_MISMATCH: "PKCS#12 dosyasındaki sertifika özel anahtarla eşleşmiyor.",
  SIGNATURE_ALGORITHM_FORBIDDEN: "Anahtar çok kısa (RSA en az 2048 bit olmalı).",
  SIGNATURE_ALGORITHM_UNSUPPORTED: "Anahtar türü desteklenmiyor (RSA ya da ECDSA P-256/P-384).",
  SIGNATURE_CERTIFICATE_NOT_VALID_NOW: "Sertifika şu an geçerlilik süresi içinde değil.",
  SIGNATURE_CERTIFICATE_KEY_USAGE: "Sertifikanın anahtar kullanımı imzalamaya izin vermiyor.",
  SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED: "Şifreli ya da izin kısıtlı PDF'ler imzalanamaz.",
  SIGNATURE_PERMISSION_DENIED:
    "Belgenin sertifikasyon imzası değişikliğe izin vermiyor (DocMDP P=1); yeni imza eklenemez.",
  SIGNATURE_INPUT_UNSUPPORTED: "Bu belgenin yapısı güvenli bir imza revizyonu eklemeye uygun değil.",
  SIGNATURE_TARGET_PROTECTED_PATH:
    "İmzalı dosya açık belgenin, çalışma kopyasının ya da uygulamanın özel dizinlerinin üzerine yazılamaz. Başka bir hedef seçin.",
  SIGNATURE_TARGET_CONFLICT: "Hedef dosya işlem sırasında değişti; hiçbir dosya yazılmadı.",
  SIGNATURE_SOURCE_CHANGED: "Belge imzalama sırasında değişti; hiçbir dosya yazılmadı.",
  SIGNATURE_OUTPUT_VERIFICATION_FAILED:
    "İmzalı çıktı bağımsız doğrulamayı geçmedi; hiçbir dosya yazılmadı.",
  SIGNATURE_PLACEHOLDER_TOO_SMALL: "İmza ayrılan alana sığmadı; hiçbir dosya yazılmadı.",
  SIGNATURE_SIGNING_IN_PROGRESS: "Bu belge için başka bir imzalama işlemi sürüyor.",
  SESSION_JOB_CANCELLED: "İmzalama iptal edildi; hiçbir dosya yazılmadı.",
  SIGNATURE_USER_CANCELLED: "Anahtar Zinciri erişimi iptal edildi; hiçbir dosya yazılmadı.",
  SIGNATURE_PIN_INVALID: "Anahtar Zinciri kimlik doğrulaması başarısız oldu; hiçbir dosya yazılmadı.",
  SIGNATURE_SIGNER_NOT_FOUND: "Seçilen imza kimliği Anahtar Zinciri'nde bulunamadı. Listeyi yenileyin.",
  SIGNATURE_KEY_SOURCE_UNAVAILABLE: "Anahtar Zinciri şu an kullanılamıyor.",
});

/** Backend hatasını kullanıcıya gösterilecek metne çevirir. Parola hiçbir zaman eklenmez. */
export function signingErrorMessage(error) {
  const code = error?.code ?? null;
  if (code && ERROR_TEXT[code]) return ERROR_TEXT[code];
  return "İmza oluşturulamadı; hiçbir dosya yazılmadı.";
}

export function certificateWarnings(summary) {
  return (summary?.warnings ?? []).map((warning) => WARNING_TEXT[warning] ?? warning);
}

/** Özet satırları: konu, düzenleyen, geçerlilik, algoritma. */
export function certificateSummaryRows(summary) {
  if (!summary) return [];
  return [
    ["Konu", summary.subject],
    ["Düzenleyen", summary.issuer],
    ["Geçerlilik", `${summary.not_before} – ${summary.not_after}`],
    ["Algoritma", `${summary.algorithm}, ${summary.digest_algorithm}`],
    ["SHA-256 parmak izi", summary.sha256_fingerprint],
  ];
}

export function signingResultDetails(report) {
  if (!report) return [];
  const lines = [`İmza alanı: ${report.field_name} (${report.signature_algorithm}, ${report.digest_algorithm})`];
  if (report.preserved_signature_count > 0) {
    lines.push(`Önceki ${report.preserved_signature_count} imza korundu ve yeniden doğrulandı.`);
  }
  return lines;
}

/** Anahtar Zinciri listesinin özeti: boşsa ya da bazı kimlikler elendiyse açıklar. */
export function keychainListingNote(listing) {
  const count = listing?.identities?.length ?? 0;
  const skipped = listing?.skipped_count ?? 0;
  if (count === 0 && skipped === 0) return "Anahtar Zinciri'nde imzalamaya uygun bir kimlik bulunamadı.";
  if (count === 0) return `Anahtar Zinciri'nde ${skipped} kimlik bulundu ama hiçbiri imza politikasına uymuyor (geçerlilik, anahtar kullanımı ya da algoritma).`;
  if (skipped > 0) return `${skipped} kimlik imza politikasına uymadığı için listelenmedi.`;
  return "";
}

/** Kaydetme diyaloğu için varsayılan ad. */
export function signedFileName(fileName) {
  const stem = (fileName || "belge").replace(/\.pdf$/i, "");
  return `${stem}_imzali.pdf`;
}
