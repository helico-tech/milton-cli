use std::{
    fs,
    process::{Command, Output},
};

#[allow(dead_code, reason = "the shared fixture also supports writer tests")]
#[path = "index/fixture.rs"]
mod fixture;
use fixture::{Fixture, fixture};
use serde_json::{Value, json};

fn index(f: &Fixture, action: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_milton"));
    command
        .args(["index", action])
        .arg(&f.workspace)
        .arg("--binding")
        .arg(&f.binding)
        .arg("--state")
        .arg(&f.state);
    command
}

fn success(output: Output) -> String {
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    String::from_utf8(output.stdout).unwrap()
}

fn json_index(f: &Fixture, action: &str, args: &[&str]) -> Value {
    let output = index(f, action).arg("--json").args(args).output().unwrap();
    serde_json::from_str(&success(output)).unwrap()
}

fn refresh(f: &Fixture) {
    assert_eq!(json_index(f, "refresh", &[]), json!({"schema_version": 15}));
}

fn refreshed(f: &Fixture) {
    assert_eq!(json_index(f, "init", &[]), json!({"schema_version": 15}));
    refresh(f);
}

fn search(f: &Fixture, query: &str) -> Value {
    json_index(f, "search", &[query])
}

fn assert_hit(result: &Value, path: &str, path_match: bool, sidecar_match: bool) -> String {
    let id = result["hits"][0]["occurrence_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| panic!("expected a hit at {path}, got {result}"));
    assert_eq!(
        result["hits"],
        json!([{
            "occurrence_id": id,
            "path": path,
            "sidecar": format!("{path}.md"),
            "path_match": path_match,
            "sidecar_match": sidecar_match,
        }]),
    );
    id.to_owned()
}

fn assert_json_error(output: Output, code: &str, context: &str) {
    assert!(
        !output.status.success() && output.stdout.is_empty(),
        "{context}: {output:?}"
    );
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    let message = if code == "unsupported_index_schema" {
        "This index was made by an earlier development version of Milton. Create a new index with `milton index init` in a separate empty state directory.".into()
    } else {
        format!("index operation failed: {code}")
    };
    assert_eq!(
        error,
        json!({"error": {"code": code, "message": message}}),
        "{context}"
    );
}

#[test]
fn digit_search_joins_whole_tokens_in_paths_and_notes_without_changing_letter_search() {
    let f = fixture();
    let archive = f.workspace.join("archive");
    for (name, note) in [
        (
            "a-SABLE-4827.txt",
            "SÁBLE 4827 · NL12 ABCD 0123 4567 89 · 12.847,50 · 020-345 67 89",
        ),
        ("b.txt", "SABLE4827 12847,50"),
        ("c-SABLE4827.txt", "Only archived records."),
        ("d.txt", "XSABLE4827 SABLE4827X 14827"),
        ("e.txt", "Xa1 a1 a1"),
        ("f.txt", "letter Ⅲ fraction ½"),
    ] {
        fs::write(archive.join(name), "synthetic original").unwrap();
        fs::write(archive.join(format!("{name}.md")), note).unwrap();
    }
    refreshed(&f);
    let before = f.snapshot();
    let matches = |query| {
        search(&f, query)["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| {
                (
                    hit["path"].as_str().unwrap().to_owned(),
                    hit["path_match"].as_bool().unwrap(),
                    hit["sidecar_match"].as_bool().unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let a = "archive/a-SABLE-4827.txt";
    let b = "archive/b.txt";
    let c = "archive/c-SABLE4827.txt";
    for query in ["SABLE4827", "sa\u{301}ble / 4827"] {
        assert_eq!(
            matches(query),
            [
                (a.into(), true, true),
                (b.into(), false, true),
                (c.into(), true, false)
            ]
        );
    }
    for query in ["NL12ABCD0123456789", "0203456789", "847"] {
        assert_eq!(matches(query), [(a.into(), false, true)], "{query}");
    }
    for query in ["12847,50", "12.847,50"] {
        assert_eq!(
            matches(query),
            [(a.into(), false, true), (b.into(), false, true)]
        );
    }
    for query in ["4827", "SABLE"] {
        assert_eq!(matches(query), [(a.into(), true, true)], "{query}");
    }
    for query in ["1284", "827", "SABLE 482", "sa ble", "letterⅢ", "fraction½"] {
        assert!(matches(query).is_empty(), "{query}");
    }
    assert_eq!(matches("A1A1"), [("archive/e.txt".into(), false, true)]);
    assert_eq!(f.snapshot(), before);
}

#[test]
fn refresh_forgets_stale_hits_but_recovers_occurrence_ids_by_location() {
    let f = fixture();
    refreshed(&f);
    let no_hits = |pending| json!({"hits": [], "without_current_text": pending});
    let original = search(&f, "notes");
    let original_id = assert_hit(&original, "archive/nota.pdf", false, true);
    assert_eq!(
        assert_hit(&search(&f, "nota"), "archive/nota.pdf", true, false),
        original_id
    );

    let archive = f.workspace.join("archive");
    for name in ["nota.pdf", "nota.pdf.md"] {
        fs::rename(archive.join(name), f.workspace.join(name)).unwrap();
    }
    assert_eq!(search(&f, "notes"), original);
    refresh(&f);
    assert_eq!(search(&f, "notes"), no_hits(0));
    assert_eq!(search(&f, "nota"), no_hits(0));

    for (from, to) in [("nota.pdf", "moved.pdf"), ("nota.pdf.md", "moved.pdf.md")] {
        fs::rename(f.workspace.join(from), archive.join(to)).unwrap();
    }
    refresh(&f);
    let moved = search(&f, "notes");
    assert_ne!(
        assert_hit(&moved, "archive/moved.pdf", false, true),
        original_id
    );
    assert_eq!(search(&f, "nota"), no_hits(1));

    fs::write(archive.join("nota.pdf"), "different original bytes").unwrap();
    fs::write(archive.join("nota.pdf.md"), "replacement").unwrap();
    refresh(&f);
    let after_replacement = search(&f, "notes");
    assert_eq!(after_replacement["hits"], moved["hits"]);
    assert_eq!(after_replacement["without_current_text"], 2);
    assert_eq!(
        assert_hit(&search(&f, "replacement"), "archive/nota.pdf", false, true),
        original_id,
    );
}

#[test]
fn refresh_and_search_reject_invalid_refreshed_stores_without_writing() {
    for (case, sql) in [
        ("wrong ownership", None),
        ("unknown schema", Some("CREATE TABLE foreign_state (value)")),
        ("version mismatch", Some("PRAGMA user_version=1")),
    ] {
        let f = fixture();
        refreshed(&f);
        assert_hit(&search(&f, "notes"), "archive/nota.pdf", false, true);

        if let Some(sql) = sql {
            rusqlite::Connection::open(f.state.join("index/store.sqlite3"))
                .unwrap()
                .execute_batch(sql)
                .unwrap();
        } else {
            f.set_archive_token(b"rotated-secret!!");
            // Valid storage evidence no longer owns this otherwise untouched store.
            let verify = Command::new(env!("CARGO_BIN_EXE_milton"))
                .args(["storage", "verify", "--json"])
                .arg(&f.workspace)
                .arg("--binding")
                .arg(&f.binding)
                .output()
                .unwrap();
            assert_eq!(success(verify), "{\"verified\":true}\n");
        }

        let before = f.snapshot();
        for (action, args) in [("refresh", &[][..]), ("search", &["notes"][..])] {
            let output = index(&f, action).arg("--json").args(args).output().unwrap();
            let context = format!("{case}: {action}");
            let code = if case == "version mismatch" {
                "unsupported_index_schema"
            } else {
                "invalid_index_database"
            };
            assert_json_error(output, code, &context);
            assert_eq!(f.snapshot(), before, "{context} changed the fixture");
        }
    }
}

#[test]
fn human_search_redacts_invalid_arguments_and_escapes_matching_paths() {
    let f = fixture();
    let path = "archive/notes\n\t\u{1b}.pdf";
    for (from, to) in [
        ("archive/nota.pdf", path.to_owned()),
        ("archive/nota.pdf.md", format!("{path}.md")),
    ] {
        fs::rename(f.workspace.join(from), f.workspace.join(to)).unwrap();
    }
    refreshed(&f);
    let before = f.snapshot();

    let id = assert_hit(&search(&f, "notes"), path, true, true);
    let escaped = r"archive/notes\n\t\u{1b}.pdf";
    let human = success(index(&f, "search").arg("notes").output().unwrap());
    assert_eq!(
        human,
        format!(
            "Hits: 1\n  {id} {escaped} [path] [sidecar: {escaped}.md]\nDocuments without current text: 1. Run `milton index read`.\n"
        )
    );

    let malformed = index(&f, "search")
        .args(["notes", "private-query-canary"])
        .output()
        .unwrap();
    assert!(!malformed.status.success() && malformed.stdout.is_empty());
    assert_eq!(
        malformed.stderr,
        b"Invalid index arguments. See 'milton index --help'.\n"
    );
    assert_eq!(f.snapshot(), before);
}

#[test]
fn search_accepts_4096_utf8_bytes_and_rejects_4097() {
    let f = fixture();
    let exact = "é".repeat(2045) + " notes";
    let over = exact.clone() + "x";
    assert_eq!((exact.len(), over.len()), (4096, 4097));
    fs::write(f.workspace.join("archive/nota.pdf.md"), &exact).unwrap();
    refreshed(&f);
    let before = f.snapshot();
    assert_hit(&search(&f, &exact), "archive/nota.pdf", false, true);

    let output = index(&f, "search")
        .args(["--json", &over])
        .output()
        .unwrap();
    assert_json_error(output, "invalid_query", "4097-byte query");
    assert_eq!(f.snapshot(), before);
}
