#!/usr/bin/env python3
"""Exercise setup and filing with synthetic data; only hosted mode creates volumes."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import plistlib
import re
import subprocess
import sys
import tempfile


MILTON = Path(os.environ.get("MILTON_STORAGE_CLI", "target/debug/milton")).resolve()
ORIGINAL = b"Synthetic original\n"


def run(*args, **kwargs):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE, timeout=120, **kwargs).stdout


class Case:
    def __init__(self, root):
        home = root / "home"
        home.mkdir()
        self.env = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / "data"))
        self.rule = root / "rule.lua"
        self.rule.write_text("return 'invoice'\n", encoding="utf-8")

    def cli(self, *args, error=None):
        result = subprocess.run(
            [MILTON, *args, "--json"], env=self.env, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, timeout=30, check=False,
        )
        if error is not None:
            assert result.returncode == 1 and not result.stdout, result
            assert json.loads(result.stderr)["error"]["code"] == error, result
        else:
            assert result.returncode == 0 and not result.stderr, result
            return json.loads(result.stdout)

    def prepare(self, mount):
        workspace = mount / "workspace"
        archive = workspace / "archive"
        archive.mkdir(parents=True)
        (archive / "sample.txt").write_bytes(ORIGINAL)
        assert self.cli("storage", "setup", archive)["other_files"] == 1
        assert sorted(p.name for p in workspace.iterdir()) == ["archive"]
        assert sorted(p.name for p in archive.iterdir()) == ["sample.txt"]
        self.cli("storage", "setup", archive, "--apply")
        self.cli("index", "refresh", workspace)
        view = self.cli("index", "inspect", workspace)
        plan = self.cli(
            "filing", "plan", workspace, "--generation", view["generation"],
            "--occurrence", view["occurrences"][0]["occurrence_id"],
            "--category", "invoice", "--rule", self.rule,
        )["plan_id"]
        self.cli("filing", "approve", workspace, "--plan", plan)
        self.cli("filing", "apply", workspace, "--plan", plan)
        assert not (archive / "sample.txt").exists()
        self.plan = plan
        self.before = self.identity(workspace)

    @staticmethod
    def identity(workspace):
        archive = workspace / "archive"
        filed = archive / "invoice/sample.txt"
        assert filed.read_bytes() == ORIGINAL
        assert not (archive / "sample.txt").exists()
        return (workspace.stat().st_dev, workspace.stat().st_ino, archive.stat().st_ino, filed.stat().st_ino)

    def refuse_replacement(self, mount):
        workspace = mount / "workspace"
        archive = workspace / "archive"
        archive.mkdir(parents=True)
        # Give lookup the original marker name and bytes; the other root token differs.
        (workspace / ".milton-id").write_bytes(self.workspace_marker)
        (workspace / "milton.toml").write_bytes(self.config)
        (archive / ".milton-id").write_bytes(b"not this archive")
        other = archive / "different.txt"
        other.write_bytes(b"Other synthetic document\n")
        mismatch = "unverified_workspace" if workspace.stat().st_ino != self.before[1] else "unverified_archive"
        self.cli("storage", "verify", workspace, error=mismatch)
        self.cli("filing", "undo", workspace, "--plan", self.plan, error=mismatch)
        assert sorted(p.name for p in archive.iterdir()) == [".milton-id", "different.txt"]
        assert other.read_bytes() == b"Other synthetic document\n"

    def save_markers(self, mount):
        self.workspace_marker = (mount / "workspace/.milton-id").read_bytes()
        self.config = (mount / "workspace/milton.toml").read_bytes()

    def resume(self, mount, filesystem=None):
        workspace = mount / "workspace"
        archive = workspace / "archive"
        after = self.identity(workspace)
        if filesystem is not None:
            assert after[0] != self.before[0], "reattach did not change the device number"
        if after[1:] != self.before[1:]:
            assert filesystem == "exFAT", "unexpected inode change on a stable-inode filesystem"
            if after[1] != self.before[1]:
                mismatch = "unverified_workspace"
            elif after[2] != self.before[2]:
                mismatch = "unverified_archive"
            else:
                self.cli("storage", "verify", workspace)
                mismatch = "filing_conflict"
            self.cli("filing", "undo", workspace, "--plan", self.plan, error=mismatch)
            assert self.identity(workspace) == after
            return "safely refused after inode numbers changed"
        self.cli("storage", "verify", workspace)
        self.cli("index", "status", workspace)
        undone = self.cli("filing", "undo", workspace, "--plan", self.plan)
        assert len(undone["moves"]) == 1
        assert (archive / "sample.txt").read_bytes() == ORIGINAL
        assert (archive / "sample.txt").stat().st_ino == after[3]
        assert not (archive / "invoice/sample.txt").exists()
        self.cli("index", "refresh", workspace)
        assert self.cli("filing", "list", workspace)[0]["state"] == "undone"
        return "continued and undid filing"


def make_image(image, filesystem):
    if filesystem == "ext4":
        with image.open("xb") as file:
            file.truncate(128 * 1024 * 1024)
        run("mkfs.ext4", "-q", "-F", image)
    else:
        run("hdiutil", "create", "-size", "192m", "-fs", filesystem, "-layout", "GPTSPUD",
            "-volname", "Milton Synthetic", "-format", "UDRW", image)
    assert image.is_file()


@contextmanager
def mounted(image, mount, filesystem):
    assert image.is_file() and image.parent == mount.parent
    assert mount.is_dir() and not mount.is_mount() and not any(mount.iterdir())
    if filesystem == "ext4":
        loop = run("sudo", "losetup", "--find", "--show", image).decode().strip()
        assert re.fullmatch(r"/dev/loop[0-9]+", loop), loop
        try:
            run("sudo", "mount", "-t", "ext4", loop, mount)
            try:
                assert mount.is_mount()
                run("sudo", "chown", f"{os.getuid()}:{os.getgid()}", mount)
                yield
            finally:
                run("sudo", "umount", mount)
        finally:
            run("sudo", "losetup", "--detach", loop)
    else:
        entities = plistlib.loads(run("hdiutil", "attach", "-nobrowse", "-mountpoint", mount, "-plist", image))["system-entities"]
        disk = entities[0]["dev-entry"]
        assert re.fullmatch(r"/dev/disk[0-9]+", disk), entities
        try:
            assert any(entry.get("mount-point") == str(mount) for entry in entities), entities
            assert mount.stat().st_dev != mount.parent.stat().st_dev
            yield
        finally:
            run("hdiutil", "detach", disk)


def hosted(root, filesystem):
    first, other = (root / f"{name}.dmg" for name in ("original", "other"))
    at, moved = (root / name for name in ("mount", "moved"))
    at.mkdir()
    moved.mkdir()
    case = Case(root)
    for image in (first, other):
        make_image(image, filesystem)
    with mounted(first, at, filesystem):
        case.prepare(at)
        case.save_markers(at)
    case.cli("storage", "verify", at / "workspace", error="unverified_workspace")
    # Keep the second image attached to occupy the device slot just vacated.
    with mounted(other, at, filesystem):
        with mounted(first, moved, filesystem):
            result = case.resume(moved, filesystem)
        case.refuse_replacement(at)
    print(f"PASS {filesystem}: {result}; refused the replacement volume.")


def offline(root):
    at, moved = (root / name for name in ("mount", "moved"))
    at.mkdir()
    case = Case(root)
    case.prepare(at)
    case.save_markers(at)
    at.rename(moved)
    case.cli("storage", "verify", at / "workspace", error="unverified_workspace")
    at.mkdir()
    case.refuse_replacement(at)
    print(f"PASS offline: {case.resume(moved)}; refused the replacement folder.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("check", "hosted"))
    mode = parser.parse_args().mode
    if mode == "hosted" and not (os.environ.get("GITHUB_ACTIONS") == "true"
                                 and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"):
        parser.error("hosted mode is only for GitHub-hosted runners")
    with tempfile.TemporaryDirectory(prefix="milton-storage-") as temp:
        root = Path(temp).resolve()
        if mode == "check":
            offline(root)
            count = 1
        else:
            kinds = {"darwin": ("APFS", "exFAT"), "linux": ("ext4",)}[sys.platform]
            for filesystem in kinds:
                directory = root / filesystem
                directory.mkdir(mode=0o700)
                hosted(directory, filesystem)
            count = len(kinds)
    print(f"STORAGE CASES {count}")


if __name__ == "__main__":
    main()
