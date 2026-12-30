const ALL_DESKTOP_PLATFORMS = ["macos", "windows", "linux"];

export const FEATURE_STATUSES = Object.freeze([
  "stable",
  "experimental",
  "mock",
  "disabled",
  "platform_limited",
]);

const REQUIRED_FIELDS = Object.freeze([
  "id",
  "label",
  "status",
  "enabled",
  "warning",
  "platform",
  "documentation",
]);

// Optional record field. When present, the feature is runnable only in the listed
// build profiles ("development" | "production"); the runtime build comes from
// getRuntimeFeatureContext(). Used for features whose backend gate is tied to the
// Rust build profile (plugin_system: debug_assertions).
export const BUILD_PROFILES = Object.freeze(["development", "production"]);
const OPTIONAL_FIELDS = Object.freeze(["buildProfiles"]);

const RAW_FEATURES = [
  {
    id: "command_palette",
    label: "Command Palette",
    status: "experimental",
    enabled: true,
    warning: "Hızlı komut paleti arayüzü.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#active-frontend-only-features",
  },
  {
    id: "pdf_viewer",
    label: "PDF viewer",
    status: "experimental",
    enabled: true,
    warning: "Temel görüntüleyici yolu mevcut olsa da ürün seviyesinde stable onayı verilmemiştir.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#viewer--render",
  },
  {
    id: "search",
    label: "Search",
    status: "experimental",
    enabled: true,
    warning: "Arama PDFium metin geometrisini kullanır; sonuç doğruluğu belge yapısına bağlıdır.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#search--text-layer",
  },
  {
    id: "annotation",
    label: "Annotation",
    status: "experimental",
    enabled: true,
    warning: "Annotation iş akışı deneysel durumdadır.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#annotation",
  },
  {
    id: "page_manipulation",
    label: "Page manipulation",
    status: "experimental",
    enabled: true,
    warning: "Desteklenen sayfa işlemleri deneysel durumdadır; iskele alt eylemler ayrıca kapatılmıştır.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#page-manipulation",
  },
  {
    id: "undo_redo",
    label: "Undo / redo",
    status: "experimental",
    enabled: true,
    warning: "Artımlı adımlar yalnız fark (delta) olarak, tam yeniden yazım adımları ise tam kopya olarak saklanır (yön başına en fazla 50 adım; oturumda 1 GiB). Şifresiz belgelerde kaydedilmiş durumun geçmişi yeniden başlatmalar arasında saklanır (belge başına 64 MiB, genel 256 MiB / 64 belge); dosya dışarıdan değiştirilirse eski geçmiş reddedilir ve şifreli PDF'ler kalıcı olarak saklanmaz.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/undo-redo-and-incremental-save-design.md",
  },
  {
    id: "page_merge_direct",
    label: "Direct page merge command",
    status: "experimental",
    enabled: true,
    warning: "Açık belgenin kaydedilmemiş hali kullanılır. Sonuç yeni bir dosyaya yazılır ve otomatik açılır; açık belgenin veya eklenen PDF'in yolu hedef olamaz. Kullanıcı parolasıyla şifreli ek PDF'ler açılamaz ve birleştirme başarısız olur; yalnız sahip parolalı ek PDF'ler birleştirilir. Sonuç dosyası şifresiz yazılır, kaynakların parola ve izin kısıtlamaları taşınmaz.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#page-manipulation",
  },
  {
    id: "page_insert_blank",
    label: "Insert blank page",
    status: "experimental",
    enabled: true,
    warning: "Boş sayfa artımlı olarak eklenir ve geri alınabilir; imzalı belgede imzadan sonra yapılmış bir değişiklik olarak görünür.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#page-manipulation",
  },
  {
    id: "ocr",
    label: "OCR",
    status: "experimental",
    enabled: true,
    warning: "OCR kullanılabilirliği kurulu motor ve dile göre değişebilir.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#ocr",
  },
  {
    id: "macos_vision_ocr",
    label: "Apple Vision OCR",
    status: "platform_limited",
    enabled: true,
    warning: "Yalnız macOS üzerinde kullanılabilir (PDF sayfaları ve bağımsız görseller); runtime davranışı tüm sürümlerde doğrulanmamıştır.",
    platform: ["macos"],
    documentation: "docs/engineering/feature-matrix.md#ocr",
  },
  {
    id: "local_ai",
    label: "Yapay Zeka (AI)",
    status: "experimental",
    enabled: true,
    warning: "Belge içeriği yapılandırılan AI endpoint’ine gönderilebilir. Yalnızca loopback endpoint kullanıldığında trafik cihaz içinde kalır.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#ai--rag",
  },
  {
    id: "document_compare",
    label: "Belge karşılaştırma",
    status: "experimental",
    enabled: true,
    warning: "Metin ve görsel piksel fark bölgeleri karşılaştırılır (görsel karşılaştırma ilk 200 eşleşen sayfa ile sınırlıdır; sayfa boyut ve sayfa sayısı farkları raporlanır). Parola korumalı seçilen PDF dosyaları desteklenmez.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#document-compare",
  },
  {
    id: "sensitive_data_scan",
    label: "Hassas veri tespiti",
    status: "experimental",
    enabled: true,
    warning: "Eşleşmeler otomatik tahmindir; hassas verilerin tamamını bulduğu garanti edilmez.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#redaction",
  },
  {
    id: "redaction",
    label: "Secure redaction",
    status: "experimental",
    enabled: true,
    warning: "Deneysel: seçilen bölgeler yeni bir dosyada kalıcı olarak kaldırılır, ancak etkilenen sayfalar resme dönüştürülür. Bu sayfalarda metin seçimi, arama, erişilebilirlik (ekran okuyucu metni), form alanları ve vektör kalitesi kaybolur. Hassas veri taraması eksiksiz değildir; gizlenmesi gereken her bölgeyi kendiniz kontrol edin.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#redaction",
  },
  {
    id: "sanitization",
    label: "Sanitization",
    status: "experimental",
    enabled: true,
    warning: "Deneysel: yalnız desteklenen PDF yapıları temizlenir; ön inceleme her gizli içeriği bulmayabilir. XFA formları, RichMedia/multimedya, optional content katmanları ve şifreli belgeler temizlenemez ve işlemi engeller. Çıktı yeni bir dosyaya tam yeniden yazımdır; dijital imzaları geçersiz kılar.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#sanitization",
  },
  {
    id: "pades_signing",
    label: "PAdES signing",
    status: "experimental",
    enabled: true,
    warning:
      "Deneysel: görünmez bir PAdES onay imzası (B-B çevrimdışı; yapılandırılmış HTTPS TSA ile B-T/B-LT/B-LTA) ayrı bir dosyaya eklenir ve imzadan sonra bağımsız olarak doğrulanır. Yalnız modern şifreli PKCS#12 (.p12/.pfx) dosyaları kullanılabilir; imzalayanın güvenilirliği imza anında garanti edilmez. Şifreli PDF'ler imzalanamaz.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#signature--pades",
  },
  {
    id: "pades_signing_keychain",
    label: "PAdES signing with macOS Keychain",
    status: "experimental",
    enabled: true,
    warning:
      "Deneysel: Anahtar Zinciri'ndeki imza kimliğiyle görünmez bir PAdES onay imzası (B-B çevrimdışı; yapılandırılmış HTTPS TSA ile B-T/B-LT/B-LTA) eklenir. Özel anahtar Anahtar Zinciri'nden çıkmaz; erişim izni sistemin kendi penceresiyle istenir. İmzalayanın güvenilirliği imza anında garanti edilmez.",
    platform: ["macos"],
    documentation: "docs/engineering/feature-matrix.md#signature--pades",
  },
  {
    id: "signature_verification",
    label: "Signature verification",
    status: "experimental",
    enabled: true,
    warning:
      "İmza doğrulaması: ByteRange, revizyonlar ve CMS kriptografik bütünlüğü ile güven zinciri (G4), zaman damgası ve iptal/LTV (G5) durumları ayrı ayrı raporlanır; varsayılan mod çevrimdışıdır.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#signature--pades",
  },
  {
    id: "ltv",
    label: "LTV",
    status: "experimental",
    enabled: true,
    warning:
      "Deneysel: PAdES B-T, B-LT (/DSS ve /VRI) ve B-LTA (/DocTimeStamp) işlemleri için yapılandırılmış bir HTTPS zaman damgası (TSA) ve çevrimiçi mod gerekir; hata durumunda sessizce alt seviyeye düşülmez.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#signature--pades",
  },
  {
    id: "signature_settings",
    label: "Signature settings / TSA / trust store",
    status: "experimental",
    enabled: true,
    warning:
      "Deneysel: TSA adresleri yalnız kullanıcı ayarlarından alınır; varsayılan mod çevrimdışıdır ve ağ çağrısı yapılmaz. Güven deposu ayarları sistem kök deposunu veya kullanıcının eklediği CA sertifikalarını belirler.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#signature--pades",
  },
  {
    id: "basic_accessibility_audit",
    label: "Basic accessibility audit",
    status: "experimental",
    enabled: true,
    warning: "Uygulanan makine kontrolleri sınırlıdır; sonuç PDF/UA uygunluğu veya erişilebilirlik garantisi değildir.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#accessibility--pdf-ua",
  },
  {
    id: "pdf_ua_machine_validation",
    label: "PDF/UA machine validation",
    status: "experimental",
    enabled: true,
    warning: "Deneysel: Kurulu veraPDF ile belgenin kopyası üzerinde PDF/UA makine kontrolleri çalıştırır. Sonuç uygunluk beyanı değildir; insan kontrolleri gerekir. veraPDF ve Java uygulamayla gelmez.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/pdf-ua-validation-strategy.md",
  },
  {
    id: "pdf_auto_tag",
    label: "PDF Auto-Tag",
    status: "experimental",
    enabled: true,
    warning: "Deneysel: Etiketsiz bir belgeye görünümü değiştirmeden yapı ağacı ekler. Roller sezgiseldir; sonuç insan incelemesi gerektirir ve uygunluk beyanı değildir. Görsellere alt metin yazılmaz.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#accessibility--pdf-ua",
  },
  {
    id: "reading_order_editing",
    label: "Reading-order editing",
    status: "experimental",
    enabled: true,
    warning: "Deneysel: Etiketli belgede yapı öğelerinin sırasını ve sayfaların sekme sırasını değiştirir; sayfa içeriği ve görünümü değişmez. Sonuç insan incelemesi gerektirir ve uygunluk beyanı değildir.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#accessibility--pdf-ua",
  },
  {
    id: "pdf_x_export",
    label: "PDF/X export",
    status: "disabled",
    enabled: false,
    warning: "Gerçek PDF/X conversion ve validation uygulanmamıştır; production export yüzeyi yoktur.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#prepress--pdf-x",
  },
  {
    id: "page_box_editing",
    label: "Page-box editing",
    status: "experimental",
    enabled: true,
    warning: "Deneysel: Seçili sayfaların CropBox, BleedBox, TrimBox ve ArtBox değerlerini artımlı olarak değiştirir; içerik değişmez, MediaBox düzenlenmez. PDF/X uygunluğu ya da baskıya hazırlık beyanı değildir.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#prepress--pdf-x",
  },
  {
    id: "pdf_x_readiness_check",
    label: "PDF/X readiness check",
    status: "experimental",
    enabled: true,
    warning: "Deneysel: PDF/X-4 için salt okunur bir kontrol listesidir. Kurallar lisanslı ISO metninden değil, herkese açık ikincil kaynaklardan alınmıştır; kaynağı olmayan kurallar sonuç üretmez. Sonuç bir uygunluk beyanı değildir ve bağımsız doğrulamanın yerini tutmaz.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#prepress--pdf-x",
  },
  {
    id: "print_resource_inspection",
    label: "Print resource inspection",
    status: "experimental",
    enabled: true,
    warning: "PDF kaynak sözlüklerini ve sınırlı içerik akışı kullanımlarını (Form XObject ve satır içi görseller dahil; sahip/oturum parolalı şifreli PDF'lerde çözülebilen yapılar) inceler. Açıklamalar, katman görünürlüğü (OCG), kırpma/görünürlük, RIP/CMM çıktısı, baskı sonucu veya PDF/X uygunluğu garanti edilmez.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#prepress--pdf-x",
  },
  {
    id: "rgb_derived_print_preview",
    label: "RGB-derived print preview",
    status: "experimental",
    enabled: true,
    warning: "Ekran RGB render'ından matematiksel olarak türetilir. ICC tabanlı separasyon, gerçek mürekkep ölçümü veya RIP çıktısı değildir.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#prepress--pdf-x",
  },
  {
    id: "plugin_system",
    label: "Plugin system",
    status: "experimental",
    enabled: true,
    buildProfiles: ["development"],
    warning: "Yalnız geliştirme derlemesinde açıktır; üretim derlemesinde arka uç kapısı kapalıdır. Eklentiler belgeye, dosya yollarına, parolalara veya içeriğe erişemez; yalnız günlük yazabilir (plugin:log) ve bildirim gösterebilir (ui:notification). Kancalar belge açma, dışa aktarma/bölme/birleştirme/küçültme ve komut paleti olaylarında çalışır; yük yalnız sayfa sayısı ve biçim içerir.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#plugins",
  },
  {
    id: "batch_processing",
    label: "Batch processing",
    status: "experimental",
    enabled: true,
    warning: "Deneysel: seçilen PDF'lerin kopyalarını üretir; girdi dosyaları ve açık belge değişmez. Parola isteyen dosyalar atlanır, toplu işlemde parola sorulmaz. Yalnız sahip parolasıyla kısıtlanmış dosyalar küçültme ve güvenlik kopyasında atlanır.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#batch-processing",
  },
  {
    id: "form_editing",
    label: "Form editing",
    status: "experimental",
    enabled: true,
    warning: "Form doldurma deneyseldir: değişiklikler alan odaktan çıkınca belgeye artımlı olarak yazılır; imzalı belgeler imzadan sonra değiştirilmiş görünür.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/form-filling-plan.md",
  },
  {
    id: "form_authoring",
    label: "Form authoring",
    status: "experimental",
    enabled: true,
    warning: "Form tasarımı deneyseldir: alan ekleme, taşıma, silme ve özellik değişiklikleri belgeye artımlı olarak hemen yazılır.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/form-authoring-plan.md",
  },
  {
    id: "searchable_pdf_export",
    label: "Searchable PDF export",
    status: "experimental",
    enabled: true,
    warning: "Aranabilir PDF deneyseldir: kurulu Tesseract ve seçilen dilin verisi gerekir; doğruluk taramanın kalitesine bağlıdır. Kopya baştan yazılır, belgedeki dijital imzalar kopyada geçersiz olur. Açık belge değişmez.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#ocr",
  },
  {
    id: "macos_continuity_camera",
    label: "macOS Continuity Camera",
    status: "experimental",
    enabled: true,
    warning: "iPhone/iPad ile tarama deneyseldir: macOS 10.14 veya üstü; cihaz aynı Apple hesabıyla oturum açmış, Wi-Fi ve Bluetooth açık ve Mac'e yakın olmalıdır. Gelen sayfalar tek, geri alınabilir bir adımda eklenir.",
    platform: ["macos"],
    documentation: "docs/engineering/feature-matrix.md#platform-specific-features",
  },
  {
    id: "macos_share",
    label: "macOS Share",
    status: "platform_limited",
    enabled: true,
    warning: "Yalnız macOS üzerinde kullanılabilir; runtime davranışı tüm sürümlerde doğrulanmamıştır.",
    platform: ["macos"],
    documentation: "docs/engineering/feature-matrix.md#platform-specific-features",
  },
  {
    id: "text_to_speech",
    label: "Text to speech",
    status: "experimental",
    enabled: true,
    warning: "Metin okuma sistemin kurulu TTS motoruna bağlıdır (macOS: say, Windows: System.Speech, Linux: espeak-ng veya espeak); ses ve dil desteği sisteme bağlıdır.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#platform-specific-features",
  },
  {
    id: "markdown_notes_export",
    label: "Markdown notes export",
    status: "experimental",
    enabled: true,
    warning: "Notlar belgedeki PDF açıklamalarından üretilir; kaydedilmemiş değişiklikler dahildir.",
    platform: ALL_DESKTOP_PLATFORMS,
    documentation: "docs/engineering/feature-matrix.md#annotation",
  },
];

function isNonEmptyString(value) {
  return typeof value === "string" && value.trim().length > 0;
}

export function validateFeatureRegistryRecords(records) {
  if (!Array.isArray(records)) {
    throw new TypeError("Feature registry records must be an array.");
  }

  const ids = new Set();
  for (const record of records) {
    if (!record || typeof record !== "object" || Array.isArray(record)) {
      throw new TypeError("Each feature registry record must be an object.");
    }

    for (const field of REQUIRED_FIELDS) {
      if (!Object.prototype.hasOwnProperty.call(record, field)) {
        throw new TypeError(`Feature record is missing required field: ${field}`);
      }
    }

    if (!isNonEmptyString(record.id) || !/^[a-z0-9_]+$/.test(record.id)) {
      throw new TypeError("Feature id must be a non-empty snake_case string.");
    }
    if (ids.has(record.id)) {
      throw new TypeError(`Duplicate feature id: ${record.id}`);
    }
    ids.add(record.id);

    if (!isNonEmptyString(record.label)) {
      throw new TypeError(`Feature ${record.id} has an invalid label.`);
    }
    if (!FEATURE_STATUSES.includes(record.status)) {
      throw new TypeError(`Feature ${record.id} has an invalid status.`);
    }
    if (typeof record.enabled !== "boolean") {
      throw new TypeError(`Feature ${record.id} has an invalid enabled value.`);
    }
    if (typeof record.warning !== "string") {
      throw new TypeError(`Feature ${record.id} has an invalid warning.`);
    }
    if (
      !Array.isArray(record.platform) ||
      record.platform.length === 0 ||
      record.platform.some((platform) => !ALL_DESKTOP_PLATFORMS.includes(platform)) ||
      new Set(record.platform).size !== record.platform.length
    ) {
      throw new TypeError(`Feature ${record.id} has an invalid platform list.`);
    }
    if (!isNonEmptyString(record.documentation)) {
      throw new TypeError(`Feature ${record.id} has invalid documentation metadata.`);
    }
    if (
      Object.prototype.hasOwnProperty.call(record, "buildProfiles") &&
      (
        !Array.isArray(record.buildProfiles) ||
        record.buildProfiles.length === 0 ||
        record.buildProfiles.some((profile) => !BUILD_PROFILES.includes(profile)) ||
        new Set(record.buildProfiles).size !== record.buildProfiles.length
      )
    ) {
      throw new TypeError(`Feature ${record.id} has an invalid buildProfiles list.`);
    }
    for (const field of Object.keys(record)) {
      if (!REQUIRED_FIELDS.includes(field) && !OPTIONAL_FIELDS.includes(field)) {
        throw new TypeError(`Feature ${record.id} has an unknown field: ${field}`);
      }
    }
  }

  return true;
}

function freezeRecord(record) {
  return Object.freeze({
    ...record,
    platform: Object.freeze([...record.platform]),
    ...(record.buildProfiles ? { buildProfiles: Object.freeze([...record.buildProfiles]) } : {}),
  });
}

function buildAllowed(feature, build) {
  return !Array.isArray(feature.buildProfiles) || feature.buildProfiles.includes(build);
}

validateFeatureRegistryRecords(RAW_FEATURES);

export const featureRegistry = Object.freeze(
  Object.fromEntries(RAW_FEATURES.map((record) => [record.id, freezeRecord(record)])),
);

function normalizePlatform(platform) {
  const normalized = typeof platform === "string" ? platform.toLowerCase() : "";
  if (
    normalized === "macos" ||
    normalized === "mac" ||
    normalized === "darwin" ||
    normalized.includes("mac")
  ) return "macos";
  if (
    normalized === "windows" ||
    normalized === "win32" ||
    normalized === "win" ||
    normalized.includes("windows")
  ) return "windows";
  if (normalized === "linux" || normalized.includes("linux")) return "linux";
  return "unknown";
}

function detectRuntimePlatform() {
  if (typeof navigator !== "undefined") {
    const navPlatform = normalizePlatform(navigator.userAgentData?.platform || navigator.platform || "");
    if (navPlatform !== "unknown") return navPlatform;
  }
  if (typeof process !== "undefined" && process.platform) {
    return normalizePlatform(process.platform);
  }
  return "unknown";
}

export function getRuntimeFeatureContext(overrides = {}) {
  const explicitBuild = overrides.build;
  const build = explicitBuild === "development" || explicitBuild === "production"
    ? explicitBuild
    : import.meta.env?.DEV
      ? "development"
      : "production";

  return Object.freeze({
    build,
    platform: normalizePlatform(overrides.platform ?? detectRuntimePlatform()),
  });
}

export function getFeature(featureId) {
  return typeof featureId === "string" ? featureRegistry[featureId] || null : null;
}

function unavailableReason(feature, context) {
  if (!feature) return "Bilinmeyen özellik kimliği.";
  if (feature.status === "mock") return feature.warning || "Bu özellik yalnız bir mock taslaktır.";
  if (feature.status === "disabled") return feature.warning || "Bu özellik devre dışıdır.";
  if (!feature.enabled) return feature.warning || "Bu özellik ürün seviyesinde kapalıdır.";
  if (!buildAllowed(feature, context.build)) {
    return feature.buildProfiles.includes("development")
      ? `${feature.label} yalnız geliştirme derlemesinde çalışır.`
      : `${feature.label} bu derlemede çalışmaz.`;
  }
  if (context.platform === "unknown") return "Çalışma platformu güvenli biçimde belirlenemedi.";
  if (!feature.platform.includes(context.platform)) {
    return `${feature.label} bu platformda kullanılamaz.`;
  }
  return "";
}

export function isFeatureRunnable(featureId, context = {}) {
  const feature = getFeature(featureId);
  return isFeatureRecordRunnable(feature, context);
}

export function isFeatureRecordRunnable(feature, context = {}) {
  const runtimeContext = getRuntimeFeatureContext(context);
  return Boolean(
    feature &&
    typeof feature.enabled === "boolean" &&
    FEATURE_STATUSES.includes(feature.status) &&
    Array.isArray(feature.platform) &&
    feature.enabled &&
    feature.status !== "mock" &&
    feature.status !== "disabled" &&
    buildAllowed(feature, runtimeContext.build) &&
    runtimeContext.platform !== "unknown" &&
    feature.platform.includes(runtimeContext.platform),
  );
}

export function isFeatureVisible(featureId, context = {}) {
  return isFeatureRecordVisible(getFeature(featureId), context);
}

// Record-based variants evaluate a record without looking it up in the built-in
// registry, so status rules (e.g. `mock`) stay testable without a real record of
// that status. The id-based functions above and below delegate to them.
export function isFeatureRecordVisible(feature, context = {}) {
  if (!feature || !Array.isArray(feature.platform)) return false;

  const runtimeContext = getRuntimeFeatureContext(context);
  if (
    runtimeContext.platform === "unknown" ||
    !feature.platform.includes(runtimeContext.platform)
  ) {
    return false;
  }
  if (isFeatureRecordRunnable(feature, runtimeContext)) return true;

  return runtimeContext.build === "development";
}

export function getFeaturePresentation(featureId, context = {}) {
  return presentFeatureRecord(getFeature(featureId), featureId, context);
}

export function getFeatureRecordPresentation(feature, context = {}) {
  return presentFeatureRecord(feature || null, feature?.id, context);
}

function presentFeatureRecord(feature, featureId, context) {
  const runtimeContext = getRuntimeFeatureContext(context);
  const runnable = isFeatureRecordRunnable(feature, runtimeContext);
  const visible = isFeatureRecordVisible(feature, runtimeContext);
  const reason = runnable ? "" : unavailableReason(feature, runtimeContext);

  return Object.freeze({
    feature,
    featureId: typeof featureId === "string" ? featureId : "",
    status: feature?.status || "disabled",
    badge: feature?.status === "stable" ? "" : (feature?.status || "disabled").toUpperCase(),
    warning: feature?.warning || reason,
    reason,
    visible,
    runnable,
    context: runtimeContext,
  });
}

// This registry is a frontend presentation and defense-in-depth gate. It is not a
// backend authorization boundary; native commands must enforce their own security.
