import { FeatureUnavailableError, guardFeatureAction } from "./featureActionGuard.js";
import { getFeature, getFeaturePresentation } from "./featureRegistry.js";

export const COMMANDS = Object.freeze([
  { id: "open-metadata", title: "Belge Meta Verilerini Düzenle (Title, Author, Keywords)", icon: "🏷️", category: "Güvenlik & Meta", featureId: null, requiresPdf: true },
  { id: "open-security", title: "Parola ile Koru / Güvenliği Kaldır (Kopya Kaydet)", icon: "🔒", category: "Güvenlik & Meta", featureId: null, requiresPdf: true },
  { id: "open-optimize", title: "Dosya Boyutunu Küçült (Optimize Edilmiş Kopya Kaydet)", icon: "🗜️", category: "Dışa Aktar", featureId: null, requiresPdf: true },
  { id: "open-sanitization", title: "Belgeyi Temizle (Gizli İçerik ve Metadata, Yeni Dosyaya Kaydet)", icon: "🧹", category: "Güvenlik & Meta", featureId: "sanitization", hideUnlessRunnable: true, requiresPdf: true },
  { id: "open-signature-settings", title: "İmza Ayarları (TSA ve Güven Deposu)", icon: "🛡️", category: "Güvenlik & Meta", featureId: "signature_settings" },
  { id: "open-batch", title: "Toplu İşlem (Birden Çok PDF'e Aynı İşlemi Uygula)", icon: "🗂️", category: "Dışa Aktar", featureId: "batch_processing" },
  { id: "open-xfdf", title: "Açıklamaları ve Form Verisini Dışa / İçe Aktar (XFDF / FDF)", icon: "💬", category: "Dışa Aktar", featureId: null, requiresPdf: true },
  { id: "reset-form-fields", title: "Formu Sıfırla (Varsayılan Değerlere Dön)", icon: "🔄", category: "Form", featureId: "form_editing", requiresPdf: true },
  { id: "flatten-form-fields", title: "Formu Düzleştir (Alanları Sabit İçeriğe Çevir)", icon: "📌", category: "Form", featureId: "form_editing", requiresPdf: true },
  { id: "open-page-labels", title: "Sayfa Etiketlerini Düzenle (i, ii, 1, 2…)", icon: "🔢", category: "Düzenleme", featureId: "page_manipulation", requiresPdf: true },
  { id: "open-outline-editor", title: "Yer İmlerini Düzenle", icon: "🔖", category: "Düzenleme", featureId: "page_manipulation", requiresPdf: true },
  { id: "open-page-boxes", title: "Sayfa Kutularını Düzenle (Kırp, Trim, Bleed, Art)", icon: "📐", category: "Düzenleme", featureId: "page_box_editing", requiresPdf: true },
  { id: "open-page-marks", title: "Üstbilgi / Altbilgi, Bates, Filigran ve Arka Plan", icon: "🖋️", category: "Düzenleme", featureId: "page_manipulation", requiresPdf: true },
  { id: "export-page-image", title: "Aktif Sayfayı Yüksek Çözünürlüklü Görsel (PNG / JPEG) Olarak Aktar", icon: "🎨", category: "Dışa Aktar", featureId: null, requiresPdf: true },
  { id: "open-bionic", title: "Biyonik Okuma Katmanı (Bionic Reading)", icon: "🧠", category: "Okuma Modları", featureId: null },
  { id: "toggle-ruler", title: "Odak Cetvelini Aç / Gizle (Line Focus)", icon: "📏", category: "Okuma Modları", featureId: null },
  { id: "open-analytics", title: "Oturum ve Okuma İstatistikleri", icon: "📊", category: "İstatistik", featureId: null },
  { id: "camera-scan", title: "iPhone/iPad ile Tara ve Ekle (Continuity Camera)", icon: "📱", category: "Donanım", featureId: "macos_continuity_camera", requiresPdf: true },
  { id: "speak-page", title: "Sayfayı Sesli Oku", icon: "🔊", category: "Ses", featureId: "text_to_speech" },
  { id: "stop-speak", title: "Sesli Okumayı Durdur", icon: "⏹️", category: "Ses", featureId: "text_to_speech" },
  { id: "share-macos", title: "macOS Paylaşım Menüsü (Share Sheet)", icon: "📤", category: "Paylaşım", featureId: "macos_share" },
  { id: "open-ai-assistant", title: "Yapay Zeka Asistanı / Belge Özetle", icon: "🤖", category: "Yapay Zeka", featureId: "local_ai" },
  { id: "toggle-ocr-banner", title: "Sayfa OCR Şeridini Göster / Gizle (Tesseract)", icon: "🔤", category: "OCR", featureId: "ocr", requiresPdf: true },
  { id: "run-ocr-page", title: "Taranmış Sayfaya OCR Uygula (Apple Vision)", icon: "👁️", category: "OCR", featureId: "macos_vision_ocr", requiresPdf: true },
  { id: "open-searchable-pdf", title: "Aranabilir PDF Olarak Kaydet (OCR Metin Katmanı)", icon: "🔎", category: "OCR", featureId: "searchable_pdf_export", requiresPdf: true },
  { id: "toggle-dark-mode", title: "Akıllı Gece Modu (Smart Dark Mode)", icon: "🌙", category: "Görünüm", featureId: "pdf_viewer" },
  { id: "toggle-book-mode", title: "Kitap Modu (Çift Sayfa)", icon: "📖", category: "Görünüm", featureId: "pdf_viewer", requiresPdf: true },
  { id: "toggle-sidebar", title: "Sol Paneli Göster / Gizle", icon: "🖼️", category: "Arayüz", featureId: "pdf_viewer" },
  { id: "open-search", title: "Belge İçi Metin Arama (Cmd+F)", icon: "🔍", category: "Gezinti", featureId: "search", requiresPdf: true },
  { id: "export-notes-md", title: "Notları Markdown (.md) Olarak Dışa Aktar", icon: "📝", category: "Not Alma", featureId: "markdown_notes_export", requiresPdf: true },
  { id: "undo-mutation", title: "Son Değişikliği Geri Al (Cmd+Z)", icon: "↩️", category: "Düzenleme", featureId: "undo_redo", requiresPdf: true },
  { id: "redo-mutation", title: "Geri Alınan Değişikliği Yinele (Shift+Cmd+Z)", icon: "↪️", category: "Düzenleme", featureId: "undo_redo", requiresPdf: true },
  { id: "insert-blank-page-after-current", title: "Geçerli Sayfadan Sonra Boş Sayfa Ekle", icon: "📄", category: "Düzenleme", featureId: "page_insert_blank", requiresPdf: true },
  { id: "split-pdf", title: "PDF Sayfalarını Böl / Seçili Sayfaları Dışa Aktar", icon: "✂️", category: "Düzenleme", featureId: "page_manipulation", requiresPdf: true },
  { id: "merge-pdf", title: "Başka Bir PDF ile Birleştir", icon: "➕", category: "Düzenleme", featureId: "page_merge_direct", requiresPdf: true },
  { id: "reset-zoom", title: "Yakınlaştırmayı Sıfırla (%100)", icon: "🎯", category: "Görünüm", featureId: "pdf_viewer" },
].map((command) => Object.freeze(command)));

export function validateCommandFeatureMappings(commands = COMMANDS) {
  for (const command of commands) {
    if (!command || typeof command.id !== "string" || !command.id) {
      throw new TypeError("Command id is required.");
    }
    if (!Object.prototype.hasOwnProperty.call(command, "featureId")) {
      throw new TypeError(`Command ${command.id} is missing featureId.`);
    }
    if (command.featureId !== null && !getFeature(command.featureId)) {
      throw new TypeError(`Command ${command.id} references unknown feature ${command.featureId}.`);
    }
  }
  return true;
}

validateCommandFeatureMappings();

export function getCommandById(commandId) {
  return COMMANDS.find((command) => command.id === commandId) || null;
}

export function getCommandPresentation(command, context = {}) {
  if (!command) {
    return Object.freeze({
      visible: false,
      runnable: false,
      status: "disabled",
      badge: "DISABLED",
      warning: "Bilinmeyen komut.",
      reason: "Bilinmeyen komut.",
    });
  }
  const base = command.featureId === null
    ? Object.freeze({
        visible: true,
        runnable: true,
        status: "stable",
        badge: "",
        warning: "",
        reason: "",
      })
    : getFeaturePresentation(command.featureId, context);

  if (command.requiresPdf && context?.isPdf === false) {
    return Object.freeze({
      ...base,
      runnable: false,
      warning: base.warning || "Bu işlem için açık bir PDF belgesi gerekir.",
      reason: base.reason || "Açık bir PDF belgesi yok.",
    });
  }
  return base;
}

export function filterCommands(query = "", context = {}, commands = COMMANDS) {
  const normalizedQuery = String(query).trim().toLocaleLowerCase("tr");
  return commands
    .map((command) => ({
      ...command,
      presentation: getCommandPresentation(command, context),
    }))
    .filter((command) => command.presentation.visible)
    // Some commands (destructive exports) are never listed as a disabled preview.
    .filter((command) => !command.hideUnlessRunnable || command.presentation.runnable)
    .filter((command) => (
      !normalizedQuery ||
      command.title.toLocaleLowerCase("tr").includes(normalizedQuery) ||
      command.category.toLocaleLowerCase("tr").includes(normalizedQuery)
    ));
}

export function moveCommandSelection(currentIndex, direction, commands) {
  if (!Array.isArray(commands) || commands.length === 0) return 0;
  const delta = direction === "up" ? -1 : 1;
  return (currentIndex + delta + commands.length) % commands.length;
}

export async function selectCommand(command, context, onSelect) {
  if (!command) {
    throw new FeatureUnavailableError("unknown_command", getCommandPresentation(null, context));
  }
  if (typeof onSelect !== "function") {
    throw new TypeError("Command select callback must be a function.");
  }
  if (command.requiresPdf && context?.isPdf === false) {
    throw new FeatureUnavailableError(command.featureId || command.id, getCommandPresentation(command, context));
  }
  if (command.featureId === null) {
    return await onSelect(command.id);
  }
  return await guardFeatureAction(command.featureId, context, () => onSelect(command.id));
}
