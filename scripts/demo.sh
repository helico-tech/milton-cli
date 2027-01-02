#!/bin/sh
# Provision disposable fixture data only; never enrol an existing archive.
set -eu
umask 077
exec python3 -I -B -c '
import os
import runpy
import shlex
import struct
import sys
from pathlib import Path

print("Synthetic demo only; this does not enrol real archives.", file=sys.stderr)
probe, *args = sys.argv[1:]
if not args or not args[0] or args[1:] not in ([], ["--filing"]):
    sys.exit("Usage: scripts/demo.sh <new directory> [--filing]")
root = Path(args[0])
try:
    root.mkdir()
except FileExistsError:
    sys.exit("Refusing an existing demo path. Choose a new directory.")
except OSError:
    sys.exit("Could not create the demo directory. Choose a new path in an existing, writable parent directory.")
root = root.resolve(strict=True)
workspace, binding, state, rule = (root / name for name in ("workspace", "binding", "state", "rule.lua"))
archive = workspace / "archive"
archive.mkdir(parents=True)
state.mkdir(mode=0o700)
(workspace / "milton.toml").write_text("format_version = 1\n[archive]\nroot = \"archive\"\n", encoding="utf-8")
if args[1:]:
    fixtures = runpy.run_path(probe)
    fixtures["pdf"](archive / "nota.pdf", fixtures["Page"]("Factuur\n" + fixtures["INVOICE"]))
    (archive / "nota.pdf.md").write_text("Synthetic example notes\n", encoding="utf-8")
    rule.write_text("if input.text:find(\"Factuur\", 1, true) then return \"invoice\" end\n", encoding="utf-8")
else:
    (archive / "nota.txt").write_bytes(b"Synthetic document\n")
    (archive / "nota.txt.md").write_bytes(b"Synthetic invoice notes\n")
    rule.write_text("return \"invoice\"\n", encoding="utf-8")
records = [b"MILTON\x00\x01"]
for directory in (workspace, archive):
    token = os.urandom(16)
    (directory / ".milton-id").write_bytes(token)
    info = directory.stat()
    records.append(struct.pack("<QQ", info.st_dev, info.st_ino) + token)
binding.write_bytes(b"".join(records))
for name, path in zip(("workspace", "binding", "state", "rule"), (workspace, binding, state, rule)):
    print(f"{name}={shlex.quote(str(path))}")
' "$(dirname "$0")/documents/probe.py" "$@"
