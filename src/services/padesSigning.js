// PAdES görünmez onay imzası ve LTV yükseltme (Prompt 11 G3/G5): sertifika özeti,
// sonuç metinleri ve hata eşlemeleri. Hiçbir metin imza anında "güvenilir imza"
// iddiası taşımaz: güven zinciri ayrı bir boyuttur ve doğrulama panelinde değerlendirilir.

export const SIGNING_RESULT_TEXT =
  "İmza oluşturuldu ve kriptografik olarak doğrulandı; güven zinciri değerlendirilmedi.";

export const SIGNING_SCOPE_TEXT =
  "Görünmez bir PAdES onay imzası ayrı bir dosyaya kaydedilir; açık belge değişmez. B-B çevrimdışıdır; B-T, B-LT ve B-LTA için yapılandırılmış bir TSA ve çevrimiçi mod gerekir.";

export const PADES_LEVEL_OPTIONS = Object.freeze([
  Object.freeze({
    id: "pades_b_b",
    label: "PAdES B-B",
    description: "Varsayılan, çevrimdışı temel imza (zaman damgası veya DSS eklenmez).",
    requiresTsa: false,
  }),
  Object.freeze({
    id: "pades_b_t",
    label: "PAdES B-T",
    description: "RFC 3161 zaman damgalı imza (yapılandırılmış HTTPS TSA gerekir).",
    requiresTsa: true,
  }),
  Object.freeze({
    id: "pades_b_l_t",
    label: "PAdES B-LT",
    description: "Zaman damgası ve gömülü doğrulama verileri (/DSS + /VRI).",
    requiresTsa: true,
  }),
  Object.freeze({
    id: "pades_b_l_t_a",
    label: "PAdES B-LTA",
    description: "Zaman damgası, /DSS + /VRI ve belge arşiv zaman damgası (/DocTimeStamp).",
    requiresTsa: true,
  }),
]);

export const PADES_LEVEL_LABELS = Object.freeze({
  none: "Yok",
  pades_b_b: "PAdES B-B",
  pades_b_t: "PAdES B-T",
  pades_b_l_t: "PAdES B-LT",
  pades_b_l_t_a: "PAdES B-LTA",
});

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
  SESSION_JOB_CANCELLED: "İşlem iptal edildi; hiçbir dosya yazılmadı.",
  SIGNATURE_USER_CANCELLED: "Anahtar Zinciri erişimi iptal edildi; hiçbir dosya yazılmadı.",
  SIGNATURE_PIN_INVALID: "Anahtar Zinciri kimlik doğrulaması başarısız oldu; hiçbir dosya yazılmadı.",
  SIGNATURE_SIGNER_NOT_FOUND: "Seçilen imza kimliği Anahtar Zinciri'nde bulunamadı. Listeyi yenileyin.",
  SIGNATURE_KEY_SOURCE_UNAVAILABLE: "Anahtar Zinciri şu an kullanılamıyor.",
  SIGNATURE_OFFLINE_MODE:
    "Çevrimdışı mod açık. Zaman damgası veya LTV işlemi için İmza Ayarları'ndan çevrimdışı modu kapatın; sessizce alt seviyeye düşülmedi.",
  SIGNATURE_TSA_NOT_CONFIGURED:
    "Yapılandırılmış etkin bir zaman damgası sunucusu (TSA) yok. İmza Ayarları'ndan bir HTTPS TSA adresi ekleyin.",
  SIGNATURE_TSA_FAILED:
    "Zaman damgası sunucusu (TSA) yanıt vermedi veya geçersiz yanıt döndürdü; sessizce alt seviyeye düşülmedi ve hiçbir dosya yazılmadı.",
  SIGNATURE_LTV_DATA_UNAVAILABLE:
    "Uzun süreli doğrulama (LTV) için gereken sertifika veya iptal verileri (OCSP/CRL) alınamadı; hiçbir dosya yazılmadı.",
  SIGNATURE_NO_SIGNATURES_FOR_LTV:
    "LTV eklenebilecek mevcut bir imza bulunamadı; hiçbir dosya yazılmadı.",
});

/** Backend hatasını kullanıcıya gösterilecek metne çevirir. Parola hiçbir zaman eklenmez. */
export function signingErrorMessage(error) {
  const code = error?.code ?? null;
  if (code && ERROR_TEXT[code]) return ERROR_TEXT[code];
  return "İmza oluşturulamadı; hiçbir dosya yazılmadı.";
}

export function isTsaSettingsError(error) {
  const code = error?.code ?? null;
  return code === "SIGNATURE_OFFLINE_MODE" || code === "SIGNATURE_TSA_NOT_CONFIGURED";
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

export function formatPadesLevel(level) {
  return PADES_LEVEL_LABELS[level] ?? String(level ?? "—");
}

export function signingResultDetails(report) {
  if (!report) return [];
  const lines = [`İmza alanı: ${report.field_name} (${report.signature_algorithm}, ${report.digest_algorithm})`];
  if (report.pades_level) {
    lines.push(`PAdES seviyesi: ${formatPadesLevel(report.pades_level)}`);
  }
  if (report.timestamp_gen_time) {
    lines.push(`Zaman damgası (UTC): ${report.timestamp_gen_time}`);
  }
  if (report.dss_embedded === true) {
    lines.push("Doğrulama verileri (/DSS) belgeye gömüldü.");
  }
  if (report.archive_timestamp_embedded === true) {
    lines.push("Arşiv zaman damgası (/DocTimeStamp) eklendi.");
  }
  if (report.preserved_signature_count > 0) {
    lines.push(`Önceki ${report.preserved_signature_count} imza korundu ve yeniden doğrulandı.`);
  }
  return lines;
}

export function ltvResultDetails(report) {
  if (!report) return [];
  const lines = [
    `Elde edilen seviye: ${formatPadesLevel(report.pades_level_achieved)}`,
    `DSS eklenenleri: ${report.dss_certs_added ?? 0} sertifika, ${report.dss_ocsps_added ?? 0} OCSP, ${report.dss_crls_added ?? 0} CRL, ${report.vri_entries_added ?? 0} VRI`,
  ];
  if (report.archive_timestamp_added) {
    lines.push("Arşiv zaman damgası (/DocTimeStamp) eklendi.");
  }
  if (report.preserved_signature_count > 0) {
    lines.push(`Mevcut ${report.preserved_signature_count} imza korundu ve yeniden doğrulandı.`);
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

/** LTV eklenmiş dosya kaydetme diyaloğu için varsayılan ad. */
export function ltvFileName(fileName) {
  const stem = (fileName || "belge").replace(/\.pdf$/i, "");
  return `${stem}_ltv.pdf`;
}
