use serde_json::Value;
use std::{
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Archive {
    temp: tempfile::TempDir,
    home: PathBuf,
    workspace: PathBuf,
    archive: PathBuf,
}

impl Archive {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("home");
        let workspace = root.join("workspace");
        let archive = workspace.join("archive");
        fs::create_dir(&home).unwrap();
        fs::create_dir_all(&archive).unwrap();
        fs::write(archive.join("sample.txt"), b"original").unwrap();
        fs::write(archive.join("sample.txt.md"), b"notes").unwrap();
        Self {
            temp,
            home,
            workspace,
            archive,
        }
    }

    fn command(&self, group: &str, action: &str, path: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_milton"));
        command
            .env("HOME", &self.home)
            .env("XDG_DATA_HOME", self.home.join("data"))
            .args([group, action])
            .arg(path)
            .arg("--json");
        command
    }

    fn setup(&self, apply: bool) -> Command {
        let mut command = self.command("storage", "setup", &self.archive);
        if apply {
            command.arg("--apply");
        }
        command
    }

    fn private(&self, report: &Value) -> PathBuf {
        let binding = Path::new(report["binding"].as_str().unwrap());
        assert!(binding.starts_with(&self.home));
        binding.parent().unwrap().into()
    }
}

fn report(command: &mut Command) -> Value {
    let output = command.output().unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{command:?}: {output:?}"
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn rejected(command: &mut Command, code: &str) -> Output {
    let output = command.output().unwrap();
    assert!(!output.status.success(), "{command:?}: {output:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stderr).unwrap()["error"]["code"],
        code
    );
    output
}

#[test]
fn looking_and_applying_report_paths_without_touching_originals() {
    let f = Archive::new();
    let a = &f.archive;
    fs::write(a.join("scan.PDF"), b"not opened by setup").unwrap();
    fs::hard_link(a.join("sample.txt"), a.join("linked.txt")).unwrap();
    fs::hard_link(a.join("sample.txt.md"), a.join("linked.txt.md")).unwrap();
    fs::write(a.join(".DS_Store"), b"keep").unwrap();
    symlink("never-follow", a.join("link")).unwrap();
    fs::create_dir(a.join("no-access")).unwrap();
    fs::set_permissions(a.join("no-access"), fs::Permissions::from_mode(0o0)).unwrap();
    let invalid = a.join(std::ffi::OsStr::from_bytes(b"nonutf-\xff"));
    let non_utf8 = fs::write(&invalid, b"keep").is_ok();
    let names = || {
        let mut names: Vec<_> = fs::read_dir(a)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let original = fs::metadata(a.join("sample.txt")).unwrap();
    let before = names();
    let look = report(&mut f.setup(false));
    assert!(!a.join(".milton-id").exists());
    assert_eq!(f.workspace.read_dir().unwrap().count(), 1);
    assert_eq!(f.home.read_dir().unwrap().count(), 0);
    assert_eq!(look["document_types"]["pdf"], 1);
    assert_eq!(look["other_files"], 2);
    let listed = look.to_string();
    for name in ["no-access", "linked.txt.md", "link"] {
        assert!(listed.contains(name), "missing {name}: {look}");
    }
    if non_utf8 {
        assert!(listed.contains("nonutf-"));
    }
    let applied = report(&mut f.setup(true));
    assert!(applied["applied"].as_bool().unwrap());
    let refresh = report(&mut f.command("index", "refresh", &f.workspace));
    assert_eq!(look["issues"], applied["issues"]);
    assert_eq!(applied["issues"], refresh["issues"]);
    assert!(
        refresh["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["path"] == "archive/link")
    );
    assert!(
        applied["next"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd.as_str().unwrap().contains("index refresh"))
    );
    assert_eq!(
        f.private(&applied).metadata().unwrap().mode() & 0o777,
        0o700
    );
    assert_eq!(
        names()
            .into_iter()
            .filter(|n| n != ".milton-id")
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(fs::read(a.join("sample.txt")).unwrap(), b"original");
    assert_eq!(fs::read(a.join("sample.txt.md")).unwrap(), b"notes");
    assert_eq!(
        original.ino(),
        fs::metadata(a.join("sample.txt")).unwrap().ino()
    );
    assert_eq!(
        original.modified().unwrap(),
        fs::metadata(a.join("sample.txt"))
            .unwrap()
            .modified()
            .unwrap()
    );
    assert_eq!(
        fs::read_link(a.join("link")).unwrap(),
        Path::new("never-follow")
    );
    fs::set_permissions(a.join("no-access"), fs::Permissions::from_mode(0o700)).unwrap();
    report(&mut f.command("index", "status", &f.workspace));
}

#[test]
fn easy_commands_find_private_state_after_a_workspace_move() {
    let f = Archive::new();
    let applied = report(&mut f.setup(true));
    assert!(applied["issues"].as_array().unwrap().is_empty());
    let workspace = f.workspace.with_file_name("moved");
    fs::rename(&f.workspace, &workspace).unwrap();
    report(&mut f.command("storage", "verify", &workspace));
    report(&mut f.command("index", "refresh", &workspace));
    for group in ["filing", "mail", "work", "reply"] {
        report(&mut f.command(group, "list", &workspace));
    }
    let mut baseline = Command::new(env!("CARGO_BIN_EXE_milton"));
    baseline
        .env("HOME", &f.home)
        .env("XDG_DATA_HOME", f.home.join("data"))
        .arg("baseline")
        .arg(&workspace)
        .arg("--json");
    let manifest = f.temp.path().join("baseline.json");
    fs::write(&manifest, report(&mut baseline).to_string()).unwrap();
    let mut doctor = Command::new(env!("CARGO_BIN_EXE_milton"));
    doctor
        .env("HOME", &f.home)
        .env("XDG_DATA_HOME", f.home.join("data"))
        .arg("doctor")
        .arg(&workspace)
        .arg("--baseline")
        .arg(manifest.canonicalize().unwrap())
        .arg("--json");
    assert_eq!(report(&mut doctor)["findings"].as_array().unwrap().len(), 0);
    rejected(
        f.command("index", "status", &workspace)
            .arg("--binding")
            .arg(workspace.join("missing")),
        "invalid_binding",
    );
    rejected(
        f.command("index", "status", &workspace)
            .arg("--state")
            .arg(workspace.join("missing")),
        "invalid_index_state",
    );
    fs::rename(f.private(&applied), f.home.join("saved")).unwrap();
    rejected(
        &mut f.command("index", "status", &workspace),
        "missing_private_storage",
    );
    report(
        f.command("index", "status", &workspace)
            .arg("--binding")
            .arg(f.home.join("saved/binding"))
            .arg("--state")
            .arg(f.home.join("saved/state")),
    );
    assert!(!f.private(&applied).exists());
}

#[test]
fn setup_retries_each_published_boundary_without_adopting_temporary_state() {
    for step in 0..=3 {
        let f = Archive::new();
        let config = f.workspace.join("milton.toml");
        let marker = f.workspace.join(".milton-id");
        let original_marker = b"random-fixture!!";
        let mut abandoned = None;
        if step >= 1 {
            fs::write(&config, b"format_version=1\n[archive]\nroot='archive'\n").unwrap();
        }
        if step >= 2 {
            fs::write(&marker, original_marker).unwrap();
        }
        if step == 3 {
            let result = report(&mut f.setup(true));
            let private = f.private(&result);
            let temp = private.with_file_name(".setup-abandoned");
            fs::rename(private, &temp).unwrap();
            fs::remove_file(f.archive.join(".milton-id")).unwrap();
            abandoned = Some((temp.clone(), fs::read(temp.join("binding")).unwrap()));
        }
        let result = report(&mut f.setup(true));
        if step >= 2 {
            assert_eq!(fs::read(&marker).unwrap(), original_marker);
        }
        if let Some((temp, bytes)) = abandoned {
            assert_eq!(fs::read(temp.join("binding")).unwrap(), bytes);
            assert_ne!(fs::read(f.private(&result).join("binding")).unwrap(), bytes);
        }
        assert!(
            report(&mut f.setup(true))["already_set_up"]
                .as_bool()
                .unwrap()
        );
        report(&mut f.command("index", "status", &f.workspace));
    }
}

#[test]
fn missing_archive_marker_restores_only_that_marker_in_an_existing_store() {
    let f = Archive::new();
    let applied = report(&mut f.setup(true));
    report(&mut f.command("index", "refresh", &f.workspace));
    let marker = f.archive.join(".milton-id");
    let token = fs::read(&marker).unwrap();
    let private = f.private(&applied);
    let store = private.join("state/index/store.sqlite3");
    let bytes = fs::read(&store).unwrap();
    fs::remove_file(&marker).unwrap();
    let look = report(&mut f.setup(false));
    assert_eq!(look["restores_archive_marker"], true);
    assert_eq!(look["additions"], serde_json::json!([marker]));
    assert!(!marker.exists());
    fs::write(&store, &bytes[..64]).unwrap();
    rejected(&mut f.setup(true), "storage_setup_failed");
    assert!(!marker.exists());
    assert_eq!(fs::read(&store).unwrap(), bytes[..64]);
    fs::write(&store, &bytes).unwrap();
    assert_eq!(report(&mut f.setup(true))["restores_archive_marker"], true);
    assert_eq!(fs::read(&marker).unwrap(), token);
    assert_eq!(fs::read(&store).unwrap(), bytes);
    fs::remove_dir_all(&private).unwrap();
    rejected(&mut f.setup(true), "storage_setup_failed");
    assert!(!private.exists());
}

#[test]
fn setup_rejects_conflicts_without_overwriting_existing_configuration() {
    let f = Archive::new();
    let config = f.workspace.join("milton.toml");
    fs::write(&config, b"format_version=1\n[archive]\nroot='other'\n").unwrap();
    rejected(&mut f.setup(true), "storage_setup_failed");
    assert!(!f.workspace.join(".milton-id").exists());
    fs::write(
        &config,
        b"# keep exactly\nformat_version=1\n[archive]\nroot='archive'\n",
    )
    .unwrap();
    fs::write(f.archive.join(".milton-id"), b"existing marker!").unwrap();
    rejected(&mut f.setup(true), "storage_setup_failed");
    fs::remove_file(f.archive.join(".milton-id")).unwrap();
    let before = fs::read(&config).unwrap();
    report(&mut f.setup(true));
    assert_eq!(fs::read(config).unwrap(), before);
}

#[test]
fn refuses_to_verify_or_set_up_a_substituted_archive() {
    let f = Archive::new();
    let applied = report(&mut f.setup(true));
    let saved = f.archive.with_file_name("saved");
    fs::rename(&f.archive, &saved).unwrap();
    rejected(
        &mut f.command("storage", "verify", &f.workspace),
        "unverified_archive",
    );
    fs::create_dir(&f.archive).unwrap();
    rejected(
        &mut f.command("storage", "verify", &f.workspace),
        "unverified_archive",
    );
    for token in [
        b"another archive!".to_vec(),
        fs::read(saved.join(".milton-id")).unwrap(),
    ] {
        let marker = f.archive.join(".milton-id");
        fs::write(&marker, &token).unwrap();
        let output = rejected(
            &mut f.command("storage", "verify", &f.workspace),
            "unverified_archive",
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("restored backups"));
        rejected(&mut f.setup(true), "storage_setup_failed");
        assert_eq!(fs::read(&marker).unwrap(), token);
    }
    fs::remove_dir_all(&f.archive).unwrap();
    fs::rename(saved, &f.archive).unwrap();
    milton::verify_storage(
        &f.workspace,
        Path::new(applied["binding"].as_str().unwrap()),
    )
    .unwrap();
}

#[test]
fn public_setup_on_a_home_or_link_writes_nothing() {
    const FIXTURE: &str = "MILTON_SETUP_LIBRARY_FIXTURE";
    if let Some(path) = std::env::var_os(FIXTURE) {
        let root = Path::new(&path);
        assert!(milton::setup_storage(&root.join("workspace/archive"), false).is_ok());
        assert!(milton::setup_storage(&root.join("workspace/link"), true).is_err());
        assert!(milton::setup_storage(&root.join("home/archive"), true).is_err());
        println!("CHECKED library setup");
        return;
    }
    let f = Archive::new();
    fs::create_dir(f.home.join("archive")).unwrap();
    symlink(&f.archive, f.workspace.join("link")).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "public_setup_on_a_home_or_link_writes_nothing",
            "--nocapture",
        ])
        .env(FIXTURE, f.temp.path().canonicalize().unwrap())
        .env("HOME", &f.home)
        .env("XDG_DATA_HOME", f.home.join("data"))
        .output()
        .unwrap();
    assert!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains("CHECKED library setup"),
        "{output:?}"
    );
    assert_eq!(f.home.read_dir().unwrap().count(), 1);
    assert_eq!(f.workspace.read_dir().unwrap().count(), 2);
}
