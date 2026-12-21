//! PDF `/DSS` (Document Security Store) and `/VRI` (Validation-Related Information)
//! bounded reader and append-only incremental writer (ISO 32000-2 §12.8.4.3 / PAdES B-LT).
//!
//! Architectural note (`AGENTS.md` `lopdf` justification):
//! - PDFium exposes no API to read or write `/DSS` or `/VRI` streams.
//! - `lopdf` is strictly used for structural reading and append-only incremental
//!   serialization via `IncrementalDocument`.
//! - Every incremental write is verified against exact byte-prefix SHA-256 identity
//!   and `crate::incremental_save::validate_appended_section`, ensuring prior signatures
//!   remain intact.
//! - Encrypted inputs and inconsistent xref chains are refused fail-closed.

use super::crypto::{hex_upper, sha1_digest_non_crypto};
use lopdf::{
    dictionary, Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream, StringFormat,
};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::collections::{BTreeMap, HashMap};

pub const MAX_DSS_CERTS: usize = 256;
pub const MAX_DSS_OCSPS: usize = 256;
pub const MAX_DSS_CRLS: usize = 64;
pub const MAX_DSS_VRI_ENTRIES: usize = 256;
pub const MAX_DSS_CERT_STREAM_BYTES: usize = 64 * 1024;
pub const MAX_DSS_OCSP_STREAM_BYTES: usize = 100 * 1024;
pub const MAX_DSS_CRL_STREAM_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_DSS_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_REF_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DssError {
    #[error("failed to parse PDF structure: {0}")]
    PdfParseFailed(String),
    #[error("encrypted PDFs are not supported for incremental DSS updates")]
    EncryptedInputUnsupported,
    #[error("PDF xref chain is inconsistent; refusing incremental DSS update")]
    InconsistentXref,
    #[error("DSS resource limit exceeded: {0}")]
    ResourceLimitExceeded(String),
    #[error("incremental DSS write violated append-only invariant: {0}")]
    IncrementalInvariantViolated(String),
    #[error("invalid VRI key '{0}': must be 40 uppercase hexadecimal characters")]
    InvalidVriKey(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VriEntry {
    pub certs: Vec<Vec<u8>>,
    pub ocsps: Vec<Vec<u8>>,
    pub crls: Vec<Vec<u8>>,
    /// Optional `/TU` PDF date string representing the time of validation/update.
    pub tu: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DssStore {
    pub certs: Vec<Vec<u8>>,
    pub ocsps: Vec<Vec<u8>>,
    pub crls: Vec<Vec<u8>>,
    pub vri: BTreeMap<String, VriEntry>,
}

/// JSON-safe summary of a PDF `/DSS` store (no raw DER payloads).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DssSummary {
    pub present: bool,
    pub cert_count: usize,
    pub ocsp_count: usize,
    pub crl_count: usize,
    pub vri_keys: Vec<String>,
}

impl DssStore {
    pub fn summary(&self) -> DssSummary {
        DssSummary {
            present: true,
            cert_count: self.certs.len(),
            ocsp_count: self.ocsps.len(),
            crl_count: self.crls.len(),
            vri_keys: self.vri.keys().cloned().collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.certs.is_empty()
            && self.ocsps.is_empty()
            && self.crls.is_empty()
            && self.vri.is_empty()
    }
}

/// Computes the ISO 32000-2 §12.8.4.3 `/VRI` dictionary lookup key for a signature's
/// `/Contents` DER bytes: the 40-character uppercase hex SHA-1 digest.
///
/// NOTE: SHA-1 here is strictly the non-cryptographic PDF `/VRI` dictionary lookup key
/// mandated by ISO 32000-2 / ETSI EN 319 142-1, never a cryptographic signature/digest check.
pub fn vri_key_for_signature_contents(signature_contents_der: &[u8]) -> String {
    hex_upper(&sha1_digest_non_crypto(signature_contents_der))
}

fn is_valid_vri_key(key: &str) -> bool {
    key.len() == 40
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

/// Reads `/DSS` (and `/VRI`) from raw PDF bytes with strict memory/count bounds.
pub fn read_dss_from_bytes(pdf_bytes: &[u8]) -> Result<Option<DssStore>, DssError> {
    if pdf_bytes.len() as u64 > crate::signature_verification::limits::MAX_STRUCTURAL_INPUT_BYTES {
        return Err(DssError::ResourceLimitExceeded(
            "PDF input exceeds structural size limit".into(),
        ));
    }
    let doc = Document::load_mem(pdf_bytes)
        .map_err(|e| DssError::PdfParseFailed(format!("lopdf load_mem: {e}")))?;
    read_dss_from_document(&doc)
}

/// Reads `/DSS` (and `/VRI`) from a parsed `lopdf::Document` with strict memory/count bounds.
pub fn read_dss_from_document(doc: &Document) -> Result<Option<DssStore>, DssError> {
    let catalog = doc
        .catalog()
        .map_err(|_| DssError::PdfParseFailed("missing PDF catalog".into()))?;
    let Ok(dss_obj) = catalog.get(b"DSS") else {
        return Ok(None);
    };
    let Some(dss_dict) = resolve_dict(doc, dss_obj) else {
        return Err(DssError::PdfParseFailed("/DSS is not a dictionary".into()));
    };

    let mut total_bytes = 0usize;
    let certs = read_stream_array(
        doc,
        dss_dict.get(b"Certs").ok(),
        MAX_DSS_CERTS,
        MAX_DSS_CERT_STREAM_BYTES,
        &mut total_bytes,
    )?;
    let ocsps = read_stream_array(
        doc,
        dss_dict.get(b"OCSPs").ok(),
        MAX_DSS_OCSPS,
        MAX_DSS_OCSP_STREAM_BYTES,
        &mut total_bytes,
    )?;
    let crls = read_stream_array(
        doc,
        dss_dict.get(b"CRLs").ok(),
        MAX_DSS_CRLS,
        MAX_DSS_CRL_STREAM_BYTES,
        &mut total_bytes,
    )?;

    let mut vri = BTreeMap::new();
    if let Ok(vri_obj) = dss_dict.get(b"VRI") {
        let Some(vri_dict) = resolve_dict(doc, vri_obj) else {
            return Err(DssError::PdfParseFailed(
                "/DSS /VRI is not a dictionary".into(),
            ));
        };
        if vri_dict.len() > MAX_DSS_VRI_ENTRIES {
            return Err(DssError::ResourceLimitExceeded(
                "too many /VRI entries in /DSS".into(),
            ));
        }
        for (key_bytes, val_obj) in vri_dict.iter() {
            let key = String::from_utf8_lossy(key_bytes).into_owned();
            let Some(entry_dict) = resolve_dict(doc, val_obj) else {
                continue;
            };
            let entry_certs = read_stream_array(
                doc,
                entry_dict.get(b"Cert").ok(),
                MAX_DSS_CERTS,
                MAX_DSS_CERT_STREAM_BYTES,
                &mut total_bytes,
            )?;
            let entry_ocsps = read_stream_array(
                doc,
                entry_dict.get(b"OCSP").ok(),
                MAX_DSS_OCSPS,
                MAX_DSS_OCSP_STREAM_BYTES,
                &mut total_bytes,
            )?;
            let entry_crls = read_stream_array(
                doc,
                entry_dict.get(b"CRL").ok(),
                MAX_DSS_CRLS,
                MAX_DSS_CRL_STREAM_BYTES,
                &mut total_bytes,
            )?;
            let tu = entry_dict.get(b"TU").ok().and_then(|obj| {
                if let Object::String(raw, _) = resolve(doc, obj) {
                    Some(String::from_utf8_lossy(raw).into_owned())
                } else {
                    None
                }
            });
            vri.insert(
                key,
                VriEntry {
                    certs: entry_certs,
                    ocsps: entry_ocsps,
                    crls: entry_crls,
                    tu,
                },
            );
        }
    }

    Ok(Some(DssStore {
        certs,
        ocsps,
        crls,
        vri,
    }))
}

fn resolve<'a>(doc: &'a Document, mut obj: &'a Object) -> &'a Object {
    for _ in 0..MAX_REF_DEPTH {
        match obj {
            Object::Reference(id) => match doc.get_object(*id) {
                Ok(next) => obj = next,
                Err(_) => return obj,
            },
            _ => return obj,
        }
    }
    obj
}

fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    resolve(doc, obj).as_dict().ok()
}

fn read_stream_bytes(
    stream: &Stream,
    max_stream_bytes: usize,
    total_bytes: &mut usize,
) -> Result<Vec<u8>, DssError> {
    if stream.content.len() > max_stream_bytes.saturating_mul(2) {
        return Err(DssError::ResourceLimitExceeded(
            "compressed DSS stream exceeds safety bound".into(),
        ));
    }
    let remaining = MAX_DSS_TOTAL_BYTES.saturating_sub(*total_bytes);
    let budget = max_stream_bytes.min(remaining);
    let decoded = if stream.is_compressed() {
        stream
            .decompressed_content_with_limit(budget)
            .map_err(|err| match err {
                lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                    ..
                }) => DssError::ResourceLimitExceeded(
                    "decompressed DSS stream exceeds byte limit".into(),
                ),
                _ => DssError::PdfParseFailed("failed to decompress DSS stream".into()),
            })?
    } else {
        if stream.content.len() > budget {
            return Err(DssError::ResourceLimitExceeded(
                "DSS stream exceeds per-item or total byte limit".into(),
            ));
        }
        stream.content.clone()
    };
    if decoded.len() > max_stream_bytes {
        return Err(DssError::ResourceLimitExceeded(
            "DSS stream exceeds per-item byte limit".into(),
        ));
    }
    let new_total = total_bytes
        .checked_add(decoded.len())
        .ok_or_else(|| DssError::ResourceLimitExceeded("DSS total byte count overflow".into()))?;
    if new_total > MAX_DSS_TOTAL_BYTES {
        return Err(DssError::ResourceLimitExceeded(
            "DSS total decoded bytes exceed limit".into(),
        ));
    }
    *total_bytes = new_total;
    Ok(decoded)
}

fn read_stream_array(
    doc: &Document,
    maybe_obj: Option<&Object>,
    max_items: usize,
    max_stream_bytes: usize,
    total_bytes: &mut usize,
) -> Result<Vec<Vec<u8>>, DssError> {
    let Some(obj) = maybe_obj else {
        return Ok(Vec::new());
    };
    let Ok(array) = resolve(doc, obj).as_array() else {
        return Err(DssError::PdfParseFailed(
            "expected array in /DSS dictionary".into(),
        ));
    };
    if array.len() > max_items {
        return Err(DssError::ResourceLimitExceeded(
            "DSS stream array exceeds maximum item count".into(),
        ));
    }
    let mut items = Vec::with_capacity(array.len());
    for entry in array {
        let Object::Stream(stream) = resolve(doc, entry) else {
            return Err(DssError::PdfParseFailed(
                "expected stream object in /DSS array".into(),
            ));
        };
        items.push(read_stream_bytes(stream, max_stream_bytes, total_bytes)?);
    }
    Ok(items)
}

/// Appends an incremental update adding or merging `/DSS` (`/Certs`, `/OCSPs`, `/CRLs`,
/// `/VRI`) into the PDF catalog while preserving every prior byte verbatim.
///
/// Existing `/DSS` entries are preserved and deduplicated by SHA-256 content hash, reusing
/// existing indirect stream `ObjectId`s wherever possible.
pub fn append_dss_incremental(pdf_bytes: &[u8], update: &DssStore) -> Result<Vec<u8>, DssError> {
    if pdf_bytes.len() as u64 > crate::signature_verification::limits::MAX_STRUCTURAL_INPUT_BYTES {
        return Err(DssError::ResourceLimitExceeded(
            "PDF input exceeds structural size limit".into(),
        ));
    }
    validate_dss_update_bounds(update)?;

    if crate::incremental_save::find_xref_inconsistency(pdf_bytes).is_some() {
        return Err(DssError::InconsistentXref);
    }
    let prev_doc = Document::load_mem(pdf_bytes)
        .map_err(|e| DssError::PdfParseFailed(format!("lopdf load_mem: {e}")))?;
    if crate::lopdf_compat::was_encrypted(&prev_doc) || prev_doc.trailer.get(b"Encrypt").is_ok() {
        return Err(DssError::EncryptedInputUnsupported);
    }

    let fingerprint = crate::incremental_save::InputFingerprint::of(pdf_bytes);
    let input_digest = sha2::Sha256::digest(pdf_bytes);
    let input_len = pdf_bytes.len();

    let catalog_id = prev_doc
        .trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|_| DssError::PdfParseFailed("missing /Root catalog reference".into()))?;

    // Index existing /DSS stream ObjectIds by SHA-256 so we deduplicate & reuse them!
    let existing_index = index_existing_dss(&prev_doc)?;

    let mut incremental = IncrementalDocument::create_from(pdf_bytes.to_vec(), prev_doc);
    let mut pool = StreamPool {
        by_sha256: existing_index.by_sha256,
    };

    let cert_refs = merge_refs(
        &mut incremental,
        &mut pool,
        &existing_index.cert_refs,
        &update.certs,
        MAX_DSS_CERTS,
    )?;
    let ocsp_refs = merge_refs(
        &mut incremental,
        &mut pool,
        &existing_index.ocsp_refs,
        &update.ocsps,
        MAX_DSS_OCSPS,
    )?;
    let crl_refs = merge_refs(
        &mut incremental,
        &mut pool,
        &existing_index.crl_refs,
        &update.crls,
        MAX_DSS_CRLS,
    )?;

    // Merge /VRI entries (preserving existing keys and merging per-key Cert/OCSP/CRL arrays).
    let mut merged_vri: BTreeMap<String, ExistingVriRefs> = existing_index.vri;
    for (key, entry) in &update.vri {
        let target = merged_vri.entry(key.clone()).or_default();
        target.certs = merge_refs(
            &mut incremental,
            &mut pool,
            &target.certs,
            &entry.certs,
            MAX_DSS_CERTS,
        )?;
        target.ocsps = merge_refs(
            &mut incremental,
            &mut pool,
            &target.ocsps,
            &entry.ocsps,
            MAX_DSS_OCSPS,
        )?;
        target.crls = merge_refs(
            &mut incremental,
            &mut pool,
            &target.crls,
            &entry.crls,
            MAX_DSS_CRLS,
        )?;
        if entry.tu.is_some() {
            target.tu = entry.tu.clone();
        }
    }
    if merged_vri.len() > MAX_DSS_VRI_ENTRIES {
        return Err(DssError::ResourceLimitExceeded(
            "merged /VRI entry count exceeds limit".into(),
        ));
    }

    let mut dss_dict = Dictionary::new();
    if !cert_refs.is_empty() {
        dss_dict.set(
            "Certs",
            Object::Array(cert_refs.into_iter().map(Object::Reference).collect()),
        );
    }
    if !ocsp_refs.is_empty() {
        dss_dict.set(
            "OCSPs",
            Object::Array(ocsp_refs.into_iter().map(Object::Reference).collect()),
        );
    }
    if !crl_refs.is_empty() {
        dss_dict.set(
            "CRLs",
            Object::Array(crl_refs.into_iter().map(Object::Reference).collect()),
        );
    }
    if !merged_vri.is_empty() {
        let mut vri_dict = Dictionary::new();
        for (key, refs) in merged_vri {
            let mut entry_dict = Dictionary::new();
            if !refs.certs.is_empty() {
                entry_dict.set(
                    "Cert",
                    Object::Array(refs.certs.into_iter().map(Object::Reference).collect()),
                );
            }
            if !refs.ocsps.is_empty() {
                entry_dict.set(
                    "OCSP",
                    Object::Array(refs.ocsps.into_iter().map(Object::Reference).collect()),
                );
            }
            if !refs.crls.is_empty() {
                entry_dict.set(
                    "CRL",
                    Object::Array(refs.crls.into_iter().map(Object::Reference).collect()),
                );
            }
            if let Some(tu) = refs.tu {
                entry_dict.set("TU", Object::String(tu.into_bytes(), StringFormat::Literal));
            }
            let entry_id = incremental.new_document.add_object(entry_dict);
            vri_dict.set(key.into_bytes(), Object::Reference(entry_id));
        }
        let vri_id = incremental.new_document.add_object(vri_dict);
        dss_dict.set("VRI", Object::Reference(vri_id));
    }

    let dss_id = incremental.new_document.add_object(dss_dict);
    incremental
        .opt_clone_object_to_new_document(catalog_id)
        .map_err(|_| DssError::PdfParseFailed("failed to clone catalog for DSS update".into()))?;
    let catalog_dict = incremental
        .new_document
        .get_object_mut(catalog_id)
        .and_then(Object::as_dict_mut)
        .map_err(|_| DssError::PdfParseFailed("catalog object is not a dictionary".into()))?;
    catalog_dict.set("DSS", Object::Reference(dss_id));

    let mut output = Vec::new();
    incremental
        .save_to(&mut output)
        .map_err(|e| DssError::PdfParseFailed(format!("failed to save incremental DSS: {e}")))?;

    let appended = output.get(input_len..).ok_or_else(|| {
        DssError::IncrementalInvariantViolated("output shorter than input".into())
    })?;
    crate::incremental_save::validate_appended_section(&fingerprint, appended).map_err(|e| {
        DssError::IncrementalInvariantViolated(format!("append-only check failed: {}", e.detail))
    })?;
    let prefix_ok = output
        .get(..input_len)
        .is_some_and(|prefix| sha2::Sha256::digest(prefix) == input_digest);
    if !prefix_ok {
        return Err(DssError::IncrementalInvariantViolated(
            "prefix bytes were modified during incremental DSS write".into(),
        ));
    }

    Ok(output)
}

fn validate_dss_update_bounds(update: &DssStore) -> Result<(), DssError> {
    if update.certs.len() > MAX_DSS_CERTS {
        return Err(DssError::ResourceLimitExceeded("too many certs".into()));
    }
    if update.ocsps.len() > MAX_DSS_OCSPS {
        return Err(DssError::ResourceLimitExceeded("too many OCSPs".into()));
    }
    if update.crls.len() > MAX_DSS_CRLS {
        return Err(DssError::ResourceLimitExceeded("too many CRLs".into()));
    }
    if update.vri.len() > MAX_DSS_VRI_ENTRIES {
        return Err(DssError::ResourceLimitExceeded(
            "too many VRI entries".into(),
        ));
    }
    let mut total = 0usize;
    for c in &update.certs {
        if c.len() > MAX_DSS_CERT_STREAM_BYTES {
            return Err(DssError::ResourceLimitExceeded(
                "cert exceeds byte limit".into(),
            ));
        }
        total = total.saturating_add(c.len());
    }
    for o in &update.ocsps {
        if o.len() > MAX_DSS_OCSP_STREAM_BYTES {
            return Err(DssError::ResourceLimitExceeded(
                "OCSP exceeds byte limit".into(),
            ));
        }
        total = total.saturating_add(o.len());
    }
    for crl in &update.crls {
        if crl.len() > MAX_DSS_CRL_STREAM_BYTES {
            return Err(DssError::ResourceLimitExceeded(
                "CRL exceeds byte limit".into(),
            ));
        }
        total = total.saturating_add(crl.len());
    }
    for (key, entry) in &update.vri {
        if !is_valid_vri_key(key) {
            return Err(DssError::InvalidVriKey(key.clone()));
        }
        for c in &entry.certs {
            if c.len() > MAX_DSS_CERT_STREAM_BYTES {
                return Err(DssError::ResourceLimitExceeded(
                    "VRI cert exceeds byte limit".into(),
                ));
            }
            total = total.saturating_add(c.len());
        }
        for o in &entry.ocsps {
            if o.len() > MAX_DSS_OCSP_STREAM_BYTES {
                return Err(DssError::ResourceLimitExceeded(
                    "VRI OCSP exceeds byte limit".into(),
                ));
            }
            total = total.saturating_add(o.len());
        }
        for crl in &entry.crls {
            if crl.len() > MAX_DSS_CRL_STREAM_BYTES {
                return Err(DssError::ResourceLimitExceeded(
                    "VRI CRL exceeds byte limit".into(),
                ));
            }
            total = total.saturating_add(crl.len());
        }
    }
    if total > MAX_DSS_TOTAL_BYTES {
        return Err(DssError::ResourceLimitExceeded(
            "DSS update total bytes exceed limit".into(),
        ));
    }
    Ok(())
}

struct StreamPool {
    by_sha256: HashMap<[u8; 32], ObjectId>,
}

impl StreamPool {
    fn intern(&mut self, incremental: &mut IncrementalDocument, bytes: &[u8]) -> ObjectId {
        let hash: [u8; 32] = sha2::Sha256::digest(bytes).into();
        if let Some(&existing_id) = self.by_sha256.get(&hash) {
            return existing_id;
        }
        let stream = Stream::new(dictionary! {}, bytes.to_vec());
        let id = incremental.new_document.add_object(stream);
        self.by_sha256.insert(hash, id);
        id
    }
}

fn merge_refs(
    incremental: &mut IncrementalDocument,
    pool: &mut StreamPool,
    existing: &[ObjectId],
    additions: &[Vec<u8>],
    max_items: usize,
) -> Result<Vec<ObjectId>, DssError> {
    let mut merged: Vec<ObjectId> = Vec::with_capacity(existing.len() + additions.len());
    for &id in existing {
        if !merged.contains(&id) {
            merged.push(id);
        }
    }
    for bytes in additions {
        let id = pool.intern(incremental, bytes);
        if !merged.contains(&id) {
            merged.push(id);
        }
    }
    if merged.len() > max_items {
        return Err(DssError::ResourceLimitExceeded(
            "merged DSS array exceeds item count limit".into(),
        ));
    }
    Ok(merged)
}

#[derive(Default)]
struct ExistingVriRefs {
    certs: Vec<ObjectId>,
    ocsps: Vec<ObjectId>,
    crls: Vec<ObjectId>,
    tu: Option<String>,
}

#[derive(Default)]
struct ExistingDssIndex {
    by_sha256: HashMap<[u8; 32], ObjectId>,
    cert_refs: Vec<ObjectId>,
    ocsp_refs: Vec<ObjectId>,
    crl_refs: Vec<ObjectId>,
    vri: BTreeMap<String, ExistingVriRefs>,
}

fn index_existing_dss(doc: &Document) -> Result<ExistingDssIndex, DssError> {
    let mut index = ExistingDssIndex::default();
    let Ok(catalog) = doc.catalog() else {
        return Ok(index);
    };
    let Ok(dss_obj) = catalog.get(b"DSS") else {
        return Ok(index);
    };
    let Some(dss_dict) = resolve_dict(doc, dss_obj) else {
        return Err(DssError::PdfParseFailed(
            "existing /DSS is not a dictionary".into(),
        ));
    };

    let mut total_bytes = 0usize;
    index.cert_refs = index_stream_array(
        doc,
        dss_dict.get(b"Certs").ok(),
        MAX_DSS_CERTS,
        MAX_DSS_CERT_STREAM_BYTES,
        &mut total_bytes,
        &mut index.by_sha256,
    )?;
    index.ocsp_refs = index_stream_array(
        doc,
        dss_dict.get(b"OCSPs").ok(),
        MAX_DSS_OCSPS,
        MAX_DSS_OCSP_STREAM_BYTES,
        &mut total_bytes,
        &mut index.by_sha256,
    )?;
    index.crl_refs = index_stream_array(
        doc,
        dss_dict.get(b"CRLs").ok(),
        MAX_DSS_CRLS,
        MAX_DSS_CRL_STREAM_BYTES,
        &mut total_bytes,
        &mut index.by_sha256,
    )?;

    if let Ok(vri_obj) = dss_dict.get(b"VRI") {
        if let Some(vri_dict) = resolve_dict(doc, vri_obj) {
            if vri_dict.len() > MAX_DSS_VRI_ENTRIES {
                return Err(DssError::ResourceLimitExceeded(
                    "existing /VRI exceeds entry limit".into(),
                ));
            }
            for (key_bytes, val_obj) in vri_dict.iter() {
                let key = String::from_utf8_lossy(key_bytes).into_owned();
                let Some(entry_dict) = resolve_dict(doc, val_obj) else {
                    continue;
                };
                let certs = index_stream_array(
                    doc,
                    entry_dict.get(b"Cert").ok(),
                    MAX_DSS_CERTS,
                    MAX_DSS_CERT_STREAM_BYTES,
                    &mut total_bytes,
                    &mut index.by_sha256,
                )?;
                let ocsps = index_stream_array(
                    doc,
                    entry_dict.get(b"OCSP").ok(),
                    MAX_DSS_OCSPS,
                    MAX_DSS_OCSP_STREAM_BYTES,
                    &mut total_bytes,
                    &mut index.by_sha256,
                )?;
                let crls = index_stream_array(
                    doc,
                    entry_dict.get(b"CRL").ok(),
                    MAX_DSS_CRLS,
                    MAX_DSS_CRL_STREAM_BYTES,
                    &mut total_bytes,
                    &mut index.by_sha256,
                )?;
                let tu = entry_dict.get(b"TU").ok().and_then(|obj| {
                    if let Object::String(raw, _) = resolve(doc, obj) {
                        Some(String::from_utf8_lossy(raw).into_owned())
                    } else {
                        None
                    }
                });
                index.vri.insert(
                    key,
                    ExistingVriRefs {
                        certs,
                        ocsps,
                        crls,
                        tu,
                    },
                );
            }
        }
    }

    Ok(index)
}

fn index_stream_array(
    doc: &Document,
    maybe_obj: Option<&Object>,
    max_items: usize,
    max_stream_bytes: usize,
    total_bytes: &mut usize,
    by_sha256: &mut HashMap<[u8; 32], ObjectId>,
) -> Result<Vec<ObjectId>, DssError> {
    let Some(obj) = maybe_obj else {
        return Ok(Vec::new());
    };
    let Ok(array) = resolve(doc, obj).as_array() else {
        return Err(DssError::PdfParseFailed(
            "expected array in existing /DSS".into(),
        ));
    };
    if array.len() > max_items {
        return Err(DssError::ResourceLimitExceeded(
            "existing /DSS array exceeds item limit".into(),
        ));
    }
    let mut ids = Vec::with_capacity(array.len());
    for entry in array {
        let Object::Reference(id) = entry else {
            return Err(DssError::PdfParseFailed(
                "existing /DSS stream entry must be an indirect reference".into(),
            ));
        };
        let Object::Stream(stream) = resolve(doc, entry) else {
            return Err(DssError::PdfParseFailed(
                "existing /DSS entry is not a stream".into(),
            ));
        };
        let bytes = read_stream_bytes(stream, max_stream_bytes, total_bytes)?;
        let hash: [u8; 32] = sha2::Sha256::digest(&bytes).into();
        let canonical_id = *by_sha256.entry(hash).or_insert(*id);
        if !ids.contains(&canonical_id) {
            ids.push(canonical_id);
        }
    }
    Ok(ids)
}
