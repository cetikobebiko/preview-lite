//! Pure-Rust ITU-T T.6 (CCITT Group 4 / MMR) 1-bit bi-level image encoder.
//!
//! Produces streams compatible with PDF `/Filter /CCITTFaxDecode` and
//! `/DecodeParms << /K -1 /EndOfBlock true /BlackIs1 false /Columns w /Rows h >>`.
//!
//! Polarity convention:
//! - Input pixels are 8-bit grayscale (`< 128` = black, `>= 128` = white).
//! - With `/BlackIs1 false`, CCITT white runs decode to PDF sample `1` (white) and black runs
//!   decode to PDF sample `0` (black) under `/ColorSpace /DeviceGray`.

/// `(code_bits, bit_length)` for MSB-first T.4 / T.6 Huffman codes.
type Code = (u16, u8);

// ITU-T T.4 Table 1 — Terminating codes (0..=63) for White runs.
const WHITE_TERM: [Code; 64] = [
    (0b00110101, 8), // 0
    (0b000111, 6),   // 1
    (0b0111, 4),     // 2
    (0b1000, 4),     // 3
    (0b1011, 4),     // 4
    (0b1100, 4),     // 5
    (0b1110, 4),     // 6
    (0b1111, 4),     // 7
    (0b10011, 5),    // 8
    (0b10100, 5),    // 9
    (0b00111, 5),    // 10
    (0b01000, 5),    // 11
    (0b001000, 6),   // 12
    (0b000011, 6),   // 13
    (0b110100, 6),   // 14
    (0b110101, 6),   // 15
    (0b101010, 6),   // 16
    (0b101011, 6),   // 17
    (0b0100111, 7),  // 18
    (0b0001100, 7),  // 19
    (0b0001000, 7),  // 20
    (0b0010111, 7),  // 21
    (0b0000011, 7),  // 22
    (0b0000100, 7),  // 23
    (0b0101000, 7),  // 24
    (0b0101011, 7),  // 25
    (0b0010011, 7),  // 26
    (0b0100100, 7),  // 27
    (0b0011000, 7),  // 28
    (0b00000010, 8), // 29
    (0b00000011, 8), // 30
    (0b00011010, 8), // 31
    (0b00011011, 8), // 32
    (0b00010010, 8), // 33
    (0b00010011, 8), // 34
    (0b00010100, 8), // 35
    (0b00010101, 8), // 36
    (0b00010110, 8), // 37
    (0b00010111, 8), // 38
    (0b00101000, 8), // 39
    (0b00101001, 8), // 40
    (0b00101010, 8), // 41
    (0b00101011, 8), // 42
    (0b00101100, 8), // 43
    (0b00101101, 8), // 44
    (0b00000100, 8), // 45
    (0b00000101, 8), // 46
    (0b00001010, 8), // 47
    (0b00001011, 8), // 48
    (0b01010010, 8), // 49
    (0b01010011, 8), // 50
    (0b01010100, 8), // 51
    (0b01010101, 8), // 52
    (0b00100100, 8), // 53
    (0b00100101, 8), // 54
    (0b01011000, 8), // 55
    (0b01011001, 8), // 56
    (0b01011010, 8), // 57
    (0b01011011, 8), // 58
    (0b01001010, 8), // 59
    (0b01001011, 8), // 60
    (0b00110010, 8), // 61
    (0b00110011, 8), // 62
    (0b00110100, 8), // 63
];

// ITU-T T.4 Table 1 — Terminating codes (0..=63) for Black runs.
const BLACK_TERM: [Code; 64] = [
    (0b0000110111, 10),   // 0
    (0b010, 3),           // 1
    (0b11, 2),            // 2
    (0b10, 2),            // 3
    (0b011, 3),           // 4
    (0b0011, 4),          // 5
    (0b0010, 4),          // 6
    (0b00011, 5),         // 7
    (0b000101, 6),        // 8
    (0b000100, 6),        // 9
    (0b0000100, 7),       // 10
    (0b0000101, 7),       // 11
    (0b0000111, 7),       // 12
    (0b00000100, 8),      // 13
    (0b00000111, 8),      // 14
    (0b000011000, 9),     // 15
    (0b0000010111, 10),   // 16
    (0b0000011000, 10),   // 17
    (0b0000001000, 10),   // 18
    (0b00001100111, 11),  // 19
    (0b00001101000, 11),  // 20
    (0b00001101100, 11),  // 21
    (0b00000110111, 11),  // 22
    (0b00000101000, 11),  // 23
    (0b00000010111, 11),  // 24
    (0b00000011000, 11),  // 25
    (0b000011001010, 12), // 26
    (0b000011001011, 12), // 27
    (0b000011001100, 12), // 28
    (0b000011001101, 12), // 29
    (0b000001101000, 12), // 30
    (0b000001101001, 12), // 31
    (0b000001101010, 12), // 32
    (0b000001101011, 12), // 33
    (0b000011010010, 12), // 34
    (0b000011010011, 12), // 35
    (0b000011010100, 12), // 36
    (0b000011010101, 12), // 37
    (0b000011010110, 12), // 38
    (0b000011010111, 12), // 39
    (0b000001101100, 12), // 40
    (0b000001101101, 12), // 41
    (0b000011011010, 12), // 42
    (0b000011011011, 12), // 43
    (0b000001010100, 12), // 44
    (0b000001010101, 12), // 45
    (0b000001010110, 12), // 46
    (0b000001010111, 12), // 47
    (0b000001100100, 12), // 48
    (0b000001100101, 12), // 49
    (0b000001010010, 12), // 50
    (0b000001010011, 12), // 51
    (0b000000100100, 12), // 52
    (0b000000110111, 12), // 53
    (0b000000111000, 12), // 54
    (0b000000100111, 12), // 55
    (0b000000101000, 12), // 56
    (0b000001011000, 12), // 57
    (0b000001011001, 12), // 58
    (0b000000101011, 12), // 59
    (0b000000101100, 12), // 60
    (0b000001011010, 12), // 61
    (0b000001100110, 12), // 62
    (0b000001100111, 12), // 63
];

// ITU-T T.4 Table 2 — Make-up codes (64..=1728, step 64) for White runs.
const WHITE_MAKEUP: [Code; 27] = [
    (0b11011, 5),     // 64
    (0b10010, 5),     // 128
    (0b010111, 6),    // 192
    (0b0110111, 7),   // 256
    (0b00110110, 8),  // 320
    (0b00110111, 8),  // 384
    (0b01100100, 8),  // 448
    (0b01100101, 8),  // 512
    (0b01101000, 8),  // 576
    (0b01100111, 8),  // 640
    (0b011001100, 9), // 704
    (0b011001101, 9), // 768
    (0b011010010, 9), // 832
    (0b011010011, 9), // 896
    (0b011010100, 9), // 960
    (0b011010101, 9), // 1024
    (0b011010110, 9), // 1088
    (0b011010111, 9), // 1152
    (0b011011000, 9), // 1216
    (0b011011001, 9), // 1280
    (0b011011010, 9), // 1344
    (0b011011011, 9), // 1408
    (0b010011000, 9), // 1472
    (0b010011001, 9), // 1536
    (0b010011010, 9), // 1600
    (0b011000, 6),    // 1664
    (0b010011011, 9), // 1728
];

// ITU-T T.4 Table 2 — Make-up codes (64..=1728, step 64) for Black runs.
const BLACK_MAKEUP: [Code; 27] = [
    (0b0000001111, 10),    // 64
    (0b000011001000, 12),  // 128
    (0b000011001001, 12),  // 192
    (0b000001011011, 12),  // 256
    (0b000000110011, 12),  // 320
    (0b000000110100, 12),  // 384
    (0b000000110101, 12),  // 448
    (0b0000001101100, 13), // 512
    (0b0000001101101, 13), // 576
    (0b0000001001010, 13), // 640
    (0b0000001001011, 13), // 704
    (0b0000001001100, 13), // 768
    (0b0000001001101, 13), // 832
    (0b0000001110010, 13), // 896
    (0b0000001110011, 13), // 960
    (0b0000001110100, 13), // 1024
    (0b0000001110101, 13), // 1088
    (0b0000001110110, 13), // 1152
    (0b0000001110111, 13), // 1216
    (0b0000001010010, 13), // 1280
    (0b0000001010011, 13), // 1344
    (0b0000001010100, 13), // 1408
    (0b0000001010101, 13), // 1472
    (0b0000001011010, 13), // 1536
    (0b0000001011011, 13), // 1600
    (0b0000001100100, 13), // 1664
    (0b0000001100101, 13), // 1728
];

// ITU-T T.4 Table 2 — Extended make-up codes (1792..=2560, step 64), shared by White and Black.
const EXT_MAKEUP: [Code; 13] = [
    (0b00000001000, 11),  // 1792
    (0b00000001100, 11),  // 1856
    (0b00000001101, 11),  // 1920
    (0b000000010010, 12), // 1984
    (0b000000010011, 12), // 2048
    (0b000000010100, 12), // 2112
    (0b000000010101, 12), // 2176
    (0b000000010110, 12), // 2240
    (0b000000010111, 12), // 2304
    (0b000000011100, 12), // 2368
    (0b000000011101, 12), // 2432
    (0b000000011110, 12), // 2496
    (0b000000011111, 12), // 2560
];

struct BitWriter {
    out: Vec<u8>,
    buf: u32,
    bits: u32,
}

impl BitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn write(&mut self, code: u32, len: u8) {
        let len = u32::from(len);
        self.buf = (self.buf << len) | code;
        self.bits += len;
        while self.bits >= 8 {
            self.bits -= 8;
            self.out.push(((self.buf >> self.bits) & 0xFF) as u8);
        }
    }

    fn write_run(&mut self, mut run: usize, is_black: bool) {
        while run >= 2560 {
            let (code, len) = EXT_MAKEUP[12];
            self.write(u32::from(code), len);
            run -= 2560;
        }
        if run >= 64 {
            let mult = run / 64;
            let (code, len) = if mult <= 27 {
                if is_black {
                    BLACK_MAKEUP[mult - 1]
                } else {
                    WHITE_MAKEUP[mult - 1]
                }
            } else {
                EXT_MAKEUP[mult - 28]
            };
            self.write(u32::from(code), len);
            run %= 64;
        }
        let (code, len) = if is_black {
            BLACK_TERM[run]
        } else {
            WHITE_TERM[run]
        };
        self.write(u32::from(code), len);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.out.push(((self.buf << (8 - self.bits)) & 0xFF) as u8);
        }
        self.out
    }
}

/// Finds the next changing element on `line` strictly to the right of `pos` (where `pos == -1`
/// is an imaginary white pixel to the left of column 0). Returns `width` if none exists.
#[inline]
fn next_changing(line: &[bool], pos: isize, current_color: bool) -> usize {
    let w = line.len();
    let start = if pos < 0 { 0 } else { (pos as usize) + 1 };
    let mut x = start;
    while x < w && line[x] == current_color {
        x += 1;
    }
    x
}

/// Finds `b1`: the first changing element on `ref_line` strictly to the right of `a0` whose
/// color is opposite to `a0_color`. Returns `width` if none exists.
#[inline]
fn find_b1(ref_line: &[bool], a0: isize, a0_color: bool) -> usize {
    let w = ref_line.len();
    let start = if a0 < 0 { 0 } else { (a0 as usize) + 1 };
    for x in start..w {
        let prev = if x == 0 { false } else { ref_line[x - 1] };
        let cur = ref_line[x];
        if cur != prev && cur != a0_color {
            return x;
        }
    }
    w
}

/// Encodes an 8-bit grayscale image (`< 128` = black, `>= 128` = white) of `width × height`
/// pixels into ITU-T T.6 CCITT Group 4 format with a 24-bit EOFB trailer.
pub(crate) fn encode_g4(gray: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || gray.len() != width.checked_mul(height)? {
        return None;
    }

    let mut writer = BitWriter::new((width * height / 16).max(32));
    // `false` = white, `true` = black.
    let mut ref_line = vec![false; width];
    let mut cur_line = vec![false; width];

    for row in gray.chunks_exact(width) {
        for (dst, &px) in cur_line.iter_mut().zip(row) {
            *dst = px < 128;
        }

        let mut a0: isize = -1;
        let mut a0_color = false; // imaginary pixel at -1 is white

        while a0 < width as isize {
            let a1 = next_changing(&cur_line, a0, a0_color);
            let b1 = find_b1(&ref_line, a0, a0_color);
            let b2 = if b1 < width {
                next_changing(&ref_line, b1 as isize, ref_line[b1])
            } else {
                width
            };

            if b2 < a1 {
                // Pass mode: 0001
                writer.write(0b0001, 4);
                a0 = b2 as isize;
                // `a0_color` remains unchanged after Pass mode.
            } else {
                let diff = a1 as isize - b1 as isize;
                if (-3..=3).contains(&diff) {
                    // Vertical mode
                    match diff {
                        0 => writer.write(0b1, 1),
                        1 => writer.write(0b011, 3),
                        2 => writer.write(0b000011, 6),
                        3 => writer.write(0b0000011, 7),
                        -1 => writer.write(0b010, 3),
                        -2 => writer.write(0b000010, 6),
                        -3 => writer.write(0b0000010, 7),
                        _ => unreachable!(),
                    }
                    a0 = a1 as isize;
                    a0_color = !a0_color;
                } else {
                    // Horizontal mode: 001 + M(a0a1) + M(a1a2)
                    let a2 = if a1 < width {
                        next_changing(&cur_line, a1 as isize, !a0_color)
                    } else {
                        width
                    };
                    let a0_pos = if a0 < 0 { 0 } else { a0 as usize };
                    let run1 = a1 - a0_pos;
                    let run2 = a2 - a1;
                    writer.write(0b001, 3);
                    writer.write_run(run1, a0_color);
                    writer.write_run(run2, !a0_color);
                    a0 = a2 as isize;
                    // After two color flips, `a0_color` is unchanged.
                }
            }
        }

        std::mem::swap(&mut ref_line, &mut cur_line);
    }

    // End Of Facsimile Block (EOFB): two 12-bit EOL codes (000000000001 x 2).
    writer.write(0b000000000001, 12);
    writer.write(0b000000000001, 12);
    Some(writer.finish())
}

/// Packs 8-bit grayscale (`< 128` = black `0`, `>= 128` = white `1`) into 1-bit MSB-first
/// row-aligned bytes for `/BitsPerComponent 1 /ColorSpace /DeviceGray /Filter /FlateDecode`.
pub(crate) fn pack_1bit_rows(gray: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || gray.len() != width.checked_mul(height)? {
        return None;
    }
    let row_bytes = width.div_ceil(8);
    let mut out = vec![0u8; row_bytes.checked_mul(height)?];
    for (y, row) in gray.chunks_exact(width).enumerate() {
        let dst = &mut out[y * row_bytes..(y + 1) * row_bytes];
        for (x, &px) in row.iter().enumerate() {
            if px >= 128 {
                dst[x >> 3] |= 0x80 >> (x & 7);
            }
        }
    }
    Some(out)
}
