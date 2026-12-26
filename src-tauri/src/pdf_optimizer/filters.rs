//! Unified indirect `/Filter` & `/DecodeParms` resolution and strict stream decompression.
//!
//! Used uniformly by `walk.rs`, `images.rs`, `strips.rs`, and `cleanup.rs` so indirect
//! filters, indirect `DecodeParms` dictionaries/arrays/scalars, abbreviated filter names
//! (`/Fl`, `/LZW`, `/A85`, `/AHx`, `/RL`, `/DCT`, `/CCF`), and strict LZW/predictor decoding
//! behave identically across the optimizer.

use super::lzw::{self, ResolvedPredictor};
use lopdf::{Dictionary, Document, Object, Stream};

/// Maximum indirect reference chain depth followed while resolving stream metadata.
const MAX_REF_DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CanonicalFilter {
    FlateDecode,
    LzwDecode,
    Ascii85Decode,
    AsciiHexDecode,
    RunLengthDecode,
    DctDecode,
    CcittFaxDecode,
    Jbig2Decode,
    JpxDecode,
    Crypt,
}

impl CanonicalFilter {
    pub(crate) fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"FlateDecode" | b"Fl" => Some(Self::FlateDecode),
            b"LZWDecode" | b"LZW" => Some(Self::LzwDecode),
            b"ASCII85Decode" | b"A85" => Some(Self::Ascii85Decode),
            b"ASCIIHexDecode" | b"AHx" => Some(Self::AsciiHexDecode),
            b"RunLengthDecode" | b"RL" => Some(Self::RunLengthDecode),
            b"DCTDecode" | b"DCT" => Some(Self::DctDecode),
            b"CCITTFaxDecode" | b"CCF" => Some(Self::CcittFaxDecode),
            b"JBIG2Decode" => Some(Self::Jbig2Decode),
            b"JPXDecode" => Some(Self::JpxDecode),
            b"Crypt" => Some(Self::Crypt),
            _ => None,
        }
    }

    pub(crate) fn pdf_name(self) -> &'static [u8] {
        match self {
            Self::FlateDecode => b"FlateDecode",
            Self::LzwDecode => b"LZWDecode",
            Self::Ascii85Decode => b"ASCII85Decode",
            Self::AsciiHexDecode => b"ASCIIHexDecode",
            Self::RunLengthDecode => b"RunLengthDecode",
            Self::DctDecode => b"DCTDecode",
            Self::CcittFaxDecode => b"CCITTFaxDecode",
            Self::Jbig2Decode => b"JBIG2Decode",
            Self::JpxDecode => b"JPXDecode",
            Self::Crypt => b"Crypt",
        }
    }

    pub(crate) fn is_generic(self) -> bool {
        matches!(
            self,
            Self::FlateDecode
                | Self::LzwDecode
                | Self::Ascii85Decode
                | Self::AsciiHexDecode
                | Self::RunLengthDecode
        )
    }

    pub(crate) fn is_image_codec(self) -> bool {
        matches!(
            self,
            Self::DctDecode | Self::CcittFaxDecode | Self::Jbig2Decode | Self::JpxDecode
        )
    }
}

/// Resolves an indirect reference chain strictly: returns `None` on dangling references or
/// cycles exceeding `MAX_REF_DEPTH` (unlike `walk::resolve`, which maps missing objects to
/// `Object::Null`).
pub(crate) fn resolve_strict<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Object> {
    let mut current = object;
    for _ in 0..MAX_REF_DEPTH {
        match current {
            Object::Reference(id) => current = document.objects.get(id)?,
            _ => return Some(current),
        }
    }
    None
}

/// Materializes a single `DecodeParms` value with a strict recursion bound (`MAX_REF_DEPTH`)
/// so cyclic indirect dictionaries/arrays fail closed instead of overflowing the stack.
fn materialize_parms_value(document: &Document, value: &Object, depth: usize) -> Option<Object> {
    if depth >= MAX_REF_DEPTH {
        return None;
    }
    match value {
        Object::Reference(id) => {
            let resolved = resolve_strict(document, value)?;
            match resolved {
                Object::Stream(_) => Some(Object::Reference(*id)),
                Object::Dictionary(sub) => Some(Object::Dictionary(materialize_parms_dict(
                    document,
                    sub,
                    depth + 1,
                )?)),
                Object::Array(arr) => Some(Object::Array(materialize_parms_array(
                    document,
                    arr,
                    depth + 1,
                )?)),
                scalar => Some(scalar.clone()),
            }
        }
        Object::Dictionary(sub) => Some(Object::Dictionary(materialize_parms_dict(
            document,
            sub,
            depth + 1,
        )?)),
        Object::Array(arr) => Some(Object::Array(materialize_parms_array(
            document,
            arr,
            depth + 1,
        )?)),
        other => Some(other.clone()),
    }
}

fn materialize_parms_array(
    document: &Document,
    arr: &[Object],
    depth: usize,
) -> Option<Vec<Object>> {
    if depth >= MAX_REF_DEPTH {
        return None;
    }
    let mut items = Vec::with_capacity(arr.len());
    for item in arr {
        items.push(materialize_parms_value(document, item, depth + 1)?);
    }
    Some(items)
}

/// Materializes a `DecodeParms` dictionary by resolving indirect scalar entries inline while
/// verifying any referenced stream (such as `/JBIG2Globals`) exists in `document`.
/// Fails closed on cyclic or overly deep nested dictionaries/arrays.
fn materialize_parms_dict(
    document: &Document,
    dict: &Dictionary,
    depth: usize,
) -> Option<Dictionary> {
    if depth >= MAX_REF_DEPTH {
        return None;
    }
    let mut out = Dictionary::new();
    for (key, value) in dict.iter() {
        out.set(
            key.clone(),
            materialize_parms_value(document, value, depth + 1)?,
        );
    }
    Some(out)
}

/// Resolves `/Filter` and `/DecodeParms` (including indirect dicts, arrays, array elements,
/// and indirect scalar entries inside each parameter dictionary), normalizing abbreviated
/// filter names and enforcing ISO 32000-1 §7.4 pairing.
///
/// Returns `None` on external streams (`/F`), abbreviated `/DP`, unknown filters, dangling
/// references, or mismatched `/DecodeParms`.
pub(crate) fn resolve_filters_and_parms(
    document: &Document,
    dict: &Dictionary,
) -> Option<Vec<(CanonicalFilter, Option<Dictionary>)>> {
    if dict.has(b"F") || dict.has(b"DP") {
        return None;
    }

    let filters: Vec<CanonicalFilter> = match dict.get(b"Filter") {
        Err(_) => Vec::new(),
        Ok(obj) => match resolve_strict(document, obj)? {
            Object::Name(n) => vec![CanonicalFilter::from_name(n)?],
            Object::Array(values) => {
                let mut parsed = Vec::with_capacity(values.len());
                for item in values {
                    let Object::Name(n) = resolve_strict(document, item)? else {
                        return None;
                    };
                    parsed.push(CanonicalFilter::from_name(n)?);
                }
                parsed
            }
            _ => return None,
        },
    };

    let parms: Vec<Option<Dictionary>> = match dict.get(b"DecodeParms") {
        Err(_) => vec![None; filters.len()],
        Ok(obj) => match resolve_strict(document, obj)? {
            Object::Null => vec![None; filters.len()],
            Object::Dictionary(d) => {
                if filters.len() != 1 {
                    return None;
                }
                vec![Some(materialize_parms_dict(document, d, 0)?)]
            }
            Object::Array(values) => {
                if values.len() != filters.len() {
                    return None;
                }
                let mut resolved = Vec::with_capacity(values.len());
                for item in values {
                    match resolve_strict(document, item)? {
                        Object::Null => resolved.push(None),
                        Object::Dictionary(d) => {
                            resolved.push(Some(materialize_parms_dict(document, d, 0)?));
                        }
                        _ => return None,
                    }
                }
                resolved
            }
            _ => return None,
        },
    };

    Some(filters.into_iter().zip(parms).collect())
}

/// Resolves `/EarlyChange` from an already-materialized LZW `DecodeParms` dictionary:
/// absent → `true`, `0` → `false`, `1` → `true`, anything else → `None` (fail closed).
pub(crate) fn resolve_lzw_early_change(parms: Option<&Dictionary>) -> Option<bool> {
    let Some(dict) = parms else {
        return Some(true);
    };
    match dict.get(b"EarlyChange") {
        Err(_) => Some(true),
        Ok(Object::Integer(0)) => Some(false),
        Ok(Object::Integer(1)) => Some(true),
        Ok(_) => None,
    }
}

/// Applies resolved generic filter layers sequentially with strict LZW and predictor checks.
/// Fails closed if any layer is an image codec or `/Crypt`, or if any layer exceeds `limit`.
pub(crate) fn decompress_layers_strict(
    data: &[u8],
    layers: &[(CanonicalFilter, Option<Dictionary>)],
    limit: usize,
) -> Result<Vec<u8>, ()> {
    if layers.is_empty() {
        if data.len() > limit {
            return Err(());
        }
        return Ok(data.to_vec());
    }

    let mut current = data.to_vec();
    for (filter, parms) in layers {
        current = match filter {
            CanonicalFilter::LzwDecode => {
                let early_change = resolve_lzw_early_change(parms.as_ref()).ok_or(())?;
                let predictor = ResolvedPredictor::from_dict(parms.as_ref()).map_err(|_| ())?;
                let raw = lzw::decompress_pdf_lzw(&current, early_change, limit).map_err(|_| ())?;
                if predictor.predictor != 1 {
                    lzw::undo_predictor(&raw, &predictor, limit).map_err(|_| ())?
                } else {
                    raw
                }
            }
            CanonicalFilter::FlateDecode => {
                let predictor = ResolvedPredictor::from_dict(parms.as_ref()).map_err(|_| ())?;
                let mut dict = Dictionary::new();
                dict.set("Filter", Object::Name(b"FlateDecode".to_vec()));
                let tmp = Stream::new(dict, current);
                let raw = tmp.decompressed_content_with_limit(limit).map_err(|_| ())?;
                if predictor.predictor != 1 {
                    lzw::undo_predictor(&raw, &predictor, limit).map_err(|_| ())?
                } else {
                    raw
                }
            }
            CanonicalFilter::Ascii85Decode
            | CanonicalFilter::AsciiHexDecode
            | CanonicalFilter::RunLengthDecode => {
                let mut dict = Dictionary::new();
                dict.set("Filter", Object::Name(filter.pdf_name().to_vec()));
                if let Some(p) = parms {
                    dict.set("DecodeParms", Object::Dictionary(p.clone()));
                }
                let tmp = Stream::new(dict, current);
                tmp.decompressed_content_with_limit(limit).map_err(|_| ())?
            }
            CanonicalFilter::DctDecode
            | CanonicalFilter::CcittFaxDecode
            | CanonicalFilter::Jbig2Decode
            | CanonicalFilter::JpxDecode
            | CanonicalFilter::Crypt => return Err(()),
        };
        if current.len() > limit {
            return Err(());
        }
    }
    Ok(current)
}

/// Strictly decompresses `stream` using `document` to resolve indirect `/Filter` and
/// `/DecodeParms`, failing closed on any unknown filter, dangling reference, invalid LZW,
/// invalid predictor, or bomb exceeding `limit`.
pub(crate) fn decompress_stream_strict(
    document: &Document,
    stream: &Stream,
    limit: usize,
) -> Result<Vec<u8>, ()> {
    let layers = resolve_filters_and_parms(document, &stream.dict).ok_or(())?;
    decompress_layers_strict(&stream.content, &layers, limit)
}
