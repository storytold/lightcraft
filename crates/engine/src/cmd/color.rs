//! Commands that sample the developed image: Point Color samples and the targeted adjustment tool
//! (`develop.targeted`: a vertical drag on the photo raises/lowers the tone-curve region or the
//! colour-mixer bands under the pointer; the UI sends one call per drag step inside an interaction).
//!
//! The mixer and Point Color (the photo's and a mask's) sample working-space pixels at their own stage.
//! Tone curve probes use the encoding of the selected process.

use lightcraft_color::spline::MonotoneCurve;
use lightcraft_develop::{DevelopSettings, MAX_POINT_COLORS, MIXER_BANDS, PointColor, ToneCurve, Treatment, controls};
use lightcraft_geom::Point;
use lightcraft_pipeline::colorops::ColorInput;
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
fn probe(s: &mut Session, c: &str, x: f64, y: f64, neutral: impl FnOnce(&mut DevelopSettings)) -> Result<[f32; 3]> {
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

fn color_sample(s: &mut Session, c: &str, x: f64, y: f64, input: ColorInput) -> Result<[f32; 3]> {
    color_sample_with(s, c, x, y, input, |_| {})
}

/// [`color_sample`] with the photo's settings changed by `prepare`.
fn color_sample_with(s: &mut Session, c: &str, x: f64, y: f64, input: ColorInput, prepare: impl FnOnce(&mut DevelopSettings)) -> Result<[f32; 3]> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let src = s.source_now(id, SourceLevel::Thumb).map_err(|e| bad(c, e))?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    prepare(&mut d);
    let pos = Point::new(x.clamp(0., 1.), y.clamp(0., 1.));
    lightcraft_pipeline::colorops::sample(&src, &s.source_info(id), &d, pos, input).map_err(|e| bad(c, e))
}

/// The photo's colour (OkLCh) entering Color Grading at `(x, y)`, including any active source corrections.
pub(super) fn grading_sample(s: &mut Session, c: &str, x: f64, y: f64) -> Result<[f32; 3]> {
    let id = s.active().ok_or_else(|| bad(c, "no active photo"))?;
    let src = s.corrected_source_now(id, SourceLevel::Thumb).map_err(|e| bad(c, e))?;
    let mut d = (*s.develop_of(id).unwrap_or_default()).clone();
    sample_in_color(&mut d);
    let pos = Point::new(x.clamp(0., 1.), y.clamp(0., 1.));
    lightcraft_pipeline::colorops::sample_grading(&src, &s.source_info(id), &d, pos).map_err(|e| bad(c, e))
}

/// The colour (OkLCh) a new Point Color sample of mask `mask` sees at `(x, y)`: the colour entering the mask's stage,
/// moved by the samples the mask already holds (also while their eye is off: the new one is for when it is on).
pub(crate) fn mask_point_sample(s: &mut Session, c: &str, x: f64, y: f64, mask: u32) -> Result<[f32; 3]> {
    let entering = color_sample_with(s, c, x, y, ColorInput::MaskPoint, |d| before_mask_point_color(d, mask))?;
    let held = s.active().and_then(|id| s.develop_of(id));
    let points = held.as_ref().and_then(|d| d.masks.iter().find(|m| m.id == mask)).map_or(&[][..], |m| m.point_colors.as_slice());
    Ok(lightcraft_pipeline::colorops::mask_point_input(points, entering))
}

/// What enters the Point Color stage of mask `mask`: its own Point Color and that of the masks after it is left out
/// (they apply in mask order: the earlier ones' correction is part of what its samples see; its own are folded over the
/// reading afterwards, without the mask's alpha, see [`mask_point_sample`]). A black & white photo is sampled in
/// colour, as the photo's own picker does (and a B&W profile is swapped for the colour one).
fn before_mask_point_color(d: &mut DevelopSettings, mask: u32) {
    sample_in_color(d);
    let mut own_or_later = false;
    for m in &mut d.masks {
        own_or_later |= m.id == mask;
        if own_or_later {
            m.point_colors.clear();
        }
    }
}

/// Sample the colour of the photo even when it is developed in black and white.
pub(super) fn sample_in_color(d: &mut DevelopSettings) {
    d.treatment = Treatment::Color;
    if d.profile.id == "lc.mono" || d.profile.id.starts_with("lc.bw.") {
        d.profile.id = "lc.color".into();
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
                // The points as the curve draws them (`MonotoneCurve::new`): in order, one at each x, and the identity
                // when fewer than two are left. Stored ones may be in any order and may repeat.
                pts.retain(|q| q.x.is_finite() && q.y.is_finite());
                pts.sort_by(|a, b| a.x.total_cmp(&b.x));
                pts.dedup_by(|a, b| (a.x - b.x).abs() < 1e-9);
                if pts.len() < 2 {
                    *pts = vec![Point::new(0.0, 0.0), Point::new(1.0, 1.0)];
                }
                let curve = MonotoneCurve::new(&pts.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>());
                let dy = delta / 255.0;
                // the closest point within reach of the sample
                let near = (0..pts.len()).min_by(|&a, &b| (pts[a].x - v).abs().total_cmp(&(pts[b].x - v).abs()));
                let (i, was) = match near.filter(|&i| (pts[i].x - v).abs() < 0.03) {
                    Some(i) => (i, pts[i].y),
                    None => {
                        let i = pts.iter().position(|q| q.x > v).unwrap_or(pts.len());
                        let was = curve.eval(v);
                        pts.insert(i, Point::new(v, was));
                        (i, was)
                    }
                };
                // An inner point stops at its neighbours' outputs: going past one would reverse the tones between
                // them. A point already past one (a wave drawn on purpose) is not pulled back, the drag only can't
                // take it further. The ends move freely (a curve may be inverted).
                let (lo, hi) = match (i.checked_sub(1).and_then(|j| pts.get(j)), pts.get(i + 1)) {
                    (Some(a), Some(b)) => (a.y.min(b.y).min(was), a.y.max(b.y).max(was)),
                    _ => (0.0, 1.0),
                };
                pts[i].y = (was + dy).clamp(lo, hi).clamp(0.0, 1.0);
                changed.insert(format!("curve.{channel}"), json!(pts.iter().map(|q| [q.x, q.y]).collect::<Vec<_>>()));
            }
        }
        "hue" | "sat" | "lum" => {
            // (a B&W profile, as the Color Mixer panel shows it: its B&W mix)
            let bw = d.treatment == Treatment::Bw || d.profile.id == "lc.mono" || d.profile.id.starts_with("lc.bw.");
            let [_, _, h] = color_sample(s, c, x, y, if bw { ColorInput::Bw } else { ColorInput::Mixer })?;
            // V18's mixer stage has bands of its own shape (Orange centred near OkLCh hue 52, not 82): share the
            // drag out by the bands that render this colour. The B&W mix keeps the earlier bands.
            let w = if !bw && d.process.process() >= lightcraft_develop::Process::V18 {
                lightcraft_pipeline::mixer_stage::band_weights(h)
            } else {
                lightcraft_pipeline::colorops::band_weights(h)
            };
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
                let [l, ch, h] = color_sample(s, c, x, y, ColorInput::Point)?;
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
            "{target: curve|hue|sat|lum, x, y (normalized image coords), delta (slider units; point curves: output levels 0..255), channel?: parametric|master|red|green|blue (curve), interaction?: number} — adjusts the curve region / colour-mixer bands under the point; returns the changed controls",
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
    use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, PointColor};
    use lightcraft_geom::Point;

    /// The photo's own samplers stop before the masks' Point Color and grain: neither changes what they read.
    #[test]
    fn the_photo_samplers_see_no_mask_point_color_or_grain() {
        use lightcraft_pipeline::colorops::{ColorInput, sample};
        let src = lightcraft_raster::Rgb32f::filled(48, 48, [0.3, 0.08, 0.05]);
        let info = lightcraft_pipeline::SourceInfo::default();
        let read = |d: &DevelopSettings| {
            [ColorInput::Mixer, ColorInput::Point].map(|input| sample(&src, &info, d, Point::new(0.5, 0.5), input).expect("a sample"))
        };
        let shown = |d: &DevelopSettings| lightcraft_pipeline::render(&src, &info, d, &lightcraft_pipeline::RenderRequest::fit(48, 48)).image;
        let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.4, ry: 0.4, angle: 0.0, feather: 10.0, invert: false };
        let components = vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }];
        let mut d = DevelopSettings { masks: vec![Mask { components, ..Default::default() }], ..Default::default() };
        let (read_before, shown_before) = (read(&d), shown(&d));
        let [_, [lum, chroma, hue]] = read_before;
        let correction = PointColor {
            lum: lum.into(),
            chroma: chroma.into(),
            hue: f64::from(hue).to_degrees().rem_euclid(360.0),
            sat_shift: -100.0,
            ..Default::default()
        };
        d.masks[0].point_colors = vec![correction];
        let shown_corrected = shown(&d);
        assert_ne!(shown_corrected, shown_before, "the mask's Point Color changes the photo");
        d.masks[0].adjust = LocalAdjustments { grain: 80.0, ..Default::default() };
        assert_ne!(shown(&d), shown_corrected, "so does its grain");
        assert_eq!(read(&d), read_before, "and the samplers read the same colour");
    }

    #[test]
    fn a_mask_point_color_sample_sees_the_photo_before_its_own_stage() {
        use lightcraft_develop::{Process, Treatment};
        use lightcraft_pipeline::colorops::{ColorInput, sample};
        let mut d = DevelopSettings { treatment: Treatment::Bw, ..Default::default() };
        d.profile.id = "lc.mono".into();
        let mask = |id| Mask { id, point_colors: vec![Default::default()], ..Default::default() };
        d.masks = vec![mask(1), mask(2), mask(3)];
        super::before_mask_point_color(&mut d, 2);
        assert_eq!((d.treatment, d.profile.id.as_str()), (Treatment::Color, "lc.color"), "sampled in colour");
        let held: Vec<usize> = d.masks.iter().map(|m| m.point_colors.len()).collect();
        assert_eq!(held, [1, 0, 0], "the earlier mask's samples stay, this one's and later ones' go");
        // the colour tools come before this stage, the vignette and the grain after it; the tone curves come after it up
        // to V17 and before it from V18
        let src = lightcraft_raster::Rgb32f::filled(48, 48, [0.3, 0.08, 0.05]);
        let info = lightcraft_pipeline::SourceInfo::default();
        for (process, curve_seen) in [(Process::V17, false), (Process::V18, true)] {
            let read = |edit: &dyn Fn(&mut DevelopSettings)| {
                let mut d = DevelopSettings { process: process.version(), ..Default::default() };
                edit(&mut d);
                sample(&src, &info, &d, Point::new(0.5, 0.5), ColorInput::MaskPoint).expect("a sample")
            };
            let plain = read(&|_| {});
            assert_ne!(read(&|d| d.color.saturation = 40.0), plain, "{process:?}: the colour tools");
            assert_ne!(read(&|d| d.grading.global.lum = 40.0), plain, "{process:?}: colour grading is one of them");
            assert_eq!(read(&|d| (d.vignette.amount, d.grain.amount) = (-80.0, 80.0)), plain, "{process:?}: vignette, grain");
            assert_eq!(read(&|d| d.curve.lights = 60.0) != plain, curve_seen, "{process:?}: the tone curves");
        }
    }
}
