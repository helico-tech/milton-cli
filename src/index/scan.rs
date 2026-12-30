use super::{IndexError, Result, associations::generation, with_store};
use crate::{Generation, OccurrenceId, baseline, inventory, storage};
use rusqlite::OptionalExtension;
use rustix::fs::{Stat, fstat};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read, path::Path};

const LIMIT: u64 = 8 * 1024 * 1024;

/// One synthetic original and its evidence. Deliberately not Debug or serializable.
pub struct VerifiedScan {
    generation: Generation,
    occurrence_id: OccurrenceId,
    sha256: String,
    bytes: Vec<u8>,
}

impl VerifiedScan {
    pub fn generation(&self) -> &Generation {
        &self.generation
    }
    pub fn occurrence_id(&self) -> &OccurrenceId {
        &self.occurrence_id
    }
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

fn dimension(text: &str) -> Option<usize> {
    if text.len() > 4 || text.starts_with(['0', '+']) {
        return None;
    }
    text.parse().ok().filter(|n| *n <= 8192)
}

fn validate_p5(bytes: &[u8]) -> Option<()> {
    let mut parts = bytes.strip_prefix(b"P5\n")?.splitn(2, |&b| b == b'\n');
    let (width, height) = std::str::from_utf8(parts.next()?).ok()?.split_once(' ')?;
    let pixels = dimension(width)?.checked_mul(dimension(height)?)?;
    // Never skip whitespace or comments here: even the first byte is a pixel.
    let raster = parts.next()?.strip_prefix(b"255\n")?;
    (raster.len() == pixels).then_some(())
}

// Exact directory entries matter even on case-insensitive filesystems.
fn original(verified: &storage::Verified, path: &str) -> Result<Stat> {
    let mut entries = BTreeMap::new();
    let paths =
        inventory::verified_paths(verified, Some(&mut entries)).map_err(|_| IndexError::Source)?;
    if !inventory::pair_sidecars(paths)
        .documents
        .iter()
        .any(|doc| doc.path == path)
    {
        return Err(IndexError::Source);
    }
    entries.remove(path).ok_or(IndexError::Source)
}

/// Refresh does not hash originals. Supply a trusted synthetic baseline digest.
/// The guards expire on return: extraction must revalidate before publishing.
pub fn verify_scan(
    workspace: &Path,
    binding: &Path,
    state: &Path,
    expected_generation: &Generation,
    id: &OccurrenceId,
    expected_sha256: &str,
) -> Result<VerifiedScan> {
    with_store(workspace, binding, state, false, |db, version, verified| {
        if version < 3 {
            return Err(IndexError::NotRefreshed);
        }
        let source = open_scan(db, verified, expected_generation, id, expected_sha256)?;
        let fresh = storage::verified(workspace, binding).map_err(IndexError::Verification)?;
        if fresh.bytes != verified.bytes || fresh.root != verified.root {
            return Err(IndexError::State);
        }
        source.check(&fresh)?;
        Ok(source.scan)
    })
}

pub(super) struct OpenScan {
    pub scan: VerifiedScan,
    file: std::fs::File,
    expected: Stat,
    path: String,
}

impl OpenScan {
    pub(super) fn check_same(&self, current: &Self, verified: &storage::Verified) -> Result<()> {
        if self.path != current.path || !baseline::unchanged(&self.expected, &current.expected) {
            return Err(IndexError::Source);
        }
        self.check(verified)
    }

    pub(super) fn check(&self, verified: &storage::Verified) -> Result<()> {
        let entry = original(verified, &self.path)?;
        let stat = fstat(&self.file).map_err(|_| IndexError::Source)?;
        if !baseline::unchanged(&self.expected, &entry)
            || !baseline::unchanged(&self.expected, &stat)
        {
            return Err(IndexError::Source);
        }
        Ok(())
    }
}

pub(super) fn open_scan(
    db: &rusqlite::Connection,
    verified: &storage::Verified,
    expected_generation: &Generation,
    id: &OccurrenceId,
    expected_sha256: &str,
) -> Result<OpenScan> {
    let current = generation(db)?;
    if &current != expected_generation {
        return Err(IndexError::StaleGeneration);
    }
    let (occurrence_id, path): (String, String) = db.query_row(
            "SELECT occurrence_id, path FROM snapshot JOIN occurrences USING(row_id) WHERE occurrence_id=?",
            [&id.0], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?.ok_or(IndexError::OccurrenceNotPresent)?;
    let expected = original(verified, &path)?;
    let file = verified.open_file(&path).ok_or(IndexError::Source)?;
    let check_file = || {
        let stat = fstat(&file).map_err(|_| IndexError::Source)?;
        baseline::unchanged(&expected, &stat)
            .then_some(())
            .ok_or(IndexError::Source)
    };
    check_file()?;
    let length = u64::try_from(expected.st_size).map_err(|_| IndexError::Source)?;
    if length > LIMIT {
        return Err(IndexError::ScanTooLarge);
    }
    let mut bytes = vec![0; length as usize];
    let mut reader = &file;
    reader
        .read_exact(&mut bytes)
        .map_err(|_| IndexError::Source)?;
    if reader.read(&mut [0]).map_err(|_| IndexError::Source)? != 0 {
        return Err(IndexError::Source);
    }
    validate_p5(&bytes).ok_or(IndexError::Source)?;
    let sha256 = baseline::hex(&Sha256::digest(&bytes));
    if sha256 != expected_sha256 {
        return Err(IndexError::Source);
    }
    check_file()?;
    Ok(OpenScan {
        file,
        expected,
        path,
        scan: VerifiedScan {
            generation: current,
            occurrence_id: OccurrenceId(occurrence_id),
            sha256,
            bytes,
        },
    })
}
