//! CAP-03: revision boundaries from the raw bytes.
//!
//! PDFium has no revision API (§3.1 note) and lopdf drops `/Prev` on load (lopdf 0.45/0.46
//! finding), so revisions are found by a streaming byte scan: every `startxref <n> %%EOF`
//! outside PDF streams and strings whose `<n>` points at an `xref` table or an `N G obj`
//! cross-reference stream dictionary with `/Type /XRef` ends a revision. The file is read in
//! bounded chunks; it is never loaded whole.

use std::io::{Read, Seek, SeekFrom};

const CHUNK: usize = 64 * 1024;
/// `startxref`, whitespace and a 20-digit offset fit easily.
const LOOKBACK: usize = 64;
/// Minimum lookahead kept before refilling so multi-byte tokens (`endstream`, `stream`, `%%EOF`, `<<`)
/// never straddle a chunk boundary.
const LOOKAHEAD: usize = 16;
/// Bounded header window inspected at a `startxref` target to confirm `xref` or `/Type /XRef`.
const XREF_HEADER_PROBE_BYTES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revisions {
    /// Offset after each revision's `%%EOF` and its end-of-line, ascending.
    pub ends: Vec<u64>,
    /// Offset just after each `%%EOF` (no end-of-line), same order as `ends`.
    pub marker_ends: Vec<u64>,
    /// `%%EOF` markers rejected because no valid `startxref` led to them.
    pub ignored_markers: u32,
    pub file_length: u64,
}

impl Revisions {
    /// The revision a ByteRange ending at `covered_end` covers. A signature may end before or
    /// after the end-of-line of `%%EOF`.
    pub fn index_ending_at(&self, covered_end: u64) -> Option<usize> {
        self.ends
            .iter()
            .zip(&self.marker_ends)
            .position(|(end, marker)| *end == covered_end || *marker == covered_end)
    }

    pub fn trailing_bytes(&self) -> u64 {
        self.file_length - self.ends.last().copied().unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionScanError {
    TooManyRevisions,
    Io,
}

pub fn scan_revisions<R: Read + Seek>(
    reader: &mut R,
    file_length: u64,
    max_revisions: usize,
) -> Result<Revisions, RevisionScanError> {
    let candidates = find_markers(reader, max_revisions)?;
    let mut revisions = Revisions {
        ends: Vec::new(),
        marker_ends: Vec::new(),
        ignored_markers: 0,
        file_length,
    };
    for (marker_end, startxref) in candidates {
        if !points_at_xref_section(reader, startxref, marker_end)? {
            revisions.ignored_markers = revisions.ignored_markers.saturating_add(1);
            continue;
        }
        let end = marker_end + end_of_line_length(reader, marker_end)?;
        revisions.marker_ends.push(marker_end);
        revisions.ends.push(end);
    }
    Ok(revisions)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    Normal,
    InComment,
    InString { depth: usize, escaped: bool },
    InHexString,
    InStream,
}

/// `(offset after %%EOF, startxref value)` of every syntactically valid trailer marker
/// outside PDF streams, literal strings, hex strings, and comments.
fn find_markers<R: Read + Seek>(
    reader: &mut R,
    max_revisions: usize,
) -> Result<Vec<(u64, u64)>, RevisionScanError> {
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|_| RevisionScanError::Io)?;
    let mut markers = Vec::new();
    let mut buf: Vec<u8> = Vec::with_capacity(CHUNK + LOOKBACK + LOOKAHEAD);
    let mut buf_offset: u64 = 0;
    let mut pos: usize = 0;
    let mut eof = false;
    let mut chunk = vec![0u8; CHUNK];
    let mut mode = ScanMode::Normal;

    loop {
        if !eof && buf.len().saturating_sub(pos) < LOOKAHEAD {
            let drop = pos.saturating_sub(LOOKBACK);
            if drop > 0 {
                buf.drain(..drop);
                pos -= drop;
                buf_offset += drop as u64;
            }
            while !eof && buf.len().saturating_sub(pos) < LOOKAHEAD {
                let read = reader.read(&mut chunk).map_err(|_| RevisionScanError::Io)?;
                if read == 0 {
                    eof = true;
                } else {
                    buf.extend_from_slice(&chunk[..read]);
                }
            }
        }
        if pos >= buf.len() {
            break;
        }

        let byte = buf[pos];
        let rem = &buf[pos..];
        match mode {
            ScanMode::InComment => {
                if byte == b'\n' || byte == b'\r' {
                    mode = ScanMode::Normal;
                }
                pos += 1;
            }
            ScanMode::InString { depth, escaped } => {
                if escaped {
                    mode = ScanMode::InString {
                        depth,
                        escaped: false,
                    };
                } else if byte == b'\\' {
                    mode = ScanMode::InString {
                        depth,
                        escaped: true,
                    };
                } else if byte == b'(' {
                    mode = ScanMode::InString {
                        depth: depth.saturating_add(1),
                        escaped: false,
                    };
                } else if byte == b')' {
                    let next_depth = depth - 1;
                    mode = if next_depth == 0 {
                        ScanMode::Normal
                    } else {
                        ScanMode::InString {
                            depth: next_depth,
                            escaped: false,
                        }
                    };
                }
                pos += 1;
            }
            ScanMode::InHexString => {
                if byte == b'>' {
                    mode = ScanMode::Normal;
                }
                pos += 1;
            }
            ScanMode::InStream => {
                if rem.starts_with(b"endstream")
                    && rem
                        .get(9)
                        .is_none_or(|next| is_whitespace(*next) || is_delimiter(*next))
                {
                    mode = ScanMode::Normal;
                    pos += 9;
                } else {
                    pos += 1;
                }
            }
            ScanMode::Normal => {
                if rem.starts_with(b"%%EOF") {
                    if let Some(startxref) = startxref_before(&buf[..pos]) {
                        markers.push((buf_offset + pos as u64 + 5, startxref));
                        if markers.len() > max_revisions {
                            return Err(RevisionScanError::TooManyRevisions);
                        }
                    }
                    pos += 5;
                } else if byte == b'%' {
                    mode = ScanMode::InComment;
                    pos += 1;
                } else if byte == b'(' {
                    mode = ScanMode::InString {
                        depth: 1,
                        escaped: false,
                    };
                    pos += 1;
                } else if rem.starts_with(b"<<") {
                    pos += 2;
                } else if byte == b'<' {
                    mode = ScanMode::InHexString;
                    pos += 1;
                } else if rem.starts_with(b"stream")
                    && (pos == 0 || is_whitespace(buf[pos - 1]) || buf[pos - 1] == b'>')
                    && rem
                        .get(6)
                        .is_some_and(|next| matches!(next, b'\r' | b'\n' | b' ' | b'\t'))
                {
                    mode = ScanMode::InStream;
                    pos += 6;
                } else {
                    pos += 1;
                }
            }
        }
    }
    Ok(markers)
}

/// The integer of a `startxref <ws> <digits> <ws>` that ends right before `%%EOF`.
fn startxref_before(before: &[u8]) -> Option<u64> {
    let mut end = before.len();
    while end > 0 && is_whitespace(before[end - 1]) {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && before[start - 1].is_ascii_digit() {
        start -= 1;
    }
    if start == end || end - start > 20 {
        return None;
    }
    let digits = std::str::from_utf8(&before[start..end]).ok()?;
    let offset = digits.parse::<u64>().ok()?;
    let mut keyword_end = start;
    let whitespace_end = keyword_end;
    while keyword_end > 0 && is_whitespace(before[keyword_end - 1]) {
        keyword_end -= 1;
    }
    if keyword_end == whitespace_end {
        return None;
    }
    before[..keyword_end]
        .ends_with(b"startxref")
        .then_some(offset)
}

fn points_at_xref_section<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    marker_end: u64,
) -> Result<bool, RevisionScanError> {
    if offset >= marker_end {
        return Ok(false);
    }
    let probe_len = usize::try_from((marker_end - offset).min(XREF_HEADER_PROBE_BYTES as u64))
        .unwrap_or(XREF_HEADER_PROBE_BYTES);
    let mut head = [0u8; XREF_HEADER_PROBE_BYTES];
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|_| RevisionScanError::Io)?;
    let read = read_up_to(reader, &mut head[..probe_len])?;
    let head = skip_ws_and_comments(&head[..read]);
    if head.starts_with(b"xref")
        && head
            .get(4)
            .is_some_and(|byte| is_whitespace(*byte) || *byte == b'%')
    {
        return Ok(true);
    }
    Ok(is_xref_stream_object(head))
}

fn skip_ws_and_comments(mut slice: &[u8]) -> &[u8] {
    while let Some(&first) = slice.first() {
        if is_whitespace(first) {
            slice = &slice[1..];
        } else if first == b'%' {
            if let Some(eol) = slice.iter().position(|&b| b == b'\r' || b == b'\n') {
                slice = &slice[eol + 1..];
            } else {
                return &[];
            }
        } else {
            break;
        }
    }
    slice
}

fn take_pdf_name(slice: &[u8]) -> (&[u8], &[u8]) {
    let end = slice
        .iter()
        .position(|&b| is_whitespace(b) || is_delimiter(b))
        .unwrap_or(slice.len());
    (&slice[..end], &slice[end..])
}

/// Confirms `N G obj << ... /Type /XRef ... >>` where `/Type /XRef` is a top-level entry of
/// the indirect object's dictionary (not inside a nested dictionary, string, or comment).
fn is_xref_stream_object(slice: &[u8]) -> bool {
    let mut i = 0;
    while i < slice.len() && slice[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    let ws1_start = i;
    while i < slice.len() && is_whitespace(slice[i]) {
        i += 1;
    }
    if i == ws1_start {
        return false;
    }
    let gen_start = i;
    while i < slice.len() && slice[i].is_ascii_digit() {
        i += 1;
    }
    if i == gen_start {
        return false;
    }
    let ws2_start = i;
    while i < slice.len() && is_whitespace(slice[i]) {
        i += 1;
    }
    if i == ws2_start {
        return false;
    }
    if !slice[i..].starts_with(b"obj") {
        return false;
    }
    i += 3;
    if slice
        .get(i)
        .is_some_and(|&b| !is_whitespace(b) && b != b'%' && b != b'<')
    {
        return false;
    }
    let rest = skip_ws_and_comments(&slice[i..]);
    if !rest.starts_with(b"<<") {
        return false;
    }
    let mut cursor = &rest[2..];
    let mut dict_depth = 1usize;

    while !cursor.is_empty() && dict_depth > 0 {
        cursor = skip_ws_and_comments(cursor);
        let Some(&byte) = cursor.first() else {
            break;
        };
        if cursor.starts_with(b"<<") {
            dict_depth = dict_depth.saturating_add(1);
            cursor = &cursor[2..];
        } else if cursor.starts_with(b">>") {
            dict_depth -= 1;
            cursor = &cursor[2..];
        } else if byte == b'(' {
            // Skip literal string with escapes and nested parens.
            cursor = &cursor[1..];
            let mut paren_depth = 1usize;
            while !cursor.is_empty() && paren_depth > 0 {
                match cursor[0] {
                    b'\\' => {
                        cursor = if cursor.len() >= 2 { &cursor[2..] } else { &[] };
                    }
                    b'(' => {
                        paren_depth = paren_depth.saturating_add(1);
                        cursor = &cursor[1..];
                    }
                    b')' => {
                        paren_depth -= 1;
                        cursor = &cursor[1..];
                    }
                    _ => cursor = &cursor[1..],
                }
            }
        } else if byte == b'<' {
            // Skip hex string.
            if let Some(close) = cursor[1..].iter().position(|&b| b == b'>') {
                cursor = &cursor[close + 2..];
            } else {
                return false;
            }
        } else if byte == b'/' {
            let (name, after_name) = take_pdf_name(&cursor[1..]);
            if dict_depth == 1 && name == b"Type" {
                let after_ws = skip_ws_and_comments(after_name);
                if let Some(after_slash) = after_ws.strip_prefix(b"/") {
                    let (value, _) = take_pdf_name(after_slash);
                    return value == b"XRef";
                }
                return false;
            }
            cursor = after_name;
        } else {
            cursor = &cursor[1..];
        }
    }
    false
}

fn end_of_line_length<R: Read + Seek>(
    reader: &mut R,
    marker_end: u64,
) -> Result<u64, RevisionScanError> {
    let mut next = [0u8; 2];
    reader
        .seek(SeekFrom::Start(marker_end))
        .map_err(|_| RevisionScanError::Io)?;
    let read = read_up_to(reader, &mut next)?;
    Ok(match &next[..read] {
        [b'\r', b'\n', ..] => 2,
        [b'\r' | b'\n', ..] => 1,
        _ => 0,
    })
}

fn read_up_to<R: Read>(reader: &mut R, buffer: &mut [u8]) -> Result<usize, RevisionScanError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(_) => return Err(RevisionScanError::Io),
        }
    }
    Ok(filled)
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n' | b'\x0c' | b'\0')
}

fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn revision(body: &str, offset_of_xref: usize) -> String {
        format!("{body}startxref\n{offset_of_xref}\n%%EOF\n")
    }

    fn scan(bytes: &[u8]) -> Revisions {
        scan_revisions(&mut Cursor::new(bytes), bytes.len() as u64, 10).unwrap()
    }

    #[test]
    fn finds_each_revision_end_with_its_end_of_line() {
        let first = revision("%PDF-1.7\nxref\n0 1\ntrailer\n<<>>\n", 9);
        let second_xref = first.len();
        let second = revision("xref\n0 1\ntrailer\n<<>>\n", second_xref);
        let file = format!("{first}{second}");
        let revisions = scan(file.as_bytes());
        assert_eq!(revisions.ends, vec![first.len() as u64, file.len() as u64]);
        assert_eq!(revisions.marker_ends[0], first.len() as u64 - 1);
        assert_eq!(revisions.index_ending_at(first.len() as u64 - 1), Some(0));
        assert_eq!(revisions.trailing_bytes(), 0);
    }

    #[test]
    fn counts_trailing_bytes_and_ignores_markers_without_a_valid_startxref() {
        let first = revision("%PDF-1.7\n1 0 obj\n<</Type/XRef>>\n", 9);
        let file = format!("{first}%%EOF\nstartxref\n999999\n%%EOF\ngarbage");
        let revisions = scan(file.as_bytes());
        assert_eq!(revisions.ends, vec![first.len() as u64]);
        assert_eq!(revisions.ignored_markers, 1);
        assert_eq!(
            revisions.trailing_bytes(),
            (file.len() - first.len()) as u64
        );
    }

    #[test]
    fn markers_split_across_chunks_are_found_once() {
        let padding = "%".repeat(CHUNK - 12);
        let body = format!("%PDF-1.7\nxref\n{padding}\n");
        let file = revision(&body, 9);
        let revisions = scan(file.as_bytes());
        assert_eq!(revisions.ends, vec![file.len() as u64]);
    }

    #[test]
    fn too_many_revisions_is_an_error() {
        let mut file = String::from("%PDF-1.7\nxref\n");
        for _ in 0..12 {
            file.push_str("startxref\n9\n%%EOF\n");
        }
        assert_eq!(
            scan_revisions(&mut Cursor::new(file.as_bytes()), file.len() as u64, 10),
            Err(RevisionScanError::TooManyRevisions)
        );
    }

    #[test]
    fn ignores_startxref_eof_inside_streams_and_strings() {
        let body = "%PDF-1.7\n\
            1 0 obj\n<</Length 32>>\nstream\nstartxref\n9\n%%EOF\nendstream\nendobj\n\
            2 0 obj\n(startxref\n9\n%%EOF\n)\nendobj\n\
            3 0 obj\n<7374617274787265660a390a2525454f46>\nendobj\n";
        let xref_offset = body.len();
        let file = revision(&format!("{body}xref\n0 4\ntrailer\n<<>>\n"), xref_offset);
        let revisions = scan(file.as_bytes());
        assert_eq!(revisions.ends, vec![file.len() as u64]);
        assert_eq!(revisions.ignored_markers, 0);
        assert_eq!(revisions.trailing_bytes(), 0);
    }

    #[test]
    fn rejects_non_xref_indirect_objects_as_startxref_targets() {
        // Offset 9 points at a non-XRef object (Catalog, plus a nested /Type /XRef decoy).
        let decoy = "%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Decoy << /Type /XRef >> >>\nendobj\n\
            startxref\n9\n%%EOF\n";
        let real_xref_offset = decoy.len();
        let file = format!(
            "{decoy}2 0 obj\n<< /Size 3 /W [1 2 0] /Type /XRef >>\nstream\nendstream\nendobj\nstartxref\n{real_xref_offset}\n%%EOF\n"
        );
        let revisions = scan(file.as_bytes());
        assert_eq!(revisions.ends, vec![file.len() as u64]);
        assert_eq!(revisions.ignored_markers, 1);
    }
}
