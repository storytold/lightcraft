//! Base rendering profiles, backed by `craft_develop::profiles`, and the looks of imported profiles
//! that carry develop settings of their own ([`Look`], resolved through the render's
//! [`crate::SourceInfo::profiles`]).

use std::borrow::Cow;

use lightcraft_develop::controls::{self, Section};
use lightcraft_develop::{DevelopSettings, PointSpline, Process, ToneCurve, Treatment, VignetteStyle};
use lightcraft_geom::Point;

pub use craft_develop::profiles::LOOK_IDS;

/// The develop settings an imported profile applies as part of its look, as differences from the
/// default settings, so they add to the photo's own sliders (which don't move) in proportion to
/// the profile's Amount, like the built-in profiles' looks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// (control id, difference from its default at 100 %).
    deltas: Vec<(&'static str, f64)>,
    /// The profile turns the photo black and white (at any Amount above 0).
    bw: bool,
    /// Point curves (master, red, green, blue) that aren't the identity.
    curves: [Option<Vec<Point>>; 4],
    /// The post-crop vignette's style, when the look has a vignette of its own in a style other
    /// than the default, or in a style its settings state ([`Look::with_style_stated`]): it applies
    /// with the look's vignette, at any Amount above 0.
    vignette_style: Option<VignetteStyle>,
    /// Whether the Amount scales the look; a profile that doesn't support it always applies fully.
    supports_amount: bool,
}

/// A [`Look`]'s content as plain data ([`Look::parts`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LookParts {
    deltas: Vec<(String, f64)>,
    bw: bool,
    curves: [Option<Vec<Point>>; 4],
    vignette_style: Option<VignetteStyle>,
    supports_amount: bool,
}

/// The sections whose sliders a profile's look may move: not white balance, the photo's framing,
/// lens corrections, the profile itself or per-photo retouching.
fn look_section(c: &controls::ControlSpec) -> bool {
    !c.id.starts_with("wb.")
        && !matches!(c.section, Section::Optics | Section::Geometry | Section::Profile | Section::PointColor | Section::RedEye | Section::LensBlur)
}

/// Whether point curve `c` changes nothing: the renderer's own test ([`ToneCurve::point_curve_is_identity`]), so a
/// curve the render treats as the identity is one here too, both for the look's curves and for the photo's own, which
/// a look's curve replaces only when it is the identity. That is a curve with fewer than two distinct x values (as the
/// spline counts them), or points on the diagonal that reach both corners; a straight curve with its ends moved in
/// holds flat past them and is not.
fn identity(c: &[Point]) -> bool {
    ToneCurve::point_curve_is_identity(c)
}

impl Look {
    /// The look of a profile whose settings are `look` (its partial settings over the defaults).
    pub fn new(look: &DevelopSettings, supports_amount: bool) -> Look {
        Look::with_style_stated(look, supports_amount, false)
    }

    /// [`Look::new`] for a profile whose settings state their vignette's style (`style_stated`): with a vignette of
    /// its own, the look then puts that style on the photo even when it is the default one, as it does any other.
    pub fn with_style_stated(look: &DevelopSettings, supports_amount: bool, style_stated: bool) -> Look {
        let base = DevelopSettings::default();
        let deltas = controls::CONTROLS
            .iter()
            .filter(|c| look_section(c))
            .filter_map(|c| {
                let d = controls::get(look, c.id)? - controls::get(&base, c.id)?;
                (d.is_finite() && d != 0.0).then_some((c.id, d))
            })
            .collect();
        let curve = |c: &Vec<Point>| (!identity(c)).then(|| c.clone());
        let v = &look.vignette;
        let vignette_style = ((style_stated || v.style != VignetteStyle::default()) && v.amount != 0.0).then_some(v.style);
        Look {
            deltas,
            bw: look.treatment == Treatment::Bw,
            curves: [curve(&look.curve.master), curve(&look.curve.red), curve(&look.curve.green), curve(&look.curve.blue)],
            vignette_style,
            supports_amount,
        }
    }

    /// Its content as plain data ([`LookParts`]): what crosses to a render worker, which has no session to build it
    /// from. [`Look::from_parts`] gives the same look back.
    pub fn parts(&self) -> LookParts {
        LookParts {
            deltas: self.deltas.iter().map(|(id, d)| ((*id).to_string(), *d)).collect(),
            bw: self.bw,
            curves: self.curves.clone(),
            vignette_style: self.vignette_style,
            supports_amount: self.supports_amount,
        }
    }

    /// The look [`Look::parts`] was taken from (a control id this build doesn't know is left out).
    pub fn from_parts(p: LookParts) -> Look {
        let deltas = p
            .deltas
            .iter()
            .filter_map(|(id, d)| controls::CONTROLS.iter().find(|c| c.id == id.as_str() && look_section(c)).map(|c| (c.id, *d)))
            .collect();
        Look { deltas, bw: p.bw, curves: p.curves, vignette_style: p.vignette_style, supports_amount: p.supports_amount }
    }

    /// Whether the look changes a render at profile Amount `amount` (0–200 %): it has something to apply, and the
    /// Amount applies it ([`effective`]: a look without an Amount applies fully at any).
    pub fn applies_at(&self, amount: f64) -> bool {
        !self.is_empty() && (!self.supports_amount || (amount / 100.0).clamp(0.0, 2.0) > 0.0)
    }

    /// Whether the Amount scales the look (a profile that doesn't support it always applies fully).
    pub fn supports_amount(&self) -> bool {
        self.supports_amount
    }

    /// Whether the look changed a render at strength `k` (the fraction its profile applies it at:
    /// [`crate::imported::ImportedProfile::look_strength`]): `k` is above 0 and something of it is in the resolved
    /// settings. `look_applied` is what the resolution put in them ([`resolve`], [`crate::Plan::profile_look_applied`]):
    /// a look whose only part is a point curve the photo has one of its own of (which stays: [`Self::apply`]) applied
    /// nothing, and that can't be read from the resolved curve (the photo's own can equal the look's).
    pub fn applied_to(&self, look_applied: bool, k: f64) -> bool {
        if self.is_empty() || k.is_nan() || k <= 0.0 {
            return false;
        }
        !self.deltas.is_empty() || self.bw || self.vignette_style.is_some() || look_applied
    }

    /// Whether the look changes anything.
    pub fn is_empty(&self) -> bool {
        self.deltas.is_empty() && !self.bw && self.curves.iter().all(Option::is_none) && self.vignette_style.is_none()
    }

    /// The look at full strength over the default settings: what of a profile's settings it
    /// carries (compare with them to find what it leaves out).
    pub fn at_full(&self) -> DevelopSettings {
        let mut d = DevelopSettings::default();
        let _ = self.apply(&mut d, 1.0);
        d
    }

    /// A fingerprint of the look's content (stable across runs: the same look gives the same
    /// number), for render cache keys.
    pub fn fingerprint(&self) -> u64 {
        let mut h = crate::imported::Fnv::new();
        h.str("look");
        for (id, d) in &self.deltas {
            h.str(id).f64(*d);
        }
        h.u64(u64::from(self.bw));
        for c in &self.curves {
            match c {
                Some(c) => {
                    h.u64(c.len() as u64);
                    for p in c {
                        h.f64(p.x).f64(p.y);
                    }
                }
                None => {
                    h.u64(u64::MAX);
                }
            }
        }
        h.u64(self.vignette_style.map_or(0, |s| s as u64 + 1)).u64(u64::from(self.supports_amount));
        h.finish()
    }

    /// The unclamped offset this look adds to control `id` at strength `k`.
    fn delta(&self, id: &str, k: f64) -> f64 {
        self.deltas.iter().find(|(cid, _)| *cid == id).map_or(0.0, |(_, d)| d * k)
    }

    /// `s` with this look applied at `k` (the Amount as a fraction, 0–2). Returns whether it put anything in them: a
    /// slider, black and white, a vignette style, or a point curve where the photo had none of its own.
    fn apply(&self, s: &mut DevelopSettings, k: f64) -> bool {
        let mut applied = !self.deltas.is_empty() || self.bw || self.vignette_style.is_some();
        for (id, d) in &self.deltas {
            if let Some(v) = controls::get(s, id) {
                controls::set(s, id, v + d * k);
            }
        }
        if self.bw {
            s.treatment = Treatment::Bw;
        }
        if let Some(style) = self.vignette_style {
            s.vignette.style = style;
        }
        // a curve the photo has of its own stays: two point curves don't add up
        let process = s.process.process();
        let mine = [&mut s.curve.master, &mut s.curve.red, &mut s.curve.green, &mut s.curve.blue];
        for (theirs, mine) in self.curves.iter().zip(mine) {
            if let Some(c) = theirs
                && identity(mine)
            {
                *mine = scaled(c, k, process);
                applied = true;
            }
        }
        applied
    }
}

/// A look's point curve `c` at `k` (the Amount as a fraction, 0–2): each point moved that far from the diagonal.
///
/// A curve that stops short of a corner also holds flat past its first and last point (the spline keeps their `y`
/// for every `x` beyond), and that part has an effect of its own. Below full strength that curve is scaled as a whole,
/// from the diagonal toward the full-strength curve (`x + (y - x) * k` at each `x`): it is sampled from the corner
/// (`x` = 0 or 1) to its end and across every interval between its points, at most 1/1024 apart. Moving only its
/// points, with the hold's `y` added at the corners, would change the slopes the spline takes at them, and the curve
/// between its points with it, so that the Amount would not run on into 100. A curve the spline draws as the identity
/// has nothing to hold. The curve is the one `process` draws ([`Process::point_curve`]); where that is the natural
/// spline, what is held is sampled as densely as the rest, or the spline would swing across a long held part.
fn scaled(c: &[Point], k: f64, process: Process) -> Vec<Point> {
    if k < 1.0 && !identity(c) {
        // the points the spline keeps: finite, sorted by x, those within 1e-9 of the one before merged
        let mut p: Vec<Point> = c.iter().copied().filter(|p| p.x.is_finite() && p.y.is_finite()).collect();
        p.sort_by(|a, b| a.x.total_cmp(&b.x));
        p.dedup_by(|a, b| (a.x - b.x).abs() < 1e-9);
        let (lo, hi) = (p[0].x, p[p.len() - 1].x);
        let (hold_lo, hold_hi) = (lo > 1e-9, hi < 1.0 - 1e-9);
        if hold_lo || hold_hi {
            let spline = process.point_curve(&p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>());
            let mut xs = Vec::new();
            if hold_lo {
                xs.extend([0.0, lo - 0.01_f64.min(lo / 2.0)]);
            }
            for w in p.windows(2) {
                let n = ((w[1].x - w[0].x) * 1024.0).ceil().max(1.0) as usize;
                xs.extend((0..n).map(|i| w[0].x + (w[1].x - w[0].x) * i as f64 / n as f64));
            }
            xs.push(hi);
            if hold_hi {
                xs.extend([hi + 0.01_f64.min((1.0 - hi) / 2.0), 1.0]);
            }
            if matches!(spline, PointSpline::Natural(_)) {
                for (a, b) in [(0.0, lo), (hi, 1.0)] {
                    let n = ((b - a) * 1024.0).ceil().max(0.0) as usize;
                    xs.extend((1..n).map(|i| a + (b - a) * i as f64 / n as f64));
                }
                xs.sort_by(f64::total_cmp);
                xs.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
            }
            return xs.into_iter().map(|x| Point::new(x, (x + (spline.eval(x) - x) * k).clamp(0.0, 1.0))).collect();
        }
    }
    c.iter().map(|p| Point::new(p.x, (p.x + (p.y - p.x) * k).clamp(0.0, 1.0))).collect()
}

/// The settings the pipeline actually renders: user settings plus the profile's look (an imported
/// profile's from `info`'s snapshot of the session's imported profiles). See [`resolve`] for whether the look put
/// anything in them.
pub fn effective<'a>(s: &'a DevelopSettings, info: &crate::SourceInfo) -> Cow<'a, DevelopSettings> {
    resolve(s, info).0
}

/// [`effective`], and whether the profile's imported look put something of its own in the settings ([`Look::apply`]).
/// That is render-only state of this resolution, so it is returned beside the settings (and kept on
/// [`crate::Plan::profile_look_applied`]), never stored in them: settings a photo holds, saves, copies or syncs
/// can't carry it.
pub fn resolve<'a>(s: &'a DevelopSettings, info: &crate::SourceInfo) -> (Cow<'a, DevelopSettings>, bool) {
    let craft = crate::bridge::to_craft_settings(s);
    let out = match craft_develop::profiles::effective(&craft) {
        Cow::Borrowed(_) => Cow::Borrowed(s),
        Cow::Owned(modified) => {
            let mut out = s.clone();
            crate::bridge::apply_craft_profile_fields(&mut out, &modified);
            Cow::Owned(out)
        }
    };
    let Some(p) = info.profiles.get(&s.profile.id) else {
        return (out, false);
    };
    // (the strength whether the profile changes a render is judged by too: [`crate::imported::ImportedProfile::applies_at`])
    let k = p.look_strength(s.profile.amount);
    let Some(look) = p.look.as_ref().filter(|_| k > 0.0) else {
        return (out, false);
    };
    let mut out = out.into_owned();
    // (what the look put in, recorded where it is applied: see `Look::applied_to`)
    let applied = look.apply(&mut out, k);
    (Cow::Owned(out), applied)
}

/// The unclamped offsets that `s`'s imported profile from `info` adds to zero-default controls
/// `ids` at `s.profile.amount`, in the same order. Built-in creative looks are intentionally left
/// intact so Auto Tone and Auto B&W do not cancel a chosen creative look (e.g. Red Filter).
pub(crate) fn slider_deltas<const N: usize>(s: &DevelopSettings, info: &crate::SourceInfo, ids: [&str; N]) -> [f64; N] {
    let Some(p) = info.profiles.get(s.profile.id.as_str()) else {
        return [0.0; N];
    };
    let k = p.look_strength(s.profile.amount);
    let Some(look) = p.look.as_ref().filter(|_| k > 0.0) else {
        return [0.0; N];
    };
    ids.map(|cid| {
        let d = look.delta(cid, k);
        if d.is_finite() { d } else { 0.0 }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether a look applied is reported by the resolution, beside the settings: the resolved settings stay plain
    /// settings that save and load unchanged. Before, the flag lived on `DevelopSettings` (never serialized), so
    /// resolved settings that went through saving came back different from what was rendered.
    #[test]
    fn whether_a_look_applied_is_reported_beside_the_settings_not_in_them() {
        let mut l = DevelopSettings::default();
        l.light.contrast = 30.0;
        let mut info = crate::SourceInfo::default();
        info.profiles.set("test:look-flag", crate::imported::Registration { look: Some(Look::new(&l, true)), ..Default::default() });
        let mut s = DevelopSettings::default();
        s.profile.id = "test:look-flag".into();
        s.profile.amount = 100.0;
        let (once, applied) = resolve(&s, &info);
        let once = once.into_owned();
        assert!(applied, "the look applies at 100");
        let json = serde_json::to_string(&once).unwrap();
        assert!(!json.contains("look_applied"), "{json}");
        let back: DevelopSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, once, "resolved settings save and load unchanged");
        let mut other = once.clone();
        other.profile.amount = 0.0;
        assert!(!resolve(&other, &info).1, "Amount 0: no look applies");
        other.profile.id = "lc.color".into();
        other.profile.amount = 100.0;
        assert!(!resolve(&other, &info).1, "a profile without a look");
        assert!(resolve(&once, &info).1, "a look that applies again says so again");
    }

    /// A look's straight curve with its ends moved in: the Amount scales what it holds flat past them.
    #[test]
    fn a_looks_straight_curve_with_moved_ends_follows_the_amount() {
        let c = [Point::new(0.2, 0.2), Point::new(0.5, 0.5), Point::new(0.8, 0.8)];
        for k in [0.01, 0.5, 0.99, 1.0, 2.0] {
            let pts = scaled(&c, k, Process::V31).iter().map(|p| (p.x, p.y)).collect::<Vec<_>>();
            let curve = lightcraft_color::spline::MonotoneCurve::new(&pts);
            for i in 0..=100 {
                let x = f64::from(i) / 100.0;
                let want = x + (x.clamp(0.2, 0.8) - x) * k.min(1.0);
                assert!((curve.eval(x) - want).abs() < 0.003, "Amount {k}, at {x}: {} for {want}", curve.eval(x));
            }
        }
        // one end moved in only
        let pts = scaled(&[Point::new(0.0, 0.0), Point::new(0.8, 0.8)], 0.5, Process::V31).iter().map(|p| (p.x, p.y)).collect::<Vec<_>>();
        let curve = lightcraft_color::spline::MonotoneCurve::new(&pts);
        assert!(curve.eval(0.0).abs() < 1e-9 && (curve.eval(1.0) - 0.9).abs() < 1e-9);
    }

    /// A look curve with an end moved in and a point off the diagonal holds flat past the end at full strength only:
    /// what it holds follows the Amount, from the diagonal (Amount 0) to the full-strength hold.
    #[test]
    fn a_looks_curve_with_a_moved_end_and_a_point_off_the_diagonal_follows_the_amount() {
        let eval = |c: &[Point], k: f64, x: f64| {
            let pts = scaled(c, k, Process::V31).iter().map(|p| (p.x, p.y)).collect::<Vec<_>>();
            lightcraft_color::spline::MonotoneCurve::new(&pts).eval(x)
        };
        // a black point: everything darker than 0.1 goes to black at full strength
        let black = [Point::new(0.1, 0.0), Point::new(1.0, 1.0)];
        let mut last = f64::INFINITY;
        for k in [0.0, 0.01, 0.25, 0.5, 0.75, 0.99, 1.0] {
            let y = eval(&black, k, 0.05);
            assert!((y - 0.05 * (1.0 - k)).abs() < 0.003, "Amount {k}: {y}");
            assert!(y < last, "falls steadily towards the full-strength value");
            last = y;
        }
        // a lifted black and a held white, both off the diagonal
        let ends = [Point::new(0.2, 0.3), Point::new(0.5, 0.5), Point::new(0.8, 0.7)];
        for k in [0.01, 0.5, 0.99, 1.0] {
            assert!((eval(&ends, k, 0.0) - 0.3 * k).abs() < 0.003, "Amount {k}: black {}", eval(&ends, k, 0.0));
            assert!((eval(&ends, k, 1.0) - (1.0 + (0.7 - 1.0) * k)).abs() < 0.003, "Amount {k}: white {}", eval(&ends, k, 1.0));
        }
    }

    /// The Amount runs on into 100: a nonlinear curve with its ends moved in is, just below full strength, the curve
    /// at full strength, between its points as well as past its ends.
    #[test]
    fn a_looks_curve_with_moved_ends_is_continuous_into_full_strength() {
        let eval = |c: &[Point], k: f64, x: f64| {
            let pts = scaled(c, k, Process::V31).iter().map(|p| (p.x, p.y)).collect::<Vec<_>>();
            lightcraft_color::spline::MonotoneCurve::new(&pts).eval(x)
        };
        let curves = [
            vec![Point::new(0.2, 0.1), Point::new(0.3, 0.8), Point::new(0.8, 0.9)],
            vec![Point::new(0.1, 0.0), Point::new(0.5, 0.3), Point::new(0.9, 1.0)],
        ];
        for c in &curves {
            for k in [0.999, 1.0 - 1e-12] {
                for i in 0..=1000 {
                    let x = f64::from(i) / 1000.0;
                    let (a, b) = (eval(c, k, x), eval(c, 1.0, x));
                    assert!((a - b).abs() < 0.01, "Amount {k}, at {x}: {a} for {b}");
                }
                // between its points, away from the corner at an end
                assert!((eval(&curves[0], k, 0.2402) - eval(&curves[0], 1.0, 0.2402)).abs() < 0.002);
            }
        }
    }

    /// Two diagonal points the spline merges (within 1e-9) draw the identity at Amount 100, so the look has no curve
    /// and Amount 50 has no hold that Amount 100 lacks.
    #[test]
    fn a_looks_curve_of_merged_points_is_the_identity_at_every_amount() {
        let c = [Point::new(0.5, 0.5), Point::new(0.5 + 5e-10, 0.5 + 5e-10)];
        let mut l = DevelopSettings::default();
        l.curve.master = c.to_vec();
        assert_eq!(Look::new(&l, true).curves[0], None);
        let black = |k: f64| {
            let pts = scaled(&c, k, Process::V31).iter().map(|p| (p.x, p.y)).collect::<Vec<_>>();
            lightcraft_color::spline::MonotoneCurve::new(&pts).eval(0.0)
        };
        assert!((black(0.5) - black(1.0)).abs() < 1e-9, "{} at 50, {} at 100", black(0.5), black(1.0));
    }

    /// Below full strength a look's curve with its ends moved in is scaled along the spline the process draws.
    #[test]
    fn a_looks_curve_with_moved_ends_follows_the_processs_spline() {
        let c = [Point::new(0.2, 0.1), Point::new(0.3, 0.8), Point::new(0.8, 0.9)];
        let own: Vec<(f64, f64)> = c.iter().map(|p| (p.x, p.y)).collect();
        for process in [Process::V31, Process::V37, Process::V41] {
            let full = process.point_curve(&own);
            for k in [0.5, 0.999] {
                let pts: Vec<(f64, f64)> = scaled(&c, k, process).iter().map(|p| (p.x, p.y)).collect();
                let curve = process.point_curve(&pts);
                for i in 0..=1000 {
                    let x = f64::from(i) / 1000.0;
                    let want = (x + (full.eval(x) - x) * k).clamp(0.0, 1.0);
                    assert!((curve.eval(x) - want).abs() < 0.01, "{process:?}, Amount {k}, at {x}: {} for {want}", curve.eval(x));
                }
            }
        }
    }

    #[test]
    fn a_registered_look_adds_to_the_sliders_at_the_amount() {
        let mut l = DevelopSettings::default();
        l.light.contrast = 30.0;
        l.color.saturation = -40.0;
        l.wb.temp = 3000.0; // never part of a look
        l.curve.master = vec![Point::new(0.0, 0.1), Point::new(1.0, 1.0)];
        let info = |look: Look| {
            let mut info = crate::SourceInfo::default();
            info.profiles.set("test:look-amount", crate::imported::Registration { look: Some(look), ..Default::default() });
            info
        };
        let with = info(Look::new(&l, true));
        let mut s = DevelopSettings::default();
        s.profile.id = "test:look-amount".into();
        s.light.contrast = 80.0;
        for (amount, contrast, sat, y0) in [(0.0, 80.0, 0.0, None), (50.0, 95.0, -20.0, Some(0.05)), (200.0, 100.0, -80.0, Some(0.2))] {
            s.profile.amount = amount;
            let e = effective(&s, &with);
            assert_eq!((e.light.contrast, e.color.saturation, e.wb.temp), (contrast, sat, s.wb.temp), "{amount}");
            let y = e.curve.master.first().map(|p| p.y);
            assert!(y.zip(y0).map_or(y0.is_none() && identity(&e.curve.master), |(a, b)| (a - b).abs() < 1e-9), "{amount}: {y:?}");
        }
        // a photo curve of three points on the diagonal is the identity to the renderer, and so to the look: the look's
        // curve applies (before, only two points counted, and the photo's do-nothing curve kept the look's off)
        s.profile.amount = 100.0;
        s.curve.master = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.5), Point::new(1.0, 1.0)];
        assert_eq!(effective(&s, &with).curve.master.first().map(|p| p.y), Some(0.1), "the look's curve applies");
        // two points the spline merges draw the identity too: the look's curve applies
        s.curve.master = vec![Point::new(0.5, 0.5), Point::new(0.5, 0.5)];
        assert_eq!(effective(&s, &with).curve.master.first().map(|p| p.y), Some(0.1), "merged points are no curve");
        s.curve.master.clear();
        // and a look whose curve is three points on the diagonal has no curve of its own
        let mut flat = l.clone();
        flat.curve.master = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.5), Point::new(1.0, 1.0)];
        assert_eq!(Look::new(&flat, true).curves[0], None);
        // a look without Amount applies fully
        let fixed = info(Look::new(&l, false));
        s.profile.amount = 0.0;
        assert_eq!(effective(&s, &fixed).color.saturation, -40.0);
        assert!(matches!(effective(&s, &crate::SourceInfo::default()), Cow::Borrowed(_)), "a render without it: nothing");
    }
}
