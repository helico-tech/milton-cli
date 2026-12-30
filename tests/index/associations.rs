use super::{Fixture, error, fixture, snapshot, watched};
use serde_json::{Value, json};
use std::{fs, process::Stdio};

impl Fixture {
    fn checked(&self, action: &str, args: &[&str]) -> Value {
        let inputs = || (snapshot(&self.workspace), snapshot(&self.binding));
        let before = inputs();
        let result = self.success(action, args);
        assert_eq!(inputs(), before);
        result
    }

    fn reject(&self, action: &str, args: &[&str], code: &str) {
        let before = self.snapshot();
        let mut command = self.cli(action);
        command
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        error(watched(&mut command, |_| {}), code);
        assert_eq!(self.snapshot(), before);
    }

    fn watched_success(&self, action: &str, args: &[&str]) -> Value {
        let output = watched(
            self.cli(action)
                .args(args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
            |_| {},
        );
        assert!(
            output.status.success() && output.stderr.is_empty(),
            "{output:?}"
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn inspect(&self) -> Value {
        let before = self.snapshot();
        let report = self.watched_success("inspect", &[]);
        assert_eq!(self.snapshot(), before);
        report
    }

    fn closed_report(&self, action: &str, args: &[&str], merged: bool) {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut cmd = self.cli(action);
        cmd.args(args).stderr(if merged {
            writer.try_clone().unwrap().into()
        } else {
            Stdio::piped()
        });
        let out = watched(cmd.stdout(writer), |_| {});
        assert_eq!(
            out.status.code(),
            Some(1),
            "{action} merged={merged}: {out:?}"
        );
        if !merged {
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stderr).unwrap(),
                json!({"error":{"code":"output_failed","message":"Cannot write report to stdout."}})
            );
        }
    }
}

fn refreshed() -> Fixture {
    let f = fixture();
    f.watched_success("init", &[]);
    f.watched_success("refresh", &[]);
    f
}

#[test]
fn closed_inspect_report_preserves_the_store() {
    let f = refreshed();
    let before = f.snapshot();
    for merged in [false, true] {
        f.closed_report("inspect", &[], merged);
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn closed_assertion_report_commits_once_even_after_replay() {
    for merged in [false, true] {
        let f = refreshed();
        let initial = f.inspect();
        let args = assertion_args(
            id(&initial["generation"]),
            &[id(&initial["occurrences"][0]["occurrence_id"])],
        );
        f.closed_report("assert-document", &args, merged);

        let saved = f.inspect();
        assert_eq!(saved["assertions"].as_array().unwrap().len(), 1);
        let replay = f.watched_success("assert-document", &args);
        assert_eq!(replay, saved["assertions"][0]);
        assert_eq!(f.inspect(), saved);
    }
}

fn published() -> Fixture {
    let f = fixture();
    let archive = f.workspace.join("archive");
    for sub in ["a", "b", "c", "d"] {
        let dir = archive.join(sub);
        fs::create_dir(&dir).unwrap();
        let name = if sub == "c" { "scan.png" } else { "nota.pdf" };
        fs::write(dir.join(name), if sub == "c" { "scan" } else { "original" }).unwrap();
        fs::write(dir.join(format!("{name}.md")), "notes").unwrap();
    }
    fs::remove_file(archive.join("nota.pdf")).unwrap();
    fs::remove_file(archive.join("nota.pdf.md")).unwrap();
    f.checked("init", &[]);
    f.checked("refresh", &[]);
    f
}

fn id(value: &Value) -> &str {
    let id = value.as_str().unwrap();
    assert_eq!(id.len(), 32);
    id
}

fn assertion_args<'a>(generation: &'a str, groups: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["--generation", generation];
    for group in groups {
        args.extend(["--representation", group]);
    }
    args
}

#[test]
fn explicit_forms_retain_exact_evidence_without_grouping_equal_copies() {
    let f = published();
    let mut expected = f.inspect();
    let hits = f.checked("search", &["notes"]);
    let generation = id(&expected["generation"]).to_owned();
    let mut locations = Vec::new();
    for (i, name) in ["a/nota.pdf", "b/nota.pdf", "c/scan.png", "d/nota.pdf"]
        .iter()
        .enumerate()
    {
        let path = format!("archive/{name}");
        locations.push(json!({"occurrence_id":id(&hits["hits"][i]["occurrence_id"]), "path":path, "sidecar":format!("{path}.md"), "file_id":null}));
    }
    assert_eq!(
        expected,
        json!({"generation":generation,"occurrences":locations,"assertions":[]})
    );
    let ids = locations
        .iter()
        .map(|l| id(&l["occurrence_id"]))
        .collect::<Vec<_>>();
    let ab = format!("{},{}", ids[0], ids[1]);
    // Presence and pairing come from the publication, not a live check.
    fs::remove_file(f.workspace.join("archive/c/scan.png")).unwrap();
    fs::write(f.workspace.join("archive/b/nota.pdf.md"), [0xff]).unwrap();
    let doc = f.checked(
        "assert-document",
        &assertion_args(&generation, &[&ab, ids[2]]),
    );
    let mut distinct = std::collections::HashSet::from([generation.as_str()]);
    distinct.extend(ids.iter().copied());
    distinct.insert(id(&doc["document_id"]));
    let mut forms = Vec::new();
    for (i, members) in [(0, 0..2), (1, 2..3)] {
        let form = &doc["representations"][i];
        distinct.insert(id(&form["representation_id"]));
        let mut files = Vec::new();
        for (j, k) in members.enumerate() {
            let file = id(&form["files"][j]["file_id"]);
            distinct.insert(file);
            expected["occurrences"][k]["file_id"] = json!(file);
            files.push(expected["occurrences"][k].clone());
        }
        forms.push(json!({"representation_id":form["representation_id"],"files":files}));
    }
    assert_eq!(distinct.len(), 11);
    assert_eq!(
        doc,
        json!({"document_id":doc["document_id"],"origin":"caller_assertion","generation":generation,"representations":forms})
    );
    expected["assertions"] = json!([doc]);
    assert_eq!(f.inspect(), expected);
    let before = f.snapshot();
    let ba = format!("{},{}", ids[1], ids[0]);
    assert_eq!(
        f.checked(
            "assert-document",
            &assertion_args(&generation, &[ids[2], &ba])
        ),
        doc
    );
    assert_eq!(f.snapshot(), before);
    assert_eq!(f.inspect(), expected);
    assert_eq!(f.checked("search", &["notes"]), hits);
}

#[test]
fn rejection_is_atomic_and_disjoint_assertions_remain_independent() {
    let f = published();
    let other = published();
    let foreign = other.inspect();
    let initial = f.inspect();
    let generation = id(&initial["generation"]);
    let location = |i: usize| id(&initial["occurrences"][i]["occurrence_id"]);
    let (a, b, c, d) = (location(0), location(1), location(2), location(3));
    let ab = format!("{a},{b}");
    let args = assertion_args(generation, &[&ab, c]);
    let first = f.checked("assert-document", &args);
    let saved = f.inspect();
    let reject = |groups: &[&str], code| {
        f.reject("assert-document", &assertion_args(generation, groups), code)
    };
    reject(&[], "invalid_assertion");
    for malformed in [
        "",
        "workspace-secret",
        &format!("{d},"),
        &format!("{d},{d}"),
        &"A".repeat(32),
    ] {
        reject(&[malformed], "invalid_assertion");
    }
    reject(&[&ab, b], "invalid_assertion");
    f.reject(
        "assert-document",
        &assertion_args("bad", &[d]),
        "invalid_assertion",
    );
    let foreign_id = id(&foreign["occurrences"][0]["occurrence_id"]);
    for missing in [foreign_id, &"0".repeat(32)] {
        reject(&[d, missing], "occurrence_not_present");
        reject(&[a, missing], "occurrence_not_present");
    }
    for groups in [vec![a], vec![a, b, c], vec![d, a], vec![&ab, c, d]] {
        reject(&groups, "assertion_conflict");
    }
    for dir in [&f.workspace, &f.state] {
        let lock = fs::File::open(dir).unwrap();
        lock.try_lock_shared().unwrap();
        reject(&[d], "index_busy");
        reject(&[a, a], "invalid_assertion");
        assert_eq!(f.inspect(), saved);
        lock.unlock().unwrap();
        lock.try_lock().unwrap();
        f.reject("inspect", &[], "index_busy");
        reject(&[d], "index_busy");
        lock.unlock().unwrap();
    }
    let marker = f.workspace.join("archive/.milton-id");
    fs::write(&marker, "wrong").unwrap();
    reject(&[d], "unverified_archive");
    f.reject("inspect", &[], "unverified_archive");
    fs::write(marker, "archive-secret!!").unwrap();
    assert_eq!(f.inspect(), saved);
    let second = f.checked("assert-document", &assertion_args(generation, &[d]));
    assert_ne!(second["document_id"], first["document_id"]);
    assert_eq!(f.inspect()["assertions"], json!([first, second]));
    reject(&[&ab, c, d], "assertion_conflict");
    assert_eq!(f.checked("assert-document", &args), first);
    assert_eq!(f.inspect()["assertions"], json!([first, second]));
}

#[test]
fn observations_never_follow_locations_into_a_later_generation() {
    let f = published();
    let initial = f.inspect();
    let a = id(&initial["occurrences"][0]["occurrence_id"]);
    let b = id(&initial["occurrences"][1]["occurrence_id"]);
    let c = id(&initial["occurrences"][2]["occurrence_id"]);
    let ab = format!("{a},{b}");
    let args = assertion_args(id(&initial["generation"]), &[&ab, c]);
    let first = f.checked("assert-document", &args);
    let mut expected = initial.clone();
    expected["assertions"] = json!([first]);
    let archive = f.workspace.join("archive");
    let path = archive.join("a/nota.pdf");
    let sidecar = archive.join("a/nota.pdf.md");
    let mut generations = std::collections::HashSet::from([initial["generation"].clone()]);
    for step in ["unchanged", "replaced", "absent", "returned"] {
        match step {
            "replaced" => fs::write(&path, "replacement").unwrap(),
            "absent" => fs::remove_file(&path).unwrap(),
            "returned" => {
                fs::remove_file(&sidecar).unwrap();
                fs::write(&path, "another copy").unwrap();
            }
            _ => (),
        }
        f.checked("refresh", &[]);
        let report = f.inspect();
        assert!(generations.insert(report["generation"].clone()));
        expected["generation"] = report["generation"].clone();
        if step == "absent" {
            expected["occurrences"].as_array_mut().unwrap().remove(0);
            f.reject(
                "assert-document",
                &assertion_args(id(&report["generation"]), &[b, a]),
                "occurrence_not_present",
            );
        } else if step == "returned" {
            expected["occurrences"] = initial["occurrences"].clone();
            expected["occurrences"][0]["sidecar"] = Value::Null;
        }
        assert_eq!(report, expected);
        f.reject("assert-document", &args, "stale_generation");
    }
    let generation = id(&expected["generation"]);
    let next = f.checked("assert-document", &assertion_args(generation, &[a]));
    let file = &next["representations"][0]["files"][0];
    assert_ne!(next["document_id"], first["document_id"]);
    assert_ne!(
        next["representations"][0]["representation_id"],
        first["representations"][0]["representation_id"]
    );
    assert_ne!(
        file["file_id"],
        first["representations"][0]["files"][0]["file_id"]
    );
    assert_eq!(next["generation"], generation);
    expected["occurrences"][0]["file_id"] = json!(id(&file["file_id"]));
    assert_eq!(file, &expected["occurrences"][0]);
    expected["assertions"] = json!([first, next]);
    assert_eq!(f.inspect(), expected);
    let hits = f.checked("search", &["notes"]);
    assert_eq!(hits["hits"].as_array().unwrap().len(), 3);
    fs::write(&sidecar, "pending").unwrap();
    fs::remove_file(archive.join("b/nota.pdf")).unwrap();
    fs::write(archive.join("d/nota.pdf.md"), [0xff]).unwrap();
    f.reject("refresh", &[], "invalid_index_source");
    for rebuild in [false, true] {
        if rebuild {
            f.checked("rebuild", &[]);
        }
        assert_eq!(f.inspect(), expected);
        assert_eq!(f.checked("search", &["notes"]), hits);
        assert_eq!(f.checked("search", &["pending"]), json!({"hits":[]}));
    }
}

#[test]
fn inspection_requires_a_generation_published_only_by_refresh() {
    let f = fixture();
    let args = assertion_args(
        "1234567890abcdef1234567890abcdef",
        &["abcdef1234567890abcdef1234567890"],
    );
    f.reject("inspect", &[], "index_not_initialized");
    f.reject("assert-document", &args, "index_not_initialized");
    f.checked("init", &[]);
    f.reject("inspect", &[], "index_not_refreshed");
    f.reject("assert-document", &args, "index_not_refreshed");
    f.checked("refresh", &[]);
    let mut report = f.inspect();
    let id = f.hits("nota")[0]["occurrence_id"].clone();
    let generation = report["generation"].as_str().unwrap();
    assert_eq!(generation.len(), 32);
    assert_eq!(
        report,
        json!({"generation": generation, "occurrences":[{"occurrence_id":id,"path":"archive/nota.pdf","sidecar":"archive/nota.pdf.md","file_id":null}], "assertions":[]})
    );
    f.checked("rebuild", &[]);
    assert_eq!(f.inspect(), report);
    f.checked("refresh", &[]);
    let next = f.inspect();
    assert_ne!(next["generation"], generation);
    report["generation"] = next["generation"].clone();
    assert_eq!(next, report);
}
