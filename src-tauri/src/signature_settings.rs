//! Persistent signature trust-store and LTV/TSA configuration (`signature_settings.json`).
//!
//! Security invariants:
//! - Stored atomically in `<app_data_dir>/signature_settings.json` (`0o600` on Unix) via
//!   `document_io::write_atomically`, bounded at 1 MiB.
//! - Zero secrets: custom trust anchors are public X.509 CA certificates only (private keys
//!   rejected by `signature_trust::validate_settings`). TSA endpoints require `https://` and
//!   reject embedded credentials (`signature_ltv::validate_tsa_endpoint`).
//! - Fail-closed offline defaults: `ltv.offline_only == true`,
//!   `ltv.allow_revocation_network == false`, empty `tsa_endpoints`.
//! - Corrupt or oversized settings files are quarantined (`signature_settings.corrupt-*.json`)
//!   instead of silently dropped or blocking startup.
//! - `import_trust_anchor_file` rejects symlinks, app private temp-root paths, non-regular
//!   files, and files larger than 512 KiB before parsing with `parse_trust_anchor_bytes`.

use crate::document_session::{DocumentSessionError, DocumentSessionStore};
use crate::signature_ltv::SignatureLtvSettings;
use crate::signature_trust::settings::{SignatureTrustSettings, MAX_TRUST_ANCHOR_INPUT_BYTES};
use crate::signature_trust::CustomTrustAnchor;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::Manager;

const SETTINGS_FILE: &str = "signature_settings.json";
pub const MAX_SIGNATURE_SETTINGS_BYTES: usize = 1024 * 1024;
const MAX_IMPORT_PATH_BYTES: usize = 4096;

pub const SIGNATURE_SETTINGS_INVALID: &str = "SIGNATURE_SETTINGS_INVALID";
pub const SIGNATURE_SETTINGS_IO_FAILED: &str = "SIGNATURE_SETTINGS_IO_FAILED";
pub const SIGNATURE_TRUST_ANCHOR_INVALID: &str = "SIGNATURE_TRUST_ANCHOR_INVALID";

/// Combined persistent signature trust-store and LTV/TSA settings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SignatureSettings {
    pub trust: SignatureTrustSettings,
    pub ltv: SignatureLtvSettings,
}

fn settings_dir(app: &tauri::AppHandle) -> Result<PathBuf, DocumentSessionError> {
    app.path().app_data_dir().map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_SETTINGS_IO_FAILED,
            format!("AppData dizini çözümlenemedi: {error}"),
        )
    })
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

/// Validates both trust and LTV sections of [`SignatureSettings`].
pub fn validate_signature_settings(
    settings: &SignatureSettings,
) -> Result<(), DocumentSessionError> {
    crate::signature_trust::validate_settings(&settings.trust).map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_SETTINGS_INVALID,
            format!("Güven deposu ayarları geçersiz: {error}"),
        )
    })?;
    settings.ltv.validate().map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_SETTINGS_INVALID,
            format!("Zaman damgası / LTV ayarları geçersiz: {error}"),
        )
    })?;
    Ok(())
}

/// Reads persisted signature settings from `dir`, returning defaults if missing or if a
/// corrupt/invalid file was quarantined.
pub fn read_signature_settings_in(dir: &Path) -> Result<SignatureSettings, DocumentSessionError> {
    let path = dir.join(SETTINGS_FILE);
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SignatureSettings::default());
        }
        Err(error) => {
            return Err(DocumentSessionError::new(
                SIGNATURE_SETTINGS_IO_FAILED,
                format!("İmza ayarları dosyası açılamadı: {error}"),
            ));
        }
    };

    let mut bytes = Vec::new();
    let limit = (MAX_SIGNATURE_SETTINGS_BYTES as u64).saturating_add(1);
    file.take(limit).read_to_end(&mut bytes).map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_SETTINGS_IO_FAILED,
            format!("İmza ayarları dosyası okunamadı: {error}"),
        )
    })?;

    let parse_result: Result<SignatureSettings, String> =
        if bytes.len() > MAX_SIGNATURE_SETTINGS_BYTES {
            Err(format!(
                "imza ayarları dosyası {} bayt sınırını aşıyor",
                MAX_SIGNATURE_SETTINGS_BYTES
            ))
        } else {
            match serde_json::from_slice::<SignatureSettings>(&bytes) {
                Ok(parsed) => match validate_signature_settings(&parsed) {
                    Ok(()) => Ok(parsed),
                    Err(err) => Err(err.message),
                },
                Err(err) => Err(format!("geçersiz JSON: {err}")),
            }
        };

    match parse_result {
        Ok(settings) => Ok(settings),
        Err(reason) => {
            let quarantine = dir.join(format!("signature_settings.corrupt-{}.json", unix_millis()));
            fs::rename(&path, &quarantine).map_err(|error| {
                DocumentSessionError::new(
                    SIGNATURE_SETTINGS_IO_FAILED,
                    format!(
                        "Okunamayan imza ayarları dosyası kenara alınamadı ({reason}): {error}"
                    ),
                )
            })?;
            Ok(SignatureSettings::default())
        }
    }
}

/// Validates and atomically persists [`SignatureSettings`] in `dir`.
pub fn write_signature_settings_in(
    dir: &Path,
    settings: &SignatureSettings,
) -> Result<SignatureSettings, DocumentSessionError> {
    validate_signature_settings(settings)?;
    let bytes = serde_json::to_vec_pretty(settings).map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_SETTINGS_INVALID,
            format!("İmza ayarları kodlanamadı: {error}"),
        )
    })?;
    if bytes.len() > MAX_SIGNATURE_SETTINGS_BYTES {
        return Err(DocumentSessionError::new(
            SIGNATURE_SETTINGS_INVALID,
            format!(
                "İmza ayarları boyutu {} bayt sınırını aşıyor",
                MAX_SIGNATURE_SETTINGS_BYTES
            ),
        ));
    }
    fs::create_dir_all(dir).map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_SETTINGS_IO_FAILED,
            format!("AppData dizini oluşturulamadı: {error}"),
        )
    })?;
    crate::document_io::write_atomically(&dir.join(SETTINGS_FILE), |staged| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            staged.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        staged.write_all(&bytes)
    })
    .map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_SETTINGS_IO_FAILED,
            format!("İmza ayarları atomik olarak yazılamadı: {error}"),
        )
    })?;
    Ok(settings.clone())
}

/// Reads persisted signature settings for the active Tauri application handle.
pub fn read_signature_settings_for_app(
    app: &tauri::AppHandle,
) -> Result<SignatureSettings, DocumentSessionError> {
    let dir = settings_dir(app)?;
    read_signature_settings_in(&dir)
}

/// Imports and validates one or more CA certificates from a user-selected PEM/DER file.
///
/// Rejects symlinks, files inside the application's private temp root, non-regular files,
/// and files larger than 512 KiB.
pub fn import_trust_anchor_from_path(
    file_path: &str,
    label: Option<&str>,
    private_temp_root: &Path,
) -> Result<Vec<CustomTrustAnchor>, DocumentSessionError> {
    if file_path.trim().is_empty()
        || file_path.len() > MAX_IMPORT_PATH_BYTES
        || file_path.contains('\0')
    {
        return Err(DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            "Sertifika dosya yolu geçersiz",
        ));
    }

    let path = Path::new(file_path);
    let sym_meta = fs::symlink_metadata(path).map_err(|_| {
        DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            "Sertifika dosyası bulunamadı veya okunamadı",
        )
    })?;
    if sym_meta.file_type().is_symlink() {
        return Err(DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            "Sembolik bağlantılar (symlink) kök sertifika olarak içe aktarılamaz",
        ));
    }
    if !sym_meta.is_file() {
        return Err(DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            "Seçilen yol düzenli bir dosya değil",
        ));
    }

    let canonical = path.canonicalize().map_err(|_| {
        DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            "Sertifika dosya yolu çözümlenemedi",
        )
    })?;
    if let Ok(canonical_private_root) = private_temp_root.canonicalize() {
        if canonical.starts_with(&canonical_private_root) {
            return Err(DocumentSessionError::new(
                crate::signature_signing::SIGNATURE_TARGET_PROTECTED_PATH,
                "Uygulamanın özel geçici dizinindeki dosyalar içe aktarılamaz",
            ));
        }
    }

    let max_bytes = MAX_TRUST_ANCHOR_INPUT_BYTES as u64;
    if sym_meta.len() > max_bytes {
        return Err(DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            format!(
                "Sertifika dosyası çok büyük (en fazla {} bayt)",
                MAX_TRUST_ANCHOR_INPUT_BYTES
            ),
        ));
    }

    let mut open_opts = fs::OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = open_opts.open(path).map_err(|_| {
        DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            "Sertifika dosyası açılamadı",
        )
    })?;

    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|_| {
            DocumentSessionError::new(
                SIGNATURE_TRUST_ANCHOR_INVALID,
                "Sertifika dosyası okunamadı",
            )
        })?;
    if bytes.len() > MAX_TRUST_ANCHOR_INPUT_BYTES {
        return Err(DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            format!(
                "Sertifika dosyası çok büyük (en fazla {} bayt)",
                MAX_TRUST_ANCHOR_INPUT_BYTES
            ),
        ));
    }

    crate::signature_trust::parse_trust_anchor_bytes(&bytes, label).map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_TRUST_ANCHOR_INVALID,
            format!("Kök sertifika doğrulanamadı: {error}"),
        )
    })
}

#[tauri::command]
pub async fn get_signature_settings(
    app: tauri::AppHandle,
) -> Result<SignatureSettings, DocumentSessionError> {
    let dir = settings_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || read_signature_settings_in(&dir))
        .await
        .map_err(|error| {
            DocumentSessionError::new(
                SIGNATURE_SETTINGS_IO_FAILED,
                format!("İmza ayarları okuma görevi tamamlanamadı: {error}"),
            )
        })?
}

#[tauri::command]
pub async fn save_signature_settings(
    app: tauri::AppHandle,
    settings: SignatureSettings,
) -> Result<SignatureSettings, DocumentSessionError> {
    let dir = settings_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || write_signature_settings_in(&dir, &settings))
        .await
        .map_err(|error| {
            DocumentSessionError::new(
                SIGNATURE_SETTINGS_IO_FAILED,
                format!("İmza ayarları yazma görevi tamamlanamadı: {error}"),
            )
        })?
}

#[tauri::command]
pub async fn import_trust_anchor_file(
    file_path: String,
    label: Option<String>,
    store: tauri::State<'_, DocumentSessionStore>,
) -> Result<Vec<CustomTrustAnchor>, DocumentSessionError> {
    let private_temp_root = store.temp_root.clone();
    tauri::async_runtime::spawn_blocking(move || {
        import_trust_anchor_from_path(&file_path, label.as_deref(), &private_temp_root)
    })
    .await
    .map_err(|error| {
        DocumentSessionError::new(
            SIGNATURE_SETTINGS_IO_FAILED,
            format!("Kök sertifika içe aktarma görevi tamamlanamadı: {error}"),
        )
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signature_ltv::TsaEndpointConfig;

    #[test]
    fn missing_settings_file_returns_fail_closed_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let settings = read_signature_settings_in(dir.path()).unwrap();
        assert_eq!(settings, SignatureSettings::default());
        assert!(settings.trust.use_platform_trust_store);
        assert!(settings.trust.custom_trust_anchors_pem.is_empty());
        assert!(settings.ltv.offline_only);
        assert!(!settings.ltv.allow_revocation_network);
        assert!(settings.ltv.tsa_endpoints.is_empty());
        assert!(settings.ltv.default_tsa_id.is_none());
    }

    #[test]
    fn valid_settings_round_trip_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SignatureSettings {
            trust: SignatureTrustSettings {
                use_platform_trust_store: false,
                custom_trust_anchors_pem: Vec::new(),
            },
            ltv: SignatureLtvSettings {
                tsa_endpoints: vec![TsaEndpointConfig {
                    id: "tsa-1".into(),
                    label: "Example TSA".into(),
                    url: "https://tsa.example.org/tsr".into(),
                    timeout_secs: 10,
                    enabled: true,
                }],
                default_tsa_id: Some("tsa-1".into()),
                offline_only: false,
                allow_revocation_network: true,
                allow_http_for_ocsp_crl: true,
            },
        };
        let saved = write_signature_settings_in(dir.path(), &settings).unwrap();
        assert_eq!(saved, settings);
        let reloaded = read_signature_settings_in(dir.path()).unwrap();
        assert_eq!(reloaded, settings);
    }

    #[test]
    fn save_rejects_unknown_default_tsa_and_http_tsa_url() {
        let dir = tempfile::tempdir().unwrap();
        let bad_default = SignatureSettings {
            trust: SignatureTrustSettings::default(),
            ltv: SignatureLtvSettings {
                tsa_endpoints: Vec::new(),
                default_tsa_id: Some("missing-id".into()),
                ..SignatureLtvSettings::default()
            },
        };
        let err = write_signature_settings_in(dir.path(), &bad_default).unwrap_err();
        assert_eq!(err.code, SIGNATURE_SETTINGS_INVALID);

        let http_tsa = SignatureSettings {
            trust: SignatureTrustSettings::default(),
            ltv: SignatureLtvSettings {
                tsa_endpoints: vec![TsaEndpointConfig {
                    id: "tsa-http".into(),
                    label: "Insecure TSA".into(),
                    url: "http://tsa.example.org/tsr".into(),
                    timeout_secs: 10,
                    enabled: true,
                }],
                default_tsa_id: Some("tsa-http".into()),
                ..SignatureLtvSettings::default()
            },
        };
        let err = write_signature_settings_in(dir.path(), &http_tsa).unwrap_err();
        assert_eq!(err.code, SIGNATURE_SETTINGS_INVALID);
    }

    #[test]
    fn unknown_json_fields_and_corrupt_file_are_quarantined_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE);
        fs::write(&path, br#"{"trust":{},"ltv":{},"unexpected_secret":"x"}"#).unwrap();

        let loaded = read_signature_settings_in(dir.path()).unwrap();
        assert_eq!(loaded, SignatureSettings::default());
        assert!(!path.exists());
        let quarantined: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("signature_settings.corrupt-")
            })
            .collect();
        assert_eq!(quarantined.len(), 1);
    }

    #[test]
    fn import_rejects_private_temp_root_oversized_and_private_key() {
        let temp_root = tempfile::tempdir().unwrap();
        let inside_private = temp_root.path().join("ca.pem");
        fs::write(&inside_private, b"not-a-cert").unwrap();
        let err =
            import_trust_anchor_from_path(inside_private.to_str().unwrap(), None, temp_root.path())
                .unwrap_err();
        assert_eq!(
            err.code,
            crate::signature_signing::SIGNATURE_TARGET_PROTECTED_PATH
        );

        let user_dir = tempfile::tempdir().unwrap();
        let oversized = user_dir.path().join("big.pem");
        fs::write(&oversized, vec![b'A'; MAX_TRUST_ANCHOR_INPUT_BYTES + 1]).unwrap();
        let err =
            import_trust_anchor_from_path(oversized.to_str().unwrap(), None, temp_root.path())
                .unwrap_err();
        assert_eq!(err.code, SIGNATURE_TRUST_ANCHOR_INVALID);

        let key_file = user_dir.path().join("key.pem");
        fs::write(
            &key_file,
            b"-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        let err = import_trust_anchor_from_path(key_file.to_str().unwrap(), None, temp_root.path())
            .unwrap_err();
        assert_eq!(err.code, SIGNATURE_TRUST_ANCHOR_INVALID);
    }

    #[cfg(unix)]
    #[test]
    fn import_rejects_symlinks() {
        let temp_root = tempfile::tempdir().unwrap();
        let user_dir = tempfile::tempdir().unwrap();
        let real = user_dir.path().join("real.pem");
        let link = user_dir.path().join("link.pem");
        fs::write(&real, b"placeholder").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let err = import_trust_anchor_from_path(link.to_str().unwrap(), None, temp_root.path())
            .unwrap_err();
        assert_eq!(err.code, SIGNATURE_TRUST_ANCHOR_INVALID);
    }
}
