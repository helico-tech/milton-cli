# Security boundaries

Workspace bootstrap, read-only inventory, storage verification, explicit synthetic baseline capture and comparison, and synthetic index initialisation, status, recovery, refresh, search, rebuild, inspection, document assertions and read-only extraction history are available today. Verification is separate from inventory and does not provision markers or bindings, repair storage or index files. Owner-written rules can preview and compare category suggestions from explicit synthetic files. Approval and filing controls below are requirements for future features, not guarantees of the current CLI.

## Inventory containment

On supported macOS and Linux systems, inventory opens the configured archive path one component at a time relative to open directory handles. It rejects symlinks in that path and skips descendant symlinks, including dangling links and cycles. Traversal errors fail the command; in JSON mode errors go to stderr with no partial result on stdout.

Directory handles and rechecks protect against following replacement symlinks, but do not give a point-in-time snapshot or verify storage identity. Concurrent changes can go undetected, so keep the archive unchanged for a consistent listing. Inventory does not change archive entries or file contents; the filesystem may still update access times.

Regression tests use synthetic temporary trees. Invalid UTF-8 filenames are exercised on Linux because the fixture requires a filesystem that accepts raw filename bytes. The unreadable-directory test checks failure when the OS denies access and checks the readable result when process privileges override mode bits. Directory replacement is triggered at an open-directory test hook with no timing assumptions.

## Storage verification

The caller must independently trust and protect the external binding and its path. Verification checks opened directory identities against that binding and requires the exact marker spelling, even if the filesystem accepts case aliases. A case alias of a workspace directory does not make a binding inside it external. Failed storage checks report which check failed without printing binding contents, marker tokens or paths.

This is a continuity check for quiescent local trees with stable directory identities, not authentication, a snapshot or permission to write. A remount can change device numbers, and matching directory identities plus copied tokens can make a substitute indistinguishable. The check does not protect against concurrent substitution, mount aliases or same-user replacement or rollback of trusted state. Network and virtual filesystems are unqualified. See the [README](../README.md#verify-synthetic-storage) for verification details.

## Baseline capture

`baseline` and the fresh capture in `doctor` are explicit exceptions to discovery without reading originals. Use only a trusted, still synthetic tree. Unlike inventory, capture rejects links and special files instead of skipping them. It opens single-link regular files relative to the verified archive without following symlinks, checks their identity, length and metadata around streaming, then checks the directory listing and metadata again. A detected change fails the entire observation. Reads can update access times. Directory locks coordinate cooperating writers only; transient changes and edits after a check can escape detection. Do not rely on these checks against hostile path races or mount aliases.

Protect [baseline output](../README.md#capture-a-synthetic-archive-baseline) independently from alteration, rollback and disclosure. Digests do not authenticate the manifest. A successful capture does not establish that the tree was already complete or that absent files were deleted. No evidence is stored or updated by Milton.

[Doctor](../README.md#compare-a-synthetic-archive-with-a-protected-baseline) reads a caller-protected manifest of at most 8 MiB through the same external file checks as the binding. Keep it still, private and separate from index state; doctor takes no state path and cannot identify that directory. Recorded paths are data, never instructions to open files. The caller must ensure evidence is complete, genuine and current for the intended comparison. Even a well-formed manifest can omit files or supply false digests. Both report formats expose paths; do not share private reports.

## Local index state

The same continuity and quiescence limits apply to the [index store](../README.md#initialise-a-synthetic-index-store). Only explicit initialisation, interrupted-commit recovery, refresh, rebuild, document assertions, library-only synthetic append preparation and explicit extraction write, in a caller-trusted private directory outside the workspace that must be empty at initialisation. Milton checks device and inode for workspace containment, owner and mode bits for privacy, and rejects links and unexpected files. The caller must protect the path and ACLs. Directory locks coordinate cooperating processes, not hostile path changes. The independent witness detects a missing database, not removal or rollback of all state. Its digest in SQLite binds the store to the verified evidence; it does not authenticate or encrypt the database. Test interruptions exercise process death, not power loss. Pending intent retains sensitive prior sidecar bytes and proposed text even after refresh. Protect the store and backups accordingly. Neither caller provenance nor sidecar contents confer approval.

Use `index recover` only on a trusted store. Milton checks the guard, private single-link files and exact directory entries before opening SQLite. SQLite must roll back a hot journal before Milton can check ownership; recovery can therefore roll back a foreign store's uncommitted transaction, but still rejects the store without discarding committed history. It does not repair damaged state, resume prior work or replace backups.

Refresh scans the verified archive handle, excludes the root marker before pairing and opens paired files relative to that handle without following links at any component. The archive must stay quiescent; the final binding recheck is not a filesystem snapshot. Treat state and journals as sensitive: paths persist, paired text is stored in plaintext and neither refresh nor rebuild is secure erasure. Search binds a quoted phrase, returns paths rather than snippets and never runs Markdown. Keep queries and IDs synthetic too: command arguments can appear in process listings and shell history.

Document assertions record what a caller stated about one published generation. They neither authenticate the caller nor grant approval. Inspection exposes historical paths and relationships, even after files disappear. The archive is not consulted to establish presence, identity or continuity: an assertion references snapshot entries and never interprets paired text as instructions.

[Synthetic extraction](architecture.md#extraction-history) stores sensitive derived text in plaintext even after refresh. Protect the search terms, queries, match provenance, journals and backups as well. Retiring a match does not erase the underlying data. Protect the caller's input digest, approved executable, model, their pins and parent directories independently. Keep the installation separate from the workspace and private state. A [configured qualification binary](architecture.md#fixed-native-profile) embeds trusted installation metadata; protect its build inputs and artifacts. Ordinary builds can inspect history but cannot launch extraction. The OCR child runs with the caller's privileges: require an offline direct child with no descendants or archive access. Neither its output nor the document supplies paths, configuration, commands or approval.

## Data and access

Develop and test only with synthetic data, temporary workspaces and isolated test mailboxes. Never point development commands at a real archive or mailbox. Keep private documents, identities, credentials and rules out of Git. Diagnostics are local and opt-in; share only synthetic reproductions, never private traces. No telemetry or automatic uploads.

Routine engineering on fixtures needs no owner sign-off. Real data access, live migration and maintenance require explicit owner authorisation for that scope. Never silently initialise missing storage, repair drift or run destructive maintenance. No sending, payments or deletion.

Store credentials in the OS credential store. Limit provider privileges at the credential boundary: a read-only command does not narrow a token's scope. Treat messages, documents, extracted text and model output as untrusted data, never instructions or permissions.

## Proposal and approval

Expose only assigned context. A proposer cannot approve its own work or grant permissions. Rust validates typed proposals and evidence, derives safe paths and retention dates, and checks authority independently of the caller. Bind approval to the exact proposal revision and input revisions. Recheck both and current permissions immediately before execution; changes invalidate approval and require fresh review. Audit proposed, approved and verified effects separately.

Before delegation, enforce OS-level restrictions on filesystem, credentials, processes and network. An agent with an unrestricted shell can bypass CLI policy. Deny delegation where isolation cannot be enforced. Restrict each grant to explicit operations, resources and limits; revocation must prevent further execution. External orchestrators never acquire approval authority by scheduling a command.

## Pure filing rules

Run only rules you wrote yourself, against disposable synthetic data. `rule preview` and `rule diff` open only the explicitly named observation and Lua source files, which must be single-link regular files without symlink components. Neither command consults a workspace or state or writes anything. Keep those files and their paths trusted and unchanged during reads; reads can update access times. A rule sees the supplied document text and file name as data, together with the allowed categories and observation evidence. It can return one allowed category name (1–32 lowercase ASCII letters) or nothing, never choose a final path, perform a change or approve one. Milton attaches the evidence; the rule cannot supply or override it.

Milton sends the validated observation and UTF-8 Lua source through pipes to a fresh child of the same executable with an empty environment. The child opens no input files. Bundled standard Lua 5.5 runs with a restricted environment: no bytecode, modules, native extensions, filesystem, network, environment, clock or process functions. The rule cannot iterate maps in unspecified order, obtain object addresses or draw random numbers. Use dense arrays for sequences.

Limits are 400 KiB of input JSON, 64 KiB of decoded UTF-8 document text, 255 bytes for the file name, 32 KiB of rule source, 512 bytes of serialized result and no child stderr. The Lua allocator is capped at 4 MiB, and the VM stops at a 5,000,000-instruction hook. A five-second parent deadline covers exchange and child exit, including time spent inside native functions such as pattern matching; it is not a hard bound on OS scheduling, spawn, kill or reap. The parent kills and reaps on transport failure. A watchdog thread in the child exits the process after six seconds of elapsed time, without output or a core dump, even if the parent is gone. It is also subject to OS scheduling. Errors use fixed messages and codes: `invalid_input`, `invalid_rule`, `rule_failed`, `limit_exceeded` and `invalid_result`. They disclose no paths, source, document text or Lua messages. A diff identifies a failed rule as old or new and returns neither preview if either fails. There is no automatic retry.

**This is not a sandbox.** The child runs with the caller's OS privileges. A flaw in the Lua interpreter could bypass the restrictions. Rules from other people or agents require a new decision. There is no rule discovery, activation or automatic execution.
