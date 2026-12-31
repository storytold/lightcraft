//! Process V54's Saturation: every colour moves away from its own grey, or towards it, by the slider's percentage in
//! linear light. `docs/saturation-stage.md` has the rule and where it comes from.
//!
//! Up to V48, and in black & white (where Saturation only weighs the B&W Mix), Saturation scales OkLCh chroma instead
//! (`ColorOps::saturation`).

use lightcraft_develop::{DevelopSettings, Process};

use crate::default_tone::{matrices, mul3};
use crate::light_v3::PRO_Y;

/// Saturation resolved once per render; the CPU and the GPU kernel (`finish.wgsl::saturation_stage`) both read it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SaturationStage {
    /// The slider, −1..1. It can be 0: the masks' own amounts take the rule too.
    pub amount: f32,
}

impl SaturationStage {
    /// The stage of `s`: a colour photo from process V54.
    pub fn new(s: &DevelopSettings) -> Option<SaturationStage> {
        let on = s.process.process() >= Process::V54 && !crate::is_bw(s);
        on.then_some(SaturationStage { amount: (s.color.saturation / 100.0) as f32 })
    }

    /// The stage on display-linear Rec.2020, with the masks' amount `local` added to the slider.
    #[inline]
    pub fn apply(&self, rgb: [f32; 3], local: f32) -> [f32; 3] {
        let k = (1.0 + self.amount + local).max(0.0);
        if k == 1.0 {
            return rgb;
        }
        let (to, from) = matrices();
        mul3(from, rule(mul3(to, rgb), k))
    }
}

/// Each channel of linear ProPhoto `p` at `k` times its distance from the colour's luminance. A channel stops at 0, or
/// where it was if it was below 0 already, so leaving 0 on the slider never jumps.
#[inline]
fn rule(p: [f32; 3], k: f32) -> [f32; 3] {
    let y = p[0] * PRO_Y[0] + p[1] * PRO_Y[1] + p[2] * PRO_Y[2];
    p.map(|v| (y + k * (v - y)).max(v.min(0.0)))
}

#[cfg(test)]
#[path = "saturation_stage_tests.rs"]
mod tests;
