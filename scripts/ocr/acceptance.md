# Isolated CLI rehearsal

From the repository root, with the locked Rust dependencies already cached and Python linked to SQLite 3.43 or newer with FTS5 (for `contentless_delete`):

```sh
python3 -IB scripts/ocr/acceptance.py check
```

This is the only entry point. It builds one ordinary debug Milton CLI offline in a fresh target directory with a temporary descriptor. A generated Rust double matches the complete P5 bytes and prints predetermined text. It checks launcher argument and environment construction for both systems and rejects invalid roots and pre-existing launchers without executing them. No real OCR, package provisioning, workflow outputs or release changes. The measured double pins are for this self-check only; **this cannot qualify a runner**.

Each pixel case gets a new verified workspace with the same paths, paired Markdown and unrelated bytes. The harness checks the sidecar witness, both negative queries, missing-model failure, refusal of implicit retry, explicit linked success and exact search provenance. It checks that the failed row has NULL text immediately and at every later checkpoint. It compares private text by attempt ID through a read-only SQLite connection, normalizing CRLF and trimming outer ASCII space, tab, LF and form feed as in the direct probe. No transcript is logged.

With the engine absent, the harness opens the existing disposable database for one write: `DELETE FROM extraction_terms`. It closes the connection and requires the extraction hit to disappear, return with the same provenance after `index rebuild`, then disappear again after unchanged refresh. Every checkpoint checks history, the store witness, the sidecar hit, the full tree, held-open original identity, baseline and doctor report. A negative control substitutes `index status` for rebuild: the same schema report must not suffice.

The harness drains CLI stdout and stderr together under a 20-second deadline, rejecting either stream above 64 KiB during capture and duplicate JSON keys at any depth. Generated commands exercise duplicate top-level and nested keys and one byte over the limit on each stream. This does not test concurrent substitution, real recognition or isolation.

## Deferred hosted contract — not connected

Wait for the independent [direct probe](README.md) to pass before integration. Keep its three four-match receipts. Only after review, on the same approved disposable runners and revision, separately:

- Use the probe's authenticated archive-member and English pins, full runtime admission and native checks before and after the CLI cases. `descriptor` additionally checks the adapter's actual 64 MiB per-member limit. Never use `check` or measured double pins. Prepare locked build dependencies before the offline phase.
- The unconnected `hosted()` calls `probe.runner()` first and requires a canonical, owner-only 0700 root. It builds once per target and compiles a separate `offline-cli` with the fixed Milton path. Every invocation shares the direct launcher's inherited network denial, denial probe and 1 MiB file limit. Only the direct build enables loader tracing. The CLI build passes no environment to Milton and takes no program argument. Success requires empty stderr; failure requires exactly one compact expected JSON error line. A clean environment is not isolation. None of these launcher properties has been verified by hosted execution yet.
- Only after both cases and final admission succeed, use `receipt` with the native label from `probe.runner()` and the ordered completed hashes from `cases`. Require job success and the exact separate `require_matrix` outputs `cli_intel=2`, `cli_arm=2`, `cli_apple=2`. A missing target, skipped job, duplicate raster or partial count is not evidence. The self-check tests this format in memory only. Record the reviewed SHA and run URL with the direct evidence, never the temporary store or process streams.
