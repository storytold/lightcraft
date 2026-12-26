//! Stage a sequence in a folder owned by this export. Save the actual directory entries
//! (including their access controls), and never replace a file to put another one back.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::{CANCELLED, OriginalGuard, PartFile};
use crate::trash::FileMark;

#[cfg(windows)]
use lightcraft_catalog::safe_file::rename_exclusive;

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn rename_exclusive(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

fn move_entry(from: &Path, to: &Path) -> Result<(), String> {
    rename_exclusive(from, to).map_err(|e| format!("{} to {}: {e}", from.display(), to.display()))
}

fn identify(path: &Path) -> Result<FileMark, String> {
    FileMark::of(path).filter(|m| m.verifies(path)).ok_or_else(|| format!("cannot identify {}", path.display()))
}

/// Move first, then verify the entry actually taken. If another writer got there first,
/// give their entry back without replacing anything, or report both locations.
fn take(path: &Path, slot: &Path, expected: &FileMark) -> io::Result<()> {
    rename_exclusive(path, slot)?;
    if expected.verifies(slot) {
        return Ok(());
    }
    move_entry(slot, path).map_err(io::Error::other)?;
    Err(io::Error::other("file changed during export"))
}

struct Slide {
    part: PartFile,
    output: FileMark,
    previous: Option<FileMark>,
}

impl Slide {
    fn backup(&self) -> PathBuf {
        self.part.part.with_extension("prev")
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
                #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
                {
                    use rustix::fs::{CWD, RenameFlags, renameat_with};
                    // Move only the staged JPEG first. The swap keeps the public name
                    // occupied and puts the actual previous entry in the recovery slot.
                    move_entry(&self.part.part, &backup)?;
                    self.part.part = backup;
                    renameat_with(CWD, &self.part.part, CWD, target, RenameFlags::EXCHANGE).map_err(|e| format!("{}: {e}", target.display()))?;
                    self.part.done = true;
                    let unchanged = old.verifies(&self.part.part);
                    self.previous = Some(old);
                    if !unchanged {
                        return Err(format!("{} changed during export", target.display()));
                    }
                }
                #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
                {
                    take(target, &backup, &old).map_err(|e| format!("{}: {e}", target.display()))?;
                    self.previous = Some(old);
                }
            }
            Ok(_) => return Err(format!("{} is not a file", target.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", target.display())),
        }
        if cancelled() {
            return Err(CANCELLED.into());
        }
        if !self.part.done {
            move_entry(&self.part.part, target)?;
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
        if self.part.done {
            guard.check_slideshow_commit(target)?;
            let slot = self.part.part.with_extension("part");
            match take(target, &slot, &self.output) {
                Ok(()) => {
                    self.part.part = slot;
                    self.part.done = false;
                }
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
        }
        Ok(())
    }

    fn discard(path: &Path, mark: &FileMark) -> Result<(), String> {
        let slot = path.with_extension("discard");
        take(path, &slot, mark).map_err(|e| format!("{}: {e}", path.display()))?;
        #[cfg(windows)]
        {
            use lightcraft_catalog::safe_file::{discard_open_output, open_regular};
            let file = open_regular(&slot, fs::OpenOptions::new().read(true))
                .map_err(|e| format!("{}: {e}", slot.display()))?
                .filter(|file| mark.verifies_handle(file) && mark.verifies(&slot))
                .ok_or_else(|| format!("{} changed during export", slot.display()))?;
            discard_open_output(&file).map_err(|e| format!("{}: {e}", slot.display()))
        }
        #[cfg(not(windows))]
        fs::remove_file(&slot).map_err(|e| format!("{}: {e}", slot.display()))
    }
}

pub(super) struct Sequence {
    dir: PathBuf,
    slides: Vec<Slide>,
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
                Ok(()) => return Ok(Self { dir, slides: Vec::new() }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            }
        }
        Err(format!("{}: no free slideshow folder", folder.display()))
    }

    pub(super) fn len(&self) -> usize {
        self.slides.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.slides.is_empty()
    }

    pub(super) fn stage(&mut self, target: PathBuf, bytes: &[u8]) -> Result<(), String> {
        let name = target.file_name().ok_or_else(|| format!("{}: not a file name", target.display()))?;
        let path = self.dir.join(name).with_extension("jpg.part");
        let mut file = fs::File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let part = PartFile { part: path, target, done: false };
        file.write_all(bytes).and_then(|()| file.sync_all()).map_err(|e| format!("{}: {e}", part.part.display()))?;
        drop(file);
        let output = identify(&part.part)?;
        self.slides.push(Slide { part, output, previous: None });
        Ok(())
    }

    pub(super) fn publish(
        mut self,
        guard: &mut OriginalGuard,
        cancelled: impl Fn() -> bool,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<String>, String> {
        for slide in &self.slides {
            if cancelled() {
                return Err(CANCELLED.into());
            }
            guard.check(&slide.part.target)?;
        }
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
        self.slides.clear();
        // Keep any recovery files, including entries put here by another writer.
        let _ = fs::remove_dir(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trash::Scratch;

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
        assert_eq!(fs::read(saved).unwrap(), b"before");
        assert_eq!(fs::read(first).unwrap(), b"theirs");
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
