use milton::{VerificationError::*, verify_storage};
use std::os::unix::fs::symlink;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[test]
fn binding_must_be_external_even_through_aliases() {
    let f = fixture();
    let decoy = f.archive.join("binding");
    fs::copy(&f.binding, &decoy).unwrap();
    let parent = f.binding.parent().unwrap();
    let alias = parent.join("alias");
    symlink(parent, &alias).unwrap();
    let link = parent.join("link");
    symlink(&f.binding, &link).unwrap();
    for path in [
        decoy.clone(),
        f.binding.join(""),
        f.binding.join("."),
        link,
        alias.join("binding"),
        parent.join("missing"),
    ] {
        assert_eq!(verify_storage(&f.workspace, &path), Err(Binding));
    }
    assert_eq!(
        verify_storage(&alias.join("work"), &f.binding),
        Err(Workspace)
    );
    fs::remove_file(decoy).unwrap();
    fs::hard_link(&f.binding, f.workspace.join("binding")).unwrap();
    assert_eq!(verify_storage(&f.workspace, &f.binding), Err(Binding));
}

#[test]
fn binding_under_workspace_case_alias_is_not_external() {
    let f = fixture();
    let parent = f.binding.parent().unwrap();
    fs::copy(&f.binding, f.workspace.join("binding")).unwrap();
    let aliased_workspace = parent.join("WORK");
    let aliased_binding = aliased_workspace.join("binding");
    match fs::metadata(&aliased_workspace) {
        Ok(_) => {
            // Prove the spelling resolves to the same workspace, and the binding is reachable.
            verify_storage(&aliased_workspace, &f.binding).unwrap();
            assert!(aliased_binding.is_file());
            assert_verification_error(&f, "WORK/binding", "invalid_binding");
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // WORK is absent, not an alias. A real binding in that sibling is external.
            assert_verification_error(&f, "WORK/binding", "invalid_binding");
            fs::create_dir(&aliased_workspace).unwrap();
            fs::copy(&f.binding, &aliased_binding).unwrap();
            let before = snapshot(f._tmp.path());
            verify_storage(&f.workspace, &aliased_binding).unwrap();
            assert!(
                snapshot(f._tmp.path()) == before,
                "verification changed fixture"
            );
        }
        Err(error) => panic!("case probe failed: {error}"),
    }
}

#[test]
fn requires_exact_independent_evidence_and_regular_files() {
    use rustix::fs::{CWD, Mode, mkfifoat};
    let f = fixture();
    let original = fs::read(&f.binding).unwrap();
    let mut future = original.clone();
    future[7] = 2;
    let mut duplicate = original.clone();
    duplicate.copy_within(24..40, 56);
    for bytes in [
        &original[..71],
        &[original.as_slice(), &[0]].concat(),
        &duplicate,
        &future,
    ] {
        fs::write(&f.binding, bytes).unwrap();
        assert_eq!(verify_storage(&f.workspace, &f.binding), Err(Binding));
    }
    let mut swapped = original.clone();
    swapped[8..].rotate_left(32);
    fs::write(&f.binding, swapped).unwrap();
    assert_eq!(verify_storage(&f.workspace, &f.binding), Err(Workspace));
    fs::write(&f.binding, original).unwrap();
    for (path, error) in [
        (f.binding.clone(), Binding),
        (f.workspace.join("milton.toml"), Configuration),
        (f.workspace.join(".milton-id"), Workspace),
        (f.archive.join(".milton-id"), Archive),
    ] {
        let saved = path.with_extension("saved");
        fs::rename(&path, &saved).unwrap();

        assert_eq!(verify_storage(&f.workspace, &f.binding).unwrap_err(), error);
        symlink(&saved, &path).unwrap();
        assert_eq!(verify_storage(&f.workspace, &f.binding).unwrap_err(), error);
        fs::remove_file(&path).unwrap();
        mkfifoat(CWD, &path, Mode::RUSR).unwrap();
        assert_eq!(verify_storage(&f.workspace, &f.binding).unwrap_err(), error);
        fs::remove_file(&path).unwrap();
        fs::rename(saved, path).unwrap();
    }
}

#[test]
fn device_numbers_from_enrollment_do_not_affect_idle_verification() {
    let f = fixture();
    let mut bytes = fs::read(&f.binding).unwrap();
    bytes[8] ^= 0xff;
    bytes[40] ^= 0xff;
    fs::write(&f.binding, bytes).unwrap();
    verify_storage(&f.workspace, &f.binding).unwrap();
    assert!(
        run_verification(&f, &["--binding", "binding"])
            .status
            .success()
    );
    let state = f.binding.with_file_name("state");
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    milton::init_index(&f.workspace, &f.binding, &state).unwrap();
    milton::index_status(&f.workspace, &f.binding, &state).unwrap();
}

#[test]
fn rejects_marker_conflicts_and_wrong_tokens_in_place() {
    let f = fixture();
    for (root, error) in [(&f.workspace, Workspace), (&f.archive, Archive)] {
        let marker = root.join(".milton-id");
        let token = fs::read(&marker).unwrap();
        let conflict = root.join(".milton-id.md");
        fs::write(&conflict, b"would pair").unwrap();
        let before = snapshot(f._tmp.path());
        assert_eq!(verify_storage(&f.workspace, &f.binding).unwrap_err(), error);
        assert_eq!(snapshot(f._tmp.path()), before);
        fs::remove_file(conflict).unwrap();
        for bad in [&token[..15], &[token.as_slice(), &[0]].concat(), &[42; 16]] {
            fs::write(&marker, bad).unwrap();
            assert_eq!(verify_storage(&f.workspace, &f.binding).unwrap_err(), error);
        }
        fs::write(marker, token).unwrap();
    }
}

#[test]
fn rejects_case_only_marker_spellings_in_both_roots() {
    let f = fixture();
    let original = snapshot(f._tmp.path());
    verify_storage(&f.workspace, &f.binding).unwrap();
    for (root, code) in [
        (&f.workspace, "unverified_workspace"),
        (&f.archive, "unverified_archive"),
    ] {
        let marker = root.join(".milton-id");
        let upper = root.join(".MILTON-ID");
        let token = fs::read(&marker).unwrap();
        fs::remove_file(&marker).unwrap();
        fs::write(&upper, &token).unwrap();
        let entries = snapshot(root);
        assert!(entries.iter().any(|(path, _)| path == &upper));
        assert!(!entries.iter().any(|(path, _)| path == &marker));
        assert_verification_error(&f, "binding", code);
        fs::remove_file(upper).unwrap();
        fs::write(marker, token).unwrap();
        verify_storage(&f.workspace, &f.binding).unwrap();
    }
    assert!(
        snapshot(f._tmp.path()) == original,
        "fixture was not restored"
    );
}

#[test]
fn rejects_missing_linked_and_substituted_directories_even_with_copied_tokens() {
    let f = fixture();
    for (root, error) in [
        (f.workspace.as_path(), Workspace),
        (f.archive.parent().unwrap(), Archive),
        (&f.archive, Archive),
    ] {
        let saved = root.with_extension("saved");
        fs::rename(root, &saved).unwrap();
        assert_eq!(verify_storage(&f.workspace, &f.binding).unwrap_err(), error);
        symlink(&saved, root).unwrap();
        assert_eq!(verify_storage(&f.workspace, &f.binding).unwrap_err(), error);
        fs::remove_file(root).unwrap();
        if root != f.archive.parent().unwrap() {
            fs::create_dir(root).unwrap();
            fs::copy(saved.join(".milton-id"), root.join(".milton-id")).unwrap();
            assert_eq!(verify_storage(&f.workspace, &f.binding).unwrap_err(), error);
            fs::remove_dir_all(root).unwrap();
        }
        fs::rename(saved, root).unwrap();
        verify_storage(&f.workspace, &f.binding).unwrap();
    }
}

#[test]
fn separate_invocations_require_external_binding_and_redact_errors() {
    let f = fixture();
    let run = |args: &[&str]| run_verification(&f, args);
    let args = ["--binding", "binding", "--json"];
    let before = snapshot(f._tmp.path());
    for _ in 0..2 {
        let output = run(&args);
        assert!(output.status.success(), "{:?}", output);
        assert_eq!(output.stdout, b"{\"verified\":true}\n");
        assert!(output.stderr.is_empty());
    }
    assert_eq!(snapshot(f._tmp.path()), before);
    assert_eq!(run(&args[..2]).stdout, b"Workspace and archive verified.\n");
    for (flags, code) in [
        (&["--json"][..], "missing_private_storage"),
        (&["--binding", "missing", "--json"], "invalid_binding"),
    ] {
        let output = run(flags);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stderr).unwrap()["error"]["code"],
            code
        );
    }
    fs::write(f.archive.join(".milton-id"), b"workspace-secret").unwrap();
    let output = run(&args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stderr).unwrap(),
        serde_json::json!({"error":{"code":"unverified_archive","message":Archive.to_string()}})
    );
    fs::write(f.archive.join(".milton-id"), b"archive-secret!!").unwrap();
    let oversized = format!("{CONFIG}#{}", "x".repeat(1024 * 1024));
    for text in [
        &oversized[..],
        "workspace-secret",
        "format_version=2\n[archive]\nroot='Privé/Archief'",
        "format_version=1\n[archive]\nroot='../work/Privé/Archief'",
    ] {
        fs::write(f.workspace.join("milton.toml"), text).unwrap();
        let before = snapshot(f._tmp.path());
        let output = run(&args);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stderr).unwrap(),
            serde_json::json!({"error":{"code":"invalid_configuration","message":"storage verification failed: invalid_configuration"}})
        );
        assert_eq!(
            run(&args[..2]).stderr,
            b"Error: storage verification failed: invalid_configuration\n"
        );
        assert_eq!(snapshot(f._tmp.path()), before);
    }
}

fn run_verification(f: &Fixture, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_milton"))
        .env("HOME", f._tmp.path().join("isolated-home"))
        .env("XDG_DATA_HOME", f._tmp.path().join("isolated-data"))
        .current_dir(f.binding.parent().unwrap())
        .args(["storage", "verify", "work"])
        .args(args)
        .output()
        .unwrap()
}

fn assert_verification_error(f: &Fixture, binding: &str, code: &str) {
    let before = snapshot(f._tmp.path());
    let output = run_verification(f, &["--binding", binding, "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let diagnostic: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let error = [Binding, Workspace, Archive]
        .into_iter()
        .find(|e| e.code() == code)
        .unwrap();
    assert!(
        diagnostic == serde_json::json!({"error":{"code":code,"message":error.to_string()}}),
        "expected only the {code} diagnostic code and message"
    );
    assert!(
        snapshot(f._tmp.path()) == before,
        "verification changed fixture"
    );
}

const CONFIG: &str = "format_version = 1\n[archive]\nroot = 'Privé/Archief'\n";
struct Fixture {
    _tmp: tempfile::TempDir,
    workspace: PathBuf,
    archive: PathBuf,
    binding: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().canonicalize().unwrap();
    let workspace = parent.join("work");
    let archive = workspace.join("Privé/Archief");
    let binding = parent.join("binding");
    fs::create_dir_all(&archive).unwrap();
    fs::write(workspace.join("milton.toml"), CONFIG).unwrap();
    fs::write(archive.join("nota.pdf"), b"synthetic").unwrap();
    let mut bytes = b"MILTON\0\x01".to_vec();
    for (root, token) in [
        (&workspace, b"workspace-secret"),
        (&archive, b"archive-secret!!"),
    ] {
        fs::write(root.join(".milton-id"), token).unwrap();
        let meta = root.metadata().unwrap();
        bytes.extend(meta.dev().to_le_bytes());
        bytes.extend(meta.ino().to_le_bytes());
        bytes.extend(token);
    }
    fs::write(&binding, bytes).unwrap();
    Fixture {
        _tmp: tmp,
        workspace,
        archive,
        binding,
    }
}

fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut entries = vec![];
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            entries.extend(snapshot(&path));
        }
        entries.push((
            path.clone(),
            if kind.is_file() {
                fs::read(path).unwrap()
            } else {
                vec![]
            },
        ));
    }
    entries.sort();
    entries
}

#[test]
fn verifies_both_roots_without_changing_inventory_or_files() {
    let f = fixture();
    let before = snapshot(f._tmp.path());
    let inventory = || serde_json::to_value(milton::inventory(&f.workspace).unwrap()).unwrap();
    let report = inventory();
    assert_eq!(
        report["documents"][0],
        serde_json::json!({"path":"Privé/Archief/.milton-id","sidecar":null})
    );
    verify_storage(&f.workspace, &f.binding).unwrap();
    assert_eq!(inventory(), report);
    assert!(
        snapshot(f._tmp.path()) == before,
        "verification changed fixture"
    );
}
