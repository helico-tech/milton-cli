"""Disposable synthetic restore rehearsal for Milton (see restore.md)."""

import json
import os
import shlex
import sqlite3
import struct
import subprocess
import sys
from contextlib import closing
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

MILTON = Path(__file__).resolve().parents[2] / 'target/debug/milton'
BACKUP_LIMIT = 1024 * 1024
EVIDENCE_LIMIT = 16384
STORE = 'state/index/store.sqlite3'
# Pinned from independent, CLI-verified fresh stores, never from a backup (see restore.md).
SCHEMA_15_SHA256 = 'fdfc929899a50b4fe2d92cd1ee973460cbacacc30188452e07e750f5392acc55'
ARCHIVE = 'workspace/archive'
SCAN_TEXT = 'Synthetic recognized words'
SCAN = b'\x89PNG\r\n\x1a\n' + SCAN_TEXT.encode()
FIXTURE = {
    'workspace/milton.toml': b'format_version = 1\n[archive]\nroot = "archive"\n',
    f'{ARCHIVE}/copy.png': SCAN,
    f'{ARCHIVE}/scan.png': SCAN,
    f'{ARCHIVE}/scan.png.md': b'Synthetic notes\n',
    f'{ARCHIVE}/text.txt': b'Synthetic transcript\n',
}
ADDED = f'{ARCHIVE}/text.txt.md'
SECOND_NOTE = b'Synthetic second generation\n'
FILES = {*FIXTURE, ADDED, 'workspace/.milton-id', f'{ARCHIVE}/.milton-id',
         'binding', 'state/witness', STORE}
DIRECTORIES = ('workspace', ARCHIVE, 'state', 'state/index')


def require(ok, message):
    if not ok:
        raise ValueError(message)


def milton(root, group, action, *args, relocated=False, env=None):
    command = [MILTON, group, action, root / 'workspace', '--binding', root / 'binding', '--json']
    if group == 'index':
        command.extend(['--state', root / 'state'])
    result = subprocess.run([*command, *args], capture_output=True, env=env)
    if relocated:
        require(result.returncode > 0 and not result.stdout and
                json.loads(result.stderr)['error']['code'] == 'unverified_workspace',
                'expected rejection of relocated workspace')
    else:
        result.check_returncode()
        return json.loads(result.stdout)


def populate(root):
    for directory in DIRECTORIES[:-1]:
        (root / directory).mkdir(mode=0o700)
    for name, data in FIXTURE.items():
        (root / name).write_bytes(data)
    binding = b'MILTON\x00\x01'
    for directory in ('workspace', ARCHIVE):
        info = (root / directory).stat()
        token = os.urandom(16)
        (root / directory / '.milton-id').write_bytes(token)
        binding += struct.pack('<QQ', info.st_dev, info.st_ino) + token
    (root / 'binding').write_bytes(binding)
    milton(root, 'storage', 'verify')
    milton(root, 'index', 'init')
    history = []
    for generation in range(2):
        if generation:
            (root / ADDED).write_bytes(SECOND_NOTE)
        milton(root, 'index', 'refresh')
        view = milton(root, 'index', 'inspect')
        a, b, c = [row['occurrence_id'] for row in view['occurrences']]
        history.append(milton(root, 'index', 'assert-document', '--generation', view['generation'],
                              '--representation', f'{a},{b}', '--representation', c))
    final = milton(root, 'index', 'inspect')
    require(history == final['assertions'] and history[0]['generation'] != final['generation']
            and history[1]['generation'] == final['generation'], 'missing generation history')
    for doc in history:
        require([len(rep['files']) for rep in doc['representations']] == [2, 1],
                'missing representations')
    with TemporaryDirectory() as tmp:
        fixture = MILTON.parents[2] / 'tests/fixtures/document-tools.py'
        tool = Path(tmp) / 'tesseract'
        tool.write_text('#!/bin/sh\nexec ' + shlex.join([sys.executable, '-IB', str(fixture),
                                                       tmp, tool.name]) + ' "$@"\n')
        tool.chmod(0o700)
        report = milton(root, 'index', 'read', env={**os.environ, 'PATH': tmp})
        require(report['read'] == 1 and not report['failed'], 'synthetic read failed')
    require(milton(root, 'index', 'text', 'scan.png')['text'] == SCAN_TEXT, 'wrong read text')
    milton(root, 'index', 'status')
    return final


def snapshot(root):
    # Check every directory before descending; no journals, links or extra entries.
    for directory in ('', *DIRECTORIES):
        parent = root / directory
        expected = {p.name for p in map(Path, (*DIRECTORIES, *FILES)) if p.parent == Path(directory)}
        entries = list(parent.iterdir())
        require({p.name for p in entries} == expected, 'unexpected file set')
        for path in entries:
            require(not path.is_symlink(), 'unexpected symlink')
            if path.relative_to(root).as_posix() in DIRECTORIES:
                require(path.is_dir(), 'expected directory')
            else:
                require(path.is_file() and path.stat().st_nlink == 1, 'expected single-link file')
    return {name: (root / name).read_bytes() for name in sorted(FILES)}


def stamps(root):
    # Detect rewrites with identical bytes too; reading may legitimately update atime.
    result = {}
    for name in ('', *DIRECTORIES, *FILES):
        info = (root / name).lstat()
        result[name] = (info.st_ino, info.st_mode, info.st_ctime_ns, info.st_mtime_ns)
    return result


def digests(files):
    return {name: sha256(data).hexdigest() for name, data in files.items()}


def encode(files):
    return json.dumps({name: data.hex() for name, data in files.items()}, sort_keys=True).encode()


def check_store(root, files, view):
    # An immutable connection can report DELETE even for a checkpointed WAL store.
    require(files[STORE][18:20] == b'\x01\x01', 'journal header mismatch')
    # Compare complete tables, not only rows reachable through successful joins.
    documents, representations, observed = [], [], []
    for doc in view['assertions']:
        generation = doc['generation']
        documents.append((doc['document_id'], generation, doc['origin']))
        for form in doc['representations']:
            rid = form['representation_id']
            representations.append((rid, doc['document_id'], generation))
            for file in form['files']:
                observed.append((file['file_id'], rid, generation, file['occurrence_id'],
                                 file['path'], file['sidecar']))
    occurrences = [(row['occurrence_id'], row['path']) for row in view['occurrences']]
    current = [(row['occurrence_id'], row['sidecar'], row['file_id']) for row in view['occurrences']]
    owner = sha256(files['binding'] + files['state/witness']).digest()
    uri = (root / STORE).as_uri() + '?mode=ro&immutable=1'
    with closing(sqlite3.connect(uri, uri=True)) as db:
        db.execute('PRAGMA trusted_schema=OFF')

        def check(name, query, expected, params=()):
            require(db.execute(query, params).fetchall() == expected, f'{name} mismatch')

        check('journal', 'PRAGMA journal_mode', [('delete',)])
        check('schema', 'PRAGMA user_version', [(15,)])
        objects = db.execute('SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY name').fetchall()
        require(sha256(json.dumps(objects, separators=(',', ':')).encode()).hexdigest()
                == SCHEMA_15_SHA256, 'schema objects mismatch')
        check('filing plans', 'SELECT * FROM filing_plans', [])
        check('filing approvals', 'SELECT * FROM filing_approvals', [])
        check('filing operations', 'SELECT * FROM filing_operations', [])
        check('mail imports', 'SELECT * FROM mail_imports', [])
        check('work versions', 'SELECT * FROM work_versions', [])
        check('work evidence', 'SELECT * FROM work_evidence', [])
        check('reply drafts', 'SELECT * FROM reply_drafts', [])
        check('reply approvals', 'SELECT * FROM reply_approvals', [])
        check('reply sent evidence', 'SELECT * FROM reply_sent', [])
        scan_hash = sha256(SCAN).digest()
        check('document content', '''SELECT id,size,sha256,body,failure,pages,failed_pages,languages,
              recorded_at LIKE '%Z' FROM document_content''',
              [(1, len(SCAN), scan_hash, SCAN_TEXT, None, '[1]', '[]', 'eng', 1)])
        check('document term rows', 'SELECT rowid FROM document_terms', [(1,)])
        check('document term match', 'SELECT rowid FROM document_terms WHERE document_terms MATCH ?',
              [(1,)], (f'"{SCAN_TEXT}"',))
        check('document paths', '''SELECT path, size, length(stamp), sha256, too_large
              FROM document_paths JOIN occurrences USING(row_id) ORDER BY path''',
              [(path, len(files['workspace/' + path]), 24,
                scan_hash if path.endswith('.png') else None, 0) for _, path in occurrences])
        check('pending intent', 'SELECT * FROM pending_append', [])
        check('integrity', 'PRAGMA integrity_check', [('ok',)])
        check('foreign keys', 'PRAGMA foreign_key_check', [])
        check('ownership', 'SELECT id,digest FROM ownership', [(1, owner)])
        check('publication', 'SELECT id,generation,published FROM publication',
              [(1, view['generation'], 1)])
        check('occurrences', 'SELECT occurrence_id,path FROM occurrences ORDER BY path', occurrences)
        check('documents', 'SELECT document_id,generation,origin FROM documents ORDER BY rowid', documents)
        check('representations', '''SELECT representation_id,document_id,generation
              FROM representations ORDER BY rowid''', representations)
        check('observed_files', '''SELECT file_id,representation_id,generation,occurrence_id,path,sidecar
              FROM observed_files JOIN occurrences USING(occurrence_id)
              ORDER BY representation_id,path''', sorted(observed, key=lambda row: (row[1], row[4])))
        check('snapshot', '''SELECT occurrence_id,s.sidecar,file_id FROM snapshot s
              JOIN occurrences USING(row_id) CROSS JOIN publication
              LEFT JOIN observed_files USING(occurrence_id,generation) ORDER BY path''', current)


def source():
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        view = populate(root)
        files = snapshot(root)
        check_store(root, files, view)
        evidence = json.dumps({'sha256': digests(files), 'inspection': view}).encode()
        captured = snapshot(root)
        require(captured == files, 'source changed during capture')
        payload = encode(captured)
        require(len(payload) <= BACKUP_LIMIT and len(evidence) <= EVIDENCE_LIMIT, 'oversize capture')
    require(not root.exists(), 'source still available')
    return payload, evidence


def verify(payload, evidence):
    require(len(payload) <= BACKUP_LIMIT and len(evidence) <= EVIDENCE_LIMIT, 'oversize input')
    trusted = json.loads(evidence)
    require(json.dumps(trusted).encode() == evidence, 'noncanonical evidence')
    try:
        encoded = json.loads(payload)
    except ValueError as error:
        raise ValueError('malformed backup') from error
    require(set(encoded) == FILES, 'wrong backup file set')
    files = {name: bytes.fromhex(encoded[name]) for name in FILES}
    require(encode(files) == payload and digests(files) == trusted['sha256'], 'backup mismatch')
    require(all(files[key] == data for key, data in FIXTURE.items()) and
            files[ADDED] == SECOND_NOTE, 'not the synthetic fixture')
    binding = files['binding']
    require(len(binding) == 72 and binding[:8] == b'MILTON\x00\x01' and
            binding[24:40] == files['workspace/.milton-id'] and
            binding[56:] == files[f'{ARCHIVE}/.milton-id'] and
            len(files['state/witness']) == 32, 'invalid synthetic identity')
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve() / 'restore'
        root.mkdir(mode=0o700)
        workspace = root / 'workspace'
        workspace.mkdir(mode=0o700)
        # A local filesystem may immediately recycle the departed workspace inode.
        info = workspace.stat()
        if (info.st_dev, info.st_ino) == struct.unpack_from('<QQ', binding, 8):
            workspace.rename(root.parent / 'reserved')
            workspace.mkdir(mode=0o700)
        for directory in DIRECTORIES[1:]:
            (root / directory).mkdir(mode=0o700)
        for name, data in files.items():
            with (root / name).open('xb') as out:
                out.write(data)
        require(snapshot(root) == files, 'restore mismatch')
        before = stamps(root)
        check_store(root, files, trusted['inspection'])
        for group, action in [('storage', 'verify'), ('index', 'status')]:
            milton(root, group, action, relocated=True)
            require(snapshot(root) == files and stamps(root) == before, 'verification changed restore')


def reject(payload, evidence, reason):
    try:
        verify(payload, evidence)
    except ValueError as error:
        if str(error) == reason:
            return
        raise
    raise RuntimeError(f'negative control accepted: {reason}')


def rehearsal():
    payload, evidence = source()
    reject(payload, evidence + b' ', 'noncanonical evidence')
    reject(payload[:-1], evidence, 'malformed backup')
    reject(payload + bytes(BACKUP_LIMIT), evidence, 'oversize input')
    files = {name: bytes.fromhex(value) for name, value in json.loads(payload).items()}
    reject(encode({name: data for name, data in files.items() if name != 'state/witness'}),
           evidence, 'wrong backup file set')
    for extra in ('../escape', STORE + '-journal'):
        reject(encode({**files, extra: b''}), evidence, 'wrong backup file set')
    other, _ = source()
    mixed = bytes.fromhex(json.loads(other)['binding'])
    for name, changed in [('binding', mixed), (ADDED, b'edited'), (STORE, files[STORE][:4096])]:
        reject(encode({**files, name: changed}), evidence, 'backup mismatch')

    # Alter historical pairings in a throwaway copy, leaving a valid database.
    with TemporaryDirectory() as tmp:
        copy = Path(tmp) / 'copy.sqlite3'
        copy.write_bytes(files[STORE])
        with closing(sqlite3.connect(copy)) as db:
            with db:
                edit = db.execute('''UPDATE observed_files SET sidecar='wrong'
                    WHERE generation != (SELECT generation FROM publication) AND sidecar IS NULL''')
                require(edit.rowcount == 2, 'missing historical control')
        reject(encode({**files, STORE: copy.read_bytes()}), evidence, 'backup mismatch')

    # These valid SQLite stores still claim version 15. Match each test digest so
    # the structural check, not the byte comparison, must reject the change.
    for change in ('DROP TABLE filing_approvals',
                   'DROP INDEX filing_one_pending', 'DROP INDEX mail_one_pending', 'DROP TABLE work_versions',
                   'DROP TABLE work_evidence', 'DROP TABLE reply_drafts',
                   'DROP TABLE reply_approvals', 'DROP TABLE reply_sent',
                   'DROP TABLE document_terms', 'DROP TABLE document_paths', 'DROP TABLE document_content',
                   'ALTER TABLE document_content DROP COLUMN failed_pages',
                   'ALTER TABLE document_content ADD COLUMN unexpected TEXT'):
        with TemporaryDirectory() as tmp:
            copy = Path(tmp) / 'changed.sqlite3'
            copy.write_bytes(files[STORE])
            with closing(sqlite3.connect(copy)) as db:
                db.execute(change)
                require(db.execute('PRAGMA user_version').fetchone() == (15,), 'wrong control version')
                require(db.execute('PRAGMA integrity_check').fetchall() == [('ok',)], 'invalid control')
            changed = copy.read_bytes()
            test_evidence = json.loads(evidence)
            test_evidence['sha256'][STORE] = sha256(changed).hexdigest()
            reject(encode({**files, STORE: changed}), json.dumps(test_evidence).encode(),
                   'schema objects mismatch')

    # Match the test digest so only the WAL header distinguishes this closed copy.
    with TemporaryDirectory() as tmp:
        copy = Path(tmp) / 'wal.sqlite3'
        copy.write_bytes(files[STORE])
        with closing(sqlite3.connect(copy)) as db:
            require(db.execute('PRAGMA journal_mode=WAL').fetchone() == ('wal',), 'WAL unavailable')
        wal = copy.read_bytes()
        require(list(Path(tmp).iterdir()) == [copy] and wal[18:20] == b'\x02\x02',
                'expected closed WAL store without side files')
        test_evidence = json.loads(evidence)
        test_evidence['sha256'][STORE] = sha256(wal).hexdigest()
        reject(encode({**files, STORE: wal}), json.dumps(test_evidence).encode(), 'journal header mismatch')

    stale = json.loads(evidence)
    stale['inspection']['assertions'][0]['representations'][1]['files'][0]['sidecar'] = 'wrong'
    reject(payload, json.dumps(stale).encode(), 'observed_files mismatch')
    verify(payload, evidence)
    print('Local synthetic restore verified; relocation rejected.')


if __name__ == '__main__':
    os.umask(0o077)
    if sys.argv[1:] == ['source']:
        backup, expected = source()
        with os.fdopen(3, 'wb') as stream:
            stream.write(expected)
        sys.stdout.buffer.write(backup)
    elif sys.argv[1:] == ['verify']:
        with os.fdopen(3, 'rb') as stream:
            expected = stream.read(EVIDENCE_LIMIT + 1)
        verify(sys.stdin.buffer.read(BACKUP_LIMIT + 1), expected)
        print('Synthetic restore verified; relocation rejected.')
    elif sys.argv[1:] == ['rehearse']:
        rehearsal()
    else:
        sys.exit('usage: restore.py source | verify | rehearse')
