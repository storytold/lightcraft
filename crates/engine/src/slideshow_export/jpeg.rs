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

/// Only capability errors allow a fallback. Permission and I/O errors stop the export.
fn native_move(a: &Path, b: &Path, swap: bool) -> io::Result<bool> {
    #[cfg(all(test, not(windows)))]
    if LINKS_ONLY.get() {
        return Ok(false);
    }
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;
        let flags = if swap { RenameFlags::EXCHANGE } else { RenameFlags::NOREPLACE };
        match renameat_with(CWD, a, CWD, b, flags) {
            Ok(()) => Ok(true),
            Err(e) if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&e) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    #[cfg(windows)]
    {
        if swap {
            return Ok(false);
        }
        lightcraft_catalog::safe_file::rename_exclusive(a, b).map(|()| true)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "android", target_vendor = "apple")))]
    {
        let _ = (a, b, swap);
        Ok(false)
    }
}

fn exchange(a: &Path, b: &Path) -> io::Result<bool> {
    native_move(a, b, true)
}

fn link_entry(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(all(test, not(windows)))]
    if DENY_LINK.with_borrow(|mark| mark.as_ref().is_some_and(|m| m.verifies(from))) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // Link a symlink itself, including when its relative destination is missing in staging.
    #[cfg(unix)]
    let result = {
        use rustix::fs::{AtFlags, CWD, linkat};
        linkat(CWD, from, CWD, to, AtFlags::empty()).map_err(io::Error::from)
    };
    #[cfg(not(unix))]
    let result = fs::hard_link(from, to);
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
fn from_staging(from: &Path, to: &Path, linked: impl FnOnce()) -> io::Result<()> {
    if native_move(from, to, false)? {
        return Ok(());
    }
    link_entry(from, to)?;
    linked();
    #[cfg(all(test, not(windows)))]
    if from.parent() != to.parent() && FAIL_UNLINK.replace(false) {
        return Err(io::Error::other("private unlink failed"));
    }
    fs::remove_file(from)
}

/// Take a public name in one rename, even on a volume without NOREPLACE.
/// Only our own empty reservation inside the private directory may be replaced.
fn into_staging(path: &Path, slot: &Path) -> io::Result<()> {
    if native_move(path, slot, false)? {
        return Ok(());
    }
    let reservation = fs::File::create_new(slot)?;
    let reserved = || safe_file::names_handle(slot, &reservation);
    if !reserved() {
        return Err(io::Error::other(format!("{} changed during export", slot.display())));
    }
    fs::rename(path, slot).inspect_err(|_| {
        if reserved() {
            let _ = fs::remove_file(slot);
        }
    })
}

/// A swap can displace an unexpected entry, even a directory on Linux. Return
/// that entry to its name while both sides still match the completed swap.
fn checked_exchange(
    slot: &Path,
    incoming: &FileMark,
    target: &Path,
    expected: &FileMark,
    swap: impl Fn(&Path, &Path) -> io::Result<bool>,
) -> Result<bool, String> {
    let changed = || format!("{} or {} changed during export", target.display(), slot.display());
    if !incoming.verifies(slot) || !expected.verifies(target) || !is_slide_entry(target) {
        return Err(changed());
    }
    if !swap(slot, target).map_err(|e| format!("{}: {e}", target.display()))? {
        return Ok(false);
    }
    if expected.verifies(slot) && is_slide_entry(slot) && incoming.verifies(target) {
        return Ok(true);
    }
    if let Ok(displaced) = identify(slot)
        && incoming.verifies(target)
        && displaced.verifies(slot)
    {
        return_displaced(slot, target, incoming)?;
        if displaced.verifies(target) && incoming.verifies(slot) {
            return Err(format!("{} changed during export", target.display()));
        }
    }
    Err(changed())
}

/// A second exchange could strand a newer arrival in the recovery slot.
/// Take and verify the provisional file, then restore only into a free name.
fn return_displaced(slot: &Path, target: &Path, incoming: &FileMark) -> Result<(), String> {
    let held = slot.with_extension("return");
    take(target, &held, incoming).map_err(|e| format!("{} or {} changed during export: {e}", target.display(), slot.display()))?;
    move_entry(slot, target).map_err(|e| format!("{e}, provisional file: {}", held.display()))?;
    move_entry(&held, slot).map(|_| ())
}

fn is_slide_entry(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() || m.is_symlink())
}

/// Report whether a hard link was needed instead of an exclusive rename.
fn move_entry(from: &Path, to: &Path) -> Result<bool, String> {
    let mut linked = false;
    from_staging(from, to, || linked = true).map_err(|e| format!("{} to {}: {e}", from.display(), to.display()))?;
    Ok(linked)
}

/// We may be allowed to link our own JPEG but not another user's file.
/// Probe the actual entry before taking it away from its public name.
#[cfg(unix)]
fn check_restore_link(target: &Path, slot: &Path, old: &FileMark) -> Result<(), String> {
    if !old.verifies(target) {
        return Err(format!("{} changed during export", target.display()));
    }
    link_entry(target, slot).map_err(|e| format!("{} to {}: {e}", target.display(), slot.display()))?;
    if !old.verifies(slot) {
        return Err(format!("{} or {} changed during export", target.display(), slot.display()));
    }
    fs::remove_file(slot).map_err(|e| format!("{}: {e}", slot.display()))
}

fn identify(path: &Path) -> Result<FileMark, String> {
    FileMark::of(path).filter(|m| m.verifies(path)).ok_or_else(|| format!("cannot identify {}", path.display()))
}

/// Leave known replacements in place. Check again after moving in case a writer
/// got there in between, and give their entry back without replacing anything.
fn take(path: &Path, slot: &Path, expected: &FileMark) -> io::Result<()> {
    if !expected.verifies(path) {
        fs::symlink_metadata(path)?; // Preserve NotFound so undo can restore a missing slide.
        return Err(io::Error::other("file changed during export"));
    }
    into_staging(path, slot)?;
    if expected.verifies(slot) && is_slide_entry(slot) {
        return Ok(());
    }
    move_entry(slot, path).map_err(io::Error::other)?;
    Err(io::Error::other("file changed during export"))
}

struct Slide {
    number: usize,
    // A hard link publishes the JPEG even if its private name still needs cleanup.
    linked: bool,
    part: PartFile,
    output: FileMark,
    previous: Option<FileMark>,
}

impl Slide {
    fn backup(&self) -> PathBuf {
        // A crash can leave either side of an exchange here. Record the new
        // JPEG's inode in the name before swapping, including during undo.
        #[cfg(unix)]
        let ext = format!("swap-{}", self.output.inode);
        #[cfg(not(unix))]
        let ext = "prev";
        self.part.part.with_file_name(format!("{:03}.{ext}", self.number))
    }

    fn publish(&mut self, guard: &mut OriginalGuard, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
        if cancelled() {
            return Err(CANCELLED.into());
        }
        let target = &self.part.target;
        match fs::symlink_metadata(target) {
            Ok(m) if m.is_file() || m.is_symlink() => {
                let old = identify(target)?;
                guard.check_slideshow_commit(target)?;
                let backup = self.backup();
                #[cfg(unix)]
                {
                    // Also establish that we can publish exclusively before taking the previous file.
                    move_entry(&self.part.part, &backup)?;
                    let staging = std::mem::replace(&mut self.part.part, backup.clone());
                    match checked_exchange(&backup, &self.output, target, &old, exchange) {
                        Ok(true) => self.part.done = true,
                        Ok(false) => {
                            let linked = move_entry(&backup, &staging)?;
                            self.part.part = staging;
                            if linked {
                                check_restore_link(target, &backup, &old)?;
                            }
                        }
                        Err(e) => {
                            // Drop may remove our JPEG, never an unidentified recovery entry.
                            if !self.output.verifies(&backup) {
                                self.part.done = true;
                                self.previous = Some(old);
                            }
                            return Err(e);
                        }
                    }
                }
                if !self.part.done {
                    take(target, &backup, &old).map_err(|e| format!("{}: {e}", target.display()))?;
                }
                self.previous = Some(old);
            }
            Ok(_) => return Err(format!("{} is not a file", target.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", target.display())),
        }
        if cancelled() {
            return Err(CANCELLED.into());
        }
        if !self.part.done {
            from_staging(&self.part.part, target, || self.linked = true)
                .map_err(|e| format!("{} to {}: {e}", self.part.part.display(), target.display()))?;
            self.part.done = true;
        } else if !self.output.verifies(target) {
            return Err(format!("{} changed during export", target.display()));
        }
        Ok(())
    }

    fn undo(&mut self, guard: &mut OriginalGuard) -> Result<(), String> {
        let target = &self.part.target;
        if let Some(old) = &self.previous
            && !old.verifies(&self.backup())
        {
            return Err(format!("{} changed during export", self.backup().display()));
        }
        let mut cleanup = Ok(());
        if self.part.done || self.linked {
            guard.check_slideshow_commit(target)?;
            if let Some(old) = &self.previous
                && self.output.verifies(target)
                && checked_exchange(&self.backup(), old, target, &self.output, exchange)?
            {
                self.previous = None;
                return Self::discard(&self.backup(), &self.output);
            }
            let slot = self.backup().with_extension("part");
            match take(target, &slot, &self.output) {
                Ok(()) => cleanup = Self::discard(&slot, &self.output),
                // A missing output is already gone. Still restore the old file exclusively.
                Err(e) => {
                    let missing = |err: io::Error| err.kind() == io::ErrorKind::NotFound;
                    if e.kind() != io::ErrorKind::NotFound || !fs::symlink_metadata(target).is_err_and(missing) {
                        return Err(format!("{}: {e}", target.display()));
                    }
                }
            }
        }
        if let Some(old) = &self.previous {
            let backup = self.backup();
            if !old.verifies(&backup) {
                return Err(format!("{} changed during export", backup.display()));
            }
            move_entry(&backup, target)?;
            self.previous = None;
        }
        cleanup
    }

    fn discard(path: &Path, mark: &FileMark) -> Result<(), String> {
        let slot = path.with_extension("discard");
        take(path, &slot, mark).map_err(|e| format!("{}: {e}", path.display()))?;
        #[cfg(windows)]
        let result = mark.discard_verified(&slot);
        #[cfg(not(windows))]
        let result = fs::remove_file(&slot);
        result.map_err(|e| format!("{}: {e}", slot.display()))
    }
}

pub(super) struct Sequence {
    dir: PathBuf,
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
                Ok(()) => return Ok(Self { dir, slides: Vec::new(), names: None }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            }
        }
        Err(format!("{}: no free slideshow folder", folder.display()))
    }

    pub(super) fn len(&self) -> usize {
        self.slides.len()
    }

    pub(super) fn stage(&mut self, target: PathBuf, bytes: &[u8]) -> Result<(), String> {
        let name = target.file_name().ok_or_else(|| format!("{}: not a file name", target.display()))?;
        let path = self.dir.join(name).with_extension("jpg.part");
        let mut file = fs::File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let part = PartFile { part: path, target, done: false };
        file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|e| format!("{}: {e}", part.part.display()))?;
        drop(file);
        let output = identify(&part.part)?;
        self.slides.push(Slide { number: self.slides.len() + 1, linked: false, part, output, previous: None });
        Ok(())
    }

    // Numbered slots keep backup names short. Save their exact basenames before
    // the first move, even when skipped slides changed the final count.
    fn save_names(&mut self) -> Result<(), String> {
        let path = self.dir.join("slides.json");
        let names = self.slides.iter().map(|s| s.part.target.file_name()?.to_str()).collect::<Option<Vec<_>>>().ok_or("invalid slide name")?;
        let bytes = serde_json::to_vec_pretty(&names).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut file = fs::File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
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
            guard.check(&slide.part.target)?;
        }
        self.save_names()?;
        let result = self.slides.iter_mut().try_for_each(|slide| slide.publish(guard, &cancelled));
        if let Err(mut error) = result {
            for slide in self.slides.iter_mut().rev() {
                if let Err(e) = slide.undo(guard) {
                    error.push_str(&format!("\nCould not undo {}: {e}", slide.part.target.display()));
                    if slide.previous.is_some() {
                        error.push_str(&format!(", previous file: {}", slide.backup().display()));
                    }
                }
            }
            return Err(error);
        }
        for slide in &self.slides {
            if let Some(old) = &slide.previous
                && let Err(e) = Slide::discard(&slide.backup(), old)
            {
                warnings.insert(0, format!("Could not remove slideshow backup: {e}"));
            }
        }
        Ok(self.slides.iter().map(|s| s.part.target.to_string_lossy().into_owned()).collect())
    }
}

impl Drop for Sequence {
    fn drop(&mut self) {
        for slide in &mut self.slides {
            if !slide.part.done && !slide.output.verifies(&slide.part.part) {
                slide.part.done = true;
            }
        }
        self.slides.clear();
        // Any leftover, including an unexpected exchange result, may need the map.
        let path = self.dir.join("slides.json");
        if let Some((file, mark)) = self.names.take()
            && fs::read_dir(&self.dir).is_ok_and(|mut entries| entries.all(|entry| entry.is_ok_and(|e| e.path() == path)))
            && mark.verifies(&path)
            && safe_file::names_handle(&path, &file)
        {
            #[cfg(windows)]
            let _ = safe_file::discard_open_output(&file);
            #[cfg(not(windows))]
            let _ = Slide::discard(&path, &mark);
        }
        // Keep any recovery files, including entries put here by another writer.
        let _ = fs::remove_dir(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trash::Scratch;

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
        LINKS_ONLY.set(true);
        fs::write(&slot, b"occupied").unwrap();
        assert_eq!(take(&target, &slot, &old).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&slot).unwrap(), b"occupied");
        assert!(old.verifies(&target));
        fs::remove_file(&slot).unwrap();
        replace(&target);
        assert!(take(&target, &slot, &old).is_err());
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
        slide.publish(&mut guard, &|| false).unwrap();
        let slot = slide.backup().with_extension("discard");
        fs::write(&slot, b"theirs").unwrap();
        assert!(slide.undo(&mut guard).is_err());
        drop(seq);
        assert_eq!(fs::read(&target).unwrap(), b"before");
        assert_eq!(fs::read(&slot).unwrap(), b"theirs");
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
    fn exchange_puts_a_concurrent_replacement_back_and_keeps_the_staged_jpeg() {
        let root = Scratch::claim("jpeg-displaced");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let mut seq = Sequence::new(&root.0).unwrap();
        seq.stage(target.clone(), b"output").unwrap();
        let slide = &seq.slides[0];
        let old = identify(&target).unwrap();
        let first = std::cell::Cell::new(true);
        let result = checked_exchange(&slide.part.part, &slide.output, &target, &old, |a, b| {
            if first.replace(false) {
                replace(b);
            }
            exchange(a, b)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(target).unwrap(), b"theirs");
        assert!(slide.output.verifies(&slide.part.part));
    }

    #[test]
    fn correcting_a_displacement_preserves_a_second_arrival_and_the_displaced_entry() {
        let root = Scratch::claim("jpeg-successor");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"output").unwrap();
        let incoming = identify(&target).unwrap();
        let slot = root.0.join("slide.swap");
        fs::write(&slot, b"displaced").unwrap();
        replace(&target);
        let error = return_displaced(&slot, &target, &incoming).unwrap_err();
        assert!(error.contains(&*slot.to_string_lossy()) && error.contains(&*target.to_string_lossy()));
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
        assert_eq!(fs::read(&slot).unwrap(), b"displaced");
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exchange_gives_back_a_directory_that_arrived_after_the_file_check() {
        let root = Scratch::claim("jpeg-folder");
        let target = root.0.join("slide.jpg");
        fs::write(&target, b"before").unwrap();
        let old = identify(&target).unwrap();
        let slot = root.0.join("slide.swap");
        fs::write(&slot, b"output").unwrap();
        let output = identify(&slot).unwrap();
        let first = std::cell::Cell::new(true);
        let result = checked_exchange(&slot, &output, &target, &old, |a, b| {
            if first.replace(false) {
                fs::remove_file(b)?;
                fs::create_dir(b)?;
                fs::write(b.join("keep"), b"theirs")?;
            }
            exchange(a, b)
        });
        assert!(result.is_err());
        assert_eq!(fs::read(target.join("keep")).unwrap(), b"theirs");
        assert!(output.verifies(&slot));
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
                #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
                assert_eq!(fs::read(&last).unwrap(), b"last");
                #[cfg(windows)]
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
        slide.publish(&mut guard, &|| false).unwrap();
        replace(&target);
        let theirs = identify(&target).unwrap();
        LINKS_ONLY.set(true);
        DENY_LINK.set(Some(theirs.clone()));
        let result = slide.undo(&mut guard);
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
}
