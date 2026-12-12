//! Commands that sample the developed image: Point Color samples and the targeted adjustment tool
//! (`develop.targeted`: a vertical drag on the photo raises/lowers the tone-curve region or the
//! colour-mixer bands under the pointer; the UI sends one call per drag step inside an interaction).
//!
//! Sampling renders a small proxy with every stage *after* the sampled one neutralized, so the
//! picked colour is the one the adjustment will see (e.g. Point Color samples after the colour
//! mixer, before vibrance, grading, vignette and curves).

use lightcraft_color::perceptual::{lab_to_lch, oklab_from_2020};
use lightcraft_color::spline::MonotoneCurve;
use lightcraft_color::transfer::srgb_to_linear;
use lightcraft_color::{REC2020, SRGB};
use lightcraft_develop::{DevelopSettings, MAX_POINT_COLORS, MIXER_BANDS, PointColor, ToneCurve, Treatment, controls};
use lightcraft_geom::Point;
use lightcraft_pipeline::curve_input::{self, CurveInput};
use lightcraft_pipeline::{RenderRequest, SourceInfo};
use lightcraft_raster::{Rgb32f, Rgba8};
use serde_json::{Value, json};
use std::sync::Arc;

use super::{CommandSpec, bad, cmd, f64_req, has_active};
use crate::media::SourceLevel;
use crate::{Result, Session};

/// Long edge of the proxy rendered for sampling.
const PROBE_EDGE: usize = 384;

/// The sRGB-encoded colour (0..1) at normalized image point `(x, y)` of the active photo rendered
/// with its settings changed by `neutral`, averaged over 3 × 3 proxy pixels.
pub(crate) fn probe(s: &mut Session, c: &str, x: f64, y: f64, neutral: impl FnOnce(&mut DevelopSettings)) -> Result<[f32; 3]> {
    probe_with(s, c, x, y, neutral, PROBE_EDGE, |src, info, d, req| Ok(lightcraft_pipeline::render(src, info, d, req).image))
}

/// [`probe`] with the proxy (`edge` px on the long side) drawn by `draw` instead of the full render.
fn probe_with(
    s: &mut Session,
    c: &str,
    x: f64,
    y: f64,
    neutral: impl FnOnce(&mut DevelopSettings),
    edge: usize,
    draw: impl FnOnce(&Arc<Rgb32f>, &SourceInfo, &DevelopSettings, &RenderRequest) -> std::result::Result<Rgba8, String>,
) -> Result<[f32; 3]> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let src = s.source_now(id, SourceLevel::Thumb).map_err(|e| bad(c, e))?;
    let info = s.source_info(id);
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    neutral(&mut d);
    let req = RenderRequest::fit(edge, edge);
    let plan = lightcraft_pipeline::plan(&src, &info, &d, &req);
    let q = plan.frame.norm_to_out(plan.w, plan.h).apply(Point::new(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
    let img = draw(&src, &info, &d, &req).map_err(|e| bad(c, e))?;
    let (cx, cy) = (q.x.floor() as isize, q.y.floor() as isize);
    let mut acc = [0.0f32; 3];
    let mut n = 0.0;
    for dy in -1..=1 {
        for dx in -1..=1 {
            let (px, py) = ((cx + dx).clamp(0, img.width as isize - 1) as usize, (cy + dy).clamp(0, img.height as isize - 1) as usize);
            let p = img.data[py * img.width + px];
            for k in 0..3 {
                acc[k] += p[k] as f32 / 255.0;
            }
            n += 1.0;
        }
    }
    Ok(acc.map(|v| v / n))
}

/// sRGB-encoded → OkLCh (lightness, chroma, hue in radians) via linear Rec.2020.
pub(crate) fn encoded_to_oklch(e: [f32; 3]) -> [f32; 3] {
    let lin = SRGB.to_space(&REC2020).apply_f32(e.map(srgb_to_linear));
    lab_to_lch(oklab_from_2020(lin))
}

/// Everything after the colour mixer, neutralized (the colour Point Color sees).
pub(crate) fn after_mixer_neutral(d: &mut DevelopSettings) {
    d.color.vibrance = 0.0;
    d.color.saturation = 0.0;
    d.point_colors.clear();
    d.treatment = Treatment::Color;
    d.grading = Default::default();
    d.vignette.amount = 0.0;
    no_grain(d);
    d.curve = Default::default();
}

/// What a mask's Point Color sees: the photo as it is when that stage runs (after the colour tools and the masks'
/// sliders), so everything after it is neutralized (vignette, grain, and the tone curves up to process V17) and so are
/// the Point Color of mask `mask` and of the masks after it (they apply in mask order: the earlier ones' correction
/// is part of what this sample sees, its own would chase itself). A black & white photo is sampled in colour, as the
/// photo's own picker does (and a B&W profile is swapped for the colour one).
pub(crate) fn before_mask_point_color(d: &mut DevelopSettings, mask: u32) {
    d.vignette.amount = 0.0;
    no_grain(d);
    // (from V18 the tone curves come before the colour tools: they are part of what this stage sees)
    if d.process.process() < lightcraft_develop::Process::V18 {
        d.curve = Default::default();
    }
    d.treatment = Treatment::Color;
    if d.profile.id == "lc.mono" || d.profile.id.starts_with("lc.bw.") {
        d.profile.id = "lc.color".into();
    }
    let mut own_or_later = false;
    for m in &mut d.masks {
        own_or_later |= m.id == mask;
        if own_or_later {
            m.point_colors.clear();
        }
    }
}

/// No grain, global or in a mask: the samplers must not measure noise.
fn no_grain(d: &mut DevelopSettings) {
    d.grain.amount = 0.0;
    for m in &mut d.masks {
        m.adjust.grain = 0.0;
    }
}

/// The targeted adjustment tool: the controls (and their new values) a vertical drag of `delta`
/// at `(x, y)` changes, computed on `d` (applied by the caller).
fn targeted(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "develop.targeted";
    let (x, y, delta) = (f64_req(p, "x", c)?, f64_req(p, "y", c)?, f64_req(p, "delta", c)?);
    let target = p.get("target").and_then(Value::as_str).unwrap_or("curve").to_string();
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    let mut changed = serde_json::Map::new();
    fn nudge(changed: &mut serde_json::Map<String, Value>, d: &mut DevelopSettings, ctl: &str, by: f64) {
        let v = controls::get(d, ctl).unwrap_or(0.0) + by;
        controls::set(d, ctl, v);
        changed.insert(ctl.to_string(), json!(controls::get(d, ctl)));
    }
    let label;
    match target.as_str() {
        "curve" => {
            let channel = p.get("channel").and_then(Value::as_str).unwrap_or("parametric");
            // the encoded value the tone curve sees there, and the luma weights of that encoding
            let (e, luma) = if d.process.process() >= lightcraft_develop::Process::V18 {
                // V18's curves act at the curve stage (sRGB-encoded linear ProPhoto, before the colour tools): sample
                // its input with the curves before this one, as the curve editor's histogram does
                let input = match channel {
                    "parametric" => CurveInput::Parametric,
                    "red" => CurveInput::Red,
                    "green" => CurveInput::Green,
                    "blue" => CurveInput::Blue,
                    _ => CurveInput::Master,
                };
                let e = probe_with(
                    s,
                    c,
                    x,
                    y,
                    |_| {},
                    curve_input::EDGE,
                    |src, info, d, req| curve_input::render(src, info, d, req, None, input).map(|r| r.image),
                )?;
                (e, lightcraft_pipeline::light_v3::PRO_Y)
            } else {
                // up to V17 the curves act on the encoded output (curves and grain neutralized)
                let e = probe(s, c, x, y, |d| {
                    d.curve = ToneCurve { refine_saturation: d.curve.refine_saturation, ..Default::default() };
                    no_grain(d);
                })?;
                (e, [0.2126, 0.7152, 0.0722])
            };
            let y_of = |e: [f32; 3]| luma[0] * e[0] + luma[1] * e[1] + luma[2] * e[2];
            label = "Tone Curve";
            if channel == "parametric" {
                let v = y_of(e) as f64 * 100.0;
                let cv = &d.curve;
                let region = if v < cv.split_shadows {
                    "curve.shadows"
                } else if v < cv.split_mid {
                    "curve.darks"
                } else if v < cv.split_highlights {
                    "curve.lights"
                } else {
                    "curve.highlights"
                };
                nudge(&mut changed, &mut d, region, delta);
            } else {
                // point curve: move the point at the sampled input up/down (or add one there)
                let (pts, v) = match channel {
                    "red" => (&mut d.curve.red, e[0]),
                    "green" => (&mut d.curve.green, e[1]),
                    "blue" => (&mut d.curve.blue, e[2]),
                    _ => (&mut d.curve.master, y_of(e)),
                };
                let v = v as f64;
                if pts.is_empty() {
                    *pts = vec![Point::new(0.0, 0.0), Point::new(1.0, 1.0)];
                }
                let curve = MonotoneCurve::new(&pts.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>());
                let dy = delta / 255.0;
                match pts.iter().position(|q| (q.x - v).abs() < 0.03) {
                    Some(i) => pts[i].y = (pts[i].y + dy).clamp(0.0, 1.0),
                    None => {
                        let i = pts.iter().position(|q| q.x > v).unwrap_or(pts.len());
                        pts.insert(i, Point::new(v, (curve.eval(v) + dy).clamp(0.0, 1.0)));
                    }
                }
                changed.insert(format!("curve.{channel}"), json!(pts.iter().map(|q| [q.x, q.y]).collect::<Vec<_>>()));
            }
        }
        "hue" | "sat" | "lum" => {
            // (a B&W profile, as the Color Mixer panel shows it: its B&W mix)
            let bw = d.treatment == Treatment::Bw || d.profile.id == "lc.mono" || d.profile.id.starts_with("lc.bw.");
            // the hue the colour mixer sees there (the mixer and everything after it neutralized); the B&W mix
            // comes after the mixer, so for it the mixer's own adjustments stay
            let e = probe(s, c, x, y, |d| {
                if !bw {
                    d.mixer = Default::default();
                }
                // (a B&W profile turns the render grey again: sample the source colour, with the profile's own
                // adjustments before the mixer, its contrast say, and its other options kept)
                if d.profile.id == "lc.mono" || d.profile.id.starts_with("lc.bw.") {
                    *d = lightcraft_pipeline::profiles::effective(d).into_owned();
                    d.profile.id = "lc.color".into();
                }
                d.bw_mix = Default::default();
                after_mixer_neutral(d);
            })?;
            let [_, _, h] = encoded_to_oklch(e);
            let w = lightcraft_pipeline::colorops::band_weights(h);
            let top = w.iter().cloned().fold(0.0f32, f32::max).max(1e-6);
            label = if bw { "B&W Mix" } else { "Color Mixer" };
            for (i, band) in MIXER_BANDS.iter().enumerate() {
                let k = (w[i] / top) as f64;
                if k < 0.05 {
                    continue;
                }
                let ctl = if bw { format!("bw.{band}") } else { format!("mixer.{band}.{target}") };
                nudge(&mut changed, &mut d, &ctl, delta * k);
            }
        }
        _ => return Err(bad(c, "target must be curve, hue, sat or lum")),
    }
    s.set_develop(id, d, label)?;
    Ok(Value::Object(changed))
}

fn index(p: &Value, c: &str) -> Result<usize> {
    super::index_req(p, "index", c)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "pointColor.pick",
            "Add Point Color Sample",
            [],
            None,
            "{x, y} normalized image coords — samples the colour there (max 8); returns {index, lum, chroma, hue}",
            has_active,
            |s, p| {
                let c = "pointColor.pick";
                let (x, y) = (f64_req(p, "x", c)?, f64_req(p, "y", c)?);
                let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
                if s.develop_of(id).is_some_and(|d| d.point_colors.len() >= MAX_POINT_COLORS) {
                    return Err(bad(c, format!("at most {MAX_POINT_COLORS} point colours")));
                }
                let [l, ch, h] = encoded_to_oklch(probe(s, c, x, y, after_mixer_neutral)?);
                let sample = PointColor { lum: l as f64, chroma: ch as f64, hue: (h as f64).to_degrees().rem_euclid(360.0), ..Default::default() };
                let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
                d.point_colors.push(sample);
                let i = d.point_colors.len() - 1;
                s.set_develop(id, d, "Point Color")?;
                Ok(json!({"index": i, "lum": sample.lum, "chroma": sample.chroma, "hue": sample.hue}))
            }
        ),
        cmd!(
            "develop.targeted",
            "Targeted Adjustment",
            [],
            None,
            "{target: curve|hue|sat|lum, x, y (normalized image coords), delta (slider units; point curves: output levels 0..255), channel?: parametric|master|red|green|blue (curve)} — adjusts the curve region / colour-mixer bands under the point; returns the changed controls",
            has_active,
            targeted
        ),
        cmd!("pointColor.delete", "Delete Point Color Sample", [], None, "{index}", has_active, |s, p| {
            let c = "pointColor.delete";
            let i = index(p, c)?;
            let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
            let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
            if i >= d.point_colors.len() {
                return Err(bad(c, "no such sample"));
            }
            d.point_colors.remove(i);
            s.set_develop(id, d, "Delete Point Color")?;
            Ok(Value::Null)
        }),
    ]
}

#[cfg(test)]
mod tests {
    use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask};

    #[test]
    fn the_samplers_see_no_grain_in_masks_either() {
        let mut d = DevelopSettings::default();
        d.grain.amount = 40.0;
        d.masks.push(Mask { adjust: LocalAdjustments { grain: 60.0, exposure: 0.5, ..Default::default() }, ..Default::default() });
        super::after_mixer_neutral(&mut d);
        assert_eq!((d.grain.amount, d.masks[0].adjust.grain), (0.0, 0.0));
        assert_eq!(d.masks[0].adjust.exposure, 0.5, "only the grain");
    }

    #[test]
    fn a_mask_point_color_sample_sees_the_photo_before_its_own_stage() {
        let mut d = DevelopSettings::default();
        d.color.saturation = 30.0;
        d.vignette.amount = -50.0;
        d.treatment = lightcraft_develop::Treatment::Bw;
        d.profile.id = "lc.mono".into();
        let mask = |id| Mask {
            id,
            adjust: LocalAdjustments { exposure: 0.5, ..Default::default() },
            point_colors: vec![Default::default()],
            ..Default::default()
        };
        d.masks = vec![mask(1), mask(2), mask(3)];
        super::before_mask_point_color(&mut d, 2);
        assert_eq!((d.color.saturation, d.vignette.amount), (30.0, 0.0), "the colour tools stay, what follows goes");
        assert_eq!((d.treatment, d.profile.id.as_str()), (lightcraft_develop::Treatment::Color, "lc.color"), "sampled in colour");
        let held: Vec<usize> = d.masks.iter().map(|m| m.point_colors.len()).collect();
        assert_eq!(held, [1, 0, 0], "the earlier mask's samples stay, this one's and later ones' go");
        assert_eq!(d.masks[1].adjust.exposure, 0.5);
        // the tone curves come after this stage up to V17, before it from V18
        for (process, kept) in [(lightcraft_develop::Process::V17, 0.0), (lightcraft_develop::Process::V18, 40.0)] {
            let mut d = DevelopSettings { process: process.version(), ..Default::default() };
            d.curve.lights = 40.0;
            super::before_mask_point_color(&mut d, 2);
            assert_eq!(d.curve.lights, kept, "{process:?}");
        }
    }
}
