fn main() {
    // tauri-build externalBin dosyasının var olmasını bekler; önce derlenmeli.
    compile_macos_helper();
    let windows_attributes = if embed_windows_app_manifest() {
        tauri_build::WindowsAttributes::new_without_app_manifest()
    } else {
        tauri_build::WindowsAttributes::new()
    };
    tauri_build::try_build(tauri_build::Attributes::new().windows_attributes(windows_attributes))
        .expect("failed to run tauri-build");

    let manifest_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("docs")
        .join("engineering")
        .join("platform-support.json");

    let manifest_content =
        std::fs::read_to_string(&manifest_path).expect("Failed to read platform-support.json");

    let manifest: serde_json::Value =
        serde_json::from_str(&manifest_content).expect("Failed to parse platform-support.json");

    let platforms = manifest
        .get("platforms")
        .and_then(|p| p.as_array())
        .expect("platforms array not found in platform-support.json");

    let linux_runtime = platforms
        .iter()
        .find(|platform| {
            platform.get("targetTriple").and_then(|t| t.as_str())
                == Some("x86_64-unknown-linux-gnu")
        })
        .and_then(|p| p.get("runtime"))
        .expect("Linux x86_64 runtime record not found in platform-support.json");

    let windows_runtime = platforms
        .iter()
        .find(|platform| {
            platform.get("targetTriple").and_then(|t| t.as_str()) == Some("x86_64-pc-windows-msvc")
        })
        .and_then(|p| p.get("runtime"));

    let macos_runtime = platforms
        .iter()
        .find(|platform| {
            platform.get("targetTriple").and_then(|t| t.as_str()) == Some("aarch64-apple-darwin")
        })
        .and_then(|p| p.get("runtime"));

    let linux_sha256_str = linux_runtime.get("sha256").and_then(|s| s.as_str());
    let linux_byte_length = linux_runtime.get("byteLength").and_then(|b| b.as_u64());
    let linux_version = linux_runtime
        .get("versionOrRevision")
        .and_then(|v| v.as_str());
    let linux_architecture = linux_runtime
        .get("architecture")
        .and_then(|a| a.as_str())
        .unwrap_or("x86_64");
    let linux_runtime_filename = linux_runtime
        .get("runtimeFileName")
        .and_then(|f| f.as_str())
        .unwrap_or("libpdfium.so");
    let linux_supply_chain_status = linux_runtime
        .get("supplyChainStatus")
        .and_then(|s| s.as_str())
        .unwrap_or("INCOMPLETE");
    let linux_expected_staged_path = linux_runtime
        .get("expectedStagedPath")
        .and_then(|p| p.as_str())
        .unwrap_or("src-tauri/lib/libpdfium.so");
    let linux_expected_packaged_location = linux_runtime
        .get("expectedPackagedLocation")
        .and_then(|p| p.as_str())
        .unwrap_or("resourceDir/lib/libpdfium.so");

    let linux_sha256_bytes = linux_sha256_str.map(|s| {
        let mut bytes = [0u8; 32];
        let decoded = hex::decode(s).expect("Invalid SHA-256 hex");
        bytes.copy_from_slice(&decoded);
        bytes
    });

    let (
        windows_sha256_bytes,
        windows_byte_length,
        windows_version,
        windows_architecture,
        windows_runtime_filename,
        windows_supply_chain_status,
        windows_expected_staged_path,
        windows_expected_packaged_location,
    ) = if let Some(wr) = windows_runtime {
        let sha256_str = wr.get("sha256").and_then(|s| s.as_str());
        let byte_length = wr.get("byteLength").and_then(|b| b.as_u64());
        let version = wr.get("versionOrRevision").and_then(|v| v.as_str());
        let architecture = wr
            .get("architecture")
            .and_then(|a| a.as_str())
            .unwrap_or("x86_64");
        let runtime_filename = wr
            .get("runtimeFileName")
            .and_then(|f| f.as_str())
            .unwrap_or("pdfium.dll");
        let supply_chain_status = wr
            .get("supplyChainStatus")
            .and_then(|s| s.as_str())
            .unwrap_or("INCOMPLETE");
        let expected_staged_path = wr
            .get("expectedStagedPath")
            .and_then(|p| p.as_str())
            .unwrap_or("src-tauri/lib/pdfium.dll");
        let expected_packaged_location = wr
            .get("expectedPackagedLocation")
            .and_then(|p| p.as_str())
            .unwrap_or("resourceDir/lib/pdfium.dll");

        let sha256_bytes = sha256_str.map(|s| {
            let mut bytes = [0u8; 32];
            let decoded = hex::decode(s).expect("Invalid SHA-256 hex");
            bytes.copy_from_slice(&decoded);
            bytes
        });

        (
            sha256_bytes,
            byte_length,
            version,
            architecture,
            runtime_filename,
            supply_chain_status,
            expected_staged_path,
            expected_packaged_location,
        )
    } else {
        (
            None,
            None,
            None,
            "x86_64",
            "pdfium.dll",
            "INCOMPLETE",
            "src-tauri/lib/pdfium.dll",
            "resourceDir/lib/pdfium.dll",
        )
    };

    let (
        macos_sha256_bytes,
        macos_byte_length,
        macos_version,
        macos_architecture,
        macos_runtime_filename,
        macos_supply_chain_status,
        macos_expected_staged_path,
        macos_expected_packaged_location,
    ) = if let Some(mr) = macos_runtime {
        let sha256_str = mr.get("sha256").and_then(|s| s.as_str());
        let byte_length = mr.get("byteLength").and_then(|b| b.as_u64());
        let version = mr.get("versionOrRevision").and_then(|v| v.as_str());
        let architecture = mr
            .get("architecture")
            .and_then(|a| a.as_str())
            .unwrap_or("arm64");
        let runtime_filename = mr
            .get("runtimeFileName")
            .and_then(|f| f.as_str())
            .unwrap_or("libpdfium.dylib");
        let supply_chain_status = mr
            .get("supplyChainStatus")
            .and_then(|s| s.as_str())
            .unwrap_or("INCOMPLETE");
        let expected_staged_path = mr
            .get("expectedStagedPath")
            .and_then(|p| p.as_str())
            .unwrap_or("src-tauri/lib/libpdfium.dylib");
        let expected_packaged_location = mr
            .get("expectedPackagedLocation")
            .and_then(|p| p.as_str())
            .unwrap_or("resourceDir/lib/libpdfium.dylib");

        let sha256_bytes = sha256_str.map(|s| {
            let mut bytes = [0u8; 32];
            let decoded = hex::decode(s).expect("Invalid SHA-256 hex");
            bytes.copy_from_slice(&decoded);
            bytes
        });

        (
            sha256_bytes,
            byte_length,
            version,
            architecture,
            runtime_filename,
            supply_chain_status,
            expected_staged_path,
            expected_packaged_location,
        )
    } else {
        (
            None,
            None,
            None,
            "arm64",
            "libpdfium.dylib",
            "INCOMPLETE",
            "src-tauri/lib/libpdfium.dylib",
            "resourceDir/lib/libpdfium.dylib",
        )
    };

    // Pre-package verification for Windows runtime (release builds only, when targeting Windows)
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_else(|_| {
        std::env::var("TARGET")
            .ok()
            .and_then(|t| t.split('-').nth(2).map(|s| s.to_string()))
            .unwrap_or_else(|| std::env::consts::OS.to_string())
    });

    if !cfg!(debug_assertions) && target_os == "windows" {
        verify_windows_runtime_pre_package(
            windows_expected_staged_path,
            windows_sha256_bytes,
            windows_byte_length,
            windows_architecture,
            windows_supply_chain_status,
        );
    }

    if !cfg!(debug_assertions) && target_os == "linux" {
        verify_linux_runtime_pre_package(
            linux_expected_staged_path,
            linux_sha256_bytes,
            linux_byte_length,
            linux_architecture,
            linux_supply_chain_status,
        );
    }

    if !cfg!(debug_assertions) && target_os == "macos" {
        verify_macos_runtime_pre_package(
            macos_expected_staged_path,
            macos_sha256_bytes,
            macos_byte_length,
            macos_architecture,
            macos_supply_chain_status,
        );
    }

    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let dest_path = out_dir.join("runtime_metadata.rs");

    let mut content = String::new();
    content.push_str("// Generated by build.rs from platform-support.json\n");
    content.push_str("// DO NOT EDIT MANUALLY\n\n");

    // Linux constants
    content.push_str("/// Expected SHA-256 of the packaged Linux PDFium runtime (libpdfium.so).\n");
    content.push_str("/// None if supply chain metadata is incomplete (current state).\n");
    content.push_str("pub const LINUX_EXPECTED_SHA256: Option<[u8; 32]> = ");
    match linux_sha256_bytes {
        Some(bytes) => {
            content.push_str("Some([");
            for (i, b) in bytes.iter().enumerate() {
                if i > 0 {
                    content.push_str(", ");
                }
                content.push_str(&format!("0x{:02x}", b));
            }
            content.push_str("])\n");
        }
        None => {
            content.push_str("None\n");
        }
    }
    content.push_str(";\n\n");

    content.push_str("/// Expected byte length of the packaged Linux PDFium runtime.\n");
    content.push_str("/// None if supply chain metadata is incomplete.\n");
    content.push_str(&format!(
        "pub const LINUX_EXPECTED_BYTE_LENGTH: Option<u64> = {};\n\n",
        linux_byte_length
            .map(|v| format!("Some({v})"))
            .unwrap_or("None".to_string())
    ));

    content.push_str("/// Expected version/revision of the packaged Linux PDFium runtime.\n");
    content.push_str("/// None if supply chain metadata is incomplete.\n");
    content.push_str(&format!(
        "pub const LINUX_EXPECTED_VERSION: Option<&str> = {};\n\n",
        linux_version
            .map(|v| format!("Some({v:?})"))
            .unwrap_or("None".to_string())
    ));

    content.push_str("/// Expected architecture of the packaged Linux PDFium runtime.\n");
    content.push_str(&format!(
        "pub const LINUX_EXPECTED_ARCH: &str = \"{}\";\n\n",
        linux_architecture
    ));

    content.push_str("/// Expected runtime filename for Linux.\n");
    content.push_str(&format!(
        "pub const LINUX_RUNTIME_FILENAME: &str = \"{}\";\n\n",
        linux_runtime_filename
    ));

    content.push_str("/// Supply chain status for Linux runtime.\n");
    content.push_str(&format!(
        "pub const LINUX_SUPPLY_CHAIN_STATUS: &str = \"{}\";\n\n",
        linux_supply_chain_status
    ));

    content.push_str("/// Expected staged path in repository (source of truth for bundling).\n");
    content.push_str(&format!(
        "pub const LINUX_EXPECTED_STAGED_PATH: &str = \"{}\";\n\n",
        linux_expected_staged_path
    ));

    content.push_str("/// Expected packaged location at runtime (Tauri resourceDir).\n");
    content.push_str(&format!(
        "pub const LINUX_EXPECTED_PACKAGED_LOCATION: &str = \"{}\";\n\n",
        linux_expected_packaged_location
    ));

    // Windows constants
    content.push_str("/// Expected SHA-256 of the packaged Windows PDFium runtime (pdfium.dll).\n");
    content.push_str("/// None if supply chain metadata is incomplete (current state).\n");
    content.push_str("pub const WINDOWS_EXPECTED_SHA256: Option<[u8; 32]> = ");
    match windows_sha256_bytes {
        Some(bytes) => {
            content.push_str("Some([");
            for (i, b) in bytes.iter().enumerate() {
                if i > 0 {
                    content.push_str(", ");
                }
                content.push_str(&format!("0x{:02x}", b));
            }
            content.push_str("])\n");
        }
        None => {
            content.push_str("None\n");
        }
    }
    content.push_str(";\n\n");

    content.push_str("/// Expected byte length of the packaged Windows PDFium runtime.\n");
    content.push_str("/// None if supply chain metadata is incomplete.\n");
    content.push_str(&format!(
        "pub const WINDOWS_EXPECTED_BYTE_LENGTH: Option<u64> = {};\n\n",
        windows_byte_length
            .map(|v| format!("Some({v})"))
            .unwrap_or("None".to_string())
    ));

    content.push_str("/// Expected version/revision of the packaged Windows PDFium runtime.\n");
    content.push_str("/// None if supply chain metadata is incomplete.\n");
    content.push_str(&format!(
        "pub const WINDOWS_EXPECTED_VERSION: Option<&str> = {};\n\n",
        windows_version
            .map(|v| format!("Some({v:?})"))
            .unwrap_or("None".to_string())
    ));

    content.push_str("/// Expected architecture of the packaged Windows PDFium runtime.\n");
    content.push_str(&format!(
        "pub const WINDOWS_EXPECTED_ARCH: &str = \"{}\";\n\n",
        windows_architecture
    ));

    content.push_str("/// Expected runtime filename for Windows.\n");
    content.push_str(&format!(
        "pub const WINDOWS_RUNTIME_FILENAME: &str = \"{}\";\n\n",
        windows_runtime_filename
    ));

    content.push_str("/// Supply chain status for Windows runtime.\n");
    content.push_str(&format!(
        "pub const WINDOWS_SUPPLY_CHAIN_STATUS: &str = \"{}\";\n\n",
        windows_supply_chain_status
    ));

    content.push_str("/// Expected staged path in repository (source of truth for bundling).\n");
    content.push_str(&format!(
        "pub const WINDOWS_EXPECTED_STAGED_PATH: &str = \"{}\";\n\n",
        windows_expected_staged_path
    ));

    content.push_str("/// Expected packaged location at runtime (Tauri resourceDir).\n");
    content.push_str(&format!(
        "pub const WINDOWS_EXPECTED_PACKAGED_LOCATION: &str = \"{}\";\n\n",
        windows_expected_packaged_location
    ));

    // macOS constants
    content
        .push_str("/// Expected SHA-256 of the packaged macOS PDFium runtime (libpdfium.dylib).\n");
    content.push_str("/// None if supply chain metadata is incomplete.\n");
    content.push_str("pub const MACOS_EXPECTED_SHA256: Option<[u8; 32]> = ");
    match macos_sha256_bytes {
        Some(bytes) => {
            content.push_str("Some([");
            for (i, b) in bytes.iter().enumerate() {
                if i > 0 {
                    content.push_str(", ");
                }
                content.push_str(&format!("0x{:02x}", b));
            }
            content.push_str("])\n");
        }
        None => {
            content.push_str("None\n");
        }
    }
    content.push_str(";\n\n");

    content.push_str("/// Expected byte length of the packaged macOS PDFium runtime.\n");
    content.push_str("/// None if supply chain metadata is incomplete.\n");
    content.push_str(&format!(
        "pub const MACOS_EXPECTED_BYTE_LENGTH: Option<u64> = {};\n\n",
        macos_byte_length
            .map(|v| format!("Some({v})"))
            .unwrap_or("None".to_string())
    ));

    content.push_str("/// Expected version/revision of the packaged macOS PDFium runtime.\n");
    content.push_str("/// None if supply chain metadata is incomplete.\n");
    content.push_str(&format!(
        "pub const MACOS_EXPECTED_VERSION: Option<&str> = {};\n\n",
        macos_version
            .map(|v| format!("Some({v:?})"))
            .unwrap_or("None".to_string())
    ));

    content.push_str("/// Expected architecture of the packaged macOS PDFium runtime.\n");
    content.push_str(&format!(
        "pub const MACOS_EXPECTED_ARCH: &str = \"{}\";\n\n",
        macos_architecture
    ));

    content.push_str("/// Expected runtime filename for macOS.\n");
    content.push_str(&format!(
        "pub const MACOS_RUNTIME_FILENAME: &str = \"{}\";\n\n",
        macos_runtime_filename
    ));

    content.push_str("/// Supply chain status for macOS runtime.\n");
    content.push_str(&format!(
        "pub const MACOS_SUPPLY_CHAIN_STATUS: &str = \"{}\";\n\n",
        macos_supply_chain_status
    ));

    content.push_str("/// Expected staged path in repository (source of truth for bundling).\n");
    content.push_str(&format!(
        "pub const MACOS_EXPECTED_STAGED_PATH: &str = \"{}\";\n\n",
        macos_expected_staged_path
    ));

    content.push_str("/// Expected packaged location at runtime (Tauri resourceDir).\n");
    content.push_str(&format!(
        "pub const MACOS_EXPECTED_PACKAGED_LOCATION: &str = \"{}\";\n\n",
        macos_expected_packaged_location
    ));

    content.push_str("/// Whether the current build is a development build (debug_assertions).\n");
    content.push_str(&format!(
        "pub const IS_DEV_BUILD: bool = {};\n",
        cfg!(debug_assertions)
    ));

    std::fs::write(&dest_path, content).expect("Failed to write runtime_metadata.rs");

    println!("cargo:rerun-if-changed=../docs/engineering/platform-support.json");

    // Emit rerun-if-changed only for the current target OS's PDFium library (when present
    // or in release builds) so missing cross-OS binaries do not force full rebuilds on
    // every incremental cargo invocation.
    let target_pdfium_rel = match target_os.as_str() {
        "macos" => Some("lib/libpdfium.dylib"),
        "linux" => Some("lib/libpdfium.so"),
        "windows" => Some("lib/pdfium.dll"),
        _ => None,
    };
    if let Some(rel_path) = target_pdfium_rel {
        let abs_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(rel_path);
        if abs_path.exists() || !cfg!(debug_assertions) {
            println!("cargo:rerun-if-changed={rel_path}");
        }
    }
}

/// `antigravity-macos-helper` adı `src/macos_helper.rs` ve
/// `tauri.macos.conf.json` externalBin girdisiyle aynı olmalıdır.
const MACOS_HELPER_NAME: &str = "antigravity-macos-helper";
const MACOS_HELPER_SOURCE: &str = "macos-helper/main.swift";

/// Yardımcının derlendiği mimari dilimleri: (Rust hedefi, swiftc mimarisi).
const MACOS_HELPER_SLICES: [(&str, &str); 2] = [
    ("aarch64-apple-darwin", "arm64"),
    ("x86_64-apple-darwin", "x86_64"),
];
/// tauri-cli `--target universal-apple-darwin` paketlemesinde externalBin'i bu
/// sonekle arar.
const MACOS_HELPER_UNIVERSAL_TRIPLE: &str = "universal-apple-darwin";

/// Vision OCR ve paylaşım menüsü yardımcısını swiftc ile derleyip Tauri
/// externalBin konumuna (`binaries/<ad>-<target>`) yazar. tauri-build bunu
/// geliştirme/test için `target/<profil>/` altına, paket için
/// `Contents/MacOS/` altına kopyalar.
///
/// Hangi macOS hedefi derlenirse derlensin arm64 ve x86_64 dilimleri ile
/// lipo'lanmış universal binary birlikte üretilir: universal paketleme cargo'yu
/// her mimari için ayrı çalıştırır (her biri kendi `-<target>` dosyasını
/// ister), bundler ise `-universal-apple-darwin` dosyasını paketler. Kaynak ve
/// deployment target değişmedikçe yeniden derlenmez; iki mimari çağrısı aynı
/// stamp'i ürettiğinden universal build'de ikinci çağrı derleme yapmaz.
/// tauri-build embeds its app manifest only into bin targets, so `cargo test`
/// executables on Windows miss the Common Controls v6 dependency and exit with
/// STATUS_ENTRYPOINT_NOT_FOUND before running. Embedding the same manifest
/// through the linker covers bins, tests and examples alike; tauri-build's own
/// copy is then turned off so the app still carries exactly one manifest.
fn embed_windows_app_manifest() -> bool {
    const WINDOWS_APP_MANIFEST: &str = "windows-app-manifest.xml";
    println!("cargo:rerun-if-changed={WINDOWS_APP_MANIFEST}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return false;
    }
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(WINDOWS_APP_MANIFEST);
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    true
}

fn compile_macos_helper() {
    use sha2::{Digest, Sha256};

    println!("cargo:rerun-if-changed={MACOS_HELPER_SOURCE}");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let target = std::env::var("TARGET").expect("TARGET tanımlı değil");
    if !MACOS_HELPER_SLICES
        .iter()
        .any(|(triple, _)| *triple == target)
    {
        panic!("MACOS_HELPER_BUILD_FAILED: desteklenmeyen macOS hedefi: {target}");
    }
    // tauri-cli minimumSystemVersion'ı (varsayılan 10.13) her mimariye aynı
    // geçirir. arm64 macOS 11'den eskisini desteklemez; o dilim 11.0'a
    // yükseltilir, çıktı aynıdır.
    let deployment_target =
        std::env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| "10.13".to_string());
    let deployment_major = deployment_target
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .unwrap_or(0);
    let swift_targets: Vec<(&str, String)> = MACOS_HELPER_SLICES
        .iter()
        .map(|(triple, arch)| {
            let version = if *arch == "arm64" && deployment_major < 11 {
                "11.0"
            } else {
                deployment_target.as_str()
            };
            (*triple, format!("{arch}-apple-macos{version}"))
        })
        .collect();

    let is_debug_profile = std::env::var("PROFILE").as_deref() == Ok("debug");
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source_path = manifest_dir.join(MACOS_HELPER_SOURCE);
    let source = std::fs::read(&source_path).unwrap_or_else(|error| {
        panic!("MACOS_HELPER_BUILD_FAILED: {MACOS_HELPER_SOURCE} okunamadı: {error}")
    });
    let mut hasher = Sha256::new();
    hasher.update(&source);
    hasher.update(if is_debug_profile {
        b"profile:debug" as &[u8]
    } else {
        b"profile:release" as &[u8]
    });
    for (_, swift_target) in &swift_targets {
        hasher.update(swift_target.as_bytes());
    }
    let stamp = hex::encode(hasher.finalize());

    let binaries_dir = manifest_dir.join("binaries");
    let output_for = |triple: &str| binaries_dir.join(format!("{MACOS_HELPER_NAME}-{triple}"));
    let universal_output = output_for(MACOS_HELPER_UNIVERSAL_TRIPLE);
    let stamp_path = binaries_dir.join(format!(".{MACOS_HELPER_NAME}.stamp"));
    let outputs_exist = universal_output.is_file()
        && swift_targets
            .iter()
            .all(|(triple, _)| output_for(triple).is_file());
    if outputs_exist
        && std::fs::read_to_string(&stamp_path).is_ok_and(|existing| existing.trim() == stamp)
    {
        return;
    }

    std::fs::create_dir_all(&binaries_dir).unwrap_or_else(|error| {
        panic!("MACOS_HELPER_BUILD_FAILED: binaries dizini oluşturulamadı: {error}")
    });
    let out_dir =
        std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR tanımlı değil"));
    let mut slices = Vec::new();
    for (triple, swift_target) in &swift_targets {
        let compiled = out_dir.join(format!("{MACOS_HELPER_NAME}-{triple}"));
        let mut command = std::process::Command::new("swiftc");
        command.args(["-O", "-swift-version", "5"]);
        if is_debug_profile {
            command.arg("-DDEBUG");
        }
        let status = command
            .args(["-target", swift_target, "-o"])
            .arg(&compiled)
            .arg(&source_path)
            .status()
            .unwrap_or_else(|error| {
                panic!(
                    "MACOS_HELPER_BUILD_FAILED: swiftc çalıştırılamadı ({error}). \
                     Xcode Command Line Tools kurulu olmalıdır: xcode-select --install"
                )
            });
        if !status.success() {
            panic!("MACOS_HELPER_BUILD_FAILED: swiftc ({swift_target}) {status} durumuyla başarısız oldu");
        }
        slices.push((*triple, compiled));
    }
    let compiled_universal = out_dir.join(format!(
        "{MACOS_HELPER_NAME}-{MACOS_HELPER_UNIVERSAL_TRIPLE}"
    ));
    let status = std::process::Command::new("lipo")
        .arg("-create")
        .args(slices.iter().map(|(_, compiled)| compiled))
        .arg("-output")
        .arg(&compiled_universal)
        .status()
        .unwrap_or_else(|error| panic!("MACOS_HELPER_BUILD_FAILED: lipo çalıştırılamadı: {error}"));
    if !status.success() {
        panic!("MACOS_HELPER_BUILD_FAILED: lipo {status} durumuyla başarısız oldu");
    }
    slices.push((MACOS_HELPER_UNIVERSAL_TRIPLE, compiled_universal));

    // Eski stamp önce silinir: kopyalama yarıda kalırsa sonraki build eksik
    // dosyaları geçerli saymaz.
    let _ = std::fs::remove_file(&stamp_path);
    for (triple, compiled) in &slices {
        std::fs::copy(compiled, output_for(triple)).unwrap_or_else(|error| {
            panic!("MACOS_HELPER_BUILD_FAILED: helper ({triple}) kopyalanamadı: {error}")
        });
    }
    std::fs::write(&stamp_path, &stamp)
        .unwrap_or_else(|error| panic!("MACOS_HELPER_BUILD_FAILED: stamp yazılamadı: {error}"));
}

fn verify_windows_runtime_pre_package(
    staged_path: &str,
    expected_sha256: Option<[u8; 32]>,
    expected_byte_length: Option<u64>,
    expected_architecture: &str,
    supply_chain_status: &str,
) {
    use std::fs;

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let staged_dll_path = manifest_dir.join("..").join(staged_path);

    // 1. Release eligibility gate: supply chain status must be COMPLETE for release builds
    if supply_chain_status != "COMPLETE" {
        panic!(
            "RELEASE_ELIGIBILITY_GATE_FAILED: Windows runtime supply chain status is '{}', expected 'COMPLETE' for release build. \
            Provision a verified Windows PDFium DLL and update platform-support.json with sha256, byteLength, versionOrRevision, and supplyChainStatus: COMPLETE.",
            supply_chain_status
        );
    }

    // 2. Verify staged DLL exists
    // The DLL must be provisioned to this location before build.rs runs.
    if !staged_dll_path.exists() {
        panic!(
            "MISSING_RUNTIME_ARTIFACT: Windows PDFium DLL not found at staged path: {}. \
            Provision the verified x86_64 pdfium.dll to this location before building.",
            staged_dll_path.display()
        );
    }

    // 3. Verify filename matches expected
    let filename = staged_dll_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if filename != "pdfium.dll" {
        panic!(
            "INVALID_RUNTIME_FILENAME: Staged DLL has unexpected filename '{}', expected 'pdfium.dll'",
            filename
        );
    }

    // 4. Verify byte length if expected
    if let Some(expected_len) = expected_byte_length {
        let metadata = fs::metadata(&staged_dll_path).expect("Failed to read staged DLL metadata");
        if metadata.len() != expected_len {
            panic!(
                "INTEGRITY_MISMATCH: Byte length mismatch for staged Windows PDFium DLL. \
                Expected {} bytes, found {} bytes.",
                expected_len,
                metadata.len()
            );
        }
    }

    // 5. Verify SHA-256 if expected
    if let Some(expected_sha) = expected_sha256 {
        let actual_sha =
            compute_sha256(&staged_dll_path).expect("Failed to compute SHA-256 of staged DLL");
        if actual_sha != expected_sha {
            panic!(
                "INTEGRITY_MISMATCH: SHA-256 mismatch for staged Windows PDFium DLL. \
                Expected {:02x?}, found {:02x?}.",
                expected_sha, actual_sha
            );
        }
    }

    // 6. Verify PE architecture (x86_64 / IMAGE_FILE_MACHINE_AMD64)
    verify_windows_dll_architecture(&staged_dll_path, expected_architecture);

    println!(
        "cargo:warning=Windows PDFium DLL pre-package verification PASSED: {}",
        staged_dll_path.display()
    );
}

fn compute_sha256(path: &std::path::Path) -> Result<[u8; 32], std::io::Error> {
    use sha2::{Digest, Sha256};
    use std::fs::File;
    use std::io::{BufReader, Read};

    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];

    loop {
        let bytes_read = reader.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }

    let result = hasher.finalize();
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&result);
    Ok(hash)
}

fn verify_windows_dll_architecture(path: &std::path::Path, expected_arch: &str) {
    use std::fs::File;
    use std::io::{Read, Seek, SeekFrom};

    let mut file =
        File::open(path).expect("Failed to open staged DLL for architecture verification");

    // Read DOS header to find PE header offset
    let mut dos_header = [0u8; 64];
    file.read_exact(&mut dos_header)
        .expect("Failed to read DOS header from staged DLL");

    if &dos_header[0..2] != b"MZ" {
        panic!("INTEGRITY_MISMATCH: Staged DLL is not a valid PE file (missing MZ signature)");
    }

    // PE header offset is at offset 0x3C (little-endian uint32)
    let pe_offset = u32::from_le_bytes([
        dos_header[0x3C],
        dos_header[0x3D],
        dos_header[0x3E],
        dos_header[0x3F],
    ]);

    // Seek to PE header
    file.seek(SeekFrom::Start(pe_offset as u64))
        .expect("Failed to seek to PE header in staged DLL");

    // Read PE signature (4 bytes: "PE\0\0")
    let mut pe_sig = [0u8; 4];
    file.read_exact(&mut pe_sig)
        .expect("Failed to read PE signature from staged DLL");

    if &pe_sig != b"PE\0\0" {
        panic!("INTEGRITY_MISMATCH: Staged DLL is not a valid PE file (missing PE signature)");
    }

    // Read COFF File Header (20 bytes)
    let mut coff_header = [0u8; 20];
    file.read_exact(&mut coff_header)
        .expect("Failed to read COFF header from staged DLL");

    // Machine field is first 2 bytes (little-endian)
    let machine = u16::from_le_bytes([coff_header[0], coff_header[1]]);

    const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
    const IMAGE_FILE_MACHINE_I386: u16 = 0x014c;
    const IMAGE_FILE_MACHINE_ARM64: u16 = 0xAA64;

    let found_arch = match machine {
        IMAGE_FILE_MACHINE_AMD64 => "x86_64",
        IMAGE_FILE_MACHINE_I386 => "x86",
        IMAGE_FILE_MACHINE_ARM64 => "aarch64",
        _ => "unknown",
    };

    if expected_arch == "x86_64" && machine != IMAGE_FILE_MACHINE_AMD64 {
        panic!(
            "ARCHITECTURE_MISMATCH: Staged Windows PDFium DLL architecture is '{}', expected 'x86_64' (IMAGE_FILE_MACHINE_AMD64). \
            Cross-architecture DLL contamination detected.",
            found_arch
        );
    }

    // Verify it's 64-bit (not 32-bit) by checking Characteristics
    let characteristics = u16::from_le_bytes([coff_header[18], coff_header[19]]);
    const IMAGE_FILE_32BIT_MACHINE: u16 = 0x0100;
    if characteristics & IMAGE_FILE_32BIT_MACHINE != 0 {
        panic!(
            "ARCHITECTURE_MISMATCH: Staged Windows PDFium DLL has 32-bit flag set (IMAGE_FILE_32BIT_MACHINE). \
            Expected 64-bit x86_64 DLL."
        );
    }
}

fn verify_linux_runtime_pre_package(
    staged_path: &str,
    expected_sha256: Option<[u8; 32]>,
    expected_byte_length: Option<u64>,
    expected_architecture: &str,
    supply_chain_status: &str,
) {
    use std::fs;

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let staged_so_path = manifest_dir.join("..").join(staged_path);

    // 1. Release eligibility gate: supply chain status must be COMPLETE for release builds
    if supply_chain_status != "COMPLETE" {
        panic!(
            "RELEASE_ELIGIBILITY_GATE_FAILED: Linux runtime supply chain status is '{}', expected 'COMPLETE' for release build. \
            Provision a verified Linux PDFium shared library and update platform-support.json with sha256, byteLength, versionOrRevision, and supplyChainStatus: COMPLETE.",
            supply_chain_status
        );
    }

    // 2. Staging clean step: remove any existing staged shared library if needed
    // In practice, the shared library should be placed by provisioning step BEFORE build.rs runs.
    if !staged_so_path.exists() {
        panic!(
            "MISSING_RUNTIME_ARTIFACT: Linux PDFium shared library not found at staged path: {}. \
            Provision the verified x86_64 libpdfium.so to this location before building.",
            staged_so_path.display()
        );
    }

    // 3. Verify filename matches expected
    let filename = staged_so_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if filename != "libpdfium.so" {
        panic!(
            "INVALID_RUNTIME_FILENAME: Staged shared library has unexpected filename '{}', expected 'libpdfium.so'",
            filename
        );
    }

    // 4. Verify byte length if expected
    if let Some(expected_len) = expected_byte_length {
        let metadata =
            fs::metadata(&staged_so_path).expect("Failed to read staged shared library metadata");
        if metadata.len() != expected_len {
            panic!(
                "INTEGRITY_MISMATCH: Byte length mismatch for staged Linux PDFium shared library. \
                Expected {} bytes, found {} bytes.",
                expected_len,
                metadata.len()
            );
        }
    }

    // 5. Verify SHA-256 if expected
    if let Some(expected_sha) = expected_sha256 {
        let actual_sha = compute_sha256(&staged_so_path)
            .expect("Failed to compute SHA-256 of staged shared library");
        if actual_sha != expected_sha {
            panic!(
                "INTEGRITY_MISMATCH: SHA-256 mismatch for staged Linux PDFium shared library. \
                Expected {:02x?}, found {:02x?}.",
                expected_sha, actual_sha
            );
        }
    }

    // 6. Verify ELF architecture (x86_64 / EM_X86_64)
    verify_linux_so_architecture(&staged_so_path, expected_architecture);

    println!(
        "cargo:warning=Linux PDFium shared library pre-package verification PASSED: {}",
        staged_so_path.display()
    );
}

fn verify_linux_so_architecture(path: &std::path::Path, expected_arch: &str) {
    use std::fs::File;
    use std::io::Read;

    let mut file = File::open(path)
        .expect("Failed to open staged shared library for architecture verification");

    let mut elf_header = [0u8; 64];
    file.read_exact(&mut elf_header)
        .expect("Failed to read ELF header from staged shared library");

    if &elf_header[0..4] != b"\x7fELF" {
        panic!("INTEGRITY_MISMATCH: Staged shared library is not a valid ELF file (missing \\x7fELF signature)");
    }

    let ei_class = elf_header[4];
    let ei_data = elf_header[5];

    if ei_class != 2 {
        panic!("ARCHITECTURE_MISMATCH: Staged Linux shared library is 32-bit (ELFCLASS32), expected 64-bit (ELFCLASS64).");
    }

    let is_little_endian = ei_data == 1;
    let machine_bytes = [elf_header[0x12], elf_header[0x13]];
    let e_machine = if is_little_endian {
        u16::from_le_bytes(machine_bytes)
    } else {
        u16::from_be_bytes(machine_bytes)
    };

    const EM_X86_64: u16 = 0x3e;
    if expected_arch == "x86_64" && e_machine != EM_X86_64 {
        let found_arch = match e_machine {
            0x03 => "i386",
            0x28 => "ARM",
            0xb7 => "AArch64",
            0xf3 => "RISC-V",
            _ => "unknown",
        };
        panic!(
            "ARCHITECTURE_MISMATCH: Staged Linux PDFium shared library architecture is '{}', expected 'x86_64' (EM_X86_64). \
            Cross-architecture library contamination detected.",
            found_arch
        );
    }
}

fn verify_macos_runtime_pre_package(
    staged_path: &str,
    expected_sha256: Option<[u8; 32]>,
    expected_byte_length: Option<u64>,
    expected_architecture: &str,
    supply_chain_status: &str,
) {
    use std::fs;

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let staged_dylib_path = manifest_dir.join("..").join(staged_path);

    // 1. Release eligibility gate: supply chain status must carry a pinned hash (COMPLETE or PARTIAL)
    if !matches!(supply_chain_status, "COMPLETE" | "PARTIAL") {
        panic!(
            "RELEASE_ELIGIBILITY_GATE_FAILED: macOS runtime supply chain status is '{}', expected 'COMPLETE' or 'PARTIAL' with pinned SHA-256 for release build. \
            Provision a verified macOS PDFium dylib and update platform-support.json with sha256 and byteLength.",
            supply_chain_status
        );
    }

    let expected_sha = expected_sha256.unwrap_or_else(|| {
        panic!(
            "RELEASE_ELIGIBILITY_GATE_FAILED: macOS runtime missing expected SHA-256 in platform-support.json for release build."
        )
    });
    let expected_len = expected_byte_length.unwrap_or_else(|| {
        panic!(
            "RELEASE_ELIGIBILITY_GATE_FAILED: macOS runtime missing expected byteLength in platform-support.json for release build."
        )
    });

    // 2. Verify staged dylib exists
    if !staged_dylib_path.exists() {
        panic!(
            "MISSING_RUNTIME_ARTIFACT: macOS PDFium dylib not found at staged path: {}. \
            Provision the verified arm64 libpdfium.dylib to this location before building.",
            staged_dylib_path.display()
        );
    }

    // 3. Verify filename matches expected
    let filename = staged_dylib_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if filename != "libpdfium.dylib" {
        panic!(
            "INVALID_RUNTIME_FILENAME: Staged dylib has unexpected filename '{}', expected 'libpdfium.dylib'",
            filename
        );
    }

    // 4. Verify byte length
    let metadata = fs::metadata(&staged_dylib_path).expect("Failed to read staged dylib metadata");
    if metadata.len() != expected_len {
        panic!(
            "INTEGRITY_MISMATCH: Byte length mismatch for staged macOS PDFium dylib. \
            Expected {} bytes, found {} bytes.",
            expected_len,
            metadata.len()
        );
    }

    // 5. Verify SHA-256
    let actual_sha =
        compute_sha256(&staged_dylib_path).expect("Failed to compute SHA-256 of staged dylib");
    if actual_sha != expected_sha {
        panic!(
            "INTEGRITY_MISMATCH: SHA-256 mismatch for staged macOS PDFium dylib. \
            Expected {:02x?}, found {:02x?}.",
            expected_sha, actual_sha
        );
    }

    // 6. Verify Mach-O 64-bit arm64 architecture
    verify_macos_dylib_architecture(&staged_dylib_path, expected_architecture);

    println!(
        "cargo:warning=macOS PDFium dylib pre-package verification PASSED: {}",
        staged_dylib_path.display()
    );
}

fn verify_macos_dylib_architecture(path: &std::path::Path, expected_arch: &str) {
    use std::fs::File;
    use std::io::Read;

    let file =
        File::open(path).expect("Failed to open staged macOS dylib for architecture verification");

    let mut header = Vec::with_capacity(520);
    file.take(520)
        .read_to_end(&mut header)
        .expect("Failed to read Mach-O header from staged macOS dylib");

    if header.len() < 8 {
        panic!(
            "INTEGRITY_MISMATCH: Staged macOS dylib is too short ({} bytes) to be a valid Mach-O binary.",
            header.len()
        );
    }

    const MH_MAGIC: u32 = 0xfeed_face;
    const MH_CIGAM: u32 = 0xcefa_edfe;
    const MH_MAGIC_64: u32 = 0xfeed_facf;
    const MH_CIGAM_64: u32 = 0xcffa_edfe;
    const FAT_MAGIC: u32 = 0xca_fe_ba_be;
    const FAT_MAGIC_64: u32 = 0xca_fe_ba_bf;

    const CPU_TYPE_I386: u32 = 0x0000_0007;
    const CPU_TYPE_X86_64: u32 = 0x0100_0007;
    const CPU_TYPE_ARM: u32 = 0x0000_000c;
    const CPU_TYPE_ARM64: u32 = 0x0100_000c;

    let expected_cpu_type = match expected_arch {
        "arm64" | "aarch64" => CPU_TYPE_ARM64,
        "x86_64" | "amd64" => CPU_TYPE_X86_64,
        other => panic!(
            "ARCHITECTURE_MISMATCH: Unsupported expected macOS architecture '{}'",
            other
        ),
    };

    let arch_name = |cpu_type: u32| -> &'static str {
        match cpu_type {
            CPU_TYPE_ARM64 => "arm64",
            CPU_TYPE_X86_64 => "x86_64",
            CPU_TYPE_I386 => "i386",
            CPU_TYPE_ARM => "arm",
            _ => "unknown",
        }
    };

    let magic_le = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let magic_be = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);

    if magic_le == MH_MAGIC_64 {
        if header.len() < 32 {
            panic!(
                "INTEGRITY_MISMATCH: Staged macOS dylib Mach-O 64-bit header is truncated ({} bytes).",
                header.len()
            );
        }
        let cpu_type = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        if cpu_type != expected_cpu_type {
            panic!(
                "ARCHITECTURE_MISMATCH: Staged macOS PDFium dylib architecture is '{}' (0x{:08x}), expected '{}' (0x{:08x}).",
                arch_name(cpu_type),
                cpu_type,
                expected_arch,
                expected_cpu_type
            );
        }
        return;
    }

    if magic_le == MH_MAGIC {
        panic!(
            "ARCHITECTURE_MISMATCH: Staged macOS PDFium dylib is 32-bit Mach-O (MH_MAGIC), expected 64-bit '{}'.",
            expected_arch
        );
    }

    if magic_le == MH_CIGAM || magic_le == MH_CIGAM_64 {
        panic!(
            "ARCHITECTURE_MISMATCH: Staged macOS PDFium dylib is big-endian Mach-O, expected little-endian 64-bit '{}'.",
            expected_arch
        );
    }

    if magic_be == FAT_MAGIC || magic_be == FAT_MAGIC_64 {
        let entry_size: usize = if magic_be == FAT_MAGIC_64 { 32 } else { 20 };
        let nfat_arch = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
        const MAX_FAT_ARCHS: usize = 16;
        if nfat_arch == 0 || nfat_arch > MAX_FAT_ARCHS {
            panic!(
                "INTEGRITY_MISMATCH: Staged macOS dylib has invalid universal Mach-O slice count: {}.",
                nfat_arch
            );
        }
        let required_len = 8usize.saturating_add(nfat_arch.saturating_mul(entry_size));
        if header.len() < required_len {
            panic!("INTEGRITY_MISMATCH: Staged macOS dylib universal Mach-O header is truncated.");
        }
        let mut found_archs = Vec::with_capacity(nfat_arch);
        for index in 0..nfat_arch {
            let offset = 8 + index * entry_size;
            let cpu_type = u32::from_be_bytes([
                header[offset],
                header[offset + 1],
                header[offset + 2],
                header[offset + 3],
            ]);
            if cpu_type == expected_cpu_type {
                return;
            }
            found_archs.push(arch_name(cpu_type));
        }
        panic!(
            "ARCHITECTURE_MISMATCH: Staged universal macOS PDFium dylib slices [{}] do not include expected '{}'.",
            found_archs.join(", "),
            expected_arch
        );
    }

    panic!(
        "INTEGRITY_MISMATCH: Staged macOS dylib is not a valid Mach-O file (unrecognized magic 0x{:08x}).",
        magic_le
    );
}
