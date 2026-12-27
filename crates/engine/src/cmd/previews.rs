//! Build previews ahead of time: each photo's grid thumbnail and its loupe view (standard size,
//! or 1:1), rendered into the memory + disk preview cache so browsing and the loupe are instant.
//! Runs on a background thread (the app keeps working; progress / cancel by command, and a row in
//! the activity stack, issue #345), or inline with `wait` (CLI, MCP, tests).

use std::collections::BTreeMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::activity::{Cancel, Lane, Request, TaskGuard, TaskHandle};
use crate::media::{RenderJob, THUMB_SIZES};
use crate::{Result, Session};

/// The long edge of a standard-sized preview.
pub const STANDARD_EDGE: usize = 2048;

/// A selection can mix existing views, small originals and new large renders. Reserve
/// space for the jobs we planned, then keep the estimate for what actually made it
/// into the cache, even when another lane failed or the build was cancelled.
#[derive(Debug, Default)]
pub(crate) struct BuildSizes {
    /// Automatic builds can accept an existing view between the loupe and the next step.
    minimum: Option<usize>,
    /// The long edge the build renders at; a photo asked for less has a smaller original.
    step: Option<usize>,
    smaller: AtomicBool,
    /// The long edge of the smallest reused view that falls short of what was asked of it.
    smallest_reused: Mutex<Option<usize>>,
    pub(crate) planned: u64,
    views: Option<Arc<std::sync::Mutex<crate::prep::ViewEdges>>>,
    /// Retiring a library waits for a view write or an accepted cache hit and its accounting.
    /// Other lanes can still publish in parallel, and rendering holds no lock.
    retired: std::sync::RwLock<bool>,
}

impl BuildSizes {
    fn record(&self, photo: lightcraft_catalog::PhotoId, edge: usize, requested: usize) {
        // A cache hit already used the size tolerance. Only a full view earns the whole step
        // (a small original's view within the tolerance of its own size is full).
        if self.minimum.is_some() && self.falls_short(edge, requested) {
            self.smaller.store(true, Ordering::Relaxed);
        }
        if edge > STANDARD_EDGE
            && let Some(views) = &self.views
        {
            views.lock().unwrap_or_else(std::sync::PoisonError::into_inner).keep(photo.0, edge);
        }
    }

    /// Whether a view of `edge` is short of `requested`. A small original's view at its own size
    /// (within the tolerance) covers any larger request, so it is not short.
    fn falls_short(&self, edge: usize, requested: usize) -> bool {
        let small_original = self.step.is_some_and(|step| requested < step);
        edge < requested && (!small_original || (edge as f64) < requested as f64 * 0.99)
    }

    /// A reused view may be up to the size tolerance short of what was asked. Keep its real size,
    /// so a later size check doesn't allow that tolerance a second time.
    fn record_reused(&self, edge: usize, requested: usize) {
        if self.falls_short(edge, requested) {
            let mut smallest = self.smallest_reused.lock().unwrap_or_else(PoisonError::into_inner);
            *smallest = Some(smallest.map_or(edge, |smallest| smallest.min(edge)));
        }
    }

    pub(crate) fn prepared_edge(&self, step: usize) -> usize {
        if self.smaller.load(Ordering::Relaxed) { self.minimum.unwrap_or(step) } else { step }
    }

    /// `claimed`, limited to the real size of the smallest reused view that fell short.
    pub(crate) fn limit_to_reused(&self, claimed: usize) -> usize {
        self.smallest_reused.lock().unwrap_or_else(PoisonError::into_inner).map_or(claimed, |edge| edge.min(claimed))
    }
}

/// A preview build in progress.
#[derive(Debug, Default)]
pub struct PreviewBuild {
    pub(crate) sizes: BuildSizes,
    pub total: usize,
    pub done: AtomicUsize,
    pub failed: AtomicUsize,
    /// Shared with the build's row in the activity stack (its ✕ sets it).
    pub cancel: Arc<AtomicBool>,
    /// Stop admitting work when the desktop hides, independently of the activity row's cancel flag.
    pub(crate) deferred_for_visibility: AtomicBool,
    pub finished: AtomicBool,
    /// A frontend announced how it ended (the app's toast). A displaced build is kept for reporting while this is false
    /// ([`Session::take_unreported_builds`]).
    pub reported: AtomicBool,
    /// Damaged smart previews rebuilt (Build Smart Previews only).
    pub repaired: AtomicUsize,
    /// What is built ("" = previews; "smart previews" — Build Smart Previews runs the same way).
    pub what: &'static str,
    /// Why the whole build failed (e.g. the smart previews folder isn't there).
    pub error: std::sync::Mutex<Option<String>>,
    /// Photos whose previews were there already (from an earlier build, the loupe or the photos
    /// prepared ahead): counted as done, not rendered again (PERF-PREVIEW-REUSE).
    pub skipped: AtomicUsize,
    /// Photos left alone because another job was building them at that moment.
    pub shared: AtomicUsize,
    /// The photos of the build that are developed with a camera profile.
    pub(crate) raws: std::collections::HashSet<u64>,
    /// Of those, the ones whose jobs were made before the camera profiles changed, set aside while the build runs: they
    /// are neither done nor failed, and are built again with new jobs ([`PreviewBuild::again`]).
    pub(crate) outdated: Mutex<Vec<u64>>,
    /// Nothing follows for the photos set aside any more ([`Session::drop_follow_ups`], [`Session::cancel_follow_up`]).
    pub(crate) nothing_follows: AtomicBool,
    /// Started by an automatic preparation plan. Explicit requests can also use background pacing.
    pub automatic: bool,
    /// Yield to the photo on screen and to foreground build requests.
    pub background: bool,
    /// Face-scan admission and the lanes finishing work already admitted.
    pub(crate) scan_hold: Mutex<ScanHold>,
    /// Tests: a lane acknowledges that the build has drained and is waiting for the scan.
    #[cfg(test)]
    pub(crate) scan_ack: std::sync::OnceLock<std::sync::mpsc::SyncSender<()>>,
    /// The photos in build order (ids), and where the user is among them: the next photo built
    /// is the nearest one not built yet from there, in the direction of travel
    /// ([`PreviewBuild::focus_on`]).
    pub order: Vec<u64>,
    pub focus: AtomicUsize,
    pub backward: AtomicBool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) discard_retention: Option<Arc<std::sync::Mutex<DiscardRetention>>>,
    /// Test-only: the gate this build's lanes wait at before a photo's first render (see
    /// [`test_gate`]). Captured by `build` on the calling thread; production builds never have one.
    #[cfg(test)]
    pub(crate) gate: Option<Arc<test_gate::PreviewGate>>,
    /// Test-only: this build's render pools, at rest and light ([`Self::pool`]).
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) pools: std::sync::Mutex<[Option<Arc<rayon::ThreadPool>>; 2]>,
}

#[derive(Debug, Default)]
pub(crate) struct ScanHold {
    requested: bool,
    active: usize,
}

struct ActiveLane<'a>(&'a PreviewBuild);

impl Drop for ActiveLane<'_> {
    fn drop(&mut self) {
        self.0.lock_scan_hold().active -= 1;
    }
}

impl PreviewBuild {
    pub fn json(&self) -> Value {
        // Sample progress before a released lane can start another photo.
        let hold = self.lock_scan_hold();
        let running = self.running();
        let cancelled = self.cancel.load(Ordering::Relaxed);
        let held = running && !cancelled && !self.deferred_for_visibility() && hold.requested && hold.active == 0;
        let done = self.done.load(Ordering::Relaxed);
        let failed = self.failed.load(Ordering::Relaxed);
        let skipped = self.skipped.load(Ordering::Relaxed);
        let shared = self.shared.load(Ordering::Relaxed);
        drop(hold);
        json!({
            "total": self.total,
            "done": done,
            "failed": failed,
            "running": running,
            "cancelled": cancelled,
            "what": if self.what.is_empty() { "previews" } else { self.what },
            "repaired": self.repaired.load(Ordering::Relaxed),
            "skipped": skipped,
            "shared": shared,
            "again": self.again(),
            "background": self.background,
            "held": held,
            "deferred": self.deferred_for_visibility() && done < self.total && !cancelled,
            "error": self.error(),
        })
    }

    fn lock_scan_hold(&self) -> MutexGuard<'_, ScanHold> {
        self.scan_hold.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read completion and signal any interruption in the order the lanes publish progress.
    pub(crate) fn finish_or_cancel_for_handoff(&self) -> bool {
        let _progress = self.lock_scan_hold();
        if self.finished.load(Ordering::Acquire) || self.done.load(Ordering::Relaxed) == self.total {
            return true;
        }
        self.cancel.store(true, Ordering::Relaxed);
        false
    }

    pub(crate) fn scan_hold_requested(&self) -> bool {
        self.lock_scan_hold().requested
    }

    pub(crate) fn set_scan_hold(&self, requested: bool) {
        self.lock_scan_hold().requested = requested;
    }

    /// Wait until a background lane may work. `None`: the build is stopping, or no photo is left (`nothing_left`),
    /// so a held lane doesn't keep a finished build open until the face scan ends.
    fn admit_background_lane(&self, nothing_left: &dyn Fn() -> bool) -> Option<ActiveLane<'_>> {
        while !crate::prep::wait_for_foreground_until(|| self.stopping()) {
            {
                let mut hold = self.lock_scan_hold();
                // Web builds run inline, so a face scan cannot request a hold during the build.
                if cfg!(target_arch = "wasm32") || !hold.requested {
                    hold.active += 1;
                    return Some(ActiveLane(self));
                }
                #[cfg(test)]
                if hold.active == 0
                    && let Some(ack) = self.scan_ack.get()
                {
                    let _ = ack.try_send(());
                }
            }
            // (held: checked on every round, as another lane may take the last photo meanwhile)
            if nothing_left() {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        None
    }

    pub fn running(&self) -> bool {
        !self.finished.load(Ordering::Relaxed)
    }

    /// Stop the old library's work without waiting for a decode in progress.
    pub(crate) fn stop_view_writes(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        *self.sizes.retired.write().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
    }

    /// The desktop asked this automatic build to stop because its viewport is hidden.
    pub fn deferred_for_visibility(&self) -> bool {
        self.deferred_for_visibility.load(Ordering::Relaxed)
    }

    fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) || self.deferred_for_visibility()
    }

    /// The user is at photo `id`, moving `backward` or forward: build from there on.
    pub fn focus_on(&self, id: lightcraft_catalog::PhotoId, backward: bool) {
        if let Some(i) = self.order.iter().position(|p| *p == id.0) {
            self.focus.store(i, Ordering::Relaxed);
            self.backward.store(backward, Ordering::Relaxed);
        }
    }

    /// Index of the next photo to build in `queue` (`None`: none left): the first one still there
    /// from the focus on in the direction of travel, then the rest the other way.
    pub(crate) fn next_index<T>(&self, queue: &BTreeMap<usize, T>) -> Option<usize> {
        let at = self.focus.load(Ordering::Relaxed);
        let forward = || queue.range(at..).next();
        let backward = || queue.range(..=at).next_back();
        let next = if self.backward.load(Ordering::Relaxed) { backward().or_else(forward) } else { forward().or_else(backward) };
        next.map(|(&index, _)| index)
    }

    /// How many photos the build left out because the camera profiles changed after it was asked for. A build of them
    /// follows once this one has ended (`line_up_follow_ups`), or the background preparation starts over. 0 when
    /// the build was stopped, its library closed, every task cancelled or its follow-up cancelled in the line, as
    /// nothing follows then.
    pub fn again(&self) -> usize {
        if self.stopping() || self.nothing_follows.load(Ordering::Relaxed) {
            return 0;
        }
        self.outdated.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    fn take_outdated(&self) -> Vec<u64> {
        std::mem::take(&mut *self.outdated.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The photos set aside can't be built again: they count as failed.
    fn give_up_outdated(&self) {
        let left = self.take_outdated().len();
        self.failed.fetch_add(left, Ordering::Relaxed);
        self.done.fetch_add(left, Ordering::Relaxed);
    }

    /// Whether the jobs of photo `id`, made with the camera profiles `made_with`, would make pictures that aren't kept.
    fn is_outdated(&self, id: u64, made_with: Option<u64>) -> bool {
        self.raws.contains(&id) && made_with != Some(crate::camera_profiles::profiles_key())
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The pool this build renders on: the process-wide one ([`crate::prep::render_pool`]).
    #[cfg(all(not(test), not(target_arch = "wasm32")))]
    fn pool(&self, light: bool) -> std::result::Result<Arc<rayon::ThreadPool>, String> {
        crate::prep::render_pool(light)
    }

    /// Tests: a pool of this build's own, as wide as the process-wide one. Tests run many builds at once in
    /// one process; on a shared pool a worker waiting in a nested call picks up another test's whole
    /// render (one that may wait for its test to release it), so builds would stall past the tests' waits.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    fn pool(&self, light: bool) -> std::result::Result<Arc<rayon::ThreadPool>, String> {
        let mut pools = self.pools.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = &mut pools[usize::from(light)];
        if let Some(pool) = slot {
            return Ok(pool.clone());
        }
        let pool = crate::prep::new_render_pool(light)?;
        *slot = Some(pool.clone());
        Ok(pool)
    }

    /// Only the render belongs on the pool. Queue, foreground and shared-photo waits stay on
    /// the lane. As in the face scan, decodes count at the memory gate but must never wait there:
    /// a worker doing nested parallel work may pick up a second job while holding a permit.
    fn render(&self, jobs: Vec<RenderJob>, force: bool, light: &AtomicBool) -> Option<bool> {
        let render = || run_photo_cancellable(jobs, Some(self), force);
        #[cfg(not(target_arch = "wasm32"))]
        if self.background {
            return match self.pool(light.load(Ordering::Relaxed)) {
                Ok(pool) => pool.install(render),
                Err(e) => {
                    *self.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(e);
                    None
                }
            };
        }
        #[cfg(target_arch = "wasm32")]
        let _ = light;
        render()
    }
}

/// The jobs that build `id`'s previews: the largest grid thumbnail and the view render at `edge`
/// (`None` = 1:1, the photo's full size), the larger first.
pub(crate) fn jobs_for(s: &mut Session, id: lightcraft_catalog::PhotoId, edge: Option<usize>) -> Vec<RenderJob> {
    let Some(p) = s.catalog.photo(id) else { return Vec::new() };
    let full = p.width.max(p.height) as usize;
    let e = edge.unwrap_or(full).min(full.max(1)).max(1);
    let thumb = THUMB_SIZES[THUMB_SIZES.len() - 1];
    // (a build renders an online-only original too: it was asked for, or the background preparation, which leaves
    // those photos alone, decided so; the grid's own thumbnail jobs only read the cache)
    let grid = s.queued_thumb_job(id, thumb).map(|j| RenderJob { cache_only: None, ..j });
    let view = s.queued_loupe_job(id, e, e, true);
    // the larger render goes first: the one after it renders from the source it loaded (see
    // `run_photo`), which must not be smaller than what it needs
    if e >= thumb { view.into_iter().chain(grid).collect() } else { grid.into_iter().chain(view).collect() }
}

/// The previews the build of one photo would make are all there already, big enough: its view
/// render at least as large as asked for (`view_cache` of the view job) and its grid thumbnail
/// (`cache` of the thumbnail job), on disk when the cache has one: a render the loupe kept only in
/// memory (its deferred disk write skipped) is built again, and written. Only file headers are read.
pub(crate) fn already_built(jobs: &[RenderJob]) -> bool {
    built_for(jobs, None)
}

fn built_for(jobs: &[RenderJob], sizes: Option<&BuildSizes>) -> bool {
    let mut view = None;
    for j in jobs {
        if j.view_cache.is_some() {
            let requested = j.request.max_w.max(j.request.max_h);
            let need = sizes.and_then(|s| s.minimum).unwrap_or(requested).min(requested);
            let Some(edge) = j
                .view_reads()
                .filter_map(|(cache, key)| cache.stored_dims(key))
                .map(|(w, h)| w.max(h))
                .find(|&edge| edge as f64 >= need as f64 * 0.99)
            else {
                return false;
            };
            view = Some((j.photo, edge, requested));
        } else if !j.cache_reads().any(|(cache, key)| cache.stored_dims(key).is_some()) {
            return false;
        }
    }
    // Count the view only after confirming the thumbnail too. Otherwise the photo
    // is rendered again and the write below accounts for it.
    if let (Some(sizes), Some((photo, edge, requested))) = (sizes, view) {
        // The disk reads above may outlive the library. Accept the hit only
        // while it can still contribute to that library's saved budget.
        let retired = sizes.retired.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *retired {
            return false;
        }
        sizes.record(photo, edge, requested);
        sizes.record_reused(edge, requested);
    }
    !jobs.is_empty()
}

/// Photos some preview build is rendering right now, by (the cache they go to, photo id): two
/// builds (a background one being replaced, and the one replacing it) never render the same photo
/// at once.
static BUILDING: std::sync::Mutex<Vec<(usize, u64)>> = std::sync::Mutex::new(Vec::new());

/// Holds a photo in [`BUILDING`] while it is rendered.
struct Building((usize, u64));

impl Building {
    /// `id` of `jobs` (the cache their results go to tells sessions apart).
    fn take(id: u64, jobs: &[RenderJob]) -> Option<Building> {
        let cache = jobs.iter().find_map(|j| j.view_cache.as_ref().or(j.cache.as_ref())).map_or(0, |(c, _)| Arc::as_ptr(c) as usize);
        let id = (cache, id);
        let mut b = BUILDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if b.contains(&id) {
            return None;
        }
        b.push(id);
        Some(Building(id))
    }

    /// [`Self::take`], waiting while another build renders the photo (a build asked for replacing the
    /// background one may meet it on the same photo): the photo is not counted until that render is over, as
    /// built when it made the previews, else rendered here. With whether it had to wait; `None` when the build
    /// stopped meanwhile. (On the web, with one thread, a photo held is not waited for: `Some((None, true))`.)
    fn wait(id: u64, jobs: &[RenderJob], stopping: impl Fn() -> bool) -> Option<(Option<Building>, bool)> {
        if let Some(b) = Self::take(id, jobs) {
            return Some((Some(b), false));
        }
        Self::wait_held(id, jobs, stopping)
    }

    /// [`Self::wait`] for a photo another build holds.
    #[cfg(not(target_arch = "wasm32"))]
    fn wait_held(id: u64, jobs: &[RenderJob], stopping: impl Fn() -> bool) -> Option<(Option<Building>, bool)> {
        loop {
            if stopping() {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            if let Some(b) = Self::take(id, jobs) {
                return Some((Some(b), true));
            }
        }
    }

    /// [`Self::wait`] for a photo another build holds: on the web, with one thread, it is not waited for.
    #[cfg(target_arch = "wasm32")]
    fn wait_held(_id: u64, _jobs: &[RenderJob], stopping: impl Fn() -> bool) -> Option<(Option<Building>, bool)> {
        (!stopping()).then_some((None, true))
    }
}

/// Tests: hold `id` of `jobs` as a build rendering it would, until the returned value is dropped.
#[cfg(test)]
pub(crate) fn hold_building(id: u64, jobs: &[RenderJob]) -> Option<Box<dyn std::any::Any>> {
    Building::take(id, jobs).map(|b| Box::new(b) as Box<dyn std::any::Any>)
}

impl Drop for Building {
    fn drop(&mut self) {
        BUILDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|x| *x != self.0);
    }
}

/// The label of the background preparation's row (its plan holds it, then its build).
const BACKGROUND_LABEL: &str = "Preparing photos in the background";

/// The row in the activity stack of a build of `what` (as in [`PreviewBuild::what`]), `background`: the background
/// preparation's build ([`PreviewBuild::background`]): its kind and its label.
fn row_of(what: &str, background: bool) -> (&'static str, &'static str) {
    match what {
        "" if background => ("previews", BACKGROUND_LABEL),
        "" => ("previews", "Building previews"),
        "smart previews" => ("smartPreviews", "Building smart previews"),
        _ => ("smartPreviews", "Discarding smart previews"),
    }
}

/// The build's row in the activity stack.
fn task_for(s: &Session, state: &PreviewBuild) -> TaskGuard {
    let (kind, label) = row_of(state.what, state.background);
    let task = s.activity.start(kind, label, Cancel::Flag(state.cancel.clone()));
    if state.background {
        // starts by itself: it never keeps the machine awake
        task.set_automatic();
    }
    task.progress(0, state.total as u64);
    task
}

/// A build's state and its row, which go together. However the build ends (it finishes, its worker panics, or the
/// worker can't be started) the state reads as finished first, and then the row goes: a build waiting in line starts
/// when the row is gone, and is refused if the state still said a build runs. A build that did not mark itself
/// finished did not end well: it says so, instead of reading as one that built nothing.
/// (A build asked for with `row: false` has no row: the job that asked shows it.)
struct Running {
    state: Arc<PreviewBuild>,
    task: Option<TaskGuard>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.state.finished.load(Ordering::Relaxed) {
            self.state
                .error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert_with(|| "the build stopped unexpectedly".to_string());
        }
        self.state.finished.store(true, Ordering::Release);
    }
}

/// Install a successfully launched build and stop any background work it replaces. Keep the displaced build for
/// reporting even if it is still draining.
fn set_current(s: &mut Session, state: Arc<PreviewBuild>, gives_way: Option<Arc<PreviewBuild>>) {
    s.finish_preview_budget();
    if let Some(old) = s.preview_build.replace(state)
        && !old.reported.load(Ordering::Relaxed)
    {
        s.keep_unreported_build(old);
    }
    if let Some(build) = gives_way {
        s.yield_preview_build(&build);
    }
}

/// What a build of `ids` was asked, as it runs later (from the line): the photos written out (the selection or the
/// view may have changed by then), in the background (nothing waits for it then), and not queued again.
fn request_for(command: &str, p: &Value, ids: &[lightcraft_catalog::PhotoId]) -> Request {
    let mut params = p.as_object().cloned().unwrap_or_default();
    for key in ["id", "queue", "wait"] {
        params.remove(key);
    }
    params.insert("ids".into(), ids.iter().map(|id| id.0).collect());
    Request { command: command.into(), params: Value::Object(params) }
}

/// The refusal of a build while another runs, unless the call asks to `queue`.
const REFUSED: &str = "a preview build is already running";

/// Builds wait in line ahead of one asked for now (not counting the line a build is being started from).
fn line_ahead(s: &Session) -> bool {
    !s.starting_waiting && s.activity.lane_waiting(Lane::Previews)
}

fn queue_param(p: &Value) -> bool {
    p.get("queue").and_then(Value::as_bool).unwrap_or(false)
}

/// A build asked for with `queue`: while one runs (`busy`: one that does not give way to this one) or others already
/// wait, this one waits in line behind them → `{queued: id, place}`. `None`: nothing is ahead of it, so it starts now.
fn wait_in_line(s: &Session, c: &str, p: &Value, what: &str, busy: bool, request: &Request) -> Option<Result<Value>> {
    if !busy && !s.activity.lane_waiting(Lane::Previews) {
        return None;
    }
    if p.get("wait").and_then(Value::as_bool) == Some(true) {
        return Some(Err(bad(c, "a build that waits in line can't also be waited for: leave out wait")));
    }
    let background = p.get("background").and_then(Value::as_bool).unwrap_or(false);
    let (kind, label) = row_of(what, background);
    Some(s.activity.enqueue(kind, label, request.clone()).map(|(id, place)| json!({"queued": id, "place": place})).map_err(|e| bad(c, e)))
}

/// Render one photo's jobs in order. The source the first job decodes serves the ones after it
/// (the grid thumbnail is made from the view's source instead of decoding the file again).
/// `None` when `cancel` was asked for before a job started: that photo is not counted as done.
/// `force`: the grid thumbnail is rendered too, not taken from the cache it is written to.
fn run_photo_cancellable(jobs: Vec<RenderJob>, build: Option<&PreviewBuild>, force: bool) -> Option<bool> {
    let mut decoded: Option<crate::media::DecodedSource> = None;
    let mut ok = true;
    for mut j in jobs {
        // between a photo's own previews too (a cancelled 1:1 view skips its grid thumbnail)
        if build.is_some_and(|b| b.cancel.load(Ordering::Relaxed)) {
            return None;
        }
        if let Some(src) = &decoded
            && match &j.source {
                crate::media::SourceRef::Loaded(_) => false,
                crate::media::SourceRef::Fit { from, .. } => from.from_proxy == src.from_proxy,
                crate::media::SourceRef::Smart { .. } => src.from_proxy,
                _ => !src.from_proxy,
            }
        {
            j.source = crate::media::SourceRef::Loaded(Box::new(src.clone()));
        }
        // The view render is written to the disk cache here, before the photo counts as built,
        // not left to the cache's writer (which skips writes when it falls behind): a built
        // preview is on disk, for this session and the next. (Taken out of the job: it would only
        // queue the write, and would serve a smaller cached view.)
        // A preview that isn't kept fails the photo: it is not built (a full or unwritable cache folder, or the
        // cache discarded while the photo rendered).
        let keep = j.view_cache.take().map(|v| (v, j.cache_generation, j.photo, j.request.max_w.max(j.request.max_h)));
        // forced: the thumbnail job's cache is only written to, after the render (a job reads its cache first;
        // CodeRabbit on #3577)
        let rewrite = if force { j.cache.take().map(|c| (c, j.cache_generation)) } else { None };
        let reads_file = matches!(j.source, crate::media::SourceRef::File { .. });
        let r = j.run_for_preview_build();
        // a Smart Preview standing in for an original that failed to read is not the original's preview; the
        // photo's other jobs would read the same unreadable file, so they are left
        if reads_file && r.loaded.as_ref().is_some_and(|l| l.from_proxy) {
            ok = false;
            break;
        }
        if let (Some(((cache, key), generation)), Ok(img)) = (rewrite, r.rendered.as_ref())
            && !cache.put_at(generation, key, Arc::new(img.image.clone()))
        {
            log::warn!("building previews: the grid thumbnail could not be kept");
            ok = false;
        }
        if let (Some(((cache, key), generation, photo, requested)), Ok(img)) = (keep, r.rendered.as_ref()) {
            // Hold the read guard across both put_at and record. A switch
            // must see the write in the old library's budget or prevent it.
            let retired = build.map(|b| b.sizes.retired.read().unwrap_or_else(std::sync::PoisonError::into_inner));
            if retired.as_deref() == Some(&true) {
                return None;
            }
            if cache.put_at(generation, key, Arc::new(img.image.clone())) {
                if let Some(b) = build {
                    b.sizes.record(photo, img.image.width.max(img.image.height), requested);
                }
            } else {
                if cache.generation() == generation {
                    log::warn!("building previews: the view preview could not be written to the cache folder");
                } else {
                    log::warn!("building previews: the preview cache was discarded while the photo rendered");
                }
                ok = false;
            }
        }
        ok &= r.rendered.is_ok();
        if decoded.is_none() {
            decoded = r.loaded;
        }
    }
    Some(ok)
}

/// [`run_photo_cancellable`] for callers that render a photo without a cancel flag.
#[cfg(test)]
pub(crate) fn run_photo(jobs: Vec<RenderJob>, force: bool) -> bool {
    run_photo_cancellable(jobs, None, force) == Some(true)
}

/// How many photos render side by side: as many as an export batch for standard previews (each
/// render spreads over the cores already; the others fill them while one decodes), two for 1:1
/// previews (a full-size source each).
fn lanes(n: usize, full: bool) -> usize {
    let l = crate::export::export_parallelism(n);
    if full { l.min(2) } else { l }
}

/// A test-only rendezvous at the start of a photo's jobs, so a cancel can be delivered at a known
/// point instead of racing a render. One gate belongs to the build `build` starts on the test
/// thread that installed it ([`install`]); it is never global and production builds have none.
#[cfg(test)]
pub(crate) mod test_gate {
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    /// The longest a lane waits for a test to open the gate: if a test ends without its
    /// [`ReleaseOnDrop`] running, the build still finishes instead of stranding its worker.
    const MAX_HOLD: Duration = Duration::from_secs(30);
    /// The longest a test waits for a lane to reach the gate.
    const MAX_ENTER_WAIT: Duration = Duration::from_secs(10);

    #[derive(Default)]
    struct State {
        entered: usize,
        released: bool,
    }

    /// The gate a test's preview build waits at before rendering a photo (see `install`).
    #[derive(Default)]
    pub(crate) struct PreviewGate {
        state: Mutex<State>,
        opened: Condvar,
    }

    impl std::fmt::Debug for PreviewGate {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("PreviewGate").finish_non_exhaustive()
        }
    }

    impl PreviewGate {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        /// Called by a lane about to render a photo's first job; returns once the test opens the
        /// gate, or after `MAX_HOLD` so a lost test cannot strand the worker.
        pub(crate) fn enter(&self) {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.entered = st.entered.saturating_add(1);
            self.opened.notify_all();
            let deadline = Instant::now() + MAX_HOLD;
            while !st.released {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (next, _) = self.opened.wait_timeout(st, remaining).unwrap_or_else(|e| e.into_inner());
                st = next;
            }
        }

        /// Wait (at most `MAX_ENTER_WAIT`) until at least `n` lanes have reached the gate.
        pub(crate) fn wait_entered(&self, n: usize) -> bool {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let deadline = Instant::now() + MAX_ENTER_WAIT;
            loop {
                if st.entered >= n {
                    return true;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return false;
                }
                let (next, _) = self.opened.wait_timeout(st, remaining).unwrap_or_else(|e| e.into_inner());
                st = next;
            }
        }

        /// Open the gate: every lane waiting, or arriving later, passes without waiting.
        pub(crate) fn release(&self) {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.released = true;
            self.opened.notify_all();
        }
    }

    /// Opens the gate when dropped, wherever a test ends (assertion failure, panic, early return).
    pub(crate) struct ReleaseOnDrop(pub(crate) Arc<PreviewGate>);

    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    thread_local! {
        /// The gate for the next preview build started on this thread, taken by `build` so it is
        /// per invocation (never shared by two builds or two tests).
        static NEXT_GATE: std::cell::RefCell<Option<Arc<PreviewGate>>> = const { std::cell::RefCell::new(None) };
    }

    /// Have the next preview build started on this thread wait at `gate` before its first photo.
    pub(crate) fn install(gate: Arc<PreviewGate>) {
        NEXT_GATE.with(|g| *g.borrow_mut() = Some(gate));
    }

    /// Take the gate installed for this build, leaving none for later builds.
    pub(crate) fn take() -> Option<Arc<PreviewGate>> {
        NEXT_GATE.with(|g| g.borrow_mut().take())
    }

    thread_local! {
        /// The next build started on this thread fails to start its worker (a thread the system
        /// won't give), taken by `build`.
        static FAIL_SPAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Have the next build started on this thread fail to start its worker.
    pub(crate) fn fail_next_spawn() {
        FAIL_SPAWN.with(|f| f.set(true));
    }

    /// Whether this build's worker is to fail to start (once).
    pub(crate) fn take_fail_spawn() -> bool {
        FAIL_SPAWN.with(std::cell::Cell::take)
    }
}

/// One photo's work in a build: its id and its render jobs ([`jobs_for`]).
type PhotoJobs = (u64, Vec<RenderJob>);

/// The photo's original is an online-only placeholder of a cloud folder ([`crate::cloud_files`]):
/// the background preparation leaves it alone, since reading it downloads it. It is rendered when
/// it is shown, or by a build asked for.
fn online_only(jobs: &[RenderJob]) -> bool {
    jobs.first().is_some_and(|j| match &j.origin {
        lightcraft_catalog::Source::File { path } => crate::cloud_files::path_is_placeholder(std::path::Path::new(path)),
        _ => false,
    })
}

/// What came of one photo of a build.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Built {
    /// Built, there already, or failed: counted.
    Done,
    /// The camera profiles changed since its jobs were made: what was made of it, if anything, is not for those now.
    Outdated,
    /// The build is stopping: not counted.
    Stopped,
}

/// Build photo `id` from its `jobs`, and count how it went (all but done).
pub(crate) fn build_photo(state: &PreviewBuild, id: u64, jobs: Vec<RenderJob>, force: bool, light: &AtomicBool) -> Built {
    let made_with = jobs.first().and_then(|j| j.profiles).filter(|first| jobs.iter().all(|j| j.profiles == Some(*first)));
    // (before the file is read: a whole decode and render would be thrown away)
    if state.is_outdated(id, made_with) {
        return Built::Outdated;
    }
    if (!force && built_for(&jobs, Some(&state.sizes))) || (state.background && online_only(&jobs)) {
        state.skipped.fetch_add(1, Ordering::Relaxed);
        return Built::Done;
    }
    // (cancelled while another build was rendering it: not counted)
    let Some((held, shared)) = Building::wait(id, &jobs, || state.stopping()) else { return Built::Stopped };
    if state.stopping() {
        return Built::Stopped;
    }
    // (they changed during that wait)
    if state.is_outdated(id, made_with) {
        return Built::Outdated;
    }
    // another build was rendering this photo: what it made counts, if it made it (not
    // for a forced build, which renders every photo itself)
    if !force && shared && (held.is_none() || built_for(&jobs, Some(&state.sizes))) {
        state.shared.fetch_add(1, Ordering::Relaxed);
        return Built::Done;
    }
    #[cfg(test)]
    if let Some(gate) = &state.gate {
        gate.enter();
    }
    match crate::guard::catch("building previews", || state.render(jobs, force, light)).unwrap_or(Some(false)) {
        None => return Built::Stopped,
        // (they changed while it was read or rendered: its pictures are refused, or kept only for the profiles before)
        Some(_) if state.is_outdated(id, made_with) => return Built::Outdated,
        Some(true) => {}
        Some(false) => {
            state.failed.fetch_add(1, Ordering::Relaxed);
        }
    }
    Built::Done
}

/// Build every photo of `jobs` on `lanes` threads. `force`: render even the photos whose previews
/// are there. `task`: the build's own row (`None`: another job's row shows it, e.g. the import's
/// Getting photos ready).
fn run_all(jobs: Vec<PhotoJobs>, state: &PreviewBuild, task: Option<&TaskGuard>, lanes: usize, force: bool, light: &AtomicBool) {
    let queue = Mutex::new(jobs.into_iter().enumerate().collect::<BTreeMap<_, _>>());
    let work = || {
        loop {
            if state.stopping() {
                break;
            }
            // Keep the lane active from admission through publishing the photo's progress.
            let _lane = if state.background {
                if state.error().is_some() {
                    break;
                }
                let nothing_left = || queue.lock().unwrap_or_else(PoisonError::into_inner).is_empty();
                let Some(lane) = state.admit_background_lane(&nothing_left) else { break };
                Some(lane)
            } else {
                None
            };
            let next = {
                let mut q = queue.lock().unwrap_or_else(PoisonError::into_inner);
                state.next_index(&q).and_then(|i| q.remove(&i))
            };
            let Some((id, photo_jobs)) = next else { break };
            // A lane that stopped while waiting for the queue leaves this photo for a later build.
            if state.stopping() {
                break;
            }
            match build_photo(state, id, photo_jobs, force, light) {
                Built::Done => {}
                Built::Outdated => {
                    state.outdated.lock().unwrap_or_else(PoisonError::into_inner).push(id);
                    continue;
                }
                Built::Stopped => break,
            }
            // Publish the count and activity row in the same order across lanes.
            let _progress = state.lock_scan_hold();
            let done = state.done.fetch_add(1, Ordering::Relaxed).saturating_add(1);
            if let Some(task) = task {
                task.progress(done as u64, state.total as u64);
            }
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::scope(|sc| {
        for k in 1..lanes.max(1) {
            // a lane that can't start leaves its photos to the others (and to this thread)
            if std::thread::Builder::new().name(format!("previews-{k}")).spawn_scoped(sc, work).is_err() {
                break;
            }
        }
        work();
    });
    #[cfg(target_arch = "wasm32")]
    {
        let _ = lanes;
        work();
    }
}

/// A build on a worker, with what to ask for the photos it sets aside ([`PreviewBuild::again`]) once it has ended.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct FollowUp {
    pub build: Arc<PreviewBuild>,
    pub edge: Option<usize>,
    pub force: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl FollowUp {
    /// The build of the photos set aside, in the size and way the first one ran. It has a row of its own in any case: the
    /// job whose row showed the first build may be over by now.
    fn request(&self) -> Request {
        let ids = self.build.outdated.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut params = json!({"ids": ids, "force": self.force, "background": self.build.background});
        match self.edge {
            // (the standard size: asked for as such, so it fits the loupe as it is when the follow-up starts)
            Some(_) if self.build.sizes.minimum.is_some() => {}
            Some(edge) => params["edge"] = json!(edge),
            None => params["size"] = json!("full"),
        }
        Request { command: "library.buildPreviews".into(), params }
    }
}

/// Put a build of the photos each ended build set aside in the line for builds. The session does it, not the build's
/// worker: a build stopped until then has none, and neither has one of a library closed since (its photo ids are
/// another library's by now).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn line_up_follow_ups(s: &mut Session) {
    let ended: Vec<FollowUp> = s.follow_ups.extract_if(.., |f| f.build.finished.load(Ordering::Acquire)).collect();
    for f in ended.into_iter().filter(|f| f.build.again() > 0) {
        let (kind, label) = row_of(f.build.what, f.build.background);
        // (the line is full: it is asked again when it is looked at next)
        match s.activity.enqueue(kind, label, f.request()) {
            Ok((id, _)) => s.queued_follow_ups.push((id, f.build)),
            Err(_) => s.follow_ups.push(f),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Session {
    /// No build follows for the photos that builds have set aside so far: the library closes, or every task is cancelled
    /// (one waiting build of them cancelled by its id: [`Session::cancel_follow_up`]).
    /// Also of a build whose follow-up is in the line already, which is cleared next: the end of that build may not have
    /// been announced yet ([`Session::take_unreported_builds`]).
    pub(crate) fn drop_follow_ups(&mut self) {
        let follow_ups = self.follow_ups.drain(..).map(|f| f.build);
        let queued = self.queued_follow_ups.drain(..).map(|(_, build)| build);
        for build in follow_ups.chain(queued).chain(self.unreported_builds.iter().cloned()).chain(self.preview_build.clone()) {
            build.nothing_follows.store(true, Ordering::Relaxed);
        }
    }

    /// Task `id` was taken out of the line ([`crate::activity::Activity::cancel`]): when it was the follow-up of a build,
    /// nothing follows that build's photos any more, and the build stops saying so.
    pub(crate) fn cancel_follow_up(&mut self, id: u64) {
        if let Some(at) = self.queued_follow_ups.iter().position(|(queued, _)| *queued == id) {
            let (_, build) = self.queued_follow_ups.remove(at);
            build.nothing_follows.store(true, Ordering::Relaxed);
        }
    }
}

/// Whether a waiting `request` would be refused now, its lane free as it looks: a build without a row of its own
/// (another job's row shows it) runs, and does not give way to it. It keeps its place until that build has ended.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn held_back(s: &Session, request: &Request) -> bool {
    // (`background` of a smart preview build only says that it runs on a worker)
    let background = request.command == "library.buildPreviews" && request.params.get("background").and_then(Value::as_bool) == Some(true);
    give_way(s, background).1
}

/// How often a build that is waited for makes the jobs of the photos it set aside again, the camera profiles changing
/// each time.
const REMADE_AT_MOST: usize = 3;

/// The minimum size the loupe needs. A preview already on disk at this size still serves,
/// even if a new build would round up to a larger [`preview_step`].
pub fn standard_edge(s: &Session) -> usize {
    STANDARD_EDGE.max(s.loupe_edge.min(8192))
}

/// Build in 512 px steps so a little more canvas can use the same files after a restart.
/// Only automatic sizes round up. The original size and an explicit edge still cap the render.
pub(crate) fn preview_step(edge: usize) -> usize {
    edge.clamp(STANDARD_EDGE, 8192).next_multiple_of(512)
}

/// What starts a build once its photos' jobs are planned.
pub(crate) struct Launch {
    pub edge: Option<usize>,
    /// Smallest acceptable cached view for an automatic build. Explicit sizes are exact.
    pub minimum: Option<usize>,
    pub background: bool,
    pub force: bool,
    /// `false`: the job that asked shows the progress in its own row.
    pub row: bool,
    pub wait: bool,
    /// Where the user is (photo, stepping backward): the build goes from there.
    pub from: Option<(lightcraft_catalog::PhotoId, bool)>,
    /// Tests: this invocation's gate, consumed when the request comes in so that an early error
    /// cannot attach it to a later build.
    #[cfg(test)]
    pub gate: Option<Arc<test_gate::PreviewGate>>,
}

/// The photos of a background build whose jobs are planned a slice at a time ([`jobs_for`] costs
/// each photo a settings hash and a cache key: all of a big view in one frame is seconds), by
/// [`Session::prep_tick`], which starts the build once every photo is planned. The plan holds the build's row in
/// the activity stack from its start (a big view takes seconds to plan, and the row says the preparation is under
/// way: no count yet, the amount of work not being known), and its ✕ sets the flag [`BuildPlan::cancelled`] reads.
/// The build that follows takes over the same row and flag.
pub(crate) struct BuildPlan {
    ids: Arc<[lightcraft_catalog::PhotoId]>,
    /// Plan only the photos [`crate::prep::marked`] says are (the "marked" scope).
    marked_only: bool,
    edge: Option<usize>,
    /// The jobs render at `edge` rounded up to the next [`preview_step`] (an automatic size), not at `edge` itself.
    round_up: bool,
    next: usize,
    /// Photos the build is for (marked ones only, in the "marked" scope), planned or not yet.
    pub selected: usize,
    jobs: Vec<PhotoJobs>,
    /// The view's [`crate::prep::Prepared`] marker, a photo added as it is planned.
    marker: crate::prep::ViewMarker,
    task: TaskGuard,
    cancel: Arc<AtomicBool>,
}

/// Photos planned in one slice (one frame), at most.
pub(crate) const PLAN_SLICE: usize = 256;
/// Photos looked at in one slice, planned or not (a "marked" scope skips most of the view).
const PLAN_LOOKED_AT: usize = 8192;
/// A slice stops after this long, once it has done a few photos' worth.
const PLAN_SLICE_TIME: std::time::Duration = std::time::Duration::from_millis(3);

impl BuildPlan {
    /// `sig`: the view's signature, which its marker starts from.
    pub(crate) fn new(
        s: &Session,
        ids: Arc<[lightcraft_catalog::PhotoId]>,
        marked_only: bool,
        edge: Option<usize>,
        round_up: bool,
        sig: u64,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let task = s.activity.start("previews", BACKGROUND_LABEL, Cancel::Flag(cancel.clone()));
        let marker = crate::prep::ViewMarker::new(sig);
        BuildPlan { ids, marked_only, edge, round_up, next: 0, selected: 0, jobs: Vec::new(), marker, task, cancel }
    }

    /// The marker of the photos planned so far ([`crate::prep::prepared_marker`] of the view once all are).
    pub(crate) fn view_marker(&self) -> u64 {
        self.marker.finish()
    }

    /// The row's ✕ was pressed: the plan is to end.
    pub(crate) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub(crate) fn task_handle(&self) -> TaskHandle {
        self.task.handle()
    }

    pub(crate) fn edge(&self) -> Option<usize> {
        self.edge
    }

    /// Whether any of `sorted` (ids in ascending order) is a photo the plan has gone over already (its jobs are
    /// planned, or it was skipped as not marked), in one pass over those photos however many ids are asked about.
    pub(crate) fn reached_any(&self, sorted: &[lightcraft_catalog::PhotoId]) -> bool {
        self.ids.iter().take(self.next).any(|p| sorted.binary_search(p).is_ok())
    }

    /// Plan up to `slice` more photos (and no more than a few ms of work). `true`: all are planned.
    pub(crate) fn advance(&mut self, s: &mut Session, slice: usize) -> bool {
        let start = web_time::Instant::now();
        let edge = self.edge().map(|edge| if self.round_up { preview_step(edge) } else { edge });
        let (mut planned, mut looked_at) = (0usize, 0usize);
        while let Some(&id) = self.ids.get(self.next) {
            if planned >= slice || looked_at >= PLAN_LOOKED_AT {
                return false;
            }
            // (a clock read every 64 photos: a few photos' worth of work is never cut short)
            if looked_at % 64 == 63 && start.elapsed() >= PLAN_SLICE_TIME {
                return false;
            }
            self.next += 1;
            looked_at += 1;
            if self.marked_only && !crate::prep::marked(s, id) {
                continue;
            }
            self.selected += 1;
            planned += 1;
            self.marker.add(s, id);
            #[cfg(test)]
            {
                s.prep.planned += 1;
            }
            let jobs = jobs_for(s, id, edge);
            if !jobs.is_empty() {
                self.jobs.push((id.0, jobs));
            }
        }
        true
    }
}

/// Start the build of a finished plan (the same as `library.buildPreviews` of the same photos).
pub(crate) fn start_planned(s: &mut Session, plan: BuildPlan, launch: Launch) -> Result<Value> {
    let (gives_way, busy) = give_way(s, launch.background);
    if busy || line_ahead(s) {
        return Err(bad("library.buildPreviews", REFUSED));
    }
    // (the plan's row and its flag carry on as the build's: the build counts from here)
    launch_build(s, plan.jobs, launch, gives_way, Some((plan.task, plan.cancel)))
}

/// The background preparation gives way to a build that was asked for; nothing replaces a build
/// that was asked for (it carries on, and the photos it built are skipped by the next). The
/// background one is stopped only once the request is known to be good (in [`launch_build`]): a
/// request with bad ids leaves it running (CodeRabbit on #3544). Returns the build giving way,
/// if any, and whether a build runs that does not give way (`busy`: the request is
/// refused, or waits in line).
fn give_way(s: &Session, background: bool) -> (Option<Arc<PreviewBuild>>, bool) {
    match s.preview_build.as_ref().filter(|b| b.running()) {
        Some(b) if b.background && !background => (Some(b.clone()), false),
        Some(_) => (None, true),
        None => (None, false),
    }
}

fn build(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.buildPreviews";
    // tests: this invocation's gate, consumed here so an early error cannot attach it to a later build
    #[cfg(test)]
    let gate = test_gate::take();
    let (edge, minimum) = match str_param(p, "size").unwrap_or("standard") {
        "standard" => match p.get("edge").and_then(Value::as_u64) {
            Some(edge) => (Some(edge.clamp(256, 8192) as usize), None),
            None => {
                let need = standard_edge(s);
                (Some(preview_step(need)), Some(need))
            }
        },
        "full" | "1:1" => (None, None),
        other => return Err(bad(C, format!("unknown size `{other}` (standard|full)"))),
    };
    let background = p.get("background").and_then(Value::as_bool).unwrap_or(false);
    let force = p.get("force").and_then(Value::as_bool).unwrap_or(false);
    let queue = queue_param(p);
    let launch = Launch {
        edge,
        minimum,
        background,
        force,
        row: p.get("row").and_then(Value::as_bool).unwrap_or(true),
        wait: p.get("wait").and_then(Value::as_bool).unwrap_or(false) || cfg!(target_arch = "wasm32"),
        from: p
            .get("from")
            .and_then(Value::as_u64)
            .map(|at| (lightcraft_catalog::PhotoId(at), p.get("backward").and_then(Value::as_bool).unwrap_or(false))),
        #[cfg(test)]
        gate,
    };
    let (gives_way, busy) = give_way(s, background);
    // (nor ahead of builds already waiting: the line starts them after this command, in the order asked; the build
    // `start_waiting` is starting itself is not held back by the line it came out of)
    if !queue && (busy || line_ahead(s)) {
        return Err(bad(C, REFUSED));
    }
    // explicit ids, else the selected photos (more than one: as the menu says), else everything in
    // view (a single photo selected is the one open, not a choice of photos: "Visible" in the menu)
    let ids = if p.get("ids").is_some() || p.get("id").is_some() || (!background && s.selection.ids.len() > 1) {
        s.targets(p)?
    } else {
        s.visible_cloned()
    };
    if queue && let Some(queued) = wait_in_line(s, C, p, "", busy, &request_for(C, p, &ids)) {
        return queued;
    }
    let jobs: Vec<PhotoJobs> = ids.iter().map(|id| (id.0, jobs_for(s, *id, edge))).filter(|j| !j.1.is_empty()).collect();
    launch_build(s, jobs, launch, gives_way, None)
}

/// Run the build of `jobs` as `launch` says, on a worker (or here with `wait`). `adopted`: the row and cancel flag of
/// the plan these jobs were planned by, which the build carries on (no second row, and the ✕ it has had stays good).
fn launch_build(
    s: &mut Session,
    jobs: Vec<PhotoJobs>,
    launch: Launch,
    gives_way: Option<Arc<PreviewBuild>>,
    adopted: Option<(TaskGuard, Arc<AtomicBool>)>,
) -> Result<Value> {
    let (edge, background, force, row, wait, from) = (launch.edge, launch.background, launch.force, launch.row, launch.wait, launch.from);
    let order = jobs.iter().map(|j| j.0).collect();
    let develops_raw = |id: &u64| s.catalog.photo(lightcraft_catalog::PhotoId(*id)).is_some_and(|p| p.develops_raw());
    let raws = jobs.iter().map(|j| j.0).filter(develops_raw).collect();
    // Each job already caps its view at the original's size. An explicit selection
    // needs room for those photos only, even when it asks for the largest edge.
    let planned = if edge.is_some() {
        jobs.iter()
            .flat_map(|(_, jobs)| jobs)
            .filter(|j| j.view_cache.is_some())
            .map(|j| crate::media::preview_extra_bytes(j.request.max_w.max(j.request.max_h)))
            .sum()
    } else {
        0
    };
    // Full-size builds don't participate in the standard preview budget.
    let views = edge.map(|_| s.prep.view_edges.clone());
    let sizes = BuildSizes { minimum: launch.minimum, step: edge, planned, views, ..Default::default() };
    let (adopted_task, cancel) = adopted.map_or_else(|| (None, Arc::default()), |(task, cancel)| (Some(task), cancel));
    #[cfg_attr(not(test), allow(unused_mut))]
    let mut build_state =
        PreviewBuild { total: jobs.len(), automatic: adopted_task.is_some(), background, order, raws, cancel, sizes, ..Default::default() };
    #[cfg(test)]
    {
        build_state.gate = launch.gate;
    }
    let state = Arc::new(build_state);
    if let Some((at, backward)) = from {
        state.focus_on(at, backward);
    }
    // A standard build can accept a larger cached view even if it didn't
    // have to reserve any extra space for new renders.
    if edge.is_some() && state.total > 0 {
        s.prep.reservations.push(state.clone());
    }
    s.fit_disk_cache();
    let task = match adopted_task {
        Some(task) => {
            task.progress(0, state.total as u64);
            Some(task)
        }
        None => row.then(|| task_for(s, &state)),
    };
    let run = Running { task, state: state.clone() };
    // the background preparation leaves most of the machine to the photo on screen and the user
    let lanes = if background { crate::prep::background_lanes() } else { lanes(jobs.len(), edge.is_none()) };
    let light = s.prep.light.clone();
    if wait {
        set_current(s, state.clone(), gives_way);
        run_all(jobs, &state, run.task.as_ref(), lanes, force, &light);
        for _ in 0..REMADE_AT_MOST {
            if state.again() == 0 {
                break;
            }
            let ids = state.take_outdated();
            let jobs = ids.into_iter().map(|id| (id, jobs_for(s, lightcraft_catalog::PhotoId(id), edge))).collect();
            run_all(jobs, &state, run.task.as_ref(), lanes, force, &light);
        }
        if !state.stopping() {
            state.give_up_outdated();
        }
        state.finished.store(true, Ordering::Release);
        drop(run);
        s.finish_preview_budget();
        return Ok(state.json());
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        const C: &str = "library.buildPreviews";
        // (the background preparation starts over by itself when its build ends with some not done)
        if !state.automatic {
            s.follow_ups.push(FollowUp { build: state.clone(), edge, force });
        }
        let work = move || {
            run_all(jobs, &run.state, run.task.as_ref(), lanes, force, &light);
            run.state.finished.store(true, Ordering::Release);
        };
        // the row stays while the worker runs (it is dropped with the closure, however that ends)
        #[cfg(test)]
        let started = if test_gate::take_fail_spawn() {
            drop(work);
            Err(std::io::Error::other("no thread (test)"))
        } else {
            std::thread::Builder::new().name("lc-build-previews".into()).spawn(work)
        };
        #[cfg(not(test))]
        let started = std::thread::Builder::new().name("lc-build-previews".into()).spawn(work);
        if let Err(e) = started {
            // never started: its space is given back, and the build it was to replace carries on
            state.finished.store(true, Ordering::Release);
            s.finish_preview_budget();
            return Err(bad(C, format!("could not start: {e}")));
        }
        set_current(s, state.clone(), gives_way);
    }
    Ok(state.json())
}

#[cfg(not(target_arch = "wasm32"))]
mod recovery;

/// Original readings from successful Smart Preview writes, applied on the session thread.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Default)]
pub(crate) struct SmartWhites(Arc<SmartWhiteQueue>);

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct SmartWhiteQueue {
    recovery: Option<Arc<recovery::Recovery>>,
    /// Held by a worker (after [`SMART_WRITE`]) for each write, unlink or marker in the Smart Previews folder, and
    /// by the session thread, alone, while it retires that folder: see [`SMART_WRITE`] for the order.
    gate: Mutex<()>,
    updates: Mutex<Vec<SmartWhite>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl SmartWhites {
    // Keep proxy writes and their catalog updates together across a library or folder change.
    // Frame drains only take the updates lock, so they never wait for disk I/O.
    fn publication(&self) -> MutexGuard<'_, ()> {
        self.0.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The gate for the session thread. It waits a little: an ordinary proxy write takes milliseconds and must not
    /// make a quit skip its final save, while a hung drive must not freeze the session thread.
    pub(crate) fn try_publication(&self) -> Result<MutexGuard<'_, ()>> {
        let started = web_time::Instant::now();
        loop {
            match self.0.gate.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(std::sync::TryLockError::Poisoned(err)) => return Ok(err.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) if started.elapsed() < GATE_WAIT => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(crate::EngineError::Other("Smart Previews is updating its folder. Try again when it finishes.".into()));
                }
            }
        }
    }
}

/// How long the session thread waits for a worker to leave the gate ([`SmartWhites::try_publication`]).
#[cfg(not(target_arch = "wasm32"))]
const GATE_WAIT: std::time::Duration = std::time::Duration::from_millis(if cfg!(test) { 500 } else { 2000 });

#[cfg(not(target_arch = "wasm32"))]
struct SmartWhiteTarget {
    id: lightcraft_catalog::PhotoId,
    hash: String,
    previous: Option<(f64, f64)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl SmartWhiteTarget {
    fn new(media: &crate::media::MediaCache, photo: &lightcraft_catalog::Photo) -> Option<Self> {
        let hash = super::missing::stored_hash(photo)?;
        can_learn_smart_white(media, photo).then(|| Self { id: photo.id, hash: hash.to_owned(), previous: photo.as_shot_wb })
    }
}

/// Every photo that can learn from a verified write of each proxy the `wanted` photos use, by the proxy's write path.
/// It covers the whole catalog: a copy left out of a build keeps the proxy afterwards without decoding anything.
#[cfg(not(target_arch = "wasm32"))]
fn smart_whites_by_path<'a>(
    s: &Session,
    dir: &Path,
    wanted: impl Iterator<Item = &'a lightcraft_catalog::Photo>,
) -> std::collections::HashMap<PathBuf, Arc<[SmartWhiteTarget]>> {
    let hashes: std::collections::HashSet<&str> = wanted.filter_map(super::missing::stored_hash).collect();
    if hashes.is_empty() {
        return Default::default();
    }
    let mut targets = std::collections::HashMap::<PathBuf, Vec<SmartWhiteTarget>>::new();
    for photo in s.catalog.photos() {
        if !matches!(photo.source, lightcraft_catalog::Source::File { .. })
            || !super::missing::stored_hash(photo).is_some_and(|hash| hashes.contains(hash))
        {
            continue;
        }
        if let Some(target) = SmartWhiteTarget::new(&s.media, photo) {
            targets.entry(crate::smart::PreviewPath::new(dir, photo).write_path().to_owned()).or_default().push(target);
        }
    }
    targets.into_iter().map(|(path, targets)| (path, targets.into())).collect()
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(serde::Serialize, serde::Deserialize)]
struct SmartWhite {
    id: lightcraft_catalog::PhotoId,
    version: u32,
    proxy: String,
    previous: Option<(f64, f64)>,
    read: (f64, f64),
}

#[cfg(not(target_arch = "wasm32"))]
fn can_learn_smart_white(media: &crate::media::MediaCache, photo: &lightcraft_catalog::Photo) -> bool {
    // Proxy pixels use the file's own colour, which cannot supply a resolved DCP's as-shot white.
    photo.develops_raw() && !photo.relative_wb() && media.camera_profile_of(photo).is_none()
}

#[cfg(not(target_arch = "wasm32"))]
impl Session {
    pub(crate) fn apply_smart_whites(&mut self) {
        let updates = std::mem::take(&mut *self.smart_whites.0.updates.lock().unwrap_or_else(PoisonError::into_inner));
        for update in updates {
            if let Err(e) = self.apply_smart_white(update) {
                log::warn!("as-shot white balance not recorded: {e}");
            }
        }
    }

    fn apply_smart_white(&mut self, update: SmartWhite) -> crate::Result<()> {
        let SmartWhite { id, version, proxy, previous, read } = update;
        let Some(photo) = self.catalog.photo(id) else { return Ok(()) };
        // The original, decoder, profile or reading may have changed since verification.
        if version != crate::smart::SOURCE_VERSION
            || photo.as_shot_wb != previous
            || !can_learn_smart_white(&self.media, photo)
            || crate::smart::file_name(photo) != proxy
            || !read.0.is_finite()
            || !read.1.is_finite()
        {
            return Ok(());
        }
        self.apply_system(lightcraft_catalog::Op::SetAsShotWb { id, wb: Some(read) })
    }
}

/// One proxy job, including its compatible older identity and applicable versions.
#[cfg(not(target_arch = "wasm32"))]
struct SmartJob {
    /// The photos a verified build of this job's proxy teaches ([`smart_whites_by_path`]).
    whites: Arc<[SmartWhiteTarget]>,
    refresh_only: bool,
    /// Whether an original is online only: a refresh leaves it alone, since reading it downloads it.
    online_only: fn(&Path) -> bool,
    id: lightcraft_catalog::PhotoId,
    path: crate::smart::PreviewPath,
    source: Option<crate::media::SourceRef>,
    ages: Ages,
    availability: crate::smart::Availability,
}

/// Shared with catalog edits for the lifetime of a discard. A worker holds this
/// lock through each unlink so Undo and a library switch cannot overtake the decision.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug)]
pub(crate) struct DiscardRetention {
    dir: std::path::PathBuf,
    selected: std::collections::HashSet<lightcraft_catalog::PhotoId>,
    candidates: std::collections::HashSet<std::path::PathBuf>,
    held_by: std::collections::HashMap<lightcraft_catalog::PhotoId, Vec<std::path::PathBuf>>,
    counts: std::collections::HashMap<std::path::PathBuf, usize>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DiscardRetention {
    pub(crate) fn refresh(&mut self, catalog: &lightcraft_catalog::Catalog, ids: impl Iterator<Item = lightcraft_catalog::PhotoId>) {
        for id in ids {
            self.update(id, catalog.photo(id).map(|p| &**p));
        }
    }

    /// Never wait for a removable drive on the command or UI thread.
    pub(crate) fn for_edit(lock: &std::sync::Mutex<Self>) -> crate::Result<std::sync::MutexGuard<'_, Self>> {
        match lock.try_lock() {
            Ok(guard) => Ok(guard),
            Err(std::sync::TryLockError::Poisoned(err)) => Ok(err.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                Err(crate::EngineError::Other("Discard Smart Previews is removing a file. Try again when it finishes.".into()))
            }
        }
    }

    fn new(
        dir: &std::path::Path,
        selected: std::collections::HashSet<lightcraft_catalog::PhotoId>,
        jobs: &[SmartJob],
        catalog: &lightcraft_catalog::Catalog,
    ) -> Self {
        let candidates = jobs.iter().flat_map(|job| job.path.candidates()).collect();
        let mut retention = Self { dir: dir.to_path_buf(), selected, candidates, held_by: Default::default(), counts: Default::default() };
        if !retention.candidates.is_empty() {
            for p in catalog.photos() {
                retention.update(p.id, Some(p));
            }
        }
        retention
    }

    pub(crate) fn update(&mut self, id: lightcraft_catalog::PhotoId, photo: Option<&lightcraft_catalog::Photo>) {
        if let Some(previous) = self.held_by.remove(&id) {
            for path in previous {
                if let std::collections::hash_map::Entry::Occupied(mut count) = self.counts.entry(path) {
                    *count.get_mut() -= 1;
                    if *count.get() == 0 {
                        count.remove();
                    }
                }
            }
        }
        if self.selected.contains(&id) {
            return;
        }
        if let Some(p) = photo.filter(|p| matches!(p.source, lightcraft_catalog::Source::File { .. })) {
            let paths: Vec<_> =
                crate::smart::PreviewPath::new(&self.dir, p).candidates().into_iter().filter(|p| self.candidates.contains(p)).collect();
            for path in &paths {
                *self.counts.entry(path.clone()).or_default() += 1;
            }
            if !paths.is_empty() {
                self.held_by.insert(id, paths);
            }
        }
    }
}

/// DNG tone fits also go stale, although DNGs keep their own matrix and Kelvin white-balance scale.
/// So do preview-only raws: their proxy is the embedded JPEG, read in the colour space the raw
/// declares, which a look version bump can change too (#2654).
#[cfg(not(target_arch = "wasm32"))]
fn preview_fitted_look(photo: &lightcraft_catalog::Photo) -> bool {
    photo.fitted_look()
        || (photo.develops_raw() && photo.format.eq_ignore_ascii_case("DNG"))
        || (photo.kind == lightcraft_catalog::MediaKind::Raw && photo.preview_only.is_some())
}

/// What a photo's proxy can be out of date for: the camera-look fit, when the photo takes the per-file camera look
/// (`camera_preview::file_local_look`, [`lightcraft_catalog::Photo::fitted_look`]), and the raw decode
/// ([`crate::smart::SOURCE_VERSION`]), when it is a raw developed from its sensor data
/// ([`lightcraft_catalog::Photo::develops_raw`]). Every photo can also be stale for Compact encoding, and one whose
/// camera has measured looks ([`crate::camera_looks::for_photo`]) for the encoding that stores their colour facts.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
struct Ages {
    look: bool,
    source: bool,
    measured: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Ages {
    fn of(p: &lightcraft_catalog::Photo) -> Ages {
        Ages { look: preview_fitted_look(p), source: p.develops_raw(), measured: !crate::camera_looks::for_photo(p).is_empty() }
    }
    /// Whether the complete proxy at `path` is out of date in a way that applies to this photo: for the look (an older
    /// fit, or an older encoding, [`crate::smart::is_stale_for`]) or for the raw decode.
    fn stale(self, path: &std::path::Path) -> bool {
        crate::smart::is_stale_for(path, self.look, self.measured) || (self.source && crate::smart::source_stale(path))
    }
}

/// Serializes proxy writes across workers. Pixel decoding and encoding run outside the lock.
///
/// Lock order: a worker takes this, then its library's gate ([`SmartWhiteQueue`]), and holds both for every write,
/// unlink or marker in the folder ([`FolderEpoch::lock`]). To retire a folder, the session thread takes only the
/// gate, and never takes this one while it holds the gate, so the two cannot deadlock.
#[cfg(not(target_arch = "wasm32"))]
static SMART_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Captured with a job's folder. Location changes, library switches and closing advance it under the library's gate.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct FolderEpoch {
    shared: Arc<AtomicU64>,
    seen: u64,
    /// The library's gate and learned readings, as they were when the folder was captured.
    whites: SmartWhites,
}

#[cfg(not(target_arch = "wasm32"))]
impl FolderEpoch {
    fn capture(s: &Session) -> Self {
        let shared = s.media.smart_folder_epoch.clone();
        let seen = shared.load(Ordering::SeqCst);
        Self { shared, seen, whites: s.smart_whites.clone() }
    }

    /// The locks every write, unlink or marker in the folder holds: [`SMART_WRITE`], then the library's gate.
    /// [`FolderEpoch::check`] after taking them stays true until they are released.
    fn lock(&self) -> (MutexGuard<'static, ()>, MutexGuard<'_, ()>) {
        let one = SMART_WRITE.lock().unwrap_or_else(PoisonError::into_inner);
        (one, self.whites.publication())
    }

    fn check(&self) -> std::result::Result<(), String> {
        if self.shared.load(Ordering::SeqCst) != self.seen {
            return Err("The Smart Previews folder changed. Try again.".into());
        }
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn retire_smart_folder(s: &Session, _gate: &MutexGuard<'_, ()>) {
    s.media.smart_folder_epoch.fetch_add(1, Ordering::SeqCst);
}

/// Detect removal or replacement while a worker was outside SMART_WRITE validating or decoding.
#[cfg(not(target_arch = "wasm32"))]
#[derive(PartialEq, Eq)]
struct ProxyIdentity {
    size: u64,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    file: (u64, u64),
}

#[cfg(not(target_arch = "wasm32"))]
fn proxy_identities(paths: &[PathBuf]) -> std::result::Result<Vec<Option<ProxyIdentity>>, String> {
    paths
        .iter()
        .map(|path| {
            let read = || -> std::io::Result<ProxyIdentity> {
                let info = std::fs::metadata(path)?;
                Ok(ProxyIdentity {
                    size: info.len(),
                    modified: info.modified()?,
                    created: info.created().ok(),
                    #[cfg(unix)]
                    file: {
                        use std::os::unix::fs::MetadataExt;
                        (info.dev(), info.ino())
                    },
                })
            };
            match read() {
                Ok(identity) => Ok(Some(identity)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("{}: {e}", path.display())),
            }
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn check_proxy_write(folder: &FolderEpoch, candidates: &[PathBuf], before: &[Option<ProxyIdentity>]) -> std::result::Result<(), String> {
    folder.check()?;
    if proxy_identities(candidates)?.as_slice() != before {
        return Err("A Smart Preview changed while it was being checked. Try again.".into());
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn write_smart(dir: &Path, path: &Path, bytes: &[u8], lens_key: u64) -> std::result::Result<(), String> {
    let parent = path.parent().ok_or_else(|| format!("{}: no parent folder", path.display()))?;
    // Only create the leaf shard: do not recreate a missing external drive.
    if !parent.is_dir() {
        std::fs::create_dir(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    crate::smart::invalidate_look_check_for_write(dir, lens_key)?;
    lightcraft_catalog::safe_file::write_atomic(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// [`write_smart`] for a proxy built from its original: the catalog also learns that original's as-shot white balance
/// (`read`, from a verified decode) for every photo in `targets`. The caller holds [`FolderEpoch::lock`].
#[cfg(not(target_arch = "wasm32"))]
fn write_smart_preview(
    dir: &Path,
    path: &Path,
    bytes: &[u8],
    lens_key: u64,
    read: Option<(f64, f64)>,
    targets: &[SmartWhiteTarget],
    folder: &FolderEpoch,
) -> std::result::Result<(), String> {
    let updates: Vec<SmartWhite> = match (read, path.file_name().and_then(|name| name.to_str())) {
        (Some(read), Some(proxy)) if read.0.is_finite() && read.1.is_finite() => targets
            .iter()
            .filter(|target| target.previous != Some(read))
            .map(|target| SmartWhite {
                id: target.id,
                version: crate::smart::SOURCE_VERSION,
                proxy: proxy.to_owned(),
                previous: target.previous,
                read,
            })
            .collect(),
        _ => Vec::new(),
    };
    // A verified original is authoritative even if interrupted before the proxy rename.
    if !updates.is_empty()
        && let Some(recovery) = &folder.whites.0.recovery
    {
        // The record only makes the reading survive a crash: a failure to keep it must not stop the proxy, and the
        // reading is still queued for this session.
        if let Err(e) = recovery.remember(&updates) {
            log::warn!("smart previews: the white balance reading is not safe from a crash: {e}");
        }
    }
    write_smart(dir, path, bytes, lens_key)?;
    folder.whites.0.updates.lock().unwrap_or_else(PoisonError::into_inner).extend(updates);
    Ok(())
}

/// What a build says of an original whose content no longer matches the one the catalog knows.
#[cfg(not(target_arch = "wasm32"))]
const ORIGINAL_DIFFERS: &str = "the original changed on disk; use Reload from Disk, then build again";

/// What a build says of an original that cannot be read (offline, moved or deleted).
#[cfg(not(target_arch = "wasm32"))]
const ORIGINAL_UNAVAILABLE: &str = "original unavailable; reconnect it and use Build Smart Previews";

/// What a refresh nobody asked for says of an original that is only in the cloud.
#[cfg(not(target_arch = "wasm32"))]
const ORIGINAL_ONLINE_ONLY: &str = "the original is online only";

/// Decode a job's source. With `hash` (a reading is to be learned from it), the original must still hold that content.
#[cfg(not(target_arch = "wasm32"))]
fn load_original(source: crate::media::SourceRef, hash: Option<&str>) -> std::result::Result<crate::media::DecodedSource, String> {
    let Some(hash) = hash else { return source.load_source() };
    let crate::media::SourceRef::File { path, .. } = &source else {
        return Err("cannot verify the original; use Reload from Disk".into());
    };
    // Verification cannot tell an unreadable file from a changing one; trying again does not help while it is offline.
    // `open_regular` neither waits for a FIFO's writer nor accepts a directory.
    if crate::read_file::open_regular(path).is_err() {
        return Err(ORIGINAL_UNAVAILABLE.into());
    }
    crate::import::with_verified_source_or(path, hash, Some(ORIGINAL_DIFFERS), || source.load_source())
}

/// The as-shot white balance a decode of a raw original states on the Kelvin scale.
#[cfg(not(target_arch = "wasm32"))]
fn as_shot_reading(source: &crate::media::DecodedSource) -> Option<(f64, f64)> {
    let info = source.info_or(Default::default());
    (info.raw && !info.relative_wb).then_some((info.as_shot_temp, info.as_shot_tint))
}

/// What Build / Discard Smart Previews did.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct SmartCounts {
    /// Proxies there now (complete ones kept, missing or damaged ones written).
    built: usize,
    /// Of those, damaged ones (cut short by a crash or a full drive) that were rebuilt.
    repaired: usize,
    /// Of those, proxies written by an older camera-look fit (or, for raws, raw decode) that were rebuilt from their
    /// online originals.
    refreshed: usize,
    /// Of those kept as they were: out of date, but the original can't be read now (offline), or a refresh would
    /// download it (online only), so the stored look stays and the next build with the original there rebuilds them.
    stale_kept: usize,
    /// Of those kept as they were: written by a newer build (a look, encode or raw decode version above this build's).
    newer_kept: usize,
    removed: usize,
    /// `[[id, why]]`
    failed: Vec<(lightcraft_catalog::PhotoId, String)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl SmartCounts {
    fn fail(&mut self, id: lightcraft_catalog::PhotoId, why: String, state: Option<(&PreviewBuild, &TaskGuard)>) {
        if let Some((st, _)) = state {
            st.failed.fetch_add(1, Ordering::Relaxed);
            *st.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(why.clone());
        }
        self.failed.push((id, why));
    }
}

/// `source` if it reads the photo's original, else `None`. A source decoded from a smart preview
/// (it now carries the proxy's stored facts), a proxy standing in for an offline original, and the
/// proxy fallback of a file source are not the original: building or repairing a proxy from one
/// of them would stamp its older look as current.
#[cfg(not(target_arch = "wasm32"))]
fn original_only(source: crate::media::SourceRef) -> Option<crate::media::SourceRef> {
    use crate::media::SourceRef;
    match source {
        // (a smart preview keeps the file's own colour: an imported camera profile is applied when the original is read)
        SourceRef::File { path, max_edge, loader, denoise, outliers, infrared, lens, .. } => {
            Some(SourceRef::File { path, max_edge, loader, fallback: None, denoise, camera_profile: None, outliers, infrared, lens, reduced: None })
        }
        SourceRef::Loaded(d) if d.info.is_some() && !d.from_proxy && !d.reduced => Some(SourceRef::Loaded(d)),
        source @ SourceRef::Demo { .. } => Some(source),
        _ => None,
    }
}

/// The file-system half of Build / Discard Smart Previews (runs on a worker thread in the app).
/// `custom`: the folder was chosen (on another drive, perhaps): it must be there, it is never
/// recreated. With `state`, progress and cancel.
#[cfg(not(target_arch = "wasm32"))]
fn smart_run(
    dir: &Path,
    custom: bool,
    discard: Option<&Mutex<DiscardRetention>>,
    jobs: Vec<SmartJob>,
    state: Option<(&PreviewBuild, &TaskGuard)>,
    folder: &FolderEpoch,
) -> std::result::Result<SmartCounts, String> {
    if discard.is_none() {
        let _locks = folder.lock();
        folder.check()?;
        // a chosen folder on another drive must be there: never recreate it on this one
        if custom {
            crate::smart::check_writable(dir)?;
        } else {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
    }
    Ok(smart_jobs(dir, discard, jobs, state, folder))
}

/// A promotion from preview-only to sensor decoding must not leave an offline edit on pixels of
/// the wrong interpretation. An ORF keeps its offline edit usable by a replacement sensor proxy
/// (`with_orf`; a Reload leaves ORFs as they are). For another RAW, a content-only proxy without
/// decoder facts could hold the embedded preview's pixels, which the catalog's new sensor
/// interpretation would otherwise adopt: a verified sensor proxy replaces it first. A failed
/// replacement defers the promotion. A chosen folder that can't be read defers only an ORF, whose
/// preview-derived proxy there is still to be moved: another RAW is promoted without a replacement,
/// and the recorded promotion keeps a facts-less file there out of use. `destination` is the file
/// the probe read when the photo is not yet recorded there (Relink); the original is read from it.
/// Capture only file references here. All file checks and decoding run on the worker.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn promotion_upgrade(
    s: &mut Session,
    id: lightcraft_catalog::PhotoId,
    with_orf: bool,
    destination: Option<&str>,
) -> Option<impl FnOnce(&crate::media::ProbeInfo, &AtomicBool) -> std::result::Result<(), String> + Send + use<>> {
    let dir = s.media.smart_dir.clone()?;
    let custom = s.smart_previews_dir.is_some();
    let photo = s.catalog.photo(id)?.clone();
    photo.preview_only.as_ref()?;
    let max_edge = crate::media::SourceLevel::Preview.max_edge();
    let mut source = s.media.origin_ref_of(&photo, max_edge);
    let relink = destination.is_some();
    if let Some(destination) = destination
        && let crate::media::SourceRef::File { path, .. } = &mut source
    {
        *path = destination.to_owned();
    }
    let availability = s.media.smart_availability.clone();
    let folder = FolderEpoch::capture(s);
    Some(move |info: &crate::media::ProbeInfo, cancel: &AtomicBool| {
        let format = if info.format.is_empty() { &photo.format } else { &info.format };
        let orf = format.eq_ignore_ascii_case("ORF");
        if info.preview_only.is_some() || (orf && !with_orf) || info.kind != lightcraft_catalog::MediaKind::Raw {
            return Ok(());
        }
        // A missing custom folder can be a disconnected drive, not evidence that no proxy exists.
        if custom && std::fs::read_dir(&dir).is_err() {
            return if orf { Err("Reconnect the Smart Previews folder and try again.".into()) } else { folder.check() };
        }
        let mut sensor = (*photo).clone();
        sensor.kind = info.kind;
        sensor.format.clone_from(format);
        sensor.preview_only = None;
        sensor.content_hash.clone_from(&info.content_hash);
        sensor.file_size = info.file_size;
        if relink && let crate::media::SourceRef::File { path, .. } = &source {
            sensor.source = lightcraft_catalog::Source::File { path: path.clone() };
        }
        let mut path = crate::smart::PreviewPath::new(&dir, &sensor);
        path.require_facts();
        if let crate::media::SourceRef::File { infrared, .. } = &mut source {
            *infrared = path.expected_infrared();
        }
        let old = (orf && photo.format.eq_ignore_ascii_case("ORF")).then(|| crate::smart::PreviewPath::new(&dir, &photo));
        let mut candidates = path.candidates();
        if let Some(old) = &old {
            candidates.extend(old.candidates());
        }
        let before = proxy_identities(&candidates)?;
        let usable = path.load().is_ok();
        let needs_replacement = !usable
            && (path.current_candidates().iter().any(|p| p.exists())
                || if let Some(old) = &old {
                    old.any_file_exists()
                } else {
                    path.has_legacy_sensor_proxy().map_err(|e| format!("Cannot check the old Smart Preview: {e}"))?
                });
        let (generation, lens_key) = (crate::lens_profiles::generation(), crate::lens_profiles::cache_key());
        let bytes = if needs_replacement {
            if cancel.load(Ordering::Relaxed) {
                return Err("stopped before the Smart Preview was replaced".into());
            }
            // Nothing is written into a retired folder, so do not decode for it.
            folder.check()?;
            let Some(original) = original_only(source) else {
                return Err("cannot verify the probed original; try again".into());
            };
            let crate::media::SourceRef::File { path: original_path, .. } = &original else {
                return Err("cannot verify the probed original; try again".into());
            };
            let hash = info.content_hash.as_deref().ok_or("cannot verify the probed original; try again")?;
            let bytes = crate::import::with_verified_source(original_path, hash, || encode_smart(&path, original.load_source()?, lens_key))?;
            Some(bytes)
        } else {
            None
        };
        let _locks = folder.lock();
        check_proxy_write(&folder, &candidates, &before)?;
        if let Some(bytes) = bytes {
            if crate::lens_profiles::generation() != generation {
                return Err("lens database changed while decoding the smart preview; retry the build".into());
            }
            let target = path.write_path();
            if crate::smart::from_newer_build(target) {
                return Err(format!("Kept the newer smart preview at {}. This build cannot read it.", target.display()));
            }
            write_smart(&dir, target, &bytes, lens_key)?;
            availability.invalidate(&[target.to_owned()]);
        }
        Ok(())
    })
}

/// Check the decoded source's interpretation before encoding it under the captured identity.
#[cfg(not(target_arch = "wasm32"))]
fn encode_smart(path: &crate::smart::PreviewPath, src: crate::media::DecodedSource, lens_key: u64) -> std::result::Result<Vec<u8>, String> {
    if src.from_proxy || src.reduced {
        return Err("smart previews need the original source".into());
    }
    if let Some(expected) = path.expected_raw()
        && src.info.as_ref().is_none_or(|info| info.raw != expected)
    {
        return Err("source interpretation changed; use Reload from Disk before building smart previews".into());
    }
    if src.infrared != path.expected_infrared() {
        return Err("smart preview needs the original decoded with its infrared setting".into());
    }
    let info = src.info_or(Default::default());
    crate::smart::encode_with_lens_key(&src.image, Some(&info), lens_key)
}

#[cfg(not(target_arch = "wasm32"))]
fn smart_jobs(
    dir: &Path,
    discard: Option<&Mutex<DiscardRetention>>,
    jobs: Vec<SmartJob>,
    state: Option<(&PreviewBuild, &TaskGuard)>,
    folder: &FolderEpoch,
) -> SmartCounts {
    let mut n = SmartCounts::default();
    for job in jobs {
        if state.is_some_and(|(st, _)| st.cancel.load(Ordering::Relaxed)) {
            break;
        }
        // A library switch or a folder change retires the folder this run was started for: nothing more can be
        // written or removed in it, so the rest is one failure instead of a decode for every remaining photo.
        if let Err(why) = folder.check() {
            n.fail(job.id, why, state);
            break;
        }
        let id = job.id;
        let result = if let Some(retention) = discard {
            discard_smart(job, retention, folder, state, &mut n)
        } else {
            build_smart(dir, job, folder, state, &mut n)
        };
        if let Err(reason) = result {
            n.fail(id, reason, state);
        }
        if let Some((st, task)) = state {
            let done = st.done.fetch_add(1, Ordering::Relaxed).saturating_add(1);
            task.progress(done as u64, st.total as u64);
        }
    }
    n
}

#[cfg(not(target_arch = "wasm32"))]
fn discard_smart(
    job: SmartJob,
    retention: &Mutex<DiscardRetention>,
    folder: &FolderEpoch,
    state: Option<(&PreviewBuild, &TaskGuard)>,
    n: &mut SmartCounts,
) -> std::result::Result<(), String> {
    let mut errors = Vec::new();
    for path in job.path.candidates() {
        if state.is_some_and(|(st, _)| st.cancel.load(Ordering::Relaxed)) {
            break;
        }
        let paths = std::slice::from_ref(&path);
        let attempt = || {
            let before = proxy_identities(paths)?;
            let retain = job.path.retained_for_undo(&path, true).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok::<_, String>((before, retain))
        };
        let before = match attempt() {
            Ok((_, true)) => continue,
            Ok((before, false)) => before,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let _locks = folder.lock();
        if let Err(e) = check_proxy_write(folder, paths, &before) {
            errors.push(e);
            continue;
        }
        let guard = retention.lock().unwrap_or_else(PoisonError::into_inner);
        if state.is_some_and(|(st, _)| st.cancel.load(Ordering::Relaxed)) {
            break;
        }
        if guard.counts.contains_key(&path) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                n.removed += 1;
                drop(guard);
                job.availability.invalidate(&[path]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\n")) }
}

/// How often a build looks at a photo again after another worker changed its proxy files while this one was
/// outside SMART_WRITE. Each look reads fresh file identities and so finds a proxy the other worker finished.
#[cfg(not(target_arch = "wasm32"))]
const SMART_ATTEMPTS: usize = 3;

/// How one look at a proxy ended.
#[cfg(not(target_arch = "wasm32"))]
enum SmartLook {
    Done,
    /// The proxy files changed between the identity read and the write lock; look again.
    Changed,
}

#[cfg(not(target_arch = "wasm32"))]
fn build_smart(
    dir: &Path,
    job: SmartJob,
    folder: &FolderEpoch,
    state: Option<(&PreviewBuild, &TaskGuard)>,
    n: &mut SmartCounts,
) -> std::result::Result<(), String> {
    // A changed folder fails at once (inside the look); only changed proxy files are looked at again: a proxy
    // another worker finished meanwhile is confirmed and counted, and a still changing one fails after the bound.
    for _ in 0..SMART_ATTEMPTS {
        if let SmartLook::Done = build_smart_once(dir, &job, folder, state, n)? {
            return Ok(());
        }
        if state.is_some_and(|(st, _)| st.cancel.load(Ordering::Relaxed)) {
            return Ok(());
        }
    }
    Err("A Smart Preview changed while it was being checked. Try again.".into())
}

#[cfg(not(target_arch = "wasm32"))]
fn build_smart_once(
    dir: &Path,
    job: &SmartJob,
    folder: &FolderEpoch,
    state: Option<(&PreviewBuild, &TaskGuard)>,
    n: &mut SmartCounts,
) -> std::result::Result<SmartLook, String> {
    let SmartJob { path, source, ages, availability, refresh_only, online_only, whites, .. } = job;
    let (ages, refresh_only) = (*ages, *refresh_only);
    let hash = whites.first().map(|target| target.hash.as_str());
    // A retired folder gets nothing: do not decode an original only to throw the result away at the lock.
    folder.check()?;
    let candidates = path.candidates();
    let before = proxy_identities(&candidates)?;
    // Refresh can repair an ambiguous legacy file while leaving its bytes available for Undo.
    if refresh_only && !candidates.iter().any(|p| p.exists() && !path.retained_for_undo(p, false).unwrap_or(true)) {
        return Ok(SmartLook::Done);
    }
    let reusable = path.load_candidates().find(|(p, compatibility)| availability.validated(p, *compatibility));
    let valid = reusable.is_some();
    let existing = reusable.as_ref().map_or_else(|| path.resolve(), |(p, _)| p.clone());
    let target = path.write_path();
    let newer_target = crate::smart::from_newer_build(target);
    let newer = valid && crate::smart::from_newer_build(&existing);
    let stale = valid && !newer && ages.stale(&existing);
    let damaged = existing.exists() && !path.retained_for_undo(&existing, false).unwrap_or(true);

    let generation = crate::lens_profiles::generation();
    let lens_key = crate::lens_profiles::cache_key();
    let mut unavailable = false;
    let mut loaded = false;
    let mut mismatch = false;
    let mut differs = false;
    let prepared = (!newer_target && (!valid || stale)).then(|| {
        let original = source.clone().and_then(original_only).ok_or_else(|| ORIGINAL_UNAVAILABLE.to_string()).and_then(|s| match &s {
            crate::media::SourceRef::File { path, .. } if refresh_only && online_only(Path::new(path)) => Err(ORIGINAL_ONLINE_ONLY.into()),
            _ => load_original(s, hash),
        });
        unavailable = original.is_err();
        differs = original.as_ref().is_err_and(|e| e == ORIGINAL_DIFFERS);
        original.and_then(|src| {
            loaded = !src.from_proxy && !src.reduced && crate::lens_profiles::generation() == generation;
            mismatch = path.expected_raw().is_some_and(|expected| src.info.as_ref().is_none_or(|info| info.raw != expected));
            let read = hash.and_then(|_| as_shot_reading(&src));
            encode_smart(path, src, lens_key).map(|bytes| (bytes, read))
        })
    });

    let _locks = folder.lock();
    if state.is_some_and(|(st, _)| st.cancel.load(Ordering::Relaxed)) {
        return Ok(SmartLook::Done);
    }
    // A changed folder fails. Changed proxy files mean another worker (the opening scan, or a build) wrote or
    // removed one meanwhile: the caller looks again with fresh identities instead of reporting a failure.
    folder.check()?;
    if proxy_identities(&candidates)? != before {
        return Ok(SmartLook::Changed);
    }
    if let Some((existing, compatibility)) = reusable {
        availability.confirm(&existing, compatibility);
    }
    if newer_target || newer {
        n.newer_kept += 1;
    }
    if let Some(prepared) = prepared {
        let result = prepared.and_then(|(bytes, read)| {
            if crate::lens_profiles::generation() != generation {
                return Err("lens database changed while decoding the smart preview; retry the build".into());
            }
            write_smart_preview(dir, target, &bytes, lens_key, read, whites, folder)
        });
        match result {
            Ok(()) => {
                availability.invalidate(&[target.to_owned()]);
                n.built += 1;
                if stale {
                    n.refreshed += 1;
                } else if damaged {
                    n.repaired += 1;
                    if let Some((st, _)) = state {
                        st.repaired.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            // A build the user asked for says what to do; the refresh at library open stays quiet and keeps the proxy.
            Err(e) if differs && !refresh_only => return Err(e),
            Err(e) if stale && (!loaded || (refresh_only && !mismatch)) => {
                log::info!("smart preview {} keeps its older look: {e}", existing.display());
                n.built += 1;
                n.stale_kept += 1;
            }
            Err(e) if refresh_only && unavailable => {
                log::warn!("smart preview {} needs Build Smart Previews when the original is available: {e}", existing.display());
            }
            Err(e) => return Err(e),
        }
    } else if valid {
        n.built += 1;
    } else {
        return Err(format!("Kept the newer smart preview at {}. This build cannot read it.", target.display()));
    }
    Ok(SmartLook::Done)
}

/// Smart previews: build (from the original, at preview size) or discard the proxies that keep
/// photos editable while their originals are offline. With `background` (the app) the files are
/// read and written on a worker thread; progress like Build Previews (`library.previewProgress`).
#[cfg(not(target_arch = "wasm32"))]
fn smart(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.smartPreviews";
    let dir = s.media.smart_dir.clone().ok_or_else(|| bad(C, "smart previews need a library on disk"))?;
    let discard = p.get("discard").and_then(Value::as_bool).unwrap_or(false);
    let background = p.get("background").and_then(Value::as_bool).unwrap_or(false);
    // (as Build Previews: the photos named, or the selected ones when more than one is, else
    // everything in view; read first, so a request with bad ids stops nothing: CodeRabbit on #3577)
    let ids = if p.get("ids").is_some() || p.get("id").is_some() || s.selection.ids.len() > 1 { s.targets(p)? } else { s.visible_cloned() };
    let queue = background && queue_param(p);
    // (the background preparation gives way, as to Build Previews: once this one's worker has started)
    let (gives_way, busy) = if background { give_way(s, false) } else { (None, false) };
    if background && !queue && (busy || line_ahead(s)) {
        return Err(bad(C, REFUSED));
    }
    let what = if discard { "discarding smart previews" } else { "smart previews" };
    if queue && let Some(queued) = wait_in_line(s, C, p, what, busy, &request_for(C, p, &ids)) {
        return queued;
    }
    let mut jobs: Vec<SmartJob> = Vec::new();
    let selected: std::collections::HashSet<_> = ids.iter().copied().collect();
    let whites =
        if discard { Default::default() } else { smart_whites_by_path(s, &dir, ids.iter().filter_map(|id| s.catalog.photo(*id).map(|p| &**p))) };
    for id in ids {
        let Some(ph) = s.catalog.photo(id).cloned() else { continue };
        if !matches!(ph.source, lightcraft_catalog::Source::File { .. }) {
            continue;
        }
        let path = crate::smart::PreviewPath::new(&dir, &ph);
        // Decode the original afresh, with the photo's hot-pixel and infrared settings. Cached sources may
        // carry an imported profile or predate the lens database captured by smart_run.
        let source = (!discard).then(|| s.media.origin_ref_of(&ph, crate::media::SourceLevel::Preview.max_edge()));
        jobs.push(SmartJob {
            whites: whites.get(path.write_path()).cloned().unwrap_or_default(),
            refresh_only: false,
            online_only: s.media.online_only,
            id,
            path,
            source,
            ages: Ages::of(&ph),
            availability: s.media.smart_availability.clone(),
        });
    }
    let custom = s.smart_previews_dir.is_some();
    let folder = FolderEpoch::capture(s);
    let retention = discard.then(|| Arc::new(std::sync::Mutex::new(DiscardRetention::new(&dir, selected, &jobs, &s.catalog))));
    if background {
        let state = Arc::new(PreviewBuild { total: jobs.len(), what, discard_retention: retention.clone(), ..Default::default() });
        // (this build always has its row)
        let run = Running { task: Some(task_for(s, &state)), state: state.clone() };
        let work = move || {
            if let Err(e) = smart_run(&dir, custom, retention.as_deref(), jobs, run.task.as_ref().map(|task| (&*run.state, task)), &folder) {
                log::warn!("{C}: {e}");
                *run.state.error.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(e);
            }
            run.state.finished.store(true, Ordering::Release);
        };
        #[cfg(test)]
        let started = if test_gate::take_fail_spawn() {
            drop(work);
            Err(std::io::Error::other("no thread (test)"))
        } else {
            std::thread::Builder::new().name("lc-smart-previews".into()).spawn(work)
        };
        #[cfg(not(test))]
        let started = std::thread::Builder::new().name("lc-smart-previews".into()).spawn(work);
        drop(started.map_err(|e| bad(C, format!("could not start: {e}")))?);
        set_current(s, state.clone(), gives_way);
        s.fit_disk_cache();
        return Ok(state.json());
    }
    let r = smart_run(&dir, custom, retention.as_deref(), jobs, None, &folder).map_err(|e| bad(C, e))?;
    Ok(
        json!({"built": r.built, "repaired": r.repaired, "refreshed": r.refreshed, "staleKept": r.stale_kept, "newerKept": r.newer_kept, "removed": r.removed, "failed": r.failed}),
    )
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn pending_discard_retains_the_proxy_an_unselected_photo_regains_on_undo() {
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    let dir = crate::tests::TestDir::new("discard-retention");
    let mut s = Session::new();
    s.media.smart_dir = Some(dir.to_path_buf());
    let mut p = Photo::new(PhotoId(1), Source::File { path: "offline.dng".into() }, "offline.dng", "DNG", 8, 8, "");
    p.kind = MediaKind::Raw;
    let path = crate::smart::sharded_file_path(&dir, &p);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = crate::smart::encode(
        &lightcraft_raster::Rgb32f::filled(8, 8, [0.2; 3]),
        Some(&lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() }),
    )
    .unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let mut copy = p.clone();
    copy.id = PhotoId(2);
    s.commit("Add", Op::Batch { ops: vec![Op::AddPhoto { photo: Box::new(p) }, Op::AddPhoto { photo: Box::new(copy.clone()) }] }).unwrap();
    s.commit(
        "Change interpretation",
        Op::SetContent {
            id: copy.id,
            width: copy.width,
            height: copy.height,
            file_size: copy.file_size,
            content_hash: copy.content_hash,
            preview_only: Some("decoder changed".into()),
            preview_checked: String::new(),
        },
    )
    .unwrap();
    let gate = SMART_WRITE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    smart(&mut s, &json!({"id": 1, "background": true, "discard": true})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    drop(gate);
    let started = std::time::Instant::now();
    while s.preview_build.as_ref().unwrap().running() {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::yield_now();
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

/// Refresh existing proxies for the Compact encoding, preview-fitted look, and raw-source versions.
/// Every file photo can need an encoding refresh. Vendor raws and DNGs can need a look refresh,
/// and photos developed from sensor data can need a raw-source refresh. A worker checks the
/// versions and reads available originals. Photos with an offline or online-only original keep their existing proxies
/// (reading an online-only one would download it).
/// The folder is never created and no missing proxy is built.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn refresh_stale_smart_previews(s: &mut Session) -> Option<std::thread::JoinHandle<()>> {
    let dir = s.media.smart_dir.clone()?;
    if !dir.is_dir() || (crate::smart::look_checked(&dir) && crate::smart::source_checked(&dir)) {
        return None;
    }
    let max_edge = crate::media::SourceLevel::Preview.max_edge();
    let photos: Vec<_> = s.catalog.photos().filter(|p| matches!(p.source, lightcraft_catalog::Source::File { .. })).collect();
    let whites = smart_whites_by_path(s, &dir, photos.iter().map(|p| &***p));
    let jobs: Vec<SmartJob> = photos
        .iter()
        .map(|p| {
            let path = crate::smart::PreviewPath::new(&dir, p);
            SmartJob {
                whites: whites.get(path.write_path()).cloned().unwrap_or_default(),
                refresh_only: true,
                online_only: s.media.online_only,
                id: p.id,
                path,
                source: Some(s.media.origin_ref_of(p, max_edge)),
                ages: Ages::of(p),
                availability: s.media.smart_availability.clone(),
            }
        })
        .collect();
    let task = s.activity.smart_refresh();
    let folder = FolderEpoch::capture(s);
    std::thread::Builder::new()
        .name("lc-smart-look".into())
        .spawn(move || {
            let _task = task;
            refresh_stale(&dir, jobs, &folder);
        })
        .map_err(|e| log::warn!("smart previews: could not start the look refresh: {e}"))
        .ok()
}

/// The body of [`refresh_stale_smart_previews`]: rebuild the stale proxies among `jobs`.
#[cfg(not(target_arch = "wasm32"))]
fn refresh_stale(dir: &Path, jobs: Vec<SmartJob>, folder: &FolderEpoch) {
    // Capture the LensDB identity that this scan must still match before marking it checked.
    let (generation, lens_key) = {
        let _one = SMART_WRITE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (crate::lens_profiles::generation(), crate::lens_profiles::cache_key())
    };
    let stale: Vec<SmartJob> =
        jobs.into_iter().filter(|job| job.path.needs_refresh(|path| !crate::smart::from_newer_build(path) && job.ages.stale(path))).collect();
    if !stale.is_empty() {
        // `custom`: the folder is there already, and must not be recreated if it went away since
        match smart_run(dir, true, None, stale, None, folder) {
            Ok(n) if !n.failed.is_empty() => {
                log::warn!("smart previews: look refresh needs attention: {:?}", n.failed);
                return;
            }
            Ok(n) => log::info!(
                "smart previews: {} refreshed to the current camera look and raw decode, {} kept (original offline or online only)",
                n.refreshed,
                n.stale_kept
            ),
            Err(e) => {
                // not marked: the next opening tries again
                log::warn!("smart previews: look refresh: {e}");
                return;
            }
        }
    }
    let _locks = folder.lock();
    if folder.check().is_err() || crate::lens_profiles::generation() != generation {
        return;
    }
    if let Err(e) = crate::smart::mark_look_checked_with_lens_key(dir, lens_key).and_then(|()| crate::smart::mark_source_checked(dir)) {
        log::warn!("smart previews: {e}");
    }
}

/// The smart previews folder: where it is, whether it is custom, what it holds, whether it can be
/// used now (a chosen folder on an unplugged drive is `available: false`).
#[cfg(not(target_arch = "wasm32"))]
fn location_json(s: &Session) -> Value {
    let dir = s.media.smart_dir.clone();
    let default = s.library.as_ref().filter(|l| l.on_disk).map(|l| crate::smart::dir(&l.dir));
    let (count, bytes) = dir.as_deref().map_or((0, 0), crate::smart::stats);
    json!({
        "path": dir.as_ref().map(|d| d.to_string_lossy()),
        "default": default.map(|d| d.to_string_lossy().to_string()),
        "custom": s.smart_previews_dir.is_some(),
        "available": dir.as_ref().is_some_and(|d| d.is_dir()) || s.smart_previews_dir.is_none(),
        "count": count,
        "bytes": bytes,
    })
}

/// Show or change where smart previews are kept (per library).
#[cfg(not(target_arch = "wasm32"))]
fn smart_location(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.smartPreviewsLocation";
    let current = s.media.smart_dir.clone().ok_or_else(|| bad(C, "smart previews need a library on disk"))?;
    let reset = p.get("reset").and_then(Value::as_bool).unwrap_or(false);
    let chosen = str_param(p, "path").filter(|x| !x.trim().is_empty());
    if !reset && chosen.is_none() {
        return Ok(location_json(s));
    }
    let lib_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()).ok_or_else(|| bad(C, "smart previews need a library on disk"))?;
    let default = crate::smart::dir(&lib_dir);
    let (new_dir, custom) = match chosen {
        Some(x) if !reset => {
            let d = std::path::PathBuf::from(x.trim());
            if !d.is_absolute() {
                return Err(bad(C, "path must be an absolute folder path"));
            }
            (d.clone(), (d != default).then_some(d))
        }
        _ => (default, None),
    };
    if new_dir == current {
        return Ok(location_json(s));
    }
    let whites = s.smart_whites.clone();
    let gate = whites.try_publication()?;
    // the new place must work before anything moves; there is no fallback to another drive
    crate::smart::check_writable(&new_dir).map_err(|e| bad(C, e))?;
    let (held, _) = crate::smart::stats(&current);
    let existing = match str_param(p, "existing") {
        Some(x) => Some(crate::smart::Existing::parse(x).ok_or_else(|| bad(C, "existing must be move, leave or discard"))?),
        None if held == 0 => Some(crate::smart::Existing::Leave),
        None => None,
    };
    let Some(existing) = existing else {
        return Err(bad(C, format!("{held} smart preview(s) are in {}: pass existing = move, leave or discard", current.display())));
    };
    s.apply_smart_whites();
    // Writers hold the gate for each proxy and check that the folder is unchanged under it, so none can write into
    // the folder retired here after the files have been moved or removed.
    let (moved, failed) = crate::smart::migrate(&current, &new_dir, existing);
    retire_smart_folder(s, &gate);
    s.smart_previews_dir = custom;
    s.media.smart_dir = Some(new_dir);
    drop(gate);
    s.save_prefs()?;
    let mut r = location_json(s);
    r["handled"] = json!(moved);
    r["failed"] = json!(failed);
    Ok(r)
}

/// What the person may choose as a library's thumbnail cache folder (issue #903), asked by the
/// command that chooses it ([`thumbs_change_job`]), before the folder is marked as the library's:
/// why `dir`, chosen for the library in `lib_dir`, is refused, or `None`. A relative path and a
/// folder in a library's folder (this one's or another's, or a folder inside one, as its `thumbs`
/// or `Smart Previews`, however it is named) are refused: the cache's folders would sit among a
/// library's files. Only paths and the folders above `dir` are looked at (whether one is a
/// library): nothing is listed or written. Once chosen, a folder is used only while its owner file
/// proves it the library's ([`lightcraft_preview::disk::is_ours`]), which this need not ask again.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn thumbs_refused(dir: &std::path::Path, lib_dir: &std::path::Path) -> Option<String> {
    if !dir.is_absolute() {
        return Some(format!("{} is not an absolute path", dir.display()));
    }
    let library = inside_a_library(dir).or_else(|| lightcraft_preview::folder::within(dir, lib_dir).then(|| lib_dir.to_path_buf()))?;
    Some(format!("{} is in the LightCraft library {}: choose a folder of its own for the thumbnail cache", dir.display(), library.display()))
}

/// The library warning for a chosen thumbnail cache folder that is there but not proven the
/// library's (`why`, [`lightcraft_preview::disk::is_ours`]).
pub(crate) fn thumbs_refused_warning(why: &str) -> String {
    format!(
        "The thumbnail cache folder chosen for this library can't be used: {why}. Nothing in it is read, written, moved or deleted, and thumbnails are kept in memory only until it is this library's folder again, or you choose a folder in Settings (or Use Library Folder)"
    )
}

/// What the library says of the thumbnail cache folder `dir` chosen for it when it is not there
/// (issue #903). Thumbnails then stay in memory only: nothing is written anywhere else.
pub(crate) fn thumbs_unavailable(dir: &std::path::Path) -> String {
    format!(
        "The thumbnail cache folder {} is not available (drive disconnected?): thumbnails are kept in memory only until it is back or you choose another folder in Settings",
        dir.display()
    )
}

/// Discard Preview Cache (`library.clearPreviews`) in two parts, so the window never waits on a
/// chosen thumbnail cache folder (a sleeping share, issue #903): this one, on the session's
/// thread, discards the previews in memory at once; for a chosen folder it returns the rest, which
/// deletes the folder's thumbnails on any thread, with a row in the activity stack, and gives the
/// command's answer. The library's own folder is cleared here, as it always was (`None`).
pub fn clear_previews_job(s: &mut Session) -> Result<Option<Box<dyn FnOnce() -> Result<Value> + Send>>> {
    // (a move of thumbnails into the folder would bring them back after the discard)
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(busy) = thumbs_moving_in(s) {
        return Err(crate::EngineError::Other(busy));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(dir) = s.thumbs_dir.clone().filter(|_| s.media.rendered.disk().is_some()) {
        return Ok(Some(discard_chosen(s, dir)));
    }
    let cleared = s.media.rendered.clear();
    s.media.clear_sources();
    s.forget_preview_sizes();
    // (what could be cleared is; what was not is said, never as success)
    match s.media.rendered.disk().filter(|_| !cleared.complete()) {
        Some(d) => Err(crate::EngineError::Other(not_cleared(d.dir(), &cleared))),
        None => Ok(None),
    }
}

/// [`clear_previews_job`] for the chosen folder `dir`: a fresh cache of the folder takes the place
/// of the one in use at once (nothing in memory, a new generation), so nothing here waits for a
/// read or write of the folder in flight; the rest retires the one in use (that waits for them, and
/// none comes after) and then deletes the folder's thumbnails.
#[cfg(not(target_arch = "wasm32"))]
fn discard_chosen(s: &mut Session, dir: PathBuf) -> Box<dyn FnOnce() -> Result<Value> + Send> {
    let old = s.media.unhook_rendered();
    s.attach_thumb_cache();
    s.media.clear_sources();
    s.forget_preview_sizes();
    let cache = s.media.rendered.clone();
    let row = s.activity.start("thumbnailFolder", "Deleting thumbnails", Cancel::No);
    row.detail(&dir.to_string_lossy());
    Box::new(move || {
        // (a mark the folder's change asked for and the cache used before has not written yet)
        if let Some(d) = old.disk() {
            d.finish_claim();
        }
        old.retire();
        drop(old);
        let cleared = cache.disk().map(lightcraft_preview::DiskCache::clear).unwrap_or_default();
        drop(row);
        match cleared.complete() {
            true => super::ok(),
            false => Err(crate::EngineError::Other(not_cleared(&dir, &cleared))),
        }
    })
}

/// What Discard Preview Cache says when [`lightcraft_preview::disk::DiskCache::clear`] did not
/// remove every thumbnail of the cache folder `dir` (`c`): the previews in memory were discarded,
/// and how far it got on disk (the folder's size is then not known: it is counted again).
pub(crate) fn not_cleared(dir: &std::path::Path, c: &lightcraft_preview::disk::Cleared) -> String {
    let start = format!("The previews in memory were discarded, but not every thumbnail in the thumbnail cache folder {} was deleted", dir.display());
    if c.removed == 0
        && c.failed == 0
        && c.unlisted == 0
        && let Some(why) = &c.stopped
    {
        return format!("{start}: {why}, so nothing there was deleted (drive disconnected?).");
    }
    let mut parts = vec![format!("{} file(s) deleted", c.removed)];
    if c.failed > 0 {
        parts.push(format!("{} could not be deleted", c.failed));
    }
    if c.unlisted > 0 {
        parts.push(format!("{} folder(s) or file(s) in it could not be listed, so what they hold was not deleted", c.unlisted));
    }
    if let Some(why) = &c.stopped {
        parts.push(format!("then it stopped: {why}"));
    }
    format!("{start}: {}.", parts.join(", "))
}

/// Why Discard Preview Cache is refused now: thumbnails are being moved into the thumbnail cache
/// folder in use (they would come back after the discard), or `None`. The discard is refused, not
/// the move stopped: a stop takes effect only between files, so a move stopped for it could still
/// bring one back, and it would end what the person asked for before without telling them. A
/// delete of the folder used before is no reason: it never writes into the folder in use.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn thumbs_moving_in(s: &Session) -> Option<String> {
    let job = s.thumbs_job.as_ref().filter(|j| j.action == "move" && j.running())?;
    let to = s.thumb_cache_dir().map(|d| d.display().to_string()).unwrap_or_default();
    Some(format!(
        "Thumbnails are being moved from {} into the thumbnail cache folder {to}: nothing was discarded. Wait for the move to end, or stop it in the activity list, then discard the preview cache again.",
        job.from.display()
    ))
}

/// Whether the thumbnail cache folder `dir` can be read now: an absolute path to a folder. A
/// relative one written into prefs.json by hand would depend on where the app was started, so it
/// counts as not there.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn thumbs_there(dir: &std::path::Path) -> bool {
    dir.is_absolute() && dir.is_dir()
}

/// Whose folder the thumbnail cache folder in use is: the library's own, or one the person chose
/// (where only files named as the cache names them now are its, issue #903).
#[cfg(not(target_arch = "wasm32"))]
fn thumbs_place(s: &Session) -> lightcraft_preview::disk::Place {
    use lightcraft_preview::disk::Place;
    if s.thumbs_dir.is_some() { Place::Chosen } else { Place::Library }
}

/// Whether `dir` is inside a LightCraft library's folder (any library's: its own folders, as its
/// `thumbs` or `Smart Previews`, or the library folder itself), however it is named. At most 64
/// folders up are looked at.
#[cfg(not(target_arch = "wasm32"))]
fn inside_a_library(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    lightcraft_preview::folder::resolved(dir)
        .unwrap_or_else(|| dir.to_path_buf())
        .ancestors()
        .take(64)
        .find(|a| crate::library::is_library(a))
        .map(std::path::Path::to_path_buf)
}

/// The move or delete of the thumbnails left in the folder used before (issue #903): it runs on a
/// thread of its own with a row in the activity stack, after the new folder is already in use.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ThumbsJob {
    /// "move" or "discard".
    action: &'static str,
    from: PathBuf,
    /// Whose folder `from` is (which names in it are thumbnails).
    place: lightcraft_preview::disk::Place,
    task_id: u64,
    progress: Mutex<(usize, usize)>,
    /// What it did, once it ended.
    result: Mutex<Option<lightcraft_preview::disk::Handled>>,
    /// The session has taken in its end ([`Session::settle_thumbs_job`]).
    settled: AtomicBool,
}

#[cfg(not(target_arch = "wasm32"))]
impl ThumbsJob {
    fn running(&self) -> bool {
        self.result.lock().unwrap_or_else(PoisonError::into_inner).is_none()
    }

    fn json(&self) -> Value {
        let (done, total) = *self.progress.lock().unwrap_or_else(PoisonError::into_inner);
        let mut j = json!({"action": self.action, "from": self.from.to_string_lossy(), "taskId": self.task_id, "running": self.running(), "done": done, "total": total});
        if let Some(h) = self.result.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            j["handled"] = json!(h.done);
            j["total"] = json!(h.total);
            j["failedCount"] = json!(h.failed_count);
            j["unlistedCount"] = json!(h.unlisted);
            j["kept"] = json!(h.kept);
            j["failed"] = json!(h.failed);
            j["stopped"] = json!(h.stopped);
        }
        j
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Session {
    /// Take in the end of a thumbnail move: when it did not move every thumbnail (or moved none),
    /// what the background preparation knows it has prepared is not all in the new folder, so it is
    /// forgotten (and prepared again into the new one). Called after every command and every frame
    /// (cheap).
    pub(crate) fn settle_thumbs_job(&mut self) {
        let Some(job) = self.thumbs_job.clone() else { return };
        let incomplete = match job.result.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            None => return,
            // (a move that moved nothing, the old folder gone or empty, carried no prepared thumbnail;
            // one that kept thumbnails in a shard shared with the new folder, a link the new cache
            // does not read through, may not have them where the new cache reads)
            Some(h) => h.failed_count > 0 || h.stopped.is_some() || h.done == 0 || h.kept > 0,
        };
        if job.settled.swap(true, Ordering::Relaxed) {
            return;
        }
        if job.action == "move" && incomplete {
            self.forget_preview_sizes();
        }
    }
}

/// The thumbnail cache folder: where it is, the library's default, whether it was chosen, whether
/// it can be used now (a chosen folder on an unplugged drive is `available: false`), whether it
/// holds thumbnails (`thumbnails`: stops at the first one), the bytes the attached cache holds when
/// it has counted them already (`bytes`, else `null`: the folder is not listed for this) and the
/// last move or delete (`job`).
#[cfg(not(target_arch = "wasm32"))]
fn thumbs_location_json(s: &Session) -> Value {
    let (mut status, probe) = thumbs_status_job(s);
    with_thumbs_probe(&mut status, &probe());
    status
}

/// [`thumbs_location_json`] in two parts, so a frame never waits on the folder (a sleeping network
/// share, say): the status without file system work, in which `available` and `thumbnails` are
/// `null`, and a probe that looks at the folder, on any thread, for [`with_thumbs_probe`].
#[cfg(not(target_arch = "wasm32"))]
pub fn thumbs_status_job(s: &Session) -> (Value, impl FnOnce() -> Value + Send + 'static) {
    let dir = s.thumb_cache_dir();
    let default = s.library.as_ref().filter(|l| l.on_disk).map(crate::library::Library::thumbs_dir);
    let bytes = s.media.rendered.disk().filter(|d| dir.as_deref() == Some(d.dir())).and_then(lightcraft_preview::DiskCache::known_size);
    let status = json!({
        "path": dir.as_ref().map(|d| d.to_string_lossy()),
        "default": default.map(|d| d.to_string_lossy().to_string()),
        "custom": s.thumbs_dir.is_some(),
        "available": null,
        "thumbnails": null,
        "bytes": bytes,
        "reason": null,
        "job": s.thumbs_job.as_ref().map(|j| j.json()),
    });
    let (chosen, place) = (s.thumbs_dir.clone(), thumbs_place(s));
    let cache = s.media.rendered.clone();
    let probe = move || {
        use lightcraft_preview::disk::Look;
        let (available, reason) = match (&chosen, &dir) {
            // the cache in use looks: is the folder there and proven the library's
            (Some(chosen), _) => match cache.disk().filter(|d| d.dir() == chosen).map(lightcraft_preview::DiskCache::look) {
                Some(Look::Usable) => (true, None),
                Some(Look::Refused(why)) => (false, Some(why)),
                Some(Look::Away) | None => (false, Some(thumbs_unavailable(chosen))),
            },
            (None, dir) => (dir.is_some(), None),
        };
        let thumbnails = available && dir.as_deref().is_some_and(|d| lightcraft_preview::disk::any(d, place));
        json!({"available": available, "thumbnails": thumbnails, "reason": reason})
    };
    (status, probe)
}

/// Put what the probe of [`thumbs_status_job`] found into its status: `available` and
/// `thumbnails`, and no `bytes` for a folder that is not available.
#[cfg(not(target_arch = "wasm32"))]
pub fn with_thumbs_probe(status: &mut Value, probe: &Value) {
    let available = probe["available"].as_bool().unwrap_or(false);
    status["available"] = json!(available);
    status["thumbnails"] = json!(probe["thumbnails"].as_bool().unwrap_or(false));
    status["reason"] = probe["reason"].clone();
    if !available {
        status["bytes"] = Value::Null;
    }
}

/// Show or change where the thumbnail cache is kept (per library, issue #903), as
/// [`smart_location`] does for smart previews: absolute folders only, never a fallback to another
/// drive, and an explicit choice for the thumbnails already cached. The new folder is used at once;
/// moving or deleting the thumbnails left in the old one runs in the background ([`ThumbsJob`]),
/// or here with `wait`. A change runs the three parts of [`thumbs_change_job`] one after another on
/// the caller's thread; the window runs the check on a worker instead.
#[cfg(not(target_arch = "wasm32"))]
fn thumbs_location(s: &mut Session, p: &Value) -> Result<Value> {
    let Some(check) = thumbs_change_job(s, p)? else {
        return Ok(thumbs_location_json(s));
    };
    let mut r = thumbs_change_apply(s, check()?)?;
    let (_, probe) = thumbs_status_job(s);
    with_thumbs_probe(&mut r, &probe());
    Ok(r)
}

/// What [`thumbs_change_job`] took from the session, to see in [`thumbs_change_apply`] that
/// nothing changed meanwhile.
#[cfg(not(target_arch = "wasm32"))]
struct ThumbsFrom {
    library: u64,
    /// The folder in use, and the setting it came from.
    current: PathBuf,
    chosen: Option<PathBuf>,
    place: lightcraft_preview::disk::Place,
    /// The library's word ([`Session::thumbs_owner`]): a chosen folder is the library's only while
    /// its owner file holds it, and only then are its thumbnails moved or deleted.
    word: Option<String>,
    wait: bool,
}

/// A change of the thumbnail cache folder that [`thumbs_change_job`]'s check found can be made:
/// for [`thumbs_change_apply`].
#[cfg(not(target_arch = "wasm32"))]
pub struct ThumbsChecked {
    from: ThumbsFrom,
    /// The setting that names the folder to use (`None`: the library's own `thumbs`).
    custom: Option<PathBuf>,
    /// The folder in use, chosen again by another name: only the setting changes.
    same: bool,
    existing: crate::smart::Existing,
    /// The library's word once the change is made: its word, or a new one when it has none yet.
    word: String,
    /// The chosen folder holds no owner file yet: the cache marks it as the library's when the
    /// change is made ([`lightcraft_preview::DiskCache::claim`]), never before.
    claim: bool,
    /// The check made the chosen folder (it was not there): said when the change is then refused,
    /// and declared a cache folder when it is made.
    made: Option<PathBuf>,
    /// The transfer's gate ([`lightcraft_preview::disk::Control::gate`]).
    gate: Box<dyn Fn() -> bool + Send + Sync>,
}

/// A change of the thumbnail cache folder (`path` or `reset`) in three parts, so the window never
/// waits on a folder (a sleeping network share, the old one or the new one, issue #903): this one
/// reads the request and the session without file system work (`None`: the request changes
/// nothing, it asks where the folder is); the check it returns looks at the folders, on any thread;
/// [`thumbs_change_apply`] then makes the change, on the session's thread, without waiting on a
/// folder or on a write to one in flight.
#[cfg(not(target_arch = "wasm32"))]
pub fn thumbs_change_job(s: &Session, p: &Value) -> Result<Option<impl FnOnce() -> Result<ThumbsChecked> + Send + 'static>> {
    use crate::smart::Existing;
    const C: &str = "library.thumbnailCacheLocation";
    let current = s.thumb_cache_dir().ok_or_else(|| bad(C, "the thumbnail cache folder needs a library on disk"))?;
    let reset = p.get("reset").and_then(Value::as_bool).unwrap_or(false);
    let chosen = str_param(p, "path").filter(|x| !x.trim().is_empty());
    if !reset && chosen.is_none() {
        return Ok(None);
    }
    if s.thumbs_job.as_ref().is_some_and(|j| j.running()) {
        return Err(bad(C, "the thumbnails of the folder used before are still being moved or deleted: wait for it, or stop it (activity.cancel)"));
    }
    let lib_dir = s
        .library
        .as_ref()
        .filter(|l| l.on_disk)
        .map(|l| l.dir.clone())
        .ok_or_else(|| bad(C, "the thumbnail cache folder needs a library on disk"))?;
    let default = lib_dir.join("thumbs");
    let (new_dir, custom) = match chosen {
        Some(x) if !reset => {
            let d = PathBuf::from(x.trim());
            if !d.is_absolute() {
                return Err(bad(C, "path must be an absolute folder path"));
            }
            (d.clone(), Some(d))
        }
        _ => (default.clone(), None),
    };
    // (read before any folder is looked at or made: a request refused for it makes nothing)
    let existing = match str_param(p, "existing") {
        Some(x) => Some(Existing::parse(x).ok_or_else(|| bad(C, "existing must be move, leave or discard"))?),
        None => None,
    };
    let from = ThumbsFrom {
        library: s.library_generation(),
        current,
        chosen: s.thumbs_dir.clone(),
        place: thumbs_place(s),
        word: s.thumbs_owner.clone(),
        wait: p.get("wait").and_then(Value::as_bool).unwrap_or(false),
    };
    let library_gate = s.library.as_ref().and_then(crate::library::Library::thumbs_gate);
    Ok(Some(move || thumbs_change_check(from, new_dir, custom, default, lib_dir, existing, library_gate)))
}

/// The check of [`thumbs_change_job`]: everything that looks at a folder, before anything changes.
#[cfg(not(target_arch = "wasm32"))]
fn thumbs_change_check(
    from: ThumbsFrom,
    new_dir: PathBuf,
    custom: Option<PathBuf>,
    default: PathBuf,
    lib_dir: PathBuf,
    existing: Option<crate::smart::Existing>,
    library_gate: Option<lightcraft_preview::WriteGate>,
) -> Result<ThumbsChecked> {
    use crate::smart::Existing;
    use lightcraft_preview::disk::{self, Look};
    use lightcraft_preview::folder::{same_file, within};
    const C: &str = "library.thumbnailCacheLocation";
    let current = &from.current;
    // the library's own `thumbs`, named another way (a link, another letter case), is the default
    let (new_dir, custom) = if custom.is_some() && same_file(&new_dir, &default) { (default.clone(), None) } else { (new_dir, custom) };
    let current_there = thumbs_there(current);
    // what the person may choose (also the folder in use chosen again)
    if custom.is_some()
        && let Some(why) = thumbs_refused(&new_dir, &lib_dir)
    {
        return Err(bad(C, why));
    }
    // A chosen folder is the library's only while its owner file holds the library's word. One
    // that holds none is marked when the change is made (choosing a folder is what makes it the
    // library's: one whose mark was lost, or a restored backup, is taken again this way); one
    // marked as another library's is never taken, so no library empties, moves into or prunes
    // another's folder.
    let word = from.word.clone().filter(|w| !w.trim().is_empty()).unwrap_or_else(disk::new_word);
    let claim = match custom.as_ref().map(|_| disk::owner_word(&new_dir)) {
        None => false,
        Some(Ok(None)) => true,
        Some(Ok(Some(w))) if w == word => false,
        Some(Ok(Some(_))) => {
            return Err(bad(
                C,
                format!("{} is the thumbnail cache folder of another LightCraft library: choose a folder of its own", new_dir.display()),
            ));
        }
        Some(Err(e)) => return Err(bad(C, format!("{}: whose thumbnail cache folder it is can't be read: {e}", new_dir.display()))),
    };
    // whether the folder in use is the library's (the library's own folder always; a chosen one by
    // its owner file): only then are its thumbnails moved, deleted or looked for
    let current_ours = || match (from.place, from.word.as_deref()) {
        (disk::Place::Library, _) => Look::Usable,
        (disk::Place::Chosen, w) => disk::is_ours(current, w.unwrap_or_default()),
    };
    // The folder in use chosen again, however it is named: no file is moved or deleted, since each
    // would be its own destination. Only the setting changes (its spelling, or back to the default),
    // the folder is marked as the library's when it is not, and its state is looked at again: a
    // fresh cache is attached, which counts its files anew. A chosen folder that is missing now is
    // not made again here.
    if new_dir == *current || (current_there && same_file(&new_dir, current)) {
        if !current_there && from.chosen.is_some() {
            return Err(bad(C, format!("{} is not available — reconnect the drive or choose another folder", current.display())));
        }
        let gate: Box<dyn Fn() -> bool + Send + Sync> = Box::new(|| false);
        return Ok(ThumbsChecked { from, custom, same: true, existing: Existing::Leave, word, claim, made: None, gate });
    }
    // a chosen folder inside the one in use could be listed, moved and pruned as part of it. Not the
    // library's own `thumbs`: going back to it always works (also from a folder that holds the
    // library, or one edited into prefs.json by hand), and only shard folders of the one in use are
    // listed, whose files lie in them, never a folder deeper down.
    if custom.is_some() && current_there && within(&new_dir, current) {
        return Err(bad(
            C,
            format!("{} is inside the thumbnail cache folder in use ({}): choose a folder outside it", new_dir.display(), current.display()),
        ));
    }
    // the new place must be there (or its parent) before the old one is asked about
    if !new_dir.is_dir() && !new_dir.parent().is_some_and(Path::is_dir) {
        return Err(bad(C, format!("{} is not available — reconnect the drive or choose another folder", new_dir.display())));
    }
    let existing = match existing {
        // a folder in use that is not proven the library's (another drive at its path, another
        // library's folder, a relative path): its files are never moved or deleted
        Some(x @ (Existing::Move | Existing::Discard)) => match current_ours() {
            Look::Usable => x,
            Look::Away => {
                return Err(bad(
                    C,
                    format!(
                        "the thumbnail cache folder in use, {}, is not available: its thumbnails can't be moved or deleted (pass existing = leave)",
                        current.display()
                    ),
                ));
            }
            Look::Refused(why) => {
                return Err(bad(C, format!("{why}: the thumbnails in the folder in use can't be moved or deleted (pass existing = leave)")));
            }
        },
        Some(x) => x,
        // (stops at the first thumbnail: the folder is not listed here; not asked when the caller
        // has chosen already)
        None if current_there && current_ours() == Look::Usable && disk::any(current, from.place) => {
            return Err(bad(C, format!("thumbnails are cached in {}: pass existing = move, leave or discard", current.display())));
        }
        None => Existing::Leave,
    };
    // (an explicit Move or Delete is kept when the folder looked empty: a write in flight may
    // still land there before the cache in use is retired)
    // the new place must work before anything changes; there is no fallback to another drive. A
    // folder made here is only made: it is marked as the library's and declared a cache when the
    // change is made, and a refusal says it was made and left, empty.
    let made = (!new_dir.exists()).then(|| new_dir.clone());
    crate::smart::check_writable(&new_dir).map_err(|e| bad(C, format!("{e}{}", made_note(made.as_deref()))))?;
    // The transfer is bound to the folders it starts on, and stops before touching one that is not
    // that folder any more: a chosen one by its owner file (the library's word: another drive at
    // its path has none), the library's own `thumbs` by its identity and the folder the library was
    // opened from (issue #3240). The old folder always; the new one for a move (a delete never
    // writes there). A folder that can't be opened now gives a closed gate: nothing is touched.
    let bound = |dir: &Path, chosen_by: Option<String>| -> Box<dyn Fn() -> bool + Send + Sync> {
        match chosen_by {
            Some(word) => {
                let dir = dir.to_path_buf();
                Box::new(move || disk::is_ours(&dir, &word) == Look::Usable)
            }
            None => {
                let opened = lightcraft_catalog::OpenedFolder::at(dir);
                Box::new(move || opened.as_ref().is_ok_and(|f| f.check().is_ok()))
            }
        }
    };
    let library_gate = library_gate.filter(|_| from.place == disk::Place::Library || (custom.is_none() && existing == Existing::Move));
    // (the new folder is marked with `word` when the change is made, before the move starts)
    let to_gate = (existing == Existing::Move).then(|| bound(&new_dir, custom.is_some().then(|| word.clone())));
    let from_gate =
        (existing != Existing::Leave).then(|| bound(current, (from.place == disk::Place::Chosen).then(|| from.word.clone().unwrap_or_default())));
    let gate = Box::new(move || {
        from_gate.as_ref().is_some_and(|f| f()) && to_gate.as_ref().is_none_or(|t| t()) && library_gate.as_ref().is_none_or(|g| g())
    });
    Ok(ThumbsChecked { from, custom, same: false, existing, word, claim, made, gate })
}

/// What a refused change of the thumbnail cache folder adds when its check made the folder.
#[cfg(not(target_arch = "wasm32"))]
fn made_note(made: Option<&Path>) -> String {
    made.map(|d| format!(" ({} was made for it and is left as it is, empty)", d.display())).unwrap_or_default()
}

/// The last part of [`thumbs_change_job`]: make the change the check found can be made, unless
/// the session changed meanwhile (another library, another folder, a move started). The setting is
/// saved first: when that fails nothing has changed. The new folder is used at once; the cache used
/// before is retired off this thread (that waits for its writes in flight, which may be stuck on a
/// sleeping share): by the move or delete itself before it touches a file, so nothing lands in the
/// old folder after its thumbnails were moved or deleted. The reply's `available` and `thumbnails`
/// are `null`: the folder is not looked at here. With `wait` the move or delete runs here before
/// the answer (see [`thumbs_change_make`] to run it elsewhere).
#[cfg(not(target_arch = "wasm32"))]
pub fn thumbs_change_apply(s: &mut Session, checked: ThumbsChecked) -> Result<Value> {
    Ok(match thumbs_change_make(s, checked)? {
        ThumbsApplied::Made(r) => r,
        ThumbsApplied::Waiting(work) => {
            let ended = work.run();
            thumbs_change_ended(s, ended)
        }
    })
}

/// What [`thumbs_change_make`] did.
#[cfg(not(target_arch = "wasm32"))]
pub enum ThumbsApplied {
    /// The change is made, and its answer given (a move or delete runs in the background).
    Made(Value),
    /// The change is made; the move or delete the caller asked to `wait` for is to be run, on any
    /// thread, and answered by [`thumbs_change_ended`] on the session's thread.
    Waiting(ThumbsWork),
}

/// The move or delete of a change asked to `wait` for it ([`ThumbsApplied::Waiting`]).
#[cfg(not(target_arch = "wasm32"))]
pub struct ThumbsWork {
    run: Box<dyn FnOnce() + Send + 'static>,
    job: Arc<ThumbsJob>,
    /// The status as the change left it (its library and folders), for the answer.
    status: Value,
    /// (a work dropped unrun ends its job, as stopped: a later change is never refused for it)
    _unrun: ThumbsJobEnd,
}

#[cfg(not(target_arch = "wasm32"))]
impl ThumbsWork {
    /// Move or delete the thumbnails: it may wait on a sleeping share, so not on a frame.
    pub fn run(self) -> ThumbsEnded {
        (self.run)();
        ThumbsEnded { job: self.job, status: self.status }
    }
}

/// A move or delete [`ThumbsWork::run`] ran, for [`thumbs_change_ended`].
#[cfg(not(target_arch = "wasm32"))]
pub struct ThumbsEnded {
    job: Arc<ThumbsJob>,
    status: Value,
}

/// The answer to a change asked to `wait`, once its move or delete ran ([`ThumbsWork::run`]): built
/// from the change's own library and folders, as it left them, never from what is open when the
/// move ends (another library may be, by then).
#[cfg(not(target_arch = "wasm32"))]
pub fn thumbs_change_ended(s: &mut Session, ended: ThumbsEnded) -> Value {
    s.settle_thumbs_job();
    thumbs_job_reply(ended.status, &ended.job)
}

/// `status` (as the change left it), with the move or delete `job` and how it ended when it has.
#[cfg(not(target_arch = "wasm32"))]
fn thumbs_job_reply(mut status: Value, job: &ThumbsJob) -> Value {
    status["job"] = job.json();
    let mut r = status;
    if let Some(h) = job.result.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
        r["handled"] = json!(h.done);
        r["failed"] = json!(h.failed);
        r["failedCount"] = json!(h.failed_count);
        r["unlistedCount"] = json!(h.unlisted);
        r["kept"] = json!(h.kept);
        r["stopped"] = json!(h.stopped);
    }
    r
}

/// [`thumbs_change_apply`], but a move or delete asked to `wait` for is given back to run
/// ([`ThumbsApplied::Waiting`]): the window runs it on a worker and answers when it ends.
#[cfg(not(target_arch = "wasm32"))]
pub fn thumbs_change_make(s: &mut Session, checked: ThumbsChecked) -> Result<ThumbsApplied> {
    use crate::smart::Existing;
    use lightcraft_preview::disk;
    const C: &str = "library.thumbnailCacheLocation";
    let ThumbsChecked { from, custom, same, existing, word, claim, made, gate } = checked;
    let note = made_note(made.as_deref());
    let unchanged = s.library_generation() == from.library
        && s.thumb_cache_dir().as_ref() == Some(&from.current)
        && s.thumbs_dir == from.chosen
        && s.thumbs_owner == from.word
        && !s.thumbs_job.as_ref().is_some_and(|j| j.running());
    if !unchanged {
        return Err(bad(C, format!("the thumbnail cache folder changed while the new one was being checked: try again{note}")));
    }
    // an earlier job that ended since the last command is taken in before a new one replaces it
    s.settle_thumbs_job();
    let before = (s.thumbs_dir.clone(), s.thumbs_owner.clone());
    // (the word stays with the library after it goes back to its own folder: a folder it used
    // before is still its own)
    if custom.is_some() {
        s.thumbs_owner = Some(word);
    }
    s.thumbs_dir = custom;
    s.save_prefs_or_undo(|s| (s.thumbs_dir, s.thumbs_owner) = before).map_err(|e| match note.is_empty() {
        true => e,
        false => crate::EngineError::Other(format!("{e}{note}")),
    })?;
    // the cache in use is taken off the session before the new one is attached, so attaching it
    // does not wait for the old one's writes
    let old = s.media.unhook_rendered();
    s.attach_thumb_cache();
    // the change is made: the new cache's first look, off this thread, marks the chosen folder as
    // the library's when it is not (and declares it a cache when it was made for it), and opens its
    // reads once it is proven
    let fresh = s.media.rendered.clone();
    if let Some(d) = fresh.disk().filter(|_| claim) {
        d.claim(made.is_some());
    }
    if same {
        retire_later(old, fresh);
        let mut r = thumbs_status_job(s).0;
        r["handled"] = json!(0);
        r["same"] = json!(true);
        return Ok(ThumbsApplied::Made(r));
    }
    // a free-space read still running is for the old folder's drive: its answer is dropped and the
    // new folder's drive read soon
    s.disk_alert.folder_changed();
    // what the background preparation knows it has prepared is in the old folder
    if existing != Existing::Move {
        s.forget_preview_sizes();
    }
    let action = match existing {
        Existing::Leave => {
            retire_later(old, fresh);
            let mut r = thumbs_status_job(s).0;
            r["handled"] = json!(0);
            return Ok(ThumbsApplied::Made(r));
        }
        Existing::Move => "move",
        Existing::Discard => "discard",
    };
    let current = from.current;
    let stop = Arc::new(AtomicBool::new(false));
    let label = if action == "move" { "Moving thumbnails" } else { "Deleting thumbnails" };
    let task = s.activity.start("thumbnailFolder", label, Cancel::Flag(stop.clone()));
    task.detail(&current.to_string_lossy());
    let job = Arc::new(ThumbsJob {
        action,
        from: current.clone(),
        place: from.place,
        task_id: task.id(),
        progress: Mutex::new((0, 0)),
        result: Mutex::new(None),
        settled: AtomicBool::new(false),
    });
    s.thumbs_job = Some(job.clone());
    // stopped by its row's ✕, and when the new cache is retired (another library opened): what is
    // not handled by then stays in the old folder, nothing is lost
    let cache = s.media.rendered.clone();
    #[cfg(test)]
    let hold = s.thumbs_job_hold.take();
    let run = {
        let job = job.clone();
        move || {
            // (a worker that ends unexpectedly still ends the job: a change is never refused for it)
            let _ended = ThumbsJobEnd(job.clone());
            // the writes in flight into the old folder end first, and none comes after
            old.retire();
            drop(old);
            // (the new cache's first look: the new folder is marked as the library's first, when the
            // change chose it, since the move's gate asks for the mark)
            if let Some(d) = fresh.disk() {
                d.look();
            }
            #[cfg(test)]
            if let Some(hold) = hold {
                let _ = hold.recv();
            }
            let row = task;
            let stopped = || stop.load(Ordering::Relaxed) || cache.generation() == u64::MAX;
            let progress = |done: usize, total: usize| {
                *job.progress.lock().unwrap_or_else(PoisonError::into_inner) = (done, total);
                row.progress(done as u64, total as u64);
            };
            let ctl = disk::Control { stop: &stopped, progress: &progress, gate: &*gate };
            let h = match cache.disk() {
                Some(d) if job.action == "move" => disk::move_all(&job.from, job.place, d.dir(), &ctl),
                Some(d) => disk::remove_all(&job.from, job.place, d.dir(), &ctl),
                None => disk::Handled { stopped: Some("no thumbnail cache folder in use".into()), ..Default::default() },
            };
            if let Some(d) = cache.disk().filter(|_| job.action == "move" && h.done > 0) {
                // the thumbnails moved in are counted again by the next look
                d.forget_size();
            }
            if h.failed_count > 0 || h.stopped.is_some() {
                log::warn!(
                    "thumbnail cache: {} of {} thumbnails in {} {} ({} failed{})",
                    h.done,
                    h.total,
                    job.from.display(),
                    if job.action == "move" { "moved" } else { "deleted" },
                    h.failed_count,
                    h.stopped.as_deref().map(|w| format!("; {w}")).unwrap_or_default()
                );
            }
            // (the row goes first: a job reported ended has no row left)
            drop(row);
            *job.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(h);
        }
    };
    if from.wait {
        let status = thumbs_status_job(s).0;
        return Ok(ThumbsApplied::Waiting(ThumbsWork { run: Box::new(run), _unrun: ThumbsJobEnd(job.clone()), job, status }));
    }
    if let Err(e) = std::thread::Builder::new().name("lc-thumbs-folder".into()).spawn(run) {
        // the folder changed already; the thumbnails stay in the old one (the closure, with the
        // cache used before, was dropped unrun: that cache is not retired, and nothing is moved)
        *job.result.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(disk::Handled { stopped: Some(format!("could not start: {e}")), ..Default::default() });
    }
    Ok(ThumbsApplied::Made(thumbs_job_reply(thumbs_status_job(s).0, &job)))
}

/// Ends a [`ThumbsJob`] whose worker ended without saying how (it panicked): it counts as stopped.
#[cfg(not(target_arch = "wasm32"))]
struct ThumbsJobEnd(Arc<ThumbsJob>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for ThumbsJobEnd {
    fn drop(&mut self) {
        let mut result = self.0.result.lock().unwrap_or_else(PoisonError::into_inner);
        if result.is_none() {
            *result = Some(lightcraft_preview::disk::Handled { stopped: Some("ended unexpectedly".into()), ..Default::default() });
        }
    }
}

/// Retire the thumbnail cache used before on a thread of its own: that waits for its writes in
/// flight, which a sleeping share can hold. Where no thread can be started it is not retired: a
/// render still holding it may then write one more thumbnail into the folder left, which is kept
/// as it is anyway. Then `fresh`, the cache now in use, makes its first look: it marks a folder the
/// change chose as the library's, and opens its reads once the folder is proven (without that
/// thread its first write does it).
#[cfg(not(target_arch = "wasm32"))]
fn retire_later(old: Arc<lightcraft_preview::PreviewCache>, fresh: Arc<lightcraft_preview::PreviewCache>) {
    let retire = move || {
        old.retire();
        if let Some(d) = fresh.disk() {
            d.look();
        }
    };
    if std::thread::Builder::new().name("lc-thumbs-retire".into()).spawn(retire).is_err() {
        log::warn!("thumbnail cache: could not start a thread to retire the cache used before");
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod thumbs_job_tests {
    use super::*;

    /// A move or delete whose worker panics ends all the same, as stopped: a later change of the
    /// folder is not refused for a job that no longer runs (it had no row left to stop).
    #[test]
    fn a_thumbnail_job_whose_worker_panics_ends() {
        let job = Arc::new(ThumbsJob {
            action: "move",
            from: PathBuf::from("/nowhere"),
            place: lightcraft_preview::disk::Place::Chosen,
            task_id: 0,
            progress: Mutex::new((0, 0)),
            result: Mutex::new(None),
            settled: AtomicBool::new(false),
        });
        let worker = job.clone();
        let joined = std::thread::spawn(move || {
            let _ended = ThumbsJobEnd(worker);
            panic!("test: the worker panics");
        })
        .join();
        assert!(joined.is_err());
        assert!(!job.running(), "{}", job.json());
        assert!(job.json()["stopped"].is_string(), "{}", job.json());
    }
}

/// Snapshot a status query without filesystem work. The returned job checks both the original
/// and proxy on its caller's thread, so desktop control requests can run it on a worker.
pub fn smart_status_job(s: &Session, p: &Value) -> Result<impl FnOnce() -> Value + Send + 'static> {
    const COMMAND: &str = "photo.smartPreview";
    let targets = s.targets(p).map_err(|error| match error {
        crate::EngineError::BadParams { cmd, msg } if cmd.is_empty() => bad(COMMAND, msg),
        other => other,
    })?;
    let id = targets.first().copied().ok_or_else(|| bad(COMMAND, "no photo"))?;
    let photo = s.catalog.photo(id);
    let original = photo.and_then(|p| match &p.source {
        lightcraft_catalog::Source::File { path } => Some(path.clone()),
        _ => None,
    });
    let preview = s.media.smart_dir.as_ref().zip(photo).map(|(dir, p)| crate::smart::PreviewPath::new(dir, p));
    let exists = s.media.availability.probe();
    Ok(move || {
        let online = original.as_ref().is_none_or(|path| exists(path));
        let smart = preview.is_some_and(|path| path.load_with_path().is_ok());
        json!({"smartPreview": smart, "originalOnline": online})
    })
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        #[cfg(not(target_arch = "wasm32"))]
        cmd!(
            "library.smartPreviews",
            "Build Smart Previews",
            [],
            None,
            "{ids?, discard?: bool, background?: bool, queue?: bool} — build (or discard) the smart previews of the selected photos (when more than one is selected; else all in view): compact proxies in the library that keep photos editable and exportable (at proxy size) while their originals are offline; a damaged proxy (cut short) is rebuilt → {built, repaired, refreshed, staleKept, newerKept, removed, failed}; with background (the app's menu) the files are read and written on a worker thread → {total, done, failed, repaired, running, what} like library.buildPreviews (progress: library.previewProgress, stop: library.cancelPreviews). A background one while a preview build runs is refused, or with queue waits in line for it, as library.buildPreviews does → {queued, place}",
            always,
            smart
        ),
        #[cfg(not(target_arch = "wasm32"))]
        cmd!(
            "library.smartPreviewsLocation",
            "Smart Previews Location",
            [],
            None,
            "{path?: absolute folder, reset?: bool, existing?: move|leave|discard} — without path/reset: where this library keeps its smart previews → {path, default, custom, available, count, bytes}. With path (or reset = back to `Smart Previews` in the library): use that folder instead (must exist or have an existing parent, and accept writes; never falls back to another drive). Smart previews already in the old folder need `existing`: move them, leave them (build again), or discard them → also {handled, failed}",
            always,
            smart_location
        ),
        #[cfg(not(target_arch = "wasm32"))]
        cmd!(
            "library.thumbnailCacheLocation",
            "Thumbnail Cache Location",
            [],
            None,
            "{path?: absolute folder, reset?: bool, existing?: move|leave|discard, wait?: bool} — without path/reset: where this library keeps its thumbnail cache → {path, default, custom, available, thumbnails: any cached, bytes: known size or null, job: the last move/delete {action, from, taskId, running, done, total, handled?, failedCount?, unlistedCount? (failures that are folders or entries that could not be listed: how many thumbnails were left is not known), kept? (thumbnails left because their shard folder is also the one of that name in the folder in use, a bind mount or a link: never moved or deleted), failed? (at most 20), stopped?}}. With path (or reset = back to `thumbs` in the library): use that folder instead, saved with the library (it must exist or have an existing parent, accept writes, and not be inside a library's folder or the folder in use; never falls back to another drive; a chosen folder missing when the library opens is reported, and thumbnails stay in memory until it is back). The folder in use chosen again (by any name: a link, `..`, letter case) only changes the setting and looks at the folder again (`same: true`); a chosen folder that is missing is not made again. Thumbnails already in the old folder need `existing` when there are any: leave them (the new folder fills as the grid renders), or move or discard them in the background (activity kind `thumbnailFolder`; `wait` runs it before answering → also {handled, failed, failedCount, unlistedCount, kept, stopped}; from the app's control channel it runs on a worker and is answered when it ends); a change is refused while a move runs. From the app's control channel a change is answered once its folders were looked at on a worker, with `available` and `thumbnails` null (ask again for them). Libraries may share a folder: each keeps it within its own size limit, and moving, deleting or discarding there affects all of them",
            always,
            thumbs_location
        ),
        cmd!(read "photo.smartPreview", "Smart Preview Status", [], None, "{id?} → {smartPreview: bool, originalOnline: bool}", always, |s, p| {
            Ok(smart_status_job(s, p)?())
        }),
        cmd!(
            "library.buildPreviews",
            "Build Previews",
            [],
            None,
            "{size?: standard (2048 px minimum, rounded up in 512 px steps to fit the loupe up to 8192 px, or an explicit `edge` of 256–8192 px) | full (1:1), ids?, wait?: bool, force?: bool, from?: id, backward?: bool, background?: bool, row?: bool, queue?: bool} — render the grid thumbnail and loupe view of the selected photos (when more than one is selected; else all in view) into the preview cache (memory and disk), in the background unless `wait`. Photos whose previews are there already (big enough) are skipped unless `force`; the photos nearest `from` go first. `background`: the background preparation's build (two lanes, waits while the photo on screen renders; a build asked for replaces it). `row: false`: no row of its own in the activity stack (the caller's row shows it) → {total, done, failed, skipped, shared, running}. One build runs at a time (this, or Build / Discard Smart Previews in the background; the background preparation gives way to a build asked for): while one runs another is refused, or with queue waits in line for it and starts by itself when the builds ahead of it end → {queued: its activity id, place: 1 = next}. It builds the photos chosen when it was asked; activity.list shows it waiting, activity.cancel takes it out of the line. Not with wait while one runs",
            always,
            build
        ),
        cmd!(read "library.previewProgress", "Preview Build Progress", [], None, "{} → {total, done, failed, repaired, skipped, shared, again, background, held, deferred, running, cancelled, what, error} | null — `again`: photos left out because a camera profile changed after the build was asked for (not in `done`); a build of them follows by itself, unless this one is stopped, its library closed or the waiting build of them cancelled; `held`: the background build has finished its in-flight photos and is waiting for the face scan; `deferred`: the window is hidden, so the automatic build finishes its in-flight photos and stops; it resumes when the window is shown again", always, |s, _| {
            Ok(s.preview_build.as_ref().map_or(Value::Null, |b| b.json()))
        }),
        cmd!(read "prefs.backgroundPrep", "Background Preparation Settings", [], None, "{} → {app, library|null, settings (in use), own: bool (this library keeps its own), building} — what is prepared in the background per mode (culling | library: previews of every photo in view, ahead = maximum photos ahead rendered for the loupe, eyeAhead = photos ahead whose eye focus strip is worked out, scope all|marked|onScreen; develop: ahead = maximum photos kept decoded ready to edit, scope). Set ahead to 0 to turn off neighbour preparation. The loupe may prepare fewer photos when memory is tight.", always, |s, _| {
            Ok(s.prep_json())
        }),
        cmd!(
            "prefs.setBackgroundPrep",
            "Set Background Preparation",
            [],
            None,
            "{settings?: partial {culling?, library?, develop?} (unknown fields rejected), library?: bool (this library's own settings; else the app-wide ones), reset?: bool (requires an open library and cannot be combined with settings)} → as prefs.backgroundPrep",
            always,
            |s, p| {
                const C: &str = "prefs.setBackgroundPrep";
                let library = match p.get("library") {
                    Some(Value::Bool(value)) => *value,
                    Some(_) => return Err(bad(C, "library must be a boolean")),
                    None => false,
                };
                let reset = match p.get("reset") {
                    Some(Value::Bool(value)) => *value,
                    Some(_) => return Err(bad(C, "reset must be a boolean")),
                    None => false,
                };
                if reset {
                    if p.get("settings").is_some() {
                        return Err(bad(C, "settings cannot be combined with reset"));
                    }
                    if s.library.is_none() {
                        return Err(bad(C, "no library is open"));
                    }
                    s.clear_library_prep()?;
                    return Ok(s.prep_json());
                }
                if library && s.library.is_none() {
                    return Err(bad(C, "no library is open"));
                }
                let base = if library { s.prep.library.unwrap_or(s.prep.app) } else { s.prep.app };
                let next = match p.get("settings") {
                    Some(patch) if patch.is_object() => base.patched(patch).map_err(|e| bad(C, e))?,
                    Some(_) => return Err(bad(C, "settings must be an object")),
                    None => base,
                };
                s.set_prep_settings(next, library)?;
                Ok(s.prep_json())
            }
        ),
        cmd!(
            "library.cancelPreviews",
            "Cancel Preview Build",
            [],
            None,
            "{} → as library.previewProgress, with warnings if the stop could not be saved",
            always,
            |s, _| {
                // Choose one target before signalling the worker, which can finish immediately.
                let warned = if let Some(b) = s.preview_build.as_ref().filter(|b| b.running()).cloned() {
                    s.cancel_preview_build(&b)
                } else {
                    s.cancel_prep_plan()
                };
                let mut result = s.preview_build.as_ref().map_or(Value::Null, |b| b.json());
                if warned {
                    result["warnings"] = json!([crate::prep::PREP_STOP_WARNING]);
                }
                Ok(result)
            }
        ),
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{jobs_for, run_photo};
    use crate::Session;
    use crate::media::SourceRef;

    // Given a preview-only raw, its proxy goes stale with the look version: the embedded JPEG's colour
    // space can change with it (#2654); a rendered photo's proxy does not
    #[test]
    fn preview_only_raws_follow_the_look_version() {
        use lightcraft_catalog::{MediaKind, Photo, PhotoId, Source};
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.cr3".into() }, "x.cr3", "CR3", 6000, 4000, "2026-10-23T00:00:00");
        ph.kind = MediaKind::Raw;
        assert!(super::preview_fitted_look(&ph), "a developed CR3");
        ph.set_preview_only(Some("unsupported".into()));
        assert!(super::preview_fitted_look(&ph), "a preview-only CR3");
        ph.kind = MediaKind::Image;
        ph.format = "JPG".into();
        ph.set_preview_only(None);
        assert!(!super::preview_fitted_look(&ph), "a JPEG");
    }

    // Given a photo's preview jobs, the grid thumbnail is made from the source the view decoded, not
    // by reading the file again (here: a thumbnail job pointing at a file that is not there)
    #[test]
    fn preview_build_makes_the_thumbnail_from_the_views_source() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let mut jobs = jobs_for(&mut s, id, Some(512));
        assert_eq!(jobs.len(), 2, "view and thumbnail");
        assert!(jobs[0].view_cache.is_some(), "the view renders first");
        jobs[1].source = SourceRef::File {
            path: "/nonexistent/photo.arw".into(),
            max_edge: 512,
            loader: None,
            fallback: None,
            denoise: None,
            camera_profile: None,
            outliers: false,
            infrared: false,
            lens: None,
            reduced: None,
        };
        assert!(run_photo(jobs, false), "the thumbnail rendered from the view's decoded source");
    }

    // A lane can finish checking the cache after a library switch has saved its budget.
    #[test]
    fn a_retired_build_cannot_accept_a_cached_view() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        assert!(run_photo(jobs_for(&mut s, id, Some(512)), false));
        let jobs = jobs_for(&mut s, id, Some(640));
        let build = || super::PreviewBuild { sizes: super::BuildSizes { minimum: Some(512), ..Default::default() }, ..Default::default() };
        let live = build();
        let old = build();
        old.stop_view_writes();
        assert!(super::built_for(&jobs, Some(&live.sizes)));
        assert!(live.sizes.prepared_edge(640) < 640, "the current build recorded the smaller cached view");
        assert!(!super::built_for(&jobs, Some(&old.sizes)));
        assert_eq!(old.sizes.prepared_edge(640), 640, "the old build's accounting is frozen");
    }

    // A small original's cached view within the tolerance of its own size is a full view.
    #[test]
    fn a_small_original_within_tolerance_keeps_the_prepared_edge() {
        let sizes = |step| super::BuildSizes { minimum: Some(2048), step, ..Default::default() };
        let small = sizes(Some(3072));
        small.record(lightcraft_catalog::PhotoId(1), 2975, 3000);
        small.record_reused(2975, 3000);
        assert_eq!(small.prepared_edge(3072), 3072);
        assert_eq!(small.limit_to_reused(3072), 3072);
        small.record(lightcraft_catalog::PhotoId(1), 2900, 3000);
        small.record_reused(2900, 3000);
        assert_eq!(small.prepared_edge(3072), 2048);
        assert_eq!(small.limit_to_reused(3072), 2900);
        let full = sizes(Some(3000));
        full.record(lightcraft_catalog::PhotoId(1), 2975, 3000);
        assert_eq!(full.prepared_edge(3000), 2048, "a view short of a full-sized request is short");
    }

    #[test]
    fn preview_build_fails_when_only_the_thumbnail_cannot_be_written() {
        let dir = crate::tests::TestDir::new("preview-thumbnail-write");
        let blocked = dir.join("thumbnails");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let cache = super::Arc::new(lightcraft_preview::PreviewCache::with_disk(8 << 20, &blocked, 8 << 20));
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let mut jobs = jobs_for(&mut s, id, Some(512));
        let mut thumbnail = jobs.pop().unwrap();
        let key = thumbnail.cache.as_ref().unwrap().1;
        thumbnail.cache_generation = cache.generation();
        thumbnail.cache = Some((cache.clone(), key));
        let (view_cache, view_key) = jobs[0].view_cache.as_ref().unwrap().clone();
        jobs.push(thumbnail.clone());

        assert!(!run_photo(jobs, false), "the thumbnail write failure fails the photo");
        assert!(view_cache.stored_dims(view_key).is_some(), "the view preview succeeded");
        assert!(cache.get_memory(key).is_some(), "the failed write left a memory copy");
        assert!(!run_photo(vec![thumbnail.clone()], false), "the memory copy still needs to be written");
        std::fs::remove_file(&blocked).unwrap();
        assert!(run_photo(vec![thumbnail], false), "a retry writes the cached thumbnail");
        assert!(cache.stored_dims(key).is_some());
    }

    // Given many photos, a standard preview build renders them side by side and counts every one
    #[test]
    fn preview_build_of_many_photos_counts_each_once() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
        assert!(ids.len() > 4);
        let r = s.execute("library.buildPreviews", &json!({"size": "standard", "edge": 512, "ids": ids, "wait": true})).unwrap();
        assert_eq!(r["done"], json!(ids.len()), "{r}");
        assert_eq!(r["total"], json!(ids.len()));
        assert_eq!(r["failed"], json!(0));
    }
    // Given a build whose worker dies (or can't start), the build reads as finished and its row goes, so that a
    // build waiting in line starts instead of being refused as "already running"
    #[test]
    fn a_build_whose_worker_dies_reads_as_finished_before_its_row_goes() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        let s = Session::with_demo();
        let state = Arc::new(super::PreviewBuild::default());
        let run = super::Running { task: Some(super::task_for(&s, &state)), state: state.clone() };
        assert!(s.activity.lane_busy(crate::activity::Lane::Previews));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _run = run;
            panic!("synthetic worker panic");
        }));
        assert!(r.is_err());
        assert!(state.finished.load(Ordering::Relaxed));
        assert_eq!(state.error().as_deref(), Some("the build stopped unexpectedly"), "a crash is not a success that built nothing");
        assert!(!s.activity.lane_busy(crate::activity::Lane::Previews));
    }

    // Given a held build with no photo left, a lane leaves instead of waiting for the face scan to end
    #[test]
    fn a_held_lane_leaves_when_no_photo_is_left() {
        let state = super::PreviewBuild::default();
        state.set_scan_hold(true);
        assert!(state.admit_background_lane(&|| true).is_none(), "nothing is left to wait for");
    }

    // Given a build that marked itself finished, its row going leaves no error
    #[test]
    fn a_build_that_finished_leaves_no_error() {
        use std::sync::Arc;
        use std::sync::atomic::Ordering;

        let s = Session::with_demo();
        let state = Arc::new(super::PreviewBuild::default());
        let run = super::Running { task: Some(super::task_for(&s, &state)), state: state.clone() };
        state.finished.store(true, Ordering::Release);
        drop(run);
        assert!(state.error().is_none());
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod smart_provenance_tests {
    use super::{Ages, SmartJob, smart_run};
    use crate::media::{SourceLevel, SourceRef};
    use crate::smart::PreviewPath;
    use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    use std::path::Path;
    use std::sync::Arc;

    fn temp(tag: &str) -> std::io::Result<std::path::PathBuf> {
        let dir = std::env::temp_dir().join(format!("lc-smart-provenance-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn rendered_photo(dir: &Path, id: u64, name: &str) -> Photo {
        let source = Source::File { path: dir.join(name).to_string_lossy().into_owned() };
        Photo::new(PhotoId(id), source, name, "JPEG", 32, 24, "")
    }

    fn kelvin_raw(dir: &Path) -> std::io::Result<Photo> {
        let mut photo = rendered_photo(dir, 1, "original.arw");
        photo.format = "ARW".into();
        photo.kind = MediaKind::Raw;
        photo.source_relative_wb = Some(false);
        photo.as_shot_wb = Some((6500.0, 0.0));
        let path = dir.join("original.arw");
        std::fs::write(&path, b"original camera data")?;
        photo.content_hash = crate::cmd::missing::file_hash(&path.to_string_lossy());
        Ok(photo)
    }

    fn job(dir: &Path, photo: &Photo, source: SourceRef, ages: Ages) -> SmartJob {
        SmartJob {
            whites: Default::default(),
            refresh_only: false,
            online_only: |_| false,
            id: photo.id,
            path: PreviewPath::new(dir, photo),
            source: Some(source),
            ages,
            availability: Default::default(),
        }
    }

    #[test]
    fn smart_folder_move_drains_readings_and_refuses_late_publication() {
        let root = crate::tests::TestDir::new("smart-folder-publication");
        let mut session = crate::Session::new();
        session.open_library(root.join("library"), false).unwrap();
        let dir = session.media.smart_dir.clone().unwrap();
        std::fs::create_dir(&dir).unwrap();
        let photo = kelvin_raw(&root).unwrap();
        let path = crate::smart::sharded_file_path(&dir, &photo);
        let moved = root.join("moved");
        let new_path = crate::smart::sharded_file_path(&moved, &photo);
        let id = photo.id;
        let previous = photo.as_shot_wb;
        let read = Some((5100.0, 3.0));
        let bytes =
            crate::smart::encode(&lightcraft_raster::Rgb32f::new(32, 24), Some(&lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() }))
                .unwrap();
        let old = super::FolderEpoch::capture(&session);
        let target = super::SmartWhiteTarget::new(&session.media, &photo).unwrap();
        session.commit("Add", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        {
            let _locks = old.lock();
            super::write_smart_preview(&dir, &path, &bytes, crate::lens_profiles::cache_key(), read, &[target], &old).unwrap();
        }

        let params = serde_json::json!({"path": moved, "existing": "move"});
        let busy = old.whites.try_publication().unwrap();
        let error = super::smart_location(&mut session, &params).unwrap_err().to_string();
        assert!(error.contains("Try again"), "{error}");
        assert!(!moved.exists());
        assert_eq!(session.catalog.photo(id).unwrap().as_shot_wb, previous);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        drop(busy);

        assert_eq!(session.execute("library.smartPreviewsLocation", &params).unwrap()["handled"], 1);
        assert_eq!(session.catalog.photo(id).unwrap().as_shot_wb, read);
        assert_eq!(std::fs::read(&new_path).unwrap(), bytes);
        assert!(!path.exists());
        // A worker still running for the old folder writes nothing there.
        let late = rendered_photo(&root, 2, "late.jpg");
        let late_path = crate::smart::sharded_file_path(&dir, &late);
        let pixels = crate::media::DecodedSource::new(Arc::new(lightcraft_raster::Rgb32f::new(32, 24)), None);
        let queued = job(&dir, &late, SourceRef::Loaded(Box::new(pixels)), Ages::of(&late));
        let result = smart_run(&dir, true, None, vec![queued], None, &old);
        assert!(result.err().is_some_and(|e| e.contains("folder changed")));
        assert!(!late_path.exists());
        assert!(super::FolderEpoch::capture(&session).check().is_ok());
        assert!(session.smart_whites.try_publication().is_ok());
    }

    #[test]
    fn retired_refresh_leaves_both_markers_for_the_next_scan() {
        let dir = crate::tests::TestDir::new("retired-smart-refresh");
        let photo = rendered_photo(&dir, 1, "original.jpg");
        let path = crate::smart::sharded_file_path(&dir, &photo);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let image = lightcraft_raster::Rgb32f::new(32, 24);
        let bytes = crate::smart::encode(&image, None).unwrap();
        let start = b"LCSP1\n".len();
        let nl = start + bytes[start..].iter().position(|b| *b == b'\n').unwrap();
        let mut header: serde_json::Value = serde_json::from_slice(&bytes[start..nl]).unwrap();
        header["enc"] = serde_json::json!(0);
        let mut stale = bytes[..start].to_vec();
        stale.extend_from_slice(header.to_string().as_bytes());
        stale.extend_from_slice(&bytes[nl..]);
        std::fs::write(&path, &stale).unwrap();
        assert!(crate::smart::is_stale_for(&path, false, true));

        let mut session = crate::Session::new();
        session.media.smart_dir = Some(dir.to_path_buf());
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let epoch = session.media.smart_folder_epoch.clone();
        let retire = epoch.clone();
        let pixels = image.clone();
        session.media.file_loader = Some(Arc::new(move |_, _, _| {
            retire.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok((pixels.clone(), Default::default()))
        }));
        super::refresh_stale_smart_previews(&mut session).unwrap().join().unwrap();
        assert_ne!(epoch.load(std::sync::atomic::Ordering::SeqCst), 0, "the folder was retired during the decode");
        assert_eq!(std::fs::read(&path).unwrap(), stale);
        assert!(!crate::smart::look_checked(&dir));
        assert!(!crate::smart::source_checked(&dir));

        session.media.file_loader = Some(Arc::new(move |_, _, _| Ok((image.clone(), Default::default()))));
        super::refresh_stale_smart_previews(&mut session).unwrap().join().unwrap();
        assert!(!crate::smart::is_stale_for(&path, false, true));
        assert!(crate::smart::look_checked(&dir));
        assert!(crate::smart::source_checked(&dir));
    }

    #[test]
    fn opening_refresh_cannot_recreate_a_discarded_proxy() {
        let dir = temp("discard-before-refresh").unwrap();
        let photo = rendered_photo(&dir, 1, "original.jpg");
        let source = crate::media::DecodedSource::new(Arc::new(lightcraft_raster::Rgb32f::new(32, 24)), None);
        let mut queued = job(&dir, &photo, SourceRef::Loaded(Box::new(source)), Ages::of(&photo));
        queued.refresh_only = true;
        let path = queued.path.write_path().to_owned();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"incomplete").unwrap();
        assert!(queued.path.needs_refresh(|_| false));
        std::fs::remove_file(&path).unwrap();
        let result = smart_run(&dir, true, None, vec![queued], None, &super::FolderEpoch::default()).unwrap();
        assert_eq!(result.built, 0);
        assert!(result.failed.is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn damaged_shard_never_relabels_cached_legacy_fallback_and_repairs_from_online_original() {
        let dir = temp("legacy-fallback").unwrap();
        let mut photo = Photo::new(
            PhotoId(1),
            Source::File { path: dir.join("offline.arw").to_string_lossy().into_owned() },
            "offline.arw",
            "ARW",
            48,
            32,
            "2026-11-02T00:00:00",
        );
        photo.kind = MediaKind::Raw;
        let shard = crate::smart::sharded_file_path(&dir, &photo);
        let legacy = dir.join(crate::smart::file_name(&photo));
        std::fs::create_dir_all(shard.parent().unwrap()).unwrap();
        let mut image = lightcraft_raster::Rgb32f::new(48, 32);
        image.data.fill([0.25, 0.3, 0.2]);
        let facts = lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() };
        let bytes = crate::smart::encode(&image, Some(&facts)).unwrap();
        let start = b"LCSP1\n".len();
        let nl = start + bytes[start..].iter().position(|b| *b == b'\n').unwrap();
        let mut head: serde_json::Value = serde_json::from_slice(&bytes[start..nl]).unwrap();
        head["lens_db"] = serde_json::json!(crate::lens_profiles::cache_key().wrapping_add(1));
        let mut old = bytes[..start].to_vec();
        old.extend_from_slice(head.to_string().as_bytes());
        old.extend_from_slice(&bytes[nl..]);
        std::fs::write(&legacy, &old).unwrap();
        std::fs::write(&shard, b"broken").unwrap();
        assert!(crate::smart::is_stale_for(&legacy, true, true));
        assert!(!crate::smart::is_stale_for(&shard, true, true), "a damaged header is not stale");

        let mut session = crate::Session::new();
        session.media.smart_dir = Some(dir.clone());
        session.media.file_loader = Some(Arc::new(|_, _, _| Err("original is offline".into())));
        // Reproduce the UI cache selecting legacy while the worker sees the damaged shard.
        let cached_missing = shard.to_string_lossy().into_owned();
        session.media.availability.set_probe(Arc::new(move |path| path != cached_missing));
        let source = session.media.source_ref(&photo, SourceLevel::Preview);
        assert!(matches!(&source, SourceRef::File { fallback: Some(p), .. } if p.candidates().contains(&legacy)));
        assert!(source.load_source().unwrap().from_proxy, "the renderer can still use the offline fallback");
        let counts = smart_run(&dir, false, None, vec![job(&dir, &photo, source, Ages::of(&photo))], None, &super::FolderEpoch::default()).unwrap();
        assert_eq!((counts.built, counts.repaired, counts.refreshed, counts.stale_kept, counts.failed.len()), (1, 0, 0, 1, 0));
        assert_eq!(std::fs::read(&shard).unwrap(), b"broken", "a failed repair leaves its destination untouched");
        assert_eq!(std::fs::read(&legacy).unwrap(), old);
        assert!(crate::smart::load(&legacy).unwrap().from_proxy);

        session.media.file_loader = Some(Arc::new(move |_, _, _| Ok((image.clone(), facts.clone()))));
        let source = session.media.source_ref(&photo, SourceLevel::Preview);
        let counts = smart_run(&dir, false, None, vec![job(&dir, &photo, source, Ages::of(&photo))], None, &super::FolderEpoch::default()).unwrap();
        assert_eq!((counts.built, counts.repaired, counts.refreshed, counts.failed.len()), (1, 0, 1, 0));
        assert!(crate::smart::is_valid(&shard));
        assert!(!crate::smart::is_stale_for(&shard, true, true));
        assert_eq!(std::fs::read(&legacy).unwrap(), old, "repair does not overwrite the valid legacy copy");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_target_never_encodes_proxy_sources_but_keeps_valid_offline_proxies() {
        let dir = temp("missing-target").unwrap();
        let cached = rendered_photo(&dir, 1, "cached.jpg");
        let cached_path = PreviewPath::new(&dir, &cached);
        let legacy = dir.join(crate::smart::file_name(&cached));
        let image = lightcraft_raster::Rgb32f::new(48, 32);
        let bytes = crate::smart::encode(&image, Some(&Default::default())).unwrap();
        std::fs::write(&legacy, &bytes).unwrap();
        let loaded = crate::smart::load(&legacy).unwrap();
        assert!(loaded.info.is_some(), "stored facts do not confer original provenance");
        let mut reduced = crate::media::DecodedSource::new(Arc::new(image.clone()), Some(Default::default()));
        reduced.reduced = true;
        let sources = [
            SourceRef::Loaded(Box::new(reduced)),
            SourceRef::Loaded(Box::new(loaded.clone())),
            SourceRef::Fit { from: Box::new(loaded), max_edge: 24 },
            SourceRef::Smart { path: cached_path.clone(), decoded: None },
        ];
        let ages = Ages { look: true, source: true, measured: true };
        for (i, source) in sources.into_iter().enumerate() {
            let photo = rendered_photo(&dir, 2, &format!("missing-{i}.jpg"));
            let target = crate::smart::sharded_file_path(&dir, &photo);
            let counts = smart_run(&dir, false, None, vec![job(&dir, &photo, source, ages)], None, &super::FolderEpoch::default()).unwrap();
            assert_eq!((counts.built, counts.repaired, counts.failed.len()), (0, 0, 1));
            assert!(!target.exists());
        }
        let source = SourceRef::Smart { path: cached_path, decoded: None };
        let counts = smart_run(&dir, false, None, vec![job(&dir, &cached, source, ages)], None, &super::FolderEpoch::default()).unwrap();
        assert_eq!((counts.built, counts.repaired, counts.failed.len()), (1, 0, 0));
        assert_eq!(std::fs::read(&legacy).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn smart_command_reads_original_instead_of_cached_pixels() {
        let dir = temp("fresh-original").unwrap();
        let photo = Photo::new(
            PhotoId(1),
            Source::File { path: dir.join("original.arw").to_string_lossy().into_owned() },
            "original.arw",
            "ARW",
            32,
            24,
            "2026-11-04T00:00:00",
        );
        let path = crate::smart::sharded_file_path(&dir, &photo);
        let mut session = crate::Session::new();
        session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.media.smart_dir = Some(dir.clone());
        session.media.insert(PhotoId(1), SourceLevel::Preview, Arc::new(lightcraft_raster::Rgb32f::new(32, 24)));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        // The new culling path can serve a prepared view without decoding. It must
        // never become the source of a smart preview's linear original pixels.
        let view = session.loupe_job(PhotoId(1), 32, 24, true).unwrap();
        let (cache, key) = view.view_cache.as_ref().unwrap();
        cache.put_memory(*key, Arc::new(lightcraft_raster::Rgba8::from_fn(32, 24, |_, _| [255, 0, 255, 255])));
        let cached = view.run();
        assert_eq!(cached.quick, Some(crate::media::QuickSource::Cached));
        assert_eq!(cached.rendered.unwrap().image.data[0], [255, 0, 255, 255]);
        session.media.file_loader = Some(Arc::new(move |_, _, with| {
            assert!(with.dcp.is_none(), "smart previews keep the original camera colour");
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut pixels = lightcraft_raster::Rgb32f::new(32, 24);
            pixels.data.fill([0.4; 3]);
            Ok((pixels, Default::default()))
        }));
        let result = session.execute("library.smartPreviews", &serde_json::json!({"ids": [1]})).unwrap();
        assert_eq!(result["built"], 1, "{result}");
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "the original must be decoded afresh");
        let loaded = crate::smart::load(&path).unwrap();
        assert!(loaded.image.data[0].iter().all(|v| *v > 0.3), "neither cached black sources nor prepared magenta views are original pixels");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn smart_build_and_refresh_keep_hot_pixel_settings_and_learn_the_original_white() {
        for outliers in [false, true] {
            let dir = temp(if outliers { "fresh-hot-on" } else { "fresh-hot-off" }).unwrap();
            let mut photo = kelvin_raw(&dir).unwrap();
            if let Some(hash) = &mut photo.content_hash {
                hash.push_str(":copy");
            }
            let mut settings = lightcraft_develop::DevelopSettings::for_raw(5200.0, 0.0);
            settings.detail.nr_outliers = outliers;
            photo.develop = Arc::new(settings);
            let path = crate::smart::sharded_file_path(&dir, &photo);
            let mut copy = photo.clone();
            copy.id = PhotoId(2);
            copy.copy_of = Some(photo.id);
            copy.as_shot_wb = Some((6200.0, 4.0));
            let mut session = crate::Session::new();
            for photo in [photo, copy] {
                session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            }
            session.media.smart_dir = Some(dir.clone());
            // A valid, matching raw decode in memory is still not a fresh original.
            let cached = crate::media::DecodedSource {
                outliers,
                ..crate::media::DecodedSource::new(
                    Arc::new(lightcraft_raster::Rgb32f::new(32, 24)),
                    Some(lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() }),
                )
            };
            session.media.insert_source(PhotoId(1), SourceLevel::Preview, cached);
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let log = seen.clone();
            session.media.file_loader = Some(Arc::new(move |_, _, with| {
                assert!(with.dcp.is_none(), "smart pixels keep the original camera colour");
                log.lock().unwrap().push(with.outliers);
                let value = if with.outliers { 0.4 } else { 0.2 };
                Ok((
                    lightcraft_raster::Rgb32f::from_fn(32, 24, |_, _| [value; 3]),
                    lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 3.0, ..Default::default() },
                ))
            }));
            let command = serde_json::json!({"ids": [1, 2]});
            let white = |s: &crate::Session, id| s.catalog.photo(PhotoId(id)).unwrap().as_shot_wb;
            let result = session.execute("library.smartPreviews", &command).unwrap();
            assert_eq!(result["built"], 2, "{result}");
            assert_eq!(*seen.lock().unwrap(), [outliers], "both targets share one original decode");
            assert_eq!(white(&session, 1), Some((5100.0, 3.0)));
            assert_eq!(white(&session, 2), white(&session, 1), "the reusable proxy shares the verified original reading");

            let old_white = Some((6500.0, 0.0));
            for id in [PhotoId(1), PhotoId(2)] {
                session.catalog.apply(Op::SetAsShotWb { id, wb: old_white }).unwrap();
            }
            assert_eq!(session.execute("library.smartPreviews", &command).unwrap()["built"], 2);
            assert_eq!(white(&session, 1), old_white, "a subsequent reuse has no verified original reading");
            assert_eq!(white(&session, 2), old_white);
            let check_pixels = || {
                let proxy = crate::smart::load(&path).unwrap();
                let expected = if outliers { 0.4 } else { 0.2 };
                assert!(
                    proxy.image.data.iter().flatten().all(|v| (v - expected).abs() < 0.02),
                    "the loaded proxy carries the requested decode, not cached black pixels"
                );
                assert!(proxy.from_proxy && !proxy.outliers, "a proxy has no raw mosaic decode flag");
                assert!(proxy.fits_outliers(false) && proxy.fits_outliers(true), "offline proxies retain the upstream no-mosaic contract");
            };
            check_pixels();
            // Force a stale look without changing its pixels, then exercise the actual refresh worker.
            let bytes = std::fs::read(&path).unwrap();
            let start = b"LCSP1\n".len();
            let nl = start + bytes[start..].iter().position(|b| *b == b'\n').unwrap();
            let mut header: serde_json::Value = serde_json::from_slice(&bytes[start..nl]).unwrap();
            header["look_version"] = serde_json::json!(0);
            let mut stale = bytes[..start].to_vec();
            stale.extend_from_slice(header.to_string().as_bytes());
            stale.extend_from_slice(&bytes[nl..]);
            std::fs::write(&path, stale).unwrap();
            assert!(crate::smart::is_stale_for(&path, true, true));
            super::refresh_stale_smart_previews(&mut session).unwrap().join().unwrap();
            if outliers {
                // A newer catalog reading must win over an in-flight refresh.
                session.catalog.apply(Op::SetAsShotWb { id: PhotoId(1), wb: Some((5300.0, 1.0)) }).unwrap();
            }
            session.start_waiting();
            assert_eq!(white(&session, 1), Some(if outliers { (5300.0, 1.0) } else { (5100.0, 3.0) }));
            assert_eq!(white(&session, 2), Some((5100.0, 3.0)), "refresh shares its verified reading with the copy");

            assert_eq!(*seen.lock().unwrap(), [outliers, outliers], "refresh also decodes a fresh original with the photo's option");
            assert!(!crate::smart::is_stale_for(&path, true, true));
            check_pixels();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_build_of_one_copy_teaches_the_unselected_copy_sharing_its_proxy() {
        let dir = temp("unselected-copy-white").unwrap();
        let photo = kelvin_raw(&dir).unwrap();
        let mut copy = photo.clone();
        copy.id = PhotoId(2);
        copy.copy_of = Some(photo.id);
        copy.as_shot_wb = Some((6200.0, 4.0));
        let mut session = crate::Session::new();
        for photo in [photo, copy] {
            session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        session.media.smart_dir = Some(dir.clone());
        session.media.file_loader = Some(Arc::new(|_, _, _| {
            Ok((
                lightcraft_raster::Rgb32f::filled(32, 24, [0.4; 3]),
                lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 3.0, ..Default::default() },
            ))
        }));
        let result = session.execute("library.smartPreviews", &serde_json::json!({"ids": [1]})).unwrap();
        assert_eq!(result["built"], 1, "{result}");
        for id in [PhotoId(1), PhotoId(2)] {
            assert_eq!(session.catalog.photo(id).unwrap().as_shot_wb, Some((5100.0, 3.0)));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resolved_dcp_blocks_smart_white_learning_at_scheduling_and_application() {
        let dir = temp("dcp-white").unwrap();
        let mut photo = kelvin_raw(&dir).unwrap();
        let profile_id = "dcp:test-profile";
        Arc::make_mut(&mut photo.develop).profile.id = profile_id.into();
        let path = crate::smart::sharded_file_path(&dir, &photo);
        let previous = photo.as_shot_wb;
        let mut session = crate::Session::new();
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.media.smart_dir = Some(dir.clone());
        session.media.file_loader = Some(Arc::new(|_, _, with| {
            assert!(with.dcp.is_none(), "smart pixels always use the file's own colour");
            Ok((
                lightcraft_raster::Rgb32f::filled(32, 24, [0.4; 3]),
                lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 3.0, ..Default::default() },
            ))
        }));
        let profile = crate::media::LoadedCameraProfile {
            profile: Arc::new(lightcraft_raw::dcp::DcpProfile {
                name: "Test".into(),
                camera_model: "Test Camera".into(),
                color: Default::default(),
                default_black_render: 0,
            }),
            fingerprint: 1,
        };
        let command = serde_json::json!({"id": 1});
        let white = |s: &crate::Session| s.catalog.photo(PhotoId(1)).unwrap().as_shot_wb;
        assert_eq!(super::smart(&mut session, &command).unwrap()["built"], 1);
        session.media.camera_profiles.insert(profile_id.into(), profile);
        session.apply_smart_whites();
        assert_eq!(white(&session), previous, "the profile resolved after scheduling");

        std::fs::remove_file(&path).unwrap();
        assert_eq!(super::smart(&mut session, &command).unwrap()["built"], 1);
        session.media.camera_profiles.remove(profile_id);
        session.apply_smart_whites();
        assert_eq!(white(&session), previous, "the profile was resolved at scheduling");
        let proxy = crate::smart::load(&path).unwrap();
        assert!(proxy.image.data[0].iter().all(|v| (*v - 0.4).abs() < 0.02));

        std::fs::remove_file(&path).unwrap();
        assert_eq!(super::smart(&mut session, &command).unwrap()["built"], 1);
        session.apply_smart_whites();
        assert_eq!(white(&session), Some((5100.0, 3.0)), "an unresolved profile uses the original white");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn smart_white_requires_a_verified_original() {
        let dir = temp("verified-white").unwrap();
        let photo = kelvin_raw(&dir).unwrap();
        let replaced_proxy = crate::smart::sharded_file_path(&dir, &photo);
        std::fs::write(dir.join("original.arw"), b"replacement camera data").unwrap();
        let mut hashless = photo.clone();
        hashless.content_hash = None;
        hashless.id = PhotoId(2);
        let previous = photo.as_shot_wb;
        let mut session = crate::Session::new();
        for photo in [photo, hashless] {
            session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        }
        session.media.smart_dir = Some(dir.clone());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = calls.clone();
        session.media.file_loader = Some(Arc::new(move |_, _, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok((
                lightcraft_raster::Rgb32f::filled(32, 24, [0.4; 3]),
                lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5100.0, as_shot_tint: 3.0, ..Default::default() },
            ))
        }));
        let result = session.execute("library.smartPreviews", &serde_json::json!({"ids": [1, 2]})).unwrap();
        assert_eq!(result["built"], 1, "{result}");
        assert_eq!(result["failed"][0][0], 1, "{result}");
        assert!(result["failed"][0][1].as_str().unwrap().contains("Reload from Disk"), "{result}");
        assert!(!replaced_proxy.exists());
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1, "only the hashless original is decoded");
        for id in [PhotoId(1), PhotoId(2)] {
            assert_eq!(session.catalog.photo(id).unwrap().as_shot_wb, previous);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn smart_white_of_an_offline_original_says_it_is_unavailable() {
        let dir = temp("offline-white").unwrap();
        let photo = kelvin_raw(&dir).unwrap();
        std::fs::remove_file(dir.join("original.arw")).unwrap();
        let mut session = crate::Session::new();
        session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        session.media.smart_dir = Some(dir.clone());
        session.media.file_loader = Some(Arc::new(|_, _, _| Err("decoder: no such file".into())));
        let result = session.execute("library.smartPreviews", &serde_json::json!({"ids": [1]})).unwrap();
        assert_eq!(result["built"], 0, "{result}");
        assert_eq!(result["failed"][0][0], 1, "{result}");
        let message = result["failed"][0][1].as_str().unwrap();
        assert!(message.contains("original unavailable; reconnect it and use Build Smart Previews"), "{result}");
        assert!(!message.contains("try again"), "{result}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A directory or FIFO in the original's place is unavailable too, and checking for it never waits for a writer.
    #[test]
    fn smart_white_of_an_original_that_is_not_a_regular_file_says_it_is_unavailable() {
        let dir = temp("irregular-white").unwrap();
        let photo = kelvin_raw(&dir).unwrap();
        let original = dir.join("original.arw");
        std::fs::remove_file(&original).unwrap();
        let mut session = crate::Session::new();
        session.media.smart_dir = Some(dir.clone());
        let hash = photo.content_hash.clone().unwrap();
        let load = |session: &mut crate::Session| {
            let source = session.media.source_ref(&photo, SourceLevel::Preview);
            let hash = hash.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(super::load_original(source, Some(&hash)).err());
            });
            rx.recv_timeout(std::time::Duration::from_secs(20))
        };

        std::fs::create_dir(&original).unwrap();
        let read = load(&mut session).expect("a directory is refused at once");
        assert_eq!(read.as_deref(), Some("original unavailable; reconnect it and use Build Smart Previews"));
        std::fs::remove_dir(&original).unwrap();

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            if std::process::Command::new("mkfifo").arg(&original).status().is_ok_and(|s| s.success()) {
                let read = load(&mut session);
                if read.is_err() {
                    // release a blocked open on regression
                    let _ = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&original);
                }
                let read = read.expect("the check waits for a writer");
                assert_eq!(read.as_deref(), Some("original unavailable; reconnect it and use Build Smart Previews"));
            } else {
                lightcraft_testkit::skip!(System, "no mkfifo");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn infrared_smart_previews_keep_separate_pixels_from_stock() {
        let dir = temp("infrared-proxy").unwrap();
        let mut stock = rendered_photo(&dir, 1, "original.arw");
        stock.format = "ARW".into();
        stock.kind = MediaKind::Raw;
        let mut infrared = stock.clone();
        Arc::make_mut(&mut infrared.develop).infrared = true;
        let original_proxy = PreviewPath::new(&dir, &stock);
        let infrared_proxy = PreviewPath::new(&dir, &infrared);
        let mut session = crate::Session::new();
        session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(stock.clone()) }).unwrap();
        session.media.smart_dir = Some(dir.clone());
        session.media.file_loader = Some(Arc::new(|_, _, with| {
            assert!(with.dcp.is_none());
            let value = if with.infrared { [0.4, 0.2, 0.1] } else { [0.2; 3] };
            Ok((lightcraft_raster::Rgb32f::filled(32, 24, value), lightcraft_pipeline::SourceInfo { raw: true, ..Default::default() }))
        }));
        let command = serde_json::json!({"ids": [1]});
        assert_eq!(session.execute("library.smartPreviews", &command).unwrap()["built"], 1);
        let legacy = dir.join(format!("{:032x}.lcsp", lightcraft_preview::Hasher128::new().str(&crate::media::content_key(&stock)).finish().0));
        std::fs::copy(original_proxy.write_path(), &legacy).unwrap();
        assert!(infrared_proxy.load().is_err(), "the stock shard and content-only proxy cannot serve IR");

        session.set_develop_keeping_wb(infrared.id, (*infrared.develop).clone(), "Infrared").unwrap();
        assert_eq!(session.execute("library.smartPreviews", &command).unwrap()["built"], 1);
        session.media.file_loader = None;
        let proxy = session.media.source_ref(&infrared, SourceLevel::Preview).load_source().unwrap();
        assert!(proxy.infrared && proxy.from_proxy);
        assert!(proxy.image.data[0][0] > proxy.image.data[0][2] + 0.1);
        session.media.insert_source(infrared.id, SourceLevel::Preview, proxy);
        let proxy = session.media.source_ref(&stock, SourceLevel::Preview).load_source().unwrap();
        assert!(!proxy.infrared && proxy.from_proxy);
        assert!((proxy.image.data[0][0] - proxy.image.data[0][2]).abs() < 0.02);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn runtime_lens_reload_during_smart_decode_preserves_destinations_and_scan_marker() {
        const CHILD: &str = "LIGHTCRAFT_TEST_SMART_RELOAD_CHILD";
        const DB: &str = r#"<lensdatabase><lens><maker>Test</maker><model>18mm</model><mount>T</mount>
            <cropfactor>1.5</cropfactor><calibration><distortion model="poly3" focal="18" k1="-0.03" />
            </calibration></lens></lensdatabase>"#;
        if std::env::var_os(CHILD).is_none() {
            let dir = temp("runtime-reload-child").unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cmd::previews::smart_provenance_tests::runtime_lens_reload_during_smart_decode_preserves_destinations_and_scan_marker",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env(crate::lens_profiles::ENV, &dir)
                .env("LIGHTCRAFT_CONFIG_DIR", &dir)
                .output()
                .unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let dir = std::path::PathBuf::from(std::env::var_os(crate::lens_profiles::ENV).unwrap());
        let database = dir.join("lens.xml");
        let image = lightcraft_raster::Rgb32f::new(32, 24);
        let old = crate::smart::encode_with_lens_key(&image, None, 0).unwrap();
        let photo = rendered_photo(&dir, 1, "original.jpg");
        let target = crate::smart::sharded_file_path(&dir, &photo);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let ages = Ages { look: true, source: true, measured: true };
        for replace in [false, true] {
            for existing in [None, Some(b"broken".to_vec()), Some(old.clone())] {
                std::fs::write(&database, DB).unwrap();
                crate::lens_profiles::reload();
                let before = crate::lens_profiles::cache_key();
                assert_ne!(before, 0);
                if let Some(bytes) = &existing {
                    std::fs::write(&target, bytes).unwrap();
                } else {
                    let _ = std::fs::remove_file(&target);
                }
                let db_path = database.clone();
                let pixels = image.clone();
                let mut session = crate::Session::new();
                session.media.file_loader = Some(Arc::new(move |_, _, _| {
                    std::fs::write(&db_path, DB.replace("-0.03", "-0.05")).map_err(|e| e.to_string())?;
                    if replace {
                        crate::lens_profiles::replaced();
                    } else {
                        crate::lens_profiles::reload();
                    }
                    Ok((pixels.clone(), Default::default()))
                }));
                let source = session.media.origin_ref_of(&photo, SourceLevel::Preview.max_edge());
                let counts = smart_run(&dir, false, None, vec![job(&dir, &photo, source, ages)], None, &super::FolderEpoch::default()).unwrap();
                assert_ne!(crate::lens_profiles::cache_key(), before);
                if let Some(bytes) = &existing {
                    assert_eq!(std::fs::read(&target).unwrap(), *bytes, "a reload never replaces the previous destination");
                } else {
                    assert!(!target.exists(), "a reload never creates a mislabeled proxy");
                }
                if existing.as_ref() == Some(&old) {
                    assert_eq!(counts.stale_kept, 1);
                } else {
                    assert_eq!(counts.failed.len(), 1);
                    assert!(counts.failed[0].1.contains("lens database changed"));
                }

                // The same change inside the actual background refresh cannot stamp the new DB checked.
                std::fs::write(&database, DB).unwrap();
                crate::lens_profiles::reload();
                std::fs::write(&target, &old).unwrap();
                let source = session.media.origin_ref_of(&photo, SourceLevel::Preview.max_edge());
                super::refresh_stale(&dir, vec![job(&dir, &photo, source, ages)], &super::FolderEpoch::default());
                assert_eq!(std::fs::read(&target).unwrap(), old);
                assert!(!crate::smart::look_checked(&dir));

                // A subsequent stable decode writes B's identity and can complete the scan.
                let pixels = image.clone();
                session.media.file_loader = Some(Arc::new(move |_, _, _| Ok((pixels.clone(), Default::default()))));
                let source = session.media.origin_ref_of(&photo, SourceLevel::Preview.max_edge());
                super::refresh_stale(&dir, vec![job(&dir, &photo, source, ages)], &super::FolderEpoch::default());
                assert!(!crate::smart::is_stale_for(&target, true, true));
                assert!(crate::smart::look_checked(&dir));
                // Reset the marker before the next race attempt.
                crate::smart::mark_look_checked_with_lens_key(&dir, 0).unwrap();
            }
        }
        // A reload between originals can leave some proxies written by B before the scan returns.
        // Returning to A must scan those proxies even if A had already checked the folder.
        std::fs::write(&database, DB).unwrap();
        crate::lens_profiles::reload();
        let key_a = crate::lens_profiles::cache_key();
        crate::smart::mark_look_checked_with_lens_key(&dir, key_a).unwrap();
        let first_photo = rendered_photo(&dir, 1, "first.jpg");
        let second_photo = rendered_photo(&dir, 2, "second.jpg");
        let first = crate::smart::sharded_file_path(&dir, &first_photo);
        let second = crate::smart::sharded_file_path(&dir, &second_photo);
        let older = crate::smart::encode_with_lens_key(&image, None, 0).unwrap();
        for path in [&first, &second] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, &older).unwrap();
        }
        let (db_path, pixels) = (database.clone(), image.clone());
        let mut session = crate::Session::new();
        session.media.file_loader = Some(Arc::new(move |_, _, _| {
            std::fs::write(&db_path, DB.replace("-0.03", "-0.05")).map_err(|e| e.to_string())?;
            crate::lens_profiles::reload();
            Ok((pixels.clone(), Default::default()))
        }));
        let first_source = session.media.origin_ref_of(&first_photo, SourceLevel::Preview.max_edge());
        session.media.file_loader = Some(Arc::new(move |_, _, _| Ok((image.clone(), Default::default()))));
        let second_source = session.media.origin_ref_of(&second_photo, SourceLevel::Preview.max_edge());
        super::refresh_stale(
            &dir,
            vec![job(&dir, &first_photo, first_source, ages), job(&dir, &second_photo, second_source.clone(), ages)],
            &super::FolderEpoch::default(),
        );
        assert_eq!(std::fs::read(&first).unwrap(), older, "a reload during decode preserves the first proxy");
        assert_ne!(crate::lens_profiles::cache_key(), key_a);
        assert!(!crate::smart::is_stale_for(&second, true, true), "the next original was decoded with the new database");

        std::fs::write(&database, DB).unwrap();
        crate::lens_profiles::reload();
        assert_eq!(crate::lens_profiles::cache_key(), key_a);
        assert!(crate::smart::is_stale_for(&second, true, true));
        assert!(!crate::smart::look_checked(&dir), "the aborted scan must invalidate A's old folder marker");
        super::refresh_stale(&dir, vec![job(&dir, &second_photo, second_source, ages)], &super::FolderEpoch::default());
        assert!(!crate::smart::is_stale_for(&second, true, true));
        assert!(crate::smart::look_checked(&dir), "a stable scan makes the folder current again");
    }

    /// Once the folder is retired (a library switch or a location change), the photos still to do are not decoded.
    #[test]
    fn a_retired_folder_stops_the_build_before_it_decodes_the_next_original() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = temp("retired-folder").unwrap();
        let image = lightcraft_raster::Rgb32f::new(32, 24);
        let folder = super::FolderEpoch::default();
        let (calls, retire) = (Arc::new(AtomicUsize::new(0)), folder.shared.clone());
        let seen = calls.clone();
        let mut session = crate::Session::new();
        session.media.file_loader = Some(Arc::new(move |_, _, _| {
            seen.fetch_add(1, Ordering::SeqCst);
            // the first decode is under way when the library is switched
            retire.fetch_add(1, Ordering::SeqCst);
            Ok((image.clone(), Default::default()))
        }));
        let ages = Ages { look: true, source: true, measured: true };
        let photos: Vec<_> = (1..=3).map(|n| rendered_photo(&dir, n, &format!("{n}.jpg"))).collect();
        let jobs = photos
            .iter()
            .map(|photo| job(&dir, photo, session.media.origin_ref_of(photo, SourceLevel::Preview.max_edge()), ages))
            .collect::<Vec<_>>();
        let counts = super::smart_jobs(&dir, None, jobs, None, &folder);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "only the photo under way was decoded");
        assert_eq!(counts.failed.len(), 2, "that one and one for all the rest: {:?}", counts.failed);
        assert_eq!(counts.built, 0);
        for photo in &photos {
            assert!(!crate::smart::sharded_file_path(&dir, photo).exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A build and the opening scan both decode the same stale proxy outside the write lock. The one that commits
    /// second finds the other's finished proxy: it counts it as there instead of reporting a changed file.
    #[test]
    fn a_build_and_the_opening_scan_on_the_same_stale_proxy_report_no_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Mutex, mpsc};
        use std::time::Duration;
        const CHILD: &str = "LIGHTCRAFT_TEST_SMART_OVERLAP_CHILD";
        const WAIT: Duration = Duration::from_secs(20);
        if std::env::var_os(CHILD).is_none() {
            // (a child process: the marker assertions need a lens database that no other test reloads)
            let dir = temp("overlap-child").unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cmd::previews::smart_provenance_tests::a_build_and_the_opening_scan_on_the_same_stale_proxy_report_no_failure",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env(crate::lens_profiles::ENV, &dir)
                .env("LIGHTCRAFT_CONFIG_DIR", &dir)
                .output()
                .unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        let dir = std::path::PathBuf::from(std::env::var_os(crate::lens_profiles::ENV).unwrap());
        let image = lightcraft_raster::Rgb32f::new(32, 24);
        let photo = rendered_photo(&dir, 1, "original.jpg");
        let target = crate::smart::sharded_file_path(&dir, &photo);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        // A proxy written by an older camera-look fit.
        let write_stale = || {
            let bytes = crate::smart::encode(&image, None).unwrap();
            let start = b"LCSP1\n".len();
            let nl = start + bytes[start..].iter().position(|b| *b == b'\n').unwrap();
            let mut header: serde_json::Value = serde_json::from_slice(&bytes[start..nl]).unwrap();
            header["look_version"] = serde_json::json!(0);
            let mut stale = bytes[..start].to_vec();
            stale.extend_from_slice(header.to_string().as_bytes());
            stale.extend_from_slice(&bytes[nl..]);
            std::fs::write(&target, stale).unwrap();
            assert!(crate::smart::is_stale_for(&target, true, true));
        };
        write_stale();

        // A loader that says it has started and then waits to be let go (a closed gate lets it go at once).
        let gated = |pixels: lightcraft_raster::Rgb32f| {
            let (entered_tx, entered_rx) = mpsc::channel::<()>();
            let (go_tx, go_rx) = mpsc::channel::<()>();
            let calls = Arc::new(AtomicUsize::new(0));
            let (seen, entered_tx, go_rx) = (calls.clone(), Mutex::new(entered_tx), Mutex::new(go_rx));
            let loader: crate::media::FileLoader = Arc::new(move |_, _, _| {
                seen.fetch_add(1, Ordering::SeqCst);
                let _ = entered_tx.lock().unwrap().send(());
                let _ = go_rx.lock().unwrap().recv_timeout(WAIT);
                Ok((pixels.clone(), Default::default()))
            });
            (loader, entered_rx, go_tx, calls)
        };
        let ages = Ages { look: true, source: true, measured: true };
        let (build_loader, build_entered, build_go, build_calls) = gated(image.clone());
        let (scan_loader, scan_entered, scan_go, scan_calls) = gated(image.clone());
        let mut session = crate::Session::new();
        session.media.file_loader = Some(build_loader);
        let build_source = session.media.origin_ref_of(&photo, SourceLevel::Preview.max_edge());
        session.media.file_loader = Some(scan_loader);
        let scan_source = session.media.origin_ref_of(&photo, SourceLevel::Preview.max_edge());
        assert!(!crate::smart::look_checked(&dir));

        let build = {
            let (dir, job) = (dir.clone(), job(&dir, &photo, build_source, ages));
            std::thread::spawn(move || smart_run(&dir, false, None, vec![job], None, &super::FolderEpoch::default()))
        };
        build_entered.recv_timeout(WAIT).expect("the build is decoding");
        let scan = {
            let (dir, job) = (dir.clone(), job(&dir, &photo, scan_source, ages));
            std::thread::spawn(move || super::refresh_stale(&dir, vec![job], &super::FolderEpoch::default()))
        };
        scan_entered.recv_timeout(WAIT).expect("the scan is decoding the same proxy");

        // The build commits first; the scan then finds the finished proxy and must not report it as changed.
        drop(build_go);
        let counts = build.join().unwrap().unwrap();
        assert!(counts.failed.is_empty(), "{:?}", counts.failed);
        assert!(!crate::smart::is_stale_for(&target, true, true));
        drop(scan_go);
        scan.join().unwrap();
        assert!(crate::smart::look_checked(&dir), "a scan without a failure writes its marker");
        assert!(crate::smart::source_checked(&dir));
        assert_eq!((build_calls.load(Ordering::SeqCst), scan_calls.load(Ordering::SeqCst)), (1, 1), "nothing is decoded a third time");

        // The other order: a build that commits second counts the scan's proxy as built.
        write_stale();
        let (build_loader, build_entered, build_go, _) = gated(lightcraft_raster::Rgb32f::new(32, 24));
        let (scan_loader, scan_entered, scan_go, _) = gated(lightcraft_raster::Rgb32f::new(32, 24));
        session.media.file_loader = Some(build_loader);
        let build_source = session.media.origin_ref_of(&photo, SourceLevel::Preview.max_edge());
        session.media.file_loader = Some(scan_loader);
        let scan_source = session.media.origin_ref_of(&photo, SourceLevel::Preview.max_edge());
        let scan = {
            let (dir, job) = (dir.clone(), job(&dir, &photo, scan_source, ages));
            std::thread::spawn(move || super::refresh_stale(&dir, vec![job], &super::FolderEpoch::default()))
        };
        scan_entered.recv_timeout(WAIT).expect("the scan is decoding");
        let build = {
            let (dir, job) = (dir.clone(), job(&dir, &photo, build_source, ages));
            std::thread::spawn(move || smart_run(&dir, false, None, vec![job], None, &super::FolderEpoch::default()))
        };
        build_entered.recv_timeout(WAIT).expect("the build is decoding the same proxy");
        drop(scan_go);
        scan.join().unwrap();
        drop(build_go);
        let counts = build.join().unwrap().unwrap();
        assert!(counts.failed.is_empty(), "{:?}", counts.failed);
        assert_eq!(counts.built, 1, "the proxy the scan finished counts as built");
        assert!(!crate::smart::is_stale_for(&target, true, true));
    }
}
