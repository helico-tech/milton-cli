# Milton

*Paperwork. Sorted.*

Milton is a local-first Rust CLI for personal and business administration. It creates and validates workspace configuration and reports originals and Markdown sidecars in a configured archive. In verified synthetic workspaces it can search paths, paired Markdown and text read from PDFs and scans. In ordinary builds `baseline`, `doctor` and the filing commands that plan, approve or move files read original contents. The older `index extract` command still requires a separate trusted qualification build. Milton can import a synthetic EML file, or fetch synthetic mail through an external tool without changing the mailbox.

**Development preview.** Use disposable, synthetic data only. See the [security model](docs/security.md), [roadmap](docs/roadmap.md) and [contribution guide](CONTRIBUTING.md). This repository distributes source under [Apache-2.0](LICENSE); see [third-party dependencies](THIRD_PARTY.md).

## Quickstart

With stable Rust, Cargo and a C compiler for bundled SQLite, run from the repository root:

```sh
workspace=$(mktemp -d "${TMPDIR:-/tmp}/milton.XXXXXXXX") &&
cargo run --quiet --locked -- init "$workspace" &&
cargo run --quiet --locked -- status "$workspace" --json &&
mkdir -p "$workspace/Privé/Archief" &&
printf 'synthetic document\n' > "$workspace/Privé/Archief/nota.txt" &&
printf '\n[archive]\nroot = "Privé/Archief"\n' >> "$workspace/milton.toml" &&
cargo run --quiet --locked -- docs inventory "$workspace" --json
```

Expect `Initialized: … (format 1)`, then `{"format_version":1}`, then an inventory listing `Privé/Archief/nota.txt`. `init` creates only `milton.toml` in an existing directory and never overwrites it. `status` checks the format version without changing the workspace. Keep private workspaces outside this repository.

Inventory requires `format_version = 1` and an explicit `[archive]` table with a `root` string in `milton.toml`. The root must be an existing directory relative to the workspace, with slash-separated components and no empty, `.` or `..` components. Inventory rejects symlinks in the root path and does not create missing directories or change archive files. Inside the archive it skips symlinks and other entries that are neither regular files nor directories before validating names. A non-UTF-8 name on a regular file or directory causes an error.

Inventory rechecks directories and fails if it detects that one was removed or replaced. It is not a snapshot: concurrent changes can go undetected, including changes after a directory was rechecked. Keep the archive unchanged during a run for a consistent listing.

Inventory sorts each list by workspace-relative UTF-8 path, without locale sorting. Human output shows pairs as `original -> sidecar`, then originals missing sidecars and possible orphans. JSON lists originals in `documents` with `path` and `sidecar`. An original without a match has `sidecar: null` and its path also appears in `missing_sidecars`.

Milton matches the exact filename plus lowercase `.md` in the same directory. A pair takes precedence even for Markdown originals (`notes.v2.md` and `notes.v2.md.md`). In a chain, the shortest available original pairs first. Each file has only one role.

Unpaired Markdown such as `notes.md` is an original unless its filename ends in `<name>.<ext>.md` with a nonempty name and extension. Milton reports those paths in `orphan_sidecars`. This is a guess: `notes.v2.md` alone could be a standalone document or metadata for a missing `notes.v2`. Inventory never repairs or changes either file.

See the [CLI reference](docs/reference/cli.md) for options and [architecture](docs/architecture.md) for plans.

## Verify synthetic storage

`milton storage verify <workspace> --binding <trusted-external-file> [--json]` checks an existing v1 workspace and its configured archive without enrolling, repairing, indexing or writing anything. Run `cargo test --locked --test storage` for a disposable example, including two independent CLI runs. Only synthetic test fixtures provision evidence (see [storage tests](tests/storage.rs)). Do not add markers to a live archive. Unbound commands still work as before: inventory lists the archive marker like any other file.

The caller must independently trust the binding contents, its parent and path to it, including the working directory for relative paths. Keep it protected outside the workspace. Milton rejects a binding beneath the opened workspace and never discovers one from configuration or defaults. Use physical paths without `..` or symlink components (on macOS, `/private/tmp` rather than `/tmp`). The binding, `milton.toml` (at most 1 MiB for verification) and both markers must be single-link regular files. The archive follows the same relative root rules as inventory.

The v1 binding is exactly 72 binary bytes: ASCII `MILTON`, byte zero, byte one, then two 32-byte records in **workspace, archive** order. Each record contains the directory's nonzero device and inode numbers (each unsigned 64-bit little-endian), then an independent 16-byte token matching the exact contents of `.milton-id` in that directory. Neither directory identities nor tokens may coincide. Any adjacent `.milton-id.md` is a conflict, not a sidecar to ignore.

Success prints `Workspace and archive verified.` or `{"verified":true}`. With `--json`, failures leave stdout empty and return a nonzero exit with `error.code` and `error.message` on stderr. Codes are `invalid_arguments`, `invalid_binding`, `unverified_workspace`, `invalid_configuration` and `unverified_archive`. Failure does not establish that any files were lost.

This is a [continuity check](docs/research/storage-identity.md) for quiescent local trees with stable descriptor identities, not authentication or permission to write. A remount may renumber devices; reused numbers and a copied token can make clones indistinguishable. It cannot detect trusted-state replacement or rollback by the same user, concurrent substitution or mount aliases. Network and virtual filesystems are unqualified.

## Capture a synthetic archive baseline

`milton baseline <workspace> --binding <trusted-external-file> [--json]` prints a JSON manifest (compact with `--json`, otherwise indented). Use only trusted, quiescent synthetic storage meeting the verification requirements above. Run `cargo test --locked --test baseline` for [disposable examples](tests/baseline.rs). No index is required or consulted. Neither verification nor refresh captures a baseline automatically.

The manifest has `format_version: 1`, the configured `archive_root`, `binding_sha256` over the exact 72 verified bytes and `files` sorted by workspace-relative UTF-8 `path`. Each file records:

- `role`: `original`, `sidecar` or `orphan_sidecar`, using inventory pairing after excluding only the verified archive-root `.milton-id`. Nested markers remain ordinary candidates.
- `original_path`: the paired original’s workspace-relative path for a sidecar, otherwise `null`.
- `size_bytes` and `sha256` over raw bytes, without parsing, text conversion or execution. Both digest fields use lowercase hexadecimal.

Capture waits up to two seconds for a shared workspace lock. An unresolved writer conflict (`workspace_busy`), failed verification, unreadable file, invalid UTF-8 name, symlink, hard-linked file, special file or detected change stops capture without a partial manifest. With `--json`, errors use the verification envelope above; incomplete scans report `invalid_baseline_source`. File reads stream in 64 KiB chunks with no index text limit. Memory also scales with the number and length of paths and the resulting JSON, and directory handles with traversal depth.

**Check the saved manifest size before relying on it for comparison.** Capture can succeed with a manifest larger than the **8 MiB (8,388,608 bytes)** that `doctor` accepts, including whitespace. `--json` produces compact output but does not guarantee it fits. The limit applies to the manifest, not to the original files.

**Keep the output private.** Paths and digests can identify sensitive material. Milton does not save it. Accept only complete output from a successful run and protect it independently outside both the workspace and the dedicated index state directory. Never redirect over existing evidence: the shell can truncate it before Milton runs. The manifest is neither a backup nor authenticated proof of identity, authorship or a point-in-time snapshot. See [security](docs/security.md#baseline-capture).

## Compare a synthetic archive with a protected baseline

`milton doctor <workspace> --binding <trusted-external-file> --baseline <protected-manifest> [--json]` compares a saved v1 baseline with a complete fresh capture. Use the same trusted, quiescent synthetic storage as above. See `cargo test --locked --test doctor` for [disposable CLI examples](tests/doctor.rs). No search index, generation or document assertion is consulted. Doctor does not update the baseline, repair files or create missing storage.

Supply a single-link regular manifest outside the workspace and index state. The same physical path rules as for the binding apply. The limit is **8 MiB (8,388,608 bytes)** including whitespace, even if capture produced a larger manifest. Doctor requires exact v1 fields, lowercase digests, strictly sorted unique paths under the configured root, and roles and pairings consistent with those paths. The verified binding digest and configured root must both match. Protect the file, its path and the report independently; validation cannot authenticate evidence or detect rollback.

- **Exit 0:** no differences (`{"findings":[]}`). Replacing a file with identical bytes at the same path and role is clean.
- **Exit 3:** differences. Human output escapes paths. JSON `findings` are sorted by exact UTF-8 `path`. `before` and `after` each give `role` and `original_path` as in the manifest, or `null` for a location not observed on that side. `bytes_changed` compares size and SHA-256 (`null` for additions and absences). A change to a paired sidecar reports a metadata file edit, not who made it. Pairing can change even when bytes do not.
- **Exit 1:** operational failure; **2:** argument error. Argument, validation and capture failures leave stdout empty. With `--json`, stderr uses the verification error envelope. `invalid_baseline` covers unreadable, unsafe, oversized or malformed evidence; `baseline_scope_mismatch` means a different binding digest or configured root. Capture errors, including `workspace_busy`, apply unchanged.

If `doctor`, `baseline`, `index inspect` or `index assert-document` cannot write or flush its report, the command exits 1 (`output_failed` with `--json`). A reader may already have received a prefix. Discard incomplete output. A transport failure does not roll back a committed operation; check `index inspect` before retrying an assertion.

An absence means only that a previously observed path was not found in the complete verified scan. A marker-only archive can produce absences; a disconnected or substituted root fails verification instead. Two paths are never combined into a move. Results do not establish deletion, intent or document continuity.

## Rehearse a synthetic restore

The [local synthetic restore rehearsal](docs/research/restore.md#run-locally) uses disposable fixtures to verify restored bytes and index records and confirm that Milton rejects the relocated workspace. It does not show that a backup survives loss of its source storage. Independent physical backup protection remains unverified.

## Initialise a synthetic index store

Run `cargo test --locked --test index` for a disposable example using the [synthetic fixture](tests/index/fixture.rs). With equivalent **synthetic** verified storage, supply the binding and the same dedicated state directory explicitly on each run:

```sh
milton index init "$workspace" --binding "$binding" --state "$state" --json
milton index status "$workspace" --binding "$binding" --state "$state" --json
milton index refresh "$workspace" --binding "$binding" --state "$state" --json
milton index search "$workspace" 'nota' --binding "$binding" --state "$state" --json
milton index rebuild "$workspace" --binding "$binding" --state "$state" --json
```

The first two commands return `{"schema_version":1}` for a new store. `index init` needs an existing, empty, caller-trusted private directory outside the workspace, separate from the binding. Use physical paths as for verification and local, quiescent storage. The directory must belong to the effective user with no group or other permission bits (normally `0700`). Protect its ancestors and check ACLs yourself. Do not select a new location to work around missing storage.

Initialisation exclusively creates and syncs `witness`, then creates `index/store.sqlite3` in a fresh directory. Schema 1 stores only a SHA-256 digest of the verified binding and random witness, not plaintext identity tokens or document data. Keep both files together. `index status` is read-only. Unexpected entries, partial or mismatched state, and unsupported versions stop verification. Neither command recovers, upgrades or replaces existing state. **If all evidence disappears**, or a different empty parent is supplied, Milton cannot distinguish that from first use; only explicit `index init` can create a store.

With `--json`, errors use the storage verification envelope and codes above, plus `index_busy` (cooperating lock held), `index_not_initialized` (empty state directory outside init), `invalid_index_state` (including missing, non-private, unexpected or already occupied state) and `invalid_index_database` (SQLite, schema or ownership check failed). An empty directory is not evidence that no earlier store existed.

### Recover an interrupted commit

A leftover rollback journal stops every other index command that reaches the store with `interrupted_commit`, without changing anything. Invalid arguments and `extraction_unavailable` are reported first. Run:

```sh
milton index recover "$workspace" --binding "$binding" --state "$state" --json
```

SQLite rolls back any interrupted transaction, then Milton verifies the store. For example, `{"schema_version":14,"recovered":true}` means a journal was resolved, not necessarily replayed. A healthy store returns `recovered:false` and is unchanged. No refresh, extraction or retry runs automatically.

If verification fails, Milton stops. An interrupted initialisation holds no history; preserve that state and initialise a new store in an empty private directory. SQLite may discard a damaged or incomplete journal, or replay only part of it. If the damage was not from an interrupted commit, integrity checks cannot catch every resulting error, and a verified backup is the way back.

**Restore a backup only into an empty state directory. Never put a journal beside another copy of the store:** SQLite cannot tell them apart, and recovery can then mix two states and still report success.

### Refresh, search and rebuild

Only `index refresh` upgrades schemas 1–4 and 6–13 to 14, skipping the isolated rehearsal schema 5. It returns `{"schema_version":14}` and publishes one complete snapshot with a fresh generation, even when nothing changed. Refresh reuses inventory rules, excluding the verified archive-root `.milton-id` and macOS `._` companion files before pairing. It indexes workspace-relative original paths and text from paired Markdown, never original bytes, symlinks or orphan text. Paired files must be readable single-link regular files, UTF-8 without NUL, at most 1 MiB each. Traversal or text errors (`invalid_index_source`) abort the refresh, not just one file. Keep the tree still. A failed scan leaves the previous snapshot intact.

`index search` is read-only and requires a successful refresh (`index_not_refreshed` otherwise). It searches the last snapshot; document text matches are suppressed if the original has changed or is missing. Supply a nonblank UTF-8 query of at most 4096 bytes without NUL (`invalid_query`). The query is one literal FTS5 `unicode61` token phrase, not a substring or expression: case and many Latin accents fold, punctuation separates tokens, and `OR` is a word, not an operator. If the query contains a digit (0–9) and at least four letters and digits, search also compares whole words with the spaces, punctuation, case and accents ignored on both sides. For example, `SABLE4827` finds `SABLE 4827`, and `12847,50` and `12847` find `12.847,50`. Cents stay cents: `1250` finds `1.250` but not `12,50`. `4827` alone does not match the single word `SABLE4827`. This applies to paths, paired notes and retained document text without changing their match flags.

JSON returns a `hits` array (empty when nothing matches) and `without_current_text`. On schema 14, the count includes published paths with supported extensions that have no recorded outcome, plus document-text matches withheld because an original changed or went missing. It excludes recorded empty and failed outcomes and does not open unread originals. The human report says whether to run `index read` or to refresh first. Each hit has `occurrence_id`, `path`, `sidecar` (path or null), `path_match` and `sidecar_match` (paired text). Results sort by UTF-8 path then ID. Each location keeps its opaque ID in this store, even after absence or replacement; moving to a new path gets a different ID. This is not a document identity or proof of unchanged bytes. Protect state: it retains paths and stores sidecar text without encryption.

On schema 7 and later, a matching successful extraction adds `extraction_match` to the same hit, with `attempt_id` (the result ID), `generation`, `profile`, `adapter_sha256`, `engine_sha256` and `model_sha256`. Otherwise the field is absent. Only the current generation and occurrence qualify. Every successful refresh retires these matches, even at unchanged paths: refresh does not hash originals. A failed refresh preserves them. Search never returns the extracted text.

The Rust library’s `search_index` returns `SearchHit` for path and sidecar matches only. The CLI uses `search_index_report`, which also reports extraction and document text matches and the coverage count. A document text match is marked `[document text]` or `"document_text_match":true` in JSON. A match from either source can have both path and sidecar flags set to false.

`index rebuild` requires a successful refresh (`index_not_refreshed` otherwise). It verifies the workspace, archive and existing store, then replaces only FTS5 search terms in one transaction. It returns the existing schema version (`{"schema_version":14}` after a new refresh, or 2–4 and 6–13 for a legacy snapshot). Paths, paired text and IDs come from the last refresh. Rebuild restores extraction terms from retained current successes on schema 7 and later and document text terms on schema 14. It does not invoke an adapter, read originals, rescan the archive, migrate or recover storage.

### Read PDFs, scans and photos

For Dutch and English, install the tools on your PATH: macOS `brew install poppler tesseract tesseract-lang`; Debian/Ubuntu `sudo apt install poppler-utils tesseract-ocr tesseract-ocr-eng tesseract-ocr-nld tesseract-ocr-osd`. In `milton.toml`, set `languages = ["nld", "eng"]` under `[text]` if needed. The default is `["eng"]`; changing it rereads results that needed recognition, not text taken directly from a PDF.

With a synthetic scan at `archive/scan.pdf` containing the word “Jacaranda” but no text layer:

```sh
milton index refresh "$workspace" --binding "$binding" --state "$state"
milton index read "$workspace" --binding "$binding" --state "$state"
milton index search "$workspace" jacaranda --binding "$binding" --state "$state"
milton index text "$workspace" archive/scan.pdf --binding "$binding" --state "$state"
```

`index read` recognizes PDF, JPEG, PNG and TIFF by file header, independent of the extension. It checks the required tools, Tesseract's orientation data (`osd`) and configured languages before starting pending work. If nothing is pending, it launches no tools. Human progress on stderr shows `reading 12 of 300: path`; stdout gives the totals, paths without text and failures. The same outcomes appear in JSON, which also counts unsupported files by extension. Failures cause a nonzero exit, but the run continues with other files unless storage or tools become unavailable or the language setting changes. Use `--retry` for recorded failures; refresh first if the file changed or went missing.

Equal bytes at different paths reuse one result. For PDF pages with fewer than 200 letters or digits, any direct text is followed by recognized text. Recognition stops after three consecutive failed pages or 500 attempts in one PDF. The summary lists all scanned pages without recognition, including pages that were not tried. Direct text and text from successful pages remain searchable; a retry that produces no text does not replace previously retained text for the same bytes. `index text` accepts a path as printed by search or relative to the archive. It prints retained text on stdout and missing page ranges on stderr, or returns text and page numbers together with `--json`.

If Ctrl-C interrupts a commit, you may need to run `index recover` before restarting `index read`; originals and results already committed are not lost.

Originals are not changed and Milton makes no temporary copies. **Text stays in the private index and backups even after the original is removed.** The tools parse untrusted files with your permissions; [keep them updated](docs/security.md#reading-document-text). The existing storage binding may still reject a remount if the archive root's device number changes.

#### Synthetic document-text probe

After review and merge, maintainers can manually run the [native document probe](.github/workflows/documents.yml) on `main`. Its final job requires `DOCUMENT CASES 15` on macOS and `DOCUMENT CASES 14` on each Ubuntu runner; only the last-used attribute test is macOS-only. It uses the packages above and adds `qpdf` on runners only to make protected fixtures. The logs show tool versions, what happened to the copy-restricted PDF and seconds per page. The run exercises synthetic files in temporary storage only, not live archives.

Run `python3 -IB scripts/documents/probe.py check` to validate the case list and the offline fixtures without installing or running those tools. Ordinary CI runs this check on all three platforms.

### Inspect and assert document relationships

After refresh, use `index inspect` to choose occurrences from the published generation, not from the live tree. In this **synthetic** example, set `generation`, `a`, `b` and `c` from the first report. The caller asserts that A and B carry one representation and C carries another representation of the same document:

```sh
milton index inspect "$workspace" --binding "$binding" --state "$state" --json
milton index assert-document "$workspace" --binding "$binding" --state "$state" \
  --generation "$generation" --representation "$a,$b" --representation "$c" --json
milton index inspect "$workspace" --binding "$binding" --state "$state" --json
```

Inspection is read-only. It returns `generation`, `occurrences` in path order (including `occurrence_id`, `path`, `sidecar` and `file_id`, null when unassociated), and all `assertions` in recording order. An assertion returns the saved `document_id`, `generation`, `origin: caller_assertion` and `representations` in first request order. Each `representation_id` groups `files` in path order with distinct `file_id` values and their occurrence and path evidence, including the sidecar path or null at that refresh. These are caller statements, not authentication, approval or proof of original contents. Keep the private store backed up: neither search nor the archive can reconstruct this history.

Use the exact opaque IDs (32 lowercase hex digits). Empty groups, malformed IDs and repeated occurrences are `invalid_assertion`. Both commands need a schema 3, 4 or 6–9 refresh (`index_not_refreshed` otherwise). An old generation is `stale_generation`, even for a retry. Unknown, foreign or absent occurrences are `occurrence_not_present`. Retrying the same groups in any order in the same generation returns the same record; any other overlap is `assertion_conflict`. Disjoint selections create separate documents. Nothing is reassigned. Refresh never transfers associations to new observations, even at unchanged paths. Rebuild leaves the generation and evidence alone.

## Pending synthetic sidecar intent (library only)

Milton 0.4.0 exposes preparation and read-only inspection of a pending append in the Rust library, not in the CLI. `index inspect` reports published locations and document assertions, not pending intent. Run `cargo test --locked --test index intent::` and `cargo test --locked --lib kill_after_durable_intent` for disposable examples. Use only trusted, quiescent synthetic fixtures, never a live archive.

On schema 4 or 6–9, `prepare_sidecar_append` checks the caller’s binding digest, configured root, exact pair and both SHA-256 revisions against a fresh strict archive observation. It records one literal UTF-8 suffix (1–4096 bytes, no NUL; result at most 1 MiB) and exact prior bytes **in private SQLite only**. An identical request against matching sources returns the same opaque changeset ID. A different pending request conflicts. Refresh and rebuild retain the record.

`inspect_pending_append` returns no intent or the recorded caller provenance, pair and expected/proposed digests without the text. It checks storage, not current pair contents. This is neither approval nor completed history. There is no public publish, resume, compensation or cleanup operation.

### Test-only recovery rehearsal

`cargo test --locked --lib recovery::` rehearses staging, publication and compensation only inside the library test binary. It generates disposable pairs, kills the writer after intent, synced staging, publication before completion, and completion in each direction, and checks repeated inspection and retry. This requires local storage with user extended attributes and stable file identities. See [recovery limits](docs/architecture.md#recovery-rehearsal). This is not live-use authority, a power-loss guarantee or independent backup evidence.

## Extraction history and qualification-only execution

```sh
milton index attempts "$workspace" --binding "$binding" --state "$state" --json
milton index extract "$workspace" --binding "$binding" --state "$state" --json \
  --generation "$generation" --occurrence "$occurrence" --input-sha256 "$sha256"
```

`attempts` returns a JSON array in insertion order, including retired history. **Ordinary builds, including default release builds, cannot execute extraction** (`extraction_unavailable`, no state access). Inspection, search and rebuild need no engine. The [hosted OCR rehearsal](scripts/ocr/README.md#what-counts) qualifies only two fixed synthetic binary PGM (P5) images in debug builds using the [trusted build contract](docs/architecture.md#fixed-native-profile). It does not qualify PDF, JPEG, languages other than English, installation or live use. No real OCR on development hosts. `cargo test --locked --test index extraction_cli` builds a disposable CLI with a generated native double, not a recognition test.

For one [synthetic P5](docs/architecture.md#synthetic-scan-input), use the current `index inspect` generation and occurrence ID and a trusted lowercase SHA-256 of the entire original. With `--json`, success writes one redacted attempt to stdout. A recorded failure exits 1 with `error.code` = `extraction_failed` and the same record shape under `attempt` on stderr. For example, a missing provisioned model records `attempt.failure` = `unavailable`. Inspect history after **any** error: a write to stdout can fail after commit. Nothing retries automatically. To retry a failed or interrupted leaf, repeat the selection with unchanged pins and append `--prior-id <attempt_id>`; a new record links to the old one. Without `--json`, records are indented.

`inspect_extraction_attempts(workspace, binding, state)` reads schemas 6–9 in recorded order. Earlier shipped schemas return `index_not_refreshed` without migration. Older binaries cannot open newer schemas; there is no downgrade. Schema 5 remains test-only. Use disposable synthetic stores only.

The report distinguishes unfinished starts, sanitized failures and successes. It includes IDs and digest evidence, never paths, diagnostics or extracted text. **Protect the store, journals and backups:** successful history can retain up to 1 MiB of private UTF-8 text per attempt. Search terms are sensitive too. Refresh and rebuild preserve history. Only schemas 7–9 accept new attempts, committing success and derived terms together. After [commit recovery](#recover-an-interrupted-commit), an extraction interrupted in its final commit appears as an unfinished start. Inspect history before retrying explicitly.

`extract_scan(workspace, binding, state, &request)` runs one [trusted synthetic fixture](docs/architecture.md#extraction-history) under exclusive guards. Supply a current generation and occurrence, trusted input SHA-256 and independently approved adapter, embedded engine and model SHA-256 pins. Start with `prior_id: None`. Only an explicit retry naming the latest failed or interrupted attempt with the same evidence is allowed. Check the returned status: a recorded failure also returns an attempt. After an error inspect history before taking any action. `cargo test --locked --test index scan::extraction` exercises this path, including process death. This is not an OCR qualification.

## Preview a filing rule

Preview a rule you wrote yourself, then compare it with a new version on the same synthetic observation. Milton reads only the explicit observation JSON and Lua sources; it needs no workspace or index and writes nothing. From the repository root:

```sh
(
  set -eu
  demo=$(mktemp -d "${TMPDIR:-/tmp}/milton.XXXXXXXX")
  trap 'rm -rf "$demo"' EXIT
  demo=$(cd "$demo" && pwd -P)
  printf '%s\n' '{"version":2,"name":"sample.txt","text":"synthetic invoice","generation":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","occurrence_id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","categories":["invoice","statement"]}' > "$demo/input.json"
  printf '%s\n' 'if input.text:find("invoice", 1, true) then return "invoice" end' > "$demo/rule.lua"
  cargo run --quiet --locked -- rule preview --input "$demo/input.json" --rule "$demo/rule.lua"
  printf '%s\n' 'if input.text:find("invoice", 1, true) then return "statement" end' > "$demo/new.lua"
  cargo run --quiet --locked -- rule diff --input "$demo/input.json" --from "$demo/rule.lua" --to "$demo/new.lua"
)
```

```text
Suggested category: invoice
Evidence: generation aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa, occurrence bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb, SHA-256 cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc
Changed: invoice -> statement
```

Return one allowed category name as a string, or return nothing (including `nil`). Milton attaches evidence from the observation. Add `--json` for `proposal` (or `null`), input, rule and runtime revisions, and the proposal's own revision when present. The evidence is caller-supplied, not independently verified. Suggestions do not confer approval. See [rule limits and trust assumptions](docs/security.md#pure-filing-rules) before running a rule.

`rule diff --json` reports `kind` (`unchanged`, `added`, `removed` or `changed`) and two complete previews, `from` and `to`. Equal suggestions or two abstentions are unchanged. If either rule fails, there is no comparison output.

An observation supplies `input.name`, `input.text`, `input.categories`, `input.generation`, `input.occurrence_id`, `input.sha256` and `input.version`. Version 3 adds `input.notes` (an empty string when absent). With version 3 JSON, omit `text` to use `notes` as `input.text`, or pass `"text":""` for a document that yielded no text. Supplied `text` and `notes` share a 64 KiB UTF-8 limit. Version 2 observations, their revision identifiers, and rules using the existing fields still work. New filing plans on schema 14 use version 3.

The rule can use these Lua functions:

- Basic: `assert`, `error`, `ipairs`, `select`, `tonumber`, `tostring` (scalars only), `type`.
- `string`: `byte`, `char`, `find`, `gmatch`, `gsub`, `len`, `lower`, `match`, `rep`, `reverse`, `sub`, `upper`.
- `table`: `concat`, `create`, `insert`, `move`, `pack`, `remove`, `unpack`.
- `math`: `abs`, `ceil`, `floor`, `max`, `min`, `modf`, `tointeger`, `type`, `ult`, plus the constants `maxinteger` and `mininteger`.

`string.lower` and `string.upper` change only ASCII letters: `É` stays `É`. Use dense arrays for sequences. The result of `#` on a table with gaps can differ between runs.

## Plan, approve and try synthetic filing

From the repository root, use Python 3 and Cargo to make a new disposable workspace with a synthetic PDF. For `index read` use the [PDF tools above](#read-pdfs-scans-and-photos); the offline docs check runs this example with stand-ins. The demo script refuses existing paths and is not a way to enrol a real archive. It prints shell assignments for the verified workspace, binding, private state and owner-written rule it creates. The rule looks for `Factuur`, which appears inside the PDF, not in its name or note.

```sh
demo=$(mktemp -d "${TMPDIR:-/tmp}/milton.XXXXXXXX")
setup=$(scripts/demo.sh "$demo/filing" --filing)
eval "$setup"
cargo run --quiet --locked -- index init "$workspace" --binding "$binding" --state "$state"
cargo run --quiet --locked -- index refresh "$workspace" --binding "$binding" --state "$state"
cargo run --quiet --locked -- index read "$workspace" --binding "$binding" --state "$state"
selection=$(cargo run --quiet --locked -- index inspect "$workspace" --binding "$binding" --state "$state" --json)
printf '%s\n' "$selection"
generation=$(printf '%s\n' "$selection" | python3 -c 'import json,sys; print(json.load(sys.stdin)["generation"])')
occurrence=$(printf '%s\n' "$selection" | python3 -c 'import json,sys; print(json.load(sys.stdin)["occurrences"][0]["occurrence_id"])')
proposal=$(cargo run --quiet --locked -- filing plan "$workspace" --binding "$binding" --state "$state" \
  --generation "$generation" --occurrence "$occurrence" --rule "$rule" \
  --category invoice --category statement)
printf '%s\n' "$proposal"
```

**Stop and read the plan.** Check the quoted paths, hashes and source of the text. If you want to approve these exact moves, run the next block in the same shell. It selects the ID from the `Plan:` line.

```sh
plan=$(printf '%s\n' "$proposal" | awk '/^Plan: / { print $2 }')
cargo run --quiet --locked -- filing approve "$workspace" --binding "$binding" --state "$state" --plan "$plan"
cargo run --quiet --locked -- filing list "$workspace" --binding "$binding" --state "$state"
```

Apply the approved plan, inspect the live archive, then undo and update the index:

```sh
cargo run --quiet --locked -- filing apply "$workspace" --binding "$binding" --state "$state" --plan "$plan"
cargo run --quiet --locked -- filing list "$workspace" --binding "$binding" --state "$state"
cargo run --quiet --locked -- docs inventory "$workspace" --json
cargo run --quiet --locked -- index text "$workspace" invoice/nota.pdf --binding "$binding" --state "$state"
cargo run --quiet --locked -- filing undo "$workspace" --binding "$binding" --state "$state" --plan "$plan"
cargo run --quiet --locked -- filing list "$workspace" --binding "$binding" --state "$state"
cargo run --quiet --locked -- index text "$workspace" nota.pdf --binding "$binding" --state "$state"
cargo run --quiet --locked -- index refresh "$workspace" --binding "$binding" --state "$state"
```

The original and notes end up back at their original names. The empty `invoice` folder stays. Milton creates category folders for the owner only (mode 0700). Remove the temporary `$demo` directory when finished.

For PDFs and supported images, run `index read` before planning. Milton uses the result for the exact bytes it is about to file, even if a different copy was read. An unread file stops planning (`document_text_not_read`); if you changed the bytes, refresh before reading again. `index read` cannot record a read for exact bytes beyond its 128 MiB input limit. A recorded failure, such as a password-protected PDF, or a read that found no text gives the rule empty `input.text`. A partial read supplies what was retained. For a type Milton does not read, such as a plain text or Word file, `input.text` is the paired note or empty. `input.notes` supplies the paired note separately. Milton sends at most the first 64 KiB of text, cut at a UTF-8 character boundary, using any remaining space for the note when it is separate.

A rule suggests only a category. Milton keeps the names and plans moves into that category under the archive root. The report shows the archive-relative paths, their SHA-256 values, and whether the category folder was missing when planned. An empty folder appearing or disappearing does not stale the plan. With `--json`, an abstention returns `null`; otherwise the report is one plan, including `sidecar: null` if there is none. Planning and approval show `text_evidence`: the note or the recorded document read time, recognized or failed pages, and any failure, empty result or shortening. Approval prints the ID and a repeat returns the same result while the plan still matches. A read that changes the plan's text or its recorded evidence makes it stale at approval or first apply; make and review a new plan. Neither planning nor approval changes the workspace or archive.

Apply rechecks the exact approval and current inputs, then renames files within the same filesystem without replacing anything. Undo requires the recorded files to be unchanged and the original locations free. Both report the moves made by that invocation (`{"plan_id":"…","moves":[…]}` with `--json`); an interrupted operation may finish with no new moves. Run the same command again to continue, or run `filing undo` to reverse an interrupted apply. If a database commit was interrupted (`interrupted_commit`), run `milton index recover` first (it never moves files), then rerun apply or undo. If a file was edited, replaced or moved while its operation was unfinished, both commands stop with `filing_conflict` and refresh stays blocked until the recorded files are back at one of their recorded locations. Milton has no command to abandon an operation.

List prints one line per plan in recording order (`[{"state":"proposed","plan":{…}}]` with `--json`). It shows `proposed`, `approved`, `interrupted`, `applied`, `undone` or `stale` without checking live files. Refresh makes unexecuted plans stale, not completed history. An unfinished filing operation blocks mail import and cancel, refresh, planning, approval and applying or undoing a different plan. A completed plan cannot be applied or undone twice. After undo, refresh and make a new plan to file that occurrence again.

After apply or undo, `index text` can show the retained text at the new location without reading the document with the tools again. Search still needs `index refresh` to publish the new locations. Apply other approved plans from the same generation before refreshing. The `<category>/<file name>` layout can still change in a later version. Keep access to the CLI and its store private and use only quiescent synthetic storage. Milton does not protect against hostile changes during an operation or promise recovery from power loss beyond its sync calls. Undo is not a backup. See [filing limits](docs/security.md#proposal-and-approval).

## Inspect and import a synthetic mail file

`milton mail inspect <file.eml> [--json]` reports the exact file's size and SHA-256, decoded headers, body types (not body text), and attachment and inline-part evidence. It does not need a workspace or access a mailbox. Try it with a generated message:

```sh
demo=$(mktemp -d)
demo=$(cd "$demo" && pwd -P)
trap 'rm -rf "$demo"' EXIT
printf '%s\n' 'Subject: Synthetic example' 'Content-Type: multipart/mixed; boundary=example' \
  '' '--example' 'Content-Type: text/plain' '' 'A synthetic message.' \
  '--example' 'Content-Type: application/octet-stream' \
  'Content-Disposition: attachment; filename=sample.bin' \
  'Content-Transfer-Encoding: base64' '' 'aGkK' '--example--' > "$demo/example.eml"
cargo run --quiet --locked -- mail inspect "$demo/example.eml" --json
```

Each header is an array in occurrence order: missing is `[]`, and an empty field is `[""]`. Part positions start at `[1]` for the root and append one-based child numbers, including a forwarded message's own root. Hashes of parts cover transfer-decoded bytes, with no charset conversion. A body part of another type, such as a calendar invitation, is listed among the parts. Problems have a position too: a damaged listed part has `decoded: null`, and a damaged body may have only a problem entry. A report with problems still exits 0 and is not evidence that the mail was complete. Refusals (including non-mail input and limits) exit nonzero; with `--json` their fixed error codes are on stderr. See [mail inspection limits](docs/security.md#local-mail-inspection).

Import the sample into a verified synthetic workspace. The first result says `Imported`; repeating it returns `already_imported` and changes nothing. Refresh again, then select the attachment's path from `index inspect`, not `message.eml` or the first occurrence.

```sh
setup=$(scripts/demo.sh "$demo/import")
eval "$setup"
store() {
  group=$1 action=$2; shift 2
  cargo run --quiet --locked -- "$group" "$action" "$workspace" --binding "$binding" --state "$state" "$@"
}
store index init
store index refresh
store mail import --file "$demo/example.eml"
receipt=$(store mail import --file "$demo/example.eml" --json)
printf '%s\n' "$receipt"
attachment=$(printf '%s\n' "$receipt" | python3 -c 'import json,sys; print("archive/" + next(p["path"] for p in json.load(sys.stdin)["message"]["parts"] if p["name"] == "sample.bin"))')
store index refresh
selection=$(store index inspect --json)
printf '%s\n' "$selection"
generation=$(printf '%s\n' "$selection" | python3 -c 'import json,sys; print(json.load(sys.stdin)["generation"])')
occurrence=$(printf '%s\n' "$selection" | python3 -c 'import json,sys; print(next(o["occurrence_id"] for o in json.load(sys.stdin)["occurrences"] if o["path"] == sys.argv[1]))' "$attachment")
proposal=$(store filing plan --generation "$generation" --occurrence "$occurrence" --rule "$rule" --category invoice)
printf '%s\n' "$proposal"
```

Check that the plan moves `sample.bin`. If you want that move, approve, apply and inspect the archive. Undo, then import a forwarded copy; it reuses the attachment.

```sh
plan=$(printf '%s\n' "$proposal" | awk '/^Plan: / { print $2 }')
store filing approve --plan "$plan"
store filing apply --plan "$plan"
cargo run --quiet --locked -- docs inventory "$workspace" --json
store filing undo --plan "$plan"
cargo run --quiet --locked -- docs inventory "$workspace" --json
{
  printf '%s\n' 'Subject: Forwarded example' 'Content-Type: message/rfc822' ''
  cat "$demo/example.eml"
} > "$demo/forward.eml"
store mail import --file "$demo/forward.eml"
store mail list --json
```

Import, list and cancel show short text by default; add `--json` for scripts. Import keeps `message.eml` byte for byte. It saves intact parts that are marked as attachments or have a filename (including a MIME `name` without a disposition). A named PDF marked inline still gets saved. Images marked inline, images with a Content-ID that are not marked as attachments, forwarded messages themselves, multipart containers, damaged parts and unnamed unmarked parts such as calendar alternatives stay in the EML. Eligible parts inside a forwarded message can still be saved. Check `parts` and `problems` even when import succeeds. A nonempty attachment matching an existing file is marked `reused`; another message carrying it adds a source, not a copy. List reports attachment SHA-256 values with their source message hashes; empty attachments have separate entries identified by their paths. Recorded paths are as of import, even if a file or folder has since moved or been deleted.

Retry an interrupted import with the same EML. If a database commit was interrupted, run `milton index recover` first. Once the final folder is verified, retry can finish even if the input is gone (the CLI still takes `--file`) or a reused file has moved or changed. Before publication reused files must still match. To abandon an unpublished import, run `milton mail cancel <workspace> --binding <binding> --state <state>`. It discards only the expected staging files and may leave empty parent folders. If a location or entry is unexpected, preserve it and resolve the conflict before retrying or cancelling. An unfinished import blocks refresh and filing changes in that store. Importing an EML file does not access a mailbox, index a body, or undo or remove a published import. See [mail intake limits](docs/security.md#local-mail-intake).

## Fetch from a synthetic mailbox

`milton mail fetch <workspace> --binding <binding> --state <state> --program <absolute-path-to-himalaya> --config <absolute-config-path> --account <name> [--mailbox <name>] [--limit <n>] [--timeout <seconds>] [--json]` fetches the first page in the mailbox's listing order (usually newest first), using the account's inbox unless you name a mailbox. The default limit is 25, the maximum 100. Listing and each message may take two minutes unless you set `--timeout`. It reports the listed subject, archive folder and outcome for each message, without body text, and says when more messages remain. With `--json`, check `messages`, `listing_errors` and `more`. Message and partial-listing failures leave a report on stdout and exit nonzero. A message that the archive cannot name is reported, and its unfinished import is cancelled. An archive or index error stops the fetch (`stopped` in JSON); what was already handled is still reported.

This example runs a stand-in for Himalaya v3.0.0 against disposable Maildir-shaped data. The real tool passed the [manual hosted probe](scripts/mail/README.md) with synthetic mail: Maildir on macOS and Linux, IMAP on Linux. Live mail is not covered. Himalaya can send and change mail when used outside Milton's two read commands; use a read-only login or token where the provider offers one. See [fetch limits](docs/security.md#provider-mail-fetch).

```sh
demo=$(mktemp -d)
demo=$(cd "$demo" && pwd -P)
trap 'rm -rf "$demo"' EXIT
setup=$(scripts/demo.sh "$demo/intake")
eval "$setup"
mkdir -p "$demo/mailbox/new" "$demo/mailbox/cur" "$demo/mailbox/tmp"
printf 'Subject: Synthetic fetch\r\nDate: Fri, 1 Jan 2027 00:00:00 +0000\r\n\r\nA synthetic message.\r\n' > "$demo/mailbox/new/one"
printf 'stand-in only\n' > "$demo/config"
python3 -I -B -c 'import shlex,sys; print("#!/bin/sh\nexec " + shlex.join([sys.executable,"-I","-B",sys.argv[1]]) + " \"$@\"")' \
  "$(pwd -P)/tests/fixtures/himalaya.py" > "$demo/stand-in"
chmod 700 "$demo/stand-in"
store() {
  group=$1 action=$2; shift 2
  cargo run --quiet --locked -- "$group" "$action" "$workspace" --binding "$binding" --state "$state" "$@"
}
fetch() {
  store mail fetch --program "$demo/stand-in" --config "$demo/config" --account synthetic "$@"
}
store index init
store index refresh
fetch
fetch --json
```

Fetch re-downloads the page each time but keeps only messages with new bytes, using the same import and attachment provenance as `mail import`. Milton keeps the exact bytes the tool returns: for mbox these are the message without the additions of that format, and the same mail from different sources counts as two messages if their returned bytes differ. Retry an interrupted fetch with the same message still in the page; Milton finishes it before importing anything new. If its folder was already published, the message no longer has to be listed. Otherwise see `milton mail list` and retry with the original EML or cancel before publication.

## Track synthetic administrative work

A task is work to do. An expectation is something awaited from a party; an obligation is a duty owed by a party. Both require `--party`. Work lives only in the private index; run `index refresh` to enable it on an older store. An optional `--case` groups items by name. A new name starts a case; there is no separate record to create or close.

An accountant asks for two statements in the body of an email. Record the obligation to answer, a task to review the statements and an expectation for the missing one. Link the request and the first statement, which is already on disk.

```sh
demo=$(mktemp -d)
demo=$(cd "$demo" && pwd -P)
trap 'rm -rf "$demo"' EXIT
setup=$(scripts/demo.sh "$demo/work")
eval "$setup"
run() {
  local group=$1 action=$2
  shift 2
  cargo run --quiet --locked -- "$group" "$action" "$workspace" --binding "$binding" --state "$state" "$@"
}
run index init
run index refresh
printf 'First statement\n' > "$workspace/archive/first.txt"
printf '%s\n' 'From: accountant@example.test' 'Subject: Please send two statements' \
  '' 'Please send both statements.' > "$demo/request.eml"
request=$(run mail import --file "$demo/request.eml" --json | \
  python3 -c 'import json,sys; print(json.load(sys.stdin)["message"]["folder"] + "/message.eml")')
run work add --kind obligation --title "Answer the request" --party "Example Accountant" --case Statements
run work add --kind task --title "Review both statements" --case Statements
run work add --kind expectation --title "Receive the second statement" --party "Example Co" --case Statements
run work link 1 --file "$request"
run work link 1 --file first.txt
run work show 1
```

The second statement arrives in two different emails. Link the file once; the second import adds a source for the same bytes. Mark the expectation done and show its evidence.

```sh
statement_mail() {
  printf '%s\n' 'From: statements@example.test' "Subject: $1" \
    'Content-Type: multipart/mixed; boundary=example' '' '--example' \
    'Content-Type: application/octet-stream' 'Content-Disposition: attachment; filename=second.txt' \
    '' 'Second statement' '--example--' > "$demo/statement.eml"
}
statement_mail 'Statement delivery'
statement=$(run mail import --file "$demo/statement.eml" --json | \
  python3 -c 'import json,sys; print(next(p["path"] for p in json.load(sys.stdin)["message"]["parts"] if p["name"] == "second.txt"))')
run work link 3 --file "$statement"
statement_mail 'Statement redelivery'
run mail import --file "$demo/statement.eml"
run work done 3 --note "Received"
run work list --case Statements
run work show 3
```

`work show 3` lists one linked statement and both imported `message.eml` paths. The expectation is done; the review task and the obligation stay open. List shows only open items unless you pass `--all`; dates sort earliest first, followed by undated items. Edit can set or clear (`--clear-party`, `--clear-due`, `--clear-case`) optional fields. Case filters compare names exactly after trimming and NFC, just like work text (one nonempty line of up to 1024 UTF-8 bytes, without controls). `work done`, `drop` and `reopen` accept `--note`. Repeating a change with no effect adds no version; a new note does, even if the state stays the same. For values that start with a dash, use `--title="-50% discount"` or `--file=-dash.txt`.

For `--file`, start at the archive root: if `index search` prints `archive/first.txt`, use `--file first.txt`. Select a readable regular file, not a link, folder, marker or Milton staging file. Milton reads live bytes and records the size, SHA-256, path at linkage and UTC time. It does not keep a copy or track moves: filing, edits and deletion do not change the recorded evidence. An identical copy does not add another link. `work unlink` accepts the same `--file` to identify the current bytes or `--sha256 <digest>` from `work show` to remove a link even if the file changed or is gone.

Work can use a stable, published file while filing or mail import is interrupted: evidence concerns just that file, not a complete filing or import. If SQLite reports `interrupted_commit`, run `index recover` first. Sources shown come only from completed imports, including ones recorded later; they are not looked up in the live archive.

With `--json`, list returns current items; add, edit and state changes return `changed` and `item`; link and unlink return `changed`, `number`, `status`, `path` and `sha256`. The status is `linked`, `unlinked`, `already_linked` or `not_linked`. The path is the recorded path when there is a matching link, otherwise the selected file (or `null` for an unmatched digest). Show returns `history` (versions, links and unlinks in recording order, tagged by `event`), current `evidence` with source `messages`, and `replies`. Work is not indexed for search; protect the index and its backups.

### Draft, approve and record the accountant’s reply

Continue in the same shell. Draft a reply to the accountant with the two exact statement files. Review the proposed message and hashes, then approve it. Approval does not send anything.

```sh
printf 'Here are both statements.\n' > "$demo/reply.txt"
run reply draft 1 --to accountant@example.test --subject 'Both statements' \
  --text "$demo/reply.txt" --file first.txt --file "$statement"
run reply list --find statements
run reply show 1
run reply approve 1
run reply list --find statements
```

Normally you would now send the approved reply in your own mail program and export its EML or fetch it from the Sent folder. Here, create a synthetic EML instead. The mail program can add a subject prefix and rename attachments without changing their bytes.

```sh
python3 -I -B - "$demo/sent.eml" "$demo/reply.txt" \
  "$workspace/archive/first.txt" "$workspace/archive/$statement" <<'PY'
from email.message import EmailMessage
from pathlib import Path
import sys

sent, text, *documents = map(Path, sys.argv[1:])
message = EmailMessage()
message['From'] = 'owner@example.test'
message['To'] = 'Example Accountant <accountant@example.test>'
message['Date'] = 'Fri, 01 Jan 2027 00:00:00 +0000'
message['Subject'] = 'Re: Both statements'
message.set_content(text.read_text(encoding='utf-8'))
for i, path in enumerate(documents, 1):
    message.add_attachment(path.read_bytes(), maintype='application',
                           subtype='octet-stream', filename=f'statement-{i}.txt')
sent.write_bytes(message.as_bytes())
PY
sent=$(run mail import --file "$demo/sent.eml" --json | \
  python3 -c 'import json,sys; print(json.load(sys.stdin)["message"]["folder"])')
run reply sent 1 --message "$sent"
run reply list --find statements
run reply show 1
run work show 1
```

The lists distinguish `draft`, `approved` and `sent`; the final show retains the exact proposal, all three UTC recording times and the imported message evidence. Drafts never change: use another `reply draft` to make a correction. Only the newest draft can receive a new approval, and approval refuses missing or changed documents. An existing approval stays attached to its own draft. Repeating an approval or the same sent recording does not add a record. Neither action changes the work item.

`--to` takes one bare address per flag (1–32); `--file` accepts up to 32 archive-relative paths and counts a repeated path only once. `--text` takes a UTF-8 file of up to 64 KiB, and the subject is one line of up to 1024 bytes. `reply list --find` makes a literal case-insensitive match on the addresses, proposed subject, text and document paths. Use `--json` for the same records with unambiguous text and paths. Keep the index and its backups private: they contain draft text as well as hashes and dates.

`reply sent` takes the folder printed by `mail import` or `mail list`, or its `message.eml` path. It compares To/Cc, document bytes and available plain text. Bcc, changed subjects, From and Date, extra inline images and unchecked signatures are only reported. Milton does not check HTML or prove sending or delivery. On refusal, follow the diagnostic or keep the message with `work link`. See the [full verification rules](docs/security.md#reply-approval-and-sent-evidence).

## Development

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
scripts/docs.sh
```

The docs check runs the quickstart, synthetic filing, mail and work examples in temporary storage and compares two renders of CLI help, including nested commands, with the committed reference. Regenerate it with `scripts/docs.sh --write`.

CI uses the ordinary compiled CLI only to observe the test-only recovery in both directions. The test captures an external `baseline` before append intent and a second one before compensation on the same generated fixture. It runs `doctor` twice after each killed writer and after each retry. Intent alone yields no differences, the synced stage appears as an added file, and publication changes the sidecar relative to that direction's baseline. After compensation, `doctor` must also report a clean result against the original baseline. This is read-only byte and path evidence. Separately, the rehearsal checks publication provenance and holds the original open from the first baseline to verify that an identical-byte replacement cannot pass as preservation. It also verifies that ordinary `index status` and `index inspect` reject rehearsal schema 5.

Reproduce the gate from a fresh target directory (in a subshell):

```sh
(
  set -eu
  export CARGO_TARGET_DIR="$(mktemp -d)"
  cargo build --locked
  export MILTON_RECOVERY_CLI="$CARGO_TARGET_DIR/debug/milton"
  scripts/recovery-cli.sh
)
```

The gate requires an absolute executable path and exactly one receipt for each of the eight direction/boundary pairs. Run each negative check inside the subshell above, before its closing parenthesis, so both exports are in scope. `scripts/recovery-cli.sh no_such_test` must fail even though Cargo reports zero matched tests. `MILTON_RECOVERY_CLI="$CARGO_TARGET_DIR/missing" scripts/recovery-cli.sh` must fail with a missing executable, and `MILTON_RECOVERY_CLI=/usr/bin/true scripts/recovery-cli.sh` must fail even though that executable exits successfully. Plain `cargo test --locked` does not require the separate gate or its environment variable.

CI runs these checks on pull requests, pushes to `main`, all `v*` tags (including release candidates) and manual dispatch. It requires macOS ARM64, Linux GNU x86-64 and Linux GNU ARM64. If `ubuntu-24.04-arm` is unavailable, CI cannot pass.
