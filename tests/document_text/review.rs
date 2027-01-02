use super::*;

fn report(d: &Docs, term: &str) -> Value {
    parse(&success(d.cli("search").args([term, "--json"]).output().unwrap()).stdout)
}

fn reading(d: &Docs) -> Command {
    let mut command = d.cli("read");
    command.arg("--json").stdout(std::process::Stdio::piped());
    command
}

#[test]
fn partial_pdf_text_stays_searchable_and_only_three_failed_pages_are_attempted() {
    let d = Docs::new();
    d.doc("partial.pdf", PDF, b"notice\x0cfail-page 2\x0cfail-page 3\x0cavailable\x0cfail-page 5\x0cfail-page 6\x0clater direct text\x0c");
    d.refresh();
    let failed = json!([{"path":"archive/partial.pdf", "reason":"recognition_failed", "failed_pages":[2,3,5]}]);
    assert_eq!(d.read(&[], 1)["failed"], failed);
    assert!(!d.calls().contains("-f 6"));
    assert_eq!(
        d.text("partial.pdf")["text"],
        "notice\nrendered page 1\n\nfail-page 2\n\nfail-page 3\n\navailable\nrendered page 4\n\nfail-page 5\n\nfail-page 6\n\nlater direct text"
    );
    assert_eq!(
        report(&d, "rendered page 4")["hits"][0]["document_text_match"],
        true
    );
    assert_eq!(report(&d, "rendered page 4")["without_current_text"], 0);
    d.clear_calls();
    assert_eq!(d.read(&[], 1)["failed"], failed);
    assert!(d.calls().is_empty());
    d.toggle("fixed");
    assert_eq!(d.read(&["--retry"], 0)["read"], 1);
    assert!(d.calls().contains("-f 6"));
}

#[test]
fn reads_shifted_pdf_header_and_expands_ligatures_and_ignores_tool_warnings() {
    let d = Docs::new();
    d.doc(
        "shifted.pdf",
        b"\n\n",
        format!(
            "%PDF-1.7\n{}ﬀ ﬁ ﬂ ﬃ ﬄ ﬅ ﬆ financial certiﬁcate oﬃce\x0c",
            "typed text ".repeat(24)
        )
        .as_bytes(),
    );
    d.doc("noisy.png", PNG, b"noisy");
    d.doc("._noisy.png", b"attribute companion", b"");
    d.doc("._noisy.png.md", b"\xff", b"");
    d.refresh();
    let out = success(d.cli("read").output().unwrap());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("._"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("SECRET"));
    assert_eq!(d.text("noisy.png")["text"], "legible anyway");
    assert!(
        d.text("shifted.pdf")["text"]
            .as_str()
            .unwrap()
            .ends_with("ff fi fl ffi ffl st st financial certificate office")
    );
    assert_eq!(
        report(&d, "certificate office")["hits"][0]["document_text_match"],
        true
    );
    assert_eq!(report(&d, "certificate office")["without_current_text"], 0);
}

#[test]
fn changed_attributes_keep_text_but_edits_and_filing_moves_report_missing_text() {
    let d = Docs::new();
    d.doc("scan.png", PNG, b"jacaranda");
    d.refresh();
    assert_eq!(report(&d, "jacaranda")["without_current_text"], 1);
    d.read(&[], 0);
    fs::set_permissions(
        d.archive().join("scan.png"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(
        report(&d, "jacaranda")["hits"][0]["document_text_match"],
        true
    );
    assert_eq!(report(&d, "jacaranda")["without_current_text"], 0);
    d.refresh();
    assert_eq!(d.read(&[], 0)["already_read"], 1);
    assert_eq!(d.text("archive/scan.png"), d.text("scan.png"));
    let rules = d.root().join("rule.lua");
    fs::write(&rules, b"return 'invoice'").unwrap();
    let view = parse(&success(d.cli("inspect").arg("--json").output().unwrap()).stdout);
    let plan = parse(
        &success(
            d.command("filing", "plan")
                .args([
                    "--json",
                    "--generation",
                    view["generation"].as_str().unwrap(),
                    "--occurrence",
                    view["occurrences"][0]["occurrence_id"].as_str().unwrap(),
                    "--category",
                    "invoice",
                ])
                .arg("--rule")
                .arg(rules)
                .output()
                .unwrap(),
        )
        .stdout,
    );
    let id = plan["plan_id"].as_str().unwrap();
    for action in ["approve", "apply"] {
        success(
            d.command("filing", action)
                .args(["--plan", id])
                .output()
                .unwrap(),
        );
    }
    let moved = report(&d, "jacaranda");
    assert_eq!(moved["hits"], json!([]));
    assert_eq!(moved["without_current_text"], 1);
    let human = success(d.cli("search").arg("jacaranda").output().unwrap());
    assert!(String::from_utf8_lossy(&human.stdout).contains("milton index refresh"));
    d.refresh();
    assert_eq!(report(&d, "jacaranda")["without_current_text"], 1);
    assert_eq!(d.read(&[], 0)["already_read"], 1);
    assert_eq!(d.text("invoice/scan.png")["text"], "jacaranda");
    d.doc("invoice/scan.png", PNG, b"edited original");
    assert!(
        !d.cli("text")
            .arg("invoice/scan.png")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(report(&d, "jacaranda")["without_current_text"], 1);
}

#[test]
fn waits_to_save_during_continuous_searches_without_repeating_recognition() {
    let d = Docs::new();
    d.doc("a.png", PNG, b"pause first");
    for i in 0..15 {
        d.doc(
            &format!("later-{i}.png"),
            PNG,
            format!("sample {i}").as_bytes(),
        );
    }
    d.refresh();
    let out = watched(&mut reading(&d), |_| {
        d.wait_for_pause();
        let held = fs::File::open(&d.0.state).unwrap();
        held.lock_shared().unwrap();
        d.toggle("resume");
        thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..30 {
                    report(&d, "sample");
                }
            });
            thread::sleep(Duration::from_millis(150));
            held.unlock().unwrap();
        });
    });
    assert_eq!(parse(&success(out).stdout)["read"], 16);
    assert_eq!(
        d.calls()
            .lines()
            .filter(|line| line.starts_with("tesseract stdin"))
            .count(),
        16
    );
}

#[test]
fn text_search_and_status_wait_for_short_writer_lock() {
    let d = Docs::new();
    d.doc("scan.png", PNG, b"legible");
    d.refresh();
    d.read(&[], 0);
    let held = fs::File::open(&d.0.state).unwrap();
    held.lock().unwrap();
    thread::scope(|scope| {
        for (command, args) in [
            ("text", &["scan.png"][..]),
            ("search", &["legible"][..]),
            ("status", &[][..]),
        ] {
            let d = &d;
            scope.spawn(move || success(d.cli(command).args(args).output().unwrap()));
        }
        thread::sleep(Duration::from_millis(150));
        held.unlock().unwrap();
    });
}

#[test]
fn detects_store_alteration_or_replacement_between_documents() {
    for replace in [false, true] {
        let d = Docs::new();
        d.doc("a.png", PNG, b"first saved");
        d.doc("b.png", PNG, b"pause second");
        d.refresh();
        let out = watched(&mut reading(&d), |_| {
            d.wait_for_pause();
            let store = d.0.state.join("index/store.sqlite3");
            let change = if replace {
                let copy = d.root().join("copy");
                fs::copy(&store, &copy).unwrap();
                copy
            } else {
                store.clone()
            };
            rusqlite::Connection::open(&change)
                .unwrap()
                .execute("CREATE TABLE foreign_record (value)", [])
                .unwrap();
            if replace {
                fs::rename(change, &store).unwrap();
            }
            d.toggle("resume");
        });
        assert_eq!(out.status.code(), Some(1));
        let report = parse(&out.stdout);
        assert_eq!(report["read"], 1);
        assert_eq!(report["stopped"], "invalid_index_database");
    }
}

#[test]
fn reports_unreadable_or_multiply_linked_paths_without_remembering_failures() {
    let d = Docs::new();
    d.doc("scan.png", PNG, b"match");
    fs::hard_link(d.archive().join("scan.png"), d.root().join("second-link")).unwrap();
    d.refresh();
    assert_eq!(
        d.read(&[], 1)["failed"],
        json!([{"path":"archive/scan.png", "reason":"multiple_links"}])
    );
    fs::remove_file(d.root().join("second-link")).unwrap();
    let path = d.archive().join("scan.png");
    let original = fs::metadata(&path).unwrap().permissions();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&path).is_err() {
        assert_eq!(
            d.read(&[], 1)["failed"],
            json!([{"path":"archive/scan.png", "reason":"cannot_open"}])
        );
    }
    fs::set_permissions(&path, original).unwrap();
    assert_eq!(d.read(&[], 0)["read"], 1);
}

#[test]
fn checks_osd_and_stops_without_a_failure_if_language_or_program_changes_during_run() {
    for change_program in [false, true] {
        let d = Docs::new();
        d.doc("a.png", PNG, b"pause first");
        d.doc("b.png", PNG, b"second");
        d.refresh();
        d.toggle("no-osd");
        let error = d.cli("read").arg("--json").output().unwrap();
        assert!(String::from_utf8_lossy(&error.stderr).contains("tesseract-ocr-osd"));
        fs::remove_file(d.root().join("no-osd")).unwrap();
        let program = d.root().join("bin/tesseract");
        let saved = d.root().join("tesseract");
        let out = watched(&mut reading(&d), |_| {
            d.wait_for_pause();
            if change_program {
                fs::rename(&program, &saved).unwrap();
            } else {
                let config = d.0.workspace.join("milton.toml");
                fs::write(
                    &config,
                    format!(
                        "{}\n[text]\nlanguages = ['nld']\n",
                        fs::read_to_string(&config).unwrap()
                    ),
                )
                .unwrap();
            }
            d.toggle("resume");
        });
        assert_eq!(out.status.code(), Some(1));
        let report = parse(&out.stdout);
        assert_eq!(report["failed"], json!([]));
        if change_program {
            assert_eq!(report["stopped"], "document_tools_unavailable");
            assert_eq!(d.text("a.png")["text"], "pause first");
            fs::rename(&saved, &program).unwrap();
            assert_eq!(d.read(&[], 0)["read"], 1);
        } else {
            assert_eq!(report["stopped"], "document_languages_changed");
            assert!(
                !d.cli("text")
                    .arg("a.png")
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
            assert_eq!(d.read(&[], 0)["read"], 2);
        }
    }
}
