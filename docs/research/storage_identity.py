"""Synthetic storage identity probe. No arguments; each observation uses a fresh process."""

import multiprocessing
import os
import stat
from pathlib import Path
from tempfile import TemporaryDirectory

ANCHOR = '.milton-id'


def observe(root):
    flags = os.O_RDONLY | os.O_NOFOLLOW
    try:
        directory = os.open(root, flags | os.O_DIRECTORY)
        try:
            info = os.fstat(directory)
            fd = os.open(ANCHOR, flags | os.O_NONBLOCK, dir_fd=directory)
            with os.fdopen(fd, 'rb') as anchor:
                if not stat.S_ISREG(os.fstat(fd).st_mode):
                    return None
                token = anchor.read(17)
                if len(token) == 16:
                    return info.st_dev, info.st_ino, token
        finally:
            os.close(directory)
    except OSError:
        return None


def matches(expected, actual):
    return actual is not None and None not in actual and actual == expected


def probe(base):
    root = base / 'archive'
    root.mkdir()
    marker = root / ANCHOR
    token = bytes(range(16))  # Fixed stand-in for an owner-generated random value.
    marker.write_bytes(token)
    original = root / 'note.txt'
    original.write_bytes(b'example')
    with multiprocessing.get_context('spawn').Pool(1, maxtasksperchild=1) as pool:
        def read():
            return pool.apply(observe, (root,))

        expected = read()
        assert expected and matches(expected, read()) and matches(expected, read())
        dev, ino, _ = expected
        assert not matches(expected, (dev, None, token))  # Unsupported evidence.
        assert not matches(expected, (dev + 1, ino, token))  # Model renumbering.
        saved = root.rename(base / 'saved')
        assert not matches(expected, read())
        root.symlink_to(saved)
        assert not matches(expected, read())
        root.unlink()
        root.mkdir()  # Model an exposed, empty mount point.
        assert not matches(expected, read())
        marker.write_bytes(b'x' * 16)
        other = read()
        assert other and not matches(expected, other)
        assert not matches(expected, (dev, ino, other[2]))  # Model inode reuse.
        marker.write_bytes(token)
        copied = read()
        assert copied and copied[2] == token and not matches(expected, copied)
        marker.unlink()
        root.rmdir()
        saved.rename(root)
        saved_token = marker.rename(base / 'saved-token')
        marker.symlink_to(saved_token)
        assert read() is None, 'followed token symlink in enrolled root'
        marker.unlink()
        saved_token.rename(marker)
        assert matches(expected, read()) and original.read_bytes() == b'example'


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Run without optimization so assertions execute')
    with TemporaryDirectory() as temp:
        probe(Path(temp))
    print('Storage identity probe passed')
