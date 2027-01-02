//! Previews: everything that makes a big library show up instantly.
//!
//! - [`hash`]: 128-bit content hashes (file bytes → duplicate detection and cache keys).
//! - [`Lru`]: a cost-bounded memory LRU (decoded sources, rendered thumbnails).
//! - [`DiskCache`]: rendered thumbnails as JPEG files keyed by `(content hash, settings hash,
//!   size, renderer version)`, bounded in bytes (least recently used files are pruned).
//! - [`PreviewCache`]: memory LRU in front of the disk cache; shared by render workers.
//! - [`JobPool`]: worker threads with per-slot de-duplication and priorities (visible thumbnails
//!   before off-screen prefetch); runs jobs inline on wasm.
//!
//! No UI dependencies (L3): the egui frontend, the CLI and the MCP server share it.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod disk;
pub mod hash;
pub mod lru;
pub mod pool;

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

pub use disk::{Counted, DiskCache, Swept, WriteGate, decode_jpeg, encode_jpeg, jpeg_dims};
pub use hash::{Hash128, Hasher128, hash_bytes};
use lightcraft_raster::Rgba8;
pub use lru::{Lru, next_tick};
pub use pool::JobPool;

/// Images that deferred disk writes ([`PreviewCache::put_deferred`]) may hold waiting for the writer, in bytes. A
/// write that would go past it is skipped (the image stays in memory; a later render writes it), so renders that
/// arrive faster than the disk takes them can't pile up threads and memory (issue #1522).
#[cfg(not(target_arch = "wasm32"))]
const MAX_QUEUED_BYTES: usize = 128 << 20;

/// A deferred disk write waiting for the cache's writer thread.
#[cfg(not(target_arch = "wasm32"))]
struct Write {
    generation: u64,
    /// The photo the job was made for ([`PreviewCache::put_for`]), if it names one.
    owner: Option<u64>,
    key: Hash128,
    img: Arc<Rgba8>,
    cost: usize,
}

/// Work done on the disk cache after what was queued before it ([`PreviewCache::after_writes`]).
pub type DiskWork = Box<dyn FnOnce(&DiskCache) + Send>;

/// What the cache's writer thread does next: a deferred write, or other work on the disk cache in its turn.
#[cfg(not(target_arch = "wasm32"))]
enum Job {
    Write(Write),
    Run(DiskWork),
}

/// Rendered-thumbnail cache: memory LRU over an optional disk cache.
pub struct PreviewCache {
    /// Current generation; `None` once [`Self::retire`]d (nothing is read or written any more).
    generation: RwLock<Option<u64>>,
    mem: Mutex<Lru<Hash128, Arc<Rgba8>>>,
    disk: Option<DiskCache>,
    /// The writer thread's queue (started with the first deferred write), and the bytes waiting in it.
    #[cfg(not(target_arch = "wasm32"))]
    writer: Mutex<Option<std::sync::mpsc::Sender<Job>>>,
    queued: Arc<AtomicUsize>,
    /// The photos (by the number a job names, [`Self::put_for`]) that left the library since the cache was last
    /// cleared ([`Self::leave`]): what a job made for one of them before it left writes is refused (issue #4690).
    left: Mutex<HashSet<u64>>,
}

impl PreviewCache {
    /// Memory-only cache of at most `mem_bytes`.
    pub fn memory(mem_bytes: usize) -> PreviewCache {
        Self::new(mem_bytes, None)
    }

    fn new(mem_bytes: usize, disk: Option<DiskCache>) -> PreviewCache {
        PreviewCache {
            generation: RwLock::new(Some(0)),
            mem: Mutex::new(Lru::new(mem_bytes)),
            disk,
            #[cfg(not(target_arch = "wasm32"))]
            writer: Mutex::new(None),
            queued: Arc::new(AtomicUsize::new(0)),
            left: Mutex::new(HashSet::new()),
        }
    }

    /// Bytes of images waiting for a deferred disk write.
    pub fn queued_bytes(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }

    /// Memory LRU + disk cache in `dir` (at most `disk_bytes`).
    pub fn with_disk(mem_bytes: usize, dir: &Path, disk_bytes: u64) -> PreviewCache {
        Self::new(mem_bytes, Some(DiskCache::new(dir, disk_bytes)))
    }

    pub fn disk(&self) -> Option<&DiskCache> {
        self.disk.as_ref()
    }

    pub fn get(&self, key: Hash128) -> Option<Arc<Rgba8>> {
        self.get_at(self.generation(), key)
    }

    /// Changes when explicitly cleared; jobs captured before that clear cannot repopulate it.
    /// A retired cache reports `u64::MAX`, which no job's generation matches.
    pub fn generation(&self) -> u64 {
        self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).unwrap_or(u64::MAX)
    }

    pub fn get_at(&self, generation: u64, key: Hash128) -> Option<Arc<Rgba8>> {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return None;
        }
        if let Some(v) = self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Some(v.clone());
        }
        let img = Arc::new(self.disk.as_ref()?.get(key)?);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img.clone(), cost(&img));
        Some(img)
    }

    /// The size of the image kept under `key` (memory, else disk: read from its file's header), without
    /// loading it or changing what is kept.
    pub fn dims(&self, key: Hash128) -> Option<(usize, usize)> {
        if self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_none() {
            return None;
        }
        if let Some(v) = self.mem.lock().unwrap_or_else(|e| e.into_inner()).peek(&key) {
            return Some((v.width, v.height));
        }
        self.disk.as_ref()?.dims(key)
    }

    /// The size of the image kept under `key` where it lasts: on disk when the cache has a disk (a copy only
    /// in memory, whose deferred write may have been skipped, doesn't count), else in memory. Nothing is
    /// loaded or changed.
    pub fn stored_dims(&self, key: Hash128) -> Option<(usize, usize)> {
        match &self.disk {
            Some(d) if self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_some() => d.dims(key),
            Some(_) => None,
            None => self.dims(key),
        }
    }

    /// The memory LRU's copy of `key`, without looking on disk.
    pub fn get_memory(&self, key: Hash128) -> Option<Arc<Rgba8>> {
        if self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_none() {
            return None;
        }
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned()
    }

    /// Keep `img` in memory only (it is never written to disk): for pictures that are cheap
    /// enough to make again, such as a raw's decoded camera JPEG, but worth keeping for a revisit.
    pub fn put_memory(&self, key: Hash128, img: Arc<Rgba8>) {
        // (the guard is held through the insertion: a clear can't come between the look and the insertion)
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.is_none() {
            return;
        }
        let c = cost(&img);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img, c);
        drop(current);
    }

    /// [`Self::put_memory`] for a job that captured `generation`: nothing is kept once the cache
    /// was cleared (or retired) after that, so a job started before Discard Preview Cache can't
    /// put its picture back.
    pub fn put_memory_at(&self, generation: u64, key: Hash128, img: Arc<Rgba8>) {
        // (the guard is held through the insertion: a clear can't come between the look and the insertion)
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return;
        }
        let c = cost(&img);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img, c);
        drop(current);
    }

    pub fn put(&self, key: Hash128, img: Arc<Rgba8>) {
        let _ = self.put_at(self.generation(), key, img);
    }

    /// [`Self::put`] for a job of `generation`. Returns whether the image is kept where it lasts: `false` when
    /// the cache was cleared or retired since the job was made (nothing is kept; see [`Self::generation`] to
    /// tell), or when the disk cache could not write the file (the image is kept in memory all the same).
    pub fn put_at(&self, generation: u64, key: Hash128, img: Arc<Rgba8>) -> bool {
        self.put_owned(generation, None, key, img)
    }

    /// [`Self::put_at`] for a job made for the photo `owner`: refused (`false`, nothing kept) once that photo has
    /// left the library ([`Self::leave`]), so a render that was under way then doesn't bring back the files its
    /// leaving removed.
    pub fn put_for(&self, generation: u64, owner: u64, key: Hash128, img: Arc<Rgba8>) -> bool {
        self.put_owned(generation, Some(owner), key, img)
    }

    fn put_owned(&self, generation: u64, owner: Option<u64>, key: Hash128, img: Arc<Rgba8>) -> bool {
        // (the folder scans a write may need before it, outside the generation guard)
        if let Some(d) = &self.disk {
            d.know_size();
        }
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) || self.has_left(owner) {
            return false;
        }
        // (asked again as the file is written, under the lock the removal of a photo's files takes)
        let written = self.disk.as_ref().map(|d| d.write(key, &img, &|| self.has_left(owner)));
        if self.has_left(owner) {
            return false;
        }
        let c = cost(&img);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img, c);
        drop(current);
        match (&self.disk, written) {
            (Some(d), Some(Some(true))) => self.prune_disk(d, generation, key),
            (_, Some(None)) => false,
            _ => true,
        }
    }

    /// Write `img` to disk for a job of `generation`. The folder scans a write may need (counting the cache's size the
    /// first time, pruning it when it is over its budget) are done outside the generation guard, so that a clear or a
    /// retire from the interface thread doesn't wait for them; the write itself is done under it, so that it is all
    /// before a clear, or not done.
    #[cfg(not(target_arch = "wasm32"))]
    fn put_on_disk(&self, d: &DiskCache, generation: u64, owner: Option<u64>, key: Hash128, img: &Rgba8) {
        d.know_size();
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return;
        }
        // (refused once the photo the job was made for has left: `put_for`)
        let over = d.write(key, img, &|| self.has_left(owner)) == Some(true);
        drop(current);
        if over {
            self.prune_disk(d, generation, key);
        }
    }

    /// [`DiskCache::prune`] after a write of `generation` took the cache over its budget, outside the generation guard:
    /// given up once the cache is cleared or retired. Returns whether the picture under `key` is still kept.
    fn prune_disk(&self, d: &DiskCache, generation: u64, key: Hash128) -> bool {
        d.prune_until(&|| *self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner) != Some(generation));
        // (a picture bigger than the room pruning leaves goes too: it was not kept)
        d.holds(key)
    }

    /// Note that the photos `owners` left the library: writes of the jobs made for them are refused from now on
    /// ([`Self::put_for`], [`Self::put_deferred_for`]), until one comes back ([`Self::come_back`]) or the cache is
    /// cleared. Their files are removed after this ([`Self::after_writes`]): a write under way now is refused before its
    /// file has its name, or is on disk by then and goes too.
    pub fn leave(&self, owners: impl IntoIterator<Item = u64>) {
        self.left.lock().unwrap_or_else(|e| e.into_inner()).extend(owners);
    }

    /// Note that the photo `owner` is in the library again (an undo of its removal): its jobs write as before.
    pub fn come_back(&self, owner: u64) {
        let mut left = self.left.lock().unwrap_or_else(|e| e.into_inner());
        if !left.is_empty() {
            left.remove(&owner);
        }
    }

    /// Whether the photo `owner` left the library ([`Self::leave`]) and its jobs' writes are refused.
    pub fn photo_left(&self, owner: u64) -> bool {
        self.has_left(Some(owner))
    }

    fn has_left(&self, owner: Option<u64>) -> bool {
        owner.is_some_and(|o| {
            let left = self.left.lock().unwrap_or_else(|e| e.into_inner());
            !left.is_empty() && left.contains(&o)
        })
    }

    /// Like [`Self::put`], but the disk write (a JPEG encode) happens on a background thread, so
    /// the caller (a render about to hand its result to the screen) isn't held up.
    pub fn put_deferred(self: &Arc<Self>, key: Hash128, img: Arc<Rgba8>) {
        self.put_deferred_at(self.generation(), key, img);
    }

    pub fn put_deferred_at(self: &Arc<Self>, generation: u64, key: Hash128, img: Arc<Rgba8>) {
        self.put_deferred_owned(generation, None, key, img);
    }

    /// [`Self::put_deferred_at`] for a job made for the photo `owner`: refused, also by the writer thread when its
    /// turn comes, once that photo has left the library ([`Self::put_for`]).
    pub fn put_deferred_for(self: &Arc<Self>, generation: u64, owner: u64, key: Hash128, img: Arc<Rgba8>) {
        self.put_deferred_owned(generation, Some(owner), key, img);
    }

    fn put_deferred_owned(self: &Arc<Self>, generation: u64, owner: Option<u64>, key: Hash128, img: Arc<Rgba8>) {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) || self.has_left(owner) {
            return;
        }
        let c = cost(&img);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img.clone(), c);
        drop(current);
        let Some(d) = &self.disk else { return };
        #[cfg(target_arch = "wasm32")]
        {
            d.put_unless(key, &img, &|| self.has_left(owner));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = d;
            if self.queued.load(Ordering::Relaxed).saturating_add(c) > MAX_QUEUED_BYTES {
                log::debug!("preview cache: disk writes are behind; this one is skipped (the image stays in memory)");
                return;
            }
            let mut writer = self.writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if writer.is_none() {
                *writer = self.start_writer();
            }
            let Some(tx) = writer.as_ref() else { return };
            self.queued.fetch_add(c, Ordering::Relaxed);
            if tx.send(Job::Write(Write { generation, owner, key, img, cost: c })).is_err() {
                self.queued.fetch_sub(c, Ordering::Relaxed);
                *writer = None;
            }
        }
    }

    /// Run `work` on the disk cache after the deferred writes queued before it, on the writer thread (inline on
    /// wasm, which has no threads): for removing files nothing will ask for again (issue #4690), which a write still
    /// waiting in line would otherwise bring back, without holding up the caller. Nothing is done without a disk,
    /// or once the cache is [`Self::retire`]d (its folder may be another cache's by then).
    ///
    /// The writer looks at the generation before each piece of work, not here, and doesn't hold it while the work
    /// runs: a clear or retire doesn't wait for it, so work that goes on for a while asks [`Self::generation`] for
    /// itself whether the cache was retired meanwhile. Work may queue more work from the writer thread.
    pub fn after_writes(self: &Arc<Self>, work: DiskWork) {
        let Some(d) = &self.disk else { return };
        #[cfg(target_arch = "wasm32")]
        {
            // (one thread: nothing can retire the cache while the work runs, and the guard goes before it)
            let live = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_some();
            if live {
                work(d);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = d;
            let mut writer = self.writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if writer.is_none() {
                *writer = self.start_writer();
            }
            let Some(tx) = writer.as_ref() else { return };
            if tx.send(Job::Run(work)).is_err() {
                *writer = None;
            }
        }
    }

    /// Wait until what the writer thread was given before this call is done (deferred writes and
    /// [`Self::after_writes`] work), or `timeout` has passed. Returns whether it is done.
    pub fn flush(self: &Arc<Self>, timeout: std::time::Duration) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = timeout;
            true
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.disk.is_none() || self.writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_none() {
                return true;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            self.after_writes(Box::new(move |_| {
                let _ = tx.send(());
            }));
            rx.recv_timeout(timeout).is_ok()
        }
    }

    /// The thread that makes the deferred disk writes, one after another. It holds the cache weakly, so it ends
    /// once the cache is dropped (its queue's sender with it).
    #[cfg(not(target_arch = "wasm32"))]
    fn start_writer(self: &Arc<Self>) -> Option<std::sync::mpsc::Sender<Job>> {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let cache = Arc::downgrade(self);
        let queued = self.queued.clone();
        let spawned = std::thread::Builder::new().name("lc-preview-write".into()).spawn(move || {
            for job in rx {
                match job {
                    Job::Write(job) => {
                        if let Some(me) = cache.upgrade()
                            && let Some(d) = &me.disk
                        {
                            me.put_on_disk(d, job.generation, job.owner, job.key, &job.img);
                        }
                        queued.fetch_sub(job.cost, Ordering::Relaxed);
                    }
                    Job::Run(work) => {
                        if let Some(me) = cache.upgrade() {
                            // none once retired; and run without the generation held, so a clear or retire from the
                            // interface thread doesn't wait for the work (a turn of removals on a network drive)
                            let live = me.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_some();
                            if live && let Some(d) = &me.disk {
                                work(d);
                            }
                        }
                    }
                }
            }
        });
        if spawned.is_err() {
            log::warn!("preview cache: could not start the writer thread");
            return None;
        }
        Some(tx)
    }

    /// Drop everything (memory and disk). Does nothing once [`Self::retire`]d. Returns what became of the disk files
    /// ([`DiskCache::clear`]): `None` when they could not be deleted now (or this is retired), and files are left
    /// unless it is [`Swept::complete`]. Without a cache on disk there are none to leave.
    pub fn clear(&self) -> Option<Swept> {
        let mut generation = self.generation.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        // a retired cache no longer owns its directory (its replacement may)
        let g = generation.as_mut()?;
        // (never reaches u64::MAX, which stands for "retired")
        *g = g.wrapping_add(1) % u64::MAX;
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).clear();
        // (the jobs made before can't write any more: nothing to refuse)
        self.left.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.disk.as_ref().map_or(Some(Swept::default()), DiskCache::clear)
    }

    /// [`Self::clear`] without the wait: memory is dropped and the disk files count as gone at once
    /// ([`DiskCache::begin_clear`]), and deleting them is left to [`DiskCache::finish_clear`], on a background thread
    /// (issue #4689). Returns whether there are files left to delete. Does nothing once [`Self::retire`]d.
    pub fn begin_clear(&self) -> bool {
        let mut generation = self.generation.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(g) = generation.as_mut() else { return false };
        *g = g.wrapping_add(1) % u64::MAX;
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).clear();
        // (as in a clear: the jobs made before can't write any more, nothing to refuse)
        self.left.lock().unwrap_or_else(|e| e.into_inner()).clear();
        // (under the guard, like a clear: a write in progress is done before the mark is made, so it is caught by it)
        self.disk.as_ref().is_some_and(DiskCache::begin_clear)
    }

    /// Stop this cache object for good, leaving its disk files alone: called when another cache
    /// object replaces it (a library reopened or another one opened). Jobs still holding it then
    /// can neither read nor write through it, so a later clear of the replacement's directory
    /// (possibly the same one) can't be repopulated by them. Waits for writes in progress, like
    /// [`Self::clear`].
    pub fn retire(&self) {
        let mut generation = self.generation.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        *generation = None;
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Use tick ([`next_tick`]) of the least recently used image in memory.
    pub fn oldest_tick(&self) -> Option<u64> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).oldest_tick()
    }

    /// Drop the least recently used image from memory (it stays on disk); returns its bytes.
    pub fn evict_oldest(&self) -> Option<usize> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).pop_oldest()
    }

    /// Change the memory budget (bytes), evicting at once if needed.
    pub fn set_mem_budget(&self, bytes: usize) {
        let mut m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        m.set_budget(bytes);
        while m.cost() > bytes && m.len() > 1 {
            m.pop_oldest();
        }
    }

    /// (entries, bytes) held in memory.
    pub fn mem_usage(&self) -> (usize, usize) {
        let m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        (m.len(), m.cost())
    }
}

fn cost(img: &Rgba8) -> usize {
    img.width * img.height * 4 + 64
}

#[cfg(test)]
mod tests;
