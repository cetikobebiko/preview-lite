//! ISO 32000-1 Tablo 22 izin değerlendirmesi ve ham PDFium güvenlik yardımcıları.
//!
//! `pdfium-render 0.8.37` içindeki `PdfSecurityHandlerRevision::from_pdfium` yalnızca `-1, 2, 3, 4`
//! revizyonlarını tanır ve AES-256 (R5/R6) belgelerde `Err(UnknownPdfSecurityHandlerRevision)`
//! döndürür. Bu modül tüm güvenlik sorgularını doğrudan ham PDFium binding'leri
//! (`FPDF_GetSecurityHandlerRevision` ve `FPDF_GetDocPermissions`) üzerinden yürütür.

use crate::incremental_save::RawDocument;
use pdfium_render::prelude::{PdfiumLibraryBindings, FPDF_DOCUMENT};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// PDFium'un şifresiz belgeler için döndürdüğü security handler revizyon değeri.
pub const UNPROTECTED_SECURITY_REVISION: i32 = -1;

/// ISO 32000-1 Tablo 22 izin bitleri.
pub const BIT_PRINT: u32 = 1 << 2;
pub const BIT_MODIFY: u32 = 1 << 3;
pub const BIT_COPY: u32 = 1 << 4;
pub const BIT_ANNOTATE: u32 = 1 << 5;
pub const BIT_FILL_FORMS: u32 = 1 << 8;
pub const BIT_ACCESSIBILITY: u32 = 1 << 9;
pub const BIT_ASSEMBLE: u32 = 1 << 10;
pub const BIT_PRINT_HQ: u32 = 1 << 11;

/// Şifresiz veya sahip parolasıyla açılmış belgeler için tüm izin bitlerinin açık hali.
pub const ALL_PERMISSION_BITS: u32 = 0xFFFF_FFFF;

/// Belge güvenlik izinleri belirli bir mutasyona izin vermediğinde dönen session hata kodu.
pub const DOCUMENT_SESSION_PERMISSION_DENIED: &str = "DOCUMENT_SESSION_PERMISSION_DENIED";

/// Şifreli belgelerde desteklenmeyen tam yeniden yazım mutasyonları için session hata kodu.
pub const DOCUMENT_SESSION_ENCRYPTED_UNSUPPORTED: &str = "DOCUMENT_SESSION_ENCRYPTED_UNSUPPORTED";

/// Hiçbir düzenleme izni bulunmayan şifreli belgelerde `read_only_reason` iletisi.
pub const READ_ONLY_PERMISSIONS_REASON: &str =
    "Belge izinleri düzenlemeye kapalı (yalnız görüntüleme)";

/// Açılmış belge için etkin (parola / sahip durumu çözülmüş) izin özeti.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentPermissions {
    pub modify: bool,
    pub annotate: bool,
    pub fill_forms: bool,
    pub assemble: bool,
    pub author_forms: bool,
    pub print: bool,
    pub copy: bool,
}

impl DocumentPermissions {
    pub const fn all() -> Self {
        Self {
            modify: true,
            annotate: true,
            fill_forms: true,
            assemble: true,
            author_forms: true,
            print: true,
            copy: true,
        }
    }

    pub const fn none() -> Self {
        Self {
            modify: false,
            annotate: false,
            fill_forms: false,
            assemble: false,
            author_forms: false,
            print: false,
            copy: false,
        }
    }

    /// Belgede herhangi bir mutasyon yeteneği açık mı?
    pub const fn any_mutation_allowed(&self) -> bool {
        self.modify || self.annotate || self.fill_forms || self.assemble || self.author_forms
    }

    /// Belirli bir `RequiredPermission` gereksinimi karşılanıyor mu?
    pub const fn allows(&self, required: RequiredPermission) -> bool {
        match required {
            RequiredPermission::Modify => self.modify,
            RequiredPermission::Assemble => self.assemble,
            RequiredPermission::Annotate => self.annotate,
            RequiredPermission::FillForms => self.fill_forms,
            RequiredPermission::AuthorForms => self.author_forms,
        }
    }

    /// Ham PDFium `FPDF_GetSecurityHandlerRevision` ve `FPDF_GetDocPermissions` değerlerinden
    /// etkin izinleri hesaplar (ISO 32000-1 Tablo 22).
    ///
    /// - `security_revision == -1` (şifresiz): tüm izinler `true`.
    /// - `security_revision < -1`: bilinmeyen/hatalı durum, fail-closed `none()`.
    /// - R2 (`security_revision <= 2`): `fill_forms` -> `annotate`, `assemble` -> `modify`.
    /// - R3–R6 (`security_revision >= 3`): `fill_forms = BIT_FILL_FORMS || annotate`,
    ///   `assemble = BIT_ASSEMBLE || modify`.
    /// - `author_forms = modify && annotate` (tüm revizyonlarda).
    pub const fn from_pdfium_raw(security_revision: i32, granted_bits: u32) -> Self {
        if security_revision == UNPROTECTED_SECURITY_REVISION {
            return Self::all();
        }
        if security_revision < 0 {
            return Self::none();
        }
        let modify = (granted_bits & BIT_MODIFY) != 0;
        let annotate = (granted_bits & BIT_ANNOTATE) != 0;
        let copy = (granted_bits & BIT_COPY) != 0;
        let print = (granted_bits & (BIT_PRINT | BIT_PRINT_HQ)) != 0;
        let (fill_forms, assemble) = if security_revision <= 2 {
            (annotate, modify)
        } else {
            (
                (granted_bits & BIT_FILL_FORMS) != 0 || annotate,
                (granted_bits & BIT_ASSEMBLE) != 0 || modify,
            )
        };
        let author_forms = modify && annotate;
        Self {
            modify,
            annotate,
            fill_forms,
            assemble,
            author_forms,
            print,
            copy,
        }
    }
}

/// Bir mutasyon tarifinin çalışabilmesi için belgede açık olması gereken izin kategorisi.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequiredPermission {
    Modify,
    Assemble,
    Annotate,
    FillForms,
    AuthorForms,
}

impl RequiredPermission {
    pub const fn label_tr(self) -> &'static str {
        match self {
            Self::Modify => "belge içeriğini değiştirme",
            Self::Assemble => "sayfa düzenleme ve yer imi değiştirme",
            Self::Annotate => "açıklama ekleme ve düzenleme",
            Self::FillForms => "form alanı doldurma",
            Self::AuthorForms => "form alanı oluşturma ve düzenleme",
        }
    }

    pub fn denied_message(self, operation_label: Option<&str>) -> String {
        match operation_label {
            Some(label) => format!(
                "Bu belgenin güvenlik izinleri {label} ({}) işlemine izin vermiyor",
                self.label_tr()
            ),
            None => format!(
                "Bu belgenin güvenlik izinleri {} işlemine izin vermiyor",
                self.label_tr()
            ),
        }
    }
}

/// PDFium izin değeri (`FPDF_DWORD`: Windows'ta `u32`, Unix'te `u64`); izin bitleri alttaki 32 bittedir.
pub fn permission_bits(value: impl Into<u64>) -> u32 {
    (value.into() & 0xFFFF_FFFF) as u32
}

/// Açık bir ham PDFium belge handle'ından `(security_handler_revision, permissions_bits, DocumentPermissions)` okur.
pub fn read_raw_document_security(
    bindings: &dyn PdfiumLibraryBindings,
    handle: FPDF_DOCUMENT,
) -> (i32, u32, DocumentPermissions) {
    let revision = bindings.FPDF_GetSecurityHandlerRevision(handle);
    let bits = if revision == UNPROTECTED_SECURITY_REVISION {
        ALL_PERMISSION_BITS
    } else {
        permission_bits(bindings.FPDF_GetDocPermissions(handle))
    };
    let permissions = DocumentPermissions::from_pdfium_raw(revision, bits);
    (revision, bits, permissions)
}

/// Bellek tamponundan geçici bir ham PDFium handle açarak güvenlik revizyonunu ve izinlerini okur,
/// hemen kapatır (`bytes` çağrı süresince geçerlidir).
pub fn read_mem_document_security(
    bindings: &dyn PdfiumLibraryBindings,
    bytes: &[u8],
    password: Option<&str>,
) -> Option<(i32, u32, DocumentPermissions)> {
    let handle = bindings.FPDF_LoadMemDocument(bytes, password);
    if handle.is_null() {
        return None;
    }
    let security = read_raw_document_security(bindings, handle);
    bindings.FPDF_CloseDocument(handle);
    Some(security)
}

/// Dosyadan ham PDFium ile güvenlik revizyonu ve izinlerini okur.
pub fn read_file_security(
    bindings: &dyn PdfiumLibraryBindings,
    path: &Path,
    password: Option<&str>,
) -> Result<(i32, u32, DocumentPermissions), String> {
    if let Some(path_str) = path.to_str() {
        let document = RawDocument::open(bindings, path_str, password).ok_or_else(|| {
            format!(
                "PDF güvenlik durumu okunamadı (PDFium hata kodu {})",
                bindings.FPDF_GetLastError()
            )
        })?;
        return Ok(read_raw_document_security(bindings, document.handle));
    }
    let bytes = std::fs::read(path).map_err(|error| format!("PDF okunamadı: {error}"))?;
    read_mem_document_security(bindings, &bytes, password).ok_or_else(|| {
        format!(
            "PDF güvenlik durumu okunamadı (PDFium hata kodu {})",
            bindings.FPDF_GetLastError()
        )
    })
}

/// Dosyanın `FPDF_GetSecurityHandlerRevision` değerini ham PDFium ile okur.
pub fn read_file_security_revision(
    bindings: &dyn PdfiumLibraryBindings,
    path: &Path,
    password: Option<&str>,
) -> Result<i32, String> {
    read_file_security(bindings, path, password).map(|(revision, _, _)| revision)
}

/// Açık ham PDFium handle'ının `required` iznine sahip olduğunu doğrular; güvenlik revizyonunu döner.
pub fn check_raw_document_permission(
    bindings: &dyn PdfiumLibraryBindings,
    handle: FPDF_DOCUMENT,
    required: RequiredPermission,
) -> Result<i32, String> {
    let (revision, _bits, permissions) = read_raw_document_security(bindings, handle);
    if revision != UNPROTECTED_SECURITY_REVISION && !permissions.allows(required) {
        return Err(required.denied_message(None));
    }
    Ok(revision)
}

/// Dosyayı ham PDFium ile açıp `required` izninin açık olduğunu doğrular; güvenlik revizyonunu döner.
pub fn check_file_permission(
    bindings: &dyn PdfiumLibraryBindings,
    path: &Path,
    password: Option<&str>,
    required: RequiredPermission,
) -> Result<i32, String> {
    let (revision, _bits, permissions) = read_file_security(bindings, path, password)?;
    if revision != UNPROTECTED_SECURITY_REVISION && !permissions.allows(required) {
        return Err(required.denied_message(None));
    }
    Ok(revision)
}

/// Mutasyon çıktısının `password` ile yeniden açılabildiğini ve `FPDF_GetSecurityHandlerRevision`
/// değerinin `expected_revision` ile birebir eşleştiğini doğrular (sessiz şifre çözmeyi engeller).
pub fn verify_encryption_preserved(
    bindings: &dyn PdfiumLibraryBindings,
    output_path: &Path,
    password: Option<&str>,
    expected_revision: i32,
) -> Result<(), String> {
    let actual_revision = read_file_security_revision(bindings, output_path, password)
        .map_err(|detail| format!("Çıktı PDF güvenlik doğrulaması başarısız: {detail}"))?;
    if actual_revision != expected_revision {
        if expected_revision != UNPROTECTED_SECURITY_REVISION
            && actual_revision == UNPROTECTED_SECURITY_REVISION
        {
            return Err(format!(
                "Şifreli belge çıktısı şifrelemesini kaybetti (beklenen security handler revision: {expected_revision}, çıktı: {actual_revision})"
            ));
        }
        return Err(format!(
            "Belge çıktısının şifreleme sürümü değişti (beklenen: {expected_revision}, çıktı: {actual_revision})"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{
        dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream,
    };

    fn minimal_plain_pdf() -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content_id = doc.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 12 Tf (hi) Tj ET".to_vec(),
        ));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn encrypted_rc4_pdf(
        owner_password: &str,
        user_password: &str,
        permissions: Permissions,
    ) -> Vec<u8> {
        let mut doc = Document::load_mem(&minimal_plain_pdf()).unwrap();
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("perm-test-id"),
                Object::string_literal("perm-test-id"),
            ]),
        );
        let state = EncryptionState::try_from(EncryptionVersion::V2 {
            document: &doc,
            owner_password,
            user_password,
            key_length: 128,
            permissions,
        })
        .unwrap();
        doc.encrypt(&state).unwrap();
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn unprotected_revision_grants_all_permissions() {
        let perms = DocumentPermissions::from_pdfium_raw(UNPROTECTED_SECURITY_REVISION, 0);
        assert_eq!(perms, DocumentPermissions::all());
        assert!(perms.any_mutation_allowed());
        for required in [
            RequiredPermission::Modify,
            RequiredPermission::Assemble,
            RequiredPermission::Annotate,
            RequiredPermission::FillForms,
            RequiredPermission::AuthorForms,
        ] {
            assert!(perms.allows(required));
        }
    }

    #[test]
    fn unknown_negative_revision_fails_closed() {
        let perms = DocumentPermissions::from_pdfium_raw(-2, ALL_PERMISSION_BITS);
        assert_eq!(perms, DocumentPermissions::none());
        assert!(!perms.any_mutation_allowed());
    }

    #[test]
    fn owner_full_bits_grant_all_permissions_across_revisions() {
        for rev in [2, 3, 4, 5, 6] {
            let perms = DocumentPermissions::from_pdfium_raw(rev, ALL_PERMISSION_BITS);
            assert_eq!(perms, DocumentPermissions::all(), "rev={rev}");
            assert!(perms.any_mutation_allowed());
        }
    }

    #[test]
    fn r2_vs_r3_to_r6_fill_forms_and_assemble_bit_rules() {
        // R2 ignores BIT_FILL_FORMS and BIT_ASSEMBLE; falls back to BIT_ANNOTATE / BIT_MODIFY.
        let r2_only_ext_bits =
            DocumentPermissions::from_pdfium_raw(2, BIT_FILL_FORMS | BIT_ASSEMBLE);
        assert!(!r2_only_ext_bits.fill_forms);
        assert!(!r2_only_ext_bits.assemble);
        assert!(!r2_only_ext_bits.any_mutation_allowed());

        let r2_annotate_only = DocumentPermissions::from_pdfium_raw(2, BIT_ANNOTATE);
        assert!(r2_annotate_only.annotate);
        assert!(r2_annotate_only.fill_forms);
        assert!(!r2_annotate_only.modify);
        assert!(!r2_annotate_only.assemble);
        assert!(!r2_annotate_only.author_forms);

        let r2_modify_only = DocumentPermissions::from_pdfium_raw(2, BIT_MODIFY);
        assert!(r2_modify_only.modify);
        assert!(r2_modify_only.assemble);
        assert!(!r2_modify_only.annotate);
        assert!(!r2_modify_only.fill_forms);
        assert!(!r2_modify_only.author_forms);

        // R3–R6 honor BIT_FILL_FORMS and BIT_ASSEMBLE independently, plus implied by ANNOTATE/MODIFY.
        for rev in [3, 4, 5, 6] {
            let fill_only = DocumentPermissions::from_pdfium_raw(rev, BIT_FILL_FORMS);
            assert!(fill_only.fill_forms, "rev={rev}");
            assert!(!fill_only.annotate, "rev={rev}");
            assert!(!fill_only.modify, "rev={rev}");
            assert!(!fill_only.assemble, "rev={rev}");
            assert!(!fill_only.author_forms, "rev={rev}");
            assert!(fill_only.any_mutation_allowed(), "rev={rev}");

            let assemble_only = DocumentPermissions::from_pdfium_raw(rev, BIT_ASSEMBLE);
            assert!(assemble_only.assemble, "rev={rev}");
            assert!(!assemble_only.modify, "rev={rev}");
            assert!(!assemble_only.fill_forms, "rev={rev}");
            assert!(!assemble_only.author_forms, "rev={rev}");
            assert!(assemble_only.any_mutation_allowed(), "rev={rev}");

            let annotate_implies_fill = DocumentPermissions::from_pdfium_raw(rev, BIT_ANNOTATE);
            assert!(annotate_implies_fill.annotate, "rev={rev}");
            assert!(annotate_implies_fill.fill_forms, "rev={rev}");
            assert!(!annotate_implies_fill.author_forms, "rev={rev}");

            let modify_implies_assemble = DocumentPermissions::from_pdfium_raw(rev, BIT_MODIFY);
            assert!(modify_implies_assemble.modify, "rev={rev}");
            assert!(modify_implies_assemble.assemble, "rev={rev}");
            assert!(!modify_implies_assemble.author_forms, "rev={rev}");

            let both = DocumentPermissions::from_pdfium_raw(rev, BIT_MODIFY | BIT_ANNOTATE);
            assert!(both.author_forms, "rev={rev}");
        }
    }

    #[test]
    fn print_and_copy_only_document_is_not_mutable() {
        let perms = DocumentPermissions::from_pdfium_raw(4, BIT_PRINT | BIT_PRINT_HQ | BIT_COPY);
        assert!(perms.print);
        assert!(perms.copy);
        assert!(!perms.any_mutation_allowed());
    }

    #[test]
    fn camel_case_serialization_matches_frontend_contract() {
        let perms = DocumentPermissions::from_pdfium_raw(6, BIT_FILL_FORMS | BIT_PRINT);
        let value = serde_json::to_value(perms).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "modify": false,
                "annotate": false,
                "fillForms": true,
                "assemble": false,
                "authorForms": false,
                "print": true,
                "copy": false,
            })
        );
    }

    #[test]
    fn verify_encryption_preserved_catches_stripped_encryption_and_accepts_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let encrypted_path = dir.path().join("encrypted.pdf");
        let plain_path = dir.path().join("plain.pdf");
        std::fs::write(
            &encrypted_path,
            encrypted_rc4_pdf("owner-secret", "user-secret", Permissions::MODIFIABLE),
        )
        .unwrap();
        std::fs::write(&plain_path, minimal_plain_pdf()).unwrap();

        crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
            let bindings = pdfium.bindings();
            let (rev, _bits, user_perms) =
                read_file_security(bindings, &encrypted_path, Some("user-secret"))?;
            assert_eq!(rev, 3);
            assert!(user_perms.modify);
            assert!(user_perms.assemble);
            assert!(!user_perms.annotate);

            let (owner_rev, _bits, owner_perms) =
                read_file_security(bindings, &encrypted_path, Some("owner-secret"))?;
            assert_eq!(owner_rev, 3);
            assert_eq!(owner_perms, DocumentPermissions::all());

            // Preserved encryption passes.
            verify_encryption_preserved(bindings, &encrypted_path, Some("user-secret"), rev)?;

            // Silently decrypted output is rejected.
            let err = verify_encryption_preserved(bindings, &plain_path, Some("user-secret"), rev)
                .unwrap_err();
            assert!(
                err.contains("şifrelemesini kaybetti"),
                "unexpected error: {err}"
            );

            // Wrong password on encrypted output fails.
            assert!(
                verify_encryption_preserved(bindings, &encrypted_path, Some("wrong"), rev).is_err()
            );
            Ok(())
        })
        .unwrap();
    }
}
