//! `JobCommand::PrepareSignature` (job worker; design §5.1 step 1, §7, §10).
//!
//! New lopdf use (AGENTS.md; design §20 v1.4.0):
//! - architectural reason: PDFium has no API to write a signature dictionary with a
//!   fixed-width `/Contents` placeholder, and its incremental save rewrites unchanged objects;
//! - security: lopdf runs only here, in the ephemeral job worker, on the job's private copy of
//!   the immutable snapshot, writes only a `signing-staged-*.pdf` in the job directory and never
//!   opens the user's file; the output is checked append-only (`validate_appended_section`) and
//!   later re-verified by a separate worker process;
//! - direct tests: `tests::*` and `tests/signature_signing_native.rs`.
//!
//! Offsets are not derived from lopdf's number formatting: the revision is serialised with a
//! fixed-width ByteRange marker and a `/Contents` placeholder that starts with a tag derived
//! from the broker's nonce; both are searched only in the appended section and must occur
//! exactly once; the ByteRange is then patched in place with a value of equal length.

use super::*;
use crate::signature_verification::report::{CertificationPermission, InspectionStatus};
use lopdf::{dictionary, Dictionary, IncrementalDocument, Object, ObjectId, StringFormat};
use sha2::Digest as _;
use std::io::Write as _;
use std::path::Path;

pub type Failure = (String, String);

fn failure(code: &str, message: &str) -> Failure {
    (code.to_string(), message.to_string())
}

const BYTE_RANGE_MARKER: &[u8] = b"[0 1111111111 2222222222 3333333333]";
const TAG_BYTES: usize = 16;
const MAX_FIELD_DEPTH: usize = 32;
const MAX_FIELD_NAME_ATTEMPTS: u32 = 10_000;

pub struct PrepareRequest<'a> {
    pub snapshot: &'a Path,
    pub credential: Option<&'a str>,
    pub job_dir: &'a Path,
    pub session_id: &'a str,
    pub content_generation: u64,
    pub nonce: &'a str,
    pub placeholder_bytes: u64,
    pub signing_time_pdf: &'a str,
    pub staged_name: &'a str,
}

fn is_pdf_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 17
        && value.starts_with("D:")
        && value.ends_with('Z')
        && bytes
            .get(2..16)
            .is_some_and(|digits| digits.iter().all(u8::is_ascii_digit))
}

pub fn prepare_signature(request: PrepareRequest<'_>) -> Result<PreparedSignature, Failure> {
    let protocol = |message: &str| failure(SIGNATURE_PROTOCOL_ERROR, message);
    if !crate::signing_broker::range_hash::is_job_file_name(request.staged_name, STAGED_PREFIX) {
        return Err(protocol("İmza hazırlık dosyasının adı geçersiz"));
    }
    if request.nonce.len() != 64 || !request.nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(protocol("İmza isteğinin tek kullanımlık değeri geçersiz"));
    }
    if !(PROTOCOL_MIN_PLACEHOLDER_BYTES..=MAX_PLACEHOLDER_BYTES)
        .contains(&request.placeholder_bytes)
    {
        return Err(protocol("İmza yer tutucusu boyutu sınırların dışında"));
    }
    if !is_pdf_date(request.signing_time_pdf) {
        return Err(protocol("İmza zamanı geçersiz"));
    }
    // §10: fail closed on any encryption, owner-password-only files included.
    if request.credential.is_some() {
        return Err(encrypted());
    }
    let pdfium = crate::pdf_engine::get_pdfium()
        .map_err(|message| failure("SESSION_JOB_PDF_ENGINE_UNAVAILABLE", &message))?;
    {
        let document =
            crate::pdf_engine::open_pdfium_doc(&pdfium, &request.snapshot.to_string_lossy(), None)
                .map_err(|_| {
                    failure(SIGNATURE_INPUT_UNSUPPORTED, "Belge PDF motoruyla açılamadı")
                })?;
        crate::document_io::ensure_unprotected(&document).map_err(|_| encrypted())?;
    }
    drop(pdfium);

    // The signatures already in the document: they must survive unchanged (verify step).
    let baseline = crate::signature_verification::inspect::inspect_signatures(
        request.snapshot,
        None,
        request.session_id,
        request.content_generation,
    )?;
    if baseline.inspection_status != InspectionStatus::Complete {
        return Err(failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "Belgenin imza yapısı tam okunamadı; imzalama güvenli değil",
        ));
    }
    if baseline.certification_permission == Some(CertificationPermission::NoChangesPermitted) {
        return Err(failure(
            SIGNATURE_PERMISSION_DENIED,
            "Belgenin sertifikasyon imzası hiçbir değişikliğe izin vermiyor (DocMDP P=1)",
        ));
    }

    let input = std::fs::read(request.snapshot)
        .map_err(|_| failure("SESSION_JOB_PDF_OPEN_FAILED", "Snapshot okunamadı"))?;
    if crate::incremental_save::find_xref_inconsistency(&input).is_some() {
        return Err(failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "Belgenin xref zinciri tutarsız; üzerine imza revizyonu eklenemez",
        ));
    }
    let previous = lopdf::Document::load_mem(&input)
        .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "Belge yapısı okunamadı"))?;
    if crate::lopdf_compat::was_encrypted(&previous) || previous.trailer.get(b"Encrypt").is_ok() {
        return Err(encrypted());
    }
    let fingerprint = crate::incremental_save::InputFingerprint::of(&input);
    let input_digest = sha2::Sha256::digest(&input);
    let input_len = input.len();
    let mut writer = Writer {
        incremental: IncrementalDocument::create_from(input, previous),
    };
    let tag = nonce_tag(request.nonce)?;
    let field_name =
        writer.append_signature_field(request.placeholder_bytes, &tag, request.signing_time_pdf)?;
    let mut output = Vec::new();
    writer
        .incremental
        .save_to(&mut output)
        .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "İmza revizyonu yazılamadı"))?;
    drop(writer);

    let appended = output
        .get(input_len..)
        .ok_or_else(|| failure(SIGNATURE_INPUT_UNSUPPORTED, "İmza revizyonu eklenemedi"))?;
    crate::incremental_save::validate_appended_section(&fingerprint, appended)
        .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "İmza revizyonu artımlı değil"))?;
    let byte_range = patch_byte_range(&mut output, input_len, &tag, request.placeholder_bytes)?;
    let prefix_ok = output
        .get(..input_len)
        .is_some_and(|prefix| sha2::Sha256::digest(prefix) == input_digest);
    if !prefix_ok {
        return Err(failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "İmza revizyonu snapshot baytlarını korumadı",
        ));
    }

    let path = request.job_dir.join(request.staged_name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| {
            failure(
                "SESSION_JOB_OUTPUT_WRITE_FAILED",
                "İmza hazırlık dosyası oluşturulamadı",
            )
        })?;
    file.write_all(&output)
        .and_then(|_| file.sync_all())
        .map_err(|_| {
            failure(
                "SESSION_JOB_OUTPUT_WRITE_FAILED",
                "İmza hazırlık dosyası yazılamadı",
            )
        })?;

    Ok(PreparedSignature {
        nonce: request.nonce.to_string(),
        staged_name: request.staged_name.to_string(),
        byte_range,
        field_name,
        baseline,
    })
}

fn encrypted() -> Failure {
    failure(
        SIGNATURE_ENCRYPTED_INPUT_UNSUPPORTED,
        "Şifreli ya da izin kısıtlı PDF'ler imzalanamaz",
    )
}

/// The first 16 bytes of the nonce: the unique start of the `/Contents` placeholder.
fn nonce_tag(nonce: &str) -> Result<Vec<u8>, Failure> {
    let bytes = nonce.as_bytes();
    (0..TAG_BYTES)
        .map(|index| {
            let pair = bytes.get(index * 2..index * 2 + 2)?;
            u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()
        })
        .collect::<Option<Vec<u8>>>()
        .ok_or_else(|| {
            failure(
                SIGNATURE_PROTOCOL_ERROR,
                "İmza isteğinin tek kullanımlık değeri geçersiz",
            )
        })
}

fn find_all(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Vec::new();
    }
    haystack
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(index, _)| index)
        .collect()
}

/// Locates the markers in the appended section, computes `[0 b c d]` and writes it over the
/// marker (same length, space padded).
fn patch_byte_range(
    output: &mut [u8],
    input_len: usize,
    tag: &[u8],
    placeholder_bytes: u64,
) -> Result<[u64; 4], Failure> {
    let broken = |message: &str| failure(SIGNATURE_INPUT_UNSUPPORTED, message);
    let appended = output
        .get(input_len..)
        .ok_or_else(|| broken("İmza revizyonu bulunamadı"))?;
    let marker = match find_all(appended, BYTE_RANGE_MARKER).as_slice() {
        [single] => input_len + single,
        _ => return Err(broken("ByteRange işareti tam bir kez bulunamadı")),
    };
    let mut opening = b"<".to_vec();
    opening.extend_from_slice(hex_upper(tag).as_bytes());
    let b = match find_all(appended, &opening).as_slice() {
        [single] => input_len + single,
        _ => return Err(broken("/Contents yer tutucusu tam bir kez bulunamadı")),
    };
    let digits = usize::try_from(placeholder_bytes)
        .ok()
        .and_then(|bytes| bytes.checked_mul(2))
        .ok_or_else(|| broken("İmza yer tutucusu taşıyor"))?;
    let c = b
        .checked_add(digits)
        .and_then(|end| end.checked_add(2))
        .ok_or_else(|| broken("İmza yer tutucusu taşıyor"))?;
    let gap = output
        .get(b..c)
        .ok_or_else(|| broken("/Contents yer tutucusu dosyanın dışına taşıyor"))?;
    let shape_ok = gap.starts_with(&opening)
        && gap.last() == Some(&b'>')
        && gap
            .get(opening.len()..gap.len().saturating_sub(1))
            .is_some_and(|rest| rest.iter().all(|byte| *byte == b'0'));
    if !shape_ok {
        return Err(broken("/Contents yer tutucusu beklenen biçimde değil"));
    }
    let length = output.len();
    let d = length
        .checked_sub(c)
        .ok_or_else(|| broken("ByteRange hesaplanamadı"))?;
    let value = format!("[0 {b} {c} {d}]");
    if value.len() > BYTE_RANGE_MARKER.len() || marker > b {
        return Err(broken("ByteRange işareti beklenen yerde değil"));
    }
    let mut padded = value.into_bytes();
    padded.pop();
    padded.resize(BYTE_RANGE_MARKER.len() - 1, b' ');
    padded.push(b']');
    output
        .get_mut(marker..marker + BYTE_RANGE_MARKER.len())
        .ok_or_else(|| broken("ByteRange yazılamadı"))?
        .copy_from_slice(&padded);
    let as_u64 = |value: usize| u64::try_from(value).map_err(|_| broken("ByteRange taşıyor"));
    Ok([0, as_u64(b)?, as_u64(c)?, as_u64(d)?])
}

struct Writer {
    incremental: IncrementalDocument,
}

impl Writer {
    fn object(&self, id: ObjectId) -> Result<&Object, Failure> {
        self.incremental
            .new_document
            .get_object(id)
            .or_else(|_| self.incremental.get_prev_documents().get_object(id))
            .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "Belgede eksik nesne var"))
    }

    fn resolve<'a>(&'a self, mut object: &'a Object) -> Result<&'a Object, Failure> {
        for _ in 0..MAX_FIELD_DEPTH {
            match object {
                Object::Reference(id) => object = self.object(*id)?,
                other => return Ok(other),
            }
        }
        Err(failure(
            SIGNATURE_INPUT_UNSUPPORTED,
            "Belgede çok derin referans zinciri var",
        ))
    }

    fn dict(&self, id: ObjectId) -> Result<Dictionary, Failure> {
        self.object(id)?
            .as_dict()
            .cloned()
            .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "Beklenen sözlük bulunamadı"))
    }

    /// Copies `id` into the new revision and edits it.
    fn edit(&mut self, id: ObjectId, f: impl FnOnce(&mut Dictionary)) -> Result<(), Failure> {
        self.incremental
            .opt_clone_object_to_new_document(id)
            .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "Nesne kopyalanamadı"))?;
        let dict = self
            .incremental
            .new_document
            .get_object_mut(id)
            .and_then(Object::as_dict_mut)
            .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "Nesne sözlük değil"))?;
        f(dict);
        Ok(())
    }

    /// Appends `value` to the array `key` of the dictionary `owner`. An indirect array is
    /// edited in place; an inline (or missing) one is set on the owner.
    fn append_to_array(
        &mut self,
        owner: ObjectId,
        key: &[u8],
        value: Object,
    ) -> Result<(), Failure> {
        let current = self.dict(owner)?;
        match current.get(key) {
            Ok(Object::Reference(array_id)) => {
                let array_id = *array_id;
                self.incremental
                    .opt_clone_object_to_new_document(array_id)
                    .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "Dizi kopyalanamadı"))?;
                self.incremental
                    .new_document
                    .get_object_mut(array_id)
                    .and_then(Object::as_array_mut)
                    .map_err(|_| {
                        failure(SIGNATURE_INPUT_UNSUPPORTED, "Dizi nesnesi düzenlenemedi")
                    })?
                    .push(value);
                Ok(())
            }
            Ok(Object::Array(_)) | Err(_) => self.edit(owner, |dict| {
                let mut array = match dict.get(key) {
                    Ok(Object::Array(array)) => array.clone(),
                    _ => Vec::new(),
                };
                array.push(value);
                dict.set(key.to_vec(), Object::Array(array));
            }),
            Ok(_) => Err(failure(
                SIGNATURE_INPUT_UNSUPPORTED,
                "Beklenen dizi bulunamadı",
            )),
        }
    }

    fn catalog_id(&self) -> Result<ObjectId, Failure> {
        self.incremental
            .get_prev_documents()
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
            .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "Belge kataloğu bulunamadı"))
    }

    /// The AcroForm dictionary's object id, creating an indirect AcroForm if there is none.
    /// An inline AcroForm is moved into its own object (the catalog then references it).
    fn acroform_id(&mut self) -> Result<ObjectId, Failure> {
        let catalog = self.catalog_id()?;
        let catalog_dict = self.dict(catalog)?;
        match catalog_dict.get(b"AcroForm") {
            Ok(Object::Reference(id)) => {
                let id = *id;
                self.dict(id)?;
                Ok(id)
            }
            Ok(Object::Dictionary(inline)) => {
                let inline = inline.clone();
                let id = self.incremental.new_document.add_object(inline);
                self.edit(catalog, |dict| dict.set("AcroForm", id))?;
                Ok(id)
            }
            Ok(_) => Err(failure(
                SIGNATURE_INPUT_UNSUPPORTED,
                "AcroForm bir sözlük değil",
            )),
            Err(_) => {
                let id = self
                    .incremental
                    .new_document
                    .add_object(dictionary! { "Fields" => Object::Array(Vec::new()) });
                self.edit(catalog, |dict| dict.set("AcroForm", id))?;
                Ok(id)
            }
        }
    }

    /// Top-level field names (`/T` of the `/Fields` entries).
    fn top_level_names(&self, acroform: ObjectId) -> Result<Vec<String>, Failure> {
        let dict = self.dict(acroform)?;
        let Ok(fields) = dict.get(b"Fields") else {
            return Ok(Vec::new());
        };
        let fields = self
            .resolve(fields)?
            .as_array()
            .map_err(|_| failure(SIGNATURE_INPUT_UNSUPPORTED, "/Fields bir dizi değil"))?;
        let mut names = Vec::new();
        for field in fields {
            let Ok(Object::Dictionary(field)) = self.resolve(field) else {
                continue;
            };
            if let Ok(Object::String(bytes, _)) = field.get(b"T") {
                names.push(crate::signature_verification::structure::decode_text_string(bytes));
            }
        }
        Ok(names)
    }

    fn append_signature_field(
        &mut self,
        placeholder_bytes: u64,
        tag: &[u8],
        signing_time_pdf: &str,
    ) -> Result<String, Failure> {
        let first_page = *self
            .incremental
            .get_prev_documents()
            .get_pages()
            .get(&1)
            .ok_or_else(|| failure(SIGNATURE_INPUT_UNSUPPORTED, "Belgede sayfa yok"))?;
        let acroform = self.acroform_id()?;
        let taken = self.top_level_names(acroform)?;
        let field_name = (1..=MAX_FIELD_NAME_ATTEMPTS)
            .map(|index| format!("Signature{index}"))
            .find(|name| !taken.contains(name))
            .ok_or_else(|| {
                failure(
                    SIGNATURE_INPUT_UNSUPPORTED,
                    "Boş bir imza alanı adı bulunamadı",
                )
            })?;

        let mut contents = tag.to_vec();
        let length = usize::try_from(placeholder_bytes)
            .map_err(|_| failure(SIGNATURE_PROTOCOL_ERROR, "İmza yer tutucusu taşıyor"))?;
        contents.resize(length, 0);
        let byte_range_marker = vec![
            Object::Integer(0),
            Object::Integer(1_111_111_111),
            Object::Integer(2_222_222_222),
            Object::Integer(3_333_333_333),
        ];
        let signature = self.incremental.new_document.add_object(dictionary! {
            "Type" => "Sig",
            "Filter" => "Adobe.PPKLite",
            "SubFilter" => SUB_FILTER,
            "ByteRange" => Object::Array(byte_range_marker),
            "Contents" => Object::String(contents, StringFormat::Hexadecimal),
            "M" => Object::String(signing_time_pdf.as_bytes().to_vec(), StringFormat::Literal),
        });
        let widget = self.incremental.new_document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Sig",
            "T" => Object::String(field_name.as_bytes().to_vec(), StringFormat::Literal),
            "V" => signature,
            // Invisible: zero rectangle; Print | Locked (ISO 32000-1 12.7.4.5, PAdES invisible).
            "Rect" => Object::Array(vec![Object::Integer(0); 4]),
            "F" => Object::Integer(132),
            "P" => first_page,
        });
        self.append_to_array(first_page, b"Annots", Object::Reference(widget))?;
        self.append_to_array(acroform, b"Fields", Object::Reference(widget))?;
        self.edit(acroform, |dict| dict.set("SigFlags", Object::Integer(3)))?;
        Ok(field_name)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn pdf_dates_are_checked() {
        assert!(is_pdf_date("D:20261129010203Z"));
        assert!(!is_pdf_date("D:2026112901020Z"));
        assert!(!is_pdf_date("D:20261129010203+00'00'"));
        assert!(!is_pdf_date(") /Evil (x"));
    }

    #[test]
    fn the_byte_range_is_patched_with_equal_length() {
        let input = b"%PDF-1.7\n%%EOF\n".to_vec();
        let tag = vec![0xABu8; TAG_BYTES];
        let mut output = input.clone();
        output.extend_from_slice(b"1 0 obj<</ByteRange");
        output.extend_from_slice(BYTE_RANGE_MARKER);
        output.extend_from_slice(b"/Contents<");
        output.extend_from_slice(hex_upper(&tag).as_bytes());
        output.extend(std::iter::repeat_n(
            b'0',
            (MIN_PLACEHOLDER_BYTES as usize - TAG_BYTES) * 2,
        ));
        output.extend_from_slice(b">>>endobj\n%%EOF\n");
        let before = output.len();
        let range =
            patch_byte_range(&mut output, input.len(), &tag, MIN_PLACEHOLDER_BYTES).unwrap();
        assert_eq!(output.len(), before);
        let [_, b, c, d] = range;
        assert_eq!(output[b as usize], b'<');
        assert_eq!(output[c as usize - 1], b'>');
        assert_eq!(c + d, output.len() as u64);
        assert_eq!(c - b, MIN_PLACEHOLDER_BYTES * 2 + 2);
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains(&format!("/ByteRange[0 {b} {c} {d}")));
        assert!(!text.contains("1111111111"));
    }

    #[test]
    fn markers_must_be_unique_and_in_the_appended_section() {
        let tag = vec![0xCDu8; TAG_BYTES];
        let mut placeholder = b"<".to_vec();
        placeholder.extend_from_slice(hex_upper(&tag).as_bytes());
        placeholder.extend(std::iter::repeat_n(
            b'0',
            (MIN_PLACEHOLDER_BYTES as usize - TAG_BYTES) * 2,
        ));
        placeholder.push(b'>');
        let mut twice = b"%PDF\n".to_vec();
        let input_len = twice.len();
        twice.extend_from_slice(BYTE_RANGE_MARKER);
        twice.extend_from_slice(BYTE_RANGE_MARKER);
        twice.extend_from_slice(&placeholder);
        assert!(patch_byte_range(&mut twice, input_len, &tag, MIN_PLACEHOLDER_BYTES).is_err());
        // A marker only in the snapshot part is not found.
        let mut early = BYTE_RANGE_MARKER.to_vec();
        let input_len = early.len();
        early.extend_from_slice(&placeholder);
        assert!(patch_byte_range(&mut early, input_len, &tag, MIN_PLACEHOLDER_BYTES).is_err());
    }
}
