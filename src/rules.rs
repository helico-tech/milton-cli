use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use mlua::chunk::ChunkMode;
use mlua::{Function, HookTriggers, Lua, LuaOptions, MultiValue, StdLib, Table, Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::adapter::{AdapterError, Limits, run_bounded};
use crate::baseline::hex;
use crate::preview::{
    CANDIDATE_LIMIT, CATEGORY_LIMIT, Candidate, Context, INPUT_LIMIT, Preview, parse_context,
};
use crate::storage::explicit_file;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RulePreview {
    pub rule_revision: String,
    pub runtime_revision: String,
    #[serde(flatten)]
    pub preview: Preview,
}

impl RulePreview {
    pub fn category(&self) -> Option<&str> {
        self.preview.proposal.as_ref().map(|p| p.category.as_str())
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RuleDiff {
    pub kind: RuleChange,
    pub from: RulePreview,
    pub to: RulePreview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleChange {
    Unchanged,
    Added,
    Removed,
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleDiffError {
    Input(RuleError),
    Old(RuleError),
    New(RuleError),
}

impl RuleDiffError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Input(error) | Self::Old(error) | Self::New(error) => error.code(),
        }
    }
}

impl std::fmt::Display for RuleDiffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Input(error) => write!(f, "{error}"),
            Self::Old(error) => write!(f, "Old rule failed. {error}"),
            Self::New(error) => write!(f, "New rule failed. {error}"),
        }
    }
}

impl std::error::Error for RuleDiffError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleError {
    InvalidInput,
    InvalidRule,
    RuleFailed,
    LimitExceeded,
    InvalidResult,
}

use RuleError::*;

impl RuleError {
    pub fn code(&self) -> &'static str {
        match self {
            InvalidInput => "invalid_input",
            InvalidRule => "invalid_rule",
            RuleFailed => "rule_failed",
            LimitExceeded => "limit_exceeded",
            InvalidResult => "invalid_result",
        }
    }
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            InvalidInput => "The observation could not be read or is not valid.",
            InvalidRule => "The rule could not be read or is not valid Lua source.",
            RuleFailed => "The rule could not be run successfully.",
            LimitExceeded => {
                "The rule used too much time, memory or steps, or the input, rule or result was too large."
            }
            InvalidResult => "The rule must return one allowed category or nothing.",
        })
    }
}

impl std::error::Error for RuleError {}

// Update this by hand when the bundled Lua, offered functions or limits change.
const RUNTIME_REVISION: &str = "lua-5.5.1-rules-3";
const RULE_LIMIT: usize = 32 * 1024;
const MEMORY_LIMIT: usize = 4 * 1024 * 1024;
const INSTRUCTION_LIMIT: u32 = 5_000_000;
const CHILD_LIMITS: Limits = Limits {
    input: INPUT_LIMIT + 1 + RULE_LIMIT,
    stdout: CANDIDATE_LIMIT,
    stderr: Some(0),
    time: Duration::from_secs(5),
};

#[doc(hidden)]
pub const RULE_CHILD_COMMAND: &str = "__rule-child";

/// Read two explicit single-link UTF-8 files without following symlinks.
/// `executable` must be the absolute path to this trusted build of Milton.
pub fn preview_rule_files(
    executable: &Path,
    input: &Path,
    rule: &Path,
) -> Result<RulePreview, RuleError> {
    preview_rule_file(executable, &read_context(input)?, rule)
}

/// Compare two explicit owner-written rules for one observation. Each evaluation
/// uses a fresh child of the same absolute, trusted Milton executable.
/// On any error, return no previews and do not retry.
pub fn diff_rule_files(
    executable: &Path,
    input: &Path,
    from: &Path,
    to: &Path,
) -> Result<RuleDiff, RuleDiffError> {
    let context = read_context(input).map_err(RuleDiffError::Input)?;
    let from = preview_rule_file(executable, &context, from).map_err(RuleDiffError::Old)?;
    let to = preview_rule_file(executable, &context, to).map_err(RuleDiffError::New)?;
    let kind = match (from.category(), to.category()) {
        (old, new) if old == new => RuleChange::Unchanged,
        (None, Some(_)) => RuleChange::Added,
        (Some(_), None) => RuleChange::Removed,
        _ => RuleChange::Changed,
    };
    Ok(RuleDiff { kind, from, to })
}

fn read_context(path: &Path) -> Result<Context, RuleError> {
    let bytes = read_file(path, INPUT_LIMIT, InvalidInput)?;
    let input = std::str::from_utf8(&bytes).map_err(|_| InvalidInput)?;
    parse_context(input).map_err(|_| InvalidInput)
}

pub(crate) fn preview_rule_file(
    executable: &Path,
    context: &Context,
    rule: &Path,
) -> Result<RulePreview, RuleError> {
    let source = read_file(rule, RULE_LIMIT, InvalidRule)?;
    evaluate_rule(executable, context, &source)
}

fn read_file(path: &Path, limit: usize, invalid: RuleError) -> Result<Vec<u8>, RuleError> {
    let file = explicit_file(path, None).ok_or(invalid)?;
    read_up_to(file, limit, invalid)
}

fn read_up_to(reader: impl Read, limit: usize, invalid: RuleError) -> Result<Vec<u8>, RuleError> {
    let mut bytes = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid)?;
    if bytes.len() > limit {
        return Err(LimitExceeded);
    }
    Ok(bytes)
}

/// Preview one owner-written rule in a fresh child of the given absolute Milton
/// executable. Use only a trusted build matching this library; this is not a sandbox.
pub fn preview_rule(executable: &Path, input: &str, rule: &[u8]) -> Result<RulePreview, RuleError> {
    if input.len() > INPUT_LIMIT || rule.len() > RULE_LIMIT {
        return Err(LimitExceeded);
    }
    let context = parse_context(input).map_err(|_| InvalidInput)?;
    evaluate_rule(executable, &context, rule)
}

fn evaluate_rule(
    executable: &Path,
    context: &Context,
    rule: &[u8],
) -> Result<RulePreview, RuleError> {
    if !executable.is_absolute() {
        return Err(RuleFailed);
    }
    // Canonical JSON escapes newlines; everything after the first LF is source.
    let mut payload = serde_json::to_vec(context).map_err(|_| InvalidInput)?;
    payload.push(b'\n');
    payload.extend_from_slice(rule);
    let mut command = Command::new(executable);
    command.arg(RULE_CHILD_COMMAND).env_clear().current_dir("/");
    let output =
        run_bounded(command, &payload, &CHILD_LIMITS, &mut false).map_err(|error| match error {
            AdapterError::Timeout
            | AdapterError::InputLimit
            | AdapterError::StdoutLimit
            | AdapterError::StderrLimit => LimitExceeded,
            _ => RuleFailed,
        })?;
    if output.starts_with('"') {
        return Err(serde_json::from_str(&output).unwrap_or(RuleFailed));
    }
    let preview = context.preview(&output).map_err(|_| InvalidResult)?;
    Ok(RulePreview {
        rule_revision: hex(&Sha256::digest(rule)),
        runtime_revision: if context.version == 2 {
            RUNTIME_REVISION
        } else {
            "lua-5.5.1-rules-4"
        }
        .into(),
        preview,
    })
}

unsafe extern "C" {
    fn _exit(status: std::ffi::c_int) -> !;
}

/// Only call in the rule child: its watchdog can terminate the calling process.
#[doc(hidden)]
pub fn run_rule_child(input: impl Read, mut output: impl Write) -> io::Result<()> {
    // Stop native work even if the parent is no longer there to enforce its deadline.
    let deadline = Instant::now() + CHILD_LIMITS.time + Duration::from_secs(1);
    thread::Builder::new().spawn(move || {
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
        // SAFETY: POSIX _exit terminates all threads without flushing buffers or running handlers.
        unsafe { _exit(1) }
    })?;
    let result = read_up_to(input, CHILD_LIMITS.input, InvalidInput).and_then(|bytes| {
        let split = bytes.iter().position(|&b| b == b'\n').ok_or(InvalidInput)?;
        let input = std::str::from_utf8(&bytes[..split]).map_err(|_| InvalidInput)?;
        let context = parse_context(input).map_err(|_| InvalidInput)?;
        let source = &bytes[split + 1..];
        if source.len() > RULE_LIMIT {
            return Err(LimitExceeded);
        }
        evaluate(
            context,
            std::str::from_utf8(source).map_err(|_| InvalidRule)?,
        )
    });
    match result {
        Ok(candidate) => output.write_all(candidate.as_bytes()),
        Err(error) => serde_json::to_writer(&mut output, &error).map_err(io::Error::other),
    }?;
    output.flush()
}

fn lua_error(error: mlua::Error) -> RuleError {
    match error.chain().last().and_then(|cause| cause.downcast_ref()) {
        Some(mlua::Error::MemoryError(_) | mlua::Error::StackError) => LimitExceeded,
        _ if error.downcast_ref::<RuleError>() == Some(&LimitExceeded) => LimitExceeded,
        _ => RuleFailed,
    }
}

fn evaluate(context: Context, source: &str) -> Result<String, RuleError> {
    let lua = Lua::new_with(
        StdLib::STRING | StdLib::TABLE | StdLib::MATH,
        LuaOptions::default(),
    )
    .map_err(lua_error)?;
    lua.set_memory_limit(MEMORY_LIMIT).map_err(lua_error)?;
    let env = environment(&lua, &context).map_err(lua_error)?;
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(INSTRUCTION_LIMIT),
        |_, _| Err(mlua::Error::external(LimitExceeded)),
    )
    .map_err(lua_error)?;
    let chunk = lua
        .load(source)
        .set_mode(ChunkMode::Text)
        .set_environment(env)
        .into_function()
        .map_err(|error| match error {
            mlua::Error::MemoryError(_) => LimitExceeded,
            _ => InvalidRule,
        })?;
    let mut values: MultiValue = chunk.call(()).map_err(lua_error)?;
    if values.len() > 1 {
        return Err(InvalidResult);
    }
    let candidate = match values.pop_front() {
        None | Some(Value::Nil) => Candidate::Abstain {
            version: context.version,
            none: true,
        },
        Some(Value::String(s)) => {
            let len = s.as_bytes().len();
            if len > CANDIDATE_LIMIT {
                return Err(LimitExceeded);
            }
            if !(1..=CATEGORY_LIMIT).contains(&len) {
                return Err(InvalidResult);
            }
            Candidate::Suggest {
                version: context.version,
                category: s.to_str().map_err(|_| InvalidResult)?.to_owned(),
                generation: context.generation,
                occurrence_id: context.occurrence_id,
                sha256: context.sha256,
            }
        }
        _ => return Err(InvalidResult),
    };
    serde_json::to_string(&candidate).map_err(|_| InvalidResult)
}

fn environment(lua: &Lua, context: &Context) -> mlua::Result<Table> {
    let globals = lua.globals();
    let env = lua.create_table()?;
    for key in ["assert", "error", "ipairs", "select", "tonumber", "type"] {
        env.raw_set(key, globals.raw_get::<Value>(key)?)?;
    }
    env.raw_set(
        "tostring",
        lua.create_function(|lua, value: Value| {
            // Lua's default tostring reveals addresses for non-scalars.
            match value {
                Value::Nil
                | Value::Boolean(_)
                | Value::Integer(_)
                | Value::Number(_)
                | Value::String(_) => lua
                    .globals()
                    .raw_get::<Function>("tostring")?
                    .call::<Value>(value),
                _ => Err(mlua::Error::runtime("scalar required")),
            }
        })?,
    )?;
    // Trim the real string table so that the same restrictions apply to methods.
    let string = globals.raw_get::<Table>("string")?;
    for key in ["dump", "format", "pack", "packsize", "unpack"] {
        string.raw_set(key, Value::Nil)?;
    }
    env.raw_set("string", string)?;
    let table = globals.raw_get::<Table>("table")?;
    // Lua can choose a random pivot when sorting.
    table.raw_set("sort", Value::Nil)?;
    env.raw_set("table", table)?;
    let math = lua.create_table()?;
    let std_math = globals.raw_get::<Table>("math")?;
    for key in [
        "abs",
        "ceil",
        "floor",
        "max",
        "maxinteger",
        "min",
        "mininteger",
        "modf",
        "tointeger",
        "type",
        "ult",
    ] {
        math.raw_set(key, std_math.raw_get::<Value>(key)?)?;
    }
    env.raw_set("math", math)?;

    let input = lua.create_table()?;
    input.raw_set("version", context.version)?;
    input.raw_set("generation", context.generation.as_str())?;
    input.raw_set("occurrence_id", context.occurrence_id.as_str())?;
    input.raw_set("sha256", context.sha256.as_str())?;
    input.raw_set(
        "categories",
        lua.create_sequence_from(context.categories.iter().map(String::as_str))?,
    )?;
    input.raw_set("name", context.name.as_str())?;
    input.raw_set("text", context.text())?;
    if context.version == 3 {
        input.raw_set("notes", context.notes())?;
    }
    env.raw_set("input", input)?;
    Ok(env)
}
