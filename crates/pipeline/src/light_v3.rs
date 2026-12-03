//! Process V4's Contrast and Blacks on the camera-look path, backed by `craft_develop::light_v3`.

use std::ops::Deref;

use lightcraft_develop::DevelopSettings;

use crate::SourceInfo;

pub use craft_develop::light_v3::{FITS, Fit, LUT_N, Mode, Operator, PRO_Y, Unpacked, law, prophoto_matrices};

/// The active operators of a render, in order (Contrast, Blacks), and the conversions to
/// and from the space they work in.
#[derive(Clone, Debug)]
pub struct LightOps(pub craft_develop::light_v3::LightOps);

impl Deref for LightOps {
    type Target = craft_develop::light_v3::LightOps;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Whether `s` renders `info` with the V4 operators (except Apple ProRAW in process V17, whose
/// Contrast and Blacks run inside [`crate::proraw`]).
pub fn applies(s: &DevelopSettings, info: &SourceInfo) -> bool {
    // a raw on the fitted default curve (process V18) has a camera curve too, even when no tone was fitted to its JPEG
    let camera_curve = info.camera_tone.is_some() || crate::default_tone::for_source(s, info).is_some();
    crate::proraw::active(s, info).is_none() && craft_develop::light_v3::applies(&crate::bridge::to_craft_settings(s), info.raw, camera_curve)
}

impl LightOps {
    pub fn new(s: &DevelopSettings, info: &SourceInfo) -> Option<LightOps> {
        if crate::proraw::active(s, info).is_some() {
            return None;
        }
        craft_develop::light_v3::LightOps::new(&crate::bridge::to_craft_settings(s), info.raw, info.camera_tone.is_some()).map(LightOps)
    }
}

/// CPU preview tables for per-channel operations, built once per render.
pub(crate) struct PreviewOps(craft_develop::light_v3::PreviewOps);

impl Deref for PreviewOps {
    type Target = craft_develop::light_v3::PreviewOps;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PreviewOps {
    pub(crate) fn new(exact: &LightOps, encode: &impl Fn(f32) -> f32) -> Option<Self> {
        craft_develop::light_v3::PreviewOps::new(&exact.0, encode).map(PreviewOps)
    }
}
