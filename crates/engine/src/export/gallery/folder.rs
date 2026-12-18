//! Keep the newly reserved directory open until the last page is published.
//! A canonical path alone can't distinguish two directories with the same name.

use std::fs::{self, File};
use std::io;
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
#[cfg(any(unix, windows))]
fn reserve(path: &Path) -> io::Result<File> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    claim(stage(parent)?, path)
}

#[cfg(any(unix, windows))]
fn stage(parent: &Path) -> io::Result<tempfile::NamedTempFile<File>> {
    // Keep ownership of cleanup. A replacement at the staging name is not ours.
    tempfile::Builder::new().prefix(".gallery-").rand_bytes(16).disable_cleanup(true).make_in(parent, staging_directory)
}

#[cfg(any(unix, windows))]
fn claim(staging: tempfile::NamedTempFile<File>, path: &Path) -> io::Result<File> {
    if !same_directory(staging.as_file(), staging.path())? || fs::read_dir(staging.path())?.next().is_some() {
        return Err(io::Error::other("the staging folder changed during gallery export"));
    }
    publish_checked(staging, path)
}

#[cfg(unix)]
fn publish_checked(staging: tempfile::NamedTempFile<File>, path: &Path) -> io::Result<File> {
    // The public staging name can be moved even after validation. Never use
    // that name as a rename source. Hold its private directory and publish
    // a child through that descriptor, even if an ancestor moves.
    let result = publish_child(staging.as_file(), path);
    if same_directory(staging.as_file(), staging.path()).unwrap_or(false) {
        let _ = fs::remove_dir(staging.path());
    }
    result
}

#[cfg(unix)]
fn publish_child(parent: &File, path: &Path) -> io::Result<File> {
    use rustix::fs::{AtFlags, Mode, OFlags, fstat, mkdirat, openat, statat, unlinkat};

    const ENTRY: &str = "gallery";
    mkdirat(parent, ENTRY, Mode::RWXU)?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let handle = File::from(openat(parent, ENTRY, flags, Mode::empty())?);
    let held = fstat(&handle)?;
    let moved = move_child(parent, ENTRY, path);
    if let Err(error) = moved {
        if statat(parent, ENTRY, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| (s.st_dev, s.st_ino) == (held.st_dev, held.st_ino)) {
            let _ = unlinkat(parent, ENTRY, AtFlags::REMOVEDIR);
        }
        return Err(error);
    }
    Ok(handle)
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn move_child(parent: &File, entry: &str, path: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    Ok(renameat_with(parent, entry, CWD, path, RenameFlags::NOREPLACE)?)
}

#[cfg(target_os = "freebsd")]
fn move_child(parent: &File, entry: &str, path: &Path) -> io::Result<()> {
    lightcraft_sysmem::freebsd::rename_noreplace(parent, Path::new(entry), path)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_vendor = "apple", target_os = "freebsd"))))]
fn move_child(_: &File, _: &str, _: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "this platform has no supported exclusive gallery directory move"))
}

#[cfg(windows)]
fn publish_checked(staging: tempfile::NamedTempFile<File>, path: &Path) -> io::Result<File> {
    let handle = staging.persist_noclobber(path).map_err(|e| {
        // Never recursively clean up a directory a different writer could have populated.
        if same_directory(e.file.as_file(), e.file.path()).unwrap_or(false) {
            let _ = fs::remove_dir(e.file.path());
        }
        e.error
    })?;
    // The staging handle allows our move. Deny further moves before dropping it.
    let locked = open_directory(path)?;
    if !same_windows_file(&handle, &locked)? {
        return Err(io::Error::other("the destination folder changed during gallery export"));
    }
    Ok(locked)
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
fn staging_directory(path: &Path) -> io::Result<File> {
    fs::create_dir(path)?;
    windows_directory(path, 0x0001 | 0x0002 | 0x0004)
}

#[cfg(windows)]
fn open_directory(path: &Path) -> io::Result<File> {
    // Share reads and writes but deny deletion/rename.
    windows_directory(path, 0x0001 | 0x0002)
}

#[cfg(windows)]
fn windows_directory(path: &Path, share: u32) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    // Open a reparse point itself, and allow opening directories.
    File::options().read(true).share_mode(share).custom_flags(0x0020_0000 | 0x0200_0000).open(path)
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
