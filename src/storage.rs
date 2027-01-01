use rustix::fs::{AtFlags, FileType, Mode, OFlags, fstat, open, openat, statat};
use std::{
    fs::File,
    io::Read,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

#[derive(Debug, PartialEq, Eq)]
pub enum VerificationError {
    Binding,
    Workspace,
    Configuration,
    Archive,
}

impl VerificationError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Binding => "invalid_binding",
            Self::Workspace => "unverified_workspace",
            Self::Configuration => "invalid_configuration",
            Self::Archive => "unverified_archive",
        }
    }
}
impl std::fmt::Display for VerificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "storage verification failed: {}", self.code())
    }
}
impl std::error::Error for VerificationError {}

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
    let path = std::path::absolute(path).ok()?;
    let mut dir = File::from(open("/", DIRECTORY, Mode::empty()).ok()?);
    for component in path.components() {
        match component {
            std::path::Component::RootDir => (),
            std::path::Component::Normal(name) => {
                dir = File::from(openat(&dir, name, DIRECTORY, Mode::empty()).ok()?)
            }
            _ => return None,
        }
        if let Some(excluded) = exclude {
            let a = excluded.metadata().ok()?;
            let b = dir.metadata().ok()?;
            if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
                return None;
            }
        }
    }
    Some(dir)
}

pub(crate) fn regular(dir: &File, name: &Path) -> Option<File> {
    let file = regular_entry(dir, name)?;
    (file.metadata().ok()?.nlink() == 1).then_some(file)
}

fn regular_entry(dir: &File, name: &Path) -> Option<File> {
    let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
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

fn matches_root(dir: &File, evidence: &[u8]) -> Option<()> {
    let stat = dir.metadata().ok()?;
    if stat.dev() == 0
        || stat.ino() == 0
        || evidence[..8] != stat.dev().to_le_bytes()
        || evidence[8..16] != stat.ino().to_le_bytes()
    {
        return None;
    }
    // A case-folded lookup alone could accept a differently named document.
    if !has_name(dir, ".milton-id").ok()?
        || !matches!(
            statat(dir, ".milton-id.md", AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NOENT)
        )
    {
        return None;
    }
    let token = fixed::<16>(regular(dir, Path::new(".milton-id"))?)?;
    (evidence[16..] == token).then_some(())
}

/// Check both roots against a caller-trusted external binding. Does not enroll or authorize writes.
pub fn verify_storage(workspace: &Path, binding: &Path) -> Result<(), VerificationError> {
    verified(workspace, binding).map(|_| ())
}

fn descend(parent: &File, relative: &str) -> Option<File> {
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
}

impl Verified {
    pub fn open_file(&self, path: &str) -> Option<File> {
        let relative = path.strip_prefix(&self.root)?.strip_prefix('/')?;
        let file = self.open_regular(relative)?;
        (file.metadata().ok()?.nlink() == 1).then_some(file)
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
        const LIMIT: u64 = 1024 * 1024;
        let file = self.open_file(path)?;
        let mut body = String::new();
        file.take(LIMIT + 1).read_to_string(&mut body).ok()?;
        (body.len() as u64 <= LIMIT && !body.contains('\0')).then_some(body)
    }
}

pub(crate) fn external(workspace: &File, path: &Path) -> Option<File> {
    explicit_file(path, Some(workspace))
}

pub(crate) fn explicit_file(path: &Path, exclude: Option<&File>) -> Option<File> {
    // Path::file_name strips trailing slashes and `/.`, which require a directory.
    let name = path.file_name()?;
    if !path.as_os_str().as_bytes().ends_with(name.as_bytes()) {
        return None;
    }
    let absolute = std::path::absolute(path).ok()?;
    let parent = directory(absolute.parent()?, exclude)?;
    regular(&parent, Path::new(name))
}

pub(crate) fn verified(workspace: &Path, binding: &Path) -> Result<Verified, VerificationError> {
    use VerificationError::*;
    let dir = directory(workspace, None).ok_or(Workspace)?;
    let bytes = fixed::<72>(external(&dir, binding).ok_or(Binding)?).ok_or(Binding)?;
    let (header, records) = bytes.split_at(8);
    let (workspace_id, archive_id) = records.split_at(32);
    if header != b"MILTON\0\x01"
        || workspace_id[16..] == archive_id[16..]
        || workspace_id[..16] == archive_id[..16]
    {
        return Err(Binding);
    }
    matches_root(&dir, workspace_id).ok_or(Workspace)?;
    const CONFIG_LIMIT: usize = 1024 * 1024;
    let mut text = String::new();
    regular(&dir, Path::new("milton.toml"))
        .ok_or(Configuration)?
        .take(CONFIG_LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|_| Configuration)?;
    if text.len() > CONFIG_LIMIT {
        return Err(Configuration);
    }
    let root = crate::inventory::archive_root(&text).map_err(|_| Configuration)?;
    let archive = descend(&dir, &root).ok_or(Archive)?;
    matches_root(&archive, archive_id).ok_or(Archive)?;
    Ok(Verified {
        workspace: dir,
        archive,
        root,
        bytes,
    })
}
