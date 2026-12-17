"""Generate the deterministic Prompt 14B PDF/X readiness fixtures.

Uses only the Python standard library and writes uncompressed PDF objects with fixed byte
offsets, so the output is identical on every run. The generated files are committed; tests
never generate or download fixtures. Neither file is, or claims to be, a PDF/X file.

- pdfx4-readiness-marked.pdf (PDF 1.6): marked the way the public secondary sources describe
  PDF/X-4: a GTS_PDFX OutputIntent whose DestOutputProfile is a synthetic 128-byte ICC header
  (not a usable profile), XMP with xmp:CreateDate/ModifyDate/MetadataDate, dc:title,
  xmpMM:DocumentID/VersionID, pdfxid:GTS_PDFXVersion "PDF/X-4" and pdf:Trapped False, a
  matching Info dictionary, a TrimBox (page 1) and an ArtBox (page 2), vector content only and
  a text annotation outside every box.
- pdfx4-readiness-gaps.pdf (PDF 1.7): deliberate gaps: no OutputIntent, no XMP, a
  non-embedded Helvetica, a JavaScript OpenAction, a Screen annotation, a stream with external
  data (/F), an embedded-file name tree, page 1 without TrimBox/ArtBox and page 2 with both a
  TrimBox and an ArtBox plus a BleedBox smaller than the TrimBox.

Usage: python3 generate_pdf_x_readiness_fixtures.py [--check]
"""

from __future__ import annotations

import argparse
import hashlib
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def stream(dictionary: bytes, data: bytes) -> bytes:
    return b"<< " + dictionary + b" /Length " + str(len(data)).encode() + b" >>\nstream\n" + data + b"\nendstream"


def build(version: bytes, objects: list[bytes], root: int, info: int | None) -> bytes:
    out = bytearray(b"%PDF-" + version + b"\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for number, body in enumerate(objects, start=1):
        offsets.append(len(out))
        out += str(number).encode() + b" 0 obj\n" + body + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 " + str(len(objects) + 1).encode() + b"\n0000000000 65535 f \n"
    for offset in offsets:
        out += b"%010d 00000 n \n" % offset
    trailer = b"<< /Size " + str(len(objects) + 1).encode() + b" /Root " + str(root).encode() + b" 0 R"
    if info:
        trailer += b" /Info " + str(info).encode() + b" 0 R"
    trailer += b" /ID [<00112233445566778899aabbccddeeff> <00112233445566778899aabbccddeeff>]"
    out += b"trailer\n" + trailer + b" >>\nstartxref\n" + str(xref).encode() + b"\n%%EOF\n"
    return bytes(out)


def synthetic_icc_header() -> bytes:
    """A 128-byte ICC header only (size, 'prtr' class, CMYK, Lab PCS, 'acsp'); not a profile."""
    header = bytearray(128)
    header[0:4] = (128).to_bytes(4, "big")
    header[8:12] = bytes([4, 0x20, 0, 0])
    header[12:16] = b"prtr"
    header[16:20] = b"CMYK"
    header[20:24] = b"Lab "
    header[36:40] = b"acsp"
    return bytes(header)


XMP = b"""<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about=""
 xmlns:xmp="http://ns.adobe.com/xap/1.0/"
 xmlns:xmpMM="http://ns.adobe.com/xap/1.0/mm/"
 xmlns:pdf="http://ns.adobe.com/pdf/1.3/"
 xmlns:pdfxid="http://www.npes.org/pdfx/ns/id/"
 xmlns:dc="http://purl.org/dc/elements/1.1/"
 xmp:CreateDate="2026-12-15T10:00:00Z"
 xmp:ModifyDate="2026-12-15T10:00:00Z"
 xmp:MetadataDate="2026-12-15T10:00:00Z"
 xmpMM:DocumentID="uuid:7a1d6c2e-14b0-4c3a-9e2f-0d5b1f2a3c4d"
 xmpMM:VersionID="1"
 pdf:Trapped="False">
<pdfxid:GTS_PDFXVersion>PDF/X-4</pdfxid:GTS_PDFXVersion>
<dc:title><rdf:Alt><rdf:li xml:lang="x-default">Readiness sample</rdf:li></rdf:Alt></dc:title>
</rdf:Description>
</rdf:RDF>
</x:xmpmeta>
<?xpacket end="r"?>"""


def marked() -> bytes:
    # 1 catalog, 2 pages, 3 metadata, 4 output intent, 5 icc, 6 page1, 7 content1, 8 note,
    # 9 page2, 10 content2, 11 info
    content1 = b"q 0 0 0 1 k 72 600 200 100 re f Q"
    content2 = b"q 0.5 g 100 100 300 300 re f Q"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R /Metadata 3 0 R /OutputIntents [4 0 R] >>",
        b"<< /Type /Pages /Kids [6 0 R 9 0 R] /Count 2 /MediaBox [0 0 612 792] >>",
        stream(b"/Type /Metadata /Subtype /XML", XMP),
        b"<< /Type /OutputIntent /S /GTS_PDFX /OutputConditionIdentifier (Readiness test condition)"
        b" /RegistryName (http://www.color.org) /Info (Synthetic test output intent) /DestOutputProfile 5 0 R >>",
        stream(b"/N 4", synthetic_icc_header()),
        b"<< /Type /Page /Parent 2 0 R /Contents 7 0 R /Resources << >> /TrimBox [20 20 592 772]"
        b" /BleedBox [11 11 601 781] /Annots [8 0 R] >>",
        stream(b"", content1),
        b"<< /Type /Annot /Subtype /Text /Rect [0 0 8 8] /Contents (Outside every box) /P 6 0 R >>",
        b"<< /Type /Page /Parent 2 0 R /Contents 10 0 R /Resources << >> /ArtBox [90 90 410 410] >>",
        stream(b"", content2),
        b"<< /Title (Readiness sample) /Trapped /False /GTS_PDFXVersion (PDF/X-4) >>",
    ]
    return build(b"1.6", objects, 1, 11)


def gaps() -> bytes:
    # 1 catalog, 2 pages, 3 font, 4 page1, 5 content1, 6 js action, 7 page2, 8 content2,
    # 9 screen annot, 10 external stream, 11 names, 12 embedded-file tree, 13 filespec,
    # 14 embedded file, 15 info
    content1 = b"BT /F1 24 Tf 72 700 Td (Readiness gaps) Tj ET"
    content2 = b"q 1 0 0 rg 100 100 100 100 re f Q"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R /OpenAction 6 0 R /Names 11 0 R >>",
        b"<< /Type /Pages /Kids [4 0 R 7 0 R] /Count 2 /MediaBox [0 0 612 792] >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F1 3 0 R >> >> >>",
        stream(b"", content1),
        b"<< /Type /Action /S /JavaScript /JS (app.alert\\('x'\\);) >>",
        b"<< /Type /Page /Parent 2 0 R /Contents 8 0 R /Resources << /XObject << /Ext 10 0 R >> >>"
        b" /TrimBox [50 50 562 742] /ArtBox [60 60 552 732] /BleedBox [100 100 500 700] /Annots [9 0 R] >>",
        stream(b"", content2),
        b"<< /Type /Annot /Subtype /Screen /Rect [200 200 300 300] /P 7 0 R >>",
        b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray"
        b" /BitsPerComponent 8 /F (external-image.raw) /Length 0 >>\nstream\n\nendstream",
        b"<< /EmbeddedFiles 12 0 R >>",
        b"<< /Names [(note.txt) 13 0 R] >>",
        b"<< /Type /Filespec /F (note.txt) /UF (note.txt) /EF << /F 14 0 R >> >>",
        stream(b"/Type /EmbeddedFile", b"attached text"),
        b"<< /Title (Readiness gaps) >>",
    ]
    return build(b"1.7", objects, 1, 15)


FIXTURES = {"pdfx4-readiness-marked.pdf": marked, "pdfx4-readiness-gaps.pdf": gaps}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true", help="fail if a committed fixture differs")
    args = parser.parse_args()
    status = 0
    for name, generate in FIXTURES.items():
        data = generate()
        path = ROOT / name
        digest = hashlib.sha256(data).hexdigest()
        if args.check:
            same = path.is_file() and path.read_bytes() == data
            print(f"{name}: {'ok' if same else 'DIFFERS'} {digest}")
            status |= 0 if same else 1
        else:
            path.write_bytes(data)
            print(f"{name}: {len(data)} bytes sha256 {digest}")
    return status


if __name__ == "__main__":
    raise SystemExit(main())
