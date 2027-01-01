use super::{IndexError, Result, WorkVersion, check_number, history, ready};
use crate::{
    baseline,
    index::{StoreMode, commit_checkpoint, mail_intake, reply, with_checked_store, with_store},
    storage,
};
use rusqlite::{OptionalExtension, TransactionBehavior};
use rustix::fs::{Stat, fstat};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

pub(in crate::index) const MIGRATION: &str = "
    ALTER TABLE work_versions ADD COLUMN case_name TEXT;
    CREATE TABLE work_evidence (
        sequence INTEGER PRIMARY KEY,
        number INTEGER NOT NULL,
        version INTEGER NOT NULL,
        linked INTEGER NOT NULL CHECK(linked IN (0,1)),
        path TEXT NOT NULL,
        size INTEGER NOT NULL CHECK(size>=0),
        sha256 TEXT NOT NULL CHECK(length(sha256)=64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
        recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
        FOREIGN KEY (number, version) REFERENCES work_versions(number, version)
    ) STRICT;
    CREATE INDEX work_evidence_item ON work_evidence(number, sha256, size, sequence);
    PRAGMA user_version=12;";

#[derive(Clone, Debug, Serialize)]
pub struct WorkEvidence {
    /// Archive-relative spelling at the time of the link, not a live location.
    pub path: String,
    pub size: i64,
    pub sha256: String,
    pub recorded_at: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkEvent {
    Version(WorkVersion),
    Linked(WorkEvidence),
    Unlinked(WorkEvidence),
}

#[derive(Debug, Serialize)]
pub struct EvidenceMessage {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Serialize)]
pub struct LinkedEvidence {
    #[serde(flatten)]
    pub file: WorkEvidence,
    pub messages: Vec<EvidenceMessage>,
}

#[derive(Debug, Serialize)]
pub struct WorkReport {
    pub history: Vec<WorkEvent>,
    pub evidence: Vec<LinkedEvidence>,
    pub replies: Vec<reply::ReplySummary>,
}

pub enum WorkEvidenceChange<'a> {
    Link(&'a Path),
    UnlinkFile(&'a Path),
    UnlinkSha256(&'a str),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkEvidenceStatus {
    Linked,
    Unlinked,
    AlreadyLinked,
    NotLinked,
}

#[derive(Debug, Serialize)]
pub struct WorkEvidenceUpdate {
    pub number: u32,
    pub changed: bool,
    pub status: WorkEvidenceStatus,
    /// Path as linked, or the selected file if its bytes were not linked.
    pub path: Option<String>,
    pub sha256: String,
}

/// Show version and evidence events in recording order and resolve current sources from completed imports.
pub fn show_work(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    number: u32,
) -> Result<WorkReport> {
    check_number(number)?;
    with_store(workspace, binding, state, false, |db, schema, _| {
        ready(schema)?;
        let mut events: Vec<_> = history(db, number)?
            .into_iter()
            .map(|item| (item.version, WorkEvent::Version(item)))
            .collect();
        let mut active = BTreeMap::new();
        let mut stmt = db.prepare(
            "SELECT version, linked, path, size, sha256, recorded_at
                                   FROM work_evidence WHERE number=? ORDER BY sequence",
        )?;
        for entry in stmt.query_map([number], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, bool>(1)?,
                WorkEvidence {
                    path: r.get(2)?,
                    size: r.get(3)?,
                    sha256: r.get(4)?,
                    recorded_at: r.get(5)?,
                },
            ))
        })? {
            let (version, linked, file) = entry?;
            let key = (file.size, file.sha256.clone());
            let event = if linked {
                active.insert(
                    key,
                    (
                        events.len(),
                        LinkedEvidence {
                            file: file.clone(),
                            messages: Vec::new(),
                        },
                    ),
                );
                WorkEvent::Linked(file)
            } else {
                active.remove(&key);
                WorkEvent::Unlinked(file)
            };
            events.push((version, event));
        }
        if !active.is_empty() {
            mail_intake::visit_completed(db, |message| {
                for (size, sha256) in std::iter::once((message.size, &message.sha256)).chain(
                    message.parts.iter().filter_map(|part| {
                        part.decoded
                            .as_ref()
                            .map(|bytes| (bytes.size, &bytes.sha256))
                    }),
                ) {
                    if let Some((_, entry)) = active.get_mut(&(size as i64, sha256.clone()))
                        && entry
                            .messages
                            .last()
                            .is_none_or(|last| last.sha256 != message.sha256)
                    {
                        entry.messages.push(EvidenceMessage {
                            path: format!("{}/message.eml", message.folder),
                            sha256: message.sha256.clone(),
                        });
                    }
                }
            })?;
        }
        let mut evidence: Vec<_> = active.into_values().collect();
        evidence.sort_unstable_by_key(|(sequence, _)| *sequence);
        // A version precedes its evidence events, which retain their sequence order on ties.
        events.sort_by_key(|(version, _)| *version);
        Ok(WorkReport {
            history: events.into_iter().map(|(_, event)| event).collect(),
            evidence: evidence.into_iter().map(|(_, file)| file).collect(),
            replies: if schema >= 13 {
                reply::summaries(db, Some(number), None)?
            } else {
                Vec::new()
            },
        })
    })
}

/// Append a link or unlink only when it changes the item's current evidence.
pub fn change_work_evidence(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    number: u32,
    change: WorkEvidenceChange<'_>,
) -> Result<WorkEvidenceUpdate> {
    check_number(number)?;
    with_checked_store(workspace, binding, state, StoreMode::Write, |db, schema, verified, recheck| {
        ready(schema)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: u32 = tx.query_one(
            "SELECT version FROM work_versions WHERE number=? ORDER BY version DESC LIMIT 1",
            [number], |r| r.get(0),
        ).optional()?.ok_or(IndexError::WorkNotFound)?;
        let linking = matches!(change, WorkEvidenceChange::Link(_));
        let (path, size, digest) = match change {
            WorkEvidenceChange::Link(path) | WorkEvidenceChange::UnlinkFile(path) => {
                let (path, size, digest) = observe(verified, path)?;
                (Some(path), Some(size), digest)
            }
            WorkEvidenceChange::UnlinkSha256(sha256) => {
                if !crate::preview::lower_hex(sha256, 64) {
                    return Err(IndexError::InvalidWorkDigest);
                }
                (None, None, sha256.to_owned())
            }
        };
        let existing: Option<(String, i64)> = tx.query_one(
            "SELECT path, size FROM work_evidence e
             WHERE number=?1 AND sha256=?2 AND (?3 IS NULL OR size=?3) AND linked=1
               AND NOT EXISTS (SELECT 1 FROM work_evidence newer
                               WHERE newer.number=e.number AND newer.sha256=e.sha256
                                 AND newer.size=e.size AND newer.sequence>e.sequence)",
            (number, &digest, size), |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        use WorkEvidenceStatus::*;
        let (status, path, record_size) = match (linking, existing) {
            (true, None) => (Linked, path, size),
            (true, Some((path, _))) => (AlreadyLinked, Some(path), None),
            (false, Some((path, size))) => (Unlinked, Some(path), Some(size)),
            (false, None) => (NotLinked, path, None),
        };
        if let Some(size) = record_size {
            tx.execute("INSERT INTO work_evidence(number,version,linked,path,size,sha256) VALUES (?,?,?,?,?,?)",
                       (number, version, linking, path.as_deref(), size, &digest))?;
            recheck()?;
            commit_checkpoint(tx, "work_evidence_commit")?;
        }
        Ok(WorkEvidenceUpdate { number, changed: record_size.is_some(), status, path, sha256: digest })
    }).map(|(value, _)| value)
}

pub(crate) fn observe(verified: &storage::Verified, path: &Path) -> Result<(String, i64, String)> {
    observe_file(verified, path, baseline::hash_file)
}

pub(crate) fn observe_file<T>(
    verified: &storage::Verified,
    path: &Path,
    read: impl FnOnce(&std::fs::File, &Stat) -> Option<T>,
) -> Result<(String, i64, T)> {
    let bad = IndexError::InvalidWorkFile;
    if !path
        .file_name()
        .and_then(|name| name.to_str())
        .zip(path.to_str())
        .is_some_and(|(name, full)| full.ends_with(name))
    {
        return Err(bad);
    }
    let path = path.to_str().ok_or(IndexError::InvalidWorkFile)?;
    let top = path
        .split('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if matches!(top.as_str(), ".milton-id" | ".milton-stage")
        || top.starts_with(".milton-mail-")
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(bad);
    }
    let observe_entry = || {
        verified
            .open_regular(path)
            .and_then(|file| Some((fstat(&file).ok()?, file)))
    };
    let (held, file) = observe_entry().ok_or(IndexError::InvalidWorkFile)?;
    let marker = storage::regular(&verified.archive, Path::new(".milton-id"))
        .and_then(|file| fstat(&file).ok())
        .ok_or(IndexError::InvalidWorkFile)?;
    if held.st_nlink != 1 || (held.st_dev, held.st_ino) == (marker.st_dev, marker.st_ino) {
        return Err(bad);
    }
    let value = read(&file, &held).ok_or(IndexError::InvalidWorkFile)?;
    if !baseline::unchanged(
        &held,
        &fstat(&file).map_err(|_| IndexError::InvalidWorkFile)?,
    ) {
        return Err(bad);
    }
    let (now, _) = observe_entry().ok_or(IndexError::InvalidWorkFile)?;
    if !baseline::unchanged(&held, &now) {
        return Err(bad);
    }
    Ok((path.to_owned(), held.st_size, value))
}
