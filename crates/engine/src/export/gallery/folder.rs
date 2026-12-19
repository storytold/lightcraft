//! Keep the newly reserved directory open until the last page is published.
//! A canonical path alone can't distinguish two directories with the same name.

use std::fs::{self, File};
use std::io;
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};

pub(super) struct Folder {
    pub(super) path: PathBuf,
    handle: File,
}

impl Folder {
    pub(super) fn create(path: &Path) -> io::Result<Self> {
        let handle = reserve(path)?;
        let folder = Self { path: path.to_owned(), handle };
        folder.check()?;
        Ok(folder)
    }

    fn check(&self) -> io::Result<()> {
        if fs::canonicalize(&self.path)? != self.path || !same_directory(&self.handle, &self.path)? {
            return Err(io::Error::other("the destination folder changed during gallery export"));
        }
        Ok(())
    }

    pub(super) fn write(&self, name: &str, data: &[u8]) -> Result<(), String> {
        if Path::new(name).file_name() != Some(std::ffi::OsStr::new(name)) {
            return Err("invalid gallery file name".into());
        }
        let path = self.path.join(name);
        let write = || {
            self.check()?;
            #[cfg(unix)]
            self.write_at(name, data)?;
            #[cfg(windows)]
            self.write_named(&path, data)?;
            #[cfg(not(any(unix, windows)))]
            lightcraft_catalog::safe_file::write_new(&path, data)?;
            self.check()
        };
        write().map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Resolve every name relative to the held directory, even if a parent is
    /// moved during a write. As in safe_file::write_new, verify a synced temporary
    /// file and publish it without replacing a competing file.
    #[cfg(unix)]
    fn write_at(&self, name: &str, data: &[u8]) -> io::Result<()> {
        use rustix::fs::{AtFlags, Mode, OFlags, fstat, linkat, openat, statat, unlinkat};

        let dir = &self.handle;
        let temp = format!(".{name}.tmp");
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut file = File::from(openat(dir, temp.as_str(), flags, Mode::from_bits_truncate(0o666))?);
        let held = fstat(&file)?;
        let ours = || statat(dir, temp.as_str(), AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| (s.st_dev, s.st_ino) == (held.st_dev, held.st_ino));
        let mut publish = || -> io::Result<()> {
            write_verified(&mut file, data)?;
            self.check()?;
            if !ours() {
                return Err(io::Error::other("gallery file changed during export"));
            }
            // Some removable volumes do not support hard links.
            #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
            {
                use rustix::fs::{RenameFlags, renameat_with};
                use rustix::io::Errno;
                match renameat_with(dir, temp.as_str(), dir, name, RenameFlags::NOREPLACE) {
                    Ok(()) => return Ok(()),
                    Err(e) if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP].contains(&e) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(linkat(dir, temp.as_str(), dir, name, AtFlags::empty())?)
        };
        let result = publish();
        if ours() {
            let _ = unlinkat(dir, temp.as_str(), AtFlags::empty());
        }
        let _ = dir.sync_all();
        result
    }

    /// An empty index would identify a partial gallery as finished. Publish the
    /// verified file by a no-replace move even on Windows volumes without hard links.
    #[cfg(any(windows, all(unix, test)))]
    fn write_named(&self, path: &Path, data: &[u8]) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.path)?;
        write_verified(file.as_file_mut(), data)?;
        self.check()?;
        file.persist_noclobber(path).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(any(unix, windows))]
fn write_verified(file: &mut File, data: &[u8]) -> io::Result<()> {
    use std::io::{Read, Seek, Write};
    file.write_all(data)?;
    file.sync_all()?;
    file.rewind()?;
    let mut buf = vec![0; data.len().clamp(1, 64 * 1024)];
    for chunk in data.chunks(buf.len()) {
        file.read_exact(&mut buf[..chunk.len()])?;
        if &buf[..chunk.len()] != chunk {
            return Err(io::Error::other("gallery file failed read-back verification"));
        }
    }
    if file.metadata()?.len() != data.len() as u64 {
        return Err(io::Error::other("gallery file changed during export"));
    }
    Ok(())
}

/// Hold the new directory before the no-replace move reserves the destination.
#[cfg(unix)]
fn reserve(path: &Path) -> io::Result<File> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    claim(stage(parent)?, path)
}

#[cfg(unix)]
fn stage(parent: &Path) -> io::Result<tempfile::NamedTempFile<File>> {
    // Keep ownership of cleanup. A replacement at the staging name is not ours.
    tempfile::Builder::new().prefix(".gallery-").rand_bytes(16).disable_cleanup(true).make_in(parent, staging_directory)
}

#[cfg(unix)]
fn claim(staging: tempfile::NamedTempFile<File>, path: &Path) -> io::Result<File> {
    let empty = || fs::read_dir(staging.path()).map(|mut entries| entries.next().is_none());
    if !same_directory(staging.as_file(), staging.path())? || !empty().inspect_err(|_| retire_failed(&staging))? {
        return Err(io::Error::other("the staging folder changed during gallery export"));
    }
    publish_checked(staging, path)
}

#[cfg(unix)]
fn publish_checked(staging: tempfile::NamedTempFile<File>, path: &Path) -> io::Result<File> {
    // Always publish through the held staging directory. Its public name may move.
    let result = publish_child(staging.as_file(), path);
    if same_directory(staging.as_file(), staging.path()).unwrap_or(false) {
        match &result {
            Ok(gallery) => retire(&staging, gallery.as_fd(), Path::new(".staging"))?,
            Err(_) => retire_failed(&staging),
        }
    }
    result
}

/// Without a gallery, use a private or sticky system temp directory. If it's
/// unavailable or on another volume, keep the stage and the original error.
#[cfg(unix)]
fn retire_failed(staging: &tempfile::NamedTempFile<File>) {
    use std::os::unix::fs::MetadataExt;
    let temp = std::env::temp_dir();
    let (Some(name), Ok(meta)) = (staging.path().file_name(), temp.symlink_metadata()) else { return };
    let private = meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o022 == 0;
    let sticky = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
    if temp.is_absolute() && meta.is_dir() && (private || sticky) {
        let _ = retire(staging, rustix::fs::CWD, &temp.join(name).with_extension("cleanup"));
    }
}

/// Never rmdir the public staging name. Move it without overwriting anything,
/// then identify it again. Restore a replacement or a nonempty directory intact.
#[cfg(unix)]
fn retire(staging: &tempfile::NamedTempFile<File>, dir: BorrowedFd<'_>, name: &Path) -> io::Result<()> {
    use rustix::fs::{AtFlags, CWD, fstat, unlinkat};
    let held = fstat(staging.as_file())?;
    move_exclusive(CWD, staging.path(), dir, name)?;
    if matches_at(dir, name, &held) && unlinkat(dir, name, AtFlags::REMOVEDIR).is_ok() {
        return Ok(());
    }
    move_exclusive(dir, name, CWD, staging.path())?;
    Err(io::Error::other("the staging folder changed during gallery export"))
}

#[cfg(unix)]
fn matches_at(dir: BorrowedFd<'_>, name: &Path, expected: &rustix::fs::Stat) -> bool {
    use rustix::fs::{AtFlags, statat};
    statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| (s.st_dev, s.st_ino) == (expected.st_dev, expected.st_ino))
}

#[cfg(unix)]
fn publish_child(parent: &File, path: &Path) -> io::Result<File> {
    use rustix::fs::{CWD, Mode, OFlags, fstat, openat};
    new_child(parent, |name, created| {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let handle = File::from(openat(parent, name, flags, Mode::empty())?);
        let held = fstat(&handle)?;
        if (held.st_dev, held.st_ino) != (created.st_dev, created.st_ino) {
            return Err(io::Error::other("the staged gallery changed before publication"));
        }
        move_exclusive(parent.as_fd(), name, CWD, path)?;
        Ok(handle)
    })
}

#[cfg(unix)]
fn new_child(parent: &File, publish: impl FnOnce(&Path, &rustix::fs::Stat) -> io::Result<File>) -> io::Result<File> {
    use rustix::fs::{AtFlags, Mode, mkdirat, statat, unlinkat};
    let name = Path::new("gallery");
    mkdirat(parent, name, Mode::RWXU)?;
    // Record the identity without opening another descriptor. Even a failed
    // open or fstat can then roll back just this empty child of the private stage.
    let created = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let result = publish(name, &created);
    if result.is_err() && matches_at(parent.as_fd(), name, &created) {
        let _ = unlinkat(parent, name, AtFlags::REMOVEDIR);
    }
    result
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn move_exclusive(src: BorrowedFd<'_>, entry: &Path, dst: BorrowedFd<'_>, path: &Path) -> io::Result<()> {
    use rustix::fs::{RenameFlags, renameat_with};
    Ok(renameat_with(src, entry, dst, path, RenameFlags::NOREPLACE)?)
}

#[cfg(target_os = "freebsd")]
fn move_exclusive(src: BorrowedFd<'_>, entry: &Path, dst: BorrowedFd<'_>, path: &Path) -> io::Result<()> {
    lightcraft_sysmem::freebsd::rename_noreplace(src, entry, dst, path)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_vendor = "apple", target_os = "freebsd"))))]
fn move_exclusive(_: BorrowedFd<'_>, _: &Path, _: BorrowedFd<'_>, _: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "this platform has no supported exclusive gallery directory move"))
}

#[cfg(windows)]
fn reserve(path: &Path) -> io::Result<File> {
    let parent = open_directory(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    if !parent.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    lightcraft_sysmem::windows::create_directory(&parent, path.file_name().ok_or(io::ErrorKind::InvalidInput)?)
}

#[cfg(unix)]
fn staging_directory(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    fs::DirBuilder::new().mode(0o700).create(path)?;
    let handle = open_directory(path)?;
    if handle.metadata()?.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::other("the staging folder changed owners"));
    }
    Ok(handle)
}

#[cfg(unix)]
fn open_directory(path: &Path) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(File::from(open(path, flags, Mode::empty())?))
}

#[cfg(unix)]
fn same_directory(handle: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let (a, b) = (handle.metadata()?, fs::symlink_metadata(path)?);
    Ok(b.is_dir() && (a.dev(), a.ino()) == (b.dev(), b.ino()))
}

#[cfg(windows)]
fn open_directory(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // Open the directory itself, including a reparse point. Deny deletion/rename.
    File::options().read(true).share_mode(0x0001 | 0x0002).custom_flags(0x0020_0000 | 0x0200_0000).open(path)
}

#[cfg(windows)]
fn same_directory(handle: &File, path: &Path) -> io::Result<bool> {
    Ok(fs::symlink_metadata(path)?.is_dir() && same_windows_file(handle, &open_directory(path)?)?)
}

#[cfg(windows)]
fn same_windows_file(first: &File, second: &File) -> io::Result<bool> {
    use winapi_util::file::information;
    let (a, b) = (information(first)?, information(second)?);
    Ok(a.file_index() != 0 && (a.volume_serial_number(), a.file_index()) == (b.volume_serial_number(), b.file_index()))
}

#[cfg(not(any(unix, windows)))]
fn reserve(_: &Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(any(unix, windows)))]
fn same_directory(_: &File, _: &Path) -> io::Result<bool> {
    Ok(false)
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[test]
    fn a_second_reservation_cannot_replace_an_empty_gallery() {
        let root = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(root.path()).unwrap().join("Proofs");
        let first = Folder::create(&path).unwrap();
        assert!(Folder::create(&path).is_err());
        first.write("index.html", b"first").unwrap();
        assert_eq!(fs::read(path.join("index.html")).unwrap(), b"first");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn swapping_the_staged_folder_cannot_publish_the_replacement() {
        let root = tempfile::tempdir().unwrap();
        let gallery = root.path().join("Proofs");
        let earlier = root.path().join("Earlier");
        let held = stage(root.path()).unwrap();
        let name = held.path().to_owned();
        fs::rename(&name, &earlier).unwrap();
        fs::create_dir(&name).unwrap();
        assert!(claim(held, &gallery).is_err());
        assert!(!gallery.exists());
        assert!(name.is_dir() && earlier.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn the_new_gallery_stays_locked_from_reservation_through_the_last_write() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let path = base.join("Épreuves");
        let moved = base.join("Moved");
        let gallery = Folder::create(&path).unwrap();
        assert!(fs::rename(&path, &moved).is_err());
        gallery.write("index.html", b"proofs").unwrap();
        assert!(fs::rename(&path, &moved).is_err());
        drop(gallery);
        fs::rename(&path, &moved).unwrap();
        assert_eq!(fs::read(moved.join("index.html")).unwrap(), b"proofs");
    }

    #[cfg(unix)]
    #[test]
    fn a_swap_after_validation_cannot_move_a_different_folder_into_the_gallery() {
        let root = tempfile::tempdir().unwrap();
        let gallery = root.path().join("Proofs");
        let held = stage(root.path()).unwrap();
        let name = held.path().to_owned();
        assert!(same_directory(held.as_file(), &name).unwrap());
        assert!(fs::read_dir(&name).unwrap().next().is_none());
        // A concurrent organizer moves the checked staging directory before the move.
        fs::rename(&name, root.path().join("Earlier")).unwrap();
        fs::create_dir(&name).unwrap();
        fs::write(name.join("other.txt"), b"unrelated").unwrap();
        let handle = publish_checked(held, &gallery).unwrap();
        assert!(name.join("other.txt").is_file(), "the replacement must stay where it was");
        assert!(fs::read_dir(&gallery).unwrap().next().is_none());
        assert!(same_directory(&handle, &gallery).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_open_or_inspection_removes_only_the_new_empty_child() {
        let root = tempfile::tempdir().unwrap();
        let parent = open_directory(root.path()).unwrap();
        for inspect in [false, true] {
            let result = new_child(&parent, |entry, _| {
                let path = root.path().join(entry);
                assert!(path.is_dir());
                let _handle = inspect.then(|| open_directory(&path).unwrap());
                Err(io::ErrorKind::PermissionDenied.into())
            });
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert!(fs::read_dir(root.path()).unwrap().next().is_none());
        }
        let moved = root.path().join("Earlier");
        let result = new_child(&parent, |entry, _| {
            let path = root.path().join(entry);
            fs::rename(&path, &moved).unwrap();
            fs::create_dir(&path).unwrap();
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert!(result.is_err());
        assert!(moved.is_dir() && root.path().join("gallery").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn a_replacement_between_the_identity_check_and_cleanup_survives() {
        let root = tempfile::tempdir().unwrap();
        let held = stage(root.path()).unwrap();
        let gallery = root.path().join("Proofs");
        let handle = publish_child(held.as_file(), &gallery).unwrap();
        assert!(same_directory(held.as_file(), held.path()).unwrap());
        let original = root.path().join("Earlier");
        fs::rename(held.path(), &original).unwrap();
        fs::create_dir(held.path()).unwrap();
        let other = open_directory(held.path()).unwrap();
        assert!(retire(&held, handle.as_fd(), Path::new(".staging")).is_err());
        assert!(same_directory(held.as_file(), &original).unwrap());
        assert!(same_directory(&other, held.path()).unwrap());
        assert!(fs::read_dir(gallery).unwrap().next().is_none());
    }

    #[test]
    fn the_index_never_needs_an_empty_final_name_on_a_volume_without_hard_links() {
        use lightcraft_catalog::safe_file::{fallback_publishes_on_this_thread, without_hard_links};
        let root = tempfile::tempdir().unwrap();
        let folder = Folder::create(&fs::canonicalize(root.path()).unwrap().join("Proofs")).unwrap();
        let index = folder.path.join("index.html");
        let _no_links = without_hard_links();
        let before = fallback_publishes_on_this_thread();
        let page = b"<title>Proofs</title>";
        folder.write_named(&index, page).unwrap();
        assert_eq!(fallback_publishes_on_this_thread(), before, "the fallback reserves the index with a zero-length file");
        assert!(folder.write_named(&index, b"later").is_err());
        assert_eq!(fs::read(&index).unwrap(), page);
        assert_eq!(fs::read_dir(&folder.path).unwrap().count(), 1);
    }
}
