#!/usr/bin/env python3
"""Synthetic document-text checks; only hosted mode uses real tools."""

from __future__ import annotations

from contextlib import contextmanager
import json
import math
import os
from pathlib import Path
import random
import re
import shlex
import shutil
import struct
import subprocess as sp
import sys
import tempfile
import time
from typing import NamedTuple
import zlib

ROOT = Path(__file__).resolve().parents[2]
CLI = ROOT / "target/debug/milton"
PNG = b"\x89PNG\r\n\x1a\n"
DPI = 300
LANGUAGES = ["nld", "eng"]
PAGES = 30
TIME_LIMIT = 10 * PAGES  # seconds, including all renders and recognition
TOOLS = ("pdftotext", "pdftoppm", "tesseract")
CHECK_ERRORS = (AssertionError, AttributeError, KeyError, ValueError, OSError, sp.TimeoutExpired)

CASES = (
    ("Direct PDF text, accents, euro sign, grouped IBAN and amount", ("invoice.pdf",)),
    ("Same invoice in JPEG, PNG and TIFF", ("invoice.jpg", "invoice.png", "invoice.tiff")),
    ("Image-only PDF wrapping the JPEG", ("scan.pdf",)),
    ("Typed, scanned and signed scanned pages in order", ("mixed.pdf",)),
    ("90° and 180° photos and a noisy 2° scan", ("sideways.jpg", "upside-down.jpg", "skew.png")),
    ("Two different pages in one TIFF", ("bundle.tiff",)),
    ("Blank scanned page is not a failure", ("blank.pdf",)),
    ("Open password and copy restriction", ("password.pdf", "no-copy.pdf")),
    ("Shifted PDF header and joined fi/fl", ("shifted.pdf", "ligatures.pdf")),
    ("Broken PDF and JPEG fail and are retried", ("broken.pdf", "broken.jpg")),
    ("Repeat starts no tools; moved text returns after refresh and read", ()),
    ("macOS last-used attribute does not hide text", ()),
    ("Dutch tax words using nld+eng from milton.toml", ("tax.png",)),
    ("About 50 MB and 30 scanned pages", ("large.pdf",)),
    ("Every original retains its exact bytes", ()),
)
HOSTED_ONLY = {"invoice.jpg", "sideways.jpg", "upside-down.jpg", "password.pdf", "no-copy.pdf"}

INVOICE = """Invoice for office furnishings
Café Oriole - reële kosten
Invoice number: SABLE4827
Customer: Maribel Verhoeven
Amount due: EUR 12847
Deposit received: €250
Bank account: NL00 ZZZZ 0123 4567 89
Invoice total: EUR 31.906,50
Please include the invoice number with the payment.
The furniture will be delivered on Tuesday morning.
Our driver will call the reception desk on arrival.
The price includes assembly and packaging removal.
Keep this document for your accounting records.
Contact the accounts team with any questions.
Thank you for your order and prompt payment."""
RENTAL = """Rental agreement for the garden apartment
Tenant: Helena Winterfield
Monthly rent: EUR 1365
The rent is due on the first day of each month.
The tenant will receive two keys before moving in.
The landlord will arrange repairs to the heating.
The entrance and courtyard are shared with others.
Both parties retain a copy of this agreement.
The tenancy begins on the date shown below."""
TAX = """Belastingaanslag voor het afgelopen jaar
Belastingplichtige: Linde Zilverbeek
Aanslagnummer: MEREL5739
Te betalen bedrag: EUR 2794
De betaling moet binnen zes weken binnen zijn.
Vermeld het aanslagnummer bij de overschrijving.
U kunt schriftelijk bezwaar maken tegen dit besluit.
Bewaar deze brief bij uw financiële administratie.
Neem bij vragen contact op met de gemeente."""
INVOICE_WORDS = ("Verhoeven", "SABLE4827", "12847")
TAX_WORDS = ("Belastingaanslag", "Belastingplichtige", "Zilverbeek", "MEREL5739", "2794")


class Raster(NamedTuple):
    width: int
    height: int
    data: bytes


class Page(NamedTuple):
    text: str = ""
    image: Raster | None = None
    rotate: int = 0


def run(*args, code=0, timeout=30, **options):
    out = sp.run(args, capture_output=True, encoding="utf-8", errors="replace", timeout=timeout, **options)
    assert out.returncode == code, (f"{shlex.join(map(str, args))}: exit {out.returncode}, expected {code}"
                                    f"\n{out.stdout}{out.stderr}")
    return out


def stream(data, attrs=b""):
    return b"<< /Length %d %s >>\nstream\n" % (len(data), attrs) + data + b"\nendstream"


def pdf(path, *pages, prefix=b"", ligatures=False):
    font = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>", None, font]

    def obj(value):
        objects.append(value)
        return b"%d 0 R" % len(objects)

    if ligatures:
        cmap = obj(stream(b"""/CIDInit /ProcSet findresource begin
12 dict begin begincmap
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def
/CMapName /Synthetic def /CMapType 2 def
1 begincodespacerange <00> <ff> endcodespacerange
1 beginbfrange <20> <7e> <0020> endbfrange
2 beginbfchar <fe> <fb01> <ff> <fb02> endbfchar
endcmap CMapName currentdict /CMap defineresource pop end end"""))
        objects[2] = (b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode " + cmap
                      + b" /Encoding << /BaseEncoding /WinAnsiEncoding /Differences [254 /fi /fl] >> >>")

    kids = []
    for page in pages:
        resources, ops = b"/Font << /F 3 0 R >>", b""
        if page.image:
            w, h, data = page.image
            jpeg = data.startswith(b"\xff\xd8\xff")
            attrs = b"/Type /XObject /Subtype /Image /Width %d /Height %d /BitsPerComponent 8 " % (w, h)
            attrs += b"/ColorSpace /DeviceRGB /Filter /DCTDecode" if jpeg else b"/ColorSpace /DeviceGray"
            resources += b" /XObject << /Im " + obj(stream(data, attrs)) + b" >>"
            ops += b"q 612 0 0 792 0 0 cm /Im Do Q\n"
        if page.text:
            y = 736 if page.image else 684  # Leave a clear margin for the signing line.
            ops += b"BT /F 18 Tf 26 TL 58 %d Td\n" % y
            for line in page.text.splitlines():
                raw = line.replace("ﬁ", "þ").replace("ﬂ", "ÿ").encode("cp1252")
                ops += b"<%s> Tj T*\n" % raw.hex().encode("ascii")
            ops += b"ET"
        kids.append(obj(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate %d " % page.rotate
                        + b"/Resources << " + resources + b" >> /Contents " + obj(stream(ops)) + b" >>"))
    objects[1] = b"<< /Type /Pages /Count %d /Kids [%s] >>" % (len(kids), b" ".join(kids))
    with path.open("wb") as out:
        out.write(prefix + b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
        offsets = []
        # The shifted fixture is an otherwise ordinary PDF with a leading blank line.
        for number, body in enumerate(objects, 1):
            offsets.append(out.tell() - len(prefix))
            out.write(b"%d 0 obj\n" % number + body + b"\nendobj\n")
        start = out.tell() - len(prefix)
        out.write(b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1))
        for offset in offsets:
            out.write(b"%010d 00000 n \n" % offset)
        out.write(b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, start))


def png(path, image):
    def chunk(tag, payload):
        return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", zlib.crc32(tag + payload))

    w, h, data = image
    scanlines = b"".join(b"\0" + data[i:i + w] for i in range(0, len(data), w))
    ppm = round(DPI / 0.0254)
    path.write_bytes(PNG + chunk(b"IHDR", struct.pack(">2I5B", w, h, 8, 0, 0, 0, 0))
                     + chunk(b"pHYs", struct.pack(">2IB", ppm, ppm, 1))
                     + chunk(b"IDAT", zlib.compress(scanlines)) + chunk(b"IEND", b""))


def tiff(path, *images):
    # Classic little-endian TIFF: one uncompressed 8-bit grayscale strip per IFD.
    data = bytearray(b"II*\0\x08\0\0\0")
    for number, (w, h, pixels) in enumerate(images, 1):
        resolution = len(data) + 2 + 12 * 12 + 4
        strip = resolution + 8
        tags = [(256, 4, w), (257, 4, h), (258, 3, 8), (259, 3, 1), (262, 3, 1),
                (273, 4, strip), (277, 3, 1), (278, 4, h), (279, 4, len(pixels)),
                (282, 5, resolution), (283, 5, resolution), (296, 3, 2)]
        data += struct.pack("<H", len(tags))
        for tag, kind, value in tags:
            data += struct.pack("<HHII", tag, kind, 1, value)
        data += struct.pack("<III", strip + len(pixels) if number < len(images) else 0, DPI, 1)
        data += pixels
    path.write_bytes(data)


def render(source, dest, dpi=DPI):
    prefix = dest.with_suffix("")
    kind = "-jpeg" if dest.suffix == ".jpg" else "-gray"
    out = run("pdftoppm", kind, "-singlefile", "-r", str(dpi), source, prefix)
    if messages := out.stdout + out.stderr:
        print(messages.rstrip(), file=sys.stderr, flush=True)
    return dest.read_bytes()


def pgm(source, dest, dpi=DPI):
    magic, size, maxval, pixels = render(source, dest, dpi).split(b"\n", 3)
    w, h = map(int, size.split())
    assert magic == b"P5" and maxval == b"255" and len(pixels) == w * h, dest.name
    assert pixels and min(pixels) < 64, f"{dest.name}: Poppler rendered no dark pixels"
    return Raster(w, h, pixels)


def jpeg(path, data):
    # Poppler's single-page JPEG is RGB; verify the frame size before wrapping it.
    assert data.startswith(b"\xff\xd8\xff") and data.endswith(b"\xff\xd9"), path.name
    offset = 2
    while data[offset:offset + 2] != b"\xff\xc0":
        assert data[offset] == 255 and data[offset + 1] != 218, path.name
        offset += 2 + struct.unpack_from(">H", data, offset + 2)[0]
    depth, height, width, colors = struct.unpack_from(">BHHB", data, offset + 4)
    assert depth == 8 and colors == 3 and {width, height} == {2550, 3300}, path.name
    return Raster(width, height, data)


def skew(image):
    w, h, pixels = image
    cx, cy = w / 2, h / 2
    c, s = math.cos(math.radians(2)), math.sin(math.radians(2))
    xx, xy = [c * (x - cx) for x in range(w)], [s * (x - cx) for x in range(w)]
    shifted = bytearray()
    for y in range(h):
        dx, dy = cx + s * (y - cy), cy + c * (y - cy)
        for a, b in zip(xx, xy):
            sx, sy = round(dx + a), round(dy - b)
            shifted.append(pixels[sy * w + sx] if 0 <= sx < w and 0 <= sy < h else 255)
    rng = random.Random(42)
    for _ in range(w * h // 250):
        i = rng.randrange(len(shifted))
        shifted[i] = min(shifted[i], rng.randrange(145, 235))
    return Raster(w, h, bytes(shifted))


def fixtures(root, hosted):
    out = root / "originals"
    out.mkdir()
    invoice_pdf, tax_pdf = out / "invoice.pdf", root / "tax-source.pdf"
    pdf(invoice_pdf, Page(INVOICE))
    pdf(tax_pdf, Page(TAX))
    pdf(out / "shifted.pdf", Page(RENTAL), prefix=b"\n")
    pdf(out / "ligatures.pdf", Page("ﬁling and ﬂoor repairs\n" + RENTAL), ligatures=True)
    if hosted:
        invoice = pgm(invoice_pdf, root / "invoice.pgm")
        tax = pgm(tax_pdf, root / "tax.pgm")
        scan = jpeg(out / "invoice.jpg", render(invoice_pdf, out / "invoice.jpg"))
        for angle, name in [(90, "sideways.jpg"), (180, "upside-down.jpg")]:
            source = root / "rotate.pdf"
            pdf(source, Page(INVOICE, rotate=angle))
            jpeg(out / name, render(source, out / name))
        run("qpdf", "--encrypt", "synthetic-open", "synthetic-owner", "256", "--",
            invoice_pdf, out / "password.pdf")
        run("qpdf", "--encrypt", "", "synthetic-owner", "256", "--extract=n", "--",
            invoice_pdf, out / "no-copy.pdf")
        timing = pgm(invoice_pdf, root / "timing.pgm", dpi=132)
    else:
        # Exercise the same writers without claiming to render text, encode JPEG or encrypt.
        invoice = scan = Raster(64, 80, b"\x00\xff" * 2560)
        tax = Raster(70, 90, b"\x7f" * 6300)
        timing = Raster(1122, 1452, b"\x00\xff" * (1122 * 1452 // 2))
    png(out / "invoice.png", invoice)
    png(out / "skew.png", skew(invoice))
    png(out / "tax.png", tax)
    tiff(out / "invoice.tiff", invoice)
    tiff(out / "bundle.tiff", invoice, tax)
    pdf(out / "scan.pdf", Page(image=scan))
    pdf(out / "mixed.pdf", Page(RENTAL), Page(image=scan), Page("Signed by Marigold", tax))
    pdf(out / "blank.pdf", Page(image=Raster(612, 792, b"\xff" * (612 * 792))))
    pdf(out / "large.pdf", *([Page(image=timing)] * PAGES))
    (out / "broken.pdf").write_bytes(b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog")
    (out / "broken.jpg").write_bytes(b"\xff\xd8\xff\xe0\x00\x10JFIF\0")
    return out


def validate(out, hosted):
    # Check the generated containers without calling a reader or treating the broken inputs as valid.
    expected = [file for _, files in CASES for file in files]
    assert len(CASES) == 15 and len(set(expected)) == len(expected)
    assert len({name for name, _ in CASES}) == len(CASES)
    assert {p.name for p in out.iterdir()} == set(expected) - (set() if hosted else HOSTED_ONLY)
    for path in out.iterdir():
        data = path.read_bytes()
        if path.name.startswith("broken."):
            assert data.startswith((b"%PDF-", b"\xff\xd8\xff")) and len(data) < 40, path.name
        elif path.suffix == ".pdf" and path.name not in HOSTED_ONLY:
            prefix = int(path.name == "shifted.pdf")
            assert data[:prefix] == b"\n" * prefix and data.startswith(b"%PDF-", prefix), path.name
            offset = prefix + int(data.rsplit(b"startxref\n", 1)[1].splitlines()[0])
            head, count, _, *entries = data[offset:].split(b"trailer\n", 1)[0].splitlines()
            assert head == b"xref" and int(count.split()[1]) == len(entries) + 1, path.name
            for number, entry in enumerate(entries, 1):
                start = prefix + int(entry.split()[0])
                assert data.startswith(b"%d 0 obj\n" % number, start), (path.name, number)
            pages = {"mixed.pdf": 3, "large.pdf": 30}.get(path.name, 1)
            scans = {"mixed.pdf": 2, "blank.pdf": 1, "scan.pdf": 1, "large.pdf": 30}.get(path.name, 0)
            assert data.count(b"/Type /Page ") == pages and data.count(b"/Subtype /Image ") == scans, path.name
            if path.name == "large.pdf":
                assert 45_000_000 <= len(data) <= 55_000_000, len(data)
        elif path.suffix == ".png":
            assert data.startswith(PNG), path.name
            off = len(PNG)
            tags = {}
            while off < len(data):
                size, tag = struct.unpack_from(">I4s", data, off)
                payload = data[off + 8:off + 8 + size]
                assert zlib.crc32(tag + payload) == struct.unpack_from(">I", data, off + 8 + size)[0], path.name
                tags[tag] = payload
                off += 12 + size
            w, h = struct.unpack_from(">II", tags[b"IHDR"])
            assert list(tags) == [b"IHDR", b"pHYs", b"IDAT", b"IEND"] and w > 0 and h > 0, path.name
            assert len(zlib.decompress(tags[b"IDAT"])) == (w + 1) * h, path.name
        elif path.suffix == ".tiff":
            assert data.startswith(b"II*\0"), path.name
            (off,) = struct.unpack_from("<I", data, 4)
            for _ in range(2 if path.name == "bundle.tiff" else 1):
                assert off >= 8, path.name
                (n,) = struct.unpack_from("<H", data, off)
                tags = {tag: value for tag, _, _, value in struct.iter_unpack("<HHII", data[off + 2:off + 2 + 12 * n])}
                assert tags[256] * tags[257] == tags[279] and tags[273] + tags[279] <= len(data), path.name
                (off,) = struct.unpack_from("<I", data, off + 2 + 12 * n)
            assert off == 0, path.name
        elif path.suffix == ".pdf":
            assert data.startswith(b"%PDF-") and b"/Encrypt " in data, path.name
        else:
            jpeg(path, data)
    assert (out / "skew.png").read_bytes() != (out / "invoice.png").read_bytes()


class Store:
    def __init__(self, path):
        run(ROOT / "scripts/demo.sh", path)
        workspace = path / "workspace"
        self.archive = workspace / "archive"
        for name in ("nota.txt", "nota.txt.md"):
            (self.archive / name).unlink()
        with (workspace / "milton.toml").open("a", encoding="utf-8") as config:
            config.write('\n[text]\nlanguages = ["nld", "eng"]\n')
        self.args = (workspace, "--binding", path / "binding", "--state", path / "state", "--json")

    def call(self, action, *args, **options):
        out = run(CLI, "index", action, *self.args, *args, timeout=TIME_LIMIT + 30, **options)
        assert not out.stderr, out.stderr
        return json.loads(out.stdout)

    def read(self, *args, code=0, **options):
        report = self.call("read", *args, code=code, **options)
        assert "stopped" not in report and not report["skipped"], report
        return report

    def find(self, token, name, *, present=True):
        result = self.call("search", token)
        matches = [hit for hit in result["hits"] if hit["path"] == f"archive/{name}" and hit["document_text_match"]]
        assert len(matches) == int(present), (token, name, result)
        if present:
            assert result["without_current_text"] == 0, result

    def text(self, name, tokens, pages, note=None):
        result = self.call("text", name)
        text = result["text"]
        if note is not None:
            deposit = dict.fromkeys(line.strip() for line in text.splitlines()
                                    if re.search(r"deposit|received|250", line, re.IGNORECASE))
            note.append(f"{name} deposit OCR: {list(deposit)!r}" if deposit else f"{name} deposit OCR: not found")
        assert result["recognized_pages"] == pages and not result.get("failed_pages"), (name, result)
        assert result["languages"] == (LANGUAGES if pages else None), (name, result)
        try:
            check_each(tokens, lambda token: self.find(token, name))
        except AssertionError as error:
            raise AssertionError(f"{error} in {text!r}") from error
        return text


def word(token):
    return re.compile(r"(?<!\w)" + re.escape(token) + r"(?!\w)", re.IGNORECASE)


def failures(report):
    rows = report["failed"]
    assert all(row["path"].startswith("archive/") for row in rows), report
    by_name = {row["path"].removeprefix("archive/"): row["reason"] for row in rows}
    assert len(by_name) == len(rows), report
    return by_name


def snapshot(archive):
    return {path.name: path.read_bytes() for path in archive.iterdir()}


def trace_tools(root, log):
    # Keep tool stderr that Milton discards, without substituting for the real programs.
    bin_dir = root / "bin"
    bin_dir.mkdir()
    for name in TOOLS:
        actual = shutil.which(name)
        assert actual and Path(actual).is_absolute(), name
        wrapper = bin_dir / name
        target = shlex.quote(str(log))
        wrapper.write_text(f"#!/bin/sh\nprintf '\\n$ %s %s\\n' {name} \"$*\" >> {target}\n"
                           f"exec {shlex.quote(actual)} \"$@\" 2>> {target}\n", encoding="utf-8")
        wrapper.chmod(0o700)
    return dict(os.environ, PATH=str(bin_dir))


def check_each(items, check):
    errors = []
    for item in items:
        try:
            check(item)
        except CHECK_ERRORS as error:
            errors.append(f"{item}: {error}")
    assert not errors, " | ".join(errors)


class Results:
    def __init__(self):
        self.passed = set()
        self.failed = set()

    @contextmanager
    def case(self, number):
        assert number not in self.passed | self.failed
        title, names = CASES[number - 1]
        label = f"{number:02}: {title}"
        note = []
        try:
            yield names, note
        except CHECK_ERRORS as error:
            self.failed.add(number)
            result = f"FAIL {label}: {str(error) or type(error).__name__!r}"
        else:
            self.passed.add(number)
            result = f"PASS {label}"
        print(result + (f" ({'; '.join(note)})" if note else ""), flush=True)


def print_versions():
    print("Tool         Version", flush=True)
    for name in (*TOOLS, "qpdf"):
        arg = "-v" if name.startswith("pdf") else "--version"
        out = sp.run([name, arg], capture_output=True, text=True, timeout=5)
        version = (out.stdout + out.stderr).splitlines()[0]
        assert re.search(r"\d+\.\d+", version), (name, version)
        print(f"{name:12} {version}", flush=True)


def hosted_probe(root, originals, log):
    env = trace_tools(root, log)
    store = Store(root / "demo")

    def read(label, *args):
        with log.open("a", encoding="utf-8") as trace:
            trace.write(f"\n--- {label} ---\n")
        start = log.stat().st_size
        report = store.read(*args, code=1, env=env)
        lines = log.read_bytes()[start:].decode("utf-8", "replace").splitlines()
        return report, [line[2:] for line in lines if line.startswith("$ ")]

    large = originals / "large.pdf"
    large_bytes = large.read_bytes()
    size_mb = len(large_bytes) / 1e6
    for path in originals.iterdir():
        if path != large:
            path.rename(store.archive / path.name)
    before = snapshot(store.archive)
    store.call("init")
    store.call("refresh")
    first, _ = read("first read")
    repeat, repeat_calls = read("second read")
    bad = failures(first)
    cases = Results()
    with cases.case(1) as ((name,), _):
        tokens = INVOICE_WORDS + ("Café", "reële", "€250", "NL00ZZZZ0123456789", "31906,50")
        text = store.text(name, tokens, [])
        assert all(symbol in text for symbol in ("é", "ë", "€250")), (name, text)
    with cases.case(2) as (names, note):
        check_each(names, lambda name: store.text(name, INVOICE_WORDS, [1], note))
    with cases.case(3) as ((name,), note):
        store.text(name, INVOICE_WORDS, [1], note)
    with cases.case(4) as ((name,), note):
        order = ("Winterfield", "Verhoeven", "Marigold", "Belastingaanslag")
        text = store.text(name, order + ("1365", "2794"), [2, 3], note)
        starts = [word(token).search(text).start() for token in order]
        assert starts == sorted(starts), text
    with cases.case(5) as (names, note):
        check_each(names, lambda name: store.text(name, INVOICE_WORDS, [1], note))
    with cases.case(6) as ((name,), note):
        text = store.text(name, INVOICE_WORDS + TAX_WORDS, [1, 2], note)
        assert word("Verhoeven").search(text).start() < word("Zilverbeek").search(text).start(), text
    with cases.case(7) as ((name,), _):
        assert f"archive/{name}" in first["without_text_paths"], (name, bad.get(name), first["without_text_paths"])
        assert store.text(name, (), [1]) == "", name
    with cases.case(8) as (names, note):
        def protected(name):
            if name == "password.pdf" or name in bad:
                assert bad.get(name) == "pdf_unreadable", bad.get(name)
                if name != "password.pdf":
                    note.append("copy restriction: unreadable")
            else:
                store.text(name, INVOICE_WORDS, [])
                note.append("copy restriction: direct text read")

        check_each(names, protected)
    with cases.case(9) as (names, _):
        def shifted_or_joined(name):
            if name == "shifted.pdf":
                store.text(name, ("Winterfield", "1365"), [])
            else:
                store.text(name, ("filing", "floor"), [])

        check_each(names, shifted_or_joined)
    with cases.case(10):
        expected_bad = {"broken.pdf": "pdf_unreadable", "broken.jpg": "recognition_failed",
                        "password.pdf": "pdf_unreadable"}
        if "no-copy.pdf" in bad:
            expected_bad["no-copy.pdf"] = "pdf_unreadable"
        good = len(before) - 2 - len(expected_bad)  # marker and blank page are not text results
        assert bad == expected_bad and not any(row.get("failed_pages") for row in first["failed"]), first
        assert first["read"] == good and first["already_read"] == 0 and first["without_text"] == 1, first
        retry, calls = read("retry", "--retry")
        assert retry == dict(first, read=0, already_read=good), retry
        assert calls.count("pdftotext -q -enc UTF-8 - -") == len(bad) - 1, calls
        assert calls.count("tesseract stdin stdout -l nld+eng --psm 1") == 1, calls
    cached = dict(first, read=0, already_read=first["read"] + first["already_read"])
    with cases.case(11):
        assert repeat == cached and not repeat_calls, (repeat, repeat_calls)
        hits = store.call("search", "Verhoeven")["hits"]
        paths = {hit["path"] for hit in hits if hit["document_text_match"]}
        original = next((name for name in ("invoice.png", "invoice.tiff", "invoice.jpg", "invoice.pdf")
                         if f"archive/{name}" in paths), None)
        assert original, "no indexed invoice to move"
        moved_name = "moved" + Path(original).suffix
        (store.archive / original).rename(store.archive / moved_name)
        before[moved_name] = before.pop(original)
        store.find("Verhoeven", original, present=False)
        store.find("Verhoeven", moved_name, present=False)
        store.call("refresh")
        moved, _ = read("read after move")
        assert moved == cached, moved
        store.text(moved_name, ("Verhoeven",), [] if moved_name.endswith(".pdf") else [1])
    if sys.platform == "darwin":
        with cases.case(12):
            attr = "com.apple.lastuseddate#PS"
            name = "shifted.pdf"
            store.find("Winterfield", name)
            for seconds in (946684800, 978307200):
                value = struct.pack("<qq", seconds, 0).hex()
                run("xattr", "-wx", attr, value, store.archive / name)
                assert bytes.fromhex(run("xattr", "-px", attr, store.archive / name).stdout).hex() == value
            store.find("Winterfield", name)
    else:
        print(f"SKIP 12: {CASES[11][0]} (macOS only)", flush=True)
    with cases.case(13) as ((name,), _):
        store.text(name, TAX_WORDS, [1])
    elapsed = None
    with cases.case(14) as ((name,), note):
        large.rename(store.archive / name)
        before[name] = large_bytes
        store.call("refresh")
        start = time.monotonic()
        report, _ = read("large PDF")
        elapsed = time.monotonic() - start
        assert report == dict(cached, read=1), report
        text = store.text(name, INVOICE_WORDS, list(range(1, PAGES + 1)), note)
        assert len(word("Verhoeven").findall(text)) == PAGES, text
        assert elapsed < TIME_LIMIT, f"{elapsed:.1f} s exceeds {TIME_LIMIT} s"
    with cases.case(15):
        after = snapshot(store.archive)
        assert before == after, [name for name in before.keys() | after.keys() if before.get(name) != after.get(name)]

    print("\nPages       MB  Seconds  Seconds/page")
    if elapsed is not None:
        print(f"{PAGES:5} {size_mb:8.1f} {elapsed:8.1f} {elapsed / PAGES:13.2f}")
    print(f"DOCUMENT CASES {len(cases.passed)}", flush=True)
    expected = set(range(1, len(CASES) + 1))
    if sys.platform != "darwin":
        expected.remove(12)
    assert cases.passed == expected and not cases.failed


def main():
    if sys.flags.optimize:
        sys.exit("Assertions must be enabled.")
    if sys.argv[1:] not in (["check"], ["hosted"]):
        sys.exit("Usage: python3 -IB scripts/documents/probe.py check|hosted")
    hosted = sys.argv[1] == "hosted"
    if hosted and not (os.environ.get("GITHUB_ACTIONS") == "true"
                       and os.environ.get("GITHUB_REPOSITORY") == "helico-tech/milton-cli"
                       and os.environ.get("GITHUB_REF") == "refs/heads/main"
                       and os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch"):
        sys.exit("Real tools are reserved for the manual main-branch workflow.")
    if hosted:
        print_versions()
    with tempfile.TemporaryDirectory(prefix="milton-documents-") as temp:
        root = Path(temp).resolve()
        originals = fixtures(root, hosted)
        validate(originals, hosted)
        if hosted:
            log = root / "tool-trace"
            try:
                hosted_probe(root, originals, log)
            except CHECK_ERRORS:
                if log.exists():
                    print(log.read_text(encoding="utf-8", errors="replace"), file=sys.stderr, end="")
                raise
        else:
            print(f"Checked {len(CASES)} case definitions and {len(list(originals.iterdir()))} offline fixtures.")


if __name__ == "__main__":
    main()
