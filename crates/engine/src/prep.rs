//! Preparing photos in the background (PERF-PREVIEW-PREP, notes 47 and 48): while the user culls,
//! the photos ahead are made ready before they are reached, and with the machine otherwise idle
//! the previews of every photo in view are built, so stepping never waits for a render.
//!
//! What is prepared is set per mode, because each mode needs something else:
//! - **Culling** (a folder browsed before import, the Import tab): previews of every photo in the
//!   folder, the next photos' loupe renders and their eye focus strips.
//! - **Library**: the same for the photos in the library's view.
//! - **Develop** (editing): the next photos decoded and kept ready to edit.
//!
//! Each mode has its own switch for the whole-view build, how many photos ahead to prepare (0 =
//! none) and which photos ([`Scope`]). The settings are app-wide (the desktop app keeps them in `ui.json`)
//! and a library can keep its own (its `prefs.json`): a timelapse library prepares nothing while a
//! wedding library prepares everything.
//!
//! The whole-view build is the preview build ([`crate::cmd::previews`]) in its background form: up to two
//! lanes sharing a bounded pool, waiting while the photo on screen is being made ([`foreground`]), nearest photos to the
//! user first and re-aimed as they move ([`crate::cmd::previews::PreviewBuild::focus_on`]), photos
//! with previews skipped, one row in the activity stack that can be cancelled. It starts once the
//! user is culling (a few photos stepped through in the loupe), never just because a library was
//! opened (note 36: opening an old library to look at two photos must not start rebuilding).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use lightcraft_catalog::PhotoId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Session;
use crate::cmd::previews::PreviewBuild;

/// Which photos a mode prepares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Scope {
    /// Every photo in view (the folder, the collection, the filter).
    #[default]
    All,
    /// Only picks, and photos with stars or a colour label.
    Marked,
    /// Only the photo on screen: nothing ahead, nothing in the background.
    OnScreen,
}

impl Scope {
    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "all" => Some(Scope::All),
            "marked" => Some(Scope::Marked),
            "onScreen" => Some(Scope::OnScreen),
            _ => None,
        }
    }
}

/// The most photos prepared ahead of the one on screen.
pub const MAX_AHEAD: u8 = 20;

/// What one mode prepares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModePrep {
    /// Build the previews of every photo in scope in the background.
    pub previews: bool,
    /// Photos ahead (in the direction of travel) whose loupe render is made before they are reached (0 = none).
    pub ahead: u8,
    /// Photos ahead whose eye focus strip is worked out before they are reached (0 = only the one on
    /// screen), for a frontend that shows one (the desktop app doesn't yet).
    pub eye_ahead: u8,
    pub scope: Scope,
}

impl Default for ModePrep {
    fn default() -> Self {
        ModePrep { previews: true, ahead: 5, eye_ahead: 8, scope: Scope::All }
    }
}

/// Editing: what is kept ready for the next photos.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DevelopPrep {
    /// Photos ahead decoded and kept ready to edit (0 = none).
    pub ahead: u8,
    pub scope: Scope,
}

impl Default for DevelopPrep {
    fn default() -> Self {
        DevelopPrep { ahead: 2, scope: Scope::All }
    }
}

/// The background preparation settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PrepSettings {
    pub culling: ModePrep,
    pub library: ModePrep,
    pub develop: DevelopPrep,
}

impl PrepSettings {
    /// Values from files or agents kept in range.
    pub fn sanitized(mut self) -> Self {
        for m in [&mut self.culling, &mut self.library] {
            m.ahead = m.ahead.min(MAX_AHEAD);
            m.eye_ahead = m.eye_ahead.min(MAX_AHEAD);
        }
        self.develop.ahead = self.develop.ahead.min(MAX_AHEAD);
        self
    }

    /// The settings of a browsing mode ([`Mode::Culling`] or [`Mode::Library`]; Develop prepares
    /// views the way the Library does).
    pub fn mode(&self, mode: Mode) -> ModePrep {
        match mode {
            Mode::Culling => self.culling,
            Mode::Library | Mode::Develop => self.library,
        }
    }

    /// Photos ahead to render for the loupe in `mode` (0 when its scope is the photo on screen).
    pub fn ahead(&self, mode: Mode) -> usize {
        match mode {
            Mode::Develop if self.develop.scope == Scope::OnScreen => 0,
            Mode::Develop => usize::from(self.develop.ahead),
            m => {
                let p = self.mode(m);
                if p.scope == Scope::OnScreen { 0 } else { usize::from(p.ahead) }
            }
        }
    }

    /// Photos ahead whose eye focus strip is worked out in `mode`.
    pub fn eye_ahead(&self, mode: Mode) -> usize {
        let p = self.mode(mode);
        if p.scope == Scope::OnScreen { 0 } else { usize::from(p.eye_ahead) }
    }

    /// The scope that applies in `mode`.
    pub fn scope(&self, mode: Mode) -> Scope {
        match mode {
            Mode::Develop => self.develop.scope,
            m => self.mode(m).scope,
        }
    }

    /// Apply the fields of `patch` (a partial object, as `prefs.setBackgroundPrep` takes it).
    pub fn patched(&self, patch: &Value) -> Result<PrepSettings, String> {
        let mut v = serde_json::to_value(self).map_err(|e| e.to_string())?;
        merge(&mut v, patch, 0)?;
        let p: PrepSettings = serde_json::from_value(v).map_err(|e| format!("background preparation settings: {e}"))?;
        Ok(p.sanitized())
    }
}

/// `patch` merged into `into`, objects field by field (two levels deep: mode → field).
fn merge(into: &mut Value, patch: &Value, depth: usize) -> Result<(), String> {
    match (into, patch) {
        (Value::Object(a), Value::Object(b)) if depth < 3 => {
            for (k, v) in b {
                match a.get_mut(k) {
                    Some(old) => merge(old, v, depth + 1)?,
                    None => return Err(format!("unknown background preparation setting `{k}`")),
                }
            }
        }
        (a, b) => *a = b.clone(),
    }
    Ok(())
}

/// What the user is doing, as far as preparation goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Culling,
    Library,
    Develop,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "culling" => Some(Mode::Culling),
            "library" => Some(Mode::Library),
            "develop" => Some(Mode::Develop),
            _ => None,
        }
    }

    /// The mode of what `s` shows when the frontend doesn't say: a folder browsed before import is
    /// culling, anything else the library.
    pub fn of(s: &Session) -> Mode {
        if s.source == crate::LibrarySource::Folder { Mode::Culling } else { Mode::Library }
    }
}

/// Photos the user steps through in the loupe before the whole view is prepared: a library opened
/// to look at one photo starts nothing.
pub const STEPS_BEFORE_BUILD: usize = 3;
/// How long a view whose build couldn't start waits before trying again.
pub const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// Largest stored view for each photo. Consecutive ids with the same edge
/// need just one entry, so building a whole library need not put an entry
/// per photo in its preferences. An edge of zero ends a run.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct ViewEdges(std::collections::BTreeMap<u64, u16>);

impl ViewEdges {
    fn edge(&self, id: u64) -> u16 {
        self.0.range(..=id).next_back().map_or(0, |(_, &e)| e)
    }

    pub(crate) fn keep(&mut self, id: u64, edge: usize) {
        let edge = edge.min(8192) as u16;
        let old = self.edge(id);
        if edge <= old || usize::from(edge) <= crate::cmd::previews::STANDARD_EDGE {
            return;
        }
        // Split at this photo only. Join it to an equal neighbour on either side.
        if let Some(after) = id.checked_add(1) {
            if self.0.get(&after) == Some(&edge) {
                self.0.remove(&after);
            } else {
                self.0.entry(after).or_insert(old);
            }
        }
        if self.0.range(..id).next_back().is_some_and(|(_, &e)| e == edge) {
            self.0.remove(&id);
        } else {
            self.0.insert(id, edge);
        }
    }

    /// Count runs without expanding any range read from the preferences.
    pub(crate) fn extra(&self) -> u64 {
        let mut last = u64::MAX;
        let mut bytes = 0u64;
        for (&first, &edge) in self.0.iter().rev() {
            let count = (last - first).saturating_add(1);
            bytes = bytes.saturating_add(count.saturating_mul(crate::media::preview_extra_bytes(usize::from(edge))));
            last = first.saturating_sub(1);
        }
        bytes
    }
}

/// The background preparation's state in a session.
#[derive(Default)]
pub struct PrepState {
    /// App-wide settings.
    pub app: PrepSettings,
    /// This library's own (`None`: it uses the app-wide ones).
    pub library: Option<PrepSettings>,
    /// Shared with the running build so a change of pace reaches it between photos.
    pub(crate) light: Arc<AtomicBool>,
    /// The background build this preparation started.
    build: Option<Arc<PreviewBuild>>,
    /// The view (its signature) whose build was started, or that the user stopped.
    started_for: Option<u64>,
    declined_for: Option<u64>,
    /// A build that couldn't start: the view (its signature), and when it may try again (not on
    /// every tick while the cause lasts; CodeRabbit on #3080).
    pub retry_at: Option<(u64, web_time::Instant)>,
    /// Tests: the next starts to fail, as a build thread that can't be spawned does.
    #[cfg(test)]
    pub(crate) fail_starts: usize,
    /// The view the steps were counted in, the photo last seen, and the steps.
    steps_in: Option<u64>,
    signature_cache: Option<((u64, usize, Scope, u64), u64)>,
    last_at: Option<PhotoId>,
    steps: usize,
    /// The library this state is of ([`Session::library_generation`]): another one open (opened, or opened again)
    /// starts it afresh ([`Session::follow_library`]), though its view may look the same (the same photo ids, as
    /// many photos).
    library_gen: Option<u64>,
    /// The build whose photos are being planned a slice at a time, and whether the last slice left
    /// photos to plan (the app draws another frame for the next).
    plan: Option<Planning>,
    advancing: bool,
    /// Tests: signatures worked out, photos planned, and the photos a slice plans.
    #[cfg(test)]
    pub(crate) signatures: usize,
    #[cfg(test)]
    pub(crate) planned: usize,
    #[cfg(test)]
    pub(crate) slice: Option<usize>,
    /// The views whose previews a finished build left all there ([`Prepared`]), the latest first, at
    /// most [`MAX_PREPARED`]; kept in the library's `prefs.json`, so opening the library again
    /// doesn't go over its photos.
    pub prepared: Vec<Prepared>,
    /// Builds of the same library can overlap. They share the high-water mark per photo.
    pub(crate) view_edges: Arc<std::sync::Mutex<ViewEdges>>,
    /// Cached total so asking for the budget every frame doesn't scan the ranges.
    pub(crate) retained_extra: u64,
    /// An earlier session or a build still writing may have pruned the cache under its explicit limit.
    pub(crate) verify_on_automatic: bool,
    /// Keep a replaced background build here until its last lane has stopped writing.
    pub(crate) reservations: Vec<Arc<PreviewBuild>>,
    /// Largest loupe used in this library since the cache was opened or discarded.
    pub(crate) largest_loupe: usize,
    /// What the running build records if it ends cleanly, with the library it was started in:
    /// (library generation, what it prepares).
    pending: Option<(u64, Prepared)>,
    /// The view (its signature) and preview edge last looked for among [`Self::prepared`]: a plan begun again for
    /// the same view and edge (an edit while its photos are planned) doesn't go over the whole view again for it.
    checked_for: Option<(u64, usize)>,
    /// Tests: the passes over a whole view for its [`prepared_marker`].
    #[cfg(test)]
    pub(crate) markers: usize,
    /// The last tick would have looked at the view but for the library's denoise index, which
    /// isn't made yet ([`Session::prep_waits_for_denoise_index`]).
    index_wait: bool,
}

/// A background build whose photos are being planned ([`crate::cmd::previews::BuildPlan`]): the
/// view it is for (its signature), the plan, and what the jobs planned so far were made against: the
/// library's preview cache (as it was: its `generation`) and the catalog at `revision` (as of the last tick that found
/// the plan current).
/// A plan that no longer matches them ([`Session::plan_outdated`]) is planned again.
struct Planning {
    sig: u64,
    plan: crate::cmd::previews::BuildPlan,
    cache: Arc<lightcraft_preview::PreviewCache>,
    generation: u64,
    revision: u64,
    /// The edge of the [`Prepared`] the build records if it ends cleanly ([`PrepState::pending`]); its view
    /// is hashed photo by photo as the plan goes ([`ViewMarker`], in the plan).
    standard: usize,
}

#[cfg(test)]
impl PrepState {
    /// Tests: the preview edge the plan under way was made for.
    pub(crate) fn plan_edge(&self) -> Option<usize> {
        self.plan.as_ref().and_then(|p| p.plan.edge())
    }
}

/// A view a background build finished on, as `prefs.json` keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepared {
    /// The view's photos and what their previews are made from ([`prepared_marker`]): an edit, or
    /// another profile, denoised picture or renderer, is another value.
    pub view: u64,
    /// The long edge the view's previews were made at: they serve a request no larger.
    pub edge: usize,
}

impl std::fmt::Debug for PrepState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrepState").field("app", &self.app).field("library", &self.library).field("steps", &self.steps).finish()
    }
}

/// How many prepared views are remembered: a build on another view (an album, a folder, a filter)
/// doesn't make the library forget the big view.
pub const MAX_PREPARED: usize = 8;

impl PrepState {
    /// Keep background rendering light while the user is working here or in another app.
    /// Hosts without an input loop use the normal, still bounded, pace.
    pub fn set_light(&self, light: bool) {
        self.light.store(light, Ordering::Relaxed);
    }

    /// Whether previews at least `marker.edge` large were left all there for `marker.view`.
    pub(crate) fn is_prepared(&self, marker: Prepared) -> bool {
        self.prepared.iter().any(|p| p.view == marker.view && p.edge >= marker.edge)
    }

    /// Remember `marker` as the latest: its view's earlier entry goes, and the oldest entry past
    /// [`MAX_PREPARED`].
    pub(crate) fn remember(&mut self, marker: Prepared) {
        self.prepared.retain(|p| p.view != marker.view);
        self.prepared.insert(0, marker);
        self.prepared.truncate(MAX_PREPARED);
    }

    /// The settings in use.
    pub fn settings(&self) -> PrepSettings {
        self.library.unwrap_or(self.app)
    }
}

/// Until when (ms on [`clock_ms`]) the photo on screen is being made: background work waits.
static FOREGROUND_UNTIL: AtomicU64 = AtomicU64::new(0);

/// How long a foreground signal holds background work back (ms): a little more than a frame
/// apart, so a frontend saying it every frame holds it back the whole time.
const FOREGROUND_HOLD_MS: u64 = 250;

fn clock_ms() -> u64 {
    static START: std::sync::OnceLock<web_time::Instant> = std::sync::OnceLock::new();
    u64::try_from(START.get_or_init(web_time::Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The frontend says the photo on screen is being made (a render it waits for is on its way):
/// background preparation waits until it has been quiet for a moment.
pub fn foreground() {
    FOREGROUND_UNTIL.store(clock_ms().saturating_add(FOREGROUND_HOLD_MS), Ordering::Relaxed);
}

/// Whether the photo on screen is being made now.
pub fn foreground_busy() -> bool {
    #[cfg(test)]
    if TEST_HOLD.load(Ordering::Relaxed) > 0 {
        return true;
    }
    clock_ms() < FOREGROUND_UNTIL.load(Ordering::Relaxed)
}

/// Tests: hold every background build at its foreground wait until released (a synchronization
/// point that doesn't depend on the hold's 250 ms). A count, not a switch: tests running side by
/// side each hold until their own release, and one test's release doesn't free another's build.
#[cfg(test)]
static TEST_HOLD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Holds background builds while it lives (also when the test fails), whatever other holds do.
#[cfg(test)]
pub(crate) struct TestHold;

#[cfg(test)]
impl TestHold {
    pub(crate) fn new() -> Self {
        TEST_HOLD.fetch_add(1, Ordering::Relaxed);
        TestHold
    }
}

#[cfg(test)]
impl Drop for TestHold {
    fn drop(&mut self) {
        // (one release per hold made: never below 0)
        TEST_HOLD.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Wait while the photo on screen is being made. `true`: `cancel` was set meanwhile.
pub fn wait_for_foreground(cancel: &AtomicBool) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    while foreground_busy() {
        if cancel.load(Ordering::Relaxed) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    cancel.load(Ordering::Relaxed)
}

/// Photos the background build holds at once. Both lanes share the same render threads.
pub fn background_lanes() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    if cores >= 8 { 2 } else { 1 }
}

/// One worker while the user is busy, half the machine at rest. The lanes and sessions share
/// each pool. Only hold the lock while getting the pool, and retry a failed start on a later build.
#[cfg(all(not(test), not(target_arch = "wasm32")))]
pub(crate) fn render_pool(light: bool) -> Result<Arc<rayon::ThreadPool>, String> {
    use std::sync::Mutex;
    static LIGHT: Mutex<Option<Arc<rayon::ThreadPool>>> = Mutex::new(None);
    static NORMAL: Mutex<Option<Arc<rayon::ThreadPool>>> = Mutex::new(None);
    let slot = if light { &LIGHT } else { &NORMAL };
    let mut slot = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(pool) = &*slot {
        return Ok(pool.clone());
    }
    let pool = new_render_pool(light)?;
    *slot = Some(pool.clone());
    Ok(pool)
}

/// A new pool of the size the process-wide one has: one worker while the user is busy, else half the machine.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn new_render_pool(light: bool) -> Result<Arc<rayon::ThreadPool>, String> {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let threads = if light { 1 } else { (cores / 2).clamp(1, 32) };
    // (tests: every build has pools of its own, and many builds run at once: a few workers each show
    // that the pace changes, as a wide pool per build would only make them crowd each other out)
    #[cfg(test)]
    let threads = threads.min(4);
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(move |i| format!("lc-previews-{threads}-{i}"))
        .build()
        .map(Arc::new)
        .map_err(|e| format!("could not start background preview workers: {e}"))
}

/// A cheap identity of the photos a build prepares: a build is started once per view. `scope`
/// [`Scope::Marked`]: which of them are marked counts too (marking a photo changes the set).
fn signature(ids: &[PhotoId], s: &Session, scope: Scope) -> u64 {
    let mut h = lightcraft_preview::Hasher128::new();
    h.u64(ids.len() as u64).u64(s.catalog.len() as u64);
    // every id: a sort that moves photos in the middle is another view
    for id in ids {
        h.u64(id.0);
        if scope == Scope::Marked {
            h.u64(u64::from(marked(s, *id)));
        }
    }
    h.finish().0 as u64
}

/// What a build of the view `sig` over the photos `ids` (its scope) is remembered under: the view,
/// and each photo's view-preview key, which holds everything its preview is made from (its develop
/// settings, camera and lens profiles, denoised picture, decoder and renderer). A photo edited, or
/// rendered differently, since the build gives another value, so the view is gone over again.
/// Worked out when a build would start (once per view), from what the photos are then. AI Defringe
/// counts by the correction a photo uses (its model, content and lens profile), not by whether it
/// is in memory now as the renderer's key does: a correction let go of from memory isn't a change.
pub(crate) fn prepared_marker(s: &Session, sig: u64, ids: &[u64]) -> u64 {
    let mut m = ViewMarker::new(sig);
    for id in ids {
        m.add(s, PhotoId(*id));
    }
    m.finish()
}

/// [`prepared_marker`] worked out a photo at a time: a plan adds each photo of its view as it plans it
/// (in the view's order), so no frame goes over the whole view for it.
pub(crate) struct ViewMarker {
    h: lightcraft_preview::Hasher128,
    settings: ViewSettings,
}

/// Hash each shared settings value once. Keep the Arc so the address cannot be
/// reused while computing the keys. A plan must be sendable with the session.
#[derive(Default)]
struct ViewSettings(std::collections::HashMap<usize, (Arc<lightcraft_develop::DevelopSettings>, u64)>);

impl ViewSettings {
    fn hash(&mut self, settings: &Arc<lightcraft_develop::DevelopSettings>) -> u64 {
        self.0.entry(Arc::as_ptr(settings).addr()).or_insert_with(|| (settings.clone(), settings.hash64() ^ crate::files::hot_pixel_key(settings))).1
    }
}

impl ViewMarker {
    pub(crate) fn new(sig: u64) -> Self {
        let mut h = lightcraft_preview::Hasher128::new();
        h.u64(sig);
        ViewMarker { h, settings: ViewSettings::default() }
    }

    pub(crate) fn add(&mut self, s: &Session, id: PhotoId) {
        self.h.u64(id.0);
        let Some(p) = s.catalog.photo(id) else { return };
        let hash = self.settings.hash(&p.develop);
        let key = s.original_view_key(p, true, hash, s.aidefringe_identity(p));
        self.h.u64(key.0 as u64).u64((key.0 >> 64) as u64);
    }

    pub(crate) fn finish(&self) -> u64 {
        self.h.finish().0 as u64
    }
}

/// How many photos of a view remembered as prepared are looked at before it is trusted again.
// (tests: a small library is sampled, not gone over whole)
const SPOT_CHECKS: usize = if cfg!(test) { 4 } else { 48 };

#[cfg(test)]
thread_local! {
    /// Tests: the photos [`still_prepared`] looked at, in order (the tick runs on the calling thread).
    pub(crate) static SPOT_CHECKED: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether the previews of `ids` (a view remembered as prepared) are still there: a spread of at
/// most [`SPOT_CHECKS`] of them, and the photo on screen when it is one of them, is looked at, so a
/// cache that was pruned or cleared since starts the build again.
fn still_prepared(s: &mut Session, ids: &[u64], at: Option<PhotoId>) -> bool {
    let edge = Some(crate::cmd::previews::standard_edge(s));
    let step = ids.len().div_ceil(SPOT_CHECKS).max(1);
    let spread: Vec<u64> = ids.iter().copied().step_by(step).collect();
    let on_screen = at.map(|a| a.0).filter(|a| ids.contains(a) && !spread.contains(a));
    let sample = spread.into_iter().chain(on_screen);
    sample.into_iter().all(|id| {
        #[cfg(test)]
        SPOT_CHECKED.with(|c| c.borrow_mut().push(id));
        let jobs = crate::cmd::previews::jobs_for(s, PhotoId(id), edge);
        // (a photo that has nothing to build says nothing)
        jobs.is_empty() || crate::cmd::previews::already_built(&jobs)
    })
}

/// Whether `id` is a pick, or has stars or a colour label (the [`Scope::Marked`] photos).
pub fn marked(s: &Session, id: PhotoId) -> bool {
    s.catalog.photo(id).is_some_and(|p| p.flag == lightcraft_catalog::Flag::Pick || p.rating > 0 || p.label.is_some())
}

impl Session {
    fn prep_signature(&mut self, generation: u64, ids: &[PhotoId], scope: Scope) -> u64 {
        let revision = if scope == Scope::Marked { self.catalog.revision } else { 0 };
        let key = (generation, self.catalog.len(), scope, revision);
        if let Some((cached, value)) = self.prep.signature_cache
            && cached == key
        {
            return value;
        }
        let value = signature(ids, self, scope);
        self.prep.signature_cache = Some((key, value));
        #[cfg(test)]
        {
            self.prep.signatures += 1;
        }
        value
    }

    /// How long until a view whose build couldn't start tries again ([`RETRY_AFTER`]), while one
    /// waits: the app asks for a frame then, so the retry doesn't wait for the next input
    /// (CodeRabbit on #3077/#3080). `None` once the time has come.
    pub fn prep_retry_in(&self) -> Option<std::time::Duration> {
        // (a deadline that has passed asks for nothing: the pass at it tried again, or the view
        // can't be tried now and a frame at once on every pass would keep an idle window drawing:
        // CodeRabbit on #3077 / #3080)
        let wait = self.prep.retry_at.map(|(_, at)| at.saturating_duration_since(web_time::Instant::now()))?;
        (!wait.is_zero()).then_some(wait)
    }

    /// Whether the last [`Self::prep_tick`] would have looked at the view but waited for the
    /// library's denoise index (made by the next `denoise.pump`): the app asks for a pass after
    /// that pump, so an idle window doesn't leave the view waiting for the next input. `false`
    /// once the view was looked at, and without a library.
    pub fn prep_waits_for_denoise_index(&self) -> bool {
        self.prep.index_wait && self.library.is_some()
    }

    /// The background preparation settings in use (this library's own, else the app-wide ones).
    pub fn prep_settings(&self) -> PrepSettings {
        self.prep.settings()
    }

    /// Check only after an eviction or when returning to Automatic, including
    /// recovery if the session ended before that check could finish. Ordinary
    /// frames and library opens still use the saved total.
    pub(crate) fn refresh_preview_sizes(&mut self) -> bool {
        let mut views = self.prep.view_edges.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut changed = false;
        let pending = self.prep.verify_on_automatic;
        // With a manual limit, leave the prune flag on the cache. Only Automatic
        // needs the headers, and only after the last writer has finished or retired.
        if self.cache_mb == 0
            && self.prep.reservations.is_empty()
            && let Some(disk) = self.media.rendered.disk()
            && (disk.take_pruned() || pending)
            && !views.0.is_empty()
        {
            self.prep.verify_on_automatic = false;
            changed = pending; // clear the saved request even when all views survived
            // Iterate real photos, never expand ranges supplied by a preferences file.
            let mut kept = ViewEdges::default();
            let mut settings = ViewSettings::default();
            for photo in self.catalog.photos().filter(|p| views.edge(p.id.0) != 0) {
                let (key, original) = self.view_keys_with_hash(photo, true, settings.hash(&photo.develop));
                for (w, h) in original.into_iter().chain([key]).filter_map(|k| disk.dims(k)) {
                    kept.keep(photo.id.0, w.max(h));
                }
            }
            if views.0 != kept.0 {
                *views = kept;
                // The old whole-view markers can no longer promise a complete set.
                self.prep.prepared.clear();
                self.prep.pending = None;
                self.prep.largest_loupe = self.loupe_edge;
                changed = true;
            }
        }
        let extra = views.extra();
        changed |= self.prep.retained_extra != extra;
        self.prep.retained_extra = extra;
        changed
    }

    /// Discard the hints too, even if some files could only be trimmed later.
    /// A worker finishing after the clear mustn't restore a view or its reservation.
    pub(crate) fn forget_preview_sizes(&mut self) {
        self.prep.pending = None;
        self.prep.reservations.clear();
        self.prep.largest_loupe = self.loupe_edge;
        // A late worker still holds the old map and can't repopulate this one.
        let previous = std::mem::take(&mut self.prep.view_edges);
        self.prep.retained_extra = 0;
        self.prep.verify_on_automatic = false;
        let changed = !previous.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0.is_empty() || !self.prep.prepared.is_empty();
        self.prep.prepared.clear();
        self.fit_disk_cache();
        if changed {
            self.save_preview_sizes();
        }
    }

    /// Advance the background preparation (cheap; call every frame). `mode`: what the user is doing;
    /// `at`: the photo in the loupe (`None` in the grid), `backward`: stepping back.
    pub fn prep_tick(&mut self, mode: Mode, at: Option<PhotoId>, backward: bool) {
        self.follow_library();
        self.finish_preview_budget();
        // the ✕ of the row the plan holds: its photos are not planned any further, nor that view again
        if self.prep.plan.as_ref().is_some_and(|p| p.plan.cancelled()) {
            self.decline_plan();
        }
        self.prep.index_wait = false;
        let settings = self.prep.settings();
        let want = settings.mode(mode);
        // the whole view's build follows its own row (Culling, or Library also while editing): its
        // switch and its "which photos"; the Editing row's scope is for the photos kept ready ahead
        let wanted = want.previews && want.scope != Scope::OnScreen;
        // the running build: re-aimed at the user, stopped when switched off
        if let Some(b) = self.prep.build.clone() {
            if b.running() {
                if !wanted {
                    b.cancel.store(true, Ordering::Relaxed);
                } else if self.prep.started_for.is_some_and(|sig| sig != self.view_signature(want.scope).0) {
                    // another view (a folder, a filter, another library): this build's photos are
                    // not the ones shown; stopped, and the view now shown is prepared in its place
                    // (not counted as stopped by the user)
                    b.cancel.store(true, Ordering::Relaxed);
                    self.prep.started_for = None;
                } else if let Some(id) = at {
                    b.focus_on(id, backward);
                }
                return;
            }
            self.prep.build = None;
            // (taken whatever the end was, so it never reaches a later build)
            let pending = self.prep.pending.take();
            let mine = self.preview_build.as_ref().is_some_and(|p| Arc::ptr_eq(p, &b));
            // run to the end with nothing failed, in the library it was started in: this view's
            // previews are all made, and it isn't gone over again when the library is next opened
            if mine
                && wanted
                // (`finished` first, with Acquire: it is stored after the lanes are joined, so their
                // `failed` counts are seen)
                && b.finished.load(Ordering::Acquire)
                && !b.cancel.load(Ordering::Relaxed)
                && b.failed.load(Ordering::Relaxed) == 0
                && b.error().is_none()
                && let Some((generation, marker)) = pending.map(|(generation, mut marker)| {
                    // A reused loupe preview may fit the current canvas but not the next step.
                    marker.edge = b.sizes.prepared_edge(marker.edge);
                    (generation, marker)
                })
                && generation == self.library_generation()
                && self.prep.prepared.first() != Some(&marker)
            {
                let previous = self.prep.prepared.clone();
                self.prep.remember(marker);
                // (not saved: not remembered either, and nothing is left unsaved for it, since the
                // library only goes over its photos again)
                if self.library.as_ref().is_some_and(|l| l.on_disk)
                    && let Err(e) = self.save_prefs_or_undo(|s| s.prep.prepared = previous)
                {
                    log::warn!("background preparation: {e}");
                }
            }
            if b.cancel.load(Ordering::Relaxed) {
                if mine && wanted {
                    // stopped from its row: not again for this view
                    self.prep.declined_for = self.prep.started_for;
                } else {
                    // replaced by a build that was asked for, or switched off: may start again later
                    self.prep.started_for = None;
                }
            } else if mine
                && wanted
                && b.error().is_some()
                && let Some(sig) = self.prep.started_for.take()
            {
                // the build started but its render workers could not (the error is shown): this view
                // tries again after a while, as one whose build could not start
                self.prep.retry_at = web_time::Instant::now().checked_add(RETRY_AFTER).map(|at| (sig, at));
            }
        }
        if !wanted {
            self.drop_plan();
            return;
        }
        // a view whose build failed to start (its plan may have ended in the grid) is tried again where it is, once its
        // wait is over (CodeRabbit on #3936); which view that is gets checked below
        let retry_due = self.prep.retry_at.is_some_and(|(_, at)| web_time::Instant::now() >= at);
        if at.is_none() && self.prep.plan.is_none() && !retry_due {
            // (the grid: no photo to build from, and no frame wanted for it)
            self.prep.advancing = false;
            return;
        }
        let (sig, ids) = self.view_signature(want.scope);
        if self.prep.plan.as_ref().is_some_and(|p| p.sig != sig || self.plan_outdated(p)) {
            // the view changed while its photos were being planned (or the library, its preview cache or what a
            // photo is rendered from did): the plan is of another view, or its jobs are out of date
            self.drop_plan();
        }
        // (a plan that is still current is current as of this catalog: the next tick looks only at what changes from
        // here, so many unrelated changes over a long plan never outrun what the catalog remembers photo by photo)
        let revision = self.catalog.revision;
        if let Some(p) = self.prep.plan.as_mut() {
            p.revision = revision;
        }
        if let Some(at) = at {
            if self.prep.steps_in != Some(sig) {
                self.prep.steps_in = Some(sig);
                self.prep.steps = 0;
                self.prep.last_at = None;
            }
            if self.prep.last_at != Some(at) {
                self.prep.last_at = Some(at);
                self.prep.steps = self.prep.steps.saturating_add(1);
            }
        }
        // a build that runs, or one waiting in line for the previews lane: the plan's row would hold that lane (the
        // one waiting would wait for the whole plan, then the plan's build be refused for it), so the plan gives way
        let busy = self.preview_build.as_ref().is_some_and(|b| b.running()) || self.activity.lane_waiting(crate::activity::Lane::Previews);
        if self.prep.plan.is_some() {
            if busy {
                // a build that was asked for began, or waits to: this one starts over once it is done
                self.drop_plan();
            } else {
                // (in the grid too: a plan goes on to its build as a build that runs goes on, its row advancing; a
                // plan held there would show a preparation that never moves, @vangel76 on #3936)
                self.advance_plan(at, backward);
            }
            return;
        }
        // the grid starts only the retry of the view whose start failed (no photo there to count steps by)
        if at.is_none() && self.prep.retry_at.is_none_or(|(view, _)| view != sig) {
            self.prep.advancing = false;
            return;
        }
        if busy
            || (at.is_some() && self.prep.steps < STEPS_BEFORE_BUILD)
            || self.prep.started_for == Some(sig)
            || self.prep.declined_for == Some(sig)
            || self.prep.retry_at.is_some_and(|(view, at)| view == sig && web_time::Instant::now() < at)
            || self.library.as_ref().is_none_or(|l| !l.on_disk)
        {
            return;
        }
        // the library's denoised pictures not indexed yet (it was just opened): every key would be
        // worked out without them, so a prepared view would look changed and be built again for
        // nothing; looked at again once the denoise pump has indexed them (a flag: nothing is gone
        // over meanwhile). The app asks for a pass then, as nothing else may draw a frame.
        if self.denoise_index_pending() {
            self.prep.index_wait = true;
            return;
        }
        self.prep.started_for = Some(sig);
        if ids.is_empty() {
            return;
        }
        let standard = crate::cmd::previews::standard_edge(self);
        // (the installed defringe model read first, as a render would: a session that hasn't
        // looked yet doesn't take the photos' corrections for changed)
        self.aidefringe_refresh(false);
        // a view a build finished on in an earlier session, whose previews are still there: nothing to go over (issue
        // #5138). Its marker goes over every photo of the view in one frame, so it is worked out only when a view
        // prepared at this size or larger is remembered, and once per view and size: a plan begun again (an edit while
        // the photos are planned, as a slider dragged makes on every frame) doesn't go over the view again. (A view
        // found not prepared is then planned as such: an edit undone back to a prepared look plans a build that skips
        // the previews already there.) The marker the build records is worked out as the plan goes, a photo at a time
        // ([`ViewMarker`]).
        if self.prep.checked_for != Some((sig, standard)) && self.prep.prepared.iter().any(|p| p.edge >= standard) {
            self.prep.checked_for = Some((sig, standard));
            #[cfg(test)]
            {
                self.prep.markers += 1;
            }
            let listed: Vec<u64> = match want.scope {
                Scope::Marked => ids.iter().copied().filter(|id| marked(self, *id)).map(|id| id.0).collect(),
                _ => ids.iter().map(|id| id.0).collect(),
            };
            if listed.is_empty() {
                return;
            }
            let marker = Prepared { view: prepared_marker(self, sig, &listed), edge: standard };
            // (a photo outside the scope isn't looked at: the build wouldn't make its preview)
            let focus = at.filter(|at| want.scope != Scope::Marked || marked(self, *at));
            if self.prep.is_prepared(marker) && still_prepared(self, &listed, focus) {
                return;
            }
        }
        let plan = crate::cmd::previews::BuildPlan::new(self, ids, want.scope == Scope::Marked, Some(standard), sig);
        let (cache, revision) = (self.media.rendered.clone(), self.catalog.revision);
        let generation = cache.generation();
        let standard = crate::cmd::previews::preview_step(standard);
        self.prep.plan = Some(Planning { sig, plan, cache, generation, revision, standard });
        self.advance_plan(at, backward);
    }

    /// Whether the build's photos are still being planned: the app asks for another frame to go on.
    pub fn prep_planning(&self) -> bool {
        self.prep.advancing
    }

    /// The view's identity ([`signature`]) with its photos. Worked out once per generation of the
    /// visible list, not on every call: a frame asks every time, a whole view hashed each time
    /// is what a big library can't afford.
    fn view_signature(&mut self, scope: Scope) -> (u64, Arc<[PhotoId]>) {
        let (generation, ids) = self.visible_shared();
        let sig = self.prep_signature(generation, &ids, scope);
        (sig, ids)
    }

    /// Whether the jobs `p` has planned are out of date: another library's preview cache is in use (the plan is of
    /// the library before, though its view looks the same), the cache was cleared (the jobs would save into the
    /// cache as it was and fail), or the settings, file or presence of a photo it has planned changed since the plan was last found
    /// current (its jobs would render, and be keyed, as it was). A rating, a keyword or a photo's analysis (which no
    /// job reads) changes none of them. (A catalog the library has just loaded doesn't know what changed since its
    /// revision, but nothing has when the revision is the same.) A resize only invalidates the plan
    /// when it changes the size the jobs will actually render.
    fn plan_outdated(&self, p: &Planning) -> bool {
        const RENDERED_FROM: lightcraft_catalog::Aspects =
            lightcraft_catalog::Aspects::DEVELOP.with(lightcraft_catalog::Aspects::FILE).with(lightcraft_catalog::Aspects::PRESENCE);
        p.standard != crate::cmd::previews::preview_step(crate::cmd::previews::standard_edge(self))
            || !Arc::ptr_eq(&p.cache, &self.media.rendered)
            || p.cache.generation() != p.generation
            || (self.catalog.revision != p.revision && self.rendered_photos_changed(p, RENDERED_FROM))
    }

    /// Whether what a photo's jobs render from changed (`reads`) since `p` was last found current, in a photo `p` has
    /// planned already. A photo it has not reached is planned as it is when its turn comes, and one outside the view
    /// is not planned at all, so an edit to either leaves the plan as it is. Not known what changed: yes.
    fn rendered_photos_changed(&self, p: &Planning, reads: lightcraft_catalog::Aspects) -> bool {
        match self.catalog.aspects_since(p.revision) {
            None => true,
            Some(changed) if !changed.any_of(reads) => false,
            Some(_) => self.catalog.photos_changed_since(p.revision, reads).is_none_or(|ids| p.plan.reached_any(&ids)),
        }
    }

    /// Another library than the one the preparation state is of is open: what it holds is of the library before and
    /// its view may look the same as this one's (the same photo ids and as many photos), so it must not stand for it.
    /// The build that runs is stopped (it renders for a preview cache that is gone), the plan is dropped, and the
    /// views that were started, stopped by the user or that failed to start are tried afresh, with the steps counted
    /// again.
    fn follow_library(&mut self) {
        if self.prep.library_gen == Some(self.library_generation()) {
            return;
        }
        self.prep.library_gen = Some(self.library_generation());
        if let Some(b) = self.prep.build.as_ref().filter(|b| b.running()) {
            b.cancel.store(true, Ordering::Relaxed);
        }
        self.drop_plan();
        let p = &mut self.prep;
        (p.started_for, p.declined_for, p.retry_at, p.checked_for) = (None, None, None, None);
        (p.steps_in, p.last_at, p.steps) = (None, None, 0);
    }

    /// Give up the plan under way; its view is prepared afresh when it is next due.
    fn drop_plan(&mut self) {
        if self.prep.plan.take().is_some() {
            self.prep.started_for = None;
        }
        self.prep.advancing = false;
    }

    /// `library.cancelPreviews` while the photos of a build are being planned (nothing runs yet to cancel): the plan
    /// is ended like its row's ✕ ends it ([`Self::decline_plan`]). A build that is running is the one cancelled instead.
    pub(crate) fn cancel_prep_plan(&mut self) {
        if self.preview_build.as_ref().is_some_and(|b| b.running()) {
            return;
        }
        self.decline_plan();
    }

    /// The plan under way is dropped, and its view not prepared again, as if its build had been stopped from its row.
    fn decline_plan(&mut self) {
        if let Some(p) = &self.prep.plan {
            self.prep.declined_for = Some(p.sig);
        }
        self.drop_plan();
    }

    /// Plan one more slice of the build's photos; once all are planned, start the build, from `at` (the photo in the
    /// loupe) when there is one.
    fn advance_plan(&mut self, at: Option<PhotoId>, backward: bool) {
        let Some(Planning { sig, mut plan, cache, generation, revision, standard }) = self.prep.plan.take() else { return };
        #[cfg(test)]
        let slice = self.prep.slice.unwrap_or(crate::cmd::previews::PLAN_SLICE);
        #[cfg(not(test))]
        let slice = crate::cmd::previews::PLAN_SLICE;
        let done = crate::guard::catch("preparing photos", || plan.advance(self, slice));
        self.prep.advancing = matches!(done, Ok(false));
        // (what the build records if it ends cleanly: worked out once every photo is planned)
        let mut marker = None;
        let started = match done {
            Ok(false) => {
                self.prep.plan = Some(Planning { sig, plan, cache, generation, revision, standard });
                return;
            }
            Ok(true) if plan.selected == 0 => return,
            Ok(true) => {
                marker = Some(Prepared { view: plan.view_marker(), edge: standard });
                let launch = crate::cmd::previews::Launch {
                    edge: Some(standard),
                    minimum: Some(crate::cmd::previews::standard_edge(self)),
                    background: true,
                    force: false,
                    row: true,
                    wait: cfg!(target_arch = "wasm32"),
                    from: at.map(|at| (at, backward)),
                    #[cfg(test)]
                    gate: crate::cmd::previews::test_gate::take(),
                };
                // (tests: a start made to fail, as a build thread that can't be spawned fails)
                #[cfg(test)]
                let fail = self.prep.fail_starts.checked_sub(1).map(|left| self.prep.fail_starts = left).is_some();
                #[cfg(not(test))]
                let fail = false;
                if fail {
                    Err(crate::EngineError::Disabled("library.buildPreviews".into(), "test: the build couldn't start".into()))
                } else {
                    self.execute_fn("library.buildPreviews", |s| crate::cmd::previews::start_planned(s, plan, launch))
                }
            }
            Err(e) => Err(crate::EngineError::Other(e)),
        };
        match started {
            Ok(_) => {
                self.prep.build = self.preview_build.clone();
                self.prep.pending = marker.map(|m| (self.library_generation(), m));
                self.prep.retry_at = None;
            }
            Err(e) => {
                // not started: this view tries again after a while (not on every tick)
                self.prep.started_for = None;
                self.prep.retry_at = web_time::Instant::now().checked_add(RETRY_AFTER).map(|at| (sig, at));
                log::info!("background preparation: {e}");
            }
        }
    }

    /// Change the background preparation settings: the app-wide ones, or (`library`) this library's
    /// own. Saved at once.
    pub fn set_prep_settings(&mut self, settings: PrepSettings, library: bool) -> crate::Result<()> {
        let settings = settings.sanitized();
        if library {
            let previous = self.prep.library;
            self.prep.library = Some(settings);
            self.save_library_prep(previous)
        } else {
            let previous = self.prep.app;
            self.prep.app = settings;
            self.save_prefs_or_undo(|s| s.prep.app = previous)
        }
    }

    /// Back to the app-wide settings for this library.
    pub fn clear_library_prep(&mut self) -> crate::Result<()> {
        let previous = self.prep.library;
        self.prep.library = None;
        self.save_library_prep(previous)
    }

    /// Save this library's preparation settings; when that fails, `previous` is put back, so the
    /// session doesn't go on with settings the command reported as not changed (CodeRabbit on #3544).
    fn save_library_prep(&mut self, previous: Option<PrepSettings>) -> crate::Result<()> {
        self.save_prefs_or_undo(|s| s.prep.library = previous)
    }

    pub(crate) fn prep_json(&self) -> Value {
        json!({
            "app": self.prep.app,
            "library": self.prep.library,
            "settings": self.prep.settings(),
            "own": self.prep.library.is_some(),
            "building": self.prep.build.as_ref().filter(|b| b.running()).map(|b| b.json()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrading_the_middle_of_a_run_only_charges_that_photo() {
        let mut views = ViewEdges::default();
        let extra = crate::media::preview_extra_bytes;
        // A late worker fills a hole. Another build later overlaps that range.
        for id in [42, 44, 43, u64::MAX] {
            views.keep(id, 3072);
        }
        assert_eq!(views.extra(), 4 * extra(3072));
        views.keep(43, 4096);
        views.keep(43, 3072);
        assert_eq!(views.extra(), 3 * extra(3072) + extra(4096));
        for id in [44, 42, 43] {
            views.keep(id, 4096);
        }
        assert_eq!(views.extra(), extra(3072) + 3 * extra(4096));
    }

    #[test]
    fn a_patch_changes_only_what_it_names_and_is_kept_in_range() {
        let p = PrepSettings::default().patched(&json!({"culling": {"ahead": 99}, "develop": {"scope": "onScreen"}})).unwrap();
        assert_eq!(p.culling.ahead, MAX_AHEAD);
        assert_eq!(p.culling.eye_ahead, 8, "untouched");
        assert!(p.library.previews);
        assert_eq!(p.develop.scope, Scope::OnScreen);
        assert_eq!(p.ahead(Mode::Develop), 0);
        assert!(PrepSettings::default().patched(&json!({"culling": {"scope": "sometimes"}})).is_err());
        assert!(PrepSettings::default().patched(&json!({"library": {"previews": false, "unknown": true}})).is_err());
    }

    #[test]
    fn a_patch_with_an_unknown_field_is_rejected_at_every_level() {
        let original = PrepSettings::default().patched(&json!({"culling": {"ahead": 3}, "develop": {"ahead": 1}})).unwrap();
        let before = original;
        for patch in [
            json!({"unknown": true}),
            json!({"culling": {"ahead": 4}, "unknown": true}),
            json!({"culling": {"previews": false, "unknown": true}}),
            json!({"develop": {"ahead": 0, "unknown": true}}),
        ] {
            assert!(original.patched(&patch).is_err(), "{patch}");
            assert_eq!(original, before, "{patch} leaves the settings as they were");
        }
    }

    /// Tests side by side: one test's release doesn't free the build another test holds (CodeRabbit on #3077).
    #[test]
    fn one_tests_release_does_not_free_another_tests_hold() {
        let a = TestHold::new();
        let b = TestHold::new();
        drop(a);
        assert!(TEST_HOLD.load(Ordering::Relaxed) > 0 && foreground_busy(), "the other hold still holds");
        drop(b);
    }

    #[test]
    fn the_photo_on_screen_holds_background_work_back() {
        let cancel = AtomicBool::new(false);
        foreground();
        assert!(foreground_busy());
        let t = web_time::Instant::now();
        assert!(!wait_for_foreground(&cancel));
        assert!(t.elapsed().as_millis() >= 100, "waited for the foreground to go quiet");
        cancel.store(true, Ordering::Relaxed);
        foreground();
        assert!(wait_for_foreground(&cancel), "a cancel ends the wait");
    }
}
