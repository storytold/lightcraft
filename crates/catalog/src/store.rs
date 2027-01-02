//! Byte storage for the catalog files (`catalog.snap`, its segments in `segments/`, `catalog.log`).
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
        .and_then(|()| crate::safe_file::sync_file(&file));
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
    /// never a mix (native: write temp + fsync + rename + best-effort directory flush).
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
    /// [`Store::sync`], so that several new files that only count once something else names them
    /// (a snapshot's segments) need one sync for all of them. A name that is taken is an
    /// [`io::ErrorKind::AlreadyExists`] error and that file keeps its content, even when another
    /// writer creates it at the same moment (that is the difference from reading first and then
    /// calling [`Store::write_atomic`]). `fill` is not called for a name that is taken already.
    /// Where a volume has neither an exclusive rename nor hard links (exFAT), [`FsStore`] copies
    /// the file into place, so a reader can see it growing and a crash can leave a part of it: a
    /// new file counts only once this has returned and something else names it. The default can't
    /// keep a taken name's content (its replacing write would overwrite): such a store refuses.
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        let _ = (name, fill);
        Err(io::Error::new(io::ErrorKind::Unsupported, "this store can't create new files"))
    }
    /// Make the files written with [`Store::write_new_with`] durable in their folders (the
    /// library's, and its `segments/` folder).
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
    /// Remove a file (a missing one is not an error). The removal need not survive a crash (the
    /// folder isn't synced), so a caller must cope with a removed file being back (the catalog
    /// removes unlisted segments when it opens). The default can't: such a store keeps what it
    /// was asked to remove.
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
    /// The names of the files it holds that it can be asked for by name (a file with a name no
    /// other call would accept isn't listed). That includes staging files (`*.tmp`) and other
    /// plain files of the folder, such as the lock, so a caller removes only names it knows as its
    /// own. The default can't: an error, not an empty list.
    fn list(&mut self) -> io::Result<Vec<String>> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "this store can't list its files"))
    }
    /// Whether the catalog's photos can be kept in segment files of their own (see
    /// [`crate::segments`]): the store can hold any number of files, list them and remove them.
    /// The default can't, and its catalog stays in one file.
    fn segmented(&self) -> bool {
        false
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

/// A name is a file of the library's folder, or of its segments folder (`segments/<file>`):
/// anything else (an absolute name, `..`, deeper folders) would leave the library and is refused
/// before the file system is touched. The segments folder's name is no file's, in any case. The
/// log has one spelling only: the store knows it (its thread, its recorded length) by that name,
/// while a case-insensitive folder would let another spelling reach the same file behind its back.
fn check_name(name: &str) -> io::Result<()> {
    let valid_part = |p: &str| !matches!(p, "" | "." | "..") && !p.contains(['\\', ':', '\0', '/']);
    let other_spelling_of_the_log = name != crate::journal::LOG && name.eq_ignore_ascii_case(crate::journal::LOG);
    let ok = match name.split_once('/') {
        None => valid_part(name) && !name.eq_ignore_ascii_case(crate::segments::SEGMENT_DIR) && !other_spelling_of_the_log,
        Some((folder, file)) => folder == crate::segments::SEGMENT_DIR && valid_part(file),
    };
    if ok { Ok(()) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{name:?} is not a name of the catalog's files"))) }
}

/// [`check_name`] for a write. A name that ends in `.tmp` (in any case: a folder that ignores case makes `a.TMP` the file
/// `a.tmp`) is a staging name, which a write clears (a leftover of a crashed save): no file is written under one, so a
/// write never removes a file that was stored. Such a name can still be read, listed and removed, so that a leftover can be.
fn check_written_name(name: &str) -> io::Result<()> {
    if name.as_bytes().last_chunk::<4>().is_some_and(|end| end.eq_ignore_ascii_case(b".tmp")) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{name:?} is a staging name, no file is written under it")));
    }
    check_name(name)
}

/// [`Store::write_new_with`]'s answer for a name that is taken.
fn taken(name: &str) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, format!("{name} already exists"))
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
        crate::safe_file::sync_data_file(f)?;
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
    /// The thread that writes the log (natively). An append to a file of the library's own folder starts it when none runs
    /// (a segment's appends are written without it, and so are all appends once the synchronous fallback has been used); `remove`
    /// of the log's file ends it, and the next append starts it again.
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
    /// Where the file `name` is (see [`check_name`]).
    fn path(&self, name: &str) -> io::Result<PathBuf> {
        check_name(name)?;
        Ok(self.dir.join(name))
    }
    /// The staging file of `name` (`<name>.tmp`, beside it), when `name` is one a write takes (see [`check_written_name`]).
    fn staging_path(&self, name: &str) -> io::Result<PathBuf> {
        check_written_name(name)?;
        self.path(&format!("{name}.tmp"))
    }
    /// The folder a file is in: the library's, or the one its name states (`segments/…`).
    fn folder_of(&self, name: &str) -> io::Result<PathBuf> {
        Ok(self.path(name)?.parent().map_or_else(|| self.dir.clone(), Path::to_path_buf))
    }
    /// The folder of `name`, if it is the library's own and there: `Ok(None)` when the segments
    /// folder isn't there (yet), an error when it is a file or a link (to a folder elsewhere).
    /// Nothing is created, so reading, cutting and removing never make a folder.
    fn existing_folder_of(&self, name: &str) -> io::Result<Option<PathBuf>> {
        Self::existing_folder(self.folder_of(name)?, &self.dir)
    }
    /// `folder` if it is the library's folder or a real folder inside it; `Ok(None)` when it isn't
    /// there (yet), an error when it is a file or a link.
    fn existing_folder(folder: PathBuf, library: &Path) -> io::Result<Option<PathBuf>> {
        if folder == library {
            return Ok(Some(folder));
        }
        match std::fs::symlink_metadata(&folder) {
            Ok(m) if m.is_dir() => Ok(Some(folder)),
            Ok(_) => Err(io::Error::other(format!("{} is not a folder", folder.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io::Error::new(e.kind(), format!("{}: {e}", folder.display()))),
        }
    }
    /// Make the folder's entries durable. Where a folder can't be opened to be synced (Windows,
    /// where `rename` is journaled by NTFS anyway) nothing is asked of it; on POSIX a failure is
    /// the caller's to know.
    fn sync_folder_checked(folder: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            let _ = folder;
            Ok(())
        }
        #[cfg(not(windows))]
        {
            match std::fs::File::open(folder) {
                Ok(d) => crate::safe_file::sync_file(&d).or_else(ignore_unsyncable),
                // (no such folder: nothing in it to make durable)
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => ignore_unsyncable(e),
            }
        }
    }
    /// Best-effort flush, where a failure changes nothing for the caller (the file is written and renamed already).
    fn sync_folder(folder: &Path) {
        crate::safe_file::sync_dir(folder);
    }

    pub(crate) fn matches_file_with(&self, name: &str, bytes: &[u8], after_match: impl FnOnce()) -> io::Result<Option<bool>> {
        use std::io::Read;

        self.folder.check()?;
        let path = self.path(name)?;
        // (a link or a file at `segments` is not followed: what is behind it isn't the library's file)
        let folder = self.folder_of(name)?;
        if folder != self.dir {
            match std::fs::symlink_metadata(&folder) {
                Ok(m) if !m.is_dir() => return Ok(Some(false)),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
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
            Err(e) if crate::safe_file::refused_by_the_open(&e) => return Ok(Some(false)),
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

    /// Run `write` with the staging file and the folder of `name`, the folder made if it has to be.
    /// A folder made here is taken away again when `write` fails (a library with an empty `segments`
    /// folder is refused when opened): only an empty one goes, so another writer's file keeps it, and
    /// a writer on another thread that then finds it gone returns that as its error.
    fn write_staged<T>(&self, name: &str, write: impl FnOnce(&Path, &Path) -> io::Result<T>) -> io::Result<T> {
        self.folder.check()?;
        let tmp = self.staging_path(name)?;
        let (folder, made) = self.folder_for(name)?;
        let written = write(&tmp, &folder);
        if written.is_err() && made && self.folder.check().is_ok() && std::fs::remove_dir(&folder).is_ok() {
            Self::sync_folder(&self.dir);
        }
        written
    }
    /// New content, written and fsynced into the staging file `tmp`: its handle and the content's
    /// length. The staging file is removed again if writing fails.
    fn stage(&self, tmp: &Path, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<(std::fs::File, u64)> {
        use std::io::Write;
        let mut file = create_staging(tmp)?;
        let written = (|| {
            let mut w = Counter { inner: io::BufWriter::with_capacity(1 << 20, &mut file), n: 0, limit: MAX_READ };
            fill(&mut w)?;
            w.flush()?;
            let n = w.n;
            drop(w);
            crate::safe_file::sync_file(&file)?;
            Ok(n)
        })();
        match written {
            Ok(n) => {
                check_staging(&self.folder, tmp, &file)?;
                Ok((file, n))
            }
            Err(e) => {
                let _ = discard_staging(&self.folder, tmp, &file);
                Err(e)
            }
        }
    }
    /// Refuse a name of [`Store::write_new_with`] that is taken (a dangling link counts), before
    /// any content is asked for. The publication itself never replaces: that guards against a file
    /// that appears meanwhile.
    fn check_free(&self, name: &str) -> io::Result<()> {
        // (first: a file or a link where the segments folder goes is the error that says so)
        if self.existing_folder_of(name)?.is_none() {
            return Ok(());
        }
        match std::fs::symlink_metadata(self.path(name)?) {
            Ok(_) => Err(taken(name)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
    /// Make sure the folder the file `name` goes into is there (the segments folder is made with
    /// its first file), and say whether this call made it. It has to be a folder of the library's
    /// own: a file of that name, or a link to a folder elsewhere, is an error that says so.
    fn folder_for(&self, name: &str) -> io::Result<(PathBuf, bool)> {
        let folder = self.folder_of(name)?;
        if folder == self.dir {
            return Ok((folder, false));
        }
        match std::fs::symlink_metadata(&folder) {
            Ok(m) if m.is_dir() => Ok((folder, false)),
            Ok(_) => Err(io::Error::other(format!("{} is not a folder", folder.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir_all(&folder).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", folder.display())))?;
                // (the new folder's entry in the library folder must survive a crash too: once per library)
                Self::sync_folder(&self.dir);
                Ok((folder, true))
            }
            Err(e) => Err(io::Error::new(e.kind(), format!("{}: {e}", folder.display()))),
        }
    }
}

/// A folder sync that failed because this file system can't sync folders (network and FUSE file
/// systems answer EINVAL, ENOTSUP or EBADF to fsync on a directory) is "can't be synced here",
/// as on Windows; anything else is a real I/O error.
#[cfg(not(windows))]
fn ignore_unsyncable(e: io::Error) -> io::Result<()> {
    if unsyncable(&e) { Ok(()) } else { Err(e) }
}

#[cfg(not(windows))]
fn unsyncable(e: &io::Error) -> bool {
    use io::ErrorKind::{InvalidInput, NotFound, Unsupported};
    let kind = matches!(e.kind(), InvalidInput | Unsupported | NotFound);
    #[cfg(unix)]
    let errno = {
        use rustix::io::Errno;
        e.raw_os_error().is_some_and(|n| [Errno::BADF, Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP].iter().any(|c| c.raw_os_error() == n))
    };
    #[cfg(not(unix))]
    let errno = false;
    kind || errno
}

/// Whether a directory entry whose type was asked for is a file. An entry that is gone by the
/// time it is looked at isn't one; any other failure is the caller's (a listing that skipped
/// the entry would pass for complete).
fn is_listed_file(kind: io::Result<std::fs::FileType>) -> io::Result<bool> {
    match kind {
        Ok(t) => Ok(t.is_file()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// A new staging file at `tmp`: whatever is already there (a leftover from a crashed save, or a link) is removed first
/// (a link itself, never what it points to), then the file is created exclusively, so a write never follows a link
/// planted at that name into another file (issue #1502). Also writes the lock's owner note.
pub(crate) fn create_staging(tmp: &std::path::Path) -> io::Result<std::fs::File> {
    if std::fs::symlink_metadata(tmp).is_ok() {
        std::fs::remove_file(tmp)?;
    }
    std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(tmp)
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
        if self.existing_folder_of(name)?.is_none() {
            return Ok(None);
        }
        let bytes = match crate::safe_file::open_regular(&self.path(name)?, std::fs::OpenOptions::new().read(true))? {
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
        self.write_staged(name, |tmp, folder| {
            let mut f = create_staging(tmp)?;
            let staged = (|| {
                f.write_all(data)?;
                crate::safe_file::sync_file(&f)?;
                check_staging(&self.folder, tmp, &f)?;
                crate::safe_file::rename_over(tmp, &self.path(name)?, Some(&f))
            })();
            if let Err(e) = staged {
                // no staging file is left beside the library (a kept copy is all or nothing), unless it is no longer ours: a
                // folder or a name that came to belong to another save keeps its file
                let _ = discard_staging(&self.folder, tmp, &f);
                return Err(e);
            }
            // (renamed already: a folder that can't be synced is no reason to say nothing was written)
            Self::sync_folder(folder);
            Ok(())
        })?;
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
        if self.existing_folder_of(name)?.is_none() {
            return Ok(None);
        }
        match std::fs::metadata(self.path(name)?) {
            Ok(m) => Ok(Some(m.len())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn matches_file(&mut self, name: &str, bytes: &[u8]) -> io::Result<Option<bool>> {
        self.matches_file_with(name, bytes, || {})
    }

    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        // (a staging name is refused, as in the other writes)
        self.staging_path(name)?;
        // the log's thread holds that file: it is taken
        #[cfg(not(target_arch = "wasm32"))]
        if self.log_for(name).is_some() {
            return Err(taken(name));
        }
        let dest = self.path(name)?;
        self.folder.check()?;
        self.check_free(name)?;
        let n = if name.starts_with(crate::segments::SEGMENT_PREFIX) {
            self.write_staged(name, |tmp, _| {
                let (file, n) = self.stage(tmp, fill)?;
                // (may copy into place, see the trait: fine for a segment, which no snapshot names before this returned;
                // refusing would leave a library on such a drive unable to be saved in segments)
                let published = crate::safe_file::publish_catalog_recovery(&self.folder, tmp, &file, &dest, || {});
                // (after a rename the staging name is gone; after a hard link or a copy, or a failure, it is left over)
                let _ = discard_staging(&self.folder, tmp, &file);
                published?;
                Ok(n)
            })?
        } else {
            crate::safe_file::write_new_with(&self.folder, &dest, fill, |_| {})?
        };
        self.reset_sync_log(name, n);
        Ok(n)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.folder.check()?;
        // The files written with `write_new_with` are the segments, in their folder; the library
        // folder too, for that folder itself when it is new. (Where a folder can't be opened,
        // renames are journaled anyway.)
        // A failure is the snapshot's: `catalog.snap` must not name segments whose entries may
        // not survive a crash.
        // (the segments folder, where it is: a link to a folder is an error, as for every other operation on it. A file
        // or a dangling link there is no folder, as `has_folder` answers: nothing can be waiting to be synced, every
        // write into it being refused, and the recovery of a damaged log comes through here)
        if self.has_folder(crate::segments::SEGMENT_DIR)?
            && let Some(segments) = Self::existing_folder(self.dir.join(crate::segments::SEGMENT_DIR), &self.dir)?
        {
            Self::sync_folder_checked(&segments)?;
        }
        Self::sync_folder_checked(&self.dir)
    }

    fn write_atomic_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = self.log_for(name) {
            // (the log is small: buffered, and replaced by its thread after the appends before)
            let mut buf = Vec::new();
            fill(&mut buf)?;
            w.replace(&buf)?;
            return Ok(buf.len() as u64);
        }
        // (before anything is made: a name that is refused leaves nothing behind)
        let dest = self.path(name)?;
        let n = self.write_staged(name, |tmp, folder| {
            let (file, n) = self.stage(tmp, fill)?;
            if let Err(e) = crate::safe_file::rename_over(tmp, &dest, Some(&file)) {
                // (as in `write_atomic`: the staging file goes unless it came to belong to another save)
                let _ = discard_staging(&self.folder, tmp, &file);
                return Err(e);
            }
            // (renamed already: a folder that can't be synced is no reason to say nothing was written)
            Self::sync_folder(folder);
            Ok(n)
        })?;
        self.reset_sync_log(name, n);
        Ok(n)
    }

    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        use std::io::Write;
        // (a staging name is refused as in the other writes, before the log's thread is started or used)
        self.staging_path(name)?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            // (not a segment: that is appended to by the code below, which checks its folder on every append)
            if self.log.is_none()
                && self.sync_log.is_none()
                && !name.starts_with(crate::segments::SEGMENT_PREFIX)
                && !crate::fault::on_caller(&self.dir)
            {
                self.folder.check()?;
                let path = self.path(name)?;
                check_regular_directory_entry(&path)?;
                // made here when missing, so the open's errors are this append's and its entry is durable; never
                // through a link at the name (#2552)
                let (_, created) = crate::safe_file::open_or_create_regular(&path, std::fs::OpenOptions::new().append(true))?;
                if created {
                    Self::sync_folder(&self.dir);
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
        // (a file in a folder of the library's own: the segments folder is made by a write, not here)
        let Some(folder) = self.existing_folder_of(name)? else {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{name:?}: its folder is not there")));
        };
        // A note-bearing copy can pass the folder check while an old handle still names the
        // moved-away folder. As the log thread does, reopen the current path for every batch.
        let path = self.path(name)?;
        check_regular_directory_entry(&path)?;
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
        let (mut f, created) = crate::safe_file::open_or_create_regular(&path, &options)?;
        if created {
            Self::sync_folder(&folder);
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
            .and_then(|()| crate::safe_file::sync_data_file(&f));
        #[cfg(target_arch = "wasm32")]
        let written = f.write_all(data).and_then(|()| crate::safe_file::sync_data_file(&f));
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
        if self.existing_folder_of(name)?.is_none() {
            return Ok(());
        }
        // a link at the name is refused, not cut: a log linked elsewhere would empty that file (issue #2552)
        let Some(f) = crate::safe_file::open_regular(&self.path(name)?, std::fs::OpenOptions::new().write(true))? else {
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
        crate::safe_file::sync_file(&f)?;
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
        // (a file in a folder of the library's own, as for writing and listing: never through a link)
        if self.existing_folder_of(name)?.is_some() {
            match std::fs::remove_file(self.path(name)?) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if thread {
            self.log = None;
        }
        // (a removed log is a log of no bytes: what the next append is checked against)
        self.reset_sync_log(name, 0);
        Ok(())
    }

    fn list(&mut self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            if is_listed_file(entry.file_type())?
                && let Ok(name) = entry.file_name().into_string()
                && self.path(&name).is_ok()
            {
                names.push(name);
            }
        }
        // and the segments, by the names the catalog gives them (`segments/…`): in a folder of
        // the library's own (a file of that name, or a link to a folder elsewhere, is an error:
        // what is listed here may be removed)
        let folder = self.dir.join(crate::segments::SEGMENT_DIR);
        let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", folder.display()));
        match std::fs::symlink_metadata(&folder) {
            Ok(m) if !m.is_dir() => return Err(io::Error::other(format!("{} is not a folder", folder.display()))),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(names),
            Err(e) => return Err(named(e)),
        }
        match std::fs::read_dir(&folder) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    if is_listed_file(entry.file_type())?
                        && let Ok(name) = entry.file_name().into_string()
                        && self.path(&format!("{}{name}", crate::segments::SEGMENT_PREFIX)).is_ok()
                    {
                        names.push(format!("{}{name}", crate::segments::SEGMENT_PREFIX));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(named(e)),
        }
        Ok(names)
    }

    fn segmented(&self) -> bool {
        true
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
        let (folder, log, asked) = (self.folder.clone(), self.dir.join(crate::journal::LOG), Arc::downgrade(&check.asked));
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
        // (`segments` as a bare name is not a file's name (`path` refuses it), but it is the
        // folder the journal asks after, so it joins the library folder directly)
        let path = if name == crate::segments::SEGMENT_DIR { self.dir.join(name) } else { self.path(name)? };
        // (a link to a folder counts: what it points at is what another build would read)
        match std::fs::metadata(path) {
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
    /// Keep the catalog in one file, like a store that can't hold segments (see
    /// [`Store::segmented`]; off by default).
    pub single_file: bool,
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
        check_written_name(name)?;
        self.set(name, data.to_vec());
        Ok(())
    }
    fn len(&mut self, name: &str) -> io::Result<Option<u64>> {
        Ok(self.files.lock().unwrap_or_else(|e| e.into_inner()).get(name).map(|data| data.len() as u64))
    }
    fn write_new_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        use std::collections::btree_map::Entry;
        check_written_name(name)?;
        // (before `fill`; the entry below refuses one that appears meanwhile)
        if self.files.lock().unwrap_or_else(|e| e.into_inner()).contains_key(name) {
            return Err(taken(name));
        }
        let mut data = Vec::new();
        fill(&mut data)?;
        match self.files.lock().unwrap_or_else(|e| e.into_inner()).entry(name.to_string()) {
            Entry::Occupied(_) => Err(taken(name)),
            Entry::Vacant(v) => {
                let n = data.len() as u64;
                v.insert(data);
                Ok(n)
            }
        }
    }
    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        check_written_name(name)?;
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
    fn list(&mut self) -> io::Result<Vec<String>> {
        Ok(self.files.lock().unwrap_or_else(|e| e.into_inner()).keys().cloned().collect())
    }
    fn segmented(&self) -> bool {
        !self.single_file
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

#[cfg(all(test, unix))]
mod tests_sync_errors {
    use super::unsyncable;
    use rustix::io::Errno;
    use std::io::{Error, ErrorKind};

    /// A file system that can't sync a folder (EINVAL, ENOTSUP, EBADF) does not fail a save; a
    /// real I/O error (EIO, ENOSPC) does.
    #[test]
    fn only_real_io_errors_fail_a_folder_sync() {
        let of = |e: Errno| Error::from_raw_os_error(e.raw_os_error());
        for e in [Errno::BADF, Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP] {
            assert!(unsyncable(&of(e)), "{e:?}");
        }
        assert!(unsyncable(&Error::from(ErrorKind::Unsupported)) && unsyncable(&Error::from(ErrorKind::InvalidInput)));
        for e in [Errno::IO, Errno::NOSPC] {
            assert!(!unsyncable(&of(e)), "{e:?}");
        }
    }
}

#[cfg(all(test, unix))]
mod tests_listing {
    use super::{FsStore, Store};

    /// A file whose name the store would refuse for every other call isn't listed, so a name
    /// that is listed can always be read and removed.
    #[test]
    fn a_listed_name_is_one_the_store_accepts() {
        let dir = std::env::temp_dir().join(format!("lc-listing-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = FsStore::open(&dir).unwrap();
        std::fs::write(dir.join("a:b"), b"").unwrap();
        std::fs::write(dir.join("catalog.snap"), b"").unwrap();
        std::fs::create_dir_all(dir.join("segments")).unwrap();
        std::fs::write(dir.join("segments/1:1.json"), b"").unwrap();
        assert_eq!(store.list().unwrap(), ["catalog.snap"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, unix))]
mod tests_segment_folder {
    use super::*;

    /// A library whose `segments` is a link to a folder elsewhere (with `seg.json` in it) or a plain file.
    fn library(tag: &str, link: bool) -> io::Result<(PathBuf, PathBuf, FsStore)> {
        let root = std::env::temp_dir().join(format!("lc-seg-folder-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dir, outside) = (root.join("lib"), root.join("outside"));
        std::fs::create_dir_all(&outside)?;
        std::fs::write(outside.join("seg.json"), b"keep")?;
        let store = FsStore::open(&dir)?;
        if link {
            std::os::unix::fs::symlink(&outside, dir.join("segments"))?;
        } else {
            std::fs::write(dir.join("segments"), b"not a folder")?;
        }
        Ok((root, outside, store))
    }

    /// `read` never returns the bytes of a file behind a `segments` link (or a file named `segments`).
    #[test]
    fn read_refuses_a_segments_folder_that_is_not_a_real_folder() {
        for link in [true, false] {
            let (root, _, mut store) = library(&format!("read{link}"), link).unwrap();
            assert!(store.read("segments/seg.json").is_err(), "link: {link}");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// `append` and `truncate` never change a file behind a `segments` link (or a file named `segments`).
    #[test]
    fn append_and_truncate_refuse_a_segments_folder_that_is_not_a_real_folder() {
        for link in [true, false] {
            let (root, outside, mut store) = library(&format!("cut{link}"), link).unwrap();
            assert!(store.append("segments/seg.json", b"more").is_err(), "append, link: {link}");
            assert!(store.truncate("segments/seg.json", 0).is_err(), "truncate, link: {link}");
            assert_eq!(std::fs::read(outside.join("seg.json")).unwrap(), b"keep");
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// A file behind a `segments` link is not the library's, even with the same bytes: it does not match.
    #[test]
    fn matches_file_passes_over_a_linked_segments_folder() {
        let (root, _, mut store) = library("match", true).unwrap();
        assert_eq!(store.matches_file("segments/seg.json", b"keep").unwrap(), Some(false));
        std::fs::remove_file(store.dir().join("segments")).unwrap();
        std::fs::create_dir_all(store.dir().join("segments")).unwrap();
        std::fs::write(store.dir().join("segments/seg.json"), b"keep").unwrap();
        assert_eq!(store.matches_file("segments/seg.json", b"keep").unwrap(), Some(true));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A library with a real `segments` folder, or none yet, works as before: reads and cuts
    /// of a missing file are "nothing", and no folder is made by them.
    #[test]
    fn a_real_or_missing_segments_folder_is_unchanged() {
        let root = std::env::temp_dir().join(format!("lc-seg-folder-real-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut store = FsStore::open(&root).unwrap();
        assert_eq!(store.read("segments/1.json").unwrap(), None);
        store.truncate("segments/1.json", 0).unwrap();
        store.remove("segments/1.json").unwrap();
        assert!(!root.join("segments").exists());
        std::fs::create_dir_all(root.join("segments")).unwrap();
        std::fs::write(root.join("segments/1.json"), b"abc").unwrap();
        assert_eq!(store.read("segments/1.json").unwrap(), Some(b"abc".to_vec()));
        store.append("segments/1.json", b"d").unwrap();
        // (a segment is appended to through the handle that checks its folder; the log's thread is not started for it)
        #[cfg(not(target_arch = "wasm32"))]
        assert!(store.log.is_none());
        store.truncate("segments/1.json", 2).unwrap();
        assert_eq!(std::fs::read(root.join("segments/1.json")).unwrap(), b"ab");
        assert_eq!(store.read("segments/2.json").unwrap(), None);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod tests_names_and_sync {
    use super::*;

    fn library(tag: &str) -> (PathBuf, FsStore) {
        let dir = std::env::temp_dir().join(format!("lc-names-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = FsStore::open(&dir).unwrap();
        (dir, store)
    }

    /// A name that ends in `.tmp` is a staging name, which a write clears: no write is made under one, so no stored
    /// file is lost to a staging file, while a leftover can still be read, listed and removed.
    #[test]
    fn no_file_is_written_under_a_staging_name() {
        let (dir, mut store) = library("staging");
        std::fs::create_dir_all(dir.join("segments")).unwrap();
        std::fs::write(dir.join("segments/a.json.tmp"), b"old").unwrap();
        let fill = &mut |w: &mut dyn io::Write| w.write_all(b"new");
        for name in ["segments/a.json.tmp", "x.tmp", "x.TMP", "catalog.log.TMP"] {
            assert_eq!(store.write_new_with(name, fill).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.write_atomic_with(name, fill).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.write_atomic(name, b"new").unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.append(name, b"new").unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
        }
        assert!(!dir.join("catalog.log.TMP").exists());
        assert_eq!(std::fs::read(dir.join("segments/a.json.tmp")).unwrap(), b"old", "the leftover was not touched");
        assert!(!dir.join("x.tmp").exists() && !dir.join("x.tmp.tmp").exists());
        assert_eq!(store.read("segments/a.json.tmp").unwrap(), Some(b"old".to_vec()));
        assert!(store.list().unwrap().contains(&"segments/a.json.tmp".to_string()));
        store.remove("segments/a.json.tmp").unwrap();
        assert!(!dir.join("segments/a.json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The memory store refuses the names the file store refuses, so a test can't pass on one.
    #[test]
    fn the_memory_store_takes_no_name_the_file_store_refuses() {
        let mut store = MemStore::new();
        for name in ["../x", "a/b", "segments", "Segments", "segments/", "a:b", "CATALOG.LOG", "x.tmp"] {
            assert_eq!(store.write_new_with(name, &mut |w| w.write_all(b"x")).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.write_atomic(name, b"x").unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.append(name, b"x").unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
        }
        assert!(store.list().unwrap().is_empty());
    }

    /// The log is known by one spelling (its thread and recorded length are kept under it), and a folder that ignores case
    /// would let another one reach the same file: no call accepts one.
    #[test]
    fn the_log_has_one_spelling() {
        let (dir, mut store) = library("log-name");
        std::fs::write(dir.join("catalog.log"), b"abc").unwrap();
        for name in ["CATALOG.LOG", "Catalog.log"] {
            assert_eq!(store.remove(name).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.read(name).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.truncate(name, 1).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.append(name, b"d").unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
            assert_eq!(store.write_atomic(name, b"d").unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
        }
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"abc");
        assert_eq!(store.read("catalog.log").unwrap(), Some(b"abc".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A log made by `write_new_with` is the length the store recorded for it: after a read that found no log, cutting it
    /// back is not refused as the replacement of a log of another length.
    #[test]
    fn a_log_created_by_write_new_with_can_be_cut() {
        let (dir, mut store) = library("new-log");
        assert_eq!(store.read("catalog.log").unwrap(), None);
        store.write_new_with("catalog.log", &mut |w| w.write_all(b"abc")).unwrap();
        store.truncate("catalog.log", 2).unwrap();
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"ab");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `sync` is for the folder that holds the new segments: a link to a folder at `segments` is an error (the entries of
    /// that folder are not made durable); a missing folder, a file or a dangling link is nothing to sync, a real one is
    /// synced.
    #[cfg(unix)]
    #[test]
    fn sync_refuses_a_linked_segments_folder_and_passes_over_a_file() {
        let (dir, mut store) = library("sync");
        store.sync().unwrap();
        std::fs::create_dir_all(dir.join("segments")).unwrap();
        store.sync().unwrap();
        std::fs::remove_dir(dir.join("segments")).unwrap();
        let outside = dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("segments")).unwrap();
        assert!(store.sync().unwrap_err().to_string().contains("not a folder"));
        std::fs::remove_file(dir.join("segments")).unwrap();
        std::os::unix::fs::symlink(dir.join("nowhere"), dir.join("segments")).unwrap();
        store.sync().unwrap();
        std::fs::remove_file(dir.join("segments")).unwrap();
        std::fs::write(dir.join("segments"), b"not a folder").unwrap();
        store.sync().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The log's file is the log thread's: it is taken for `write_new_with`, and the thread goes on appending to it.
    #[test]
    fn the_log_the_thread_holds_is_a_taken_name() {
        let (dir, mut store) = library("log-taken");
        store.append("catalog.log", b"a\n").unwrap();
        store.flush().unwrap();
        let e = store.write_new_with("catalog.log", &mut |w| w.write_all(b"other")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{e}");
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"a\n");
        store.append("catalog.log", b"b\n").unwrap();
        store.flush().unwrap();
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"a\nb\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `sync` is for the folder the store opened: an empty one that took its place is not synced in its stead.
    #[cfg(unix)]
    #[test]
    fn sync_refuses_a_folder_that_replaced_the_one_opened() {
        let (dir, mut store) = library("sync-moved");
        store.sync().unwrap();
        let away = dir.with_extension("away");
        let _ = std::fs::remove_dir_all(&away);
        std::fs::rename(&dir, &away).unwrap();
        std::fs::create_dir(&dir).unwrap();
        assert!(store.sync().is_err());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&away);
    }

    /// An append that creates a segment makes its entry durable in the segments folder, not only in the library's: where the
    /// segments folder can't be opened to be synced there is one sync less.
    #[cfg(unix)]
    #[test]
    fn an_append_that_creates_a_segment_syncs_its_folder() {
        use crate::safe_file::syncs_on_this_thread;
        use std::os::unix::fs::PermissionsExt;
        let (dir, mut store) = library("append-sync");
        let segments = dir.join("segments");
        std::fs::create_dir_all(&segments).unwrap();
        let mut syncs_of_an_append = |name: &str| {
            let before = syncs_on_this_thread();
            store.append(name, b"x").unwrap();
            syncs_on_this_thread() - before
        };
        let creating = syncs_of_an_append("segments/a.json");
        assert!(creating > syncs_of_an_append("segments/a.json"), "an append to a file that is there syncs no folder");
        std::fs::set_permissions(&segments, std::fs::Permissions::from_mode(0o300)).unwrap();
        // (root opens it all the same)
        if std::fs::File::open(&segments).is_err() {
            assert!(creating > syncs_of_an_append("segments/b.json"));
        }
        std::fs::set_permissions(&segments, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
