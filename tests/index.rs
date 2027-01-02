use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

#[path = "index/associations.rs"]
mod associations;
#[path = "index/closed_output.rs"]
mod closed_output;
#[path = "index/filing.rs"]
mod filing;
#[path = "index/fixture.rs"]
mod fixture;
#[path = "index/intent.rs"]
mod intent;
#[path = "index/rebuild.rs"]
mod rebuild;
#[path = "index/reply.rs"]
mod reply;
#[path = "index/work.rs"]
mod work;
use fixture::{Fixture, fixture, snapshot, watched};

impl Fixture {
    fn cli(&self, action: &str) -> Command {
        self.cli_at(action, &self.state)
    }
    fn cli_at(&self, action: &str, state: &Path) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_milton"));
        cmd.args(["index", action, "--json"])
            .arg(&self.workspace)
            .arg("--binding")
            .arg(&self.binding)
            .arg("--state")
            .arg(state);
        cmd
    }
    fn rejected_at(&self, state: &Path, status_code: &str) {
        let before = self.snapshot();
        for (action, code) in [
            ("status", status_code),
            ("refresh", status_code),
            ("rebuild", status_code),
            ("search", status_code),
            ("inspect", status_code),
            ("read", status_code),
            ("assert-document", status_code),
            (
                "init",
                if matches!(
                    status_code,
                    "interrupted_commit" | "unsupported_index_schema"
                ) {
                    status_code
                } else {
                    "invalid_index_state"
                },
            ),
        ] {
            let mut command = self.cli_at(action, state);
            if action == "search" {
                command.arg("notes");
            } else if action == "assert-document" {
                command.args([
                    "--generation",
                    &"0".repeat(32),
                    "--representation",
                    &"1".repeat(32),
                ]);
            }
            error(command.output().unwrap(), code);
            assert_eq!(self.snapshot(), before, "{action} changed {state:?}");
        }
        if status_code != "interrupted_commit" {
            error(self.cli_at("recover", state).output().unwrap(), status_code);
            assert_eq!(self.snapshot(), before);
        }
    }
    fn valid(&self, action: &str) {
        let out = self.cli(action).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty());
        assert_eq!(out.stdout, b"{\"schema_version\":15}\n");
    }
    fn success(&self, action: &str, args: &[&str]) -> serde_json::Value {
        let out = self.cli(action).args(args).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn hits(&self, query: &str) -> Vec<serde_json::Value> {
        self.success("search", &[query])["hits"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn db(&self) -> PathBuf {
        self.state.join("index/store.sqlite3")
    }
    fn write_journal(&self, bytes: &[u8]) -> PathBuf {
        let journal = self.db().with_file_name("store.sqlite3-journal");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&journal)
            .unwrap()
            .write_all(bytes)
            .unwrap();
        journal
    }
    fn init(&self) -> Result<milton::IndexStatus, milton::IndexError> {
        milton::init_index(&self.workspace, &self.binding, &self.state)
    }
    fn status(&self) -> Result<milton::IndexStatus, milton::IndexError> {
        milton::index_status(&self.workspace, &self.binding, &self.state)
    }
}

#[test]
fn equal_bytes_at_distinct_paths_have_stable_ordered_occurrence_ids() {
    let f = fixture();
    let archive = f.workspace.join("Privé/Archief");
    fs::create_dir(f.workspace.join("Privé")).unwrap();
    fs::rename(f.workspace.join("archive"), &archive).unwrap();
    fs::write(
        f.workspace.join("milton.toml"),
        "format_version = 1\n[archive]\nroot = 'Privé/Archief'\n",
    )
    .unwrap();
    for sub in ["z", "a"] {
        fs::create_dir(archive.join(sub)).unwrap();
        fs::write(archive.join(sub).join("réunion.pdf"), b"same original").unwrap();
        fs::write(archive.join(sub).join("réunion.pdf.md"), "échéance").unwrap();
    }
    let before = snapshot(&f.workspace);
    f.valid("init");
    f.success("refresh", &[]);
    let after = f.snapshot();
    let hits = f.hits("réunion");
    let text = f.hits("échéance");
    assert_eq!(hits.len(), 2);
    assert_eq!(text.len(), 2);
    for (i, path) in ["Privé/Archief/a/réunion.pdf", "Privé/Archief/z/réunion.pdf"]
        .iter()
        .enumerate()
    {
        let id = &hits[i]["occurrence_id"];
        assert_eq!(id.as_str().unwrap().len(), 32);
        for (hit, path_match) in [(&hits[i], true), (&text[i], false)] {
            assert_eq!(
                hit,
                &serde_json::json!({
                    "occurrence_id": id, "path": path, "sidecar": format!("{path}.md"),
                    "path_match": path_match, "sidecar_match": !path_match
                })
            );
        }
    }
    assert_ne!(hits[0]["occurrence_id"], hits[1]["occurrence_id"]);
    assert!(f.hits("original").is_empty());
    assert_eq!(after, f.snapshot());
    f.success("refresh", &[]);
    assert_eq!(f.hits("réunion"), hits);
    assert_eq!(f.hits("échéance"), text);
    assert_eq!(snapshot(&f.workspace), before);
}

#[test]
fn only_paired_text_is_searchable_and_queries_are_literal_phrases() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let a = f.workspace.join("archive");
    fs::create_dir(a.join("nested")).unwrap();
    for (name, body) in [
        ("nested/.milton-id", "privatecanary"),
        ("nested/.milton-id.md", "école OR réunion"),
        (".visible", "privatecanary"),
        ("nota.pdf.md", "réunion nota écolier"),
        ("nota.pdf.md.md", "privatecanary"),
        ("orphan.pdf.md", "privatecanary"),
        ("standalone.md", "privatecanary"),
        ("link.pdf", "privatecanary"),
    ] {
        fs::write(a.join(name), body).unwrap();
    }
    symlink(a.join("standalone.md"), a.join("link.pdf.md")).unwrap();
    let before = snapshot(&f.workspace);
    f.valid("init");
    f.success("refresh", &[]);
    for query in ["privatecanary", "orphan", "secret", "écol*"] {
        assert!(f.hits(query).is_empty());
    }
    let visible = f.hits("visible");
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].get("sidecar"), Some(&serde_json::Value::Null));
    let marker = f.hits("milton");
    assert_eq!(marker.len(), 1);
    assert_eq!(marker[0]["path"], "archive/nested/.milton-id");
    assert!(
        milton::inventory(&f.workspace)
            .unwrap()
            .missing_sidecars
            .contains(&"archive/.milton-id".to_string())
    );
    let hits = f.hits("école OR réunion");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["occurrence_id"], marker[0]["occurrence_id"]);
    assert_eq!(hits[0]["sidecar"], "archive/nested/.milton-id.md");
    assert_eq!(hits[0]["sidecar_match"], true);
    assert_eq!(hits[0]["path_match"], false);
    assert_eq!(f.hits("école\" OR \"réunion"), hits);
    let both = f.hits("nota");
    assert_eq!(both[0]["path_match"], true);
    assert_eq!(both[0]["sidecar_match"], true);
    assert_eq!(snapshot(&f.workspace), before);
    symlink("absent", a.join(".milton-id.md")).unwrap();
    let before = f.snapshot();
    error(f.cli("refresh").output().unwrap(), "unverified_archive");
    assert_eq!(f.snapshot(), before);
}

#[test]
fn lost_archive_still_refuses_refresh_without_changing_the_index() {
    let f = fixture();
    let a = f.workspace.join("archive");
    let sidecar = a.join("nota.pdf.md");
    fs::write(a.join("old.pdf"), "original").unwrap();
    fs::write(a.join("old.pdf.md"), "notes").unwrap();
    f.valid("init");
    fs::write(&sidecar, "notes").unwrap();
    f.success("refresh", &[]);
    let old = f.hits("notes");
    assert_eq!(old.len(), 2);
    let saved = f.workspace.join("saved");
    fs::rename(&a, &saved).unwrap();
    fs::create_dir(&a).unwrap();
    fs::copy(saved.join(".milton-id"), a.join(".milton-id")).unwrap();
    let before = f.snapshot();
    error(f.cli("refresh").output().unwrap(), "unverified_archive");
    error(
        f.cli("search").arg("notes").output().unwrap(),
        "unverified_archive",
    );
    assert_eq!(before, f.snapshot());
    fs::remove_dir_all(&a).unwrap();
    fs::rename(saved, &a).unwrap();
    assert_eq!(f.hits("notes"), old);
}

#[test]
fn refresh_keeps_an_original_and_its_pair_but_drops_unusable_note_text() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let a = f.workspace.join("archive");
    let sidecar = a.join("nota.pdf.md");
    let limit = 1024 * 1024;
    f.valid("init");
    f.success("refresh", &[]);
    let occurrence = f.hits("notes")[0]["occurrence_id"].clone();
    let check = |reason| {
        let report = f.success("refresh", &[]);
        assert_eq!(report["issue_count"], 1);
        assert_eq!(
            report["issues"],
            serde_json::json!([{"path":"archive/nota.pdf.md", "reason":reason}])
        );
        assert!(f.hits("notes").is_empty());
        let hit = &f.hits("nota")[0];
        assert_eq!(hit["occurrence_id"], occurrence);
        assert_eq!(hit["sidecar"], "archive/nota.pdf.md");
    };
    for (bytes, reason) in [
        (vec![0xff], "note_not_text"),
        (b"bad\0text".to_vec(), "note_not_text"),
        (vec![b' '; limit + 1], "note_too_large"),
    ] {
        fs::write(&sidecar, bytes).unwrap();
        check(reason);
    }
    fs::write(&sidecar, "notes").unwrap();
    fs::hard_link(&sidecar, a.join("extra")).unwrap();
    check("note_multiple_links");
    fs::remove_file(a.join("extra")).unwrap();
    fs::set_permissions(&sidecar, fs::Permissions::from_mode(0o0)).unwrap();
    if fs::read(&sidecar).is_err() {
        check("note_unreadable");
    }
    fs::remove_file(&sidecar).unwrap();
    std::os::unix::fs::symlink("missing", &sidecar).unwrap();
    check("link_or_special_file");
    fs::remove_file(&sidecar).unwrap();
    fs::create_dir(&sidecar).unwrap();
    check("note_not_regular");
    fs::remove_dir(&sidecar).unwrap();
    for name in [".DS_Store", "._metadata"] {
        fs::write(a.join(name), "ignored metadata").unwrap();
    }
    fs::write(&sidecar, " ".repeat(limit - 5) + "notes").unwrap();
    f.success("refresh", &[]);
    assert_eq!(f.hits("notes")[0]["occurrence_id"], occurrence);
    let view = f.success("inspect", &[]);
    assert_eq!(view["occurrences"].as_array().unwrap().len(), 1);
}

#[test]
fn invalid_search_never_echoes_input_or_changes_state() {
    let f = fixture();
    f.valid("init");
    f.success("refresh", &[]);
    let before = f.snapshot();
    for query in ["", " \t", &"workspace-secret".repeat(257)] {
        error(
            f.cli("search").arg(query).output().unwrap(),
            "invalid_query",
        );
    }
    error(
        f.cli("search")
            .args(["notes", "workspace-secret"])
            .output()
            .unwrap(),
        "invalid_arguments",
    );
    assert_eq!(
        milton::search_index(&f.workspace, &f.binding, &f.state, "notes\0secret")
            .unwrap_err()
            .code(),
        "invalid_query"
    );
    assert_eq!(f.snapshot(), before);
}

#[test]
fn init_creates_the_complete_schema_before_refresh() {
    let f = fixture();
    let empty = f.snapshot();
    for action in ["refresh", "rebuild"] {
        error(f.cli(action).output().unwrap(), "index_not_initialized");
        assert_eq!(f.snapshot(), empty);
    }
    f.valid("init");
    let schema = || {
        let db = rusqlite::Connection::open(f.db()).unwrap();
        let mut stmt = db
            .prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let initial_schema = schema();
    let before = f.snapshot();
    error(
        f.cli("search").arg("nota").output().unwrap(),
        "index_not_refreshed",
    );
    error(f.cli("rebuild").output().unwrap(), "index_not_refreshed");
    f.valid("status");
    assert_eq!(f.snapshot(), before);
    for action in ["refresh", "status", "refresh"] {
        assert_eq!(
            f.success(action, &[]),
            serde_json::json!({"schema_version":15})
        );
        assert_eq!(schema(), initial_schema);
    }
}

#[test]
fn state_symlinks_fail_where_the_physical_path_succeeds() {
    use std::os::unix::fs::symlink;
    for ancestor in [true, false] {
        let f = fixture();
        let parent = f.state.parent().unwrap();
        let alias = parent.join("alias");
        symlink(if ancestor { parent } else { &f.state }, &alias).unwrap();
        let path = if ancestor {
            alias.join("private")
        } else {
            alias
        };
        f.rejected_at(&path, "invalid_index_state");
        f.valid("init");
        f.valid("status");
        f.rejected_at(&path, "invalid_index_state");
        f.valid("status");
    }
}

#[test]
fn requires_disjoint_physical_private_state_before_any_write() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let parent = f.state.parent().unwrap();
    for path in [
        parent.join("missing"),
        parent.to_owned(),
        f.state.join("../private"),
    ] {
        f.rejected_at(&path, "invalid_index_state");
    }
    fs::set_permissions(&f.state, fs::Permissions::from_mode(0o755)).unwrap();
    f.rejected_at(&f.state, "invalid_index_state");
    fs::set_permissions(&f.state, fs::Permissions::from_mode(0o700)).unwrap();
    for inside in [f.workspace.join("empty"), f.workspace.join("archive/empty")] {
        fs::rename(&f.state, &inside).unwrap();
        f.rejected_at(&inside, "invalid_index_state");
        fs::rename(inside, &f.state).unwrap();
    }
    f.valid("init");
    f.valid("status");
}

#[test]
fn invalid_archive_marker_prevents_access_to_empty_state() {
    let f = fixture();
    let marker = f.workspace.join("archive/.milton-id");
    fs::write(&marker, b"wrong").unwrap();
    let before = f.snapshot();
    for action in ["init", "status"] {
        error(f.cli(action).output().unwrap(), "unverified_archive");
        assert_eq!(f.snapshot(), before);
    }
    fs::write(marker, b"archive-secret!!").unwrap();
    f.valid("init");
    f.valid("status");
}

#[test]
fn recovery_resolves_stale_journals_without_changing_database() {
    let f = fixture();
    f.valid("init");
    f.success("refresh", &[]);
    let healthy = f.snapshot();
    let report = |recovered| serde_json::json!({"schema_version":15, "recovered":recovered});
    let mut damaged = [0; 4096];
    damaged[0] = 1; // Nonzero, but not valid rollback-journal magic.
    for contents in [&[][..], &[0; 4096], &damaged] {
        f.write_journal(contents);
        let interrupted = f.snapshot();
        let out = f.cli("status").output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.stderr).unwrap(),
            serde_json::json!({"error": {"code":"interrupted_commit",
                "message":"Index commit interrupted. Run `milton index recover`."}})
        );
        assert_eq!(f.snapshot(), interrupted);
        if contents.is_empty() {
            f.rejected_at(&f.state, "interrupted_commit");
        }
        assert_eq!(f.success("recover", &[]), report(true));
        assert_eq!(f.snapshot(), healthy);
        assert_eq!(f.success("recover", &[]), report(false));
        assert_eq!(f.snapshot(), healthy);
    }
}

#[test]
fn never_opens_ambiguous_stores_or_recovers_side_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = fixture();
    let original = f.workspace.join("archive/nota.pdf");
    f.valid("init");
    f.valid("status");
    for suffix in ["-journal", "-wal", "-shm", "-unknown"] {
        let side = f.db().with_file_name(format!("store.sqlite3{suffix}"));
        symlink(&original, &side).unwrap();
        f.rejected_at(&f.state, "invalid_index_state");
        fs::remove_file(side).unwrap();
        f.valid("status");
    }
    let journal = f.write_journal(&[]);
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o644)).unwrap();
    f.rejected_at(&f.state, "invalid_index_state");
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
    let linked = f.workspace.join("linked");
    fs::hard_link(&journal, &linked).unwrap();
    f.rejected_at(&f.state, "invalid_index_state");
    fs::remove_file(linked).unwrap();
    let extra = journal.with_file_name("unexpected");
    fs::write(&extra, []).unwrap();
    f.rejected_at(&f.state, "invalid_index_state");
    fs::remove_file(extra).unwrap();
    fs::remove_file(journal).unwrap();
    for path in [f.state.join("witness"), f.db(), f.state.join("index")] {
        let saved = f.state.parent().unwrap().join("saved");
        fs::rename(&path, &saved).unwrap();
        f.rejected_at(&f.state, "invalid_index_state");
        symlink(&saved, &path).unwrap();
        f.rejected_at(&f.state, "invalid_index_state");
        fs::remove_file(&path).unwrap();
        fs::rename(saved, &path).unwrap();
        f.valid("status");
        if path.is_file() {
            let alias = f.workspace.join("archive/linked");
            fs::hard_link(&path, &alias).unwrap();
            f.rejected_at(&f.state, "invalid_index_state");
            fs::remove_file(alias).unwrap();
            f.valid("status");
        }
    }
    fs::remove_dir_all(f.state.join("index")).unwrap();
    f.rejected_at(&f.state, "invalid_index_state");
}

#[test]
fn valid_binding_rotation_does_not_transfer_an_existing_store() {
    let f = fixture();
    f.valid("init");
    f.valid("status");
    let before = f.snapshot();
    f.set_archive_token(b"rotated-secret!!");
    milton::verify_storage(&f.workspace, &f.binding).unwrap();
    f.rejected_at(&f.state, "invalid_index_database");
    f.set_archive_token(b"archive-secret!!");
    f.valid("status");
    assert_eq!(f.snapshot(), before);
}

#[test]
fn rejects_substitution_unknown_schema_and_unsupported_versions() {
    let f = fixture();
    let other = fixture();
    f.init().unwrap();
    other.init().unwrap();
    let before = f.snapshot();
    other.rejected_at(&f.state, "invalid_index_database");
    assert_eq!(f.snapshot(), before);
    let good = fs::read(f.db()).unwrap();
    let witness = f.state.join("witness");
    let original = fs::read(&witness).unwrap();
    fs::copy(other.state.join("witness"), &witness).unwrap();
    f.rejected_at(&f.state, "invalid_index_database");
    fs::write(&witness, original).unwrap();
    fs::copy(other.db(), f.db()).unwrap();
    f.rejected_at(&f.state, "invalid_index_database");
    for sql in [
        "CREATE TABLE foreign_state (value)",
        "DROP TABLE document_terms",
        "DROP INDEX mail_one_pending",
        "ALTER TABLE document_content ADD COLUMN unexpected TEXT",
        "DELETE FROM publication",
        "INSERT INTO occurrences(path) VALUES ('archive/unpublished')",
        "PRAGMA user_version=0",
        "PRAGMA user_version=1",
        "PRAGMA user_version=2",
        "PRAGMA user_version=3",
        "PRAGMA user_version=4",
        "PRAGMA user_version=5",
        "PRAGMA user_version=6",
        "PRAGMA user_version=7",
        "PRAGMA user_version=8",
        "PRAGMA user_version=9",
        "PRAGMA user_version=10",
        "PRAGMA user_version=11",
        "PRAGMA user_version=12",
        "PRAGMA user_version=13",
        "PRAGMA user_version=14",
        "PRAGMA user_version=16",
        "PRAGMA journal_mode=WAL",
    ] {
        fs::write(f.db(), &good).unwrap();
        rusqlite::Connection::open(f.db())
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let code = if sql.starts_with("PRAGMA user_version") {
            "unsupported_index_schema"
        } else {
            "invalid_index_database"
        };
        f.rejected_at(&f.state, code);
    }
}

#[test]
fn recovery_leaves_stale_journal_if_integrity_check_fails() {
    let f = fixture();
    f.valid("init");
    rusqlite::Connection::open(f.db())
        .unwrap()
        .execute_batch("PRAGMA ignore_check_constraints=ON; UPDATE ownership SET id=2")
        .unwrap();
    let journal = f.write_journal(&[]);
    for _ in 0..2 {
        let before = f.snapshot();
        error(f.cli("recover").output().unwrap(), "invalid_index_database");
        assert_eq!(f.snapshot(), before);
        // The same damage must not pass once the journal is gone.
        let _ = fs::remove_file(&journal);
    }
}

#[test]
fn a_relative_state_path_is_never_read_as_a_uri() {
    let mut f = fixture();
    let parent = f.state.parent().unwrap().to_owned();
    f.state = parent.join("file:private");
    fs::rename(parent.join("private"), &f.state).unwrap();
    for action in ["init", "refresh", "recover", "status"] {
        let mut command = f.cli_at(action, Path::new("file:private"));
        let output = command.current_dir(&parent).output().unwrap();
        assert!(output.status.success(), "{action}: {output:?}");
    }
    assert!(!parent.join("private").exists());
}

fn error(output: std::process::Output, expected: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    let json: serde_json::Value = serde_json::from_str(&stderr).unwrap();
    assert_eq!(json["error"]["code"], expected);
    assert!(json["error"]["message"].is_string());
    for token in ["workspace-secret", "archive-secret!!", "rotated-secret!!"] {
        assert!(!stderr.contains(token));
    }
}

#[test]
fn competing_cli_times_out_without_writing_but_waits_for_brief_contention() {
    use std::process::Stdio;
    let f = fixture();
    let mut inherited = Vec::new();
    for dir in [&f.workspace, &f.state] {
        let guard = fs::File::open(dir).unwrap();
        guard.try_lock().unwrap();
        inherited.push(guard.try_clone().unwrap());
        let started = std::time::Instant::now();
        let result = watched(
            f.cli("init").stdout(Stdio::piped()).stderr(Stdio::piped()),
            |_| {},
        );
        error(result, "index_busy");
        assert!(started.elapsed() >= std::time::Duration::from_secs(2));
        assert_eq!(fs::read_dir(&f.state).unwrap().count(), 0);
        guard.unlock().unwrap();
    }
    let lock = fs::File::open(&f.state).unwrap();
    lock.try_lock().unwrap();
    let out = watched(
        f.cli("init").stdout(Stdio::piped()).stderr(Stdio::piped()),
        |_| {
            std::thread::sleep(std::time::Duration::from_millis(150));
            lock.unlock().unwrap();
        },
    );
    assert!(out.status.success(), "{out:?}");
    let before = f.snapshot();
    for dir in [&f.workspace, &f.state] {
        let guard = fs::File::open(dir).unwrap();
        guard.try_lock_shared().unwrap();
        let result = watched(
            f.cli("recover")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
            |_| {},
        );
        error(result, "index_busy");
        assert_eq!(f.snapshot(), before);
        guard.unlock().unwrap();
    }
    drop(inherited);
}

#[test]
fn independent_cli_runs_preserve_workspace_and_report_json() {
    let f = fixture();
    let before = snapshot(&f.workspace);
    let binding = fs::read(&f.binding).unwrap();
    error(
        Command::new(env!("CARGO_BIN_EXE_milton"))
            .args(["--json", "index", "init"])
            .output()
            .unwrap(),
        "invalid_arguments",
    );
    error(f.cli("status").output().unwrap(), "index_not_initialized");
    f.valid("init");
    f.valid("status");
    error(f.cli("init").output().unwrap(), "invalid_index_state");
    assert_eq!(snapshot(&f.workspace), before);
    assert_eq!(fs::read(&f.binding).unwrap(), binding);
    fs::remove_file(f.db()).unwrap();
    for action in ["init", "status"] {
        error(f.cli(action).output().unwrap(), "invalid_index_state");
        assert!(!f.db().exists());
    }
}

#[test]
fn only_explicit_init_creates_a_persistent_store() {
    let f = fixture();
    assert!(f.status().is_err());
    assert_eq!(fs::read_dir(&f.state).unwrap().count(), 0);
    assert_eq!(f.init().unwrap().schema_version, 15);
    let db = fs::read(f.db()).unwrap();
    assert!(db.starts_with(b"SQLite format 3\0"));
    for token in [b"workspace-secret", b"archive-secret!!"] {
        assert!(!db.windows(16).any(|s| s == token));
    }
    assert_eq!(f.status().unwrap().schema_version, 15);
    assert!(f.init().is_err());
    let relocated = f.state.with_file_name("relocated");
    fs::rename(&f.state, &relocated).unwrap();
    assert_eq!(
        milton::index_status(&f.workspace, &f.binding, &relocated)
            .unwrap()
            .schema_version,
        15
    );
    fs::rename(relocated, &f.state).unwrap();
    assert_eq!(fs::read(f.db()).unwrap(), db);
}
