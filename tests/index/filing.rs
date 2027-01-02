use super::{Fixture, snapshot};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

fn fixture() -> Fixture {
    let f = super::fixture();
    let archive = f.workspace.join("archive");
    for suffix in ["", ".md"] {
        fs::rename(
            archive.join(format!("nota.pdf{suffix}")),
            archive.join(format!("nota.txt{suffix}")),
        )
        .unwrap();
    }
    f
}

struct Filing {
    f: Fixture,
    rule: PathBuf,
    generation: String,
    occurrence: String,
}

impl Filing {
    fn new(f: Fixture, source: &str) -> Self {
        f.valid("init");
        f.success("refresh", &[]);
        Self::published(f, source)
    }

    fn published(f: Fixture, source: &str) -> Self {
        let view = f.success("inspect", &[]);
        let rule = f.binding.with_file_name("rule.lua");
        fs::write(&rule, source).unwrap();
        Self {
            f,
            rule,
            generation: view["generation"].as_str().unwrap().into(),
            occurrence: view["occurrences"][0]["occurrence_id"]
                .as_str()
                .unwrap()
                .into(),
        }
    }

    fn cli(&self, action: &str) -> Command {
        let mut cmd = self.command(action);
        cmd.arg("--json");
        cmd
    }

    fn command(&self, action: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_milton"));
        cmd.args(["filing", action])
            .arg(&self.f.workspace)
            .arg("--binding")
            .arg(&self.f.binding)
            .arg("--state")
            .arg(&self.f.state);
        cmd
    }

    fn select(&mut self, path: &str) {
        let view = self.f.success("inspect", &[]);
        let indexed = view["occurrences"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["path"] == path)
            .unwrap();
        self.occurrence = indexed["occurrence_id"].as_str().unwrap().into();
    }

    fn plan(&self) -> Command {
        let mut cmd = self.plan_command();
        cmd.arg("--json");
        cmd
    }

    fn plan_command(&self) -> Command {
        let mut cmd = self.command("plan");
        cmd.args([
            "--generation",
            &self.generation,
            "--occurrence",
            &self.occurrence,
        ])
        .arg("--rule")
        .arg(&self.rule)
        .args(["--category", "statement", "--category", "invoice"]);
        cmd
    }

    fn approve(&self, plan: &Value) -> Command {
        self.for_plan("approve", plan)
    }

    fn for_plan(&self, action: &str, plan: &Value) -> Command {
        let mut cmd = self.cli(action);
        cmd.args(["--plan", plan["plan_id"].as_str().unwrap()]);
        cmd
    }
}

fn file_evidence(path: &Path) -> (Vec<u8>, u64, u64, std::time::SystemTime) {
    let stat = fs::metadata(path).unwrap();
    (
        fs::read(path).unwrap(),
        stat.dev(),
        stat.ino(),
        stat.modified().unwrap(),
    )
}

#[test]
fn apply_and_undo_preserve_files_with_or_without_notes() {
    for (with_notes, existing_category) in
        [(true, false), (true, true), (false, false), (false, true)]
    {
        let f = fixture();
        let archive = f.workspace.join("archive");
        let category = archive.join("invoice");
        let names = if with_notes {
            vec!["nota.txt", "nota.txt.md"]
        } else {
            fs::remove_file(archive.join("nota.txt.md")).unwrap();
            vec!["nota.txt"]
        };
        if existing_category {
            fs::create_dir(&category).unwrap();
            fs::write(category.join("unrelated"), b"keep").unwrap();
        }
        let before = snapshot(&archive);
        let evidence = |dir: &Path| {
            names
                .iter()
                .map(|name| file_evidence(&dir.join(name)))
                .collect::<Vec<_>>()
        };
        let original = evidence(&archive);
        let mut filing = Filing::new(f, "return 'invoice'");
        filing.select("archive/nota.txt");
        let plan = report(&mut filing.plan());
        report(&mut filing.approve(&plan));
        let moved = report(&mut filing.for_plan("apply", &plan));
        assert_eq!(moved["plan_id"], plan["plan_id"]);
        assert_eq!(moved["moves"].as_array().unwrap().len(), names.len());
        assert_eq!(evidence(&category), original);
        assert!(names.iter().all(|name| !archive.join(name).exists()));
        assert_eq!(
            report(&mut filing.cli("list")),
            json!([{"state":"applied","plan":plan}])
        );
        let undone = report(&mut filing.for_plan("undo", &plan));
        let restored_original = undone["moves"].as_array().unwrap().last().unwrap();
        assert_eq!(restored_original["from"], "invoice/nota.txt");
        assert_eq!(restored_original["to"], "nota.txt");
        assert_eq!(evidence(&archive), original);
        assert_eq!(
            report(&mut filing.cli("list")),
            json!([{"state":"undone","plan":plan}])
        );
        if !existing_category {
            assert!(category.is_dir());
            fs::remove_dir(&category).unwrap();
        }
        assert_eq!(snapshot(&archive), before);
    }
}

#[test]
fn apply_and_undo_refuse_unapproved_stale_conflicting_or_terminal_plans() {
    let mut filing = Filing::new(
        archive_with(&["a/nota.txt", "b/nota.txt"]),
        "return 'invoice'",
    );
    let first = report(&mut filing.plan());
    fs::write(&filing.rule, "return 'statement'").unwrap();
    let same_document = report(&mut filing.plan());
    report(&mut filing.approve(&first));
    let before = filing.f.snapshot();
    reject(
        &mut filing.for_plan("undo", &first),
        "plan_not_applied",
        "This plan has not been applied. There is nothing to undo.",
    );
    reject(
        &mut filing.for_plan("apply", &same_document),
        "plan_not_approved",
        "Approve this plan with `milton filing approve` first.",
    );
    assert_eq!(filing.f.snapshot(), before);
    report(&mut filing.approve(&same_document));
    fs::write(&filing.rule, "return 'invoice'").unwrap();
    filing.select("archive/b/nota.txt");
    let same_place = report(&mut filing.plan());
    report(&mut filing.approve(&same_place));
    let archive = filing.f.workspace.join("archive");
    for (name, body) in [("a/nota.txt", "edited"), ("invoice/nota.txt", "occupied")] {
        let path = archive.join(name);
        if name.starts_with("invoice") {
            fs::create_dir(archive.join("invoice")).unwrap();
        }
        fs::write(&path, body).unwrap();
        let before = filing.f.snapshot();
        reject(
            &mut filing.for_plan("apply", &first),
            "stale_plan",
            "Filing plan is stale. Review a new plan.",
        );
        assert_eq!(filing.f.snapshot(), before);
        if name.starts_with("invoice") {
            fs::remove_file(path).unwrap();
        } else {
            fs::write(path, "synthetic").unwrap();
        }
    }
    report(&mut filing.for_plan("apply", &first));
    let before = filing.f.snapshot();
    for competing in [&same_document, &same_place] {
        reject(
            &mut filing.for_plan("apply", competing),
            "stale_plan",
            "Filing plan is stale. Review a new plan.",
        );
    }
    reject(
        &mut filing.for_plan("apply", &first),
        "plan_already_applied",
        "This plan has already been applied. Use `milton filing undo` to move the files back.",
    );
    assert_eq!(filing.f.snapshot(), before);

    filing.f.success("refresh", &[]);
    report(&mut filing.for_plan("undo", &first));
    let before = filing.f.snapshot();
    for action in ["apply", "undo"] {
        reject(
            &mut filing.for_plan(action, &first),
            "plan_undone",
            "This plan has been undone. Refresh the index and make a new plan to file again.",
        );
    }
    reject(
        &mut filing.for_plan("apply", &same_place),
        "stale_plan",
        "Filing plan is stale. Review a new plan.",
    );
    assert_eq!(filing.f.snapshot(), before);
}

#[test]
fn undo_will_not_change_neighbor_pairing_or_claim_restored_names() {
    let filing = Filing::new(archive_with(&["inbox/scan.md"]), "return 'invoice'");
    let plan = report(&mut filing.plan());
    report(&mut filing.approve(&plan));
    report(&mut filing.for_plan("apply", &plan));
    for blocker in ["scan", "scan.md", "scan.md.md"] {
        let path = filing.f.workspace.join("archive/inbox").join(blocker);
        fs::write(&path, b"neighbor").unwrap();
        let before = filing.f.snapshot();
        reject(
            &mut filing.for_plan("undo", &plan),
            "filing_conflict",
            "Filing stopped: the recorded files or their locations changed or could not be checked, or the move would change document pairing. See `milton filing list` for the locations, restore them and try again.",
        );
        assert_eq!(filing.f.snapshot(), before);
        fs::remove_file(path).unwrap();
    }
    report(&mut filing.for_plan("undo", &plan));
}

#[test]
fn ten_approved_plans_share_a_generation_and_refresh_keeps_their_history() {
    let f = archive_with(&[]);
    let archive = f.workspace.join("archive");
    fs::create_dir(archive.join("inbox")).unwrap();
    for n in 0..10 {
        fs::write(
            archive.join(format!("inbox/document{n}.txt")),
            b"synthetic original",
        )
        .unwrap();
        fs::write(
            archive.join(format!("inbox/document{n}.txt.md")),
            b"shared keyword",
        )
        .unwrap();
    }
    let mut filing = Filing::new(f, "return 'invoice'");
    let mut plans = Vec::new();
    let view = filing.f.success("inspect", &[]);
    for occurrence in view["occurrences"].as_array().unwrap() {
        filing.occurrence = occurrence["occurrence_id"].as_str().unwrap().into();
        let plan = report(&mut filing.plan());
        assert_eq!(plan["generation"], view["generation"]);
        report(&mut filing.approve(&plan));
        plans.push(plan);
    }
    for plan in &plans {
        assert_eq!(
            report(&mut filing.for_plan("apply", plan))["moves"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    assert_eq!(
        filing.f.success("inspect", &[])["generation"],
        view["generation"]
    );
    let search = |dir: &str| {
        let hits = filing.f.success("search", &["shared keyword"]);
        let hits = hits["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 10);
        for (n, hit) in hits.iter().enumerate() {
            assert_eq!(hit["path"], format!("archive/{dir}/document{n}.txt"));
            assert_eq!(hit["sidecar"], format!("archive/{dir}/document{n}.txt.md"));
        }
    };
    search("inbox");
    let history = Value::Array(
        plans
            .iter()
            .map(|plan| json!({"state":"applied","plan":plan}))
            .collect(),
    );
    assert_eq!(report(&mut filing.cli("list")), history);
    filing.f.success("refresh", &[]);
    search("invoice");
    assert_eq!(report(&mut filing.cli("list")), history);
}

fn report(cmd: &mut Command) -> Value {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn exact_plan_requires_an_explicit_id_to_approve() {
    let f = fixture();
    let w = &f.workspace;
    fs::write(
        w.join("archive/nota.txt.md"),
        "Already approved: synthetic notes.",
    )
    .unwrap();
    let before = snapshot(w);
    let filing = Filing::new(
        f,
        r#"if input.text == "Already approved: synthetic notes." then return "invoice" end"#,
    );
    let plan = report(&mut filing.plan());
    let id = plan["plan_id"].as_str().unwrap();
    let input = plan["input_revision"].as_str().unwrap();
    for digest in [id, input] {
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
    }
    assert_eq!(
        plan,
        json!({
            "plan_id":id,"generation":filing.generation,"occurrence_id":filing.occurrence,
            "category":"invoice","categories":["invoice","statement"],"create_category":true,
            "original":{"from":"nota.txt","to":"invoice/nota.txt",
                "sha256":"0682c5f2076f099c34cfdd15a9e063849ed437a49677e6fcc5b4198c76575be5"},
            "sidecar":{"from":"nota.txt.md","to":"invoice/nota.txt.md",
                "sha256":"9b326bdc9c8aa95500dd6b157f45b2e2e93a6f1c1b80e00285186272b3c7fda5"},
            "rule_revision":"c0c45b46809e3ff0b719a0b7223ac9b9fb8916106ed1843087abff634e0d4f07",
            "runtime_revision":"lua-5.5.1-rules-4","input_revision":input,
            "text_evidence":{"source":"note","shortened":false},
        })
    );
    let proposed = filing.f.snapshot();
    assert_eq!(report(&mut filing.plan()), plan);
    assert_eq!(
        report(&mut filing.cli("list")),
        json!([{"state":"proposed","plan":plan}])
    );
    assert_eq!(filing.f.snapshot(), proposed);
    let good_rule = fs::read(&filing.rule).unwrap();
    fs::write(&filing.rule, "return {category='invoice', approved=true}").unwrap();
    let before_invalid = filing.f.snapshot();
    reject(
        &mut filing.plan(),
        "invalid_result",
        "The rule must return one allowed category or nothing.",
    );
    assert_eq!(filing.f.snapshot(), before_invalid);
    fs::write(&filing.rule, good_rule).unwrap();
    let approval = json!({"plan_id":id,"text_evidence":plan["text_evidence"]});
    assert_eq!(report(&mut filing.approve(&plan)), approval);
    let approved = filing.f.snapshot();
    assert_eq!(report(&mut filing.approve(&plan)), approval);
    assert_eq!(
        report(&mut filing.cli("list")),
        json!([{"state":"approved","plan":plan}])
    );
    assert_eq!(filing.f.snapshot(), approved);
    assert_eq!(snapshot(&filing.f.workspace), before);
}

fn reject(cmd: &mut Command, code: &str, message: &str) {
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stderr).unwrap(),
        json!({
            "error":{"code":code,"message":message}
        })
    );
}

#[test]
fn no_sidecar_and_empty_text_then_abstains_without_writing() {
    let f = fixture();
    fs::remove_file(f.workspace.join("archive/nota.txt.md")).unwrap();
    fs::create_dir(f.workspace.join("archive/invoice")).unwrap();
    let before = snapshot(&f.workspace);
    let filing = Filing::new(
        f,
        r#"if input.name == "nota.txt" and input.text == "" and input.sha256 == "0682c5f2076f099c34cfdd15a9e063849ed437a49677e6fcc5b4198c76575be5" then return "invoice" end"#,
    );
    let plan = report(&mut filing.plan());
    assert_eq!(plan["original"]["to"], "invoice/nota.txt");
    assert_eq!(plan["sidecar"], Value::Null);
    assert_eq!(plan["create_category"], false);
    assert_eq!(
        report(&mut filing.approve(&plan))["plan_id"],
        plan["plan_id"]
    );
    fs::write(&filing.rule, "return nil").unwrap();
    let approved = filing.f.snapshot();
    assert_eq!(report(&mut filing.plan()), Value::Null);
    assert_eq!(filing.f.snapshot(), approved);
    assert_eq!(snapshot(&filing.f.workspace), before);
}

#[test]
fn listing_is_ordered_and_checks_only_generation_for_staleness() {
    let mut filing = Filing::new(fixture(), "return 'invoice'");
    let original = filing.f.workspace.join("archive/nota.txt");
    let before = snapshot(&filing.f.workspace);
    let first = report(&mut filing.plan());
    fs::write(&filing.rule, "return 'statement'").unwrap();
    let second = report(&mut filing.plan());
    assert_ne!(first["plan_id"], second["plan_id"]);
    report(&mut filing.approve(&first));
    for (name, body) in [
        (&original, b"original".as_slice()),
        (&original.with_extension("txt.md"), b"notes"),
    ] {
        fs::write(name, "edited by the test").unwrap();
        let changed = filing.f.snapshot();
        for plan in [&first, &second] {
            reject(
                &mut filing.approve(plan),
                "stale_plan",
                "Filing plan is stale. Review a new plan.",
            );
        }
        assert_eq!(
            report(&mut filing.cli("list")),
            json!([
                {"state":"approved","plan":first},{"state":"proposed","plan":second}
            ])
        );
        assert_eq!(filing.f.snapshot(), changed);
        fs::write(name, body).unwrap();
    }
    fs::remove_file(&original).unwrap();
    let missing = filing.f.snapshot();
    assert_eq!(
        report(&mut filing.cli("list")),
        json!([
            {"state":"approved","plan":first},{"state":"proposed","plan":second}
        ])
    );
    assert_eq!(filing.f.snapshot(), missing);
    fs::write(&original, "original").unwrap();
    filing.f.success("refresh", &[]);
    let refreshed = filing.f.snapshot();
    reject(
        &mut filing.plan(),
        "stale_generation",
        "The generation is stale. Select the document again with `milton index inspect`.",
    );
    reject(
        &mut filing.approve(&first),
        "stale_plan",
        "Filing plan is stale. Review a new plan.",
    );
    assert_eq!(
        report(&mut filing.cli("list")),
        json!([
            {"state":"stale","plan":first},{"state":"stale","plan":second}
        ])
    );
    assert_eq!(filing.f.snapshot(), refreshed);
    filing.generation = filing.f.success("inspect", &[])["generation"]
        .as_str()
        .unwrap()
        .into();
    assert_ne!(report(&mut filing.plan())["plan_id"], second["plan_id"]);
    assert_eq!(snapshot(&filing.f.workspace), before);
}

#[test]
fn plain_reports_quote_and_escape_move_paths() {
    let f = fixture();
    let archive = f.workspace.join("archive");
    for suffix in ["", ".md"] {
        fs::rename(
            archive.join(format!("nota.txt{suffix}")),
            archive.join(format!("nota -> copy\t.txt{suffix}")),
        )
        .unwrap();
    }
    let filing = Filing::new(f, "return 'invoice'");
    let text = || {
        let out = filing.command("list").output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(text(), "No filing plans.\n");
    let plan = report(&mut filing.plan());
    let id = plan["plan_id"].as_str().unwrap();
    let human = filing.plan_command().output().unwrap();
    assert!(human.status.success() && human.stderr.is_empty());
    let move_text = r#""nota -> copy\t.txt" -> "invoice/nota -> copy\t.txt""#;
    assert!(String::from_utf8(human.stdout).unwrap().contains(move_text));
    let line = |state| format!("{state} {id} {move_text}\n");
    assert_eq!(text(), line("proposed"));
    report(&mut filing.approve(&plan));
    assert_eq!(text(), line("approved"));
    filing.f.success("refresh", &[]);
    let before = filing.f.snapshot();
    assert_eq!(text(), line("stale"));
    assert_eq!(filing.f.snapshot(), before);
}

const DOCUMENT_CHANGED: &str = "The document is missing, changed or not a plain file pair.";

#[test]
fn refuses_missing_or_unsafe_sources_and_unpublished_occurrences() {
    let mut filing = Filing::new(fixture(), "return 'invoice'");
    let original = filing.f.workspace.join("archive/nota.txt");
    let notes = original.with_extension("txt.md");
    let outside = filing.f.binding.with_file_name("outside");
    fs::write(&outside, "original").unwrap();
    fs::remove_file(&original).unwrap();
    let reject_source = || {
        let before = filing.f.snapshot();
        reject(&mut filing.plan(), "document_changed", DOCUMENT_CHANGED);
        assert_eq!(filing.f.snapshot(), before);
    };
    reject_source();
    symlink(&outside, &original).unwrap();
    reject_source();
    fs::remove_file(&original).unwrap();
    fs::write(&original, "original").unwrap();
    fs::write(&notes, "changed notes").unwrap();
    reject_source();
    fs::remove_file(&notes).unwrap();
    reject_source();
    filing.occurrence = "0".repeat(32);
    let before = filing.f.snapshot();
    reject(
        &mut filing.plan(),
        "occurrence_not_present",
        "Select an occurrence with `milton index inspect`.",
    );
    assert_eq!(report(&mut filing.cli("list")), json!([]));
    assert_eq!(filing.f.snapshot(), before);
}

#[test]
fn filing_reports_next_steps_and_the_rule_text_limit() {
    let f = fixture();
    let filing = Filing {
        rule: f.binding.with_file_name("rule.lua"),
        f,
        generation: "0".repeat(32),
        occurrence: "0".repeat(32),
    };
    reject(
        &mut filing.cli("list"),
        "index_not_initialized",
        "The index is not initialized. Check the state directory; for a new store run `milton index init`.",
    );
    filing.f.valid("init");
    let held = fs::File::open(&filing.f.state).unwrap();
    held.try_lock().unwrap();
    reject(
        &mut filing.cli("list"),
        "index_busy",
        "The workspace or index is busy. Wait for the other command to finish and try again.",
    );
    held.unlock().unwrap();
    reject(
        &mut filing.cli("list"),
        "index_not_refreshed",
        "Filing needs a refreshed index. Run `milton index refresh`, then select the document with `milton index inspect`.",
    );
    fs::write(
        filing.f.workspace.join("archive/nota.txt.md"),
        "n".repeat(64 * 1024 + 1),
    )
    .unwrap();
    filing.f.success("refresh", &[]);
    let filing = Filing::published(
        filing.f,
        "assert(#input.text == 65536 and input.text == input.notes); return 'invoice'",
    );
    let before = snapshot(&filing.f.workspace);
    for invalid in ["invoice", "Invoice"] {
        reject(
            filing.plan().args(["--category", invalid]),
            "invalid_input",
            "Supply 1–8 distinct categories of 1–32 lowercase ASCII letters each.",
        );
    }
    reject(
        filing.cli("approve").args(["--plan", &"0".repeat(64)]),
        "plan_not_found",
        "No filing plan matches that ID. See `milton filing list`.",
    );
    let plan = report(&mut filing.plan());
    assert_eq!(
        plan["text_evidence"],
        json!({"source":"note","shortened":true})
    );
    assert_eq!(snapshot(&filing.f.workspace), before);
}

#[test]
fn json_escapes_nonprinting_names_without_changing_decoded_paths() {
    let name = "notes\n\x7f\u{9b}\u{2028}\u{2029}\u{200b}\u{202e}\u{e0001}.txt";
    let filing = Filing::new(archive_with(&[name]), "return 'invoice'");
    for (mut cmd, field, expected) in [
        (filing.plan(), "/original/from", name.to_string()),
        (
            filing.f.cli("inspect"),
            "/occurrences/0/path",
            format!("archive/{name}"),
        ),
    ] {
        let output = cmd.output().unwrap();
        assert!(output.status.success() && output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.contains(r"notes\n\u007f\u009b\u2028\u2029\u200b\u202e\udb40\udc01.txt"),
            "{text:?}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&text)
                .unwrap()
                .pointer(field)
                .unwrap(),
            &expected
        );
    }
}

const DESTINATION_CONFLICT: &str =
    "The filing destination is occupied, unsafe or would change document pairing.";

#[test]
fn refuses_destinations_occupied_by_either_file_and_unsafe_category_folders() {
    let filing = Filing::new(fixture(), "return 'invoice'");
    let archive = filing.f.workspace.join("archive");
    let dir = archive.join("invoice");
    let initial = snapshot(&filing.f.workspace);
    let plan = report(&mut filing.plan());
    let reject_conflict = || {
        let before = filing.f.snapshot();
        reject(
            &mut filing.plan(),
            "destination_conflict",
            DESTINATION_CONFLICT,
        );
        reject(
            &mut filing.approve(&plan),
            "stale_plan",
            "Filing plan is stale. Review a new plan.",
        );
        assert_eq!(filing.f.snapshot(), before);
    };
    fs::write(&dir, "not a directory").unwrap();
    reject_conflict();
    fs::remove_file(&dir).unwrap();
    symlink(".", &dir).unwrap();
    reject_conflict();
    fs::remove_file(&dir).unwrap();
    symlink("missing", &dir).unwrap();
    reject_conflict();
    fs::remove_file(&dir).unwrap();
    fs::create_dir(&dir).unwrap();
    let plan_with_folder = report(&mut filing.plan());
    assert_eq!(plan["create_category"], true);
    assert_eq!(plan_with_folder["create_category"], false);
    for name in ["nota.txt", "nota.txt.md"] {
        symlink("missing", dir.join(name)).unwrap();
        reject_conflict();
        fs::remove_file(dir.join(name)).unwrap();
    }
    let empty = snapshot(&filing.f.workspace);
    assert_eq!(
        report(&mut filing.approve(&plan))["plan_id"],
        plan["plan_id"]
    );
    assert_eq!(snapshot(&filing.f.workspace), empty);
    fs::remove_dir(&dir).unwrap();
    assert_eq!(
        report(&mut filing.approve(&plan_with_folder))["plan_id"],
        plan_with_folder["plan_id"]
    );
    assert_eq!(snapshot(&filing.f.workspace), initial);
    assert_eq!(
        report(&mut filing.cli("list")),
        json!([{"state":"approved","plan":plan},{"state":"approved","plan":plan_with_folder}])
    );
}

fn archive_with(files: &[&str]) -> Fixture {
    let f = fixture();
    let archive = f.workspace.join("archive");
    for name in ["nota.txt", "nota.txt.md"] {
        fs::remove_file(archive.join(name)).unwrap();
    }
    for name in files {
        let file = archive.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "synthetic").unwrap();
    }
    f
}

#[test]
fn a_live_original_that_became_notes_cannot_be_planned_or_approved() {
    for (files, added) in [
        (&["inbox/scan.md"][..], "inbox/scan"),
        (&["inbox/a.txt.md", "inbox/a.txt.md.md"][..], "inbox/a.txt"),
    ] {
        let filing = Filing::new(archive_with(files), "return 'invoice'");
        let plan = report(&mut filing.plan());
        fs::write(
            filing.f.workspace.join("archive").join(added),
            "new original",
        )
        .unwrap();
        let before = filing.f.snapshot();
        reject(&mut filing.plan(), "document_changed", DOCUMENT_CHANGED);
        reject(
            &mut filing.approve(&plan),
            "stale_plan",
            "Filing plan is stale. Review a new plan.",
        );
        assert_eq!(filing.f.snapshot(), before);
    }
}

#[test]
fn destination_must_preserve_roles_and_never_adopt_foreign_notes() {
    for (files, added) in [
        (&["inbox/scan.md"][..], &["invoice/scan"][..]),
        (
            &["inbox/a.txt.md", "inbox/a.txt.md.md"][..],
            &["invoice/a.txt"][..],
        ),
        (&["inbox/scan"][..], &["invoice/scan.md"][..]),
        (
            &["inbox/scan"][..],
            &["invoice/scan.md", "invoice/scan.md.md"][..],
        ),
    ] {
        let filing = Filing::new(archive_with(files), "return 'invoice'");
        let plan = report(&mut filing.plan());
        let archive = filing.f.workspace.join("archive");
        fs::create_dir(archive.join("invoice")).unwrap();
        for file in added {
            fs::write(archive.join(file), "foreign").unwrap();
        }
        let before = filing.f.snapshot();
        reject(
            &mut filing.plan(),
            "destination_conflict",
            DESTINATION_CONFLICT,
        );
        reject(
            &mut filing.approve(&plan),
            "stale_plan",
            "Filing plan is stale. Review a new plan.",
        );
        assert_eq!(filing.f.snapshot(), before);
    }
}

#[test]
fn source_pairing_ignores_aliases_and_links_that_inventory_ignores() {
    for neighbour in ["a.txt.MD", "a.txt.md"] {
        let f = archive_with(&["a.txt"]);
        let path = f.workspace.join("archive").join(neighbour);
        if neighbour.ends_with(".MD") {
            fs::write(path, "separate original").unwrap();
        } else {
            symlink("missing", path).unwrap();
        }
        let before = snapshot(&f.workspace);
        let filing = Filing::new(f, "return 'invoice'");
        let plan = report(&mut filing.plan());
        assert_eq!(plan["original"]["from"], "a.txt");
        assert!(plan["sidecar"].is_null());
        report(&mut filing.approve(&plan));
        assert_eq!(snapshot(&filing.f.workspace), before);
    }
}

#[test]
fn destination_aliases_follow_the_filesystem_lookup() {
    for (name, alias, suffix) in [
        ("nota.txt", "NOTA.TXT", ""),
        ("réunion.txt", "re\u{301}union.txt", ".md"),
    ] {
        let f = fixture();
        let archive = f.workspace.join("archive");
        if name != "nota.txt" {
            for ext in ["", ".md"] {
                fs::rename(
                    archive.join(format!("nota.txt{ext}")),
                    archive.join(format!("{name}{ext}")),
                )
                .unwrap();
            }
        }
        let dir = archive.join("invoice");
        fs::create_dir(&dir).unwrap();
        // Refresh before introducing the competing entry.
        let filing = Filing::new(f, "return 'invoice'");
        let view = filing.f.success("inspect", &[]);
        let observed = view["occurrences"][0]["path"]
            .as_str()
            .unwrap()
            .strip_prefix("archive/")
            .unwrap();
        let occupied = dir.join(format!("{observed}{suffix}"));
        fs::write(dir.join(format!("{alias}{suffix}")), "occupied").unwrap();
        let before = filing.f.snapshot();
        if occupied.exists() {
            reject(
                &mut filing.plan(),
                "destination_conflict",
                DESTINATION_CONFLICT,
            );
            assert_eq!(filing.f.snapshot(), before);
        } else {
            let workspace = snapshot(&filing.f.workspace);
            let plan = report(&mut filing.plan());
            assert_eq!(plan["original"]["to"], format!("invoice/{observed}"));
            assert_eq!(snapshot(&filing.f.workspace), workspace);
        }
    }
}

#[test]
fn refuses_an_original_already_in_its_category() {
    let f = fixture();
    let archive = f.workspace.join("archive");
    fs::create_dir(archive.join("invoice")).unwrap();
    for name in ["nota.txt", "nota.txt.md"] {
        fs::rename(archive.join(name), archive.join("invoice").join(name)).unwrap();
    }
    let filing = Filing::new(f, "return 'invoice'");
    let before = filing.f.snapshot();
    reject(
        &mut filing.plan(),
        "already_filed",
        "The original is already in the category folder.",
    );
    assert_eq!(report(&mut filing.cli("list")), json!([]));
    assert_eq!(filing.f.snapshot(), before);
}

#[test]
fn legacy_plan_checks_its_qualification_extraction_and_keeps_its_shape() {
    use milton::{ExtractionRequest, ExtractionStatus, Generation, OccurrenceId, extract_scan};
    use sha2::{Digest, Sha256};
    let f = fixture();
    let image = b"P5\n2 1\n255\n# ";
    let original = f.workspace.join("archive/nota.txt");
    fs::write(&original, image).unwrap();
    let exe = f.binding.with_file_name("adapter");
    let pin = super::scan::adapter(&exe);
    let text = "synthetic extracted text";
    fs::write(exe.with_extension("model"), text).unwrap();
    let workspace = snapshot(&f.workspace);
    f.valid("init");
    f.success("refresh", &[]);
    rusqlite::Connection::open(f.state.join("index/store.sqlite3")).unwrap().execute_batch(
        "DROP TABLE document_terms; DROP TABLE document_paths; DROP TABLE document_content; PRAGMA user_version=13"
    ).unwrap();
    let filing = Filing::published(
        f,
        r#"if input.text == "notes" then return "invoice" end
                                   if input.text == "synthetic extracted text" then return "statement" end"#,
    );
    let notes = report(&mut filing.plan());
    assert_eq!(notes["category"], "invoice");
    let f = &filing.f;
    let extraction = extract_scan(
        &f.workspace,
        &f.binding,
        &f.state,
        &ExtractionRequest {
            generation: &Generation(filing.generation.clone()),
            occurrence_id: &OccurrenceId(filing.occurrence.clone()),
            input_sha256: Sha256::digest(image).into(),
            executable: &exe,
            adapter_sha256: pin,
            engine_sha256: pin,
            model_sha256: Sha256::digest(text).into(),
            prior_id: None,
        },
    )
    .unwrap();
    assert_eq!(extraction.status, ExtractionStatus::Succeeded);
    reject(
        &mut filing.approve(&notes),
        "stale_plan",
        "Filing plan is stale. Review a new plan.",
    );
    let plan = report(&mut filing.plan());
    assert_eq!(plan["category"], "statement");
    assert!(plan.get("text_evidence").is_none());
    assert_ne!(plan["input_revision"], notes["input_revision"]);
    fs::remove_file(&filing.rule).unwrap();
    assert_eq!(
        report(&mut filing.approve(&plan)),
        json!({"plan_id":plan["plan_id"]})
    );
    assert_eq!(snapshot(&filing.f.workspace), workspace);
    fs::write(&original, "replacement").unwrap();
    let before = f.snapshot();
    reject(&mut filing.plan(), "document_changed", DOCUMENT_CHANGED);
    assert_eq!(f.snapshot(), before);
}

fn plan_with_child_hook(filing: &Filing, command: &str, paths: &[&Path]) -> milton::IndexError {
    use milton::{FilingRequest, Generation, OccurrenceId, plan_filing};
    let f = &filing.f;
    let wrapper = f.binding.with_file_name("rule-child");
    let quote = |p: &Path| format!("'{}'", p.to_str().unwrap().replace('\'', "'\\''"));
    let args = paths.iter().map(|p| quote(p)).collect::<Vec<_>>().join(" ");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nset -e\n{command} {args}\nexec {} \"$@\"\n",
            quote(Path::new(env!("CARGO_BIN_EXE_milton")))
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    plan_filing(
        &f.workspace,
        &f.binding,
        &f.state,
        &FilingRequest {
            generation: &Generation(filing.generation.clone()),
            occurrence_id: &OccurrenceId(filing.occurrence.clone()),
            rule: &filing.rule,
            categories: &["invoice".into()],
            executable: &wrapper,
        },
    )
    .unwrap_err()
}

#[test]
fn live_source_role_is_rechecked_after_the_rule_child() {
    let filing = Filing::new(archive_with(&["inbox/scan.md"]), "return 'invoice'");
    let added = filing.f.workspace.join("archive/inbox/scan");
    let workspace = snapshot(&filing.f.workspace);
    let database = fs::read(filing.f.db()).unwrap();
    let error = plan_with_child_hook(&filing, "/usr/bin/touch", &[&added]);
    assert_eq!(error.code(), "document_changed");
    assert!(added.is_file());
    fs::remove_file(added).unwrap();
    assert_eq!(snapshot(&filing.f.workspace), workspace);
    assert_eq!(fs::read(filing.f.db()).unwrap(), database);
}

#[test]
fn library_rechecks_original_and_notes_after_running_the_rule_child() {
    let filing = Filing::new(fixture(), "return 'invoice'");
    let f = &filing.f;
    let replacement = f.binding.with_file_name("replacement");
    for (name, body) in [("nota.txt", "original"), ("nota.txt.md", "notes")] {
        let original = f.workspace.join("archive").join(name);
        let workspace = snapshot(&f.workspace);
        let database = fs::read(f.db()).unwrap();
        fs::write(&replacement, body).unwrap();
        // The trusted wrapper simulates a concurrent same-byte replacement, then
        // runs the real child. The replacement alone leaves the byte snapshot equal.
        let error = plan_with_child_hook(&filing, "/bin/mv -f", &[&replacement, &original]);
        assert_eq!(error.code(), "document_changed");
        assert!(!replacement.exists());
        assert_eq!(report(&mut filing.cli("list")), json!([]));
        assert_eq!(fs::read(f.db()).unwrap(), database);
        assert_eq!(snapshot(&f.workspace), workspace);
    }
}
