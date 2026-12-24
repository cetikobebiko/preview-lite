//! İzole worker'daki `lopdf::Document` üzerinden sayfa annotation'larını yapısal alanlarla
//! (`/NM`, `/IRT`, `/RT`, `/T`, `/M`, `/Subj`, `/Name`, `/LE`, `/C` / `/DA` rengi) zenginleştirir.
//!
//! PDFium kanonik okuma ve geometri otoritesidir; bu modül asla annotation eklemez veya silmez,
//! bozuk/döngülü `/IRT` zincirlerinde sonsuz döngüye girmez ve okunamayan nesnelerde zarif biçimde
//! mevcut değerleri korur.

use super::{AnnotationData, MAX_ANNOT_ID_CHARS, MAX_AUTHOR_CHARS};
use crate::forms::{
    decode_pdf_text, parse_da_string, pdf_color_array_to_rgb, resolve_obj, rgb_unit_to_hex,
    MAX_STRUCTURAL_DEPTH,
};
use lopdf::{Dictionary, Document, Object, ObjectId};
use std::collections::{HashMap, HashSet};

const MAX_METADATA_TEXT_CHARS: usize = 512;

fn obj_as_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Real(v) if v.is_finite() => Some(*v),
        Object::Integer(v) => Some(*v as f32),
        _ => None,
    }
}

fn color_array_from_dict(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<String> {
    let arr = resolve_obj(doc, dict.get(key).ok()?)?.as_array().ok()?;
    if arr.is_empty() {
        return None;
    }
    let mut values = Vec::with_capacity(arr.len());
    for entry in arr {
        let resolved = resolve_obj(doc, entry)?;
        values.push(obj_as_f32(resolved)?);
    }
    let rgb = pdf_color_array_to_rgb(&values)?;
    rgb_unit_to_hex(rgb)
}

fn read_dict_text(
    doc: &Document,
    dict: &Dictionary,
    key: &[u8],
    max_chars: usize,
) -> Option<String> {
    let bytes = resolve_obj(doc, dict.get(key).ok()?)?.as_str().ok()?;
    let decoded = decode_pdf_text(bytes);
    if decoded.is_empty() || decoded.chars().count() > max_chars {
        return None;
    }
    Some(decoded)
}

fn read_dict_name(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<String> {
    let bytes = resolve_obj(doc, dict.get(key).ok()?)?.as_name().ok()?;
    let text = std::str::from_utf8(bytes).ok()?;
    if text.is_empty() || text.chars().count() > MAX_METADATA_TEXT_CHARS {
        return None;
    }
    Some(text.to_string())
}

fn read_line_endings(doc: &Document, dict: &Dictionary) -> Option<[String; 2]> {
    let arr = resolve_obj(doc, dict.get(b"LE").ok()?)?.as_array().ok()?;
    if arr.len() != 2 {
        return None;
    }
    let first = resolve_obj(doc, &arr[0])?
        .as_name()
        .ok()
        .and_then(|b| std::str::from_utf8(b).ok())
        .filter(|s| !s.is_empty() && s.chars().count() <= 64)?
        .to_string();
    let second = resolve_obj(doc, &arr[1])?
        .as_name()
        .ok()
        .and_then(|b| std::str::from_utf8(b).ok())
        .filter(|s| !s.is_empty() && s.chars().count() <= 64)?
        .to_string();
    Some([first, second])
}

/// `start_id` (varsa) üzerinden `irt_id` yönünde `/IRT` zincirini izler; döngü veya aşırı
/// derinlik tespit edilirse `true` döndürür.
fn irt_chain_is_cyclic(doc: &Document, self_id: Option<ObjectId>, irt_id: ObjectId) -> bool {
    let mut visited = HashSet::new();
    if let Some(id) = self_id {
        visited.insert(id);
    }
    let mut current = irt_id;
    for _ in 0..MAX_STRUCTURAL_DEPTH {
        if !visited.insert(current) {
            return true;
        }
        let Ok(obj) = doc.get_object(current) else {
            return false;
        };
        let Ok(dict) = obj.as_dict() else {
            return false;
        };
        match dict.get(b"IRT") {
            Ok(Object::Reference(next_id)) => current = *next_id,
            _ => return false,
        }
    }
    true
}

/// PDFium'dan okunan `AnnotationData` listesini `lopdf::Document` üzerinden yapısal alanlarla
/// zenginleştirir.
pub(crate) fn enrich_page_annotations(
    doc: &Document,
    page_index: u32,
    annotations: &mut [AnnotationData],
) {
    if annotations.is_empty() {
        return;
    }
    let Some(page_num) = page_index.checked_add(1) else {
        return;
    };
    let Some(&page_id) = doc.get_pages().get(&page_num) else {
        return;
    };
    let Ok(page_dict) = doc.get_dictionary(page_id) else {
        return;
    };
    let Some(annots) = page_dict
        .get(b"Annots")
        .ok()
        .and_then(|obj| resolve_obj(doc, obj))
        .and_then(|obj| obj.as_array().ok())
    else {
        return;
    };

    // Sayfa /Annots dizisindeki her indirect annotation için ObjectId -> 0-tabanlı indeks haritası
    // ve /NM önbelleği.
    let mut obj_id_to_index: HashMap<ObjectId, usize> = HashMap::with_capacity(annots.len());
    let mut nm_by_index: Vec<Option<String>> = Vec::with_capacity(annots.len());
    for (idx, entry) in annots.iter().enumerate() {
        if let Ok(obj_id) = entry.as_reference() {
            obj_id_to_index.entry(obj_id).or_insert(idx);
        }
        let nm = resolve_obj(doc, entry)
            .and_then(|obj| obj.as_dict().ok())
            .and_then(|dict| read_dict_text(doc, dict, b"NM", MAX_ANNOT_ID_CHARS));
        nm_by_index.push(nm);
    }

    for (fallback_idx, item) in annotations.iter_mut().enumerate() {
        let idx = item.id.parse::<usize>().unwrap_or(fallback_idx);
        let Some(entry) = annots.get(idx) else {
            continue;
        };
        let self_id = entry.as_reference().ok();
        let Some(dict) = resolve_obj(doc, entry).and_then(|obj| obj.as_dict().ok()) else {
            continue;
        };

        if item.nm.is_none() {
            item.nm = nm_by_index.get(idx).and_then(|v| v.clone());
        }
        if item.author.is_none() {
            item.author = read_dict_text(doc, dict, b"T", MAX_AUTHOR_CHARS);
        }
        if item.modified_at.is_none() {
            item.modified_at = read_dict_text(doc, dict, b"M", MAX_METADATA_TEXT_CHARS);
        }
        if item.subject.is_none() {
            item.subject = read_dict_text(doc, dict, b"Subj", MAX_METADATA_TEXT_CHARS);
        }

        let subtype = read_dict_name(doc, dict, b"Subtype");
        if subtype.as_deref() == Some("Stamp") {
            item.stamp_name = read_dict_name(doc, dict, b"Name");
        }
        if let Some(le) = read_line_endings(doc, dict) {
            item.line_endings = Some(le);
        }

        // /IRT -> (parent_id, parent_nm, reply_type); döngülü /IRT zincirlerinde güvenli koparma.
        if let Ok(Object::Reference(irt_id)) = dict.get(b"IRT") {
            if !irt_chain_is_cyclic(doc, self_id, *irt_id) {
                if let Some(&parent_idx) = obj_id_to_index.get(irt_id) {
                    item.parent_id = Some(parent_idx.to_string());
                    item.parent_nm = nm_by_index.get(parent_idx).and_then(|v| v.clone());
                    item.reply_type =
                        Some(read_dict_name(doc, dict, b"RT").unwrap_or_else(|| "R".to_string()));
                }
            }
        }

        // Kesin #RRGGBB renk: /C varsa o; FreeText için /C yoksa /DA metin rengi; Text için /IC.
        if let Some(c_hex) = color_array_from_dict(doc, dict, b"C") {
            item.color = c_hex;
        } else if subtype.as_deref() == Some("FreeText") {
            if let Some(da) = read_dict_text(doc, dict, b"DA", MAX_METADATA_TEXT_CHARS) {
                if let Some(rgb) = parse_da_string(&da).text_color {
                    if let Some(hex) = rgb_unit_to_hex(rgb) {
                        item.color = hex;
                    }
                }
            }
        } else if subtype.as_deref() == Some("Text") {
            if let Some(ic_hex) = color_array_from_dict(doc, dict, b"IC") {
                item.color = ic_hex;
            }
        }
    }
}
