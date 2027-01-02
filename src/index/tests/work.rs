use super::*;
use crate::{
    WorkChange, WorkDraft, WorkEvent, WorkEvidenceChange::Link, WorkKind, WorkState, WorkUpdate,
    WorkVersion, add_work, change_work, change_work_evidence, list_work, show_work,
};

pub(super) fn add_task(w: &Path, b: &Path, s: &Path, title: &str) -> Result<WorkUpdate> {
    add_work(
        w,
        b,
        s,
        WorkDraft {
            kind: WorkKind::Task,
            title,
            party: None,
            due: None,
            case: None,
        },
    )
}

pub(super) fn versions(w: &Path, b: &Path, s: &Path, number: u32) -> Vec<WorkVersion> {
    show_work(w, b, s, number)
        .unwrap()
        .history
        .into_iter()
        .filter_map(|event| match event {
            WorkEvent::Version(item) => Some(item),
            _ => None,
        })
        .collect()
}

pub(super) fn child_link(w: &Path, b: &Path, s: &Path) {
    change_work_evidence(w, b, s, 1, Link(Path::new("nota.pdf"))).unwrap();
}

#[test]
fn killed_evidence_commit_leaves_no_link_after_recovery() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    add_task(w, b, s, "Collect").unwrap();
    let before = f.snapshot();
    kill_at_journal(&f, "work_evidence_commit");
    assert_eq!(
        show_work(w, b, s, 1).unwrap_err().code(),
        "interrupted_commit"
    );
    recover_work_commit(w, b, s);
    assert_eq!(f.snapshot(), before);
    let shown = show_work(w, b, s, 1).unwrap();
    assert_eq!(shown.history.len(), 1);
    assert!(shown.evidence.is_empty());
    child_link(w, b, s);
    assert_eq!(show_work(w, b, s, 1).unwrap().evidence.len(), 1);
}

#[test]
fn schema_eleven_work_versions_survive_migration_without_a_case() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    {
        let db = Connection::open(s.join(STORE)).unwrap();
        db.execute_batch("DROP TABLE document_terms; DROP TABLE document_paths; DROP TABLE document_content; DROP TABLE reply_sent; DROP TABLE reply_approvals; DROP TABLE reply_drafts; DROP TABLE work_evidence; DROP TABLE work_versions;")
            .unwrap();
        db.execute_batch(work::MIGRATION).unwrap();
        db.execute_batch(
            "INSERT INTO work_versions VALUES
            (1,1,'task','open','Collect',NULL,NULL,NULL,'2028-01-01T10:00:00.000Z'),
            (1,2,'task','done','Collect',NULL,NULL,'Received','2028-01-02T10:00:00.000Z');",
        )
        .unwrap();
    }
    let archive = w.join("archive");
    let before = fixture::snapshot(&archive);
    assert_eq!(rebuild_index(w, b, s).unwrap().schema_version, 11);
    assert_eq!(
        show_work(w, b, s, 1).unwrap_err().code(),
        "index_not_refreshed"
    );
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 14);
    let history = versions(w, b, s, 1);
    assert_eq!(history.len(), 2);
    assert!(history.iter().all(|version| version.case.is_none()));
    assert_eq!(history[0].recorded_at, "2028-01-01T10:00:00.000Z");
    assert_eq!(history[1].recorded_at, "2028-01-02T10:00:00.000Z");
    assert_eq!(history[1].note.as_deref(), Some("Received"));
    child_link(w, b, s);
    assert_eq!(show_work(w, b, s, 1).unwrap().evidence.len(), 1);
    assert_eq!(versions(w, b, s, 1), history);
    assert_eq!(fixture::snapshot(&archive), before);
}

pub(super) fn child_change(w: &Path, b: &Path, s: &Path) {
    change_work(
        w,
        b,
        s,
        1,
        WorkChange::SetState {
            state: WorkState::Done,
            note: Some("Interrupted"),
        },
    )
    .unwrap();
}

#[test]
fn killed_work_commit_keeps_prior_version_after_recovery() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    let item = add_task(w, b, s, "Collect").unwrap().item;
    let before = f.snapshot();
    kill_at_journal(&f, "work_commit");
    assert_eq!(
        list_work(w, b, s, false, None).unwrap_err().code(),
        "interrupted_commit"
    );
    recover_work_commit(w, b, s);
    assert_eq!(f.snapshot(), before);
    assert_eq!(versions(w, b, s, 1), std::slice::from_ref(&item));
    let retried = change_work(
        w,
        b,
        s,
        1,
        WorkChange::SetState {
            state: WorkState::Done,
            note: Some("Finished"),
        },
    )
    .unwrap();
    assert_eq!(versions(w, b, s, 1), [item, retried.item]);
    assert!(list_work(w, b, s, false, None).unwrap().is_empty());
}

pub(super) fn recover_work_commit(w: &Path, b: &Path, s: &Path) {
    if let Some(cli) = std::env::var_os("MILTON_RECOVERY_CLI") {
        let cli = Path::new(&cli);
        assert!(cli.is_absolute());
        let out = Command::new(cli)
            .args(["index", "recover", "--json"])
            .arg(w)
            .arg("--binding")
            .arg(b)
            .arg("--state")
            .arg(s)
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
            serde_json::json!({"schema_version":14,"recovered":true})
        );
    } else {
        assert!(recover_index(w, b, s).unwrap().recovered);
    }
}

#[test]
fn refresh_from_schema_ten_preserves_operational_records() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let exe = prepare_extraction(&f);
    fs::rename(w.join("archive/nota.pdf"), w.join("archive/scan.pdf")).unwrap();
    fs::write(w.join("archive/nota.pdf"), b"original").unwrap();
    init_index(w, b, s).unwrap();
    // Create the shipped schema without ever creating a work table.
    with_store(w, b, s, true, |db, version, v| {
        assert_eq!(version, 1);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(MIGRATION)?;
        tx.execute_batch(associations::MIGRATION)?;
        tx.execute_batch(intent::MIGRATION)?;
        extraction::migrate(&tx)?;
        tx.execute_batch(EXTRACTION_SEARCH)?;
        tx.execute_batch(filing::MIGRATION)?;
        tx.execute_batch(filing::EXECUTION_MIGRATION)?;
        tx.execute_batch(mail_intake::MIGRATION)?;
        publish_snapshot(
            tx,
            w,
            b,
            v,
            crate::inventory::verified_files(v, None).unwrap(),
        )
    })
    .unwrap();
    let old = crate::inspect_index(w, b, s).unwrap();
    let occurrence = &old.occurrences[0].occurrence_id;
    let assertion = crate::assert_document(
        w,
        b,
        s,
        &old.generation,
        &[vec![crate::OccurrenceId(occurrence.0.clone())]],
    )
    .unwrap();
    let attempt = crate::extract_scan(w, b, s, &extraction_request(&old, 1, &exe)).unwrap();
    assert_eq!(attempt.status, crate::ExtractionStatus::Succeeded);
    filing_tests::prepare_rule_child(&f, "invoice");
    let plan = filing_tests::plan(w, b, s).unwrap();
    crate::approve_filing(w, b, s, &plan.plan_id).unwrap();
    crate::apply_filing(w, b, s, &plan.plan_id).unwrap();
    crate::undo_filing(w, b, s, &plan.plan_id).unwrap();
    let filing = || serde_json::to_value(crate::list_filing(w, b, s).unwrap()).unwrap();
    let plans = filing();
    let baseline = crate::capture_baseline(w, b).unwrap();
    let pending = crate::prepare_sidecar_append(w, b, s, &append(&baseline)).unwrap();
    let eml = b.with_file_name("sample.eml");
    fs::write(
        &eml,
        b"From: test@example.test\nSubject: Example\n\nSynthetic body\n",
    )
    .unwrap();
    crate::import_mail(w, b, s, &eml).unwrap();
    let mail = || serde_json::to_value(crate::list_mail(w, b, s).unwrap()).unwrap();
    let imported = mail();
    let archive = w.join("archive");
    let sources = fixture::snapshot(&archive);
    assert_eq!(rebuild_index(w, b, s).unwrap().schema_version, 10);
    let before = f.snapshot();
    assert_eq!(
        add_task(w, b, s, "Collect").unwrap_err().code(),
        "index_not_refreshed"
    );
    assert_eq!(f.snapshot(), before);
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 14);
    assert_eq!(fixture::snapshot(&archive), sources);
    let current = crate::inspect_index(w, b, s).unwrap();
    assert_ne!(current.generation, old.generation);
    assert!(
        current
            .occurrences
            .iter()
            .any(|entry| &entry.occurrence_id == occurrence)
    );
    assert_eq!(current.assertions, [assertion]);
    assert_eq!(
        crate::inspect_extraction_attempts(w, b, s).unwrap(),
        [attempt]
    );
    assert_eq!(
        crate::inspect_pending_append(w, b, s).unwrap(),
        Some(pending)
    );
    assert_eq!(filing(), plans);
    assert_eq!(mail(), imported);
    assert!(list_work(w, b, s, true, None).unwrap().is_empty());
    assert_eq!(add_task(w, b, s, "Collect").unwrap().item.number, 1);
}
