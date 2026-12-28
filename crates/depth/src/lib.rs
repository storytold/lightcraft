//! Depth from one photo: Depth Anything V2 Small (Yang et al., 2024) inference in pure Rust on
//! candle. The model predicts, for every pixel, a relative inverse depth: larger is nearer, sky
//! is about 0, and neither scale nor shift is known. Depth masks need it; [`relative_depth`]
//! turns a [`Depth`] into the grid to store for them.
//!
//! The backbone is a DINOv2 ViT-S/14 (`vit`); the neck and head are a DPT decoder (`dpt`). On
//! macOS the model runs on the GPU through Metal.
//!
//! The weights are not part of LightCraft: they are the `depth-anything/Depth-Anything-V2-Small-hf`
//! checkpoint (Apache License 2.0, 99 MB), to be downloaded only when the user asks for it
//! ([`fetch`]) and verified before use.
//!
//! Ported from the Hugging Face Transformers and DINOv2 implementations (Apache-2.0); see
//! `NOTICE`. This crate is therefore licensed under the Apache License 2.0 only (not the MIT
//! option of the rest of LightCraft). No UI dependencies (L3).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(not(target_arch = "wasm32"))]
mod dpt;
#[cfg(not(target_arch = "wasm32"))]
pub mod fetch;
#[cfg(not(target_arch = "wasm32"))]
mod model;
mod relative;
mod resample;
#[cfg(not(target_arch = "wasm32"))]
mod vit;

use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
pub use model::DepthModel;
pub use relative::relative_depth;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("depth model: {0}")]
    Model(String),
    #[error("depth model not found in {0} (expected model.safetensors)")]
    Missing(PathBuf),
    #[error("the photo can't be analyzed at {0} × {1}")]
    Size(usize, usize),
    #[cfg(not(target_arch = "wasm32"))]
    #[error(transparent)]
    Candle(#[from] candle_core::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// The checkpoint file of a model directory.
pub const WEIGHTS_FILE: &str = "model.safetensors";

/// Whether `dir` holds the checkpoint.
pub fn is_model_dir(dir: &Path) -> bool {
    dir.join(WEIGHTS_FILE).is_file()
}

/// Most ViT tokens (14 × 14 pixel patches of the network's input) an analysis uses, which bounds
/// its memory.
pub const MAX_TOKENS: usize = 3600;
/// Longest edge of an image handed to the model (larger ones gain nothing: the model resamples
/// its input to about 518 pixels on the short side).
pub const MAX_INPUT_EDGE: usize = 4096;

/// What the model sees in a photo, on the grid of the network's input, row-major.
#[derive(Clone, Debug, PartialEq)]
pub struct Depth {
    pub width: usize,
    pub height: usize,
    /// Relative inverse depth: larger is nearer, sky about 0, unknown scale and shift.
    pub disparity: Vec<f32>,
}
