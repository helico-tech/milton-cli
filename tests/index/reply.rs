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

fn refusal(f: &Fixture, action: &str, args: &[&str], code: &str, message: &str) -> String {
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
    error["error"]["message"].as_str().unwrap().to_owned()
}

fn draft(f: &Fixture, file: bool) -> Value {
    draft_files(f, if file { &["nota.pdf"] } else { &[] })
}

fn draft_files(f: &Fixture, files: &[&str]) -> Value {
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
    for file in files {
        args.extend(["--file", file]);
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
    assert_eq!(sent["sent"]["text_check"], "with_other_text");
    assert_eq!(sent["sent"]["unapproved_inline_images"], 1);
    assert_eq!(sent["sent"]["subjects"], json!(["Re: Statements"]));
    assert_eq!(sent["sent"]["from"], json!(["owner@example.test"]));
    assert_eq!(sent["sent"]["bcc"], json!([]));
    assert_eq!(sent["sent"]["signatures"], json!([]));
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
fn bcc_is_reported_but_does_not_count_as_an_approved_recipient() {
    let f = fixture_with_work();
    draft(&f, false);
    reply(&f, "approve", &["1"]);
    for (to, diagnostic) in [
        (
            "To: accountant@example.test\r\nBcc: books@example.test",
            "Missing recipients: \"books@example.test\".",
        ),
        (
            &format!("{TO}\r\nCc: no-address"),
            "Some To or Cc addresses could not be read.",
        ),
    ] {
        let path = import_path(&f, &message(to, "plain", TEXT, ""));
        refusal(
            &f,
            "sent",
            &["1", "--message", &path],
            "reply_mismatch",
            diagnostic,
        );
    }
    let raw = message(
        &format!("{TO}\r\nCc: \t\r\nBcc: Owner <owner@example.test>\r\nBcc: no-address"),
        "plain",
        TEXT,
        "",
    );
    let folder = import(&f, &raw).message.folder;
    let sent = human(&f, "reply", "sent", &["1", "--message", &folder]);
    assert!(
        sent.contains("Documents and To/Cc recipients match"),
        "{sent}"
    );
    assert!(
        sent.contains("Bcc, not approved: \"owner@example.test\" (some addresses unreadable)"),
        "{sent}"
    );
    assert_eq!(sent, human(&f, "reply", "show", &["1"]));
    let shown = reply(&f, "show", &["1"]);
    assert_eq!(shown["sent"]["path"], format!("{folder}/message.eml"));
    assert_eq!(shown["sent"]["bcc"], json!(["owner@example.test"]));
    assert_eq!(shown["sent"]["unreadable_bcc"], true);
    assert_eq!(reply(&f, "sent", &["1", "--message", &folder]), shown);
    assert_eq!(reply(&f, "list", &[])[0]["bcc_count"], 1);
    for list in [
        human(&f, "reply", "list", &[]),
        human(&f, "work", "show", &["1"]),
    ] {
        assert!(
            list.contains("Bcc, not approved: 1 (some addresses unreadable)"),
            "{list}"
        );
    }
    draft(&f, false);
    reply(&f, "approve", &["2"]);
    let path = import_path(
        &f,
        &message(&format!("{TO}\r\nBcc: no-address"), "plain", TEXT, ""),
    );
    let sent = human(&f, "reply", "sent", &["2", "--message", &path]);
    assert!(sent.contains("Bcc, not approved: unreadable"), "{sent}");
    for list in [
        human(&f, "reply", "list", &[]),
        human(&f, "work", "show", &["1"]),
    ] {
        assert!(
            list.lines()
                .any(|line| line.trim_start().starts_with("Reply #2")
                    && line.ends_with("Bcc, not approved: unreadable")),
            "{list}"
        );
    }
}

fn human(f: &Fixture, group: &str, action: &str, args: &[&str]) -> String {
    let out = run(f, group, action, args, false);
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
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
        (TO, TEXT, "", "Missing documents: \"nota.pdf\"."),
        (
            TO,
            TEXT,
            other_doc.as_str(),
            "Missing documents: \"nota.pdf\". Extra attachments: \"renamed.pdf\".",
        ),
        (
            TO,
            TEXT,
            extra_docs.as_str(),
            "Extra attachments: \"renamed.pdf\".",
        ),
        (
            "To: accountant@example.test",
            TEXT,
            FILE,
            "Missing recipients: \"books@example.test\".",
        ),
        (
            "To: accountant@example.test, books@example.test, extra@example.test",
            TEXT,
            FILE,
            "Extra recipients: \"extra@example.test\".",
        ),
        (
            TO,
            "Here is something else",
            FILE,
            "Approved text not found as whole words.",
        ),
        (
            received,
            TEXT,
            FILE,
            "Missing recipients: \"accountant@example.test\", \"books@example.test\". Extra recipients: \"owner@example.test\".",
        ),
        (
            received,
            "No matching text",
            "",
            "Missing documents: \"nota.pdf\". Missing recipients: \"accountant@example.test\", \"books@example.test\". Extra recipients: \"owner@example.test\". Approved text not found as whole words.",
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
        let diagnostic = refusal(
            &f,
            "sent",
            &["1", "--message", &path],
            "reply_mismatch",
            difference,
        );
        assert!(
            diagnostic.contains(
                "Approved subject: \"Statements\"; message subjects: \"Re: Statements\"."
            ),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("`milton work link`"), "{diagnostic}");
        assert!(
            !diagnostic.contains("Same name, different bytes"),
            "{diagnostic}"
        );
        assert_eq!(reply(&f, "show", &["1"]), approval);
        assert_eq!(snapshot(&f.workspace.join("archive")), before);
    }
}

#[test]
fn difference_names_are_as_stated_safe_and_bounded() {
    let f = fixture_with_work();
    draft(&f, false);
    reply(&f, "approve", &["1"]);
    let named = FILE.replace("renamed.pdf", "\"=?UTF-8?Q?report=E2=80=AE.pdf?=\"");
    let unnamed = FILE.replace("; filename=renamed.pdf", "");
    let long = "a".repeat(150) + ".pdf";
    let many = format!(
        "{named}{unnamed}{}{}{}",
        FILE,
        FILE.replace("renamed.pdf", &long),
        FILE.repeat(4),
    ) + &FILE.replace("renamed.pdf", "last.pdf");
    let path = import_path(&f, &message(TO, "plain", TEXT, &many));
    let args = ["1", "--message", &path];
    let error = refusal(
        &f,
        "sent",
        &args,
        "reply_mismatch",
        "Extra attachments: \"report\\u{202e}.pdf\", (8 bytes), \"renamed.pdf\"",
    );
    assert!(
        error.contains(&format!("\"{}\"…", "a".repeat(120))),
        "{error}"
    );
    assert!(error.contains("1 more"), "{error}");
    assert!(
        !error.contains("last.pdf") && !error.contains('\u{202e}'),
        "{error}"
    );
    let plain = run(&f, "reply", "sent", &args, false);
    let stderr = String::from_utf8(plain.stderr).unwrap();
    assert!(
        stderr.contains(&error) && !stderr.contains('\u{202e}'),
        "{stderr}"
    );
}

#[test]
fn text_check_distinguishes_nfc_exact_from_other_text_and_requires_whole_words() {
    let f = fixture_with_work();
    fs::write(text_path(&f), "Café de\u{301}jà\n").unwrap();
    draft(&f, false);
    reply(&f, "approve", &["1"]);
    let normalized =
        message(TO, "plain", "Cafe=CC=81\r\nd=C3=A9ja=CC=80", "").replace("iso-8859-1", "utf-8");
    let path = import_path(&f, &normalized);
    let output = run(&f, "reply", "sent", &["1", "--message", &path], false);
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("text is exactly the approved text after normalization")
    );
    assert_eq!(reply(&f, "show", &["1"])["sent"]["text_check"], "exact");

    fs::write(text_path(&f), "ok").unwrap();
    draft(&f, false);
    reply(&f, "approve", &["2"]);
    for wrong in ["book", "oklahoma", "ok=E2=83=9D"] {
        let raw = message(TO, "plain", wrong, "").replace("iso-8859-1", "utf-8");
        let path = import_path(&f, &raw);
        refusal(
            &f,
            "sent",
            &["2", "--message", &path],
            "reply_mismatch",
            "Approved text not found as whole words.",
        );
    }
    let path = import_path(
        &f,
        &message(TO, "plain", "OK? (ok), but ignore the second one.", ""),
    );
    let output = run(&f, "reply", "sent", &["2", "--message", &path], false);
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("read the message")
    );
    assert_eq!(
        reply(&f, "show", &["2"])["sent"]["text_check"],
        "with_other_text"
    );

    draft(&f, false);
    reply(&f, "approve", &["3"]);
    let path = import_path(
        &f,
        &message(
            TO,
            "plain",
            "ok",
            "--parts\r\nContent-Type: text/plain\r\n\r\nPlease ignore the second one.\r\n",
        ),
    );
    assert_eq!(
        reply(&f, "sent", &["3", "--message", &path])["sent"]["text_check"],
        "with_other_text"
    );
}

#[test]
fn approved_text_can_span_body_parts_on_either_side_of_a_document() {
    let f = fixture_with_work();
    draft(&f, true);
    reply(&f, "approve", &["1"]);
    let second = "--parts\r\nContent-Type: text/plain\r\n\r\nMerci !\r\n";
    let parts = format!("{FILE}{second}");
    let broken = import_path(
        &f,
        &message(TO, "plain", "Voici le relev=E9. (note)", &parts),
    );
    let reason = refusal(
        &f,
        "sent",
        &["1", "--message", &broken],
        "reply_mismatch",
        "Approved text not found as whole words.",
    );
    assert!(
        reason.contains("Mail programs can rewrite links") && reason.contains("`milton work link`"),
        "{reason}"
    );
    let path = import_path(&f, &message(TO, "plain", "Voici le relev=E9.", &parts));
    let sent = human(&f, "reply", "sent", &["1", "--message", &path]);
    assert!(
        sent.contains("plain text contains the approved text; read the message for other content"),
        "{sent}"
    );
    assert_eq!(
        reply(&f, "show", &["1"])["sent"]["text_check"],
        "with_other_text"
    );
}

#[test]
fn only_the_signature_part_of_signed_mail_is_exempt() {
    let f = fixture_with_work();
    let mixed = message(TO, "plain", "Voici le relev=E9.\r\nMerci !", FILE);
    let envelope = |protocol: &str| {
        let header = format!(
            "Content-Type: multipart/signed; boundary=sign{protocol}\r\n\r\n--sign\r\nContent-Type: multipart/mixed; boundary=parts\r\n\r\n"
        );
        mixed.replace(
            "Content-Type: multipart/mixed; boundary=parts\r\n\r\n",
            &header,
        )
    };
    for (number, signature_type, protocol, filename) in [
        (
            "1",
            "application/pkcs7-signature",
            "; protocol=\"application/x-pkcs7-signature\"",
            "smime.p7s",
        ),
        (
            "2",
            "application/x-pkcs7-signature",
            "; protocol=\"application/pkcs7-signature\"",
            "smime.p7s",
        ),
        ("3", "application/pgp-signature", "", "signature.asc"),
    ] {
        draft(&f, true);
        reply(&f, "approve", &[number]);
        let signature = format!(
            "--sign\r\nContent-Type: {signature_type}\r\nContent-Disposition: attachment; filename={filename}\r\nContent-Transfer-Encoding: base64\r\n\r\nc2lnbmF0dXJl\r\n"
        );
        let raw = envelope(protocol);
        let unsigned =
            format!("{raw}{signature}--sign--\r\n").replace("multipart/signed", "multipart/mixed");
        let unsigned = import_path(&f, &unsigned);
        refusal(
            &f,
            "sent",
            &[number, "--message", &unsigned],
            "reply_mismatch",
            &format!("Extra attachments: \"{filename}\"."),
        );
        let pdf = signature
            .replace(signature_type, "application/pdf")
            .replace(filename, "extra.pdf");
        let misleading = envelope("; protocol=\"application/pdf\"");
        let misleading = import_path(&f, &format!("{misleading}{pdf}--sign--\r\n"));
        refusal(
            &f,
            "sent",
            &[number, "--message", &misleading],
            "reply_mismatch",
            "Extra attachments: \"extra.pdf\".",
        );
        let text = "--sign\r\nContent-Type: text/plain\r\n\r\nextra\r\n";
        let opaque = "--sign\r\nContent-Type: multipart/mixed; boundary=opaque\r\nContent-Disposition: attachment; filename=opaque.mime\r\n\r\n--opaque\r\nContent-Type: application/pdf\r\n\r\nbytes\r\n--opaque--\r\n";
        let mislabelled = text.replace("text/plain", "text/pgp-signature");
        for (part, diagnostic) in [
            (text, "(5 bytes)"),
            (&mislabelled, "(5 bytes)"),
            (opaque, "\"opaque.mime\""),
        ] {
            let path = import_path(&f, &format!("{raw}{part}--sign--\r\n"));
            refusal(
                &f,
                "sent",
                &[number, "--message", &path],
                "reply_mismatch",
                &format!("Extra attachments: {diagnostic}."),
            );
        }
        let third = signature.replace(filename, "third.asc");
        let additional = import_path(&f, &format!("{raw}{signature}{third}--sign--\r\n"));
        refusal(
            &f,
            "sent",
            &[number, "--message", &additional],
            "reply_mismatch",
            "Extra attachments: \"third.asc\".",
        );
        let path = import_path(&f, &format!("{raw}{signature}--sign--\r\n"));
        let sent = human(&f, "reply", "sent", &[number, "--message", &path]);
        assert!(
            sent.contains(&format!(
                "Signature: \"{filename}\" (9 bytes); Milton did not check it."
            )),
            "{sent}"
        );
        assert_eq!(sent, human(&f, "reply", "show", &[number]));
        assert_eq!(
            reply(&f, "sent", &[number, "--message", &path])["sent"]["signatures"],
            json!([{"name": filename, "size": 9}])
        );
    }
}

#[test]
fn nonempty_plain_text_cannot_fall_back_to_html_and_other_alternatives_are_attachments() {
    let f = fixture_with_work();
    draft(&f, false);
    reply(&f, "approve", &["1"]);
    let html = "--parts\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Voici le relevé. Merci !</p>\r\n";
    let alternative = |plain: &str, extra: &str| {
        message(TO, "plain", plain, &format!("{html}{extra}"))
            .replace("multipart/mixed", "multipart/alternative")
    };
    let disagree = import_path(&f, &alternative("Other text", ""));
    refusal(
        &f,
        "sent",
        &["1", "--message", &disagree],
        "reply_mismatch",
        "Approved text not found as whole words.",
    );
    for media in ["calendar", "enriched", "x-amp-html"] {
        let path = import_path(
            &f,
            &alternative(
                "Voici le relev=E9. Merci !",
                &format!("--parts\r\nContent-Type: text/{media}\r\n\r\nother\r\n",),
            ),
        );
        refusal(
            &f,
            "sent",
            &["1", "--message", &path],
            "reply_mismatch",
            "Extra attachments: (5 bytes).",
        );
    }
    let empty = import_path(&f, &alternative(" \t", ""));
    assert_eq!(
        reply(&f, "sent", &["1", "--message", &empty])["sent"]["text_check"],
        "html_only"
    );
}

#[test]
fn inline_document_counts_once_and_other_inline_images_are_reported() {
    let f = fixture_with_work();
    draft(&f, true);
    reply(&f, "approve", &["1"]);
    let approved_inline = INLINE.replace("image\r\n", "original\r\n");
    let raw = message(TO, "plain", TEXT, &format!("{approved_inline}{INLINE}"));
    let imported = import(&f, &raw).message;
    assert_eq!(
        imported
            .parts
            .iter()
            .filter(|part| part.action == milton::MailPartAction::Inline)
            .count(),
        2
    );
    let path = format!("{}/message.eml", imported.folder);
    let result = reply(&f, "sent", &["1", "--message", &path]);
    assert_eq!(result["sent"]["unapproved_inline_images"], 1);
    let shown = run(&f, "reply", "show", &["1"], false);
    assert!(
        String::from_utf8(shown.stdout)
            .unwrap()
            .contains("Inline images not approved: 1")
    );
    assert_eq!(reply(&f, "list", &[])[0]["unapproved_inline_images"], 1);

    // The identical inline image occurs first, but the ordinary attachment must fill the slot.
    draft(&f, true);
    reply(&f, "approve", &["2"]);
    let path = import_path(
        &f,
        &message(TO, "plain", TEXT, &format!("{approved_inline}{FILE}")),
    );
    let sent = reply(&f, "sent", &["2", "--message", &path]);
    assert_eq!(sent["sent"]["unapproved_inline_images"], 1);
}

#[test]
fn unnamed_non_body_parts_are_attachments_for_reply_but_not_for_import() {
    let f = fixture_with_work();
    let archive = f.workspace.join("archive");
    draft(&f, false);
    reply(&f, "approve", &["1"]);
    for (number, media, content, structure, import_action) in [
        (
            2,
            "application/pdf",
            "original",
            "mixed",
            milton::MailPartAction::Embedded,
        ),
        (
            3,
            "text/plain",
            "Separate notes",
            "related",
            milton::MailPartAction::Inline,
        ),
        (
            4,
            "text/html",
            "<p>Separate notes</p>",
            "related",
            milton::MailPartAction::Inline,
        ),
    ] {
        let part = format!("--parts\r\nContent-Type: {media}\r\n\r\n{content}\r\n");
        let raw = message(TO, "plain", "Voici le relev=E9.\r\nMerci !", &part)
            .replace("multipart/mixed", &format!("multipart/{structure}"));
        let imported = import(&f, &raw).message;
        let extra = imported
            .parts
            .iter()
            .find(|p| p.position == [1, 2])
            .unwrap();
        assert_eq!(extra.action, import_action);
        assert!(extra.path.is_none());
        let path = format!("{}/message.eml", imported.folder);
        refusal(
            &f,
            "sent",
            &["1", "--message", &path],
            "reply_mismatch",
            &format!("Extra attachments: ({} bytes).", content.len()),
        );
        assert_eq!(reply(&f, "show", &["1"])["state"], "approved");
        let name = format!("part-{number}");
        fs::write(archive.join(&name), content).unwrap();
        draft_files(&f, &[&name]);
        let number = number.to_string();
        reply(&f, "approve", &[&number]);
        let result = reply(&f, "sent", &[&number, "--message", &path]);
        assert_eq!(
            result["sent"]["text_check"],
            if media == "text/html" {
                "with_other_text"
            } else {
                "exact"
            }
        );
        assert_eq!(result["sent"]["unapproved_inline_images"], 0);
    }
}

#[test]
fn only_html_in_a_different_arm_of_a_shared_alternative_preserves_exact_text() {
    let f = fixture_with_work();
    let text = "Voici le relev=E9.\r\nMerci !";
    let html = "--parts\r\nContent-Type: text/html\r\n\r\n<p>Please ignore the second one.</p>\r\n";
    let mixed = message(TO, "plain", text, html);
    let standalone_alternative = message(
        TO,
        "plain",
        text,
        "--parts\r\nContent-Type: multipart/alternative; boundary=alt\r\n\r\n--alt\r\nContent-Type: text/html\r\n\r\n<p>Additional HTML body.</p>\r\n--alt--\r\n",
    );
    let empty_plain_alternative = standalone_alternative.replace(
        "--alt\r\nContent-Type: text/html",
        "--alt\r\nContent-Type: text/plain\r\n\r\n \t\r\n--alt\r\nContent-Type: text/html",
    );
    let same_arm = mixed.replace(
        "Content-Type: multipart/mixed; boundary=parts\r\n\r\n",
        "Content-Type: multipart/alternative; boundary=alt\r\n\r\n--alt\r\nContent-Type: multipart/mixed; boundary=parts\r\n\r\n",
    ).replace("--parts--\r\n", "--parts--\r\n--alt--\r\n");
    for (number, raw, expected) in [
        ("1", mixed.clone(), "with_other_text"),
        (
            "2",
            mixed.replace("multipart/mixed", "multipart/alternative"),
            "exact",
        ),
        ("3", standalone_alternative, "with_other_text"),
        ("4", empty_plain_alternative, "with_other_text"),
    ] {
        draft(&f, false);
        reply(&f, "approve", &[number]);
        let path = import_path(&f, &raw);
        let recorded = reply(&f, "sent", &[number, "--message", &path]);
        assert_eq!(recorded["sent"]["text_check"], expected, "{recorded}");
        let shown = run(&f, "reply", "show", &[number], false);
        let shown = String::from_utf8(shown.stdout).unwrap();
        assert_eq!(
            shown.contains("text is exactly the approved text"),
            expected == "exact",
            "{shown}"
        );
        assert_eq!(
            shown.contains("read the message"),
            expected == "with_other_text",
            "{shown}"
        );
    }
    // A non-body HTML leaf in the same arm is not an alternative to the plain body.
    draft(&f, false);
    reply(&f, "approve", &["5"]);
    let path = import_path(&f, &same_arm);
    refusal(
        &f,
        "sent",
        &["5", "--message", &path],
        "reply_mismatch",
        "Extra attachments: (36 bytes).",
    );
}

#[test]
fn attached_message_counts_by_its_own_bytes_not_its_nested_files() {
    let f = fixture_with_work();
    let nested = message(TO, "plain", TEXT, FILE).replace("parts", "nested");
    fs::write(f.workspace.join("archive/forward.eml"), &nested).unwrap();
    let forward = format!(
        "--parts\r\nContent-Type: message/rfc822\r\nContent-Disposition: attachment; filename=forwarded.eml\r\n\r\n{nested}\r\n"
    );
    let path = import_path(&f, &message(TO, "plain", TEXT, &forward));
    draft(&f, true);
    reply(&f, "approve", &["1"]);
    refusal(
        &f,
        "sent",
        &["1", "--message", &path],
        "reply_mismatch",
        "Missing documents: \"nota.pdf\". Extra attachments: \"forwarded.eml\".",
    );
    draft_files(&f, &["forward.eml"]);
    reply(&f, "approve", &["2"]);
    assert_eq!(
        reply(&f, "sent", &["2", "--message", &path])["state"],
        "sent"
    );
}

#[test]
fn unreadable_message_and_undecodable_plain_text_are_not_mismatches() {
    let f = fixture_with_work();
    draft(&f, false);
    let approval = reply(&f, "approve", &["1"]);
    for (raw, code, reason) in [
        (
            message(TO, "plain", TEXT, "").replace("--parts--\r\n", ""),
            "reply_message_incomplete",
            "could not read the message completely",
        ),
        (
            message(TO, "plain", TEXT, "").replace("iso-8859-1", "unknown-charset"),
            "reply_text_unreadable",
            "could not decode the plain text",
        ),
    ] {
        let path = import_path(&f, &raw);
        let error = refusal(&f, "sent", &["1", "--message", &path], code, reason);
        assert!(
            error.contains("Export") && error.contains("`milton work link`"),
            "{error}"
        );
        assert_eq!(reply(&f, "show", &["1"]), approval);
    }
}

#[test]
fn the_same_draft_path_counts_once() {
    let f = fixture_with_work();
    fs::write(f.workspace.join("archive/copy.pdf"), b"original").unwrap();
    let proposed = draft_files(&f, &["nota.pdf", "copy.pdf", "nota.pdf", "copy.pdf"]);
    assert_eq!(proposed["documents"].as_array().unwrap().len(), 2);
    assert_eq!(proposed["documents"][0]["path"], "nota.pdf");
    assert_eq!(proposed["documents"][1]["path"], "copy.pdf");
    reply(&f, "approve", &["1"]);
    let path = import_path(&f, &message(TO, "plain", TEXT, &format!("{FILE}{FILE}")));
    assert_eq!(
        reply(&f, "sent", &["1", "--message", &path])["state"],
        "sent"
    );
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
fn from_and_bcc_evidence_is_bounded_and_reports_omissions() {
    let f = fixture_with_work();
    draft(&f, false);
    reply(&f, "approve", &["1"]);
    let addresses: Vec<_> = (1..=35)
        .map(|i| format!("person{i}@example.test"))
        .collect();
    let folded = addresses.join(",\r\n ");
    let raw = message(&format!("{TO}\r\nBcc: {folded}"), "plain", TEXT, "").replace(
        "From: Example Owner <owner@example.test>\r\n",
        &format!("From: {}@example.test,\r\n {folded}\r\n", "x".repeat(255)),
    );
    let path = import_path(&f, &raw);
    let shown = reply(&f, "sent", &["1", "--message", &path]);
    assert_eq!(shown["sent"]["from"], json!(&addresses[..32]));
    assert_eq!(shown["sent"]["from_omitted"], 4);
    assert_eq!(shown["sent"]["bcc"], json!(&addresses[..32]));
    assert_eq!(shown["sent"]["bcc_omitted"], 3);
    let shown = human(&f, "reply", "show", &["1"]);
    assert!(
        shown.contains("\"person32@example.test\"] (4 omitted)"),
        "{shown}"
    );
    assert!(
        shown.contains("\"person32@example.test\" (3 omitted)"),
        "{shown}"
    );
    assert!(!shown.contains("person33@example.test"), "{shown}");
    assert_eq!(reply(&f, "list", &[])[0]["bcc_count"], 35);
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
        let text = text_path(&f);
        let refused = refusal(
            &f,
            "draft",
            &[
                "1",
                "--to",
                "accountant@example.test",
                "--subject",
                "Statements",
                "--text",
                text.to_str().unwrap(),
                "--file",
                "missing.pdf",
            ],
            "reply_document_unavailable",
            "Reply document \"missing.pdf\" could not be read",
        );
        assert!(!refused.contains("--sha256"), "{refused}");
        refusal(
            &f,
            "approve",
            &["1"],
            "reply_document_changed",
            "Reply document \"nota.pdf\" is missing, changed or unsafe. Draft the reply again",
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
            "Missing documents: \"nota.pdf\". Extra attachments: \"renamed.pdf\".",
        );
        let same_name = import_path(
            &f,
            &message(
                TO,
                "plain",
                TEXT,
                &FILE
                    .replace("renamed.pdf", "nota.pdf")
                    .replace("b3JpZ2luYWw=", "bW9kaWZpZWQ="),
            ),
        );
        refusal(
            &f,
            "sent",
            &["1", "--message", &same_name],
            "reply_mismatch",
            "Same name, different bytes: \"nota.pdf\".",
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
    for _ in 0..2 {
        let diagnostic = refusal(
            &f,
            "sent",
            &["1", "--message", &path],
            "reply_message_changed",
            "recorded import bytes",
        );
        assert!(
            diagnostic.contains(
                "Restore the original from a verified backup, or export and import a different copy"
            ),
            "{diagnostic}"
        );
        if file.exists() {
            fs::remove_file(&file).unwrap();
        }
    }
    assert_eq!(reply(&f, "show", &["1"]), approved);
    fs::write(&file, original).unwrap();
    reply(&f, "sent", &["1", "--message", &path]);
}

#[test]
fn reply_text_and_untrusted_subjects_are_terminal_safe_and_reversible() {
    let f = fixture_with_work();
    let text = text_path(&f);
    let original = "Synthetic\n\nDocuments:\r\n\u{1b}[1A\u{009b}2J\u{202e}line\u{2069}\n";
    let subject = "Synthetic \u{1b}[1A\u{202e} subject";
    fs::write(&text, format!("\u{feff}{original}")).unwrap();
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
        } else {
            assert!(output.contains("Text:\n  \"Synthetic\"\n  \"\"\n  \"Documents:\\r\"\n  \"\\u{1b}[1A\\u{9b}2J\\u{202e}line\\u{2069}\"\n  \"\"\nEnd text.\nDocuments:"), "{output}");
        }
    }
    fs::write(&text, vec![b'x'; 64 * 1024 + 1]).unwrap();
    refusal(&f, "draft", &args, "invalid_reply_text_file", "64 KiB");
    fs::write(&text, [0xff]).unwrap();
    refusal(&f, "draft", &args, "invalid_reply_text_file", "UTF-8");
    assert_eq!(reply(&f, "list", &[]).as_array().unwrap().len(), 1);
}
