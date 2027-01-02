#[path = "index/closed_output.rs"]
mod closed_output;
#[path = "document_text/filing.rs"]
mod filing;
#[path = "index/fixture.rs"]
#[allow(dead_code)]
mod fixture;
#[path = "document_text/review.rs"]
mod review;

use fixture::{Fixture, fixture, snapshot, watched};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG: &[u8] = b"\xff\xd8\xff";
const TIFF: &[u8] = b"MM\0*\0\0\0\x08\0\0\0\0\0\x0e\0\0\0\0\0\0";
const PDF: &[u8] = b"%PDF-1.7\n";

struct Docs(Fixture);

impl Docs {
    fn new() -> Self {
        static PYTHON: OnceLock<String> = OnceLock::new();
        let python = PYTHON.get_or_init(|| {
            let out = Command::new("python3")
                .args(["-IB", "-c", "import sys; print(sys.executable)"])
                .output()
                .unwrap();
            String::from_utf8(success(out).stdout)
                .unwrap()
                .trim()
                .into()
        });
        let docs = Self(fixture());
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/document-tools.py");
        let quote = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
        fs::remove_file(docs.archive().join("nota.pdf")).unwrap();
        fs::remove_file(docs.archive().join("nota.pdf.md")).unwrap();
        fs::create_dir(docs.root().join("bin")).unwrap();
        for name in ["tesseract", "pdftotext", "pdftoppm"] {
            let path = docs.root().join("bin").join(name);
            fs::write(
                &path,
                format!(
                    "#!/bin/sh\nexec {} -IB {} {} {name} \"$@\"\n",
                    quote(python),
                    quote(source.to_str().unwrap()),
                    quote(docs.root().to_str().unwrap())
                ),
            )
            .unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        success(docs.cli("init").output().unwrap());
        docs
    }

    fn root(&self) -> &Path {
        self.0.binding.parent().unwrap()
    }

    fn archive(&self) -> PathBuf {
        self.0.workspace.join("archive")
    }

    fn doc(&self, name: &str, magic: &[u8], body: &[u8]) {
        fs::write(self.archive().join(name), [magic, body].concat()).unwrap();
    }

    fn cli(&self, action: &str) -> Command {
        self.command("index", action)
    }

    fn command(&self, group: &str, action: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_milton"));
        command
            .args([group, action])
            .arg(&self.0.workspace)
            .arg("--binding")
            .arg(&self.0.binding)
            .arg("--state")
            .arg(&self.0.state)
            .env("PATH", self.root().join("bin"))
            .env("MILTON_SYNTHETIC_SECRET", "do not inherit");
        command
    }

    fn refresh(&self) {
        assert_eq!(
            parse(&success(self.cli("refresh").arg("--json").output().unwrap()).stdout)["schema_version"],
            15
        );
    }

    fn read(&self, args: &[&str], code: i32) -> Value {
        let out = self.cli("read").arg("--json").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        parse(&out.stdout)
    }

    fn text(&self, name: &str) -> Value {
        parse(&success(self.cli("text").arg("--json").arg(name).output().unwrap()).stdout)
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.root().join("calls")).unwrap_or_default()
    }

    fn clear_calls(&self) {
        let _ = fs::remove_file(self.root().join("calls"));
    }

    fn toggle(&self, name: &str) {
        fs::write(self.root().join(name), b"").unwrap();
    }

    fn wait_for_pause(&self) {
        let start = Instant::now();
        while !self.root().join("paused").exists() {
            assert!(
                start.elapsed() < fixture::TIMEOUT,
                "tool did not reach pause"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn success(output: Output) -> Output {
    assert!(output.status.success(), "{output:?}");
    output
}

fn parse(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(bytes)))
}

#[test]
fn a_folder_returns_to_the_snapshot_with_its_occurrence_and_retained_text() {
    let d = Docs::new();
    let hidden = d.archive().join("hidden");
    fs::create_dir(&hidden).unwrap();
    d.doc("hidden/photo.png", PNG, b"jacaranda");
    d.refresh();
    d.read(&[], 0);
    let f = &d.0;
    let library_search =
        || milton::search_index_report(&f.workspace, &f.binding, &f.state, "jacaranda").unwrap();
    let initial = library_search();
    assert_eq!(initial.hits.len(), 1);
    let text = d.text("hidden/photo.png");
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o0)).unwrap();
    if fs::read_dir(&hidden).is_ok() {
        fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
        return; // A privileged runner may ignore mode bits.
    }
    let output = success(d.cli("refresh").output().unwrap());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("1 issue") && stdout.contains("archive/hidden"),
        "{stdout}"
    );
    assert!(library_search().hits.is_empty());
    fs::set_permissions(&hidden, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(library_search().hits.is_empty());
    d.refresh();
    let hits = library_search().hits;
    assert_eq!(hits[0].hit.occurrence_id, initial.hits[0].hit.occurrence_id);
    assert!(hits[0].document_text_match);
    assert_eq!(d.text("hidden/photo.png"), text);
}

#[test]
fn reads_mixed_pdf_and_photos_by_header_and_searches_after_rebuild() {
    let d = Docs::new();
    let first = "First typed page. ".repeat(15);
    let third = "Third typed page. ".repeat(15);
    let stamp = "DocuSign Envelope ID: 8A9B7C6D-1234-4ABC-9DEF-1234567890AB";
    d.doc(
        "mixed.pdf",
        PDF,
        format!("{first}\x0c{stamp}\x0c{third}\x0c").as_bytes(),
    );
    d.doc("photo.jpeg", JPEG, b"jacaranda\0");
    d.doc("scan.tiff", TIFF, b"linden\x0cpine\x0c");
    d.doc("wrong.pdf", PNG, b"elm");
    d.doc("photo.docx", PNG, b"larch");
    d.doc(
        "typed.pdf",
        PDF,
        format!("{}\x0c", "0123456789".repeat(20)).as_bytes(),
    );
    d.doc("scan.pdf", PDF, b"\x0c");
    d.doc("no-text.png", PNG, b"");
    d.doc("unsupported.heic", b"not an image", b"");
    d.doc("unsupported.docx", b"not an image", b"");
    let archive = snapshot(&d.archive());
    d.refresh();
    let report = d.read(&[], 0);
    assert_eq!(report["read"], 7);
    assert_eq!(report["without_text"], 1);
    assert_eq!(report["without_text_paths"], json!(["archive/no-text.png"]));
    assert_eq!(report["skipped"], json!({"docx":1,"heic":1}));
    let mixed = d.text("mixed.pdf");
    assert_eq!(
        mixed["text"],
        format!(
            "{}\n\n{stamp}\nrendered page 2\n\n{}",
            first.trim(),
            third.trim()
        )
    );
    assert_eq!(mixed["recognized_pages"], json!([2]));
    assert_eq!(d.text("photo.jpeg")["text"], "jacaranda");
    assert_eq!(d.text("scan.tiff")["text"], "linden\n\npine");
    assert_eq!(d.text("scan.tiff")["recognized_pages"], json!([1, 2]));
    assert_eq!(d.text("wrong.pdf")["text"], "elm");
    assert_eq!(d.text("photo.docx")["text"], "larch");
    assert_eq!(d.text("typed.pdf")["recognized_pages"], json!([]));
    assert_eq!(d.text("scan.pdf")["recognized_pages"], json!([1]));
    assert_eq!(d.text("no-text.png")["text"], "");
    assert!(
        d.calls()
            .contains("pdftoppm -q -png -gray -f 2 -l 2 -scale-to 3508 -")
    );
    let search = || {
        milton::search_index_report(&d.0.workspace, &d.0.binding, &d.0.state, "jacaranda")
            .unwrap()
            .hits
    };
    assert!(search()[0].document_text_match);
    let human = success(d.cli("search").arg("jacaranda").output().unwrap());
    assert!(String::from_utf8_lossy(&human.stdout).contains("[document text]"));
    d.clear_calls();
    d.refresh();
    rusqlite::Connection::open(d.0.state.join("index/store.sqlite3"))
        .unwrap()
        .execute("DELETE FROM document_terms", [])
        .unwrap();
    assert!(search().is_empty());
    success(d.cli("rebuild").output().unwrap());
    assert!(search()[0].document_text_match);
    let cached = d.read(&[], 0);
    assert_eq!(cached["already_read"], 7);
    assert_eq!(cached["without_text_paths"], json!(["archive/no-text.png"]));
    assert!(d.calls().is_empty());
    assert_eq!(snapshot(&d.archive()), archive);
}

#[test]
fn read_commits_before_reporting_to_closed_stdout() {
    let d = Docs::new();
    d.doc("scan.png", PNG, b"retained synthetic words");
    d.refresh();
    let sources = snapshot(&d.archive());
    let mut command = d.cli("read");
    command.arg("--json");
    let out = closed_output::run(command, false);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(parse(&out.stderr)["error"]["code"], "output_failed");
    assert_eq!(d.text("scan.png")["text"], "retained synthetic words");
    assert_eq!(d.read(&[], 0)["already_read"], 1);
    assert_eq!(snapshot(&d.archive()), sources);
}

#[test]
fn read_times_out_on_either_busy_guard_without_starting_tools() {
    let d = Docs::new();
    d.doc("scan.png", PNG, b"retained synthetic words");
    d.refresh();
    for path in [&d.0.workspace, &d.0.state] {
        let before = d.0.snapshot();
        let guard = fs::File::open(path).unwrap();
        guard.try_lock().unwrap();
        let out = d.cli("read").arg("--json").output().unwrap();
        guard.unlock().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(parse(&out.stderr)["error"]["code"], "index_busy");
        assert!(out.stdout.is_empty());
        assert!(d.calls().is_empty());
        assert_eq!(d.0.snapshot(), before);
    }
}

#[test]
fn preflights_only_needed_tools_and_language_changes_only_revisit_recognition() {
    let d = Docs::new();
    d.doc("photo.png", PNG, b"localised");
    let poppler = d.root().join("bin/pdftotext");
    let save = d.root().join("pdftotext");
    fs::rename(&poppler, &save).unwrap();
    d.refresh();
    assert_eq!(d.read(&[], 0)["read"], 1);
    assert_eq!(d.text("photo.png")["text"], "eng");
    d.doc(
        "direct.pdf",
        PDF,
        format!("{}\x0c", "Direct text without OCR. ".repeat(12)).as_bytes(),
    );
    d.refresh();
    let error = || {
        let out = d.cli("read").arg("--json").output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        let report = parse(&out.stderr);
        assert_eq!(report["error"]["code"], "document_tools_unavailable");
        let message = report["error"]["message"].as_str().unwrap();
        assert!(message.contains("brew install") && message.contains("apt install"));
    };
    d.clear_calls();
    error();
    assert!(!d.calls().contains("-enc"));
    fs::rename(&save, &poppler).unwrap();
    assert_eq!(d.read(&[], 0)["read"], 1);
    let original = d.text("direct.pdf");
    let config = d.0.workspace.join("milton.toml");
    fs::write(
        &config,
        format!(
            "{}\n[text]\nlanguages = ['nld', 'eng']\n",
            fs::read_to_string(&config).unwrap()
        ),
    )
    .unwrap();
    d.toggle("no-nld");
    d.clear_calls();
    error();
    assert_eq!(d.calls(), "tesseract --list-langs\n");
    fs::remove_file(d.root().join("no-nld")).unwrap();
    d.clear_calls();
    assert_eq!(d.read(&[], 0)["already_read"], 1);
    assert_eq!(d.text("photo.png")["text"], "nld+eng");
    assert_eq!(d.text("photo.png")["languages"], json!(["nld", "eng"]));
    assert_eq!(d.text("direct.pdf"), original);
    assert!(!d.calls().contains("pdftotext"));
}

#[test]
fn failures_do_not_leak_diagnostics_and_only_retry_on_request() {
    let d = Docs::new();
    d.doc("password.pdf", PDF, b"password");
    d.doc("broken.jpeg", JPEG, b"broken");
    d.doc("oversized-output.png", PNG, b"huge");
    let mut tiff = b"MM\0*\0\0\0\x08".to_vec();
    for i in 1_u32..=501 {
        tiff.extend_from_slice(&[0, 0]);
        let next = if i == 501 { 0 } else { 8 + 6 * i };
        tiff.extend_from_slice(&next.to_be_bytes());
    }
    d.doc("too-many.tif", &tiff, b"");
    d.doc("bad-render.pdf", PDF, b"\x0cbad-render\x0c");
    d.doc("list\x1b.jpg", b"/secret/file\n/other/file\n", b"");
    d.doc("z-good.png", PNG, b"legible\x1b[2J\xe2\x80\xae\nNext line");
    fs::File::create(d.archive().join("over-limit.tif"))
        .unwrap()
        .set_len(128 * 1024 * 1024 + 1)
        .unwrap();
    d.refresh();
    let out = d.cli("read").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    for (name, reason) in [
        ("password.pdf", "pdf_unreadable"),
        ("broken.jpeg", "recognition_failed"),
        ("oversized-output.png", "output_limit"),
        ("too-many.tif", "too_many_pages"),
        ("bad-render.pdf", "recognition_failed"),
        (r"list\u{1b}.jpg", "not_this_format"),
        ("over-limit.tif", "too_large"),
    ] {
        assert!(
            stdout
                .lines()
                .any(|line| line.contains(name) && line.contains(reason)),
            "{stdout}"
        );
    }
    assert!(stderr.contains("z-good.png"));
    assert!(!format!("{stdout}{stderr}").contains(['\x1b', '\u{202e}']));
    assert!(!format!("{stdout}{stderr}").contains("SECRET"));
    for json in [false, true] {
        let mut command = d.cli("text");
        command.arg("z-good.png");
        if json {
            command.arg("--json");
        }
        let text = String::from_utf8(success(command.output().unwrap()).stdout).unwrap();
        assert!(!text.contains(['\x1b', '\u{202e}']));
        assert!(text.contains("Next line"));
    }
    assert!(!d.root().join("unrecognised-input").exists());
    d.clear_calls();
    assert_eq!(d.read(&[], 1)["failed"].as_array().unwrap().len(), 7);
    assert!(d.calls().is_empty());
    d.toggle("fixed");
    assert_eq!(d.read(&["--retry"], 1)["read"], 2);
    assert_eq!(d.text("password.pdf")["text"], "password\nrendered page 1");
    assert!(!stderr.contains("not_this_format"));
    assert_eq!(stdout.matches("not_this_format").count(), 1);
    let search = success(
        d.cli("search")
            .args(["legible", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(parse(&search.stdout)["without_current_text"], 0);
}

#[test]
fn shares_content_and_refuses_changed_paths_until_refresh() {
    let d = Docs::new();
    d.doc("a.png", PNG, b"parcel");
    d.doc("b.png", PNG, b"parcel");
    d.refresh();
    let result = d.read(&[], 0);
    assert_eq!(result["read"], 1);
    assert_eq!(result["already_read"], 1);
    assert_eq!(
        d.calls()
            .lines()
            .filter(|line| line.starts_with("tesseract stdin"))
            .count(),
        1
    );
    d.clear_calls();
    fs::rename(d.archive().join("a.png"), d.archive().join("move.png")).unwrap();
    d.refresh();
    let tesseract = d.root().join("bin/tesseract");
    let saved = d.root().join("tesseract");
    fs::rename(&tesseract, &saved).unwrap();
    let out = d.cli("read").arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        parse(&out.stderr)["error"]["code"],
        "document_tools_unavailable"
    );
    assert!(
        !d.cli("text")
            .arg("move.png")
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::rename(&saved, &tesseract).unwrap();
    assert_eq!(d.read(&[], 0)["already_read"], 2);
    assert_eq!(d.calls(), "tesseract --list-langs\n");
    d.clear_calls();
    fs::rename(&tesseract, &saved).unwrap();
    assert_eq!(d.read(&[], 0)["already_read"], 2);
    assert!(d.calls().is_empty());
    fs::rename(&saved, &tesseract).unwrap();
    d.doc("b.png", PNG, b"changed");
    let hits = parse(&success(d.cli("search").args(["parcel", "--json"]).output().unwrap()).stdout);
    assert_eq!(hits["hits"].as_array().unwrap().len(), 1);
    assert_eq!(
        d.read(&[], 1)["failed"],
        json!([{"path":"archive/b.png", "reason":"refresh_required"}])
    );
    d.refresh();
    assert!(
        !d.cli("text")
            .arg("b.png")
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(d.read(&[], 0)["read"], 1);
    assert_eq!(d.text("b.png")["text"], "changed");
    fs::remove_file(d.archive().join("b.png")).unwrap();
    d.refresh();
    d.clear_calls();
    d.doc("back.png", PNG, b"changed");
    d.refresh();
    assert_eq!(d.read(&[], 0)["already_read"], 2);
    assert_eq!(d.calls(), "tesseract --list-langs\n");
    assert_eq!(d.text("back.png")["text"], "changed");
}

#[test]
fn search_and_refresh_work_during_recognition_and_changed_bytes_are_not_linked() {
    for (change, refresh) in [(false, true), (true, true), (true, false)] {
        let d = Docs::new();
        d.doc("first.png", PNG, b"previous commit");
        d.doc("slow.png", PNG, b"pause original");
        d.refresh();
        let out = watched(
            d.cli("read")
                .arg("--json")
                .stdout(std::process::Stdio::piped()),
            |_| {
                d.wait_for_pause();
                success(d.cli("search").arg("slow").output().unwrap());
                if change {
                    d.doc("slow.png", PNG, b"new words");
                }
                if refresh {
                    d.refresh();
                }
                d.toggle("resume");
            },
        );
        if change {
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(
                parse(&out.stdout)["failed"][0]["reason"],
                "refresh_required"
            );
            let stored: Vec<String> =
                rusqlite::Connection::open(d.0.state.join("index/store.sqlite3"))
                    .unwrap()
                    .prepare("SELECT body FROM document_content")
                    .unwrap()
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
            assert_eq!(stored, ["previous commit"]);
            d.refresh();
            assert_eq!(d.read(&[], 0)["read"], 1);
            assert_eq!(d.text("slow.png")["text"], "new words");
        } else {
            assert_eq!(parse(&success(out).stdout)["read"], 2);
            assert_eq!(d.text("slow.png")["text"], "pause original");
        }
    }
}

#[test]
fn archive_disconnection_and_kill_between_documents_leave_current_document_uncommitted() {
    for disconnect in [true, false] {
        let d = Docs::new();
        d.doc("a.png", PNG, b"first saved");
        d.doc("aa-copy.png", PNG, b"first saved");
        d.doc("b.png", PNG, b"pause second");
        d.refresh();
        let moved = d.root().join("offline");
        let out = watched(
            d.cli("read")
                .arg("--json")
                .stdout(std::process::Stdio::piped()),
            |child| {
                d.wait_for_pause();
                assert_eq!(d.text("a.png")["text"], "first saved");
                assert_eq!(d.text("aa-copy.png")["text"], "first saved");
                if disconnect {
                    fs::rename(d.archive(), &moved).unwrap();
                } else {
                    child.kill().unwrap();
                }
                d.toggle("resume");
            },
        );
        assert!(!out.status.success());
        if disconnect {
            assert_eq!(parse(&out.stdout)["stopped"], "unverified_archive");
            fs::rename(&moved, d.archive()).unwrap();
        }
        assert!(
            !d.cli("text")
                .arg("b.png")
                .output()
                .unwrap()
                .status
                .success()
        );
        success(d.cli("recover").output().unwrap());
        assert_eq!(d.text("aa-copy.png")["text"], "first saved");
        let resumed = d.read(&[], 0);
        assert_eq!(resumed["read"], 1);
        assert_eq!(resumed["already_read"], 2);
        assert_eq!(d.text("b.png")["text"], "pause second");
    }
}

#[test]
fn progress_counts_only_pending_reads_and_is_quiet_on_a_second_run() {
    let d = Docs::new();
    d.doc("a.png", PNG, b"first");
    d.refresh();
    assert_eq!(d.read(&[], 0)["read"], 1);
    d.doc("b.png", PNG, b"next");
    d.doc("c.jpeg", JPEG, b"another");
    d.doc("d.docx", b"unsupported", b"");
    d.refresh();
    let out = success(d.cli("read").output().unwrap());
    assert_eq!(
        out.stderr,
        b"reading 1 of 2: archive/b.png\nreading 2 of 2: archive/c.jpeg\n"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Skipped unsupported docx: 1"));
    d.clear_calls();
    assert!(success(d.cli("read").output().unwrap()).stderr.is_empty());
    assert!(d.calls().is_empty());
}

#[test]
fn times_out_one_pdf_without_stopping_the_others() {
    let d = Docs::new();
    d.doc("a.pdf", PDF, b"timeout\x0c");
    d.doc("z.png", PNG, b"still read");
    d.refresh();
    let started = Instant::now();
    let out = fixture::watched_for(
        Duration::from_secs(38),
        d.cli("read")
            .arg("--json")
            .stdout(std::process::Stdio::piped()),
        |_| {},
    );
    assert_eq!(out.status.code(), Some(1));
    let report = parse(&out.stdout);
    assert_eq!(
        report["failed"],
        json!([{"path":"archive/a.pdf", "reason":"timed_out"}])
    );
    assert_eq!(report["read"], 1);
    assert!(started.elapsed() < Duration::from_secs(39));
}
