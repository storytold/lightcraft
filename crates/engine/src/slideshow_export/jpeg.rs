//! Stage a sequence in a folder owned by this export. Save the actual directory entries
//! (including their access controls), and never replace a file to put another one back.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use lightcraft_catalog::safe_file;

use super::{CANCELLED, OriginalGuard, PartFile};
use crate::trash::FileMark;

#[cfg(all(test, not(windows)))]
thread_local! {
    static FAIL_UNLINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LINKS_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DENY_LINK: std::cell::RefCell<Option<FileMark>> = const { std::cell::RefCell::new(None) };
}

// Either pathname can refer to an unrelated folder by the time the syscall runs.
#[cfg(unix)]
fn leaf(path: &Path) -> &Path {
    Path::new(path.file_name().unwrap_or_default())
}

impl Staging {
    // OriginalGuard checks names, but Unix moves use the open directories.
    // Revalidate their binding after the path checks, before crossing directories.
    #[cfg(unix)]
    fn check_move(&self, path: &Path, slot: &Path) -> io::Result<()> {
        if path.parent() == slot.parent() {
            return Ok(());
        }
        if slot.parent().is_some_and(|dir| path.parent() == dir.parent() && self.matches(dir)) {
            return Ok(());
        }
        Err(io::Error::other(self.recovery_message()))
    }

    #[cfg(unix)]
    fn endpoint<'a>(&'a self, path: &'a Path, slot: &Path) -> (std::os::fd::BorrowedFd<'a>, &'a Path) {
        use std::os::fd::AsFd;
        let dir = if path.parent() == slot.parent() { &self.private } else { &self.output };
        (dir.as_fd(), leaf(path))
    }

    fn create(&self, slot: &Path) -> io::Result<fs::File> {
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, openat};
            let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
            Ok(openat(&self.private, leaf(slot), flags, Mode::from_raw_mode(0o666))?.into())
        }
        #[cfg(not(unix))]
        fs::File::create_new(slot)
    }

    fn unlink(&self, slot: &Path) -> io::Result<()> {
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, unlinkat};
            Ok(unlinkat(&self.private, leaf(slot), AtFlags::empty())?)
        }
        #[cfg(not(unix))]
        fs::remove_file(slot)
    }

    // A failed write may have raced a rename of the staging folder. Check the
    // entry in the open directory, just as unlink does, without following links.
    fn owns_part(&self, path: &Path, file: &fs::File) -> bool {
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, fstat, statat};
            let Ok(entry) = statat(&self.private, leaf(path), AtFlags::SYMLINK_NOFOLLOW) else { return false };
            fstat(file).is_ok_and(|f| f.st_ino != 0 && (f.st_dev, f.st_ino) == (entry.st_dev, entry.st_ino))
        }
        #[cfg(not(unix))]
        {
            path.parent().is_some_and(|p| self.matches(p)) && safe_file::names_handle(path, file)
        }
    }
}

/// Only capability errors allow a fallback. Permission and I/O errors stop the export.
#[cfg(not(windows))]
fn native_move(staging: &Staging, a: &Path, b: &Path) -> io::Result<bool> {
    #[cfg(test)]
    if LINKS_ONLY.get() {
        return Ok(false);
    }
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::fs::{RenameFlags, renameat_with};
        use rustix::io::Errno;
        let (dir, name) = staging.endpoint(b, a);
        match renameat_with(&staging.private, leaf(a), dir, name, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(true),
            Err(e) if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&e) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    {
        let _ = (staging, a, b);
        Ok(false)
    }
}

#[cfg(not(windows))]
fn link_entry(staging: &Staging, slot: &Path, from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    if DENY_LINK.with_borrow(|mark| mark.as_ref().is_some_and(|m| m.verifies(from))) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Link a symlink itself, including when its relative destination is missing in staging.
    #[cfg(unix)]
    let result = {
        use rustix::fs::{AtFlags, linkat};
        let (src, a) = staging.endpoint(from, slot);
        let (dst, b) = staging.endpoint(to, slot);
        linkat(src, a, dst, b, AtFlags::empty()).map_err(io::Error::from)
    };
    #[cfg(not(unix))]
    let result = {
        let _ = (staging, slot);
        fs::hard_link(from, to)
    };
    result.map_err(|error| {
        if matches!(error.kind(), io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied) {
            io::Error::new(
                error.kind(),
                format!("This folder must allow exclusive renames or hard links for JPEG export. Choose another drive ({error})"),
            )
        } else {
            error
        }
    })
}

/// Only a private source may be unlinked after linking. Never clean up the
/// destination by name on an error: another writer may already have replaced it.
#[cfg(not(windows))]
fn from_staging(staging: &Staging, from: &Path, to: &Path, linked: impl FnOnce()) -> io::Result<()> {
    #[cfg(unix)]
    staging.check_move(to, from)?;
    #[cfg(all(test, unix))]
    tests::replace_at_move(from);
    if native_move(staging, from, to)? {
        return Ok(());
    }
    link_entry(staging, from, from, to)?;
    linked();
    #[cfg(test)]
    if from.parent() != to.parent() && FAIL_UNLINK.replace(false) {
        return Err(io::Error::other("private unlink failed"));
    }
    staging.unlink(from)
}

/// On Unix, neither an exchange nor a rename into an empty slot prevents a
/// directory arriving after the final check from moving with its contents.
/// A directory cannot replace a regular file. Only replace our own reservation.
#[cfg(not(windows))]
fn into_staging(staging: &Staging, path: &Path, slot: &Path, expected: &FileMark) -> io::Result<FileMark> {
    #[cfg(unix)]
    staging.check_move(path, slot)?;
    let reservation = staging.create(slot)?;
    let reserved = || safe_file::names_handle(slot, &reservation);
    if !reserved() {
        return Err(io::Error::other(format!("{} changed during export", slot.display())));
    }
    #[cfg(unix)]
    let result = {
        let (src, name) = staging.endpoint(path, slot);
        rustix::fs::renameat(src, name, &staging.private, leaf(slot)).map_err(io::Error::from)
    };
    #[cfg(not(unix))]
    let result = fs::rename(path, slot);
    result.inspect_err(|_| {
        if reserved() {
            let _ = staging.unlink(slot);
        }
    })?;
    Ok(expected.clone())
}

#[cfg(windows)]
fn into_staging(_staging: &Staging, path: &Path, slot: &Path, expected: &FileMark) -> io::Result<FileMark> {
    expected.rename_verified(path, slot)
}

fn is_slide_entry(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() || m.is_symlink())
}

/// Report whether a hard link was needed instead of an exclusive rename.
#[cfg(not(windows))]
fn move_entry(staging: &Staging, from: &Path, to: &Path) -> Result<bool, String> {
    let mut linked = false;
    from_staging(staging, from, to, || linked = true).map_err(|e| format!("{} to {}: {e}", from.display(), to.display()))?;
    Ok(linked)
}

/// We may be allowed to link our own JPEG but not another user's file.
/// Probe the actual entry before taking it away from its public name.
#[cfg(unix)]
fn check_restore_link(staging: &Staging, target: &Path, slot: &Path, old: &FileMark) -> Result<(), String> {
    if !old.verifies(target) {
        return Err(format!("{} changed during export", target.display()));
    }
    staging.check_move(target, slot).map_err(|e| e.to_string())?;
    link_entry(staging, slot, target, slot).map_err(|e| format!("{} to {}: {e}", target.display(), slot.display()))?;
    if !old.verifies(slot) {
        return Err(format!("{} or {} changed during export", target.display(), slot.display()));
    }
    staging.unlink(slot).map_err(|e| format!("{}: {e}", slot.display()))
}

fn identify(path: &Path) -> Result<FileMark, String> {
    FileMark::of(path).filter(|m| m.verifies(path)).ok_or_else(|| format!("cannot identify {}", path.display()))
}

enum Take<'a> {
    Backup(&'a mut OriginalGuard),
    Rollback(&'a mut OriginalGuard),
    Private,
}

/// Leave known replacements in place. Check again after moving in case a writer
/// got there in between, and give their entry back without replacing anything.
fn take(staging: &Staging, path: &Path, slot: &Path, expected: &FileMark, purpose: Take<'_>) -> io::Result<FileMark> {
    take_with(staging, path, slot, expected, purpose, |a, b, mark| into_staging(staging, a, b, mark))
}

fn take_with(
    staging: &Staging,
    path: &Path,
    slot: &Path,
    expected: &FileMark,
    purpose: Take<'_>,
    move_file: impl FnOnce(&Path, &Path, &FileMark) -> io::Result<FileMark>,
) -> io::Result<FileMark> {
    if !expected.verifies(path) {
        fs::symlink_metadata(path)?; // Preserve NotFound so undo can restore a missing slide.
        return Err(io::Error::other("file changed during export"));
    }
    let moved = move_file(path, slot, expected)?;
    let verified = moved.verifies(slot) && is_slide_entry(slot);
    // A library link may have claimed the public name during the move. Keep the
    // file for recovery rather than discarding it or putting a replacement back.
    // A verified backup stays in staging until publish or restore checks the name.
    match purpose {
        Take::Backup(_) if verified => {}
        Take::Private => {}
        Take::Rollback(guard) | Take::Backup(guard) => {
            let folder = slot.parent().ok_or_else(|| io::Error::other("missing slideshow folder"))?;
            guard.recheck_slideshow_target(path, folder).map_err(|e| {
                if staging.matches(folder) {
                    io::Error::other(format!("{e}. Check the saved file: {}", slot.display()))
                } else {
                    let name = slot.file_name().unwrap_or_default().to_string_lossy();
                    io::Error::other(format!("{e}. {} Check the saved file: {name}", staging.recovery_message()))
                }
            })?;
        }
    }
    if verified {
        return Ok(moved);
    }
    // A Windows move selected the verified entry. A mismatch now means the
    // private name changed or its new ID is unavailable. Do not move it again.
    #[cfg(not(windows))]
    move_entry(staging, slot, path).map_err(io::Error::other)?;
    Err(io::Error::other(format!("{} or {} changed during export", path.display(), slot.display())))
}

struct Slide {
    number: usize,
    // A hard link publishes the JPEG even if its private name still needs cleanup.
    linked: bool,
    part: PartFile,
    output: FileMark,
    previous: Option<FileMark>,
    // While rollback is possible, an open handle distinguishes an in-place
    // edit from a replacement, even if the filesystem reuses inode numbers.
    #[cfg(unix)]
    displaced: Option<fs::File>,
}

impl Slide {
    fn folder(&self) -> Result<&Path, String> {
        self.part.part.parent().ok_or_else(|| "missing slideshow folder".into())
    }

    fn backup(&self) -> PathBuf {
        self.part.part.with_file_name(format!("{:03}.prev", self.number))
    }

    fn check_output(&self) -> Result<(), String> {
        if self.output.verifies(&self.part.part) { Ok(()) } else { Err(format!("{} changed during export", self.part.part.display())) }
    }

    fn publish(&mut self, staging: &Staging, guard: &mut OriginalGuard, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
        let target = &self.part.target;
        match fs::symlink_metadata(target) {
            Ok(m) if m.is_file() || m.is_symlink() => {
                let old = identify(target)?;
                guard.recheck_slideshow_target(target, self.folder()?)?;
                let backup = self.backup();
                #[cfg(unix)]
                {
                    // Establish that we can publish exclusively before taking the old file.
                    self.check_output()?;
                    let ready = backup.with_extension("ready");
                    let linked = move_entry(staging, &self.part.part, &ready)?;
                    self.part.part = ready;
                    if linked {
                        check_restore_link(staging, target, &backup, &old)?;
                    }
                    if m.is_file() {
                        // If we cannot open it, keep the stricter length and timestamp check.
                        self.displaced = safe_file::open_regular(target, fs::File::options().read(true)).ok().flatten();
                    }
                }
                self.previous = Some(take(staging, target, &backup, &old, Take::Backup(guard)).map_err(|e| format!("{}: {e}", target.display()))?);
            }
            Ok(_) => return Err(format!("{} is not a file", target.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", target.display())),
        }
        if cancelled() {
            return Err(CANCELLED.into());
        }
        // A catalogued link can claim the name while the previous slide is in staging.
        guard.recheck_slideshow_target(target, self.folder()?)?;
        self.check_output()?;
        #[cfg(windows)]
        {
            self.output = self
                .output
                .rename_verified(&self.part.part, target)
                .map_err(|e| format!("{} to {}: {e}", self.part.part.display(), target.display()))?;
        }
        #[cfg(not(windows))]
        from_staging(staging, &self.part.part, target, || self.linked = true)
            .map_err(|e| format!("{} to {}: {e}", self.part.part.display(), target.display()))?;
        #[cfg(unix)]
        if let Some(file) = &self.displaced {
            use rustix::process::{Resource, getrlimit};
            use std::os::fd::AsRawFd;

            // Leave descriptor headroom for the rest of the app on long exports.
            // Above this point a later rollback still requires the full file mark.
            if getrlimit(Resource::Nofile).current.is_some_and(|limit| file.as_raw_fd() as u64 >= limit / 2) {
                self.displaced = None;
            }
        }
        self.part.done = true;
        if !self.output.verifies(target) {
            return Err(format!("{} changed during export", target.display()));
        }
        Ok(())
    }

    fn can_restore(&self, old: &FileMark, backup: &Path) -> bool {
        #[cfg(unix)]
        if let Some(file) = &self.displaced {
            return safe_file::names_handle(backup, file);
        }
        old.verifies(backup)
    }

    fn undo(&mut self, staging: &Staging, guard: &mut OriginalGuard, report: &mut String) -> Result<(), String> {
        let target = &self.part.target;
        if let Some(old) = &self.previous {
            let backup = self.backup();
            if !self.can_restore(old, &backup) {
                return Err(format!("{} changed during export", backup.display()));
            }
            // Do not withdraw the new slide if the library needs the backup in place.
            guard.recheck_saved_slide(&backup, self.folder()?)?;
        }
        let mut cleanup = Ok(());
        if self.part.done || self.linked {
            guard.check_slideshow_removal(target)?;
            let slot = self.backup().with_extension("part");
            match take(staging, target, &slot, &self.output, Take::Rollback(guard)) {
                Ok(moved) => cleanup = Self::discard_slide(staging, &slot, &moved, guard, Some(target)),
                // A missing output is already gone. Still restore the old file exclusively.
                Err(e) => {
                    let missing = |err: io::Error| err.kind() == io::ErrorKind::NotFound;
                    if e.kind() != io::ErrorKind::NotFound || !fs::symlink_metadata(target).is_err_and(missing) {
                        return Err(format!("{}: {e}", target.display()));
                    }
                }
            }
        }
        match (cleanup, self.restore_previous(staging, guard, report)) {
            (Err(discard), Err(restore)) => Err(format!("could not remove staged JPEG: {discard}\nCould not restore previous slide: {restore}")),
            (Ok(()), result) | (result, Ok(())) => result,
        }
    }

    fn restore_previous(&mut self, staging: &Staging, guard: &mut OriginalGuard, report: &mut String) -> Result<(), String> {
        #[cfg(windows)]
        let _ = (staging, report);
        let target = &self.part.target;
        if let Some(old) = &self.previous {
            let backup = self.backup();
            // Even an exclusive restore can fill a newly reserved original's name.
            guard.recheck_saved_slide(&backup, self.folder()?)?;
            guard.recheck_slideshow_target(target, self.folder()?)?;
            if !self.can_restore(old, &backup) {
                return Err(format!("{} changed during export", backup.display()));
            }
            #[cfg(windows)]
            old.rename_verified(&backup, target).map_err(|e| format!("{} to {}: {e}", backup.display(), target.display()))?;
            #[cfg(not(windows))]
            {
                let mut linked = false;
                let result = from_staging(staging, &backup, target, || linked = true);
                if !linked && let Err(e) = &result {
                    return Err(format!("{} to {}: {e}", backup.display(), target.display()));
                }
                if !staging.matches(self.folder()?) {
                    self.previous = None;
                    return Err(format!(
                        "{} Check the restored file (original path, current location unverified): {}",
                        staging.recovery_message(),
                        target.display()
                    ));
                }
                if !self.can_restore(old, target) {
                    self.previous = None;
                    return Err(format!("{} changed during recovery", target.display()));
                }
                if let Err(e) = result {
                    report.push_str(&format!("\nRestored {}. Could not remove recovery link {}: {e}", target.display(), backup.display()));
                }
            }
            self.previous = None;
        }
        Ok(())
    }

    fn discard_slide(staging: &Staging, path: &Path, mark: &FileMark, guard: &mut OriginalGuard, withdrawn: Option<&Path>) -> Result<(), String> {
        let folder = path.parent().ok_or("missing slideshow folder")?;
        guard.recheck_saved_slide(path, folder)?;
        guard
            .check_slideshow_target(&path.with_extension("discard"), folder)
            .map_err(|e| format!("{e}. Check the saved file: {}", path.display()))?;
        Self::discard(staging, path, mark, |slot| {
            // Links can change outside the session lock, even during the last move.
            guard.recheck_saved_slide(slot, folder)?;
            guard.check_slideshow_target(path, folder)?;
            if let Some(target) = withdrawn {
                guard.check_slideshow_target(target, folder)?;
            }
            Ok(())
        })
    }

    fn discard(staging: &Staging, path: &Path, mark: &FileMark, check: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
        let slot = path.with_extension("discard");
        let moved = take(staging, path, &slot, mark, Take::Private).map_err(|e| format!("{}: {e}", path.display()))?;
        #[cfg(test)]
        if let Some(hook) = tests::DURING_DISCARD.take() {
            hook();
        }
        check(&slot).map_err(|e| format!("{e}. Check the saved file: {}", slot.display()))?;
        if !moved.verifies(&slot) {
            return Err(format!("{} changed during cleanup", slot.display()));
        }
        #[cfg(windows)]
        let result = moved.discard_verified(&slot);
        #[cfg(not(windows))]
        let result = staging.unlink(&slot);
        result.map_err(|e| format!("{}: {e}", slot.display()))
    }
}

// Keep the directories open so their identities cannot be recycled during the export.
struct Staging {
    private: fs::File,
    #[cfg(unix)]
    output: fs::File,
}

impl Staging {
    fn open(path: &Path) -> io::Result<Self> {
        let mut options = fs::File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use rustix::fs::OFlags;
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags((OFlags::DIRECTORY | OFlags::NOFOLLOW).bits() as i32);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // DELETE | FILE_READ_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT.
            // Deny rename until we can delete the empty directory by this handle.
            options.access_mode(0x0001_0080).custom_flags(0x0220_0000).share_mode(3);
        }
        let private = options.open(path)?;
        #[cfg(unix)]
        let output = {
            use rustix::fs::{Mode, OFlags, openat};
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let access = OFlags::PATH;
            #[cfg(target_os = "macos")]
            let access = OFlags::from_bits_retain(libc::O_SEARCH as _);
            #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
            let access = OFlags::RDONLY;
            openat(&private, "..", access | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?.into()
        };
        let folder = Self {
            private,
            #[cfg(unix)]
            output,
        };
        if !folder.matches(path) {
            return Err(io::Error::other("cannot identify the slideshow folder"));
        }
        Ok(folder)
    }

    fn matches(&self, path: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let Ok(parent) = fs::metadata(parent) else { return false };
            if parent.ino() == 0 || !self.output.metadata().is_ok_and(|f| (f.dev(), f.ino()) == (parent.dev(), parent.ino())) {
                return false;
            }
        }
        self.matches_private(path)
    }

    fn matches_private(&self, path: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let Ok(m) = fs::symlink_metadata(path) else { return false };
            m.is_dir() && m.ino() != 0 && self.private.metadata().is_ok_and(|f| (f.dev(), f.ino()) == (m.dev(), m.ino()))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let Some(id) = safe_file::open_file_id(&self.private) else { return false };
            fs::File::options()
                .access_mode(0x80)
                .custom_flags(0x0220_0000)
                .open(path)
                .is_ok_and(|file| file.metadata().is_ok_and(|m| m.is_dir()) && safe_file::open_file_id(&file) == Some(id))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (path, &self.private);
            false
        }
    }

    fn recovery_message(&self) -> String {
        let hint = self.location().filter(|p| self.matches_private(p));
        let location = hint.map_or_else(|| "location unknown".to_string(), |p| p.display().to_string());
        format!(
            "Slideshow folder moved or replaced ({location}). Look for slides.json and the saved slides. Check library links before restoring any files."
        )
    }

    // Only a hint for manual recovery. Never follow the folder outside the export destination.
    fn location(&self) -> Option<PathBuf> {
        #[cfg(target_vendor = "apple")]
        {
            use std::os::unix::ffi::OsStrExt;
            let path = rustix::fs::getpath(&self.private).ok()?;
            Some(PathBuf::from(std::ffi::OsStr::from_bytes(path.as_bytes())))
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::fd::AsRawFd;
            fs::read_link(format!("/proc/self/fd/{}", self.private.as_raw_fd())).ok()
        }
        #[cfg(not(any(target_vendor = "apple", target_os = "linux", target_os = "android")))]
        None
    }
}

// Use the same ownership stream as duplicate import cleanup. Keep the original
// snapshot as well: removing a photo or undoing an import cannot free its file.
pub(super) struct Owners {
    _library: std::sync::Arc<()>,
    pub(super) task: Option<crate::activity::TaskHandle>,
    session: std::sync::Weak<std::sync::Mutex<()>>,
    revision: std::sync::Arc<std::sync::RwLock<u64>>,
    changes: std::sync::mpsc::Receiver<(lightcraft_catalog::PhotoId, Option<String>)>,
}

impl Owners {
    pub(super) fn watch(s: &mut crate::Session) -> Self {
        if std::sync::Arc::weak_count(&s.cleanup_identity) == 0 {
            s.cleanup_changes.clear();
        }
        let (send, changes) = std::sync::mpsc::channel();
        s.cleanup_changes.push(send);
        Self {
            _library: s.jpeg_exports.clone(),
            task: None,
            session: std::sync::Arc::downgrade(&s.cleanup_identity),
            revision: s.slideshow_revision.clone(),
            changes,
        }
    }

    // Drain under the session claim and keep it through this one slide's file
    // operations. The command thread never waits for the worker. A dropped
    // session cannot add more owners, but its final messages still count.
    fn with_guard(
        owners: Option<&Self>,
        guard: &mut OriginalGuard,
        action: impl FnOnce(&mut OriginalGuard) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(owners) = owners else { return action(guard) };
        // An Add can still be preparing a slide. Keep its final revision check
        // and catalog commit together with respect to each file operation.
        let mut revision = owners.revision.write().map_err(|_| "Cannot verify slideshow changes")?;
        *revision = revision.wrapping_add(1);
        let session = owners.session.upgrade();
        let _claim = session.as_ref().map(|s| s.lock()).transpose().map_err(|_| "Cannot verify library changes")?;
        for (_, path) in owners.changes.try_iter() {
            if let Some(path) = path {
                let path = Path::new(&path);
                guard.add(path, &path.file_name().unwrap_or_default().to_string_lossy());
            }
        }
        action(guard)
    }
}

pub(super) struct Sequence {
    pub(super) owners: Option<Owners>,
    dir: PathBuf,
    staging: Staging,
    slides: Vec<Slide>,
    names: Option<(fs::File, FileMark)>,
}

impl Sequence {
    pub(super) fn new(folder: &Path) -> Result<Self, String> {
        fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        let builder = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for i in 0..1000 {
            let dir = folder.join(format!(".lc-slides-{}-{i}", std::process::id()));
            match builder.create(&dir) {
                Ok(()) => {
                    let staging = Staging::open(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                    return Ok(Self { dir, staging, slides: Vec::new(), names: None, owners: None });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            }
        }
        Err(format!("{}: no free slideshow folder", folder.display()))
    }

    fn check_dir(&self) -> Result<(), String> {
        if self.staging.matches(&self.dir) { Ok(()) } else { Err(format!("Slideshow folder moved or replaced: {}", self.dir.display())) }
    }

    // Rebase all recovery slots together, and only onto a real sibling with the held identity.
    fn locate_staging(&mut self) -> Result<(), String> {
        if self.staging.matches(&self.dir) {
            return Ok(());
        }
        let sibling =
            self.dir.parent().and_then(|parent| fs::read_dir(parent).ok()?.flatten().map(|e| e.path()).find(|path| self.staging.matches(path)));
        let Some(dir) = sibling else {
            let mut error = self.staging.recovery_message();
            for slide in self.slides.iter().filter(|s| s.previous.is_some()) {
                if let Some(name) = slide.backup().file_name() {
                    error.push_str(&format!("\n{}: {}", slide.part.target.display(), name.to_string_lossy()));
                }
            }
            return Err(error);
        };
        for slide in &mut self.slides {
            if let Some(name) = slide.part.part.file_name() {
                slide.part.part = dir.join(name);
            }
        }
        self.dir = dir;
        Ok(())
    }

    pub(super) fn len(&self) -> usize {
        self.slides.len()
    }

    pub(super) fn stage(&mut self, target: PathBuf, bytes: &[u8]) -> Result<(), String> {
        self.stage_with(target, |file| file.write_all(bytes).and_then(|()| file.sync_all()))
    }

    fn stage_with(&mut self, target: PathBuf, write: impl FnOnce(&mut fs::File) -> io::Result<()>) -> Result<(), String> {
        let name = target.file_name().ok_or_else(|| format!("{}: not a file name", target.display()))?;
        self.check_dir()?;
        let path = self.dir.join(name).with_extension("jpg.part");
        let mut file = self.staging.create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let written = write(&mut file);
        if let Err(e) = written {
            let mut error = format!("{}: {e}", path.display());
            if !self.staging.matches(&self.dir) {
                error.push_str(&format!("\n{}", self.staging.recovery_message()));
            }
            if !self.staging.owns_part(&path, &file) {
                error.push_str("\nCannot identify the partial JPEG. Check the slideshow folder.");
            } else if let Err(e) = self.staging.unlink(&path) {
                error.push_str(&format!("\nCould not remove partial JPEG: {e}"));
            }
            return Err(error);
        }
        if !self.staging.matches(&self.dir) {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            return Err(format!("{} Check the saved file: {name}", self.staging.recovery_message()));
        }
        if !safe_file::names_handle(&path, &file) {
            return Err(format!("{} changed during export", path.display()));
        }
        let output = identify(&path)?;
        let part = PartFile { part: path, target, done: false };
        self.slides.push(Slide {
            number: self.slides.len() + 1,
            linked: false,
            part,
            output,
            previous: None,
            #[cfg(unix)]
            displaced: None,
        });
        Ok(())
    }

    // Numbered slots keep backup names short. Save their exact basenames before
    // the first move, even when skipped slides changed the final count.
    fn save_names(&mut self) -> Result<(), String> {
        let path = self.dir.join("slides.json");
        let names = self.slides.iter().map(|s| s.part.target.file_name()?.to_str()).collect::<Option<Vec<_>>>().ok_or("invalid slide name")?;
        let bytes = serde_json::to_vec_pretty(&names).map_err(|e| format!("{}: {e}", path.display()))?;
        self.check_dir()?;
        let mut file = self.staging.create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let written = file.write_all(&bytes).and_then(|()| safe_file::sync_file(&file));
        let mark = identify(&path)?;
        if !safe_file::names_handle(&path, &file) {
            return Err(format!("{} changed during export", path.display()));
        }
        self.names = Some((file, mark));
        written.map_err(|e| format!("{}: {e}", path.display()))?;
        safe_file::sync_dir(&self.dir);
        if let Some(folder) = self.dir.parent() {
            safe_file::sync_dir(folder);
        }
        Ok(())
    }

    pub(super) fn publish(
        mut self,
        guard: &mut OriginalGuard,
        cancelled: impl Fn() -> bool,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<String>, String> {
        guard.begin_slideshow_commit();
        for slide in &self.slides {
            if cancelled() {
                return Err(CANCELLED.into());
            }
            guard.check_slideshow_target(&slide.part.target, &self.dir)?;
        }
        self.save_names()?;
        let moved = std::cell::Cell::new(false);
        let stop = || {
            if cancelled() {
                return true;
            }
            moved.set(!self.staging.matches(&self.dir));
            moved.get()
        };
        let result = self.slides.iter_mut().try_for_each(|slide| {
            if stop() {
                return Err(CANCELLED.into());
            }
            Owners::with_guard(self.owners.as_ref(), guard, |guard| slide.publish(&self.staging, guard, &stop))
        });
        let result = if moved.get() {
            Err("Slideshow folder moved during export".into())
        } else {
            result.and_then(|()| self.check_dir()).and_then(|()| {
                // Close the activity gate before the last check. An accepted cancel still rolls
                // back every slide. Once we discard backups, rollback is no longer possible.
                if let Some(task) = self.owners.as_ref().and_then(|owners| owners.task.as_ref()) {
                    task.set_cancellable(false);
                }
                if cancelled() { Err(CANCELLED.into()) } else { Ok(()) }
            })
        };
        if let Err(mut error) = result {
            for index in (0..self.slides.len()).rev() {
                if let Err(e) = self.locate_staging() {
                    error.push_str(&format!("\nCannot undo export. {e}"));
                    // The manifest includes unattempted slides. Name only published
                    // outputs still awaiting undo, including those with no backup.
                    for slide in self.slides[..=index].iter().filter(|s| s.part.done || s.linked) {
                        error.push_str(&format!(
                            "\nCheck published file (original path, current location unverified): {}",
                            slide.part.target.display()
                        ));
                    }
                    return Err(error);
                }
                let slide = &mut self.slides[index];
                if let Err(e) = Owners::with_guard(self.owners.as_ref(), guard, |guard| slide.undo(&self.staging, guard, &mut error)) {
                    error.push_str(&format!("\nCould not undo {}: {e}", slide.part.target.display()));
                    if slide.previous.is_some() {
                        error.push_str(&format!(", previous file: {}", slide.backup().display()));
                    }
                }
            }
            return Err(error);
        }
        for index in 0..self.slides.len() {
            if let Err(e) = self.locate_staging() {
                warnings.insert(0, format!("Could not remove slideshow backups: {e}"));
                break;
            }
            let slide = &self.slides[index];
            if let Some(old) = &slide.previous
                && let Err(e) =
                    Owners::with_guard(self.owners.as_ref(), guard, |guard| Slide::discard_slide(&self.staging, &slide.backup(), old, guard, None))
            {
                warnings.insert(0, format!("Could not remove slideshow backup: {e}"));
            }
        }
        Ok(self.slides.iter().map(|s| s.part.target.to_string_lossy().into_owned()).collect())
    }
}

impl Drop for Sequence {
    fn drop(&mut self) {
        let located = self.locate_staging().is_ok();
        for mut slide in self.slides.drain(..) {
            if !slide.part.done {
                // Suppress PartFile's path-based removal even if cleanup fails.
                slide.part.done = true;
                if located && self.staging.matches(&self.dir) && slide.output.verifies(&slide.part.part) {
                    let _ = self.staging.unlink(&slide.part.part);
                }
            }
        }
        if !located || !self.staging.matches(&self.dir) {
            return;
        }
        // Any leftover, including an unexpected replacement, may need the map.
        let path = self.dir.join("slides.json");
        if let Some((file, mark)) = self.names.take()
            && fs::read_dir(&self.dir).is_ok_and(|mut entries| entries.all(|entry| entry.is_ok_and(|e| e.path() == path)))
            && mark.verifies(&path)
            && safe_file::names_handle(&path, &file)
        {
            #[cfg(windows)]
            let _ = safe_file::discard_open_output(&file);
            #[cfg(not(windows))]
            let _ = Slide::discard(&self.staging, &path, &mark, |_| Ok(()));
        }
        // Keep any recovery files, including entries put here by another writer.
        #[cfg(windows)]
        let _ = safe_file::discard_delete_handle(&self.staging.private);
        #[cfg(not(windows))]
        if self.staging.matches(&self.dir) {
            let _ = fs::remove_dir(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trash::Scratch;

    #[cfg(unix)]
    #[test]
    fn a_relative_backup_link_can_temporarily_point_to_a_library_photo() {
        for (cancel_after_backup, cancel_after_publish) in [(true, false), (false, true), (false, false)] {
            let root = Scratch::claim("jpeg-relative-backup");
            let out = root.0.join("out");
            fs::create_dir(&out).unwrap();
            let target = out.join("slide.jpg");
            let photo = out.join("photo.jpg");
            fs::write(&photo, b"library").unwrap();
            fs::write(root.0.join("photo.jpg"), b"before").unwrap();
            std::os::unix::fs::symlink("../photo.jpg", &target).unwrap();
            let mut guard = OriginalGuard::default();
            guard.add(&photo, "photo.jpg");
            let mut seq = Sequence::new(&out).unwrap();
            seq.stage(target.clone(), b"output").unwrap();
            let saved = seq.slides[0].backup();
            let mut warnings = Vec::new();
            let result = seq.publish(
                &mut guard,
                || saved.is_symlink() && if target.exists() { cancel_after_publish } else { cancel_after_backup },
                &mut warnings,
            );
            if cancel_after_backup || cancel_after_publish {
                assert_eq!(result.unwrap_err(), CANCELLED);
                assert_eq!(fs::read_link(&target).unwrap(), Path::new("../photo.jpg"));
                assert_eq!(fs::read(&target).unwrap(), b"before");
            } else {
                result.unwrap();
                assert_eq!(fs::read(&target).unwrap(), b"output");
            }
            assert!(warnings.is_empty(), "{warnings:?}");
            assert_eq!(fs::read(&photo).unwrap(), b"library");
            assert!(!saved.parent().unwrap().exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_library_link_to_a_backup_keeps_the_file_and_its_map() {
        use std::os::unix::fs::symlink;

        for (cancel, linked) in [(false, false), (true, false), (false, true), (true, true)] {
            let root = Scratch::claim("jpeg-adopt-backup");
            let target = root.0.join("slide.jpg");
            let photo = root.0.join("photo.jpg");
            if linked {
                let source = root.0.join("source.jpg");
                fs::write(&source, b"before").unwrap();
                symlink(source, &target).unwrap();
            } else {
                fs::write(&target, b"before").unwrap();
            }
            symlink("missing.jpg", &photo).unwrap();
            let mut guard = OriginalGuard::default();
            guard.add(&photo, "photo.jpg");
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"output").unwrap();
            let saved = seq.slides[0].backup();
            let map = seq.dir.join("slides.json");
            let mut warnings = Vec::new();
            let result = seq.publish(
                &mut guard,
                || {
                    if saved.exists() && fs::read(&target).is_ok_and(|b| b == b"output") {
                        fs::remove_file(&photo).unwrap();
                        symlink(&saved, &photo).unwrap();
                        return cancel;
                    }
                    false
                },
                &mut warnings,
            );
            assert_eq!(result.is_err(), cancel);
            let message = result.err().unwrap_or_else(|| warnings.join("\n"));
            assert_eq!(fs::read(&photo).unwrap(), b"before");
            assert!(map.exists() && message.contains(&*saved.to_string_lossy()), "{message}");
            assert_eq!(fs::read(&target).unwrap(), b"output");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_moved_folder_after_a_complete_write_reports_the_saved_jpeg() {
        let root = Scratch::claim("jpeg-staged-move");
        let mut seq = Sequence::new(&root.0).unwrap();
        let dir = seq.dir.clone();
        let moved = root.0.join("relocated");
        let error = seq
            .stage_with(root.0.join("photo.jpg"), |file| {
                file.write_all(b"complete")?;
                file.sync_all()?;
                fs::rename(&dir, &moved)
            })
            .unwrap_err();
        drop(seq);
        assert_eq!(fs::read(moved.join("photo.jpg.part")).unwrap(), b"complete");
        assert!(error.contains("photo.jpg.part"), "{error}");
        #[cfg(any(target_vendor = "apple", target_os = "linux"))]
        assert!(error.contains("relocated"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn failed_write_in_renamed_staging_only_removes_our_partial_file() {
        for replace_part in [false, true] {
            let root = Scratch::claim("jpeg-write-error");
            let mut seq = Sequence::new(&root.0).unwrap();
            let dir = seq.dir.clone();
            let moved = root.0.join("moved");
            let part = moved.join("slide.jpg.part");
            let error = seq
                .stage_with(root.0.join("slide.jpg"), |file| {
                    file.write_all(b"partial")?;
                    fs::rename(&dir, &moved)?;
                    fs::create_dir(&dir)?;
                    fs::write(dir.join("slide.jpg.part"), b"foreign")?;
                    if replace_part {
                        fs::remove_file(&part)?;
                        fs::write(&part, b"substitute")?;
                    }
                    Err(io::Error::other("write fault"))
                })
                .unwrap_err();
            assert!(error.contains("write fault") && error.contains("moved"), "{error}");
            assert_eq!(fs::read(dir.join("slide.jpg.part")).unwrap(), b"foreign");
            assert_eq!(fs::read_to_string(part).ok().as_deref(), replace_part.then_some("substitute"));
        }
    }

    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    #[test]
    fn failed_backup_check_reports_the_moved_recovery_folder() {
        let root = Scratch::claim("jpeg-late-move");
        let target = root.0.join("slide.jpg");
        let photo = root.0.join("photo.jpg");
        fs::write(&target, b"previous").unwrap();
        let old = identify(&target).unwrap();
        let seq = Sequence::new(&root.0).unwrap();
        let moved = root.0.join("renamed");
        let mut guard = OriginalGuard::default();
        guard.add(&photo, "photo.jpg");
        let slot = seq.dir.join("001.prev");
        let error = take_with(&seq.staging, &target, &slot, &old, Take::Backup(&mut guard), |from, to, expected| {
            let mark = into_staging(&seq.staging, from, to, expected)?;
            fs::rename(&seq.dir, &moved)?;
            std::os::unix::fs::symlink(from, &photo)?;
            Ok(mark)
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains("original of photo.jpg") && error.contains("001.prev") && error.contains("renamed"), "{error}");
        assert_eq!(fs::read(moved.join("001.prev")).unwrap(), b"previous");
        assert!(!target.exists());
    }

    #[test]
    fn add_prepared_before_rollback_cannot_commit_the_withdrawn_slide() {
        use crate::import::{ImportJob, ImportMode, ImportOptions, commit_prepared, import_with};
        use std::{cell::RefCell, sync::atomic::AtomicBool};

        for overwrite in [false, true] {
            let root = Scratch::claim("jpeg-pending-add");
            let target = root.0.join("slide.jpg");
            let source = root.0.join("new.jpg");
            let other = root.0.join("other.jpg");
            crate::tests_xmp::write_jpeg(&source, Some("2025-01-01T10:00:00"));
            crate::tests_xmp::write_jpeg(&other, None);
            let bytes = fs::read(&source).unwrap();
            let previous = overwrite.then(|| {
                crate::tests_xmp::write_jpeg(&target, Some("2024-01-01T10:00:00"));
                let old = fs::read(&target).unwrap();
                assert_eq!(old.len(), bytes.len());
                assert_ne!(old, bytes);
                old
            });
            let mut s = crate::Session::new().with_fs();
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.owners = Some(Owners::watch(&mut s));
            seq.stage(target.clone(), &bytes).unwrap();
            let files = vec![target.to_string_lossy().into_owned(), other.to_string_lossy().into_owned()];
            let opts = ImportOptions { mode: ImportMode::Add, ..Default::default() };
            let job = RefCell::new(ImportJob::new(&mut s, opts.clone()).unwrap());
            let pending = RefCell::new(None);
            let session = RefCell::new(&mut s);
            let cancel = || {
                if fs::read(&target).is_ok_and(|b| b == bytes) {
                    pending.replace(Some(job.borrow_mut().prepare_files(files.clone(), &AtomicBool::new(false))));
                    // The retry must not reuse this scan of the same-sized provisional file.
                    crate::import::scan(&mut session.borrow_mut(), &files[..1]);
                    return true;
                }
                false
            };
            let error = seq.publish(&mut OriginalGuard::default(), cancel, &mut vec![]).unwrap_err();
            assert!(error.contains(CANCELLED), "{error}");
            assert_eq!(fs::read(&target).ok(), previous);
            assert!(s.import_probes.contains_key(&files[0]));
            let report = commit_prepared(&mut s, &opts, job.borrow().now(), pending.into_inner().unwrap()).unwrap();
            assert_eq!(report.failed.len(), 1);
            assert_eq!(report.failed[0].0, files[0]);
            assert_eq!(report.imported.len(), 1);
            assert_eq!(s.catalog.photos().next().unwrap().library_file(), Some(files[1].as_str()));
            if let Some(old) = previous {
                let retry = import_with(&mut s, &files[..1], &opts).unwrap();
                let photo = s.catalog.photo(lightcraft_catalog::PhotoId(retry.imported[0])).unwrap();
                assert_eq!(photo.content_hash, Some(lightcraft_preview::hash_bytes(&old).to_string()));
            }
        }
    }

    #[test]
    fn library_switch_waits_for_jpeg_rollback() {
        use serde_json::json;
        let root = Scratch::claim("jpeg-switch");
        let target = root.0.join("slide.jpg");
        let other = root.0.join("other");
        crate::tests_xmp::write_jpeg(&target, None);
        let before = fs::read(&target).unwrap();
        {
            let mut s = crate::Session::new();
            s.open_library(&other, false).unwrap();
            s.execute("library.import", &json!({"paths":[target],"mode":"add"})).unwrap();
            assert!(s.catalog.photos().any(|p| p.library_file().is_some_and(|f| safe_file::same_file(Path::new(f), &target))));
            s.close_library().unwrap();
        }
        let mut s = crate::Session::new();
        s.open_library(root.0.join("first"), true).unwrap();
        let id = s.catalog.photos().next().unwrap().id.0;
        let request = json!({"format":"jpeg","path":root.0,"ids":[id],"size":64});
        let mut prepared = crate::slideshow_export::prepare(&mut s, &request).unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.owners = prepared.owners.take();
        seq.stage(target.clone(), b"published").unwrap();
        let generation = s.library_generation();
        let new = root.0.join("new");
        assert!(s.open_library(&new, false).is_err());
        assert!(!new.exists());
        let stores = crate::library::LibraryStores {
            dir: new,
            catalog: Box::new(lightcraft_catalog::MemStore::new()),
            files: Box::new(lightcraft_catalog::MemStore::new()),
            on_disk: false,
        };
        assert!(s.open_library_in(stores, false).is_err());
        let session = std::cell::RefCell::new(s);
        let refused = std::cell::Cell::new(false);
        let cancel = || {
            if fs::read(&target).is_ok_and(|bytes| bytes == b"published") {
                refused.set(session.borrow_mut().switch_library(&other).is_err());
                return true;
            }
            false
        };
        let result = seq.publish(&mut prepared.guard, cancel, &mut vec![]);
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert!(fs::read(&target).unwrap() == before);
        let mut s = session.into_inner();
        assert!(refused.get(), "the active library adopted the published file before rollback replaced it");
        assert_eq!(s.library_generation(), generation);
        s.switch_library(&other).unwrap();
        assert!(s.catalog.photos().any(|p| p.library_file().is_some_and(|f| safe_file::same_file(Path::new(f), &target))));
    }

    thread_local! {
        pub(super) static DURING_DISCARD: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn jpeg_backup_disposal_refuses_cancellation() {
        use serde_json::json;
        let root = Scratch::claim("jpeg-dispose");
        let mut s = crate::Session::with_demo();
        let id = s.catalog.photos().next().unwrap().id.0;
        let target = root.0.join("Trip-001.jpg");
        fs::write(&target, b"before").unwrap();
        let activity = s.activity.clone();
        let checked = std::rc::Rc::new(std::cell::Cell::new(false));
        let done = checked.clone();
        DURING_DISCARD.set(Some(Box::new(move || {
            let row = activity.list().into_iter().find(|r| r.kind == "export").unwrap();
            let cancel = activity.cancel(row.id);
            let all = activity.cancel_all();
            done.set(!row.cancellable && cancel.is_err() && all == 0);
        })));
        let request = json!({"format":"jpeg","path":root.0,"name":"Trip","ids":[id],"size":64,"wait":true});
        let result = s.execute("slideshow.export", &request).unwrap();
        assert_eq!(result["slides"], 1);
        assert!(fs::read(target).unwrap().starts_with(&[0xff, 0xd8]));
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        let status = s.execute("slideshow.exportStatus", &json!({})).unwrap();
        assert_eq!(status["cancelled"], false, "{status}");
        assert!(checked.get(), "a task discarding backups must reject cancellation");
    }

    #[test]
    fn rollback_preserves_a_slide_imported_after_publication() {
        use serde_json::json;
        for (overwrite, adopt) in [(false, true), (true, true), (true, false)] {
            let root = Scratch::claim("jpeg-add");
            let mut s = crate::Session::with_demo();
            let id = s.catalog.photos().next().unwrap().id.0;
            let request = json!({"format":"jpeg","path":root.0,"ids":[id],"size":64});
            let mut prepared = crate::slideshow_export::prepare(&mut s, &request).unwrap();
            let target = root.0.join("slide.jpg");
            let source = root.0.join("other.jpg");
            crate::tests_xmp::write_jpeg(&source, None);
            let bytes = fs::read(&source).unwrap();
            if overwrite {
                fs::write(&target, b"before").unwrap();
            }
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.owners = prepared.owners.take();
            seq.stage(target.clone(), &bytes).unwrap();
            seq.stage(root.0.join("blocked.jpg"), b"last").unwrap();
            let saved = seq.slides[0].backup();
            let session = std::cell::RefCell::new(s);
            let imported = std::cell::Cell::new(false);
            let result = seq.publish(
                &mut prepared.guard,
                || {
                    if !imported.get() && fs::read(&target).is_ok_and(|b| b == bytes) {
                        let path = if adopt { &target } else { &source };
                        let mut s = session.borrow_mut();
                        s.execute("library.import", &json!({"paths":[path],"mode":"add"})).unwrap();
                        assert!(s.catalog.photos().any(|p| p.library_file().is_some_and(|f| safe_file::same_file(Path::new(f), path))));
                        imported.set(true);
                        if adopt && overwrite {
                            return true;
                        }
                        fs::create_dir(root.0.join("blocked.jpg")).unwrap();
                    }
                    false
                },
                &mut vec![],
            );
            let error = result.unwrap_err();
            assert!(imported.get() && error.contains(if adopt && overwrite { CANCELLED } else { "blocked.jpg" }), "{error}");
            assert!(fs::read(&target).is_ok_and(|b| b == if adopt { bytes.as_slice() } else { b"before" }), "{error}");
            assert_eq!(saved.exists(), overwrite && adopt);
            if overwrite && adopt {
                assert_eq!(fs::read(&saved).unwrap(), b"before");
                assert!(error.contains(&*saved.to_string_lossy()), "{error}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unrelated_link_through_a_regular_file_allows_overwrite_and_undo() {
        for cancel in [false, true] {
            let root = Scratch::claim("jpeg-broken-parent");
            let target = root.0.join("slide.jpg");
            let photo = root.0.join("photo.jpg");
            fs::write(root.0.join("was-folder"), b"file").unwrap();
            std::os::unix::fs::symlink("was-folder/file.jpg", &photo).unwrap();
            let mut guard = OriginalGuard::default();
            guard.add(&photo, "photo.jpg");
            fs::write(&target, b"before").unwrap();
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"output").unwrap();
            let saved = seq.slides[0].backup();
            let result = seq.publish(&mut guard, || cancel && saved.exists(), &mut vec![]);
            assert_eq!(result.err().as_deref(), cancel.then_some(CANCELLED));
            assert_eq!(fs::read(&target).unwrap(), if cancel { b"before" } else { b"output" });
            assert!(photo.is_symlink() && !saved.exists());
        }
    }

    #[test]
    fn cancellation_after_last_replacement_restores_the_sequence() {
        let root = Scratch::claim("jpeg-cancel-last");
        let first = root.0.join("first.jpg");
        let last = root.0.join("last.jpg");
        fs::write(&last, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(first.clone(), b"first").unwrap();
        seq.stage(last.clone(), b"output").unwrap();
        let result = seq.publish(&mut OriginalGuard::default(), || fs::read(&last).is_ok_and(|b| b == b"output"), &mut vec![]);
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(fs::read(last).unwrap(), b"before");
        assert!(!first.exists());
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn restored_link_with_failed_private_unlink_reports_only_cleanup() {
        let root = Scratch::claim("jpeg-restore-cleanup");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let saved = seq.slides[0].backup();
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if !saved.exists() {
                    return false;
                }
                LINKS_ONLY.set(true);
                FAIL_UNLINK.set(true);
                true
            },
            &mut vec![],
        );
        LINKS_ONLY.set(false);
        FAIL_UNLINK.set(false);
        let error = result.unwrap_err();
        assert_eq!(fs::read(&target).unwrap(), b"before");
        assert!(identify(&saved).unwrap().verifies(&target));
        assert!(error.contains("private unlink failed") && error.contains(&*saved.to_string_lossy()), "{error}");
        assert!(error.contains("Restored") && !error.contains("Could not undo"), "{error}");
    }

    #[test]
    fn long_valid_slide_names_can_be_overwritten_and_restored() {
        let root = Scratch::claim("jpeg-long-name");
        let target = root.0.join(format!("{}-001.jpg", "é".repeat(120)));
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let saved = seq.slides[0].backup();
        assert!(saved.file_name().unwrap().len() <= 255);
        let result = seq.publish(&mut OriginalGuard::default(), || saved.exists(), &mut Vec::new());
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(fs::read(&target).unwrap(), b"before");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn fallback_takes_a_public_entry_without_overwriting_an_occupied_slot_or_losing_a_replacement() {
        let root = Scratch::claim("jpeg-take");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let old = identify(&target).unwrap();
        let seq = Sequence::new(&root.0).unwrap();
        let slot = seq.dir.join("001.prev");
        let mut guard = OriginalGuard::default();
        LINKS_ONLY.set(true);
        fs::write(&slot, b"occupied").unwrap();
        assert_eq!(take(&seq.staging, &target, &slot, &old, Take::Backup(&mut guard)).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&slot).unwrap(), b"occupied");
        assert!(old.verifies(&target));
        fs::remove_file(&slot).unwrap();
        replace(&target);
        assert!(take(&seq.staging, &target, &slot, &old, Take::Backup(&mut guard)).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
        assert!(!slot.exists());
        LINKS_ONLY.set(false);
    }

    #[test]
    fn undo_reports_blocked_cleanup_after_restoring_the_old_file() {
        let root = Scratch::claim("jpeg-undo-discard");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let slide = &mut seq.slides[0];
        let mut guard = OriginalGuard::default();
        slide.publish(&seq.staging, &mut guard, &|| false).unwrap();
        let slot = slide.backup().with_extension("discard");
        fs::write(&slot, b"theirs").unwrap();
        assert!(slide.undo(&seq.staging, &mut guard, &mut String::new()).is_err());
        drop(seq);
        assert_eq!(fs::read(&target).unwrap(), b"before");
        assert_eq!(fs::read(&slot).unwrap(), b"theirs");
    }

    #[cfg(unix)]
    #[test]
    fn rollback_reports_each_failed_step_and_the_files_left_behind() {
        for (discard_fails, restore_fails) in [(true, false), (false, true), (true, true)] {
            let root = Scratch::claim("jpeg-undo-errors");
            let target = root.0.join("slide.jpg");
            fs::write(&target, b"before").unwrap();
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"output").unwrap();
            seq.stage(root.0.join("next.jpg"), b"next").unwrap();
            let saved = seq.slides[0].backup();
            let slot = saved.with_extension("discard");
            let part = saved.with_extension("part");
            let result = seq.publish(
                &mut OriginalGuard::default(),
                || {
                    if !saved.exists() || !target.exists() {
                        return false;
                    }
                    if discard_fails {
                        fs::write(&slot, b"theirs").unwrap();
                    }
                    if restore_fails {
                        LINKS_ONLY.set(true);
                        DENY_LINK.set(Some(identify(&saved).unwrap()));
                    }
                    true
                },
                &mut vec![],
            );
            LINKS_ONLY.set(false);
            DENY_LINK.set(None);
            let error = result.unwrap_err();
            assert!(error.contains(CANCELLED) && error.contains(&*target.to_string_lossy()), "{error}");
            assert_eq!(error.contains(&*part.to_string_lossy()), discard_fails, "{error}");
            assert_eq!(error.contains(&*saved.to_string_lossy()), restore_fails, "{error}");
            assert_eq!(fs::read_to_string(&target).ok().as_deref(), (!restore_fails).then_some("before"));
            assert_eq!(fs::read_to_string(&saved).ok().as_deref(), restore_fails.then_some("before"));
            assert_eq!(fs::read_to_string(&part).ok().as_deref(), discard_fails.then_some("output"));
            assert_eq!(fs::read_to_string(&slot).ok().as_deref(), discard_fails.then_some("theirs"));
            assert!(saved.with_file_name("slides.json").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn rollback_includes_a_linked_jpeg_when_private_unlink_fails() {
        let root = Scratch::claim("jpeg-unlink");
        let target = root.0.join("slide.jpg");
        for overwrite in [false, true] {
            if overwrite {
                fs::write(&target, b"before").unwrap();
            }
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"output").unwrap();
            LINKS_ONLY.set(true);
            FAIL_UNLINK.set(true);
            let result = seq.publish(&mut OriginalGuard::default(), || false, &mut Vec::new());
            LINKS_ONLY.set(false);
            assert!(result.unwrap_err().contains("private unlink failed"));
            if overwrite {
                assert_eq!(fs::read(&target).unwrap(), b"before");
            } else {
                assert!(!target.exists());
            }
            assert_eq!(fs::read_dir(&root.0).unwrap().count(), usize::from(overwrite));
        }
    }

    #[cfg(unix)]
    #[test]
    fn link_only_export_never_displaces_an_entry_it_cannot_link_back() {
        let root = Scratch::claim("jpeg-link-denied");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let old = identify(&target).unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        LINKS_ONLY.set(true);
        DENY_LINK.set(Some(old.clone()));
        let result = seq.publish(&mut OriginalGuard::default(), || !old.verifies(&target), &mut Vec::new());
        DENY_LINK.set(None);
        LINKS_ONLY.set(false);
        assert!(old.verifies(&target), "{result:?}");
        assert_ne!(result.unwrap_err(), CANCELLED);
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn link_only_rollback_restores_the_relative_symlink_itself() {
        let root = Scratch::claim("jpeg-link-symlink");
        let target = root.0.join("slide.jpg");
        fs::write(root.0.join("photo.jpg"), b"before").unwrap();
        std::os::unix::fs::symlink("photo.jpg", &target).unwrap();
        let old = identify(&target).unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        LINKS_ONLY.set(true);
        let result = seq.publish(&mut OriginalGuard::default(), || !old.verifies(&target), &mut Vec::new());
        LINKS_ONLY.set(false);
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert!(old.verifies(&target));
        assert_eq!(fs::read_link(&target).unwrap(), Path::new("photo.jpg"));
        assert_eq!(fs::read(&target).unwrap(), b"before");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_volume_with_only_hard_links_can_publish_and_roll_back() {
        let root = Scratch::claim("jpeg-links");
        let first = root.0.join("first.jpg");
        let last = root.0.join("last.jpg");
        fs::write(&first, b"before").unwrap();
        LINKS_ONLY.set(true);
        for cancel in [true, false] {
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(first.clone(), b"output").unwrap();
            seq.stage(last.clone(), b"new").unwrap();
            seq.stage(root.0.join("end.jpg"), b"end").unwrap();
            let mut warnings = Vec::new();
            let result = seq.publish(&mut OriginalGuard::default(), || cancel && last.exists(), &mut warnings);
            if cancel {
                assert_eq!(result.unwrap_err(), CANCELLED);
                assert_eq!(fs::read(&first).unwrap(), b"before");
                assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
            } else {
                assert_eq!(result.unwrap().len(), 3);
                assert_eq!(fs::read(&first).unwrap(), b"output");
                assert_eq!(fs::read(&last).unwrap(), b"new");
                assert_eq!(fs::read_dir(&root.0).unwrap().count(), 3);
            }
            assert!(warnings.is_empty());
        }
        LINKS_ONLY.set(false);
    }

    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    #[test]
    fn taking_a_file_returns_a_concurrent_replacement_and_keeps_the_staged_jpeg() {
        let root = Scratch::claim("jpeg-displaced");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let slide = &seq.slides[0];
        let old = identify(&target).unwrap();
        let result = take_with(&seq.staging, &target, &slide.backup(), &old, Take::Backup(&mut OriginalGuard::default()), |from, to, expected| {
            replace(from);
            into_staging(&seq.staging, from, to, expected)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(target).unwrap(), b"theirs");
        assert!(slide.output.verifies(&slide.part.part));
    }

    #[cfg(unix)]
    #[test]
    fn a_library_link_claiming_a_name_during_a_move_keeps_the_file_for_recovery() {
        use std::os::unix::fs::symlink;

        for backup in [false, true] {
            let root = Scratch::claim("jpeg-late-link");
            let target = root.0.join("slide.jpg");
            let photo = root.0.join("photo.jpg");
            fs::write(&target, b"slide").unwrap();
            let mark = identify(&target).unwrap();
            let seq = Sequence::new(&root.0).unwrap();
            let slot = seq.dir.join(if backup { "001.prev" } else { "001.part" });
            let mut guard = OriginalGuard::default();
            guard.add(&photo, "photo.jpg");
            guard.recheck_slideshow_target(&target, &seq.dir).unwrap();
            let purpose = if backup { Take::Backup(&mut guard) } else { Take::Rollback(&mut guard) };
            let result = take_with(&seq.staging, &target, &slot, &mark, purpose, |from, to, expected| {
                if backup {
                    replace(from);
                } else {
                    symlink(from, &photo)?;
                }
                let moved = into_staging(&seq.staging, from, to, expected)?;
                if backup {
                    symlink(from, &photo)?;
                }
                Ok(moved)
            });
            let error = result.unwrap_err().to_string();
            assert!(error.contains("original of photo.jpg") && error.contains(&*slot.to_string_lossy()), "{error}");
            drop(seq);
            assert!(photo.is_symlink() && !photo.exists() && !target.exists());
            assert_eq!(fs::read(slot).unwrap(), if backup { &b"theirs"[..] } else { b"slide" });
        }
    }

    #[test]
    fn rollback_uses_the_identity_returned_by_the_move() {
        let root = Scratch::claim("jpeg-new-id");
        let target = root.0.join("slide.jpg");
        let seq = Sequence::new(&root.0).unwrap();
        let slot = seq.dir.join("001.part");
        fs::write(&target, b"output").unwrap();
        let published = identify(&target).unwrap();
        // Simulate a filesystem that assigns a different ID in the new directory.
        let moved = take_with(&seq.staging, &target, &slot, &published, Take::Rollback(&mut OriginalGuard::default()), |from, to, _| {
            fs::copy(from, to)?;
            fs::File::options().write(true).open(to)?.set_modified(fs::metadata(from)?.modified()?)?;
            let mark = identify(to).unwrap();
            assert!(!published.verifies(to));
            fs::remove_file(from)?;
            Ok(mark)
        })
        .unwrap();
        Slide::discard(&seq.staging, &slot, &moved, |_| Ok(())).unwrap();
        assert!(!target.exists() && !slot.exists());
    }

    #[test]
    fn correcting_a_displacement_preserves_a_second_arrival_and_the_displaced_entry() {
        let root = Scratch::claim("jpeg-successor");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"output").unwrap();
        let incoming = identify(&target).unwrap();
        let seq = Sequence::new(&root.0).unwrap();
        let slot = seq.dir.join("slide.prev");
        let error = take_with(&seq.staging, &target, &slot, &incoming, Take::Rollback(&mut OriginalGuard::default()), |from, to, expected| {
            fs::write(from, b"displaced")?;
            // Inject a move that took the changed entry despite the initial check.
            fs::rename(from, to)?;
            fs::write(from, b"theirs")?;
            Ok(expected.clone())
        })
        .unwrap_err()
        .to_string();
        assert!(error.contains(&*slot.to_string_lossy()) && error.contains(&*target.to_string_lossy()));
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
        assert_eq!(fs::read(&slot).unwrap(), b"displaced");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 2);
        assert_eq!(fs::read_dir(&seq.dir).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn taking_a_public_file_cannot_move_a_directory_into_staging() {
        let root = Scratch::claim("jpeg-folder-take");
        let target = root.0.join("slide.jpg");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), b"theirs").unwrap();
        let seq = Sequence::new(&root.0).unwrap();
        let slot = seq.dir.join("001.prev");
        // A directory arrived between the last check and the move.
        let mark = identify(&target).unwrap();
        assert!(into_staging(&seq.staging, &target, &slot, &mark).is_err());
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"theirs");
        assert!(!slot.exists());
    }

    #[test]
    fn a_directory_arriving_after_the_last_check_never_leaves_its_name() {
        let root = Scratch::claim("jpeg-folder");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let old = identify(&target).unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let slide = &seq.slides[0];
        let result = take_with(&seq.staging, &target, &slide.backup(), &old, Take::Backup(&mut OriginalGuard::default()), |from, to, expected| {
            fs::remove_file(from)?;
            fs::create_dir(from)?;
            fs::write(from.join("keep"), b"theirs")?;
            let result = into_staging(&seq.staging, from, to, expected);
            // Even an interruption here must leave the entire directory in place.
            assert_eq!(fs::read(from.join("keep")).unwrap(), b"theirs");
            assert!(!to.exists());
            result
        });
        assert!(result.is_err());
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"theirs");
        assert!(slide.output.verifies(&slide.part.part));
    }

    #[cfg(windows)]
    #[test]
    fn exclusive_rename_works_beyond_the_short_path_limit() {
        let root = Scratch::claim("jpeg-long");
        let dir = root.0.join("a".repeat(140)).join("b".repeat(140));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&dir).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let mut warnings = Vec::new();
        seq.publish(&mut OriginalGuard::default(), || false, &mut warnings).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(fs::read(target).unwrap(), b"output");
    }

    #[test]
    fn cancellation_restores_only_previous_files_when_outputs_have_disappeared() {
        let root = Scratch::claim("jpeg-missing");
        let first = root.0.join("first.jpg");
        let second = root.0.join("second.jpg");
        fs::write(&first, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(first.clone(), b"output").unwrap();
        seq.stage(second.clone(), b"new").unwrap();
        seq.stage(root.0.join("last.jpg"), b"last").unwrap();
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if !second.exists() {
                    return false;
                }
                fs::remove_file(&first).unwrap();
                fs::remove_file(&second).unwrap();
                true
            },
            &mut Vec::new(),
        );
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(fs::read(first).unwrap(), b"before");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_plain_original_can_become_a_link_between_overwrites() {
        let root = Scratch::claim("jpeg-new-link");
        let photo = root.0.join("photo.jpg");
        let first = root.0.join("first.jpg");
        let last = root.0.join("last.jpg");
        fs::write(&photo, b"photo").unwrap();
        fs::write(&first, b"before").unwrap();
        fs::write(&last, b"keep").unwrap();
        let mut guard = OriginalGuard::default();
        guard.add(&photo, "photo.jpg");
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(first.clone(), b"output").unwrap();
        seq.stage(last.clone(), b"last").unwrap();
        let result = seq.publish(
            &mut guard,
            || {
                if fs::read(&first).is_ok_and(|bytes| bytes == b"output") && !photo.is_symlink() {
                    fs::remove_file(&photo).unwrap();
                    std::os::unix::fs::symlink(&last, &photo).unwrap();
                }
                false
            },
            &mut Vec::new(),
        );
        assert_eq!(fs::read(photo).unwrap(), b"keep");
        assert!(result.unwrap_err().contains("original of photo.jpg"));
        assert_eq!(fs::read(first).unwrap(), b"before");
    }

    #[test]
    fn cancellation_after_saving_the_last_slide_restores_the_sequence() {
        let root = Scratch::claim("jpeg-cancel");
        let first = root.0.join("first.jpg");
        let last = root.0.join("last.jpg");
        fs::write(&last, b"private").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&last, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(first.clone(), b"first").unwrap();
        seq.stage(last.clone(), b"last").unwrap();
        let saved = seq.slides.last().unwrap().backup();
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if !saved.exists() {
                    return false;
                }
                assert!(first.exists());
                // The old entry is safe and the new one has not been published yet.
                assert_eq!(fs::read(&saved).unwrap(), b"private");
                assert!(!last.exists());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(fs::metadata(&saved).unwrap().permissions().mode() & 0o777, 0o600);
                }
                true
            },
            &mut Vec::new(),
        );
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(fs::read(&last).unwrap(), b"private");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(last).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(fs::read_dir(root.0.as_path()).unwrap().count(), 1);
    }

    /// A sync client can replace a file while preserving its length and modification time.
    fn replace(path: &Path) {
        let when = fs::metadata(path).unwrap().modified().unwrap();
        let other = path.with_extension("other");
        fs::write(&other, b"theirs").unwrap();
        fs::File::options().write(true).open(&other).unwrap().set_modified(when).unwrap();
        fs::rename(other, path).unwrap();
    }

    #[test]
    fn rollback_keeps_a_replacement_and_reports_the_previous_file() {
        let root = Scratch::claim("jpeg-undo");
        let first = root.0.join("first.jpg");
        fs::write(&first, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(first.clone(), b"output").unwrap();
        let saved = seq.slides.first().unwrap().backup();
        seq.stage(root.0.join("next.jpg"), b"next").unwrap();
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if saved.exists() && first.exists() {
                    replace(&first);
                    return true;
                }
                false
            },
            &mut Vec::new(),
        );
        let error = result.unwrap_err();
        assert!(error.contains(&*saved.to_string_lossy()) && error.contains(&*first.to_string_lossy()), "{error}");
        let names = saved.with_file_name("slides.json");
        let map: Vec<String> = serde_json::from_slice(&fs::read(names).unwrap()).unwrap();
        assert_eq!(map, ["first.jpg", "next.jpg"]);
        assert_eq!(fs::read(saved).unwrap(), b"before");
        assert_eq!(fs::read(first).unwrap(), b"theirs");
    }

    #[cfg(unix)]
    #[test]
    fn rollback_leaves_a_known_replacement_even_when_it_cannot_be_linked_back() {
        let root = Scratch::claim("jpeg-undo-replacement");
        let target = root.0.join("slide.jpg");
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let slide = &mut seq.slides[0];
        let mut guard = OriginalGuard::default();
        slide.publish(&seq.staging, &mut guard, &|| false).unwrap();
        replace(&target);
        let theirs = identify(&target).unwrap();
        LINKS_ONLY.set(true);
        DENY_LINK.set(Some(theirs.clone()));
        let result = slide.undo(&seq.staging, &mut guard, &mut String::new());
        DENY_LINK.set(None);
        LINKS_ONLY.set(false);
        assert!(result.is_err());
        assert!(theirs.verifies(&target));
    }

    #[test]
    fn recovery_identifies_the_exact_public_name_even_when_it_is_missing() {
        let root = Scratch::claim("jpeg-recovery");
        let name = "Trip.été-00002.jpg";
        let target = root.0.join(name);
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(root.0.join("Trip.été-00001.jpg"), b"first").unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let saved = seq.slides[1].backup();
        let names = seq.dir.join("slides.json");
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if !saved.exists() {
                    return false;
                }
                if target.exists() {
                    fs::remove_file(&target).unwrap();
                }
                let map: Vec<String> = serde_json::from_slice(&fs::read(&names).unwrap()).unwrap();
                assert_eq!(map, ["Trip.été-00001.jpg", name]);
                true
            },
            &mut Vec::new(),
        );
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(fs::read(&target).unwrap(), b"before");
        assert!(!names.exists());
    }

    #[test]
    fn an_occupied_recovery_list_stops_publication_before_any_overwrite() {
        let root = Scratch::claim("jpeg-map-occupied");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let old = identify(&target).unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let names = seq.dir.join("slides.json");
        fs::write(&names, b"theirs").unwrap();
        let result = seq.publish(&mut OriginalGuard::default(), || false, &mut Vec::new());
        assert!(result.unwrap_err().contains(&*names.to_string_lossy()));
        assert!(old.verifies(&target));
        assert_eq!(fs::read(&names).unwrap(), b"theirs");
    }

    #[test]
    fn a_new_arrival_during_publication_blocks_both_writes_without_losing_the_backup() {
        let root = Scratch::claim("jpeg-occupied");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let saved = seq.slides.first().unwrap().backup();
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if saved.exists() {
                    if target.exists() {
                        replace(&target);
                    } else {
                        fs::write(&target, b"theirs").unwrap();
                    }
                }
                false
            },
            &mut Vec::new(),
        );
        assert!(result.unwrap_err().contains(&*saved.to_string_lossy()));
        assert_eq!(fs::read(target).unwrap(), b"theirs");
        assert_eq!(fs::read(saved).unwrap(), b"before");
    }

    #[test]
    fn cleanup_preserves_a_replaced_backup_and_the_next_export_uses_a_free_folder() {
        let root = Scratch::claim("jpeg-cleanup");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let saved = seq.slides.first().unwrap().backup();
        let mut warnings = vec!["skipped".to_string()];
        seq.publish(
            &mut OriginalGuard::default(),
            || {
                if saved.exists() {
                    replace(&saved);
                }
                false
            },
            &mut warnings,
        )
        .unwrap();
        assert!(warnings.first().unwrap().contains(&*saved.to_string_lossy()), "{warnings:?}");
        assert_eq!(fs::read(&target).unwrap(), b"output");
        let mut retry = Sequence::new(&root.0).unwrap();
        retry.stage(target.clone(), b"retry").unwrap();
        retry.publish(&mut OriginalGuard::default(), || false, &mut Vec::new()).unwrap();
        assert_eq!(fs::read(saved).unwrap(), b"theirs");
        assert_eq!(fs::read(target).unwrap(), b"retry");
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_follows_a_renamed_staging_folder_and_keeps_its_successor() {
        let root = Scratch::claim("jpeg-moved");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let saved = seq.slides[0].backup();
        let dir = seq.dir.clone();
        let moved = root.0.join("moved");
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if !saved.exists() {
                    return false;
                }
                fs::rename(&dir, &moved).unwrap();
                fs::create_dir(&dir).unwrap();
                true
            },
            &mut Vec::new(),
        );
        assert_eq!(result.unwrap_err(), CANCELLED);
        assert_eq!(fs::read(target).unwrap(), b"before");
        assert!(dir.is_dir());
        assert!(!moved.exists());
    }

    #[cfg(unix)]
    #[test]
    fn blocked_rollback_reports_the_renamed_staging_folder() {
        let root = Scratch::claim("jpeg-moved-blocked");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let saved = seq.slides[0].backup();
        let dir = seq.dir.clone();
        let moved = root.0.join("moved");
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if !saved.exists() {
                    return false;
                }
                fs::rename(&dir, &moved).unwrap();
                fs::create_dir(&dir).unwrap();
                fs::write(&saved, b"unrelated").unwrap();
                if target.exists() {
                    replace(&target);
                } else {
                    fs::write(&target, b"theirs").unwrap();
                }
                true
            },
            &mut Vec::new(),
        );
        let error = result.unwrap_err();
        let recovery = moved.join(saved.file_name().unwrap());
        assert!(error.contains(&*recovery.to_string_lossy()) && !error.contains(&*saved.to_string_lossy()), "{error}");
        assert_eq!(fs::read(recovery).unwrap(), b"before");
        assert!(moved.join("slides.json").is_file());
        assert_eq!(fs::read(saved).unwrap(), b"unrelated");
        assert_eq!(fs::read(target).unwrap(), b"theirs");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_catalogued_dangling_link_cannot_be_replaced_by_a_slide() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_file as symlink;
        for indirect in [false, true] {
            let root = Scratch::claim("jpeg-link-entry");
            let target = root.0.join("Trip-001.jpg");
            let photo = root.0.join("photo.jpg");
            if let Err(e) = symlink("missing.jpg", &target) {
                lightcraft_testkit::skip!(System, "cannot create a symbolic link here ({e})");
                return;
            }
            symlink("Trip-001.jpg", &photo).unwrap();
            let mut guard = OriginalGuard::default();
            guard.add(if indirect { &photo } else { &target }, "original.jpg");
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"slide").unwrap();
            if !indirect {
                let second = root.0.join("Trip-002.jpg");
                fs::create_dir(&second).unwrap();
                seq.stage(second, b"blocked").unwrap();
            }
            let result = seq.publish(&mut guard, || false, &mut vec![]);
            assert_eq!(fs::read_link(&target).unwrap(), Path::new("missing.jpg"));
            assert!(result.unwrap_err().contains("original of original.jpg"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_inaccessible_catalogue_folder_cannot_hide_a_link_to_a_slide() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        for overwrite in [false, true] {
            let root = Scratch::claim("jpeg-hidden-link");
            let lib = root.0.join("lib");
            let photo = lib.join("sub/photo.jpg");
            fs::create_dir_all(lib.join("sub")).unwrap();
            let target = root.0.join("Trip-001.jpg");
            if overwrite {
                fs::write(&target, b"before").unwrap();
            }
            symlink(&target, &photo).unwrap();
            let mut guard = OriginalGuard::default();
            guard.add(&photo, "photo.jpg");
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"slide").unwrap();
            fs::set_permissions(&lib, fs::Permissions::from_mode(0o000)).unwrap();
            let denied = fs::symlink_metadata(&photo).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
            let result = seq.publish(&mut guard, || false, &mut vec![]);
            fs::set_permissions(&lib, fs::Permissions::from_mode(0o755)).unwrap();
            if !denied {
                lightcraft_testkit::skip!(System, "this filesystem permits access to files in a mode 000 folder");
                return;
            }
            assert_eq!(fs::read_to_string(&photo).ok(), overwrite.then(|| "before".to_owned()), "{result:?}");
            let error = result.unwrap_err();
            assert!(error.contains(&*lib.to_string_lossy()) && error.contains("Trip-001.jpg"), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_searchable_library_with_missing_files_still_allows_unrelated_slides() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = Scratch::claim("jpeg-searchable");
        let lib = root.0.join("lib");
        fs::create_dir(&lib).unwrap();
        let target = root.0.join("Trip-001.jpg");
        let photo = lib.join("photo.jpg");
        fs::write(&photo, b"photo").unwrap();
        symlink(&target, lib.join("uncatalogued.jpg")).unwrap();
        let mut guard = OriginalGuard::default();
        guard.add(&photo, "photo.jpg");
        guard.add(&lib.join("Trip-001.jpg"), "Trip-001.jpg");
        guard.add(&lib.join("offline/Trip-001.jpg"), "Trip-001.jpg");
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"slide").unwrap();
        fs::set_permissions(&lib, fs::Permissions::from_mode(0o111)).unwrap();
        let result = seq.publish(&mut guard, || false, &mut vec![]);
        fs::set_permissions(&lib, fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"slide");
        assert_eq!(fs::read(&photo).unwrap(), b"photo");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_catalogued_link_stops_publication_until_its_destination_is_known() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = Scratch::claim("jpeg-unreadable-link");
        let lib = root.0.join("lib");
        fs::create_dir(&lib).unwrap();
        let catalogued = lib.join("photo.jpg");
        let target = root.0.join("Trip-001.jpg");
        symlink(&target, &catalogued).unwrap();
        let mut guard = OriginalGuard::default();
        guard.add(&catalogued, "photo.jpg");
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"slide").unwrap();
        fs::set_permissions(&lib, fs::Permissions::from_mode(0o644)).unwrap();
        let denied = fs::read_link(&catalogued).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
        let listed = fs::read_dir(&lib).is_ok_and(|mut dir| dir.next().is_some());
        let result = seq.publish(&mut guard, || false, &mut vec![]);
        let existing = root.0.join("existing.jpg");
        fs::write(&existing, b"before").unwrap();
        let overwrite = guard.check_slideshow_removal(&existing);
        fs::set_permissions(&lib, fs::Permissions::from_mode(0o755)).unwrap();
        if !denied || !listed {
            lightcraft_testkit::skip!(System, "this filesystem cannot list a folder while denying access to the link");
            return;
        }
        assert!(!catalogued.exists() && !target.exists(), "{result:?}");
        let error = result.unwrap_err();
        assert!(error.contains("photo.jpg") && error.contains("Trip-001.jpg"), "{error}");
        assert!(overwrite.is_err());
        // A regular endpoint and a missing endpoint elsewhere do not block this name.
        let controls = Sequence::new(&root.0).unwrap();
        let staging = &controls.dir;
        let other = root.0.join("elsewhere.jpg");
        fs::remove_file(&catalogued).unwrap();
        symlink(&other, &catalogued).unwrap();
        guard.check_slideshow_target(&target, staging).unwrap();
        fs::write(&other, b"photo").unwrap();
        guard.check_slideshow_target(&target, staging).unwrap();
        fs::remove_file(&catalogued).unwrap();
        guard.check_slideshow_target(&target, staging).unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn retaining_previous_slides_does_not_exhaust_the_descriptor_limit() {
        use rustix::process::{Resource, getrlimit, setrlimit};

        // Lower only the child test process's soft limit.
        const CHILD: &str = "LIGHTCRAFT_TEST_JPEG_DESCRIPTOR_LIMIT";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["retaining_previous_slides_does_not_exhaust_the_descriptor_limit", "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            assert!(String::from_utf8_lossy(&output.stdout).contains(CHILD));
            return;
        }
        let mut limit = getrlimit(Resource::Nofile);
        limit.current = Some(limit.current.unwrap_or(64).min(64));
        setrlimit(Resource::Nofile, limit).unwrap();
        let root = Scratch::claim("jpeg-descriptors");
        let mut seq = Sequence::new(&root.0).unwrap();
        for i in 0..80 {
            let target = root.0.join(format!("{i}.jpg"));
            fs::write(&target, b"before").unwrap();
            seq.stage(target, b"output").unwrap();
        }
        let mut warnings = Vec::new();
        seq.publish(&mut OriginalGuard::default(), || false, &mut warnings).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(fs::read(root.0.join("79.jpg")).unwrap(), b"output");
        println!("{CHILD}");
    }

    #[cfg(unix)]
    #[test]
    fn a_later_failure_restores_an_edited_previous_slide_but_never_a_substitute() {
        for replaced in [false, true] {
            let root = Scratch::claim("jpeg-late-edit");
            let first = root.0.join("first.jpg");
            let blocked = root.0.join("second.jpg");
            fs::create_dir(&blocked).unwrap();
            fs::write(&first, b"before").unwrap();
            let held = fs::File::options().append(true).open(&first).unwrap();
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(first.clone(), b"output").unwrap();
            seq.stage(blocked, b"next").unwrap();
            let saved = seq.slides[0].backup();
            let result = seq.publish(
                &mut OriginalGuard::default(),
                || {
                    if saved.exists() && first.exists() {
                        (&held).write_all(b"-edit").unwrap();
                        if replaced {
                            replace(&saved);
                        }
                    }
                    false
                },
                &mut vec![],
            );
            let error = result.unwrap_err();
            assert!(error.contains("second.jpg"), "{error}");
            if replaced {
                assert!(error.contains(&*saved.to_string_lossy()), "{error}");
                assert_eq!(fs::read(&saved).unwrap(), b"theirs");
                assert_eq!(fs::read(&first).unwrap(), b"output");
            } else {
                assert_eq!(fs::read(&first).unwrap(), b"before-edit", "{error}");
                assert!(!saved.exists());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_library_link_cannot_adopt_the_first_slide_after_a_late_failure() {
        let root = Scratch::claim("jpeg-dangling");
        let first = root.0.join("Trip-001.jpg");
        let second = root.0.join("Trip-002.jpg");
        let link = root.0.join("photo.jpg");
        std::os::unix::fs::symlink(&first, &link).unwrap();
        fs::create_dir(&second).unwrap();
        let mut guard = OriginalGuard::default();
        guard.add(&link, "photo.jpg");
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(first.clone(), b"first").unwrap();
        seq.stage(second, b"second").unwrap();
        let error = seq.publish(&mut guard, || false, &mut vec![]).unwrap_err();
        assert!(error.contains("original of photo.jpg"), "{error}");
        assert!(!first.exists() && link.is_symlink() && !link.exists());
    }

    #[cfg(unix)]
    thread_local! {
        static REPLACE_AT_MOVE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(unix)]
    pub(super) fn replace_at_move(from: &Path) {
        REPLACE_AT_MOVE.with_borrow_mut(|slot| {
            if let Some(folder) = slot.as_deref()
                && from.extension().is_some_and(|ext| ext == "prev")
                && from.parent().and_then(Path::parent) == Some(folder)
            {
                fs::rename(folder, folder.with_file_name("original")).unwrap();
                fs::create_dir(folder).unwrap();
                fs::write(folder.join("keep"), b"theirs").unwrap();
                *slot = None;
                return;
            }
            if slot.as_deref() == Some(from) {
                let dir = from.parent().unwrap();
                fs::rename(dir, dir.with_file_name("relocated")).unwrap();
                fs::create_dir(dir).unwrap();
                fs::write(from, b"other").unwrap();
                *slot = None;
            }
        });
    }

    #[cfg(unix)]
    fn check_replaced_output(restore: bool) {
        use std::os::unix::fs::symlink;
        for links in [false, true] {
            let root = Scratch::claim("jpeg-split-target");
            let folder = root.0.join("out");
            let moved = root.0.join("moved");
            let target = folder.join("slide.jpg");
            let photo = root.0.join("photo.jpg");
            symlink(moved.join("slide.jpg"), &photo).unwrap();
            let mut guard = OriginalGuard::default();
            guard.add(&photo, "photo.jpg");
            let mut seq = Sequence::new(&folder).unwrap();
            seq.stage(target.clone(), b"output").unwrap();
            seq.save_names().unwrap();
            let slide = &mut seq.slides[0];
            let saved = slide.backup();
            LINKS_ONLY.set(links);
            if restore {
                fs::write(&target, b"before").unwrap();
                assert_eq!(slide.publish(&seq.staging, &mut guard, &|| saved.exists()).unwrap_err(), CANCELLED);
            }
            // Return the real private folder to the checked path. Its identity
            // alone cannot tell us whether the public directory also matches.
            assert!(seq.staging.matches(&seq.dir));
            fs::rename(&folder, &moved).unwrap();
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("keep"), b"theirs").unwrap();
            fs::rename(moved.join(seq.dir.file_name().unwrap()), &seq.dir).unwrap();
            assert!(seq.staging.matches_private(&seq.dir));
            let result =
                if restore { slide.undo(&seq.staging, &mut guard, &mut String::new()) } else { slide.publish(&seq.staging, &mut guard, &|| false) };
            LINKS_ONLY.set(false);
            let error = result.unwrap_err();
            assert!(!photo.exists(), "{error}: {:?}", fs::read_to_string(&photo));
            assert!(error.contains("slides.json") && seq.dir.join("slides.json").exists(), "{error}");
            assert!(!target.exists() && !moved.join("slide.jpg").exists());
            assert_eq!(fs::read(folder.join("keep")).unwrap(), b"theirs");
            if restore {
                assert_eq!(fs::read(&saved).unwrap(), b"before");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn publication_rejects_a_replaced_output_before_filling_a_reserved_name() {
        check_replaced_output(false);
    }

    #[cfg(unix)]
    #[test]
    fn restore_rejects_a_replaced_output_before_filling_a_reserved_name() {
        check_replaced_output(true);
    }

    #[cfg(unix)]
    #[test]
    fn rollback_never_gives_a_previous_slide_to_a_replacement_output_folder() {
        for links in [false, true] {
            let root = Scratch::claim("jpeg-parent");
            let folder = root.0.join("output");
            let target = folder.join("slide.jpg");
            let mut seq = Sequence::new(&folder).unwrap();
            fs::write(&target, b"before").unwrap();
            seq.stage(target.clone(), b"output").unwrap();
            let saved = seq.slides[0].backup();
            LINKS_ONLY.set(links);
            REPLACE_AT_MOVE.set(Some(folder.clone()));
            let error = seq.publish(&mut OriginalGuard::default(), || saved.exists(), &mut vec![]).unwrap_err();
            LINKS_ONLY.set(false);
            assert_eq!(fs::read(folder.join("keep")).unwrap(), b"theirs");
            assert!(!target.exists(), "{error}: {:?}", fs::read_to_string(&target));
            assert_eq!(fs::read(root.0.join("original/slide.jpg")).unwrap(), b"before");
        }
    }

    #[cfg(unix)]
    #[test]
    fn moves_use_the_open_staging_folder_even_after_the_last_check() {
        for links in [false, true] {
            for restore in [false, true] {
                let root = Scratch::claim("jpeg-staging-handle");
                let target = root.0.join("slide.jpg");
                let mut seq = Sequence::new(&root.0).unwrap();
                seq.stage(target.clone(), b"output").unwrap();
                let saved = seq.slides[0].backup();
                let slot = if restore {
                    fs::write(&target, b"before").unwrap();
                    saved.clone()
                } else {
                    seq.slides[0].part.part.clone()
                };
                LINKS_ONLY.set(links);
                REPLACE_AT_MOVE.set(Some(slot.clone()));
                let error = seq.publish(&mut OriginalGuard::default(), || saved.exists(), &mut vec![]).unwrap_err();
                LINKS_ONLY.set(false);
                assert_eq!(fs::read(&slot).unwrap(), b"other", "{error}");
                if restore {
                    assert_eq!(fs::read(&target).unwrap(), b"before", "{error}");
                } else {
                    assert!(!target.exists(), "{error}");
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_before_replacement_restores_writes_through_an_open_file_but_not_a_substitute() {
        for replaced in [false, true] {
            let root = Scratch::claim("jpeg-edited-backup");
            let target = root.0.join("slide.jpg");
            fs::write(&target, b"before").unwrap();
            let held = fs::File::options().append(true).open(&target).unwrap();
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"output").unwrap();
            let saved = seq.slides[0].backup();
            let result = seq.publish(
                &mut OriginalGuard::default(),
                || {
                    if !saved.exists() {
                        return false;
                    }
                    (&held).write_all(b"-edit").unwrap();
                    if replaced {
                        replace(&saved);
                    }
                    true
                },
                &mut vec![],
            );
            let error = result.unwrap_err();
            if replaced {
                assert!(error.contains(&*saved.to_string_lossy()), "{error}");
                assert!(!target.exists());
                assert_eq!(fs::read(&saved).unwrap(), b"theirs");
            } else {
                assert_eq!(error, CANCELLED);
                assert_eq!(fs::read(&target).unwrap(), b"before-edit");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn publication_never_uses_a_part_from_a_replacement_staging_folder() {
        let root = Scratch::claim("jpeg-moved-part");
        let target = root.0.join("slide.jpg");
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let dir = seq.dir.clone();
        let part = seq.slides[0].part.part.clone();
        let moved = root.0.join("moved");
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if dir.join("slides.json").exists() {
                    fs::rename(&dir, &moved).unwrap();
                    fs::create_dir(&dir).unwrap();
                    fs::write(&part, b"theirs").unwrap();
                }
                false
            },
            &mut Vec::new(),
        );
        assert!(result.is_err());
        assert!(!target.exists());
        assert_eq!(fs::read(part).unwrap(), b"theirs");
    }

    #[cfg(unix)]
    #[test]
    fn rollback_keeps_a_published_slide_when_a_hidden_link_could_have_adopted_it() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        for (previous, adopt) in [(false, true), (true, true), (true, false)] {
            let root = Scratch::claim("jpeg-hidden-adoption");
            let lib = root.0.join("lib");
            fs::create_dir(&lib).unwrap();
            let photo = lib.join("photo.jpg");
            let target = root.0.join("first.jpg");
            fs::write(&photo, b"photo").unwrap();
            if previous {
                fs::write(&target, b"before").unwrap();
            }
            let mut guard = OriginalGuard::default();
            guard.add(&photo, "photo.jpg");
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"published").unwrap();
            seq.stage(root.0.join("next.jpg"), b"next").unwrap();
            let saved = seq.slides[0].backup();
            let result = seq.publish(
                &mut guard,
                || {
                    if !fs::read(&target).is_ok_and(|bytes| bytes == b"published") {
                        return false;
                    }
                    if adopt {
                        fs::rename(&photo, lib.join("old.jpg")).unwrap();
                        symlink(&target, &photo).unwrap();
                    }
                    fs::set_permissions(&lib, fs::Permissions::from_mode(if adopt { 0o000 } else { 0o111 })).unwrap();
                    true
                },
                &mut vec![],
            );
            let denied = fs::symlink_metadata(&photo).is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
            fs::set_permissions(&lib, fs::Permissions::from_mode(0o755)).unwrap();
            let error = result.unwrap_err();
            if !adopt {
                assert_eq!(error, CANCELLED);
                assert_eq!(fs::read(&target).unwrap(), b"before");
                assert_eq!(fs::read(&photo).unwrap(), b"photo");
                continue;
            }
            assert_eq!(fs::read(&photo).unwrap(), b"published", "{error}");
            assert!(error.contains(&*target.to_string_lossy()), "{error}");
            if denied {
                assert!(error.contains(&*lib.to_string_lossy()), "{error}");
            }
            if previous {
                assert_eq!(fs::read(&saved).unwrap(), b"before");
                assert!(saved.with_file_name("slides.json").exists() && error.contains(&*saved.to_string_lossy()), "{error}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn neither_publication_nor_restore_fills_a_newly_reserved_name() {
        use std::os::unix::fs::symlink;
        for (published, cancel) in [(false, true), (true, true), (false, false)] {
            let root = Scratch::claim("jpeg-reserved-again");
            let target = root.0.join("first.jpg");
            let photo = root.0.join("photo.jpg");
            fs::write(&target, b"before").unwrap();
            symlink("other.jpg", &photo).unwrap();
            let mut guard = OriginalGuard::default();
            guard.add(&photo, "photo.jpg");
            let mut seq = Sequence::new(&root.0).unwrap();
            seq.stage(target.clone(), b"published").unwrap();
            seq.stage(root.0.join("next.jpg"), b"next").unwrap();
            let saved = seq.slides[0].backup();
            let result = seq.publish(
                &mut guard,
                || {
                    if !saved.exists() || target.exists() != published {
                        return false;
                    }
                    if published {
                        fs::remove_file(&target).unwrap();
                    }
                    fs::remove_file(&photo).unwrap();
                    symlink(&target, &photo).unwrap();
                    cancel
                },
                &mut vec![],
            );
            let error = result.unwrap_err();
            assert!(photo.is_symlink() && !photo.exists() && !target.exists(), "{error}");
            assert_eq!(fs::read(&saved).unwrap(), b"before");
            assert!(error.contains("original of photo.jpg") && error.contains(&*saved.to_string_lossy()), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn rollback_leaves_recovery_outside_the_export_folder_untouched() {
        let root = Scratch::claim("jpeg-moved-away");
        let folder = root.0.join("export");
        let target = folder.join("slide.jpg");
        let mut seq = Sequence::new(&folder).unwrap();
        let new = folder.join("new.jpg");
        let planned = folder.join("planned.jpg");
        seq.stage(new.clone(), b"published").unwrap();
        fs::write(&target, b"before").unwrap();
        seq.stage(target, b"output").unwrap();
        seq.stage(planned.clone(), b"planned").unwrap();
        let saved = seq.slides[1].backup();
        let dir = seq.dir.clone();
        let moved = root.0.join("elsewhere");
        let result = seq.publish(
            &mut OriginalGuard::default(),
            || {
                if !saved.exists() {
                    return false;
                }
                fs::rename(&dir, &moved).unwrap();
                std::os::unix::fs::symlink(&moved, &dir).unwrap();
                true
            },
            &mut Vec::new(),
        );
        let error = result.unwrap_err();
        assert_eq!(fs::read(&new).unwrap(), b"published");
        assert!(error.contains(CANCELLED) && error.contains(&*new.to_string_lossy()) && !error.contains(&*planned.to_string_lossy()), "{error}");
        assert!(error.contains("slides.json") && !error.contains(&*saved.to_string_lossy()), "{error}");
        assert!(error.contains(&*saved.file_name().unwrap().to_string_lossy()), "{error}");
        assert!(dir.is_symlink());
        assert_eq!(fs::read(moved.join(saved.file_name().unwrap())).unwrap(), b"before");
        assert!(moved.join("slides.json").is_file());
    }

    #[cfg(windows)]
    #[test]
    fn staging_handle_blocks_rename_until_cleanup() {
        let root = Scratch::claim("jpeg-held");
        let seq = Sequence::new(&root.0).unwrap();
        let dir = seq.dir.clone();
        assert!(fs::rename(&dir, root.0.join("moved")).is_err());
        drop(seq);
        assert!(!dir.exists());
    }
}
