// Copyright (c) 2026 ArtCraft Team and the PdfCraft contributors.
// Licensed under the MIT License; see src-tauri/licenses/pdfcraft.txt.
//
// Ported from PdfCraft 0.14.0, crates/export/src/zip.rs (MIT OR Apache-2.0, used under MIT).
// Changes from the original: deflate uses miniz_oxide (already a dependency) instead of flate2, and `add` lost its
// `compress` flag: precompressed media formats and empty entries are stored directly; other entries are deflated when
// that makes them smaller and stored otherwise.

//! A minimal zip writer (deflated or stored entries, no zip64) for Office files.

pub(super) fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *e = c;
        }
        t
    });
    let mut c = 0xFFFF_FFFFu32;
    for b in data {
        c = table[((c ^ *b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

/// Whether `name` has an extension whose payload is already compressed, so running deflate would
/// spend CPU and memory only to fall back to stored.
fn is_precompressed(name: &str) -> bool {
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("webp")
}

/// Builds a zip archive in memory.
#[derive(Default)]
pub struct Zip {
    out: Vec<u8>,
    central: Vec<u8>,
    count: u16,
}

impl Zip {
    /// Add a file: precompressed image formats and empty payloads are stored directly; other
    /// entries are deflated when that makes them smaller and stored otherwise.
    pub fn add(&mut self, name: &str, data: &[u8]) {
        let crc = crc32(data);
        let deflated = if data.is_empty() || is_precompressed(name) {
            None
        } else {
            let compressed = miniz_oxide::deflate::compress_to_vec(data, 6);
            (compressed.len() < data.len()).then_some(compressed)
        };
        let (method, body) = match deflated.as_deref() {
            Some(compressed) => (8u16, compressed),
            None => (0u16, data),
        };
        let offset = self.out.len() as u32;
        let header = |sig: u32, central: bool| {
            let mut h = Vec::new();
            h.extend(sig.to_le_bytes());
            if central {
                h.extend(20u16.to_le_bytes()); // made by
            }
            h.extend(20u16.to_le_bytes()); // version needed
            h.extend(0x0800u16.to_le_bytes()); // UTF-8 names
            h.extend(method.to_le_bytes());
            h.extend([0, 0, 0x21, 0]); // 00:00, 1980-01-01 (a zero date is not a valid DOS date)
            h.extend(crc.to_le_bytes());
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((data.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes()); // extra
            if central {
                h.extend(0u16.to_le_bytes()); // comment
                h.extend(0u16.to_le_bytes()); // disk
                h.extend(0u16.to_le_bytes()); // internal attributes
                h.extend(0u32.to_le_bytes()); // external attributes
                h.extend(offset.to_le_bytes());
            }
            h.extend(name.as_bytes());
            h
        };
        self.out.extend(header(0x0403_4b50, false));
        self.out.extend(body);
        self.central.extend(header(0x0201_4b50, true));
        self.count += 1;
    }

    pub fn finish(mut self) -> Vec<u8> {
        let start = self.out.len() as u32;
        let size = self.central.len() as u32;
        self.out.append(&mut self.central);
        self.out.extend(0x0605_4b50u32.to_le_bytes());
        self.out.extend([0u8; 4]);
        self.out.extend(self.count.to_le_bytes());
        self.out.extend(self.count.to_le_bytes());
        self.out.extend(size.to_le_bytes());
        self.out.extend(start.to_le_bytes());
        self.out.extend(0u16.to_le_bytes());
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX_INFLATE: usize = 64 << 20;

    #[derive(Debug)]
    struct ParsedEntry {
        name: String,
        method: u16,
        crc: u32,
        compressed_size: usize,
        uncompressed_size: usize,
        data: Vec<u8>,
    }

    fn read_u16(buf: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([buf[at], buf[at + 1]])
    }

    fn read_u32(buf: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]])
    }

    /// Parses local headers, central directory entries, and EOCD, asserting they agree on every
    /// field (offset, method, CRC-32, sizes, name) and inflating with a bounded limit.
    fn parse_and_verify(zip: &[u8]) -> Vec<ParsedEntry> {
        let mut local_entries = Vec::new();
        let mut local_offsets = Vec::new();
        let mut i = 0;
        while zip.get(i..i + 4) == Some(b"PK\x03\x04".as_slice()) {
            let version = read_u16(zip, i + 4);
            let flags = read_u16(zip, i + 6);
            let method = read_u16(zip, i + 8);
            let crc = read_u32(zip, i + 14);
            let comp = read_u32(zip, i + 18) as usize;
            let raw = read_u32(zip, i + 22) as usize;
            let name_len = read_u16(zip, i + 26) as usize;
            let extra_len = read_u16(zip, i + 28) as usize;
            assert_eq!(version, 20, "version needed");
            assert_eq!(flags, 0x0800, "UTF-8 flag");
            let name_end = i + 30 + name_len;
            let data_start = name_end + extra_len;
            let name = String::from_utf8(zip[i + 30..name_end].to_vec()).expect("UTF-8 name");
            let body = &zip[data_start..data_start + comp];
            let data = match method {
                0 => body.to_vec(),
                8 => miniz_oxide::inflate::decompress_to_vec_with_limit(body, MAX_INFLATE)
                    .expect("valid deflate within limit"),
                m => panic!("{name}: unexpected method {m}"),
            };
            assert_eq!(data.len(), raw, "{name}: local uncompressed length");
            assert_eq!(crc32(&data), crc, "{name}: local CRC-32");
            local_offsets.push(i as u32);
            local_entries.push(ParsedEntry {
                name,
                method,
                crc,
                compressed_size: comp,
                uncompressed_size: raw,
                data,
            });
            i = data_start + comp;
        }

        let central_start = i;
        let mut central_count = 0usize;
        while zip.get(i..i + 4) == Some(b"PK\x01\x02".as_slice()) {
            let made_by = read_u16(zip, i + 4);
            let version = read_u16(zip, i + 6);
            let flags = read_u16(zip, i + 8);
            let method = read_u16(zip, i + 10);
            let crc = read_u32(zip, i + 16);
            let comp = read_u32(zip, i + 20) as usize;
            let raw = read_u32(zip, i + 24) as usize;
            let name_len = read_u16(zip, i + 28) as usize;
            let extra_len = read_u16(zip, i + 30) as usize;
            let comment_len = read_u16(zip, i + 32) as usize;
            let local_offset = read_u32(zip, i + 42);
            let name = String::from_utf8(zip[i + 46..i + 46 + name_len].to_vec()).unwrap();
            let entry = &local_entries[central_count];
            assert_eq!(made_by, 20);
            assert_eq!(version, 20);
            assert_eq!(flags, 0x0800);
            assert_eq!(name, entry.name);
            assert_eq!(method, entry.method);
            assert_eq!(crc, entry.crc);
            assert_eq!(comp, entry.compressed_size);
            assert_eq!(raw, entry.uncompressed_size);
            assert_eq!(local_offset, local_offsets[central_count]);
            central_count += 1;
            i += 46 + name_len + extra_len + comment_len;
        }
        assert_eq!(central_count, local_entries.len(), "CD entry count");
        let central_size = i - central_start;

        assert_eq!(zip.get(i..i + 4), Some(b"PK\x05\x06".as_slice()), "EOCD");
        assert_eq!(read_u16(zip, i + 8) as usize, local_entries.len());
        assert_eq!(read_u16(zip, i + 10) as usize, local_entries.len());
        assert_eq!(read_u32(zip, i + 12) as usize, central_size);
        assert_eq!(read_u32(zip, i + 16) as usize, central_start);
        assert_eq!(read_u16(zip, i + 20), 0, "EOCD comment length");
        assert_eq!(i + 22, zip.len(), "no trailing bytes after EOCD");
        local_entries
    }

    #[test]
    fn crc_matches_the_reference() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn archive_has_both_directories() {
        let mut z = Zip::default();
        z.add("a.txt", b"hello hello hello");
        z.add("b.png", b"\x89PNG");
        let b = z.finish();
        let entries = parse_and_verify(&b);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].data, b"hello hello hello");
        assert_eq!(entries[1].data, b"\x89PNG");
    }

    #[test]
    fn compressible_entries_are_deflated_and_inflate_back() {
        let text = "<w:p>merhaba dünya</w:p>".repeat(200);
        let mut z = Zip::default();
        z.add("word/document.xml", text.as_bytes());
        z.add("media/image1.png", b"\x89PNG");
        let b = z.finish();
        let entries = parse_and_verify(&b);
        assert_eq!(entries[0].method, 8);
        assert!(
            entries[0].compressed_size < text.len() / 10,
            "{}",
            entries[0].compressed_size
        );
        assert_eq!(entries[0].data, text.as_bytes());
        assert_eq!(entries[1].method, 0);
        assert_eq!(entries[1].data, b"\x89PNG");
    }

    #[test]
    fn precompressed_media_extensions_and_empty_entries_always_stay_stored() {
        // Highly repetitive payload that deflate would shrink dramatically if attempted;
        // precompressed media extensions must still skip deflate and stay stored (method 0).
        let repetitive = vec![b'A'; 4096];
        let mut z = Zip::default();
        for name in [
            "media/a.png",
            "media/B.PNG",
            "media/c.jpg",
            "media/D.JPG",
            "media/e.jpeg",
            "media/F.JPEG",
            "media/g.webp",
            "media/H.WeBp",
        ] {
            z.add(name, &repetitive);
        }
        z.add("empty.xml", b"");
        let entries = parse_and_verify(&z.finish());
        assert_eq!(entries.len(), 9);
        for entry in &entries {
            assert_eq!(entry.method, 0, "{} must stay stored", entry.name);
            assert_eq!(entry.compressed_size, entry.uncompressed_size);
        }
        assert!(entries[8].data.is_empty());
    }

    #[test]
    fn incompressible_data_falls_back_to_stored() {
        // Deterministic pseudo-random bytes that deflate cannot shrink.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let random: Vec<u8> = (0..512)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                (state >> 56) as u8
            })
            .collect();
        let mut z = Zip::default();
        z.add("payload.bin", &random);
        z.add("tiny.xml", b"x");
        let entries = parse_and_verify(&z.finish());
        for entry in &entries {
            assert_eq!(
                entry.method, 0,
                "{} should fall back to stored when deflate does not shrink it",
                entry.name
            );
            assert_eq!(entry.compressed_size, entry.uncompressed_size);
        }
        assert_eq!(entries[0].data, random);
        assert_eq!(entries[1].data, b"x");
    }
}
