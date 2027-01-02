use crate::{inventory, storage};
use rustix::fs::{Stat, fstat};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub format_version: u32,
    pub archive_root: String,
    pub binding_sha256: String,
    pub files: Vec<BaselineFile>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BaselineFile {
    pub path: String,
    pub role: FileRole,
    #[serde(deserialize_with = "Option::deserialize")]
    pub original_path: Option<String>,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum FileRole {
    Original,
    Sidecar,
    OrphanSidecar,
}

#[derive(Debug)]
pub enum BaselineError {
    Verification(storage::VerificationError),
    Source,
    Busy,
}

impl BaselineError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Verification(e) => e.code(),
            Self::Source => "invalid_baseline_source",
            Self::Busy => "workspace_busy",
        }
    }
}

impl std::fmt::Display for BaselineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "baseline capture failed: {}", self.code())
    }
}
impl std::error::Error for BaselineError {}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

// Ignore atime: our own reads can change it.
pub(crate) fn unchanged(a: &Stat, b: &Stat) -> bool {
    a.st_dev == b.st_dev
        && a.st_ino == b.st_ino
        && a.st_mode == b.st_mode
        && a.st_nlink == b.st_nlink
        && a.st_size == b.st_size
        && a.st_mtime == b.st_mtime
        && a.st_mtime_nsec == b.st_mtime_nsec
        && a.st_ctime == b.st_ctime
        && a.st_ctime_nsec == b.st_ctime_nsec
}

pub(crate) fn hash_file(file: &File, expected: &Stat) -> Option<String> {
    hash_file_bytes(file, expected).map(|hash| hex(&hash))
}

pub(crate) fn hash_file_bytes(file: &File, expected: &Stat) -> Option<[u8; 32]> {
    let length = u64::try_from(expected.st_size).ok()?;
    let mut reader = file.take(length + 1);
    let mut digest = Sha256::new();
    let mut size = 0;
    let mut buffer = [0; 65536];
    loop {
        let n = reader.read(&mut buffer).ok()?;
        if n == 0 {
            break;
        }
        size += n as u64;
        digest.update(&buffer[..n]);
    }
    (size == length && unchanged(expected, &fstat(file).ok()?)).then(|| digest.finalize().into())
}

/// Observe a trusted, quiescent synthetic archive without opening an index.
pub fn capture_baseline(workspace: &Path, binding: &Path) -> Result<Baseline, BaselineError> {
    use BaselineError::{Source, Verification};
    let (first, _lock) = storage::wait_for_lock(
        storage::LOCK_WAIT,
        || {
            let first = storage::verified(workspace, binding).map_err(Verification)?;
            let lock = storage::DirectoryLock::acquire(
                first.workspace.try_clone().map_err(|_| Source)?,
                false,
            )
            .map_err(|error| match error {
                std::fs::TryLockError::WouldBlock => BaselineError::Busy,
                _ => Source,
            })?;
            Ok((first, lock))
        },
        |error| matches!(error, BaselineError::Busy),
    )?;
    let recheck = || {
        let current = storage::verified(workspace, binding).map_err(Verification)?;
        if !first.same_session(&current) {
            return Err(Source);
        }
        Ok(current)
    };
    let verified = recheck()?;
    let baseline = observe(&verified)?;
    recheck()?;
    Ok(baseline)
}

// The caller holds the workspace lock and rechecks the binding before publication.
pub(crate) fn observe(verified: &storage::Verified) -> Result<Baseline, BaselineError> {
    use BaselineError::Source;
    let root = fstat(&verified.archive).map_err(|_| Source)?;
    let mut entries = BTreeMap::new();
    let paths = inventory::verified_paths(verified, Some(&mut entries)).map_err(|_| Source)?;
    let mut files = Vec::with_capacity(paths.len());
    let inventory = inventory::pair_sidecars(paths);
    let mut record = |path: String, role, original_path| {
        let expected = entries.get(&path).ok_or(Source)?;
        let length = u64::try_from(expected.st_size).map_err(|_| Source)?;
        let file = verified.open_file(&path).ok_or(Source)?;
        if !unchanged(expected, &fstat(&file).map_err(|_| Source)?) {
            return Err(Source);
        }
        let sha256 = hash_file(&file, expected).ok_or(Source)?;
        files.push(BaselineFile {
            path,
            role,
            original_path,
            size_bytes: length,
            sha256,
        });
        Ok(())
    };
    for doc in inventory.documents {
        if let Some(sidecar) = doc.sidecar {
            record(sidecar, FileRole::Sidecar, Some(doc.path.clone()))?;
        }
        record(doc.path, FileRole::Original, None)?;
    }
    for path in inventory.orphan_sidecars {
        record(path, FileRole::OrphanSidecar, None)?;
    }
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    #[cfg(test)]
    crate::index::tests::checkpoint("baseline");
    let mut current = BTreeMap::new();
    inventory::verified_paths(verified, Some(&mut current)).map_err(|_| Source)?;
    if entries.len() != current.len()
        || entries
            .iter()
            .any(|(path, stat)| !current.get(path).is_some_and(|s| unchanged(stat, s)))
        || !unchanged(&root, &fstat(&verified.archive).map_err(|_| Source)?)
    {
        return Err(Source);
    }
    Ok(Baseline {
        format_version: 1,
        archive_root: verified.root.clone(),
        binding_sha256: hex(&Sha256::digest(verified.bytes)),
        files,
    })
}
