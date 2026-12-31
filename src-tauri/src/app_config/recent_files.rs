//! Metadata-only status inspection for recent files.
//!
//! Security boundary (`AGENTS.md`):
//! - NEVER invokes PDFium or `lopdf` and NEVER reads file contents (0 bytes read).
//! - Rejects empty, relative, oversized, NUL-containing, and application-private paths
//!   (`temp_root`, `persistent_history_root`, `app_data_dir`) both before and after
//!   canonicalization.
//! - Direct file symlinks (and Windows reparse points) are rejected strictly: dangling symlinks
//!   report `missing`, live file symlinks report `unreadable`.
//! - Non-regular files (directories, FIFOs, sockets, devices) report `unreadable`; on Unix the
//!   readability probe uses `O_NOFOLLOW | O_NONBLOCK` so a FIFO/TOCTOU swap can never block the
//!   worker thread.

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const MAX_RECENT_STATUS_PATHS: usize = 64;
pub(crate) const MAX_RECENT_PATH_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecentFileAvailability {
    Exists,
    Missing,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentFileStatusEntry {
    pub path: String,
    pub status: RecentFileAvailability,
    pub size_bytes: Option<u64>,
    pub modified_unix_ms: Option<u64>,
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

fn system_time_to_unix_ms(time: SystemTime) -> Option<u64> {
    let duration = time.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(duration.as_millis()).ok()
}

pub(crate) fn is_valid_recent_path_syntax(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_RECENT_PATH_BYTES || raw.contains('\0') {
        return false;
    }
    Path::new(raw).is_absolute()
}

fn is_under_private_roots(path: &Path, private_roots: &[PathBuf]) -> bool {
    private_roots
        .iter()
        .any(|root| crate::document_session::reject_private_target(path, root).is_err())
}

fn entry(
    path: &str,
    status: RecentFileAvailability,
    size_bytes: Option<u64>,
    modified_unix_ms: Option<u64>,
) -> RecentFileStatusEntry {
    RecentFileStatusEntry {
        path: path.to_string(),
        status,
        size_bytes,
        modified_unix_ms,
    }
}

/// Inspects one recent-file path using metadata + zero-byte non-blocking open probe only.
pub(crate) fn inspect_recent_file_status(
    raw_path: &str,
    private_roots: &[PathBuf],
) -> RecentFileStatusEntry {
    if !is_valid_recent_path_syntax(raw_path) {
        return entry(raw_path, RecentFileAvailability::Unreadable, None, None);
    }
    let path = Path::new(raw_path);
    if is_under_private_roots(path, private_roots) {
        return entry(raw_path, RecentFileAvailability::Unreadable, None, None);
    }

    let link_meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return entry(raw_path, RecentFileAvailability::Missing, None, None);
        }
        Err(_) => {
            return entry(raw_path, RecentFileAvailability::Unreadable, None, None);
        }
    };

    if link_meta.file_type().is_symlink() || is_reparse_point(&link_meta) {
        // Strict symlink policy: dangling symlink -> missing; live symlink -> unreadable.
        return match fs::metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                entry(raw_path, RecentFileAvailability::Missing, None, None)
            }
            _ => entry(raw_path, RecentFileAvailability::Unreadable, None, None),
        };
    }

    if !link_meta.file_type().is_file() {
        return entry(raw_path, RecentFileAvailability::Unreadable, None, None);
    }

    let canonical = match path.canonicalize() {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return entry(raw_path, RecentFileAvailability::Missing, None, None);
        }
        Err(_) => {
            return entry(raw_path, RecentFileAvailability::Unreadable, None, None);
        }
    };

    if is_under_private_roots(&canonical, private_roots) {
        return entry(raw_path, RecentFileAvailability::Unreadable, None, None);
    }

    // Zero-byte readability probe (verifies OS read permission and regular-file type without
    // reading any document bytes or invoking PDFium/lopdf).
    #[cfg(unix)]
    let open_result = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&canonical)
    };
    #[cfg(not(unix))]
    let open_result = OpenOptions::new().read(true).open(&canonical);

    let file = match open_result {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return entry(raw_path, RecentFileAvailability::Missing, None, None);
        }
        Err(_) => {
            return entry(raw_path, RecentFileAvailability::Unreadable, None, None);
        }
    };

    let fd_meta = match file.metadata() {
        Ok(meta) => meta,
        Err(_) => return entry(raw_path, RecentFileAvailability::Unreadable, None, None),
    };
    if !fd_meta.file_type().is_file() {
        return entry(raw_path, RecentFileAvailability::Unreadable, None, None);
    }

    let size_bytes = Some(fd_meta.len());
    let modified_unix_ms = fd_meta.modified().ok().and_then(system_time_to_unix_ms);
    drop(file);

    entry(
        raw_path,
        RecentFileAvailability::Exists,
        size_bytes,
        modified_unix_ms,
    )
}

/// Checks up to [`MAX_RECENT_STATUS_PATHS`] paths in order without opening PDFs.
pub(crate) fn check_recent_files_status_with_roots(
    paths: &[String],
    private_roots: &[PathBuf],
) -> Result<Vec<RecentFileStatusEntry>, String> {
    if paths.len() > MAX_RECENT_STATUS_PATHS {
        return Err(format!(
            "En fazla {MAX_RECENT_STATUS_PATHS} dosya yolu tek seferde denetlenebilir."
        ));
    }
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    Ok(paths
        .iter()
        .map(|path| inspect_recent_file_status(path, private_roots))
        .collect())
}
