//! Strict ISO 32000-1 §7.4.4.2 LZW decoder and §7.4.4.4 predictor inversion.
//!
//! `lopdf`'s built-in LZW decoder logs errors and returns truncated or corrupt bytes on
//! malformed input. This module fails closed on every error condition: missing EOD marker,
//! invalid/out-of-range codes, KwKwK without a previous code or on a full table, output
//! exceeding `max_out`, invalid PNG predictor filter tags, truncated rows, or unsupported
//! predictor parameters.

use lopdf::Dictionary;

const CLEAR_CODE: u16 = 256;
const EOD_CODE: u16 = 257;
const FIRST_CODE: usize = 258;
const MAX_TABLE_SIZE: usize = 4096;
const NO_PREFIX: u16 = u16::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LzwError {
    /// Input ended before the EOD (257) code.
    Truncated,
    /// Encountered an undefined code or invalid KwKwK sequence.
    InvalidCode,
    /// Decoded output would exceed the caller's byte limit.
    LimitExceeded,
    /// Internal table invariant violated.
    CorruptTable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PredictorError {
    /// Unsupported predictor number, bits-per-component, or invalid parameter value.
    Unsupported,
    /// Row byte length or output size overflowed or exceeded `max_out`.
    LimitExceeded,
    /// Input byte length is not a whole multiple of the encoded row size.
    TruncatedRow,
    /// Encountered an unknown PNG filter byte (`> 4`).
    InvalidPngFilterTag(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedPredictor {
    pub(crate) predictor: i64,
    pub(crate) colors: usize,
    pub(crate) bits_per_component: usize,
    pub(crate) columns: usize,
}

impl Default for ResolvedPredictor {
    fn default() -> Self {
        Self {
            predictor: 1,
            colors: 1,
            bits_per_component: 8,
            columns: 1,
        }
    }
}

impl ResolvedPredictor {
    /// Parses predictor parameters from an already-materialized `DecodeParms` dictionary
    /// (indirect references already resolved to direct scalars). Fails closed on non-integer
    /// or out-of-range values.
    pub(crate) fn from_dict(dict: Option<&Dictionary>) -> Result<Self, PredictorError> {
        let Some(dict) = dict else {
            return Ok(Self::default());
        };
        let int_opt = |key: &[u8], default: i64| -> Result<i64, PredictorError> {
            match dict.get(key) {
                Err(_) => Ok(default),
                Ok(lopdf::Object::Integer(v)) => Ok(*v),
                Ok(_) => Err(PredictorError::Unsupported),
            }
        };
        let predictor = int_opt(b"Predictor", 1)?;
        let colors_i = int_opt(b"Colors", 1)?;
        let bpc_i = int_opt(b"BitsPerComponent", 8)?;
        let columns_i = int_opt(b"Columns", 1)?;
        if !(1..=32).contains(&colors_i) || !matches!(bpc_i, 1 | 2 | 4 | 8 | 16) || columns_i < 1 {
            return Err(PredictorError::Unsupported);
        }
        let colors = usize::try_from(colors_i).map_err(|_| PredictorError::Unsupported)?;
        let bits_per_component = usize::try_from(bpc_i).map_err(|_| PredictorError::Unsupported)?;
        let columns = usize::try_from(columns_i).map_err(|_| PredictorError::Unsupported)?;
        if predictor != 1 && predictor != 2 && !(10..=15).contains(&predictor) {
            return Err(PredictorError::Unsupported);
        }
        Ok(Self {
            predictor,
            colors,
            bits_per_component,
            columns,
        })
    }
}

struct MsbBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u32,
}

impl<'a> MsbBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            bits: 0,
        }
    }

    fn read_bits(&mut self, n: u32) -> Option<u16> {
        while self.bits < n {
            let byte = *self.data.get(self.pos)?;
            self.pos += 1;
            self.buf = (self.buf << 8) | u32::from(byte);
            self.bits += 8;
        }
        self.bits -= n;
        let mask = (1u32 << n) - 1;
        Some(((self.buf >> self.bits) & mask) as u16)
    }
}

#[derive(Clone, Copy)]
struct TableEntry {
    prefix: u16,
    suffix: u8,
    first: u8,
    len: u16,
}

/// Decodes a PDF LZW stream strictly per ISO 32000-1 §7.4.4.2.
///
/// - MSB-first bit packing, 9..=12 bit codes.
/// - `CLEAR = 256`, `EOD = 257`, dynamic entries start at `258`, frozen at `4096`.
/// - `early_change == true` matches PDF default `/EarlyChange 1`; `false` matches `/EarlyChange 0`.
/// - Fails closed with `Err(LzwError::Truncated)` if input ends before `EOD (257)`.
/// - Fails closed with `Err(LzwError::LimitExceeded)` before writing past `max_out`.
pub(crate) fn decompress_pdf_lzw(
    input: &[u8],
    early_change: bool,
    max_out: usize,
) -> Result<Vec<u8>, LzwError> {
    let mut table = [TableEntry {
        prefix: NO_PREFIX,
        suffix: 0,
        first: 0,
        len: 1,
    }; MAX_TABLE_SIZE];
    for (i, entry) in table.iter_mut().take(256).enumerate() {
        let b = i as u8;
        *entry = TableEntry {
            prefix: NO_PREFIX,
            suffix: b,
            first: b,
            len: 1,
        };
    }

    let mut reader = MsbBitReader::new(input);
    let mut out = Vec::with_capacity(input.len().min(max_out).min(64 * 1024));
    let mut code_size: u32 = 9;
    let mut next_code: usize = FIRST_CODE;
    let mut prev_code: Option<u16> = None;

    loop {
        let code = reader.read_bits(code_size).ok_or(LzwError::Truncated)?;
        if code == EOD_CODE {
            return Ok(out);
        }
        if code == CLEAR_CODE {
            code_size = 9;
            next_code = FIRST_CODE;
            prev_code = None;
            continue;
        }

        let code_idx = usize::from(code);
        let first_byte: u8;

        if code_idx < next_code {
            let entry = table[code_idx];
            first_byte = entry.first;
            let chain_len = usize::from(entry.len);
            if out.len().saturating_add(chain_len) > max_out {
                return Err(LzwError::LimitExceeded);
            }
            emit_chain(&table, code, chain_len, &mut out)?;
        } else if code_idx == next_code {
            // KwKwK special case: valid iff prev_code exists and table is not full.
            let prev = prev_code.ok_or(LzwError::InvalidCode)?;
            if next_code >= MAX_TABLE_SIZE {
                return Err(LzwError::InvalidCode);
            }
            let prev_entry = table[usize::from(prev)];
            first_byte = prev_entry.first;
            let chain_len = usize::from(prev_entry.len) + 1;
            if out.len().saturating_add(chain_len) > max_out {
                return Err(LzwError::LimitExceeded);
            }
            emit_chain(&table, prev, usize::from(prev_entry.len), &mut out)?;
            out.push(first_byte);
        } else {
            return Err(LzwError::InvalidCode);
        }

        if let Some(prev) = prev_code {
            if next_code < MAX_TABLE_SIZE {
                let prev_entry = table[usize::from(prev)];
                let new_len = prev_entry
                    .len
                    .checked_add(1)
                    .ok_or(LzwError::CorruptTable)?;
                table[next_code] = TableEntry {
                    prefix: prev,
                    suffix: first_byte,
                    first: prev_entry.first,
                    len: new_len,
                };
                next_code += 1;
                if code_size < 12 {
                    let threshold = if early_change {
                        (1usize << code_size) - 1
                    } else {
                        1usize << code_size
                    };
                    if next_code >= threshold {
                        code_size += 1;
                    }
                }
            }
        }
        prev_code = Some(code);
    }
}

fn emit_chain(
    table: &[TableEntry; MAX_TABLE_SIZE],
    code: u16,
    expected_len: usize,
    out: &mut Vec<u8>,
) -> Result<(), LzwError> {
    let start = out.len();
    out.resize(start + expected_len, 0);
    let mut cursor = code;
    let mut pos = start + expected_len;
    for _ in 0..expected_len {
        let entry = table[usize::from(cursor)];
        pos -= 1;
        out[pos] = entry.suffix;
        if entry.prefix == NO_PREFIX {
            if pos != start {
                return Err(LzwError::CorruptTable);
            }
            return Ok(());
        }
        cursor = entry.prefix;
    }
    Err(LzwError::CorruptTable)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let ai = i32::from(a);
    let bi = i32::from(b);
    let ci = i32::from(c);
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Strictly undoes ISO 32000-1 §7.4.4.4 TIFF (Predictor 2, 8-bit) and PNG (Predictor 10..=15)
/// filters. Fails closed on invalid PNG filter tags, truncated rows, unsupported BPC, or output
/// exceeding `max_out`.
pub(crate) fn undo_predictor(
    data: &[u8],
    parms: &ResolvedPredictor,
    max_out: usize,
) -> Result<Vec<u8>, PredictorError> {
    match parms.predictor {
        1 => {
            if data.len() > max_out {
                return Err(PredictorError::LimitExceeded);
            }
            Ok(data.to_vec())
        }
        2 => {
            // TIFF Predictor 2 (horizontal differencing, 8-bit components).
            if parms.bits_per_component != 8 {
                return Err(PredictorError::Unsupported);
            }
            let row_bytes = parms
                .colors
                .checked_mul(parms.columns)
                .ok_or(PredictorError::LimitExceeded)?;
            if row_bytes == 0 || !data.len().is_multiple_of(row_bytes) {
                return Err(PredictorError::TruncatedRow);
            }
            if data.len() > max_out {
                return Err(PredictorError::LimitExceeded);
            }
            let mut out = data.to_vec();
            let stride = parms.colors;
            for row in out.chunks_exact_mut(row_bytes) {
                for i in stride..row_bytes {
                    row[i] = row[i].wrapping_add(row[i - stride]);
                }
            }
            Ok(out)
        }
        10..=15 => {
            let bits_per_pixel = parms
                .colors
                .checked_mul(parms.bits_per_component)
                .ok_or(PredictorError::LimitExceeded)?;
            let bpp = bits_per_pixel.div_ceil(8).max(1);
            let row_bits = bits_per_pixel
                .checked_mul(parms.columns)
                .ok_or(PredictorError::LimitExceeded)?;
            let row_bytes = row_bits.div_ceil(8);
            if row_bytes == 0 {
                return Err(PredictorError::Unsupported);
            }
            let encoded_row_len = row_bytes
                .checked_add(1)
                .ok_or(PredictorError::LimitExceeded)?;
            if !data.len().is_multiple_of(encoded_row_len) {
                return Err(PredictorError::TruncatedRow);
            }
            let rows = data.len() / encoded_row_len;
            let out_len = rows
                .checked_mul(row_bytes)
                .ok_or(PredictorError::LimitExceeded)?;
            if out_len > max_out {
                return Err(PredictorError::LimitExceeded);
            }
            let mut out = Vec::with_capacity(out_len);
            let mut prev = vec![0u8; row_bytes];
            let mut curr = vec![0u8; row_bytes];
            for chunk in data.chunks_exact(encoded_row_len) {
                let tag = chunk[0];
                let src = &chunk[1..];
                match tag {
                    0 => curr.copy_from_slice(src),
                    1 => {
                        for i in 0..row_bytes {
                            let left = if i >= bpp { curr[i - bpp] } else { 0 };
                            curr[i] = src[i].wrapping_add(left);
                        }
                    }
                    2 => {
                        for i in 0..row_bytes {
                            curr[i] = src[i].wrapping_add(prev[i]);
                        }
                    }
                    3 => {
                        for i in 0..row_bytes {
                            let left = if i >= bpp {
                                u16::from(curr[i - bpp])
                            } else {
                                0
                            };
                            let up = u16::from(prev[i]);
                            curr[i] = src[i].wrapping_add(((left + up) / 2) as u8);
                        }
                    }
                    4 => {
                        for i in 0..row_bytes {
                            let a = if i >= bpp { curr[i - bpp] } else { 0 };
                            let b = prev[i];
                            let c = if i >= bpp { prev[i - bpp] } else { 0 };
                            curr[i] = src[i].wrapping_add(paeth(a, b, c));
                        }
                    }
                    other => return Err(PredictorError::InvalidPngFilterTag(other)),
                }
                out.extend_from_slice(&curr);
                std::mem::swap(&mut prev, &mut curr);
            }
            Ok(out)
        }
        _ => Err(PredictorError::Unsupported),
    }
}

/// Pure-Rust PDF LZW encoder used by unit tests to verify 9..12-bit transitions,
/// `EarlyChange=0/1`, `CLEAR`, KwKwK, and 4096-entry table freeze.
#[cfg(test)]
pub(crate) fn encode_pdf_lzw(
    input: &[u8],
    early_change: bool,
    emit_clear_when_full: bool,
) -> Vec<u8> {
    use std::collections::HashMap;

    struct BitWriter {
        out: Vec<u8>,
        buf: u32,
        bits: u32,
    }
    impl BitWriter {
        fn new() -> Self {
            Self {
                out: Vec::new(),
                buf: 0,
                bits: 0,
            }
        }
        fn write(&mut self, code: u16, width: u32) {
            self.buf = (self.buf << width) | u32::from(code);
            self.bits += width;
            while self.bits >= 8 {
                self.bits -= 8;
                self.out.push(((self.buf >> self.bits) & 0xFF) as u8);
            }
        }
        fn finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                self.out.push(((self.buf << (8 - self.bits)) & 0xFF) as u8);
            }
            self.out
        }
    }

    let mut writer = BitWriter::new();
    let mut dict: HashMap<(u16, u8), u16> = HashMap::new();
    let mut code_size: u32 = 9;
    let mut next_code: usize = FIRST_CODE;

    writer.write(CLEAR_CODE, code_size);
    if input.is_empty() {
        writer.write(EOD_CODE, code_size);
        return writer.finish();
    }

    let mut prefix = u16::from(input[0]);
    for &byte in &input[1..] {
        if let Some(&next) = dict.get(&(prefix, byte)) {
            prefix = next;
        } else {
            writer.write(prefix, code_size);
            if next_code < MAX_TABLE_SIZE {
                dict.insert((prefix, byte), next_code as u16);
                next_code += 1;
                if code_size < 12 {
                    let threshold = if early_change {
                        1usize << code_size
                    } else {
                        (1usize << code_size) + 1
                    };
                    if next_code >= threshold {
                        code_size += 1;
                    }
                }
            } else if emit_clear_when_full {
                writer.write(CLEAR_CODE, code_size);
                dict.clear();
                code_size = 9;
                next_code = FIRST_CODE;
            }
            prefix = u16::from(byte);
        }
    }
    writer.write(prefix, code_size);
    writer.write(EOD_CODE, code_size);
    writer.finish()
}
