#[path = "index/fixture.rs"]
#[allow(dead_code)]
mod fixture;

use fixture::{Fixture, fixture, snapshot};
use rustix::process::{Pid, test_kill_process};
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

struct Mailbox {
    f: Fixture,
    directory: PathBuf,
    program: PathBuf,
    config: PathBuf,
}

fn shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

impl Mailbox {
    fn new() -> Self {
        static PYTHON: OnceLock<String> = OnceLock::new();
        let python = PYTHON.get_or_init(|| {
            let out = Command::new("python3")
                .args(["-I", "-B", "-c", "import sys; print(sys.executable)"])
                .output()
                .unwrap();
            String::from_utf8(success(out).stdout)
                .unwrap()
                .trim()
                .to_owned()
        });
        let f = fixture();
        let root = f.binding.parent().unwrap();
        let directory = root.join("mailbox");
        for name in ["new", "cur", "tmp"] {
            fs::create_dir_all(directory.join(name)).unwrap();
        }
        let program = root.join("synthetic himalaya");
        let config = root.join("synthetic config");
        fs::write(&config, b"synthetic tool config\n").unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/himalaya.py");
        fs::write(
            &program,
            format!(
                "#!/bin/sh\nexec {} -I -B {} \"$@\"\n",
                shell(python),
                shell(source.to_str().unwrap())
            ),
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let mailbox = Self {
            f,
            directory,
            program,
            config,
        };
        success(mailbox.cli("index", "init").output().unwrap());
        success(mailbox.cli("index", "refresh").output().unwrap());
        mailbox
    }

    fn root(&self) -> &Path {
        self.f.binding.parent().unwrap()
    }

    fn archive(&self) -> PathBuf {
        self.f.workspace.join("archive")
    }

    fn cli(&self, group: &str, action: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_milton"));
        cmd.current_dir(self.root()).args([
            group,
            action,
            "work",
            "--binding",
            "binding",
            "--state",
            "private",
        ]);
        cmd
    }

    fn fetch_with(&self, program: &Path) -> Command {
        let mut cmd = self.cli("mail", "fetch");
        cmd.arg("--program")
            .arg(program)
            .arg("--config")
            .arg(&self.config)
            .arg("--account=-account with spaces")
            .env("MILTON_SYNTHETIC_SECRET", "do not inherit");
        cmd
    }

    fn fetch(&self) -> Command {
        self.fetch_with(&self.program)
    }

    fn json_fetch(&self) -> Value {
        parse(&success(self.fetch().arg("--json").output().unwrap()).stdout)
    }

    fn listing(&self) -> Value {
        parse(&success(self.cli("mail", "list").arg("--json").output().unwrap()).stdout)
    }

    fn put(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.directory.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn calls(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.root().join("calls.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn clear_calls(&self) {
        fs::remove_file(self.root().join("calls.jsonl")).unwrap();
    }

    fn faults(&self, faults: Value) {
        fs::write(self.root().join("faults.json"), faults.to_string()).unwrap();
    }

    fn list_output(&self, page: &Value) {
        fs::write(self.root().join("list.json"), page.to_string()).unwrap();
    }
}

fn parse(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(bytes)))
}

fn success(out: Output) -> Output {
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    out
}

fn failed(out: Output, code: &str) -> Output {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert_eq!(parse(&out.stderr)["error"]["code"], code);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("SECRET"));
    out
}

fn statuses(report: &Value) -> Vec<&str> {
    report["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["status"].as_str().unwrap())
        .collect()
}

fn simple(subject: &str, day: u8) -> Vec<u8> {
    format!("Subject: {subject}\r\nDate: {day} Jan 2027 00:00:00 +0000\r\n\r\nSynthetic private body\r\n").into_bytes()
}

fn snapshot_after_recovery(m: &Mailbox, expected: &Mailbox) {
    assert_eq!(snapshot(&m.archive()), snapshot(&expected.archive()));
    assert_eq!(m.listing(), expected.listing());
}

#[test]
fn fetch_keeps_exact_messages_and_provenance_without_touching_the_mailbox() {
    let m = Mailbox::new();
    let raw = b"Subject: Original\r\nDate: 3 Jan 2027 00:00:00 +0000\r\nContent-Type: multipart/mixed; boundary=a\r\n\r\n\
        --a\r\nContent-Type: application/octet-stream; name=first.bin\r\n\r\nAttachment\r\n\
        --a\r\nContent-Type: application/octet-stream; name=second.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nAP8K\r\n\
        --a\r\nContent-Type: image/png; name=inline.png\r\nContent-Disposition: inline\r\n\r\n\x89PNG\xff\0\r\n--a--\r\n";
    let mut forward = b"Subject: Forwarded\r\nDate: 2 Jan 2027 00:00:00 +0000\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: message/rfc822\r\n\r\n".to_vec();
    forward.extend(raw);
    forward.extend(b"\r\n--b--\r\n");
    let hostile = "--seen $(echo no)\n\u{202e}";
    m.put(&format!("new/{hostile}"), raw);
    m.put("cur/forward:2,S", &forward);
    let before = snapshot(&m.directory);
    let report = m.json_fetch();
    assert_eq!(statuses(&report), ["imported", "imported"]);
    assert_eq!(snapshot(&m.directory), before);
    let folder = |i: usize| {
        m.archive()
            .join(report["messages"][i]["message"]["folder"].as_str().unwrap())
    };
    assert_eq!(fs::read(folder(0).join("message.eml")).unwrap(), raw);
    assert_eq!(fs::read(folder(1).join("message.eml")).unwrap(), forward);
    assert_eq!(
        fs::read(folder(0).join("first.bin")).unwrap(),
        b"Attachment"
    );
    assert_eq!(
        fs::read(folder(0).join("second.bin")).unwrap(),
        [0, 255, 10]
    );
    assert_eq!(fs::read_dir(folder(0)).unwrap().count(), 3); // Inline image stays in the EML.
    let list = m.listing();
    let sources = json!([list["messages"][0]["sha256"], list["messages"][1]["sha256"]]);
    assert_eq!(list["attachments"].as_array().unwrap().len(), 2);
    assert!(
        list["attachments"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["messages"] == sources)
    );

    let archive = snapshot(&m.archive());
    assert_eq!(
        statuses(&m.json_fetch()),
        ["already_imported", "already_imported"]
    );
    assert_eq!(snapshot(&m.archive()), archive);
    assert_eq!(snapshot(&m.directory), before);
    let list_args = vec![
        format!("--config={}", m.config.display()),
        "--account=-account with spaces".into(),
        "envelope".into(),
        "list".into(),
        "--mailbox=inbox".into(),
        "--page=1".into(),
        "--page-size=25".into(),
        "--json".into(),
    ];
    let read = |id: &str| {
        [
            list_args[..2].to_vec(),
            ["message", "read", "--mailbox=inbox", "--raw", "--", id]
                .map(str::to_owned)
                .to_vec(),
        ]
        .concat()
    };
    assert_eq!(
        m.calls(),
        [
            list_args.clone(),
            read(hostile),
            read("forward"),
            list_args.clone(),
            read(hostile),
            read("forward")
        ]
    );

    m.put("new/arrived", &simple("Just arrived", 5));
    let updated = snapshot(&m.directory);
    assert_eq!(
        statuses(&m.json_fetch()),
        ["imported", "already_imported", "already_imported"]
    );
    assert_eq!(m.listing()["messages"].as_array().unwrap().len(), 3);
    assert_eq!(snapshot(&m.directory), updated);
    let out = success(
        m.fetch()
            .args(["--limit=1", "--mailbox=-mailbox with spaces"])
            .output()
            .unwrap(),
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("1: \"Just arrived\": Already imported into \"mail/2027/"));
    assert!(text.contains("more messages"));
    assert!(!text.contains("private body"));
    assert_eq!(
        m.calls()[10][4..],
        [
            "--mailbox=-mailbox with spaces",
            "--page=1",
            "--page-size=1",
            "--json"
        ]
    );
}

#[test]
fn per_message_failures_and_partial_listings_still_report_the_other_imports() {
    let m = Mailbox::new();
    let good = m.put("new/good", &simple("../\u{202e}label", 1));
    m.put("new/not-mail", b"not an email");
    let mut page = json!({"envelopes": [], "nextPage":"2", "total":9, "errors":[
        {"id":null,"code":"message-unreadable","error":"SECRET listing diagnostic","sources":["SECRET detail"]}
    ], "extra":"future field"});
    for id in ["cut", "large", "not-mail", "good"] {
        page["envelopes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":id,"subject":"../\u{202e}\u{1b}danger", "size":4}));
    }
    let before = snapshot(&m.directory);
    m.list_output(&page);
    m.faults(json!({"list":"partial", "large":"large"}));
    let out = m.fetch().arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty(), "{out:?}");
    let json_text = String::from_utf8(out.stdout).unwrap();
    assert!(!json_text.contains(['\u{202e}', '\u{1b}']));
    assert!(!json_text.contains("SECRET"));
    assert!(!json_text.contains("private body"));
    let report = parse(json_text.as_bytes());
    assert_eq!(
        statuses(&report),
        ["failed", "failed", "failed", "imported"]
    );
    assert_eq!(report["listing_errors"], 1);
    assert_eq!(report["more"], true);
    for (i, code) in [
        "mail_fetch_read_failed",
        "mail_size_limit",
        "not_mail_message",
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(report["messages"][i]["position"], i + 1);
        assert_eq!(report["messages"][i]["code"], code);
    }
    let message = &report["messages"][3]["message"];
    let folder = m.archive().join(message["folder"].as_str().unwrap());
    assert!(folder.starts_with(m.archive().join("mail/2027")));
    assert_eq!(
        fs::read(folder.join("message.eml")).unwrap(),
        fs::read(good).unwrap()
    );
    assert_eq!(m.listing()["messages"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot(&m.directory), before);
}

#[test]
fn a_message_that_cannot_be_imported_does_not_hold_back_older_mail() {
    // The SHA-256 values in each pair start with the same eight digits, so their folders clash.
    for pair in [
        [("Same day", 10141), ("Same day", 40413)],
        [("INVOICE", 106852), ("Invoice", 30090)],
    ] {
        let m = Mailbox::new();
        for (subject, n) in pair {
            let raw =
                format!("Subject: {subject}\r\nDate: 3 Jan 2027 00:00:00 +0000\r\n\r\n{n}\r\n");
            m.put(&format!("new/{n}"), raw.as_bytes());
        }
        m.put("new/old", &simple("Old", 1));
        for expected in [
            ["imported", "failed", "imported"],
            ["already_imported", "failed", "already_imported"],
        ] {
            let out = m.fetch().arg("--json").output().unwrap();
            assert_eq!(out.status.code(), Some(1));
            let report = parse(&out.stdout);
            assert_eq!(statuses(&report), expected);
            assert_eq!(report["messages"][1]["code"], "mail_name_collision");
            success(m.cli("index", "refresh").output().unwrap());
        }
    }

    // Filesystems that ignore case can treat these names as equal.
    let raw = "Subject: Names\r\nDate: 2 Jan 2027 00:00:00 +0000\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n\
        --x\r\nContent-Disposition: attachment; filename*=utf-8''stra%C3%9Fe.pdf\r\n\r\none\r\n\
        --x\r\nContent-Disposition: attachment; filename*=utf-8''STRA%E1%BA%9EE.pdf\r\n\r\ntwo\r\n\
        --x\r\nContent-Disposition: attachment; filename=strasse.pdf\r\n\r\nthree\r\n--x--\r\n";
    let m = Mailbox::new();
    m.put("new/names", raw.as_bytes());
    let report = m.json_fetch();
    assert_eq!(statuses(&report), ["imported"]);
    let parts = report["messages"][0]["message"]["parts"]
        .as_array()
        .unwrap();
    assert!(parts.iter().all(|part| part["action"] == "saved"));
    let names: Vec<_> = parts
        .iter()
        .map(|part| part["path"].as_str().unwrap().rsplit_once('/').unwrap().1)
        .collect();
    assert_eq!(names, ["straße.pdf", "STRAẞE (2).pdf", "strasse (3).pdf"]);
}

#[test]
fn malformed_listings_and_bad_tools_stop_before_import() {
    let m = Mailbox::new();
    let archive = snapshot(&m.archive());
    let bad = m.root().join("not executable");
    fs::write(&bad, b"synthetic\n").unwrap();
    for path in [bad.as_path(), &m.root().join("missing")] {
        failed(
            m.fetch_with(path).arg("--json").output().unwrap(),
            "mail_fetch_list_failed",
        );
    }
    failed(
        m.fetch_with(Path::new("relative"))
            .arg("--json")
            .output()
            .unwrap(),
        "mail_fetch_invalid_request",
    );
    let out = failed(
        m.cli("mail", "fetch")
            .arg("--program")
            .arg(&m.program)
            .args(["--config=/synthetic-$HOME/config", "--account=a", "--json"])
            .output()
            .unwrap(),
        "mail_fetch_invalid_request",
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("no `$`"));
    for fault in ["fail", "large", "hang"] {
        m.faults(json!({"list":fault}));
        failed(
            m.fetch().args(["--timeout=5", "--json"]).output().unwrap(),
            "mail_fetch_list_failed",
        );
    }
    let pids = fs::read_to_string(m.root().join("pid")).unwrap();
    let (direct, helper) = pids.split_once(' ').unwrap();
    assert_eq!(
        test_kill_process(Pid::from_raw(direct.parse().unwrap()).unwrap()),
        Err(rustix::io::Errno::SRCH)
    );
    // The test can observe the helper before its new parent reaps it.
    let state = Command::new("ps")
        .args(["-o", "state=", "-p", helper])
        .output()
        .unwrap();
    if state.status.success() {
        let state = String::from_utf8_lossy(&state.stdout);
        assert!(
            state.trim_start().starts_with('Z'),
            "helper still running: {state}"
        );
    }
    m.faults(json!({}));
    let good = json!({"id":"a", "subject":null, "size":2});
    for rows in [
        json!([{}, good]),
        json!([{ "id":7, "subject":null,"size":2 }]),
        json!([good, good]),
        json!([{ "id":"bad\0id", "subject":null,"size":2 }]),
    ] {
        m.list_output(&json!({"envelopes":rows,"nextPage":null,"total":5,"errors":[]}));
        failed(
            m.fetch().arg("--json").output().unwrap(),
            "mail_fetch_invalid_listing",
        );
    }
    for bytes in [
        b"{\"envelopes\":[".as_slice(),
        b"not JSON",
        b"{\"envelopes\":[],\"errors\":[],\"total\":0}",
    ] {
        fs::write(m.root().join("list.json"), bytes).unwrap();
        failed(
            m.fetch().arg("--json").output().unwrap(),
            "mail_fetch_invalid_listing",
        );
    }
    m.list_output(&json!({"envelopes":[good,{"id":"b","subject":null,"size":null}],"nextPage":null,"total":2,"errors":[]}));
    failed(
        m.fetch().args(["--limit=1", "--json"]).output().unwrap(),
        "mail_fetch_invalid_listing",
    );
    assert!(
        m.calls()
            .iter()
            .all(|argv| argv[2..4] == ["envelope", "list"])
    );
    assert_eq!(snapshot(&m.archive()), archive);
    assert_eq!(m.listing()["messages"], json!([]));
}

fn running(cmd: &mut Command) -> Child {
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn wait_for(child: &mut Child, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert_eq!(
            child.try_wait().unwrap(),
            None,
            "fetch stopped before its boundary"
        );
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("fetch did not reach its boundary");
        }
        thread::sleep(Duration::from_micros(300));
    }
}

fn kill(mut child: Child) {
    child.kill().unwrap();
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(child.wait().unwrap().signal(), Some(9));
}

#[test]
fn retry_after_download_or_between_imports_and_after_archive_disappears() -> io::Result<()> {
    fn pair() -> Mailbox {
        let m = Mailbox::new();
        m.put("new/one", &simple("First", 2));
        m.put("new/two", &simple("Second", 1));
        m
    }
    let expected = pair();
    expected.json_fetch();
    for (paused, completed) in [("one", 0), ("two", 1)] {
        let m = pair();
        m.faults(json!({(paused):"pause"}));
        let mut child = running(&mut m.fetch());
        wait_for(&mut child, || m.root().join("reading").exists());
        // A public read succeeds while the tool is blocked, so no lock is held.
        assert_eq!(m.listing()["messages"].as_array().unwrap().len(), completed);
        kill(child);
        m.faults(json!({}));
        m.json_fetch();
        snapshot_after_recovery(&m, &expected);
    }

    let m = pair();
    m.put("new/three", &simple("Third", 1));
    m.faults(json!({"two":"pause"}));
    // Storage failure during `two` must prevent the later read of `three`.
    m.put("new/one", &simple("First", 3));
    m.put("new/two", &simple("Second", 2));
    let mut child = running(m.fetch().arg("--json"));
    wait_for(&mut child, || m.root().join("reading").exists());
    let offline = m.root().join("offline");
    fs::rename(m.archive(), &offline)?;
    fs::write(m.root().join("release"), b"")?;
    let out = child.wait_with_output()?;
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse(&out.stderr)["error"]["code"], "unverified_archive");
    let report = parse(&out.stdout);
    assert_eq!(statuses(&report), ["imported"]);
    assert_eq!(report["stopped"], "unverified_archive");
    assert!(!m.archive().exists());
    assert_eq!(m.calls().len(), 3);
    fs::rename(offline, m.archive())?;
    m.faults(json!({}));
    assert_eq!(
        statuses(&m.json_fetch()),
        ["already_imported", "imported", "imported"]
    );
    Ok(())
}

#[test]
fn retry_finishes_the_pending_message_before_a_newer_message() {
    let m = Mailbox::new();
    let mut raw = simple("Pending", 1);
    raw.extend(std::iter::repeat_n(b'x', 16 * 1024 * 1024));
    let path = m.put("new/pending", &raw);
    let mut child = running(&mut m.fetch());
    wait_for(&mut child, || {
        fs::read_dir(m.archive()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".milton-mail-")
        })
    });
    kill(child);
    let listed = m.listing();
    assert_eq!(listed["messages"][0]["state"], "pending");

    let new = simple("New", 2);
    m.put("new/new", &new);
    let out = failed(
        m.fetch().args(["--limit=1", "--json"]).output().unwrap(),
        "mail_import_in_progress",
    );
    assert!(
        String::from_utf8(out.stderr)
            .unwrap()
            .contains("same message in the listed page")
    );
    // Listing errors are reported even if the fetch stops before handling any message.
    m.faults(json!({"list":"partial"}));
    m.list_output(&json!({"envelopes":[],"nextPage":null,"total":null,
        "errors":[{"id":null,"code":null,"error":"synthetic","sources":[]}]}));
    let out = m.fetch().arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        parse(&out.stderr)["error"]["code"],
        "mail_import_in_progress"
    );
    let report = parse(&out.stdout);
    assert_eq!(report["listing_errors"], 1);
    assert_eq!(report["stopped"], "mail_import_in_progress");
    m.faults(json!({}));
    fs::remove_file(m.root().join("list.json")).unwrap();
    assert_eq!(m.listing(), listed);
    assert_eq!(fs::read(path).unwrap(), raw);
    m.clear_calls();
    assert_eq!(statuses(&m.json_fetch()), ["imported", "imported"]);
    let calls = m.calls();
    let ids: Vec<_> = calls[1..]
        .iter()
        .map(|argv| argv.last().unwrap().as_str())
        .collect();
    assert_eq!(ids, ["new", "pending", "new"]);

    let expected = Mailbox::new();
    expected.put("new/pending", &raw);
    expected.json_fetch();
    expected.put("new/new", &new);
    expected.json_fetch();
    snapshot_after_recovery(&m, &expected);
}
