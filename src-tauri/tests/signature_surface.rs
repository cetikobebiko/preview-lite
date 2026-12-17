use std::fs;
use std::path::Path;

#[test]
fn test_signature_module_and_handlers_are_completely_removed() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let signature_rs = manifest_dir.join("src").join("signature.rs");
    assert!(
        !signature_rs.exists(),
        "src/signature.rs must not exist in production codebase"
    );

    let lib_rs = fs::read_to_string(manifest_dir.join("src").join("lib.rs"))
        .expect("Failed to read src/lib.rs");

    assert!(
        !lib_rs.contains("pub mod signature;"),
        "lib.rs must not declare signature module"
    );
    assert!(
        !lib_rs.contains("mod signature;"),
        "lib.rs must not declare signature module"
    );

    let forbidden_handlers = [
        "signature::verify_pdf_signatures",
        "signature::list_system_certificates",
        "signature::sign_pdf_pades",
        "signature::enable_ltv",
        "verify_pdf_signatures",
        "list_system_certificates",
        "sign_pdf_pades",
        "enable_ltv",
    ];

    for handler in forbidden_handlers {
        assert!(
            !lib_rs.contains(handler),
            "lib.rs generate_handler! must not contain {}",
            handler
        );
    }
}

fn collect_rs_files(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files(&path, files);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
}

#[test]
fn test_no_mock_signature_dtos_or_synthetic_validity_in_production_rust() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src_dir = manifest_dir.join("src");

    let mut rs_files = Vec::new();
    collect_rs_files(&src_dir, &mut rs_files);

    assert!(
        !rs_files.is_empty(),
        "Production src directory must contain rust files"
    );

    let forbidden_identifiers = [
        "SignatureValidationResult",
        "VisualSignatureOptions",
        "SignatureOptions",
        "pub async fn list_system_certificates",
        "pub async fn sign_pdf_pades",
        "pub async fn verify_pdf_signatures",
        "pub async fn enable_ltv",
    ];

    for path in rs_files {
        let content = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("Failed to read {:?}: {}", path, e));

        for identifier in forbidden_identifiers {
            assert!(
                !content.contains(identifier),
                "Production file {:?} must not define or reference legacy mock signature identifier: {}",
                path.strip_prefix(manifest_dir).unwrap_or(&path),
                identifier
            );
        }
    }
}

/// Occurrences of `identifier` in `content`, ignoring the opaque handle name
/// `SigningKeyHandle` (which exposes no key material).
fn uses(content: &str, identifier: &str) -> bool {
    content.replace("SigningKeyHandle", "").contains(identifier)
}

/// Private-key, signing and PKCS#12-decryption APIs.
const KEY_APIS: &[&str] = &[
    "SigningKey",
    "PrivateKey",
    "DecodePrivateKey",
    "DecodeRsaPrivateKey",
    "SecretKey",
    "sign_prehash",
    "sign_with_rng",
    "RandomizedSigner",
    "Signer<",
    "try_sign",
    "rand_core",
    "SysRng",
    "getrandom",
    "Pkcs1v15Sign",
    "aes::",
    "cbc::",
    "pbkdf2",
    "hmac::",
    "Zeroizing",
    // G3b: the Keychain API is a key source too.
    "security_framework",
    "SecKey",
    "SecIdentity",
];

/// Prompt 11 G3 boundary (design §5.1, v1.4.0). G2 forbade every private-key and signing API
/// in production code; G3 narrows that on purpose: they are allowed **only** in
/// `src/signing_broker/` (the main-process broker). Everywhere else, workers included, they
/// stay forbidden. Inside the broker the unsafe variants stay forbidden too: the implicit-RNG
/// (unblinded) RSA path, RSA decryption, the CMS builder, and the macOS APIs that would import
/// a PKCS#12 into a keychain or hand PDF bytes to Security.framework.
#[test]
fn private_key_and_signing_apis_live_only_in_the_signing_broker() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");
    let broker = src.join("signing_broker");
    let mut rs_files = Vec::new();
    collect_rs_files(&src, &mut rs_files);
    let mut broker_files = 0;
    for path in &rs_files {
        let content = fs::read_to_string(path).unwrap();
        if path.starts_with(&broker) {
            broker_files += 1;
            continue;
        }
        // These files use `Zeroizing` solely for memory hygiene on PDF opening/protection
        // passwords, AES-256 file encryption keys, or password-carrying IPC buffers
        // (never signing keys, private keys, or Keychain handles).
        let zeroizing_allowed = path.strip_prefix(&src).is_ok_and(|rel| {
            rel == Path::new("lib.rs")
                || rel == Path::new("document_session.rs")
                || rel == Path::new("job_worker.rs")
                || rel == Path::new("document_security.rs")
                || rel == Path::new("worker").join("ipc.rs")
        });
        for identifier in KEY_APIS {
            if *identifier == "Zeroizing" && zeroizing_allowed {
                continue;
            }
            assert!(
                !uses(&content, identifier),
                "{path:?} uses the private-key/signing identifier {identifier} outside src/signing_broker"
            );
        }
        for identifier in [
            "cms::builder",
            "Pkcs12ImportOptions",
            "SecPKCS12Import",
            "CMSEncoder",
        ] {
            assert!(!content.contains(identifier), "{path:?} uses {identifier}");
        }
    }
    assert!(broker_files >= 9, "the broker modules were not scanned");

    let mut broker_rs = Vec::new();
    collect_rs_files(&broker, &mut broker_rs);
    for path in &broker_rs {
        // Production part only: each broker file keeps its unit tests at the end.
        let full = fs::read_to_string(path).unwrap();
        let content = full
            .split("#[cfg(test)]")
            .next()
            .unwrap_or_default()
            .to_string();
        for identifier in [
            // Unblinded RSA: the implicit-RNG paths and the prehash signer without an RNG.
            "sign_with_default_rng",
            "pkcs1v15_sign(",
            "PrehashSigner",
            // No decryption with the RSA key, no key export, no CMS builder.
            "Pkcs1v15Encrypt",
            "Oaep",
            "DecryptingKey",
            "pkcs1v15_decrypt",
            "decrypt_with_rng",
            "to_pkcs8_der",
            "to_pkcs1_der",
            "EncodePrivateKey",
            "cms::builder",
            // macOS: no keychain import of the PKCS#12, no PDF bytes into Security.framework.
            "Pkcs12ImportOptions",
            "SecPKCS12Import",
            "CMSEncoder",
            // G3b Keychain: the key never leaves it; nothing is imported, added, deleted,
            // unlocked or created by the application.
            "external_representation",
            "ImportOptions",
            "ItemAddOptions",
            "add_to_keychain",
            ".delete()",
            "CreateOptions",
            "SecKeychain::create",
            "set_unlock",
            ".unlock(",
            "SecPolicy",
            "SecTrust",
            // Key material never goes to disk.
            "fs::write",
            "File::create",
            "create_new",
            ".write(true)",
        ] {
            assert!(
                !content.contains(identifier),
                "{path:?} (signing broker) uses the forbidden identifier {identifier}"
            );
        }
        // RSA signing goes through the blinded, explicit-RNG call only.
        if content.contains("rsa::pkcs1v15::SigningKey") {
            assert!(content.contains("try_sign_with_rng(&mut getrandom::SysRng"));
        }
    }

    // The worker never sees the broker's secrets: the job request carries none.
    let job_worker = fs::read_to_string(src.join("job_worker.rs")).unwrap();
    for identifier in [
        "signing_broker::Password",
        "secret::Password",
        "SecretBytes",
        "pkcs12",
        "Pkcs12",
        "SigningKeyHandle",
    ] {
        assert!(
            !job_worker.contains(identifier),
            "job_worker.rs references the broker secret type {identifier}"
        );
    }
}

/// Secret types of the broker derive nothing that could copy, print or serialize them.
#[test]
fn broker_secret_types_derive_no_clone_debug_or_serialize() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let broker = manifest_dir.join("src").join("signing_broker");
    for (file, types) in [
        (
            "secret.rs",
            &["pub struct Password", "pub struct SecretBytes"][..],
        ),
        (
            "key.rs",
            &["enum KeyMaterial", "pub struct SigningKeyHandle"][..],
        ),
        ("pkcs12.rs", &["pub struct DecodedPkcs12"][..]),
    ] {
        let content = fs::read_to_string(broker.join(file)).unwrap();
        for declaration in types {
            let at = content
                .find(declaration)
                .unwrap_or_else(|| panic!("{file}: {declaration} not found"));
            // The attributes directly above the declaration.
            let head = &content[..at];
            let attributes: String = head
                .lines()
                .rev()
                .take_while(|line| {
                    let line = line.trim();
                    line.starts_with("#[") || line.starts_with("///") || line.is_empty()
                })
                .collect();
            for derive in ["Clone", "Debug", "Serialize"] {
                assert!(
                    !attributes.contains(derive),
                    "{file}: {declaration} derives {derive}"
                );
            }
        }
    }
}

/// TEST ONLY signing credentials (tests/fixtures/signing) never ship: no Tauri bundle
/// configuration lists test fixtures or PKCS#12 files, and no production source refers to them.
#[test]
fn test_only_signing_credentials_are_not_bundled_or_referenced() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut configs = 0;
    for entry in fs::read_dir(manifest_dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("tauri") && name.ends_with(".json")) {
            continue;
        }
        configs += 1;
        let config: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(entry.path()).unwrap()).unwrap();
        let bundle = config
            .get("bundle")
            .map(|bundle| bundle.to_string())
            .unwrap_or_default();
        for forbidden in ["tests/", "fixtures", ".p12", ".pfx", "TEST-ONLY"] {
            assert!(
                !bundle.contains(forbidden),
                "{name}: bundle mentions {forbidden}"
            );
        }
    }
    assert!(configs >= 1, "no tauri configuration found");
    let mut rs_files = Vec::new();
    collect_rs_files(&manifest_dir.join("src"), &mut rs_files);
    for path in rs_files {
        let content = fs::read_to_string(&path).unwrap();
        // Production code only: unit tests at the end of a file may read the fixtures.
        let production = content.split("#[cfg(test)]").next().unwrap_or_default();
        for forbidden in [
            "fixtures/signing",
            "fixtures/signature",
            "join(\"signing\")",
            ".p12\"",
            ".pkcs1.der",
            "TEST-ONLY-pass",
            "TEST-ONLY-rsa",
            "TEST-ONLY-root-ca",
        ] {
            assert!(
                !production.contains(forbidden),
                "{path:?} refers to the TEST ONLY signing fixtures ({forbidden})"
            );
        }
    }
}

/// Prompt 11 G7 security boundary (design §13, §19): offline signature modules never touch
/// networking APIs, never embed root CA bundles or private keys, and never log secrets.
#[test]
fn signature_modules_have_no_network_logging_or_embedded_cert_bundles() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");
    let mut files = Vec::new();
    for dir in ["signature_verification", "signature_signing", "signing_broker"] {
        collect_rs_files(&src.join(dir), &mut files);
    }
    assert!(files.len() >= 20, "signature modules were not scanned");
    for path in files {
        let full = fs::read_to_string(&path).unwrap();
        let production = full.split("#[cfg(test)]").next().unwrap_or_default();
        for forbidden in [
            "reqwest",
            "std::net",
            "tokio::net",
            "TcpStream",
            "UdpSocket",
            "webpki",
            "BEGIN CERTIFICATE",
            "BEGIN PRIVATE KEY",
            "BEGIN RSA PRIVATE KEY",
            "tracing::",
            "log::",
            "println!",
            "eprintln!",
            "dbg!",
        ] {
            assert!(
                !production.contains(forbidden),
                "{path:?} uses forbidden G7 identifier {forbidden} in production code"
            );
        }
    }
}
