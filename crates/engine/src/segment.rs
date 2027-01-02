//! AI masks: Object (clicks) and Describe (text) selections computed with SAM 3
//! (`lightcraft-segment`, cargo feature `sam`; the desktop app enables it).
//!
//! **Nothing requires the model.** It is not part of LightCraft (SAM License); the user
//! downloads it when they first use an AI mask and agree to (`segment.model.download`), or
//! puts the files in the model folder themselves. Without it, AI mask requests fail with a
//! clear "not installed" error; renders, exports and every other feature never touch it
//! (stored segmentations are plain data in the develop settings).
//!
//! The model sees the photo as developed, uncropped and without masks, at 1008 px — the frame
//! mask coordinates live in — so a stored segmentation lines up with the photo at any size.
//! Everything that touches the model (loading it, rendering and encoding the photo, clicks,
//! descriptions, detail passes) runs on one worker thread ([`worker`]); the session talks to it
//! over channels and never waits on a lock. With [`Segmenter::background`] (the desktop app)
//! commands return at once and [`Session::segment_poll`] applies the results; without it (CLI,
//! MCP, tests) they wait for the worker.

#[cfg(feature = "sam")]
mod download;
mod paste;
#[cfg(feature = "sam")]
mod worker;

use std::path::PathBuf;

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{MaskShape, SegMask};
use lightcraft_geom::Point;

use crate::Session;

/// Long edge of the image the model sees.
pub const INPUT_EDGE: usize = 1008;
/// Download size of the model (`model.safetensors`; the tokenizer files add ~2 MB).
pub const MODEL_BYTES: u64 = 3_439_938_512;
/// The model's licence (not LightCraft's): shown before downloading.
pub const LICENSE_NAME: &str = "SAM License (Meta)";
pub const LICENSE_URL: &str = "https://github.com/facebookresearch/sam3/blob/main/LICENSE";
/// How errors about a missing model start (frontends decide on [`crate::ErrorKind::ModelMissing`], not on this text).
pub const NOT_INSTALLED: &str = "The SAM 3 model is not installed";
/// The text of a Describe selection Find Subject (and the Subject / Background masks) made: the
/// concepts it looks for (`lightcraft_segment::SUBJECT_CONCEPTS`), so a frontend can name it.
pub const SUBJECT_PROMPT: &str = "person, animal";
/// Longest a waiting command (CLI, MCP) waits for the model (loading on a CPU can take minutes).
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
const WAIT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Most clicks one Object selection takes (the model's prompt grows with each).
pub const MAX_CLICKS: usize = 64;

/// One click of an Object selection (normalized image coordinates).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Click {
    pub at: Point,
    pub include: bool,
}

/// What a request's result is for (how [`Session::segment_poll`] applies it).
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
pub(crate) enum Tag {
    /// A command waiting for the result itself.
    Wait,
    /// Load the model and encode the photo ahead of the first click.
    Prepare,
    /// Object clicks on component `comp` of mask `mask` (`target`: stable identity for this
    /// component's pending click stream, independent of shifted slot indices).
    Clicks { photo: PhotoId, mask: u32, comp: usize, target: u64, hint: Vec<Point>, exclude: Vec<Point> },
    /// A Describe selection: a new mask (`mask: None`) or a component combined by `op`.
    NewPrompt { photo: PhotoId, mask: Option<u32>, op: String, name: Option<String>, text: String, invert: bool },
    /// A zoomed-in pass for a component, computed from `shape` (without its detail).
    Detail { photo: PhotoId, mask: u32, comp: usize, shape: MaskShape },
    /// Find Subject for component `comp` of mask `mask` (an Object waiting for it): the people /
    /// animals found become a "person" Describe selection; none, the object at `point`.
    Subject { photo: PhotoId, mask: u32, comp: usize, point: Point, request: u64 },
}

/// The model input: 8-bit RGB.
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
pub(crate) struct Input {
    rgb: Vec<u8>,
    w: usize,
    h: usize,
}

/// What a detail pass re-runs.
#[derive(Clone)]
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
pub(crate) enum Prompt {
    Clicks(Vec<Click>),
    Text(String),
}

/// Object clicks sent to the worker and not applied yet (background mode): further clicks add
/// to these, and the loupe shows them.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingClicks {
    pub photo: PhotoId,
    pub mask: u32,
    pub comp: usize,
    pub hint: Vec<Point>,
    pub exclude: Vec<Point>,
    /// The component index the request carries: `comp` moves when an earlier component is added
    /// or removed, the request's tag doesn't.
    sent_as: usize,
    /// Stable identity of this component's pending click stream, so a click on another component
    /// that shifted into the same `sent_as` slot never supersedes it.
    target: u64,
}

/// Snapshot of waiting Subject requests and pending clicks for one `(photo, mask)` before a
/// `mask.component` duplicate/delete shifts slots.
pub(crate) struct ComponentSnapshot {
    #[cfg(feature = "sam")]
    subjects: Vec<(usize, SubjectFill)>,
    pending: Vec<(u64, usize)>,
}

/// Before/after request slot mapping for a `mask.component` duplicate or delete, stored on its
/// [`crate::UndoEntry`] so undo and redo restore waiting Subject requests and pending clicks by
/// stable identity even when another request completes or fails in between.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComponentShift {
    photo: PhotoId,
    mask: u32,
    #[cfg(feature = "sam")]
    subjects_before: Vec<(usize, SubjectFill)>,
    #[cfg(feature = "sam")]
    subjects_after: Vec<(usize, SubjectFill)>,
    pending_before: Vec<(u64, usize)>,
    pending_after: Vec<(u64, usize)>,
}

impl ComponentShift {
    pub(crate) fn is_empty(&self) -> bool {
        #[cfg(feature = "sam")]
        let subjects_empty = self.subjects_before.is_empty() && self.subjects_after.is_empty();
        #[cfg(not(feature = "sam"))]
        let subjects_empty = true;
        subjects_empty && self.pending_before.is_empty() && self.pending_after.is_empty()
    }

    pub(crate) fn reversed(self) -> Self {
        ComponentShift {
            photo: self.photo,
            mask: self.mask,
            #[cfg(feature = "sam")]
            subjects_before: self.subjects_after,
            #[cfg(feature = "sam")]
            subjects_after: self.subjects_before,
            pending_before: self.pending_after,
            pending_after: self.pending_before,
        }
    }
}

/// A Find Subject request a component waits for ([`Session::segment_subject_later`]).
#[cfg(feature = "sam")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SubjectFill {
    pub request: u64,
    /// For the Subject / Background tiles: the component's inversion once filled (Background's
    /// is set only then, so the waiting, empty component doesn't select the whole photo), and a
    /// failed request removes the waiting component. `None` (Lens Blur's Find Subject): neither.
    pub invert: Option<bool>,
    /// Set when no person or animal was found and the object at this point was asked for: the
    /// clicks' result then fills the component as the subject (a Subject / Background tile's).
    pub at: Option<Point>,
}

/// What [`Session::segment_poll`] did.
#[derive(Debug, Default)]
pub struct Polled {
    /// A mask changed.
    pub changed: bool,
    /// Errors and notices from background work, for the user.
    pub messages: Vec<String>,
    /// A mask that got a new selection (worth a detail pass).
    pub refine: Option<u32>,
    /// A Describe selection that was found put one more mask past the photo's limit ([`Session::masks_past_limit`]).
    /// Not set by a finished paste.
    /// Set when the poll ends, and only if such a mask is still past the limit then (a later failure in the same poll can
    /// take a waiting mask away and let it fall back within the limit).
    pub past_limit: bool,
    /// The masks that went past the limit in this poll, to check again when it ends.
    /// (Working data of `segment_poll`: empty in what it returns.)
    pub added_past_limit: Vec<(PhotoId, u32)>,
}

/// The model download (`segment.model.*`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct DownloadStatus {
    pub running: bool,
    pub done: u64,
    pub total: u64,
    pub file: String,
    pub error: Option<String>,
    /// The last download was cancelled (it resumes next time): decide on this, not on `error`'s text.
    pub cancelled: bool,
    pub finished: bool,
}

/// Where SAM 3 runs (Settings ▸ Performance ▸ AI masks; `segment.settings {runOn}`, kept in
/// [`Segmenter::settings_file`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunOn {
    /// The GPU when there is one: Metal on a Mac where candle's Metal backend can run, elsewhere the
    /// image encoder through wgpu unless the GPU is switched off ("Use the GPU for rendering", `LIGHTCRAFT_GPU=0`, …).
    #[default]
    Auto,
    /// The CPU for all of it, on every platform (candle's CPU device instead of Metal too).
    Cpu,
}

impl RunOn {
    pub fn parse(name: &str) -> Option<RunOn> {
        match name {
            "auto" => Some(RunOn::Auto),
            "cpu" => Some(RunOn::Cpu),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            RunOn::Auto => "auto",
            RunOn::Cpu => "cpu",
        }
    }
}

/// Why the model runs on the CPU when [`RunOn::Cpu`] is chosen (`segment.model.status` →
/// `backend.fallback`).
pub const CPU_CHOSEN: &str = "the CPU is chosen in Settings (AI masks)";

/// The settings file's contents (`sam3-settings.json`).
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    /// `auto` or `cpu` (`None` or anything else: `auto`).
    run_on: Option<String>,
}

/// The model (on its worker thread), the download, and AI mask requests in flight.
pub struct Segmenter {
    /// Where the `facebook/sam3` files live (set by the app; `None`: no AI masks).
    pub dir: Option<PathBuf>,
    /// The user's list of download mirrors (one base URL per line), if any.
    pub mirrors_file: Option<PathBuf>,
    /// Where [`Segmenter::run_on`] is kept (`<config>/models/sam3-settings.json` in the app; `None`:
    /// only for this session).
    pub settings_file: Option<PathBuf>,
    run_on: RunOn,
    /// Run requests in the background and apply them in [`Session::segment_poll`] (the
    /// desktop app); otherwise commands wait for their result (CLI, MCP, tests).
    pub background: bool,
    /// The clicks on their way, the newest for each component (a fallback's clicks for a
    /// waiting Subject / Background component don't replace another component's).
    pending: Vec<PendingClicks>,
    /// The Find Subject requests waiting, by (photo, mask, component): a result for a request that
    /// isn't the latest for its component (removed, or replaced after an undo) is dropped.
    #[cfg(feature = "sam")]
    subjects: std::collections::HashMap<(PhotoId, u32, usize), SubjectFill>,
    /// Find Subject request ids that have already completed, failed or been dropped, so undoing a
    /// component edit never resurrects them.
    #[cfg(feature = "sam")]
    finished_subjects: std::collections::HashSet<u64>,
    #[cfg(feature = "sam")]
    next_request: u64,
    messages: Vec<String>,
    #[cfg(feature = "sam")]
    paste: Option<paste::Pending>,
    #[cfg(feature = "sam")]
    paste_queue: std::collections::VecDeque<paste::Pending>,
    /// Selections pastes computed, reused by identical ones.
    #[cfg(feature = "sam")]
    memo: paste::Memo,
    #[cfg(feature = "sam")]
    worker: worker::Worker,
    #[cfg(feature = "sam")]
    download: download::Downloader,
    #[cfg(feature = "sam")]
    results: (std::sync::mpsc::Sender<worker::Outcome>, std::sync::mpsc::Receiver<worker::Outcome>),
    /// Finished mask requests for a photo whose develop preview has yet to end.
    #[cfg(feature = "sam")]
    deferred: Vec<(u64, worker::Outcome)>,
}

// (derivable only without the `sam` feature: the results channel has no Default)
#[allow(clippy::derivable_impls)]
impl Default for Segmenter {
    fn default() -> Self {
        Segmenter {
            dir: None,
            mirrors_file: None,
            settings_file: None,
            run_on: RunOn::Auto,
            background: false,
            pending: Vec::new(),
            #[cfg(feature = "sam")]
            subjects: std::collections::HashMap::new(),
            #[cfg(feature = "sam")]
            finished_subjects: std::collections::HashSet::new(),
            #[cfg(feature = "sam")]
            next_request: 0,
            messages: Vec::new(),
            #[cfg(feature = "sam")]
            paste: None,
            #[cfg(feature = "sam")]
            paste_queue: std::collections::VecDeque::new(),
            #[cfg(feature = "sam")]
            memo: paste::Memo::default(),
            #[cfg(feature = "sam")]
            worker: worker::Worker::default(),
            #[cfg(feature = "sam")]
            download: download::Downloader::default(),
            #[cfg(feature = "sam")]
            results: std::sync::mpsc::channel(),
            #[cfg(feature = "sam")]
            deferred: Vec::new(),
        }
    }
}

impl Segmenter {
    /// Whether this build can compute AI masks at all.
    pub const AVAILABLE: bool = cfg!(feature = "sam");

    /// Whether Automatic runs the model through candle's Metal backend, on a Mac that can
    /// (`lightcraft_segment::metal_usable`): there the GPU preference doesn't move it. Elsewhere, Macs included, it
    /// runs as on Linux and Windows, where turning off the GPU preference puts it on the CPU.
    pub fn candle_on_metal() -> bool {
        #[cfg(feature = "sam")]
        return lightcraft_segment::GPU_BUILD && lightcraft_segment::metal_usable().is_ok();
        #[cfg(not(feature = "sam"))]
        false
    }

    /// Where SAM 3 runs: the user's choice.
    pub fn run_on(&self) -> RunOn {
        self.run_on
    }

    /// Read the choice of where SAM 3 runs from [`Segmenter::settings_file`] (a missing or damaged
    /// file is [`RunOn::Auto`]).
    pub fn load_settings(&mut self) {
        let read = self.settings_file.as_deref().and_then(|f| crate::denoise::read_capped(f, 4096));
        let st: Settings = read.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        self.run_on = st.run_on.as_deref().and_then(RunOn::parse).unwrap_or_default();
    }

    /// Choose where SAM 3 runs, and keep the choice in [`Segmenter::settings_file`]. A loaded model
    /// moves at its next request (it loads again).
    pub fn set_run_on(&mut self, run_on: RunOn) -> Result<(), String> {
        if let Some(f) = &self.settings_file {
            if let Some(parent) = f.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("could not create {}: {e}", parent.display()))?;
            }
            let st = Settings { run_on: Some(run_on.name().to_string()) };
            crate::denoise::write_atomic(f, &serde_json::to_vec_pretty(&st).map_err(|e| e.to_string())?)?;
        }
        self.run_on = run_on;
        Ok(())
    }

    pub fn remote_endpoint(&self) -> Option<String> {
        #[cfg(feature = "sam")]
        return lightcraft_segment::remote::configured();
        #[cfg(not(feature = "sam"))]
        None
    }

    /// Whether the local model files are in place.
    pub fn installed(&self) -> bool {
        #[cfg(feature = "sam")]
        if let Some(dir) = &self.dir {
            return lightcraft_segment::is_model_dir(dir);
        }
        false
    }

    /// Whether requests are queued or running, or selection results are waiting to be applied.
    pub fn busy(&self) -> bool {
        #[cfg(feature = "sam")]
        return self.worker.pending() > 0
            || !self.pending.is_empty()
            || self.paste.is_some()
            || !self.paste_queue.is_empty()
            || self.deferred.iter().any(|(_, outcome)| matches!(outcome.tag, Tag::Clicks { .. } | Tag::NewPrompt { .. } | Tag::Subject { .. }));
        #[cfg(not(feature = "sam"))]
        false
    }

    /// Whether the slow part runs now: loading the model or analyzing a photo.
    pub fn analyzing(&self) -> bool {
        #[cfg(feature = "sam")]
        return self.worker.encoding();
        #[cfg(not(feature = "sam"))]
        false
    }

    /// Where the model runs and how long the last photo took (`segment.model.status` → `backend`):
    /// `{device, runtime, heads, fallback, encodeMs, analyzeMs}` (see `worker::Backend`; `device`
    /// is `null` until the model first loads, and `fallback` then says whether the GPU is switched
    /// off), or `null` in a build without AI masks.
    pub fn backend(&self) -> serde_json::Value {
        #[cfg(feature = "sam")]
        {
            let mut b = self.worker.backend();
            if b.device.is_none() {
                b.fallback = match self.run_on {
                    RunOn::Cpu => Some(CPU_CHOSEN.into()),
                    // candle on Metal, the worker's question: only the environment switches it off (the preference is wgpu's)
                    RunOn::Auto if lightcraft_segment::metal_usable().is_ok() => lightcraft_gpu::env_off_reason().map(Into::into),
                    RunOn::Auto => lightcraft_gpu::switched_off(),
                };
            }
            serde_json::to_value(b).unwrap_or_default()
        }
        #[cfg(not(feature = "sam"))]
        serde_json::Value::Null
    }

    /// Whether a zoomed-in detail pass is queued, running, or waiting to be applied.
    pub fn detail_busy(&self) -> bool {
        #[cfg(feature = "sam")]
        return self.worker.detail() > 0 || self.deferred.iter().any(|(_, outcome)| matches!(outcome.tag, Tag::Detail { .. }));
        #[cfg(not(feature = "sam"))]
        false
    }

    /// Whether the model is in memory (it is unloaded after a while without use).
    pub fn loaded(&self) -> bool {
        #[cfg(feature = "sam")]
        return self.worker.loaded();
        #[cfg(not(feature = "sam"))]
        false
    }

    /// The newest clicks waiting for their segmentation.
    pub fn pending_clicks(&self) -> Option<&PendingClicks> {
        self.pending.last()
    }

    /// The clicks waiting for their segmentation for component `comp` of mask `mask` on `photo`.
    pub fn pending_clicks_at(&self, photo: PhotoId, mask: u32, comp: usize) -> Option<&PendingClicks> {
        self.pending.iter().find(|q| (q.photo, q.mask, q.comp) == (photo, mask, comp))
    }

    /// The model download's state.
    pub fn download_status(&self) -> DownloadStatus {
        #[cfg(feature = "sam")]
        {
            let s = self.download.status();
            DownloadStatus {
                running: s.running,
                done: s.done,
                total: s.total,
                file: s.file,
                error: s.error,
                cancelled: s.cancelled,
                finished: s.finished,
            }
        }
        #[cfg(not(feature = "sam"))]
        DownloadStatus::default()
    }

    /// Where the model is downloaded from, in order (the user's mirrors first).
    pub fn mirrors(&self) -> Vec<String> {
        #[cfg(feature = "sam")]
        {
            let env = std::env::var(lightcraft_segment::fetch::MIRRORS_ENV).ok();
            lightcraft_segment::fetch::mirrors(env.as_deref(), self.mirrors_file.as_deref())
        }
        #[cfg(not(feature = "sam"))]
        Vec::new()
    }

    /// The model folder, if the model is there; otherwise an error that says what to do.
    pub fn model_dir(&self) -> Result<PathBuf, String> {
        self.require_model().map_err(|e| e.to_string())
    }

    /// [`Segmenter::model_dir`] for commands: a model that is not installed (or still downloading) is
    /// [`crate::EngineError::ModelMissing`], so a frontend offers the download without reading the message.
    pub fn require_model(&self) -> crate::Result<PathBuf> {
        let other = |why: &str| crate::EngineError::Other(why.into());
        if !Self::AVAILABLE {
            return Err(other("AI masks are not available in this build"));
        }
        #[cfg(feature = "sam")]
        if lightcraft_segment::remote::configured().is_some() {
            return Ok(PathBuf::new());
        }
        let dir = self.dir.clone().ok_or_else(|| other("no folder is set for the SAM 3 model"))?;
        if self.installed() {
            return Ok(dir);
        }
        let d = self.download_status();
        let msg = if d.running {
            let pct = d.done.saturating_mul(100).checked_div(d.total).unwrap_or(0);
            format!("{NOT_INSTALLED} yet: it is downloading ({pct} %).")
        } else {
            format!(
                "{NOT_INSTALLED}. Download it (about {:.1} GB, {LICENSE_NAME}) when LightCraft offers it, with `segment.model.download {{\"acknowledged\": true}}`, or put model.safetensors, vocab.json and merges.txt in {}.",
                MODEL_BYTES as f64 / 1e9,
                dir.display()
            )
        };
        Err(crate::EngineError::ModelMissing { model: crate::AiModel::Sam3, msg })
    }

    /// Start downloading the model (on a background thread; see `segment.model.download`).
    /// `Ok(false)` when it is installed or downloading already.
    pub fn start_download(&self, activity: &crate::activity::Activity) -> Result<bool, String> {
        if !Self::AVAILABLE {
            return Err("AI masks are not available in this build".into());
        }
        let dir = self.dir.clone().ok_or("no folder is set for the SAM 3 model")?;
        if self.installed() {
            return Ok(false);
        }
        #[cfg(feature = "sam")]
        {
            let mirrors = self.mirrors();
            if mirrors.is_empty() {
                return Err(lightcraft_segment::fetch::no_mirrors_message());
            }
            self.download.start(lightcraft_segment::fetch::SAM3_FILES, mirrors, dir, lightcraft_segment::fetch::options(), activity, "SAM 3")
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (dir, activity);
            Ok(false)
        }
    }

    /// Stop a running download (its partial files stay, to resume). False when none runs.
    pub fn cancel_download(&self) -> bool {
        #[cfg(feature = "sam")]
        return self.download.cancel();
        #[cfg(not(feature = "sam"))]
        false
    }
}

/// Mix `v` into a 64-bit hash.
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x0100_0000_01b3).rotate_left(29)
}

/// Objects covering more than this much of the photo gain little from a zoomed pass.
const DETAIL_MAX_AREA: f64 = 0.4;

/// The part of the photo to zoom into for `seg`'s selection: its bounding box with a margin of
/// a quarter of its size, at least 12 % of the long edge, at most 2:1, inside the photo
/// (`aspect` = width / height). `None` when nothing is selected or it is most of the photo.
pub fn detail_region(seg: &SegMask, aspect: f64) -> Option<[f64; 4]> {
    let logits = seg.logits()?;
    let r = seg.bounds()?;
    let side = seg.side as usize;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (i, l) in logits.iter().enumerate() {
        if *l > 0.0 {
            let (x, y) = (i % side, i / side);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    if x0 == usize::MAX {
        return None;
    }
    let (rw, rh) = (r[2] - r[0], r[3] - r[1]);
    let nx = |c: usize| r[0] + c as f64 / side as f64 * rw;
    let ny = |c: usize| r[1] + c as f64 / side as f64 * rh;
    let (bx0, by0, bx1, by1) = (nx(x0), ny(y0), nx(x1), ny(y1));
    if (bx1 - bx0) * (by1 - by0) > DETAIL_MAX_AREA {
        return None;
    }
    // in units of the photo's height: x × aspect
    let a = if aspect.is_finite() { aspect.clamp(0.1, 10.0) } else { 1.0 };
    let (cx, cy) = ((bx0 + bx1) / 2.0 * a, (by0 + by1) / 2.0);
    let size = ((bx1 - bx0) * a).max(by1 - by0);
    let m = 0.25 * size;
    let mut w = ((bx1 - bx0) * a + 2.0 * m).max(0.12 * a.max(1.0));
    let mut h = ((by1 - by0) + 2.0 * m).max(0.12 * a.max(1.0));
    w = w.max(h / 2.0).min(a);
    h = h.max(w / 2.0).min(1.0);
    let x = (cx - w / 2.0).clamp(0.0, (a - w).max(0.0));
    let y = (cy - h / 2.0).clamp(0.0, (1.0 - h).max(0.0));
    let out = [x / a, y, (x + w) / a, y + h];
    // a region nearly the whole photo isn't worth a second pass
    ((out[2] - out[0]) * (out[3] - out[1]) < 0.8).then_some(out)
}

/// `shape` without its detail patches (what a detail pass was computed from)
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
fn strip_detail(mut shape: MaskShape) -> MaskShape {
    // (nor its edge setting: moving the slider meanwhile keeps the pass)
    if let MaskShape::Object { detail, edge, .. } | MaskShape::Prompt { detail, edge, .. } = &mut shape {
        detail.clear();
        *edge = 0.0;
    }
    shape
}

fn clicks_of(include: &[Point], exclude: &[Point]) -> Vec<Click> {
    include.iter().map(|p| Click { at: *p, include: true }).chain(exclude.iter().map(|p| Click { at: *p, include: false })).collect()
}

impl Session {
    /// The key and settings of photo `id` as the model sees it: its look without masks, uncropped
    /// and unflipped, and without lens corrections, Upright and Transform. Mask coordinates
    /// (clicks, stored selections) live on the photo before those (`Mask::on_photo`), so a
    /// selection stays on its content when they change, and changing them doesn't ask again.
    #[cfg_attr(not(feature = "sam"), allow(dead_code))]
    pub(crate) fn segment_key(&self, id: PhotoId) -> Option<(u64, lightcraft_develop::DevelopSettings)> {
        self.segment_key_for(id, &self.catalog.photo(id)?.develop)
    }

    /// Also used for a paste's proposed look, before any settings are committed.
    #[cfg_attr(not(feature = "sam"), allow(dead_code))]
    fn segment_key_for(&self, id: PhotoId, settings: &lightcraft_develop::DevelopSettings) -> Option<(u64, lightcraft_develop::DevelopSettings)> {
        let p = self.catalog.photo(id)?;
        let mut d = settings.clone();
        d.masks.clear();
        // (the crop doesn't show in the uncropped input: it doesn't ask again either)
        d.crop = Default::default();
        d.geometry = Default::default();
        d.optics.lens_profile = false;
        d.optics.distortion = 0.0;
        d.optics.remove_ca = false;
        d.optics.ca_red = 0.0;
        d.optics.ca_blue = 0.0;
        let content = crate::media::content_key(p);
        let mut h = mix(0xcbf2_9ce4_8422_2325, d.hash64());
        h = mix(h, id.0);
        for b in content.bytes() {
            h = mix(h, u64::from(b));
        }
        // (the settings name an imported profile only by its id, which a new version of it keeps)
        let profile = self.media.camera_profile_salt(p, &d.profile.id);
        if profile != 0 {
            h = mix(mix(h, profile as u64), (profile >> 64) as u64);
        }
        Some((h, d))
    }

    /// Clicks (in normalized photo coordinates) for the model.
    #[cfg(feature = "sam")]
    fn model_clicks(clicks: &[Click]) -> Vec<lightcraft_segment::Click> {
        clicks.iter().map(|c| lightcraft_segment::Click { x: c.at.x as f32, y: c.at.y as f32, positive: c.include }).collect()
    }

    /// A worker request about photo `id` (the render job for its model input goes along; the
    /// worker runs it only when its cache doesn't hold the photo). `region` renders that part
    /// of the photo, from a source sharp enough for it (detail passes).
    #[cfg(feature = "sam")]
    fn segment_job(
        &mut self,
        id: PhotoId,
        kind: worker::Kind,
        tag: Tag,
        reply: std::sync::mpsc::Sender<worker::Outcome>,
        region: Option<[f64; 4]>,
    ) -> Result<worker::Job, String> {
        let dir = self.segmenter.model_dir()?;
        // old masks go onto the photo first: the selection that comes back is in its coordinates
        if let Some(cur) = self.develop_of(id).filter(|d| d.masks.iter().any(|m| !m.on_photo)) {
            let mut on = (*cur).clone();
            self.attach_masks(id, &cur, &mut on);
            self.apply_silent(lightcraft_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(on), label: "Masks".into(), edited: None })
                .map_err(|e| e.to_string())?;
        }
        let (key, mut d) = self.segment_key(id).ok_or("no such photo")?;
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let missing = match &p.source {
            lightcraft_catalog::Source::File { path } if !std::path::Path::new(path).exists() => Some(path.clone()),
            _ => None,
        };
        let render = match region {
            None => self.preview_job(id, INPUT_EDGE, INPUT_EDGE, false, &d).ok_or("no such photo")?,
            Some(region) => {
                d.crop.geometry =
                    lightcraft_geom::CropGeometry { rect: lightcraft_geom::Rect::new(region[0], region[1], region[2], region[3]), angle: 0.0 };
                d.crop.flip_h = false;
                d.crop.flip_v = false;
                d.geometry.constrain_crop = false;
                let mut job = self.preview_job(id, INPUT_EDGE, INPUT_EDGE, true, &d).ok_or("no such photo")?;
                let frac = (region[2] - region[0]).max(region[3] - region[1]).max(0.01);
                job.level = crate::media::SourceLevel::for_size((INPUT_EDGE as f64 / frac) as usize);
                job.source = self.media.source_ref(&p, job.level);
                job
            }
        };
        let cpu = self.segmenter.run_on == RunOn::Cpu;
        Ok(worker::Job { dir, cpu, key: if region.is_some() { 0 } else { key }, render: Some(render), missing, kind, tag, reply })
    }

    /// Send a request and wait for its result (CLI, MCP, tests; or when not in background mode).
    #[cfg(feature = "sam")]
    fn segment_wait(&mut self, id: PhotoId, kind: worker::Kind, region: Option<[f64; 4]>) -> Result<Option<SegMask>, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let job = self.segment_job(id, kind, Tag::Wait, tx, region)?;
        self.segmenter.worker.submit(job)?;
        match rx.recv_timeout(WAIT) {
            Ok(o) => {
                // (shown by the next poll in an app; logged anyway)
                self.segmenter.messages.extend(o.notice);
                o.result
            }
            Err(_) => Err("the AI model took too long; try again".into()),
        }
    }

    /// Send a request whose result [`Session::segment_poll`] applies.
    #[cfg(feature = "sam")]
    fn segment_queue(&mut self, id: PhotoId, kind: worker::Kind, tag: Tag, region: Option<[f64; 4]>) -> Result<(), String> {
        let reply = self.segmenter.results.0.clone();
        let job = self.segment_job(id, kind, tag, reply, region)?;
        self.segmenter.worker.submit(job)
    }

    /// Start preparing photo `id` for AI masks (load the model, encode the image), so the first
    /// click is fast. In background mode it returns at once.
    pub fn segment_prepare(&mut self, id: PhotoId) -> Result<(), String> {
        self.segmenter.model_dir()?;
        #[cfg(feature = "sam")]
        {
            if self.segmenter.background {
                return self.segment_queue(id, worker::Kind::Prepare, Tag::Prepare, None);
            }
            self.segment_wait(id, worker::Kind::Prepare, None)?;
        }
        #[cfg(not(feature = "sam"))]
        let _ = id;
        Ok(())
    }

    /// Segment the object `clicks` pick on photo `id`, waiting for the model.
    pub fn segment_clicks(&mut self, id: PhotoId, clicks: &[Click]) -> Result<SegMask, String> {
        self.segmenter.model_dir()?;
        if !clicks.iter().any(|c| c.include) {
            return Err("click the object to include it first".into());
        }
        if clicks.len() > MAX_CLICKS {
            return Err(format!("an Object selection takes at most {MAX_CLICKS} clicks"));
        }
        #[cfg(feature = "sam")]
        {
            self.segment_wait(id, worker::Kind::Clicks(Self::model_clicks(clicks)), None)?.ok_or_else(|| "nothing was selected".to_string())
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = id;
            Err("AI masks are not available in this build".into())
        }
    }

    /// Segment everything `text` describes on photo `id`, waiting for the model; `Ok(None)`
    /// when nothing matches.
    pub fn segment_text(&mut self, id: PhotoId, text: &str) -> Result<Option<SegMask>, String> {
        self.segmenter.model_dir()?;
        let text = text.trim();
        if text.is_empty() {
            return Err("describe what to select".into());
        }
        #[cfg(feature = "sam")]
        {
            self.segment_wait(id, worker::Kind::Text(text.to_string()), None)
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = id;
            Err("AI masks are not available in this build".into())
        }
    }

    /// Background mode: queue Object clicks for component `comp` of mask `mask`; the result
    /// (clicks and segmentation, one undo step) is applied by [`Session::segment_poll`].
    pub(crate) fn segment_clicks_later(&mut self, id: PhotoId, mask: u32, comp: usize, hint: Vec<Point>, exclude: Vec<Point>) -> Result<(), String> {
        self.segmenter.model_dir()?;
        if hint.is_empty() {
            return Err("click the object to include it first".into());
        }
        #[cfg(feature = "sam")]
        {
            let clicks = Self::model_clicks(&clicks_of(&hint, &exclude));
            let target =
                self.segmenter.pending.iter().find(|q| (q.photo, q.mask, q.comp) == (id, mask, comp)).map(|q| q.target).unwrap_or_else(|| {
                    let t = self.segmenter.next_request;
                    self.segmenter.next_request = t.wrapping_add(1);
                    t
                });
            let tag = Tag::Clicks { photo: id, mask, comp, target, hint: hint.clone(), exclude: exclude.clone() };
            self.segment_queue(id, worker::Kind::Clicks(clicks), tag, None)?;
            // (newer clicks for the same component replace these; the worker drops the older request)
            self.segmenter.pending.retain(|q| (q.photo, q.mask, q.comp) != (id, mask, comp));
            self.segmenter.pending.push(PendingClicks { photo: id, mask, comp, hint, exclude, sent_as: comp, target });
            Ok(())
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (id, mask, comp, exclude);
            Err("AI masks are not available in this build".into())
        }
    }

    /// Background mode: queue a Describe selection; the mask (or component, combined by `op`
    /// into mask `mask`) is created by [`Session::segment_poll`] when something matches.
    pub(crate) fn segment_text_later(
        &mut self,
        id: PhotoId,
        mask: Option<u32>,
        op: &str,
        name: Option<String>,
        text: &str,
        invert: bool,
    ) -> Result<(), String> {
        self.segmenter.model_dir()?;
        let text = text.trim();
        if text.is_empty() {
            return Err("describe what to select".into());
        }
        #[cfg(feature = "sam")]
        {
            let tag = Tag::NewPrompt { photo: id, mask, op: op.to_string(), name, text: text.to_string(), invert };
            self.segment_queue(id, worker::Kind::Text(text.to_string()), tag, None)
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (id, mask, op, name, invert);
            Err("AI masks are not available in this build".into())
        }
    }

    /// Find Subject for component `comp` of mask `mask` on photo `id` (an Object without clicks):
    /// the photo's main people / animals ([`worker::Kind::Subject`]), those the camera's `focus`
    /// falls on when the file records it; when the subject is neither, the object at `point`. In
    /// background mode [`Session::segment_poll`] applies the result; otherwise it is applied
    /// before this returns.
    pub(crate) fn segment_subject_later(
        &mut self,
        id: PhotoId,
        mask: u32,
        comp: usize,
        point: Point,
        focus: Option<Point>,
        invert: Option<bool>,
    ) -> Result<(), String> {
        self.segmenter.model_dir()?;
        #[cfg(feature = "sam")]
        {
            let kind = worker::Kind::Subject { focus: focus.map(|p| (p.x as f32, p.y as f32)) };
            let request = self.segmenter.next_request;
            self.segmenter.next_request = request.wrapping_add(1);
            self.segmenter.subjects.insert((id, mask, comp), SubjectFill { request, invert, at: None });
            let tag = Tag::Subject { photo: id, mask, comp, point, request };
            if self.segmenter.background {
                return self.segment_queue(id, kind, tag, None);
            }
            let seg = self.segment_wait(id, kind, None)?;
            let mut polled = Polled::default();
            self.apply_outcome(worker::Outcome { tag, result: Ok(seg), superseded: false, notice: None }, &mut polled);
            match polled.messages.into_iter().next() {
                Some(e) => Err(e),
                None => Ok(()),
            }
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (id, mask, comp, point, focus, invert);
            Err("AI masks are not available in this build".into())
        }
    }

    /// Start a zoomed-in pass for component `comp` of mask `mask` on photo `id` (an Object or
    /// Describe selection): the photo around the selection is rendered at a higher resolution
    /// and segmented again. In background mode [`Session::segment_poll`] applies the result;
    /// otherwise it is applied before this returns. `Ok(false)` when there is nothing to
    /// refine, a pass is pending, or new Object clicks still need to be applied to this component.
    pub fn segment_detail(&mut self, id: PhotoId, mask: u32, comp: usize) -> Result<bool, String> {
        if self.segmenter.pending_clicks_at(id, mask, comp).is_some() {
            return Ok(false);
        }
        self.segmenter.model_dir()?;
        let d = self.develop_of(id).ok_or("no such photo")?;
        let shape = d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)).map(|c| c.shape.clone()).ok_or("no such mask")?;
        let (seg, prompt) = match &shape {
            // (a document with absurdly many clicks isn't run through the model)
            MaskShape::Object { hint, exclude, seg: Some(seg), .. } if !hint.is_empty() && hint.len() + exclude.len() <= MAX_CLICKS => {
                (seg.clone(), Prompt::Clicks(clicks_of(hint, exclude)))
            }
            MaskShape::Prompt { text, seg: Some(seg), .. } => (seg.clone(), Prompt::Text(text.clone())),
            _ => return Ok(false),
        };
        let p = self.catalog.photo(id).ok_or("no such photo")?;
        let (pw, ph) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
        let aspect = if d.orientation.swaps_axes() { ph / pw } else { pw / ph };
        let Some(region) = detail_region(&seg, aspect) else { return Ok(false) };
        #[cfg(feature = "sam")]
        {
            let kind = worker::Kind::Detail { prompt, region };
            let tag = Tag::Detail { photo: id, mask, comp, shape: strip_detail(shape) };
            if self.segmenter.background {
                if self.segmenter.detail_busy() {
                    return Ok(false);
                }
                self.segment_queue(id, kind, tag, Some(region))?;
            } else {
                let patch = self.segment_wait(id, kind, Some(region))?;
                let outcome = worker::Outcome { tag, result: Ok(patch), superseded: false, notice: None };
                let mut polled = Polled::default();
                self.apply_outcome(outcome, &mut polled);
            }
            Ok(true)
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (prompt, region, mask);
            Ok(false)
        }
    }

    /// After an undo, a redo or a command (a masks edit, Reset Edits, a paste): forget the Find Subject requests whose component isn't
    /// waiting at its place any more (the step removed its mask or component), so their result never fills
    /// another mask that takes the same id later, a plain Object mask included.
    pub(crate) fn forget_stale_subject_requests(&mut self) {
        #[cfg(feature = "sam")]
        {
            let waiting_at = |s: &Session, (photo, mask, comp): (PhotoId, u32, usize)| {
                s.develop_of(photo).is_some_and(|d| {
                    d.masks
                        .iter()
                        .find(|m| m.id == mask)
                        .and_then(|m| m.components.get(comp))
                        .is_some_and(|c| matches!(&c.shape, MaskShape::Object { hint, seg: None, .. } if hint.is_empty()))
                })
            };
            let stale: Vec<_> = self.segmenter.subjects.keys().copied().filter(|k| !waiting_at(self, *k)).collect();
            for k in stale {
                self.segmenter.subjects.remove(&k);
            }
        }
    }

    /// Update waiting Subject requests and pending clicks when component `comp` of mask `mask` is
    /// removed (`gone`: the whole mask was removed).
    pub(crate) fn shift_subject_requests_on_remove(&mut self, photo: PhotoId, mask: u32, comp: usize, gone: bool) {
        #[cfg(feature = "sam")]
        {
            // the removed component's own request goes (if any) and later waiting components move
            // up one; with the mask gone, all of its requests go
            // (all taken out before any goes back: moving 2 to 1 must not overwrite 1's record)
            let keys: Vec<_> = self.segmenter.subjects.keys().filter(|k| k.0 == photo && k.1 == mask && (gone || k.2 >= comp)).copied().collect();
            let moved: Vec<_> = keys.into_iter().filter_map(|k| self.segmenter.subjects.remove(&k).map(|f| (k, f))).collect();
            if !gone {
                for (k, f) in moved {
                    if k.2 > comp {
                        self.segmenter.subjects.insert((k.0, k.1, k.2 - 1), f);
                    }
                }
            }
            // (and so do the clicks on their way for them)
            self.segmenter.pending.retain(|q| !(q.photo == photo && q.mask == mask && (gone || q.comp == comp)));
            if !gone {
                for q in self.segmenter.pending.iter_mut().filter(|q| q.photo == photo && q.mask == mask && q.comp > comp) {
                    q.comp -= 1;
                }
            }
        }
        #[cfg(not(feature = "sam"))]
        let _ = (photo, mask, comp, gone);
    }

    /// Capture the current Subject requests and pending clicks for `(photo, mask)`.
    pub(crate) fn snapshot_component_requests(&self, photo: PhotoId, mask: u32) -> ComponentSnapshot {
        ComponentSnapshot {
            #[cfg(feature = "sam")]
            subjects: self.segmenter.subjects.iter().filter(|(k, _)| k.0 == photo && k.1 == mask).map(|(k, f)| (k.2, *f)).collect(),
            pending: self.segmenter.pending.iter().filter(|q| q.photo == photo && q.mask == mask).map(|q| (q.target, q.comp)).collect(),
        }
    }

    /// Pair `before` with the current request slots for `(photo, mask)` to record on an [`crate::UndoEntry`].
    pub(crate) fn component_shift_from(&self, photo: PhotoId, mask: u32, before: ComponentSnapshot) -> ComponentShift {
        let after = self.snapshot_component_requests(photo, mask);
        ComponentShift {
            photo,
            mask,
            #[cfg(feature = "sam")]
            subjects_before: before.subjects,
            #[cfg(feature = "sam")]
            subjects_after: after.subjects,
            pending_before: before.pending,
            pending_after: after.pending,
        }
    }

    /// Restore waiting Subject requests and pending click slots to `shift`'s `before` state (for
    /// undo/redo) and return its inverse. Live request state (such as a fallback point) is kept,
    /// and requests that have already finished or failed are never resurrected.
    pub(crate) fn apply_component_shift(&mut self, shift: ComponentShift) -> ComponentShift {
        #[cfg(feature = "sam")]
        {
            let keys: Vec<_> = self.segmenter.subjects.keys().filter(|k| k.0 == shift.photo && k.1 == shift.mask).copied().collect();
            let mut live = std::collections::HashMap::new();
            for k in keys {
                if let Some(f) = self.segmenter.subjects.remove(&k) {
                    live.insert(f.request, f);
                }
            }
            for &(comp, saved) in &shift.subjects_before {
                if self.segmenter.finished_subjects.contains(&saved.request) {
                    continue;
                }
                let fill = live.remove(&saved.request).unwrap_or(saved);
                self.segmenter.subjects.insert((shift.photo, shift.mask, comp), fill);
            }
        }
        for &(target, comp) in &shift.pending_before {
            if let Some(q) = self.segmenter.pending.iter_mut().find(|q| q.photo == shift.photo && q.mask == shift.mask && q.target == target) {
                q.comp = comp;
            }
        }
        shift.reversed()
    }

    /// Update waiting Subject requests and pending clicks when a component is inserted at `at`
    /// inside mask `mask` (for example duplicating component `at - 1`).
    pub(crate) fn shift_subject_requests_on_insert(&mut self, photo: PhotoId, mask: u32, at: usize) {
        #[cfg(feature = "sam")]
        {
            // (all taken out before any goes back: moving 1 to 2 must not overwrite 2's record)
            let keys: Vec<_> = self.segmenter.subjects.keys().filter(|k| k.0 == photo && k.1 == mask && k.2 >= at).copied().collect();
            let moved: Vec<_> = keys.into_iter().filter_map(|k| self.segmenter.subjects.remove(&k).map(|f| (k, f))).collect();
            for (k, f) in moved {
                self.segmenter.subjects.insert((k.0, k.1, k.2 + 1), f);
            }
            for q in self.segmenter.pending.iter_mut().filter(|q| q.photo == photo && q.mask == mask && q.comp >= at) {
                q.comp += 1;
            }
        }
        #[cfg(not(feature = "sam"))]
        let _ = (photo, mask, at);
    }

    /// A Subject / Background tile's component still waiting for its selection after its request
    /// failed: removed (with its mask when it was the only component), so nothing half-made stays.
    /// The other waiting requests of the mask move with their components. Lens Blur's Find Subject
    /// (`fill.invert` `None`) keeps its waiting mask, as before; and so does a request waited for in
    /// the foreground, whose caller undoes the whole mask or component itself.
    #[cfg(feature = "sam")]
    fn drop_waiting(&mut self, (photo, mask, comp): (PhotoId, u32, usize), fill: SubjectFill, polled: &mut Polled) {
        if fill.invert.is_none() || !self.segmenter.background {
            return;
        }
        let Some(d) = self.develop_of(photo) else { return };
        let mut d = (*d).clone();
        let Some(i) = d.masks.iter().position(|m| m.id == mask) else { return };
        let waiting = |c: &lightcraft_develop::MaskComponent| matches!(&c.shape, MaskShape::Object { hint, seg: None, .. } if hint.is_empty());
        if !d.masks[i].components.get(comp).is_some_and(waiting) {
            return;
        }
        d.masks[i].components.remove(comp);
        let gone = d.masks[i].components.is_empty();
        if gone {
            d.masks.remove(i);
            if self.active_mask == Some(mask) {
                self.active_mask = None;
            }
        }
        // not an undo step of its own (the failed tile leaves nothing to undo or redo): what the
        // commit sets aside, the redo history and the oldest undo step, goes back
        // (Auto Sync can carry the removal to the other selected photos, whose masks then change with no step to go back to)
        let receivers: Vec<_> = self.selection.ids.iter().filter(|x| **x != photo).filter_map(|x| self.develop_of(*x).map(|d| (*x, d))).collect();
        let before = self.before_step();
        let done = self.set_develop_of_masks(photo, d, "Subject");
        if self.committed_step(&before).is_some() {
            self.undo.pop();
        }
        drop(self.undo.splice(..0, before.oldest));
        self.restore_redo(before.redo);
        // the steps of a photo whose masks changed that way no longer go back to the masks it shows: they edit none in place
        for (receiver, was) in receivers {
            if self.develop_of(receiver).is_some_and(|now| now.masks != was.masks) {
                crate::forget_mask_marks(&mut self.undo, Some(receiver));
                crate::forget_mask_marks(&mut self.redo, Some(receiver));
            }
        }
        match done {
            Ok(()) => polled.changed = true,
            Err(e) => return polled.messages.push(e.to_string()),
        }
        self.shift_subject_requests_on_remove(photo, mask, comp, gone);
    }

    /// Apply finished background requests (to masks that haven't changed since) and collect
    /// their messages. Cheap when nothing is pending: call it every frame.
    pub fn segment_poll(&mut self) -> Polled {
        #[cfg_attr(not(feature = "sam"), allow(unused_mut))]
        let mut polled = Polled { messages: std::mem::take(&mut self.segmenter.messages), ..Default::default() };
        #[cfg(feature = "sam")]
        {
            // (before draining: a worker that is idle now has sent everything)
            let idle = self.segmenter.worker.pending() == 0;
            let generation = self.library_generation();
            let mut done = std::mem::take(&mut self.segmenter.deferred);
            done.extend(self.segmenter.results.1.try_iter().map(|outcome| (generation, outcome)));
            for (library, outcome) in done {
                if library != generation || outcome.superseded {
                    continue;
                }
                let photo = match &outcome.tag {
                    Tag::Clicks { photo, .. } | Tag::NewPrompt { photo, .. } | Tag::Subject { photo, .. } | Tag::Detail { photo, .. } => Some(*photo),
                    Tag::Wait | Tag::Prepare => None,
                };
                if self.interaction.as_ref().is_some_and(|interaction| Some(interaction.photo) == photo) {
                    // Apply against the settings after release or Escape, with the regular stale-request checks.
                    self.segmenter.deferred.push((library, outcome));
                } else {
                    self.apply_outcome(outcome, &mut polled);
                }
            }
            // clicks whose request was lost (the worker restarted) aren't pending forever (but not
            // clicks a result just queued, the fallback of a Subject: the worker is busy again)
            // (a paste waiting on its own reply is not one of these clicks' replies)
            if idle && self.segmenter.worker.pending() == 0 && self.segmenter.deferred.is_empty() {
                self.segmenter.pending.clear();
            }
            self.poll_mask_paste(&mut polled);
            // (only now: a later outcome of this poll can have removed the mask again)
            let added = std::mem::take(&mut polled.added_past_limit);
            polled.past_limit = added.into_iter().any(|(photo, mask)| self.masks_past_limit(photo).contains(&mask));
        }
        polled
    }

    #[cfg(feature = "sam")]
    fn apply_outcome(&mut self, o: worker::Outcome, polled: &mut Polled) {
        if o.superseded {
            return;
        }
        polled.messages.extend(o.notice);
        match o.tag {
            Tag::Wait => {}
            Tag::Prepare => {
                if let Err(e) = o.result {
                    polled.messages.push(e);
                }
            }
            Tag::Clicks { photo, mask, comp: sent_as, target, hint, exclude } => {
                let same = |q: &PendingClicks| {
                    (q.photo, q.mask, q.sent_as, q.target) == (photo, mask, sent_as, target) && q.hint == hint && q.exclude == exclude
                };
                let Some(at) = self.segmenter.pending.iter().position(same) else {
                    return; // newer clicks are on their way
                };
                let latest = self.segmenter.pending.remove(at);
                // (where the component is now: an earlier one may have gone since)
                let comp = latest.comp;
                // (Find Subject's object at the point: the waiting Subject / Background's fill)
                let fill = self.segmenter.subjects.remove(&(photo, mask, comp));
                if let Some(f) = fill {
                    self.segmenter.finished_subjects.insert(f.request);
                }
                let seg = match o.result {
                    Ok(Some(seg)) => seg,
                    Ok(None) => {
                        return fill.into_iter().for_each(|f| {
                            self.drop_waiting((photo, mask, comp), f, polled);
                            if f.invert.is_some() {
                                polled.messages.push("Nothing was found to select in this photo.".into());
                            }
                        });
                    }
                    Err(e) => {
                        fill.into_iter().for_each(|f| self.drop_waiting((photo, mask, comp), f, polled));
                        return polled.messages.push(e);
                    }
                };
                let Some(d) = self.develop_of(photo) else { return };
                let mut d = (*d).clone();
                let Some(c) = d.masks.iter_mut().find(|m| m.id == mask).and_then(|m| m.components.get_mut(comp)) else { return };
                let MaskShape::Object { edge, .. } = c.shape else { return };
                // (a Subject / Background tile's object at the point is stored as its subject, so the
                // Masks list and the effect memory read it as Subject / Background)
                let as_subject = fill.is_some_and(|f| {
                    f.invert.is_some() && f.at == latest.hint.first().copied() && latest.hint.len() == 1 && latest.exclude.is_empty()
                });
                c.shape = if as_subject {
                    MaskShape::Prompt { text: SUBJECT_PROMPT.to_string(), seg: Some(seg), detail: vec![], edge }
                } else {
                    MaskShape::Object { hint: latest.hint, exclude: latest.exclude, seg: Some(seg), detail: vec![], edge }
                };
                if let Some(invert) = fill.and_then(|f| f.invert) {
                    c.invert = invert;
                }
                match self.set_develop_of_masks(photo, d, "Object Mask") {
                    Ok(()) => {
                        polled.changed = true;
                        // (a Subject's selection is not refined by a zoomed-in pass, which would ask for people again)
                        polled.refine = (!as_subject).then_some(mask);
                    }
                    Err(e) => polled.messages.push(e.to_string()),
                }
            }
            Tag::NewPrompt { photo, mask, op, name, text, invert } => {
                let seg = match o.result {
                    Ok(Some(seg)) => seg,
                    Ok(None) => return polled.messages.push(format!("Nothing matching “{text}” was found in this photo.")),
                    Err(e) => return polled.messages.push(e),
                };
                if self.active() != Some(photo) {
                    return polled.messages.push(format!("The photo changed before “{text}” was found; try again."));
                }
                let Ok(seg) = serde_json::to_value(seg) else { return };
                let mut p = serde_json::json!({"kind": "prompt", "text": text, "seg": seg, "invert": invert});
                if let Some(n) = name {
                    p["name"] = serde_json::json!(n);
                }
                let left_out = self.masks_past_limit(photo).len();
                let r = match mask {
                    None => self.execute("mask.add", &p),
                    Some(m) => {
                        if !self.develop_of(photo).is_some_and(|d| d.masks.iter().any(|x| x.id == m)) {
                            return polled.messages.push("The mask was removed before the selection was found.".into());
                        }
                        self.active_mask = Some(m);
                        p["op"] = serde_json::json!(op);
                        self.execute("mask.addComponent", &p)
                    }
                };
                match r {
                    Ok(_) => {
                        polled.changed = true;
                        polled.refine = self.active_mask;
                        if let Some(id) = self.active_mask.filter(|_| self.masks_past_limit(photo).len() > left_out) {
                            polled.added_past_limit.push((photo, id));
                        }
                    }
                    Err(e) => polled.messages.push(e.to_string()),
                }
            }
            Tag::Subject { photo, point, request, .. } => {
                // only the latest request for its component: not one for a mask removed or
                // replaced (an undo, then a new one with the same id) meanwhile. The record, not the
                // tag, says where the component is now: removing an earlier one moves it up.
                let Some((slot, fill)) = self.segmenter.subjects.iter().find(|(k, f)| k.0 == photo && f.request == request).map(|(k, f)| (*k, *f))
                else {
                    return;
                };
                let (_, mask, comp) = slot;
                let found = match o.result {
                    Ok(found) => found,
                    Err(e) => {
                        self.segmenter.subjects.remove(&slot);
                        self.segmenter.finished_subjects.insert(fill.request);
                        self.drop_waiting(slot, fill, polled);
                        return polled.messages.push(e);
                    }
                };
                // (the request is over whichever way it goes from here: its record goes with it)
                let Some(d) = self.develop_of(photo) else {
                    self.segmenter.subjects.remove(&slot);
                    self.segmenter.finished_subjects.insert(fill.request);
                    return;
                };
                let mut d = (*d).clone();
                let Some(c) = d.masks.iter_mut().find(|m| m.id == mask).and_then(|m| m.components.get_mut(comp)) else {
                    self.segmenter.subjects.remove(&slot);
                    self.segmenter.finished_subjects.insert(fill.request);
                    return;
                };
                // still the Object waiting for it (not clicked or replaced meanwhile)
                let MaskShape::Object { hint, seg: None, edge, .. } = &c.shape else {
                    self.segmenter.subjects.remove(&slot);
                    self.segmenter.finished_subjects.insert(fill.request);
                    return;
                };
                if !hint.is_empty() {
                    self.segmenter.subjects.remove(&slot);
                    self.segmenter.finished_subjects.insert(fill.request);
                    return;
                }
                let edge = *edge;
                let seg = match found {
                    Some(seg) => seg,
                    // neither a person nor an animal: the object at the point (the fill stays
                    // for the clicks' result, which inverts Background)
                    None if self.segmenter.background => {
                        match self.segment_clicks_later(photo, mask, comp, vec![point], Vec::new()) {
                            Ok(()) => {
                                if let Some(f) = self.segmenter.subjects.get_mut(&slot) {
                                    f.at = Some(point);
                                }
                            }
                            Err(e) => {
                                self.segmenter.subjects.remove(&slot);
                                self.segmenter.finished_subjects.insert(fill.request);
                                self.drop_waiting(slot, fill, polled);
                                polled.messages.push(e);
                            }
                        }
                        return;
                    }
                    None => {
                        self.segmenter.subjects.remove(&slot);
                        self.segmenter.finished_subjects.insert(fill.request);
                        match self.segment_clicks(photo, &clicks_of(&[point], &[])) {
                            Ok(seg) => {
                                c.shape = if fill.invert.is_some() {
                                    MaskShape::Prompt { text: SUBJECT_PROMPT.to_string(), seg: Some(seg), detail: Vec::new(), edge }
                                } else {
                                    MaskShape::Object { hint: vec![point], exclude: Vec::new(), seg: Some(seg), detail: Vec::new(), edge }
                                };
                                c.invert = fill.invert.unwrap_or(c.invert);
                            }
                            Err(e) => {
                                self.drop_waiting(slot, fill, polled);
                                return polled.messages.push(e);
                            }
                        }
                        if let Err(e) = self.set_develop_of_masks(photo, d, "Find Subject") {
                            polled.messages.push(e.to_string());
                        } else {
                            polled.changed = true;
                        }
                        return;
                    }
                };
                self.segmenter.subjects.remove(&slot);
                self.segmenter.finished_subjects.insert(fill.request);
                let text = SUBJECT_PROMPT.to_string();
                c.shape = MaskShape::Prompt { text, seg: Some(seg), detail: Vec::new(), edge };
                c.invert = fill.invert.unwrap_or(c.invert);
                match self.set_develop_of_masks(photo, d, "Find Subject") {
                    Ok(()) => polled.changed = true,
                    Err(e) => polled.messages.push(e.to_string()),
                }
            }
            Tag::Detail { photo, mask, comp, shape } => {
                let patch = match o.result {
                    Ok(Some(p)) => p,
                    Ok(None) => return,
                    Err(e) => return log::warn!("SAM 3 detail pass: {e}"),
                };
                let Some(d) = self.develop_of(photo) else { return };
                let mut d = (*d).clone();
                let Some(c) = d.masks.iter_mut().find(|m| m.id == mask).and_then(|m| m.components.get_mut(comp)) else { return };
                if strip_detail(c.shape.clone()) != shape {
                    return; // clicked again meanwhile: a newer pass will follow
                }
                match &mut c.shape {
                    MaskShape::Object { detail, .. } | MaskShape::Prompt { detail, .. } => *detail = vec![patch],
                    _ => return,
                }
                match self.set_develop_of_masks(photo, d, "AI Mask Detail") {
                    Ok(()) => polled.changed = true,
                    Err(e) => log::warn!("AI mask detail: {e}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "sam")]
    #[test]
    fn completed_sky_requests_keep_the_component_operation_and_do_not_make_empty_masks() {
        use serde_json::json;
        let mut s = Session::with_demo();
        let photo = s.active().unwrap();
        let seg = seg_box(4, 0, 0, 4, 2);
        let tag = |mask, op: &str, invert| Tag::NewPrompt { photo, mask, op: op.into(), name: Some("Sky".into()), text: "sky".into(), invert };
        let mut polled = Polled::default();
        s.apply_outcome(worker::Outcome { tag: tag(None, "add", false), result: Ok(None), superseded: false, notice: None }, &mut polled);
        assert!(s.develop_of(photo).unwrap().masks.is_empty());
        assert!(polled.messages.iter().any(|m| m.contains("Nothing matching")));
        s.begin_interaction("Exposure").unwrap();
        s.segmenter
            .results
            .0
            .send(worker::Outcome { tag: tag(None, "add", false), result: Ok(Some(seg.clone())), superseded: false, notice: None })
            .unwrap();
        assert!(!s.segment_poll().changed);
        assert!(s.develop_of(photo).unwrap().masks.is_empty());
        assert!(s.segmenter.busy(), "Describe is still waiting to apply its selection");
        assert!(!s.segmenter.detail_busy());
        s.cancel_interaction().unwrap();
        let mut polled = s.segment_poll();
        assert!(polled.changed);
        assert!(!s.segmenter.busy());
        let d = s.develop_of(photo).unwrap();
        assert_eq!(d.masks[0].name, "Sky");
        assert!(matches!(&d.masks[0].components[0].shape, MaskShape::Prompt { text, seg: Some(stored), .. } if text == "sky" && stored == &seg));
        for op in ["add", "subtract", "intersect"] {
            s.apply_outcome(
                worker::Outcome { tag: tag(Some(1), op, true), result: Ok(Some(seg.clone())), superseded: false, notice: None },
                &mut polled,
            );
            let d = s.develop_of(photo).unwrap();
            let c = d.masks[0].components.last().unwrap();
            assert_eq!(serde_json::to_value(c.op).unwrap(), json!(op));
            assert!(c.invert);
            assert!(matches!(&c.shape, MaskShape::Prompt { text, seg: Some(_), .. } if text == "sky"));
        }
    }

    #[cfg(feature = "sam")]
    #[test]
    fn a_worker_notice_reaches_the_user_with_the_result() {
        // the job after which the model runs on the CPU (the GPU failed) says so
        let mut s = Session::with_demo();
        let notice = Some(worker::GPU_FAILED.to_string());
        s.segmenter.results.0.send(worker::Outcome { tag: Tag::Prepare, result: Ok(None), superseded: false, notice }).unwrap();
        let polled = s.segment_poll();
        assert_eq!(polled.messages, vec![worker::GPU_FAILED.to_string()]);
        assert!(s.segment_poll().messages.is_empty(), "once");
    }

    /// A folder that looks like an installed model (it can't load: inference fails).
    #[cfg(feature = "sam")]
    fn looks_installed(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lc-sam3-subject-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("model.safetensors"), b"\x10\x00\x00\x00\x00\x00\x00\x00{not json at all}").unwrap();
        std::fs::write(d.join("vocab.json"), b"{}").unwrap();
        std::fs::write(d.join("merges.txt"), b"#version: 0.2\n").unwrap();
        d
    }

    /// With SAM 3, Subject and Background are an Object waiting for Find Subject's selection;
    /// Background is the same selection inverted, a component of a mask too. The people / animals
    /// found fill it as a Describe selection, the inversion kept.
    #[cfg(feature = "sam")]
    #[test]
    fn subject_and_background_wait_for_find_subject_and_background_is_inverted() {
        use lightcraft_develop::MaskOp;
        let dir = looks_installed("bg");
        for (kind, invert) in [("subject", false), ("background", true)] {
            let mut s = Session::with_demo();
            s.segmenter.background = true;
            s.segmenter.dir = Some(dir.clone());
            let id = s.active().unwrap();
            let r = s.execute("mask.add", &serde_json::json!({"kind": kind})).unwrap();
            assert_eq!(r["pending"], true, "{kind}: {r}");
            assert!(r.get("legacySubject").is_none());
            assert_eq!(r["subject"], "photo", "the demo photo records no focus point");
            let d = s.develop_of(id).unwrap();
            let (mask, c) = (d.masks[0].id, &d.masks[0].components[0]);
            assert!(matches!(&c.shape, MaskShape::Object { hint, seg: None, .. } if hint.is_empty()), "{kind}: {:?}", c.shape);
            // the people / animals found (the worker's own result, failing on this model, is a message)
            let point = Point::new(0.5, 0.5);
            // a newer request for the component: the worker's own (failing) result is now stale
            let fill = s.segmenter.subjects.get(&(id, mask, 0)).copied().expect("the request is recorded");
            assert_eq!(fill.invert, Some(invert), "{kind}: inverted once filled");
            assert!(!c.invert, "{kind}: not while it waits, so it selects nothing meanwhile");
            s.segmenter.subjects.insert((id, mask, 0), SubjectFill { request: 999, invert: Some(invert), at: None });
            let tag = Tag::Subject { photo: id, mask, comp: 0, point, request: 999 };
            let found = seg_box(20, 5, 5, 15, 15);
            s.segmenter.results.0.send(worker::Outcome { tag, result: Ok(Some(found.clone())), superseded: false, notice: None }).unwrap();
            let start = std::time::Instant::now();
            loop {
                let _ = s.segment_poll();
                let c = s.develop_of(id).unwrap().masks[0].components[0].clone();
                if let MaskShape::Prompt { text, seg: Some(seg), .. } = &c.shape {
                    assert_eq!(text, SUBJECT_PROMPT);
                    assert_eq!(seg, &found);
                    assert_eq!(c.invert, invert, "{kind}: the inversion is kept");
                    break;
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(30), "{kind}: never filled");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            // as a component: Subtract ▸ Background
            let r = s.execute("mask.addComponent", &serde_json::json!({"kind": kind, "op": "subtract"})).unwrap();
            assert_eq!(r["pending"], true);
            let d = s.develop_of(id).unwrap();
            let c = d.masks[0].components.last().unwrap();
            assert_eq!((c.op, c.invert), (MaskOp::Subtract, false), "{kind}: inverted only once filled");
            assert!(matches!(&c.shape, MaskShape::Object { hint, .. } if hint.is_empty()));
        }
        // No person or animal: the object at the point is asked for, and the clicks that asks for
        // stay pending (an idle worker at the poll doesn't lose them) for each waiting component,
        // so two fallbacks in flight both get their result; one that fails removes its component
        // and says so.
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        s.segmenter.dir = Some(dir.clone());
        let id = s.active().unwrap();
        s.execute("mask.add", &serde_json::json!({"kind": "subject"})).unwrap();
        let mask = s.develop_of(id).unwrap().masks[0].id;
        s.execute("mask.addComponent", &serde_json::json!({"kind": "background", "op": "subtract"})).unwrap();
        let point = Point::new(0.5, 0.5);
        // (newer requests: the worker's own failing results are stale)
        for (comp, request) in [(0, 998), (1, 999)] {
            let invert = Some(comp == 1);
            s.segmenter.subjects.insert((id, mask, comp), SubjectFill { request, invert, at: None });
        }
        for (comp, request) in [(0, 998), (1, 999)] {
            let tag = Tag::Subject { photo: id, mask, comp, point, request };
            s.segmenter.results.0.send(worker::Outcome { tag, result: Ok(None), superseded: false, notice: None }).unwrap();
        }
        let _ = s.segment_poll();
        for comp in [0, 1] {
            assert!(s.segmenter.pending_clicks_at(id, mask, comp).is_some(), "component {comp}: its clicks are pending");
            assert_eq!(s.segmenter.subjects.get(&(id, mask, comp)).map(|f| f.at), Some(Some(point)));
        }
        // the model can't run: both fail, each removes its component, and the user is told
        let start = std::time::Instant::now();
        let mut messages = Vec::new();
        while !s.develop_of(id).unwrap().masks.is_empty() {
            messages.extend(s.segment_poll().messages);
            assert!(start.elapsed() < std::time::Duration::from_secs(30), "never settled: {messages:?}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(messages.len() >= 2, "{messages:?}");
        assert!(s.segmenter.subjects.is_empty() && s.segmenter.pending_clicks().is_none());
        reset_forgets_a_waiting_subject(&mut s, id);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Reset Edits removes a waiting Subject mask: its request goes with it, so a plain Object mask
    /// that takes the freed id isn't filled by it.
    #[cfg(feature = "sam")]
    fn reset_forgets_a_waiting_subject(s: &mut Session, id: PhotoId) {
        s.execute("mask.add", &serde_json::json!({"kind": "subject"})).unwrap();
        assert_eq!(s.segmenter.subjects.len(), 1);
        s.execute("develop.reset", &serde_json::json!({})).unwrap();
        assert!(s.develop_of(id).unwrap().masks.is_empty(), "the reset removed the mask");
        assert!(s.segmenter.subjects.is_empty(), "its request is forgotten");
    }

    #[cfg(feature = "sam")]
    #[test]
    fn subject_and_detail_results_survive_releasing_or_cancelling_a_mask_mixer_preview() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp, Mixer};
        use serde_json::json;

        fn a_deferred_object_click_keeps_detail_refinement_waiting_for_the_new_selection() {
            let mut s = Session::with_demo();
            let photo = s.active().unwrap();
            let first = Point::new(0.5, 0.5);
            let old_seg = seg_box(20, 5, 5, 15, 15);
            s.execute("mask.add", &json!({"kind": "object", "points": [[first.x, first.y]], "seg": old_seg})).unwrap();
            let mask = s.active_mask.unwrap();
            let hint = vec![first, Point::new(0.6, 0.6)];
            let new_seg = seg_box(20, 5, 5, 18, 18);
            s.begin_interaction("Exposure").unwrap();
            s.segmenter.pending.push(PendingClicks { photo, mask, comp: 0, hint: hint.clone(), exclude: vec![], sent_as: 0 });
            let tag = Tag::Clicks { photo, mask, comp: 0, hint: hint.clone(), exclude: vec![] };
            s.segmenter.results.0.send(worker::Outcome { tag, result: Ok(Some(new_seg.clone())), superseded: false, notice: None }).unwrap();

            let polled = s.segment_poll();
            assert!(!polled.changed && polled.refine.is_none());
            assert_eq!(s.segmenter.worker.pending(), 0);
            assert!(s.segmenter.busy(), "the app's refinement timer must still wait even after the worker finished");
            assert!(!s.segment_detail(photo, mask, 0).unwrap());
            assert_eq!(s.execute("mask.refineDetail", &json!({"id": mask, "component": 0})).unwrap()["started"], false);
            let before = s.develop_of(photo).unwrap();
            assert!(matches!(&before.masks[0].components[0].shape, MaskShape::Object { seg: Some(seg), .. } if seg == &old_seg));

            s.end_interaction().unwrap();
            let applied = s.segment_poll();
            assert!(applied.changed);
            assert_eq!(applied.refine, Some(mask));
            assert!(!s.segmenter.busy());
            let after = s.develop_of(photo).unwrap();
            assert!(matches!(&after.masks[0].components[0].shape, MaskShape::Object { hint: applied, seg: Some(seg), .. }
                if applied == &hint && seg == &new_seg));
        }

        for commit in [true, false] {
            let mut s = Session::with_demo();
            let photo = s.active().unwrap();
            let point = Point::new(0.5, 0.5);
            let selection = seg_box(20, 5, 5, 15, 15);
            let object = |hint, seg| MaskShape::Object { hint, exclude: vec![], seg, detail: vec![], edge: 0.0 };
            let detail_shape = object(vec![point], Some(selection.clone()));
            let component = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
            let mut settings = (*s.develop_of(photo).unwrap()).clone();
            settings.masks.push(Mask {
                id: 1,
                components: vec![component(object(vec![], None)), component(detail_shape.clone())],
                ..Default::default()
            });
            s.set_develop(photo, settings, "Add mask").unwrap();
            s.segmenter.subjects.insert((photo, 1, 0), SubjectFill { request: 1, invert: Some(false), at: None });
            let patch = seg_box(20, 6, 6, 14, 14);
            let undo = s.undo.len();
            s.begin_interaction("Color Mixer").unwrap();
            let mut mixer = Mixer::default();
            mixer.orange.sat = 40.0;
            s.execute("mask.setColorSection", &json!({"id": 1, "section": "mixer", "value": mixer, "interaction": s.interaction_serial()})).unwrap();

            for (tag, seg, selection_pending) in [
                (Tag::Detail { photo, mask: 1, comp: 1, shape: detail_shape }, patch.clone(), false),
                (Tag::Subject { photo, mask: 1, comp: 0, point, request: 1 }, selection.clone(), true),
            ] {
                s.segmenter.results.0.send(worker::Outcome { tag, result: Ok(Some(seg)), superseded: false, notice: None }).unwrap();
                assert!(!s.segment_poll().changed);
                assert_eq!(s.segmenter.busy(), selection_pending);
            }
            assert!(s.segmenter.detail_busy(), "a completed detail pass is still waiting to be applied");
            assert_eq!(s.undo.len(), undo);
            assert_eq!(s.develop_of(photo).unwrap().masks[0].mixer, mixer);

            if commit {
                s.end_interaction().unwrap();
            } else {
                s.cancel_interaction().unwrap();
            }
            assert_eq!(s.undo.len(), undo + usize::from(commit));
            assert!(s.segment_poll().changed);
            assert!(!s.segmenter.busy() && !s.segmenter.detail_busy());
            let d = s.develop_of(photo).unwrap();
            assert!(matches!(&d.masks[0].components[0].shape, MaskShape::Prompt { seg: Some(seg), .. } if seg == &selection));
            assert!(matches!(&d.masks[0].components[1].shape, MaskShape::Object { detail, .. } if detail == &[patch]));
            assert_eq!(d.masks[0].mixer, if commit { mixer } else { Mixer::default() });
        }
        a_deferred_object_click_keeps_detail_refinement_waiting_for_the_new_selection();
    }

    /// A Subject result for a request that isn't the component's latest (its mask undone and a new
    /// one made with the same id) is dropped; a failed request removes the waiting component, and
    /// its mask when that was the only one; Lens Blur's Find Subject keeps its waiting mask.
    #[cfg(feature = "sam")]
    #[test]
    fn stale_subject_results_are_dropped_and_failures_leave_nothing_half_made() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        // (the app's background worker: the foreground's caller cleans up itself)
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.masks.push(Mask {
            id: 5,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: waiting() }],
            ..Default::default()
        });
        s.set_develop(id, d, "test").unwrap();
        let point = Point::new(0.5, 0.5);
        let send = |s: &mut Session, request, result| {
            let tag = Tag::Subject { photo: id, mask: 5, comp: 0, point, request };
            s.segmenter.results.0.send(worker::Outcome { tag, result, superseded: false, notice: None }).unwrap();
            s.segment_poll()
        };
        // the latest request is 2: request 1's result is stale
        s.segmenter.subjects.insert((id, 5, 0), SubjectFill { request: 2, invert: Some(true), at: None });
        assert!(!send(&mut s, 1, Ok(Some(seg_box(20, 5, 5, 15, 15)))).changed, "a stale result is dropped");
        assert_eq!(s.develop_of(id).unwrap().masks[0].components[0].shape, waiting());
        // the latest one fails: the waiting component goes, with its mask, and not as a step of its own
        let (undo, redo) = (s.undo.len(), s.redo.len());
        let polled = send(&mut s, 2, Err("boom".into()));
        assert_eq!(polled.messages, vec!["boom".to_string()]);
        assert!(s.develop_of(id).unwrap().masks.is_empty(), "no half-made mask stays");
        assert!(s.segmenter.subjects.is_empty());
        assert_eq!((s.undo.len(), s.redo.len()), (undo, redo), "the removal is no undo step and keeps the redo history");
        // Lens Blur's Find Subject (no fill inversion) keeps its waiting mask on failure, as before
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.masks.push(Mask {
            id: 5,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: waiting() }],
            ..Default::default()
        });
        s.set_develop(id, d, "test").unwrap();
        s.segmenter.subjects.insert((id, 5, 0), SubjectFill { request: 3, invert: None, at: None });
        send(&mut s, 3, Err("boom".into()));
        assert_eq!(s.develop_of(id).unwrap().masks[0].components[0].shape, waiting());
    }

    /// Two Background components of one mask wait; the first one's request fails and its component
    /// goes: the second, moved up, still gets its own selection, inverted.
    #[cfg(feature = "sam")]
    #[test]
    fn a_failed_subject_before_another_moves_the_other_request_with_its_component() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let comp = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        let brush = MaskShape::Brush { strokes: vec![] };
        d.masks.push(Mask { id: 4, components: vec![comp(brush.clone()), comp(waiting()), comp(waiting()), comp(waiting())], ..Default::default() });
        s.set_develop(id, d, "test").unwrap();
        s.segmenter.subjects.insert((id, 4, 1), SubjectFill { request: 10, invert: Some(true), at: None });
        s.segmenter.subjects.insert((id, 4, 2), SubjectFill { request: 11, invert: Some(true), at: None });
        // (Subject, not inverted: tells the two survivors apart)
        s.segmenter.subjects.insert((id, 4, 3), SubjectFill { request: 12, invert: Some(false), at: None });
        let point = Point::new(0.5, 0.5);
        let send = |s: &mut Session, comp, request, result| {
            let tag = Tag::Subject { photo: id, mask: 4, comp, point, request };
            s.segmenter.results.0.send(worker::Outcome { tag, result, superseded: false, notice: None }).unwrap();
            s.segment_poll()
        };
        send(&mut s, 1, 10, Err("boom".into()));
        assert_eq!(s.develop_of(id).unwrap().masks[0].components.len(), 3, "the failed one went");
        // both survivors moved up with their own records (neither overwrote the other)
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)).map(|f| f.request), Some(11));
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(12));
        let (a, b) = (seg_box(20, 5, 5, 15, 15), seg_box(20, 0, 0, 6, 6));
        assert!(send(&mut s, 2, 11, Ok(Some(a.clone()))).changed);
        assert!(send(&mut s, 3, 12, Ok(Some(b.clone()))).changed);
        let d = s.develop_of(id).unwrap();
        assert_eq!(d.masks[0].components[0].shape, brush, "the brush is untouched");
        let (c1, c2) = (&d.masks[0].components[1], &d.masks[0].components[2]);
        assert!(matches!(&c1.shape, MaskShape::Prompt { seg: Some(seg), .. } if seg == &a), "{:?}", c1.shape);
        assert!(c1.invert, "its own Background inversion");
        assert!(matches!(&c2.shape, MaskShape::Prompt { seg: Some(seg), .. } if seg == &b), "{:?}", c2.shape);
        assert!(!c2.invert, "its own Subject, not inverted");
        assert!(s.segmenter.subjects.is_empty());
        // The removal of a failed Subject tile reaches the other selected photos through Auto Sync, and leaves no step of
        // its own to take back there: their older steps edit no masks in place any more.
        {
            use lightcraft_develop::{Mask, MaskComponent, MaskOp};
            use serde_json::json;
            let mut s = Session::with_demo();
            s.segmenter.background = true;
            let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
            let (a, b) = (lightcraft_catalog::PhotoId(ids[0]), lightcraft_catalog::PhotoId(ids[1]));
            let range = |x: f64| MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::ColorRange { samples: vec![[x, 0.1, 0.1]], refine: 50.0 },
            };
            let waiting = MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 },
            };
            // B has a range of its own and a step that changed its samples, taken back: the redo step edits B's masks in place
            s.execute("library.select", &json!({"ids": [ids[1]], "active": ids[1]})).unwrap();
            s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
            s.execute("mask.sampleColor", &json!({"x": 0.05, "y": 0.05})).unwrap();
            s.execute("edit.undo", &json!({})).unwrap();
            assert!(s.undo.last().unwrap().edits_masks_in_place(b) && s.redo.last().unwrap().edits_masks_in_place(b));
            // A waits for a Subject selection
            let mut d = (*s.develop_of(a).unwrap()).clone();
            d.masks.push(Mask { id: 1, components: vec![range(0.4), waiting], ..Default::default() });
            s.set_develop(a, d, "test").unwrap();
            s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
            s.execute("develop.autoSync", &json!({"on": true})).unwrap();
            let (masks, undo, redo) = (s.develop_of(b).unwrap().masks.clone(), s.undo.len(), s.redo.len());
            s.drop_waiting((a, 1, 1), SubjectFill { request: 1, invert: Some(true), at: None }, &mut Polled::default());
            assert_ne!(s.develop_of(b).unwrap().masks, masks, "Auto Sync carried the removal to B");
            assert_eq!((s.undo.len(), s.redo.len()), (undo, redo), "no step of its own");
            assert!(s.undo.iter().chain(&s.redo).all(|e| !e.edits_masks_in_place(b)), "B's steps");
        }
    }

    /// Issue #6865: duplicating or deleting another component shifts waiting Subject requests and
    /// pending clicks with their components; deleting a waiting component drops its own record
    /// instead of passing it to the component that takes its place.
    #[cfg(feature = "sam")]
    #[test]
    fn deleting_or_duplicating_a_component_moves_waiting_subject_requests() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let comp = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        let brush = MaskShape::Brush { strokes: vec![] };
        d.masks.push(Mask { id: 4, components: vec![comp(brush), comp(waiting()), comp(waiting())], ..Default::default() });
        s.set_develop(id, d, "test").unwrap();
        s.segmenter.subjects.insert((id, 4, 1), SubjectFill { request: 10, invert: Some(true), at: None });
        s.segmenter.subjects.insert((id, 4, 2), SubjectFill { request: 11, invert: Some(false), at: None });
        s.segmenter.pending.push(PendingClicks { photo: id, mask: 4, comp: 1, hint: vec![], exclude: vec![], sent_as: 1, target: 101 });
        s.segmenter.pending.push(PendingClicks { photo: id, mask: 4, comp: 2, hint: vec![], exclude: vec![], sent_as: 2, target: 102 });

        let pending_comp = |s: &Session, sent_as: usize| s.segmenter.pending.iter().find(|q| q.sent_as == sent_as).map(|q| q.comp);

        // Duplicate brush at 0 -> waiting components move from (1, 2) to (2, 3).
        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 0, "action": "duplicate"})).unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)), None);
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(10));
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 3)).map(|f| f.request), Some(11));
        assert_eq!((pending_comp(&s, 1), pending_comp(&s, 2)), (Some(2), Some(3)));

        // Delete brush at 0 -> waiting components move back from (2, 3) to (1, 2).
        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 0, "action": "delete"})).unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)).map(|f| f.request), Some(10));
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(11));
        assert_eq!((pending_comp(&s, 1), pending_comp(&s, 2)), (Some(1), Some(2)));

        // Delete waiting component at 1 -> request 10 is dropped; request 11 moves to 1.
        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 1, "action": "delete"})).unwrap();
        assert_eq!(s.segmenter.subjects.len(), 1);
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)).map(|f| f.request), Some(11));
        assert_eq!((pending_comp(&s, 1), pending_comp(&s, 2)), (None, Some(1)));

        // The surviving request still fills its own component with its own inversion.
        let seg = seg_box(20, 0, 0, 6, 6);
        let tag = Tag::Subject { photo: id, mask: 4, comp: 2, point: Point::new(0.5, 0.5), request: 11 };
        s.segmenter.results.0.send(worker::Outcome { tag, result: Ok(Some(seg.clone())), superseded: false, notice: None }).unwrap();
        assert!(s.segment_poll().changed);
        let c = &s.develop_of(id).unwrap().masks[0].components[1];
        assert!(matches!(&c.shape, MaskShape::Prompt { seg: Some(got), .. } if got == &seg), "{:?}", c.shape);
        assert!(!c.invert);
    }

    #[cfg(feature = "sam")]
    #[test]
    fn duplicate_brush_undo_redo_undo_keeps_pending_subject_routed() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let comp = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.masks.push(Mask { id: 4, components: vec![comp(MaskShape::Brush { strokes: vec![] }), comp(waiting())], ..Default::default() });
        s.set_develop(id, d, "test").unwrap();
        s.segmenter.subjects.insert((id, 4, 1), SubjectFill { request: 10, invert: Some(true), at: None });

        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 0, "action": "duplicate"})).unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(10));

        s.undo_step().unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)).map(|f| f.request), Some(10));

        s.redo_step().unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(10));

        s.undo_step().unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)).map(|f| f.request), Some(10));
    }

    #[cfg(feature = "sam")]
    #[test]
    fn undo_delete_restores_waiting_subject_request_and_handles_failed_duplicate_undo() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let comp = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.masks.push(Mask { id: 4, components: vec![comp(waiting()), comp(waiting())], ..Default::default() });
        s.set_develop(id, d, "test").unwrap();
        s.segmenter.subjects.insert((id, 4, 0), SubjectFill { request: 10, invert: Some(true), at: None });
        s.segmenter.subjects.insert((id, 4, 1), SubjectFill { request: 11, invert: Some(false), at: None });

        // Delete waiting component 0, then undo -> request 10 is restored at slot 0.
        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 0, "action": "delete"})).unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 0)).map(|f| f.request), Some(11));
        s.undo_step().unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 0)).map(|f| f.request), Some(10));
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)).map(|f| f.request), Some(11));

        // Duplicate Subject (0), then Subject fails (drop_waiting), then Undo -> Background (11)
        // stays at slot 1 and failed Subject (10) is not resurrected.
        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 0, "action": "duplicate"})).unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 0)).map(|f| f.request), Some(10));
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(11));
        let fail_tag = Tag::Subject { photo: id, mask: 4, comp: 0, point: Point::new(0.5, 0.5), request: 10 };
        s.segmenter.results.0.send(worker::Outcome { tag: fail_tag, result: Err("boom".into()), superseded: false, notice: None }).unwrap();
        assert!(s.segment_poll().changed);
        s.undo_step().unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 0)), None, "failed request must not resurrect");
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)).map(|f| f.request), Some(11), "surviving Background stays at slot 1");

        let seg = seg_box(20, 0, 0, 6, 6);
        let ok_tag = Tag::Subject { photo: id, mask: 4, comp: 1, point: Point::new(0.5, 0.5), request: 11 };
        s.segmenter.results.0.send(worker::Outcome { tag: ok_tag, result: Ok(Some(seg.clone())), superseded: false, notice: None }).unwrap();
        assert!(s.segment_poll().changed);
        let c = &s.develop_of(id).unwrap().masks[0].components[1];
        assert!(matches!(&c.shape, MaskShape::Prompt { seg: Some(got), .. } if got == &seg), "{:?}", c.shape);
        assert!(!c.invert);
    }

    #[cfg(feature = "sam")]
    #[test]
    fn duplicate_during_open_interaction_ends_interaction_before_shifting() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let comp = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.masks.push(Mask { id: 4, components: vec![comp(MaskShape::Brush { strokes: vec![] }), comp(waiting())], ..Default::default() });
        s.set_develop(id, d, "test").unwrap();
        s.segmenter.subjects.insert((id, 4, 1), SubjectFill { request: 10, invert: Some(true), at: None });

        s.begin_interaction("Drag").unwrap();
        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 0, "action": "duplicate"})).unwrap();
        assert!(s.interaction.is_none(), "structural component edit must finish open interaction");
        let _ = s.cancel_interaction();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(10));
    }

    /// Two queued click requests with the same submitted index (`sent_as == 1`) but different
    /// component destinations (Subject fallback shifted to slot 2 vs a click on a duplicate at
    /// slot 1) never supersede each other, and each fills its own destination (#6889).
    #[cfg(feature = "sam")]
    #[test]
    fn queued_click_in_reused_slot_does_not_supersede_shifted_request() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let object = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let comp = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.masks.push(Mask { id: 4, components: vec![comp(object()), comp(object())], ..Default::default() });
        s.set_develop(id, d, "test").unwrap();

        let p_subject = Point::new(0.25, 0.25);
        let p_dup = Point::new(0.75, 0.75);
        s.segmenter.subjects.insert((id, 4, 1), SubjectFill { request: 10, invert: Some(true), at: Some(p_subject) });
        s.segmenter.pending.push(PendingClicks { photo: id, mask: 4, comp: 1, hint: vec![p_subject], exclude: vec![], sent_as: 1, target: 10 });

        // Duplicate Object at 0 -> Subject fallback shifts from slot 1 to slot 2 while keeping sent_as == 1.
        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 0, "action": "duplicate"})).unwrap();
        assert_eq!(s.segmenter.pending[0].comp, 2);
        assert_eq!(s.segmenter.pending[0].sent_as, 1);

        // Queue a distinct click on the duplicate now occupying slot 1 (same submitted index 1, new target 11).
        s.segmenter.pending.push(PendingClicks { photo: id, mask: 4, comp: 1, hint: vec![p_dup], exclude: vec![], sent_as: 1, target: 11 });

        let seg_subject = seg_box(20, 1, 1, 5, 5);
        let seg_dup = seg_box(20, 10, 10, 15, 15);
        let tag_subject = Tag::Clicks { photo: id, mask: 4, comp: 1, target: 10, hint: vec![p_subject], exclude: vec![] };
        let tag_dup = Tag::Clicks { photo: id, mask: 4, comp: 1, target: 11, hint: vec![p_dup], exclude: vec![] };
        s.segmenter
            .results
            .0
            .send(worker::Outcome { tag: tag_subject, result: Ok(Some(seg_subject.clone())), superseded: false, notice: None })
            .unwrap();
        s.segmenter.results.0.send(worker::Outcome { tag: tag_dup, result: Ok(Some(seg_dup.clone())), superseded: false, notice: None }).unwrap();
        assert!(s.segment_poll().changed);

        let comps = &s.develop_of(id).unwrap().masks[0].components;
        assert!(matches!(&comps[1].shape, MaskShape::Object { seg: Some(got), .. } if got == &seg_dup), "{:?}", comps[1].shape);
        assert!(!comps[1].invert);
        assert!(matches!(&comps[2].shape, MaskShape::Prompt { seg: Some(got), .. } if got == &seg_subject), "{:?}", comps[2].shape);
        assert!(comps[2].invert);
    }

    /// With Brush, Subject pending, and Background pending, duplicating Brush and undoing before
    /// either result restores both pending requests to their original components by identity (#6889).
    #[cfg(feature = "sam")]
    #[test]
    fn duplicate_then_undo_keeps_pending_subject_and_background_on_their_components() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let comp = |shape| MaskComponent { name: None, op: MaskOp::Add, invert: false, shape };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        let brush = MaskShape::Brush { strokes: vec![] };
        d.masks.push(Mask { id: 4, components: vec![comp(brush), comp(waiting()), comp(waiting())], ..Default::default() });
        s.set_develop(id, d, "test").unwrap();
        s.segmenter.subjects.insert((id, 4, 1), SubjectFill { request: 10, invert: Some(false), at: None });
        s.segmenter.subjects.insert((id, 4, 2), SubjectFill { request: 11, invert: Some(true), at: None });

        s.execute("mask.component", &serde_json::json!({"id": 4, "component": 0, "action": "duplicate"})).unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(10));
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 3)).map(|f| f.request), Some(11));

        s.execute("edit.undo", &serde_json::json!({})).unwrap();
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 1)).map(|f| f.request), Some(10));
        assert_eq!(s.segmenter.subjects.get(&(id, 4, 2)).map(|f| f.request), Some(11));

        let seg_subject = seg_box(20, 0, 0, 6, 6);
        let seg_background = seg_box(20, 8, 8, 16, 16);
        let tag_subject = Tag::Subject { photo: id, mask: 4, comp: 1, point: Point::new(0.2, 0.2), request: 10 };
        let tag_background = Tag::Subject { photo: id, mask: 4, comp: 2, point: Point::new(0.8, 0.8), request: 11 };
        s.segmenter
            .results
            .0
            .send(worker::Outcome { tag: tag_subject, result: Ok(Some(seg_subject.clone())), superseded: false, notice: None })
            .unwrap();
        s.segmenter
            .results
            .0
            .send(worker::Outcome { tag: tag_background, result: Ok(Some(seg_background.clone())), superseded: false, notice: None })
            .unwrap();
        assert!(s.segment_poll().changed);

        let comps = &s.develop_of(id).unwrap().masks[0].components;
        assert!(matches!(&comps[1].shape, MaskShape::Prompt { seg: Some(got), .. } if got == &seg_subject), "{:?}", comps[1].shape);
        assert!(!comps[1].invert, "Subject keeps invert = false");
        assert!(matches!(&comps[2].shape, MaskShape::Prompt { seg: Some(got), .. } if got == &seg_background), "{:?}", comps[2].shape);
        assert!(comps[2].invert, "Background keeps invert = true");
    }

    /// Undoing a waiting Subject mask forgets its request: a plain Object mask that takes its id
    /// afterwards never receives the Subject result.
    #[cfg(feature = "sam")]
    #[test]
    fn an_undone_subject_request_never_fills_a_later_object_mask() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = true;
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let with_mask = |s: &mut Session| {
            let mut d = (*s.develop_of(id).unwrap()).clone();
            d.masks.push(Mask {
                id: 8,
                components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: waiting() }],
                ..Default::default()
            });
            s.set_develop(id, d, "add").unwrap();
        };
        with_mask(&mut s);
        s.segmenter.subjects.insert((id, 8, 0), SubjectFill { request: 20, invert: Some(true), at: None });
        s.undo_step().unwrap();
        assert!(s.segmenter.subjects.is_empty(), "the undone mask's request is forgotten");
        // a plain Object mask at the same id and component, waiting for its first click
        with_mask(&mut s);
        let tag = Tag::Subject { photo: id, mask: 8, comp: 0, point: Point::new(0.5, 0.5), request: 20 };
        s.segmenter.results.0.send(worker::Outcome { tag, result: Ok(Some(seg_box(20, 5, 5, 15, 15))), superseded: false, notice: None }).unwrap();
        assert!(!s.segment_poll().changed);
        let c = s.develop_of(id).unwrap().masks.last().unwrap().components[0].clone();
        assert_eq!((c.shape, c.invert), (waiting(), false), "the Object mask is untouched");
    }

    /// A request waited for in the foreground that fails is undone by its caller alone: nothing
    /// is removed underneath it (the caller's undo would put it back).
    #[cfg(feature = "sam")]
    #[test]
    fn a_foreground_failure_leaves_the_cleanup_to_the_caller() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.background = false;
        let id = s.active().unwrap();
        let waiting = MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.masks.push(Mask {
            id: 6,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: waiting }],
            ..Default::default()
        });
        s.set_develop(id, d, "test").unwrap();
        let commits = s.commits();
        let mut polled = Polled::default();
        s.drop_waiting((id, 6, 0), SubjectFill { request: 1, invert: Some(true), at: None }, &mut polled);
        assert_eq!(s.commits(), commits, "no removal step of its own");
        assert_eq!(s.develop_of(id).unwrap().masks.len(), 1);
    }

    /// Waiting for the model (no background worker) that then fails leaves no half-made mask.
    #[cfg(feature = "sam")]
    #[test]
    fn a_failed_subject_leaves_no_waiting_mask() {
        let dir = looks_installed("fail");
        let mut s = Session::with_demo();
        s.segmenter.background = false;
        s.segmenter.dir = Some(dir.clone());
        let id = s.active().unwrap();
        let before = s.develop_of(id).unwrap();
        assert!(s.execute("mask.add", &serde_json::json!({"kind": "subject"})).is_err());
        assert_eq!(s.develop_of(id).unwrap().masks, before.masks);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(feature = "sam")]
    #[test]
    fn the_subject_prompt_names_the_concepts_find_subject_looks_for() {
        assert_eq!(SUBJECT_PROMPT, lightcraft_segment::SUBJECT_CONCEPTS.join(", "));
    }

    /// Find Subject's result: people / animals found become a Describe selection of the waiting
    /// Object (one undo step), not after it was clicked meanwhile; nothing found queues the object
    /// at the point (here: no model, so a message, and the mask still waits).
    #[cfg(feature = "sam")]
    #[test]
    fn find_subject_results_fill_the_waiting_mask() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp};
        let mut s = Session::with_demo();
        s.segmenter.dir = Some(std::env::temp_dir().join(format!("lc-no-sam3-subject-{}", std::process::id())));
        let id = s.active().unwrap();
        let waiting = || MaskShape::Object { hint: vec![], exclude: vec![], seg: None, detail: vec![], edge: 0.0 };
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.masks.push(Mask {
            id: 3,
            components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape: waiting() }],
            ..Default::default()
        });
        s.set_develop(id, d, "test").unwrap();
        let point = Point::new(0.4, 0.5);
        let send = |s: &mut Session, result| {
            s.segmenter.subjects.insert((id, 3, 0), SubjectFill { request: 7, invert: None, at: None });
            let tag = Tag::Subject { photo: id, mask: 3, comp: 0, point, request: 7 };
            s.segmenter.results.0.send(worker::Outcome { tag, result, superseded: false, notice: None }).unwrap();
            s.segment_poll()
        };
        let shape = |s: &Session| s.develop_of(id).unwrap().masks[0].components[0].shape.clone();
        // nothing found, no model to click with: said so, and the mask still waits
        let polled = send(&mut s, Ok(None));
        assert!(!polled.messages.is_empty() && shape(&s) == waiting(), "{:?}", polled.messages);
        // people found: a Describe selection of them
        let polled = send(&mut s, Ok(Some(seg_box(20, 5, 5, 15, 15))));
        assert!(polled.changed && polled.messages.is_empty());
        let MaskShape::Prompt { text, seg: Some(_), .. } = shape(&s) else { panic!("{:?}", shape(&s)) };
        assert_eq!(text, "person, animal");
        // a result for a mask that changed meanwhile is dropped
        let before = shape(&s);
        assert!(!send(&mut s, Ok(Some(seg_box(20, 0, 0, 4, 4)))).changed);
        assert_eq!(shape(&s), before);
        // an error reaches the user
        assert_eq!(send(&mut s, Err("boom".into())).messages, vec!["boom".to_string()]);
    }

    fn seg_box(side: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> SegMask {
        let l: Vec<f32> =
            (0..side * side).map(|i| if (x0..x1).contains(&(i % side)) && (y0..y1).contains(&(i / side)) { 8.0 } else { -8.0 }).collect();
        SegMask::from_logits(side, &l)
    }

    #[test]
    fn detail_region_frames_the_selection_with_a_margin() {
        // a small object in the middle of a square photo
        let r = detail_region(&seg_box(100, 40, 45, 50, 55), 1.0).unwrap();
        assert!(r[0] < 0.4 && r[2] > 0.5 && r[1] < 0.45 && r[3] > 0.55, "contains it: {r:?}");
        assert!(r[2] - r[0] < 0.25 && r[3] - r[1] < 0.25, "zoomed in: {r:?}");
        assert!(r.iter().all(|v| (0.0..=1.0).contains(v)));
        // at the corner: shifted inside the photo, not cut
        let r = detail_region(&seg_box(100, 0, 0, 5, 5), 1.5).unwrap();
        assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] < 1e-9 && r[1] < 1e-9);
        // a thin object stays at most 2:1 (in photo pixels, 1.5:1 photo)
        let r = detail_region(&seg_box(100, 10, 50, 90, 52), 1.5).unwrap();
        let (w, h) = ((r[2] - r[0]) * 1.5, r[3] - r[1]);
        assert!(w / h <= 2.0 + 1e-9, "{w} × {h}");
        // a hostile aspect ratio stays sane
        assert!(detail_region(&seg_box(100, 40, 45, 50, 55), f64::NAN).is_some_and(|r| r.iter().all(|v| v.is_finite())));
    }

    #[test]
    fn no_region_for_nothing_or_most_of_the_photo() {
        assert!(detail_region(&seg_box(50, 0, 0, 0, 0), 1.0).is_none());
        assert!(detail_region(&seg_box(50, 2, 2, 48, 48), 1.0).is_none());
        let damaged = SegMask { side: 50, data: "?".into(), rect: None, grid: None };
        assert!(detail_region(&damaged, 1.0).is_none());
    }
}
