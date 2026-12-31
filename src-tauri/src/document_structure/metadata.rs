//! Belge meta verisi düzenleme: `/Info`'nun Title, Author, Subject, Keywords, Creator ve
//! Producer girdileri.
//!
//! Katalog bir XMP paketi (`/Root /Metadata`) taşıyorsa değişen her girdi pakette de güncellenir
//! (bkz. [`super::xmp`]). Paket yoksa (veya `/Metadata` `null` ise) ve sonuçta en az bir alan
//! doluysa ISO 32000-2 §14.3.2 uyumlu minimal bir UTF-8 XMP akışı oluşturulup kataloğa eklenir;
//! tüm alanlar boşsa boş bir XMP akışı eklenmez. Sonuç PDFium'un `FPDF_GetMetaText` okumasıyla
//! doğrulanır.

use super::{text_of, xmp, StructureWriter};
use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure, DocumentIoStage,
};
use crate::pdf_permissions::{check_file_permission, RequiredPermission};
use lopdf::{dictionary, Dictionary, Object, Stream};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Tek bir meta veri değeri için karakter sınırı.
pub const MAX_METADATA_VALUE_CHARS: usize = 32 * 1024;
/// Okunup düzenlenecek XMP paketi için çözülmüş bayt sınırı (paketler birkaç kB olur).
const MAX_XMP_BYTES: usize = 16 * 1024 * 1024;

const OPERATION: &str = "set_document_metadata";
const WHAT: &str = "meta veri düzenleme";

/// İstenen meta veri. Boş (ya da yalnız boşluk) değer girdiyi kaldırır.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct DocumentMetadataEdit {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    #[serde(default)]
    pub creator: String,
    #[serde(default)]
    pub producer: String,
}

impl DocumentMetadataEdit {
    /// `/Info` anahtarları, PDFium etiketleri ve istenen (kırpılmış) değerleri.
    fn entries(&self) -> [(&'static str, PdfDocumentMetadataTagType, &str); 6] {
        [
            (
                "Title",
                PdfDocumentMetadataTagType::Title,
                self.title.trim(),
            ),
            (
                "Author",
                PdfDocumentMetadataTagType::Author,
                self.author.trim(),
            ),
            (
                "Subject",
                PdfDocumentMetadataTagType::Subject,
                self.subject.trim(),
            ),
            (
                "Keywords",
                PdfDocumentMetadataTagType::Keywords,
                self.keywords.trim(),
            ),
            (
                "Creator",
                PdfDocumentMetadataTagType::Creator,
                self.creator.trim(),
            ),
            (
                "Producer",
                PdfDocumentMetadataTagType::Producer,
                self.producer.trim(),
            ),
        ]
    }
}

/// Belgeden bağımsız istek denetimi.
pub(crate) fn validate_request(edit: &DocumentMetadataEdit) -> Result<(), String> {
    for (key, _, value) in edit.entries() {
        if value.chars().count() > MAX_METADATA_VALUE_CHARS {
            return Err(format!(
                "{key} değeri {MAX_METADATA_VALUE_CHARS} karakter sınırını aşıyor"
            ));
        }
        if value.contains('\0') {
            return Err(format!("{key} değeri NUL karakteri içeremez"));
        }
    }
    Ok(())
}

/// `file_path`'teki PDF'in meta verisini yerinde, atomik ve artımlı olarak değiştirir.
pub(crate) fn set_metadata_report(
    file_path: String,
    edit: DocumentMetadataEdit,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let preflight = |detail: String| {
        DocumentIoError::new(
            OPERATION,
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail,
        )
    };
    validate_request(&edit).map_err(preflight)?;
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let expected = edit.clone();
    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        OPERATION,
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| write_metadata(pdfium, &source, write_password.as_deref(), &edit, temp),
        move |document, ()| verify_saved(document, &expected),
    )
}

fn write_metadata(
    pdfium: &Pdfium,
    source: &Path,
    password: Option<&str>,
    edit: &DocumentMetadataEdit,
    temp: &Path,
) -> Result<(), DocumentIoFailure> {
    let mut writer = StructureWriter::load_with_credential(source, password, WHAT)?;
    check_file_permission(
        pdfium.bindings(),
        source,
        password,
        RequiredPermission::Modify,
    )
    .map_err(DocumentIoFailure::preflight)?;
    let (info_id, mut info) = match writer.trailer().get(b"Info").ok().cloned() {
        Some(Object::Reference(id)) => (Some(id), writer.dict(id)?.clone()),
        Some(Object::Dictionary(dict)) => (None, dict),
        _ => (None, Dictionary::new()),
    };
    let entries = edit.entries();
    let mut changed = Vec::new();
    for (key, _, value) in entries {
        let current = info
            .get(key.as_bytes())
            .ok()
            .and_then(|object| writer.resolve(object).ok())
            .and_then(text_of)
            .unwrap_or_default();
        if current == value {
            continue;
        }
        if value.is_empty() {
            info.remove(key.as_bytes());
        } else {
            info.set(key, lopdf::text_string(value));
        }
        changed.push((key, value));
    }
    if changed.is_empty() {
        return Err(DocumentIoFailure::preflight("Meta veride değişiklik yok"));
    }
    match info_id {
        Some(id) => writer.set(id, Object::Dictionary(info)),
        None => {
            let id = writer.add(Object::Dictionary(info));
            writer.trailer_mut().set("Info", Object::Reference(id));
        }
    }
    let all_entries: Vec<(&str, &str)> = entries.iter().map(|&(k, _, v)| (k, v)).collect();
    sync_xmp(&mut writer, &changed, &all_entries)?;
    writer.finish(temp)
}

/// Kataloğun XMP paketini meta veri girdileriyle uyumlu hale getirir.
///
/// Katalogda `/Metadata` yoksa (veya `null` ise) ve en az bir alan doluysa minimal bir XMP paketi
/// oluşturulup sıkıştırmasız (`/Type /Metadata`, `/Subtype /XML`) dolaylı akış olarak eklenir.
/// Mevcut bir paket dolaylı akış değilse ya da güvenle düzenlenemiyorsa (UTF-8 değil, çözülemiyor,
/// çok büyük) olduğu gibi kalır.
fn sync_xmp(
    writer: &mut StructureWriter,
    changed: &[(&str, &str)],
    all_entries: &[(&str, &str)],
) -> Result<(), DocumentIoFailure> {
    let catalog = writer.catalog_id()?;
    let metadata_entry = writer.dict(catalog)?.get(b"Metadata").ok().cloned();
    let id = match metadata_entry {
        None | Some(Object::Null) => return attach_new_xmp(writer, catalog, all_entries),
        Some(Object::Reference(id)) => id,
        Some(_) => return Ok(()),
    };
    let stream = match writer.object(id).cloned() {
        Ok(Object::Null) => return attach_new_xmp(writer, catalog, all_entries),
        Ok(Object::Stream(stream)) => stream,
        _ => return Ok(()),
    };
    let Ok(bytes) = stream.get_plain_content_with_limit(MAX_XMP_BYTES) else {
        return Ok(());
    };
    let Ok(mut packet) = String::from_utf8(bytes) else {
        return Ok(());
    };
    let mut updated = false;
    for (key, value) in changed {
        if let Some(next) = xmp::sync_info(&packet, key, value) {
            packet = next;
            updated = true;
        }
    }
    if !updated {
        return Ok(());
    }
    // Written unfiltered, as PDF/A asks of metadata streams, so other tools can read it.
    let mut dict = stream.dict.clone();
    for key in [&b"Filter"[..], b"DecodeParms", b"DL", b"Length"] {
        dict.remove(key);
    }
    writer.set(
        id,
        Stream::new(dict, packet.into_bytes()).with_compression(false),
    );
    Ok(())
}

/// Dolu meta veri girdilerinden yeni bir UTF-8 XMP akışı üretip `/Root /Metadata` olarak bağlar.
/// Tüm girdiler boşsa akış eklemez.
fn attach_new_xmp(
    writer: &mut StructureWriter,
    catalog: lopdf::ObjectId,
    all_entries: &[(&str, &str)],
) -> Result<(), DocumentIoFailure> {
    let Some(packet) = xmp::build_packet(all_entries) else {
        return Ok(());
    };
    let dict = dictionary! {
        "Type" => "Metadata",
        "Subtype" => "XML",
    };
    let id = writer.add(Stream::new(dict, packet.into_bytes()).with_compression(false));
    writer.edit(catalog, |catalog_dict| {
        catalog_dict.set("Metadata", Object::Reference(id));
    })?;
    Ok(())
}

fn verify_saved(
    document: &PdfDocument<'_>,
    expected: &DocumentMetadataEdit,
) -> Result<(), DocumentIoFailure> {
    let metadata = document.metadata();
    for (key, tag, value) in expected.entries() {
        let actual = metadata
            .get(tag)
            .map(|tag| tag.value().to_string())
            .unwrap_or_default();
        if actual.trim() != value {
            return Err(DocumentIoFailure::invariant(format!(
                "Kaydedilen {key} değeri beklenen değil: '{actual}'"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{pdf_with, write_temp};
    use super::*;
    use lopdf::dictionary;

    const PACKET: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\
<dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Eski başlık</rdf:li></rdf:Alt></dc:title>\
<dc:creator><rdf:Seq><rdf:li>Eski Yazar</rdf:li></rdf:Seq></dc:creator>\
</rdf:Description></rdf:RDF></x:xmpmeta>\n<?xpacket end=\"w\"?>";

    fn edit(title: &str, author: &str, subject: &str, keywords: &str) -> DocumentMetadataEdit {
        edit_all(title, author, subject, keywords, "", "")
    }

    fn edit_all(
        title: &str,
        author: &str,
        subject: &str,
        keywords: &str,
        creator: &str,
        producer: &str,
    ) -> DocumentMetadataEdit {
        DocumentMetadataEdit {
            title: title.into(),
            author: author.into(),
            subject: subject.into(),
            keywords: keywords.into(),
            creator: creator.into(),
            producer: producer.into(),
        }
    }

    fn set(path: &Path, edit: DocumentMetadataEdit) -> Result<AtomicWriteReport, DocumentIoError> {
        set_metadata_report(path.to_string_lossy().to_string(), edit, None)
    }

    fn info(path: &Path) -> Vec<(String, String)> {
        let doc = lopdf::Document::load(path).unwrap();
        let info = doc.trailer.get(b"Info").unwrap().as_reference().unwrap();
        let dict = doc.get_dictionary(info).unwrap();
        let mut out: Vec<_> = dict
            .iter()
            .map(|(key, value)| {
                (
                    String::from_utf8_lossy(key).into_owned(),
                    text_of(value).unwrap_or_default(),
                )
            })
            .collect();
        out.sort();
        out
    }

    fn packet(path: &Path) -> String {
        let doc = lopdf::Document::load(path).unwrap();
        let catalog = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let id = doc
            .get_dictionary(catalog)
            .unwrap()
            .get(b"Metadata")
            .unwrap()
            .as_reference()
            .unwrap();
        let stream = doc.get_object(id).unwrap().as_stream().unwrap();
        String::from_utf8(stream.content.clone()).unwrap()
    }

    #[test]
    fn info_is_created_and_appended_incrementally() {
        let bytes = pdf_with(1, |_, _, _| {});
        let (_dir, path) = write_temp(&bytes);
        set(
            &path,
            edit("Çeyrek Raporu", "Şule Ağaoğlu", "", "bütçe, İzmir"),
        )
        .unwrap();
        let output = std::fs::read(&path).unwrap();
        assert!(
            output.starts_with(&bytes),
            "original bytes must stay in place"
        );
        assert_eq!(
            info(&path),
            vec![
                ("Author".to_string(), "Şule Ağaoğlu".to_string()),
                ("Keywords".to_string(), "bütçe, İzmir".to_string()),
                ("Title".to_string(), "Çeyrek Raporu".to_string()),
            ]
        );
    }

    #[test]
    fn existing_entries_are_kept_replaced_or_removed() {
        let bytes = pdf_with(1, |doc, _, _| {
            let info = doc.add_object(dictionary! {
                "Title" => Object::string_literal("Old"),
                "Subject" => Object::string_literal("Gone"),
                "Creator" => Object::string_literal("OldCreator"),
                "Producer" => Object::string_literal("Writer"),
                "CreationDate" => Object::string_literal("D:20260101000000Z"),
            });
            doc.trailer.set("Info", info);
        });
        let (_dir, path) = write_temp(&bytes);
        set(&path, edit_all("New", "", "  ", "", "", "Writer")).unwrap();
        assert_eq!(
            info(&path),
            vec![
                ("CreationDate".to_string(), "D:20260101000000Z".to_string()),
                ("Producer".to_string(), "Writer".to_string()),
                ("Title".to_string(), "New".to_string()),
            ]
        );
    }

    #[test]
    fn creator_and_producer_update_and_clear_with_pdfium_readback() {
        let bytes = pdf_with(1, |doc, _, _| {
            let info = doc.add_object(dictionary! {
                "Title" => Object::string_literal("Rapor"),
                "Creator" => Object::string_literal("Old App"),
                "Producer" => Object::string_literal("Old Producer"),
            });
            doc.trailer.set("Info", info);
        });
        let (_dir, path) = write_temp(&bytes);

        set(
            &path,
            edit_all(
                "Rapor",
                "Yazar",
                "Konu",
                "etiket",
                "Antigravity Editör & <v2>",
                "Antigravity Üretici \"2026\"",
            ),
        )
        .unwrap();
        assert_eq!(
            info(&path),
            vec![
                ("Author".to_string(), "Yazar".to_string()),
                (
                    "Creator".to_string(),
                    "Antigravity Editör & <v2>".to_string()
                ),
                ("Keywords".to_string(), "etiket".to_string()),
                (
                    "Producer".to_string(),
                    "Antigravity Üretici \"2026\"".to_string(),
                ),
                ("Subject".to_string(), "Konu".to_string()),
                ("Title".to_string(), "Rapor".to_string()),
            ]
        );

        let (creator, producer) = crate::pdf_engine::with_pdfium::<_, String>(|pdfium| {
            let loaded = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|e| e.to_string())?;
            let readback = |tag| {
                loaded
                    .metadata()
                    .get(tag)
                    .map(|entry| entry.value().to_string())
                    .unwrap_or_default()
            };
            Ok((
                readback(PdfDocumentMetadataTagType::Creator),
                readback(PdfDocumentMetadataTagType::Producer),
            ))
        })
        .unwrap();
        assert_eq!(creator, "Antigravity Editör & <v2>");
        assert_eq!(producer, "Antigravity Üretici \"2026\"");

        // Clearing Creator and Producer removes them from both /Info and XMP.
        set(
            &path,
            edit_all("Rapor", "Yazar", "Konu", "etiket", "", "  "),
        )
        .unwrap();
        assert_eq!(
            info(&path),
            vec![
                ("Author".to_string(), "Yazar".to_string()),
                ("Keywords".to_string(), "etiket".to_string()),
                ("Subject".to_string(), "Konu".to_string()),
                ("Title".to_string(), "Rapor".to_string()),
            ]
        );
        let xmp_xml = packet(&path);
        assert!(!xmp_xml.contains("xmp:CreatorTool"), "{xmp_xml}");
        assert!(!xmp_xml.contains("pdf:Producer"), "{xmp_xml}");

        let (creator, producer) = crate::pdf_engine::with_pdfium::<_, String>(|pdfium| {
            let loaded = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(|e| e.to_string())?;
            let readback = |tag| {
                loaded
                    .metadata()
                    .get(tag)
                    .map(|entry| entry.value().to_string())
                    .unwrap_or_default()
            };
            Ok((
                readback(PdfDocumentMetadataTagType::Creator),
                readback(PdfDocumentMetadataTagType::Producer),
            ))
        })
        .unwrap();
        assert!(creator.is_empty());
        assert!(producer.is_empty());
    }

    #[test]
    fn xmp_is_created_when_absent_and_parsed_cleanly_by_consumers() {
        // Pre-existing /Info entry (Title) without /Root /Metadata: editing another field must
        // synthesize a valid XMP stream containing ALL non-empty resulting fields, not just the
        // changed one.
        let bytes = pdf_with(1, |doc, _, _| {
            let info = doc.add_object(dictionary! {
                "Title" => lopdf::text_string("Mevcut Başlık"),
            });
            doc.trailer.set("Info", info);
        });
        let (_dir, path) = write_temp(&bytes);

        set(
            &path,
            edit_all(
                "Mevcut Başlık",
                "Şule Ağaoğlu",
                "Özet & Plan",
                "k1, k2",
                "Editör 1.0",
                "Üretici 2.0",
            ),
        )
        .unwrap();

        let output = std::fs::read(&path).unwrap();
        assert!(
            output.starts_with(&bytes),
            "incremental update must preserve original bytes"
        );

        let doc = lopdf::Document::load(&path).unwrap();
        let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let meta_ref = doc
            .get_dictionary(catalog_id)
            .unwrap()
            .get(b"Metadata")
            .unwrap()
            .as_reference()
            .unwrap();
        let stream = doc.get_object(meta_ref).unwrap().as_stream().unwrap();
        assert_eq!(
            stream.dict.get(b"Type").unwrap().as_name().unwrap(),
            b"Metadata"
        );
        assert_eq!(
            stream.dict.get(b"Subtype").unwrap().as_name().unwrap(),
            b"XML"
        );
        assert!(
            !stream.dict.has(b"Filter"),
            "ISO 32000-2 §14.3.2 metadata stream must be uncompressed"
        );

        let xml = String::from_utf8(stream.content.clone()).unwrap();
        assert!(
            xml.starts_with("<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>"),
            "{xml}"
        );
        assert!(xml.ends_with("<?xpacket end=\"w\"?>"), "{xml}");
        assert!(xml.contains("Mevcut Başlık"), "{xml}");
        assert!(xml.contains("Şule Ağaoğlu"), "{xml}");
        assert!(xml.contains("Özet &amp; Plan"), "{xml}");
        assert!(xml.contains("<pdf:Keywords>k1, k2</pdf:Keywords>"), "{xml}");
        assert!(
            xml.contains("<xmp:CreatorTool>Editör 1.0</xmp:CreatorTool>"),
            "{xml}"
        );
        assert!(
            xml.contains("<pdf:Producer>Üretici 2.0</pdf:Producer>"),
            "{xml}"
        );

        // Existing XMP consumers must parse the newly created stream cleanly.
        let parsed = crate::pdf_x_readiness::XmpPacket::parse(&stream.content)
            .expect("pdf_x_readiness XmpPacket must parse created XMP");
        assert_eq!(
            parsed
                .get("http://purl.org/dc/elements/1.1/", "title")
                .as_deref(),
            Some("Mevcut Başlık")
        );
        assert_eq!(
            parsed
                .get("http://purl.org/dc/elements/1.1/", "creator")
                .as_deref(),
            Some("Şule Ağaoğlu")
        );
        assert_eq!(
            parsed
                .get("http://ns.adobe.com/xap/1.0/", "CreatorTool")
                .as_deref(),
            Some("Editör 1.0")
        );
        assert_eq!(
            parsed
                .get("http://ns.adobe.com/pdf/1.3/", "Producer")
                .as_deref(),
            Some("Üretici 2.0")
        );

        let a11y_audit = crate::a11y::audit_accessibility_document(&doc);
        assert_eq!(
            a11y_audit.document_facts.xmp_title,
            crate::a11y::AccessibilityTextState::Present
        );
    }

    #[test]
    fn xmp_is_created_when_catalog_metadata_is_null() {
        let bytes = pdf_with(1, |doc, catalog, _| {
            doc.get_object_mut(catalog)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Metadata", Object::Null);
        });
        let (_dir, path) = write_temp(&bytes);

        set(&path, edit_all("Başlık", "", "", "", "Uygulama", "")).unwrap();
        let xml = packet(&path);
        assert!(xml.contains("Başlık"), "{xml}");
        assert!(
            xml.contains("<xmp:CreatorTool>Uygulama</xmp:CreatorTool>"),
            "{xml}"
        );
    }

    #[test]
    fn clearing_all_fields_on_xmp_less_pdf_does_not_create_empty_xmp() {
        let bytes = pdf_with(1, |doc, _, _| {
            let info = doc.add_object(dictionary! {
                "Title" => Object::string_literal("Old"),
                "Creator" => Object::string_literal("OldApp"),
            });
            doc.trailer.set("Info", info);
        });
        let (_dir, path) = write_temp(&bytes);

        set(&path, edit_all("", "", "", "", "", "")).unwrap();
        assert!(info(&path).is_empty());

        let doc = lopdf::Document::load(&path).unwrap();
        let catalog_id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        assert!(
            !doc.get_dictionary(catalog_id).unwrap().has(b"Metadata"),
            "clearing all fields on an XMP-less PDF must not attach an empty XMP stream"
        );
    }

    #[test]
    fn existing_xmp_schemas_are_preserved_when_editing_creator_and_producer() {
        const RICH_PACKET: &str = "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
<rdf:Description rdf:about=\"\" xmlns:pdfuaid=\"http://www.aiim.org/pdfua/ns/id/\" xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\">\
<pdfuaid:part>1</pdfuaid:part><xmp:CreateDate>2026-01-01T00:00:00Z</xmp:CreateDate><xmp:CreatorTool>LegacyTool</xmp:CreatorTool>\
</rdf:Description>\
<rdf:Description rdf:about=\"\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"><pdf:Producer>LegacyProducer</pdf:Producer></rdf:Description>\
</rdf:RDF></x:xmpmeta>\n<?xpacket end=\"w\"?>";

        let bytes = pdf_with(1, |doc, catalog, _| {
            let xmp = doc.add_object(Stream::new(
                dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
                RICH_PACKET.as_bytes().to_vec(),
            ));
            doc.get_object_mut(catalog)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Metadata", xmp);
            let info = doc.add_object(dictionary! {
                "Creator" => Object::string_literal("LegacyTool"),
                "Producer" => Object::string_literal("LegacyProducer"),
            });
            doc.trailer.set("Info", info);
        });
        let (_dir, path) = write_temp(&bytes);

        set(
            &path,
            edit_all("", "", "", "", "ModernTool", "ModernProducer"),
        )
        .unwrap();
        let xml = packet(&path);
        assert!(xml.contains("<pdfuaid:part>1</pdfuaid:part>"), "{xml}");
        assert!(
            xml.contains("<xmp:CreateDate>2026-01-01T00:00:00Z</xmp:CreateDate>"),
            "{xml}"
        );
        assert!(
            xml.contains("<xmp:CreatorTool>ModernTool</xmp:CreatorTool>"),
            "{xml}"
        );
        assert!(
            xml.contains("<pdf:Producer>ModernProducer</pdf:Producer>"),
            "{xml}"
        );
        assert!(!xml.contains("LegacyTool"), "{xml}");
        assert!(!xml.contains("LegacyProducer"), "{xml}");
    }

    #[test]
    fn xmp_packet_follows_the_changed_entries() {
        let bytes = pdf_with(1, |doc, catalog, _| {
            let xmp = doc.add_object(Stream::new(
                dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
                PACKET.as_bytes().to_vec(),
            ));
            doc.get_object_mut(catalog)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Metadata", xmp);
            let info =
                doc.add_object(dictionary! { "Author" => Object::string_literal("Eski Yazar") });
            doc.trailer.set("Info", info);
        });
        let (_dir, path) = write_temp(&bytes);
        // Clearing the author removes it from both places; the new keywords get a description.
        set(&path, edit("Yeni & <başlık>", "", "", "anahtar")).unwrap();
        let packet = packet(&path);
        assert!(
            packet.contains("<rdf:li xml:lang=\"x-default\">Yeni &amp; &lt;başlık&gt;</rdf:li>"),
            "{packet}"
        );
        assert!(!packet.contains("dc:creator"), "{packet}");
        assert!(
            packet.contains("<pdf:Keywords>anahtar</pdf:Keywords>"),
            "{packet}"
        );
        assert!(packet.ends_with("<?xpacket end=\"w\"?>"), "{packet}");
    }

    #[test]
    fn an_unchanged_request_is_rejected_without_touching_the_file() {
        let bytes = pdf_with(1, |doc, _, _| {
            let info = doc.add_object(dictionary! {
                "Title" => Object::string_literal("Same"),
                "Creator" => Object::string_literal("SameCreator"),
                "Producer" => Object::string_literal("SameProducer"),
            });
            doc.trailer.set("Info", info);
        });
        let (_dir, path) = write_temp(&bytes);
        let error = set(
            &path,
            edit_all("Same", "", "", "", "SameCreator", "SameProducer"),
        )
        .unwrap_err();
        assert!(error.detail.contains("değişiklik yok"), "{}", error.detail);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn oversized_and_nul_values_are_rejected() {
        let long = "a".repeat(MAX_METADATA_VALUE_CHARS + 1);
        assert!(validate_request(&edit(&long, "", "", "")).is_err());
        assert!(validate_request(&edit("", "a\0b", "", "")).is_err());
        assert!(validate_request(&edit_all("", "", "", "", &long, "")).is_err());
        assert!(validate_request(&edit_all("", "", "", "", "", "a\0b")).is_err());
        assert!(validate_request(&edit_all("ok", "", "", "", "app", "prod")).is_ok());
    }

    fn encrypt_bytes(
        base: &[u8],
        kind: &str,
        owner_pw: &str,
        user_pw: &str,
        permissions: lopdf::Permissions,
    ) -> Vec<u8> {
        use lopdf::encryption::crypt_filters::{Aes128CryptFilter, Aes256CryptFilter, CryptFilter};
        use lopdf::{Document, EncryptionState, EncryptionVersion};
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let mut doc = Document::load_mem(base).unwrap();
        doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal("meta-enc-test-id"),
                Object::string_literal("meta-enc-test-id"),
            ]),
        );
        let key = [0x42u8; 32];
        let version = match kind {
            "rc4" => EncryptionVersion::V2 {
                document: &doc,
                owner_password: owner_pw,
                user_password: user_pw,
                key_length: 128,
                permissions,
            },
            "aes128" => EncryptionVersion::V4 {
                document: &doc,
                encrypt_metadata: true,
                crypt_filters: BTreeMap::from([(
                    b"StdCF".to_vec(),
                    Arc::new(Aes128CryptFilter) as Arc<dyn CryptFilter>,
                )]),
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: owner_pw,
                user_password: user_pw,
                permissions,
            },
            "aes128_plain_meta" => EncryptionVersion::V4 {
                document: &doc,
                encrypt_metadata: false,
                crypt_filters: BTreeMap::from([(
                    b"StdCF".to_vec(),
                    Arc::new(Aes128CryptFilter) as Arc<dyn CryptFilter>,
                )]),
                stream_filter: b"StdCF".to_vec(),
                string_filter: b"StdCF".to_vec(),
                owner_password: owner_pw,
                user_password: user_pw,
                permissions,
            },
            "aes256" => EncryptionVersion::V5 {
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
                permissions,
            },
            other => panic!("unexpected kind {other}"),
        };
        let state = EncryptionState::try_from(version).unwrap();
        doc.encrypt(&state).unwrap();
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    #[test]
    fn encrypted_metadata_edits_preserve_encryption_and_respect_permissions() {
        let base = pdf_with(1, |_, _, _| {});
        let cases = [
            ("rc4", 3, "rc4-owner", "rc4-user"),
            ("aes128", 4, "aes128-owner", "aes128-user"),
            ("aes128_plain_meta", 4, "plainm-owner", "plainm-user"),
            ("aes256", 6, "Sahip-ığüöç", "Kullanıcı-ığüöç"),
        ];

        for (kind, expected_rev, owner_pw, user_pw) in cases {
            let enc = encrypt_bytes(
                &base,
                kind,
                owner_pw,
                user_pw,
                lopdf::Permissions::MODIFIABLE,
            );
            let (_dir, path) = write_temp(&enc);

            // Missing and wrong passwords fail at Preflight without changing bytes.
            let missing = set_metadata_report(
                path.to_string_lossy().to_string(),
                edit("Başlık", "", "", ""),
                None,
            )
            .unwrap_err();
            assert_eq!(
                missing.stage,
                DocumentIoStage::Preflight,
                "{kind}: {missing}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), enc);

            let wrong = set_metadata_report(
                path.to_string_lossy().to_string(),
                edit("Başlık", "", "", ""),
                Some("wrong-pw".to_string()),
            )
            .unwrap_err();
            assert_eq!(wrong.stage, DocumentIoStage::Preflight, "{kind}: {wrong}");
            assert_eq!(std::fs::read(&path).unwrap(), enc);

            // First edit: creates XMP and writes all 6 fields.
            let first_edit = edit_all(
                "Şifreli Başlık",
                "Şule Ağaoğlu",
                "Güvenlik & Plan",
                "k1, k2",
                "Editör v1",
                "Üretici v1",
            );
            set_metadata_report(
                path.to_string_lossy().to_string(),
                first_edit.clone(),
                Some(user_pw.to_string()),
            )
            .unwrap();
            let after_first = std::fs::read(&path).unwrap();
            assert!(
                after_first.starts_with(&enc),
                "{kind}: incremental prefix lost"
            );

            // For EncryptMetadata: false, newly attached XMP stream stays plaintext in raw bytes.
            if kind == "aes128_plain_meta" {
                let raw_text = String::from_utf8_lossy(&after_first);
                assert!(
                    raw_text.contains("<xmp:CreatorTool>Editör v1</xmp:CreatorTool>"),
                    "EncryptMetadata: false must keep XMP plaintext in output"
                );
            }

            // Second edit: syncs existing XMP and updates fields.
            let second_edit = edit_all(
                "Güncel Başlık",
                "Şule Ağaoğlu",
                "Güncel Konu",
                "k3",
                "Editör v2",
                "Üretici v2",
            );
            set_metadata_report(
                path.to_string_lossy().to_string(),
                second_edit.clone(),
                Some(user_pw.to_string()),
            )
            .unwrap();
            let after_second = std::fs::read(&path).unwrap();
            assert!(after_second.starts_with(&after_first));

            // Verify encryption revision, passwords, and PDFium readback of all 6 fields.
            crate::pdf_engine::with_pdfium(|pdfium| -> Result<(), String> {
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &path,
                    Some(user_pw),
                    expected_rev,
                )?;
                crate::pdf_permissions::verify_encryption_preserved(
                    pdfium.bindings(),
                    &path,
                    Some(owner_pw),
                    expected_rev,
                )?;
                assert!(pdfium.load_pdf_from_file(&path, None).is_err());
                let opened = pdfium
                    .load_pdf_from_file(&path, Some(user_pw))
                    .map_err(|e| e.to_string())?;
                for (key, tag, expected_val) in second_edit.entries() {
                    let actual = opened
                        .metadata()
                        .get(tag)
                        .map(|t| t.value().to_string())
                        .unwrap_or_default();
                    assert_eq!(actual, expected_val, "{kind} field {key}");
                }
                Ok(())
            })
            .unwrap();

            // Verify decrypted XMP packet contains synced entries.
            let loaded =
                crate::lopdf_compat::load_mem_with_credential(&after_second, Some(user_pw))
                    .unwrap();
            let catalog_id = loaded.trailer.get(b"Root").unwrap().as_reference().unwrap();
            let meta_ref = loaded
                .get_dictionary(catalog_id)
                .unwrap()
                .get(b"Metadata")
                .unwrap()
                .as_reference()
                .unwrap();
            let stream = loaded.get_object(meta_ref).unwrap().as_stream().unwrap();
            let xml = String::from_utf8(stream.content.clone()).unwrap();
            assert!(xml.contains("Güncel Başlık"), "{kind}: {xml}");
            assert!(
                xml.contains("<xmp:CreatorTool>Editör v2</xmp:CreatorTool>"),
                "{kind}: {xml}"
            );
            assert!(
                xml.contains("<pdf:Producer>Üretici v2</pdf:Producer>"),
                "{kind}: {xml}"
            );
        }

        // Restricted-permission PDF (lacking Modify) is refused unchanged for user password,
        // while owner password succeeds.
        let restricted = encrypt_bytes(
            &base,
            "aes128",
            "owner-pw",
            "user-pw",
            lopdf::Permissions::PRINTABLE | lopdf::Permissions::ANNOTABLE,
        );
        let (_dir, path) = write_temp(&restricted);
        let denied = set_metadata_report(
            path.to_string_lossy().to_string(),
            edit("Yasak", "", "", ""),
            Some("user-pw".to_string()),
        )
        .unwrap_err();
        assert_eq!(denied.stage, DocumentIoStage::Preflight, "{denied}");
        assert!(denied.detail.contains("izin vermiyor"), "{denied}");
        assert_eq!(std::fs::read(&path).unwrap(), restricted);

        // Owner password unlocks full permissions and preserves encryption.
        set_metadata_report(
            path.to_string_lossy().to_string(),
            edit("Sahip İzni", "", "", ""),
            Some("owner-pw".to_string()),
        )
        .unwrap();
        crate::pdf_engine::with_pdfium(|pdfium| {
            crate::pdf_permissions::verify_encryption_preserved(
                pdfium.bindings(),
                &path,
                Some("user-pw"),
                4,
            )
        })
        .unwrap();
    }
}
