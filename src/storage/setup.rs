use super::*;
use anyhow::{Context, Result, bail, ensure};
use rustix::{
    fs::{Access, Dir, accessat, mkdirat},
    io::Errno,
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    env,
    ffi::OsStr,
    io::Write,
    path::{Component, PathBuf},
};

const MARKER: &str = ".milton-id";
const CONFIG: &str = "milton.toml";
const SIGNATURE: &[u8] = b"MSET";

#[derive(Debug, Serialize)]
pub struct SetupIssue {
    pub path: String,
    pub reason: &'static str,
}

#[derive(Debug, Serialize)]
pub struct StorageSetup {
    pub applied: bool,
    pub already_set_up: bool,
    pub workspace: PathBuf,
    pub binding: PathBuf,
    pub state: PathBuf,
    pub additions: Vec<PathBuf>,
    pub document_types: BTreeMap<String, usize>,
    pub other_files: usize,
    pub skipped: Vec<SetupIssue>,
    pub refresh_blockers: Vec<SetupIssue>,
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn data_root() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return Some(home()?.join("Library/Application Support/milton"));
    }
    let xdg = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    if let Some(path) = xdg.filter(|p| p.is_absolute()) {
        return Some(path.join("milton"));
    }
    Some(home()?.join(".local/share/milton"))
}

/// Resolve omitted CLI paths without creating anything. Explicit paths are returned as supplied.
pub fn storage_defaults(
    workspace: &Path,
    binding: Option<&Path>,
    state: Option<&Path>,
    needs_state: bool,
) -> std::result::Result<(PathBuf, Option<PathBuf>), VerificationError> {
    use VerificationError::*;
    if let Some(binding) = binding
        && (!needs_state || state.is_some())
    {
        return Ok((binding.into(), state.map(Path::to_path_buf)));
    }
    let dir = directory(workspace, None).ok_or(Workspace)?;
    let token = root_token(&dir).ok_or(Workspace)?;
    let data = data_root().ok_or(PrivateStorage)?;
    let base = directory(&data, Some(&dir)).ok_or(PrivateStorage)?;
    crate::index::private(&base).map_err(|_| PrivateStorage)?;
    let key = crate::baseline::hex(&token);
    let folder = subdirectory(&base, &key).map_err(|_| PrivateStorage)?;
    crate::index::private(&folder).map_err(|_| PrivateStorage)?;
    let private = data.join(key);
    let binding = if let Some(path) = binding {
        path.to_owned()
    } else {
        let file = regular(&folder, Path::new("binding")).ok_or(PrivateStorage)?;
        crate::index::private(&file).map_err(|_| PrivateStorage)?;
        private.join("binding")
    };
    let state = match (needs_state, state) {
        (_, Some(path)) => Some(path.to_owned()),
        (true, None) => {
            let dir = subdirectory(&folder, "state").map_err(|_| PrivateStorage)?;
            crate::index::private(&dir).map_err(|_| PrivateStorage)?;
            Some(private.join("state"))
        }
        _ => None,
    };
    Ok((binding, state))
}

fn entry(dir: &File, name: &str) -> rustix::io::Result<bool> {
    match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(error),
    }
}

fn present(dir: Option<&File>, name: &str) -> Result<bool> {
    let Some(dir) = dir else {
        return Ok(false);
    };
    if !entry(dir, name)? {
        return Ok(false);
    }
    ensure!(
        has_name(dir, name)?,
        "found a conflicting spelling for {name:?}"
    );
    Ok(true)
}

fn writable(dir: &File) -> rustix::io::Result<()> {
    accessat(
        dir,
        ".",
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    )
}

// Walk from a trusted open directory. In looking mode stop at the first missing component.
fn private_tree(path: &Path, workspace: &File, create: bool) -> Result<Option<File>> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "use an absolute private data path without '..'"
    );
    let mut dir = File::from(open("/", DIRECTORY, Mode::empty())?);
    let root = workspace.metadata()?;
    for component in path.components() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(name) => name,
            _ => bail!("use a physical private data path without '..'"),
        };
        dir = match openat(&dir, name, DIRECTORY, Mode::empty()) {
            Ok(child) => File::from(child),
            Err(Errno::NOENT) => {
                writable(&dir).context("the private data path is not writable")?;
                if !create {
                    return Ok(None);
                }
                mkdirat(&dir, name, Mode::from_raw_mode(0o700))?;
                dir.sync_all()?;
                File::from(openat(&dir, name, DIRECTORY, Mode::empty())?)
            }
            Err(error) => {
                return Err(error).context("the private data path is unsafe or inaccessible");
            }
        };
        let meta = dir.metadata()?;
        ensure!(
            (root.dev(), root.ino()) != (meta.dev(), meta.ino()),
            "private data must be outside the workspace; check HOME or XDG_DATA_HOME"
        );
    }
    Ok(Some(dir))
}

fn read_private<const N: usize>(dir: &File, name: &str) -> Result<[u8; N]> {
    let file = regular(dir, Path::new(name)).with_context(|| format!("unsafe private {name:?}"))?;
    crate::index::private(&file)?;
    fixed(file)
        .with_context(|| format!("wrong length for private {name:?}; preserve it for review"))
}

fn put_file(dir: &File, name: &str, bytes: &[u8], exists: bool) -> Result<()> {
    if exists {
        // A killed process may have left complete bytes just before syncing them.
        regular(dir, Path::new(name))
            .context("a setup file changed before publication")?
            .sync_all()?;
        dir.sync_all()?;
        return Ok(());
    }
    let mut file = File::from(
        openat(
            dir,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )
        .with_context(|| format!("cannot exclusively create {name:?}"))?,
    );
    file.write_all(bytes)?;
    file.sync_all()?;
    dir.sync_all()?;
    Ok(())
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("cannot get random bytes: {e}"))?;
    Ok(bytes)
}

fn evidence(dir: &File, token: &[u8; 16]) -> Result<[u8; 32]> {
    let stat = dir.metadata()?;
    ensure!(
        stat.ino() != 0,
        "this filesystem does not supply usable inode numbers"
    );
    let mut bytes = [0; 32];
    bytes[..8].copy_from_slice(&stat.dev().to_le_bytes());
    bytes[8..16].copy_from_slice(&stat.ino().to_le_bytes());
    bytes[16..].copy_from_slice(token);
    Ok(bytes)
}

fn setup_children(parent: Option<&File>, allowed: &[&str]) -> Result<()> {
    if let Some(dir) = parent {
        crate::index::private(dir)?;
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            ensure!(
                matches!(name.to_bytes(), b"." | b"..")
                    || allowed
                        .iter()
                        .any(|allowed| name.to_bytes() == allowed.as_bytes()),
                "unexpected private entry {name:?}; preserve it for review"
            );
        }
    }
    Ok(())
}

fn optional_dir(parent: Option<&File>, name: &str) -> Result<Option<File>> {
    if !present(parent, name)? {
        return Ok(None);
    }
    let dir = subdirectory(parent.unwrap(), name)
        .with_context(|| format!("unsafe private directory {name:?}"))?;
    crate::index::private(&dir)?;
    Ok(Some(dir))
}

fn opened_or_add(opened: Option<File>, parent: &File, name: &str) -> Result<File> {
    let child = if let Some(opened) = opened {
        opened
    } else {
        mkdirat(parent, name, Mode::from_raw_mode(0o700))?;
        subdirectory(parent, name)?
    };
    parent.sync_all()?;
    Ok(child)
}

/// Preview or explicitly set up an existing, quiescent archive and its parent workspace.
pub fn setup_storage(path: &Path, apply: bool) -> Result<StorageSetup> {
    let path = std::path::absolute(path)?;
    let workspace = path
        .parent()
        .context("choose an archive folder inside a dedicated workspace, not a drive root")?;
    let root = path
        .file_name()
        .and_then(OsStr::to_str)
        .context("the archive folder name must be UTF-8")?;
    let dir = directory(workspace, None).context(
        "cannot open the workspace parent; use a writable physical folder without links",
    )?;
    let archive = subdirectory(&dir, root)
        .context("cannot open the archive; connect it and use its physical path without links")?;
    let meta = dir.metadata()?;
    let home_is_workspace = home()
        .and_then(|p| directory(&p, None))
        .and_then(|p| p.metadata().ok())
        .is_some_and(|p| (p.dev(), p.ino()) == (meta.dev(), meta.ino()));
    let protected = workspace
        .to_str()
        .context("the workspace path must be UTF-8")?
        .to_ascii_lowercase();
    ensure!(
        !home_is_workspace
            && !matches!(
                protected.as_str(),
                "/" | "/home"
                    | "/users"
                    | "/library"
                    | "/volumes"
                    | "/mnt"
                    | "/media"
                    | "/tmp"
                    | "/private/tmp"
                    | "/var"
                    | "/private/var"
            )
            && ![
                "/system",
                "/usr",
                "/etc",
                "/private/etc",
                "/bin",
                "/sbin",
                "/dev",
                "/proc",
                "/sys"
            ]
            .iter()
            .any(|base| Path::new(&protected).starts_with(base)),
        "choose an archive inside a dedicated workspace, not directly in a home, system or mount folder"
    );
    let archive_meta = archive.metadata()?;
    ensure!(
        meta.dev() == archive_meta.dev(),
        "the archive is a mount root; use an archive folder inside a workspace on that drive"
    );
    ensure!(
        meta.ino() != 0 && archive_meta.ino() != 0 && meta.ino() != archive_meta.ino(),
        "this filesystem does not supply distinct, usable directory inodes"
    );
    let lock = if apply {
        Some(
            wait_for_lock(
                LOCK_WAIT,
                || {
                    DirectoryLock::acquire(
                        dir.try_clone().map_err(std::fs::TryLockError::Error)?,
                        true,
                    )
                },
                |e| matches!(e, std::fs::TryLockError::WouldBlock),
            )
            .context("cannot lock the workspace; wait for other Milton commands")?,
        )
    } else {
        None
    };
    let workspace_marked = present(Some(&dir), MARKER)?;
    let archive_marked = present(Some(&archive), MARKER)?;
    for (folder, label) in [(&dir, "workspace"), (&archive, "archive")] {
        ensure!(
            !entry(folder, ".milton-id.md")?,
            "found a conflicting .milton-id.md in the {label}"
        );
    }
    let config_present = present(Some(&dir), CONFIG)?;
    let config_text = if config_present {
        let text = config(&dir).context("found an unreadable or unsafe milton.toml")?;
        let configured = crate::inventory::archive_root(&text).ok().context(
            "found an invalid milton.toml; correct its format and archive.root before setup",
        )?;
        let selected = match descend(&dir, &configured) {
            Some(d) => d.metadata()?,
            None => bail!("milton.toml does not name this archive"),
        };
        let actual = archive.metadata()?;
        ensure!(
            !configured.contains('/')
                && (selected.dev(), selected.ino()) == (actual.dev(), actual.ino()),
            "milton.toml does not name this archive"
        );
        text
    } else {
        ensure!(
            !workspace_marked && !archive_marked,
            "found marker evidence without milton.toml; do not re-link an existing archive"
        );
        let escaped = toml::Value::String(root.to_string());
        format!("format_version = 1\n[archive]\nroot = {escaped}\n")
    };
    let workspace_token = if workspace_marked {
        let token = root_token(&dir).context("found an invalid workspace marker")?;
        ensure!(
            token.starts_with(SIGNATURE),
            "found a workspace marker not made by storage setup; preserve it and its trusted binding"
        );
        Some(token)
    } else {
        ensure!(
            !archive_marked,
            "found an archive marker without its workspace; copies and restored backups cannot be linked"
        );
        if apply {
            let mut token: [u8; 16] = random()?;
            token[..SIGNATURE.len()].copy_from_slice(SIGNATURE);
            Some(token)
        } else {
            None
        }
    };
    let data =
        data_root().context("set HOME or an absolute platform data path for private state")?;
    ensure!(
        data.to_str().is_some(),
        "the private data path must be UTF-8"
    );
    let base = private_tree(&data, &dir, false)?;
    if let Some(base) = &base {
        crate::index::private(base)
            .context("the Milton data folder must belong to you and be private (mode 0700)")?;
    }
    let name = workspace_token
        .map(|t| crate::baseline::hex(&t))
        .unwrap_or_else(|| "<workspace-token>".into());
    let private = if workspace_token.is_some() {
        optional_dir(base.as_ref(), &name)?
    } else {
        None
    };
    let private_path = data.join(&name);
    let mut report = StorageSetup {
        applied: apply,
        already_set_up: archive_marked,
        workspace: workspace.into(),
        binding: private_path.join("binding"),
        state: private_path.join("state"),
        additions: Vec::new(),
        document_types: BTreeMap::new(),
        other_files: 0,
        skipped: Vec::new(),
        refresh_blockers: Vec::new(),
    };
    if archive_marked {
        ensure!(
            present(private.as_ref(), "binding")?,
            "found an archive marker but its original private binding is missing; copies and restored backups cannot be linked"
        );
        drop(lock);
        let (binding, state) = storage_defaults(workspace, None, None, true)?;
        crate::index_status(workspace, &binding, &state.unwrap())?;
        survey(&archive, &mut report);
        return Ok(report);
    }

    writable(&dir).context(
        "the workspace is not writable; choose a dedicated parent folder you can write to",
    )?;
    writable(&archive).context("the archive is not writable; use a writable archive folder")?;
    if !workspace_marked {
        ensure!(
            private.is_none(),
            "a newly selected private folder is already in use"
        );
    }
    if let Some(folder) = private.as_ref().or(base.as_ref()) {
        writable(folder).context("the private data folder is not writable")?;
    }
    setup_children(private.as_ref(), &["binding", "state"])?;
    let bound = present(private.as_ref(), "binding")?;
    let state = optional_dir(private.as_ref(), "state")?;
    ensure!(
        bound || state.is_none(),
        "found private state without its binding; do not recreate the binding"
    );
    let bytes = if bound {
        let bytes = read_private::<72>(private.as_ref().unwrap(), "binding")?;
        let token = bytes[56..].try_into().unwrap();
        ensure!(
            &bytes[..8] == b"MILTON\0\x01"
                && workspace_token != Some(token)
                && bytes[16..40] == evidence(&dir, &workspace_token.unwrap())?[8..]
                && bytes[48..56] == archive_meta.ino().to_le_bytes(),
            "private binding does not match these folders; copies and restored backups cannot be linked"
        );
        Some(bytes)
    } else if let Some(workspace_token) = workspace_token.filter(|_| apply) {
        let archive_token = random()?;
        ensure!(
            workspace_token != archive_token,
            "duplicate random storage tokens; try setup again"
        );
        let mut bytes = [0; 72];
        bytes[..8].copy_from_slice(b"MILTON\0\x01");
        bytes[8..40].copy_from_slice(&evidence(&dir, &workspace_token)?);
        bytes[40..].copy_from_slice(&evidence(&archive, &archive_token)?);
        Some(bytes)
    } else {
        None
    };
    setup_children(state.as_ref(), &["witness", "index"])?;
    let witnessed = present(state.as_ref(), "witness")?;
    let index = optional_dir(state.as_ref(), "index")?;
    ensure!(
        witnessed || index.is_none(),
        "found an index without its witness; preserve it for review"
    );
    setup_children(index.as_ref(), &["store.sqlite3"])?;
    let stored = present(index.as_ref(), "store.sqlite3")?;
    let witness = if witnessed {
        Some(read_private::<32>(state.as_ref().unwrap(), "witness")?)
    } else if apply {
        Some(random()?)
    } else {
        None
    };
    let image = match (&bytes, &witness) {
        (Some(bytes), Some(witness)) if stored || apply => {
            Some(crate::index::empty_index_bytes(bytes, witness)?)
        }
        _ => None,
    };
    if stored {
        let file = regular(index.as_ref().unwrap(), Path::new("store.sqlite3"))
            .context("unsafe private store.sqlite3")?;
        crate::index::private(&file)?;
        let expected = image.as_ref().unwrap();
        let mut found = Vec::new();
        file.take(expected.len() as u64 + 1)
            .read_to_end(&mut found)?;
        ensure!(
            &found == expected,
            "found a private index other than the exact initial index; preserve it for review"
        );
    }
    for (missing, path) in [
        (!config_present, workspace.join(CONFIG)),
        (!workspace_marked, workspace.join(MARKER)),
        (!bound, report.binding.clone()),
        (!witnessed, report.state.join("witness")),
        (!stored, report.state.join("index/store.sqlite3")),
        (true, path.join(MARKER)),
    ] {
        if missing {
            report.additions.push(path);
        }
    }
    survey(&archive, &mut report);
    if apply {
        let named = directory(workspace, None).context("workspace disappeared during setup")?;
        let named_archive = subdirectory(&named, root)
            .context("archive disappeared during setup")?
            .metadata()?;
        let named = named.metadata()?;
        ensure!(
            (named.dev(), named.ino()) == (meta.dev(), meta.ino())
                && (named_archive.dev(), named_archive.ino())
                    == (archive_meta.dev(), archive_meta.ino()),
            "storage changed during setup; reconnect the original archive and try again"
        );
        put_file(&dir, CONFIG, config_text.as_bytes(), config_present)?;
        put_file(&dir, MARKER, &workspace_token.unwrap(), workspace_marked)?;
        let base = private_tree(&data, &dir, true)?.unwrap();
        crate::index::private(&base)?;
        let private = opened_or_add(private, &base, &name)?;
        let bytes = bytes.unwrap();
        put_file(&private, "binding", &bytes, bound)?;
        let state = opened_or_add(state, &private, "state")?;
        put_file(&state, "witness", &witness.unwrap(), witnessed)?;
        let index = opened_or_add(index, &state, "index")?;
        put_file(&index, "store.sqlite3", &image.unwrap(), stored)?;
        // The archive marker publishes enrollment only after private state is durable.
        put_file(&archive, MARKER, &bytes[56..], false)?;
    }
    Ok(report)
}

fn survey(archive: &File, report: &mut StorageSetup) {
    use crate::index::document_text::{companion, expected_type};
    let issue = |path, reason| SetupIssue { path, reason };
    let mut files = BTreeMap::new();
    let mut dirs = vec![(Dir::read_from(archive), String::new())];
    while let Some((dir, prefix)) = dirs.last_mut() {
        let next = match dir {
            Ok(dir) => dir.read().transpose(),
            Err(e) => Err(*e),
        };
        let entry = match next {
            Ok(Some(entry)) => entry,
            other => {
                if other.is_err() {
                    report
                        .refresh_blockers
                        .push(issue(format!("{prefix}."), "directory cannot be read"));
                }
                dirs.pop();
                continue;
            }
        };
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..")
            || (prefix.is_empty() && name.to_bytes() == MARKER.as_bytes())
        {
            continue;
        }
        let stat = dir
            .as_ref()
            .unwrap()
            .fd()
            .and_then(|fd| statat(fd, name, AtFlags::SYMLINK_NOFOLLOW));
        let display = || match name.to_str() {
            Ok(name) => format!("{prefix}{name}"),
            Err(_) => format!("{prefix}{:?}", OsStr::from_bytes(name.to_bytes())),
        };
        let Ok(stat) = stat else {
            report
                .refresh_blockers
                .push(issue(display(), "entry cannot be inspected"));
            continue;
        };
        let kind = FileType::from_raw_mode(stat.st_mode);
        if !matches!(kind, FileType::RegularFile | FileType::Directory) {
            report
                .skipped
                .push(issue(display(), "link or special file"));
            continue;
        }
        let Ok(name) = name.to_str() else {
            report
                .refresh_blockers
                .push(issue(display(), "name is not UTF-8"));
            continue;
        };
        let path = format!("{prefix}{name}");
        let fd = dir.as_ref().unwrap().fd();
        match kind {
            FileType::Directory => {
                let child = fd
                    .and_then(|fd| openat(fd, name, DIRECTORY, Mode::empty()))
                    .and_then(Dir::new);
                if child.is_err() {
                    report
                        .refresh_blockers
                        .push(issue(path, "directory cannot be opened"));
                } else {
                    dirs.push((child, format!("{path}/")));
                }
            }
            _ if companion(&path) => report.skipped.push(issue(path, "AppleDouble companion")),
            _ => {
                let problem = if stat.st_nlink != 1 {
                    Some("paired note has multiple hard links")
                } else if stat.st_size > 1024 * 1024 {
                    Some("paired note exceeds 1 MiB")
                } else if fd
                    .and_then(|fd| {
                        accessat(
                            fd,
                            name,
                            Access::READ_OK,
                            AtFlags::EACCESS | AtFlags::SYMLINK_NOFOLLOW,
                        )
                    })
                    .is_err()
                {
                    Some("paired note is not readable")
                } else {
                    None
                };
                files.insert(path, problem);
            }
        }
    }
    let inventory = crate::inventory::pair_sidecars(files.keys().cloned().collect());
    for item in inventory.documents {
        if let Some(kind) = expected_type(&item.path) {
            *report.document_types.entry(kind).or_default() += 1;
        } else {
            report.other_files += 1;
        }
        if let Some(path) = item.sidecar
            && let Some(problem) = files[&path]
        {
            report.refresh_blockers.push(issue(path, problem));
        }
    }
    report.other_files += inventory.orphan_sidecars.len();
    report.skipped.sort_by(|a, b| a.path.cmp(&b.path));
    report.refresh_blockers.sort_by(|a, b| a.path.cmp(&b.path));
}
