import { confirm as confirmDialog } from "@tauri-apps/plugin-dialog";
import * as sessionBackend from "./backend/session.js";

// İmzalı belgede oturum mutasyonlarından önce bilgilendirir ve onay ister.
//
// Sayfa döndürme, silme, boş sayfa, sıralama ve annotation ekleme/silme artımlı yazılır:
// değişiklik belgenin sonuna eklenir ve imzalı baytlar korunur. Backend artımlı yazamazsa
// imzalı belgeyi baştan yazmak yerine hata verir; bu yüzden hiçbir oturum mutasyonu imzaları
// sessizce bozmaz. Yine de imza panelleri belgeyi imzadan sonra değiştirilmiş gösterir;
// kullanıcı bunu bilerek devam eder (`ensureSignedIncrementalEditAccepted`).
//
// Form yazımı da artımlıdır; kendi uyarıları formCommitController ve form tasarımındadır.
//
// Karar oturum başına ve guard başına hatırlanır: imzasız belge ya da kullanıcı bir kez kabul
// ettiyse aynı guard aynı oturumda tekrar sormaz. Reddedilirse `SignatureLossDeclinedError`
// atılır; çağıranlar bunu hata olarak göstermemelidir.

export const SIGNATURE_LOSS_DECLINED = "SIGNATURE_LOSS_DECLINED";

export class SignatureLossDeclinedError extends Error {
  constructor() {
    super("İmzaları korumak için işlem iptal edildi.");
    this.name = "SignatureLossDeclinedError";
    this.code = SIGNATURE_LOSS_DECLINED;
  }
}

export function isSignatureLossDeclined(error) {
  return error?.code === SIGNATURE_LOSS_DECLINED;
}

// Artımlı yazılan sayfa ve annotation mutasyonları imzalı baytları korur; değişikliğin imzanın
// izin verdiği türden olup olmadığı imzaya (DocMDP) bağlıdır, bu yüzden metin bunu iddia etmez.
export function signedIncrementalEditMessage(operation) {
  return `Bu belge dijital imza içeriyor. ${operation} belgenin sonuna eklenir ve imzalı içerik korunur; ancak imza panelleri belgeyi imzadan sonra değiştirilmiş olarak gösterir. Devam edilsin mi?`;
}

// Form alanı tasarımı artımlı yazar ve imzalı baytları korur; ama alan eklemek, silmek ya
// da değiştirmek imzanın (DocMDP) izin verdiği değişikliklerden değildir.
export function formAuthoringSignatureMessage() {
  return "Bu belge dijital imza içeriyor. Alan değişiklikleri belgenin sonuna eklenir ve imzalı içerik korunur, ancak alan eklemek, silmek veya değiştirmek imzanın izin verdiği değişikliklerden değildir; imza panelleri belgeyi değiştirilmiş gösterir. Devam edilsin mi?";
}

// Formu sıfırlama artımlı yazılır; DocMDP P=1 sertifikalı belgede sertifika geçersiz olur.
export function formResetSignatureMessage(_operation, info) {
  return info?.signatures_forbid_changes
    ? "Bu belge değişikliğe kapalı olarak sertifikalanmış. Form alanlarını sıfırlamak sertifikayı geçersiz kılar. Devam edilsin mi?"
    : "Bu belge dijital imza içeriyor. Formu sıfırlama değişikliği imzalı içeriğin sonuna eklenir; imzalar korunur, ancak belge imzadan sonra değiştirilmiş olarak görünür. Devam edilsin mi?";
}

// Formu düzleştirme tam yeniden yazımdır ve mevcut tüm dijital imzaları geçersiz kılar.
export function formFlattenSignatureMessage() {
  return "Bu belge dijital imza içeriyor. Formu düzleştirmek belgeyi baştan yazar ve mevcut tüm dijital imzaları geçersiz kılar. Devam edilsin mi?";
}

export function createSignatureLossGuard({ getFormInfo, confirm, message, remember = true }) {
  const cleared = new Set();

  return async function ensureAccepted(sessionId, generation, operation) {
    if (remember && cleared.has(sessionId)) return;
    const info = await getFormInfo(sessionId, generation);
    if (info?.signature_count > 0 && !(await confirm(message(operation, info)))) {
      throw new SignatureLossDeclinedError();
    }
    if (remember) cleared.add(sessionId);
  };
}

const defaultLookup = (sessionId, generation) =>
  sessionBackend.getSessionFormInfo(sessionId, generation);
const defaultConfirm = (text) => confirmDialog(text, { title: "İmzalı belge", kind: "warning" });

export const ensureSignedFormAuthoringAccepted = createSignatureLossGuard({
  getFormInfo: defaultLookup,
  confirm: defaultConfirm,
  message: formAuthoringSignatureMessage,
});

export const ensureSignedFormResetAccepted = createSignatureLossGuard({
  getFormInfo: defaultLookup,
  confirm: defaultConfirm,
  message: formResetSignatureMessage,
});

// Düzleştirme tam yeniden yazım olduğu için geri alma sonrası yeniden denendiğinde de sorar.
export const ensureSignedFormFlattenAccepted = createSignatureLossGuard({
  getFormInfo: defaultLookup,
  confirm: defaultConfirm,
  message: formFlattenSignatureMessage,
  remember: false,
});

export const ensureSignedIncrementalEditAccepted = createSignatureLossGuard({
  getFormInfo: defaultLookup,
  confirm: defaultConfirm,
  message: signedIncrementalEditMessage,
});
