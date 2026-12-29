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
/// What it was named before (JPEG data then as now). Only ever in a library's own `thumbs`
/// folder ([`Place::Library`]): a folder the person chose may hold their own files of that name.
const OLD_EXT: &str = "jpg";

/// Whose folder a cache folder is, which says which names in it are the cache's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The library's own `thumbs` folder, which LightCraft made: it may still hold thumbnails
    /// under the name of before ([`OLD_EXT`]).
    Library,
    /// A folder the person chose (issue #903): only files named as now ([`EXT`]) and the cache's
    /// own temp files are the cache's.
    Chosen,
}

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
    /// For a folder the person chose ([`DiskCache::chosen`]): the mark that proves it is this
    /// library's ([`Owner`]). `None` for the library's own folder, which is made when missing and
    /// whose old names are read.
    owner: Option<Owner>,
    /// Bytes the cache may hold (changed in place by [`DiskCache::set_budget`]).
    budget: AtomicU64,
    /// Bytes on disk (`None` until first scanned). Also serializes a write's file replacement and
    /// its accounting, so it may be held across file system work: a look that must never wait
    /// reads [`Self::shown`] instead.
    total: Mutex<Option<u64>>,
    /// `total` as last stored ([`UNKNOWN`] when not known), read without the lock by
    /// [`DiskCache::known_size`]: a frame never waits on a write or a count stuck on a share.
    shown: AtomicU64,
    /// Bumped whenever `total` is stored or files are taken away, so a count made without the
    /// lock ([`DiskCache::size`]) is kept only when nothing changed while it was made.
    changes: AtomicU64,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub writes: AtomicU64,
    pruned: AtomicBool,
    /// The thumbnails read in this session: a full cache lets them go last ([`Self::prune`]).
    read: Mutex<std::collections::HashSet<u128>>,
    /// Asked before anything in the library's own folder is written, renamed or removed (issue #3240).
    gate: OnceLock<WriteGate>,
    /// What the last [`DiskCache::look`] at a chosen folder found, and which folder it proved ours.
    /// Its lock is held only to read or store it, never across file system work: the window reads
    /// it every frame ([`DiskCache::take_notice`]).
    seen: Mutex<Seen>,
    /// Numbers the looks, so that a slow look's answer never replaces a later one's.
    looks: AtomicU64,
    /// Tests: called where a slow share holds the cache ([`DiskCache::set_hold`]).
    #[cfg(any(test, feature = "test-support"))]
    hold: OnceLock<Hold>,
}

/// The file that proves a chosen folder is a library's thumbnail cache folder (issue #903): it
/// holds the library's word ([`new_word`], kept in the library's preferences beside the folder's
/// path). Written only for a change of folder the person made ([`Claim`]); never removed.
pub const OWNER: &str = ".lightcraft-thumbs-owner";
const OWNER_NOTE: &str = "# The word above names the LightCraft library whose thumbnail cache this folder is. Without it, or with another word, LightCraft neither reads nor changes anything here.\n";
/// Most bytes of an owner file that are read: a word and the note.
const OWNER_BYTES: u64 = 4 << 10;

/// The proof that a [`DiskCache::chosen`] folder is this library's.
struct Owner {
    /// The library's word ([`OWNER`]): the folder is ours only while its owner file holds it.
    word: String,
    /// A claim of the folder not made yet ([`Claim`]), shared by every cache of this folder made
    /// for one change.
    claim: Claimed,
}

/// The person chose a folder that holds no owner file (issue #903): the first look after the change
/// is made writes the library's word into it, but only while it is still the very folder the
/// change checked (the same identity, [`folder_id`], and the same creation time where the file
/// system keeps one). The claim is gone after that look, whatever it found: a folder away then,
/// or another one at the path (a drive swapped meanwhile), is never marked, and stays unused
/// until the person chooses it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    id: FolderId,
    created: Option<std::time::SystemTime>,
    /// The folder was made for the cache: it is declared one as well ([`TAG`]).
    tag: bool,
}

/// A [`Claim`] not made yet, shared by the caches of one folder (a Discard swaps in a fresh cache).
/// Its lock is held while the claim is made, by a look only: never on a frame.
pub type Claimed = Arc<Mutex<Option<Claim>>>;

impl Claim {
    /// A claim of the folder `dir` as it is now (`tag`: it was made for the cache). An error when
    /// what identifies it can't be read: the folder can't be told from another at its path.
    pub fn of(dir: &Path, tag: bool) -> std::io::Result<Claim> {
        let (id, created) = identity(dir).ok_or_else(|| std::io::Error::other("what identifies it can't be read"))?;
        Ok(Claim { id, created, tag })
    }
}

/// What tells folder `dir` from another one put at its path: its identity ([`folder_id`]) and
/// creation time (`None` where the file system keeps none). `None` when it is not there or can't
/// be read.
fn identity(dir: &Path) -> Option<Identity> {
    let id = folder_id(dir)??;
    Some((id, std::fs::metadata(dir).and_then(|m| m.created()).ok()))
}

/// What [`DiskCache::look`] found of the cache's folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Look {
    /// It is there and proven ours (always, for the library's own folder): it may be used.
    Usable,
    /// A chosen folder that is not there now (its drive unplugged, a share not mounted).
    Away,
    /// A chosen folder that is there but not proven this library's ([`OWNER`]): why. Nothing in it
    /// is read, written or removed.
    Refused(String),
}

/// What tells a folder from another one put at its path ([`identity`]).
type Identity = (FolderId, Option<std::time::SystemTime>);

/// What the last [`DiskCache::look`] at a chosen folder found.
#[derive(Default)]
struct Seen {
    /// The folder the last look proved this library's, by its [`identity`]: a chosen folder's files
    /// are read only while the folder at its path is still this one, checked beside each read
    /// ([`DiskCache::still_proven`]). `None` until a look proved one, and after a look that found
    /// it away, not ours, or another folder by the end of the look: nothing in it is read then.
    proven: Option<Identity>,
    /// The number of the look that stored this ([`DiskCache::looks`]).
    look: u64,
    /// What the last look found when it was not [`Look::Usable`]: said once, not at every look.
    said: Option<Look>,
    /// What a look found that was not said yet ([`DiskCache::take_notice`]).
    news: Option<Look>,
}

/// What [`DiskCache::set_hold`] calls.
#[cfg(any(test, feature = "test-support"))]
pub type Hold = Arc<dyn Fn(&'static str) + Send + Sync>;

/// Tests: holds for every cache of a folder, also one made later (as a library makes when it
/// opens), by folder ([`hold_caches_of`]).
#[cfg(any(test, feature = "test-support"))]
static FOLDER_HOLDS: Mutex<Vec<(PathBuf, Hold)>> = Mutex::new(Vec::new());

/// Tests: [`DiskCache::set_hold`] for every cache of folder `dir`, made now or later. Only in tests
/// and with the `test-support` feature.
#[cfg(any(test, feature = "test-support"))]
pub fn hold_caches_of(dir: &Path, hold: Hold) {
    FOLDER_HOLDS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((dir.to_path_buf(), hold));
}

/// Most bytes of one cache entry read into memory (a thumbnail is a few hundred KB; a 1:1 preview of a 512 MP panorama is
/// a few hundred MB). It covers the largest JPEG `MAX_THUMB_PIXELS` allows at the cache's quality, and `put` refuses an
/// entry past it, so what is written is always read back.
const MAX_ENTRY_BYTES: u64 = 2 << 30;

/// [`DiskCache::shown`] when the bytes on disk are not known.
const UNKNOWN: u64 = u64::MAX;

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

/// What [`DiskCache::listed`] found: the cache files, and how many folders or entries could not be
/// listed (what they hold is not in `files`).
struct Listing {
    files: Vec<(PathBuf, u64, std::time::SystemTime)>,
    unlisted: usize,
}

/// What [`DiskCache::clear`] did. It cleared the cache only when [`Self::complete`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    /// Cache files removed.
    pub removed: usize,
    /// Cache files that could not be removed.
    pub failed: usize,
    /// Folders or entries that could not be listed: what they hold was not removed, and is not
    /// counted in `failed`.
    pub unlisted: usize,
    /// Why it removed nothing more (the folder is not there, the gate closed), or `None`.
    pub stopped: Option<String>,
}

impl Cleared {
    /// Whether every cache file is gone: everything was listed and removed, and it was not stopped.
    pub fn complete(&self) -> bool {
        self.failed == 0 && self.unlisted == 0 && self.stopped.is_none()
    }
}

impl DiskCache {
    pub fn new(dir: &Path, budget: u64) -> DiskCache {
        DiskCache {
            dir: dir.to_path_buf(),
            owner: None,
            budget: AtomicU64::new(budget),
            total: Mutex::new(None),
            shown: AtomicU64::new(UNKNOWN),
            changes: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            pruned: AtomicBool::new(false),
            read: Mutex::new(Default::default()),
            gate: OnceLock::new(),
            seen: Mutex::new(Seen::default()),
            looks: AtomicU64::new(0),
            #[cfg(any(test, feature = "test-support"))]
            hold: OnceLock::new(),
        }
    }

    /// A cache in a folder the user chose (on another drive, perhaps) for the library whose word is
    /// `word` (issue #903). It is used only while it is proven this library's: its owner file
    /// ([`OWNER`]) holds `word`. Until a look has found that, and whenever one finds the folder away
    /// or not marked so (another drive at its path, a folder that came back as another library's, a
    /// prefs.json copied from elsewhere), nothing in it is read, written, pruned or removed. It is
    /// never made: while it is missing every read misses and nothing appears at the drive's mount
    /// point instead. Nor is it tidied ([`DiskCache::needs_tidying`]).
    pub fn chosen(dir: &Path, budget: u64, word: &str) -> DiskCache {
        let owner = Owner { word: word.to_string(), claim: Claimed::default() };
        DiskCache { owner: Some(owner), ..DiskCache::new(dir, budget) }
    }

    /// This [`Self::chosen`] cache with `claimed`, the claim of its folder that a change of folder
    /// made, or that another cache of the folder holds ([`Self::claimed`]). Nothing is looked at.
    pub fn with_claim(mut self, claimed: Claimed) -> DiskCache {
        if let Some(owner) = &mut self.owner {
            owner.claim = claimed;
        }
        self
    }

    /// The claim of this [`Self::chosen`] cache's folder, made or not ([`Self::with_claim`]), for
    /// another cache of the same folder. Nothing waits.
    pub fn claimed(&self) -> Claimed {
        self.owner.as_ref().map(|o| o.claim.clone()).unwrap_or_default()
    }

    /// Whether this is a [`Self::chosen`] folder's cache.
    pub fn is_chosen(&self) -> bool {
        self.owner.is_some()
    }

    /// Tests: whether a look at this [`Self::chosen`] cache's folder has answered (the library's is
    /// made off the thread that opens it). Only in tests and with the `test-support` feature.
    #[cfg(any(test, feature = "test-support"))]
    pub fn has_looked(&self) -> bool {
        self.seen().look > 0
    }

    /// Whether its files may be read now: always for the library's own folder; a [`Self::chosen`]
    /// one only once a look proved it the library's, until a look finds otherwise. Nothing is looked at.
    pub fn readable(&self) -> bool {
        self.owner.is_none() || self.seen().proven.is_some()
    }

    /// The folder a read may come from: `Some(None)` for the library's own folder (any folder at
    /// its path), `Some(Some(id))` for a [`Self::chosen`] one the last look proved ours, `None` when
    /// nothing may be read. Nothing is looked at.
    fn readable_as(&self) -> Option<Option<Identity>> {
        match self.owner {
            None => Some(None),
            Some(_) => self.seen().proven.clone().map(Some),
        }
    }

    /// Whether the folder at the cache's path is still `proven` ([`Self::readable_as`]): asked right
    /// after a file in it was opened, so what was read came from the folder the look proved ours, not
    /// from another one put at its path since (a drive swapped at its mount point). One look at the
    /// folder's identity ([`identity`]); none for the library's own folder.
    fn still_proven(&self, proven: &Option<Identity>) -> bool {
        proven.as_ref().is_none_or(|id| identity(&self.dir).as_ref() == Some(id))
    }

    /// A cache in `dir` of `place`, for listing it.
    fn at(dir: &Path, place: Place) -> DiskCache {
        match place {
            Place::Library => DiskCache::new(dir, 0),
            Place::Chosen => DiskCache::chosen(dir, 0, ""),
        }
    }

    fn place(&self) -> Place {
        if self.owner.is_none() { Place::Library } else { Place::Chosen }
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

    /// Tests: `hold` is called where a slow share would hold the cache, to hold it there: with
    /// `"scan"` when the folder was listed (inside a write when it counts the folder first, with
    /// the lock a write takes held), with `"write"` inside a write, before its file is made, and
    /// with `"look"` when a chosen folder is looked at ([`DiskCache::look`]).
    /// Set once. Only in tests and with the `test-support` feature (a shipped build has no hook).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_hold(&self, hold: Hold) {
        let _ = self.hold.set(hold);
    }

    #[cfg(any(test, feature = "test-support"))]
    fn held(&self, at: &'static str) {
        if let Some(hold) = self.hold.get() {
            hold(at);
        }
        let by_folder: Vec<Hold> = FOLDER_HOLDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(d, _)| *d == self.dir)
            .map(|(_, h)| h.clone())
            .collect();
        for hold in by_folder {
            hold(at);
        }
    }

    #[cfg(not(any(test, feature = "test-support")))]
    fn held(&self, _: &'static str) {}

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

    /// Whether the folder may be used now, the one question every read, write, prune, count,
    /// clear and transfer of a chosen folder goes by: for the library's own folder always (nothing
    /// is looked at); a [`Self::chosen`] one is ours only while its owner file holds the library's
    /// word ([`is_ours`]: one small read). A claim not made yet ([`Claim`]) is made or dropped first.
    ///
    /// The folder is looked at with no lock held, then the answer is published for reads (the folder
    /// proven ours, by its identity, or none) unless a later look published already: a look stuck
    /// on a sleeping share holds up nobody but its caller.
    pub fn look(&self) -> Look {
        let Some(owner) = &self.owner else { return Look::Usable };
        self.held("look");
        let number = self.looks.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        // (the folder proven is the one there before and after its owner file was read: one put at
        // the path in between is not taken for it)
        let before = identity(&self.dir);
        let found = self.make_claim(owner).unwrap_or_else(|| is_ours(&self.dir, &owner.word));
        let proven = before.filter(|id| found == Look::Usable && identity(&self.dir).as_ref() == Some(id));
        let mut seen = self.seen();
        if number < seen.look {
            return found;
        }
        seen.look = number;
        seen.proven = proven;
        match &found {
            Look::Usable => seen.said = None,
            not if seen.said.as_ref() != Some(not) => {
                seen.said = Some(not.clone());
                seen.news = Some(not.clone());
            }
            _ => {}
        }
        found
    }

    /// Make or drop the claim not made yet ([`Claim`]): the owner file is written only into the
    /// folder the change checked, while it holds none. `Some(why)` when it could not be written.
    fn make_claim(&self, owner: &Owner) -> Option<Look> {
        let mut pending = owner.claim.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let claim = pending.take()?;
        let checked = identity(&self.dir).is_some_and(|(id, created)| id == claim.id && created == claim.created);
        if !(checked && self.dir.is_absolute() && owner_word(&self.dir).is_ok_and(|w| w.is_none())) {
            return None;
        }
        if let Err(e) = mark(&self.dir, &owner.word) {
            return Some(Look::Refused(format!("{} could not be marked as this library's thumbnail cache folder: {e}", self.dir.display())));
        }
        if claim.tag {
            tag(&self.dir);
        }
        None
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What a [`Self::look`] found when the folder could not be used ([`Look::Away`] or
    /// [`Look::Refused`]) and was not taken yet: each is given once, until the folder is proven ours
    /// again or found otherwise. For the library to say so (the first look after it opens, or any
    /// later one). Never waits on the folder.
    pub fn take_notice(&self) -> Option<Look> {
        self.seen().news.take()
    }

    /// Whether the folder may be changed now: there is no gate or it says so, and a chosen folder is
    /// proven ours by a [`Self::look`] now.
    fn writable(&self) -> bool {
        self.gated() && (self.owner.is_none() || self.look() == Look::Usable)
    }

    /// Whether there is no gate ([`Self::set_gate`]), or it says the folder may be changed.
    fn gated(&self) -> bool {
        self.gate.get().is_none_or(|g| g())
    }

    /// Whether a pass over many files may change file number `done`: the gate is looked at every
    /// [`TIDY_GATE_EVERY`] files, and the pass stops at the first look that says no. A
    /// [`Self::chosen`] folder is proven the library's before every file (issue #903): a drive
    /// mounted at its path between two files has none of its files removed.
    fn may_go_on(&self, done: usize) -> bool {
        match self.owner {
            Some(_) => self.writable(),
            None => done == 0 || !done.is_multiple_of(TIDY_GATE_EVERY) || self.writable(),
        }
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
        // (a chosen folder not proven ours by the last look is not read)
        let proven = self.readable_as()?;
        let p = self.path(key);
        // a shard that is a symlink (or junction) leads outside the cache: nothing is read
        // through it, under either name
        if !p.parent().is_some_and(is_real_dir) {
            return None;
        }
        if let Ok(entry) = read_regular(&p) {
            return self.still_proven(&proven).then_some((p, entry));
        }
        if self.place() == Place::Chosen {
            return None;
        }
        let old = self.named(key, OLD_EXT);
        let Ok(entry) = read_regular(&old) else {
            // (taken over by the tidying between the two looks: it is under the new name now)
            return read_regular(&p).ok().map(|entry| (p, entry));
        };
        // (taken over; if that can't be done, or the gate keeps the folder closed, it is read where
        // it is, and tried again next time)
        match self.writable().then(|| std::fs::rename(&old, &p)) {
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
        let proven = self.readable_as()?;
        let p = self.path(key);
        if !p.parent().is_some_and(is_real_dir) {
            return None;
        }
        let old = || match self.place() {
            Place::Library => open_entry(&self.named(key, OLD_EXT)),
            Place::Chosen => Err(std::io::ErrorKind::NotFound.into()),
        };
        let mut f = open_entry(&p).or_else(|_| old()).ok()?;
        if !self.still_proven(&proven) {
            return None;
        }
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
        if !self.make_shard(parent) {
            return false;
        }
        // Serialize the file replacement and its size accounting. A repeated render of
        // the same key replaces its JPEG; it must not count as another cache entry.
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        let used = match *total {
            Some(used) => used,
            None => {
                // (a chosen folder gone since its shard was made: the write is skipped)
                let Ok(listing) = self.listed() else { return false };
                let used = listing.files.iter().map(|f| f.1).sum();
                self.store(&mut total, Some(used));
                used
            }
        };
        let old_len = std::fs::metadata(&p).map_or(0, |m| m.len());
        self.held("write");
        let tmp = temp_of(&p, "");
        // a new temp file: an entry already under the name (a link planted in the cache would be
        // written through) is removed, never opened
        let _ = std::fs::remove_file(&tmp);
        let written = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| std::io::Write::write_all(&mut f, &bytes));
        if written.is_err() || std::fs::rename(&tmp, &p).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return false;
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        let used = used.saturating_sub(old_len).saturating_add(bytes.len() as u64);
        self.store(&mut total, Some(used));
        let over = used > self.budget();
        drop(total);
        if over {
            self.prune();
            // (a picture bigger than the room pruning leaves goes too: it was not kept)
            return p.is_file();
        }
        true
    }

    /// Make the shard folder `shard` for a write: with the cache's folder (and any folder above it)
    /// when that is missing, unless the cache is [`DiskCache::chosen`]: then only the shard is made,
    /// in a folder that is there, so a chosen folder on a drive that went away is not made again on
    /// the system drive (the write is skipped). Whether the shard is a real folder now.
    fn make_shard(&self, shard: &Path) -> bool {
        // (a chosen folder was proven ours by the write's look at the gate)
        if self.owner.is_some() {
            let _ = std::fs::create_dir(shard);
            return is_real_dir(shard);
        }
        // a folder the cache makes for itself says that it is a cache; one that was there
        // already may hold somebody's files, and is not declared one
        let made = !self.dir.exists();
        if std::fs::create_dir_all(shard).is_err() || !is_real_dir(shard) {
            return false;
        }
        if made {
            let _ = std::fs::write(self.dir.join(TAG), TAG_TEXT);
        }
        true
    }

    /// Whether this is a [`Self::chosen`] folder that is not there now (on an unplugged drive, or
    /// a share that is not mounted). Its listing says nothing of what it holds. (Whether it may be
    /// used is [`Self::look`].)
    fn away(&self) -> bool {
        self.owner.is_some() && !self.dir.is_dir()
    }

    /// The listing every count, prune and clear goes by, with how many folders or entries could
    /// not be listed (the cache's folder itself among them: a share that answers a look but not a
    /// listing); `None` when the cache is [`Self::chosen`] and its folder is not there before or
    /// after it is listed (a drive unplugged meanwhile), or is not proven ours ([`Self::look`]: it is
    /// not listed then; the error says which). Neither is ever taken for an empty folder:
    /// a missing chosen folder's bytes are never remembered as 0 and nothing is said to be cleared
    /// there.
    fn listed(&self) -> Result<Listing, Look> {
        match self.look() {
            Look::Usable => {}
            not => return Err(not),
        }
        let mut unlisted = 0usize;
        let files = self.scan_noting(&|| false, &mut |_, _| unlisted = unlisted.saturating_add(1)).ok_or(Look::Away)?;
        if self.away() {
            return Err(Look::Away);
        }
        Ok(Listing { files, unlisted })
    }

    /// All cache files (only names of the cache's own shape, see [`is_cache_file`]): (path, size,
    /// modified); given up (`None`) when `stop` says so, which is asked for each shard.
    fn scan_until(&self, stop: &dyn Fn() -> bool) -> Option<Vec<(PathBuf, u64, std::time::SystemTime)>> {
        self.scan_noting(stop, &mut |_, _| {})
    }

    /// [`Self::scan_until`], telling `unlisted` of each folder that could not be listed (the
    /// cache's folder itself only when it is there), and of each entry in one that could not be
    /// read: what is in it is not in the list.
    fn scan_noting(
        &self,
        stop: &dyn Fn() -> bool,
        unlisted: &mut dyn FnMut(&Path, std::io::Error),
    ) -> Option<Vec<(PathBuf, u64, std::time::SystemTime)>> {
        let mut out = Vec::new();
        let rd = match list_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    unlisted(&self.dir, e);
                }
                return Some(out);
            }
        };
        for sub in rd {
            if stop() {
                return None;
            }
            // an entry that can't be read may be a shard folder: what it holds is not listed
            let sub = match sub {
                Ok(sub) => sub,
                Err(e) => {
                    unlisted(&self.dir, e);
                    continue;
                }
            };
            let sub_name = sub.file_name();
            let Some(sub_name) = sub_name.to_str() else { continue };
            if !is_shard_name(sub_name) {
                continue;
            }
            // a shard that is a symlink (or junction) leads outside the cache: never walk it
            if !is_real_dir(&sub.path()) {
                continue;
            }
            let files = match list_dir(&sub.path()) {
                Ok(files) => files,
                Err(e) => {
                    unlisted(&sub.path(), e);
                    continue;
                }
            };
            for f in files {
                let f = match f {
                    Ok(f) => f,
                    Err(e) => {
                        unlisted(&sub.path(), e);
                        continue;
                    }
                };
                let name = f.file_name();
                let Some(name) = name.to_str() else { continue };
                if !is_cache_file_in(self.place(), sub_name, name) {
                    continue;
                }
                // `DirEntry::metadata` does not follow symlinks: a link is never a cache file. A
                // file gone since the listing is no file left behind; any other failure hides one.
                match f.metadata() {
                    Ok(m) if m.is_file() => out.push((f.path(), m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH))),
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => unlisted(&f.path(), e),
                }
            }
        }
        self.held("scan");
        Some(out)
    }

    /// Whether the folder may hold thumbnails under the name they had before ([`OLD_EXT`]): it
    /// is there, and neither made by a cache that names them as now (which tags it, [`TAG`])
    /// nor looked through by one ([`TIDIED`]), and not a folder the person chose
    /// ([`DiskCache::chosen`]: the cache writes no mark there). Cheap: asked when a library opens.
    pub fn needs_tidying(&self) -> bool {
        self.owner.is_none() && self.dir.is_dir() && !self.dir.join(TAG).exists() && !self.dir.join(TIDIED).exists()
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

    /// Count the files on disk again at the next look (files were moved in from elsewhere).
    pub fn forget_size(&self) {
        let mut t = self.total.lock().unwrap_or_else(|e| e.into_inner());
        self.store(&mut t, None);
    }

    /// Take `bytes` that are no longer on disk off the total, when it is known.
    fn forget(&self, bytes: u64) {
        let mut t = self.total.lock().unwrap_or_else(|e| e.into_inner());
        let left = t.map(|total| total.saturating_sub(bytes));
        self.store(&mut t, left);
    }

    /// Set the bytes on disk (held lock `t`), for [`Self::known_size`] too, and note the change
    /// for a count made meanwhile ([`Self::size`]).
    fn store(&self, t: &mut Option<u64>, bytes: Option<u64>) {
        // (u64::MAX bytes is not a cache: the most stored is one less, so it never reads as unknown)
        *t = bytes.map(|b| b.min(UNKNOWN - 1));
        self.shown.store(t.unwrap_or(UNKNOWN), Ordering::Release);
        self.changes.fetch_add(1, Ordering::AcqRel);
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
    /// date of each file, the ones read in this session last. A [`Self::chosen`] folder that is not
    /// there is left as it is, its bytes as known.
    pub fn prune(&self) {
        if !self.writable() {
            return;
        }
        let Ok(Listing { mut files, .. }) = self.listed() else { return };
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
            if std::fs::remove_file(&p).is_ok() {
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
        let mut t = self.total.lock().unwrap_or_else(|e| e.into_inner());
        self.store(&mut t, Some(total));
    }

    /// Bytes on disk (scans if not yet counted). A [`Self::chosen`] folder that is not there now (on
    /// an unplugged drive) counts as empty without being remembered so: it is counted once it is
    /// back. (Any other missing folder is empty: it is made with the first write.)
    ///
    /// The folder is listed without holding the lock a write takes ([`Self::known_size`] never
    /// waits on either). The count is kept only when nothing was written, pruned, removed or
    /// forgotten while it was made: otherwise it is given once and the next look counts again.
    pub fn size(&self) -> u64 {
        if let Some(counted) = self.counted() {
            return counted;
        }
        let before = self.changes.load(Ordering::Acquire);
        let Ok(listing) = self.listed() else { return 0 };
        let counted: u64 = listing.files.iter().map(|f| f.1).sum();
        let mut t = self.total.lock().unwrap_or_else(|e| e.into_inner());
        match *t {
            Some(known) => known,
            None => {
                if self.changes.load(Ordering::Acquire) == before {
                    self.store(&mut t, Some(counted));
                }
                counted
            }
        }
    }

    /// The bytes the cache has counted, without reading anything.
    fn counted(&self) -> Option<u64> {
        Some(self.shown.load(Ordering::Acquire)).filter(|&b| b != UNKNOWN)
    }

    /// Bytes on disk when already known, without reading the folder or waiting on a write or a
    /// count (`None` until [`Self::size`], a write or a prune has counted them): for a frame.
    pub fn known_size(&self) -> Option<u64> {
        self.counted()
    }

    /// Remove every cache file, and say what was done ([`Cleared::complete`] only when every one is
    /// gone). When not complete the bytes on disk are not known: they are counted again by the next
    /// look. A [`Self::chosen`] folder that is not there (or can't be listed) is left as it is, its
    /// bytes as known, so the folder is counted as it is once it is back. A closed gate removes
    /// nothing more.
    pub fn clear(&self) -> Cleared {
        self.clear_until(&|| false)
    }

    /// [`Self::clear`] that ends, removing nothing more, once `stop` says so (asked before the listing and between
    /// files).
    pub fn clear_until(&self, stop: &dyn Fn() -> bool) -> Cleared {
        const NOT_THERE: &str = "the folder is not available";
        const GATE: &str = "the folder is not the one the library was opened with, or does not answer";
        const STOPPED: &str = "stopped";
        let mut c = Cleared::default();
        if stop() {
            c.stopped = Some(STOPPED.into());
            return c;
        }
        // (a chosen folder is asked about by the listing's look)
        if !self.gated() {
            c.stopped = Some(GATE.into());
            return c;
        }
        let listing = match self.listed() {
            Ok(listing) => listing,
            Err(Look::Refused(why)) => {
                c.stopped = Some(why);
                return c;
            }
            Err(_) => {
                c.stopped = Some(NOT_THERE.into());
                return c;
            }
        };
        c.unlisted = listing.unlisted;
        for (done, (p, _, _)) in listing.files.into_iter().enumerate() {
            if stop() {
                c.stopped = Some(STOPPED.into());
                break;
            }
            self.held("clear");
            if !self.may_go_on(done) {
                c.stopped = Some(GATE.into());
                break;
            }
            match std::fs::remove_file(p) {
                Ok(()) => c.removed = c.removed.saturating_add(1),
                // (gone meanwhile: not left behind)
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => c.failed = c.failed.saturating_add(1),
            }
        }
        // (a drive unplugged while its files were removed: what is left on it is counted when it is back)
        if c.stopped.is_none() && self.away() {
            c.stopped = Some(NOT_THERE.into());
        }
        let mut t = self.total.lock().unwrap_or_else(|e| e.into_inner());
        match c.complete() {
            true => self.store(&mut t, Some(0)),
            false => self.store(&mut t, None),
        }
        c
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: folders that can't be listed (on this thread only), as a share that answers a look
    /// but not a listing, or a folder without permission (which the root user of a test machine
    /// does not see).
    pub(crate) static UNLISTABLE: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `std::fs::read_dir`, for the cache's listings (tests: [`UNLISTABLE`] can't be listed).
fn list_dir(p: &Path) -> std::io::Result<std::fs::ReadDir> {
    #[cfg(test)]
    if UNLISTABLE.with(|u| u.borrow().iter().any(|x| x == p)) {
        return Err(std::io::Error::other("test: this folder can't be listed"));
    }
    std::fs::read_dir(p)
}

/// Whether `p` is a directory itself, not a symlink or Windows reparse point to one.
fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// A new library word for [`OWNER`]: 32 hex digits from the system's random seed, the time and the
/// process (not a secret: it only has to differ from every other library's).
pub fn new_word() -> String {
    use std::hash::{BuildHasher, Hasher};
    static N: AtomicU64 = AtomicU64::new(0);
    let part = || {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        h.write_u32(std::process::id());
        h.write_u64(N.fetch_add(1, Ordering::Relaxed));
        h.finish()
    };
    format!("{:016x}{:016x}", part(), part())
}

/// Whether a word could be one of [`new_word`]'s (the first line of an owner file).
fn is_word(w: &str) -> bool {
    (16..=64).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The word in the owner file of folder `dir` ([`OWNER`]): `Ok(None)` when it has none (or one that
/// holds no word), an error when it can't be read. Reads at most a few KiB, through no link.
pub fn owner_word(dir: &Path) -> std::io::Result<Option<String>> {
    use std::io::Read;
    let p = dir.join(OWNER);
    let f = match open_entry(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !f.metadata()?.is_file() {
        return Ok(None);
    }
    let mut text = String::new();
    // (not text: no word)
    if f.take(OWNER_BYTES).read_to_string(&mut text).is_err() {
        return Ok(None);
    }
    Ok(text.lines().next().map(str::trim).filter(|w| is_word(w)).map(str::to_string))
}

/// Whether folder `dir` is the thumbnail cache folder of the library whose word is `word` (issue
/// #903): it is an absolute path to a folder that is there ([`Look::Away`] when not), and its owner
/// file ([`OWNER`]) holds `word` ([`Look::Refused`] with why when it holds another, none, or can't be
/// read). The one rule every use of a chosen folder goes by ([`DiskCache::look`]), and every move
/// or delete of the thumbnails in one.
pub fn is_ours(dir: &Path, word: &str) -> Look {
    if !dir.is_absolute() {
        return Look::Refused(format!("{} is not an absolute path", dir.display()));
    }
    if !dir.is_dir() {
        return Look::Away;
    }
    match owner_word(dir) {
        Ok(Some(w)) if is_word(word) && w == word => Look::Usable,
        Ok(Some(_)) => Look::Refused(format!("{} is the thumbnail cache folder of another LightCraft library", dir.display())),
        Ok(None) => Look::Refused(format!(
            "{} has no mark that it is this library's thumbnail cache folder (another drive or folder may be at its path now)",
            dir.display()
        )),
        // (gone between the two looks: away)
        Err(_) if !dir.is_dir() => Look::Away,
        Err(e) => Look::Refused(format!("{}: whose thumbnail cache folder it is can't be read: {e}", dir.display())),
    }
}

/// Mark folder `dir` as the thumbnail cache folder of the library whose word is `word` ([`OWNER`]):
/// a new file, never one written over (one there already is an error unless it holds `word`).
pub fn mark(dir: &Path, word: &str) -> std::io::Result<()> {
    if !is_word(word) {
        return Err(std::io::Error::other("the library has no word to mark it with"));
    }
    let p = dir.join(OWNER);
    let made = std::fs::OpenOptions::new().write(true).create_new(true).open(&p);
    match made {
        Ok(mut f) => {
            let written = std::io::Write::write_all(&mut f, format!("{word}\n{OWNER_NOTE}").as_bytes());
            if let Err(e) = written {
                // (a mark half written is no mark: taken away, so a later claim can write it whole)
                drop(f);
                let _ = std::fs::remove_file(&p);
                return Err(e);
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => match owner_word(dir)? {
            Some(w) if w == word => Ok(()),
            _ => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "it has another owner file")),
        },
        Err(e) => Err(e),
    }
}

/// The thumbnails cached in `dir` of `place` (not the temp files of a write cut short): how many,
/// and their bytes. Lists the whole folder: not for every frame.
pub fn stats(dir: &Path, place: Place) -> (usize, u64) {
    thumbnails(dir, place).iter().fold((0usize, 0u64), |(n, bytes), f| (n.saturating_add(1), bytes.saturating_add(f.1)))
}

/// Whether `dir` of `place` holds at least one thumbnail. Stops at the first one, so a full cache
/// answers at once; an empty one lists its shard folders (at most 256).
pub fn any(dir: &Path, place: Place) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    for sub in rd.flatten() {
        let name = sub.file_name();
        let Some(shard) = name.to_str() else { continue };
        if !is_shard_name(shard) || !is_real_dir(&sub.path()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(sub.path()) else { continue };
        for f in files.flatten() {
            let n = f.file_name();
            let Some(n) = n.to_str() else { continue };
            if is_thumbnail(Path::new(n)) && is_cache_file_in(place, shard, n) && f.metadata().is_ok_and(|m| m.is_file()) {
                return true;
            }
        }
    }
    false
}

/// Whether a cache file is a thumbnail, not a temp file of a write cut short.
fn is_thumbnail(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == EXT || e == OLD_EXT)
}

/// The thumbnails in `dir` of `place`: (path, size). Only the cache's own files
/// ([`is_cache_file_in`]), not its temp files, and nothing through a link. `None` when `stop` said
/// so while listing.
fn thumbnails_until(
    dir: &Path,
    place: Place,
    stop: &dyn Fn() -> bool,
    unlisted: &mut dyn FnMut(&Path, std::io::Error),
) -> Option<Vec<(PathBuf, u64)>> {
    let listed = DiskCache::at(dir, place).scan_noting(stop, unlisted)?;
    Some(listed.into_iter().filter(|f| is_thumbnail(&f.0)).map(|f| (f.0, f.1)).collect())
}

fn thumbnails(dir: &Path, place: Place) -> Vec<(PathBuf, u64)> {
    thumbnails_until(dir, place, &|| false, &mut |_, _| {}).unwrap_or_default()
}

/// At most this many failures are kept by name in a [`Handled`]; the rest are only counted.
pub const MAX_FAILURES: usize = 20;

/// What [`move_all`] or [`remove_all`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Handled {
    /// Thumbnails moved (or deleted).
    pub done: usize,
    /// Thumbnails there were to handle (once listed).
    pub total: usize,
    /// Thumbnails that could not be handled.
    pub failed_count: usize,
    /// The first [`MAX_FAILURES`] of those, as "path: why".
    pub failed: Vec<String>,
    /// How many of those failures are folders or entries that could not be listed: the thumbnails
    /// in them are not in `total`, so how many were left is not known when this is not 0.
    pub unlisted: usize,
    /// Thumbnails left as they are because their shard folder is the very folder of that name in
    /// the folder in use (a bind mount, or a link to it): moving or deleting them would take them
    /// out of the cache in use ([`ShardCheck`]). They are in `total`, not in `failed_count`.
    pub kept: usize,
    /// Why it ended before every thumbnail was handled (stopped, a folder went away, both folders
    /// are one), or `None`.
    pub stopped: Option<String>,
}

impl Handled {
    fn fail(&mut self, what: String) {
        self.failed_count = self.failed_count.saturating_add(1);
        if self.failed.len() < MAX_FAILURES {
            self.failed.push(what);
        }
    }

    /// Thumbnail `file` left as it is for what its shard is ([`ShardCheck::check`]): kept when its
    /// shard is shared with the folder in use, a failure with the reason when that is not known.
    fn leave(&mut self, file: &Path, shard: Shard) {
        match shard {
            Shard::Apart => {}
            Shard::Shared => self.kept = self.kept.saturating_add(1),
            Shard::Unknown(why) => self.fail(format!("{}: {why}", file.display())),
        }
    }
}

/// How a long [`move_all`] or [`remove_all`] is stopped and followed: `stop` is asked before each
/// file, `progress` told (done, of) after each. `gate` is asked right before every change either
/// makes to a folder ([`Guarded`]): a `false` ends it there, so a folder that took the place of the
/// one the transfer was started on has nothing moved out of, into or deleted from it.
pub struct Control<'a> {
    pub stop: &'a dyn Fn() -> bool,
    pub progress: &'a dyn Fn(usize, usize),
    pub gate: &'a dyn Fn() -> bool,
}

fn never() -> bool {
    false
}

fn open() -> bool {
    true
}

/// What identifies a folder ([`folder_id`]): on Unix its device and inode, which also sees
/// through a bind mount; elsewhere its resolved path (through links and junctions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FolderId {
    #[cfg_attr(not(unix), allow(dead_code))]
    Node(u64, u64),
    #[cfg_attr(unix, allow(dead_code))]
    Path(PathBuf),
}

#[cfg(test)]
thread_local! {
    /// Tests: [`folder_id`] answered by this instead (on this thread only), to give two folders one
    /// identity, or none, where the file system can't.
    pub(crate) static FOLDER_ID: std::cell::RefCell<Option<Box<dyn Fn(&Path) -> Option<Option<FolderId>>>>> =
        std::cell::RefCell::new(None);
}

/// The identity of folder `p`, through links: `Some(None)` when nothing is there (not even a link
/// that leads nowhere), `None` when it can't be read.
fn folder_id(p: &Path) -> Option<Option<FolderId>> {
    #[cfg(test)]
    if let Some(id) = FOLDER_ID.with(|f| f.borrow().as_ref().map(|f| f(p))) {
        return id;
    }
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound && std::fs::symlink_metadata(p).is_err();
    #[cfg(unix)]
    let id = std::fs::metadata(p).map(|m| {
        use std::os::unix::fs::MetadataExt;
        FolderId::Node(m.dev(), m.ino())
    });
    #[cfg(not(unix))]
    let id = std::fs::canonicalize(p).map(FolderId::Path);
    match id {
        Ok(id) => Some(Some(id)),
        Err(e) if gone(&e) => Some(None),
        Err(_) => None,
    }
}

/// Tells, for each file of a [`move_all`] or [`remove_all`], whether its shard folder is the very
/// folder of that name in the folder in use (a bind mount of the old shard there, or a link from
/// one to the other): its files are the cache in use's and are never moved or deleted. Looked at
/// right before a shard's first file is worked on. One whose identity can't be read is not known
/// to be apart from the folder in use: its files are left as they are too, but as failures (they
/// may well not be in the cache in use).
struct ShardCheck<'a> {
    in_use: &'a Path,
    last: Option<(PathBuf, Shard)>,
}

/// What [`ShardCheck::check`] found of a file's shard folder.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Shard {
    /// Apart from the folder in use: its files are moved or deleted.
    Apart,
    /// The very folder of that name in the folder in use: its files are kept.
    Shared,
    /// Not known: an identity could not be read (why). Its files are left as they are, as failures.
    Unknown(String),
}

impl<'a> ShardCheck<'a> {
    fn new(in_use: &'a Path) -> Self {
        ShardCheck { in_use, last: None }
    }

    /// What `file`'s shard is to the folder in use.
    fn check(&mut self, file: &Path) -> Shard {
        let unknown = |p: &Path| {
            Shard::Unknown(format!(
                "the identity of {} can't be read, so it is not known to be apart from the folder in use: left as it is",
                p.display()
            ))
        };
        let Some(shard) = file.parent() else { return unknown(file) };
        if let Some((last, found)) = &self.last
            && last == shard
        {
            return found.clone();
        }
        let Some(name) = shard.file_name() else { return unknown(shard) };
        let mirror = self.in_use.join(name);
        let found = match (folder_id(shard), folder_id(&mirror)) {
            // (a shard gone, or none of that name in the folder in use: nothing shared)
            (Some(None), _) | (_, Some(None)) => Shard::Apart,
            (Some(Some(a)), Some(Some(b))) if a == b => Shard::Shared,
            (Some(Some(_)), Some(Some(_))) => Shard::Apart,
            (None, _) => unknown(shard),
            (_, None) => unknown(&mirror),
        };
        self.last = Some((shard.to_path_buf(), found.clone()));
        found
    }
}

/// Why a transfer ends when its [`Control::gate`] says no.
const GATE_CLOSED: &str = "a folder of this transfer is not the one it was started on, or does not answer: stopped, nothing more is moved or deleted";

/// The one way [`move_all`] and [`remove_all`] change a folder: each step asks the gate right before
/// it is made, and is not made when it says no (an error, and [`Self::closed`] says so from then on).
pub(crate) struct Guarded<'a> {
    gate: &'a dyn Fn() -> bool,
    closed: std::cell::Cell<bool>,
}

impl<'a> Guarded<'a> {
    pub(crate) fn new(gate: &'a dyn Fn() -> bool) -> Self {
        Guarded { gate, closed: std::cell::Cell::new(false) }
    }

    /// Whether a step was refused because the gate said no.
    pub(crate) fn closed(&self) -> bool {
        self.closed.get()
    }

    fn ask(&self) -> std::io::Result<()> {
        if !self.closed.get() && (self.gate)() {
            return Ok(());
        }
        self.closed.set(true);
        Err(std::io::Error::other(GATE_CLOSED))
    }

    fn remove_file(&self, p: &Path) -> std::io::Result<()> {
        self.ask()?;
        std::fs::remove_file(p)
    }

    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.ask()?;
        std::fs::rename(from, to)
    }

    fn create_dir(&self, p: &Path) -> std::io::Result<()> {
        self.ask()?;
        std::fs::create_dir(p)
    }

    fn create_new(&self, p: &Path) -> std::io::Result<std::fs::File> {
        self.ask()?;
        std::fs::OpenOptions::new().write(true).create_new(true).open(p)
    }
}

fn unwatched(_: usize, _: usize) {}

impl Control<'_> {
    /// Run to the end, unwatched.
    pub fn none() -> Control<'static> {
        Control { stop: &never, progress: &unwatched, gate: &open }
    }
}

/// Move the thumbnails cached in `from` (of `place`) to the cache folder `to` (which is there), under the name
/// they have now ([`EXT`]): renamed on one drive, copied through a temp file and removed across
/// drives, so the new folder never holds part of one. One already in `to` is the same thumbnail
/// (they are named after what they show): the old copy is removed, unless it is the very file in
/// `to`, or the one in `to` does not read as a thumbnail (it is replaced then). Nothing is done when `from` and `to` are one folder ([`same_file`](crate::folder::same_file)), whatever the caller
/// checked; nor is a shard folder that is the one of that name in `to` (it is kept, see [`ShardCheck`]).
/// Only shard folders are made in `to`. It ends early when stopped, when the gate says no,
/// or when `from` or `to` goes away (each file would fail; a `from` gone before it is listed ends it
/// with nothing listed).
pub fn move_all(from: &Path, place: Place, to: &Path, ctl: &Control) -> Handled {
    let mut h = Handled::default();
    if crate::folder::same_file(from, to) {
        h.stopped = Some(format!("{} and {} are the same folder: nothing to move", from.display(), to.display()));
        return h;
    }
    // a folder that can't be listed is a failure: its thumbnails stay behind
    let mut unlisted = Vec::new();
    let listed = thumbnails_until(from, place, ctl.stop, &mut |d, e| unlisted.push(format!("{}: {e}", d.display())));
    for what in unlisted {
        h.fail(what);
    }
    // (progress counts the thumbnails listed)
    let unlisted = h.failed_count;
    h.unlisted = unlisted;
    let Some(listed) = listed else {
        h.stopped = Some("stopped".into());
        return h;
    };
    // a folder gone before it was listed lists as empty: that is no move of every thumbnail
    if !from.is_dir() {
        h.stopped = Some(format!("{} is not available any more", from.display()));
        return h;
    }
    h.total = listed.len();
    (ctl.progress)(0, h.total);
    let mut shards = ShardCheck::new(to);
    let guarded = Guarded::new(ctl.gate);
    for (src, _) in listed {
        if (ctl.stop)() {
            h.stopped = Some("stopped".into());
            break;
        }
        match shards.check(&src) {
            Shard::Apart => {}
            found => {
                h.leave(&src, found);
                (ctl.progress)(h.done.saturating_add(h.kept).saturating_add(h.failed_count.saturating_sub(unlisted)), h.total);
                continue;
            }
        }
        let (Some(shard), Some(stem)) = (src.parent().and_then(Path::file_name), src.file_stem()) else { continue };
        let dir = to.join(shard);
        let dst = dir.join(stem).with_extension(EXT);
        match move_one(&guarded, &src, &dir, &dst) {
            Ok(()) => h.done = h.done.saturating_add(1),
            // (what is not moved stays where it is: no failure)
            Err(_) if guarded.closed() => {
                h.stopped = Some(GATE_CLOSED.into());
                break;
            }
            Err(e) => {
                h.fail(format!("{}: {e}", src.display()));
                if let Some(gone) = [from, to].into_iter().find(|d| !d.is_dir()) {
                    h.stopped = Some(format!("{} is not available any more", gone.display()));
                    break;
                }
            }
        }
        (ctl.progress)(h.done.saturating_add(h.kept).saturating_add(h.failed_count.saturating_sub(unlisted)), h.total);
    }
    h
}

/// Whether `path` is a whole thumbnail by its structure: a regular file within the entry limit that
/// starts as a JPEG does and ends with its end marker. Empty and cut-short files fail; nothing is
/// decoded, so a move over many loupe-sized copies costs two small reads each, not a decode.
fn reads_whole(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = open_entry(path) else { return false };
    let Ok(m) = f.metadata() else { return false };
    if !m.is_file() || m.len() < 4 || m.len() > MAX_ENTRY_BYTES {
        return false;
    }
    let (mut head, mut tail) = ([0u8; 2], [0u8; 2]);
    f.read_exact(&mut head).is_ok()
        && f.seek(SeekFrom::End(-2)).is_ok()
        && f.read_exact(&mut tail).is_ok()
        && head == [0xFF, 0xD8]
        && tail == [0xFF, 0xD9]
}

/// One thumbnail of [`move_all`]; every change it makes goes through `g`.
fn move_one(g: &Guarded, src: &Path, dir: &Path, dst: &Path) -> std::io::Result<()> {
    if !is_real_dir(dir) {
        g.create_dir(dir)?;
    }
    if std::fs::symlink_metadata(dst).is_ok_and(|m| m.is_file()) {
        // (the file there may be `src` itself, reached another way: then it stays)
        if crate::folder::same_file(src, dst) {
            return Ok(());
        }
        // the same thumbnail, when it reads as one: a cut-short or damaged file there would miss,
        // so it is replaced by this one (in one step) and the usable copy is never lost
        if reads_whole(dst) {
            return g.remove_file(src);
        }
    }
    match g.rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if g.closed() => Err(e),
        Err(_) => copy_across(g, src, dst),
    }
}

/// The step of [`move_one`] across drives, where a rename cannot move `src` to `dst`. The source is opened as the
/// cache opens an entry ([`open_entry`]: a regular file within [`MAX_ENTRY_BYTES`], else a failure and it stays) and
/// streamed into a temp file, never held whole in memory. Every change goes through `g`: the temp
/// file is published, and the source removed, only when the gate still says yes right before.
pub(crate) fn copy_across(g: &Guarded, src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::io::Read;
    let file = open_entry(src)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    if meta.len() > MAX_ENTRY_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "cache entry too large"));
    }
    // (a temp name of the cache's own shape: one left by a crash is the cache's)
    let tmp = temp_of(dst, "move");
    let _ = g.remove_file(&tmp);
    let copied = g.create_new(&tmp).and_then(|mut out| {
        let n = std::io::copy(&mut (&file).take(MAX_ENTRY_BYTES + 1), &mut out)?;
        if n > MAX_ENTRY_BYTES {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "cache entry too large"));
        }
        Ok(())
    });
    match copied.and_then(|()| g.rename(&tmp, dst)) {
        Ok(()) => g.remove_file(src),
        Err(e) => {
            // (a temp file of the cache's own shape left behind is the cache's: tidied later)
            let _ = g.remove_file(&tmp);
            Err(e)
        }
    }
}

/// Delete the thumbnails cached in `from` of `place` (and the temp files of writes cut short); nothing else
/// in the folder is touched. Nothing is deleted when `from` is the folder `in_use` (the cache now
/// in use, named another way), whatever the caller checked, nor in a shard folder that is the one of
/// that name in `in_use` (it is kept, see [`ShardCheck`]). Ends early when stopped, when the gate says no, or when `from`
/// goes away.
pub fn remove_all(from: &Path, place: Place, in_use: &Path, ctl: &Control) -> Handled {
    let mut h = Handled::default();
    if crate::folder::same_file(from, in_use) {
        h.stopped = Some(format!("{} is the folder in use: nothing deleted", from.display()));
        return h;
    }
    let mut unlisted = Vec::new();
    let listed = DiskCache::at(from, place).scan_noting(ctl.stop, &mut |d, e| unlisted.push(format!("{}: {e}", d.display())));
    for what in unlisted {
        h.fail(what);
    }
    // (progress counts the thumbnails listed)
    let unlisted = h.failed_count;
    h.unlisted = unlisted;
    let Some(listed) = listed else {
        h.stopped = Some("stopped".into());
        return h;
    };
    // (a folder that is gone lists as empty: its thumbnails were not deleted)
    if !from.is_dir() {
        h.stopped = Some(format!("{} is not available any more", from.display()));
        return h;
    }
    h.total = listed.iter().filter(|f| is_thumbnail(&f.0)).count();
    (ctl.progress)(0, h.total);
    let mut shards = ShardCheck::new(in_use);
    // (temp files left in place as failures: not in `total`, so not in the progress)
    let mut others = 0usize;
    let progress = |h: &Handled, others: usize| {
        let seen = h.done.saturating_add(h.kept).saturating_add(h.failed_count.saturating_sub(unlisted).saturating_sub(others));
        (ctl.progress)(seen, h.total);
    };
    let guarded = Guarded::new(ctl.gate);
    for (path, _, _) in listed {
        if (ctl.stop)() {
            h.stopped = Some("stopped".into());
            break;
        }
        let thumbnail = is_thumbnail(&path);
        match shards.check(&path) {
            Shard::Apart => {}
            found => {
                if thumbnail {
                    h.leave(&path, found);
                    progress(&h, others);
                } else if let Shard::Unknown(why) = found {
                    // a temp file left because its shard's identity is unknown is left behind too:
                    // a failure, but no thumbnail
                    h.fail(format!("{}: {why}", path.display()));
                    others = others.saturating_add(1);
                }
                continue;
            }
        }
        match guarded.remove_file(&path) {
            Ok(()) if thumbnail => h.done = h.done.saturating_add(1),
            Ok(()) => {}
            Err(_) if guarded.closed() => {
                h.stopped = Some(GATE_CLOSED.into());
                break;
            }
            Err(e) if thumbnail => {
                h.fail(format!("{}: {e}", path.display()));
                if !from.is_dir() {
                    h.stopped = Some(format!("{} is not available any more", from.display()));
                    break;
                }
            }
            Err(_) => {}
        }
        if thumbnail {
            progress(&h, others);
        }
    }
    h
}

/// The temp file a write of the cache file `p` goes through: named for this process and thread, so
/// no other writer uses it, also another app's library sharing a chosen folder (`<32 hex>.tmp…`,
/// of the cache's own shape: one left by a crash is the cache's).
fn temp_of(p: &Path, what: &str) -> PathBuf {
    let thread = format!("{:?}", std::thread::current().id()).replace(|c: char| !c.is_ascii_alphanumeric(), "");
    p.with_extension(format!("tmp{what}{}x{thread}", std::process::id()))
}

/// Declare `dir` a cache folder ([`TAG`]), so backup programs leave it out: for a folder made for
/// the cache, never for one that may hold somebody's files.
pub fn tag(dir: &Path) {
    let _ = std::fs::write(dir.join(TAG), TAG_TEXT);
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

/// Whether `name` inside shard directory `shard` of the library's own cache folder is a file this
/// cache wrote: `<32 hex>.lcthumb` (whose first two digits are the shard), the `<32 hex>.jpg` it
/// wrote before, or a `<32 hex>.tmp<alphanumeric>` temp file of [`DiskCache::put`]. Anything else
/// in the cache directory belongs to someone else.
pub fn is_cache_file(shard: &str, name: &str) -> bool {
    is_cache_file_in(Place::Library, shard, name)
}

/// [`is_cache_file`] in a cache folder of `place`: in a chosen one, the name of before is not the
/// cache's (it never wrote one there).
pub fn is_cache_file_in(place: Place, shard: &str, name: &str) -> bool {
    if !is_shard_name(shard) {
        return false;
    }
    let Some((stem, ext)) = name.split_once('.') else { return false };
    if stem.len() != 32 || !is_lower_hex(stem) || !stem.starts_with(shard) {
        return false;
    }
    ext == EXT
        || (ext == OLD_EXT && place == Place::Library)
        || ext.strip_prefix("tmp").is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric()))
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
