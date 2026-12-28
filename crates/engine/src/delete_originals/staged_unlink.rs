//! Erase a verified entry by staging it on Unix or by its open handle on Windows.

#[cfg(unix)]
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

use super::{DiskOriginal, FileKey};
use crate::trash_job::EraseIdentity;

#[cfg(unix)]
const STAGED: &str = "original";
const CHANGED: &str = "The original file changed since the confirmation was opened";

#[cfg(unix)]
pub(super) fn unlink(original: &DiskOriginal, key: &FileKey) -> Result<(), String> {
    unlink_with(original, key, || {})
}

#[cfg(unix)]
fn unlink_with(original: &DiskOriginal, key: &FileKey, before_move: impl FnOnce()) -> Result<(), String> {
    let approved = *original.identity.as_ref().map_err(Clone::clone)?;
    let path = Path::new(&original.path);
    let requested_parent = path.parent().ok_or("The original has no parent folder")?;
    let name = path.file_name().ok_or("The original has no file name")?;
    let parent = Folder::open(requested_parent).map_err(|e| e.to_string())?;

    // Keep the opened inode alive through verification of the moved entry, so a
    // replacement cannot reuse its inode once ctime is allowed to change.
    let original_handle = parent.open_file(name).map_err(|e| e.to_string())?;
    if identity(&original_handle).map_err(|e| e.to_string())? != approved || !matches_key(&original_handle, key).map_err(|e| e.to_string())? {
        return Err(CHANGED.into());
    }

    let (stage_name, stage) = parent.make_stage().map_err(|e| format!("Could not create a staging folder: {e}"))?;
    before_move();
    let result = if !parent.still_at(requested_parent) {
        Err("The original's parent folder changed before deletion".into())
    } else {
        parent
            .move_to_stage(name, &stage)
            .map_err(|e| format!("Could not move the original to its staging folder: {e}"))
            .and_then(|()| remove_staged(&parent, requested_parent, name, &stage, approved))
    };
    drop(original_handle);
    parent.remove_empty_stage(&stage_name, stage);
    result
}

#[cfg(unix)]
fn remove_staged(parent: &Folder, requested_parent: &Path, name: &OsStr, stage: &Folder, approved: EraseIdentity) -> Result<(), String> {
    let remove = || -> Result<(), String> {
        let moved = stage.open_file(OsStr::new(STAGED)).map_err(|e| e.to_string())?;
        if !approved.matches_after_rename(identity(&moved).map_err(|e| e.to_string())?) {
            return Err(CHANGED.into());
        }
        if !parent.still_at(requested_parent) {
            return Err("The original's parent folder changed before deletion".into());
        }
        stage.remove_file().map_err(|e| e.to_string())
    };
    match remove() {
        Ok(()) => Ok(()),
        Err(reason) => match stage.restore_to(parent, name) {
            Ok(()) => Err(reason),
            Err(error) => Err(format!(
                "{reason}. Could not restore the staged entry ({error}). It was retained at {}",
                stage.current_path().join(STAGED).display()
            )),
        },
    }
}

fn identity(file: &File) -> io::Result<EraseIdentity> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("The entry is not a regular file"));
    }
    #[cfg(unix)]
    let id = EraseIdentity::of(Path::new(""), &meta);
    #[cfg(windows)]
    let id = {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x0400 != 0 {
            return Err(io::Error::other("The entry is a reparse point"));
        }
        EraseIdentity::of_handle(file)
    };
    id.ok_or_else(|| io::Error::other("Could not identify the original"))
}

#[cfg(unix)]
fn matches_key(file: &File, key: &FileKey) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()) == *key)
}

#[cfg(windows)]
pub(super) fn unlink(original: &DiskOriginal, key: &FileKey) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;

    let approved = *original.identity.as_ref().map_err(Clone::clone)?;
    let path = Path::new(&original.path);
    // FILE_FLAG_OPEN_REPARSE_POINT opens the entry itself. ReOpenFile then
    // deletes that verified entry by handle without reopening its path.
    let handle = fs::OpenOptions::new().access_mode(0).custom_flags(0x0020_0000).open(path).map_err(|e| e.to_string())?;
    if identity(&handle).map_err(|e| e.to_string())? != approved || path.canonicalize().map_err(|e| e.to_string())? != *key {
        return Err(CHANGED.into());
    }
    lightcraft_catalog::safe_file::discard_open_output(&handle).map_err(|e| e.to_string())
}

#[cfg(unix)]
struct Folder {
    path: PathBuf,
    handle: File,
}

#[cfg(unix)]
impl Folder {
    fn make_stage(&self) -> io::Result<(String, Self)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        for _ in 0..128 {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!(".lightcraft-delete-{:x}-{time:x}-{sequence:x}", std::process::id());
            match self.create_stage(&name) {
                Ok(stage) => return Ok((name, stage)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "No unique staging folder was available"))
    }

    fn open(path: &Path) -> io::Result<Self> {
        use rustix::fs::{Mode, OFlags, open};
        let path = path.canonicalize()?;
        let handle = open(&path, metadata_access() | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
        Ok(Self { path, handle: File::from(handle) })
    }

    fn still_at(&self, path: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        let id = |m: fs::Metadata| (m.dev(), m.ino());
        self.handle.metadata().is_ok_and(|opened| fs::metadata(path).is_ok_and(|current| id(opened) == id(current)))
    }

    fn open_file(&self, name: &OsStr) -> io::Result<File> {
        use rustix::fs::{Mode, OFlags, openat};
        let fd = openat(&self.handle, name, metadata_access() | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())?;
        Ok(File::from(fd))
    }

    fn create_stage(&self, name: &str) -> io::Result<Self> {
        use rustix::fs::{Mode, OFlags, mkdirat, openat};
        mkdirat(&self.handle, name, Mode::RUSR | Mode::WUSR | Mode::XUSR)?;
        let fd = openat(&self.handle, name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
        let handle = File::from(fd);
        use std::os::unix::fs::MetadataExt;
        let meta = handle.metadata()?;
        if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o077 != 0 {
            return Err(io::Error::other("The staging folder is not private"));
        }
        Ok(Self { path: self.path.join(name), handle })
    }

    fn move_to_stage(&self, name: &OsStr, stage: &Self) -> io::Result<()> {
        use rustix::fs::{AtFlags, renameat, statat};
        use rustix::io::Errno;

        if try_exclusive_rename(&self.handle, name, &stage.handle, OsStr::new(STAGED))? {
            return Ok(());
        }
        // Without exclusive rename, the fresh owner-only directory protects
        // the vacant destination during the atomic move.
        match statat(&stage.handle, STAGED, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => Ok(renameat(&self.handle, name, &stage.handle, STAGED)?),
            Err(e) => Err(e.into()),
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
        }
    }

    fn remove_file(&self) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(&self.handle, STAGED, rustix::fs::AtFlags::empty())?)
    }

    fn restore_to(&self, parent: &Self, name: &OsStr) -> io::Result<()> {
        use rustix::fs::{AtFlags, linkat};
        if try_exclusive_rename(&self.handle, OsStr::new(STAGED), &parent.handle, name)? {
            return Ok(());
        }
        // linkat without SYMLINK_FOLLOW puts back a symlink as a symlink.
        linkat(&self.handle, STAGED, &parent.handle, name, AtFlags::empty())?;
        Ok(rustix::fs::unlinkat(&self.handle, STAGED, AtFlags::empty())?)
    }

    fn remove_empty_stage(&self, name: &str, stage: Self) {
        use rustix::fs::{AtFlags, fstat, statat, unlinkat};
        if let (Ok(opened), Ok(current)) = (fstat(&stage.handle), statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW))
            && (opened.st_dev, opened.st_ino) == (current.st_dev, current.st_ino)
        {
            // Never recursively remove a staging directory: it may hold the only copy.
            let _ = unlinkat(&self.handle, name, AtFlags::REMOVEDIR);
        }
    }

    fn current_path(&self) -> PathBuf {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::fd::AsRawFd;
            if let Ok(path) = fs::read_link(format!("/proc/self/fd/{}", self.handle.as_raw_fd())) {
                return path;
            }
        }
        #[cfg(target_vendor = "apple")]
        {
            use std::os::unix::ffi::OsStrExt;
            if let Ok(path) = rustix::fs::getpath(&self.handle) {
                return PathBuf::from(OsStr::from_bytes(path.as_bytes()));
            }
        }
        self.path.clone()
    }
}

/// Returns false only when this system cannot rename without replacement.
#[cfg(unix)]
fn try_exclusive_rename(from: &File, source: &OsStr, to: &File, destination: &OsStr) -> io::Result<bool> {
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    {
        use rustix::fs::{RenameFlags, renameat_with};
        use rustix::io::Errno;
        match renameat_with(from, source, to, destination, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(true),
            Err(e) if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&e) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    {
        let _ = (from, source, to, destination);
        Ok(false)
    }
}

#[cfg(unix)]
fn metadata_access() -> rustix::fs::OFlags {
    use rustix::fs::OFlags;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        OFlags::PATH
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        OFlags::RDONLY
    }
}

#[cfg(test)]
mod tests {
    use lightcraft_catalog::PhotoId;

    use super::*;
    use crate::delete_originals::file_key;
    use crate::tests::TestDir;

    fn capture(path: &Path) -> (DiskOriginal, FileKey) {
        (DiskOriginal::capture(PhotoId(1), path.to_string_lossy().into_owned()), file_key(path).unwrap())
    }

    #[test]
    fn removes_the_approved_original() {
        let dir = TestDir::new("delete-approved-entry");
        let path = dir.join("photo.jpg");
        fs::write(&path, b"approved").unwrap();
        let (original, key) = capture(&path);

        unlink(&original, &key).unwrap();

        assert!(!path.exists());
        assert_eq!(fs::read_dir(&*dir).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn restores_a_replacement_moved_after_verification() {
        let dir = TestDir::new("delete-swapped-entry");
        let path = dir.join("photo.jpg");
        let parked = dir.join("parked.jpg");
        fs::write(&path, b"approved").unwrap();
        let (original, key) = capture(&path);

        let error = unlink_with(&original, &key, || {
            fs::rename(&path, &parked).unwrap();
            fs::write(&path, b"replaced").unwrap();
        })
        .unwrap_err();

        assert!(error.contains("changed"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"replaced");
        assert_eq!(fs::read(&parked).unwrap(), b"approved");
        assert_eq!(fs::read_dir(&*dir).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn leaves_a_staged_replacement_when_its_old_name_is_occupied() {
        let dir = TestDir::new("delete-restore-collision");
        let path = dir.join("photo.jpg");
        let parked = dir.join("parked.jpg");
        fs::write(&path, b"approved").unwrap();
        let (original, _) = capture(&path);
        let approved = original.identity.unwrap();
        let parent = Folder::open(&dir).unwrap();
        let (stage_name, stage) = parent.make_stage().unwrap();
        let name = path.file_name().unwrap();

        fs::rename(&path, &parked).unwrap();
        fs::write(&path, b"replaced").unwrap();
        parent.move_to_stage(name, &stage).unwrap();
        fs::write(&path, b"arrived later").unwrap();
        let retained = stage.current_path().join(STAGED);
        let error = remove_staged(&parent, &dir, name, &stage, approved).unwrap_err();
        parent.remove_empty_stage(&stage_name, stage);

        assert!(error.contains(retained.to_string_lossy().as_ref()), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"arrived later");
        assert_eq!(fs::read(&retained).unwrap(), b"replaced");
        assert_eq!(fs::read(&parked).unwrap(), b"approved");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_parent_replaced_after_verification() {
        let dir = TestDir::new("delete-swapped-folder");
        let parent = dir.join("parent");
        let parked = dir.join("parked");
        fs::create_dir(&parent).unwrap();
        let path = parent.join("photo.jpg");
        fs::write(&path, b"approved").unwrap();
        let (original, key) = capture(&path);

        let error = unlink_with(&original, &key, || {
            fs::rename(&parent, &parked).unwrap();
            fs::create_dir(&parent).unwrap();
            fs::write(&path, b"other").unwrap();
        })
        .unwrap_err();

        assert!(error.contains("parent folder changed"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"other");
        assert_eq!(fs::read(parked.join("photo.jpg")).unwrap(), b"approved");
        assert_eq!(fs::read_dir(parked).unwrap().count(), 1);
    }
}
