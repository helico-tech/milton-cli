use super::*;
use rustix::fs::{Mode, RenameFlags, mkdirat, renameat_with};

pub(in crate::index) const EXECUTION_MIGRATION: &str = "
    CREATE TABLE filing_operations (
        sequence INTEGER PRIMARY KEY,
        plan_id TEXT NOT NULL REFERENCES filing_approvals(plan_id),
        generation TEXT NOT NULL,
        undo INTEGER NOT NULL CHECK(undo IN (0,1)),
        outcome TEXT NOT NULL CHECK(outcome IN ('pending','completed','superseded')),
        original BLOB NOT NULL CHECK(length(original)=16),
        sidecar BLOB CHECK(length(sidecar)=16),
        UNIQUE(plan_id,undo),
        CHECK(outcome<>'superseded' OR undo=0)
    ) STRICT;
    CREATE UNIQUE INDEX filing_one_pending ON filing_operations (outcome) WHERE outcome='pending';
    PRAGMA user_version=9;";

fn unfinished(db: &Connection) -> Result<Option<(String, IndexError)>> {
    Ok(db
        .query_one(
            "SELECT plan_id, undo FROM filing_operations WHERE outcome='pending'",
            [],
            |r| {
                let error = if r.get(1)? {
                    IndexError::FilingUndoInProgress
                } else {
                    IndexError::FilingInProgress
                };
                Ok((r.get(0)?, error))
            },
        )
        .optional()?)
}

pub(in crate::index) fn require_no_unfinished(db: &Connection, version: u32) -> Result<()> {
    if version >= 9
        && let Some((_, error)) = unfinished(db)?
    {
        return Err(error);
    }
    Ok(())
}

pub(super) fn require_fresh_after_undo(
    db: &Connection,
    version: u32,
    current: &Generation,
    occurrence: &OccurrenceId,
) -> Result<()> {
    if version >= 9
        && db
            .prepare(
                "SELECT 1 FROM filing_operations o JOIN filing_plans p USING(plan_id)
         WHERE o.undo=1 AND o.outcome='completed' AND o.generation=?
         AND p.evidence ->> 'occurrence_id' = ?",
            )?
            .exists((&current.0, &occurrence.0))?
    {
        return Err(IndexError::FilingNeedsRefresh);
    }
    Ok(())
}

/// The verified result, including only renames made during this invocation.
#[derive(Debug, Serialize)]
pub struct FilingResult {
    pub plan_id: String,
    pub moves: Vec<FilingMove>,
}

/// Apply or continue applying one approved plan to a verified synthetic archive.
pub fn apply_filing(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    plan_id: &str,
) -> Result<FilingResult> {
    execute(workspace, binding, state, plan_id, false)
}

/// Undo or continue undoing one plan, including a partially applied plan.
pub fn undo_filing(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    plan_id: &str,
) -> Result<FilingResult> {
    execute(workspace, binding, state, plan_id, true)
}

struct Operation {
    undo: bool,
    outcome: String,
    identities: Identities,
}

struct Identities {
    original: [u8; 16],
    sidecar: Option<[u8; 16]>,
}

#[allow(clippy::unnecessary_cast)] // The fields of rustix::fs::Stat have platform-dependent widths.
fn identity(stat: &Stat) -> [u8; 16] {
    let mut id = [0; 16];
    id[..8].copy_from_slice(&(stat.st_dev as u64).to_le_bytes());
    id[8..].copy_from_slice(&(stat.st_ino as u64).to_le_bytes());
    id
}

fn execute(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    plan_id: &str,
    undo: bool,
) -> Result<FilingResult> {
    if !preview::lower_hex(plan_id, 64) {
        return Err(IndexError::PlanNotFound);
    }
    let (result, _) = with_checked_store(
        workspace,
        binding,
        state,
        StoreMode::Write,
        |db, version, v, recheck| {
            if version < 9 {
                return Err(IndexError::NotRefreshed);
            }
            super::super::mail_intake::require_no_pending(db, version)?;
            if let Some((id, error)) = unfinished(db)?
                && id != plan_id
            {
                return Err(error);
            }
            let plan = load_plan(db, plan_id)?;
            if !db
                .prepare("SELECT 1 FROM filing_approvals WHERE plan_id=?")?
                .exists([plan_id])?
            {
                return Err(IndexError::PlanNotApproved);
            }
            let e = &plan.evidence;
            let last = last_operation(db, plan_id)?;
            let resume = match last.as_ref().map(|op| (op.undo, op.outcome.as_str())) {
                None if undo => return Err(IndexError::PlanNotApplied),
                Some((true, "completed")) => return Err(IndexError::PlanUndone),
                Some((true, "pending")) if !undo => return Err(IndexError::FilingUndoInProgress),
                Some((false, "completed")) if !undo => return Err(IndexError::PlanAlreadyApplied),
                Some((was_undo, "pending")) => was_undo == undo,
                Some((false, "completed")) | None => false,
                _ => return Err(IndexError::Database),
            };
            let (mut dirs, ids, positions) = if let Some(op) = last {
                let dirs = Directories::open(v, e)?;
                recheck()?;
                let (positions, ..) = dirs.positions(e, &op.identities)?;
                // With nothing left to move, no pairing can change.
                if !all_at(e, positions, !undo) {
                    dirs.check_pairing(v, e, undo)?;
                }
                if op.outcome == "completed" && !all_at(e, positions, true) {
                    return Err(IndexError::FilingConflict);
                }
                (dirs, op.identities, positions)
            } else {
                let source = approved_inputs(db, v, e)?;
                require_fresh_after_undo(db, version, &e.generation, &e.occurrence_id)?;
                let dirs = Directories::open(v, e)?;
                dirs.check_device(&source.original)?;
                if let Some((stat, _)) = &source.sidecar {
                    dirs.check_device(stat)?;
                }
                recheck()?;
                source.recheck(v, Some(&e.category)).map_err(stale)?;
                (
                    dirs,
                    Identities {
                        original: identity(&source.original),
                        sidecar: source.sidecar.as_ref().map(|(stat, _)| identity(stat)),
                    },
                    [false, false],
                )
            };
            if !resume {
                record_intent(db, plan_id, undo, &ids)?;
            }
            #[cfg(test)]
            super::super::tests::checkpoint("filing_intent_recorded");
            if !undo && dirs.category.is_none() {
                mkdirat(&v.archive, &e.category, Mode::from_raw_mode(0o700))
                    .map_err(rename_error)?;
                dirs = Directories::open(v, e)?;
            }
            #[cfg(test)]
            super::super::tests::checkpoint("filing_folders_ready");
            let mut moves = Vec::new();
            let files = [Some(&e.original), e.sidecar.as_ref()];
            for i in if undo { [1, 0] } else { [0, 1] } {
                if positions[i] == undo
                    && let Some(movement) = files[i]
                {
                    moves.push(dirs.rename(movement, undo)?);
                    #[cfg(test)]
                    if moves.len() == 1 {
                        super::super::tests::checkpoint("filing_first_move");
                    }
                }
            }
            #[cfg(test)]
            super::super::tests::checkpoint("filing_moves_done");
            for dir in [&dirs.origin, &v.archive]
                .into_iter()
                .chain(dirs.category.as_ref())
            {
                dir.sync_all().map_err(|_| IndexError::FilingIo)?;
            }
            #[cfg(test)]
            super::super::tests::checkpoint("filing_synced");
            recheck()?;
            let (positions, stamp, sha) = Directories::open(v, e)?.positions(e, &ids)?;
            if !all_at(e, positions, !undo) {
                return Err(IndexError::FilingConflict);
            }
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if version >= 14 {
                let path = if undo {
                    &e.original.from
                } else {
                    &e.original.to
                };
                document_text::link_filed(&tx, &format!("{}/{path}", v.root), stamp, sha)?;
            }
            let changed = tx.execute(
                "UPDATE filing_operations SET outcome='completed'
                 WHERE plan_id=? AND undo=? AND outcome='pending'",
                (plan_id, undo),
            )?;
            if changed != 1 {
                return Err(IndexError::Database);
            }
            commit_checkpoint(tx, "filing_completion_commit")?;
            #[cfg(test)]
            super::super::tests::checkpoint("filing_completed");
            Ok(FilingResult {
                plan_id: plan.plan_id,
                moves,
            })
        },
    )?;
    Ok(result)
}

fn last_operation(db: &Connection, plan_id: &str) -> Result<Option<Operation>> {
    Ok(db
        .query_row(
            "SELECT undo,outcome,original,sidecar FROM filing_operations
         WHERE plan_id=? ORDER BY sequence DESC LIMIT 1",
            [plan_id],
            |r| {
                Ok(Operation {
                    undo: r.get(0)?,
                    outcome: r.get(1)?,
                    identities: Identities {
                        original: r.get(2)?,
                        sidecar: r.get(3)?,
                    },
                })
            },
        )
        .optional()?)
}

fn record_intent(db: &mut Connection, plan_id: &str, undo: bool, ids: &Identities) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if undo {
        // Preserve the apply record without claiming that all its moves finished.
        tx.execute(
            "UPDATE filing_operations SET outcome='superseded' WHERE plan_id=? AND outcome='pending'",
            [plan_id],
        )?;
    }
    // The approved plan referenced by this row supplies the recorded paths and hashes.
    tx.execute(
        "INSERT INTO filing_operations(plan_id,generation,undo,outcome,original,sidecar)
         VALUES (?,?,?,'pending',?,?)",
        (plan_id, generation(&tx)?.0, undo, ids.original, ids.sidecar),
    )?;
    commit_checkpoint(tx, "filing_intent_commit")
}

impl FilingEvidence {
    fn moves(&self) -> impl Iterator<Item = &FilingMove> {
        std::iter::once(&self.original).chain(self.sidecar.as_ref())
    }
}

fn all_at(e: &FilingEvidence, positions: [bool; 2], at_category: bool) -> bool {
    e.moves()
        .zip(positions)
        .all(|(_, found)| found == at_category)
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap()
}

struct Directories {
    origin: File,
    category: Option<File>,
    device: u64,
}

impl Directories {
    fn open(v: &storage::Verified, e: &FilingEvidence) -> Result<Self> {
        let conflict = || IndexError::FilingConflict;
        let original = &e.original;
        if !preview::valid_category(&e.category)
            || original.to != format!("{}/{}", e.category, name(&original.from))
            || e.sidecar.as_ref().is_some_and(|notes| {
                notes.from != format!("{}.md", original.from)
                    || notes.to != format!("{}.md", original.to)
            })
        {
            return Err(IndexError::Database);
        }
        let origin = parent(v, &original.from).ok_or_else(conflict)?;
        let category = match storage::subdirectory(&v.archive, &e.category) {
            Ok(dir) if storage::has_name(&v.archive, &e.category) == Ok(true) => Some(dir),
            Err(Errno::NOENT) if vacant(&v.archive, &e.category) => None,
            _ => return Err(conflict()),
        };
        let destination = category.as_ref().unwrap_or(&v.archive);
        if category.is_some() && same_dir(&origin, destination) != Some(false) {
            return Err(conflict());
        }
        use std::os::unix::fs::MetadataExt;
        let device = origin.metadata()?.dev();
        if device != destination.metadata()?.dev() {
            return Err(IndexError::FilingCrossDevice);
        }
        Ok(Self {
            origin,
            category,
            device,
        })
    }

    fn check_device(&self, stat: &Stat) -> Result<()> {
        if identity(stat)[..8] != self.device.to_le_bytes() {
            return Err(IndexError::FilingCrossDevice);
        }
        Ok(())
    }

    fn positions(
        &self,
        e: &FilingEvidence,
        ids: &Identities,
    ) -> Result<([bool; 2], document_text::Stamp, [u8; 32])> {
        if e.sidecar.is_some() != ids.sidecar.is_some() {
            return Err(IndexError::Database);
        }
        let mut at_category = [false; 2];
        let mut original = None;
        for (i, (m, id)) in e
            .moves()
            .zip(std::iter::once(ids.original).chain(ids.sidecar))
            .enumerate()
        {
            let from = name(&m.from);
            let to = name(&m.to);
            let from_free = vacant(&self.origin, from);
            let to_free = self.category.as_ref().is_none_or(|dir| vacant(dir, to));
            let (dir, filename) = match (from_free, to_free) {
                (false, true) => (&self.origin, from),
                (true, false) => {
                    at_category[i] = true;
                    (self.category.as_ref().unwrap(), to)
                }
                _ => return Err(IndexError::FilingConflict),
            };
            let (file, stat) = named_file(dir, filename).ok_or(IndexError::FilingConflict)?;
            self.check_device(&stat)?;
            if identity(&stat) != id {
                return Err(IndexError::FilingConflict);
            }
            let sha = baseline::hash_file_bytes(&file, &stat)
                .filter(|hash| baseline::hex(hash) == m.sha256)
                .ok_or(IndexError::FilingConflict)?;
            if i == 0 {
                original = Some((document_text::Stamp::from(stat), sha));
            }
        }
        let (stamp, sha) = original.expect("the original is always checked");
        Ok((at_category, stamp, sha))
    }

    fn check_pairing(&self, v: &storage::Verified, e: &FilingEvidence, undo: bool) -> Result<()> {
        // A crash can split the pair. Compare the two complete arrangements, not the split one.
        let mut paths =
            inventory::verified_paths(v, None).map_err(|_| IndexError::FilingConflict)?;
        let at = |path| format!("{}/{path}", v.root);
        for m in e.moves() {
            let (from, to) = (at(&m.from), at(&m.to));
            paths.retain(|p| *p != from && *p != to);
            paths.push(from);
        }
        if !undo
            && e.sidecar.is_none()
            && self
                .category
                .as_ref()
                .is_some_and(|dir| !vacant(dir, &format!("{}.md", name(&e.original.to))))
        {
            return Err(IndexError::FilingConflict);
        }
        let notes = e.sidecar.as_ref().map(|m| at(&m.from));
        check_pairing_paths(
            paths,
            &at(&e.original.from),
            notes.as_deref(),
            Some(&at(&e.original.to)),
        )
        .map_err(|_| IndexError::FilingConflict)
    }

    fn rename(&self, movement: &FilingMove, undo: bool) -> Result<FilingMove> {
        let category = self.category.as_ref().ok_or(IndexError::FilingConflict)?;
        let (from_dir, from, to_dir, to) = if undo {
            (category, &movement.to, &self.origin, &movement.from)
        } else {
            (&self.origin, &movement.from, category, &movement.to)
        };
        renameat_with(
            from_dir,
            name(from),
            to_dir,
            name(to),
            RenameFlags::NOREPLACE,
        )
        .map_err(rename_error)?;
        Ok(FilingMove {
            from: from.clone(),
            to: to.clone(),
            sha256: movement.sha256.clone(),
        })
    }
}

fn rename_error(error: Errno) -> IndexError {
    match error {
        Errno::EXIST | Errno::NOTEMPTY | Errno::NOENT | Errno::NOTDIR | Errno::LOOP => {
            IndexError::FilingConflict
        }
        Errno::XDEV => IndexError::FilingCrossDevice,
        Errno::NOSYS | Errno::NOTSUP | Errno::INVAL => IndexError::FilingRenameUnsupported,
        _ => IndexError::FilingIo,
    }
}
