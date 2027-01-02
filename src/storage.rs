mod setup;
pub use setup::{StorageSetup, setup_storage, storage_defaults};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, fstat, open, openat, statat};
use std::{
    fs::File,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq, Eq)]
pub enum VerificationError {
    Binding,
    Workspace,
    Configuration,
    Archive,
    PrivateStorage,
}

impl VerificationError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Binding => "invalid_binding",
            Self::Workspace => "unverified_workspace",
            Self::Configuration => "invalid_configuration",
            Self::Archive => "unverified_archive",
            Self::PrivateStorage => "missing_private_storage",
        }
    }
}
impl std::fmt::Display for VerificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "storage verification failed: {}", self.code())?;
        match self {
            Self::Workspace => f.write_str(". Use the original workspace at its current path; connect the drive if it is missing. Copies and restored backups are not supported."),
            Self::Archive => f.write_str(". Connect the original archive and check its configured path. Copies and restored backups are not supported."),
            Self::PrivateStorage => f.write_str(". The workspace's private binding or state is missing or unsafe. Restore the original private files or specify their trusted location; do not create a replacement."),
            _ => Ok(()),
        }
    }
}
impl std::error::Error for VerificationError {}

pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(2);

pub(crate) fn wait_for_lock<T, E>(
    wait: Duration,
    mut attempt: impl FnMut() -> Result<T, E>,
    busy: impl Fn(&E) -> bool,
) -> Result<T, E> {
    let deadline = Instant::now() + wait;
    loop {
        match attempt() {
            Err(error) if busy(&error) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

pub(crate) struct DirectoryLock {
    pub dir: File,
}

impl DirectoryLock {
    pub fn acquire(dir: File, writer: bool) -> Result<Self, std::fs::TryLockError> {
        if writer {
            dir.try_lock()?;
        } else {
            dir.try_lock_shared()?;
        }
        #[cfg(test)]
        crate::index::tests::retain_lock(&dir);
        Ok(Self { dir })
    }
}

impl Drop for DirectoryLock {
    fn drop(&mut self) {
        // Close alone can leave the lock held by a concurrently spawned child until exec.
        let _ = self.dir.unlock();
    }
}

const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);
const DIRECTORY: OFlags = READ.union(OFlags::DIRECTORY);

// NOFOLLOW applies only to the last component. Compare opened ancestors, not path
// spellings: a case-insensitive filesystem can alias the workspace name.
pub(crate) fn directory(path: &Path, exclude: Option<&File>) -> Option<File> {
    open_directory(path, exclude).ok()
}

fn open_directory(path: &Path, exclude: Option<&File>) -> rustix::io::Result<File> {
    use rustix::io::Errno;
    let path = std::path::absolute(path).map_err(|_| Errno::INVAL)?;
    let mut dir = File::from(open("/", DIRECTORY, Mode::empty())?);
    for component in path.components() {
        match component {
            std::path::Component::RootDir => (),
            std::path::Component::Normal(name) => {
                dir = File::from(openat(&dir, name, DIRECTORY, Mode::empty())?)
            }
            _ => return Err(Errno::INVAL),
        }
        if let Some(excluded) = exclude {
            let a = fstat(excluded)?;
            let b = fstat(&dir)?;
            if (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino) {
                return Err(Errno::INVAL);
            }
        }
    }
    Ok(dir)
}

pub(crate) fn regular(dir: &File, name: &Path) -> Option<File> {
    let file = regular_entry(dir, name)?;
    (file.metadata().ok()?.nlink() == 1).then_some(file)
}

fn regular_entry(dir: &File, name: &Path) -> Option<File> {
    let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
    open_regular_entry(dir, name, stat)
}

fn open_regular_entry(dir: &File, name: &Path, stat: rustix::fs::Stat) -> Option<File> {
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return None;
    }
    let file = File::from(openat(dir, name, READ, Mode::empty()).ok()?);
    let held = fstat(&file).ok()?;
    (FileType::from_raw_mode(held.st_mode) == FileType::RegularFile
        && (held.st_dev, held.st_ino) == (stat.st_dev, stat.st_ino))
        .then_some(file)
}

fn fixed<const N: usize>(mut file: File) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes).ok()?;
    (file.read(&mut [0]).ok()? == 0).then_some(bytes)
}

pub(crate) fn has_name(dir: &File, name: &str) -> rustix::io::Result<bool> {
    for entry in rustix::fs::Dir::read_from(dir)? {
        if entry?.file_name().to_bytes() == name.as_bytes() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn subdirectory(dir: &File, name: &str) -> rustix::io::Result<File> {
    openat(dir, name, DIRECTORY, Mode::empty()).map(File::from)
}

fn matches_root(dir: &File, evidence: &[u8], allow_absent_marker: bool) -> Option<()> {
    let stat = dir.metadata().ok()?;
    // The device number in the binding is historical, not a remount check.
    if stat.ino() == 0 || evidence[8..16] != stat.ino().to_le_bytes() {
        return None;
    }
    if allow_absent_marker
        && [".milton-id", ".milton-id.md"].iter().all(|name| {
            matches!(
                statat(dir, *name, AtFlags::SYMLINK_NOFOLLOW),
                Err(rustix::io::Errno::NOENT)
            )
        })
    {
        return Some(());
    }
    let token = root_token(dir)?;
    (evidence[16..] == token).then_some(())
}

fn root_token(dir: &File) -> Option<[u8; 16]> {
    // A case-folded lookup alone could accept a differently named document.
    if !has_name(dir, ".milton-id").ok()?
        || !matches!(
            statat(dir, ".milton-id.md", AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        )
    {
        return None;
    }
    fixed::<16>(regular(dir, Path::new(".milton-id"))?)
}

/// Check both roots against a caller-trusted external binding. Does not enroll or authorize writes.
pub fn verify_storage(workspace: &Path, binding: &Path) -> Result<(), VerificationError> {
    verified(workspace, binding).map(|_| ())
}

pub(crate) fn descend(parent: &File, relative: &str) -> Option<File> {
    let mut dir = parent.try_clone().ok()?;
    for part in relative.split('/') {
        if matches!(part, "" | "." | "..") {
            return None;
        }
        dir = subdirectory(&dir, part).ok()?;
    }
    Some(dir)
}

pub(crate) struct Verified {
    pub workspace: File,
    pub archive: File,
    pub root: String,
    pub bytes: [u8; 72],
    pub devices: (u64, u64),
    pub config: String,
}

impl Verified {
    pub fn same_session(&self, other: &Self) -> bool {
        self.bytes == other.bytes && self.root == other.root && self.devices == other.devices
    }

    pub fn open_file(&self, path: &str) -> Option<File> {
        let relative = path.strip_prefix(&self.root)?.strip_prefix('/')?;
        let file = self.open_regular(relative)?;
        (file.metadata().ok()?.nlink() == 1).then_some(file)
    }

    pub fn stat_file(&self, path: &str) -> Option<rustix::fs::Stat> {
        let relative = path.strip_prefix(&self.root)?.strip_prefix('/')?;
        let stat = match relative.rsplit_once('/') {
            Some((parent, name)) => statat(
                descend(&self.archive, parent)?,
                name,
                AtFlags::SYMLINK_NOFOLLOW,
            ),
            None => statat(&self.archive, relative, AtFlags::SYMLINK_NOFOLLOW),
        }
        .ok()?;
        (FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile).then_some(stat)
    }

    pub fn open_regular(&self, relative: &str) -> Option<File> {
        match relative.rsplit_once('/') {
            Some((parent, name)) => {
                regular_entry(&descend(&self.archive, parent)?, Path::new(name))
            }
            None => regular_entry(&self.archive, Path::new(relative)),
        }
    }

    pub fn read_sidecar(&self, path: &str) -> Option<String> {
        let file = self.open_file(path)?;
        let mut body = String::new();
        file.take(NOTE_LIMIT + 1).read_to_string(&mut body).ok()?;
        (body.len() as u64 <= NOTE_LIMIT && !body.contains('\0')).then_some(body)
    }
}

pub(crate) const NOTE_LIMIT: u64 = 1024 * 1024;

fn config(dir: &File) -> Option<String> {
    const LIMIT: usize = 1024 * 1024;
    let mut text = String::new();
    regular(dir, Path::new("milton.toml"))?
        .take(LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= LIMIT).then_some(text)
}

pub(crate) fn external(workspace: &File, path: &Path) -> Option<File> {
    explicit_file(path, Some(workspace))
}

pub(crate) fn explicit_file(path: &Path, exclude: Option<&File>) -> Option<File> {
    explicit_file_if_present(path, exclude).ok().flatten()
}

/// Absence is distinct from a link, an excluded ancestor or a failed read.
pub(crate) fn explicit_file_if_present(
    path: &Path,
    exclude: Option<&File>,
) -> rustix::io::Result<Option<File>> {
    use rustix::io::Errno;
    // Path::file_name strips trailing slashes and `/.`, which require a directory.
    let name = path.file_name().ok_or(Errno::INVAL)?;
    if !path.as_os_str().as_bytes().ends_with(name.as_bytes())
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(Errno::INVAL);
    }
    let absolute = std::path::absolute(path).map_err(|_| Errno::INVAL)?;
    let parent = match open_directory(absolute.parent().ok_or(Errno::INVAL)?, exclude) {
        Err(Errno::NOENT) => return Ok(None),
        result => result?,
    };
    let stat = match statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(None),
        result => result?,
    };
    let file = open_regular_entry(&parent, Path::new(name), stat).ok_or(Errno::INVAL)?;
    if file.metadata().map_err(|_| Errno::IO)?.nlink() != 1 {
        return Err(Errno::INVAL);
    }
    Ok(Some(file))
}

pub(crate) fn verified(workspace: &Path, binding: &Path) -> Result<Verified, VerificationError> {
    verified_with(workspace, binding, false)
}

// Only explicit setup can restore an absent archive marker from trusted private state.
fn verified_with(
    workspace: &Path,
    binding: &Path,
    allow_absent_marker: bool,
) -> Result<Verified, VerificationError> {
    use VerificationError::*;
    let dir = directory(workspace, None).ok_or(Workspace)?;
    let bytes = fixed::<72>(external(&dir, binding).ok_or(Binding)?).ok_or(Binding)?;
    let (header, records) = bytes.split_at(8);
    let (workspace_id, archive_id) = records.split_at(32);
    if header != b"MILTON\0\x01" || workspace_id[16..] == archive_id[16..] {
        return Err(Binding);
    }
    matches_root(&dir, workspace_id, false).ok_or(Workspace)?;
    let text = config(&dir).ok_or(Configuration)?;
    let root = crate::inventory::archive_root(&text).map_err(|_| Configuration)?;
    let archive = descend(&dir, &root).ok_or(Archive)?;
    matches_root(&archive, archive_id, allow_absent_marker).ok_or(Archive)?;
    let (parent, child) = (
        dir.metadata().map_err(|_| Workspace)?,
        archive.metadata().map_err(|_| Archive)?,
    );
    if (parent.dev(), parent.ino()) == (child.dev(), child.ino()) {
        return Err(Archive);
    }
    Ok(Verified {
        workspace: dir,
        archive,
        root,
        bytes,
        devices: (parent.dev(), child.dev()),
        config: text,
    })
}
