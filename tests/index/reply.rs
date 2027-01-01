use super::*;
use milton::{MailImport, import_mail};
use serde_json::{Value, json};
use std::process::Output;

fn fixture_with_work() -> Fixture {
    let f = fixture();
    f.valid("init");
    f.success("refresh", &[]);
    call(
        &f,
        "work",
        "add",
        &["--kind", "task", "--title", "Review statements"],
    );
    fs::write(text_path(&f), "Voici le relevé.\nMerci !\n").unwrap();
    f
}

fn text_path(f: &Fixture) -> PathBuf {
    f.binding.with_file_name("text.txt")
}

fn run(f: &Fixture, group: &str, action: &str, args: &[&str], json_mode: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_milton"));
    cmd.args([group, action]);
    if json_mode {
        cmd.arg("--json");
    }
    cmd.arg(&f.workspace)
        .arg("--binding")
        .arg(&f.binding)
        .arg("--state")
        .arg(&f.state)
        .args(args)
        .output()
        .unwrap()
}

fn call(f: &Fixture, group: &str, action: &str, args: &[&str]) -> Value {
    let out = run(f, group, action, args, true);
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn reply(f: &Fixture, action: &str, args: &[&str]) -> Value {
    call(f, "reply", action, args)
}

fn refusal(f: &Fixture, action: &str, args: &[&str], code: &str, message: &str) {
    let out = run(f, "reply", action, args, true);
    assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], code, "{error}");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains(message),
        "{error}"
    );
}

fn draft(f: &Fixture, file: bool) -> Value {
    let text = text_path(f);
    let mut args = vec![
        "1",
        "--to",
        "accountant@example.test",
        "--to",
        "books@example.test",
        "--subject",
        "Statements",
        "--text",
        text.to_str().unwrap(),
    ];
    if file {
        args.extend(["--file", "nota.pdf"]);
    }
    reply(f, "draft", &args)
}

fn import(f: &Fixture, raw: &str) -> MailImport {
    let eml = f.binding.with_file_name("sent.eml");
    fs::write(&eml, raw).unwrap();
    import_mail(&f.workspace, &f.binding, &f.state, &eml).unwrap()
}

const TO: &str =
    "To: Example Accountant <ACCOUNTANT@example.TEST>\r\nCc: Books <Books@EXAMPLE.test>";
const TEXT: &str = "Voici le\r\nrelev=E9.\r\nMerci !\r\n\r\n-- \r\nExample Owner\r\n\r\n> Please send both statements.";
const FILE: &str = "--parts\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=renamed.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nb3JpZ2luYWw=\r\n";
const INLINE: &str = "--parts\r\nContent-Type: image/png\r\nContent-ID: <logo>\r\nContent-Disposition: inline; filename=logo.png\r\n\r\nimage\r\n";

fn message(to: &str, media: &str, body: &str, extra: &str) -> String {
    format!(
        "From: Example Owner <owner@example.test>\r\n{to}\r\nSubject: Re: Statements\r\nDate: Fri, 1 Jan 2027 01:00:00 +0100\r\nContent-Type: multipart/mixed; boundary=parts\r\n\r\n--parts\r\nContent-Type: text/{media}; charset=iso-8859-1\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{body}\r\n{extra}--parts--\r\n"
    )
}

fn import_path(f: &Fixture, raw: &str) -> String {
    format!("{}/message.eml", import(f, raw).message.folder)
}

#[test]
fn exact_reply_moves_from_draft_through_approval_to_imported_evidence() {
    let f = fixture_with_work();
    let path = import_path(&f, &message(TO, "plain", TEXT, &format!("{FILE}{INLINE}")));
    let before = snapshot(&f.workspace.join("archive"));
    let proposed = draft(&f, true);
    assert_eq!(proposed["number"], 1);
    assert_eq!(proposed["state"], "draft");
    assert_eq!(proposed["text"], "Voici le relevé.\nMerci !\n");
    assert_eq!(proposed["documents"][0]["path"], "nota.pdf");
    assert_eq!(proposed["documents"][0]["size"], 8);
    assert_eq!(
        proposed["documents"][0]["sha256"].as_str().unwrap().len(),
        64
    );
    let approved = reply(&f, "approve", &["1"]);
    assert_eq!(approved["state"], "approved");
    assert_eq!(reply(&f, "approve", &["1"]), approved);
    let sent = reply(&f, "sent", &["1", "--message", &path]);
    assert_eq!(sent["state"], "sent");
    assert_eq!(sent["sent"]["text_check"], "matched");
    assert_eq!(sent["sent"]["subjects"], json!(["Re: Statements"]));
    assert_eq!(sent["sent"]["from"], json!(["owner@example.test"]));
    assert_eq!(sent["sent"]["date"], "Fri, 1 Jan 2027 01:00:00 +0100");
    assert_eq!(sent["drafted_at"], proposed["drafted_at"]);
    assert_eq!(sent["approved_at"], approved["approved_at"]);
    assert!(sent["sent"]["recorded_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(reply(&f, "sent", &["1", "--message", &path]), sent);
    for query in ["ACCOUNTANT@", "stateMENTS", "RELEVÉ", "NOTA.PDF"] {
        assert_eq!(reply(&f, "list", &["--find", query])[0]["state"], "sent");
    }
    assert_eq!(reply(&f, "list", &["--find", "no match"]), json!([]));
    let shown = call(&f, "work", "show", &["1"]);
    assert_eq!(shown["replies"][0]["number"], 1);
    assert_eq!(shown["history"].as_array().unwrap().len(), 1);
    f.success("refresh", &[]);
    f.success("rebuild", &[]);
    assert_eq!(reply(&f, "show", &["1"]), sent);
    assert_eq!(snapshot(&f.workspace.join("archive")), before);
}

#[test]
fn each_mismatch_is_reported_without_recording_the_message() {
    let f = fixture_with_work();
    draft(&f, true);
    let approval = reply(&f, "approve", &["1"]);
    let other_doc = FILE.replace("b3JpZ2luYWw=", "d3Jvbmc=");
    let extra_docs = format!("{FILE}{FILE}");
    let received = "To: Example Owner <owner@example.test>";
    let cases = [
        (TO, TEXT, "", "documents"),
        (TO, TEXT, other_doc.as_str(), "documents"),
        (TO, TEXT, extra_docs.as_str(), "documents"),
        ("To: accountant@example.test", TEXT, FILE, "recipients"),
        (
            "To: accountant@example.test, books@example.test, extra@example.test",
            TEXT,
            FILE,
            "recipients",
        ),
        (TO, "Here is something else", FILE, "text"),
        (received, TEXT, FILE, "recipients"),
        (
            received,
            "No matching text",
            "",
            "documents, recipients, text",
        ),
    ];
    for (to, text, parts, difference) in cases {
        let mut raw = message(to, "plain", text, parts);
        if to == received {
            raw = raw
                .replace(
                    "owner@example.test>\r\nTo:",
                    "accountant@example.test>\r\nTo:",
                )
                .replace(
                    "\r\nVoici le\r\nrelev=E9.\r\nMerci !",
                    "\r\nThanks!\r\n> Voici le relev=E9.\r\nMerci !",
                );
        }
        let path = import_path(&f, &raw);
        let before = snapshot(&f.workspace.join("archive"));
        refusal(
            &f,
            "sent",
            &["1", "--message", &path],
            "reply_mismatch",
            &format!(
                "approved reply: {difference}. Approved subject: \"Statements\"; message subjects: [\"Re: Statements\"]. You can still keep the message as evidence with `milton work link`."
            ),
        );
        assert_eq!(reply(&f, "show", &["1"]), approval);
        assert_eq!(snapshot(&f.workspace.join("archive")), before);
    }
}

#[test]
fn html_only_and_missing_or_unreadable_sender_metadata_stay_visible() {
    let f = fixture_with_work();
    draft(&f, false);
    reply(&f, "approve", &["1"]);
    let raw = message(TO, "html", "<p>Not compared</p>", "")
        .replace("Date: Fri, 1 Jan 2027 01:00:00 +0100", "Date: unknown")
        .replace("From: Example Owner <owner@example.test>\r\n", "");
    let path = import_path(&f, &raw);
    let args = ["1", "--message", &path];
    let recorded = run(&f, "reply", "sent", &args, false);
    assert!(recorded.status.success(), "{recorded:?}");
    let shown = run(&f, "reply", "show", &["1"], false);
    assert_eq!(recorded.stdout, shown.stdout);
    let report = String::from_utf8(shown.stdout).unwrap();
    for line in [
        "text not compared (HTML only)",
        "From (as stated): missing or unreadable",
        "Date (as stated): missing or unreadable",
    ] {
        assert!(report.contains(line), "{report}");
    }
    assert_eq!(reply(&f, "list", &[])[0]["text_check"], "html_only");
    assert_eq!(
        call(&f, "work", "show", &["1"])["replies"][0]["text_check"],
        "html_only"
    );
}

#[test]
fn changed_moved_and_missing_documents_block_approval_but_do_not_revise_it() {
    for change in ["edit", "move", "remove"] {
        let f = fixture_with_work();
        let archive = f.workspace.join("archive");
        let original = archive.join("nota.pdf");
        let moved = archive.join("moved.pdf");
        let apply = || match change {
            "edit" => fs::write(&original, b"modified").unwrap(),
            "move" => fs::rename(&original, &moved).unwrap(),
            _ => fs::remove_file(&original).unwrap(),
        };
        let original_draft = draft(&f, true);
        apply();
        let before = snapshot(&archive);
        refusal(
            &f,
            "approve",
            &["1"],
            "reply_document_changed",
            "Draft the reply again",
        );
        assert_eq!(reply(&f, "show", &["1"]), original_draft);
        assert_eq!(snapshot(&archive), before);
        if change == "move" {
            fs::rename(&moved, &original).unwrap();
        } else {
            fs::write(&original, b"original").unwrap();
        }
        let approved = reply(&f, "approve", &["1"]);
        apply();
        assert_eq!(reply(&f, "approve", &["1"]), approved);
        let changed_message = import_path(
            &f,
            &message(
                TO,
                "plain",
                TEXT,
                &FILE.replace("b3JpZ2luYWw=", "bW9kaWZpZWQ="),
            ),
        );
        refusal(
            &f,
            "sent",
            &["1", "--message", &changed_message],
            "reply_mismatch",
            "approved reply: documents.",
        );
        let original_message = import_path(&f, &message(TO, "plain", TEXT, FILE));
        let before = snapshot(&archive);
        assert_eq!(
            reply(&f, "sent", &["1", "--message", &original_message])["state"],
            "sent"
        );
        assert_eq!(snapshot(&archive), before);
    }
}

#[test]
fn only_newest_draft_can_be_approved_and_one_import_can_only_be_used_once() {
    let f = fixture_with_work();
    let path = import_path(&f, &message(TO, "plain", TEXT, ""));
    let another = import_path(
        &f,
        &message(TO, "plain", TEXT, "").replace("Re: Statements", "Statements"),
    );
    refusal(
        &f,
        "show",
        &["1"],
        "reply_not_found",
        "No reply has that number",
    );
    refusal(
        &f,
        "approve",
        &["99"],
        "reply_not_found",
        "No reply has that number",
    );
    refusal(
        &f,
        "sent",
        &["99", "--message", &path],
        "reply_not_found",
        "No reply has that number",
    );
    draft(&f, false);
    draft(&f, false);
    let replies = reply(&f, "list", &[]);
    assert_eq!(replies[0]["newest"], false);
    assert_eq!(replies[1]["newest"], true);
    refusal(
        &f,
        "approve",
        &["1"],
        "older_reply_draft",
        "not the newest draft",
    );
    refusal(
        &f,
        "sent",
        &["2", "--message", &path],
        "reply_not_approved",
        "Approve this reply",
    );
    let approved = reply(&f, "approve", &["2"]);
    draft(&f, false);
    assert_eq!(
        reply(&f, "approve", &["2"])["approved_at"],
        approved["approved_at"]
    );
    reply(&f, "approve", &["3"]);
    reply(&f, "sent", &["2", "--message", &path]);
    refusal(
        &f,
        "sent",
        &["2", "--message", &another],
        "reply_already_sent",
        "different sent message",
    );
    refusal(
        &f,
        "sent",
        &["3", "--message", &path],
        "reply_message_used",
        "another reply",
    );
    let all = || ["1", "2", "3"].map(|number| reply(&f, "show", &[number]));
    let records = all();
    assert_eq!(
        records
            .each_ref()
            .map(|record| record["state"].as_str().unwrap()),
        ["draft", "sent", "approved"]
    );
    let before = snapshot(&f.workspace.join("archive"));
    f.success("refresh", &[]);
    assert_eq!(all(), records);
    f.success("rebuild", &[]);
    assert_eq!(all(), records);
    assert_eq!(snapshot(&f.workspace.join("archive")), before);
}

#[test]
fn an_approved_reply_requires_the_live_file_of_a_completed_import() {
    let f = fixture_with_work();
    draft(&f, false);
    let approved = reply(&f, "approve", &["1"]);
    let archive = f.workspace.join("archive");
    fs::write(archive.join("message.eml"), message(TO, "plain", TEXT, "")).unwrap();
    refusal(
        &f,
        "sent",
        &["1", "--message", "message.eml"],
        "reply_import_not_found",
        "completed import",
    );
    let path = import_path(&f, &message(TO, "plain", TEXT, ""));
    let file = archive.join(&path);
    let original = fs::read(&file).unwrap();
    let mut different = original.clone();
    different[0] = b'f';
    fs::write(&file, different).unwrap();
    refusal(
        &f,
        "sent",
        &["1", "--message", &path],
        "reply_message_changed",
        "recorded import bytes",
    );
    fs::remove_file(&file).unwrap();
    refusal(
        &f,
        "sent",
        &["1", "--message", &path],
        "reply_message_changed",
        "recorded import bytes",
    );
    assert_eq!(reply(&f, "show", &["1"]), approved);
    fs::write(&file, original).unwrap();
    reply(&f, "sent", &["1", "--message", &path]);
}

#[test]
fn reply_text_and_untrusted_subjects_are_terminal_safe_and_reversible() {
    let f = fixture_with_work();
    let text = text_path(&f);
    let original = "Synthetic\n\u{1b}[1A\u{009b}2J\u{202e}line\u{2069}";
    let subject = "Synthetic \u{1b}[1A\u{202e} subject";
    fs::write(&text, original).unwrap();
    let args = [
        "1",
        "--to",
        "accountant@example.test",
        "--subject",
        subject,
        "--text",
        text.to_str().unwrap(),
    ];
    reply(&f, "draft", &args);
    for json_mode in [false, true] {
        let out = run(&f, "reply", "show", &["1"], json_mode);
        assert!(out.status.success(), "{out:?}");
        let output = String::from_utf8(out.stdout).unwrap();
        assert!(
            !output.contains(['\u{1b}', '\u{009b}', '\u{202e}', '\u{2069}']),
            "{output:?}"
        );
        if json_mode {
            let shown: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(shown["text"], original);
            assert_eq!(shown["subject"], subject);
        }
    }
    fs::write(&text, vec![b'x'; 64 * 1024 + 1]).unwrap();
    refusal(&f, "draft", &args, "invalid_reply_text_file", "64 KiB");
    fs::write(&text, [0xff]).unwrap();
    refusal(&f, "draft", &args, "invalid_reply_text_file", "UTF-8");
    assert_eq!(reply(&f, "list", &[]).as_array().unwrap().len(), 1);
}
