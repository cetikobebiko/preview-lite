use std::collections::{HashMap, HashSet};
use std::time::Instant;

use lopdf::{Dictionary, Document, Object, ObjectId};

use super::{
    bounded_message, bounded_preview, check, direct_dictionary, evidence, name_value,
    object_id_string, resolve_object_chain, standard, AccessibilityAutomation, AccessibilityCheck,
    AccessibilityCheckResult, AccessibilityEvidence, AccessibilitySeverity, ParentTreeArrayItem,
    ParentTreeEntry, ParentTreeInspection, StructureAuditIndex, COOPERATIVE_DEADLINE,
    MAX_CONTENT_OPERATORS_PER_PAGE, MAX_CONTENT_PAGES, MAX_CONTENT_STREAMS_PER_PAGE,
    MAX_CONTENT_STREAM_BYTES_PER_PAGE, MAX_EVIDENCE_PER_CHECK, MAX_MARK_DEPTH, MAX_MCIDS_PER_PAGE,
    MAX_REFERENCE_HOPS, MAX_TOTAL_CONTENT_BYTES,
};

const MAX_INLINE_DICT_DEPTH: usize = 32;
const MAX_INLINE_DICT_KEYS: usize = 256;
const MAX_OPERANDS_BUFFER: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum XObjectKind {
    Image,
    Form,
    Other,
}

#[derive(Clone, Debug)]
enum McidPropValue {
    Integer(i64),
    Invalid,
}

#[derive(Clone, Debug)]
enum Operand {
    Name(Vec<u8>),
    InlineDict { mcid: Option<McidPropValue> },
    Other,
}

#[derive(Clone, Copy, Debug)]
struct MarkFrame {
    is_artifact: bool,
    mcid: Option<i64>,
}

#[derive(Default)]
struct PageContentScan {
    mcids: HashSet<i64>,
    unmarked_painting_ops: usize,
    first_unmarked_op: Option<String>,
    findings: Vec<AccessibilityEvidence>,
    uninspected_form_xobject: Option<String>,
    unreadable_stream: Option<String>,
    truncated: bool,
    truncation_warning: Option<String>,
}

pub(super) struct ContentAssociationAudit {
    pub(super) check: AccessibilityCheck,
    pub(super) truncated: bool,
    pub(super) incomplete: bool,
    pub(super) warnings: Vec<String>,
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\n' | b'\r' | b'\t' | b'\x0c' | 0)
}

fn is_delimiter(byte: u8) -> bool {
    matches!(
        byte,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn is_regular(byte: u8) -> bool {
    !is_whitespace(byte) && !is_delimiter(byte)
}

fn decode_name(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'#' && index + 2 < raw.len() {
            if let Ok(value) =
                u8::from_str_radix(&String::from_utf8_lossy(&raw[index + 1..index + 3]), 16)
            {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(raw[index]);
        index += 1;
    }
    out
}

fn is_pdf_number(word: &[u8]) -> bool {
    if word.is_empty() {
        return false;
    }
    let mut has_digit = false;
    let mut seen_dot = false;
    for (idx, &byte) in word.iter().enumerate() {
        if byte.is_ascii_digit() {
            has_digit = true;
        } else if byte == b'.' && !seen_dot {
            seen_dot = true;
        } else if matches!(byte, b'+' | b'-') && idx == 0 {
            continue;
        } else {
            return false;
        }
    }
    has_digit
}

fn parse_pdf_integer(word: &[u8]) -> Option<i64> {
    if word.is_empty() {
        return None;
    }
    let s = std::str::from_utf8(word).ok()?;
    s.parse::<i64>().ok()
}

fn skip_whitespace_and_comments(content: &[u8], index: &mut usize) {
    while *index < content.len() {
        let byte = content[*index];
        if is_whitespace(byte) {
            *index += 1;
        } else if byte == b'%' {
            while *index < content.len() && content[*index] != b'\n' && content[*index] != b'\r' {
                *index += 1;
            }
        } else {
            break;
        }
    }
}

fn skip_literal_string(content: &[u8], index: &mut usize) -> Result<(), &'static str> {
    let mut depth = 0usize;
    while *index < content.len() {
        match content[*index] {
            b'\\' => {
                *index += 1;
                if *index >= content.len() {
                    return Err("unterminated escape sequence in literal string");
                }
            }
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    *index += 1;
                    return Ok(());
                }
            }
            _ => {}
        }
        *index += 1;
    }
    Err("unterminated literal string in content stream")
}

fn skip_hex_string(content: &[u8], index: &mut usize) -> Result<(), &'static str> {
    *index += 1; // skip '<'
    while *index < content.len() && content[*index] != b'>' {
        *index += 1;
    }
    if *index >= content.len() {
        return Err("unterminated hex string in content stream");
    }
    *index += 1;
    Ok(())
}

fn read_name(content: &[u8], index: &mut usize) -> Vec<u8> {
    *index += 1; // skip '/'
    let start = *index;
    while *index < content.len() && is_regular(content[*index]) {
        *index += 1;
    }
    decode_name(&content[start..*index])
}

fn skip_array(content: &[u8], index: &mut usize, depth: usize) -> Result<(), &'static str> {
    if depth > MAX_INLINE_DICT_DEPTH {
        return Err("content stream array nesting exceeds limit");
    }
    *index += 1; // skip '['
    loop {
        skip_whitespace_and_comments(content, index);
        let Some(&byte) = content.get(*index) else {
            return Err("unterminated array in content stream");
        };
        match byte {
            b']' => {
                *index += 1;
                return Ok(());
            }
            b'(' => skip_literal_string(content, index)?,
            b'<' if content.get(*index + 1) == Some(&b'<') => {
                let _ = parse_inline_dict(content, index, depth + 1)?;
            }
            b'<' => skip_hex_string(content, index)?,
            b'[' => skip_array(content, index, depth + 1)?,
            b'/' => {
                let _ = read_name(content, index);
            }
            b')' | b'>' => return Err("unexpected closing delimiter in array"),
            b'{' | b'}' => *index += 1,
            _ => {
                while *index < content.len() && is_regular(content[*index]) {
                    *index += 1;
                }
            }
        }
    }
}

fn parse_inline_dict(
    content: &[u8],
    index: &mut usize,
    depth: usize,
) -> Result<Option<McidPropValue>, &'static str> {
    if depth > MAX_INLINE_DICT_DEPTH {
        return Err("inline dictionary nesting exceeds limit");
    }
    *index += 2; // skip "<<"
    let mut mcid: Option<McidPropValue> = None;
    let mut keys = 0usize;
    loop {
        skip_whitespace_and_comments(content, index);
        let Some(&byte) = content.get(*index) else {
            return Err("unterminated inline dictionary in content stream");
        };
        if byte == b'>' && content.get(*index + 1) == Some(&b'>') {
            *index += 2;
            return Ok(mcid);
        }
        if byte != b'/' {
            return Err("expected name key in inline dictionary");
        }
        keys += 1;
        if keys > MAX_INLINE_DICT_KEYS {
            return Err("inline dictionary key count exceeds limit");
        }
        let key = read_name(content, index);
        skip_whitespace_and_comments(content, index);
        let Some(&val_byte) = content.get(*index) else {
            return Err("missing value in inline dictionary");
        };
        let parsed_val: Option<McidPropValue> = match val_byte {
            b'(' => {
                skip_literal_string(content, index)?;
                Some(McidPropValue::Invalid)
            }
            b'<' if content.get(*index + 1) == Some(&b'<') => {
                let _ = parse_inline_dict(content, index, depth + 1)?;
                Some(McidPropValue::Invalid)
            }
            b'<' => {
                skip_hex_string(content, index)?;
                Some(McidPropValue::Invalid)
            }
            b'[' => {
                skip_array(content, index, depth + 1)?;
                Some(McidPropValue::Invalid)
            }
            b'/' => {
                let _ = read_name(content, index);
                Some(McidPropValue::Invalid)
            }
            b'>' if content.get(*index + 1) == Some(&b'>') => {
                return Err("missing value before end of inline dictionary");
            }
            b')' | b'>' | b']' => return Err("unexpected delimiter in inline dictionary"),
            _ => {
                let start = *index;
                while *index < content.len() && is_regular(content[*index]) {
                    *index += 1;
                }
                let word = &content[start..*index];
                if let Some(int_val) = parse_pdf_integer(word) {
                    Some(McidPropValue::Integer(int_val))
                } else {
                    Some(McidPropValue::Invalid)
                }
            }
        };
        if depth == 0 && key == b"MCID" {
            mcid = parsed_val;
        }
    }
}

fn inline_image_end(content: &[u8], from: usize) -> Result<usize, &'static str> {
    let mut index = from;
    loop {
        skip_whitespace_and_comments(content, &mut index);
        let Some(&byte) = content.get(index) else {
            return Err("inline image missing ID operator");
        };
        match byte {
            b'/' => {
                let _ = read_name(content, &mut index);
            }
            b'(' => skip_literal_string(content, &mut index)?,
            b'<' if content.get(index + 1) == Some(&b'<') => {
                let _ = parse_inline_dict(content, &mut index, 1)?;
            }
            b'<' => skip_hex_string(content, &mut index)?,
            b'[' => skip_array(content, &mut index, 1)?,
            _ if !is_regular(byte) => index += 1,
            _ => {
                let start = index;
                while index < content.len() && is_regular(content[index]) {
                    index += 1;
                }
                if &content[start..index] == b"ID" {
                    break;
                }
            }
        }
    }
    let data = index.saturating_add(1);
    let mut cursor = data;
    while cursor + 2 <= content.len() {
        if content[cursor] == b'E'
            && content[cursor + 1] == b'I'
            && cursor > data
            && is_whitespace(content[cursor - 1])
            && content
                .get(cursor + 2)
                .is_none_or(|&next| is_whitespace(next) || is_delimiter(next))
        {
            return Ok(cursor + 2);
        }
        cursor += 1;
    }
    Err("inline image missing EI operator")
}

/// Cycle-safe collection of page resource dictionaries (own + inherited `/Parent` chain).
fn page_resource_dicts(doc: &Document, page_id: ObjectId) -> Vec<&Dictionary> {
    let mut result = Vec::new();
    let mut visited = HashSet::new();
    let mut current_id = Some(page_id);
    for _ in 0..=MAX_REFERENCE_HOPS {
        let Some(id) = current_id else {
            break;
        };
        if !visited.insert(id) {
            break;
        }
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(res_obj) = dict.get(b"Resources") {
            if let Some(res_dict) = direct_dictionary(doc, res_obj) {
                result.push(res_dict);
            }
        }
        current_id = dict
            .get(b"Parent")
            .ok()
            .and_then(|parent| parent.as_reference().ok());
    }
    result
}

fn resource_entry<'a>(
    doc: &'a Document,
    resources: &[&'a Dictionary],
    category: &[u8],
    name: &[u8],
) -> Option<&'a Object> {
    for resource in resources {
        let Ok(cat_obj) = resource.get(category) else {
            continue;
        };
        let Some(cat_dict) = direct_dictionary(doc, cat_obj) else {
            continue;
        };
        if let Ok(entry) = cat_dict.get(name) {
            return resolve_object_chain(doc, entry);
        }
    }
    None
}

fn xobject_kind(doc: &Document, resources: &[&Dictionary], name: &[u8]) -> XObjectKind {
    let subtype = resource_entry(doc, resources, b"XObject", name)
        .and_then(|object| object.as_stream().ok())
        .and_then(|stream| stream.dict.get(b"Subtype").ok())
        .and_then(|subtype| subtype.as_name().ok());
    match subtype {
        Some(b"Image") => XObjectKind::Image,
        Some(b"Form") => XObjectKind::Form,
        _ => XObjectKind::Other,
    }
}

fn property_mcid(
    doc: &Document,
    resources: &[&Dictionary],
    prop_name: &[u8],
) -> Option<McidPropValue> {
    let dict = resource_entry(doc, resources, b"Properties", prop_name)
        .and_then(|object| object.as_dict().ok())?;
    let mcid_obj = dict.get(b"MCID").ok()?;
    let resolved = resolve_object_chain(doc, mcid_obj).unwrap_or(mcid_obj);
    match resolved.as_i64() {
        Ok(value) => Some(McidPropValue::Integer(value)),
        Err(_) => Some(McidPropValue::Invalid),
    }
}

fn push_evidence_bounded(list: &mut Vec<AccessibilityEvidence>, item: AccessibilityEvidence) {
    if list.len() < MAX_EVIDENCE_PER_CHECK {
        list.push(item);
    }
}

fn page_evidence(
    page_index: u32,
    field: &str,
    message: impl Into<String>,
    value_preview: Option<String>,
) -> AccessibilityEvidence {
    let mut item = evidence(bounded_message(message.into()));
    item.page_index = Some(page_index);
    item.field = Some(field.to_string());
    item.value_preview = value_preview.map(|v| bounded_preview(&v));
    item
}

fn read_page_content_bytes(
    doc: &Document,
    page: &Dictionary,
    page_index: u32,
    total_bytes_used: &mut usize,
) -> Result<Vec<u8>, (bool, String)> {
    let Ok(contents) = page.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let Some(resolved) = resolve_object_chain(doc, contents) else {
        return Err((
            false,
            format!(
                "Page {} /Contents reference could not be resolved",
                page_index + 1
            ),
        ));
    };
    let streams: Vec<&Object> = match resolved {
        Object::Stream(_) => vec![resolved],
        Object::Array(items) => {
            if items.len() > MAX_CONTENT_STREAMS_PER_PAGE {
                return Err((
                    true,
                    format!(
                        "Page {} /Contents stream count {} exceeds limit {}",
                        page_index + 1,
                        items.len(),
                        MAX_CONTENT_STREAMS_PER_PAGE
                    ),
                ));
            }
            items.iter().collect()
        }
        Object::Null => return Ok(Vec::new()),
        _ => {
            return Err((
                false,
                format!(
                    "Page {} /Contents has an unsupported object type",
                    page_index + 1
                ),
            ));
        }
    };

    let mut out = Vec::new();
    for item in streams {
        let Some(Object::Stream(stream)) = resolve_object_chain(doc, item) else {
            return Err((
                false,
                format!(
                    "Page {} /Contents contains a dangling or non-stream entry",
                    page_index + 1
                ),
            ));
        };
        let page_remaining = MAX_CONTENT_STREAM_BYTES_PER_PAGE.saturating_sub(out.len());
        let total_remaining = MAX_TOTAL_CONTENT_BYTES.saturating_sub(*total_bytes_used);
        let budget = page_remaining.min(total_remaining);
        let decoded = if stream.dict.has(b"Filter") {
            if stream.content.len() > MAX_CONTENT_STREAM_BYTES_PER_PAGE {
                return Err((
                    true,
                    format!(
                        "Page {} compressed content stream exceeds the audit size limit",
                        page_index + 1
                    ),
                ));
            }
            match stream.decompressed_content_with_limit(budget) {
                Ok(bytes) => bytes,
                Err(error) => {
                    let is_limit = matches!(
                        error,
                        lopdf::Error::Decompress(
                            lopdf::DecompressError::MemoryLimitExceeded { .. }
                        )
                    ) || error.to_string().to_ascii_lowercase().contains("limit");
                    return Err((
                        is_limit,
                        if is_limit {
                            format!(
                                "Page {} content stream exceeds the audit size limit",
                                page_index + 1
                            )
                        } else {
                            format!(
                                "Page {} content stream could not be decoded",
                                page_index + 1
                            )
                        },
                    ));
                }
            }
        } else if stream.content.len() > budget {
            return Err((
                true,
                format!(
                    "Page {} content stream exceeds the audit size limit",
                    page_index + 1
                ),
            ));
        } else {
            stream.content.clone()
        };
        if decoded.len() > budget {
            return Err((
                true,
                format!(
                    "Page {} content stream exceeds the audit size limit",
                    page_index + 1
                ),
            ));
        }
        if !out.is_empty() {
            if out.len() + 1 > MAX_CONTENT_STREAM_BYTES_PER_PAGE
                || *total_bytes_used + 1 > MAX_TOTAL_CONTENT_BYTES
            {
                return Err((
                    true,
                    format!(
                        "Page {} content stream exceeds the audit size limit",
                        page_index + 1
                    ),
                ));
            }
            out.push(b'\n');
            *total_bytes_used += 1;
        }
        out.extend_from_slice(&decoded);
        *total_bytes_used += decoded.len();
    }
    Ok(out)
}

fn scan_page_content(
    doc: &Document,
    page_id: ObjectId,
    page_index: u32,
    content: &[u8],
    started: Instant,
) -> PageContentScan {
    let mut scan = PageContentScan::default();
    if content.is_empty() {
        return scan;
    }
    let resources = page_resource_dicts(doc, page_id);
    let mut operands: Vec<Operand> = Vec::with_capacity(MAX_OPERANDS_BUFFER);
    let mut stack: Vec<MarkFrame> = Vec::new();
    let mut operators_seen = 0usize;
    let mut index = 0usize;

    let push_operand = |operands: &mut Vec<Operand>, op: Operand| {
        if operands.len() >= MAX_OPERANDS_BUFFER {
            operands.remove(0);
        }
        operands.push(op);
    };

    while index < content.len() {
        skip_whitespace_and_comments(content, &mut index);
        if index >= content.len() {
            break;
        }
        let byte = content[index];
        match byte {
            b'(' => {
                if let Err(err) = skip_literal_string(content, &mut index) {
                    scan.unreadable_stream = Some(format!("Page {}: {}", page_index + 1, err));
                    return scan;
                }
                push_operand(&mut operands, Operand::Other);
            }
            b'<' if content.get(index + 1) == Some(&b'<') => {
                match parse_inline_dict(content, &mut index, 0) {
                    Ok(mcid) => push_operand(&mut operands, Operand::InlineDict { mcid }),
                    Err(err) => {
                        scan.unreadable_stream = Some(format!("Page {}: {}", page_index + 1, err));
                        return scan;
                    }
                }
            }
            b'<' => {
                if let Err(err) = skip_hex_string(content, &mut index) {
                    scan.unreadable_stream = Some(format!("Page {}: {}", page_index + 1, err));
                    return scan;
                }
                push_operand(&mut operands, Operand::Other);
            }
            b'[' => {
                if let Err(err) = skip_array(content, &mut index, 0) {
                    scan.unreadable_stream = Some(format!("Page {}: {}", page_index + 1, err));
                    return scan;
                }
                push_operand(&mut operands, Operand::Other);
            }
            b'/' => {
                let name = read_name(content, &mut index);
                push_operand(&mut operands, Operand::Name(name));
            }
            b')' | b'>' | b']' => {
                scan.unreadable_stream = Some(format!(
                    "Page {}: unexpected delimiter in content stream",
                    page_index + 1
                ));
                return scan;
            }
            b'{' | b'}' => {
                index += 1;
                push_operand(&mut operands, Operand::Other);
            }
            _ => {
                let start = index;
                while index < content.len() && is_regular(content[index]) {
                    index += 1;
                }
                let word = &content[start..index];
                if is_pdf_number(word) || matches!(word, b"true" | b"false" | b"null") {
                    push_operand(&mut operands, Operand::Other);
                    continue;
                }

                operators_seen += 1;
                if operators_seen > MAX_CONTENT_OPERATORS_PER_PAGE {
                    scan.truncated = true;
                    scan.truncation_warning = Some(format!(
                        "Page {} content operator count exceeds limit {}",
                        page_index + 1,
                        MAX_CONTENT_OPERATORS_PER_PAGE
                    ));
                    return scan;
                }
                if operators_seen.is_multiple_of(4096) && started.elapsed() >= COOPERATIVE_DEADLINE
                {
                    scan.truncated = true;
                    scan.truncation_warning =
                        Some("Accessibility inspection cooperative deadline reached".to_string());
                    return scan;
                }

                if word == b"BI" {
                    match inline_image_end(content, index) {
                        Ok(end) => index = end,
                        Err(err) => {
                            scan.unreadable_stream =
                                Some(format!("Page {}: {}", page_index + 1, err));
                            return scan;
                        }
                    }
                    let in_artifact = stack.iter().any(|frame| frame.is_artifact);
                    let in_mcid = stack.iter().any(|frame| frame.mcid.is_some());
                    if !in_artifact && !in_mcid {
                        scan.unmarked_painting_ops += 1;
                        if scan.first_unmarked_op.is_none() {
                            scan.first_unmarked_op = Some("BI".to_string());
                        }
                    }
                    operands.clear();
                    continue;
                }

                match word {
                    b"BMC" => {
                        if stack.len() >= MAX_MARK_DEPTH {
                            scan.truncated = true;
                            scan.truncation_warning = Some(format!(
                                "Page {} marked-content nesting depth exceeds limit {}",
                                page_index + 1,
                                MAX_MARK_DEPTH
                            ));
                            return scan;
                        }
                        let is_artifact = matches!(
                            operands.last(),
                            Some(Operand::Name(tag)) if tag == b"Artifact"
                        );
                        stack.push(MarkFrame {
                            is_artifact,
                            mcid: None,
                        });
                    }
                    b"BDC" | b"DP" => {
                        let is_sequence = word == b"BDC";
                        if is_sequence && stack.len() >= MAX_MARK_DEPTH {
                            scan.truncated = true;
                            scan.truncation_warning = Some(format!(
                                "Page {} marked-content nesting depth exceeds limit {}",
                                page_index + 1,
                                MAX_MARK_DEPTH
                            ));
                            return scan;
                        }
                        let tag = operands.len().checked_sub(2).and_then(|pos| {
                            if let Operand::Name(name) = &operands[pos] {
                                Some(name.as_slice())
                            } else {
                                None
                            }
                        });
                        let is_artifact = tag == Some(b"Artifact");
                        let mcid_prop = match operands.last() {
                            Some(Operand::InlineDict { mcid }) => mcid.clone(),
                            Some(Operand::Name(prop_name)) => {
                                property_mcid(doc, &resources, prop_name)
                            }
                            _ => None,
                        };
                        let mut frame_mcid = None;
                        match mcid_prop {
                            Some(McidPropValue::Invalid) => {
                                push_evidence_bounded(
                                    &mut scan.findings,
                                    page_evidence(
                                        page_index,
                                        "MCID",
                                        format!(
                                            "Page {} contains a non-integer /MCID property in {}",
                                            page_index + 1,
                                            String::from_utf8_lossy(word)
                                        ),
                                        None,
                                    ),
                                );
                            }
                            Some(McidPropValue::Integer(mcid)) if mcid < 0 => {
                                push_evidence_bounded(
                                    &mut scan.findings,
                                    page_evidence(
                                        page_index,
                                        "MCID",
                                        format!(
                                            "Page {} contains negative /MCID {}",
                                            page_index + 1,
                                            mcid
                                        ),
                                        Some(mcid.to_string()),
                                    ),
                                );
                            }
                            Some(McidPropValue::Integer(mcid)) => {
                                if stack.iter().any(|frame| frame.is_artifact) {
                                    push_evidence_bounded(
                                        &mut scan.findings,
                                        page_evidence(
                                            page_index,
                                            "MCID",
                                            format!(
                                                "Page {} has MCID {} nested inside an /Artifact sequence",
                                                page_index + 1,
                                                mcid
                                            ),
                                            Some(mcid.to_string()),
                                        ),
                                    );
                                }
                                if stack.iter().any(|frame| frame.mcid.is_some()) {
                                    push_evidence_bounded(
                                        &mut scan.findings,
                                        page_evidence(
                                            page_index,
                                            "MCID",
                                            format!(
                                                "Page {} has nested MCID {} inside an active MCID sequence",
                                                page_index + 1,
                                                mcid
                                            ),
                                            Some(mcid.to_string()),
                                        ),
                                    );
                                }
                                if !scan.mcids.contains(&mcid)
                                    && scan.mcids.len() >= MAX_MCIDS_PER_PAGE
                                {
                                    scan.truncated = true;
                                    scan.truncation_warning = Some(format!(
                                        "Page {} MCID count exceeds limit {}",
                                        page_index + 1,
                                        MAX_MCIDS_PER_PAGE
                                    ));
                                    return scan;
                                }
                                if !scan.mcids.insert(mcid) {
                                    push_evidence_bounded(
                                        &mut scan.findings,
                                        page_evidence(
                                            page_index,
                                            "MCID",
                                            format!(
                                                "Page {} declares duplicate MCID {}",
                                                page_index + 1,
                                                mcid
                                            ),
                                            Some(mcid.to_string()),
                                        ),
                                    );
                                }
                                frame_mcid = Some(mcid);
                            }
                            None => {}
                        }
                        if is_sequence {
                            stack.push(MarkFrame {
                                is_artifact,
                                mcid: frame_mcid,
                            });
                        }
                    }
                    b"EMC" => {
                        if stack.pop().is_none() {
                            push_evidence_bounded(
                                &mut scan.findings,
                                page_evidence(
                                    page_index,
                                    "/Contents",
                                    format!(
                                        "Page {} contains an unmatched EMC operator",
                                        page_index + 1
                                    ),
                                    None,
                                ),
                            );
                        }
                    }
                    b"Tj" | b"TJ" | b"'" | b"\"" | b"S" | b"s" | b"f" | b"F" | b"f*" | b"B"
                    | b"B*" | b"b" | b"b*" | b"sh" => {
                        let in_artifact = stack.iter().any(|frame| frame.is_artifact);
                        let in_mcid = stack.iter().any(|frame| frame.mcid.is_some());
                        if !in_artifact && !in_mcid {
                            scan.unmarked_painting_ops += 1;
                            if scan.first_unmarked_op.is_none() {
                                scan.first_unmarked_op =
                                    Some(String::from_utf8_lossy(word).into_owned());
                            }
                        }
                    }
                    b"Do" => {
                        let in_artifact = stack.iter().any(|frame| frame.is_artifact);
                        let in_mcid = stack.iter().any(|frame| frame.mcid.is_some());
                        if !in_artifact && !in_mcid {
                            let xobj_name = match operands.last() {
                                Some(Operand::Name(name)) => Some(name.as_slice()),
                                _ => None,
                            };
                            match xobj_name.map(|name| (name, xobject_kind(doc, &resources, name)))
                            {
                                Some((name, XObjectKind::Image)) => {
                                    scan.unmarked_painting_ops += 1;
                                    if scan.first_unmarked_op.is_none() {
                                        scan.first_unmarked_op = Some(format!(
                                            "Do /{}",
                                            bounded_preview(&String::from_utf8_lossy(name))
                                        ));
                                    }
                                }
                                Some((name, XObjectKind::Form))
                                    if scan.uninspected_form_xobject.is_none() =>
                                {
                                    scan.uninspected_form_xobject =
                                        Some(bounded_preview(&String::from_utf8_lossy(name)));
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
                operands.clear();
            }
        }
    }

    if !stack.is_empty() {
        push_evidence_bounded(
            &mut scan.findings,
            page_evidence(
                page_index,
                "/Contents",
                format!(
                    "Page {} has {} unclosed BMC/BDC marked-content sequence(s)",
                    page_index + 1,
                    stack.len()
                ),
                None,
            ),
        );
    }

    scan
}

pub(super) fn audit_content_associations(
    doc: &Document,
    has_structure_tree: bool,
    structure_truncated: bool,
    structure_index: &StructureAuditIndex,
    parent_tree: &ParentTreeInspection,
    started: Instant,
) -> ContentAssociationAudit {
    let notes = vec![
        "Checks page-level BDC/BMC..EMC MCID sequences against StructTreeRoot and ParentTree; nested Form XObject inner streams and MCR /Stm references remain outside bounded page-stream coverage".to_string(),
        "Logical reading order and decorative artifact appropriateness require human review".to_string(),
    ];
    let refs = vec![
        standard("ISO 32000-1 / ISO 32000-2", "14.6, 14.7.4"),
        standard("ISO 14289-1:2014", "7.1"),
    ];

    let pages = doc.get_pages();
    if !has_structure_tree || pages.is_empty() {
        return ContentAssociationAudit {
            check: check(
                "structure.content-association",
                "Marked-content associations",
                "structure",
                AccessibilityCheckResult::NotApplicable,
                AccessibilitySeverity::Major,
                AccessibilityAutomation::Machine,
                Vec::new(),
                refs,
                notes,
            ),
            truncated: false,
            incomplete: false,
            warnings: Vec::new(),
        };
    }

    let mut findings: Vec<AccessibilityEvidence> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut truncated = structure_truncated || parent_tree.truncated;
    let mut incomplete = truncated;
    let mut total_bytes_used = 0usize;

    // Report MCR /Stm (external content streams) as incomplete rather than false-positive fail.
    if let Some((path, obj_id)) = structure_index.mcr_with_stm.first() {
        incomplete = true;
        let mut item = evidence(bounded_message(format!(
            "MCR references external stream (/Stm) ({} occurrence(s)); non-page content streams are outside bounded MCID coverage",
            structure_index.mcr_with_stm.len()
        )));
        item.structure_path = Some(bounded_preview(path));
        item.object_id = obj_id.map(object_id_string);
        item.field = Some("/Stm".to_string());
        push_evidence_bounded(&mut findings, item);
    }

    // Report MCID/MCR in StructTreeRoot with no resolvable /Pg.
    for (path, obj_id, mcid) in &structure_index.mcids_without_page {
        let mut item = evidence(bounded_message(format!(
            "Structure tree references MCID {} without a resolvable /Pg page reference",
            mcid
        )));
        item.structure_path = Some(bounded_preview(path));
        item.object_id = obj_id.map(object_id_string);
        item.field = Some("MCID".to_string());
        item.value_preview = Some(mcid.to_string());
        push_evidence_bounded(&mut findings, item);
    }

    // Check for duplicate StructTreeRoot ownership of the same (page_id, mcid) and non-page /Pg.
    let valid_page_ids: HashSet<ObjectId> = pages.values().copied().collect();
    let page_id_to_index: HashMap<ObjectId, u32> = pages
        .iter()
        .filter_map(|(&number, &id)| number.checked_sub(1).map(|idx| (id, idx)))
        .collect();
    for (&pg_id, mcid_map) in &structure_index.mcids_by_page {
        if !valid_page_ids.contains(&pg_id) {
            let mut item = evidence(bounded_message(format!(
                "StructTreeRoot references MCIDs on non-page or unknown object {}",
                object_id_string(pg_id)
            )));
            item.object_id = Some(object_id_string(pg_id));
            item.field = Some("/Pg".to_string());
            push_evidence_bounded(&mut findings, item);
            continue;
        }
        let page_index = page_id_to_index.get(&pg_id).copied();
        let mut sorted_mcids: Vec<i64> = mcid_map.keys().copied().collect();
        sorted_mcids.sort_unstable();
        for mcid in sorted_mcids {
            let owners = &mcid_map[&mcid];
            if owners.len() > 1 {
                let mut item = evidence(bounded_message(format!(
                    "MCID {} on page {} is referenced by {} structure elements",
                    mcid,
                    page_index.map_or(0, |i| i + 1),
                    owners.len()
                )));
                item.page_index = page_index;
                item.structure_path = Some(bounded_preview(&owners[0].owner_path));
                item.object_id = owners[0].owner_elem_id.map(object_id_string);
                item.field = Some("MCID".to_string());
                item.value_preview = Some(mcid.to_string());
                push_evidence_bounded(&mut findings, item);
            }
        }
    }

    if pages.len() > MAX_CONTENT_PAGES {
        truncated = true;
        incomplete = true;
        warnings.push(format!(
            "Page count {} exceeds the {} content-stream audit limit",
            pages.len(),
            MAX_CONTENT_PAGES
        ));
    }

    for (&page_number, &page_id) in pages.iter().take(MAX_CONTENT_PAGES) {
        if started.elapsed() >= COOPERATIVE_DEADLINE {
            truncated = true;
            incomplete = true;
            let warning = "Accessibility inspection cooperative deadline reached".to_string();
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
            break;
        }
        let Some(page_index) = page_number.checked_sub(1) else {
            continue;
        };
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };

        let content_bytes =
            match read_page_content_bytes(doc, page_dict, page_index, &mut total_bytes_used) {
                Ok(bytes) => bytes,
                Err((is_limit, message)) => {
                    incomplete = true;
                    if is_limit {
                        truncated = true;
                    }
                    if !warnings.contains(&message) {
                        warnings.push(message.clone());
                    }
                    push_evidence_bounded(
                        &mut findings,
                        page_evidence(page_index, "/Contents", message, None),
                    );
                    if is_limit {
                        break;
                    }
                    continue;
                }
            };

        let scan = scan_page_content(doc, page_id, page_index, &content_bytes, started);
        for item in scan.findings {
            push_evidence_bounded(&mut findings, item);
        }
        if let Some(err) = scan.unreadable_stream {
            incomplete = true;
            if !warnings.contains(&err) {
                warnings.push(err.clone());
            }
            push_evidence_bounded(
                &mut findings,
                page_evidence(page_index, "/Contents", err, None),
            );
            continue;
        }
        if scan.truncated {
            truncated = true;
            incomplete = true;
            if let Some(warn) = scan.truncation_warning {
                if !warnings.contains(&warn) {
                    warnings.push(warn.clone());
                }
                push_evidence_bounded(
                    &mut findings,
                    page_evidence(page_index, "/Contents", warn, None),
                );
            }
            break;
        }

        if let Some(form_name) = scan.uninspected_form_xobject {
            incomplete = true;
            push_evidence_bounded(
                &mut findings,
                page_evidence(
                    page_index,
                    "/Contents",
                    format!(
                        "Page {} invokes unmarked Form XObject /{}; Form XObject inner content streams are outside bounded page-stream MCID coverage",
                        page_number, form_name
                    ),
                    Some(form_name),
                ),
            );
        }

        if scan.unmarked_painting_ops > 0 {
            push_evidence_bounded(
                &mut findings,
                page_evidence(
                    page_index,
                    "/Contents",
                    format!(
                        "Page {} has {} painting operator(s) outside any MCID or /Artifact sequence",
                        page_number, scan.unmarked_painting_ops
                    ),
                    scan.first_unmarked_op,
                ),
            );
        }

        let struct_page_mcids = structure_index.mcids_by_page.get(&page_id);

        // 1. Orphan content MCIDs (in page content stream, missing in StructTreeRoot).
        let mut content_mcids_sorted: Vec<i64> = scan.mcids.iter().copied().collect();
        content_mcids_sorted.sort_unstable();
        for &mcid in &content_mcids_sorted {
            let referenced = struct_page_mcids.is_some_and(|map| map.contains_key(&mcid));
            if !referenced {
                push_evidence_bounded(
                    &mut findings,
                    page_evidence(
                        page_index,
                        "MCID",
                        format!(
                            "Page {} content stream MCID {} is not referenced in StructTreeRoot",
                            page_number, mcid
                        ),
                        Some(mcid.to_string()),
                    ),
                );
            }
        }

        // 2. Missing content MCIDs (in StructTreeRoot, missing in page content stream).
        if let Some(struct_map) = struct_page_mcids {
            let mut struct_mcids_sorted: Vec<i64> = struct_map.keys().copied().collect();
            struct_mcids_sorted.sort_unstable();
            for mcid in struct_mcids_sorted {
                if !scan.mcids.contains(&mcid) {
                    let owner = &struct_map[&mcid][0];
                    let mut item = page_evidence(
                        page_index,
                        "MCID",
                        format!(
                            "StructTreeRoot references MCID {} on page {}, which is not present in the page content stream",
                            mcid, page_number
                        ),
                        Some(mcid.to_string()),
                    );
                    item.structure_path = Some(bounded_preview(&owner.owner_path));
                    item.object_id = owner.owner_elem_id.map(object_id_string);
                    push_evidence_bounded(&mut findings, item);
                }
            }
        }

        // 3. ParentTree /Nums <-> page /StructParents <-> content MCIDs <-> StructElem consistency.
        let page_has_mcids =
            !scan.mcids.is_empty() || struct_page_mcids.is_some_and(|map| !map.is_empty());
        if page_has_mcids && !parent_tree.truncated {
            match page_dict
                .get(b"StructParents")
                .ok()
                .and_then(|obj| resolve_object_chain(doc, obj))
                .and_then(|obj| obj.as_i64().ok())
            {
                Some(key) if key >= 0 => match parent_tree.entries.get(&key) {
                    Some(ParentTreeEntry::Array(items)) => {
                        for &mcid in &content_mcids_sorted {
                            let Some(slot_index) = usize::try_from(mcid).ok() else {
                                continue;
                            };
                            match items.get(slot_index) {
                                Some(ParentTreeArrayItem::StructElem(pt_elem_id)) => {
                                    if let Some(owners) =
                                        struct_page_mcids.and_then(|map| map.get(&mcid))
                                    {
                                        let matches_owner = owners
                                            .iter()
                                            .any(|owner| owner.owner_elem_id == Some(*pt_elem_id));
                                        if !matches_owner {
                                            let mut item = page_evidence(
                                                page_index,
                                                "/StructParents",
                                                format!(
                                                    "Page {} ParentTree[{}][{}] points to {}, which does not match the owning StructElem in StructTreeRoot",
                                                    page_number,
                                                    key,
                                                    mcid,
                                                    object_id_string(*pt_elem_id)
                                                ),
                                                Some(mcid.to_string()),
                                            );
                                            item.object_id = Some(object_id_string(*pt_elem_id));
                                            push_evidence_bounded(&mut findings, item);
                                        }
                                    }
                                }
                                Some(ParentTreeArrayItem::Null) | None => {
                                    push_evidence_bounded(
                                        &mut findings,
                                        page_evidence(
                                            page_index,
                                            "/StructParents",
                                            format!(
                                                "Page {} MCID {} has no StructElem entry in ParentTree[{}]",
                                                page_number, mcid, key
                                            ),
                                            Some(mcid.to_string()),
                                        ),
                                    );
                                }
                                Some(ParentTreeArrayItem::Invalid) => {
                                    push_evidence_bounded(
                                        &mut findings,
                                        page_evidence(
                                            page_index,
                                            "/StructParents",
                                            format!(
                                                "Page {} ParentTree[{}][{}] is dangling or malformed",
                                                page_number, key, mcid
                                            ),
                                            Some(mcid.to_string()),
                                        ),
                                    );
                                }
                            }
                        }
                        // Check for non-null ParentTree slots whose MCID does not appear in content.
                        for (idx, item) in items.iter().enumerate() {
                            if let ParentTreeArrayItem::StructElem(pt_elem_id) = item {
                                if let Ok(mcid) = i64::try_from(idx) {
                                    if !scan.mcids.contains(&mcid) {
                                        let mut ev = page_evidence(
                                            page_index,
                                            "/StructParents",
                                            format!(
                                                "Page {} ParentTree[{}][{}] references {} for MCID {} not present in the page content stream",
                                                page_number,
                                                key,
                                                idx,
                                                object_id_string(*pt_elem_id),
                                                mcid
                                            ),
                                            Some(mcid.to_string()),
                                        );
                                        ev.object_id = Some(object_id_string(*pt_elem_id));
                                        push_evidence_bounded(&mut findings, ev);
                                    }
                                }
                            }
                        }
                    }
                    Some(_) => {
                        push_evidence_bounded(
                            &mut findings,
                            page_evidence(
                                page_index,
                                "/StructParents",
                                format!(
                                    "Page {} /StructParents key {} does not resolve to a ParentTree array",
                                    page_number, key
                                ),
                                Some(key.to_string()),
                            ),
                        );
                    }
                    None => {
                        push_evidence_bounded(
                            &mut findings,
                            page_evidence(
                                page_index,
                                "/StructParents",
                                format!(
                                    "Page {} /StructParents key {} is missing from ParentTree",
                                    page_number, key
                                ),
                                Some(key.to_string()),
                            ),
                        );
                    }
                },
                _ => {
                    push_evidence_bounded(
                        &mut findings,
                        page_evidence(
                            page_index,
                            "/StructParents",
                            format!(
                                "Page {} contains marked-content MCIDs but is missing a valid /StructParents key",
                                page_number
                            ),
                            None,
                        ),
                    );
                }
            }
        }
    }

    let result = if incomplete {
        AccessibilityCheckResult::Indeterminate
    } else if findings.is_empty() {
        AccessibilityCheckResult::Pass
    } else {
        AccessibilityCheckResult::Fail
    };

    ContentAssociationAudit {
        check: check(
            "structure.content-association",
            "Marked-content associations",
            "structure",
            result,
            AccessibilitySeverity::Major,
            AccessibilityAutomation::Machine,
            findings,
            refs,
            notes,
        ),
        truncated,
        incomplete,
        warnings,
    }
}

/// Inspects a page's Form XObjects referenced in `/Resources/XObject` for `/StructParents` keys
/// so `structure.parent-tree` can verify their ParentTree presence if declared.
pub(super) fn form_xobject_struct_parents(
    doc: &Document,
    page_id: ObjectId,
) -> Vec<(String, Result<i64, ()>)> {
    let mut result = Vec::new();
    let resources = page_resource_dicts(doc, page_id);
    let mut seen_names = HashSet::new();
    for res in resources {
        let Ok(xobjs_obj) = res.get(b"XObject") else {
            continue;
        };
        let Some(xobjs_dict) = direct_dictionary(doc, xobjs_obj) else {
            continue;
        };
        for (name, obj) in xobjs_dict.iter().take(256) {
            if !seen_names.insert(name.clone()) {
                continue;
            }
            let Some(Object::Stream(stream)) = resolve_object_chain(doc, obj) else {
                continue;
            };
            if name_value(stream.dict.get(b"Subtype").ok()).as_deref() != Some("Form") {
                continue;
            }
            if let Ok(sp) = stream.dict.get(b"StructParents") {
                let parsed = resolve_object_chain(doc, sp)
                    .and_then(|v| v.as_i64().ok())
                    .filter(|&k| k >= 0)
                    .ok_or(());
                result.push((bounded_preview(&String::from_utf8_lossy(name)), parsed));
            }
        }
    }
    result
}
