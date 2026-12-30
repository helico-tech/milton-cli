use super::{
    IndexError, Result,
    associations::{Generation, OccurrenceId},
    with_store,
};
use crate::baseline::hex;
use serde::Serialize;
use std::path::Path;

// Bundled SQLite skips parsing CHECK constraints on read-only opens. Apply exactly
// the same predicate when verifying history, independently of integrity_check.
const VALID: &str = "
    length(attempt_id)=32 AND length(CAST(attempt_id AS BLOB))=32 AND attempt_id NOT GLOB '*[^0-9a-f]*'
    AND length(generation)=32 AND length(CAST(generation AS BLOB))=32 AND generation NOT GLOB '*[^0-9a-f]*'
    AND length(occurrence_id)=32 AND length(CAST(occurrence_id AS BLOB))=32 AND occurrence_id NOT GLOB '*[^0-9a-f]*'
    AND length(input_sha256)=32 AND profile='p5-stdin-utf8-v1'
    AND length(expected_adapter)=32 AND length(expected_engine)=32 AND length(expected_model)=32
    AND (observed_adapter IS NULL OR length(observed_adapter)=32)
    AND (observed_engine IS NULL OR length(observed_engine)=32)
    AND (observed_model IS NULL OR length(observed_model)=32)
    AND status IN ('started','failed','succeeded')
    AND (status='failed')=(failure IS NOT NULL)
    AND (failure IS NULL OR failure IN ('unavailable','revision_mismatch','adapter_failed','source_changed','invalid_output'))
    AND (status='succeeded')=(retained_text IS NOT NULL)
    AND (retained_text IS NULL OR (length(CAST(retained_text AS BLOB)) BETWEEN 1 AND 1048576 AND instr(retained_text,char(0))=0))
    AND (status!='succeeded' OR delivered_sha256 IS NOT NULL)
    AND (delivered_sha256 IS NULL OR (delivered_sha256=input_sha256 AND status!='started'
        AND failure IS NOT 'unavailable' AND failure IS NOT 'revision_mismatch'
        AND observed_adapter IS expected_adapter AND observed_engine IS expected_engine AND observed_model IS expected_model))";

pub(super) fn migrate(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch(&format!("
    CREATE TABLE extraction_attempts (
        sequence INTEGER PRIMARY KEY,
        attempt_id TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
        prior_id TEXT UNIQUE REFERENCES extraction_attempts(attempt_id),
        generation TEXT NOT NULL,
        occurrence_id TEXT NOT NULL REFERENCES occurrences(occurrence_id),
        input_sha256 BLOB NOT NULL,
        profile TEXT NOT NULL,
        expected_adapter BLOB NOT NULL,
        expected_engine BLOB NOT NULL,
        expected_model BLOB NOT NULL,
        observed_adapter BLOB,
        observed_engine BLOB,
        observed_model BLOB,
        delivered_sha256 BLOB,
        status TEXT NOT NULL,
        failure TEXT,
        retained_text TEXT,
        CHECK({VALID})
    ) STRICT;
    CREATE UNIQUE INDEX extraction_roots ON extraction_attempts(generation,occurrence_id) WHERE prior_id IS NULL;
    PRAGMA user_version=6;"))?;
    Ok(())
}

pub(super) fn validate(db: &rusqlite::Connection) -> Result<()> {
    if db
        .prepare(&format!(
            "SELECT 1 FROM extraction_attempts WHERE ({VALID}) IS NOT TRUE"
        ))?
        .exists([])?
    {
        return Err(IndexError::Database);
    }
    // Occurrences survive removal; only the current generation has a live snapshot.
    if db
        .prepare(
            "SELECT 1 FROM extraction_attempts a JOIN publication USING(generation)
         WHERE NOT EXISTS (SELECT 1 FROM occurrences JOIN snapshot USING(row_id)
                           WHERE occurrence_id=a.occurrence_id)",
        )?
        .exists([])?
    {
        return Err(IndexError::Database);
    }
    // Foreign keys establish existence, not chronology or continuity across a retry.
    if db.prepare("SELECT 1 FROM extraction_attempts a JOIN extraction_attempts p ON a.prior_id=p.attempt_id
        WHERE p.sequence>=a.sequence OR p.status='succeeded'
           OR (p.generation,p.occurrence_id,p.input_sha256,p.expected_adapter,p.expected_engine,p.expected_model)
           != (a.generation,a.occurrence_id,a.input_sha256,a.expected_adapter,a.expected_engine,a.expected_model)")?.exists([])? {
        return Err(IndexError::Database);
    }
    // SQLite permits invalid UTF-8 even in STRICT TEXT. Borrow one bounded value at a time.
    let mut stmt = db
        .prepare("SELECT retained_text FROM extraction_attempts WHERE retained_text IS NOT NULL")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        row.get_ref(0)?.as_str().map_err(|_| IndexError::Database)?;
    }
    Ok(())
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct AttemptId(pub String);

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ExtractionStatus {
    Started,
    Failed { failure: String },
    Succeeded,
}

/// Digests are lowercase SHA-256. Missing observations are never filled from expectations.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ExtractionAttempt {
    pub attempt_id: AttemptId,
    pub prior_id: Option<AttemptId>,
    pub generation: Generation,
    pub occurrence_id: OccurrenceId,
    pub input_sha256: String,
    pub profile: String,
    pub expected_adapter: String,
    pub expected_engine: String,
    pub expected_model: String,
    pub observed_adapter: Option<String>,
    pub observed_engine: Option<String>,
    pub observed_model: Option<String>,
    pub delivered_sha256: Option<String>,
    #[serde(flatten)]
    pub status: ExtractionStatus,
}

/// Inspect all attempts in insertion order, without opening originals or returning derived text.
pub fn inspect_extraction_attempts(
    workspace: &Path,
    binding: &Path,
    state: &Path,
) -> Result<Vec<ExtractionAttempt>> {
    with_store(workspace, binding, state, false, |db, version, _| {
        if version < 6 {
            return Err(IndexError::NotRefreshed);
        }
        let mut stmt = db.prepare(&format!(
            "SELECT {REPORT} FROM extraction_attempts ORDER BY sequence"
        ))?;
        Ok(stmt
            .query_map([], report)?
            .collect::<rusqlite::Result<_>>()?)
    })
}

const REPORT: &str = "attempt_id,prior_id,generation,occurrence_id,input_sha256,profile,
    expected_adapter,expected_engine,expected_model,observed_adapter,observed_engine,
    observed_model,delivered_sha256,status,failure";

fn report(row: &rusqlite::Row<'_>) -> rusqlite::Result<ExtractionAttempt> {
    let digest = |name| row.get::<_, [u8; 32]>(name).map(|d| hex(&d));
    let observed = |name| {
        row.get::<_, Option<[u8; 32]>>(name)
            .map(|d| d.map(|d| hex(&d)))
    };
    let status = match row.get::<_, String>("status")?.as_str() {
        "started" => ExtractionStatus::Started,
        "failed" => ExtractionStatus::Failed {
            failure: row.get("failure")?,
        },
        "succeeded" => ExtractionStatus::Succeeded,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(ExtractionAttempt {
        attempt_id: AttemptId(row.get("attempt_id")?),
        prior_id: row.get::<_, Option<String>>("prior_id")?.map(AttemptId),
        generation: Generation(row.get("generation")?),
        occurrence_id: OccurrenceId(row.get("occurrence_id")?),
        input_sha256: digest("input_sha256")?,
        profile: row.get("profile")?,
        expected_adapter: digest("expected_adapter")?,
        expected_engine: digest("expected_engine")?,
        expected_model: digest("expected_model")?,
        observed_adapter: observed("observed_adapter")?,
        observed_engine: observed("observed_engine")?,
        observed_model: observed("observed_model")?,
        delivered_sha256: observed("delivered_sha256")?,
        status,
    })
}

mod configured;
pub use configured::extract_configured_scan;
mod run;
pub use run::{ExtractionRequest, extract_scan, extract_scan_tesseract};
