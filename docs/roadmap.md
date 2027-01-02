# Milton roadmap

See the [README](../README.md) for working commands. The outcomes and release tests below describe milestone targets, not a list of shipped features. Use synthetic fixtures throughout. Passing a milestone never authorises live access, migration or maintenance; see [owner gates](security.md#data-and-access).

## 0.0 — Development foundation

Make contribution and verification reproducible. **Exit:** a clean checkout runs the documented bootstrap in a temporary directory; CI runs the README format, lint and locked test checks. Documentation distinguishes working commands from plans and records vocabulary, boundaries and decisions.

## 0.1 — Read-only discovery

Show what is on disk without adopting or changing it. **Exit:** exercise `milton docs inventory <workspace> --json` through public interfaces:

- Use a nested, non-English synthetic layout with an explicitly configured workspace-relative archive root. Pair `jaar/nota.pdf` with `jaar/nota.pdf.md`; report a different file without a sidecar and an orphan sidecar separately.
- Return stable relative paths in sorted order. Two runs produce identical JSON regardless of creation order. Compare all input bytes and directory entries before and after.
- Fail without creating anything for absent configuration, missing or non-directory roots, absolute paths, escapes and roots reached through symlinks. Skip file and directory symlinks inside the tree, including an escaping link and a cycle.
- No database, OCR, helper preparation, mail access or writes. Test failures as nonzero exits with structured `--json` errors.

## 0.2 — Identity and indexed search

Find records across runs. **Exit:** verify workspace and storage identities, migrate local SQLite under a single-writer guard and reject competing writers. Reindex twice and rebuild FTS5 with stable record IDs, equivalent results and intact provenance. Distinguish copies, representations and logical documents.

## 0.3 — Integrity

Explain discrepancies without fixing them. **Exit:** read-only `doctor` distinguishes changed bytes, human metadata edits and missing files from a disconnected or substituted root. Verify no repair, replacement storage or inferred loss. Restore a consistent snapshot from an independent backup and check files and operational records.

## 0.4 — Recovery before filing

Make the first controlled archive mutation: change one synthetic sidecar. **Exit:** kill the process between intent, staging, publication and completion. Inspect, explicitly resume without duplication and demonstrate compensating rollback to the prior bytes. An intervening edit stops compensation; the original never changes.

## 0.5 — Extraction and OCR

Make scans searchable through external adapters. **Exit:** prove a derived result links to its source and adapter revision, a failed extraction is visible and retryable, and neither path modifies the original.

## 0.6 — Rule evaluation

Preview versioned proposals from owner-written Lua in a restricted child, not an OS sandbox. **Exit:** repeat fixture evaluations deterministically, diff two revisions in dry-run mode and reject external dependencies, forbidden access, excessive resource use and malformed proposals without mutation.

## 0.7 — Supervised filing

Review evidence and approve an exact filing plan. **Exit:** apply an approved synthetic changeset once, verify audit history and rollback, and reject self-approval, changed inputs, stale proposals and destination conflicts. Preserve human notes. Keep [discovery read-only](architecture.md#integration-constraints) even when a filing tool is available.

## 0.8 — Mail intake

Import EML and read from provider adapters without changing mailboxes. **Exit:** test a forwarded duplicate, two attachments, an inline image, a disconnected disk and an interrupted retry. Preserve every source link and attachment byte without duplicate filing, lost messages or altered unread flags.

## 0.9 — Administrative work

Connect parties, correspondence, obligations, tasks and expectations, with optional cases. **Exit:** complete the [accountant scenario](vision.md#a-useful-end-to-end-test) from a body-only request to a reviewable package. Distinguish the draft, exact approval and matching imported message without sending mail. See the [synthetic example](../README.md#track-synthetic-administrative-work). Also track a standalone task without a case. Financial documents are in scope; finance is not.

## 0.10 — Real documents

The current `index read` uses locally installed document tools. New indexes start with the full schema, and filing rules can use retained text and paired notes.

Read and find text in ordinary archived PDFs, scans and photos. **Exit:** a word that occurs only in a scanned PDF or photo is found with the real tools on macOS and Linux; failures are visible and can be retried; an archive on an external drive works after reconnection; no original changes.

## 1.0 — Bounded delegation

Let external orchestrators handle assigned work within explicit grants. **Exit:** demonstrate OS-enforced isolation, a permitted job with verified audit evidence, and denied out-of-scope, revoked, stale and self-approved requests. Fail closed without isolation. No sending, payments or deletion.
