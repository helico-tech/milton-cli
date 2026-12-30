#[path = "index/fixture.rs"]
mod fixture;
use fixture::{Fixture, fixture, watched};
use serde_json::{Value, json};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

fn evidence(f: &Fixture) -> PathBuf {
    f.binding.with_file_name("secret.json")
}

fn run(f: &Fixture, verb: &str, args: &[&str], status: i32) -> Output {
    run_path(f, verb, args, status, &evidence(f))
}

fn command(f: &Fixture, verb: &str, path: &std::path::Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_milton"));
    cmd.arg(verb)
        .arg(&f.workspace)
        .arg("--binding")
        .arg(&f.binding);
    if verb == "doctor" {
        cmd.arg("--baseline").arg(path);
    }
    cmd.stderr(Stdio::piped());
    cmd
}

fn run_path(f: &Fixture, verb: &str, args: &[&str], status: i32, path: &std::path::Path) -> Output {
    let before = f.snapshot();
    let out = watched(
        command(f, verb, path).args(args).stdout(Stdio::piped()),
        |_| {},
    );
    assert_eq!(f.snapshot(), before);
    assert_eq!(out.status.code(), Some(status), "{out:?}");
    if matches!(status, 0 | 3) {
        assert!(out.stderr.is_empty());
    } else {
        assert!(out.stdout.is_empty());
    }
    out
}

fn capture(f: &Fixture) {
    fs::write(evidence(f), run(f, "baseline", &["--json"], 0).stdout).unwrap();
}

fn rejected(f: &Fixture, code: &str) {
    let out = run(f, "doctor", &["--json"], 1);
    let error = serde_json::from_slice::<Value>(&out.stderr).unwrap();
    assert_eq!(error["error"]["code"], code);
    for private in ["nota", "secret", "archive/", "work/"] {
        assert!(!error.to_string().contains(private));
    }
}

// Model `2>&1` with no reader left for either the report or the diagnostic.
fn closed_merged_pipe(cmd: &mut Command, status: i32) {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    cmd.stderr(writer.try_clone().unwrap()).stdout(writer);
    let out = watched(cmd, |_| {});
    assert_eq!(out.status.code(), Some(status), "{cmd:?}");
}

#[test]
fn closed_stdout_is_an_operational_failure_even_with_findings() {
    let f = fixture();
    capture(&f);
    for (verb, changed) in [("doctor", false), ("doctor", true), ("baseline", false)] {
        if changed {
            fs::write(f.workspace.join("archive/nota.pdf"), "secret").unwrap();
        }
        let before = f.snapshot();
        for json in [false, true] {
            let mut cmd = command(&f, verb, &evidence(&f));
            if json {
                cmd.arg("--json");
            }
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let out = watched(cmd.stdout(writer), |_| {});
            assert_eq!(f.snapshot(), before);
            assert_eq!(
                out.status.code(),
                Some(1),
                "{verb} {changed} {json}: {out:?}"
            );
            if json {
                assert_eq!(
                    serde_json::from_slice::<Value>(&out.stderr).unwrap(),
                    json!({
                        "error": {"code":"output_failed", "message":"Cannot write report to stdout."}
                    })
                );
            } else {
                assert_eq!(out.stderr, b"Error: Cannot write report to stdout.\n");
            }
            closed_merged_pipe(&mut cmd, 1);
            assert_eq!(f.snapshot(), before);
        }
    }
}

#[test]
fn closed_diagnostics_preserve_argument_and_verification_statuses() {
    let f = fixture();
    capture(&f);
    fs::remove_file(&f.binding).unwrap();
    let before = f.snapshot();
    for verb in ["doctor", "baseline"] {
        for json in [false, true] {
            let mut cmd = command(&f, verb, &evidence(&f));
            if json {
                cmd.arg("--json");
            }
            closed_merged_pipe(&mut cmd, 1);
            closed_merged_pipe(cmd.arg("--secret"), 2);
            assert_eq!(f.snapshot(), before);
        }
    }
}

#[test]
fn strict_v1_evidence_is_not_a_bag_of_paths() {
    let f = fixture();
    fs::write(f.workspace.join("archive/nota.pdf.md.md"), "tail").unwrap();
    capture(&f);
    let path = evidence(&f);
    let text = fs::read_to_string(&path).unwrap();
    let original: Value = serde_json::from_str(&text).unwrap();
    for (field, value) in [
        ("/format_version", json!(2)),
        ("/binding_sha256", json!("bad")),
        ("/files/0/sha256", json!("A".repeat(64))),
        ("/files/0/size_bytes", json!(-1)),
        ("/files/0/role", json!({"original":null})),
        ("/files/1/original_path", Value::Null),
        ("/files/2/role", json!("original")),
        ("/files/1/path", json!("archive/nota.pdf")),
        (
            "/files/0",
            json!([
                "archive/nota.pdf",
                "original",
                null,
                8,
                original["files"][0]["sha256"]
            ]),
        ),
    ] {
        let mut bad = original.clone();
        *bad.pointer_mut(field).unwrap() = value;
        fs::write(&path, bad.to_string()).unwrap();
        rejected(&f, "invalid_baseline");
    }
    for bad in [
        text.replace("\"format_version\":", "\"secret\":0,\"format_version\":"),
        text.replace("\"role\":", "\"role\":\"original\",\"role\":"),
        text.replace("\"original_path\":null,", ""),
        text.replace("\"role\":", "\"secret\":0,\"role\":"),
        text.replace(
            "\"format_version\":1",
            "\"format_version\":1,\"format_version\":1",
        ),
        format!("{text}secret"),
    ] {
        fs::write(&path, bad).unwrap();
        rejected(&f, "invalid_baseline");
    }
    let mut bad = original.clone();
    bad["files"].as_array_mut().unwrap().reverse();
    fs::write(&path, bad.to_string()).unwrap();
    rejected(&f, "invalid_baseline");
    // Each adjacent pair looks plausible, but only the shortest head can claim a sidecar.
    let mut bad = original;
    bad["files"][1]["role"] = json!("original");
    bad["files"][1]["original_path"] = Value::Null;
    bad["files"][2]["role"] = json!("sidecar");
    bad["files"][2]["original_path"] = json!("archive/nota.pdf.md");
    fs::write(&path, bad.to_string()).unwrap();
    rejected(&f, "invalid_baseline");
}

#[test]
fn old_locations_are_data_not_paths_to_open() {
    let f = fixture();
    capture(&f);
    let path = evidence(&f);
    let mut baseline: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    baseline["files"].as_array_mut().unwrap().truncate(1);
    for invalid in [
        "archive",
        "archive/",
        "archive//x",
        "archive/x/",
        "archive/./x",
        "archive/../secret",
        "archive/a\0b",
        "/archive/x",
        "archive2/x",
        "archive/.milton-id",
        "archive/.milton-id.md/x",
    ] {
        baseline["files"][0]["path"] = json!(invalid);
        fs::write(&path, baseline.to_string()).unwrap();
        rejected(&f, "invalid_baseline");
    }
    baseline["files"][0]["path"] = json!("archive/sub/.milton-id");
    fs::write(&path, baseline.to_string()).unwrap();
    assert_eq!(
        findings(&f)["findings"][2]["path"],
        "archive/sub/.milton-id"
    );
    let mut parent = baseline["files"][0].clone();
    parent["path"] = json!("archive/sub");
    baseline["files"].as_array_mut().unwrap().insert(0, parent);
    fs::write(&path, baseline.to_string()).unwrap();
    rejected(&f, "invalid_baseline");
    capture(&f);
    let baseline: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (field, value) in [("sha256", json!("0".repeat(64))), ("size_bytes", json!(9))] {
        let mut changed = baseline.clone();
        changed["files"][0][field] = value;
        fs::write(&path, changed.to_string()).unwrap();
        let report = findings(&f);
        assert_eq!(report["findings"][0]["path"], "archive/nota.pdf");
        assert_eq!(report["findings"][0]["bytes_changed"], true);
    }
}

#[test]
fn binding_and_configured_root_are_independent_scope_checks() {
    let f = fixture();
    capture(&f);
    f.set_archive_token(b"rotated-secret!!");
    rejected(&f, "baseline_scope_mismatch");
    capture(&f);
    fs::rename(f.workspace.join("archive"), f.workspace.join("other")).unwrap();
    fs::write(
        f.workspace.join("milton.toml"),
        "format_version=1\n[archive]\nroot='other'",
    )
    .unwrap();
    rejected(&f, "baseline_scope_mismatch");
}

#[test]
fn only_complete_observations_can_report_absence() {
    let f = fixture();
    capture(&f);
    let root = f.workspace.join("archive");
    fs::remove_file(root.join("nota.pdf")).unwrap();
    fs::remove_file(root.join("nota.pdf.md")).unwrap();
    let report = findings(&f);
    let absent = report["findings"].as_array().unwrap();
    assert_eq!(absent.len(), 2);
    assert!(absent.iter().all(|finding| finding["after"].is_null()));
    let writer = fs::File::open(&f.workspace).unwrap();
    writer.try_lock().unwrap();
    rejected(&f, "workspace_busy");
    writer.unlock().unwrap();
    std::os::unix::fs::symlink(&f.binding, root.join("secret")).unwrap();
    rejected(&f, "invalid_baseline_source");
    fs::remove_file(root.join("secret")).unwrap();
    rustix::fs::mkfifoat(rustix::fs::CWD, root.join("fifo"), rustix::fs::Mode::RUSR).unwrap();
    rejected(&f, "invalid_baseline_source");
    let offline = f.workspace.join("offline");
    fs::rename(&root, &offline).unwrap();
    rejected(&f, "unverified_archive");
    fs::create_dir(&root).unwrap();
    fs::copy(offline.join(".milton-id"), root.join(".milton-id")).unwrap();
    rejected(&f, "unverified_archive");
    fs::rename(&f.workspace, f.workspace.with_file_name("gone")).unwrap();
    rejected(&f, "unverified_workspace");
}

#[test]
fn external_regular_evidence_only_and_sanitized_errors() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    capture(&f);
    let path = evidence(&f);
    let copy = f.workspace.join("copy");
    fs::copy(&path, &copy).unwrap();
    let alias = f.binding.with_file_name("alias");
    symlink(f.binding.parent().unwrap(), &alias).unwrap();
    for invalid in [
        copy,
        alias.join("secret.json"),
        path.join("."),
        f.binding.with_file_name("private"),
    ] {
        let error = run_path(&f, "doctor", &["--json"], 1, &invalid);
        assert_eq!(
            serde_json::from_slice::<Value>(&error.stderr).unwrap()["error"]["code"],
            "invalid_baseline"
        );
    }
    let target = f.binding.with_file_name("saved");
    fs::rename(&path, &target).unwrap();
    rejected(&f, "invalid_baseline");
    symlink(&target, &path).unwrap();
    rejected(&f, "invalid_baseline");
    fs::remove_file(&path).unwrap();
    fs::hard_link(&target, &path).unwrap();
    rejected(&f, "invalid_baseline");
    fs::remove_file(&path).unwrap();
    rustix::fs::mkfifoat(rustix::fs::CWD, &path, rustix::fs::Mode::RUSR).unwrap();
    rejected(&f, "invalid_baseline");
    let error = run(&f, "doctor", &["--secret"], 2);
    assert!(!String::from_utf8(error.stderr).unwrap().contains("secret"));
    let error = run(&f, "doctor", &["--json", "--secret"], 2);
    assert_eq!(
        serde_json::from_slice::<Value>(&error.stderr).unwrap(),
        json!({
            "error": {"code":"invalid_arguments", "message":"Invalid doctor arguments. See 'milton doctor --help'."}
        })
    );
    let error = run(&f, "doctor", &[], 1);
    assert!(!String::from_utf8(error.stderr).unwrap().contains("secret"));
}

#[test]
fn byte_cap_includes_whitespace() {
    let f = fixture();
    capture(&f);
    let path = evidence(&f);
    let mut bytes = fs::read(&path).unwrap();
    bytes.resize(8 * 1024 * 1024, b' ');
    fs::write(&path, &bytes).unwrap();
    run(&f, "doctor", &["--json"], 0);
    bytes.push(b' ');
    fs::write(&path, bytes).unwrap();
    rejected(&f, "invalid_baseline");
}

fn findings(f: &Fixture) -> Value {
    let out = run(f, "doctor", &["--json"], 3);
    assert_eq!(out.stdout, run(f, "doctor", &["--json"], 3).stdout);
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn same_length_edits_and_pairing_changes_survive_a_stale_index() {
    let f = fixture();
    let root = f.workspace.join("archive");
    fs::write(root.join("nota.pdf.md.md"), "tail").unwrap();
    capture(&f);
    milton::init_index(&f.workspace, &f.binding, &f.state).unwrap();
    milton::refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    fs::write(root.join("nota.pdf"), "replaced").unwrap();
    fs::write(root.join("nota.pdf.md"), "other").unwrap();
    let original = json!({"role":"original", "original_path":null});
    let paired = json!({"role":"sidecar", "original_path":"archive/nota.pdf"});
    assert_eq!(
        findings(&f),
        json!({"findings":[
            {"path":"archive/nota.pdf","before":original,"after":original,"bytes_changed":true},
            {"path":"archive/nota.pdf.md","before":paired,"after":paired,"bytes_changed":true}
        ]})
    );
    fs::rename(root.join("nota.pdf"), root.join("z\n\x1b")).unwrap();
    assert_eq!(
        findings(&f),
        json!({"findings":[
            {"path":"archive/nota.pdf","before":original,"after":null,"bytes_changed":null},
            {"path":"archive/nota.pdf.md","before":paired,"after":original,"bytes_changed":true},
            {"path":"archive/nota.pdf.md.md","before":{"role":"orphan_sidecar","original_path":null},"after":{"role":"sidecar","original_path":"archive/nota.pdf.md"},"bytes_changed":false},
            {"path":"archive/z\n\u{1b}","before":null,"after":original,"bytes_changed":null}
        ]})
    );
    let human = String::from_utf8(run(&f, "doctor", &[], 3).stdout).unwrap();
    assert_eq!(human.lines().count(), 5);
    assert!(human.contains(r"archive/z\n\u{1b}"));
    assert!(human.contains("sidecar of archive/nota.pdf -> original"));
}

#[test]
fn identical_bytes_are_clean_without_an_index() {
    let f = fixture();
    fs::remove_dir(&f.state).unwrap();
    capture(&f);
    let original = f.workspace.join("archive/nota.pdf");
    let copy = f.workspace.join("copy");
    fs::copy(&original, &copy).unwrap();
    fs::rename(copy, original).unwrap();
    assert_eq!(
        run(&f, "doctor", &["--json"], 0).stdout,
        b"{\"findings\":[]}\n"
    );
}
