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
//! opened (note 36: opening an old library to look at two photos must not start rebuilding). While
//! the face scan has photos left nothing is planned, a build that runs is held, and the view is
//! prepared once the scan is done, from the grid too (issue #5466): both decode and develop every
//! photo, and side by side they slow the window too.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use lightcraft_catalog::PhotoId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Session;
use crate::activity::TaskHandle;
use crate::cmd::previews::PreviewBuild;
use crate::library::{LibraryWarning, LibraryWarningKind, RETRY_BACKOFF};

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

/// Working-memory estimates for one neighbour, from the catalog alone. Older records may
/// have neither a file size nor dimensions, so keep a nonzero allowance for either case.
#[derive(Clone, Copy, Debug)]
pub struct NeighbourCost {
    decode: u64,
    small: u64,
    /// What the look-ahead thumbnail costs: the embedded read when that preview is final, else `small`.
    /// The request can also develop the original when the preview can't be read: see
    /// [`NeighbourPlan::thumbnail_fallback`].
    thumbnail: u64,
    embedded: Option<u64>,
    quick: bool,
    /// Whether the stand-in can fall back to developing a small picture (see [`Self::cached_only`]).
    renders: bool,
}

impl NeighbourCost {
    pub fn of(photo: &lightcraft_catalog::Photo, embedded: bool, edge: Option<usize>) -> Self {
        // A procedural scene generates only the requested source level, even when the
        // catalogue lists a much larger sensor. Its working image is RGB f32.
        if matches!(photo.source, lightcraft_catalog::Source::Demo { .. }) {
            let long = u64::from(photo.width.max(photo.height).max(1));
            let short = u64::from(photo.width.min(photo.height).max(1));
            let bytes = |level: crate::media::SourceLevel| {
                let side = long.min(level.max_edge() as u64);
                side * (side * short).div_ceil(long) * 12
            };
            return Self {
                decode: bytes(crate::media::SourceLevel::Preview),
                small: bytes(crate::media::SourceLevel::Thumb),
                thumbnail: bytes(crate::media::SourceLevel::Thumb),
                embedded: None,
                quick: edge.is_some(),
                renders: true,
            };
        }
        let pixels = if photo.width == 0 || photo.height == 0 { 12_000_000 } else { u64::from(photo.width) * u64::from(photo.height) };
        // The general decoder keeps the samples and a full-resolution float RGB plane (12 bytes per
        // pixel) side by side: 8-bit JPEG samples are 3 bytes per pixel; other formats can hold
        // 16-bit samples with alpha (8 bytes) and an alpha plane (4). A colour-managed profile needs
        // more still, but the catalogue doesn't record which files have one.
        let bytes_per_pixel = if photo.develops_raw() {
            12
        } else if ["JPEG", "JPG"].iter().any(|format| photo.format.eq_ignore_ascii_case(format)) {
            15
        } else {
            24
        };
        // Use the larger of the pixel estimate and the filesystem loader's working weight.
        let image = pixels.saturating_mul(bytes_per_pixel).max(2 << 20);
        let decode = image.max(photo.file_size.saturating_mul(6));
        // Embedded JPEG readers can fall back to reading the whole container. Leave room for
        // that and copies of the fitted image. Other stand-ins can fall back to a sensor decode.
        let side = edge.unwrap_or(1).clamp(1, crate::media::SourceLevel::Preview.max_edge()) as u64;
        let embedded = embedded.then(|| photo.file_size.saturating_mul(2).saturating_add(side * side * 12).max(2 << 20));
        let small = image.max(photo.file_size.saturating_mul(3));
        // A thumbnail of a photo whose embedded preview is final reads that preview; it develops the
        // original only when the preview can't be read, which the plan pays for or defers (see
        // [`NeighbourPlan::thumbnail_fallback`]).
        let thumbnail = if embedded.is_some() { photo.file_size.saturating_mul(2).max(2 << 20) } else { small };
        Self { decode, small, thumbnail, embedded, quick: edge.is_some(), renders: true }
    }

    /// What a look-ahead thumbnail can hold while it runs: the render it falls back to when
    /// `fallback` allows it, else the read of the preview.
    pub fn thumbnail_held(self, fallback: bool) -> u64 {
        if fallback { self.small.max(self.thumbnail) } else { self.thumbnail }
    }

    /// For a stand-in job without a small-render fallback (the loupe without the crop applied): with
    /// no embedded preview it can only show an already cached render, which develops nothing, so
    /// it takes no allowance for one.
    #[must_use]
    pub fn cached_only(mut self) -> Self {
        self.renders = false;
        self
    }

    pub fn decode(self) -> u64 {
        self.decode
    }

    /// What a stand-in job holds while it runs, as [`NeighbourPlan`] charges it: `fallback` says the
    /// plan let it develop a small picture when the embedded preview is missing or too small.
    pub fn quick(self, fallback: bool) -> u64 {
        match self.embedded {
            Some(embedded) if fallback && self.renders => embedded.max(self.small),
            Some(embedded) => embedded,
            None if self.renders => self.small,
            None => 0,
        }
    }
}

/// Indices into the same nearest-first list for both kinds of work. An expensive neighbour
/// does not prevent a smaller one later in the list from fitting.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct NeighbourPlan {
    /// (candidate index, whether reading and developing the original also fits).
    pub quick: Vec<(usize, bool)>,
    pub decode: Vec<usize>,
    pub thumbnails: Vec<usize>,
    /// The thumbnails (indices from [`Self::thumbnails`]) whose request may also develop the
    /// original when the embedded preview can't be read: the room to do so was set aside. The
    /// others read the preview only, and leave the render to the grid.
    pub thumbnail_fallback: Vec<usize>,
}

/// How many of the look-ahead's decodes run at once: the loupe keeps the pool's other workers free
/// for the photo the user goes to.
pub const DECODES_AT_ONCE: usize = 2;
/// How many of its stand-ins and thumbnail reads are charged as running at once. They load through
/// the same decode gate as the decodes, which lets only a few run together.
const LIGHT_AT_ONCE: usize = 2;

/// The memory the jobs of one kind of work hold at the busiest moment: the `limit` costliest of
/// them running together. The rest wait for those to finish.
struct Concurrent {
    limit: usize,
    costs: Vec<u64>,
}

impl Concurrent {
    fn new(limit: usize) -> Self {
        Self { limit, costs: Vec::new() }
    }

    fn peak_of(&self, costs: &[u64]) -> u64 {
        let mut sorted = costs.to_vec();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        sorted.into_iter().take(self.limit).fold(0, u64::saturating_add)
    }

    fn peak(&self) -> u64 {
        self.peak_of(&self.costs)
    }

    /// The peak with one more job of `cost`.
    fn peak_with(&self, cost: u64) -> u64 {
        let mut costs = self.costs.clone();
        costs.push(cost);
        self.peak_of(&costs)
    }

    /// The peak with the job at `at` costing `cost` instead.
    fn peak_replacing(&self, at: usize, cost: u64) -> u64 {
        let mut costs = self.costs.clone();
        costs[at] = cost;
        self.peak_of(&costs)
    }
}

impl NeighbourPlan {
    /// Plan what fits in `room`, charging the work that can run at the same time, not the sum of
    /// everything queued: the decodes run [`DECODES_AT_ONCE`] at a time, and the cheaper
    /// stand-ins and thumbnails a couple at a time, one after the other as workers free up. Both
    /// kinds load through the one decode gate, so they overlap only as far as it admits them: the
    /// room has to hold the busier of the two, not both. Otherwise the nearest decode of a common
    /// photo would leave nothing for any other neighbour's stand-in or thumbnail, however much memory is
    /// free. (A job that doesn't fit by itself is never planned, so a tight room still plans less.)
    pub fn new(costs: &[NeighbourCost], room: u64) -> Self {
        let mut plan = Self::default();
        let mut decodes = Concurrent::new(DECODES_AT_ONCE);
        let mut light = Concurrent::new(LIGHT_AT_ONCE);
        // (the place of each stand-in's entry in `light`, parallel to `plan.quick`)
        let mut quick_at = Vec::new();
        let fits = |decodes: u64, light: u64| decodes.max(light) <= room;
        // Nearest first, each neighbour's stand-in and then its decode.
        for (i, cost) in costs.iter().enumerate() {
            let quick = cost.embedded.unwrap_or(if cost.renders { cost.small } else { 0 });
            let light_peak = if cost.quick { light.peak_with(quick) } else { light.peak() };
            if fits(decodes.peak_with(cost.decode), light_peak) {
                decodes.costs.push(cost.decode);
                plan.decode.push(i);
                if cost.quick {
                    quick_at.push(light.costs.len());
                    light.costs.push(quick);
                    plan.quick.push((i, cost.embedded.is_none()));
                }
            } else if cost.quick && fits(decodes.peak(), light_peak) {
                quick_at.push(light.costs.len());
                light.costs.push(quick);
                plan.quick.push((i, cost.embedded.is_none()));
            } else if cost.quick && fits(decodes.peak_with(cost.decode), light.peak()) {
                decodes.costs.push(cost.decode);
                plan.decode.push(i);
            }
        }
        for (n, (i, fallback)) in plan.quick.iter_mut().enumerate() {
            let cost = &costs[*i];
            if let Some(embedded) = cost.embedded.filter(|_| cost.renders) {
                let held = embedded.max(cost.small);
                if fits(decodes.peak(), light.peak_replacing(quick_at[n], held)) {
                    light.costs[quick_at[n]] = held;
                    *fallback = true;
                }
            }
            // The thumbnail is a separate request; it can fall back to developing pixels when the
            // embedded preview can't be read, so that is set aside too where it fits.
            if fits(decodes.peak(), light.peak_with(cost.thumbnail)) {
                let at = light.costs.len();
                light.costs.push(cost.thumbnail);
                plan.thumbnails.push(*i);
                if fits(decodes.peak(), light.peak_replacing(at, cost.thumbnail_held(true))) {
                    light.costs[at] = cost.thumbnail_held(true);
                    plan.thumbnail_fallback.push(*i);
                }
            }
        }
        plan
    }
}

impl Session {
    /// Snapshot a neighbour's render for the worker, without loading a smart preview here.
    pub fn neighbour_job(&mut self, id: PhotoId, w: usize, h: usize, crop: bool, develop: bool) -> Option<crate::media::RenderJob> {
        let mut job = self.queued_loupe_job(id, w, h, crop)?;
        if job.level == crate::media::SourceLevel::Full {
            return None;
        }
        if develop {
            job.view_cache = None;
            // A browsing render can be satisfied from the view cache without decoding anything.
            // Give editing prep its own key so it runs even if that render was already requested.
            job.key = lightcraft_preview::Hasher128::new().str("neighbour-decode").u64(job.key).finish().0 as u64;
        }
        Some(job)
    }
}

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
/// How long an unfinished build waits for the view to settle.
pub const SETTLE_AFTER: std::time::Duration = std::time::Duration::from_secs(3);
/// Give the frontend's denoise pump time to run before indexing for a resumed build ourselves.
const INDEX_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

pub(crate) const PREP_STOP_WARNING: &str =
    "Background preparation was stopped, but the stop could not be saved. Preparation may resume when you reopen the library.";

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
    /// A build started and still owes previews to this library. Kept in `prefs.json` until
    /// the build runs to completion or the user stops it.
    pub unfinished: bool,
    /// When to retry a failed best-effort write of the current resume flag.
    pub(crate) unfinished_save_at: Option<web_time::Instant>,
    /// Override the settle delay for tests and hosts with their own timing.
    pub settle: Option<std::time::Duration>,
    settled_view: Option<(u64, u64)>,
    pub(crate) not_before: Option<web_time::Instant>,
    pub(crate) index_retry_at: Option<web_time::Instant>,
    /// Deadline the current tick actually waited for.
    waited_until: Option<web_time::Instant>,
    /// Shared with the running build so a change of pace reaches it between photos.
    pub(crate) light: Arc<AtomicBool>,
    /// The background build this preparation started.
    build: Option<PrepBuild>,
    /// The view (its signature) whose build was started, with the [`Self::edge`] it builds at: a
    /// new size in the same view is built again (review on #4096). And the view the user stopped
    /// it in, which holds whatever the size.
    started_for: Option<(u64, usize)>,
    declined_for: Option<u64>,
    /// A build that couldn't start: the view (its signature) and when it may try again.
    pub retry_at: Option<(u64, web_time::Instant)>,
    /// The long edge (px) the frontend builds standard previews at (its Build Standard-Sized
    /// Previews size; 0: [`crate::cmd::previews::standard_edge`]). The background build uses it
    /// too, so a later build asked for skips what it made instead of rendering it again (#3947).
    pub edge: usize,
    /// Round [`PrepState::edge`] up to the next 512 px step (an automatic size), so a little more canvas
    /// finds the previews already built. Off: the edge is a size the user chose, built exactly.
    /// Without an `edge` the background build always rounds up.
    pub round_up: bool,
    /// The view interrupted by a face scan or a hidden viewport, eligible to resume from the grid.
    deferred: Option<Deferred>,
    /// Which view ([`Session::view_identity`]) the build `started_for` was started in.
    started_view: Option<u64>,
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

/// An interrupted view: its signature (which follows marks and edits) and which view it is
/// ([`Session::view_identity`]: the source, filter and sort, which marks and edits don't change). Only the same
/// view stays eligible to continue from the grid or without steps in the loupe; another is one the user hasn't
/// stepped through.
#[derive(Clone, Copy)]
struct Deferred {
    sig: u64,
    view: u64,
}

struct PrepBuild {
    worker: Arc<PreviewBuild>,
    /// The plan's row, adopted by the worker. The handle can read cancellation after the row goes away.
    task: TaskHandle,
    /// The view's signature while a build stopped by prep drains.
    stopped_for: Option<u64>,
}

/// A background build whose photos are being planned ([`crate::cmd::previews::BuildPlan`]): the
/// view it is for (its signature), the plan, and what the jobs planned so far were made against: the
/// library's preview cache (as it was: its `generation`) and the catalog at `revision` (as of the last tick that found
/// the plan current).
/// A plan that no longer matches them ([`Session::plan_outdated`]) is planned again.
struct Planning {
    sig: u64,
    /// Which view the plan was made in ([`Session::view_identity`]).
    view: u64,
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

impl Drop for PrepState {
    fn drop(&mut self) {
        // A worker with a hold requested would wait for a tick that can no longer release it.
        if let Some(b) = self.build.as_ref().map(|b| &b.worker)
            && b.running()
            && b.scan_hold_requested()
        {
            b.cancel.store(true, Ordering::Relaxed);
        }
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

    fn reset_settle(&mut self) {
        self.settled_view = None;
        self.not_before = None;
        self.index_retry_at = None;
        self.waited_until = None;
    }

    fn resume_ready(&mut self, sig: u64, view: u64, now: web_time::Instant) -> bool {
        if self.settled_view != Some((sig, view)) {
            self.settled_view = Some((sig, view));
            let delay = self.settle.unwrap_or(if cfg!(test) { std::time::Duration::ZERO } else { SETTLE_AFTER });
            self.not_before = now.checked_add(delay);
        }
        self.waited_until = self.not_before.filter(|&at| now < at);
        self.waited_until.is_none()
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
    if TEST_HOLD.load(Ordering::Acquire) > 0 {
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
        TEST_HOLD.fetch_sub(1, Ordering::Release);
    }
}

/// Wait until foreground rendering is quiet. Returns true if the build should stop.
pub fn wait_for_foreground(cancel: &AtomicBool) -> bool {
    wait_for_foreground_until(|| cancel.load(Ordering::Relaxed))
}

pub(crate) fn wait_for_foreground_until(stopping: impl Fn() -> bool) -> bool {
    // The web build runs in place and must never block the foreground.
    while !cfg!(target_arch = "wasm32") && foreground_busy() {
        if stopping() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    stopping()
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

/// A build at `built` px covers a request for `wanted` px (the tolerance `already_built` uses).
fn covers(built: usize, wanted: usize) -> bool {
    built == wanted || (built > 0 && wanted > 0 && built as f64 >= wanted as f64 * 0.99)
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
    let edge = Some(s.prep_standard_edge());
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

    /// When the frontend should next tick without input, for a retry (build or save), settle delay, or index wait.
    pub fn prep_retry_in(&self) -> Option<std::time::Duration> {
        self.prep_retry_in_at(web_time::Instant::now())
    }

    pub(crate) fn prep_retry_in_at(&self, now: web_time::Instant) -> Option<std::time::Duration> {
        // An expired build retry asks for no frame. A settle or index wait observed in this tick,
        // or a pending save, still needs its next tick even after the deadline elapses.
        let retry = self.prep.retry_at.and_then(|(_, at)| at.checked_duration_since(now)).filter(|wait| !wait.is_zero());
        [
            retry,
            self.prep.waited_until.map(|at| at.saturating_duration_since(now)),
            self.automatic_prep_save_at().map(|at| at.saturating_duration_since(now)),
        ]
        .into_iter()
        .flatten()
        .min()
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
            // (a chosen folder not proven the library's yet, its first look still to come: read
            // nothing, decide nothing, until it is)
            && disk.readable()
            && (disk.take_pruned() || pending)
            && !views.0.is_empty()
        {
            self.prep.verify_on_automatic = false;
            changed = pending; // clear the saved request even when all views survived
            // Iterate real photos, never expand ranges supplied by a preferences file.
            let mut kept = ViewEdges::default();
            let mut settings = ViewSettings::default();
            for photo in self.catalog.photos().filter(|p| views.edge(p.id.0) != 0) {
                let (key, original) = self.view_keys_with_hash(photo, true, settings.hash(&photo.develop), None);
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
        self.tick_prep(mode, at, backward, false);
    }

    /// Stop speculative preparation while a desktop viewport is hidden. The current view can
    /// resume when preparation ticks again, including from the grid.
    pub fn defer_prep(&mut self, mode: Mode) {
        self.tick_prep(mode, None, false, true);
    }

    fn tick_prep(&mut self, mode: Mode, at: Option<PhotoId>, backward: bool, hidden: bool) {
        let _ = self.record_prep_cancellation();
        self.follow_library();
        self.finish_preview_budget();
        self.prep.index_wait = false;
        self.prep.waited_until = None;
        let settings = self.prep.settings();
        let want = settings.mode(mode);
        // the whole view's build follows its own row (Culling, or Library also while editing): its
        // switch and its "which photos"; the Editing row's scope is for the photos kept ready ahead
        let wanted = want.previews && want.scope != Scope::OnScreen;
        if !wanted {
            self.prep.deferred = None;
            self.prep.reset_settle();
        }
        if self.poll_prep_build(wanted, want.scope, at, backward, hidden) {
            return;
        }
        if !wanted {
            self.drop_plan();
            return;
        }
        if hidden {
            if let Some(p) = &self.prep.plan {
                self.prep.deferred = Some(Deferred { sig: p.sig, view: p.view });
            }
            self.drop_plan();
            return;
        }
        // a view whose build failed to start (its plan may have ended in the grid) is tried again where it is, once its
        // wait is over (CodeRabbit on #3936); which view that is gets checked below
        let now = web_time::Instant::now();
        let retry_due = self.prep.retry_at.is_some_and(|(_, at)| now >= at);
        let owed = self.prep.unfinished;
        if at.is_none() && self.prep.plan.is_none() && self.prep.deferred.is_none() && !owed && !retry_due {
            self.prep.advancing = false;
            return;
        }
        let scanning = self.face_scan_running();
        if scanning && let Some(p) = &self.prep.plan {
            // Remember the interruption even if the view or the jobs changed in the same frame.
            self.prep.deferred = Some(Deferred { sig: p.sig, view: p.view });
            self.drop_plan();
        }
        if scanning && (at.is_none() || self.prep.deferred.is_some()) {
            return;
        }
        let (sig, ids) = self.view_signature(want.scope);
        let view = self.view_identity();
        self.revalidate_plan(sig, view);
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
        // In the grid, start only unfinished work, deferred work, or a retry for this view.
        let deferred = self.prep.deferred.is_some();
        if at.is_none() && !deferred && !owed && self.prep.retry_at.is_none_or(|(view, _)| view != sig) {
            self.prep.advancing = false;
            return;
        }
        if busy
            || (at.is_some() && !deferred && !owed && self.prep.steps < STEPS_BEFORE_BUILD)
            || self.prep.retry_at.is_some_and(|(view, at)| view == sig && now < at)
            || self.library.as_ref().is_none_or(|l| !l.on_disk)
        {
            return;
        }
        if self.prep.started_for.is_some_and(|(s, e)| s == sig && covers(e, self.prep.edge)) || self.prep.declined_for == Some(sig) {
            self.prep.deferred = None;
            return;
        }
        if scanning {
            self.prep.deferred = Some(Deferred { sig, view });
            return;
        }
        if (owed && !self.prep.resume_ready(sig, view, now)) || !self.prep_index_ready(now) {
            return;
        }
        self.prep.deferred = None;
        self.prep.started_for = Some((sig, self.prep.edge));
        self.prep.started_view = Some(view);
        if ids.is_empty() {
            self.finish_empty_prep();
            return;
        }
        let standard = self.prep_standard_edge();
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
        if !owed && self.prep.checked_for != Some((sig, standard)) && self.prep.prepared.iter().any(|p| p.edge >= standard) {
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
        let plan = crate::cmd::previews::BuildPlan::new(self, ids, want.scope == Scope::Marked, Some(standard), self.prep_rounds_up(), sig);
        let (cache, revision) = (self.media.rendered.clone(), self.catalog.revision);
        let generation = cache.generation();
        let standard = self.prep_build_edge();
        self.prep.plan = Some(Planning { sig, view, plan, cache, generation, revision, standard });
        self.prep.deferred = deferred.then_some(Deferred { sig, view });
        self.advance_plan(at, backward);
    }

    /// Wait for the denoise pump before making cache keys. An unfinished build also has a
    /// deadline so hosts that only tick preparation still resume with the correct keys.
    fn prep_index_ready(&mut self, now: web_time::Instant) -> bool {
        if self.denoise_index_pending() {
            self.prep.index_wait = true;
            if !self.prep.unfinished {
                return false;
            }
            let deadline = self.prep.index_retry_at.get_or_insert(now + INDEX_WAIT);
            if now < *deadline {
                self.prep.waited_until = Some(*deadline);
                return false;
            }
            self.denoise_refresh_active(false);
            if self.denoise_index_pending() {
                self.denoise_reindex();
            }
        }
        self.prep.index_wait = false;
        self.prep.index_retry_at = None;
        true
    }

    /// The long edge the background build makes standard previews at: the frontend's
    /// ([`PrepState::edge`]) when it set one, else the engine's [`crate::cmd::previews::standard_edge`].
    fn prep_standard_edge(&self) -> usize {
        if self.prep.edge > 0 { self.prep.edge } else { crate::cmd::previews::standard_edge(self) }
    }

    /// Whether the background build rounds [`Self::prep_standard_edge`] up to the next 512 px step.
    fn prep_rounds_up(&self) -> bool {
        self.prep.edge == 0 || self.prep.round_up
    }

    /// The long edge the background build renders at: the size standard previews need, rounded up when
    /// that is an automatic size ([`crate::cmd::previews::preview_step`]).
    fn prep_build_edge(&self) -> usize {
        let edge = self.prep_standard_edge();
        if self.prep_rounds_up() { crate::cmd::previews::preview_step(edge) } else { edge }
    }

    /// Process the automatic build, returning whether its worker is still running.
    fn poll_prep_build(&mut self, wanted: bool, scope: Scope, at: Option<PhotoId>, backward: bool, hidden: bool) -> bool {
        let Some(prep_build) = &self.prep.build else { return false };
        let build = prep_build.worker.clone();
        // Acquire pairs with the worker's publication of the final progress counts.
        let finished = build.finished.load(Ordering::Acquire);
        if finished {
            // Close the gate before the last read, including for cancellation through Activity directly.
            prep_build.task.set_cancellable(false);
            let _ = self.record_prep_cancellation();
            self.finish_prep_build(&build, wanted);
            return false;
        }
        if !wanted {
            self.interrupt_preview_build(&build, false);
        } else if hidden {
            // Already admitted photos can finish. The task's row wakes the app when it goes away.
            if !build.cancel.load(Ordering::Relaxed) && !build.deferred_for_visibility.swap(true, Ordering::Relaxed) {
                self.prep.deferred = self.prep.started_for.zip(self.prep.started_view).map(|((sig, _), view)| Deferred { sig, view });
            }
        } else {
            self.update_prep_build(&build, scope, at, backward);
        }
        true
    }

    /// Record a completed view or preserve eligibility for interrupted work.
    fn finish_prep_build(&mut self, b: &Arc<PreviewBuild>, wanted: bool) {
        self.prep.build = None;
        // (taken whatever the end was, so it never reaches a later build)
        let pending = self.prep.pending.take();
        let mine = self.preview_build.as_ref().is_some_and(|p| Arc::ptr_eq(p, b));
        let error = b.error().is_some();
        let cancelled = b.cancel.load(Ordering::Relaxed);
        // A manual build may already occupy the preview slot. The pending marker still
        // belongs to this automatic worker, guarded by its library generation.
        if !error
            && b.done.load(Ordering::Relaxed) == b.total
            && let Some((generation, marker)) = pending.map(|(generation, mut marker)| {
                // A reused loupe preview may fit the current canvas but not the next step.
                marker.edge = b.sizes.prepared_edge(marker.edge);
                (generation, marker)
            })
            && generation == self.library_generation()
        {
            // A failed photo still counts as processed, but a prepared marker promises cached previews.
            let previous = (wanted && b.failed.load(Ordering::Relaxed) == 0 && self.prep.prepared.first() != Some(&marker)).then(|| {
                let previous = self.prep.prepared.clone();
                self.prep.remember(marker);
                previous
            });
            // Remember what the pass actually covered. A smaller cached hit can limit this
            // to the original request even when new renders used the whole step, or to the
            // hit's own size, so that `covers` allows its tolerance only once.
            let rounds_up = self.prep_rounds_up();
            if wanted
                && b.failed.load(Ordering::Relaxed) == 0
                && let Some((_, edge)) = &mut self.prep.started_for
                && *edge != 0
            {
                if rounds_up {
                    *edge = marker.edge;
                }
                *edge = b.sizes.limit_to_reused(*edge);
            }
            self.prep.unfinished = false;
            self.prep.deferred = None;
            self.prep.reset_settle();
            self.save_automatic_prep(previous);
        } else if cancelled {
            // The session's stop paths handle user intent before the worker finishes.
            // Preserve the view guard for callers that set the worker's flag directly.
            if let Some((sig, _)) = self.prep.started_for.take() {
                self.decline_prep(sig);
            }
        } else if mine
            && error
            && let Some((sig, _)) = self.prep.started_for.take()
        {
            // the build started but its render workers could not (the error is shown): this view
            // tries again after a while, as one whose build could not start
            self.prep.retry_at = web_time::Instant::now().checked_add(RETRY_AFTER).map(|at| (sig, at));
        } else {
            self.prep.started_for = None;
        }
    }

    /// Speculative writes should not leave the library unsaved if its preferences cannot be written.
    pub(crate) fn save_automatic_prep(&mut self, previous: Option<Vec<Prepared>>) -> bool {
        if let Err(e) = self.save_prefs_or_undo(|s| {
            if let Some(previous) = previous {
                s.prep.prepared = previous;
            }
        }) {
            self.prep.unfinished_save_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
            log::warn!("background preparation: {e}");
            return false;
        }
        true
    }

    fn update_prep_build(&mut self, build: &Arc<PreviewBuild>, scope: Scope, at: Option<PhotoId>, backward: bool) {
        // Hold before checking the view, and only release a worker whose jobs are still current.
        let draining = build.deferred_for_visibility();
        let scanning = !draining && self.face_scan_running();
        if scanning {
            build.set_scan_hold(true);
        }
        // another view (a folder, a filter, another library) or another size: this build's previews are not the
        // ones wanted. (One already stopping, from its row say, keeps its view until it has, so a stop still holds
        // for that view when the size changes meanwhile: CodeRabbit on #4096.)
        if self.prep.started_for.is_some_and(|(sig, edge)| {
            // A visible Automatic build can finish the same render step. Keep the original
            // request so a later pass can replace any smaller cached views it reused.
            let resize_needs_new_build = !covers(edge, self.prep.edge)
                && (draining || !self.prep_rounds_up() || self.prep.pending.is_none_or(|(_, marker)| marker.edge != self.prep_build_edge()));
            // The default edge can follow the loupe size while the viewport is hidden.
            let size_changed =
                resize_needs_new_build || (draining && self.prep.pending.is_some_and(|(_, marker)| !covers(marker.edge, self.prep_standard_edge())));
            sig != self.view_signature(scope).0 || (size_changed && !build.cancel.load(Ordering::Relaxed))
        }) {
            self.yield_preview_build(build);
            return;
        }
        if draining {
            return;
        }
        if let Some(id) = at {
            build.focus_on(id, backward);
        }
        if !scanning {
            build.set_scan_hold(false);
        }
    }

    /// Keep a resumed view eligible across edits to its marks or photos, but not once the user is in another view
    /// (they never stepped through it), and discard its plan if the jobs are stale.
    fn revalidate_plan(&mut self, sig: u64, view: u64) {
        match &mut self.prep.deferred {
            Some(d) if d.view == view => d.sig = sig,
            _ => self.prep.deferred = None,
        }
        if let Some(p) = &self.prep.plan
            && (p.sig != sig || self.plan_outdated(p))
        {
            if p.sig == sig && p.view == view && self.denoise_index_pending() {
                // Keep this plan eligible in the grid while the denoise pump refreshes its keys.
                self.prep.deferred = Some(Deferred { sig, view });
            }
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
    }

    /// Whether the build's photos are still being planned: the app asks for another frame to go on.
    pub fn prep_planning(&self) -> bool {
        self.prep.advancing
    }

    /// Which view the user is in: its source, filter, sort and narrowing. Unlike [`signature`], rating or editing a photo
    /// doesn't change it, switching to another album, folder or filter does.
    fn view_identity(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{:?}|{:?}|{:?}|{:?}|{:?}|{:?}", self.source, self.filter, self.chosen_sort(), self.browse, self.library_folder, self.narrow)
            .hash(&mut h);
        h.finish()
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
        // (the loupe's size changed the edge the jobs render at: they would make previews of the old size; CodeRabbit on #3936)
        p.standard != self.prep_build_edge()
            || self.denoise_index_pending()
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

    /// Stop background tasks for quit, leaving interrupted automatic preparation eligible to resume.
    pub fn cancel_tasks_for_quit(&mut self) {
        self.stop_prep_for_handoff();
        self.cancel_all_tasks();
    }

    /// [`crate::activity::Activity::cancel_all`], and the same for the preview builds it finds no row of: one that has
    /// ended with photos set aside, which would be built next, and one that runs without a row of its own. Returns how
    /// many tasks were asked to stop, taken out of the line or given up.
    pub(crate) fn cancel_all_tasks(&mut self) -> usize {
        let asked = self.activity.cancel_all();
        // (looked at after the rows: those stopped by their row are not counted again)
        #[cfg(not(target_arch = "wasm32"))]
        let without_row =
            self.follow_ups.iter().filter(|f| (f.build.running() || f.build.again() > 0) && !f.build.cancel.swap(true, Ordering::Relaxed)).count();
        #[cfg(not(target_arch = "wasm32"))]
        self.drop_follow_ups();
        #[cfg(target_arch = "wasm32")]
        let without_row = 0;
        asked + without_row
    }

    /// Seal the old activities before reading the last stops accepted for this library.
    pub(crate) fn stop_prep_for_handoff(&mut self) {
        if let Some(p) = &self.prep.plan {
            p.plan.task_handle().set_cancellable(false);
        }
        if let Some(build) = &self.prep.build {
            build.task.set_cancellable(false);
        }
        let _ = self.record_prep_cancellation();
        self.drop_plan();
        // Without a view to decline, a later tick treats the shutdown as an interruption.
        self.prep.started_for = None;
        // Keep the pending marker while a worker drains so it can finish if this library stays open.
        if let Some(build) = &mut self.prep.build {
            build.stopped_for = None;
            if build.worker.finish_or_cancel_for_handoff() {
                let worker = build.worker.clone();
                self.finish_prep_build(&worker, true);
            }
        }
    }

    /// Count steps and track tried views afresh in each library, even if its photo IDs match the prior one.
    pub(crate) fn follow_library(&mut self) {
        if self.prep.library_gen == Some(self.library_generation()) {
            return;
        }
        self.prep.library_gen = Some(self.library_generation());
        let p = &mut self.prep;
        (p.started_for, p.started_view, p.declined_for, p.retry_at, p.checked_for) = (None, None, None, None, None);
        p.deferred = None;
        p.reset_settle();
        p.index_wait = false;
        p.signature_cache = None;
        (p.steps_in, p.last_at, p.steps) = (None, None, 0);
    }

    /// Give up the plan under way; its view is prepared afresh when it is next due.
    /// A deferred view keeps its eligibility to resume in the grid.
    fn drop_plan(&mut self) {
        if self.prep.plan.take().is_some() {
            self.prep.started_for = None;
        }
        self.prep.advancing = false;
    }

    /// Drop the active or deferred plan and decline its view, as if stopped from its row.
    pub(crate) fn cancel_prep_plan(&mut self) -> bool {
        let deferred = self.prep.deferred.take();
        let sig = self.prep.plan.as_ref().map(|p| p.sig).or(deferred.map(|d| d.sig));
        let warned = sig.is_some_and(|sig| self.stop_prep(sig));
        self.drop_plan();
        warned
    }

    /// Stop the current build, including an interrupted build still draining.
    pub(crate) fn cancel_preview_build(&mut self, build: &Arc<PreviewBuild>) -> bool {
        build.cancel.store(true, Ordering::Relaxed);
        self.prep.library_gen == Some(self.library_generation())
            && self.prep.build.as_ref().is_some_and(|b| Arc::ptr_eq(&b.worker, build))
            && self.decline_prep_build()
    }

    /// Apply accepted activity stops. Return the row whose stop could not be saved, if any.
    pub(crate) fn record_prep_cancellation(&mut self) -> Option<u64> {
        if self.prep.library_gen != Some(self.library_generation()) {
            return None;
        }
        if let Some(id) = self.prep.plan.as_ref().filter(|p| p.plan.cancelled()).map(|p| p.plan.task_handle().id()) {
            return self.cancel_prep_plan().then_some(id);
        }
        let id = self.prep.build.as_ref().filter(|b| b.task.cancel_accepted()).map(|b| b.task.id())?;
        self.decline_prep_build().then_some(id)
    }

    fn decline_prep_build(&mut self) -> bool {
        self.prep.pending = None;
        let stopped = self.prep.build.as_mut().and_then(|b| b.stopped_for.take());
        stopped.or_else(|| self.prep.started_for.take().map(|(sig, _)| sig)).is_some_and(|sig| self.stop_prep(sig))
    }

    /// Report a failed preferences write for an explicit stop.
    fn stop_prep(&mut self, sig: u64) -> bool {
        if !self.decline_prep(sig) {
            return false;
        }
        if let Some(lib) = &mut self.library {
            lib.settings_warnings.push(LibraryWarning { kind: LibraryWarningKind::SettingsNotSaved, text: PREP_STOP_WARNING.into() });
        }
        true
    }

    /// Decline this view, returning whether clearing the resume flag failed to save.
    fn decline_prep(&mut self, sig: u64) -> bool {
        self.prep.deferred = None;
        self.prep.declined_for = Some(sig);
        self.prep.reset_settle();
        std::mem::take(&mut self.prep.unfinished) && !self.save_automatic_prep(None)
    }

    /// Stop a build displaced by a new view or a successful explicit request. A scan hold or visibility deferral
    /// keeps the interrupted view eligible to finish from the grid.
    pub(crate) fn yield_preview_build(&mut self, build: &Arc<PreviewBuild>) {
        let resume_after_scan = build.running() && build.scan_hold_requested() && !build.deferred_for_visibility();
        self.interrupt_preview_build(build, resume_after_scan);
    }

    fn interrupt_preview_build(&mut self, build: &Arc<PreviewBuild>, resume_after_scan: bool) {
        // Leave the view attached if the user stopped the build first.
        if !build.cancel.swap(true, Ordering::Relaxed)
            && let Some(prep_build) = self.prep.build.as_mut().filter(|b| Arc::ptr_eq(&b.worker, build))
        {
            let sig = self.prep.started_for.take().map(|(sig, _)| sig);
            prep_build.stopped_for = sig;
            self.prep.reset_settle();
            if resume_after_scan {
                self.prep.deferred = sig.zip(self.prep.started_view).map(|(sig, view)| Deferred { sig, view });
            }
        }
    }

    /// Whether the face scan has photos left (its row is in the activity stack). It decodes and develops each photo
    /// too, so the background preparation waits for it rather than compete with it and the window for the machine
    /// (issue #5466).
    fn face_scan_running(&self) -> bool {
        self.activity.any_of(&["faces"])
    }

    /// The settled view has no visible photos or none in scope. No previews were built.
    fn finish_empty_prep(&mut self) {
        self.prep.retry_at = None;
        if std::mem::take(&mut self.prep.unfinished) {
            self.prep.reset_settle();
            self.save_automatic_prep(None);
        }
    }

    /// Plan one more slice of the build's photos; once all are planned, start the build, from `at` (the photo in the
    /// loupe) when there is one.
    fn advance_plan(&mut self, at: Option<PhotoId>, backward: bool) {
        let Some(mut planning) = self.prep.plan.take() else { return };
        #[cfg(test)]
        let slice = self.prep.slice.unwrap_or(crate::cmd::previews::PLAN_SLICE);
        #[cfg(not(test))]
        let slice = crate::cmd::previews::PLAN_SLICE;
        let done = crate::guard::catch("preparing photos", || planning.plan.advance(self, slice));
        self.prep.advancing = matches!(done, Ok(false));
        if !self.prep.advancing {
            self.prep.deferred = None;
        }
        // (what the build records if it ends cleanly: worked out once every photo is planned)
        let mut marker = None;
        let started = match done {
            Ok(false) => {
                self.prep.plan = Some(planning);
                return;
            }
            Ok(true) if planning.plan.selected == 0 => return self.finish_empty_prep(),
            Ok(true) => {
                let plan = planning.plan;
                marker = Some(Prepared { view: plan.view_marker(), edge: planning.standard });
                let launch = crate::cmd::previews::Launch {
                    edge: Some(planning.standard),
                    minimum: Some(self.prep_standard_edge()),
                    background: true,
                    force: false,
                    row: true,
                    wait: cfg!(target_arch = "wasm32"),
                    from: at.or_else(|| self.active()).map(|id| (id, backward)),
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
                    let task = plan.task_handle();
                    self.execute_fn("library.buildPreviews", |s| crate::cmd::previews::start_planned(s, plan, launch)).map(|_| task)
                }
            }
            Err(e) => Err(crate::EngineError::Other(e)),
        };
        match started {
            Ok(task) => {
                self.prep.build = self.preview_build.clone().map(|worker| PrepBuild { worker, task, stopped_for: None });
                self.prep.pending = marker.map(|m| (self.library_generation(), m));
                self.prep.retry_at = None;
                // Start writing the resume flag only once a real build launches.
                if !std::mem::replace(&mut self.prep.unfinished, true) {
                    self.save_automatic_prep(None);
                }
            }
            Err(e) => {
                // not started: this view tries again after a while (not on every tick)
                self.prep.started_for = None;
                self.prep.retry_at = web_time::Instant::now().checked_add(RETRY_AFTER).map(|at| (planning.sig, at));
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
            "building": self.prep.build.as_ref().map(|b| &b.worker).filter(|b| b.running()).map(|b| b.json()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::{MediaKind, Photo, Source};

    #[test]
    fn neighbour_room_accounts_for_dimensions_format_and_aggregate_cost() {
        let mut photo = Photo::new(PhotoId(1), Source::File { path: "test.jpg".into() }, "test.jpg", "JPEG", 4000, 3000, "");
        let jpeg = NeighbourCost::of(&photo, false, Some(512));
        photo.kind = MediaKind::Raw;
        photo.format = "DNG".into();
        // (a raw sensor bigger than the JPEG)
        photo.width = 6000;
        photo.height = 4000;
        let raw = NeighbourCost::of(&photo, true, Some(512));
        assert!(raw.decode > jpeg.decode);
        photo.file_size = raw.decode;
        let large_file = NeighbourCost::of(&photo, true, Some(512));
        assert!(large_file.decode > raw.decode);
        photo.file_size = 0;
        photo.width *= 2;
        let large_sensor = NeighbourCost::of(&photo, true, Some(512));
        assert!(large_sensor.decode > raw.decode);

        let costs = [large_file, raw, jpeg, jpeg];
        let plan = NeighbourPlan::new(&costs, jpeg.small + raw.embedded.unwrap());
        assert_eq!(plan.quick, [(1, false), (2, true)], "the expensive neighbour is skipped and cheap work shares the remaining room");
        // (only the plain JPEG, whose stand-in develops the same picture its decode reads, is decoded)
        assert_eq!(plan.decode, [2]);
        let healthy = NeighbourPlan::new(&costs, costs.iter().map(|c| c.decode.saturating_mul(4)).sum());
        assert_eq!(healthy.decode, [0, 1, 2, 3]);
    }

    #[test]
    fn the_nearest_decode_is_funded_before_the_stand_ins_of_farther_photos() {
        let mut photo = Photo::new(PhotoId(1), Source::File { path: "a.nef".into() }, "a.nef", "NEF", 6000, 4000, "");
        photo.kind = MediaKind::Raw;
        photo.file_size = 25 << 20;
        let cost = NeighbourCost::of(&photo, true, Some(1536));
        let costs = [cost, cost, cost];
        // room for one decode and a stand-in, but not for three stand-ins and then a decode
        let room = cost.decode() + cost.embedded.unwrap();
        assert!(room < 3 * cost.embedded.unwrap() + cost.decode());
        let plan = NeighbourPlan::new(&costs, room);
        assert_eq!(plan.decode, [0], "the nearest photo is decoded");
        assert_eq!(plan.quick.first().map(|&(i, _)| i), Some(0), "and keeps its stand-in");
    }

    #[test]
    fn an_unedited_raw_gets_its_decode_in_the_room_the_app_computes() {
        let raw = |width, height, file_mib: u64| {
            let mut photo = Photo::new(PhotoId(1), Source::File { path: "a.nef".into() }, "a.nef", "NEF", width, height, "");
            photo.kind = MediaKind::Raw;
            photo.file_size = file_mib << 20;
            // the camera JPEG is the final preview of an unedited raw
            NeighbourCost::of(&photo, true, Some(1536))
        };
        let budget = 1536 << 20;
        // no live sample (macOS, Windows): a 24 MP raw keeps its stand-in and gets decoded
        let cost = raw(6000, 4000, 25);
        let plan = NeighbourPlan::new(&[cost, cost], crate::memory::neighbour_room(budget, None, 0));
        assert_eq!(plan.decode, [0], "the stand-in of the nearest photo leaves its decode the room");
        assert_eq!(plan.quick.first().map(|&(i, _)| i), Some(0));
        // ample live headroom: a 45 MP raw is decoded ahead too
        let big = raw(8256, 5504, 60);
        assert!(big.decode() > budget / 4);
        let plan = NeighbourPlan::new(&[big, big], crate::memory::neighbour_room(budget, Some(budget * 4), 0));
        assert_eq!(plan.decode, [0]);
        assert_eq!(plan.quick.first().map(|&(i, _)| i), Some(0));
        // under pressure there is still no room for it
        assert!(NeighbourPlan::new(&[big], crate::memory::neighbour_room(budget, Some(budget / 2), 0)).decode.is_empty());
    }

    #[test]
    fn culling_keeps_its_stand_ins_and_thumbnails_beside_the_nearest_decode() {
        let mut photo = Photo::new(PhotoId(1), Source::File { path: "a.nef".into() }, "a.nef", "NEF", 6000, 4000, "");
        photo.kind = MediaKind::Raw;
        photo.file_size = 25 << 20;
        let cost = NeighbourCost::of(&photo, true, Some(2560));
        // five ahead and one behind, in the room of a platform without a live memory sample
        let room = crate::memory::neighbour_room(1536 << 20, None, 0);
        let plan = NeighbourPlan::new(&[cost; 6], room);
        assert_eq!(plan.decode, [0], "the decodes still run two at a time, and the second doesn't fit");
        assert_eq!(plan.quick.iter().map(|&(i, _)| i).collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5], "every stand-in, the one behind too");
        assert!(plan.thumbnails.len() > 1, "and thumbnails, not just the nearest");
        // the work that can run together still has to fit: with no room for one job, nothing is planned
        let tight = NeighbourPlan::new(&[cost; 6], cost.embedded.unwrap() - 1);
        assert_eq!(tight, NeighbourPlan::default());
        // room for exactly one stand-in: a second would run beside it, so it doesn't fit
        let exact = NeighbourPlan::new(&[cost; 3], cost.embedded.unwrap());
        assert_eq!(exact.quick.len(), 1);
    }

    #[test]
    fn an_edited_raws_stand_in_does_not_use_up_the_room_of_its_own_decode() {
        let mut photo = Photo::new(PhotoId(1), Source::File { path: "a.nef".into() }, "a.nef", "NEF", 6000, 4000, "");
        photo.kind = MediaKind::Raw;
        photo.file_size = 25 << 20;
        // an edited photo has no final embedded preview: its stand-in develops a small picture
        let cost = NeighbourCost::of(&photo, false, Some(1536));
        let plan = NeighbourPlan::new(&[cost, cost, cost], cost.decode() + cost.decode() / 4);
        assert_eq!(plan.decode, [0], "the nearest photo is decoded");
        assert_eq!(plan.quick, [(0, true)], "with its stand-in, which the decode already covers");
    }

    #[test]
    fn a_final_embedded_preview_is_charged_for_its_read_not_for_developing() {
        let mut photo = Photo::new(PhotoId(1), Source::File { path: "a.dng".into() }, "a.dng", "DNG", 6000, 4000, "");
        photo.kind = MediaKind::Raw;
        photo.file_size = 30 << 20;
        let embedded = NeighbourCost::of(&photo, true, Some(512));
        let developed = NeighbourCost::of(&photo, false, Some(512));
        assert!(embedded.thumbnail < developed.thumbnail);
        // room for the stand-in and the read, not for developing the original
        let plan = NeighbourPlan::new(&[embedded], embedded.embedded.unwrap() + embedded.thumbnail);
        assert_eq!(plan.thumbnails, [0]);
        assert!(NeighbourPlan::new(&[developed], embedded.embedded.unwrap() + embedded.thumbnail).thumbnails.is_empty());
    }

    #[test]
    fn a_thumbnail_may_develop_the_original_only_where_that_was_set_aside() {
        let mut photo = Photo::new(PhotoId(1), Source::File { path: "a.dng".into() }, "a.dng", "DNG", 6000, 4000, "");
        photo.kind = MediaKind::Raw;
        photo.file_size = 30 << 20;
        let embedded = NeighbourCost::of(&photo, true, Some(512));
        let read = embedded.embedded.unwrap();
        // room for the stand-in and the read of the preview, not for the render behind it
        let tight = NeighbourPlan::new(&[embedded], read + embedded.thumbnail);
        assert_eq!(tight.thumbnails, [0]);
        assert!(tight.thumbnail_fallback.is_empty(), "the preview is all that was paid for");
        // (the stand-in, its upgrade to a render, the decode, then the thumbnail and its fallback)
        let room = read + embedded.decode() + (embedded.small - read) + embedded.small;
        let roomy = NeighbourPlan::new(&[embedded], room);
        assert_eq!(roomy.thumbnail_fallback, [0]);
        assert!(embedded.thumbnail_held(true) > embedded.thumbnail_held(false));
        // a thumbnail of a photo without a final preview is a render in any case
        let developed = NeighbourCost::of(&photo, false, Some(512));
        assert_eq!(developed.thumbnail_held(true), developed.thumbnail_held(false));
    }

    #[test]
    fn a_decode_is_charged_for_the_float_plane_next_to_the_samples() {
        let mut photo = Photo::new(PhotoId(1), Source::File { path: "a.jpg".into() }, "a.jpg", "JPEG", 4000, 3000, "");
        let pixels = 4000 * 3000;
        // 3 bytes per pixel of samples and 12 of a float RGB plane
        assert!(NeighbourCost::of(&photo, false, None).decode() >= pixels * 15);
        photo.format = "PNG".into();
        assert!(NeighbourCost::of(&photo, false, None).decode() > pixels * 15, "16-bit samples with alpha need more");
    }

    #[test]
    fn a_stand_in_that_can_only_show_a_cached_render_reserves_no_room() {
        let photo = Photo::new(PhotoId(1), Source::File { path: "a.jpg".into() }, "a.jpg", "JPEG", 4000, 3000, "");
        let cost = NeighbourCost::of(&photo, false, Some(512));
        assert!(NeighbourPlan::new(&[cost], cost.small - 1).quick.is_empty());
        assert_eq!(NeighbourPlan::new(&[cost.cached_only()], 0).quick.len(), 1);
        let plan = NeighbourPlan::new(&[cost.cached_only()], cost.decode);
        assert_eq!(plan.decode, [0], "the decode still fits");
    }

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
