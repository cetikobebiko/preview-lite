//! Uygulama ayarları (`app_config.json`): son açılan dosyalar, belge görünüm durumu,
//! okuma analitiği ve harici doğrulama ayarları.
//!
//! Gizlilik ve güvenlik mimarisi (Madde 37):
//! - `externalValidation` (özellikle `external_validation/session.rs` tarafından doğrudan okunan
//!   `verapdfPath`) ve yol içermeyen diğer üst düzey ayarlar `app_config.json` kökünde düz JSON
//!   olarak kalır (`<= MAX_CONFIG_BYTES`).
//! - Kullanıcı dosya yolu taşıyan bölümler (`recentFiles`, `documentStates`, `readingAnalytics`)
//!   diskte asla düz metin saklanmaz; ayrılmış `_privatePathsVault` zarfı içinde kimlik
//!   doğrulamalı şifreleme (Encrypt-then-MAC: HKDF-SHA256 + RFC 8439 ChaCha20 + HMAC-SHA256,
//!   512 bayt uzunluk dolgusu) ile saklanır.
//! - Eski düz metin `app_config.json` dosyaları ilk okumada otomatik olarak şifreli biçime
//!   geçirilir ve düz metin yollar diskten atomik yazımla temizlenir.
//! - Bozuk JSON, kurcalanmış kasa zarfı, karma düz-metin+kasa enjeksiyonu veya kayıp/bozuk
//!   anahtar durumlarında fail-closed davranılır: dosya silinmeden `app_config.corrupt-*.json`
//!   (`0o600` / mevcut kullanıcı ACL) olarak kenara alınır ve frontend varsayılanlarla başlar.
//! - Taşınmış/silinmiş dosya denetimi ve yeniden konumlandırma (`check_recent_files_status`,
//!   `relocate_recent_file`) ana süreçte kesinlikle PDFium/lopdf açmaz ve dosya içeriği okumaz.

mod crypto;
mod keystore;
mod recent_files;

pub use recent_files::{RecentFileAvailability, RecentFileStatusEntry};

use crypto::{VaultBuffer, VaultEnvelope};
use keystore::{tighten_file_permissions, KeyStoreError};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::Manager;

const CONFIG_FILE: &str = "app_config.json";
const PRIVATE_VAULT_FIELD: &str = "_privatePathsVault";
const PRIVATE_PATH_KEYS: [&str; 3] = ["recentFiles", "documentStates", "readingAnalytics"];

/// Son 20 dosya ve sınırlı sayıda belge durumu bunun çok altında kalır.
pub(crate) const MAX_CONFIG_BYTES: usize = 1024 * 1024;

static CONFIG_IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn config_lock() -> &'static Mutex<()> {
    CONFIG_IO_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelocateRecentFileResult {
    pub config_json: String,
    pub transferred_document_state: bool,
    pub transferred_reading_analytics: bool,
}

fn config_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|error| format!("AppData dizini çözümlenemedi: {error}"))
}

fn collect_private_roots(app: &tauri::AppHandle, app_data_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = app_data_dir {
        roots.push(dir.to_path_buf());
    }
    if let Some(store) = app.try_state::<crate::document_session::DocumentSessionStore>() {
        roots.push(store.temp_root.clone());
        if let Some(history_root) = store.persistent_history_root() {
            roots.push(history_root);
        }
    }
    roots
}

/// Kayıtlı ayarları döndürür (şifreli yol kasasını şeffaf biçimde çözerek ve eski düz metin
/// dosyaları otomatik geçirerek); dosya yoksa ya da kenara alındıysa `None`.
#[tauri::command]
pub async fn read_app_config(app: tauri::AppHandle) -> Result<Option<String>, String> {
    let dir = config_dir(&app)?;
    // Dosya I/O'su UI thread'ini ve async worker'ları bloklamasın.
    tauri::async_runtime::spawn_blocking(move || read_config_in(&dir))
        .await
        .map_err(|error| format!("Ayar okuma görevi tamamlanamadı: {error}"))?
}

/// Ayarları atomik olarak yazar: yol taşıyan bölümler şifrelenir, `externalValidation` gibi
/// yol içermeyen alanlar kök JSON'da korunur.
#[tauri::command]
pub async fn write_app_config(app: tauri::AppHandle, contents: String) -> Result<(), String> {
    let dir = config_dir(&app)?;
    tauri::async_runtime::spawn_blocking(move || write_config_in(&dir, &contents))
        .await
        .map_err(|error| format!("Ayar yazma görevi tamamlanamadı: {error}"))?
}

/// Son dosyaların varlık ve erişilebilirlik durumunu PDF açmadan ve içerik okumadan denetler.
#[tauri::command]
pub async fn check_recent_files_status(
    paths: Vec<String>,
    app: tauri::AppHandle,
) -> Result<Vec<RecentFileStatusEntry>, String> {
    let app_data_dir = app.path().app_data_dir().ok();
    let private_roots = collect_private_roots(&app, app_data_dir.as_deref());
    tauri::async_runtime::spawn_blocking(move || {
        recent_files::check_recent_files_status_with_roots(&paths, &private_roots)
    })
    .await
    .map_err(|error| format!("Son dosya durum denetimi tamamlanamadı: {error}"))?
}

/// Eksik/taşınmış bir son dosya kaydını yeni konuma bağlar; `documentStates` ve
/// `readingAnalytics` verilerini koruyarak aktarır ve ayarları atomik/şifreli kaydeder.
#[tauri::command]
pub async fn relocate_recent_file(
    old_path: String,
    new_path: String,
    app: tauri::AppHandle,
) -> Result<RelocateRecentFileResult, String> {
    let dir = config_dir(&app)?;
    let private_roots = collect_private_roots(&app, Some(&dir));
    tauri::async_runtime::spawn_blocking(move || {
        relocate_recent_file_in(&dir, &old_path, &new_path, &private_roots)
    })
    .await
    .map_err(|error| format!("Son dosya yeniden konumlandırma görevi tamamlanamadı: {error}"))?
}

pub(crate) fn read_config_in(dir: &Path) -> Result<Option<String>, String> {
    let _guard = config_lock().lock();
    read_config_locked(dir)
}

pub(crate) fn write_config_in(dir: &Path, contents: &str) -> Result<(), String> {
    let _guard = config_lock().lock();
    write_config_locked(dir, contents)
}

pub(crate) fn relocate_recent_file_in(
    dir: &Path,
    old_path: &str,
    new_path: &str,
    private_roots: &[PathBuf],
) -> Result<RelocateRecentFileResult, String> {
    if !recent_files::is_valid_recent_path_syntax(old_path)
        || !recent_files::is_valid_recent_path_syntax(new_path)
    {
        return Err("Geçersiz dosya yolu.".to_string());
    }

    let status = recent_files::inspect_recent_file_status(new_path, private_roots);
    match status.status {
        RecentFileAvailability::Exists => {}
        RecentFileAvailability::Missing => {
            return Err("Seçilen hedef dosya bulunamadı.".to_string());
        }
        RecentFileAvailability::Unreadable => {
            return Err("Seçilen hedef dosya okunamıyor veya desteklenmiyor.".to_string());
        }
    }

    let _guard = config_lock().lock();
    let Some(current_json) = read_config_locked(dir)? else {
        return Err("Yeniden konumlandırılacak kayıt bulunamadı.".to_string());
    };
    let mut root = parse_json_object(current_json.as_bytes())?;

    let in_recent = root
        .get("recentFiles")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(old_path)));
    let in_states = root
        .get("documentStates")
        .and_then(Value::as_object)
        .is_some_and(|map| map.contains_key(old_path));
    let in_analytics = root
        .get("readingAnalytics")
        .and_then(Value::as_object)
        .is_some_and(|map| map.contains_key(old_path));

    if !in_recent && !in_states && !in_analytics {
        return Err("Yeniden konumlandırılacak kayıt bulunamadı.".to_string());
    }

    if old_path == new_path {
        let serialized = serde_json::to_string(&Value::Object(root))
            .map_err(|_| "Ayar içeriği kodlanamadı.".to_string())?;
        return Ok(RelocateRecentFileResult {
            config_json: serialized,
            transferred_document_state: false,
            transferred_reading_analytics: false,
        });
    }

    if let Some(Value::Array(items)) = root.get_mut("recentFiles") {
        let mut updated = Vec::with_capacity(items.len());
        let mut seen_new = false;
        for item in items.drain(..) {
            if item.as_str() == Some(old_path) || item.as_str() == Some(new_path) {
                if !seen_new {
                    updated.push(Value::String(new_path.to_string()));
                    seen_new = true;
                }
            } else {
                updated.push(item);
            }
        }
        *items = updated;
    }

    let mut transferred_document_state = false;
    if let Some(Value::Object(states)) = root.get_mut("documentStates") {
        if let Some(old_state) = states.remove(old_path) {
            states.insert(new_path.to_string(), old_state);
            transferred_document_state = true;
        }
    }

    let mut transferred_reading_analytics = false;
    if let Some(Value::Object(analytics)) = root.get_mut("readingAnalytics") {
        if let Some(old_entry) = analytics.remove(old_path) {
            analytics.insert(new_path.to_string(), old_entry);
            transferred_reading_analytics = true;
        }
    }

    let updated_json = serde_json::to_string(&Value::Object(root))
        .map_err(|_| "Güncellenen ayar içeriği kodlanamadı.".to_string())?;
    write_config_locked(dir, &updated_json)?;

    Ok(RelocateRecentFileResult {
        config_json: updated_json,
        transferred_document_state,
        transferred_reading_analytics,
    })
}

fn read_bounded_config_file(path: &Path) -> Result<Option<Vec<u8>>, ReadFileError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadFileError::Io),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(ReadFileError::SecurityViolation);
    }

    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadFileError::Io),
    };
    let mut bytes = Vec::new();
    let limit = (MAX_CONFIG_BYTES as u64).saturating_add(1);
    file.take(limit)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadFileError::Io)?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(ReadFileError::Oversized);
    }
    Ok(Some(bytes))
}

enum ReadFileError {
    SecurityViolation,
    Oversized,
    Io,
}

fn read_config_locked(dir: &Path) -> Result<Option<String>, String> {
    let path = dir.join(CONFIG_FILE);
    let bytes = match read_bounded_config_file(&path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(ReadFileError::Oversized) => {
            quarantine_corrupt_config(dir, &path, "oversized")?;
            return Ok(None);
        }
        Err(ReadFileError::SecurityViolation) => {
            return Err("Ayar dosyası sembolik bağlantı veya geçersiz dosya türü.".to_string());
        }
        Err(ReadFileError::Io) => {
            return Err("Ayar dosyası okunamadı.".to_string());
        }
    };

    let mut root = match parse_json_object(&bytes) {
        Ok(obj) => obj,
        Err(_) => {
            quarantine_corrupt_config(dir, &path, "invalid_json")?;
            return Ok(None);
        }
    };

    let has_vault = root.contains_key(PRIVATE_VAULT_FIELD);
    let has_plaintext_private = PRIVATE_PATH_KEYS.iter().any(|key| root.contains_key(*key));

    // Karma durum (hem şifreli kasa hem düz metin yol alanı) downgrade/enjeksiyon sayılır.
    if has_vault && has_plaintext_private {
        quarantine_corrupt_config(dir, &path, "mixed_plaintext_and_vault")?;
        return Ok(None);
    }

    if has_vault {
        let vault_value = match root.remove(PRIVATE_VAULT_FIELD) {
            Some(value) => value,
            None => {
                quarantine_corrupt_config(dir, &path, "invalid_vault_envelope")?;
                return Ok(None);
            }
        };
        let envelope: VaultEnvelope = match serde_json::from_value(vault_value) {
            Ok(env) => env,
            Err(_) => {
                quarantine_corrupt_config(dir, &path, "invalid_vault_envelope")?;
                return Ok(None);
            }
        };

        let master_key = match keystore::load_existing_key(dir) {
            Ok(Some(key)) => key,
            Ok(None) => {
                quarantine_corrupt_config(dir, &path, "vault_key_missing")?;
                return Ok(None);
            }
            Err(KeyStoreError::CorruptKeyFile(_)) => {
                quarantine_corrupt_config(dir, &path, "vault_key_corrupt")?;
                return Ok(None);
            }
            Err(KeyStoreError::SecurityViolation(msg)) => {
                return Err(format!("Ayar kasası güvenlik hatası: {msg}"));
            }
            Err(KeyStoreError::Io(msg)) => {
                return Err(format!("Ayar anahtarı okunamadı: {msg}"));
            }
        };

        let decrypted = match crypto::open(&master_key, &envelope) {
            Ok(buf) => buf,
            Err(_) => {
                quarantine_corrupt_config(dir, &path, "vault_authentication_failed")?;
                return Ok(None);
            }
        };

        let private_map = match parse_private_payload(decrypted.as_slice()) {
            Ok(map) => map,
            Err(_) => {
                quarantine_corrupt_config(dir, &path, "invalid_vault_payload")?;
                return Ok(None);
            }
        };
        drop(decrypted);

        for (key, value) in private_map {
            root.insert(key, value);
        }
        return serde_json::to_string(&Value::Object(root))
            .map(Some)
            .map_err(|_| "Ayar içeriği kodlanamadı.".to_string());
    }

    if has_plaintext_private {
        // Eski düz metin ayar dosyasını ilk okumada otomatik olarak şifreli kasaya geçir ve
        // düz metin yolları diskten atomik yazımla temizle.
        let logical_json = serde_json::to_string(&Value::Object(root.clone()))
            .map_err(|_| "Eski ayar içeriği kodlanamadı.".to_string())?;
        write_object_locked(dir, root)?;
        tracing::info!(
            code = "APP_CONFIG_MIGRATED_TO_VAULT",
            "Eski düz metin ayar dosyası şifreli yol kasasına geçirildi"
        );
        return Ok(Some(logical_json));
    }

    // Yalnız yol içermeyen ayarlar (ör. externalValidation) varsa olduğu gibi döndür.
    serde_json::to_string(&Value::Object(root))
        .map(Some)
        .map_err(|_| "Ayar içeriği kodlanamadı.".to_string())
}

fn write_config_locked(dir: &Path, contents: &str) -> Result<(), String> {
    let root = parse_json_object(contents.as_bytes())?;
    if root.contains_key(PRIVATE_VAULT_FIELD) {
        return Err("Ayar içeriği ayrılmış kasa anahtarını içeremez.".to_string());
    }
    write_object_locked(dir, root)
}

fn write_object_locked(dir: &Path, mut root: Map<String, Value>) -> Result<(), String> {
    let mut private_map = Map::new();
    for key in PRIVATE_PATH_KEYS {
        if let Some(value) = root.remove(key) {
            private_map.insert(key.to_string(), value);
        }
    }

    if !private_map.is_empty() {
        let master_key = keystore::load_or_create_key(dir, true)
            .map_err(|error| format!("Ayar kasası anahtarı hazırlanamadı: {error}"))?;
        let private_bytes = VaultBuffer::new(
            serde_json::to_vec(&Value::Object(private_map))
                .map_err(|_| "Özel ayar bölümü kodlanamadı.".to_string())?,
        );
        let envelope = crypto::seal(&master_key, private_bytes.as_slice())
            .map_err(|error| format!("Özel ayar bölümü şifrelenemedi: {error}"))?;
        drop(private_bytes);
        let envelope_value = serde_json::to_value(envelope)
            .map_err(|_| "Şifreli kasa zarfı kodlanamadı.".to_string())?;
        root.insert(PRIVATE_VAULT_FIELD.to_string(), envelope_value);
    }

    debug_assert!(!PRIVATE_PATH_KEYS.iter().any(|key| root.contains_key(*key)));

    // Önce okunaklı biçim dene; sınır aşılırsa sıkı JSON'a düş, yine aşılırsa reddet.
    let serialized = match serde_json::to_vec_pretty(&Value::Object(root.clone())) {
        Ok(bytes) if bytes.len() <= MAX_CONFIG_BYTES => bytes,
        _ => {
            let compact = serde_json::to_vec(&Value::Object(root))
                .map_err(|_| "Ayar dosyası kodlanamadı.".to_string())?;
            if compact.len() > MAX_CONFIG_BYTES {
                return Err(format!(
                    "Şifreli ayar içeriği {} bayt; sınır {MAX_CONFIG_BYTES} bayt",
                    compact.len()
                ));
            }
            compact
        }
    };

    fs::create_dir_all(dir).map_err(|_| "AppData dizini oluşturulamadı.".to_string())?;
    let target = dir.join(CONFIG_FILE);
    if let Ok(meta) = fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err("Ayar dosyası sembolik bağlantı veya geçersiz dosya türü.".to_string());
        }
    }

    crate::document_io::write_atomically(&target, |staged| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            staged.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        staged.write_all(&serialized)
    })
    .map_err(|_| "Ayar dosyası atomik olarak yazılamadı.".to_string())?;

    tighten_file_permissions(&target)
        .map_err(|error| format!("Ayar dosyası izinleri sıkılaştırılamadı: {error}"))?;
    Ok(())
}

fn parse_json_object(bytes: &[u8]) -> Result<Map<String, Value>, String> {
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(format!(
            "ayar içeriği {} bayt; sınır {MAX_CONFIG_BYTES} bayt",
            bytes.len()
        ));
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("ayar içeriği bir JSON nesnesi değil".to_string()),
        Err(_) => Err("ayar içeriği geçerli JSON değil".to_string()),
    }
}

fn parse_private_payload(bytes: &[u8]) -> Result<Map<String, Value>, String> {
    let map = parse_json_object(bytes)?;
    if map
        .keys()
        .any(|key| !PRIVATE_PATH_KEYS.contains(&key.as_str()))
    {
        return Err("kasa içeriği izin verilmeyen anahtar taşıyor".to_string());
    }
    Ok(map)
}

fn quarantine_corrupt_config(dir: &Path, path: &Path, reason_code: &str) -> Result<(), String> {
    // Eski düz metin/geniş izinli dosya karantinaya taşınırken de izinleri 0600/ACL'e sıkılaştır.
    let _ = tighten_file_permissions(path);
    let quarantine = dir.join(format!(
        "app_config.corrupt-{}-{}.json",
        unix_millis(),
        uuid::Uuid::new_v4().simple()
    ));
    fs::rename(path, &quarantine)
        .map_err(|_| format!("Okunamayan ayar dosyası kenara alınamadı ({reason_code})."))?;
    let _ = tighten_file_permissions(&quarantine);
    tracing::warn!(
        code = "APP_CONFIG_QUARANTINED",
        reason = reason_code,
        "Ayar dosyası okunamadı veya doğrulanamadı; kenara alındı, varsayılanlarla devam ediliyor"
    );
    Ok(())
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entries(dir: &Path) -> Vec<String> {
        let mut names = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    fn parse_json(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn missing_config_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_config_in(dir.path()).unwrap(), None);
    }

    #[test]
    fn write_encrypts_paths_at_rest_and_round_trips_logically() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("com.preview.lite");
        let secret_pdf = "/vault-fixture/Confidential-Merger-2026/board-deck.pdf";
        let secret_pdf_2 = "/vault-fixture/Medical/lab-results-private.pdf";
        let verapdf = "/opt/homebrew/bin/verapdf";

        let input = json!({
            "recentFiles": [secret_pdf, secret_pdf_2],
            "documentStates": {
                secret_pdf: { "page": 7, "scale": 1.5 },
                secret_pdf_2: { "page": 2, "scale": 1.0 }
            },
            "readingAnalytics": {
                secret_pdf: {
                    "totalReadingSeconds": 420,
                    "sessionCount": 3,
                    "visitedPageCount": 5,
                    "visitedPageRanges": "0-4",
                    "lastReadAt": "2026-12-30T10:00:00.000Z"
                }
            },
            "externalValidation": {
                "verapdfPath": verapdf
            },
            "smartDarkMode": true
        });

        write_config_in(&dir, &input.to_string()).unwrap();

        // Diskte hiçbir dosyada düz metin kullanıcı PDF yolu sızmamalı!
        let disk_raw = fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(!disk_raw.contains("Confidential-Merger-2026"));
        assert!(!disk_raw.contains("board-deck.pdf"));
        assert!(!disk_raw.contains("lab-results-private.pdf"));
        assert!(!disk_raw.contains("\"recentFiles\""));
        assert!(!disk_raw.contains("\"documentStates\""));
        assert!(!disk_raw.contains("\"readingAnalytics\""));

        // externalValidation.verapdfPath diskte external_validation/session.rs için doğrudan okunabilir kalmalı!
        assert_eq!(
            crate::external_validation::session::read_configured_verapdf_path(&dir).as_deref(),
            Some(verapdf)
        );
        let disk_json = parse_json(&disk_raw);
        assert_eq!(disk_json["smartDarkMode"], true);
        assert!(disk_json[PRIVATE_VAULT_FIELD].is_object());

        // Anahtar dosyası da kullanıcı yolu içermez.
        let key_raw = fs::read_to_string(keystore::key_file_path(&dir)).unwrap();
        assert!(!key_raw.contains("Confidential-Merger-2026"));

        // Okuma şeffaf biçimde orijinal mantıksal nesneyi döndürür (kasa alanı gizli).
        let read_back = read_config_in(&dir).unwrap().unwrap();
        let parsed = parse_json(&read_back);
        assert_eq!(parsed, input);
        assert!(parsed.get(PRIVATE_VAULT_FIELD).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_config_or_vault_or_key_is_rejected_without_following() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside.json");
        fs::write(&outside, b"{\"untouched\":true}").unwrap();

        // 1. Symlink app_config.json -> okuma ve yazma reddeder, hedefe dokunmaz.
        let dir1 = root.path().join("cfg1");
        fs::create_dir_all(&dir1).unwrap();
        std::os::unix::fs::symlink(&outside, dir1.join(CONFIG_FILE)).unwrap();
        assert!(read_config_in(&dir1).is_err());
        assert!(write_config_in(&dir1, "{\"recentFiles\":[\"/a.pdf\"]}").is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"{\"untouched\":true}");

        // 2. Symlink .vault -> yazma reddeder.
        let dir2 = root.path().join("cfg2");
        let outside_dir = root.path().join("outside-dir");
        fs::create_dir_all(&dir2).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();
        std::os::unix::fs::symlink(&outside_dir, keystore::vault_dir(&dir2)).unwrap();
        assert!(write_config_in(&dir2, "{\"recentFiles\":[\"/a.pdf\"]}").is_err());

        // 3. Symlink app_config.key -> yazma ve okuma reddeder, hedefe dokunmaz.
        let dir3 = root.path().join("cfg3");
        fs::create_dir_all(keystore::vault_dir(&dir3)).unwrap();
        std::os::unix::fs::symlink(&outside, keystore::key_file_path(&dir3)).unwrap();
        assert!(write_config_in(&dir3, "{\"recentFiles\":[\"/a.pdf\"]}").is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"{\"untouched\":true}");
    }

    #[test]
    fn write_replaces_the_previous_config_whole_without_leftover_temps() {
        let dir = tempfile::tempdir().unwrap();
        write_config_in(dir.path(), &format!("{{\"pad\":\"{}\"}}", "x".repeat(4096))).unwrap();
        write_config_in(dir.path(), "{\"recentFiles\":[]}").unwrap();

        let parsed = parse_json(&read_config_in(dir.path()).unwrap().unwrap());
        assert_eq!(parsed, json!({"recentFiles": []}));
        assert_eq!(entries(dir.path()), [keystore::VAULT_DIR_NAME, CONFIG_FILE]);
    }

    #[test]
    fn write_rejects_reserved_vault_key_non_object_invalid_and_oversized_without_touching_file() {
        let dir = tempfile::tempdir().unwrap();
        write_config_in(dir.path(), "{\"keep\":true}").unwrap();
        let before = fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
        let oversized = format!("{{\"pad\":\"{}\"}}", "x".repeat(MAX_CONFIG_BYTES));

        for contents in [
            "[]",
            "\"text\"",
            "{\"truncated\":",
            oversized.as_str(),
            "{\"_privatePathsVault\":{\"v\":1}}",
        ] {
            assert!(
                write_config_in(dir.path(), contents).is_err(),
                "{contents:.30}"
            );
        }
        assert_eq!(
            fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap(),
            before
        );
    }

    #[test]
    fn legacy_plaintext_config_migrates_automatically_and_scrubs_disk_paths() {
        let dir = tempfile::tempdir().unwrap();
        let secret_path = "/vault-fixture/TaxReturns/2026-return.pdf";
        let legacy = json!({
            "recentFiles": [secret_path],
            "documentStates": {
                secret_path: { "page": 11, "scale": 1.25 }
            },
            "readingAnalytics": {
                secret_path: { "totalReadingSeconds": 90, "sessionCount": 1, "visitedPageCount": 2, "visitedPageRanges": "0,10", "lastReadAt": null }
            },
            "externalValidation": { "verapdfPath": "/usr/local/bin/verapdf" }
        });
        fs::write(dir.path().join(CONFIG_FILE), legacy.to_string()).unwrap();

        // İlk okuma eski veriyi tam döndürür ve diski şifreli biçime geçirir.
        let migrated = parse_json(&read_config_in(dir.path()).unwrap().unwrap());
        assert_eq!(migrated, legacy);

        // Diskte artık düz metin yol kalmamalı.
        let on_disk = fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap();
        assert!(!on_disk.contains("TaxReturns"));
        assert!(!on_disk.contains("2026-return.pdf"));
        assert!(!on_disk.contains("\"recentFiles\""));
        assert!(on_disk.contains(PRIVATE_VAULT_FIELD));
        assert_eq!(
            crate::external_validation::session::read_configured_verapdf_path(dir.path())
                .as_deref(),
            Some("/usr/local/bin/verapdf")
        );

        // Sonraki okuma şifreli kasadan aynı veriyi açar.
        let reread = parse_json(&read_config_in(dir.path()).unwrap().unwrap());
        assert_eq!(reread, legacy);
    }

    #[test]
    fn tampered_vault_mixed_plaintext_wrong_key_and_corrupt_key_quarantine_fail_closed() {
        // 1. Kurcalanmış ciphertext -> karantina + None.
        let dir = tempfile::tempdir().unwrap();
        write_config_in(
            dir.path(),
            &json!({"recentFiles": ["/secret/a.pdf"], "externalValidation": {"verapdfPath": "/opt/bin/verapdf"}}).to_string(),
        )
        .unwrap();
        let mut raw_val = parse_json(&fs::read_to_string(dir.path().join(CONFIG_FILE)).unwrap());
        let ct = raw_val[PRIVATE_VAULT_FIELD]["ciphertext"]
            .as_str()
            .unwrap()
            .to_string();
        let mut flipped = ct.into_bytes();
        flipped[5] = if flipped[5] == b'A' { b'B' } else { b'A' };
        raw_val[PRIVATE_VAULT_FIELD]["ciphertext"] =
            Value::String(String::from_utf8(flipped).unwrap());
        fs::write(dir.path().join(CONFIG_FILE), raw_val.to_string()).unwrap();

        assert_eq!(read_config_in(dir.path()).unwrap(), None);
        assert!(entries(dir.path())
            .iter()
            .any(|name| name.starts_with("app_config.corrupt-")));

        // 2. Karma düz metin + kasa (downgrade/enjeksiyon girişimi) -> karantina + None.
        let dir2 = tempfile::tempdir().unwrap();
        write_config_in(dir2.path(), &json!({"recentFiles": ["/a.pdf"]}).to_string()).unwrap();
        let mut mixed = parse_json(&fs::read_to_string(dir2.path().join(CONFIG_FILE)).unwrap());
        mixed["recentFiles"] = json!(["/injected.pdf"]);
        fs::write(dir2.path().join(CONFIG_FILE), mixed.to_string()).unwrap();
        assert_eq!(read_config_in(dir2.path()).unwrap(), None);
        assert!(entries(dir2.path())
            .iter()
            .any(|name| name.starts_with("app_config.corrupt-")));

        // 3. Yanlış anahtar (başka kasanın anahtarı kopyalanırsa) -> karantina + None.
        let dir3 = tempfile::tempdir().unwrap();
        let dir_other = tempfile::tempdir().unwrap();
        write_config_in(dir3.path(), &json!({"recentFiles": ["/a.pdf"]}).to_string()).unwrap();
        write_config_in(
            dir_other.path(),
            &json!({"recentFiles": ["/b.pdf"]}).to_string(),
        )
        .unwrap();
        fs::copy(
            keystore::key_file_path(dir_other.path()),
            keystore::key_file_path(dir3.path()),
        )
        .unwrap();
        assert_eq!(read_config_in(dir3.path()).unwrap(), None);
        assert!(entries(dir3.path())
            .iter()
            .any(|name| name.starts_with("app_config.corrupt-")));

        // 4. Bozuk anahtar dosyası -> okuma karantinaya alır, sonraki yazım yeni anahtarla kurtulur!
        let dir4 = tempfile::tempdir().unwrap();
        write_config_in(dir4.path(), &json!({"recentFiles": ["/a.pdf"]}).to_string()).unwrap();
        fs::write(keystore::key_file_path(dir4.path()), b"{corrupt-key").unwrap();
        assert_eq!(read_config_in(dir4.path()).unwrap(), None);
        assert!(entries(dir4.path())
            .iter()
            .any(|name| name.starts_with("app_config.corrupt-")));

        // Sonraki yazım sonsuza dek kilitlenmez; bozuk anahtarı kenara alıp temiz anahtarla yazar.
        write_config_in(
            dir4.path(),
            &json!({"recentFiles": ["/recovered.pdf"]}).to_string(),
        )
        .unwrap();
        let recovered = parse_json(&read_config_in(dir4.path()).unwrap().unwrap());
        assert_eq!(recovered, json!({"recentFiles": ["/recovered.pdf"]}));
        assert!(entries(&keystore::vault_dir(dir4.path()))
            .iter()
            .any(|name| name.starts_with("app_config.key.corrupt-")));
    }

    #[test]
    fn unreadable_config_is_quarantined_instead_of_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(CONFIG_FILE),
            b"{\"recentFiles\": [\"/a.pdf\"",
        )
        .unwrap();

        assert_eq!(read_config_in(dir.path()).unwrap(), None);

        let names = entries(dir.path());
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].starts_with("app_config.corrupt-"), "{names:?}");
        assert_eq!(
            fs::read(dir.path().join(&names[0])).unwrap(),
            b"{\"recentFiles\": [\"/a.pdf\""
        );
        // The next save starts a fresh config next to the preserved copy.
        write_config_in(dir.path(), "{}").unwrap();
        assert_eq!(read_config_in(dir.path()).unwrap().as_deref(), Some("{}"));
    }

    #[cfg(unix)]
    #[test]
    fn write_and_quarantine_enforce_strict_unix_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);

        write_config_in(dir.path(), "{\"recentFiles\":[\"/a.pdf\"]}").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(keystore::vault_dir(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(keystore::key_file_path(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        // Even if an older file had permissive permissions, rewriting tightens it to 0o600.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_config_in(dir.path(), "{\"recentFiles\":[\"/b.pdf\"]}").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // Permissive corrupt file gets tightened to 0o600 when quarantined.
        fs::write(&path, b"{not json").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read_config_in(dir.path()).unwrap(), None);
        let corrupt = entries(dir.path())
            .into_iter()
            .find(|name| name.starts_with("app_config.corrupt-"))
            .unwrap();
        assert_eq!(
            fs::metadata(dir.path().join(corrupt))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn check_recent_files_status_classifies_existing_missing_unreadable_and_security_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let private_root = root.path().join("private-sessions");
        let public_dir = root.path().join("docs");
        fs::create_dir_all(&private_root).unwrap();
        fs::create_dir_all(&public_dir).unwrap();

        let existing = public_dir.join("report.pdf");
        // Not even valid PDF bytes: proves we inspect metadata without PDFium/lopdf.
        fs::write(&existing, b"plain bytes").unwrap();
        let missing = public_dir.join("moved-away.pdf");
        let private_file = private_root.join("working.pdf");
        fs::write(&private_file, b"%PDF-1.4").unwrap();

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut paths = vec![
            existing.to_string_lossy().to_string(),
            missing.to_string_lossy().to_string(),
            public_dir.to_string_lossy().to_string(),
            private_file.to_string_lossy().to_string(),
            "relative/doc.pdf".to_string(),
            "".to_string(),
        ];

        #[cfg(unix)]
        let (live_link, dangling_link, fifo_path) = {
            let live = public_dir.join("link.pdf");
            std::os::unix::fs::symlink(&existing, &live).unwrap();
            let dangling = public_dir.join("dangling.pdf");
            std::os::unix::fs::symlink(&missing, &dangling).unwrap();
            let fifo = public_dir.join("pipe.pdf");
            let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
            paths.push(live.to_string_lossy().to_string());
            paths.push(dangling.to_string_lossy().to_string());
            paths.push(fifo.to_string_lossy().to_string());
            (live, dangling, fifo)
        };

        let results =
            recent_files::check_recent_files_status_with_roots(&paths, &[private_root]).unwrap();
        assert_eq!(results.len(), paths.len());
        assert_eq!(results[0].status, RecentFileAvailability::Exists);
        assert_eq!(results[0].size_bytes, Some(11));
        assert!(results[0].modified_unix_ms.is_some());
        assert_eq!(results[1].status, RecentFileAvailability::Missing);
        assert_eq!(results[2].status, RecentFileAvailability::Unreadable);
        assert_eq!(results[3].status, RecentFileAvailability::Unreadable);
        assert_eq!(results[4].status, RecentFileAvailability::Unreadable);
        assert_eq!(results[5].status, RecentFileAvailability::Unreadable);

        #[cfg(unix)]
        {
            let _ = (live_link, dangling_link, fifo_path);
            assert_eq!(results[6].status, RecentFileAvailability::Unreadable);
            assert_eq!(results[7].status, RecentFileAvailability::Missing);
            assert_eq!(results[8].status, RecentFileAvailability::Unreadable);
        }

        // Empty list returns empty vec cleanly.
        assert_eq!(
            recent_files::check_recent_files_status_with_roots(&[], &[]).unwrap(),
            Vec::new()
        );
        // Oversized list is rejected.
        let too_many = vec!["/a.pdf".to_string(); recent_files::MAX_RECENT_STATUS_PATHS + 1];
        assert!(recent_files::check_recent_files_status_with_roots(&too_many, &[]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn check_recent_files_status_reports_chmod_000_as_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("no-read.pdf");
        fs::write(&locked, b"secret").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        // Skip if running as privileged root where mode 000 is still readable.
        if fs::File::open(&locked).is_ok() {
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
            return;
        }

        let res = recent_files::check_recent_files_status_with_roots(
            &[locked.to_string_lossy().to_string()],
            &[],
        )
        .unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(res[0].status, RecentFileAvailability::Unreadable);
    }

    #[test]
    fn relocate_recent_file_transfers_state_and_analytics_and_keeps_disk_encrypted() {
        let root = tempfile::tempdir().unwrap();
        let cfg_dir = root.path().join("appdata");
        let docs_dir = root.path().join("docs");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::create_dir_all(&docs_dir).unwrap();

        let old_path = docs_dir.join("old-location.pdf");
        let new_path = docs_dir.join("new-location.pdf");
        let other_path = docs_dir.join("other.pdf");
        fs::write(&new_path, b"not-opened-by-pdfium").unwrap();
        fs::write(&other_path, b"other").unwrap();

        let old_str = old_path.to_string_lossy().to_string();
        let new_str = new_path.to_string_lossy().to_string();
        let other_str = other_path.to_string_lossy().to_string();

        let initial = json!({
            "recentFiles": [old_str, other_str],
            "documentStates": {
                old_str.clone(): { "page": 14, "scale": 1.75 },
                other_str.clone(): { "page": 1, "scale": 1.0 }
            },
            "readingAnalytics": {
                old_str.clone(): {
                    "totalReadingSeconds": 600,
                    "sessionCount": 4,
                    "visitedPageCount": 12,
                    "visitedPageRanges": "0-11",
                    "lastReadAt": "2026-12-30T09:00:00.000Z"
                }
            },
            "externalValidation": { "verapdfPath": "/opt/homebrew/bin/verapdf" }
        });
        write_config_in(&cfg_dir, &initial.to_string()).unwrap();

        // Missing destination must fail without altering config.
        let missing_dest = docs_dir.join("does-not-exist.pdf");
        assert!(relocate_recent_file_in(
            &cfg_dir,
            &old_str,
            &missing_dest.to_string_lossy(),
            std::slice::from_ref(&cfg_dir),
        )
        .is_err());

        // Valid relocate transfers state + analytics and preserves list slot order.
        let result =
            relocate_recent_file_in(&cfg_dir, &old_str, &new_str, std::slice::from_ref(&cfg_dir))
                .unwrap();
        assert!(result.transferred_document_state);
        assert!(result.transferred_reading_analytics);

        let updated = parse_json(&result.config_json);
        assert_eq!(updated["recentFiles"], json!([new_str, other_str]));
        assert!(updated["documentStates"].get(&old_str).is_none());
        assert_eq!(
            updated["documentStates"][&new_str],
            json!({ "page": 14, "scale": 1.75 })
        );
        assert!(updated["readingAnalytics"].get(&old_str).is_none());
        assert_eq!(
            updated["readingAnalytics"][&new_str]["totalReadingSeconds"],
            600
        );
        assert_eq!(
            updated["externalValidation"]["verapdfPath"],
            "/opt/homebrew/bin/verapdf"
        );

        // Diskte ne eski ne yeni yol düz metin bulunmamalı!
        let disk_raw = fs::read_to_string(cfg_dir.join(CONFIG_FILE)).unwrap();
        assert!(!disk_raw.contains("old-location.pdf"));
        assert!(!disk_raw.contains("new-location.pdf"));

        // old_path == new_path mevcut kaydı silmeden başarılı döner.
        let same =
            relocate_recent_file_in(&cfg_dir, &new_str, &new_str, std::slice::from_ref(&cfg_dir))
                .unwrap();
        assert!(!same.transferred_document_state);
        assert!(!same.transferred_reading_analytics);
        let same_json = parse_json(&same.config_json);
        assert_eq!(
            same_json["documentStates"][&new_str],
            json!({ "page": 14, "scale": 1.75 })
        );

        // Kayıtta olmayan bir old_path için hata döner.
        let unknown = docs_dir.join("unknown.pdf");
        assert!(relocate_recent_file_in(
            &cfg_dir,
            &unknown.to_string_lossy(),
            &new_str,
            std::slice::from_ref(&cfg_dir),
        )
        .is_err());
    }

    #[test]
    fn relocate_preserves_existing_new_path_state_when_old_path_has_none_and_deduplicates_recent() {
        let root = tempfile::tempdir().unwrap();
        let cfg_dir = root.path().join("appdata");
        let docs_dir = root.path().join("docs");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::create_dir_all(&docs_dir).unwrap();

        let old_path = docs_dir.join("missing.pdf");
        let new_path = docs_dir.join("already-present.pdf");
        fs::write(&new_path, b"content").unwrap();

        let old_str = old_path.to_string_lossy().to_string();
        let new_str = new_path.to_string_lossy().to_string();

        write_config_in(
            &cfg_dir,
            &json!({
                "recentFiles": [old_str, new_str],
                "documentStates": {
                    new_str.clone(): { "page": 5, "scale": 1.1 }
                }
            })
            .to_string(),
        )
        .unwrap();

        let result =
            relocate_recent_file_in(&cfg_dir, &old_str, &new_str, std::slice::from_ref(&cfg_dir))
                .unwrap();
        assert!(!result.transferred_document_state);
        assert!(!result.transferred_reading_analytics);
        let parsed = parse_json(&result.config_json);
        assert_eq!(parsed["recentFiles"], json!([new_str]));
        assert_eq!(
            parsed["documentStates"][&new_str],
            json!({ "page": 5, "scale": 1.1 })
        );
    }
}
