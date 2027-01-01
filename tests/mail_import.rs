#[path = "index/fixture.rs"]
#[allow(dead_code)]
mod fixture;

use fixture::{Fixture, fixture};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

fn command(f: &Fixture, group: &str, action: &str, args: &[&str]) -> Command {
    let mut cmd = command_base(f, group, action, args);
    cmd.arg("--json");
    cmd
}

fn command_base(f: &Fixture, group: &str, action: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_milton"));
    cmd.current_dir(f.binding.parent().unwrap())
        .args([
            group,
            action,
            "work",
            "--binding",
            "binding",
            "--state",
            "private",
        ])
        .args(args);
    cmd
}

fn mail_text(f: &Fixture, action: &str, args: &[&str]) -> String {
    let out = command_base(f, "mail", action, args).output().unwrap();
    assert!(out.status.success(), "{action}: {:?}", out.stderr);
    assert!(out.stderr.is_empty());
    String::from_utf8(out.stdout).unwrap()
}

fn run(f: &Fixture, group: &str, action: &str, args: &[&str]) -> Value {
    let out = command(f, group, action, args).output().unwrap();
    assert!(
        out.status.success(),
        "{group} {action}: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    serde_json::from_slice(&out.stdout).unwrap()
}

fn store() -> Fixture {
    let f = fixture();
    run(&f, "index", "init", &[]);
    run(&f, "index", "refresh", &[]);
    f
}

fn input(f: &Fixture, name: &str, raw: &str) {
    fs::write(f.binding.with_file_name(name), raw).unwrap();
}

fn import(f: &Fixture, name: &str) -> Value {
    run(f, "mail", "import", &["--file", name])
}

fn attachment(name: &str, content: &str) -> String {
    format!(
        "Content-Type: application/octet-stream\nContent-Disposition: attachment; filename=\"{name}\"\n\n{content}"
    )
}

fn message(headers: &str, parts: &[&str]) -> String {
    let mut raw = format!(
        "From: test@example.test\n{headers}Content-Type: multipart/mixed; boundary=example\n\n"
    );
    for part in parts {
        raw.push_str(&format!("--example\n{part}\n"));
    }
    raw.push_str("--example--\n");
    raw
}

fn forwarded(raw: &str) -> String {
    let nested = format!(
        "Content-Type: message/rfc822\nContent-Disposition: attachment; filename=forward.eml\n\n{raw}"
    );
    format!(
        "From: forward@example.test\nSubject: Forwarded\nContent-Type: multipart/mixed; boundary=outer\n\n--outer\n{nested}\n--outer--\n"
    )
}

fn hash(raw: impl AsRef<[u8]>) -> String {
    Sha256::digest(raw)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn path<'a>(value: &'a Value, key: &str) -> &'a Path {
    Path::new(value[key].as_str().unwrap())
}

#[test]
fn keeps_exact_mail_two_attachments_and_both_sources_after_filing_and_undo() {
    let f = store();
    let raw = message(
        "Subject: Synthetic example\nDate: Fri, 1 Jan 2027 00:00:00 +0000\n",
        &[
            "Content-Type: text/plain\n\nNot stored in SQLite.",
            &attachment("first.bin", "synthetic attachment"),
            "Content-Type: application/octet-stream\nContent-Disposition: attachment; filename=second.bin\nContent-Transfer-Encoding: base64\n\nAP8K",
            "Content-Type: image/png\nContent-Disposition: inline; filename=example.png\n\nimage data",
        ],
    ).replace('\n', "\r\n");
    input(&f, "example.eml", &raw);
    let first = import(&f, "example.eml");
    let archive = f.workspace.join("archive");
    let hash_of_message = hash(&raw);
    let folder = archive.join(format!(
        "mail/2027/2027-01-01 Synthetic example ({})",
        &hash_of_message[..8]
    ));
    assert_eq!(first["status"], "imported");
    assert_eq!(first["message"]["sha256"], hash_of_message);
    assert_eq!(
        fs::read(folder.join("message.eml")).unwrap(),
        raw.as_bytes()
    );
    assert_eq!(
        fs::read(folder.join("first.bin")).unwrap(),
        b"synthetic attachment"
    );
    assert_eq!(fs::read(folder.join("second.bin")).unwrap(), [0, 255, 10]);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 3);
    assert_eq!(first["message"]["parts"][2]["action"], "inline");
    let body = b"Not stored in SQLite.";
    let db = fs::read(f.state.join("index/store.sqlite3")).unwrap();
    assert!(!db.windows(body.len()).any(|window| window == body));
    let snapshot = f.snapshot();
    assert_eq!(import(&f, "example.eml")["status"], "already_imported");
    assert_eq!(f.snapshot(), snapshot);

    run(&f, "index", "refresh", &[]);
    let index = run(&f, "index", "inspect", &[]);
    let first_path = folder.join("first.bin");
    let occurrence = index["occurrences"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["path"]
                .as_str()
                .is_some_and(|p| f.workspace.join(p) == first_path)
        })
        .unwrap();
    input(&f, "rule.lua", "return 'invoice'\n");
    let plan = run(
        &f,
        "filing",
        "plan",
        &[
            "--generation",
            index["generation"].as_str().unwrap(),
            "--occurrence",
            occurrence["occurrence_id"].as_str().unwrap(),
            "--rule",
            "rule.lua",
            "--category",
            "invoice",
        ],
    );
    let args = ["--plan", plan["plan_id"].as_str().unwrap()];
    run(&f, "filing", "approve", &args);
    run(&f, "filing", "apply", &args);
    assert!(!first_path.exists());
    assert_eq!(
        fs::read(archive.join("invoice/first.bin")).unwrap(),
        b"synthetic attachment"
    );
    run(&f, "filing", "undo", &args);
    assert_eq!(fs::read(&first_path).unwrap(), b"synthetic attachment");

    let forward = forwarded(&raw);
    input(&f, "forward.eml", &forward);
    let second = import(&f, "forward.eml");
    let second_folder = archive.join(path(&second["message"], "folder"));
    assert_eq!(
        fs::read(second_folder.join("message.eml")).unwrap(),
        forward.as_bytes()
    );
    assert_eq!(fs::read_dir(&second_folder).unwrap().count(), 1);
    let parts = second["message"]["parts"].as_array().unwrap();
    assert_eq!(parts[0]["action"], "forwarded");
    assert_eq!(parts[1]["action"], "reused");
    assert_eq!(parts[2]["action"], "reused");
    let list = run(&f, "mail", "list", &[]);
    assert_eq!(list["messages"].as_array().unwrap().len(), 2);
    for bytes in [b"synthetic attachment".as_slice(), &[0, 255, 10]] {
        let digest = hash(bytes);
        let item = list["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["sha256"] == digest)
            .unwrap();
        assert_eq!(
            item["messages"],
            serde_json::json!([hash_of_message, hash(&forward)])
        );
    }
    assert_eq!(
        fs::read(f.binding.with_file_name("example.eml")).unwrap(),
        raw.as_bytes()
    );
}

#[test]
fn saves_files_by_mime_shape_not_just_by_disposition() {
    type MimeCase<'a> = (&'a str, &'a [usize], &'a str, Option<&'a str>, &'a str);
    let f = store();
    let cases: &[MimeCase<'_>] = &[
        (
            "Content-Type: application/pdf\nContent-Disposition: inline; filename=inline.pdf\n\nInline PDF",
            &[1, 1],
            "saved",
            Some("inline.pdf"),
            "Inline PDF",
        ),
        (
            "Content-Type: application/pdf; name=named.pdf\n\nNamed PDF",
            &[1, 2],
            "saved",
            Some("named.pdf"),
            "Named PDF",
        ),
        (
            "Content-Type: application/pdf\nContent-Disposition: attachment\n\nUnnamed attachment",
            &[1, 3],
            "saved",
            Some("attachment"),
            "Unnamed attachment",
        ),
        (
            "Content-Type: application/pdf; name=cid.pdf\nContent-ID: <cid@example.test>\n\nPDF with a CID",
            &[1, 4],
            "saved",
            Some("cid.pdf"),
            "PDF with a CID",
        ),
        (
            "Content-Type: image/png; name=photo.png\n\nOrdinary image",
            &[1, 5],
            "saved",
            Some("photo.png"),
            "Ordinary image",
        ),
        (
            "Content-Type: image/png\nContent-Disposition: inline; filename=inline.png\n\nInline image",
            &[1, 6],
            "inline",
            None,
            "",
        ),
        (
            "Content-Type: image/png; name=cid.png\nContent-ID: <image@example.test>\n\nCID image",
            &[1, 7],
            "inline",
            None,
            "",
        ),
        (
            "Content-Type: image/png\nContent-Disposition: attachment; filename=attachment.png\nContent-ID: <marked@example.test>\n\nExplicit attachment with a CID",
            &[1, 8],
            "saved",
            Some("attachment.png"),
            "Explicit attachment with a CID",
        ),
        (
            "Content-Type: application/pdf; name=damaged.pdf\nContent-Transfer-Encoding: base64\n\n!!",
            &[1, 9],
            "damaged",
            None,
            "",
        ),
        (
            "Content-Type: message/rfc822\nContent-Disposition: attachment; filename=forward.eml\n\nFrom: inner@example.test\nContent-Type: application/pdf; name=inner.pdf\n\nForwarded PDF",
            &[1, 10],
            "forwarded",
            None,
            "",
        ),
        (
            "Content-Type: multipart/alternative; boundary=alt; name=alternatives.mime\nContent-Disposition: attachment\n\n--alt\nContent-Type: text/calendar\n\nBEGIN:VCALENDAR\nEND:VCALENDAR\n--alt--",
            &[1, 11],
            "embedded",
            None,
            "",
        ),
    ];
    let raw = message(
        "Subject: MIME shapes\n",
        &cases.iter().map(|case| case.0).collect::<Vec<_>>(),
    );
    input(&f, "shapes.eml", &raw);
    let imported = import(&f, "shapes.eml");
    let report = &imported["message"];
    let archive = f.workspace.join("archive");
    let folder = archive.join(path(report, "folder"));
    let expected = cases
        .iter()
        .map(|(_, pos, action, name, bytes)| (*pos, *action, *name, *bytes))
        .chain([
            (&[1, 10, 1][..], "saved", Some("inner.pdf"), "Forwarded PDF"),
            (&[1, 11, 1][..], "embedded", None, ""),
        ]);
    let parts = report["parts"].as_array().unwrap();
    for (pos, action, name, bytes) in expected {
        let part = parts
            .iter()
            .find(|r| r["position"] == serde_json::json!(pos))
            .unwrap_or_else(|| panic!("missing part {pos:?}"));
        assert_eq!(part["action"], action, "part {pos:?}");
        if let Some(name) = name {
            assert_eq!(archive.join(path(part, "path")), folder.join(name));
            assert_eq!(fs::read(folder.join(name)).unwrap(), bytes.as_bytes());
            assert_eq!(part["decoded"]["sha256"], hash(bytes));
        } else {
            assert!(part["path"].is_null(), "part {pos:?}: {part}");
        }
    }
    assert_eq!(
        fs::read(folder.join("message.eml")).unwrap(),
        raw.as_bytes()
    );
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 8);
}

#[test]
fn deduplicates_archive_bytes_but_not_empty_files_or_different_messages() {
    let f = store();
    let archive = f.workspace.join("archive");
    fs::create_dir(archive.join("filed")).unwrap();
    fs::write(archive.join("filed/elsewhere.bin"), b"already filed").unwrap();
    let headers = "Subject: Reused subject\nDate: Thu, 4 Feb 2027 00:15:00 +0300\nMessage-ID: <a@example.test>\n";
    let raw = message(
        headers,
        &[
            &attachment("same.bin", "already filed"),
            &attachment("same.bin", "new content"),
            &attachment("repeat.bin", "new content"),
            &attachment("SAME.BIN", "different content"),
            &attachment("empty.bin", ""),
            &attachment("empty.bin", ""),
        ],
    );
    input(&f, "first.eml", &raw);
    let first = import(&f, "first.eml");
    let one = &first["message"];
    let parts = one["parts"].as_array().unwrap();
    assert_eq!(parts[0]["path"], "filed/elsewhere.bin");
    assert_eq!(parts[0]["action"], "reused");
    assert_eq!(parts[2]["path"], parts[1]["path"]);
    assert_eq!(parts[2]["action"], "reused");
    assert_ne!(parts[3]["path"], parts[1]["path"]);
    assert_ne!(parts[4]["path"], parts[5]["path"]);
    for (part, bytes) in parts.iter().zip([
        "already filed",
        "new content",
        "new content",
        "different content",
        "",
        "",
    ]) {
        assert_eq!(
            fs::read(archive.join(path(part, "path"))).unwrap(),
            bytes.as_bytes()
        );
    }
    let two = message(headers, &[&attachment("other.bin", "ordinary content")]);
    input(&f, "second.eml", &two);
    let other = &import(&f, "second.eml")["message"];
    assert_ne!(other["folder"], one["folder"]);
    for record in [one, other] {
        assert!(
            record["folder"]
                .as_str()
                .unwrap()
                .starts_with("mail/2027/2027-02-04 Reused subject (")
        );
    }
}

#[test]
fn never_reuses_root_staging_files_or_markdown_notes() {
    let f = store();
    let archive = f.workspace.join("archive");
    fs::create_dir(archive.join(".milton-mail-unfinished")).unwrap();
    fs::write(
        archive.join(".milton-mail-unfinished/source.pdf"),
        b"staged",
    )
    .unwrap();
    fs::write(archive.join("file.pdf.md"), b"notes").unwrap();
    fs::create_dir_all(archive.join("other/.milton-mail-example")).unwrap();
    fs::write(
        archive.join("other/.milton-mail-example/source.pdf"),
        b"filed",
    )
    .unwrap();
    let raw = message(
        "Subject: Duplicates\n",
        &[
            &attachment("stage.pdf", "staged"),
            &attachment("notes.pdf", "notes"),
            &attachment("filed.pdf", "filed"),
        ],
    );
    input(&f, "duplicates.eml", &raw);
    let report = import(&f, "duplicates.eml");
    let parts = report["message"]["parts"].as_array().unwrap();
    for (part, bytes) in parts[..2].iter().zip([b"staged".as_slice(), b"notes"]) {
        assert_eq!(part["action"], "saved");
        assert_eq!(fs::read(archive.join(path(part, "path"))).unwrap(), bytes);
    }
    assert_eq!(parts[2]["action"], "reused");
    assert_eq!(parts[2]["path"], "other/.milton-mail-example/source.pdf");
}

#[test]
fn mail_list_keeps_each_empty_attachment_and_its_own_source() {
    let f = store();
    let inputs = [
        (
            "one.eml",
            message(
                "Subject: One\n",
                &[&attachment("one.pdf", ""), &attachment("two.pdf", "")],
            ),
        ),
        (
            "two.eml",
            message("Subject: Two\n", &[&attachment("three.docx", "")]),
        ),
    ];
    let mut expected = Vec::new();
    for (file, raw) in inputs {
        input(&f, file, &raw);
        let report = import(&f, file);
        for part in report["message"]["parts"].as_array().unwrap() {
            expected.push((part["path"].as_str().unwrap().to_owned(), hash(&raw)));
        }
    }
    let listing = run(&f, "mail", "list", &[]);
    let attachments = listing["attachments"].as_array().unwrap();
    let text = mail_text(&f, "list", &[]);
    assert_eq!(attachments.len(), expected.len());
    for (path, source) in expected {
        let entry = attachments.iter().find(|row| row["path"] == path).unwrap();
        assert_eq!(entry["sha256"], hash([]));
        assert_eq!(entry["messages"], serde_json::json!([source]));
        assert!(
            text.lines().any(
                |line| line == format!("Attachment {} at {path:?}: sources {source}", hash([]))
            )
        );
    }
}

#[test]
fn mail_checks_reserved_names_after_shortening() {
    let f = store();
    let name = format!("CON{}x", " ".repeat(190));
    let raw = message(
        "Subject: Shortened\n",
        &[&attachment(&name, "synthetic bytes")],
    );
    input(&f, "shortened.eml", &raw);
    let report = import(&f, "shortened.eml");
    let part = &report["message"]["parts"][0];
    assert_eq!(path(part, "path").file_name().unwrap(), "_CON");
}

#[test]
fn sanitizes_names_and_reports_damage_without_publishing_ambiguous_parts() {
    let f = store();
    let long = format!("{}.bin", "界".repeat(150));
    let encoded = |name| {
        format!(
            "Content-Type: application/octet-stream\nContent-Disposition: attachment; filename*=utf-8''{name}\n\nUnicode"
        )
    };
    let raw = message(
        &format!(
            "Subject: ../../.\u{202e} Sécure\u{200b} {}\nDate: Wed, 31 Feb 2027 00:00:00 +0000\n",
            "界".repeat(150)
        ),
        &[
            &attachment("../escape", "not outside"),
            &attachment(&long, "long name"),
            &attachment("CON", "DOS device name"),
            &attachment("message.EML", "not the message"),
            &attachment("fake.PDF.MD", "not notes"),
            &encoded("%C3%89t%C3%A9.pdf"),
            "Content-Type: application/octet-stream\nContent-Disposition: attachment; filename*=utf-8''E%CC%81te%CC%81.PDF\n\nUnicode collision",
            "Content-Type: application/octet-stream\nContent-Disposition: attachment; filename=damaged.bin\nContent-Transfer-Encoding: base64\n\n!!",
            "Content-Type: application/octet-stream\n\nUnmarked",
        ],
    );
    input(&f, "hostile.eml", &raw);
    let report = import(&f, "hostile.eml");
    let record = &report["message"];
    let folder = path(record, "folder");
    assert_eq!(folder.parent().unwrap(), Path::new("mail/undated"));
    let subject = folder.file_name().unwrap().to_str().unwrap();
    assert!(subject.contains("Sécure") && subject.len() <= 255);
    assert!(!subject.starts_with('.') && !subject.contains(['\u{202e}', '\u{200b}']));
    let parts = record["parts"].as_array().unwrap();
    for part in &parts[..7] {
        let file = path(part, "path");
        assert_eq!(file.parent().unwrap(), folder);
        let name = file.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= 255);
        assert!(
            !name.starts_with(['.', ' '])
                && !name.ends_with(['.', ' '])
                && !name.contains(['\\', ':'])
        );
    }
    assert!(parts[1]["path"].as_str().unwrap().ends_with(".bin"));
    assert_ne!(path(&parts[2], "path").file_name().unwrap(), "CON");
    assert_ne!(path(&parts[3], "path").file_name().unwrap(), "message.EML");
    assert!(parts[4]["path"].as_str().unwrap().ends_with(".MD.txt"));
    assert!(parts[5]["path"].as_str().unwrap().ends_with("Été.pdf"));
    assert_ne!(
        parts[5]["path"].as_str().unwrap().to_lowercase(),
        parts[6]["path"].as_str().unwrap().to_lowercase()
    );
    assert_eq!(parts[7]["action"], "damaged");
    assert_eq!(parts[8]["action"], "embedded");
    assert_eq!(record["problems"][0]["kind"], "malformed_transfer_encoding");
    assert_eq!(
        fs::read_dir(f.workspace.join("archive").join(folder))
            .unwrap()
            .count(),
        8
    );
    let source = f.workspace.join("archive/source.eml");
    fs::write(&source, &raw).unwrap();
    let before = f.snapshot();
    let out = command(&f, "mail", "import", &["--file", "work/archive/source.eml"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let error: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], "mail_invalid_file");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("source.eml"));
    assert_eq!(f.snapshot(), before);
}

#[test]
fn preserves_safe_ordinary_and_typographic_punctuation_in_mail_names() {
    let f = store();
    let title = "#1 25% @Office = yes! ; $ € ~ {A} § ° ‘draft’ “final” «copy» ‐‑‒–—―";
    let filename = format!("{title}.PDF");
    let raw = message(
        &format!("Subject: {title}\n"),
        &[&attachment(&filename, "Synthetic document")],
    );
    input(&f, "punctuation.eml", &raw);
    let result = import(&f, "punctuation.eml");
    let expected_folder = format!("mail/undated/{title} ({})", &hash(&raw)[..8]);
    assert_eq!(result["message"]["folder"], expected_folder);
    let file = f
        .workspace
        .join("archive")
        .join(expected_folder)
        .join(filename);
    assert_eq!(fs::read(file).unwrap(), b"Synthetic document");
}

#[test]
fn text_mail_reports_results_sources_problems_and_escaped_paths() {
    let f = store();
    let raw = message(
        "Subject: Text receipt\n",
        &[
            &attachment("new.bin", "new bytes"),
            &attachment("duplicate.bin", "archived bytes"),
            "Content-Type: image/png; name=inline.png\nContent-ID: <image@example.test>\n\nImage",
            "Content-Type: application/octet-stream; name=damaged.bin\nContent-Transfer-Encoding: base64\n\n!!",
        ],
    );
    input(&f, "example.eml", &raw);
    let message = hash(&raw);
    let folder = format!("mail/undated/Text receipt ({})", &message[..8]);
    let reused_path = "existing\u{202e}\n.bin";
    fs::write(
        f.workspace.join("archive").join(reused_path),
        b"archived bytes",
    )
    .unwrap();
    let imported = mail_text(&f, "import", &["--file", "example.eml"]);
    let expected = [
        format!("Imported: {message}"),
        format!("Folder: {folder:?}"),
        format!("  [1, 1] \"new.bin\": Saved as \"{folder}/new.bin\""),
        String::from(
            r#"  [1, 2] "duplicate.bin": Already in the archive at "existing\u{202e}\n.bin""#,
        ),
        String::from("  [1, 3] \"inline.png\": Kept only in message.eml (inline part)."),
        String::from("  [1, 4] \"damaged.bin\": Kept only in message.eml (damaged part)."),
        String::from("  [1, 4] The transfer encoding is damaged."),
        String::from("Run `milton index refresh` to update search."),
    ];
    assert_eq!(imported.lines().collect::<Vec<_>>(), expected);
    let again = mail_text(&f, "import", &["--file", "example.eml"]);
    assert!(again.starts_with(&format!("Already imported: {message}\n")));

    let forward = forwarded(&raw);
    input(&f, "forward.eml", &forward);
    let report = import(&f, "forward.eml");
    let forward_folder = path(&report["message"], "folder").to_str().unwrap();
    let forward_hash = hash(&forward);
    let listing = mail_text(&f, "list", &[]);
    let lines: Vec<_> = listing.lines().collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], format!("imported {message} {folder:?}"));
    assert_eq!(
        lines[1],
        format!("imported {forward_hash} {forward_folder:?}")
    );
    for bytes in [b"new bytes".as_slice(), b"archived bytes"] {
        assert!(
            lines.contains(
                &format!(
                    "Attachment {}: sources {message}, {forward_hash}",
                    hash(bytes)
                )
                .as_str()
            )
        );
    }
    let before = f.snapshot();
    assert_eq!(mail_text(&f, "cancel", &[]), "No pending mail import.\n");
    assert_eq!(f.snapshot(), before);
}

#[test]
fn repeated_dates_and_missing_subject_use_fallbacks_and_cancel_is_a_noop() {
    let f = store();
    let raw = "From: test@example.test\nDate: Thu, 4 Feb 2027 00:15:00 +0300\nDate: Fri, 5 Feb 2027 00:15:00 +0300\n\nSynthetic body\n";
    input(&f, "undated.eml", raw);
    let imported = import(&f, "undated.eml");
    assert_eq!(
        imported["message"]["folder"],
        format!("mail/undated/No subject ({})", &hash(raw)[..8])
    );
    let before = f.snapshot();
    assert_eq!(run(&f, "mail", "cancel", &[])["status"], "nothing_pending");
    assert_eq!(f.snapshot(), before);
}
