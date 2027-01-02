//! Only linked into the library test binary. The writer always generates its own tree.
use super::*;
use crate::baseline::{hex, observe};
use crate::{capture_baseline, inspect_pending_append, prepare_sidecar_append};
use IndexError::AppendConflict as Conflict;
use rusqlite::OptionalExtension;
use rustix::fs::{Mode, OFlags, XattrFlags, fgetxattr, fsetxattr, openat, renameat};
use std::path::PathBuf;

#[path = "recovery/compiled_cli.rs"]
mod compiled_cli;

pub(in crate::index) const VERSION: u32 = SCHEMA_VERSION | (1 << 30);
pub(in crate::index) const EXTENSION: &str = "
    CREATE TABLE staged (
        slot INTEGER PRIMARY KEY CHECK(slot=1),
        changeset_id TEXT NOT NULL, target BLOB NOT NULL, file BLOB NOT NULL, nonce BLOB NOT NULL,
        append_slot INTEGER REFERENCES pending_append(slot),
        compensation_slot INTEGER REFERENCES pending_compensation(slot),
        CHECK((append_slot IS 1 AND compensation_slot IS NULL) OR
              (append_slot IS NULL AND compensation_slot IS 1))
    ) STRICT;
    CREATE TABLE append_history AS SELECT p.*, s.target, s.file, s.nonce
        FROM pending_append p JOIN staged s USING(slot) WHERE 0;
    CREATE TRIGGER completed_once BEFORE INSERT ON append_history
        WHEN EXISTS(SELECT 1 FROM append_history) BEGIN SELECT RAISE(ABORT,'completed'); END;
    CREATE TRIGGER immutable_update BEFORE UPDATE ON append_history BEGIN SELECT RAISE(ABORT,'immutable'); END;
    CREATE TRIGGER immutable_delete BEFORE DELETE ON append_history BEGIN SELECT RAISE(ABORT,'immutable'); END;
    CREATE UNIQUE INDEX append_id ON append_history(changeset_id);
    CREATE TABLE pending_compensation (
        slot INTEGER PRIMARY KEY CHECK(slot=1),
        changeset_id TEXT NOT NULL DEFAULT (lower(hex(randomblob(16)))) CHECK(changeset_id<>forward_id),
        forward_id TEXT NOT NULL REFERENCES append_history(changeset_id)
    ) STRICT;
    CREATE TABLE compensation_history AS SELECT p.*, s.target, s.file, s.nonce
        FROM pending_compensation p JOIN staged s USING(slot) WHERE 0;
    CREATE TRIGGER compensated_once BEFORE INSERT ON compensation_history
        WHEN EXISTS(SELECT 1 FROM compensation_history) BEGIN SELECT RAISE(ABORT,'completed'); END;
    CREATE TRIGGER immutable_reverse_update BEFORE UPDATE ON compensation_history BEGIN SELECT RAISE(ABORT,'immutable'); END;
    CREATE TRIGGER immutable_reverse_delete BEFORE DELETE ON compensation_history BEGIN SELECT RAISE(ABORT,'immutable'); END;
    ";

const MARK: &str = "user.milton.stage";
fn identity(file: &File) -> Result<[u8; 16]> {
    let meta = file.metadata()?;
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&meta.dev().to_le_bytes());
    bytes[8..].copy_from_slice(&meta.ino().to_le_bytes());
    Ok(bytes)
}

fn proof(file: &File) -> Result<([u8; 16], [u8; 32])> {
    let mut nonce = [0; 32];
    if fgetxattr(file, MARK, &mut nonce[..]).map_err(|_| Conflict)? != nonce.len() {
        return Err(Conflict);
    }
    Ok((identity(file)?, nonce))
}

fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

// The sole allowed request is the literal pair generated below. Never resolve a DB path.
fn validate(db: &Connection, v: &storage::Verified, id: &str, completed: bool) -> Result<()> {
    let table = if completed {
        "append_history"
    } else {
        "pending_append"
    };
    let mut exact = db.prepare(&format!(
        "SELECT 1 FROM {table} WHERE slot=1 AND changeset_id=? AND origin='caller_request'
         AND binding_sha256=? AND archive_root='archive' AND original=? AND original_sha256=?
         AND sidecar=? AND expected_sha256=? AND proposed_sha256=? AND prior=? AND suffix=?"
    ))?;
    if v.root != "archive"
        || !exact.exists((
            id,
            digest(&v.bytes),
            ORIGINAL,
            digest(b"original"),
            SIDE,
            digest(PRIOR),
            digest(EFFECT),
            PRIOR,
            b"\ncaller note\n".as_slice(),
        ))?
    {
        return Err(Conflict);
    }
    Ok(())
}

fn check_pair(v: &storage::Verified, bytes: &[u8]) -> Result<File> {
    let view = observe(v).map_err(|_| Conflict)?;
    if !view.files.iter().any(|f| {
        f.path == ORIGINAL && f.role == crate::FileRole::Original && f.sha256 == digest(b"original")
    }) || !view.files.iter().any(|f| {
        f.path == SIDE && f.original_path.as_deref() == Some(ORIGINAL) && f.sha256 == digest(bytes)
    }) || v.read_sidecar(SIDE).ok_or(Conflict)?.as_bytes() != bytes
    {
        return Err(Conflict);
    }
    v.open_file(SIDE).ok_or(Conflict)
}

fn recorded_proof(db: &Connection, table: &str) -> Result<([u8; 16], [u8; 32])> {
    Ok(
        db.query_one(&format!("SELECT file,nonce FROM {table}"), [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?,
    )
}

// A compensation supersedes the forward request even while still pending.
#[derive(PartialEq, Eq)]
struct Request {
    forward: String,
    reverse: bool,
    completed: bool,
}

fn request(db: &Connection, v: &storage::Verified, id: &str) -> Result<Request> {
    let compensation = db
        .query_one(
            "SELECT changeset_id,forward_id,0 FROM pending_compensation UNION ALL
             SELECT changeset_id,forward_id,1 FROM compensation_history",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            },
        )
        .optional()?;
    let pending = db.prepare("SELECT 1 FROM pending_append")?.exists([])?;
    let appended = db.prepare("SELECT 1 FROM append_history")?.exists([])?;
    if pending == appended {
        return Err(Conflict);
    }
    let req = if let Some((owner, forward, completed)) = compensation {
        if !appended || id != owner || id == forward {
            return Err(Conflict);
        }
        Request {
            forward,
            reverse: true,
            completed,
        }
    } else {
        Request {
            forward: id.into(),
            reverse: false,
            completed: appended,
        }
    };
    validate(db, v, &req.forward, appended)?;
    Ok(req)
}

fn stage_present(w: &Path) -> Result<bool> {
    match w.join(STAGE).symlink_metadata() {
        Ok(meta) if meta.is_file() && meta.nlink() == 1 => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        _ => Err(Conflict),
    }
}

const PRIOR: &[u8] = b"---\r\nunknown: keep\r\n---\r\nhuman notes";
const EFFECT: &[u8] = b"---\r\nunknown: keep\r\n---\r\nhuman notes\ncaller note\n";
const SIDE: &str = "archive/nota.pdf.md";
const ORIGINAL: &str = "archive/nota.pdf";
const STAGE: &str = "archive/.milton-stage";

struct Rehearsal(PathBuf);

impl Rehearsal {
    fn paths(&self) -> (PathBuf, PathBuf, PathBuf) {
        (
            self.0.join("work"),
            self.0.join("binding"),
            self.0.join("private"),
        )
    }

    fn prepare(f: &Fixture) -> (Self, String) {
        Self::prepare_with(f, || {})
    }

    fn prepare_with(f: &Fixture, before_intent: impl FnOnce()) -> (Self, String) {
        let (w, b, s) = (&f.workspace, &f.binding, &f.state);
        fs::write(w.join(SIDE), PRIOR).unwrap();
        fs::write(w.join("archive/unrelated"), b"leave alone").unwrap();
        before_intent();
        init_index(w, b, s).unwrap();
        refresh_index(w, b, s).unwrap();
        let view = capture_baseline(w, b).unwrap();
        let intent = prepare_sidecar_append(w, b, s, &append(&view)).unwrap();
        with_store(w, b, s, true, |db, v| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(EXTENSION)?;
            tx.pragma_update(None, "user_version", VERSION)?;
            commit_verified(tx, w, b, v)
        })
        .unwrap();
        (Self(w.parent().unwrap().into()), intent.changeset_id)
    }

    fn compensate(&self, forward: &str) -> Result<String> {
        let (w, b, s) = self.paths();
        with_store(&w, &b, &s, true, |db, v| {
            if db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))? != VERSION {
                return Err(Conflict);
            }
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let req = request(&tx, v, forward)?;
            if req.reverse
                || !req.completed
                || stage_present(&w)?
                || proof(&check_pair(v, EFFECT)?)? != recorded_proof(&tx, "append_history")?
            {
                return Err(Conflict);
            }
            let id = tx.query_one(
                "INSERT INTO pending_compensation(slot,forward_id) VALUES(1,?) RETURNING changeset_id",
                [forward],
                |r| r.get(0),
            )?;
            commit_verified(tx, &w, &b, v)?;
            Ok(id)
        })
    }

    fn resume(&self, id: &str) -> Result<()> {
        let (w, b, s) = self.paths();
        with_store(&w, &b, &s, true, |db, v| {
            if db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))? != VERSION {
                return Err(Conflict);
            }
            let recheck = || {
                let current = storage::verified(&w, &b).map_err(IndexError::Verification)?;
                if current.bytes != v.bytes || current.root != v.root {
                    return Err(Conflict);
                }
                Ok(current)
            };
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let req = request(&tx, v, id)?;
            let (before, after, pending, history, prefix) = if req.reverse {
                (
                    EFFECT,
                    PRIOR,
                    "pending_compensation",
                    "compensation_history",
                    "reverse-",
                )
            } else {
                (PRIOR, EFFECT, "pending_append", "append_history", "")
            };
            if req.completed {
                let expected = recorded_proof(&tx, history)?;
                if stage_present(&w)? || proof(&check_pair(&recheck()?, after)?)? != expected {
                    return Err(Conflict);
                }
                return Ok(());
            }
            let previous = req
                .reverse
                .then(|| recorded_proof(&tx, "append_history"))
                .transpose()?;
            let check_target = |current: &storage::Verified| {
                let side = check_pair(current, before)?;
                if let Some(expected) = previous
                    && proof(&side)? != expected
                {
                    return Err(Conflict);
                }
                identity(&side)
            };
            let recorded = tx
                .query_one(
                    "SELECT changeset_id,target,file,nonce FROM staged WHERE (compensation_slot IS 1)=?",
                    [req.reverse],
                    |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let (target, file, nonce) = if let Some((owner, target, file, nonce)) = recorded {
                if owner != id {
                    return Err(Conflict);
                }
                (target, file, nonce)
            } else {
                let target = check_target(&recheck()?)?;
                let source = if req.reverse {
                    "append_history"
                } else {
                    "pending_append"
                };
                let (prior, suffix): (Vec<u8>, Vec<u8>) =
                    tx.query_one(&format!("SELECT prior,suffix FROM {source}"), [], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?;
                let mut nonce = [0; 32];
                getrandom::fill(&mut nonce).map_err(|_| Conflict)?;
                let mut stage_file = File::from(
                    openat(
                        &v.archive,
                        ".milton-stage",
                        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
                        Mode::from_raw_mode(0o600),
                    )
                    .map_err(|_| Conflict)?,
                );
                fsetxattr(&stage_file, MARK, &nonce, XattrFlags::CREATE).map_err(|_| Conflict)?;
                stage_file.write_all(&prior)?;
                if !req.reverse {
                    stage_file.write_all(&suffix)?;
                }
                stage_file.sync_all()?;
                v.archive.sync_all()?;
                let file = identity(&stage_file)?;
                if proof(&v.open_file(STAGE).ok_or(Conflict)?)? != (file, nonce)
                    || v.read_sidecar(STAGE).ok_or(Conflict)?.as_bytes() != after
                {
                    return Err(Conflict);
                }
                tx.execute(
                    "INSERT INTO staged VALUES(1,?,?,?,?,?,?)",
                    (
                        id,
                        target,
                        file,
                        nonce,
                        (!req.reverse).then_some(1),
                        req.reverse.then_some(1),
                    ),
                )?;
                (target, file, nonce)
            };
            commit_verified(tx, &w, &b, v)?;
            checkpoint(&format!("{prefix}synced"));
            // A missing recorded stage can only be accepted at the verified destination.
            if stage_present(&w)? {
                let current = recheck()?;
                if check_target(&current)? != target
                    || proof(&current.open_file(STAGE).ok_or(Conflict)?)? != (file, nonce)
                    || current.read_sidecar(STAGE).ok_or(Conflict)?.as_bytes() != after
                {
                    return Err(Conflict);
                }
                // Cooperating writers are excluded; rename is not compare-and-swap.
                recheck()?;
                renameat(&v.archive, ".milton-stage", &v.archive, "nota.pdf.md")
                    .map_err(|_| Conflict)?;
            }
            v.archive.sync_all()?;
            checkpoint(&format!("{prefix}published"));
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if stage_present(&w)? || proof(&check_pair(&recheck()?, after)?)? != (file, nonce) {
                return Err(Conflict);
            }
            if request(&tx, v, id)? != req
                || tx.execute(
                    &format!(
                        "INSERT INTO {history} SELECT p.*,s.target,s.file,s.nonce
                         FROM {pending} p JOIN staged s USING(slot,changeset_id)
                         WHERE s.target=? AND s.file=? AND s.nonce=?"
                    ),
                    (target, file, nonce),
                )? != 1
            {
                return Err(Conflict);
            }
            tx.execute_batch(&format!("DELETE FROM staged; DELETE FROM {pending};"))?;
            commit_verified(tx, &w, &b, v)?;
            checkpoint(&format!("{prefix}completed"));
            Ok(())
        })
    }
}

// The child receives only a temporary parent, never a prepared workspace or request.
#[test]
fn writer() {
    if std::env::var_os("MILTON_TEST_STAGE").is_none() {
        return;
    }
    let f = fixture();
    let (run, id) = Rehearsal::prepare_with(&f, compiled_cli::wait_for_baseline);
    let id = if std::env::var("MILTON_TEST_STAGE")
        .unwrap()
        .starts_with("reverse-")
    {
        run.resume(&id).unwrap();
        fs::write(run.0.join("forward-id"), &id).unwrap();
        compiled_cli::wait_for_baseline();
        run.compensate(&id).unwrap()
    } else {
        id
    };
    fs::write(run.0.join("requested-id"), &id).unwrap();
    checkpoint("prepared");
    checkpoint("reverse-prepared");
    run.resume(&id).unwrap();
}

fn interrupt(parent: &Path, boundary: &str) -> (Rehearsal, String) {
    let (run, id, _) = interrupt_with(parent, boundary, None);
    (run, id)
}

fn interrupt_with(
    parent: &Path,
    boundary: &str,
    cli: Option<&Path>,
) -> (Rehearsal, String, Option<File>) {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    compiled_cli::configure_writer(&mut cmd, cli.is_some());
    cmd.args(["--exact", "index::tests::recovery::writer", "--nocapture"])
        .env("TMPDIR", parent)
        .env("MILTON_TEST_STAGE", boundary)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut original = None;
    let output = watched(&mut cmd, |child| {
        if let Some(cli) = cli {
            original = Some(compiled_cli::capture_before_interrupt(
                child,
                parent,
                cli,
                boundary.starts_with("reverse-"),
            ));
        } else {
            ready(child);
        }
        if !boundary.ends_with("prepared") {
            let run = child_rehearsal(parent);
            for dir in ["work", "private"] {
                assert!(matches!(
                    File::open(run.0.join(dir)).unwrap().try_lock_shared(),
                    Err(fs::TryLockError::WouldBlock)
                ));
            }
        }
        child.kill().unwrap();
    });
    assert_eq!(output.status.signal(), Some(9));
    let run = child_rehearsal(parent);
    let id = fs::read_to_string(run.0.join("requested-id")).unwrap();
    (run, id, original)
}

fn child_rehearsal(parent: &Path) -> Rehearsal {
    let mut entries = fs::read_dir(parent).unwrap();
    let run = Rehearsal(entries.next().unwrap().unwrap().path());
    assert!(entries.next().is_none());
    run
}

impl Rehearsal {
    fn inspect(&self, id: &str, boundary: &str) {
        let (w, b, s) = self.paths();
        let reverse = boundary.starts_with("reverse-");
        let boundary = boundary.trim_start_matches("reverse-");
        let completed = boundary == "completed";
        let staged = matches!(boundary, "synced" | "published");
        let published = completed || boundary == "published";
        let before = fixture::snapshot(&self.0);
        for _ in 0..2 {
            let pending = inspect_pending_append(&w, &b, &s).unwrap();
            assert_eq!(
                pending.as_ref().map(|p| p.changeset_id.as_str()),
                (!completed && !reverse).then_some(id)
            );
            with_store(&w, &b, &s, false, |db, v| {
                if reverse {
                    let forward = fs::read_to_string(self.0.join("forward-id"))?;
                    validate(db, v, &forward, true)?;
                    assert_ne!(id, forward);
                    if completed {
                        assert_ne!(
                            recorded_proof(db, "append_history")?.1,
                            recorded_proof(db, "compensation_history")?.1,
                            "compensation must not reuse the append nonce"
                        );
                    }
                    for (table, present) in [
                        ("pending_compensation", !completed),
                        ("compensation_history", completed),
                    ] {
                        assert_eq!(
                            db.prepare(&format!(
                                "SELECT 1 FROM {table} WHERE changeset_id=? AND forward_id=?"
                            ))?
                            .exists((id, &forward))?,
                            present
                        );
                    }
                } else {
                    validate(db, v, id, completed)?;
                }
                if staged {
                    let path = if published { SIDE } else { STAGE };
                    assert_eq!(
                        proof(&File::open(w.join(path))?)?,
                        recorded_proof(db, "staged")?
                    );
                }
                if completed || (reverse && !published) {
                    let history = if reverse && completed {
                        "compensation_history"
                    } else {
                        "append_history"
                    };
                    assert_eq!(
                        proof(&File::open(w.join(SIDE))?)?,
                        recorded_proof(db, history)?
                    );
                }
                let counts = db.query_one(
                    "SELECT (SELECT count(*) FROM staged), (SELECT count(*) FROM append_history)",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )?;
                assert_eq!(counts, (i64::from(staged), i64::from(completed || reverse)));
                Ok(())
            })
            .unwrap();
            assert_eq!(
                fs::read(w.join(SIDE)).unwrap(),
                if published != reverse { EFFECT } else { PRIOR }
            );
            assert_eq!(fs::read(w.join(ORIGINAL)).unwrap(), b"original");
            assert_eq!(
                fs::read(w.join("archive/unrelated")).unwrap(),
                b"leave alone"
            );
            if boundary == "synced" {
                assert_eq!(
                    fs::read(w.join(STAGE)).unwrap(),
                    if reverse { PRIOR } else { EFFECT }
                );
            } else {
                assert_eq!(
                    w.join(STAGE).symlink_metadata().unwrap_err().kind(),
                    std::io::ErrorKind::NotFound
                );
            }
            assert_eq!(fixture::snapshot(&self.0), before);
        }
    }
}

#[test]
fn kill_inspect_and_resume_at_each_boundary() {
    for prefix in ["", "reverse-"] {
        for boundary in ["prepared", "synced", "published", "completed"] {
            let parent = tempfile::tempdir().unwrap();
            let at = format!("{prefix}{boundary}");
            let done = format!("{prefix}completed");
            let (run, id) = interrupt(&parent.path().canonicalize().unwrap(), &at);
            run.inspect(&id, &at);
            let (w, b, s) = run.paths();
            let published = matches!(boundary, "published" | "completed");
            let old = File::open(w.join(SIDE)).unwrap();
            let expected = match boundary {
                "prepared" => None,
                "synced" => Some(proof(&File::open(w.join(STAGE)).unwrap()).unwrap()),
                _ => Some(proof(&old).unwrap()),
            };
            run.resume(&id).unwrap();
            run.inspect(&id, &done);
            let current = File::open(w.join(SIDE)).unwrap();
            let publication = proof(&current).unwrap();
            if let Some(expected) = expected {
                assert_eq!(publication, expected);
            }
            assert_eq!(
                identity(&old).unwrap() == identity(&current).unwrap(),
                published
            );
            let after = fixture::snapshot(&run.0);
            run.resume(&id).unwrap();
            assert_eq!(fixture::snapshot(&run.0), after);
            assert_eq!(
                proof(&File::open(w.join(SIDE)).unwrap()).unwrap(),
                publication
            );
            refresh_index(&w, &b, &s).unwrap();
            rebuild_index(&w, &b, &s).unwrap();
            run.inspect(&id, &done);
            if !prefix.is_empty() {
                let forward = fs::read_to_string(run.0.join("forward-id")).unwrap();
                run.refuses(&forward);
                assert!(matches!(run.compensate(&forward), Err(Conflict)));
            }
        }
    }
}

impl Rehearsal {
    fn refuses(&self, id: &str) {
        self.refuses_with("append_conflict", || self.resume(id));
    }

    fn refuses_with<T: std::fmt::Debug>(&self, code: &str, action: impl Fn() -> Result<T>) {
        let (w, _, _) = self.paths();
        let evidence = || {
            [SIDE, STAGE, "offline/nota.pdf.md", "saved", "evidence"].map(|path| {
                let path = w.join(path);
                let meta = path.symlink_metadata().ok()?;
                let mark = meta.is_file().then(|| {
                    let mut bytes = [0; 32];
                    let result = fgetxattr(File::open(&path).unwrap(), MARK, &mut bytes[..]);
                    (result, bytes)
                });
                Some((meta.dev(), meta.ino(), mark))
            })
        };
        let before = fixture::snapshot(&self.0);
        let proofs = evidence();
        for _ in 0..2 {
            assert_eq!(action().unwrap_err().code(), code);
            assert_eq!(fixture::snapshot(&self.0), before);
            assert_eq!(evidence(), proofs);
        }
    }
}

#[test]
fn altered_append_intent_cannot_be_staged() {
    for update in [
        "prior=X'00'",
        "suffix=X'01'",
        "proposed_sha256=expected_sha256",
        "original='archive/unrelated',sidecar='archive/unrelated.md'",
        "binding_sha256='different'",
    ] {
        let f = fixture();
        let (run, id) = Rehearsal::prepare(&f);
        Connection::open(f.state.join(STORE))
            .unwrap()
            .execute(&format!("UPDATE pending_append SET {update}"), [])
            .unwrap();
        run.refuses(&id);
    }
}

#[test]
fn conflicts_leave_intent_and_all_entries_untouched() {
    use std::os::unix::fs::symlink;
    for phase in ["append", "request compensation", "resume compensation"] {
        for case in [
            "wrong id",
            "marked stage",
            "stage",
            "dangling",
            "pair link",
            "original link",
            "original edit",
            "edit",
            "effect",
            "offline",
            "substitution",
        ] {
            let reverse = phase != "append";
            let f = fixture();
            let (run, mut id) = Rehearsal::prepare(&f);
            if reverse {
                run.resume(&id).unwrap();
            }
            if phase == "resume compensation" {
                id = run.compensate(&id).unwrap();
            }
            let w = &f.workspace;
            let after = if reverse { PRIOR } else { EFFECT };
            match case {
                "wrong id" => id.push('0'),
                "stage" | "marked stage" => {
                    fs::write(w.join(STAGE), after).unwrap();
                    if case == "marked stage" {
                        fsetxattr(
                            File::open(w.join(STAGE)).unwrap(),
                            MARK,
                            &[7; 32],
                            XattrFlags::CREATE,
                        )
                        .unwrap();
                    }
                }
                "dangling" => symlink("missing", w.join(STAGE)).unwrap(),
                "pair link" => {
                    fs::rename(w.join(SIDE), w.join("saved")).unwrap();
                    symlink("../saved", w.join(SIDE)).unwrap();
                }
                "original link" => fs::hard_link(w.join(ORIGINAL), w.join("alias")).unwrap(),
                "original edit" => fs::write(w.join(ORIGINAL), b"edit").unwrap(),
                "edit" => fs::write(w.join(SIDE), b"edit").unwrap(),
                "effect" => fs::write(w.join(SIDE), after).unwrap(),
                "offline" | "substitution" => {
                    fs::rename(w.join("archive"), w.join("offline")).unwrap();
                    if case == "substitution" {
                        fs::create_dir(w.join("archive")).unwrap();
                        for entry in fs::read_dir(w.join("offline")).unwrap() {
                            let entry = entry.unwrap();
                            fs::copy(entry.path(), w.join("archive").join(entry.file_name()))
                                .unwrap();
                        }
                    }
                }
                _ => unreachable!(),
            }
            let code = if matches!(case, "offline" | "substitution") {
                "unverified_archive"
            } else {
                "append_conflict"
            };
            if phase == "request compensation" {
                run.refuses_with(code, || run.compensate(&id));
            } else {
                run.refuses_with(code, || run.resume(&id));
            }
        }
    }
}

#[test]
fn matching_bytes_do_not_establish_stage_or_publication_ownership() {
    for (boundary, path) in [
        ("synced", STAGE),
        ("published", SIDE),
        ("completed", SIDE),
        ("reverse-prepared", SIDE),
        ("reverse-synced", SIDE),
        ("reverse-synced", STAGE),
        ("reverse-published", SIDE),
        ("reverse-completed", SIDE),
    ] {
        let parent = tempfile::tempdir().unwrap();
        let (run, id) = interrupt(&parent.path().canonicalize().unwrap(), boundary);
        let (w, _, _) = run.paths();
        let entry = w.join(path);
        let file = File::open(&entry).unwrap();
        let bytes = fs::read(&entry).unwrap();
        let (_, nonce) = proof(&file).unwrap();
        fs::write(&entry, b"later edit").unwrap();
        run.refuses(&id);
        fs::write(&entry, &bytes).unwrap();
        fsetxattr(&file, MARK, &[0; 32], XattrFlags::REPLACE).unwrap();
        let refuse = || {
            run.refuses(&id);
            if boundary == "completed" {
                run.refuses_with("append_conflict", || run.compensate(&id));
            }
        };
        refuse();
        fs::rename(&entry, w.join("evidence")).unwrap();
        fs::write(&entry, bytes).unwrap();
        refuse();
        fsetxattr(
            File::open(&entry).unwrap(),
            MARK,
            &nonce,
            XattrFlags::CREATE,
        )
        .unwrap();
        refuse();
    }
}

#[test]
fn staged_retries_recheck_both_revisions_and_never_recreate_a_missing_stage() {
    for (boundary, before, after) in [("synced", PRIOR, EFFECT), ("reverse-synced", EFFECT, PRIOR)]
    {
        let parent = tempfile::tempdir().unwrap();
        let (run, id) = interrupt(&parent.path().canonicalize().unwrap(), boundary);
        let (w, _, _) = run.paths();
        for (path, bytes) in [
            (ORIGINAL, b"original".as_slice()),
            (SIDE, before),
            (STAGE, after),
        ] {
            fs::write(w.join(path), b"edit").unwrap();
            run.refuses(&id);
            fs::write(w.join(path), bytes).unwrap();
        }
        fs::rename(w.join(STAGE), w.join("evidence")).unwrap();
        run.refuses(&id);
        fs::write(w.join(SIDE), after).unwrap();
        run.refuses(&id);
    }
}

#[test]
fn compensation_requires_a_completed_append_and_records_a_distinct_request() {
    let f = fixture();
    let (run, forward) = Rehearsal::prepare(&f);
    assert!(matches!(run.compensate(&forward), Err(Conflict)));
    run.resume(&forward).unwrap();
    let id = run.compensate(&forward).unwrap();
    assert_ne!(id, forward);
    assert_eq!(fs::read(f.workspace.join(SIDE)).unwrap(), EFFECT);
    let db = Connection::open(f.state.join(STORE)).unwrap();
    assert!(
        db.prepare("SELECT 1 FROM pending_compensation WHERE changeset_id=? AND forward_id=?")
            .unwrap()
            .exists((&id, &forward))
            .unwrap()
    );
    run.refuses_with("append_conflict", || run.compensate(&forward));
    run.refuses(&forward);
}

#[test]
fn history_cannot_be_replaced_or_edited() {
    let f = fixture();
    let (run, id) = Rehearsal::prepare(&f);
    run.resume(&id).unwrap();
    assert_eq!(fs::read(f.workspace.join(SIDE)).unwrap(), EFFECT);
    assert_eq!(
        inspect_pending_append(&f.workspace, &f.binding, &f.state).unwrap(),
        None
    );
    run.inspect(&id, "completed");
    let reverse = run.compensate(&id).unwrap();
    run.resume(&reverse).unwrap();
    with_store(&f.workspace, &f.binding, &f.state, true, |db, _| {
        for sql in [
            "UPDATE compensation_history SET nonce=X'00'",
            "DELETE FROM compensation_history",
            "INSERT OR REPLACE INTO compensation_history SELECT * FROM compensation_history",
            "UPDATE append_history SET suffix=X'00'",
            "DELETE FROM append_history",
            "INSERT OR REPLACE INTO append_history SELECT * FROM append_history",
        ] {
            assert!(db.execute(sql, []).is_err(), "{sql}");
        }
        Ok(())
    })
    .unwrap();
    run.resume(&reverse).unwrap();
}
