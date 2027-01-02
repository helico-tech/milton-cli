use crate::{Workspace, baseline, storage};
use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{
        Access, AtFlags, Dir, FileType, Mode, OFlags, Stat, accessat, fstat, open, openat, statat,
    },
    io::Errno,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::File,
    io::Read,
    os::{
        fd::{AsFd, BorrowedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

#[derive(Deserialize)]
struct Config {
    #[serde(flatten)]
    workspace: Workspace,
    archive: Archive,
}

#[derive(Deserialize)]
struct Archive {
    root: String,
}

const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);
const DIRECTORY: OFlags = READ.union(OFlags::DIRECTORY);

#[derive(Serialize)]
pub struct Document {
    pub path: String,
    pub sidecar: Option<String>,
}

#[derive(Serialize)]
pub struct Inventory {
    pub documents: Vec<Document>,
    pub missing_sidecars: Vec<String>,
    pub orphan_sidecars: Vec<String>,
}

pub(crate) fn archive_root(text: &str) -> Result<String> {
    let config: Config =
        toml::from_str(text).context("invalid milton.toml: inventory requires archive.root")?;
    config.workspace.validate()?;
    let root = config.archive.root;
    ensure!(
        root.split('/').all(|part| !matches!(part, "" | "." | "..")),
        "archive.root must contain only normal relative components"
    );
    Ok(root)
}

pub fn inventory(workspace: &Path) -> Result<Inventory> {
    inventory_with(workspace, |_, _| {})
}

fn inventory_with(
    workspace: &Path,
    mut opened: impl FnMut(&str, BorrowedFd<'_>),
) -> Result<Inventory> {
    let mut dir = open(workspace, DIRECTORY, Mode::empty()).context("cannot open workspace")?;
    let mut file = File::from(
        openat(&dir, "milton.toml", READ | OFlags::NONBLOCK, Mode::empty())
            .context("cannot open milton.toml")?,
    );
    ensure!(file.metadata()?.is_file(), "expected a regular milton.toml");
    let mut text = String::new();
    file.read_to_string(&mut text)
        .context("cannot read milton.toml")?;
    let root = archive_root(&text)?;
    // Resolve one component at a time: NOFOLLOW protects only the final name.
    let mut parents = Vec::new();
    for part in root.split('/') {
        let child =
            openat(&dir, part, DIRECTORY, Mode::empty()).context("cannot open archive root")?;
        parents.push((dir, part));
        dir = child;
    }
    opened(&root, dir.as_fd());
    let paths = scan(Dir::read_from(&dir)?, root.clone(), opened, Scan::Legacy)
        .context("cannot complete archive traversal")?;
    for (parent, name) in parents.into_iter().rev() {
        verify_directory(&parent, name, &dir)?;
        dir = parent;
    }
    Ok(pair_sidecars(
        paths.into_iter().map(|(path, _)| path).collect(),
    ))
}

// A baseline needs every entry accounted for, including directory metadata.
// Mail duplicate detection uses the legacy walk, never the tolerant refresh walk.
pub(crate) fn verified_paths(
    storage: &crate::storage::Verified,
    strict: Option<&mut BTreeMap<String, rustix::fs::Stat>>,
) -> Result<Vec<String>> {
    Ok(verified_files(storage, strict)?
        .into_iter()
        .map(|(path, _)| path)
        .collect())
}

pub(crate) fn verified_files(
    storage: &crate::storage::Verified,
    strict: Option<&mut BTreeMap<String, rustix::fs::Stat>>,
) -> Result<Vec<(String, rustix::fs::Stat)>> {
    let mut paths = scan(
        Dir::read_from(&storage.archive)?,
        storage.root.clone(),
        |_, _| {},
        strict.map_or(Scan::Legacy, Scan::Strict),
    )?;
    let marker = format!("{}/.milton-id", storage.root);
    let position = paths
        .iter()
        .position(|(path, _)| *path == marker)
        .context("missing archive marker")?;
    paths.swap_remove(position);
    Ok(paths)
}

pub(crate) fn pair_sidecars(paths: Vec<String>) -> Inventory {
    pair_entries(paths.into_iter().map(|path| (path, true)))
}

// A non-regular entry can occupy a note's name, but cannot be an original.
pub(crate) fn pair_entries(paths: impl IntoIterator<Item = (String, bool)>) -> Inventory {
    let mut remaining = BTreeMap::from_iter(paths);
    let mut documents = Vec::new();
    let mut missing_sidecars = Vec::new();
    let mut orphan_sidecars = Vec::new();
    // Each original sorts before its own sidecar, even in a chain of .md suffixes.
    while let Some((path, regular)) = remaining.pop_first() {
        if !regular {
            continue;
        }
        let sidecar = remaining
            .remove_entry(&format!("{path}.md"))
            .map(|(path, _)| path);
        if sidecar.is_none() {
            if looks_like_sidecar(&path) {
                orphan_sidecars.push(path);
                continue;
            }
            missing_sidecars.push(path.clone());
        }
        documents.push(Document { path, sidecar });
    }
    Inventory {
        documents,
        missing_sidecars,
        orphan_sidecars,
    }
}

fn looks_like_sidecar(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .and_then(|name| name.strip_suffix(".md"))
        .and_then(|base| base.rsplit_once('.'))
        .is_some_and(|(name, ext)| !name.is_empty() && !ext.is_empty())
}

// A removed directory can report EOF. Check its binding before accepting results;
// this cannot detect later changes or provide a snapshot.
fn verify_directory(parent: impl AsFd, name: &str, child: impl AsFd) -> Result<()> {
    let actual = fstat(child)?;
    let named = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
        .context("cannot recheck archive directory")?;
    ensure!(
        FileType::from_raw_mode(named.st_mode) == FileType::Directory
            && (actual.st_dev, actual.st_ino) == (named.st_dev, named.st_ino),
        "archive directory changed during inventory"
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveIssueReason {
    DirectoryUnreadable,
    NameNotUtf8,
    LinkOrSpecialFile,
    NoteNotRegular,
    NoteMultipleLinks,
    NoteTooLarge,
    NoteUnreadable,
    NoteNotText,
}

impl std::fmt::Display for ArchiveIssueReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::DirectoryUnreadable => {
                "directory could not be looked at; its contents were not observed"
            }
            Self::NameNotUtf8 => "name is not UTF-8",
            Self::LinkOrSpecialFile => "link or special file",
            Self::NoteNotRegular => "paired note is a directory, not a regular file",
            Self::NoteMultipleLinks => "paired note has multiple hard links",
            Self::NoteTooLarge => "paired note exceeds 1 MiB",
            Self::NoteUnreadable => "paired note could not be read",
            Self::NoteNotText => "paired note is not UTF-8 text without NUL bytes",
        })
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ArchiveIssue {
    pub path: String,
    pub reason: ArchiveIssueReason,
}

pub(crate) fn sort_issues(issues: &mut Vec<ArchiveIssue>) {
    issues.sort_by(|a, b| (&a.path, a.reason).cmp(&(&b.path, b.reason)));
    issues.dedup();
}

struct ViewedDirectory {
    path: String,
    stamp: Stat,
    entries: Vec<(OsString, Stat)>,
}

#[derive(Default)]
struct WalkChecks {
    dirs: Vec<ViewedDirectory>,
    issues: Vec<ArchiveIssue>,
}

impl WalkChecks {
    fn record_dir(&mut self, path: String, stamp: Stat) -> usize {
        self.dirs.push(ViewedDirectory {
            path,
            stamp,
            entries: Vec::new(),
        });
        self.dirs.len() - 1
    }
}

pub(crate) struct ArchiveWalk {
    root: String,
    pub files: BTreeMap<String, Stat>,
    pub inventory: Inventory,
    pub issues: Vec<ArchiveIssue>,
    dirs: Vec<ViewedDirectory>,
}

pub(crate) fn archive_walk(archive: &File, root: &str) -> Result<ArchiveWalk> {
    let mut checked = WalkChecks::default();
    let files: BTreeMap<_, _> = scan(
        Dir::read_from(archive)?,
        root.into(),
        |_, _| {},
        Scan::Checked(&mut checked),
    )?
    .into_iter()
    .collect();
    Ok(ArchiveWalk {
        root: root.into(),
        inventory: pair_entries(
            files
                .iter()
                .map(|(path, stat)| (path.clone(), is_regular(stat))),
        ),
        files,
        issues: checked.issues,
        dirs: checked.dirs,
    })
}

impl ArchiveWalk {
    fn open_dir(&self, archive: &File, path: &str) -> Result<File> {
        if path == self.root {
            return Ok(archive.try_clone()?);
        }
        path.strip_prefix(&self.root)
            .and_then(|p| p.strip_prefix('/'))
            .and_then(|p| storage::descend(archive, p))
            .context("archive directory changed during traversal")
    }

    // Recheck the observed names without discovering new ones. Directory stamps cover new entries.
    pub(crate) fn recheck(&self, archive: &File) -> Result<()> {
        for seen in &self.dirs {
            let dir = self.open_dir(archive, &seen.path)?;
            ensure!(
                baseline::unchanged(&seen.stamp, &fstat(&dir)?),
                "archive directory changed during traversal"
            );
            for (name, old) in &seen.entries {
                ensure!(
                    baseline::unchanged(old, &statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?),
                    "archive entry changed during traversal"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn note(
        &self,
        archive: &File,
        path: &str,
        read: bool,
    ) -> Result<Result<String, ArchiveIssue>> {
        use ArchiveIssueReason::*;
        let issue = |reason| {
            Ok(Err(ArchiveIssue {
                path: path.into(),
                reason,
            }))
        };
        let expected = &self.files[path];
        match FileType::from_raw_mode(expected.st_mode) {
            FileType::RegularFile => (),
            FileType::Directory => return issue(NoteNotRegular),
            _ => return issue(LinkOrSpecialFile),
        }
        if expected.st_nlink != 1 {
            return issue(NoteMultipleLinks);
        }
        if expected.st_size as u64 > storage::NOTE_LIMIT {
            return issue(NoteTooLarge);
        }
        let (parent, name) = path.rsplit_once('/').context("missing note parent")?;
        let dir = self.open_dir(archive, parent)?;
        match accessat(
            &dir,
            name,
            Access::READ_OK,
            AtFlags::EACCESS | AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(()) => (),
            Err(Errno::ACCESS | Errno::PERM) => return issue(NoteUnreadable),
            Err(error) => return Err(error.into()),
        }
        if !read {
            return Ok(Ok(String::new()));
        }
        let Some(file) = storage::regular(&dir, Path::new(name)) else {
            return issue(NoteUnreadable);
        };
        ensure!(
            baseline::unchanged(expected, &fstat(&file)?),
            "paired note changed before reading"
        );
        let mut bytes = Vec::new();
        let read = (&file)
            .take(storage::NOTE_LIMIT + 1)
            .read_to_end(&mut bytes);
        ensure!(
            baseline::unchanged(expected, &fstat(&file)?),
            "paired note changed during reading"
        );
        if read.is_err() {
            return issue(NoteUnreadable);
        }
        ensure!(
            bytes.len() as i64 == expected.st_size,
            "paired note size changed during reading"
        );
        match String::from_utf8(bytes) {
            Ok(body) if !body.contains('\0') => Ok(Ok(body)),
            _ => issue(NoteNotText),
        }
    }
}

// Pairing is local to one directory. A filing operation need not open unrelated subtrees.
pub(crate) fn direct_files(
    dir: &File,
    prefix: &str,
    archive_root: bool,
) -> Result<Vec<(String, bool)>> {
    Ok(scan(
        Dir::read_from(dir)?,
        prefix.into(),
        |_, _| {},
        Scan::Direct(archive_root),
    )?
    .into_iter()
    .map(|(path, stat)| (path, is_regular(&stat)))
    .collect())
}

fn is_regular(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
}

enum Scan<'a> {
    Legacy,
    Strict(&'a mut BTreeMap<String, Stat>),
    Direct(bool),
    Checked(&'a mut WalkChecks),
}

fn scan(
    dir: Dir,
    root: String,
    mut opened: impl FnMut(&str, BorrowedFd<'_>),
    mut mode: Scan<'_>,
) -> Result<Vec<(String, Stat)>> {
    let mut paths = Vec::new();
    let mut root_view = None;
    if let Scan::Checked(checks) = &mut mode {
        root_view = Some(checks.record_dir(root.clone(), fstat(dir.fd()?)?));
    }
    let mut stack = vec![(dir, root, root_view)];
    while let Some((dir, prefix, view)) = stack.last_mut() {
        let Some(entry) = dir.read().transpose()? else {
            let (child, path, _) = stack.pop().unwrap();
            if let Some((parent, _, _)) = stack.last() {
                verify_directory(parent.fd()?, path.rsplit('/').next().unwrap(), child.fd()?)?;
            }
            continue;
        };
        let name = entry.file_name();
        // The archive-root marker has its own binding recheck.
        if matches!(name.to_bytes(), b"." | b"..")
            || ((*view == Some(0) || matches!(mode, Scan::Direct(true)))
                && name.to_bytes() == b".milton-id")
        {
            continue;
        }
        let stat = statat(dir.fd()?, name, AtFlags::SYMLINK_NOFOLLOW)
            .with_context(|| format!("cannot inspect {name:?} in {prefix:?}"))?;
        let kind = FileType::from_raw_mode(stat.st_mode);
        let regular_or_dir = matches!(kind, FileType::RegularFile | FileType::Directory);
        if let Scan::Checked(checks) = &mut mode {
            let view = view.unwrap();
            checks.dirs[view]
                .entries
                .push((OsStr::from_bytes(name.to_bytes()).into(), stat));
        }
        if matches!(mode, Scan::Checked(_) | Scan::Direct(_))
            && kind == FileType::RegularFile
            && (name.to_bytes() == b".DS_Store" || name.to_bytes().starts_with(b"._"))
        {
            continue;
        }
        if matches!(mode, Scan::Checked(_) | Scan::Direct(_))
            && kind != FileType::RegularFile
            && let Ok(note) = name.to_str()
            && note.ends_with(".md")
        {
            paths.push((format!("{prefix}/{note}"), stat));
        }
        if let Scan::Checked(checks) = &mut mode {
            let reason = if !regular_or_dir {
                Some(ArchiveIssueReason::LinkOrSpecialFile)
            } else if name.to_str().is_err() {
                Some(ArchiveIssueReason::NameNotUtf8)
            } else {
                None
            };
            if let Some(reason) = reason {
                let name = name.to_str().map_or_else(
                    |_| format!("{:?}", OsStr::from_bytes(name.to_bytes())),
                    str::to_owned,
                );
                checks.issues.push(ArchiveIssue {
                    path: format!("{prefix}/{name}"),
                    reason,
                });
                continue;
            }
        }
        if !regular_or_dir {
            ensure!(
                !matches!(mode, Scan::Strict(_)),
                "unsupported archive entry"
            );
            continue;
        }
        if kind == FileType::Directory && matches!(mode, Scan::Direct(_)) {
            continue;
        }
        let name = name.to_str().context("archive name is not UTF-8")?;
        let path = format!("{prefix}/{name}");
        if let Scan::Strict(entries) = &mut mode {
            ensure!(
                entries.insert(path.clone(), stat).is_none(),
                "duplicate archive entry"
            );
        }
        if kind == FileType::RegularFile {
            paths.push((path, stat));
        } else {
            let checked = matches!(mode, Scan::Checked(_));
            let child = openat(dir.fd()?, name, DIRECTORY, Mode::empty()).and_then(|fd| {
                if checked {
                    accessat(
                        &fd,
                        ".",
                        Access::READ_OK | Access::EXEC_OK,
                        AtFlags::EACCESS,
                    )?;
                }
                Ok(fd)
            });
            let child = match child {
                Err(Errno::ACCESS | Errno::PERM) if let Scan::Checked(checks) = &mut mode => {
                    checks.issues.push(ArchiveIssue {
                        path,
                        reason: ArchiveIssueReason::DirectoryUnreadable,
                    });
                    continue;
                }
                other => other.with_context(|| format!("cannot open {path:?}"))?,
            };
            let view = if let Scan::Checked(checks) = &mut mode {
                ensure!(
                    baseline::unchanged(&stat, &fstat(&child)?),
                    "archive directory changed before traversal"
                );
                let view = checks.record_dir(path.clone(), stat);
                #[cfg(test)]
                crate::index::tests::checkpoint("refresh_walk");
                Some(view)
            } else {
                None
            };
            opened(&path, child.as_fd());
            stack.push((Dir::new(child)?, path, view));
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn fixture() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        fs::write(
            temp.path().join("milton.toml"),
            "format_version = 1\n[archive]\nroot = 'A/B'\n",
        )
        .unwrap();
        fs::create_dir_all(temp.path().join("A/B/sub")).unwrap();
        temp
    }

    #[test]
    fn deleted_open_directory_is_not_an_empty_success() {
        let temp = fixture();
        let workspace = temp.path();
        let result = inventory_with(workspace, |path, _| {
            if path == "A/B/sub" {
                fs::remove_dir(workspace.join(path)).unwrap();
            }
        });
        assert!(!workspace.join("A/B/sub").exists());
        assert!(result.is_err());
    }

    #[test]
    fn a_different_directory_at_the_same_root_is_not_the_open_archive() {
        let temp = fixture();
        let workspace = temp.path();
        let result = inventory_with(workspace, |path, _| {
            if path == "A/B" {
                fs::rename(workspace.join(path), workspace.join("moved")).unwrap();
                fs::create_dir(workspace.join(path)).unwrap();
            }
        });
        assert!(workspace.join("moved/sub").is_dir());
        assert!(result.is_err());
    }

    #[test]
    fn replacing_an_open_directory_with_a_link_never_opens_the_target() {
        for (target, suffix) in [("A/B/sub", ""), ("A/B", "sub"), ("A", "B/sub")] {
            let outside = tempfile::tempdir().unwrap();
            let canary = outside.path();
            // A re-open through the replacement would find the remaining components.
            let canary_sub = canary.join(suffix).join("nested");
            fs::create_dir_all(&canary_sub).unwrap();
            fs::write(canary_sub.join("canary"), b"outside archive").unwrap();
            let outside_dirs: Vec<_> = canary_sub
                .ancestors()
                .take_while(|path| path.starts_with(canary))
                .map(|path| {
                    let stat = rustix::fs::stat(path).unwrap();
                    (stat.st_dev, stat.st_ino)
                })
                .collect();

            let temp = fixture();
            let workspace = temp.path();
            fs::create_dir(workspace.join("A/B/sub/nested")).unwrap();
            fs::write(workspace.join("A/B/sub/nested/original"), b"test").unwrap();
            let old = workspace.join(target);
            let moved = workspace.join("moved");
            let result = inventory_with(workspace, |path, fd| {
                let stat = fstat(fd).unwrap();
                assert!(
                    !outside_dirs.contains(&(stat.st_dev, stat.st_ino)),
                    "opened an outside directory as {path} after replacing {target}"
                );
                if path == "A/B/sub" {
                    fs::rename(&old, &moved).unwrap();
                    symlink(canary, &old).unwrap();
                }
            });
            assert_eq!(fs::read_link(&old).unwrap(), canary);
            assert!(result.is_err(), "accepted stale {target}");
        }
    }
}
