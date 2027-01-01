use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use mlua::chunk::ChunkMode;
use mlua::{Function, HookTriggers, Lua, LuaOptions, MultiValue, StdLib, Table, Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::adapter::{AdapterError, Limits, run_bounded};
use crate::baseline::hex;
use crate::preview::{CANDIDATE_LIMIT, Context, INPUT_LIMIT, Preview, parse_context};
use crate::storage::explicit_file;

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RulePreview {
    pub rule_revision: String,
    pub runtime_revision: String,
    #[serde(flatten)]
    pub preview: Preview,
}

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
        f.write_str(self.code())
    }
}

impl std::error::Error for RuleError {}

const RULE_LIMIT: usize = 32 * 1024;
const MEMORY_LIMIT: usize = 4 * 1024 * 1024;
const INSTRUCTION_LIMIT: u32 = 100_000;
const CHILD_LIMITS: Limits = Limits {
    input: INPUT_LIMIT + 1 + RULE_LIMIT,
    stdout: CANDIDATE_LIMIT,
    stderr: 0,
    time: Duration::from_secs(1),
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
    let input = read_file(input, INPUT_LIMIT, InvalidInput)?;
    let input = std::str::from_utf8(&input).map_err(|_| InvalidInput)?;
    let source = read_file(rule, RULE_LIMIT, InvalidRule)?;
    preview_rule(executable, input, &source)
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
    if !executable.is_absolute() {
        return Err(RuleFailed);
    }
    // Canonical JSON escapes newlines; everything after the first LF is source.
    let mut payload = serde_json::to_vec(&context).map_err(|_| InvalidInput)?;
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
    let runtime_revision = hex(&Sha256::new()
        .chain_update(b"milton:rule-runtime:v1\0")
        .chain_update(include_bytes!("../Cargo.toml"))
        .chain_update([0])
        .chain_update(include_bytes!("../Cargo.lock"))
        .chain_update([0])
        .chain_update(include_bytes!("rules.rs"))
        .chain_update([0])
        .chain_update(include_bytes!("preview.rs"))
        .chain_update([0])
        .chain_update(include_bytes!("adapter.rs"))
        .finalize());
    Ok(RulePreview {
        rule_revision: hex(&Sha256::digest(rule)),
        runtime_revision,
        preview,
    })
}

#[doc(hidden)]
pub fn run_rule_child(input: impl Read, mut output: impl Write) -> io::Result<()> {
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
    match error {
        mlua::Error::MemoryError(_) | mlua::Error::StackError => LimitExceeded,
        mlua::Error::SyntaxError { .. } => InvalidRule,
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
    let env = environment(&lua, context).map_err(lua_error)?;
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
        .map_err(lua_error)?;
    candidate(chunk.call(()).map_err(lua_error)?)
}

fn environment(lua: &Lua, context: Context) -> mlua::Result<Table> {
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
    input.raw_set("generation", context.generation)?;
    input.raw_set("occurrence_id", context.occurrence_id)?;
    input.raw_set("sha256", context.sha256)?;
    input.raw_set("categories", lua.create_sequence_from(context.categories)?)?;
    input.raw_set("name", context.name)?;
    input.raw_set("text", context.text)?;
    env.raw_set("input", input)?;
    Ok(env)
}

fn candidate(mut values: MultiValue) -> Result<String, RuleError> {
    if values.len() > 1 {
        return Err(InvalidResult);
    }
    let table = match values.pop_front() {
        None | Some(Value::Nil) => return Ok(r#"{"version":2,"none":true}"#.into()),
        Some(Value::Table(table)) => table,
        Some(Value::String(s)) if s.as_bytes().len() > CANDIDATE_LIMIT => {
            return Err(LimitExceeded);
        }
        _ => return Err(InvalidResult),
    };
    let mut fields = serde_json::Map::new();
    let mut too_large = false;
    for pair in table.pairs::<Value, Value>() {
        let (Value::String(key), value) = pair.map_err(lua_error)? else {
            return Err(InvalidResult);
        };
        let key = key.to_str().map_err(|_| InvalidResult)?;
        let value = match (key.as_ref(), value) {
            ("version", Value::Integer(v)) => v.into(),
            ("none", Value::Boolean(v)) => v.into(),
            ("category" | "generation" | "occurrence_id" | "sha256", Value::String(v)) => {
                if v.as_bytes().len() > CANDIDATE_LIMIT {
                    too_large = true;
                    continue;
                }
                v.to_str().map_err(|_| InvalidResult)?.as_ref().into()
            }
            _ => return Err(InvalidResult),
        };
        fields.insert(key.as_ref().into(), value);
    }
    let json = serde_json::to_string(&fields).map_err(|_| InvalidResult)?;
    if too_large || json.len() > CANDIDATE_LIMIT {
        return Err(LimitExceeded);
    }
    Ok(json)
}
