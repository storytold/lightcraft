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
        fs::create_dir(path)?;
        let handle = open_directory(path)?;
        Ok(Self { path: path.to_owned(), handle })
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
            #[cfg(not(unix))]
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
        use std::io::{Read, Seek, Write};

        let dir = &self.handle;
        let temp = format!(".{name}.tmp");
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut file = File::from(openat(dir, temp.as_str(), flags, Mode::from_bits_truncate(0o666))?);
        let held = fstat(&file)?;
        let ours = || statat(dir, temp.as_str(), AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| (s.st_dev, s.st_ino) == (held.st_dev, held.st_ino));
        let mut publish = || -> io::Result<()> {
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
            self.check()?;
            if !ours() || file.metadata()?.len() != data.len() as u64 {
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
    // Share reads and writes but deny deletion/rename. Open a reparse point itself.
    File::options().access_mode(0).share_mode(0x0001 | 0x0002).custom_flags(0x0020_0000 | 0x0200_0000).open(path)
}

#[cfg(windows)]
fn same_directory(handle: &File, path: &Path) -> io::Result<bool> {
    use winapi_util::file::information;
    let (a, b) = (information(handle)?, information(&open_directory(path)?)?);
    Ok(a.file_index() != 0 && (a.volume_serial_number(), a.file_index()) == (b.volume_serial_number(), b.file_index()))
}

#[cfg(not(any(unix, windows)))]
fn open_directory(_: &Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(any(unix, windows)))]
fn same_directory(_: &File, _: &Path) -> io::Result<bool> {
    Ok(false)
}
