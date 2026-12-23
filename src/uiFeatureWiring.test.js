import { readFileSync, readdirSync } from "node:fs";
import { resolve, join } from "node:path";
import { describe, expect, it } from "vitest";

function readSource(relativePath) {
  return readFileSync(resolve(process.cwd(), relativePath), "utf8");
}

function getProdFrontendFiles(dirPath) {
  const results = [];
  const fullDirPath = resolve(process.cwd(), dirPath);
  const entries = readdirSync(fullDirPath, { withFileTypes: true });
  for (const entry of entries) {
    const fullPath = join(fullDirPath, entry.name);
    if (entry.isDirectory()) {
      if (["fixtures", "mocks", "__mocks__", "backend"].includes(entry.name)) continue;
      results.push(...getProdFrontendFiles(fullPath));
    } else if (entry.isFile()) {
      if (
        entry.name.endsWith(".test.js") ||
        entry.name.endsWith(".spec.js") ||
        entry.name === "actions.js" ||
        entry.name === "contracts.js"
      ) {
        continue;
      }
      if (entry.name.endsWith(".svelte") || entry.name.endsWith(".js")) {
        results.push(fullPath);
      }
    }
  }
  return results;
}

describe("UI feature wiring source contracts", () => {
  const appSource = readSource("src/App.svelte");
  const keyboardControllerSource = readSource("src/services/app/keyboardController.js");
  const viewerShellSource = readSource("src/components/ViewerShell.svelte");
  const toolbarNavigationSource = readSource("src/components/ToolbarNavigation.svelte");
  const markupToolbarSource = readSource("src/components/MarkupToolbar.svelte");
  const appToolbarSource = readSource("src/components/AppToolbar.svelte");
  const toolbarMenuSource = readSource("src/services/app/toolbarMenu.js");
  const documentExportControllerSource = readSource("src/services/app/documentExportController.js");
  const commandPaletteSource = readSource("src/components/CommandPalette.svelte");
  const pdfPageSource = readSource("src/components/PdfPage.svelte");
  const featureRuntimeSource = readSource("src/services/app/featureRuntime.js");
  const applicationRuntimeSource = readSource("src/services/app/applicationRuntime.js");
  const commandRouterSource = readSource("src/services/app/commandActionRouter.js");
  const appModalHostSource = readSource("src/components/AppModalHost.svelte");

  it("guards keyboard shortcuts and command selection before state changes", () => {
    expect(applicationRuntimeSource).toContain('featureRuntime.runUiAction("command_palette"');
    expect(applicationRuntimeSource).toContain('featureRuntime.runUiAction("search"');
    expect(applicationRuntimeSource).toContain("const keyboardController = createKeyboard({");
    expect(keyboardControllerSource).toContain('key === "s"');
    expect(keyboardControllerSource).toContain("event.shiftKey ? saveAs() : save()");
    expect(featureRuntimeSource).toContain("createCommandActionRouter({");
    expect(commandRouterSource).toContain("const command = getCommand(commandId)");
    expect(commandRouterSource).toContain("await guard(command.featureId");
    expect(commandPaletteSource).toContain("await selectCommand(command, featureContext");
    expect(commandPaletteSource).toContain("disabled={!cmd.presentation.runnable}");
  });

  it("gates annotation save controls separately from runnable annotation CRUD", () => {
    expect(appSource).toContain("createFeatureRuntime");
    expect(appSource).not.toContain("createDocumentExportController");
    // The annotation burn-in export was removed with its unregistered backend command.
    expect(documentExportControllerSource).not.toContain("annotation_burn_export");
    expect(documentExportControllerSource).not.toContain(".svg");
    expect(documentExportControllerSource).not.toContain("Vektörel SVG");
    expect(appSource).toContain("<AppToolbar");
    expect(appSource).toContain("<MarkupToolbar");
    expect(appToolbarSource).toContain("{#if annotationVisible && isDirty}");
    expect(markupToolbarSource).toContain('featureUi("annotation")');
    expect(markupToolbarSource).toContain("badgeLabel(annotationState.badge)");
    expect(appToolbarSource).not.toContain("annotation_burn_export");
    expect(markupToolbarSource).not.toContain("annotation_burn_export");
    expect(appSource).toContain("onSave={documentRuntime.save}");
    expect(appToolbarSource).toContain("onclick={onSave}");
  });

  it("maps stop-speak to a dedicated stop-only handler without fire-and-forget", () => {
    expect(featureRuntimeSource).toContain('"stop-speak": tts.stopSpeaking');
    expect(appSource).toContain("onStopSpeaking={featureRuntime.stopSpeaking}");
    expect(featureRuntimeSource).not.toContain('"stop-speak": tts.speakCurrentPage');
    expect(featureRuntimeSource).not.toContain('"toggle-split-view"');
  });

  it("keeps the basic viewer and zoom controls mounted independently of feature gates", () => {
    expect(appSource).toContain("<ViewerShell");
    expect(viewerShellSource).toContain("<PdfPage");
    expect(appToolbarSource).toContain("<ToolbarNavigation");
    expect(toolbarNavigationSource).not.toContain("featureUi");
    expect(toolbarNavigationSource).toContain("onclick={onZoomOut}");
    expect(toolbarNavigationSource).toContain("onclick={onResetZoom}");
    expect(toolbarNavigationSource).toContain("onclick={onZoomIn}");
    expect(pdfPageSource).toContain("<canvas");
  });

  it("gates nested mock and disabled modal mounts and their action handlers", () => {
    for (const source of [appToolbarSource, toolbarMenuSource]) {
      expect(source).not.toContain("pdf_x_export");
    }
    expect(appToolbarSource).not.toContain("signature_settings");
    // Prompt 11 G3/G4/G5: signing and signature settings are reached only through feature gates and guarded actions.
    expect(appToolbarSource).not.toContain("pades_signing");
    expect(toolbarMenuSource).toContain('feature("pades_signing", "Belgeyi imzala…"');
    expect(toolbarMenuSource).toContain('feature("signature_settings", "İmza ayarları (TSA ve güven deposu)…"');
    const presentationHostSource = readSource("src/components/AppPresentationHost.svelte");
    expect(presentationHostSource).toContain('ui.isModalOpen("pades_signing") && documentSession.activeSessionId && featureUi("pades_signing").runnable');
    expect(presentationHostSource).toContain('ui.isModalOpen("signature_settings") && featureUi("signature_settings").runnable');
    const signingDialogSource = readSource("src/components/SigningDialog.svelte");
    expect(signingDialogSource).toContain("inspectSigningIdentityAction");
    expect(signingDialogSource).toContain("startPadesSigningAction");
    expect(signingDialogSource).not.toContain("callBackend");
    const signatureSettingsSource = readSource("src/components/SignatureSettingsModal.svelte");
    expect(signatureSettingsSource).toContain("getSignatureSettingsAction");
    expect(signatureSettingsSource).toContain("saveSignatureSettingsAction");
    expect(signatureSettingsSource).toContain("importTrustAnchorFileAction");
    expect(signatureSettingsSource).not.toContain("callBackend");
    // G3b: the Keychain source is offered only behind its own (macOS) gate.
    expect(presentationHostSource).toContain('keychainAvailable={featureUi("pades_signing_keychain").runnable}');
    expect(signingDialogSource).toContain("listKeychainIdentitiesAction");
    expect(signingDialogSource).toContain("startPadesKeychainSigningAction");
    // Prompt 11 G2: the verification panel is reached only through its feature gate.
    expect(toolbarMenuSource).toContain('feature("signature_verification", "İmzaları incele"');
    expect(appToolbarSource).toContain('visible={featureUi("signature_verification").visible}');

    expect(appModalHostSource).not.toContain("SignaturePanel");
    expect(appModalHostSource).not.toContain("SignatureWizardModal");
    expect(appModalHostSource).not.toContain("SignatureSettingsModal");

    expect(appModalHostSource).not.toContain("PdfXWizard");
    const sanitizationPanel = readSource("src/components/SanitizationPanel.svelte");
    expect(appModalHostSource).toContain('runnable={featureUi("sanitization").runnable}');
    expect(sanitizationPanel).toContain("disabled={!runnable");
    expect(sanitizationPanel).not.toContain("callBackend");
  });

  it("wires blank page insert through the page_insert_blank presentation and guard", () => {
    const pageOrganizerSource = readSource("src/components/PageOrganizer.svelte");
    const pdfStateSource = readSource("src/pdfState.js");
    expect(pageOrganizerSource).toContain('getFeaturePresentation("page_insert_blank", getRuntimeFeatureContext())');
    expect(pageOrganizerSource.match(/\{#if blankPagePresentation\.runnable/g)).toHaveLength(2);
    expect(pageOrganizerSource).toContain("pageMappingAfterImport(atIndex, 1, 0)");
    expect(pdfStateSource).toMatch(/guardFeatureAction\(\s*"page_insert_blank"/);
    expect(featureRuntimeSource).toContain('"insert-blank-page-after-current": insertBlankPageAfterCurrent');
  });

  it("wires form reset, flatten, and FormStatusBanner through form_editing gates", () => {
    const pdfStateSource = readSource("src/pdfState.js");
    expect(featureRuntimeSource).toContain('"reset-form-fields": formController.resetForm');
    expect(featureRuntimeSource).toContain('"flatten-form-fields": formController.flattenForm');
    expect(toolbarMenuSource).toContain('feature("form_editing", "Formu sıfırla…"');
    expect(toolbarMenuSource).toContain('feature("form_editing", "Formu düzleştir…"');
    expect(appSource).toContain("<FormStatusBanner");
    expect(appSource).toContain('featureRuntime.featureUi("form_editing").runnable');
    expect(pdfStateSource).toContain("ensureSignedFormResetAccepted");
    expect(pdfStateSource).toContain("ensureSignedFormFlattenAccepted");
  });

  it("does not mount disabled page overlays from stale local UI state", () => {
    expect(pdfPageSource).toContain(
      "{#if formAuthoringPresentation.runnable && isFormTool(activeTool)}",
    );
    expect(pdfPageSource).toContain("{:else if formPresentation.runnable}");
    expect(pdfPageSource).toContain("{#if annotationPresentation.runnable}");
    expect(pdfPageSource).not.toContain("redactionMaskPresentation");
  });

  it("enforces clean symbol invariant across production frontend source files", () => {
    const forbiddenSymbols = [
      "RedactionToolbar",
      "AutoRedactSidebar",
      "_redacted.pdf",
      "redactionMode",
      "redactionRects",
      "pageRedactionRects",
      "addRedaction",
      "onApplyRedactions",
      "onAddRedaction",
      "auto-redact",
      "autoRedact",
      "Otomatik Tarama",
      "karartma alanı",
      "applyRedactionsAction",
      "applyRedactions",
      "redaction-layer",
      "redaction-mark",
      "current-redaction",
    ];

    const prodFrontendFiles = [
      resolve(process.cwd(), "src/App.svelte"),
      ...getProdFrontendFiles("src/components"),
      ...getProdFrontendFiles("src/services/app"),
      ...getProdFrontendFiles("src/stores"),
    ];

    expect(prodFrontendFiles.length).toBeGreaterThan(10);

    for (const filePath of prodFrontendFiles) {
      const source = readFileSync(filePath, "utf8");
      for (const symbol of forbiddenSymbols) {
        expect(source, `${filePath} should not contain '${symbol}'`).not.toContain(symbol);
      }
    }
  });
});
