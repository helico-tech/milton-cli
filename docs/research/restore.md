# Synthetic restore rehearsal

**Local rehearsal, not independent backup evidence.** [The exercise](restore.py) creates its own synthetic workspace and state. It accepts no workspace, archive, database or destination paths. Never supply real data. It cannot activate a restored workspace, migrate a store or update a binding.

## Run locally

From the repository root on macOS or GNU/Linux, use the [README prerequisites](../../README.md#quickstart), the default Cargo target directory and Python 3.10+ with SQLite 3.43+ and FTS5 (schema 14 keeps the `contentless_delete` tables). Use trusted local temporary storage and a private account with no concurrent changes. Python's SQLite is separate from the one Milton bundles.

```sh
python3 -I -B -c 'import sqlite3, sys; print(sys.version.split()[0], sqlite3.sqlite_version)'
cargo build --locked
python3 -I -B docs/research/restore.py rehearse
```

Expect `Local synthetic restore verified; relocation rejected.` Random tokens, database bytes and IDs vary. Any failure exits nonzero. `rehearse` rejects a missing witness, unexpected paths including a journal, an edited sidecar, a binding from another run, truncated and oversized input, a truncated store and a valid SQLite copy with altered historical pairings. It also checks that a wrong historical sidecar in the expected records fails even with intact database bytes. Controls use separate copies; the untouched backup and evidence must still verify afterwards.

The verifier pins the exact schema independently of both streams. The schema 14 fingerprint covers the same sorted `(type, name, tbl_name, sql)` rows from `sqlite_schema` as Milton, including constraints, generated indexes and FTS shadow tables. It excludes physical page numbers. For an intentional schema change, review the new definitions, generate fresh synthetic stores with the trusted matching CLI, require `index status` success, and compare SHA-256 over the rows ordered by name encoded by `json.dumps(rows, separators=(',', ':')).encode()`. Never update the pin from a candidate backup. Controls give matching test digests to stores missing `extraction_terms`, `extraction_roots`, `filing_approvals`, `filing_one_pending`, `mail_one_pending`, `work_versions`, `work_evidence`, `reply_drafts`, `reply_approvals`, `reply_sent`, `document_terms`, `document_paths` or `document_content`, or carrying an extra extraction column. All must fail specifically on schema objects even though SQLite reports version 14 and intact structure.

A separate control switches a disposable database to WAL mode and closes it without side files. Only the test evidence gets a matching digest for that copy, so rejection must come from the journal header check. An immutable connection can report `delete` even for this WAL database. Before opening SQLite, both capture and verification require the on-disk write and read version bytes at offsets 18 and 19 to be `01 01` (rollback journal), not `02 02` (WAL).

## Hosted CI evidence

The existing `check` matrix runs the rehearsal on `ubuntu-24.04` (Linux x86-64), `macos-15` (macOS ARM64) and `ubuntu-24.04-arm` (Linux ARM64). Each job checks its runner-provided Python and SQLite versions and creates an in-memory FTS5 table with `contentless_delete=1`, then builds with `cargo build --locked` and runs the same `rehearse` command. A nonzero exit fails the job. The rehearsal only logs its success line; CI suppresses rehearsal tracebacks because they can contain synthetic CLI arguments. Rerun locally for diagnostics. No fixture files or streams are uploaded or retained by the workflow.

Local evidence: macOS ARM64 with Python 3.15.2 and SQLite 3.54.1 passed the compatibility check and printed `Local synthetic restore verified; relocation rejected.` This does not substitute for hosted evidence. Verify the exact CI run for the reviewed head: all three successful `check` job logs must show their Python and SQLite versions, the FTS5 compatibility result and the rehearsal success line.

Each runner creates and verifies its own fixture on one machine. These runs do not establish that a backup survives loss of its source storage.

## Separate source and verification processes

This POSIX shell example is **also local**. Use fresh private directories and run verification only after successful capture. Keep both output files outside Git.

```sh
set -eu
umask 077
backup=$(mktemp -d "${TMPDIR:-/tmp}/milton-copy.XXXXXXXX")
trusted=$(mktemp -d "${TMPDIR:-/tmp}/milton-proof.XXXXXXXX")
python3 -B docs/research/restore.py source 3>"$trusted/expected" >"$backup/payload"
python3 -B docs/research/restore.py verify 3<"$trusted/expected" <"$backup/payload"
```

Expect `Synthetic restore verified; relocation rejected.` Only the two synthetic streams remain. They are reusable with this revision. `source` finishes all Milton processes, closes SQLite and disposes of the generated source tree **before** emitting either stream. `verify` needs only the matching build, payload on stdin (maximum 1 MiB) and independently trusted pre-copy evidence on descriptor 3 (maximum 16 KiB). No network or original directory is needed.

Trust the evidence only if it came from this exercise through a separately protected channel. Never derive it from a received payload. SHA-256 checks bytes, not authenticity or freshness; replacing both streams defeats the comparison. A later, separately authorised delivery must demonstrate that the payload survives loss of the source failure domain, protect the expected evidence independently and record successful isolated verification with the source unavailable. Two temporary directories, processes or partitions on one machine do not prove this. No transfer or service setup is part of this exercise.

## What the result means

- The generator provisions disposable markers and an external binding, verifies storage, then uses Milton to publish two generations. Each assertion groups two scan copies and a transcript into two representations. Only the second generation has a transcript sidecar. Final `index inspect` must retain both assertions.
- With all writers stopped, the fixture checks the exact tree (no links, SQLite side files or extra entries), compares the closed store read-only with the CLI records, and takes per-file digests before a second, matching capture. The payload is a fixed set of hex-encoded files: configuration, both markers, originals, sidecars, binding, witness and full SQLite store. It is not a general archive format.
- Verification checks the fixed names and exact bytes against the trusted evidence **before** opening SQLite. Only compiled-in paths are created, exclusively under a fresh private temporary directory. Offline checks cover schema 14 and the expected empty pending-append, extraction-attempt, extraction-term, filing-plan, filing-approval, filing-operation, mail-import, work-version, work-evidence, reply-draft, reply-approval, sent-reply, document-content and document-term tables (this fixture prepares no changes, attempts, plans, imports, work items or replies), the original paths and sizes recorded for document reading, journal mode, integrity, foreign keys, ownership (`SHA-256(binding || witness)`), generation, occurrence IDs and paths, current associations and all document, representation and observed-file links, including historical sidecars. Search data is preserved byte-for-byte, not rebuilt.
- `storage verify` and `index status` must reject the relocated workspace with `unverified_workspace`, empty stdout and no detected changes to entries, bytes, modes, inode numbers or change/modification times. If the filesystem immediately reuses the old workspace identity, the exercise reserves that empty directory and allocates another before restoring any files. No identity evidence is rewritten. Access times may change. This is not a snapshot of concurrent storage, a power-loss test, a metadata backup or a defence against hostile local substitution; see [security boundaries](../security.md).

## Repository checks

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
scripts/docs.sh
python3 -I -B docs/research/storage_identity.py
git diff --check
```
