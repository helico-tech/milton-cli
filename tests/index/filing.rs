use super::{Fixture, fixture, snapshot};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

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

    fn plan(&self) -> Command {
        let mut cmd = self.cli("plan");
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
        let mut cmd = self.cli("approve");
        cmd.args(["--plan", plan["plan_id"].as_str().unwrap()]);
        cmd
    }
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
        w.join("archive/nota.pdf.md"),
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
            "original":{"from":"nota.pdf","to":"invoice/nota.pdf",
                "sha256":"0682c5f2076f099c34cfdd15a9e063849ed437a49677e6fcc5b4198c76575be5"},
            "sidecar":{"from":"nota.pdf.md","to":"invoice/nota.pdf.md",
                "sha256":"9b326bdc9c8aa95500dd6b157f45b2e2e93a6f1c1b80e00285186272b3c7fda5"},
            "rule_revision":"c0c45b46809e3ff0b719a0b7223ac9b9fb8916106ed1843087abff634e0d4f07",
            "runtime_revision":"lua-5.5.1-rules-3","input_revision":input,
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
    let approval = json!({"plan_id":id});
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
    fs::remove_file(f.workspace.join("archive/nota.pdf.md")).unwrap();
    fs::create_dir(f.workspace.join("archive/invoice")).unwrap();
    let before = snapshot(&f.workspace);
    let filing = Filing::new(
        f,
        r#"if input.name == "nota.pdf" and input.text == "" and input.sha256 == "0682c5f2076f099c34cfdd15a9e063849ed437a49677e6fcc5b4198c76575be5" then return "invoice" end"#,
    );
    let plan = report(&mut filing.plan());
    assert_eq!(plan["original"]["to"], "invoice/nota.pdf");
    assert_eq!(plan["sidecar"], Value::Null);
    assert_eq!(plan["create_category"], false);
    assert_eq!(
        report(&mut filing.approve(&plan)),
        json!({"plan_id":plan["plan_id"]})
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
    let original = filing.f.workspace.join("archive/nota.pdf");
    let before = snapshot(&filing.f.workspace);
    let first = report(&mut filing.plan());
    fs::write(&filing.rule, "return 'statement'").unwrap();
    let second = report(&mut filing.plan());
    assert_ne!(first["plan_id"], second["plan_id"]);
    report(&mut filing.approve(&first));
    for (name, body) in [
        (&original, b"original".as_slice()),
        (&original.with_extension("pdf.md"), b"notes"),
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
        "index operation failed: stale_generation",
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
fn plain_list_shows_empty_state_and_escapes_move_paths() {
    let f = fixture();
    let archive = f.workspace.join("archive");
    for suffix in ["", ".md"] {
        fs::rename(
            archive.join(format!("nota.pdf{suffix}")),
            archive.join(format!("nota\t.pdf{suffix}")),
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
    let line = |state| format!("{state} {id} nota\\t.pdf -> invoice/nota\\t.pdf\n");
    assert_eq!(text(), line("proposed"));
    report(&mut filing.approve(&plan));
    assert_eq!(text(), line("approved"));
    filing.f.success("refresh", &[]);
    let before = filing.f.snapshot();
    assert_eq!(text(), line("stale"));
    assert_eq!(filing.f.snapshot(), before);
}

#[test]
fn refuses_missing_or_unsafe_sources_and_unpublished_occurrences() {
    let mut filing = Filing::new(fixture(), "return 'invoice'");
    let original = filing.f.workspace.join("archive/nota.pdf");
    let notes = original.with_extension("pdf.md");
    let outside = filing.f.binding.with_file_name("outside");
    fs::write(&outside, "original").unwrap();
    fs::remove_file(&original).unwrap();
    let reject_source = || {
        let before = filing.f.snapshot();
        reject(
            &mut filing.plan(),
            "document_changed",
            "The document is missing or changed since the last refresh. Run `milton index refresh`.",
        );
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
        "index operation failed: occurrence_not_present",
    );
    assert_eq!(report(&mut filing.cli("list")), json!([]));
    assert_eq!(filing.f.snapshot(), before);
}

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
            "The filing destination is occupied or not a directory.",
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
    for name in ["nota.pdf", "nota.pdf.md"] {
        symlink("missing", dir.join(name)).unwrap();
        reject_conflict();
        fs::remove_file(dir.join(name)).unwrap();
    }
    let empty = snapshot(&filing.f.workspace);
    assert_eq!(
        report(&mut filing.approve(&plan)),
        json!({"plan_id":plan["plan_id"]})
    );
    assert_eq!(snapshot(&filing.f.workspace), empty);
    fs::remove_dir(&dir).unwrap();
    assert_eq!(
        report(&mut filing.approve(&plan_with_folder)),
        json!({"plan_id":plan_with_folder["plan_id"]})
    );
    assert_eq!(snapshot(&filing.f.workspace), initial);
    assert_eq!(
        report(&mut filing.cli("list")),
        json!([{"state":"approved","plan":plan},{"state":"approved","plan":plan_with_folder}])
    );
}

#[test]
fn destination_aliases_follow_the_filesystem_lookup() {
    for (name, alias, suffix) in [
        ("nota.pdf", "NOTA.PDF", ""),
        ("réunion.pdf", "re\u{301}union.pdf", ".md"),
    ] {
        let f = fixture();
        let archive = f.workspace.join("archive");
        if name != "nota.pdf" {
            for ext in ["", ".md"] {
                fs::rename(
                    archive.join(format!("nota.pdf{ext}")),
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
                "The filing destination is occupied or not a directory.",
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
    for name in ["nota.pdf", "nota.pdf.md"] {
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
fn a_current_successful_extraction_supersedes_snapshot_markdown() {
    use milton::{ExtractionRequest, ExtractionStatus, Generation, OccurrenceId, extract_scan};
    use sha2::{Digest, Sha256};
    let f = fixture();
    let image = b"P5\n2 1\n255\n# ";
    let original = f.workspace.join("archive/nota.pdf");
    fs::write(&original, image).unwrap();
    let exe = f.binding.with_file_name("adapter");
    let pin = super::scan::adapter(&exe);
    let text = "synthetic extracted text";
    fs::write(exe.with_extension("model"), text).unwrap();
    let workspace = snapshot(&f.workspace);
    let filing = Filing::new(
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
    assert_ne!(plan["input_revision"], notes["input_revision"]);
    fs::remove_file(&filing.rule).unwrap();
    assert_eq!(
        report(&mut filing.approve(&plan)),
        json!({"plan_id":plan["plan_id"]})
    );
    assert_eq!(snapshot(&filing.f.workspace), workspace);
    fs::write(&original, "replacement").unwrap();
    let before = f.snapshot();
    reject(
        &mut filing.plan(),
        "document_changed",
        "The document is missing or changed since the last refresh. Run `milton index refresh`.",
    );
    assert_eq!(f.snapshot(), before);
}

#[test]
fn library_rechecks_original_and_notes_after_running_the_rule_child() {
    use milton::{FilingRequest, Generation, OccurrenceId, plan_filing};
    let filing = Filing::new(fixture(), "return 'invoice'");
    let f = &filing.f;
    let wrapper = f.binding.with_file_name("rule-child");
    let replacement = f.binding.with_file_name("replacement");
    let quote = |p: &Path| format!("'{}'", p.to_str().unwrap().replace('\'', "'\\''"));
    for (name, body) in [("nota.pdf", "original"), ("nota.pdf.md", "notes")] {
        let original = f.workspace.join("archive").join(name);
        let workspace = snapshot(&f.workspace);
        let database = fs::read(f.db()).unwrap();
        fs::write(&replacement, body).unwrap();
        // The trusted wrapper simulates a concurrent same-byte replacement, then
        // runs the real child. The replacement alone leaves the byte snapshot equal.
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nset -e\n/bin/mv -f {} {}\nexec {} \"$@\"\n",
                quote(&replacement),
                quote(&original),
                quote(Path::new(env!("CARGO_BIN_EXE_milton")))
            ),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
        let error = plan_filing(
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
        .unwrap_err();
        assert_eq!(error.code(), "document_changed");
        assert!(!replacement.exists());
        assert_eq!(report(&mut filing.cli("list")), json!([]));
        assert_eq!(fs::read(f.db()).unwrap(), database);
        assert_eq!(snapshot(&f.workspace), workspace);
    }
}
