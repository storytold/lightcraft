//! Auto tone and auto white balance, backed by `craft_develop::auto`.

use lightcraft_develop::DevelopSettings;
use lightcraft_raster::Rgb32f;

use crate::SourceInfo;

pub use craft_develop::auto::AutoTone;

/// The scene's log-average luminance under the current white balance, in EV relative to middle grey.
pub fn scene_log_mean(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Option<f64> {
    craft_develop::auto::scene_log_mean(
        &crate::bridge::to_craft_rgb32f(src),
        &crate::bridge::to_craft_wb_source(info),
        &crate::bridge::to_craft_settings(s),
    )
}

/// Auto tone settings for `src`.
pub fn auto_tone(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> AutoTone {
    craft_develop::auto::auto_tone(
        &crate::bridge::to_craft_rgb32f(src),
        &crate::bridge::to_craft_wb_source(info),
        &crate::bridge::to_craft_settings(s),
    )
}

/// Auto B&W mix for `src`.
pub fn auto_bw_mix(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> [f64; 8] {
    craft_develop::auto::auto_bw_mix(
        &crate::bridge::to_craft_rgb32f(src),
        &crate::bridge::to_craft_wb_source(info),
        &crate::bridge::to_craft_settings(s),
    )
}

/// Auto white balance `(temp, tint)` for `src`.
pub fn auto_wb(src: &Rgb32f, info: &SourceInfo) -> (f64, f64) {
    let craft_src = crate::bridge::to_craft_rgb32f(src);
    let wb_src = crate::bridge::to_craft_wb_source(info);
    let neutral = |rgb: [f64; 3]| {
        let cc = info.camera_color.as_deref()?;
        lightcraft_raw::color::neutral_white(&cc.tags, cc.developed_for, rgb).map(crate::bridge::to_craft_xy)
    };
    let cb: Option<&dyn Fn([f64; 3]) -> Option<craft_color_transform::Xy>> =
        (info.camera_color.is_some() && info.raw && !info.relative_wb).then_some(&neutral);
    craft_develop::auto::auto_wb_with(&craft_src, &wb_src, cb)
}

/// Current white balance `(temp, tint)` for `info` and `s`.
pub fn current_wb(info: &SourceInfo, s: &DevelopSettings) -> (f64, f64) {
    craft_develop::auto::current_wb(&crate::bridge::to_craft_wb_source(info), &crate::bridge::to_craft_settings(s))
}

/// Smallest colour cast Auto Fix corrects: a white balance closer than this to the current one
/// (in mireds, and in tint units) is left as it is, so a photo that is already neutral, or one
/// fixed before, keeps its white balance.
const CAST_MIRED: f64 = 8.0;
const CAST_TINT: f64 = 4.0;

/// Auto Fix: light and colour in one step. The colour cast is neutralised with [`auto_wb`] when it
/// is clear enough (see [`CAST_MIRED`]), then the tone of Auto Settings ([`auto_tone`]) is worked
/// out under that white balance. Applying it again changes nothing: the white balance it chose is
/// within the threshold of itself, and the tone depends only on the pixels and the white balance.
pub fn auto_fix(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> DevelopSettings {
    let mut d = s.clone();
    let (temp, tint) = auto_wb(src, info);
    let (now_temp, now_tint) = current_wb(info, s);
    let mired = |t: f64| 1.0e6 / t.max(1.0);
    let cast = (mired(temp) - mired(now_temp)).abs() >= CAST_MIRED || (tint - now_tint).abs() >= CAST_TINT;
    if cast && temp.is_finite() && tint.is_finite() {
        crate::local::normalize_wb(&mut d, info);
        d.wb.mode = lightcraft_develop::WbMode::Auto;
        d.wb.temp = temp.clamp(2000.0, 50000.0);
        d.wb.tint = tint.clamp(-150.0, 150.0);
    }
    let a = auto_tone(src, info, &d);
    d.light.exposure = a.exposure;
    d.light.contrast = a.contrast;
    d.light.highlights = a.highlights;
    d.light.shadows = a.shadows;
    d.light.whites = a.whites;
    d.light.blacks = a.blacks;
    d.color.vibrance = a.vibrance;
    d.color.saturation = a.saturation;
    d
}
