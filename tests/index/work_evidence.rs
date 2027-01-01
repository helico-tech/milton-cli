use super::*;
use milton::{
    FilingRequest, WorkEvidenceChange::Link, change_work_evidence, import_mail, show_work,
};

#[test]
fn accountant_request_links_two_statements_and_retains_both_mail_sources_after_filing() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    let archive = w.join("archive");
    fs::write(archive.join("first.txt"), b"First statement\n").unwrap();
    f.valid("init");
    f.success("refresh", &[]);
    let eml = b.with_file_name("sample.eml");
    let import = |raw: &str| {
        fs::write(&eml, raw).unwrap();
        import_mail(w, b, s, &eml).unwrap().message
    };
    let request = import(
        "From: accountant@example.test\nSubject: Please send two statements\n\nPlease send both statements.\n",
    );
    let request_path = format!("{}/message.eml", request.folder);
    assert!(request.parts.iter().all(|part| part.path.is_none()));
    let before = snapshot(&archive);
    for (kind, title) in [
        ("obligation", "Answer the request"),
        ("task", "Review both statements"),
        ("expectation", "Receive the second statement"),
    ] {
        run(
            &f,
            "add",
            &[
                "--kind",
                kind,
                "--title",
                title,
                "--party",
                "Accountant",
                "--case",
                "Statements",
            ],
            false,
        );
    }
    let link =
        |number, path: &str| change_work_evidence(w, b, s, number, Link(Path::new(path))).unwrap();
    assert!(link(1, &request_path).changed);
    assert!(link(1, "first.txt").changed);
    assert_eq!(snapshot(&archive), before);
    assert_eq!(
        show_work(w, b, s, 1).unwrap().evidence[0].messages[0].sha256,
        request.sha256
    );
    let arrival = |subject| {
        import(&format!(
            "From: statements@example.test\nSubject: {subject}\nContent-Type: multipart/mixed; boundary=example\n\n--example\nContent-Type: application/octet-stream\nContent-Disposition: attachment; filename=second.txt\n\nSecond statement\n--example--\n"
        ))
    };
    let first = arrival("Statement delivery");
    let part = first.parts.iter().find(|p| p.path.is_some()).unwrap();
    let attachment = part.path.as_deref().unwrap();
    let before = snapshot(&archive);
    run(&f, "link", &["3", "--file", attachment], false);
    assert_eq!(show_work(w, b, s, 3).unwrap().evidence[0].messages.len(), 1);
    assert_eq!(snapshot(&archive), before);
    let second = arrival("Statement redelivery");
    assert_eq!(
        second.parts.iter().find_map(|p| p.path.as_deref()),
        Some(attachment)
    );
    let before = snapshot(&archive);
    run(&f, "done", &["3", "--note", "Received"], false);
    let listed = json_work(&f, "list", &["--case", "Statements"]);
    assert_eq!(listed.as_array().unwrap().len(), 2);
    let show = || json_work(&f, "show", &["3"]);
    let shown = show();
    assert_eq!(shown["history"][2]["state"], "done");
    assert_eq!(shown["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(shown["evidence"][0]["path"], attachment);
    assert_eq!(
        shown["evidence"][0]["messages"],
        json!([
            {"sha256": first.sha256, "path": format!("{}/message.eml", first.folder)},
            {"sha256": second.sha256, "path": format!("{}/message.eml", second.folder)},
        ])
    );
    assert_eq!(snapshot(&archive), before);

    f.success("refresh", &[]);
    let view = milton::inspect_index(w, b, s).unwrap();
    let occurrence = view
        .occurrences
        .iter()
        .find(|o| o.path == format!("archive/{attachment}"))
        .unwrap();
    let rule = b.with_file_name("rule.lua");
    fs::write(&rule, "return 'statement'").unwrap();
    let plan = milton::plan_filing(
        w,
        b,
        s,
        &FilingRequest {
            generation: &view.generation,
            occurrence_id: &occurrence.occurrence_id,
            rule: &rule,
            categories: &["statement".into()],
            executable: Path::new(env!("CARGO_BIN_EXE_milton")),
        },
    )
    .unwrap()
    .unwrap();
    milton::approve_filing(w, b, s, &plan.plan_id).unwrap();
    milton::apply_filing(w, b, s, &plan.plan_id).unwrap();
    assert!(!archive.join(attachment).exists());
    assert!(archive.join("statement/second.txt").is_file());
    let before = snapshot(&archive);
    assert_eq!(show(), shown);
    assert_eq!(snapshot(&archive), before);
}

#[test]
fn evidence_from_search_uses_archive_relative_path_and_reports_each_outcome() {
    let digest = "98ea6e4f216f2fb4b69fff9b3a44842c38686ca685f3f55dc48c5d3fb1107be4";
    for json_mode in [false, true] {
        let f = fixture();
        let archive = f.workspace.join("archive");
        fs::write(archive.join("first.txt"), b"hi\n").unwrap();
        fs::write(archive.join("copy.txt"), b"hi\n").unwrap();
        f.valid("init");
        f.success("refresh", &[]);
        run(&f, "add", &["--kind", "task", "--title", "Review"], false);
        let hits = f.hits("first");
        let found = hits[0]["path"].as_str().unwrap();
        assert_eq!(found, "archive/first.txt");
        let out = command(&f, "link", &["1", "--file", found], true)
            .output()
            .unwrap();
        let message = String::from_utf8_lossy(&out.stderr);
        assert!(message.contains("Start the path at the archive root, without the archive folder name printed by index search."));
        assert!(!message.contains(found));
        error(out, "invalid_work_file");

        for (action, args, status, changed, path, text) in [
            (
                "link",
                &["1", "--file", "first.txt"],
                "linked",
                true,
                Some("first.txt"),
                format!("Linked evidence for work #1: \"first.txt\" (SHA-256 {digest})."),
            ),
            (
                "link",
                &["1", "--file", "copy.txt"],
                "already_linked",
                false,
                Some("first.txt"),
                format!("Bytes already linked to work #1 as \"first.txt\" (SHA-256 {digest})."),
            ),
            (
                "unlink",
                &["1", "--file", "copy.txt"],
                "unlinked",
                true,
                Some("first.txt"),
                format!("Unlinked evidence for work #1: \"first.txt\" (SHA-256 {digest})."),
            ),
            (
                "unlink",
                &["1", "--file", "copy.txt"],
                "not_linked",
                false,
                Some("copy.txt"),
                format!(
                    "Bytes from \"copy.txt\" (SHA-256 {digest}) are not linked to work #1. Use --sha256 from `milton work show` to unlink recorded bytes."
                ),
            ),
        ] {
            let output = run(&f, action, args, json_mode);
            if json_mode {
                assert_eq!(
                    serde_json::from_str::<Value>(&output).unwrap(),
                    json!({"number":1,"changed":changed,"status":status,"path":path,"sha256":digest})
                );
            } else {
                assert_eq!(output.trim_end(), text);
            }
        }
        let missing = json_work(&f, "unlink", &["1", "--sha256", digest]);
        assert_eq!(
            missing,
            json!({"number":1,"changed":false,"status":"not_linked","path":null,"sha256":digest})
        );
        assert_eq!(
            json_work(&f, "show", &["1"])["history"][2]["path"],
            "first.txt"
        );
    }
}

#[test]
fn identical_bytes_can_be_linked_and_unlinked_independently_on_two_items() {
    let f = fixture();
    f.valid("init");
    f.success("refresh", &[]);
    for n in ["1", "2"] {
        run(&f, "add", &["--kind", "task", "--title", "Review"], false);
        assert_eq!(
            json_work(&f, "link", &[n, "--file", "nota.pdf"])["changed"],
            true
        );
    }
    assert_eq!(
        json_work(&f, "unlink", &["1", "--file", "nota.pdf"])["changed"],
        true
    );
    assert_eq!(json_work(&f, "show", &["1"])["evidence"], json!([]));
    let second = json_work(&f, "show", &["2"]);
    assert_eq!(second["history"].as_array().unwrap().len(), 2);
    assert_eq!(second["evidence"][0]["path"], "nota.pdf");
    assert_eq!(
        json_work(&f, "unlink", &["2", "--file", "nota.pdf"])["changed"],
        true
    );
    assert_eq!(json_work(&f, "show", &["2"])["evidence"], json!([]));
}

#[test]
fn source_messages_count_repeated_parts_once_and_include_forwarded_attachments() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    fs::write(w.join("archive/sample.bin"), b"hi").unwrap();
    f.valid("init");
    f.success("refresh", &[]);
    run(&f, "add", &["--kind", "task", "--title", "Review"], false);
    run(&f, "link", &["1", "--file", "sample.bin"], false);
    let eml = b.with_file_name("sample.eml");
    let attachment = "--part\nContent-Type: application/octet-stream\nContent-Disposition: attachment; filename=sample.bin\n\nhi\n";
    let import = |raw: &str| {
        fs::write(&eml, raw).unwrap();
        import_mail(w, b, s, &eml).unwrap().message
    };
    let repeated = import(&format!(
        "Subject: Repeated\nContent-Type: multipart/mixed; boundary=part\n\n{attachment}{attachment}--part--\n"
    ));
    let sources = || json_work(&f, "show", &["1"])["evidence"][0]["messages"].clone();
    assert_eq!(
        sources(),
        json!([{"sha256":repeated.sha256,"path":format!("{}/message.eml", repeated.folder)}])
    );
    let forwarded = import(&format!(
        "Subject: Forwarded\nContent-Type: message/rfc822\n\nSubject: Inner\nContent-Type: multipart/mixed; boundary=part\n\n{attachment}--part--\n"
    ));
    assert_eq!(
        sources(),
        json!([
            {"sha256":repeated.sha256,"path":format!("{}/message.eml", repeated.folder)},
            {"sha256":forwarded.sha256,"path":format!("{}/message.eml", forwarded.folder)},
        ])
    );
}

#[test]
fn evidence_refuses_unsafe_paths_without_echoing_them() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    f.valid("init");
    f.success("refresh", &[]);
    let archive = f.workspace.join("archive");
    let outside = f.binding.with_file_name("private-outside.txt");
    fs::write(&outside, b"outside").unwrap();
    fs::create_dir(archive.join("private-folder")).unwrap();
    fs::write(archive.join("private-folder/plain"), b"inside").unwrap();
    symlink("private-folder", archive.join("private-dirlink")).unwrap();
    symlink("private-folder/plain", archive.join("private-link")).unwrap();
    fs::hard_link(&outside, archive.join("private-hardlink")).unwrap();
    fs::create_dir(archive.join(".milton-mail-private-stage")).unwrap();
    fs::write(archive.join(".milton-mail-private-stage/file"), b"stage").unwrap();
    fs::create_dir(archive.join(".milton-stage")).unwrap();
    fs::write(archive.join(".milton-stage/file"), b"stage").unwrap();
    run(&f, "add", &["--kind", "task", "--title", "Review"], false);
    let before = f.snapshot();
    for path in [
        outside.to_str().unwrap(),
        archive.join("private-folder/plain").to_str().unwrap(),
        "../private-outside.txt",
        "private-folder",
        "private-folder/plain/",
        "private-dirlink/plain",
        "private-link",
        "private-hardlink",
        ".milton-id",
        ".MILTON-ID",
        ".milton-mail-private-stage/file",
        ".milton-stage/file",
    ] {
        let output = command(&f, "link", &["1", "--file", path], true)
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&output.stderr).contains(path));
        error(output, "invalid_work_file");
    }
    for args in [&["1"][..], &["1", "--file", "nota.pdf", "--sha256", "xyz"]] {
        error(
            command(&f, "unlink", args, true).output().unwrap(),
            "invalid_arguments",
        );
    }
    error(
        command(&f, "unlink", &["1", "--sha256", "xyz"], true)
            .output()
            .unwrap(),
        "invalid_work_digest",
    );
    assert_eq!(f.snapshot(), before);
}
