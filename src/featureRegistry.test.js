import { describe, expect, it } from "vitest";
import {
  featureRegistry,
  getFeature,
  FEATURE_STATUSES,
  getFeaturePresentation,
  getFeatureRecordPresentation,
  isFeatureRecordRunnable,
  isFeatureRecordVisible,
  isFeatureRunnable,
  isFeatureVisible,
  validateFeatureRegistryRecords,
} from "./featureRegistry.js";

const productionMac = { build: "production", platform: "macos" };
const developmentMac = { build: "development", platform: "macos" };

// No shipped feature is a mock; the status rules are exercised on a synthetic record.
const syntheticMock = Object.freeze({
  id: "synthetic_mock",
  label: "Synthetic mock",
  status: "mock",
  enabled: false,
  warning: "Yalnız taslaktır; gerçek işlem yapılmaz.",
  platform: ["macos", "windows", "linux"],
  documentation: "docs/engineering/feature-matrix.md",
});

describe("feature registry metadata", () => {
  it("contains complete, immutable records with unique ids", () => {
    expect(Object.isFrozen(featureRegistry)).toBe(true);
    const ids = Object.keys(featureRegistry);
    expect(ids.length).toBeGreaterThanOrEqual(20);
    expect(new Set(ids).size).toBe(ids.length);

    for (const feature of Object.values(featureRegistry)) {
      expect(Object.keys(feature).filter((key) => key !== "buildProfiles").sort()).toEqual([
        "documentation",
        "enabled",
        "id",
        "label",
        "platform",
        "status",
        "warning",
      ]);
      expect(Object.isFrozen(feature)).toBe(true);
      expect(Object.isFrozen(feature.platform)).toBe(true);
      if (feature.buildProfiles) expect(Object.isFrozen(feature.buildProfiles)).toBe(true);
    }
  });

  it("rejects missing, duplicate, and malformed metadata", () => {
    const valid = {
      id: "valid_feature",
      label: "Valid",
      status: "experimental",
      enabled: true,
      warning: "Warning",
      platform: ["macos"],
      documentation: "docs/example.md",
    };

    expect(() => validateFeatureRegistryRecords([{ ...valid, warning: undefined }])).toThrow();
    expect(() => validateFeatureRegistryRecords([valid, { ...valid }])).toThrow(/Duplicate/);
    expect(() => validateFeatureRegistryRecords([{ ...valid, status: "working" }])).toThrow();
    expect(() => validateFeatureRegistryRecords([{ ...valid, enabled: "yes" }])).toThrow();
    const { documentation: _removed, ...missingDocumentation } = valid;
    expect(() => validateFeatureRegistryRecords([missingDocumentation])).toThrow(/documentation/);
    expect(() => validateFeatureRegistryRecords([{ ...valid, buildProfiles: [] }])).toThrow(/buildProfiles/);
    expect(() => validateFeatureRegistryRecords([{ ...valid, buildProfiles: ["debug"] }])).toThrow(/buildProfiles/);
    expect(() =>
      validateFeatureRegistryRecords([{ ...valid, buildProfiles: ["development", "development"] }]),
    ).toThrow(/buildProfiles/);
    expect(() => validateFeatureRegistryRecords([{ ...valid, devOnly: true }])).toThrow(/unknown field/);
    expect(validateFeatureRegistryRecords([{ ...valid, buildProfiles: ["development"] }])).toBe(true);
  });
});

describe("feature policy", () => {
  it("keeps mock as a schema status and accepts a synthetic mock record", () => {
    expect(FEATURE_STATUSES).toContain("mock");
    expect(validateFeatureRegistryRecords([syntheticMock])).toBe(true);
  });

  it("never presents mock features as stable or runnable", () => {
    const feature = syntheticMock;
    expect(isFeatureRecordRunnable(feature, developmentMac)).toBe(false);
    expect(getFeatureRecordPresentation(feature, developmentMac).badge).toBe("MOCK");
    expect(isFeatureRecordRunnable({
      ...feature,
      enabled: true,
    }, developmentMac)).toBe(false);
    expect(getFeatureRecordPresentation({ ...feature, enabled: true }, developmentMac)).toMatchObject({
      runnable: false,
      badge: "MOCK",
    });
    expect(isFeatureRecordRunnable({
      ...getFeature("pdf_x_export"),
      enabled: true,
    }, developmentMac)).toBe(false);
  });

  it("hides mock features in production and shows them disabled in development", () => {
    expect(isFeatureRecordVisible(syntheticMock, productionMac)).toBe(false);
    expect(getFeatureRecordPresentation(syntheticMock, productionMac)).toMatchObject({
      visible: false,
      runnable: false,
    });
    const presentation = getFeatureRecordPresentation(syntheticMock, developmentMac);
    expect(presentation.visible).toBe(true);
    expect(presentation.runnable).toBe(false);
    expect(presentation.featureId).toBe("synthetic_mock");
    expect(presentation.status).toBe("mock");
    expect(presentation.warning).toBe(syntheticMock.warning);
    expect(presentation.reason).toBe(syntheticMock.warning);
  });

  it("falls back to a generic mock reason when a mock has no warning", () => {
    const presentation = getFeatureRecordPresentation({ ...syntheticMock, warning: "" }, developmentMac);
    expect(presentation.runnable).toBe(false);
    expect(presentation.reason).toBe("Bu özellik yalnız bir mock taslaktır.");
    expect(presentation.warning).toBe("Bu özellik yalnız bir mock taslaktır.");
  });

  it("presents a registry record the same way by id and by record", () => {
    for (const id of ["search", "pdf_x_export", "plugin_system", "macos_share"]) {
      for (const context of [productionMac, developmentMac, { build: "production", platform: "linux" }]) {
        expect(getFeatureRecordPresentation(getFeature(id), context)).toEqual(getFeaturePresentation(id, context));
        expect(isFeatureRecordVisible(getFeature(id), context)).toBe(isFeatureVisible(id, context));
      }
    }
    expect(getFeatureRecordPresentation(null, developmentMac)).toMatchObject({
      featureId: "",
      visible: false,
      runnable: false,
    });
  });

  it("does not make disabled features runnable", () => {
    const presentation = getFeaturePresentation("pdf_x_export", developmentMac);
    expect(presentation.visible).toBe(true);
    expect(presentation.runnable).toBe(false);
  });

  it("runs batch processing as experimental on every desktop build", () => {
    for (const context of [developmentMac, productionMac]) {
      const batch = getFeaturePresentation("batch_processing", context);
      expect(batch.status).toBe("experimental");
      expect(batch.runnable).toBe(true);
      expect(batch.visible).toBe(true);
      expect(batch.badge).toBe("EXPERIMENTAL");
    }
    expect(getFeature("batch_processing").warning).toMatch(/girdi dosyaları ve açık belge değişmez/);
    expect(getFeature("batch_processing").warning).toMatch(/Parola isteyen dosyalar atlanır/);
  });

  it("describes bounded content-stream usage inspection and encrypted PDF limits accurately for print_resource_inspection", () => {
    const inspection = getFeaturePresentation("print_resource_inspection", productionMac);
    expect(inspection.status).toBe("experimental");
    expect(inspection.runnable).toBe(true);
    expect(inspection.visible).toBe(true);
    expect(inspection.badge).toBe("EXPERIMENTAL");
    for (const phrase of ["içerik akışı", "Form XObject", "şifreli PDF", "RIP/CMM", "PDF/X uygunluğu garanti edilmez"]) {
      expect(inspection.warning).toContain(phrase);
    }
  });

  it("describes text + visual comparison limits accurately for document_compare", () => {
    const compare = getFeaturePresentation("document_compare", productionMac);
    expect(compare.status).toBe("experimental");
    expect(compare.runnable).toBe(true);
    expect(compare.visible).toBe(true);
    expect(compare.badge).toBe("EXPERIMENTAL");
    expect(compare.warning).toContain("Metin ve görsel");
    expect(compare.warning).toContain("200");
    expect(compare.warning).toContain("Parola korumalı");
    expect(compare.warning).not.toContain("Yalnız metin");
  });

  it("describes delta storage and saved-document persistence accurately for undo_redo", () => {
    const undoRedo = getFeaturePresentation("undo_redo", productionMac);
    expect(undoRedo.status).toBe("experimental");
    expect(undoRedo.runnable).toBe(true);
    expect(undoRedo.visible).toBe(true);
    expect(undoRedo.badge).toBe("EXPERIMENTAL");
    for (const phrase of [
      "fark (delta)",
      "tam kopya",
      "50 adım",
      "yeniden başlatmalar arasında",
      "64 MiB",
      "256 MiB",
      "64 belge",
      "dışarıdan değiştirilirse",
      "şifreli PDF'ler kalıcı olarak saklanmaz",
    ]) {
      expect(undoRedo.warning).toContain(phrase);
    }
    expect(undoRedo.warning).not.toContain("uygulama kapanınca silinir");
  });

  it("runs blank page insert and direct merge as experimental", () => {
    const blank = getFeaturePresentation("page_insert_blank", productionMac);
    expect(blank.status).toBe("experimental");
    expect(blank.feature.enabled).toBe(true);
    expect(blank.runnable).toBe(true);
    expect(blank.visible).toBe(true);
    expect(blank.badge).toBe("EXPERIMENTAL");
    expect(blank.warning).toContain("geri alınabilir");
    expect(blank.warning).toContain("imzadan sonra");

    const merge = getFeaturePresentation("page_merge_direct", productionMac);
    expect(merge.status).toBe("experimental");
    expect(merge.feature.enabled).toBe(true);
    expect(merge.runnable).toBe(true);
    expect(merge.badge).toBe("EXPERIMENTAL");
    expect(merge.warning).toContain("kaydedilmemiş hali");
    expect(merge.warning).toContain("otomatik açılır");
    expect(merge.warning).toContain("Kullanıcı parolasıyla şifreli ek PDF'ler açılamaz");
    expect(merge.warning).toContain("şifresiz");
    expect(isFeatureRunnable("page_merge_direct", developmentMac)).toBe(true);
  });

  it("ships G4 signature settings and G5 LTV as experimental with honest offline/TSA caveats", () => {
    const settings = getFeature("signature_settings");
    expect(settings).toMatchObject({ status: "experimental", enabled: true });
    expect(settings.warning).toContain("kullanıcı ayarlarından");
    expect(settings.warning).toContain("çevrimdışı");
    expect(isFeatureRunnable("signature_settings", productionMac)).toBe(true);
    expect(isFeatureRunnable("signature_settings", developmentMac)).toBe(true);

    const ltv = getFeature("ltv");
    expect(ltv).toMatchObject({ status: "experimental", enabled: true });
    expect(ltv.warning).toContain("TSA");
    expect(ltv.warning).toContain("sessizce alt seviyeye düşülmez");
    expect(isFeatureRunnable("ltv", productionMac)).toBe(true);
    expect(isFeatureRunnable("ltv", developmentMac)).toBe(true);
  });

  it("ships PAdES signing as experimental without overclaiming trust (Prompt 11 G3/G5)", () => {
    const feature = getFeature("pades_signing");
    expect(feature.status).toBe("experimental");
    expect(feature.enabled).toBe(true);
    for (const phrase of ["PAdES", "B-B", "B-T/B-LT/B-LTA", "bağımsız olarak doğrulanır", "güvenilirliği", "PKCS#12"]) {
      expect(feature.warning).toContain(phrase);
    }
    expect(feature.warning).not.toMatch(/güvenilir imza|zaman damgalı imza/);
    expect(isFeatureRunnable("pades_signing", productionMac)).toBe(true);
    expect(isFeatureRunnable("pades_signing", developmentMac)).toBe(true);
  });

  it("ships Keychain signing as experimental on macOS only, without trust claims (Prompt 11 G3b/G5)", () => {
    const feature = getFeature("pades_signing_keychain");
    expect(feature).toMatchObject({ status: "experimental", enabled: true, platform: ["macos"] });
    for (const phrase of ["Anahtar Zinciri", "çıkmaz", "sistemin", "B-T/B-LT/B-LTA", "güvenilirliği"]) {
      expect(feature.warning).toContain(phrase);
    }
    expect(isFeatureRunnable("pades_signing_keychain", productionMac)).toBe(true);
    expect(isFeatureRunnable("pades_signing_keychain", { build: "production", platform: "windows" })).toBe(false);
    expect(isFeatureRunnable("pades_signing_keychain", { build: "production", platform: "linux" })).toBe(false);
  });

  it("runs signature verification as experimental with distinct G2/G4/G5 dimensions", () => {
    const feature = getFeature("signature_verification");
    expect(feature.status).toBe("experimental");
    expect(feature.enabled).toBe(true);
    expect(feature.warning).toContain("ayrı ayrı");
    expect(feature.warning).toContain("çevrimdışı");
    expect(isFeatureRunnable("signature_verification", productionMac)).toBe(true);
    expect(isFeatureRunnable("signature_verification", developmentMac)).toBe(true);
  });

  it("evaluates enabled separately from runtime platform for disabled features", () => {
    // Platform matches, but the feature is disabled: not runnable.
    const disabled = getFeature("pdf_x_export");
    expect(disabled).toMatchObject({ status: "disabled", enabled: false });
    expect(disabled.platform).toContain("macos");
    expect(isFeatureRunnable(disabled.id, productionMac)).toBe(false);
  });

  it("ships Continuity Camera scan as an experimental macOS-only feature", () => {
    // Session-native scan + insert (continuity_scan.rs) ships as experimental, macOS only.
    const continuityCamera = getFeature("macos_continuity_camera");
    expect(continuityCamera.enabled).toBe(true);
    expect(continuityCamera.status).toBe("experimental");
    expect(continuityCamera.platform).toEqual(["macos"]);
    expect(isFeatureRunnable(continuityCamera.id, productionMac)).toBe(true);
    expect(isFeatureRunnable(continuityCamera.id, { build: "production", platform: "windows" })).toBe(false);
    expect(isFeatureRunnable(continuityCamera.id, { build: "production", platform: "linux" })).toBe(false);
    for (const requirement of ["Apple hesabı", "Wi-Fi", "Bluetooth", "geri alınabilir"]) {
      expect(continuityCamera.warning).toContain(requirement);
    }
  });

  it("shows and runs a macOS feature only on macOS", () => {
    expect(isFeatureVisible("macos_share", productionMac)).toBe(true);
    expect(isFeatureRunnable("macos_share", productionMac)).toBe(true);

    for (const platform of ["windows", "linux", "unknown"]) {
      const context = { build: "development", platform };
      expect(isFeatureVisible("macos_share", context)).toBe(false);
      expect(isFeatureRunnable("macos_share", context)).toBe(false);
    }
  });

  it("ships text_to_speech as experimental on macOS, Windows, and Linux with honest engine caveats", () => {
    const tts = getFeature("text_to_speech");
    expect(tts).toMatchObject({
      status: "experimental",
      enabled: true,
      platform: ["macos", "windows", "linux"],
    });
    for (const phrase of ["say", "System.Speech", "espeak-ng", "espeak", "sisteme bağlıdır"]) {
      expect(tts.warning).toContain(phrase);
    }
    for (const platform of ["macos", "windows", "linux"]) {
      for (const build of ["production", "development"]) {
        const presentation = getFeaturePresentation("text_to_speech", { build, platform });
        expect(presentation.visible).toBe(true);
        expect(presentation.runnable).toBe(true);
        expect(presentation.badge).toBe("EXPERIMENTAL");
      }
    }
    expect(isFeatureVisible("text_to_speech", { build: "production", platform: "unknown" })).toBe(false);
    expect(isFeatureRunnable("text_to_speech", { build: "production", platform: "unknown" })).toBe(false);
  });

  it("still shows a platform-compatible mock disabled in development", () => {
    const presentation = getFeatureRecordPresentation(syntheticMock, developmentMac);
    expect(presentation.visible).toBe(true);
    expect(presentation.runnable).toBe(false);
    expect(presentation.badge).toBe("MOCK");
  });

  it("fails closed on unknown feature ids", () => {
    expect(isFeatureVisible("missing_feature", developmentMac)).toBe(false);
    expect(getFeaturePresentation("missing_feature", developmentMac).runnable).toBe(false);
  });

  it("allows a normal enabled experimental feature on a supported platform", () => {
    const presentation = getFeaturePresentation("pdf_viewer", productionMac);
    expect(presentation.visible).toBe(true);
    expect(presentation.runnable).toBe(true);
    expect(presentation.badge).toBe("EXPERIMENTAL");
    expect(presentation.warning).not.toBe("");
  });

  it("keeps Command Palette experimental and runnable", () => {
    const presentation = getFeaturePresentation("command_palette", productionMac);
    expect(presentation.status).toBe("experimental");
    expect(presentation.badge).toBe("EXPERIMENTAL");
    expect(presentation.visible).toBe(true);
    expect(presentation.runnable).toBe(true);
  });

  it("enforces exact metadata and runtime policy for redaction and sensitive data features", () => {
    const sensitiveScan = getFeature("sensitive_data_scan");
    expect(sensitiveScan.status).toBe("experimental");
    expect(sensitiveScan.enabled).toBe(true);
    expect(isFeatureRunnable("sensitive_data_scan", productionMac)).toBe(true);
    expect(isFeatureRunnable("sensitive_data_scan", developmentMac)).toBe(true);

    // Activated as experimental after macOS arm64, Linux x86_64 and Windows
    // x86_64 runtime certification (docs/engineering/secure-redaction.md §18).
    const redaction = getFeature("redaction");
    expect(redaction.status).toBe("experimental");
    expect(redaction.enabled).toBe(true);
    expect(redaction.platform).toEqual(["macos", "windows", "linux"]);
    expect(isFeatureRunnable("redaction", productionMac)).toBe(true);
    expect(isFeatureRunnable("redaction", developmentMac)).toBe(true);
    expect(isFeatureRunnable("redaction", { build: "production", platform: "unknown" })).toBe(false);
    for (const loss of ["resme", "metin seçimi", "arama", "erişilebilirlik", "form", "vektör", "eksiksiz değildir"]) {
      expect(redaction.warning).toContain(loss);
    }

    // Activated as experimental after macOS arm64, Linux x86_64 and Windows x86_64
    // runtime certification (pdf-sanitization-threat-model.md §26.5).
    const sanitization = getFeature("sanitization");
    expect(sanitization.status).toBe("experimental");
    expect(sanitization.enabled).toBe(true);
    expect(sanitization.platform).toEqual(["macos", "windows", "linux"]);
    expect(isFeatureRunnable("sanitization", productionMac)).toBe(true);
    expect(isFeatureRunnable("sanitization", developmentMac)).toBe(true);
    expect(isFeatureRunnable("sanitization", { build: "production", platform: "unknown" })).toBe(false);
    for (const limit of ["yalnız desteklenen", "XFA", "RichMedia", "optional content", "şifreli", "tam yeniden yazım", "imzaları geçersiz"]) {
      expect(sanitization.warning).toContain(limit);
    }
    for (const overclaim of [/güvenli/i, /tamamen temiz/i, /tehdit yok/i]) {
      expect(sanitization.warning).not.toMatch(overclaim);
    }
  });
});

describe("build-profile gated features", () => {
  it("runs plugin_system only in development builds and hides it in production", () => {
    const plugin = getFeature("plugin_system");
    expect(plugin.status).toBe("experimental");
    expect(plugin.enabled).toBe(true);
    expect(plugin.buildProfiles).toEqual(["development"]);

    expect(isFeatureRunnable("plugin_system", developmentMac)).toBe(true);
    expect(isFeatureVisible("plugin_system", developmentMac)).toBe(true);

    expect(isFeatureRunnable("plugin_system", productionMac)).toBe(false);
    expect(isFeatureVisible("plugin_system", productionMac)).toBe(false);
    const production = getFeaturePresentation("plugin_system", productionMac);
    expect(production.runnable).toBe(false);
    expect(production.reason).toMatch(/yalnız geliştirme derlemesinde/);
  });

  it("states the real plugin boundary in the warning", () => {
    const { warning } = getFeature("plugin_system");
    expect(warning).toMatch(/geliştirme derlemesinde/);
    expect(warning).toMatch(/belgeye/);
    expect(warning).toMatch(/plugin:log/);
    expect(warning).toMatch(/ui:notification/);
    expect(warning).not.toMatch(/tam olarak uygulanmamıştır/);
  });

  it("leaves features without buildProfiles independent of the build", () => {
    const record = {
      id: "always",
      label: "Always",
      status: "experimental",
      enabled: true,
      warning: "",
      platform: ["macos"],
      documentation: "docs/x.md",
    };
    expect(isFeatureRecordRunnable(record, productionMac)).toBe(true);
    expect(isFeatureRecordRunnable(record, developmentMac)).toBe(true);
    expect(isFeatureRecordRunnable({ ...record, buildProfiles: ["development"] }, productionMac)).toBe(false);
  });
});
