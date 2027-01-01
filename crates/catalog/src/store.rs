//! Byte storage for the catalog files (`catalog.snap`, `catalog.log`).
//!
//! [`FsStore`] is the native implementation (a library directory); [`MemStore`] keeps files in
//! memory (tests, ephemeral sessions) and lets tests simulate crashes by editing the bytes. A web
//! host can implement [`Store`] over OPFS. [`FsStore`] writes only while its directory still leads
//! to the folder it opened ([`crate::OpenedFolder`], issue #3240).

use std::collections::BTreeMap;
use std::io;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};

use crate::opened_folder::OpenedFolder;

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// What the name of the file [`Store::check_writes`] writes and removes starts with. It only takes a name that is free:
/// a file that is there already isn't its own.
const CHECK: &str = "catalog.check";
/// How much of it a folder must have room for.
#[cfg(not(target_arch = "wasm32"))]
const CHECK_BYTES: usize = 64 << 10;

/// An answer that is there already.
fn answered(r: io::Result<()>) -> Receiver<io::Result<()>> {
    let (tx, answer) = channel();
    let _ = tx.send(r);
    answer
}

/// The answer to [`Store::check_writes`], which can take as long as the drive does.
#[derive(Debug)]
pub struct WriteCheck {
    answer: Receiver<io::Result<()>>,
    /// When it was asked. Dropped with the check, which tells a thread still at it that no one waits for the answer.
    asked: Arc<web_time::Instant>,
}

impl WriteCheck {
    /// How long an answer may take: a drive that needs longer isn't one to start on.
    const WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    /// A check, and where its answer goes.
    pub fn new() -> (Sender<io::Result<()>>, WriteCheck) {
        let (tx, answer) = channel();
        (tx, WriteCheck { answer, asked: Arc::new(web_time::Instant::now()) })
    }

    /// A check that is answered already.
    fn answered(r: io::Result<()>) -> WriteCheck {
        WriteCheck { answer: answered(r), asked: Arc::new(web_time::Instant::now()) }
    }

    /// The answer, once there is one (never waits; ask no more once it came).
    pub fn poll(&self) -> Option<io::Result<()>> {
        match self.answer.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Disconnected) => Some(Err(io::Error::other("the check of the library's folder stopped"))),
            Err(TryRecvError::Empty) if self.asked.elapsed() > Self::WAIT => {
                Some(Err(io::Error::new(io::ErrorKind::TimedOut, "the drive took over a minute to write to the library's folder")))
            }
            Err(TryRecvError::Empty) => None,
        }
    }
}

/// Whether the catalog can be saved in the folder now, on the caller's thread: its `log` opens for writing (a missing one
/// is made by the first append), and a new file can be written, synced and removed. The drive can take any time to get
/// there: once `asked` is gone (the check was dropped, the library may be closed), no file is made.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn try_write(folder: &OpenedFolder, log: &Path, asked: &std::sync::Weak<web_time::Instant>) -> io::Result<()> {
    use std::io::Write;
    folder.check()?;
    crate::fault::check(folder.path(), crate::fault::Step::Write)?;
    // (as an append opens it; nothing is written. Looked at twice: the log's thread may be replacing the file just now)
    let open_log = || crate::safe_file::open_regular(log, std::fs::OpenOptions::new().write(true));
    open_log().or_else(|_| open_log())?;
    if asked.strong_count() == 0 {
        return Err(io::Error::other("the check of the library's folder was dropped"));
    }
    let (tmp, mut file) = create_check_file(folder.path())?;
    let written = file
        .write_all(&vec![0; CHECK_BYTES])
        .and_then(|()| crate::fault::check(folder.path(), crate::fault::Step::Sync))
        .and_then(|()| file.sync_all());
    let removed = discard_staging(folder, &tmp, &file);
    written?;
    removed?;
    // (on Windows it goes as the handle closes; one that a virus scanner still has open can't be looked at)
    drop(file);
    if std::fs::symlink_metadata(&tmp).is_ok() {
        return Err(io::Error::other(format!("{} can't be removed again", tmp.display())));
    }
    Ok(())
}

/// A new file in `dir` under a name of its own: one that exists, whoever made it, is never opened or removed.
#[cfg(not(target_arch = "wasm32"))]
fn create_check_file(dir: &Path) -> io::Result<(PathBuf, std::fs::File)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut taken = None;
    for _ in 0..100 {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!("{CHECK}-{}-{n}.tmp", std::process::id()));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => taken = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(taken.unwrap_or_else(|| io::ErrorKind::AlreadyExists.into()))
}

/// Waits for a requested catalog log flush. It can be moved to a worker.
pub type FlushLog = Box<dyn FnOnce() -> io::Result<()> + Send>;

/// A flat namespace of named files with the few operations the journal needs.
pub trait Store: Send {
    /// The whole file, or `None` if it doesn't exist.
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>>;
    /// Replace a file atomically: after a crash either the old or the new content is visible,
    /// never a mix (native: write temp + fsync + rename + fsync directory).
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> io::Result<()>;
    /// The length of a file, or `None` if it doesn't exist. The default reads it whole; a store
    /// that can say it without reading ([`FsStore`], [`MemStore`]) overrides it.
    fn len(&mut self, name: &str) -> io::Result<Option<u64>> {
        Ok(self.read(name)?.map(|data| data.len() as u64))
    }
    /// Whether `name` holds a regular file with these bytes. `None` means the name is free.
    /// Stores with links or other non-file entries must report them as `Some(false)`.
    fn matches_file(&mut self, name: &str, bytes: &[u8]) -> io::Result<Option<bool>> {
        match self.len(name)? {
            None => Ok(None),
            Some(len) if len != bytes.len() as u64 => Ok(Some(false)),
            Some(_) => Ok(Some(self.read(name)?.is_some_and(|data| data == bytes))),
        }
    }
    /// Write a file that doesn't exist yet, streamed like [`Store::write_atomic_with`]: its
    /// content is durable when this returns, but its place in the folder need not be before
    /// [`Store::sync`]. A name that is taken is an [`io::ErrorKind::AlreadyExists`] error and that
    /// file keeps its content, even when another writer creates it at the same moment (that is
    /// the difference from reading first and then calling [`Store::write_atomic`]); the file
    /// appears whole or not at all. The default can't promise that (its replacing write would
    /// overwrite): such a store refuses.
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        let _ = (name, fill);
        Err(io::Error::new(io::ErrorKind::Unsupported, "this store can't create new files"))
    }
    /// Make the files written with [`Store::write_new_with`] durable in their folder.
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// [`Store::write_atomic`] with streamed content: `fill` writes the new content into the
    /// given writer (an error aborts and leaves the old file). Same durability: the file is
    /// replaced only once all of it is written (native: and fsynced). Returns its length.
    ///
    /// The default buffers the content in memory; [`FsStore`] streams it into the temp file, so
    /// a large snapshot is never held in memory as a whole.
    fn write_atomic_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        let mut buf = Vec::new();
        fill(&mut buf)?;
        self.write_atomic(name, &buf)?;
        Ok(buf.len() as u64)
    }
    /// [`Store::write_atomic`] without waiting for the drive: the answer comes once it is done. What is appended to the
    /// file before then comes after `data`, or after what was there if the write fails. ([`FsStore`] does the log's on
    /// the log's own thread; the default writes before it returns.)
    fn write_atomic_later(&mut self, name: &str, data: &[u8]) -> Receiver<io::Result<()>> {
        answered(self.write_atomic(name, data))
    }
    /// Append and make durable (fsync): before returning, or, natively, by the store's own log
    /// thread right after ([`FsStore`]: a write that fails is returned by a later append, and a
    /// read through the store sees every byte handed over). On an error, part of `data` may have
    /// been written (a full disk, a dropped network share): the journal cuts the file back to its
    /// previous length with [`Store::truncate`] before appending again. (Not when [`FsStore`]'s
    /// log thread refuses the append: it took none of `data`.)
    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()>;
    /// Cut a file to `len` bytes (drop a torn tail before appending again). A missing file is
    /// left missing.
    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()>;
    /// Remove a file (a missing one is not an error). The default can't: such a store keeps what
    /// it was asked to remove.
    fn remove(&mut self, name: &str) -> io::Result<()> {
        let _ = name;
        Err(io::Error::new(io::ErrorKind::Unsupported, "this store can't remove files"))
    }
    /// Whether the files an upgrade to a newer catalog format replaces are kept beside the
    /// library (see [`crate::journal`] → *Format versions*): the way back to the build that wrote
    /// them. `false` where there is no such build to go back to (the browser always runs the
    /// newest one) and room is short.
    fn keeps_replaced_formats(&self) -> bool {
        true
    }
    /// Human-readable location (diagnostics).
    fn describe(&self) -> String;
    /// Another handle on the same files that a worker thread can write `catalog.snap` through
    /// while this one keeps appending to the log (background compaction). `None` (the default):
    /// snapshots are written synchronously.
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        None
    }
    /// Wait until every append handed over is in the file and synced ([`FsStore`] writes them on a
    /// thread of its own; the default has nothing to wait for). An error says why some aren't: they
    /// are still held and retried, never dropped.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// Request a flush and return its completion. Stores without a log worker flush immediately.
    fn flush_later(&mut self) -> io::Result<FlushLog> {
        self.flush()?;
        Ok(Box::new(|| Ok(())))
    }
    /// Records handed over by [`Store::append`] that can't be written yet (a write or sync on the
    /// store's own thread failed: they are held and retried), and why. `None`: nothing held back.
    fn unwritten(&self) -> Option<(usize, String)> {
        None
    }
    /// Whether the next [`Store::append`] could keep its caller waiting for the drive: [`FsStore`] opens the log on the
    /// caller's thread before its own thread takes over. Never waits.
    fn append_waits(&self) -> bool {
        false
    }
    /// Ask whether the store takes writes now, after everything handed over before. No file of the catalog is touched.
    /// [`FsStore`] answers from another thread; the default writes a file and removes it before it returns.
    fn check_writes(&mut self) -> WriteCheck {
        let mut write = || {
            self.flush()?;
            let mut name = CHECK.to_string();
            let mut n = 0u32;
            while self.len(&name)?.is_some() {
                n += 1;
                name = format!("{CHECK}-{n}");
            }
            self.write_atomic(&name, &[])?;
            let _ = self.remove(&name);
            Ok(())
        };
        WriteCheck::answered(write())
    }
    /// Whether an append writes only the new bytes (a file, a network share). A store whose append rewrites the
    /// whole file (the browser's: IndexedDB keeps a file as one value, OPFS copies the file it extends) says
    /// `false`: a long log costs it the log's length on every save, so the journal compacts by length alone
    /// ([`crate::SnapshotPolicy::whole_file_appends`]).
    fn appends_in_place(&self) -> bool {
        true
    }
    /// Is there a folder called `name` among the files? The journal refuses a library laid out
    /// with a folder this version doesn't read (#3962) rather than load part of it and overwrite
    /// the rest, so the answer decides whether [`crate::Journal::open`] may write. The rules:
    /// - **Can't tell → an error**, never `false`: an unreadable directory, a permission or I/O
    ///   failure, a storage backend that won't answer. The open fails with it and writes nothing;
    ///   `false` would let it go on and save over a library it couldn't see.
    /// - **A regular file called `name` is not a folder** (`Ok(false)`): only something that holds
    ///   other entries counts. A link to a folder does count ([`FsStore`] follows it: what it
    ///   points at is what another build would read).
    /// - **A store that can hold folders must override this** — a filesystem directory
    ///   ([`FsStore`]), keys with `/` in them ([`MemStore`]: `name/…`), browser storage, a
    ///   network share. The default (`Ok(false)`) is right only for a store that is flat by
    ///   construction, where no folder can exist; for any other store it silently disables the
    ///   refusal.
    fn has_folder(&mut self, name: &str) -> io::Result<bool> {
        let _ = name;
        Ok(false)
    }
}

/// Whether a failed [`Store::append`] may have left part of its data behind: all but the log thread's refusal, which
/// takes none of it.
pub(crate) fn may_have_written(e: &io::Error) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    return !crate::log_writer::refused(e);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = e;
        true
    }
}

/// Appends and truncates open the name's own file, so anything else at the name is the library's
/// problem: a link planted there redirects the write outside the directory (CWE-59), and a device
/// hangs the open. Refused with an error the open can show, before anything is written through.
pub(crate) fn check_regular_directory_entry(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(md) if md.is_file() => Ok(()),
        Ok(md) => Err(io::Error::other(format!("{} is a {:?}, not a regular file", path.display(), md.file_type()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The synchronous fallback's acknowledged log length. Failed records stay with the caller;
/// `Journal::append` requests a snapshot on an error rather than acknowledging a sequence gap.
struct SynchronousLog {
    good: u64,
    torn: Option<std::fs::File>,
}

fn check_log_len(len: u64, good: u64) -> io::Result<()> {
    if len == good {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "catalog log holds {len} bytes, the log this session read or wrote has {good}: it is another file, so a snapshot must replace it"
    )))
}

/// Roll back only the descriptor whose append failed, never a new file at its old path.
pub(crate) fn rollback_torn(file: &mut Option<std::fs::File>, good: u64) -> io::Result<()> {
    if let Some(f) = file.as_ref() {
        if f.metadata()?.len() < good {
            return Err(io::Error::other("the failed log was shortened: a snapshot must replace it"));
        }
        f.set_len(good)?;
        f.sync_data()?;
        *file = None;
    }
    Ok(())
}

/// Files in a directory.
pub struct FsStore {
    dir: PathBuf,
    /// The folder `dir` named when the store was opened. Every write asks it first and is refused
    /// when `dir` leads somewhere else now (issue #3240); so does the log's thread.
    folder: OpenedFolder,
    /// Set only after using the synchronous fallback; do not switch to a fresh thread afterward
    /// and forget which records that fallback acknowledged.
    sync_log: Option<SynchronousLog>,
    /// Length of the log the journal read, retained through the first asynchronous or caller append.
    known_log_len: Option<u64>,
    /// The thread that writes the log (natively; started by the first append).
    #[cfg(not(target_arch = "wasm32"))]
    log: Option<crate::log_writer::LogWriter>,
}

impl FsStore {
    /// Use `dir` (created if missing). The store writes to the folder `dir` names now, and only
    /// while it still does.
    pub fn open(dir: impl AsRef<Path>) -> io::Result<FsStore> {
        std::fs::create_dir_all(dir.as_ref())?;
        Ok(FsStore::in_folder(OpenedFolder::at(dir.as_ref())?))
    }
    /// A store in a folder that was recorded already, so that the stores, the lock and the caches
    /// of one library ask about the same folder.
    pub fn in_folder(folder: OpenedFolder) -> FsStore {
        FsStore {
            dir: folder.path().to_path_buf(),
            folder,
            sync_log: None,
            known_log_len: None,
            #[cfg(not(target_arch = "wasm32"))]
            log: None,
        }
    }
    /// The folder the store opened.
    pub fn folder(&self) -> &OpenedFolder {
        &self.folder
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub(crate) fn matches_file_with(&self, name: &str, bytes: &[u8], after_match: impl FnOnce()) -> io::Result<Option<bool>> {
        use std::io::Read;

        self.folder.check()?;
        let path = self.path(name);
        let len = bytes.len() as u64;
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() && m.len() == len => {}
            Ok(_) => return Ok(Some(false)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }

        // A link or pipe could have taken the name since the metadata check.
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW | libc::O_NONBLOCK);
        #[cfg(windows)]
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        let file = match options.open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Some(false)),
            #[cfg(unix)]
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(Some(false)),
            Err(e) => return Err(e),
        };
        let m = file.metadata()?;
        if !m.is_file() || m.len() != len {
            return Ok(Some(false));
        }
        #[cfg(windows)]
        if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(Some(false));
        }
        let mut data = Vec::new();
        (&file).take(len.saturating_add(1)).read_to_end(&mut data)?;
        if data != bytes {
            return Ok(Some(false));
        }
        let replaced = "the matching catalog file was replaced";
        // A matching copy may have been written by another process without syncing it.
        #[cfg(unix)]
        crate::safe_file::sync_file(&file)?;
        #[cfg(windows)]
        {
            // FlushFileBuffers requires write access. Keep the read handle to verify that
            // this open reached the same file we compared.
            let writable = std::fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&path)?;
            check_same_windows_file(&file, &writable, replaced)?;
            crate::safe_file::sync_file(&writable)?;
        }
        after_match();
        self.folder.check()?;
        check_held_file(&path, &file, replaced)?;
        Ok(Some(true))
    }

    /// The log thread, when it writes `name`.
    #[cfg(not(target_arch = "wasm32"))]
    fn log_for(&self, name: &str) -> Option<&crate::log_writer::LogWriter> {
        self.log.as_ref().filter(|w| w.name == name)
    }

    /// Wait until the log thread has written and synced everything handed to it.
    pub fn flush_log(&self) -> io::Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = &self.log {
            return w.flush();
        }
        Ok(())
    }

    fn reset_sync_log(&mut self, name: &str, len: u64) {
        if name == crate::journal::LOG {
            self.known_log_len = Some(len);
            if self.sync_log.is_some() {
                self.sync_log = Some(SynchronousLog { good: len, torn: None });
            }
        }
    }

    fn sync_dir(&self) {
        sync_dir(&self.dir);
    }
}

/// Makes a rename or a new file in `dir` durable on POSIX; opening a directory fails on Windows (where `rename` is
/// already journaled by NTFS), so errors are ignored.
pub(crate) fn sync_dir(dir: &Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// A new staging file at `tmp`: whatever is already there (a leftover from a crashed save, or a link) is removed first
/// (a link itself, never what it points to), then the file is created exclusively, so a write never follows a link
/// planted at that name into another file (issue #1502). Also writes the lock's owner note.
pub(crate) fn create_staging(tmp: &std::path::Path) -> io::Result<std::fs::File> {
    if std::fs::symlink_metadata(tmp).is_ok() {
        std::fs::remove_file(tmp)?;
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(tmp)
}

/// Recheck after a potentially long fill: neither the folder nor the staging name may now
/// belong to another save. Holding `file` also prevents Unix inode reuse while comparing it.
pub(crate) fn check_staging(folder: &OpenedFolder, path: &Path, file: &std::fs::File) -> io::Result<()> {
    folder.check()?;
    // Ordinary snapshots and log writes also support Windows shares without file IDs.
    #[cfg(windows)]
    {
        let _ = file;
        if !std::fs::symlink_metadata(path)?.is_file() {
            return Err(io::Error::other("the snapshot staging file was replaced"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    check_held_file(path, file, "the snapshot staging file was replaced")
}

/// Remove the staging file of a save that failed, unless the folder or the name came to belong to another save. Where
/// Windows gives no file IDs, any plain file at the name counts as ours, as in [`check_staging`]. On Windows it goes by
/// its handle, when the caller's handle closes, so a file that takes the name between the check and the removal is
/// safe; only where that is refused and the volume gives no file ID is it removed by name. An error says that the file may
/// still be there.
pub(crate) fn discard_staging(folder: &OpenedFolder, path: &Path, file: &std::fs::File) -> io::Result<()> {
    check_staging(folder, path, file)?;
    #[cfg(windows)]
    {
        let has_id = crate::safe_file::open_file_id(file).is_some();
        if has_id {
            check_held_file(path, file, "the snapshot staging file was replaced")?;
        }
        crate::safe_file::discard_open_output(file).or_else(|e| if has_id { Err(e) } else { std::fs::remove_file(path) })
    }
    #[cfg(not(windows))]
    std::fs::remove_file(path)
}

/// Check that `path` still names the regular file held open by the caller.
pub(crate) fn check_held_file(path: &Path, file: &std::fs::File, replaced: &'static str) -> io::Result<()> {
    let named = std::fs::symlink_metadata(path)?;
    if !named.is_file() {
        return Err(io::Error::other(replaced));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let held = file.metadata()?;
        if (held.dev(), held.ino()) != (named.dev(), named.ino()) {
            return Err(io::Error::other(replaced));
        }
    }
    #[cfg(windows)]
    {
        let named = std::fs::OpenOptions::new().access_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
        check_same_windows_file(file, &named, replaced)?;
    }
    #[cfg(not(any(unix, windows)))]
    let _ = file;
    Ok(())
}

#[cfg(windows)]
fn check_same_windows_file(held: &std::fs::File, other: &std::fs::File, replaced: &'static str) -> io::Result<()> {
    use winapi_util::file::information;

    let nonregular = u64::from(FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT);
    if (information(held)?.file_attributes() | information(other)?.file_attributes()) & nonregular != 0 {
        return Err(io::Error::other(replaced));
    }
    // The full ID where the volume gives one: on ReFS two files can share the 64-bit file index.
    let (Some(held), Some(other)) = (crate::safe_file::open_file_id(held), crate::safe_file::open_file_id(other)) else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This storage does not provide the file identity needed for catalog recovery. Copy the whole library to a local NTFS drive, keep the original, and open the copy.",
        ));
    };
    if held != other {
        return Err(io::Error::other(replaced));
    }
    Ok(())
}

/// Most bytes of one catalog file read into memory.
const MAX_READ: u64 = 8 << 30;

impl Store for FsStore {
    /// Never through a link at the name, nor from a FIFO or a device (issue #2552): a `prefs.json`
    /// linked to a private file would be read as damaged and copied into the library.
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = self.log_for(name) {
            // what was handed over, written or still held
            return w.read();
        }
        let bytes = match crate::safe_file::open_regular(&self.path(name), std::fs::OpenOptions::new().read(true))? {
            Some(f) => Some(crate::safe_file::read_capped(f, MAX_READ)?),
            None => None,
        };
        if name == crate::journal::LOG && self.known_log_len.is_none() {
            self.known_log_len = Some(bytes.as_ref().map_or(0, |b| b.len() as u64));
        }
        Ok(bytes)
    }

    fn write_atomic(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        use std::io::Write;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = self.log_for(name) {
            // (after the appends handed over before)
            return w.replace(data);
        }
        self.folder.check()?;
        let tmp = self.path(&format!("{name}.tmp"));
        let mut f = create_staging(&tmp)?;
        let staged = (|| {
            f.write_all(data)?;
            f.sync_all()?;
            check_staging(&self.folder, &tmp, &f)?;
            crate::safe_file::rename_over(&tmp, &self.path(name), Some(&f))
        })();
        if let Err(e) = staged {
            // no staging file is left beside the library (a kept copy is all or nothing), unless it is no longer ours: a
            // folder or a name that came to belong to another save keeps its file
            let _ = discard_staging(&self.folder, &tmp, &f);
            return Err(e);
        }
        self.sync_dir();
        self.reset_sync_log(name, data.len() as u64);
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn write_atomic_later(&mut self, name: &str, data: &[u8]) -> Receiver<io::Result<()>> {
        // (a log nothing was appended to yet gets its thread here)
        if name == crate::journal::LOG && self.log.is_none() && self.sync_log.is_none() && !crate::fault::on_caller(&self.dir) {
            self.log = crate::log_writer::LogWriter::start(self.folder.clone(), name, self.known_log_len);
        }
        match self.log_for(name) {
            Some(w) => w.replace_later(data).unwrap_or_else(|e| answered(Err(e))),
            None => answered(self.write_atomic(name, data)),
        }
    }

    fn len(&mut self, name: &str) -> io::Result<Option<u64>> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.log_for(name).is_some() {
            return Ok(self.read(name)?.map(|data| data.len() as u64));
        }
        match std::fs::metadata(self.path(name)) {
            Ok(m) => Ok(Some(m.len())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn matches_file(&mut self, name: &str, bytes: &[u8]) -> io::Result<Option<bool>> {
        self.matches_file_with(name, bytes, || {})
    }

    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        crate::safe_file::write_new_with(&self.folder, &self.path(name), fill, |_| {})
    }

    fn sync(&mut self) -> io::Result<()> {
        self.folder.check()?;
        // A retry may find a complete copy whose directory entry was never synced.
        #[cfg(unix)]
        std::fs::File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    fn write_atomic_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        use std::io::Write;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = self.log_for(name) {
            // (the log is small: buffered, and replaced by its thread after the appends before)
            let mut buf = Vec::new();
            fill(&mut buf)?;
            w.replace(&buf)?;
            return Ok(buf.len() as u64);
        }
        self.folder.check()?;
        let tmp = self.path(&format!("{name}.tmp"));
        let mut file = create_staging(&tmp)?;
        let written = (|| {
            let mut w = Counter { inner: io::BufWriter::with_capacity(1 << 20, &mut file), n: 0, limit: MAX_READ };
            fill(&mut w)?;
            w.flush()?;
            let n = w.n;
            drop(w);
            file.sync_all()?;
            Ok(n)
        })();
        let n = match written {
            Ok(n) => n,
            Err(e) => {
                let _ = discard_staging(&self.folder, &tmp, &file);
                return Err(e);
            }
        };
        check_staging(&self.folder, &tmp, &file)?;
        if let Err(e) = crate::safe_file::rename_over(&tmp, &self.path(name), Some(&file)) {
            // (as in `write_atomic`: the staging file goes unless it came to belong to another save)
            let _ = discard_staging(&self.folder, &tmp, &file);
            return Err(e);
        }
        self.sync_dir();
        self.reset_sync_log(name, n);
        Ok(n)
    }

    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        use std::io::Write;
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.log.is_none() && self.sync_log.is_none() && !crate::fault::on_caller(&self.dir) {
                self.folder.check()?;
                check_regular_directory_entry(&self.path(name))?;
                // made here when missing, so the open's errors are this append's and its entry is durable; never
                // through a link at the name (#2552)
                let (_, created) = crate::safe_file::open_or_create_regular(&self.path(name), std::fs::OpenOptions::new().append(true))?;
                if created {
                    self.sync_dir();
                }
                let expected = if name == crate::journal::LOG { self.known_log_len } else { None };
                self.log = crate::log_writer::LogWriter::start(self.folder.clone(), name, expected);
            }
            // (another name than the log's is written here, as without a thread)
            if let Some(w) = self.log_for(name) {
                return w.append(data);
            }
        }
        self.folder.check()?;
        // A note-bearing copy can pass the folder check while an old handle still names the
        // moved-away folder. As the log thread does, reopen the current path for every batch.
        check_regular_directory_entry(&self.path(name))?;
        // Windows append-only handles cannot truncate their own failed write. For LOG,
        // match the native writer's writable handle and seek to the checked length.
        let mut options = std::fs::OpenOptions::new();
        options.truncate(false);
        if name == crate::journal::LOG {
            options.write(true);
        } else {
            options.append(true);
        }
        // never through a link at the name, made when missing (#2552)
        let (mut f, created) = crate::safe_file::open_or_create_regular(&self.path(name), &options)?;
        if created {
            self.sync_dir();
        }
        if name == crate::journal::LOG {
            let len = f.metadata()?.len();
            let log = self.sync_log.get_or_insert(SynchronousLog { good: self.known_log_len.unwrap_or(len), torn: None });
            check_log_len(len, log.good)?;
            std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(log.good))?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let written = crate::fault::check(&self.dir, crate::fault::Step::Write)
            .and_then(|()| f.write_all(data))
            .and_then(|()| crate::fault::check(&self.dir, crate::fault::Step::Sync))
            .and_then(|()| f.sync_data());
        #[cfg(target_arch = "wasm32")]
        let written = f.write_all(data).and_then(|()| f.sync_data());
        if name == crate::journal::LOG
            && let Some(log) = self.sync_log.as_mut()
        {
            log.torn = written.is_err().then_some(f);
            if written.is_ok() {
                log.good = log.good.saturating_add(data.len() as u64);
            }
        }
        // A failed write can leave part of `data`; the caller cuts it back with `truncate`
        // before retrying. The file is reopened for that retry too.
        written
    }

    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = self.log_for(name) {
            return w.truncate(len);
        }
        self.folder.check()?;
        if name == crate::journal::LOG
            && let Some(log) = self.sync_log.as_mut()
        {
            rollback_torn(&mut log.torn, log.good)?;
        }
        // a link at the name is refused, not cut: a log linked elsewhere would empty that file (issue #2552)
        let Some(f) = crate::safe_file::open_regular(&self.path(name), std::fs::OpenOptions::new().write(true))? else {
            // nothing to cut (an append that failed before creating the file)
            return Ok(());
        };
        if name == crate::journal::LOG
            && let Some(good) = self.sync_log.as_ref().map(|log| log.good).or(self.known_log_len)
        {
            // Also covers initial repair before any append. Our own torn bytes, if any, were
            // rolled back through their held descriptor, never through this possibly replaced path.
            check_log_len(f.metadata()?.len(), good)?;
        }
        f.set_len(len)?;
        f.sync_all()?;
        self.reset_sync_log(name, len);
        Ok(())
    }

    fn remove(&mut self, name: &str) -> io::Result<()> {
        // What was handed to the log's thread is written first (a failure is the caller's: nothing is dropped). The thread
        // goes only once the file is gone (it would read a missing file as another log), and the next append starts one.
        #[cfg(not(target_arch = "wasm32"))]
        let thread = self.log_for(name).is_some();
        #[cfg(not(target_arch = "wasm32"))]
        if thread {
            self.flush_log()?;
        }
        self.folder.check()?;
        match std::fs::remove_file(self.path(name)) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        #[cfg(not(target_arch = "wasm32"))]
        if thread {
            self.log = None;
        }
        // (a removed log is a log of no bytes: what the next append is checked against)
        self.reset_sync_log(name, 0);
        Ok(())
    }

    fn describe(&self) -> String {
        self.dir.display().to_string()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        Some(Box::new(FsStore { dir: self.dir.clone(), folder: self.folder.clone(), sync_log: None, known_log_len: None, log: None }))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_log()
    }

    fn flush_later(&mut self) -> io::Result<FlushLog> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(writer) = &self.log {
            return writer.flush_later();
        }
        Ok(Box::new(|| Ok(())))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn check_writes(&mut self) -> WriteCheck {
        // (the log's thread only says when what it was handed is written. A drive that stalls would keep it from its next
        // flush, and quitting or closing the library from ending, so the folder is tried on a thread nothing waits for)
        let flushed = match self.flush_later() {
            Ok(flushed) => flushed,
            Err(e) => return WriteCheck::answered(Err(e)),
        };
        let (tx, check) = WriteCheck::new();
        let (folder, log, asked) = (self.folder.clone(), self.path(crate::journal::LOG), Arc::downgrade(&check.asked));
        let started = std::thread::Builder::new().name("catalog-check".into()).spawn(move || {
            let _ = tx.send(flushed().and_then(|()| try_write(&folder, &log, &asked)));
        });
        match started {
            Ok(_) => check,
            Err(e) => WriteCheck::answered(Err(e)),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn unwritten(&self) -> Option<(usize, String)> {
        self.log.as_ref().and_then(|w| w.unwritten())
    }

    /// (also where no thread could start: every append is then the caller's)
    #[cfg(not(target_arch = "wasm32"))]
    fn append_waits(&self) -> bool {
        self.log.is_none()
    }

    fn has_folder(&mut self, name: &str) -> io::Result<bool> {
        // (a link to a folder counts: what it points at is what another build would read)
        match std::fs::metadata(self.path(name)) {
            Ok(md) => Ok(md.is_dir()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            // can't tell: an error, not a guess that would let the open go on to write
            Err(e) => Err(e),
        }
    }
}

/// Counts the bytes written through it, and refuses more than [`MAX_READ`]: a file this store cannot read
/// back is not committed over the one it can (the write fails and the old file stays).
struct Counter<W> {
    inner: W,
    n: u64,
    limit: u64,
}

impl<W: io::Write> io::Write for Counter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.n.saturating_add(buf.len() as u64) > self.limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("more than the {} bytes a catalog file may hold", self.limit)));
        }
        let k = self.inner.write(buf)?;
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// In-memory files. Clones share the same files (so a test can "reopen" or corrupt them).
#[derive(Clone, Default)]
pub struct MemStore {
    pub files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    /// Offer a [`Store::background_writer`] (off by default: snapshots stay synchronous).
    pub background: bool,
}

impl MemStore {
    pub fn new() -> MemStore {
        MemStore::default()
    }
    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned()
    }
    pub fn set(&self, name: &str, data: Vec<u8>) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), data);
    }
}

impl Store for MemStore {
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.get(name))
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.set(name, data.to_vec());
        Ok(())
    }
    fn len(&mut self, name: &str) -> io::Result<Option<u64>> {
        Ok(self.files.lock().unwrap_or_else(|e| e.into_inner()).get(name).map(|data| data.len() as u64))
    }
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        use std::collections::btree_map::Entry;
        let mut data = Vec::new();
        fill(&mut data)?;
        match self.files.lock().unwrap_or_else(|e| e.into_inner()).entry(name.to_string()) {
            Entry::Occupied(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{name} already exists"))),
            Entry::Vacant(v) => {
                let n = data.len() as u64;
                v.insert(data);
                Ok(n)
            }
        }
    }
    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).entry(name.to_string()).or_default().extend_from_slice(data);
        Ok(())
    }
    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()> {
        if let Some(f) = self.files.lock().unwrap_or_else(|e| e.into_inner()).get_mut(name) {
            f.truncate(len as usize);
        }
        Ok(())
    }
    fn remove(&mut self, name: &str) -> io::Result<()> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).remove(name);
        Ok(())
    }
    fn describe(&self) -> String {
        "memory".into()
    }
    /// A file named `<name>/…` stands for a file inside folder `name`.
    fn has_folder(&mut self, name: &str) -> io::Result<bool> {
        let prefix = format!("{name}/");
        Ok(self.files.lock().unwrap_or_else(|e| e.into_inner()).keys().any(|k| k.starts_with(&prefix)))
    }
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        self.background.then(|| Box::new(self.clone()) as Box<dyn Store>)
    }
}

// (its one test plants a symlink, so the module is Unix-only: elsewhere `use super::*` would be unused)
#[cfg(all(test, unix))]
mod tests_staging {
    #[cfg(unix)]
    use super::*;

    /// A link planted at a staging name (`<name>.tmp`) is removed, never followed: the file it points to keeps its
    /// bytes and the save still lands (issue #1502).
    #[test]
    fn a_link_at_the_staging_name_is_never_written_through() {
        let dir = std::env::temp_dir().join(format!("lc-staging-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = FsStore::open(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("catalog.snap.tmp")).unwrap();
        store.write_atomic("catalog.snap", b"{}").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(dir.join("catalog.snap")).unwrap(), b"{}");
        std::os::unix::fs::symlink(&victim, dir.join("catalog.log.tmp")).unwrap();
        store.write_atomic_with("catalog.log", &mut |w| w.write_all(b"[1]")).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"[1]");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The journal's append and truncate (which recovery uses) refuse a non-regular file at the
    /// name instead of following it, so a link planted at `catalog.log` never receives library
    /// bytes (CWE-59, Audit row 107); the snapshot write already removes such a link (#1502).
    #[test]
    fn append_and_truncate_refuse_a_link_at_the_name() {
        let dir = std::env::temp_dir().join(format!("lc-log-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let victim = dir.join("victim.txt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("catalog.log")).unwrap();
        let mut store = FsStore::open(&dir).unwrap();
        assert!(store.append("catalog.log", b"appended").is_err());
        assert!(store.truncate("catalog.log", 0).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(std::fs::symlink_metadata(dir.join("catalog.log")).unwrap().file_type().is_symlink());
        // A regular file keeps working.
        std::fs::remove_file(dir.join("catalog.log")).unwrap();
        std::fs::write(dir.join("catalog.log"), b"abc").unwrap();
        store.truncate("catalog.log", 1).unwrap();
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"a");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// Issue #2552 on every system with file links, Windows included (review of #2637)
#[cfg(all(test, any(unix, windows)))]
mod tests_links {
    use super::*;

    /// A link planted at a catalog name is refused, never read through: the library is refused with a message
    /// naming it instead of having its log's target read and cut back, and a store read through one fails
    /// (issue #2552).
    #[test]
    fn links_at_catalog_names_are_never_read_through() {
        use crate::journal::{Journal, LOG};
        use crate::safe_file::plant_link;
        let symlink = |target: &std::path::Path, link: std::path::PathBuf| plant_link(target, &link);
        let dir = std::env::temp_dir().join(format!("lc-store-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = FsStore::open(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        // not a record: the journal would cut the log back to its last good record, here 0 bytes
        if let Err(e) = symlink(&victim, dir.join(LOG)) {
            lightcraft_testkit::skip!(System, "can't make a file link here: {e}");
            drop(store);
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let opened = Journal::open(Box::new(FsStore::open(&dir).unwrap()));
        let Err(e) = opened else { panic!("a library with a linked {LOG} was opened") };
        assert!(e.to_string().contains("is a link or not a regular file"), "{e}");

        // (append and cut back were refused before: append_and_truncate_refuse_a_link_at_the_name)
        symlink(&victim, dir.join("x.log")).unwrap();
        assert!(store.read("x.log").is_err(), "read through the link");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tests_failed_write {
    use super::*;

    fn dir_with_a_directory_at(tag: &str, name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(name)).unwrap();
        dir
    }

    mod counter_tests {
        use super::super::Counter;
        use std::io::Write;

        #[test]
        fn a_counter_refuses_what_passes_its_limit() {
            let mut c = Counter { inner: Vec::new(), n: 0, limit: 8 };
            c.write_all(b"12345678").unwrap();
            assert_eq!(c.write(b"9").unwrap_err().kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(c.inner, b"12345678");
        }
    }

    /// A write that can't land (here the rename fails, the name being a directory) leaves no staging file behind: the
    /// files a library keeps before an upgrade are "all or nothing", and a `.tmp` beside them is a copy lying about.
    #[test]
    fn write_atomic_that_fails_leaves_no_staging_file() {
        let dir = dir_with_a_directory_at("write-atomic-fails", "catalog.snap.v6-8");
        let mut store = FsStore::open(&dir).unwrap();
        assert!(store.write_atomic("catalog.snap.v6-8", b"{}").is_err());
        assert!(!dir.join("catalog.snap.v6-8.tmp").exists(), "a staging file was left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The streamed write cleans up the same way when the rename fails (it already did when the content can't be written).
    #[test]
    fn write_atomic_with_that_fails_to_rename_leaves_no_staging_file() {
        let dir = dir_with_a_directory_at("write-atomic-with-fails", "catalog.log");
        let mut store = FsStore::open(&dir).unwrap();
        assert!(store.write_atomic_with("catalog.log", &mut |w| w.write_all(b"[1]")).is_err());
        assert!(!dir.join("catalog.log.tmp").exists(), "a staging file was left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save that fails after another program put its own file at the staging name leaves that file alone.
    #[test]
    fn a_failed_write_keeps_another_programs_staging_file() {
        let dir = std::env::temp_dir().join(format!("lc-staging-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = FsStore::open(&dir).unwrap();
        let tmp = dir.join("catalog.snap.tmp");
        let mut taken = |_: &mut dyn std::io::Write| {
            std::fs::rename(&tmp, dir.join("moved"))?;
            std::fs::write(&tmp, b"theirs")?;
            Err(std::io::Error::other("the content could not be written"))
        };
        assert!(store.write_atomic_with("catalog.snap", &mut taken).is_err());
        assert_eq!(std::fs::read(&tmp).unwrap(), b"theirs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A log that is removed while its thread runs ends the thread: the next append starts one for the new, empty file, and is
    /// written (a thread that outlived its file would find another file than the one it wrote and hold the record back).
    #[test]
    fn removing_the_log_ends_its_writer() {
        let dir = std::env::temp_dir().join(format!("lc-remove-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = FsStore::open(&dir).unwrap();
        store.append("catalog.log", b"abc\n").unwrap();
        store.flush().unwrap();
        store.remove("catalog.log").unwrap();
        assert!(!dir.join("catalog.log").exists());
        store.append("catalog.log", b"de\n").unwrap();
        store.flush().unwrap();
        assert!(store.unwritten().is_none(), "nothing is held back");
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"de\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
