//! Okuma sırası düzenleme (Prompt 13B).
//!
//! Okuma: bir snapshot işinde yapı ağacı lopdf ile sınırlı ve döngüye dayanıklı biçimde yürünür;
//! her sayfa için içerik taşıyan öğeler derinlik öncelikli sırayla listelenir. Kutular PDFium'dan
//! gelir: aynı MCID'yi taşıyan sayfa nesnelerinin sınırları, annotation (`OBJR`) için `/Rect`,
//! görüntülenen sayfada normalize edilir (`PageDisplayTransform`).
//!
//! Yazım: yalnız bitişik kardeş öğelerin `/K` içindeki yerleri değiştirilir ve sayfaların `/Tabs`
//! değeri ayarlanır; tek bir artımlı güncelleme, tek bir geri alma adımı. MCID'ler, içerik akışları
//! ve ParentTree değişmez; bu, yayımlamadan önce doğrulanır (lopdf ve PDFium).

use crate::annotations::{NormalizedPageRect, PageDisplayTransform, RectData};
use crate::document_io::{
    atomic_write_pdf_with_credential, AtomicWriteReport, CommitState, DocumentIoError,
    DocumentIoFailure, DocumentIoStage,
};
use crate::document_structure::StructureWriter;
use crate::incremental_save::{RawDocument, RawPage};
use crate::pdf_permissions::{
    check_file_permission, read_raw_document_security, RequiredPermission,
};
use lopdf::{Dictionary, Document, Object, ObjectId};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

const OPERATION: &str = "set_reading_order";
const WHAT: &str = "okuma sırası düzenleme";
pub const READING_ORDER_SCHEMA_VERSION: &str = "reading-order-layout/1";
/// Okunacak en fazla sayfa.
pub const MAX_READING_ORDER_PAGES: usize = 2_000;
/// Yürünecek en fazla yapı düğümü (öğe ve içerik referansı).
const MAX_STRUCTURE_NODES: usize = 200_000;
const MAX_STRUCTURE_DEPTH: u32 = 128;
const MAX_ROLE_MAP_CHAIN: usize = 16;
/// Döndürülecek en fazla öğe (bütün sayfalar).
pub const MAX_READING_ORDER_ITEMS: usize = 20_000;
/// Bir öğe için en fazla kutu; fazlası tek bir kutuda birleşir.
const MAX_RECTS_PER_ITEM: usize = 32;
/// Bir istekte en fazla taşıma ve sekme sırası değişikliği.
pub const MAX_READING_ORDER_MOVES: usize = 1_000;
/// Kök (`StructTreeRoot`) ebeveyninin kimliği.
pub const ROOT_PARENT_ID: &str = "root";

const STANDARD_TYPES: &[&str] = &[
    "Document",
    "DocumentFragment",
    "Part",
    "Art",
    "Sect",
    "Div",
    "BlockQuote",
    "Caption",
    "TOC",
    "TOCI",
    "Index",
    "NonStruct",
    "Private",
    "Aside",
    "Title",
    "FENote",
    "Sub",
    "P",
    "Note",
    "Code",
    "Hn",
    "H",
    "H1",
    "H2",
    "H3",
    "H4",
    "H5",
    "H6",
    "L",
    "LI",
    "Lbl",
    "LBody",
    "Table",
    "TR",
    "TH",
    "TD",
    "THead",
    "TBody",
    "TFoot",
    "Span",
    "Quote",
    "Reference",
    "BibEntry",
    "Link",
    "Annot",
    "Ruby",
    "RB",
    "RT",
    "RP",
    "Warichu",
    "WT",
    "WP",
    "Figure",
    "Formula",
    "Form",
    "Em",
    "Strong",
    "Artifact",
];

/// Bir sayfanın sekme sırası (`/Tabs`).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum TabOrder {
    /// Yapı sırası.
    S,
    /// Satır sırası.
    R,
    /// Sütun sırası.
    C,
}

impl TabOrder {
    fn name(self) -> &'static str {
        match self {
            Self::S => "S",
            Self::R => "R",
            Self::C => "C",
        }
    }
}

/// Düzenleme isteği: sırayla uygulanan bitişik kardeş takasları ve sayfa sekme sıraları.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadingOrderEdit {
    #[serde(default)]
    pub moves: Vec<ReadingOrderMove>,
    #[serde(default)]
    pub tabs: Vec<TabsEdit>,
}

/// `parent`'ın `/K`'sında bitişik iki öğenin (`first`, `second`) yer değiştirmesi.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadingOrderMove {
    pub parent: String,
    pub first: String,
    pub second: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TabsEdit {
    pub page_index: u32,
    pub order: TabOrder,
}

/// Bir sayfadaki bir yapı öğesi.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadingOrderItem {
    /// `"12 0"`; doğrudan (dolaylı olmayan) öğeler için `null` (taşınamaz).
    pub id: Option<String>,
    /// Ebeveyn öğe; kök için [`ROOT_PARENT_ID`].
    pub parent_id: Option<String>,
    pub structure_type: String,
    pub mapped_type: Option<String>,
    /// Listede gösterilen öğeler arasındaki derinlik (0 = en üst).
    pub depth: u32,
    /// Sayfadaki okuma sırası (1'den başlar).
    pub order: u32,
    /// Bitişik önceki/sonraki kardeş öğe (yalnız aynı sayfada içeriği varsa).
    pub previous_sibling: Option<String>,
    pub next_sibling: Option<String>,
    /// Görüntülenen sayfada normalize kutular (sol-üst köken).
    pub rects: Vec<NormalizedPageRect>,
    /// Kutusu çıkarılamayan içerik (Form XObject içi MCID, eksik annotation) var.
    pub unplaced_content: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadingOrderPage {
    pub page_index: u32,
    pub tabs: Option<String>,
    pub items: Vec<ReadingOrderItem>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReadingOrderLayout {
    pub schema_version: String,
    /// Düzenlenebilir mi; değilse `reason` nedenini söyler.
    pub editable: bool,
    pub reason: Option<String>,
    pub pages: Vec<ReadingOrderPage>,
    pub truncated: bool,
}

impl ReadingOrderLayout {
    fn refused(reason: impl Into<String>) -> Self {
        Self {
            schema_version: READING_ORDER_SCHEMA_VERSION.to_string(),
            editable: false,
            reason: Some(reason.into()),
            pages: Vec::new(),
            truncated: false,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Structure model

#[derive(Debug)]
enum Kid {
    Element(usize),
    Mcid {
        page: Option<ObjectId>,
        mcid: i64,
        stream: bool,
    },
    Objr {
        page: Option<ObjectId>,
        annot: Option<ObjectId>,
    },
}

#[derive(Debug)]
struct Element {
    id: Option<ObjectId>,
    parent: Option<usize>,
    tag: String,
    mapped: Option<String>,
    kids: Vec<Kid>,
}

struct Tree {
    /// Kökün doğrudan çocukları (öğe sıraları).
    top: Vec<usize>,
    elements: Vec<Element>,
    truncated: bool,
}

pub(crate) fn id_string(id: ObjectId) -> String {
    format!("{} {}", id.0, id.1)
}

fn parse_id(value: &str) -> Option<ObjectId> {
    let mut parts = value.split(' ');
    let number = parts.next()?.parse::<u32>().ok()?;
    let generation = parts.next()?.parse::<u16>().ok()?;
    parts.next().is_none().then_some((number, generation))
}

fn resolve<'a>(
    document: &'a Document,
    object: &'a Object,
) -> Option<(Option<ObjectId>, &'a Object)> {
    match object {
        Object::Reference(id) => document
            .get_object(*id)
            .ok()
            .map(|object| (Some(*id), object)),
        other => Some((None, other)),
    }
}

fn name_of(object: Option<&Object>) -> Option<String> {
    object
        .and_then(|object| object.as_name().ok())
        .map(|name| String::from_utf8_lossy(name).into_owned())
}

fn role_map(document: &Document, root: &Dictionary) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some((_, Object::Dictionary(roles))) =
        root.get(b"RoleMap").ok().and_then(|o| resolve(document, o))
    else {
        return map;
    };
    for (key, value) in roles.iter().take(10_000) {
        if let Some(target) = name_of(Some(value)) {
            map.insert(String::from_utf8_lossy(key).into_owned(), target);
        }
    }
    map
}

fn mapped_type(roles: &HashMap<String, String>, tag: &str) -> Option<String> {
    let mut current = tag.to_string();
    for _ in 0..MAX_ROLE_MAP_CHAIN {
        if STANDARD_TYPES.contains(&current.as_str()) {
            return Some(current);
        }
        current = roles.get(&current)?.clone();
    }
    None
}

/// `/K` değerinin öğeleri (dizi ya da tek nesne).
fn kid_objects<'a>(document: &'a Document, value: &'a Object) -> Vec<&'a Object> {
    match resolve(document, value) {
        Some((_, Object::Array(items))) => items.iter().collect(),
        Some(_) => vec![value],
        None => Vec::new(),
    }
}

fn read_tree(document: &Document) -> Result<Option<Tree>, String> {
    let catalog = document
        .catalog()
        .map_err(|_| "Belge kataloğu bulunamadı".to_string())?;
    let Ok(root_object) = catalog.get(b"StructTreeRoot") else {
        return Ok(None);
    };
    let Object::Reference(root) = root_object else {
        return Err("StructTreeRoot dolaylı bir nesne değil".to_string());
    };
    let root_dict = document
        .get_dictionary(*root)
        .map_err(|_| "StructTreeRoot okunamadı".to_string())?;
    let roles = role_map(document, root_dict);
    let mut tree = Tree {
        top: Vec::new(),
        elements: Vec::new(),
        truncated: false,
    };
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut budget = MAX_STRUCTURE_NODES;
    // Stack of (object, parent element, inherited page, depth); children are pushed reversed so
    // they are read in order.
    struct Pending<'a> {
        object: &'a Object,
        parent: Option<usize>,
        page: Option<ObjectId>,
        depth: u32,
    }
    let mut stack: Vec<Pending<'_>> = Vec::new();
    if let Ok(kids) = root_dict.get(b"K") {
        for object in kid_objects(document, kids).into_iter().rev() {
            stack.push(Pending {
                object,
                parent: None,
                page: None,
                depth: 0,
            });
        }
    }
    // Children are attached in the order they are popped; since each element's children are
    // pushed reversed, popping restores the original order.
    while let Some(pending) = stack.pop() {
        if budget == 0 || pending.depth > MAX_STRUCTURE_DEPTH {
            tree.truncated = true;
            continue;
        }
        budget -= 1;
        let attach = |tree: &mut Tree, kid: Kid| match pending.parent {
            Some(parent) => tree.elements[parent].kids.push(kid),
            None => {
                if let Kid::Element(index) = kid {
                    tree.top.push(index);
                }
            }
        };
        if let Object::Integer(mcid) = pending.object {
            attach(
                &mut tree,
                Kid::Mcid {
                    page: pending.page,
                    mcid: *mcid,
                    stream: false,
                },
            );
            continue;
        }
        let Some((id, Object::Dictionary(dict))) = resolve(document, pending.object) else {
            continue;
        };
        let page_of = |dict: &Dictionary| dict.get(b"Pg").and_then(Object::as_reference).ok();
        match name_of(dict.get(b"Type").ok()).as_deref() {
            Some("MCR") => {
                if let Ok(mcid) = dict.get(b"MCID").and_then(Object::as_i64) {
                    attach(
                        &mut tree,
                        Kid::Mcid {
                            page: page_of(dict).or(pending.page),
                            mcid,
                            stream: dict.has(b"Stm"),
                        },
                    );
                }
                continue;
            }
            Some("OBJR") => {
                attach(
                    &mut tree,
                    Kid::Objr {
                        page: page_of(dict).or(pending.page),
                        annot: dict.get(b"Obj").and_then(Object::as_reference).ok(),
                    },
                );
                continue;
            }
            _ => {}
        }
        let Some(tag) = name_of(dict.get(b"S").ok()) else {
            continue;
        };
        if let Some(id) = id {
            if !visited.insert(id) {
                continue;
            }
        }
        let index = tree.elements.len();
        tree.elements.push(Element {
            id,
            parent: pending.parent,
            mapped: mapped_type(&roles, &tag),
            tag,
            kids: Vec::new(),
        });
        attach(&mut tree, Kid::Element(index));
        let page = page_of(dict).or(pending.page);
        if let Ok(kids) = dict.get(b"K") {
            for object in kid_objects(document, kids).into_iter().rev() {
                stack.push(Pending {
                    object,
                    parent: Some(index),
                    page,
                    depth: pending.depth + 1,
                });
            }
        }
    }
    Ok(Some(tree))
}

// ---------------------------------------------------------------------------------------------
// Layout

/// Sayfa başına: MCID → normalize kutu; annotation → normalize kutu.
struct PageGeometry {
    mcids: HashMap<i64, NormalizedPageRect>,
}

fn union(a: &NormalizedPageRect, b: &NormalizedPageRect) -> NormalizedPageRect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    NormalizedPageRect {
        x,
        y,
        width: (a.x + a.width).max(b.x + b.width) - x,
        height: (a.y + a.height).max(b.y + b.height) - y,
    }
}

fn clamp(rect: NormalizedPageRect) -> Option<NormalizedPageRect> {
    let x0 = rect.x.clamp(0.0, 1.0);
    let y0 = rect.y.clamp(0.0, 1.0);
    let x1 = (rect.x + rect.width).clamp(0.0, 1.0);
    let y1 = (rect.y + rect.height).clamp(0.0, 1.0);
    (x1 > x0 && y1 > y0 && [x0, y0, x1, y1].iter().all(|v| v.is_finite())).then_some(
        NormalizedPageRect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        },
    )
}

fn page_geometry(
    bindings: &dyn PdfiumLibraryBindings,
    raw: &RawDocument<'_>,
    page: &PdfPage<'_>,
    index: u32,
) -> Result<(PageGeometry, PageDisplayTransform), String> {
    let transform = PageDisplayTransform::for_page(page)?;
    let raw_page = RawPage::load(raw, index).map_err(|failure| failure.detail)?;
    let mut mcids: HashMap<i64, NormalizedPageRect> = HashMap::new();
    for object_index in 0..bindings.FPDFPage_CountObjects(raw_page.handle).max(0) {
        let object = bindings.FPDFPage_GetObject(raw_page.handle, object_index);
        let mcid = bindings.FPDFPageObj_GetMarkedContentID(object);
        if mcid < 0 {
            continue;
        }
        let (mut left, mut bottom, mut right, mut top) = (0f32, 0f32, 0f32, 0f32);
        if !bindings.is_true(bindings.FPDFPageObj_GetBounds(
            object,
            &mut left,
            &mut bottom,
            &mut right,
            &mut top,
        )) {
            continue;
        }
        let rect = transform.user_to_normalized_rect(&RectData {
            x: left,
            y: bottom,
            width: right - left,
            height: top - bottom,
        });
        let Some(rect) = clamp(rect) else { continue };
        let entry = mcids.entry(i64::from(mcid)).or_insert_with(|| rect.clone());
        *entry = union(entry, &rect);
    }
    Ok((PageGeometry { mcids }, transform))
}

fn annotation_rect(
    document: &Document,
    annot: ObjectId,
    transform: &PageDisplayTransform,
) -> Option<NormalizedPageRect> {
    let rect = document
        .get_dictionary(annot)
        .ok()?
        .get(b"Rect")
        .ok()?
        .as_array()
        .ok()?;
    let values: Vec<f32> = rect
        .iter()
        .filter_map(|value| value.as_float().ok())
        .collect();
    let [a, b, c, d] = values.as_slice() else {
        return None;
    };
    clamp(transform.user_to_normalized_rect(&RectData {
        x: a.min(*c),
        y: b.min(*d),
        width: (c - a).abs(),
        height: (d - b).abs(),
    }))
}

/// Bir öğenin alt ağacındaki içeriğin sayfaları (sayfa nesnesi kimliği).
fn content_pages(tree: &Tree) -> Vec<BTreeSet<ObjectId>> {
    let mut pages: Vec<BTreeSet<ObjectId>> = vec![BTreeSet::new(); tree.elements.len()];
    // Children always come after their parent in `elements`, so a reverse pass sees every
    // child before its parent.
    for index in (0..tree.elements.len()).rev() {
        let mut own = BTreeSet::new();
        for kid in &tree.elements[index].kids {
            match kid {
                Kid::Element(child) => own.extend(pages[*child].iter().copied()),
                Kid::Mcid {
                    page: Some(page), ..
                }
                | Kid::Objr {
                    page: Some(page), ..
                } => {
                    own.insert(*page);
                }
                _ => {}
            }
        }
        pages[index] = own;
    }
    pages
}

/// Belgenin okuma sırası düzeni (snapshot işinde çalışır).
pub(crate) fn inspect_snapshot(
    pdfium: &Pdfium,
    snapshot: &Path,
    credential: Option<&str>,
) -> Result<ReadingOrderLayout, String> {
    let bytes = crate::document_structure::read_bounded_bytes(
        snapshot,
        crate::document_structure::MAX_STRUCTURE_INPUT_BYTES,
        || "PDF okuma sırasını okumak için çok büyük (256 MiB sınırı)".to_string(),
    )?;
    let document = crate::lopdf_compat::load_mem_with_credential(&bytes, credential)
        .map_err(|error| format!("PDF yapısı ayrıştırılamadı: {error:?}"))?;
    let Some(tree) = read_tree(&document)? else {
        return Ok(ReadingOrderLayout::refused(
            "Belgede yapı ağacı yok; önce belge etiketlenmeli.",
        ));
    };
    let high = crate::pdf_engine::open_pdfium_doc(pdfium, &snapshot.to_string_lossy(), credential)?;
    let raw = RawDocument::open(pdfium.bindings(), &snapshot.to_string_lossy(), credential)
        .ok_or_else(|| "PDF PDFium ile açılamadı".to_string())?;
    layout(&document, &tree, pdfium, &high, &raw)
}

fn layout(
    document: &Document,
    tree: &Tree,
    pdfium: &Pdfium,
    high: &PdfDocument<'_>,
    raw: &RawDocument<'_>,
) -> Result<ReadingOrderLayout, String> {
    let page_ids: Vec<ObjectId> = document.get_pages().into_values().collect();
    if page_ids.len() > MAX_READING_ORDER_PAGES {
        return Ok(ReadingOrderLayout::refused(format!(
            "Okuma sırası düzenleme en fazla {MAX_READING_ORDER_PAGES} sayfayı destekliyor"
        )));
    }
    if usize::from(high.pages().len()) != page_ids.len() {
        return Err("PDFium ve yapı okuyucusu farklı sayıda sayfa görüyor".to_string());
    }
    let inspection = crate::a11y::inspect_structure_tree_from_document(document)?;
    let (_, _, permissions) = read_raw_document_security(pdfium.bindings(), raw.handle);
    let unsupported_encrypt_dict = crate::lopdf_compat::was_encrypted(document)
        && document
            .encryption_state
            .as_ref()
            .and_then(|state| state.encrypt_object_id())
            .is_none();
    let (mut editable, mut reason) = (true, None);
    if !permissions.modify {
        editable = false;
        reason = Some(RequiredPermission::Modify.denied_message(Some(WHAT)));
    } else if unsupported_encrypt_dict {
        editable = false;
        reason = Some(format!(
            "Şifreli PDF'nin güvenlik sözlüğü artımlı {WHAT} için desteklenmiyor"
        ));
    } else if !inspection.findings.is_empty() {
        editable = false;
        reason = Some(format!(
            "Yapı ağacında sorun var; düzenleme kapalı: {}",
            inspection
                .findings
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let pages_with_content = content_pages(tree);
    let page_number: HashMap<ObjectId, usize> = page_ids
        .iter()
        .enumerate()
        .map(|(index, id)| (*id, index))
        .collect();
    // Elements listed on a page: everything with content there, except top-level elements that
    // only group others (Document, Part, …): their box would be the whole content.
    let listed = |index: usize| {
        let element = &tree.elements[index];
        !(element.parent.is_none()
            && element
                .kids
                .iter()
                .any(|kid| matches!(kid, Kid::Element(_))))
    };
    let parent_id = |index: usize| -> Option<String> {
        match tree.elements[index].parent {
            Some(parent) => tree.elements[parent].id.map(id_string),
            None => Some(ROOT_PARENT_ID.to_string()),
        }
    };
    let siblings = |index: usize| -> Vec<usize> {
        match tree.elements[index].parent {
            Some(parent) => tree.elements[parent]
                .kids
                .iter()
                .filter_map(|kid| match kid {
                    Kid::Element(child) => Some(*child),
                    _ => None,
                })
                .collect(),
            None => tree.top.clone(),
        }
    };
    let mut out_pages = Vec::with_capacity(page_ids.len());
    let mut total = 0usize;
    let mut truncated = tree.truncated || inspection.truncated;
    for (page_index, page_id) in page_ids.iter().enumerate() {
        let tabs = document
            .get_dictionary(*page_id)
            .ok()
            .and_then(|page| name_of(page.get(b"Tabs").ok()));
        let mut items = Vec::new();
        let has_content = |index: usize| pages_with_content[index].contains(page_id);
        if tree
            .elements
            .iter()
            .enumerate()
            .any(|(index, _)| has_content(index))
        {
            let page = high
                .pages()
                .get(page_index as u16)
                .map_err(|error| format!("Sayfa {} açılamadı: {error}", page_index + 1))?;
            let (geometry, transform) =
                page_geometry(pdfium.bindings(), raw, &page, page_index as u32)?;
            // Depth-first walk over the elements with content here.
            let mut stack: Vec<(usize, u32)> =
                tree.top.iter().rev().map(|&index| (index, 0)).collect();
            while let Some((index, depth)) = stack.pop() {
                if !has_content(index) {
                    continue;
                }
                let shown = listed(index);
                let element = &tree.elements[index];
                if shown {
                    if total >= MAX_READING_ORDER_ITEMS {
                        truncated = true;
                        break;
                    }
                    let mut rects: Vec<NormalizedPageRect> = Vec::new();
                    let mut unplaced = false;
                    let mut sub = vec![index];
                    while let Some(current) = sub.pop() {
                        for kid in &tree.elements[current].kids {
                            match kid {
                                Kid::Element(child) => sub.push(*child),
                                Kid::Mcid {
                                    page: Some(page),
                                    mcid,
                                    stream,
                                } if page == page_id => match (stream, geometry.mcids.get(mcid)) {
                                    (false, Some(rect)) => rects.push(rect.clone()),
                                    _ => unplaced = true,
                                },
                                Kid::Objr {
                                    page: Some(page),
                                    annot,
                                } if page == page_id => {
                                    match annot.and_then(|annot| {
                                        annotation_rect(document, annot, &transform)
                                    }) {
                                        Some(rect) => rects.push(rect),
                                        None => unplaced = true,
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    if rects.len() > MAX_RECTS_PER_ITEM {
                        let merged = rects
                            .iter()
                            .skip(1)
                            .fold(rects[0].clone(), |acc, rect| union(&acc, rect));
                        rects = vec![merged];
                    }
                    let family = siblings(index);
                    let position = family.iter().position(|&sibling| sibling == index);
                    let neighbour = |offset: isize| {
                        position
                            .and_then(|at| at.checked_add_signed(offset))
                            .and_then(|at| family.get(at).copied())
                            .filter(|&sibling| has_content(sibling) && listed(sibling))
                            .and_then(|sibling| tree.elements[sibling].id.map(id_string))
                    };
                    let movable = element.id.is_some() && parent_id(index).is_some();
                    items.push(ReadingOrderItem {
                        id: element.id.map(id_string),
                        parent_id: parent_id(index),
                        structure_type: element.tag.clone(),
                        mapped_type: element.mapped.clone(),
                        depth,
                        order: items.len() as u32 + 1,
                        previous_sibling: if movable { neighbour(-1) } else { None },
                        next_sibling: if movable { neighbour(1) } else { None },
                        rects,
                        unplaced_content: unplaced,
                    });
                    total += 1;
                }
                let child_depth = if shown { depth + 1 } else { depth };
                for kid in element.kids.iter().rev() {
                    if let Kid::Element(child) = kid {
                        stack.push((*child, child_depth));
                    }
                }
            }
        }
        out_pages.push(ReadingOrderPage {
            page_index: page_number[page_id] as u32,
            tabs,
            items,
        });
    }
    Ok(ReadingOrderLayout {
        schema_version: READING_ORDER_SCHEMA_VERSION.to_string(),
        editable,
        reason,
        pages: out_pages,
        truncated,
    })
}

// ---------------------------------------------------------------------------------------------
// Edit

pub(crate) fn validate_request(edit: &ReadingOrderEdit) -> Result<(), String> {
    if edit.moves.is_empty() && edit.tabs.is_empty() {
        return Err("Uygulanacak okuma sırası değişikliği yok".to_string());
    }
    if edit.moves.len() > MAX_READING_ORDER_MOVES || edit.tabs.len() > MAX_READING_ORDER_PAGES {
        return Err("Okuma sırası isteği çok büyük".to_string());
    }
    for step in &edit.moves {
        let parent_ok = step.parent == ROOT_PARENT_ID || parse_id(&step.parent).is_some();
        if !parent_ok
            || parse_id(&step.first).is_none()
            || parse_id(&step.second).is_none()
            || step.first == step.second
        {
            return Err("Okuma sırası taşıması geçersiz öğe kimliği içeriyor".to_string());
        }
    }
    let mut pages = HashSet::new();
    if !edit.tabs.iter().all(|tabs| pages.insert(tabs.page_index)) {
        return Err("Bir sayfanın sekme sırası birden fazla kez verildi".to_string());
    }
    Ok(())
}

/// `/K` dizisinin nerede durduğu.
enum KidsHolder {
    /// Ebeveyn sözlüğünde doğrudan dizi.
    Inline(ObjectId),
    /// Dolaylı dizi nesnesi.
    Array(ObjectId),
}

fn is_element_ref(document: &Document, object: &Object, id: ObjectId) -> bool {
    matches!(object, Object::Reference(target) if *target == id)
        && document.get_dictionary(id).is_ok_and(|dict| {
            dict.has(b"S") && name_of(dict.get(b"Type").ok()).as_deref() != Some("MCR")
        })
}

/// Changed parents: (parent, old `/K`, new `/K`).
type ChangedKids = Vec<(ObjectId, Vec<Object>, Vec<Object>)>;

fn apply_moves(
    writer: &mut StructureWriter,
    root: ObjectId,
    moves: &[ReadingOrderMove],
) -> Result<ChangedKids, DocumentIoFailure> {
    // parent → (holder, original kids, working kids)
    let mut working: BTreeMap<ObjectId, (KidsHolder, Vec<Object>, Vec<Object>)> = BTreeMap::new();
    for step in moves {
        let parent = if step.parent == ROOT_PARENT_ID {
            root
        } else {
            parse_id(&step.parent)
                .ok_or_else(|| DocumentIoFailure::preflight("Geçersiz ebeveyn kimliği"))?
        };
        let (first, second) = (
            parse_id(&step.first)
                .ok_or_else(|| DocumentIoFailure::preflight("Geçersiz öğe kimliği"))?,
            parse_id(&step.second)
                .ok_or_else(|| DocumentIoFailure::preflight("Geçersiz öğe kimliği"))?,
        );
        if let std::collections::btree_map::Entry::Vacant(slot) = working.entry(parent) {
            let dict = writer.dict(parent)?;
            let (holder, kids) = match dict.get(b"K") {
                Ok(Object::Array(items)) => (KidsHolder::Inline(parent), items.clone()),
                Ok(Object::Reference(id)) => match writer.object(*id)? {
                    Object::Array(items) => (KidsHolder::Array(*id), items.clone()),
                    _ => {
                        return Err(DocumentIoFailure::preflight(
                            "Öğenin tek bir çocuğu var; sıra değiştirilemez",
                        ))
                    }
                },
                _ => {
                    return Err(DocumentIoFailure::preflight(
                        "Öğenin çocuk dizisi yok; sıra değiştirilemez",
                    ))
                }
            };
            slot.insert((holder, kids.clone(), kids));
        }
        let document = writer.previous();
        let (_, _, kids) = working.get_mut(&parent).expect("inserted above");
        let at = |id: ObjectId| {
            kids.iter()
                .position(|kid| is_element_ref(document, kid, id))
        };
        let (Some(a), Some(b)) = (at(first), at(second)) else {
            return Err(DocumentIoFailure::preflight(format!(
                "Öğe {} ya da {} {} öğesinin çocuğu değil (belge değişmiş olabilir)",
                step.first, step.second, step.parent
            )));
        };
        let (low, high) = (a.min(b), a.max(b));
        if kids[low + 1..high]
            .iter()
            .any(|kid| matches!(kid, Object::Reference(id) if document.get_dictionary(*id).is_ok_and(|d| d.has(b"S"))))
        {
            return Err(DocumentIoFailure::preflight("Yalnız bitişik kardeş öğeler yer değiştirebilir"));
        }
        kids.swap(low, high);
    }
    let mut changed = Vec::new();
    for (parent, (holder, original, kids)) in working {
        if original == kids {
            continue;
        }
        match holder {
            KidsHolder::Inline(id) => {
                let kids = kids.clone();
                writer.edit(id, |dict| dict.set("K", Object::Array(kids)))?;
            }
            KidsHolder::Array(id) => writer.set(id, Object::Array(kids.clone())),
        }
        changed.push((parent, original, kids));
    }
    Ok(changed)
}

fn decoded_contents(document: &Document) -> Vec<Vec<u8>> {
    document
        .get_pages()
        .values()
        .map(|page| document.get_page_content(*page))
        .collect()
}

fn parent_tree_fingerprint(document: &Document) -> Option<String> {
    let catalog = document.catalog().ok()?;
    let root = document
        .get_dictionary(catalog.get(b"StructTreeRoot").ok()?.as_reference().ok()?)
        .ok()?;
    let tree = root.get(b"ParentTree").ok()?;
    let (_, tree) = resolve(document, tree)?;
    let mut out = format!("{tree:?}");
    // Include the referenced parent arrays one level down.
    if let Object::Dictionary(dict) = tree {
        if let Ok(Object::Array(nums)) = dict.get(b"Nums") {
            for value in nums.iter().skip(1).step_by(2) {
                if let Some((_, resolved)) = resolve(document, value) {
                    out.push_str(&format!("|{resolved:?}"));
                }
            }
        }
    }
    Some(out)
}

fn object_mcids(
    pdfium: &Pdfium,
    path: &Path,
    password: Option<&str>,
) -> Result<Vec<Vec<i32>>, DocumentIoFailure> {
    let bindings = pdfium.bindings();
    let document = RawDocument::open(bindings, &path.to_string_lossy(), password)
        .ok_or_else(|| DocumentIoFailure::invariant("PDF doğrulama için açılamadı"))?;
    let mut pages = Vec::new();
    for index in 0..u32::from(document.page_count()?) {
        let page = RawPage::load(&document, index)?;
        pages.push(
            (0..bindings.FPDFPage_CountObjects(page.handle).max(0))
                .map(|i| {
                    bindings
                        .FPDFPageObj_GetMarkedContentID(bindings.FPDFPage_GetObject(page.handle, i))
                })
                .collect(),
        );
    }
    Ok(pages)
}

fn multiset(objects: &[Object]) -> Vec<String> {
    let mut out: Vec<String> = objects.iter().map(|object| format!("{object:?}")).collect();
    out.sort();
    out
}

fn load_for_verify(
    path: &Path,
    password: Option<&str>,
    label: &str,
) -> Result<Document, DocumentIoFailure> {
    let bytes = std::fs::read(path)
        .map_err(|error| DocumentIoFailure::invariant(format!("{label} okunamadı: {error}")))?;
    crate::lopdf_compat::load_mem_with_options_and_credential(
        &bytes,
        lopdf::LoadOptions::default(),
        password,
    )
    .map_err(|error| DocumentIoFailure::invariant(format!("{label} okunamadı: {error:?}")))
}

fn write(
    pdfium: &Pdfium,
    source: &Path,
    password: Option<&str>,
    temp: &Path,
    edit: &ReadingOrderEdit,
) -> Result<(), DocumentIoFailure> {
    let mut writer = StructureWriter::load_with_credential(source, password, WHAT)?;
    check_file_permission(
        pdfium.bindings(),
        source,
        password,
        RequiredPermission::Modify,
    )
    .map_err(DocumentIoFailure::preflight)?;
    let root = {
        let catalog = writer.dict(writer.catalog_id()?)?;
        match catalog.get(b"StructTreeRoot") {
            Ok(Object::Reference(id)) => *id,
            Ok(_) => {
                return Err(DocumentIoFailure::preflight(
                    "StructTreeRoot dolaylı bir nesne değil",
                ))
            }
            Err(_) => {
                return Err(DocumentIoFailure::preflight(
                    "Belgede yapı ağacı yok; okuma sırası düzenlenemez",
                ))
            }
        }
    };
    let inspection = crate::a11y::inspect_structure_tree_from_document(writer.previous())
        .map_err(DocumentIoFailure::preflight)?;
    if !inspection.findings.is_empty() {
        return Err(DocumentIoFailure::preflight(format!(
            "Yapı ağacında sorun var; okuma sırası düzenlenmedi: {}",
            inspection
                .findings
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }
    let page_ids = writer.page_ids();
    for tabs in &edit.tabs {
        if tabs.page_index as usize >= page_ids.len() {
            return Err(DocumentIoFailure::preflight(format!(
                "Sayfa {} belgede yok",
                tabs.page_index + 1
            )));
        }
    }
    let changed = apply_moves(&mut writer, root, &edit.moves)?;
    let mut tabs_changed = Vec::new();
    for tabs in &edit.tabs {
        let page_id = page_ids[tabs.page_index as usize];
        let current = name_of(writer.dict(page_id)?.get(b"Tabs").ok());
        if current.as_deref() != Some(tabs.order.name()) {
            writer.edit(page_id, |page| page.set("Tabs", tabs.order.name()))?;
            tabs_changed.push((tabs.page_index as usize, tabs.order));
        }
    }
    if changed.is_empty() && tabs_changed.is_empty() {
        return Err(DocumentIoFailure::preflight(
            "İstenen sıra belgedekiyle aynı; değişiklik yok",
        ));
    }
    writer.finish(temp)?;

    // Verify: content streams, MCIDs and ParentTree unchanged; only the requested /K and /Tabs.
    let before = load_for_verify(source, password, "Kaynak")?;
    let after = load_for_verify(temp, password, "Çıktı")?;
    if decoded_contents(&before) != decoded_contents(&after) {
        return Err(DocumentIoFailure::invariant(
            "Okuma sırası düzenleme içerik akışını değiştirdi",
        ));
    }
    if parent_tree_fingerprint(&before) != parent_tree_fingerprint(&after) {
        return Err(DocumentIoFailure::invariant(
            "Okuma sırası düzenleme ParentTree'yi değiştirdi",
        ));
    }
    if object_mcids(pdfium, source, password)? != object_mcids(pdfium, temp, password)? {
        return Err(DocumentIoFailure::invariant(
            "Okuma sırası düzenleme MCID'leri değiştirdi",
        ));
    }
    for (parent, original, kids) in &changed {
        let written = match after
            .get_dictionary(*parent)
            .ok()
            .and_then(|dict| dict.get(b"K").ok())
        {
            Some(value) => match resolve(&after, value) {
                Some((_, Object::Array(items))) => items.clone(),
                _ => Vec::new(),
            },
            None => Vec::new(),
        };
        if &written != kids || multiset(&written) != multiset(original) {
            return Err(DocumentIoFailure::invariant(format!(
                "{} öğesinin çocukları beklenen sırada yazılmadı",
                id_string(*parent)
            )));
        }
    }
    let after_pages: Vec<ObjectId> = after.get_pages().into_values().collect();
    for (page_index, order) in tabs_changed {
        let written = after
            .get_dictionary(after_pages[page_index])
            .ok()
            .and_then(|page| name_of(page.get(b"Tabs").ok()));
        if written.as_deref() != Some(order.name()) {
            return Err(DocumentIoFailure::invariant(format!(
                "Sayfa {} sekme sırası yazılmadı",
                page_index + 1
            )));
        }
    }
    let inspection = crate::a11y::inspect_structure_tree_from_document(&after)
        .map_err(DocumentIoFailure::invariant)?;
    if !inspection.findings.is_empty() {
        return Err(DocumentIoFailure::invariant(format!(
            "Düzenlenen yapı ağacı bulgu verdi: {}",
            inspection.findings.join("; ")
        )));
    }
    Ok(())
}

/// Okuma sırası düzenlemesini belgeye yerinde (atomik olarak) uygular.
pub(crate) fn set_reading_order_report(
    file_path: String,
    edit: ReadingOrderEdit,
    password: Option<String>,
) -> Result<AtomicWriteReport, DocumentIoError> {
    let preflight = |detail: String| {
        DocumentIoError::new(
            OPERATION,
            DocumentIoStage::Preflight,
            CommitState::Prepared,
            detail,
        )
    };
    validate_request(&edit).map_err(preflight)?;
    let path = PathBuf::from(&file_path);
    let source = path.clone();
    let write_password = password.clone();
    atomic_write_pdf_with_credential(
        OPERATION,
        std::slice::from_ref(&path),
        &path,
        password.as_deref(),
        move |pdfium, temp| write(pdfium, &source, write_password.as_deref(), temp, &edit),
        |_, ()| Ok(()),
    )
}

#[cfg(test)]
mod tests;
