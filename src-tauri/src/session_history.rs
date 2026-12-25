//! Delta-based in-session undo/redo history and persistent saved-document history.
//!
//! Each [`HistoryStep`] is a self-contained reversible edge between two consecutive
//! working PDF states (`prev` <-> `next`):
//! - [`HistoryStepPayload::AppendDelta`] stores only the appended tail bytes
//!   (`working_next[prev_len..next_len]`) when `working_next` is a strict byte-for-byte
//!   prefix extension of `working_prev`. Undo slices `working[..prev_len]` and Redo
//!   concatenates `working || delta_blob`, streaming in 64 KiB chunks while verifying
//!   every SHA-256 digest and file length.
//! - [`HistoryStepPayload::FullSnapshot`] is a seamless fallback for non-append full
//!   rewrites (for example form flattening or fallback rewrites). On the `undo` stack it
//!   holds `prev`; on the `redo` stack it holds `next`.
//!
//! When a persistent history root is configured (`<app_data_dir>/undo-history`), Save and
//! Save As anchor a sanitized, content-addressed copy of the history under
//! `<root>/<doc-key>/` where `<doc-key>` is a domain-separated SHA-256 of the canonical
//! document path (zero plaintext paths on disk). Encrypted documents (both user-password
//! and owner-password-only) are never persisted or loaded.

use crate::document_io::write_atomically;
use crate::document_session::{create_secure_dir, create_secure_file, secure_remove_tree};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Maximum undo steps and maximum redo steps retained per session / document.
pub(crate) const MAX_HISTORY_ENTRIES: usize = 50;
/// In-session total payload byte budget (1 GiB).
pub(crate) const MAX_SESSION_HISTORY_BYTES: u64 = 1 << 30;
/// Per-document persisted history payload budget (64 MiB).
pub(crate) const MAX_PERSISTED_DOC_BYTES: u64 = 64 * 1024 * 1024;
/// Global persisted history budget across all documents (256 MiB).
pub(crate) const MAX_PERSISTED_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum persisted documents retained globally (LRU evicted).
pub(crate) const MAX_PERSISTED_DOCS: usize = 64;
/// Maximum accepted `manifest.json` size (512 KiB).
const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
/// Streaming I/O buffer size (64 KiB).
const STREAM_BUFFER_SIZE: usize = 64 * 1024;
/// Persisted manifest schema version.
const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Domain separation prefix for `<doc-key>` computation.
const DOC_KEY_DOMAIN_PREFIX: &[u8] = b"antigravity-undo-history-v1\0";

/// Direction of a history restore transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryDirection {
    Undo,
    Redo,
}

/// Payload backing a single reversible [`HistoryStep`].
#[derive(Debug, Clone)]
pub(crate) enum HistoryStepPayload {
    /// Strict append: `working_next == working_prev || delta_blob`.
    AppendDelta {
        delta_blob: PathBuf,
        delta_len: u64,
        delta_digest: String,
    },
    /// Full PDF snapshot fallback for non-append rewrites.
    /// - On `undo`: `blob` holds `prev` (`blob_len == prev_len`, `blob_digest == prev_digest`).
    /// - On `redo`: `blob` holds `next` (`blob_len == next_len`, `blob_digest == next_digest`).
    FullSnapshot {
        blob: PathBuf,
        blob_len: u64,
        blob_digest: String,
    },
}

/// A reversible edge between two consecutive working PDF states (`prev` <-> `next`).
#[derive(Debug, Clone)]
pub(crate) struct HistoryStep {
    pub(crate) operation: &'static str,
    pub(crate) prev_digest: String,
    pub(crate) prev_len: u64,
    pub(crate) next_digest: String,
    pub(crate) next_len: u64,
    pub(crate) payload: HistoryStepPayload,
}

impl HistoryStep {
    pub(crate) fn payload_bytes(&self) -> u64 {
        match &self.payload {
            HistoryStepPayload::AppendDelta { delta_len, .. } => *delta_len,
            HistoryStepPayload::FullSnapshot { blob_len, .. } => *blob_len,
        }
    }

    pub(crate) fn blob_path(&self) -> &Path {
        match &self.payload {
            HistoryStepPayload::AppendDelta { delta_blob, .. } => delta_blob.as_path(),
            HistoryStepPayload::FullSnapshot { blob, .. } => blob.as_path(),
        }
    }

    pub(crate) fn is_append_delta(&self) -> bool {
        matches!(self.payload, HistoryStepPayload::AppendDelta { .. })
    }
}

/// In-session undo/redo stacks for one [`crate::document_session::DocumentSession`].
///
/// Chain invariants:
/// - `undo` is ordered oldest -> newest (`undo.last().next == working`,
///   `undo[i].next == undo[i + 1].prev`).
/// - `redo` is ordered farthest -> nearest (`redo.last().prev == working`,
///   `redo[i].prev == redo[i + 1].next`).
#[derive(Debug, Default)]
pub(crate) struct SessionHistory {
    pub(crate) undo: Vec<HistoryStep>,
    pub(crate) redo: Vec<HistoryStep>,
}

/// Detached clone of in-session history steps taken under the session lock so disk
/// persistence can run in `spawn_blocking` without holding the mutex.
#[derive(Debug, Clone, Default)]
pub(crate) struct PersistableHistorySnapshot {
    pub(crate) undo: Vec<HistoryStep>,
    pub(crate) redo: Vec<HistoryStep>,
}

impl PersistableHistorySnapshot {
    pub(crate) fn is_empty(&self) -> bool {
        self.undo.is_empty() && self.redo.is_empty()
    }
}

impl SessionHistory {
    pub(crate) fn total_bytes(&self) -> u64 {
        self.undo
            .iter()
            .chain(&self.redo)
            .map(HistoryStep::payload_bytes)
            .sum()
    }

    pub(crate) fn top(&self, direction: HistoryDirection) -> Option<&HistoryStep> {
        match direction {
            HistoryDirection::Undo => self.undo.last(),
            HistoryDirection::Redo => self.redo.last(),
        }
    }

    pub(crate) fn top_operation(&self, direction: HistoryDirection) -> Option<&'static str> {
        self.top(direction).map(|step| step.operation)
    }

    pub(crate) fn snapshot_for_persistence(&self) -> PersistableHistorySnapshot {
        PersistableHistorySnapshot {
            undo: self.undo.clone(),
            redo: self.redo.clone(),
        }
    }

    /// A new mutation committed: redo steps are invalidated and their blobs removed;
    /// the new step is pushed onto `undo`.
    pub(crate) fn record_mutation(&mut self, step: HistoryStep) {
        for stale in self.redo.drain(..) {
            remove_history_blob(stale.blob_path());
        }
        self.undo.push(step);
        self.enforce_limits(MAX_HISTORY_ENTRIES, MAX_SESSION_HISTORY_BYTES);
    }

    /// An `AppendDelta` restore committed: move the exact same step to the opposite stack
    /// with zero blob writes or deletions.
    pub(crate) fn record_restore_append_delta(&mut self, direction: HistoryDirection) {
        let (from, to) = match direction {
            HistoryDirection::Undo => (&mut self.undo, &mut self.redo),
            HistoryDirection::Redo => (&mut self.redo, &mut self.undo),
        };
        if let Some(step) = from.pop() {
            to.push(step);
        }
        self.enforce_limits(MAX_HISTORY_ENTRIES, MAX_SESSION_HISTORY_BYTES);
    }

    /// A `FullSnapshot` restore committed: pop and delete the consumed snapshot blob,
    /// and push the swapped step (holding the pre-restore working snapshot) to the opposite stack.
    pub(crate) fn record_restore_full_snapshot(
        &mut self,
        direction: HistoryDirection,
        swapped: HistoryStep,
    ) {
        let (from, to) = match direction {
            HistoryDirection::Undo => (&mut self.undo, &mut self.redo),
            HistoryDirection::Redo => (&mut self.redo, &mut self.undo),
        };
        if let Some(restored) = from.pop() {
            remove_history_blob(restored.blob_path());
        }
        to.push(swapped);
        self.enforce_limits(MAX_HISTORY_ENTRIES, MAX_SESSION_HISTORY_BYTES);
    }

    /// Enforces per-direction entry count and total byte limits by evicting oldest `undo`
    /// steps first (index `0`), then farthest `redo` steps (index `0`). Because each step
    /// depends only on its adjacent state, index-0 eviction preserves chain continuity.
    pub(crate) fn enforce_limits(&mut self, max_entries: usize, max_bytes: u64) {
        while self.undo.len() > max_entries
            || (self.total_bytes() > max_bytes && !self.undo.is_empty())
        {
            let oldest = self.undo.remove(0);
            remove_history_blob(oldest.blob_path());
        }
        while self.redo.len() > max_entries || self.total_bytes() > max_bytes {
            let farthest = self.redo.remove(0);
            remove_history_blob(farthest.blob_path());
        }
    }

    pub(crate) fn clear(&mut self) {
        for step in self.undo.drain(..).chain(self.redo.drain(..)) {
            remove_history_blob(step.blob_path());
        }
    }
}

pub(crate) fn remove_history_blob(path: &Path) {
    if let Err(error) = fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(
                code = "HISTORY_BLOB_REMOVE_FAILED",
                error = %error,
                "Geçmiş dosyası silinemedi; oturum dizini kapanışta temizlenir"
            );
        }
    }
}

/// Canonical operation allowlist matching every `MutationRecipe::operation_name()` value.
pub(crate) fn canonical_operation_name(name: &str) -> Option<&'static str> {
    match name {
        "rotate_page" => Some("rotate_page"),
        "delete_pages" => Some("delete_pages"),
        "reorder_pages" => Some("reorder_pages"),
        "extract_pages" => Some("extract_pages"),
        "insert_blank_page" => Some("insert_blank_page"),
        "add_annotation" => Some("add_annotation"),
        "add_annotation_reply" => Some("add_annotation_reply"),
        "delete_annotation" => Some("delete_annotation"),
        "fill_form_fields" => Some("fill_form_fields"),
        "reset_form_fields" => Some("reset_form_fields"),
        "flatten_form_fields" => Some("flatten_form_fields"),
        "author_form_fields" => Some("author_form_fields"),
        "detect_form_fields" => Some("detect_form_fields"),
        "replace_pages" => Some("replace_pages"),
        "insert_pages" => Some("insert_pages"),
        "duplicate_pages" => Some("duplicate_pages"),
        "import_xfdf" => Some("import_xfdf"),
        "set_document_metadata" => Some("set_document_metadata"),
        "set_page_labels" => Some("set_page_labels"),
        "set_outline" => Some("set_outline"),
        "add_page_marks" => Some("add_page_marks"),
        "auto_tag" => Some("auto_tag"),
        "set_reading_order" => Some("set_reading_order"),
        "set_page_boxes" => Some("set_page_boxes"),
        _ => None,
    }
}

// -----------------------------------------------------------------------------
// In-Session Capture & Reconstruction (64 KiB streaming, zero lopdf)
// -----------------------------------------------------------------------------

/// Captures a reversible [`HistoryStep`] after a mutation commits to `working_path`.
///
/// Performs a single 64 KiB streaming pass over `working_path`:
/// - If `after_len >= before_len` and `sha256(working[..before_len]) == before_digest`,
///   streams `[before_len..]` directly into `session_dir/history/delta-<uuid>.bin`
///   (`0o600` / Windows current-user DACL) while verifying `sha256(working) == after_digest`,
///   deletes `snapshot_path`, and returns an [`HistoryStepPayload::AppendDelta`] step.
/// - Otherwise renames `snapshot_path` into `session_dir/history/snap-<uuid>.pdf` (zero
///   extra copy) and returns a [`HistoryStepPayload::FullSnapshot`] step.
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_mutation_step(
    operation: &'static str,
    working_path: &Path,
    snapshot_path: &Path,
    snapshot_info: Option<(&str, u64)>,
    before_digest: Option<&str>,
    after_digest: &str,
    session_dir: &Path,
) -> Result<HistoryStep, String> {
    let (before_digest, before_len) = match (snapshot_info, before_digest) {
        (Some((snap_digest, snap_len)), Some(before)) if snap_digest == before => {
            (before.to_string(), snap_len)
        }
        _ => {
            return Err("işlem snapshot'ı işlem öncesi working PDF ile eşleşmiyor".to_string());
        }
    };

    let history_dir = session_dir.join("history");
    create_secure_dir(&history_dir).map_err(|error| error.message)?;

    let working_meta = fs::metadata(working_path)
        .map_err(|error| format!("committed working PDF metadata okunamadı: {error}"))?;
    let after_len = working_meta.len();

    if after_len >= before_len {
        match try_capture_append_delta(
            operation,
            working_path,
            &before_digest,
            before_len,
            after_digest,
            after_len,
            &history_dir,
        )? {
            Some(step) => {
                // Full pre-mutation snapshot is not needed for AppendDelta.
                remove_history_blob(snapshot_path);
                return Ok(step);
            }
            None => {
                // Prefix differed: fall through to FullSnapshot below.
            }
        }
    }

    let snap_path = history_dir.join(format!("snap-{}.pdf", Uuid::new_v4()));
    fs::rename(snapshot_path, &snap_path)
        .map_err(|error| format!("snapshot taşınamadı: {error}"))?;
    let snap_bytes = fs::metadata(&snap_path)
        .map(|metadata| metadata.len())
        .map_err(|error| format!("taşınan snapshot metadata okunamadı: {error}"))?;
    if snap_bytes != before_len {
        remove_history_blob(&snap_path);
        return Err(format!(
            "snapshot uzunluğu uyuşmuyor (beklenen {before_len}, okunan {snap_bytes})"
        ));
    }

    Ok(HistoryStep {
        operation,
        prev_digest: before_digest.clone(),
        prev_len: before_len,
        next_digest: after_digest.to_string(),
        next_len: after_len,
        payload: HistoryStepPayload::FullSnapshot {
            blob: snap_path,
            blob_len: before_len,
            blob_digest: before_digest,
        },
    })
}

fn try_capture_append_delta(
    operation: &'static str,
    working_path: &Path,
    before_digest: &str,
    before_len: u64,
    after_digest: &str,
    expected_after_len: u64,
    history_dir: &Path,
) -> Result<Option<HistoryStep>, String> {
    let mut reader = File::open(working_path)
        .map_err(|error| format!("committed working PDF açılamadı: {error}"))?;
    let mut buffer = [0_u8; STREAM_BUFFER_SIZE];
    let mut prefix_hasher = Sha256::new();
    let mut remaining_prefix = before_len;

    while remaining_prefix > 0 {
        let to_read =
            usize::try_from(remaining_prefix.min(buffer.len() as u64)).unwrap_or(buffer.len());
        let read = reader
            .read(&mut buffer[..to_read])
            .map_err(|error| format!("working PDF ön eki okunamadı: {error}"))?;
        if read == 0 {
            return Ok(None);
        }
        prefix_hasher.update(&buffer[..read]);
        remaining_prefix -= read as u64;
    }

    let mut full_hasher = prefix_hasher.clone();
    let computed_prefix = crate::hex_lower(prefix_hasher.finalize());
    if computed_prefix != before_digest {
        return Ok(None);
    }

    let delta_path = history_dir.join(format!("delta-{}.bin", Uuid::new_v4()));
    let mut delta_file = create_secure_file(&delta_path).map_err(|error| error.message)?;
    let mut delta_hasher = Sha256::new();
    let mut delta_len: u64 = 0;

    let write_result: Result<(), String> = (|| {
        loop {
            let read = reader
                .read(&mut buffer)
                .map_err(|error| format!("working PDF delta kuyruğu okunamadı: {error}"))?;
            if read == 0 {
                break;
            }
            delta_file
                .write_all(&buffer[..read])
                .map_err(|error| format!("delta dosyası yazılamadı: {error}"))?;
            delta_hasher.update(&buffer[..read]);
            full_hasher.update(&buffer[..read]);
            delta_len = delta_len
                .checked_add(read as u64)
                .ok_or_else(|| "delta uzunluğu taştı".to_string())?;
        }
        delta_file
            .flush()
            .map_err(|error| format!("delta dosyası flush edilemedi: {error}"))?;
        Ok(())
    })();

    drop(delta_file);
    if let Err(error) = write_result {
        remove_history_blob(&delta_path);
        return Err(error);
    }

    let computed_full = crate::hex_lower(full_hasher.finalize());
    let computed_total_len = before_len
        .checked_add(delta_len)
        .ok_or_else(|| "toplam çalışma dosyası uzunluğu taştı".to_string())?;
    if computed_full != after_digest || computed_total_len != expected_after_len {
        remove_history_blob(&delta_path);
        return Err(format!(
            "delta yakalama doğrulaması başarısız (beklenen digest={after_digest} len={expected_after_len}, okunan digest={computed_full} len={computed_total_len})"
        ));
    }

    let delta_digest = crate::hex_lower(delta_hasher.finalize());
    Ok(Some(HistoryStep {
        operation,
        prev_digest: before_digest.to_string(),
        prev_len: before_len,
        next_digest: after_digest.to_string(),
        next_len: computed_total_len,
        payload: HistoryStepPayload::AppendDelta {
            delta_blob: delta_path,
            delta_len,
            delta_digest,
        },
    }))
}

/// Retains `snapshot_path` as the opposite-side `FullSnapshot` after a `FullSnapshot`
/// restore commits.
pub(crate) fn retain_swapped_full_snapshot(
    original_step: &HistoryStep,
    direction: HistoryDirection,
    snapshot_path: &Path,
    snapshot_info: Option<(&str, u64)>,
    before_digest: Option<&str>,
    session_dir: &Path,
) -> Result<HistoryStep, String> {
    let (expected_digest, expected_len) = match direction {
        HistoryDirection::Undo => (&original_step.next_digest, original_step.next_len),
        HistoryDirection::Redo => (&original_step.prev_digest, original_step.prev_len),
    };
    let (snap_digest, snap_len) = match (snapshot_info, before_digest) {
        (Some((s_digest, s_len)), Some(before))
            if s_digest == before && s_digest == expected_digest && s_len == expected_len =>
        {
            (s_digest.to_string(), s_len)
        }
        _ => {
            return Err("geri yükleme öncesi snapshot kayıtlı adımla eşleşmiyor".to_string());
        }
    };

    let history_dir = session_dir.join("history");
    create_secure_dir(&history_dir).map_err(|error| error.message)?;
    let snap_path = history_dir.join(format!("snap-{}.pdf", Uuid::new_v4()));
    fs::rename(snapshot_path, &snap_path)
        .map_err(|error| format!("snapshot taşınamadı: {error}"))?;
    let actual_len = fs::metadata(&snap_path)
        .map(|metadata| metadata.len())
        .map_err(|error| format!("snapshot metadata okunamadı: {error}"))?;
    if actual_len != snap_len {
        remove_history_blob(&snap_path);
        return Err("taşınan snapshot uzunluğu eşleşmiyor".to_string());
    }

    Ok(HistoryStep {
        operation: original_step.operation,
        prev_digest: original_step.prev_digest.clone(),
        prev_len: original_step.prev_len,
        next_digest: original_step.next_digest.clone(),
        next_len: original_step.next_len,
        payload: HistoryStepPayload::FullSnapshot {
            blob: snap_path,
            blob_len: snap_len,
            blob_digest: snap_digest,
        },
    })
}

/// Prepared restore output ready for `commit_prevalidated_pdf`.
pub(crate) struct PreparedRestoreOutput {
    pub(crate) output_path: PathBuf,
    pub(crate) expected_digest: String,
}

/// Verifies all integrity invariants and produces the target PDF bytes for an Undo or Redo
/// step without touching `working_path`.
///
/// Any failure returns an error string; the caller clears `state.history` and surfaces
/// `HISTORY_ENTRY_CORRUPTED`.
pub(crate) fn prepare_restore_output(
    working_path: &Path,
    before_digest: Option<&str>,
    direction: HistoryDirection,
    step: &HistoryStep,
    exchange_dir: &Path,
) -> Result<PreparedRestoreOutput, String> {
    let before_digest = before_digest.ok_or_else(|| "working PDF digest bilinmiyor".to_string())?;

    match &step.payload {
        HistoryStepPayload::AppendDelta {
            delta_blob,
            delta_len,
            delta_digest,
        } => {
            if step.prev_len.checked_add(*delta_len) != Some(step.next_len) {
                return Err("delta uzunluk ilişkisi bozuk".to_string());
            }
            match direction {
                HistoryDirection::Undo => {
                    if before_digest != step.next_digest {
                        return Err("working PDF digest undo adımıyla eşleşmiyor".to_string());
                    }
                    // Verify delta blob integrity eagerly so a corrupted delta is detected
                    // before moving the step onto the redo stack.
                    verify_secure_blob_digest(delta_blob, *delta_len, delta_digest)?;

                    let restored_path = exchange_dir.join("restored.pdf");
                    reconstruct_undo_prefix(
                        working_path,
                        &restored_path,
                        step.prev_len,
                        &step.prev_digest,
                        *delta_len,
                        delta_digest,
                        step.next_len,
                        &step.next_digest,
                    )?;
                    Ok(PreparedRestoreOutput {
                        output_path: restored_path,
                        expected_digest: step.prev_digest.clone(),
                    })
                }
                HistoryDirection::Redo => {
                    if before_digest != step.prev_digest {
                        return Err("working PDF digest redo adımıyla eşleşmiyor".to_string());
                    }
                    let restored_path = exchange_dir.join("restored.pdf");
                    reconstruct_redo_concat(
                        working_path,
                        delta_blob,
                        &restored_path,
                        step.prev_len,
                        &step.prev_digest,
                        *delta_len,
                        delta_digest,
                        step.next_len,
                        &step.next_digest,
                    )?;
                    Ok(PreparedRestoreOutput {
                        output_path: restored_path,
                        expected_digest: step.next_digest.clone(),
                    })
                }
            }
        }
        HistoryStepPayload::FullSnapshot {
            blob,
            blob_len,
            blob_digest,
        } => {
            let (expected_current, expected_target_digest, expected_target_len) = match direction {
                HistoryDirection::Undo => (
                    step.next_digest.as_str(),
                    step.prev_digest.as_str(),
                    step.prev_len,
                ),
                HistoryDirection::Redo => (
                    step.prev_digest.as_str(),
                    step.next_digest.as_str(),
                    step.next_len,
                ),
            };
            if before_digest != expected_current {
                return Err("working PDF digest tam snapshot adımıyla eşleşmiyor".to_string());
            }
            if blob_digest != expected_target_digest || *blob_len != expected_target_len {
                return Err("tam snapshot metadata hedef adımla eşleşmiyor".to_string());
            }
            verify_secure_blob_digest(blob, *blob_len, blob_digest)?;
            Ok(PreparedRestoreOutput {
                output_path: blob.clone(),
                expected_digest: expected_target_digest.to_string(),
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reconstruct_undo_prefix(
    working_path: &Path,
    restored_path: &Path,
    prev_len: u64,
    prev_digest: &str,
    delta_len: u64,
    delta_digest: &str,
    next_len: u64,
    next_digest: &str,
) -> Result<(), String> {
    let mut working =
        File::open(working_path).map_err(|error| format!("working PDF açılamadı: {error}"))?;
    let working_meta = working
        .metadata()
        .map_err(|error| format!("working PDF metadata okunamadı: {error}"))?;
    if working_meta.len() != next_len {
        return Err(format!(
            "working PDF uzunluğu beklenenle eşleşmiyor (beklenen {next_len}, mevcut {})",
            working_meta.len()
        ));
    }

    let mut out = create_secure_file(restored_path).map_err(|error| error.message)?;
    let mut buffer = [0_u8; STREAM_BUFFER_SIZE];
    let mut prev_hasher = Sha256::new();
    let mut full_hasher = Sha256::new();
    let mut tail_hasher = Sha256::new();
    let mut remaining_prefix = prev_len;
    let mut tail_read: u64 = 0;

    let stream_res: Result<(), String> = (|| {
        while remaining_prefix > 0 {
            let to_read =
                usize::try_from(remaining_prefix.min(buffer.len() as u64)).unwrap_or(buffer.len());
            let read = working
                .read(&mut buffer[..to_read])
                .map_err(|error| format!("working PDF ön eki okunamadı: {error}"))?;
            if read == 0 {
                return Err("working PDF beklenenden erken bitti".to_string());
            }
            out.write_all(&buffer[..read])
                .map_err(|error| format!("restored PDF yazılamadı: {error}"))?;
            prev_hasher.update(&buffer[..read]);
            full_hasher.update(&buffer[..read]);
            remaining_prefix -= read as u64;
        }
        loop {
            let read = working
                .read(&mut buffer)
                .map_err(|error| format!("working PDF kuyruğu okunamadı: {error}"))?;
            if read == 0 {
                break;
            }
            full_hasher.update(&buffer[..read]);
            tail_hasher.update(&buffer[..read]);
            tail_read = tail_read
                .checked_add(read as u64)
                .ok_or_else(|| "working PDF kuyruk uzunluğu taştı".to_string())?;
        }
        out.sync_all()
            .map_err(|error| format!("restored PDF fsync başarısız: {error}"))?;
        Ok(())
    })();

    drop(out);
    if let Err(error) = stream_res {
        remove_history_blob(restored_path);
        return Err(error);
    }

    let computed_prev = crate::hex_lower(prev_hasher.finalize());
    let computed_tail = crate::hex_lower(tail_hasher.finalize());
    let computed_full = crate::hex_lower(full_hasher.finalize());

    if tail_read != delta_len
        || computed_prev != prev_digest
        || computed_tail != delta_digest
        || computed_full != next_digest
    {
        remove_history_blob(restored_path);
        return Err("undo prefix rekonstrüksiyonu digest doğrulamasından geçemedi".to_string());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn reconstruct_redo_concat(
    working_path: &Path,
    delta_blob: &Path,
    restored_path: &Path,
    prev_len: u64,
    prev_digest: &str,
    delta_len: u64,
    delta_digest: &str,
    next_len: u64,
    next_digest: &str,
) -> Result<(), String> {
    let mut working =
        File::open(working_path).map_err(|error| format!("working PDF açılamadı: {error}"))?;
    let working_meta = working
        .metadata()
        .map_err(|error| format!("working PDF metadata okunamadı: {error}"))?;
    if working_meta.len() != prev_len {
        return Err(format!(
            "working PDF uzunluğu redo adımıyla eşleşmiyor (beklenen {prev_len}, mevcut {})",
            working_meta.len()
        ));
    }

    let (mut delta_file, actual_delta_len) =
        open_secure_readonly_file(delta_blob, Some(delta_len))?;
    if actual_delta_len != delta_len {
        return Err(format!(
            "delta dosyası uzunluğu eşleşmiyor (beklenen {delta_len}, mevcut {actual_delta_len})"
        ));
    }

    let mut out = create_secure_file(restored_path).map_err(|error| error.message)?;
    let mut buffer = [0_u8; STREAM_BUFFER_SIZE];
    let mut working_hasher = Sha256::new();
    let mut delta_hasher = Sha256::new();
    let mut restored_hasher = Sha256::new();
    let mut working_copied: u64 = 0;
    let mut delta_copied: u64 = 0;

    let stream_res: Result<(), String> = (|| {
        loop {
            let read = working
                .read(&mut buffer)
                .map_err(|error| format!("working PDF okunamadı: {error}"))?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read])
                .map_err(|error| format!("restored PDF (working bölümü) yazılamadı: {error}"))?;
            working_hasher.update(&buffer[..read]);
            restored_hasher.update(&buffer[..read]);
            working_copied = working_copied
                .checked_add(read as u64)
                .ok_or_else(|| "working uzunluğu taştı".to_string())?;
        }
        loop {
            let read = delta_file
                .read(&mut buffer)
                .map_err(|error| format!("delta dosyası okunamadı: {error}"))?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read])
                .map_err(|error| format!("restored PDF (delta bölümü) yazılamadı: {error}"))?;
            delta_hasher.update(&buffer[..read]);
            restored_hasher.update(&buffer[..read]);
            delta_copied = delta_copied
                .checked_add(read as u64)
                .ok_or_else(|| "delta uzunluğu taştı".to_string())?;
        }
        out.sync_all()
            .map_err(|error| format!("restored PDF fsync başarısız: {error}"))?;
        Ok(())
    })();

    drop(out);
    if let Err(error) = stream_res {
        remove_history_blob(restored_path);
        return Err(error);
    }

    let computed_working = crate::hex_lower(working_hasher.finalize());
    let computed_delta = crate::hex_lower(delta_hasher.finalize());
    let computed_restored = crate::hex_lower(restored_hasher.finalize());

    if working_copied != prev_len
        || delta_copied != delta_len
        || working_copied.checked_add(delta_copied) != Some(next_len)
        || computed_working != prev_digest
        || computed_delta != delta_digest
        || computed_restored != next_digest
    {
        remove_history_blob(restored_path);
        return Err("redo birleştirme digest doğrulamasından geçemedi".to_string());
    }
    Ok(())
}

// -----------------------------------------------------------------------------
// Persistent History Store (<app_data_dir>/undo-history/<doc-key>/)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PersistedStepKind {
    AppendDelta,
    FullSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedHistoryStep {
    operation: String,
    prev_digest: String,
    prev_len: u64,
    next_digest: String,
    next_len: u64,
    kind: PersistedStepKind,
    blob_name: String,
    blob_len: u64,
    blob_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedHistoryManifest {
    schema_version: u32,
    anchored_digest: String,
    anchored_len: u64,
    updated_at_ms: u64,
    undo: Vec<PersistedHistoryStep>,
    redo: Vec<PersistedHistoryStep>,
}

/// Computes the 64-char lowercase hex document directory key from a canonical document path.
/// No plaintext path component is ever stored on disk.
pub(crate) fn doc_key_for_canonical_path(canonical_path: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(DOC_KEY_DOMAIN_PREFIX);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hasher.update(canonical_path.as_os_str().as_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        for unit in canonical_path.as_os_str().encode_wide() {
            hasher.update(unit.to_le_bytes());
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        hasher.update(canonical_path.to_string_lossy().as_bytes());
    }
    crate::hex_lower(hasher.finalize())
}

pub(crate) fn is_valid_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn expected_blob_name(kind: PersistedStepKind, digest: &str) -> String {
    match kind {
        PersistedStepKind::AppendDelta => format!("delta-{digest}.bin"),
        PersistedStepKind::FullSnapshot => format!("snap-{digest}.pdf"),
    }
}

fn is_valid_blob_name(kind: PersistedStepKind, blob_name: &str) -> bool {
    let hex_part = match kind {
        PersistedStepKind::AppendDelta => blob_name
            .strip_prefix("delta-")
            .and_then(|rest| rest.strip_suffix(".bin")),
        PersistedStepKind::FullSnapshot => blob_name
            .strip_prefix("snap-")
            .and_then(|rest| rest.strip_suffix(".pdf")),
    };
    hex_part.is_some_and(is_valid_hex_64)
}

#[derive(Clone, Copy, Debug)]
struct PersistenceLimits {
    max_entries: usize,
    per_doc_max_bytes: u64,
    global_max_docs: usize,
    global_max_total_bytes: u64,
}

impl Default for PersistenceLimits {
    fn default() -> Self {
        Self {
            max_entries: MAX_HISTORY_ENTRIES,
            per_doc_max_bytes: MAX_PERSISTED_DOC_BYTES,
            global_max_docs: MAX_PERSISTED_DOCS,
            global_max_total_bytes: MAX_PERSISTED_TOTAL_BYTES,
        }
    }
}

/// Persists a saved document's history under `<root>/<doc-key>/`.
///
/// - For encrypted documents (`encrypted == true`), deletes any stale `<doc-key>` and never
///   writes history to disk.
/// - For empty history, deletes any stale `<doc-key>`.
/// - Trims a local copy to `MAX_PERSISTED_DOC_BYTES` (64 MiB) without modifying the caller's
///   in-session history; if nothing fits, deletes stale `<doc-key>` and logs
///   `HISTORY_PERSIST_SKIPPED_BUDGET`.
/// - Atomically stages content-addressed blobs and `manifest.json`, GCs unreferenced blobs,
///   and enforces global LRU limits (`MAX_PERSISTED_DOCS` / `MAX_PERSISTED_TOTAL_BYTES`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn persist_session_history(
    root: &Path,
    io_lock: &Mutex<()>,
    canonical_target: &Path,
    anchored_digest: &str,
    anchored_len: u64,
    encrypted: bool,
    history: &PersistableHistorySnapshot,
) -> Result<(), String> {
    persist_session_history_with_limits(
        root,
        io_lock,
        canonical_target,
        anchored_digest,
        anchored_len,
        encrypted,
        history,
        PersistenceLimits::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn persist_session_history_with_limits(
    root: &Path,
    io_lock: &Mutex<()>,
    canonical_target: &Path,
    anchored_digest: &str,
    anchored_len: u64,
    encrypted: bool,
    history: &PersistableHistorySnapshot,
    limits: PersistenceLimits,
) -> Result<(), String> {
    let doc_key = doc_key_for_canonical_path(canonical_target);
    if !is_valid_hex_64(&doc_key) {
        return Err("geçersiz doc-key üretildi".to_string());
    }
    if !is_valid_hex_64(anchored_digest) {
        return Err("geçersiz anchored digest".to_string());
    }

    let _guard = io_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let doc_dir = root.join(&doc_key);

    if encrypted || history.is_empty() {
        if root.exists() {
            verify_secure_dir_if_exists(root)?;
            remove_persisted_doc_dir(&doc_dir)?;
        }
        return Ok(());
    }

    let mut undo = history.undo.clone();
    let mut redo = history.redo.clone();
    trim_steps_for_budget(
        &mut undo,
        &mut redo,
        limits.max_entries,
        limits.per_doc_max_bytes,
    );

    if undo.is_empty() && redo.is_empty() {
        tracing::info!(
            code = "HISTORY_PERSIST_SKIPPED_BUDGET",
            doc_key = %doc_key,
            limit_bytes = limits.per_doc_max_bytes,
            "Oturum geçmişi belge başına kalıcı boyut sınırına sığmadı; kalıcı geçmiş atlandı"
        );
        if root.exists() {
            verify_secure_dir_if_exists(root)?;
            remove_persisted_doc_dir(&doc_dir)?;
        }
        return Ok(());
    }

    let persisted_undo = undo
        .iter()
        .map(to_persisted_step)
        .collect::<Result<Vec<_>, _>>()?;
    let persisted_redo = redo
        .iter()
        .map(to_persisted_step)
        .collect::<Result<Vec<_>, _>>()?;

    let manifest = PersistedHistoryManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        anchored_digest: anchored_digest.to_string(),
        anchored_len,
        updated_at_ms: now_ms(),
        undo: persisted_undo,
        redo: persisted_redo,
    };

    validate_manifest_structure(
        &manifest,
        anchored_digest,
        anchored_len,
        limits.max_entries,
        limits.per_doc_max_bytes,
    )?;

    let manifest_bytes = serde_json::to_vec(&manifest)
        .map_err(|error| format!("kalıcı geçmiş manifesti serialize edilemedi: {error}"))?;
    if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!(
            "kalıcı geçmiş manifesti {MAX_MANIFEST_BYTES} bayt sınırını aşıyor"
        ));
    }

    if let Some(parent) = root.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("kalıcı geçmiş üst dizini oluşturulamadı: {error}"))?;
        }
    }
    create_secure_dir(root).map_err(|error| error.message)?;
    verify_secure_dir_if_exists(root)?;
    create_secure_dir(&doc_dir).map_err(|error| error.message)?;
    verify_secure_dir_if_exists(&doc_dir)?;

    // Collect unique content-addressed blobs referenced by the trimmed manifest.
    let mut referenced_blobs: HashMap<String, (&Path, u64, &str)> = HashMap::new();
    for (step, persisted) in undo
        .iter()
        .zip(&manifest.undo)
        .chain(redo.iter().zip(&manifest.redo))
    {
        referenced_blobs
            .entry(persisted.blob_name.clone())
            .or_insert((
                step.blob_path(),
                persisted.blob_len,
                persisted.blob_digest.as_str(),
            ));
    }

    for (blob_name, (source_path, expected_len, expected_digest)) in &referenced_blobs {
        let dest = doc_dir.join(blob_name);
        stage_and_commit_persisted_blob(
            &doc_dir,
            source_path,
            &dest,
            *expected_len,
            expected_digest,
        )?;
    }

    let manifest_path = doc_dir.join("manifest.json");
    precheck_existing_manifest_target(&manifest_path)?;

    write_atomically(&manifest_path, |file| -> Result<(), std::io::Error> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&manifest_bytes)
    })
    .map_err(|error| format!("kalıcı geçmiş manifesti yazılamadı: {error}"))?;

    #[cfg(windows)]
    crate::document_session::ensure_windows_current_user_acl(&manifest_path, false)
        .map_err(|error| error.message)?;

    // Garbage-collect unreferenced blobs inside `<doc-key>/`.
    let keep_names: HashSet<&str> = referenced_blobs.keys().map(String::as_str).collect();
    gc_unreferenced_blobs(&doc_dir, &keep_names);

    // Enforce global LRU limits across `<root>/`, never evicting `doc_key`.
    enforce_global_lru_budget(
        root,
        &doc_key,
        limits.global_max_docs,
        limits.global_max_total_bytes,
    );

    Ok(())
}

/// Loads persisted history for an opening document into `session_dir/history/`.
///
/// Always fails closed to an empty [`SessionHistory`] and never fails document Open:
/// - If `encrypted == true`, deletes any stale `<doc-key>` and returns empty.
/// - On external file modification (`anchored_digest`/`anchored_len` mismatch), deletes stale
///   `<doc-key>`, logs `HISTORY_PERSIST_STALE_DIGEST`, and returns empty.
/// - On any schema, chain, symlink/hardlink, permission, missing-blob, or SHA-256 failure,
///   cleans partial files in `session_dir/history/`, deletes corrupt `<doc-key>`, logs
///   `HISTORY_PERSIST_CORRUPT_CLEARED`, and returns empty.
pub(crate) fn load_persisted_history(
    root: &Path,
    io_lock: &Mutex<()>,
    canonical_path: &Path,
    opened_digest: &str,
    opened_len: u64,
    session_dir: &Path,
    encrypted: bool,
) -> SessionHistory {
    let doc_key = doc_key_for_canonical_path(canonical_path);
    if !is_valid_hex_64(&doc_key) || !is_valid_hex_64(opened_digest) {
        return SessionHistory::default();
    }

    let _guard = io_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    match fs::symlink_metadata(root) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SessionHistory::default();
        }
        Err(error) => {
            tracing::warn!(
                code = "HISTORY_PERSIST_CORRUPT_CLEARED",
                error = %error,
                "Kalıcı geçmiş kök dizini doğrulanamadı"
            );
            return SessionHistory::default();
        }
    }

    if let Err(reason) = verify_secure_dir_if_exists(root) {
        tracing::warn!(
            code = "HISTORY_PERSIST_CORRUPT_CLEARED",
            reason = %reason,
            "Kalıcı geçmiş kök dizini güvenlik kontrolünden geçemedi"
        );
        return SessionHistory::default();
    }

    let doc_dir = root.join(&doc_key);
    match fs::symlink_metadata(&doc_dir) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SessionHistory::default();
        }
        Err(error) => {
            tracing::warn!(
                code = "HISTORY_PERSIST_CORRUPT_CLEARED",
                doc_key = %doc_key,
                error = %error,
                "Kalıcı geçmiş belge dizini metadata okunamadı"
            );
            return SessionHistory::default();
        }
    }

    if encrypted {
        let _ = remove_persisted_doc_dir(&doc_dir);
        return SessionHistory::default();
    }

    match load_persisted_history_inner(&doc_dir, opened_digest, opened_len, session_dir) {
        Ok(history) => history,
        Err(LoadFailure::StaleDigest) => {
            let _ = remove_persisted_doc_dir(&doc_dir);
            tracing::info!(
                code = "HISTORY_PERSIST_STALE_DIGEST",
                doc_key = %doc_key,
                "Belge disk üzerinde harici olarak değiştiği için eski kalıcı geçmiş temizlendi"
            );
            SessionHistory::default()
        }
        Err(LoadFailure::Corrupt(reason)) => {
            let _ = remove_persisted_doc_dir(&doc_dir);
            tracing::warn!(
                code = "HISTORY_PERSIST_CORRUPT_CLEARED",
                doc_key = %doc_key,
                reason = %reason,
                "Bozuk veya geçersiz kalıcı undo/redo geçmişi temizlendi"
            );
            SessionHistory::default()
        }
    }
}

enum LoadFailure {
    StaleDigest,
    Corrupt(String),
}

fn load_persisted_history_inner(
    doc_dir: &Path,
    opened_digest: &str,
    opened_len: u64,
    session_dir: &Path,
) -> Result<SessionHistory, LoadFailure> {
    verify_secure_dir_if_exists(doc_dir).map_err(LoadFailure::Corrupt)?;

    let manifest_path = doc_dir.join("manifest.json");
    let (mut manifest_file, manifest_len) =
        open_secure_readonly_file(&manifest_path, Some(MAX_MANIFEST_BYTES))
            .map_err(LoadFailure::Corrupt)?;

    let mut manifest_bytes = Vec::with_capacity(usize::try_from(manifest_len).unwrap_or(4096));
    Read::by_ref(&mut manifest_file)
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut manifest_bytes)
        .map_err(|error| LoadFailure::Corrupt(format!("manifest okunamadı: {error}")))?;
    if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(LoadFailure::Corrupt(
            "manifest maksimum boyut sınırını aşıyor".to_string(),
        ));
    }

    let manifest: PersistedHistoryManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| LoadFailure::Corrupt(format!("manifest JSON geçersiz: {error}")))?;

    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(LoadFailure::Corrupt(format!(
            "desteklenmeyen manifest schema_version: {}",
            manifest.schema_version
        )));
    }

    if !is_valid_hex_64(&manifest.anchored_digest) {
        return Err(LoadFailure::Corrupt(
            "manifest anchored_digest geçersiz".to_string(),
        ));
    }

    if manifest.anchored_digest != opened_digest || manifest.anchored_len != opened_len {
        return Err(LoadFailure::StaleDigest);
    }

    validate_manifest_structure(
        &manifest,
        opened_digest,
        opened_len,
        MAX_HISTORY_ENTRIES,
        MAX_PERSISTED_DOC_BYTES,
    )
    .map_err(LoadFailure::Corrupt)?;

    if manifest.undo.is_empty() && manifest.redo.is_empty() {
        return Ok(SessionHistory::default());
    }

    let session_history_dir = session_dir.join("history");
    create_secure_dir(&session_history_dir).map_err(|error| LoadFailure::Corrupt(error.message))?;

    let mut created_files: Vec<PathBuf> = Vec::new();
    let materialize = |steps: &[PersistedHistoryStep],
                       created: &mut Vec<PathBuf>|
     -> Result<Vec<HistoryStep>, String> {
        let mut out = Vec::with_capacity(steps.len());
        for step in steps {
            let operation = canonical_operation_name(&step.operation)
                .ok_or_else(|| format!("izin verilmeyen işlem adı: {}", step.operation))?;
            let src = doc_dir.join(&step.blob_name);
            let dst_name = match step.kind {
                PersistedStepKind::AppendDelta => format!("delta-{}.bin", Uuid::new_v4()),
                PersistedStepKind::FullSnapshot => format!("snap-{}.pdf", Uuid::new_v4()),
            };
            let dst = session_history_dir.join(dst_name);
            copy_verified_secure_blob(&src, &dst, step.blob_len, &step.blob_digest, created)?;
            let payload = match step.kind {
                PersistedStepKind::AppendDelta => HistoryStepPayload::AppendDelta {
                    delta_blob: dst,
                    delta_len: step.blob_len,
                    delta_digest: step.blob_digest.clone(),
                },
                PersistedStepKind::FullSnapshot => HistoryStepPayload::FullSnapshot {
                    blob: dst,
                    blob_len: step.blob_len,
                    blob_digest: step.blob_digest.clone(),
                },
            };
            out.push(HistoryStep {
                operation,
                prev_digest: step.prev_digest.clone(),
                prev_len: step.prev_len,
                next_digest: step.next_digest.clone(),
                next_len: step.next_len,
                payload,
            });
        }
        Ok(out)
    };

    let undo = match materialize(&manifest.undo, &mut created_files) {
        Ok(steps) => steps,
        Err(reason) => {
            for path in created_files {
                remove_history_blob(&path);
            }
            return Err(LoadFailure::Corrupt(reason));
        }
    };
    let redo = match materialize(&manifest.redo, &mut created_files) {
        Ok(steps) => steps,
        Err(reason) => {
            for path in created_files {
                remove_history_blob(&path);
            }
            return Err(LoadFailure::Corrupt(reason));
        }
    };

    Ok(SessionHistory { undo, redo })
}

// -----------------------------------------------------------------------------
// Validation, Trimming, Secure File Primitives & Global LRU Eviction
// -----------------------------------------------------------------------------

fn trim_steps_for_budget(
    undo: &mut Vec<HistoryStep>,
    redo: &mut Vec<HistoryStep>,
    max_entries: usize,
    max_bytes: u64,
) {
    let total = |u: &[HistoryStep], r: &[HistoryStep]| -> u64 {
        u.iter()
            .chain(r.iter())
            .map(HistoryStep::payload_bytes)
            .sum()
    };
    while undo.len() > max_entries || (total(undo, redo) > max_bytes && !undo.is_empty()) {
        undo.remove(0);
    }
    while redo.len() > max_entries || total(undo, redo) > max_bytes {
        redo.remove(0);
    }
}

fn to_persisted_step(step: &HistoryStep) -> Result<PersistedHistoryStep, String> {
    let operation = canonical_operation_name(step.operation)
        .ok_or_else(|| format!("kalıcı geçmiş için bilinmeyen işlem: {}", step.operation))?;
    let (kind, blob_len, blob_digest) = match &step.payload {
        HistoryStepPayload::AppendDelta {
            delta_len,
            delta_digest,
            ..
        } => (PersistedStepKind::AppendDelta, *delta_len, delta_digest),
        HistoryStepPayload::FullSnapshot {
            blob_len,
            blob_digest,
            ..
        } => (PersistedStepKind::FullSnapshot, *blob_len, blob_digest),
    };
    if !is_valid_hex_64(blob_digest) {
        return Err("geçersiz blob digest".to_string());
    }
    let blob_name = expected_blob_name(kind, blob_digest);
    Ok(PersistedHistoryStep {
        operation: operation.to_string(),
        prev_digest: step.prev_digest.clone(),
        prev_len: step.prev_len,
        next_digest: step.next_digest.clone(),
        next_len: step.next_len,
        kind,
        blob_name,
        blob_len,
        blob_digest: blob_digest.clone(),
    })
}

fn validate_manifest_structure(
    manifest: &PersistedHistoryManifest,
    anchored_digest: &str,
    anchored_len: u64,
    max_entries: usize,
    max_doc_bytes: u64,
) -> Result<(), String> {
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "beklenmeyen schema_version: {}",
            manifest.schema_version
        ));
    }
    if manifest.undo.len() > max_entries || manifest.redo.len() > max_entries {
        return Err("manifest adım sınırını aşıyor".to_string());
    }
    if manifest.anchored_digest != anchored_digest || manifest.anchored_len != anchored_len {
        return Err("manifest çapa bilgileri eşleşmiyor".to_string());
    }

    let mut total_bytes: u64 = 0;
    let validate_step =
        |step: &PersistedHistoryStep, is_undo: bool, total: &mut u64| -> Result<(), String> {
            if canonical_operation_name(&step.operation).is_none() {
                return Err(format!("izin verilmeyen işlem adı: {}", step.operation));
            }
            if !is_valid_hex_64(&step.prev_digest)
                || !is_valid_hex_64(&step.next_digest)
                || !is_valid_hex_64(&step.blob_digest)
            {
                return Err("adım digest biçimi geçersiz".to_string());
            }
            if !is_valid_blob_name(step.kind, &step.blob_name)
                || step.blob_name != expected_blob_name(step.kind, &step.blob_digest)
            {
                return Err(format!("geçersiz blob_name: {}", step.blob_name));
            }
            match step.kind {
                PersistedStepKind::AppendDelta => {
                    if step.prev_len.checked_add(step.blob_len) != Some(step.next_len) {
                        return Err("append_delta uzunluk aritmetiği tutarsız".to_string());
                    }
                }
                PersistedStepKind::FullSnapshot => {
                    let (expected_digest, expected_len) = if is_undo {
                        (&step.prev_digest, step.prev_len)
                    } else {
                        (&step.next_digest, step.next_len)
                    };
                    if &step.blob_digest != expected_digest || step.blob_len != expected_len {
                        return Err("full_snapshot uç nokta digest/uzunluk uyuşmuyor".to_string());
                    }
                }
            }
            *total = total
                .checked_add(step.blob_len)
                .ok_or_else(|| "toplam geçmiş boyutu taştı".to_string())?;
            Ok(())
        };

    for step in &manifest.undo {
        validate_step(step, true, &mut total_bytes)?;
    }
    for step in &manifest.redo {
        validate_step(step, false, &mut total_bytes)?;
    }
    if total_bytes > max_doc_bytes {
        return Err(format!(
            "kalıcı geçmiş toplam boyutu ({total_bytes}) sınırı ({max_doc_bytes}) aşıyor"
        ));
    }

    // Undo chain continuity: oldest -> newest, ending at anchored state.
    if let Some(last) = manifest.undo.last() {
        if last.next_digest != anchored_digest || last.next_len != anchored_len {
            return Err("undo zinciri çapa duruma bağlanmıyor".to_string());
        }
        for pair in manifest.undo.windows(2) {
            if pair[0].next_digest != pair[1].prev_digest || pair[0].next_len != pair[1].prev_len {
                return Err("undo zinciri kopuk".to_string());
            }
        }
    }

    // Redo chain continuity: farthest -> nearest, starting at anchored state.
    if let Some(last) = manifest.redo.last() {
        if last.prev_digest != anchored_digest || last.prev_len != anchored_len {
            return Err("redo zinciri çapa duruma bağlanmıyor".to_string());
        }
        for pair in manifest.redo.windows(2) {
            if pair[0].prev_digest != pair[1].next_digest || pair[0].prev_len != pair[1].next_len {
                return Err("redo zinciri kopuk".to_string());
            }
        }
    }

    Ok(())
}

fn verify_secure_dir_if_exists(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|error| format!("dizin metadata okunamadı ({}): {error}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("sembolik bağ dizin reddedildi: {}", path.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x0000_0400 != 0 {
            return Err(format!(
                "reparse-point dizin reddedildi: {}",
                path.display()
            ));
        }
    }
    if !meta.file_type().is_dir() {
        return Err(format!("beklenen dizin değil: {}", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(format!("dizin başka kullanıcıya ait: {}", path.display()));
        }
    }
    Ok(())
}

fn open_secure_readonly_file(path: &Path, max_bytes: Option<u64>) -> Result<(File, u64), String> {
    let lmeta =
        fs::symlink_metadata(path).map_err(|error| format!("dosya metadata okunamadı: {error}"))?;
    if lmeta.file_type().is_symlink() {
        return Err("sembolik bağ dosya reddedildi".to_string());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if lmeta.file_attributes() & 0x0000_0400 != 0 {
            return Err("reparse-point dosya reddedildi".to_string());
        }
    }
    if !lmeta.file_type().is_file() {
        return Err("düzenli dosya değil".to_string());
    }

    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|error| format!("güvenli dosya açılamadı: {error}"))?;
    let fmeta = file
        .metadata()
        .map_err(|error| format!("açılan dosya metadata okunamadı: {error}"))?;
    if !fmeta.file_type().is_file() {
        return Err("açılan hedef düzenli dosya değil".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fmeta.uid() != unsafe { libc::geteuid() } {
            return Err("dosya başka kullanıcıya ait".to_string());
        }
        if fmeta.nlink() != 1 {
            return Err(format!(
                "çoklu hardlink dosya reddedildi (nlink={})",
                fmeta.nlink()
            ));
        }
    }
    #[cfg(windows)]
    {
        verify_windows_single_link(&file)?;
    }

    let len = fmeta.len();
    if let Some(limit) = max_bytes {
        if len > limit {
            return Err(format!("dosya boyutu ({len}) sınırı ({limit}) aşıyor"));
        }
    }
    Ok((file, len))
}

#[cfg(windows)]
fn verify_windows_single_link(file: &File) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) };
    if ok == 0 {
        return Err(format!(
            "Windows dosya bağlantısı okunamadı: {}",
            std::io::Error::last_os_error()
        ));
    }
    if info.nNumberOfLinks != 1 {
        return Err(format!(
            "çoklu hardlink dosya reddedildi (nNumberOfLinks={})",
            info.nNumberOfLinks
        ));
    }
    Ok(())
}

fn verify_secure_blob_digest(
    path: &Path,
    expected_len: u64,
    expected_digest: &str,
) -> Result<(), String> {
    let (mut file, actual_len) = open_secure_readonly_file(path, Some(expected_len))?;
    if actual_len != expected_len {
        return Err(format!(
            "blob uzunluğu eşleşmiyor (beklenen {expected_len}, mevcut {actual_len})"
        ));
    }
    let mut buffer = [0_u8; STREAM_BUFFER_SIZE];
    let mut hasher = Sha256::new();
    let mut read_total: u64 = 0;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("blob okunamadı: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        read_total = read_total
            .checked_add(read as u64)
            .ok_or_else(|| "blob uzunluğu taştı".to_string())?;
    }
    let digest = crate::hex_lower(hasher.finalize());
    if read_total != expected_len || digest != expected_digest {
        return Err("blob SHA-256 doğrulaması başarısız".to_string());
    }
    Ok(())
}

fn copy_verified_secure_blob(
    source: &Path,
    destination: &Path,
    expected_len: u64,
    expected_digest: &str,
    created_files: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let (mut src, actual_len) = open_secure_readonly_file(source, Some(expected_len))?;
    if actual_len != expected_len {
        return Err(format!(
            "kalıcı blob uzunluğu eşleşmiyor (beklenen {expected_len}, mevcut {actual_len})"
        ));
    }
    let mut dst = create_secure_file(destination).map_err(|error| error.message)?;
    created_files.push(destination.to_path_buf());

    let mut buffer = [0_u8; STREAM_BUFFER_SIZE];
    let mut hasher = Sha256::new();
    let mut copied: u64 = 0;
    loop {
        let read = src
            .read(&mut buffer)
            .map_err(|error| format!("kalıcı blob okunamadı: {error}"))?;
        if read == 0 {
            break;
        }
        dst.write_all(&buffer[..read])
            .map_err(|error| format!("oturum blob dosyası yazılamadı: {error}"))?;
        hasher.update(&buffer[..read]);
        copied = copied
            .checked_add(read as u64)
            .ok_or_else(|| "blob kopya uzunluğu taştı".to_string())?;
    }
    dst.flush()
        .map_err(|error| format!("oturum blob flush başarısız: {error}"))?;
    drop(dst);

    let digest = crate::hex_lower(hasher.finalize());
    if copied != expected_len || digest != expected_digest {
        return Err("kalıcı blob SHA-256 doğrulaması başarısız".to_string());
    }
    Ok(())
}

fn stage_and_commit_persisted_blob(
    doc_dir: &Path,
    source_path: &Path,
    dest_path: &Path,
    expected_len: u64,
    expected_digest: &str,
) -> Result<(), String> {
    // If destination already exists, verify it is a safe regular single-link file owned by us.
    match fs::symlink_metadata(dest_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err("hedef blob dosyası symlink veya düzenli dosya değil".to_string());
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x0000_0400 != 0 {
                    return Err("hedef blob dosyası reparse-point".to_string());
                }
                let existing = File::open(dest_path)
                    .map_err(|error| format!("hedef blob dosyası açılamadı: {error}"))?;
                verify_windows_single_link(&existing)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.uid() != unsafe { libc::geteuid() } || meta.nlink() != 1 {
                    return Err("hedef blob dosyası güvenli değil (uid/nlink)".to_string());
                }
                if meta.len() == expected_len
                    && (meta.mode() & 0o777) == 0o600
                    && verify_secure_blob_digest(dest_path, expected_len, expected_digest).is_ok()
                {
                    return Ok(());
                }
            }
            #[cfg(not(unix))]
            if meta.len() == expected_len
                && verify_secure_blob_digest(dest_path, expected_len, expected_digest).is_ok()
            {
                return Ok(());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("hedef blob metadata okunamadı: {error}"));
        }
    }

    let (mut src, src_len) = open_secure_readonly_file(source_path, Some(expected_len))?;
    if src_len != expected_len {
        return Err("kaynak blob uzunluğu eşleşmiyor".to_string());
    }

    let stage_path = doc_dir.join(format!(".tmp-{}.part", Uuid::new_v4()));
    let mut stage_file = create_secure_file(&stage_path).map_err(|error| error.message)?;
    let mut buffer = [0_u8; STREAM_BUFFER_SIZE];
    let mut hasher = Sha256::new();
    let mut copied: u64 = 0;

    let copy_res: Result<(), String> = (|| {
        loop {
            let read = src
                .read(&mut buffer)
                .map_err(|error| format!("kaynak blob okunamadı: {error}"))?;
            if read == 0 {
                break;
            }
            stage_file
                .write_all(&buffer[..read])
                .map_err(|error| format!("kalıcı blob staging yazılamadı: {error}"))?;
            hasher.update(&buffer[..read]);
            copied = copied
                .checked_add(read as u64)
                .ok_or_else(|| "kalıcı blob uzunluğu taştı".to_string())?;
        }
        stage_file
            .sync_all()
            .map_err(|error| format!("kalıcı blob staging fsync başarısız: {error}"))?;
        Ok(())
    })();

    drop(stage_file);
    if let Err(error) = copy_res {
        remove_history_blob(&stage_path);
        return Err(error);
    }

    let digest = crate::hex_lower(hasher.finalize());
    if copied != expected_len || digest != expected_digest {
        remove_history_blob(&stage_path);
        return Err("kaynak blob SHA-256 doğrulaması başarısız".to_string());
    }

    replace_file_atomically(&stage_path, dest_path).map_err(|error| {
        remove_history_blob(&stage_path);
        format!("kalıcı blob aktive edilemedi: {error}")
    })
}

fn replace_file_atomically(source: &Path, destination: &Path) -> Result<(), std::io::Error> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let src_wide: Vec<u16> = source
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst_wide: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let ok = unsafe {
            MoveFileExW(
                src_wide.as_ptr(),
                dst_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(source, destination)
    }
}

fn precheck_existing_manifest_target(manifest_path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(manifest_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err("mevcut manifest.json symlink veya düzenli dosya değil".to_string());
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x0000_0400 != 0 {
                    return Err("mevcut manifest.json reparse-point".to_string());
                }
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.uid() != unsafe { libc::geteuid() } || meta.nlink() != 1 {
                    return Err("mevcut manifest.json güvenli değil (uid/nlink)".to_string());
                }
            }
            #[cfg(windows)]
            {
                let file = File::open(manifest_path)
                    .map_err(|error| format!("mevcut manifest açılamadı: {error}"))?;
                verify_windows_single_link(&file)?;
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("mevcut manifest metadata okunamadı: {error}")),
    }
}

fn gc_unreferenced_blobs(doc_dir: &Path, keep_names: &HashSet<&str>) {
    let Ok(entries) = fs::read_dir(doc_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str == "manifest.json" || keep_names.contains(name_str) {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if !meta.file_type().is_symlink() && meta.file_type().is_file() {
                let _ = fs::remove_file(&path);
            }
        }
    }
}

/// Safely removes `<root>/<doc-key>` without ever following symlinks or reparse points.
/// Falls back to non-following entry-by-entry cleanup if a corrupt directory contains
/// planted symlinks (so symlink targets are never touched while the corrupt directory
/// is still removed).
fn remove_persisted_doc_dir(doc_dir: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(doc_dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("kalıcı geçmiş dizini kontrol edilemedi: {error}")),
    };
    if meta.file_type().is_symlink() {
        return fs::remove_file(doc_dir)
            .map_err(|error| format!("kalıcı geçmiş symlink temizlenemedi: {error}"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x0000_0400 != 0 {
            return Err("reparse-point kalıcı geçmiş dizini reddedildi".to_string());
        }
    }
    if !meta.file_type().is_dir() {
        return fs::remove_file(doc_dir)
            .map_err(|error| format!("kalıcı geçmiş dosyası temizlenemedi: {error}"));
    }
    match secure_remove_tree(doc_dir) {
        Ok(()) => Ok(()),
        Err(error) if error.code == "TEMP_CLEANUP_REPARSE_POINT" => {
            // Corrupt dir contains a planted symlink: unlink entries non-recursively without
            // following any symlink so external targets are untouched.
            remove_dir_non_following(doc_dir)
        }
        Err(error) => Err(error.message),
    }
}

fn remove_dir_non_following(dir: &Path) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|error| format!("bozuk geçmiş dizini taranamadı: {error}"))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || meta.file_type().is_file() {
            let _ = fs::remove_file(&path);
        } else if meta.file_type().is_dir() {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x0000_0400 != 0 {
                    let _ = fs::remove_dir(&path);
                    continue;
                }
            }
            let _ = remove_dir_non_following(&path);
        }
    }
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("bozuk geçmiş dizini silinemedi: {error}")),
    }
}

struct PersistedDocUsage {
    doc_key: String,
    dir: PathBuf,
    bytes: u64,
    updated_at_ms: u64,
}

fn measure_persisted_doc_usage(doc_key: String, dir: PathBuf) -> Option<PersistedDocUsage> {
    let meta = fs::symlink_metadata(&dir).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return None;
    }
    let mut bytes: u64 = 0;
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(entry_meta) = fs::symlink_metadata(&path) {
                if !entry_meta.file_type().is_symlink() && entry_meta.file_type().is_file() {
                    bytes = bytes.saturating_add(entry_meta.len());
                }
            }
        }
    }
    let updated_at_ms = read_manifest_timestamp_ms(&dir.join("manifest.json")).unwrap_or(0);
    Some(PersistedDocUsage {
        doc_key,
        dir,
        bytes,
        updated_at_ms,
    })
}

#[derive(Deserialize)]
struct ManifestTimestampOnly {
    updated_at_ms: u64,
}

fn read_manifest_timestamp_ms(manifest_path: &Path) -> Option<u64> {
    let (mut file, _) = open_secure_readonly_file(manifest_path, Some(MAX_MANIFEST_BYTES)).ok()?;
    let mut raw = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    serde_json::from_slice::<ManifestTimestampOnly>(&raw)
        .ok()
        .map(|parsed| parsed.updated_at_ms)
}

fn enforce_global_lru_budget(
    root: &Path,
    active_doc_key: &str,
    max_docs: usize,
    max_total_bytes: u64,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut active_bytes: u64 = 0;
    let mut active_present = false;
    let mut others: Vec<PersistedDocUsage> = Vec::new();

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(key) = name.to_str() else {
            continue;
        };
        if !is_valid_hex_64(key) {
            continue;
        }
        let Some(usage) = measure_persisted_doc_usage(key.to_string(), entry.path()) else {
            continue;
        };
        if key == active_doc_key {
            active_bytes = usage.bytes;
            active_present = true;
        } else {
            others.push(usage);
        }
    }

    // Oldest updated_at_ms first; deterministic tie-break by doc_key.
    others.sort_by(|a, b| {
        a.updated_at_ms
            .cmp(&b.updated_at_ms)
            .then_with(|| a.doc_key.cmp(&b.doc_key))
    });

    let mut total_docs = others.len() + usize::from(active_present);
    let mut total_bytes =
        active_bytes.saturating_add(others.iter().map(|entry| entry.bytes).sum::<u64>());

    for victim in others {
        if total_docs <= max_docs && total_bytes <= max_total_bytes {
            break;
        }
        if let Err(error) = remove_persisted_doc_dir(&victim.dir) {
            tracing::warn!(
                code = "HISTORY_PERSIST_LRU_EVICT_FAILED",
                doc_key = %victim.doc_key,
                error = %error,
                "Eski kalıcı geçmiş dizini LRU temizliğinde silinemedi"
            );
            continue;
        }
        total_docs = total_docs.saturating_sub(1);
        total_bytes = total_bytes.saturating_sub(victim.bytes);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256_bytes(bytes: &[u8]) -> String {
        crate::hex_lower(Sha256::digest(bytes))
    }

    fn write_file_and_digest(path: &Path, data: &[u8]) -> (String, u64) {
        fs::write(path, data).unwrap();
        (sha256_bytes(data), data.len() as u64)
    }

    #[test]
    fn canonical_operation_name_accepts_every_mutation_recipe_and_rejects_unknown() {
        let expected_ops = [
            "rotate_page",
            "delete_pages",
            "reorder_pages",
            "extract_pages",
            "insert_blank_page",
            "add_annotation",
            "add_annotation_reply",
            "delete_annotation",
            "fill_form_fields",
            "reset_form_fields",
            "flatten_form_fields",
            "author_form_fields",
            "detect_form_fields",
            "replace_pages",
            "insert_pages",
            "duplicate_pages",
            "import_xfdf",
            "set_document_metadata",
            "set_page_labels",
            "set_outline",
            "add_page_marks",
            "auto_tag",
            "set_reading_order",
            "set_page_boxes",
        ];

        for op in expected_ops {
            assert_eq!(
                canonical_operation_name(op),
                Some(op),
                "missing allowlist entry for {op}"
            );
        }

        // Cross-check every string literal returned inside `MutationRecipe::operation_name()`
        // in `src/job_worker.rs` so the allowlist can never drift from `MutationRecipe`.
        let job_worker_src = include_str!("job_worker.rs");
        let start = job_worker_src
            .find("pub fn operation_name(&self) -> &'static str")
            .expect("operation_name must exist in job_worker.rs");
        let rest = &job_worker_src[start..];
        let body_start = rest.find('{').unwrap();
        let mut depth = 0usize;
        let mut body_end = body_start;
        for (idx, ch) in rest[body_start..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        body_end = body_start + idx + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let body = &rest[body_start..body_end];
        let mut found = Vec::new();
        let mut cursor = body;
        while let Some(open) = cursor.find('"') {
            let after_open = &cursor[open + 1..];
            let close = after_open.find('"').expect("unterminated string literal");
            let op = &after_open[..close];
            found.push(op);
            assert_eq!(
                canonical_operation_name(op),
                Some(op),
                "MutationRecipe::operation_name() value `{op}` missing from allowlist"
            );
            cursor = &after_open[close + 1..];
        }
        assert_eq!(found.len(), expected_ops.len());

        assert_eq!(canonical_operation_name("unknown_op"), None);
        assert_eq!(canonical_operation_name("../rotate_page"), None);
        assert_eq!(canonical_operation_name(""), None);
    }

    #[test]
    fn capture_append_delta_and_roundtrip_undo_redo_with_zero_extra_copies() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("session");
        let exchange_dir_undo = dir.path().join("exchange-undo");
        let exchange_dir_redo = dir.path().join("exchange-redo");
        create_secure_dir(&session_dir).unwrap();
        create_secure_dir(&exchange_dir_undo).unwrap();
        create_secure_dir(&exchange_dir_redo).unwrap();

        let base = vec![0x25_u8; 256 * 1024];
        let tail = b"\n%%incremental-append-delta-payload\n".to_vec();
        let mut after = base.clone();
        after.extend_from_slice(&tail);

        let working = session_dir.join("working.pdf");
        let snapshot = exchange_dir_undo.join("snapshot.pdf");
        let (before_digest, before_len) = write_file_and_digest(&snapshot, &base);
        let (after_digest, _) = write_file_and_digest(&working, &after);

        let step = capture_mutation_step(
            "rotate_page",
            &working,
            &snapshot,
            Some((&before_digest, before_len)),
            Some(&before_digest),
            &after_digest,
            &session_dir,
        )
        .unwrap();

        assert!(step.is_append_delta());
        assert_eq!(step.payload_bytes(), tail.len() as u64);
        assert!(
            !snapshot.exists(),
            "snapshot removed when append delta captured"
        );
        assert!(step.blob_path().exists());

        let undone = prepare_restore_output(
            &working,
            Some(&after_digest),
            HistoryDirection::Undo,
            &step,
            &exchange_dir_undo,
        )
        .unwrap();
        assert_eq!(undone.expected_digest, before_digest);
        assert_eq!(fs::read(&undone.output_path).unwrap(), base);

        // Simulate commit of undo output to working.pdf
        fs::copy(&undone.output_path, &working).unwrap();

        let redone = prepare_restore_output(
            &working,
            Some(&before_digest),
            HistoryDirection::Redo,
            &step,
            &exchange_dir_redo,
        )
        .unwrap();
        assert_eq!(redone.expected_digest, after_digest);
        assert_eq!(fs::read(&redone.output_path).unwrap(), after);
    }

    #[test]
    fn capture_falls_back_to_full_snapshot_on_non_append_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let session_dir = dir.path().join("session");
        let exchange_dir = dir.path().join("exchange");
        create_secure_dir(&session_dir).unwrap();
        create_secure_dir(&exchange_dir).unwrap();

        let before = b"%PDF-1.7\noriginal-body-bytes\n%%EOF\n";
        let after = b"%PDF-1.7\ncompletely-rewritten-body-bytes-longer\n%%EOF\n";

        let working = session_dir.join("working.pdf");
        let snapshot = exchange_dir.join("snapshot.pdf");
        let (before_digest, before_len) = write_file_and_digest(&snapshot, before);
        let (after_digest, _) = write_file_and_digest(&working, after);

        let step = capture_mutation_step(
            "flatten_form_fields",
            &working,
            &snapshot,
            Some((&before_digest, before_len)),
            Some(&before_digest),
            &after_digest,
            &session_dir,
        )
        .unwrap();

        assert!(!step.is_append_delta());
        assert_eq!(step.payload_bytes(), before_len);
        assert!(!snapshot.exists(), "snapshot moved by rename");
        assert_eq!(fs::read(step.blob_path()).unwrap(), before);
    }

    #[test]
    fn doc_key_is_64_hex_and_contains_no_plaintext_path() {
        let path = Path::new("/documents/alice/Confidential-Contract-2026/secret-salary.pdf");
        let key = doc_key_for_canonical_path(path);
        assert!(is_valid_hex_64(&key));
        assert!(!key.contains("alice"));
        assert!(!key.contains("secret"));
        assert!(!key.contains("salary"));
        assert_eq!(key, doc_key_for_canonical_path(path));
        assert_ne!(
            key,
            doc_key_for_canonical_path(Path::new(
                "/documents/alice/Confidential-Contract-2026/other.pdf"
            ))
        );
    }

    #[test]
    fn persist_and_load_reject_tampered_manifest_unknown_fields_and_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let history_root = dir.path().join("undo-history");
        let session_dir = dir.path().join("session");
        let session_dir_2 = dir.path().join("session-2");
        let doc_path = dir.path().join("sample.pdf");
        create_secure_dir(&session_dir).unwrap();
        create_secure_dir(&session_dir_2).unwrap();

        let s0 = b"%PDF-1.7\nstate-0\n";
        let delta = b"%%append-1\n";
        let mut s1 = s0.to_vec();
        s1.extend_from_slice(delta);
        fs::write(&doc_path, &s1).unwrap();
        let canonical = doc_path.canonicalize().unwrap();

        let s0_digest = sha256_bytes(s0);
        let s1_digest = sha256_bytes(&s1);
        let delta_digest = sha256_bytes(delta);
        let delta_blob = session_dir.join("history").join("delta-test.bin");
        create_secure_dir(delta_blob.parent().unwrap()).unwrap();
        fs::write(&delta_blob, delta).unwrap();

        let mut history = SessionHistory::default();
        history.record_mutation(HistoryStep {
            operation: "rotate_page",
            prev_digest: s0_digest,
            prev_len: s0.len() as u64,
            next_digest: s1_digest.clone(),
            next_len: s1.len() as u64,
            payload: HistoryStepPayload::AppendDelta {
                delta_blob,
                delta_len: delta.len() as u64,
                delta_digest,
            },
        });

        let io_lock = Mutex::new(());
        let doc_key = doc_key_for_canonical_path(&canonical);
        let doc_dir = history_root.join(&doc_key);
        let manifest_path = doc_dir.join("manifest.json");

        // 1. Unknown field in manifest -> rejected & cleaned up.
        persist_session_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            false,
            &history.snapshot_for_persistence(),
        )
        .unwrap();
        let mut raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        raw.as_object_mut()
            .unwrap()
            .insert("unexpected".to_string(), serde_json::json!(true));
        fs::write(&manifest_path, serde_json::to_vec(&raw).unwrap()).unwrap();

        let loaded = load_persisted_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            &session_dir_2,
            false,
        );
        assert!(loaded.undo.is_empty());
        assert!(!doc_dir.exists(), "corrupt doc dir must be cleared");

        // 2. Path traversal in blob_name -> rejected & cleaned up.
        persist_session_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            false,
            &history.snapshot_for_persistence(),
        )
        .unwrap();
        let mut raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        raw["undo"][0]["blob_name"] = serde_json::json!("../escape.bin");
        fs::write(&manifest_path, serde_json::to_vec(&raw).unwrap()).unwrap();

        let loaded = load_persisted_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            &session_dir_2,
            false,
        );
        assert!(loaded.undo.is_empty());
        assert!(!doc_dir.exists());

        // 3. Broken chain digest -> rejected & cleaned up.
        persist_session_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            false,
            &history.snapshot_for_persistence(),
        )
        .unwrap();
        let mut raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        raw["undo"][0]["next_digest"] = serde_json::json!("0".repeat(64));
        fs::write(&manifest_path, serde_json::to_vec(&raw).unwrap()).unwrap();

        let loaded = load_persisted_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            &session_dir_2,
            false,
        );
        assert!(loaded.undo.is_empty());
        assert!(!doc_dir.exists());
    }

    #[test]
    fn per_doc_budget_trims_persisted_copy_without_shrinking_in_session_and_global_lru_evicts_oldest(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let history_root = dir.path().join("undo-history");
        let io_lock = Mutex::new(());

        let make_doc_history =
            |name: &str, step_sizes: &[usize]| -> (PathBuf, String, u64, SessionHistory) {
                let doc_path = dir.path().join(name);
                let session_dir = dir.path().join(format!("sess-{name}"));
                let hist_dir = session_dir.join("history");
                create_secure_dir(&session_dir).unwrap();
                create_secure_dir(&hist_dir).unwrap();
                let mut state = b"%PDF-1.7\nbase".to_vec();
                let mut history = SessionHistory::default();
                for (idx, &sz) in step_sizes.iter().enumerate() {
                    let prev_digest = sha256_bytes(&state);
                    let prev_len = state.len() as u64;
                    let delta = vec![b'a' + (idx as u8 % 26); sz];
                    let delta_digest = sha256_bytes(&delta);
                    let blob = hist_dir.join(format!("delta-{idx}.bin"));
                    fs::write(&blob, &delta).unwrap();
                    state.extend_from_slice(&delta);
                    let next_digest = sha256_bytes(&state);
                    let next_len = state.len() as u64;
                    history.record_mutation(HistoryStep {
                        operation: "rotate_page",
                        prev_digest,
                        prev_len,
                        next_digest,
                        next_len,
                        payload: HistoryStepPayload::AppendDelta {
                            delta_blob: blob,
                            delta_len: sz as u64,
                            delta_digest,
                        },
                    });
                }
                fs::write(&doc_path, &state).unwrap();
                let canonical = doc_path.canonicalize().unwrap();
                let digest = sha256_bytes(&state);
                let len = state.len() as u64;
                (canonical, digest, len, history)
            };

        // 1. Per-doc budget trims persisted copy to last 2 steps (200 bytes) while in-session keeps all 3.
        let (doc1, d1, l1, h1) = make_doc_history("doc1.pdf", &[100, 100, 100]);
        let limits = PersistenceLimits {
            max_entries: 50,
            per_doc_max_bytes: 200,
            global_max_docs: 2,
            global_max_total_bytes: 64 * 1024,
        };
        persist_session_history_with_limits(
            &history_root,
            &io_lock,
            &doc1,
            &d1,
            l1,
            false,
            &h1.snapshot_for_persistence(),
            limits,
        )
        .unwrap();
        assert_eq!(h1.undo.len(), 3, "in-session history must not shrink");

        let reopen_sess = dir.path().join("reopen-doc1");
        create_secure_dir(&reopen_sess).unwrap();
        let loaded =
            load_persisted_history(&history_root, &io_lock, &doc1, &d1, l1, &reopen_sess, false);
        assert_eq!(loaded.undo.len(), 2, "persisted copy trimmed oldest step");
        assert_eq!(loaded.undo[1].next_digest, d1);

        // 2. Global LRU evicts doc1 when doc2 and doc3 push count > global_max_docs (2).
        std::thread::sleep(Duration::from_millis(5));
        let (doc2, d2, l2, h2) = make_doc_history("doc2.pdf", &[150]);
        persist_session_history_with_limits(
            &history_root,
            &io_lock,
            &doc2,
            &d2,
            l2,
            false,
            &h2.snapshot_for_persistence(),
            limits,
        )
        .unwrap();

        std::thread::sleep(Duration::from_millis(5));
        let (doc3, d3, l3, h3) = make_doc_history("doc3.pdf", &[150]);
        persist_session_history_with_limits(
            &history_root,
            &io_lock,
            &doc3,
            &d3,
            l3,
            false,
            &h3.snapshot_for_persistence(),
            limits,
        )
        .unwrap();

        let key1 = doc_key_for_canonical_path(&doc1);
        let key2 = doc_key_for_canonical_path(&doc2);
        let key3 = doc_key_for_canonical_path(&doc3);
        assert!(
            !history_root.join(&key1).exists(),
            "oldest doc1 evicted by LRU"
        );
        assert!(history_root.join(&key2).exists(), "newer doc2 kept");
        assert!(
            history_root.join(&key3).exists(),
            "active doc3 never evicted"
        );

        // 3. Global total-byte LRU evicts older docs while NEVER evicting active doc,
        //    even if active doc alone exceeds global_max_total_bytes.
        let (doc4, d4, l4, h4) = make_doc_history("doc4.pdf", &[180]);
        let tight_global = PersistenceLimits {
            max_entries: 50,
            per_doc_max_bytes: 200,
            global_max_docs: 64,
            global_max_total_bytes: 100,
        };
        persist_session_history_with_limits(
            &history_root,
            &io_lock,
            &doc4,
            &d4,
            l4,
            false,
            &h4.snapshot_for_persistence(),
            tight_global,
        )
        .unwrap();
        let key4 = doc_key_for_canonical_path(&doc4);
        assert!(
            history_root.join(&key4).exists(),
            "active doc4 never self-evicted"
        );
        assert!(!history_root.join(&key2).exists());
        assert!(!history_root.join(&key3).exists());

        // 4. Single step exceeding per_doc_max_bytes logs HISTORY_PERSIST_SKIPPED_BUDGET
        //    and clears any stale persisted dir for that document.
        let skip_limits = PersistenceLimits {
            max_entries: 50,
            per_doc_max_bytes: 50,
            global_max_docs: 64,
            global_max_total_bytes: 1024 * 1024,
        };
        persist_session_history_with_limits(
            &history_root,
            &io_lock,
            &doc4,
            &d4,
            l4,
            false,
            &h4.snapshot_for_persistence(),
            skip_limits,
        )
        .unwrap();
        assert!(
            !history_root.join(&key4).exists(),
            "stale doc4 dir removed when nothing fits per-doc budget"
        );
    }

    #[cfg(unix)]
    #[test]
    fn persisted_files_enforce_0700_0600_and_reject_symlinks_and_hardlinks() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let history_root = dir.path().join("undo-history");
        let session_dir = dir.path().join("session");
        let reopen_dir = dir.path().join("reopen");
        create_secure_dir(&session_dir).unwrap();
        create_secure_dir(&reopen_dir).unwrap();

        let s0 = b"%PDF-1.7\norig";
        let delta = b"\n%%delta";
        let mut s1 = s0.to_vec();
        s1.extend_from_slice(delta);
        let doc_path = dir.path().join("secret-filename-must-not-leak.pdf");
        fs::write(&doc_path, &s1).unwrap();
        let canonical = doc_path.canonicalize().unwrap();

        let hist_dir = session_dir.join("history");
        create_secure_dir(&hist_dir).unwrap();
        let delta_blob = hist_dir.join("delta-1.bin");
        fs::write(&delta_blob, delta).unwrap();

        let mut history = SessionHistory::default();
        history.record_mutation(HistoryStep {
            operation: "rotate_page",
            prev_digest: sha256_bytes(s0),
            prev_len: s0.len() as u64,
            next_digest: sha256_bytes(&s1),
            next_len: s1.len() as u64,
            payload: HistoryStepPayload::AppendDelta {
                delta_blob,
                delta_len: delta.len() as u64,
                delta_digest: sha256_bytes(delta),
            },
        });

        let io_lock = Mutex::new(());
        let s1_digest = sha256_bytes(&s1);
        persist_session_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            false,
            &history.snapshot_for_persistence(),
        )
        .unwrap();

        let doc_key = doc_key_for_canonical_path(&canonical);
        let doc_dir = history_root.join(&doc_key);
        let manifest_path = doc_dir.join("manifest.json");
        let blob_path = doc_dir.join(format!("delta-{}.bin", sha256_bytes(delta)));

        assert_eq!(
            fs::metadata(&history_root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&doc_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&manifest_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&blob_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let manifest_text = fs::read_to_string(&manifest_path).unwrap();
        assert!(!manifest_text.contains("secret-filename-must-not-leak"));

        // Hardlinked blob must be rejected on load and doc dir cleaned without touching external link.
        let outside_hardlink = dir.path().join("outside-hardlink.bin");
        fs::hard_link(&blob_path, &outside_hardlink).unwrap();
        let loaded = load_persisted_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            &reopen_dir,
            false,
        );
        assert!(loaded.undo.is_empty());
        assert!(!doc_dir.exists());
        assert_eq!(fs::read(&outside_hardlink).unwrap(), delta);

        // Symlinked manifest must be rejected on load without modifying symlink target.
        persist_session_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            false,
            &history.snapshot_for_persistence(),
        )
        .unwrap();
        let decoy = dir.path().join("decoy-manifest.json");
        fs::copy(&manifest_path, &decoy).unwrap();
        fs::remove_file(&manifest_path).unwrap();
        std::os::unix::fs::symlink(&decoy, &manifest_path).unwrap();

        let loaded = load_persisted_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            &reopen_dir,
            false,
        );
        assert!(loaded.undo.is_empty());
        assert!(!doc_dir.exists());
        assert!(decoy.exists(), "symlink target must remain intact");

        // Existing corrupt regular blob at dest_path must be self-healed on re-persist,
        // while an existing hardlinked blob at dest_path must be refused.
        persist_session_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            false,
            &history.snapshot_for_persistence(),
        )
        .unwrap();
        fs::write(&blob_path, b"corrupt-existing-bytes").unwrap();
        persist_session_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            false,
            &history.snapshot_for_persistence(),
        )
        .unwrap();
        assert_eq!(fs::read(&blob_path).unwrap(), delta);

        let extra_link = dir.path().join("dest-hardlink.bin");
        fs::hard_link(&blob_path, &extra_link).unwrap();
        assert!(persist_session_history(
            &history_root,
            &io_lock,
            &canonical,
            &s1_digest,
            s1.len() as u64,
            false,
            &history.snapshot_for_persistence(),
        )
        .is_err());
    }
}
