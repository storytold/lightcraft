//! Looking after the thumbnail cache by hand (issue #4689): how big it is, removing the files nothing uses now, and
//! clearing it without holding anything up. Settings ▸ Performance ▸ Preview cache shows it; the commands are
//! `library.previewCacheInfo`, `library.prunePreviews` and `library.clearPreviews`.
//!
//! - **The count** lists the whole cache folder (a big library's is hundreds of thousands of files, longer on a
//!   network drive), so it runs on a thread of its own, and what it found is kept for [`COUNT_KEPT`]: asking again
//!   meanwhile costs nothing.
//! - **Remove unused** is the weekly sweep of issue #4690 ([`crate::thumbs_sweep`]) asked for now, keeping less: every
//!   photo's current thumbnails and previews, and what was read or written since the library opened (with
//!   [`KEPT_MARGIN`] to spare for a network drive's clock). Anything else goes, also when it was used last week (a
//!   preset browser's thumbnails, face tiles): those are made again when they are next shown.
//! - **Clear** drops every picture at once ([`lightcraft_preview::PreviewCache::begin_clear`]): from then on every
//!   cache file dated up to the clear counts as gone, while new thumbnails are written as usual, and the old files are
//!   deleted on a thread of its own. Renders started before the clear keep nothing (the cache's generation), and a
//!   preview build is started again in the background for the photos in view. A clear the app quit in the middle of
//!   is finished at the next open.
//!
//! Remove unused and the deleting of a clear each have a row in the activity stack that can stop them, give way to
//! the photo on screen (`prep::wait_for_foreground`), and go one shard folder at a time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use lightcraft_preview::Counted;
use serde_json::{Value, json};

use crate::cmd::bad;
use crate::{Result, Session};

/// How long a count of the cache is kept before the next look counts again.
#[cfg(not(target_arch = "wasm32"))]
const COUNT_KEPT: Duration = Duration::from_secs(30);

/// How much earlier than the library's opening Remove unused keeps files from: a network drive dates files by the
/// server's clock, which may be ahead of or behind this computer's.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const KEPT_MARGIN: Duration = Duration::from_secs(3600);

/// What is known of the cache's size, and what is running on it by hand.
#[derive(Default)]
pub(crate) struct CacheState {
    /// The last count, and when it was made.
    counted: Option<(Counted, web_time::Instant)>,
    /// The last count could not read all of the cache: how many folders or entries, and when. What it counted is not
    /// kept: [`Self::counted`] is still that of the last whole count, if there was one.
    uncounted: Option<(usize, web_time::Instant)>,
    /// A count runs.
    counting: bool,
    /// Moves on whenever the files change by hand (a removal ended, a clear): a count begun before is not kept.
    revision: u64,
    /// Remove unused or a clear's deleting runs (by its activity kind's label), with the flag that stops it.
    job: Option<(&'static str, Arc<AtomicBool>)>,
    /// The last such job that ended left part of the cache: which, and the folders or files it could not read and
    /// could not remove. Shown in Settings until the next job starts. `"clearNow"`: a clear that deleted the files
    /// itself, whose files left can still be read (a `"clear"`'s count as gone until they can be deleted).
    left: Option<(&'static str, usize, usize)>,
}

/// [`CacheState`], shared with the threads that count or remove, and told when a count ends.
#[derive(Default)]
pub(crate) struct CacheShared {
    state: Mutex<CacheState>,
    /// Told whenever a count ends ([`CacheState::counting`] is false again): `library.previewCacheInfo {wait}` waits
    /// for one running on another thread.
    count_ended: std::sync::Condvar,
}

pub(crate) type SharedCacheState = Arc<CacheShared>;

fn lock(state: &SharedCacheState) -> std::sync::MutexGuard<'_, CacheState> {
    state.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Tests: a count begins (on a thread the test runs); returns its revision, for [`count_ended`].
#[cfg(test)]
pub(crate) fn count_begun(state: &SharedCacheState) -> u64 {
    let mut s = lock(state);
    s.counting = true;
    s.revision
}

/// A count begun at `revision` ended with `counted` ([`keep_count`]): whoever waits for it is told.
pub(crate) fn count_ended(state: &SharedCacheState, revision: u64, counted: Option<Counted>) {
    keep_count(&mut lock(state), revision, counted);
    state.count_ended.notify_all();
}

/// Forget the last count, so the next look counts again (after files went, or a clear).
fn recount(state: &SharedCacheState) {
    forget_count(&mut lock(state));
}

/// [`recount`], with the state already locked: a count running now is not kept either.
fn forget_count(s: &mut CacheState) {
    s.counted = None;
    s.uncounted = None;
    s.revision = s.revision.wrapping_add(1);
}

/// Keep `counted`, made by a count begun at `revision`: not when the files changed by hand since (a count that
/// listed the folder before a clear would be taken for one made after it), nor when it could not read all of the cache
/// (it would look smaller than it is, or empty): that is noted, and the whole count before it stays.
fn keep_count(s: &mut CacheState, revision: u64, counted: Option<Counted>) {
    s.counting = false;
    if let Some(c) = counted
        && s.revision == revision
    {
        let now = web_time::Instant::now();
        s.uncounted = (c.unread > 0).then_some((c.unread, now));
        if c.unread == 0 {
            s.counted = Some((c, now));
        }
    }
}

impl Session {
    /// What `library.previewCacheInfo` reports: the cache's files and bytes as last counted (`null` until counted),
    /// whether a count, a removal or a clear runs, and where the cache is. A count older than [`COUNT_KEPT`], or none,
    /// is started on a thread of its own (or made here with `wait`, after waiting for one running on another thread).
    /// `uncounted`: how many folders or files the last count could not read, when it could not read all (the files and
    /// bytes are those of the last whole count then, or `null`). Without a cache on disk: `{disk: false}`.
    pub fn preview_cache_info(&self, wait: bool) -> Value {
        let cache = self.media.rendered.clone();
        let Some(disk) = cache.disk() else { return json!({"disk": false}) };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let state = self.cache_state.clone();
            let due = {
                let mut s = lock(&state);
                // (`wait` counts before it returns: a count running elsewhere is waited for, then kept or made again)
                while wait && s.counting {
                    s = state.count_ended.wait(s).unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                // (one that could not read everything is not tried again before that either)
                let old = |at: web_time::Instant| at.elapsed() >= COUNT_KEPT;
                let due = !s.counting && s.counted.is_none_or(|(_, at)| old(at)) && s.uncounted.is_none_or(|(_, at)| old(at));
                s.counting |= due;
                due.then_some(s.revision)
            };
            if let Some(revision) = due {
                let count = move |cache: &lightcraft_preview::PreviewCache, state: &SharedCacheState| {
                    // (given up when the library is closed or another is opened: its cache is retired then)
                    let counted = cache.disk().and_then(|d| d.count(&|| cache.generation() == u64::MAX));
                    count_ended(state, revision, counted);
                };
                if wait {
                    count(&cache, &state);
                } else {
                    let (c, st) = (cache.clone(), state.clone());
                    if std::thread::Builder::new().name("lc-thumbs-count".into()).spawn(move || count(&c, &st)).is_err() {
                        count_ended(&state, revision, None);
                    }
                }
            }
        }
        let s = lock(&self.cache_state);
        json!({
            "disk": true,
            "dir": disk.dir().display().to_string(),
            "files": s.counted.map(|(c, _)| c.files),
            "bytes": s.counted.map(|(c, _)| c.bytes),
            "uncounted": s.uncounted.map(|(unread, _)| unread),
            "counting": s.counting,
            "clearing": disk.clearing(),
            "running": s.job.as_ref().map(|(what, _)| *what),
            "left": s.left.map(|(what, unread, failed)| json!({"job": what, "unread": unread, "failed": failed})),
        })
    }

    /// Whether Remove unused or a clear's deleting runs now.
    pub fn preview_cache_busy(&self) -> bool {
        lock(&self.cache_state).job.is_some()
    }

    /// `library.prunePreviews`: remove the cache files that no photo's current look uses and that were not read or
    /// written since the library opened ([`crate::thumbs_sweep::sweep`]). On a thread of its own with a row in the
    /// activity stack → `{started: true}`; with `wait` here → `{files, bytes}` removed. Refused while another removal
    /// or a clear's deleting runs, and without a cache on disk.
    pub(crate) fn prune_previews(&mut self, wait: bool) -> Result<Value> {
        const C: &str = "library.prunePreviews";
        #[cfg(target_arch = "wasm32")]
        {
            let _ = wait;
            Err(bad(C, "the web build keeps no preview cache on disk"))
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let cache = self.media.rendered.clone();
            let Some(disk) = cache.disk() else { return Err(bad(C, "this library keeps no preview cache on disk")) };
            // (fixed now: the pass may wait a long while for the photo on screen, and keeps what this session used)
            let keep = crate::thumbs_sweep::Keep::since(disk.opened().checked_sub(KEPT_MARGIN).unwrap_or(std::time::UNIX_EPOCH));
            let photos = self.sweep_photos();
            let stop = self.cache_job(C, "prune")?;
            let (stop_row, stop_spawn) = (stop.clone(), stop.clone());
            let state = self.cache_state.clone();
            let run = move |row: Option<&crate::activity::TaskGuard>| {
                let waiting = || crate::prep::wait_for_foreground(&stop) || cache.generation() == u64::MAX;
                let report = |done: usize, of: usize| {
                    if let Some(r) = row {
                        r.progress(done as u64, of as u64);
                    }
                };
                let swept = cache.disk().and_then(|disk| crate::thumbs_sweep::sweep(disk, photos, keep, &waiting, &report));
                if let Some(s) = swept.filter(|s| s.unread > 0 || s.failed > 0) {
                    lock(&state).left = Some(("prune", s.unread, s.failed));
                }
                // (however it ended: the job is over)
                job_done(&state, &stop);
                swept
            };
            if wait {
                let swept = run(None).ok_or_else(|| bad(C, "stopped before every file was looked at"))?;
                // (`unread` and `failed` not 0: some of the cache could not be read or removed, and stays)
                return Ok(json!({"files": swept.files, "bytes": swept.bytes, "unread": swept.unread, "failed": swept.failed}));
            }
            let row = self.activity.start("cache", "Removing unused previews", crate::activity::Cancel::Flag(stop_row));
            let started = self.spawn_cache_job("lc-thumbs-prune", &stop_spawn, move || {
                if let Some(s) = run(Some(&row))
                    && (s.unread > 0 || s.failed > 0)
                {
                    log::warn!(
                        "thumbnail cache: removing unused previews, {} folders or files could not be read and {} could not be removed",
                        s.unread,
                        s.failed
                    );
                }
            });
            if !started {
                return Err(bad(C, "the removal could not be started"));
            }
            Ok(json!({"started": true}))
        }
    }

    /// `library.clearPreviews`: every cached picture goes at once, memory and disk. The disk files are deleted on a
    /// thread of its own with a row in the activity stack (with `wait`, here, as before), while new ones are written
    /// as usual ([`lightcraft_preview::PreviewCache::begin_clear`]). `rebuild`: a preview build starts again in the
    /// background for the photos in view (a build running now could keep nothing it renders, and is stopped; Build or
    /// Discard Smart Previews runs on, and the rebuild waits behind it); one that
    /// can't start is reported in `rebuild.error`, the clear having happened all the same. When files are left that can
    /// still be read, `cleared` is `false` and `left` says how many could not be read or deleted (`null`: the folder
    /// can't be changed now, so it was left as it is or the deleting stopped on the way).
    pub(crate) fn clear_previews(&mut self, wait: bool, rebuild: bool) -> Result<Value> {
        let deleting = !wait && !cfg!(target_arch = "wasm32") && self.media.rendered.begin_clear();
        // (no mark could be made, say on a full disk: the files are deleted here, as before #4689, not kept)
        let swept = if deleting { Some(Default::default()) } else { self.media.rendered.clear() };
        let cleared = swept.is_some_and(|s| s.complete());
        if !deleting {
            lock(&self.cache_state).left = swept.filter(|s| !s.complete()).map(|s| ("clearNow", s.unread, s.failed));
        }
        if !cleared {
            match swept {
                None => log::warn!("thumbnail cache: not cleared, its folder can't be changed now"),
                Some(s) => {
                    log::warn!("thumbnail cache: of the clear, {} folders or files could not be read and {} could not be deleted", s.unread, s.failed)
                }
            }
        }
        self.media.clear_sources();
        recount(&self.cache_state);
        // (a removal under way has nothing left to look at; a clear's deleting under way goes on to this clear's files)
        if let Some((_, stop)) = lock(&self.cache_state).job.as_ref().filter(|(what, _)| *what == "prune") {
            stop.store(true, Ordering::Relaxed);
        }
        #[cfg(not(target_arch = "wasm32"))]
        let deleting = deleting && self.finish_clear_in_background("Clearing the preview cache");
        let mut out = json!({"cleared": cleared, "deleting": deleting});
        if !cleared {
            out["left"] = swept.map_or(Value::Null, |s| json!({"unread": s.unread, "failed": s.failed}));
        }
        if rebuild {
            // (smart previews are not in this cache: stopping their build or discarding would leave it half done)
            if let Some(b) = self.preview_build.as_ref().filter(|b| b.running() && b.what.is_empty()) {
                b.cancel.store(true, Ordering::Relaxed);
            }
            out["rebuild"] =
                crate::cmd::previews::build(self, &json!({"background": true, "queue": true})).unwrap_or_else(|e| json!({"error": e.to_string()}));
        }
        Ok(out)
    }

    /// Delete the files a clear left ([`lightcraft_preview::DiskCache::finish_clear`]) on a thread of its own with a
    /// row in the activity stack labelled `label`, giving way to the photo on screen. Stopped, the rest is deleted at
    /// the next open (the files still count as gone meanwhile). Returns whether the files are being deleted: by a
    /// thread started now or the one deleting already.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_clear_in_background(&mut self, label: &'static str) -> bool {
        let cache = self.media.rendered.clone();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut s = lock(&self.cache_state);
            if s.job.as_ref().is_some_and(|(what, stop)| *what == "clear" && !stop.load(Ordering::Relaxed)) {
                // (the one running goes on to the newer mark: it looks for one, under this lock, before it ends; one
                // told to stop does not, and this clear starts its own)
                return true;
            }
            s.job = Some(("clear", stop.clone()));
            s.left = None;
        }
        let state = self.cache_state.clone();
        let row = self.activity.start("cache", label, crate::activity::Cancel::Flag(stop.clone()));
        let spawned = stop.clone();
        self.spawn_cache_job("lc-thumbs-clear", &spawned, move || {
            let row = row;
            let Some(disk) = cache.disk() else {
                job_done(&state, &stop);
                return;
            };
            let waiting = || crate::prep::wait_for_foreground(&stop) || cache.generation() == u64::MAX;
            loop {
                // (a clear begun while this deleted has a later mark: this goes on until none is left)
                while disk.clearing() {
                    let report = |done: usize, of: usize| row.progress(done as u64, of as u64);
                    let begun = disk.clears_begun();
                    let swept = disk.finish_clear(&waiting, &report);
                    if swept.is_some_and(|s| s.unread == 0 && s.failed == 0) {
                        continue;
                    }
                    // Ending short of done (stopped, the gate closed, or something left): a clear begun meanwhile left its
                    // files to this job, unless that was told to stop, so it goes on with them. Looked at under the lock
                    // that clear's caller looks at the job under, as when done.
                    let mut s = lock(&state);
                    if disk.clears_begun() != begun && !stop.load(Ordering::Relaxed) && cache.generation() != u64::MAX {
                        continue;
                    }
                    match swept {
                        None => log::info!("thumbnail cache: deleting the cleared files stopped; it goes on at a later open"),
                        // (a file that can't be removed now, say one another program holds open: tried again at the
                        // next open, and the files still count as gone meanwhile)
                        Some(swept) => {
                            log::warn!(
                                "thumbnail cache: of the clear, {} folders or files could not be read and {} could not be deleted; tried again at a later open",
                                swept.unread,
                                swept.failed
                            );
                            s.left = Some(("clear", swept.unread, swept.failed));
                        }
                    }
                    end_job(&mut s, &stop);
                    return;
                }
                // Done, unless a clear was begun since the last look: its caller found this job running and left its
                // files to it. Looked at under the lock that caller looks at the job under, so one or the other
                // deletes them.
                let mut s = lock(&state);
                if disk.clearing() {
                    continue;
                }
                end_job(&mut s, &stop);
                return;
            }
        })
    }

    /// Take the cache's one job for `what` → the flag that stops it; refused while one runs.
    #[cfg(not(target_arch = "wasm32"))]
    fn cache_job(&mut self, cmd: &str, what: &'static str) -> Result<Arc<AtomicBool>> {
        let mut s = lock(&self.cache_state);
        if let Some((running, _)) = &s.job {
            let doing = if *running == "clear" { "the cleared previews are being deleted" } else { "unused previews are being removed" };
            return Err(bad(cmd, format!("{doing}; try again when that is done")));
        }
        let stop = Arc::new(AtomicBool::new(false));
        s.job = Some((what, stop.clone()));
        s.left = None;
        Ok(stop)
    }

    /// The tidying of the cache when a library opens (its sweep for unused files, issue #4690) as the cache's job, as a
    /// removal of unused previews, unless another job runs (a clear's deleting left from before): Remove Unused and Clear
    /// see it, like one asked for. Returns the flag that stops it; [`job_done`] when it ends.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn tidy_job(&self) -> Arc<AtomicBool> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut s = lock(&self.cache_state);
        if s.job.is_none() {
            s.job = Some(("prune", stop.clone()));
        }
        stop
    }

    /// Run `work`, the job stopped by `stop`, on a thread named `name`. Returns whether it started; when it can't, the
    /// job is over (and logged).
    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_cache_job(&self, name: &str, stop: &Arc<AtomicBool>, work: impl FnOnce() + Send + 'static) -> bool {
        match std::thread::Builder::new().name(name.into()).spawn(work) {
            Ok(_) => true,
            Err(e) => {
                log::warn!("thumbnail cache: {name} could not start: {e}");
                job_done(&self.cache_state, stop);
                false
            }
        }
    }
}

/// The job stopped by `stop` ended: it is no longer the cache's job (unless another took its place), and the files
/// are counted again at the next look.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn job_done(state: &SharedCacheState, stop: &Arc<AtomicBool>) {
    end_job(&mut lock(state), stop);
}

/// Ends the job stopped by its flag ([`job_done`]) when dropped, however the thread that runs it ends.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct JobEnds(pub(crate) SharedCacheState, pub(crate) Arc<AtomicBool>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for JobEnds {
    fn drop(&mut self) {
        job_done(&self.0, &self.1);
    }
}

/// [`job_done`], with the state already locked.
#[cfg(not(target_arch = "wasm32"))]
fn end_job(s: &mut CacheState, stop: &Arc<AtomicBool>) {
    if s.job.as_ref().is_some_and(|(_, own)| Arc::ptr_eq(own, stop)) {
        s.job = None;
    }
    forget_count(s);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #4689 (CodeRabbit on #4919): a count that listed the folder before a clear, and ends after it, is not
    /// kept as the count of now (it would be shown for [`COUNT_KEPT`]).
    #[test]
    fn a_count_begun_before_a_clear_is_not_kept() {
        let state = SharedCacheState::default();
        let revision = {
            let mut s = lock(&state);
            s.counting = true;
            s.revision
        };
        // (the clear, while the count lists the folder)
        recount(&state);
        keep_count(&mut lock(&state), revision, Some(Counted { files: 7, bytes: 700, unread: 0 }));
        let s = lock(&state);
        assert!(!s.counting && s.counted.is_none(), "the count of before was kept");
        drop(s);

        let revision = lock(&state).revision;
        keep_count(&mut lock(&state), revision, Some(Counted::default()));
        assert!(lock(&state).counted.is_some(), "a count of now is kept");
    }

    /// Issue #4689 (review of #4919): a count that could not read all of the cache doesn't replace the whole one before
    /// it, and says so until the next whole count.
    #[test]
    fn a_count_that_missed_part_of_the_cache_keeps_the_one_before() {
        let state = SharedCacheState::default();
        let whole = Counted { files: 7, bytes: 700, unread: 0 };
        for (count, uncounted) in [(whole, None), (Counted { files: 1, bytes: 100, unread: 2 }, Some(2)), (whole, None)] {
            let revision = count_begun(&state);
            count_ended(&state, revision, Some(count));
            let s = lock(&state);
            assert_eq!((s.counted.map(|c| c.0), s.uncounted.map(|u| u.0)), (Some(whole), uncounted));
        }
    }
}
