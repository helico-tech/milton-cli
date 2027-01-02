use crate::storage::{self, DirectoryLock, VerificationError};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};

pub mod associations;
pub mod document_text;
pub mod extraction;
pub mod filing;
pub mod intent;
mod joined_search;
pub mod mail_intake;
pub mod reply;
pub mod scan;
#[cfg(test)]
pub(crate) mod tests;
pub mod work;

#[derive(Debug, Serialize)]
pub struct IndexStatus {
    pub schema_version: u32,
}

#[derive(Debug, Serialize)]
pub struct IndexRecovery {
    pub schema_version: u32,
    /// A leftover rollback journal was resolved, whether or not it needed replay.
    pub recovered: bool,
}

#[derive(Debug)]
pub enum IndexError {
    Verification(VerificationError),
    State,
    Empty,
    NotRefreshed,
    InvalidAssertion,
    StaleGeneration,
    OccurrenceNotPresent,
    AssertionConflict,
    InvalidAppend,
    AppendConflict,
    Rule(crate::RuleError),
    StalePlan,
    DocumentChanged,
    PlanNotFound,
    AlreadyFiled,
    DestinationConflict,
    InvalidCategories,
    FilingInProgress,
    FilingUndoInProgress,
    PlanNotApproved,
    PlanNotApplied,
    PlanAlreadyApplied,
    PlanUndone,
    FilingNeedsRefresh,
    FilingConflict,
    FilingCrossDevice,
    FilingRenameUnsupported,
    FilingIo,
    Mail(crate::MailError),
    MailInProgress,
    MailConflict,
    MailNameCollision,
    MailPublished,
    MailIo,
    MailRenameUnsupported,
    InvalidWorkKind,
    InvalidWorkText,
    InvalidWorkDate,
    InvalidWorkNumber,
    InvalidWorkFile,
    InvalidWorkDigest,
    WorkPartyRequired,
    WorkNotFound,
    WorkLimit,
    InvalidReplyDraft,
    InvalidReplyTextFile,
    ReplyNotFound,
    OlderReplyDraft,
    ReplyDocumentUnavailable(String),
    ReplyDocumentChanged(String),
    ReplyNotApproved,
    ReplyImportNotFound,
    ReplyMessageChanged,
    ReplyMessageIncomplete,
    ReplyTextUnreadable,
    ReplyAlreadySent,
    ReplyMessageUsed,
    ReplyMismatch(Box<reply::ReplyMismatch>),
    ExtractionConflict,
    ExtractionUnavailable,
    ScanTooLarge,
    InvalidTextLanguages,
    DocumentLanguagesChanged,
    DocumentToolsUnavailable,
    DocumentTextUnavailable,
    DocumentTextNotRead,
    Source,
    Query,
    Busy,
    InterruptedCommit,
    Database,
}

impl IndexError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Verification(e) => e.code(),
            Self::Empty => "index_not_initialized",
            Self::Query => "invalid_query",
            Self::Source => "invalid_index_source",
            Self::ScanTooLarge => "scan_too_large",
            Self::InvalidTextLanguages => "invalid_text_languages",
            Self::DocumentLanguagesChanged => "document_languages_changed",
            Self::DocumentToolsUnavailable => "document_tools_unavailable",
            Self::DocumentTextUnavailable => "document_text_unavailable",
            Self::DocumentTextNotRead => "document_text_not_read",
            Self::NotRefreshed => "index_not_refreshed",
            Self::InvalidAssertion => "invalid_assertion",
            Self::StaleGeneration => "stale_generation",
            Self::OccurrenceNotPresent => "occurrence_not_present",
            Self::AssertionConflict => "assertion_conflict",
            Self::InvalidAppend => "invalid_append",
            Self::AppendConflict => "append_conflict",
            Self::Rule(e) => e.code(),
            Self::StalePlan => "stale_plan",
            Self::DocumentChanged => "document_changed",
            Self::PlanNotFound => "plan_not_found",
            Self::AlreadyFiled => "already_filed",
            Self::DestinationConflict => "destination_conflict",
            Self::InvalidCategories => "invalid_input",
            Self::FilingInProgress | Self::FilingUndoInProgress => "filing_in_progress",
            Self::PlanNotApproved => "plan_not_approved",
            Self::PlanNotApplied => "plan_not_applied",
            Self::PlanAlreadyApplied => "plan_already_applied",
            Self::PlanUndone => "plan_undone",
            Self::FilingNeedsRefresh => "filing_needs_refresh",
            Self::FilingConflict => "filing_conflict",
            Self::FilingCrossDevice => "filing_cross_device",
            Self::FilingRenameUnsupported => "filing_rename_unsupported",
            Self::FilingIo => "filing_io_failed",
            Self::Mail(e) => e.code(),
            Self::MailInProgress => "mail_import_in_progress",
            Self::MailConflict => "mail_import_conflict",
            Self::MailNameCollision => "mail_name_collision",
            Self::MailPublished => "mail_already_published",
            Self::MailIo => "mail_io_failed",
            Self::MailRenameUnsupported => "mail_rename_unsupported",
            Self::InvalidWorkKind => "invalid_work_kind",
            Self::InvalidWorkText => "invalid_work_text",
            Self::InvalidWorkDate => "invalid_work_date",
            Self::InvalidWorkNumber => "invalid_work_number",
            Self::InvalidWorkFile => "invalid_work_file",
            Self::InvalidWorkDigest => "invalid_work_digest",
            Self::WorkPartyRequired => "work_party_required",
            Self::WorkNotFound => "work_not_found",
            Self::WorkLimit => "work_limit",
            Self::InvalidReplyDraft => "invalid_reply_draft",
            Self::InvalidReplyTextFile => "invalid_reply_text_file",
            Self::ReplyNotFound => "reply_not_found",
            Self::OlderReplyDraft => "older_reply_draft",
            Self::ReplyDocumentUnavailable(_) => "reply_document_unavailable",
            Self::ReplyDocumentChanged(_) => "reply_document_changed",
            Self::ReplyNotApproved => "reply_not_approved",
            Self::ReplyImportNotFound => "reply_import_not_found",
            Self::ReplyMessageChanged => "reply_message_changed",
            Self::ReplyMessageIncomplete => "reply_message_incomplete",
            Self::ReplyTextUnreadable => "reply_text_unreadable",
            Self::ReplyAlreadySent => "reply_already_sent",
            Self::ReplyMessageUsed => "reply_message_used",
            Self::ReplyMismatch(_) => "reply_mismatch",
            Self::ExtractionConflict => "extraction_conflict",
            Self::ExtractionUnavailable => "extraction_unavailable",
            Self::Busy => "index_busy",
            Self::InterruptedCommit => "interrupted_commit",
            Self::State => "invalid_index_state",
            Self::Database => "invalid_index_database",
        }
    }
}
impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InterruptedCommit => {
                f.write_str("Index commit interrupted. Run `milton index recover`.")
            }
            Self::Rule(error) => error.fmt(f),
            Self::StalePlan => f.write_str("Filing plan is stale. Review a new plan."),
            Self::DocumentChanged => {
                f.write_str("The document is missing, changed or not a plain file pair.")
            }
            Self::PlanNotFound => {
                f.write_str("No filing plan matches that ID. See `milton filing list`.")
            }
            Self::AlreadyFiled => f.write_str("The original is already in the category folder."),
            Self::DestinationConflict => f.write_str(
                "The filing destination is occupied, unsafe or would change document pairing.",
            ),
            Self::InvalidCategories => f.write_str(
                "Supply 1–8 distinct categories of 1–32 lowercase ASCII letters each.",
            ),
            Self::FilingInProgress => f.write_str(
                "A filing operation is interrupted. See `milton filing list`. Continue applying with `milton filing apply`, or start or continue undoing with `milton filing undo`.",
            ),
            Self::FilingUndoInProgress => f.write_str(
                "A filing undo is interrupted. Continue with `milton filing undo`.",
            ),
            Self::PlanNotApproved => f.write_str("Approve this plan with `milton filing approve` first."),
            Self::PlanNotApplied => f.write_str("This plan has not been applied. There is nothing to undo."),
            Self::PlanAlreadyApplied => f.write_str("This plan has already been applied. Use `milton filing undo` to move the files back."),
            Self::PlanUndone => f.write_str("This plan has been undone. Refresh the index and make a new plan to file again."),
            Self::FilingNeedsRefresh => f.write_str("Filing was undone for this occurrence. Run `milton index refresh` and make a new plan."),
            Self::FilingConflict => f.write_str("Filing stopped: the recorded files or their locations changed or could not be checked, or the move would change document pairing. See `milton filing list` for the locations, restore them and try again."),
            Self::FilingCrossDevice => f.write_str("Filing requires the files and both folders to be on the same filesystem."),
            Self::FilingRenameUnsupported => f.write_str("This filesystem does not support rename without replacement. If `milton filing list` shows the plan as interrupted, run `milton filing undo` to clear it."),
            Self::FilingIo => f.write_str("Could not move files or sync filing folders. See `milton filing list` before retrying."),
            Self::Mail(error) => error.fmt(f),
            Self::MailInProgress => f.write_str("A mail import is interrupted. See `milton mail list`. Retry `milton mail fetch` with the same message in the listed page, retry `milton mail import` with the original EML, or run `milton mail cancel` before publication."),
            Self::MailConflict => f.write_str("Mail import stopped: an archive location or file is occupied, changed or unsafe. Review the archive and `milton mail list` before retrying. `milton mail cancel` can end an unpublished import if its stage is safe. Do not remove unverified files."),
            Self::MailNameCollision => f.write_str("The filesystem rejected a mail name as invalid or already in use. Nothing was published. If `milton mail list` shows the message as pending, run `milton mail cancel`."),
            Self::MailPublished => f.write_str("The pending mail folder has been published. Run the same `milton mail fetch` or `milton mail import` again to verify it and finish recording the import."),
            Self::MailIo => f.write_str("Could not read, write or sync the mail archive. Check the storage and retry the import or cancellation."),
            Self::MailRenameUnsupported => f.write_str("Mail import requires a same-filesystem rename without replacement. Check the storage or use `milton mail cancel` before publication."),
            Self::InvalidWorkKind => f.write_str("Use --kind task, expectation or obligation."),
            Self::InvalidWorkText => f.write_str("Use nonempty, single-line work text (up to 1024 UTF-8 bytes after trimming and NFC), without control or bidirectional control characters."),
            Self::InvalidWorkDate => f.write_str("Supply an existing date as YYYY-MM-DD (years 0001–9999)."),
            Self::InvalidWorkNumber => f.write_str("Supply a positive work number from `milton work list --all`."),
            Self::InvalidWorkFile => f.write_str("Start the path at the archive root, without the archive folder name printed by index search. Choose a readable, single-link file, not the archive marker or a staging file, and do not traverse links. To unlink a changed or missing file, use --sha256 from `milton work show`."),
            Self::InvalidWorkDigest => f.write_str("Supply a lowercase SHA-256 from `milton work show` (64 hexadecimal digits)."),
            Self::WorkPartyRequired => f.write_str("An expectation or obligation needs a party. Supply or keep --party."),
            Self::WorkNotFound => f.write_str("No work item has that number. See `milton work list --all`."),
            Self::WorkLimit => f.write_str("The store has reached its limit for work numbers or versions. Keep the existing store and its history."),
            Self::InvalidReplyDraft => f.write_str("Supply 1–32 bare recipient addresses, a nonempty single-line subject of at most 1024 bytes, nonempty text of at most 64 KiB, and at most 32 documents."),
            Self::InvalidReplyTextFile => f.write_str("Choose a readable, single-link regular UTF-8 text file of at most 64 KiB, with no symlinks."),
            Self::ReplyNotFound => f.write_str("No reply has that number. See `milton reply list`."),
            Self::OlderReplyDraft => f.write_str("This is not the newest draft for the work item. See `milton reply list`."),
            Self::ReplyDocumentUnavailable(path) => write!(f, "Reply document {} could not be read. Choose a readable, single-link file by its archive-relative path, without symlinks.", reply::short_name(path)),
            Self::ReplyDocumentChanged(path) => write!(f, "Reply document {} is missing, changed or unsafe. Draft the reply again with the files you intend to send.", reply::short_name(path)),
            Self::ReplyNotApproved => f.write_str("Approve this reply with `milton reply approve` first."),
            Self::ReplyImportNotFound => f.write_str("Select a completed import folder from `milton mail list` or its archive-relative message.eml path."),
            Self::ReplyMessageChanged => f.write_str("The archived message is missing, unsafe or no longer matches the recorded import bytes. Restore the original from a verified backup, or export and import a different copy and select that import."),
            Self::ReplyMessageIncomplete => f.write_str("Milton could not read the message completely. Export and import a complete copy, or keep this message as evidence with `milton work link`."),
            Self::ReplyTextUnreadable => f.write_str("Milton could not decode the plain text in the message. Export and import a readable copy, or keep this message as evidence with `milton work link`."),
            Self::ReplyAlreadySent => f.write_str("This reply already has a different sent message."),
            Self::ReplyMessageUsed => f.write_str("This imported message already belongs to another reply."),
            Self::ReplyMismatch(differences) => differences.fmt(f),
            Self::InvalidTextLanguages => f.write_str("Set [text] languages in milton.toml to a nonempty list of Tesseract language names, for example [\"eng\", \"nld\"]."),
            Self::DocumentLanguagesChanged => f.write_str("The [text] languages setting changed during this run. Start `milton index read` again."),
            Self::DocumentToolsUnavailable => f.write_str("A required document tool could not start or Tesseract is missing OSD or a configured language. On macOS: `brew install poppler tesseract tesseract-lang`. On Debian/Ubuntu: `sudo apt install poppler-utils tesseract-ocr tesseract-ocr-eng tesseract-ocr-osd` and install the configured language packs (for example `tesseract-ocr-nld`). Check PATH and run `milton index read` again."),
            Self::DocumentTextUnavailable => f.write_str("No current text for that path. Use the path printed by `milton index search`, or start at the archive root without the archive folder name. If the path is correct, run `milton index refresh` and `milton index read`; use `--retry` to retry failures."),
            Self::DocumentTextNotRead => f.write_str("No document read is recorded for these bytes. Run `milton index read` before planning, and refresh first if the file changed."),
            _ => write!(f, "index operation failed: {}", self.code()),
        }
    }
}
impl std::error::Error for IndexError {}
impl From<crate::MailError> for IndexError {
    fn from(error: crate::MailError) -> Self {
        Self::Mail(error)
    }
}
impl From<std::io::Error> for IndexError {
    fn from(_: std::io::Error) -> Self {
        Self::State
    }
}
impl From<rusqlite::Error> for IndexError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}

type Result<T> = std::result::Result<T, IndexError>;
const SCHEMA: &str =
    "CREATE TABLE ownership (id INTEGER PRIMARY KEY CHECK(id=1), digest BLOB NOT NULL) STRICT";
const MIGRATION: &str = "
    CREATE TABLE occurrences (
        row_id INTEGER PRIMARY KEY,
        occurrence_id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
        path TEXT NOT NULL UNIQUE
    ) STRICT;
    CREATE TABLE snapshot (
        row_id INTEGER PRIMARY KEY REFERENCES occurrences,
        sidecar TEXT,
        body TEXT NOT NULL
    ) STRICT;
    CREATE VIRTUAL TABLE terms USING fts5(path, body, content='', contentless_delete=1);
    PRAGMA user_version=2;";
const EXTRACTION_SEARCH: &str = "
    CREATE VIRTUAL TABLE extraction_terms USING fts5(body, content='', contentless_delete=1);
    PRAGMA user_version=7;";
const STORE: &str = "index/store.sqlite3";
const JOURNAL: &str = "store.sqlite3-journal";

fn owner(binding: &[u8; 72], witness: &[u8; 32]) -> [u8; 32] {
    Sha256::new()
        .chain_update(binding)
        .chain_update(witness)
        .finalize()
        .into()
}

fn open(path: &Path, mode: OpenFlags) -> Result<Connection> {
    // SQLite reads a relative path that starts with `file:` as a URI for another file.
    let path = std::path::absolute(path)?;
    let db = Connection::open_with_flags(path, mode | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF;
         PRAGMA temp_store=MEMORY;
         PRAGMA foreign_keys=ON;
         PRAGMA synchronous=EXTRA;
         PRAGMA fullfsync=ON;",
    )?;
    let journal: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if journal != "delete" {
        return Err(IndexError::Database);
    }
    db.query_row("SELECT fts5_source_id()", [], |_| Ok(()))?;
    Ok(db)
}

fn private(file: &File) -> Result<()> {
    let meta = file.metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
        return Err(IndexError::State);
    }
    Ok(())
}

impl From<fs::TryLockError> for IndexError {
    fn from(error: fs::TryLockError) -> Self {
        match error {
            fs::TryLockError::WouldBlock => Self::Busy,
            _ => Self::State,
        }
    }
}

fn guard(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    writer: bool,
) -> Result<(DirectoryLock, DirectoryLock, storage::Verified)> {
    let first = storage::verified(workspace, binding).map_err(IndexError::Verification)?;
    let parent = storage::directory(state, Some(&first.workspace)).ok_or(IndexError::State)?;
    private(&parent)?;
    #[cfg(test)]
    tests::checkpoint("verified");
    // Acquire separately so a busy state directory releases the workspace lock.
    let root = DirectoryLock::acquire(first.workspace, writer)?;
    let parent = DirectoryLock::acquire(parent, writer)?;
    let current = storage::verified(workspace, binding).map_err(IndexError::Verification)?;
    let locked = parent.dir.metadata()?;
    let observed = storage::directory(state, Some(&root.dir))
        .ok_or(IndexError::State)?
        .metadata()?;
    private(&parent.dir)?;
    if current.bytes != first.bytes
        || (locked.dev(), locked.ino()) != (observed.dev(), observed.ino())
    {
        return Err(IndexError::State);
    }
    Ok((root, parent, current))
}

/// Create the first store in an existing, dedicated private state directory.
pub fn init_index(workspace: &Path, binding: &Path, state: &Path) -> Result<IndexStatus> {
    let (_root, parent, verified) = storage::wait_for_lock(
        storage::LOCK_WAIT,
        || guard(workspace, binding, state, true),
        |error| matches!(error, IndexError::Busy),
    )?;
    if let Err(error) = contents(state, &[]) {
        return Err(match store_files(state, &parent.dir) {
            Ok(files) if files.journal => IndexError::InterruptedCommit,
            _ => error,
        });
    }
    let mut witness = [0; 32];
    getrandom::fill(&mut witness).map_err(|_| IndexError::State)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(state.join("witness"))?;
    file.write_all(&witness)?;
    file.sync_all()?;
    parent.dir.sync_all()?;
    #[cfg(test)]
    tests::checkpoint("witness");
    DirBuilder::new().mode(0o700).create(state.join("index"))?;
    let path = state.join(STORE);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let mut db = open(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    tx.execute(
        "INSERT INTO ownership VALUES (1, ?)",
        [owner(&verified.bytes, &witness)],
    )?;
    tx.execute_batch("PRAGMA user_version=1")?;
    #[cfg(test)]
    {
        tx.cache_flush()?;
        tests::checkpoint("transaction");
    }
    tx.commit()?;
    File::open(state.join("index"))?.sync_all()?;
    parent.dir.sync_all()?;
    Ok(IndexStatus { schema_version: 1 })
}

// Require exact directory entries, even on a case-insensitive filesystem.
fn contents(path: &Path, expected: &[&str]) -> Result<()> {
    let mut count = 0;
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name();
        if !expected.iter().any(|&s| name == s) {
            return Err(IndexError::State);
        }
        count += 1;
    }
    if count != expected.len() {
        return Err(IndexError::State);
    }
    Ok(())
}

fn existing(parent: &File, name: &str) -> Result<File> {
    let file = storage::regular(parent, Path::new(name)).ok_or(IndexError::State)?;
    private(&file)?;
    Ok(file)
}

struct StoreFiles {
    dir: File,
    store: File,
    witness: [u8; 32],
    journal: bool,
}

fn store_files(state: &Path, parent: &File) -> Result<StoreFiles> {
    contents(state, &["index", "witness"])?;
    let mut witness = [0; 32];
    let mut file = existing(parent, "witness")?;
    if file.metadata()?.len() != 32 {
        return Err(IndexError::State);
    }
    file.read_exact(&mut witness)?;
    let index = state.join("index");
    let dir = storage::directory(&index, None).ok_or(IndexError::State)?;
    private(&dir)?;
    let journal = match index.join(JOURNAL).symlink_metadata() {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    contents(
        &index,
        if journal {
            &["store.sqlite3", JOURNAL]
        } else {
            &["store.sqlite3"]
        },
    )?;
    let store = existing(&dir, "store.sqlite3")?;
    if journal {
        existing(&dir, JOURNAL)?;
    }
    Ok(StoreFiles {
        dir,
        store,
        witness,
        journal,
    })
}

/// Verify an existing index without creating, upgrading or recovering it.
pub fn index_status(workspace: &Path, binding: &Path, state: &Path) -> Result<IndexStatus> {
    with_store(workspace, binding, state, false, |_, schema_version, _| {
        Ok(IndexStatus { schema_version })
    })
}

/// Explicitly resolve a leftover rollback journal through SQLite, then verify the store.
pub fn recover_index(workspace: &Path, binding: &Path, state: &Path) -> Result<IndexRecovery> {
    let (schema_version, recovered) = with_checked_store(
        workspace,
        binding,
        state,
        StoreMode::Recover,
        |_, version, _, _| Ok(version),
    )?;
    Ok(IndexRecovery {
        schema_version,
        recovered,
    })
}

fn with_store<T>(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    writer: bool,
    operation: impl FnOnce(&mut Connection, u32, &storage::Verified) -> Result<T>,
) -> Result<T> {
    let mode = if writer {
        StoreMode::Write
    } else {
        StoreMode::Read
    };
    with_checked_store(
        workspace,
        binding,
        state,
        mode,
        |db, version, verified, _| operation(db, version, verified),
    )
    .map(|(value, _)| value)
}

#[derive(PartialEq, Eq)]
enum StoreMode {
    Read,
    Write,
    DocumentSave,
    Recover,
}

fn with_checked_store<T>(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    mode: StoreMode,
    operation: impl FnOnce(
        &mut Connection,
        u32,
        &storage::Verified,
        &dyn Fn() -> Result<()>,
    ) -> Result<T>,
) -> Result<(T, bool)> {
    use_checked_store(workspace, binding, state, mode, None, operation)
}

// Reuse validation only within a read run, across our own committed transactions.
// The connection is idle (no transaction or guard) while a tool runs.
struct StoreSession {
    db: Connection,
    file: rustix::fs::Stat,
    owner: [u8; 32],
    data_version: i64,
    schema_version: u32,
}

fn use_checked_store<T>(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    mode: StoreMode,
    mut session: Option<&mut Option<StoreSession>>,
    operation: impl FnOnce(
        &mut Connection,
        u32,
        &storage::Verified,
        &dyn Fn() -> Result<()>,
    ) -> Result<T>,
) -> Result<(T, bool)> {
    let read_only = mode == StoreMode::Read;
    let wait = if mode == StoreMode::DocumentSave {
        Duration::from_secs(60)
    } else {
        storage::LOCK_WAIT
    };
    let (_root, parent, verified) = storage::wait_for_lock(
        wait,
        || guard(workspace, binding, state, !read_only),
        |error| matches!(error, IndexError::Busy),
    )?;
    if fs::read_dir(state)?.next().is_none() {
        return Err(IndexError::Empty);
    }
    let StoreFiles {
        dir,
        mut store,
        witness,
        journal,
    } = store_files(state, &parent.dir)?;
    if journal && mode != StoreMode::Recover {
        return Err(IndexError::InterruptedCommit);
    }
    // WAL opens can create -shm and -wal. An interrupted init may have no header yet.
    if !journal || store.metadata()?.len() != 0 {
        let mut header = [0; 20];
        store.read_exact(&mut header)?;
        if header[18..] != [1, 1] && !(journal && header == [0; 20]) {
            return Err(IndexError::Database);
        }
    }
    // Recovery always opens for writing: SQLite checks no CHECK constraints when read-only.
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let expected_owner = owner(&verified.bytes, &witness);
    let mut previous_schema = None;
    let mut db = match session.as_mut().and_then(|slot| slot.take()) {
        Some(prior)
            if prior.owner == expected_owner
                && rustix::fs::fstat(&store)
                    .is_ok_and(|stat| crate::baseline::unchanged(&prior.file, &stat))
                && data_version(&prior.db)? == prior.data_version =>
        {
            previous_schema = Some(prior.schema_version);
            prior.db
        }
        _ => open(&state.join(STORE), flags)?,
    };
    let schema_version = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let known_version = session.is_some().then(|| data_version(&db)).transpose()?;
    #[cfg(test)]
    if journal {
        tests::checkpoint("recovery_opened");
    }
    if previous_schema != Some(schema_version) {
        validate_store(&db, schema_version, expected_owner)?;
    }
    let index = state.join("index");
    let recheck = || {
        let fresh = storage::verified(workspace, binding).map_err(IndexError::Verification)?;
        let current = storage::directory(state, Some(&fresh.workspace)).ok_or(IndexError::State)?;
        let subdir = storage::directory(&index, None).ok_or(IndexError::State)?;
        contents(state, &["index", "witness"])?;
        let mut token = [0; 32];
        let mut witness_file = existing(&current, "witness")?;
        witness_file.read_exact(&mut token)?;
        if fresh.bytes != verified.bytes
            || fresh.root != verified.root
            || token != witness
            || witness_file.metadata()?.len() != 32
        {
            return Err(IndexError::State);
        }
        // Do not open and close a second SQLite descriptor while a transaction owns locks.
        for (held, now) in [
            (&parent.dir, current.metadata()?),
            (&dir, subdir.metadata()?),
            (&store, state.join(STORE).symlink_metadata()?),
        ] {
            private(held)?;
            let old = held.metadata()?;
            if (old.dev(), old.ino()) != (now.dev(), now.ino())
                || (now.is_file() && now.nlink() != 1)
            {
                return Err(IndexError::State);
            }
        }
        Ok(())
    };
    if journal {
        recheck()?;
        if index.join(JOURNAL).try_exists()? {
            // SQLite ignores cold journals on open; returning to DELETE lets it clear them.
            for (sql, expected) in [
                ("PRAGMA main.journal_mode=PERSIST", "persist"),
                ("PRAGMA main.journal_mode=DELETE", "delete"),
            ] {
                let mode: String = db.query_row(sql, [], |r| r.get(0))?;
                if mode != expected {
                    return Err(IndexError::Database);
                }
            }
        }
        contents(&index, &["store.sqlite3"])?;
    }
    let result = operation(&mut db, schema_version, &verified, &recheck)?;
    if let (Some(slot), Some(before)) = (session, known_version)
        && data_version(&db).is_ok_and(|after| before == after)
        && let Ok(file) = rustix::fs::fstat(&store)
    {
        *slot = Some(StoreSession {
            db,
            file,
            owner: expected_owner,
            data_version: before,
            schema_version,
        });
    }
    Ok((result, journal))
}

fn validate_store(db: &Connection, schema_version: u32, expected_owner: [u8; 32]) -> Result<()> {
    // Include SQLite-generated indexes and FTS shadow tables in the exact schema check.
    let expected = Connection::open_in_memory()?;
    expected.execute_batch(SCHEMA)?;
    match schema_version {
        1 => (),
        2..=4 | 6..=14 => {
            expected.execute_batch(MIGRATION)?;
            if schema_version >= 3 {
                expected.execute_batch(associations::MIGRATION)?;
            }
            if schema_version >= 4 {
                expected.execute_batch(intent::MIGRATION)?;
            }
            if schema_version >= 6 {
                extraction::migrate(&expected)?;
            }
            if schema_version >= 7 {
                expected.execute_batch(EXTRACTION_SEARCH)?;
            }
            if schema_version >= 8 {
                expected.execute_batch(filing::MIGRATION)?;
            }
            if schema_version >= 9 {
                expected.execute_batch(filing::EXECUTION_MIGRATION)?;
            }
            if schema_version >= 10 {
                expected.execute_batch(mail_intake::MIGRATION)?;
            }
            if schema_version >= 11 {
                expected.execute_batch(work::MIGRATION)?;
            }
            if schema_version >= 12 {
                expected.execute_batch(work::CASE_EVIDENCE_MIGRATION)?;
            }
            if schema_version >= 13 {
                expected.execute_batch(reply::MIGRATION)?;
            }
            if schema_version >= 14 {
                expected.execute_batch(document_text::MIGRATION)?;
            }
        }
        #[cfg(test)]
        5 => {
            expected.execute_batch(MIGRATION)?;
            expected.execute_batch(associations::MIGRATION)?;
            expected.execute_batch(intent::MIGRATION)?;
            expected.execute_batch(tests::recovery::MIGRATION)?;
        }
        _ => return Err(IndexError::Database),
    }
    if schema(db)? != schema(&expected)? {
        return Err(IndexError::Database);
    }
    let integrity: String = db.query_one("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
    if integrity != "ok" || db.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err(IndexError::Database);
    }
    let digest: [u8; 32] = db.query_one("SELECT digest FROM ownership", [], |r| r.get(0))?;
    if digest != expected_owner {
        return Err(IndexError::Database);
    }
    if schema_version >= 3 {
        associations::generation(db)?;
    }
    if schema_version >= 6 {
        extraction::validate(db)?;
    }
    Ok(())
}

type SchemaEntry = (String, String, String, Option<String>);

// SQLite changes this connection-local counter for commits by other connections only.
fn data_version(db: &Connection) -> rusqlite::Result<i64> {
    db.query_one("PRAGMA data_version", [], |row| row.get(0))
}

fn schema(db: &Connection) -> Result<Vec<SchemaEntry>> {
    let mut stmt =
        db.prepare("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY name")?;
    Ok(stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn require_no_unfinished(db: &Connection, version: u32) -> Result<()> {
    filing::require_no_unfinished(db, version)?;
    mail_intake::require_no_pending(db, version)
}

fn commit_checkpoint(tx: rusqlite::Transaction<'_>, _stage: &str) -> Result<()> {
    #[cfg(test)]
    {
        tx.cache_flush()?;
        tests::checkpoint(_stage);
    }
    Ok(tx.commit()?)
}

/// Explicitly upgrade and publish a new search snapshot.
pub fn refresh_index(workspace: &Path, binding: &Path, state: &Path) -> Result<IndexStatus> {
    with_store(workspace, binding, state, true, |db, version, verified| {
        require_no_unfinished(db, version)?;
        let files =
            crate::inventory::verified_files(verified, None).map_err(|_| IndexError::Source)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if version == 1 {
            tx.execute_batch(MIGRATION)?;
        }
        if version < 3 {
            tx.execute_batch(associations::MIGRATION)?;
        }
        if version < 4 {
            tx.execute_batch(intent::MIGRATION)?;
        }
        if version <= 4 {
            extraction::migrate(&tx)?;
        }
        if version <= 4 || version == 6 {
            tx.execute_batch(EXTRACTION_SEARCH)?;
        }
        if matches!(version, 1..=4 | 6..=7) {
            tx.execute_batch(filing::MIGRATION)?;
        }
        if matches!(version, 1..=4 | 6..=8) {
            tx.execute_batch(filing::EXECUTION_MIGRATION)?;
        }
        if matches!(version, 1..=4 | 6..=9) {
            tx.execute_batch(mail_intake::MIGRATION)?;
        }
        if matches!(version, 1..=4 | 6..=10) {
            tx.execute_batch(work::MIGRATION)?;
        }
        if matches!(version, 1..=4 | 6..=11) {
            tx.execute_batch(work::CASE_EVIDENCE_MIGRATION)?;
        }
        if matches!(version, 1..=4 | 6..=12) {
            tx.execute_batch(reply::MIGRATION)?;
        }
        if matches!(version, 1..=4 | 6..=13) {
            tx.execute_batch(document_text::MIGRATION)?;
        }
        publish_snapshot(tx, workspace, binding, verified, files)
    })
}

fn publish_snapshot(
    tx: rusqlite::Transaction<'_>,
    workspace: &Path,
    binding: &Path,
    verified: &storage::Verified,
    files: Vec<(String, rustix::fs::Stat)>,
) -> Result<IndexStatus> {
    let version: u32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let files: std::collections::BTreeMap<_, _> = files
        .into_iter()
        .filter(|(path, _)| version < 14 || !document_text::companion(path))
        .collect();
    let inventory = crate::inventory::pair_sidecars(files.keys().cloned().collect());
    tx.execute_batch("INSERT OR REPLACE INTO publication(id) VALUES(1); DELETE FROM snapshot;")?;
    {
        let mut record =
            tx.prepare("INSERT INTO occurrences(path) VALUES (?) ON CONFLICT(path) DO NOTHING")?;
        let mut save = tx.prepare(
            "INSERT INTO snapshot(row_id, sidecar, body)
                SELECT row_id, ?, ? FROM occurrences WHERE path=?",
        )?;
        let mut observe = (version >= 14)
            .then(|| tx.prepare(document_text::REFRESH_PATH))
            .transpose()?;
        for file in inventory.documents {
            record.execute([&file.path])?;
            let body = match &file.sidecar {
                Some(path) => verified.read_sidecar(path).ok_or(IndexError::Source)?,
                None => String::new(),
            };
            save.execute((file.sidecar, body, &file.path))?;
            if let Some(observe) = &mut observe {
                let stamp = document_text::Stamp::from(files[&file.path]);
                observe.execute((stamp.size, stamp.time_inode, &file.path))?;
            }
        }
    }
    if version >= 14 {
        tx.execute(
            "DELETE FROM document_paths WHERE row_id NOT IN (SELECT row_id FROM snapshot)",
            [],
        )?;
    }
    publish_terms(tx, workspace, binding, verified, false)
}

/// Rebuild only search terms from the last successful refresh.
pub fn rebuild_index(workspace: &Path, binding: &Path, state: &Path) -> Result<IndexStatus> {
    with_store(workspace, binding, state, true, |db, version, verified| {
        if version == 1 {
            return Err(IndexError::NotRefreshed);
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        publish_terms(tx, workspace, binding, verified, true)
    })
}

fn publish_terms(
    tx: rusqlite::Transaction<'_>,
    workspace: &Path,
    binding: &Path,
    verified: &storage::Verified,
    rebuild: bool,
) -> Result<IndexStatus> {
    tx.execute_batch(
        "DELETE FROM terms;
         INSERT INTO terms(rowid, path, body)
         SELECT row_id, path, body FROM occurrences JOIN snapshot USING(row_id);",
    )?;
    let schema_version = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if schema_version >= 7 {
        tx.execute_batch(
            "DELETE FROM extraction_terms;
             INSERT INTO extraction_terms(rowid, body)
             SELECT sequence, retained_text FROM extraction_attempts
             JOIN publication USING(generation) JOIN occurrences USING(occurrence_id)
             JOIN snapshot USING(row_id) WHERE status='succeeded';",
        )?;
    }
    if rebuild && schema_version >= 14 {
        tx.execute_batch(document_text::REBUILD_TERMS)?;
    }
    commit_verified(tx, workspace, binding, verified)?;
    Ok(IndexStatus { schema_version })
}

fn commit_verified(
    tx: rusqlite::Transaction<'_>,
    workspace: &Path,
    binding: &Path,
    verified: &storage::Verified,
) -> Result<()> {
    #[cfg(test)]
    {
        tx.cache_flush()?;
        tests::checkpoint("publish");
    }
    let current = storage::verified(workspace, binding).map_err(IndexError::Verification)?;
    if current.bytes != verified.bytes || current.root != verified.root {
        return Err(IndexError::State);
    }
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct SearchHit {
    pub occurrence_id: String,
    pub path: String,
    pub sidecar: Option<String>,
    pub path_match: bool,
    pub sidecar_match: bool,
}

#[derive(Debug, Serialize)]
pub struct EnrichedSearchHit {
    #[serde(flatten)]
    pub hit: SearchHit,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub document_text_match: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extraction_match: Option<ExtractionMatch>,
}

#[derive(Debug, Serialize)]
pub struct IndexSearch {
    pub hits: Vec<EnrichedSearchHit>,
    pub without_current_text: usize,
    #[serde(skip)]
    pub withheld_text_hits: usize,
}

#[derive(Debug, Serialize)]
pub struct ExtractionMatch {
    pub attempt_id: extraction::AttemptId,
    pub generation: associations::Generation,
    pub profile: String,
    pub adapter_sha256: String,
    pub engine_sha256: String,
    pub model_sha256: String,
}

/// Search paths and paired sidecar text for a token phrase, also joining tokens for digit queries.
pub fn search_index(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    query: &str,
) -> Result<Vec<SearchHit>> {
    search(workspace, binding, state, query, false, |result| result.hit).map(|(hits, _, _)| hits)
}

/// Also search retained document text and successful extractions in the current snapshot.
pub fn search_index_with_extractions(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    query: &str,
) -> Result<Vec<EnrichedSearchHit>> {
    search_index_report(workspace, binding, state, query).map(|report| report.hits)
}

/// Include the number of unread supported paths and any withheld document-text hits.
pub fn search_index_report(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    query: &str,
) -> Result<IndexSearch> {
    let (hits, pending, withheld_text_hits) =
        search(workspace, binding, state, query, true, |result| result)?;
    Ok(IndexSearch {
        hits,
        without_current_text: pending + withheld_text_hits,
        withheld_text_hits,
    })
}

// Collect only matching IDs; the existing query still merges flags, checks stamps and sorts.
fn joined_ids(db: &Connection, query: &str, documents: bool) -> Result<Option<String>> {
    let Some(query) = joined_search::query(query) else {
        return Ok(None);
    };
    let documents = if documents {
        "UNION ALL SELECT 'documents', id, body FROM document_content c WHERE body!=''
         AND EXISTS (SELECT 1 FROM document_paths p WHERE p.size=c.size AND p.sha256=c.sha256)"
    } else {
        ""
    };
    let mut stmt = db.prepare(&format!(
        "SELECT 'paths', row_id, path FROM occurrences JOIN snapshot USING(row_id)
         UNION ALL SELECT 'sidecars', row_id, body FROM snapshot WHERE body!='' {documents}"
    ))?;
    let mut rows = stmt.query([])?;
    let mut hits: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let text = row.get_ref(2)?.as_str().map_err(|_| IndexError::Database)?;
        if joined_search::contains(text, &query) {
            hits.entry(row.get(0)?).or_default().push(row.get(1)?);
        }
    }
    serde_json::to_string(&hits)
        .map(Some)
        .map_err(|_| IndexError::Database)
}

fn search<T>(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    query: &str,
    enriched: bool,
    project: impl Fn(EnrichedSearchHit) -> T,
) -> Result<(Vec<T>, usize, usize)> {
    if query.len() > 4096 || query.trim().is_empty() || query.contains('\0') {
        return Err(IndexError::Query);
    }
    with_store(workspace, binding, state, false, |db, version, verified| {
        if version == 1 {
            return Err(IndexError::NotRefreshed);
        }
        let phrase = format!("\"{}\"", query.replace('"', "\"\""));
        let joined = joined_ids(db, query, enriched && version >= 14)?;
        let term_rows = |table, field, source| {
            let mut ids = format!("SELECT rowid FROM {table} WHERE {field} MATCH ?1");
            if joined.is_some() {
                // UNION, not UNION ALL: the existing phrase and the joined phrase can both match.
                ids += &format!(" UNION SELECT value FROM json_each(?2, '$.{source}')");
            }
            ids
        };
        let paths = term_rows("terms", "path", "paths");
        let sidecars = term_rows("terms", "body", "sidecars");
        // A unique root and linear retries allow at most one success per observation.
        let extracted = if enriched && version >= 7 {
            "SELECT row_id, attempt_id, generation, profile, observed_adapter, observed_engine, observed_model
             FROM extraction_terms JOIN extraction_attempts ON extraction_terms.rowid=sequence
             JOIN publication USING(generation) JOIN occurrences USING(occurrence_id)
             WHERE extraction_terms MATCH ?1 AND status='succeeded'"
        } else {
            "SELECT NULL,NULL,NULL,NULL,NULL,NULL,NULL WHERE FALSE"
        };
        let documents = if enriched && version >= 14 {
            let ids = term_rows("document_terms", "document_terms", "documents");
            format!(
                "SELECT p.row_id, p.size, p.stamp FROM ({ids}) matched
             JOIN document_content c ON matched.rowid=c.id AND c.body IS NOT NULL
             JOIN document_paths p USING(size,sha256)"
            )
        } else {
            "SELECT NULL,NULL,NULL WHERE FALSE".into()
        };
        let mut stmt = db.prepare(&format!(
            "WITH extracted(id, attempt, generation, profile, adapter, engine, model) AS ({extracted}),
             documents(id, size, stamp) AS ({documents}), hits AS (
                SELECT rowid AS id, 1 AS path_hit, 0 AS text_hit FROM ({paths})
                UNION ALL SELECT rowid, 0, 1 FROM ({sidecars})
                UNION ALL SELECT id, 0, 0 FROM extracted
                UNION ALL SELECT id, 0, 0 FROM documents
            ) SELECT occurrence_id, path, sidecar, max(path_hit), max(text_hit),
                     attempt, generation, profile, adapter, engine, model, documents.size, documents.stamp
              FROM occurrences JOIN snapshot USING(row_id) JOIN hits ON row_id=hits.id
              LEFT JOIN extracted USING(id) LEFT JOIN documents USING(id)
              GROUP BY row_id ORDER BY path COLLATE BINARY, occurrence_id"
        ))?;
        let pending = if enriched && version >= 14 {
            document_text::pending(db)?
        } else {
            0
        };
        let mut withheld = 0;
        let params: &[&dyn rusqlite::ToSql] = if let Some(joined) = &joined {
            &[&phrase, joined]
        } else {
            &[&phrase]
        };
        let rows = stmt.query_map(params, |r| {
            let path: String = r.get(1)?;
            let document_text_match = if let Some(size) = r.get(11)? {
                let stamp = document_text::Stamp {
                    size,
                    time_inode: r.get(12)?,
                };
                let current = verified.stat_file(&path).is_some_and(|stat| {
                    stat.st_nlink == 1 && document_text::Stamp::from(stat) == stamp
                });
                withheld += usize::from(!current);
                current
            } else {
                false
            };
            Ok(EnrichedSearchHit {
                hit: SearchHit {
                    occurrence_id: r.get(0)?,
                    path,
                    sidecar: r.get(2)?,
                    path_match: r.get(3)?,
                    sidecar_match: r.get(4)?,
                },
                document_text_match,
                extraction_match: if let Some(id) = r.get(5)? {
                    let digest = |i| r.get::<_, [u8; 32]>(i).map(|d| crate::baseline::hex(&d));
                    Some(ExtractionMatch {
                        attempt_id: extraction::AttemptId(id),
                        generation: associations::Generation(r.get(6)?),
                        profile: r.get(7)?,
                        adapter_sha256: digest(8)?,
                        engine_sha256: digest(9)?,
                        model_sha256: digest(10)?,
                    })
                } else {
                    None
                },
            })
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let row = row?;
            if row.document_text_match
                || row.hit.path_match
                || row.hit.sidecar_match
                || row.extraction_match.is_some()
            {
                hits.push(project(row));
            }
        }
        Ok((hits, pending, withheld))
    })
}
