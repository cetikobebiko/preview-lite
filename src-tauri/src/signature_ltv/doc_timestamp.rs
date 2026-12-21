//! PDF `/DocTimeStamp` (PAdES B-LTA archive timestamp) incremental prepare, finalize,
//! and offline verification (ISO 32000-2 §12.8.5 / ETSI EN 319 142-1 §5.4.3).
//!
//! Architectural note (`AGENTS.md` `lopdf` justification):
//! - PDFium cannot write a `/DocTimeStamp` dictionary with a fixed-width `/ByteRange`
//!   and hex `/Contents` placeholder without rewriting prior objects.
//! - `prepare_doc_timestamp` uses `lopdf::IncrementalDocument::create_from` and verifies
//!   exact prefix byte equality + `validate_appended_section`, preserving every prior
//!   signature and `/DSS` revision verbatim.
//! - `finalize_doc_timestamp` cryptographically verifies the RFC 3161 `timeStampToken`
//!   against the ByteRange digest BEFORE splicing it into `/Contents`.
//! - `verify_doc_timestamps_offline` verifies existing `/DocTimeStamp` dictionaries
//!   completely offline (ByteRange arithmetic, revision boundary, ByteRange digest,
//!   and RFC 3161 `TSTInfo` + CMS signature verification).

use super::crypto::{hex_upper, LtvDigestAlgorithm};
use super::tsp::{
    verify_timestamp_token, verify_timestamp_token_against_digest, TspError, VerifiedTimestampToken,
};
use crate::signature_verification::byte_range::{check_arithmetic, read_contents_gap};
use crate::signature_verification::limits::{MAX_CONTENTS_BYTES, MAX_REVISIONS};
use crate::signature_verification::revisions::scan_revisions;
use crate::signature_verification::structure::read_structure;
use lopdf::{
    dictionary, Dictionary, Document, IncrementalDocument, Object, ObjectId, StringFormat,
};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::io::Cursor;

pub const DOC_TIMESTAMP_SUB_FILTER: &str = "ETSI.RFC3161";
pub const DEFAULT_DOC_TIMESTAMP_PLACEHOLDER_BYTES: u64 = 16 * 1024;
pub const MIN_DOC_TIMESTAMP_PLACEHOLDER_BYTES: u64 = 4 * 1024;
pub const MAX_DOC_TIMESTAMP_PLACEHOLDER_BYTES: u64 = 128 * 1024;

const BYTE_RANGE_MARKER: &[u8] = b"[0 1111111111 2222222222 3333333333]";
const TAG_BYTES: usize = 16;
const MAX_FIELD_DEPTH: usize = 32;
const MAX_FIELD_NAME_ATTEMPTS: u32 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocTimestampError {
    #[error("placeholder size {size} is outside allowed bounds ({min}..={max})")]
    InvalidPlaceholderSize { size: u64, min: u64, max: u64 },
    #[error("encrypted PDFs are not supported for /DocTimeStamp")]
    EncryptedInputUnsupported,
    #[error("PDF xref chain is inconsistent; refusing incremental /DocTimeStamp")]
    InconsistentXref,
    #[error("failed to parse or construct PDF structure: {0}")]
    PdfStructureError(String),
    #[error("incremental /DocTimeStamp violated append-only invariant: {0}")]
    IncrementalInvariantViolated(String),
    #[error(
        "timestamp token ({required_bytes} bytes) exceeds placeholder ({available_bytes} bytes)"
    )]
    PlaceholderTooSmall {
        required_bytes: u64,
        available_bytes: u64,
    },
    #[error("RFC 3161 timestamp token verification failed: {0}")]
    TimestampVerificationFailed(#[from] TspError),
    #[error("ByteRange validation failed: {0}")]
    ByteRangeInvalid(String),
}

#[derive(Debug, Clone)]
pub struct PreparedDocTimestamp {
    pub staged_pdf: Vec<u8>,
    pub byte_range: [u64; 4],
    pub field_name: String,
    pub placeholder_bytes: u64,
    pub digest_algorithm: LtvDigestAlgorithm,
    pub byte_range_digest: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDocTimestamp {
    pub field_name: Option<String>,
    pub byte_range: [u64; 4],
    pub covers_full_revision: bool,
    pub token: VerifiedTimestampToken,
}

/// Prepares an incremental `/DocTimeStamp` revision (`/Type /DocTimeStamp`,
/// `/Filter /Adobe.PPKLite`, `/SubFilter /ETSI.RFC3161`, fixed-width `/ByteRange`,
/// tagged hex `/Contents` placeholder) preserving all prior signed bytes and `/DSS`.
pub fn prepare_doc_timestamp(
    pdf_bytes: &[u8],
    digest_alg: LtvDigestAlgorithm,
    placeholder_bytes: u64,
) -> Result<PreparedDocTimestamp, DocTimestampError> {
    if !(MIN_DOC_TIMESTAMP_PLACEHOLDER_BYTES..=MAX_DOC_TIMESTAMP_PLACEHOLDER_BYTES)
        .contains(&placeholder_bytes)
    {
        return Err(DocTimestampError::InvalidPlaceholderSize {
            size: placeholder_bytes,
            min: MIN_DOC_TIMESTAMP_PLACEHOLDER_BYTES,
            max: MAX_DOC_TIMESTAMP_PLACEHOLDER_BYTES,
        });
    }
    if crate::incremental_save::find_xref_inconsistency(pdf_bytes).is_some() {
        return Err(DocTimestampError::InconsistentXref);
    }
    let prev_doc = Document::load_mem(pdf_bytes)
        .map_err(|e| DocTimestampError::PdfStructureError(format!("lopdf load_mem: {e}")))?;
    if crate::lopdf_compat::was_encrypted(&prev_doc) || prev_doc.trailer.get(b"Encrypt").is_ok() {
        return Err(DocTimestampError::EncryptedInputUnsupported);
    }

    let fingerprint = crate::incremental_save::InputFingerprint::of(pdf_bytes);
    let input_digest = sha2::Sha256::digest(pdf_bytes);
    let input_len = pdf_bytes.len();

    let tag = uuid::Uuid::new_v4().as_bytes().to_vec();
    let mut writer = DocTsWriter {
        incremental: IncrementalDocument::create_from(pdf_bytes.to_vec(), prev_doc),
    };
    let field_name = writer.append_doc_timestamp_field(placeholder_bytes, &tag)?;

    let mut output = Vec::new();
    writer
        .incremental
        .save_to(&mut output)
        .map_err(|e| DocTimestampError::PdfStructureError(format!("save_to failed: {e}")))?;

    let appended = output.get(input_len..).ok_or_else(|| {
        DocTimestampError::IncrementalInvariantViolated("output shorter than input".into())
    })?;
    crate::incremental_save::validate_appended_section(&fingerprint, appended).map_err(|e| {
        DocTimestampError::IncrementalInvariantViolated(format!(
            "append-only check failed: {}",
            e.detail
        ))
    })?;

    let byte_range = patch_byte_range(&mut output, input_len, &tag, placeholder_bytes)?;

    let prefix_ok = output
        .get(..input_len)
        .is_some_and(|prefix| sha2::Sha256::digest(prefix) == input_digest);
    if !prefix_ok {
        return Err(DocTimestampError::IncrementalInvariantViolated(
            "prefix bytes changed during /DocTimeStamp prepare".into(),
        ));
    }

    let byte_range_digest = compute_byte_range_digest(&output, byte_range, digest_alg)?;

    Ok(PreparedDocTimestamp {
        staged_pdf: output,
        byte_range,
        field_name,
        placeholder_bytes,
        digest_algorithm: digest_alg,
        byte_range_digest,
    })
}

/// Verifies `timestamp_token_der` against `prepared.byte_range_digest` (and `expected_nonce`)
/// and splices the verified RFC 3161 `timeStampToken` DER into the `/Contents` hex gap.
pub fn finalize_doc_timestamp(
    prepared: &PreparedDocTimestamp,
    timestamp_token_der: &[u8],
    expected_nonce: Option<u64>,
) -> Result<(Vec<u8>, VerifiedTimestampToken), DocTimestampError> {
    let verified = verify_timestamp_token_against_digest(
        timestamp_token_der,
        &prepared.byte_range_digest,
        prepared.digest_algorithm,
        expected_nonce,
    )?;

    let token_len = u64::try_from(timestamp_token_der.len()).unwrap_or(u64::MAX);
    if token_len > prepared.placeholder_bytes {
        return Err(DocTimestampError::PlaceholderTooSmall {
            required_bytes: token_len,
            available_bytes: prepared.placeholder_bytes,
        });
    }

    let [a, b, c, d] = prepared.byte_range;
    let total_len = u64::try_from(prepared.staged_pdf.len()).unwrap_or(0);
    if a != 0 || b >= c || c.saturating_add(d) != total_len {
        return Err(DocTimestampError::ByteRangeInvalid(
            "prepared ByteRange is inconsistent with staged PDF length".into(),
        ));
    }
    let b_idx = usize::try_from(b)
        .map_err(|_| DocTimestampError::ByteRangeInvalid("offset overflow".into()))?;
    let c_idx = usize::try_from(c)
        .map_err(|_| DocTimestampError::ByteRangeInvalid("offset overflow".into()))?;

    let mut finalized = prepared.staged_pdf.clone();
    if finalized.get(b_idx) != Some(&b'<') || finalized.get(c_idx.saturating_sub(1)) != Some(&b'>')
    {
        return Err(DocTimestampError::ByteRangeInvalid(
            "staged /Contents gap delimiters missing".into(),
        ));
    }

    let hex_token = hex_upper(timestamp_token_der);
    let inner = finalized
        .get_mut(b_idx + 1..c_idx - 1)
        .ok_or_else(|| DocTimestampError::ByteRangeInvalid("invalid /Contents gap slice".into()))?;
    if hex_token.len() > inner.len() {
        return Err(DocTimestampError::PlaceholderTooSmall {
            required_bytes: token_len,
            available_bytes: prepared.placeholder_bytes,
        });
    }
    inner.fill(b'0');
    inner[..hex_token.len()].copy_from_slice(hex_token.as_bytes());

    Ok((finalized, verified))
}

/// Verifies a single `/DocTimeStamp` entry offline given its `/ByteRange` and `/Contents` bytes.
pub fn verify_single_doc_timestamp_offline(
    pdf_bytes: &[u8],
    byte_range: &[i64],
    contents_der: &[u8],
) -> Result<(VerifiedTimestampToken, [u64; 4], bool), DocTimestampError> {
    let file_len = u64::try_from(pdf_bytes.len()).unwrap_or(0);
    let checked = check_arithmetic(byte_range, file_len)
        .map_err(|v| DocTimestampError::ByteRangeInvalid(v.message().to_string()))?;

    let mut cursor = Cursor::new(pdf_bytes);
    let gap_bytes = read_contents_gap(&mut cursor, &checked, MAX_CONTENTS_BYTES)
        .map_err(|v| DocTimestampError::ByteRangeInvalid(v.message().to_string()))?;
    if gap_bytes != contents_der {
        return Err(DocTimestampError::ByteRangeInvalid(
            "decoded ByteRange gap does not match /Contents".into(),
        ));
    }

    let revisions = scan_revisions(&mut cursor, file_len, MAX_REVISIONS)
        .map_err(|_| DocTimestampError::PdfStructureError("revision scan failed".into()))?;
    let covers_full_revision = revisions.index_ending_at(checked.covered_end()).is_some();

    let range_arr = [
        checked.first.0,
        checked.first.1,
        checked.second.0,
        checked.second.1,
    ];
    let covered_bytes = collect_covered_bytes(pdf_bytes, range_arr)?;
    let token = verify_timestamp_token(contents_der, &covered_bytes, None)?;

    Ok((token, range_arr, covers_full_revision))
}

/// Discovers and verifies all `/DocTimeStamp` dictionaries in `pdf_bytes` completely offline.
pub fn verify_doc_timestamps_offline(
    pdf_bytes: &[u8],
) -> Result<Vec<VerifiedDocTimestamp>, DocTimestampError> {
    let structure = read_structure(pdf_bytes, None)
        .map_err(|e| DocTimestampError::PdfStructureError(format!("read_structure: {e:?}")))?;

    let mut results = Vec::new();
    let all_sigs = structure.signed.iter().chain(structure.unreferenced.iter());
    for sig in all_sigs {
        if !sig.is_document_timestamp {
            continue;
        }
        if sig.has_duplicate_byte_range || sig.has_duplicate_contents {
            return Err(DocTimestampError::ByteRangeInvalid(
                "duplicate /ByteRange or /Contents in /DocTimeStamp dictionary".into(),
            ));
        }
        let br = sig
            .byte_range
            .as_deref()
            .ok_or_else(|| DocTimestampError::ByteRangeInvalid("missing /ByteRange".into()))?;
        let contents = sig
            .contents
            .as_deref()
            .ok_or_else(|| DocTimestampError::ByteRangeInvalid("missing /Contents".into()))?;

        let (token, byte_range, covers_full_revision) =
            verify_single_doc_timestamp_offline(pdf_bytes, br, contents)?;
        results.push(VerifiedDocTimestamp {
            field_name: sig.field_name.clone(),
            byte_range,
            covers_full_revision,
            token,
        });
    }
    Ok(results)
}

fn collect_covered_bytes(
    pdf_bytes: &[u8],
    byte_range: [u64; 4],
) -> Result<Vec<u8>, DocTimestampError> {
    let [a, b, c, d] = byte_range;
    let a_end = usize::try_from(a.checked_add(b).ok_or_else(|| {
        DocTimestampError::ByteRangeInvalid("ByteRange arithmetic overflow".into())
    })?)
    .map_err(|_| DocTimestampError::ByteRangeInvalid("offset overflow".into()))?;
    let a_start = usize::try_from(a)
        .map_err(|_| DocTimestampError::ByteRangeInvalid("offset overflow".into()))?;
    let c_start = usize::try_from(c)
        .map_err(|_| DocTimestampError::ByteRangeInvalid("offset overflow".into()))?;
    let c_end = usize::try_from(c.checked_add(d).ok_or_else(|| {
        DocTimestampError::ByteRangeInvalid("ByteRange arithmetic overflow".into())
    })?)
    .map_err(|_| DocTimestampError::ByteRangeInvalid("offset overflow".into()))?;

    let first = pdf_bytes
        .get(a_start..a_end)
        .ok_or_else(|| DocTimestampError::ByteRangeInvalid("first range out of bounds".into()))?;
    let second = pdf_bytes
        .get(c_start..c_end)
        .ok_or_else(|| DocTimestampError::ByteRangeInvalid("second range out of bounds".into()))?;
    let mut covered = Vec::with_capacity(first.len() + second.len());
    covered.extend_from_slice(first);
    covered.extend_from_slice(second);
    Ok(covered)
}

fn compute_byte_range_digest(
    pdf_bytes: &[u8],
    byte_range: [u64; 4],
    digest_alg: LtvDigestAlgorithm,
) -> Result<Vec<u8>, DocTimestampError> {
    let covered = collect_covered_bytes(pdf_bytes, byte_range)?;
    Ok(digest_alg.hash(&covered))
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

fn patch_byte_range(
    output: &mut [u8],
    input_len: usize,
    tag: &[u8],
    placeholder_bytes: u64,
) -> Result<[u64; 4], DocTimestampError> {
    let appended = output
        .get(input_len..)
        .ok_or_else(|| DocTimestampError::PdfStructureError("missing appended section".into()))?;
    let marker = match find_all(appended, BYTE_RANGE_MARKER).as_slice() {
        [single] => input_len + single,
        _ => {
            return Err(DocTimestampError::PdfStructureError(
                "ByteRange marker not found uniquely in appended section".into(),
            ));
        }
    };
    let mut opening = b"<".to_vec();
    opening.extend_from_slice(hex_upper(tag).as_bytes());
    let b = match find_all(appended, &opening).as_slice() {
        [single] => input_len + single,
        _ => {
            return Err(DocTimestampError::PdfStructureError(
                "/Contents placeholder not found uniquely in appended section".into(),
            ));
        }
    };
    let digits = usize::try_from(placeholder_bytes)
        .ok()
        .and_then(|bytes| bytes.checked_mul(2))
        .ok_or_else(|| DocTimestampError::PdfStructureError("placeholder size overflow".into()))?;
    let c = b
        .checked_add(digits)
        .and_then(|end| end.checked_add(2))
        .ok_or_else(|| {
            DocTimestampError::PdfStructureError("placeholder offset overflow".into())
        })?;
    let gap = output.get(b..c).ok_or_else(|| {
        DocTimestampError::PdfStructureError("/Contents gap out of bounds".into())
    })?;
    let shape_ok = gap.starts_with(&opening)
        && gap.last() == Some(&b'>')
        && gap
            .get(opening.len()..gap.len().saturating_sub(1))
            .is_some_and(|rest| rest.iter().all(|byte| *byte == b'0'));
    if !shape_ok {
        return Err(DocTimestampError::PdfStructureError(
            "/Contents placeholder shape mismatch".into(),
        ));
    }
    let d = output
        .len()
        .checked_sub(c)
        .ok_or_else(|| DocTimestampError::PdfStructureError("ByteRange tail underflow".into()))?;
    let value = format!("[0 {b} {c} {d}]");
    if value.len() > BYTE_RANGE_MARKER.len() || marker > b {
        return Err(DocTimestampError::PdfStructureError(
            "ByteRange marker cannot fit patched values".into(),
        ));
    }
    let mut padded = value.into_bytes();
    padded.pop();
    padded.resize(BYTE_RANGE_MARKER.len() - 1, b' ');
    padded.push(b']');
    output
        .get_mut(marker..marker + BYTE_RANGE_MARKER.len())
        .ok_or_else(|| DocTimestampError::PdfStructureError("failed to patch ByteRange".into()))?
        .copy_from_slice(&padded);
    let as_u64 = |v: usize| {
        u64::try_from(v)
            .map_err(|_| DocTimestampError::PdfStructureError("ByteRange integer overflow".into()))
    };
    Ok([0, as_u64(b)?, as_u64(c)?, as_u64(d)?])
}

struct DocTsWriter {
    incremental: IncrementalDocument,
}

impl DocTsWriter {
    fn object(&self, id: ObjectId) -> Result<&Object, DocTimestampError> {
        self.incremental
            .new_document
            .get_object(id)
            .or_else(|_| self.incremental.get_prev_documents().get_object(id))
            .map_err(|_| DocTimestampError::PdfStructureError("missing PDF object".into()))
    }

    fn resolve<'a>(&'a self, mut object: &'a Object) -> Result<&'a Object, DocTimestampError> {
        for _ in 0..MAX_FIELD_DEPTH {
            match object {
                Object::Reference(id) => object = self.object(*id)?,
                other => return Ok(other),
            }
        }
        Err(DocTimestampError::PdfStructureError(
            "reference chain too deep".into(),
        ))
    }

    fn dict(&self, id: ObjectId) -> Result<Dictionary, DocTimestampError> {
        self.object(id)?
            .as_dict()
            .cloned()
            .map_err(|_| DocTimestampError::PdfStructureError("expected dictionary".into()))
    }

    fn edit(
        &mut self,
        id: ObjectId,
        f: impl FnOnce(&mut Dictionary),
    ) -> Result<(), DocTimestampError> {
        self.incremental
            .opt_clone_object_to_new_document(id)
            .map_err(|_| DocTimestampError::PdfStructureError("cannot clone object".into()))?;
        let dict = self
            .incremental
            .new_document
            .get_object_mut(id)
            .and_then(Object::as_dict_mut)
            .map_err(|_| {
                DocTimestampError::PdfStructureError("object is not a dictionary".into())
            })?;
        f(dict);
        Ok(())
    }

    fn append_to_array(
        &mut self,
        owner: ObjectId,
        key: &[u8],
        value: Object,
    ) -> Result<(), DocTimestampError> {
        let current = self.dict(owner)?;
        match current.get(key) {
            Ok(Object::Reference(array_id)) => {
                let array_id = *array_id;
                self.incremental
                    .opt_clone_object_to_new_document(array_id)
                    .map_err(|_| {
                        DocTimestampError::PdfStructureError("cannot clone array".into())
                    })?;
                self.incremental
                    .new_document
                    .get_object_mut(array_id)
                    .and_then(Object::as_array_mut)
                    .map_err(|_| {
                        DocTimestampError::PdfStructureError("object is not an array".into())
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
            Ok(_) => Err(DocTimestampError::PdfStructureError(
                "expected array entry".into(),
            )),
        }
    }

    fn catalog_id(&self) -> Result<ObjectId, DocTimestampError> {
        self.incremental
            .get_prev_documents()
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
            .map_err(|_| DocTimestampError::PdfStructureError("missing /Root".into()))
    }

    fn acroform_id(&mut self) -> Result<ObjectId, DocTimestampError> {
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
            Ok(_) => Err(DocTimestampError::PdfStructureError(
                "/AcroForm is not a dictionary".into(),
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

    fn top_level_names(&self, acroform: ObjectId) -> Result<Vec<String>, DocTimestampError> {
        let dict = self.dict(acroform)?;
        let Ok(fields) = dict.get(b"Fields") else {
            return Ok(Vec::new());
        };
        let fields = self
            .resolve(fields)?
            .as_array()
            .map_err(|_| DocTimestampError::PdfStructureError("/Fields is not an array".into()))?;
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

    fn append_doc_timestamp_field(
        &mut self,
        placeholder_bytes: u64,
        tag: &[u8],
    ) -> Result<String, DocTimestampError> {
        let first_page = *self
            .incremental
            .get_prev_documents()
            .get_pages()
            .get(&1)
            .ok_or_else(|| DocTimestampError::PdfStructureError("PDF has no pages".into()))?;
        let acroform = self.acroform_id()?;
        let taken = self.top_level_names(acroform)?;
        let field_name = (1..=MAX_FIELD_NAME_ATTEMPTS)
            .map(|index| format!("DocTimeStamp{index}"))
            .find(|name| !taken.contains(name))
            .ok_or_else(|| {
                DocTimestampError::PdfStructureError("no available DocTimeStamp field name".into())
            })?;

        let mut contents = tag.get(..TAG_BYTES).unwrap_or(tag).to_vec();
        let length = usize::try_from(placeholder_bytes)
            .map_err(|_| DocTimestampError::PdfStructureError("placeholder overflow".into()))?;
        contents.resize(length, 0);

        let byte_range_marker = vec![
            Object::Integer(0),
            Object::Integer(1_111_111_111),
            Object::Integer(2_222_222_222),
            Object::Integer(3_333_333_333),
        ];
        let sig_dict = self.incremental.new_document.add_object(dictionary! {
            "Type" => "DocTimeStamp",
            "Filter" => "Adobe.PPKLite",
            "SubFilter" => DOC_TIMESTAMP_SUB_FILTER,
            "ByteRange" => Object::Array(byte_range_marker),
            "Contents" => Object::String(contents, StringFormat::Hexadecimal),
        });
        let widget = self.incremental.new_document.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Sig",
            "T" => Object::String(field_name.as_bytes().to_vec(), StringFormat::Literal),
            "V" => sig_dict,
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
