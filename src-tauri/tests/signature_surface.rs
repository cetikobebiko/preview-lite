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

/// Strips line/block comments and masks string/char literal contents so top-level
/// syntax scanning cannot be confused by comments, strings, or character literals.
fn strip_comments_and_mask_literals(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;

    while i < chars.len() {
        // Line comment
        if chars[i] == '/' && chars.get(i + 1) == Some(&'/') {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        // Nested block comment
        if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            let mut depth = 1usize;
            i += 2;
            while i < chars.len() && depth > 0 {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        let prev_is_ident = i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_');
        if !prev_is_ident {
            let prefix_len = if chars[i] == 'r' {
                Some(1)
            } else if matches!(chars[i], 'b' | 'c') && chars.get(i + 1) == Some(&'r') {
                Some(2)
            } else {
                None
            };
            if let Some(prefix_len) = prefix_len {
                let mut j = i + prefix_len;
                let mut hashes = 0usize;
                while chars.get(j) == Some(&'#') {
                    hashes += 1;
                    j += 1;
                }
                if chars.get(j) == Some(&'"') {
                    j += 1;
                    while j < chars.len() {
                        if chars[j] == '"'
                            && (0..hashes).all(|offset| chars.get(j + 1 + offset) == Some(&'#'))
                        {
                            j += 1 + hashes;
                            break;
                        }
                        j += 1;
                    }
                    out.push_str("\"\"");
                    i = j;
                    continue;
                }
            }
        }
        // Standard / byte / C string literal
        if chars[i] == '"' {
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' {
                    i = (i + 2).min(chars.len());
                } else if chars[i] == '"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str("\"\"");
            continue;
        }
        // Char / byte-char literal (distinguished from lifetimes like 'a or 'static)
        if chars[i] == '\'' {
            if chars.get(i + 1) == Some(&'\\') {
                i += 2;
                if i < chars.len() {
                    i += 1;
                }
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                if i < chars.len() {
                    i += 1;
                }
                out.push_str("''");
                continue;
            }
            if chars.get(i + 1).is_some_and(|&c| c != '\'') && chars.get(i + 2) == Some(&'\'') {
                i += 3;
                out.push_str("''");
                continue;
            }
        }

        out.push(chars[i]);
        i += 1;
    }

    out
}

fn is_cfg_test_attr(normalized_attr: &str) -> bool {
    if normalized_attr == "cfg(test)" {
        return true;
    }
    let Some(inner) = normalized_attr
        .strip_prefix("cfg(all(")
        .and_then(|s| s.strip_suffix("))"))
    else {
        return false;
    };
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut found_test = false;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            ',' if depth == 0 => {
                if &inner[start..idx] == "test" {
                    found_test = true;
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    depth == 0 && (found_test || &inner[start..] == "test")
}

fn is_external_mod_decl(tokens: &[String], module_name: &str) -> bool {
    match tokens {
        [m, name] if m == "mod" && name == module_name => true,
        [p, m, name] if p == "pub" && m == "mod" && name == module_name => true,
        [p, vis, m, name] if p == "pub" && vis == "(...)" && m == "mod" && name == module_name => {
            true
        }
        _ => false,
    }
}

fn skip_balanced(chars: &[char], start: usize, open: char, close: char) -> (usize, String) {
    debug_assert_eq!(chars.get(start), Some(&open));
    let mut depth = 1usize;
    let mut i = start + 1;
    let mut inner = String::new();
    while i < chars.len() && depth > 0 {
        let ch = chars[i];
        if ch == open {
            depth += 1;
            inner.push(ch);
        } else if ch == close {
            depth -= 1;
            if depth > 0 {
                inner.push(ch);
            }
        } else {
            inner.push(ch);
        }
        i += 1;
    }
    (i, inner)
}

/// Returns `true` iff `parent_source` contains at least one top-level external
/// `mod <module_name>;` declaration gated by `#[cfg(test)]` (without `#[path = ...]`)
/// and zero ungated declarations of `mod <module_name>;`.
fn parent_gates_test_submodule(parent_source: &str, module_name: &str) -> bool {
    let cleaned = strip_comments_and_mask_literals(parent_source);
    let chars: Vec<char> = cleaned.chars().collect();
    let mut i = 0;
    let mut pending_attrs: Vec<String> = Vec::new();
    let mut item_tokens: Vec<String> = Vec::new();
    let mut saw_gated = false;
    let mut saw_ungated = false;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        // Inner attribute `#![...]` applies to the enclosing module, not the next item.
        if ch == '#' && chars.get(i + 1) == Some(&'!') && chars.get(i + 2) == Some(&'[') {
            let (next_i, _) = skip_balanced(&chars, i + 2, '[', ']');
            i = next_i;
            continue;
        }
        // Outer attribute `#[...]`
        if ch == '#' && chars.get(i + 1) == Some(&'[') {
            let (next_i, inner) = skip_balanced(&chars, i + 1, '[', ']');
            if item_tokens.is_empty() {
                let normalized: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
                pending_attrs.push(normalized);
            }
            i = next_i;
            continue;
        }
        // Block body `{ ... }` finishes a top-level item (e.g. fn, struct, inline mod).
        if ch == '{' {
            let (next_i, _) = skip_balanced(&chars, i, '{', '}');
            pending_attrs.clear();
            item_tokens.clear();
            i = next_i;
            continue;
        }
        // Semicolon finishes a top-level item declaration.
        if ch == ';' {
            if is_external_mod_decl(&item_tokens, module_name) {
                let has_cfg_test = pending_attrs.iter().any(|attr| is_cfg_test_attr(attr));
                let has_path_attr = pending_attrs
                    .iter()
                    .any(|attr| attr == "path" || attr.starts_with("path="));
                if has_cfg_test && !has_path_attr {
                    saw_gated = true;
                } else {
                    saw_ungated = true;
                }
            }
            pending_attrs.clear();
            item_tokens.clear();
            i += 1;
            continue;
        }
        if ch == '(' {
            let (next_i, _) = skip_balanced(&chars, i, '(', ')');
            item_tokens.push("(...)".to_string());
            i = next_i;
            continue;
        }
        if ch == '[' {
            let (next_i, _) = skip_balanced(&chars, i, '[', ']');
            item_tokens.push("[...]".to_string());
            i = next_i;
            continue;
        }
        if ch.is_alphanumeric() || ch == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            item_tokens.push(chars[start..i].iter().collect());
            continue;
        }

        item_tokens.push(ch.to_string());
        i += 1;
    }

    saw_gated && !saw_ungated
}

/// Returns `true` only when `path` is a dedicated external test module file
/// (`tests.rs` or `test_support.rs`) whose parent module (`<dir>.rs` or `<dir>/mod.rs`)
/// explicitly gates `mod <stem>;` with `#[cfg(test)]`.
fn is_cfg_test_submodule(path: &Path) -> bool {
    let module_name = match path.file_name().and_then(|name| name.to_str()) {
        Some("tests.rs") => "tests",
        Some("test_support.rs") => "test_support",
        _ => return false,
    };
    let Some(parent_dir) = path.parent() else {
        return false;
    };
    let mut candidates = Vec::new();
    let mod_rs = parent_dir.join("mod.rs");
    if mod_rs.is_file() {
        candidates.push(mod_rs);
    }
    if let (Some(grandparent), Some(dir_name)) = (parent_dir.parent(), parent_dir.file_name()) {
        let sibling_rs = grandparent.join(format!("{}.rs", dir_name.to_string_lossy()));
        if sibling_rs.is_file() {
            candidates.push(sibling_rs);
        }
    }
    if candidates.len() != 1 {
        return false;
    }
    let Ok(parent_source) = fs::read_to_string(&candidates[0]) else {
        return false;
    };
    parent_gates_test_submodule(&parent_source, module_name)
}

/// Returns the production portion of `path`: empty for a dedicated `tests.rs` /
/// `test_support.rs` submodule verified to be `#[cfg(test)]`-gated in its parent
/// module, otherwise the prefix before inline `#[cfg(test)]`.
fn production_source(path: &Path) -> String {
    if is_cfg_test_submodule(path) {
        return String::new();
    }
    let full = fs::read_to_string(path).unwrap_or_else(|e| panic!("Failed to read {path:?}: {e}"));
    full.split("#[cfg(test)]")
        .next()
        .unwrap_or_default()
        .to_string()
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
        let content = production_source(path);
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
        // Production code only: inline `#[cfg(test)]` sections and parent-gated
        // `tests.rs`/`test_support.rs` submodules may read the fixtures.
        let production = production_source(&path);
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

/// Prompt 11 G4/G5/G7 security boundary (design §13, §19):
/// - `signature_verification`, `signature_signing`, `signing_broker`, `signature_trust`,
///   and `signature_settings` never touch networking APIs (`reqwest`, `std::net`, `tokio::net`).
/// - All LTV network calls live strictly inside `signature_ltv/network.rs` (zero other files
///   in `signature_ltv` may import `reqwest` or socket APIs).
/// - No production signature module embeds root CA bundles or private keys, or logs secrets.
/// - `signature_trust` test anchor override and `signature_ltv/network.rs` loopback override
///   are strictly gated behind `#[cfg(any(test, feature = "signing-test-support"))]`.
#[test]
fn signature_modules_have_no_network_logging_or_embedded_cert_bundles() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");
    let mut no_network_files = Vec::new();
    for dir in [
        "signature_verification",
        "signature_signing",
        "signing_broker",
        "signature_trust",
        "signature_ltv",
    ] {
        collect_rs_files(&src.join(dir), &mut no_network_files);
    }
    no_network_files.push(src.join("signature_settings.rs"));
    assert!(
        no_network_files.len() >= 30,
        "signature modules were not scanned"
    );

    let ltv_network_rs = src.join("signature_ltv").join("network.rs");
    for path in &no_network_files {
        let production = production_source(path);
        let is_ltv_network = path == &ltv_network_rs;

        for forbidden in [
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
                "{path:?} uses forbidden G4/G5/G7 identifier {forbidden} in production code"
            );
        }

        if !is_ltv_network {
            for forbidden_net in [
                "reqwest",
                "std::net",
                "tokio::net",
                "TcpStream",
                "UdpSocket",
            ] {
                assert!(
                    !production.contains(forbidden_net),
                    "{path:?} uses forbidden network identifier {forbidden_net} outside signature_ltv/network.rs"
                );
            }
        }
    }

    // Verify `signature_trust::evaluate_trust_with_test_anchors` is strictly compile-time gated.
    let trust_mod = fs::read_to_string(src.join("signature_trust").join("mod.rs"))
        .expect("Failed to read signature_trust/mod.rs");
    let test_override_pos = trust_mod
        .find("pub fn evaluate_trust_with_test_anchors")
        .expect("evaluate_trust_with_test_anchors must exist");
    let trust_attrs: String = trust_mod[..test_override_pos]
        .lines()
        .rev()
        .take_while(|line| {
            let line = line.trim();
            line.starts_with("#[") || line.starts_with("///") || line.is_empty()
        })
        .collect();
    assert!(
        trust_attrs.contains("#[cfg(any(test, feature = \"signing-test-support\"))]"),
        "evaluate_trust_with_test_anchors must be gated under #[cfg(any(test, feature = \"signing-test-support\"))]"
    );

    // Verify `signature_ltv/network.rs` loopback override is strictly compile-time gated.
    let ltv_net = fs::read_to_string(&ltv_network_rs)
        .expect("Failed to read signature_ltv/network.rs")
        .replace("\r\n", "\n");
    assert!(
        ltv_net.contains(
            "#[cfg(any(test, feature = \"signing-test-support\"))]\n    pub allow_loopback_for_test"
        ),
        "allow_loopback_for_test must be strictly gated under #[cfg(any(test, feature = \"signing-test-support\"))]"
    );
}

#[test]
fn cfg_test_submodule_isolation_requires_explicit_parent_gate() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");

    // Real dedicated test submodules in this crate whose parents gate them with #[cfg(test)].
    assert!(is_cfg_test_submodule(
        &src.join("page_boxes").join("tests.rs")
    ));
    assert!(is_cfg_test_submodule(
        &src.join("pdf_x_readiness").join("tests.rs")
    ));
    assert!(is_cfg_test_submodule(
        &src.join("forms").join("test_support.rs")
    ));
    // Non-test production files are never skipped.
    assert!(!is_cfg_test_submodule(&src.join("page_boxes.rs")));

    // Positive cases for parent module gating.
    assert!(parent_gates_test_submodule(
        "fn prod() {}\n#[cfg(test)]\nmod tests;\n",
        "tests"
    ));
    assert!(parent_gates_test_submodule(
        "#[cfg(test)]\npub(crate) mod test_support;\n",
        "test_support"
    ));
    assert!(parent_gates_test_submodule(
        "#[cfg(test)]\n#[allow(dead_code)]\nmod tests;\n",
        "tests"
    ));
    assert!(parent_gates_test_submodule(
        "#[cfg(all(test, target_os = \"macos\"))]\nmod tests;\n",
        "tests"
    ));

    // Negative cases: ungated, commented out, misplaced attribute, overly broad cfg,
    // inline module, #[path], or dual gated+ungated declarations must NOT be skipped.
    assert!(!parent_gates_test_submodule("mod tests;\n", "tests"));
    assert!(!parent_gates_test_submodule(
        "// #[cfg(test)]\nmod tests;\n",
        "tests"
    ));
    assert!(!parent_gates_test_submodule(
        "/* #[cfg(test)] */\nmod tests;\n",
        "tests"
    ));
    assert!(!parent_gates_test_submodule(
        "#[cfg(test)]\nfn helper() {}\nmod tests;\n",
        "tests"
    ));
    assert!(!parent_gates_test_submodule(
        "#[cfg(any(test, debug_assertions))]\nmod tests;\n",
        "tests"
    ));
    assert!(!parent_gates_test_submodule(
        "#[cfg(test)]\nmod tests { fn t() {} }\n",
        "tests"
    ));
    assert!(!parent_gates_test_submodule(
        "#[cfg(test)]\n#[path = \"other.rs\"]\nmod tests;\n",
        "tests"
    ));
    assert!(!parent_gates_test_submodule(
        "#[cfg(test)]\nmod tests;\n#[cfg(not(test))]\nmod tests;\n",
        "tests"
    ));
}
