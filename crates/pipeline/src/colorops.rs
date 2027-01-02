//! Colour tools in OkLCh on display-linear Rec.2020 values, backed by `craft_develop::colorops`.

use std::ops::Deref;

use lightcraft_color::Mat3;
use lightcraft_color::perceptual::{oklab_from_2020, oklab_to_2020};
use lightcraft_develop::{Calibration, ChannelMixer, DevelopSettings, MAX_POINT_COLORS, MixRow, PointColor, Process, Treatment};

pub use craft_develop::colorops::{
    CALIB_HUE, CALIB_SAT, POINT_WORDS, PointK, SHADOW_TINT, WheelK, band_hues, band_weights, calibrate, oklch_hue_of_srgb_hue,
};

/// The samples of a mask's Point Color that change something, resolved for the per-pixel stage.
pub(crate) fn mask_point_ks(points: &[PointColor]) -> Vec<PointK> {
    points.iter().take(MAX_POINT_COLORS).filter(|p| !p.is_neutral()).map(|p| PointK::new(&crate::bridge::to_craft_point_color(p))).collect()
}

/// `lch` (OkLCh, hue in radians), the colour entering a mask's Point Color stage, moved by the mask's samples `points`
/// one after another as the render folds them, before the mask's alpha mixes the result in: what a further sample of
/// the mask sees.
pub fn mask_point_input(points: &[PointColor], lch: [f32; 3]) -> [f32; 3] {
    mask_point_ks(points).iter().fold(lch, |lch, k| k.apply(lch))
}

/// The operation whose input a targeted adjustment or picker needs.
#[derive(Clone, Copy, PartialEq)]
pub enum ColorInput {
    Mixer,
    /// A new Point Color entry follows any existing entries.
    Point,
    Bw,
    /// The masks' own Point Color: after the photo's colour tools, and the Point Color the masks in the settings hold.
    /// In colour, like [`sample_grading`].
    MaskPoint,
}

/// OkLCh from mean OkLab over a 3×3 footprint of the SDR proxy, at normalized photo coordinates.
/// Sample in working space before output gamut mapping, encoding and dithering.
pub fn sample(
    src: &lightcraft_raster::Rgb32f,
    info: &crate::SourceInfo,
    settings: &DevelopSettings,
    pos: lightcraft_geom::Point,
    input: ColorInput,
) -> Result<[f32; 3], String> {
    sample_target(src, info, settings, pos, Target::Color(input))
}

/// [`sample`] for the colour entering Color Grading, with the photo's other colour tools applied.
/// Imported looks contribute their edits in colour, including the mixer. Built-in monochrome profiles use the
/// default colour profile for this sample. Grading and black & white conversion are left out.
pub fn sample_grading(
    src: &lightcraft_raster::Rgb32f,
    info: &crate::SourceInfo,
    settings: &DevelopSettings,
    pos: lightcraft_geom::Point,
) -> Result<[f32; 3], String> {
    sample_target(src, info, settings, pos, Target::Grading)
}

/// What [`sample_target`] reads: a public [`ColorInput`], or the input to Color Grading.
#[derive(Clone, Copy, PartialEq)]
enum Target {
    Color(ColorInput),
    Grading,
}

fn sample_target(
    src: &lightcraft_raster::Rgb32f,
    info: &crate::SourceInfo,
    settings: &DevelopSettings,
    pos: lightcraft_geom::Point,
    target: Target,
) -> Result<[f32; 3], String> {
    use crate::finish::{FinishParams, FinishParamsInput, Stop, finish_with};
    use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020};
    let color = |input: ColorInput| target == Target::Color(input);
    let mask_point = color(ColorInput::MaskPoint);
    let req = crate::RenderRequest::fit(384, 384);
    // Color Grading and a mask's Point Color are picked in colour, whatever the photo's treatment and profile.
    let in_color = target == Target::Grading || mask_point;
    let mut effective = settings.effective();
    if in_color && (effective.profile.id == "lc.mono" || effective.profile.id.starts_with("lc.bw.")) {
        effective.to_mut().profile.id = "lc.color".into();
    }
    let rendition = crate::settings_for(&effective, &req);
    crate::check_brush_budget(src, info, &rendition, &req)?;
    let plan = crate::plan(src, info, &rendition, &req);
    let p = crate::prepare_for_finish(src, info, &plan, &req);
    let (w, h) = (plan.w, plan.h);
    let mut resolved = plan.settings;
    // An imported look can set B&W treatment. Build the colour stages with its other edits still applied.
    if in_color && resolved.treatment == Treatment::Bw {
        resolved.to_mut().treatment = Treatment::Color;
    }
    let mut fp = FinishParams::new(FinishParamsInput {
        settings: &resolved,
        frame: &plan.frame,
        info,
        image_size: (w, h),
        px_per_long: p.px_per_long,
        air_pre: p.air,
        hs_range: p.hs_range,
        space: req.space,
        draft: req.quality == crate::Quality::Draft,
        profile_look_applied: plan.profile_look_applied,
    });
    // Truncate after profile expansion, which can itself add curves, mixer edits and grading.
    let ops = &mut fp.ops.ops;
    ops.bw = None;
    if !mask_point {
        ops.grading = None;
    }
    if color(ColorInput::Point) {
        ops.vibrance = 0.;
        ops.saturation = 0.;
        fp.ops.measured_saturation = None;
    }
    // V22's Colour Grading acts after every target except a mask's Point Color
    if !mask_point {
        fp.ops.measured_grading = None;
    }
    let stop = match target {
        Target::Color(input) => Stop::Color(input),
        Target::Grading => Stop::Grading,
    };
    let pixels = finish_with(&p, &fp, false, stop, |_, _, rgb| rgb);
    let q = plan.frame.norm_to_out(w, h).apply(pos);
    let bw = color(ColorInput::Bw);
    let mut lab = [0.; 3];
    let mut direction = [0.; 2];
    for dy in -1..=1 {
        for dx in -1..=1 {
            let x = (q.x.floor() + dx as f64).clamp(0., (w - 1) as f64) as usize;
            let y = (q.y.floor() + dy as f64).clamp(0., (h - 1) as f64) as usize;
            let value = pixels[y * w + x];
            let v = if bw {
                // The B&W stop carries OkLCh, including hue at zero chroma.
                let [l, c, h] = value;
                let (sin, cos) = h.sin_cos();
                direction[0] += cos;
                direction[1] += sin;
                [l, c * cos, c * sin]
            } else {
                oklab_from_2020(value)
            };
            for i in 0..3 {
                lab[i] += v[i] / 9.;
            }
        }
    }
    let mut lch = lab_to_lch(lab);
    // Keep the usual chroma-weighted mean whenever it has a direction.
    // For an entirely desaturated patch use the circular mean of the hues.
    if bw && lch[1] == 0.0 {
        lch[2] = direction[1].atan2(direction[0]);
    }
    Ok(lch)
}

/// The colour tools' parameters, resolved once per render (fields are read by the GPU kernel).
#[derive(Clone, Debug)]
pub struct ColorOps {
    pub ops: craft_develop::colorops::ColorOps,
    /// Process V54's Saturation, with the masks' (`ops.saturation` is then 0).
    pub measured_saturation: Option<crate::saturation_stage::SaturationStage>,
    /// Process V22's Colour Grading from its fitted model (`ops.grading` is `None` from V22 on).
    pub measured_grading: Option<crate::grading_stage::GradingStage>,
}

impl Deref for ColorOps {
    type Target = craft_develop::colorops::ColorOps;

    fn deref(&self) -> &Self::Target {
        &self.ops
    }
}

impl ColorOps {
    /// The shared renderer exposes only final RGB. Stop in OkLCh at its B&W
    /// weights, before the neutral conversion can discard the band angle.
    pub(crate) fn bw_input(&self, rgb: [f32; 3], local_sat: f32, local_hue: f32) -> [f32; 3] {
        use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020};
        use std::f32::consts::{PI, TAU};

        let [mut l, mut c, mut h] = lab_to_lch(oklab_from_2020(rgb));
        if self.mixer {
            let weights = band_weights(h);
            let mix = |row: &[f32; 8]| weights.iter().zip(row).map(|(w, v)| w * v).sum::<f32>();
            let amount = (c / 0.12).min(1.);
            h += mix(&self.hue) * amount;
            c *= (1. + mix(&self.sat)).max(0.);
            l += mix(&self.lum) * amount * l.max(0.05).sqrt();
        }
        for point in &self.points {
            [l, c, h] = point.apply([l, c, h]);
        }
        if self.vibrance != 0. {
            let low = 1. - (c / 0.22).clamp(0., 1.);
            let angle = (h - self.skin + PI).rem_euclid(TAU) - PI;
            let skin = if self.vibrance > 0. { 1. - 0.6 * (-(angle / 0.35).powi(2)).exp() } else { 1. };
            c *= (1. + self.vibrance * low * low * skin * 1.2).max(0.);
        }
        let saturation = self.measured_saturation.map_or(self.saturation, |k| k.amount);
        [l, c * (1. + saturation + local_sat).max(0.), h + local_hue]
    }

    pub fn new(s: &DevelopSettings) -> ColorOps {
        let mut ops = craft_develop::colorops::ColorOps::new(&crate::bridge::to_craft_settings(s));
        if let Some((wheels, _, _)) = ops.grading.as_mut() {
            wheels[3] = global_wheel(wheels[3], s.process.process());
        }
        // from process V22 the colour stage applies the mixer (`crate::mixer_stage`)
        ops.mixer &= s.process.process() < Process::V22;
        // and Colour Grading from its fitted model (`crate::grading_stage`), last, as the earlier grading
        if s.process.process() >= Process::V22 {
            ops.grading = None;
        }
        // from process V54 Saturation is its own stage (`crate::saturation_stage`), after the other tools and before grading
        let measured_saturation = crate::saturation_stage::SaturationStage::new(s);
        if measured_saturation.is_some() {
            ops.saturation = 0.0;
        }
        ColorOps { ops, measured_saturation, measured_grading: crate::grading_stage::GradingStage::new(s) }
    }

    pub fn is_identity(&self) -> bool {
        self.ops.is_identity() && self.measured_saturation.is_none_or(|k| k.amount == 0.0) && self.measured_grading.is_none()
    }

    /// The colour tools on linear Rec.2020, then V54's Saturation and V22's Colour Grading. `local_sat` (−1..1) and
    /// `local_hue` (radians) come from masks.
    #[inline]
    pub fn apply(&self, rgb: [f32; 3], local_sat: f32, local_hue: f32) -> [f32; 3] {
        let out = match &self.measured_saturation {
            Some(k) => k.apply(self.ops.apply(rgb, 0.0, local_hue), local_sat),
            None => self.ops.apply(rgb, local_sat, local_hue),
        };
        match &self.measured_grading {
            Some(g) => oklab_to_2020(g.apply(oklab_from_2020(out))),
            None => out,
        }
    }
}

/// How much of V6's tint the global colour-grading wheel keeps under V13.
pub const GLOBAL_WHEEL_V13: f32 = 0.45;

/// The global wheel `k`: from V13 its tint is [`GLOBAL_WHEEL_V13`] of the other wheels' at the same saturation. On
/// Lightroom exports of real edits with Global saturation 10 (three photos) and 16 (one), V6 left the photos about
/// +2 b* and up to +2.8 a* warmer than the exports, and 0.4 to 0.6 of the tint cancels it; the shadows and
/// highlights wheels measured right as they are (Highlights 23 got further from the exports when halved). Its
/// luminance is unchanged.
fn global_wheel(k: WheelK, process: Process) -> WheelK {
    if process >= Process::V13 { WheelK { a: k.a * GLOBAL_WHEEL_V13, b: k.b * GLOBAL_WHEEL_V13, ..k } } else { k }
}

/// The calibration panel's primaries as a white-preserving 3×3 matrix on linear Rec.2020.
pub fn calibration_matrix(c: &Calibration) -> Option<[[f32; 3]; 3]> {
    craft_develop::colorops::calibration_matrix(&crate::bridge::to_craft_calibration(c))
}

/// The channel mixer as a 3×3 matrix on linear Rec.2020 (row-major: output channel × input channel, the percentages
/// over 100). `None` for the identity, or when a value isn't finite.
pub fn channel_mixer_matrix(m: &ChannelMixer) -> Option<[[f32; 3]; 3]> {
    let rows = m.rows();
    if m.is_identity() || rows.iter().flatten().any(|v| !v.is_finite()) {
        return None;
    }
    Some(rows.map(|r| r.map(|v| (v.clamp(-200.0, 200.0) / 100.0) as f32)))
}

/// The matrix the scene-linear colour step applies: the channel mixer first, then the calibration primaries, each
/// only when its section is on. `None` when both are neutral or off, so an untouched photo renders as before.
pub fn scene_colour_matrix(s: &DevelopSettings) -> Option<[[f32; 3]; 3]> {
    let calib = if s.section_enabled("calibration") { calibration_matrix(&s.calibration) } else { None };
    let mixer = if s.section_enabled("channelMixer") { channel_mixer_matrix(&s.channel_mixer) } else { None };
    match (calib, mixer) {
        (Some(c), Some(m)) => Some(std::array::from_fn(|r| std::array::from_fn(|col| (0..3).map(|k| c[r][k] * m[k][col]).sum()))),
        (c, m) => c.or(m),
    }
}

/// What the spot-dependent refusals of [`mixer_neutral`] say: one message the UI can translate and
/// the user act on.
pub const MIXER_NEUTRAL_ERROR: &str = "This spot can't be made neutral: pick a brighter, less saturated area";

/// What a mixer that no spot can fix refuses with: the rows can't be inverted, or the gains'
/// direction `M⁻¹ · [1,1,1]` has a non-positive part (so every spot's gains come out non-positive).
/// Picking elsewhere can't help — the mixer has to change or be reset (issue #2158).
pub const MIXER_IMPOSSIBLE_ERROR: &str =
    "The Channel Mixer's current mix can't be made neutral at any spot: change or reset the mixer, then pick again";

/// The Rec.2020 luminance weights, as the tone map reads them.
fn luminance(c: [f64; 3]) -> f64 {
    c[0] * 0.2627 + c[1] * 0.6780 + c[2] * 0.0593
}

/// The channel mixer that makes a sampled colour come out neutral — white balance at the mixer's
/// input (issue #2158, for infrared foliage). With `m` the mixer as it renders and `c` the colour at
/// the mixer's input (linear Rec.2020: the sample with the photo's current white balance already
/// applied), the new mixer is `M · diag(g)` where `g` are input gains, so a mix already set (a
/// red/blue swap) is kept: `M · diag(g) · c` is neutral when `g ⊙ c` is proportional to
/// `M⁻¹ · [1,1,1]`. `calib` is the calibration matrix the render will apply after the mixer (row-
/// major, `None` when its section is off or neutral).
///
/// The brightness the point comes out at is the spot's own with no mix: the Rec.2020 luminance of
/// `max(C · c, 0)` (the colour step clamps each channel at zero ahead of the tone map,
/// [`calibrate`], CPU and GPU alike) — not of what the current mix made of it. Testers of the PR
/// found that aiming for the mixed brightness made the result depend on the mix the pick started
/// from: on an infrared raw at 2000 K a mix pouring the strong red channel into green made the spot
/// several times brighter, and the pick kept that, raising Exposure by up to 3.5 stops and blowing
/// the photo out. With the spot's own brightness, the spot keeps the brightness it has with no mix,
/// whichever mix the pick composes over.
///
/// Calibration matrices are white-preserving (`C · [1,1,1] = [1,1,1]`, how [`calibration_matrix`]
/// normalizes them), so `C⁻¹ · [1,1,1] = [1,1,1]`: the calibration moves only the brightness
/// target, and `C · M' · c` comes out neutral at it. The calibration's shadow tint comes after the
/// colour matrix and touches only dark tones, and is not modelled: a dark spot with a shadow tint
/// set may keep a little of it. Returns the new nine values in per cent and how much the whole
/// matrix was scaled down to fit the ±200 % sliders (1.0 when it already fitted; the point stays
/// neutral at that lower luminance, and Exposure can compensate). `Err` ([`MIXER_IMPOSSIBLE_ERROR`])
/// when no spot can fix the mixer, or ([`MIXER_NEUTRAL_ERROR`]) when the sample has no usable signal (a
/// component ≤ 1e-6, or not a number) or the gains come out non-finite or non-positive; nothing is
/// changed then.
pub fn mixer_neutral(m: &ChannelMixer, c: [f64; 3], calib: Option<[[f64; 3]; 3]>) -> Result<(ChannelMixer, f64), &'static str> {
    let rows = m.rows().map(|r| r.map(|v| v.clamp(-200.0, 200.0) / 100.0));
    let mat = Mat3(rows);
    let u = mat.inverse().ok_or(MIXER_IMPOSSIBLE_ERROR)?.apply([1.0, 1.0, 1.0]);
    // the gains are g ∝ (M⁻¹ · 1) / c with c > 0: a non-positive (or not finite) component there
    // refuses every spot, whatever and wherever it is — a mixer-level refusal, before the spot is
    // even looked at (so a dark spot under such a mixer is told to fix the mixer, not to pick again)
    if u.iter().any(|v| !(v.is_finite() && *v > 0.0)) {
        return Err(MIXER_IMPOSSIBLE_ERROR);
    }
    // the spot, before anything divides by it
    if c.iter().any(|v| !(v.is_finite() && *v > 1e-6)) {
        return Err(MIXER_NEUTRAL_ERROR);
    }
    // the spot's own brightness, with no mix: the calibration over the mixer's input, clamped as
    // the colour step clamps
    let own = calib.map_or(c, |cm| Mat3(cm).apply(c));
    let q = luminance(own.map(|v| v.max(0.0)));
    let g = [q * u[0] / c[0], q * u[1] / c[1], q * u[2] / c[2]];
    if !(q.is_finite() && q > 0.0) || g.iter().any(|v| !(v.is_finite() && *v > 0.0)) {
        return Err(MIXER_NEUTRAL_ERROR);
    }
    // each input column j scales by g[j]
    let mut new = rows;
    for r in &mut new {
        for (j, v) in r.iter_mut().enumerate() {
            *v *= g[j];
        }
    }
    // the inverse earned trust: the point this was all for really comes out neutral
    let done = Mat3(new).apply(c);
    if done.iter().any(|v| !v.is_finite()) || (done[0] - done[1]).abs() > 1e-6 * q || (done[1] - done[2]).abs() > 1e-6 * q {
        return Err(MIXER_NEUTRAL_ERROR);
    }
    // past ±200 % the whole matrix scales down to fit: neutral stays neutral, luminance falls by it
    let max = new.iter().flatten().map(|v| v.abs()).fold(0.0, f64::max);
    let scaled = if max > 2.0 { 2.0 / max } else { 1.0 };
    let row = |r: usize| MixRow { red: new[r][0] * scaled * 100.0, green: new[r][1] * scaled * 100.0, blue: new[r][2] * scaled * 100.0 };
    Ok((ChannelMixer { red: row(0), green: row(1), blue: row(2) }, scaled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_bw_input_matches_shared_render_band_by_band() {
        use lightcraft_color::perceptual::oklab_from_2020;
        let mut ops = ColorOps::new(&DevelopSettings { treatment: lightcraft_develop::Treatment::Bw, ..Default::default() });
        ops.ops.mixer = true;
        ops.ops.hue = [0.3; 8];
        ops.ops.sat = [-0.3; 8];
        ops.ops.lum = [0.1; 8];
        ops.ops.vibrance = 0.7;
        ops.ops.saturation = -0.3;
        for rgb in [[0.65, 0.1, 0.1], [0.1, 0.15, 0.5], [0.15, 0.22, 0.16]] {
            let [l, c, h] = ops.bw_input(rgb, 0.1, 1.8);
            for (i, weight) in band_weights(h).into_iter().enumerate() {
                let mut bands = [0.; 8];
                bands[i] = 1.;
                ops.ops.bw = Some(bands);
                let rendered = oklab_from_2020(ops.apply(rgb, 0.1, 1.8))[0];
                let expected = l + weight * (c / 0.2).min(1.) * 0.25;
                assert!((rendered - expected).abs() < 1e-5, "{i}: {rendered} vs {expected}");
            }
        }
    }

    #[test]
    fn bw_probe_keeps_rotated_band_weights_when_desaturated() {
        use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
        use lightcraft_geom::Point;
        let src = lightcraft_raster::Rgb32f::from_fn(32, 32, |_, _| [0.05, 0.25, 0.03]);
        let pos = Point::new(0.5, 0.5);
        let probe = |hue, global, local| {
            let mut s = DevelopSettings::default();
            s.color.saturation = global;
            let mut mask = Mask::default();
            mask.components.push(MaskComponent {
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: pos, rx: 0.4, ry: 0.4, angle: 0.0, feather: 0.0, invert: false },
            });
            mask.adjust.hue = hue;
            mask.adjust.saturation = local;
            s.masks.push(mask);
            sample(&src, &crate::SourceInfo::default(), &s, pos, ColorInput::Bw).unwrap()
        };
        assert_ne!(band_weights(probe(0., 0., 0.)[2]), band_weights(probe(120., 0., 0.)[2]));
        for hue in [0., 120.] {
            let expected = band_weights(probe(hue, 0., 0.)[2]);
            for (global, local) in [(-100., 0.), (0., -100.), (-50., -50.)] {
                let [_, chroma, h] = probe(hue, global, local);
                assert!(chroma < 1e-5);
                let actual = band_weights(h);
                assert!(actual.iter().zip(expected).all(|(a, b)| (a - b).abs() < 1e-4), "{actual:?} vs {expected:?}");
            }
        }
    }

    #[test]
    fn grading_probe_excludes_a_profiles_wheels_and_bw_conversion() {
        let src = lightcraft_raster::Rgb32f::filled(32, 32, [0.35, 0.13, 0.03]);
        let pos = lightcraft_geom::Point::new(0.5, 0.5);
        let mut info = crate::SourceInfo::default();
        let mut look = DevelopSettings::default();
        look.light.exposure = 0.5;
        info.profiles
            .set("test:color-look", crate::imported::Registration { look: Some(crate::profiles::Look::new(&look, true)), ..Default::default() });
        look.treatment = Treatment::Bw;
        look.grading.global.hue = 20.0;
        look.grading.global.sat = 100.0;
        info.profiles
            .set("test:grading-look", crate::imported::Registration { look: Some(crate::profiles::Look::new(&look, true)), ..Default::default() });
        for process in [Process::V17, Process::V19, Process::V22] {
            let mut s = DevelopSettings { process: process.version(), ..Default::default() };
            s.profile.id = "test:color-look".into();
            let plain = sample_grading(&src, &info, &s, pos).unwrap();
            s.mixer.orange.sat = -60.0;
            let adjusted = sample_grading(&src, &info, &s, pos).unwrap();
            assert!(adjusted[1] > 0.0 && adjusted[1] < plain[1], "{process:?}: {adjusted:?} vs {plain:?}");
            s.profile.id = "test:grading-look".into();
            let resolved = crate::profiles::effective(&s, &info);
            assert_eq!(resolved.treatment, Treatment::Bw);
            assert!(resolved.grading.global.sat > 0.0);
            assert_eq!(sample_grading(&src, &info, &s, pos).unwrap(), adjusted, "{process:?}");
        }
    }

    /// A mask's Point Color is picked with the photo's Color Mixer, whether an imported look makes the photo black & white,
    /// a built-in profile or the treatment does (#7569).
    #[test]
    fn a_mask_point_color_pick_keeps_mixer_edits_under_black_and_white_looks() {
        let src = lightcraft_raster::Rgb32f::filled(32, 32, [0.35, 0.13, 0.03]);
        let pos = lightcraft_geom::Point::new(0.5, 0.5);
        let mut info = crate::SourceInfo::default();
        let mut look = DevelopSettings::default();
        look.light.exposure = 0.5;
        for (id, treatment) in [("test:color-look", Treatment::Color), ("test:bw-look", Treatment::Bw)] {
            look.treatment = treatment;
            info.profiles.set(id, crate::imported::Registration { look: Some(crate::profiles::Look::new(&look, true)), ..Default::default() });
        }
        for process in [Process::V17, Process::V19, Process::V22] {
            let pick = |profile: &str, treatment: Treatment, sat: f64| {
                let mut s = DevelopSettings { process: process.version(), treatment, ..Default::default() };
                s.profile.id = profile.into();
                s.mixer.orange.sat = sat;
                sample(&src, &info, &s, pos, ColorInput::MaskPoint).unwrap()
            };
            for (color, bw) in [("test:color-look", "test:bw-look"), ("lc.color", "lc.mono")] {
                let mixed = pick(color, Treatment::Color, -60.0);
                assert!(mixed[1] < pick(color, Treatment::Color, 0.0)[1], "{process:?}, {color}: the mixer counts");
                assert_eq!(pick(bw, Treatment::Color, -60.0), mixed, "{process:?}, {bw}");
                assert_eq!(pick(color, Treatment::Bw, -60.0), mixed, "{process:?}, {color} in black & white");
            }
        }
    }

    #[test]
    fn grading_probe_keeps_mixer_edits_in_black_and_white() {
        let src = lightcraft_raster::Rgb32f::filled(32, 32, [0.35, 0.13, 0.03]);
        let info = crate::SourceInfo::default();
        let pos = lightcraft_geom::Point::new(0.5, 0.5);
        let mut s = DevelopSettings { process: Process::V22.version(), ..Default::default() };
        s.profile.id = "lc.color".into();
        s.mixer.orange.sat = -60.0;
        let adjusted = sample_grading(&src, &info, &s, pos).unwrap();
        for (profile, treatment) in [("lc.color", Treatment::Bw), ("lc.mono", Treatment::Color), ("lc.bw.red-filter", Treatment::Color)] {
            s.profile.id = profile.into();
            s.treatment = treatment;
            assert_eq!(sample_grading(&src, &info, &s, pos).unwrap(), adjusted, "{profile} {treatment:?}");
        }
    }

    #[test]
    fn v13_global_wheel_tints_less_and_earlier_processes_keep_it() {
        let tint = |p: Process, global: bool| {
            let mut s = DevelopSettings { process: p.version(), ..Default::default() };
            let w = lightcraft_develop::Wheel { hue: 35.0, sat: 16.0, lum: 10.0 };
            if global {
                s.grading.global = w
            } else {
                s.grading.shadows = w
            }
            let ops = ColorOps::new(&s);
            let (wheels, _, _) = ops.grading.expect("grading");
            let k = wheels[if global { 3 } else { 0 }];
            (k.a, k.b, k.lum)
        };
        let v10 = tint(Process::V10, true);
        for p in Process::ALL.into_iter().filter(|p| *p < Process::V13) {
            assert_eq!(tint(p, true), v10, "{p:?} tints as before");
        }
        let v13 = tint(Process::V13, true);
        assert!(v10.0 != 0.0 && v10.1 != 0.0);
        assert!(v13.0.abs() < v10.0.abs() && v13.1.abs() < v10.1.abs(), "V13's Global wheel tints less: {v13:?} {v10:?}");
        assert_eq!((v13.0.signum(), v13.1.signum(), v13.2), (v10.0.signum(), v10.1.signum(), v10.2), "same hue, same luminance");
        assert_eq!(tint(Process::V10, false), tint(Process::V13, false), "the shadows wheel is unchanged");
    }

    /// V18 and V19 keep the mixer and the grading that 0.23.0 shipped them with (#7576).
    #[test]
    fn v22_leaves_the_mixer_and_grading_to_their_stages() {
        // from V22 `crate::mixer_stage` applies the mixer, so `ColorOps` must not apply it again
        let mut s = DevelopSettings { process: Process::V7.version(), ..DevelopSettings::default() };
        s.mixer.blue.sat = -100.0;
        assert!(ColorOps::new(&s).mixer);
        s.grading.shadows.sat = 40.0;
        // up to V19 the earlier mixer and grading apply, and neither has a stage
        for process in [Process::V17, Process::V18, Process::V19] {
            s.process = process.version();
            let ops = ColorOps::new(&s);
            assert!(ops.mixer && ops.grading.is_some() && ops.measured_grading.is_none(), "{process:?}");
            assert!(crate::mixer_stage::MixerStage::new(&s).is_none(), "{process:?}");
        }
        s.process = Process::V22.version();
        let ops = ColorOps::new(&s);
        assert!(!ops.mixer && ops.grading.is_none() && ops.measured_grading.is_some());
        assert!(crate::mixer_stage::MixerStage::new(&s).is_some());
    }

    /// Issue #2158: the channel mixer is a plain output × input matrix, applied ahead of the calibration primaries.
    #[test]
    fn channel_mixer_swaps_channels_and_composes_before_calibration() {
        use lightcraft_develop::{ChannelMixer, MixRow};
        let mut s = DevelopSettings::default();
        assert!(channel_mixer_matrix(&s.channel_mixer).is_none());
        assert!(scene_colour_matrix(&s).is_none(), "an untouched photo keeps the step off");

        // swap red and blue: a red patch comes out blue, green stays
        s.channel_mixer = ChannelMixer {
            red: MixRow { blue: 100.0, ..MixRow::default() },
            green: MixRow { green: 100.0, ..MixRow::default() },
            blue: MixRow { red: 100.0, ..MixRow::default() },
        };
        let m = scene_colour_matrix(&s).unwrap();
        assert_eq!(calibrate([0.4, 0.1, 0.02], Some(&m), 0.0), [0.02, 0.1, 0.4]);

        // a negative weight can pull a channel below zero, which the step clamps
        s.channel_mixer.green = MixRow { green: 100.0, red: -200.0, ..MixRow::default() };
        let out = calibrate([0.4, 0.1, 0.02], Some(&scene_colour_matrix(&s).unwrap()), 0.0);
        assert_eq!(out[1], 0.0);

        // with calibration too: mixer first, then the primaries (calib × mixer)
        s.channel_mixer.green = MixRow { green: 100.0, ..MixRow::default() };
        s.calibration = Calibration { red_hue: 60.0, ..Default::default() };
        let both = scene_colour_matrix(&s).unwrap();
        let (c, x) = (calibration_matrix(&s.calibration).unwrap(), channel_mixer_matrix(&s.channel_mixer).unwrap());
        let input = [0.3, 0.2, 0.1];
        let seq = calibrate(calibrate(input, Some(&x), 0.0), Some(&c), 0.0);
        let one = calibrate(input, Some(&both), 0.0);
        assert!(seq.iter().zip(one).all(|(a, b)| (a - b).abs() < 1e-5), "{seq:?} vs {one:?}");

        // each section's eye switches its part off
        s.set_section_enabled("channelMixer", false);
        assert_eq!(scene_colour_matrix(&s), Some(c));
        s.set_section_enabled("calibration", false);
        assert!(scene_colour_matrix(&s).is_none());

        // values that aren't numbers leave the photo alone instead of turning it black
        s.set_section_enabled("channelMixer", true);
        s.channel_mixer.red.red = f64::NAN;
        assert!(channel_mixer_matrix(&s.channel_mixer).is_none());
    }

    /// Issue #2158: the neutral picker's gains make the picked colour neutral at the mixer's input,
    /// keep its luminance, keep a mix already set, scale to fit the sliders, and refuse what they
    /// can't do without panicking.
    #[test]
    fn mixer_neutral_picks_input_gains() {
        use lightcraft_develop::{ChannelMixer, MixRow};
        let apply = |m: &ChannelMixer, c: [f64; 3]| Mat3(m.rows().map(|r| r.map(|v| v / 100.0))).apply(c);
        // a mild red cast: within the ±200 % sliders, so nothing has to scale down
        let red_cast = [0.4, 0.2, 0.15];

        // the identity mixer: the point comes out neutral at the same luminance
        let (m, scaled) = mixer_neutral(&ChannelMixer::default(), red_cast, None).unwrap();
        assert_eq!(scaled, 1.0);
        let out = apply(&m, red_cast);
        assert!((out[0] - out[1]).abs() < 1e-4 && (out[1] - out[2]).abs() < 1e-4, "{out:?}");
        assert!((luminance(out) - luminance(red_cast)).abs() < 1e-9, "{} vs {}", luminance(out), luminance(red_cast));

        // a swapped mixer: the point still comes out neutral and the swap is kept (red takes from blue only)
        let swap = ChannelMixer {
            red: MixRow { blue: 100.0, ..MixRow::default() },
            green: MixRow { green: 100.0, ..MixRow::default() },
            blue: MixRow { red: 100.0, ..MixRow::default() },
        };
        let (m, scaled) = mixer_neutral(&swap, red_cast, None).unwrap();
        assert_eq!(scaled, 1.0);
        let out = apply(&m, red_cast);
        assert!((out[0] - out[1]).abs() < 1e-4 && (out[1] - out[2]).abs() < 1e-4, "{out:?}");
        // at the spot's own brightness, not at what the swap made of it (testers of the PR)
        assert!((luminance(out) - luminance(red_cast)).abs() < 1e-9);
        assert_eq!(m.red.red, 0.0, "red still takes no red: {:?}", m.red);
        assert_eq!(m.red.green, 0.0);
        assert!(m.red.blue > 0.0, "red takes blue: {:?}", m.red);
        // and blue takes only red
        assert_eq!((m.blue.red > 0.0, m.blue.green, m.blue.blue), (true, 0.0, 0.0), "{:?}", m.blue);

        // a spot whose gains run past ±200 %: the whole matrix scales down to fit and stays neutral
        let extreme = [1.0, 0.01, 0.02];
        let (m, scaled) = mixer_neutral(&ChannelMixer::default(), extreme, None).unwrap();
        assert!(scaled < 1.0, "{scaled}");
        for v in m.rows().iter().flatten() {
            assert!(*v >= -200.0 && *v <= 200.0 && v.is_finite(), "{v}");
        }
        let out = apply(&m, extreme);
        assert!((out[0] - out[1]).abs() < 1e-4 && (out[1] - out[2]).abs() < 1e-4, "{out:?}");
        assert!((luminance(out) - scaled * luminance(extreme)).abs() < 1e-9, "darker by the factor");

        // what can't work is an error, not a panic: a singular mixer, a spot without signal
        let singular = ChannelMixer {
            red: MixRow { red: 100.0, ..MixRow::default() },
            green: MixRow { red: 100.0, ..MixRow::default() },
            blue: MixRow { red: 100.0, ..MixRow::default() },
        };
        assert!(mixer_neutral(&singular, red_cast, None).is_err(), "a singular mixer");
        for bad_spot in [[0.0, 0.1, 0.1], [0.2, 1e-6, 0.1], [0.2, f64::NAN, 0.1], [f64::NEG_INFINITY, 0.1, 0.1]] {
            assert!(mixer_neutral(&ChannelMixer::default(), bad_spot, None).is_err(), "{bad_spot:?}");
        }
        // gains that come out non-positive (a mixer whose inverse answers a negative input share)
        let flip = ChannelMixer {
            red: MixRow { red: 100.0, green: 200.0, ..MixRow::default() },
            green: MixRow { red: -100.0, green: 100.0, ..MixRow::default() },
            blue: MixRow { blue: 100.0, ..MixRow::default() },
        };
        assert!(mixer_neutral(&flip, red_cast, None).is_err(), "a negative gain is refused");
    }

    /// Issue #2158 review: a mixer no spot can fix says so even when the spot is also too dark — the
    /// mixer-level refusal comes first, so the pick doesn't send someone off to pick a brighter area
    /// that can't help; a usable mixer still refuses the dark spot itself.
    #[test]
    fn mixer_neutral_refuses_the_mixer_before_the_spot() {
        use lightcraft_develop::{ChannelMixer, MixRow};
        let same = MixRow { red: 100.0, green: 0.0, blue: 0.0 };
        let singular = ChannelMixer { red: same, green: same, blue: same };
        // no inverse, and an inverse with a negative gain: both mixer-level, whatever the spot
        // M⁻¹ · 1 = (1, 1, −1)
        let negative = ChannelMixer {
            red: MixRow { red: 100.0, green: 0.0, blue: 0.0 },
            green: MixRow { red: 0.0, green: 100.0, blue: 0.0 },
            blue: MixRow { red: 100.0, green: 100.0, blue: 100.0 },
        };
        for (name, m) in [("singular", singular), ("negative gain", negative)] {
            for spot in [[0.0, 0.0, 0.0], [1e-9, 0.2, 0.2], [f64::NAN, 0.2, 0.2], [0.3, 0.3, 0.3]] {
                assert_eq!(mixer_neutral(&m, spot, None), Err(MIXER_IMPOSSIBLE_ERROR), "{name} at {spot:?}");
            }
        }
        assert_eq!(mixer_neutral(&ChannelMixer::default(), [0.0, 0.0, 0.0], None), Err(MIXER_NEUTRAL_ERROR), "a black spot");
    }

    /// Issue #2158 review: the render clamps each mixer output channel at zero before the tone map
    /// ([`calibrate`], CPU and GPU alike). The brightness the pick aims for is the spot's own, with
    /// no mix (feedback from testers of the PR: aiming for what the mix made of the spot blew
    /// infrared photos out), so a mix that drives a channel negative at the spot, or one that
    /// brightens it, moves neither the target nor the result.
    #[test]
    fn mixer_neutral_targets_the_spots_own_brightness_whatever_the_mix() {
        use lightcraft_develop::{ChannelMixer, MixRow};
        let apply = |m: &ChannelMixer, c: [f64; 3]| Mat3(m.rows().map(|r| r.map(|v| v / 100.0))).apply(c);
        let spot = [0.05, 0.4, 0.1];
        // red takes −200 % of green: on this green-dominant spot the red output goes negative
        let negative = ChannelMixer {
            red: MixRow { red: 100.0, green: -200.0, ..MixRow::default() },
            green: MixRow { green: 100.0, ..MixRow::default() },
            blue: MixRow { blue: 100.0, ..MixRow::default() },
        };
        assert!(apply(&negative, spot)[0] < 0.0, "sanity: the mixer drives red negative: {:?}", apply(&negative, spot));
        // green takes 150 % of itself and 50 % of red: the spot comes out much brighter
        let brighter = ChannelMixer { green: MixRow { red: 50.0, green: 150.0, ..MixRow::default() }, ..ChannelMixer::default() };
        assert!(luminance(apply(&brighter, spot)) > luminance(spot) * 1.4, "sanity: the mixer brightens the spot");
        // a red/blue swap of an infrared-like (red-heavy) spot
        let swap = ChannelMixer {
            red: MixRow { blue: 100.0, ..MixRow::default() },
            green: MixRow { green: 100.0, ..MixRow::default() },
            blue: MixRow { red: 100.0, ..MixRow::default() },
        };
        for (name, m, spot) in [("negative", negative, spot), ("brighter", brighter, spot), ("swap", swap, [0.6, 0.2, 0.05])] {
            let (picked, scaled) = mixer_neutral(&m, spot, None).unwrap();
            let out = apply(&picked, spot);
            assert!((out[0] - out[1]).abs() < 1e-4 && (out[1] - out[2]).abs() < 1e-4, "{name}: still neutral: {out:?}");
            assert!(
                (luminance(out) - scaled * luminance(spot)).abs() < 1e-9,
                "{name}: the spot's own brightness is kept (scaled by the fit factor {scaled}): {} vs {}",
                luminance(out),
                luminance(spot)
            );
        }
    }

    /// Issue #2158 review: the brightness target runs through the calibration the render applies
    /// after the mixer: the picked mixer's output has the luminance of `max(C·c, 0)`, not of `c`.
    /// `C` is white-preserving by construction, so the neutral result itself is unchanged.
    #[test]
    fn mixer_neutral_targets_the_calibrated_luminance() {
        use lightcraft_develop::Calibration;
        let apply = |m: &lightcraft_develop::ChannelMixer, c: [f64; 3]| Mat3(m.rows().map(|r| r.map(|v| v / 100.0))).apply(c);
        let calib = calibration_matrix(&Calibration { red_hue: 40.0, red_sat: 30.0, ..Default::default() })
            .map(|m| m.map(|r| r.map(f64::from)))
            .expect("an invertible calibration");
        let spot = [0.4, 0.2, 0.15];
        let shown = Mat3(calib).apply(spot).map(|v| v.max(0.0));
        assert!(
            (luminance(shown) - luminance(spot)).abs() > 5e-3,
            "sanity: the calibration moves the spot's luminance: {} vs {}",
            luminance(shown),
            luminance(spot)
        );
        let (picked, scaled) = mixer_neutral(&lightcraft_develop::ChannelMixer::default(), spot, Some(calib)).unwrap();
        let out = apply(&picked, spot);
        assert!((out[0] - out[1]).abs() < 1e-4 && (out[1] - out[2]).abs() < 1e-4, "still neutral: {out:?}");
        assert!(
            (luminance(out) - scaled * luminance(shown)).abs() < 1e-9,
            "the calibrated luminance is kept: {} vs {}",
            luminance(out),
            luminance(shown)
        );
        // without the calibration the target is the spot itself
        let (plain, _) = mixer_neutral(&lightcraft_develop::ChannelMixer::default(), spot, None).unwrap();
        assert!((luminance(apply(&plain, spot)) - luminance(spot)).abs() < 1e-9);
    }
}
