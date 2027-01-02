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
    path::Path,
};

mod tools;
use tools::{Format, INPUT_LIMIT, Tools};

pub(super) const MIGRATION: &str = "
    CREATE TABLE document_content (
        id INTEGER PRIMARY KEY,
        size INTEGER NOT NULL CHECK(size BETWEEN 0 AND 134217728),
        sha256 BLOB NOT NULL CHECK(length(sha256)=32),
        body TEXT CHECK(length(CAST(body AS BLOB))<=16777216 AND instr(body,char(0))=0),
        failure TEXT CHECK(failure IN ('not_this_format','pdf_unreadable','recognition_failed',
                                       'timed_out','too_many_pages','output_limit')),
        pages TEXT NOT NULL CHECK(json_valid(pages)),
        languages TEXT,
        recorded_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
        UNIQUE(size, sha256),
        CHECK((body IS NULL) != (failure IS NULL))
    ) STRICT;
    CREATE TABLE document_paths (
        row_id INTEGER PRIMARY KEY REFERENCES occurrences,
        size INTEGER NOT NULL CHECK(size>=0),
        stamp BLOB NOT NULL CHECK(length(stamp)=40),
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
    pub times_inode: [u8; 40],
}

impl From<Stat> for Stamp {
    fn from(stat: Stat) -> Self {
        // Ignore atime and device numbers. An archive can be remounted on another device number.
        let mut times_inode = [0; 40];
        for (slot, word) in times_inode.as_chunks_mut::<8>().0.iter_mut().zip([
            stat.st_ino.to_le_bytes(),
            stat.st_mtime.to_le_bytes(),
            stat.st_mtime_nsec.to_le_bytes(),
            stat.st_ctime.to_le_bytes(),
            stat.st_ctime_nsec.to_le_bytes(),
        ]) {
            *slot = word;
        }
        Self {
            size: stat.st_size,
            times_inode,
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
}

#[derive(Debug, Serialize)]
pub struct DocumentText {
    pub text: String,
    pub recognized_pages: Vec<usize>,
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
        let path = format!("{}/{archive_path}", verified.root);
        let (size, times_inode, text, pages, languages, recorded_at): (
            i64,
            [u8; 40],
            String,
            String,
            Option<String>,
            String,
        ) = db
            .query_row(
                "SELECT p.size,p.stamp,c.body,c.pages,c.languages,c.recorded_at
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
                    ))
                },
            )
            .optional()?
            .ok_or(IndexError::DocumentTextUnavailable)?;
        if !(Stamp { size, times_inode }).matches(verified, &path) {
            return Err(IndexError::DocumentTextUnavailable);
        }
        Ok(DocumentText {
            text,
            recognized_pages: serde_json::from_str::<Vec<usize>>(&pages)
                .map_err(|_| IndexError::Database)?,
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

struct Original {
    row_id: i64,
    path: String,
    stamp: Stamp,
    sha: Option<[u8; 32]>,
    too_large: bool,
}

struct Outcome {
    text: std::result::Result<String, &'static str>,
    pages: Vec<usize>,
    used_ocr: bool,
}

impl Outcome {
    fn failure(reason: &'static str) -> Self {
        Self {
            text: Err(reason),
            pages: Vec::new(),
            used_ocr: false,
        }
    }
}

struct Cached {
    failure: Option<String>,
    languages: Option<String>,
}

impl Cached {
    fn usable(&self, languages: &str, retry: bool) -> bool {
        self.languages
            .as_deref()
            .is_none_or(|value| value == languages)
            && (!retry || self.failure.is_none())
    }
}

type Outcomes = HashMap<Key, Option<String>>;

enum Work {
    Refresh,
    Skip(String),
    Oversized { cached: bool },
    Current(Option<String>),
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
                    times_inode: row.get(3)?,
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
        "SELECT size, sha256, failure, languages FROM document_content
         WHERE size IN (SELECT size FROM document_paths)",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            Key {
                size: row.get(0)?,
                sha: row.get(1)?,
            },
            Cached {
                failure: row.get(2)?,
                languages: row.get(3)?,
            },
        ))
    })?;
    let mut outcomes = HashMap::new();
    for row in rows {
        let (key, cached) = row?;
        if cached.usable(languages, retry) {
            outcomes.insert(key, cached.failure);
        }
    }
    Ok(outcomes)
}

impl Original {
    fn plan(&self, verified: &Verified, outcomes: &Outcomes, retry: bool) -> Work {
        let Some(mut file) = self.stamp.open(verified, &self.path) else {
            return Work::Refresh;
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
            && let Some(failure) = outcomes.get(&Key {
                size: self.stamp.size,
                sha,
            })
        {
            return Work::Current(failure.clone());
        }
        let mut header = [0; 8];
        let head = &mut header[..(self.stamp.size as usize).min(8)];
        if file.read_exact(head).is_err() {
            return Work::Refresh;
        }
        let format = Format::detect(head);
        if format.is_none() && !Format::expected(&ext) {
            return Work::Skip(ext);
        }
        Work::Read(format)
    }

    fn input(&self, verified: &Verified, format: Option<Format>) -> Option<(Key, Vec<u8>)> {
        let mut file = self.stamp.open(verified, &self.path)?;
        let size = usize::try_from(self.stamp.size)
            .ok()
            .filter(|&n| n <= INPUT_LIMIT as usize)?;
        let mut bytes = vec![0; size];
        file.read_exact(&mut bytes).ok()?;
        if file.read(&mut [0]).ok()? != 0
            || !self.stamp.matches_file(&file)
            || Format::detect(&bytes) != format
        {
            return None;
        }
        let sha = Sha256::digest(&bytes).into();
        if self.sha.is_some_and(|previous| previous != sha) {
            return None;
        }
        Some((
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
    ) -> Result<bool> {
        use_checked_store(self.workspace, self.binding, self.state, StoreMode::Write, Some(&mut self.session), |db, version, verified, recheck| {
            ready(version)?;
            same_storage(&self.verified, verified)?;
            let stamp = original.stamp;
            let condition = params![original.row_id, stamp.size, stamp.times_inode];
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if !tx.prepare("SELECT 1 FROM document_paths WHERE row_id=?1 AND size=?2 AND stamp=?3")?.exists(condition)?
                || !stamp.matches(verified, &original.path)
            {
                recheck()?;
                return Ok(false);
            }
            if let Some(key) = key {
                if let Some(value) = outcome {
                    if value.used_ocr && configuration(verified)? != self.languages {
                        return Err(IndexError::InvalidTextLanguages);
                    }
                    let text = value.text.as_deref().ok();
                    let failure = value.text.as_ref().err();
                    let pages = serde_json::to_string(&value.pages).map_err(|_| IndexError::Database)?;
                    let languages = value.used_ocr.then_some(&self.languages);
                    let id: i64 = tx.query_one("INSERT INTO document_content(size,sha256,body,failure,pages,languages)
                        VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(size,sha256) DO UPDATE SET
                        body=excluded.body,failure=excluded.failure,pages=excluded.pages,languages=excluded.languages,
                        recorded_at=excluded.recorded_at RETURNING id", params![key.size, key.sha, text, failure, pages, languages], |r| r.get(0))?;
                    tx.execute("DELETE FROM document_terms WHERE rowid=?", [id])?;
                    if let Some(text) = text.filter(|text| !text.is_empty()) {
                        tx.execute("INSERT INTO document_terms(rowid,body) VALUES(?,?)", params![id, text])?;
                    }
                }
                tx.execute("UPDATE document_paths SET sha256=? WHERE row_id=?", params![key.sha, original.row_id])?;
            } else {
                tx.execute("UPDATE document_paths SET too_large=1 WHERE row_id=?", [original.row_id])?;
            }
            recheck()?;
            if !stamp.matches(verified, &original.path) { return Ok(false); }
            commit_checkpoint(tx, "document_text_commit")?;
            Ok(true)
        }).map(|(saved, _)| saved)
    }
}

/// Per-file progress. Cached paths and unsupported formats are counted in the
/// final report, but do not produce progress events.
pub enum DocumentReadProgress<'a> {
    Reading { position: usize, total: usize },
    Failed(&'a str),
}

/// Read the published originals. Full reads and tools run without either store
/// guard; each completed result or reused path match is committed separately.
pub fn read_documents(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    retry: bool,
    mut progress: impl FnMut(&str, DocumentReadProgress<'_>),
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
        let step = (|| -> Result<Option<String>> {
            if matches!(work, Work::Refresh)
                || (!matches!(work, Work::Read(_))
                    && !original.stamp.matches(&reader.verified, &original.path))
            {
                reader.check_storage()?;
                return Ok(Some("refresh_required".into()));
            }
            match work {
                Work::Refresh => unreachable!(),
                Work::Skip(ext) => *summary.skipped.entry(ext).or_default() += 1,
                Work::Oversized { cached } => {
                    let saved = cached || reader.save(&original, None, None)?;
                    return Ok(Some(
                        if saved {
                            "too_large"
                        } else {
                            "refresh_required"
                        }
                        .into(),
                    ));
                }
                Work::Current(failure) => {
                    if failure.is_some() {
                        return Ok(failure);
                    }
                    summary.already_read += 1;
                }
                Work::Read(format) => {
                    position += 1;
                    progress(
                        &original.path,
                        DocumentReadProgress::Reading { position, total },
                    );
                    let Some((key, bytes)) = original.input(&reader.verified, format) else {
                        reader.check_storage()?;
                        return Ok(Some("refresh_required".into()));
                    };
                    if let Some(failure) = outcomes.get(&key) {
                        if original.sha.is_none() && !reader.save(&original, Some(key), None)? {
                            return Ok(Some("refresh_required".into()));
                        }
                        if failure.is_some() {
                            return Ok(failure.clone());
                        }
                        summary.already_read += 1;
                        return Ok(None);
                    }
                    let mut outcome = match format {
                        None => Outcome::failure("not_this_format"),
                        Some(format) => tools
                            .as_ref()
                            .expect("preflight for every pending format")
                            .read(format, &bytes, &reader.languages),
                    };
                    if let Ok(body) = &mut outcome.text
                        && body.trim().is_empty()
                    {
                        body.clear();
                    }
                    if !reader.save(&original, Some(key), Some(&outcome))? {
                        return Ok(Some("refresh_required".into()));
                    }
                    outcomes.insert(
                        key,
                        outcome.text.as_ref().err().map(|reason| (*reason).into()),
                    );
                    match outcome.text {
                        Ok(text) if text.is_empty() => summary.without_text += 1,
                        Ok(_) => summary.read += 1,
                        Err(reason) => return Ok(Some(reason.into())),
                    }
                }
            }
            Ok(None)
        })();
        match step {
            Ok(Some(reason)) => {
                progress(&original.path, DocumentReadProgress::Failed(&reason));
                summary.failed.push(DocumentReadFailure {
                    path: original.path,
                    reason,
                });
            }
            Ok(None) => (),
            Err(error) => {
                summary.stopped = Some(error);
                break;
            }
        }
    }
    Ok(summary)
}
