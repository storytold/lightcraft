//! Rendered thumbnails on disk: `<dir>/<2 hex>/<32 hex>.lcthumb`, bounded in bytes.
//!
//! The cache is disposable: files are written via temp + rename (readers never see partial
//! files) but not fsynced; unreadable files are deleted and re-rendered. When the total size
//! exceeds the budget, the least recently used files (by modification time) are removed down to
//! 80 % of the budget.
//!
//! A file is named after what it shows, not after a photo, so the cache can't tell by itself which files nothing
//! will ask for again; the engine can (issue #4690, `lightcraft_engine::thumbs_sweep`): it removes a photo's files
//! by name when the photo leaves the library ([`DiskCache::remove`]), and now and then sweeps the folder for files
//! that no photo's current look is under and that were not used for a while ([`DiskCache::sweep`]).
//!
//! **The cache is nobody's pictures** (issues #610, #1066). A library is often in the person's
//! Pictures folder, which photo galleries and backups look through, so:
//! - its files are JPEG data under a name that is no picture's ([`EXT`]). They used to be
//!   `.jpg`, and every thumbnail (one per photo, size and state of its edits) showed up in the
//!   system's gallery as a photo of the person's. Files from then are taken over under the new
//!   name: one that is asked for at once, the rest when the cache is tidied
//!   ([`DiskCache::take_over_old`], which the engine does once per folder in the background).
//!   Nothing is rendered again for it.
//! - reading writes nothing. A file's date was brought forward on every read, so every launch
//!   made every thumbnail in view look new; now only one that was not used for [`STALE`] is
//!   touched. What was read in this session is remembered in memory, and a full cache lets it
//!   go last.
//! - a folder that holds nothing but the cache is tagged as one ([`TAG`]): when the cache
//!   makes it, and when it is tidied.
//!
//! An older build that is run again writes `.jpg` files once more; in a folder that was tidied
//! already those are taken over one by one as they are asked for, and the rest go as the cache
//! fills.
//!
//! The cache only ever lists, counts, renames or deletes files of its own name shape
//! (`<2 hex>/<32 hex>.lcthumb`, the `.jpg` of before, and the `<32 hex>.tmp…` temp files of
//! [`DiskCache::put`], see [`is_cache_file`]): the directory may be shared with other files
//! (e.g. a library opened on a photo folder that already has a `thumbs/` folder), and those are
//! never touched (issue #98). A shard directory that is a symlink or junction is not followed
//! (issue #1504).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use lightcraft_raster::Rgba8;

use crate::Hash128;

const QUALITY: u8 = 90;

/// What a cached thumbnail's file is named after its key: not a picture's ending, so that
/// nothing that looks for the person's photos takes the cache for them.
pub const EXT: &str = "lcthumb";
/// What it was named before (JPEG data then as now).
const OLD_EXT: &str = "jpg";

/// How long a thumbnail goes unused before a read brings its date forward (the date is what a
/// full cache lets go by, oldest first). Reads within it write nothing.
pub const STALE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// The file that says the cache has looked through its folder for thumbnails under the name
/// of before and taken them over ([`DiskCache::take_over_old`]): written after a whole pass,
/// whatever else the folder holds, so that it is done once.
const TIDIED: &str = ".lightcraft-thumbs";

/// The file that says when the cache was last swept for files nothing uses ([`DiskCache::sweep`]): its date is
/// when, its text what the engine noted then ([`DiskCache::swept`]).
const SWEPT: &str = ".lightcraft-swept";

/// The file that says the cache was cleared while its files are still being deleted ([`DiskCache::begin_clear`],
/// issue #4689): every cache file dated up to it is gone as far as the cache is concerned, and is deleted in the
/// background ([`DiskCache::finish_clear`]), also at a later open when the app quit first. Its own date is the line,
/// taken on the folder's clock: a network drive dates files by the server's clock, not this computer's.
const CLEARING: &str = ".lightcraft-clearing";

/// How long after a clear's line a file written while its files are deleted is dated ([`DiskCache::put`]): a tick of
/// the coarsest file clock (FAT dates files to 2 s), so that the file is after the line on every drive.
const AFTER_LINE: std::time::Duration = std::time::Duration::from_secs(2);

/// Files an operating system leaves in a folder that was looked at: nobody's, and no reason
/// to take a folder for more than a cache.
const DROPPINGS: [&str; 3] = [".DS_Store", "desktop.ini", "Thumbs.db"];

/// How many files a tidy goes through between two looks at the gate ([`DiskCache::set_gate`]):
/// a pass over a big cache takes a while, and a `stat` for every file would add to it.
pub(crate) const TIDY_GATE_EVERY: usize = 256;

/// The file that says a folder is a cache, for backup programs and the like (the Cache
/// Directory Tagging Specification: the first line is the signature).
pub const TAG: &str = "CACHEDIR.TAG";
const TAG_TEXT: &str = "Signature: 8a477f597d28d172789f06886806bc55\n\
# This folder holds LightCraft's thumbnail cache. It is safe to delete: LightCraft renders what it needs again.\n\
# See https://bford.info/cachedir/\n";

/// Whether the cache may change its folder now (see [`DiskCache::set_gate`]).
pub type WriteGate = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct DiskCache {
    dir: PathBuf,
    /// Bytes the cache may hold (changed in place by [`DiskCache::set_budget`]).
    budget: AtomicU64,
    /// Bytes on disk (`None` until first scanned).
    total: Mutex<Option<u64>>,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub writes: AtomicU64,
    /// The thumbnails read in this session: a full cache lets them go last ([`Self::prune`]).
    read: Mutex<std::collections::HashSet<u128>>,
    /// Asked before anything in the folder is written, renamed or removed (issue #3240).
    gate: OnceLock<WriteGate>,
    /// What a sweep notes in the folder ([`Self::set_sweep_note`]).
    sweep_note: OnceLock<String>,
    /// While a clear's files are being deleted ([`CLEARING`]): the date up to which a cache file counts as gone.
    cleared_before: Mutex<Option<std::time::SystemTime>>,
    /// How many clears this cache began (changed under the lock of [`Self::cleared_before`]): a read that saw another
    /// count before it opened its file opened one of before a clear, also when that clear's deleting is over by the
    /// time it looks ([`Self::gone_since`]).
    clears: AtomicU64,
    /// Tests: run once, at the point of a read it names: `"open"`, between its open of a file and its look at whether
    /// the file is gone; `"count"`, between its look at the clear's line and its look at the count of clears;
    /// `"counted"`, between [`Self::count`]'s listing and its keeping the size.
    #[cfg(test)]
    pub(crate) hook: Mutex<Option<(&'static str, TestHook)>>,
    /// Tests: the folder that can't be listed (a network drive that dropped out a moment).
    #[cfg(test)]
    pub(crate) unlistable: Mutex<Option<PathBuf>>,
    /// The latest date this cache gave a file itself (a write while a clear's files are deleted, a read that brings
    /// a date forward): a clear begun after it has its line no earlier ([`Self::begin_clear`]).
    dated: Mutex<Option<std::time::SystemTime>>,
    /// When this cache object was made (the library opened).
    opened: std::time::SystemTime,
}

impl DiskCache {
    pub fn new(dir: &Path, budget: u64) -> DiskCache {
        // (a clear that a quit cut short: its files are still gone, and the rest is deleted when the engine says)
        let cleared_before = std::fs::symlink_metadata(dir.join(CLEARING)).ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok());
        DiskCache {
            dir: dir.to_path_buf(),
            budget: AtomicU64::new(budget),
            total: Mutex::new(None),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            read: Mutex::new(Default::default()),
            gate: OnceLock::new(),
            sweep_note: OnceLock::new(),
            cleared_before: Mutex::new(cleared_before),
            clears: AtomicU64::new(0),
            #[cfg(test)]
            hook: Mutex::new(None),
            #[cfg(test)]
            unlistable: Mutex::new(None),
            dated: Mutex::new(None),
            opened: std::time::SystemTime::now(),
        }
    }

    /// When this cache object was made: the files written or read since are this session's.
    pub fn opened(&self) -> std::time::SystemTime {
        self.opened
    }

    /// The date up to which a cache file counts as cleared, while a clear's files are being deleted.
    fn cleared_line(&self) -> Option<std::time::SystemTime> {
        *self.cleared_before.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a file dated `at` counts as cleared ([`Self::begin_clear`]): while there is a line, one dated up to it
    /// (a file written in the same tick of the clock as the mark, before it, is gone too). A file written since is
    /// dated after the line ([`AFTER_LINE`]), so this is a test of the file itself, whatever its name.
    fn gone(&self, at: Option<std::time::SystemTime>) -> bool {
        self.cleared_line().is_some_and(|line| at.is_some_and(|at| at <= line))
    }

    /// What a read notes before it opens a file, for [`Self::gone_since`]: the clear's line, and how many clears began.
    fn seen(&self) -> Seen {
        let line = self.cleared_before.lock().unwrap_or_else(|e| e.into_inner());
        Seen { line: *line, clears: self.clears.load(Ordering::SeqCst) }
    }

    /// Tests: what [`Self::hook`] says to do at `point`, once.
    fn test_point(&self, point: &'static str) {
        #[cfg(test)]
        {
            let mut hook = self.hook.lock().unwrap_or_else(|e| e.into_inner());
            if hook.as_ref().is_some_and(|(at, _)| *at == point)
                && let Some((_, f)) = hook.take()
            {
                drop(hook);
                f(self);
            }
        }
        #[cfg(not(test))]
        let _ = point;
    }

    /// The entries of `dir`, for [`Self::scan_noting`].
    fn list(&self, dir: &Path) -> std::io::Result<std::fs::ReadDir> {
        #[cfg(test)]
        if self.unlistable.lock().unwrap_or_else(|e| e.into_inner()).as_deref() == Some(dir) {
            return Err(std::io::Error::other("can't be listed (test)"));
        }
        std::fs::read_dir(dir)
    }

    /// Note that this cache gave a file the date `at` itself.
    fn note_dated(&self, at: std::time::SystemTime) {
        let mut dated = self.dated.lock().unwrap_or_else(|e| e.into_inner());
        *dated = Some(dated.map_or(at, |d| d.max(at)));
    }

    /// The bytes of the file at `p` and whether a clear left it to delete, both of the one file opened (a write may
    /// put another file under the name meanwhile). `None`: no file there, or it can't be read.
    fn read_file(&self, p: &Path) -> Option<(Vec<u8>, bool)> {
        use std::io::Read;
        let before = self.seen();
        let mut f = std::fs::File::open(p).ok()?;
        self.test_point("open");
        let at = f.metadata().and_then(|m| m.modified()).ok();
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).ok()?;
        Some((bytes, self.gone_since(before, at)))
    }

    /// Whether a file dated `at`, opened after `before` was noted, counts as cleared: a clear began since it was opened
    /// (it was there before that clear, whose deleting may be over by now and its line gone), or by the line it was
    /// opened under (a clear whose deleting removed the file and finished since), or by the line now.
    fn gone_since(&self, before: Seen, at: Option<std::time::SystemTime>) -> bool {
        if before.line.is_some_and(|line| at.is_some_and(|at| at <= line)) || self.gone(at) {
            return true;
        }
        self.test_point("count");
        // (the count last: a clear begun after the line was looked at has changed it, also when its deleting is over and
        // its line gone by now)
        self.clears.load(Ordering::SeqCst) != before.clears
    }

    /// How many clears this cache object began (or made at once, [`Self::clear`]): a deleting that ends looks at it,
    /// to tell whether a clear came since it began.
    pub fn clears_begun(&self) -> u64 {
        self.clears.load(Ordering::SeqCst)
    }

    /// Whether a clear's files are still being deleted ([`Self::begin_clear`]), in this session or one before.
    pub fn clearing(&self) -> bool {
        self.cleared_line().is_some()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Bytes the cache may hold.
    pub fn budget(&self) -> u64 {
        self.budget.load(Ordering::Relaxed)
    }

    /// Change the budget in place: the files stay valid (they are keyed by content), so a resize
    /// keeps them; a smaller budget is enforced by the next write, like any other overflow.
    pub fn set_budget(&self, bytes: u64) {
        self.budget.store(bytes, Ordering::Relaxed);
    }

    /// Ask `gate` before this cache writes, renames or removes anything in its folder: a `false`
    /// leaves the folder as it is (a write is not made and reports `false`, a tidy does nothing).
    /// The library gives one that says `false` while its path leads to another folder than the one
    /// it was opened from, so a share mounted over the library neither gets this library's
    /// thumbnails nor has its own pruned to this library's budget (issue #3240). Reads are not
    /// gated: a thumbnail is named after what it shows, so another folder's is as good. Set once
    /// (a second gate is ignored), where the cache is made.
    pub fn set_gate(&self, gate: WriteGate) {
        let _ = self.gate.set(gate);
    }

    /// Whether the folder may be changed now: there is no gate, or it says so.
    fn writable(&self) -> bool {
        self.gate.get().is_none_or(|g| g())
    }

    /// Whether a pass over many files may go on at file number `done`: the gate is looked at every
    /// [`TIDY_GATE_EVERY`] files, and the pass stops at the first look that says no.
    fn may_go_on(&self, done: usize) -> bool {
        done == 0 || !done.is_multiple_of(TIDY_GATE_EVERY) || self.writable()
    }

    fn path(&self, key: Hash128) -> PathBuf {
        self.named(key, EXT)
    }

    fn named(&self, key: Hash128, ext: &str) -> PathBuf {
        let hex = key.to_string();
        // (32 hex digits: the first two are there)
        self.dir.join(hex.get(..2).unwrap_or("00")).join(format!("{hex}.{ext}"))
    }

    /// The file's bytes: under its name, or under the name it had before ([`OLD_EXT`]), which
    /// it then no longer has.
    fn read(&self, key: Hash128) -> Option<(PathBuf, Vec<u8>)> {
        let p = self.path(key);
        // a shard that is a symlink (or junction) leads outside the cache: nothing is read
        // through it, under either name
        if !p.parent().is_some_and(is_real_dir) {
            return None;
        }
        // (one a clear left to delete is not there any more)
        match self.read_file(&p) {
            Some((bytes, false)) => return Some((p, bytes)),
            Some((_, true)) => return None,
            None => {}
        }
        let old = self.named(key, OLD_EXT);
        let Some((bytes, cleared)) = self.read_file(&old) else {
            // (taken over by the tidying between the two looks: it is under the new name now)
            return self.read_file(&p).filter(|f| !f.1).map(|(bytes, _)| (p, bytes));
        };
        if cleared {
            return None;
        }
        // (taken over; if that can't be done, or the gate keeps the folder closed, it is read where
        // it is, and tried again next time)
        match self.writable().then(|| std::fs::rename(&old, &p)) {
            Some(Ok(())) => Some((p, bytes)),
            _ => Some((old, bytes)),
        }
    }

    pub fn get(&self, key: Hash128) -> Option<Rgba8> {
        // Recency for pruning, without a write for every read: it is remembered here for this session, and only a
        // file that was not used for a long while has its date brought forward (for the sessions after). Noted before
        // the file is opened: a sweep looks at it just before it removes a file, so it keeps one read since, or
        // removes it before this read opens it (a miss, rendered again). Only a read in the moment between that look
        // and the removal loses the file, after it was given the picture.
        self.read.lock().unwrap_or_else(|e| e.into_inner()).insert(key.0);
        let Some((p, bytes)) = self.read(key) else {
            self.read.lock().unwrap_or_else(|e| e.into_inner()).remove(&key.0);
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        match decode_jpeg(&bytes) {
            Some(img) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                let now = std::time::SystemTime::now();
                let unused = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|at| now.duration_since(at).ok());
                if unused.is_some_and(|d| d > STALE) && self.writable() {
                    // (under the lock a clear begins under: not while a clear's files are deleted, when the file read
                    // may be one of before that a new date would keep, and a clear begun after it has its line after
                    // this date, whatever this computer's clock says against the folder's)
                    let _total = self.total.lock().unwrap_or_else(|e| e.into_inner());
                    if self.cleared_line().is_none()
                        && let Ok(f) = std::fs::File::options().write(true).open(&p)
                        && f.set_modified(now).is_ok()
                    {
                        self.note_dated(now);
                    }
                }
                Some(img)
            }
            None => {
                self.read.lock().unwrap_or_else(|e| e.into_inner()).remove(&key.0);
                if self.writable() {
                    log::warn!("preview cache: dropping unreadable {}", p.display());
                    let _ = std::fs::remove_file(&p);
                }
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// The size (width, height) of the picture kept under `key`, read from the start of its file
    /// only (no decode, no hit counted, nothing written): to tell whether a preview is there and
    /// big enough without loading it.
    pub fn dims(&self, key: Hash128) -> Option<(usize, usize)> {
        use std::io::Read;
        let p = self.path(key);
        if !p.parent().is_some_and(is_real_dir) {
            return None;
        }
        let before = self.seen();
        let mut f = std::fs::File::open(&p).or_else(|_| std::fs::File::open(self.named(key, OLD_EXT))).ok()?;
        self.test_point("open");
        // (the date of the file opened: a write may put another under the name meanwhile)
        let at = f.metadata().and_then(|m| m.modified()).ok();
        // the size is normally in the first few KiB: more is read only when that is not enough
        let mut head = Vec::new();
        for limit in [FIRST_HEADER_BYTES, HEADER_BYTES] {
            let more = limit.saturating_sub(head.len() as u64);
            (&mut f).take(more).read_to_end(&mut head).ok()?;
            if let Some(dims) = jpeg_dims(&head) {
                // (looked at once the header is read, as in `read_file`)
                return (!self.gone_since(before, at)).then_some(dims);
            }
            if (head.len() as u64) < limit {
                // the whole file was read
                break;
            }
        }
        None
    }

    /// Write `img` under `key`. Returns whether the file was written (a full or unwritable cache folder,
    /// or one the gate keeps closed, gives `false`; the cache is unchanged then).
    pub fn put(&self, key: Hash128, img: &Rgba8) -> bool {
        self.put_unless(key, img, &|| false)
    }

    /// [`Self::put`], unless `refused` says no, asked under the lock a removal ([`Self::remove`]) takes for each
    /// file (issue #4690: a render of a photo that left the library). Asked again once the data is written, before
    /// the file has its name: what is refused by then never gets it, and what is let through was written, so is
    /// dated, before something was marked. A removal decided after the mark waits for the lock, and takes it.
    pub(crate) fn put_unless(&self, key: Hash128, img: &Rgba8, refused: &dyn Fn() -> bool) -> bool {
        self.know_size();
        match self.write(key, img, refused) {
            None => false,
            Some(false) => true,
            Some(true) => {
                self.prune();
                // (a picture bigger than the room pruning leaves goes too: it was not kept)
                self.holds(key)
            }
        }
    }

    /// Count the cache's size when it isn't known yet, for [`Self::write`] (which doesn't list the folder). Kept only
    /// when nothing gave the cache a size meanwhile (a clear's 0). This lists the whole folder: it is done before a
    /// write, outside the lock a clear from the interface waits for ([`crate::PreviewCache`]'s generation). What could
    /// not be read is left out, rather than list the folder again at every write: a size to start from, until a whole
    /// count ([`Self::count`]).
    pub(crate) fn know_size(&self) {
        if self.known_size().is_some() {
            return;
        }
        let (live, _) = self.live_bytes();
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        if total.is_none() {
            *total = Some(live);
        }
    }

    /// Whether a file is kept under `key`.
    pub(crate) fn holds(&self, key: Hash128) -> bool {
        self.path(key).is_file()
    }

    /// [`Self::put`]'s write, without the folder scans: `None`, not written; `Some(over)`: written, and whether the
    /// cache is now over its budget, for [`Self::prune`]. The size is kept up to date only when it is known
    /// ([`Self::know_size`]); while it isn't, the next count gives it.
    pub(crate) fn write(&self, key: Hash128, img: &Rgba8, refused: &dyn Fn() -> bool) -> Option<bool> {
        if !self.writable() {
            return None;
        }
        let bytes = encode_jpeg(img)?;
        let p = self.path(key);
        let parent = p.parent()?;
        // a folder the cache makes for itself says that it is a cache; one that was there
        // already may hold somebody's files, and is not declared one
        let made = !self.dir.exists();
        if std::fs::create_dir_all(parent).is_err() || !is_real_dir(parent) {
            return None;
        }
        if made {
            let _ = std::fs::write(self.dir.join(TAG), TAG_TEXT);
            // (a new cache holds nothing that nobody uses: it is as good as swept)
            self.mark_swept();
        }
        // Serialize the file replacement and its size accounting. A repeated render of
        // the same key replaces its JPEG; it must not count as another cache entry.
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        if refused() {
            return None;
        }
        // (a file a clear left to delete was not counted)
        let old_len = std::fs::metadata(&p).ok().filter(|m| !self.gone(m.modified().ok())).map_or(0, |m| m.len());
        let tmp = p.with_extension(format!("tmp{:?}", std::thread::current().id()).replace(['(', ')'], ""));
        // Written while a clear's files are deleted: dated after its line, so that it is not taken for one of before (a
        // file clock may tick only every 2 s, so one written just after the mark can have its date). The line is
        // looked at under this lock, which a clear begins under: a write is all before the mark, or all after it.
        let after = self.cleared_line().map(|line| line + AFTER_LINE);
        // a new temp file: an entry already under the name (a link planted in the cache would be
        // written through) is removed, never opened
        let _ = std::fs::remove_file(&tmp);
        let written = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| {
            std::io::Write::write_all(&mut f, &bytes)?;
            after.map_or(Ok(()), |at| f.set_modified(at))
        });
        if written.is_err() || refused() || std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        if let Some(at) = after {
            self.note_dated(at);
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        let Some(used) = total.as_mut() else { return Some(false) };
        *used = used.saturating_sub(old_len).saturating_add(bytes.len() as u64);
        Some(*used > self.budget())
    }

    /// All cache files (only names of the cache's own shape, see [`is_cache_file`]):
    /// (path, size, modified), and how many folders and entries could not be read (their files are left out).
    fn scan(&self) -> (Vec<(PathBuf, u64, std::time::SystemTime)>, usize) {
        self.test_point("scan");
        let mut unread = 0;
        let files = self.scan_noting(&|| false, &mut unread).unwrap_or_default();
        (files, unread)
    }

    /// Bytes of the cache files that are there: listed in full, without those a clear left to delete. And how many
    /// folders and entries could not be read: when not 0, the cache holds at least that.
    fn live_bytes(&self) -> (u64, usize) {
        let (files, unread) = self.scan();
        (files.iter().filter(|f| !self.gone(Some(f.2))).map(|f| f.1).sum(), unread)
    }

    /// Count the cache's files and their bytes (without those a clear left to delete), and keep the bytes as the
    /// cache's size, unless part of the cache could not be read ([`Counted::unread`]): the size stays what it was then.
    /// `stop` is asked for each shard folder; `None`: given up.
    ///
    /// This lists the whole folder (a big cache is hundreds of thousands of files, longer on a network drive): it is
    /// for a background thread, never for the interface.
    pub fn count(&self, stop: &dyn Fn() -> bool) -> Option<Counted> {
        let before = self.known_size();
        let mut unread = 0;
        let listed = self.scan_noting(stop, &mut unread)?;
        let live = listed.iter().filter(|f| !self.gone(Some(f.2)));
        let counted =
            live.fold(Counted { unread, ..Counted::default() }, |c, f| Counted { files: c.files + 1, bytes: c.bytes.saturating_add(f.1), ..c });
        self.test_point("counted");
        // (kept as the size only when nothing changed it while the folder was listed: a clear or a write since then
        // made it newer than this count)
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        if unread == 0 && *total == before {
            *total = Some(counted.bytes);
        }
        Some(counted)
    }

    /// Clear the cache at once and leave deleting its files for later ([`Self::finish_clear`], issue #4689): a mark
    /// is written in the folder, and from then on every cache file dated up to it counts as gone (it is not read,
    /// counted or reported as there), while new files are written as usual. Deleting a big cache is hundreds of
    /// thousands of removals, which must not hold up the interface or the writes that come meanwhile, and a file
    /// written after the mark can't be caught by them. Returns whether there are files left to delete: `false` when
    /// there is no folder, or it can't be written now (the gate, a read-only drive), and nothing changed on disk.
    pub fn begin_clear(&self) -> bool {
        if !self.writable() || !is_real_dir(&self.dir) {
            return false;
        }
        let mark = self.dir.join(CLEARING);
        // (a link planted under the name is not written through)
        if std::fs::symlink_metadata(&mark).is_ok_and(|m| !m.is_file()) {
            return false;
        }
        // (under the lock a write is made under: one is all before the mark, or all after it and dated so)
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        // A new temp file renamed over the mark: a link planted under either name, a hard link too, is replaced, never
        // written through (as in `put` and `mark_swept`). A date this cache gave a file itself (an earlier clear's
        // writes, a read that brought a date forward by this computer's clock) may be after the mark's: the mark is
        // dated after it, so that file is one of before too.
        let tmp = self.dir.join(format!("{CLEARING}.tmp"));
        // The mark is replaced and its line taken under the lock an earlier clear's deleting looks at its own mark and
        // removes it under (`finish_clear`): that deleting either removes its mark before this one is put there, or
        // finds this clear's line and leaves the mark. (After `total`, as in every place that takes both.)
        let mut cleared = self.cleared_before.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::fs::remove_file(&tmp);
        let dated = *self.dated.lock().unwrap_or_else(|e| e.into_inner());
        let made = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|f| {
            let written = f.metadata()?.modified()?;
            if let Some(d) = dated.filter(|d| *d >= written) {
                f.set_modified(d + AFTER_LINE)?;
            }
            drop(f);
            std::fs::rename(&tmp, &mark)?;
            // (the date the folder kept, which a coarse file clock may have rounded)
            std::fs::symlink_metadata(&mark)?.modified()
        });
        let Ok(line) = made else {
            let _ = std::fs::remove_file(&tmp);
            return false;
        };
        *cleared = Some(line);
        self.clears.fetch_add(1, Ordering::SeqCst);
        drop(cleared);
        *total = Some(0);
        drop(total);
        self.read.lock().unwrap_or_else(|e| e.into_inner()).clear();
        true
    }

    /// Delete the files a clear left ([`Self::begin_clear`]): every cache file dated up to its mark and not written
    /// since, one shard folder at a time, then the mark. Files written since stay. `stop` is asked before each shard
    /// and every [`TIDY_GATE_EVERY`] files listed or removed: it may wait (for the photo on screen) and says whether to give up.
    /// `progress` is told (shards done, of). `None`: given up, or the gate closed. `Some` with [`Swept::unread`] or
    /// [`Swept::failed`]: a folder or entry could not be read, a file or the mark could not be removed. Either way the rest is
    /// deleted next time: the mark stays, and the files under it still count as gone. Nothing to do: `Some` with
    /// nothing removed.
    ///
    /// For a background thread, like [`Self::sweep`].
    pub fn finish_clear(&self, stop: &dyn Fn() -> bool, progress: &dyn Fn(usize, usize)) -> Option<Swept> {
        let Some(line) = self.cleared_line() else { return Some(Swept::default()) };
        // (every file dated up to the mark; whether it goes is decided again under the writes' lock, and the line may
        // be gone by then: a synchronous clear)
        let listed = |_: &str, _: Option<u128>, m: &std::fs::Metadata| m.modified().is_ok_and(|at| at <= line);
        // (none of them is counted in the size: nothing is taken off it)
        let mut swept = self.remove_where(&listed, &|_, _, m| self.gone(m.modified().ok()), false, stop, progress)?;
        if swept.unread > 0 || swept.failed > 0 {
            return Some(swept);
        }
        let mark = self.dir.join(CLEARING);
        let mut cleared = self.cleared_before.lock().unwrap_or_else(|e| e.into_inner());
        // (a clear begun meanwhile in this session: its own deleting goes on)
        if *cleared != Some(line) {
            return Some(swept);
        }
        // Done once the mark is gone. When it can't be looked at or removed, or it says another line (a clear begun
        // from another session of the folder), it is not done: the engine's deleting stops, and the next open goes on
        // by the mark, while the files still count as gone meanwhile.
        let done = match std::fs::symlink_metadata(&mark) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
            // (something else under the name is no mark: the next open sees no clear either)
            Ok(m) if !m.is_file() => true,
            Ok(m) if m.modified().ok() != Some(line) || !self.writable() => false,
            Ok(_) => {
                self.test_point("mark looked at");
                match std::fs::remove_file(&mark) {
                    Ok(()) => true,
                    Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                }
            }
        };
        if done {
            *cleared = None;
        } else {
            swept.failed += 1;
        }
        Some(swept)
    }

    /// [`Self::scan`], given up (`None`) when `stop` says so, which is asked for each shard.
    fn scan_until(&self, stop: &dyn Fn() -> bool) -> Option<Vec<(PathBuf, u64, std::time::SystemTime)>> {
        self.scan_noting(stop, &mut 0)
    }

    /// [`Self::scan_until`], adding the folders and entries that could not be read to `unread` (one that is gone by
    /// the time it is looked at is not one).
    fn scan_noting(&self, stop: &dyn Fn() -> bool, unread: &mut usize) -> Option<Vec<(PathBuf, u64, std::time::SystemTime)>> {
        let mut out = Vec::new();
        let mut note = |e: std::io::Error| *unread += usize::from(e.kind() != std::io::ErrorKind::NotFound);
        let rd = match self.list(&self.dir) {
            Ok(rd) => rd,
            Err(e) => {
                note(e);
                return Some(out);
            }
        };
        for sub in rd {
            if stop() {
                return None;
            }
            let sub = match sub {
                Ok(sub) => sub,
                Err(e) => {
                    note(e);
                    continue;
                }
            };
            let sub_name = sub.file_name();
            let Some(sub_name) = sub_name.to_str() else { continue };
            if !is_shard_name(sub_name) {
                continue;
            }
            // a shard that is a symlink (or junction) leads outside the cache: never walk it
            match std::fs::symlink_metadata(sub.path()) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => continue,
                Err(e) => {
                    note(e);
                    continue;
                }
            }
            let files = match self.list(&sub.path()) {
                Ok(files) => files,
                Err(e) => {
                    note(e);
                    continue;
                }
            };
            for f in files {
                let f = match f {
                    Ok(f) => f,
                    Err(e) => {
                        note(e);
                        continue;
                    }
                };
                let name = f.file_name();
                let Some(name) = name.to_str() else { continue };
                if !is_cache_file(sub_name, name) {
                    continue;
                }
                // `DirEntry::metadata` does not follow symlinks: a link is never a cache file
                match f.metadata() {
                    Ok(m) if m.is_file() => out.push((f.path(), m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH))),
                    Ok(_) => {}
                    Err(e) => note(e),
                }
            }
        }
        Some(out)
    }

    /// Whether the folder may hold thumbnails under the name they had before ([`OLD_EXT`]): it
    /// is there, and neither made by a cache that names them as now (which tags it, [`TAG`])
    /// nor looked through by one ([`TIDIED`]). Cheap: asked when a library opens.
    pub fn needs_tidying(&self) -> bool {
        self.dir.is_dir() && !self.dir.join(TAG).exists() && !self.dir.join(TIDIED).exists()
    }

    /// Take over the thumbnails cached under the name of before: each `<32 hex>.jpg` of the
    /// cache's own shape is renamed (or removed, when the thumbnail is there under the new name
    /// too). After a whole pass the folder is marked as looked through, so that this is done
    /// once, and tagged as a cache if it holds nothing but the cache. Returns how many were
    /// renamed. `stop` is asked for each shard listed and each file renamed; `progress` is told
    /// (done, of) as the old files are gone through.
    ///
    /// This walks the whole folder and renames file by file (a cache of 2 GB is some 100 000
    /// files): it is for a background thread, never for the interface.
    pub fn take_over_old(&self, stop: &dyn Fn() -> bool, progress: &dyn Fn(usize, usize)) -> usize {
        // (listed in full before anything is renamed: a folder that changes while it is listed
        // lists some of its files twice)
        if !self.writable() {
            return 0;
        }
        let Some(listed) = self.scan_until(stop) else { return 0 };
        let old: Vec<(PathBuf, u64)> = listed.into_iter().filter(|f| f.0.extension().is_some_and(|ext| ext == OLD_EXT)).map(|f| (f.0, f.1)).collect();
        let (mut taken, mut removed, mut blocked) = (0usize, 0u64, false);
        for (done, (path, len)) in old.iter().enumerate() {
            if stop() || !self.may_go_on(done) {
                self.forget(removed);
                return taken;
            }
            progress(done, old.len());
            let new = path.with_extension(EXT);
            match std::fs::symlink_metadata(&new) {
                // there under both names: one and the same thumbnail
                Ok(m) if m.is_file() => {
                    if std::fs::remove_file(path).is_ok() {
                        removed = removed.saturating_add(*len);
                    }
                }
                // something that is no file has the name: not the cache's to move aside
                Ok(_) => blocked = true,
                Err(_) => match std::fs::rename(path, &new) {
                    Ok(()) => taken += 1,
                    Err(_) => blocked = true,
                },
            }
        }
        progress(old.len(), old.len());
        self.forget(removed);
        // done, also when the folder holds other things; not when something could not be taken
        // over (a folder that can't be written: it is tried again at the next open)
        if !blocked && self.writable() {
            let _ = std::fs::write(self.dir.join(TIDIED), b"");
            if self.holds_only_the_cache() {
                let _ = std::fs::write(self.dir.join(TAG), TAG_TEXT);
            }
        }
        taken
    }

    /// Take `bytes` that are no longer on disk off the total, when it is known.
    fn forget(&self, bytes: u64) {
        if let Some(total) = self.total.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            *total = total.saturating_sub(bytes);
        }
    }

    /// Remove the file at `p` if it is still a file `still` picks, looked at again under the lock a write replaces
    /// its file under, and take its bytes off the total under that lock too. A write that came since `p` was looked
    /// at made it another file (newer, which `still` sees by its date) and stays; one that comes after waits, and
    /// counts its new file in full. Returns the bytes removed; `Ok(None)`: nothing to remove (no file there, or not
    /// one `still` picks); `Err`: it could not be looked at or removed, and may still be there.
    fn remove_if(&self, p: &Path, still: &dyn Fn(&std::fs::Metadata) -> bool) -> std::io::Result<Option<u64>> {
        let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        // a shard that is a symlink (or junction) leads outside the cache, also one made so since it was listed:
        // nothing is removed through it (as `is_real_dir`, but one that could not be looked at is an error)
        match p.parent().map(std::fs::symlink_metadata) {
            Some(Ok(m)) if m.is_dir() => {}
            Some(Err(e)) if !gone(&e) => return Err(e),
            _ => return Ok(None),
        }
        // (`symlink_metadata`: a link planted under the name is not the cache's file, and is left alone)
        let m = match std::fs::symlink_metadata(p) {
            Ok(m) if m.is_file() && still(&m) => m,
            Ok(_) => return Ok(None),
            Err(e) if gone(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        match std::fs::remove_file(p) {
            Ok(()) => {}
            Err(e) if gone(&e) => return Ok(None),
            Err(e) => return Err(e),
        }
        // (a file a clear left to delete is not in the size any more: nothing to take off for it)
        if !self.gone(m.modified().ok())
            && let Some(total) = total.as_mut()
        {
            *total = total.saturating_sub(m.len());
        }
        Ok(Some(m.len()))
    }

    /// Whether everything in the folder is the cache's: its own marks, and shard folders that
    /// hold only its own files under the name they have now. What an operating system leaves in
    /// a folder that was looked at ([`DROPPINGS`]) does not count against it. (A folder with
    /// anything else in it may be somebody's, issue #98.)
    fn holds_only_the_cache(&self) -> bool {
        let dropping = |name: &str| DROPPINGS.contains(&name) || name.starts_with("._");
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return false };
        entries.flatten().all(|e| {
            let name = e.file_name();
            let Some(name) = name.to_str() else { return false };
            if name == TAG || name == TIDIED || name == SWEPT || name == CLEARING || dropping(name) {
                return true;
            }
            // (a shard that is a symlink or junction leads somewhere else: not only the cache's)
            if !is_shard_name(name) || !is_real_dir(&e.path()) {
                return false;
            }
            let Ok(inside) = std::fs::read_dir(e.path()) else { return false };
            inside.flatten().all(|f| {
                // a link among the files is not a file the cache wrote
                let link = f.file_type().is_ok_and(|t| t.is_symlink());
                !link && f.file_name().to_str().is_some_and(|f| dropping(f) || (is_cache_file(name, f) && !f.ends_with(&format!(".{OLD_EXT}"))))
            })
        })
    }

    /// Remove least recently used files until the cache is at most 80 % of its budget: by the
    /// date of each file, the ones read in this session last.
    pub fn prune(&self) {
        self.prune_until(&|| false);
    }

    /// [`Self::prune`], given up when `stop` says so, which is asked before each removal: the cache was cleared or
    /// retired since the write that called for it (the pruning is done outside the lock that keeps those out, so as
    /// not to hold them up for the listing).
    pub(crate) fn prune_until(&self, stop: &dyn Fn() -> bool) {
        if !self.writable() {
            return;
        }
        let before = self.known_size();
        // (a clear's files are left to its deleting: they are not counted, and they don't make room)
        let (files, unread) = self.scan();
        let mut files: Vec<_> = files.into_iter().filter(|f| !self.gone(Some(f.2))).collect();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        // (part of the cache could not be read: what it holds still takes room, so the size known before stands)
        if unread > 0 {
            total = total.max(before.unwrap_or(0));
        }
        let target = self.budget() / 5 * 4;
        let read = self.read.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let in_use = |p: &Path| key_of(p).is_some_and(|k| read.contains(&k));
        files.sort_by_cached_key(|f| (in_use(&f.0), f.2));
        let mut gone = Vec::new();
        for (done, (p, len, _)) in files.into_iter().enumerate() {
            // (the gate may close midway: a share mounted over the library while a big cache is pruned)
            if total <= target || !self.may_go_on(done) || stop() {
                break;
            }
            if std::fs::remove_file(&p).is_ok() {
                total = total.saturating_sub(len);
                gone.extend(key_of(&p));
            }
        }
        // (what is gone is no longer "read this session": the set holds only what is there)
        if !gone.is_empty() {
            let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
            for key in gone {
                read.remove(&key);
            }
        }
        // (kept only when nothing changed the size while the folder was listed and pruned: a clear's 0, a write since,
        // is newer; what this removed is counted again by the next count)
        let mut kept = self.total.lock().unwrap_or_else(|e| e.into_inner());
        if *kept == before {
            *kept = Some(total);
        }
    }

    /// Remove the pictures kept under `keys` (under the name they have now or the one of before), for pictures that
    /// nothing will ask for again: a photo that left the library (issue #4690), when they are dated before `before`
    /// (when that was decided). A file written since is somebody's again (a photo that came back, or another one that
    /// shows the same) and stays. (A network drive dates files by its own clock: one that is off by a while makes a
    /// file written since go, which is rendered again, or one of before stay, which a sweep takes later.) Returns how
    /// many files went. Only the named files are touched: no listing, one removal for each name.
    pub fn remove(&self, keys: &[Hash128], before: std::time::SystemTime) -> usize {
        if !self.writable() {
            return 0;
        }
        let older = |m: &std::fs::Metadata| m.modified().is_ok_and(|at| at < before);
        let mut files = 0usize;
        let mut gone = Vec::new();
        for (done, key) in keys.iter().enumerate() {
            // (the gate may close midway: a share mounted over the library)
            if !self.may_go_on(done) {
                break;
            }
            // (each under the lock a write takes: one let through before is on disk now, and goes)
            let removed =
                [self.path(*key), self.named(*key, OLD_EXT)].iter().filter(|p| self.remove_if(p, &older).is_ok_and(|r| r.is_some())).count();
            if removed > 0 {
                files += removed;
                gone.push(key.0);
            }
        }
        let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
        for key in gone {
            read.remove(&key);
        }
        files
    }

    /// Note `note` in the folder whenever it is swept: what the next look compares ([`Self::sweep_due`]), such as
    /// the renderer's version, whose change leaves every file of before unused. Set once, where the cache is made (a
    /// second note is ignored).
    pub fn set_sweep_note(&self, note: String) {
        let _ = self.sweep_note.set(note);
    }

    /// Whether the folder is there and was not swept ([`Self::mark_swept`]) within `every`, or the note it was
    /// swept with is another one. Cheap: asked when a library opens.
    pub fn sweep_due(&self, every: std::time::Duration) -> bool {
        if !is_real_dir(&self.dir) {
            return false;
        }
        let p = self.dir.join(SWEPT);
        let Some(at) = std::fs::symlink_metadata(&p).ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()) else { return true };
        let note = self.sweep_note.get().map_or("", String::as_str);
        !std::fs::read_to_string(&p).is_ok_and(|text| text == note) || std::time::SystemTime::now().duration_since(at).is_ok_and(|ago| ago >= every)
    }

    /// Note that the whole cache was swept now ([`Self::sweep`]).
    pub fn mark_swept(&self) {
        if !self.writable() || !is_real_dir(&self.dir) {
            return;
        }
        // a new temp file renamed over the marker: a link planted under either name is replaced, never written
        // through (as in `put`)
        let tmp = self.dir.join(format!("{SWEPT}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        let note = self.sweep_note.get().map_or("", String::as_str);
        let written =
            std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| std::io::Write::write_all(&mut f, note.as_bytes()));
        if written.is_err() || std::fs::rename(&tmp, self.dir.join(SWEPT)).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    /// Remove the pictures that nothing uses (issue #4690): every file of the cache's own shape whose key `keep`
    /// does not want, that was not read in this session and whose date is before `unused_before` (a read brings the
    /// date of a file unused for [`STALE`] forward, so this is a file that was not read for a while), and the temp
    /// files a write left behind before then.
    ///
    /// One shard folder at a time (listed, then its files removed), so that what is held in memory stays small
    /// however big the cache. `stop` is asked before each shard and every [`TIDY_GATE_EVERY`] files listed or
    /// removed: it may wait (for the photo on screen) and says whether to give up. `progress` is told (shards done,
    /// of). `None`: given up or the gate is closed; what was removed until then stays removed. A folder or entry
    /// that could not be read is gone past and counted in [`Swept::unread`], and a file that could not be removed in
    /// [`Swept::failed`]: the sweep did not do all of the cache.
    ///
    /// For a background thread: a big cache is hundreds of thousands of files.
    pub fn sweep(
        &self,
        keep: &dyn Fn(u128) -> bool,
        unused_before: std::time::SystemTime,
        stop: &dyn Fn() -> bool,
        progress: &dyn Fn(usize, usize),
    ) -> Option<Swept> {
        // (the reads of this session as they are at each look, not as they were when the pass began: `get` notes a
        // read before it opens the file, so one read since the listing is kept)
        let read = |k: u128| self.read.lock().unwrap_or_else(|e| e.into_inner()).contains(&k);
        let gone = |name: &str, key: Option<u128>, m: &std::fs::Metadata| {
            if m.modified().is_ok_and(|at| at >= unused_before) {
                return false;
            }
            let temp = name.split_once('.').is_some_and(|(_, ext)| ext.starts_with("tmp"));
            let wanted = key.is_some_and(|k| keep(k) || read(k));
            temp || !wanted
        };
        // (a write since the listing only makes a file newer, which this keeps: the same test serves both looks)
        self.remove_where(&gone, &gone, true, stop, progress)
    }

    /// Remove the cache's own files (by name shape, [`is_cache_file`]) that `gone` picks, given the file's name, its
    /// key and its metadata, one shard folder at a time (listed, then its files removed): what [`Self::sweep`] and
    /// [`Self::finish_clear`] do. `listed` picks the files to look at again from the listing, without a lock: it must
    /// pick every file `gone` could pick then or later. `gone` decides, under the lock a write replaces its file
    /// under, just before the removal. `counted`: the removed bytes are taken off the cache's size. `stop` is asked
    /// before each shard and every [`TIDY_GATE_EVERY`] files listed or removed; `progress` is told (shards done, of). `None`: given up or
    /// the gate is closed; what was removed until then stays removed.
    fn remove_where(
        &self,
        listed: &dyn Fn(&str, Option<u128>, &std::fs::Metadata) -> bool,
        gone: &dyn Fn(&str, Option<u128>, &std::fs::Metadata) -> bool,
        counted: bool,
        stop: &dyn Fn() -> bool,
        progress: &dyn Fn(usize, usize),
    ) -> Option<Swept> {
        if !self.writable() {
            return None;
        }
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            // (no folder: nothing to remove)
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Swept::default()),
            Err(_) => return Some(Swept { unread: 1, ..Swept::default() }),
        };
        let mut swept = Swept::default();
        let mut shards: Vec<PathBuf> = Vec::new();
        for e in rd {
            let Ok(e) = e else {
                swept.unread += 1;
                continue;
            };
            if !e.file_name().to_str().is_some_and(is_shard_name) {
                continue;
            }
            // a shard that is a symlink (or junction) leads outside the cache: never walk it. One that can't be looked
            // at may hold files to remove: the pass is not complete.
            match std::fs::symlink_metadata(e.path()) {
                Ok(m) if m.is_dir() => shards.push(e.path()),
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => swept.unread += 1,
            }
        }
        shards.sort();
        // (asked every TIDY_GATE_EVERY files listed or removed)
        let mut looked = 0usize;
        let mut go_on = || {
            looked += 1;
            !looked.is_multiple_of(TIDY_GATE_EVERY) || (!stop() && self.writable())
        };
        for (i, shard) in shards.iter().enumerate() {
            if stop() || !self.writable() {
                return None;
            }
            progress(i, shards.len());
            let Some(shard_name) = shard.file_name().and_then(|n| n.to_str()) else { continue };
            let files = match std::fs::read_dir(shard) {
                Ok(files) => files,
                // (gone since the folder was listed: nothing in it to remove)
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => {
                    swept.unread += 1;
                    continue;
                }
            };
            let mut out: Vec<(PathBuf, String)> = Vec::new();
            for f in files {
                if !go_on() {
                    return None;
                }
                let Ok(f) = f else {
                    swept.unread += 1;
                    continue;
                };
                let name = f.file_name();
                let Some(name) = name.to_str() else { continue };
                if !is_cache_file(shard_name, name) {
                    continue;
                }
                // `DirEntry::metadata` does not follow symlinks: a link is never a cache file
                match f.metadata() {
                    Ok(m) if m.is_file() && listed(name, key_of(&f.path()), &m) => out.push((f.path(), name.to_owned())),
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => swept.unread += 1,
                }
            }
            for (p, name) in out {
                if !go_on() {
                    return None;
                }
                // Looked at again, and removed, under the lock a write replaces its file under: a write that came
                // since the folder was listed made it another file (new, or dated after a clear's line), which
                // stays. Only this file's look and removal are held, never `stop`.
                let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
                // (the shard too: one made a link since it was listed is not removed through. By name, so a swap in
                // the moment between this look and the removal still leads through it: the standard library opens no
                // folder without following a link, see `is_real_dir`)
                match std::fs::symlink_metadata(shard) {
                    Ok(m) if m.is_dir() => {}
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        swept.unread += 1;
                        continue;
                    }
                    _ => continue,
                }
                let m = match std::fs::symlink_metadata(&p) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => {
                        swept.unread += 1;
                        continue;
                    }
                };
                if !m.is_file() || !gone(&name, key_of(&p), &m) {
                    continue;
                }
                match std::fs::remove_file(&p) {
                    Ok(()) => {
                        swept.files += 1;
                        swept.bytes = swept.bytes.saturating_add(m.len());
                        // (taken off the size under the lock of the removal, so always off the size it was counted
                        // in: a clear and the writes after it, while this pass is at its next file, have made another.
                        // A file a clear left was not counted)
                        if counted
                            && !self.gone(m.modified().ok())
                            && let Some(t) = total.as_mut()
                        {
                            *t = t.saturating_sub(m.len());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => swept.failed += 1,
                }
                drop(total);
            }
        }
        progress(shards.len(), shards.len());
        Some(swept)
    }

    /// Bytes on disk (scans if not yet known, without holding up a clear or a write meanwhile: the size one of those
    /// gives the cache is newer, and is the one returned). When part of the cache can't be read, what the rest holds,
    /// which is not kept as the size.
    pub fn size(&self) -> u64 {
        if let Some(known) = self.known_size() {
            return known;
        }
        let (live, unread) = self.live_bytes();
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        if unread > 0 { total.unwrap_or(live) } else { *total.get_or_insert(live) }
    }

    /// Bytes on disk when already known, without reading the folder (`None` until [`Self::size`],
    /// a write or a prune has counted them).
    pub fn known_size(&self) -> Option<u64> {
        *self.total.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Delete every file of the cache before this returns. `None`: the gate is closed, or closed on the way; what was
    /// deleted until then stays deleted. `Some` with [`Swept::unread`] or [`Swept::failed`]: a folder or entry could
    /// not be read, a file (or an earlier clear's mark) could not be deleted. Unless it is [`Swept::complete`], files
    /// are left and can still be read, the size is counted again at the next look, and an earlier clear still deleting
    /// in the background stays in force: what it took is not there again.
    pub fn clear(&self) -> Option<Swept> {
        if !self.writable() {
            return None;
        }
        let mut swept = Swept::default();
        self.test_point("scan");
        let files = self.scan_noting(&|| false, &mut swept.unread).unwrap_or_default();
        let mut closed = false;
        for (done, (p, bytes, _)) in files.into_iter().enumerate() {
            if !self.may_go_on(done) {
                closed = true;
                break;
            }
            // (under the lock an earlier clear's deleting removes a file under: one it removes now is not a failure)
            let _total = self.total.lock().unwrap_or_else(|e| e.into_inner());
            match std::fs::remove_file(p) {
                Ok(()) => {
                    swept.files += 1;
                    swept.bytes = swept.bytes.saturating_add(bytes);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => swept.failed += 1,
            }
        }
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        let mut cleared = self.cleared_before.lock().unwrap_or_else(|e| e.into_inner());
        // (a clear still deleting in the background has nothing left to delete, unless something is left here: its mark
        // then stays, or the files it took would count as there again)
        if cleared.is_some() && !closed && swept.complete() {
            let mark = self.dir.join(CLEARING);
            let gone = match std::fs::symlink_metadata(&mark) {
                Ok(m) if m.is_file() => std::fs::remove_file(&mark),
                // (something else under the name is no mark)
                Ok(_) => Ok(()),
                Err(e) => Err(e),
            };
            match gone {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => swept.failed += 1,
                _ => *cleared = None,
            }
        }
        let done = !closed && swept.complete();
        // (the files left are counted again by the next look)
        *total = done.then_some(0);
        // (a read that opened a file before is not given it)
        self.clears.fetch_add(1, Ordering::SeqCst);
        (!closed).then_some(swept)
    }
}

/// Tests: what [`DiskCache::hook`] runs.
#[cfg(test)]
pub(crate) type TestHook = Box<dyn FnOnce(&DiskCache) + Send>;

/// What a read notes before it opens a file ([`DiskCache::seen`]).
#[derive(Clone, Copy)]
struct Seen {
    line: Option<std::time::SystemTime>,
    clears: u64,
}

/// How many files the cache holds, and their bytes ([`DiskCache::count`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counted {
    pub files: u64,
    pub bytes: u64,
    /// Folders and entries that could not be read: when not 0, the cache holds more than was counted, or may.
    pub unread: usize,
}

/// What a [`DiskCache::sweep`] or a clear removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub files: usize,
    pub bytes: u64,
    /// Folders and entries that could not be read (a network drive that dropped out a moment): when not 0, the
    /// pass did not see the whole cache, and the files it did not see are still there.
    pub unread: usize,
    /// Files that could not be removed (a file that was gone already is not one), and for a clear its mark: the pass
    /// is not complete. What was removed stays removed.
    pub failed: usize,
}

impl Swept {
    /// Whether the pass did all of the cache: nothing it could not read or remove.
    pub fn complete(&self) -> bool {
        self.unread == 0 && self.failed == 0
    }
}

/// Whether `p` is a directory itself, not a symlink or Windows reparse point to one.
fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// The key a cache file is of, by its name.
fn key_of(path: &Path) -> Option<u128> {
    path.file_stem().and_then(|s| s.to_str()).and_then(|hex| u128::from_str_radix(hex, 16).ok())
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A shard directory name: two lowercase hex digits.
fn is_shard_name(s: &str) -> bool {
    s.len() == 2 && is_lower_hex(s)
}

/// Whether `name` inside shard directory `shard` is a file this cache wrote: `<32 hex>.lcthumb`
/// (whose first two digits are the shard), the `<32 hex>.jpg` it wrote before, or a
/// `<32 hex>.tmp<alphanumeric>` temp file of [`DiskCache::put`]. Anything else in the cache
/// directory belongs to someone else.
pub fn is_cache_file(shard: &str, name: &str) -> bool {
    if !is_shard_name(shard) {
        return false;
    }
    let Some((stem, ext)) = name.split_once('.') else { return false };
    if stem.len() != 32 || !is_lower_hex(stem) || !stem.starts_with(shard) {
        return false;
    }
    ext == EXT || ext == OLD_EXT || ext.strip_prefix("tmp").is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Encode a thumbnail as the cache stores it (JPEG, RGB, 4:2:0).
pub fn encode_jpeg(img: &Rgba8) -> Option<Vec<u8>> {
    if img.width == 0 || img.height == 0 || img.width > u16::MAX as usize || img.height > u16::MAX as usize {
        return None;
    }
    let mut rgb = Vec::with_capacity(img.width * img.height * 3);
    for p in &img.data {
        rgb.extend_from_slice(&p[..3]);
    }
    let ic_img = craft_image_codecs::Image::from_u8(img.width as u32, img.height as u32, craft_image_codecs::ChannelLayout::Rgb, rgb).ok()?;
    let opts = craft_image_codecs::EncodeOptions { jpeg_quality: QUALITY, jpeg_chroma_subsampling: true, ..Default::default() };
    craft_image_codecs::encode(&ic_img, craft_image_codecs::Format::Jpeg, &opts).ok()
}

/// How much of a cached file [`DiskCache::dims`] reads: the JPEG headers this cache writes come
/// first and are a few hundred bytes.
const HEADER_BYTES: u64 = 64 << 10;
/// What [`DiskCache::dims`] reads first, which holds the size of the JPEGs this cache writes.
const FIRST_HEADER_BYTES: u64 = 4 << 10;

/// A JPEG's (width, height) from its headers (`None`: not a JPEG, or cut short before its frame header).
pub fn jpeg_dims(bytes: &[u8]) -> Option<(usize, usize)> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    while i + 4 <= bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = bytes[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if m == 0xD8 || (0xD0..=0xD7).contains(&m) || m == 0x01 {
            i += 2;
            continue;
        }
        if m == 0xD9 || m == 0xDA {
            break;
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if len < 2 || i + 2 + len > bytes.len() {
            break;
        }
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) && len >= 7 {
            let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as usize;
            let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as usize;
            return (w > 0 && h > 0).then_some((w, h));
        }
        i += 2 + len;
    }
    None
}

/// Decode a cached thumbnail (see [`encode_jpeg`]).
pub fn decode_jpeg(bytes: &[u8]) -> Option<Rgba8> {
    let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Jpeg, bytes, &craft_image_codecs::DecodeOptions::default()).ok()?;
    let (w, h) = (img.width() as usize, img.height() as usize);
    let px = img.as_u8()?;
    let data = match img.layout() {
        craft_image_codecs::ChannelLayout::Gray => px.iter().take(w * h).map(|&y| [y, y, y, 255]).collect(),
        craft_image_codecs::ChannelLayout::Rgb => px.as_chunks::<3>().0.iter().take(w * h).map(|c| [c[0], c[1], c[2], 255]).collect(),
        craft_image_codecs::ChannelLayout::Rgba => px.as_chunks::<4>().0.iter().take(w * h).copied().collect(),
        _ => return None,
    };
    Some(Rgba8 { width: w, height: h, data })
}
