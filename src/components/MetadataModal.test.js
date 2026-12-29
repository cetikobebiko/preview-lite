import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/svelte";

const pdfStateMocks = vi.hoisted(() => ({
  updateDocumentMetadata: vi.fn(),
}));
const signatureGuardMocks = vi.hoisted(() => ({
  isSignatureLossDeclined: vi.fn(() => false),
}));

vi.mock("../pdfState.js", () => pdfStateMocks);
vi.mock("../services/signatureLossGuard.js", () => signatureGuardMocks);

import MetadataModal from "./MetadataModal.svelte";

const INITIAL_METADATA = {
  title: "Yıllık Rapor",
  author: "Ayşe Kaya",
  subject: "Finansal Özet",
  keywords: "rapor, 2026",
  creator: "LibreOffice Writer",
  producer: "Antigravity PDF",
};

const FIELD_LABELS = [
  ["title", "Belge Başlığı (Title)"],
  ["author", "Yazar (Author)"],
  ["subject", "Konu (Subject)"],
  ["keywords", "Anahtar Kelimeler (Keywords)"],
  ["creator", "Oluşturan Uygulama (Creator)"],
  ["producer", "PDF Üreticisi (Producer)"],
];

describe("MetadataModal", () => {
  const originalAnimate = Element.prototype.animate;

  beforeEach(() => {
    Element.prototype.animate = vi.fn(() => ({
      finished: Promise.resolve(),
      cancel: vi.fn(),
      onfinish: null,
    }));
    pdfStateMocks.updateDocumentMetadata.mockReset();
    signatureGuardMocks.isSignatureLossDeclined.mockReset();
    signatureGuardMocks.isSignatureLossDeclined.mockReturnValue(false);
  });

  afterEach(() => {
    cleanup();
    Element.prototype.animate = originalAnimate;
  });

  it("renders all 6 editable fields initialized from metadata and updated Turkish description", () => {
    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: INITIAL_METADATA,
        sessionId: "sess-1",
        contentGeneration: 3,
      },
    });

    expect(screen.getByText("PDF Meta Verileri")).toBeTruthy();
    expect(
      screen.getByText(
        "Başlık, yazar, konu, anahtar kelimeler, oluşturan ve üretici belgeye artımlı olarak yazılır; XMP paketi güncellenir veya eklenir.",
      ),
    ).toBeTruthy();

    for (const [key, label] of FIELD_LABELS) {
      const input = screen.getByLabelText(label);
      expect(input.value).toBe(INITIAL_METADATA[key]);
      expect(input.disabled).toBe(false);
      expect(input.readOnly).toBe(false);
    }

    expect(screen.getByRole("button", { name: "Kaydet" }).disabled).toBe(true);
  });

  it("tolerates missing producer defensively via empty string default", () => {
    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: {
          title: "Başlık",
          author: "Yazar",
          subject: "Konu",
          keywords: "Anahtar",
          creator: "Uygulama",
        },
        sessionId: "sess-1",
        contentGeneration: 1,
      },
    });

    expect(screen.getByLabelText("PDF Üreticisi (Producer)").value).toBe("");
    expect(screen.getByRole("button", { name: "Kaydet" }).disabled).toBe(true);
  });

  it("keeps Kaydet disabled until any field (including creator or producer) actually changes", async () => {
    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: INITIAL_METADATA,
        sessionId: "sess-1",
        contentGeneration: 3,
      },
    });

    const saveBtn = screen.getByRole("button", { name: "Kaydet" });
    const creatorInput = screen.getByLabelText("Oluşturan Uygulama (Creator)");
    const producerInput = screen.getByLabelText("PDF Üreticisi (Producer)");

    expect(saveBtn.disabled).toBe(true);

    // Whitespace-only padding around the original value does not count as changed.
    await fireEvent.input(creatorInput, { target: { value: "  LibreOffice Writer  " } });
    expect(saveBtn.disabled).toBe(true);

    // Changing creator enables save.
    await fireEvent.input(creatorInput, { target: { value: "Antigravity Studio" } });
    expect(saveBtn.disabled).toBe(false);

    // Reverting creator disables save again.
    await fireEvent.input(creatorInput, { target: { value: INITIAL_METADATA.creator } });
    expect(saveBtn.disabled).toBe(true);

    // Changing producer enables save.
    await fireEvent.input(producerInput, { target: { value: "PDFium 2.0" } });
    expect(saveBtn.disabled).toBe(false);
  });

  it("sends all 6 trimmed fields on save and calls onsaved and onclose", async () => {
    const snapshot = { id: "sess-1", contentGeneration: 4, stateRevision: 2, dirty: true };
    pdfStateMocks.updateDocumentMetadata.mockResolvedValueOnce(snapshot);
    const onsaved = vi.fn();
    const onclose = vi.fn();

    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: INITIAL_METADATA,
        sessionId: "sess-1",
        contentGeneration: 3,
        onsaved,
        onclose,
      },
    });

    await fireEvent.input(screen.getByLabelText("Belge Başlığı (Title)"), {
      target: { value: "  Yeni Rapor  " },
    });
    await fireEvent.input(screen.getByLabelText("Oluşturan Uygulama (Creator)"), {
      target: { value: "  Yeni Oluşturan  " },
    });
    await fireEvent.input(screen.getByLabelText("PDF Üreticisi (Producer)"), {
      target: { value: "  Yeni Üretici  " },
    });

    await fireEvent.click(screen.getByRole("button", { name: "Kaydet" }));

    const expectedEdit = {
      title: "Yeni Rapor",
      author: "Ayşe Kaya",
      subject: "Finansal Özet",
      keywords: "rapor, 2026",
      creator: "Yeni Oluşturan",
      producer: "Yeni Üretici",
    };

    await waitFor(() => expect(onclose).toHaveBeenCalledOnce());
    expect(pdfStateMocks.updateDocumentMetadata).toHaveBeenCalledWith("sess-1", 3, expectedEdit);
    expect(onsaved).toHaveBeenCalledWith(snapshot, expectedEdit);
  });

  it("sends empty strings when clearing creator and producer", async () => {
    const snapshot = { id: "sess-2", contentGeneration: 2, stateRevision: 2, dirty: true };
    pdfStateMocks.updateDocumentMetadata.mockResolvedValueOnce(snapshot);
    const onsaved = vi.fn();
    const onclose = vi.fn();

    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: INITIAL_METADATA,
        sessionId: "sess-2",
        contentGeneration: 1,
        onsaved,
        onclose,
      },
    });

    await fireEvent.input(screen.getByLabelText("Oluşturan Uygulama (Creator)"), {
      target: { value: "   " },
    });
    await fireEvent.input(screen.getByLabelText("PDF Üreticisi (Producer)"), {
      target: { value: "" },
    });

    await fireEvent.click(screen.getByRole("button", { name: "Kaydet" }));

    const expectedEdit = {
      title: "Yıllık Rapor",
      author: "Ayşe Kaya",
      subject: "Finansal Özet",
      keywords: "rapor, 2026",
      creator: "",
      producer: "",
    };

    await waitFor(() => expect(onclose).toHaveBeenCalledOnce());
    expect(pdfStateMocks.updateDocumentMetadata).toHaveBeenCalledWith("sess-2", 1, expectedEdit);
    expect(onsaved).toHaveBeenCalledWith(snapshot, expectedEdit);
  });

  it("shows read-only banner and disables all 6 inputs and save button when editable is false", () => {
    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: INITIAL_METADATA,
        sessionId: "sess-1",
        contentGeneration: 3,
        editable: false,
      },
    });

    expect(screen.getByText("Belge salt okunur açıldı; meta veri değiştirilemez.")).toBeTruthy();
    for (const [, label] of FIELD_LABELS) {
      expect(screen.getByLabelText(label).disabled).toBe(true);
    }
    expect(screen.getByRole("button", { name: "Kaydet" }).disabled).toBe(true);
  });

  it("displays an error alert when saving fails and keeps modal open", async () => {
    pdfStateMocks.updateDocumentMetadata.mockRejectedValueOnce(new Error("Şifreli belgede desteklenmez"));
    const onsaved = vi.fn();
    const onclose = vi.fn();

    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: INITIAL_METADATA,
        sessionId: "sess-1",
        contentGeneration: 3,
        onsaved,
        onclose,
      },
    });

    await fireEvent.input(screen.getByLabelText("PDF Üreticisi (Producer)"), {
      target: { value: "Değişmiş Üretici" },
    });
    await fireEvent.click(screen.getByRole("button", { name: "Kaydet" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toBe("Şifreli belgede desteklenmez");
    expect(onsaved).not.toHaveBeenCalled();
    expect(onclose).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Kaydet" }).disabled).toBe(false);
  });

  it("suppresses error alert when signature-loss confirmation is declined", async () => {
    const declinedError = new Error("SIGNATURE_LOSS_DECLINED");
    signatureGuardMocks.isSignatureLossDeclined.mockReturnValue(true);
    pdfStateMocks.updateDocumentMetadata.mockRejectedValueOnce(declinedError);
    const onsaved = vi.fn();
    const onclose = vi.fn();

    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: INITIAL_METADATA,
        sessionId: "sess-1",
        contentGeneration: 3,
        onsaved,
        onclose,
      },
    });

    await fireEvent.input(screen.getByLabelText("Oluşturan Uygulama (Creator)"), {
      target: { value: "Farklı Oluşturan" },
    });
    await fireEvent.click(screen.getByRole("button", { name: "Kaydet" }));

    await waitFor(() => expect(pdfStateMocks.updateDocumentMetadata).toHaveBeenCalledOnce());
    await waitFor(() => expect(screen.getByRole("button", { name: "Kaydet" }).disabled).toBe(false));
    expect(signatureGuardMocks.isSignatureLossDeclined).toHaveBeenCalledWith(declinedError);
    expect(screen.queryByRole("alert")).toBeNull();
    expect(onsaved).not.toHaveBeenCalled();
    expect(onclose).not.toHaveBeenCalled();
  });

  it("disables all inputs and buttons while saving is in flight", async () => {
    let resolveSave;
    pdfStateMocks.updateDocumentMetadata.mockReturnValueOnce(
      new Promise((resolve) => {
        resolveSave = resolve;
      }),
    );
    const onclose = vi.fn();

    render(MetadataModal, {
      props: {
        isOpen: true,
        metadata: INITIAL_METADATA,
        sessionId: "sess-1",
        contentGeneration: 3,
        onclose,
      },
    });

    await fireEvent.input(screen.getByLabelText("PDF Üreticisi (Producer)"), {
      target: { value: "Yeni Üretici" },
    });
    await fireEvent.click(screen.getByRole("button", { name: "Kaydet" }));

    expect(screen.getByRole("button", { name: "Kaydediliyor…" }).disabled).toBe(true);
    expect(screen.getByRole("button", { name: "Kapat" }).disabled).toBe(true);
    for (const [, label] of FIELD_LABELS) {
      expect(screen.getByLabelText(label).disabled).toBe(true);
    }

    resolveSave({ id: "sess-1", contentGeneration: 4 });
    await waitFor(() => expect(onclose).toHaveBeenCalledOnce());
  });
});
