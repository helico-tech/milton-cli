use super::{
    IndexError::{self, *},
    Result, StoreMode, commit_checkpoint, filing, private, with_checked_store, with_store,
};
use crate::{
    MailBytes, MailDisposition, MailInspection, MailProblem, baseline, inventory, mail, preview,
    storage,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use rustix::fs::fstat;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::Path,
};

mod archive;
mod fetch;
mod names;
use archive::{Locations, checkpoint};
pub use fetch::*;

pub(super) const MIGRATION: &str = "
    CREATE TABLE mail_imports (
        sequence INTEGER PRIMARY KEY,
        sha256 TEXT NOT NULL,
        folder TEXT NOT NULL,
        token TEXT NOT NULL,
        outcome TEXT NOT NULL CHECK(outcome IN ('pending','completed','cancelled')),
        evidence TEXT NOT NULL
    ) STRICT;
    CREATE UNIQUE INDEX mail_one_pending ON mail_imports(outcome) WHERE outcome='pending';
    CREATE UNIQUE INDEX mail_active_message ON mail_imports(sha256) WHERE outcome<>'cancelled';
    CREATE UNIQUE INDEX mail_active_folder ON mail_imports(folder) WHERE outcome<>'cancelled';
    PRAGMA user_version=10;";

#[derive(Debug, Serialize)]
pub struct MailImport {
    pub status: MailImportStatus,
    pub message: ImportedMessage,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailImportStatus {
    Imported,
    AlreadyImported,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ImportedMessage {
    pub sha256: String,
    pub size: usize,
    /// Archive-relative location at import, not a live location after filing.
    pub folder: String,
    pub parts: Vec<ImportedPart>,
    pub problems: Vec<MailProblem>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ImportedPart {
    pub position: Vec<usize>,
    pub name: Option<String>,
    pub decoded: Option<MailBytes>,
    pub action: MailPartAction,
    /// Where the attachment was saved or found when imported.
    pub path: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailPartAction {
    Saved,
    Reused,
    Inline,
    Forwarded,
    Damaged,
    Embedded,
}

#[derive(Debug, Serialize)]
pub struct MailListing {
    pub messages: Vec<ListedMail>,
    pub attachments: Vec<MailSources>,
}

#[derive(Debug, Serialize)]
pub struct ListedMail {
    pub state: MailState,
    #[serde(flatten)]
    pub message: ImportedMessage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailState {
    Pending,
    Published,
    Conflict,
    Imported,
    Cancelled,
}

#[derive(Debug, Serialize)]
pub struct MailSources {
    pub sha256: String,
    /// Empty attachments are not deduplicated and are distinguished by path at import.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Each source message SHA-256, once, in import order.
    pub messages: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MailCancellation {
    Cancelled { sha256: String },
    NothingPending,
}

struct Record {
    sequence: i64,
    token: String,
    outcome: String,
    message: ImportedMessage,
}

const ROW: &str = "sequence, sha256, folder, token, outcome, evidence";
type Evidence<'a> = BTreeMap<&'a str, (usize, &'a str)>;
type Payloads = BTreeMap<Vec<usize>, Vec<u8>>;

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Record> {
    let evidence: String = r.get(5)?;
    let message: ImportedMessage = serde_json::from_str(&evidence).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(error))
    })?;
    let token: String = r.get(3)?;
    if message.sha256 != r.get::<_, String>(1)?
        || message.folder != r.get::<_, String>(2)?
        || !preview::lower_hex(&message.sha256, 64)
        || !preview::lower_hex(&token, 32)
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(Record {
        sequence: r.get(0)?,
        token,
        outcome: r.get(4)?,
        message,
    })
}

fn stage_name(record: &Record) -> String {
    format!(".milton-mail-{}-{}", record.message.sha256, record.token)
}

// A filesystem alias can point at the pending stage without using its reserved spelling.
pub(super) fn check_evidence_path(
    db: &Connection,
    v: &storage::Verified,
    path: &str,
) -> Result<()> {
    use rustix::{
        fs::{AtFlags, statat},
        io::Errno,
    };
    if let Some((top, _)) = path.split_once('/')
        && let Some(record) = pending(db)?
    {
        let staged = match statat(&v.archive, stage_name(&record), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(Errno::NOENT) => return Ok(()),
            Err(_) => return Err(MailInProgress),
        };
        let selected =
            statat(&v.archive, top, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| MailInProgress)?;
        if (staged.st_dev, staged.st_ino) == (selected.st_dev, selected.st_ino) {
            return Err(MailInProgress);
        }
    }
    Ok(())
}

fn pending(db: &Connection) -> Result<Option<Record>> {
    Ok(db
        .query_one(
            &format!("SELECT {ROW} FROM mail_imports WHERE outcome='pending'"),
            [],
            row,
        )
        .optional()?)
}

pub(super) fn require_no_pending(db: &Connection, version: u32) -> Result<()> {
    if version >= 10
        && db
            .prepare("SELECT 1 FROM mail_imports WHERE outcome='pending'")?
            .exists([])?
    {
        return Err(MailInProgress);
    }
    Ok(())
}

fn require_mail(version: u32) -> Result<()> {
    if version < 10 {
        return Err(NotRefreshed);
    }
    Ok(())
}

fn writer<T>(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    op: impl FnOnce(&mut Connection, &storage::Verified, &dyn Fn() -> Result<()>) -> Result<T>,
) -> Result<T> {
    with_checked_store(
        workspace,
        binding,
        state,
        StoreMode::Write,
        |db, version, v, recheck| {
            require_mail(version)?;
            filing::require_no_unfinished(db, version)?;
            op(db, v, recheck)
        },
    )
    .map(|(value, _)| value)
}

/// Save one explicit EML file, or finish a published import using its archived bytes.
pub fn import_mail(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    file: &Path,
) -> Result<MailImport> {
    writer(workspace, binding, state, |db, v, recheck| {
        let raw = mail::read_mail(file, Some(&v.archive))?;
        import_bytes(db, v, recheck, raw.as_deref())
    })
}

fn import_bytes(
    db: &mut Connection,
    v: &storage::Verified,
    recheck: &dyn Fn() -> Result<()>,
    raw: Option<&[u8]>,
) -> Result<MailImport> {
    use MailImportStatus::*;
    let pending = pending(db)?;
    let digest = raw.map(MailBytes::of);
    if let Some(record) = &pending {
        if digest
            .as_ref()
            .is_some_and(|digest| digest.sha256 != record.message.sha256)
        {
            return Err(MailInProgress);
        }
        let locations = Locations::new(v, record)?;
        let expected = record.message.expected()?;
        if locations.published(&expected)? {
            locations.sync_publication()?;
            recheck()?;
            if !locations.published(&expected)? {
                return Err(MailConflict);
            }
            return complete(db, pending.unwrap());
        }
    } else {
        let digest = digest.ok_or(mail::MailError::InvalidFile)?;
        if let Some(record) = db
            .query_one(
                &format!("SELECT {ROW} FROM mail_imports WHERE sha256=? AND outcome='completed'"),
                [&digest.sha256],
                row,
            )
            .optional()?
        {
            return Ok(MailImport {
                status: AlreadyImported,
                message: record.message,
            });
        }
    }
    let raw = raw.ok_or(MailInProgress)?;

    // A retry uses the recorded decision, even if the selection policy has changed.
    let prior_files = pending.as_ref().map(|record| {
        record
            .message
            .parts
            .iter()
            .filter(|part| part.action == MailPartAction::Saved)
            .map(|part| part.position.as_slice())
            .collect::<BTreeSet<_>>()
    });
    let mut payloads = Payloads::new();
    let mut inline_images = BTreeSet::new();
    let inspection = mail::inspect_bytes(raw, &mut |position, bytes, selection| {
        if prior_files
            .as_ref()
            .map_or(matches!(selection, mail::Separation::File), |files| {
                files.contains(position)
            })
        {
            payloads.insert(position.to_vec(), bytes.to_vec());
        } else if matches!(selection, mail::Separation::InlineImage) {
            inline_images.insert(position.to_vec());
        }
    })?;
    let record = match pending {
        Some(record) => record,
        None => {
            let message = plan(v, inspection, &payloads, &inline_images)?;
            // Folder names end in these eight digits, so only equal ones can clash.
            let mut folders = db.prepare(
                "SELECT folder FROM mail_imports \
                 WHERE substr(sha256,1,8)=? AND outcome<>'cancelled'",
            )?;
            for folder in
                folders.query_map([&message.sha256[..8]], |row| row.get::<_, String>(0))?
            {
                if names::key(&folder?) == names::key(&message.folder) {
                    return Err(MailNameCollision);
                }
            }
            drop(folders);
            start(db, v, message, recheck)?
        }
    };
    let locations = Locations::new(v, &record)?;
    record.message.verify_reused(v)?;
    let expected = record.message.expected()?;
    let mut files = BTreeMap::from([("message.eml", raw)]);
    for part in &record.message.parts {
        if part.action == MailPartAction::Saved {
            files.insert(
                record.message.filename(part)?,
                payloads.get(&part.position).ok_or(Database)?.as_slice(),
            );
        }
    }
    locations.stage_and_publish(&files, &expected, recheck, &|| {
        record.message.verify_reused(v)
    })?;
    complete(db, record)
}

/// Cancel unpublished mail intake without changing the source or any published file.
pub fn cancel_mail_import(
    workspace: &Path,
    binding: &Path,
    state: &Path,
) -> Result<MailCancellation> {
    writer(workspace, binding, state, cancel_pending)
}

fn cancel_pending(
    db: &mut Connection,
    v: &storage::Verified,
    recheck: &dyn Fn() -> Result<()>,
) -> Result<MailCancellation> {
    let Some(record) = pending(db)? else {
        return Ok(MailCancellation::NothingPending);
    };
    Locations::new(v, &record)?.cancel(&record.message.expected()?, recheck)?;
    finish(db, record.sequence, "cancelled", "mail_cancel_commit")?;
    checkpoint("mail_cancelled");
    Ok(MailCancellation::Cancelled {
        sha256: record.message.sha256,
    })
}

/// Report import history; distinguish an interrupted write from a verified pending publication.
pub fn list_mail(workspace: &Path, binding: &Path, state: &Path) -> Result<MailListing> {
    with_store(workspace, binding, state, false, |db, version, v| {
        require_mail(version)?;
        let mut stmt = db.prepare(&format!("SELECT {ROW} FROM mail_imports ORDER BY sequence"))?;
        let mut messages = Vec::new();
        let mut sources = BTreeMap::<_, Vec<String>>::new();
        for record in stmt.query_map([], row)? {
            let record = record?;
            let state = match record.outcome.as_str() {
                "completed" => MailState::Imported,
                "cancelled" => MailState::Cancelled,
                "pending" => {
                    match Locations::new(v, &record)?.pending_state(&record.message.expected()?) {
                        Ok(state) => state,
                        Err(MailConflict) => MailState::Conflict,
                        Err(error) => return Err(error),
                    }
                }
                _ => return Err(Database),
            };
            if matches!(state, MailState::Imported | MailState::Published) {
                for part in &record.message.parts {
                    if matches!(part.action, MailPartAction::Saved | MailPartAction::Reused) {
                        let decoded = part.decoded.as_ref().ok_or(Database)?;
                        let path = if decoded.size == 0 {
                            Some(part.path.clone().ok_or(Database)?)
                        } else {
                            None
                        };
                        let messages = sources.entry((decoded.sha256.clone(), path)).or_default();
                        if messages.last() != Some(&record.message.sha256) {
                            messages.push(record.message.sha256.clone());
                        }
                    }
                }
            }
            messages.push(ListedMail {
                state,
                message: record.message,
            });
        }
        let attachments = sources
            .into_iter()
            .map(|((sha256, path), messages)| MailSources {
                sha256,
                path,
                messages,
            })
            .collect();
        Ok(MailListing {
            messages,
            attachments,
        })
    })
}

// Unlike list_mail, this does not consult the live archive or include a publication
// whose completion has not been committed.
pub(super) fn visit_completed(
    db: &Connection,
    mut visit: impl FnMut(ImportedMessage),
) -> Result<()> {
    let mut stmt = db.prepare(&format!(
        "SELECT {ROW} FROM mail_imports WHERE outcome='completed' ORDER BY sequence"
    ))?;
    for record in stmt.query_map([], row)? {
        visit(record?.message);
    }
    Ok(())
}

fn start(
    db: &mut Connection,
    v: &storage::Verified,
    message: ImportedMessage,
    recheck: &dyn Fn() -> Result<()>,
) -> Result<Record> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| MailIo)?;
    let mut record = Record {
        sequence: 0,
        token: baseline::hex(&random),
        outcome: "pending".into(),
        message,
    };
    Locations::new(v, &record)?.require_vacant()?;
    record.message.verify_reused(v)?;
    recheck()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let evidence = serde_json::to_string(&record.message).map_err(|_| Database)?;
    tx.execute(
        "INSERT INTO mail_imports(sha256,folder,token,outcome,evidence) VALUES(?,?,?,'pending',?)",
        (
            &record.message.sha256,
            &record.message.folder,
            &record.token,
            evidence,
        ),
    )?;
    record.sequence = tx.last_insert_rowid();
    commit_checkpoint(tx, "mail_intent_commit")?;
    checkpoint("mail_intent_recorded");
    Ok(record)
}

fn complete(db: &mut Connection, record: Record) -> Result<MailImport> {
    finish(db, record.sequence, "completed", "mail_completion_commit")?;
    checkpoint("mail_completed");
    Ok(MailImport {
        status: MailImportStatus::Imported,
        message: record.message,
    })
}

fn finish(db: &mut Connection, sequence: i64, outcome: &str, stage: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.execute(
        "UPDATE mail_imports SET outcome=? WHERE sequence=? AND outcome='pending'",
        (outcome, sequence),
    )? != 1
    {
        return Err(Database);
    }
    commit_checkpoint(tx, stage)
}

impl ImportedMessage {
    fn filename<'a>(&self, part: &'a ImportedPart) -> Result<&'a str> {
        let file = part
            .path
            .as_deref()
            .ok_or(Database)?
            .strip_prefix(&self.folder)
            .and_then(|path| path.strip_prefix('/'))
            .ok_or(Database)?;
        if !names::component(file) {
            return Err(Database);
        }
        Ok(file)
    }

    fn expected(&self) -> Result<Evidence<'_>> {
        let mut files = BTreeMap::from([("message.eml", (self.size, self.sha256.as_str()))]);
        for part in &self.parts {
            if part.action == MailPartAction::Saved {
                let evidence = part.decoded.as_ref().ok_or(Database)?;
                if files
                    .insert(
                        self.filename(part)?,
                        (evidence.size, evidence.sha256.as_str()),
                    )
                    .is_some()
                {
                    return Err(Database);
                }
            }
        }
        Ok(files)
    }

    fn verify_reused(&self, v: &storage::Verified) -> Result<()> {
        let mut seen = BTreeSet::new();
        for part in &self.parts {
            if part.action != MailPartAction::Reused {
                continue;
            }
            let path = part.path.as_deref().ok_or(Database)?;
            let bytes = part.decoded.as_ref().ok_or(Database)?;
            // Repeated attachments can reference a file created by this import.
            if path
                .strip_prefix(&self.folder)
                .is_some_and(|suffix| suffix.starts_with('/'))
            {
                continue;
            }
            if seen.insert(path) {
                let file = v.open_regular(path).ok_or(MailConflict)?;
                archive::verify_bytes(&file, (bytes.size, &bytes.sha256))?;
            }
        }
        Ok(())
    }
}

fn plan(
    v: &storage::Verified,
    inspection: MailInspection,
    payloads: &Payloads,
    inline_images: &BTreeSet<Vec<usize>>,
) -> Result<ImportedMessage> {
    use MailPartAction::*;
    let folder = names::layout(&inspection);
    let mut duplicates = find_duplicates(v, &inspection, payloads)?;
    let mut claimed = BTreeSet::from([names::key("message.eml")]);
    let mut parts = Vec::new();
    for part in inspection.parts {
        let mut name = part.name.as_deref().map(names::attachment);
        let mut path = None;
        let action = if payloads.contains_key(&part.position) {
            let bytes = part.decoded.as_ref().ok_or(Database)?;
            if bytes.size != 0
                && let Some(existing) = duplicates.get(&bytes.sha256)
            {
                path = Some(existing.clone());
                Reused
            } else {
                let filename = names::claim(name.as_deref().unwrap_or("attachment"), &mut claimed);
                let relative = format!("{folder}/{filename}");
                if bytes.size != 0 {
                    duplicates.insert(bytes.sha256.clone(), relative.clone());
                }
                name = Some(filename);
                path = Some(relative);
                Saved
            }
        } else if part.decoded.is_none() {
            Damaged
        } else if part.content_type.as_deref().is_some_and(|ct| {
            ct.eq_ignore_ascii_case("message/rfc822") || ct.eq_ignore_ascii_case("message/global")
        }) {
            Forwarded
        } else if inline_images.contains(&part.position)
            || part.disposition == MailDisposition::Inline
        {
            Inline
        } else {
            Embedded
        };
        parts.push(ImportedPart {
            position: part.position,
            name,
            decoded: part.decoded,
            action,
            path,
        });
    }
    Ok(ImportedMessage {
        sha256: inspection.file.sha256,
        size: inspection.file.size,
        folder,
        parts,
        problems: inspection.problems,
    })
}

fn find_duplicates(
    v: &storage::Verified,
    inspection: &MailInspection,
    payloads: &Payloads,
) -> Result<BTreeMap<String, String>> {
    let mut wanted = BTreeMap::<usize, BTreeSet<&str>>::new();
    for part in &inspection.parts {
        if payloads.contains_key(&part.position)
            && let Some(bytes) = &part.decoded
            && bytes.size > 0
        {
            wanted.entry(bytes.size).or_default().insert(&bytes.sha256);
        }
    }
    let mut found = BTreeMap::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    let mut files = inventory::verified_files(v, None).map_err(|_| MailIo)?;
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for (path, stat) in files {
        let size = usize::try_from(stat.st_size).map_err(|_| MailIo)?;
        let Some(hashes) = wanted.get_mut(&size) else {
            continue;
        };
        let path = path
            .strip_prefix(&v.root)
            .and_then(|path| path.strip_prefix('/'))
            .ok_or(MailIo)?;
        if path.ends_with(".md")
            || path
                .split_once('/')
                .is_some_and(|(root, _)| root.starts_with(".milton-mail-"))
        {
            continue;
        }
        let file = v.open_regular(path).ok_or(MailIo)?;
        let held = fstat(&file).map_err(|_| MailIo)?;
        if !baseline::unchanged(&stat, &held) {
            return Err(MailConflict);
        }
        let digest = baseline::hash_file(&file, &held).ok_or(MailIo)?;
        if hashes.remove(digest.as_str()) {
            found.insert(digest, path.to_owned());
            if hashes.is_empty() {
                wanted.remove(&size);
            }
            if wanted.is_empty() {
                break;
            }
        }
    }
    Ok(found)
}
