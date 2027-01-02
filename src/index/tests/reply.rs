use super::*;
use crate::{
    ReplyDraft, ReplyState, WorkEvidenceChange::Link, approve_reply, change_work_evidence,
    draft_reply, import_mail, list_mail, list_replies, mark_reply_sent, show_reply, show_work,
};

fn propose(w: &Path, b: &Path, s: &Path) -> Result<crate::ReplyReport> {
    draft_reply(
        w,
        b,
        s,
        1,
        ReplyDraft {
            recipients: &["accountant@example.test".into()],
            subject: "Statements",
            text: "Here is the statement.",
            files: &[Path::new("nota.pdf")],
        },
    )
}

fn record(w: &Path, b: &Path, s: &Path) -> Result<crate::ReplyReport> {
    let listing = list_mail(w, b, s)?;
    let path = format!("{}/message.eml", listing.messages[0].message.folder);
    mark_reply_sent(w, b, s, 1, Path::new(&path))
}

fn import(f: &Fixture) {
    let file = f.binding.with_file_name("sample.eml");
    fs::write(&file, b"To: accountant@example.test\nSubject: Statements\nContent-Type: multipart/mixed; boundary=example\n\n--example\nContent-Type: text/plain\n\nHere is the statement.\n--example\nContent-Disposition: attachment; filename=renamed.pdf\n\noriginal\n--example--\n").unwrap();
    import_mail(&f.workspace, &f.binding, &f.state, &file).unwrap();
}

pub(super) fn child_operation(w: &Path, b: &Path, s: &Path, stage: &str) {
    match stage {
        "reply_draft_commit" => propose(w, b, s),
        "reply_approve_commit" => approve_reply(w, b, s, 1),
        "reply_sent_commit" => record(w, b, s),
        _ => panic!("unknown reply checkpoint"),
    }
    .unwrap();
}

#[test]
fn each_interrupted_reply_commit_can_be_recovered_and_retried() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    work_tests::add_task(w, b, s, "Review statements").unwrap();
    import(&f);
    for (stage, state) in [
        ("reply_draft_commit", ReplyState::Draft),
        ("reply_approve_commit", ReplyState::Approved),
        ("reply_sent_commit", ReplyState::Sent),
    ] {
        let before = f.snapshot();
        let list = || list_replies(w, b, s, None);
        let prior = serde_json::to_value(list().unwrap()).unwrap();
        kill_at_journal(&f, stage);
        assert_eq!(list().unwrap_err().code(), "interrupted_commit");
        work_tests::recover_work_commit(w, b, s);
        assert_eq!(f.snapshot(), before);
        assert_eq!(serde_json::to_value(list().unwrap()).unwrap(), prior);
        child_operation(w, b, s, stage);
        assert_eq!(list().unwrap().len(), 1);
        assert_eq!(show_reply(w, b, s, 1).unwrap().state, state);
    }
}

#[test]
fn only_refresh_migrates_schema_twelve_and_preserves_prior_work_and_imports() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    Connection::open(s.join(STORE)).unwrap().execute_batch(
        "DROP TABLE document_terms; DROP TABLE document_paths; DROP TABLE document_content; DROP TABLE reply_sent; DROP TABLE reply_approvals; DROP TABLE reply_drafts; PRAGMA user_version=12",
    ).unwrap();
    work_tests::add_task(w, b, s, "Review statements").unwrap();
    change_work_evidence(w, b, s, 1, Link(Path::new("nota.pdf"))).unwrap();
    import(&f);
    let archive = w.join("archive");
    let source = fixture::snapshot(&archive);
    let work = || serde_json::to_value(show_work(w, b, s, 1).unwrap()).unwrap();
    let mail = || serde_json::to_value(list_mail(w, b, s).unwrap()).unwrap();
    let expected_work = work();
    let expected_mail = mail();
    let before = f.snapshot();
    assert_eq!(
        list_replies(w, b, s, None).unwrap_err().code(),
        "index_not_refreshed"
    );
    assert_eq!(propose(w, b, s).unwrap_err().code(), "index_not_refreshed");
    assert_eq!(f.snapshot(), before);
    assert_eq!(rebuild_index(w, b, s).unwrap().schema_version, 12);
    assert_eq!(refresh_index(w, b, s).unwrap().schema_version, 14);
    assert_eq!(work(), expected_work);
    assert_eq!(mail(), expected_mail);
    propose(w, b, s).unwrap();
    approve_reply(w, b, s, 1).unwrap();
    assert_eq!(record(w, b, s).unwrap().state, ReplyState::Sent);
    assert_eq!(fixture::snapshot(&archive), source);
}

#[test]
fn public_draft_enforces_limits_and_requires_an_existing_work_item() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    init_index(w, b, s).unwrap();
    refresh_index(w, b, s).unwrap();
    assert_eq!(propose(w, b, s).unwrap_err().code(), "work_not_found");
    work_tests::add_task(w, b, s, "Review statements").unwrap();
    let draft = |recipients: &[String], text: &str, files: &[&Path]| {
        draft_reply(
            w,
            b,
            s,
            1,
            ReplyDraft {
                recipients,
                subject: "Statements",
                text,
                files,
            },
        )
    };
    let recipients = vec!["accountant@example.test".into(); 33];
    for (to, text, files) in [
        (&recipients[..0], "Hello", &[][..]),
        (&recipients[..], "Hello", &[][..]),
        (&recipients[..1], "Hello", &[Path::new("nota.pdf"); 33][..]),
        (&recipients[..1], " \r\n\t", &[][..]),
        (&recipients[..1], &"a".repeat(64 * 1024 + 1), &[][..]),
        (&["s\u{202e}poof@example.test".into()][..], "Hello", &[][..]),
    ] {
        assert_eq!(
            draft(to, text, files).unwrap_err().code(),
            "invalid_reply_draft"
        );
    }
    assert!(list_replies(w, b, s, None).unwrap().is_empty());
}
