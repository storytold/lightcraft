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
//!
//! Both do what they can and leave the rest: a removal stops when the cache is closed, and a file that can't be
//! removed stays. What a removal leaves is no photo's look, so a sweep takes it once it is unused for long enough; a
//! sweep that could not read or remove everything is not noted, so the next open sweeps again.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use lightcraft_catalog::{Op, Photo, PhotoId};
use lightcraft_preview::{Hash128, Hasher128, PreviewCache};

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

/// Which photos have which content key ([`content_key`]), by a hash of it, kept up to date from the photos the
/// catalog says each op changed ([`lightcraft_catalog::Catalog::photos_changed_since`]). A photo that changed or
/// left stays listed under the content it had until it is looked up: a look-up checks each photo it finds.
#[derive(Default)]
pub(crate) struct ContentIndex {
    /// The library and catalog revision it is up to date with (`None`: not built).
    at: Option<(u64, u64)>,
    with: HashMap<u128, Vec<PhotoId>>,
}

impl ContentIndex {
    fn hash(content: &str) -> u128 {
        Hasher128::new().str(content).finish().0
    }

    /// List `p` under its content now.
    fn add(&mut self, p: &Photo) {
        // (a photo's hash is its content key: hashed as it is, without a copy)
        let key = match &p.content_hash {
            Some(h) => Self::hash(h),
            None => Self::hash(&content_key(p)),
        };
        let ids = self.with.entry(key).or_default();
        if !ids.contains(&p.id) {
            ids.push(p.id);
        }
    }
}

/// How many keys a turn of [`remove_in_turns`] removes before the writes that came meanwhile go first (and a
/// retired cache is noticed: on a network drive each removal is a round trip).
const REMOVE_TURN: usize = 64;

/// A key to remove ([`remove_in_turns`]) and the photo (by its id) it was a picture of: sorted by key, a picture of
/// more than one of the photos once for each.
type Dead = (Hash128, u64);

/// How far a removal ([`remove_in_turns`]) has come: `files` went in the turns before, of `photos` photos.
struct Removed {
    files: usize,
    photos: usize,
    /// Tests: held until the last turn has run, or the removal stopped (`Session::removals`).
    #[cfg(test)]
    _under_way: Arc<()>,
}

/// Remove the last [`REMOVE_TURN`] of `keys` from `disk` now, and the rest in turns after the writes queued
/// meanwhile: the writer thread also saves new thumbnails, and deleting a large folder is many thousands of
/// removals (each a round trip on a network drive), which must not keep those waiting. Only files dated before
/// `before`, when the photos left, go ([`lightcraft_preview::DiskCache::remove`]): one written since is somebody's
/// again. A picture of a photo that came back meanwhile (an undo) stays.
fn remove_in_turns(
    disk: &lightcraft_preview::DiskCache,
    cache: Weak<PreviewCache>,
    mut keys: Vec<Dead>,
    before: std::time::SystemTime,
    mut done: Removed,
) {
    // (the work doesn't hold the cache: one retired since, whose folder may be another cache's by now, is left alone)
    let Some(c) = cache.upgrade().filter(|c| c.generation() != u64::MAX) else { return };
    // (the turn's keys are taken off the end: the rest stays where it is, not copied for each turn. A key's photos
    // are all in the one turn)
    let mut at = keys.len().saturating_sub(REMOVE_TURN);
    while at > 0 && keys[at - 1].0 == keys[at].0 {
        at -= 1;
    }
    let turn = keys.split_off(at);
    let dead: Vec<Hash128> =
        turn.chunk_by(|a, b| a.0 == b.0).filter(|of| of.iter().all(|(_, photo)| c.photo_left(*photo))).map(|of| of[0].0).collect();
    drop(c);
    done.files += disk.remove(&dead, before);
    if keys.is_empty() {
        log::debug!("thumbnail cache: {} files of {} photos that left the library removed", done.files, done.photos);
        return;
    }
    if let Some(c) = cache.upgrade() {
        c.after_writes(Box::new(move |disk| remove_in_turns(disk, cache, keys, before, done)));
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
                        self.possible_salts(p, &mut out);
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
        let mut staying: Vec<(Arc<Photo>, KeySalts)> = Vec::new();
        for p in self.photos_with_content(&contents) {
            self.possible_salts(&p, &mut staying);
        }
        let done = Removed {
            files: 0,
            photos: gone.iter().map(|(p, _)| p.id).collect::<HashSet<_>>().len(),
            #[cfg(test)]
            _under_way: self.removals.clone(),
        };
        let cache = self.media.rendered.clone();
        // (before the removal is queued: a render of one of them under way now writes before the removal looks, or
        // not at all; so what is written after `before` is somebody else's)
        cache.leave(gone.iter().map(|(p, _)| p.id.0));
        let before = std::time::SystemTime::now();
        let weak = Arc::downgrade(&cache);
        cache.after_writes(Box::new(move |disk| {
            let mut kept = Vec::new();
            keys_of(&staying, &mut kept);
            let kept = sorted(kept);
            let mut dead: Vec<Dead> = Vec::new();
            let mut keys = Vec::new();
            for (p, salts) in &gone {
                keys.clear();
                disk_keys(p, *salts, &mut keys);
                dead.extend(keys.iter().filter(|k| kept.binary_search(&k.0).is_err()).map(|k| (*k, p.id.0)));
            }
            dead.sort_unstable_by_key(|(k, photo)| (k.0, *photo));
            dead.dedup();
            remove_in_turns(disk, weak, dead, before, done);
        }));
    }

    /// The photos of the library whose content key ([`content_key`]) is one of `contents`, by [`ContentIndex`]: a
    /// look-up for each photo the ops since the last time changed, not a pass over the library (which a removal
    /// would make on the calling thread each time).
    fn photos_with_content(&mut self, contents: &HashSet<String>) -> Vec<Arc<Photo>> {
        let at = (self.library_generation, self.catalog.revision);
        let ix = &mut self.content_index;
        let changed = ix
            .at
            .filter(|(library, _)| *library == at.0)
            .and_then(|(_, revision)| self.catalog.photos_changed_since(revision, lightcraft_catalog::Aspects::ALL));
        match changed {
            Some(ids) => {
                for id in ids {
                    if let Some(p) = self.catalog.photo(id) {
                        ix.add(p);
                    }
                }
            }
            // (not built yet, another library, or too much changed since: built again)
            None => {
                ix.with.clear();
                for p in self.catalog.photos() {
                    ix.add(p);
                }
            }
        }
        ix.at = Some(at);
        let mut out = Vec::new();
        for key in contents {
            let Some(ids) = ix.with.get_mut(&ContentIndex::hash(key)) else { continue };
            // (what left or changed since is still listed: it goes now)
            ids.retain(|id| self.catalog.photo(*id).is_some_and(|p| content_key(p) == *key));
            out.extend(ids.iter().filter_map(|id| self.catalog.photo(*id)).cloned());
        }
        out
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// The cache's sweep, when it is due ([`lightcraft_preview::DiskCache::sweep_due`]): what it needs from the
    /// session, taken now (each photo and what its keys take from the session; an `Arc` and a few lookups each).
    pub(crate) fn sweep_input(&mut self) -> Option<Vec<(Arc<Photo>, KeySalts)>> {
        if !self.media.rendered.disk()?.sweep_due(SWEEP_EVERY) {
            return None;
        }
        Some(self.sweep_photos())
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Every photo of the library with what its cache keys may take from the session ([`Self::possible_salts`]):
    /// what [`sweep`] keeps. The denoise and AI Defringe models in use are looked up first: when a library has just
    /// opened, nothing has asked for them yet.
    pub(crate) fn sweep_photos(&mut self) -> Vec<(Arc<Photo>, KeySalts)> {
        self.denoise_refresh_active(false);
        self.aidefringe_refresh(false);
        let mut out = Vec::with_capacity(self.catalog.len());
        for p in self.catalog.photos() {
            self.possible_salts(p, &mut out);
        }
        out
    }

    /// Push `p` with each [`KeySalts`] its cached pictures may be under. That is what its renders take from the
    /// session now ([`Self::key_salts`]), and with Denoise or AI Defringe on for it, also without and with its
    /// denoised picture and correction. Which of these a picture was made with depends on what was in memory when
    /// it was made, and what is in memory now may be less than that: when a library opens, its denoised pictures
    /// are indexed only at the next frame, and a correction is read from disk only when it is rendered.
    fn possible_salts(&self, p: &Arc<Photo>, out: &mut Vec<(Arc<Photo>, KeySalts)>) {
        let now = self.key_salts(p);
        // (each with the salt in use now first, and no repeats)
        let either = |in_use: u64, made: Option<u64>| -> ([u64; 3], usize) {
            let mut v = [in_use, 0, 0];
            let mut n = 1;
            for s in made.map(|m| [0, m]).into_iter().flatten() {
                if !v[..n].contains(&s) {
                    v[n] = s;
                    n += 1;
                }
            }
            (v, n)
        };
        let (denoise, nd) = either(self.media.denoise_salt(p.id, &p.develop), self.denoise_salt_once_made(p));
        let (defringe, na) = either(self.aidefringe_salt(p), self.aidefringe_salt_once_made(p));
        for d in &denoise[..nd] {
            for a in &defringe[..na] {
                out.push((p.clone(), KeySalts { salt: crate::media::salt_of(*d, *a), ..now }));
            }
        }
    }
}

// (the web build keeps no cache on disk to sweep)
#[cfg(not(target_arch = "wasm32"))]
/// Sweep `disk` for the files nothing uses ([`lightcraft_preview::DiskCache::sweep`]), keeping every picture of
/// `photos`' current looks and what `keep` says. `stopped` may wait and says whether to give up;
/// `progress` is told (done, of). Marks the cache swept when it went through all of it and could read and remove
/// all it had to.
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
    // (a folder that could not be read, or a file that could not be removed, is swept at the next open, not a week
    // later; and a pass that kept files unused for longer than the weekly sweep would, Remove Unused in a library
    // open for weeks, is not one)
    if swept.unread == 0 && swept.failed == 0 && keep.weekly {
        disk.mark_swept();
    }
    log::info!(
        "thumbnail cache: swept in {:.1} s ({:.2} s for the keys of {n} looks): {} unused files removed, {:.1} MB{}",
        t0.elapsed().as_secs_f64(),
        keyed.as_secs_f64(),
        swept.files,
        swept.bytes as f64 / (1 << 20) as f64,
        if swept.unread == 0 && swept.failed == 0 {
            String::new()
        } else {
            format!("; {} folders or files could not be read and {} files not removed, swept again at the next open", swept.unread, swept.failed)
        },
    );
    Some(swept)
}
