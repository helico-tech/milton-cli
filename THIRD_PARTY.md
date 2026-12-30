# Third-party dependencies

This repository distributes Milton source, not vendored crates, compiled binaries, OCR engines or language models. The [Apache License 2.0](LICENSE) applies to Milton, not to third-party components.

[Cargo.lock](Cargo.lock) records the exact crates and checksums. Cargo downloads them separately. Run `cargo metadata --locked --format-version 1` to inspect each package's version, source, licence expression and manifest path. Consult the licence and notice files in each upstream distribution for the applicable terms. The `bundled` feature of `rusqlite` builds [SQLite](https://www.sqlite.org/copyright.html) through `libsqlite3-sys`.

Before distributing binaries, review the actual linked components for each target, including native dependencies and the Rust runtime, and include all required licence texts, notices and attributions. This source inventory is not a binary notice bundle.
