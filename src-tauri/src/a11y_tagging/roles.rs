//! Rol çıkarımı: sayfa nesnelerinden yapı öğeleri.
//!
//! Metin, dışa aktarmanın kurallarıyla gruplanır (bkz. `document_export`): aynı satırdaki aynı
//! biçimli nesneler bir parça olur, parçalar `paragraph_members` ile bloklara, bloklar
//! `writers::paragraphs` ile paragraflara birleşir; tablolar `writers::tables_with_sources` ile,
//! başlıklar `writers::para_level` ile bulunur. Bunlar sezgidir: sonuç her zaman "insan
//! incelemesi gerekli" olarak sunulur.
//!
//! Eşleme: başlık → `H1`–`H6` (belgedeki başlık puntolarının sırasıyla), paragraf → `P`, liste →
//! `L`/`LI`/`Lbl`/`LBody`, tablo → `Table`/`TR`/`TH`/`TD`, görsel → `Figure` (alt metin yazılmaz),
//! vektör çizim, gölgeleme ve sayfalarda tekrarlanan üst/alt bilgi → Artifact. Zaten bir
//! `/Artifact` dizisinde olan içerik olduğu gibi kalır. Sayfa içindeki sıra içerik akışı
//! sırasıdır; çok sütunlu sayfalarda yanlış olabilir (okuma sırası düzenleme bunu düzeltir).

use super::analysis::PageInfo;
use super::content::UnitKind;
use crate::document_export::writers::{self, body_size, para_level, tables_with_sources};
use crate::document_export::{paragraph_members, Block, Page, Segment, Style};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Belgede üretilecek en fazla yapı öğesi.
pub(crate) const MAX_ELEMENTS: usize = 200_000;
/// Görüntülenen sayfanın bu oranından büyük bir görsel, üzerinde metin varken taranmış sayfanın
/// arka planıdır (Artifact).
const BACKGROUND_COVERAGE: f64 = 0.9;
/// Üst/alt bilgi bandı: görüntülenen sayfa yüksekliğinin bu oranı.
const MARGIN_BAND: f64 = 0.08;
/// Aynı satırda bundan geniş (punto katı) bir boşluk yeni bir parça başlatır.
const COLUMN_GAP: f64 = 1.5;

/// Bir öğenin çocuğu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    Element(usize),
    /// Sayfadaki birimin (PDFium nesnesinin) sırası.
    Unit(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Element {
    pub(crate) tag: &'static str,
    pub(crate) children: Vec<Node>,
}

/// Bir birimin içerikteki işareti.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnitRole {
    /// Zaten bir Artifact dizisinde; dokunulmaz.
    Keep,
    Artifact,
    /// Bu öğenin işaretli içeriği.
    Content(usize),
}

/// Bir sayfanın planı. `roots` öğeleri sayfadaki okuma sırasıyladır.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PagePlan {
    pub(crate) elements: Vec<Element>,
    pub(crate) roots: Vec<usize>,
    pub(crate) units: Vec<UnitRole>,
}

/// Plan özeti (testler ve günlük için).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    pub(crate) tags: BTreeMap<&'static str, usize>,
    pub(crate) artifacts: usize,
    pub(crate) kept_artifacts: usize,
    /// Yan yana metin sütunları bulunan sayfalar (okuma sırası insan incelemesi ister).
    pub(crate) multi_column_pages: Vec<u32>,
}

/// Rol çıkarımının bir sayfa girdisi: PDFium nesneleri ve hangilerinin zaten Artifact olduğu.
pub(crate) struct PageInput<'a> {
    pub(crate) info: &'a PageInfo,
    pub(crate) in_artifact: &'a [bool],
}

/// Bir sayfanın metin düzeni: dışa aktarma blokları ve her bloğun birimleri.
struct Layout {
    blocks: Vec<Block>,
    block_units: Vec<Vec<usize>>,
    /// Sayfanın bütün metni görünmez (OCR katmanı): düz metin sayılır, başlık ve tablo aranmaz.
    ocr_only: bool,
}

fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

fn is_blank(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_whitespace() || matches!(c, '\u{00A0}' | '\u{00AD}' | '\u{200B}' | '\0'))
}

/// Metin birimlerinden dışa aktarmanın parçaları (aynı satırda aynı biçim → tek parça).
fn layout(page: &PageInput<'_>) -> Layout {
    let mut segments: Vec<Segment> = Vec::new();
    let mut segment_units: Vec<Vec<usize>> = Vec::new();
    let mut last: Option<([f64; 4], Style)> = None;
    for (index, object) in page.info.objects.iter().enumerate() {
        if page.in_artifact.get(index).copied().unwrap_or(false) || object.kind != UnitKind::Text {
            continue;
        }
        let Some(text) = object.text.as_ref() else {
            continue;
        };
        if is_blank(&text.text) {
            continue;
        }
        let rect = object.rect;
        let style = text.style;
        let size = style.size.max(1.0);
        let line_break = match last {
            None => true,
            Some((prev, prev_style)) if style.rotation == 0.0 && prev_style.rotation == 0.0 => {
                let overlap = prev[3].min(rect[3]) - prev[1].max(rect[1]);
                let shorter = (prev[3] - prev[1]).min(rect[3] - rect[1]).max(0.1);
                overlap < 0.4 * shorter || rect[0] < prev[0] - size
            }
            Some(_) => true,
        };
        let value = text.text.replace('\u{00A0}', " ");
        // A wide gap on the line (a table column, a second text column) starts a new segment
        // that is not a whole line, so the export's table detection can see the cells.
        let continues = !line_break
            && segments.last().is_some_and(|segment| {
                segment.style == style
                    && !segment.ends_line
                    && rect[0] - segment.rect[2] <= COLUMN_GAP * size
            });
        if continues {
            if let (Some(segment), Some(units)) = (segments.last_mut(), segment_units.last_mut()) {
                if rect[0] - segment.rect[2] > 0.25 * size
                    && !segment.text.ends_with(' ')
                    && !value.starts_with(' ')
                {
                    segment.text.push(' ');
                }
                segment.text.push_str(&value);
                segment.rect = union(segment.rect, rect);
                units.push(index);
            }
        } else {
            if let Some(previous) = segments.last_mut() {
                previous.ends_line = line_break;
            }
            segments.push(Segment {
                text: value.trim().to_string(),
                rect,
                style,
                starts_line: line_break,
                ends_line: false,
                space_before: false,
                space_after: false,
            });
            segment_units.push(vec![index]);
        }
        last = Some((rect, style));
    }
    if let Some(previous) = segments.last_mut() {
        previous.ends_line = true;
    }
    // A line that starts with a list label begins its own block: the export would join
    // consecutive bullet lines into one paragraph. Its continuation lines are joined back to the
    // item in `plan`.
    for segment in &mut segments {
        if segment.starts_line
            && segment.style.rotation == 0.0
            && list_label(&segment.text).is_some()
        {
            segment.starts_line = false;
        }
    }
    let ocr_only = !segments.is_empty()
        && segment_units.iter().flatten().all(|&unit| {
            page.info.objects[unit]
                .text
                .as_ref()
                .is_some_and(|text| text.invisible)
        });
    let mut blocks = Vec::new();
    let mut block_units = Vec::new();
    for (block, members) in paragraph_members(segments) {
        blocks.push(block);
        block_units.push(
            members
                .into_iter()
                .flat_map(|segment| segment_units[segment].iter().copied())
                .collect(),
        );
    }
    Layout {
        blocks,
        block_units,
        ocr_only,
    }
}

/// Bir sayfadaki öğe adayı; `first` içerik akışındaki ilk birimidir (okuma sırası).
enum Item {
    Paragraph {
        blocks: Vec<usize>,
        heading: Option<f64>,
    },
    Table(writers::TableSources),
    Unit(usize, &'static str),
}

/// Liste etiketi: madde imi ya da `1.` / `a)` biçiminde numara. Etiketten sonra boşluk ya da metnin
/// sonu gelmeli.
fn list_label(text: &str) -> Option<usize> {
    let text = text.trim_start();
    let mut chars = text.char_indices();
    let (_, first) = chars.next()?;
    let after = |end: usize| text[end..].is_empty() || text[end..].starts_with(char::is_whitespace);
    if matches!(
        first,
        '•' | '◦'
            | '▪'
            | '▫'
            | '■'
            | '□'
            | '●'
            | '○'
            | '‣'
            | '⁃'
            | '–'
            | '—'
            | '-'
            | '*'
            | '·'
            | '\u{F0B7}'
            | '\u{F0A7}'
            | '\u{F076}'
    ) {
        let end = first.len_utf8();
        return after(end).then_some(end);
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let label_end = if (1..=3).contains(&digits) {
        digits
    } else if first.is_ascii_lowercase() {
        1
    } else {
        return None;
    };
    match text.as_bytes().get(label_end) {
        Some(b'.' | b')') if after(label_end + 1) => Some(label_end + 1),
        _ => None,
    }
}

/// Bir sayfa numarası mı: `12`, `- 12 -`, `Sayfa 3`, `Page 3 of 9`, `3 / 9`.
fn page_number_like(text: &str) -> bool {
    let lower = text.to_lowercase();
    let mut rest = lower
        .trim()
        .trim_matches(|c: char| c == '-' || c == '–' || c.is_whitespace());
    for prefix in ["sayfa", "page", "s."] {
        if let Some(stripped) = rest.strip_prefix(prefix) {
            rest = stripped.trim_start();
        }
    }
    let words: Vec<&str> = rest
        .split(|c: char| c.is_whitespace() || c == '/')
        .filter(|word| !word.is_empty() && *word != "of")
        .collect();
    !words.is_empty()
        && words.len() <= 2
        && words
            .iter()
            .all(|word| word.chars().all(|c| c.is_ascii_digit()) && word.len() <= 5)
}

/// Sayfalar arasında karşılaştırılan üst/alt bilgi anahtarı (rakamlar atılır).
fn margin_key(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn rect_of_blocks(blocks: &[Block], members: &[usize]) -> [f64; 4] {
    members
        .iter()
        .filter_map(|&index| blocks.get(index))
        .map(|block| block.rect)
        .reduce(union)
        .unwrap_or([0.0; 4])
}

struct PageText {
    layout: Layout,
    /// Paragraflar (blok sıraları) ve başlık düzeyleri.
    paragraphs: Vec<(Vec<usize>, u8)>,
    tables: Vec<writers::TableSources>,
}

/// Belgenin planı: sayfa başına öğeler ve birim rolleri.
pub(crate) fn plan(pages: &[PageInput<'_>]) -> Result<(Vec<PagePlan>, Summary), String> {
    let layouts: Vec<Layout> = pages.iter().map(layout).collect();
    let body = body_size(
        &layouts
            .iter()
            .map(|layout| Page {
                blocks: layout.blocks.clone(),
                ..Page::default()
            })
            .collect::<Vec<_>>(),
    );
    let mut texts = Vec::with_capacity(layouts.len());
    for layout in layouts {
        let (consumed, tables) = if layout.ocr_only {
            (vec![false; layout.blocks.len()], Vec::new())
        } else {
            let (_, consumed, tables) = tables_with_sources(&layout.blocks);
            (consumed, tables)
        };
        let address: HashMap<usize, usize> = layout
            .blocks
            .iter()
            .enumerate()
            .map(|(index, block)| (block as *const Block as usize, index))
            .collect();
        let paragraphs = writers::paragraphs(&layout.blocks, &consumed)
            .into_iter()
            .map(|runs| {
                let level = if layout.ocr_only {
                    0
                } else {
                    para_level(&runs, body)
                };
                let members = runs
                    .iter()
                    .filter_map(|run| address.get(&(run.block as *const Block as usize)).copied())
                    .collect::<Vec<_>>();
                (members, level)
            })
            .filter(|(members, _)| !members.is_empty())
            .collect();
        texts.push(PageText {
            layout,
            paragraphs,
            tables,
        });
    }

    // Üst/alt bilgi: aynı bantta, rakamlar dışında aynı metin iki ya da daha çok sayfada.
    let mut margin_pages: HashMap<(bool, String), BTreeSet<usize>> = HashMap::new();
    let band = |page: &PageInput<'_>, rect: [f64; 4]| -> Option<bool> {
        let height = page.info.height.max(1.0);
        if rect[1] >= height * (1.0 - MARGIN_BAND) {
            Some(true)
        } else if rect[3] <= height * MARGIN_BAND {
            Some(false)
        } else {
            None
        }
    };
    let paragraph_text = |text: &PageText, members: &[usize]| -> String {
        members
            .iter()
            .filter_map(|&index| text.layout.blocks.get(index))
            .map(|block| block.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };
    for (page_index, (page, text)) in pages.iter().zip(&texts).enumerate() {
        for (members, _) in &text.paragraphs {
            if let Some(top) = band(page, rect_of_blocks(&text.layout.blocks, members)) {
                let key = margin_key(&paragraph_text(text, members));
                if !key.is_empty() {
                    margin_pages
                        .entry((top, key))
                        .or_default()
                        .insert(page_index);
                }
            }
        }
    }

    // Başlık düzeyleri: belgedeki başlık puntoları büyükten küçüğe H1–H6.
    let mut heading_sizes: Vec<f64> = Vec::new();
    for text in &texts {
        for (members, level) in &text.paragraphs {
            if *level > 0 {
                let size = members
                    .iter()
                    .filter_map(|&index| text.layout.blocks.get(index))
                    .map(|block| block.size)
                    .fold(0.0, f64::max);
                heading_sizes.push(size);
            }
        }
    }
    heading_sizes.sort_by(|a, b| b.total_cmp(a));
    heading_sizes.dedup_by(|a, b| (*a - *b).abs() < 0.25);
    const HEADINGS: [&str; 6] = ["H1", "H2", "H3", "H4", "H5", "H6"];
    let heading_tag = |size: f64| -> &'static str {
        let rank = heading_sizes
            .iter()
            .position(|known| (known - size).abs() < 0.25)
            .unwrap_or(0);
        HEADINGS[rank.min(HEADINGS.len() - 1)]
    };

    let mut summary = Summary::default();
    let mut plans = Vec::with_capacity(pages.len());
    let mut element_count = 0usize;
    for (page_index, (page, text)) in pages.iter().zip(&texts).enumerate() {
        let objects = &page.info.objects;
        let mut roles: Vec<UnitRole> = vec![UnitRole::Artifact; objects.len()];
        for (index, role) in roles.iter_mut().enumerate() {
            if page.in_artifact.get(index).copied().unwrap_or(false) {
                *role = UnitRole::Keep;
                summary.kept_artifacts += 1;
            }
        }
        let has_text = text
            .layout
            .blocks
            .iter()
            .any(|block| !block.text.is_empty());
        let page_area = (page.info.width * page.info.height).max(1.0);

        // Öğe adayları ve okuma sırası anahtarları (ilk birim).
        let mut items: Vec<(usize, Item)> = Vec::new();
        let units_of = |members: &[usize]| -> Vec<usize> {
            let mut units: Vec<usize> = members
                .iter()
                .flat_map(|&block| text.layout.block_units[block].iter().copied())
                .collect();
            units.sort_unstable();
            units.dedup();
            units
        };
        // A unit belongs to one element only: the export's table detection may hand the same
        // band row to two neighbouring tables, and the first claim wins.
        let claim = |roles: &mut [UnitRole], units: Vec<usize>, element: usize| -> Vec<Node> {
            units
                .into_iter()
                .filter(|&unit| {
                    let free = roles[unit] == UnitRole::Artifact;
                    if free {
                        roles[unit] = UnitRole::Content(element);
                    }
                    free
                })
                .map(Node::Unit)
                .collect()
        };
        let mut paragraph_rects = Vec::new();
        for (members, level) in &text.paragraphs {
            let units = units_of(members);
            let Some(&first) = units.first() else {
                continue;
            };
            let rect = rect_of_blocks(&text.layout.blocks, members);
            let content = paragraph_text(text, members);
            let repeated = band(page, rect).is_some_and(|top| {
                margin_pages
                    .get(&(top, margin_key(&content)))
                    .is_some_and(|pages_with| pages_with.len() >= 2)
            });
            if (band(page, rect).is_some() && page_number_like(&content)) || repeated {
                // Üst/alt bilgi ve sayfa numaraları: Artifact (birimler zaten Artifact).
                continue;
            }
            paragraph_rects.push(rect);
            let heading = (*level > 0).then(|| {
                members
                    .iter()
                    .filter_map(|&index| text.layout.blocks.get(index))
                    .map(|block| block.size)
                    .fold(0.0, f64::max)
            });
            items.push((
                first,
                Item::Paragraph {
                    blocks: members.clone(),
                    heading,
                },
            ));
        }
        for table in &text.tables {
            let first = table.iter().flatten().flat_map(|cell| units_of(cell)).min();
            if let Some(first) = first {
                items.push((first, Item::Table(table.clone())));
            }
        }
        for (index, object) in objects.iter().enumerate() {
            if roles[index] == UnitRole::Keep {
                continue;
            }
            let tag = match object.kind {
                UnitKind::Image => {
                    let area = (object.rect[2] - object.rect[0]).max(0.0)
                        * (object.rect[3] - object.rect[1]).max(0.0);
                    if has_text && area >= BACKGROUND_COVERAGE * page_area {
                        None
                    } else {
                        Some("Figure")
                    }
                }
                UnitKind::Form if object.form_has_image => Some("Figure"),
                UnitKind::Form if object.form_has_text => Some("P"),
                _ => None,
            };
            if let Some(tag) = tag {
                items.push((index, Item::Unit(index, tag)));
            }
        }
        items.sort_by_key(|(first, _)| *first);

        // Yan yana iki geniş paragraf: çok sütunlu sayfa.
        let wide = page.info.width * 0.15;
        let side_by_side = paragraph_rects.iter().enumerate().any(|(i, a)| {
            paragraph_rects.iter().skip(i + 1).any(|b| {
                a[2] - a[0] > wide
                    && b[2] - b[0] > wide
                    && a[3].min(b[3]) - a[1].max(b[1]) > 0.0
                    && (b[0] - a[2] > 10.0 || a[0] - b[2] > 10.0)
            })
        });
        if side_by_side {
            summary.multi_column_pages.push(page_index as u32);
        }

        // Öğeler.
        let mut elements: Vec<Element> = Vec::new();
        let mut roots = Vec::new();
        let add = |elements: &mut Vec<Element>, tag: &'static str, children: Vec<Node>| {
            elements.push(Element { tag, children });
            elements.len() - 1
        };
        let mut open_list: Option<usize> = None;
        // The open list's last body and the left edge of its text, for continuation lines.
        let mut last_body: Option<(usize, [f64; 4])> = None;
        for (_, item) in items {
            match item {
                Item::Paragraph { blocks, heading } => {
                    let rect = rect_of_blocks(&text.layout.blocks, &blocks);
                    let first_text_for_label = blocks
                        .first()
                        .and_then(|&index| text.layout.blocks.get(index))
                        .map_or("", |block| block.text.as_str());
                    if let (Some((body, body_rect)), None, None) =
                        (last_body, heading, list_label(first_text_for_label))
                    {
                        let size = blocks
                            .iter()
                            .filter_map(|&index| text.layout.blocks.get(index))
                            .map(|block| block.size)
                            .fold(1.0, f64::max);
                        let indented = rect[0] >= body_rect[0] - 0.5 * size;
                        let close = body_rect[1] - rect[3] <= 1.5 * size;
                        if open_list.is_some() && indented && close {
                            let units = units_of(&blocks);
                            let mut nodes = claim(&mut roles, units, body);
                            elements[body].children.append(&mut nodes);
                            last_body = Some((body, union(body_rect, rect)));
                            continue;
                        }
                    }
                    let first_text = blocks
                        .first()
                        .and_then(|&index| text.layout.blocks.get(index))
                        .map_or("", |block| block.text.as_str());
                    let label = if heading.is_none() {
                        list_label(first_text)
                    } else {
                        None
                    };
                    if let Some(label_end) = label {
                        let list = match open_list {
                            Some(list) => list,
                            None => {
                                let list = add(&mut elements, "L", Vec::new());
                                roots.push(list);
                                open_list = Some(list);
                                list
                            }
                        };
                        // The label is its own element only when it is its own block.
                        let label_alone = first_text.trim().len() <= label_end;
                        let mut item_children = Vec::new();
                        let body_blocks = if label_alone && blocks.len() > 1 {
                            let units = units_of(&blocks[..1]);
                            let lbl = add(&mut elements, "Lbl", Vec::new());
                            elements[lbl].children = claim(&mut roles, units, lbl);
                            item_children.push(Node::Element(lbl));
                            &blocks[1..]
                        } else {
                            &blocks[..]
                        };
                        let units = units_of(body_blocks);
                        let body_rect = rect_of_blocks(&text.layout.blocks, body_blocks);
                        let lbody = add(&mut elements, "LBody", Vec::new());
                        elements[lbody].children = claim(&mut roles, units, lbody);
                        item_children.push(Node::Element(lbody));
                        let li = add(&mut elements, "LI", item_children);
                        elements[list].children.push(Node::Element(li));
                        last_body = Some((lbody, body_rect));
                        continue;
                    }
                    open_list = None;
                    last_body = None;
                    let tag = heading.map_or("P", heading_tag);
                    let units = units_of(&blocks);
                    let element = add(&mut elements, tag, Vec::new());
                    elements[element].children = claim(&mut roles, units, element);
                    roots.push(element);
                }
                Item::Table(rows) => {
                    open_list = None;
                    last_body = None;
                    let header = rows.len() > 1
                        && rows.first().is_some_and(|row| {
                            row.iter()
                                .flatten()
                                .all(|&block| text.layout.blocks[block].bold)
                                && row.iter().any(|cell| !cell.is_empty())
                        })
                        && rows
                            .iter()
                            .skip(1)
                            .flatten()
                            .flatten()
                            .any(|&block| !text.layout.blocks[block].bold);
                    let mut row_nodes = Vec::new();
                    for (row_index, row) in rows.iter().enumerate() {
                        let mut cells = Vec::new();
                        for cell in row {
                            let tag = if header && row_index == 0 { "TH" } else { "TD" };
                            let units = units_of(cell);
                            let element = add(&mut elements, tag, Vec::new());
                            elements[element].children = claim(&mut roles, units, element);
                            cells.push(Node::Element(element));
                        }
                        row_nodes.push(Node::Element(add(&mut elements, "TR", cells)));
                    }
                    roots.push(add(&mut elements, "Table", row_nodes));
                }
                Item::Unit(unit, tag) => {
                    open_list = None;
                    last_body = None;
                    let element = add(&mut elements, tag, vec![Node::Unit(unit)]);
                    roles[unit] = UnitRole::Content(element);
                    roots.push(element);
                }
            }
        }

        // Boş metin nesneleri (sözcük arası boşluklar) önceki metnin öğesine katılır.
        let mut previous: Option<usize> = None;
        for (index, object) in objects.iter().enumerate() {
            if object.kind != UnitKind::Text || roles[index] == UnitRole::Keep {
                continue;
            }
            match roles[index] {
                UnitRole::Content(element) => previous = Some(element),
                UnitRole::Artifact => {
                    let blank = object
                        .text
                        .as_ref()
                        .is_some_and(|text| is_blank(&text.text));
                    if let (true, Some(element)) = (blank, previous) {
                        roles[index] = UnitRole::Content(element);
                        let children = &mut elements[element].children;
                        children.push(Node::Unit(index));
                        children.sort_by_key(|node| match node {
                            Node::Unit(unit) => *unit,
                            Node::Element(_) => usize::MAX,
                        });
                    }
                }
                UnitRole::Keep => {}
            }
        }

        element_count = element_count.saturating_add(elements.len());
        if element_count > MAX_ELEMENTS {
            return Err(format!("Belge {MAX_ELEMENTS} yapı öğesi sınırını aşıyor"));
        }
        for element in &elements {
            *summary.tags.entry(element.tag).or_default() += 1;
        }
        summary.artifacts += roles
            .iter()
            .filter(|role| **role == UnitRole::Artifact)
            .count();
        plans.push(PagePlan {
            elements,
            roots,
            units: roles,
        });
    }
    Ok((plans, summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a11y_tagging::analysis::{ObjectInfo, TextInfo};

    fn text(value: &str, x: f64, y: f64, size: f64, invisible: bool) -> ObjectInfo {
        ObjectInfo {
            kind: UnitKind::Text,
            rect: [x, y, x + value.len() as f64 * size * 0.5, y + size],
            text: Some(TextInfo {
                text: value.to_string(),
                style: Style {
                    size,
                    bold: false,
                    italic: false,
                    color: [0.0; 3],
                    rotation: 0.0,
                },
                invisible,
            }),
            form_has_text: false,
            form_has_image: false,
        }
    }

    fn page(objects: Vec<ObjectInfo>) -> PageInfo {
        PageInfo {
            width: 612.0,
            height: 792.0,
            objects,
        }
    }

    fn plan_of(pages: &[PageInfo]) -> (Vec<PagePlan>, Summary) {
        let flags: Vec<Vec<bool>> = pages
            .iter()
            .map(|page| vec![false; page.objects.len()])
            .collect();
        let inputs: Vec<PageInput<'_>> = pages
            .iter()
            .zip(&flags)
            .map(|(info, in_artifact)| PageInput { info, in_artifact })
            .collect();
        plan(&inputs).unwrap()
    }

    fn tags(plan: &PagePlan) -> Vec<&'static str> {
        plan.roots
            .iter()
            .map(|&root| plan.elements[root].tag)
            .collect()
    }

    #[test]
    fn bullet_lines_are_items_and_their_continuation_lines_stay_with_them() {
        let pages = [page(vec![
            text(
                "A paragraph before the list that is long enough.",
                72.0,
                700.0,
                11.0,
                false,
            ),
            text("• First item", 72.0, 680.0, 11.0, false),
            text("• Second item that wraps onto", 72.0, 666.0, 11.0, false),
            text("a continuation line", 84.0, 652.0, 11.0, false),
            text(
                "Another paragraph after a gap, long enough to be body text.",
                72.0,
                600.0,
                11.0,
                false,
            ),
        ])];
        let (plans, _) = plan_of(&pages);
        let plan = &plans[0];
        assert_eq!(tags(plan), vec!["P", "L", "P"]);
        let list = &plan.elements[plan.roots[1]];
        assert_eq!(list.children.len(), 2);
        let Node::Element(second) = list.children[1] else {
            panic!()
        };
        let Node::Element(body) = plan.elements[second].children[0] else {
            panic!()
        };
        assert_eq!(plan.elements[body].tag, "LBody");
        assert_eq!(
            plan.elements[body].children,
            vec![Node::Unit(2), Node::Unit(3)]
        );
        // Every unit has exactly one role.
        assert!(plan
            .units
            .iter()
            .all(|role| matches!(role, UnitRole::Content(_))));
    }

    #[test]
    fn repeated_headers_and_page_numbers_are_artifacts() {
        let pages: Vec<PageInfo> = (1..=2)
            .map(|number| {
                page(vec![
                    text("Quarterly Fixture Report", 72.0, 770.0, 9.0, false),
                    text(
                        "Body text that is the real content of this page.",
                        72.0,
                        600.0,
                        11.0,
                        false,
                    ),
                    text(&number.to_string(), 300.0, 20.0, 9.0, false),
                ])
            })
            .collect();
        let (plans, summary) = plan_of(&pages);
        for plan in &plans {
            assert_eq!(plan.units[0], UnitRole::Artifact);
            assert!(matches!(plan.units[1], UnitRole::Content(_)));
            assert_eq!(plan.units[2], UnitRole::Artifact);
        }
        assert_eq!(summary.artifacts, 4);
        // A one-off top line on a single page is content.
        let (single, _) = plan_of(&pages[..1]);
        assert!(matches!(single[0].units[0], UnitRole::Content(_)));
        assert_eq!(single[0].units[2], UnitRole::Artifact);
    }

    #[test]
    fn invisible_ocr_text_is_plain_text_without_headings() {
        let pages = [page(vec![
            text("BIG", 72.0, 700.0, 30.0, true),
            text("small words", 72.0, 650.0, 10.0, true),
        ])];
        let (plans, _) = plan_of(&pages);
        assert_eq!(tags(&plans[0]), vec!["P", "P"]);
    }

    #[test]
    fn side_by_side_columns_are_reported_for_review() {
        let pages = [page(vec![
            text(
                "Left column text that is fairly wide",
                72.0,
                700.0,
                11.0,
                false,
            ),
            text(
                "Right column text that is fairly wide",
                330.0,
                700.0,
                11.0,
                false,
            ),
        ])];
        let (_, summary) = plan_of(&pages);
        assert_eq!(summary.multi_column_pages, vec![0]);
    }

    #[test]
    fn list_labels_need_a_marker_and_a_space() {
        assert_eq!(list_label("• Item"), Some(3));
        assert_eq!(list_label("•"), Some(3));
        assert_eq!(list_label("12. Numbered"), Some(3));
        assert_eq!(list_label("a) Letter"), Some(2));
        assert_eq!(list_label("2024. yılında"), None);
        assert_eq!(list_label("1.5 million"), None);
        assert_eq!(list_label("Ordinary text"), None);
        assert_eq!(list_label("-5 degrees"), None);
    }

    #[test]
    fn page_numbers_are_recognised() {
        for text in ["12", "- 12 -", "Sayfa 3", "Page 3 of 9", "3 / 9"] {
            assert!(page_number_like(text), "{text}");
        }
        for text in ["Chapter 3", "2026 Annual Report", "1 2 3"] {
            assert!(!page_number_like(text), "{text}");
        }
    }

    #[test]
    fn margin_keys_ignore_digits() {
        assert_eq!(
            margin_key("Report — page 3"),
            margin_key("Report — page 14")
        );
    }
}
