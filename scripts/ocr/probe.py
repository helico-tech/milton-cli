"""Manual native runner probe. Only 'check' is for development hosts."""
from contextlib import redirect_stderr, redirect_stdout
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import sys
import tarfile
import tempfile

MIB = 1024 * 1024
DOWNLOAD_CAP = 64 * MIB
MEMBER_CAP = 128 * MIB
HERE = Path(__file__).resolve().parent
PACKAGES = json.loads((HERE / 'packages.json').read_text())
MODEL = '65727574dfcd264acbb0c3e07860e4e9e9b22185'
ENGLISH = '7d4322bd2a7749724879683fc3912cb542f19906c83bcc1a52132556427170b2'
TARGETS = {
    'ubuntu-24.04': ('Linux', 'x86_64', 'X64', 'x86_64-linux-gnu', 'intel'),
    'ubuntu-24.04-arm': ('Linux', 'aarch64', 'ARM64', 'aarch64-linux-gnu', 'arm'),
    'macos-15': ('Darwin', 'arm64', 'ARM64', 'aarch64-apple-darwin', 'apple'),
}
IMAGES = {
    'PAPER': '20c7ed4456fb878edbe9b30d4bbe24b42613406ab7ba731a8d2202cdc3a2fa50',
    'WATER': '676fc25a287c5e0d5b32bfdcb341957c7746f1d09184cf0205130d2209e54a5f',
}


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def runner():
    env = os.environ
    require(all(env.get(k) == v for k, v in {
        'GITHUB_ACTIONS': 'true', 'RUNNER_ENVIRONMENT': 'github-hosted',
        'GITHUB_REPOSITORY': 'helico-tech/milton-cli', 'GITHUB_REF': 'refs/heads/main',
        'GITHUB_EVENT_NAME': 'workflow_dispatch',
    }.items()), 'manual hosted main workflow only')
    system, machine, arch, triple, receipt = TARGETS[env['OCR_TARGET']]
    require((platform.system(), platform.machine(), env['RUNNER_ARCH']) ==
            (system, machine, arch), 'wrong native target')
    return Path(env['RUNNER_TEMP']).resolve() / 'milton-ocr', triple, receipt


def inputs(triple):
    yield 'eng.traineddata', f'https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/{MODEL}/eng.traineddata', ENGLISH, None
    for name, pin in PACKAGES.items():
        version = pin['version']
        (build,) = [b for b in pin['sha256'] if b.startswith(triple)]
        filename = f"{name}.v{version.split('+')[0]}.{build}.tar.gz"
        url = f'https://github.com/JuliaBinaryWrappers/{name}_jll.jl/releases/download/{name}-v{version}/{filename}'
        yield name, url, pin['sha256'][build], pin['size'][build] if name == 'Tesseract' else None


def verified_input(path, sha, exact):
    limit = exact or DOWNLOAD_CAP
    with path.open('rb') as source:
        data = source.read(limit + 1)
    require(len(data) <= limit and (exact is None or len(data) == exact), f'{path.name} size mismatch')
    require(digest(data) == sha, f'{path.name} checksum mismatch')
    return data


def provision(root, triple):
    root.mkdir(mode=0o700)
    for name, url, sha, exact in inputs(triple):
        dest = root / name
        subprocess.run(['/usr/bin/curl', '-q', '-fsSL', '--proto', '=https', '--max-time', '90',
                        '--max-filesize', str(exact or DOWNLOAD_CAP), '-o', dest, url], check=True, env={})
        print(url, sha, len(verified_input(dest, sha, exact)))
    admit(root, runtime(root, triple, write=True))
    subprocess.run(['/usr/bin/cc', '-Wall', '-Werror', HERE / 'offline.c', '-o', root / 'offline'], check=True)


def native(data, machine):
    if machine == 'arm64':
        return data[:8] == bytes.fromhex('cffaedfe0c000001')
    return (data[:6] == b'\x7fELF\x02\x01' and
            int.from_bytes(data[18:20], 'little') == {'aarch64': 183, 'x86_64': 62}[machine])


def selected_members(data, name, *, expanded=512 * MIB, per_file=MEMBER_CAP, selected=512 * MIB):
    # Bound even ignored tar records and padding before parsing or resolving links.
    with tempfile.TemporaryFile() as raw, gzip.GzipFile(fileobj=io.BytesIO(data), mode='rb') as source:
        while chunk := source.read(MIB):
            require(raw.tell() + len(chunk) <= expanded, 'expanded archive too large')
            raw.write(chunk)
        raw.seek(0)
        with tarfile.open(fileobj=raw, mode='r:') as archive:
            for count, member in enumerate(archive, 1):
                require(count <= 16384 and 0 <= member.size <= expanded and not member.issparse(),
                        'invalid archive layout')
            # Charge aliases at their resolved size, not the link header's zero bytes.
            for member in archive.getmembers():
                path = Path(member.name)
                engine = name == 'Tesseract' and path == Path('bin/tesseract')
                if not engine and not (path.parent == Path('lib') and
                        re.fullmatch(r'lib[\w.+-]+(?:\.dylib|\.so(?:\.\d+)*)', path.name)):
                    continue
                limit = min(per_file, selected)
                with archive.extractfile(member) as stream:
                    contents = stream.read(limit + 1)
                require(len(contents) <= limit, 'runtime member too large')
                selected -= len(contents)
                yield path, contents


def runtime(root, triple, *, write=False):
    # Derive the reference directly from the reviewed package member, never installed files.
    expected = {}
    for name, _, sha, exact in inputs(triple):
        data = verified_input(root / name, sha, exact)
        if name == 'eng.traineddata':
            expected[Path('model') / name] = sha
            if write:
                (root / 'model').mkdir()
                (root / 'model' / name).write_bytes(data)
            continue
        for path, contents in selected_members(data, name):
            require(path not in expected, 'duplicate runtime member')
            require(native(contents, platform.machine()), 'wrong binary architecture')
            expected[path] = digest(contents)
            if not write:
                continue
            dest = root / path
            dest.parent.mkdir(exist_ok=True)
            mode = 0o700 if path == Path('bin/tesseract') else 0o600
            with open(dest, 'xb', opener=lambda p, f: os.open(p, f, mode)) as out:
                out.write(contents)
    return expected


def admit(root, expected):
    require(Path('bin/tesseract') in expected and expected.get(Path('model/eng.traineddata')) == ENGLISH,
            'missing approved input')
    for path, sha in expected.items():
        file = root / path
        require(file.resolve() == file and file.is_file() and digest(file.read_bytes()) == sha,
                f'unapproved {path}')
    require(os.access(root / 'bin/tesseract', os.X_OK), 'missing executable')


def rejects(operation, reason=None):
    try:
        operation()
    except ValueError as error:
        if reason and str(error) != reason:
            raise
        return
    raise RuntimeError('negative control accepted')


def controls(root, expected):
    engine = root / 'bin/tesseract'
    model = root / 'model/eng.traineddata'
    for file in (engine, model):
        saved = file.rename(root / 'held')
        if file == model:
            file.write_bytes(b'wrong')
        rejects(lambda: admit(root, expected), f'unapproved {file.relative_to(root)}')
        saved.replace(file)
        admit(root, expected)


def listing_failure(line):
    # Classify only rejected records. Never echo a path or arbitrary token.
    name, separator, result = line.lstrip().partition(' => ')
    if separator and result == 'not found':
        if not re.fullmatch(r'lib[A-Za-z0-9.+_-]{1,64}\.so(?:\.[0-9.]{1,10})?', name):
            name = 'redacted'
        return f'missing dependency: {name}'
    virtual = re.fullmatch(r'\s*(linux-(?:vdso|gate)\.so\.1)(?:\s+.*)?', line)
    if virtual:
        return f'unsupported virtual image: {virtual[1]}'
    return (f'unsupported loader entry: fields={len(line.split())} '
            f'arrow={"=>" in line} path={"/" in line}')


def scan_images(root, expected, trace, mac, listing):
    seen = set()
    engine = Path('bin/tesseract')
    rows = trace.split(b'\n') if mac else trace.splitlines()
    for index, raw in enumerate(rows):
        line = raw.decode()
        if listing:
            # glibc --list resolves the transitive closure without running initializers.
            if re.fullmatch(r'\s*linux-vdso\.so\.1 \(0x[0-9a-f]+\)', line):
                continue
            match = re.fullmatch(r'\s*(?:(\S+) => )?(/.+) \(0x[0-9a-f]+\)', line)
            if not match:
                raise ValueError(listing_failure(line))
            path = Path(match[2])
            require(not match[1] or match[1] == path.name or
                    (match[1].startswith('/') and Path(match[1]).resolve() == path.resolve()),
                    'unexpected library alias')
        elif mac:
            if 'dyld[' not in line:
                continue
            require(index != len(rows) - 1 and line.count('dyld[') == 1 and not re.search(r'[^\x20-\x7e]', line),
                    'malformed dyld trace')
            match = re.fullmatch(r'dyld\[\d+\]:\s+(?:<[^>]+>\s+)?(/.+)', line)
            if not match:
                leaf = r'[A-Za-z0-9_][A-Za-z0-9.+_-]{0,254}'
                prefix = r'dyld\[[0-9]+\]: '
                if re.fullmatch(prefix + rf'(?:move loaded to delayed: {leaf}|move delayed to loaded: {leaf}|'
                                rf'{leaf} has weak-def \(or flat lookup\) symbol used by {leaf}, so cannot be delayed)',
                                line):
                    continue
                require(not re.fullmatch(prefix + rf'has interposing tuples so cannot be delayed: {leaf}', line),
                        'dyld interposing tuples')
                raise ValueError('malformed dyld trace')
            path = Path(match[1])
            require('..' not in path.parts, 'invalid dyld image path')
            # Compare the raw spelling before Path normalizes dot components or separators.
            if match[1] == str(root / engine):
                require(path not in seen and path.resolve() == path and path.is_file() and
                        digest(path.read_bytes()) == expected.get(engine), 'unapproved dyld main')
                seen.add(path)
                continue
        else:
            if 'calling init: ' not in line:
                continue
            path = Path(line.split('calling init: ', 1)[1].strip())
        require(path.is_absolute(), 'relative loader result')
        # dyld shared-cache paths need not exist as individual files on disk.
        if mac and str(path).startswith(('/usr/lib/', '/System/Library/')):
            require(not path.name.startswith(('libtesseract.', 'libleptonica.')), 'system fallback')
            continue
        original = Path(os.path.normpath(path))
        path = path.resolve()
        if not mac and re.fullmatch(r'/usr/lib/(?:aarch64|x86_64)-linux-gnu/(?:ld-linux-[\w-]+|lib(?:c|m|pthread|dl|rt|gcc_s|stdc\+\+|gomp|atomic))\.so[.\d]*', str(path)):
            continue
        require(original == path and path.parent == root / 'lib' and path.relative_to(root) in expected,
                'unapproved library')
        if mac:
            require(match[1] == str(path), 'unapproved library')
            if path not in seen:
                require(path.is_file(), 'unapproved library')
                with path.open('rb') as image:
                    data = image.read(MEMBER_CAP + 1)
                require(len(data) <= MEMBER_CAP and digest(data) == expected[path.relative_to(root)],
                        'unapproved library')
        seen.add(path)
    if mac:
        require(root / engine in seen, 'missing dyld main')
        seen.remove(root / engine)
    for prefix in ('libtesseract.', 'libleptonica.'):
        require(any(path.name.startswith(prefix) for path in seen), 'missing runtime trace')
    return sorted(seen)


def check_libraries(root, expected, trace, mac, *, listing=False):
    try:
        return scan_images(root, expected, trace, mac, listing)
    except UnicodeDecodeError:
        if listing:
            raise ValueError('invalid UTF-8 in loader listing') from None
        if mac:
            raise ValueError('invalid UTF-8 in dyld trace') from None
        raise
    except (OSError, RuntimeError):
        raise ValueError('loader path resolution failed') from None


def run_native(root, scratch, args, data):
    command = [root / 'offline', *args]
    env = {'GITHUB_ACTIONS': 'true', 'LC_ALL': 'C', 'OMP_THREAD_LIMIT': '1'}
    if sys.platform == 'darwin':
        command = ['/usr/bin/sandbox-exec', '-p', '(version 1)(allow default)(deny network*)', *command]
    with tempfile.TemporaryFile(dir=scratch) as out, tempfile.TemporaryFile(dir=scratch) as err:
        try:
            result = subprocess.run(command, env=env, cwd=scratch, input=data, stdout=out, stderr=err, timeout=20)
        except (OSError, subprocess.TimeoutExpired):
            raise ValueError('native probe failed') from None
        require(not result.returncode, 'native probe failed')
        out.seek(0)
        err.seek(0)
        output, trace = out.read(MIB + 1), err.read(MIB + 1)
        require(max(len(output), len(trace)) <= MIB, 'native probe failed')
        return output, trace


def listing_shape(trace):
    anonymous = anonymous_first = other_singleton = other_first = named_vdso = False
    for index, row in enumerate(trace.split(b'\n')):
        if re.fullmatch(rb'\t \(0x[0-9a-f]{16}\)', row):
            anonymous = True
            anonymous_first |= index == 0
        elif len(row.split()) == 1:
            other_singleton = True
            other_first |= index == 0
        elif re.fullmatch(rb'[ \t]*linux-vdso\.so\.1 \(0x[0-9a-f]+\)', row):
            named_vdso = True
    return (f'{anonymous=} {anonymous_first=} {other_singleton=} {other_first=} {named_vdso=}')


def preflight(root, expected, scratch, machine, run=run_native):
    loader = {'x86_64': '/lib64/ld-linux-x86-64.so.2', 'aarch64': '/lib/ld-linux-aarch64.so.1'}[machine]

    def listing(stage, executable):
        try:
            trace, _ = run(root, scratch, [loader, '--list', executable], b'')
        except (ValueError, OSError, subprocess.TimeoutExpired):
            raise ValueError(f'loader {stage} failed') from None
        print(f'loader {stage}:', listing_shape(trace), flush=True)
        return trace

    listing('control', '/usr/bin/true')
    target = listing('target', root / 'bin/tesseract')
    return check_libraries(root, expected, target, False, listing=True)


def invoke(root, expected, scratch, args, data):
    out, err = run_native(root, scratch, [root / 'bin/tesseract', *args], data)
    libraries = check_libraries(root, expected, err, sys.platform == 'darwin')
    return out.decode().replace('\r\n', '\n').strip(' \t\n\f'), libraries


def recognize(root, triple, receipt):
    expected = runtime(root, triple)
    admit(root, expected)
    controls(root, expected)
    with tempfile.TemporaryDirectory(dir=root) as scratch:
        if sys.platform == 'linux':
            resolved = preflight(root, expected, scratch, platform.machine())
        version, libraries = invoke(root, expected, scratch, ['--version'], b'')
        if sys.platform == 'linux':
            require(libraries == resolved, 'loader preflight mismatch')
        require(version.splitlines()[:2] == ['tesseract 5.5.5', ' leptonica-1.87.0'], 'version mismatch')
        print(os.environ['GITHUB_SHA'], triple, root / 'bin/tesseract', version.splitlines()[:2], MODEL)
        for path, sha in sorted(expected.items()):
            if path.parent != Path('lib') or root / path in libraries:
                print(root / path, sha)
        args = ['stdin', 'stdout', '--tessdata-dir', root / 'model', '-l', 'eng',
                '--oem', '1', '--psm', '7', '--dpi', '300']
        count = 0
        for _ in range(2):
            for word, data in fixtures():
                text, linked = invoke(root, expected, scratch, args, data)
                require(text == word and linked == libraries, 'recognition or linkage mismatch')
                count += 1
    admit(root, expected)
    require(count == 4, 'incomplete probe')
    print('Missing executable and wrong model rejected; four offline matches', list(IMAGES.values()))
    with open(os.environ['GITHUB_OUTPUT'], 'a') as out:
        print(f'{receipt}={count}', file=out)


GLYPHS = {
    'A': ('01110', '11011', '11011', '11111', '11011', '11011', '11011'),
    'E': ('11111', '11000', '11000', '11110', '11000', '11000', '11111'),
    'P': ('11110', '11011', '11011', '11110', '11000', '11000', '11000'),
    'R': ('11110', '11011', '11011', '11110', '11010', '11011', '11011'),
    'T': ('11111', '00100', '00100', '00100', '00100', '00100', '00100'),
    'W': ('10001', '10001', '10001', '10101', '10101', '11011', '10001'),
}


def fixtures():
    white = b'\xff' * 24
    border = b'\xff' * (312 * 24)
    for word, sha in IMAGES.items():
        rows = []
        for y in range(7):
            pattern = '00'.join(GLYPHS[ch][y] for ch in word)
            ink = b''.join((b'\x00' if bit == '1' else b'\xff') * 8 for bit in pattern)
            rows.append((white + ink + white) * 8)
        data = b'P5\n312 104\n255\n' + border + b''.join(rows) + border
        require(len(data) == 32463 and digest(data) == sha and
                not any(token.encode() in data.upper() for token in IMAGES), 'bad fixture')
        yield word, data


def check_dyld(root, engine):
    from unittest.mock import patch

    libs = [Path('lib/libtesseract.5.5.dylib'), Path('lib/libleptonica.6.dylib')]
    extra = Path('lib/libpng16.16.dylib')
    z, xz = Path('lib/libz.1.dylib'), Path('lib/liblzma.5.dylib')
    pins = {engine: digest(b'inert')}
    (root / 'lib').mkdir()
    for lib in [*libs, extra, z, xz]:
        data = lib.name.encode()
        (root / lib).write_bytes(data)
        pins[lib] = digest(data)
    prefix = 'dyld[231]: <B9B2ADB6-E42B-3C2E-A20D-A06998AB74D6> '

    def parse(entries, expected=pins):
        trace = ''.join(f'{prefix}{entry}\n' for entry in entries).encode()
        return check_libraries(root, expected, trace, True)

    main = root / engine
    paths = [root / lib for lib in libs]
    rest = ['/usr/lib/libSystem.B.dylib', *paths]
    entries = [main, *rest]
    baseline = parse(entries)
    require(baseline == sorted(paths), 'dyld main mixed with libraries')
    require(parse([*entries, root / extra]) != baseline, 'undetected library set drift')
    rejects(lambda: parse([]))
    rejects(lambda: parse(rest))
    rejects(lambda: parse(entries, {**pins, engine: digest(b'other')}))
    rejects(lambda: parse(entries[:-1]), 'missing runtime trace')
    rejects(lambda: parse([main, paths[1]]), 'missing runtime trace')
    for bad, reason in (
        ('/usr/lib/libtesseract.5.5.dylib', 'system fallback'),
        ('/System/Library/libleptonica.6.dylib', 'system fallback'),
        ('/usr/lib/../lib/libSystem.B.dylib', 'invalid dyld image path'),
        (f'{root}/lib/../{z}', 'invalid dyld image path'),
        (f'{root}/lib/./{z.name}', 'unapproved library'),
        ('/tmp/unknown.dylib', 'unapproved library'),
    ):
        rejects(lambda: parse([*entries, bad]), reason)
    packaged = [*entries, root / z, root / xz]
    overlap = ['/usr/lib/libz.1.dylib', *packaged, '/usr/lib/liblzma.5.dylib']
    overlap_libraries = sorted([*paths, root / z, root / xz])
    require(parse(overlap) == overlap_libraries, 'dyld overlap rejected')
    (root / z).write_bytes(b'drift')
    try:
        rejects(lambda: parse(overlap), 'unapproved library')
    finally:
        (root / z).write_bytes(z.name.encode())

    def status(row, images):
        trace = ''.join(f'{prefix}{entry}\n' for entry in images)
        return check_libraries(root, pins, f'{trace}dyld[231]: {row}\n'.encode(), True)

    for row in ('move loaded to delayed: CoreFoundation',
                'move delayed to loaded: libpng16.16.dylib',
                'Foundation has weak-def (or flat lookup) symbol used by libz.1.dylib, so cannot be delayed'):
        require(status(row, entries) == baseline, 'dyld status counted as image')
    for leaf in ('', 'Private/Path', 'Private\tName', 'Private\rName', 'Private trailing', 'x' * 256):
        rejects(lambda: status('move loaded to delayed: ' + leaf, entries), 'malformed dyld trace')
    rejects(lambda: status('has interposing tuples so cannot be delayed: Private', entries), 'dyld interposing tuples')
    rejects(lambda: status('move delayed to loaded: libleptonica.6.dylib', entries[:-1]), 'missing runtime trace')

    valid = ''.join(f'{prefix}{entry}\n' for entry in entries).encode()
    no_uuid = valid.replace(f'{prefix}{paths[0]}\n'.encode(), f'dyld[231]: {paths[0]}\n'.encode())
    require(check_libraries(root, pins, no_uuid, True) == baseline, 'dyld library UUID required')
    require(check_libraries(root, pins, valid + 'engine progress\rterminé\u2028\n'.encode(), True) == baseline,
            'ordinary engine stderr changed dyld evidence')
    delayed = b'dyld[7]: move loaded to delayed: Secret'
    image = b'dyld[7]: /usr/lib/libpng16.16.dylib'
    for bad in (*(image + (char + '\n').encode() for char in '\u2028\u2029\u0085é'),
                delayed, image, image + b'\r\n', image + b'\tSecret\n', image + b'\x7fSecret\n',
                image + b'\x00dyld[7]: /Private/Secret\n', image + b'dyld[7]: /Private/Secret\n',
                b'warningdyld[7]: /tmp/Secret.dylib\n', b'progress\rdyld[7]: /tmp/Secret.dylib\n'):
        rejects(lambda: check_libraries(root, pins, valid + bad, True), 'malformed dyld trace')
    rejects(lambda: check_libraries(root, pins, valid + delayed + b'\n\xff', True), 'invalid UTF-8 in dyld trace')

    for error in (OSError, RuntimeError):
        with patch.object(Path, 'resolve', side_effect=error('/private/image')):
            rejects(lambda: parse(entries), 'loader path resolution failed')
            rejects(lambda: check_libraries(root, pins, b'calling init: /private/image', False),
                    'loader path resolution failed')

    alias = root / 'bin/alias'
    alias.symlink_to(main)
    rejects(lambda: parse([main, *entries]))
    for wrong in (alias, root / 'bin/other', f'{root}/bin/../bin/tesseract',
                  f'{root}/bin/./tesseract', f'{root}/bin//tesseract', '/tmp/unknown'):
        rejects(lambda: parse([wrong, *rest]))
        rejects(lambda: parse([wrong, *entries]))

    sandbox = ['/usr/bin/sandbox-exec', '-p', '(version 1)(allow default)(deny network*)', root / 'offline']
    trace = ''.join(f'{prefix}{entry}\n' for entry in overlap).encode()

    def launch(command, *, env, cwd, input, stdout, stderr, timeout):
        require(command == [*sandbox, main, *args] and cwd == root and input == b'', 'dyld command')
        require(env == {'GITHUB_ACTIONS': 'true', 'LC_ALL': 'C', 'OMP_THREAD_LIMIT': '1'} and timeout == 20,
                'native launch policy')
        stderr.write(trace)
        return subprocess.CompletedProcess(command, 0)

    with patch.object(subprocess, 'run', side_effect=launch) as run, patch.object(sys, 'platform', 'darwin'):
        for args in (['--version'], ['stdin']):
            run.reset_mock()
            require(invoke(root, pins, root, args, b'')[1] == overlap_libraries, 'dyld overlap rejected')
            run.assert_called_once()

    (first, _), (second, _) = fixtures()
    results = [('tesseract 5.5.5\n leptonica-1.87.0', baseline),
               (first, baseline), (second, overlap_libraries), (first, baseline), (second, baseline)]
    env = {'GITHUB_SHA': 'synthetic', 'GITHUB_OUTPUT': str(root / 'receipt')}
    with (patch.multiple(__name__, runtime=lambda *_: pins, admit=lambda *_: None, controls=lambda *_: None),
          patch(__name__ + '.invoke', side_effect=results) as run,
          patch.object(os, 'environ', env), patch.object(sys, 'platform', 'darwin'), redirect_stdout(io.StringIO())):
        rejects(lambda: recognize(root, 'aarch64-apple-darwin', 'synthetic'), 'recognition or linkage mismatch')
        require(run.call_count == 3, 'continued after recognition linkage mismatch')


def check_sizes(root):
    for triple, size in [('aarch64-linux-gnu', 74262851), ('x86_64-linux-gnu', 75608672),
                         ('aarch64-apple-darwin', 1576935)]:
        for name, _, _, exact in inputs(triple):
            require(exact == (size if name == 'Tesseract' else None), 'wrong size pin')
    require(DOWNLOAD_CAP == 67108864, 'changed download cap')
    sample = root / 'sample'
    sample.write_bytes(b'abc')
    sha = digest(b'abc')
    require(verified_input(sample, sha, 3) == b'abc', 'exact size rejected')
    for size in (2, 4):
        rejects(lambda: verified_input(sample, sha, size), 'sample size mismatch')
    rejects(lambda: verified_input(sample, digest(b'bad'), 3), 'sample checksum mismatch')

    raw = io.BytesIO()
    with tarfile.open(fileobj=raw, mode='w') as archive:
        member = tarfile.TarInfo('lib/libfixture.so.1')
        member.size = 3
        archive.addfile(member, io.BytesIO(b'abc'))
        link = tarfile.TarInfo('lib/libfixture.so')
        link.type = tarfile.SYMTYPE
        link.linkname = 'libfixture.so.1'
        archive.addfile(link)
    data = gzip.compress(raw.getvalue())

    def extract(**limits):
        return list(selected_members(data, 'sample', **limits))

    require(len(extract(expanded=raw.tell(), per_file=3, selected=6)) == 2, 'archive boundary')
    rejects(lambda: extract(expanded=raw.tell() - 1), 'expanded archive too large')
    rejects(lambda: extract(per_file=2), 'runtime member too large')
    rejects(lambda: extract(selected=5), 'runtime member too large')


def check_native(root):
    from unittest.mock import patch

    args = ['/lib/ld-linux-aarch64.so.1', '--list', '/usr/bin/true']
    scratch = root / 'scratch'
    scratch.mkdir()

    def launch():
        return run_native(root, scratch, args, b'')

    def inert(command, *, env, cwd, input, stdout, stderr, timeout):
        require(command == [root / 'offline', *args] and cwd == scratch and input == b'', 'native command')
        require(env == {'GITHUB_ACTIONS': 'true', 'LC_ALL': 'C', 'OMP_THREAD_LIMIT': '1'} and timeout == 20,
                'native launch policy')
        if isinstance(result, Exception):
            raise result
        stdout.write(out)
        stderr.write(err)
        return subprocess.CompletedProcess(command, result)

    with patch.object(subprocess, 'run', side_effect=inert) as run, patch.object(sys, 'platform', 'linux'):
        out, err, result = b'o' * MIB, b'e' * MIB, 0
        require(launch() == (out, err), 'native output boundary')
        for out, err, result in ((b'x' * (MIB + 1), b'', 0), (b'', b'x' * (MIB + 1), 0),
                                 (b'private', b'private', 1),
                                 (b'', b'', OSError('private')), (b'', b'', subprocess.TimeoutExpired('private', 20))):
            run.reset_mock()
            with redirect_stdout(io.StringIO()) as log, redirect_stderr(io.StringIO()) as errors:
                rejects(launch, 'native probe failed')
            run.assert_called_once()
            require(not log.getvalue() and not errors.getvalue(), 'unexpected native failure output')


def check_preflight(root, expected, listing, paths):
    row = b'\t (0x0000abcdef123456)'
    named = 'anonymous=False anonymous_first=False other_singleton=False other_first=False named_vdso=True'
    other = 'anonymous=False anonymous_first=False other_singleton=True other_first=True named_vdso=False'
    mixed = 'anonymous=True anonymous_first=True other_singleton=False other_first=False named_vdso=True'
    reason = 'unsupported loader entry: fields=1 arrow=False path=False'
    require(listing_shape(listing) == named, 'named virtual shape')
    require(listing_shape(listing + b'\n' + row) == mixed.replace('first=True', 'first=False'), 'late row')
    for bad in (row[:-2] + b')', row[:-1] + b'0)', row.replace(b'a', b'A'), row[1:], row + b'\r',
                row + b'\x1b', b'unknown'):
        require(listing_shape(bad) == other, 'unexpected singleton shape')
        rejects(lambda: check_libraries(root, expected, bad + b'\n' + listing, False, listing=True), reason)

    for machine, loader in (('aarch64', '/lib/ld-linux-aarch64.so.1'), ('x86_64', '/lib64/ld-linux-x86-64.so.2')):
        calls = []
        outputs = iter([listing, row + b'\n' + listing, b'unknown', listing])

        def synthetic(base, cwd, args, data):
            require((base, cwd, data) == (root, root, b''), 'listing inputs')
            calls.append(args)
            return next(outputs), b'private'

        with redirect_stdout(io.StringIO()) as log:
            rejects(lambda: preflight(root, expected, root, machine, synthetic), reason)
            require(preflight(root, expected, root, machine, synthetic) == paths, 'target admission')
        require(calls == [[loader, '--list', '/usr/bin/true'], [loader, '--list', root / 'bin/tesseract']] * 2,
                'listing order')
        require(log.getvalue().splitlines() == [f'loader control: {named}', f'loader target: {mixed}',
                                               f'loader control: {other}', f'loader target: {named}'],
                'listing diagnostics')

        for stage, count in (('control', 1), ('target', 2)):
            calls.clear()

            def failing(base, cwd, args, data):
                calls.append(args)
                if len(calls) == count:
                    raise ValueError('private diagnostic')
                return listing, b'private'

            with redirect_stdout(io.StringIO()) as log, redirect_stderr(io.StringIO()) as errors:
                rejects(lambda: preflight(root, expected, root, machine, failing), f'loader {stage} failed')
            require(len(calls) == count, 'continued after loader failure')
            require(not errors.getvalue() and log.getvalue() == ('' if count == 1 else f'loader control: {named}\n'),
                    'unexpected loader failure output')


def check():
    from unittest.mock import patch

    require(len(list(fixtures())) == 2, 'missing image')
    for _, _, _, triple, _ in TARGETS.values():
        pins = list(inputs(triple))
        require(len(pins) == 13 and all(re.fullmatch('[a-f0-9]{64}', sha) for _, _, sha, _ in pins),
                'incomplete pins')
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        check_sizes(root)
        check_native(root)
        libs = ['libtesseract.so.5', 'libleptonica.so.6']
        expected = {Path('lib') / name: 'synthetic' for name in libs}
        paths = sorted(root / path for path in expected)
        listing = ('\tlinux-vdso.so.1 (0x123)\n\t/usr/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2 (0x456)\n' + '\n'.join(
            f'\t{path.name} => {root}/bin/../lib/{path.name} (0x123)' for path in paths)).encode()
        check_preflight(root, expected, listing, paths)
        rejects(lambda: check_libraries(root, expected, listing.replace(str(root).encode(), b'/usr'),
                                        False, listing=True))
        for record, reason in (
            (b'libpng.so => not found', 'missing dependency: libpng.so'),
            (b'/tmp/libhidden.so => not found', 'missing dependency: redacted'),
            (b'libhidden.so /tmp/private => not found', 'missing dependency: redacted'),
            (b'libhidden.so\x1b => not found', 'missing dependency: redacted'),
            (b'lib' + b'x' * 100 + b'.so => not found', 'missing dependency: redacted'),
            (b'linux-vdso.so.1 => (0x123)', 'unsupported virtual image: linux-vdso.so.1'),
            (b'unknown.so (0x123)', 'unsupported loader entry: fields=2 arrow=False path=False'),
            (b'libbad.so => /tmp/hidden\x1b[31m', 'unsupported loader entry: fields=3 arrow=True path=True'),
            (b'libbad.so => /tmp/hidden\xff (0x123)', 'invalid UTF-8 in loader listing'),
        ):
            rejects(lambda: check_libraries(root, expected, listing + b'\n' + record, False, listing=True), reason)
        prefix = '  1: calling init: '
        trace = '\n'.join(prefix + str(root / path) for path in expected).encode()
        require(check_libraries(root, expected, trace, False) == paths, 'trace parser')
        with patch(__name__ + '.run_native', return_value=(b'', trace)), patch.object(sys, 'platform', 'linux'):
            require(invoke(root, expected, root, ['--version'], b'')[1] == paths, 'Linux live trace rejected')
        for bad in (b'/usr/lib/libtesseract.so.5', b'/tmp/unknown'):
            rejects(lambda: check_libraries(root, expected, trace + b'\n' + prefix.encode() + bad, False))
        rejects(lambda: check_libraries(root, expected, b'', False))
        # No executable or valid model is created by the local checks.
        engine = Path('bin/tesseract')
        model = Path('model/eng.traineddata')
        (root / 'bin').mkdir()
        (root / 'model').mkdir()
        (root / model).write_bytes(b'wrong')
        (root / engine).write_bytes(b'inert')
        check_dyld(root, engine)
        pins = {engine: digest(b'inert'), model: ENGLISH}
        rejects(lambda: admit(root, pins), f'unapproved {model}')
        (root / engine).unlink()
        rejects(lambda: admit(root, pins), f'unapproved {engine}')
    print('Synthetic raster, pin, size, archive, admission and loader checks passed')


if __name__ == '__main__':
    mode, = sys.argv[1:]
    if mode == 'check':
        check()
    elif mode == 'provision':
        root, triple, _ = runner()
        provision(root, triple)
    elif mode == 'recognize':
        recognize(*runner())
    else:
        raise SystemExit('unknown mode')
