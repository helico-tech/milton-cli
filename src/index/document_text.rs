use super::{
    IndexError, Result, StoreMode, StoreSession, commit_checkpoint, use_checked_store, with_store,
};
use crate::storage::{self, Verified};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rustix::fs::{Stat, fstat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::Read,
    os::unix::fs::FileExt,
    path::Path,
};

mod tools;
use tools::{Format, HEADER_LIMIT, INPUT_LIMIT, Tools};

pub(super) const MIGRATION: &str = "
    CREATE TABLE document_content (
        id INTEGER PRIMARY KEY,
        size INTEGER NOT NULL CHECK(size BETWEEN 0 AND 134217728),
        sha256 BLOB NOT NULL CHECK(length(sha256)=32),
        body TEXT CHECK(length(CAST(body AS BLOB))<=16777216 AND instr(body,char(0))=0),
        failure TEXT CHECK(failure IN ('not_this_format','pdf_unreadable','recognition_failed',
                                       'timed_out','too_many_pages','output_limit')),
        pages TEXT NOT NULL CHECK(json_valid(pages)),
        failed_pages TEXT NOT NULL CHECK(json_valid(failed_pages)),
        languages TEXT,
        recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
        UNIQUE(size, sha256),
        CHECK(body IS NOT NULL OR failure IS NOT NULL)
    ) STRICT;
    CREATE TABLE document_paths (
        row_id INTEGER PRIMARY KEY REFERENCES occurrences,
        size INTEGER NOT NULL CHECK(size>=0),
        stamp BLOB NOT NULL CHECK(length(stamp)=24),
        sha256 BLOB,
        too_large INTEGER NOT NULL DEFAULT 0 CHECK(too_large IN (0,1)),
        FOREIGN KEY(size, sha256) REFERENCES document_content(size, sha256),
        CHECK(too_large=0 OR (size>134217728 AND sha256 IS NULL))
    ) STRICT;
    CREATE INDEX document_paths_content ON document_paths(size, sha256);
    CREATE VIRTUAL TABLE document_terms USING fts5(body, content='', contentless_delete=1);
    PRAGMA user_version=14;";

pub(super) fn ready(version: u32) -> Result<()> {
    (version >= 14)
        .then_some(())
        .ok_or(IndexError::NotRefreshed)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Stamp {
    pub size: i64,
    pub time_inode: [u8; 24],
}

impl From<Stat> for Stamp {
    fn from(stat: Stat) -> Self {
        // macOS may change ctime when a file is opened, without changing its bytes.
        let mut time_inode = [0; 24];
        for (slot, word) in time_inode.as_chunks_mut::<8>().0.iter_mut().zip([
            stat.st_ino.to_le_bytes(),
            stat.st_mtime.to_le_bytes(),
            stat.st_mtime_nsec.to_le_bytes(),
        ]) {
            *slot = word;
        }
        Self {
            size: stat.st_size,
            time_inode,
        }
    }
}

impl Stamp {
    fn open(self, verified: &Verified, path: &str) -> Option<File> {
        let file = verified.open_file(path)?;
        self.matches_file(&file).then_some(file)
    }

    fn matches_file(self, file: &File) -> bool {
        fstat(file).is_ok_and(|stat| stat.st_nlink == 1 && Self::from(stat) == self)
    }

    pub(super) fn matches(self, verified: &Verified, path: &str) -> bool {
        self.open(verified, path).is_some()
    }
}

pub(super) const REFRESH_PATH: &str = "
    INSERT INTO document_paths(row_id, size, stamp)
    SELECT row_id, ?1, ?2 FROM occurrences WHERE path=?3
    ON CONFLICT(row_id) DO UPDATE SET size=excluded.size, stamp=excluded.stamp, sha256=NULL, too_large=0
    WHERE (size, stamp) != (excluded.size, excluded.stamp)";

pub(super) const REBUILD_TERMS: &str = "
    DELETE FROM document_terms;
    INSERT INTO document_terms(rowid, body) SELECT id, body FROM document_content WHERE body!='';";

#[derive(Deserialize)]
struct Config {
    text: Option<TextConfig>,
}

#[derive(Deserialize)]
struct TextConfig {
    languages: Vec<String>,
}

fn configuration(verified: &Verified) -> Result<String> {
    let config: Config =
        toml::from_str(&verified.config).map_err(|_| IndexError::InvalidTextLanguages)?;
    let names = match config.text {
        Some(text) => text.languages,
        None => return Ok("eng".into()),
    };
    if names.is_empty()
        || names.iter().any(|name| {
            let name = name.strip_prefix("script/").unwrap_or(name);
            name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
    {
        return Err(IndexError::InvalidTextLanguages);
    }
    Ok(names.join("+"))
}

#[derive(Default, Debug, Serialize)]
pub struct DocumentRead {
    pub read: usize,
    pub already_read: usize,
    pub without_text: usize,
    pub without_text_paths: Vec<String>,
    pub failed: Vec<DocumentReadFailure>,
    pub skipped: BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "stop_code")]
    pub stopped: Option<IndexError>,
}

fn stop_code<S: serde::Serializer>(
    error: &Option<IndexError>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    error.as_ref().map(IndexError::code).serialize(serializer)
}

#[derive(Debug, Serialize)]
pub struct DocumentReadFailure {
    pub path: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_pages: Vec<usize>,
}

#[derive(Debug, Serialize)]
pub struct DocumentText {
    pub text: String,
    pub recognized_pages: Vec<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_pages: Vec<usize>,
    pub languages: Option<Vec<String>>,
    pub recorded_at: String,
}

pub fn read_document_text(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    archive_path: &str,
) -> Result<DocumentText> {
    with_store(workspace, binding, state, false, |db, version, verified| {
        ready(version)?;
        let path = if archive_path
            .strip_prefix(&verified.root)
            .is_some_and(|rest| rest.starts_with('/'))
            && db
                .prepare(
                    "SELECT 1 FROM occurrences JOIN document_paths USING(row_id) WHERE path=?",
                )?
                .exists([archive_path])?
        {
            archive_path.to_owned()
        } else {
            format!("{}/{archive_path}", verified.root)
        };
        let (size, time_inode, text, pages, failed, languages, recorded_at): (
            i64,
            [u8; 24],
            String,
            String,
            String,
            Option<String>,
            String,
        ) = db
            .query_row(
                "SELECT p.size,p.stamp,c.body,c.pages,c.failed_pages,c.languages,c.recorded_at
             FROM document_paths p JOIN occurrences USING(row_id)
             JOIN document_content c USING(size,sha256) WHERE path=? AND c.body IS NOT NULL",
                [&path],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .optional()?
            .ok_or(IndexError::DocumentTextUnavailable)?;
        if !(Stamp { size, time_inode }).matches(verified, &path) {
            return Err(IndexError::DocumentTextUnavailable);
        }
        Ok(DocumentText {
            text,
            recognized_pages: serde_json::from_str::<Vec<usize>>(&pages)
                .map_err(|_| IndexError::Database)?,
            failed_pages: serde_json::from_str(&failed).map_err(|_| IndexError::Database)?,
            languages: languages.map(|value| value.split('+').map(str::to_owned).collect()),
            recorded_at,
        })
    })
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct Key {
    size: i64,
    sha: [u8; 32],
}

pub(super) struct FilingText {
    pub body: Option<String>,
    pub recorded_at: String,
    pub recognized_pages: Vec<usize>,
    pub failed_pages: Vec<usize>,
    pub failure: Option<String>,
}

/// Consult the outcome for the bytes just hashed by filing, never a path cache.
pub(super) fn for_filing(
    db: &Connection,
    name: &str,
    file: &File,
    size: i64,
    sha: &[u8; 32],
) -> Result<Option<FilingText>> {
    // `index read` never reads these, so do not ask for it.
    if size > INPUT_LIMIT {
        return Ok(None);
    }
    if !Format::expected(&extension(name)) {
        let mut header = [0; HEADER_LIMIT];
        let header = &mut header[..size.min(HEADER_LIMIT as i64) as usize];
        file.read_exact_at(header, 0)
            .map_err(|_| IndexError::DocumentChanged)?;
        if Format::detect(header).is_none() {
            return Ok(None);
        }
    }
    let mut statement = db.prepare(
        "SELECT substr(body,1,?3), recorded_at, pages, failed_pages, failure
         FROM document_content WHERE size=?1 AND sha256=?2",
    )?;
    // Fetch enough characters to determine whether the byte limit cuts the text.
    let mut rows = statement.query((size, sha, crate::preview::TEXT_LIMIT as i64 + 1))?;
    let row = rows.next()?.ok_or(IndexError::DocumentTextNotRead)?;
    let pages = |i| {
        serde_json::from_str(row.get_ref(i)?.as_str().map_err(|_| IndexError::Database)?)
            .map_err(|_| IndexError::Database)
    };
    Ok(Some(FilingText {
        body: row.get(0)?,
        recorded_at: row.get(1)?,
        recognized_pages: pages(2)?,
        failed_pages: pages(3)?,
        failure: row.get(4)?,
    }))
}

pub(super) fn link_filed(db: &Connection, path: &str, stamp: Stamp, sha: [u8; 32]) -> Result<()> {
    db.execute(
        "INSERT INTO occurrences(path) SELECT ?1 WHERE EXISTS
         (SELECT 1 FROM document_content WHERE size=?2 AND sha256=?3)
         ON CONFLICT(path) DO NOTHING",
        (path, stamp.size, sha),
    )?;
    db.execute(
        "INSERT INTO document_paths(row_id,size,stamp,sha256)
         SELECT row_id,size,?4,sha256 FROM occurrences, document_content
         WHERE path=?1 AND size=?2 AND sha256=?3
         ON CONFLICT(row_id) DO UPDATE SET size=excluded.size, stamp=excluded.stamp,
             sha256=excluded.sha256, too_large=0",
        (path, stamp.size, sha, stamp.time_inode),
    )?;
    Ok(())
}

struct Original {
    row_id: i64,
    path: String,
    stamp: Stamp,
    sha: Option<[u8; 32]>,
    too_large: bool,
}

#[derive(Clone)]
struct Issue {
    reason: String,
    pages: Vec<usize>,
}

impl From<&str> for Issue {
    fn from(reason: &str) -> Self {
        Self {
            reason: reason.into(),
            pages: Vec::new(),
        }
    }
}

#[derive(Default)]
struct Outcome {
    text: Option<String>,
    pages: Vec<usize>,
    used_ocr: bool,
    issue: Option<Issue>,
}

impl Outcome {
    fn failure(reason: &str) -> Self {
        Self {
            issue: Some(reason.into()),
            ..Self::default()
        }
    }

    fn recorded(&self) -> Recorded {
        if let Some(issue) = &self.issue {
            Recorded::Failed(issue.clone())
        } else if self.text.as_ref().is_some_and(String::is_empty) {
            Recorded::Empty
        } else {
            Recorded::Text
        }
    }
}

#[derive(Clone)]
enum Recorded {
    Text,
    Empty,
    Failed(Issue),
}

impl Recorded {
    fn report(self, summary: &mut DocumentRead, path: &str, reused: bool) -> Option<Issue> {
        match self {
            Self::Text if reused => summary.already_read += 1,
            Self::Text => summary.read += 1,
            Self::Empty => {
                summary.without_text += 1;
                summary.without_text_paths.push(path.into());
            }
            Self::Failed(issue) => return Some(issue),
        }
        None
    }
}

type Outcomes = HashMap<Key, Recorded>;

enum Work {
    Failure(&'static str),
    Skip(String),
    Oversized { cached: bool },
    Current(Recorded),
    Read(Option<Format>),
}

fn extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|v| v.to_str())
        .filter(|v| !v.is_empty())
        .unwrap_or("(none)")
        .to_ascii_lowercase()
}

pub(super) fn companion(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|name| name.starts_with("._"))
}

pub(super) fn pending(db: &Connection) -> Result<usize> {
    let mut statement = db.prepare(
        "SELECT path FROM document_paths JOIN occurrences USING(row_id)
         WHERE sha256 IS NULL AND too_large=0",
    )?;
    let paths = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut count = 0;
    for path in paths {
        let path = path?;
        count += usize::from(!companion(&path) && Format::expected(&extension(&path)));
    }
    Ok(count)
}

fn originals(db: &Connection) -> Result<Vec<Original>> {
    let mut paths = db.prepare(
        "SELECT row_id, path, size, stamp, sha256, too_large
        FROM snapshot JOIN occurrences USING(row_id) JOIN document_paths USING(row_id)
        ORDER BY path COLLATE BINARY",
    )?;
    Ok(paths
        .query_map([], |row| {
            Ok(Original {
                row_id: row.get(0)?,
                path: row.get(1)?,
                stamp: Stamp {
                    size: row.get(2)?,
                    time_inode: row.get(3)?,
                },
                sha: row.get(4)?,
                too_large: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn cached_outcomes(db: &Connection, languages: &str, retry: bool) -> Result<Outcomes> {
    // Capture only outcome metadata for published sizes, never bodies. This also
    // covers results at removed paths that might match a new or moved original.
    let mut stmt = db.prepare(
        "SELECT size, sha256, failure, languages, body IS '', failed_pages FROM document_content
         WHERE size IN (SELECT size FROM document_paths)",
    )?;
    let mut rows = stmt.query([])?;
    let mut outcomes = HashMap::new();
    while let Some(row) = rows.next()? {
        let language: Option<String> = row.get(3)?;
        let reason: Option<String> = row.get(2)?;
        if language.as_deref().is_some_and(|value| value != languages)
            || (retry && reason.is_some())
        {
            continue;
        }
        let recorded = if let Some(reason) = reason {
            let pages =
                serde_json::from_str(row.get_ref(5)?.as_str().map_err(|_| IndexError::Database)?)
                    .map_err(|_| IndexError::Database)?;
            Recorded::Failed(Issue { reason, pages })
        } else if row.get(4)? {
            Recorded::Empty
        } else {
            Recorded::Text
        };
        outcomes.insert(
            Key {
                size: row.get(0)?,
                sha: row.get(1)?,
            },
            recorded,
        );
    }
    Ok(outcomes)
}

impl Original {
    fn unavailable(&self, verified: &Verified) -> &'static str {
        match verified.stat_file(&self.path) {
            Some(stat) if Stamp::from(stat) == self.stamp && stat.st_nlink != 1 => "multiple_links",
            Some(stat) if Stamp::from(stat) == self.stamp => "cannot_open",
            _ => "refresh_required",
        }
    }

    fn open(&self, verified: &Verified) -> std::result::Result<File, &'static str> {
        self.stamp
            .open(verified, &self.path)
            .ok_or_else(|| self.unavailable(verified))
    }

    fn plan(&self, verified: &Verified, outcomes: &Outcomes, retry: bool) -> Work {
        let mut file = match self.open(verified) {
            Ok(file) => file,
            Err(reason) => return Work::Failure(reason),
        };
        let ext = extension(&self.path);
        if self.stamp.size > INPUT_LIMIT {
            return if Format::expected(&ext) {
                Work::Oversized {
                    cached: self.too_large && !retry,
                }
            } else {
                Work::Skip(ext)
            };
        }
        if let Some(sha) = self.sha
            && let Some(recorded) = outcomes.get(&Key {
                size: self.stamp.size,
                sha,
            })
        {
            return Work::Current(recorded.clone());
        }
        let mut header = [0; HEADER_LIMIT];
        let head = &mut header[..(self.stamp.size as usize).min(HEADER_LIMIT)];
        if file.read_exact(head).is_err() {
            return Work::Failure(self.unavailable(verified));
        }
        let format = Format::detect(head);
        if format.is_none() && !Format::expected(&ext) {
            return Work::Skip(ext);
        }
        Work::Read(format)
    }

    fn input(
        &self,
        verified: &Verified,
        format: Option<Format>,
    ) -> std::result::Result<(Key, Vec<u8>), &'static str> {
        let mut file = self.open(verified)?;
        let size = usize::try_from(self.stamp.size)
            .ok()
            .filter(|&n| n <= INPUT_LIMIT as usize)
            .ok_or("refresh_required")?;
        let mut bytes = vec![0; size];
        file.read_exact(&mut bytes)
            .map_err(|_| self.unavailable(verified))?;
        if file
            .read(&mut [0])
            .map_err(|_| self.unavailable(verified))?
            != 0
            || !self.stamp.matches_file(&file)
            || Format::detect(&bytes) != format
        {
            return Err("refresh_required");
        }
        let sha = Sha256::digest(&bytes).into();
        Ok((
            Key {
                size: self.stamp.size,
                sha,
            },
            bytes,
        ))
    }
}

fn same_storage(expected: &Verified, observed: &Verified) -> Result<()> {
    if expected.bytes != observed.bytes || expected.root != observed.root {
        return Err(IndexError::State);
    }
    Ok(())
}

struct Reader<'a> {
    workspace: &'a Path,
    binding: &'a Path,
    state: &'a Path,
    verified: Verified,
    languages: String,
    session: Option<StoreSession>,
}

impl Reader<'_> {
    fn check_storage(&self) -> Result<()> {
        let fresh =
            storage::verified(self.workspace, self.binding).map_err(IndexError::Verification)?;
        same_storage(&self.verified, &fresh)
    }

    fn save(
        &mut self,
        original: &Original,
        key: Option<Key>,
        outcome: Option<&Outcome>,
    ) -> Result<Option<Issue>> {
        use_checked_store(
            self.workspace,
            self.binding,
            self.state,
            StoreMode::DocumentSave,
            Some(&mut self.session),
            |db, version, verified, recheck| {
                ready(version)?;
                same_storage(&self.verified, verified)?;
                let stamp = original.stamp;
                let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
                if !tx
                    .prepare("SELECT 1 FROM document_paths WHERE row_id=? AND size=? AND stamp=?")?
                    .exists(params![original.row_id, stamp.size, stamp.time_inode])?
                {
                    recheck()?;
                    return Ok(Some("refresh_required".into()));
                }
                if configuration(verified).as_deref().ok() != Some(&self.languages) {
                    return Err(IndexError::DocumentLanguagesChanged);
                }
                if let Some(key) = key {
                    if let Some(outcome) = outcome {
                        retain(&tx, key, outcome, &self.languages)?;
                    }
                    tx.execute(
                        "UPDATE document_paths SET sha256=? WHERE row_id=?",
                        params![key.sha, original.row_id],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE document_paths SET too_large=1 WHERE row_id=?",
                        [original.row_id],
                    )?;
                }
                #[cfg(test)]
                super::tests::checkpoint("document_text_before_recheck");
                recheck()?;
                if let Err(reason) = original.open(verified) {
                    return Ok(Some(reason.into()));
                }
                commit_checkpoint(tx, "document_text_commit")?;
                Ok(None)
            },
        )
        .map(|(issue, _)| issue)
    }
}

fn retain(db: &Connection, key: Key, value: &Outcome, languages: &str) -> Result<()> {
    let text = value.text.as_deref();
    let failure = value.issue.as_ref().map(|issue| issue.reason.as_str());
    let pages = serde_json::to_string(&value.pages).map_err(|_| IndexError::Database)?;
    let failed = value
        .issue
        .as_ref()
        .map_or(&[][..], |issue| issue.pages.as_slice());
    let failed_pages = serde_json::to_string(failed).map_err(|_| IndexError::Database)?;
    let languages = value.used_ocr.then_some(languages);
    let id = db.query_row("INSERT INTO document_content(size,sha256,body,failure,pages,failed_pages,languages)
        VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(size,sha256) DO UPDATE SET
        body=excluded.body,failure=excluded.failure,pages=excluded.pages,failed_pages=excluded.failed_pages,
        languages=excluded.languages,recorded_at=excluded.recorded_at
        WHERE coalesce(excluded.body, '') != '' OR coalesce(document_content.body, '') = ''
        RETURNING id",
        params![key.size, key.sha, text, failure, pages, failed_pages, languages], |r| r.get::<_, i64>(0)).optional()?;
    let Some(id) = id else { return Ok(()) };
    db.execute("DELETE FROM document_terms WHERE rowid=?", [id])?;
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        db.execute(
            "INSERT INTO document_terms(rowid,body) VALUES(?,?)",
            params![id, text],
        )?;
    }
    Ok(())
}

/// Read the published originals. Full reads and tools run without either store
/// guard; each completed result or reused path match is committed separately.
/// Progress is called with the path, position and total before each full read.
pub fn read_documents(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    retry: bool,
    mut progress: impl FnMut(&str, usize, usize),
) -> Result<DocumentRead> {
    let verified = storage::verified(workspace, binding).map_err(IndexError::Verification)?;
    let (languages, originals, mut outcomes) =
        with_store(workspace, binding, state, false, |db, version, current| {
            ready(version)?;
            same_storage(&verified, current)?;
            let languages = configuration(current)?;
            let outcomes = cached_outcomes(db, &languages, retry)?;
            Ok((languages, originals(db)?, outcomes))
        })?;
    let plan: Vec<_> = originals
        .into_iter()
        .map(|original| {
            let work = original.plan(&verified, &outcomes, retry);
            (original, work)
        })
        .collect();
    let mut reader = Reader {
        workspace,
        binding,
        state,
        verified,
        languages,
        session: None,
    };
    reader.check_storage()?;
    let tools = plan
        .iter()
        .filter_map(|(_, work)| match work {
            Work::Read(format) => *format,
            _ => None,
        })
        .max_by_key(|format| *format == Format::Pdf)
        .map(|format| Tools::check(format == Format::Pdf, &reader.languages))
        .transpose()?;
    reader.check_storage()?;
    let total = plan
        .iter()
        .filter(|(_, work)| matches!(work, Work::Read(_)))
        .count();
    let mut position = 0;
    let mut summary = DocumentRead::default();
    for (original, work) in plan {
        let step = (|| -> Result<Option<Issue>> {
            let work = if matches!(work, Work::Failure(_) | Work::Read(_)) {
                work
            } else {
                match original.open(&reader.verified) {
                    Ok(_) => work,
                    Err(reason) => Work::Failure(reason),
                }
            };
            let issue = match work {
                Work::Failure(reason) => {
                    reader.check_storage()?;
                    Some(reason.into())
                }
                Work::Skip(ext) => {
                    *summary.skipped.entry(ext).or_default() += 1;
                    None
                }
                Work::Oversized { cached } => {
                    if !cached && let Some(issue) = reader.save(&original, None, None)? {
                        return Ok(Some(issue));
                    }
                    Some("too_large".into())
                }
                Work::Current(recorded) => recorded.report(&mut summary, &original.path, true),
                Work::Read(format) => {
                    position += 1;
                    progress(&original.path, position, total);
                    let (key, bytes) = match original.input(&reader.verified, format) {
                        Ok(input) => input,
                        Err(reason) => {
                            reader.check_storage()?;
                            return Ok(Some(reason.into()));
                        }
                    };
                    if let Some(recorded) = outcomes.get(&key) {
                        if original.sha != Some(key.sha)
                            && let Some(issue) = reader.save(&original, Some(key), None)?
                        {
                            return Ok(Some(issue));
                        }
                        return Ok(recorded.clone().report(&mut summary, &original.path, true));
                    }
                    let mut outcome = match format {
                        None => Outcome::failure("not_this_format"),
                        Some(format) => tools
                            .as_ref()
                            .expect("preflight for every pending format")
                            .read(format, &bytes, &reader.languages)?,
                    };
                    if let Some(body) = &mut outcome.text
                        && body.trim().is_empty()
                    {
                        body.clear();
                    }
                    if let Some(issue) = reader.save(&original, Some(key), Some(&outcome))? {
                        return Ok(Some(issue));
                    }
                    let recorded = outcome.recorded();
                    outcomes.insert(key, recorded.clone());
                    recorded.report(&mut summary, &original.path, false)
                }
            };
            Ok(issue)
        })();
        match step {
            Ok(Some(issue)) => summary.failed.push(DocumentReadFailure {
                path: original.path,
                reason: issue.reason,
                failed_pages: issue.pages,
            }),
            Ok(None) => (),
            Err(error) => {
                summary.stopped = Some(error);
                break;
            }
        }
    }
    Ok(summary)
}
