use super::*;
use anyhow::{Context, Result, ensure};
use rustix::{
    fs::{Access, Dir, RenameFlags, accessat, mkdirat, renameat_with},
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
const FOLDER_HINT: &str = "Use a dedicated workspace parent, for example ~/Paperwork/Archive with ~/Paperwork as the workspace.";

#[derive(Debug, Serialize)]
pub struct SetupIssue {
    pub path: String,
    pub reason: &'static str,
}

#[derive(Debug, Serialize)]
pub struct StorageSetup {
    pub applied: bool,
    pub already_set_up: bool,
    pub restores_archive_marker: bool,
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

fn binding_file(dir: &File) -> Option<File> {
    let file = regular(dir, Path::new("binding"))?;
    crate::index::private(&file).ok()?;
    Some(file)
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
        binding_file(&folder).ok_or(PrivateStorage)?;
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

fn exists(dir: &File, name: &str) -> rustix::io::Result<bool> {
    match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(error),
    }
}

fn present(dir: &File, name: &str) -> Result<bool> {
    if !exists(dir, name)? {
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

fn id(dir: &File) -> rustix::io::Result<(u64, u64)> {
    let stat = fstat(dir)?;
    #[allow(clippy::unnecessary_cast)] // rustix stat fields have platform-dependent widths.
    Ok((stat.st_dev as u64, stat.st_ino as u64))
}

fn private_tree(path: &Path, workspace: (u64, u64), create: bool) -> Result<Option<File>> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "use an absolute private data path without '..'"
    );
    let mut dir = File::from(open("/", DIRECTORY, Mode::empty())?);
    for component in path.components() {
        ensure!(
            id(&dir)? != workspace,
            "private data must be outside the workspace. {FOLDER_HINT}"
        );
        let Component::Normal(name) = component else {
            continue;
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
    }
    ensure!(
        id(&dir)? != workspace,
        "private data must be outside the workspace. {FOLDER_HINT}"
    );
    crate::index::private(&dir)
        .context("the Milton data folder must belong to you and be private (mode 0700)")?;
    Ok(Some(dir))
}

fn put_file(dir: &File, name: &str, bytes: &[u8], present: bool) -> Result<()> {
    let file = if present {
        regular(dir, Path::new(name)).context("a setup file changed before publication")?
    } else {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut file = File::from(
            openat(dir, name, flags, Mode::from_raw_mode(0o600))
                .with_context(|| format!("cannot exclusively create {name:?}"))?,
        );
        file.write_all(bytes)?;
        file
    };
    file.sync_all()?;
    dir.sync_all()?;
    Ok(())
}

fn random_token() -> Result<[u8; 16]> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("cannot get random bytes: {e}"))?;
    Ok(bytes)
}

fn publish_private(
    data: &Path,
    base: &File,
    key: &str,
    workspace: (u64, u64),
    archive: (u64, u64),
    token: [u8; 16],
) -> Result<[u8; 16]> {
    let archive_token = random_token()?;
    ensure!(
        archive_token != token,
        "duplicate random storage tokens; try setup again"
    );
    let mut binding = [0; 72];
    binding[..8].copy_from_slice(b"MILTON\0\x01");
    for (record, ((dev, ino), token)) in binding[8..]
        .as_chunks_mut::<32>()
        .0
        .iter_mut()
        .zip([(workspace, token), (archive, archive_token)])
    {
        record[..8].copy_from_slice(&dev.to_le_bytes());
        record[8..16].copy_from_slice(&ino.to_le_bytes());
        record[16..].copy_from_slice(&token);
    }
    let name = format!(".setup-{}", crate::baseline::hex(&random_token()?));
    let path = data.join(&name);
    mkdirat(base, name.as_str(), Mode::from_raw_mode(0o700))?;
    let result = (|| {
        let pending = subdirectory(base, &name)?;
        put_file(&pending, "binding", &binding, false)?;
        mkdirat(&pending, "state", Mode::from_raw_mode(0o700))?;
        let state = subdirectory(&pending, "state")?;
        crate::index::create_index(&path.join("state"), &state, &binding)?;
        pending.sync_all()?;
        renameat_with(base, name.as_str(), base, key, RenameFlags::NOREPLACE)?;
        base.sync_all()?;
        Ok(archive_token)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&path);
    }
    result
}

/// Preview or explicitly set up an existing, quiescent archive and its parent workspace.
pub fn setup_storage(path: &Path, apply: bool) -> Result<StorageSetup> {
    let path = std::path::absolute(path)?;
    let workspace = path.parent().with_context(|| FOLDER_HINT)?;
    let root = path
        .file_name()
        .and_then(OsStr::to_str)
        .context("the archive folder name must be UTF-8")?;
    let dir = directory(workspace, None).context(
        "cannot open the workspace parent; use a writable physical folder without links",
    )?;
    let archive = subdirectory(&dir, root)
        .context("cannot open the archive; connect it and use its physical path without links")?;
    let (parent, child) = (id(&dir)?, id(&archive)?);
    ensure!(
        parent.0 == child.0,
        "the archive is a mount root. {FOLDER_HINT}"
    );
    ensure!(
        parent.1 != 0 && child.1 != 0 && parent.1 != child.1,
        "this filesystem does not supply distinct, usable directory inodes"
    );
    ensure!(
        workspace.to_str().is_some(),
        "the workspace path must be UTF-8"
    );
    // On Linux an external XDG_DATA_HOME need not be beneath HOME.
    ensure!(
        home()
            .and_then(|p| directory(&p, None))
            .and_then(|p| id(&p).ok())
            != Some(parent),
        "the home folder cannot be the workspace. {FOLDER_HINT}"
    );
    writable(&dir).with_context(|| format!("the workspace is not writable. {FOLDER_HINT}"))?;
    writable(&archive).context("the archive is not writable; use a writable archive folder")?;
    let _lock = wait_for_lock(
        LOCK_WAIT,
        || {
            DirectoryLock::acquire(
                dir.try_clone().map_err(std::fs::TryLockError::Error)?,
                apply,
            )
        },
        |e| matches!(e, std::fs::TryLockError::WouldBlock),
    )
    .context("cannot lock the workspace; wait for other Milton commands")?;

    let workspace_marked = present(&dir, MARKER)?;
    let archive_marked = present(&archive, MARKER)?;
    for (folder, label) in [(&dir, "workspace"), (&archive, "archive")] {
        ensure!(
            !exists(folder, ".milton-id.md")?,
            "found a conflicting .milton-id.md in the {label}"
        );
    }
    let config_present = present(&dir, CONFIG)?;
    let config_text = if config_present {
        let text = config(&dir).context("found an unreadable or unsafe milton.toml")?;
        let configured = crate::inventory::archive_root(&text).ok().context(
            "found an invalid milton.toml; correct its format and archive.root before setup",
        )?;
        ensure!(
            !configured.contains('/')
                && subdirectory(&dir, &configured).and_then(|d| id(&d)) == Ok(child),
            "milton.toml does not name this archive"
        );
        text
    } else {
        ensure!(
            !workspace_marked && !archive_marked,
            "found marker evidence without milton.toml; do not re-link an existing archive"
        );
        format!(
            "format_version = 1\n[archive]\nroot = {}\n",
            toml::Value::String(root.to_string())
        )
    };
    let token = if workspace_marked {
        Some(root_token(&dir).context("found an invalid workspace marker")?)
    } else if apply {
        Some(random_token()?)
    } else {
        None
    };
    let data =
        data_root().context("set HOME or an absolute platform data path for private state")?;
    ensure!(
        data.to_str().is_some(),
        "the private data path must be UTF-8"
    );
    let base = private_tree(&data, parent, false)?;
    let key = token
        .map(|t| crate::baseline::hex(&t))
        .unwrap_or_else(|| "<workspace-token>".into());
    let private = data.join(&key);
    let binding = private.join("binding");
    let state = private.join("state");
    let existing = if let Some(base) = &base
        && token.is_some()
        && present(base, &key)?
    {
        ensure!(
            workspace_marked,
            "a newly selected private folder is already in use"
        );
        let folder = subdirectory(base, &key).context("unsafe private workspace folder")?;
        crate::index::private(&folder)?;
        binding_file(&folder)
            .context("the original private binding is missing or unsafe; do not replace it")?;
        let verified = verified_with(workspace, &binding, !archive_marked)?;
        ensure!(
            id(&verified.workspace)? == parent && id(&verified.archive)? == child,
            "storage changed during setup; reconnect the original archive and try again"
        );
        crate::index::check_setup_index(&state, &verified)?;
        Some(verified)
    } else {
        ensure!(
            !archive_marked,
            "found an archive marker without its original private binding; copies and restored backups cannot be linked"
        );
        if let Some(base) = &base {
            writable(base).context("the private data folder is not writable")?;
        }
        None
    };

    let mut report = StorageSetup {
        applied: apply,
        already_set_up: archive_marked,
        restores_archive_marker: existing.is_some() && !archive_marked,
        workspace: workspace.into(),
        binding,
        state,
        additions: Vec::new(),
        document_types: BTreeMap::new(),
        other_files: 0,
        skipped: Vec::new(),
        refresh_blockers: Vec::new(),
    };
    for (missing, path) in [
        (!config_present, workspace.join(CONFIG)),
        (!workspace_marked, workspace.join(MARKER)),
        (existing.is_none(), report.binding.clone()),
        (existing.is_none(), report.state.join("witness")),
        (existing.is_none(), report.state.join("index/store.sqlite3")),
        (!archive_marked, path.join(MARKER)),
    ] {
        if missing {
            report.additions.push(path);
        }
    }

    survey(&archive, &mut report);
    if apply && !archive_marked {
        let named = directory(workspace, None).context("workspace disappeared during setup")?;
        ensure!(
            id(&named)? == parent && subdirectory(&named, root).and_then(|d| id(&d)) == Ok(child),
            "storage changed during setup; reconnect the original archive and try again"
        );
        let archive_token = if let Some(verified) = existing {
            base.as_ref().unwrap().sync_all()?;
            verified.bytes[56..].try_into().unwrap()
        } else {
            let token = token.unwrap();
            put_file(&dir, CONFIG, config_text.as_bytes(), config_present)?;
            put_file(&dir, MARKER, &token, workspace_marked)?;
            let base = private_tree(&data, parent, true)?.unwrap();
            publish_private(&data, &base, &key, parent, child, token)?
        };
        // The archive marker publishes enrollment only after private state is durable.
        put_file(&archive, MARKER, &archive_token, false)?;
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
