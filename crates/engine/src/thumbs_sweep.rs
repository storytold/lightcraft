//! Cached pictures that nothing will ask for again leave the library's thumbnail cache (issue #4690).
//!
//! The cache names a file after what it shows (`media::disk_keys`), not after a photo, so it can't tell by itself
//! which files are still somebody's. Two things keep it from filling up with files nobody uses, both away from the
//! interface thread and without rendering anything again:
//!
//! - **A photo that leaves the library** (Delete Permanently, Empty Recently Deleted, an undone import…, whatever
//!   commits its removal) has its pictures removed at once, on the cache's writer thread after
//!   the writes already queued ([`Session::leaving`], [`Session::drop_cached_files`]). A picture that a photo still
//!   in the library has too (a virtual copy or a duplicate with the same look) stays. That is a handful of removals
//!   by name per photo: no listing.
//! - **The sweep** goes through the whole cache in the background, at most once every [`SWEEP_EVERY`] when a library
//!   opens, and at the first open after the renderer's version changed ([`sweep_note`]). It removes the files that no
//!   photo's current look is under and that were not used for [`UNUSED_FOR`]: earlier looks of edited photos, photos
//!   that left before this was done, and every file of an earlier renderer (issue #3961). What is not any photo's
//!   current look but was used lately (a preset browser's thumbnails, face tiles, a look one may go back to) stays.
//!   It has a row in the activity stack that can stop it, waits while the photo on screen is being made
//!   (`prep::wait_for_foreground`), and goes one shard folder at a time.

use std::collections::HashSet;
use std::sync::{Arc, Weak};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use lightcraft_catalog::{Op, Photo};
use lightcraft_preview::{Hash128, PreviewCache};

use crate::Session;
use crate::media::{KeySalts, RENDER_CACHE_VERSION, content_key, disk_keys};

#[cfg(not(target_arch = "wasm32"))]
/// How long a cache file that is no photo's current look is kept after it was last used.
pub(crate) const UNUSED_FOR: Duration = Duration::from_secs(30 * 24 * 3600);

#[cfg(not(target_arch = "wasm32"))]
/// What a sweep keeps besides the pictures of the photos' current looks: the files used since `since`, a fixed time
/// (a pass that waits for the photo on screen for a long while doesn't take more). `weekly`: it keeps no more than
/// the weekly sweep, so it counts as that sweep.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Keep {
    pub(crate) since: std::time::SystemTime,
    pub(crate) weekly: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Keep {
    /// The weekly sweep's: anything used within [`UNUSED_FOR`] of now.
    pub(crate) fn weekly() -> Keep {
        Keep { since: std::time::SystemTime::now().checked_sub(UNUSED_FOR).unwrap_or(std::time::UNIX_EPOCH), weekly: true }
    }

    /// Anything used since `since`: as the weekly sweep when that is no earlier than the weekly sweep's (Remove
    /// Unused in a library open for more than a month is not).
    pub(crate) fn since(since: std::time::SystemTime) -> Keep {
        Keep { since, weekly: since >= Keep::weekly().since }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// How often the cache is swept (at the next library open after that long).
pub(crate) const SWEEP_EVERY: Duration = Duration::from_secs(7 * 24 * 3600);

/// What a sweep notes in the cache folder: a renderer of another version makes every file of before unused, so a
/// change of it makes the next open sweep.
pub(crate) fn sweep_note() -> String {
    format!("render {RENDER_CACHE_VERSION}\n")
}

/// The photos an op takes out of the library, as they are before it: what their cached pictures are keyed by.
pub(crate) struct Leaving(Vec<(Arc<Photo>, KeySalts)>);

/// Push the keys of every `(photo, salts)` onto `out`.
fn keys_of<'a>(photos: impl IntoIterator<Item = &'a (Arc<Photo>, KeySalts)>, out: &mut Vec<Hash128>) {
    for (p, s) in photos {
        disk_keys(p, *s, out);
    }
}

/// `keys` as a sorted list without repeats (looked up with a binary search: a quarter of the memory of a set, which
/// matters for the keys of a whole library).
fn sorted(keys: Vec<Hash128>) -> Vec<u128> {
    let mut v: Vec<u128> = keys.into_iter().map(|k| k.0).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// How many keys a turn of [`remove_in_turns`] removes before the writes that came meanwhile go first.
const REMOVE_TURN: usize = 256;

/// Remove the first [`REMOVE_TURN`] of `keys` from `disk` now, and the rest in turns after the writes queued
/// meanwhile: the writer thread also saves new thumbnails, and deleting a large folder is many thousands of
/// removals (each a round trip on a network drive), which must not keep those waiting. `removed` files went in the
/// turns before, of `photos` photos.
fn remove_in_turns(disk: &lightcraft_preview::DiskCache, cache: Weak<PreviewCache>, mut keys: Vec<Hash128>, removed: usize, photos: usize) {
    let rest = keys.split_off(keys.len().min(REMOVE_TURN));
    let removed = removed + disk.remove(&keys);
    if rest.is_empty() {
        log::debug!("thumbnail cache: {removed} files of {photos} photos that left the library removed");
        return;
    }
    if let Some(c) = cache.upgrade() {
        c.after_writes(Box::new(move |disk| remove_in_turns(disk, cache, rest, removed, photos)));
    }
}

impl Session {
    /// The photos `op` removes from the library (`Op::RemovePhoto`, in batches too), taken before it is applied, when
    /// the library keeps a cache on disk. `None`: it removes none.
    pub(crate) fn leaving(&self, op: &Op) -> Option<Leaving> {
        self.media.rendered.disk()?;
        let mut out = Vec::new();
        let mut pending = vec![op];
        while let Some(op) = pending.pop() {
            match op {
                Op::RemovePhoto { id } => {
                    if let Some(p) = self.catalog.photo(*id) {
                        out.push((p.clone(), self.key_salts(p)));
                    }
                }
                Op::Batch { ops } => pending.extend(ops),
                _ => {}
            }
        }
        (!out.is_empty()).then_some(Leaving(out))
    }

    /// Remove the cached pictures of the photos that left (taken by [`Self::leaving`] before the op was applied):
    /// those not in the library now (a batch may add one back, as a repair does), and only the pictures no photo
    /// still in it has too. The keys are worked out and the files removed on the cache's writer thread, a
    /// [`REMOVE_TURN`] at a time ([`remove_in_turns`]).
    pub(crate) fn drop_cached_files(&mut self, leaving: Leaving) {
        let gone: Vec<(Arc<Photo>, KeySalts)> = leaving.0.into_iter().filter(|(p, _)| self.catalog.photo(p.id).is_none()).collect();
        if gone.is_empty() {
            return;
        }
        // (a picture is named after the photo's content and look, not its id: another photo with the same content
        // can have the same one)
        let contents: HashSet<String> = gone.iter().map(|(p, _)| content_key(p)).collect();
        let staying: Vec<(Arc<Photo>, KeySalts)> =
            self.catalog.photos().filter(|p| contents.contains(&content_key(p))).map(|p| (p.clone(), self.key_salts(p))).collect();
        let cache = self.media.rendered.clone();
        let weak = Arc::downgrade(&cache);
        cache.after_writes(Box::new(move |disk| {
            let mut kept = Vec::new();
            keys_of(&staying, &mut kept);
            let kept = sorted(kept);
            let mut dead = Vec::new();
            keys_of(&gone, &mut dead);
            let dead: Vec<Hash128> = sorted(dead).into_iter().filter(|k| kept.binary_search(k).is_err()).map(Hash128).collect();
            remove_in_turns(disk, weak, dead, 0, gone.len());
        }));
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// The cache's sweep, when it is due ([`lightcraft_preview::DiskCache::sweep_due`]): what it needs from the
    /// session, taken now (each photo and what its keys take from the session; an `Arc` and a few lookups each).
    pub(crate) fn sweep_input(&self) -> Option<Vec<(Arc<Photo>, KeySalts)>> {
        if !self.media.rendered.disk()?.sweep_due(SWEEP_EVERY) {
            return None;
        }
        Some(self.sweep_photos())
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Every photo of the library with what its cache keys take from the session: what [`sweep`] keeps.
    pub(crate) fn sweep_photos(&self) -> Vec<(Arc<Photo>, KeySalts)> {
        self.catalog.photos().map(|p| (p.clone(), self.key_salts(p))).collect()
    }
}

// (the web build keeps no cache on disk to sweep)
#[cfg(not(target_arch = "wasm32"))]
/// Sweep `disk` for the files nothing uses ([`lightcraft_preview::DiskCache::sweep`]), keeping every picture of
/// `photos`' current looks and what `keep` says. `stopped` may wait and says whether to give up;
/// `progress` is told (done, of). Marks the cache swept when it went through all of it and could read all of it.
/// `None`: given up.
pub(crate) fn sweep(
    disk: &lightcraft_preview::DiskCache,
    photos: Vec<(Arc<Photo>, KeySalts)>,
    keep: Keep,
    stopped: &dyn Fn() -> bool,
    progress: &dyn Fn(usize, usize),
) -> Option<lightcraft_preview::Swept> {
    let t0 = web_time::Instant::now();
    let mut keys = Vec::with_capacity(photos.len().saturating_mul(10));
    for (i, chunk) in photos.chunks(1024).enumerate() {
        if i > 0 && stopped() {
            return None;
        }
        keys_of(chunk, &mut keys);
    }
    let n = photos.len();
    drop(photos);
    let live = sorted(keys);
    let keyed = t0.elapsed();
    let swept = disk.sweep(&|k| live.binary_search(&k).is_ok(), keep.since, stopped, progress)?;
    // (a folder that could not be read is swept at the next open, not a week later; and a pass that kept files
    // unused for longer than the weekly sweep would, Remove Unused in a library open for weeks, is not one)
    if swept.unread == 0 && keep.weekly {
        disk.mark_swept();
    }
    log::info!(
        "thumbnail cache: swept in {:.1} s ({:.2} s for the keys of {n} photos): {} unused files removed, {:.1} MB{}",
        t0.elapsed().as_secs_f64(),
        keyed.as_secs_f64(),
        swept.files,
        swept.bytes as f64 / (1 << 20) as f64,
        if swept.unread == 0 {
            String::new()
        } else {
            format!("; {} folders or files could not be read, swept again at the next open", swept.unread)
        },
    );
    Some(swept)
}
