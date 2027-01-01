use super::*;
use rustix::{
    fs::{
        AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, mkdirat, openat, renameat_with, statat,
        unlinkat,
    },
    io::Errno,
};
use std::{io::Write, os::unix::fs::MetadataExt};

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
        directory(&parent, self.folder, false)
    }

    pub(super) fn require_vacant(&self) -> Result<()> {
        if self.target()?.is_some() || self.stage(false)?.is_some() {
            return Err(MailConflict);
        }
        Ok(())
    }

    pub(super) fn published(&self, expected: &Evidence<'_>) -> Result<bool> {
        let Some(dir) = self.target()? else {
            if let Some(stage) = self.stage(false)? {
                stage_entries(&stage, expected)?;
            }
            return Ok(false);
        };
        if self.stage(false)?.is_some() {
            return Err(MailConflict);
        }
        verify_folder(&dir, expected)?;
        Ok(true)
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
        let entries = stage_entries(&stage, expected)?;
        for (name, bytes) in files {
            write_file(&stage, name, entries.contains(name), bytes)?;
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
            let entries = stage_entries(&stage, expected)?;
            recheck()?;
            checkpoint("mail_cancel_verified");
            for name in entries {
                unlinkat(&stage, name, AtFlags::empty()).map_err(|_| MailIo)?;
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
    let dir = match storage::subdirectory(parent, name) {
        Ok(dir) => dir,
        Err(Errno::NOENT) if !create => return Ok(None),
        Err(Errno::NOENT) => {
            mkdirat(parent, name, Mode::from_raw_mode(0o700)).map_err(rename_error)?;
            sync(parent)?;
            storage::subdirectory(parent, name).map_err(rename_error)?
        }
        Err(error) => return Err(rename_error(error)),
    };
    if !storage::has_name(parent, name).map_err(|_| MailIo)? {
        return Err(MailConflict);
    }
    if parent.metadata().map_err(|_| MailIo)?.dev() != dir.metadata().map_err(|_| MailIo)?.dev() {
        return Err(MailRenameUnsupported);
    }
    Ok(Some(dir))
}

fn sync(file: &File) -> Result<()> {
    file.sync_all().map_err(|_| MailIo)
}

fn rename_error(error: Errno) -> IndexError {
    match error {
        Errno::EXIST | Errno::NOTEMPTY | Errno::NOENT | Errno::NOTDIR | Errno::LOOP => MailConflict,
        Errno::XDEV | Errno::NOSYS | Errno::NOTSUP | Errno::INVAL => MailRenameUnsupported,
        _ => MailIo,
    }
}

fn stage_entries<'a>(dir: &File, expected: &Evidence<'a>) -> Result<BTreeSet<&'a str>> {
    let mut names = BTreeSet::new();
    for entry in Dir::read_from(dir).map_err(|_| MailIo)? {
        let entry = entry.map_err(|_| MailIo)?;
        let name = entry.file_name().to_str().map_err(|_| MailConflict)?;
        if matches!(name, "." | "..") {
            continue;
        }
        let (&name, _) = expected.get_key_value(name).ok_or(MailConflict)?;
        let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map_err(|_| MailConflict)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(MailConflict);
        }
        names.insert(name);
    }
    Ok(names)
}

fn verify_folder(dir: &File, expected: &Evidence<'_>) -> Result<()> {
    if stage_entries(dir, expected)?.len() != expected.len() {
        return Err(MailConflict);
    }
    for (name, evidence) in expected {
        let file = storage::regular(dir, Path::new(name)).ok_or(MailConflict)?;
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
                rename_error(error)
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
        if std::env::var_os("MILTON_TEST_MAIL_WRITE_FAIL").is_some() {
            return Err(MailIo);
        }
        rest
    };
    file.write_all(bytes).map_err(|_| MailIo)?;
    sync(&file)?;
    checkpoint("mail_file_synced");
    Ok(())
}
