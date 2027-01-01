#!/usr/bin/env python3
"""Synthetic provider fetch checks; only the hosted modes use real tools."""

import contextlib
from collections import Counter
import grp
import hashlib
import imaplib
import io
import json
import os
from pathlib import Path
import pwd
import re
import shlex
import stat
import subprocess as sp
import sys
import tarfile
import tempfile
import time
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
CLI = ROOT / "target/debug/milton"
VERSION = "3.0.0"
PINS = {
    "ubuntu-24.04": ("x86_64-linux", 10142043, "508514408465f03578b36d2c57e7ad5bbcfd023193931d7524a3a36664a2128b"),
    "ubuntu-24.04-arm": ("aarch64-linux", 9424130, "2045bb610f8c6829866a5f89f5e0e91606c3612c66533ff93c7eebbf36c1815f"),
    "macos-15": ("aarch64-darwin", 8826972, "9668e824c7d518ce0db4f01a10aa2f6a8d6c631b03a4ad20c4aba58f19d85ccb"),
}
HOST, PORT, USER, PASSWORD = "127.0.0.1", 10143, "synthetic", "synthetic-password"
ATTACHMENTS = {"first.bin": b"Attachment", "second.bin": b"\x00\xff\n"}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def download(binary, runner):
    target, size, sha = PINS[runner]
    url = f"https://github.com/pimalaya/himalaya/releases/download/v{VERSION}/himalaya.{target}.tgz"
    with urllib.request.urlopen(url, timeout=30) as response:
        data = response.read(size + 1)
    assert (len(data), digest(data)) == (size, sha), f"pin mismatch: {url}"
    binary.parent.mkdir(mode=0o700)
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        members = [m for m in archive if m.name == "himalaya"]
        assert len(members) == 1 and members[0].isfile(), "expected one regular himalaya member"
        with archive.extractfile(members[0]) as member, binary.open("xb") as output:
            output.write(member.read())
    binary.chmod(0o700)
    print(f"Verified {url}: {size} bytes, sha256 {sha}")


def message(day, subject, body="Synthetic body.\n", extra="", lf=False):
    raw = (f"From: =?UTF-8?Q?Caf=C3=A9?= <sender@example.test>\nSubject: {subject}\n"
           f"Date: {day} Jan 2027 00:00:00 +0000\nMessage-ID: <{day}@example.test>\n"
           f"MIME-Version: 1.0\n{extra}\n{body}").encode()
    return raw if lf else raw.replace(b"\n", b"\r\n")


def part(content_type, disposition, encoded):
    return (f"--parts\nContent-Type: {content_type}\nContent-Disposition: {disposition}\n"
            f"Content-Transfer-Encoding: base64\n\n{encoded}\n")


ORIGINAL = message(3, "Roadmap", "--parts\nContent-Type: text/plain\n\nSynthetic body.\n"
                   + part("application/octet-stream", "attachment; filename=first.bin", "QXR0YWNobWVudA==")
                   + part("application/octet-stream", "attachment; filename=second.bin", "AP8K")
                   + part("image/png; name=inline.png", "inline", "iVBORw==") + "--parts--\n",
                   "Content-Type: multipart/mixed; boundary=parts\n")
FORWARD = message(2, "Forwarded", "--outer\nContent-Type: message/rfc822\n\n",
                  "Content-Type: multipart/mixed; boundary=outer\n") + ORIGINAL + b"\r\n--outer--\r\n"
MAIL = {"new/café": ORIGINAL, "cur/forward:2,S": FORWARD,
        "cur/note:2,FTa": message(1, "Unread in cur", lf=True)}
# Larger than a tool pipe, so the interrupted download has bytes still to deliver.
ARRIVAL = message(4, "Just arrived", "Synthetic body line.\n" * 65536, lf=True)


def tree(root):
    entries = {}
    for path in root.rglob("*"):
        mode = path.lstat().st_mode
        assert stat.S_ISDIR(mode) or stat.S_ISREG(mode), f"unexpected entry type: {path}"
        entries[path.relative_to(root)] = path.read_bytes() if stat.S_ISREG(mode) else None
    return entries


def differences(before, after):
    def brief(value):
        if isinstance(value, tuple):
            return tuple(map(brief, value))
        return f"{len(value)} bytes {digest(value)[:12]}" if isinstance(value, bytes) else value
    return [(key, brief(before.get(key, "absent")), brief(after.get(key, "absent")))
            for key in {**before, **after} if before.get(key, "absent") != after.get(key, "absent")]


def unchanged(root, before):
    after = tree(root)
    assert before == after, f"mailbox tree changed: {differences(before, after)}"


def run(cmd):
    out = sp.run(cmd, capture_output=True, timeout=30)
    assert out.returncode == 0, out
    return out


def launcher(path, *cmd):
    path.write_text(f'#!/bin/sh\nexec {shlex.join(map(str, cmd))} "$@"\n')
    path.chmod(0o700)
    return path


class Store:
    def __init__(self, path):
        run([ROOT / "scripts/demo.sh", path])
        self.archive = path / "workspace/archive"
        for name in ("nota.txt", "nota.txt.md"):
            (self.archive / name).unlink()  # The storage demo also seeds a document pair.
        self.args = [path / "workspace", "--binding", path / "binding", "--state", path / "state", "--json"]
        for action in ("init", "refresh"):
            run([CLI, "index", action, *self.args])

    def fetch(self, program, config, account=USER, mailbox="inbox", limit=25):
        return [CLI, "mail", "fetch", *self.args, "--program", program, "--config", config,
                f"--account={account}", f"--mailbox={mailbox}", f"--limit={limit}", "--timeout=15"]

    def report(self, program, config, statuses=(), *, more=False, error=None, **options):
        out = sp.run(self.fetch(program, config, **options), capture_output=True, timeout=30)
        try:
            assert out.returncode == int(error is not None), out
            assert b"password" not in out.stdout + out.stderr, "credentials in Milton's output"
            if error == "mail_fetch_list_failed":
                assert not out.stdout and json.loads(out.stderr)["error"]["code"] == error, out
                return
            report = json.loads(out.stdout)
            assert not out.stderr and report["listing_errors"] == 0 and "stopped" not in report, out
            assert report["more"] is more and Counter(m["status"] for m in report["messages"]) == Counter(statuses), out
            if error:
                assert [m["code"] for m in report["messages"]] == [error], out
        except (AssertionError, KeyError, ValueError):
            if program.name == "himalaya":
                diagnose(program, config, **options)
            raise

    def verify(self, raws=()):
        expected = Counter(map(digest, raws))
        ledger = json.loads(run([CLI, "mail", "list", *self.args]).stdout)
        messages = ledger["messages"]
        assert Counter(m["sha256"] for m in messages if m["state"] == "imported") == expected, ledger
        assert len(messages) == len(raws), ledger
        for m in messages:
            assert digest((self.archive / m["folder"] / "message.eml").read_bytes()) == m["sha256"], m
        sources = {digest(data): {digest(ORIGINAL), digest(FORWARD)} for data in ATTACHMENTS.values()} if raws else {}
        assert {a["sha256"]: set(a["messages"]) for a in ledger["attachments"]} == sources, ledger
        entries = tree(self.archive)
        del entries[Path(".milton-id")]
        if not raws:
            assert not entries, entries
        files = Counter((p.name, data) for p, data in entries.items() if data is not None)
        wanted = Counter(("message.eml", raw) for raw in raws)
        if raws:
            wanted.update(ATTACHMENTS.items())
        assert files == wanted, [(p, digest(b), n) for (p, b), n in (files - wanted + (wanted - files)).items()]
        return entries


def diagnose(program, config, account=USER, mailbox="inbox", limit=25):
    cmd = [program, f"--config={config}", f"--account={account}"]
    env = {key: os.environ[key] for key in ("HOME", "XDG_CONFIG_HOME", "XDG_DATA_HOME")}
    out = sp.run([*cmd, "envelope", "list", f"--mailbox={mailbox}", f"--page-size={limit}", "--json"],
                 cwd="/", env=env, capture_output=True, timeout=10)
    print(out, file=sys.stderr)
    if out.returncode in (0, 3):
        for row in json.loads(out.stdout)["envelopes"]:
            read = sp.run([*cmd, "message", "read", f"--mailbox={mailbox}", "--raw", "--", row["id"]],
                          cwd="/", env=env, capture_output=True, timeout=10)
            print(f"read {row['id']!r}: status {read.returncode}, {len(read.stdout)} bytes, stderr {read.stderr!r}",
                  file=sys.stderr)


class Cases:
    count = 0

    @contextlib.contextmanager
    def prove(self, name):
        try:
            yield
        except Exception:
            print(f"FAIL {name}", file=sys.stderr, flush=True)
            raise
        self.count += 1
        print(f"PASS {name}", flush=True)


def wait_for(child, ready):
    for _ in range(250):
        assert child.poll() is None, f"process stopped before its boundary: {child.returncode}"
        if result := ready():
            return result
        time.sleep(0.02)
    raise AssertionError("process did not reach its boundary")


def relay(program, action, path, *args):
    # Only the fault cases interpose on reads; lists and missing-message reads are real.
    if args[2:4] == ("message", "read"):
        if action == "remove":
            Path(path).unlink()
        else:
            parent = os.getppid()
            with sp.Popen([program, *args], stdout=sp.PIPE) as child:
                head = child.stdout.read(8)
                assert len(head) == 8
                sys.stdout.buffer.write(head)
                sys.stdout.buffer.flush()
                Path(path).touch()
                wait_for(child, lambda: os.getppid() != parent)
            sys.exit(1)  # A prefix is never a successful read.
    os.execv(program, [program, *args])


def seed(box, messages):
    for sub in ("new", "cur", "tmp"):
        (box / sub).mkdir(parents=True)
    for name, raw in messages.items():
        (box / name).write_bytes(raw)


def maildir(root, program, cases):
    config, box = root / "config.toml", root / "mailbox"
    config.write_text(f"[accounts.synthetic]\nmaildir.root = {json.dumps(str(box), ensure_ascii=False)}\n")
    seed(box, MAIL)
    before = tree(box)
    store = Store(root / "healthy")
    with cases.prove("Maildir initial fetch preserves tree, EML and attachments"):
        store.report(program, config, ["imported"] * len(MAIL))
        archive = store.verify(list(MAIL.values()))
        unchanged(box, before)
    with cases.prove("Maildir repeat imports nothing"):
        store.report(program, config, ["already_imported"] * len(MAIL))
        assert store.verify(list(MAIL.values())) == archive
        unchanged(box, before)
    with cases.prove("Maildir arrival imports exactly one"):
        (box / "new/arrival").write_bytes(ARRIVAL)
        before = tree(box)
        raws = [*MAIL.values(), ARRIVAL]
        store.report(program, config, ["imported", *(["already_imported"] * len(MAIL))])
        archive = store.verify(raws)
        unchanged(box, before)
    with cases.prove("Maildir negative control detects marking a message as seen"):
        marked = (box / "new/café").rename(box / "cur/café:2,S")
        try:
            unchanged(box, before)
        except AssertionError as error:
            assert str(error).startswith("mailbox tree changed"), error
        else:
            raise AssertionError("mailbox comparison accepted the seen flag change")
        marked.rename(box / "new/café")
        unchanged(box, before)
    with cases.prove("Maildir download killed after a raw prefix; retry matches clean fetch"):
        retry = Store(root / "retry")
        marker = root / "reading"
        gate = launcher(root / "pause", sys.executable, "-IB", __file__, "relay", program, "pause", marker)
        with sp.Popen(retry.fetch(gate, config), stdout=sp.PIPE, stderr=sp.PIPE) as child:
            try:
                wait_for(child, marker.exists)
            finally:
                if child.poll() is None:
                    child.kill()
                out, err = child.communicate(timeout=10)
            assert child.returncode == -9, (out, err)
        retry.verify()
        retry.report(program, config, ["imported"] * len(raws))
        assert retry.verify(raws) == archive
        unchanged(box, before)
    with cases.prove("Maildir message disappears after list; failed read stores nothing"):
        missing = Store(root / "missing")
        gate = launcher(root / "remove", sys.executable, "-IB", __file__, "relay", program,
                        "remove", box / "new/arrival")
        missing.report(gate, config, ["failed"], limit=1, more=True, error="mail_fetch_read_failed")
        missing.verify()
        unchanged(box, {p: b for p, b in before.items() if p != Path("new/arrival")})


def imap_snapshot():
    with imaplib.IMAP4(HOST, PORT, timeout=5) as conn:
        conn.login(USER, PASSWORD)
        status, counts = conn.select("INBOX", readonly=True)  # EXAMINE, not SELECT
        assert status == "OK", counts
        validity = int(conn.response("UIDVALIDITY")[1][0])
        status, found = conn.uid("search", None, "ALL")
        assert status == "OK", found
        rows = {}
        for uid in found[0].split():
            status, data = conn.uid("fetch", uid, "(UID FLAGS BODY.PEEK[])")
            assert status == "OK", data
            [(head, raw)] = [item for item in data if isinstance(item, tuple)]
            fields = b" ".join([head, *(item for item in data if isinstance(item, bytes))])
            assert re.search(rb"\bUID (\d+)\b", fields)[1] == uid, fields
            # Recent is session-only and SELECT is allowed to consume it.
            rows[uid] = (set(imaplib.ParseFlags(fields)) - {b"\\Recent"}, raw)
        assert int(counts[0]) == len(rows) == len(found[0].split()), (counts, found)
        return validity, int(counts[0]), rows


def imap_unchanged(before):
    after = imap_snapshot()
    assert before == after, f"IMAP state changed: {before[:2]} {after[:2]} {differences(before[2], after[2])}"


def imap(root, program, cases):
    box = root / "imap-mailbox"
    seed(box, {**MAIL, "new/arrival": ARRIVAL})
    (box / "dovecot-keywords").write_text("0 milestone\n")
    users, settings, log = (root / name for name in ("users", "dovecot.conf", "dovecot.log"))
    users.write_text(f"{USER}:{{PLAIN}}{PASSWORD}\n")
    (root / "dovecot-state").mkdir()
    settings.write_text(f"""base_dir = {root}/run
state_dir = {root}/dovecot-state
log_path = {log}
protocols = imap
listen = {HOST}
ssl = no
disable_plaintext_auth = no
default_internal_user = {pwd.getpwuid(os.getuid()).pw_name}
default_login_user = $default_internal_user
default_internal_group = {grp.getgrgid(os.getgid()).gr_name}
mail_location = maildir:{box}
service anvil {{
  chroot =
}}
service auth-worker {{
  user = $default_internal_user
}}
service imap-login {{
  chroot =
  inet_listener imap {{
    port = {PORT}
  }}
}}
passdb {{
  driver = passwd-file
  args = {users}
}}
userdb {{
  driver = static
  args = uid={os.getuid()} gid={os.getgid()} home={root}
}}
""")
    config = root / "imap.toml"
    config.write_text(f'''[accounts.synthetic]
imap.server = "imap://{HOST}:{PORT}"
imap.starttls = false
imap.sasl.plain.username = "{USER}"
imap.sasl.plain.password.raw = "{PASSWORD}"
''')
    wrong = root / "wrong.toml"
    wrong.write_text(config.read_text().replace(PASSWORD, "wrong-password"))
    empty = Store(root / "empty")

    def rejected(name, path=config, **options):
        with cases.prove(f"IMAP {name} stores nothing"):
            empty.report(program, path, error="mail_fetch_list_failed", **options)
            empty.verify()

    def ready():
        try:
            return imap_snapshot()
        except ConnectionRefusedError:
            return None

    with sp.Popen(["/usr/sbin/dovecot", "-F", "-c", settings]) as server:
        try:
            with cases.prove("IMAP fetch preserves flags, UIDs, UIDVALIDITY, count and bytes"):
                before = wait_for(server, ready)
                rows = before[2].values()
                raws = [raw for _, raw in rows]
                assert before[0] > 0 and before[1] == len(MAIL) + 1, before[:2]
                flags = {digest(raw): flags for flags, raw in rows}
                note = MAIL["cur/note:2,FTa"].replace(b"\n", b"\r\n")
                assert flags[digest(FORWARD)] == {b"\\Seen"} and flags[digest(note)] == {b"\\Flagged", b"\\Deleted", b"milestone"}, flags
                assert Counter(raws) == Counter(re.sub(rb"(?<!\r)\n", b"\r\n", b) for b in [*MAIL.values(), ARRIVAL])
                store = Store(root / "imap-store")
                store.report(program, config, ["imported"] * len(raws))
                store.verify(raws)
                imap_unchanged(before)
            with cases.prove("IMAP --limit reports another page"):
                store.report(program, config, ["already_imported"], limit=1, more=True)
                imap_unchanged(before)
            rejected("wrong password", wrong)
            rejected("unknown account", account="missing")
            rejected("unknown mailbox", mailbox="missing")
        except Exception:
            if log.exists():
                print(log.read_text(), file=sys.stderr)
            raise
        finally:
            if server.poll() is None:
                server.terminate()
            try:
                server.wait(timeout=10)
            except sp.TimeoutExpired:
                server.kill()
                raise
    rejected("server not running")


def main(mode):
    check = mode == "check"
    if not check:
        assert os.environ.get("GITHUB_ACTIONS") == "true" and os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch"
        assert os.environ.get("GITHUB_REPOSITORY") == "helico-tech/milton-cli" and os.environ.get("GITHUB_REF") == "refs/heads/main"
        runner = os.environ["MAIL_RUNNER"]
        assert runner in PINS
        program = Path(os.environ["RUNNER_TEMP"]).resolve() / "milton-mail-release/himalaya"
        if mode == "download":
            download(program, runner)
            return
        version = run([program, "--version"]).stdout.decode().splitlines()[0]
        assert re.search(rf"\bv?{re.escape(VERSION)}\b", version), version
    cases = Cases()
    with tempfile.TemporaryDirectory(prefix="milton-mail-") as temp:
        root = Path(temp).resolve()
        home = root / "home"
        home.mkdir()
        os.environ.update(HOME=str(home), XDG_CONFIG_HOME=str(home), XDG_DATA_HOME=str(home))
        for key in ("XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"):
            os.environ.pop(key, None)
        if check:
            program = launcher(root / "stand-in", sys.executable, "-IB", ROOT / "tests/fixtures/himalaya.py")
        maildir(root, program, cases)
        if not check and runner.startswith("ubuntu-"):
            imap(root, program, cases)
    print(f"MAIL CASES {cases.count}")


if __name__ == "__main__":
    if not __debug__:
        sys.exit("this probe requires assertions")
    if len(sys.argv) > 1 and sys.argv[1] == "relay":
        relay(*sys.argv[2:])
    elif len(sys.argv) == 2 and sys.argv[1] in ("check", "download", "hosted"):
        main(sys.argv[1])
    else:
        sys.exit("usage: probe.py {check|download|hosted}")
