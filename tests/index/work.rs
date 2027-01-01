use super::*;
use milton::{
    DueDate, WorkChange, WorkDraft, WorkEdit, WorkEvent, WorkKind, WorkState, add_work,
    change_work, list_work, show_work,
};
use serde_json::{Value, json};

#[path = "work_evidence.rs"]
mod evidence;

fn command(f: &Fixture, action: &str, args: &[&str], json: bool) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_milton"));
    cmd.args(["work", action])
        .arg(&f.workspace)
        .arg("--binding")
        .arg(&f.binding)
        .arg("--state")
        .arg(&f.state)
        .args(args);
    if json {
        cmd.arg("--json");
    }
    cmd
}

fn run(f: &Fixture, action: &str, args: &[&str], json: bool) -> String {
    let out = command(f, action, args, json).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn each_work_command_in_text_and_json() {
    for json_mode in [false, true] {
        let f = fixture();
        f.valid("init");
        f.success("refresh", &[]);
        let archive = f.workspace.join("archive");
        let before = snapshot(&archive);
        let add = [
            "--kind",
            "expectation",
            "--title",
            "  Cafe\u{301}  ",
            "--party",
            "Example Co",
            "--due",
            "2028-02-29",
        ];
        let mut history = Vec::new();
        for (action, args, text, state) in [
            ("add", add.as_slice(), "Added work #1.", "open"),
            (
                "edit",
                &["1", "--title", "Collect", "--clear-due"],
                "Recorded work #1 version 2 (open): \"Collect\".",
                "open",
            ),
            (
                "done",
                &["1", "--note", "Received"],
                "Recorded work #1 version 3 (done): \"Collect\".",
                "done",
            ),
            (
                "reopen",
                &["1"],
                "Recorded work #1 version 4 (open): \"Collect\".",
                "open",
            ),
            (
                "drop",
                &["1", "--note", "Not needed"],
                "Recorded work #1 version 5 (dropped): \"Collect\".",
                "dropped",
            ),
        ] {
            let out = run(&f, action, args, json_mode);
            if json_mode {
                let update: Value = serde_json::from_str(&out).unwrap();
                assert_eq!(update["changed"], true);
                let item = &update["item"];
                assert_eq!(item["number"], 1);
                assert_eq!(item["version"], history.len() + 1);
                assert_eq!(item["state"], state);
                assert!(item["recorded_at"].as_str().unwrap().ends_with('Z'));
                history.push(item.clone());
            } else {
                assert_eq!(out.trim_end(), text);
            }
        }
        let show = run(&f, "show", &["1"], json_mode);
        let open = run(&f, "list", &[], json_mode);
        let all = run(&f, "list", &["--all"], json_mode);
        let repeat = run(&f, "drop", &["1", "--note", " Not needed "], json_mode);
        if json_mode {
            assert_eq!(history[0]["title"], "Café");
            assert_eq!(history[0]["party"], "Example Co");
            assert_eq!(history[0]["due"], "2028-02-29");
            assert_eq!(history[1]["due"], Value::Null);
            assert_eq!(history[2]["note"], "Received");
            assert_eq!(history[3]["note"], Value::Null);
            assert_eq!(
                serde_json::from_str::<Value>(&show).unwrap(),
                json!({"history": history.iter().cloned().map(|mut item| {
                    item["event"] = json!("version");
                    item
                }).collect::<Vec<_>>(), "evidence": [], "replies": []})
            );
            assert_eq!(serde_json::from_str::<Value>(&open).unwrap(), json!([]));
            assert_eq!(
                serde_json::from_str::<Value>(&all).unwrap(),
                json!([history[4]])
            );
            assert_eq!(
                serde_json::from_str::<Value>(&repeat).unwrap(),
                json!({"changed":false,"item":history[4]})
            );
        } else {
            for want in [
                "Café",
                "Collect",
                "Example Co",
                "2028-02-29",
                "Received",
                "Not needed",
            ] {
                assert!(show.contains(want), "{show}");
            }
            assert_eq!(show.lines().count(), 5);
            assert!(show.lines().all(|line| line.contains("Z ")));
            assert_eq!(open, "No work items.\n");
            assert!(all.contains("dropped expectation"));
            assert_eq!(repeat, "Work #1 unchanged.\n");
        }
        assert_eq!(run(&f, "show", &["1"], json_mode), show);
        assert_eq!(snapshot(&archive), before);
    }
}

#[test]
fn case_is_a_versioned_name_with_exact_normalized_filtering() {
    let f = fixture();
    f.valid("init");
    f.success("refresh", &[]);
    run(
        &f,
        "add",
        &[
            "--kind",
            "task",
            "--title",
            "Review",
            "--case",
            "  Cafe\u{301}  ",
        ],
        false,
    );
    let list = |case| run(&f, "list", &["--case", case], false);
    assert!(list("Café").contains("(case: \"Café\")"));
    assert!(list("  Cafe\u{301}  ").contains("(case: \"Café\")"));
    let empty = "No open work items in this case. Use --all to include done and dropped items.\n";
    assert_eq!(list("café"), empty);
    assert_eq!(
        run(&f, "edit", &["1", "--case", "Café"], false),
        "Work #1 unchanged.\n"
    );
    run(&f, "edit", &["1", "--case", "Statements"], false);
    assert_eq!(list("Café"), empty);
    assert!(list("Statements").contains("Review"));
    run(&f, "edit", &["1", "--clear-case"], false);
    assert_eq!(list("Statements"), empty);
    assert!(!run(&f, "list", &[], false).contains("case:"));
    let history = run(&f, "show", &["1"], false);
    assert!(
        history
            .lines()
            .zip(["case: \"Café\"", "case: \"Statements\"", "v3"])
            .all(|(line, expected)| line.contains(expected)),
        "{history}"
    );
    assert_eq!(history.lines().count(), 3);
    run(&f, "edit", &["1", "--case", "Statements"], false);
    run(&f, "done", &["1"], false);
    assert_eq!(list("Statements"), empty);
    assert!(run(&f, "list", &["--case", "Statements", "--all"], false).contains("done task"));
}

fn json_work(f: &Fixture, action: &str, args: &[&str]) -> Value {
    serde_json::from_str(&run(f, action, args, true)).unwrap()
}

#[test]
fn evidence_follows_recorded_bytes_not_the_live_path() {
    let f = fixture();
    let archive = f.workspace.join("archive");
    let file = archive.join("statement.txt");
    fs::write(&file, b"draft").unwrap();
    f.valid("init");
    f.success("refresh", &[]);
    run(&f, "add", &["--kind", "task", "--title", "Review"], false);
    fs::write(&file, b"hi\n").unwrap();
    fs::copy(&file, archive.join("copy.txt")).unwrap();
    let before = snapshot(&archive);
    let change = |action, path| json_work(&f, action, &["1", "--file", path])["changed"].clone();
    let show = || json_work(&f, "show", &["1"]);
    assert_eq!(change("link", "statement.txt"), true);
    assert_eq!(change("link", "statement.txt"), false);
    assert_eq!(change("link", "copy.txt"), false);
    assert_eq!(snapshot(&archive), before);
    let initial = show();
    let evidence = &initial["evidence"][0];
    let digest = "98ea6e4f216f2fb4b69fff9b3a44842c38686ca685f3f55dc48c5d3fb1107be4";
    assert_eq!(evidence["path"], "statement.txt");
    assert_eq!(evidence["size"], 3);
    assert_eq!(evidence["sha256"], digest);
    assert!(evidence["recorded_at"].as_str().unwrap().ends_with('Z'));
    fs::rename(&file, archive.join("moved.txt")).unwrap();
    assert_eq!(show(), initial);
    error(
        command(&f, "link", &["1", "--file", "statement.txt"], true)
            .output()
            .unwrap(),
        "invalid_work_file",
    );
    fs::write(&file, b"replacement").unwrap();
    assert_eq!(show(), initial);
    assert_eq!(change("unlink", "statement.txt"), false);
    let fixture::Snapshot::Directory(mut before) = snapshot(&archive) else {
        unreachable!()
    };
    assert_eq!(change("unlink", "moved.txt"), true);
    run(&f, "edit", &["1", "--title", "Review again"], false);
    assert_eq!(change("link", "copy.txt"), true);
    fs::remove_file(archive.join("copy.txt")).unwrap();
    assert_eq!(show()["evidence"][0]["path"], "copy.txt");
    assert_eq!(
        json_work(&f, "unlink", &["1", "--sha256", digest])["changed"],
        true
    );
    assert_eq!(
        json_work(&f, "unlink", &["1", "--sha256", digest])["changed"],
        false
    );
    let shown = show();
    assert_eq!(shown["evidence"], json!([]));
    assert_eq!(
        shown["history"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["event"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "version", "linked", "unlinked", "version", "linked", "unlinked"
        ]
    );
    assert_eq!(shown["history"][2]["path"], "statement.txt");
    assert_eq!(shown["history"][5]["path"], "copy.txt");
    before.remove(std::ffi::OsStr::new("copy.txt"));
    let after = snapshot(&archive);
    assert_eq!(fixture::Snapshot::Directory(before), after);
    for op in ["refresh", "rebuild"] {
        f.success(op, &[]);
        assert_eq!(show(), shown);
    }
    assert_eq!(snapshot(&archive), after);
}

#[test]
fn a_later_note_is_kept_and_text_prints_as_typed() {
    let f = fixture();
    f.valid("init");
    f.success("refresh", &[]);
    let title = "--title=-50% \"off\" 👨\u{200d}👩\u{200d}👧 हिन्दी";
    run(&f, "add", &["--kind", "task", title], false);
    run(&f, "done", &["1", "--note", "Received by post"], false);
    run(&f, "done", &["1"], false);
    run(&f, "done", &["1", "--note", "See folder B"], false);
    let shown = "\"-50% \\\"off\\\" 👨\u{200d}👩\u{200d}👧 हिन्दी\"";
    let history = run(&f, "show", &["1"], false);
    let lines: Vec<_> = history.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(|line| line.contains(shown)), "{history}");
    assert!(lines[1].ends_with("(note: \"Received by post\")"));
    assert!(lines[2].contains(" done task") && lines[2].ends_with("(note: \"See folder B\")"));
    assert!(matches!(
        add_work(
            &f.workspace,
            &f.binding,
            &f.state,
            WorkDraft {
                kind: WorkKind::Task,
                title: " \u{200b}\u{feff} ",
                party: None,
                due: None,
                case: None
            }
        ),
        Err(milton::IndexError::InvalidWorkText)
    ));
}

#[test]
fn list_order_history_and_refresh_survival_through_library() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    f.valid("init");
    f.success("refresh", &[]);
    let add = |title, due: Option<&str>| {
        add_work(
            w,
            b,
            s,
            WorkDraft {
                kind: WorkKind::Task,
                title,
                party: Some("Example"),
                due: due.map(|d| d.parse().unwrap()),
                case: None,
            },
        )
        .unwrap()
    };
    let items = [
        add("No date", None),
        add("Later", Some("2029-01-01")),
        add("Earlier", Some("2028-12-01")),
        add("Same date", Some("2028-12-01")),
    ];
    assert_eq!(items.each_ref().map(|item| item.item.number), [1, 2, 3, 4]);
    let change = |n, op| change_work(w, b, s, n, op).unwrap();
    let clear = change(
        2,
        WorkChange::Edit(WorkEdit {
            party: Some(None),
            due: Some(None),
            ..WorkEdit::default()
        }),
    );
    assert!(clear.changed);
    assert_eq!(clear.item.party, None);
    assert_eq!(clear.item.due, None);
    assert!(
        !change(
            2,
            WorkChange::Edit(WorkEdit {
                title: Some(" Later "),
                ..WorkEdit::default()
            })
        )
        .changed
    );
    let dated = change(
        2,
        WorkChange::Edit(WorkEdit {
            due: Some(Some("2029-01-01".parse().unwrap())),
            ..WorkEdit::default()
        }),
    );
    let order = |all| {
        list_work(w, b, s, all, None)
            .unwrap()
            .into_iter()
            .map(|item| item.number)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(false), [3, 4, 2, 1]);
    let done = change(
        2,
        WorkChange::SetState {
            state: WorkState::Done,
            note: Some("Complete"),
        },
    );
    assert!(
        !change(
            2,
            WorkChange::SetState {
                state: WorkState::Done,
                note: None
            }
        )
        .changed
    );
    assert_eq!(order(false), [3, 4, 1]);
    assert_eq!(order(true), [3, 4, 2, 1]);
    let archive = f.workspace.join("archive");
    let before = snapshot(&archive);
    for action in ["rebuild", "refresh", "rebuild"] {
        f.success(action, &[]);
        assert_eq!(
            show_work(w, b, s, 2)
                .unwrap()
                .history
                .into_iter()
                .map(|event| match event {
                    WorkEvent::Version(item) => item,
                    _ => panic!("unexpected evidence event"),
                })
                .collect::<Vec<_>>(),
            [
                items[1].item.clone(),
                clear.item.clone(),
                dated.item.clone(),
                done.item.clone()
            ]
        );
        assert_eq!(order(true), [3, 4, 2, 1]);
    }
    assert_eq!(add("Next", None).item.number, 5);
    assert_eq!(snapshot(&archive), before);
}

#[test]
fn invalid_work_input_does_not_change_archive_or_state() {
    let f = fixture();
    let (w, b, s) = (&f.workspace, &f.binding, &f.state);
    f.valid("init");
    let before = f.snapshot();
    assert_eq!(
        list_work(w, b, s, false, None).unwrap_err().code(),
        "index_not_refreshed"
    );
    assert_eq!(f.snapshot(), before);
    f.success("refresh", &[]);
    for kind in ["expectation", "obligation"] {
        error(
            command(&f, "add", &["--kind", kind, "--title", "Await"], true)
                .output()
                .unwrap(),
            "work_party_required",
        );
    }
    run(
        &f,
        "add",
        &[
            "--kind",
            "obligation",
            "--title",
            "Supply",
            "--party",
            "Example",
        ],
        true,
    );
    let before = f.snapshot();
    for (action, args, code) in [
        ("edit", &["1", "--clear-party"][..], "work_party_required"),
        (
            "edit",
            &["1", "--party", "New", "--clear-party"],
            "invalid_arguments",
        ),
        (
            "edit",
            &["1", "--due", "2028-01-01", "--clear-due"],
            "invalid_arguments",
        ),
        (
            "edit",
            &["1", "--case", "Test", "--clear-case"],
            "invalid_arguments",
        ),
        ("show", &["0"], "invalid_work_number"),
        ("show", &["abc"], "invalid_work_number"),
        ("show", &["-1"], "invalid_work_number"),
        ("show", &["4294967296"], "invalid_work_number"),
        ("show", &["42"], "work_not_found"),
        ("edit", &["1", "--due", "2027-02-29"], "invalid_work_date"),
        ("drop", &["1", "--note", "line\nbreak"], "invalid_work_text"),
    ] {
        let out = command(&f, action, args, true).output().unwrap();
        error(out, code);
        assert_eq!(f.snapshot(), before);
    }
    for date in [
        "1900-02-29",
        "2028-04-31",
        "2028-2-29",
        "0000-01-01",
        "2028-01-00",
        "2028-13-01",
        "2028-02-29 ",
    ] {
        assert_eq!(
            date.parse::<DueDate>().unwrap_err().code(),
            "invalid_work_date"
        );
    }
    assert!("2000-02-29".parse::<DueDate>().is_ok());
    for text in [
        "",
        "   ",
        "x\x1b",
        "x\u{0085}",
        "x\u{2028}y",
        "x\u{2029}",
        "x\u{061c}",
        "x\u{200f}",
        "x\u{202e}",
        "x\u{2069}",
        &"x".repeat(1025),
    ] {
        assert_eq!(
            add_work(
                w,
                b,
                s,
                WorkDraft {
                    kind: WorkKind::Task,
                    title: text,
                    party: None,
                    due: None,
                    case: None
                }
            )
            .unwrap_err()
            .code(),
            "invalid_work_text"
        );
    }
    assert_eq!(show_work(w, b, s, 1).unwrap().history.len(), 1);
    assert_eq!(f.snapshot(), before);
}
