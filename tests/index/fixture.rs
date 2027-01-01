use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, DirBuilder},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    process::{Child, Command, Output},
    sync::mpsc,
    thread,
    time::Duration,
};

pub const TIMEOUT: Duration = Duration::from_secs(5);

// Keep ownership through every assertion and timeout, including nested contenders.
struct KillOnDrop(Option<Child>);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

pub fn watched(command: &mut Command, interact: impl FnOnce(&mut Child)) -> Output {
    watched_for(TIMEOUT, command, interact)
}

pub fn watched_for(
    limit: Duration,
    command: &mut Command,
    interact: impl FnOnce(&mut Child),
) -> Output {
    use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
    let mut guard = KillOnDrop(Some(command.spawn().unwrap()));
    let child = guard.0.as_mut().unwrap();
    interact(child);
    // Observe exit without reaping: only the guard can release this PID.
    let pid = Pid::from_child(child);
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let exit = waitid(
            WaitId::Pid(pid),
            WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
        );
        let _ = send.send(exit.map(|s| s.is_some()));
    });
    assert!(
        receive
            .recv_timeout(limit)
            .unwrap_or_else(|e| panic!("child {command:?} did not exit: {e}"))
            .unwrap()
    );
    guard.0.take().unwrap().wait_with_output().unwrap()
}

pub struct Fixture {
    _tmp: tempfile::TempDir,
    pub workspace: PathBuf,
    pub binding: PathBuf,
    pub state: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Snapshot {
    Directory(BTreeMap<OsString, Snapshot>),
    File(Vec<u8>),
    Symlink(PathBuf),
    Fifo,
}

// Snapshot the entire fixture, including the physical targets of test links.
// Never follow the links: one of them points back to the fixture root.
pub fn snapshot(path: &Path) -> Snapshot {
    let kind = path.symlink_metadata().unwrap().file_type();
    if kind.is_symlink() {
        return Snapshot::Symlink(fs::read_link(path).unwrap());
    }
    if kind.is_file() {
        return Snapshot::File(fs::read(path).unwrap());
    }
    if kind.is_fifo() {
        return Snapshot::Fifo;
    }
    assert!(kind.is_dir());
    Snapshot::Directory(
        fs::read_dir(path)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), snapshot(&entry.path()))
            })
            .collect(),
    )
}

impl Fixture {
    pub fn snapshot(&self) -> Snapshot {
        snapshot(self.binding.parent().unwrap())
    }

    pub fn set_archive_token(&self, token: &[u8; 16]) {
        fs::write(self.workspace.join("archive/.milton-id"), token).unwrap();
        let mut bytes = fs::read(&self.binding).unwrap();
        bytes[56..].copy_from_slice(token);
        fs::write(&self.binding, bytes).unwrap();
    }
}

pub fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().canonicalize().unwrap();
    let workspace = parent.join("work");
    let archive = workspace.join("archive");
    let binding = parent.join("binding");
    let state = parent.join("private");
    DirBuilder::new().mode(0o700).create(&state).unwrap();
    fs::create_dir_all(&archive).unwrap();
    fs::write(
        workspace.join("milton.toml"),
        "format_version = 1\n[archive]\nroot = 'archive'\n",
    )
    .unwrap();
    fs::write(archive.join("nota.pdf"), b"original").unwrap();
    fs::write(archive.join("nota.pdf.md"), b"notes").unwrap();
    let mut bytes = b"MILTON\0\x01".to_vec();
    for (root, token) in [
        (&workspace, b"workspace-secret"),
        (&archive, b"archive-secret!!"),
    ] {
        fs::write(root.join(".milton-id"), token).unwrap();
        let meta = root.metadata().unwrap();
        bytes.extend(meta.dev().to_le_bytes());
        bytes.extend(meta.ino().to_le_bytes());
        bytes.extend(token);
    }
    fs::write(&binding, bytes).unwrap();
    Fixture {
        _tmp: tmp,
        workspace,
        binding,
        state,
    }
}
