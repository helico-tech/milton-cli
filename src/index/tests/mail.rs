use super::*;
use crate::{
    MailCancellation, MailImport, MailImportStatus, MailState, cancel_mail_import, import_mail,
    list_mail,
};
use std::os::unix::fs::symlink;

const RAW: &str = "From: synthetic@example.test\nSubject: Recovery fixture\n\
    Content-Type: multipart/mixed; boundary=example\n\n--example\n\
    Content-Type: application/octet-stream\nContent-Disposition: attachment; filename=sample.bin\n\n\
    synthetic attachment bytes\n--example--\n";

const IMPORT_POINTS: &[(&str, bool, bool)] = &[
    // Checkpoint, journal present, final directory published.
    ("mail_intent_commit", true, false),
    ("mail_intent_recorded", false, false),
    ("mail_stage_created", false, false),
    ("mail_half_message", false, false),
    ("mail_half_attachment", false, false),
    ("mail_file_synced", false, false),
    ("mail_files_written", false, false),
    ("mail_stage_synced", false, false),
    ("mail_stage_verified", false, false),
    ("mail_parents_ready", false, false),
    ("mail_renamed", false, true),
    ("mail_archive_synced", false, true),
    ("mail_verified", false, true),
    ("mail_completion_commit", true, true),
    ("mail_completed", false, true),
];

pub(super) fn child_operation(stage: &str) {
    let (w, b, s) = (
        Path::new("work"),
        Path::new("binding"),
        Path::new("private"),
    );
    if stage.starts_with("mail_cancel") {
        cancel_mail_import(w, b, s).unwrap();
    } else {
        let result = import_mail(w, b, s, Path::new("sample.eml"));
        match stage {
            "mail_failed_write" => assert_eq!(result.unwrap_err().code(), "mail_io_failed"),
            "mail_stage_verified" if std::env::var_os("MILTON_TEST_MAIL_OFFLINE").is_some() => {
                assert_eq!(result.unwrap_err().code(), "unverified_archive");
            }
            "mail_parents_ready" if std::env::var_os("MILTON_TEST_REUSED_DRIFT").is_some() => {
                assert_eq!(result.unwrap_err().code(), "mail_import_conflict");
            }
            _ => {
                result.unwrap();
            }
        }
    }
    println!("MAIL CHECKED {stage}");
}

fn archive(f: &Fixture) -> std::path::PathBuf {
    f.workspace.join("archive")
}
fn eml(f: &Fixture) -> std::path::PathBuf {
    f.binding.with_file_name("sample.eml")
}
fn paths(f: &Fixture) -> (&Path, &Path, &Path) {
    (&f.workspace, &f.binding, &f.state)
}

fn store() -> Fixture {
    let f = fixture();
    let (w, b, s) = paths(&f);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    fs::write(eml(&f), RAW).unwrap();
    f
}

fn import(f: &Fixture) -> Result<MailImport> {
    let (w, b, s) = paths(f);
    import_mail(w, b, s, &eml(f))
}

fn stage(f: &Fixture) -> std::path::PathBuf {
    fs::read_dir(archive(f))
        .unwrap()
        .map(|e| e.unwrap())
        .find(|e| e.file_name().to_str().unwrap().starts_with(".milton-mail-"))
        .unwrap()
        .path()
}

fn kill(f: &Fixture, stage: &str) {
    let output = watched(&mut initializer(f, stage), |child| {
        ready(child);
        if stage == "mail_stage_created" {
            let (w, b, s) = paths(f);
            assert_eq!(list_mail(w, b, s).unwrap_err().code(), "index_busy");
        }
        child.kill().unwrap();
    });
    assert_eq!(output.status.signal(), Some(9), "{stage}: {output:?}");
}

#[test]
fn kill_at_each_import_boundary_and_resume_exactly_once() {
    let uninterrupted = store();
    let message = import(&uninterrupted).unwrap().message;
    let expected_archive = fixture::snapshot(&archive(&uninterrupted));
    let (w, b, s) = paths(&uninterrupted);
    let expected_list = serde_json::to_value(list_mail(w, b, s).unwrap()).unwrap();
    for &(point, journal, published) in IMPORT_POINTS {
        let f = store();
        let (w, b, s) = paths(&f);
        kill(&f, point);
        if journal {
            assert_eq!(
                list_mail(w, b, s).unwrap_err().code(),
                "interrupted_commit",
                "{point}"
            );
            assert!(recover_index(w, b, s).unwrap().recovered, "{point}");
        }
        let folder = archive(&f).join(&message.folder);
        assert_eq!(folder.exists(), published, "{point}");
        let listing = list_mail(w, b, s).unwrap();
        if point == "mail_intent_commit" {
            assert!(listing.messages.is_empty());
        } else {
            let state = match (point, published) {
                ("mail_completed", _) => MailState::Imported,
                (_, true) => MailState::Published,
                (_, false) => MailState::Pending,
            };
            assert_eq!(listing.messages[0].state, state, "{point}");
        }
        assert_eq!(listing.attachments.len(), usize::from(published), "{point}");
        if point == "mail_half_message" || point == "mail_half_attachment" {
            let filename = if point == "mail_half_message" {
                "message.eml"
            } else {
                "sample.bin"
            };
            let staged = fs::read(stage(&f).join(filename)).unwrap();
            let saved =
                fs::read(archive(&uninterrupted).join(&message.folder).join(filename)).unwrap();
            assert_eq!(staged, &saved[..saved.len() / 2]);
        }
        if published {
            assert_eq!(
                fixture::snapshot(&folder),
                fixture::snapshot(&archive(&uninterrupted).join(&message.folder))
            );
        }
        assert_eq!(
            import(&f).unwrap().status,
            if point == "mail_completed" {
                MailImportStatus::AlreadyImported
            } else {
                MailImportStatus::Imported
            }
        );
        assert_eq!(fixture::snapshot(&archive(&f)), expected_archive, "{point}");
        assert_eq!(
            serde_json::to_value(list_mail(w, b, s).unwrap()).unwrap(),
            expected_list,
            "{point}"
        );
        assert_eq!(fs::read(eml(&f)).unwrap(), RAW.as_bytes());
    }
}

#[test]
fn unsafe_or_occupied_stages_and_destinations_stop_without_mutation() {
    let reference = store();
    let folder = import(&reference).unwrap().message.folder;
    for interference in [
        "extra file",
        "link",
        "hard link",
        "directory",
        "stage changed",
        "occupied",
        "destination link",
    ] {
        let f = store();
        let (w, b, s) = paths(&f);
        kill(&f, "mail_parents_ready");
        let staging = stage(&f);
        let original = staging.join("sample.bin");
        let destination = archive(&f).join(&folder);
        let canary = f.binding.with_file_name("canary");
        fs::write(&canary, b"keep me").unwrap();
        match interference {
            "extra file" => fs::write(staging.join("stranger"), b"not ours").unwrap(),
            "link" => {
                fs::remove_file(&original).unwrap();
                symlink(&canary, original).unwrap();
            }
            "hard link" => {
                fs::remove_file(&original).unwrap();
                fs::hard_link(&canary, original).unwrap();
            }
            "directory" => {
                fs::remove_file(&original).unwrap();
                fs::create_dir(original).unwrap();
            }
            "stage changed" => {
                fs::rename(&staging, archive(&f).join("staging-moved")).unwrap();
                fs::create_dir(&staging).unwrap();
                fs::write(staging.join("other"), b"keep me too").unwrap();
            }
            "occupied" => {
                fs::create_dir(&destination).unwrap();
                fs::write(destination.join("message.eml"), b"different bytes").unwrap();
            }
            "destination link" => symlink(&canary, destination).unwrap(),
            _ => unreachable!(),
        }
        let before = f.snapshot();
        assert_eq!(
            list_mail(w, b, s).unwrap().messages[0].state,
            MailState::Conflict,
            "{interference}"
        );
        assert_eq!(
            import(&f).unwrap_err().code(),
            "mail_import_conflict",
            "{interference}"
        );
        assert_eq!(
            cancel_mail_import(w, b, s).unwrap_err().code(),
            "mail_import_conflict",
            "{interference}"
        );
        assert_eq!(f.snapshot(), before, "{interference}");
    }
}

#[test]
fn retry_rewrites_expected_stage_bytes_but_needs_original_input_until_publication() {
    let f = store();
    let (w, b, s) = paths(&f);
    kill(&f, "mail_files_written");
    fs::write(stage(&f).join("sample.bin"), b"wrong leftover bytes").unwrap();
    fs::write(eml(&f), RAW.replace("fixture", "changed")).unwrap();
    let before = f.snapshot();
    assert_eq!(import(&f).unwrap_err().code(), "mail_import_in_progress");
    assert_eq!(f.snapshot(), before);
    fs::remove_file(eml(&f)).unwrap();
    let before = f.snapshot();
    assert_eq!(import(&f).unwrap_err().code(), "mail_invalid_file");
    assert_eq!(f.snapshot(), before);
    fs::write(eml(&f), RAW).unwrap();
    kill(&f, "mail_renamed");
    fs::remove_file(eml(&f)).unwrap();
    assert_eq!(
        cancel_mail_import(w, b, s).unwrap_err().code(),
        "mail_already_published"
    );
    let report = import(&f).unwrap();
    let folder = archive(&f).join(report.message.folder);
    assert_eq!(
        fs::read(folder.join("message.eml")).unwrap(),
        RAW.as_bytes()
    );
    assert_eq!(
        fs::read(folder.join("sample.bin")).unwrap(),
        b"synthetic attachment bytes"
    );
    assert!(!eml(&f).exists());
}

fn reused_file(f: &Fixture) -> std::path::PathBuf {
    let path = archive(f).join("already-filed.bin");
    fs::write(&path, b"synthetic attachment bytes").unwrap();
    path
}

#[test]
fn verified_publication_can_finish_after_a_reused_file_moves_or_changes() {
    for (point, moved) in [("mail_renamed", true), ("mail_verified", false)] {
        let f = store();
        let (w, b, s) = paths(&f);
        let reused = reused_file(&f);
        kill(&f, point);
        if moved {
            fs::rename(&reused, reused.with_file_name("moved.bin")).unwrap();
        } else {
            fs::write(&reused, b"Synthetic attachment bytes").unwrap();
        }
        fs::remove_file(eml(&f)).unwrap();
        let published = list_mail(w, b, s).unwrap();
        assert_eq!(published.messages[0].state, MailState::Published);
        let folder = archive(&f).join(&published.messages[0].message.folder);
        let before = fixture::snapshot(&archive(&f));
        assert_eq!(
            cancel_mail_import(w, b, s).unwrap_err().code(),
            "mail_already_published"
        );
        let saved = import(&f).unwrap();
        assert_eq!(saved.status, MailImportStatus::Imported);
        let part = &saved.message.parts[0];
        assert_eq!(part.action, crate::MailPartAction::Reused);
        assert_eq!(part.path.as_deref(), Some("already-filed.bin"));
        assert_eq!(
            fs::read(folder.join("message.eml")).unwrap(),
            RAW.as_bytes()
        );
        assert_eq!(fixture::snapshot(&archive(&f)), before);
        let listing = list_mail(w, b, s).unwrap();
        assert_eq!(listing.messages[0].state, MailState::Imported);
        assert_eq!(listing.attachments[0].messages, [saved.message.sha256]);
        refresh_index(w, b, s).unwrap();
    }
}

#[test]
fn drift_in_a_reused_file_blocks_publication_and_can_be_cancelled() {
    let f = store();
    let (w, b, s) = paths(&f);
    let reused = reused_file(&f);
    let edited = b"Synthetic attachment bytes";
    let output = watched(
        initializer(&f, "mail_parents_ready").env("MILTON_TEST_REUSED_DRIFT", "1"),
        |child| {
            ready(child);
            fs::write(&reused, edited).unwrap();
            child.stdin.take().unwrap().write_all(b"1").unwrap();
        },
    );
    assert!(output.status.success(), "{output:?}");
    let listing = list_mail(w, b, s).unwrap();
    assert_eq!(listing.messages[0].state, MailState::Pending);
    assert!(listing.attachments.is_empty());
    let folder = archive(&f).join(&listing.messages[0].message.folder);
    assert!(!folder.exists());
    let before = f.snapshot();
    assert_eq!(import(&f).unwrap_err().code(), "mail_import_conflict");
    assert_eq!(f.snapshot(), before);
    assert!(matches!(
        cancel_mail_import(w, b, s).unwrap(),
        MailCancellation::Cancelled { .. }
    ));
    assert_eq!(fs::read(&reused).unwrap(), edited);
    assert_eq!(fs::read(eml(&f)).unwrap(), RAW.as_bytes());
    assert!(!folder.exists());
    assert_eq!(
        list_mail(w, b, s).unwrap().messages[0].state,
        MailState::Cancelled
    );
    refresh_index(w, b, s).unwrap();
}

#[test]
fn cancellation_recovers_at_every_boundary_and_allows_same_mail_again() {
    for point in [
        "mail_cancel_verified",
        "mail_cancel_unlinked",
        "mail_cancel_stage_removed",
        "mail_cancel_synced",
        "mail_cancel_commit",
        "mail_cancelled",
    ] {
        let f = store();
        let (w, b, s) = paths(&f);
        let original = fixture::snapshot(&archive(&f));
        kill(&f, "mail_files_written");
        fs::remove_file(eml(&f)).unwrap();
        kill(&f, point);
        if point == "mail_cancel_commit" {
            assert_eq!(list_mail(w, b, s).unwrap_err().code(), "interrupted_commit");
            recover_index(w, b, s).unwrap();
        }
        let listing = list_mail(w, b, s).unwrap();
        assert_eq!(
            listing.messages[0].state,
            if point == "mail_cancelled" {
                MailState::Cancelled
            } else {
                MailState::Pending
            }
        );
        assert!(listing.attachments.is_empty());
        let report = cancel_mail_import(w, b, s).unwrap();
        assert_eq!(
            matches!(report, MailCancellation::Cancelled { .. }),
            point != "mail_cancelled"
        );
        assert!(matches!(
            cancel_mail_import(w, b, s).unwrap(),
            MailCancellation::NothingPending
        ));
        assert_eq!(fixture::snapshot(&archive(&f)), original);
        assert!(!eml(&f).exists());
        fs::write(eml(&f), RAW).unwrap();
        assert_eq!(import(&f).unwrap().status, MailImportStatus::Imported);
        let listing = list_mail(w, b, s).unwrap();
        assert_eq!(listing.messages[0].state, MailState::Cancelled);
        assert_eq!(listing.messages[1].state, MailState::Imported);
        assert_eq!(listing.attachments[0].messages.len(), 1);
    }
}

#[test]
fn interrupted_write_and_missing_archive_fail_closed_and_retry() {
    let f = store();
    let (w, b, s) = paths(&f);
    let mut write = initializer(&f, "mail_failed_write");
    let output = watched(write.env("MILTON_TEST_MAIL_WRITE_FAIL", "1"), |_| {});
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("MAIL CHECKED mail_failed_write")
    );
    let bytes = fs::read(stage(&f).join("message.eml")).unwrap();
    assert_eq!(bytes, &RAW.as_bytes()[..RAW.len() / 2]);
    assert!(!archive(&f).join("mail").exists());
    let path = archive(&f);
    let moved = f.binding.with_file_name("disconnected");
    let output = watched(
        initializer(&f, "mail_stage_verified").env("MILTON_TEST_MAIL_OFFLINE", "1"),
        |child| {
            ready(child);
            fs::rename(&path, &moved).unwrap();
            child.stdin.take().unwrap().write_all(b"1").unwrap();
        },
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(import(&f).unwrap_err().code(), "unverified_archive");
    assert_eq!(list_mail(w, b, s).unwrap_err().code(), "unverified_archive");
    assert!(!path.exists() && !moved.join("mail").exists());
    assert_eq!(fs::read(eml(&f)).unwrap(), RAW.as_bytes());
    fs::rename(&moved, &path).unwrap();
    assert_eq!(import(&f).unwrap().status, MailImportStatus::Imported);
}

#[test]
fn filing_and_mail_block_each_other_but_not_reads() {
    let f = store();
    let (w, b, s) = paths(&f);
    filing_tests::prepare_rule_child(&f, "invoice");
    let plan = filing_tests::plan(w, b, s).unwrap();
    crate::approve_filing(w, b, s, &plan.plan_id).unwrap();
    kill(&f, "mail_intent_recorded");
    let before = f.snapshot();
    for error in [
        refresh_index(w, b, s).unwrap_err(),
        filing_tests::plan(w, b, s).unwrap_err(),
        crate::approve_filing(w, b, s, &plan.plan_id).unwrap_err(),
        crate::apply_filing(w, b, s, &plan.plan_id).unwrap_err(),
        crate::undo_filing(w, b, s, &plan.plan_id).unwrap_err(),
    ] {
        assert_eq!(error.code(), "mail_import_in_progress");
        assert!(
            error.to_string().contains("milton mail import")
                && error.to_string().contains("milton mail cancel")
        );
    }
    crate::list_filing(w, b, s).unwrap();
    list_mail(w, b, s).unwrap();
    assert_eq!(f.snapshot(), before);
    cancel_mail_import(w, b, s).unwrap();
    filing_tests::kill_filing(&f, &plan, "filing_first_move", false);
    let before = f.snapshot();
    assert_eq!(import(&f).unwrap_err().code(), "filing_in_progress");
    assert_eq!(
        cancel_mail_import(w, b, s).unwrap_err().code(),
        "filing_in_progress"
    );
    assert_eq!(
        list_mail(w, b, s).unwrap().messages[0].state,
        MailState::Cancelled
    );
    assert_eq!(f.snapshot(), before);
    crate::undo_filing(w, b, s, &plan.plan_id).unwrap();
    assert_eq!(import(&f).unwrap().status, MailImportStatus::Imported);
}

#[test]
fn schema_nine_refresh_preserves_earlier_records_and_enables_mail() {
    let f = store();
    let (w, b, s) = paths(&f);
    let db = Connection::open(s.join(STORE)).unwrap();
    db.execute_batch("DROP TABLE mail_imports; PRAGMA user_version=9")
        .unwrap();
    drop(db);
    filing_tests::prepare_rule_child(&f, "invoice");
    let plan = filing_tests::plan(w, b, s).unwrap();
    crate::approve_filing(w, b, s, &plan.plan_id).unwrap();
    crate::apply_filing(w, b, s, &plan.plan_id).unwrap();
    crate::undo_filing(w, b, s, &plan.plan_id).unwrap();
    let old = crate::inspect_index(w, b, s).unwrap();
    crate::assert_document(
        w,
        b,
        s,
        &old.generation,
        &[vec![crate::OccurrenceId(
            old.occurrences[0].occurrence_id.0.clone(),
        )]],
    )
    .unwrap();
    let before = serde_json::to_value(crate::list_filing(w, b, s).unwrap()).unwrap();
    let asserted = serde_json::to_value(crate::inspect_index(w, b, s).unwrap()).unwrap();
    assert_eq!(index_status(w, b, s).unwrap().schema_version, 9);
    assert_eq!(import(&f).unwrap_err().code(), "index_not_refreshed");
    assert_eq!(
        list_mail(w, b, s).unwrap_err().code(),
        "index_not_refreshed"
    );
    let archive_before = fixture::snapshot(&archive(&f));
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 10);
    assert_eq!(fixture::snapshot(&archive(&f)), archive_before);
    assert_eq!(
        serde_json::to_value(crate::list_filing(w, b, s).unwrap()).unwrap(),
        before
    );
    let refreshed = serde_json::to_value(crate::inspect_index(w, b, s).unwrap()).unwrap();
    assert_eq!(asserted["assertions"], refreshed["assertions"]);
    assert_eq!(
        asserted["occurrences"][0]["occurrence_id"],
        refreshed["occurrences"][0]["occurrence_id"]
    );
    assert!(list_mail(w, b, s).unwrap().messages.is_empty());
    import(&f).unwrap();
}
