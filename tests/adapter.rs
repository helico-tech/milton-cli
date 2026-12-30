use std::{fs, path::Path, process::Command};

use milton::{AdapterError::*, run_text_adapter};
use rustix::process::{Pid, test_kill_process};

fn invoke(executable: &Path, input: &[u8]) -> Result<String, milton::AdapterError> {
    let result = run_text_adapter(executable, input);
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
fn trusted_byte_adapter() {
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
    assert_eq!(
        run_text_adapter(Path::new("relative"), b""),
        Err(AbsolutePathRequired)
    );
    assert_eq!(
        run_text_adapter(&temp.path().join("missing"), b""),
        Err(Invocation)
    );
    assert_eq!(
        run_text_adapter(&executable, &vec![b'!'; 8 * 1024 * 1024 + 1]),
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
        assert!((5..10).contains(&start.elapsed().as_secs()));
    }
}
