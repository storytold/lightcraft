//! Crash-safe writes of user-visible files: exports, renders, DNG conversions, smart previews and
//! XMP sidecars all go through here (the catalog's own files use [`crate::store::FsStore`]).
//!
//! **Write policy** (issue #134): what can't be recreated — originals, XMP sidecars, the catalog,
//! settings, DNGs that replace raws, smart previews (the only stand-in while an original is
//! offline), an edit copy that becomes a library photo — is written **durably**: synced to disk
//! before it counts as written. What can always be made again from the originals — exports,
//! renders, screenshots, merge previews — is written **atomically** only: a half-written file
//! never replaces a good one, but there is no per-file sync (on a USB drive or a NAS that sync
//! dominates a large export). The exception is a new file published by [`write_new_group`] on
//! Windows where the volume refuses the read-only reopen: it is synced, so that its directory
//! entry lists the full size (issue #6782).
//!
//! - [`write_atomic`] replaces a file so that after a crash, a full disk or an unplugged drive
//!   either the old or the complete new content is there — never a truncated mix. The content
//!   goes to a new temp file in the same folder (unique name, `create_new`), is synced to disk and
//!   renamed over the target; then the folder is synced (POSIX). Any failure removes the temp
//!   file and leaves the target as it was. A volume that refuses macOS's full flush (an SMB share)
//!   gets a plain `fsync` instead ([`sync_file`]).
//! - [`write_atomic_nosync`] is the same temp file + rename without the two syncs, for
//!   recreatable outputs only: a failed write still removes the temp file and leaves the target as
//!   it was, but after a power cut the new file may be lost (on some file systems left empty) —
//!   it is then simply exported again.
//! - [`write_new`] / [`write_new_unique`] write a file that must not exist yet: the same temp file
//!   and sync, plus a read-back check, and the file then appears under its final name **without
//!   replacing anything** (a hard link, which fails on a taken name; where the volume has no hard
//!   links, an exclusive create that claims the name, then a rename over that placeholder).
//!   [`publish_new`] is that last step on its own, for a writer with its own temp file (the
//!   Lightroom recovery archive).
//! - [`read_regular`] reads a file named by a library or a user: the OPENED file must be a regular
//!   file within a byte cap (a link to an endless source, a FIFO or a device is refused).
//! - [`same_file`] tells whether two paths name the same file on disk (device + inode on Unix,
//!   volume serial number + file index on Windows,
//!   resolved paths elsewhere), for "is this target an original?" checks.
//! - [`open_regular`] / [`open_or_create_regular`] open a library file in place (to read, append
//!   or cut it), never through a link planted at its name, nor a FIFO or a device (issue #2552).
//!   The replacing writes above are safe already: a rename replaces a link, it doesn't follow it.

use std::cell::{Cell, RefCell};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Open the regular file at `path` when it is no larger than `max` bytes, returning it and its length.
/// A link to a device or a FIFO is refused without blocking.
pub fn open_regular_max(path: impl AsRef<Path>, max: u64) -> io::Result<(File, u64)> {
    let (file, meta) = open_to_read(path.as_ref())?;
    let len = meta.len();
    if len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{len} bytes is more than the {max} allowed")));
    }
    Ok((file, len))
}

/// The whole of the regular file at `path`, at most `max` bytes: a link to a device, a FIFO or a
/// file that grows while it is read is refused, never read to EOF.
pub fn read_regular(path: impl AsRef<Path>, max: u64) -> io::Result<Vec<u8>> {
    let (file, _) = open_to_read(path.as_ref())?;
    read_capped(file, max)
}

/// The whole of the opened file `file`, at most `max` bytes, refused unless it is a regular file,
/// as [`read_regular`] reads it.
pub fn read_capped(file: File, max: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    if meta.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} bytes is more than the {max} allowed", meta.len())));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("more than the {max} bytes allowed")));
    }
    Ok(bytes)
}

/// `path` opened for reading, with its metadata, when it is a regular file. Opened without waiting: a FIFO can wait
/// for a writer before we get a handle to check.
fn open_to_read(path: &Path) -> io::Result<(File, fs::Metadata)> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok((file, meta))
}

thread_local! {
    static FAIL_AFTER: Cell<Option<u64>> = const { Cell::new(None) };
    static SYNCS: Cell<u64> = const { Cell::new(0) };
    /// The [`on_rename_wait`] hooks whose guards live, the newest last.
    static RENAME_WAIT_HOOKS: RefCell<Vec<RenameWaitHook>> = const { RefCell::new(Vec::new()) };
    #[cfg(feature = "fault-injection")]
    static NO_HARD_LINKS: Cell<bool> = const { Cell::new(false) };
    #[cfg(feature = "fault-injection")]
    static FALLBACK_PUBLISHES: Cell<u64> = const { Cell::new(0) };
    #[cfg(feature = "fault-injection")]
    static FAIL_ROLLBACK: Cell<bool> = const { Cell::new(false) };
    #[cfg(feature = "fault-injection")]
    static NO_FILE_IDS: Cell<bool> = const { Cell::new(false) };
    #[cfg(all(test, unix))]
    static NO_FULL_FLUSH: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static REFUSE_REOPEN: Cell<bool> = const { Cell::new(false) };
    /// Plain `fsync` fallbacks on regular files (not folders: `sync_dir` uses `sync_file` too).
    #[cfg(all(test, unix))]
    static FILE_PLAIN_FSYNCS: Cell<u64> = const { Cell::new(0) };
}

/// How many file and folder syncs this module made **on the calling thread** (for tests: a
/// durable write path syncs, a recreatable output doesn't).
#[doc(hidden)]
pub fn syncs_on_this_thread() -> u64 {
    SYNCS.with(Cell::get)
}

/// Flush `f` to disk, for a durable write. That is `sync_all`, which on macOS is `F_FULLFSYNC`
/// (data written through the drive's cache). An SMB share mounted by macOS refuses it with ENOTSUP
/// although a plain `fsync` works there (issue #6390): such a volume gets that `fsync`, the
/// strongest flush it offers. Any other error, or a failing `fsync`, fails the sync.
pub fn sync_file(f: &File) -> io::Result<()> {
    SYNCS.with(|c| c.set(c.get() + 1));
    let r = full_flush(f);
    #[cfg(unix)]
    if let Err(e) = &r
        && full_flush_unsupported(e)
    {
        return plain_fsync(f);
    }
    r
}

fn full_flush(f: &File) -> io::Result<()> {
    #[cfg(all(test, unix))]
    if NO_FULL_FLUSH.with(Cell::get) {
        return Err(io::Error::from_raw_os_error(rustix::io::Errno::NOTSUP.raw_os_error()));
    }
    f.sync_all()
}

/// The volume has no full flush: ENOTSUP (smbfs) or EOPNOTSUPP.
#[cfg(unix)]
fn full_flush_unsupported(e: &io::Error) -> bool {
    use rustix::io::Errno;
    e.raw_os_error().is_some_and(|n| n == Errno::NOTSUP.raw_os_error() || n == Errno::OPNOTSUPP.raw_os_error())
}

/// The POSIX `fsync` (std has none on macOS, where `sync_all` is `F_FULLFSYNC`).
#[cfg(unix)]
fn plain_fsync(f: &File) -> io::Result<()> {
    #[cfg(test)]
    if f.metadata().is_ok_and(|m| m.is_file()) {
        FILE_PLAIN_FSYNCS.with(|c| c.set(c.get() + 1));
    }
    loop {
        match rustix::fs::fsync(f) {
            Err(rustix::io::Errno::INTR) => continue,
            r => return r.map_err(io::Error::from),
        }
    }
}

/// Fault injection for tests (in any crate): while the returned guard lives, every write made by
/// this module **on the calling thread** fails once `bytes` bytes of a file were written — as a
/// full disk or an unplugged drive would.
#[doc(hidden)]
pub fn fail_writes_after(bytes: u64) -> FaultGuard {
    FAIL_AFTER.with(|c| c.set(Some(bytes)));
    FaultGuard(())
}

/// Ends a [`fail_writes_after`] when dropped.
#[doc(hidden)]
pub struct FaultGuard(());

impl Drop for FaultGuard {
    fn drop(&mut self) {
        FAIL_AFTER.with(|c| c.set(None));
    }
}

/// Test hook (in any crate): while the returned guard lives, `hook` is called **on the calling
/// thread** each time a Windows rename that another program's open file refused is about to be
/// waited out and tried again (see [`rename_over`]). A test can thereby end that hold exactly when
/// a retry was seen, not after a guessed time. Nothing calls it where renames are not retried.
/// Of several hooks only the newest whose guard lives is called. A hook that is running is not called again by a
/// retried rename it starts itself (that wait only sleeps). A save whose hook panics removes its temp file.
#[doc(hidden)]
pub fn on_rename_wait(hook: impl FnMut() + 'static) -> RenameWaitGuard {
    let hook: RenameWaitHook = Rc::new(RefCell::new(hook));
    RENAME_WAIT_HOOKS.with(|c| c.borrow_mut().push(Rc::clone(&hook)));
    RenameWaitGuard(hook)
}

type RenameWaitHook = Rc<RefCell<dyn FnMut()>>;

/// Ends its own [`on_rename_wait`] when dropped, and no other, in whatever order guards are
/// dropped. It stays on the thread whose hook it set (not `Send`).
#[doc(hidden)]
pub struct RenameWaitGuard(RenameWaitHook);

impl Drop for RenameWaitGuard {
    fn drop(&mut self) {
        RENAME_WAIT_HOOKS.with(|c| c.borrow_mut().retain(|hook| !Rc::ptr_eq(hook, &self.0)));
    }
}

/// What a retried rename waits with: the [`on_rename_wait`] hook of this thread, if any, then the sleep.
fn wait_before_retry(duration: std::time::Duration) {
    // (the list is not borrowed while the hook runs: it may set or end a hook, or panic; a running hook is
    // borrowed, so a retried rename that it starts finds it busy and only sleeps)
    let newest = RENAME_WAIT_HOOKS.with(|c| c.borrow().last().cloned());
    if let Some(newest) = newest
        && let Ok(mut hook) = newest.try_borrow_mut()
    {
        hook();
    }
    std::thread::sleep(duration);
}

/// Fault injection for tests (in any crate): while the returned guard lives, [`publish_new`]
/// **on the calling thread** acts as on a volume without hard links (FAT/exFAT, some shares), so
/// it takes the exclusive-create + rename fallback. It exists only with the `fault-injection`
/// feature, which crates turn on in their `[dev-dependencies]`, so a shipped binary can't call it.
#[cfg(feature = "fault-injection")]
#[doc(hidden)]
pub fn without_hard_links() -> NoHardLinksGuard {
    NoHardLinksGuard { previous: NO_HARD_LINKS.with(|c| c.replace(true)), _same_thread: std::marker::PhantomData }
}

/// How many times [`publish_new`] gave a name by the exclusive-create + rename fallback **on the
/// calling thread** (for tests: proves the fallback ran, not a hard link). Only with the
/// `fault-injection` feature.
#[cfg(feature = "fault-injection")]
#[doc(hidden)]
pub fn fallback_publishes_on_this_thread() -> u64 {
    FALLBACK_PUBLISHES.with(Cell::get)
}

/// Ends a [`without_hard_links`] when dropped, putting back what was set before (so nested guards
/// work). It stays on the thread whose flag it set (not `Send`).
#[cfg(feature = "fault-injection")]
#[doc(hidden)]
pub struct NoHardLinksGuard {
    previous: bool,
    _same_thread: std::marker::PhantomData<*const ()>,
}

#[cfg(feature = "fault-injection")]
impl Drop for NoHardLinksGuard {
    fn drop(&mut self) {
        NO_HARD_LINKS.with(|c| c.set(self.previous));
    }
}

/// Fault injection for tests (in any crate): while the returned guard lives, every removal that
/// [`write_new_group`]'s rollback makes **on the calling thread** fails, as on a file that another
/// process holds open or a share that went read-only. Only with the `fault-injection` feature.
#[cfg(feature = "fault-injection")]
#[doc(hidden)]
pub fn fail_rollback_removals() -> FaultFlagGuard {
    FaultFlagGuard::set(&FAIL_ROLLBACK)
}

/// Fault injection for tests (in any crate): while the returned guard lives, the new files that
/// [`write_new_group`] writes **on the calling thread** have no file ID, as on a Windows
/// destination that supplies neither kind. Only with the `fault-injection` feature.
#[cfg(feature = "fault-injection")]
#[doc(hidden)]
pub fn without_file_ids() -> FaultFlagGuard {
    FaultFlagGuard::set(&NO_FILE_IDS)
}

/// Ends a [`fail_rollback_removals`] or a [`without_file_ids`] when dropped, putting back what was
/// set before. It stays on the thread whose flag it set (not `Send`).
#[cfg(feature = "fault-injection")]
#[doc(hidden)]
pub struct FaultFlagGuard {
    flag: &'static std::thread::LocalKey<Cell<bool>>,
    previous: bool,
    _same_thread: std::marker::PhantomData<*const ()>,
}

#[cfg(feature = "fault-injection")]
impl FaultFlagGuard {
    fn set(flag: &'static std::thread::LocalKey<Cell<bool>>) -> FaultFlagGuard {
        FaultFlagGuard { flag, previous: flag.with(|c| c.replace(true)), _same_thread: std::marker::PhantomData }
    }
}

#[cfg(feature = "fault-injection")]
impl Drop for FaultFlagGuard {
    fn drop(&mut self) {
        self.flag.with(|c| c.set(self.previous));
    }
}

/// Counts what is written; fails past an injected limit.
struct Limited<W> {
    inner: W,
    n: u64,
    limit: Option<u64>,
}

impl<W: Write> Write for Limited<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let buf = match self.limit {
            Some(l) => {
                let room = usize::try_from(l.saturating_sub(self.n)).unwrap_or(usize::MAX);
                if room == 0 && !buf.is_empty() {
                    return Err(io::Error::other("write failed (injected fault)"));
                }
                buf.get(..room.min(buf.len())).unwrap_or(buf)
            }
            None => buf,
        };
        let k = self.inner.write(buf)?;
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn parent_of(path: &Path) -> &Path {
    path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// Make a rename or a new name in `dir` durable (POSIX). Opening a directory fails on Windows,
/// where NTFS journals the rename itself, so errors are ignored.
pub fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = sync_file(&d);
    }
}

/// Stream a catalog recovery file to a unique staging name, publish it without replacing
/// an existing entry, then verify it in the opened folder.
/// A failed write or a hard-link publication can leave the staging name behind. Unlinking
/// it by path could remove a replacement, even after checking its identity.
pub(crate) fn write_new_with(
    folder: &crate::OpenedFolder,
    path: &Path,
    fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
    after_publish: impl FnOnce(&Path),
) -> io::Result<u64> {
    use std::io::{Read, Seek};

    folder.check()?;
    let (tmp, mut file) = create_temp(path, false)?;
    let (n, checksum) = {
        let inner = ChecksumWriter::new(io::BufWriter::new(&mut file));
        let mut writer = Limited { inner, n: 0, limit: FAIL_AFTER.with(Cell::get) };
        fill(&mut writer)?;
        writer.flush()?;
        (writer.n, writer.inner.checksum.finalize())
    };
    sync_file(&file)?;
    file.rewind()?;
    let mut read_back = ChecksumWriter::new(io::sink());
    let read = io::copy(&mut (&file).take(n.saturating_add(1)), &mut read_back)?;
    if read != n || read_back.checksum.finalize() != checksum {
        return Err(io::Error::other("the written file reads back different (failing drive or connection?)"));
    }
    // After a rename or a hard link the name holds the staged file itself; after the in-place
    // fallback it holds a file of its own, which is checked through the handle that created it.
    let created = publish_catalog_recovery(folder, &tmp, &file, path, || {})?;
    after_publish(&tmp);
    folder.check()?;
    crate::store::check_held_file(path, created.as_ref().unwrap_or(&file), "the published catalog recovery file was replaced")?;
    Ok(n)
}

fn check_recovery_stage(folder: &crate::OpenedFolder, tmp: &Path, file: &File) -> io::Result<()> {
    folder.check()?;
    crate::store::check_held_file(tmp, file, "the recovery staging file was replaced")
}

/// Give the staged file `file` (at `tmp`) the name `path` without replacing an entry: a no-replace
/// rename, else a hard link, else (FAT/exFAT and other volumes with neither) an exclusive create of
/// `path` that the staged bytes are copied into ([`publish_catalog_recovery_in_place`]). Returns
/// the handle of the file created in place, or `None` when `path` names the staged file itself.
fn publish_catalog_recovery(
    folder: &crate::OpenedFolder,
    tmp: &Path,
    file: &File,
    path: &Path,
    before_publish: impl FnOnce(),
) -> io::Result<Option<File>> {
    check_recovery_stage(folder, tmp, file)?;
    before_publish();
    match rename_recovery_no_replace(tmp, path) {
        Ok(()) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            check_recovery_stage(folder, tmp, file)?;
            match fs::hard_link(tmp, path) {
                Ok(()) => Ok(None),
                Err(link_error) if recovery_hard_link_unsupported(&link_error) => {
                    check_recovery_stage(folder, tmp, file)?;
                    publish_catalog_recovery_in_place(folder, file, path).map(Some)
                }
                Err(link_error) => Err(link_error),
            }
        }
        Err(e) => Err(e),
    }
}

/// Create `path` exclusively (`AlreadyExists` when it is taken; nothing is replaced), copy the
/// complete staged file `staged` into it, sync it and read it back. A crash part-way leaves a file
/// shorter than the kept bytes, which a reader takes for another copy and skips, never for this
/// one. A failure removes the partly written file through the handle that created it, never by a
/// name that may have been reused. Returns that handle so the caller can check the name against it.
fn publish_catalog_recovery_in_place(folder: &crate::OpenedFolder, staged: &File, path: &Path) -> io::Result<File> {
    use std::io::{Read, Seek};

    folder.check()?;
    let mut out = OpenOptions::new().read(true).write(true).create_new(true).open(path)?;
    let copied = (|| {
        let mut source = staged;
        source.rewind()?;
        let (n, checksum) = {
            let mut written = ChecksumWriter::new(io::BufWriter::new(&mut out));
            let n = io::copy(&mut source, &mut written)?;
            written.flush()?;
            (n, written.checksum.finalize())
        };
        if n != staged.metadata()?.len() {
            return Err(io::Error::other("the staged catalog recovery file changed while it was copied"));
        }
        sync_file(&out)?;
        out.rewind()?;
        let mut read_back = ChecksumWriter::new(io::sink());
        let read = io::copy(&mut (&out).take(n.saturating_add(1)), &mut read_back)?;
        if read != n || read_back.checksum.finalize() != checksum {
            return Err(io::Error::other("the written file reads back different (failing drive or connection?)"));
        }
        Ok(())
    })();
    if let Err(e) = copied {
        return match discard_by_handle(path, &out) {
            Ok(()) => Err(e),
            Err(d) => Err(io::Error::other(format!("{e}; could not remove the partly written {} ({d})", path.display()))),
        };
    }
    sync_dir(parent_of(path));
    Ok(out)
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_recovery_no_replace(tmp: &Path, path: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use rustix::io::Errno;

    match renameat_with(CWD, tmp, CWD, path, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(e) if [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::XDEV].contains(&e) => Err(unsupported_recovery_storage()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn rename_recovery_no_replace(_: &Path, _: &Path) -> io::Result<()> {
    Err(unsupported_recovery_storage())
}

fn recovery_hard_link_unsupported(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        const ERROR_INVALID_FUNCTION: i32 = 1;
        const ERROR_NOT_SUPPORTED: i32 = 50;
        const ERROR_CALL_NOT_IMPLEMENTED: i32 = 120;
        matches!(error.raw_os_error(), Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_CALL_NOT_IMPLEMENTED))
    }
    #[cfg(not(windows))]
    {
        error.kind() == io::ErrorKind::Unsupported
    }
}

fn unsupported_recovery_storage() -> io::Error {
    let storage = if cfg!(windows) {
        "local NTFS drive"
    } else if cfg!(any(target_os = "linux", target_os = "android", target_vendor = "apple")) {
        "local drive with reliable file identities and support for hard links or exclusive rename"
    } else {
        "local drive with reliable file identities and support for hard links"
    };
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "This storage cannot safely create a catalog recovery file. Copy the whole library to a {storage}, keep the original, and open the copy."
        ),
    )
}

struct ChecksumWriter<W> {
    inner: W,
    checksum: crc32fast::Hasher,
}

impl<W: Write> ChecksumWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, checksum: crc32fast::Hasher::new() }
    }
}

impl<W: Write> Write for ChecksumWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.checksum.update(&buf[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// A new, empty temp file next to `path` (hidden, unique in this process and folder). When
/// `private`, it is created readable by its owner only (`0600` on Unix) before any byte is written.
fn create_temp(path: &Path, private: bool) -> io::Result<(PathBuf, File)> {
    static N: AtomicU64 = AtomicU64::new(0);
    if path.file_name().is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a file path", path.display())));
    }
    let dir = parent_of(path);
    for _ in 0..1000 {
        let tmp = dir.join(format!(".lightcraft-{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        match options.open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("no free temp file name in {}", dir.display())))
}

/// Write a temp file next to `path` with what `fill` writes, synced to disk when `sync`. On
/// failure the temp file is removed. Returns its path, length and open handle.
fn write_temp(path: &Path, sync: bool, private: bool, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<(PathBuf, u64, File)> {
    let (tmp, file) = create_temp(path, private)?;
    let r = (|| {
        let limit = FAIL_AFTER.with(Cell::get);
        let mut w = Limited { inner: io::BufWriter::with_capacity(1 << 20, file), n: 0, limit };
        fill(&mut w)?;
        w.flush()?;
        let n = w.n;
        let f = w.inner.into_inner().map_err(|e| e.into_error())?;
        if sync {
            sync_file(&f)?;
        }
        Ok((n, f))
    })();
    match r {
        Ok((n, file)) => Ok((tmp, n, file)),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Replace (or create) `path` with `data` atomically and durably; see the module docs. The
/// folder must exist.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    write_atomic_with(path, &mut |w| w.write_all(data)).map(|_| ())
}

/// [`write_atomic`] for `data` made from what `path` held when the caller read it. On Windows a rename that another
/// program's open file refused is tried again (see [`rename_over`]); here only while `unchanged()` is true, which is
/// asked after each wait, right before the next try. When it is false, the save stops with the refusal, the old file
/// untouched, and the caller reads the file again before it decides anew. (A check and the rename after it can't be
/// one step: a save in those few instants is not seen.) Elsewhere nothing is retried and `unchanged` is not asked.
pub fn write_atomic_if_unchanged(path: &Path, data: &[u8], unchanged: &mut dyn FnMut() -> bool) -> io::Result<()> {
    replace_waiting_while(path, true, false, &mut |w| w.write_all(data), &mut wait_before_retry, unchanged).map(|_| ())
}

/// [`write_atomic`] with streamed content: `fill` writes it (an error aborts and leaves the old
/// file). Returns the length written.
pub fn write_atomic_with(path: &Path, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
    replace_with(path, true, false, fill)
}

/// [`write_atomic`] for a secret (an API key): the temp file is created readable by its owner only
/// (`0600` on Unix) before any byte is written, so the content is never readable by other users,
/// not even while it is written. Elsewhere the folder's permissions apply.
pub fn write_atomic_private(path: &Path, data: &[u8]) -> io::Result<()> {
    replace_with(path, true, true, &mut |w| w.write_all(data)).map(|_| ())
}

/// Replace (or create) `path` with `data` atomically but **without syncing** it to disk — only for
/// outputs that can always be recreated (exports, renders, screenshots); see the module docs.
/// Anything that can't be made again goes through [`write_atomic`].
pub fn write_atomic_nosync(path: &Path, data: &[u8]) -> io::Result<()> {
    write_atomic_nosync_with(path, &mut |w| w.write_all(data)).map(|_| ())
}

/// [`write_atomic_nosync`] with streamed content: `fill` writes it (an error aborts and leaves the
/// old file). Returns the length written.
pub fn write_atomic_nosync_with(path: &Path, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
    replace_with(path, false, false, fill)
}

/// Temp file (synced when `sync`) renamed over `path`, then the folder synced when `sync`.
fn replace_with(path: &Path, sync: bool, private: bool, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
    replace_waiting(path, sync, private, fill, &mut wait_before_retry)
}

/// [`replace_with`], with `wait` called before each new try of a Windows rename. The temp file's handle is kept until the
/// end: the retry and the cleanup go by it, so a file that came to the temp name meanwhile is neither published nor removed.
fn replace_waiting(
    path: &Path,
    sync: bool,
    private: bool,
    fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
    wait: &mut dyn FnMut(std::time::Duration),
) -> io::Result<u64> {
    replace_waiting_while(path, sync, private, fill, wait, &mut || true)
}

/// [`replace_waiting`], where a refused Windows rename is also tried again only while `unchanged` says that what the
/// caller made `data` from is still what `path` holds. It is asked after each wait, right before the next try.
fn replace_waiting_while(
    path: &Path,
    sync: bool,
    private: bool,
    fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
    wait: &mut dyn FnMut(std::time::Duration),
    unchanged: &mut dyn FnMut() -> bool,
) -> io::Result<u64> {
    let (tmp, n, file) = write_temp(path, sync, private, fill)?;
    // (a panic from `wait`, a test hook, must not leave the staged copy behind either)
    let mut cleanup = DiscardOnUnwind { tmp: &tmp, file: &file, armed: true };
    #[cfg(windows)]
    let renamed = rename_retrying(&tmp, path, Some(&file), false, wait, unchanged);
    #[cfg(not(windows))]
    let renamed = {
        let _ = (wait, unchanged);
        fs::rename(&tmp, path)
    };
    cleanup.armed = false;
    drop(cleanup);
    if let Err(e) = renamed {
        discard_temp(&tmp, &file);
        return Err(e);
    }
    drop(file);
    if sync {
        sync_dir(parent_of(path));
    }
    Ok(n)
}

/// Removes the temp file ([`discard_temp`]) when dropped while still `armed`: a save that unwound before it was renamed.
struct DiscardOnUnwind<'a> {
    tmp: &'a Path,
    file: &'a File,
    armed: bool,
}

impl Drop for DiscardOnUnwind<'_> {
    fn drop(&mut self) {
        if self.armed {
            discard_temp(self.tmp, self.file);
        }
    }
}

/// Remove the temp file of a save that failed, never a file that came to the temp name since. On Windows by its handle
/// (it goes when the caller's handle closes, whatever the name is by then); only where that is refused and the volume
/// gives no file ID is it removed by name, as nothing else can be done there. Elsewhere by name, while that still names
/// the file.
fn discard_temp(tmp: &Path, file: &File) {
    #[cfg(windows)]
    if discard_open_output(file).is_err() && open_file_id(file).is_none() {
        let _ = fs::remove_file(tmp);
    }
    #[cfg(not(windows))]
    if crate::store::check_held_file(tmp, file, "the temp file was replaced").is_ok() {
        let _ = fs::remove_file(tmp);
    }
}

/// `fs::rename` of a finished temp file over `path`. Windows refuses it while another program (a virus scanner, the
/// search indexer, a backup) has either file open; that is mostly over in a moment, so it is tried again a few times,
/// for about a third of a second in all (issue #6940). It stops when `path` was changed during a wait: that change is
/// newer than what the caller read. A temp file under a fixed name is given as `staged`, held open: it also stops when
/// `tmp` can't be shown to be that file still (the folder or the name may belong to something else by then).
pub(crate) fn rename_over(tmp: &Path, path: &Path, staged: Option<&File>) -> io::Result<()> {
    #[cfg(windows)]
    return rename_when_free(tmp, path, staged, &mut wait_before_retry);
    #[cfg(not(windows))]
    {
        let _ = staged;
        fs::rename(tmp, path)
    }
}

/// [`rename_over`], with `wait` called before each new try.
#[cfg(windows)]
fn rename_when_free(tmp: &Path, path: &Path, staged: Option<&File>, wait: &mut dyn FnMut(std::time::Duration)) -> io::Result<()> {
    rename_retrying(tmp, path, staged, true, wait, &mut || true)
}

/// The retrying rename. With `staged`, it stops when `tmp` is shown to be another file than that handle. When `strict`,
/// a name that can't be shown to be the handle's file (the volume gives no file ID) counts as another file; otherwise
/// the retry goes on there, so that files on such volumes are still saved.
#[cfg(windows)]
fn rename_retrying(
    tmp: &Path,
    path: &Path,
    staged: Option<&File>,
    strict: bool,
    wait: &mut dyn FnMut(std::time::Duration),
    unchanged: &mut dyn FnMut() -> bool,
) -> io::Result<()> {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let version = || fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()));
    // (a read-only file or a folder at that name is refused with the same errors, and stays refused)
    let refuses_for_good = || fs::symlink_metadata(path).is_ok_and(|m| !m.is_file() || m.permissions().readonly());
    let before = version();
    for ms in [10, 20, 40, 80, 160] {
        let e = match fs::rename(tmp, path) {
            Err(e) => e,
            done => return done,
        };
        let held = match e.raw_os_error() {
            // (a missing target: the held file is the temp file)
            Some(ERROR_SHARING_VIOLATION) => !refuses_for_good(),
            Some(ERROR_ACCESS_DENIED) => fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !m.permissions().readonly()),
            _ => false,
        };
        if !held {
            return Err(e);
        }
        wait(std::time::Duration::from_millis(ms));
        let replaced = staged.is_some_and(|file| {
            (strict || open_file_id(file).is_some()) && crate::store::check_held_file(tmp, file, "the staging file was replaced").is_err()
        });
        // (the caller's own check last, right before the next try: it may read the file)
        if replaced || version() != before || !unchanged() {
            return Err(e);
        }
    }
    fs::rename(tmp, path)
}

/// Write `data` as the new file `path`: never replaces an existing file (`AlreadyExists`), and
/// the file only appears once it is complete, synced and read back identical.
pub fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    write_new_unique(&mut std::iter::once(path.to_path_buf()), data).map(|_| ())
}

/// Publish complete files in order. The caller holds the export lock across publication
/// and rollback. Keep each handle even when the rename fallback consumes the temp name. When
/// a publish fails, every earlier file that still is ours is removed and the publish error is
/// returned with its kind (`AlreadyExists` included). When the rollback leaves a published file
/// behind, the error is an [`IncompleteRollback`] instead (kind `Other`), naming the files that
/// remain, so a caller never takes it for a plain collision.
///
/// A member needs a file ID to be verified before rollback removes it. Where the destination
/// supplies none (some Windows volumes), a group of several files is refused before anything is
/// published, but a single file has nothing to roll back and is published without one
/// ([`publish_unidentified`]).
pub fn write_new_group(files: &[(&Path, &[u8])]) -> io::Result<()> {
    write_group(files, false)
}

/// [`write_new_group`] for files that must survive a crash (an edit copy that becomes a library
/// photo): each file is synced before it is published, and the folders after, as [`write_new`]
/// does. A single file on a destination without file IDs is published the same way as there.
pub fn write_new_group_durable(files: &[(&Path, &[u8])]) -> io::Result<()> {
    write_group(files, true)
}

/// On Windows NTFS, creating a hard link while an unsynced writable handle is still open copies a
/// stale 0-byte length into the new link's directory entry (issue #6782). Reopening read-only by
/// handle and closing the writable handle commits the length and timestamps before `hard_link`
/// runs, without calling `FlushFileBuffers` or touching the path, while keeping an open handle for
/// file-ID verification and handle-based discard. When the reopen is refused, the writable handle
/// is kept and the file is synced before it is published, as a durable write is (a `durable` file
/// is synced already). An error is that sync failing: the temp file is discarded, by its handle or
/// by `tmp` only while that still names it.
#[cfg(windows)]
fn finish_temp_writes(tmp: &Path, file: File, durable: bool) -> io::Result<File> {
    let refused = match reopen_read_only(&file) {
        Ok(read_only) => {
            drop(file);
            return Ok(read_only);
        }
        Err(e) => e,
    };
    log::warn!("{}: could not reopen it for reading only ({refused}); publishing it synced", tmp.display());
    if !durable && let Err(e) = sync_file(&file) {
        // Never a name that something else may hold by now: by the handle when that is allowed
        // (it needs a reopen too, which was just refused), else by name only while it still names
        // this file. Otherwise only a hidden temp file is left, as after other failed discards.
        let _ = discard_by_handle(tmp, &file).or_else(|_| if names_handle(tmp, &file) { fs::remove_file(tmp) } else { Ok(()) });
        return Err(e);
    }
    Ok(file)
}

/// [`lightcraft_wincolor::reopen_read_only`]; in this crate's tests, refused under `REFUSE_REOPEN`.
#[cfg(windows)]
fn reopen_read_only(file: &File) -> io::Result<File> {
    #[cfg(test)]
    {
        if REFUSE_REOPEN.with(Cell::get) {
            return Err(io::Error::other("reopen refused (injected fault)"));
        }
    }
    lightcraft_wincolor::reopen_read_only(file)
}

/// Whether the volume of the folder `dir` allows the read-only reopen [`write_new_group`] makes on
/// Windows; where it is refused, each file is synced instead. For tests that count syncs.
#[cfg(all(windows, any(test, feature = "fault-injection")))]
#[doc(hidden)]
pub fn reopens_read_only(dir: &Path) -> io::Result<bool> {
    let (probe, file) = create_temp(&dir.join("probe"), false)?;
    let allowed = lightcraft_wincolor::reopen_read_only(&file).is_ok();
    drop(file);
    fs::remove_file(probe)?;
    Ok(allowed)
}

fn write_group(files: &[(&Path, &[u8])], durable: bool) -> io::Result<()> {
    let mut staged = Vec::new();
    let result = (|| {
        for &(path, data) in files {
            let (tmp, _, file) = write_temp(path, durable, false, &mut |w| w.write_all(data))?;
            #[cfg(windows)]
            let file = finish_temp_writes(&tmp, file, durable)?;
            if !output_identified(&file) {
                if files.len() == 1 {
                    publish_unidentified(&tmp, path, &file, data, durable, &|| {})?;
                    sync_published(files, durable);
                    return Ok(());
                }
                return Err(discard_unidentified_output(&tmp, &file));
            }
            staged.push((tmp, path, file));
        }
        for (i, (tmp, path, _)) in staged.iter().enumerate() {
            if let Err(error) = publish_new(tmp, path) {
                // Finish the whole rollback; keep the publish error (its kind drives Unique and
                // Skip) only when nothing published is left behind.
                let mut remaining = Vec::new();
                for (_, path, file) in staged[..i].iter().rev() {
                    if names_handle(path, file)
                        && let Err(e) = remove_published(path)
                    {
                        remaining.push((path.to_path_buf(), e));
                    }
                }
                if remaining.is_empty() {
                    return Err(error);
                }
                return Err(io::Error::other(IncompleteRollback { cause: error, remaining }));
            }
        }
        sync_published(files, durable);
        Ok(())
    })();
    for (tmp, _, file) in staged {
        if names_handle(&tmp, &file) {
            let _ = fs::remove_file(tmp);
        }
    }
    result
}

/// Make the new names of a durable group durable (their folders).
fn sync_published(files: &[(&Path, &[u8])], durable: bool) {
    if durable {
        for &(path, _) in files {
            sync_dir(parent_of(path));
        }
    }
}

/// [`write_new_group`] failed and its rollback could not remove files it had already published:
/// they are still on disk, beside whatever took the name that failed. Wrapped in an `io::Error`
/// of kind `Other` (find it with `get_ref` and `downcast_ref`), never `AlreadyExists`, so Unique
/// and Skip don't take it for a collision.
#[derive(Debug)]
pub struct IncompleteRollback {
    /// Why publication failed.
    pub cause: io::Error,
    /// The published files the rollback left behind, each with why it could not be removed.
    pub remaining: Vec<(PathBuf, io::Error)>,
}

impl std::fmt::Display for IncompleteRollback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}; incomplete rollback, still on disk:", self.cause)?;
        for (i, (path, e)) in self.remaining.iter().enumerate() {
            write!(f, "{} {} ({e})", if i == 0 { "" } else { "," }, path.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for IncompleteRollback {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// Rollback's removal of a published file, failing under [`fail_rollback_removals`].
fn remove_published(path: &Path) -> io::Result<()> {
    #[cfg(feature = "fault-injection")]
    {
        if FAIL_ROLLBACK.with(Cell::get) {
            return Err(io::Error::other("removal failed (injected fault)"));
        }
    }
    fs::remove_file(path)
}

/// Whether the new file behind `file` has an identity to verify it by before a rollback removes
/// it: on Windows a file ID from the destination ([`open_file_id`]); elsewhere always (device and
/// inode). Never under [`without_file_ids`].
fn output_identified(file: &File) -> bool {
    #[cfg(feature = "fault-injection")]
    {
        if NO_FILE_IDS.with(Cell::get) {
            return false;
        }
    }
    #[cfg(windows)]
    {
        open_file_id(file).is_some()
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        true
    }
}

/// Publish the single complete temp file `tmp` (opened as `file`, holding `data`) as `path` on a
/// destination that supplies no file ID to verify a name by. A single file has nothing to roll
/// back. `path` is given only while free, and nothing is ever renamed over it: a hard link, or else
/// ([`write_in_place`]) an exclusive create of `path` that `data` is then written into. A taken
/// name is `AlreadyExists` with nothing replaced. The only entries removed are the temp file and a
/// partly written `path`, each through the handle that made it. `before_claim` runs just before the
/// exclusive create (a test hook). With `durable` the data is synced before it is taken for
/// published.
fn publish_unidentified(tmp: &Path, path: &Path, file: &File, data: &[u8], durable: bool, before_claim: &dyn Fn()) -> io::Result<()> {
    let result = match hard_link(tmp, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        // no hard links on this volume, or any other hard-link failure, as in `publish_new`
        Err(_) => {
            before_claim();
            write_in_place(path, data, durable)
        }
    };
    // The temp name still names the new file: discard it by its handle (a failure leaves only a
    // hidden temp file, as other writes here do).
    let _ = discard_by_handle(tmp, file);
    result
}

/// Create `path` exclusively (`AlreadyExists` when it is taken; nothing is replaced) and write
/// `data` into it. Unlike a rename, the file shows under its name while it is written, and a process
/// that dies part-way leaves it short. A write that fails removes the file through the handle that
/// created it ([`discard_by_handle`]), never whatever may have the name by then.
fn write_in_place(path: &Path, data: &[u8], durable: bool) -> io::Result<()> {
    let out = OpenOptions::new().read(true).write(true).create_new(true).open(path)?;
    let written = (|| {
        let mut w = Limited { inner: &out, n: 0, limit: FAIL_AFTER.with(Cell::get) };
        w.write_all(data)?;
        w.flush()?;
        if durable { sync_file(&out) } else { Ok(()) }
    })();
    let Err(e) = written else { return Ok(()) };
    match discard_by_handle(path, &out) {
        Ok(()) => Err(e),
        Err(d) => Err(io::Error::other(format!("{e}; could not remove the partly written {} ({d})", path.display()))),
    }
}

/// Remove the new file `file`, opened as `path`, never by a name that may have been reused since:
/// on Windows by its handle ([`discard_open_output`]); elsewhere by `path` only while it still
/// names `file` (device and inode).
fn discard_by_handle(path: &Path, file: &File) -> io::Result<()> {
    #[cfg(windows)]
    {
        let _ = path;
        discard_open_output(file)
    }
    #[cfg(not(windows))]
    {
        if names_handle(path, file) { fs::remove_file(path) } else { Ok(()) }
    }
}

/// [`write_new`] under the first free name of `candidates` (all in the same folder, e.g.
/// `IMG_1.dng`, `IMG_1-2.dng`, …): the file is written once and then given the first name that
/// is not taken. Returns that name; `AlreadyExists` when every candidate is taken.
pub fn write_new_unique(candidates: &mut dyn Iterator<Item = PathBuf>, data: &[u8]) -> io::Result<PathBuf> {
    write_new_unique_open(candidates, data).map(|(path, _)| path)
}

/// Like [`write_new_unique`], also returns the verified file handle so a caller can track the
/// file it created even if the name is reused later.
pub fn write_new_unique_open(candidates: &mut dyn Iterator<Item = PathBuf>, data: &[u8]) -> io::Result<(PathBuf, File)> {
    let mut candidates = candidates.peekable();
    let Some(first) = candidates.peek().cloned() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no file name to write"));
    };
    let (tmp, _, mut file) = write_temp(&first, true, false, &mut |w| w.write_all(data))?;
    #[cfg(windows)]
    require_new_output_id(&tmp, &file)?;
    let r = (|| {
        // Kept (issue #134 point 4): these files replace raws (Convert / Copy as DNG) or become
        // library photos (merges). On a local disk the read usually comes from the cache, but on a
        // network volume it can go back to the server, and next to encoding a DNG it costs little.
        if !same_content(&tmp, &mut file, data)? {
            return Err(io::Error::other("the written file reads back different (failing drive or connection?)"));
        }
        for path in candidates.by_ref().take(100_000) {
            match publish_new(&tmp, &path) {
                Ok(()) => {
                    sync_dir(parent_of(&path));
                    return Ok(path);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{}: no free file name", first.display())))
    })();
    // after a hard link the temp name is a second name of the new file; after a rename it's gone
    if names_handle(&tmp, &file) {
        let _ = fs::remove_file(&tmp);
    }
    let path = r?;
    if !names_handle(&path, &file) {
        return Err(io::Error::other("the published file changed during verification"));
    }
    Ok((path, file))
}

/// Give the complete temp file `tmp` (in the same folder) the name `path`, unless that is taken
/// (`AlreadyExists`): a hard link, or, when the hard link fails for any other reason (no hard
/// links on the volume, but also a permission error or too many links), [`publish_new_by_rename`].
/// After a hard link `tmp` is a second name of the file; after the fallback it is gone. If the
/// process dies during the fallback, `path` can be left as an empty file: a reader must not take
/// an empty file for a complete one.
pub fn publish_new(tmp: &Path, path: &Path) -> io::Result<()> {
    match hard_link(tmp, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        // no hard links on this volume (FAT/exFAT, some shares), or any other hard-link failure
        Err(_) => {
            publish_new_by_rename(tmp, path, &|| {})?;
            #[cfg(feature = "fault-injection")]
            FALLBACK_PUBLISHES.with(|c| c.set(c.get() + 1));
            Ok(())
        }
    }
}

/// [`publish_new`] for a caller that recognises its own reservation: when the hard link fails, the
/// name is claimed by an exclusive create that holds `reservation`, and the complete temp file is
/// then renamed over it. A crash or a failed rename leaves that reservation under the name and it is
/// never removed here (by then the name may hold someone else's file): the caller recognises it by
/// its content and may replace it. A reservation this call could not finish writing is removed at
/// once: it holds no data, so nothing is lost (a caller that recognises a part of `reservation`
/// would take it for its own as well).
pub fn publish_new_reserved(tmp: &Path, path: &Path, reservation: &[u8]) -> io::Result<()> {
    match hard_link(tmp, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => {
            let mut claim = OpenOptions::new().write(true).create_new(true).open(path)?;
            if let Err(e) = claim.write_all(reservation) {
                drop(claim);
                let _ = fs::remove_file(path);
                return Err(e);
            }
            drop(claim);
            fs::rename(tmp, path)?;
            #[cfg(feature = "fault-injection")]
            FALLBACK_PUBLISHES.with(|c| c.set(c.get() + 1));
            Ok(())
        }
    }
}

/// `fs::hard_link`, failing as on a volume without hard links under `without_hard_links` (in a
/// build with the `fault-injection` feature).
fn hard_link(tmp: &Path, path: &Path) -> io::Result<()> {
    #[cfg(feature = "fault-injection")]
    {
        if NO_HARD_LINKS.with(Cell::get) {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
    }
    fs::hard_link(tmp, path)
}

/// Fallback of [`publish_new`]: reserve the name with an exclusive create (atomic, so a file that
/// appears at the same time is never replaced), then rename the complete temp file over our own
/// empty placeholder. `before_claim` runs just before the name is claimed (a test hook).
///
/// That guarantee holds against other writers that also create names exclusively (as everything in
/// a library folder does). A process that deletes or replaces our placeholder between the claim and
/// the rename would have its file replaced, and a failed rename removes whatever then has the name.
fn publish_new_by_rename(tmp: &Path, path: &Path, before_claim: &dyn Fn()) -> io::Result<()> {
    before_claim();
    OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(e) = fs::rename(tmp, path) {
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Does the open file hold exactly `data`?
fn same_content(path: &Path, f: &mut File, data: &[u8]) -> io::Result<bool> {
    use std::io::Read;
    if !names_handle(path, f) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the verification path no longer names the written file"));
    }
    f.rewind()?;
    if f.metadata()?.len() != data.len() as u64 {
        return Ok(false);
    }
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0usize;
    loop {
        let k = match f.read(&mut buf) {
            Ok(0) => return Ok(at == data.len()),
            Ok(k) => k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if data.get(at..at + k) != buf.get(..k) {
            return Ok(false);
        }
        at += k;
    }
}

#[cfg(windows)]
pub fn open_file_id(file: &File) -> Option<(u64, [u8; 16])> {
    // FAT and some shares provide only the older volume and file index pair.
    lightcraft_wincolor::open_file_id(file).or_else(|| {
        let (volume, index) = windows_file_id(file).ok()?;
        (index != 0).then_some((volume, u128::from(index).to_le_bytes()))
    })
}

#[cfg(windows)]
pub use lightcraft_wincolor::discard_open_output;

/// The full 128-bit ID only, without [`open_file_id`]'s fallback to the shorter index, which two files on ReFS can
/// share: for a check where taking two files for one would lose one of them.
#[cfg(windows)]
pub use lightcraft_wincolor::open_file_id as open_full_file_id;

/// A new DNG needs a stable identity for verified publication and cleanup. If the
/// volume provides neither kind of file ID, discard just the file we made by handle.
/// Never compare two unknown IDs as equal or remove an unverified directory entry.
#[cfg(windows)]
pub fn require_new_output_id(path: &Path, file: &File) -> io::Result<()> {
    if open_file_id(file).is_none() {
        return Err(discard_unidentified_output(path, file));
    }
    Ok(())
}

fn discard_unidentified_output(path: &Path, file: &File) -> io::Error {
    let reason = format!("{}: the destination did not provide a file ID for verification", path.display());
    match discard_by_handle(path, file) {
        Ok(()) => io::Error::new(io::ErrorKind::Unsupported, reason),
        Err(e) => io::Error::other(format!("{reason}; could not remove the new file ({e})")),
    }
}

/// Check publication against the handle that passed readback. Never follow a substituted symlink.
pub fn names_handle(path: &Path, file: &File) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.metadata().is_ok_and(|m| m.ino() != 0 && (m.dev(), m.ino()) == (meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        let Some(id) = open_file_id(file) else { return false };
        open_regular(path, OpenOptions::new().read(true)).is_ok_and(|entry| entry.is_some_and(|current| open_file_id(&current) == Some(id)))
    }
    #[cfg(not(any(unix, windows)))]
    {
        file.metadata().is_ok_and(|m| m.len() == meta.len() && m.modified().ok() == meta.modified().ok())
    }
}

/// Remove the directory entry `path` only when it is still the file `file` (an open handle the caller read and
/// verified). See [`remove_entry_if_unchanged`] for how the entry is matched and what race remains.
pub fn remove_file_if_same(path: &Path, file: &File) -> io::Result<()> {
    #[cfg(not(unix))]
    if !names_handle(path, file) {
        return Err(io::Error::other(format!("{} is not the file that was checked any more; it was left in place", path.display())));
    }
    remove_entry_if_unchanged(path, &file.metadata()?)
}

/// Remove the directory entry `path` only when it still has the identity `before` recorded (a file or a link). On
/// Unix the entry is looked at and unlinked relative to one handle on its folder (never following a link at the
/// name), so a folder or ancestor swapped for a link after the check can't send the removal to another file: an entry
/// with another device and inode is refused and stays. Remaining race: the folder is opened from `path` once, so a swap
/// that leaves the very same inode at the same name still passes. Elsewhere the entry's size and modification time are
/// compared just before the removal, which is a check, not a handle (Windows has no unlink-by-folder-handle in std).
pub fn remove_entry_if_unchanged(path: &Path, before: &fs::Metadata) -> io::Result<()> {
    let changed = || io::Error::other(format!("{} is not the file that was checked any more; it was left in place", path.display()));
    #[cfg(unix)]
    {
        use rustix::fs::{AtFlags, Mode, OFlags, statat, unlinkat};
        use std::os::unix::fs::MetadataExt;
        let name = path.file_name().ok_or_else(changed)?;
        let folder = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let dir = rustix::fs::open(folder, directory_access() | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        let entry = statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if before.ino() == 0 || (entry.st_ino, entry.st_dev as u64) != (before.ino(), before.dev()) {
            return Err(changed());
        }
        Ok(unlinkat(&dir, name, AtFlags::empty())?)
    }
    #[cfg(not(unix))]
    {
        let now = fs::symlink_metadata(path)?;
        if now.len() != before.len() || now.modified().ok() != before.modified().ok() {
            return Err(changed());
        }
        fs::remove_file(path)
    }
}

/// Remove `path` through a handle on its folder that was opened without following a link at the folder's own name
/// (the folder of a cache shard that was swapped for a link after a listing is refused, never walked into). The folder's
/// ancestors are resolved as the caller named them. Elsewhere the folder is looked at first (no handle is available).
pub fn remove_file_in_real_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let (dir, name) = open_real_parent(path)?;
        Ok(rustix::fs::unlinkat(&dir, name, rustix::fs::AtFlags::empty())?)
    }
    #[cfg(not(unix))]
    {
        require_real_parent(path)?;
        fs::remove_file(path)
    }
}

/// [`remove_file_in_real_dir`] for a file of the cache `root`: a file directly in `root` (a flat legacy name) is
/// removed as named, since `root` is the user's choice and may be a link; a file in a shard folder is not removed
/// through a shard that is a link.
pub fn remove_file_in_shard(root: &Path, path: &Path) -> io::Result<()> {
    if path.parent() == Some(root) { fs::remove_file(path) } else { remove_file_in_real_dir(path) }
}

/// Rename `from` to `to`, which must be in the same folder, relative to one handle on that folder opened without
/// following a link at its name (see [`remove_file_in_real_dir`]).
pub fn rename_in_real_dir(from: &Path, to: &Path) -> io::Result<()> {
    if from.parent() != to.parent() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "both names must be in one folder"));
    }
    #[cfg(unix)]
    {
        let (dir, name) = open_real_parent(from)?;
        let to_name = to.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        Ok(rustix::fs::renameat(&dir, name, &dir, to_name)?)
    }
    #[cfg(not(unix))]
    {
        require_real_parent(from)?;
        fs::rename(from, to)
    }
}

/// Relative operations only require search permission on the containing directory.
#[cfg(unix)]
fn directory_access() -> rustix::fs::OFlags {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    return rustix::fs::OFlags::PATH;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    return rustix::fs::OFlags::RDONLY;
}

/// The folder of `path`, opened as a directory and never through a link at its own name, and `path`'s file name.
#[cfg(unix)]
fn open_real_parent(path: &Path) -> io::Result<(rustix::fd::OwnedFd, &std::ffi::OsStr)> {
    use rustix::fs::{Mode, OFlags};
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let folder = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = rustix::fs::open(folder, directory_access() | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
    Ok((dir, name))
}

#[cfg(not(unix))]
fn require_real_parent(path: &Path) -> io::Result<()> {
    let folder = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if fs::symlink_metadata(folder)?.is_dir() { Ok(()) } else { Err(io::Error::other(format!("{} is a link, not a folder", folder.display()))) }
}

/// A folder held open, so that names made inside it all resolve against that one folder, however the folders above it
/// are renamed or replaced by links afterwards (issue: a path checked and then written again is resolved twice).
/// On Linux the names are `/proc/self/fd/N/<name>`, which stay with the open folder; elsewhere the folder's resolved
/// path, which narrows the window to the moment it was resolved but doesn't close it.
pub struct PinnedFolder {
    shown: PathBuf,
    base: PathBuf,
    real: PathBuf,
    _handle: Option<File>,
}

impl PinnedFolder {
    /// Pin the existing folder `folder` (a link in its path is followed now, once).
    pub fn open(folder: &Path) -> io::Result<Self> {
        Self::open_with(folder, true)
    }

    /// [`Self::open`], refusing a folder that is itself a link (the shard of a cache): links above it are followed.
    pub fn open_real(folder: &Path) -> io::Result<Self> {
        Self::open_with(folder, false)
    }

    /// Pin `folder`, a shard folder of the cache `root` (or `root` itself, which is the user's choice and may be a link):
    /// a shard that is a link is refused.
    pub fn open_shard(root: &Path, folder: &Path) -> io::Result<Self> {
        Self::open_with(folder, folder == root)
    }

    fn open_with(folder: &Path, follow: bool) -> io::Result<Self> {
        let folder = if folder.as_os_str().is_empty() { Path::new(".") } else { folder };
        let shown = folder.to_path_buf();
        if !follow && fs::symlink_metadata(folder)?.file_type().is_symlink() {
            return Err(io::Error::other(format!("{} is a link, not a folder", folder.display())));
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::OpenOptionsExt;
            let mut options = OpenOptions::new();
            options.read(true);
            let nofollow = if follow { 0 } else { libc::O_NOFOLLOW };
            options.custom_flags(libc::O_PATH | libc::O_DIRECTORY | nofollow);
            let handle = options.open(folder)?;
            if !handle.metadata()?.is_dir() {
                return Err(io::Error::new(io::ErrorKind::NotADirectory, format!("{} is not a folder", folder.display())));
            }
            let base = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
            // without /proc the folder is resolved once, here
            if let Ok(real) = fs::read_link(&base) {
                return Ok(Self { shown, base, real, _handle: Some(handle) });
            }
        }
        let real = fs::canonicalize(folder)?;
        Ok(Self { base: real.clone(), real, shown, _handle: None })
    }

    /// The path to operate on for the entry `name` of the folder.
    pub fn entry(&self, name: &std::ffi::OsStr) -> PathBuf {
        self.base.join(name)
    }

    /// The pinned folder's resolved path now plus `name`: what another process (the desktop, asked to check a target) can
    /// resolve. Writes go through [`Self::entry`], which stays with the folder this names.
    pub fn resolved(&self, name: &std::ffi::OsStr) -> PathBuf {
        self.real.join(name)
    }

    /// The path as the caller named it, for messages.
    pub fn shown(&self, name: &std::ffi::OsStr) -> PathBuf {
        self.shown.join(name)
    }

    /// `text` with the pinned folder's working path replaced by the folder as named (error messages made from
    /// [`Self::entry`] paths).
    pub fn explain(&self, text: String) -> String {
        text.replace(&*self.base.to_string_lossy(), &self.shown.to_string_lossy())
    }
}

/// Do `a` and `b` name the same existing file (through hard links, symlinks, `..`,
/// case-insensitive names)?
pub fn same_file(a: &Path, b: &Path) -> bool {
    compare_files(a, b, false).unwrap_or(false)
}

/// [`same_file`] for a check that must not let an unknown identity pass: `Err` when the metadata
/// of either path cannot be read for a reason other than the path not existing (for example a
/// folder it cannot enter), or when both paths exist with the same length but the file identity
/// of either cannot be read (on Windows, when either file cannot be opened or reports file index 0). A path that does not
/// exist is still `Ok(false)`.
pub fn same_file_strict(a: &Path, b: &Path) -> io::Result<bool> {
    compare_files(a, b, true)
}

fn compare_files(a: &Path, b: &Path, strict: bool) -> io::Result<bool> {
    let missing = |e: &io::Error| matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory);
    let (ma, mb) = match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => (ma, mb),
        (Err(e), _) | (_, Err(e)) if strict && !missing(&e) => return Err(e),
        _ => return Ok(false),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(ma.dev() == mb.dev() && ma.ino() == mb.ino())
    }
    #[cfg(not(unix))]
    {
        if ma.len() != mb.len() {
            return Ok(false);
        }
        // A hard link has its own path but shares the volume serial number and file index with
        // its original. A file index of 0 produces an error in strict mode. Lenient mode compares resolved paths.
        // On ReFS two files can share the 64-bit file index, so the lengths are compared first.
        #[cfg(windows)]
        {
            match file_ids(a, b).and_then(|(ia, ib)| same_file_id(ia, ib, strict)) {
                Ok(true) => return Ok(true),
                Ok(_) => {}
                Err(e) if strict => return Err(e),
                Err(_) => {}
            }
        }
        Ok(match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y || x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase(),
            _ => false,
        })
    }
}

/// Open the regular file `path` in place with `opts`, never through a link at that name: a library
/// folder may come from a share, a sync or an archive, and a link planted there would have a write
/// land in, or a read take, a file elsewhere (issue #2552). A link, a FIFO (whose plain open would wait),
/// a device or a folder at the name is refused with a message saying what to do; nothing there is
/// `None`. `opts` must not create or truncate: [`open_or_create_regular`] makes a missing file. "Link" means
/// a symbolic link (on Windows, a symbolic link or a junction): a hard link is a regular file and is opened
/// like one. On Windows other reparse points, such as cloud-file placeholders, count as regular files and are
/// opened as the reparse point itself; that is a known follow-up.
///
/// On Unix the opened file is checked to be the one looked at (same device and inode) before
/// anything is read or written through it, so a link swapped in meanwhile is refused too.
pub fn open_regular(path: &Path, opts: &OpenOptions) -> io::Result<Option<File>> {
    let not_regular = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} is a link or not a regular file; LightCraft won't read or write a library file through one. Remove it or put the real file there.",
                path.display()
            ),
        )
    };
    // looked at first, so that a FIFO (whose plain open would wait) or a device is never opened
    let before = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !before.file_type().is_file() {
        return Err(not_regular());
    }
    // the open itself never follows a link put there since (review of #2637): it fails on Unix, and on
    // Windows it opens the link, which the check of the handle below refuses
    let f = match no_follow(opts).open(path) {
        Ok(f) => f,
        // removed since it was looked at
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if refused_by_the_open(&e) => return Err(not_regular()),
        Err(e) => return Err(e),
    };
    // what was opened, by its handle: a regular file, nothing else, before anything is read or written through it
    let after = f.metadata()?;
    if !after.file_type().is_file() {
        return Err(not_regular());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (after.dev(), after.ino()) != (before.dev(), before.ino()) {
            return Err(io::Error::other(format!("{} changed while it was being opened; try again", path.display())));
        }
    }
    Ok(Some(f))
}

/// `opts` with the system's own no-follow open: `O_NOFOLLOW` on Unix (an open of a link fails with `ELOOP`), with
/// `O_NONBLOCK` so that a FIFO put there since the look never makes the open wait (a regular file ignores it; a FIFO
/// opened to write with no reader fails with `ENXIO`), and on Windows `FILE_FLAG_OPEN_REPARSE_POINT` (the link
/// itself is opened, not what it points to; its handle is no regular file). `opts` itself is left as it is.
fn no_follow(opts: &OpenOptions) -> OpenOptions {
    let o = opts.clone();
    #[cfg(unix)]
    let o = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut o = o;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        o
    };
    #[cfg(windows)]
    let o = {
        use std::os::windows::fs::OpenOptionsExt;
        /// winbase.h's `FILE_FLAG_OPEN_REPARSE_POINT`.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let mut o = o;
        o.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        o
    };
    o
}

/// The open failed because a link is at the name (`O_NOFOLLOW`'s `ELOOP` on Unix) or a FIFO no one reads
/// (`O_NONBLOCK`'s `ENXIO`).
fn refused_by_the_open(e: &io::Error) -> bool {
    #[cfg(unix)]
    return matches!(e.raw_os_error(), Some(libc::ELOOP | libc::ENXIO));
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

/// [`open_regular`], or, when nothing is at `path`, a new file made exclusively (`create_new`),
/// which neither follows a link planted there meanwhile nor creates its target. `true` when this
/// call made the file.
pub fn open_or_create_regular(path: &Path, opts: &OpenOptions) -> io::Result<(File, bool)> {
    if let Some(f) = open_regular(path, opts)? {
        return Ok((f, false));
    }
    match no_follow(opts).create_new(true).open(path) {
        Ok(f) => Ok((f, true)),
        // made by another program since: opened by the same rules
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => open_regular(path, opts)?.map(|f| (f, false)).ok_or(e),
        Err(e) => Err(e),
    }
}

/// Whether `a` and `b` are one file by their identity on disk alone: the device and inode, or on
/// Windows the 128-bit `FileIdInfo` when both handles report one, and only when neither does the
/// volume serial number and file index (which must not be 0). Unlike [`same_file`], whose Windows
/// fallback compares resolved paths in lower case, two files a folder that tells letter case
/// apart holds as `IMG.JPG` and `img.jpg` are not taken for one by their names. `None` when
/// either identity can't be read (a path that doesn't exist, an inode or legacy file index of 0,
/// only one of the two files reporting a full Windows ID, a platform without an identity).
pub fn same_file_identity(a: &Path, b: &Path) -> Option<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (ma, mb) = (fs::metadata(a).ok()?, fs::metadata(b).ok()?);
        (ma.ino() != 0 && mb.ino() != 0).then_some(ma.dev() == mb.dev() && ma.ino() == mb.ino())
    }
    #[cfg(windows)]
    {
        let (ia, ib) = file_identities(a, b).ok()?;
        same_windows_identity(ia, ib)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (a, b);
        None
    }
}

/// Whether another directory entry could name this file. When the count
/// cannot be read, keep checking other names instead of assuming uniqueness.
pub fn has_multiple_links(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).map_or(true, |m| m.nlink() > 1)
    }
    #[cfg(windows)]
    {
        File::open(path).and_then(|f| winapi_util::file::information(&f)).map_or(true, |i| i.number_of_links() > 1)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        true
    }
}

/// Full Windows file identity (`FileIdInfo` plus legacy 64-bit fallback), so ReFS 64-bit index
/// collisions cannot alias distinct files.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowsIdentity {
    full: Option<(u64, [u8; 16])>,
    legacy: (u64, u64),
}

/// Compare two Windows file identities, preferring full 128-bit `FileIdInfo` when both handles
/// provide it; otherwise fall back to the non-zero legacy 64-bit volume/index pair.
#[cfg(any(windows, test))]
fn same_windows_identity(a: WindowsIdentity, b: WindowsIdentity) -> Option<bool> {
    match (a.full, b.full) {
        (Some(fa), Some(fb)) => Some(fa == fb),
        (None, None) => (a.legacy.1 != 0 && b.legacy.1 != 0).then_some(a.legacy == b.legacy),
        _ => None,
    }
}

/// The full and legacy Windows file identities of `a` and `b`, read while both handles are open.
#[cfg(windows)]
fn file_identities(a: &Path, b: &Path) -> io::Result<(WindowsIdentity, WindowsIdentity)> {
    use winapi_util::Handle;
    let (ha, hb) = (Handle::from_path_any(a)?, Handle::from_path_any(b)?);
    Ok((
        WindowsIdentity { full: lightcraft_wincolor::open_file_id(ha.as_file()), legacy: windows_file_id(&ha)? },
        WindowsIdentity { full: lightcraft_wincolor::open_file_id(hb.as_file()), legacy: windows_file_id(&hb)? },
    ))
}

/// The volume serial number and file index of `a` and `b`, read while both files are open.
#[cfg(windows)]
fn file_ids(a: &Path, b: &Path) -> io::Result<((u64, u64), (u64, u64))> {
    use winapi_util::Handle;
    let (ha, hb) = (Handle::from_path_any(a)?, Handle::from_path_any(b)?);
    Ok((windows_file_id(&ha)?, windows_file_id(&hb)?))
}

#[cfg(windows)]
fn windows_file_id(file: impl winapi_util::AsHandleRef) -> io::Result<(u64, u64)> {
    let info = winapi_util::file::information(file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}

/// The comparison uses each file's volume serial number and file index. Strict mode returns an error for file index 0.
#[cfg(any(windows, test))]
fn same_file_id(a: (u64, u64), b: (u64, u64), strict: bool) -> io::Result<bool> {
    if strict && (a.1 == 0 || b.1 == 0) {
        return Err(io::Error::other("file identity is unavailable"));
    }
    Ok(a.1 != 0 && b.1 != 0 && a == b)
}

/// A file link at `link` to `target`, for the tests of links planted in a library folder.
#[cfg(all(test, unix))]
pub(crate) fn plant_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// A file link at `link` to `target`, for the tests of links planted in a library folder. It needs the
/// symbolic-link privilege or developer mode; without them the test skips.
#[cfg(all(test, windows))]
pub(crate) fn plant_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_shard_swapped_for_a_link_is_never_removed_or_renamed_through() {
        let dir = temp("real-parent");
        let (shard, outside) = (dir.join("ab"), dir.join("outside"));
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("x.jpg"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, &shard).unwrap();
        assert!(remove_file_in_real_dir(&shard.join("x.jpg")).is_err());
        assert!(rename_in_real_dir(&shard.join("x.jpg"), &shard.join("y.jpg")).is_err());
        assert_eq!(fs::read(outside.join("x.jpg")).unwrap(), b"keep");
        fs::remove_file(&shard).unwrap();
        fs::create_dir(&shard).unwrap();
        fs::write(shard.join("x.jpg"), b"x").unwrap();
        rename_in_real_dir(&shard.join("x.jpg"), &shard.join("y.jpg")).unwrap();
        remove_file_in_real_dir(&shard.join("y.jpg")).unwrap();
        assert!(!shard.join("y.jpg").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_pinned_folder_keeps_naming_the_folder_it_opened() {
        let dir = temp("pinned");
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        let pinned = PinnedFolder::open(&a).unwrap();
        // `a` is replaced by a link to `b` after the folder was pinned
        fs::rename(&a, dir.join("a-moved")).unwrap();
        std::os::unix::fs::symlink(&b, &a).unwrap();
        write_atomic_nosync(&pinned.entry("out.txt".as_ref()), b"hi").unwrap();
        assert!(dir.join("a-moved").join("out.txt").exists());
        assert!(!b.join("out.txt").exists());
    }

    /// Another program has the file open for a moment: the save waits for it. A file that stays open, or is read-only,
    /// keeps its content and the save fails, the read-only one without waiting. So it does when that program changed it, or
    /// when the temp file's name came to belong to something else meanwhile (that file is not removed either).
    #[cfg(windows)]
    #[test]
    fn a_file_another_program_has_open_for_a_moment_is_still_replaced() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = temp("held-target");
        let (new, path) = (dir.join("new.tmp"), dir.join("photo.xmp"));
        // (shared for reading and writing, not for deleting)
        let open = || Some(OpenOptions::new().read(true).share_mode(3).open(&path).unwrap());
        fs::write(&new, b"new").unwrap();
        fs::write(&path, b"old").unwrap();

        let (held, mut waits) = (open(), 0);
        assert!(rename_when_free(&new, &path, None, &mut |_| waits += 1).is_err());
        assert!(waits > 1);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        drop(held);

        let read_only = |on| {
            let mut p = fs::metadata(&path).unwrap().permissions();
            p.set_readonly(on);
            fs::set_permissions(&path, p).unwrap();
        };
        read_only(true);
        assert!(rename_when_free(&new, &path, None, &mut |_| panic!("waited for a read-only file")).is_err());
        read_only(false);

        // the temp file held open (error 32) over a read-only file or a folder: no waiting for that either
        let held_new = OpenOptions::new().read(true).share_mode(3).open(&new).unwrap();
        read_only(true);
        assert!(rename_when_free(&new, &path, None, &mut |_| panic!("waited for a read-only file")).is_err());
        read_only(false);
        let folder = dir.join("folder");
        fs::create_dir(&folder).unwrap();
        assert!(rename_when_free(&new, &folder, None, &mut |_| panic!("waited for a folder")).is_err());
        drop(held_new);

        // another file took the temp file's name during the wait: it is not put in place
        let staged = File::open(&new).unwrap();
        let mut held = open();
        let mut replace = |_| {
            held = None;
            fs::rename(&new, dir.join("ours")).unwrap();
            fs::write(&new, b"other").unwrap();
        };
        assert!(rename_when_free(&new, &path, Some(&staged), &mut replace).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        fs::rename(dir.join("ours"), &new).unwrap();

        // the other program saved its own change: that is not overwritten
        let mut held = open();
        let mut change = |_| {
            held = None;
            fs::write(&path, b"theirs").unwrap();
        };
        assert!(rename_when_free(&new, &path, None, &mut change).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"theirs");

        let mut held = open();
        rename_when_free(&new, &path, Some(&staged), &mut |_| held = None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");

        // the general writer keeps its temp file's handle: a file that takes the temp name during the wait is neither put
        // in place of the destination nor removed when the save fails
        fs::write(&path, b"old").unwrap();
        let temp_name = || dir.read_dir().unwrap().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "tmp")).unwrap();
        let mut held = open();
        let mut swapped = None;
        let mut swap = |_| {
            held = None;
            let tmp = temp_name();
            fs::rename(&tmp, dir.join("ours")).unwrap();
            fs::write(&tmp, b"other").unwrap();
            swapped = Some(tmp);
        };
        assert!(replace_waiting(&path, false, false, &mut |w| w.write_all(b"new"), &mut swap).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read(swapped.unwrap()).unwrap(), b"other");

        // without a swap it goes through once the file is free
        let mut held = open();
        replace_waiting(&path, false, false, &mut |w| w.write_all(b"new"), &mut |_| held = None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");

        // a save made from what the file held stops waiting once that is no longer so, and goes on while it is
        fs::write(&path, b"old").unwrap();
        let mut held = open();
        let mut asked = 0;
        let mut changed = || {
            asked += 1;
            false
        };
        assert!(write_atomic_if_unchanged(&path, b"new", &mut changed).is_err());
        assert_eq!(asked, 1);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let mut unchanged = || {
            held = None;
            true
        };
        write_atomic_if_unchanged(&path, b"new", &mut unchanged).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_dir_all(dir).unwrap();
    }

    /// A save made from a read replaces a file nobody has open, without asking whether it changed.
    #[test]
    fn a_save_made_from_a_read_replaces_a_free_file() {
        let dir = temp("write-if-unchanged");
        let path = dir.join("ui.json");
        fs::write(&path, b"old").unwrap();
        write_atomic_if_unchanged(&path, b"new", &mut || panic!("asked without a refused rename")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        fs::remove_dir_all(dir).unwrap();
    }

    /// A rename-wait hook is called exactly while its guard lives: after it panicked too, and no
    /// longer once the guard was dropped, by the hook itself or before a newer hook's guard.
    #[test]
    fn a_rename_wait_hook_lives_as_long_as_its_guard() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let note = |name| {
            let calls = calls.clone();
            move || calls.borrow_mut().push(name)
        };
        let wait = || wait_before_retry(std::time::Duration::ZERO);
        let ran = || calls.take();

        let older = on_rename_wait(note("older"));
        let newer = on_rename_wait(note("newer"));
        drop(older);
        wait();
        assert_eq!(ran(), ["newer"]);
        drop(newer);
        wait();
        assert!(ran().is_empty());

        let own = Rc::new(RefCell::new(None));
        let ending = note("ending");
        let guard = on_rename_wait({
            let own = own.clone();
            move || {
                ending();
                drop(own.borrow_mut().take());
            }
        });
        *own.borrow_mut() = Some(guard);
        wait();
        wait();
        assert_eq!(ran(), ["ending"]);

        let panicking = note("panicking");
        let _guard = on_rename_wait(move || {
            panicking();
            panic!("the hook failed");
        });
        for _ in 0..2 {
            assert!(std::panic::catch_unwind(wait).is_err());
        }
        assert_eq!(ran(), ["panicking", "panicking"]);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn published_name_must_still_refer_to_verified_file() {
        let dir = temp("published-identity");
        let path = dir.join("out");
        let (_, file) = write_new_unique_open(&mut std::iter::once(path.clone()), b"original").unwrap();
        assert!(names_handle(&path, &file));
        fs::rename(&path, dir.join("old")).unwrap();
        fs::write(&path, b"replaced").unwrap();
        assert!(!names_handle(&path, &file));
    }

    #[cfg(windows)]
    #[test]
    fn an_unidentifiable_output_is_discarded_by_handle_without_removing_a_replacement() {
        let dir = temp("missing-file-id");
        let path = dir.join("output");
        let old = dir.join("old");
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path).unwrap();
        fs::rename(&path, &old).unwrap();
        fs::write(&path, b"other").unwrap();
        let err = discard_unidentified_output(&path, &file);
        assert_eq!(err.kind(), io::ErrorKind::Unsupported, "{err}");
        drop(file);
        assert!(!old.exists());
        assert_eq!(fs::read(path).unwrap(), b"other");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn full_windows_file_id_distinguishes_files_with_identical_bytes() {
        let dir = temp("full-file-id");
        let original = dir.join("original");
        let replacement = dir.join("replacement");
        for path in [&original, &replacement] {
            fs::write(path, b"same data").unwrap();
        }
        let id = |path| open_file_id(&File::open(path).unwrap()).expect("test volume supports file IDs");
        assert_eq!(id(&original), id(&original));
        assert_ne!(id(&original), id(&replacement));
        fs::remove_dir_all(dir).unwrap();
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-safe-file-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    }

    #[cfg(unix)]
    #[test]
    fn streamed_exclusive_write_leaves_a_replacement_staging_file_alone() {
        let dir = temp("new-staging-replaced");
        let folder = crate::OpenedFolder::at(&dir).unwrap();
        let dest = dir.join("catalog.log.damaged");
        let mut staging = PathBuf::new();
        let error = write_new_with(
            &folder,
            &dest,
            &mut |writer| {
                writer.write_all(b"damaged log")?;
                staging = dir.join(&names(&dir)[0]);
                fs::remove_file(&staging)?;
                fs::write(&staging, b"replacement")
            },
            |_| {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("staging file was replaced"));
        assert_eq!(fs::read(staging).unwrap(), b"replacement");
        assert!(!dest.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    #[test]
    fn catalog_publication_leaves_a_concurrently_created_destination_alone() {
        let dir = temp("catalog-rename-race");
        let folder = crate::OpenedFolder::at(&dir).unwrap();
        let dest = dir.join("catalog.log.damaged");
        let (tmp, mut file) = create_temp(&dest, false).unwrap();
        file.write_all(b"damaged log").unwrap();

        let error = publish_catalog_recovery(&folder, &tmp, &file, &dest, || {
            OpenOptions::new().write(true).create_new(true).open(&dest).unwrap().write_all(b"other writer").unwrap();
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dest).unwrap(), b"other writer");
        assert_eq!(fs::read(&tmp).unwrap(), b"damaged log");

        fs::remove_file(&dest).unwrap();
        publish_catalog_recovery(&folder, &tmp, &file, &dest, || {}).unwrap();
        assert!(!tmp.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"damaged log");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn in_place_catalog_publication_copies_the_staged_bytes_and_never_replaces() {
        let dir = temp("catalog-in-place");
        let folder = crate::OpenedFolder::at(&dir).unwrap();
        let dest = dir.join("catalog.log.damaged");
        let (tmp, mut staged) = create_temp(&dest, false).unwrap();
        staged.write_all(b"damaged log").unwrap();

        let created = publish_catalog_recovery_in_place(&folder, &staged, &dest).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"damaged log");
        crate::store::check_held_file(&dest, &created, "replaced").unwrap();
        // the staged file is untouched and is not the published one
        assert_eq!(fs::read(&tmp).unwrap(), b"damaged log");
        assert!(crate::store::check_held_file(&dest, &staged, "replaced").is_err());

        // a taken name is refused and keeps its bytes
        let error = publish_catalog_recovery_in_place(&folder, &staged, &dest).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dest).unwrap(), b"damaged log");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    #[test]
    fn unsupported_catalog_rename_leaves_no_placeholder() {
        let dir = temp("catalog-rename-unsupported");
        let dest = dir.join("catalog.log.damaged");
        let tmp = dir.join(".tmp-new");
        fs::write(&tmp, b"damaged log").unwrap();

        let error = rename_recovery_no_replace(&tmp, &dest).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(!dest.exists());
        assert_eq!(fs::read(&tmp).unwrap(), b"damaged log");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn streamed_exclusive_write_refuses_a_destination_replaced_after_publication() {
        let dir = temp("catalog-destination-replaced");
        let folder = crate::OpenedFolder::at(&dir).unwrap();
        let dest = dir.join("catalog.log.damaged");
        let mut displaced = PathBuf::new();
        let error = write_new_with(&folder, &dest, &mut |writer| writer.write_all(b"damaged log"), |staging| {
            // A hard-link publication leaves another name for the original. Free that name
            // so this move also works when both paths name the same file.
            if staging.exists() {
                fs::remove_file(staging).unwrap();
            }
            fs::rename(&dest, staging).unwrap();
            displaced = staging.to_path_buf();
            fs::write(&dest, b"replacement").unwrap();
        })
        .unwrap_err();
        assert!(error.to_string().contains("published catalog recovery file was replaced"));
        assert_eq!(fs::read(&dest).unwrap(), b"replacement");
        assert_eq!(fs::read(displaced).unwrap(), b"damaged log");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_private_file_is_owner_only_from_its_creation() {
        let d = temp("private");
        let p = d.join("keys.json");
        fs::write(&p, b"old").unwrap();
        write_atomic_private(&p, b"secret").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"secret");
        assert_eq!(names(&d), vec!["keys.json".to_string()], "no temp file left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // the temp file was created 0600 and renamed: the mode is the one it was created with
            assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
            let (tmp, f) = create_temp(&p, true).unwrap();
            assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600, "owner-only before a byte is written");
            drop(f);
            fs::remove_file(tmp).unwrap();
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_reserved_publish_never_replaces_a_name_and_leaves_its_reservation_on_failure() {
        let d = temp("reserved");
        let (tmp, dest) = (d.join(".tmp-new"), d.join("a.bin"));
        fs::write(&dest, b"theirs").unwrap();
        fs::write(&tmp, b"new").unwrap();
        assert_eq!(publish_new_reserved(&tmp, &dest, b"MINE").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dest).unwrap(), b"theirs");
        fs::remove_file(&dest).unwrap();
        publish_new_reserved(&tmp, &dest, b"MINE").unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        // no temp file: the hard link fails, the name is claimed, the rename fails; the reservation
        // stays under the name for the caller to recognise
        let (gone, other) = (d.join(".tmp-gone"), d.join("b.bin"));
        assert!(publish_new_reserved(&gone, &other, b"MINE").is_err());
        assert_eq!(fs::read(&other).unwrap(), b"MINE");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn fallback_publish_never_replaces_a_file_that_appears_at_the_same_time() {
        let d = temp("nolink-race");
        let tmp = d.join(".tmp-new");
        let dest = d.join("IMG_1.dng");
        fs::write(&tmp, b"new").unwrap();
        let e = publish_new_by_rename(&tmp, &dest, &|| fs::write(&dest, b"other writer").unwrap()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dest).unwrap(), b"other writer");
        fs::remove_file(&dest).unwrap();
        publish_new_by_rename(&tmp, &dest, &|| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&d);
    }

    /// A photo on an SMB share mounted by macOS (issue #6390): the share refuses the full flush
    /// (`F_FULLFSYNC`: ENOTSUP), so the sidecar is flushed with a plain `fsync` and still written.
    #[cfg(unix)]
    #[test]
    fn a_volume_without_a_full_flush_still_gets_durable_files() {
        let d = temp("nofullflush");
        let p = d.join("repro.xmp");
        fs::write(&p, b"old").unwrap();
        let file_fsyncs = || FILE_PLAIN_FSYNCS.with(Cell::get);
        let before = file_fsyncs();
        NO_FULL_FLUSH.with(|c| c.set(true));
        let replaced = write_atomic(&p, b"new sidecar");
        let after_replace = file_fsyncs();
        let created = write_new(&d.join("repro.dng"), b"dng");
        let after_create = file_fsyncs();
        NO_FULL_FLUSH.with(|c| c.set(false));
        replaced.unwrap();
        created.unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new sidecar");
        assert_eq!(names(&d), vec!["repro.dng", "repro.xmp"], "no temp file left");
        assert!(after_replace > before, "the replaced sidecar was flushed with fsync, not left unflushed");
        assert!(after_create > after_replace, "the new file was flushed with fsync, not left unflushed");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_write_in_place_never_replaces_and_removes_only_its_own_partial_file() {
        let d = temp("in-place");
        let dest = d.join("IMG_1.jpg");
        fs::write(&dest, b"other writer").unwrap();
        assert_eq!(write_in_place(&dest, b"new", false).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dest).unwrap(), b"other writer");
        fs::remove_file(&dest).unwrap();
        {
            let _full = fail_writes_after(2);
            write_in_place(&dest, b"new", false).unwrap_err();
        }
        assert!(!dest.exists(), "the partly written file is left");
        write_in_place(&dest, b"new", false).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let d = temp("replace");
        let p = d.join("out.jpg");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two two");
        assert_eq!(names(&d), vec!["out.jpg"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failure_mid_write_keeps_the_old_file() {
        let d = temp("midwrite");
        let p = d.join("photo.jpg");
        fs::write(&p, b"the original bytes").unwrap();
        {
            let _f = fail_writes_after(4);
            let e = write_atomic(&p, &[7u8; 10_000]).unwrap_err();
            assert!(e.to_string().contains("injected"), "{e}");
            assert!(write_new(&d.join("new.dng"), &[1u8; 100]).is_err());
        }
        assert_eq!(fs::read(&p).unwrap(), b"the original bytes", "the target is untouched");
        assert_eq!(names(&d), vec!["photo.jpg"], "no temp file and no partial new file");
        // a fill error aborts the same way
        let r = write_atomic_with(&p, &mut |w| {
            w.write_all(b"half")?;
            Err(io::Error::other("encoder failed"))
        });
        assert!(r.is_err());
        assert_eq!(fs::read(&p).unwrap(), b"the original bytes");
        assert_eq!(names(&d), vec!["photo.jpg"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn recreatable_outputs_are_atomic_without_a_sync() {
        let d = temp("nosync");
        let p = d.join("export.jpg");
        let before = syncs_on_this_thread();
        write_atomic_nosync(&p, b"one").unwrap();
        write_atomic_nosync(&p, b"two two").unwrap();
        assert_eq!(syncs_on_this_thread(), before, "no file or folder sync");
        assert_eq!(fs::read(&p).unwrap(), b"two two");
        assert_eq!(names(&d), vec!["export.jpg"], "no temp file left");
        // still atomic: a failure part-way leaves the previous file and no temp file
        {
            let _f = fail_writes_after(3);
            assert!(write_atomic_nosync(&p, &[9u8; 10_000]).is_err());
        }
        assert_eq!(fs::read(&p).unwrap(), b"two two");
        assert_eq!(names(&d), vec!["export.jpg"]);
        // the durable writers do sync (the file; the folder too where it can be opened)
        let before = syncs_on_this_thread();
        write_atomic(&p, b"three").unwrap();
        let mid = syncs_on_this_thread();
        assert!(mid > before);
        write_new(&d.join("new.dng"), b"dng").unwrap();
        assert!(syncs_on_this_thread() > mid);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn new_files_never_replace_anything() {
        let d = temp("new");
        let p = d.join("a.dng");
        fs::write(&p, b"keep").unwrap();
        assert_eq!(write_new(&p, b"other").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&p).unwrap(), b"keep");
        let mut c = (1..).map(|k| if k == 1 { d.join("a.dng") } else { d.join(format!("a-{k}.dng")) });
        let got = write_new_unique(&mut c, b"fresh").unwrap();
        assert_eq!(got, d.join("a-2.dng"));
        assert_eq!(fs::read(&got).unwrap(), b"fresh");
        assert_eq!(names(&d), vec!["a-2.dng", "a.dng"], "the temp file is gone");
        let _ = fs::remove_dir_all(&d);
    }

    /// Publishes a single file, then an image with its sidecar, into the empty folder `dir`, checks
    /// the lengths the folder lists before any of them is opened, and returns the syncs made.
    fn publish_groups_listed_at_full_length(dir: &Path) -> u64 {
        let single = dir.join("single.jpg");
        let image = dir.join("LC01347.jpg");
        let sidecar = dir.join("LC01347.xmp");
        let single_bytes = vec![0x42u8; 40_960];
        let image_bytes = vec![0xABu8; 65_536];
        let sidecar_bytes = b"<x:xmpmeta/>".as_slice();
        let before_syncs = syncs_on_this_thread();

        write_new_group(&[(&single, &single_bytes)]).unwrap();
        write_new_group(&[(&sidecar, sidecar_bytes), (&image, &image_bytes)]).unwrap();

        let syncs = syncs_on_this_thread() - before_syncs;
        let mut listed: Vec<(String, u64)> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                // On Windows `DirEntry::metadata()` reads `WIN32_FIND_DATAW` from `FindFirstFileW`
                // without opening the file, matching `dir`, `Get-ChildItem` and File Explorer.
                let len = entry.metadata().unwrap().len();
                (name, len)
            })
            .collect();
        listed.sort();
        assert_eq!(
            listed,
            vec![
                ("LC01347.jpg".to_string(), image_bytes.len() as u64),
                ("LC01347.xmp".to_string(), sidecar_bytes.len() as u64),
                ("single.jpg".to_string(), single_bytes.len() as u64),
            ],
        );
        assert_eq!(fs::read(&single).unwrap(), single_bytes);
        assert_eq!(fs::read(&image).unwrap(), image_bytes);
        assert_eq!(fs::read(&sidecar).unwrap(), sidecar_bytes);
        syncs
    }

    /// Issue #6782: on Windows NTFS, hard-linking a non-durable export while its writable handle is
    /// still open left the published directory entry reporting 0 bytes (`FindFirstFileW` /
    /// `fs::read_dir` / File Explorer) until the file was opened directly.
    #[test]
    fn write_new_group_reports_full_length_in_directory_listing_without_sync() {
        let dir = temp("group-dir-len");
        // a volume that refuses the read-only reopen has each of the three files synced instead
        #[cfg(windows)]
        let expected = if reopens_read_only(&dir).unwrap() { 0 } else { 3 };
        #[cfg(not(windows))]
        let expected = 0;
        assert_eq!(publish_groups_listed_at_full_length(&dir), expected, "non-durable export must not sync");
        fs::remove_dir_all(dir).unwrap();
    }

    /// Where Windows refuses the read-only reopen, each file is synced before it is published. Other
    /// systems make no reopen, so nothing is synced there.
    #[test]
    fn a_refused_reopen_syncs_each_file_and_still_lists_its_full_length() {
        let dir = temp("group-reopen-refused");
        REFUSE_REOPEN.with(|c| c.set(true));
        let syncs = publish_groups_listed_at_full_length(&dir);
        REFUSE_REOPEN.with(|c| c.set(false));
        assert_eq!(syncs, if cfg!(windows) { 3 } else { 0 }, "a refused reopen syncs each file before it is published");
        fs::remove_dir_all(dir).unwrap();
    }

    /// Review of #2637: the open itself is the system's no-follow open, so a link put at the name after it was looked
    /// at never gives a handle to the file it points to. On Unix the open fails (`O_NOFOLLOW`); on Windows it opens
    /// the link itself (`FILE_FLAG_OPEN_REPARSE_POINT`), and that handle is no regular file.
    #[cfg(any(unix, windows))]
    #[test]
    fn the_open_itself_does_not_follow_a_link() {
        let d = temp("no-follow");
        let target = d.join("target.txt");
        fs::write(&target, b"x").unwrap();
        let link = d.join("link.txt");
        if let Err(e) = super::plant_link(&target, &link) {
            lightcraft_testkit::skip!(System, "can't make a file link here: {e}");
            let _ = fs::remove_dir_all(&d);
            return;
        }
        let opened = super::no_follow(fs::OpenOptions::new().read(true)).open(&link);
        #[cfg(unix)]
        {
            let e = opened.unwrap_err();
            assert!(super::refused_by_the_open(&e), "{e}");
        }
        #[cfg(windows)]
        {
            let f = opened.unwrap();
            assert!(!f.metadata().unwrap().file_type().is_file(), "the open went through the link to its target");
        }
        assert!(super::no_follow(fs::OpenOptions::new().read(true)).open(&target).is_ok(), "a regular file opens");
        let _ = fs::remove_dir_all(&d);
    }

    /// Review of #2637: a FIFO put at the name after the look never makes the open wait for a writer or a reader. The
    /// open to read returns a handle that isn't a regular file, which `open_regular` then refuses, and the open to write
    /// fails as refused. Without `O_NONBLOCK` both opens would wait for the other end forever.
    #[cfg(unix)]
    #[test]
    fn the_open_itself_never_waits_on_a_fifo() {
        let d = temp("no-wait");
        let fifo = d.join("fifo.log");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || {
            let read = super::no_follow(fs::OpenOptions::new().read(true)).open(&path).map(|f| f.metadata().unwrap().file_type().is_file());
            let append = super::no_follow(fs::OpenOptions::new().append(true)).open(&path).map(drop);
            let _ = tx.send((read, append));
        });
        let Ok((read, append)) = rx.recv_timeout(std::time::Duration::from_secs(10)) else {
            // both ends opened here, so that the waiting open returns and the thread ends
            let _ends = fs::OpenOptions::new().read(true).write(true).open(&fifo);
            panic!("the open waited on a FIFO");
        };
        assert!(!read.unwrap(), "a FIFO opened to read is no regular file");
        let e = append.unwrap_err();
        assert!(super::refused_by_the_open(&e), "{e}");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn same_file_sees_a_hard_link_under_another_name() {
        let d = temp("same-link");
        let p = d.join("IMG_1.jpg");
        fs::write(&p, b"original").unwrap();
        let linked = d.join("linked.png");
        match fs::hard_link(&p, &linked) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => panic!("{}: {e}", linked.display()),
            // no hard links on this volume (FAT/exFAT, some shares), as in `publish_new`
            Err(e) => {
                let _ = fs::remove_dir_all(&d);
                lightcraft_testkit::skip!(System, "no hard links in {}: {e}", d.display());
                return;
            }
        }
        fs::write(d.join("copy.png"), b"original").unwrap();
        assert!(same_file(&p, &linked), "a hard link is the same file");
        assert!(same_file(&linked, &p));
        assert!(!same_file(&p, &d.join("copy.png")), "a copy with the same content and length is another file");
        assert_eq!(same_file_identity(&p, &linked), Some(true), "a hard link is the same file");
        assert_eq!(same_file_identity(&p, &d.join("copy.png")), Some(false), "a copy with the same content and length is another file");
        assert_eq!(same_file_identity(&p, &d.join("missing.png")), None, "a missing file has no identity");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn same_file_sees_through_other_spellings() {
        let d = temp("same");
        let p = d.join("x.jpg");
        fs::write(&p, b"x").unwrap();
        fs::write(d.join("y.jpg"), b"x").unwrap();
        fs::create_dir_all(d.join("sub")).unwrap();
        assert!(same_file(&p, &d.join("sub/../x.jpg")));
        assert!(!same_file(&p, &d.join("y.jpg")));
        assert!(!same_file(&p, &d.join("missing.jpg")));
        let _ = fs::remove_dir_all(&d);
    }

    /// Issue #2552: only a regular file is opened in place. A link (even to a regular file), a
    /// folder, a FIFO or a device at the name is refused without being opened, and a missing file
    /// is `None` until `open_or_create_regular` makes it. The FIFO and the device are Unix-only.
    #[cfg(any(unix, windows))]
    #[test]
    fn only_regular_files_are_opened_in_place() {
        let d = temp("regular");
        let p = d.join("catalog.log");
        assert!(open_regular(&p, OpenOptions::new().read(true)).unwrap().is_none());
        assert!(open_or_create_regular(&p, OpenOptions::new().append(true)).unwrap().1, "a missing file is made");
        assert!(!open_or_create_regular(&p, OpenOptions::new().append(true)).unwrap().1, "an existing one is opened");
        assert!(open_regular(&p, OpenOptions::new().read(true)).unwrap().is_some());
        if let Err(e) = super::plant_link(&p, &d.join("link.log")) {
            lightcraft_testkit::skip!(System, "can't make a file link here: {e}");
            let _ = fs::remove_dir_all(&d);
            return;
        }
        fs::create_dir_all(d.join("folder.log")).unwrap();
        // the FIFO and the device are Unix-only
        #[cfg(unix)]
        let unix_only = {
            let fifo = d.join("fifo.log");
            assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
            [fifo, PathBuf::from("/dev/null")]
        };
        #[cfg(not(unix))]
        let unix_only: [PathBuf; 0] = [];
        for refused in [d.join("link.log"), d.join("folder.log")].into_iter().chain(unix_only) {
            let e = open_regular(&refused, OpenOptions::new().read(true)).unwrap_err();
            assert!(e.to_string().contains("is a link or not a regular file"), "{}: {e}", refused.display());
            assert!(open_or_create_regular(&refused, OpenOptions::new().append(true)).is_err(), "{}", refused.display());
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn strict_comparison_reports_a_path_it_cannot_query() {
        let d = temp("strict-query");
        let p = d.join("x.jpg");
        fs::write(&p, b"x").unwrap();
        // A NUL byte makes the metadata lookup fail with an error other than "not found" on
        // every platform, as a folder the process cannot enter does.
        let unreadable = Path::new("IMG_1\0.jpg");
        assert!(same_file_strict(unreadable, &p).is_err());
        assert!(same_file_strict(&p, unreadable).is_err());
        assert!(!same_file(unreadable, &p), "the lenient comparison still answers false");
        assert!(!same_file_strict(&d.join("missing.jpg"), &p).unwrap(), "a missing original is another file");
        assert!(!same_file_strict(&p.join("under-a-file.jpg"), &p).unwrap());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_zero_file_index_is_not_a_file_identity() {
        for strict in [false, true] {
            assert!(same_file_id((7, 42), (7, 42), strict).unwrap());
            assert!(!same_file_id((7, 42), (7, 43), strict).unwrap());
            assert!(!same_file_id((7, 42), (8, 42), strict).unwrap());
        }
        for (a, b) in [((7, 0), (7, 0)), ((0, 0), (0, 0)), ((7, 42), (7, 0)), ((7, 0), (7, 42))] {
            assert!(same_file_id(a, b, true).is_err(), "strict comparison must reject an unavailable identity: {a:?}, {b:?}");
            assert!(!same_file_id(a, b, false).unwrap(), "lenient comparison can fall back to resolved paths");
        }
    }

    #[test]
    fn full_windows_id_breaks_legacy_file_index_collisions() {
        let legacy = (7, 42);
        let id_a = WindowsIdentity { full: Some((7, [1; 16])), legacy };
        let id_b = WindowsIdentity { full: Some((7, [2; 16])), legacy };
        assert_eq!(same_windows_identity(id_a, id_a), Some(true));
        assert_eq!(same_windows_identity(id_a, id_b), Some(false), "distinct 128-bit IDs with the same legacy pair are different files");
        let leg_a = WindowsIdentity { full: None, legacy };
        let leg_b = WindowsIdentity { full: None, legacy: (7, 43) };
        let leg_zero = WindowsIdentity { full: None, legacy: (7, 0) };
        assert_eq!(same_windows_identity(leg_a, leg_a), Some(true));
        assert_eq!(same_windows_identity(leg_a, leg_b), Some(false));
        assert_eq!(same_windows_identity(leg_a, leg_zero), None);
        assert_eq!(same_windows_identity(id_a, leg_a), None);
    }

    #[cfg(unix)]
    #[test]
    fn read_regular_refuses_a_fifo_without_a_writer() {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = temp("fifo");
        let fifo = dir.join("pipe");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let link = dir.join("file");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(read_regular(link, 100)).unwrap());
        let result = rx.recv_timeout(std::time::Duration::from_secs(5));
        if result.is_err() {
            // Release a blocked open on regression without waiting for a reader ourselves.
            let _ = OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo);
        }
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result.expect("waited for a FIFO writer").unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    /// The read-back of a written file: a FIFO swapped in for it is refused, not waited on (#5634).
    #[cfg(unix)]
    #[test]
    fn the_read_back_refuses_a_fifo_without_a_writer() {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = temp("same-content-fifo");
        let fifo = dir.join("pipe");
        fs::write(&fifo, b"data").unwrap();
        let mut file = File::open(&fifo).unwrap();
        fs::rename(&fifo, dir.join("displaced")).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || tx.send(same_content(&path, &mut file, b"data")).unwrap());
        let result = rx.recv_timeout(std::time::Duration::from_secs(5));
        if result.is_err() {
            // Release a blocked open on regression without waiting for a reader ourselves.
            let _ = OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo);
        }
        fs::remove_dir_all(dir).unwrap();
        assert_eq!(result.expect("waited for a FIFO writer").unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn read_regular_refuses_what_is_not_a_regular_file_within_the_cap() {
        let d = temp("read-regular");
        let p = d.join("a");
        fs::write(&p, b"abcd").unwrap();
        assert_eq!(read_regular(&p, 4).unwrap(), b"abcd");
        assert!(read_regular(&p, 3).is_err());
        assert!(read_regular(&d, 100).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/dev/zero", d.join("z")).unwrap();
            assert!(read_regular(d.join("z"), 1 << 20).is_err());
        }
        let _ = fs::remove_dir_all(&d);
    }
}
