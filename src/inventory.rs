use crate::Workspace;
use anyhow::{Context, Result, ensure};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fstat, open, openat, statat};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    os::fd::{AsFd, BorrowedFd},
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
    let paths = scan(Dir::read_from(&dir)?, root.clone(), opened, None)
        .context("cannot complete archive traversal")?;
    for (parent, name) in parents.into_iter().rev() {
        verify_directory(&parent, name, &dir)?;
        dir = parent;
    }
    Ok(pair_sidecars(
        paths.into_iter().map(|(path, _)| path).collect(),
    ))
}

pub(crate) fn verified_inventory(storage: &crate::storage::Verified) -> Result<Inventory> {
    Ok(pair_sidecars(verified_paths(storage, None)?))
}

// A baseline needs every entry accounted for, including directory metadata.
// Legacy inventory and refresh intentionally skip links and special files.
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
        strict,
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
    let mut remaining = std::collections::BTreeSet::from_iter(paths);
    let mut documents = Vec::new();
    let mut missing_sidecars = Vec::new();
    let mut orphan_sidecars = Vec::new();
    // Each original sorts before its own sidecar, even in a chain of .md suffixes.
    while let Some(path) = remaining.pop_first() {
        let sidecar = remaining.take(&format!("{path}.md"));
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

fn scan(
    dir: Dir,
    root: String,
    mut opened: impl FnMut(&str, BorrowedFd<'_>),
    mut strict: Option<&mut BTreeMap<String, rustix::fs::Stat>>,
) -> Result<Vec<(String, rustix::fs::Stat)>> {
    let mut paths = Vec::new();
    let mut stack = vec![(dir, root)];
    while let Some((dir, prefix)) = stack.last_mut() {
        let Some(entry) = dir.read().transpose()? else {
            let (child, path) = stack.pop().unwrap();
            if let Some((parent, _)) = stack.last() {
                let name = path.rsplit('/').next().unwrap();
                verify_directory(parent.fd()?, name, child.fd()?)?;
            }
            continue;
        };
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let stat = statat(dir.fd()?, name, AtFlags::SYMLINK_NOFOLLOW)
            .with_context(|| format!("cannot inspect {name:?} in {prefix:?}"))?;
        let kind = FileType::from_raw_mode(stat.st_mode);
        if !matches!(kind, FileType::RegularFile | FileType::Directory) {
            ensure!(strict.is_none(), "unsupported archive entry");
            continue;
        }
        let name = name.to_str().context("archive name is not UTF-8")?;
        let path = format!("{prefix}/{name}");
        if let Some(entries) = &mut strict {
            ensure!(
                entries.insert(path.clone(), stat).is_none(),
                "duplicate archive entry"
            );
        }
        if kind == FileType::RegularFile {
            paths.push((path, stat));
        } else {
            let child = openat(dir.fd()?, name, DIRECTORY, Mode::empty())
                .with_context(|| format!("cannot open {path:?}"))?;
            opened(&path, child.as_fd());
            stack.push((Dir::new(child)?, path));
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
