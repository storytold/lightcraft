//! Loading the checkpoint and running the whole model.
//!
//! Modified work (Apache License 2.0, §4(b)): written by the LightCraft contributors in 2026 after
//! the Python/PyTorch code of Hugging Face Transformers
//! (`src/transformers/models/depth_anything/modeling_depth_anything.py`, and the DPT image
//! processor's input sizing), Copyright 2024 TikTok and The HuggingFace Inc. team, licensed under
//! the Apache License, Version 2.0; translated to Rust on candle and reduced to inference of the
//! Depth Anything V2 Small checkpoint. See NOTICE.

use std::{fs::File, io::Read, path::Path};

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use sha2::{Digest, Sha256};

use crate::dpt::Dpt;
use crate::fetch::{FILES, WEIGHTS_SIZE};
use crate::resample::resize_photo;
use crate::vit::{PATCH, Vit};
use crate::{Depth, Error, MAX_INPUT_EDGE, MAX_TOKENS, Result, WEIGHTS_FILE};

/// The backbone blocks whose tokens the decoder reads.
const TAKE: [usize; 4] = [2, 5, 8, 11];
/// Target for each axis before preserving aspect ratio.
const TARGET_EDGE: f64 = 518.0;
/// ImageNet statistics the backbone's input is normalized with.
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

/// The best device here: Metal on macOS (when a GPU is available), else the CPU.
pub fn best_device() -> Device {
    #[cfg(target_os = "macos")]
    if let Ok(d) = Device::new_metal(0) {
        return d;
    }
    Device::Cpu
}

/// Keep the aspect ratio with the scale closest to 1, round to whole patches, and stay within
/// the model's token budget.
fn input_size(width: usize, height: usize) -> (usize, usize) {
    let sx = TARGET_EDGE / width.max(1) as f64;
    let sy = TARGET_EDGE / height.max(1) as f64;
    let scale = if (1.0 - sx).abs() < (1.0 - sy).abs() { sx } else { sy };
    let patches = |side: usize| (side as f64 * scale / PATCH as f64).round_ties_even().max(1.0);
    let (mut cols, mut rows) = (patches(width), patches(height));
    if cols * rows > MAX_TOKENS as f64 {
        let shrink = (MAX_TOKENS as f64 / (cols * rows)).sqrt();
        (cols, rows) = ((cols * shrink).floor().max(1.0), (rows * shrink).floor().max(1.0));
    }
    // a side held at one patch leaves the other to be cut alone
    let cols = (cols as usize).min(MAX_TOKENS);
    let rows = (rows as usize).min(MAX_TOKENS / cols.max(1));
    (cols * PATCH, rows * PATCH)
}

/// A loaded model.
pub struct DepthModel {
    device: Device,
    backbone: Vit,
    decoder: Dpt,
}

impl DepthModel {
    /// Load the checkpoint in `dir` onto the best device.
    pub fn load(dir: &Path) -> Result<Self> {
        Self::load_on(dir, best_device())
    }

    /// Verify the pinned checkpoint and load those same bytes on the chosen device.
    pub fn load_on(dir: &Path, device: Device) -> Result<Self> {
        let path = dir.join(WEIGHTS_FILE);
        if !path.is_file() {
            return Err(Error::Missing(dir.to_path_buf()));
        }
        let io_error = |e| Error::Model(format!("{}: {e}", path.display()));
        let wrong_size = || Error::Model(format!("{}: expected {WEIGHTS_SIZE} bytes", path.display()));
        let file = File::open(&path).map_err(io_error)?;
        if file.metadata().map_err(io_error)?.len() != WEIGHTS_SIZE {
            return Err(wrong_size());
        }
        let mut data = Vec::with_capacity(WEIGHTS_SIZE as usize + 1);
        file.take(WEIGHTS_SIZE + 1).read_to_end(&mut data).map_err(io_error)?;
        if data.len() != WEIGHTS_SIZE as usize {
            return Err(wrong_size());
        }
        let hash: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
        if FILES.first().and_then(|f| f.sha256) != Some(hash.as_str()) {
            return Err(Error::Model(format!("{}: checkpoint SHA-256 does not match", path.display())));
        }
        let vb = VarBuilder::from_buffered_safetensors(data, DType::F32, &device)?;
        Ok(Self { backbone: Vit::new(vb.pp("backbone"))?, decoder: Dpt::new(vb)?, device })
    }

    /// Analyze an image of `width × height` pixels (`rgb`: sRGB-encoded, 0..1, row-major).
    pub fn infer(&self, rgb: &[[f32; 3]], width: usize, height: usize) -> Result<Depth> {
        if width == 0 || height == 0 || width > MAX_INPUT_EDGE || height > MAX_INPUT_EDGE || rgb.len() != width * height {
            return Err(Error::Size(width, height));
        }
        let (in_w, in_h) = input_size(width, height);
        self.infer_planar(normalized_photo(rgb, width, height, in_w, in_h), in_w, in_h)
    }

    /// Run the network on an input that is already sized and normalized: `planes` is
    /// `3 × height × width` (red, green, blue planes, ImageNet normalization), both sides
    /// multiples of 14 and at most [`MAX_TOKENS`] patches. The result has the same size.
    pub fn infer_planar(&self, planes: Vec<f32>, width: usize, height: usize) -> Result<Depth> {
        let (cols, rows) = (width / PATCH, height / PATCH);
        let whole = width.is_multiple_of(PATCH) && height.is_multiple_of(PATCH);
        let tokens = cols.checked_mul(rows).filter(|n| (1..=MAX_TOKENS).contains(n));
        if !whole || tokens.is_none() || planes.len() != 3 * width * height {
            return Err(Error::Size(width, height));
        }
        let image = Tensor::from_vec(planes, (1, 3, height, width), &self.device)?;
        let features = self.backbone.features(&image, rows, cols, &TAKE)?;
        let disparity: Vec<f32> = self.decoder.forward(&features, rows, cols)?.flatten_all()?.to_vec1()?;
        if disparity.len() != width * height {
            return Err(Error::Model("the output has the wrong size".into()));
        }
        Ok(Depth { width, height, disparity })
    }
}

fn normalized_photo(rgb: &[[f32; 3]], width: usize, height: usize, in_w: usize, in_h: usize) -> Vec<f32> {
    let resized = resize_photo(rgb, width, height, in_w, in_h);
    // planar, normalized
    let mut planes = vec![0f32; 3 * in_w * in_h];
    for (c, plane) in planes.chunks_mut(in_w * in_h).enumerate() {
        let (mean, std) = (MEAN.get(c).copied().unwrap_or(0.5), STD.get(c).copied().unwrap_or(0.25));
        for (v, px) in plane.iter_mut().zip(&resized) {
            let value = px.get(c).copied().filter(|x| x.is_finite()).unwrap_or(0.0).clamp(0.0, 1.0);
            *v = (value - mean) / std;
        }
    }
    planes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_input_keeps_the_aspect_in_whole_patches_within_the_token_budget() {
        for (w, h) in [(6000, 4000), (4000, 6000), (640, 480), (100, 100), (4096, 8), (8, 4096), (4096, 1), (1, 1), (4096, 300)] {
            let (in_w, in_h) = input_size(w, h);
            assert!(in_w >= PATCH && in_h >= PATCH && in_w.is_multiple_of(PATCH) && in_h.is_multiple_of(PATCH), "{w}×{h}: {in_w}×{in_h}");
            assert!((in_w / PATCH) * (in_h / PATCH) <= MAX_TOKENS, "{w}×{h}: {in_w}×{in_h}");
            assert_eq!(in_w > in_h, w > h, "{w}×{h}: {in_w}×{in_h}");
        }
        // Above the target on both axes, shrink the shorter side to the target. When one
        // side is 400 and the other 600, shrinking 600 takes less scaling than enlarging 400.
        for (w, h, target_width) in [(3000, 2000, false), (2000, 3000, true), (600, 400, true), (400, 600, false), (252, 140, true)] {
            let (in_w, in_h) = input_size(w, h);
            let (target_in, other_in, target_out, other_out) = if target_width { (w, h, in_w, in_h) } else { (h, w, in_h, in_w) };
            let expected_other = other_in as f64 * (TARGET_EDGE / target_in as f64);
            assert_eq!(target_out, TARGET_EDGE as usize, "{w}×{h}: {in_w}×{in_h}");
            assert!((other_out as f64 - expected_other).abs() <= PATCH as f64 / 2.0, "{w}×{h}: {in_w}×{in_h}");
        }

        // Enlarging 300 to the target is the closer scale on this panorama, so the token cap
        // brings both axes back down while keeping the aspect within one patch of rounding.
        let (w, h) = input_size(4096, 300);
        let (cols, rows) = (w / PATCH, h / PATCH);
        assert!(cols * rows <= MAX_TOKENS && cols * (rows + 1) > MAX_TOKENS, "{w}×{h}");
        assert!((w as f64 * 300.0 / 4096.0 - h as f64).abs() < PATCH as f64, "{w}×{h}");
        assert_eq!(input_size(300, 4096), (h, w));
    }

    #[test]
    fn photo_preprocessing_uses_bicubic_before_normalization() {
        let rgb = [[0.5; 3], [0.5; 3], [1.0; 3], [1.0; 3]];
        let planes = normalized_photo(&rgb, 4, 1, 8, 1);
        // The cubic filter's negative lobe undershoots on the flat side of the transition.
        assert!(planes[2] < (0.5 - MEAN[0]) / STD[0]);
        assert!(planes[4] > planes[2]);
    }

    #[test]
    fn a_missing_checkpoint_is_an_error_that_names_the_folder() {
        let dir = std::env::temp_dir().join("lightcraft-depth-no-model");
        let error = DepthModel::load_on(&dir, Device::Cpu).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(error.contains("model.safetensors") && error.contains("lightcraft-depth-no-model"), "{error}");
    }
}
