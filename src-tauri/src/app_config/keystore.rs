//! Master key persistence for `app_config` private-path encryption.
//!
//! Storage layout: `<config_dir>/.vault/app_config.key`
//! - Windows: master key is sealed via Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`,
//!   current-user scope, `CRYPTPROTECT_UI_FORBIDDEN`, application entropy) and protected by a
//!   current-user-only DACL (`document_session::ensure_windows_current_user_acl`).
//! - Unix (macOS / Linux): stored in an owner-verified, symlink-rejected `0o700` directory with
//!   atomic `0o600` file writes. Honest threat model: protects against plaintext path exposure in
//!   `app_config.json`, unauthorized modification (Encrypt-then-MAC), and other local OS users;
//!   a same-user process with read access to both `app_config.json` and `.vault/app_config.key`
//!   remains outside the Unix local-keyfile boundary until an OS keyring wrapper is approved.

use super::crypto::VaultKey;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zeroize::Zeroize;

pub(crate) const VAULT_DIR_NAME: &str = ".vault";
pub(crate) const KEY_FILE_NAME: &str = "app_config.key";
const KEY_FILE_VERSION: u32 = 1;
const MAX_KEY_FILE_BYTES: usize = 16 * 1024;
#[cfg(windows)]
const DPAPI_PROTECTION: &str = "windows-dpapi";
#[cfg(not(windows))]
const UNIX_FILE_PROTECTION: &str = "os-file-0600";
#[cfg(windows)]
const DPAPI_ENTROPY: &[u8] = b"antigravity-app-config-key-v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyStoreError {
    /// Security boundary failure (symlink, wrong owner UID, non-regular file). Never overwritten.
    SecurityViolation(&'static str),
    /// Key file exists on disk but is corrupt, truncated, or cannot be unwrapped.
    CorruptKeyFile(&'static str),
    /// Filesystem or OS protection error.
    Io(&'static str),
}

impl std::fmt::Display for KeyStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SecurityViolation(msg) | Self::CorruptKeyFile(msg) | Self::Io(msg) => {
                f.write_str(msg)
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredKeyEnvelope {
    v: u32,
    protection: String,
    payload: String,
}

pub(crate) fn vault_dir(config_dir: &Path) -> PathBuf {
    config_dir.join(VAULT_DIR_NAME)
}

pub(crate) fn key_file_path(config_dir: &Path) -> PathBuf {
    vault_dir(config_dir).join(KEY_FILE_NAME)
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

pub(crate) fn tighten_file_permissions(path: &Path) -> Result<(), KeyStoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::symlink_metadata(path)
            .map_err(|_| KeyStoreError::Io("dosya izinleri doğrulanamadı"))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(KeyStoreError::SecurityViolation(
                "hedef dosya düzenli dosya değil",
            ));
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|_| KeyStoreError::Io("dosya izinleri 0600 yapılamadı"))?;
    }
    #[cfg(windows)]
    {
        crate::document_session::ensure_windows_current_user_acl(path, false)
            .map_err(|_| KeyStoreError::Io("Windows dosya erişim denetimi ayarlanamadı"))?;
    }
    Ok(())
}

fn ensure_vault_dir(config_dir: &Path) -> Result<PathBuf, KeyStoreError> {
    fs::create_dir_all(config_dir)
        .map_err(|_| KeyStoreError::Io("AppData dizini oluşturulamadı"))?;
    let dir = vault_dir(config_dir);

    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }

    match builder.create(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(KeyStoreError::Io("kasa dizini oluşturulamadı")),
    }

    verify_vault_dir(&dir, true)?;
    Ok(dir)
}

fn verify_vault_dir(dir: &Path, enforce_permissions: bool) -> Result<(), KeyStoreError> {
    let meta = fs::symlink_metadata(dir)
        .map_err(|_| KeyStoreError::Io("kasa dizini metadata bilgisi okunamadı"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(KeyStoreError::SecurityViolation(
            "kasa dizini sembolik bağlantı veya geçersiz",
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(KeyStoreError::SecurityViolation(
                "kasa dizini başka kullanıcıya ait",
            ));
        }
        if enforce_permissions && (meta.mode() & 0o777) != 0o700 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(|_| KeyStoreError::Io("kasa dizin izni 0700 yapılamadı"))?;
        }
    }
    #[cfg(windows)]
    {
        if enforce_permissions {
            crate::document_session::ensure_windows_current_user_acl(dir, true)
                .map_err(|_| KeyStoreError::Io("kasa dizin ACL ayarı başarısız"))?;
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = enforce_permissions;
    Ok(())
}

fn verify_key_file(path: &Path) -> Result<(), KeyStoreError> {
    let meta = fs::symlink_metadata(path)
        .map_err(|_| KeyStoreError::Io("anahtar dosyası bilgisi okunamadı"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(KeyStoreError::SecurityViolation(
            "anahtar dosyası sembolik bağlantı veya düzenli dosya değil",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(KeyStoreError::SecurityViolation(
                "anahtar dosyası başka kullanıcıya ait",
            ));
        }
    }
    if meta.len() > MAX_KEY_FILE_BYTES as u64 {
        return Err(KeyStoreError::CorruptKeyFile(
            "anahtar dosyası boyut sınırını aşıyor",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn protect_key_bytes(raw: &[u8; 32]) -> Result<(String, String), KeyStoreError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let mut input = raw.to_vec();
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_mut_ptr(),
    };
    let mut entropy = DPAPI_ENTROPY.to_vec();
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            std::ptr::null(),
            &entropy_blob,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    input.zeroize();
    entropy.zeroize();
    if ok == 0 || out_blob.pbData.is_null() {
        return Err(KeyStoreError::Io("Windows DPAPI anahtar koruma başarısız"));
    }

    let protected =
        unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) }.to_vec();
    unsafe {
        LocalFree(out_blob.pbData.cast());
    }
    Ok((DPAPI_PROTECTION.to_string(), STANDARD.encode(&protected)))
}

#[cfg(windows)]
fn unprotect_key_bytes(protection: &str, payload: &str) -> Result<VaultKey, KeyStoreError> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    if protection != DPAPI_PROTECTION {
        return Err(KeyStoreError::CorruptKeyFile(
            "desteklenmeyen anahtar koruma biçimi",
        ));
    }
    let mut protected = STANDARD
        .decode(payload)
        .map_err(|_| KeyStoreError::CorruptKeyFile("anahtar verisi geçersiz"))?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: protected.len() as u32,
        pbData: protected.as_mut_ptr(),
    };
    let mut entropy = DPAPI_ENTROPY.to_vec();
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            &entropy_blob,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    entropy.zeroize();
    if ok == 0 || out_blob.pbData.is_null() {
        return Err(KeyStoreError::CorruptKeyFile(
            "Windows DPAPI anahtar çözme başarısız",
        ));
    }

    let raw_slice =
        unsafe { std::slice::from_raw_parts_mut(out_blob.pbData, out_blob.cbData as usize) };
    let key_result = if raw_slice.len() == 32 {
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(raw_slice);
        Ok(VaultKey::from_bytes(bytes))
    } else {
        Err(KeyStoreError::CorruptKeyFile("anahtar uzunluğu geçersiz"))
    };
    raw_slice.zeroize();
    unsafe {
        LocalFree(out_blob.pbData.cast());
    }
    key_result
}

#[cfg(not(windows))]
fn protect_key_bytes(raw: &[u8; 32]) -> Result<(String, String), KeyStoreError> {
    Ok((UNIX_FILE_PROTECTION.to_string(), STANDARD.encode(raw)))
}

#[cfg(not(windows))]
fn unprotect_key_bytes(protection: &str, payload: &str) -> Result<VaultKey, KeyStoreError> {
    if protection != UNIX_FILE_PROTECTION {
        return Err(KeyStoreError::CorruptKeyFile(
            "desteklenmeyen anahtar koruma biçimi",
        ));
    }
    let mut decoded = STANDARD
        .decode(payload)
        .map_err(|_| KeyStoreError::CorruptKeyFile("anahtar verisi geçersiz"))?;
    if decoded.len() != 32 {
        decoded.zeroize();
        return Err(KeyStoreError::CorruptKeyFile("anahtar uzunluğu geçersiz"));
    }
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&decoded);
    decoded.zeroize();
    Ok(VaultKey::from_bytes(bytes))
}

/// Loads an existing master key if present; returns `Ok(None)` when no key file exists yet.
pub(crate) fn load_existing_key(config_dir: &Path) -> Result<Option<VaultKey>, KeyStoreError> {
    let dir = vault_dir(config_dir);
    let path = key_file_path(config_dir);

    match fs::symlink_metadata(&dir) {
        Ok(_) => verify_vault_dir(&dir, false)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(KeyStoreError::Io("kasa dizini okunamadı")),
    }

    match fs::symlink_metadata(&path) {
        Ok(_) => verify_key_file(&path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(KeyStoreError::Io("anahtar dosyası okunamadı")),
    }

    let mut raw_bytes = fs::read(&path).map_err(|_| KeyStoreError::Io("anahtar okunamadı"))?;
    if raw_bytes.len() > MAX_KEY_FILE_BYTES {
        raw_bytes.zeroize();
        return Err(KeyStoreError::CorruptKeyFile(
            "anahtar dosyası boyut sınırını aşıyor",
        ));
    }
    let parsed: Result<StoredKeyEnvelope, _> = serde_json::from_slice(&raw_bytes);
    raw_bytes.zeroize();
    let mut envelope =
        parsed.map_err(|_| KeyStoreError::CorruptKeyFile("anahtar dosyası geçerli JSON değil"))?;
    if envelope.v != KEY_FILE_VERSION {
        envelope.payload.zeroize();
        return Err(KeyStoreError::CorruptKeyFile(
            "anahtar sürümü desteklenmiyor",
        ));
    }
    let key = unprotect_key_bytes(&envelope.protection, &envelope.payload);
    envelope.payload.zeroize();
    key.map(Some)
}

fn write_key_atomically(config_dir: &Path, key: &VaultKey) -> Result<(), KeyStoreError> {
    let dir = ensure_vault_dir(config_dir)?;
    let path = dir.join(KEY_FILE_NAME);
    if fs::symlink_metadata(&path).is_ok() {
        verify_key_file(&path)?;
    }

    let (protection, mut payload) = protect_key_bytes(key.as_bytes())?;
    let envelope = StoredKeyEnvelope {
        v: KEY_FILE_VERSION,
        protection,
        payload: std::mem::take(&mut payload),
    };
    let mut serialized = serde_json::to_vec(&envelope)
        .map_err(|_| KeyStoreError::Io("anahtar serileştirilemedi"))?;
    drop(envelope);

    let write_res = crate::document_io::write_atomically(&path, |staged| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            staged.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        staged.write_all(&serialized)
    });
    serialized.zeroize();

    write_res.map_err(|_| KeyStoreError::Io("anahtar dosyası atomik olarak yazılamadı"))?;
    tighten_file_permissions(&path)?;
    Ok(())
}

fn quarantine_corrupt_key_file(config_dir: &Path) -> Result<(), KeyStoreError> {
    let dir = vault_dir(config_dir);
    let path = key_file_path(config_dir);
    verify_vault_dir(&dir, true)?;
    // Verify not symlink / wrong owner before touching.
    let meta = fs::symlink_metadata(&path)
        .map_err(|_| KeyStoreError::Io("bozuk anahtar dosyası bulunamadı"))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(KeyStoreError::SecurityViolation(
            "anahtar dosyası sembolik bağlantı",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } {
            return Err(KeyStoreError::SecurityViolation(
                "anahtar dosyası başka kullanıcıya ait",
            ));
        }
    }

    let _ = tighten_file_permissions(&path);
    let quarantine = dir.join(format!(
        "app_config.key.corrupt-{}-{}.json",
        unix_millis(),
        uuid::Uuid::new_v4().simple()
    ));
    fs::rename(&path, &quarantine)
        .map_err(|_| KeyStoreError::Io("bozuk anahtar dosyası kenara alınamadı"))?;
    let _ = tighten_file_permissions(&quarantine);
    tracing::warn!(
        code = "APP_CONFIG_KEY_QUARANTINED",
        "Okunamayan kasa anahtar dosyası kenara alındı; yeni anahtar üretiliyor"
    );
    Ok(())
}

/// Loads the existing master key, creates a fresh one if absent, or (when `recover_corrupt` is
/// `true`) quarantines a corrupt key file and creates a fresh key so writes are never bricked.
pub(crate) fn load_or_create_key(
    config_dir: &Path,
    recover_corrupt: bool,
) -> Result<VaultKey, KeyStoreError> {
    match load_existing_key(config_dir) {
        Ok(Some(key)) => Ok(key),
        Ok(None) => {
            let fresh = VaultKey::generate();
            write_key_atomically(config_dir, &fresh)?;
            Ok(fresh)
        }
        Err(KeyStoreError::CorruptKeyFile(_)) if recover_corrupt => {
            quarantine_corrupt_key_file(config_dir)?;
            let fresh = VaultKey::generate();
            write_key_atomically(config_dir, &fresh)?;
            Ok(fresh)
        }
        Err(error) => Err(error),
    }
}
