# Bundled SQLite and FTS5 qualification

Experiment for indexed search. Bundled SQLite passed this local probe. This is not a storage design or a qualification of Milton's future write path. The probe creates only a disposable database; the paths and text below are literals, not files read from an archive.

## Results

- **Build:** native `aarch64-apple-darwin`, macOS 27.3, internal APFS; `rustc` and Cargo 1.100.1, Apple clang 21.0.0. `rusqlite` 0.44.0 with `bundled` resolved `libsqlite3-sys` 0.41.0. The running binary reported SQLite 3.55.0, `ENABLE_FTS5=1` and `journal_mode=delete`. `otool -L target/debug/probe` listed only `libSystem`, not a dynamic system SQLite. The upstream [feature definition](https://docs.rs/crate/rusqlite/0.44.0/features#bundled) enables the bundled build, whose [build script](https://docs.rs/crate/libsqlite3-sys/0.41.0/source/build.rs) enables FTS5.
- **Matching and order:** `FACTURE`, `ECOLE`, `ÉCOLE` and `reunion` each returned `syn-a` (`Privé/a.md`) then `syn-z` (`Privé/z.md`), both with BM25 `-9.513513513513513e-7`. Those rows have identical indexed titles and bodies, and `syn-z` was inserted first. `uberweisung` returned `syn-m` (`Archiv/m.md`); `Privé` and `absent` returned no hits. The paths in the output come from the source records, not from indexed path text. The [Unicode61 tokenizer](https://sqlite.org/fts5.html#unicode61_tokenizer) folds case and, with `remove_diacritics 2`, strips Latin-script diacritics. [FTS5 BM25](https://sqlite.org/fts5.html#the_bm25_function) sorts better matches first with ascending scores; adding the unique source ID with `COLLATE BINARY` resolves equal scores without using insertion order.
- **Rebuild:** dropped and repopulated only the FTS table inside one transaction, using the existing source rows. After closing and reopening the file, the probe compared all seven ordered result lists (IDs, provenance paths and numeric scores) and all three source records (rowids, IDs, paths, titles and text). All were equal. This exercises transactional replacement of a derived table, not FTS5's special `rebuild` command.
- **Contention and interruption:** the child began a write transaction, created a table, inserted a row, changed one source row, set `user_version=2`, then [flushed dirty pages](https://sqlite.org/c3ref/db_cacheflush.html) and signalled readiness over stdout without committing. With zero busy timeout, the parent got `SQLITE_BUSY` (5) at its own `BEGIN IMMEDIATE` in 9.208, 9.875 and 5.209 µs across three fresh databases. The delay is measured only around the `BEGIN` call, not process startup; the assertion allows up to two seconds for scheduling noise. The uncommitted source marker was present in the database file before the child received `SIGKILL`. After the child died, a new connection found `user_version=1`, no new table, `integrity_check=ok`, unchanged source rows and ordered hits, and could acquire a new write transaction. See the upstream [transaction rules](https://sqlite.org/lang_transaction.html#deferred_immediate_and_exclusive_transactions), [busy timeout](https://sqlite.org/c3ref/busy_timeout.html), [rollback journal recovery](https://sqlite.org/lockingv3.html#hot_journals) and [PRAGMAs](https://sqlite.org/pragma.html#pragma_user_version).

## Recommendations and limits

- Use bundled `rusqlite` as planned and exercise a real `MATCH` in platform tests. Start with explicit `unicode61 remove_diacritics 2` if accent-insensitive matching is desired. This is token matching, not language-specific stemming, transliteration or proof of good search quality. Specify how user text becomes a [MATCH expression](https://sqlite.org/fts5.html#full_text_query_syntax); binding a parameter avoids SQL interpolation but does not make FTS query syntax literal. Keep an explicit stable ID tie-breaker; do not make exact BM25 values a public contract.
- Keep source rows and provenance outside FTS, rebuild only derived data in one write transaction and compare ordered hits after reopen. This probe does not choose a product schema, test path indexing, parse Markdown, or test interrupted FTS rebuild, source discovery, reindexing at scale or concurrent readers.
- For a fail-fast SQLite writer, set the busy timeout to zero explicitly and use `BEGIN IMMEDIATE`. Apply each ordered migration's SQL and its version update in the same transaction. SQLite coordinates cooperating connections on the same local database while the write transaction is active. It does not guard config or archive bytes, root identity or replacement, filesystem operations before or after a transaction, or writers that do not participate in SQLite locking. It cannot atomically commit those effects with SQL. Keep separate workspace writer coordination, binding verification and recovery as required by [ADR 0002](../adr/0002-recover-across-storage-boundaries.md); this experiment does not establish them.
- Only local macOS arm64/APFS was exercised. Native GNU/Linux arm64 and x86_64 evidence is unavailable in this run; repeat the probe there before claiming support. No WAL, network/removable filesystems, power loss, every possible crash point, or previously initialized but missing or substituted databases were qualified. Process termination before commit is not a power-loss test. The experiment does not change product code or dependencies.

## Reproduce

From the repository root, run in a POSIX shell with Cargo, a native C toolchain, crates.io access, and a local temporary directory outside the repository. This extracts the probe below to an isolated Cargo project and puts its three fresh database files in a sibling temporary directory. The two SQLite crates are pinned to the tested versions; other transitive crates are resolved by Cargo. The child process is started by the probe itself; do not supply a workspace or database of your own.

```sh
set -e
scratch=$(mktemp -d "${TMPDIR:-/tmp}/milton-sqlite-qualification.XXXXXXXX")
mkdir "$scratch/db"
cargo new --edition 2024 --vcs none "$scratch/probe"
awk '/^```rust$/ { source=1; next } source && /^```$/ { exit } source' \
    docs/research/sqlite.md > "$scratch/probe/src/main.rs"
cd "$scratch/probe"
cargo add 'rusqlite@=0.44.0' --features bundled
cargo update -p libsqlite3-sys --precise 0.41.0
cargo tree --locked -i libsqlite3-sys
for n in 1 2 3; do
    cargo run --quiet --locked -- "$scratch/db/probe-$n.sqlite3"
done
```

Expect three successful exits, each printing the FTS5 flag, seven result lists, rebuild equivalence, the marker observation, `SQLITE_BUSY (5)` and the rollback result above. The busy timings will vary. To discard the probe afterwards, leave the temp project and remove the generated `$scratch` directory.

```rust
use rusqlite::{Connection, Error, ErrorCode, OpenFlags};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::process::ExitStatusExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const BUILD: &str = "
    CREATE VIRTUAL TABLE search USING fts5(title, body,
        tokenize = 'unicode61 remove_diacritics 2');
    INSERT INTO search(rowid, title, body) SELECT rowid, title, body FROM source;
";
const CASES: &[(&str, &[&str])] = &[
    ("FACTURE", &["syn-a", "syn-z"]),
    ("ECOLE", &["syn-a", "syn-z"]),
    ("ÉCOLE", &["syn-a", "syn-z"]),
    ("reunion", &["syn-a", "syn-z"]),
    ("uberweisung", &["syn-m"]),
    ("Privé", &[]), // provenance is not indexed in this probe
    ("absent", &[]),
];
type Source = (i64, String, String, String, String);
type Hits = Vec<(String, String, f64)>;

fn open_existing(path: &Path) -> Connection {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    db.busy_timeout(Duration::ZERO).unwrap();
    db
}

fn sources(db: &Connection) -> Vec<Source> {
    db.prepare("SELECT rowid, id, path, title, body FROM source ORDER BY id COLLATE BINARY")
        .unwrap()
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn search(db: &Connection) -> Vec<Hits> {
    let mut stmt = db
        .prepare(
            "
        SELECT source.id, source.path, bm25(search) AS score
        FROM search JOIN source ON source.rowid = search.rowid
        WHERE search MATCH ?1 ORDER BY score, source.id COLLATE BINARY
    ",
        )
        .unwrap();
    CASES
        .iter()
        .map(|(term, ids)| {
            let hits: Hits = stmt
                .query_map([term], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            let actual: Vec<_> = hits.iter().map(|hit| hit.0.as_str()).collect();
            assert_eq!(&actual, ids, "query {term}");
            if hits.len() == 2 {
                assert_eq!(hits[0].2, hits[1].2, "fixture must tie on score");
            }
            hits
        })
        .collect()
}

fn hold_migration(path: &Path) {
    let db = open_existing(path);
    db.execute_batch(
        "
        BEGIN IMMEDIATE;
        CREATE TABLE migration_probe (value TEXT NOT NULL);
        INSERT INTO migration_probe VALUES ('uncommitted');
        UPDATE source SET body = 'synthetic-rollback-marker' WHERE id = 'syn-z';
        PRAGMA user_version = 2;
    ",
    )
    .unwrap();
    db.cache_flush().unwrap(); // force dirty pages to the file before SIGKILL
    println!("ready");
    std::io::stdout().flush().unwrap();
    // Keep the transaction open until killed; EOF also releases it if the parent exits.
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

fn main() {
    let args: Vec<_> = env::args_os().collect();
    let path = Path::new(&args[1]);
    if args.get(2).is_some_and(|mode| mode == "hold") {
        hold_migration(path);
        return;
    }
    let db = Connection::open(path).unwrap();
    let version: String = db
        .query_row("SELECT sqlite_version()", [], |r| r.get(0))
        .unwrap();
    let mode: String = db
        .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
        .unwrap();
    let fts5: i64 = db
        .query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!((mode.as_str(), fts5), ("delete", 1));
    println!("SQLite {version}, journal_mode={mode}, ENABLE_FTS5={fts5}");
    db.execute_batch(
        "
        BEGIN IMMEDIATE;
        CREATE TABLE source (id TEXT NOT NULL UNIQUE, path TEXT NOT NULL,
            title TEXT NOT NULL, body TEXT NOT NULL);
        INSERT INTO source VALUES
            ('syn-z', 'Privé/z.md', 'Facture', 'École réunion'),
            ('syn-a', 'Privé/a.md', 'Facture', 'École réunion'),
            ('syn-m', 'Archiv/m.md', 'Beleg', 'Überweisung');
        PRAGMA user_version = 1;
    ",
    )
    .unwrap();
    db.execute_batch(BUILD).unwrap();
    db.execute_batch("COMMIT").unwrap();
    let before = sources(&db);
    assert_eq!(before.len(), 3);
    assert!(before[0].0 > before[2].0); // syn-a was inserted after syn-z
    let hits = search(&db);
    for ((term, _), result) in CASES.iter().zip(&hits) {
        println!("{term}: {result:?}");
    }
    db.execute_batch("BEGIN IMMEDIATE; DROP TABLE search;")
        .unwrap();
    db.execute_batch(BUILD).unwrap();
    db.execute_batch("COMMIT").unwrap();
    drop(db);
    let db = open_existing(path);
    assert_eq!(before, sources(&db));
    assert_eq!(hits, search(&db));
    println!("reopen after rebuild: same source rows and ordered hits");
    drop(db);

    let mut child = Command::new(env::current_exe().unwrap())
        .arg(path)
        .arg("hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (result, elapsed, marker_flushed) = {
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim_end(), "ready");
        let db = open_existing(path);
        let start = Instant::now();
        let result = db.execute_batch("BEGIN IMMEDIATE");
        let elapsed = start.elapsed();
        // Inspect only this disposable file while the writer is parked.
        let marker = b"synthetic-rollback-marker";
        let marker_flushed = fs::read(path)
            .unwrap()
            .windows(marker.len())
            .any(|w| w == marker);
        (result, elapsed, marker_flushed)
    };
    child.kill().unwrap(); // SIGKILL, no Rust destructors or explicit rollback
    assert_eq!(child.wait().unwrap().signal(), Some(9));
    assert!(marker_flushed, "uncommitted source marker was not flushed");
    println!("before SIGKILL: uncommitted source marker present in database file");
    let Err(Error::SqliteFailure(code, _)) = result else {
        panic!("expected a SQLite error: {result:?}");
    };
    assert_eq!(code.code, ErrorCode::DatabaseBusy);
    assert_eq!(code.extended_code.get(), 5);
    assert!(
        elapsed < Duration::from_secs(2),
        "not fail-fast: {elapsed:?}"
    );
    println!(
        "contender: SQLITE_BUSY ({}) in {elapsed:?}",
        code.extended_code
    );

    let db = open_existing(path);
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    let table: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'migration_probe'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let integrity: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!((version, table, integrity.as_str()), (1, 0, "ok"));
    assert_eq!(sources(&db), before);
    assert_eq!(search(&db), hits);
    db.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
    println!(
        "SIGKILL rollback: user_version={version}, new table count={table}, integrity={integrity}, source rows and hits unchanged, writer slot available"
    );
}
```
