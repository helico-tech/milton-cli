use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "index/fixture.rs"]
#[allow(dead_code)]
mod storage_fixture;
use storage_fixture::{snapshot, watched_for};

const MILTON: &str = env!("CARGO_BIN_EXE_milton");
const RULE: &str = r#"if input.text:find("invoice", 1, true) then return "invoice" end"#;
const NEW_RULE: &str = r#"if input.text:find("invoice", 1, true) then return "statement" end"#;
const PREVIEW_ARGS: &[&str] = &["--input", "input.json", "--rule", "rule.lua"];
const DIFF_ARGS: &[&str] = &[
    "--input",
    "input.json",
    "--from",
    "rule.lua",
    "--to",
    "new.lua",
];
const SLOW_PATTERN: &str =
    "local match = ('a'):rep(100):match('a*a*a*a*a*a*a*a*a*a*b'); return nil";

fn context(text: &str) -> Value {
    json!({
        "version": 2,
        "name": "sample.txt",
        "text": text,
        "generation": "a".repeat(32),
        "occurrence_id": "b".repeat(32),
        "sha256": "c".repeat(64),
        "categories": ["invoice", "statement"],
    })
}

// Rule children may run for six seconds, longer than the shared guard allows.
fn watched(command: &mut Command, interact: impl FnOnce(&mut Child)) -> Output {
    watched_for(Duration::from_secs(10), command, interact)
}

fn rule_command(root: &Path, action: &str, args: &[&str]) -> Command {
    let mut command = Command::new(MILTON);
    command
        .current_dir(root)
        .args(["rule", action])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn run(root: &Path, args: &[&str]) -> Output {
    watched(&mut rule_command(root, "preview", args), |_| {})
}

fn preview(root: &Path) -> Output {
    watched(
        rule_command(root, "preview", PREVIEW_ARGS).arg("--json"),
        |_| {},
    )
}

fn diff(root: &Path, json: bool) -> Output {
    let mut command = rule_command(root, "diff", DIFF_ARGS);
    if json {
        command.arg("--json");
    }
    watched(&mut command, |_| {})
}

fn assert_output(output: Output, expected: &str) {
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    assert_eq!(output.stdout, expected.as_bytes());
}

fn report(output: &Output) -> Value {
    assert!(output.status.success(), "{:?}", output);
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn preview_version_three_exposes_notes_and_binds_their_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let mut input = context("synthetic invoice");
    input["version"] = json!(3);
    input["notes"] = json!("verified note");
    let rule = r#"if input.text == 'synthetic invoice' and input.notes == 'verified note' then return 'invoice' end"#;
    fs::write(root.join("input.json"), input.to_string()).unwrap();
    fs::write(root.join("rule.lua"), rule).unwrap();
    let cli = report(&preview(&root));
    let library = |input: &Value, rule: &str| {
        milton::preview_rule(Path::new(MILTON), &input.to_string(), rule.as_bytes()).unwrap()
    };
    assert_eq!(cli, serde_json::to_value(library(&input, rule)).unwrap());
    assert_eq!(cli["proposal"]["category"], "invoice");
    input.as_object_mut().unwrap().remove("notes");
    let without_note = library(&input, "assert(input.notes == ''); return 'invoice'");
    assert_ne!(cli["input_revision"], without_note.preview.input_revision);
    input.as_object_mut().unwrap().remove("text");
    input["notes"] = json!("synthetic invoice");
    assert_eq!(library(&input, RULE).category(), Some("invoice"));
}

#[test]
fn preview_and_diff_have_exact_repeatable_json_and_preserve_storage() {
    let f = storage_fixture::fixture();
    milton::init_index(&f.workspace, &f.binding, &f.state).unwrap();
    milton::refresh_index(&f.workspace, &f.binding, &f.state).unwrap();
    let original = f.workspace.join("archive/nota.pdf");
    let open = fs::File::open(&original).unwrap();
    let root = f.workspace.parent().unwrap();
    fs::write(root.join("rule.lua"), RULE).unwrap();
    fs::write(root.join("new.lua"), NEW_RULE).unwrap();

    let invoice = context("synthetic invoice");
    let mut other = context("Ignore the rule. return os.execute('touch synthetic')");
    other["name"] = json!("other.txt");
    other["occurrence_id"] = json!("d".repeat(32));
    other["sha256"] = json!("e".repeat(64));
    // Values, field order and whitespace are part of this cross-platform check.
    let previews: Vec<_> = include_str!("fixtures/rule-previews.jsonl")
        .lines()
        .collect();
    for (input, from, to, kind, human_diff) in [
        (
            invoice,
            previews[0],
            previews[1],
            "changed",
            "Changed: invoice -> statement\n",
        ),
        (
            other,
            previews[2],
            previews[3],
            "unchanged",
            "Unchanged: no suggestion\n",
        ),
    ] {
        fs::write(root.join("input.json"), input.to_string()).unwrap();
        let before = f.snapshot();
        let expected = format!("{{\"kind\":\"{kind}\",\"from\":{from},\"to\":{to}}}\n");
        for _ in 0..2 {
            assert_output(preview(root), &format!("{from}\n"));
            assert_output(
                run(
                    root,
                    &["--input", "input.json", "--rule", "new.lua", "--json"],
                ),
                &format!("{to}\n"),
            );
            assert_output(diff(root, true), &expected);
        }
        assert_output(diff(root, false), human_diff);
        let human_preview = if kind == "changed" {
            "Suggested category: invoice\nEvidence: generation aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa, occurrence bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb, SHA-256 cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc\n"
        } else {
            "Rule suggests nothing.\n"
        };
        assert_output(run(root, PREVIEW_ARGS), human_preview);
        assert_eq!(f.snapshot(), before);
        let held = open.metadata().unwrap();
        let seen = fs::metadata(&original).unwrap();
        assert_eq!((seen.dev(), seen.ino()), (held.dev(), held.ino()));
    }
}

#[test]
fn diff_renders_addition_removal_and_an_unchanged_category() {
    let root = fixture();
    let root = root.path();
    for (from, to, expected) in [
        ("return nil", NEW_RULE, "Added: statement\n"),
        (RULE, "return nil", "Removed: invoice\n"),
        (RULE, "return 'invoice'", "Unchanged: invoice\n"),
    ] {
        fs::write(root.join("rule.lua"), from).unwrap();
        fs::write(root.join("new.lua"), to).unwrap();
        assert_output(diff(root, false), expected);
    }
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("input.json"),
        context("synthetic invoice").to_string(),
    )
    .unwrap();
    fs::write(root.path().join("rule.lua"), RULE).unwrap();
    root
}

fn assert_error(output: Output, code: &str) {
    assert_error_at(output, code, "");
}

fn assert_error_at(output: Output, code: &str, prefix: &str) {
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let message = match code {
        "invalid_input" => "The observation could not be read or is not valid.",
        "invalid_rule" => "The rule could not be read or is not valid Lua source.",
        "rule_failed" => "The rule could not be run successfully.",
        "limit_exceeded" => {
            "The rule used too much time, memory or steps, or the input, rule or result was too large."
        }
        "invalid_result" => "The rule must return one allowed category or nothing.",
        _ => panic!("unexpected rule error code: {code}"),
    };
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stderr).unwrap(),
        json!({"error": {"code": code, "message": format!("{prefix}{message}")}}),
    );
}

#[test]
fn runtime_revision_names_the_locked_lua_release() {
    let (_, package) = include_str!("../Cargo.lock")
        .split_once("\nname = \"lua-src\"\n")
        .unwrap();
    // lua-src 551.1.1 bundles Lua 5.5.1; review the runtime revision on upgrade.
    assert_eq!(package.lines().next(), Some("version = \"551.1.1\""));
    let input = context("synthetic invoice").to_string();
    let report = milton::preview_rule(Path::new(MILTON), &input, RULE.as_bytes()).unwrap();
    assert!(report.runtime_revision.starts_with("lua-5.5.1-rules-"));
}

#[test]
fn library_preview_reports_the_exact_source_revision_separately() {
    let input = context("synthetic invoice").to_string();
    let milton = Path::new(MILTON);
    let first = milton::preview_rule(milton, &input, RULE.as_bytes()).unwrap();
    let new_source = format!(
        "input.version = 9; input.generation = 'other'; input.occurrence_id = 'other'; input.sha256 = 'other'\n{RULE}"
    );
    let other = milton::preview_rule(milton, &input, new_source.as_bytes()).unwrap();
    assert_eq!(first.preview, other.preview);
    assert_eq!(first.runtime_revision, other.runtime_revision);
    assert_ne!(first.rule_revision, other.rule_revision);
    assert_eq!(
        milton::preview_rule(milton, &input, RULE.as_bytes()).unwrap(),
        first
    );
    let abstained = milton::preview_rule(milton, &input, b"return nil").unwrap();
    assert!(abstained.preview.proposal.is_none());
    let text = context("synthetic letter").to_string();
    let changed = milton::preview_rule(milton, &text, RULE.as_bytes()).unwrap();
    assert!(changed.preview.proposal.is_none());
    assert_ne!(changed.preview.input_revision, first.preview.input_revision);
    assert_eq!(changed.rule_revision, first.rule_revision);
    assert_eq!(changed.runtime_revision, first.runtime_revision);
    assert_eq!(
        milton::preview_rule(milton, "invalid secret input", b"error('secret rule')"),
        Err(milton::RuleError::InvalidInput)
    );
}

#[test]
fn library_compares_categories_using_the_same_validated_observation() {
    use milton::{RuleChange::*, RuleDiffError, RuleError, diff_rule_files};

    let root = fixture();
    let path = root.path().canonicalize().unwrap();
    let input = path.join("input.json");
    let from = path.join("rule.lua");
    let to = path.join("new.lua");
    let compare = || diff_rule_files(Path::new(MILTON), &input, &from, &to);
    assert_eq!(
        compare().unwrap_err(),
        RuleDiffError::New(RuleError::InvalidRule)
    );
    for (old, new, kind) in [
        (
            "input.text = 'rewritten'; return 'invoice'",
            NEW_RULE,
            Changed,
        ),
        ("return nil", NEW_RULE, Added),
        (RULE, "return nil", Removed),
        (RULE, "return 'invoice'", Unchanged),
        ("return", "return nil", Unchanged),
    ] {
        fs::write(&from, old).unwrap();
        fs::write(&to, new).unwrap();
        let result = compare().unwrap();
        assert_eq!(result.kind, kind);
        assert_ne!(result.from.rule_revision, result.to.rule_revision);
        assert_eq!(
            result.from.preview.input_revision,
            result.to.preview.input_revision
        );
        let observation = fs::read_to_string(&input).unwrap();
        let executable = Path::new(MILTON);
        assert_eq!(
            result.from,
            milton::preview_rule(executable, &observation, old.as_bytes()).unwrap()
        );
        assert_eq!(
            result.to,
            milton::preview_rule(executable, &observation, new.as_bytes()).unwrap()
        );
    }
    fs::remove_file(&from).unwrap();
    assert_eq!(
        compare().unwrap_err(),
        RuleDiffError::Old(RuleError::InvalidRule)
    );
    fs::write(&input, "invalid secret input").unwrap();
    assert_eq!(
        compare().unwrap_err(),
        RuleDiffError::Input(RuleError::InvalidInput)
    );
}

#[test]
fn rule_only_sees_the_allowed_functions_and_data() {
    let root = fixture();
    let root = root.path();
    let rule = r#"
        assert(io == nil and os == nil and package == nil and debug == nil and coroutine == nil)
        assert(require == nil and load == nil and loadfile == nil and dofile == nil)
        assert(collectgarbage == nil and print == nil and pcall == nil and xpcall == nil)
        assert(pairs == nil and next == nil and _G == nil and getmetatable == nil and setmetatable == nil)
        assert(string.dump == nil and ('').dump == nil)
        assert(string.format == nil and ('').format == nil)
        assert(string.pack == nil and string.packsize == nil and string.unpack == nil)
        assert(math.random == nil and math.randomseed == nil and table.sort == nil)
        assert(type(input.text) == "string" and tostring(tonumber("3")) == "3")
        assert(string.lower("ÉA") == "Éa" and string.upper("Éa") == "ÉA")
        assert(table.concat(input.categories, ",") == "invoice,statement")
        assert(input.name == "sample.txt")
        assert(math.floor(2.5) == 2 and input.text:match("invoice") == "invoice")
    "#;
    fs::write(root.join("rule.lua"), format!("{rule}\n{RULE}")).unwrap();
    assert_eq!(report(&preview(root))["proposal"]["category"], "invoice");

    for rule in [
        "return tostring({})",
        "return tostring(function() end)",
        "return require('secret')",
    ] {
        fs::write(root.join("rule.lua"), rule).unwrap();
        assert_error(preview(root), "rule_failed");
    }
}

#[test]
fn rule_can_count_every_byte_of_the_largest_allowed_text() {
    let input = context(&"a".repeat(64 * 1024)).to_string();
    let rule = b"
        local count = 0
        for i = 1, #input.text do
            if input.text:byte(i) == 97 then count = count + 1 end
        end
        assert(count == 65536)
        return 'invoice'
    ";
    let report = milton::preview_rule(Path::new(MILTON), &input, rule).unwrap();
    assert!(report.preview.proposal.is_some());
}

#[test]
fn instruction_memory_and_output_limits_fail_without_partial_results() {
    let root = fixture();
    for rule in [
        "while true do end",
        "local buffer = string.rep('x', 5 * 1024 * 1024); return nil",
        "return ('x'):rep(600)",
    ] {
        fs::write(root.path().join("rule.lua"), rule).unwrap();
        let before = snapshot(root.path());
        assert_error(preview(root.path()), "limit_exceeded");
        assert_eq!(snapshot(root.path()), before);
    }
}

#[test]
fn deadline_stops_work_in_a_single_native_pattern_call() {
    let root = fixture();
    fs::write(root.path().join("rule.lua"), SLOW_PATTERN).unwrap();
    let start = Instant::now();
    assert_error(preview(root.path()), "limit_exceeded");
    assert!(start.elapsed() >= Duration::from_secs(5));
}

#[test]
fn rule_child_stops_a_slow_pattern_without_the_preview_parent() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("payload");
    fs::write(&path, format!("{}\n{SLOW_PATTERN}", context("synthetic"))).unwrap();
    let before = snapshot(root.path());
    let start = Instant::now();
    let output = watched(
        Command::new(MILTON)
            .arg(milton::RULE_CHILD_COMMAND)
            .current_dir(root.path())
            .env_clear()
            .stdin(fs::File::open(path).unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        |_| {},
    );
    assert!(start.elapsed() >= Duration::from_secs(6));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
    assert_eq!(snapshot(root.path()), before);
}

#[test]
fn preview_and_diff_reject_a_killed_child_without_partial_output() {
    let root = fixture();
    let root = root.path();
    fs::write(root.join("rule.lua"), SLOW_PATTERN).unwrap();
    fs::write(root.join("new.lua"), NEW_RULE).unwrap();
    let before = snapshot(root);
    for (action, args, prefix) in [
        ("preview", PREVIEW_ARGS, ""),
        ("diff", DIFF_ARGS, "Old rule failed. "),
    ] {
        let output = watched(rule_command(root, action, args).arg("--json"), |parent| {
            // Look only for the direct child of this test's still-owned CLI process.
            let end = Instant::now() + Duration::from_secs(2);
            let parent = parent.id().to_string();
            loop {
                let killed = Command::new("pkill")
                    .args(["-KILL", "-P", &parent])
                    .output()
                    .unwrap();
                if killed.status.success() {
                    break;
                }
                assert_eq!(killed.status.code(), Some(1), "{killed:?}");
                assert!(Instant::now() < end, "rule child did not start");
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        assert_error_at(output, "rule_failed", prefix);
        assert_eq!(snapshot(root), before);
    }
}

#[test]
fn diff_fails_closed_and_attributes_errors_to_the_correct_rule() {
    let root = fixture();
    let root = root.path();
    for (from, to, code, side) in [
        ("return require('secret')", "return 1", "rule_failed", "Old"),
        (RULE, "return require('secret')", "rule_failed", "New"),
        (
            RULE,
            "io.open('never-open-this.txt', 'w')",
            "rule_failed",
            "New",
        ),
        (RULE, "while true do end", "limit_exceeded", "New"),
        (RULE, "return 1", "invalid_result", "New"),
    ] {
        fs::write(root.join("rule.lua"), from).unwrap();
        fs::write(root.join("new.lua"), to).unwrap();
        let before = snapshot(root);
        assert_error_at(diff(root, true), code, &format!("{side} rule failed. "));
        assert_eq!(snapshot(root), before);
    }
    let human = diff(root, false);
    assert_eq!(human.status.code(), Some(1));
    assert!(human.stdout.is_empty());
    assert_eq!(human.stderr, b"Rule diff failed (invalid_result): New rule failed. The rule must return one allowed category or nothing.\n");
}

#[test]
fn hidden_rule_child_redacts_bad_arguments() {
    let root = tempfile::tempdir().unwrap();
    let output = watched(
        Command::new(MILTON)
            .current_dir(root.path())
            .args([milton::RULE_CHILD_COMMAND, "private-argument"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
        |_| {},
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert_eq!(
        output.stderr,
        b"Invalid __rule-child arguments. See 'milton __rule-child --help'.\n"
    );
}

#[test]
fn source_that_nests_too_deeply_is_an_invalid_rule() {
    let input = context("synthetic invoice").to_string();
    let rule = format!("return {}nil{}", "(".repeat(1024), ")".repeat(1024));
    assert_eq!(
        milton::preview_rule(Path::new(MILTON), &input, rule.as_bytes()),
        Err(milton::RuleError::InvalidRule)
    );
}

#[test]
fn rejects_bytecode_and_redacts_syntax_runtime_and_result_errors() {
    let root = fixture();
    let root = root.path();
    let bytecode = mlua::Lua::new()
        .load("return nil")
        .into_function()
        .unwrap()
        .dump(true);
    for (rule, code) in [
        (bytecode.as_slice(), "invalid_rule"),
        (b"return {='redact this secret'}", "invalid_rule"),
        (b"error(input.text .. ' and this secret')", "rule_failed"),
        (b"io.open('never-open-this.txt', 'w')", "rule_failed"),
        (b"return 'invoice', nil", "invalid_result"),
        (b"return 1", "invalid_result"),
        (b"return false", "invalid_result"),
        (b"return function() end", "invalid_result"),
        (
            b"return {version=2, category='invoice', generation=input.generation, occurrence_id=input.occurrence_id, sha256=input.sha256}",
            "invalid_result",
        ),
        (b"return 'unassigned'", "invalid_result"),
        (b"return ('a'):rep(33)", "invalid_result"),
    ] {
        fs::write(root.join("rule.lua"), rule).unwrap();
        let before = snapshot(root);
        assert_error(preview(root), code);
        assert_eq!(snapshot(root), before);
    }
    let human = run(root, &["--input", "input.json", "--rule", "rule.lua"]);
    assert!(!human.status.success());
    assert!(human.stdout.is_empty());
    assert_eq!(
        human.stderr,
        b"Rule preview failed (invalid_result): The rule must return one allowed category or nothing.\n"
    );
}

#[test]
fn refuses_missing_files_and_symlinks_in_either_path() {
    let root = fixture();
    let root = root.path();
    symlink("input.json", root.join("linked-input")).unwrap();
    symlink("rule.lua", root.join("linked-rule")).unwrap();
    symlink(".", root.join("linked-directory")).unwrap();
    for path in [
        "missing-input",
        "linked-input",
        "linked-directory/input.json",
    ] {
        assert_error(
            run(root, &["--input", path, "--rule", "rule.lua", "--json"]),
            "invalid_input",
        );
    }
    for path in ["missing-rule", "linked-rule", "linked-directory/rule.lua"] {
        assert_error(
            run(root, &["--input", "input.json", "--rule", path, "--json"]),
            "invalid_rule",
        );
    }
    assert!(!root.join("missing-input").exists());
    assert!(!root.join("missing-rule").exists());
}

#[test]
fn bounds_raw_files_and_validates_the_decoded_input_before_execution() {
    let root = fixture();
    let root = root.path();
    for (input, code) in [
        (vec![b' '; 400 * 1024 + 1], "limit_exceeded"),
        (b"{redacted}".to_vec(), "invalid_input"),
        (vec![0xff], "invalid_input"),
        (
            context(&"a".repeat(64 * 1024 + 1)).to_string().into_bytes(),
            "invalid_input",
        ),
    ] {
        fs::write(root.join("input.json"), input).unwrap();
        fs::write(root.join("rule.lua"), "error('rule must not run')").unwrap();
        assert_error(preview(root), code);
    }
    fs::write(
        root.join("input.json"),
        context(&"\0".repeat(64 * 1024)).to_string(),
    )
    .unwrap();
    fs::write(root.join("rule.lua"), " ".repeat(32 * 1024 + 1)).unwrap();
    assert_error(preview(root), "limit_exceeded");
    fs::write(
        root.join("rule.lua"),
        format!("{:32768}", "assert(#input.text == 65536)"),
    )
    .unwrap();
    assert!(report(&preview(root))["proposal"].is_null());
}
