//! The feature pyramid (`Sam3VisionNeck`): the backbone's 72 × 72 map at the three scales
//! the heads use (288, 144 and 72 per side), each projected to 256 channels. SAM 3 has a fourth one (36), SAM 3.1 doesn't.
//!
//! Modified work (Apache License 2.0, §4(b)): ported by the LightCraft contributors in 2026 from
//! the Python/PyTorch SAM 3 code of Hugging Face Transformers (`models/sam3/modeling_sam3.py`), Copyright The HuggingFace
//! Team and Meta Platforms, Inc.; translated to Rust on candle and restructured. See NOTICE.

use candle_core::{Module, Tensor};
use candle_nn::{Conv2d, Conv2dConfig, ConvTranspose2d, ConvTranspose2dConfig, VarBuilder};

use crate::vit::HIDDEN;
use crate::{Result, cpu};

pub const FPN: usize = 256;

enum Scale {
    /// Two 2× transposed convolutions with GELU between (4×).
    Up4(ConvTranspose2d, ConvTranspose2d),
    Up2(ConvTranspose2d),
    Same,
}

struct Level {
    scale: Scale,
    proj1: Conv2d,
    proj2: Conv2d,
}

pub struct Neck {
    levels: Vec<Level>,
}

impl Neck {
    /// `vb` at `…neck` (detector) or `tracker_neck`.
    pub fn new(vb: VarBuilder) -> Result<Self> {
        let up = ConvTranspose2dConfig { stride: 2, ..Default::default() };
        let mut levels = Vec::new();
        for (i, factor) in [4.0f32, 2.0, 1.0].into_iter().enumerate() {
            let l = vb.pp(format!("fpn_layers.{i}"));
            let s = l.pp("scale_layers");
            let (scale, inter) = if factor == 4.0 {
                let a = candle_nn::conv_transpose2d(HIDDEN, HIDDEN / 2, 2, up, s.pp("0"))?;
                let b = candle_nn::conv_transpose2d(HIDDEN / 2, HIDDEN / 4, 2, up, s.pp("2"))?;
                (Scale::Up4(a, b), HIDDEN / 4)
            } else if factor == 2.0 {
                (Scale::Up2(candle_nn::conv_transpose2d(HIDDEN, HIDDEN / 2, 2, up, s.pp("0"))?), HIDDEN / 2)
            } else {
                (Scale::Same, HIDDEN)
            };
            levels.push(Level {
                scale,
                proj1: candle_nn::conv2d(inter, FPN, 1, Conv2dConfig::default(), l.pp("proj1"))?,
                proj2: candle_nn::conv2d(FPN, FPN, 3, Conv2dConfig { padding: 1, ..Default::default() }, l.pp("proj2"))?,
            });
        }
        Ok(Self { levels })
    }

    /// `x`: the backbone's `[1, 1024, 72, 72]`; `n`: how many levels (from the finest) to compute.
    pub fn forward(&self, x: &Tensor, n: usize) -> Result<Vec<Tensor>> {
        let mut out = Vec::with_capacity(n);
        for l in self.levels.iter().take(n) {
            let cpu = x.device().is_cpu();
            let y = match &l.scale {
                Scale::Up4(a, b) if cpu => cpu::upsample2(&cpu::upsample2(x, a, true)?, b, false)?,
                Scale::Up4(a, b) => b.forward(&a.forward(x)?.gelu_erf()?)?,
                Scale::Up2(a) if cpu => cpu::upsample2(x, a, false)?,
                Scale::Up2(a) => a.forward(x)?,
                Scale::Same => x.clone(),
            };
            out.push(l.proj2.forward(&l.proj1.forward(&y)?)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use candle_core::{DType, Device};

    use super::*;

    #[test]
    fn three_levels_are_enough_for_a_neck() {
        // SAM 3.1's necks have no fourth level
        let mut t: HashMap<String, Tensor> = HashMap::new();
        let mut add = |name: &str, shape: &[usize], bias: usize| {
            t.insert(format!("fpn_layers.{name}.weight"), Tensor::zeros(shape, DType::F32, &Device::Cpu).unwrap());
            t.insert(format!("fpn_layers.{name}.bias"), Tensor::zeros(bias, DType::F32, &Device::Cpu).unwrap());
        };
        add("0.scale_layers.0", &[HIDDEN, HIDDEN / 2, 2, 2], HIDDEN / 2);
        add("0.scale_layers.2", &[HIDDEN / 2, HIDDEN / 4, 2, 2], HIDDEN / 4);
        add("1.scale_layers.0", &[HIDDEN, HIDDEN / 2, 2, 2], HIDDEN / 2);
        for (i, inter) in [HIDDEN / 4, HIDDEN / 2, HIDDEN].into_iter().enumerate() {
            add(&format!("{i}.proj1"), &[FPN, inter, 1, 1], FPN);
            add(&format!("{i}.proj2"), &[FPN, FPN, 3, 3], FPN);
        }
        let neck = Neck::new(VarBuilder::from_tensors(t, DType::F32, &Device::Cpu)).unwrap();
        let x = Tensor::zeros((1, HIDDEN, 2, 2), DType::F32, &Device::Cpu).unwrap();
        let sides: Vec<usize> = neck.forward(&x, 3).unwrap().iter().map(|l| l.dim(3).unwrap()).collect();
        assert_eq!(sides, [8, 4, 2]);
    }
}
