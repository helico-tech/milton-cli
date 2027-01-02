use super::{
    IndexError, Result, StoreMode, associations::generation, commit_checkpoint, document_text,
    with_checked_store, with_store,
};
use crate::{Generation, OccurrenceId, RuleError, baseline, inventory, preview, rules, storage};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use rustix::{
    fs::{AtFlags, Stat, fstat, statat},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs::File, path::Path};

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

mod execution;
pub(super) use execution::{EXECUTION_MIGRATION, require_no_unfinished};
pub use execution::{FilingResult, apply_filing, undo_filing};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_evidence: Option<FilingTextEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum FilingTextEvidence {
    Document {
        recorded_at: String,
        recognized_pages: Vec<usize>,
        failed_pages: Vec<usize>,
        failure: Option<String>,
        empty: bool,
        shortened: bool,
        notes_shortened: bool,
    },
    Note {
        shortened: bool,
    },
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_evidence: Option<FilingTextEvidence>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilingState {
    Proposed,
    Approved,
    Interrupted,
    Applied,
    Undone,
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
    write_filing(
        workspace,
        binding,
        state,
        |db, version, verified, recheck| {
            let version_before_rule = super::data_version(db)?;
            let mut categories = request.categories.to_vec();
            categories.sort_unstable();
            if !preview::valid_categories(&categories) {
                return Err(IndexError::InvalidCategories);
            }
            let source = Source::read(
                db,
                verified,
                request.generation,
                request.occurrence_id,
                categories,
                version >= 14,
            )?;
            execution::require_fresh_after_undo(
                db,
                version,
                request.generation,
                request.occurrence_id,
            )?;
            let preview =
                rules::preview_rule_file(request.executable, &source.context, request.rule)
                    .map_err(IndexError::Rule)?;
            let Some(proposal) = preview.preview.proposal else {
                recheck()?;
                source.recheck(verified, None)?;
                return Ok(None);
            };
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if generation(&tx)? != proposal.generation {
                return Err(IndexError::StaleGeneration);
            }
            if super::data_version(&tx)? != version_before_rule {
                return Err(IndexError::State);
            }
            let (create_category, original, sidecar) =
                source.moves(verified, &proposal.category)?;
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
                text_evidence: source.text_evidence.clone(),
            };
            let (plan_id, body) = encode(&evidence)?;
            tx.execute("INSERT INTO filing_plans(plan_id,evidence) VALUES (?,?) ON CONFLICT(plan_id) DO NOTHING", (&plan_id, &body))?;
            recheck()?;
            source.recheck(verified, Some(&evidence.category))?;
            commit_checkpoint(tx, "filing_plan")?;
            Ok(Some(FilingPlan { plan_id, evidence }))
        },
    )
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
    write_filing(
        workspace,
        binding,
        state,
        |db, version, verified, recheck| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let plan = load_plan(&tx, plan_id)?;
            let e = &plan.evidence;
            let source = approved_inputs(&tx, verified, e)?;
            execution::require_fresh_after_undo(&tx, version, &e.generation, &e.occurrence_id)?;
            tx.execute(
                "INSERT INTO filing_approvals(plan_id) VALUES (?) ON CONFLICT(plan_id) DO NOTHING",
                [plan_id],
            )?;
            recheck()?;
            source
                .recheck(verified, Some(&plan.evidence.category))
                .map_err(stale)?;
            commit_checkpoint(tx, "filing_approval")?;
            Ok(FilingApproval {
                plan_id: plan.plan_id,
                text_evidence: plan.evidence.text_evidence,
            })
        },
    )
}

fn load_plan(db: &Connection, plan_id: &str) -> Result<FilingPlan> {
    let body: String = db
        .query_row(
            "SELECT evidence FROM filing_plans WHERE plan_id=?",
            [plan_id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(IndexError::PlanNotFound)?;
    decode(plan_id.into(), &body)
}

fn approved_inputs(
    db: &Connection,
    verified: &storage::Verified,
    e: &FilingEvidence,
) -> Result<Source> {
    let source = Source::read(
        db,
        verified,
        &e.generation,
        &e.occurrence_id,
        e.categories.clone(),
        e.text_evidence.is_some(),
    )
    .map_err(stale)?;
    if !source.context.categories.contains(&e.category) {
        return Err(IndexError::Database);
    }
    let (_, original, sidecar) = source.moves(verified, &e.category).map_err(stale)?;
    let revision = source
        .context
        .revision()
        .map_err(|_| IndexError::Database)?;
    if original != e.original
        || sidecar != e.sidecar
        || revision != e.input_revision
        || source.text_evidence != e.text_evidence
    {
        return Err(IndexError::StalePlan);
    }
    Ok(source)
}

fn write_filing<T>(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    op: impl FnOnce(&mut Connection, u32, &storage::Verified, &dyn Fn() -> Result<()>) -> Result<T>,
) -> Result<T> {
    with_checked_store(
        workspace,
        binding,
        state,
        StoreMode::Write,
        |db, version, verified, recheck| {
            require_filing(version)?;
            super::require_no_unfinished(db, version)?;
            op(db, version, verified, recheck)
        },
    )
    .map(|(result, _)| result)
}

fn stale(error: IndexError) -> IndexError {
    match error {
        IndexError::StaleGeneration
        | IndexError::OccurrenceNotPresent
        | IndexError::DocumentChanged
        | IndexError::DocumentTextNotRead
        | IndexError::Rule(RuleError::InvalidInput | RuleError::LimitExceeded)
        | IndexError::AlreadyFiled
        | IndexError::DestinationConflict => IndexError::StalePlan,
        other => other,
    }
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
        let (operation, join) = if version >= 9 {
            (
                "o.undo, o.outcome",
                "LEFT JOIN filing_operations o ON o.sequence=(
                SELECT max(sequence) FROM filing_operations WHERE plan_id=p.plan_id)",
            )
        } else {
            ("NULL, NULL", "")
        };
        let mut stmt = db.prepare(&format!(
            "SELECT p.plan_id, evidence, a.plan_id IS NOT NULL, {operation} FROM filing_plans p
             LEFT JOIN filing_approvals a USING(plan_id) {join} ORDER BY p.sequence"
        ))?;
        let mut rows = stmt.query([])?;
        let mut plans = Vec::new();
        while let Some(row) = rows.next()? {
            let plan = decode(
                row.get(0)?,
                row.get_ref(1)?.as_str().map_err(|_| IndexError::Database)?,
            )?;
            let state = match (
                row.get::<_, Option<bool>>(3)?,
                row.get_ref(4)?
                    .as_str_or_null()
                    .map_err(|_| IndexError::Database)?,
            ) {
                (Some(_), Some("pending")) => FilingState::Interrupted,
                (Some(false), Some("completed")) => FilingState::Applied,
                (Some(true), Some("completed")) => FilingState::Undone,
                (None, None) if plan.evidence.generation != current => FilingState::Stale,
                (None, None) if row.get(2)? => FilingState::Approved,
                (None, None) => FilingState::Proposed,
                _ => return Err(IndexError::Database),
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
    text_evidence: Option<FilingTextEvidence>,
}

fn shorten(text: &mut String, limit: usize) -> bool {
    let truncated = text.len() > limit;
    text.truncate(text.floor_char_boundary(limit));
    truncated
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

fn check_pairing(
    verified: &storage::Verified,
    from: &str,
    notes: Option<&str>,
    to: Option<&str>,
) -> Result<()> {
    let paths =
        inventory::verified_paths(verified, None).map_err(|_| IndexError::DocumentChanged)?;
    check_pairing_paths(paths, from, notes, to)
}

fn check_pairing_paths(
    mut paths: Vec<String>,
    from: &str,
    notes: Option<&str>,
    to: Option<&str>,
) -> Result<()> {
    let pairings = |paths| {
        inventory::pair_sidecars(paths)
            .documents
            .into_iter()
            .map(|doc| (doc.path, doc.sidecar))
            .collect::<BTreeMap<_, _>>()
    };
    let mut before = pairings(paths.clone());
    if before.remove(from).as_ref().map(|path| path.as_deref()) != Some(notes) {
        return Err(IndexError::DocumentChanged);
    }
    if let Some(to) = to {
        paths.retain(|path| path != from && Some(path.as_str()) != notes);
        paths.push(to.into());
        let moved_notes = notes.map(|_| format!("{to}.md"));
        paths.extend(moved_notes.clone());
        let mut after = pairings(paths);
        if after.remove(to) != Some(moved_notes) || before != after {
            return Err(IndexError::DestinationConflict);
        }
    }
    Ok(())
}

impl Source {
    fn read(
        db: &Connection,
        verified: &storage::Verified,
        expected: &Generation,
        id: &OccurrenceId,
        categories: Vec<String>,
        modern: bool,
    ) -> Result<Self> {
        use IndexError::DocumentChanged as InvalidSource;
        if generation(db)? != *expected {
            return Err(IndexError::StaleGeneration);
        }
        let (path, paired, body): (String, Option<String>, String) = db.query_row(
            "SELECT path, sidecar, body FROM snapshot JOIN occurrences USING(row_id) WHERE occurrence_id=?",
            [&id.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?.ok_or(IndexError::OccurrenceNotPresent)?;
        check_pairing(verified, &path, paired.as_deref(), None)?;
        let relative = path
            .strip_prefix(&verified.root)
            .and_then(|p| p.strip_prefix('/'))
            .ok_or(InvalidSource)?;
        let parent = parent(verified, relative).ok_or(InvalidSource)?;
        let name = relative.rsplit('/').next().unwrap();
        let (file, original) = named_file(&parent, name).ok_or(InvalidSource)?;
        let hash = baseline::hash_file_bytes(&file, &original).ok_or(InvalidSource)?;
        let notes = format!("{name}.md");
        let sidecar = if paired.is_some() {
            let (file, stat) = named_file(&parent, &notes).ok_or(InvalidSource)?;
            if usize::try_from(stat.st_size) != Ok(body.len()) {
                return Err(InvalidSource);
            }
            let sha256 = baseline::hash_file(&file, &stat).ok_or(InvalidSource)?;
            if sha256 != baseline::hex(&Sha256::digest(&body)) {
                return Err(InvalidSource);
            }
            Some((stat, sha256))
        } else if body.is_empty() {
            None
        } else {
            return Err(InvalidSource);
        };
        let (text, notes, text_evidence) = if modern {
            let mut notes = body;
            if let Some(read) = document_text::for_filing(db, name, &file, original.st_size, &hash)?
            {
                let mut text = read.body.unwrap_or_default();
                let empty = text.is_empty();
                let shortened = shorten(&mut text, preview::TEXT_LIMIT);
                let notes_shortened = shorten(&mut notes, preview::TEXT_LIMIT - text.len());
                let evidence = FilingTextEvidence::Document {
                    recorded_at: read.recorded_at,
                    recognized_pages: read.recognized_pages,
                    failed_pages: read.failed_pages,
                    failure: read.failure,
                    empty,
                    shortened,
                    notes_shortened,
                };
                (Some(text), Some(notes), Some(evidence))
            } else {
                let shortened = shorten(&mut notes, preview::TEXT_LIMIT);
                (
                    None,
                    Some(notes),
                    Some(FilingTextEvidence::Note { shortened }),
                )
            }
        } else {
            // Old plans retain their exact observation, including the old extraction check.
            let extracted: Option<([u8; 32], String)> = db.query_one(
                "SELECT input_sha256, retained_text FROM extraction_attempts WHERE generation=? AND occurrence_id=? AND status='succeeded'",
                (&expected.0, &id.0), |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?;
            let text = match extracted {
                Some((stored_hash, text)) if stored_hash == hash => text,
                Some(_) => return Err(InvalidSource),
                None => body,
            };
            if text.len() > preview::TEXT_LIMIT {
                return Err(IndexError::Rule(RuleError::LimitExceeded));
            }
            (Some(text), None, None)
        };
        let context = preview::Context {
            version: if modern { 3 } else { 2 },
            generation: expected.0.clone(),
            occurrence_id: id.0.clone(),
            sha256: baseline::hex(&hash),
            categories,
            name: name.into(),
            text,
            notes,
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
            text_evidence,
        })
    }

    fn recheck(&self, verified: &storage::Verified, category: Option<&str>) -> Result<()> {
        use IndexError::DocumentChanged as InvalidSource;
        if let Some(category) = category {
            self.destination(verified, category)?;
        } else {
            self.check_pairing(verified, None)?;
        }
        let dir = parent(verified, &self.relative).ok_or(InvalidSource)?;
        let file_matches = |name, expected| {
            named_file(&dir, name).is_some_and(|(_, stat)| baseline::unchanged(expected, &stat))
        };
        let notes = format!("{}.md", self.context.name);
        if same_dir(&self.parent, &dir) != Some(true)
            || !file_matches(&self.context.name, &self.original)
            || self
                .sidecar
                .as_ref()
                .is_some_and(|(stat, _)| !file_matches(&notes, stat))
        {
            return Err(InvalidSource);
        }
        Ok(())
    }

    fn check_pairing(&self, verified: &storage::Verified, to: Option<&str>) -> Result<()> {
        let from = format!("{}/{}", verified.root, self.relative);
        let notes = self.sidecar.as_ref().map(|_| format!("{from}.md"));
        let to = to.map(|path| format!("{}/{path}", verified.root));
        check_pairing(verified, &from, notes.as_deref(), to.as_deref())
    }

    fn destination(&self, verified: &storage::Verified, category: &str) -> Result<(bool, String)> {
        let to = format!("{category}/{}", self.context.name);
        self.check_pairing(verified, Some(&to))?;
        Ok((self.free_destination(verified, category)?, to))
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
        let (create, to) = self.destination(verified, category)?;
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

// Bundled SQLite skips parsing CHECK constraints on read-only opens. Apply exactly
// the same predicate when verifying history, independently of integrity_check.
const LEGACY_TEXT_VALID: &str = "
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

pub(super) fn create_legacy_text(db: &rusqlite::Connection) -> Result<()> {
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
        CHECK({LEGACY_TEXT_VALID})
    ) STRICT;
    CREATE UNIQUE INDEX extraction_roots ON extraction_attempts(generation,occurrence_id) WHERE prior_id IS NULL;
    PRAGMA user_version=6;"))?;
    Ok(())
}

pub(super) fn validate_legacy_text(db: &rusqlite::Connection) -> Result<()> {
    if db
        .prepare(&format!(
            "SELECT 1 FROM extraction_attempts WHERE ({LEGACY_TEXT_VALID}) IS NOT TRUE"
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
