//! Tek artımlı güncelleme: işaretli içerik, yapı ağacı, ParentTree ve belge düzeyi anahtarlar.
//!
//! Önce her şey okunur (lopdf: içerik akışları, kaynaklar, annotation'lar; PDFium: nesneler),
//! sonra plan yapılır, sonra tek bir `StructureWriter` güncellemesi yazılır ve çıktı `verify` ile
//! doğrulanır. Herhangi bir adım hata verirse çıktı yayımlanmaz ve oturum belgesi değişmez.

use super::analysis::{read_page, PageInfo};
use super::content::{scan, splice, ContentScan, UnitKind, Wrap, XObjectKind, MAX_CONTENT_BYTES};
use super::roles::{plan, Node, PageInput, PagePlan, Summary, UnitRole};
use super::verify::{verify, ExpectedPage};
use super::{AutoTagRequest, MAX_TAG_PAGES, WHAT};
use crate::document_io::DocumentIoFailure;
use crate::document_structure::{text_of, StructureWriter};
use crate::pdf_permissions::{check_file_permission, RequiredPermission};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use pdfium_render::prelude::*;
use std::path::Path;

/// Annotation flag "Hidden".
const ANNOT_HIDDEN: i64 = 1 << 1;

/// Bir sayfanın `/Annots` dizisinin nerede durduğu.
enum AnnotsHolder {
    None,
    /// Sayfa sözlüğünde doğrudan dizi.
    Page(Vec<Object>),
    /// Dolaylı dizi nesnesi.
    Object(ObjectId, Vec<Object>),
}

/// Yapıya bağlanacak bir annotation.
struct AnnotTarget {
    /// `/Annots` dizisindeki sırası.
    slot: usize,
    /// Dolaylı annotation (yoksa doğrudan sözlüğün kopyası; yeni bir nesne olarak yazılır).
    id: Option<ObjectId>,
    direct: Option<Dictionary>,
    tag: &'static str,
}

struct PageWork {
    id: ObjectId,
    content: Vec<u8>,
    scan: ContentScan,
    annots: AnnotsHolder,
    targets: Vec<AnnotTarget>,
}

fn preflight(detail: impl Into<String>) -> DocumentIoFailure {
    DocumentIoFailure::preflight(detail)
}

fn resolve<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Object> {
    document.dereference(object).ok().map(|(_, object)| object)
}

fn dict_of<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    resolve(document, object).and_then(|object| object.as_dict().ok())
}

/// Bir sayfanın çözülmüş içerik akışları, `\n` ile birleştirilmiş.
fn page_content(
    document: &Document,
    page: &Dictionary,
    page_number: usize,
) -> Result<Vec<u8>, DocumentIoFailure> {
    let Ok(contents) = page.get(b"Contents") else {
        return Ok(Vec::new());
    };
    let streams: Vec<&Object> = match resolve(document, contents) {
        Some(Object::Array(items)) => items.iter().collect(),
        Some(Object::Stream(_)) => vec![contents],
        None => return Ok(Vec::new()),
        Some(_) => {
            return Err(preflight(format!(
                "Sayfa {page_number}: içerik akışı okunamadı"
            )))
        }
    };
    let mut out = Vec::new();
    for item in streams {
        let Some(Object::Stream(stream)) = resolve(document, item) else {
            return Err(preflight(format!(
                "Sayfa {page_number}: içerik akışı okunamadı"
            )));
        };
        let budget = MAX_CONTENT_BYTES.saturating_sub(out.len());
        let decoded = stream.decompressed_content_with_limit(budget).map_err(|error| {
            preflight(format!(
                "Sayfa {page_number}: içerik akışı çözülemedi ya da {} MiB sınırını aşıyor ({error})",
                MAX_CONTENT_BYTES >> 20
            ))
        })?;
        if !out.is_empty() {
            out.push(b'\n');
        }
        out.extend_from_slice(&decoded);
        if out.len() > MAX_CONTENT_BYTES {
            return Err(preflight(format!(
                "Sayfa {page_number}: içerik {} MiB sınırını aşıyor",
                MAX_CONTENT_BYTES >> 20
            )));
        }
    }
    Ok(out)
}

/// Sayfanın (kalıtılan dahil) kaynak sözlükleri, yakından uzağa.
fn resource_dicts(document: &Document, page_id: ObjectId) -> Vec<&Dictionary> {
    let Ok((direct, ids)) = document.get_page_resources(page_id) else {
        return Vec::new();
    };
    direct
        .into_iter()
        .chain(
            ids.into_iter()
                .filter_map(|id| document.get_dictionary(id).ok()),
        )
        .collect()
}

fn resource_entry<'a>(
    document: &'a Document,
    resources: &[&'a Dictionary],
    category: &[u8],
    name: &[u8],
) -> Option<&'a Object> {
    resources.iter().find_map(|resource| {
        let entries = resource
            .get(category)
            .ok()
            .and_then(|o| dict_of(document, o))?;
        entries.get(name).ok().and_then(|o| resolve(document, o))
    })
}

fn xobject_kind(document: &Document, resources: &[&Dictionary], name: &[u8]) -> XObjectKind {
    let subtype = resource_entry(document, resources, b"XObject", name)
        .and_then(|object| object.as_stream().ok())
        .and_then(|stream| stream.dict.get(b"Subtype").ok())
        .and_then(|subtype| subtype.as_name().ok());
    match subtype {
        Some(b"Image") => XObjectKind::Image,
        Some(b"Form") => XObjectKind::Form,
        _ => XObjectKind::Other,
    }
}

/// Bir annotation'ın yapıdaki rolü; yapıya girmeyecekse `None`.
fn annot_tag(annot: &Dictionary) -> Option<&'static str> {
    let flags = annot.get(b"F").and_then(Object::as_i64).unwrap_or(0);
    if flags & ANNOT_HIDDEN != 0 {
        return None;
    }
    match annot.get(b"Subtype").and_then(Object::as_name).ok()? {
        b"Popup" => None,
        b"Link" => Some("Link"),
        b"Widget" => Some("Form"),
        _ => Some("Annot"),
    }
}

/// Belgeyi okur ve etiketlenebilir olduğunu denetler.
fn read_pages(writer: &StructureWriter) -> Result<Vec<PageWork>, DocumentIoFailure> {
    let document = writer.previous();
    let catalog = writer.dict(writer.catalog_id()?)?;
    if catalog.has(b"StructTreeRoot") {
        return Err(preflight(
            "Belge zaten etiketli (yapı ağacı var); mevcut yapıyı yeniden üretmek kapsam dışı. Okuma sırasını düzenleme ya da insan incelemesi kullanılmalı.",
        ));
    }
    let marked = catalog
        .get(b"MarkInfo")
        .ok()
        .and_then(|o| dict_of(document, o))
        .and_then(|info| info.get(b"Marked").ok())
        .and_then(|value| value.as_bool().ok())
        .unwrap_or(false);
    if marked {
        return Err(preflight(
            "Belge kısmen etiketli (MarkInfo /Marked true ama yapı ağacı yok); kısmi yapı otomatik olarak düzeltilmez.",
        ));
    }
    let page_ids = writer.page_ids();
    if page_ids.is_empty() {
        return Err(preflight("Belgede sayfa yok"));
    }
    if page_ids.len() > MAX_TAG_PAGES {
        return Err(preflight(format!(
            "Belge {} sayfa; otomatik etiketleme en fazla {MAX_TAG_PAGES} sayfayı destekliyor",
            page_ids.len()
        )));
    }
    let mut pages = Vec::with_capacity(page_ids.len());
    for (index, &id) in page_ids.iter().enumerate() {
        let number = index + 1;
        let page = writer.dict(id)?;
        if page.has(b"StructParents") {
            return Err(preflight(format!(
                "Sayfa {number} zaten bir yapı ağacına bağlı (/StructParents); belge kısmen etiketli"
            )));
        }
        let content = page_content(document, page, number)?;
        let resources = resource_dicts(document, id);
        let scanned = scan(&content, &|name| xobject_kind(document, &resources, name))
            .map_err(|reason| preflight(format!("Sayfa {number}: {reason}")))?;
        let property_mcid = scanned.property_names.iter().any(|name| {
            resource_entry(document, &resources, b"Properties", name)
                .and_then(|o| o.as_dict().ok())
                .is_some_and(|properties| properties.has(b"MCID"))
        });
        if scanned.has_inline_mcid || property_mcid {
            return Err(preflight(format!(
                "Sayfa {number} işaretli içerik kimlikleri (MCID) taşıyor; belge kısmen etiketli"
            )));
        }
        let (annots, items) = match page.get(b"Annots") {
            Ok(Object::Reference(array_id)) => match document.get_object(*array_id) {
                Ok(Object::Array(items)) => (
                    AnnotsHolder::Object(*array_id, items.clone()),
                    items.clone(),
                ),
                _ => (AnnotsHolder::None, Vec::new()),
            },
            Ok(Object::Array(items)) => (AnnotsHolder::Page(items.clone()), items.clone()),
            _ => (AnnotsHolder::None, Vec::new()),
        };
        let mut targets = Vec::new();
        for (slot, item) in items.iter().enumerate() {
            let (id, annot) = match item {
                Object::Reference(annot_id) => match document.get_dictionary(*annot_id) {
                    Ok(annot) => (Some(*annot_id), annot),
                    Err(_) => continue,
                },
                Object::Dictionary(annot) => (None, annot),
                _ => continue,
            };
            if annot.has(b"StructParent") {
                return Err(preflight(format!(
                    "Sayfa {number}: bir annotation zaten yapıya bağlı (/StructParent); belge kısmen etiketli"
                )));
            }
            if let Some(tag) = annot_tag(annot) {
                targets.push(AnnotTarget {
                    slot,
                    id,
                    direct: id.is_none().then(|| annot.clone()),
                    tag,
                });
            }
        }
        pages.push(PageWork {
            id,
            content,
            scan: scanned,
            annots,
            targets,
        });
    }
    Ok(pages)
}

/// PDFium'un nesneleri; içerik birimleriyle tür türüne eşleşmeli.
fn read_objects(
    pdfium: &Pdfium,
    source: &Path,
    password: Option<&str>,
    pages: &[PageWork],
) -> Result<Vec<PageInfo>, DocumentIoFailure> {
    let document = crate::pdf_engine::open_pdfium_doc(
        pdfium,
        source.to_string_lossy().as_ref(),
        password,
    )
    .map_err(preflight)?;
    if usize::from(document.pages().len()) != pages.len() {
        return Err(DocumentIoFailure::invariant(
            "PDFium ve yapı okuyucusu farklı sayıda sayfa görüyor",
        ));
    }
    let mut infos = Vec::with_capacity(pages.len());
    for (index, work) in pages.iter().enumerate() {
        let number = index + 1;
        let page = document
            .pages()
            .get(index as u16)
            .map_err(|error| preflight(format!("Sayfa {number} açılamadı: {error}")))?;
        let info = read_page(pdfium, &page)
            .map_err(|reason| preflight(format!("Sayfa {number}: {reason}")))?;
        let ours: Vec<UnitKind> = work.scan.units.iter().map(|unit| unit.kind).collect();
        let theirs: Vec<UnitKind> = info.objects.iter().map(|object| object.kind).collect();
        if ours != theirs {
            let at = ours
                .iter()
                .zip(&theirs)
                .position(|(a, b)| a != b)
                .unwrap_or(ours.len().min(theirs.len()));
            return Err(preflight(format!(
                "Sayfa {number}: içerik akışı PDFium nesneleriyle eşleştirilemedi ({} birim / PDFium {} nesne, ilk fark {}. nesnede); belge değiştirilmedi",
                ours.len(),
                theirs.len(),
                at + 1
            )));
        }
        infos.push(info);
    }
    Ok(infos)
}

fn reference(id: ObjectId) -> Object {
    Object::Reference(id)
}

/// Belgeyi etiketler ve doğrular; `temp` doğrulanmış çıktıdır.
pub(crate) fn write(
    pdfium: &Pdfium,
    source: &Path,
    password: Option<&str>,
    temp: &Path,
    request: &AutoTagRequest,
) -> Result<Summary, DocumentIoFailure> {
    let mut writer = StructureWriter::load_with_credential(source, password, WHAT)?;
    check_file_permission(
        pdfium.bindings(),
        source,
        password,
        RequiredPermission::Modify,
    )
    .map_err(preflight)?;
    let pages = read_pages(&writer)?;
    let infos = read_objects(pdfium, source, password, &pages)?;
    let in_artifact: Vec<Vec<bool>> = pages
        .iter()
        .map(|page| {
            page.scan
                .units
                .iter()
                .map(|unit| unit.in_artifact)
                .collect()
        })
        .collect();
    let inputs: Vec<PageInput<'_>> = infos
        .iter()
        .zip(&in_artifact)
        .map(|(info, in_artifact)| PageInput { info, in_artifact })
        .collect();
    let (plans, summary) = plan(&inputs).map_err(preflight)?;

    let title_present = writer
        .trailer()
        .get(b"Info")
        .ok()
        .and_then(|info| dict_of(writer.previous(), info))
        .and_then(|info| info.get(b"Title").ok())
        .and_then(text_of)
        .is_some_and(|title| !title.trim().is_empty());

    let root_id = writer.add(Object::Null);
    let document_id = writer.add(Object::Null);
    let mut document_kids: Vec<Object> = Vec::new();
    let mut nums: Vec<Object> = Vec::new();
    let mut annotation_entries: Vec<(i64, ObjectId)> = Vec::new();
    let mut next_annotation_key = pages.len() as i64;
    let mut expected = Vec::with_capacity(pages.len());

    for (page_index, (work, page_plan)) in pages.iter().zip(&plans).enumerate() {
        let PagePlan {
            elements,
            roots,
            units,
        } = page_plan;
        // MCIDs in content order.
        let mut mcid_of_unit: Vec<Option<u32>> = vec![None; units.len()];
        let mut owners: Vec<usize> = Vec::new();
        let mut wraps = Vec::with_capacity(units.len());
        for (unit, role) in units.iter().enumerate() {
            wraps.push(match role {
                UnitRole::Keep => Wrap::Keep,
                UnitRole::Artifact => Wrap::Artifact,
                UnitRole::Content(element) => {
                    let mcid = owners.len() as u32;
                    owners.push(*element);
                    mcid_of_unit[unit] = Some(mcid);
                    Wrap::Mcid {
                        tag: elements[*element].tag,
                        mcid,
                    }
                }
            });
        }
        let mut stream = Stream::new(
            dictionary! {},
            splice(&work.content, &work.scan.units, &wraps),
        );
        stream.compress().map_err(|error| {
            DocumentIoFailure::write(format!("İçerik akışı sıkıştırılamadı: {error}"))
        })?;
        let stream_id = writer.add(stream);

        // Element objects.
        let ids: Vec<ObjectId> = elements.iter().map(|_| writer.add(Object::Null)).collect();
        let mut parent: Vec<ObjectId> = vec![document_id; elements.len()];
        for (index, element) in elements.iter().enumerate() {
            for child in &element.children {
                if let Node::Element(child) = child {
                    parent[*child] = ids[index];
                }
            }
        }
        for (index, element) in elements.iter().enumerate() {
            let kids: Vec<Object> = element
                .children
                .iter()
                .filter_map(|child| match child {
                    Node::Element(child) => Some(reference(ids[*child])),
                    Node::Unit(unit) => {
                        mcid_of_unit[*unit].map(|mcid| Object::Integer(i64::from(mcid)))
                    }
                })
                .collect();
            writer.set(
                ids[index],
                dictionary! {
                    "Type" => "StructElem",
                    "S" => Object::Name(element.tag.as_bytes().to_vec()),
                    "P" => parent[index],
                    "Pg" => work.id,
                    "K" => kids,
                },
            );
        }
        document_kids.extend(roots.iter().map(|&root| reference(ids[root])));

        // Annotations: one element each, holding an OBJR.
        let mut annots = match &work.annots {
            AnnotsHolder::Page(items) | AnnotsHolder::Object(_, items) => items.clone(),
            AnnotsHolder::None => Vec::new(),
        };
        for target in &work.targets {
            let key = next_annotation_key;
            next_annotation_key += 1;
            let annot_id = match (target.id, &target.direct) {
                (Some(id), _) => {
                    writer.edit(id, |annot| annot.set("StructParent", key))?;
                    id
                }
                (None, Some(direct)) => {
                    let mut annot = direct.clone();
                    annot.set("StructParent", key);
                    let id = writer.add(annot);
                    annots[target.slot] = reference(id);
                    id
                }
                (None, None) => continue,
            };
            let element = writer.add(dictionary! {
                "Type" => "StructElem",
                "S" => Object::Name(target.tag.as_bytes().to_vec()),
                "P" => document_id,
                "Pg" => work.id,
                "K" => vec![Object::Dictionary(dictionary! {
                    "Type" => "OBJR",
                    "Obj" => annot_id,
                    "Pg" => work.id,
                })],
            });
            document_kids.push(reference(element));
            annotation_entries.push((key, element));
        }
        if let AnnotsHolder::Object(array_id, _) = work.annots {
            if work.targets.iter().any(|target| target.id.is_none()) {
                writer.set(array_id, Object::Array(annots.clone()));
            }
        }
        let has_mcids = !owners.is_empty();
        let direct_annots = matches!(work.annots, AnnotsHolder::Page(_))
            && work.targets.iter().any(|target| target.id.is_none());
        writer.edit(work.id, |page| {
            page.set("Contents", stream_id);
            page.set("Tabs", "S");
            if has_mcids {
                page.set("StructParents", page_index as i64);
            }
            if direct_annots {
                page.set("Annots", Object::Array(annots.clone()));
            }
        })?;
        if has_mcids {
            let parents = writer.add(Object::Array(
                owners
                    .iter()
                    .map(|&element| reference(ids[element]))
                    .collect(),
            ));
            nums.push(Object::Integer(page_index as i64));
            nums.push(reference(parents));
        }

        expected.push(ExpectedPage {
            mcids: mcid_of_unit
                .iter()
                .map(|mcid| mcid.map_or(-1, |mcid| mcid as i32))
                .collect(),
            artifact: units
                .iter()
                .map(|role| matches!(role, UnitRole::Keep | UnitRole::Artifact))
                .collect(),
            mcid_count: owners.len(),
        });
    }
    for (key, element) in annotation_entries {
        nums.push(Object::Integer(key));
        nums.push(reference(element));
    }

    let parent_tree = writer.add(dictionary! { "Nums" => nums });
    writer.set(
        document_id,
        dictionary! {
            "Type" => "StructElem",
            "S" => "Document",
            "P" => root_id,
            "K" => document_kids,
        },
    );
    writer.set(
        root_id,
        dictionary! {
            "Type" => "StructTreeRoot",
            "K" => document_id,
            "ParentTree" => parent_tree,
            "ParentTreeNextKey" => next_annotation_key,
        },
    );

    let catalog_id = writer.catalog_id()?;
    let catalog = writer.dict(catalog_id)?.clone();
    // MarkInfo / ViewerPreferences may be indirect: edit them where they are.
    let mut catalog_edits: Vec<(&[u8], Object)> = Vec::new();
    match catalog.get(b"MarkInfo") {
        Ok(Object::Reference(id)) => {
            writer.edit(*id, |info| info.set("Marked", true))?;
        }
        Ok(Object::Dictionary(info)) => {
            let mut info = info.clone();
            info.set("Marked", true);
            catalog_edits.push((b"MarkInfo", Object::Dictionary(info)));
        }
        _ => catalog_edits.push((
            b"MarkInfo",
            Object::Dictionary(dictionary! { "Marked" => true }),
        )),
    }
    if title_present {
        match catalog.get(b"ViewerPreferences") {
            Ok(Object::Reference(id)) => {
                writer.edit(*id, |preferences| preferences.set("DisplayDocTitle", true))?;
            }
            Ok(Object::Dictionary(preferences)) => {
                let mut preferences = preferences.clone();
                preferences.set("DisplayDocTitle", true);
                catalog_edits.push((b"ViewerPreferences", Object::Dictionary(preferences)));
            }
            _ => catalog_edits.push((
                b"ViewerPreferences",
                Object::Dictionary(dictionary! { "DisplayDocTitle" => true }),
            )),
        }
    }
    let language = request
        .language
        .as_deref()
        .map(str::trim)
        .filter(|language| !language.is_empty())
        .map(str::to_string);
    writer.edit(catalog_id, |catalog| {
        catalog.set("StructTreeRoot", root_id);
        for (key, value) in catalog_edits {
            catalog.set(key, value);
        }
        if let Some(language) = language {
            catalog.set(
                "Lang",
                Object::String(language.into_bytes(), StringFormat::Literal),
            );
        }
    })?;
    writer.finish(temp)?;

    verify(pdfium, source, temp, password, &expected)?;
    tracing::info!(
        code = "AUTO_TAG_WRITTEN",
        tags = ?summary.tags,
        artifacts = summary.artifacts,
        kept_artifacts = summary.kept_artifacts,
        multi_column_pages = summary.multi_column_pages.len(),
        "Yapı ağacı yazıldı ve doğrulandı; insan incelemesi gerekli"
    );
    Ok(summary)
}
