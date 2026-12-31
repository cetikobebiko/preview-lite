// Builds the toolbar's overflow menu. Feature gates decide visibility and
// runnability exactly as the old HUD buttons did; only the presentation moved.

const BADGE_LABELS = {
  EXPERIMENTAL: "Deneysel",
  MOCK: "Örnek",
  PLATFORM_LIMITED: "Sınırlı",
  DISABLED: "Kapalı",
};

export const badgeLabel = (badge) => (badge ? BADGE_LABELS[badge] ?? badge : "");

export function buildToolbarMenu({
  isPdf,
  hasDocument,
  viewer,
  ui,
  featureUi,
  onFeatureAction,
  actions,
  formInfo = null,
  recentFiles = null,
}) {
  const feature = (featureId, label, run, extra = {}, visible = featureUi(featureId).visible) => {
    if (!visible) return null;
    const state = featureUi(featureId);
    return {
      id: featureId,
      label,
      badge: badgeLabel(state.badge),
      hint: state.warning || "",
      disabled: !state.runnable,
      onSelect: () => onFeatureAction(featureId, run),
      ...extra,
    };
  };
  const formActionExtra = (id) => {
    if (formInfo?.form_type === "XfaFull") {
      return { id, disabled: true, hint: "Dinamik XFA formları desteklenmez." };
    }
    if (formInfo?.form_type === "None") {
      return { id, disabled: true, hint: "Bu belgede etkileşimli form alanı yok." };
    }
    return { id };
  };
  const item = (id, label, onSelect, extra = {}) => ({ id, label, badge: "", hint: "", disabled: false, onSelect, ...extra });
  const panel = (name) => ({ checked: Boolean(ui.panels[name]) });

  const sections = [];
  if (isPdf) {
    sections.push({
      id: "navigation",
      items: [
        item("go-back", "Geri git", actions.onGoBack, { disabled: viewer.historyStack.length === 0 }),
        item("go-forward", "İleri git", actions.onGoForward, { disabled: viewer.forwardStack.length === 0 }),
      ],
    });
  }
  if (hasDocument) {
    sections.push({
      id: "view",
      label: "Görünüm",
      items: [
        isPdf && item("single-page", "Tek sayfa", actions.onToggleSinglePage, { checked: viewer.isSinglePageMode }),
        isPdf && item("book-mode", "Kitap görünümü", actions.onToggleBookMode, { checked: viewer.isBookMode }),
        isPdf && viewer.isBookMode && item("cover-mode", "Kapak sayfası ayrı", () => (viewer.coverMode = !viewer.coverMode), { checked: viewer.coverMode }),
        item("smart-dark", "Akıllı koyu mod", actions.onToggleDarkMode, { checked: viewer.isSmartDarkMode }),
        item("reading-ruler", "Okuma cetveli", () => ui.togglePanel("readingRuler"), panel("readingRuler")),
        item("bionic", "Bionic okuma…", actions.onOpenBionic),
      ],
    });
    sections.push({
      id: "tools",
      label: "Araçlar",
      items: [
        isPdf && feature("ocr", "Sayfa OCR şeridi", () => ui.togglePanel("pageOcr"), panel("pageOcr")),
        feature("macos_vision_ocr", "Metni tanı (OCR)", actions.onRunOcr),
        viewer.isSpeaking
          ? featureUi("text_to_speech").visible
            && item("text_to_speech", "Okumayı durdur", actions.onStopSpeaking, { disabled: !featureUi("text_to_speech").runnable })
          : feature("text_to_speech", "Sesli oku", actions.onSpeak),
        feature("local_ai", "Yapay zekâ asistanı", () => ui.togglePanel("aiAssistant"), panel("aiAssistant")),
      ],
    });
  }
  if (isPdf) {
    sections.push({
      id: "inspect",
      label: "İnceleme",
      items: [
        feature("basic_accessibility_audit", "Erişilebilirlik denetimi", () => ui.togglePanel("a11y"), panel("a11y")),
        // Shown when either prepress feature is visible, gated by print_resource_inspection.
        feature("print_resource_inspection", "Baskı kaynakları", () => ui.togglePanel("prepress"), panel("prepress"),
          featureUi("print_resource_inspection").visible || featureUi("rgb_derived_print_preview").visible),
        feature("sensitive_data_scan", "Hassas veri taraması", () => ui.togglePanel("sensitiveDataScan"), panel("sensitiveDataScan")),
        feature("redaction", "Güvenli redaksiyon", () => ui.togglePanel("secureRedaction"), panel("secureRedaction")),
        feature("signature_verification", "İmzaları incele", () => ui.togglePanel("signatureVerification"), panel("signatureVerification")),
        feature("document_compare", "Belgeyi karşılaştır…", () => ui.togglePanel("documentCompare"), panel("documentCompare")),
      ],
    });
  }
  const buildRecentFilesSubmenu = () => {
    if (!recentFiles) return null;
    const entries = Array.isArray(recentFiles.entries) ? recentFiles.entries : [];
    const hasMissing = Boolean(recentFiles.hasMissing);
    const submenu = [];
    if (entries.length === 0) {
      submenu.push(item("recent-empty", "Son açılan dosya yok", () => {}, { disabled: true }));
    } else {
      entries.forEach((entry, index) => {
        const unavailable = entry.status === "missing" || entry.status === "unreadable";
        const badge = entry.status === "missing"
          ? "Bulunamadı"
          : entry.status === "unreadable"
            ? "Erişilemiyor"
            : "";
        const hint = entry.status === "missing"
          ? "Dosya taşınmış veya silinmiş — yeniden konumlandırmak veya kaldırmak için tıklayın"
          : entry.status === "unreadable"
            ? "Dosyaya erişilemiyor — yeniden konumlandırmak veya kaldırmak için tıklayın"
            : entry.directory || "";
        submenu.push(
          item(
            `recent-file-${index}`,
            entry.fileName,
            () => (unavailable ? actions.onSelectMissingRecentFile?.(entry) : actions.onOpenRecentFile?.(entry)),
            { badge, hint },
          ),
        );
      });
      if (hasMissing) {
        submenu.push(
          item("recent-prune-missing", "Eksik olanları temizle", () => actions.onPruneMissingRecentFiles?.(), {
            separatorBefore: true,
          }),
        );
      }
      submenu.push(
        item("recent-clear", "Listeyi temizle", () => actions.onClearRecentFiles?.(), {
          separatorBefore: !hasMissing,
        }),
      );
    }
    return item("recent-files", "Son dosyalar", () => {}, {
      submenu,
      badge: hasMissing ? `${recentFiles.missingCount} eksik` : "",
    });
  };

  sections.push({
    id: "document",
    label: "Belge",
    items: [
      item("open", "Aç…", actions.onSelectFile, { shortcut: "⌘O" }),
      buildRecentFilesSubmenu(),
      isPdf ? feature("page_manipulation", "Sayfaları düzenle…", () => ui.openModal("page_organizer"), { id: "page_organizer" }) : null,
      feature("page_manipulation", "Birleştir / Böl…", () => ui.openModal("merge_split"), { id: "merge_split" }),
      isPdf ? item("security", "Güvenlik (parola)…", () => ui.openModal("security")) : null,
      isPdf ? item("optimize", "Dosya boyutunu küçült…", () => ui.openModal("optimize")) : null,
      isPdf ? feature("searchable_pdf_export", "Aranabilir PDF olarak kaydet…", () => ui.openModal("searchable_pdf"), { id: "searchable_pdf" }) : null,
      isPdf ? feature("pades_signing", "Belgeyi imzala…", () => ui.openModal("pades_signing"), { id: "pades_signing" }) : null,
      feature("signature_settings", "İmza ayarları (TSA ve güven deposu)…", () => ui.openModal("signature_settings"), { id: "signature_settings" }),
      feature("batch_processing", "Toplu işlem…", () => ui.openModal("batch"), { id: "batch" }),
      isPdf ? item("xfdf", "Açıklamalar ve form verisi (XFDF / FDF)…", () => ui.openModal("xfdf")) : null,
      isPdf ? feature("form_editing", "Formu sıfırla…", actions.onResetForm, formActionExtra("reset_form_fields")) : null,
      isPdf ? feature("form_editing", "Formu düzleştir…", actions.onFlattenForm, formActionExtra("flatten_form_fields")) : null,
      // Destructive export: listed only while the feature can actually run, never as a disabled preview.
      isPdf ? feature("sanitization", "Belgeyi temizle (gizli içerik ve metadata)…", () => ui.openModal("sanitization"), {},
        featureUi("sanitization").visible && featureUi("sanitization").runnable) : null,
    ],
  });
  sections.push({
    id: "app",
    items: [
      feature("plugin_system", "Eklentiler…", () => ui.openModal("plugin_manager")),
      feature("command_palette", "Komut paleti…", () => ui.openModal("command_palette")),
    ],
  });

  return sections
    .map((section) => ({ ...section, items: section.items.filter(Boolean) }))
    .filter((section) => section.items.length > 0);
}
