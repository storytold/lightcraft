//! Depth Anything's decoder (a DPT neck and head). The neck turns the backbone's four token grids
//! into feature maps at 4, 2, 1 and ½ times the grid and fuses them from the coarsest up; the head
//! enlarges the result to the input's size and predicts the inverse depth.
//!
//! Modified work (Apache License 2.0, §4(b)): written by the LightCraft contributors in 2026 after
//! the Python/PyTorch code of Hugging Face Transformers
//! (`src/transformers/models/depth_anything/modeling_depth_anything.py`), Copyright 2024 TikTok
//! and The HuggingFace Inc. team, licensed under the Apache License, Version 2.0; translated to
//! Rust on candle and reduced to inference of the Depth Anything V2 Small configuration. See
//! NOTICE.

use candle_core::{Module, Tensor};
use candle_nn::{Conv2d, Conv2dConfig, ConvTranspose2d, ConvTranspose2dConfig, VarBuilder};

use crate::vit::{HIDDEN, PATCH};
use crate::{Error, Result};

/// Channels of the four reassembled levels, finest first.
const CHANNELS: [usize; 4] = [48, 96, 192, 384];
/// Channels of the fused features.
const FUSION: usize = 64;
/// Channels of the head's last hidden layer.
const HEAD: usize = 32;

fn conv3(cin: usize, cout: usize, vb: VarBuilder) -> Result<Conv2d> {
    Ok(candle_nn::conv2d(cin, cout, 3, Conv2dConfig { padding: 1, ..Default::default() }, vb)?)
}

fn conv1(cin: usize, cout: usize, vb: VarBuilder) -> Result<Conv2d> {
    Ok(candle_nn::conv2d(cin, cout, 1, Conv2dConfig::default(), vb)?)
}

/// How a level's token grid is resampled.
enum Resize {
    /// By the transposed convolution's stride.
    Up(ConvTranspose2d),
    Keep,
    /// Halved (rounding up).
    Down(Conv2d),
}

struct Reassemble {
    projection: Conv2d,
    resize: Resize,
}

impl Reassemble {
    fn new(level: usize, channels: usize, vb: VarBuilder) -> Result<Self> {
        let up = |factor: usize| -> Result<Resize> {
            let config = ConvTranspose2dConfig { stride: factor, ..Default::default() };
            Ok(Resize::Up(candle_nn::conv_transpose2d(channels, channels, factor, config, vb.pp("resize"))?))
        };
        let resize = match level {
            0 => up(4)?,
            1 => up(2)?,
            2 => Resize::Keep,
            _ => {
                let config = Conv2dConfig { stride: 2, padding: 1, ..Default::default() };
                Resize::Down(candle_nn::conv2d(channels, channels, 3, config, vb.pp("resize"))?)
            }
        };
        Ok(Self { projection: conv1(HIDDEN, channels, vb.pp("projection"))?, resize })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let x = self.projection.forward(x)?;
        Ok(match &self.resize {
            Resize::Up(up) => up.forward(&x)?,
            Resize::Keep => x,
            Resize::Down(down) => down.forward(&x)?,
        })
    }
}

/// `x + conv(relu(conv(relu(x))))`.
struct Residual {
    a: Conv2d,
    b: Conv2d,
}

impl Residual {
    fn new(vb: VarBuilder) -> Result<Self> {
        Ok(Self { a: conv3(FUSION, FUSION, vb.pp("convolution1"))?, b: conv3(FUSION, FUSION, vb.pp("convolution2"))? })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let y = self.b.forward(&self.a.forward(&x.relu()?)?.relu()?)?;
        Ok((x + y)?)
    }
}

struct Fusion {
    projection: Conv2d,
    residual1: Residual,
    residual2: Residual,
}

impl Fusion {
    fn new(vb: VarBuilder) -> Result<Self> {
        Ok(Self {
            projection: conv1(FUSION, FUSION, vb.pp("projection"))?,
            residual1: Residual::new(vb.pp("residual_layer1"))?,
            residual2: Residual::new(vb.pp("residual_layer2"))?,
        })
    }

    /// Add `level` (absent for the coarsest) to `x` and resize to `size`.
    fn forward(&self, x: &Tensor, level: Option<&Tensor>, size: (usize, usize)) -> Result<Tensor> {
        let x = match level {
            Some(level) => {
                let (_, _, h, w) = x.dims4()?;
                let level = if level.dims() == x.dims() { level.clone() } else { level.upsample_bilinear2d(h, w, false)? };
                (x + self.residual1.forward(&level)?)?
            }
            None => x.clone(),
        };
        let x = self.residual2.forward(&x)?.upsample_bilinear2d(size.0, size.1, true)?;
        Ok(self.projection.forward(&x)?)
    }
}

pub struct Dpt {
    reassemble: Vec<Reassemble>,
    convs: Vec<Conv2d>,
    fusion: Vec<Fusion>,
    head1: Conv2d,
    head2: Conv2d,
    head3: Conv2d,
}

impl Dpt {
    pub fn new(vb: VarBuilder) -> Result<Self> {
        let neck = vb.pp("neck");
        let reassemble = CHANNELS
            .into_iter()
            .enumerate()
            .map(|(i, c)| Reassemble::new(i, c, neck.pp(format!("reassemble_stage.layers.{i}"))))
            .collect::<Result<Vec<_>>>()?;
        let convs = CHANNELS
            .into_iter()
            .enumerate()
            .map(|(i, c)| {
                let config = Conv2dConfig { padding: 1, ..Default::default() };
                Ok(candle_nn::conv2d_no_bias(c, FUSION, 3, config, neck.pp(format!("convs.{i}")))?)
            })
            .collect::<Result<Vec<_>>>()?;
        let fusion = (0..CHANNELS.len()).map(|i| Fusion::new(neck.pp(format!("fusion_stage.layers.{i}")))).collect::<Result<Vec<_>>>()?;
        Ok(Self {
            reassemble,
            convs,
            fusion,
            head1: conv3(FUSION, FUSION / 2, vb.pp("head.conv1"))?,
            head2: conv3(FUSION / 2, HEAD, vb.pp("head.conv2"))?,
            head3: conv1(HEAD, 1, vb.pp("head.conv3"))?,
        })
    }

    /// The inverse depth, `[1, rows · 14, cols · 14]`, from the backbone's four token grids
    /// (`[1, hidden, rows, cols]`, shallowest first).
    pub fn forward(&self, features: &[Tensor], rows: usize, cols: usize) -> Result<Tensor> {
        if features.len() != CHANNELS.len() {
            return Err(Error::Model("the backbone gave the wrong number of features".into()));
        }
        let mut levels = Vec::with_capacity(CHANNELS.len());
        for ((feature, reassemble), conv) in features.iter().zip(&self.reassemble).zip(&self.convs) {
            levels.push(conv.forward(&reassemble.forward(feature)?)?);
        }
        // coarsest first; each step ends at the next level's size, the last at twice its own
        let mut fused: Option<Tensor> = None;
        for (step, fusion) in self.fusion.iter().enumerate() {
            let i = CHANNELS.len() - 1 - step;
            let level = levels.get(i).ok_or_else(|| Error::Model("a feature level is missing".into()))?;
            let size = match i.checked_sub(1).and_then(|next| levels.get(next)) {
                Some(next) => {
                    let (_, _, h, w) = next.dims4()?;
                    (h, w)
                }
                None => {
                    let (_, _, h, w) = level.dims4()?;
                    (h * 2, w * 2)
                }
            };
            fused = Some(match &fused {
                Some(x) => fusion.forward(x, Some(level), size)?,
                None => fusion.forward(level, None, size)?,
            });
        }
        let fused = fused.ok_or_else(|| Error::Model("the neck produced nothing".into()))?;
        let x = self.head1.forward(&fused)?.upsample_bilinear2d(rows * PATCH, cols * PATCH, true)?;
        let x = self.head2.forward(&x)?.relu()?;
        Ok(self.head3.forward(&x)?.relu()?.squeeze(1)?)
    }
}
