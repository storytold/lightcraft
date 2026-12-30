//! Rendered thumbnails on disk: `<dir>/<2 hex>/<32 hex>.lcthumb`, bounded in bytes.
//!
//! The cache is disposable: files are written via temp + rename (readers never see partial
//! files) but not fsynced; unreadable files are deleted and re-rendered. When the total size
//! exceeds the budget, the least recently used files (by modification time) are removed down to
//! 80 % of the budget.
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    pruned: AtomicBool,
    /// The thumbnails read in this session: a full cache lets them go last ([`Self::prune`]).
    read: Mutex<std::collections::HashSet<u128>>,
    /// Asked before anything in the folder is written, renamed or removed (issue #3240).
    gate: OnceLock<WriteGate>,
}

/// Most bytes of one cache entry read into memory (a thumbnail is a few hundred KB; a 1:1 preview of a 512 MP panorama is
/// a few hundred MB). It covers the largest JPEG `MAX_THUMB_PIXELS` allows at the cache's quality, and `put` refuses an
/// entry past it, so what is written is always read back.
const MAX_ENTRY_BYTES: u64 = 2 << 30;

fn open_entry(path: &Path) -> std::io::Result<std::fs::File> {
    // A FIFO can wait for a writer before we get a handle to check.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    options.open(path)
}

struct Entry {
    file: std::fs::File,
    bytes: Vec<u8>,
}

/// The entry at `path`: the OPENED file must be a regular file within [`MAX_ENTRY_BYTES`] (a link planted in the cache
/// to an endless source or a FIFO is not read to EOF).
fn read_regular(path: &Path) -> std::io::Result<Entry> {
    use std::io::Read;
    let f = open_entry(path)?;
    if !f.metadata()?.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut b = Vec::new();
    (&f).take(MAX_ENTRY_BYTES + 1).read_to_end(&mut b)?;
    if b.len() as u64 > MAX_ENTRY_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "cache entry too large"));
    }
    Ok(Entry { file: f, bytes: b })
}

impl DiskCache {
    pub fn new(dir: &Path, budget: u64) -> DiskCache {
        DiskCache {
            dir: dir.to_path_buf(),
            budget: AtomicU64::new(budget),
            total: Mutex::new(None),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            pruned: AtomicBool::new(false),
            read: Mutex::new(Default::default()),
            gate: OnceLock::new(),
        }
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
    fn read(&self, key: Hash128) -> Option<(PathBuf, Entry)> {
        let p = self.path(key);
        // a shard that is a symlink (or junction) leads outside the cache: nothing is read
        // through it, under either name
        if !p.parent().is_some_and(is_real_dir) {
            return None;
        }
        if let Ok(entry) = read_regular(&p) {
            return Some((p, entry));
        }
        let old = self.named(key, OLD_EXT);
        let Ok(entry) = read_regular(&old) else {
            // (taken over by the tidying between the two looks: it is under the new name now)
            return read_regular(&p).ok().map(|entry| (p, entry));
        };
        // (taken over; if that can't be done, or the gate keeps the folder closed, it is read where
        // it is, and tried again next time)
        match self.writable().then(|| rename_in_shard(&old, &p)) {
            Some(Ok(())) => Some((p, entry)),
            _ => Some((old, entry)),
        }
    }

    pub fn get(&self, key: Hash128) -> Option<Rgba8> {
        let Some((p, Entry { file, bytes })) = self.read(key) else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        match decode_jpeg(&bytes) {
            Some(img) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                // Recency for pruning, without a write for every read: it is remembered here for
                // this session, and only a file that was not used for a long while has its date
                // brought forward (for the sessions after).
                self.read.lock().unwrap_or_else(|e| e.into_inner()).insert(key.0);
                let now = std::time::SystemTime::now();
                let unused = file.metadata().and_then(|m| m.modified()).ok().and_then(|at| now.duration_since(at).ok());
                if unused.is_some_and(|d| d > STALE) && self.writable() {
                    // On Unix use the handle we read. A new write open can wait for
                    // a FIFO reader or touch a different file after a name swap.
                    #[cfg(unix)]
                    let _ = file.set_modified(now);
                    // Windows needs write access to set file times.
                    #[cfg(not(unix))]
                    if let Ok(f) = std::fs::File::options().write(true).open(&p) {
                        let _ = f.set_modified(now);
                    }
                }
                Some(img)
            }
            None => {
                if self.writable() {
                    log::warn!("preview cache: dropping unreadable {}", p.display());
                    let _ = remove_in_shard(&p);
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
        let mut f = open_entry(&p).or_else(|_| open_entry(&self.named(key, OLD_EXT))).ok()?;
        // an entry `get` would refuse (not a regular file, or past the byte cap) is not reported as kept
        let meta = f.metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_ENTRY_BYTES {
            return None;
        }
        // the size is normally in the first few KiB: more is read only when that is not enough
        let mut head = Vec::new();
        for limit in [FIRST_HEADER_BYTES, HEADER_BYTES] {
            let more = limit.saturating_sub(head.len() as u64);
            (&mut f).take(more).read_to_end(&mut head).ok()?;
            if let Some(dims) = jpeg_dims(&head) {
                // a picture past the decode bound is not one `get` would return: not reported as kept
                return Some(dims).filter(|&(w, h)| w.checked_mul(h).is_some_and(|n| n <= MAX_THUMB_PIXELS));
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
        if !self.writable() {
            return false;
        }
        let Some(bytes) = encode_jpeg(img) else { return false };
        if bytes.len() as u64 > MAX_ENTRY_BYTES {
            return false;
        }
        let p = self.path(key);
        let Some(parent) = p.parent() else { return false };
        // a folder the cache makes for itself says that it is a cache; one that was there
        // already may hold somebody's files, and is not declared one
        let made = !self.dir.exists();
        if std::fs::create_dir_all(parent).is_err() || !is_real_dir(parent) {
            return false;
        }
        if made {
            let _ = std::fs::write(self.dir.join(TAG), TAG_TEXT);
        }
        // Serialize the file replacement and its size accounting. A repeated render of
        // the same key replaces its JPEG; it must not count as another cache entry.
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        let used = total.get_or_insert_with(|| self.scan().iter().map(|f| f.1).sum());
        let old_len = std::fs::metadata(&p).map_or(0, |m| m.len());
        let tmp = p.with_extension(format!("tmp{:?}", std::thread::current().id()).replace(['(', ')'], ""));
        // a new temp file: an entry already under the name (a link planted in the cache would be
        // written through) is removed, never opened
        let _ = std::fs::remove_file(&tmp);
        let written = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| std::io::Write::write_all(&mut f, &bytes));
        if written.is_err() || std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        *used = used.saturating_sub(old_len).saturating_add(bytes.len() as u64);
        let over = *used > self.budget();
        drop(total);
        if over {
            self.prune();
            // (a picture bigger than the room pruning leaves goes too: it was not kept)
            return p.is_file();
        }
        true
    }

    /// All cache files (only names of the cache's own shape, see [`is_cache_file`]):
    /// (path, size, modified).
    fn scan(&self) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
        self.scan_until(&|| false).unwrap_or_default()
    }

    /// [`Self::scan`], given up (`None`) when `stop` says so, which is asked for each shard.
    fn scan_until(&self, stop: &dyn Fn() -> bool) -> Option<Vec<(PathBuf, u64, std::time::SystemTime)>> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return Some(out) };
        for sub in rd.flatten() {
            if stop() {
                return None;
            }
            let sub_name = sub.file_name();
            let Some(sub_name) = sub_name.to_str() else { continue };
            if !is_shard_name(sub_name) {
                continue;
            }
            // a shard that is a symlink (or junction) leads outside the cache: never walk it
            if !is_real_dir(&sub.path()) {
                continue;
            }
            let Ok(files) = std::fs::read_dir(sub.path()) else { continue };
            for f in files.flatten() {
                let name = f.file_name();
                let Some(name) = name.to_str() else { continue };
                if !is_cache_file(sub_name, name) {
                    continue;
                }
                // `DirEntry::metadata` does not follow symlinks: a link is never a cache file
                if let Ok(m) = f.metadata()
                    && m.is_file()
                {
                    out.push((f.path(), m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH)));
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
                    if remove_in_shard(path).is_ok() {
                        removed = removed.saturating_add(*len);
                    }
                }
                // something that is no file has the name: not the cache's to move aside
                Ok(_) => blocked = true,
                Err(_) => match rename_in_shard(path, &new) {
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
            if name == TAG || name == TIDIED || dropping(name) {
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

    /// Whether a prune removed entries since the cache owner last checked.
    pub fn take_pruned(&self) -> bool {
        self.pruned.swap(false, Ordering::AcqRel)
    }

    /// Remove least recently used files until the cache is at most 80 % of its budget: by the
    /// date of each file, the ones read in this session last.
    pub fn prune(&self) {
        if !self.writable() {
            return;
        }
        let mut files = self.scan();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        let target = self.budget() / 5 * 4;
        let read = self.read.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let in_use = |p: &Path| key_of(p).is_some_and(|k| read.contains(&k));
        files.sort_by_cached_key(|f| (in_use(&f.0), f.2));
        let mut gone = Vec::new();
        for (done, (p, len, _)) in files.into_iter().enumerate() {
            // (the gate may close midway: a share mounted over the library while a big cache is pruned)
            if total <= target || !self.may_go_on(done) {
                break;
            }
            if remove_in_shard(&p).is_ok() {
                total = total.saturating_sub(len);
                gone.extend(key_of(&p));
            }
        }
        // (what is gone is no longer "read this session": the set holds only what is there)
        if !gone.is_empty() {
            self.pruned.store(true, Ordering::Release);
            let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
            for key in gone {
                read.remove(&key);
            }
        }
        *self.total.lock().unwrap_or_else(|e| e.into_inner()) = Some(total);
    }

    /// Bytes on disk (scans if not yet known).
    pub fn size(&self) -> u64 {
        let mut t = self.total.lock().unwrap_or_else(|e| e.into_inner());
        *t.get_or_insert_with(|| self.scan().iter().map(|f| f.1).sum())
    }

    /// Bytes on disk when already known, without reading the folder (`None` until [`Self::size`],
    /// a write or a prune has counted them).
    pub fn known_size(&self) -> Option<u64> {
        *self.total.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn clear(&self) {
        if !self.writable() {
            return;
        }
        for (done, (p, _, _)) in self.scan().into_iter().enumerate() {
            if !self.may_go_on(done) {
                // (the files left are counted again by the next look)
                *self.total.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return;
            }
            let _ = remove_in_shard(&p);
        }
        *self.total.lock().unwrap_or_else(|e| e.into_inner()) = Some(0);
    }
}

/// Remove `p` through a handle on its shard folder opened without following a link at the shard's name: a shard replaced
/// by a link after the cache was listed (or checked) can't send the removal to another folder.
fn remove_in_shard(p: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let (dir, name) = open_shard(p)?;
        Ok(rustix::fs::unlinkat(&dir, name, rustix::fs::AtFlags::empty())?)
    }
    #[cfg(not(unix))]
    {
        if !p.parent().is_some_and(is_real_dir) {
            return Err(std::io::Error::other("the shard is a link"));
        }
        std::fs::remove_file(p)
    }
}

/// Rename `a` to `b` (one shard folder), as [`remove_in_shard`] removes.
fn rename_in_shard(a: &Path, b: &Path) -> std::io::Result<()> {
    if a.parent() != b.parent() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "both names must be in one folder"));
    }
    #[cfg(unix)]
    {
        let (dir, name) = open_shard(a)?;
        let to = b.file_name().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "no file name"))?;
        Ok(rustix::fs::renameat(&dir, name, &dir, to)?)
    }
    #[cfg(not(unix))]
    {
        if !a.parent().is_some_and(is_real_dir) {
            return Err(std::io::Error::other("the shard is a link"));
        }
        std::fs::rename(a, b)
    }
}

#[cfg(unix)]
fn open_shard(p: &Path) -> std::io::Result<(rustix::fd::OwnedFd, &std::ffi::OsStr)> {
    use rustix::fs::{Mode, OFlags};
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a file in a folder");
    let (folder, name) = (p.parent().ok_or_else(invalid)?, p.file_name().ok_or_else(invalid)?);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let access = OFlags::PATH;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let access = OFlags::RDONLY;
    let dir = rustix::fs::open(folder, access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
    Ok((dir, name))
}

/// Return true if the entry itself is a directory.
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
    if img.width == 0
        || img.height == 0
        || img.width > u16::MAX as usize
        || img.height > u16::MAX as usize
        || img.width.checked_mul(img.height)? > MAX_THUMB_PIXELS
    {
        return None;
    }
    let mut rgb = Vec::with_capacity(img.width.checked_mul(img.height)?.checked_mul(3)?);
    for p in &img.data {
        rgb.extend_from_slice(&p[..3]);
    }
    let ic_img = craft_image_codecs::Image::from_u8(img.width as u32, img.height as u32, craft_image_codecs::ChannelLayout::Rgb, rgb).ok()?;
    let opts = craft_image_codecs::EncodeOptions { jpeg_quality: QUALITY, jpeg_chroma_subsampling: true, ..Default::default() };
    craft_image_codecs::encode(&ic_img, craft_image_codecs::Format::Jpeg, &opts).ok()
}

/// Most pixels of a cached picture, read or written: the pipeline's output limit (1 << 30 pixels, at most 65535 px per
/// side), so a 1:1 preview of any photo the app can make, a 512 MP panorama included, is cached. The same bound applies to
/// what is written, to what `dims` reports and to what `get` decodes, so a stored preview is always one that reads back.
const MAX_THUMB_PIXELS: usize = 1 << 30;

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
    // (the decoder reads the size from the header and refuses a picture past the pixel bound before allocating any pixel)
    let limits = craft_image_codecs::Limits { max_pixels: MAX_THUMB_PIXELS as u64, ..Default::default() };
    let opts = craft_image_codecs::DecodeOptions { limits, ..Default::default() };
    let img = craft_image_codecs::decode_as_with(craft_image_codecs::Format::Jpeg, bytes, &opts).ok()?;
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

#[cfg(all(test, unix))]
mod shard_tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn rename_and_remove_without_directory_read_access() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("lc-shard-access-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (src, dst) = (dir.join("old"), dir.join("new"));
        std::fs::write(&src, b"preview").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).unwrap();
        let result = rename_in_shard(&src, &dst).and_then(|_| remove_in_shard(&dst));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        result.unwrap();
    }

    #[test]
    fn a_shard_replaced_by_a_link_is_not_removed_or_renamed_through() {
        let root = std::env::temp_dir().join(format!("lc-shard-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (shard, outside) = (root.join("ab"), root.join("outside"));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("x.jpg"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, &shard).unwrap();
        assert!(remove_in_shard(&shard.join("x.jpg")).is_err());
        assert!(rename_in_shard(&shard.join("x.jpg"), &shard.join("y.jpg")).is_err());
        assert_eq!(std::fs::read(outside.join("x.jpg")).unwrap(), b"keep");
        std::fs::remove_file(&shard).unwrap();
        std::fs::create_dir(&shard).unwrap();
        std::fs::write(shard.join("x.jpg"), b"x").unwrap();
        rename_in_shard(&shard.join("x.jpg"), &shard.join("y.jpg")).unwrap();
        remove_in_shard(&shard.join("y.jpg")).unwrap();
        assert!(!shard.join("y.jpg").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
