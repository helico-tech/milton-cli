"""Manual native runner probe. Only 'check' is for development hosts."""
from bisect import bisect_right
from collections import Counter, defaultdict
from contextlib import redirect_stderr, redirect_stdout
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import re
import select
import subprocess
import sys
import tarfile
import tempfile
import time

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


class TraceError(ValueError):
    def __init__(self, category, message):
        super().__init__(message)
        self.category = category


def scan_images(root, expected, trace, mac, listing, seen, overlaps):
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
            if index == len(rows) - 1 or line.count('dyld[') != 1 or re.search(r'[^\x20-\x7e]', line):
                raise TraceError('malformed-record', 'malformed dyld trace')
            match = re.fullmatch(r'dyld\[\d+\]:\s+(?:<[^>]+>\s+)?(/.+)', line)
            if not match:
                leaf = r'[A-Za-z0-9_][A-Za-z0-9.+_-]{0,254}'
                prefix = r'dyld\[[0-9]+\]: '
                if re.fullmatch(prefix + rf'(?:move loaded to delayed: {leaf}|move delayed to loaded: {leaf}|'
                                rf'{leaf} has weak-def \(or flat lookup\) symbol used by {leaf}, so cannot be delayed)',
                                line):
                    continue
                if re.fullmatch(prefix + rf'has interposing tuples so cannot be delayed: {leaf}', line):
                    raise TraceError('interposing', 'dyld interposing tuples')
                raise TraceError('malformed-record', 'malformed dyld trace')
            path = Path(match[1])
            # Compare the raw spelling before Path normalizes dot components or separators.
            if match[1] == str(root / engine):
                if (path in seen or path.resolve() != path or not path.is_file() or
                        digest(path.read_bytes()) != expected.get(engine)):
                    raise TraceError('unapproved-main', 'unapproved dyld main')
                seen.add(path)
                continue
        else:
            if 'calling init: ' not in line:
                continue
            path = Path(line.split('calling init: ', 1)[1].strip())
        require(path.is_absolute(), 'relative loader result')
        # dyld shared-cache paths need not exist as individual files on disk.
        if mac and str(path).startswith(('/usr/lib/', '/System/Library/')):
            if '..' in path.parts:
                raise TraceError('invalid-system-image', 'system fallback')
            if Path('lib') / path.name in expected or path.name.startswith(('libtesseract.', 'libleptonica.')):
                if not re.fullmatch(r'lib[A-Za-z0-9.+_-]{1,76}', path.name):
                    raise TraceError('invalid-system-image', 'system fallback')
                origin = 'usr-lib' if str(path).startswith('/usr/lib/') else 'system-library'
                overlaps.setdefault((origin, path.name), set()).add(match[1])
            continue
        original = Path(os.path.normpath(path))
        path = path.resolve()
        if not mac and re.fullmatch(r'/usr/lib/(?:aarch64|x86_64)-linux-gnu/(?:ld-linux-[\w-]+|lib(?:c|m|pthread|dl|rt|gcc_s|stdc\+\+|gomp|atomic))\.so[.\d]*', str(path)):
            continue
        if original != path or path.parent != root / 'lib' or path.relative_to(root) not in expected:
            raise TraceError('unapproved-library', 'unapproved library')
        seen.add(path)
    if mac and root / engine not in seen:
        raise TraceError('missing-main', 'missing dyld main')
    for prefix in ('libtesseract.', 'libleptonica.'):
        if not any(path.name.startswith(prefix) for path in seen):
            raise TraceError('missing-runtime', 'missing runtime trace')


def otool(path, launch=subprocess.Popen):
    deadline = time.monotonic() + 2
    output = bytearray()
    with launch(['/usr/bin/otool', '-arch', 'arm64', '-l', path], env={'LC_ALL': 'C'},
                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            streams = [child.stdout, child.stderr]
            while streams:
                remaining = deadline - time.monotonic()
                require(remaining > 0, 'tool timeout')
                ready, _, _ = select.select(streams, [], [], remaining)
                require(ready, 'tool timeout')
                for stream in ready:
                    chunk = os.read(stream.fileno(), min(65536, MIB + 1 - len(output)))
                    if not chunk:
                        streams.remove(stream)
                    else:
                        require(stream is child.stdout and len(output) + len(chunk) <= MIB, 'tool output')
                        output.extend(chunk)
            require(child.wait(timeout=deadline - time.monotonic()) == 0, 'tool failure')
        finally:
            child.kill()
    return bytes(output)


def dylib_version(row, label):
    if row == label + ' n/a':
        return True
    match = re.fullmatch(label + r' ([0-9]{1,5})\.([0-9]{1,3})\.([0-9]{1,3})', row)
    return match and int(match[1]) <= 65535 and int(match[2]) <= 255 and int(match[3]) <= 255


def dylib_metadata(offset, row):
    if offset == 28:
        return re.fullmatch(r'options(?: weak)?(?: re-export)?(?: upward)?(?: delay-init)?', row)
    stamp = re.fullmatch(
        r'time stamp ([0-9]{1,10}) (?:Sun|Mon|Tue|Wed|Thu|Fri|Sat) '
        r'(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec) (?: [1-9]|[12][0-9]|3[01]) '
        r'(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9] [0-9]{4}', row)
    return stamp and int(stamp[1]) <= 0xffffffff


def load_edges(path, output, names):
    require(len(output) <= MIB and output.endswith(b'\n') and not re.search(rb'[\x00-\x08\x0b-\x1f\x7f]', output),
            'invalid output')
    header, *commands = output.decode().split('\nLoad command ')
    require(header in (f'{path}:', f'{path} (architecture arm64):') and commands, 'invalid header')
    edges = []
    for number, block in enumerate(commands):
        rows = [line.strip() for line in block.splitlines()]
        require(len(rows) >= 3 and rows[0] == str(number) and
                re.fullmatch(r'cmd LC_[A-Z0-9_]+', rows[1]) and
                re.fullmatch(r'cmdsize [0-9]{1,10}', rows[2]) and
                not any(row.startswith(('cmd ', 'Load command ')) for row in rows[3:]), 'invalid command')
        size = int(rows[2].split()[1])
        require(8 <= size <= 0xffffffff and size % 8 == 0, 'invalid arm64 command size')
        if rows[1] not in ('cmd LC_LOAD_DYLIB', 'cmd LC_LOAD_WEAK_DYLIB', 'cmd LC_REEXPORT_DYLIB',
                           'cmd LC_LOAD_UPWARD_DYLIB', 'cmd LC_LAZY_LOAD_DYLIB', 'cmd LC_ID_DYLIB'):
            continue
        match = re.fullmatch(r'name (.+) \(offset (24|28)\)', rows[3]) if len(rows) == 7 else None
        require(match, 'invalid dylib name')
        offset = int(match[2])
        require(size >= offset + len(match[1].encode()) + 1 and dylib_metadata(offset, rows[4]) and
                dylib_version(rows[5], 'current version') and dylib_version(rows[6], 'compatibility version'),
                'invalid dylib command')
        if rows[1] == 'cmd LC_ID_DYLIB':
            continue
        target = match[1]
        name = target.rsplit('/', 1)[-1]
        if name in names:
            kind = next((label for prefix, label in (
                ('/usr/lib/', 'usr-lib'), ('/System/Library/', 'system-library'), ('@rpath/', 'rpath'),
                ('@loader_path/', 'loader-path'), ('@executable_path/', 'executable-path'),
            ) if target.startswith(prefix)), 'unknown')
            if kind in ('usr-lib', 'system-library') and '..' in target.split('/'):
                kind = 'unknown'
            edges.append((kind, name))
    return sorted(edges)


def verify_image(root, expected, path):
    try:
        require(path.resolve() == path and path.is_file(), 'unverified image')
        with path.open('rb') as image:
            data = image.read(MEMBER_CAP + 1)
        require(len(data) <= MEMBER_CAP and digest(data) == expected.get(path.relative_to(root)), 'unverified image')
    except (ValueError, OSError, RuntimeError):
        raise TraceError('image', 'unverified image') from None


def declared_edges(root, expected, seen, names, tool, incomplete):
    main = root / 'bin/tesseract'
    images = ([main] if main in seen else []) + sorted(seen - {main})
    edges = []
    pairs = set()
    repeated = False
    missing = names.copy()
    incomplete |= main not in seen or len(images) > 32
    for path in images[:32]:
        try:
            source = 'main' if path == main else path.name
            require(re.fullmatch(r'[A-Za-z0-9.+_-]{1,79}', source), 'invalid source')
            verify_image(root, expected, path)
            for kind, name in load_edges(path, tool(path), names):
                missing.discard(name)
                incomplete |= kind == 'unknown'
                repeated |= (source, name) in pairs
                pairs.add((source, name))
                edges.append(f'{source}->{kind}:{name}')
        except (ValueError, OSError, RuntimeError, subprocess.SubprocessError):
            incomplete = True
    edges = list(dict.fromkeys(edges))
    if not edges:
        return '; declared=unavailable', pairs, True
    incomplete = incomplete or bool(missing) or len(edges) > 8
    status = '; incomplete declarations' if incomplete else '; partial declarations'
    return '; declared=' + ','.join(edges[:8]) + status, pairs, incomplete or repeated


def require_binding(ok, category):
    if not ok:
        raise TraceError(category, 'binding diagnostic failed')


def binding_rows(trace):
    pid = None
    for raw in io.BytesIO(trace):
        try:
            line = raw.decode()
        except UnicodeDecodeError:
            raise TraceError('framing', 'invalid binding record') from None
        if 'dyld[' not in line:
            continue
        row = re.fullmatch(r'dyld\[([0-9]+)\]: ([ -~]+)\n', line)
        require_binding(row and 'dyld[' not in row[2] and pid in (None, row[1]), 'framing')
        pid = row[1]
        yield row[2]


def binding_status(row, address):
    # Shared cache ranges describe the cache as a whole, not individual images.
    return (re.fullmatch(rf'(?:cache (?:GOT |singleton )?)?fixup: \*{address} '
                         rf'(?:= {address}|\(skipping missing weak bind\))(?: <.+>| \(.+\))?', row) or
            row in ('Mapping the shared cache system wide', 'mapped dyld cache file system wide',
                    'mapped cache does not contain dynamic config data') or
            re.fullmatch(r'(?:re-using existing shared cache|mapped dyld cache file private to process) \(.*\):', row) or
            re.fullmatch(rf'        {address}->{address} init=[0-9a-fA-F]+, max=[0-9a-fA-F]+ .+', row) or
            re.fullmatch(rf'marking shared cache range {address} permissions: {address} -> {address}', row) or
            re.fullmatch(r'Setting up kernel page-in linking for subcache [0-9]+', row) or
            re.fullmatch(r'__map_with_linking_np\((?:/.+|subcache [0-9]+)\) failed, falling back to linking in-process',
                         row) or
            re.fullmatch(rf'(?:dyld cache function variant patch: \*|cache patch: ){address} = {address}', row) or
            re.fullmatch(rf'mprotect {address}->{address} to read-(?:only|write) \(.+\)', row) or
            re.fullmatch(r"looking for weak-def symbol '[^' ]+':|  using (?:non-weak )?'[^' ]+' in /.+|"
                         r"  found [^' ]+ in map, using impl from /.+|"
                         r"  did not find unhidden '[^' ]+', trying self \([^/]+\)|"
                         r"  found use of '[^' ]+' in cache, need to override: /.+", row))


def binding_targets(trace, images, names, aliases):
    ranges = []
    binds = []
    unrecognized = 0
    mapped = defaultdict(list)
    alias_seen = False
    page_in = False
    image = None
    address = r'0x[0-9a-fA-F]{1,16}'
    segment = re.compile(rf' *([A-Za-z0-9_]{{1,16}}) \([r.][w.][x.]\) ({address})->({address})'
                         rf'( \(fileOffset={address}, size=[0-9]+KB\))? ?')
    bind = re.compile(rf'<([^/]+)/bind#[0-9]+> -> (?:missing-weak-bind(?: \(.+\))?|'
                      rf'({address})(?: \(([^/]+)(?:/.+|\+{address})\))?)')
    for row in binding_rows(trace):
        header = re.fullmatch(r'(Mapping|Kernel mapped|Using mapping in dyld cache for|'
                              r'Setting up kernel page-in linking for) (/.+?)( \(slice offset=0x[0-9a-fA-F]+\))?', row)
        if header:
            require_binding(not header[3] or header[1] == 'Mapping', 'invalid mapping')
            # Page-in linking lists subranges again, not new mappings.
            page_in = header[1].startswith('Setting up')
            image = None if page_in else header[2]
            segments = set()
            if image in images:
                require_binding(header[1] != 'Kernel mapped' and
                                (header[1] == 'Mapping' or images[image][1] == 'system'), 'invalid mapping')
            continue
        match = segment.fullmatch(row)
        if match and (image or page_in):
            start, end = int(match[2], 16), int(match[3], 16)
            require_binding(page_in == bool(match[4]) and start <= end, 'invalid mapping')
            # Mapping headers precede mmap; only a segment confirms the attempt.
            if image and not segments:
                paths = mapped[image.rsplit('/', 1)[-1]]
                require_binding(image not in images or image not in paths, 'repeated mapping')
                paths.append(image)
            if image in images:
                require_binding(match[1] not in segments, 'repeated mapping')
                if start < end and match[1] not in ('__PAGEZERO', '__LINKEDIT'):
                    ranges.append((start, end, image))
            segments.add(match[1])
            continue
        image = None
        page_in = False
        match = bind.fullmatch(row)
        if match:
            alias_seen |= match[3] in aliases
            if match[3] in names:
                binds.append((match[1], match[3], int(match[2], 16)))
            continue
        if not binding_status(row, address):
            unrecognized += 1
    require_binding({path for _, _, path in ranges} == images.keys(), 'missing mapping')
    # Another copy can reuse the address of a failed or unloaded mapping.
    require_binding(all(path in images for name in names for path in mapped[name]), 'ambiguous mapping')
    ranges.sort()
    for previous, current in zip(ranges, ranges[1:]):
        require_binding(previous[1] <= current[0], 'overlapping ranges')
    return ranges, binds, mapped, unrecognized, alias_seen or not aliases.isdisjoint(mapped)


def binding_summary(ranges, binds, images, sources, ambiguous, pairs, incomplete):
    counts = defaultdict(Counter)
    others = {}
    starts = [start for start, _, _ in ranges]
    for source, target, address in binds:
        reportable = re.fullmatch(r'[A-Za-z0-9.+_-]{1,79}', source)
        if source in ambiguous and reportable:
            source = f'ambiguous:{source}'
            incomplete = True
        elif source in sources and reportable:
            source = sources[source]
        else:
            source = others.setdefault(source, f'other:{len(others) + 1}')
            incomplete = True
        index = bisect_right(starts, address) - 1
        provider = 'unknown'
        if index >= 0:
            _, end, path = ranges[index]
            if address < end and images[path][0] == target:
                provider = images[path][1]
        counts[source, target][provider] += 1
        incomplete |= provider == 'unknown'
    incomplete |= not pairs.issubset(counts) or len(counts) > 8
    entries = [f"{src}->{dst} packaged={c['packaged']} system={c['system']} unknown={c['unknown']}"
               for (src, dst), c in sorted(counts.items())[:8]]
    return (','.join(entries) or 'none') + ('; incomplete bindings' if incomplete else '; complete bindings')


def providers(root, expected, seen, overlaps, pairs, incomplete, diagnostic):
    try:
        verify_image(root, expected, root / 'bin/tesseract')
        trace = diagnostic()
        names = {name for _, name in overlaps}
        images = {path: (name, 'system') for (_, name), paths in overlaps.items() for path in paths}
        for path in seen:
            verify_image(root, expected, path)
            if path.name in names:
                images[str(path)] = (path.name, 'packaged')
        pins = {expected.get(Path('lib') / name) for name in names}
        aliases = {p.name for p, sha in expected.items() if p.parent == Path('lib') and sha in pins} - names
        ranges, binds, mapped, unrecognized, alias_seen = binding_targets(trace, images, names, aliases)
        incomplete |= alias_seen
        sources = {p.name: 'main' if p == root / 'bin/tesseract' else p.name
                   for p in seen if mapped[p.name] == [str(p)]}
        ambiguous = names | {p.name for p in seen if len(mapped[p.name]) > 1}
        summary = binding_summary(ranges, binds, images, sources, ambiguous, pairs, incomplete or bool(unrecognized))
        return summary + (f'; unrecognized={unrecognized}' if unrecognized else '')
    except TraceError as error:
        return 'unavailable: ' + error.category
    except (ValueError, OSError, RuntimeError, subprocess.SubprocessError):
        return 'unavailable: launch'
    except Exception:
        return 'unavailable: internal'


def check_libraries(root, expected, trace, mac, *, listing=False, tool=None, diagnostic=None):
    seen = set()
    overlaps = {}
    suffix = ''
    try:
        scan_images(root, expected, trace, mac, listing, seen, overlaps)
    except (ValueError, OSError, RuntimeError) as error:
        if listing and isinstance(error, UnicodeDecodeError):
            raise ValueError('invalid UTF-8 in loader listing') from None
        if not overlaps:
            if isinstance(error, (OSError, RuntimeError)):
                raise ValueError('loader path resolution failed') from None
            if mac and isinstance(error, UnicodeDecodeError):
                raise ValueError('invalid UTF-8 in dyld trace') from None
            raise
        # Keep the collision, never the failing path or raw trace.
        if isinstance(error, UnicodeDecodeError):
            category = 'invalid-utf8'
        elif isinstance(error, (OSError, RuntimeError)):
            category = 'path-resolution'
        else:
            category = error.category if isinstance(error, TraceError) else 'unknown'
        suffix = f'; incomplete trace: {category}'
    if overlaps:
        # The packaged alias may appear after the OS image.
        details = []
        alias_gap = False
        shown = sorted(overlaps)[:4]
        for origin, name in shown:
            pin = expected.get(Path('lib') / name)
            aliases = sorted(p.name for p in seen if p.parent == root / 'lib' and pin and
                             expected[p.relative_to(root)] == pin)
            alias_gap |= aliases != [name]
            loaded = name if name in aliases else next(iter(aliases), 'none')
            if not re.fullmatch(r'[A-Za-z0-9.+_-]{1,79}', loaded):
                loaded = 'redacted'
            details.append(f'{origin}:{name} packaged={loaded}')
        evidence, pairs, incomplete = '; declared=unavailable', set(), True
        if tool:
            evidence, pairs, incomplete = declared_edges(root, expected, seen, {name for _, name in shown},
                                                         tool, bool(suffix) or len(overlaps) > 4)
        if diagnostic:
            evidence += '; providers=' + providers(root, expected, seen, overlaps, pairs,
                                                    incomplete or alias_gap, diagnostic)
        raise ValueError(f'system fallback ({len(overlaps)}): ' + '; '.join(details) + suffix + evidence)
    if mac:
        seen.remove(root / 'bin/tesseract')
    return sorted(seen)


def run_native(root, scratch, args, data, *, bindings=False):
    mac = sys.platform == 'darwin'
    command = [root / 'offline', *(['--bindings'] if bindings else []), *args]
    env = {'GITHUB_ACTIONS': 'true', 'LC_ALL': 'C', 'OMP_THREAD_LIMIT': '1'}
    if mac:
        command = ['/usr/bin/sandbox-exec', '-p', '(version 1)(allow default)(deny network*)', *command]
    with tempfile.TemporaryFile(dir=scratch) as out, tempfile.TemporaryFile(dir=scratch) as err:
        try:
            result = subprocess.run(command, env=env, cwd=scratch, input=data, stdout=out, stderr=err, timeout=20)
        except (OSError, subprocess.TimeoutExpired):
            raise TraceError('launch', 'native probe failed') from None
        limit = 32 * MIB - 1 if bindings else MIB
        if result.returncode:
            category = 'limit' if bindings and max(out.tell(), err.tell()) > limit else 'launch'
            raise TraceError(category, 'native probe failed')
        out.seek(0)
        err.seek(0)
        output, trace = out.read(limit + 1), err.read(limit + 1)
        if max(len(output), len(trace)) > limit:
            raise TraceError('limit', 'native probe failed')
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
    mac = sys.platform == 'darwin'
    command = [root / 'bin/tesseract', *args]
    out, err = run_native(root, scratch, command, data)

    def bindings():
        return run_native(root, scratch, command, b'', bindings=True)[1]

    libraries = check_libraries(root, expected, err, mac, tool=otool,
                                diagnostic=bindings if mac and args == ['--version'] else None)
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
    from unittest.mock import MagicMock, patch

    libs = [Path('lib/libtesseract.5.5.dylib'), Path('lib/libleptonica.6.dylib')]
    extra = Path('lib/libpng16.16.dylib')
    pins = {path: path.name for path in [*libs, extra]}
    pins[engine] = digest(b'inert')
    prefix = 'dyld[231]: <B9B2ADB6-E42B-3C2E-A20D-A06998AB74D6> '

    def parse(entries, expected=pins, tool=None):
        trace = ''.join(f'{prefix}{entry}\n' for entry in entries).encode()
        return check_libraries(root, expected, trace, True, tool=tool)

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
    rejects(lambda: parse(entries[:-1]))
    unavailable = '; declared=unavailable'
    rejects(lambda: parse([*entries, '/usr/lib/libtesseract.5.5.dylib']),
            'system fallback (1): usr-lib:libtesseract.5.5.dylib packaged=libtesseract.5.5.dylib' + unavailable)
    overlap = '/System/Library/private/libpng16.16.dylib'
    rejects(lambda: parse([overlap, *entries]),
            'system fallback (1): system-library:libpng16.16.dylib packaged=none' + unavailable)
    rejects(lambda: parse([*entries, overlap, '/tmp/private/unknown.dylib']),
            'system fallback (1): system-library:libpng16.16.dylib packaged=none; incomplete trace: unapproved-library' + unavailable)

    def status(row, images):
        trace = ''.join(f'{prefix}{entry}\n' for entry in images)
        return check_libraries(root, pins, f'{trace}dyld[231]: {row}\n'.encode(), True)

    fallback = 'system fallback (1): system-library:libpng16.16.dylib packaged=none'
    for row in ('move loaded to delayed: CoreFoundation',
                'move delayed to loaded: libpng16.16.dylib',
                'Foundation has weak-def (or flat lookup) symbol used by libz.1.dylib, so cannot be delayed'):
        require(status(row, entries) == baseline, 'dyld status counted as image')
        rejects(lambda: status(row, [*entries, overlap]), fallback + unavailable)
    for leaf in ('', 'Private/Path', 'Private\tName', 'Private\rName', 'Private trailing', 'x' * 256):
        rejects(lambda: status('move loaded to delayed: ' + leaf, [*entries, overlap]),
                fallback + '; incomplete trace: malformed-record' + unavailable)
    rejects(lambda: status('has interposing tuples so cannot be delayed: Private', [*entries, overlap]),
            fallback + '; incomplete trace: interposing' + unavailable)
    rejects(lambda: status('move delayed to loaded: libleptonica.6.dylib', [*entries[:-1], overlap]),
            fallback + '; incomplete trace: missing-runtime' + unavailable)

    valid = ''.join(f'{prefix}{entry}\n' for entry in entries).encode()
    require(check_libraries(root, pins, valid + 'engine progress\rterminé\u2028\n'.encode(), True) == baseline,
            'ordinary engine stderr changed dyld evidence')
    delayed = b'dyld[7]: move loaded to delayed: Secret'
    image = b'dyld[7]: /usr/lib/libpng16.16.dylib'
    for bad in (*(image + (char + '\n').encode() for char in '\u2028\u2029\u0085é'),
                delayed, image, image + b'\r\n', image + b'\tSecret\n', image + b'\x7fSecret\n',
                image + b'\x00dyld[7]: /Private/Secret\n', image + b'dyld[7]: /Private/Secret\n',
                b'warningdyld[7]: /tmp/Secret.dylib\n', b'progress\rdyld[7]: /tmp/Secret.dylib\n'):
        rejects(lambda: check_libraries(root, pins, valid + bad, True), 'malformed dyld trace')
        rejects(lambda: check_libraries(root, pins, valid + f'{prefix}{overlap}\n'.encode() + bad, True),
                fallback + '; incomplete trace: malformed-record' + unavailable)
    rejects(lambda: check_libraries(root, pins, valid + delayed + b'\n\xff', True), 'invalid UTF-8 in dyld trace')

    for error in (OSError, RuntimeError):
        with patch.object(Path, 'resolve', side_effect=error('/private/image')):
            rejects(lambda: parse(entries), 'loader path resolution failed')
            rejects(lambda: check_libraries(root, pins, b'calling init: /private/image', False),
                    'loader path resolution failed')
            rejects(lambda: parse([overlap, *entries]), fallback + '; incomplete trace: path-resolution' + unavailable)

    other = Path('lib/libpng16.dylib')
    rejects(lambda: parse([overlap, *entries, root / other], {**pins, other: pins[extra]}),
            'system fallback (1): system-library:libpng16.16.dylib packaged=libpng16.dylib' + unavailable)
    partial = f'{prefix}{overlap}\n{prefix}{root / extra}\n'.encode() + b'\xff'
    rejects(lambda: check_libraries(root, pins, partial, True),
            'system fallback (1): system-library:libpng16.16.dylib packaged=libpng16.16.dylib; incomplete trace: invalid-utf8' + unavailable)
    rejects(lambda: parse([*entries, '/usr/lib/libtesseract.::warning::']), 'system fallback')
    rejects(lambda: parse([*entries, '/usr/lib/libtesseract.' + 'x' * 100]), 'system fallback')
    many = [f'/usr/lib/libtesseract.{i}' for i in range(6)]
    details = '; '.join(f'usr-lib:libtesseract.{i} packaged=none' for i in range(4))
    rejects(lambda: parse([*entries, *many]), f'system fallback (6): {details}' + unavailable)

    (root / 'lib').mkdir()
    z, xz = Path('lib/libz.1.dylib'), Path('lib/liblzma.5.dylib')
    for lib in [*libs, z, xz]:
        (root / lib).write_bytes(lib.name.encode())
        pins[lib] = digest(lib.name.encode())
    collisions = [*entries, '/usr/lib/libz.1.dylib', root / z, root / xz, '/usr/lib/liblzma.5.dylib']
    reason = ('system fallback (2): usr-lib:liblzma.5.dylib packaged=liblzma.5.dylib; '
              'usr-lib:libz.1.dylib packaged=libz.1.dylib')
    calls = []

    def dylib(cmd, name, number=0, options=None):
        offset = 24 if options is None else 28
        field = 'time stamp 2 Thu Jan  1 00:00:02 1970' if options is None else f'options {options}'
        size = (offset + len(name.encode()) + 1 + 7) & ~7
        return (f'Load command {number}\n          cmd {cmd}\n      cmdsize {size}\n'
                f'         name {name} (offset {offset})\n   {field}\n'
                '      current version 1.0.0\ncompatibility version 1.0.0\n').encode()

    def synthetic(path):
        calls.append(path)
        cmd, name = {
            main: ('LC_LOAD_DYLIB', '/usr/lib/libz.1.dylib'),
            paths[1]: ('LC_LOAD_WEAK_DYLIB', '@rpath/liblzma.5.dylib'),
        }.get(path, ('LC_ID_DYLIB', f'@rpath/{path.name}'))
        return f'{path}:\n'.encode() + dylib(cmd, name)

    edges = '; declared=main->usr-lib:libz.1.dylib,libleptonica.6.dylib->rpath:liblzma.5.dylib'
    partial = '; partial declarations'
    rejects(lambda: parse(collisions, tool=synthetic), reason + edges + partial)
    require(calls == [main, *sorted([*paths, root / z, root / xz])], 'unexpected inspection targets')
    check_providers(root, pins, collisions, synthetic, dylib, reason + edges + partial)
    partial_edges = edges.split(',')[0] + '; incomplete declarations'
    rejects(lambda: parse([*collisions, 'private'], tool=synthetic),
            reason + '; incomplete trace: malformed-record' + edges + '; incomplete declarations')
    imported = synthetic(paths[1])
    identity = dylib('LC_ID_DYLIB', '@rpath/libleptonica.6.dylib', 1)
    rejects(lambda: parse(collisions, tool=lambda p: imported + identity if p == paths[1] else synthetic(p)),
            reason + edges + partial)
    clipped = b'Load command 1\n      cmd LC_CODE_SIGNATURE\n  cmdsize 16\n'
    rejects(lambda: parse(collisions, tool=lambda p: imported + clipped if p == paths[1] else synthetic(p)),
            reason + edges + partial)
    truncated = identity.split(b'         name')[0]
    # The 24-byte UTF-8 name fits in 48 bytes with the header, but its NUL does not.
    narrow = dylib('LC_ID_DYLIB', '@rpath/éé/libz.1.dylib', 1).replace(b'cmdsize 56', b'cmdsize 48')
    for invalid in (truncated, narrow, identity.replace(b'offset 24', b'offset 32')):
        rejects(lambda: parse(collisions, tool=lambda p: imported + invalid if p == paths[1] else synthetic(p)),
                reason + partial_edges)
    sample = synthetic(main)

    def check_main(output, valid):
        evidence = edges + partial if valid else (
            '; declared=libleptonica.6.dylib->rpath:liblzma.5.dylib; incomplete declarations')
        rejects(lambda: parse(collisions, tool=lambda p: output if p == main else synthetic(p)), reason + evidence)

    stamp = b'time stamp 2 Thu Jan  1 00:00:02 1970'
    check_main(sample.replace(stamp, b'time stamp 4294967295 Sun Feb  7 06:28:15 2106'), True)
    for invalid in (b'time stamp 2 Thu', b'time stamp 4294967296 Sun Feb  7 06:28:16 2106',
                    b'time stamp 2 Thu Jan  1 25:00:02 1970', b'options weak'):
        check_main(sample.replace(stamp, invalid), False)

    def with_options(flags):
        return f'{main}:\n'.encode() + dylib('LC_LOAD_DYLIB', '/usr/lib/libz.1.dylib', options=flags)

    for flags in ('', 'weak', 're-export delay-init', 'weak re-export upward delay-init'):
        check_main(with_options(flags), True)
    for flags in ('weak weak', 'upward weak', 'private'):
        check_main(with_options(flags), False)
    check_main(with_options('weak').replace(b'options weak', stamp), False)
    check_main(with_options('weak').replace(b'cmdsize 56', b'cmdsize 48'), False)
    modern_id = f'{root / z}:\n'.encode() + dylib('LC_ID_DYLIB', '@rpath/libz.1.dylib', options='')
    rejects(lambda: parse(collisions, tool=lambda p: modern_id if p == root / z else synthetic(p)),
            reason + edges + partial)
    for version in (b'n/a', b'65535.255.254'):
        check_main(sample.replace(b'1.0.0', version), True)
    for version in (b'65536.0.0', b'1.256.0', b'1.0.256'):
        check_main(sample.replace(b'1.0.0', version), False)
    for bad in (sample.replace(b'current version 1.0.0', b'current version private'),
                sample.replace(b'compatibility version 1.0.0', b'compatibility version 1..0'),
                *(sample.replace(b'cmdsize 48', f'cmdsize {size}'.encode()) for size in (0, 40, 49))):
        check_main(bad, False)

    for stdout, stderr, status in ((sample, b'', 0), (sample, b'private', 0), (sample, b'', 1),
                                   (sample + b' ' * MIB, b'', 0)):
        child = MagicMock()
        child.wait.return_value = status
        with tempfile.TemporaryFile() as child.stdout, tempfile.TemporaryFile() as child.stderr:
            for stream, data in ((child.stdout, stdout), (child.stderr, stderr)):
                stream.write(data)
                stream.seek(0)
            launch = MagicMock()
            launch.return_value.__enter__.return_value = child
            if stderr or status or len(stdout) > MIB:
                rejects(lambda: otool(main, launch))
            else:
                require(otool(main, launch) == sample, 'lost tool output')
            launch.assert_called_once_with(['/usr/bin/otool', '-arch', 'arm64', '-l', main],
                                           env={'LC_ALL': 'C'}, stdin=subprocess.DEVNULL,
                                           stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    for stall in ('read', 'wait'):
        child = MagicMock()
        launch = MagicMock()
        launch.return_value.__enter__.return_value = child
        read_fd, write_fd = os.pipe()
        with os.fdopen(read_fd, 'rb') as child.stdout, os.fdopen(write_fd, 'wb') as writer, \
                tempfile.TemporaryFile() as child.stderr:
            writer.write(sample)
            writer.flush()
            if stall == 'wait':
                writer.close()
                child.wait.side_effect = subprocess.TimeoutExpired('private', 1)
            # Leave three ticks after launch: read the sample, poll again, then wait on EOF.
            tick = 1 / 64
            clock = [0, 2 - 3 * tick, 2 - 2 * tick, 2 - tick]
            with patch.object(time, 'monotonic', side_effect=clock), \
                    patch.object(select, 'select', wraps=select.select) as poll:
                rejects(lambda: parse(collisions, tool=lambda p: otool(p, launch) if p == main else synthetic(p)),
                        reason + '; declared=libleptonica.6.dylib->rpath:liblzma.5.dylib; incomplete declarations')
            require([call.args[-1] for call in poll.call_args_list] == [3 * tick, 2 * tick],
                    'tool read deadline reset')
            child.kill.assert_called_once_with()
            if stall == 'read':
                child.wait.assert_not_called()
            else:
                child.wait.assert_called_once_with(timeout=tick)

    for bad in (b'', b'private\xff', sample[:-12], sample + sample, sample.replace(b'offset 24', b'offset 42'),
                sample.replace(b'LC_LOAD_DYLIB', b'LC_ID_DYLIB'), sample + b' ' * MIB):
        rejects(lambda: parse(collisions, tool=lambda p: bad if p == main else b''), reason + unavailable)

    def failed(path):
        if path == main:
            return sample
        raise subprocess.TimeoutExpired('private', 1, output=b'private')

    rejects(lambda: parse(collisions, tool=failed), reason + partial_edges)
    for name in ('@rpath/Other Library.dylib ', '@rpath/liblzma.5.dylib ', ' liblzma.5.dylib'):
        check_main(sample + dylib('LC_LOAD_DYLIB', name, 1), True)
    padded = dylib('LC_LOAD_DYLIB', '@rpath/abc/libz.1.dylib ', 1)
    check_main(sample + padded.replace(b'cmdsize 56', b'cmdsize 48'), False)
    spaced = f'{main}:\n'.encode() + dylib('LC_LOAD_DYLIB', '@loader_path/Private Directory/' + z.name)
    rejects(lambda: parse(collisions, tool=lambda p: spaced if p == main else synthetic(p)),
            reason + edges.replace('usr-lib:', 'loader-path:') + partial)
    for directory in ('/usr/lib/../hidden/', '/private/hidden/'):
        unknown = f'{main}:\n'.encode() + dylib('LC_LOAD_DYLIB', directory + z.name)
        rejects(lambda: parse(collisions, tool=lambda p: unknown if p == main else synthetic(p)),
                reason + edges.replace('usr-lib:', 'unknown:') + '; incomplete declarations')
    calls.clear()
    require(parse(entries, tool=synthetic) == baseline and not calls, 'inspected without overlap')
    rejects(lambda: parse(collisions[1:], tool=synthetic),
            reason + '; incomplete trace: missing-main; declared=libleptonica.6.dylib->rpath:liblzma.5.dylib'
            '; incomplete declarations')
    require(main not in calls, 'inspected absent main')
    extras = [root / 'lib' / f'libfixture{i:02}.dylib' for i in range(32)]
    for path in extras:
        path.write_bytes(b'inert')
        pins[path.relative_to(root)] = digest(b'inert')
    calls.clear()

    def repeated(path):
        output = synthetic(path)
        if path in extras:
            output += dylib('LC_LOAD_DYLIB', '@rpath/libz.1.dylib', 1)
        return output

    limited = ','.join(f'libfixture{i:02}.dylib->rpath:libz.1.dylib' for i in range(7))
    rejects(lambda: parse([*collisions, *extras], tool=repeated),
            reason + edges.split(',')[0] + ',' + limited + '; incomplete declarations')
    require(len(calls) == 32, 'unbounded inspection')
    calls.clear()
    with patch.object(sys.modules[__name__], 'MEMBER_CAP', 24):
        oversized = b'x' * 25
        (root / libs[1]).write_bytes(oversized)
        rejects(lambda: parse(collisions, {**pins, libs[1]: digest(oversized)}, synthetic), reason + partial_edges)
        require(paths[1] not in calls, 'inspected oversized image')
    calls.clear()
    (root / libs[1]).write_bytes(b'drift')
    rejects(lambda: parse(collisions, tool=synthetic), reason + partial_edges)
    require(paths[1] not in calls, 'inspected changed image')
    alias = root / 'bin/alias'
    alias.symlink_to(main)
    rejects(lambda: parse([main, *entries]))
    for wrong in (alias, root / 'bin/other', f'{root}/bin/../bin/tesseract',
                  f'{root}/bin/./tesseract', f'{root}/bin//tesseract', '/tmp/unknown'):
        rejects(lambda: parse([wrong, *rest]))
        rejects(lambda: parse([wrong, *entries]))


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


def check_providers(root, pins, collisions, tool, dylib, rejection):
    from unittest.mock import patch

    main = root / 'bin/tesseract'
    scratch = root / 'scratch'
    sandbox = ['/usr/bin/sandbox-exec', '-p', '(version 1)(allow default)(deny network*)', root / 'offline']
    version = [main, '--version']
    z = root / 'lib/libz.1.dylib'
    xz = root / 'lib/liblzma.5.dylib'
    libraries = ''.join(f'dyld[7]: {p}\n' for p in collisions).encode()

    def launch(command, *, env, cwd, input, stdout, stderr, timeout):
        commands.append(command)
        assert env == {'GITHUB_ACTIONS': 'true', 'LC_ALL': 'C', 'OMP_THREAD_LIMIT': '1'}
        assert cwd == scratch and input == b'' and timeout == 20
        if len(commands) == 1:
            stderr.write(first)
        else:
            if isinstance(result, Exception):
                raise result
            stderr.write(trace)
            if result == 'changed':
                z.write_bytes(b'changed')
            if result in ('limit', 'oversize'):
                stderr.seek(32 * MIB - int(result == 'limit'))
                stderr.write(b'\n')
        return subprocess.CompletedProcess(command, int(len(commands) > 1 and result == 'failure'))

    def version_run():
        return invoke(root, pins, scratch, ['--version'], b'')

    def rows(*lines):
        return ''.join(f'dyld[8]: {line}\n' for line in lines).encode()

    shared = '    __LINKEDIT (r..) 0x000000009000->0x00000000A000 '
    startup = rows('re-using existing shared cache (/private/cache):',
                   '        0x00001000->0x0000FFFF init=5, max=5 __TEXT',
                   'marking shared cache range 0x1 permissions: 0x000001000 -> 0x000002000')
    lept = root / 'lib/libleptonica.6.dylib'
    source = rows(f'Mapping {lept}', '        __TEXT (r.x) 0x000000006000->0x000000007000')
    foreign = source.replace(str(lept).encode(), b'/unexpected/libleptonica.6.dylib')
    main_text = '        __TEXT (r.x) 0x000000000800->0x000000000C00 '
    blocks = rows(f'Kernel mapped {main}',
                  '    __PAGEZERO (...) 0x000000000000->0x000000000800 ',
                  main_text, '        __DATA (rw.) 0x000000000C00->0x000000001000 ',
                  f'Mapping {z} (slice offset=0x4000)',
                  '        __TEXT (r.x) 0x000000001000->0x000000002000',
                  f'Mapping {xz}', '        __TEXT (r.x) 0x000000002000->0x000000003000',
                  'Using mapping in dyld cache for /usr/lib/libz.1.dylib',
                  '        __TEXT (r.x) 0x000000004000->0x000000005000 ', shared,
                  'Using mapping in dyld cache for /usr/lib/liblzma.5.dylib',
                  '        __TEXT (r.x) 0x000000005000->0x000000006000 ', shared) + source
    binds = rows('<tesseract/bind#0> -> 0x1000 (libz.1.dylib/_private)')
    trace_ok = startup + blocks + binds + rows(
        '<tesseract/bind#1> -> 0x1000', '<tesseract/bind#2> -> missing-weak-bind',
        '<libleptonica.6.dylib/bind#0> -> 0x2010 (liblzma.5.dylib/_private)',
        'fixup: *0x000000000D00 = 0x000000001000 <tesseract/bind#0>')
    surprise = rows('private 0x1000 /private _private')
    orphan = rows('        __DATA (rw.) 0x000000002000->0x000000003000')
    before_xz = rows(f'Mapping {xz}')
    other_z = rows('Mapping /other/libz.1.dylib')
    reused_z = other_z + rows('        __TEXT (r.x) 0x000000001000->0x000000002000')
    empty = rows('  __DATA_CONST (rw.) 0x000000004100->0x000000004100 ')
    packaged = ('libleptonica.6.dylib->liblzma.5.dylib packaged=1 system=0 unknown=0,'
                'main->libz.1.dylib packaged=1 system=0 unknown=0')
    complete = packaged + '; complete bindings'
    incomplete = '; incomplete bindings'

    def check_incomplete(reason, *, inspect=tool, expected=pins, first=libraries, trace=trace_ok, counts=packaged):
        rejects(lambda: check_libraries(root, expected, first, True, tool=inspect, diagnostic=lambda: trace),
                reason + '; providers=' + counts + incomplete)

    check_incomplete(rejection.split('; declared=')[0] + '; declared=unavailable', inspect=lambda p: b'')
    for name in ('@rpath/libz.1.dylib', '/usr/lib/libz.1.dylib'):
        def two_imports(path):
            return tool(path) + (dylib('LC_LOAD_DYLIB', name, 1) if path == main else b'')

        extra = 'main->rpath:libz.1.dylib,' if name.startswith('@') else ''
        check_incomplete(rejection.replace('declared=', 'declared=' + extra), inspect=two_imports)

    alias = z.with_name('libz.1.3.1.dylib')
    alias.write_bytes(z.read_bytes())
    alias_pins = {**pins, alias.relative_to(root): pins[z.relative_to(root)]}
    alias_map = rows(f'Mapping {alias}', '        __TEXT (r.x) 0x000000007000->0x000000008000')
    both = trace_ok.replace(source, source + alias_map)
    for spelling in (b'/lib/', b'/lib/./', b'/lib//'):
        check_incomplete(rejection, expected=alias_pins,
                         trace=both.replace(b'/lib/libz.1.3.1', spelling + b'libz.1.3.1'))
    check_incomplete(rejection, expected=alias_pins,
                     trace=trace_ok + rows('<tesseract/bind#3> -> 0x1000 (libz.1.3.1.dylib/_private)'))
    check_incomplete(rejection, expected=alias_pins, first=libraries + f'dyld[7]: {alias}\n'.encode())
    original, alternate = str(z).encode(), str(alias).encode()
    alias_only = trace_ok.replace(original, alternate).replace(b'0x1000 (libz', b'0x4001 (libz')
    alias_only += rows('<tesseract/bind#3> -> 0x1000 (libz.1.3.1.dylib/_private)')
    check_incomplete(rejection.replace('packaged=libz.1.dylib', 'packaged=' + alias.name),
                     expected=alias_pins, first=libraries.replace(original, alternate), trace=alias_only,
                     counts=packaged.replace('libz.1.dylib packaged=1 system=0', 'libz.1.dylib packaged=0 system=1'))

    with patch.object(subprocess, 'run', side_effect=launch), patch(__name__ + '.otool', tool), \
            patch.object(sys, 'platform', 'darwin'):
        commands = []
        first = ''.join(f'dyld[7]: {p}\n' for p in collisions[:4]).encode()
        version_run()
        require(commands == [sandbox + version], 'unexpected clean diagnostic')
        commands = []
        first = b''.join(f'calling init: {p}\n'.encode() for p in collisions[2:4])
        with patch.object(sys, 'platform', 'linux'):
            version_run()
            require(commands == [[root / 'offline', *version]], 'unexpected Linux diagnostic')
        first = libraries
        commands = []
        rejects(lambda: invoke(root, pins, scratch, ['stdin'], b''), rejection)
        require(commands == [sandbox + [main, 'stdin']], 'unexpected recognition diagnostic')
        for trace, result, summary in (
            (trace_ok, 0, complete),
            (trace_ok.replace(binds, other_z + binds), 0, complete),
            *((trace_ok.replace(binds, unload + reused_z + binds.replace(b'0x1000', b'0x1004')), 0,
               'unavailable: ambiguous mapping') for unload in (b'', rows(f'unmapped {z}'))),
            (trace_ok.replace(binds, other_z + rows('        __TEXT (r.x) 0x000000007000->0x000000008000') + binds),
             0, 'unavailable: ambiguous mapping'),
            *((trace_ok.replace(source, replacement), 0,
               packaged.split(',')[1] + ',' + packaged.split(',')[0].replace(lept.name, 'other:1') + incomplete)
              for replacement in (b'', foreign, rows(f'Mapping {lept}'))),
            *((trace_ok.replace(source, source + repeat), 0, 'ambiguous:' + packaged + incomplete)
              for repeat in (source, foreign)),
            (trace_ok.replace(source, rows('Mapping /unexpected/libleptonica.6.dylib') + source), 0, complete),
            (trace_ok.replace(before_xz, before_xz * 2), 0, complete),
            (trace_ok.replace(rows('        __TEXT (r.x) 0x000000002000->0x000000003000'), b''), 0,
             'unavailable: missing mapping'),
            (trace_ok.replace(b'0x000000000000->0x000000000800', b'0x000000000100->0x000000000900'), 0, complete),
            (trace_ok, LookupError('private'), 'unavailable: internal'),
            (trace_ok + rows("  did not find unhidden 'x" + "', trying self (" * 4096), 0,
             packaged + incomplete + '; unrecognized=1'),
            (trace_ok + rows('  found completely unfamiliar record', "looking for weak-def symbol '"), 0,
             packaged + incomplete + '; unrecognized=2'),
            (trace_ok + rows("looking for weak-def symbol '_x':", "  using '_x' in /private",
                             "  using non-weak '_x' in /private", '  found _x in map, using impl from /private',
                             "  did not find unhidden '_x', trying self (libz.1.dylib)",
                             "  found use of '_x' in cache, need to override: /private"), 0, complete),
            (trace_ok + rows('set vm.footprint_suspend=1', 'looking for weak-def symbol _private',
                             '  using _private from libc++.dylib'), 0, packaged + incomplete + '; unrecognized=3'),
            (trace_ok.replace(b'0x2010', b'0x3000'), 0,
             packaged.replace('packaged=1 system=0 unknown=0', 'packaged=0 system=0 unknown=1', 1) + incomplete),
            (trace_ok.replace(rows(main_text), rows(main_text) + empty), 0, complete),
            (trace_ok.replace(rows(shared), empty + rows(shared), 1), 0, complete),
            (trace_ok.replace(rows(shared), empty * 2 + rows(shared), 1), 0, 'unavailable: repeated mapping'),
            (trace_ok.replace(b'libz.1.dylib/_private', b'libz.1.dylib+0x00000020'), 0, complete),
            (trace_ok + rows('Mapping the shared cache system wide', 'mapped dyld cache file system wide',
                             'mapped cache does not contain dynamic config data',
                             'mapped dyld cache file private to process (/private/cache):',
                             'Setting up kernel page-in linking for subcache 0',
                             '__map_with_linking_np(subcache 0) failed, falling back to linking in-process',
                             "looking for weak-def symbol '_private':", "  using non-weak '_private' in /private"),
             0, complete),
            (b'ordinary stderr\n' * 70000 + trace_ok + binds, 0,
             complete.replace('libz.1.dylib packaged=1', 'libz.1.dylib packaged=2')),
            (trace_ok + rows(f'Setting up kernel page-in linking for {z}',
                             '        __DATA (rw.) 0x000000001000->0x000000002000 (fileOffset=0x1000, size=4KB)',
                             'mprotect 0x000000001000->0x000000002000 to read-only (libz.1.dylib)',
                             '<tesseract/bind#2> -> missing-weak-bind (_private)',
                             'cache singleton fixup: *0x000000001000 = 0x000000002000',
                             'dyld cache function variant patch: *0x1234 = 0x2345'), 0, complete),
            (trace_ok.replace(b'0x1000 ', b'0x4001 '), 0,
             complete.replace('libz.1.dylib packaged=1 system=0', 'libz.1.dylib packaged=0 system=1')),
            (trace_ok.replace(b'0x2010', b'0x9000'), 0,
             packaged.replace('packaged=1 system=0 unknown=0', 'packaged=0 system=0 unknown=1', 1) + incomplete),
            (blocks + binds, 0, packaged.split(',')[1] + incomplete),
            (trace_ok + rows(*(f'<extra{i}/bind#0> -> 0x1000 (libz.1.dylib/_private)' for i in range(7))), 0,
             packaged + ''.join(f',other:{i}->libz.1.dylib packaged=1 system=0 unknown=0'
                                for i in range(1, 7)) + incomplete),
            (trace_ok.replace(b'<libleptonica.6.dylib', b'<libz.1.dylib'), 0,
             'ambiguous:libz.1.dylib->liblzma.5.dylib packaged=1 system=0 unknown=0,' + packaged.split(',')[1] + incomplete),
            (surprise + trace_ok, 0, packaged + incomplete + '; unrecognized=1'),
            (trace_ok + surprise, 0, packaged + incomplete + '; unrecognized=1'),
            (trace_ok.replace(before_xz, surprise + orphan + before_xz), 0,
             packaged + incomplete + '; unrecognized=2'),
            (trace_ok.replace(before_xz, surprise + before_xz), 0, packaged + incomplete + '; unrecognized=1'),
            (trace_ok.replace(b'0x2010', b'private'), 0, packaged.split(',')[1] + incomplete + '; unrecognized=1'),
            (trace_ok.replace(b'000000004000', b'000000001FFF'), 0, 'unavailable: overlapping ranges'),
            (trace_ok.replace(b'(r.x)', b'(bad)'), 0, 'unavailable: missing mapping'),
            (trace_ok.replace(b'Mapping ', b'Kernel mapped '), 0, 'unavailable: invalid mapping'),
            (trace_ok.replace(b'/usr/lib/libz', b'/usr/lib/other/libz'), 0, 'unavailable: missing mapping'),
            (blocks + trace_ok, 0, 'unavailable: repeated mapping'),
            (trace_ok.replace(b'0x000000005000 ', b'0x000000004000 '), 0, 'unavailable: missing mapping'),
            (trace_ok.replace(b'0x000000005000 ', b'0x000000003FFF '), 0, 'unavailable: invalid mapping'),
            *((bad, 0, 'unavailable: framing') for bad in (
                trace_ok[:-1], trace_ok + b'prefix' + binds, trace_ok.replace(b'_private', b'_pri\tvate'),
                trace_ok.replace(b'_private', b'dyld[8]: private'), trace_ok.replace(b'0x2010', b'0x2010\x7f'),
                trace_ok + b'\xff', trace_ok + b'dyld[9]: private\n')),
            *((trace_ok.replace(b'tesseract/bind', source + b'/bind'), 0,
               packaged.replace('main->', 'other:1->') + incomplete) for source in (b'0xdeadbeef', b'Private Name')),
            (trace_ok, 'changed', 'unavailable: image'),
            (trace_ok, 'limit', 'unavailable: limit'),
            (trace_ok, 'oversize', 'unavailable: limit'),
            *((trace_ok, failure, 'unavailable: launch') for failure in
              ('failure', OSError('private'), subprocess.TimeoutExpired('private', 20))),
        ):
            commands = []
            try:
                rejects(version_run, rejection + '; providers=' + summary)
            finally:
                z.write_bytes(z.name.encode())
            require(commands == [sandbox + version, sandbox + ['--bindings', *version]], 'diagnostic command')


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
