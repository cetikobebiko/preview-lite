//! NATIVE_PLATFORM: offline signature verification of the TEST ONLY G2/G6 fixtures and
//! programmatic/adversarial §15 classes with the real PDFium runtime (Prompt 11 G2 + G6).
//! Expected results are known by construction (`signature_support`); cryptography is not mocked.

mod signature_support;

use parking_lot::Mutex;
use preview_alternative_lib::signature_verification::inspect::inspect_signatures;
use preview_alternative_lib::signature_verification::*;
use std::path::{Path, PathBuf};

static PDFIUM_TEST_MUTEX: Mutex<()> = Mutex::new(());

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("signature")
        .join(name)
}

fn inspect_with(name: &str, credential: Option<&str>) -> PdfSignatureVerificationReport {
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let path = fixture(name);
    let report = inspect_signatures(&path, credential, "session-test", 7)
        .unwrap_or_else(|(code, message)| panic!("{name}: {code} {message}"));
    validate_report(&report, "session-test", 7).unwrap_or_else(|error| panic!("{name}: {error:?}"));
    report
}

fn inspect(name: &str) -> PdfSignatureVerificationReport {
    inspect_with(name, None)
}

fn only(report: &PdfSignatureVerificationReport) -> &PdfSignatureReport {
    assert_eq!(report.signatures.len(), 1, "{report:#?}");
    &report.signatures[0]
}

fn codes(findings: &[ValidationFinding]) -> Vec<&str> {
    findings
        .iter()
        .map(|finding| finding.code.as_str())
        .collect()
}

/// G4/G5 offline-default invariants: untrusted test fixtures are never overclaimed as
/// `Trusted` or validated PAdES, and offline mode never claims online revocation.
fn assert_option1(report: &PdfSignatureVerificationReport) {
    for signature in &report.signatures {
        assert_ne!(signature.trust_status, TrustChainStatus::Trusted);
        assert_eq!(signature.revocation_status, RevocationStatus::NotChecked);
        assert_eq!(signature.pades_validated_level, PadesLevel::None);
    }
}

fn assert_valid(signature: &PdfSignatureReport, algorithm: &str, level: PadesLevel) {
    assert_eq!(
        signature.byte_range_status,
        ByteRangeStatus::Valid,
        "{signature:#?}"
    );
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid,
        "{signature:#?}"
    );
    assert_eq!(signature.signature_algorithm.as_deref(), Some(algorithm));
    assert_eq!(signature.pades_detected_level, level);
    assert_eq!(signature.signer_certificate, CertificateMatch::Found);
    assert_eq!(
        signature.algorithm_policy.digest_policy.policy_status,
        AlgorithmPolicyStatus::Allowed
    );
    assert_eq!(
        signature.algorithm_policy.signature_policy.policy_status,
        AlgorithmPolicyStatus::Allowed
    );
}

#[test]
fn unsigned_documents_have_no_signatures() {
    let report = inspect("sig-01-unsigned.pdf");
    assert_eq!(report.total_signatures, 0);
    assert_eq!(report.inspection_status, InspectionStatus::Complete);
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );
    assert!(codes(&report.global_findings).contains(&"NO_SIGNATURES"));

    let report = inspect("sig-03-empty-signature-field.pdf");
    assert_eq!(report.total_signatures, 0);
    assert_eq!(report.discovery.empty_signature_field_count, 1);
    // PDFium lists the empty field as a signature object (G2 spike); it is not a signature.
    assert_eq!(report.discovery.pdfium_signature_object_count, Some(1));
}

#[test]
fn valid_signatures_of_every_supported_algorithm_verify() {
    for (name, algorithm, digest) in [
        (
            "sig-09-rsa-pkcs1-sha256.pdf",
            "RSA-PKCS1v15-2048",
            "SHA-256",
        ),
        ("sig-10-rsa-pss-sha384.pdf", "RSA-PSS-2048", "SHA-384"),
        ("sig-11-ecdsa-p256-sha256.pdf", "ECDSA-P256", "SHA-256"),
        ("sig-12-ecdsa-p384-sha384.pdf", "ECDSA-P384", "SHA-384"),
    ] {
        let report = inspect(name);
        assert_option1(&report);
        let signature = only(&report);
        assert_valid(signature, algorithm, PadesLevel::PadesBB);
        assert_eq!(
            signature.digest_algorithm.as_deref(),
            Some(digest),
            "{name}"
        );
        assert_eq!(
            signature.document_modification,
            ModificationScope::NoLaterRevision,
            "{name}"
        );
        assert_eq!(signature.revision_index, Some(0), "{name}");
        assert_eq!(
            signature.field_name.as_deref(),
            Some("Signature1"),
            "{name}"
        );
        assert!(
            signature.claimed_signing_time.cms_signing_time.is_some(),
            "{name}"
        );
        let identity = signature.signer_identity.as_ref().unwrap();
        assert_eq!(
            identity.organization.as_deref(),
            Some("TEST ONLY"),
            "{name}"
        );
        assert_eq!(identity.country.as_deref(), Some("TR"), "{name}");
        assert_eq!(
            report.document_modification_status,
            DocumentModificationStatus::NoModifications,
            "{name}"
        );
        assert_eq!(
            report.inspection_status,
            InspectionStatus::Complete,
            "{name}"
        );
    }
}

#[test]
fn adbe_pkcs7_without_signed_attributes_verifies_but_is_not_pades() {
    let report = inspect("sig-09b-adbe-pkcs7-no-signed-attributes.pdf");
    let signature = only(&report);
    assert_valid(signature, "RSA-PKCS1v15-2048", PadesLevel::None);
    assert_eq!(signature.claimed_signing_time.cms_signing_time, None);
}

#[test]
fn two_signatures_are_verified_independently() {
    let report = inspect("sig-16-two-signatures.pdf");
    assert_option1(&report);
    assert_eq!(report.total_signatures, 2);
    let [first, second] = report.signatures.as_slice() else {
        panic!()
    };
    assert_valid(first, "RSA-PKCS1v15-2048", PadesLevel::PadesBB);
    assert_valid(second, "ECDSA-P256", PadesLevel::PadesBB);
    assert_eq!(first.revision_index, Some(0));
    assert_eq!(second.revision_index, Some(1));
    assert_eq!(
        first.document_modification,
        ModificationScope::LaterRevisionUnclassified
    );
    assert_eq!(
        first.later_revisions,
        vec![LaterRevision {
            revision_index: 1,
            kind: LaterRevisionKind::Signed
        }]
    );
    assert_eq!(
        second.document_modification,
        ModificationScope::NoLaterRevision
    );
    assert_ne!(first.signature_id, second.signature_id);
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::NoModifications
    );
}

#[test]
fn tampering_is_invalid() {
    for (name, code) in [
        (
            "sig-19-modified-after-signing.pdf",
            "SIGNATURE_DIGEST_MISMATCH",
        ),
        ("sig-21-bad-signature-value.pdf", "SIGNATURE_VALUE_INVALID"),
        (
            "sig-22-message-digest-mismatch.pdf",
            "SIGNATURE_DIGEST_MISMATCH",
        ),
        (
            "sig-24-content-type-missing.pdf",
            "CMS_CONTENT_TYPE_ATTRIBUTE_INVALID",
        ),
        ("sig-wrong-key.pdf", "SIGNATURE_VALUE_INVALID"),
    ] {
        let report = inspect(name);
        let signature = only(&report);
        assert_eq!(
            signature.byte_range_status,
            ByteRangeStatus::Valid,
            "{name}"
        );
        assert_eq!(
            signature.cryptographic_integrity,
            CryptographicIntegrityStatus::Invalid,
            "{name}"
        );
        assert_eq!(
            report.document_modification_status,
            DocumentModificationStatus::Indeterminate,
            "{name}: tampered document must not report NoModifications"
        );
        assert!(
            codes(&signature.findings).contains(&code),
            "{name}: {:?}",
            signature.findings
        );
    }
}

#[test]
fn weak_algorithms_are_reported_not_verified() {
    let report = inspect("sig-27-sha1-digest.pdf");
    let signature = only(&report);
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::UnsupportedAlgorithm
    );
    assert_eq!(
        signature.algorithm_policy.digest_policy.policy_status,
        AlgorithmPolicyStatus::Disallowed
    );
    assert!(codes(&signature.findings).contains(&"SIGNATURE_ALGORITHM_FORBIDDEN"));

    let report = inspect("sig-rsa-1024-weak-key.pdf");
    let signature = only(&report);
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::UnsupportedAlgorithm
    );
    assert_eq!(
        signature.algorithm_policy.signature_policy.policy_status,
        AlgorithmPolicyStatus::Disallowed
    );
    assert_eq!(signature.signature_algorithm.as_deref(), Some("RSA-1024"));
}

#[test]
fn signer_certificate_must_be_found_exactly_once() {
    let report = inspect("sig-signer-certificate-missing.pdf");
    let signature = only(&report);
    assert_eq!(signature.signer_certificate, CertificateMatch::Missing);
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Indeterminate
    );
    assert!(signature.signer_identity.is_none());

    let report = inspect("sig-signer-certificate-ambiguous.pdf");
    let signature = only(&report);
    assert_eq!(signature.signer_certificate, CertificateMatch::Ambiguous);
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Indeterminate
    );
}

#[test]
fn later_revisions_and_trailing_bytes_do_not_break_the_signature() {
    let report = inspect("sig-unsigned-revision-after-signing.pdf");
    let signature = only(&report);
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    assert_eq!(
        signature.document_modification,
        ModificationScope::LaterRevisionUnclassified
    );
    assert_eq!(
        signature.later_revisions,
        vec![LaterRevision {
            revision_index: 1,
            kind: LaterRevisionKind::Unsigned
        }]
    );
    assert!(codes(&signature.findings).contains(&"UNSIGNED_LATER_REVISION"));
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );

    let report = inspect("sig-trailing-bytes.pdf");
    let signature = only(&report);
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    assert_eq!(
        signature.document_modification,
        ModificationScope::LaterRevisionUnclassified
    );
    assert!(report.revisions.trailing_bytes > 0);
    assert!(codes(&report.global_findings).contains(&"TRAILING_BYTES_AFTER_LAST_REVISION"));
}

#[test]
fn docmdp_is_reported_and_later_changes_are_not_classified() {
    let report = inspect("sig-39-docmdp-p1.pdf");
    let signature = only(&report);
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    let docmdp = signature.docmdp.as_ref().unwrap();
    assert_eq!(
        docmdp.permission,
        Some(CertificationPermission::NoChangesPermitted)
    );
    assert!(docmdp.certification_signature);
    assert_eq!(
        report.certification_permission,
        Some(CertificationPermission::NoChangesPermitted)
    );

    let report = inspect("sig-39b-docmdp-p1-later-revision.pdf");
    let signature = only(&report);
    assert_eq!(
        signature.document_modification,
        ModificationScope::LaterRevisionUnclassified
    );
    assert!(codes(&signature.findings).contains(&"DOCMDP_P1_LATER_REVISION"));
}

#[test]
fn timestamps_are_detected_not_verified() {
    let report = inspect("sig-doc-timestamp.pdf");
    let signature = only(&report);
    assert_eq!(signature.kind, SignatureKind::DocumentTimestamp);
    assert_ne!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    let doc_ts = signature
        .signature_timestamp
        .as_ref()
        .expect("document timestamp report present");
    assert_eq!(doc_ts.timestamp_type, TimestampType::DocumentTimestamp);
    assert_ne!(doc_ts.timestamp_status, TimestampStatus::Valid);
    assert_eq!(report.discovery.document_timestamp_count, 1);
    assert_eq!(report.doc_timestamps.len(), 1);

    let report = inspect("sig-signature-timestamp-attribute.pdf");
    let signature = only(&report);
    assert_valid(signature, "RSA-PKCS1v15-2048", PadesLevel::PadesBT);
    let sig_ts = signature
        .signature_timestamp
        .as_ref()
        .expect("signature timestamp report present");
    assert_eq!(sig_ts.timestamp_type, TimestampType::SignatureTimestamp);
    assert_ne!(sig_ts.timestamp_status, TimestampStatus::Valid);
    assert_eq!(signature.pades_validated_level, PadesLevel::None);
}

#[test]
fn canonical_discovery_finds_what_pdfium_does_not_list() {
    let report = inspect("sig-signed-kid-field.pdf");
    let signature = only(&report);
    assert_eq!(signature.field_name.as_deref(), Some("Parent.Kid"));
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    assert!(codes(&report.global_findings).contains(&"SIGNATURE_NOT_VISIBLE_TO_PDFIUM"));

    let report = inspect("sig-unreferenced-signature-dictionary.pdf");
    assert_eq!(report.total_signatures, 0);
    assert_eq!(report.discovery.unreferenced_signature_dictionary_count, 1);
    assert!(codes(&report.global_findings).contains(&"SIGNATURE_DICTIONARY_UNREFERENCED"));
}

#[test]
fn hostile_byte_ranges_are_invalid() {
    for (name, code) in [
        (
            "sig-49-byterange-overlapping.pdf",
            "SIGNATURE_BYTE_RANGE_INVALID",
        ),
        (
            "sig-50-byterange-out-of-bounds.pdf",
            "SIGNATURE_BYTE_RANGE_INVALID",
        ),
        (
            "sig-51-byterange-negative.pdf",
            "SIGNATURE_BYTE_RANGE_INVALID",
        ),
        (
            "sig-52-byterange-uncovered-gap.pdf",
            "SIGNATURE_BYTE_RANGE_GAP_DETECTED",
        ),
        (
            "sig-53-byterange-two-exclusions.pdf",
            "SIGNATURE_BYTE_RANGE_INVALID",
        ),
    ] {
        let report = inspect(name);
        let signature = only(&report);
        assert_eq!(
            signature.byte_range_status,
            ByteRangeStatus::Invalid,
            "{name}"
        );
        assert_eq!(
            signature.document_modification,
            ModificationScope::ByteRangeInvalid,
            "{name}"
        );
        assert_ne!(
            signature.cryptographic_integrity,
            CryptographicIntegrityStatus::Valid,
            "{name}"
        );
        assert!(
            codes(&signature.findings).contains(&code),
            "{name}: {:?}",
            signature.findings
        );
        assert_eq!(
            report.document_modification_status,
            DocumentModificationStatus::Indeterminate,
            "{name}"
        );
    }
}

#[test]
fn hostile_contents_are_malformed() {
    for name in ["sig-54-empty-contents.pdf", "sig-55-malformed-der.pdf"] {
        let report = inspect(name);
        let signature = only(&report);
        assert_eq!(
            signature.cryptographic_integrity,
            CryptographicIntegrityStatus::Malformed,
            "{name}"
        );
        assert!(
            codes(&signature.findings).contains(&"SIGNATURE_CMS_PARSE_FAILED"),
            "{name}"
        );
    }
}

#[test]
fn existing_signature_marked_fixtures_have_an_uncovered_gap() {
    // Design §7 note: `/ByteRange [0 100 200 300]` does not cover the file.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures");
    for path in [
        root.join(["sanit", "ization"].concat())
            .join("signature.pdf"),
        root.join(["redac", "tion"].concat())
            .join("signature-marked-byterange.pdf"),
    ] {
        let _guard = PDFIUM_TEST_MUTEX.lock();
        let report = inspect_signatures(&path, None, "s", 1).unwrap();
        let signature = only(&report);
        assert_eq!(
            signature.byte_range_status,
            ByteRangeStatus::Invalid,
            "{path:?}"
        );
        assert!(
            codes(&signature.findings).contains(&"SIGNATURE_BYTE_RANGE_GAP_DETECTED"),
            "{path:?}: {:?}",
            signature.findings
        );
        assert_ne!(
            signature.cryptographic_integrity,
            CryptographicIntegrityStatus::Valid
        );
    }
}

#[test]
fn encrypted_documents_need_the_session_credential() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("pdf")
        .join("encrypted.pdf");
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let without = inspect_signatures(&path, None, "s", 1).unwrap();
    assert_eq!(without.inspection_status, InspectionStatus::Indeterminate);
    assert!(codes(&without.global_findings).contains(&"SIGNATURE_DOCUMENT_UNREADABLE"));
    let with = inspect_signatures(&path, Some("fixture-password"), "s", 1).unwrap();
    assert_ne!(with.inspection_status, InspectionStatus::Indeterminate);
    assert_eq!(with.total_signatures, 0);
}

#[test]
fn missing_contents_with_byte_range_framing_hex_blob_is_rejected() {
    let mut bytes = std::fs::read(fixture("sig-09-rsa-pkcs1-sha256.pdf")).unwrap();
    let needle = b"/Contents <";
    let position = bytes
        .windows(needle.len())
        .rposition(|window| window == needle)
        .expect("fixture must contain /Contents <");
    // Same-length rename removes /Contents from the /Sig dictionary while keeping the
    // <hex> CMS blob at the exact ByteRange offsets.
    bytes[position..position + needle.len()].copy_from_slice(b"/Xontents <");

    let dir = tempfile::tempdir().unwrap();
    let crafted = dir.path().join("crafted-missing-contents.pdf");
    std::fs::write(&crafted, &bytes).unwrap();

    let _guard = PDFIUM_TEST_MUTEX.lock();
    let report = inspect_signatures(&crafted, None, "session-h4-native", 3).unwrap();
    validate_report(&report, "session-h4-native", 3).unwrap();
    let signature = only(&report);
    assert_eq!(signature.byte_range_status, ByteRangeStatus::Invalid);
    assert_eq!(
        signature.document_modification,
        ModificationScope::ByteRangeInvalid
    );
    assert_ne!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    assert_eq!(
        signature.cryptographic_integrity,
        CryptographicIntegrityStatus::Malformed
    );
    assert!(codes(&signature.findings).contains(&"SIGNATURE_BYTE_RANGE_INVALID"));
    assert!(codes(&report.global_findings).contains(&"SIGNATURE_CONTENTS_MISSING"));
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );
}

#[test]
fn reports_are_deterministic() {
    use preview_alternative_lib::signature_verification::inspect::{
        inspect_signatures_with_options, InspectOptions,
    };
    let path = fixture("sig-16-two-signatures.pdf");
    let options = InspectOptions {
        now_unix: Some(1_767_225_600),
        ..InspectOptions::default()
    };
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let first = inspect_signatures_with_options(&path, None, "session-test", 7, &options).unwrap();
    let second = inspect_signatures_with_options(&path, None, "session-test", 7, &options).unwrap();
    assert_eq!(first, second);
}

// ---------------------------------------------------------------------------------------
// Prompt 11 G6: Programmatic & adversarial §15 class closure under OPTION_2
// ---------------------------------------------------------------------------------------

fn inspect_bytes(
    label: &str,
    bytes: &[u8],
    credential: Option<&str>,
) -> PdfSignatureVerificationReport {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{label}.pdf"));
    std::fs::write(&path, bytes).unwrap();
    let _guard = PDFIUM_TEST_MUTEX.lock();
    let report = inspect_signatures(&path, credential, "session-g6", 11)
        .unwrap_or_else(|(code, message)| panic!("{label}: {code} {message}"));
    validate_report(&report, "session-g6", 11).unwrap_or_else(|error| panic!("{label}: {error:?}"));
    report
}

fn build_linearized_unsigned_pdf() -> Vec<u8> {
    // Minimal 2-xref linearized structure (§15 class 04 & base for class 43):
    // First revision carries /Linearized 1 + catalog + page 1; second revision adds a classic
    // second xref table pointing back via /Prev.
    let mut pdf = signature_support::Pdf::new();
    let content = "q 0 0 1 rg 20 20 160 160 re f Q";
    pdf.revision(
        &[
            (
                7,
                "<< /Linearized 1 /L 1024 /H [0 0] /O 3 /E 512 /N 1 /T 256 >>".to_string(),
            ),
            (
                1,
                "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [] /SigFlags 3 >> >>"
                    .to_string(),
            ),
            (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 6 0 R /Annots [] >>"
                    .to_string(),
            ),
            (
                6,
                format!(
                    "<< /Length {} >>\nstream\n{content}\nendstream",
                    content.len()
                ),
            ),
        ],
        1,
    );
    pdf.revision(
        &[(8, "<< /Producer (TEST ONLY linearized) >>".to_string())],
        1,
    );
    pdf.bytes
}

fn build_objstm_xref_stream_pdf() -> Vec<u8> {
    use lopdf::{dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 0 0 1 rg 20 20 160 160 re f Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Contents" => content_id,
        "Annots" => Object::Array(vec![]),
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let acroform_id = doc.add_object(dictionary! {
        "Fields" => Object::Array(vec![]),
        "SigFlags" => 3,
    });
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => acroform_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_modern(&mut bytes).unwrap();
    assert!(
        bytes.windows(b"/ObjStm".len()).any(|w| w == b"/ObjStm"),
        "save_modern must emit /ObjStm"
    );
    assert!(
        bytes.windows(b"/XRef".len()).any(|w| w == b"/XRef"),
        "save_modern must emit /Type /XRef"
    );
    bytes
}

fn append_signed_revision_with_lopdf(
    base_bytes: &[u8],
    spec: &signature_support::CmsSpec,
    field_name: &str,
) -> Vec<u8> {
    use lopdf::{dictionary, Document, IncrementalDocument, Object, StringFormat};
    let previous = Document::load_mem(base_bytes).unwrap();
    let mut inc = IncrementalDocument::create_from(base_bytes.to_vec(), previous);
    let first_page = *inc.get_prev_documents().get_pages().get(&1).unwrap();
    let catalog_id = inc
        .get_prev_documents()
        .trailer
        .get(b"Root")
        .unwrap()
        .as_reference()
        .unwrap();
    let acroform_id = match inc
        .get_prev_documents()
        .get_dictionary(catalog_id)
        .unwrap()
        .get(b"AcroForm")
    {
        Ok(Object::Reference(id)) => *id,
        _ => {
            let id = inc
                .new_document
                .add_object(dictionary! { "Fields" => Object::Array(vec![]), "SigFlags" => 3 });
            inc.opt_clone_object_to_new_document(catalog_id).unwrap();
            inc.new_document
                .get_dictionary_mut(catalog_id)
                .unwrap()
                .set("AcroForm", id);
            id
        }
    };

    let marker = vec![
        Object::Integer(0),
        Object::Integer(1_111_111_111),
        Object::Integer(2_222_222_222),
        Object::Integer(3_333_333_333),
    ];
    let sig_id = inc.new_document.add_object(dictionary! {
        "Type" => "Sig",
        "Filter" => "Adobe.PPKLite",
        "SubFilter" => "ETSI.CAdES.detached",
        "ByteRange" => Object::Array(marker),
        "Contents" => Object::String(vec![0u8; signature_support::CONTENTS_BYTES], StringFormat::Hexadecimal),
        "M" => Object::String(b"D:20260101000000Z".to_vec(), StringFormat::Literal),
    });
    let widget_id = inc.new_document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Sig",
        "T" => Object::String(field_name.as_bytes().to_vec(), StringFormat::Literal),
        "V" => sig_id,
        "Rect" => Object::Array(vec![0.into(), 0.into(), 0.into(), 0.into()]),
        "F" => 132,
        "P" => first_page,
    });
    inc.opt_clone_object_to_new_document(first_page).unwrap();
    let page_dict = inc.new_document.get_dictionary_mut(first_page).unwrap();
    let mut annots = page_dict
        .get(b"Annots")
        .ok()
        .and_then(|o| o.as_array().ok())
        .cloned()
        .unwrap_or_default();
    annots.push(Object::Reference(widget_id));
    page_dict.set("Annots", Object::Array(annots));

    inc.opt_clone_object_to_new_document(acroform_id).unwrap();
    let af_dict = inc.new_document.get_dictionary_mut(acroform_id).unwrap();
    let mut fields = af_dict
        .get(b"Fields")
        .ok()
        .and_then(|o| o.as_array().ok())
        .cloned()
        .unwrap_or_default();
    fields.push(Object::Reference(widget_id));
    af_dict.set("Fields", Object::Array(fields));
    af_dict.set("SigFlags", 3);

    let mut out = Vec::new();
    inc.save_to(&mut out).unwrap();

    // Patch ByteRange and /Contents in the appended section.
    let marker_bytes = b"[0 1111111111 2222222222 3333333333]";
    let base_len = base_bytes.len();
    let marker_rel = signature_support::find(&out[base_len..], marker_bytes)
        .expect("ByteRange marker in appended section");
    let marker_pos = base_len + marker_rel;
    let needle = format!("<{}>", "00".repeat(signature_support::CONTENTS_BYTES));
    let contents_rel = signature_support::find(&out[base_len..], needle.as_bytes())
        .expect("/Contents placeholder in appended section");
    let b = base_len + contents_rel;
    let c = b + needle.len();
    let d = out.len() - c;
    let mut patched = format!("[0 {b} {c} {d}]").into_bytes();
    patched.pop();
    patched.resize(marker_bytes.len() - 1, b' ');
    patched.push(b']');
    out[marker_pos..marker_pos + marker_bytes.len()].copy_from_slice(&patched);

    let mut covered = out[..b].to_vec();
    covered.extend_from_slice(&out[c..]);
    let cms = signature_support::build_cms(spec, &covered);
    let hex: String = cms.iter().map(|byte| format!("{byte:02X}")).collect();
    out[b + 1..b + 1 + hex.len()].copy_from_slice(hex.as_bytes());
    out
}

/// §15 classes 02 (100+ page unsigned), 04 (linearized unsigned), and 05 (/ObjStm + /XRef unsigned).
#[test]
fn multi_page_linearized_and_objstm_unsigned_documents_verify_as_unsigned() {
    // Class 02: 105-page unsigned PDF 1.7.
    let mut pdf = signature_support::Pdf::new();
    let mut objects: Vec<(u32, String)> = Vec::new();
    let mut kids = Vec::new();
    objects.push((1, "<< /Type /Catalog /Pages 2 0 R >>".to_string()));
    for page_index in 0..105u32 {
        let page_id = 3 + page_index;
        kids.push(format!("{page_id} 0 R"));
        objects.push((
            page_id,
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>".to_string(),
        ));
    }
    objects.push((
        2,
        format!("<< /Type /Pages /Kids [{}] /Count 105 >>", kids.join(" ")),
    ));
    pdf.revision(&objects, 1);
    let report = inspect_bytes("class-02-105-pages", &pdf.bytes, None);
    assert_eq!(report.total_signatures, 0);
    assert_eq!(report.inspection_status, InspectionStatus::Complete);
    assert!(codes(&report.global_findings).contains(&"NO_SIGNATURES"));

    // Class 04: linearized unsigned PDF.
    let linearized = build_linearized_unsigned_pdf();
    let report = inspect_bytes("class-04-linearized", &linearized, None);
    assert_eq!(report.total_signatures, 0);
    assert_eq!(report.inspection_status, InspectionStatus::Complete);
    assert_eq!(report.revisions.revision_count, 2);

    // Class 05: /ObjStm + /Type /XRef unsigned PDF.
    let objstm = build_objstm_xref_stream_pdf();
    let report = inspect_bytes("class-05-objstm-xref", &objstm, None);
    assert_eq!(report.total_signatures, 0);
    assert_eq!(report.inspection_status, InspectionStatus::Complete);
    assert_eq!(report.revisions.revision_count, 1);
}

/// §15 class 17 (3 sequential signatures, different signers) + G6 §6 mixed-validity multi-signature.
#[test]
fn three_sequential_signatures_and_mixed_validity_are_independent() {
    use signature_support::*;
    let s = signers();
    let mut pdf = Base::new(Layout::Signed).build();
    sign_last(&mut pdf.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone()),
            covered,
        )
    });
    add_second_signature(&mut pdf, "");
    sign_last(&mut pdf.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.p256.clone(), s.p256_certificate.clone()),
            covered,
        )
    });
    add_third_signature(&mut pdf, "");
    let mut p384_spec = CmsSpec::new(s.p384.clone(), s.p384_certificate.clone());
    p384_spec.hash = Hash::Sha384;
    sign_last(&mut pdf.bytes, |covered| build_cms(&p384_spec, covered));

    let report = inspect_bytes("class-17-three-sigs", &pdf.bytes, None);
    assert_option1(&report);
    assert_eq!(report.total_signatures, 3);
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::NoModifications
    );
    let [first, second, third] = report.signatures.as_slice() else {
        panic!("expected 3 signatures");
    };
    assert_valid(first, "RSA-PKCS1v15-2048", PadesLevel::PadesBB);
    assert_valid(second, "ECDSA-P256", PadesLevel::PadesBB);
    assert_valid(third, "ECDSA-P384", PadesLevel::PadesBB);
    assert_eq!(first.revision_index, Some(0));
    assert_eq!(second.revision_index, Some(1));
    assert_eq!(third.revision_index, Some(2));
    assert_eq!(first.later_revisions.len(), 2);
    assert_eq!(second.later_revisions.len(), 1);
    assert!(third.later_revisions.is_empty());
    assert_ne!(first.signature_id, second.signature_id);
    assert_ne!(second.signature_id, third.signature_id);

    // Mixed validity A: first signature valid, second signature value corrupted.
    let mut mixed_a = Base::new(Layout::Signed).build();
    sign_last(&mut mixed_a.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone()),
            covered,
        )
    });
    add_second_signature(&mut mixed_a, "");
    let mut corrupt_second = CmsSpec::new(s.p256.clone(), s.p256_certificate.clone());
    corrupt_second.corrupt_signature = true;
    sign_last(&mut mixed_a.bytes, |covered| {
        build_cms(&corrupt_second, covered)
    });
    let report = inspect_bytes("mixed-validity-a", &mixed_a.bytes, None);
    assert_eq!(report.total_signatures, 2);
    assert_eq!(
        report.signatures[0].cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    assert_eq!(
        report.signatures[1].cryptographic_integrity,
        CryptographicIntegrityStatus::Invalid
    );
    assert!(codes(&report.signatures[1].findings).contains(&"SIGNATURE_VALUE_INVALID"));
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );

    // Mixed validity B: first signature value corrupted, second signature valid.
    let mut mixed_b = Base::new(Layout::Signed).build();
    let mut corrupt_first = CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone());
    corrupt_first.corrupt_signature = true;
    sign_last(&mut mixed_b.bytes, |covered| {
        build_cms(&corrupt_first, covered)
    });
    add_second_signature(&mut mixed_b, "");
    sign_last(&mut mixed_b.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.p256.clone(), s.p256_certificate.clone()),
            covered,
        )
    });
    let report = inspect_bytes("mixed-validity-b", &mixed_b.bytes, None);
    assert_eq!(report.total_signatures, 2);
    assert_eq!(
        report.signatures[0].cryptographic_integrity,
        CryptographicIntegrityStatus::Invalid
    );
    assert_eq!(
        report.signatures[1].cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );
}

/// §15 class 20: page tree structural tampering in-place vs unsigned incremental page addition.
#[test]
fn structural_page_modification_and_incremental_page_addition_fail_closed() {
    use signature_support::*;
    let s = signers();
    let mut base = Base::new(Layout::Signed).build();
    sign_last(&mut base.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone()),
            covered,
        )
    });

    // In-place page tree tampering within covered bytes (/Count 1 -> /Count 2).
    let mut in_place = base.bytes.clone();
    let at = find(&in_place, b"/Count 1").expect("/Count 1");
    in_place[at + 7] = b'2';
    let report = inspect_bytes("class-20-in-place", &in_place, None);
    let sig = only(&report);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::Invalid
    );
    assert!(codes(&sig.findings).contains(&"SIGNATURE_DIGEST_MISMATCH"));
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );

    // Incremental unsigned revision adding a second page after signing.
    let mut appended = base.clone_pdf();
    add_second_page_revision(&mut appended);
    let report = inspect_bytes("class-20-incremental-page", &appended.bytes, None);
    let sig = only(&report);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::Valid
    );
    assert_eq!(
        sig.document_modification,
        ModificationScope::LaterRevisionUnclassified
    );
    assert!(codes(&sig.findings).contains(&"UNSIGNED_LATER_REVISION"));
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );
}

/// Swaps the first two elements of `[0] IMPLICIT SignedAttributes` inside a CMS DER so the
/// SET OF order is non-canonical while preserving every outer DER length.
fn break_signed_attrs_canonical_order(cms: &[u8]) -> Vec<u8> {
    fn tlv_len(bytes: &[u8], pos: usize) -> (usize, usize) {
        let first = bytes[pos + 1];
        if first < 0x80 {
            (2, usize::from(first))
        } else {
            let count = usize::from(first & 0x7f);
            let mut len = 0usize;
            for i in 0..count {
                len = (len << 8) | usize::from(bytes[pos + 2 + i]);
            }
            (2 + count, len)
        }
    }
    // Locate tag 0xA0 followed by SEQUENCE (0x30) + OID (0x06) inside SignerInfo.
    let mut out = cms.to_vec();
    for pos in 0..out.len().saturating_sub(8) {
        if out[pos] != 0xA0 {
            continue;
        }
        let (hdr, len) = tlv_len(&out, pos);
        if pos + hdr + len > out.len() {
            continue;
        }
        let first_start = pos + hdr;
        if out.get(first_start) != Some(&0x30) {
            continue;
        }
        let (h1, l1) = tlv_len(&out, first_start);
        let second_start = first_start + h1 + l1;
        if second_start >= pos + hdr + len || out.get(second_start) != Some(&0x30) {
            continue;
        }
        let (h2, l2) = tlv_len(&out, second_start);
        let second_end = second_start + h2 + l2;
        if second_end > pos + hdr + len {
            continue;
        }
        let first = out[first_start..second_start].to_vec();
        let second = out[second_start..second_end].to_vec();
        if first != second {
            let mut swapped = second;
            swapped.extend_from_slice(&first);
            out[first_start..second_end].copy_from_slice(&swapped);
            return out;
        }
    }
    panic!("could not locate [0] SignedAttributes with >=2 attributes in CMS DER");
}

/// §15 classes 23 (signing-certificate-v2 mismatch), 24b (wrong content-type OID),
/// 25 (non-canonical SignedAttributes DER), and 26 (signature replay from another document).
#[test]
fn cms_attribute_and_replay_attacks_are_invalid_or_malformed() {
    use signature_support::*;
    let s = signers();
    let standard = Base::new(Layout::Signed);

    // Class 23: signing-certificate-v2 cert hash mismatch.
    let mut bad_ess = CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone());
    bad_ess.signing_certificate_v2_hash_override = Some(vec![0xFF; 32]);
    let mut pdf = standard.build();
    sign_last(&mut pdf.bytes, |covered| build_cms(&bad_ess, covered));
    let report = inspect_bytes("class-23-ess-mismatch", &pdf.bytes, None);
    let sig = only(&report);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::Invalid
    );
    assert!(codes(&sig.findings).contains(&"CMS_SIGNING_CERTIFICATE_MISMATCH"));

    // Class 24b: content-type attribute present but wrong OID (ID_SIGNED_DATA instead of ID_DATA).
    let mut wrong_ct = CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone());
    wrong_ct.content_type_oid = Some(ID_SIGNED_DATA);
    let mut pdf = standard.build();
    sign_last(&mut pdf.bytes, |covered| build_cms(&wrong_ct, covered));
    let report = inspect_bytes("class-24b-wrong-ct", &pdf.bytes, None);
    let sig = only(&report);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::Invalid
    );
    assert!(codes(&sig.findings).contains(&"CMS_CONTENT_TYPE_ATTRIBUTE_INVALID"));

    // Class 25: non-canonical SignedAttributes DER order.
    let mut pdf = standard.build();
    let spec = CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone());
    sign_last(&mut pdf.bytes, |covered| {
        let valid_cms = build_cms(&spec, covered);
        break_signed_attrs_canonical_order(&valid_cms)
    });
    let report = inspect_bytes("class-25-non-canonical-der", &pdf.bytes, None);
    let sig = only(&report);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::Malformed
    );
    assert!(codes(&sig.findings).contains(&"CMS_SIGNED_ATTRIBUTES_NOT_DER"));

    // Class 26: signature replay — valid CMS of doc A injected into distinct doc B.
    let mut doc_a = standard.build();
    let mut replayed_cms = Vec::new();
    sign_last(&mut doc_a.bytes, |covered| {
        let cms = build_cms(&spec, covered);
        replayed_cms = cms.clone();
        cms
    });
    let mut doc_b = standard.build();
    let color_pos = find(&doc_b.bytes, b"0 0 1 rg").unwrap();
    doc_b.bytes[color_pos] = b'1';
    sign_last(&mut doc_b.bytes, |_| replayed_cms.clone());
    let report = inspect_bytes("class-26-replay", &doc_b.bytes, None);
    let sig = only(&report);
    assert_eq!(sig.byte_range_status, ByteRangeStatus::Valid);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::Invalid
    );
    assert!(codes(&sig.findings).contains(&"SIGNATURE_DIGEST_MISMATCH"));
}

/// §15 class 28 (MD5 disallowed) + adbe.pkcs7.sha1 + unknown SubFilter.
#[test]
fn disallowed_md5_and_unsupported_subfilters_are_not_verified() {
    use signature_support::*;
    let s = signers();
    let standard = Base::new(Layout::Signed);

    // Class 28: MD5 digest algorithm.
    let mut md5 = CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone());
    md5.hash = Hash::Md5;
    let mut pdf = standard.build();
    sign_last(&mut pdf.bytes, |covered| build_cms(&md5, covered));
    let report = inspect_bytes("class-28-md5", &pdf.bytes, None);
    let sig = only(&report);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::UnsupportedAlgorithm
    );
    assert_eq!(
        sig.algorithm_policy.digest_policy.policy_status,
        AlgorithmPolicyStatus::Disallowed
    );
    assert!(codes(&sig.findings).contains(&"SIGNATURE_ALGORITHM_FORBIDDEN"));

    // adbe.pkcs7.sha1 SubFilter.
    let mut sha1_sub = Base::new(Layout::Signed);
    sha1_sub.sub_filter = "adbe.pkcs7.sha1";
    let mut pdf = sha1_sub.build();
    sign_last(&mut pdf.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone()),
            covered,
        )
    });
    let report = inspect_bytes("subfilter-sha1", &pdf.bytes, None);
    let sig = only(&report);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::UnsupportedAlgorithm
    );
    assert!(codes(&sig.findings).contains(&"SIGNATURE_ALGORITHM_FORBIDDEN"));

    // Unknown SubFilter.
    let mut custom = Base::new(Layout::Signed);
    custom.sub_filter = "Vendor.Custom.detached";
    let mut pdf = custom.build();
    sign_last(&mut pdf.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone()),
            covered,
        )
    });
    let report = inspect_bytes("subfilter-unknown", &pdf.bytes, None);
    let sig = only(&report);
    assert_eq!(
        sig.cryptographic_integrity,
        CryptographicIntegrityStatus::UnsupportedAlgorithm
    );
    assert!(codes(&sig.findings).contains(&"SIGNATURE_SUBFILTER_UNSUPPORTED"));
}

/// §15 classes 40, 41, 42: DocMDP P=2 / P=3 and FieldMDP reported accurately, fail-closed on
/// later revisions (never guessing PermittedModificationsOnly in OPTION_2).
#[test]
fn docmdp_p2_p3_and_fieldmdp_are_reported_fail_closed() {
    use signature_support::*;
    let s = signers();

    // Classes 40 & 41: DocMDP P=2 + later revision adding a page.
    let mut p2 = Base::new(Layout::Signed);
    p2.signature_extra = " /Reference [<< /Type /SigRef /TransformMethod /DocMDP /TransformParams << /Type /TransformParams /P 2 /V /1.2 >> >>]".into();
    p2.catalog_extra = " /Perms << /DocMDP 5 0 R >>".into();
    let mut pdf = p2.build();
    sign_last(&mut pdf.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone()),
            covered,
        )
    });
    add_second_page_revision(&mut pdf);
    let report = inspect_bytes("class-40-41-docmdp-p2", &pdf.bytes, None);
    let sig = only(&report);
    assert_valid(sig, "RSA-PKCS1v15-2048", PadesLevel::PadesBB);
    assert_eq!(
        report.certification_permission,
        Some(CertificationPermission::FormFillAndSigningPermitted)
    );
    assert_eq!(
        sig.document_modification,
        ModificationScope::LaterRevisionUnclassified
    );
    assert!(!codes(&sig.findings).contains(&"DOCMDP_P1_LATER_REVISION"));
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );

    // Class 42: DocMDP P=3 + FieldMDP + later unsigned revision.
    let mut p3 = Base::new(Layout::Signed);
    p3.signature_extra = " /Reference [<< /Type /SigRef /TransformMethod /DocMDP /TransformParams << /Type /TransformParams /P 3 /V /1.2 >> >> << /Type /SigRef /TransformMethod /FieldMDP /TransformParams << /Type /TransformParams /Action /Include /Fields [(Note1)] /V /1.2 >> >>]".into();
    p3.catalog_extra = " /Perms << /DocMDP 5 0 R >>".into();
    let mut pdf = p3.build();
    sign_last(&mut pdf.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone()),
            covered,
        )
    });
    add_unsigned_revision(&mut pdf);
    let report = inspect_bytes("class-42-docmdp-p3", &pdf.bytes, None);
    let sig = only(&report);
    assert_valid(sig, "RSA-PKCS1v15-2048", PadesLevel::PadesBB);
    assert_eq!(
        report.certification_permission,
        Some(CertificationPermission::FormFillSigningAndAnnotations)
    );
    let docmdp = sig.docmdp.as_ref().unwrap();
    assert_eq!(
        docmdp.field_mdp,
        Some(FieldMdpReport {
            action: "Include".to_string(),
            field_count: 1,
        })
    );
    assert_eq!(
        sig.document_modification,
        ModificationScope::LaterRevisionUnclassified
    );
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::Indeterminate
    );
}

/// §15 classes 43 (signed linearized PDF) and 44 (signed /ObjStm + /Type /XRef PDF).
#[test]
fn signed_linearized_and_objstm_pdfs_verify() {
    use signature_support::*;
    let s = signers();
    let spec = CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone());

    // Class 43: signed linearized PDF.
    let linearized = build_linearized_unsigned_pdf();
    let signed_linearized = append_signed_revision_with_lopdf(&linearized, &spec, "Signature1");
    let report = inspect_bytes("class-43-signed-linearized", &signed_linearized, None);
    assert_option1(&report);
    assert_eq!(report.inspection_status, InspectionStatus::Complete);
    let sig = only(&report);
    assert_valid(sig, "RSA-PKCS1v15-2048", PadesLevel::PadesBB);
    assert_eq!(
        sig.document_modification,
        ModificationScope::NoLaterRevision
    );
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::NoModifications
    );

    // Class 44: signed PDF with /ObjStm and /Type /XRef stream.
    let objstm = build_objstm_xref_stream_pdf();
    let signed_objstm = append_signed_revision_with_lopdf(&objstm, &spec, "Signature1");
    let report = inspect_bytes("class-44-signed-objstm", &signed_objstm, None);
    assert_option1(&report);
    assert_eq!(report.inspection_status, InspectionStatus::Complete);
    let sig = only(&report);
    assert_valid(sig, "RSA-PKCS1v15-2048", PadesLevel::PadesBB);
    assert_eq!(
        sig.document_modification,
        ModificationScope::NoLaterRevision
    );
    assert_eq!(
        report.document_modification_status,
        DocumentModificationStatus::NoModifications
    );
}

/// §15 class 45: password-protected encrypted PDF with a valid PAdES B-B signature revision.
#[test]
fn encrypted_signed_pdf_verifies_only_with_credential() {
    use lopdf::{
        dictionary, Document, EncryptionState, EncryptionVersion, Object, Permissions, Stream,
    };
    use signature_support::*;

    let s = signers();
    let spec = CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone());
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let content_id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 0 0 1 rg 20 20 160 160 re f Q".to_vec(),
    ));
    let page_id = doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Contents" => content_id,
    });
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let sig_id = doc.add_object(dictionary! {
        "Type" => "Sig",
        "Filter" => "Adobe.PPKLite",
        "SubFilter" => "ETSI.CAdES.detached",
        "ByteRange" => Object::Array(vec![
            Object::Integer(0),
            Object::Integer(1_111_111_111),
            Object::Integer(2_222_222_222),
            Object::Integer(3_333_333_333),
        ]),
        "Contents" => Object::String(vec![0u8; CONTENTS_BYTES], lopdf::StringFormat::Hexadecimal),
    });
    let widget_id = doc.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Sig",
        "T" => Object::string_literal("EncryptedSig1"),
        "V" => sig_id,
        "Rect" => Object::Array(vec![0.into(), 0.into(), 0.into(), 0.into()]),
        "F" => 132,
        "P" => page_id,
    });
    doc.get_dictionary_mut(page_id)
        .unwrap()
        .set("Annots", Object::Array(vec![Object::Reference(widget_id)]));
    let acroform_id = doc.add_object(dictionary! {
        "Fields" => Object::Array(vec![Object::Reference(widget_id)]),
        "SigFlags" => 3,
    });
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "AcroForm" => acroform_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.trailer.set(
        "ID",
        Object::Array(vec![
            Object::string_literal("class-45-id-1234"),
            Object::string_literal("class-45-id-1234"),
        ]),
    );

    let state = EncryptionState::try_from(EncryptionVersion::V2 {
        document: &doc,
        owner_password: "sig-owner-password",
        user_password: "sig-user-password",
        key_length: 128,
        permissions: Permissions::all(),
    })
    .unwrap();
    doc.encrypt(&state).unwrap();
    // ISO 32000-1 §7.6.1: /Contents of a signature dictionary is never encrypted.
    // Restore the unencrypted hex placeholder before serializing & signing.
    doc.get_dictionary_mut(sig_id).unwrap().set(
        "Contents",
        Object::String(vec![0u8; CONTENTS_BYTES], lopdf::StringFormat::Hexadecimal),
    );
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();

    // Patch ByteRange and fill the unencrypted /Contents hex string with a real CMS over the
    // encrypted PDF bytes.
    let marker_bytes = b"[0 1111111111 2222222222 3333333333]";
    let marker_pos = find(&bytes, marker_bytes).expect("ByteRange marker");
    let needle = format!("<{}>", "00".repeat(CONTENTS_BYTES));
    let b = find(&bytes, needle.as_bytes()).expect("/Contents hex placeholder");
    let c = b + needle.len();
    let d = bytes.len() - c;
    let mut patched = format!("[0 {b} {c} {d}]").into_bytes();
    patched.pop();
    patched.resize(marker_bytes.len() - 1, b' ');
    patched.push(b']');
    bytes[marker_pos..marker_pos + marker_bytes.len()].copy_from_slice(&patched);

    let mut covered = bytes[..b].to_vec();
    covered.extend_from_slice(&bytes[c..]);
    let cms = build_cms(&spec, &covered);
    let hex: String = cms.iter().map(|byte| format!("{byte:02X}")).collect();
    bytes[b + 1..b + 1 + hex.len()].copy_from_slice(hex.as_bytes());

    // Without password: unreadable -> Indeterminate.
    let no_pw = inspect_bytes("class-45-no-pw", &bytes, None);
    assert_eq!(no_pw.inspection_status, InspectionStatus::Indeterminate);
    assert!(codes(&no_pw.global_findings).contains(&"SIGNATURE_DOCUMENT_UNREADABLE"));

    // Wrong password: unreadable -> Indeterminate.
    let wrong_pw = inspect_bytes("class-45-wrong-pw", &bytes, Some("wrong-password"));
    assert_eq!(wrong_pw.inspection_status, InspectionStatus::Indeterminate);
    assert!(codes(&wrong_pw.global_findings).contains(&"SIGNATURE_DOCUMENT_UNREADABLE"));

    // Correct password: full verification succeeds.
    let ok = inspect_bytes("class-45-with-pw", &bytes, Some("sig-user-password"));
    assert_option1(&ok);
    assert_eq!(ok.inspection_status, InspectionStatus::Complete);
    let sig = only(&ok);
    assert_valid(sig, "RSA-PKCS1v15-2048", PadesLevel::PadesBB);
    assert_eq!(sig.field_name.as_deref(), Some("EncryptedSig1"));
    assert_eq!(
        sig.document_modification,
        ModificationScope::NoLaterRevision
    );
    assert_eq!(
        ok.document_modification_status,
        DocumentModificationStatus::NoModifications
    );
}

/// §15 class 48: pre-allocated multi-signature empty fields template, then partial signing.
#[test]
fn multi_empty_signature_fields_and_partial_signing() {
    use signature_support::*;
    let s = signers();
    let mut pdf = Pdf::new();
    let widget = "/Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /P 3 0 R";
    pdf.revision(
        &[
            (
                1,
                "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] /SigFlags 3 >> >>"
                    .to_string(),
            ),
            (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
            (
                3,
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R 5 0 R] >>"
                    .to_string(),
            ),
            (4, format!("<< /FT /Sig /T (Slot1) {widget} >>")),
            (5, format!("<< /FT /Sig /T (Slot2) {widget} >>")),
        ],
        1,
    );
    let empty_report = inspect_bytes("class-48-empty-template", &pdf.bytes, None);
    assert_eq!(empty_report.total_signatures, 0);
    assert_eq!(empty_report.discovery.empty_signature_field_count, 2);

    // Fill Slot1 incrementally while leaving Slot2 empty.
    pdf.revision(
        &[
            (4, format!("<< /FT /Sig /T (Slot1) /V 6 0 R {widget} >>")),
            (
                6,
                signature_dictionary("Sig", "ETSI.CAdES.detached", "", 4, CONTENTS_BYTES),
            ),
        ],
        1,
    );
    sign_last(&mut pdf.bytes, |covered| {
        build_cms(
            &CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone()),
            covered,
        )
    });
    let partial = inspect_bytes("class-48-partial-signed", &pdf.bytes, None);
    assert_eq!(partial.total_signatures, 1);
    assert_eq!(partial.discovery.empty_signature_field_count, 1);
    assert_valid(only(&partial), "RSA-PKCS1v15-2048", PadesLevel::PadesBB);
}

/// §15 class 56: duplicate `/ByteRange` or `/Contents` keys in `/Sig` dictionary (both key orders
/// and PDF `#XX` name-escaped key variants) fail closed.
#[test]
fn duplicate_byte_range_or_contents_keys_are_rejected() {
    use signature_support::*;
    let s = signers();
    let spec = CmsSpec::new(s.rsa.clone(), s.rsa_certificate.clone());

    let content = "q 0 0 1 rg 20 20 160 160 re f Q";
    let real_sig = signature_dictionary("Sig", "ETSI.CAdES.detached", "", 4, CONTENTS_BYTES);
    let sig_decoy_before =
        real_sig.replacen("/ByteRange [", "/ByteRange [0 10 20 30] /ByteRange [", 1);
    let sig_decoy_after = real_sig.replacen(
        "/M (D:20260101000000Z)",
        "/M (D:20260101000000Z) /ByteRange [0 10 20 30]",
        1,
    );
    let sig_escaped_dup =
        real_sig.replacen("/ByteRange [", "/Byte#52ange [0 10 20 30] /ByteRange [", 1);
    let sig_dup_contents = real_sig.replacen(
        "/M (D:20260101000000Z)",
        "/M (D:20260101000000Z) /Contents <3000>",
        1,
    );

    let build_with_sig = |sig_body: String, sign_first_br: bool| -> Vec<u8> {
        let mut pdf = Pdf::new();
        let widget = "/Type /Annot /Subtype /Widget /Rect [0 0 0 0] /F 132 /P 3 0 R";
        pdf.revision(
            &[
                (
                    1,
                    "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /SigFlags 3 >> >>"
                        .to_string(),
                ),
                (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string()),
                (
                    3,
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 6 0 R /Annots [4 0 R] >>"
                        .to_string(),
                ),
                (4, format!("<< /FT /Sig /T (Signature1) /V 5 0 R {widget} >>")),
                (5, sig_body),
                (
                    6,
                    format!(
                        "<< /Length {} >>\nstream\n{content}\nendstream",
                        content.len()
                    ),
                ),
            ],
            1,
        );
        if sign_first_br {
            let range_at = find(&pdf.bytes, b"/ByteRange [").unwrap() + b"/ByteRange [".len();
            let contents_at = range_at
                + find(&pdf.bytes[range_at..], b"/Contents <").unwrap()
                + b"/Contents ".len();
            let contents_end = contents_at + find(&pdf.bytes[contents_at..], b">").unwrap() + 1;
            let len = pdf.bytes.len();
            let values = format!(
                "{:010} {:010} {:010} {:010}",
                0,
                contents_at,
                contents_end,
                len - contents_end
            );
            let end = range_at + find(&pdf.bytes[range_at..], b"]").unwrap();
            pdf.bytes[range_at..end].copy_from_slice(values.as_bytes());
            let mut covered = pdf.bytes[..contents_at].to_vec();
            covered.extend_from_slice(&pdf.bytes[contents_end..]);
            let cms = build_cms(&spec, &covered);
            let hex: String = cms.iter().map(|byte| format!("{byte:02X}")).collect();
            pdf.bytes[contents_at + 1..contents_at + 1 + hex.len()].copy_from_slice(hex.as_bytes());
        } else {
            sign_last(&mut pdf.bytes, |covered| build_cms(&spec, covered));
        }
        pdf.bytes
    };

    for (label, bytes) in [
        (
            "class-56-dup-br-before",
            build_with_sig(sig_decoy_before, false),
        ),
        (
            "class-56-dup-br-after",
            build_with_sig(sig_decoy_after, true),
        ),
        (
            "class-56-dup-br-hex-escaped",
            build_with_sig(sig_escaped_dup, false),
        ),
        (
            "class-56-dup-contents",
            build_with_sig(sig_dup_contents, true),
        ),
    ] {
        let report = inspect_bytes(label, &bytes, None);
        assert!(
            !report.signatures.is_empty(),
            "{label}: expected signature to be discovered"
        );
        assert!(
            report.signatures.iter().all(|sig| {
                sig.byte_range_status == ByteRangeStatus::Invalid
                    && sig.cryptographic_integrity != CryptographicIntegrityStatus::Valid
            }),
            "{label}: every discovered signature must fail closed: {report:#?}"
        );
        assert!(
            report
                .signatures
                .iter()
                .any(|sig| { codes(&sig.findings).contains(&"SIGNATURE_BYTE_RANGE_INVALID") }),
            "{label}: expected SIGNATURE_BYTE_RANGE_INVALID: {report:#?}"
        );
        assert_eq!(
            report.document_modification_status,
            DocumentModificationStatus::Indeterminate,
            "{label}"
        );
    }
}

/// External oracle cross-check (G6 §C / G7 §4): verifies committed G2 fixtures independently
/// with locally installed `openssl cms -verify` (set `OPENSSL` if not in PATH). Run explicitly
/// with `--ignored`; never counted as PASS when not run.
#[test]
#[ignore = "needs a locally installed OpenSSL binary; run explicitly with --ignored"]
fn openssl_cms_verify_cross_checks_g2_fixtures() {
    let openssl = std::env::var("OPENSSL").unwrap_or_else(|_| "openssl".into());
    let dir = tempfile::tempdir().unwrap();

    let extract = |path: &Path| -> (Vec<u8>, Vec<u8>) {
        let bytes = std::fs::read(path).unwrap();
        let range_at = signature_support::rfind(&bytes, b"/ByteRange [").unwrap() + 12;
        let range_end = range_at + signature_support::find(&bytes[range_at..], b"]").unwrap();
        let values: Vec<usize> = std::str::from_utf8(&bytes[range_at..range_end])
            .unwrap()
            .split_whitespace()
            .map(|v| v.parse().unwrap())
            .collect();
        let [a, b, c, d] = [values[0], values[1], values[2], values[3]];
        let mut covered = bytes[a..a + b].to_vec();
        covered.extend_from_slice(&bytes[c..c + d]);
        let hex = std::str::from_utf8(&bytes[b + 1..c - 1]).unwrap();
        let mut cms: Vec<u8> = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        assert_eq!(cms[0], 0x30);
        let der_len = if cms[1] < 0x80 {
            2 + usize::from(cms[1])
        } else {
            let count = usize::from(cms[1] & 0x7f);
            let mut len = 0usize;
            for i in 0..count {
                len = (len << 8) | usize::from(cms[2 + i]);
            }
            2 + count + len
        };
        cms.truncate(der_len);
        (covered, cms)
    };

    for (name, expect_valid) in [
        ("sig-09-rsa-pkcs1-sha256.pdf", true),
        ("sig-09b-adbe-pkcs7-no-signed-attributes.pdf", true),
        ("sig-10-rsa-pss-sha384.pdf", true),
        ("sig-11-ecdsa-p256-sha256.pdf", true),
        ("sig-12-ecdsa-p384-sha384.pdf", true),
        ("sig-19-modified-after-signing.pdf", false),
        ("sig-21-bad-signature-value.pdf", false),
        ("sig-wrong-key.pdf", false),
    ] {
        let (covered, cms) = extract(&fixture(name));
        let content_path = dir.path().join("content.bin");
        let sig_path = dir.path().join("sig.der");
        let out_path = dir.path().join("verified.bin");
        std::fs::write(&content_path, &covered).unwrap();
        std::fs::write(&sig_path, &cms).unwrap();
        let output = std::process::Command::new(&openssl)
            .args(["cms", "-verify", "-binary", "-inform", "DER", "-noverify"])
            .arg("-in")
            .arg(&sig_path)
            .arg("-content")
            .arg(&content_path)
            .arg("-out")
            .arg(&out_path)
            .output()
            .expect("openssl binary could not be started");
        let stderr = String::from_utf8_lossy(&output.stderr);
        if expect_valid {
            assert!(
                output.status.success() && stderr.contains("Verification successful"),
                "OpenSSL expected valid for {name}: {stderr}"
            );
        } else {
            assert!(
                !output.status.success(),
                "OpenSSL expected failure for {name}, got success"
            );
        }
    }
}
