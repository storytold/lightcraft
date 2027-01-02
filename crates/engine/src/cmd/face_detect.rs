//! `faces.detect`: find faces with the YuNet detector the user has downloaded (Settings > Faces).
//!
//! The detector sees the uncropped photo with the user's orientation and otherwise default develop settings.
//! Detected boxes and landmarks are returned in normalized coordinates on the EXIF-oriented photo, the same frame
//! face regions from XMP use. Unless `apply` is false, the boxes become unnamed face regions in one undoable step.
//! Earlier detections are replaced and regions from XMP or ones you drew or named are preserved. The edit is catalog-only.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use lightcraft_catalog::{Op, PhotoId};
use lightcraft_develop::DevelopSettings;
use lightcraft_faces::known::YUNET_ID;
#[cfg(not(target_arch = "wasm32"))]
use lightcraft_faces::net::Accelerator;
use lightcraft_faces::net::Net;
use lightcraft_faces::yunet::{Detector, Face, Options};
use lightcraft_geom::{Orientation, Rect};
use lightcraft_meta::{Region, RegionKind};
use lightcraft_raster::Rgba8;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, has_selection};
use crate::{AiModel, EngineError, Result, Session};

const C: &str = "faces.detect";
/// Regions made by this command say so in their description; only those are replaced on a new run.
pub(crate) const MARK: &str = "Detected by ";
pub(crate) const LABEL: &str = "YuNet 2023mar";
/// Long edge of the picture the detector looks at (it shrinks it to its own 640 anyway).
const LOOK_EDGE: usize = 1280;
/// YuNet is 232 KB; a file this much larger in its folder is not it.
const MAX_MODEL_BYTES: u64 = 8 << 20;
/// How much a detection must overlap a region the photo already has to count as the same face.
const EXISTING_IOU: f64 = 0.3;

/// What to tell someone who has not downloaded the detector yet.
const NOT_INSTALLED: &str = "finding faces needs the YuNet face detector (232 KB, MIT): download it in Settings > Faces";

/// Why [`detector`] has no detector to give.
#[derive(Debug)]
pub(crate) enum NoDetector {
    /// Not downloaded yet: a frontend offers the download ([`crate::ErrorKind::ModelMissing`]).
    NotInstalled,
    /// Nowhere to keep it, or there but unusable: says what to do.
    Unusable(String),
}

impl NoDetector {
    /// Command `cmd`'s error for it. The message reads as before kinds existed (an invalid-parameters
    /// error), so control-channel and MCP clients see the same `error` text.
    pub(crate) fn into_error(self, cmd: &str) -> EngineError {
        match self {
            Self::NotInstalled => EngineError::ModelMissing { model: AiModel::FaceDetector, msg: bad(cmd, NOT_INSTALLED).to_string() },
            Self::Unusable(why) => bad(cmd, why),
        }
    }
}

/// The YuNet loaded last, and from where.
static LOADED: Mutex<Option<(PathBuf, Arc<Detector>)>> = Mutex::new(None);
/// The same detector as [`LOADED`], behind a lock that is only ever held to copy the pointer: [`gpu_json`] reads it
/// every frame and must neither wait for a detector being loaded nor lose that detector's reason for the GPU meanwhile.
static CURRENT: Mutex<Option<Arc<Detector>>> = Mutex::new(None);

/// The installed YuNet, loaded once and kept (a new one is loaded when the model folder changes).
/// (also used by the background scan, which aligns faces by the detector's landmarks and finds faces in photos that have none)
pub(crate) fn detector(s: &Session) -> std::result::Result<Arc<Detector>, NoDetector> {
    let home = s
        .face_models_dir
        .as_deref()
        .ok_or_else(|| NoDetector::Unusable("this build has nowhere to keep face models (the desktop app does)".into()))?
        .join(YUNET_ID);
    let path = home.join("model.onnx");
    // installing writes the manifest last, so a folder without one is not (yet) a model
    if !path.is_file() || !home.join("face-model.json").is_file() {
        return Err(NoDetector::NotInstalled);
    }
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((p, d)) = loaded.as_ref()
        && *p == path
    {
        return Ok(d.clone());
    }
    let len = std::fs::metadata(&path).map_err(|e| NoDetector::Unusable(format!("could not read the detector: {e}")))?.len();
    if len > MAX_MODEL_BYTES {
        return Err(NoDetector::Unusable("the detector's file is far bigger than YuNet: remove it in Settings > Faces and download it again".into()));
    }
    let bytes = std::fs::read(&path).map_err(|e| NoDetector::Unusable(format!("could not read the detector: {e}")))?;
    let d = Arc::new(
        Detector::new(&bytes).map_err(|e| NoDetector::Unusable(format!("{e}: remove the detector in Settings > Faces and download it again")))?,
    );
    #[cfg(not(target_arch = "wasm32"))]
    offer_gpu(s, "detection", d.clone());
    *loaded = Some((path, d.clone()));
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) = Some(d.clone());
    Ok(d)
}

/// Where a face model runs, for Settings ▸ Faces and `faces.gpu`.
#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GpuState {
    /// The background check is still running.
    pub checking: bool,
    /// The GPU it runs on; `None` when it runs on the CPU.
    pub device: Option<String>,
    /// Why it runs on the CPU.
    pub why: Option<String>,
    /// While `checking`: the [`net_key`] of the model being checked.
    #[cfg(not(target_arch = "wasm32"))]
    #[serde(skip)]
    checked: usize,
}

impl GpuState {
    fn with_device_failure(mut self, broken: Option<&str>) -> Self {
        if !self.checking
            && self.device.is_some()
            && let Some(why) = broken
        {
            self.device = None;
            self.why = Some(format!("stopped after a GPU failure: {why}"));
        }
        self
    }
}

/// The last word on where one model runs.
struct Status {
    /// What the model does: "detection" or "recognition".
    what: &'static str,
    /// Raised by every new check and by choosing the CPU, so that an older check can tell its result is out of date.
    round: u64,
    state: GpuState,
}

/// Each model's [`Status`].
static GPU_STATE: Mutex<Vec<Status>> = Mutex::new(Vec::new());

/// `what`'s [`GpuState`], on the CPU after all when the GPU as a whole is `broken` or its model gave the GPU up
/// (`dropped`). `dropped` is read under the state's lock: [`offer_gpu`] stores there that it is checking before it
/// attaches the GPU again, so the reason from before a check is never applied to that check's result.
/// While the user has the GPU switched `off`, a model that is on it computes on the CPU too, and goes back later.
fn gpu_state(what: &str, broken: Option<&str>, dropped: impl FnOnce() -> Option<String>, off: Option<&str>) -> Option<GpuState> {
    let all = GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let st = all.iter().find(|s| s.what == what)?.state.clone();
    let why = broken.map(str::to_owned).or_else(dropped);
    let mut st = st.with_device_failure(why.as_deref());
    if let Some(off) = off
        && st.device.take().is_some()
    {
        st.why = Some(off.to_owned());
    }
    Some(st)
}

/// Whether `what` is on the CPU and no check of it runs: its last check left it there, or (`dropped`) its net gave
/// the GPU up on its own since, which only the net knows.
#[cfg(not(target_arch = "wasm32"))]
fn left_on_cpu(what: &str, dropped: bool) -> bool {
    GPU_STATE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|s| s.what == what && !s.state.checking && (s.state.device.is_none() || dropped))
}

/// How often the GPU rendering preference was switched off: a check of a face model that sees this change while it
/// runs did not compare the GPU with the CPU all the way (see [`check_gpu`]).
#[cfg(not(target_arch = "wasm32"))]
static SWITCHED_OFF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What a check reads of the GPU switch: why the GPU is switched off, if it is, and how often it was switched off.
#[cfg(not(target_arch = "wasm32"))]
fn switch() -> (Option<String>, u64) {
    let times = SWITCHED_OFF.load(std::sync::atomic::Ordering::SeqCst);
    (lightcraft_gpu::switched_off(), times)
}

/// Allow or forbid GPU rendering ([`lightcraft_gpu::set_enabled`]). Allowed again, the GPU is checked for the loaded
/// face models that are not on it: their last check may have found it switched off, or they gave the GPU up after an error.
/// A check that runs meanwhile starts again by itself when it saw the GPU switched off.
pub fn set_gpu_rendering(s: &Session, on: bool) {
    #[cfg(not(target_arch = "wasm32"))]
    let was_off = lightcraft_gpu::switched_off().is_some();
    // counted before and after the switch: a check that reads the count between the two still sees a change
    #[cfg(not(target_arch = "wasm32"))]
    if !on {
        SWITCHED_OFF.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    lightcraft_gpu::set_enabled(on);
    #[cfg(not(target_arch = "wasm32"))]
    if !on {
        SWITCHED_OFF.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = s;
    #[cfg(not(target_arch = "wasm32"))]
    if was_off && lightcraft_gpu::switched_off().is_none() {
        // (not through `LOADED`: a detector being loaded holds that)
        let detector = CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(d) = detector.filter(|d| left_on_cpu("detection", d.net().dropped().is_some())) {
            offer_gpu(s, "detection", d);
        }
        if let Some((_, e)) = s.faces.embedder.as_ref().filter(|(_, e)| left_on_cpu("recognition", e.net().dropped().is_some())) {
            offer_gpu(s, "recognition", e.clone());
        }
    }
}

/// Start a new round for `what` with `state`. The result of a check from an earlier round no longer counts.
fn new_round(what: &'static str, state: GpuState) -> u64 {
    let mut all = GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(s) = all.iter_mut().find(|s| s.what == what) {
        s.round += 1;
        s.state = state;
        return s.round;
    }
    all.push(Status { what, round: 0, state });
    0
}

/// The user chose the CPU while no model does `what`: end the round of a check still queued or running for the model
/// that did. Adds no state of its own: a model that was never loaded keeps showing as not loaded.
fn cpu_chosen_unloaded(what: &str) {
    let mut all = GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(s) = all.iter_mut().find(|s| s.what == what) {
        s.round += 1;
        s.state = GpuState { why: Some("the CPU is chosen in Settings".into()), ..GpuState::default() };
    }
}

/// Keep the model that does `what` on the CPU because the user chose that, also when a check of it still runs.
fn keep_on_cpu(what: &'static str, net: &Net) {
    // the round first: a check that attaches the GPU after the detach then finds it is out of date
    new_round(what, GpuState { why: Some("the CPU is chosen in Settings".into()), ..GpuState::default() });
    net.detach();
}

/// The user chose the CPU for face models (Settings ▸ Faces).
pub(crate) fn cpu_only(s: &Session) -> bool {
    s.face_models_dir.as_deref().is_some_and(|d| super::face_models::read_settings(d).cpu_only)
}

/// A face model that can run on the GPU.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) trait GpuModel: Send + Sync + 'static {
    /// Run on `gpu` if it gives the CPU's results, faster; else say why not.
    fn accelerate(&self, gpu: Arc<dyn Accelerator>) -> std::result::Result<(), String>;
    fn net(&self) -> &Net;
}

#[cfg(not(target_arch = "wasm32"))]
impl GpuModel for Detector {
    fn accelerate(&self, gpu: Arc<dyn Accelerator>) -> std::result::Result<(), String> {
        let checked = Self::accelerate(self, gpu, true);
        accepted_while_on(self.net(), checked)
    }
    fn net(&self) -> &Net {
        Self::net(self)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl GpuModel for lightcraft_faces::runtime::Embedder {
    fn accelerate(&self, gpu: Arc<dyn Accelerator>) -> std::result::Result<(), String> {
        let checked = Self::accelerate(self, gpu, true).map_err(|e| e.to_string());
        accepted_while_on(self.net(), checked)
    }
    fn net(&self) -> &Net {
        Self::net(self)
    }
}

/// The `checked` result of a model's check of the GPU, unless the GPU is switched off by now: a net runs on the CPU
/// while it is, so the check compared the CPU with itself. The net is then detached and the switch is the reason,
/// which turning the GPU on checks again ([`set_gpu_rendering`]).
#[cfg(not(target_arch = "wasm32"))]
fn accepted_while_on(net: &Net, checked: std::result::Result<(), String>) -> std::result::Result<(), String> {
    checked?;
    if let Some(why) = lightcraft_gpu::switched_off() {
        net.detach();
        return Err(why);
    }
    Ok(())
}

/// What tells one loaded model from another while it is checked: the address of its [`Net`].
#[cfg(not(target_arch = "wasm32"))]
fn net_key(net: &Net) -> usize {
    std::ptr::from_ref(net).addr()
}

/// The lock of each model being checked (by its [`net_key`]), held while a check of it runs. One at a time
/// per loaded model: two checks of one model would attach and detach each other's GPU. Checks of different models, a
/// replaced one and its successor included, do not wait for each other.
#[cfg(not(target_arch = "wasm32"))]
static CHECKING: Mutex<Vec<(usize, Arc<Mutex<()>>)>> = Mutex::new(Vec::new());

/// The lock in [`CHECKING`] of the model that owns `net`.
#[cfg(not(target_arch = "wasm32"))]
fn checking_lock(net: &Net) -> Arc<Mutex<()>> {
    let key = net_key(net);
    let mut all = CHECKING.lock().unwrap_or_else(PoisonError::into_inner);
    // forget the locks no check has any more: their models may be gone
    all.retain(|(_, lock)| Arc::strong_count(lock) > 1);
    if let Some((_, lock)) = all.iter().find(|(k, _)| *k == key) {
        return lock.clone();
    }
    let lock = Arc::new(Mutex::new(()));
    all.push((key, lock.clone()));
    lock
}

/// Check in the background whether the GPU runs a face model faster than the CPU and gives its results; the model
/// runs on the CPU meanwhile, and stays there when the GPU is off, missing, wrong or slower, or the user chose the CPU.
/// The check shows in the activity stack while it runs.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn offer_gpu(s: &Session, what: &'static str, model: Arc<impl GpuModel>) {
    if cpu_only(s) {
        return keep_on_cpu(what, model.net());
    }
    let task = s.activity.start("facesGpu", "Checking the GPU for faces", crate::activity::Cancel::No);
    task.detail(what);
    let lock = checking_lock(model.net());
    // the thread gets its round once it runs: a check that cannot start must not end a running one of the same model
    let (start, started) = std::sync::mpsc::channel();
    let checked = model.clone();
    let spawned = std::thread::Builder::new().name(format!("faces-gpu-{what}")).spawn(move || {
        let _task = task;
        let Ok(round) = started.recv() else { return };
        let _one = lock.lock().unwrap_or_else(PoisonError::into_inner);
        check_gpu(what, round, &*checked, || lightcraft_gpu::faces::accelerator().map(|gpu| gpu as Arc<dyn Accelerator>), switch);
    });
    match spawned {
        Ok(_) => {
            let round = new_round(what, GpuState { checking: true, checked: net_key(model.net()), ..GpuState::default() });
            // the thread holds the receiver until it has the round
            let _ = start.send(round);
        }
        Err(e) => {
            log::warn!("faces: could not check the GPU for {what}: {e}");
            check_not_started(what, model.net(), format!("could not check the GPU: {e}"));
        }
    }
}

/// A check of the model that owns `net` could not start, for the reason `why`. A running check of that model still
/// counts, and a GPU the model is already on stays. Else the model is on the CPU because of `why`, and a check of the
/// model it replaced no longer counts.
#[cfg(not(target_arch = "wasm32"))]
fn check_not_started(what: &'static str, net: &Net, why: String) {
    let stands = GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|s| {
        s.what == what && ((s.state.checking && s.state.checked == net_key(net)) || (s.state.device.is_some() && net.accelerator().is_some()))
    });
    if !stands {
        new_round(what, GpuState { why: Some(why), ..GpuState::default() });
    }
}

/// Whether `round` is still the current one for `what`.
#[cfg(not(target_arch = "wasm32"))]
fn is_current(what: &str, round: u64) -> bool {
    GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|s| s.what == what && s.round == round)
}

/// Store how the check of `round` ended, unless something newer took its place: `false` then. ([`check_gpu`] does
/// this itself, under the same lock as its look at the GPU switch.)
#[cfg(all(test, not(target_arch = "wasm32")))]
fn end_round(what: &str, round: u64, state: GpuState) -> bool {
    let mut all = GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let current = all.iter_mut().find(|s| s.what == what && s.round == round);
    current.map(|s| s.state = state).is_some()
}

/// The check itself, for [`offer_gpu`]. The model is left on the CPU when the check is out of date by its end.
///
/// While the GPU is switched off ([`switch`]) a net runs on the CPU, so a check that saw it off at its start, at its
/// end or in between (`switch` counts the times) compared the CPU with itself. Its result does not count: when the
/// GPU is off at the end, the model stays on the CPU because of that (turning it on checks the model again), else the
/// check starts again. That is read under the state's lock, and [`set_gpu_rendering`] looks at the state under it, so a
/// check never ends unseen by a switch back on: the switch comes first and the check starts again, or it comes
/// after and finds the model on the CPU.
#[cfg(not(target_arch = "wasm32"))]
fn check_gpu(
    what: &str,
    round: u64,
    model: &impl GpuModel,
    mut gpu: impl FnMut() -> std::result::Result<Arc<dyn Accelerator>, String>,
    switch: impl Fn() -> (Option<String>, u64),
) {
    loop {
        if !is_current(what, round) {
            return;
        }
        let (off_before, times_before) = switch();
        let result = gpu().and_then(|gpu| {
            let device = gpu.device();
            model.accelerate(gpu).map(|()| device)
        });
        let mut all = GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(status) = all.iter_mut().find(|s| s.what == what && s.round == round) else {
            drop(all);
            log::info!("faces: a check of the GPU for {what} ended out of date");
            model.net().detach();
            return;
        };
        let (off, times) = switch();
        if off_before.is_some() || off.is_some() || times != times_before {
            model.net().detach();
            let Some(why) = off else {
                log::info!("faces: the GPU was switched off during the check for {what}: checking again");
                continue;
            };
            log::info!("faces: {what} stays on the CPU: {why}");
            status.state = GpuState { why: Some(why), ..GpuState::default() };
            return;
        }
        let (says, state) = match result {
            Ok(device) => (format!("runs on {device}"), GpuState { device: Some(device), ..GpuState::default() }),
            Err(why) => (format!("stays on the CPU: {why}"), GpuState { why: Some(why), ..GpuState::default() }),
        };
        status.state = state;
        drop(all);
        log::info!("faces: {what} {says}");
        return;
    }
}

/// `faces.gpu`: where the face models run, and the switch that keeps them on the CPU.
fn gpu(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.gpu";
    if let Some(cpu) = p.get("cpuOnly") {
        let cpu = cpu.as_bool().ok_or_else(|| bad(C, "`cpuOnly` is true or false"))?;
        let dir = s.face_models_dir.clone().ok_or_else(|| bad(C, "this build has nowhere to keep face models (the desktop app does)"))?;
        super::face_models::set_cpu_only(&dir, cpu)?;
        let detector = LOADED.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(_, d)| d.clone());
        #[cfg(not(target_arch = "wasm32"))]
        let embedder = s.faces.embedder.as_ref().map(|(_, e)| e.clone());
        #[cfg(target_arch = "wasm32")]
        let embedder: Option<Arc<lightcraft_faces::runtime::Embedder>> = None;
        if cpu {
            for (what, net) in [("detection", detector.as_ref().map(|d| d.net())), ("recognition", embedder.as_ref().map(|e| e.net()))] {
                match net {
                    Some(net) => keep_on_cpu(what, net),
                    // unloaded since its check began: that check must not attach the GPU after all
                    None => cpu_chosen_unloaded(what),
                }
            }
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            {
                if let Some(d) = detector {
                    offer_gpu(s, "detection", d);
                }
                if let Some(e) = embedder {
                    offer_gpu(s, "recognition", e);
                }
            }
        }
    }
    Ok(gpu_json(s))
}

/// What `faces.gpu` and `faces.models.list` say about the GPU.
pub(crate) fn gpu_json(s: &Session) -> Value {
    #[cfg(not(target_arch = "wasm32"))]
    let broken = lightcraft_gpu::faces::broken_reason();
    #[cfg(target_arch = "wasm32")]
    let broken: Option<String> = None;
    #[cfg(not(target_arch = "wasm32"))]
    let off = lightcraft_gpu::switched_off();
    #[cfg(target_arch = "wasm32")]
    let off: Option<String> = None;
    // A model can also give the GPU up on its own, with the device still fine for the other one (issue #6601).
    // (not read through `LOADED`: a detector being loaded holds that, and Settings draws this every frame)
    let detection = || {
        let current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner).clone();
        current.and_then(|d| d.net().dropped())
    };
    // the state outlives the model: an unloaded recogniser runs nowhere
    #[cfg(not(target_arch = "wasm32"))]
    let recognition = s.faces.embedder.as_ref().and_then(|(_, e)| gpu_state("recognition", broken.as_deref(), || e.net().dropped(), off.as_deref()));
    #[cfg(target_arch = "wasm32")]
    let recognition = gpu_state("recognition", None, || None, None);
    json!({
        "cpuOnly": cpu_only(s),
        "detection": gpu_state("detection", broken.as_deref(), detection, off.as_deref()),
        "recognition": recognition,
    })
}

fn face_json(f: &Face) -> Value {
    json!({
        "rect": {"x0": f.x0, "y0": f.y0, "x1": f.x1, "y1": f.y1},
        "score": f.score,
        "landmarks": f.landmarks.iter().map(|(x, y)| json!([x, y])).collect::<Vec<_>>(),
    })
}

fn face_rect(f: &Face) -> Rect {
    Rect::new(f64::from(f.x0), f64::from(f.y0), f64::from(f.x1), f64::from(f.y1))
}

/// Undo the user's orientation so the detection is in the catalog's EXIF-oriented frame.
fn face_in_exif_frame(f: Face, orientation: Orientation) -> Face {
    let inverse = orientation.inverse();
    let rect = inverse.map_norm_rect(face_rect(&f));
    Face {
        x0: rect.x0 as f32,
        y0: rect.y0 as f32,
        x1: rect.x1 as f32,
        y1: rect.y1 as f32,
        landmarks: f.landmarks.map(|(x, y)| {
            let (x, y) = inverse.map(f64::from(x), f64::from(y), 1.0, 1.0);
            (x as f32, y as f32)
        }),
        ..f
    }
}

/// A detected face that lies on a region the photo already has (from XMP, drawn or named) is that region, not a new face.
/// Where the camera focused isn't a face box (the loupe doesn't draw it either), so a face there is still new.
fn overlaps_existing(f: &Face, regions: &[Region]) -> bool {
    regions.iter().filter(|r| r.kind != RegionKind::Focus).any(|r| {
        let (w, h) = (
            (r.rect.x1.min(f64::from(f.x1)) - r.rect.x0.max(f64::from(f.x0))).max(0.0),
            (r.rect.y1.min(f64::from(f.y1)) - r.rect.y0.max(f64::from(f.y0))).max(0.0),
        );
        let inter = w * h;
        let union = (r.rect.x1 - r.rect.x0) * (r.rect.y1 - r.rect.y0) + f64::from((f.x1 - f.x0) * (f.y1 - f.y0)) - inter;
        union > 0.0 && inter / union >= EXISTING_IOU
    })
}

/// Recognize replaceable detector results while retaining explicitly ignored regions.
pub(crate) fn is_detected(r: &Region) -> bool {
    r.kind != RegionKind::IgnoredFace && r.description.as_deref().is_some_and(|d| d.starts_with(MARK))
}

/// A region the face detector made, in background detection or a manual Detect Faces, and nobody has named: what a
/// saved folder scan ignores (see [`crate::sync::FolderChanges`]) and what [`Session::detector_region_edits`] counts the
/// undo steps of (a user's resize or removal, a manual Detect Faces, an undo or a redo).
pub(crate) fn detector_made(r: &Region) -> bool {
    r.name.is_none() && is_detected(r)
}

/// The detector's uncropped view with only the user's orientation applied.
fn render_for_detection(s: &mut Session, id: PhotoId, edge: usize) -> std::result::Result<(Rgba8, Orientation), String> {
    let orientation = s.catalog.photo(id).ok_or("no such photo")?.develop.orientation;
    let settings = DevelopSettings { orientation, ..DevelopSettings::default() };
    let job = s.preview_job(id, edge, edge, false, &settings).ok_or("no such photo")?;
    Ok((job.run().rendered?.image, orientation))
}

/// Detect selected photos and commit new face regions without automatic sidecar writes.
fn detect(s: &mut Session, p: &Value) -> Result<Value> {
    let apply = p.get("apply").and_then(Value::as_bool).unwrap_or(true);
    let defaults = Options::default();
    let opts = Options {
        score: p.get("score").and_then(Value::as_f64).map_or(defaults.score, |v| v as f32),
        nms_iou: p.get("nmsIou").and_then(Value::as_f64).map_or(defaults.nms_iou, |v| v as f32),
        max_faces: p.get("maxFaces").and_then(Value::as_u64).map_or(defaults.max_faces, |v| usize::try_from(v).unwrap_or(defaults.max_faces)),
    };
    let detector = detector(s).map_err(|e| e.into_error(C))?;
    let started = Instant::now();
    let (mut results, mut ops) = (Vec::new(), Vec::new());
    for id in s.targets(p)? {
        let (image, orientation) = match render_for_detection(s, id, LOOK_EDGE) {
            Ok(rendered) => rendered,
            Err(e) => {
                results.push(json!({"id": id.0, "error": e}));
                continue;
            }
        };
        let rgb: Vec<u8> = image.data.iter().flat_map(|px| [px[0], px[1], px[2]]).collect();
        let faces = match detector.detect(&rgb, image.width, image.height, &opts) {
            Ok(faces) => faces.into_iter().map(|f| face_in_exif_frame(f, orientation)).collect::<Vec<_>>(),
            Err(e) => {
                results.push(json!({"id": id.0, "error": e.to_string()}));
                continue;
            }
        };
        if apply && let Some(photo) = s.catalog.photo(id) {
            let mut meta = photo.meta.clone();
            meta.regions.retain(|r| !is_detected(r));
            let fresh: Vec<&Face> = faces.iter().filter(|f| !overlaps_existing(f, &meta.regions)).collect();
            for f in fresh {
                meta.regions.push(Region { rect: face_rect(f), kind: RegionKind::Face, name: None, description: Some(format!("{MARK}{LABEL}")) });
            }
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
        results.push(json!({"id": id.0, "faces": faces.iter().map(face_json).collect::<Vec<_>>()}));
    }
    let applied = commit_detections(s, ops)?;
    Ok(json!({"detector": LABEL, "applied": applied, "photos": results, "ms": started.elapsed().as_secs_f64() * 1000.0}))
}

/// The detector and synthetic regressions share the actual commit path, including XMP policy.
pub(crate) fn commit_detections(s: &mut Session, ops: Vec<Op>) -> Result<bool> {
    if ops.is_empty() {
        return Ok(false);
    }
    s.commit_catalog_only("Detect Faces", Op::Batch { ops })?;
    Ok(true)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "faces.detect",
            "Detect Faces",
            ["Photo", "Metadata"],
            None,
            "{ids?, apply?: bool (default true), score?: 0.6, nmsIou?: 0.3, maxFaces?} → {photos: [{id, faces: [{rect, score, landmarks}]}]}. Finds faces with the YuNet detector (download it first: `faces.models.download {id: \"yunet-2023mar\"}`). The detector sees each photo with the user's Rotate Left/Right but without crops or other edits; `rect` and `landmarks` are fractions of the EXIF-oriented photo, the frame XMP regions use, not of the turned view. Unless `apply` is false, it adds the faces as unnamed face regions (one undo step), replacing earlier detections but never regions from XMP or ones you named; the sidecar is not touched",
            has_selection,
            detect
        ),
        cmd!(
            query "faces.gpu",
            "Face Models on the GPU",
            [],
            None,
            "{cpuOnly?: bool} → {cpuOnly, detection, recognition}: where the face models run, each as {checking, device, why} (null until it is loaded). The GPU is used only after a background check shows it gives the CPU's results faster; `cpuOnly: true` keeps every face model on the CPU (Settings → Faces), `false` checks the GPU again",
            always,
            gpu
        ),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    use super::*;

    fn face(x0: f32, y0: f32, x1: f32, y1: f32) -> Face {
        Face { x0, y0, x1, y1, score: 0.9, landmarks: [(0.0, 0.0); 5] }
    }
    fn region(x0: f64, y0: f64, x1: f64, y1: f64) -> Region {
        Region { rect: Rect::new(x0, y0, x1, y1), kind: RegionKind::Face, name: Some("Ann".into()), description: None }
    }

    #[test]
    fn a_face_device_failure_replaces_only_active_gpu_status() {
        let lost = Some("device lost");
        let active = GpuState { device: Some("GPU".into()), ..GpuState::default() };
        assert_eq!(active.clone().with_device_failure(None).device.as_deref(), Some("GPU"));
        let failed = active.with_device_failure(lost);
        assert!(failed.device.is_none());
        assert!(failed.why.as_deref().is_some_and(|why| why.contains("device lost")));

        let cpu = GpuState { why: Some("CPU chosen".into()), ..GpuState::default() }.with_device_failure(lost);
        assert_eq!(cpu.why.as_deref(), Some("CPU chosen"));
        let checking = GpuState { checking: true, ..GpuState::default() }.with_device_failure(lost);
        assert!(checking.checking && checking.why.is_none());
    }

    /// A device that leaves every step to the CPU.
    struct FakeGpu;
    impl Accelerator for FakeGpu {
        fn device(&self) -> String {
            "fake GPU".into()
        }
        fn conv(&self, _: &lightcraft_faces::net::ConvJob) -> std::result::Result<Option<Vec<f32>>, String> {
            Ok(None)
        }
    }

    /// A detector that has something happen just before its check attaches the device.
    struct Interrupted<F>(Detector, F);
    impl<F: Fn(&Net) + Send + Sync + 'static> GpuModel for Interrupted<F> {
        fn accelerate(&self, gpu: Arc<dyn Accelerator>) -> std::result::Result<(), String> {
            (self.1)(self.0.net());
            self.0.accelerate(gpu, false)
        }
        fn net(&self) -> &Net {
            self.0.net()
        }
    }

    /// Check a detector under the name `what` while `meanwhile` happens: whether it ends up on the device, and its state.
    fn check_while(what: &'static str, meanwhile: impl Fn(&Net) + Send + Sync + 'static) -> (bool, GpuState) {
        let model = Interrupted(Detector::new(&lightcraft_faces::synthetic::tiny_detector_model()).unwrap(), meanwhile);
        let round = new_round(what, GpuState { checking: true, ..GpuState::default() });
        check_gpu(what, round, &model, || Ok(Arc::new(FakeGpu)), || (None, 0));
        (model.net().accelerator().is_some(), gpu_state(what, None, || None, None).unwrap())
    }

    /// Check a detector under the name `what`, with `meanwhile` run just before each attempt to attach the device, given
    /// the number of the attempt: how often the check ran, whether it ends up on the device, and its state. The GPU
    /// switch is `(off, times)`, as [`switch`] reads it.
    fn check_switched(
        what: &'static str,
        switch: &Arc<(AtomicBool, AtomicU64)>,
        meanwhile: impl Fn(usize, &(AtomicBool, AtomicU64)) + Send + Sync + 'static,
    ) -> (usize, bool, GpuState) {
        let runs = Arc::new(AtomicUsize::new(0));
        let (counted, seen) = (runs.clone(), switch.clone());
        let model = Interrupted(Detector::new(&lightcraft_faces::synthetic::tiny_detector_model()).unwrap(), move |_: &Net| {
            meanwhile(counted.fetch_add(1, Ordering::SeqCst), &seen)
        });
        let round = new_round(what, GpuState { checking: true, ..GpuState::default() });
        let reads = switch.clone();
        check_gpu(
            what,
            round,
            &model,
            || Ok(Arc::new(FakeGpu)),
            move || (reads.0.load(Ordering::SeqCst).then(|| "disabled".to_string()), reads.1.load(Ordering::SeqCst)),
        );
        (runs.load(Ordering::SeqCst), model.net().accelerator().is_some(), gpu_state(what, None, || None, None).unwrap())
    }

    /// A check that the GPU switch changes while it runs did not compare the GPU with the CPU: it does not count.
    #[test]
    fn a_gpu_check_that_sees_the_gpu_switched_off_does_not_count() {
        // off and on again meanwhile: the check starts again, and the second one counts
        let switch = Arc::new((AtomicBool::new(false), AtomicU64::new(0)));
        let (runs, on_gpu, state) = check_switched("toggled", &switch, |run, switch| {
            if run == 0 {
                switch.1.fetch_add(2, Ordering::SeqCst);
            }
        });
        assert!(runs == 2 && on_gpu && state.device.is_some() && !state.checking, "{runs} {state:?}");
        // off at its start and on meanwhile: the same
        let switch = Arc::new((AtomicBool::new(true), AtomicU64::new(0)));
        let (runs, on_gpu, state) = check_switched("off at start", &switch, |run, switch| {
            if run == 0 {
                switch.0.store(false, Ordering::SeqCst);
            }
        });
        assert!(runs == 2 && on_gpu && state.device.is_some(), "{runs} {state:?}");
        // off at its end: the model is on the CPU because of that, and turning the GPU on checks it again
        let switch = Arc::new((AtomicBool::new(false), AtomicU64::new(0)));
        let (runs, on_gpu, state) = check_switched("off at end", &switch, |_, switch| {
            switch.1.fetch_add(1, Ordering::SeqCst);
            switch.0.store(true, Ordering::SeqCst);
        });
        assert!(runs == 1 && !on_gpu && state.device.is_none() && !state.checking, "{runs} {state:?}");
        assert_eq!(state.why.as_deref(), Some("disabled"));
        assert!(left_on_cpu("off at end", false));
    }

    /// Issue #6945: GPU rendering switched off and on again.
    #[test]
    fn a_model_on_the_gpu_shows_the_cpu_while_the_gpu_is_switched_off() {
        let (on_gpu, state) = check_while("switched off", |_| {});
        assert!(on_gpu && state.device.is_some(), "{state:?}");
        let off = gpu_state("switched off", None, || None, Some("disabled")).unwrap();
        assert!(off.device.is_none() && off.why.as_deref() == Some("disabled"), "{off:?}");
        assert!(!left_on_cpu("switched off", false), "it goes back to the GPU without another check");
        assert!(left_on_cpu("switched off", true), "a model that gave the GPU up is checked again");
        // the reason of a model that is on the CPU anyway stays, and that one is checked again
        new_round("switched off", GpuState { why: Some("not faster".into()), ..GpuState::default() });
        let cpu = gpu_state("switched off", None, || None, Some("disabled")).unwrap();
        assert_eq!(cpu.why.as_deref(), Some("not faster"));
        assert!(left_on_cpu("switched off", false));
        new_round("switched off", GpuState { checking: true, ..GpuState::default() });
        assert!(!left_on_cpu("switched off", true), "a running check is not started again");
    }

    #[test]
    fn a_gpu_check_that_ends_late_changes_nothing() {
        let (on_gpu, state) = check_while("undisturbed", |_| {});
        assert!(on_gpu && state.device.is_some(), "{state:?}");
        // the user chooses the CPU
        let (on_gpu, state) = check_while("cpu chosen", |net| keep_on_cpu("cpu chosen", net));
        assert!(!on_gpu && state.device.is_none() && state.why.is_some(), "{state:?}");
        // another model takes this one's place, and its check ends first
        let (on_gpu, state) = check_while("replaced", |_| {
            let newer = new_round("replaced", GpuState::default());
            assert!(end_round("replaced", newer, GpuState { why: Some("not faster".into()), ..GpuState::default() }));
        });
        assert!(!on_gpu && state.device.is_none(), "{state:?}");
        assert_eq!(state.why.as_deref(), Some("not faster"));
    }

    #[test]
    fn choosing_the_cpu_stops_the_check_of_a_model_that_is_no_longer_loaded() {
        // the model is unloaded while its check runs
        let (on_gpu, state) = check_while("unloaded", |_| cpu_chosen_unloaded("unloaded"));
        assert!(!on_gpu && state.device.is_none(), "{state:?}");
        assert_eq!(state.why.as_deref(), Some("the CPU is chosen in Settings"));
        // or while its check is still queued: that one does not even ask for the device
        let model = Detector::new(&lightcraft_faces::synthetic::tiny_detector_model()).unwrap();
        let round = new_round("queued", GpuState { checking: true, ..GpuState::default() });
        cpu_chosen_unloaded("queued");
        let mut asked = false;
        check_gpu(
            "queued",
            round,
            &model,
            || {
                asked = true;
                Ok(Arc::new(FakeGpu))
            },
            || (None, 0),
        );
        let state = gpu_state("queued", None, || None, None).unwrap();
        assert!(!asked && !state.checking && state.device.is_none(), "{state:?}");
        assert_eq!(state.why.as_deref(), Some("the CPU is chosen in Settings"));
        // a model that never had a check gets no state from it
        cpu_chosen_unloaded("never loaded");
        assert!(gpu_state("never loaded", None, || None, None).is_none());
    }

    #[test]
    fn a_gpu_check_that_cannot_start_leaves_the_same_models_check_and_gpu() {
        let detector = || Interrupted(Detector::new(&lightcraft_faces::synthetic::tiny_detector_model()).unwrap(), |_: &Net| {});
        let (model, newer) = (detector(), detector());
        let checking = || GpuState { checking: true, checked: net_key(model.net()), ..GpuState::default() };
        let state = || gpu_state("not started", None, || None, None).unwrap();
        // a recheck cannot start: the running check still counts
        let round = new_round("not started", checking());
        check_not_started("not started", model.net(), "no thread".into());
        check_gpu("not started", round, &model, || Ok(Arc::new(FakeGpu)), || (None, 0));
        assert!(model.net().accelerator().is_some() && state().device.is_some(), "{:?}", state());
        // or the model is on the GPU already: it is still said to be
        check_not_started("not started", model.net(), "no thread".into());
        assert!(state().device.is_some(), "{:?}", state());
        // the check of another model cannot start: the running one of the replaced model no longer counts
        let round = new_round("not started", checking());
        check_not_started("not started", newer.net(), "no thread".into());
        assert!(!end_round("not started", round, GpuState::default()));
        assert_eq!(state().why.as_deref(), Some("no thread"));
    }

    #[test]
    fn only_checks_of_one_model_wait_for_each_other() {
        let detector = || Detector::new(&lightcraft_faces::synthetic::tiny_detector_model()).unwrap();
        let (old, new) = (detector(), detector());
        let held = checking_lock(old.net());
        assert!(Arc::ptr_eq(&held, &checking_lock(old.net())));
        assert!(!Arc::ptr_eq(&held, &checking_lock(new.net())));
    }

    #[test]
    fn detection_render_turns_the_photo_and_ignores_other_edits() {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        let render = |s: &mut Session| render_for_detection(s, id, 96).unwrap().0;
        let upright = render(&mut s);
        assert_ne!(upright.width, upright.height);

        let mut settings = DevelopSettings { orientation: Orientation::Rotate90, ..DevelopSettings::default() };
        s.set_develop(id, settings.clone(), "Rotate Right").unwrap();
        let turned = render(&mut s);
        assert_eq!((turned.width, turned.height), (upright.height, upright.width));

        settings.crop.geometry.rect = Rect::new(0.25, 0.25, 0.75, 0.5);
        settings.light.exposure = -2.0;
        s.set_develop(id, settings, "Crop and darken").unwrap();
        assert!(render(&mut s) == turned, "the crop and exposure must leave the detector's pixels unchanged");
    }

    #[test]
    fn turned_detection_round_trips_to_the_existing_exif_region() {
        let existing = [region(0.125, 0.25, 0.375, 0.625)];
        let turned = Face {
            landmarks: [(0.625, 0.1875), (0.625, 0.3125), (0.5625, 0.25), (0.5, 0.1875), (-0.0625, 0.3125)],
            ..face(0.375, 0.125, 0.75, 0.375)
        };
        assert!(!overlaps_existing(&turned, &existing));

        let upright = face_in_exif_frame(turned, Orientation::Rotate90);
        assert_eq!(face_rect(&upright), existing[0].rect);
        assert_eq!(upright.landmarks, [(0.1875, 0.375), (0.3125, 0.375), (0.25, 0.4375), (0.1875, 0.5), (0.3125, 1.0625)]);
        assert_eq!(upright.score, turned.score);
        assert!(overlaps_existing(&upright, &existing));
    }

    #[test]
    fn ignored_detections_are_retained_and_suppress_overlapping_redetection() {
        let mut ignored = region(0.4, 0.2, 0.6, 0.5);
        ignored.kind = RegionKind::IgnoredFace;
        ignored.description = Some(format!("{MARK}{LABEL}"));
        assert!(!is_detected(&ignored));
        assert!(overlaps_existing(&face(0.4, 0.2, 0.6, 0.5), &[ignored]));
    }

    #[test]
    fn a_detection_on_an_existing_region_is_not_a_new_face() {
        let existing = [region(0.40, 0.20, 0.60, 0.50), region(0.10, 0.10, 0.20, 0.20)];
        // the same face, a bit larger or shifted (a Lightroom box is not YuNet's box)
        assert!(overlaps_existing(&face(0.38, 0.18, 0.64, 0.54), &existing));
        assert!(overlaps_existing(&face(0.42, 0.22, 0.58, 0.48), &existing));
        // another face, a sliver of overlap, and no regions at all
        assert!(!overlaps_existing(&face(0.70, 0.20, 0.90, 0.50), &existing));
        assert!(!overlaps_existing(&face(0.59, 0.49, 0.80, 0.80), &existing));
        assert!(!overlaps_existing(&face(0.0, 0.0, 0.0, 0.0), &existing), "an empty box overlaps nothing");
        assert!(!overlaps_existing(&face(0.4, 0.2, 0.6, 0.5), &[]));
    }

    /// An iPhone writes where it focused over the face it focused on, and that isn't a face box: with the face's own box
    /// moved or removed, the face is found again.
    #[test]
    fn a_detection_on_the_focus_area_is_a_new_face() {
        let focus = Region { kind: RegionKind::Focus, name: None, ..region(0.40, 0.20, 0.60, 0.50) };
        let found = face(0.42, 0.22, 0.58, 0.48);
        assert!(!overlaps_existing(&found, std::slice::from_ref(&focus)));
        assert!(overlaps_existing(&found, &[focus, region(0.40, 0.20, 0.60, 0.50)]), "the face's own box still counts");
    }
}
