# Third-party dependencies

This repository distributes Milton source, not vendored crates, compiled binaries, OCR engines or language models. The [Apache License 2.0](LICENSE) applies to Milton, not to third-party components.

[Cargo.lock](Cargo.lock) records the exact crates and checksums. Cargo downloads them separately. Run `cargo metadata --locked --format-version 1` to inspect each package's version, source, licence expression and manifest path. Consult the licence and notice files in each upstream distribution for the applicable terms. The `bundled` feature of `rusqlite` builds [SQLite](https://www.sqlite.org/copyright.html) through `libsqlite3-sys`. The `lua55` and `vendored` features of `mlua` (MIT) build standard [Lua 5.5.1](https://www.lua.org/license.html) (MIT) through `mlua-sys` and `lua-src` (both MIT). The vendored build also resolves `luajit-src` as a build dependency; it does not compile or link LuaJIT into Milton.

Local EML inspection uses `mail-parser` (Apache-2.0 OR MIT), including its `full_encoding` support for legacy multibyte charsets via `encoding_rs` ((Apache-2.0 OR MIT) AND BSD-3-Clause). `encodify` (Apache-2.0 OR MIT), also used by the parser, supplies strict base64 decoding. Added transitive dependencies also include `hashify`, `simdutf8`, `core_detect`, `multiversion_no_op` and `rustversion` (all dual Apache-2.0/MIT).

Before distributing binaries, review the actual linked components for each target, including native dependencies and the Rust runtime, and include all required licence texts, notices and attributions. This source inventory is not a binary notice bundle.
