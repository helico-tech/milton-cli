use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use rustix::process::Signal;
use serde_json::{Value, json};

const MILTON: &str = env!("CARGO_BIN_EXE_milton");
const RULE: &str = r#"if input.text:find("invoice", 1, true) then return "invoice" end"#;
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
    for key in ["input_revision", "rule_revision"] {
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
        json!({"error": {"code": code, "message": message}}),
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
    assert!(start.elapsed() >= Duration::from_secs(2));
}

#[test]
fn rule_child_stops_a_slow_pattern_without_the_preview_parent() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("payload");
    fs::write(&path, format!("{}\n{SLOW_PATTERN}", context("synthetic"))).unwrap();
    let mut child = Command::new(MILTON)
        .arg(milton::RULE_CHILD_COMMAND)
        .current_dir(root.path())
        .env_clear()
        .stdin(fs::File::open(path).unwrap())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(
                [Signal::XCPU.as_raw(), Signal::KILL.as_raw()]
                    .into_iter()
                    .any(|signal| status.signal() == Some(signal)),
                "expected CPU limit, got {status}"
            );
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("the rule child did not stop on its own");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn hidden_rule_child_redacts_bad_arguments() {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(MILTON)
        .current_dir(root.path())
        .args([milton::RULE_CHILD_COMMAND, "private-argument"])
        .output()
        .unwrap();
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
