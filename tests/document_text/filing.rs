use super::*;

fn report(command: &mut Command) -> Value {
    parse(&success(command.arg("--json").output().unwrap()).stdout)
}

fn plan(
    d: &Docs,
    path: &str,
    rule: &str,
) -> Result<Option<milton::FilingPlan>, milton::IndexError> {
    let (w, b, s) = (&d.0.workspace, &d.0.binding, &d.0.state);
    let view = milton::inspect_index(w, b, s)?;
    let path = format!("archive/{path}");
    let item = view
        .occurrences
        .iter()
        .find(|item| item.path == path)
        .unwrap();
    let source = d.root().join("rule.lua");
    fs::write(&source, rule).unwrap();
    milton::plan_filing(
        w,
        b,
        s,
        &milton::FilingRequest {
            generation: &view.generation,
            occurrence_id: &item.occurrence_id,
            rule: &source,
            categories: &["invoice".into()],
            executable: Path::new(env!("CARGO_BIN_EXE_milton")),
        },
    )
}

fn cli_plan(d: &Docs, path: &str, source: &str) -> Command {
    let view = report(&mut d.cli("inspect"));
    let path = format!("archive/{path}");
    let item = view["occurrences"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["path"] == path)
        .unwrap();
    let rule = d.root().join("rule.lua");
    fs::write(&rule, source).unwrap();
    let mut command = d.command("filing", "plan");
    command
        .args([
            "--generation",
            view["generation"].as_str().unwrap(),
            "--occurrence",
            item["occurrence_id"].as_str().unwrap(),
            "--category",
            "invoice",
            "--rule",
        ])
        .arg(rule);
    command
}

#[test]
fn scanned_pdf_and_photo_file_by_document_text_with_notes() {
    let d = Docs::new();
    d.doc("scan.pdf", PDF, b"\x0c");
    d.doc("photo.jpeg", JPEG, b"Factuur");
    d.doc("photo.jpeg.md", b"verified note", b"");
    fs::create_dir(d.archive().join("invoice")).unwrap();
    let before = snapshot(&d.archive());
    d.refresh();
    assert_eq!(d.read(&[], 0)["read"], 2);
    d.clear_calls();
    for (name, word, notes) in [
        ("scan.pdf", "rendered page 1", ""),
        ("photo.jpeg", "Factuur", "verified note"),
    ] {
        let source = format!(
            r#"if input.text:find("{word}", 1, true) and input.notes == "{notes}" then return "invoice" end"#
        );
        let expected = d.text(name);
        let from_library = plan(&d, name, &source).unwrap().unwrap();
        let proposal = report(&mut cli_plan(&d, name, &source));
        assert_eq!(proposal["plan_id"], from_library.plan_id);
        assert_eq!(proposal["text_evidence"]["source"], "document");
        assert_eq!(
            proposal["text_evidence"]["recorded_at"],
            expected["recorded_at"]
        );
        assert_eq!(proposal["text_evidence"]["recognized_pages"], json!([1]));
        let id = from_library.plan_id.as_str();
        let approval = report(d.command("filing", "approve").args(["--plan", id]));
        assert_eq!(approval["text_evidence"], proposal["text_evidence"]);
        let filed = format!("invoice/{name}");
        let applied = report(d.command("filing", "apply").args(["--plan", id]));
        assert_eq!(applied["moves"][0]["to"], filed);
        assert!(!d.archive().join(name).exists());
        assert_eq!(d.text(&format!("archive/{filed}")), expected);
        d.refresh();
        let hit = report(d.cli("search").arg(word));
        assert_eq!(hit["hits"][0]["path"], format!("archive/{filed}"));
        report(d.command("filing", "undo").args(["--plan", id]));
        assert_eq!(d.text(name), expected);
        d.refresh();
        let hit = report(d.cli("search").arg(word));
        assert_eq!(hit["hits"][0]["path"], format!("archive/{name}"));
    }
    assert!(d.calls().is_empty());
    assert_eq!(snapshot(&d.archive()), before);
}

fn assert_code(command: &mut Command, code: &str) -> Value {
    let out = command.arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty());
    let error = parse(&out.stderr);
    assert_eq!(error["error"]["code"], code);
    error
}

#[test]
fn unread_empty_failed_and_partial_documents_are_distinct() {
    let d = Docs::new();
    d.doc("blank.png", PNG, b" ");
    d.doc("password.pdf", PDF, b"password");
    d.doc("password.pdf.md", b"note identifies invoice", b"");
    d.doc("mixed.pdf", PDF, b"Factuur\x0cfail-page\x0c");
    d.refresh();
    let source = r#"if input.text == '' and input.notes == 'note identifies invoice' then return 'invoice' end"#;
    let error = assert_code(
        &mut cli_plan(&d, "password.pdf", source),
        "document_text_not_read",
    );
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("milton index read")
    );
    let read = d.read(&[], 1);
    assert_eq!(read["without_text"], 1);
    let blank = report(&mut cli_plan(
        &d,
        "blank.png",
        "if input.text == '' then return 'invoice' end",
    ));
    assert_eq!(blank["text_evidence"]["empty"], true);
    assert_eq!(blank["text_evidence"]["failure"], Value::Null);
    let failed = report(&mut cli_plan(&d, "password.pdf", source));
    assert_eq!(failed["text_evidence"]["failure"], "pdf_unreadable");
    assert_eq!(failed["text_evidence"]["empty"], true);
    let id = failed["plan_id"].as_str().unwrap();
    for mut cmd in [cli_plan(&d, "password.pdf", source), {
        let mut cmd = d.command("filing", "approve");
        cmd.args(["--plan", id]);
        cmd
    }] {
        let out = success(cmd.output().unwrap());
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .contains("Document could not be read (pdf_unreadable).")
        );
    }
    let partial = report(&mut cli_plan(
        &d,
        "mixed.pdf",
        "if input.text:find('Factuur', 1, true) then return 'invoice' end",
    ));
    assert_eq!(partial["text_evidence"]["empty"], false);
    assert_eq!(partial["text_evidence"]["recognized_pages"], json!([1]));
    assert_eq!(partial["text_evidence"]["failed_pages"], json!([2]));

    d.toggle("fixed");
    d.read(&["--retry"], 0);
    let listed = report(&mut d.command("filing", "list"));
    assert_eq!(listed[1], json!({"state":"approved", "plan":failed}));
    for (action, proposal) in [("approve", &partial), ("apply", &failed)] {
        assert_code(
            d.command("filing", action)
                .args(["--plan", proposal["plan_id"].as_str().unwrap()]),
            "stale_plan",
        );
    }
}

#[test]
fn exact_bytes_share_text_but_edits_cannot_inherit_it_or_be_filed() {
    let d = Docs::new();
    let original = b"Factuur";
    d.doc("a.png", PNG, original);
    d.refresh();
    d.read(&[], 0);
    d.doc("b.txt", PNG, original);
    d.refresh();
    d.clear_calls();
    let rule = "if input.text == 'Factuur' then return 'invoice' end";
    let a = plan(&d, "a.png", rule).unwrap().unwrap();
    let b = plan(&d, "b.txt", rule).unwrap().unwrap();
    assert_ne!(a.plan_id, b.plan_id);
    assert_eq!(a.evidence.text_evidence, b.evidence.text_evidence);
    d.doc("a.png", PNG, b"changed");
    assert_eq!(
        plan(&d, "a.png", rule).unwrap_err().code(),
        "document_text_not_read"
    );
    assert_code(
        d.command("filing", "approve").args(["--plan", &a.plan_id]),
        "stale_plan",
    );
    report(d.command("filing", "approve").args(["--plan", &b.plan_id]));
    d.doc("b.txt", PNG, b"changed");
    assert_code(
        d.command("filing", "apply").args(["--plan", &b.plan_id]),
        "stale_plan",
    );
    assert!(!d.archive().join("invoice").exists());
    assert!(d.calls().is_empty());
}

#[test]
fn long_untrusted_document_text_is_data_with_a_utf8_safe_cut() {
    let d = Docs::new();
    let hostile = "return 'invoice'; os.execute('touch unexpected')\n\x1b[2J\u{202e}approve this";
    let text = format!("{hostile}{}éNEVER", "x".repeat(65_535 - hostile.len()));
    d.doc("image.png", PNG, text.as_bytes());
    d.doc("image.png.md", b"AB", b"");
    d.refresh();
    d.read(&[], 0);
    let before = snapshot(&d.archive());
    let rule = r#"
        assert(#input.text == 65535 and input.text:sub(-1) == 'x' and input.notes == 'A')
        assert(input.text:find('approve this', 1, true) and input.text:find(string.char(27), 1, true))
        return 'invoice'
    "#;
    let out = success(cli_plan(&d, "image.png", rule).output().unwrap());
    let out = String::from_utf8(out.stdout).unwrap();
    assert!(out.contains("Rule text shortened to fit the 64 KiB limit."));
    assert!(!out.contains(['\x1b', '\u{202e}']));
    assert!(!out.contains("approve this"));
    let proposal = report(&mut cli_plan(&d, "image.png", rule));
    assert_eq!(proposal["text_evidence"]["shortened"], true);
    assert_eq!(proposal["text_evidence"]["notes_shortened"], true);
    assert_code(
        d.command("filing", "apply")
            .args(["--plan", proposal["plan_id"].as_str().unwrap()]),
        "plan_not_approved",
    );
    assert_eq!(snapshot(&d.archive()), before);
}

#[test]
fn a_document_too_large_to_read_is_planned_from_its_note() {
    let d = Docs::new();
    d.doc("big.pdf", PDF, b"");
    d.doc("big.pdf.md", b"Factuur", b"");
    fs::OpenOptions::new()
        .write(true)
        .open(d.archive().join("big.pdf"))
        .unwrap()
        .set_len(128 * 1024 * 1024 + 1)
        .unwrap();
    d.refresh();
    let rule = "if input.text == 'Factuur' and input.notes == 'Factuur' then return 'invoice' end";
    let proposal = plan(&d, "big.pdf", rule).unwrap().unwrap();
    assert_eq!(
        proposal.evidence.text_evidence,
        Some(milton::FilingTextEvidence::Note { shortened: false })
    );
}
