use super::*;
use crate::{
    FilingPlan, FilingRequest, FilingState, apply_filing, approve_filing, list_filing, plan_filing,
    undo_filing,
};
use std::os::unix::fs::PermissionsExt;

pub(super) fn plan(w: &Path, b: &Path, s: &Path) -> Result<FilingPlan> {
    let view = crate::inspect_index(w, b, s)?;
    let binding = std::path::absolute(b).unwrap();
    let dir = binding.parent().unwrap();
    Ok(plan_filing(
        w,
        b,
        s,
        &FilingRequest {
            generation: &view.generation,
            occurrence_id: &view.occurrences[0].occurrence_id,
            rule: &dir.join("rule.lua"),
            categories: &["invoice".into(), "statement".into()],
            executable: &dir.join("rule-child"),
        },
    )?
    .unwrap())
}

pub(super) fn prepare_rule_child(f: &Fixture, category: &str) {
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let view = crate::inspect_index(w, b, s).unwrap();
    let version = if index_status(w, b, s).unwrap().schema_version >= 14 {
        // The default fixture is a .pdf with no PDF header, so no tools run.
        assert!(
            crate::read_documents(w, b, s, false, |_, _, _| {})
                .unwrap()
                .stopped
                .is_none()
        );
        3
    } else {
        2
    };
    let original = fs::read(w.join(&view.occurrences[0].path)).unwrap();
    let exe = b.with_file_name("rule-child");
    fs::write(b.with_file_name("rule.lua"), "return 'invoice'").unwrap();
    // Synthetic transport fixture for the commit-only test. CLI tests run actual Lua.
    let candidate = serde_json::json!({"version":version,"category":category,"generation":view.generation,
        "occurrence_id":view.occurrences[0].occurrence_id,
        "sha256":crate::baseline::hex(&Sha256::digest(&original))});
    fs::write(
        &exe,
        format!("#!/bin/sh\nset -e\n/bin/cat >/dev/null\nprintf '%s' '{candidate}'\n"),
    )
    .unwrap();
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
}

fn propose(f: &Fixture) -> FilingPlan {
    plan(&f.workspace, &f.binding, &f.state).unwrap()
}

fn approve(f: &Fixture, plan: &FilingPlan) {
    approve_filing(&f.workspace, &f.binding, &f.state, &plan.plan_id).unwrap();
}

#[test]
fn killed_plan_and_approval_commits_roll_back_separately() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let sources = fixture::snapshot(w);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    prepare_rule_child(&f, "invoice");
    let before = f.snapshot();
    kill_at_journal(&f, "filing_plan");
    assert!(matches!(
        list_filing(w, b, s),
        Err(IndexError::InterruptedCommit)
    ));
    assert!(recover_index(w, b, s).unwrap().recovered);
    assert_eq!(f.snapshot(), before);
    assert!(list_filing(w, b, s).unwrap().is_empty());
    let saved = plan(w, b, s).unwrap();
    let proposed = f.snapshot();
    kill_at_journal(&f, "filing_approval");
    assert!(matches!(
        approve_filing(w, b, s, &saved.plan_id),
        Err(IndexError::InterruptedCommit)
    ));
    assert!(recover_index(w, b, s).unwrap().recovered);
    assert_eq!(f.snapshot(), proposed);
    assert_eq!(
        list_filing(w, b, s).unwrap()[0].state,
        FilingState::Proposed
    );
    assert_eq!(
        approve_filing(w, b, s, &saved.plan_id).unwrap().plan_id,
        saved.plan_id
    );
    assert_eq!(
        list_filing(w, b, s).unwrap()[0].state,
        FilingState::Approved
    );
    assert_eq!(fixture::snapshot(w), sources);
}

const KILL_POINTS: [(&str, usize, bool, bool); 8] = [
    // Checkpoint, number of renames already made, journal present, final record committed.
    ("filing_intent_commit", 0, true, false),
    ("filing_intent_recorded", 0, false, false),
    ("filing_folders_ready", 0, false, false),
    ("filing_first_move", 1, false, false),
    ("filing_moves_done", 2, false, false),
    ("filing_synced", 2, false, false),
    ("filing_completion_commit", 2, true, false),
    ("filing_completed", 2, false, true),
];

fn planned_archive() -> (Fixture, FilingPlan) {
    let f = fixture();
    init_index(&f.workspace, &f.binding, &f.state).unwrap();
    refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    prepare_rule_child(&f, "invoice");
    let plan = propose(&f);
    approve(&f, &plan);
    (f, plan)
}

pub(super) fn kill_filing(f: &Fixture, plan: &FilingPlan, stage: &str, undo: bool) {
    let mut cmd = initializer(f, stage);
    cmd.env("MILTON_TEST_FILING_PLAN", &plan.plan_id);
    if undo {
        cmd.env("MILTON_TEST_FILING_UNDO", "1");
    }
    let output = watched(&mut cmd, |child| {
        ready(child);
        child.kill().unwrap();
    });
    assert_eq!(output.status.signal(), Some(9), "{stage}: {output:?}");
}

fn file_stamp(path: &Path) -> (Vec<u8>, u64, u64, std::time::SystemTime) {
    let meta = path.metadata().unwrap();
    (
        fs::read(path).unwrap(),
        meta.dev(),
        meta.ino(),
        meta.modified().unwrap(),
    )
}

#[test]
fn killed_filing_can_continue_at_every_boundary() {
    for undo in [false, true] {
        for (stage, already_moved, journal, committed) in KILL_POINTS {
            let (f, plan) = planned_archive();
            let (w, b, s, id) = (&f.workspace, &f.binding, &f.state, &plan.plan_id);
            let pair = [
                &plan.evidence.original,
                plan.evidence.sidecar.as_ref().unwrap(),
            ];
            let archive = w.join("archive");
            let evidence = pair.map(|m| file_stamp(&archive.join(&m.from)));
            let assert_locations = |moves: usize| {
                for (i, m) in pair.iter().enumerate() {
                    let order = if undo { 1 - i } else { i };
                    let (at, free) = if (order < moves) != undo {
                        (&m.to, &m.from)
                    } else {
                        (&m.from, &m.to)
                    };
                    assert_eq!(file_stamp(&archive.join(at)), evidence[i], "{stage}");
                    assert!(!archive.join(free).exists(), "duplicate at {stage}");
                }
            };
            if undo {
                apply_filing(w, b, s, id).unwrap();
            }
            kill_filing(&f, &plan, stage, undo);
            assert_locations(already_moved);
            let folder_exists =
                undo || !matches!(stage, "filing_intent_commit" | "filing_intent_recorded");
            assert_eq!(archive.join("invoice").is_dir(), folder_exists, "{stage}");
            let before = fixture::snapshot(&archive);
            if journal {
                assert_eq!(
                    list_filing(w, b, s).unwrap_err().code(),
                    "interrupted_commit"
                );
                let again = if undo { undo_filing } else { apply_filing };
                assert_eq!(again(w, b, s, id).unwrap_err().code(), "interrupted_commit");
            }
            assert_eq!(
                recover_index(w, b, s).unwrap().recovered,
                journal,
                "{stage}"
            );
            assert_eq!(
                fixture::snapshot(&archive),
                before,
                "index recover moved files at {stage}"
            );
            assert_locations(already_moved);
            let terminal = if undo {
                FilingState::Undone
            } else {
                FilingState::Applied
            };
            let listed = list_filing(w, b, s).unwrap().remove(0);
            assert_eq!(listed.plan, plan);
            assert_eq!(
                listed.state,
                if committed {
                    if undo {
                        FilingState::Undone
                    } else {
                        FilingState::Applied
                    }
                } else if stage == "filing_intent_commit" {
                    if undo {
                        FilingState::Applied
                    } else {
                        FilingState::Approved
                    }
                } else {
                    FilingState::Interrupted
                },
                "{stage}"
            );
            let again = if undo { undo_filing } else { apply_filing };
            let result = again(w, b, s, id);
            if committed {
                assert_eq!(
                    result.unwrap_err().code(),
                    if undo {
                        "plan_undone"
                    } else {
                        "plan_already_applied"
                    }
                );
            } else {
                assert_eq!(result.unwrap().moves.len(), 2 - already_moved, "{stage}");
            }
            assert_eq!(list_filing(w, b, s).unwrap()[0].state, terminal);
            assert_locations(2);
        }
    }
}

#[test]
fn document_text_path_link_commits_with_completed_filing_in_both_directions() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    fs::write(w.join("archive/nota.pdf"), b"\x89PNG\r\n\x1a\nsynthetic").unwrap();
    let ocr = b.with_file_name("tesseract");
    fs::write(&ocr, "#!/bin/sh\nif [ \"$1\" = --list-langs ]; then printf 'eng\\nosd\\n'; else /bin/cat >/dev/null; printf 'Factuur'; fi\n").unwrap();
    fs::set_permissions(ocr, PermissionsExt::from_mode(0o700)).unwrap();
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    assert!(
        watched(
            initializer(&f, "document_text_commit").env("PATH", b.parent().unwrap()),
            |child| {
                ready(child);
                child.stdin.take().unwrap().write_all(b"x").unwrap();
            },
        )
        .status
        .success()
    );
    prepare_rule_child(&f, "invoice");
    let plan = propose(&f);
    approve(&f, &plan);
    for (undo, target) in [(false, "invoice/nota.pdf"), (true, "nota.pdf")] {
        kill_filing(&f, &plan, "filing_completion_commit", undo);
        assert_eq!(
            crate::read_document_text(w, b, s, target)
                .unwrap_err()
                .code(),
            "interrupted_commit"
        );
        assert!(recover_index(w, b, s).unwrap().recovered);
        assert_eq!(
            crate::read_document_text(w, b, s, target)
                .unwrap_err()
                .code(),
            "document_text_unavailable"
        );
        let resume = if undo { undo_filing } else { apply_filing };
        assert!(resume(w, b, s, &plan.plan_id).unwrap().moves.is_empty());
        assert_eq!(
            crate::read_document_text(w, b, s, target).unwrap().text,
            "Factuur"
        );
        refresh_index(w, b, s).unwrap();
        assert_eq!(
            search_index_with_extractions(w, b, s, "Factuur").unwrap()[0]
                .hit
                .path,
            format!("archive/{target}")
        );
    }
}

#[test]
fn undo_can_supersede_any_durable_interrupted_apply() {
    for (stage, already_moved, journal, _) in KILL_POINTS.into_iter().skip(1) {
        let (f, plan) = planned_archive();
        let (w, b, s, id) = (&f.workspace, &f.binding, &f.state, &plan.plan_id);
        let archive = w.join("archive");
        let before = fixture::snapshot(&archive);
        let pair = [
            &plan.evidence.original,
            plan.evidence.sidecar.as_ref().unwrap(),
        ];
        let evidence = pair.map(|m| file_stamp(&archive.join(&m.from)));
        kill_filing(&f, &plan, stage, false);
        assert_eq!(recover_index(w, b, s).unwrap().recovered, journal);
        assert_eq!(
            undo_filing(w, b, s, id).unwrap().moves.len(),
            already_moved,
            "{stage}"
        );
        assert_eq!(list_filing(w, b, s).unwrap()[0].state, FilingState::Undone);
        for (m, expected) in pair.into_iter().zip(evidence) {
            assert_eq!(file_stamp(&archive.join(&m.from)), expected);
        }
        if stage != "filing_intent_recorded" {
            fs::remove_dir(archive.join("invoice")).unwrap();
        }
        assert_eq!(fixture::snapshot(&archive), before);
    }
}

#[test]
fn both_directions_stop_without_changes_when_interrupted_files_conflict() {
    for undo in [false, true] {
        for mutation in [
            "original",
            "notes",
            "replacement",
            "destination",
            "source",
            "link",
        ] {
            let (f, plan) = planned_archive();
            let (w, b, s, id) = (&f.workspace, &f.binding, &f.state, &plan.plan_id);
            let archive = w.join("archive");
            let category = archive.join("invoice");
            let (from, to) = if undo {
                (&category, &archive)
            } else {
                (&archive, &category)
            };
            if undo {
                apply_filing(w, b, s, id).unwrap();
            }
            kill_filing(&f, &plan, "filing_first_move", undo);
            let (original, notes) = if undo { (from, to) } else { (to, from) };
            let (moved, pending) = if undo {
                ("nota.pdf.md", "nota.pdf")
            } else {
                ("nota.pdf", "nota.pdf.md")
            };
            match mutation {
                "original" => fs::write(original.join("nota.pdf"), b"new original").unwrap(),
                "notes" => fs::write(notes.join("nota.pdf.md"), b"new notes").unwrap(),
                "replacement" => {
                    let replaced = original.join("nota.pdf");
                    fs::rename(&replaced, archive.join("kept-original")).unwrap();
                    fs::write(replaced, b"original").unwrap();
                }
                "destination" => fs::write(to.join(pending), b"occupied").unwrap(),
                "source" => fs::write(from.join(moved), b"new arrival").unwrap(),
                "link" => {
                    let held = archive.join("held");
                    fs::rename(&category, &held).unwrap();
                    std::os::unix::fs::symlink(held, &category).unwrap();
                }
                _ => unreachable!(),
            }
            let before = f.snapshot();
            let execute = if undo { undo_filing } else { apply_filing };
            assert_eq!(
                execute(w, b, s, id).unwrap_err().code(),
                "filing_conflict",
                "{mutation}, undo={undo}"
            );
            if !undo {
                assert_eq!(
                    undo_filing(w, b, s, id).unwrap_err().code(),
                    "filing_conflict",
                    "{mutation}"
                );
            }
            assert_eq!(
                list_filing(w, b, s).unwrap()[0].state,
                FilingState::Interrupted
            );
            assert_eq!(f.snapshot(), before, "{mutation}, undo={undo}");
        }
    }
}

#[test]
fn a_name_taken_after_the_checks_is_not_replaced() {
    for undo in [false, true] {
        let (f, plan) = planned_archive();
        let (w, b, s, id) = (&f.workspace, &f.binding, &f.state, &plan.plan_id);
        let execute = if undo { undo_filing } else { apply_filing };
        let archive = w.join("archive");
        let (from, taken) = if undo {
            apply_filing(w, b, s, id).unwrap();
            ("invoice/nota.pdf.md", "nota.pdf.md")
        } else {
            ("nota.pdf", "invoice/nota.pdf")
        };
        let (from, taken) = (archive.join(from), archive.join(taken));
        let moving = file_stamp(&from);
        let mut cmd = initializer(&f, "filing_folders_ready");
        cmd.env("MILTON_TEST_FILING_PLAN", id);
        if undo {
            cmd.env("MILTON_TEST_FILING_UNDO", "1");
        }
        let output = watched(&mut cmd, |child| {
            ready(child);
            fs::write(&taken, b"new arrival").unwrap();
            child.stdin.take().unwrap().write_all(b"x").unwrap();
        });
        assert!(!output.status.success());
        assert_eq!(fs::read(&taken).unwrap(), b"new arrival");
        assert_eq!(file_stamp(&from), moving);
        fs::remove_file(&taken).unwrap();
        assert_eq!(execute(w, b, s, id).unwrap().moves.len(), 2);
    }
}

#[test]
fn undo_with_nothing_to_move_ignores_new_notes_at_the_destination() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let archive = w.join("archive");
    fs::remove_file(archive.join("nota.pdf.md")).unwrap();
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    prepare_rule_child(&f, "invoice");
    let plan = propose(&f);
    approve(&f, &plan);
    kill_filing(&f, &plan, "filing_folders_ready", false);
    fs::write(archive.join("invoice/nota.pdf.md"), b"unrelated").unwrap();
    let before = fixture::snapshot(&archive);
    assert_eq!(
        apply_filing(w, b, s, &plan.plan_id).unwrap_err().code(),
        "filing_conflict"
    );
    assert!(
        undo_filing(w, b, s, &plan.plan_id)
            .unwrap()
            .moves
            .is_empty()
    );
    assert_eq!(fixture::snapshot(&archive), before);
    refresh_index(w, b, s).unwrap();
}

#[test]
fn unfinished_filing_blocks_other_writers_and_can_switch_to_undo() {
    let (f, first) = planned_archive();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    prepare_rule_child(&f, "statement");
    let second = propose(&f);
    approve(&f, &second);
    kill_filing(&f, &first, "filing_first_move", false);
    let before = f.snapshot();
    for error in [
        refresh_index(w, b, s).unwrap_err(),
        plan(w, b, s).unwrap_err(),
        approve_filing(w, b, s, &first.plan_id).unwrap_err(),
        apply_filing(w, b, s, &second.plan_id).unwrap_err(),
        undo_filing(w, b, s, &second.plan_id).unwrap_err(),
    ] {
        assert_eq!(error.code(), "filing_in_progress");
        let message = error.to_string();
        assert!(message.contains("milton filing apply") && message.contains("milton filing undo"));
    }
    assert_eq!(index_status(w, b, s).unwrap().schema_version, 14);
    assert_eq!(
        search_index(w, b, s, "notes").unwrap()[0].path,
        "archive/nota.pdf"
    );
    assert_eq!(
        list_filing(w, b, s).unwrap()[1].state,
        FilingState::Approved
    );
    assert_eq!(f.snapshot(), before);
    let sources = fixture::snapshot(&w.join("archive"));
    let item = work_tests::add_task(w, b, s, "Review filing").unwrap();
    assert!(
        crate::change_work_evidence(
            w,
            b,
            s,
            item.item.number,
            crate::WorkEvidenceChange::Link(Path::new(&first.evidence.original.to))
        )
        .unwrap()
        .changed
    );
    assert_eq!(crate::list_work(w, b, s, false, None).unwrap(), [item.item]);
    assert_eq!(fixture::snapshot(&w.join("archive")), sources);
    let before = f.snapshot();

    kill_filing(&f, &first, "filing_intent_commit", true);
    assert!(recover_index(w, b, s).unwrap().recovered);
    assert_eq!(
        list_filing(w, b, s).unwrap()[0].state,
        FilingState::Interrupted
    );
    assert_eq!(f.snapshot(), before);
    kill_filing(&f, &first, "filing_intent_recorded", true);
    for error in [
        apply_filing(w, b, s, &first.plan_id).unwrap_err(),
        apply_filing(w, b, s, &second.plan_id).unwrap_err(),
        refresh_index(w, b, s).unwrap_err(),
    ] {
        assert_eq!(error.code(), "filing_in_progress");
        let message = error.to_string();
        assert!(message.contains("milton filing undo") && !message.contains("milton filing apply"));
    }
    assert_eq!(undo_filing(w, b, s, &first.plan_id).unwrap().moves.len(), 1);
    assert_eq!(list_filing(w, b, s).unwrap()[0].state, FilingState::Undone);
    let before_new_plan = f.snapshot();
    assert_eq!(
        apply_filing(w, b, s, &second.plan_id).unwrap_err().code(),
        "filing_needs_refresh"
    );
    assert_eq!(
        approve_filing(w, b, s, &second.plan_id).unwrap_err().code(),
        "filing_needs_refresh"
    );
    assert_eq!(plan(w, b, s).unwrap_err().code(), "filing_needs_refresh");
    assert_eq!(f.snapshot(), before_new_plan);
    refresh_index(w, b, s).unwrap();
    prepare_rule_child(&f, "statement");
    let new = propose(&f);
    assert_ne!(new.plan_id, second.plan_id);
    approve(&f, &new);
    apply_filing(w, b, s, &new.plan_id).unwrap();
}

#[test]
fn schema_eight_refresh_keeps_exact_plans_and_approvals() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    Connection::open(s.join(STORE))
        .unwrap()
        .execute_batch(
            "DROP TABLE document_terms; DROP TABLE document_paths; DROP TABLE document_content; DROP TABLE reply_sent; DROP TABLE reply_approvals; DROP TABLE reply_drafts; DROP TABLE work_evidence; DROP TABLE work_versions; DROP TABLE mail_imports; DROP TABLE filing_operations; PRAGMA user_version=8",
        )
        .unwrap();
    prepare_rule_child(&f, "invoice");
    let approved = propose(&f);
    approve(&f, &approved);
    prepare_rule_child(&f, "statement");
    let proposed = propose(&f);
    assert_eq!(index_status(w, b, s).unwrap().schema_version, 8);
    assert_eq!(
        list_filing(w, b, s).unwrap()[0].state,
        FilingState::Approved
    );
    assert_eq!(
        apply_filing(w, b, s, &approved.plan_id).unwrap_err().code(),
        "index_not_refreshed"
    );
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 14);
    let listed = list_filing(w, b, s).unwrap();
    for (entry, expected) in listed.iter().zip([&approved, &proposed]) {
        assert_eq!(entry.state, FilingState::Stale);
        assert_eq!(&entry.plan, expected);
    }
    assert_eq!(
        apply_filing(w, b, s, &approved.plan_id).unwrap_err().code(),
        "stale_plan"
    );
    assert_eq!(
        apply_filing(w, b, s, &proposed.plan_id).unwrap_err().code(),
        "plan_not_approved"
    );
}

#[test]
fn schema_seven_refresh_adds_filing_without_losing_history() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let exe = prepare_extraction(&f);
    let sources = fixture::snapshot(w);
    init_index(w, b, s).unwrap();
    seed_schema_four(&f);
    with_store(w, b, s, true, |db, version, _| {
        assert_eq!(version, 4);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        extraction::migrate(&tx)?;
        tx.execute_batch(EXTRACTION_SEARCH)?;
        Ok(tx.commit()?)
    })
    .unwrap();
    let view = crate::inspect_index(w, b, s).unwrap();
    let assertion = crate::assert_document(
        w,
        b,
        s,
        &view.generation,
        &[vec![crate::OccurrenceId(
            view.occurrences[0].occurrence_id.0.clone(),
        )]],
    )
    .unwrap();
    let attempt = crate::extract_scan(w, b, s, &extraction_request(&view, 0, &exe)).unwrap();
    assert_eq!(attempt.status, crate::ExtractionStatus::Succeeded);
    let pending =
        crate::prepare_sidecar_append(w, b, s, &append(&crate::capture_baseline(w, b).unwrap()))
            .unwrap();
    let before = f.snapshot();
    assert!(matches!(plan(w, b, s), Err(IndexError::NotRefreshed)));
    assert!(matches!(
        list_filing(w, b, s),
        Err(IndexError::NotRefreshed)
    ));
    assert!(matches!(
        approve_filing(w, b, s, &"0".repeat(64)),
        Err(IndexError::NotRefreshed)
    ));
    assert_eq!(f.snapshot(), before);
    assert_eq!(rebuild_index(w, b, s).unwrap().schema_version, 7);
    assert_eq!(
        search_index_with_extractions(w, b, s, "previous extraction")
            .unwrap()
            .len(),
        1
    );
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 14);
    let after = crate::inspect_index(w, b, s).unwrap();
    assert_ne!(after.generation, view.generation);
    assert_eq!(
        after.occurrences[0].occurrence_id,
        view.occurrences[0].occurrence_id
    );
    assert_eq!(after.assertions, [assertion]);
    assert_eq!(
        crate::inspect_extraction_attempts(w, b, s).unwrap(),
        [attempt]
    );
    assert_eq!(
        crate::inspect_pending_append(w, b, s).unwrap(),
        Some(pending)
    );
    assert!(list_filing(w, b, s).unwrap().is_empty());
    assert_eq!(fixture::snapshot(w), sources);
}
