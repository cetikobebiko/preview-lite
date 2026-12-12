"""Generate the deterministic Prompt 13 auto-tagging fixtures.

Uses only the Python standard library and writes uncompressed PDF 1.7 objects with fixed
byte offsets, so the output is identical on every run. The generated files are committed;
tests never generate or download fixtures.

- a11y-untagged-mixed.pdf: three untagged pages for automatic tagging.
  Page 1: repeated header, a 22 pt heading, a two-line paragraph, a bulleted list, a 3x3 table
  with a bold header row (columns at 90/220/350 pt, apart from the 72 pt text edge), a link annotation, a vector rule and a page number.
  Page 2: repeated header, two text columns, an image XObject, a semi-transparent rectangle
  (ExtGState), a text annotation, a text-field widget and a page number.
  Page 3: /Rotate 90 with a CropBox, text, a Form XObject holding text, an image XObject and
  an inline image.
- a11y-tagged-simple.pdf: one page that is already tagged (StructTreeRoot, ParentTree,
  MarkInfo, MCIDs) for the "already tagged" refusal.

Usage: python3 generate_a11y_tagging_fixtures.py [--check]
"""

from __future__ import annotations

import argparse
import hashlib
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def stream(dictionary: bytes, data: bytes) -> bytes:
    return b"<< " + dictionary + b" /Length " + str(len(data)).encode() + b" >>\nstream\n" + data + b"\nendstream"


def build(objects: list[bytes], root: int, info: int | None) -> bytes:
    out = bytearray(b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n")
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
    out += b"trailer\n" + trailer + b" >>\nstartxref\n" + str(xref).encode() + b"\n%%EOF\n"
    return bytes(out)


def image_pixels() -> bytes:
    return bytes(value for y in range(8) for x in range(8) for value in (x * 30, y * 30, 120))


def untagged_mixed() -> bytes:
    # 1 catalog, 2 pages, 3 info, 4 F1, 5 F2, 6 GS1, 7 Im1, 8 Fx1,
    # 9 page1, 10 content1, 11 link, 12 page2, 13 content2, 14 note, 15 widget,
    # 16 page3, 17 content3
    page1 = b"\n".join(
        [
            b"BT /F1 9 Tf 72 760 Td (Fixture Report) Tj ET",
            b"BT /F2 22 Tf 72 700 Td (Annual Fixture Heading) Tj ET",
            b"BT /F1 11 Tf 72 670 Td (This first paragraph has two lines of ordinary body text so) Tj",
            b"0 -14 Td (that the export rules join them into a single paragraph.) Tj ET",
            b"BT /F1 11 Tf 80 620 Td (\\225) Tj 12 0 Td (First list item) Tj ET",
            b"BT /F1 11 Tf 80 604 Td (\\225) Tj 12 0 Td (Second list item) Tj ET",
            b"BT /F2 11 Tf 90 540 Td (Name) Tj ET BT /F2 11 Tf 220 540 Td (Value) Tj ET BT /F2 11 Tf 350 540 Td (Note) Tj ET",
            b"BT /F1 11 Tf 90 524 Td (Alpha) Tj ET BT /F1 11 Tf 220 524 Td (10) Tj ET BT /F1 11 Tf 350 524 Td (first) Tj ET",
            b"BT /F1 11 Tf 90 508 Td (Beta) Tj ET BT /F1 11 Tf 220 508 Td (20) Tj ET BT /F1 11 Tf 350 508 Td (second) Tj ET",
            b"q 0.5 w 0 0 0 RG 72 480 m 540 480 l S Q",
            b"BT /F1 11 Tf 72 450 Td (Closing paragraph with a link to the example site.) Tj ET",
            b"BT /F1 9 Tf 300 30 Td (1) Tj ET",
        ]
    )
    page2 = b"\n".join(
        [
            b"BT /F1 9 Tf 72 760 Td (Fixture Report) Tj ET",
            b"BT /F1 11 Tf 72 700 Td (Left column first line of text) Tj 0 -14 Td (left column second line here) Tj 0 -14 Td (left column third line ends.) Tj ET",
            b"BT /F1 11 Tf 330 700 Td (Right column first line text) Tj 0 -14 Td (right column second line here) Tj 0 -14 Td (right column third line ends.) Tj ET",
            b"q 120 0 0 90 72 520 cm /Im1 Do Q",
            b"q /GS1 gs 1 0 0 rg 300 520 120 60 re f Q",
            b"BT /F1 11 Tf 72 480 Td (Name:) Tj ET",
            b"BT /F1 9 Tf 300 30 Td (2) Tj ET",
        ]
    )
    inline = bytes(value * 16 for value in range(16))
    page3 = (
        b"BT /F1 14 Tf 60 700 Td (Rotated page text) Tj ET\n"
        b"q 1 0 0 1 300 600 cm /Fx1 Do Q\n"
        b"q 100 0 0 80 60 560 cm /Im1 Do Q\n"
        b"q 40 0 0 40 400 420 cm BI /W 4 /H 4 /CS /G /BPC 8 ID " + inline + b"\nEI Q\n"
        b"BT /F1 11 Tf 60 400 Td (Text after the inline image.) Tj ET"
    )
    resources = (
        b"<< /Font << /F1 4 0 R /F2 5 0 R >> /ExtGState << /GS1 6 0 R >> "
        b"/XObject << /Im1 7 0 R /Fx1 8 0 R >> >>"
    )
    box = b"/MediaBox [0 0 612 792]"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [15 0 R] /DA (/Helv 0 Tf 0 g) "
        b"/DR << /Font << /Helv 4 0 R >> >> >> >>",
        b"<< /Type /Pages /Kids [9 0 R 12 0 R 16 0 R] /Count 3 >>",
        b"<< /Title (A11y Tagging Fixture) /Producer (generate_a11y_tagging_fixtures.py) >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>",
        b"<< /Type /ExtGState /ca 0.5 /CA 0.5 >>",
        stream(
            b"/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8",
            image_pixels(),
        ),
        stream(
            b"/Type /XObject /Subtype /Form /BBox [0 0 150 60] /Resources << /Font << /F1 4 0 R >> >>",
            b"0 0.6 0 rg 0 0 150 60 re f BT /F1 12 Tf 0 0 0 rg 10 25 Td (Inside form) Tj ET",
        ),
        b"<< /Type /Page /Parent 2 0 R " + box + b" /Resources " + resources + b" /Contents 10 0 R /Annots [11 0 R] >>",
        stream(b"", page1),
        b"<< /Type /Annot /Subtype /Link /Rect [300 445 400 460] /Border [0 0 0] "
        b"/A << /S /URI /URI (https://example.com/) >> >>",
        b"<< /Type /Page /Parent 2 0 R " + box + b" /Resources " + resources + b" /Contents 13 0 R /Annots [14 0 R 15 0 R] >>",
        stream(b"", page2),
        b"<< /Type /Annot /Subtype /Text /Rect [450 700 470 720] /Contents (Fixture note) /F 4 >>",
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [120 474 300 490] /F 4 /P 12 0 R "
        b"/DA (/Helv 11 Tf 0 g) /MK << /BC [0 0 0] >> >>",
        b"<< /Type /Page /Parent 2 0 R " + box + b" /CropBox [36 300 576 760] /Rotate 90 /Resources "
        + resources
        + b" /Contents 17 0 R >>",
        stream(b"", page3),
    ]
    return build(objects, root=1, info=3)


def tagged_simple() -> bytes:
    # 1 catalog, 2 pages, 3 page, 4 content, 5 font, 6 root, 7 doc, 8 H1, 9 P, 10 parents
    content = (
        b"/H1 <</MCID 0>> BDC BT /F1 20 Tf 72 700 Td (Tagged heading) Tj ET EMC\n"
        b"/P <</MCID 1>> BDC BT /F1 11 Tf 72 670 Td (A tagged paragraph.) Tj ET EMC"
    )
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 6 0 R /MarkInfo << /Marked true >> /Lang (en) >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> "
        b"/Contents 4 0 R /StructParents 0 /Tabs /S >>",
        stream(b"", content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        b"<< /Type /StructTreeRoot /K 7 0 R /ParentTree << /Nums [0 10 0 R] >> /ParentTreeNextKey 1 >>",
        b"<< /Type /StructElem /S /Document /P 6 0 R /K [8 0 R 9 0 R] >>",
        b"<< /Type /StructElem /S /H1 /P 7 0 R /Pg 3 0 R /K [0] >>",
        b"<< /Type /StructElem /S /P /P 7 0 R /Pg 3 0 R /K [1] >>",
        b"[8 0 R 9 0 R]",
    ]
    return build(objects, root=1, info=None)


FIXTURES = {
    "a11y-untagged-mixed.pdf": untagged_mixed,
    "a11y-tagged-simple.pdf": tagged_simple,
}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="only compare with the committed files")
    args = parser.parse_args()
    status = 0
    for name, make in FIXTURES.items():
        data = make()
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
    sys.exit(main())
