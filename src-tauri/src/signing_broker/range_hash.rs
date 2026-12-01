//! The broker's only contact with PDF bytes (design §5.1 step 2): it **hashes** the staged
//! file's declared ByteRange. It does not parse the PDF.
//!
//! Untrusted input from the preparation worker: a file name and four integers. Rules:
//! - the name is `signing-staged-<32 hex>.pdf` and resolves inside the canonical job
//!   directory; the file is a regular file, not a symlink, with one hard link (Unix), opened
//!   without following links and checked to be the same inode after opening;
//! - G2's ByteRange arithmetic (`byte_range::check_arithmetic`), plus: the first range ends
//!   after the snapshot, the gap is exactly the placeholder the broker asked for
//!   (`2 × N + 2` bytes, `<` hex `>`), the second range ends at end of file, and the file
//!   grew by at most [`MAX_APPENDED_BYTES`] plus the gap;
//! - **prefix binding**: the first `snapshot_len` bytes hash to the session snapshot's
//!   SHA-256, so the broker only ever signs a revision appended to this session's snapshot.

use super::error::{request_invalid, BrokerError, SIGNATURE_BYTE_RANGE_INVALID};
use crate::signature_verification::byte_range;
use crate::signature_verification::digest::DigestAlgorithm;
use sha2::Digest;
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Bytes the signature revision may add besides the `/Contents` gap.
pub const MAX_APPENDED_BYTES: u64 = 4 * 1024 * 1024;
pub const STAGED_PREFIX: &str = "signing-staged-";
const BUFFER: usize = 64 * 1024;

/// What the main process knows independently of the worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedBinding {
    pub snapshot_len: u64,
    pub snapshot_sha256: [u8; 32],
    /// `/Contents` placeholder size in bytes (hex digits = 2×).
    pub placeholder_bytes: u64,
}

fn range_error(message: &'static str) -> BrokerError {
    BrokerError::new(SIGNATURE_BYTE_RANGE_INVALID, message)
}

/// `signing-<kind>-<32 lowercase hex>.pdf`.
pub fn is_job_file_name(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(".pdf"))
        .is_some_and(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// Opens `name` inside `job_dir` under the rules above and returns the file and its length.
pub fn open_job_file(job_dir: &Path, name: &str, prefix: &str) -> Result<(File, u64), BrokerError> {
    if !is_job_file_name(name, prefix) {
        return Err(request_invalid("İmza hazırlık dosyasının adı geçersiz"));
    }
    let canonical_dir = job_dir
        .canonicalize()
        .map_err(|_| request_invalid("Job dizini doğrulanamadı"))?;
    let path = canonical_dir.join(name);
    let before = std::fs::symlink_metadata(&path)
        .map_err(|_| request_invalid("İmza hazırlık dosyası bulunamadı"))?;
    if !before.file_type().is_file() {
        return Err(request_invalid("İmza hazırlık dosyası düz bir dosya değil"));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(&path)
        .map_err(|_| request_invalid("İmza hazırlık dosyası açılamadı"))?;
    let after = file
        .metadata()
        .map_err(|_| request_invalid("İmza hazırlık dosyası okunamadı"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if after.nlink() != 1 || after.dev() != before.dev() || after.ino() != before.ino() {
            return Err(request_invalid(
                "İmza hazırlık dosyası bağlantılı ya da açılırken değişti",
            ));
        }
    }
    if !after.is_file() || after.len() != before.len() {
        return Err(request_invalid("İmza hazırlık dosyası açılırken değişti"));
    }
    if path.parent() != Some(canonical_dir.as_path()) {
        return Err(request_invalid("İmza hazırlık dosyası job dizininde değil"));
    }
    Ok((file, after.len()))
}

/// Checks the ByteRange against the binding and the file length; returns `[a, b, c, d]`.
pub fn check_range(
    byte_range: [u64; 4],
    file_length: u64,
    binding: &StagedBinding,
) -> Result<byte_range::CheckedByteRange, BrokerError> {
    let values = byte_range
        .iter()
        .map(|value| i64::try_from(*value).map_err(|_| range_error("ByteRange taşıyor")))
        .collect::<Result<Vec<_>, _>>()?;
    let checked = byte_range::check_arithmetic(&values, file_length)
        .map_err(|violation| range_error(violation.message()))?;
    let [_, b, c, d] = byte_range;
    let gap = c
        .checked_sub(b)
        .ok_or(range_error("ByteRange aralıkları sırasız"))?;
    let expected_gap = binding
        .placeholder_bytes
        .checked_mul(2)
        .and_then(|digits| digits.checked_add(2))
        .ok_or(range_error("İmza yer tutucusu taşıyor"))?;
    if gap != expected_gap {
        return Err(range_error(
            "ByteRange boşluğu istenen imza yer tutucusunun boyutunda değil",
        ));
    }
    if b <= binding.snapshot_len {
        return Err(range_error("ByteRange imza revizyonundan önce bitiyor"));
    }
    if c.checked_add(d) != Some(file_length) {
        return Err(range_error("ByteRange dosyanın sonuna kadar uzanmıyor"));
    }
    let limit = binding
        .snapshot_len
        .checked_add(MAX_APPENDED_BYTES)
        .and_then(|limit| limit.checked_add(expected_gap))
        .ok_or(range_error("İmza revizyonu sınırı taşıyor"))?;
    if file_length > limit {
        return Err(range_error("İmza revizyonu boyut sınırını aşıyor"));
    }
    Ok(checked)
}

enum Hasher {
    Sha256(sha2::Sha256),
    Sha384(sha2::Sha384),
    Sha512(sha2::Sha512),
}

impl Hasher {
    fn new(algorithm: DigestAlgorithm) -> Self {
        match algorithm {
            DigestAlgorithm::Sha256 => Self::Sha256(sha2::Sha256::new()),
            DigestAlgorithm::Sha384 => Self::Sha384(sha2::Sha384::new()),
            DigestAlgorithm::Sha512 => Self::Sha512(sha2::Sha512::new()),
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha256(hasher) => hasher.update(bytes),
            Self::Sha384(hasher) => hasher.update(bytes),
            Self::Sha512(hasher) => hasher.update(bytes),
        }
    }

    fn finalize(self) -> Vec<u8> {
        match self {
            Self::Sha256(hasher) => hasher.finalize().to_vec(),
            Self::Sha384(hasher) => hasher.finalize().to_vec(),
            Self::Sha512(hasher) => hasher.finalize().to_vec(),
        }
    }
}

/// Streams the file once: hashes `[0, b)` and `[c, c + d)` with `algorithm`, hashes
/// `[0, snapshot_len)` with SHA-256 for the prefix binding, and checks the gap is `<hex>`.
pub fn hash_staged(
    job_dir: &Path,
    staged_name: &str,
    byte_range: [u64; 4],
    binding: &StagedBinding,
    algorithm: DigestAlgorithm,
) -> Result<Vec<u8>, BrokerError> {
    let (mut file, length) = open_job_file(job_dir, staged_name, STAGED_PREFIX)?;
    check_range(byte_range, length, binding)?;
    let [_, b, c, _] = byte_range;
    let mut document = Hasher::new(algorithm);
    let mut prefix = sha2::Sha256::new();
    let mut buffer = vec![0u8; BUFFER];
    let mut offset: u64 = 0;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| request_invalid("İmza hazırlık dosyası okunamadı"))?;
        if read == 0 {
            break;
        }
        let chunk = buffer
            .get(..read)
            .ok_or(request_invalid("İmza hazırlık dosyası okunamadı"))?;
        let end = offset.saturating_add(read as u64);
        // The part of `chunk` inside `[from, to)` of the file.
        let slice = |from: u64, to: u64| -> &[u8] {
            let start = from.clamp(offset, end).saturating_sub(offset) as usize;
            let stop = to.clamp(offset, end).saturating_sub(offset) as usize;
            chunk.get(start..stop).unwrap_or(&[])
        };
        prefix.update(slice(0, binding.snapshot_len));
        document.update(slice(0, b));
        document.update(slice(c, u64::MAX));
        let gap = slice(b, c);
        let gap_start = b.max(offset);
        for (index, byte) in gap.iter().enumerate() {
            let position = gap_start.saturating_add(index as u64);
            let valid = if position == b {
                *byte == b'<'
            } else if position == c.saturating_sub(1) {
                *byte == b'>'
            } else {
                byte.is_ascii_hexdigit()
            };
            if !valid {
                return Err(range_error("ByteRange boşluğu bir onaltılık dize değil"));
            }
        }
        offset = end;
    }
    if offset != length {
        return Err(request_invalid("İmza hazırlık dosyası okunurken değişti"));
    }
    if prefix.finalize().as_slice() != binding.snapshot_sha256 {
        return Err(range_error(
            "İmza hazırlık dosyası oturumun snapshot'ıyla başlamıyor",
        ));
    }
    Ok(document.finalize())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]
mod tests {
    use super::*;
    use crate::signing_broker::error::*;

    const NAME: &str = "signing-staged-0123456789abcdef0123456789abcdef.pdf";

    struct Staged {
        dir: tempfile::TempDir,
        snapshot: Vec<u8>,
        file: Vec<u8>,
        range: [u64; 4],
        placeholder: u64,
    }

    fn staged(placeholder: u64) -> Staged {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = b"%PDF-1.7\nsnapshot bytes\n%%EOF\n".to_vec();
        let mut file = snapshot.clone();
        file.extend_from_slice(b"1 0 obj <</ByteRange [0 0 0 0] /Contents ");
        let b = file.len() as u64;
        file.push(b'<');
        file.extend(std::iter::repeat_n(b'0', (placeholder * 2) as usize));
        file.push(b'>');
        let c = file.len() as u64;
        file.extend_from_slice(b" >> endobj\ntrailer\n%%EOF\n");
        let d = file.len() as u64 - c;
        std::fs::write(dir.path().join(NAME), &file).unwrap();
        Staged {
            dir,
            snapshot,
            file,
            range: [0, b, c, d],
            placeholder,
        }
    }

    fn binding(staged: &Staged) -> StagedBinding {
        StagedBinding {
            snapshot_len: staged.snapshot.len() as u64,
            snapshot_sha256: sha2::Sha256::digest(&staged.snapshot).into(),
            placeholder_bytes: staged.placeholder,
        }
    }

    fn run(
        staged: &Staged,
        name: &str,
        range: [u64; 4],
        binding: &StagedBinding,
    ) -> Result<Vec<u8>, BrokerError> {
        hash_staged(
            staged.dir.path(),
            name,
            range,
            binding,
            DigestAlgorithm::Sha256,
        )
    }

    #[test]
    fn hashes_exactly_the_two_ranges() {
        let staged = staged(8);
        let digest = run(&staged, NAME, staged.range, &binding(&staged)).unwrap();
        let [_, b, c, _] = staged.range;
        let mut expected = sha2::Sha256::new();
        expected.update(&staged.file[..b as usize]);
        expected.update(&staged.file[c as usize..]);
        assert_eq!(digest, expected.finalize().to_vec());
    }

    #[test]
    fn names_outside_the_pattern_are_refused() {
        let staged = staged(8);
        for name in [
            "../signing-staged-0123456789abcdef0123456789abcdef.pdf",
            "signing-staged-0123456789ABCDEF0123456789abcdef.pdf",
            "signing-staged-0123.pdf",
            "snapshot.pdf",
            "signing-final-0123456789abcdef0123456789abcdef.pdf",
        ] {
            assert_eq!(
                run(&staged, name, staged.range, &binding(&staged))
                    .err()
                    .map(|e| e.code),
                Some(SIGNATURE_BROKER_REQUEST_INVALID),
                "{name}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_hard_links_are_refused() {
        let staged = staged(8);
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("elsewhere.pdf");
        std::fs::write(&target, &staged.file).unwrap();
        let link = "signing-staged-ffffffffffffffffffffffffffffffff.pdf";
        std::os::unix::fs::symlink(&target, staged.dir.path().join(link)).unwrap();
        assert_eq!(
            run(&staged, link, staged.range, &binding(&staged))
                .err()
                .map(|e| e.code),
            Some(SIGNATURE_BROKER_REQUEST_INVALID)
        );
        let hard = "signing-staged-eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee.pdf";
        std::fs::hard_link(staged.dir.path().join(NAME), staged.dir.path().join(hard)).unwrap();
        assert_eq!(
            run(&staged, hard, staged.range, &binding(&staged))
                .err()
                .map(|e| e.code),
            Some(SIGNATURE_BROKER_REQUEST_INVALID)
        );
    }

    #[test]
    fn ranges_breaking_the_rules_are_refused() {
        let staged = staged(8);
        let binding = binding(&staged);
        let [_, b, c, d] = staged.range;
        for (label, range) in [
            ("not from zero", [1, b - 1, c, d]),
            ("short gap", [0, b + 2, c, d]),
            ("overlap", [0, c + 1, c, d]),
            ("not to eof", [0, b, c, d - 1]),
            ("past eof", [0, b, c, d + 1]),
            ("inside snapshot", [0, 3, 3 + (c - b), d + (b - 3)]),
            ("overflow", [0, b, u64::MAX - 1, 10]),
        ] {
            assert_eq!(
                run(&staged, NAME, range, &binding).err().map(|e| e.code),
                Some(SIGNATURE_BYTE_RANGE_INVALID),
                "{label}"
            );
        }
        // Another placeholder size than requested.
        let mut other = binding.clone();
        other.placeholder_bytes = 9;
        assert_eq!(
            run(&staged, NAME, staged.range, &other)
                .err()
                .map(|e| e.code),
            Some(SIGNATURE_BYTE_RANGE_INVALID)
        );
    }

    #[test]
    fn the_prefix_must_be_the_snapshot_and_the_gap_hex() {
        let staged = staged(8);
        let mut wrong = binding(&staged);
        wrong.snapshot_sha256 = [0; 32];
        assert_eq!(
            run(&staged, NAME, staged.range, &wrong)
                .err()
                .map(|e| e.code),
            Some(SIGNATURE_BYTE_RANGE_INVALID)
        );
        let mut bytes = staged.file.clone();
        bytes[staged.range[1] as usize + 3] = b'x';
        std::fs::write(staged.dir.path().join(NAME), &bytes).unwrap();
        assert_eq!(
            run(&staged, NAME, staged.range, &binding(&staged))
                .err()
                .map(|e| e.code),
            Some(SIGNATURE_BYTE_RANGE_INVALID)
        );
    }
}
