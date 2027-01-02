# Synthetic stdin/stdout contracts; these are not real PDF or image decoders.
import os
from pathlib import Path
import re
import sys
import time

PNG = b"\x89PNG\r\n\x1a\n"


def main(root, program, *args):
    root = Path(root)
    assert Path.cwd() == Path('/')
    assert 'MILTON_SYNTHETIC_SECRET' not in os.environ
    assert os.getpgrp() == os.getpgid(os.getppid())
    data = sys.stdin.buffer.read()
    with (root / 'calls').open('a') as log:
        print(program, *args, file=log)
    if args == ('--list-langs',):
        assert program == 'tesseract' and not data
        print('List of available languages (2):')
        print('eng\nnld' if not (root / 'no-nld').exists() else 'eng')
        if not (root / 'no-osd').exists():
            print('osd')
        return 0
    if args == ('-v',):
        assert program in ('pdftotext', 'pdftoppm') and not data
        print('synthetic version', file=sys.stderr)
        return {'pdftotext': 1, 'pdftoppm': 99}[program]
    if b'pause' in data:
        (root / 'paused').touch()
        for _ in range(500):
            if (root / 'resume').exists():
                break
            time.sleep(.01)
        else:
            return 1
    if b'timeout' in data:
        time.sleep(40)
    if (root / 'blank-pdf').exists() and program in ('pdftotext', 'tesseract'):
        return 0
    if program == 'pdftotext':
        assert args == ('-q', '-enc', 'UTF-8', '-', '-') and b'%PDF-' in data[:1024]
        if ((root / 'pdf-text-fails').exists()
                or (data.endswith(b'password') and not (root / 'fixed').exists())):
            print('SECRET pdf diagnostic', file=sys.stderr)
            print('SECRET partial stdout')
            return 1
        pages = data[data.index(b'%PDF-'):].partition(b'\n')[2]
        if pages.startswith(b'%\xe2\xe3\xcf\xd3\n'):
            # The runnable filing example uses the probe's real, hex-encoded PDF.
            lines = re.findall(rb'<([0-9a-f]+)> Tj T\*', pages)
            assert lines
            text = '\n'.join(bytes.fromhex(line.decode('ascii')).decode('cp1252') for line in lines)
            sys.stdout.buffer.write(text.encode('utf-8') + b'\f')
        else:
            sys.stdout.buffer.write(pages)
    elif program == 'pdftoppm':
        page = args[4]
        assert args == ('-q', '-png', '-gray', '-f', page, '-l', page, '-scale-to', '3508', '-')
        assert b'%PDF-' in data[:1024]
        if b'fail-page' in data.split(b'\f')[int(page) - 1] and not (root / 'fixed').exists():
            return 1
        if b'bad-render' in data:
            sys.stdout.buffer.write(b'not an image')
        else:
            sys.stdout.buffer.write(PNG + f'rendered page {page}'.encode())
    else:
        assert program == 'tesseract' and args[:3] == ('stdin', 'stdout', '-l')
        assert args[4:] == ('--psm', '1')
        if data.startswith(PNG):
            text = data[len(PNG):]
        elif data.startswith(b'\xff\xd8\xff'):
            text = data[3:]
        elif data.startswith((b'II*\0', b'MM\0*')):
            text = data[20:]
        else:
            (root / 'unrecognised-input').touch()
            return 1
        if text == b'broken' and not (root / 'fixed').exists():
            print('SECRET recognition diagnostic', file=sys.stderr)
            print('SECRET partial stdout')
            return 1
        if text == b'noisy':
            print('SECRET noisy line\n' * 10000, file=sys.stderr)
            text = b'legible anyway'
        if text == b'huge':
            text = b'X' * (16 * 1024 * 1024 + 1)
        if text == b'localised':
            text = args[3].encode()
        sys.stdout.buffer.write(text)
    return 0


sys.exit(main(*sys.argv[1:]))
