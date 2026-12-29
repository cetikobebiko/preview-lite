//! Belge düzeyindeki yapı düzenlemeleri: meta veri (Info + XMP), sayfa etiketleri ve yer imleri.
//!
//! PDFium'un public API'si bunları yalnız okur; yapı bu yüzden `lopdf` ile yazılır. Kullanım
//! AGENTS.md'nin sınırları içindedir: yalnız job worker'da, session snapshot'ının kopyası
//! üzerinde, `atomic_write_pdf` içinde çalışır; şifreli belgeler reddedilir. Yazım artımlıdır
//! (`lopdf::IncrementalDocument`): orijinal baytlar aynen kalır, değişen ve yeni nesneler sona
//! eklenir, böylece imzalı baytlar korunur. Kayıttan sonra çıktı PDFium ile yeniden açılır ve
//! sonuç PDFium'un okuduğuyla doğrulanır.

pub(crate) mod labels;
pub(crate) mod metadata;
pub(crate) mod outline;
mod xmp;

use crate::document_io::DocumentIoFailure;
use crate::incremental_save::{
    find_xref_inconsistency, read_appended_section, validate_appended_section, InputFingerprint,
};
use lopdf::{Dictionary, IncrementalDocument, Object, ObjectId};
use std::io::Read as _;
use std::path::Path;

/// `lopdf` tüm dosyayı belleğe alır; bu boyutun üstündeki belgeler reddedilir.
pub const MAX_STRUCTURE_INPUT_BYTES: usize = 256 * 1024 * 1024;
/// Tek bir ObjStm/XRef akışının açılabileceği üst sınır (64 MiB).
const MAX_DECOMPRESSED_STRUCTURE_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Referans zincirlerinde en fazla adım.
const MAX_REFERENCE_DEPTH: usize = 32;

/// Önceki XRef akışı trailer'ından yeni artımlı revizyona taşınmaması gereken iç anahtarlar.
/// `/Prev`, `/Root`, `/Info`, `/ID`, `/Encrypt` ve `/Size` korunur; önceki XRef akışından
/// kalan `/DecodeParms` (ör. PNG Predictor) gibi anahtarlar temizlenir.
const STALE_TRAILER_KEYS: &[&[u8]] = &[
    b"XRefStm",
    b"Type",
    b"W",
    b"Index",
    b"Length",
    b"Filter",
    b"DecodeParms",
    b"DL",
    b"F",
    b"FFilter",
    b"FDecodeParms",
];

/// Reads a PDF file up to `max_bytes`, rejecting oversized files via `metadata().len()` before
/// allocating and bounding the actual stream read via `File::take(max_bytes + 1)`.
pub(crate) fn read_bounded_bytes(
    source: &Path,
    max_bytes: usize,
    too_large: impl FnOnce() -> String,
) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(source).map_err(|error| format!("PDF okunamadı: {error}"))?;
    let meta_len = file
        .metadata()
        .map_err(|error| format!("PDF okunamadı: {error}"))?
        .len();
    let max_u64 = max_bytes as u64;
    if meta_len > max_u64 {
        return Err(too_large());
    }
    let capacity = usize::try_from(meta_len).unwrap_or(0).min(max_bytes);
    let mut bytes = Vec::with_capacity(capacity);
    file.take(max_u64.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("PDF okunamadı: {error}"))?;
    if bytes.len() > max_bytes {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Bir yapı düzenlemesinin artımlı yazıcısı: önceki revizyonu okur, değişen nesneleri yeni
/// revizyona kopyalayıp düzenler ve [`StructureWriter::finish`] ile `temp`'e yazar.
pub(crate) struct StructureWriter {
    incremental: IncrementalDocument,
    input: InputFingerprint,
}

impl StructureWriter {
    /// `source`'u artımlı düzenleme için açar (yalnız şifresiz belgeler; mevcut çağrıcılar için).
    pub(crate) fn load(source: &Path, what: &str) -> Result<Self, DocumentIoFailure> {
        let writer = Self::load_with_credential(source, None, what)?;
        // lopdf decrypts empty-user-password files on load; legacy `load` keeps rejecting
        // encrypted PDFs until Wave 2 callers migrate to `load_with_credential`.
        if crate::lopdf_compat::was_encrypted(writer.previous()) {
            return Err(DocumentIoFailure::preflight(format!(
                "Şifreli PDF'lerde {what} desteklenmiyor"
            )));
        }
        Ok(writer)
    }

    /// `source`'u isteğe bağlı `password` ile artımlı düzenleme için açar.
    /// `lopdf 0.46` şifreli `IncrementalDocument` desteğini kullanır; yeni nesneler
    /// `finish()` sırasında önceki `/Encrypt` durumuyla yeniden şifrelenir ve önceki XRef
    /// akışından kalan iç trailer anahtarları (`/Prev`, `/Root`, `/Info`, `/ID`, `/Encrypt`,
    /// `/Size` hariç) temizlenir.
    pub(crate) fn load_with_credential(
        source: &Path,
        password: Option<&str>,
        what: &str,
    ) -> Result<Self, DocumentIoFailure> {
        let bytes = read_bounded_bytes(source, MAX_STRUCTURE_INPUT_BYTES, || {
            format!("PDF {what} için çok büyük (256 MiB sınırı)")
        })
        .map_err(DocumentIoFailure::preflight)?;
        if let Some(reason) = find_xref_inconsistency(&bytes) {
            return Err(DocumentIoFailure::preflight(format!(
                "Belgenin xref zinciri onarım gerektiriyor: {reason}"
            )));
        }
        let options =
            lopdf::LoadOptions::with_max_decompressed_size(MAX_DECOMPRESSED_STRUCTURE_STREAM_BYTES);
        let previous =
            crate::lopdf_compat::load_mem_with_options_and_credential(&bytes, options, password)
                .map_err(|error| match error {
                    crate::lopdf_compat::CredentialedLoadError::Parse => {
                        DocumentIoFailure::preflight("PDF yapısı ayrıştırılamadı")
                    }
                    crate::lopdf_compat::CredentialedLoadError::CredentialRequired => {
                        DocumentIoFailure::preflight(format!(
                            "Şifreli PDF'de {what} için parola gerekiyor"
                        ))
                    }
                    crate::lopdf_compat::CredentialedLoadError::CredentialRejected => {
                        DocumentIoFailure::preflight(format!(
                            "Şifreli PDF'de {what} için parola doğrulanamadı"
                        ))
                    }
                })?;
        if crate::lopdf_compat::was_encrypted(&previous) {
            let has_indirect_encrypt = previous
                .encryption_state
                .as_ref()
                .and_then(|state| state.encrypt_object_id())
                .is_some();
            if !has_indirect_encrypt {
                return Err(DocumentIoFailure::preflight(format!(
                    "Şifreli PDF'nin güvenlik sözlüğü artımlı {what} için desteklenmiyor"
                )));
            }
        }
        let version = previous.version.clone();
        let input = InputFingerprint::of(&bytes);
        let mut incremental = IncrementalDocument::create_from(bytes, previous);
        // Artımlı bölümün başına yazılan `%PDF-x.y` satırı yalnız bir yorumdur; sürümü koru.
        incremental.new_document.version = version;
        for key in STALE_TRAILER_KEYS {
            incremental.new_document.trailer.remove(key);
        }
        Ok(Self { incremental, input })
    }

    /// Önceki revizyonun sayfa nesneleri, belge sırasıyla.
    /// The document as it was before this update (what the original bytes hold).
    pub(crate) fn previous(&self) -> &lopdf::Document {
        self.incremental.get_prev_documents()
    }

    pub(crate) fn page_ids(&self) -> Vec<ObjectId> {
        self.incremental
            .get_prev_documents()
            .get_pages()
            .into_values()
            .collect()
    }

    /// Nesnenin güncel hali: yeni revizyonda değiştirildiyse o, değilse önceki.
    pub(crate) fn object(&self, id: ObjectId) -> Result<&Object, DocumentIoFailure> {
        self.incremental
            .new_document
            .get_object(id)
            .or_else(|_| self.incremental.get_prev_documents().get_object(id))
            .map_err(|_| {
                DocumentIoFailure::preflight(format!("Nesne {} {} bulunamadı", id.0, id.1))
            })
    }

    /// Referansları (sınırlı) izleyerek değeri çözer.
    pub(crate) fn resolve<'a>(
        &'a self,
        mut object: &'a Object,
    ) -> Result<&'a Object, DocumentIoFailure> {
        for _ in 0..MAX_REFERENCE_DEPTH {
            match object {
                Object::Reference(id) => object = self.object(*id)?,
                other => return Ok(other),
            }
        }
        Err(DocumentIoFailure::preflight("Referans zinciri çok derin"))
    }

    pub(crate) fn dict(&self, id: ObjectId) -> Result<&Dictionary, DocumentIoFailure> {
        self.object(id)?.as_dict().map_err(|_| {
            DocumentIoFailure::preflight(format!("Nesne {} {} sözlük değil", id.0, id.1))
        })
    }

    /// Belge kataloğu (`/Root`).
    pub(crate) fn catalog_id(&self) -> Result<ObjectId, DocumentIoFailure> {
        self.incremental
            .new_document
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
            .map_err(|_| DocumentIoFailure::preflight("Belge kataloğu bulunamadı"))
    }

    /// Yeni revizyonun trailer'ı (önceki trailer'ın kopyası; `/Prev` lopdf'indir).
    pub(crate) fn trailer_mut(&mut self) -> &mut Dictionary {
        &mut self.incremental.new_document.trailer
    }

    pub(crate) fn trailer(&self) -> &Dictionary {
        &self.incremental.new_document.trailer
    }

    pub(crate) fn add(&mut self, object: impl Into<Object>) -> ObjectId {
        self.incremental.new_document.add_object(object)
    }

    /// Nesneyi yeni revizyonda `object` ile değiştirir.
    pub(crate) fn set(&mut self, id: ObjectId, object: impl Into<Object>) {
        self.incremental.new_document.set_object(id, object);
    }

    /// Nesneyi yeni revizyona kopyalayıp sözlük olarak düzenler.
    pub(crate) fn edit<R>(
        &mut self,
        id: ObjectId,
        f: impl FnOnce(&mut Dictionary) -> R,
    ) -> Result<R, DocumentIoFailure> {
        self.incremental
            .opt_clone_object_to_new_document(id)
            .map_err(|error| DocumentIoFailure::write(format!("Nesne kopyalanamadı: {error}")))?;
        let dict = self
            .incremental
            .new_document
            .get_object_mut(id)
            .and_then(Object::as_dict_mut)
            .map_err(|_| {
                DocumentIoFailure::write(format!("Nesne {} {} sözlük değil", id.0, id.1))
            })?;
        Ok(f(dict))
    }

    /// Yeni revizyona yazılacak (değiştirilmiş ya da eklenmiş) nesnelerin kimlikleri.
    pub(crate) fn written_object_ids(&self) -> Vec<ObjectId> {
        self.incremental
            .new_document
            .objects
            .keys()
            .copied()
            .collect()
    }

    /// Artımlı güncellemeyi `temp`'e yazar ve orijinal baytların korunduğunu doğrular.
    pub(crate) fn finish(mut self, temp: &Path) -> Result<(), DocumentIoFailure> {
        {
            let file = std::fs::File::create(temp).map_err(|error| {
                DocumentIoFailure::write(format!("Temp PDF açılamadı: {error}"))
            })?;
            let mut output = std::io::BufWriter::new(file);
            self.incremental.save_to(&mut output).map_err(|error| {
                DocumentIoFailure::write(format!("Artımlı güncelleme yazılamadı: {error}"))
            })?;
            output
                .into_inner()
                .map_err(|error| error.into_error())
                .and_then(|file| file.sync_all())
                .map_err(|error| {
                    DocumentIoFailure::write(format!("Temp PDF yazılamadı: {error}"))
                })?;
        }
        let input = self.input;
        drop(self.incremental);
        let appended = read_appended_section(temp, &input)
            .map_err(|error| DocumentIoFailure::write(format!("Temp PDF okunamadı: {error}")))?
            .map_err(|_| {
                DocumentIoFailure::invariant("Artımlı güncelleme orijinal baytları korumadı")
            })?;
        validate_appended_section(&input, &appended)
    }
}

/// PDFium ile kaynak belgenin sayfa sayısı; lopdf'in sayfa ağacıyla aynı olmalıdır.
pub(crate) fn check_page_count(
    pdfium: &pdfium_render::prelude::Pdfium,
    source: &Path,
    writer: &StructureWriter,
) -> Result<usize, DocumentIoFailure> {
    check_page_count_with_credential(pdfium, source, None, writer)
}

/// [`check_page_count`]'ın şifreli belge parolası alan sürümü.
pub(crate) fn check_page_count_with_credential(
    pdfium: &pdfium_render::prelude::Pdfium,
    source: &Path,
    password: Option<&str>,
    writer: &StructureWriter,
) -> Result<usize, DocumentIoFailure> {
    let document = pdfium
        .load_pdf_from_file(source, password)
        .map_err(|error| DocumentIoFailure::preflight(format!("PDF açılamadı: {error}")))?;
    let pdfium_count = usize::from(document.pages().len());
    let lopdf_count = writer.page_ids().len();
    if pdfium_count != lopdf_count {
        return Err(DocumentIoFailure::preflight(format!(
            "Sayfa ağacında {lopdf_count} sayfa var, PDFium {pdfium_count} sayfa görüyor"
        )));
    }
    Ok(pdfium_count)
}

/// [`check_page_count_with_credential`] + ham PDFium izin doğrulaması (`required`).
#[allow(dead_code)] // Wave 2 yapı mutasyon modülleri tarafından kullanılacak
pub(crate) fn check_page_count_with_permission(
    pdfium: &pdfium_render::prelude::Pdfium,
    source: &Path,
    password: Option<&str>,
    required: crate::pdf_permissions::RequiredPermission,
    writer: &StructureWriter,
) -> Result<usize, DocumentIoFailure> {
    crate::pdf_permissions::check_file_permission(pdfium.bindings(), source, password, required)
        .map_err(DocumentIoFailure::preflight)?;
    check_page_count_with_credential(pdfium, source, password, writer)
}

/// `value` bir metin dizesi olarak; çözülemezse `None`.
pub(crate) fn text_of(value: &Object) -> Option<String> {
    lopdf::decode_text_string(value).ok()
}

#[cfg(test)]
pub(crate) mod test_support {
    use lopdf::{dictionary, Document, Object, Stream};

    /// `page_count` boş sayfalı, xref tablolu, `extra` ile kataloğu genişletilmiş bir PDF.
    pub(crate) fn pdf_with(
        page_count: usize,
        extra: impl FnOnce(&mut Document, lopdf::ObjectId, &[lopdf::ObjectId]),
    ) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let content = doc.add_object(Stream::new(dictionary! {}, b"".to_vec()));
        let kids: Vec<_> = (0..page_count)
            .map(|_| {
                doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
                    "Contents" => content,
                })
            })
            .collect();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids.iter().map(|id| Object::Reference(*id)).collect::<Vec<_>>(),
                "Count" => page_count as i64,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        extra(&mut doc, catalog, &kids);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    /// `bytes`'ı geçici dizinde bir dosyaya yazar.
    pub(crate) fn write_temp(bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("input.pdf");
        std::fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    #[test]
    fn read_bounded_bytes_rejects_oversized_file_before_full_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized.pdf");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(super::MAX_STRUCTURE_INPUT_BYTES as u64 + 1)
            .unwrap();
        drop(file);
        let err = super::StructureWriter::load(&path, "yapı düzenleme")
            .err()
            .unwrap();
        assert!(err.detail.contains("256 MiB"), "{}", err.detail);
    }

    #[test]
    fn structure_writer_load_with_credential_preserves_encryption_across_rc4_aes128_aes256() {
        use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
        use lopdf::{EncryptionState, EncryptionVersion, Permissions};
        use std::collections::BTreeMap;
        use std::sync::Arc;

        enum Case {
            Rc4_128,
            Aes128 { encrypt_metadata: bool },
            Aes256,
        }

        let cases = [
            (Case::Rc4_128, 3, "rc4-user", "rc4-owner"),
            (
                Case::Aes128 {
                    encrypt_metadata: true,
                },
                4,
                "aes128-user",
                "aes128-owner",
            ),
            (
                Case::Aes128 {
                    encrypt_metadata: false,
                },
                4,
                "aes128m-user",
                "aes128m-owner",
            ),
            (Case::Aes256, 6, "Şifre-ığüöç", "Sahip-ığüöç"),
        ];

        for (case, expected_rev, user_pw, owner_pw) in cases {
            let base = pdf_with(2, |doc, _, _| {
                doc.trailer.set(
                    "ID",
                    Object::Array(vec![
                        Object::string_literal("struct-enc-id"),
                        Object::string_literal("struct-enc-id"),
                    ]),
                );
            });
            let mut doc = Document::load_mem(&base).unwrap();
            let key = [0x33u8; 32];
            let version = match case {
                Case::Rc4_128 => EncryptionVersion::V2 {
                    document: &doc,
                    owner_password: owner_pw,
                    user_password: user_pw,
                    key_length: 128,
                    permissions: Permissions::all(),
                },
                Case::Aes128 { encrypt_metadata } => EncryptionVersion::V4 {
                    document: &doc,
                    encrypt_metadata,
                    crypt_filters: BTreeMap::from([(
                        b"StdCF".to_vec(),
                        Arc::new(Aes128CryptFilter) as Arc<dyn CryptFilter>,
                    )]),
                    stream_filter: b"StdCF".to_vec(),
                    string_filter: b"StdCF".to_vec(),
                    owner_password: owner_pw,
                    user_password: user_pw,
                    permissions: Permissions::all(),
                },
                Case::Aes256 => EncryptionVersion::V5 {
                    encrypt_metadata: true,
                    crypt_filters: BTreeMap::from([(
                        b"StdCF".to_vec(),
                        Arc::new(Aes256CryptFilter) as Arc<dyn CryptFilter>,
                    )]),
                    file_encryption_key: &key,
                    stream_filter: b"StdCF".to_vec(),
                    string_filter: b"StdCF".to_vec(),
                    owner_password: owner_pw,
                    user_password: user_pw,
                    permissions: Permissions::all(),
                },
            };
            let state = EncryptionState::try_from(version).unwrap();
            doc.encrypt(&state).unwrap();
            let mut enc_bytes = Vec::new();
            doc.save_to(&mut enc_bytes).unwrap();

            let (dir, source) = write_temp(&enc_bytes);
            let output = dir.path().join("updated.pdf");

            // Missing or wrong password fails at Preflight.
            assert!(super::StructureWriter::load_with_credential(&source, None, "meta").is_err());
            assert!(
                super::StructureWriter::load_with_credential(&source, Some("wrong"), "meta")
                    .is_err()
            );

            // Valid credential loads, edits `/Info`, and saves incrementally preserving encryption.
            let mut writer =
                super::StructureWriter::load_with_credential(&source, Some(user_pw), "meta")
                    .unwrap();
            // Stale xref-stream trailer keys must be absent.
            for key in super::STALE_TRAILER_KEYS {
                assert!(!writer.trailer().has(key));
            }
            let info_id = writer.add(dictionary! {
                "Title" => lopdf::text_string("Şifreli Güncelleme"),
            });
            writer.trailer_mut().set("Info", info_id);
            writer.finish(&output).unwrap();

            let updated_bytes = std::fs::read(&output).unwrap();
            assert!(updated_bytes.starts_with(&enc_bytes));

            crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &output,
                    Some(user_pw),
                    expected_rev,
                )?;
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &output,
                    Some(owner_pw),
                    expected_rev,
                )?;
                assert!(
                    pdfium.load_pdf_from_file(&output, None).is_err(),
                    "output must still require password (rev={expected_rev})"
                );
                let opened = pdfium
                    .load_pdf_from_file(&output, Some(user_pw))
                    .map_err(|e| e.to_string())?;
                assert_eq!(opened.pages().len(), 2);
                let title = opened
                    .metadata()
                    .get(pdfium_render::prelude::PdfDocumentMetadataTagType::Title)
                    .map(|tag| tag.value().to_string());
                assert_eq!(title.as_deref(), Some("Şifreli Güncelleme"));
                Ok(())
            })
            .unwrap();
        }
    }
}
