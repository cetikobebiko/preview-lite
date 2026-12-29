use bincode::Options;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{self, Read, Write};

pub const WORKER_PROTOCOL_VERSION: u16 = 11;
pub const MAX_WORKER_REQUEST_BYTES: usize = 64 * 1024;
pub const MAX_WORKER_RESPONSE_BYTES: usize =
    crate::pdf_engine::render_service::MAX_RENDER_BYTES + 64 * 1024;
pub const MAX_WORKER_PATH_CHARS: usize = 4096;
pub const MAX_WORKER_PASSWORD_CHARS: usize = 4096;
pub const MAX_WORKER_QUERY_CHARS: usize = 8192;
pub const MAX_WORKER_SEARCH_RESULTS: usize = 10_000;
pub const MAX_WORKER_SEARCH_CHUNK_PAGES: u32 = 4096;
pub const MAX_WORKER_SEARCH_CHUNK_BUDGET_MS: u32 = 10_000;
pub const MAX_WORKER_TEXT_ITEMS: usize = 250_000;

#[derive(Clone, PartialEq)]
pub struct WorkerCredential(zeroize::Zeroizing<String>);

impl WorkerCredential {
    pub fn new(value: String) -> Result<Self, WorkerFailure> {
        let value = zeroize::Zeroizing::new(value);
        if value.chars().count() > MAX_WORKER_PASSWORD_CHARS {
            return Err(WorkerFailure::new(
                WorkerFailureKind::InvalidInput,
                "PDF credential length exceeds the worker limit",
            ));
        }
        Ok(Self(value))
    }

    pub fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl Serialize for WorkerCredential {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.0.as_str())
    }
}

impl<'de> Deserialize<'de> for WorkerCredential {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer).map(|value| Self(zeroize::Zeroizing::new(value)))
    }
}

impl fmt::Debug for WorkerCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("WorkerCredential([REDACTED])")
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerCapability {
    OpenDocument,
    CloseDocument,
    CloseAllDocuments,
    GetPageCount,
    RenderPage,
    RenderThumbnail,
    GetPageTextLayout,
    SearchText,
    GetOutline,
    GetMetadata,
    GetPageAnnotations,
    GetStructureTree,
    AuditAccessibility,
    Ping,
    Shutdown,
    SearchTextPages,
    GetPageSizes,
    GetFormInfo,
    GetPageFormFields,
    GetPageTabOrder,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WorkerRequest {
    pub protocol_version: u16,
    pub request_id: u64,
    pub command: WorkerCommand,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum WorkerCommand {
    Hello,
    OpenDocument {
        path: String,
        credential: Option<WorkerCredential>,
    },
    CloseDocument {
        document_id: u64,
    },
    CloseAllDocuments,
    GetPageCount {
        document_id: u64,
    },
    RenderPage {
        document_id: u64,
        page_index: u32,
        target: WorkerRenderTarget,
        rotation: i32,
    },
    RenderThumbnail {
        document_id: u64,
        page_index: u32,
        target_width: u32,
    },
    GetPageTextLayout {
        document_id: u64,
        page_index: u32,
    },
    SearchText {
        document_id: u64,
        query: String,
        max_results: u32,
    },
    GetOutline {
        document_id: u64,
    },
    GetMetadata {
        document_id: u64,
    },
    GetPageAnnotations {
        document_id: u64,
        page_index: u32,
    },
    GetStructureTree {
        document_id: u64,
    },
    AuditAccessibility {
        document_id: u64,
    },
    Ping,
    Shutdown,
    /// Searches pages from `start_page` until `max_pages` pages were scanned
    /// or `time_budget_ms` elapsed (checked between pages, at least one page
    /// per command). Returned matches are numbered from `first_match_index`;
    /// at most `max_results` are returned but every match is counted.
    SearchTextPages {
        document_id: u64,
        query: String,
        start_page: u32,
        max_pages: u32,
        time_budget_ms: u32,
        max_results: u32,
        first_match_index: u64,
    },
    /// Display sizes of every page in PDF points, `/Rotate` already applied.
    GetPageSizes {
        document_id: u64,
    },
    /// AcroForm/XFA type and signature count of the document.
    GetFormInfo {
        document_id: u64,
    },
    /// Read-only form widgets of one page, in `/Annots` order.
    GetPageFormFields {
        document_id: u64,
        page_index: u32,
    },
    /// Read-only `/Tabs` order of one page.
    GetPageTabOrder {
        document_id: u64,
        page_index: u32,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum WorkerRenderTarget {
    Scale(f64),
    TargetWidth(u32),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkerResponse {
    pub protocol_version: u16,
    pub request_id: u64,
    pub result: Result<WorkerResult, WorkerFailure>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum WorkerResult {
    Hello {
        capabilities: Vec<WorkerCapability>,
        ready: bool,
        diagnostics: Vec<WorkerDiagnostic>,
    },
    DocumentOpened {
        document_id: u64,
        page_count: u32,
        protected: bool,
        security_handler_revision: i32,
        permissions_bits: u32,
    },
    DocumentClosed,
    AllDocumentsClosed,
    PageCount(u32),
    PageRendered {
        width: u32,
        height: u32,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    TextLayout(Vec<crate::TextLayoutData>),
    Search(crate::SearchResult),
    Outline(Vec<crate::OutlineNode>),
    Metadata(crate::PdfMetadata),
    PageAnnotations(Vec<crate::annotations::AnnotationData>),
    AccessibilityStructure(crate::a11y::AccessibilityStructureInspection),
    AccessibilityAudit(crate::a11y::AccessibilityAuditReport),
    Pong,
    ShutdownComplete,
    SearchChunk(WorkerSearchChunk),
    PageSizes(Vec<WorkerPageSize>),
    FormInfo(crate::forms::FormInfo),
    PageFormFields(Vec<crate::forms::FormWidgetData>),
    PageTabOrder(Option<crate::forms::PageTabOrder>),
}

/// Page size in PDF points as PDFium reports it (`FPDF_GetPageSizeByIndexF`):
/// the page's `/Rotate` is applied, so this is the unrotated-by-the-viewer
/// display size. Non-finite or non-positive sizes are reported as 0.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerPageSize {
    pub width_pt: f32,
    pub height_pt: f32,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkerSearchChunk {
    pub matches: Vec<crate::SearchMatch>,
    /// Every match found in the scanned pages, including ones not returned
    /// because `max_results` was reached.
    pub total_matches: usize,
    /// First page not scanned yet; `None` once the last page was scanned.
    pub next_page: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerDiagnostic {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerFailureKind {
    PasswordRequired,
    WrongPassword,
    UnsupportedSecurity,
    FileNotFound,
    InvalidPageIndex,
    InvalidRenderParameters,
    InvalidInput,
    MalformedPdf,
    PdfiumUnavailable,
    PdfiumLoadError,
    PdfiumRenderError,
    StructureTreeUnavailable,
    MessageTooLarge,
    ProtocolError,
    Internal,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WorkerFailure {
    pub kind: WorkerFailureKind,
    pub message: String,
}

impl WorkerFailure {
    pub fn new(kind: WorkerFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    TruncatedHeader,
    TruncatedPayload,
    MessageTooLarge { announced: usize, maximum: usize },
    LengthOverflow,
    Serialize(String),
    Deserialize(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "worker IPC I/O error: {error}"),
            Self::TruncatedHeader => formatter.write_str("worker IPC length header was truncated"),
            Self::TruncatedPayload => formatter.write_str("worker IPC payload was truncated"),
            Self::MessageTooLarge { announced, maximum } => write!(
                formatter,
                "worker IPC message is too large ({announced} bytes; maximum {maximum})"
            ),
            Self::LengthOverflow => formatter.write_str("worker IPC message length overflow"),
            Self::Serialize(message) => {
                write!(formatter, "worker IPC serialization failed: {message}")
            }
            Self::Deserialize(message) => {
                write!(formatter, "worker IPC deserialization failed: {message}")
            }
        }
    }
}

impl std::error::Error for FrameError {}

fn options(limit: usize) -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .reject_trailing_bytes()
        .with_limit(limit as u64)
}

fn serialize_bounded<T: Serialize>(value: &T, maximum: usize) -> Result<Vec<u8>, FrameError> {
    let payload = options(maximum)
        .serialize(value)
        .map_err(|error| FrameError::Serialize(error.to_string()))?;
    if payload.len() > maximum {
        return Err(FrameError::MessageTooLarge {
            announced: payload.len(),
            maximum,
        });
    }
    Ok(payload)
}

fn deserialize_bounded<'a, T: Deserialize<'a>>(
    payload: &'a [u8],
    maximum: usize,
) -> Result<T, FrameError> {
    if payload.len() > maximum {
        return Err(FrameError::MessageTooLarge {
            announced: payload.len(),
            maximum,
        });
    }
    options(maximum)
        .deserialize(payload)
        .map_err(|error| FrameError::Deserialize(error.to_string()))
}

fn encode_frame<T: Serialize>(value: &T, maximum: usize) -> Result<Vec<u8>, FrameError> {
    let payload = serialize_bounded(value, maximum)?;
    let length = u32::try_from(payload.len()).map_err(|_| FrameError::LengthOverflow)?;
    let mut frame = Vec::with_capacity(4usize.saturating_add(payload.len()));
    frame.extend_from_slice(&length.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

pub fn encode_request(request: &WorkerRequest) -> Result<Vec<u8>, FrameError> {
    encode_frame(request, MAX_WORKER_REQUEST_BYTES)
}

pub fn encode_response(response: &WorkerResponse) -> Result<Vec<u8>, FrameError> {
    encode_frame(response, MAX_WORKER_RESPONSE_BYTES)
}

pub fn decode_request(payload: &[u8]) -> Result<WorkerRequest, FrameError> {
    deserialize_bounded(payload, MAX_WORKER_REQUEST_BYTES)
}

pub fn decode_response(payload: &[u8]) -> Result<WorkerResponse, FrameError> {
    deserialize_bounded(payload, MAX_WORKER_RESPONSE_BYTES)
}

pub fn read_payload<R: Read>(reader: &mut R, maximum: usize) -> Result<Vec<u8>, FrameError> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::TruncatedHeader)
        }
        Err(error) => return Err(FrameError::Io(error)),
    }

    let announced_u32 = u32::from_le_bytes(header);
    let announced = usize::try_from(announced_u32).map_err(|_| FrameError::LengthOverflow)?;
    if announced > maximum {
        return Err(FrameError::MessageTooLarge { announced, maximum });
    }

    let mut payload = vec![0u8; announced];
    match reader.read_exact(&mut payload) {
        Ok(()) => Ok(payload),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            Err(FrameError::TruncatedPayload)
        }
        Err(error) => Err(FrameError::Io(error)),
    }
}

pub fn write_frame<W: Write>(writer: &mut W, frame: &[u8]) -> Result<(), FrameError> {
    writer.write_all(frame).map_err(FrameError::Io)?;
    writer.flush().map_err(FrameError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_debug_is_redacted() {
        let credential = WorkerCredential::new("fixture-password".to_string()).unwrap();
        let debug = format!("{credential:?}");
        assert!(!debug.contains("fixture-password"));
        assert!(debug.contains("REDACTED"));
    }

    #[test]
    fn request_round_trip_preserves_correlation_fields() {
        let request = WorkerRequest {
            protocol_version: WORKER_PROTOCOL_VERSION,
            request_id: 42,
            command: WorkerCommand::Ping,
        };
        let frame = encode_request(&request).unwrap();
        let decoded = decode_request(&frame[4..]).unwrap();
        assert_eq!(decoded, request);
    }

    #[test]
    fn interactive_read_requests_carry_only_worker_document_identity() {
        let commands = [
            WorkerCommand::GetOutline { document_id: 7 },
            WorkerCommand::GetMetadata { document_id: 7 },
            WorkerCommand::GetPageAnnotations {
                document_id: 7,
                page_index: 2,
            },
            WorkerCommand::GetStructureTree { document_id: 7 },
            WorkerCommand::AuditAccessibility { document_id: 7 },
            WorkerCommand::GetPageSizes { document_id: 7 },
        ];
        for (index, command) in commands.into_iter().enumerate() {
            let request = WorkerRequest {
                protocol_version: WORKER_PROTOCOL_VERSION,
                request_id: u64::try_from(index).unwrap(),
                command,
            };
            let frame = encode_request(&request).unwrap();
            assert_eq!(decode_request(&frame[4..]).unwrap(), request);
        }
    }

    #[test]
    fn trailing_request_data_is_rejected() {
        let request = WorkerRequest {
            protocol_version: WORKER_PROTOCOL_VERSION,
            request_id: 1,
            command: WorkerCommand::Ping,
        };
        let mut frame = encode_request(&request).unwrap();
        frame.push(0);
        assert!(decode_request(&frame[4..]).is_err());
    }

    #[test]
    fn oversized_announced_frame_is_rejected_before_allocation() {
        let announced = u32::try_from(MAX_WORKER_REQUEST_BYTES + 1).unwrap();
        let bytes = announced.to_le_bytes().to_vec();
        let error = read_payload(&mut bytes.as_slice(), MAX_WORKER_REQUEST_BYTES).unwrap_err();
        assert!(matches!(error, FrameError::MessageTooLarge { .. }));
    }

    #[test]
    fn truncated_header_and_payload_are_distinct() {
        assert!(matches!(
            read_payload(&mut [1u8, 2].as_slice(), MAX_WORKER_REQUEST_BYTES),
            Err(FrameError::TruncatedHeader)
        ));
        let mut bytes = 4u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&[1, 2]);
        assert!(matches!(
            read_payload(&mut bytes.as_slice(), MAX_WORKER_REQUEST_BYTES),
            Err(FrameError::TruncatedPayload)
        ));
    }

    #[test]
    fn oversized_credential_is_rejected() {
        let value = "x".repeat(MAX_WORKER_PASSWORD_CHARS + 1);
        let failure = WorkerCredential::new(value).unwrap_err();
        assert_eq!(failure.kind, WorkerFailureKind::InvalidInput);
    }

    #[test]
    fn oversized_request_payload_is_rejected_before_framing() {
        let request = WorkerRequest {
            protocol_version: WORKER_PROTOCOL_VERSION,
            request_id: 9,
            command: WorkerCommand::OpenDocument {
                path: "x".repeat(MAX_WORKER_REQUEST_BYTES),
                credential: None,
            },
        };
        assert!(matches!(
            encode_request(&request),
            Err(FrameError::Serialize(_)) | Err(FrameError::MessageTooLarge { .. })
        ));
    }

    #[test]
    fn malformed_bincode_is_rejected() {
        assert!(matches!(
            decode_request(&[0xff, 0x01, 0x02]),
            Err(FrameError::Deserialize(_))
        ));
    }

    #[test]
    fn zeroizing_worker_credential_preserves_bincode_wire_format_and_redacts_debug() {
        let credential = WorkerCredential::new("top-secret-password".to_string()).unwrap();
        assert_eq!(format!("{credential:?}"), "WorkerCredential([REDACTED])");
        let request = WorkerRequest {
            protocol_version: WORKER_PROTOCOL_VERSION,
            request_id: 42,
            command: WorkerCommand::OpenDocument {
                path: "doc.pdf".to_string(),
                credential: Some(credential.clone()),
            },
        };
        let frame = encode_request(&request).unwrap();
        let decoded = decode_request(&frame[4..]).unwrap();
        assert_eq!(decoded, request);
        match decoded.command {
            WorkerCommand::OpenDocument {
                credential: Some(roundtrip),
                ..
            } => assert_eq!(roundtrip.expose(), "top-secret-password"),
            other => panic!("unexpected command: {other:?}"),
        }
        // Verify bincode wire representation matches plain String exactly.
        let cred_bytes = serialize_bounded(&credential, MAX_WORKER_REQUEST_BYTES).unwrap();
        let plain_bytes =
            serialize_bounded(&"top-secret-password".to_string(), MAX_WORKER_REQUEST_BYTES)
                .unwrap();
        assert_eq!(cred_bytes, plain_bytes);
    }

    #[test]
    fn enriched_annotation_data_round_trips_through_bincode_v9() {
        const { assert!(WORKER_PROTOCOL_VERSION >= 9) };
        let response = WorkerResponse {
            protocol_version: WORKER_PROTOCOL_VERSION,
            request_id: 77,
            result: Ok(WorkerResult::PageAnnotations(vec![
                crate::annotations::AnnotationData {
                    id: "0".to_string(),
                    annot_type: "Stamp".to_string(),
                    color: "#1E7E34".to_string(),
                    normalized_rect: Some(crate::annotations::NormalizedPageRect {
                        x: 0.1,
                        y: 0.2,
                        width: 0.3,
                        height: 0.1,
                    }),
                    contents: Some("İğne Şişe".to_string()),
                    nm: Some("ag-1234".to_string()),
                    parent_id: None,
                    parent_nm: None,
                    reply_type: None,
                    author: Some("Alice".to_string()),
                    modified_at: Some("D:20261224120000Z00'00'".to_string()),
                    subject: Some("Stamp".to_string()),
                    stamp_name: Some("Approved".to_string()),
                    line_endings: None,
                },
                crate::annotations::AnnotationData {
                    id: "1".to_string(),
                    annot_type: "Line".to_string(),
                    color: "#CC0000".to_string(),
                    normalized_rect: None,
                    contents: None,
                    nm: Some("ag-5678".to_string()),
                    parent_id: Some("0".to_string()),
                    parent_nm: Some("ag-1234".to_string()),
                    reply_type: Some("R".to_string()),
                    author: None,
                    modified_at: None,
                    subject: None,
                    stamp_name: None,
                    line_endings: Some(["None".to_string(), "ClosedArrow".to_string()]),
                },
            ])),
        };
        let frame = encode_response(&response).unwrap();
        let decoded = decode_response(&frame[4..]).unwrap();
        match decoded.result.unwrap() {
            WorkerResult::PageAnnotations(items) => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].stamp_name.as_deref(), Some("Approved"));
                assert_eq!(items[0].nm.as_deref(), Some("ag-1234"));
                assert_eq!(items[1].parent_id.as_deref(), Some("0"));
                assert_eq!(items[1].parent_nm.as_deref(), Some("ag-1234"));
                assert_eq!(items[1].reply_type.as_deref(), Some("R"));
                assert_eq!(
                    items[1].line_endings,
                    Some(["None".to_string(), "ClosedArrow".to_string()])
                );
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn metadata_with_producer_round_trips_through_bincode_v10() {
        const { assert!(WORKER_PROTOCOL_VERSION >= 10) };
        let response = WorkerResponse {
            protocol_version: WORKER_PROTOCOL_VERSION,
            request_id: 78,
            result: Ok(WorkerResult::Metadata(crate::PdfMetadata {
                title: "Çeyrek Raporu".to_string(),
                author: "Şule Ağaoğlu".to_string(),
                subject: "Bütçe Özeti".to_string(),
                keywords: "bütçe, İzmir".to_string(),
                creator: "Antigravity Writer".to_string(),
                producer: "Antigravity PDF Engine".to_string(),
            })),
        };
        let frame = encode_response(&response).unwrap();
        let decoded = decode_response(&frame[4..]).unwrap();
        match decoded.result.unwrap() {
            WorkerResult::Metadata(meta) => {
                assert_eq!(meta.title, "Çeyrek Raporu");
                assert_eq!(meta.author, "Şule Ağaoğlu");
                assert_eq!(meta.subject, "Bütçe Özeti");
                assert_eq!(meta.keywords, "bütçe, İzmir");
                assert_eq!(meta.creator, "Antigravity Writer");
                assert_eq!(meta.producer, "Antigravity PDF Engine");
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn document_opened_security_fields_round_trip_through_bincode_v11() {
        assert_eq!(WORKER_PROTOCOL_VERSION, 11);
        for (protected, rev, bits) in [
            (
                false,
                crate::pdf_permissions::UNPROTECTED_SECURITY_REVISION,
                crate::pdf_permissions::ALL_PERMISSION_BITS,
            ),
            (
                true,
                6,
                crate::pdf_permissions::BIT_FILL_FORMS | crate::pdf_permissions::BIT_PRINT,
            ),
        ] {
            let response = WorkerResponse {
                protocol_version: WORKER_PROTOCOL_VERSION,
                request_id: 79,
                result: Ok(WorkerResult::DocumentOpened {
                    document_id: 3,
                    page_count: 12,
                    protected,
                    security_handler_revision: rev,
                    permissions_bits: bits,
                }),
            };
            let frame = encode_response(&response).unwrap();
            let decoded = decode_response(&frame[4..]).unwrap();
            match decoded.result.unwrap() {
                WorkerResult::DocumentOpened {
                    document_id,
                    page_count,
                    protected: decoded_protected,
                    security_handler_revision,
                    permissions_bits,
                } => {
                    assert_eq!(document_id, 3);
                    assert_eq!(page_count, 12);
                    assert_eq!(decoded_protected, protected);
                    assert_eq!(security_handler_revision, rev);
                    assert_eq!(permissions_bits, bits);
                }
                other => panic!("unexpected result: {other:?}"),
            }
        }
    }
}
