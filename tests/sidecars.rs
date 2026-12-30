use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
use tempfile::{TempDir, tempdir};

const CONFIG: &str = "format_version = 1\n[archive]\nroot = 'Privé'\n";

fn fixture(files: &[&str]) -> TempDir {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("milton.toml"), CONFIG).unwrap();
    for name in files {
        let path = dir.path().join("Privé").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, name).unwrap();
    }
    dir
}

fn inventory(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_milton"))
        .current_dir(root)
        .args(["docs", "inventory", "."])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn inventory_is_independent_of_creation_order_and_preserves_inputs() {
    let files = [
        "Zorg/z.pdf.md",
        "Zorg/b.md",
        "Zorg/b",
        "Belasting/a.pdf.md",
        "Belasting/c.txt",
        "Belasting/A.md.md",
        "Belasting/A.md",
    ];
    let mut reversed = files;
    reversed.reverse();
    for order in [files, reversed] {
        let dir = fixture(&order);
        let root = dir.path();
        assert_eq!(
            inventory(root, &["--json"]),
            concat!(
                r#"{"documents":["#,
                r#"{"path":"Privé/Belasting/A.md","sidecar":"Privé/Belasting/A.md.md"},"#,
                r#"{"path":"Privé/Belasting/c.txt","sidecar":null},"#,
                r#"{"path":"Privé/Zorg/b","sidecar":"Privé/Zorg/b.md"}],"#,
                r#""missing_sidecars":["Privé/Belasting/c.txt"],"#,
                r#""orphan_sidecars":["Privé/Belasting/a.pdf.md","Privé/Zorg/z.pdf.md"]}"#,
                "\n",
            )
        );
        assert_eq!(
            inventory(root, &[]),
            "Documents: 3
  Privé/Belasting/A.md -> Privé/Belasting/A.md.md
  Privé/Zorg/b -> Privé/Zorg/b.md
Missing sidecars: 1
  Privé/Belasting/c.txt
Orphan sidecars: 2
  Privé/Belasting/a.pdf.md
  Privé/Zorg/z.pdf.md
"
        );
        assert_eq!(
            fs::read(root.join("milton.toml")).unwrap(),
            CONFIG.as_bytes()
        );
        for (path, count) in [
            ("", 2),
            ("Privé", 2),
            ("Privé/Belasting", 4),
            ("Privé/Zorg", 3),
        ] {
            assert_eq!(
                fs::read_dir(root.join(path)).unwrap().count(),
                count,
                "{path}"
            );
        }
        for name in files {
            assert_eq!(
                fs::read(root.join("Privé").join(name)).unwrap(),
                name.as_bytes(),
                "{name}"
            );
        }
    }
}

#[test]
fn shortest_pair_wins_before_orphan_classification() {
    let dir = fixture(&[
        "notes.md.md",
        "notes.md",
        "scan.pdf.md.md",
        "scan.pdf.md",
        "scan.pdf",
        "draft.v2.md",
        "draft.v2.md.md",
        "lost.pdf.md",
        "map.v1/plan.md",
    ]);
    let report: Value = serde_json::from_str(&inventory(dir.path(), &["--json"])).unwrap();
    assert_eq!(
        report,
        json!({
            "documents": [
                {"path":"Privé/draft.v2.md", "sidecar":"Privé/draft.v2.md.md"},
                {"path":"Privé/map.v1/plan.md", "sidecar":null},
                {"path":"Privé/notes.md", "sidecar":"Privé/notes.md.md"},
                {"path":"Privé/scan.pdf", "sidecar":"Privé/scan.pdf.md"}
            ],
            "missing_sidecars":["Privé/map.v1/plan.md"],
            "orphan_sidecars":["Privé/lost.pdf.md", "Privé/scan.pdf.md.md"]
        })
    );
}

#[test]
fn only_exact_adjacent_lowercase_sidecars_pair() {
    let dir = fixture(&[
        "Zorg/nota.v1.pdf.md",
        "Belasting/nota.v1.pdf",
        "Zorg/nota.v1.pdf",
        "brief.pdf.MD",
        "brief.pdf",
        "notities.md",
    ]);
    let report: Value = serde_json::from_str(&inventory(dir.path(), &["--json"])).unwrap();
    assert_eq!(
        report,
        json!({
            "documents": [
                {"path":"Privé/Belasting/nota.v1.pdf", "sidecar":null},
                {"path":"Privé/Zorg/nota.v1.pdf", "sidecar":"Privé/Zorg/nota.v1.pdf.md"},
                {"path":"Privé/brief.pdf", "sidecar":null},
                {"path":"Privé/brief.pdf.MD", "sidecar":null},
                {"path":"Privé/notities.md", "sidecar":null}
            ],
            "missing_sidecars":["Privé/Belasting/nota.v1.pdf", "Privé/brief.pdf", "Privé/brief.pdf.MD", "Privé/notities.md"],
            "orphan_sidecars":[]
        })
    );
}
