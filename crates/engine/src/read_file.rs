//! Reads of files named by a user, a sidecar or a library: the OPENED file must be a regular file within a byte
//! cap, and no more than the cap is ever read. (A size taken from the pathname, then a second open and a read to EOF,
//! lets a link, a FIFO, a device or a file that grows in between turn into an unbounded read.)

use std::io::{self, Read};
use std::path::Path;

/// Most bytes of a photo, video or other media file read into memory.
pub(crate) const MAX_MEDIA_BYTES: u64 = 8 << 30;

/// `O_NONBLOCK` of the platforms that have a FIFO to wait on (std has no name for it, and libc is a
/// dev-dependency only); 0 elsewhere, where a FIFO open still waits for a writer. That means unix targets not
/// listed (for example illumos/Solaris, AIX, and Linux on mips or sparc) get 0, so opening a FIFO that has no
/// writer still waits there.
#[cfg(unix)]
const O_NONBLOCK: i32 = if cfg!(all(
    any(target_os = "linux", target_os = "android"),
    not(any(
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "sparc",
        target_arch = "sparc64"
    ))
)) {
    0x800
} else if cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
)) {
    0x4
} else {
    0
};

// A worker can open the original for hashing before it reaches a test's decoder.
#[cfg(test)]
fn open_counts() -> std::sync::MutexGuard<'static, std::collections::BTreeMap<std::path::PathBuf, usize>> {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, PoisonError};
    static OPENS: Mutex<BTreeMap<std::path::PathBuf, usize>> = Mutex::new(BTreeMap::new());
    OPENS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn count_opens(path: &Path, during: impl FnOnce()) -> usize {
    struct Watch<'a>(&'a Path);
    impl Drop for Watch<'_> {
        fn drop(&mut self) {
            open_counts().remove(self.0);
        }
    }

    open_counts().insert(path.to_owned(), 0);
    let watch = Watch(path);
    during();
    let count = open_counts()[path];
    drop(watch);
    count
}

/// Opens `path` for reading without waiting for a FIFO's writer (a FIFO is refused by [`read_open`], not waited on). A
/// regular file is unaffected by the flag.
pub(crate) fn open_for_read(path: impl AsRef<Path>) -> io::Result<std::fs::File> {
    #[cfg(test)]
    if let Some(count) = open_counts().get_mut(path.as_ref()) {
        *count += 1;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, O_NONBLOCK);
    options.open(path)
}

/// [`open_for_read`], refusing anything but a regular file, for a caller that reads only part of it.
pub(crate) fn open_regular(path: impl AsRef<Path>) -> io::Result<std::fs::File> {
    let file = open_for_read(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_regular());
    }
    Ok(file)
}

fn not_regular() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "not a regular file")
}

/// The whole of the regular file at `path`, at most `max` bytes.
pub(crate) fn read_regular(path: impl AsRef<Path>, max: u64) -> io::Result<Vec<u8>> {
    read_open(open_for_read(path)?, max)
}

/// The whole of an already opened regular file, at most `max` bytes.
pub(crate) fn read_open(file: std::fs::File, max: u64) -> io::Result<Vec<u8>> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(not_regular());
    }
    if meta.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} bytes is more than the {max} allowed", meta.len())));
    }
    let mut bytes = buffer_for(meta.len())?;
    file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("more than the {max} bytes allowed")));
    }
    Ok(bytes)
}

/// An empty buffer with room for `len` bytes, or an error when memory can't hold them: a failed allocation is the
/// one file's failure, not an abort of the whole process (a large video on a 32-bit build, say).
pub(crate) fn buffer_for(len: u64) -> io::Result<Vec<u8>> {
    let n = memory_len(len)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(n).map_err(|_| too_big(len))?;
    Ok(bytes)
}

fn too_big(len: u64) -> io::Error {
    io::Error::new(io::ErrorKind::OutOfMemory, format!("{len} bytes don't fit in memory"))
}

/// `len` as an in-memory length, or the error [`buffer_for`] gives for it.
fn memory_len(len: u64) -> io::Result<usize> {
    usize::try_from(len).map_err(|_| too_big(len))
}

/// `len` zero bytes, or an error when memory can't hold them. `vec![0; len]` leaves the pages nobody writes
/// untouched, which a reserve-then-fill would not (it writes every page), but it aborts when the allocation fails, and
/// std has no stable fallible zeroed allocation. So the same length is reserved first and released: a length the
/// allocator can't give (a 32-bit address space, a huge length) fails here. Memory taken by another thread between
/// the two can still abort below; the check catches the size that can never fit, not a race. The compiler may drop an
/// allocation nothing uses and take it as having succeeded, which would skip the check. `black_box` asks it to keep the
/// reservation, but it is only a hint: no compiler promises to honour it, so the abort this guards against can return.
/// On a 64-bit target, a build that drops it makes `a_zeroed_buffer_memory_cannot_hold_is_an_error_not_an_abort` fail
/// (the `vec!` below panics on that length). On a 32-bit target that length is refused before the reservation, so the
/// test can't tell.
pub(crate) fn zeroed(len: u64) -> io::Result<Vec<u8>> {
    drop(std::hint::black_box(buffer_for(len)?));
    Ok(vec![0u8; memory_len(len)?])
}

/// Exactly `len` bytes of `reader`, read into a buffer reserved fallibly ([`buffer_for`]) and never zero-filled
/// first; a reader that ends early is an `UnexpectedEof` error.
pub(crate) fn read_exactly(reader: impl Read, len: u64) -> io::Result<Vec<u8>> {
    let mut bytes = buffer_for(len)?;
    reader.take(len).read_to_end(&mut bytes)?;
    if (bytes.len() as u64) < len {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("{} of {len} bytes read", bytes.len())));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_regular_file_within_the_cap_is_read_and_others_are_refused() {
        let dir = std::env::temp_dir().join(format!("read-file-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let f = dir.join("a");
        std::fs::write(&f, b"abcd").unwrap();
        assert_eq!(read_regular(&f, 4).unwrap(), b"abcd");
        assert!(read_regular(&f, 3).is_err());
        assert!(read_regular(&dir, 100).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/dev/zero", dir.join("z")).unwrap();
            assert!(read_regular(dir.join("z"), 1 << 20).is_err());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A file too big for memory is an error for that file; reserving its buffer must not abort the process (#5483).
    #[test]
    fn a_size_memory_cannot_hold_is_an_error_not_an_abort() {
        let err = buffer_for(u64::MAX).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::OutOfMemory, "{err}");
        assert!(buffer_for(4).unwrap().capacity() >= 4);
    }

    /// The preview planner's zeroed buffer of a file's length fails like [`buffer_for`] does, not by aborting (#5535).
    #[test]
    fn a_zeroed_buffer_memory_cannot_hold_is_an_error_not_an_abort() {
        let err = zeroed(u64::MAX).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::OutOfMemory, "{err}");
        assert_eq!(zeroed(3).unwrap(), [0, 0, 0]);
    }

    /// A FIFO with no writer is refused, not waited on forever in `open`.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_fifo_without_a_writer_is_refused_without_blocking() {
        let dir = std::env::temp_dir().join(format!("read-file-fifo-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let fifo = dir.join("pipe");
        // (no unsafe code in this crate: the coreutils tool makes the FIFO)
        if !std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
            eprintln!("skipped: no mkfifo");
            return;
        }
        let err = read_regular(&fifo, 1 << 20).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
