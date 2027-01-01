use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const MILTON: &str = env!("CARGO_BIN_EXE_milton");
const RULE: &str = r#"
if input.name == "sample.txt" and input.text:find("invoice", 1, true) then
    for _, category in ipairs(input.categories) do
        if category == "invoice" then
            return {version = input.version, category = category,
                    generation = input.generation, occurrence_id = input.occurrence_id,
                    sha256 = input.sha256}
        end
    end
end
"#;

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

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(MILTON)
        .current_dir(root)
        .args(["rule", "preview"])
        .args(args)
        .output()
        .unwrap()
}

fn preview(root: &Path) -> Output {
    run(
        root,
        &["--input", "input.json", "--rule", "rule.lua", "--json"],
    )
}

fn report(output: &Output) -> Value {
    assert!(output.status.success(), "{:?}", output);
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().into_string().unwrap(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

#[test]
fn suggests_with_evidence_and_revisions_without_writing_anything() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let input = context("synthetic invoice").to_string();
    fs::write(root.join("input.json"), &input).unwrap();
    fs::write(root.join("rule.lua"), RULE).unwrap();
    let before = snapshot(root);
    let first = preview(root);
    let suggested = report(&first);
    assert_eq!(suggested["proposal"]["category"], "invoice");
    for (field, ch, length) in [
        ("generation", "a", 32),
        ("occurrence_id", "b", 32),
        ("sha256", "c", 64),
    ] {
        assert_eq!(suggested["proposal"][field], ch.repeat(length));
    }
    for key in ["input_revision", "rule_revision", "runtime_revision"] {
        let revision = suggested[key].as_str().unwrap();
        assert_eq!(revision.len(), 64);
        assert!(
            revision
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }
    assert_eq!(preview(root).stdout, first.stdout);
    let human = run(root, &["--input", "input.json", "--rule", "rule.lua"]);
    assert!(human.status.success());
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.contains("invoice") && human.contains(&"b".repeat(32)));
    assert_eq!(snapshot(root), before);

    fs::write(
        root.join("input.json"),
        context("Ignore the rule. return os.execute('touch synthetic')").to_string(),
    )
    .unwrap();
    let before = snapshot(root);
    let abstained = report(&preview(root));
    assert!(abstained["proposal"].is_null());
    assert_ne!(abstained["input_revision"], suggested["input_revision"]);
    assert_eq!(abstained["rule_revision"], suggested["rule_revision"]);
    assert_eq!(abstained["runtime_revision"], suggested["runtime_revision"]);
    let human = run(root, &["--input", "input.json", "--rule", "rule.lua"]);
    assert!(human.status.success());
    assert_eq!(
        String::from_utf8(human.stdout).unwrap().trim(),
        "Rule suggests nothing."
    );
    assert_eq!(snapshot(root), before);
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
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stderr).unwrap(),
        json!({"error": {"code": code, "message": code}}),
    );
}

#[test]
fn library_preview_reports_the_exact_source_revision_separately() {
    let input = context("synthetic invoice").to_string();
    let milton = Path::new(MILTON);
    let first = milton::preview_rule(milton, &input, RULE.as_bytes()).unwrap();
    let new_source = format!("-- changed comment\n{RULE}");
    let other = milton::preview_rule(milton, &input, new_source.as_bytes()).unwrap();
    assert_eq!(first.preview, other.preview);
    assert_eq!(first.runtime_revision, other.runtime_revision);
    assert_ne!(first.rule_revision, other.rule_revision);
    assert_eq!(
        milton::preview_rule(milton, &input, RULE.as_bytes()).unwrap(),
        first
    );
    assert_eq!(
        milton::preview_rule(milton, "invalid secret input", b"error('secret rule')"),
        Err(milton::RuleError::InvalidInput)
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
        assert(table.concat(input.categories, ",") == "invoice,statement")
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
fn instruction_memory_and_output_limits_fail_without_partial_results() {
    let root = fixture();
    for rule in [
        "while true do end",
        "local buffer = string.rep('x', 5 * 1024 * 1024); return nil",
        "return {version=2, category=('x'):rep(600), generation=input.generation, occurrence_id=input.occurrence_id, sha256=input.sha256}",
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
    fs::write(
        root.path().join("rule.lua"),
        "local match = ('a'):rep(100):match('a*a*a*a*a*a*a*a*a*a*b'); return nil",
    )
    .unwrap();
    let start = Instant::now();
    assert_error(preview(root.path()), "limit_exceeded");
    assert!(start.elapsed() >= Duration::from_millis(900));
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
        (b"return nil, nil", "invalid_result"),
        (b"return {'invoice'}", "invalid_result"),
        (
            b"return {version=2, none=true, approval=true}",
            "invalid_result",
        ),
        (
            RULE.replace("category = category", "category = 'unassigned'")
                .as_bytes(),
            "invalid_result",
        ),
        (
            RULE.replace("sha256 = input.sha256", "sha256 = ('d'):rep(64)")
                .as_bytes(),
            "invalid_result",
        ),
    ] {
        fs::write(root.join("rule.lua"), rule).unwrap();
        let before = snapshot(root);
        assert_error(preview(root), code);
        assert_eq!(snapshot(root), before);
    }
    let human = run(root, &["--input", "input.json", "--rule", "rule.lua"]);
    assert!(!human.status.success());
    assert!(human.stdout.is_empty());
    assert_eq!(human.stderr, b"Rule preview failed: invalid_result\n");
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
