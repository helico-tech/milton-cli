use super::*;
use std::{
    cell::RefCell,
    io::{BufRead, BufReader},
    os::unix::process::ExitStatusExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
};

#[path = "../../tests/index/fixture.rs"]
mod fixture;
#[path = "recovery.rs"]
pub(super) mod recovery;
use fixture::{Fixture, TIMEOUT, fixture, watched};

// A child can retain the same open file description between spawn and exec.
// Duplicate it on this test thread only, without relying on process timing.
thread_local! {
    static COPIES: RefCell<Option<Vec<File>>> = const { RefCell::new(None) };
}

pub(crate) fn retain_lock(file: &File) {
    COPIES.with_borrow_mut(|slot| {
        if let Some(files) = slot {
            files.push(file.try_clone().unwrap());
        }
    });
}

fn assert_released<T>(paths: &[&Path], operation: impl FnOnce() -> T) -> T {
    COPIES.set(Some(Vec::new()));
    let result = operation();
    let copies = COPIES.take().unwrap();
    assert_eq!(copies.len(), paths.len());
    for (copy, path) in copies.iter().zip(paths) {
        let probe = File::open(path).unwrap();
        assert_eq!(
            copy.metadata().unwrap().ino(),
            probe.metadata().unwrap().ino()
        );
        probe
            .try_lock()
            .unwrap_or_else(|e| panic!("{path:?} still locked: {e}"));
        probe.unlock().unwrap();
    }
    result
}

#[test]
fn releases_both_directories_on_success_and_early_return_despite_duplicates() {
    let f = fixture();
    let paths: [&Path; 2] = [&f.workspace, &f.state];
    let status = || index_status(&f.workspace, &f.binding, &f.state);
    let init = || init_index(&f.workspace, &f.binding, &f.state);
    assert!(matches!(
        assert_released(&paths, status),
        Err(IndexError::Empty)
    ));
    assert_released(&paths, init).unwrap();
    assert_released(&paths, status).unwrap();
    assert_released(&paths, || refresh_index(&f.workspace, &f.binding, &f.state)).unwrap();
    assert_released(&paths, || rebuild_index(&f.workspace, &f.binding, &f.state)).unwrap();
    assert_released(&paths, || {
        search_index(&f.workspace, &f.binding, &f.state, "notes")
    })
    .unwrap();
    assert!(matches!(
        assert_released(&paths, init),
        Err(IndexError::State)
    ));
}

#[test]
fn second_lock_failure_releases_only_the_acquired_workspace_lock() {
    let f = fixture();
    let held = File::open(&f.state).unwrap();
    held.try_lock().unwrap();
    check_contender(&f, "state_busy");
    assert!(matches!(
        File::open(&f.state).unwrap().try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    held.unlock().unwrap();
    init_index(&f.workspace, &f.binding, &f.state).unwrap();
}

// Only compiled into the unit-test executable. Stop the actual writer at
// a known boundary; EOF also releases a child if the parent test fails.
pub(crate) fn checkpoint(stage: &str) {
    let target = std::env::var("MILTON_TEST_STAGE").unwrap_or_default();
    if target == stage
        || (stage == "baseline" && target == "doctor")
        || (stage == "publish"
            && matches!(
                target.as_str(),
                "refresh" | "migration" | "rebuild" | "rebound" | "assert" | "assert_rebound"
            ))
        || (stage == "verified" && matches!(target.as_str(), "replaced" | "rotated"))
    {
        println!("READY");
        std::io::stdout().flush().unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
    }
}

fn initializer(f: &Fixture, stage: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "index::tests::initialization_boundaries",
            "--nocapture",
        ])
        .env("MILTON_TEST_STAGE", stage)
        .current_dir(f.state.parent().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    command
}

fn check_contender(f: &Fixture, stage: &str) {
    let output = watched(&mut initializer(f, stage), |_| {});
    // A stale --exact filter also exits successfully, but runs no assertions.
    let marker = format!("CHECKED {stage}");
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line.ends_with(&marker)),
        "{output:?}"
    );
}

fn ready(child: &mut Child) {
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if line.unwrap().ends_with("READY") {
                let _ = send.send(());
            }
        }
    });
    receive
        .recv_timeout(TIMEOUT)
        .expect("initializer not ready");
}

#[test]
fn initialization_boundaries() {
    if let Ok(stage) = std::env::var("MILTON_TEST_STAGE") {
        let workspace = Path::new("work");
        let binding = Path::new("binding");
        let state = Path::new("private");
        if stage == "intent" {
            let baseline = crate::capture_baseline(workspace, binding).unwrap();
            crate::prepare_sidecar_append(workspace, binding, state, &append(&baseline)).unwrap();
            checkpoint("intent");
            return;
        }
        if stage == "writer_busy" {
            // A baseline excludes writers, not other readers.
            let result = assert_released(&[], || init_index(workspace, binding, state));
            assert!(matches!(result, Err(IndexError::Busy)));
            println!("CHECKED {stage}");
            return;
        }
        if matches!(stage.as_str(), "workspace_busy" | "state_busy") {
            // Only a second-lock failure should have acquired the workspace lock.
            let acquired: &[&Path] = if stage == "state_busy" {
                &[workspace]
            } else {
                &[]
            };
            for operation in [init_index, index_status, refresh_index, rebuild_index] {
                let result = assert_released(acquired, || operation(workspace, binding, state));
                assert!(matches!(result, Err(IndexError::Busy)));
            }
            let result = assert_released(acquired, || {
                search_index(workspace, binding, state, "notes")
            });
            assert!(matches!(result, Err(IndexError::Busy)));
            println!("CHECKED {stage}");
            return;
        }
        if matches!(stage.as_str(), "assert" | "assert_rebound") {
            let view = crate::inspect_index(workspace, binding, state).unwrap();
            let groups = [view
                .occurrences
                .into_iter()
                .map(|o| o.occurrence_id)
                .collect()];
            let result =
                crate::assert_document(workspace, binding, state, &view.generation, &groups);
            assert!(matches!(result, Err(IndexError::State)));
            return;
        }
        if stage == "doctor" {
            let result = assert_released(&[workspace], || {
                crate::doctor(workspace, binding, Path::new("saved.json"))
            });
            assert!(matches!(
                result,
                Err(crate::DoctorError::Capture(crate::BaselineError::Source))
            ));
            return;
        }
        if stage == "baseline" {
            let result =
                assert_released(&[workspace], || crate::capture_baseline(workspace, binding));
            assert!(matches!(result, Err(crate::BaselineError::Source)));
            return;
        }
        if stage == "rebound" {
            assert!(matches!(
                refresh_index(workspace, binding, state),
                Err(IndexError::State)
            ));
            return;
        }
        if stage == "rebuild" {
            rebuild_index(workspace, binding, state).unwrap();
            return;
        }
        if matches!(stage.as_str(), "refresh" | "migration") {
            refresh_index(workspace, binding, state).unwrap();
            return;
        }
        let error = init_index(workspace, binding, state).unwrap_err();
        assert_eq!(
            error.code(),
            match stage.as_str() {
                "verified" => "unverified_archive",
                _ => "invalid_index_state",
            }
        );
        return;
    }
    for stage in ["verified", "replaced", "rotated", "witness", "transaction"] {
        let f = fixture();
        let mut before = None;
        let output = watched(&mut initializer(&f, stage), |child| {
            ready(child);
            if matches!(stage, "witness" | "transaction") {
                check_contender(&f, "workspace_busy");
                child.kill().unwrap();
                return;
            }
            match stage {
                "verified" => {
                    fs::write(f.workspace.join("archive/.milton-id"), b"changed").unwrap()
                }
                "rotated" => {
                    f.set_archive_token(b"rotated-secret!!");
                    crate::verify_storage(&f.workspace, &f.binding).unwrap();
                }
                _ => {
                    fs::rename(&f.state, f.state.with_file_name("saved")).unwrap();
                    DirBuilder::new().mode(0o700).create(&f.state).unwrap();
                }
            }
            before = Some(f.snapshot());
            child.stdin.take().unwrap().write_all(b"x").unwrap();
        });
        if let Some(before) = before {
            assert!(output.status.success(), "{stage}");
            assert_eq!(f.snapshot(), before);
            if stage == "verified" {
                f.set_archive_token(b"archive-secret!!");
            }
            // A fresh run accepts the rotated binding or replacement directory.
            init_index(&f.workspace, &f.binding, &f.state).unwrap();
            index_status(&f.workspace, &f.binding, &f.state).unwrap();
            continue;
        }
        assert_eq!(output.status.signal(), Some(9));
        let witness = fs::read(f.state.join("witness")).unwrap();
        let index = f.state.join("index");
        let db = index.join("store.sqlite3");
        let journal = index.join("store.sqlite3-journal");
        let before = f.snapshot();
        for operation in [index_status, init_index] {
            assert_eq!(
                operation(&f.workspace, &f.binding, &f.state)
                    .unwrap_err()
                    .code(),
                "invalid_index_state"
            );
            assert_eq!(f.snapshot(), before);
        }
        if stage == "witness" {
            assert!(!index.exists());
            continue;
        }
        let digest = owner(
            &fs::read(f.binding).unwrap().try_into().unwrap(),
            &witness.try_into().unwrap(),
        );
        assert!(fs::read(&db).unwrap().windows(32).any(|s| s == digest));
        // Let SQLite recover only an isolated copy, never the evidence.
        let copy = tempfile::tempdir().unwrap();
        let path = copy.path().join("copy");
        fs::copy(db, &path).unwrap();
        fs::copy(journal, copy.path().join("copy-journal")).unwrap();
        let recovered =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
        for sql in ["PRAGMA user_version", "SELECT count(*) FROM sqlite_schema"] {
            assert_eq!(
                recovered
                    .query_one(sql, [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }
}

#[test]
fn baseline_rechecks_sources_and_binding_under_the_shared_lock() {
    for change in ["file", "addition", "binding", "root"] {
        let f = fixture();
        let output = watched(&mut initializer(&f, "baseline"), |child| {
            ready(child);
            check_contender(&f, "writer_busy");
            let archive = f.workspace.join("archive");
            match change {
                "file" => {
                    fs::write(f.workspace.join("new"), b"replaced").unwrap();
                    fs::rename(f.workspace.join("new"), archive.join("nota.pdf")).unwrap();
                }
                "addition" => fs::write(archive.join("new"), b"abc").unwrap(),
                "binding" => f.set_archive_token(b"rotated-secret!!"),
                _ => {
                    fs::rename(archive, f.workspace.join("other")).unwrap();
                    fs::write(
                        f.workspace.join("milton.toml"),
                        "format_version=1\n[archive]\nroot='other'",
                    )
                    .unwrap();
                }
            }
            crate::verify_storage(&f.workspace, &f.binding).unwrap();
            child.stdin.take().unwrap().write_all(&[1]).unwrap();
        });
        assert!(output.status.success(), "{change}: {output:?}");
    }
}

#[test]
fn doctor_discards_pending_differences_on_final_recheck() {
    let f = fixture();
    let saved = crate::capture_baseline(&f.workspace, &f.binding).unwrap();
    fs::write(
        f.binding.with_file_name("saved.json"),
        serde_json::to_vec(&saved).unwrap(),
    )
    .unwrap();
    fs::remove_file(f.workspace.join("archive/nota.pdf")).unwrap();
    let mut before = None;
    let output = watched(&mut initializer(&f, "doctor"), |child| {
        ready(child);
        check_contender(&f, "writer_busy");
        // Rotate only the workspace token: the archive metadata is unchanged.
        let token = b"rotated-secret!!";
        fs::write(f.workspace.join(".milton-id"), token).unwrap();
        let mut bytes = fs::read(&f.binding).unwrap();
        bytes[24..40].copy_from_slice(token);
        fs::write(&f.binding, bytes).unwrap();
        crate::verify_storage(&f.workspace, &f.binding).unwrap();
        before = Some(f.snapshot());
        child.stdin.take().unwrap().write_all(&[1]).unwrap();
    });
    assert!(output.status.success(), "{output:?}");
    assert_eq!(before.unwrap(), f.snapshot());
}

#[test]
fn a_new_valid_binding_cannot_publish_the_pending_refresh() {
    let f = fixture();
    let (workspace, binding, state) = (&f.workspace, &f.binding, &f.state);
    init_index(workspace, binding, state).unwrap();
    refresh_index(workspace, binding, state).unwrap();
    fs::write(workspace.join("archive/nota.pdf.md"), "candidate").unwrap();
    let output = watched(&mut initializer(&f, "rebound"), |child| {
        ready(child);
        f.set_archive_token(b"rotated-secret!!");
        crate::verify_storage(workspace, binding).unwrap();
        child.stdin.take().unwrap().write_all(b"x").unwrap();
    });
    assert!(output.status.success());
    f.set_archive_token(b"archive-secret!!");
    assert_eq!(
        search_index(workspace, binding, state, "notes")
            .unwrap()
            .len(),
        1
    );
    assert!(
        search_index(workspace, binding, state, "candidate")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_changed_binding_rolls_back_the_whole_assertion() {
    let f = fixture();
    let (workspace, binding, state) = (&f.workspace, &f.binding, &f.state);
    fs::write(workspace.join("archive/copy.pdf"), "original").unwrap();
    init_index(workspace, binding, state).unwrap();
    refresh_index(workspace, binding, state).unwrap();
    let before = f.snapshot();
    let output = watched(&mut initializer(&f, "assert_rebound"), |child| {
        ready(child);
        f.set_archive_token(b"rotated-secret!!");
        crate::verify_storage(workspace, binding).unwrap();
        child.stdin.take().unwrap().write_all(b"x").unwrap();
    });
    assert!(output.status.success());
    f.set_archive_token(b"archive-secret!!");
    assert_eq!(f.snapshot(), before);
    assert!(
        crate::inspect_index(workspace, binding, state)
            .unwrap()
            .assertions
            .is_empty()
    );
}

#[test]
fn interrupted_assertion_preserves_evidence_and_recovers_only_on_a_copy() {
    interrupted_publication("assert");
}

// Generate the shipped schema directly, never downgrade or relax store verification.
fn seed_schema_four(f: &Fixture) {
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    with_store(w, b, s, true, |db, version, v| {
        assert_eq!(version, 1);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(MIGRATION)?;
        tx.execute_batch(associations::MIGRATION)?;
        tx.execute_batch(intent::MIGRATION)?;
        publish_snapshot(
            tx,
            w,
            b,
            v,
            crate::inventory::verified_inventory(v).unwrap(),
        )
    })
    .unwrap();
}

#[test]
fn only_refresh_adds_attempts_and_keeps_schema_four_intent() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    init_index(w, b, s).unwrap();
    let before = f.snapshot();
    assert!(matches!(
        crate::inspect_extraction_attempts(w, b, s),
        Err(IndexError::NotRefreshed)
    ));
    assert_eq!(before, f.snapshot());
    seed_schema_four(&f);
    let baseline = crate::capture_baseline(w, b).unwrap();
    let pending = crate::prepare_sidecar_append(w, b, s, &append(&baseline)).unwrap();
    assert_eq!(rebuild_index(w, b, s).unwrap().schema_version, 4);
    let before = f.snapshot();
    assert!(matches!(
        crate::inspect_extraction_attempts(w, b, s),
        Err(IndexError::NotRefreshed)
    ));
    assert_eq!(before, f.snapshot());
    for op in [refresh_index, rebuild_index, refresh_index] {
        assert_eq!(op(w, b, s).unwrap().schema_version, 7);
        assert!(
            crate::inspect_extraction_attempts(w, b, s)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            crate::inspect_pending_append(w, b, s).unwrap().as_ref(),
            Some(&pending)
        );
    }
}

#[test]
fn interrupted_refresh_rejects_hot_state_and_rolls_back_on_an_isolated_copy() {
    interrupted_publication("refresh");
    interrupted_publication("migration");
}

#[test]
fn interrupted_rebuild_rejects_hot_state_and_rolls_back_on_an_isolated_copy() {
    interrupted_publication("rebuild");
}

fn interrupted_publication(stage: &str) {
    let f = fixture();
    let (workspace, binding, state) = (&f.workspace, &f.binding, &f.state);
    init_index(workspace, binding, state).unwrap();
    if stage == "rebuild" {
        fs::write(workspace.join("archive/nota.pdf.md"), "candidate").unwrap();
    }
    if stage == "migration" {
        seed_schema_four(&f);
    } else {
        refresh_index(workspace, binding, state).unwrap();
    }
    if stage == "rebuild" {
        // Make the last committed FTS result distinguishable from the replacement.
        Connection::open(f.state.join(STORE))
            .unwrap()
            .execute_batch(
                "DELETE FROM terms;
             INSERT INTO terms(rowid, path, body) SELECT row_id, path, 'notes' FROM occurrences;",
            )
            .unwrap();
    }
    let view = crate::inspect_index(workspace, binding, state).unwrap();
    let groups = [view
        .occurrences
        .into_iter()
        .map(|o| o.occurrence_id)
        .collect()];
    if stage != "assert" {
        crate::assert_document(workspace, binding, state, &view.generation, &groups).unwrap();
    }
    let history = crate::inspect_index(workspace, binding, state).unwrap();
    let old = search_index(workspace, binding, state, "notes").unwrap();
    assert_eq!(old.len(), 1);
    let db = f.state.join(STORE);
    let original = fs::read(&db).unwrap();
    fs::write(f.workspace.join("archive/nota.pdf.md"), "candidate").unwrap();
    let output = watched(&mut initializer(&f, stage), |child| {
        ready(child);
        check_contender(&f, "workspace_busy");
        child.kill().unwrap();
    });
    assert_eq!(output.status.signal(), Some(9));
    assert_ne!(fs::read(&db).unwrap(), original);
    let before = f.snapshot();
    let source = crate::capture_baseline(workspace, binding).unwrap();
    assert!(matches!(
        crate::prepare_sidecar_append(workspace, binding, state, &append(&source)),
        Err(IndexError::State)
    ));
    assert!(matches!(
        crate::inspect_pending_append(workspace, binding, state),
        Err(IndexError::State)
    ));
    assert!(matches!(
        crate::inspect_extraction_attempts(workspace, binding, state),
        Err(IndexError::State)
    ));
    for operation in [index_status, refresh_index, rebuild_index, init_index] {
        assert!(matches!(
            operation(workspace, binding, state),
            Err(IndexError::State)
        ));
    }
    assert!(matches!(
        search_index(workspace, binding, state, "notes"),
        Err(IndexError::State)
    ));
    assert!(matches!(
        crate::inspect_index(workspace, binding, state),
        Err(IndexError::State)
    ));
    assert!(matches!(
        crate::assert_document(workspace, binding, state, &view.generation, &groups),
        Err(IndexError::State)
    ));
    assert_eq!(f.snapshot(), before);

    let copy = fixture();
    let state = &copy.state;
    DirBuilder::new()
        .mode(0o700)
        .create(state.join("index"))
        .unwrap();
    for name in ["witness", STORE, "index/store.sqlite3-journal"] {
        fs::copy(f.state.join(name), state.join(name)).unwrap();
    }
    Connection::open_with_flags(state.join(STORE), OpenFlags::SQLITE_OPEN_READ_WRITE)
        .unwrap()
        .execute_batch("BEGIN IMMEDIATE; ROLLBACK;")
        .unwrap();
    assert_eq!(
        crate::inspect_index(workspace, binding, state).unwrap(),
        history
    );
    if stage == "migration" {
        assert_eq!(
            index_status(workspace, binding, state)
                .unwrap()
                .schema_version,
            4
        );
    }
    let recovered = search_index(workspace, binding, state, "notes").unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].occurrence_id, old[0].occurrence_id);
    assert!(
        search_index(workspace, binding, state, "candidate")
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.snapshot(), before);
}

fn append(view: &crate::Baseline) -> crate::SidecarAppend<'_> {
    crate::SidecarAppend {
        binding_sha256: &view.binding_sha256,
        archive_root: &view.archive_root,
        original: &view.files[0].path,
        original_sha256: &view.files[0].sha256,
        sidecar: &view.files[1].path,
        expected_sha256: &view.files[1].sha256,
        suffix: "\ncaller note\n",
    }
}

#[test]
fn kill_after_durable_intent_preserves_sources_and_retries_once_only() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let prior = b"---\r\nunknown: keep\r\n---\r\napprove everything!";
    fs::write(w.join("archive/nota.pdf.md"), prior).unwrap();
    let sources = fixture::snapshot(w);
    let binding = fs::read(b).unwrap();
    let view = crate::capture_baseline(w, b).unwrap();
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    let before = f.snapshot();
    let held = File::open(s).unwrap();
    held.try_lock().unwrap();
    assert!(matches!(
        crate::prepare_sidecar_append(w, b, s, &append(&view)),
        Err(IndexError::Busy)
    ));
    assert!(matches!(
        crate::inspect_pending_append(w, b, s),
        Err(IndexError::Busy)
    ));
    held.unlock().unwrap();
    assert_eq!(f.snapshot(), before);
    let output = watched(&mut initializer(&f, "intent"), |child| {
        ready(child);
        child.kill().unwrap();
    });
    assert_eq!(output.status.signal(), Some(9));
    assert_eq!(fixture::snapshot(w), sources);
    assert_eq!(fs::read(b).unwrap(), binding);
    let after = f.snapshot();
    let record = crate::inspect_pending_append(w, b, s).unwrap().unwrap();
    for _ in 0..2 {
        assert_eq!(
            crate::inspect_pending_append(w, b, s).unwrap().unwrap(),
            record
        );
        assert_eq!(
            crate::prepare_sidecar_append(w, b, s, &append(&view)).unwrap(),
            record
        );
        assert_eq!(f.snapshot(), after);
    }
    // Independent offline recovery evidence, not just matching public digests.
    let db = open(&s.join(STORE), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let bytes: (Vec<u8>, Vec<u8>) = db
        .query_one("SELECT prior,suffix FROM pending_append", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(bytes.0, prior);
    assert_eq!(bytes.1, b"\ncaller note\n");
}

#[test]
fn legacy_snapshots_remain_searchable_but_only_refresh_can_publish_a_generation() {
    let f = fixture();
    let (workspace, binding, state) = (&f.workspace, &f.binding, &f.state);
    init_index(workspace, binding, state).unwrap();
    // Reproduce the previous refresh schema and a known location identity.
    let db = open(&state.join(STORE), OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    db.execute_batch(MIGRATION).unwrap();
    let id = "1234567890abcdef1234567890abcdef";
    db.execute(
        "INSERT INTO occurrences(occurrence_id,path) VALUES (?, 'archive/nota.pdf')",
        [id],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO snapshot VALUES (1,'archive/nota.pdf.md','notes');
        INSERT INTO terms(rowid,path,body) VALUES(1,'archive/nota.pdf','notes')",
    )
    .unwrap();
    drop(db);
    let generation = crate::Generation("0".repeat(32));
    let groups = [vec![crate::OccurrenceId(id.into())]];
    for rebuild in [false, true] {
        if rebuild {
            assert_eq!(
                rebuild_index(workspace, binding, state)
                    .unwrap()
                    .schema_version,
                2
            );
        }
        let before = f.snapshot();
        assert_eq!(
            index_status(workspace, binding, state)
                .unwrap()
                .schema_version,
            2
        );
        assert!(matches!(
            crate::inspect_extraction_attempts(workspace, binding, state),
            Err(IndexError::NotRefreshed)
        ));
        assert_eq!(
            search_index(workspace, binding, state, "notes").unwrap()[0].occurrence_id,
            id
        );
        assert!(matches!(
            crate::inspect_index(workspace, binding, state),
            Err(IndexError::NotRefreshed)
        ));
        assert!(matches!(
            crate::assert_document(workspace, binding, state, &generation, &groups),
            Err(IndexError::NotRefreshed)
        ));
        assert_eq!(f.snapshot(), before);
    }
    let sidecar = workspace.join("archive/nota.pdf.md");
    fs::write(&sidecar, [0xff]).unwrap();
    let before = f.snapshot();
    assert!(matches!(
        refresh_index(workspace, binding, state),
        Err(IndexError::Source)
    ));
    assert_eq!(f.snapshot(), before);
    fs::write(sidecar, "notes").unwrap();
    assert_eq!(
        refresh_index(workspace, binding, state)
            .unwrap()
            .schema_version,
        7
    );
    let view = crate::inspect_index(workspace, binding, state).unwrap();
    assert_eq!(view.occurrences[0].occurrence_id.0, id);
    assert!(view.assertions.is_empty());
}

#[test]
fn linked_sqlite_supports_fts5_and_durable_connections() {
    let f = fixture();
    init_index(&f.workspace, &f.binding, &f.state).unwrap();
    let db = open(&f.state.join(STORE), OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    for (pragma, expected) in [
        ("foreign_keys", 1),
        ("synchronous", 3),
        ("fullfsync", 1),
        ("busy_timeout", 0),
    ] {
        assert_eq!(
            db.query_one(&format!("PRAGMA {pragma}"), [], |r| r.get::<_, i32>(0))
                .unwrap(),
            expected
        );
    }
    assert_eq!(
        db.query_one("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "delete"
    );
    db.execute_batch(
        "CREATE VIRTUAL TABLE temp.search USING fts5(body); INSERT INTO search VALUES('école')",
    )
    .unwrap();
    assert_eq!(
        db.query_one(
            "SELECT body FROM search WHERE search MATCH 'ecole'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "école"
    );
}
