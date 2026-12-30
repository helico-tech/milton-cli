use crate::{Baseline, BaselineError, BaselineFile, FileRole, capture_baseline, storage};
use serde::Serialize;
use std::collections::BTreeMap;
use std::{io::Read, path::Path};

#[derive(Debug)]
pub enum DoctorError {
    Evidence,
    Scope,
    Capture(BaselineError),
}

impl DoctorError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Evidence => "invalid_baseline",
            Self::Scope => "baseline_scope_mismatch",
            Self::Capture(error) => error.code(),
        }
    }
}

impl std::fmt::Display for DoctorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "doctor failed: {}", self.code())
    }
}
impl std::error::Error for DoctorError {}

#[derive(Debug, Serialize)]
pub struct DoctorReport {
    pub findings: Vec<Finding>,
}

#[derive(Debug, Serialize)]
pub struct Finding {
    pub path: String,
    pub before: Option<Pairing>,
    pub after: Option<Pairing>,
    pub bytes_changed: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct Pairing {
    pub role: FileRole,
    pub original_path: Option<String>,
}

impl From<BaselineFile> for Pairing {
    fn from(file: BaselineFile) -> Self {
        Self {
            role: file.role,
            original_path: file.original_path,
        }
    }
}

impl std::fmt::Display for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.original_path {
            Some(path) => write!(f, "sidecar of {}", path.escape_debug()),
            None if self.role == FileRole::Original => f.write_str("original"),
            None => f.write_str("orphan sidecar"),
        }
    }
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: ", self.path.escape_debug())?;
        match (&self.before, &self.after) {
            (None, Some(after)) => write!(f, "added ({after})"),
            (Some(before), None) => write!(f, "absent (was {before})"),
            (Some(before), Some(after)) => {
                let bytes = if self.bytes_changed == Some(true) {
                    "changed"
                } else {
                    "unchanged"
                };
                write!(f, "{before} -> {after}; bytes {bytes}")
            }
            (None, None) => Err(std::fmt::Error),
        }
    }
}

fn read(workspace: &std::fs::File, path: &Path) -> Option<Baseline> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    let file = storage::external(workspace, path)?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    // Typed decoding rejects duplicate and unknown keys, but Serde also accepts
    // positional structs and object-shaped unit variants. Require JSON v1 shapes.
    let baseline: Baseline = serde_json::from_slice(&bytes).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    if !json
        .get("files")?
        .as_array()?
        .iter()
        .all(|file| file["role"].is_string())
    {
        return None;
    }
    valid(&baseline).then_some(baseline)
}

fn digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid(baseline: &Baseline) -> bool {
    let files = &baseline.files;
    if baseline.format_version != 1
        || !digest(&baseline.binding_sha256)
        || !files.windows(2).all(|pair| pair[0].path < pair[1].path)
        || files.iter().any(|file| !digest(&file.sha256))
    {
        return false;
    }
    let normal = |path: &str| {
        !path.contains('\0') && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
    };
    if !normal(&baseline.archive_root) {
        return false;
    }
    let prefix = format!("{}/", baseline.archive_root);
    for file in files {
        let Some(relative) = file.path.strip_prefix(&prefix) else {
            return false;
        };
        if !normal(relative)
            || matches!(
                relative.split('/').next(),
                Some(".milton-id" | ".milton-id.md")
            )
        {
            return false;
        }
        // A file cannot also be a directory. Intervening names can sort before '/'.
        let child = format!("{}/", file.path);
        let i = files.partition_point(|other| other.path < child);
        if files
            .get(i)
            .is_some_and(|other| other.path.starts_with(&child))
        {
            return false;
        }
    }
    let paths = files.iter().map(|file| file.path.clone()).collect();
    let inventory = crate::inventory::pair_sidecars(paths);
    let matches = |path: &str, role, original| {
        files
            .binary_search_by(|file| file.path.as_str().cmp(path))
            .is_ok_and(|i| files[i].role == role && files[i].original_path.as_deref() == original)
    };
    inventory.documents.iter().all(|doc| {
        matches(&doc.path, FileRole::Original, None)
            && doc
                .sidecar
                .as_ref()
                .is_none_or(|path| matches(path, FileRole::Sidecar, Some(doc.path.as_str())))
    }) && inventory
        .orphan_sidecars
        .iter()
        .all(|path| matches(path, FileRole::OrphanSidecar, None))
}

/// Compare private external evidence to a complete, verified fresh observation.
pub fn doctor(
    workspace: &Path,
    binding: &Path,
    baseline: &Path,
) -> Result<DoctorReport, DoctorError> {
    let dir = storage::directory(workspace, None).ok_or(DoctorError::Capture(
        BaselineError::Verification(storage::VerificationError::Workspace),
    ))?;
    let old = read(&dir, baseline).ok_or(DoctorError::Evidence)?;
    let new = capture_baseline(workspace, binding).map_err(DoctorError::Capture)?;
    if old.archive_root != new.archive_root || old.binding_sha256 != new.binding_sha256 {
        return Err(DoctorError::Scope);
    }
    let mut locations = BTreeMap::new();
    for file in old.files {
        locations.insert(file.path.clone(), (Some(file), None));
    }
    for file in new.files {
        let path = file.path.clone();
        locations.entry(path).or_default().1 = Some(file);
    }
    let mut findings = Vec::new();
    for (path, (before, after)) in locations {
        if before == after {
            continue;
        }
        let bytes_changed = before
            .as_ref()
            .zip(after.as_ref())
            .map(|(a, b)| a.size_bytes != b.size_bytes || a.sha256 != b.sha256);
        findings.push(Finding {
            path,
            before: before.map(Into::into),
            after: after.map(Into::into),
            bytes_changed,
        });
    }
    Ok(DoctorReport { findings })
}
