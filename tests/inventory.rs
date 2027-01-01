use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::tempdir;

fn run(workspace: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_milton"))
        .current_dir(workspace)
        .args(args)
        .output()
        .unwrap()
}

const INVENTORY_JSON: &[&str] = &["docs", "inventory", ".", "--json"];

fn inventory(workspace: &Path) -> Value {
    parse_inventory(run(workspace, INVENTORY_JSON))
}

fn parse_inventory(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_error(output: Output) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    for key in ["code", "message"] {
        assert!(!error["error"][key].as_str().unwrap().is_empty());
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Directory,
    Link(PathBuf),
    File(Vec<u8>),
}

fn snapshot(root: &Path) -> Vec<(PathBuf, Entry)> {
    fn walk(root: &Path, dir: &Path, entries: &mut Vec<(PathBuf, Entry)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap(); // Does not follow symlinks.
            let value = if kind.is_symlink() {
                Entry::Link(fs::read_link(&path).unwrap())
            } else if kind.is_dir() {
                walk(root, &path, entries);
                Entry::Directory
            } else {
                assert!(kind.is_file(), "unexpected entry type: {path:?}");
                Entry::File(fs::read(&path).unwrap())
            };
            entries.push((path.strip_prefix(root).unwrap().to_owned(), value));
        }
    }

    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    entries
}

fn assert_unchanged_after_repeated_calls(root: &Path, mut call: impl FnMut()) {
    let before = snapshot(root);
    for _ in 0..2 {
        call();
        assert_eq!(snapshot(root), before);
    }
}

#[test]
fn inventory_alone_requires_an_existing_configured_archive() {
    let dir = tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let root = workspace.as_path();
    for command in ["init", "status"] {
        let output = run(root, &[command, ".", "--json"]);
        assert_eq!(
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            json!({"format_version":1})
        );
    }
    let check = || {
        assert_unchanged_after_repeated_calls(root, || assert_error(run(root, INVENTORY_JSON)));
    };
    check();
    fs::create_dir(root.join("Archive")).unwrap();
    for path in [
        "",
        ".",
        "..",
        "../Archive",
        root.to_str().unwrap(),
        "Archive/.",
        "./Archive",
        "Archive/../Archive",
        "offline",
        "milton.toml",
    ] {
        fs::write(
            root.join("milton.toml"),
            format!("format_version = 1\n[archive]\nroot = '{path}'\n"),
        )
        .unwrap();
        check();
    }
    assert!(!root.join("offline").exists());
    fs::write(
        root.join("milton.toml"),
        "format_version = 2\n[archive]\nroot = 'Archive'\n",
    )
    .unwrap();
    check();
}

#[test]
fn repeated_inventory_lists_sorted_workspace_paths_without_writes() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let config = "format_version = 1\n[archive]\nroot = 'Privé/Archief'\n";
    fs::write(root.join("milton.toml"), config).unwrap();
    let archive = root.join("Privé/Archief");
    fs::create_dir_all(archive.join("Zorg")).unwrap();
    fs::write(archive.join("Zorg/nota.pdf"), b"first").unwrap();
    fs::write(archive.join("A.txt"), b"second").unwrap();
    for _ in 0..2 {
        assert_eq!(
            inventory(root),
            json!({
                "documents": [{"path":"Privé/Archief/A.txt", "sidecar":null}, {"path":"Privé/Archief/Zorg/nota.pdf", "sidecar":null}],
                "missing_sidecars":["Privé/Archief/A.txt", "Privé/Archief/Zorg/nota.pdf"], "orphan_sidecars":[]
            })
        );
    }
    let human = run(root, &["docs", "inventory", "."]);
    assert_eq!(
        String::from_utf8(human.stdout).unwrap(),
        "Documents: 2\nMissing sidecars: 2\n  Privé/Archief/A.txt\n  Privé/Archief/Zorg/nota.pdf\nOrphan sidecars: 0\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("milton.toml")).unwrap(),
        config
    );
    assert_eq!(fs::read(archive.join("Zorg/nota.pdf")).unwrap(), b"first");
    assert_eq!(fs::read(archive.join("A.txt")).unwrap(), b"second");
    for (path, count) in [
        ("", 2),
        ("Privé", 1),
        ("Privé/Archief", 2),
        ("Privé/Archief/Zorg", 1),
    ] {
        assert_eq!(fs::read_dir(root.join(path)).unwrap().count(), count);
    }
}

#[test]
fn workspace_argument_errors_keep_clap_diagnostics_even_with_json() {
    let dir = tempdir().unwrap();
    for args in [&["init", "--json"][..], &["status", "--bogus", "--json"]] {
        let output = run(dir.path(), args);
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(text.starts_with("error: "));
        assert!(text.contains(&format!("Usage: milton {}", args[0])));
    }
}

#[test]
fn json_inventory_requires_a_workspace_argument() {
    let dir = tempdir().unwrap();
    assert_error(run(dir.path(), &["docs", "inventory", "--json"]));
}

#[test]
fn links_are_rejected_in_the_root_and_skipped_below_it() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("Real/Archive")).unwrap();
    fs::write(root.join("Real/secret"), b"not archived").unwrap();
    symlink("Real", root.join("Link")).unwrap();
    symlink("..", root.join("Real/Archive/escape")).unwrap();
    symlink(".", root.join("Real/Archive/cycle")).unwrap();
    symlink("../secret", root.join("Real/Archive/file")).unwrap();
    symlink("absent", root.join("Real/Archive/dangling")).unwrap();
    let configure = |name| {
        fs::write(
            root.join("milton.toml"),
            format!("format_version = 1\n[archive]\nroot = '{name}'\n"),
        )
        .unwrap()
    };
    for name in ["Link", "Link/Archive"] {
        configure(name);
        assert_unchanged_after_repeated_calls(root, || assert_error(run(root, INVENTORY_JSON)));
    }
    configure("Real/Archive");
    assert_unchanged_after_repeated_calls(root, || {
        assert_eq!(inventory(root)["documents"], json!([]));
    });
}

#[test]
fn unreadable_descendant_fails_without_partial_output_when_permissions_apply() {
    use std::{io::ErrorKind, os::unix::fs::PermissionsExt};

    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("milton.toml"),
        "format_version = 1\n[archive]\nroot = 'Archive'\n",
    )
    .unwrap();
    let restricted = root.join("Archive/restricted");
    fs::create_dir_all(&restricted).unwrap();
    fs::write(root.join("Archive/original"), b"visible").unwrap();
    fs::write(restricted.join("original"), b"restricted").unwrap();
    let original_mode = fs::metadata(&restricted).unwrap().permissions();

    assert_unchanged_after_repeated_calls(root, || {
        fs::set_permissions(&restricted, fs::Permissions::from_mode(0o000)).unwrap();
        let probe = fs::read_dir(&restricted);
        let output = run(root, INVENTORY_JSON);
        let observed_mode = fs::metadata(&restricted).unwrap().permissions().mode();
        fs::set_permissions(&restricted, original_mode.clone()).unwrap();
        assert_eq!(observed_mode & 0o777, 0);
        match probe {
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::PermissionDenied);
                assert_error(output);
            }
            // Privileged runs can read mode-000 directories. Verify that result
            // rather than expecting an error the OS does not enforce.
            Ok(_) => assert_eq!(
                parse_inventory(output)["missing_sidecars"],
                json!(["Archive/original", "Archive/restricted/original"])
            ),
        }
    });
}

#[test]
#[cfg_attr(not(target_os = "linux"), ignore = "requires Linux byte filenames")]
fn non_utf8_links_are_skipped_but_regular_files_fail_without_partial_output() {
    use std::{
        ffi::OsStr,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };
    let dir = tempdir().unwrap();
    let root = dir.path();
    let config = "format_version = 1\n[archive]\nroot = 'Archive'\n";
    fs::write(root.join("milton.toml"), config).unwrap();
    let nested = root.join("Archive/sub");
    fs::create_dir_all(&nested).unwrap();
    let valid = root.join("Archive/original");
    fs::write(&valid, b"original").unwrap();
    let link = nested.join(OsStr::from_bytes(b"link-\xff"));
    symlink("../original", &link).unwrap();
    assert_unchanged_after_repeated_calls(root, || {
        assert_eq!(
            inventory(root)["missing_sidecars"],
            json!(["Archive/original"])
        );
    });
    let invalid = nested.join(OsStr::from_bytes(b"file-\xfe"));
    fs::write(&invalid, b"invalid name").unwrap();
    assert_unchanged_after_repeated_calls(root, || assert_error(run(root, INVENTORY_JSON)));
}

#[test]
fn controls_are_escaped_but_json_decodes_to_the_exact_path() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("milton.toml"),
        "format_version = 1\n[archive]\nroot = 'Archive'\n",
    )
    .unwrap();
    fs::create_dir(root.join("Archive")).unwrap();
    let path = "Archive/a\n\x1b[31m.txt";
    fs::write(root.join(path), b"content").unwrap();
    let output = run(root, INVENTORY_JSON);
    assert!(output.status.success());
    let json = String::from_utf8(output.stdout).unwrap();
    assert!(json.contains(r"Archive/a\u000a\u001b[31m.txt"));
    let report: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["documents"][0]["path"], path);
    assert_eq!(report["missing_sidecars"][0], path);
    let human = run(root, &["docs", "inventory", "."]);
    let text = String::from_utf8(human.stdout).unwrap();
    assert!(text.contains(r"Archive/a\n\u{1b}[31m.txt"));
    assert!(!text.contains('\x1b'));
}

#[test]
fn empty_archive_has_no_documents_or_sidecars() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("milton.toml"),
        "format_version = 1\n[archive]\nroot = 'Archive'\n",
    )
    .unwrap();
    fs::create_dir(root.join("Archive")).unwrap();
    assert_eq!(
        inventory(root),
        json!({"documents": [], "missing_sidecars": [], "orphan_sidecars": []})
    );
    assert_eq!(
        run(root, &["docs", "inventory", "."]).stdout,
        b"Documents: 0\nMissing sidecars: 0\nOrphan sidecars: 0\n"
    );
}
