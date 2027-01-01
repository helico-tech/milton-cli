use super::{
    IndexError, Result, StoreMode, associations::generation, with_checked_store, with_store,
};
use crate::{Generation, OccurrenceId, RuleError, baseline, preview, rules, storage};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use rustix::{
    fs::{AtFlags, Stat, fstat, statat},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, path::Path};

pub(super) const MIGRATION: &str = "
    CREATE TABLE filing_plans (
        sequence INTEGER PRIMARY KEY,
        plan_id TEXT NOT NULL UNIQUE,
        evidence TEXT NOT NULL
    ) STRICT;
    CREATE TABLE filing_approvals (
        plan_id TEXT PRIMARY KEY NOT NULL REFERENCES filing_plans(plan_id)
    ) STRICT;
    PRAGMA user_version=8;";

pub struct FilingRequest<'a> {
    pub generation: &'a Generation,
    pub occurrence_id: &'a OccurrenceId,
    pub rule: &'a Path,
    pub categories: &'a [String],
    /// Absolute path to this trusted build of Milton, for running the rule child.
    pub executable: &'a Path,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct FilingPlan {
    /// The revision of the complete plan, also its ID.
    pub plan_id: String,
    #[serde(flatten)]
    pub evidence: FilingEvidence,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilingEvidence {
    pub generation: Generation,
    pub occurrence_id: OccurrenceId,
    pub category: String,
    pub categories: Vec<String>,
    pub create_category: bool,
    pub original: FilingMove,
    pub sidecar: Option<FilingMove>,
    pub rule_revision: String,
    pub runtime_revision: String,
    pub input_revision: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilingMove {
    pub from: String,
    pub to: String,
    pub sha256: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct FilingApproval {
    pub plan_id: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilingState {
    Proposed,
    Approved,
    Stale,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ListedFilingPlan {
    pub state: FilingState,
    pub plan: FilingPlan,
}

fn require_filing(version: u32) -> Result<()> {
    (version >= 8).then_some(()).ok_or(IndexError::NotRefreshed)
}

fn encode(evidence: &FilingEvidence) -> Result<(String, String)> {
    let body = serde_json::to_string(evidence).map_err(|_| IndexError::Database)?;
    let id = baseline::hex(
        &Sha256::new()
            .chain_update(b"milton:filing-plan:v1\0")
            .chain_update(&body)
            .finalize(),
    );
    Ok((id, body))
}

fn decode(plan_id: String, body: &str) -> Result<FilingPlan> {
    let evidence = serde_json::from_str(body).map_err(|_| IndexError::Database)?;
    if encode(&evidence)?.0 != plan_id {
        return Err(IndexError::Database);
    }
    Ok(FilingPlan { plan_id, evidence })
}

/// Record one suggestion against verified, current synthetic storage, without
/// modifying the archive. An abstention writes nothing.
pub fn plan_filing(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    request: &FilingRequest<'_>,
) -> Result<Option<FilingPlan>> {
    write_filing(workspace, binding, state, |db, verified, recheck| {
        let version_before_rule = super::data_version(db)?;
        let mut categories = request.categories.to_vec();
        categories.sort_unstable();
        let source = Source::read(
            db,
            verified,
            request.generation,
            request.occurrence_id,
            categories,
        )?;
        let preview = rules::preview_rule_file(request.executable, &source.context, request.rule)
            .map_err(IndexError::Rule)?;
        let Some(proposal) = preview.preview.proposal else {
            recheck()?;
            source.recheck(verified)?;
            return Ok(None);
        };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if generation(&tx)? != proposal.generation {
            return Err(IndexError::StaleGeneration);
        }
        if super::data_version(&tx)? != version_before_rule {
            return Err(IndexError::State);
        }
        let (create_category, original, sidecar) = source.moves(verified, &proposal.category)?;
        let evidence = FilingEvidence {
            generation: proposal.generation,
            occurrence_id: proposal.occurrence_id,
            category: proposal.category,
            categories: source.context.categories.clone(),
            create_category,
            original,
            sidecar,
            rule_revision: preview.rule_revision,
            runtime_revision: preview.runtime_revision,
            input_revision: preview.preview.input_revision,
        };
        let (plan_id, body) = encode(&evidence)?;
        tx.execute("INSERT INTO filing_plans(plan_id,evidence) VALUES (?,?) ON CONFLICT(plan_id) DO NOTHING", (&plan_id, &body))?;
        recheck()?;
        source.recheck(verified)?;
        if source.free_destination(verified, &evidence.category)? != create_category {
            return Err(IndexError::DestinationConflict);
        }
        commit(tx, "filing_plan")?;
        Ok(Some(FilingPlan { plan_id, evidence }))
    })
}

/// Explicitly approve one recorded revision, after checking the same live inputs
/// and destination. The caller must protect access to this operation and store.
pub fn approve_filing(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    plan_id: &str,
) -> Result<FilingApproval> {
    if !preview::lower_hex(plan_id, 64) {
        return Err(IndexError::PlanNotFound);
    }
    write_filing(workspace, binding, state, |db, verified, recheck| {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let body: String = tx
            .query_row(
                "SELECT evidence FROM filing_plans WHERE plan_id=?",
                [plan_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(IndexError::PlanNotFound)?;
        let plan = decode(plan_id.into(), &body)?;
        let e = &plan.evidence;
        let source = Source::read(
            &tx,
            verified,
            &e.generation,
            &e.occurrence_id,
            e.categories.clone(),
        )
        .map_err(stale)?;
        if !source.context.categories.contains(&e.category) {
            return Err(IndexError::Database);
        }
        let moves = source.moves(verified, &e.category).map_err(stale)?;
        let revision = source
            .context
            .revision()
            .map_err(|_| IndexError::Database)?;
        if moves.0 != e.create_category
            || moves.1 != e.original
            || moves.2 != e.sidecar
            || revision != e.input_revision
        {
            return Err(IndexError::StalePlan);
        }
        tx.execute(
            "INSERT INTO filing_approvals(plan_id) VALUES (?) ON CONFLICT(plan_id) DO NOTHING",
            [plan_id],
        )?;
        recheck()?;
        source.recheck(verified).map_err(stale)?;
        if source
            .free_destination(verified, &e.category)
            .map_err(stale)?
            != e.create_category
        {
            return Err(IndexError::StalePlan);
        }
        commit(tx, "filing_approval")?;
        Ok(FilingApproval {
            plan_id: plan.plan_id,
        })
    })
}

fn write_filing<T>(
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
        |db, version, verified, recheck| {
            require_filing(version)?;
            op(db, verified, recheck)
        },
    )
    .map(|(result, _)| result)
}

fn stale(error: IndexError) -> IndexError {
    match error {
        IndexError::StaleGeneration
        | IndexError::OccurrenceNotPresent
        | IndexError::Source
        | IndexError::Rule(RuleError::InvalidInput)
        | IndexError::AlreadyFiled
        | IndexError::DestinationConflict => IndexError::StalePlan,
        other => other,
    }
}

fn commit(tx: Transaction<'_>, _stage: &str) -> Result<()> {
    #[cfg(test)]
    {
        tx.cache_flush()?;
        super::tests::checkpoint(_stage);
    }
    Ok(tx.commit()?)
}

/// Read plans in recording order. Staleness here is by generation only.
pub fn list_filing(
    workspace: &Path,
    binding: &Path,
    state: &Path,
) -> Result<Vec<ListedFilingPlan>> {
    with_store(workspace, binding, state, false, |db, version, _| {
        require_filing(version)?;
        let current = generation(db)?;
        let mut stmt = db.prepare(
            "SELECT p.plan_id, evidence, a.plan_id IS NOT NULL FROM filing_plans p
            LEFT JOIN filing_approvals a USING(plan_id) ORDER BY sequence",
        )?;
        let mut rows = stmt.query([])?;
        let mut plans = Vec::new();
        while let Some(row) = rows.next()? {
            let plan = decode(
                row.get(0)?,
                row.get_ref(1)?.as_str().map_err(|_| IndexError::Database)?,
            )?;
            let state = if plan.evidence.generation != current {
                FilingState::Stale
            } else if row.get(2)? {
                FilingState::Approved
            } else {
                FilingState::Proposed
            };
            plans.push(ListedFilingPlan { state, plan });
        }
        Ok(plans)
    })
}

struct Source {
    relative: String,
    parent: File,
    original: Stat,
    sidecar: Option<(Stat, String)>,
    context: preview::Context,
}

fn parent(verified: &storage::Verified, relative: &str) -> Option<File> {
    if relative == ".milton-id"
        || relative
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.contains('\0'))
    {
        return None;
    }
    let mut dir = verified.archive.try_clone().ok()?;
    if let Some((parents, _)) = relative.rsplit_once('/') {
        for name in parents.split('/') {
            if !storage::has_name(&dir, name).ok()? {
                return None;
            }
            dir = storage::subdirectory(&dir, name).ok()?;
        }
    }
    Some(dir)
}

fn named_file(dir: &File, name: &str) -> Option<(File, Stat)> {
    if !storage::has_name(dir, name).ok()? {
        return None;
    }
    let file = storage::regular(dir, Path::new(name))?;
    let stat = fstat(&file).ok()?;
    Some((file, stat))
}

// Probe by lookup, not by comparing directory strings: the filesystem decides
// whether case or Unicode spelling variants refer to the same entry.
fn vacant(dir: &File, name: &str) -> bool {
    match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => true,
        Err(Errno::NAMETOOLONG) => name.len() > 255,
        _ => false,
    }
}

fn same_dir(a: &File, b: &File) -> Option<bool> {
    let (a, b) = (fstat(a).ok()?, fstat(b).ok()?);
    Some((a.st_dev, a.st_ino) == (b.st_dev, b.st_ino))
}

impl Source {
    fn read(
        db: &Connection,
        verified: &storage::Verified,
        expected: &Generation,
        id: &OccurrenceId,
        categories: Vec<String>,
    ) -> Result<Self> {
        use IndexError::Source as InvalidSource;
        if generation(db)? != *expected {
            return Err(IndexError::StaleGeneration);
        }
        let (path, paired, body): (String, Option<String>, String) = db.query_row(
            "SELECT path, sidecar, body FROM snapshot JOIN occurrences USING(row_id) WHERE occurrence_id=?",
            [&id.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?.ok_or(IndexError::OccurrenceNotPresent)?;
        let relative = path
            .strip_prefix(&verified.root)
            .and_then(|p| p.strip_prefix('/'))
            .ok_or(InvalidSource)?;
        let parent = parent(verified, relative).ok_or(InvalidSource)?;
        let name = relative.rsplit('/').next().unwrap();
        let (file, original) = named_file(&parent, name).ok_or(InvalidSource)?;
        let sha256 = baseline::hash_file(&file, &original).ok_or(InvalidSource)?;
        let notes = format!("{name}.md");
        let sidecar = if let Some(paired) = paired {
            if paired != format!("{path}.md") {
                return Err(InvalidSource);
            }
            let (file, stat) = named_file(&parent, &notes).ok_or(InvalidSource)?;
            if usize::try_from(stat.st_size) != Ok(body.len()) {
                return Err(InvalidSource);
            }
            let sha256 = baseline::hash_file(&file, &stat).ok_or(InvalidSource)?;
            if sha256 != baseline::hex(&Sha256::digest(&body)) {
                return Err(InvalidSource);
            }
            Some((stat, sha256))
        } else if vacant(&parent, &notes) && body.is_empty() {
            None
        } else {
            return Err(InvalidSource);
        };
        let extracted: Option<([u8; 32], String)> = db.query_one(
            "SELECT input_sha256, retained_text FROM extraction_attempts WHERE generation=? AND occurrence_id=? AND status='succeeded'",
            (&expected.0, &id.0), |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        let text = match extracted {
            Some((hash, text)) if baseline::hex(&hash) == sha256 => text,
            Some(_) => return Err(InvalidSource),
            None => body,
        };
        let context = preview::Context {
            version: 2,
            generation: expected.0.clone(),
            occurrence_id: id.0.clone(),
            sha256,
            categories,
            name: name.into(),
            text,
        };
        context
            .validate()
            .map_err(|_| IndexError::Rule(RuleError::InvalidInput))?;
        Ok(Self {
            relative: relative.into(),
            parent,
            original,
            sidecar,
            context,
        })
    }

    fn recheck(&self, verified: &storage::Verified) -> Result<()> {
        use IndexError::Source as InvalidSource;
        let dir = parent(verified, &self.relative).ok_or(InvalidSource)?;
        let file_matches = |name, expected| {
            named_file(&dir, name).is_some_and(|(_, stat)| baseline::unchanged(expected, &stat))
        };
        let notes = format!("{}.md", self.context.name);
        if same_dir(&self.parent, &dir) != Some(true)
            || !file_matches(&self.context.name, &self.original)
            || !match &self.sidecar {
                Some((stat, _)) => file_matches(&notes, stat),
                None => vacant(&dir, &notes),
            }
        {
            return Err(InvalidSource);
        }
        Ok(())
    }

    fn free_destination(&self, verified: &storage::Verified, category: &str) -> Result<bool> {
        let dir = match storage::subdirectory(&verified.archive, category) {
            Ok(dir) => dir,
            Err(Errno::NOENT) if vacant(&verified.archive, category) => return Ok(true),
            Err(_) => return Err(IndexError::DestinationConflict),
        };
        match same_dir(&self.parent, &dir) {
            Some(true) => return Err(IndexError::AlreadyFiled),
            None => return Err(IndexError::DestinationConflict),
            Some(false) => (),
        }
        if storage::has_name(&verified.archive, category) != Ok(true)
            || !vacant(&dir, &self.context.name)
            || !vacant(&dir, &format!("{}.md", self.context.name))
        {
            return Err(IndexError::DestinationConflict);
        }
        Ok(false)
    }

    fn moves(
        &self,
        verified: &storage::Verified,
        category: &str,
    ) -> Result<(bool, FilingMove, Option<FilingMove>)> {
        let create = self.free_destination(verified, category)?;
        let to = format!("{category}/{}", self.context.name);
        let sidecar = self.sidecar.as_ref().map(|(_, sha256)| FilingMove {
            from: format!("{}.md", self.relative),
            to: format!("{to}.md"),
            sha256: sha256.clone(),
        });
        let original = FilingMove {
            from: self.relative.clone(),
            to,
            sha256: self.context.sha256.clone(),
        };
        Ok((create, original, sidecar))
    }
}
