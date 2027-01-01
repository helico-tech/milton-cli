# Offline OCR and a pixels-only fixture

**Research scope:** this note proposed a native Tesseract 5 rehearsal with pinned English `tessdata_fast` and generated single-page binary PGM images. No engine or model was retrieved or executed for this research. The separate [hosted qualification](../../scripts/ocr/README.md#what-counts) covers two fixed synthetic P5 images and debug qualification builds only, not ordinary builds or live use.

## Candidate and evidence

Tesseract is a headless C++ CLI using Leptonica for image input. The [5.5.6 manual][manual-mac] and [5.3.4 manual][manual-linux] document image bytes on `stdin`, default plain-text output on `stdout`, a selected local model directory, explicit DPI, LSTM-only mode (`--oem 1`) and single-line segmentation (`--psm 7`). The upstream [input formats][formats] list PNM without an extra codec library beyond Leptonica; Leptonica's [reader][lept-reader] handles PGM. This does not qualify every format supported by the installed engine. Start with one bounded 8-bit P5 image; no PDFs, multipage inputs, image lists, URL input, preprocessing or other languages. The [Tesseract engine][engine-license] and [tessdata_fast models][model-license] use Apache-2.0; Leptonica uses [BSD-2-Clause][lept-license]. Review notices and the licenses of the actual dependency set before redistribution; do not bundle anything for this rehearsal.

| Native target | Published availability, not a runtime test |
| --- | --- |
| macOS ARM64 (`macos-15`) | [Homebrew's formula][brew] publishes a 5.5.6 `arm64_sequoia` bottle and packages `eng` and `osd`. The formula records separate SHA-256 values for the bottle and the source archive fetched by tag `5.5.6`. The [upstream commit][engine-mac] is the commit that tag resolves to, not a digest recorded in the formula. |
| GNU/Linux ARM64 (`ubuntu-24.04-arm`) | Ubuntu Noble lists native `arm64` [`tesseract-ocr`][ubuntu-engine] and [`libtesseract5`][ubuntu-lib] at `5.3.4-1build5` ([source publication][ubuntu-source], based on upstream [5.3.4][engine-linux]). Ubuntu's [`tesseract-ocr-eng`][ubuntu-eng] is architecture-independent (`all`, `1:4.1.0-2`). |
| GNU/Linux x86-64 (`ubuntu-24.04`) | The same Noble records list native `amd64` engine and library builds and the same `all` language package. |

Availability is a snapshot of publisher metadata, not proof of installation, runner inventory, ABI compatibility on other distributions or identical builds. The runner labels and architectures are documented by [GitHub][runners]. Homebrew also publishes `arm64_linux` and `x86_64_linux` bottles in the cited formula; using Homebrew everywhere is an option if already provisioned, not a reason to add it to the Ubuntu jobs. Prefer the native packages in the table: use an owner-approved preprovisioned runner or a dedicated, approved provisioning step with verified package sources and pinned revisions. A source build with pinned toolchain and dependency closure is possible per the [upstream build guide][build], but adds work without removing the need for native evidence. Don't rely on an engine incidentally present on `PATH`, or on rolling package names, labels or tags as pins.

Use the same model bytes across targets: `tessdata_fast` tag `4.1.0`, [commit `65727574dfcd264acbb0c3e07860e4e9e9b22185`][model-release], `eng.traineddata`. The pinned Homebrew formula declares SHA-256 `7d4322bd2a7749724879683fc3912cb542f19906c83bcc1a52132556427170b2` for that upstream resource; this is publisher evidence, not a locally measured digest. After approval, measure the installed file and match the expected digest; the Ubuntu package label alone doesn't establish byte equality. If packaged bytes differ, stop or separately provision the approved upstream bytes into the protected model directory; do not accept whatever was found. Upstream [model documentation][model-docs] distinguishes the fast integer, LSTM-only set from the legacy-capable models.

Before qualifying a target, record the native architecture, package build and artifact evidence, absolute resolved executable, executable digest, and `--version` output. Upstream [version code][version-src] reports the engine and linked image-library versions, including Leptonica; neither that output nor `--list-langs` pins the actual model, executable or loaded libraries. Protect those inputs and the dynamic library closure from substitution (including loader environment); keep a reviewed provisioning manifest with the package revisions for that closure. Compare the observed adapter and engine executable digests and selected model digest to independently approved values, not hashes first learned from the execution being attested. Record in each attempt the adapter revision/digest, engine build/digest, model revision/digest, fixed invocation profile, selected current source observation, and digest of the bytes actually delivered. Digests identify bytes, not identity, safety or approval.

## Invocation and trust

The proposed argument vector, shown as a shell illustration only, is:

```sh
/approved/bin/tesseract stdin stdout --tessdata-dir /approved/model -l eng --oem 1 --psm 7 --dpi 300
```

The adapter launches directly, not through a shell, with fixed trusted paths and options, private scratch working directory, `LC_ALL=C`, `OMP_THREAD_LIMIT=1`, and no inherited credentials or model/loader overrides. The thread setting applies to OpenMP builds per the manuals; it is not a deadline or memory limit. Neither the child arguments nor its working directory contains the scan path, search token or expectation. Milton reads through the verified archive, validates byte and dimension bounds before spawn, checks the complete single-image P5 header and exact raster length (no trailing bytes), and passes only those bytes. **`stdin` is not a sandbox:** the [upstream input code][engine-input] can fall back to treating unrecognized input as a filename list, and URL input is available in curl-enabled builds. Reject non-P5 input before it reaches the engine; do not test failure by piping arbitrary text to it.

Bound input and decoded size, concurrent stdout/stderr reads, output size and elapsed time. Terminate and reap on timeout or cap breach; publish nothing on nonzero exit, incomplete output or invalid UTF-8. Use a sanitized error code, not engine stderr, extracted text, tokens or local paths in logs. Deny network and archive/state access to the child using a verified execution boundary; make only approved code, libraries and model data readable and give it no writable location beyond private scratch if needed. No-network operation of the normal invocation is not evidence that the process cannot access the network. A native containment mechanism and resource limits (including memory and descendant handling) still need qualification. Do not treat an untrusted executable as safe because it uses pipes. OCR-derived text, histories, search terms and backups are sensitive private state, not instructions, authoritative Markdown, or permission to write or file anything; see [architecture](../architecture.md) and [security](../security.md).

For deterministic assertions, pin the engine, native libraries, model, input bytes, locale, DPI and layout per target. Repeat the real evaluation; compare a strictly decoded, bounded UTF-8 result after a specified normalization (normalize CRLF and strip only surrounding ASCII space, tab, LF and form feed for this fixture). Require an exact expected token, not a fuzzy match, substring, or a reference generated by OCR. The cited manuals specify invocation, not byte-identical text across versions, processors or library builds. Assert semantic JSON fields and exact search classifications; compare minted IDs for continuity within a run, not to hardcoded values or across runs. Don't gate on raw stderr, timing or physical identities being identical across hosts.

## Candidate raster, generated without fonts or codecs

The [Netpbm PGM specification][pgm] defines the minimal `P5` subset: ASCII magic, dimensions and maxval, then raw samples ordered by row. The recipe is self-contained Python 3 standard library for the test harness only; it creates no files by itself. Use `raster("PAPER")` as `scan.pgm` and `raster("WATER")` as a separate same-shape control. Keep the token and oracle on the harness side, not in the child's inputs or environment. Fixed-sized rows, original bitmap glyphs and integer nearest-neighbor scaling avoid dependence on fonts, codecs, compression, time and host locale.

```python
GLYPHS = {
    "A": ("01110", "11011", "11011", "11111", "11011", "11011", "11011"),
    "E": ("11111", "11000", "11000", "11110", "11000", "11000", "11111"),
    "P": ("11110", "11011", "11011", "11110", "11000", "11000", "11000"),
    "R": ("11110", "11011", "11011", "11110", "11010", "11011", "11011"),
    "T": ("11111", "00100", "00100", "00100", "00100", "00100", "00100"),
    "W": ("10001", "10001", "10001", "10101", "10101", "11011", "10001"),
}


def raster(word):
    assert len(word) == 5
    scale, border = 8, 24
    width, height = (5 * 5 + 2 * 4) * scale + 2 * border, 7 * scale + 2 * border
    white = b"\xff" * width
    rows = [white] * border
    for y in range(7):
        pattern = "00".join(GLYPHS[ch][y] for ch in word)
        ink = b"".join((b"\x00" if bit == "1" else b"\xff") * scale for bit in pattern)
        rows.extend([b"\xff" * border + ink + b"\xff" * border] * scale)
    rows.extend([white] * border)
    return f"P5\n{width} {height}\n255\n".encode("ascii") + b"".join(rows)
```

Both files have header `P5\n312 104\n255\n`, then 32,448 bytes of `0x00`/`0xff` pixels (32,463 bytes total). Independently parse and check the exact header, sample count and values, pinned SHA-256s below, repeated identical generation and no trailing data. Both whole files must lack either ASCII token, case-insensitively. Check both tokens independently against all workspace-relative paths, sidecars and other fixture data visible to Milton before OCR (no embedded transcript or accidental metadata match). The alternate raster changes only pixels, with the same neutral basename, sidecar bytes and configuration in a fresh control workspace. Qualification must verify both candidate words are actually read by the approved real engine; deterministic bytes alone do not prove legibility.

| Raster | SHA-256 |
| --- | --- |
| `PAPER` | `20c7ed4456fb878edbe9b30d4bbe24b42613406ab7ba731a8d2202cdc3a2fa50` |
| `WATER` | `676fc25a287c5e0d5b32bfdcb341957c7746f1d09184cf0205130d2209e54a5f` |

Local fixture evidence (macOS ARM64): two independent Python processes produced identical bytes for each variant and different bytes between variants. A separate parser checked header, size, pixel values, white margins and absence of either literal token. `file` identified both as raw 312 × 104 Netpbm greymaps and `shasum -a 256` produced the table above. No generated files were retained.

## CI rehearsal design

Use one compiled debug qualification build of Milton in a required step on each target, with only generated disposable verified workspaces and private state. A missing/wrong-architecture engine, unapproved build/model, absent runner, missing assertions or skipped/zero-test receipt is a failing gate; no fallback to simulated output. Keep fixture generation, fixed expected tokens, and structured assertions outside the adapter. Use the same reviewed real adapter and engine for qualification as the synthetic CLI workflow, with no test-only path that directly writes OCR state.

1. Capture the compiled CLI baseline and pin the open original's file identity before doing any OCR. Independently check the generator, prove neither token is indexed after ordinary refresh, and include a separate path or sidecar witness term to prove ordinary search works. No OCR hits or derived provenance should exist yet.
2. On the explicit current original, use a controlled unavailable-model failure (one isolated provisioning control, no mutation to the archive). Once the source is selected and an attempt is recorded, missing approved model bytes must give a sanitized failed attempt and no OCR hit. Restore the **same approved** model bytes outside the workspace and explicitly retry the same source observation. The successful retry must be a distinct linked attempt, preserve the first status, pin the actual input digest and approved revisions, and publish exactly one distinct OCR hit for `PAPER` with correct provenance and no path or sidecar match. The intentional absence must not satisfy the successful provisioning/engine-execution gate. Test doubles can cover nonzero engine exit, hangs and invalid/excess output without weakening real provisioning or input validation.
3. Run the same real OCR/search path on the `WATER` control; require its OCR hit and no `PAPER` hit. Independently exercise the approved engine directly on both generated rasters in the same execution boundary; compare normalized output with the fixed oracle, not text from Milton. Repeat the engine probe to detect output drift. This distinguishes misrecognition from indexing failure and catches an adapter that always emits the positive token. Exercise a no-op executable in a separate negative admission/control check: exit zero or an echoed version is not proof of an OCR run.
4. Check rebuild returns the same results/provenance without an OCR launch (use protected launch evidence or a deliberately unavailable adapter during rebuild). Only after preservation checks, exercise stale retirement on the separate disposable control: intentionally change the source outside Milton, refresh, require stale OCR hits to disappear and history to remain without inferring identity. At the failure, retry and rebuild checkpoints, compare source **and** sidecar bytes and entries against the baseline, run compiled `doctor` and assert a clean structured report, and separately compare the live original to its held-open device/inode. A clean `doctor` alone can pass identical-byte replacement. Check refusal and atomicity for stale selection, changed bytes, conflicting state and unverified storage.

A receipt should show that independent structured assertions ran for the target/revision, including failure, retry, real recognition, alternate pixels and preservation. Report only synthetic evidence and provisioning revisions, not process dumps or captured streams. No upload of fixtures or derived state is required. Test doubles are for Milton's behaviour and cannot fulfill the OCR receipt or establish trust in runtime executables or models.

**Scope and limits.** This research does not authorise installation, model retrieval, redistribution or live-data access. Review provisioning sources, revisions and the execution boundary before changing the CI rehearsal. Separate provisioning from offline execution and stop if any pin or boundary cannot be verified. This document does not establish native compatibility, model integrity, recognition accuracy or network isolation.

[manual-mac]: https://github.com/tesseract-ocr/tesseract/blob/fd17c671c51d6f752f5497345b8cd789297042a6/doc/tesseract.1.asc
[manual-linux]: https://github.com/tesseract-ocr/tesseract/blob/8ee020e14cf5be4e3f0e9beb09b6b050a1871854/doc/tesseract.1.asc
[formats]: https://tesseract-ocr.github.io/tessdoc/InputFormats.html
[lept-reader]: https://github.com/DanBloomberg/leptonica/blob/1.82.0/src/readfile.c
[lept-license]: https://github.com/DanBloomberg/leptonica/blob/1.82.0/leptonica-license.txt
[engine-license]: https://github.com/tesseract-ocr/tesseract/blob/fd17c671c51d6f752f5497345b8cd789297042a6/LICENSE
[model-license]: https://github.com/tesseract-ocr/tessdata_fast/blob/65727574dfcd264acbb0c3e07860e4e9e9b22185/LICENSE
[brew]: https://github.com/Homebrew/homebrew-core/blob/1e188d89938e9dc33297c473ce68b7de53f9f30b/Formula/t/tesseract.rb
[engine-mac]: https://github.com/tesseract-ocr/tesseract/commit/fd17c671c51d6f752f5497345b8cd789297042a6
[engine-linux]: https://github.com/tesseract-ocr/tesseract/commit/8ee020e14cf5be4e3f0e9beb09b6b050a1871854
[ubuntu-engine]: https://packages.ubuntu.com/noble/tesseract-ocr
[ubuntu-lib]: https://packages.ubuntu.com/noble/libtesseract5
[ubuntu-source]: https://launchpad.net/ubuntu/+source/tesseract/5.3.4-1build5
[ubuntu-eng]: https://packages.ubuntu.com/noble/tesseract-ocr-eng
[runners]: https://docs.github.com/en/actions/reference/runners/github-hosted-runners
[build]: https://tesseract-ocr.github.io/tessdoc/Compiling.html
[model-release]: https://github.com/tesseract-ocr/tessdata_fast/tree/65727574dfcd264acbb0c3e07860e4e9e9b22185
[model-docs]: https://tesseract-ocr.github.io/tessdoc/Data-Files.html
[version-src]: https://github.com/tesseract-ocr/tesseract/blob/fd17c671c51d6f752f5497345b8cd789297042a6/src/tesseract.cpp
[engine-input]: https://github.com/tesseract-ocr/tesseract/blob/fd17c671c51d6f752f5497345b8cd789297042a6/src/api/baseapi.cpp#L1116-L1220
[pgm]: https://netpbm.sourceforge.net/doc/pgm.html
