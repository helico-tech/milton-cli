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
fn digit_search_keeps_match_flags_and_withholds_stale_joined_document_text() {
    let d = Docs::new();
    let body = b"Invoice SABLE 4827; IBAN NL12 ABCD 0123 4567 89; total 12.847,50";
    d.doc("a-SABLE-4827.png", PNG, body);
    d.doc("b.png", PNG, body);
    fs::write(d.archive().join("a-SABLE-4827.png.md"), "SABLE / 4827").unwrap();
    d.refresh();
    assert_eq!(d.read(&[], 0)["read"], 1); // Equal bytes share the retained result.

    let matches = report(&d, "SABLE4827");
    let hits = matches["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    for (hit, path, other_sources) in [
        (&hits[0], "archive/a-SABLE-4827.png", true),
        (&hits[1], "archive/b.png", false),
    ] {
        assert_eq!(hit["path"], path);
        assert_eq!(hit["path_match"], other_sources);
        assert_eq!(hit["sidecar_match"], other_sources);
        assert_eq!(hit["document_text_match"], true);
    }
    for query in ["NL12ABCD0123456789", "12847,50"] {
        assert_eq!(
            report(&d, query)["hits"].as_array().unwrap().len(),
            2,
            "{query}"
        );
    }
    assert_eq!(report(&d, "827")["hits"], json!([]));
    let (w, b, s) = (&d.0.workspace, &d.0.binding, &d.0.state);
    let plain = milton::search_index(w, b, s, "SABLE4827").unwrap();
    assert_eq!(plain.len(), 1);
    assert_eq!(plain[0].path, "archive/a-SABLE-4827.png");
    assert!(plain[0].path_match && plain[0].sidecar_match);
    assert!(milton::search_index(w, b, s, "Invoice").unwrap().is_empty());
    assert_eq!(
        report(&d, "Invoice SABLE")["hits"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(report(&d, "Invoice OR SABLE")["hits"], json!([]));
    success(d.cli("rebuild").output().unwrap());
    assert_eq!(report(&d, "SABLE4827"), matches);

    d.doc("b.png", PNG, b"edited original");
    let after = report(&d, "SABLE4827");
    assert_eq!(after["hits"], json!([hits[0]]));
    assert_eq!(after["without_current_text"], 1);
    d.doc("a-SABLE-4827.png", PNG, b"another edit");
    let mut remaining = hits[0].clone();
    remaining
        .as_object_mut()
        .unwrap()
        .remove("document_text_match");
    for query in ["SABLE4827", "SABLE 4827"] {
        let after = report(&d, query);
        assert_eq!(after["hits"], json!([remaining]));
        assert_eq!(after["without_current_text"], 2);
    }
}

#[test]
fn partial_pdf_continues_past_scattered_failures_and_reports_skipped_pages() {
    let d = Docs::new();
    d.doc("partial.pdf", PDF, b"fail-page\x0cgood\x0cfail-page\x0cgood\x0cfail-page\x0cavailable\x0cfail-page\x0cfail-page\x0cfail-page\x0cskipped\x0cskipped again\x0c");
    d.refresh();
    let pages = json!([1, 3, 5, 7, 8, 9, 10, 11]);
    let failed = json!([{"path":"archive/partial.pdf", "reason":"recognition_failed", "failed_pages":pages}]);
    assert_eq!(d.read(&[], 1)["failed"], failed);
    assert!(d.calls().contains("-f 9 -l 9"));
    assert!(!d.calls().contains("-f 10 -l 10"));
    assert_eq!(
        report(&d, "rendered page 6")["hits"][0]["document_text_match"],
        true
    );
    assert_eq!(
        report(&d, "skipped again")["hits"][0]["document_text_match"],
        true
    );
    assert_eq!(report(&d, "rendered page 6")["without_current_text"], 0);
    let retained = d.text("partial.pdf");
    assert_eq!(retained["failed_pages"], pages);
    let show = success(d.cli("text").arg("partial.pdf").output().unwrap());
    assert_eq!(
        String::from_utf8_lossy(&show.stderr).trim(),
        "Missing recognition on pages: 1, 3, 5, 7–11"
    );
    let summary = d.cli("read").output().unwrap();
    assert_eq!(summary.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&summary.stdout).contains("failed pages: 1, 3, 5, 7–11"));
    d.clear_calls();
    assert_eq!(d.read(&[], 1)["failed"], failed);
    assert!(d.calls().is_empty());

    d.toggle("fixed");
    assert_eq!(d.read(&["--retry"], 0)["read"], 1);
    assert!(d.calls().contains("-f 10 -l 10"));
}

#[test]
fn typed_page_breaks_the_streak_of_failed_scans() {
    let d = Docs::new();
    let typed = "Typed rent agreement. ".repeat(15);
    let body = format!("fail-page\x0cfail-page\x0c{typed}\x0cfail-page\x0cscan\x0c");
    d.doc("streak.pdf", PDF, body.as_bytes());
    d.refresh();

    assert_eq!(
        d.read(&[], 1)["failed"],
        json!([{
            "path": "archive/streak.pdf", "reason": "recognition_failed", "failed_pages": [1, 2, 4]
        }])
    );
    let text = d.text("streak.pdf");
    assert_eq!(text["recognized_pages"], json!([5]));
    let body = text["text"].as_str().unwrap();
    assert!(body.contains(typed.trim()));
    assert!(body.ends_with("rendered page 5"));
}

#[test]
fn retry_without_any_text_keeps_search_terms_and_the_previous_result() {
    let d = Docs::new();
    d.doc("partial.pdf", PDF, b"recoverable\x0cfail-page\x0c");
    d.refresh();
    let original = d.read(&[], 1);
    let retained = d.text("partial.pdf");
    d.toggle("pdf-text-fails");
    assert_eq!(
        d.read(&["--retry"], 1)["failed"],
        json!([{"path":"archive/partial.pdf", "reason":"pdf_unreadable"}])
    );
    assert_eq!(d.text("partial.pdf"), retained);
    assert_eq!(
        report(&d, "recoverable")["hits"][0]["document_text_match"],
        true
    );
    assert_eq!(d.read(&[], 1)["failed"], original["failed"]);

    fs::remove_file(d.root().join("pdf-text-fails")).unwrap();
    d.toggle("blank-pdf");
    assert_eq!(
        d.read(&["--retry"], 0)["without_text_paths"],
        json!(["archive/partial.pdf"])
    );
    assert_eq!(d.text("partial.pdf"), retained);
}

#[test]
fn caps_pdf_recognition_at_five_hundred_scanned_pages_but_keeps_direct_text() {
    let d = Docs::new();
    let body = format!(
        "{}{}\x0clate margin note\x0clast margin note\x0c",
        "scan\x0c".repeat(500),
        "Typed page after the cap. ".repeat(12),
    );
    d.doc("long.pdf", PDF, body.as_bytes());
    d.refresh();
    assert_eq!(
        d.read(&[], 1)["failed"],
        json!([{
            "path": "archive/long.pdf", "reason": "too_many_pages", "failed_pages": [502, 503]
        }])
    );
    let text = d.text("long.pdf");
    let recognized = text["recognized_pages"].as_array().unwrap();
    assert_eq!(recognized.len(), 500);
    assert_eq!(recognized.last().unwrap(), 500);
    assert_eq!(text["failed_pages"], json!([502, 503]));
    assert!(
        text["text"]
            .as_str()
            .unwrap()
            .ends_with("late margin note\n\nlast margin note")
    );
    assert_eq!(
        report(&d, "last margin note")["hits"][0]["document_text_match"],
        true
    );
}

#[test]
fn retry_accepts_revised_bytes_when_size_and_mtime_match_the_snapshot() {
    let d = Docs::new();
    for file in ["a.png", "b.png"] {
        d.doc(file, PNG, b"broken");
    }
    d.refresh();
    assert_eq!(d.read(&[], 1)["failed"].as_array().unwrap().len(), 2);
    for file in ["a.png", "b.png"] {
        let path = d.archive().join(file);
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        d.doc(file, PNG, b"usable");
        fs::File::open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(before))
            .unwrap();
    }
    let retry = d.read(&["--retry"], 0);
    assert_eq!(retry["read"], 1);
    assert_eq!(retry["already_read"], 1);
    assert_eq!(d.text("a.png")["text"], "usable");
    assert_eq!(d.text("b.png")["text"], "usable");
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
fn changed_attributes_and_filing_moves_keep_text_but_edits_invalidate_it() {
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
    d.clear_calls();
    assert_eq!(d.text("invoice/scan.png")["text"], "jacaranda");
    d.refresh();
    let found = report(&d, "jacaranda");
    assert_eq!(found["without_current_text"], 0);
    assert_eq!(found["hits"][0]["path"], "archive/invoice/scan.png");
    assert_eq!(d.read(&[], 0)["already_read"], 1);
    assert!(d.calls().is_empty());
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
fn readers_and_writers_wait_for_short_writer_lock() {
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
            ("refresh", &[][..]),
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
