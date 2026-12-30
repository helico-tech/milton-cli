use milton::Workspace;
use std::{fs, process::Command};
use tempfile::tempdir;

#[test]
fn cli_initializes_and_reports_the_same_workspace() {
    let dir = tempdir().unwrap();
    for command in ["init", "status"] {
        let output = Command::new(env!("CARGO_BIN_EXE_milton"))
            .args([command, ".", "--json"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(json["format_version"], 1);
    }
}

#[test]
fn refuses_unknown_formats_and_never_overwrites_config() {
    let dir = tempdir().unwrap();
    let config = dir.path().join("milton.toml");
    let original = "format_version = 999\n";
    fs::write(&config, original).unwrap();
    assert!(Workspace::open(dir.path()).is_err());
    assert!(Workspace::init(dir.path()).is_err());
    assert_eq!(fs::read_to_string(config).unwrap(), original);
}

#[test]
fn missing_storage_is_not_created() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("offline");
    assert!(Workspace::open(&missing).is_err());
    assert!(Workspace::init(&missing).is_err());
    assert!(!missing.exists());
}
