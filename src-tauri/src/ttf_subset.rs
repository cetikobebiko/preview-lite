//! Pure-Rust TrueType (TTF) subsetter for embedded page-mark fonts.
//!
//! Takes a TrueType font containing `glyf`/`loca` outlines and the exact set of
//! Unicode scalar values to render, and emits a compact, spec-compliant subset
//! TTF containing only `.notdef` (GID 0), the mapped glyphs, and their
//! recursively resolved composite glyph components.
//!
//! Any unsupported outline format (e.g. CFF/OTF `OTTO`, TrueType Collection
//! `ttcf`) or malformed/truncated table returns a typed [`SubsetError`] without
//! panicking so callers can gracefully fall back to the original font bytes.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

/// Maximum input font size accepted by the subsetter (64 MiB).
const MAX_INPUT_FONT_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of SFNT tables accepted in a single font.
const MAX_TABLES: u16 = 256;
/// Maximum nesting depth for TrueType composite glyphs.
const MAX_COMPOSITE_DEPTH: usize = 32;
/// Maximum number of components allowed inside a single composite glyph.
const MAX_COMPONENTS_PER_GLYPH: usize = 256;
/// Maximum number of groups accepted in a `cmap` format 12 subtable.
const MAX_CMAP_FORMAT12_GROUPS: u32 = 1_000_000;

/// SFNT magic values.
const SFNT_TRUETYPE: u32 = 0x0001_0000;
const SFNT_APPLE_TRUE: u32 = u32::from_be_bytes(*b"true");
const SFNT_CFF_OTTO: u32 = u32::from_be_bytes(*b"OTTO");
const SFNT_TTC_TTCF: u32 = u32::from_be_bytes(*b"ttcf");

/// OpenType `head.checkSumAdjustment` magic constant (`0xB1B0AFBA`).
const HEAD_CHECKSUM_MAGIC: u32 = 0xB1B0_AFBA;

/// TrueType composite glyph component flags.
const COMP_ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const COMP_WE_HAVE_A_SCALE: u16 = 0x0008;
const COMP_MORE_COMPONENTS: u16 = 0x0020;
const COMP_WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const COMP_WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;

/// Errors returned when a font cannot be safely subsetted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubsetError {
    InputTooSmall,
    InputTooLarge,
    UnsupportedFormat(&'static str),
    MissingTable(&'static str),
    MalformedTable(&'static str),
    CompositeCycleOrDepth,
    GlyphIndexOutOfBounds,
    TooManySegments,
}

impl fmt::Display for SubsetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InputTooSmall => write!(f, "font input is too small"),
            Self::InputTooLarge => write!(f, "font input exceeds maximum allowed size"),
            Self::UnsupportedFormat(reason) => write!(f, "unsupported font format: {reason}"),
            Self::MissingTable(tag) => write!(f, "missing required TrueType table: {tag}"),
            Self::MalformedTable(reason) => write!(f, "malformed TrueType table: {reason}"),
            Self::CompositeCycleOrDepth => {
                write!(f, "composite glyph cycle or maximum nesting depth exceeded")
            }
            Self::GlyphIndexOutOfBounds => write!(f, "glyph index out of bounds"),
            Self::TooManySegments => write!(f, "cmap format 4 segment limit exceeded"),
        }
    }
}

impl std::error::Error for SubsetError {}

// ---------------------------------------------------------------------------
// Safe big-endian readers
// ---------------------------------------------------------------------------

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes: [u8; 2] = data.get(offset..end)?.try_into().ok()?;
    Some(u16::from_be_bytes(bytes))
}

fn read_i16(data: &[u8], offset: usize) -> Option<i16> {
    read_u16(data, offset).map(|v| v as i16)
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes: [u8; 4] = data.get(offset..end)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_slice(data: &[u8], offset: usize, len: usize) -> Option<&[u8]> {
    let end = offset.checked_add(len)?;
    data.get(offset..end)
}

// ---------------------------------------------------------------------------
// SFNT directory parsing
// ---------------------------------------------------------------------------

fn parse_sfnt_tables(font_bytes: &[u8]) -> Result<BTreeMap<[u8; 4], &[u8]>, SubsetError> {
    if font_bytes.len() < 12 {
        return Err(SubsetError::InputTooSmall);
    }
    if font_bytes.len() > MAX_INPUT_FONT_BYTES {
        return Err(SubsetError::InputTooLarge);
    }

    let sfnt_version = read_u32(font_bytes, 0).ok_or(SubsetError::InputTooSmall)?;
    match sfnt_version {
        SFNT_TRUETYPE | SFNT_APPLE_TRUE => {}
        SFNT_CFF_OTTO => return Err(SubsetError::UnsupportedFormat("CFF/OTF outlines")),
        SFNT_TTC_TTCF => return Err(SubsetError::UnsupportedFormat("TrueType Collection (TTC)")),
        _ => return Err(SubsetError::UnsupportedFormat("unknown sfnt version")),
    }

    let num_tables = read_u16(font_bytes, 4).ok_or(SubsetError::InputTooSmall)?;
    if num_tables == 0 || num_tables > MAX_TABLES {
        return Err(SubsetError::MalformedTable("invalid SFNT numTables"));
    }

    let dir_bytes = (num_tables as usize)
        .checked_mul(16)
        .and_then(|n| n.checked_add(12))
        .ok_or(SubsetError::MalformedTable("table directory overflow"))?;
    if dir_bytes > font_bytes.len() {
        return Err(SubsetError::MalformedTable("truncated table directory"));
    }

    let mut tables = BTreeMap::new();
    for i in 0..num_tables as usize {
        let rec = 12 + i * 16;
        let tag_slice = font_bytes
            .get(rec..rec + 4)
            .ok_or(SubsetError::MalformedTable("table directory entry"))?;
        let tag: [u8; 4] = tag_slice
            .try_into()
            .map_err(|_| SubsetError::MalformedTable("table tag"))?;
        let offset = read_u32(font_bytes, rec + 8)
            .ok_or(SubsetError::MalformedTable("table offset"))? as usize;
        let length = read_u32(font_bytes, rec + 12)
            .ok_or(SubsetError::MalformedTable("table length"))? as usize;
        let slice = read_slice(font_bytes, offset, length)
            .ok_or(SubsetError::MalformedTable("table range out of bounds"))?;
        if tables.insert(tag, slice).is_some() {
            return Err(SubsetError::MalformedTable("duplicate table tag"));
        }
    }

    if tables.contains_key(b"CFF ") || tables.contains_key(b"CFF2") {
        return Err(SubsetError::UnsupportedFormat("CFF outlines"));
    }

    Ok(tables)
}

// ---------------------------------------------------------------------------
// Source cmap parsing (Format 4 and Format 12)
// ---------------------------------------------------------------------------

enum ParsedCmap<'a> {
    Format4 {
        subtable: &'a [u8],
        seg_count: usize,
        end_code_off: usize,
        start_code_off: usize,
        id_delta_off: usize,
        id_range_offset_off: usize,
    },
    Format12 {
        groups: Vec<(u32, u32, u32)>,
    },
}

impl<'a> ParsedCmap<'a> {
    fn parse(cmap: &'a [u8], num_glyphs: u16) -> Result<Self, SubsetError> {
        let version = read_u16(cmap, 0).ok_or(SubsetError::MalformedTable("cmap header"))?;
        if version != 0 {
            return Err(SubsetError::MalformedTable("unsupported cmap version"));
        }
        let num_subtables =
            read_u16(cmap, 2).ok_or(SubsetError::MalformedTable("cmap numTables"))? as usize;
        let records_end = num_subtables
            .checked_mul(8)
            .and_then(|n| n.checked_add(4))
            .ok_or(SubsetError::MalformedTable("cmap record overflow"))?;
        if records_end > cmap.len() {
            return Err(SubsetError::MalformedTable("truncated cmap header"));
        }

        // Collect candidate Unicode subtables ordered by preference:
        // priority 0: Format 12 Unicode full (Windows 3/10, Unicode 0/4, Unicode 0/6)
        // priority 1: Format 4 Unicode BMP (Windows 3/1, Unicode 0/3, Unicode 0/0..=2)
        let mut candidates: Vec<(u8, usize)> = Vec::new();
        for i in 0..num_subtables {
            let rec = 4 + i * 8;
            let platform_id =
                read_u16(cmap, rec).ok_or(SubsetError::MalformedTable("cmap platformID"))?;
            let encoding_id =
                read_u16(cmap, rec + 2).ok_or(SubsetError::MalformedTable("cmap encodingID"))?;
            let offset =
                read_u32(cmap, rec + 4).ok_or(SubsetError::MalformedTable("cmap offset"))? as usize;
            let Some(format) = read_u16(cmap, offset) else {
                continue;
            };
            let priority = match (platform_id, encoding_id, format) {
                (3, 10, 12) => Some(0),
                (0, 4 | 6, 12) => Some(1),
                (3, 1, 4) => Some(2),
                (0, 3, 4) => Some(3),
                (0, 0..=2, 4) => Some(4),
                _ => None,
            };
            if let Some(p) = priority {
                candidates.push((p, offset));
            }
        }
        candidates.sort_by_key(|&(p, _)| p);

        for (_, offset) in candidates {
            let Some(sub) = cmap.get(offset..) else {
                continue;
            };
            let Some(format) = read_u16(sub, 0) else {
                continue;
            };
            match format {
                12 => {
                    if let Ok(parsed) = Self::parse_format12(sub, num_glyphs) {
                        return Ok(parsed);
                    }
                }
                4 => {
                    if let Ok(parsed) = Self::parse_format4(sub) {
                        return Ok(parsed);
                    }
                }
                _ => {}
            }
        }

        Err(SubsetError::MalformedTable("no supported Unicode cmap"))
    }

    fn parse_format4(sub: &'a [u8]) -> Result<Self, SubsetError> {
        let length = read_u16(sub, 2).ok_or(SubsetError::MalformedTable("cmap4 length"))? as usize;
        if length < 16 || length > sub.len() {
            return Err(SubsetError::MalformedTable("cmap4 invalid length"));
        }
        let subtable = &sub[..length];
        let seg_count_x2 =
            read_u16(subtable, 6).ok_or(SubsetError::MalformedTable("cmap4 segCountX2"))? as usize;
        if seg_count_x2 < 2 || !seg_count_x2.is_multiple_of(2) {
            return Err(SubsetError::MalformedTable("cmap4 invalid segCountX2"));
        }
        let seg_count = seg_count_x2 / 2;
        let end_code_off = 14usize;
        let start_code_off = end_code_off
            .checked_add(seg_count_x2)
            .and_then(|v| v.checked_add(2))
            .ok_or(SubsetError::MalformedTable("cmap4 layout overflow"))?;
        let id_delta_off = start_code_off
            .checked_add(seg_count_x2)
            .ok_or(SubsetError::MalformedTable("cmap4 layout overflow"))?;
        let id_range_offset_off = id_delta_off
            .checked_add(seg_count_x2)
            .ok_or(SubsetError::MalformedTable("cmap4 layout overflow"))?;
        let min_end = id_range_offset_off
            .checked_add(seg_count_x2)
            .ok_or(SubsetError::MalformedTable("cmap4 layout overflow"))?;
        if min_end > subtable.len() {
            return Err(SubsetError::MalformedTable("cmap4 truncated arrays"));
        }

        // Basic segment monotonicity / validity check.
        for i in 0..seg_count {
            let end_code = read_u16(subtable, end_code_off + i * 2)
                .ok_or(SubsetError::MalformedTable("cmap4 endCode"))?;
            let start_code = read_u16(subtable, start_code_off + i * 2)
                .ok_or(SubsetError::MalformedTable("cmap4 startCode"))?;
            if start_code > end_code {
                return Err(SubsetError::MalformedTable("cmap4 inverted segment"));
            }
        }

        Ok(Self::Format4 {
            subtable,
            seg_count,
            end_code_off,
            start_code_off,
            id_delta_off,
            id_range_offset_off,
        })
    }

    fn parse_format12(sub: &'a [u8], num_glyphs: u16) -> Result<Self, SubsetError> {
        let length = read_u32(sub, 4).ok_or(SubsetError::MalformedTable("cmap12 length"))? as usize;
        if length < 16 || length > sub.len() {
            return Err(SubsetError::MalformedTable("cmap12 invalid length"));
        }
        let subtable = &sub[..length];
        let num_groups =
            read_u32(subtable, 12).ok_or(SubsetError::MalformedTable("cmap12 numGroups"))?;
        if num_groups > MAX_CMAP_FORMAT12_GROUPS {
            return Err(SubsetError::MalformedTable("cmap12 too many groups"));
        }
        let required = (num_groups as usize)
            .checked_mul(12)
            .and_then(|n| n.checked_add(16))
            .ok_or(SubsetError::MalformedTable("cmap12 overflow"))?;
        if required > subtable.len() {
            return Err(SubsetError::MalformedTable("cmap12 truncated groups"));
        }

        let mut groups = Vec::with_capacity(num_groups as usize);
        let mut prev_end: Option<u32> = None;
        for i in 0..num_groups as usize {
            let off = 16 + i * 12;
            let start = read_u32(subtable, off)
                .ok_or(SubsetError::MalformedTable("cmap12 startCharCode"))?;
            let end = read_u32(subtable, off + 4)
                .ok_or(SubsetError::MalformedTable("cmap12 endCharCode"))?;
            let start_gid = read_u32(subtable, off + 8)
                .ok_or(SubsetError::MalformedTable("cmap12 startGlyphID"))?;
            if start > end {
                return Err(SubsetError::MalformedTable("cmap12 inverted group"));
            }
            if let Some(pe) = prev_end {
                if start <= pe {
                    return Err(SubsetError::MalformedTable("cmap12 unsorted/overlapping"));
                }
            }
            let span = end - start;
            if start_gid.saturating_add(span) >= u32::from(num_glyphs) {
                // Keep validation strict: out-of-range glyph IDs indicate corruption.
                // (Wait: some fonts may have end=start with start_gid=0; that's < num_glyphs.)
                return Err(SubsetError::GlyphIndexOutOfBounds);
            }
            prev_end = Some(end);
            groups.push((start, end, start_gid));
        }

        Ok(Self::Format12 { groups })
    }

    fn lookup(&self, cp: u32, num_glyphs: u16) -> Result<Option<u16>, SubsetError> {
        match self {
            Self::Format4 {
                subtable,
                seg_count,
                end_code_off,
                start_code_off,
                id_delta_off,
                id_range_offset_off,
            } => {
                if cp > 0xFFFF {
                    return Ok(None);
                }
                let cp16 = cp as u16;
                for i in 0..*seg_count {
                    let end_code = read_u16(subtable, end_code_off + i * 2)
                        .ok_or(SubsetError::MalformedTable("cmap4 endCode"))?;
                    if end_code < cp16 {
                        continue;
                    }
                    let start_code = read_u16(subtable, start_code_off + i * 2)
                        .ok_or(SubsetError::MalformedTable("cmap4 startCode"))?;
                    if cp16 < start_code {
                        return Ok(None);
                    }
                    let id_delta = read_i16(subtable, id_delta_off + i * 2)
                        .ok_or(SubsetError::MalformedTable("cmap4 idDelta"))?;
                    let ro_pos = id_range_offset_off + i * 2;
                    let id_range_offset = read_u16(subtable, ro_pos)
                        .ok_or(SubsetError::MalformedTable("cmap4 idRangeOffset"))?;
                    let gid = if id_range_offset == 0 {
                        cp16.wrapping_add(id_delta as u16)
                    } else {
                        let glyph_off = ro_pos
                            .checked_add(id_range_offset as usize)
                            .and_then(|v| v.checked_add((cp16 - start_code) as usize * 2))
                            .ok_or(SubsetError::MalformedTable("cmap4 glyphIdArray overflow"))?;
                        let glyph_index = read_u16(subtable, glyph_off)
                            .ok_or(SubsetError::MalformedTable("cmap4 glyphIdArray bounds"))?;
                        if glyph_index == 0 {
                            0
                        } else {
                            glyph_index.wrapping_add(id_delta as u16)
                        }
                    };
                    if gid == 0 {
                        return Ok(None);
                    }
                    if gid >= num_glyphs {
                        return Err(SubsetError::GlyphIndexOutOfBounds);
                    }
                    return Ok(Some(gid));
                }
                Ok(None)
            }
            Self::Format12 { groups } => {
                let idx = groups.partition_point(|&(_, end, _)| end < cp);
                if let Some(&(start, end, start_gid)) = groups.get(idx) {
                    if cp >= start && cp <= end {
                        let gid = start_gid
                            .checked_add(cp - start)
                            .ok_or(SubsetError::GlyphIndexOutOfBounds)?;
                        if gid == 0 {
                            return Ok(None);
                        }
                        let gid16 =
                            u16::try_from(gid).map_err(|_| SubsetError::GlyphIndexOutOfBounds)?;
                        if gid16 >= num_glyphs {
                            return Err(SubsetError::GlyphIndexOutOfBounds);
                        }
                        return Ok(Some(gid16));
                    }
                }
                Ok(None)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `loca` & `glyf` helpers + composite glyph parsing
// ---------------------------------------------------------------------------

struct LocaTable<'a> {
    data: &'a [u8],
    is_long: bool,
    num_glyphs: u16,
}

impl<'a> LocaTable<'a> {
    fn parse(
        data: &'a [u8],
        index_to_loc_format: i16,
        num_glyphs: u16,
    ) -> Result<Self, SubsetError> {
        let is_long = match index_to_loc_format {
            0 => false,
            1 => true,
            _ => return Err(SubsetError::MalformedTable("head.indexToLocFormat")),
        };
        let entries = num_glyphs as usize + 1;
        let entry_size = if is_long { 4 } else { 2 };
        let required = entries
            .checked_mul(entry_size)
            .ok_or(SubsetError::MalformedTable("loca size overflow"))?;
        if data.len() < required {
            return Err(SubsetError::MalformedTable("truncated loca table"));
        }
        Ok(Self {
            data,
            is_long,
            num_glyphs,
        })
    }

    fn offset(&self, index: usize) -> Result<usize, SubsetError> {
        if index > self.num_glyphs as usize {
            return Err(SubsetError::GlyphIndexOutOfBounds);
        }
        if self.is_long {
            let off = read_u32(self.data, index * 4)
                .ok_or(SubsetError::MalformedTable("loca long entry"))?;
            Ok(off as usize)
        } else {
            let half = read_u16(self.data, index * 2)
                .ok_or(SubsetError::MalformedTable("loca short entry"))?;
            Ok((half as usize) * 2)
        }
    }

    fn glyph_slice<'g>(&self, glyf: &'g [u8], gid: u16) -> Result<&'g [u8], SubsetError> {
        if gid >= self.num_glyphs {
            return Err(SubsetError::GlyphIndexOutOfBounds);
        }
        let start = self.offset(gid as usize)?;
        let end = self.offset(gid as usize + 1)?;
        if start > end || end > glyf.len() {
            return Err(SubsetError::MalformedTable("loca range outside glyf"));
        }
        Ok(&glyf[start..end])
    }
}

/// Parses component `(gid_byte_offset, component_gid)` pairs from a composite glyph.
/// Returns an empty `Vec` for empty or simple glyphs.
fn parse_composite_components(glyph_data: &[u8]) -> Result<Vec<(usize, u16)>, SubsetError> {
    if glyph_data.is_empty() {
        return Ok(Vec::new());
    }
    if glyph_data.len() < 10 {
        return Err(SubsetError::MalformedTable("truncated glyf record header"));
    }
    let number_of_contours =
        read_i16(glyph_data, 0).ok_or(SubsetError::MalformedTable("glyf numberOfContours"))?;
    if number_of_contours >= 0 {
        return Ok(Vec::new());
    }

    let mut components = Vec::new();
    let mut pos = 10usize;
    loop {
        if components.len() >= MAX_COMPONENTS_PER_GLYPH {
            return Err(SubsetError::MalformedTable("too many composite components"));
        }
        let flags = read_u16(glyph_data, pos)
            .ok_or(SubsetError::MalformedTable("truncated composite flags"))?;
        let gid_offset = pos + 2;
        let comp_gid = read_u16(glyph_data, gid_offset).ok_or(SubsetError::MalformedTable(
            "truncated composite glyphIndex",
        ))?;
        components.push((gid_offset, comp_gid));

        pos = pos
            .checked_add(4)
            .ok_or(SubsetError::MalformedTable("composite offset overflow"))?;

        let arg_bytes = if (flags & COMP_ARG_1_AND_2_ARE_WORDS) != 0 {
            4usize
        } else {
            2usize
        };
        let scale_bits = flags
            & (COMP_WE_HAVE_A_SCALE | COMP_WE_HAVE_AN_X_AND_Y_SCALE | COMP_WE_HAVE_A_TWO_BY_TWO);
        let transform_bytes = match scale_bits {
            0 => 0usize,
            COMP_WE_HAVE_A_SCALE => 2usize,
            COMP_WE_HAVE_AN_X_AND_Y_SCALE => 4usize,
            COMP_WE_HAVE_A_TWO_BY_TWO => 8usize,
            _ => {
                return Err(SubsetError::MalformedTable(
                    "conflicting composite scale flags",
                ))
            }
        };

        pos = pos
            .checked_add(arg_bytes)
            .and_then(|v| v.checked_add(transform_bytes))
            .ok_or(SubsetError::MalformedTable("composite component overflow"))?;
        if pos > glyph_data.len() {
            return Err(SubsetError::MalformedTable("truncated composite component"));
        }

        if (flags & COMP_MORE_COMPONENTS) == 0 {
            break;
        }
    }

    Ok(components)
}

fn collect_glyph_closure(
    gid: u16,
    depth: usize,
    loca: &LocaTable<'_>,
    glyf: &[u8],
    in_stack: &mut BTreeSet<u16>,
    kept: &mut BTreeSet<u16>,
) -> Result<(), SubsetError> {
    if gid >= loca.num_glyphs {
        return Err(SubsetError::GlyphIndexOutOfBounds);
    }
    if in_stack.contains(&gid) {
        return Err(SubsetError::CompositeCycleOrDepth);
    }
    if kept.contains(&gid) {
        return Ok(());
    }
    if depth > MAX_COMPOSITE_DEPTH {
        return Err(SubsetError::CompositeCycleOrDepth);
    }

    let glyph_data = loca.glyph_slice(glyf, gid)?;
    let components = parse_composite_components(glyph_data)?;

    in_stack.insert(gid);
    for (_, comp_gid) in components {
        collect_glyph_closure(comp_gid, depth + 1, loca, glyf, in_stack, kept)?;
    }
    in_stack.remove(&gid);
    kept.insert(gid);
    Ok(())
}

// ---------------------------------------------------------------------------
// `hmtx` reading
// ---------------------------------------------------------------------------

struct HmtxTable<'a> {
    data: &'a [u8],
    num_hmetrics: u16,
    num_glyphs: u16,
}

impl<'a> HmtxTable<'a> {
    fn parse(data: &'a [u8], num_hmetrics: u16, num_glyphs: u16) -> Result<Self, SubsetError> {
        if num_hmetrics == 0 || num_hmetrics > num_glyphs {
            return Err(SubsetError::MalformedTable("hhea.numberOfHMetrics"));
        }
        let required = (num_hmetrics as usize)
            .checked_mul(4)
            .and_then(|v| v.checked_add((num_glyphs - num_hmetrics) as usize * 2))
            .ok_or(SubsetError::MalformedTable("hmtx size overflow"))?;
        if data.len() < required {
            return Err(SubsetError::MalformedTable("truncated hmtx table"));
        }
        Ok(Self {
            data,
            num_hmetrics,
            num_glyphs,
        })
    }

    fn metric(&self, gid: u16) -> Result<(u16, i16), SubsetError> {
        if gid >= self.num_glyphs {
            return Err(SubsetError::GlyphIndexOutOfBounds);
        }
        if gid < self.num_hmetrics {
            let off = gid as usize * 4;
            let aw = read_u16(self.data, off).ok_or(SubsetError::MalformedTable("hmtx aw"))?;
            let lsb =
                read_i16(self.data, off + 2).ok_or(SubsetError::MalformedTable("hmtx lsb"))?;
            Ok((aw, lsb))
        } else {
            let last_aw_off = (self.num_hmetrics as usize - 1) * 4;
            let aw = read_u16(self.data, last_aw_off)
                .ok_or(SubsetError::MalformedTable("hmtx last aw"))?;
            let lsb_off = (self.num_hmetrics as usize) * 4 + (gid - self.num_hmetrics) as usize * 2;
            let lsb =
                read_i16(self.data, lsb_off).ok_or(SubsetError::MalformedTable("hmtx tail lsb"))?;
            Ok((aw, lsb))
        }
    }
}

// ---------------------------------------------------------------------------
// Output table builders
// ---------------------------------------------------------------------------

fn build_cmap(cp_to_new_gid: &BTreeMap<u32, u16>) -> Result<Vec<u8>, SubsetError> {
    let f4 = build_cmap_format4(cp_to_new_gid)?;
    let needs_f12 = cp_to_new_gid.keys().any(|&cp| cp >= 0xFFFF);

    let mut out = Vec::new();
    // cmap header: version = 0
    out.extend_from_slice(&0u16.to_be_bytes());
    if !needs_f12 {
        // 2 encoding records: (0, 3) Unicode BMP and (3, 1) Windows Unicode BMP
        out.extend_from_slice(&2u16.to_be_bytes());
        let f4_offset = 4u32 + 2 * 8;
        // (platformID=0, encodingID=3)
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&3u16.to_be_bytes());
        out.extend_from_slice(&f4_offset.to_be_bytes());
        // (platformID=3, encodingID=1)
        out.extend_from_slice(&3u16.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&f4_offset.to_be_bytes());
        out.extend_from_slice(&f4);
    } else {
        let f12 = build_cmap_format12(cp_to_new_gid)?;
        // 4 encoding records sorted strictly by (platformID, encodingID):
        // (0, 3) -> Format 4, (0, 4) -> Format 12, (3, 1) -> Format 4, (3, 10) -> Format 12
        out.extend_from_slice(&4u16.to_be_bytes());
        let f4_offset = 4u32 + 4 * 8;
        let f4_pad = (4 - (f4.len() % 4)) % 4;
        let f12_offset = f4_offset
            .checked_add((f4.len() + f4_pad) as u32)
            .ok_or(SubsetError::TooManySegments)?;

        for &(pid, eid, off) in &[
            (0u16, 3u16, f4_offset),
            (0u16, 4u16, f12_offset),
            (3u16, 1u16, f4_offset),
            (3u16, 10u16, f12_offset),
        ] {
            out.extend_from_slice(&pid.to_be_bytes());
            out.extend_from_slice(&eid.to_be_bytes());
            out.extend_from_slice(&off.to_be_bytes());
        }
        out.extend_from_slice(&f4);
        out.resize(out.len() + f4_pad, 0);
        out.extend_from_slice(&f12);
    }

    Ok(out)
}

fn build_cmap_format4(cp_to_new_gid: &BTreeMap<u32, u16>) -> Result<Vec<u8>, SubsetError> {
    // Build segments where both codepoint and new_gid increment by 1, so idRangeOffset == 0
    // for every segment and no glyphIdArray is needed.
    struct Seg {
        start: u16,
        end: u16,
        id_delta: i16,
    }

    let mut segments: Vec<Seg> = Vec::new();
    let mut cur_start: Option<(u16, u16, u16)> = None; // (start_cp, end_cp, end_gid)

    for (&cp, &gid) in cp_to_new_gid {
        if cp >= 0xFFFF {
            break;
        }
        let cp16 = cp as u16;
        match cur_start {
            Some((s_cp, e_cp, e_gid))
                if e_cp.checked_add(1) == Some(cp16) && e_gid.checked_add(1) == Some(gid) =>
            {
                cur_start = Some((s_cp, cp16, gid));
            }
            Some((s_cp, e_cp, e_gid)) => {
                let s_gid = e_gid.wrapping_sub(e_cp - s_cp);
                segments.push(Seg {
                    start: s_cp,
                    end: e_cp,
                    id_delta: s_gid.wrapping_sub(s_cp) as i16,
                });
                cur_start = Some((cp16, cp16, gid));
            }
            None => {
                cur_start = Some((cp16, cp16, gid));
            }
        }
    }
    if let Some((s_cp, e_cp, e_gid)) = cur_start {
        let s_gid = e_gid.wrapping_sub(e_cp - s_cp);
        segments.push(Seg {
            start: s_cp,
            end: e_cp,
            id_delta: s_gid.wrapping_sub(s_cp) as i16,
        });
    }

    // Mandatory sentinel segment mapping 0xFFFF -> 0.
    segments.push(Seg {
        start: 0xFFFF,
        end: 0xFFFF,
        id_delta: 1,
    });

    let seg_count = u16::try_from(segments.len()).map_err(|_| SubsetError::TooManySegments)?;
    let seg_count_x2 = seg_count
        .checked_mul(2)
        .ok_or(SubsetError::TooManySegments)?;
    let length_usize = 16usize
        .checked_add(
            segments
                .len()
                .checked_mul(8)
                .ok_or(SubsetError::TooManySegments)?,
        )
        .ok_or(SubsetError::TooManySegments)?;
    let length = u16::try_from(length_usize).map_err(|_| SubsetError::TooManySegments)?;

    let entry_selector = 15u16 - seg_count.leading_zeros() as u16;
    let search_range = 2u16 << entry_selector;
    let range_shift = seg_count_x2 - search_range;

    let mut out = Vec::with_capacity(length_usize);
    out.extend_from_slice(&4u16.to_be_bytes()); // format
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // language
    out.extend_from_slice(&seg_count_x2.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    for seg in &segments {
        out.extend_from_slice(&seg.end.to_be_bytes());
    }
    out.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    for seg in &segments {
        out.extend_from_slice(&seg.start.to_be_bytes());
    }
    for seg in &segments {
        out.extend_from_slice(&seg.id_delta.to_be_bytes());
    }
    for _ in &segments {
        out.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset = 0
    }

    Ok(out)
}

fn build_cmap_format12(cp_to_new_gid: &BTreeMap<u32, u16>) -> Result<Vec<u8>, SubsetError> {
    let mut groups: Vec<(u32, u32, u32)> = Vec::new();
    for (&cp, &gid) in cp_to_new_gid {
        let gid32 = u32::from(gid);
        if let Some(last) = groups.last_mut() {
            let expected_cp = last.1.checked_add(1);
            let expected_gid = last.2.checked_add(last.1 - last.0 + 1);
            if expected_cp == Some(cp) && expected_gid == Some(gid32) {
                last.1 = cp;
                continue;
            }
        }
        groups.push((cp, cp, gid32));
    }

    let num_groups = u32::try_from(groups.len()).map_err(|_| SubsetError::TooManySegments)?;
    let length = 16u32
        .checked_add(
            num_groups
                .checked_mul(12)
                .ok_or(SubsetError::TooManySegments)?,
        )
        .ok_or(SubsetError::TooManySegments)?;

    let mut out = Vec::with_capacity(length as usize);
    out.extend_from_slice(&12u16.to_be_bytes()); // format
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // language
    out.extend_from_slice(&num_groups.to_be_bytes());
    for (start, end, start_gid) in groups {
        out.extend_from_slice(&start.to_be_bytes());
        out.extend_from_slice(&end.to_be_bytes());
        out.extend_from_slice(&start_gid.to_be_bytes());
    }
    Ok(out)
}

/// Builds a compact Format 3.0 `post` table (32 bytes), stripping glyph names while
/// preserving italic angle, underline metrics, and fixed-pitch flag.
fn build_post_v3(source_post: Option<&[u8]>) -> Vec<u8> {
    let mut out = vec![0u8; 32];
    // version 3.0 = 0x00030000
    out[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
    if let Some(src) = source_post {
        if let Some(metrics) = src.get(4..16) {
            out[4..16].copy_from_slice(metrics);
        }
    }
    out
}

/// Computes a deterministic 6-uppercase-ASCII-letter subset tag (`A..=Z`) from the
/// subsetted glyph IDs and Unicode codepoint mapping.
fn compute_subset_tag(new_to_old: &[u16], cp_to_new_gid: &BTreeMap<u32, u16>) -> [u8; 6] {
    let mut hasher = Sha256::new();
    hasher.update((new_to_old.len() as u32).to_be_bytes());
    for &old_gid in new_to_old {
        hasher.update(old_gid.to_be_bytes());
    }
    hasher.update((cp_to_new_gid.len() as u32).to_be_bytes());
    for (&cp, &new_gid) in cp_to_new_gid {
        hasher.update(cp.to_be_bytes());
        hasher.update(new_gid.to_be_bytes());
    }
    let digest = hasher.finalize();
    let mut tag = [b'A'; 6];
    for (i, slot) in tag.iter_mut().enumerate() {
        *slot = b'A' + (digest[i] % 26);
    }
    tag
}

/// Rewrites `nameID == 6` (PostScript name) entries in a Format 0 `name` table to prepend
/// `<TAG>+` (per PDF 1.7 §9.6.4), preventing PostScript font-name collisions when multiple
/// distinct subsets of the same base font are embedded in one PDF.
///
/// Returns `None` if the `name` table is not a clean Format 0 table (caller preserves the
/// original `name` table verbatim).
fn rewrite_name_with_subset_tag(name_table: &[u8], tag: &[u8; 6]) -> Option<Vec<u8>> {
    if name_table.len() < 6 {
        return None;
    }
    let format = read_u16(name_table, 0)?;
    if format != 0 {
        return None;
    }
    let count = read_u16(name_table, 2)? as usize;
    let string_offset = read_u16(name_table, 4)? as usize;
    let records_end = 6usize.checked_add(count.checked_mul(12)?)?;
    if records_end > string_offset || string_offset > name_table.len() {
        return None;
    }
    let storage = &name_table[string_offset..];

    struct NameRec {
        platform_id: u16,
        encoding_id: u16,
        language_id: u16,
        name_id: u16,
        bytes: Vec<u8>,
    }

    let mut records = Vec::with_capacity(count);
    for i in 0..count {
        let rec = 6 + i * 12;
        let platform_id = read_u16(name_table, rec)?;
        let encoding_id = read_u16(name_table, rec + 2)?;
        let language_id = read_u16(name_table, rec + 4)?;
        let name_id = read_u16(name_table, rec + 6)?;
        let length = read_u16(name_table, rec + 8)? as usize;
        let offset = read_u16(name_table, rec + 10)? as usize;
        let raw = read_slice(storage, offset, length)?;

        let bytes = if name_id == 6 {
            prefix_postscript_name_bytes(platform_id, encoding_id, raw, tag)
                .unwrap_or_else(|| raw.to_vec())
        } else {
            raw.to_vec()
        };

        records.push(NameRec {
            platform_id,
            encoding_id,
            language_id,
            name_id,
            bytes,
        });
    }

    let new_string_offset = u16::try_from(records_end).ok()?;
    let mut new_storage = Vec::new();
    let mut out = Vec::with_capacity(name_table.len() + 64);
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&(u16::try_from(records.len()).ok()?).to_be_bytes());
    out.extend_from_slice(&new_string_offset.to_be_bytes());

    for rec in records {
        let off = u16::try_from(new_storage.len()).ok()?;
        let len = u16::try_from(rec.bytes.len()).ok()?;
        out.extend_from_slice(&rec.platform_id.to_be_bytes());
        out.extend_from_slice(&rec.encoding_id.to_be_bytes());
        out.extend_from_slice(&rec.language_id.to_be_bytes());
        out.extend_from_slice(&rec.name_id.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&off.to_be_bytes());
        new_storage.extend_from_slice(&rec.bytes);
    }
    out.extend_from_slice(&new_storage);
    Some(out)
}

fn strip_existing_subset_prefix(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() > 7 && bytes[6] == b'+' && bytes[..6].iter().all(|b| b.is_ascii_uppercase()) {
        &s[7..]
    } else {
        s
    }
}

fn prefix_postscript_name_bytes(
    platform_id: u16,
    encoding_id: u16,
    raw: &[u8],
    tag: &[u8; 6],
) -> Option<Vec<u8>> {
    let tag_str = std::str::from_utf8(tag).ok()?;
    match (platform_id, encoding_id) {
        // Unicode (platform 0) or Windows BMP/full (platform 3, encoding 1 or 10): UTF-16BE
        (0, _) | (3, 1 | 10) => {
            if !raw.len().is_multiple_of(2) {
                return None;
            }
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            let decoded = String::from_utf16(&units).ok()?;
            let base = strip_existing_subset_prefix(&decoded);
            let combined = format!("{tag_str}+{base}");
            let mut encoded = Vec::with_capacity(combined.len() * 2);
            for unit in combined.encode_utf16() {
                encoded.extend_from_slice(&unit.to_be_bytes());
            }
            Some(encoded)
        }
        // Macintosh Roman (platform 1, encoding 0): ASCII PostScript name
        (1, 0) => {
            let decoded = std::str::from_utf8(raw).ok()?;
            let base = strip_existing_subset_prefix(decoded);
            Some(format!("{tag_str}+{base}").into_bytes())
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// SFNT checksum & assembly
// ---------------------------------------------------------------------------

/// OpenType table checksum: wrapping sum of big-endian `u32` words over the
/// zero-padded table bytes.
pub(crate) fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut chunks = data.chunks_exact(4);
    for chunk in &mut chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 4];
        tail[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(tail));
    }
    sum
}

fn assemble_sfnt(mut tables: BTreeMap<[u8; 4], Vec<u8>>) -> Result<Vec<u8>, SubsetError> {
    // Ensure head.checkSumAdjustment is zero before table and whole-font checksums.
    {
        let head = tables
            .get_mut(b"head")
            .ok_or(SubsetError::MissingTable("head"))?;
        if head.len() < 54 {
            return Err(SubsetError::MalformedTable("head"));
        }
        head[8..12].copy_from_slice(&0u32.to_be_bytes());
    }

    let num_tables =
        u16::try_from(tables.len()).map_err(|_| SubsetError::MalformedTable("too many tables"))?;
    if num_tables == 0 {
        return Err(SubsetError::MalformedTable("empty table set"));
    }

    let entry_selector = 15u16 - num_tables.leading_zeros() as u16;
    let search_range = (1u16 << entry_selector) * 16;
    let range_shift = num_tables * 16 - search_range;

    let header_len = 12usize + (num_tables as usize) * 16;
    let mut total_len = header_len;
    for data in tables.values() {
        let padded = (data.len() + 3) & !3;
        total_len = total_len
            .checked_add(padded)
            .ok_or(SubsetError::MalformedTable("assembled font size overflow"))?;
    }

    let mut out = Vec::with_capacity(total_len);
    // Offset Table (12 bytes)
    out.extend_from_slice(&SFNT_TRUETYPE.to_be_bytes());
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    // Table Directory (sorted ascending by 4-byte tag because BTreeMap is sorted)
    let mut current_offset = header_len;
    let mut head_offset = None;
    for (&tag, data) in &tables {
        let checksum = sfnt_checksum(data);
        let offset_u32 = u32::try_from(current_offset)
            .map_err(|_| SubsetError::MalformedTable("table offset overflow"))?;
        let length_u32 = u32::try_from(data.len())
            .map_err(|_| SubsetError::MalformedTable("table length overflow"))?;
        if &tag == b"head" {
            head_offset = Some(current_offset);
        }
        out.extend_from_slice(&tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        out.extend_from_slice(&offset_u32.to_be_bytes());
        out.extend_from_slice(&length_u32.to_be_bytes());

        let padded = (data.len() + 3) & !3;
        current_offset += padded;
    }

    // Table payloads, each 4-byte zero-padded
    for data in tables.values() {
        out.extend_from_slice(data);
        let pad = (4 - (data.len() % 4)) % 4;
        out.resize(out.len() + pad, 0);
    }

    // Whole-font checkSumAdjustment written into head[8..12]
    let head_off = head_offset.ok_or(SubsetError::MissingTable("head"))?;
    let whole_checksum = sfnt_checksum(&out);
    let adjustment = HEAD_CHECKSUM_MAGIC.wrapping_sub(whole_checksum);
    out[head_off + 8..head_off + 12].copy_from_slice(&adjustment.to_be_bytes());

    Ok(out)
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Subsets a TrueType (TTF) font to retain only `.notdef` (GID 0), the glyphs
/// mapped from `codepoints`, and all recursively referenced composite glyph
/// components.
pub fn subset_ttf(font_bytes: &[u8], codepoints: &BTreeSet<char>) -> Result<Vec<u8>, SubsetError> {
    let src = parse_sfnt_tables(font_bytes)?;

    let head = *src.get(b"head").ok_or(SubsetError::MissingTable("head"))?;
    let hhea = *src.get(b"hhea").ok_or(SubsetError::MissingTable("hhea"))?;
    let maxp = *src.get(b"maxp").ok_or(SubsetError::MissingTable("maxp"))?;
    let hmtx_bytes = *src.get(b"hmtx").ok_or(SubsetError::MissingTable("hmtx"))?;
    let loca_bytes = *src.get(b"loca").ok_or(SubsetError::MissingTable("loca"))?;
    let glyf = *src.get(b"glyf").ok_or(SubsetError::MissingTable("glyf"))?;
    let cmap_bytes = *src.get(b"cmap").ok_or(SubsetError::MissingTable("cmap"))?;

    // Validate `head`
    if head.len() < 54 {
        return Err(SubsetError::MalformedTable("head too short"));
    }
    let units_per_em = read_u16(head, 18).ok_or(SubsetError::MalformedTable("head.unitsPerEm"))?;
    if units_per_em == 0 {
        return Err(SubsetError::MalformedTable("head.unitsPerEm is zero"));
    }
    let src_loc_format =
        read_i16(head, 50).ok_or(SubsetError::MalformedTable("head.indexToLocFormat"))?;
    let glyph_data_format =
        read_i16(head, 52).ok_or(SubsetError::MalformedTable("head.glyphDataFormat"))?;
    if glyph_data_format != 0 {
        return Err(SubsetError::UnsupportedFormat("non-zero glyphDataFormat"));
    }

    // Validate `maxp` (TrueType outlines require version 1.0, 32 bytes)
    if maxp.len() < 32 {
        return Err(SubsetError::MalformedTable("maxp too short"));
    }
    let maxp_version = read_u32(maxp, 0).ok_or(SubsetError::MalformedTable("maxp.version"))?;
    if maxp_version != 0x0001_0000 {
        return Err(SubsetError::UnsupportedFormat("maxp version is not 1.0"));
    }
    let num_glyphs = read_u16(maxp, 4).ok_or(SubsetError::MalformedTable("maxp.numGlyphs"))?;
    if num_glyphs == 0 {
        return Err(SubsetError::MalformedTable("maxp.numGlyphs is zero"));
    }

    // Validate `hhea` & `hmtx`
    if hhea.len() < 36 {
        return Err(SubsetError::MalformedTable("hhea too short"));
    }
    let num_hmetrics =
        read_u16(hhea, 34).ok_or(SubsetError::MalformedTable("hhea.numberOfHMetrics"))?;
    let hmtx = HmtxTable::parse(hmtx_bytes, num_hmetrics, num_glyphs)?;

    // Validate `loca` & `cmap`
    let loca = LocaTable::parse(loca_bytes, src_loc_format, num_glyphs)?;
    let cmap = ParsedCmap::parse(cmap_bytes, num_glyphs)?;

    // Resolve codepoints -> old GIDs and compute composite glyph closure.
    let mut cp_to_old_gid: BTreeMap<u32, u16> = BTreeMap::new();
    let mut kept_old_gids: BTreeSet<u16> = BTreeSet::new();
    let mut in_stack: BTreeSet<u16> = BTreeSet::new();

    // Always retain GID 0 (.notdef) and its components if any.
    collect_glyph_closure(0, 0, &loca, glyf, &mut in_stack, &mut kept_old_gids)?;

    for &ch in codepoints {
        let cp = ch as u32;
        if let Some(old_gid) = cmap.lookup(cp, num_glyphs)? {
            cp_to_old_gid.insert(cp, old_gid);
            collect_glyph_closure(old_gid, 0, &loca, glyf, &mut in_stack, &mut kept_old_gids)?;
        }
    }

    // Compact GID remapping: 0..new_num_glyphs (0 is guaranteed to remain 0).
    let new_to_old: Vec<u16> = kept_old_gids.into_iter().collect();
    let new_num_glyphs =
        u16::try_from(new_to_old.len()).map_err(|_| SubsetError::GlyphIndexOutOfBounds)?;
    let mut old_to_new: HashMap<u16, u16> = HashMap::with_capacity(new_to_old.len());
    for (new_idx, &old_gid) in new_to_old.iter().enumerate() {
        old_to_new.insert(old_gid, new_idx as u16);
    }

    // Build new `glyf` (with remapped composite component GIDs) and collect offsets.
    let mut new_glyf = Vec::new();
    let mut offsets: Vec<usize> = Vec::with_capacity(new_to_old.len() + 1);
    for &old_gid in &new_to_old {
        offsets.push(new_glyf.len());
        let glyph_data = loca.glyph_slice(glyf, old_gid)?;
        if !glyph_data.is_empty() {
            let components = parse_composite_components(glyph_data)?;
            if components.is_empty() {
                new_glyf.extend_from_slice(glyph_data);
            } else {
                let mut patched = glyph_data.to_vec();
                for (gid_offset, old_comp_gid) in components {
                    let new_comp_gid = *old_to_new
                        .get(&old_comp_gid)
                        .ok_or(SubsetError::GlyphIndexOutOfBounds)?;
                    let slot = patched
                        .get_mut(gid_offset..gid_offset + 2)
                        .ok_or(SubsetError::MalformedTable("composite GID patch"))?;
                    slot.copy_from_slice(&new_comp_gid.to_be_bytes());
                }
                new_glyf.extend_from_slice(&patched);
            }
            // Pad each glyph entry to a 4-byte boundary (ensures even offsets for short loca).
            let pad = (4 - (new_glyf.len() % 4)) % 4;
            new_glyf.resize(new_glyf.len() + pad, 0);
        }
    }
    offsets.push(new_glyf.len());
    // Ensure glyf is never zero-length even if every retained glyph is empty.
    if new_glyf.is_empty() {
        new_glyf.extend_from_slice(&[0u8; 4]);
    }

    // Build new `loca` (prefer short format when all offsets fit in u16 * 2).
    let max_offset = offsets.last().copied().unwrap_or(0);
    let use_short_loca =
        max_offset <= (u16::MAX as usize) * 2 && offsets.iter().all(|o| o.is_multiple_of(2));
    let (new_loc_format, new_loca) = if use_short_loca {
        let mut buf = Vec::with_capacity(offsets.len() * 2);
        for off in offsets {
            buf.extend_from_slice(&((off / 2) as u16).to_be_bytes());
        }
        (0i16, buf)
    } else {
        let mut buf = Vec::with_capacity(offsets.len() * 4);
        for off in offsets {
            let off_u32 = u32::try_from(off)
                .map_err(|_| SubsetError::MalformedTable("glyf offset overflow"))?;
            buf.extend_from_slice(&off_u32.to_be_bytes());
        }
        (1i16, buf)
    };

    // Build new `hmtx` (one full 4-byte longHorMetric per glyph)
    let mut new_hmtx = Vec::with_capacity(new_to_old.len() * 4);
    for &old_gid in &new_to_old {
        let (aw, lsb) = hmtx.metric(old_gid)?;
        new_hmtx.extend_from_slice(&aw.to_be_bytes());
        new_hmtx.extend_from_slice(&lsb.to_be_bytes());
    }

    // Build new `cmap`
    let mut cp_to_new_gid: BTreeMap<u32, u16> = BTreeMap::new();
    for (cp, old_gid) in cp_to_old_gid {
        let new_gid = *old_to_new
            .get(&old_gid)
            .ok_or(SubsetError::GlyphIndexOutOfBounds)?;
        cp_to_new_gid.insert(cp, new_gid);
    }
    let new_cmap = build_cmap(&cp_to_new_gid)?;

    // Build updated `head`, `hhea`, `maxp`, and compact `post` v3.0
    let mut new_head = head[..54].to_vec();
    new_head[50..52].copy_from_slice(&new_loc_format.to_be_bytes());

    let mut new_hhea = hhea[..36].to_vec();
    new_hhea[34..36].copy_from_slice(&new_num_glyphs.to_be_bytes());

    let mut new_maxp = maxp[..32].to_vec();
    new_maxp[4..6].copy_from_slice(&new_num_glyphs.to_be_bytes());

    let new_post = build_post_v3(src.get(b"post").copied());

    // Assemble output table map
    let mut out_tables: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
    out_tables.insert(*b"head", new_head);
    out_tables.insert(*b"hhea", new_hhea);
    out_tables.insert(*b"maxp", new_maxp);
    out_tables.insert(*b"hmtx", new_hmtx);
    out_tables.insert(*b"loca", new_loca);
    out_tables.insert(*b"glyf", new_glyf);
    out_tables.insert(*b"cmap", new_cmap);
    out_tables.insert(*b"post", new_post);

    // Preserve metrics/hinting tables for pixel-accurate rendering.
    for tag in [*b"OS/2", *b"cvt ", *b"fpgm", *b"prep", *b"gasp"] {
        if let Some(&data) = src.get(&tag) {
            out_tables.insert(tag, data.to_vec());
        }
    }

    // Preserve `name` table with a deterministic 6-letter subset tag on PostScript name (nameID 6).
    if let Some(&name_data) = src.get(b"name") {
        let tag = compute_subset_tag(&new_to_old, &cp_to_new_gid);
        let rewritten =
            rewrite_name_with_subset_tag(name_data, &tag).unwrap_or_else(|| name_data.to_vec());
        out_tables.insert(*b"name", rewritten);
    }

    assemble_sfnt(out_tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to assemble a synthetic TTF from raw table payloads (using `assemble_sfnt`).
    fn build_synthetic_ttf(
        glyphs: &[Vec<u8>],
        hmetrics: &[(u16, i16)],
        cmap_entries: &[(u32, u16)],
        use_long_loca: bool,
        include_name: bool,
    ) -> Vec<u8> {
        let num_glyphs = glyphs.len() as u16;
        assert_eq!(hmetrics.len(), glyphs.len());

        let mut glyf = Vec::new();
        let mut offsets = Vec::with_capacity(glyphs.len() + 1);
        for g in glyphs {
            offsets.push(glyf.len());
            glyf.extend_from_slice(g);
            let pad = (4 - (glyf.len() % 4)) % 4;
            glyf.resize(glyf.len() + pad, 0);
        }
        offsets.push(glyf.len());
        if glyf.is_empty() {
            glyf.extend_from_slice(&[0u8; 4]);
        }

        let loca = if use_long_loca {
            let mut b = Vec::new();
            for o in offsets {
                b.extend_from_slice(&(o as u32).to_be_bytes());
            }
            b
        } else {
            let mut b = Vec::new();
            for o in offsets {
                b.extend_from_slice(&((o / 2) as u16).to_be_bytes());
            }
            b
        };

        let mut hmtx = Vec::new();
        for &(aw, lsb) in hmetrics {
            hmtx.extend_from_slice(&aw.to_be_bytes());
            hmtx.extend_from_slice(&lsb.to_be_bytes());
        }

        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
        head[50..52].copy_from_slice(&(if use_long_loca { 1i16 } else { 0i16 }).to_be_bytes());

        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());

        let mut maxp = vec![0u8; 32];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());

        let mut cp_map = BTreeMap::new();
        for &(cp, gid) in cmap_entries {
            cp_map.insert(cp, gid);
        }
        let cmap = build_cmap(&cp_map).unwrap();

        let mut post = vec![0u8; 32];
        post[0..4].copy_from_slice(&0x0002_0000u32.to_be_bytes()); // Format 2.0 in source
        post[4..8].copy_from_slice(&(-12i32 * 65536).to_be_bytes()); // italicAngle
        post[8..10].copy_from_slice(&(-100i16).to_be_bytes()); // underlinePosition
        post[10..12].copy_from_slice(&50i16.to_be_bytes()); // underlineThickness
        post[12..16].copy_from_slice(&1u32.to_be_bytes()); // isFixedPitch
        post.extend_from_slice(&[0xAA; 128]); // fake glyph name blob

        let mut tables = BTreeMap::new();
        tables.insert(*b"head", head);
        tables.insert(*b"hhea", hhea);
        tables.insert(*b"maxp", maxp);
        tables.insert(*b"hmtx", hmtx);
        tables.insert(*b"loca", loca);
        tables.insert(*b"glyf", glyf);
        tables.insert(*b"cmap", cmap);
        tables.insert(*b"post", post);
        tables.insert(*b"OS/2", vec![0x11; 96]);
        tables.insert(*b"cvt ", vec![0x22; 16]);
        tables.insert(*b"fpgm", vec![0x33; 12]);
        tables.insert(*b"prep", vec![0x44; 8]);

        if include_name {
            // Minimal Format 0 name table with PostScript name "TestFont" (platform 1/0 & 3/1)
            let ps_ascii = b"TestFont";
            let ps_utf16: Vec<u8> = "TestFont"
                .encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect();
            let mut name = Vec::new();
            name.extend_from_slice(&0u16.to_be_bytes()); // format 0
            name.extend_from_slice(&2u16.to_be_bytes()); // count
            name.extend_from_slice(&(6u16 + 2 * 12).to_be_bytes()); // stringOffset
                                                                    // Record 0: Mac Roman nameID 6
            name.extend_from_slice(&1u16.to_be_bytes());
            name.extend_from_slice(&0u16.to_be_bytes());
            name.extend_from_slice(&0u16.to_be_bytes());
            name.extend_from_slice(&6u16.to_be_bytes());
            name.extend_from_slice(&(ps_ascii.len() as u16).to_be_bytes());
            name.extend_from_slice(&0u16.to_be_bytes());
            // Record 1: Windows Unicode BMP nameID 6
            name.extend_from_slice(&3u16.to_be_bytes());
            name.extend_from_slice(&1u16.to_be_bytes());
            name.extend_from_slice(&0x0409u16.to_be_bytes());
            name.extend_from_slice(&6u16.to_be_bytes());
            name.extend_from_slice(&(ps_utf16.len() as u16).to_be_bytes());
            name.extend_from_slice(&(ps_ascii.len() as u16).to_be_bytes());
            name.extend_from_slice(ps_ascii);
            name.extend_from_slice(&ps_utf16);
            tables.insert(*b"name", name);
        }

        assemble_sfnt(tables).unwrap()
    }

    /// Builds a minimal valid simple glyph (1 contour, 3 points).
    fn simple_glyph(tag_byte: u8) -> Vec<u8> {
        let mut g = vec![0u8; 24];
        g[0..2].copy_from_slice(&1i16.to_be_bytes()); // numberOfContours = 1
        g[10] = tag_byte;
        g
    }

    /// Builds a composite glyph referencing `components` with `ARG_1_AND_2_ARE_WORDS` and optional scale.
    fn composite_glyph(components: &[(u16, u16)]) -> Vec<u8> {
        let mut g = Vec::new();
        g.extend_from_slice(&(-1i16).to_be_bytes()); // numberOfContours = -1
        g.extend_from_slice(&[0u8; 8]); // bbox
        for (idx, &(comp_gid, extra_flags)) in components.iter().enumerate() {
            let mut flags = extra_flags;
            if idx + 1 < components.len() {
                flags |= COMP_MORE_COMPONENTS;
            }
            g.extend_from_slice(&flags.to_be_bytes());
            g.extend_from_slice(&comp_gid.to_be_bytes());
            if (flags & COMP_ARG_1_AND_2_ARE_WORDS) != 0 {
                g.extend_from_slice(&[0u8; 4]);
            } else {
                g.extend_from_slice(&[0u8; 2]);
            }
            if (flags & COMP_WE_HAVE_A_SCALE) != 0 {
                g.extend_from_slice(&[0x40, 0x00]); // 1.0 in F2Dot14
            } else if (flags & COMP_WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
                g.extend_from_slice(&[0x40, 0x00, 0x40, 0x00]);
            } else if (flags & COMP_WE_HAVE_A_TWO_BY_TWO) != 0 {
                g.extend_from_slice(&[0x40, 0x00, 0, 0, 0, 0, 0x40, 0x00]);
            }
        }
        g
    }

    fn verify_sfnt_integrity(bytes: &[u8]) {
        assert_eq!(bytes.len() % 4, 0, "SFNT must be 4-byte padded");
        assert_eq!(
            sfnt_checksum(bytes),
            HEAD_CHECKSUM_MAGIC,
            "whole-font checksum must equal 0xB1B0AFBA"
        );
        let num_tables = read_u16(bytes, 4).unwrap();
        let expected_es = 15u16 - num_tables.leading_zeros() as u16;
        let expected_sr = (1u16 << expected_es) * 16;
        assert_eq!(read_u16(bytes, 6), Some(expected_sr), "sfnt searchRange");
        assert_eq!(read_u16(bytes, 8), Some(expected_es), "sfnt entrySelector");
        assert_eq!(
            read_u16(bytes, 10),
            Some(num_tables * 16 - expected_sr),
            "sfnt rangeShift"
        );
        let mut prev_tag: Option<[u8; 4]> = None;
        for i in 0..num_tables as usize {
            let rec = 12 + i * 16;
            let tag: [u8; 4] = bytes[rec..rec + 4].try_into().unwrap();
            if let Some(prev) = prev_tag {
                assert!(prev < tag, "table directory tags must be strictly sorted");
            }
            prev_tag = Some(tag);
            let stored_sum = read_u32(bytes, rec + 4).unwrap();
            let offset = read_u32(bytes, rec + 8).unwrap() as usize;
            let length = read_u32(bytes, rec + 12).unwrap() as usize;
            assert_eq!(offset % 4, 0, "table offset must be 4-byte aligned");
            let mut slice = bytes[offset..offset + length].to_vec();
            if &tag == b"head" {
                slice[8..12].copy_from_slice(&0u32.to_be_bytes());
            }
            assert_eq!(
                sfnt_checksum(&slice),
                stored_sum,
                "table {:?} checksum mismatch",
                std::str::from_utf8(&tag)
            );
        }
    }

    #[test]
    fn subsets_simple_and_composite_glyphs_with_gid_remapping_and_checksums() {
        // GID 0: .notdef
        // GID 1: unused simple
        // GID 2: base 'g' (simple)
        // GID 3: unused simple
        // GID 4: breve accent (simple)
        // GID 5: composite 'ğ' -> GID 2 + GID 4 (with 2x2 scale on accent)
        // GID 6: nested composite -> GID 5 (exercises 2-level recursion)
        let glyphs = vec![
            simple_glyph(0x10),
            simple_glyph(0x11),
            simple_glyph(0x12),
            simple_glyph(0x13),
            simple_glyph(0x14),
            composite_glyph(&[
                (2, COMP_ARG_1_AND_2_ARE_WORDS),
                (4, COMP_WE_HAVE_A_TWO_BY_TWO),
            ]),
            composite_glyph(&[(5, COMP_WE_HAVE_A_SCALE)]),
        ];
        let hmetrics = vec![
            (500, 10),
            (600, 20),
            (550, 30),
            (700, 40),
            (250, 50),
            (555, 35),
            (560, 36),
        ];
        let font = build_synthetic_ttf(
            &glyphs,
            &hmetrics,
            &[(0x0067, 2), (0x011F, 5), (0x0120, 6)],
            true,
            true,
        );

        // Request only U+0120 (GID 6 -> composite GID 5 -> GID 2 & GID 4)
        let chars: BTreeSet<char> = ['\u{0120}'].into_iter().collect();
        let subset = subset_ttf(&font, &chars).unwrap();
        verify_sfnt_integrity(&subset);

        let tables = parse_sfnt_tables(&subset).unwrap();
        // Kept old GIDs: {0, 2, 4, 5, 6} -> remapped to {0, 1, 2, 3, 4}
        assert_eq!(read_u16(tables[b"maxp"], 4), Some(5));
        assert_eq!(read_u16(tables[b"hhea"], 34), Some(5));
        assert_eq!(read_i16(tables[b"head"], 50), Some(0)); // short loca chosen
        assert_eq!(tables[b"hmtx"].len(), 5 * 4);
        // Post v3.0 strips the 128-byte glyph name blob and preserves metrics
        assert_eq!(tables[b"post"].len(), 32);
        assert_eq!(read_u32(tables[b"post"], 0), Some(0x0003_0000));
        assert_eq!(read_i16(tables[b"post"], 8), Some(-100));
        assert_eq!(read_i16(tables[b"post"], 10), Some(50));
        assert_eq!(read_u32(tables[b"post"], 12), Some(1));
        // Preserved hinting and OS/2 tables
        assert_eq!(tables[b"OS/2"], &[0x11; 96][..]);
        assert_eq!(tables[b"cvt "], &[0x22; 16][..]);
        assert_eq!(tables[b"fpgm"], &[0x33; 12][..]);
        assert_eq!(tables[b"prep"], &[0x44; 8][..]);

        // Verify remapped composite component GIDs
        let loca = LocaTable::parse(tables[b"loca"], 0, 5).unwrap();
        let g3 = loca.glyph_slice(tables[b"glyf"], 3).unwrap(); // old GID 5
        let comps_g3 = parse_composite_components(g3).unwrap();
        assert_eq!(
            comps_g3.iter().map(|&(_, gid)| gid).collect::<Vec<_>>(),
            vec![1, 2] // old 2 -> new 1, old 4 -> new 2
        );
        let g4 = loca.glyph_slice(tables[b"glyf"], 4).unwrap(); // old GID 6
        let comps_g4 = parse_composite_components(g4).unwrap();
        assert_eq!(
            comps_g4.iter().map(|&(_, gid)| gid).collect::<Vec<_>>(),
            vec![3] // old 5 -> new 3
        );

        // Verify cmap resolves U+0120 -> new GID 4, and drops unrequested U+0067
        let cmap = ParsedCmap::parse(tables[b"cmap"], 5).unwrap();
        assert_eq!(cmap.lookup(0x0120, 5).unwrap(), Some(4));
        assert_eq!(cmap.lookup(0x0067, 5).unwrap(), None);

        // Verify hmtx matches old GIDs [0, 2, 4, 5, 6]
        let hmtx = HmtxTable::parse(tables[b"hmtx"], 5, 5).unwrap();
        assert_eq!(hmtx.metric(0).unwrap(), (500, 10));
        assert_eq!(hmtx.metric(1).unwrap(), (550, 30));
        assert_eq!(hmtx.metric(2).unwrap(), (250, 50));
        assert_eq!(hmtx.metric(3).unwrap(), (555, 35));
        assert_eq!(hmtx.metric(4).unwrap(), (560, 36));
    }

    #[test]
    fn rejects_composite_cycle_and_excessive_depth() {
        // Direct cycle: GID 1 -> GID 2 -> GID 1
        let glyphs = vec![
            simple_glyph(0),
            composite_glyph(&[(2, 0)]),
            composite_glyph(&[(1, 0)]),
        ];
        let font = build_synthetic_ttf(&glyphs, &[(500, 0); 3], &[(0x0041, 1)], false, false);
        let chars: BTreeSet<char> = ['A'].into_iter().collect();
        assert_eq!(
            subset_ttf(&font, &chars),
            Err(SubsetError::CompositeCycleOrDepth)
        );

        // Excessive nesting depth (> MAX_COMPOSITE_DEPTH = 32)
        let chain_len = MAX_COMPOSITE_DEPTH + 3;
        let mut chain = vec![simple_glyph(0)];
        for i in 1..chain_len {
            chain.push(composite_glyph(&[((i + 1) as u16, 0)]));
        }
        chain.push(simple_glyph(1));
        let deep_font = build_synthetic_ttf(
            &chain,
            &vec![(500, 0); chain.len()],
            &[(0x0041, 1)],
            false,
            false,
        );
        assert_eq!(
            subset_ttf(&deep_font, &chars),
            Err(SubsetError::CompositeCycleOrDepth)
        );
    }

    #[test]
    fn supports_non_bmp_codepoints_with_cmap_format12() {
        let glyphs = vec![simple_glyph(0), simple_glyph(1), simple_glyph(2)];
        let font = build_synthetic_ttf(
            &glyphs,
            &[(500, 0); 3],
            &[(0x0041, 1), (0x1F600, 2)], // 'A' and '😀'
            false,
            false,
        );
        let chars: BTreeSet<char> = ['A', '\u{1F600}'].into_iter().collect();
        let subset = subset_ttf(&font, &chars).unwrap();
        verify_sfnt_integrity(&subset);

        let tables = parse_sfnt_tables(&subset).unwrap();
        // cmap must have 4 encoding records (Format 4 + Format 12 for platform 0 & 3)
        assert_eq!(read_u16(tables[b"cmap"], 2), Some(4));
        let cmap = ParsedCmap::parse(tables[b"cmap"], 3).unwrap();
        assert_eq!(cmap.lookup(0x0041, 3).unwrap(), Some(1));
        assert_eq!(cmap.lookup(0x1F600, 3).unwrap(), Some(2));
    }

    #[test]
    fn switches_to_long_loca_when_glyf_exceeds_short_limit() {
        // One huge simple glyph (> 131,070 bytes) forces long loca (indexToLocFormat = 1)
        let mut big = vec![0u8; 132_000];
        big[0..2].copy_from_slice(&1i16.to_be_bytes());
        let glyphs = vec![simple_glyph(0), big];
        let font = build_synthetic_ttf(&glyphs, &[(500, 0); 2], &[(0x0041, 1)], true, false);

        let chars: BTreeSet<char> = ['A'].into_iter().collect();
        let subset = subset_ttf(&font, &chars).unwrap();
        verify_sfnt_integrity(&subset);

        let tables = parse_sfnt_tables(&subset).unwrap();
        assert_eq!(read_i16(tables[b"head"], 50), Some(1));
        assert_eq!(tables[b"loca"].len(), 3 * 4);
    }

    #[test]
    fn rejects_cff_ttc_and_malformed_inputs_without_panicking() {
        let chars: BTreeSet<char> = ['A'].into_iter().collect();

        assert_eq!(subset_ttf(&[], &chars), Err(SubsetError::InputTooSmall));
        assert_eq!(
            subset_ttf(&[0; 11], &chars),
            Err(SubsetError::InputTooSmall)
        );

        let mut otto = vec![0u8; 64];
        otto[0..4].copy_from_slice(b"OTTO");
        assert!(matches!(
            subset_ttf(&otto, &chars),
            Err(SubsetError::UnsupportedFormat(_))
        ));

        let mut ttcf = vec![0u8; 64];
        ttcf[0..4].copy_from_slice(b"ttcf");
        assert!(matches!(
            subset_ttf(&ttcf, &chars),
            Err(SubsetError::UnsupportedFormat(_))
        ));

        // Truncated valid TTF at various byte boundaries must never panic.
        let valid = build_synthetic_ttf(
            &[simple_glyph(0), simple_glyph(1)],
            &[(500, 0); 2],
            &[(0x0041, 1)],
            false,
            true,
        );
        for cut in [12, 20, 48, valid.len() / 2, valid.len() - 1] {
            let _ = subset_ttf(&valid[..cut], &chars);
        }
    }

    #[test]
    fn distinct_subsets_get_distinct_postscript_subset_tags() {
        let glyphs = vec![simple_glyph(0), simple_glyph(1), simple_glyph(2)];
        let font = build_synthetic_ttf(
            &glyphs,
            &[(500, 0); 3],
            &[(0x0041, 1), (0x0042, 2)],
            false,
            true,
        );
        let sub_a = subset_ttf(&font, &['A'].into_iter().collect()).unwrap();
        let sub_b = subset_ttf(&font, &['B'].into_iter().collect()).unwrap();

        let extract_mac_ps_name = |bytes: &[u8]| -> String {
            let tables = parse_sfnt_tables(bytes).unwrap();
            let name = tables[b"name"];
            let count = read_u16(name, 2).unwrap() as usize;
            let str_off = read_u16(name, 4).unwrap() as usize;
            for i in 0..count {
                let rec = 6 + i * 12;
                if read_u16(name, rec) == Some(1) && read_u16(name, rec + 6) == Some(6) {
                    let len = read_u16(name, rec + 8).unwrap() as usize;
                    let off = read_u16(name, rec + 10).unwrap() as usize;
                    return std::str::from_utf8(&name[str_off + off..str_off + off + len])
                        .unwrap()
                        .to_string();
                }
            }
            panic!("missing Mac PostScript name");
        };

        let ps_a = extract_mac_ps_name(&sub_a);
        let ps_b = extract_mac_ps_name(&sub_b);
        assert!(ps_a.ends_with("+TestFont"), "{ps_a}");
        assert!(ps_b.ends_with("+TestFont"), "{ps_b}");
        assert_eq!(ps_a.len(), 6 + 1 + "TestFont".len());
        assert!(ps_a.as_bytes()[..6].iter().all(|b| b.is_ascii_uppercase()));
        assert_ne!(ps_a, ps_b, "different subsets must get distinct tags");
    }

    #[test]
    fn cmap_format4_header_math_and_non_contiguous_gids() {
        // Test multiple segment counts (1, 2, 3, 4, 5, 8) and non-contiguous GIDs where
        // start_gid < start_cp (wrapping idDelta arithmetic).
        for count in [0usize, 1, 2, 3, 4, 7] {
            let mut map = BTreeMap::new();
            for i in 0..count {
                // Sparse codepoints spaced by 10 so each forms its own segment
                let cp = 0x0100 + (i as u32) * 10;
                let gid = (count - i) as u16; // decreasing GIDs
                map.insert(cp, gid);
            }
            let f4 = build_cmap_format4(&map).unwrap();
            let seg_count = (count + 1) as u16; // +1 for sentinel 0xFFFF
            let seg_count_x2 = read_u16(&f4, 6).unwrap();
            let search_range = read_u16(&f4, 8).unwrap();
            let entry_selector = read_u16(&f4, 10).unwrap();
            let range_shift = read_u16(&f4, 12).unwrap();

            assert_eq!(seg_count_x2, seg_count * 2);
            let expected_pow2 = 1u16 << (15 - seg_count.leading_zeros());
            assert_eq!(search_range, expected_pow2 * 2);
            assert_eq!(entry_selector, 15 - seg_count.leading_zeros() as u16);
            assert_eq!(range_shift, seg_count_x2 - search_range);

            let parsed = ParsedCmap::parse_format4(&f4).unwrap();
            for (&cp, &gid) in &map {
                assert_eq!(parsed.lookup(cp, (count + 2) as u16).unwrap(), Some(gid));
            }
            assert_eq!(parsed.lookup(0xFFFF, (count + 2) as u16).unwrap(), None);
            assert_eq!(parsed.lookup(0x0101, (count + 2) as u16).unwrap(), None);
        }
    }

    #[test]
    fn parses_source_cmap4_with_nonzero_id_range_offset_and_tail_hmtx() {
        // Build a synthetic font whose source hmtx has numberOfHMetrics = 1 (tail LSBs)
        // and whose source cmap format 4 uses idRangeOffset != 0 with a glyphIdArray.
        let glyphs = vec![
            simple_glyph(0),
            simple_glyph(1),
            simple_glyph(2),
            simple_glyph(3),
        ];
        let mut font = build_synthetic_ttf(
            &glyphs,
            &[(500, 10), (500, 20), (500, 30), (500, 40)],
            &[(0x0041, 1), (0x0042, 2), (0x0043, 3)],
            false,
            false,
        );

        // Replace hhea.numberOfHMetrics = 1, hmtx = [500, 10, 20, 30, 40],
        // and cmap = Format 4 using idRangeOffset pointing into glyphIdArray [3, 1, 2].
        let mut tables: BTreeMap<[u8; 4], Vec<u8>> = parse_sfnt_tables(&font)
            .unwrap()
            .into_iter()
            .map(|(k, v)| (k, v.to_vec()))
            .collect();

        tables.get_mut(b"hhea").unwrap()[34..36].copy_from_slice(&1u16.to_be_bytes());
        let mut compact_hmtx = Vec::new();
        compact_hmtx.extend_from_slice(&500u16.to_be_bytes());
        compact_hmtx.extend_from_slice(&10i16.to_be_bytes());
        compact_hmtx.extend_from_slice(&20i16.to_be_bytes());
        compact_hmtx.extend_from_slice(&30i16.to_be_bytes());
        compact_hmtx.extend_from_slice(&40i16.to_be_bytes());
        tables.insert(*b"hmtx", compact_hmtx);

        // Format 4 with 2 segments: [0x0041..=0x0043] using glyphIdArray [3, 1, 2], plus sentinel.
        let mut f4 = Vec::new();
        let seg_count: u16 = 2;
        let glyph_array = [3u16, 1u16, 2u16];
        let length = 16u16 + seg_count * 8 + (glyph_array.len() as u16) * 2;
        f4.extend_from_slice(&4u16.to_be_bytes());
        f4.extend_from_slice(&length.to_be_bytes());
        f4.extend_from_slice(&0u16.to_be_bytes());
        f4.extend_from_slice(&(seg_count * 2).to_be_bytes());
        f4.extend_from_slice(&4u16.to_be_bytes()); // searchRange
        f4.extend_from_slice(&1u16.to_be_bytes()); // entrySelector
        f4.extend_from_slice(&0u16.to_be_bytes()); // rangeShift
                                                   // endCode
        f4.extend_from_slice(&0x0043u16.to_be_bytes());
        f4.extend_from_slice(&0xFFFFu16.to_be_bytes());
        f4.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
                                                   // startCode
        f4.extend_from_slice(&0x0041u16.to_be_bytes());
        f4.extend_from_slice(&0xFFFFu16.to_be_bytes());
        // idDelta
        f4.extend_from_slice(&0i16.to_be_bytes());
        f4.extend_from_slice(&1i16.to_be_bytes());
        // idRangeOffset: seg 0 is 2 entries before glyphIdArray => 4 bytes
        f4.extend_from_slice(&4u16.to_be_bytes());
        f4.extend_from_slice(&0u16.to_be_bytes());
        for g in glyph_array {
            f4.extend_from_slice(&g.to_be_bytes());
        }
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&3u16.to_be_bytes());
        cmap.extend_from_slice(&1u16.to_be_bytes());
        cmap.extend_from_slice(&12u32.to_be_bytes());
        cmap.extend_from_slice(&f4);
        tables.insert(*b"cmap", cmap);

        font = assemble_sfnt(tables).unwrap();

        // Request 'A' (old GID 3) and 'C' (old GID 2)
        let chars: BTreeSet<char> = ['A', 'C'].into_iter().collect();
        let subset = subset_ttf(&font, &chars).unwrap();
        verify_sfnt_integrity(&subset);

        let out = parse_sfnt_tables(&subset).unwrap();
        // Kept old GIDs: {0, 2, 3} -> new GIDs {0, 1, 2}
        assert_eq!(read_u16(out[b"maxp"], 4), Some(3));
        let out_cmap = ParsedCmap::parse(out[b"cmap"], 3).unwrap();
        assert_eq!(out_cmap.lookup(0x0041, 3).unwrap(), Some(2)); // 'A' -> old 3 -> new 2
        assert_eq!(out_cmap.lookup(0x0043, 3).unwrap(), Some(1)); // 'C' -> old 2 -> new 1
        assert_eq!(out_cmap.lookup(0x0042, 3).unwrap(), None);

        let out_hmtx = HmtxTable::parse(out[b"hmtx"], 3, 3).unwrap();
        assert_eq!(out_hmtx.metric(0).unwrap(), (500, 10));
        assert_eq!(out_hmtx.metric(1).unwrap(), (500, 30)); // old GID 2
        assert_eq!(out_hmtx.metric(2).unwrap(), (500, 40)); // old GID 3
    }

    #[test]
    fn rejects_cff_table_inside_ttf_header_and_conflicting_composite_flags() {
        let chars: BTreeSet<char> = ['A'].into_iter().collect();

        // Font with 0x00010000 sfntVersion but containing a "CFF " table
        let base = build_synthetic_ttf(
            &[simple_glyph(0), simple_glyph(1)],
            &[(500, 0); 2],
            &[(0x0041, 1)],
            false,
            false,
        );
        let mut tables: BTreeMap<[u8; 4], Vec<u8>> = parse_sfnt_tables(&base)
            .unwrap()
            .into_iter()
            .map(|(k, v)| (k, v.to_vec()))
            .collect();
        tables.insert(*b"CFF ", vec![1, 0, 4, 1]);
        let hybrid_cff = assemble_sfnt(tables).unwrap();
        assert!(matches!(
            subset_ttf(&hybrid_cff, &chars),
            Err(SubsetError::UnsupportedFormat(_))
        ));

        // Composite glyph setting both WE_HAVE_A_SCALE and WE_HAVE_A_TWO_BY_TWO
        let mut bad_comp = Vec::new();
        bad_comp.extend_from_slice(&(-1i16).to_be_bytes());
        bad_comp.extend_from_slice(&[0u8; 8]);
        let bad_flags = COMP_WE_HAVE_A_SCALE | COMP_WE_HAVE_A_TWO_BY_TWO;
        bad_comp.extend_from_slice(&bad_flags.to_be_bytes());
        bad_comp.extend_from_slice(&0u16.to_be_bytes());
        bad_comp.extend_from_slice(&[0u8; 16]);
        let bad_font = build_synthetic_ttf(
            &[simple_glyph(0), bad_comp],
            &[(500, 0); 2],
            &[(0x0041, 1)],
            false,
            false,
        );
        assert!(matches!(
            subset_ttf(&bad_font, &chars),
            Err(SubsetError::MalformedTable(_))
        ));
    }
}
