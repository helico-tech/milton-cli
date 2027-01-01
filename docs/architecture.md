# Milton architecture

## Working today

One Cargo package contains a synchronous Rust library and a thin `milton` executable. `init` exclusively creates `milton.toml` containing `format_version = 1` in an existing directory. `status` checks the format. Both support `--json` on success; errors are currently text on stderr with nonzero exit. `docs inventory` pairs originals and sidecars by path without reading their contents or persisting identities. These commands do not require a database.

Independently, `storage verify` checks the continuity of an existing workspace and its configured archive against a caller-trusted external binding. Verification is read-only: it does not provision evidence, repair storage or build an index. Ordinary v1 inventory is unchanged and lists the archive marker like any other file. See the [README](../README.md) for runnable examples and [security](security.md#storage-verification) for the trust assumptions.

`baseline` explicitly captures a versioned JSON observation of verified synthetic storage, independent of SQLite and refresh generations. It holds a shared workspace lock through a final binding and configured-root recheck, uses strict traversal with inventory pairing and streams every candidate’s raw bytes through SHA-256. Only the caller can retain the result; see [security](security.md#baseline-capture).

`doctor` validates an explicit external baseline, including inventory pairing over the recorded paths. It uses the same verified capture for a fresh observation, checks the binding digest and configured root, then compares roles, pairing and raw byte evidence by exact path. It reads no index and never infers moves or repairs discrepancies.

`index init` explicitly creates an external SQLite store for verified synthetic storage; `index status` only verifies it. Both take nonblocking advisory locks on the workspace and private state directories and recheck the binding. Initialisation syncs a separate witness before creating the store, then commits ownership and schema version in one immediate transaction using bundled SQLite, foreign keys, DELETE journaling and EXTRA synchronisation. The same guard protects `index refresh`, `index rebuild`, `index assert-document` and configured `index extract` (exclusive), and `index search`, `index inspect` and `index attempts` (shared) through SQLite close.

`index recover` takes the exclusive guard. Other commands stop before opening SQLite if a private, single-link rollback journal remains beside the store. Recovery opens that store read/write for [SQLite rollback](https://www.sqlite.org/lockingv3.html#hot_journals), then checks schema, integrity and ownership as usual. SQLite may leave an empty or zero-header journal in place; only after the checks pass, Milton switches that connection to PERSIST and back to DELETE so SQLite removes it. A healthy store is checked the same way and left unchanged. No archive changeset or extraction is resumed.

Only refresh migrates shipped schemas 1–4 and 6–8 to 9, skipping the isolated rehearsal schema 5. In one immediate transaction it retains random occurrence IDs keyed by workspace-relative location, replaces the current snapshot of paired paths and text, and derives a contentless FTS5 index from that snapshot. Search verifies the store read-only and reports matches in paths and paired text separately. Unobserved locations leave the snapshot, not the identity table. No original bytes are read and no document relationships are inferred. Rebuild uses the same immediate transaction and binding recheck to replace only FTS5 data from the existing schema 2, 3, 4 or 6–9 snapshot, without scanning the archive.

Since schema 3, Milton publishes a random generation with each successful refresh. Inspection joins only this generation’s observed files to current locations, and separately lists all caller assertions. An assertion checks generation and snapshot membership in an immediate transaction, recording a document, its representations and their observed files together. Each generation and occurrence pair can be asserted only once. Historical provenance uses the permanent occurrence path and the saved sidecar path, not the current snapshot. SQLite retains these relationships as authoritative evidence, not the unasserted snapshots. No sidecar text, filename or byte equality creates links.

Schema 4 adds one pending synthetic sidecar append, independent of generations, assertions and search. The 0.4.0 library's `prepare_sidecar_append` holds the exclusive store guard and an immediate transaction through strict baseline observation, pair and revision checks, recording and the final binding recheck. The record retains exact prior bytes and literal suffix, not an instruction to run. `inspect_pending_append` reports expectations without opening the pair or exposing its text. Neither function is exposed by the CLI. No released operation stages, publishes or compensates a sidecar append or records its completion.

### Local mail inspection

`mail inspect` calls the library's `inspect_mail` on one explicit EML file, independent of workspaces and the index. It hashes the file as read and walks the bounded MIME tree from `mail-parser` in message order, including forwarded messages. It reports decoded header occurrences and hashes the transfer-decoded attachment and inline bytes before any charset conversion. Structural damage is reported at its position; an untrustworthy transfer decode gets no digest. Inspection keeps no state and does not import, store or fetch mail.

### Synthetic scan input

The library’s `verify_scan` takes a current generation and occurrence from inspection and a trusted SHA-256 for that original, not a path. Refresh does not hash original bytes. Under shared store guards, verification checks the live original role by strict archive traversal, reads only the selected single-link file and rechecks its open descriptor, directory entry and storage binding. It accepts one canonical `P5\n<width> <height>\n255\n` image with positive decimal dimensions up to 8192, exactly one byte per pixel and at most 8 MiB including the header. The first raster byte is data even if it is whitespace or `#`.

The result holds the bytes and source evidence in memory only. Verification does not run an adapter. Use trusted, quiescent synthetic trees: locks are advisory and expire on return. Extraction must revalidate the source and generation before publishing.

### Extraction history

Schema 6 adds extraction history, not search publication. `inspect_extraction_attempts` uses the shared verified store guard. Each attempt pins the generation, permanent occurrence, verified input SHA-256, fixed `p5-stdin-utf8-v1` profile and expected adapter, engine and model revisions by SHA-256. Observed pins may be absent. The verified input is not proof of delivery: only a separately recorded complete pipe write counts, not proof of consumption. Success requires matching observed pins, delivery and 1–1048576 bytes of NUL-free UTF-8. Failure retains only a closed code instead of output; started means no terminal record. A linked retry must follow an earlier non-success for the same observation, bytes and pins. No original bytes are retained by extraction. Protect this sensitive history alongside other operational evidence.

The library validates the exact schema, row constraints and retry links before use. This verifies consistency, not authenticity or execution. `extract_scan` holds one exclusive workspace and state guard and keeps the selected original open. It commits a started ID before checking prerequisites, runs outside SQL, then checks the binding, guarded store, intervening commits, current snapshot, original identity and bytes before recording a terminal result. Storage errors can leave a start without a terminal record. Nothing runs automatically. Retry requires the failed or interrupted leaf of the same chain, still current and freshly verified. There is no inode continuity claim between calls or processes.

Starting in schema 7, extraction search uses a separate contentless FTS5 table keyed by attempt sequence. Only a successful terminal transaction publishes terms, together with retained text. Search joins the attempt to the active generation and snapshot, combining matches by occurrence, not input digest. A successful refresh retires every extraction match without deleting history because refresh cannot establish byte continuity. Rebuild regenerates terms only from current successes without running the adapter or reading originals. Neither terms nor text create document links or change Markdown.

Use only a caller-trusted, generated native direct child on a quiescent local tree. The fixture embeds a simulated engine (same executable SHA-256) and reads its sibling `.model` file. Both files must be external to the workspace, single-link and at most 64 MiB each. Pin their actual bytes independently of the document. Milton measures both before and after invocation; drift rejects the result as `adapter_failed` while retaining the pre-launch observations and any complete pipe write. The adapter receives only stdin, no arguments or inherited environment, with a five-second exchange deadline, 1 MiB stdout and 64 KiB discarded stderr. This is not a sandbox, an atomic executable binding, proof of model use or a real OCR test. Transient substitutions can escape detection. A killed parent cannot guarantee termination of a running child.

#### Fixed native profile

`index extract` calls `extract_configured_scan` with only the storage paths, source selection, digest and optional prior ID. For disposable qualification, supply `MILTON_OCR_DESCRIPTOR` **only to `cargo build --locked --bin milton`**, as a UTF-8 JSON object with exactly these fields (placeholders below):

```json
{"root":"/absolute/canonical/private/root","engine_sha256":"<64 lowercase hex>","model_sha256":"<64 lowercase hex>"}
```

Use a trusted checkout, isolated build target and private, owner-controlled root outside the workspace and state. Follow the [standalone probe's pin sources](../scripts/ocr/README.md#provisioning-and-updates): use the digest of the unique `bin/tesseract` member of the verified target archive, not the archive checksum, and the approved `eng.traineddata` digest. Admit the runtime libraries separately. The adapter digest below is fixed in Rust. No engine or model bytes are embedded. Cargo tracks descriptor changes and removal via `option_env!`; no runtime lookup, binding extension, discovery or fallback. Default Cargo release builds exclude the descriptor. A builder can deliberately embed it in a release by passing `--cfg qualification_build` through `RUSTFLAGS`. Keep the variable unset outside disposable qualification builds. Discard configured artifacts after qualification.

Absent or malformed configuration or an unusable root returns `extraction_unavailable` before opening the store. A valid installation root with missing or mismatched engine or model files instead goes through guarded attempt recording. For a missing-model control keep the root and descriptor unchanged and restore only the approved bytes before explicit retry. The ordinary `index attempts` command uses `inspect_extraction_attempts` independently of provisioning.

`extract_scan_tesseract(workspace, binding, state, &request, tessdata_dir)` uses the same guarded attempt and retry path. Trusted provisioning supplies the absolute resolved engine (`request.executable`, e.g. `<root>/bin/tesseract`) and model directory (`<root>/model`), not an argument list. Both engine and `eng.traineddata` must be external single-link regular files up to 64 MiB with no symlink traversal. Protect the whole installation, including the loader and libraries, separately from the workspace and state. No fallback to `PATH`, system model data or the synthetic fixture.

The adapter pin is SHA-256 `edebcd091c3ace3a402eea5aa6a6c80cc6b6dd80bc3d3f9ea4785346f343b7c5` of the following ASCII fields, each terminated by NUL (including the last). Split on spaces and line breaks. The two angle-bracket fields are literal installation slots. Engine and model **bytes** are independently pinned, not their installation paths. This identifies the launch contract, not the Milton binary. Compare the reviewed pin and independent provisioning pins against actual observations; never approve first-run measurements.

```text
p5-stdin-utf8-v1 tesseract-5 private-cwd env-clear LC_ALL=C OMP_THREAD_LIMIT=1
<engine> stdin stdout --tessdata-dir <model-dir> -l eng --oem 1 --psm 7 --dpi 300
eng.traineddata
```

Milton starts the engine directly in a fresh private directory under `/tmp` with only the two listed environment variables. The same delivery, output, timeout and revision rechecks apply. A killed parent can leave scratch behind. This does **not** enforce offline execution or verify native architecture, runtime linkage or recognition. Disposable CI must enforce the network boundary around Milton and the child, verify the approved runtime works without loader overrides, and keep scratch separate from protected data. Real OCR is not authorised on development hosts. `cargo test --locked --test index extraction_native` runs generated native doubles only.

### Recovery rehearsal

Only the library test executable recognises the disposable schema 5 extension. The [fixture](../src/index/recovery.rs) migrates an existing schema 4 intent, not a live store. Its child always generates a new tree. Explicit resume by ID accepts only that fixed request. It holds exclusive workspace and state guards, verifies the binding and exact pair, and stages the recorded bytes in a new file beside the sidecar. It syncs the file and directory and verifies the bytes before committing the stage identity. A crash before this commit can strand an unowned stage; stop and preserve it, never adopt or delete it.

With a recorded stage, recheck both revisions and target identity before rename. After publication sync the directory and require the stage name to be absent, the exact effect to be present and the destination to carry the recorded device, inode and random extended attribute. Byte equality alone cannot complete a change. One SQLite transaction transfers the request, prior bytes and publication evidence to immutable history and clears recovery state. Later retries verify the effect without republishing. Refresh and rebuild do not resume work.

Compensation requires a distinct explicit request linked to the completed append. Before recording it, before staging and again before replacement, verify the binding, original, pair, exact appended bytes and forward publication identity, including the nonce. Resume by the new ID uses the same staging protocol to publish the saved prior bytes with a fresh identity and nonce. Restored bytes alone never establish completion. Keep both immutable histories and reject retries of the forward ID once compensation is requested. An intervening edit or even an unrecorded stage carrying a nonce stops the operation without cleanup.

The [compiled CLI gate](../README.md#development) captures a `baseline` before each direction's intent and runs `doctor` after process termination at each of the four boundaries and after each retry. Restoration against the pre-append baseline is evidence of matching bytes and paths, not publication provenance; the fixture checks file identities and publication nonces separately. The ordinary CLI rejects the rehearsal schema in `index status` and `index inspect`.

This tests process death, not power failure. Require trusted, quiescent local trees: advisory locks exclude cooperating writers only and rename is not compare-and-swap. File numbers can be reused; the attribute is not authentication. A party able to copy evidence, relocate the actual stage, roll back trusted state or change and restore bytes can defeat these checks. Missing attributes, conflicting entries and unverifiable storage stop recovery. The fixture preserves Markdown bytes, not filesystem metadata such as ACLs. The rehearsal grants no authority for live use and does not verify an independent backup.

### Rule preview

`rule preview` validates an explicit version 2 observation and sends it and Lua source over bounded pipes to a fresh invocation of the same Milton executable. The restricted child uses bundled standard Lua 5.5 (`mlua`), opens no input files and sees only supplied context. The Lua rule returns a category name or nothing. The child builds the typed candidate using the original validated observation, and the parent checks the category and exact evidence before reporting anything. The parent enforces a five-second deadline per evaluation; the child has a six-second elapsed-time watchdog in case the parent dies.

`rule diff` reads and validates the observation once in the parent, then evaluates the two explicit sources in separate fresh children. The library compares suggested categories, not source or proposal revisions, and returns both complete previews only if both evaluations succeed. No index, workspace or archive is consulted, and nothing is persisted.

The input revision binds the validated observation, including its file name and document text. The proposal revision binds the input and chosen category. The rule revision hashes the exact source bytes. The runtime revision (`lua-5.5.1-rules-3`) changes when the bundled Lua, offered functions or limits change. These are revision identifiers, not authentication or approval.

The child is **not a sandbox**: a flaw in Lua could bypass its language restrictions. Only owner-written rules are in scope. Rules from others or from agents require a new decision. See the [decision](adr/0004-owner-written-lua-rules.md) and [limits](security.md#pure-filing-rules).

### Filing plans and approvals

Schema 8 adds separate plan and approval records to the private index. `filing plan` holds the same exclusive directory locks as an index writer. It checks the selected pair against live inventory, opens only the selected original and paired sidecar, streams their hashes, and uses the selected occurrence's current successful extraction (if its input hash still matches), otherwise the published Markdown or empty text. Milton passes this observation to the same rule child without a SQLite write transaction. An abstention writes nothing. Otherwise Milton computes `<category>/<file name>` under the archive, checks the live sources and both destinations, then pairs the projected inventory to ensure the move preserves every document's pairing. It rechecks before committing only the plan. The plan ID is a SHA-256 revision over its evidence including the moves, allowed categories and rule, runtime and input revisions.

Only an explicit `filing approve` naming that ID inserts the separate approval row. It rechecks current generation, source pairing, bytes, input revision and destination; it neither runs nor rereads a rule. The plan's `create_category` field records whether the folder was missing when planned. Only the safety and availability of the destination matter when rechecking. The approved revision cannot be reassigned to another plan. Repeat calls return the existing records while inputs still match. Planning and approval do not modify the archive. Refresh retains both tables, and `index recover` handles interruptions to either commit. See [the decision](adr/0005-exact-filing-approval.md).

### Filing execution and undo

Schema 9 keeps separate apply and undo records linked to the exact approval. For a new apply, recheck everything approval checks, including current generation and projected pairing. Under the exclusive workspace and state guards, require the same device before committing intent. The intent stores each file's device and inode and links to the hashes in its approved plan. A unique partial index allows only one unfinished operation per store. The category layout (`<category>/<file name>`) can change in a later version, not for recorded plans.

Only after intent commits may Milton create the category directory and rename either file. It uses descriptor-relative, no-replacement rename with no fallback. It syncs the affected directories (and the archive root for category creation), verifies each target's identity and bytes and each source name's absence, then commits completion. There is no staging, copying, rewriting or deletion. This does not use or change the isolated schema 5 rehearsal.

On retry, inspect both files before changing either. Each must be present at exactly one of its two recorded locations, with the recorded identity and bytes. If a file still has to move, check that the two complete arrangements preserve other files' pairing, even when the current pair is split. Move only files still on the wrong side, independently of the index generation. Undo of a completed apply requires both files at their filed names and the original locations free. Undo moves the sidecar back before the original, in reverse order. Undo of a pending apply supersedes its intent without recording apply completion, and reverses only effects that happened. Undo never removes the category folder. Refiling the occurrence after undo needs a refresh and a new plan.

`filing list` reads under shared guards, showing the most recent committed state of each plan without opening document files. Historical apply and undo results survive refresh; only unexecuted plans become stale by generation. An unfinished operation blocks refresh, planning, approval and applying or undoing other plans, but leaves reads available. If either database commit is interrupted, `index recover` resolves the journal without moving files; apply or undo can then continue. Filing does not update search, so multiple approved plans can run against one generation before refresh.

## Read-only document inventory (0.1)

`milton docs inventory <workspace> [--json]` requires an explicitly configured, existing archive directory relative to the workspace. It rejects absolute paths, escapes and symlink traversal to the root, skips symlinks inside the archive and never creates or prepares the root.

An exact adjacent `<filename>.md` match takes precedence over guessing from extensions. The shortest available filename in a chain claims its sidecar first, so `a.pdf`, `a.pdf.md`, `a.pdf.md.md` yield one pair and one possible orphan. Only unmatched `<name>.<ext>.md` files are possible orphans; other unmatched Markdown files are originals. Names alone cannot establish intent. Both output formats report sorted workspace-relative paths without modifying the archive; see [exit criteria](roadmap.md#01--read-only-discovery).

## Target interfaces

Keep behaviour in the library and test through public interfaces. Use imperative English commands, human output by default, and `--json` with stable IDs for persistent records, structured results on stdout and structured errors on stderr with nonzero exit. Inventory paths are observations, not IDs. Target macOS arm64 and GNU/Linux arm64 and x86_64.

Keep operations synchronous and bounded. No daemon, embedded AI, required server, web UI, containers, model SDK or agent framework. External orchestrators such as Orca or a native scheduler such as launchd can invoke commands. Before background processing require identity checks on every run, migrations, writer coordination, recovery tests and a read-only `doctor`.

## Planned storage

The private workspace lives outside the repository. TOML holds static configuration, including archive layout, language, owners and retention policies. Managed storage will need persistent identities for the workspace and each storage root; neither a path nor a format version proves identity. Future managed operations must verify before access and recheck before mutation. An unavailable or substituted volume means offline or wrong storage, not missing files. Stop affected work without creating replacements or inferring removals.

[Authority is split](adr/0001-split-record-authority.md):

- **Archive:** preserve original bytes immutably. Adjacent Markdown is authoritative for portable metadata. Preserve human edits, notes and unknown fields; surface conflicts instead of regenerating sidecars from the index. OCR creates derived representations, never replacement originals.
- **Local SQLite:** use bundled SQLite via `rusqlite`, migrations and typed records for identities, provenance, relationships, cases, tasks, approvals, sync cursors, changesets and audit history. These are not caches. Rebuild FTS5 search from authoritative sources without losing operational records.
- **Identity:** distinguish a stored file from a logical document and its representations. Matching hashes establish byte equality, not business identity. Never identify an invoice by filename or a message by subject. Preserve every source occurrence, including multiple messages carrying identical bytes.

## Planned changesets

[Coordinate one writer](adr/0002-recover-across-storage-boundaries.md) across the filesystem and SQLite. Validate authority, roots, expected revisions and destination preconditions. Commit durable intent and recovery information before any archive write. Stage new bytes under guarded paths when needed. Verify bytes, recheck preconditions and publish without clobbering unexpected content. For a rename of existing files, use the [filing protocol](#filing-execution-and-undo) instead of staging. Verify the result before recording completion and audit evidence.

After interruption, compare each recorded step with observed state. Report unfinished work; explicitly resume verified steps without duplicating effects, or compensate completed steps in reverse order only while their results still match. Stop on conflicts, including intervening human edits. No automatic repair. Test actual process termination at each durable boundary. Take consistent snapshots of files, configuration and operational state; keep independent backups and verify them by restoring into isolation. Rollback and same-disk snapshots are not backups.

## Integration constraints

- Keep discovery read-only. Do not invoke a filing tool if even its preparation step can move duplicates or modify files. Evaluate future filing integrations against the requirement that the original folder tree and Markdown remain usable without Milton or an export step.
- Start mail read-only. Distinguish provider accounts, aliases and administrative ownership. Evaluate [Himalaya](https://github.com/pimalaya/himalaya) for IMAP and Gmail with a synthetic test mailbox: check stable IDs, unread flags, attachment fidelity and retries. Prefer Gmail's read-only OAuth scope where available.
- [Rules and agents propose](adr/0003-proposals-not-plugins.md); Rust validates evidence, computes paths and retention dates, and applies only authorised operations. See [security](security.md) and the [roadmap](roadmap.md) for gates.
