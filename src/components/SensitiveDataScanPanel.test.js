import { describe, expect, it, vi, beforeEach } from "vitest";
import { render, fireEvent } from "@testing-library/svelte";
import { tick } from "svelte";
import SensitiveDataScanPanel from "./SensitiveDataScanPanel.svelte";
import { createSensitiveDataScanState } from "../stores/sensitiveDataScanState.svelte.js";

describe("SensitiveDataScanPanel", () => {
  let state;
  let onScanMock;

  const validGeom = {
    coordinateSpace: "pdf_user_space",
    unit: "pdf_point",
    origin: "bottom_left",
    mediaBox: { left: 0, bottom: 0, width: 400, height: 600 },
    cropBox: null,
    effectiveBox: { left: 0, bottom: 0, width: 400, height: 600 },
    intrinsicRotation: 0,
  };

  beforeEach(() => {
    state = createSensitiveDataScanState();
    onScanMock = vi.fn();
  });

  it("renders the 4 warning bullet points without the obsolete redaction-unavailable notice", () => {
    const { getByText, queryByText } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock },
    });

    expect(getByText("• Tarama text extraction ve seçili pattern’lerle sınırlıdır.")).toBeTruthy();
    expect(getByText("• OCR yapılmamış görsel metni bulmayabilir.")).toBeTruthy();
    expect(getByText("• Sonuçlar eksik veya hatalı olabilir.")).toBeTruthy();
    expect(getByText("• Sonuçlar PDF’den içerik kaldırmaz.")).toBeTruthy();
    expect(queryByText("• Güvenli redaksiyon bu sürümde kullanılamaz.")).toBeNull();
  });

  it("calls onScan callback when 'Belgeyi Tara' button is clicked", async () => {
    const { getByText } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock },
    });

    const scanBtn = getByText("Belgeyi Tara");
    await fireEvent.click(scanBtn);

    expect(onScanMock).toHaveBeenCalled();
  });

  it("offers built-in Rust matchers including TC Kimlik and IBAN checksum patterns", async () => {
    const { getByText } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock },
    });

    await fireEvent.click(getByText("Belgeyi Tara"));

    const patterns = onScanMock.mock.calls[0][0];
    expect(
      patterns.map(({ label, builtin, regex, active }) => [
        label,
        builtin ?? null,
        regex ?? null,
        active,
      ]),
    ).toEqual([
      ["TC Kimlik Numarası", "tc-kimlik", null, true],
      ["Kredi Kartı", "credit-card", null, true],
      ["E-Posta", "email", null, true],
      ["IBAN", "iban", null, true],
      ["Telefon Numarası", "phone", null, true],
      ["Tarih", "date", null, false],
      ["ABD Sosyal Güvenlik Numarası (SSN)", "ssn", null, false],
    ]);
  });

  it("renders resolved and unresolved schema v2 report items and handles navigation", async () => {
    const onNavigate = vi.fn();
    const { findByText, getAllByText, getByText } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock, onNavigate },
    });

    state.beginScan(["TC Kimlik Numarası", "E-Posta"]);
    state.completeScan({
      schemaVersion: 2,
      truncated: false,
      warnings: [],
      items: [
        {
          pageIndex: 2,
          patternIndex: 0,
          textPreview: "12345678901",
          geometryStatus: "resolved",
          pageGeometry: validGeom,
          sourceRectsPdfPoints: [{ x: 10, y: 20, width: 50, height: 10 }],
          warnings: [],
        },
        {
          pageIndex: 4,
          patternIndex: 1,
          textPreview: "test@domain.com",
          geometryStatus: "unresolved",
          pageGeometry: null,
          sourceRectsPdfPoints: [],
          warnings: [{ code: "UNRESOLVED", message: "Geometri yok" }],
        },
      ],
    }, {});
    await tick();

    const item1 = await findByText("12345678901");
    expect(item1).toBeTruthy();

    await fireEvent.click(item1);
    expect(onNavigate).toHaveBeenCalledWith(2);

    expect(getAllByText(/TC Kimlik Numarası/i).length).toBeGreaterThanOrEqual(1);
    expect(getAllByText(/E-Posta/i).length).toBeGreaterThanOrEqual(1);
  });

  it("captured pattern labels in report UI do NOT change if checkboxes are toggled after scan", async () => {
    const { getAllByText, getAllByRole } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock },
    });

    state.beginScan(["TC Kimlik Numarası"]);
    state.completeScan({
      schemaVersion: 2,
      truncated: false,
      warnings: [],
      items: [
        {
          pageIndex: 0,
          patternIndex: 0,
          textPreview: "12345678901",
          geometryStatus: "resolved",
          pageGeometry: validGeom,
          sourceRectsPdfPoints: [{ x: 10, y: 20, width: 50, height: 10 }],
          warnings: [],
        },
      ],
    }, {});
    await tick();

    const initialCount = getAllByText(/TC Kimlik Numarası/i).length;
    expect(initialCount).toBe(2);

    // Toggle checkboxes
    const checkboxes = getAllByRole("checkbox");
    await fireEvent.click(checkboxes[0]);
    await tick();

    // Captured pattern label for patternIndex 0 still evaluates to "TC Kimlik Numarası" because state captured it
    expect(getAllByText(/TC Kimlik Numarası/i).length).toBe(initialCount);
  });

  it("does not render bulk redaction buttons or apply callsite", () => {
    const { queryByText } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock },
    });

    expect(queryByText("Tümünü redaksiyona ekle")).toBeNull();
    expect(queryByText("Redaksiyonu Uygula")).toBeNull();
  });

  it("offers explicit candidate promotion only for resolved geometry when gated runnable", async () => {
    const onPromote = vi.fn();
    const { getByText, queryAllByText } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock, canPromote: true, onPromote },
    });
    const resolved = {
      pageIndex: 3, patternIndex: 0, textPreview: "resolved", geometryStatus: "resolved",
      pageGeometry: validGeom, sourceRectsPdfPoints: [{ x: 10, y: 20, width: 50, height: 10 }], warnings: [],
    };
    state.beginScan(["TC"]);
    state.completeScan({
      schemaVersion: 2, truncated: false, warnings: [],
      items: [resolved, { pageIndex: 4, patternIndex: 0, textPreview: "unresolved", geometryStatus: "unresolved", pageGeometry: null, sourceRectsPdfPoints: [], warnings: [] }],
    }, {});
    await tick();
    expect(queryAllByText("Redaksiyon adayı olarak ekle")).toHaveLength(1);
    await fireEvent.click(getByText("Redaksiyon adayı olarak ekle"));
    expect(onPromote).toHaveBeenCalledWith(resolved);
  });

  it("M18: catches promote rejections and renders an inline error banner", async () => {
    const onPromote = vi.fn().mockRejectedValueOnce(new Error("Panel açılamadı"));
    const { getByText, findByRole } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock, canPromote: true, onPromote },
    });
    const resolved = {
      pageIndex: 1, patternIndex: 0, textPreview: "12345678901", geometryStatus: "resolved",
      pageGeometry: validGeom, sourceRectsPdfPoints: [{ x: 10, y: 20, width: 50, height: 10 }], warnings: [],
    };
    state.beginScan(["TC"]);
    state.completeScan({ schemaVersion: 2, truncated: false, warnings: [], items: [resolved] }, {});
    await tick();

    await fireEvent.click(getByText("Redaksiyon adayı olarak ekle"));
    const alert = await findByRole("alert");
    expect(alert.textContent).toContain("Panel açılamadı");
  });

  it("avoids nested interactive buttons and prevents default scrolling on Space key navigation", async () => {
    const onNavigate = vi.fn();
    const onPromote = vi.fn();
    const { container, getByText } = render(SensitiveDataScanPanel, {
      props: { scanState: state, onScan: onScanMock, onNavigate, canPromote: true, onPromote },
    });
    const resolved = {
      pageIndex: 2, patternIndex: 0, textPreview: "12345678901", geometryStatus: "resolved",
      pageGeometry: validGeom, sourceRectsPdfPoints: [{ x: 10, y: 20, width: 50, height: 10 }], warnings: [],
    };
    state.beginScan(["TC"]);
    state.completeScan({ schemaVersion: 2, truncated: false, warnings: [], items: [resolved] }, {});
    await tick();

    expect(container.querySelector('[role="button"] button')).toBeNull();
    expect(container.querySelector("button button")).toBeNull();

    const trigger = getByText("12345678901").closest("button");
    expect(trigger).toBeTruthy();
    const spaceEvent = new KeyboardEvent("keydown", { key: " ", cancelable: true, bubbles: true });
    trigger.dispatchEvent(spaceEvent);
    expect(spaceEvent.defaultPrevented).toBe(true);
    expect(onNavigate).toHaveBeenCalledWith(2);

    onNavigate.mockClear();
    await fireEvent.click(getByText("Redaksiyon adayı olarak ekle"));
    expect(onPromote).toHaveBeenCalledWith(resolved);
    expect(onNavigate).not.toHaveBeenCalled();
  });
});
