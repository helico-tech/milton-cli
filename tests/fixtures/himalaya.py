# Synthetic stand-in for Himalaya v3.0.0 unified Maildir envelope list and
# message read --raw (src/unified/{envelope/list,message/read}.rs at that tag).
import email.parser
import email.utils
import json
import os
from pathlib import Path
import subprocess
import sys
import time


def option(arg, name):
    prefix = f"--{name}="
    assert arg.startswith(prefix), arg
    return arg[len(prefix):]


def output(value):
    print(json.dumps(value), flush=True)


def message_id(path):
    return path.name.rsplit(":", 1)[0]


def envelope(path):
    with path.open("rb") as message:
        hdrs = email.parser.BytesHeaderParser().parsebytes(message.read(4096))
    _, _, info = path.name.rpartition(":")
    info = info[2:] if info.startswith("2,") else ""
    flags = [{"raw": raw, "iana": iana} for letter, raw, iana in (
        ("S", r"\Seen", "seen"), ("R", r"\Answered", "answered"),
        ("F", r"\Flagged", "flagged"), ("D", r"\Draft", "draft"),
        ("T", r"\Deleted", "deleted"), ("P", "$Forwarded", "forwarded"),
    ) if letter in info]
    return {"id": message_id(path), "subject": hdrs.get("Subject"),
            "size": path.stat().st_size, "date": hdrs.get("Date"), "flags": flags}


def date(row):
    return (email.utils.parsedate_to_datetime(row["date"]).timestamp()
            if row["date"] else float('-inf'))


def faults(root):
    path = root / "faults.json"
    return json.loads(path.read_text()) if path.exists() else {}


def too_large(n):
    chunk = b"x" * (1024 * 1024)
    for _ in range(n):
        sys.stdout.buffer.write(chunk)


def main(args):
    config, account, group, cmd, mailbox, *rest = args
    root = Path(option(config, "config")).parent
    assert option(account, "account") and option(mailbox, "mailbox")
    assert Path.cwd() == Path("/")
    assert "MILTON_SYNTHETIC_SECRET" not in os.environ
    with (root / "calls.jsonl").open("a") as calls:
        calls.write(json.dumps(args) + "\n")
    box = root / "mailbox"
    paths = sorted([*box.joinpath("new").iterdir(), *box.joinpath("cur").iterdir()])
    if (group, cmd) == ("envelope", "list"):
        page, size, mode = rest
        assert page == "--page=1" and mode == "--json"
        limit = int(option(size, "page-size"))
        fault = faults(root).get("list")
        if fault == "hang":
            # This child shares the program's process group and holds its pipes.
            helper = subprocess.Popen([sys.executable, "-I", "-c", "import time; time.sleep(60)"])
            (root / "pid").write_text(f"{os.getpid()} {helper.pid}")
            time.sleep(60)
        if fault == "large":
            too_large(2)
        elif fault == "fail":
            output({"code": "permission-denied", "message": "SECRET diagnostics"})
            print("SECRET stderr", file=sys.stderr)
            return 1
        elif (root / "list.json").exists():
            sys.stdout.buffer.write((root / "list.json").read_bytes())
            return 3 if fault == "partial" else 0
        else:
            entries = sorted(map(envelope, paths), key=date, reverse=True)
            output({"envelopes": entries[:limit],
                    "nextPage": "2" if len(entries) > limit else None,
                    "total": len(entries), "errors": []})
        return 0

    assert (group, cmd) == ("message", "read")
    raw, end, identifier = rest
    assert (raw, end) == ("--raw", "--")
    fault = faults(root).get(identifier)
    if fault == "large":
        too_large(51)
        return 0
    path = next((p for p in paths if message_id(p) == identifier), None)
    if path is None or fault == "fail":
        # A partial delivery that already looks like a syntactically valid mail.
        sys.stdout.buffer.write(b"Subject: Cut off\r\n\r\nSome bytes\r\n")
        print("SECRET stderr", file=sys.stderr)
        return 1
    if fault == "pause":
        parent = os.getppid()
        sys.stdout.buffer.write(path.read_bytes()[:8])
        sys.stdout.flush()
        (root / "reading").touch()
        while not (root / "release").exists():
            if os.getppid() != parent:
                return 1
            time.sleep(0.005)
        with path.open("rb") as message:
            message.read(8)
            sys.stdout.buffer.write(message.read())
    else:
        sys.stdout.buffer.write(path.read_bytes())
    return 0


sys.exit(main(sys.argv[1:]))
