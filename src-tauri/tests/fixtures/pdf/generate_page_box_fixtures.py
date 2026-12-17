"""Generate the deterministic Prompt 14A page-box fixture.

Uses only the Python standard library and writes uncompressed PDF 1.7 objects with fixed
byte offsets, so the output is identical on every run. The generated file is committed;
tests never generate or download fixtures.

- page-boxes.pdf: four pages for page-box editing.
  The page tree root holds an inherited /MediaBox [0 0 612 792] and /CropBox [20 20 592 772].
  Page 1: no boxes of its own (both inherited); text and a /Text annotation.
  Page 2: its own CropBox written inverted ([560 750 40 30]), a BleedBox and a TrimBox; text.
  Page 3: /Rotate 90 and its own CropBox [30 70 530 720]; text.
  Page 4: /UserUnit 2 and its own MediaBox [0 0 300 400] (CropBox still inherited from the
  root, so it is clipped by the smaller MediaBox when displayed); text.

Usage: python3 generate_page_box_fixtures.py [--check]
"""

from __future__ import annotations

import argparse
import hashlib
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def stream(dictionary: bytes, data: bytes) -> bytes:
    return b"<< " + dictionary + b" /Length " + str(len(data)).encode() + b" >>\nstream\n" + data + b"\nendstream"


def build(objects: list[bytes], root: int) -> bytes:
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
    out += b"trailer\n" + trailer + b" >>\nstartxref\n" + str(xref).encode() + b"\n%%EOF\n"
    return bytes(out)


def page_boxes() -> bytes:
    # 1 catalog, 2 pages, 3 F1, 4 page1, 5 content1, 6 note, 7 page2, 8 content2,
    # 9 page3, 10 content3, 11 page4, 12 content4
    content1 = b"BT /F1 24 Tf 100 700 Td (Box one) Tj ET\nq 0 0 1 rg 100 300 200 100 re f Q"
    content2 = b"BT /F1 24 Tf 120 600 Td (Box two) Tj ET\nq 1 0 0 rg 70 70 50 50 re f Q"
    content3 = b"BT /F1 24 Tf 100 500 Td (Box three) Tj ET"
    content4 = b"BT /F1 20 Tf 40 300 Td (Box four) Tj ET"
    resources = b"/Resources << /Font << /F1 3 0 R >> >>"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [4 0 R 7 0 R 9 0 R 11 0 R] /Count 4"
        b" /MediaBox [0 0 612 792] /CropBox [20 20 592 772] >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
        b"<< /Type /Page /Parent 2 0 R " + resources + b" /Contents 5 0 R /Annots [6 0 R] >>",
        stream(b"", content1),
        b"<< /Type /Annot /Subtype /Text /Rect [400 600 420 620] /Contents (Note) /P 4 0 R >>",
        b"<< /Type /Page /Parent 2 0 R " + resources + b" /Contents 8 0 R"
        b" /CropBox [560 750 40 30] /BleedBox [50 40 550 740] /TrimBox [60 50 540 730] >>",
        stream(b"", content2),
        b"<< /Type /Page /Parent 2 0 R " + resources + b" /Contents 10 0 R"
        b" /Rotate 90 /CropBox [30 70 530 720] >>",
        stream(b"", content3),
        b"<< /Type /Page /Parent 2 0 R " + resources + b" /Contents 12 0 R"
        b" /UserUnit 2 /MediaBox [0 0 300 400] >>",
        stream(b"", content4),
    ]
    return build(objects, 1)


FIXTURES = {"page-boxes.pdf": page_boxes}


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
            if not path.exists() or path.read_bytes() != data:
                print(f"{name}: differs from generator output", file=sys.stderr)
                status = 1
            else:
                print(f"{name}: ok {digest}")
        else:
            path.write_bytes(data)
            print(f"{name}: {len(data)} bytes sha256 {digest}")
    return status


if __name__ == "__main__":
    raise SystemExit(main())
