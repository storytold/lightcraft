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
//! The whole-view build is the preview build ([`crate::cmd::previews`]) in its background form: two
//! lanes, waiting whenever the photo on screen is being made ([`foreground`]), nearest photos to the
//! user first and re-aimed as they move ([`crate::cmd::previews::PreviewBuild::focus_on`]), photos
//! with previews skipped, one row in the activity stack that can be cancelled. It starts once the
//! user is culling (a few photos stepped through in the loupe), never just because a library was
//! opened (note 36: opening an old library to look at two photos must not start rebuilding).
//!
//! A build that was started and did not run to its end (the view changed under it, another build
//! took its place, previews were switched off, the app quit) is owed to the library: it is taken
//! up again for the view then shown, from the grid as well and after a restart, once that view has
//! stayed the same for a moment ([`PrepState::unfinished`], [`SETTLE_AFTER`]; #3947). What is left
//! to build is never stored: each build asks, photo by photo, whether its previews are on disk.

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
/// How long the view must have stayed the same before an unfinished build is taken up again for
/// it ([`PrepState::unfinished`]): photos arriving in batches (an import) or a few sorts tried one
/// after the other start one build, not one each (a start makes every photo's render jobs on the
/// calling thread).
pub const SETTLE_AFTER: std::time::Duration = std::time::Duration::from_secs(3);

/// The background preparation's state in a session.
#[derive(Default)]
pub struct PrepState {
    /// App-wide settings.
    pub app: PrepSettings,
    /// This library's own (`None`: it uses the app-wide ones).
    pub library: Option<PrepSettings>,
    /// A build of this library's previews was started and has not run to its end: it is owed, and
    /// [`Session::prep_tick`] takes it up again for the view shown, without the user stepping
    /// through photos first ([`STEPS_BEFORE_BUILD`] guards only a library with nothing owed) and
    /// with no photo in the loupe. Kept in the library's `prefs.json` (`prepUnfinished`), so it
    /// holds across a restart.
    ///
    /// - Set, and saved, when a build starts.
    /// - Cleared, and saved, when a build this preparation started ran to its end (its queue ran
    ///   empty; a photo that failed counts as built), and when the user stopped it from its row:
    ///   they said no.
    /// - Left set by everything else that ends a build: the view changing, a build that was asked
    ///   for taking its place, previews switched off, the app quitting.
    ///
    /// It says "ask again", not what is left: the build that follows skips every photo whose
    /// previews are on disk. A view with nothing to build (no marked photo) leaves it as it is.
    pub unfinished: bool,
    /// Before when an unfinished build is not taken up again: [`SETTLE_AFTER`] after the view shown
    /// last changed (`None`: no change seen yet). The first build of a library with nothing owed
    /// doesn't wait for it (the steps in the loupe are its guard).
    pub not_before: Option<web_time::Instant>,
    /// Another wait than [`SETTLE_AFTER`] (tests: none, or one that never ends by itself).
    pub settle: Option<std::time::Duration>,
    /// The view (its signature) last seen while a build could start: a different one starts the wait.
    seen: Option<u64>,
    /// The background build this preparation started, and the library it was started in
    /// ([`Session::library_generation`]): a build left over from another library says nothing
    /// about this one's [`PrepState::unfinished`].
    build: Option<Arc<PreviewBuild>>,
    build_library: u64,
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
    /// The views whose previews a finished build left all there ([`Prepared`]), the latest first, at
    /// most [`MAX_PREPARED`]; kept in the library's `prefs.json`, so opening the library again
    /// doesn't go over its photos.
    pub prepared: Vec<Prepared>,
    /// What the running build records if it ends cleanly, with the library it was started in:
    /// (library generation, what it prepares).
    pending: Option<(u64, Prepared)>,
    /// The last tick would have looked at the view but for the library's denoise index, which
    /// isn't made yet ([`Session::prep_waits_for_denoise_index`]).
    index_wait: bool,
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
    /// Forget the view state a library that was open before left behind, when a library
    /// opens: the view guards (`started_for`, `declined_for`, and the view last seen), the
    /// settle and retry waits, the signature cache, the denoise-index wait flag, and the step
    /// count were earned in that library's views, and a view signature is only its photos' ids
    /// and their count, so another library's view can carry the same one — what the old library
    /// started, declined, or was still counting would block or hurry this one's preparation
    /// (CodeRabbit on #4093). What a library opens with is kept: the settings (`app`, and
    /// `library`, which the caller has just read from this library), what it is owed
    /// (`unfinished`, likewise), the prepared views (`prepared`, likewise), the settle wait a
    /// test asks for (`settle`), and the build being followed (`build`, in its library,
    /// `build_library`, with its `pending` marker): a build left over from the library before
    /// says nothing about this one, and is told apart by the library it was started in.
    pub(crate) fn opened_library(&mut self) {
        self.seen = None;
        self.started_for = None;
        self.declined_for = None;
        self.not_before = None;
        self.retry_at = None;
        self.steps_in = None;
        self.signature_cache = None;
        self.last_at = None;
        self.steps = 0;
        self.index_wait = false;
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

    /// The wait after a view change ([`SETTLE_AFTER`]; this crate's tests: none unless they set one).
    fn settle(&self) -> std::time::Duration {
        self.settle.unwrap_or(if cfg!(test) { std::time::Duration::ZERO } else { SETTLE_AFTER })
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

/// Photos the background build renders side by side: each render spreads over the cores already,
/// so two keep the machine busy while leaving room for the photo on screen.
pub fn background_lanes() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    if cores >= 8 { 2 } else { 1 }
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
    // (most photos share their settings: each shared value is hashed once)
    let mut settings: std::collections::HashMap<*const lightcraft_develop::DevelopSettings, u64> = std::collections::HashMap::new();
    let mut h = lightcraft_preview::Hasher128::new();
    h.u64(sig);
    for id in ids {
        h.u64(*id);
        let Some(p) = s.catalog.photo(PhotoId(*id)) else { continue };
        let hash = *settings.entry(Arc::as_ptr(&p.develop)).or_insert_with(|| p.develop.hash64() ^ crate::files::hot_pixel_key(&p.develop));
        let key = s.view_key_defringed(p, true, hash, s.aidefringe_identity(p));
        h.u64(key.0 as u64).u64((key.0 >> 64) as u64);
    }
    h.finish().0 as u64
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
        value
    }

    /// How long until the background preparation has something to do with nothing else happening,
    /// while it waits for a time: a view whose build couldn't start trying again ([`RETRY_AFTER`]),
    /// or an unfinished build taken up again once the view has been still ([`SETTLE_AFTER`]). The
    /// app asks for a frame then, so neither waits for the next input (CodeRabbit on #3077/#3080).
    /// `None` once the time has come.
    pub fn prep_retry_in(&self) -> Option<std::time::Duration> {
        // (a deadline that has passed asks for nothing: the pass at it tried again, or the view
        // can't be tried now and a frame at once on every pass would keep an idle window drawing:
        // CodeRabbit on #3077 / #3080)
        let now = web_time::Instant::now();
        let retry = self.prep.retry_at.map(|(_, at)| at);
        let settled = self.prep.not_before.filter(|_| self.prep.unfinished);
        retry.into_iter().chain(settled).map(|at| at.saturating_duration_since(now)).filter(|wait| !wait.is_zero()).min()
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

    /// Advance the background preparation (cheap; call every frame). `mode`: what the user is doing;
    /// `at`: the photo in the loupe (`None` in the grid), `backward`: stepping back.
    ///
    /// A build starts for the view shown when previews are wanted in `mode`, no preview build is
    /// running, this view's build wasn't started already or stopped by the user, and:
    /// - nothing is owed ([`PrepState::unfinished`] clear): the user has stepped through
    ///   [`STEPS_BEFORE_BUILD`] photos of this view in the loupe. From the grid (`at` = `None`)
    ///   nothing starts: opening a library is not a reason to build (note 36);
    /// - a build is owed: the view has been the same for [`SETTLE_AFTER`]. `at` may be `None`: the
    ///   build then goes from the active photo, else from the view's first.
    ///
    /// A running build is stopped when the view shown is no longer the one it was started for, when
    /// the library it was started in is no longer the one open, or when previews are switched off;
    /// none of these counts as the user stopping it.
    pub fn prep_tick(&mut self, mode: Mode, at: Option<PhotoId>, backward: bool) {
        self.prep.index_wait = false;
        let settings = self.prep.settings();
        let want = settings.mode(mode);
        // the whole view's build follows its own row (Culling, or Library also while editing): its
        // switch and its "which photos"; the Editing row's scope is for the photos kept ready ahead
        let wanted = want.previews && want.scope != Scope::OnScreen;
        if self.prep_follow_build(wanted, want.scope, at, backward) || !wanted {
            return;
        }
        // an owed build needs no steps and no photo in the loupe; with nothing owed the grid starts
        // nothing (and the view's photos are not even listed)
        let owed = self.prep.unfinished;
        if at.is_none() && !owed {
            return;
        }
        let (generation, ids) = self.visible_shared();
        let sig = self.prep_signature(generation, &ids, want.scope);
        let now = web_time::Instant::now();
        if self.prep.seen != Some(sig) {
            // another view than the one last seen: an owed build waits until it has been still
            self.prep.seen = Some(sig);
            self.prep.not_before = now.checked_add(self.prep.settle());
        }
        if let Some(at) = at {
            self.prep_count_step(sig, at);
        }
        let ready = if owed { self.prep.not_before.is_none_or(|at| now >= at) } else { self.prep.steps >= STEPS_BEFORE_BUILD };
        let busy = self.preview_build.as_ref().is_some_and(|b| b.running());
        if busy
            || !ready
            || self.prep.started_for == Some(sig)
            || self.prep.declined_for == Some(sig)
            || self.prep.retry_at.is_some_and(|(view, at)| view == sig && now < at)
            || self.library.as_ref().is_none_or(|l| !l.on_disk)
        {
            return;
        }
        // the library's denoised pictures not indexed yet (it was just opened): every key would be
        // worked out without them, so a prepared view would look changed and be built again for
        // nothing; looked at again once the denoise pump has indexed them (a flag: nothing is gone
        // over meanwhile). The app asks for a pass then, as nothing else may draw a frame.
        // (An owed build is resuming an unfinished build rather than checking whether a prepared
        // view can be skipped, so it doesn't wait here; if the index is still pending when it
        // starts, `prep_start` skips recording `pending` so no un-denoised marker is saved.)
        if !owed && self.denoise_index_pending() {
            self.prep.index_wait = true;
            return;
        }
        let ids: Vec<u64> = match want.scope {
            Scope::Marked => ids.iter().copied().filter(|id| marked(self, *id)).map(|id| id.0).collect(),
            _ => ids.iter().map(|id| id.0).collect(),
        };
        self.prep.started_for = Some(sig);
        // (nothing to build in this view: nothing starts, and what is owed stays owed)
        let Some(first) = ids.first().copied() else { return };
        // from the photo in the loupe; in the grid from the active photo, else the view's first
        let from = at.or_else(|| self.active()).map_or(first, |id| id.0);
        let edge = crate::cmd::previews::standard_edge(self);
        // a view a build finished on in an earlier session, whose previews are still there: nothing
        // to go over (issue #5138). Only computed once the denoise index is ready, so a build
        // resumed before the first pump never records a marker keyed without denoised pictures.
        let marker = (!self.denoise_index_pending()).then(|| {
            // (the installed defringe model read first, as a render would: a session that hasn't
            // looked yet doesn't take the photos' corrections for changed)
            self.aidefringe_refresh(false);
            Prepared { view: prepared_marker(self, sig, &ids), edge }
        });
        if !owed && let Some(marker) = marker {
            // (a photo outside the scope isn't looked at: the build wouldn't make its preview)
            let focus = at.filter(|&id| want.scope != Scope::Marked || marked(self, id));
            // (previews made at least as large as asked for now serve; smaller ones are made again)
            if self.prep.is_prepared(marker) && still_prepared(self, &ids, focus) {
                return;
            }
        }
        self.prep_start(sig, ids, from, backward, edge, marker);
    }

    /// The build this preparation started, followed: re-aimed at the user while it runs, stopped
    /// when it is no longer wanted, its view is no longer shown, or its library is no longer the
    /// one open, and, once it is over, what its end means for the view, for
    /// [`PrepState::prepared`] and for [`PrepState::unfinished`]. `true`: it is still running
    /// (nothing else starts).
    fn prep_follow_build(&mut self, wanted: bool, scope: Scope, at: Option<PhotoId>, backward: bool) -> bool {
        let Some(b) = self.prep.build.clone() else { return false };
        if b.running() {
            if self.prep.build_library != self.library_generation {
                // a build left over from the library before: its photos are another library's,
                // whatever view of this one is shown, and `opened_library` forgot `started_for`,
                // so the view-change stop below cannot tell it apart; stopped, and the library
                // now open is prepared in its place (not counted as stopped by the user)
                b.cancel.store(true, Ordering::Relaxed);
            } else if b.cancel.load(Ordering::Relaxed) {
                // already stopped (by the user, from its row): keep `started_for`, so that
                // the stop is still read as the user's once the build is over
            } else if !wanted {
                // switched off: stopped by the preparation itself, as for another view below, so
                // `started_for` goes too. Left set, the stop would read as the user's once the
                // build is over and previews are on again, and this view would not be prepared
                // again in this session (#3947)
                b.cancel.store(true, Ordering::Relaxed);
                self.prep.started_for = None;
            } else if self.prep.started_for.is_some_and(|sig| {
                let (generation, ids) = self.visible_shared();
                sig != self.prep_signature(generation, &ids, scope)
            }) {
                // another view (a folder, a filter, another library): this build's photos are
                // not the ones shown; stopped, and the view now shown is prepared in its place
                // (not counted as stopped by the user)
                b.cancel.store(true, Ordering::Relaxed);
                self.prep.started_for = None;
            } else if let Some(id) = at {
                b.focus_on(id, backward);
            }
            return true;
        }
        self.prep.build = None;
        // (taken whatever the end was, so it never reaches a later build)
        let pending = self.prep.pending.take();
        let mine = self.preview_build.as_ref().is_some_and(|p| Arc::ptr_eq(p, &b));
        // (a build left over from a library closed since says nothing about the one open now)
        let here = self.prep.build_library == self.library_generation;
        if b.cancel.load(Ordering::Relaxed) {
            if mine && (wanted || self.prep.started_for.is_some()) {
                // stopped from its row: not again for this view, and nothing is owed any more (a
                // stop the preparation made itself cleared `started_for`, and leaves the build
                // owed). `started_for` still set says the same when the build ended while
                // previews were off: the stop was the user's, kept while the build ran, and
                // switching previews back on does not take the build up again
                if here && self.prep.started_for.is_some() {
                    self.set_prep_unfinished(false);
                }
                self.prep.declined_for = self.prep.started_for;
            } else {
                // replaced by a build that was asked for, or switched off: may start again later
                self.prep.started_for = None;
            }
        } else if mine
            && wanted
            // (`finished` first, with Acquire: it is stored after the lanes are joined, so their
            // `failed` counts are seen)
            && b.finished.load(Ordering::Acquire)
            && b.failed.load(Ordering::Relaxed) == 0
            && b.error().is_none()
            && let Some((generation, marker)) = pending
            && generation == self.library_generation()
            && self.prep.prepared.first() != Some(&marker)
        {
            // run to the end with nothing failed, in the library it was started in: this view's
            // previews are all made, and it isn't gone over again when the library is next opened
            if here {
                self.prep.unfinished = false;
            }
            let previous = self.prep.prepared.clone();
            self.prep.remember(marker);
            // (not saved: not remembered either, and nothing is left unsaved for it, since the
            // library only goes over its photos again)
            if self.library.as_ref().is_some_and(|l| l.on_disk)
                && let Err(e) = self.save_prefs_or_undo(|s| s.prep.prepared = previous)
            {
                log::warn!("background preparation: {e}");
            }
        } else if here {
            // ran to its end: nothing is owed
            self.set_prep_unfinished(false);
        }
        false
    }

    /// One more photo seen in the loupe in the view `sig` (the count starts again in another view).
    fn prep_count_step(&mut self, sig: u64, at: PhotoId) {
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

    /// Note that a build is owed to this library, or no longer ([`PrepState::unfinished`]), and
    /// save it with the library's preferences when it changed. A save that fails is not an error
    /// here and leaves nothing unsaved: the session goes on by what it noted, and the file is at
    /// worst one build behind (a restart takes up a build that finds everything built, or takes
    /// none up).
    fn set_prep_unfinished(&mut self, unfinished: bool) {
        if self.prep.unfinished != unfinished {
            self.prep.unfinished = unfinished;
            let _ = self.save_prefs_or_undo(|_| {});
        }
    }

    /// Start the background build of `ids` (the view `sig`) from photo `from` at `edge`. Once
    /// started, the build is owed to the library until it has run to its end
    /// ([`PrepState::unfinished`]), and records `marker` as prepared if it ends cleanly.
    fn prep_start(&mut self, sig: u64, ids: Vec<u64>, from: u64, backward: bool, edge: usize, marker: Option<Prepared>) {
        let p = json!({"ids": ids, "background": true, "from": from, "backward": backward, "edge": edge});
        // (tests: a start made to fail, as a build thread that can't be spawned fails)
        #[cfg(test)]
        let fail = self.prep.fail_starts.checked_sub(1).map(|left| self.prep.fail_starts = left).is_some();
        #[cfg(not(test))]
        let fail = false;
        let started = if fail {
            Err(crate::EngineError::Disabled("library.buildPreviews".into(), "test: the build couldn't start".into()))
        } else {
            self.execute("library.buildPreviews", &p)
        };
        match started {
            Ok(_) => {
                self.prep.build = self.preview_build.clone();
                self.prep.build_library = self.library_generation;
                self.prep.pending = marker.map(|m| (self.library_generation, m));
                self.prep.retry_at = None;
                self.set_prep_unfinished(true);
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
