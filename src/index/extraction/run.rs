use super::{
    AttemptId, ExtractionAttempt, Generation, IndexError, OccurrenceId, REPORT, Result, hex, report,
};
use crate::{
    adapter::Profile,
    index::{StoreMode, contents, scan::open_scan, with_checked_store},
    storage,
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};

/// Pins and absolute executable path come from trusted external setup, never a document.
pub struct ExtractionRequest<'a> {
    pub generation: &'a Generation,
    pub occurrence_id: &'a OccurrenceId,
    pub input_sha256: [u8; 32],
    pub executable: &'a Path,
    pub adapter_sha256: [u8; 32],
    pub engine_sha256: [u8; 32],
    pub model_sha256: [u8; 32],
    pub prior_id: Option<&'a AttemptId>,
}

fn measure(verified: &storage::Verified, path: &Path) -> Option<[u8; 32]> {
    if !path.is_absolute() {
        return None;
    }
    let file = storage::external(&verified.workspace, path)?;
    const LIMIT: u64 = 64 * 1024 * 1024;
    let mut hash = Sha256::new();
    let mut reader = file.take(LIMIT + 1);
    let mut buf = [0; 65536];
    while reader.limit() > 0 {
        let n = reader.read(&mut buf).ok()?;
        if n == 0 {
            return Some(hash.finalize().into());
        }
        hash.update(&buf[..n]);
    }
    None
}

/// Execute once under exclusive guards. Inspect history after any storage error:
/// a committed start is never resumed automatically. Synthetic embedded engine
/// only: the model is the executable's sibling with extension `model`.
pub fn extract_scan(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    r: &ExtractionRequest<'_>,
) -> Result<ExtractionAttempt> {
    extract(workspace, binding, state, r, Profile::Synthetic)
}

/// Run the fixed Tesseract 5 profile with an independently approved engine and
/// `eng.traineddata` in an absolute protected directory. Requires external
/// offline containment and trusted, quiescent provisioning. Not a sandbox.
pub fn extract_scan_tesseract(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    r: &ExtractionRequest<'_>,
    tessdata_dir: &Path,
) -> Result<ExtractionAttempt> {
    extract(
        workspace,
        binding,
        state,
        r,
        Profile::Tesseract(tessdata_dir),
    )
}

fn extract(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    r: &ExtractionRequest<'_>,
    profile: Profile<'_>,
) -> Result<ExtractionAttempt> {
    with_checked_store(
        workspace,
        binding,
        state,
        StoreMode::Write,
        |db, version, verified, recheck| {
            if version != 7 {
                return Err(IndexError::NotRefreshed);
            }
            let digest = hex(&r.input_sha256);
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let source = open_scan(&tx, verified, r.generation, r.occurrence_id, &digest)?;
            // Unique root and prior_id indexes exclude duplicate starts and branches.
            let start = "INSERT INTO extraction_attempts(generation,occurrence_id,input_sha256,profile,
                expected_adapter,expected_engine,expected_model,prior_id,status)
                SELECT ?1,?2,?3,'p5-stdin-utf8-v1',?4,?5,?6,?7,'started'
                WHERE ?7 IS NULL OR EXISTS (SELECT 1 FROM extraction_attempts
                    WHERE attempt_id=?7 AND status IN ('failed','started')
                    AND (generation,occurrence_id,input_sha256,expected_adapter,expected_engine,expected_model)
                        = (?1,?2,?3,?4,?5,?6))
                ON CONFLICT DO NOTHING RETURNING attempt_id";
            let id: String = tx
                .query_row(
                    start,
                    params![
                        r.generation.0,
                        r.occurrence_id.0,
                        r.input_sha256,
                        r.adapter_sha256,
                        r.engine_sha256,
                        r.model_sha256,
                        r.prior_id.map(|p| &p.0)
                    ],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or(IndexError::ExtractionConflict)?;
            // SQLite changes this connection-local counter for commits by other connections only.
            let data_version = |db: &rusqlite::Connection| {
                db.query_one("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            };
            let version_at_start = data_version(&tx)?;
            source.check(verified)?;
            recheck()?;
            #[cfg(test)]
            {
                tx.cache_flush()?;
                crate::index::tests::checkpoint("extraction_start");
            }
            tx.commit()?;

            let model_path = profile.model(r.executable);
            let observe = || {
                let engine = measure(verified, r.executable);
                (
                    profile.digest(engine),
                    engine,
                    measure(verified, &model_path),
                )
            };
            let (adapter, engine, model) = observe();
            let mut delivered = false;
            let mut outcome = match (adapter, engine, model) {
                (None, _, _) | (_, None, _) | (_, _, None) => Err("unavailable"),
                (Some(a), Some(e), Some(m))
                    if a != r.adapter_sha256 || e != r.engine_sha256 || m != r.model_sha256 =>
                {
                    Err("revision_mismatch")
                }
                _ => match profile.run_with_delivery(
                    r.executable,
                    source.scan.bytes(),
                    &mut delivered,
                ) {
                    Ok(text) if text.is_empty() || text.contains('\0') => Err("invalid_output"),
                    Ok(text) => Ok(text),
                    Err(crate::AdapterError::InvalidUtf8) => Err("invalid_output"),
                    Err(_) => Err("adapter_failed"),
                },
            };
            let delivered_sha256 =
                delivered.then(|| <[u8; 32]>::from(Sha256::digest(source.scan.bytes())));
            recheck()?;
            // Keep the actual pre-launch observations and pipe receipt even when
            // the adapter's installation can no longer vouch for its result.
            if (adapter, engine, model) != observe() {
                outcome = Err("adapter_failed");
            }
            contents(&state.join("index"), &["store.sqlite3"])?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if data_version(&tx)? != version_at_start {
                return Err(IndexError::ExtractionConflict);
            }
            match open_scan(&tx, verified, r.generation, r.occurrence_id, &digest)
                .and_then(|current| source.check_same(&current, verified))
            {
                Ok(()) => (),
                Err(IndexError::Source | IndexError::ScanTooLarge) => {
                    outcome = Err("source_changed")
                }
                Err(error) => return Err(error),
            }
            let (status, failure, text) = match outcome {
                Ok(text) => ("succeeded", None, Some(text)),
                Err(failure) => ("failed", Some(failure), None),
            };
            let finish = format!(
                "UPDATE extraction_attempts SET observed_adapter=?1,observed_engine=?2,
                observed_model=?3,delivered_sha256=?4,status=?5,failure=?6,retained_text=?7
                WHERE attempt_id=?8 AND status='started' RETURNING {REPORT}"
            );
            let result = tx.query_one(
                &finish,
                params![
                    adapter,
                    engine,
                    model,
                    delivered_sha256,
                    status,
                    failure,
                    text,
                    id
                ],
                report,
            )?;
            if text.is_some() {
                // A new attempt cannot own pre-existing terms. Require a rebuild
                // rather than letting FTS5 silently reuse a stale rowid.
                let written = tx.execute(
                    "INSERT INTO extraction_terms(rowid, body)
                     SELECT sequence, retained_text FROM extraction_attempts WHERE attempt_id=?
                     AND NOT EXISTS (SELECT 1 FROM extraction_terms WHERE rowid=sequence)",
                    [id],
                )?;
                if written != 1 {
                    return Err(IndexError::Database);
                }
            }
            recheck()?;
            #[cfg(test)]
            {
                tx.cache_flush()?;
                crate::index::tests::checkpoint("extraction_finish");
            }
            tx.commit()?;
            Ok(result)
        },
    ).map(|(attempt, _)| attempt)
}
