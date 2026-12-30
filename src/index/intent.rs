use super::{IndexError, Result, commit_verified, with_store};
use crate::baseline::{hex, observe};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) const MIGRATION: &str = "
    CREATE TABLE pending_append (
        slot INTEGER PRIMARY KEY CHECK(slot=1),
        changeset_id TEXT NOT NULL DEFAULT (lower(hex(randomblob(16))))
            CHECK(length(changeset_id)=32 AND changeset_id NOT GLOB '*[^0-9a-f]*'),
        origin TEXT NOT NULL CHECK(origin='caller_request'),
        binding_sha256 TEXT NOT NULL,
        archive_root TEXT NOT NULL,
        original TEXT NOT NULL,
        original_sha256 TEXT NOT NULL,
        sidecar TEXT NOT NULL CHECK(sidecar=original || '.md'),
        expected_sha256 TEXT NOT NULL,
        proposed_sha256 TEXT NOT NULL,
        prior BLOB NOT NULL,
        suffix BLOB NOT NULL CHECK(length(suffix) BETWEEN 1 AND 4096),
        CHECK(length(prior)+length(suffix)<=1048576)
    ) STRICT;
    PRAGMA user_version=4;";

/// Pending recovery evidence, not an approval or a completed change.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PendingAppend {
    pub changeset_id: String,
    pub origin: String,
    pub binding_sha256: String,
    pub archive_root: String,
    pub original: String,
    pub original_sha256: String,
    pub sidecar: String,
    pub expected_sha256: String,
    pub proposed_sha256: String,
}

fn pending(db: &Connection, verified: &crate::storage::Verified) -> Result<Option<PendingAppend>> {
    let record = db
        .query_one(
            "SELECT changeset_id, origin, binding_sha256, archive_root, original,
                    original_sha256, sidecar, expected_sha256, proposed_sha256 FROM pending_append",
            [],
            |r| {
                Ok(PendingAppend {
                    changeset_id: r.get(0)?,
                    origin: r.get(1)?,
                    binding_sha256: r.get(2)?,
                    archive_root: r.get(3)?,
                    original: r.get(4)?,
                    original_sha256: r.get(5)?,
                    sidecar: r.get(6)?,
                    expected_sha256: r.get(7)?,
                    proposed_sha256: r.get(8)?,
                })
            },
        )
        .optional()?;
    if let Some(row) = &record
        && (row.archive_root != verified.root
            || row.binding_sha256 != hex(&Sha256::digest(verified.bytes)))
    {
        return Err(IndexError::State);
    }
    Ok(record)
}

/// Explicit expectations from a trusted observation of a disposable synthetic pair.
pub struct SidecarAppend<'a> {
    pub binding_sha256: &'a str,
    pub archive_root: &'a str,
    pub original: &'a str,
    pub original_sha256: &'a str,
    pub sidecar: &'a str,
    pub expected_sha256: &'a str,
    pub suffix: &'a str,
}

/// Record a literal append in private state only. Never write archive files.
pub fn prepare_sidecar_append(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    request: &SidecarAppend<'_>,
) -> Result<PendingAppend> {
    if !(1..=4096).contains(&request.suffix.len()) || request.suffix.contains('\0') {
        return Err(IndexError::InvalidAppend);
    }
    with_store(workspace, binding, state, true, |db, version, verified| {
        if version < 4 {
            return Err(IndexError::NotRefreshed);
        }
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if verified.root != request.archive_root
            || hex(&Sha256::digest(verified.bytes)) != request.binding_sha256
        {
            return Err(IndexError::Source);
        }
        let observed = observe(verified).map_err(|_| IndexError::Source)?;
        if !observed.files.iter().any(|f| {
            f.path == request.original
                && f.role == crate::FileRole::Original
                && f.sha256 == request.original_sha256
        }) || !observed.files.iter().any(|f| {
            f.path == request.sidecar
                && f.original_path.as_deref() == Some(request.original)
                && f.sha256 == request.expected_sha256
        }) {
            return Err(IndexError::Source);
        }
        let prior = verified
            .read_sidecar(request.sidecar)
            .ok_or(IndexError::Source)?;
        if prior.len() + request.suffix.len() > 1024 * 1024 {
            return Err(IndexError::InvalidAppend);
        }
        let digest = Sha256::new().chain_update(prior.as_bytes());
        if hex(&digest.clone().finalize()) != request.expected_sha256 {
            return Err(IndexError::Source);
        }
        let proposed = hex(&digest.chain_update(request.suffix.as_bytes()).finalize());
        let values = (
            request.binding_sha256,
            request.archive_root,
            request.original,
            request.original_sha256,
            request.sidecar,
            request.expected_sha256,
            proposed,
            prior.as_bytes(),
            request.suffix.as_bytes(),
        );
        let record = if let Some(existing) = pending(&tx, verified)? {
            let mut exact = tx.prepare(
                "SELECT 1 FROM pending_append WHERE binding_sha256=? AND archive_root=?
                 AND original=? AND original_sha256=? AND sidecar=? AND expected_sha256=?
                 AND proposed_sha256=? AND prior=? AND suffix=?",
            )?;
            if !exact.exists(values)? {
                return Err(IndexError::AppendConflict);
            }
            existing
        } else {
            tx.execute(
                "INSERT INTO pending_append(slot, origin, binding_sha256, archive_root, original,
                    original_sha256, sidecar, expected_sha256, proposed_sha256, prior, suffix)
                 VALUES(1,'caller_request',?,?,?,?,?,?,?,?,?)",
                values,
            )?;
            pending(&tx, verified)?.ok_or(IndexError::Database)?
        };
        commit_verified(tx, workspace, binding, verified)?;
        Ok(record)
    })
}

/// Read recorded expectations without scanning, resuming or repairing the archive.
pub fn inspect_pending_append(
    workspace: &Path,
    binding: &Path,
    state: &Path,
) -> Result<Option<PendingAppend>> {
    with_store(workspace, binding, state, false, |db, version, verified| {
        if version < 4 {
            return Err(IndexError::NotRefreshed);
        }
        pending(db, verified)
    })
}
