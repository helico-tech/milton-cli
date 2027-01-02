CREATE TABLE ownership (id INTEGER PRIMARY KEY CHECK(id=1), digest BLOB NOT NULL) STRICT;

CREATE TABLE occurrences (
    row_id INTEGER PRIMARY KEY,
    occurrence_id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    path TEXT NOT NULL UNIQUE
) STRICT;
CREATE TABLE snapshot (
    row_id INTEGER PRIMARY KEY REFERENCES occurrences,
    sidecar TEXT,
    body TEXT NOT NULL
) STRICT;
CREATE VIRTUAL TABLE terms USING fts5(path, body, content='', contentless_delete=1);

CREATE TABLE publication (
    id INTEGER PRIMARY KEY CHECK(id=1),
    generation TEXT NOT NULL DEFAULT (lower(hex(randomblob(16))))
        CHECK(length(generation)=32 AND generation NOT GLOB '*[^0-9a-f]*'),
    published INTEGER NOT NULL DEFAULT 1 CHECK(published IN (0,1))
) STRICT;
CREATE TABLE documents (
    document_id TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
    generation TEXT NOT NULL,
    origin TEXT NOT NULL CHECK(origin='caller_assertion'),
    UNIQUE(document_id, generation)
) STRICT;
CREATE TABLE representations (
    representation_id TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
    document_id TEXT NOT NULL,
    generation TEXT NOT NULL,
    FOREIGN KEY(document_id, generation) REFERENCES documents(document_id, generation),
    UNIQUE(representation_id, generation)
) STRICT;
CREATE TABLE observed_files (
    file_id TEXT PRIMARY KEY DEFAULT (lower(hex(randomblob(16)))),
    representation_id TEXT NOT NULL,
    generation TEXT NOT NULL,
    occurrence_id TEXT NOT NULL REFERENCES occurrences(occurrence_id),
    sidecar TEXT,
    FOREIGN KEY(representation_id, generation) REFERENCES representations(representation_id, generation),
    UNIQUE(generation, occurrence_id)
) STRICT;
CREATE INDEX forms_by_document ON representations(document_id);
CREATE INDEX files_by_form ON observed_files(representation_id);

CREATE TABLE pending_append (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    changeset_id TEXT NOT NULL DEFAULT (lower(hex(randomblob(16))))
        CHECK(length(changeset_id)=32 AND changeset_id NOT GLOB '*[^0-9a-f]*'),
    origin TEXT NOT NULL CHECK(origin='caller_request'),
    binding_sha256 TEXT NOT NULL,
    archive_root TEXT NOT NULL,
    original TEXT NOT NULL,
    original_sha256 TEXT NOT NULL,
    sidecar TEXT NOT NULL CHECK(sidecar=original || '.md'),
    expected_sha256 TEXT NOT NULL,
    proposed_sha256 TEXT NOT NULL,
    prior BLOB NOT NULL,
    suffix BLOB NOT NULL CHECK(length(suffix) BETWEEN 1 AND 4096),
    CHECK(length(prior)+length(suffix)<=1048576)
) STRICT;

CREATE TABLE filing_plans (
    sequence INTEGER PRIMARY KEY,
    plan_id TEXT NOT NULL UNIQUE,
    evidence TEXT NOT NULL
) STRICT;
CREATE TABLE filing_approvals (
    plan_id TEXT PRIMARY KEY NOT NULL REFERENCES filing_plans(plan_id)
) STRICT;

CREATE TABLE filing_operations (
    sequence INTEGER PRIMARY KEY,
    plan_id TEXT NOT NULL REFERENCES filing_approvals(plan_id),
    generation TEXT NOT NULL,
    undo INTEGER NOT NULL CHECK(undo IN (0,1)),
    outcome TEXT NOT NULL CHECK(outcome IN ('pending','completed','superseded')),
    original BLOB NOT NULL CHECK(length(original)=16),
    sidecar BLOB CHECK(length(sidecar)=16),
    UNIQUE(plan_id,undo),
    CHECK(outcome<>'superseded' OR undo=0)
) STRICT;
CREATE UNIQUE INDEX filing_one_pending ON filing_operations (outcome) WHERE outcome='pending';

CREATE TABLE mail_imports (
    sequence INTEGER PRIMARY KEY,
    sha256 TEXT NOT NULL,
    folder TEXT NOT NULL,
    token TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK(outcome IN ('pending','completed','cancelled')),
    evidence TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX mail_one_pending ON mail_imports(outcome) WHERE outcome='pending';
CREATE UNIQUE INDEX mail_active_message ON mail_imports(sha256) WHERE outcome<>'cancelled';
CREATE UNIQUE INDEX mail_active_folder ON mail_imports(folder) WHERE outcome<>'cancelled';

CREATE TABLE work_versions (
    number INTEGER NOT NULL CHECK(number BETWEEN 1 AND 4294967295),
    version INTEGER NOT NULL CHECK(version BETWEEN 1 AND 4294967295),
    kind TEXT NOT NULL CHECK(kind IN ('task','expectation','obligation')),
    state TEXT NOT NULL CHECK(state IN ('open','done','dropped')),
    title TEXT NOT NULL,
    party TEXT CHECK(party IS NOT NULL OR kind='task'),
    due TEXT,
    note TEXT,
    recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    case_name TEXT,
    PRIMARY KEY (number, version)
) STRICT, WITHOUT ROWID;

CREATE TABLE work_evidence (
    sequence INTEGER PRIMARY KEY,
    number INTEGER NOT NULL,
    version INTEGER NOT NULL,
    linked INTEGER NOT NULL CHECK(linked IN (0,1)),
    path TEXT NOT NULL,
    size INTEGER NOT NULL CHECK(size>=0),
    sha256 TEXT NOT NULL CHECK(length(sha256)=64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
    recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    FOREIGN KEY (number, version) REFERENCES work_versions(number, version)
) STRICT;
CREATE INDEX work_evidence_item ON work_evidence(number, sha256, size, sequence);

CREATE TABLE reply_drafts (
    number INTEGER PRIMARY KEY CHECK(number BETWEEN 1 AND 4294967295),
    work_number INTEGER NOT NULL,
    work_version INTEGER NOT NULL,
    content TEXT NOT NULL,
    recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    FOREIGN KEY (work_number,work_version) REFERENCES work_versions(number,version)
) STRICT;
CREATE INDEX reply_work ON reply_drafts(work_number,number);
CREATE TABLE reply_approvals (
    number INTEGER PRIMARY KEY REFERENCES reply_drafts(number),
    recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
) STRICT;
CREATE TABLE reply_sent (
    number INTEGER PRIMARY KEY REFERENCES reply_approvals(number),
    import_sequence INTEGER NOT NULL UNIQUE REFERENCES mail_imports(sequence),
    evidence TEXT NOT NULL,
    recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
) STRICT;

CREATE TABLE document_content (
    id INTEGER PRIMARY KEY,
    size INTEGER NOT NULL CHECK(size BETWEEN 0 AND 134217728),
    sha256 BLOB NOT NULL CHECK(length(sha256)=32),
    body TEXT CHECK(length(CAST(body AS BLOB))<=16777216 AND instr(body,char(0))=0),
    failure TEXT CHECK(failure IN ('not_this_format','pdf_unreadable','recognition_failed',
                                   'timed_out','too_many_pages','output_limit')),
    pages TEXT NOT NULL CHECK(json_valid(pages)),
    failed_pages TEXT NOT NULL CHECK(json_valid(failed_pages)),
    languages TEXT,
    recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    UNIQUE(size, sha256),
    CHECK(body IS NOT NULL OR failure IS NOT NULL)
) STRICT;
CREATE TABLE document_paths (
    row_id INTEGER PRIMARY KEY REFERENCES occurrences,
    size INTEGER NOT NULL CHECK(size>=0),
    stamp BLOB NOT NULL CHECK(length(stamp)=24),
    sha256 BLOB,
    too_large INTEGER NOT NULL DEFAULT 0 CHECK(too_large IN (0,1)),
    FOREIGN KEY(size, sha256) REFERENCES document_content(size, sha256),
    CHECK(too_large=0 OR (size>134217728 AND sha256 IS NULL))
) STRICT;
CREATE INDEX document_paths_content ON document_paths(size, sha256);
CREATE VIRTUAL TABLE document_terms USING fts5(body, content='', contentless_delete=1);
