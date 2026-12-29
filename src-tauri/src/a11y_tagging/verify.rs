//! Etiketlenmiş çıktının doğrulanması. Herhangi bir kural tutmazsa çıktı yayımlanmaz.
//!
//! PDFium ile: sayfa ve nesne sayıları ile türleri değişmedi; her nesnenin MCID'si plandaki
//! değer; işaretsiz nesne kalmadı; sayfanın yapı ağacındaki MCID'ler nesnelerinkilerle aynı;
//! her sayfanın render'ı piksel piksel aynı. lopdf ile: ParentTree her MCID'yi tam olarak onu
//! içeren öğeye bağlıyor ve `a11y` yapı incelemesi bulgu vermiyor.

use crate::document_io::DocumentIoFailure;
use crate::incremental_save::{RawDocument, RawPage};
use lopdf::{Document, Object, ObjectId};
use pdfium_render::prelude::*;
use std::collections::BTreeSet;
use std::os::raw::c_ulong;
use std::path::Path;

/// Render karşılaştırmasında bir sayfanın en uzun kenarı (piksel).
const MAX_RENDER_EDGE: f32 = 2000.0;

/// Bir sayfada beklenen.
pub(crate) struct ExpectedPage {
    /// Nesne başına MCID (`-1`: yok).
    pub(crate) mcids: Vec<i32>,
    /// Nesne başına: Artifact işareti taşımalı.
    pub(crate) artifact: Vec<bool>,
    pub(crate) mcid_count: usize,
}

fn invariant(detail: impl Into<String>) -> DocumentIoFailure {
    DocumentIoFailure::invariant(detail)
}

fn read_utf16(
    bindings: &dyn PdfiumLibraryBindings,
    read: impl Fn(*mut FPDF_WCHAR, c_ulong, *mut c_ulong) -> FPDF_BOOL,
) -> Option<String> {
    let mut length: c_ulong = 0;
    if !bindings.is_true(read(std::ptr::null_mut(), 0, &mut length)) || length < 2 {
        return None;
    }
    let mut buffer = vec![0 as FPDF_WCHAR; (length as usize).div_ceil(2)];
    if !bindings.is_true(read(buffer.as_mut_ptr(), length, &mut length)) {
        return None;
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    String::from_utf16(&buffer[..end]).ok()
}

fn has_artifact_mark(bindings: &dyn PdfiumLibraryBindings, object: FPDF_PAGEOBJECT) -> bool {
    (0..bindings.FPDFPageObj_CountMarks(object).max(0)).any(|index| {
        let mark = bindings.FPDFPageObj_GetMark(object, index as c_ulong);
        !mark.is_null()
            && read_utf16(bindings, |buffer, length, out| {
                bindings.FPDFPageObjMark_GetName(mark, buffer, length, out)
            })
            .as_deref()
                == Some("Artifact")
    })
}

/// Sayfa yapı ağacının (PDFium'un sayfa için kurduğu) MCID'leri.
fn tree_mcids(bindings: &dyn PdfiumLibraryBindings, page: FPDF_PAGE) -> BTreeSet<i32> {
    fn walk(
        bindings: &dyn PdfiumLibraryBindings,
        element: FPDF_STRUCTELEMENT,
        out: &mut BTreeSet<i32>,
        depth: usize,
    ) {
        if element.is_null() || depth > 64 {
            return;
        }
        for index in 0..bindings
            .FPDF_StructElement_GetMarkedContentIdCount(element)
            .max(0)
        {
            let mcid = bindings.FPDF_StructElement_GetMarkedContentIdAtIndex(element, index);
            if mcid >= 0 {
                out.insert(mcid);
            }
        }
        for index in 0..bindings.FPDF_StructElement_CountChildren(element).max(0) {
            walk(
                bindings,
                bindings.FPDF_StructElement_GetChildAtIndex(element, index),
                out,
                depth + 1,
            );
        }
    }
    let mut out = BTreeSet::new();
    let tree = bindings.FPDF_StructTree_GetForPage(page);
    if tree.is_null() {
        return out;
    }
    for index in 0..bindings.FPDF_StructTree_CountChildren(tree).max(0) {
        walk(
            bindings,
            bindings.FPDF_StructTree_GetChildAtIndex(tree, index),
            &mut out,
            0,
        );
    }
    bindings.FPDF_StructTree_Close(tree);
    out
}

fn verify_objects(
    pdfium: &Pdfium,
    source: &Path,
    temp: &Path,
    password: Option<&str>,
    expected: &[ExpectedPage],
) -> Result<(), DocumentIoFailure> {
    let bindings = pdfium.bindings();
    let path = |path: &Path| -> Result<String, DocumentIoFailure> {
        path.to_str()
            .map(str::to_string)
            .ok_or_else(|| invariant("PDF yolu UTF-8 değil"))
    };
    let before = RawDocument::open(bindings, &path(source)?, password)
        .ok_or_else(|| invariant("Kaynak PDF doğrulama için açılamadı"))?;
    let after = RawDocument::open(bindings, &path(temp)?, password)
        .ok_or_else(|| invariant("Etiketlenen PDF PDFium ile açılamadı"))?;
    if before.page_count()? != after.page_count()?
        || usize::from(after.page_count()?) != expected.len()
    {
        return Err(invariant("Etiketleme sayfa sayısını değiştirdi"));
    }
    for (index, expected) in expected.iter().enumerate() {
        let number = index + 1;
        let old = RawPage::load(&before, index as u32)?;
        let new = RawPage::load(&after, index as u32)?;
        let count = bindings.FPDFPage_CountObjects(new.handle);
        if count != bindings.FPDFPage_CountObjects(old.handle)
            || count.max(0) as usize != expected.mcids.len()
        {
            return Err(invariant(format!("Sayfa {number}: nesne sayısı değişti")));
        }
        let mut unmarked = 0usize;
        let mut object_mcids = BTreeSet::new();
        for object_index in 0..count {
            let old_object = bindings.FPDFPage_GetObject(old.handle, object_index);
            let object = bindings.FPDFPage_GetObject(new.handle, object_index);
            if bindings.FPDFPageObj_GetType(old_object) != bindings.FPDFPageObj_GetType(object) {
                return Err(invariant(format!(
                    "Sayfa {number}: {}. nesnenin türü değişti",
                    object_index + 1
                )));
            }
            let slot = object_index as usize;
            let mcid = bindings.FPDFPageObj_GetMarkedContentID(object);
            if mcid != expected.mcids[slot] {
                return Err(invariant(format!(
                    "Sayfa {number}: {}. nesnenin MCID'si {mcid}, beklenen {}",
                    object_index + 1,
                    expected.mcids[slot]
                )));
            }
            if mcid >= 0 {
                object_mcids.insert(mcid);
            }
            if expected.artifact[slot] && !has_artifact_mark(bindings, object) {
                return Err(invariant(format!(
                    "Sayfa {number}: {}. nesne Artifact olarak işaretlenmedi",
                    object_index + 1
                )));
            }
            if bindings.FPDFPageObj_CountMarks(object) <= 0 {
                unmarked += 1;
            }
        }
        if unmarked > 0 {
            return Err(invariant(format!(
                "Sayfa {number}: {unmarked} görünür nesne işaretsiz kaldı"
            )));
        }
        if object_mcids.len() != expected.mcid_count {
            return Err(invariant(format!("Sayfa {number}: MCID'ler tekil değil")));
        }
        let tree = tree_mcids(bindings, new.handle);
        if tree != object_mcids {
            return Err(invariant(format!(
                "Sayfa {number}: yapı ağacının MCID'leri ({}) içerikteki MCID'lerle ({}) aynı değil",
                tree.len(),
                object_mcids.len()
            )));
        }
    }
    Ok(())
}

fn render(
    pdfium: &Pdfium,
    path: &Path,
    password: Option<&str>,
    index: u16,
) -> Result<Vec<u8>, DocumentIoFailure> {
    let document = pdfium
        .load_pdf_from_file(path, password)
        .map_err(|error| invariant(format!("Render için PDF açılamadı: {error}")))?;
    let page = document
        .pages()
        .get(index)
        .map_err(|error| invariant(format!("Render için sayfa açılamadı: {error}")))?;
    let edge = page.width().value.max(page.height().value).max(1.0);
    let config = PdfRenderConfig::new()
        .scale_page_by_factor((MAX_RENDER_EDGE / edge).min(1.0))
        .render_annotations(true)
        .render_form_data(true);
    let bitmap = page
        .render_with_config(&config)
        .map_err(|error| invariant(format!("Sayfa render edilemedi: {error}")))?;
    Ok(bitmap.as_raw_bytes())
}

/// Her sayfanın render'ı etiketlemeden önce ve sonra bayt bayt aynı.
fn verify_appearance(
    pdfium: &Pdfium,
    source: &Path,
    temp: &Path,
    password: Option<&str>,
    pages: usize,
) -> Result<(), DocumentIoFailure> {
    for index in 0..pages {
        let page = u16::try_from(index).map_err(|_| invariant("Sayfa sırası aralık dışında"))?;
        if render(pdfium, source, password, page)? != render(pdfium, temp, password, page)? {
            return Err(invariant(format!(
                "Sayfa {}: etiketleme görünümü değiştirdi; belge değiştirilmedi",
                index + 1
            )));
        }
    }
    Ok(())
}

fn number_tree_lookup(document: &Document, tree: &lopdf::Dictionary, key: i64) -> Option<Object> {
    let nums = tree.get(b"Nums").ok()?.as_array().ok()?;
    nums.chunks(2)
        .find(|pair| pair.first().and_then(|k| k.as_i64().ok()) == Some(key))
        .and_then(|pair| pair.get(1).cloned())
        .or_else(|| {
            let kids = tree.get(b"Kids").ok()?.as_array().ok()?;
            kids.iter()
                .filter_map(|kid| document.dereference(kid).ok()?.1.as_dict().ok())
                .find_map(|kid| number_tree_lookup(document, kid, key))
        })
}

/// ParentTree: her sayfa MCID'si, `K`'sında o MCID'yi ve `Pg`'sinde sayfayı taşıyan öğeye gider.
fn verify_parent_tree(
    temp: &Path,
    password: Option<&str>,
    expected: &[ExpectedPage],
) -> Result<(), DocumentIoFailure> {
    let bytes = std::fs::read(temp)
        .map_err(|error| invariant(format!("Çıktı lopdf doğrulaması için okunamadı: {error}")))?;
    let document = crate::lopdf_compat::load_mem_with_options_and_credential(
        &bytes,
        lopdf::LoadOptions::default(),
        password,
    )
    .map_err(|error| invariant(format!("Çıktı lopdf ile açılamadı: {error:?}")))?;
    let catalog = document
        .catalog()
        .map_err(|_| invariant("Çıktının kataloğu yok"))?;
    let root = catalog
        .get(b"StructTreeRoot")
        .and_then(|root| document.dereference(root))
        .and_then(|(_, root)| root.as_dict())
        .map_err(|_| invariant("Çıktıda StructTreeRoot yok"))?;
    let parent_tree = root
        .get(b"ParentTree")
        .and_then(|tree| document.dereference(tree))
        .and_then(|(_, tree)| tree.as_dict())
        .map_err(|_| invariant("Çıktıda ParentTree yok"))?;
    let pages: Vec<ObjectId> = document.get_pages().into_values().collect();
    for (index, (page_id, expected)) in pages.iter().zip(expected).enumerate() {
        let number = index + 1;
        let page = document
            .get_dictionary(*page_id)
            .map_err(|_| invariant("Sayfa sözlüğü yok"))?;
        let Ok(key) = page.get(b"StructParents").and_then(Object::as_i64) else {
            if expected.mcid_count == 0 {
                continue;
            }
            return Err(invariant(format!("Sayfa {number}: /StructParents yok")));
        };
        let entry = number_tree_lookup(&document, parent_tree, key)
            .ok_or_else(|| invariant(format!("Sayfa {number}: ParentTree girdisi yok")))?;
        let parents = document
            .dereference(&entry)
            .ok()
            .and_then(|(_, entry)| entry.as_array().ok())
            .ok_or_else(|| invariant(format!("Sayfa {number}: ParentTree girdisi dizi değil")))?;
        if parents.len() != expected.mcid_count {
            return Err(invariant(format!(
                "Sayfa {number}: ParentTree {} öğe, içerik {} MCID",
                parents.len(),
                expected.mcid_count
            )));
        }
        for (mcid, parent) in parents.iter().enumerate() {
            let element = document
                .dereference(parent)
                .ok()
                .and_then(|(_, element)| element.as_dict().ok())
                .ok_or_else(|| invariant(format!("Sayfa {number}: MCID {mcid} öğesi yok")))?;
            let on_page = element.get(b"Pg").and_then(Object::as_reference).ok() == Some(*page_id);
            let holds = element.get(b"K").ok().is_some_and(|kids| match kids {
                Object::Array(kids) => kids
                    .iter()
                    .any(|kid| kid.as_i64().ok() == Some(mcid as i64)),
                Object::Integer(value) => *value == mcid as i64,
                _ => false,
            });
            if !on_page || !holds {
                return Err(invariant(format!(
                    "Sayfa {number}: MCID {mcid} ParentTree'de onu içermeyen bir öğeye bağlı"
                )));
            }
        }
    }
    let inspection =
        crate::a11y::inspect_structure_tree_from_document(&document).map_err(invariant)?;
    if !inspection.findings.is_empty() || inspection.root.is_none() {
        return Err(invariant(format!(
            "Yapı incelemesi bulgu verdi: {}",
            inspection.findings.join("; ")
        )));
    }
    Ok(())
}

pub(crate) fn verify(
    pdfium: &Pdfium,
    source: &Path,
    temp: &Path,
    password: Option<&str>,
    expected: &[ExpectedPage],
) -> Result<(), DocumentIoFailure> {
    verify_objects(pdfium, source, temp, password, expected)?;
    verify_parent_tree(temp, password, expected)?;
    verify_appearance(pdfium, source, temp, password, expected.len())
}
