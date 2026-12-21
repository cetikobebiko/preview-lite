import { describe, expect, it } from "vitest";
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { resolve } from "node:path";
import { CONTRACTS } from "./services/backend/contracts.js";
import * as actions from "./services/actions.js";
import {
  getFeature,
  isFeatureRunnable,
} from "./featureRegistry.js";
import { createUiState } from "./stores/uiState.svelte.js";

const sourceRoot = resolve(import.meta.dirname);
const productionMac = { build: "production", platform: "macos" };
const developmentMac = { build: "development", platform: "macos" };

function getAllSourceFiles(dir, fileList = []) {
  const entries = readdirSync(dir);
  for (const entry of entries) {
    const fullPath = resolve(dir, entry);
    if (entry === "node_modules" || entry === "dist" || entry === ".git") {
      continue;
    }
    const stat = statSync(fullPath);
    if (stat.isDirectory()) {
      getAllSourceFiles(fullPath, fileList);
    } else if (
      (entry.endsWith(".js") || entry.endsWith(".svelte")) &&
      !entry.endsWith(".test.js")
    ) {
      fileList.push(fullPath);
    }
  }
  return fileList;
}

describe("Signature Surface Invariants (G1-G5)", () => {
  it("ensures legacy mock signature command contracts stay absent from contracts.js", () => {
    const forbiddenContracts = [
      "listSystemCertificates",
      "signPdfPades",
      "verifyPdfSignatures",
      "enableLtv",
    ];
    for (const key of forbiddenContracts) {
      expect(CONTRACTS).not.toHaveProperty(key);
    }
    const contractsSource = readFileSync(
      resolve(sourceRoot, "services/backend/contracts.js"),
      "utf8",
    );
    for (const cmd of [
      "list_system_certificates",
      "sign_pdf_pades",
      "verify_pdf_signatures",
      "enable_ltv",
    ]) {
      expect(contractsSource).not.toContain(`"${cmd}"`);
    }
  });

  it("exposes only the typed G2/G4/G5 signature contracts in signatures.js", () => {
    const wrapper = readFileSync(resolve(sourceRoot, "services/backend/signatures.js"), "utf8");
    expect(wrapper).toContain('callBackend("inspectSessionSignatures"');
    expect(wrapper).toContain('callBackend("getSignatureSettings"');
    expect(wrapper).toContain('callBackend("saveSignatureSettings"');
    expect(wrapper).toContain('callBackend("importTrustAnchorFile"');
    expect(wrapper).toContain('callBackend("enableSessionPadesLtv"');
    for (const forbidden of ["signPdfPades", "verifyPdfSignatures", "enableLtv", "listSystemCertificates"]) {
      expect(wrapper).not.toContain(forbidden);
    }
    expect(CONTRACTS.inspectSessionSignatures.command).toBe("inspect_session_signatures");
    expect(CONTRACTS.getSignatureSettings.command).toBe("get_signature_settings");
    expect(CONTRACTS.saveSignatureSettings.command).toBe("save_signature_settings");
    expect(CONTRACTS.importTrustAnchorFile.command).toBe("import_trust_anchor_file");
    expect(CONTRACTS.enableSessionPadesLtv.command).toBe("enable_session_pades_ltv");
  });

  it("ensures legacy mock signature actions are not exported from actions.js", () => {
    const forbiddenActions = [
      "listSystemCertificatesAction",
      "signPdfPadesAction",
      "verifyPdfSignaturesAction",
      "enableLtvAction",
    ];
    for (const action of forbiddenActions) {
      expect(actions).not.toHaveProperty(action);
    }
  });

  it("keeps deleted G1 mock signature components absent and enforces Svelte 5 Runes on real G4/G5 modal", () => {
    const deletedFiles = [
      "components/SignatureWizardModal.svelte",
      "components/SignaturePanel.svelte",
      "components/SignaturePanel.test.js",
    ];
    for (const file of deletedFiles) {
      expect(existsSync(resolve(sourceRoot, file))).toBe(false);
    }
    for (const activeFile of [
      "components/SignatureSettingsModal.svelte",
      "components/SignatureVerificationPanel.svelte",
      "components/SigningDialog.svelte",
    ]) {
      const source = readFileSync(resolve(sourceRoot, activeFile), "utf8");
      expect(source, `${activeFile} must not use legacy export let`).not.toMatch(/\bexport\s+let\b/);
      expect(source, `${activeFile} must not use legacy $: reactivity`).not.toMatch(/^\s*\$:/m);
    }
  });

  it("gates signature modals in AppPresentationHost and toolbarMenu without legacy mock mounts", () => {
    const appModalHost = readFileSync(
      resolve(sourceRoot, "components/AppModalHost.svelte"),
      "utf8",
    );
    expect(appModalHost).not.toContain("SignaturePanel");
    expect(appModalHost).not.toContain("SignatureWizardModal");
    expect(appModalHost).not.toContain("signature_wizard");
    expect(appModalHost).not.toContain("signature_verification");
    expect(appModalHost).not.toContain("pades_signing");

    const presentationHost = readFileSync(
      resolve(sourceRoot, "components/AppPresentationHost.svelte"),
      "utf8",
    );
    expect(presentationHost).toContain('ui.isModalOpen("signature_settings") && featureUi("signature_settings").runnable');
    expect(presentationHost).toContain("<SignatureSettingsModal");

    const toolbar = readFileSync(resolve(sourceRoot, "components/AppToolbar.svelte"), "utf8");
    expect(toolbar).not.toContain("signature_wizard");
    expect(toolbar).not.toContain("pades_signing");
    expect(toolbar).toContain("signature_verification");

    const menu = readFileSync(resolve(sourceRoot, "services/app/toolbarMenu.js"), "utf8");
    expect(menu).not.toContain("signature_wizard");
    expect(menu).toContain("signature_verification");
    expect(menu.match(/pades_signing/g)).toHaveLength(3);
    expect(menu).toContain('feature("pades_signing", "Belgeyi imzala…", () => ui.openModal("pades_signing")');
    expect(menu).toContain('feature("signature_settings", "İmza ayarları (TSA ve güven deposu)…", () => ui.openModal("signature_settings")');
  });

  it("ensures uiState does not contain legacy signature panel or modal properties", () => {
    const ui = createUiState();
    expect(ui.panels).not.toHaveProperty("signature");
    expect(ui).not.toHaveProperty("isSignaturePanelOpen");
    expect(ui).not.toHaveProperty("isSignatureWizardOpen");
    expect(ui).not.toHaveProperty("isSignatureSettingsOpen");
  });

  it("runs G2 verification, G3 signing, G4 signature settings and G5 LTV as experimental", () => {
    for (const id of ["signature_verification", "pades_signing", "signature_settings", "ltv"]) {
      const record = getFeature(id);
      expect(record).toBeDefined();
      expect(record.status).toBe("experimental");
      expect(record.enabled).toBe(true);
      expect(isFeatureRunnable(id, productionMac)).toBe(true);
      expect(isFeatureRunnable(id, developmentMac)).toBe(true);
    }
  });

  it("ensures production frontend source code contains no PIN, hardcoded TSA URLs, or mock root certificates", () => {
    const allSources = getAllSourceFiles(sourceRoot);
    const forbiddenPatterns = [
      /\btsaPassword\b/,
      /\btimestamp\.digicert\b/,
      /\bfreetsa\.org\b/,
      /\btimestamp\.sectigo\b/,
      /\btimestamp\.globalsign\b/,
      /DigiCert Assured ID Root CA/,
      /GlobalSign Root CA/,
      /_signed\.pdf/,
    ];

    for (const filePath of allSources) {
      // Exclude PasswordModal which is for PDF document authentication
      if (filePath.endsWith("PasswordModal.svelte")) {
        continue;
      }
      const content = readFileSync(filePath, "utf8");
      for (const pattern of forbiddenPatterns) {
        expect(
          content,
          `File ${filePath} should not contain pattern ${pattern}`,
        ).not.toMatch(pattern);
      }
    }
  });
});
