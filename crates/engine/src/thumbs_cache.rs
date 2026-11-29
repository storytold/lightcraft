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
    /// A count runs.
    counting: bool,
    /// Remove unused or a clear's deleting runs (by its activity kind's label), with the flag that stops it.
    job: Option<(&'static str, Arc<AtomicBool>)>,
}

pub(crate) type SharedCacheState = Arc<Mutex<CacheState>>;

fn lock(state: &SharedCacheState) -> std::sync::MutexGuard<'_, CacheState> {
    state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Forget the last count, so the next look counts again (after files went, or a clear).
fn recount(state: &SharedCacheState) {
    lock(state).counted = None;
}

impl Session {
    /// What `library.previewCacheInfo` reports: the cache's files and bytes as last counted (`null` until counted),
    /// whether a count, a removal or a clear runs, and where the cache is. A count older than [`COUNT_KEPT`], or none,
    /// is started on a thread of its own (or made here with `wait`). Without a cache on disk: `{disk: false}`.
    pub fn preview_cache_info(&self, wait: bool) -> Value {
        let cache = self.media.rendered.clone();
        let Some(disk) = cache.disk() else { return json!({"disk": false}) };
        #[cfg(not(target_arch = "wasm32"))]
        {
            let state = self.cache_state.clone();
            let due = {
                let s = lock(&state);
                !s.counting && s.counted.is_none_or(|(_, at)| at.elapsed() >= COUNT_KEPT)
            };
            if due {
                lock(&state).counting = true;
                let count = move |cache: &lightcraft_preview::PreviewCache, state: &SharedCacheState| {
                    // (given up when the library is closed or another is opened: its cache is retired then)
                    let counted = cache.disk().and_then(|d| d.count(&|| cache.generation() == u64::MAX));
                    let mut s = lock(state);
                    s.counting = false;
                    if let Some(c) = counted {
                        s.counted = Some((c, web_time::Instant::now()));
                    }
                };
                if wait {
                    count(&cache, &state);
                } else {
                    let (c, st) = (cache.clone(), state.clone());
                    if std::thread::Builder::new().name("lc-thumbs-count".into()).spawn(move || count(&c, &st)).is_err() {
                        lock(&state).counting = false;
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
            "counting": s.counting,
            "clearing": disk.clearing(),
            "running": s.job.as_ref().map(|(what, _)| *what),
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
            let unused_for = disk.opened().elapsed().unwrap_or_default().saturating_add(KEPT_MARGIN);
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
                let swept = cache.disk().and_then(|disk| crate::thumbs_sweep::sweep(disk, photos, unused_for, &waiting, &report));
                // (however it ended: the job is over)
                job_done(&state, &stop);
                swept
            };
            if wait {
                let swept = run(None).ok_or_else(|| bad(C, "stopped before every file was looked at"))?;
                return Ok(json!({"files": swept.files, "bytes": swept.bytes}));
            }
            let row = self.activity.start("cache", "Removing unused previews", crate::activity::Cancel::Flag(stop_row));
            self.spawn_cache_job("lc-thumbs-prune", &stop_spawn, move || {
                let _ = run(Some(&row));
            });
            Ok(json!({"started": true}))
        }
    }

    /// `library.clearPreviews`: every cached picture goes at once, memory and disk. The disk files are deleted on a
    /// thread of its own with a row in the activity stack (with `wait`, here, as before), while new ones are written
    /// as usual ([`lightcraft_preview::PreviewCache::begin_clear`]). `rebuild`: a preview build starts again in the
    /// background for the photos in view (a build running now could keep nothing it renders, and is stopped).
    pub(crate) fn clear_previews(&mut self, wait: bool, rebuild: bool) -> Result<Value> {
        let deleting = if wait || cfg!(target_arch = "wasm32") {
            self.media.rendered.clear();
            false
        } else {
            self.media.rendered.begin_clear()
        };
        self.media.clear_sources();
        recount(&self.cache_state);
        // (a removal under way has nothing left to look at)
        if let Some((_, stop)) = &lock(&self.cache_state).job {
            stop.store(true, Ordering::Relaxed);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if deleting {
            self.finish_clear_in_background("Clearing the preview cache");
        }
        let mut out = json!({"cleared": true, "deleting": deleting});
        if rebuild {
            if let Some(b) = self.preview_build.as_ref().filter(|b| b.running()) {
                b.cancel.store(true, Ordering::Relaxed);
            }
            out["rebuild"] = crate::cmd::previews::build(self, &json!({"background": true, "queue": true}))?;
        }
        Ok(out)
    }

    /// Delete the files a clear left ([`lightcraft_preview::DiskCache::finish_clear`]) on a thread of its own with a
    /// row in the activity stack labelled `label`, giving way to the photo on screen. Stopped, the rest is deleted at
    /// the next open (the files still count as gone meanwhile).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_clear_in_background(&mut self, label: &'static str) {
        let cache = self.media.rendered.clone();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut s = lock(&self.cache_state);
            if s.job.as_ref().is_some_and(|(what, _)| *what == "clear") {
                // (the one running goes on to the newer mark: it deletes by the mark it finds when it ends)
                return;
            }
            s.job = Some(("clear", stop.clone()));
        }
        let state = self.cache_state.clone();
        let row = self.activity.start("cache", label, crate::activity::Cancel::Flag(stop.clone()));
        let spawned = stop.clone();
        self.spawn_cache_job("lc-thumbs-clear", &spawned, move || {
            let row = row;
            if let Some(disk) = cache.disk() {
                let waiting = || crate::prep::wait_for_foreground(&stop) || cache.generation() == u64::MAX;
                // (a clear begun while this deleted has a later mark: this goes on until none is left)
                while disk.clearing() {
                    let report = |done: usize, of: usize| row.progress(done as u64, of as u64);
                    match disk.finish_clear(&waiting, &report) {
                        None => {
                            log::info!("thumbnail cache: deleting the cleared files stopped; it goes on at a later open");
                            break;
                        }
                        // (a file that can't be removed now, say one another program holds open: tried again at the
                        // next open, and the files still count as gone meanwhile)
                        Some(s) if s.unread > 0 || s.failed > 0 => {
                            log::warn!(
                                "thumbnail cache: of the clear, {} folders or files could not be read and {} could not be deleted; tried again at a later open",
                                s.unread,
                                s.failed
                            );
                            break;
                        }
                        Some(_) => {}
                    }
                }
            }
            job_done(&state, &stop);
        });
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
        Ok(stop)
    }

    /// Run `work`, the job stopped by `stop`, on a thread named `name`; when it can't start, the job is over (and
    /// logged).
    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_cache_job(&self, name: &str, stop: &Arc<AtomicBool>, work: impl FnOnce() + Send + 'static) {
        if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(work) {
            log::warn!("thumbnail cache: {name} could not start: {e}");
            job_done(&self.cache_state, stop);
        }
    }
}

/// The job stopped by `stop` ended: it is no longer the cache's job (unless another took its place), and the files
/// are counted again at the next look.
#[cfg(not(target_arch = "wasm32"))]
fn job_done(state: &SharedCacheState, stop: &Arc<AtomicBool>) {
    let mut s = lock(state);
    if s.job.as_ref().is_some_and(|(_, own)| Arc::ptr_eq(own, stop)) {
        s.job = None;
    }
    s.counted = None;
}
