use std::{fs, path::Path};

use super::*;
use rustix::process::{Pid, test_kill_process};

fn run(executable: &Path, input: &[u8]) -> Result<String, AdapterError> {
    let mut command = Command::new(executable);
    command.env_clear().current_dir("/");
    run_bounded(
        command,
        input,
        &Limits {
            input: 8 * 1024 * 1024,
            stdout: 1024 * 1024,
            stderr: Some(64 * 1024),
            time: Duration::from_secs(2),
        },
    )
}

fn invoke(executable: &Path, input: &[u8]) -> Result<String, AdapterError> {
    let result = run(executable, input);
    // The fixture records its own PID after receiving the first byte.
    let receipt = executable.with_extension("pid");
    let pid = fs::read_to_string(&receipt).unwrap().parse().unwrap();
    fs::remove_file(receipt).unwrap();
    assert_eq!(
        test_kill_process(Pid::from_raw(pid).unwrap()),
        Err(rustix::io::Errno::SRCH)
    );
    result
}

#[test]
fn bounded_pipe_exchange_enforces_limits_and_reaps_children() {
    let temp = tempfile::tempdir().unwrap();
    let executable = temp.path().join("synthetic adapter");
    assert!(
        Command::new("rustc")
            .args(["--edition=2024", "tests/fixtures/adapter.rs", "-o"])
            .arg(&executable)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(invoke(&executable, b"=\0\xff$()"), Ok("résumé\n".into()));
    assert_eq!(invoke(&executable, b"!"), Err(UnsuccessfulExit));
    assert_eq!(invoke(&executable, b"?"), Err(InvalidUtf8));
    assert_eq!(run(&temp.path().join("missing"), b""), Err(Invocation));
    assert_eq!(
        run(&executable, &vec![b'!'; 8 * 1024 * 1024 + 1]),
        Err(InputLimit)
    );
    assert!(!executable.with_extension("pid").exists());
    let mut full = vec![b'X'; 8 * 1024 * 1024];
    assert_eq!(invoke(&executable, &full), Err(InputClosed));
    full[0] = b'O';
    assert_eq!(invoke(&executable, &full), Err(StdoutLimit));
    full[0] = b'E';
    assert_eq!(invoke(&executable, &full), Err(StderrLimit));
    full[0] = b'B';
    assert_eq!(invoke(&executable, &full).unwrap(), "b".repeat(1024 * 1024));
    full[0] = b'T';
    // Stalled stdin and EOF on both outputs must each leave the deadline active.
    for input in [full.as_slice(), b"L"] {
        let start = std::time::Instant::now();
        assert_eq!(invoke(&executable, input), Err(Timeout));
        assert!((1..10).contains(&start.elapsed().as_secs()));
    }
}
