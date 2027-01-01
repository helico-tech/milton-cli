use super::*;
use rustix::{
    fs::{
        AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, mkdirat, openat, renameat_with, statat,
        unlinkat,
    },
    io::Errno,
};
use std::{io::Write, os::unix::fs::MetadataExt};
use unicode_normalization::UnicodeNormalization;

pub(super) fn checkpoint(_name: &str) {
    #[cfg(test)]
    super::super::tests::checkpoint(_name);
}

pub(super) struct Locations<'a> {
    archive: &'a File,
    stage: String,
    year: &'a str,
    folder: &'a str,
}

impl<'a> Locations<'a> {
    pub(super) fn new(v: &'a storage::Verified, record: &'a Record) -> Result<Self> {
        let (year, folder) = record
            .message
            .folder
            .strip_prefix("mail/")
            .and_then(|path| path.split_once('/'))
            .ok_or(Database)?;
        if !(year == "undated" || year.len() == 4 && year.bytes().all(|c| c.is_ascii_digit()))
            || !names::component(folder)
        {
            return Err(Database);
        }
        Ok(Self {
            archive: &v.archive,
            stage: format!(".milton-mail-{}-{}", record.message.sha256, record.token),
            year,
            folder,
        })
    }

    fn stage(&self, create: bool) -> Result<Option<File>> {
        let stage = directory(self.archive, &self.stage, create)?;
        if let Some(dir) = &stage {
            private(dir).map_err(|_| MailConflict)?;
        }
        Ok(stage)
    }

    fn parent(&self, create: bool) -> Result<Option<File>> {
        let Some(mail) = directory(self.archive, "mail", create)? else {
            return Ok(None);
        };
        directory(&mail, self.year, create)
    }

    fn target(&self) -> Result<Option<File>> {
        let Some(parent) = self.parent(false)? else {
            return Ok(None);
        };
        match directory(&parent, self.folder, false) {
            // No matching entry exists, and the filesystem refused this spelling.
            Err(MailNameCollision) => Ok(None),
            target => target,
        }
    }

    pub(super) fn require_vacant(&self) -> Result<()> {
        if self.target()?.is_some() || self.stage(false)?.is_some() {
            return Err(MailConflict);
        }
        Ok(())
    }

    pub(super) fn published(&self, expected: &Evidence<'_>) -> Result<bool> {
        let Some(dir) = self.target()? else {
            return Ok(false);
        };
        if self.stage(false)?.is_some() {
            return Err(MailConflict);
        }
        verify_folder(&dir, expected)?;
        Ok(true)
    }

    pub(super) fn pending_state(&self, expected: &Evidence<'_>) -> Result<MailState> {
        if self.published(expected)? {
            return Ok(MailState::Published);
        }
        if let Some(stage) = self.stage(false)? {
            folder_entries(&stage, expected)?;
        }
        Ok(MailState::Pending)
    }

    pub(super) fn sync_publication(&self) -> Result<()> {
        sync(&self.parent(false)?.ok_or(MailConflict)?)?;
        sync(self.archive)
    }

    pub(super) fn stage_and_publish(
        &self,
        files: &BTreeMap<&str, &[u8]>,
        expected: &Evidence<'_>,
        recheck: &dyn Fn() -> Result<()>,
        verify_reused: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        if self.target()?.is_some() {
            return Err(MailConflict);
        }
        recheck()?;
        let stage = self.stage(true)?.ok_or(MailConflict)?;
        checkpoint("mail_stage_created");
        let entries = folder_entries(&stage, expected)?;
        for (name, bytes) in files {
            let existing = entries.get(*name);
            write_file(
                &stage,
                existing.map_or(*name, String::as_str),
                existing.is_some(),
                bytes,
            )?;
        }
        checkpoint("mail_files_written");
        sync(&stage)?;
        checkpoint("mail_stage_synced");
        verify_folder(&stage, expected)?;
        checkpoint("mail_stage_verified");

        recheck()?;
        let parent = self.parent(true)?.ok_or(MailConflict)?;
        checkpoint("mail_parents_ready");
        verify_reused()?;
        if directory(&parent, self.folder, false)?.is_some() {
            return Err(MailConflict);
        }
        renameat_with(
            self.archive,
            &self.stage,
            &parent,
            self.folder,
            RenameFlags::NOREPLACE,
        )
        .map_err(rename_error)?;
        checkpoint("mail_renamed");
        sync(&parent)?;
        sync(self.archive)?;
        checkpoint("mail_archive_synced");
        recheck()?;
        if !self.published(expected)? {
            return Err(MailConflict);
        }
        checkpoint("mail_verified");
        Ok(())
    }

    pub(super) fn cancel(
        &self,
        expected: &Evidence<'_>,
        recheck: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        // An occupied target may be a changed publication. Never cancel it on byte mismatch.
        if self.published(expected)? {
            return Err(MailPublished);
        }
        if let Some(stage) = self.stage(false)? {
            let entries = folder_entries(&stage, expected)?;
            recheck()?;
            checkpoint("mail_cancel_verified");
            for (name, actual) in entries {
                let removed = match unlinkat(&stage, actual, AtFlags::empty()) {
                    // exFAT lists decomposed names but only removes the composed spelling.
                    Err(Errno::NOENT) => unlinkat(&stage, name, AtFlags::empty()),
                    removed => removed,
                };
                match removed {
                    // Removing a file can also remove its `._` companion.
                    Ok(()) | Err(Errno::NOENT) => (),
                    Err(_) => return Err(MailIo),
                }
                checkpoint("mail_cancel_unlinked");
            }
            sync(&stage)?;
            unlinkat(self.archive, &self.stage, AtFlags::REMOVEDIR).map_err(|_| MailIo)?;
            checkpoint("mail_cancel_stage_removed");
        }
        sync(self.archive)?;
        checkpoint("mail_cancel_synced");
        recheck()?;
        if self.stage(false)?.is_some() || self.target()?.is_some() {
            return Err(MailConflict);
        }
        Ok(())
    }
}

fn directory(parent: &File, name: &str, create: bool) -> Result<Option<File>> {
    let dir = if let Some(actual) = directory_name(parent, name)? {
        storage::subdirectory(parent, &actual).map_err(|_| MailConflict)?
    } else {
        match storage::subdirectory(parent, name) {
            Ok(_) => return Err(MailConflict), // An alias that is not canonically equivalent.
            Err(Errno::NOENT) if !create => return Ok(None),
            Err(Errno::NOENT) => {
                mkdirat(parent, name, Mode::from_raw_mode(0o700)).map_err(name_error)?;
                sync(parent)?;
                let actual = directory_name(parent, name)?.ok_or(MailConflict)?;
                storage::subdirectory(parent, &actual).map_err(name_error)?
            }
            Err(error) => return Err(name_error(error)),
        }
    };
    if parent.metadata().map_err(|_| MailIo)?.dev() != dir.metadata().map_err(|_| MailIo)?.dev() {
        return Err(MailRenameUnsupported);
    }
    Ok(Some(dir))
}

fn sync(file: &File) -> Result<()> {
    file.sync_all().map_err(|_| MailIo)
}

fn directory_name(parent: &File, expected: &str) -> Result<Option<String>> {
    let mut matched = None;
    for entry in Dir::read_from(parent).map_err(|_| MailIo)? {
        let entry = entry.map_err(|_| MailIo)?;
        if let Ok(actual) = entry.file_name().to_str()
            && actual.nfc().eq(expected.chars())
            && matched.replace(actual.to_owned()).is_some()
        {
            return Err(MailConflict);
        }
    }
    Ok(matched)
}

fn name_error(error: Errno) -> IndexError {
    if error == Errno::INVAL {
        MailNameCollision
    } else {
        rename_error(error)
    }
}

fn rename_error(error: Errno) -> IndexError {
    match error {
        Errno::EXIST | Errno::NOTEMPTY | Errno::NOENT | Errno::NOTDIR | Errno::LOOP => MailConflict,
        Errno::XDEV | Errno::NOSYS | Errno::NOTSUP | Errno::INVAL => MailRenameUnsupported,
        Errno::ILSEQ | Errno::NAMETOOLONG => MailNameCollision,
        _ => MailIo,
    }
}

/// Map recorded names to the names on disk, allowing `._` companions of expected files.
fn folder_entries(dir: &File, expected: &Evidence<'_>) -> Result<BTreeMap<String, String>> {
    let mut names = BTreeMap::new();
    for entry in Dir::read_from(dir).map_err(|_| MailIo)? {
        let entry = entry.map_err(|_| MailIo)?;
        let actual = entry.file_name().to_str().map_err(|_| MailConflict)?;
        if matches!(actual, "." | "..") {
            continue;
        }
        let name: String = actual.nfc().collect();
        if !(expected.contains_key(name.as_str())
            || name
                .strip_prefix("._")
                .is_some_and(|base| expected.contains_key(base)))
        {
            return Err(MailConflict);
        }
        let stat = statat(dir, actual, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| MailConflict)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || stat.st_nlink != 1
            || names.insert(name, actual.to_owned()).is_some()
        {
            return Err(MailConflict);
        }
    }
    Ok(names)
}

fn verify_folder(dir: &File, expected: &Evidence<'_>) -> Result<()> {
    let entries = folder_entries(dir, expected)?;
    for (name, evidence) in expected {
        let actual = entries.get(*name).ok_or(MailConflict)?;
        let file = storage::regular(dir, Path::new(actual)).ok_or(MailConflict)?;
        verify_bytes(&file, *evidence)?;
    }
    Ok(())
}

pub(super) fn verify_bytes(file: &File, (size, sha256): (usize, &str)) -> Result<()> {
    let stat = fstat(file).map_err(|_| MailIo)?;
    if usize::try_from(stat.st_size).ok() != Some(size)
        || baseline::hash_file(file, &stat).as_deref() != Some(sha256)
    {
        return Err(MailConflict);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn invalid_mail_names_are_not_reported_as_storage_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = File::open(tmp.path()).unwrap();
    let too_long = "a".repeat(1024);
    for error in [
        write_file(&dir, &too_long, false, b"synthetic bytes").unwrap_err(),
        directory(&dir, &too_long, true).unwrap_err(),
    ] {
        assert_eq!(error.code(), "mail_name_collision");
        assert!(error.to_string().contains("milton mail cancel"));
    }
    assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
}

#[cfg(test)]
#[test]
fn invalid_destination_name_does_not_prevent_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = File::open(tmp.path()).unwrap();
    let locations = Locations {
        archive: &dir,
        stage: ".milton-mail-test".into(),
        year: "undated",
        folder: &"a".repeat(1024),
    };
    let raw = b"Subject: Synthetic\n\nMessage bytes\n";
    let digest = MailBytes::of(raw);
    let files = BTreeMap::from([("message.eml", raw.as_slice())]);
    let expected = Evidence::from([("message.eml", (digest.size, digest.sha256.as_str()))]);
    let recheck = || Ok(());
    assert_eq!(
        locations
            .stage_and_publish(&files, &expected, &recheck, &recheck)
            .unwrap_err()
            .code(),
        "mail_name_collision"
    );
    assert_eq!(
        locations.pending_state(&expected).unwrap(),
        MailState::Pending
    );
    locations.cancel(&expected, &recheck).unwrap();
    assert!(!tmp.path().join(locations.stage).exists());
}

fn write_file(dir: &File, name: &str, exists: bool, bytes: &[u8]) -> Result<()> {
    let mut flags = OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    if !exists {
        flags |= OFlags::CREATE | OFlags::EXCL;
    }
    let mut file = File::from(
        openat(dir, name, flags, Mode::from_raw_mode(0o600)).map_err(|error| {
            if !exists && error == Errno::EXIST {
                MailNameCollision
            } else {
                name_error(error)
            }
        })?,
    );
    let meta = file.metadata().map_err(|_| MailIo)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(MailConflict);
    }
    if exists {
        file.set_len(0).map_err(|_| MailIo)?;
    }
    #[cfg(test)]
    let bytes = {
        let (half, rest) = bytes.split_at(bytes.len() / 2);
        file.write_all(half).map_err(|_| MailIo)?;
        checkpoint(if name == "message.eml" {
            "mail_half_message"
        } else {
            "mail_half_attachment"
        });
        if let Some(kind) = std::env::var_os("MILTON_TEST_MAIL_WRITE_FAIL") {
            return Err(if kind == "name" {
                MailNameCollision
            } else {
                MailIo
            });
        }
        rest
    };
    file.write_all(bytes).map_err(|_| MailIo)?;
    sync(&file)?;
    checkpoint("mail_file_synced");
    Ok(())
}
