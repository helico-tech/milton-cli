#[path = "index/fixture.rs"]
mod fixture;
use fixture::{Fixture, fixture, watched};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    process::{Command, Stdio},
};

fn cli(f: &Fixture) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_milton"));
    command
        .arg("baseline")
        .arg(&f.workspace)
        .arg("--binding")
        .arg(&f.binding)
        .arg("--json");
    command
}

fn run(mut command: Command) -> std::process::Output {
    watched(
        command.stdout(Stdio::piped()).stderr(Stdio::piped()),
        |_| {},
    )
}

fn rejected(command: Command, code: &str) {
    let output = run(command);
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = serde_json::from_slice::<Value>(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], code);
    let text = error.to_string();
    assert!(
        !["secret", "nota", "archive/", "binding/"]
            .iter()
            .any(|s| text.contains(s)),
        "{text}"
    );
}

#[test]
fn verification_rejects_marker_aliases_and_root_substitution_without_writes() {
    for change in ["case", "sidecar", "missing", "clone", "token", "binding"] {
        let f = fixture();
        let root = f.workspace.join("archive");
        let marker = root.join(".milton-id");
        match change {
            "case" => fs::rename(marker, root.join(".MILTON-ID")).unwrap(),
            "sidecar" => fs::write(root.join(".milton-id.md"), b"secret").unwrap(),
            "missing" => fs::rename(&root, f.workspace.join("offline")).unwrap(),
            "clone" => {
                let other = f.workspace.join("offline");
                fs::rename(&root, &other).unwrap();
                fs::create_dir(&root).unwrap();
                fs::copy(other.join(".milton-id"), marker).unwrap();
            }
            "token" => fs::write(marker, b"rotated-secret!!").unwrap(),
            _ => fs::write(&f.binding, b"secret").unwrap(),
        }
        let before = f.snapshot();
        rejected(
            cli(&f),
            if change == "binding" {
                "invalid_binding"
            } else {
                "unverified_archive"
            },
        );
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn new_trusted_binding_changes_only_its_digest() {
    let f = fixture();
    let mut before: Value = serde_json::from_slice(&capture(&f)).unwrap();
    f.set_archive_token(b"rotated-secret!!");
    let after: Value = serde_json::from_slice(&capture(&f)).unwrap();
    assert_ne!(before["binding_sha256"], after["binding_sha256"]);
    before["binding_sha256"] = after["binding_sha256"].clone();
    assert_eq!(before, after);
}

#[test]
fn unreadable_orphan_fails_if_permissions_are_enforced() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let file = f.workspace.join("archive/secret.pdf.md");
    fs::write(&file, b"secret").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&file).is_err() {
        rejected(cli(&f), "invalid_baseline_source");
    } else {
        capture(&f);
    }
}

#[test]
fn streams_sidecars_beyond_the_index_text_limit() {
    let f = fixture();
    fs::write(f.workspace.join("archive/nota.pdf.md"), vec![0; 1048577]).unwrap();
    let report: Value = serde_json::from_slice(&capture(&f)).unwrap();
    assert_eq!(report["files"][1]["size_bytes"], 1048577);
    assert_eq!(
        report["files"][1]["sha256"],
        "2cb74edba754a81d121c9db6833704a8e7d417e5b13d1a19f4a52f007d644264"
    );
}

#[test]
fn invalid_arguments_do_not_echo_private_input() {
    let f = fixture();
    let mut command = cli(&f);
    command.arg("--secret");
    rejected(command, "invalid_arguments");
}

#[test]
fn baseline_waits_for_the_workspace_but_never_locks_index_state() {
    let f = fixture();
    let lock = fs::File::open(&f.workspace).unwrap();
    let state = fs::File::open(&f.state).unwrap();
    state.try_lock().unwrap();
    lock.try_lock_shared().unwrap();
    capture(&f);
    lock.unlock().unwrap();
    lock.try_lock().unwrap();
    let before = f.snapshot();
    rejected(cli(&f), "workspace_busy");
    let out = watched(
        cli(&f).stdout(Stdio::piped()).stderr(Stdio::piped()),
        |_| {
            std::thread::sleep(std::time::Duration::from_millis(150));
            lock.unlock().unwrap();
        },
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(before, f.snapshot());
}

#[test]
fn unsafe_entries_are_not_absences() {
    use std::os::unix::fs::symlink;
    for kind in ["symlink", "hardlink", "fifo"] {
        let f = fixture();
        let path = f.workspace.join("archive/secret");
        match kind {
            "symlink" => symlink(&f.binding, &path).unwrap(),
            "hardlink" => fs::hard_link(f.workspace.join("archive/nota.pdf"), &path).unwrap(),
            _ => rustix::fs::mkfifoat(rustix::fs::CWD, &path, rustix::fs::Mode::RUSR).unwrap(),
        }
        rejected(cli(&f), "invalid_baseline_source");
        assert_eq!(
            milton::inventory(&f.workspace).unwrap().documents.len(),
            if kind == "hardlink" { 3 } else { 2 }
        );
    }
}

fn capture(f: &Fixture) -> Vec<u8> {
    let before = f.snapshot();
    let result = run(cli(f));
    assert!(result.status.success(), "{result:?}");
    assert!(result.stderr.is_empty());
    assert_eq!(f.snapshot(), before);
    result.stdout
}

#[test]
fn deterministic_cli_ignores_search_state_but_detects_equal_length_edits() {
    let f = fixture();
    let first = capture(&f);
    milton::init_index(&f.workspace, &f.binding, &f.state).unwrap();
    milton::refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    assert_eq!(capture(&f), first);
    let parse = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).unwrap();
    let mut previous = parse(&first);
    for (i, (name, data)) in [
        ("nota.pdf", b"replaced".as_slice()),
        ("nota.pdf.md", &[0xff, 0, 1, 2, 3]),
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(f.workspace.join("archive").join(name), data).unwrap();
        let current = parse(&capture(&f));
        assert_ne!(
            previous["files"][i]["sha256"],
            current["files"][i]["sha256"]
        );
        previous["files"][i]["sha256"] = current["files"][i]["sha256"].clone();
        assert_eq!(previous, current);
    }
}

#[test]
fn raw_evidence_before_index_initialisation() {
    let f = fixture();
    let root = "Archief";
    let archive = f.workspace.join(root);
    fs::rename(f.workspace.join("archive"), &archive).unwrap();
    fs::write(
        f.workspace.join("milton.toml"),
        "format_version=1\n[archive]\nroot='Archief'",
    )
    .unwrap();
    fs::write(archive.join("nota.pdf"), [255, 0, 1]).unwrap();
    fs::create_dir(archive.join("文")).unwrap();
    fs::write(archive.join("文/.milton-id"), b"abc").unwrap();
    fs::write(archive.join("lost\n\".txt.md"), b"").unwrap();
    let before = f.snapshot();
    let report = milton::capture_baseline(&f.workspace, &f.binding).unwrap();
    assert_eq!(
        capture(&f),
        format!("{}\n", serde_json::to_string(&report).unwrap()).as_bytes()
    );
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        json!({
            "format_version":1, "archive_root":root,
            "binding_sha256":Sha256::digest(fs::read(&f.binding).unwrap()).iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().concat(),
            "files":[
                {"path":"Archief/lost\n\".txt.md","role":"orphan_sidecar","original_path":null,"size_bytes":0,"sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"},
                {"path":"Archief/nota.pdf","role":"original","original_path":null,"size_bytes":3,"sha256":"942e1e2a66a427b6551732f758bc314f22b9cdec9365a3425c9184de299392b5"},
                {"path":"Archief/nota.pdf.md","role":"sidecar","original_path":"Archief/nota.pdf","size_bytes":5,"sha256":"ab5aa97074c454a0632057e704220d9a6678fbf773a0a5806fc09b8173b07309"},
                {"path":"Archief/文/.milton-id","role":"original","original_path":null,"size_bytes":3,"sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}
            ]
        })
    );
    assert_eq!(f.snapshot(), before);
}
