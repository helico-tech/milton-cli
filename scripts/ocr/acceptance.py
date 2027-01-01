"""Manual hosted CLI rehearsal; only 'check' is for development hosts."""
import json
import os
from pathlib import Path
import re
import selectors
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
from contextlib import closing, contextmanager

# Also work under python -I; import only from the reviewed checkout.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import probe
from probe import HERE, IMAGES, digest, fixtures, rejects, require

ENGINE = Path('bin/tesseract')
MODEL = Path('model/eng.traineddata')
ADAPTER = 'edebcd091c3ace3a402eea5aa6a6c80cc6b6dd80bc3d3f9ea4785346f343b7c5'
PROFILE = 'p5-stdin-utf8-v1'
SCAN = 'archive/scan.pgm'
OTHER = 'archive/other.bin'
CLI_LIMIT = 64 * 1024


def private_root(root):
    require(root.is_absolute() and root.resolve() == root and root.is_dir()
            and root.stat().st_uid == os.geteuid() and root.stat().st_mode & 0o7777 == 0o700,
            'invalid private root')


def descriptor(root, pins):
    private_root(root)
    for member in (ENGINE, MODEL):
        path = root / member
        require(path.resolve() == path and path.is_file() and path.stat().st_nlink == 1
                and 0 < path.stat().st_size <= 64 * 1024 * 1024
                and digest(path.read_bytes()) == pins[member], 'invalid adapter member')
    require(os.access(root / ENGINE, os.X_OK), 'not executable')
    return dict(root=str(root), engine_sha256=pins[ENGINE], model_sha256=pins[MODEL])


def build(target, config):
    target.mkdir()
    subprocess.run(['cargo', 'build', '--locked', '--offline', '--bin', 'milton',
                    '--target-dir', target], check=True, timeout=240,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                   env=dict(os.environ, MILTON_OCR_DESCRIPTOR=json.dumps(config)))


def launcher(root, platform):
    private_root(root)
    binary = root / 'cli-target/debug/milton'
    wrapper = root / 'offline-cli'
    require(not os.path.lexists(wrapper), 'existing launcher')
    compile_args = ['/usr/bin/cc', '-Wall', '-Werror', '-DMILTON_CLI=' + json.dumps(str(binary)),
                    HERE / 'offline.c', '-o', wrapper]
    require(platform in ('linux', 'darwin'), 'unsupported platform')
    command = [wrapper]
    if platform == 'darwin':
        command = ['/usr/bin/sandbox-exec', '-p', '(version 1)(allow default)(deny network*)', wrapper]
    return compile_args, (command, {'GITHUB_ACTIONS': 'true'})


def hosted():
    stage = 'runner'

    def phase(name):
        nonlocal stage
        stage = name

    try:
        root, triple, label = probe.runner()
        phase('initial-admission')
        private_root(root)
        pins = probe.runtime(root, triple)
        probe.admit(root, pins)
        config = descriptor(root, pins)
        phase('build')
        build(root / 'cli-target', config)
        phase('launcher')
        compile_args, invocation = launcher(root, sys.platform)
        subprocess.run(compile_args, check=True, timeout=20,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        completed = cases(invocation, root, pins, phase)
        phase('final-admission')
        probe.admit(root, pins)
        phase('receipt')
        key, count = receipt(label, completed)
        with open(os.environ['GITHUB_OUTPUT'], 'a') as out:
            print(f'{key}={count}', file=out)
    except Exception:
        sys.exit(f'CLI rehearsal failed: {stage}')


@contextmanager
def absent(path):
    saved = path.rename(path.with_suffix('.held'))
    try:
        yield
    finally:
        saved.replace(path)


def setup(work, binding, image):
    archive = work / 'archive'
    archive.mkdir(parents=True)
    (work / 'milton.toml').write_bytes(b"format_version = 1\n[archive]\nroot = 'archive'\n")
    (work / SCAN).write_bytes(image)
    (work / (SCAN + '.md')).write_bytes(b'witness')
    (work / OTHER).write_bytes(b'unrelated')
    evidence = b'MILTON\0\1'
    for directory, token in [(work, b'W' * 16), (archive, b'A' * 16)]:
        (directory / '.milton-id').write_bytes(token)
        info = directory.stat()
        evidence += struct.pack('<QQ', info.st_dev, info.st_ino) + token
    binding.write_bytes(evidence)


def snapshot(work):
    result = {}
    for path in work.rglob('*'):
        require(not path.is_symlink() and (path.is_dir() or path.is_file()), 'unexpected entry')
        result[path.relative_to(work)] = None if path.is_dir() else path.read_bytes()
    return result


def retained(state, first, second, word):
    uri = (state / 'index/store.sqlite3').as_uri() + '?mode=ro'
    with closing(sqlite3.connect(uri, uri=True)) as db:
        rows = db.execute('SELECT attempt_id, retained_text FROM extraction_attempts ORDER BY sequence').fetchall()
    require(rows[:1] == [(first, None)], 'failed attempt retained text')
    if second is None:
        require(len(rows) == 1, 'unexpected attempt before retry')
    else:
        require(len(rows) == 2 and rows[1][0] == second and isinstance(rows[1][1], str)
                and rows[1][1].replace('\r\n', '\n').strip(' \t\n\f') == word, 'retained text mismatch')


def capture(command, base, env):
    stdout, stderr = bytearray(), bytearray()
    deadline = time.monotonic() + 20
    with selectors.DefaultSelector() as pipes, subprocess.Popen(
            command, cwd=base, env=env, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            pipes.register(child.stdout, selectors.EVENT_READ, stdout)
            pipes.register(child.stderr, selectors.EVENT_READ, stderr)
            while pipes.get_map():
                remaining = deadline - time.monotonic()
                require(remaining > 0, 'CLI timeout')
                for key, _ in pipes.select(remaining):
                    chunk = os.read(key.fd, CLI_LIMIT + 1 - len(key.data))
                    if not chunk:
                        pipes.unregister(key.fd)
                    key.data.extend(chunk)
                    require(len(key.data) <= CLI_LIMIT, 'CLI output too large')
            child.wait(timeout=deadline - time.monotonic())
        finally:
            if child.returncode is None:
                child.kill()
    return subprocess.CompletedProcess(command, child.returncode, stdout, stderr)


def unique_object(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), 'duplicate CLI key')
    return obj


def exercise(invocation, root, pins, base, word, image, phase):
    command, env = invocation
    deadline = time.monotonic() + 90
    work, binding, state = base / 'work', base / 'binding', base / 'state'
    state.mkdir(mode=0o700)
    setup(work, binding, image)
    before = snapshot(work)
    for data in [binding.read_bytes(), *(os.fsencode(p) for p in before), *before.values()]:
        require(not any(token.encode() in (data or b'').upper() for token in IMAGES), 'token leaked')

    def cli(*args, failure=False):
        require(time.monotonic() < deadline, 'pixel case timeout')
        run = capture([*command, *args, '--binding', binding, '--json'], base, env)
        require(run.returncode == int(failure) and not (run.stdout if failure else run.stderr),
                f'unexpected CLI result: {args[1] if args[0] == "index" else args[0]}')
        result = json.loads((run.stderr if failure else run.stdout).decode(), object_pairs_hook=unique_object)
        if failure:
            require(run.stderr == json.dumps(result, separators=(',', ':')).encode() + b'\n',
                    'unexpected failure diagnostics')
        return result

    def index(action, *args, **kwargs):
        return cli('index', action, work, '--state', state, *args, **kwargs)

    original = work / SCAN
    with original.open('rb') as held:
        baseline = cli('baseline', work)
        saved = base / 'baseline.json'
        saved.write_text(json.dumps(baseline))
        index('init')
        witness = (state / 'witness').read_bytes()
        index('refresh')
        view = index('inspect')
        generation = view['generation']
        occurrence, = [item['occurrence_id'] for item in view['occurrences'] if item['path'] == SCAN]
        sha = IMAGES[word]
        selection = ('--generation', generation, '--occurrence', occurrence, '--input-sha256', sha)
        common = dict(generation=generation, occurrence_id=occurrence, input_sha256=sha, profile=PROFILE,
                      expected_adapter=ADAPTER, observed_adapter=ADAPTER, expected_engine=pins[ENGINE],
                      observed_engine=pins[ENGINE], expected_model=pins[MODEL])
        hit = dict(path=SCAN, sidecar=SCAN + '.md', occurrence_id=occurrence, path_match=False)
        history = []
        second = None

        def checkpoint(active=False, refreshed=False):
            if history:
                retained(state, first, second, word)
            view = index('inspect')
            require([(item['path'], item['sidecar']) for item in view['occurrences']]
                    == [(OTHER, None), (SCAN, SCAN + '.md')], 'index locations changed')
            if refreshed:
                require(view['generation'] != generation, 'refresh failed')
            require((state / 'witness').read_bytes() == witness, 'store witness changed')
            require(index('attempts') == history, 'history changed')
            require(index('search', 'witness') == {'hits': [dict(hit, sidecar_match=True)]}, 'witness')
            for query in IMAGES:
                hits = []
                if active and query == word:
                    source = dict(attempt_id=second, generation=generation, profile=PROFILE,
                                  adapter_sha256=ADAPTER, engine_sha256=pins[ENGINE], model_sha256=pins[MODEL])
                    hits.append(dict(hit, sidecar_match=False, extraction_match=source))
                require(index('search', query) == {'hits': hits},
                        'extraction hit after refresh' if refreshed else 'search mismatch')
            require(cli('baseline', work) == baseline and cli('doctor', work, '--baseline', saved)
                    == {'findings': []}, 'baseline drift')
            require(snapshot(work) == before and os.path.samestat(os.fstat(held.fileno()), original.stat()),
                    'original replaced or workspace changed')

        phase('initial-observation')
        checkpoint()
        phase('missing-model')
        with absent(root / MODEL):
            result = index('extract', *selection, failure=True)
            first = result['attempt']['attempt_id']
            failure = dict(common, attempt_id=first, prior_id=None, status='failed', failure='unavailable',
                           observed_model=None, delivered_sha256=None)
            require(re.fullmatch('[0-9a-f]{32}', first) and result == {
                'error': {'code': 'extraction_failed', 'message': 'Extraction failed.'},
                'attempt': failure}, 'failure not sanitized')
            history.append(failure)
            checkpoint()
        descriptor(root, pins)
        phase('implicit-retry')
        require(index('extract', *selection, failure=True) == {'error': {
            'code': 'extraction_conflict', 'message': 'index operation failed: extraction_conflict'}},
            'implicit retry')
        phase('explicit-retry')
        result = index('extract', *selection, '--prior-id', first)
        second = result['attempt_id']
        success = dict(common, attempt_id=second, prior_id=first, status='succeeded',
                       observed_model=pins[MODEL], delivered_sha256=sha)
        require(second != first and re.fullmatch('[0-9a-f]{32}', second) and result == success,
                'retry evidence mismatch')
        history.append(success)
        checkpoint(active=True)
        phase('clear-extraction-terms')
        with absent(root / ENGINE):
            # Remove only derived terms in this disposable store, never the retained text.
            uri = (state / 'index/store.sqlite3').as_uri() + '?mode=rw'
            with closing(sqlite3.connect(uri, uri=True)) as db:
                db.execute('DELETE FROM extraction_terms')
                db.commit()
            checkpoint()
            phase('rebuild')
            require(index('rebuild') == {'schema_version': 7}, 'rebuild failed')
            checkpoint(active=True)
            phase('refresh')
            index('refresh')
            checkpoint(refreshed=True)
        phase('restore-engine')
        descriptor(root, pins)
    return sha


def cases(invocation, root, pins, phase=lambda _: None):
    completed = []
    phase('fixtures')
    for word, image in fixtures():
        phase('case-setup')
        with tempfile.TemporaryDirectory(dir=root.parent) as directory:
            completed.append(exercise(invocation, root, pins, Path(directory), word, image, phase))
    return completed


def receipt(label, completed):
    require(label in ('intel', 'arm', 'apple'), 'unknown target')
    require(completed == [IMAGES['PAPER'], IMAGES['WATER']], 'incomplete pixel cases')
    return 'cli_' + label, str(len(completed))


def check(base):
    from unittest.mock import patch

    root = base / 'double'
    root.mkdir(mode=0o700)
    # Inspect construction only. No runner environment, launcher build or execution.
    wrapper = root / 'offline-cli'
    for platform, prefix in [('linux', []), ('darwin', ['/usr/bin/sandbox-exec', '-p',
                                                       '(version 1)(allow default)(deny network*)'])]:
        compile_args, invocation = launcher(root, platform)
        require(compile_args == ['/usr/bin/cc', '-Wall', '-Werror', f'-DMILTON_CLI="{root}/cli-target/debug/milton"',
                                 HERE / 'offline.c', '-o', wrapper], 'unexpected CLI build')
        require(invocation == ([*prefix, wrapper], {'GITHUB_ACTIONS': 'true'}), 'unexpected invocation')
    rejects(lambda: launcher(root, 'unknown'))
    wrapper.symlink_to(root / 'missing')
    rejects(lambda: launcher(root, 'linux'), 'existing launcher')
    wrapper.unlink()
    alias = base / 'alias'
    alias.symlink_to(root)
    for invalid in (alias, Path('double'), base / 'missing'):
        rejects(lambda: launcher(invalid, 'linux'), 'invalid private root')
    root.chmod(0o755)
    rejects(lambda: launcher(root, 'linux'), 'invalid private root')
    root.chmod(0o700)
    (root / ENGINE).parent.mkdir()
    (root / MODEL).parent.mkdir()
    (root / MODEL).write_bytes(b'generated model')
    # Match the entire input, not a path, argument or invocation count.
    for i, (_, image) in enumerate(fixtures()):
        (base / str(i)).write_bytes(image)
    source = base / 'double.rs'
    source.write_text('''use std::io::Read;
fn main() {
    let mut image = Vec::new();
    std::io::stdin().read_to_end(&mut image).unwrap();
    if image == include_bytes!("0") {
        let model_dir = std::path::PathBuf::from(std::env::args_os().nth(4).unwrap());
        if model_dir.join("wrong-text").exists() { println!("PAPER!"); }
        else { print!("PAPER\\r\\n\\x0c"); }
    }
    else if image == include_bytes!("1") { println!("WATER"); }
    else { std::process::exit(1); }
    eprintln!("generated engine diagnostic");
}''')
    subprocess.run(['rustc', source, '-o', root / ENGINE], check=True)
    pins = {path: digest((root / path).read_bytes()) for path in (ENGINE, MODEL)}
    for path in pins:
        with absent(root / path):
            rejects(lambda: descriptor(root, pins), 'invalid adapter member')
            (root / path).write_bytes(b'wrong')
            rejects(lambda: descriptor(root, pins), 'invalid adapter member')
            with (root / path).open('wb') as file:
                file.truncate(64 * 1024 * 1024 + 1)
            rejects(lambda: descriptor(root, pins), 'invalid adapter member')
    for payload in ('{"files":[],"files":[]}', '{"files":[{"path":"a","path":"b"}]}'):
        command = [sys.executable, '-IBc', f'print({payload!r})']
        rejects(lambda: cases((command, {}), root, pins), 'duplicate CLI key')
    for stream in ('stdout', 'stderr'):
        command = [sys.executable, '-IBc', f"import sys; sys.{stream}.write('{{}}' + ' ' * 65535)"]
        rejects(lambda: cases((command, {}), root, pins), 'CLI output too large')
    binary = root / 'cli-target/debug/milton'
    # Emulate only the file limit and empty environment; do not build or run the launcher.
    capped = [sys.executable, '-IBc', '''import os, resource, sys
resource.setrlimit(resource.RLIMIT_FSIZE, (1048576, 1048576))
os.execve(sys.argv[1], sys.argv[1:], {})
''', binary]
    output = base / 'mock-output'
    with (patch.object(probe, 'runner', return_value=(root, 'double', 'intel')),
          patch.object(probe, 'runtime', return_value=pins),
          patch.object(probe, 'admit') as admission,
          patch(__name__ + '.launcher', return_value=(['/usr/bin/true'], (capped, {}))),
          patch.dict(os.environ, GITHUB_OUTPUT=str(output))):
        hosted()
        require(admission.call_count == 2 and output.read_text() == 'cli_intel=2\n', 'unexpected mock output')
        output.unlink()
        admission.side_effect = [None, ValueError('private exception')]
        with patch(__name__ + '.build'):  # Reuse the mock's existing qualification binary.
            try:
                hosted()
            except SystemExit as error:
                require(error.code == 'CLI rehearsal failed: final-admission' and not output.exists(),
                        'unsafe rejection')
            else:
                raise ValueError('final admission failure accepted')
    real_capture = capture

    def bad_case(fault):
        stage = 'case-setup'
        bad_store = False
        prior_hit = None

        def phase(name):
            nonlocal stage
            stage = name

        def run(command, cwd, env):
            nonlocal bad_store, prior_hit
            # The next CLI would reject the invalid store for a different reason.
            if bad_store:
                raise RuntimeError('negative control accepted: failed attempt retained text')
            action = command[2] if command[1] == 'index' else None
            event = (fault, stage, action)
            if event == ('implicit-retry', 'implicit-retry', 'extract'):
                return subprocess.CompletedProcess(command, 0, b'{}\n', b'')
            if event == ('wrong-text', 'explicit-retry', 'extract'):
                marker = (root / MODEL).with_name('wrong-text')
                marker.touch()
                try:
                    return real_capture(command, cwd, env)
                finally:
                    marker.unlink()
            if event == ('noop-rebuild', 'rebuild', 'rebuild'):
                command = [*command[:2], 'status', *command[3:]]
            result = real_capture(command, cwd, env)
            if event == ('replace-original', 'case-setup', 'refresh'):
                original = cwd / 'work' / SCAN
                copy = cwd / 'replacement'
                copy.write_bytes(original.read_bytes())
                copy.replace(original)
            if event == ('failed-text', 'missing-model', 'extract'):
                uri = (cwd / 'state/index/store.sqlite3').as_uri() + '?mode=rw'
                with closing(sqlite3.connect(uri, uri=True, isolation_level=None)) as db:
                    db.execute('PRAGMA ignore_check_constraints=ON')
                    db.execute("UPDATE extraction_attempts SET retained_text='leaked' WHERE status='failed'")
                bad_store = True
            if event == ('missing-location', 'explicit-retry', 'inspect'):
                view = json.loads(result.stdout)
                view['occurrences'] = [item for item in view['occurrences'] if item['path'] != OTHER]
                result.stdout = json.dumps(view).encode()
            if fault == 'stale-hit' and action == 'search' and 'PAPER' in command:
                if stage == 'rebuild':
                    prior_hit = result
                elif stage == 'refresh':
                    return prior_hit
            return result

        with (tempfile.TemporaryDirectory(dir=root.parent) as directory,
              patch(__name__ + '.capture', run)):
            exercise(([binary], {}), root, pins, Path(directory), *next(fixtures()), phase)

    for fault, reason in (
        ('wrong-text', 'retained text mismatch'),
        ('failed-text', 'failed attempt retained text'),
        ('replace-original', 'original replaced or workspace changed'),
        ('missing-location', 'index locations changed'),
        ('implicit-retry', 'unexpected CLI result: extract'),
        ('stale-hit', 'extraction hit after refresh'),
        ('noop-rebuild', 'search mismatch'),
    ):
        rejects(lambda: bad_case(fault), reason)
    # Reject duplicate or partial cases, and run the actual workflow comparison.
    rejects(lambda: receipt('intel', [IMAGES['PAPER']]))
    rejects(lambda: receipt('intel', [IMAGES['PAPER']] * 2))
    workflow = HERE.parents[1] / '.github/workflows/ocr.yml'
    gate, = [line.strip() for line in workflow.read_text().splitlines()
             if line.strip().startswith('test "$RESULT:')]
    full = dict(RESULT='success', INTEL='4', ARM='4', APPLE='4', CLI_INTEL='2', CLI_ARM='2', CLI_APPLE='2')
    for overrides in ({}, {'RESULT': 'skipped'}, {'APPLE': ''}, {'CLI_INTEL': ''}, {'CLI_ARM': '1'}):
        result = subprocess.run(['/bin/sh', '-c', gate], env=full | overrides, capture_output=True)
        expected = (1, b'CLI rehearsal failed: matrix\n') if overrides else (0, b'')
        require((result.returncode, result.stderr) == expected and not result.stdout,
                'incorrect workflow comparison')
    print('Generated double: both CLI cases passed; no hosted receipt or recognition claim.')


if __name__ == '__main__':
    if sys.argv[1:] == ['hosted']:
        hosted()
    elif sys.argv[1:] == ['check']:
        with tempfile.TemporaryDirectory() as temp:
            check(Path(temp).resolve())
    else:
        sys.exit('usage: python3 -IB scripts/ocr/acceptance.py {check|hosted}')
