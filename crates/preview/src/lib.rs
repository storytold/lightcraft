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

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

pub use disk::{DiskCache, WriteGate, decode_jpeg, encode_jpeg, jpeg_dims};
pub use hash::{Hash128, Hasher128, hash_bytes};
use lightcraft_raster::Rgba8;
pub use lru::{Lru, next_tick};
pub use pool::{JobPool, Wake};

/// Images that deferred disk writes ([`PreviewCache::put_deferred`]) may hold waiting for the writer, in bytes. A
/// write that would go past it is skipped (the image stays in memory; a later render writes it), so renders that
/// arrive faster than the disk takes them can't pile up threads and memory (issue #1522).
#[cfg(not(target_arch = "wasm32"))]
const MAX_QUEUED_BYTES: usize = 128 << 20;

/// A deferred disk write waiting for the cache's writer thread.
#[cfg(not(target_arch = "wasm32"))]
struct Write {
    generation: u64,
    key: Hash128,
    img: Arc<Rgba8>,
    cost: usize,
    /// Its place among the reads and writes under way ([`UnderWay`]).
    place: u64,
}

/// The reads of files and the writes under way (a deferred one from the moment it is asked for), and the keys
/// [`PreviewCache::remove_at`] dropped meanwhile, each with the place of the next one to start at that moment: what
/// started before that must not bring the image back.
#[derive(Default)]
struct UnderWay {
    next: u64,
    running: usize,
    removed: std::collections::HashMap<Hash128, u64>,
}

/// Rendered-thumbnail cache: memory LRU over an optional disk cache.
pub struct PreviewCache {
    /// Current generation; `None` once [`Self::retire`]d (nothing is read or written any more).
    generation: RwLock<Option<u64>>,
    mem: Mutex<Lru<Hash128, Arc<Rgba8>>>,
    disk: Option<DiskCache>,
    /// The writer thread's queue (started with the first deferred write), and the bytes waiting in it.
    #[cfg(not(target_arch = "wasm32"))]
    writer: Mutex<Option<std::sync::mpsc::Sender<Write>>>,
    queued: Arc<AtomicUsize>,
    under_way: Mutex<UnderWay>,
    /// Tests: called between the file's part of a read or write and the memory's.
    #[cfg(test)]
    between: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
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
            under_way: Mutex::default(),
            #[cfg(test)]
            between: std::sync::OnceLock::new(),
        }
    }

    /// A read or write starts: its place, for [`Self::removed_since`]. [`Self::end`] once it is over.
    fn begin(&self) -> u64 {
        let mut u = self.under_way.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let place = u.next;
        u.next = place.wrapping_add(1);
        u.running = u.running.saturating_add(1);
        place
    }

    fn end(&self) {
        let mut u = self.under_way.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        u.running = u.running.saturating_sub(1);
        if u.running == 0 {
            u.removed.clear();
        }
    }

    /// Run `put`, whose writes ([`Self::put_since`] and the like) count as under way from now on, by the place it is given:
    /// what [`Self::remove_at`] drops before one of them begins, it doesn't bring back either.
    pub fn announced<T>(&self, put: impl FnOnce(u64) -> T) -> T {
        let since = self.begin();
        let done = put(since);
        self.end();
        done
    }

    /// Whether `key` was dropped after the read or write at `place` started.
    fn removed_since(&self, place: u64, key: Hash128) -> bool {
        self.under_way.lock().unwrap_or_else(std::sync::PoisonError::into_inner).removed.get(&key).is_some_and(|&next| place < next)
    }

    /// Keep `img` in memory, unless `key` was dropped since `place`: then `false`. (A removal notes the key before it
    /// clears memory, and this looks with memory locked: the image is either not kept or cleared by it.)
    fn keep_since(&self, place: u64, key: Hash128, img: Arc<Rgba8>) -> bool {
        #[cfg(test)]
        if let Some(between) = self.between.get() {
            between();
        }
        let c = cost(&img);
        let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let keep = !self.removed_since(place, key);
        if keep {
            mem.insert(key, img, c);
        }
        keep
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
        let disk = self.disk.as_ref()?;
        let place = self.begin();
        // (dropped while its file was read: a miss)
        let img = disk.get(key).map(Arc::new).filter(|img| self.keep_since(place, key, img.clone()));
        self.end();
        img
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

    /// Drop the memory LRU's copy of `key` for a job that captured `generation` (see [`Self::put_memory_since`]); one on
    /// disk stays.
    pub fn forget_memory_at(&self, generation: u64, key: Hash128) {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current == Some(generation) {
            self.mem.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
        }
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
    /// put its picture back; nor when the image was dropped since the write was [`Self::announced`].
    pub fn put_memory_since(&self, since: u64, generation: u64, key: Hash128, img: Arc<Rgba8>) {
        // (the guard is held through the insertion: a clear can't come between the look and the insertion)
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return;
        }
        self.keep_since(since, key, img);
        drop(current);
    }

    pub fn put(&self, key: Hash128, img: Arc<Rgba8>) {
        let _ = self.put_at(self.generation(), key, img);
    }

    /// [`Self::put`] for a job of `generation`. Returns whether the image is kept where it lasts: `false` when
    /// the cache was cleared or retired since the job was made (nothing is kept; see [`Self::generation`] to
    /// tell), when the image was dropped while it was written ([`Self::remove_at`]; nothing is kept either), or when
    /// the disk cache could not write the file (the image is kept in memory all the same).
    pub fn put_at(&self, generation: u64, key: Hash128, img: Arc<Rgba8>) -> bool {
        self.announced(|since| self.put_since(since, generation, key, img))
    }

    /// [`Self::put_at`], for a write that was [`Self::announced`].
    pub fn put_since(&self, since: u64, generation: u64, key: Hash128, img: Arc<Rgba8>) -> bool {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return false;
        }
        // (dropped after its file is in place, the file goes with it)
        let written = self.disk.as_ref().is_none_or(|d| d.put_unless(key, &img, || self.removed_since(since, key)));
        let kept = self.keep_since(since, key, img);
        written && kept
    }

    /// Drop the image kept under `key`, in memory and on disk, and what a read or write of it under way would keep: a
    /// job of `generation` found that it is another file's.
    pub fn remove_at(&self, generation: u64, key: Hash128) {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return;
        }
        let note = || {
            let mut u = self.under_way.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if u.running > 0 {
                let next = u.next;
                u.removed.insert(key, next);
            }
        };
        // Noted once the file is gone, so that whatever starts later can't have read it, but before another write can
        // put one in its place, and before memory is cleared: a read or write under way looks at the note, with memory
        // locked, before it keeps its image there.
        match &self.disk {
            Some(d) => d.remove_and(key, note),
            None => note(),
        }
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
    }

    /// Like [`Self::put`], but the disk write (a JPEG encode) happens on a background thread, so
    /// the caller (a render about to hand its result to the screen) isn't held up.
    pub fn put_deferred(self: &Arc<Self>, key: Hash128, img: Arc<Rgba8>) {
        self.put_deferred_at(self.generation(), key, img);
    }

    pub fn put_deferred_at(self: &Arc<Self>, generation: u64, key: Hash128, img: Arc<Rgba8>) {
        self.announced(|since| self.put_deferred_since(since, generation, key, img));
    }

    /// [`Self::put_deferred_at`], for a write that was [`Self::announced`].
    pub fn put_deferred_since(self: &Arc<Self>, since: u64, generation: u64, key: Hash128, img: Arc<Rgba8>) {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return;
        }
        let c = cost(&img);
        // (under way until its file is written, also after the announced call, and before memory has the image: a removal
        // that clears it there stops the write too)
        self.begin();
        let kept = self.keep_since(since, key, img.clone());
        drop(current);
        let Some(d) = self.disk.as_ref().filter(|_| kept) else {
            self.end();
            return;
        };
        #[cfg(target_arch = "wasm32")]
        {
            d.put_unless(key, &img, || self.removed_since(since, key));
            self.end();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = d;
            if self.queued.load(Ordering::Relaxed).saturating_add(c) > MAX_QUEUED_BYTES {
                log::debug!("preview cache: disk writes are behind; this one is skipped (the image stays in memory)");
                self.end();
                return;
            }
            let mut writer = self.writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if writer.is_none() {
                *writer = self.start_writer();
            }
            let Some(tx) = writer.as_ref() else {
                self.end();
                return;
            };
            self.queued.fetch_add(c, Ordering::Relaxed);
            if tx.send(Write { generation, key, img, cost: c, place: since }).is_err() {
                self.queued.fetch_sub(c, Ordering::Relaxed);
                self.end();
                *writer = None;
            }
        }
    }

    /// The thread that makes the deferred disk writes, one after another. It holds the cache weakly, so it ends
    /// once the cache is dropped (its queue's sender with it).
    #[cfg(not(target_arch = "wasm32"))]
    fn start_writer(self: &Arc<Self>) -> Option<std::sync::mpsc::Sender<Write>> {
        let (tx, rx) = std::sync::mpsc::channel::<Write>();
        let cache = Arc::downgrade(self);
        let queued = self.queued.clone();
        let spawned = std::thread::Builder::new().name("lc-preview-write".into()).spawn(move || {
            for job in rx {
                if let Some(me) = cache.upgrade() {
                    let current = me.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *current == Some(job.generation)
                        && let Some(d) = &me.disk
                    {
                        let gone = || me.removed_since(job.place, job.key);
                        if !gone() {
                            d.put_unless(job.key, &job.img, gone);
                        }
                    }
                    me.end();
                }
                queued.fetch_sub(job.cost, Ordering::Relaxed);
            }
        });
        if spawned.is_err() {
            log::warn!("preview cache: could not start the writer thread");
            return None;
        }
        Some(tx)
    }

    /// Drop everything (memory and disk). Does nothing once [`Self::retire`]d.
    pub fn clear(&self) {
        let mut generation = self.generation.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        // a retired cache no longer owns its directory (its replacement may)
        let Some(g) = generation.as_mut() else { return };
        // (never reaches u64::MAX, which stands for "retired")
        *g = g.wrapping_add(1) % u64::MAX;
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(d) = &self.disk {
            d.clear();
        }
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
