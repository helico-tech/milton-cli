use super::*;
use serde_json::{Value, json};
use std::process::Output;

const CLI_ENV: &str = "MILTON_RECOVERY_CLI";
const PAUSE_ENV: &str = "MILTON_TEST_FORWARD_BASELINE";
const BASELINE_READY: &str = "BASELINE READY";
const FORWARD_BASELINE: &str = "forward-baseline.json";
const REVERSE_BASELINE: &str = "reverse-baseline.json";

fn cli_path() -> PathBuf {
    let path = PathBuf::from(std::env::var_os(CLI_ENV).expect("MILTON_RECOVERY_CLI is required"));
    assert!(
        path.is_absolute() && path.is_file(),
        "{CLI_ENV} must name an absolute executable file: {path:?}"
    );
    path
}

fn snapshot(run: &Rehearsal) -> impl Eq + std::fmt::Debug + use<> {
    let (w, _, _) = run.paths();
    let evidence = [ORIGINAL, SIDE, STAGE].map(|path| {
        let file = match File::open(w.join(path)) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => panic!("cannot inspect {path}: {e}"),
        };
        let mut nonce = [0; 32];
        let len = fgetxattr(&file, MARK, &mut nonce[..]);
        Some((identity(&file).unwrap(), len, nonce))
    });
    (fixture::snapshot(&run.0), evidence)
}

fn execute(
    cli: &Path,
    run: &Rehearsal,
    command: &[&str],
    option: Option<(&str, &Path)>,
    status: i32,
) -> Output {
    let (w, b, _) = run.paths();
    let mut cmd = Command::new(cli);
    cmd.args(command)
        .arg(&w)
        .arg("--binding")
        .arg(b)
        .arg("--json");
    if let Some((arg, path)) = option {
        cmd.arg(arg).arg(path);
    }
    let before = snapshot(run);
    let out = watched(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()), |_| {});
    assert_eq!(snapshot(run), before, "{command:?} changed evidence");
    assert_eq!(out.status.code(), Some(status), "{cmd:?}: {out:?}");
    out
}

pub(super) fn configure_writer(cmd: &mut Command, pause_for_baseline: bool) {
    cmd.env_remove(CLI_ENV).env_remove(PAUSE_ENV);
    if pause_for_baseline {
        cmd.env(PAUSE_ENV, "1");
    }
}

pub(super) fn wait_for_baseline() {
    if std::env::var_os(PAUSE_ENV).is_some() {
        println!("{BASELINE_READY}");
        std::io::stdout().flush().unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
    }
}

pub(super) fn capture_before_interrupt(
    child: &mut Child,
    parent: &Path,
    cli: &Path,
    reverse: bool,
) -> File {
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if let Some(marker) = [BASELINE_READY, "READY"]
                .into_iter()
                .find(|m| line.ends_with(m))
            {
                let _ = send.send(marker);
            }
        }
    });
    let expect = |marker| {
        assert_eq!(
            receive.recv_timeout(TIMEOUT).expect("writer not ready"),
            marker
        );
    };
    // The parent owns both children so an interrupted writer cannot orphan the CLI.
    expect(BASELINE_READY);
    let run = child_rehearsal(parent);
    // Hold the original open so its inode cannot be recycled during the rehearsal.
    let original = File::open(run.paths().0.join(ORIGINAL)).unwrap();
    let mut release_writer = || child.stdin.as_mut().unwrap().write_all(b"1").unwrap();
    capture_baseline(cli, &run, FORWARD_BASELINE, PRIOR);
    release_writer();
    if reverse {
        expect(BASELINE_READY);
        assert_original(&run, &original, "before compensation");
        capture_baseline(cli, &run, REVERSE_BASELINE, EFFECT);
        release_writer();
    }
    expect("READY");
    original
}

fn assert_original(run: &Rehearsal, original: &File, phase: &str) {
    let pinned = original.metadata().unwrap();
    let path = run.paths().0.join(ORIGINAL);
    let current = path
        .symlink_metadata()
        .expect("original must remain present");
    assert_eq!(
        (current.dev(), current.ino()),
        (pinned.dev(), pinned.ino()),
        "original file identity changed: {phase}"
    );
}

fn capture_baseline(cli: &Path, run: &Rehearsal, name: &str, side: &[u8]) {
    let out = execute(cli, run, &["baseline"], None, 0);
    assert!(out.stderr.is_empty(), "{out:?}");
    let (_, binding, _) = run.paths();
    let view: Value =
        serde_json::from_slice(&out.stdout).expect("ordinary milton must report baseline JSON");
    assert_eq!(
        view,
        json!({
            "format_version": 1,
            "binding_sha256": digest(&fs::read(binding).unwrap()),
            "archive_root": "archive",
            "files": [
                {"path": ORIGINAL, "role": "original", "original_path": null, "size_bytes": 8, "sha256": digest(b"original")},
                {"path": SIDE, "role": "sidecar", "original_path": ORIGINAL, "size_bytes": side.len(), "sha256": digest(side)},
                {"path": "archive/unrelated", "role": "original", "original_path": null, "size_bytes": 11, "sha256": digest(b"leave alone")}
            ]
        })
    );
    // Outside the workspace, but inside the disposable fixture.
    fs::write(run.0.join(name), out.stdout).unwrap();
}

fn doctor(cli: &Path, run: &Rehearsal, baseline: &str, boundary: &str) {
    let sidecar = json!({"role": "sidecar", "original_path": ORIGINAL});
    let findings = match boundary {
        "prepared" | "restored" => json!([]),
        "synced" => {
            json!([{"path": STAGE, "before": null, "after": {"role": "original", "original_path": null}, "bytes_changed": null}])
        }
        "published" | "completed" => {
            json!([{"path": SIDE, "before": sidecar, "after": sidecar, "bytes_changed": true}])
        }
        _ => panic!("unexpected boundary {boundary}"),
    };
    let status = if matches!(boundary, "prepared" | "restored") {
        0
    } else {
        3
    };
    let baseline = run.0.join(baseline);
    let run_doctor = || {
        let out = execute(
            cli,
            run,
            &["doctor"],
            Some(("--baseline", &baseline)),
            status,
        );
        assert!(out.stderr.is_empty(), "{out:?}");
        out.stdout
    };
    let first = run_doctor();
    assert_eq!(
        serde_json::from_slice::<Value>(&first).unwrap(),
        json!({"findings": findings}),
        "{boundary}"
    );
    assert_eq!(run_doctor(), first, "{boundary}");
}

fn refuses_rehearsal_schema(cli: &Path, run: &Rehearsal) {
    let (_, _, state) = run.paths();
    let before = fixture::snapshot(&state);
    for subcommand in ["status", "inspect"] {
        let out = execute(
            cli,
            run,
            &["index", subcommand],
            Some(("--state", &state)),
            1,
        );
        assert!(out.stdout.is_empty(), "{out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stderr).unwrap(),
            json!({
                "error": {
                    "code": "unsupported_index_schema",
                    "message": "This index was made by a different development version of Milton. Create a new index with `milton index init` in a separate empty state directory."
                }
            })
        );
        assert_eq!(fixture::snapshot(&state), before);
    }
}

#[test]
#[ignore = "requires the separately built ordinary milton executable"]
fn both_directions() {
    let cli = cli_path();
    for (direction, prefix, baseline) in [
        ("forward", "", FORWARD_BASELINE),
        ("reverse", "reverse-", REVERSE_BASELINE),
    ] {
        for boundary in ["prepared", "synced", "published", "completed"] {
            let parent = tempfile::tempdir().unwrap();
            let at = format!("{prefix}{boundary}");
            let done = format!("{prefix}completed");
            let (run, id, original) =
                interrupt_with(&parent.path().canonicalize().unwrap(), &at, Some(&cli));
            let original = original.expect("original pinned at forward baseline");
            assert_original(&run, &original, &at);
            run.inspect(&id, &at);
            refuses_rehearsal_schema(&cli, &run);
            doctor(&cli, &run, baseline, boundary);

            let (w, _, _) = run.paths();
            let interrupted_proof = match boundary {
                "synced" => Some(proof(&File::open(w.join(STAGE)).unwrap()).unwrap()),
                "published" | "completed" => {
                    Some(proof(&File::open(w.join(SIDE)).unwrap()).unwrap())
                }
                _ => None,
            };
            run.resume(&id).unwrap();
            assert_original(&run, &original, "after first retry");
            run.inspect(&id, &done);
            let published_proof = proof(&File::open(w.join(SIDE)).unwrap()).unwrap();
            if let Some(expected) = interrupted_proof {
                assert_eq!(published_proof, expected);
            }
            doctor(&cli, &run, baseline, "completed");
            if direction == "reverse" {
                doctor(&cli, &run, FORWARD_BASELINE, "restored");
            }

            let after = snapshot(&run);
            run.resume(&id).unwrap();
            assert_original(&run, &original, "after second retry");
            assert_eq!(snapshot(&run), after);
            run.inspect(&id, &done);
            doctor(&cli, &run, baseline, "completed");
            if direction == "reverse" {
                doctor(&cli, &run, FORWARD_BASELINE, "restored");
            }
            assert_original(&run, &original, "after final doctor report");
            println!("COMPILED CLI VERIFIED {direction} {boundary}");
        }
    }
}
