use super::{IndexError, Result, StoreMode, commit_checkpoint, with_checked_store, with_store};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior};
use serde::Serialize;
use std::{path::Path, str::FromStr};
use unicode_normalization::UnicodeNormalization;

mod evidence;
pub(super) use evidence::MIGRATION as CASE_EVIDENCE_MIGRATION;
pub use evidence::*;

pub(super) const MIGRATION: &str = "
    CREATE TABLE work_versions (
        number INTEGER NOT NULL CHECK(number BETWEEN 1 AND 4294967295),
        version INTEGER NOT NULL CHECK(version BETWEEN 1 AND 4294967295),
        kind TEXT NOT NULL CHECK(kind IN ('task','expectation','obligation')),
        state TEXT NOT NULL CHECK(state IN ('open','done','dropped')),
        title TEXT NOT NULL,
        party TEXT CHECK(party IS NOT NULL OR kind='task'),
        due TEXT,
        note TEXT,
        recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
        PRIMARY KEY (number, version)
    ) STRICT, WITHOUT ROWID;
    PRAGMA user_version=11;";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkKind {
    Task,
    Expectation,
    Obligation,
}

impl WorkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Expectation => "expectation",
            Self::Obligation => "obligation",
        }
    }
}

impl FromStr for WorkKind {
    type Err = IndexError;

    fn from_str(text: &str) -> Result<Self> {
        match text {
            "task" => Ok(Self::Task),
            "expectation" => Ok(Self::Expectation),
            "obligation" => Ok(Self::Obligation),
            _ => Err(IndexError::InvalidWorkKind),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkState {
    Open,
    Done,
    Dropped,
}

impl WorkState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
            Self::Dropped => "dropped",
        }
    }
}

/// A Gregorian calendar date in YYYY-MM-DD form, with no time or time zone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct DueDate(String);

impl DueDate {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for DueDate {
    type Err = IndexError;

    fn from_str(text: &str) -> Result<Self> {
        let invalid = IndexError::InvalidWorkDate;
        let bytes = text.as_bytes();
        if bytes.len() != 10
            || !bytes.iter().enumerate().all(|(i, b)| match i {
                4 | 7 => *b == b'-',
                _ => b.is_ascii_digit(),
            })
        {
            return Err(invalid);
        }
        let year: u32 = text[..4].parse().map_err(|_| IndexError::InvalidWorkDate)?;
        let month: u8 = text[5..7]
            .parse()
            .map_err(|_| IndexError::InvalidWorkDate)?;
        let day: u8 = text[8..].parse().map_err(|_| IndexError::InvalidWorkDate)?;
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            _ => 0,
        };
        if year == 0 || day == 0 || day > days {
            return Err(invalid);
        }
        Ok(Self(text.into()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorkVersion {
    pub number: u32,
    pub version: u32,
    pub kind: WorkKind,
    pub state: WorkState,
    pub title: String,
    pub party: Option<String>,
    pub case: Option<String>,
    pub due: Option<DueDate>,
    /// A note belongs to this change, not to the current item fields.
    pub note: Option<String>,
    pub recorded_at: String,
}

#[derive(Debug, Serialize)]
pub struct WorkUpdate {
    pub changed: bool,
    pub item: WorkVersion,
}

pub struct WorkDraft<'a> {
    pub kind: WorkKind,
    pub title: &'a str,
    pub party: Option<&'a str>,
    pub due: Option<DueDate>,
    pub case: Option<&'a str>,
}

/// Leave a field alone with `None`; clear an optional field with `Some(None)`.
#[derive(Default)]
pub struct WorkEdit<'a> {
    pub title: Option<&'a str>,
    pub party: Option<Option<&'a str>>,
    pub case: Option<Option<&'a str>>,
    pub due: Option<Option<DueDate>>,
}

pub enum WorkChange<'a> {
    Edit(WorkEdit<'a>),
    SetState {
        state: WorkState,
        note: Option<&'a str>,
    },
}

const ROW: &str = "number, version, kind, state, title, party, due, note, recorded_at, case_name";

fn row(r: &Row<'_>) -> rusqlite::Result<WorkVersion> {
    let bad = |_| rusqlite::Error::InvalidQuery;
    Ok(WorkVersion {
        number: r.get(0)?,
        version: r.get(1)?,
        kind: r.get::<_, String>(2)?.parse().map_err(bad)?,
        state: match r.get::<_, String>(3)?.as_str() {
            "open" => WorkState::Open,
            "done" => WorkState::Done,
            "dropped" => WorkState::Dropped,
            _ => return Err(rusqlite::Error::InvalidQuery),
        },
        title: r.get(4)?,
        party: r.get(5)?,
        due: r
            .get::<_, Option<String>>(6)?
            .map(|date| date.parse())
            .transpose()
            .map_err(bad)?,
        note: r.get(7)?,
        recorded_at: r.get(8)?,
        case: r.get(9)?,
    })
}

fn text(value: &str) -> Result<String> {
    const LIMIT: usize = 1024;
    if value.chars().any(|c| c.is_control() || matches!(c,
        '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}'
    )) {
        return Err(IndexError::InvalidWorkText);
    }
    let trimmed = value.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '\u{200b}' | '\u{2060}' | '\u{feff}')
    });
    let normalized: String = trimmed.nfc().take(LIMIT + 1).collect();
    if normalized.is_empty() || normalized.len() > LIMIT {
        return Err(IndexError::InvalidWorkText);
    }
    Ok(normalized)
}

fn require_party(kind: WorkKind, party: &Option<String>) -> Result<()> {
    if kind != WorkKind::Task && party.is_none() {
        return Err(IndexError::WorkPartyRequired);
    }
    Ok(())
}

fn ready(version: u32) -> Result<()> {
    if version < 12 {
        return Err(IndexError::NotRefreshed);
    }
    Ok(())
}

fn check_number(number: u32) -> Result<()> {
    if number == 0 {
        return Err(IndexError::InvalidWorkNumber);
    }
    Ok(())
}

fn write(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    change: impl FnOnce(&Connection) -> Result<WorkUpdate>,
) -> Result<WorkUpdate> {
    // These records don't depend on the snapshot or on unfinished archive operations.
    with_checked_store(
        workspace,
        binding,
        state,
        StoreMode::Write,
        |db, version, _, recheck| {
            ready(version)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let update = change(&tx)?;
            if update.changed {
                recheck()?;
                commit_checkpoint(tx, "work_commit")?;
            }
            Ok(update)
        },
    )
    .map(|(value, _)| value)
}

fn insert(db: &Connection, mut item: WorkVersion) -> Result<WorkUpdate> {
    require_party(item.kind, &item.party)?;
    item.recorded_at = db.query_one(
        "INSERT INTO work_versions(number,version,kind,state,title,party,due,note,case_name)
         VALUES (?,?,?,?,?,?,?,?,?) RETURNING recorded_at",
        (
            item.number,
            item.version,
            item.kind.as_str(),
            item.state.as_str(),
            &item.title,
            item.party.as_deref(),
            item.due.as_ref().map(DueDate::as_str),
            item.note.as_deref(),
            item.case.as_deref(),
        ),
        |r| r.get(0),
    )?;
    Ok(WorkUpdate {
        changed: true,
        item,
    })
}

/// Record a new open item and assign its permanent number.
pub fn add_work(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    kind: WorkKind,
    title: &str,
    party: Option<&str>,
    due: Option<DueDate>,
) -> Result<WorkUpdate> {
    record_work(
        workspace,
        binding,
        state,
        WorkDraft {
            kind,
            title,
            party,
            due,
            case: None,
        },
    )
}

/// Record a new open item, optionally grouped in a named case.
pub fn record_work(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    draft: WorkDraft<'_>,
) -> Result<WorkUpdate> {
    let WorkDraft {
        kind,
        title,
        party,
        due,
        case,
    } = draft;
    let title = text(title)?;
    let party = party.map(text).transpose()?;
    let case = case.map(text).transpose()?;
    write(workspace, binding, state, |db| {
        let previous: u32 = db.query_one(
            "SELECT coalesce(max(number),0) FROM work_versions",
            [],
            |r| r.get(0),
        )?;
        insert(
            db,
            WorkVersion {
                number: previous.checked_add(1).ok_or(IndexError::WorkLimit)?,
                version: 1,
                kind,
                state: WorkState::Open,
                title,
                party,
                case,
                due,
                note: None,
                recorded_at: String::new(),
            },
        )
    })
}

/// List current versions, with dated items first and number breaking date ties.
pub fn list_work(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    all: bool,
) -> Result<Vec<WorkVersion>> {
    list_work_in_case(workspace, binding, state, all, None)
}

/// List current versions, optionally restricted to an exact normalized case name.
pub fn list_work_in_case(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    all: bool,
    case: Option<&str>,
) -> Result<Vec<WorkVersion>> {
    let case = case.map(text).transpose()?;
    with_store(workspace, binding, state, false, |db, version, _| {
        ready(version)?;
        let mut stmt = db.prepare(&format!(
            "SELECT {ROW} FROM work_versions w WHERE (?1 OR w.state='open')
             AND (?2 IS NULL OR w.case_name=?2)
             AND NOT EXISTS (SELECT 1 FROM work_versions newer
                             WHERE newer.number=w.number AND newer.version>w.version)
             ORDER BY due IS NULL, due, number"
        ))?;
        Ok(stmt
            .query_map((all, case.as_deref()), row)?
            .collect::<rusqlite::Result<_>>()?)
    })
}

/// Read every version of one item in recording order, current version last.
pub fn show_work(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    number: u32,
) -> Result<Vec<WorkVersion>> {
    check_number(number)?;
    with_store(workspace, binding, state, false, |db, version, _| {
        ready(version)?;
        history(db, number)
    })
}

fn history(db: &Connection, number: u32) -> Result<Vec<WorkVersion>> {
    let mut stmt = db.prepare(&format!(
        "SELECT {ROW} FROM work_versions WHERE number=? ORDER BY version"
    ))?;
    let history: Vec<_> = stmt
        .query_map([number], row)?
        .collect::<rusqlite::Result<_>>()?;
    if history.is_empty() {
        return Err(IndexError::WorkNotFound);
    }
    Ok(history)
}

/// Append a new version only if a field or state changes or a note is new.
pub fn change_work(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    number: u32,
    change: WorkChange<'_>,
) -> Result<WorkUpdate> {
    check_number(number)?;
    write(workspace, binding, state, |db| {
        let mut item = db
            .query_one(
                &format!(
                    "SELECT {ROW} FROM work_versions WHERE number=? ORDER BY version DESC LIMIT 1"
                ),
                [number],
                row,
            )
            .optional()?
            .ok_or(IndexError::WorkNotFound)?;
        let prior = item.clone();
        let note = match change {
            WorkChange::Edit(edit) => {
                if let Some(title) = edit.title {
                    item.title = text(title)?;
                }
                if let Some(party) = edit.party {
                    item.party = party.map(text).transpose()?;
                }
                if let Some(case) = edit.case {
                    item.case = case.map(text).transpose()?;
                }
                if let Some(due) = edit.due {
                    item.due = due;
                }
                None
            }
            WorkChange::SetState { state, note } => {
                item.state = state;
                note.map(text).transpose()?
            }
        };
        // A new note is worth a version, even if the item itself stays the same.
        if item == prior && (note.is_none() || note == prior.note) {
            return Ok(WorkUpdate {
                changed: false,
                item,
            });
        }
        item.version = item.version.checked_add(1).ok_or(IndexError::WorkLimit)?;
        item.note = note;
        insert(db, item)
    })
}
