//! SAM 3 (Segment Anything with Concepts, Meta, 2025) inference in pure Rust on candle.
//!
//! - **Point prompts** ([`Sam3::segment_clicks`]): positive and negative clicks select one
//!   object, via SAM 3's interactive (SAM 2 style) prompt encoder and mask decoder.
//! - **Text prompts** ([`Sam3::segment_text`]): a noun phrase ("the red car", "sky") selects
//!   every instance of that concept, via the CLIP text encoder and the DETR detector.
//!
//! The expensive part, the 32-layer ViT over the 1008 × 1008 input, runs once per image
//! ([`Sam3::encode`]); each click or prompt then reuses the [`Encoded`] features.
//!
//! On a Mac where candle's Metal backend can run ([`metal_usable`]) the model runs on the GPU through Metal
//! ([`Sam3::load`]). Elsewhere candle runs on the CPU, and the backbone, most of the work, can run outside candle on an accelerator, with
//! the two necks after it ([`BackboneAccel`]: `lightcraft-gpu`'s wgpu kernels on Vulkan / DX12 / Metal, loaded with
//! [`Sam3::load_accelerated`]); when that can't be built or fails on a photo, the candle backbone
//! takes over ([`Sam3::backbone_fallback`] says why; not while the app is closing: [`BackboneAccel::closing`]).
//! The accelerator can also run the text detector's DETR encoder (else, or once it fails, candle does:
//! [`Sam3::detr_fallback`]). The weights are not part of LightCraft: they are the `facebook/sam3` checkpoint
//! (SAM License), read from a directory the user downloads them to.
//!
//! Ported from the Hugging Face `transformers` implementation (Apache-2.0); see `NOTICE`.
//! This crate is therefore licensed under the Apache License 2.0 only (not the MIT option of
//! the rest of LightCraft). No UI dependencies (L3).
//!
//! [`fetch`] downloads the model, only when the user asks for it (from configurable mirrors,
//! verified before use). Nothing in LightCraft requires the model: without it, AI masks report
//! that it isn't installed and everything else works.
//!
//! Modified work (Apache License 2.0, §4(b)): ported by the LightCraft contributors in 2026 from
//! the Python/PyTorch SAM 3 code of Hugging Face Transformers (`src/transformers/models/sam3` and `sam3_tracker`), Copyright The HuggingFace
//! Team and Meta Platforms, Inc.; translated to Rust on candle and restructured. See NOTICE.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(not(target_arch = "wasm32"))]
mod clip;
#[cfg(not(target_arch = "wasm32"))]
mod cpu;
#[cfg(not(target_arch = "wasm32"))]
mod detector;
#[cfg(not(target_arch = "wasm32"))]
pub mod fetch;
pub mod mask;
#[cfg(not(target_arch = "wasm32"))]
mod meta_names;
#[cfg(not(target_arch = "wasm32"))]
mod neck;
#[cfg(not(target_arch = "wasm32"))]
mod nn;
#[cfg(not(target_arch = "wasm32"))]
pub mod remote;
pub mod tokenizer;
#[cfg(not(target_arch = "wasm32"))]
mod tracker;
#[cfg(not(target_arch = "wasm32"))]
mod vit;
#[cfg(not(target_arch = "wasm32"))]
mod weights;

use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
use candle_core::{DType, Tensor};
#[cfg(not(target_arch = "wasm32"))]
use candle_nn::VarBuilder;

#[cfg(not(target_arch = "wasm32"))]
pub use candle_core::Device;
#[cfg(not(target_arch = "wasm32"))]
pub use tracker::Click;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("SAM 3 model: {0}")]
    Model(String),
    #[error("SAM 3 model files not found in {0} (expected model.safetensors, vocab.json, merges.txt)")]
    Missing(PathBuf),
    #[cfg(not(target_arch = "wasm32"))]
    #[error(transparent)]
    Candle(#[from] candle_core::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Side of the square model input.
pub const INPUT: usize = 1008;
/// Side of the low-resolution masks the model predicts.
pub const MASK_SIDE: usize = 288;
/// Most clicks one Object selection may carry (the engine's `MAX_CLICKS`).
pub const MAX_CLICKS: usize = 64;
#[cfg(not(target_arch = "wasm32"))]
const _: () = assert!(MASK_SIDE == tracker::LOW_RES && INPUT == vit::IMAGE);

/// What a photo's subject usually is, as concept prompts ([`Sam3::segment_subject`]); anything else
/// (an object, a landscape's feature) is selected at the focus point instead.
pub const SUBJECT_CONCEPTS: &[&str] = &["person", "animal"];

/// The files of a model directory.
pub const WEIGHTS_FILE: &str = "model.safetensors";

/// Whether `dir` holds a usable checkpoint.
pub fn is_model_dir(dir: &Path) -> bool {
    dir.join(WEIGHTS_FILE).is_file() && dir.join("vocab.json").is_file() && dir.join("merges.txt").is_file()
}

#[cfg(not(target_arch = "wasm32"))]
/// Whether the checkpoint in `dir` has the click decoder, told by its header: `Some(false)` for the text detector alone,
/// `None` for one that can't be read, stores its numbers as LightCraft doesn't read them (I8) or isn't SAM 3 (loading it
/// says why).
pub fn has_click_decoder(dir: &Path) -> Option<bool> {
    let w = weights::Weights::open(&dir.join(WEIGHTS_FILE)).ok()?;
    w.readable(FIRST_TENSOR).then(|| w.has_prefix(CLICK_DECODER))
}

#[cfg(not(target_arch = "wasm32"))]
/// The first tensor loading a model reads, by its Hugging Face name: every checkpoint that can be used has it.
const FIRST_TENSOR: &str = "detector_model.vision_encoder.backbone.embeddings.patch_embeddings.projection.weight";

#[cfg(not(target_arch = "wasm32"))]
/// What the names of the click decoder's tensors start with.
const CLICK_DECODER: &str = "tracker_model.";

/// How the error of a click on a model without the click decoder starts (a remote worker passes on only the words).
pub const NO_CLICK_DECODER: &str = "the installed model only selects from a description";

#[cfg(not(target_arch = "wasm32"))]
/// Whether [`best_device`] can be a GPU in this build (Metal on macOS). Where it can, a caller that
/// sees the model fail there can load it again with [`Sam3::load_cpu`].
pub const GPU_BUILD: bool = cfg!(target_os = "macos");

#[cfg(not(target_arch = "wasm32"))]
/// The best device here: Metal on a Mac whose GPU candle's Metal backend can run the model on
/// ([`metal_usable`]), else the CPU.
pub fn best_device() -> Device {
    #[cfg(target_os = "macos")]
    {
        device_for(metal_usable(), || Device::new_metal(0), Device::Cpu)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Device::Cpu
    }
}

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", test)))]
/// [`best_device`] for a [`metal_usable`] `verdict` and a Metal set-up `init`: the GPU `init` sets up where the
/// verdict says yes, else `cpu`. `init` runs only after a yes, and a set-up that fails falls back to `cpu` (#2251).
fn device_for<D>(verdict: std::result::Result<(), &'static str>, init: impl FnOnce() -> candle_core::Result<D>, cpu: D) -> D {
    match verdict.map(|()| init()) {
        Ok(Ok(gpu)) => gpu,
        Ok(Err(e)) => {
            log::warn!("SAM 3 runs on the CPU: candle couldn't set up Metal: {e}");
            cpu
        }
        Err(why) => {
            log::info!("SAM 3 doesn't use candle's Metal backend: {why}");
            cpu
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Whether candle's Metal backend may run SAM 3 on this machine's first Metal device (the one
/// `Device::new_metal(0)` takes), or why not. Ask it before any candle Metal call (#2251). Asked
/// once per process and kept: the Settings page shows its answer on every frame.
pub fn metal_usable() -> std::result::Result<(), &'static str> {
    #[cfg(target_os = "macos")]
    {
        static VERDICT: OnceLock<std::result::Result<(), &'static str>> = OnceLock::new();
        *VERDICT.get_or_init(|| {
            use objc2_metal::MTLDevice as _;
            let macos_15 = objc2::available!(macos = 15);
            let first = objc2_metal::MTLCopyAllDevices().to_vec().into_iter().next();
            metal_verdict(macos_15, first.map(|d| d.supportsFamily(objc2_metal::MTLGPUFamily::Apple7)))
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("candle uses Metal only on macOS")
    }
}

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "macos", test)))]
/// [`metal_usable`] for an OS that is macOS 15 or later (`macos_15`) or not, and a first Metal
/// device that is in the Apple 7 GPU family (`Some(true)`), is not (`Some(false)`), or is missing
/// (`None`):
/// - macOS 15: candle 0.11 sets up an `MTLResidencySet` for every Metal device, a class macOS 15
///   brought, and objc2 panics when a class is missing. The worker catches that panic and runs the
///   job again on the CPU; asking first skips the failed setup. (LightCraft 0.9.1's older candle got
///   past setup there, and its matmul then raised an Objective-C exception that closed the app.)
/// - Apple 7: candle's matmul, attention and quantized kernels use the `simdgroup_matrix`
///   functions, which Apple documents for Apple 7 GPUs and later (every Apple silicon Mac). What
///   the AMD and Intel GPUs of Intel Macs do with them is not known, so they are not asked to.
fn metal_verdict(macos_15: bool, apple7: Option<bool>) -> std::result::Result<(), &'static str> {
    match (macos_15, apple7) {
        (_, None) => Err("there is no Metal GPU"),
        (false, _) => Err("its Metal backend needs macOS 15 or later"),
        (true, Some(false)) => Err("its Metal kernels are only run on Apple silicon GPUs (Apple 7 family or later)"),
        (true, Some(true)) => Ok(()),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Where the backbone's weights are in the checkpoint.
pub const BACKBONE_PREFIX: &str = "detector_model.vision_encoder.backbone";

#[cfg(not(target_arch = "wasm32"))]
/// The vision backbone run outside candle (the wgpu compute kernels of `lightcraft-gpu` on
/// Vulkan / DX12 / Metal). It computes what the candle ViT computes, so everything after the
/// backbone (necks, heads) stays as it is.
pub trait BackboneAccel: Send + Sync {
    /// `pixels`: `[3, 1008, 1008]` (CHW, normalized to −1..1). Returns the backbone output
    /// `[1024, 72, 72]` (CHW), as the candle ViT's `[1, 1024, 72, 72]` without the batch.
    fn forward(&self, pixels: &[f32]) -> std::result::Result<Vec<f32>, String>;
    /// What it runs on, for logs and Settings (e.g. "NVIDIA GeForce RTX 5070 (Vulkan)").
    fn device(&self) -> String;

    /// Whether the app is closing, so that an `Err` from it is no failure of the accelerator: it stays in use, and the
    /// work ends with that error instead of running in candle (no CPU inference while the app quits).
    fn closing(&self) -> bool {
        false
    }

    /// Whether it runs the necks ([`BackboneAccel::neck`]); when not, they are never asked for and run in candle.
    fn runs_necks(&self) -> bool {
        false
    }

    /// Whether it runs the text detector's DETR encoder ([`BackboneAccel::detr_encoder`]); when not, candle does.
    fn runs_detr_encoder(&self) -> bool {
        false
    }

    /// Whether it runs the text detector's mask decoder ([`BackboneAccel::mask_decoder`]); when not, candle does.
    fn runs_mask_decoder(&self) -> bool {
        false
    }

    /// The feature pyramid of the `which` neck for a backbone output `[1024, 72, 72]` (CHW): the
    /// `n` finest levels, each `[256, s, s]` (CHW; s = 288, 144, 72, 36), as the candle `Neck::forward`.
    /// `Err` when this accelerator doesn't run it (the candle neck runs instead).
    fn neck(&self, which: NeckKind, backbone: &[f32], n: usize) -> std::result::Result<Vec<Vec<f32>>, String> {
        let _ = (which, backbone, n);
        Err("no neck on this accelerator".into())
    }

    /// The detector's DETR encoder (6 layers): the image tokens `[5184, 256]` with their sine
    /// position encoding `pos` `[5184, 256]` attend to themselves and to the prompt `text`
    /// `[32, 256]` (`valid` marks its real tokens). Returns the encoder memory `[5184, 256]`.
    /// `Err` when this accelerator doesn't run it (the candle encoder runs instead).
    fn detr_encoder(&self, image: &[f32], pos: &[f32], text: &[f32], valid: &[bool]) -> std::result::Result<Vec<f32>, String> {
        let _ = (image, pos, text, valid);
        Err("no DETR encoder on this accelerator".into())
    }

    /// The detector's mask decoder: the encoder memory `[5184, 256]` attends to the prompt `text` `[32, 256]` (`valid`
    /// marks its real tokens) and is added to it, the pixel decoder brings that up to 288² with the detector neck's
    /// `levels` `[256, 144, 144]` and `[256, 288, 288]` (CHW), and each of the `rows` `[r, 256]` (1 ≤ r ≤ 256, with
    /// `bias` `[r]`) is a 1 × 1 projection of its output. Returns `[r, 288, 288]` (the detector passes its mask
    /// embeddings with the instance projection folded in: the per-query mask logits). `Err` when this accelerator
    /// doesn't run it (the candle decoder runs instead).
    fn mask_decoder(
        &self,
        memory: &[f32],
        text: &[f32],
        valid: &[bool],
        levels: [&[f32]; 2],
        rows: &[f32],
        bias: &[f32],
    ) -> std::result::Result<Vec<f32>, String> {
        let _ = (memory, text, valid, levels, rows, bias);
        Err("no mask decoder on this accelerator".into())
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// The two feature pyramids of the checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeckKind {
    /// `tracker_neck`: the click decoder's (3 levels).
    Tracker,
    /// `detector_model.vision_encoder.neck`: the text detector's (3 levels).
    Detector,
}

#[cfg(not(target_arch = "wasm32"))]
/// Read access to a checkpoint's tensors (for accelerators that upload weights themselves;
/// cloning shares the open file, so an accelerator can keep one and load more layers later).
#[derive(Clone)]
pub struct WeightReader(Arc<weights::Weights>);

#[cfg(not(target_arch = "wasm32"))]
impl WeightReader {
    /// The checkpoint in a model directory (see [`is_model_dir`]).
    pub fn open(dir: &Path) -> Result<Self> {
        if !is_model_dir(dir) {
            return Err(Error::Missing(dir.to_path_buf()));
        }
        Ok(Self(weights::Weights::open(&dir.join(WEIGHTS_FILE))?))
    }

    /// The stored shape of `name`, without reading its data.
    pub fn shape(&self, name: &str) -> Option<Vec<usize>> {
        self.0.shape(name).map(<[usize]>::to_vec)
    }

    /// Tensor `name`: its shape and its values (f32, row-major).
    pub fn read(&self, name: &str) -> Result<(Vec<usize>, Vec<f32>)> {
        let t = self.0.read(name)?;
        Ok((t.dims().to_vec(), t.flatten_all()?.to_vec1::<f32>()?))
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// A loaded model. The vision backbone loads with it (unless an accelerator runs it); the point
/// and text heads load on first use.
pub struct Sam3 {
    dir: PathBuf,
    device: Device,
    weights: Arc<weights::Weights>,
    /// The candle backbone: loaded with the model, or only when an accelerator fails.
    backbone: OnceLock<vit::Vit>,
    accel: Mutex<Option<Box<dyn BackboneAccel>>>,
    /// Why the accelerator `load_accelerated` was given is not (or no longer) used.
    fallback: Mutex<Option<String>>,
    /// Why the DETR encoder runs in candle although there is an accelerator (it failed there once).
    detr_fallback: OnceLock<String>,
    /// The same for the text detector's mask decoder.
    mask_fallback: OnceLock<String>,
    /// The necks the accelerator failed on: candle runs them from then on.
    necks_off: Mutex<Vec<NeckKind>>,
    /// The candle tracker neck: loaded on first use, unless the accelerator runs it.
    tracker_neck: Option<neck::Neck>,
    tracker: Option<tracker::Tracker>,
    detector: Option<detector::Detector>,
    tokenizer: Option<tokenizer::Tokenizer>,
}

#[cfg(not(target_arch = "wasm32"))]
/// An image run through the backbone, with the head-specific features computed on demand.
pub struct Encoded {
    backbone: Tensor,
    tracker: Option<tracker::Features>,
    detector: Option<detector::Features>,
}

/// A predicted mask: `MASK_SIDE²` logits over the model's square input (which the image was
/// stretched to), and a confidence 0..1.
#[derive(Clone, Debug)]
pub struct Prediction {
    pub logits: Vec<f32>,
    pub score: f32,
}

#[cfg(not(target_arch = "wasm32"))]
impl Sam3 {
    /// Load from a directory holding `model.safetensors` (the `facebook/sam3` checkpoint in Hugging Face format, or
    /// the text detector alone as in `unsloth/sam3.1`: see [`Sam3::has_clicks`]; or Meta's own SAM 3.1 checkpoint as
    /// safetensors), `vocab.json` and `merges.txt`.
    pub fn load(dir: &Path) -> Result<Self> {
        Self::load_on(dir, best_device())
    }

    /// [`Sam3::load`] on the CPU, whatever GPU there is.
    pub fn load_cpu(dir: &Path) -> Result<Self> {
        Self::load_on(dir, Device::Cpu)
    }

    pub fn load_on(dir: &Path, device: Device) -> Result<Self> {
        if !is_model_dir(dir) {
            return Err(Error::Missing(dir.to_path_buf()));
        }
        let weights = weights::Weights::open(&dir.join(WEIGHTS_FILE))?;
        hugging_face_format(&weights)?;
        let model = Self::unloaded(dir, device, weights, None);
        model.candle_backbone()?;
        Ok(model)
    }

    /// Load with the backbone on an accelerator `make` builds from the checkpoint, and the rest
    /// on `device`. When `make` fails the candle backbone loads instead, and when the
    /// accelerator fails later, [`Sam3::encode`] falls back to it (logged, not an error), unless the app is closing.
    pub fn load_accelerated(
        dir: &Path,
        device: Device,
        make: impl FnOnce(&WeightReader) -> std::result::Result<Box<dyn BackboneAccel>, String>,
    ) -> Result<Self> {
        let reader = WeightReader::open(dir)?;
        hugging_face_format(&reader.0)?;
        match make(&reader) {
            Ok(accel) => {
                log::info!("SAM 3 backbone on {}", accel.device());
                Ok(Self::unloaded(dir, device, reader.0, Some(accel)))
            }
            Err(e) => {
                log::warn!("SAM 3 backbone accelerator unavailable ({e}); using the {}", device_name(&device));
                let model = Self::unloaded(dir, device, reader.0, None);
                *model.fallback.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                model.candle_backbone()?;
                Ok(model)
            }
        }
    }

    fn unloaded(dir: &Path, device: Device, weights: Arc<weights::Weights>, accel: Option<Box<dyn BackboneAccel>>) -> Self {
        Self {
            dir: dir.to_path_buf(),
            device,
            weights,
            backbone: OnceLock::new(),
            accel: Mutex::new(accel),
            fallback: Mutex::new(None),
            detr_fallback: OnceLock::new(),
            mask_fallback: OnceLock::new(),
            necks_off: Mutex::new(Vec::new()),
            tracker_neck: None,
            tracker: None,
            detector: None,
            tokenizer: None,
        }
    }

    /// The candle backbone, loading it on first use.
    fn candle_backbone(&self) -> Result<&vit::Vit> {
        if let Some(b) = self.backbone.get() {
            return Ok(b);
        }
        let b = vit::Vit::new(Self::vb(&self.weights, &self.device).pp(BACKBONE_PREFIX))?;
        Ok(self.backbone.get_or_init(|| b))
    }

    /// What the backbone runs on: the accelerator's device, else the candle device ("CPU", "Metal GPU").
    pub fn backbone_device(&self) -> String {
        match &*self.accel.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(a) => a.device(),
            None => device_name(&self.device),
        }
    }

    /// Whether the backbone runs on the accelerator (rather than in candle).
    pub fn accelerated(&self) -> bool {
        self.accel.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Why the backbone runs in candle although an accelerator was offered: it could not be built, or it failed on
    /// a photo (from then on the model stays in candle). `None` when there is no such reason.
    pub fn backbone_fallback(&self) -> Option<String> {
        self.fallback.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Why the text detector's DETR encoder runs in candle although the backbone runs on an accelerator: the
    /// accelerator doesn't run it or failed on it (then it isn't asked again). `None` when there is no such reason.
    pub fn detr_fallback(&self) -> Option<String> {
        self.detr_fallback.get().cloned()
    }

    /// Why the text detector's mask decoder runs in candle although the backbone runs on an accelerator: the
    /// accelerator doesn't run it or failed on it (then it isn't asked again). `None` when there is no such reason.
    pub fn mask_fallback(&self) -> Option<String> {
        self.mask_fallback.get().cloned()
    }

    /// What runs everything after the backbone: the model's device, and which of those parts the accelerator runs
    /// (e.g. "CPU; the necks, the DETR encoder and the mask decoder on the GPU").
    pub fn heads_device(&self) -> String {
        let base = device_name(&self.device);
        // what the accelerator runs (none: there is none any more), less what failed on it
        let (necks, detr, masks) = match self.accel.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            Some(a) => (a.runs_necks(), a.runs_detr_encoder(), a.runs_mask_decoder()),
            None => (false, false, false),
        };
        let mut gpu = Vec::new();
        if necks {
            let off = self.necks_off.lock().unwrap_or_else(PoisonError::into_inner);
            match (off.contains(&NeckKind::Tracker), off.contains(&NeckKind::Detector)) {
                (false, false) => gpu.push("the necks"),
                (false, true) => gpu.push("the click neck"),
                (true, false) => gpu.push("the text neck"),
                (true, true) => {}
            }
        }
        if detr && self.detr_fallback.get().is_none() {
            gpu.push("the DETR encoder");
        }
        if masks && self.mask_fallback.get().is_none() {
            gpu.push("the mask decoder");
        }
        match gpu.split_last() {
            None => base,
            Some((last, [])) => format!("{base}; {last} on the GPU"),
            Some((last, rest)) => format!("{base}; {} and {last} on the GPU", rest.join(", ")),
        }
    }

    fn vb<'a>(w: &Arc<weights::Weights>, device: &Device) -> VarBuilder<'a> {
        VarBuilder::from_backend(Box::new(weights::Backend(w.clone())), DType::F32, device.clone())
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Run the backbone on an RGB image (8-bit, row-major, `w × h`), stretched to the square
    /// input like the reference preprocessing.
    pub fn encode(&self, rgb: &[u8], w: usize, h: usize) -> Result<Encoded> {
        let pixels = mask::preprocess(rgb, w, h, INPUT)?;
        let pixels = Tensor::from_vec(pixels, (1, 3, INPUT, INPUT), &self.device)?;
        self.encode_pixels(&pixels)
    }

    /// Run the backbone on preprocessed pixels `[1, 3, 1008, 1008]` (−1..1).
    pub fn encode_pixels(&self, pixels: &Tensor) -> Result<Encoded> {
        let side = vit::GRID;
        {
            let mut accel = self.accel.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(a) = accel.as_ref() {
                let px = pixels.to_device(&Device::Cpu)?.flatten_all()?.to_vec1::<f32>()?;
                // what the necks can't use is a failure too: a wrong size, or NaN / ∞ from a broken kernel
                let want = vit::HIDDEN * side * side;
                let checked = a.forward(&px).and_then(|out| {
                    if out.len() != want {
                        Err(format!("it returned {} values instead of {want}", out.len()))
                    } else if out.iter().any(|v| !v.is_finite()) {
                        Err("it returned values that are not numbers".into())
                    } else {
                        Ok(out)
                    }
                });
                match checked {
                    Ok(out) => {
                        let backbone = Tensor::from_vec(out, (1, vit::HIDDEN, side, side), &self.device)?;
                        return Ok(Encoded { backbone, tracker: None, detector: None });
                    }
                    Err(e) if a.closing() => return Err(Error::Model(e)),
                    Err(e) => {
                        log::warn!("SAM 3 backbone failed on {} ({e}); using the {} from now on", a.device(), device_name(&self.device));
                        *self.fallback.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("{} failed: {e}", a.device()));
                        *accel = None;
                    }
                }
            }
        }
        let backbone = self.candle_backbone()?.forward(&pixels.to_device(&self.device)?)?;
        Ok(Encoded { backbone, tracker: None, detector: None })
    }

    /// The `n` finest levels of the `which` neck for `backbone`, computed by the accelerator and put on the model's
    /// device; `None` when there is no accelerator, it doesn't run this neck or failed on it (logged once; candle
    /// runs that neck from then on). `Err` when the app is closing.
    fn accel_neck(&self, which: NeckKind, backbone: &Tensor, n: usize) -> Result<Option<Vec<Tensor>>> {
        let accel = self.accel.lock().unwrap_or_else(PoisonError::into_inner);
        // an accelerator for the backbone only: the necks run in candle, and that is no failure
        let Some(a) = accel.as_ref().filter(|a| a.runs_necks()) else { return Ok(None) };
        let mut off = self.necks_off.lock().unwrap_or_else(PoisonError::into_inner);
        if off.contains(&which) {
            return Ok(None);
        }
        let run = || -> std::result::Result<Vec<Tensor>, String> {
            let x = backbone.to_device(&Device::Cpu).and_then(|t| t.flatten_all()).and_then(|t| t.to_vec1::<f32>()).map_err(|e| e.to_string())?;
            let levels = a.neck(which, &x, n)?;
            if levels.len() != n {
                return Err(format!("it returned {} levels instead of {n}", levels.len()));
            }
            levels
                .into_iter()
                .enumerate()
                .map(|(i, l)| {
                    // what the heads can't use is a failure too: a wrong size, or NaN / ∞ from a broken kernel
                    let side = tracker::LOW_RES >> i;
                    if l.len() != neck::FPN * side * side {
                        return Err(format!("it returned {} values for level {i} instead of {}", l.len(), neck::FPN * side * side));
                    }
                    // without short-cutting, so that it vectorizes (28 M values)
                    if !l.iter().fold(true, |ok, v| ok & v.is_finite()) {
                        return Err("it returned values that are not numbers".into());
                    }
                    Tensor::from_vec(l, (1, neck::FPN, side, side), &self.device).map_err(|e| e.to_string())
                })
                .collect()
        };
        match run() {
            Ok(levels) => Ok(Some(levels)),
            Err(e) if a.closing() => Err(Error::Model(e)),
            Err(e) => {
                let name = match which {
                    NeckKind::Tracker => "tracker",
                    NeckKind::Detector => "detector",
                };
                log::warn!("SAM 3 {name} neck failed on {} ({e}); using the {} for it from now on", a.device(), device_name(&self.device));
                off.push(which);
                Ok(None)
            }
        }
    }

    fn tracker(&mut self) -> Result<&tracker::Tracker> {
        if self.tracker.is_none() {
            self.tracker = Some(tracker::Tracker::new(Self::vb(&self.weights, &self.device).pp("tracker_model"))?);
        }
        self.tracker.as_ref().ok_or_else(|| Error::Model("tracker failed to load".into()))
    }

    /// The click decoder's features for `enc`, once: the tracker neck on the accelerator when it runs it, else in
    /// candle.
    fn tracker_features(&mut self, enc: &mut Encoded) -> Result<()> {
        if enc.tracker.is_some() {
            return Ok(());
        }
        let levels = match self.accel_neck(NeckKind::Tracker, &enc.backbone, 3)? {
            Some(levels) => levels,
            None => {
                if self.tracker_neck.is_none() {
                    self.tracker_neck = Some(neck::Neck::new(Self::vb(&self.weights, &self.device).pp("tracker_neck"))?);
                }
                let neck = self.tracker_neck.as_ref().ok_or_else(|| Error::Model("tracker neck failed to load".into()))?;
                neck.forward(&enc.backbone, 3)?
            }
        };
        enc.tracker = Some(self.tracker()?.features(&levels)?);
        Ok(())
    }

    /// The `which` neck's three finest levels for `enc`, each `[1, 256, s, s]` (tests and tools): on the
    /// accelerator when it runs it, else in candle.
    pub fn neck_levels(&self, which: NeckKind, enc: &Encoded) -> Result<Vec<Tensor>> {
        if let Some(levels) = self.accel_neck(which, &enc.backbone, 3)? {
            return Ok(levels);
        }
        let prefix = match which {
            NeckKind::Tracker => "tracker_neck",
            NeckKind::Detector => "detector_model.vision_encoder.neck",
        };
        neck::Neck::new(Self::vb(&self.weights, &self.device).pp(prefix))?.forward(&enc.backbone, 3)
    }

    /// Whether the checkpoint has the click decoder ([`Sam3::segment_clicks`]): one of the text detector alone
    /// (`unsloth/sam3.1`) does not.
    pub fn has_clicks(&self) -> bool {
        self.weights.has_prefix(CLICK_DECODER)
    }

    /// Compute the click decoder's features for `enc` now (so the first click is fast). Nothing to do for a checkpoint
    /// without the click decoder: descriptions still work.
    pub fn prepare_clicks(&mut self, enc: &mut Encoded) -> Result<()> {
        if !self.has_clicks() {
            return Ok(());
        }
        self.tracker()?;
        self.tracker_features(enc)
    }

    /// Segment one object from clicks (positions normalized to the image, 0..1).
    pub fn segment_clicks(&mut self, enc: &mut Encoded, clicks: &[Click]) -> Result<Prediction> {
        let (tracker, f) = self.click_decoder(enc, clicks)?;
        // one click: SAM's three alternatives, best by predicted IoU; more: the single mask
        let p = tracker.predict(f, clicks, clicks.len() == 1)?;
        Ok(Prediction { logits: p.logits, score: p.iou * sigmoid(p.object_score) })
    }

    /// Every mask the model has for `clicks`, for a caller that knows what the object looks like.
    pub fn click_alternatives(&mut self, enc: &mut Encoded, clicks: &[Click]) -> Result<Vec<Prediction>> {
        let (tracker, f) = self.click_decoder(enc, clicks)?;
        let all = tracker.alternatives(f, clicks)?;
        Ok(all.into_iter().map(|p| Prediction { logits: p.logits, score: p.iou * sigmoid(p.object_score) }).collect())
    }

    /// The click decoder and its features for `enc`, once `clicks` are something it can answer.
    fn click_decoder<'a>(&'a mut self, enc: &'a mut Encoded, clicks: &[Click]) -> Result<(&'a tracker::Tracker, &'a tracker::Features)> {
        if clicks.is_empty() {
            return Err(Error::Model("no clicks".into()));
        }
        if !self.has_clicks() {
            return Err(Error::Model(format!(
                "{NO_CLICK_DECODER}; selecting the object at a point needs the whole SAM 3 model (docs/ai-masks.md, Getting the model)"
            )));
        }
        // the prompt grows with every click: the editor takes at most this many (the engine's `MAX_CLICKS`)
        if clicks.len() > MAX_CLICKS {
            return Err(Error::Model(format!("at most {MAX_CLICKS} clicks, not {}", clicks.len())));
        }
        self.tracker_features(enc)?;
        let tracker = self.tracker()?;
        let f = enc.tracker.as_ref().ok_or_else(|| Error::Model("tracker features".into()))?;
        Ok((tracker, f))
    }

    fn detector_parts(&mut self) -> Result<(&detector::Detector, &tokenizer::Tokenizer, detector::EncoderAccel<'_>)> {
        if self.detector.is_none() {
            self.detector = Some(detector::Detector::new(Self::vb(&self.weights, &self.device).pp("detector_model"))?);
        }
        if self.tokenizer.is_none() {
            self.tokenizer = Some(tokenizer::Tokenizer::load(&self.dir)?);
        }
        match (&self.detector, &self.tokenizer) {
            (Some(d), Some(t)) => {
                Ok((d, t, detector::EncoderAccel { accel: &self.accel, failed: &self.detr_fallback, masks_failed: &self.mask_fallback }))
            }
            _ => Err(Error::Model("detector failed to load".into())),
        }
    }

    /// The detector's features for `enc`, once: its neck on the accelerator when it runs it, else in candle.
    fn detector_features(&mut self, enc: &mut Encoded) -> Result<()> {
        if enc.detector.is_none() {
            let levels = self.accel_neck(NeckKind::Detector, &enc.backbone, 3)?;
            let (det, _, _) = self.detector_parts()?;
            enc.detector = Some(det.features(&enc.backbone, levels)?);
        }
        Ok(())
    }

    /// Segment every instance of the concept `text` names. Instances scoring above
    /// `threshold` (0..1, 0.5 is the reference default) are merged into one mask; `None` when
    /// nothing matches.
    pub fn segment_text(&mut self, enc: &mut Encoded, text: &str, threshold: f32) -> Result<Option<Prediction>> {
        self.detector_features(enc)?;
        let (det, tok, accel) = self.detector_parts()?;
        let f = enc.detector.as_ref().ok_or_else(|| Error::Model("detector features".into()))?;
        let (ids, valid) = tok.encode(text);
        let out = det.predict(f, &ids, &valid, &accel)?;
        Ok(detector::merge(&out, threshold))
    }

    /// The photo's subject among its people and animals ([`detector::subject`]): the ones the
    /// camera's focus (`focus`, normalized; `None` when the file doesn't record it) falls on, or
    /// without it the most prominent, with whoever is about as large. `None` when the subject is
    /// neither (a focus on something else, or nobody in the photo): select what is at the point.
    pub fn segment_subject(&mut self, enc: &mut Encoded, focus: Option<(f32, f32)>, threshold: f32) -> Result<Option<Prediction>> {
        let outs = SUBJECT_CONCEPTS.iter().map(|c| self.detect(enc, c)).collect::<Result<Vec<_>>>()?;
        Ok(detector::subject(&outs, threshold, focus))
    }

    /// Raw detector outputs for `text` (tests and tools).
    pub fn detect(&mut self, enc: &mut Encoded, text: &str) -> Result<detector::Output> {
        self.detector_features(enc)?;
        let (det, tok, accel) = self.detector_parts()?;
        let f = enc.detector.as_ref().ok_or_else(|| Error::Model("detector features".into()))?;
        let (ids, valid) = tok.encode(text);
        det.predict(f, &ids, &valid, &accel)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Encoded {
    /// The backbone output `[1, 1024, 72, 72]` (tests).
    pub fn backbone(&self) -> &Tensor {
        &self.backbone
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// A candle device as people call it ("CPU", "Metal GPU").
pub fn device_name(device: &Device) -> String {
    match device {
        Device::Cpu => "CPU".into(),
        Device::Metal(_) => "Metal GPU".into(),
        Device::Cuda(_) => "CUDA GPU".into(),
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// Meta's original SAM 3 checkpoint (`sam3.pt`, or a `sam3.safetensors` conversion of it as on community
/// mirrors) names its tensors differently: say so, rather than name the first tensor it lacks (#3378).
fn hugging_face_format(weights: &weights::Weights) -> Result<()> {
    if !weights.contains(FIRST_TENSOR) && (weights.has_prefix("detector.backbone.") || weights.has_prefix("tracker.")) {
        return Err(Error::Model(format!(
            "{WEIGHTS_FILE} is Meta's original checkpoint (sam3.pt, or a sam3.safetensors conversion of it as on community mirrors); \
             LightCraft needs the Hugging Face format: {WEIGHTS_FILE} from facebook/sam3"
        )));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

#[cfg(not(target_arch = "wasm32"))]
pub use detector::Output as DetectorOutput;

#[cfg(not(target_arch = "wasm32"))]
/// Wait for queued GPU work to finish (benchmarks).
pub fn sync(model: &Sam3) -> Result<()> {
    Ok(model.device.synchronize()?)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// candle's Metal backend is chosen only with macOS 15 and an Apple 7 GPU; an older macOS, an Intel Mac's GPU
    /// or no GPU keep the model off it, with a reason (#2251).
    #[test]
    fn metal_only_where_candle_can_run_it() {
        for macos_15 in [false, true] {
            for apple7 in [None, Some(false), Some(true)] {
                let verdict = metal_verdict(macos_15, apple7);
                assert_eq!(verdict.is_ok(), macos_15 && apple7 == Some(true), "macOS 15: {macos_15}, Apple 7: {apple7:?}");
                assert!(verdict.err().is_none_or(|why| !why.is_empty()));
            }
        }
    }

    /// candle gets Metal exactly where [`metal_usable`] says yes, on this machine's real GPU and OS (#2251): on a Mac
    /// this asks Metal, so an Intel Mac or a macOS before 15 gets the CPU and an Apple silicon Mac with macOS 15 Metal.
    #[test]
    fn the_best_device_follows_the_verdict() {
        match metal_usable() {
            Err(why) => assert!(!best_device().is_metal(), "{why}"),
            // an approved Mac whose Metal set-up still fails gets the CPU (`device_for` below covers both outcomes)
            Ok(()) => assert_eq!(best_device().is_metal(), Device::new_metal(0).is_ok()),
        }
    }

    /// A refused GPU is never set up, a GPU set up after a yes is the one used, and a set-up that fails after a yes
    /// leaves the model on the CPU instead of failing it (#2251).
    #[test]
    fn metal_set_up_only_after_a_yes_and_cpu_when_it_fails() {
        let never = || -> candle_core::Result<&str> { panic!("set up Metal after a no") };
        assert_eq!(device_for(Err("no"), never, "cpu"), "cpu");
        assert_eq!(device_for(Ok(()), || Ok("metal"), "cpu"), "metal");
        assert_eq!(device_for(Ok(()), || Err(candle_core::Error::Msg("no device".into())), "cpu"), "cpu");
    }

    /// A model folder whose checkpoint holds no tensors: enough to load with an accelerator, never to run candle.
    #[allow(clippy::unwrap_used)]
    fn empty_model(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-sam3-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut st = 2u64.to_le_bytes().to_vec();
        st.extend_from_slice(b"{}");
        std::fs::write(dir.join(WEIGHTS_FILE), st).unwrap();
        std::fs::write(dir.join("vocab.json"), "{}").unwrap();
        std::fs::write(dir.join("merges.txt"), "").unwrap();
        dir
    }

    /// Answers with `values` backbone values, all `fill`, or fails.
    struct Fake {
        values: usize,
        fill: f32,
        fail: bool,
    }

    impl BackboneAccel for Fake {
        fn forward(&self, pixels: &[f32]) -> std::result::Result<Vec<f32>, String> {
            assert_eq!(pixels.len(), 3 * INPUT * INPUT);
            if self.fail { Err("device lost".into()) } else { Ok(vec![self.fill; self.values]) }
        }
        fn device(&self) -> String {
            "Fake GPU (Vulkan)".into()
        }
    }

    const FULL: usize = vit::HIDDEN * vit::GRID * vit::GRID;

    fn with(fake: Fake) -> impl FnOnce(&WeightReader) -> std::result::Result<Box<dyn BackboneAccel>, String> {
        move |_| Ok(Box::new(fake))
    }

    #[test]
    fn the_backbone_runs_on_the_accelerator_without_loading_candle() {
        let dir = empty_model("accel");
        let m = Sam3::load_accelerated(&dir, Device::Cpu, with(Fake { values: FULL, fill: 0.25, fail: false })).unwrap();
        assert!(m.accelerated());
        assert_eq!(m.backbone_device(), "Fake GPU (Vulkan)");
        assert_eq!(m.backbone_fallback(), None);
        // an accelerator for the backbone only: the rest is candle's
        assert_eq!(m.heads_device(), "CPU");
        let enc = m.encode(&[128; 4 * 3 * 3], 4, 3).unwrap();
        assert_eq!(enc.backbone().dims(), [1, vit::HIDDEN, vit::GRID, vit::GRID]);
        assert!(m.backbone.get().is_none(), "the candle backbone was never loaded");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_accelerator_that_cannot_be_built_leaves_the_backbone_to_candle() {
        let dir = empty_model("nomake");
        // the empty checkpoint has no candle backbone: the load fails, but only after trying it
        let r = Sam3::load_accelerated(&dir, Device::Cpu, |_| Err("no adapter".into()));
        assert!(r.is_err_and(|e| !e.to_string().contains("no adapter")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A backbone of `fill`, and neck levels of the right sizes (filled with their index) for the tracker; for the
    /// detector the third level is cut short (`short`) or holds a NaN.
    struct NeckFake {
        calls: Arc<std::sync::atomic::AtomicUsize>,
        short: bool,
    }

    impl BackboneAccel for NeckFake {
        fn forward(&self, _: &[f32]) -> std::result::Result<Vec<f32>, String> {
            Ok(vec![0.5; FULL])
        }
        fn device(&self) -> String {
            "Fake GPU (Vulkan)".into()
        }
        fn runs_necks(&self) -> bool {
            true
        }
        fn neck(&self, which: NeckKind, backbone: &[f32], n: usize) -> std::result::Result<Vec<Vec<f32>>, String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            assert_eq!((backbone.len(), backbone[0]), (FULL, 0.5));
            let mut levels: Vec<Vec<f32>> = (0..n).map(|i| vec![i as f32; neck::FPN * (tracker::LOW_RES >> i).pow(2)]).collect();
            if which == NeckKind::Detector {
                if self.short {
                    levels[2].pop();
                } else {
                    levels[2][7] = f32::NAN;
                }
            }
            Ok(levels)
        }
    }

    #[test]
    fn neck_levels_come_from_the_accelerator_and_a_failing_neck_is_left_to_candle() {
        for short in [true, false] {
            let dir = empty_model(&format!("neck-{short}"));
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let fake = NeckFake { calls: calls.clone(), short };
            let m = Sam3::load_accelerated(&dir, Device::Cpu, move |_| Ok(Box::new(fake))).unwrap();
            let enc = m.encode(&[128; 4 * 3 * 3], 4, 3).unwrap();
            assert_eq!(m.heads_device(), "CPU; the necks on the GPU");
            let levels = m.accel_neck(NeckKind::Tracker, enc.backbone(), 3).unwrap().unwrap();
            for (i, (l, side)) in levels.iter().zip([288, 144, 72]).enumerate() {
                assert_eq!(l.dims(), [1, neck::FPN, side, side]);
                assert_eq!(l.flatten_all().unwrap().max(0).unwrap().to_scalar::<f32>().unwrap(), i as f32);
            }
            // a wrong level: candle's neck from then on, without asking again
            assert!(m.accel_neck(NeckKind::Detector, enc.backbone(), 3).unwrap().is_none());
            assert!(m.accel_neck(NeckKind::Detector, enc.backbone(), 3).unwrap().is_none());
            assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
            assert_eq!(m.heads_device(), "CPU; the click neck on the GPU");
            // the other neck and the backbone stay on the accelerator
            assert!(m.accel_neck(NeckKind::Tracker, enc.backbone(), 3).unwrap().is_some());
            assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 3);
            assert!(m.accelerated());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Fails as the GPU does once the app is closing (the backbone or, with a backbone of zeros, a neck).
    struct Closing {
        backbone: bool,
    }

    impl BackboneAccel for Closing {
        fn forward(&self, _: &[f32]) -> std::result::Result<Vec<f32>, String> {
            if self.backbone { Err("LightCraft is closing".into()) } else { Ok(vec![0.0; FULL]) }
        }
        fn device(&self) -> String {
            "Fake GPU (Vulkan)".into()
        }
        fn closing(&self) -> bool {
            true
        }
        fn runs_necks(&self) -> bool {
            true
        }
        fn neck(&self, _: NeckKind, _: &[f32], _: usize) -> std::result::Result<Vec<Vec<f32>>, String> {
            Err("LightCraft is closing".into())
        }
    }

    #[test]
    fn closing_is_no_accelerator_failure_and_nothing_runs_in_candle() {
        let dir = empty_model("closing");
        let m = Sam3::load_accelerated(&dir, Device::Cpu, with_closing(true)).unwrap();
        let e = m.encode(&[128; 4 * 3 * 3], 4, 3).err().unwrap();
        assert!(e.to_string().contains("LightCraft is closing"), "{e}");
        assert!(m.backbone.get().is_none(), "the candle backbone was never loaded");
        assert!(m.accelerated());
        assert_eq!((m.backbone_device().as_str(), m.backbone_fallback()), ("Fake GPU (Vulkan)", None));
        // a neck: the error, not candle's neck, and the accelerator keeps it
        let m = Sam3::load_accelerated(&dir, Device::Cpu, with_closing(false)).unwrap();
        let enc = m.encode(&[128; 4 * 3 * 3], 4, 3).unwrap();
        for which in [NeckKind::Tracker, NeckKind::Detector] {
            assert!(m.accel_neck(which, enc.backbone(), 3).is_err_and(|e| e.to_string().contains("closing")), "{which:?}");
            assert!(m.neck_levels(which, &enc).is_err_and(|e| e.to_string().contains("closing")), "{which:?}");
        }
        assert_eq!(m.heads_device(), "CPU; the necks on the GPU");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn with_closing(backbone: bool) -> impl FnOnce(&WeightReader) -> std::result::Result<Box<dyn BackboneAccel>, String> {
        move |_| Ok(Box::new(Closing { backbone }))
    }

    #[test]
    fn a_failing_or_wrong_accelerator_is_dropped_for_candle() {
        for (name, fake, why) in [
            ("fail", Fake { values: FULL, fill: 0.0, fail: true }, "device lost"),
            ("short", Fake { values: 10, fill: 0.0, fail: false }, "returned 10 values"),
            ("nan", Fake { values: FULL, fill: f32::NAN, fail: false }, "not numbers"),
        ] {
            let dir = empty_model(name);
            let m = Sam3::load_accelerated(&dir, Device::Cpu, with(fake)).unwrap();
            // the candle backbone takes over (and fails here: the checkpoint is empty)
            assert!(m.encode(&[128; 4 * 3 * 3], 4, 3).is_err(), "{name}");
            assert!(!m.accelerated(), "{name}");
            assert_eq!(m.backbone_device(), "CPU", "{name}");
            let fallback = m.backbone_fallback().unwrap();
            assert!(fallback.starts_with("Fake GPU (Vulkan) failed: ") && fallback.contains(why), "{name}: {fallback}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// What the loader refuses is not said to be usable before: the backbone in I8, unlike in F32, BF16 or F16.
    #[test]
    fn a_checkpoint_in_an_unsupported_dtype_is_not_readable() {
        for (dtype, size, clicks) in [("F32", 4, Some(true)), ("BF16", 2, Some(true)), ("F16", 2, Some(true)), ("I8", 1, None)] {
            let dir = empty_model(&format!("dtype-{dtype}"));
            let entry = format!(r#"{{"dtype":"{dtype}","shape":[1],"data_offsets":[0,{size}]}}"#);
            let header = format!(r#"{{"{FIRST_TENSOR}":{entry},"tracker_model.a":{entry}}}"#);
            std::fs::rename(weights::tests::write(&format!("dtype-{dtype}"), &header, size), dir.join(WEIGHTS_FILE)).unwrap();
            assert_eq!(has_click_decoder(&dir), clicks, "{dtype}");
            let read = WeightReader::open(&dir).unwrap().read(FIRST_TENSOR);
            assert_eq!(read.is_ok(), clicks.is_some(), "{dtype}: the loader's own answer");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// SAM 3.1's click decoder under Meta's names selects what the same numbers under the Hugging Face names do.
    #[test]
    fn metas_click_decoder_answers_as_the_hugging_face_one() {
        let (meta, hf) = ("tracker.model.interactive_sam_mask_decoder", "tracker_model.mask_decoder");
        let prompt = ("tracker.model.interactive_sam_prompt_encoder", "tracker_model.prompt_encoder");
        let mut names: Vec<(String, String, Vec<usize>)> = Vec::new();
        let mut add = |m: String, h: String, shape: &[usize]| names.push((m, h, shape.to_vec()));
        let layer = |add: &mut dyn FnMut(String, String, &[usize]), m: String, h: String, o: usize, i: &[usize]| {
            add(format!("{m}.weight"), format!("{h}.weight"), &[&[o], i].concat());
            add(format!("{m}.bias"), format!("{h}.bias"), &[o]);
        };
        for (n, k) in [("obj_score_token", 1), ("iou_token", 1), ("mask_tokens", 4)] {
            add(format!("{meta}.{n}.weight"), format!("{hf}.{n}.weight"), &[k, 256]);
        }
        for (n, out) in [("conv_s0", 32), ("conv_s1", 64)] {
            layer(&mut add, format!("{meta}.{n}"), format!("{hf}.{n}"), out, &[256, 1, 1]);
        }
        layer(&mut add, format!("{meta}.output_upscaling.1"), format!("{hf}.upscale_layer_norm"), 64, &[]);
        for (m, h, i, o) in [("0", "upscale_conv1", 256, 64), ("3", "upscale_conv2", 64, 32)] {
            add(format!("{meta}.output_upscaling.{m}.weight"), format!("{hf}.{h}.weight"), &[i, o, 2, 2]);
            add(format!("{meta}.output_upscaling.{m}.bias"), format!("{hf}.{h}.bias"), &[o]);
        }
        let heads = (0..4).map(|i| (format!("output_hypernetworks_mlps.{i}"), 32));
        for (n, out) in heads.chain([("iou_prediction_head".into(), 4), ("pred_obj_score_head".into(), 1)]) {
            for (m, h, o) in [("layers.0", "proj_in", 256), ("layers.1", "layers.0", 256), ("layers.2", "proj_out", out)] {
                layer(&mut add, format!("{meta}.{n}.{m}"), format!("{hf}.{n}.{h}"), o, &[256]);
            }
        }
        let attention = |add: &mut dyn FnMut(String, String, &[usize]), n: String, inner: usize| {
            for p in ["q_proj", "k_proj", "v_proj"] {
                layer(add, format!("{meta}.transformer.{n}.{p}"), format!("{hf}.transformer.{n}.{p}"), inner, &[256]);
            }
            layer(add, format!("{meta}.transformer.{n}.out_proj"), format!("{hf}.transformer.{n}.o_proj"), 256, &[inner]);
        };
        for l in 0..2 {
            attention(&mut add, format!("layers.{l}.self_attn"), 256);
            attention(&mut add, format!("layers.{l}.cross_attn_token_to_image"), 128);
            attention(&mut add, format!("layers.{l}.cross_attn_image_to_token"), 128);
            for k in 1..=4 {
                layer(&mut add, format!("{meta}.transformer.layers.{l}.norm{k}"), format!("{hf}.transformer.layers.{l}.layer_norm{k}"), 256, &[]);
            }
            for (m, h, i, o) in [("lin1", "proj_in", 256, 2048), ("lin2", "proj_out", 2048, 256)] {
                layer(&mut add, format!("{meta}.transformer.layers.{l}.mlp.{m}"), format!("{hf}.transformer.layers.{l}.mlp.{h}"), o, &[i]);
            }
        }
        attention(&mut add, "final_attn_token_to_image".into(), 128);
        layer(&mut add, format!("{meta}.transformer.norm_final_attn"), format!("{hf}.transformer.layer_norm_final_attn"), 256, &[]);
        for n in ["not_a_point_embed", "no_mask_embed"] {
            add(format!("{}.{n}.weight", prompt.0), format!("{}.{n}.weight", prompt.1), &[1, 256]);
        }

        // numbers that differ from tensor to tensor, the same under both names
        let numbers = |seed: usize, n: usize| -> Vec<f32> { (0..n).map(|i| ((i * 37 + seed * 101) % 211) as f32 / 1055.0 - 0.1).collect() };
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for (seed, (m, h, shape)) in names.into_iter().enumerate() {
            let v = numbers(seed, shape.iter().product());
            a.push((m, shape.clone(), v.clone()));
            b.push((h, shape, v));
        }
        a.push(("detector.backbone.vision_backbone.trunk.patch_embed.proj.weight".into(), vec![1], vec![0.0]));
        b.push((FIRST_TENSOR.into(), vec![1], vec![0.0]));
        // the clicks' positions are the image's too, not those of the video tracker (`image_pe_layer`)
        let gauss = "positional_encoding_gaussian_matrix";
        a.push((format!("tracker.model.image_pe_layer.{gauss}"), vec![2, 128], numbers(997, 256)));
        a.push((format!("{}.pe_layer.{gauss}", prompt.0), vec![2, 128], numbers(998, 256)));
        for h in ["prompt_encoder.shared_embedding", "shared_image_embedding"] {
            b.push((format!("tracker_model.{h}.positional_embedding"), vec![2, 128], numbers(998, 256)));
        }
        let points = numbers(999, 4 * 256);
        for (i, row) in points.chunks(256).enumerate() {
            a.push((format!("{}.point_embeddings.{i}.weight", prompt.0), vec![1, 256], row.to_vec()));
        }
        b.push((format!("{}.point_embed.weight", prompt.1), vec![4, 256], points));

        let answers = [("meta", a), ("hf", b)].map(|(name, tensors)| {
            let dir = empty_model(&format!("clicks-{name}"));
            std::fs::rename(weights::tests::checkpoint(&format!("clicks-{name}"), &tensors), dir.join(WEIGHTS_FILE)).unwrap();
            assert_eq!(has_click_decoder(&dir), Some(true), "{name}");
            let fake = NeckFake { calls: Default::default(), short: false };
            let mut m = Sam3::load_accelerated(&dir, Device::Cpu, move |_| Ok(Box::new(fake))).unwrap();
            let mut enc = m.encode(&[128; 4 * 3 * 3], 4, 3).unwrap();
            let clicks = [Click { x: 0.3, y: 0.6, positive: true }, Click { x: 0.8, y: 0.2, positive: false }];
            let p = m.segment_clicks(&mut enc, &clicks).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            p
        });
        let [a, b] = answers;
        assert!(a.logits.iter().any(|v| *v != a.logits[0]) && a.logits.iter().all(|v| v.is_finite()), "a mask that depends on the weights");
        assert_eq!((a.logits, a.score), (b.logits, b.score));
    }

    #[test]
    fn meta_original_checkpoint_is_named_as_such() {
        // #3378: a community mirror's `sam3.safetensors` (Meta's key names, C64 RoPE tables) saved as model.safetensors
        let dir = std::env::temp_dir().join(format!("lc-sam3-original-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let header = r#"{"detector.backbone.vision_backbone.trunk.blocks.0.attn.freqs_cis":{"dtype":"C64","shape":[2],"data_offsets":[0,16]},"tracker.sam_mask_decoder.iou_token.weight":{"dtype":"F32","shape":[2],"data_offsets":[16,24]}}"#;
        std::fs::rename(weights::tests::write("original", header, 24), dir.join(WEIGHTS_FILE)).unwrap();
        std::fs::write(dir.join("vocab.json"), "{}").unwrap();
        std::fs::write(dir.join("merges.txt"), "").unwrap();
        let err = Sam3::load_cpu(&dir).err().unwrap().to_string();
        assert!(err.contains("Meta's original checkpoint") && err.contains("facebook/sam3"), "{err}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
