//! Original scene-linear light scattering, based on public descriptions of Glow controls.
//! Highlight extraction has a soft knee; Range 100 includes midtones, Range 0 only bright
//! sources. Scattering is evaluated on an area-averaged, bounded grid in image-relative units.
//! It runs on the CPU only (the GPU renderer reads the image back for it), before tone mapping,
//! including HDR and deep exports. Highlights are extracted before Exposure, so an Exposure edit
//! scales the scattered light with the image and reuses the light field.
use lightcraft_develop::{DevelopSettings, GlowStyle};
use lightcraft_raster::{Rgb32f, par_rows};

const GRID_EDGE: usize = 768;

pub fn active(s: &DevelopSettings) -> bool {
    s.section_enabled("effects") && s.effects.glow.amount.is_finite() && s.effects.glow.amount > 0.0
}

/// What the light depends on besides the pixels: the Glow settings (not Exposure, applied later).
pub fn key(s: &DevelopSettings) -> String {
    if active(s) { format!("{:?}", s.effects.glow) } else { String::new() }
}

fn bounded(v: f64, lo: f64, hi: f64, default: f64) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) as f32 } else { default as f32 }
}

/// Frames above this many pixels get their Glow light field from a whole-frame proxy when only a
/// window of them is rendered ([`field`]); at or below it a window renders the whole frame, which is
/// exact and cheap enough.
pub const EXACT_WINDOW_PIXELS: usize = 2_500_000;

/// Size of the low-resolution grid Glow scatters on for a frame of `w` x `h` output pixels.
pub fn grid_size(w: usize, h: usize) -> (usize, usize) {
    let scale = grid_scale(w, h);
    (((w as f64 * scale).ceil() as usize).max(1), ((h as f64 * scale).ceil() as usize).max(1))
}

fn grid_scale(w: usize, h: usize) -> f64 {
    (GRID_EDGE as f64 / w.max(h).max(1) as f64).min(1.0)
}

/// The scattered light of a whole frame on the bounded grid: independent of any window of it, so it
/// can be computed once and added to every window (see [`Field::add_to`]).
pub struct Field {
    seed: Rgb32f,
    light: Rgb32f,
    amount: f32,
    tint: [f32; 3],
    halation: bool,
}

/// The light field of the frame `full` (output pixels) whose scene-linear pixels are `img`: the frame
/// itself, or any image of it at least as large as [`grid_size`] (a reduced render of the frame).
/// `None` when Glow is off or `img`/`px_per_long` is unusable.
pub fn field(img: &Rgb32f, s: &DevelopSettings, full: (usize, usize), px_per_long: f64) -> Option<Field> {
    field_with_frame(img, s, full, px_per_long, None)
}

pub(crate) fn field_with_frame(
    img: &Rgb32f,
    s: &DevelopSettings,
    full: (usize, usize),
    px_per_long: f64,
    frame: Option<&crate::geometry::Frame>,
) -> Option<Field> {
    let mut extraction = Extraction::at_size(s, full, (img.width, img.height))?;
    extraction.add_covered_tile(img, (0, 0), frame);
    extraction.finish(s, px_per_long)
}

fn usable(s: &DevelopSettings, full: (usize, usize), px_per_long: f64) -> bool {
    active(s) && full.0 > 0 && full.1 > 0 && px_per_long.is_finite() && px_per_long > 0.0
}

/// The knee and Diffusion flag that decide which radiance seeds the light.
fn extraction_settings(s: &DevelopSettings) -> (f32, bool) {
    let g = &s.effects.glow;
    let range = bounded(g.range, 0.0, 100.0, 50.0) / 100.0;
    (0.88 - 0.78 * range, g.style == GlowStyle::Diffusion)
}

/// The seed of a frame's light accumulated tile by tile at full resolution, so a window of a large
/// frame thresholds the same pixels, averaged per grid cell, as a render of the whole frame does
/// (an isolated 1-2 px lamp survives; a reduced copy of the frame would smear it below the knee).
pub struct Extraction {
    full: (usize, usize),
    input: (usize, usize),
    seed: Rgb32f,
    threshold: f32,
    diffusion: bool,
}

impl Extraction {
    /// `None` when Glow is off.
    pub fn new(s: &DevelopSettings, full: (usize, usize)) -> Option<Self> {
        Self::at_size(s, full, full)
    }

    /// Threshold pixels at `input` resolution, then scatter on the grid for `full`.
    pub(crate) fn at_size(s: &DevelopSettings, full: (usize, usize), input: (usize, usize)) -> Option<Self> {
        if !active(s) || full.0 == 0 || full.1 == 0 || input.0 == 0 || input.1 == 0 {
            return None;
        }
        let (gw, gh) = grid_size(full.0, full.1);
        let (threshold, diffusion) = extraction_settings(s);
        Some(Self { full, input, seed: Rgb32f::new(gw, gh), threshold, diffusion })
    }

    /// Add `tile`, the pixels of the frame from `origin` on (output resolution).
    pub fn add_tile(&mut self, tile: &Rgb32f, origin: (usize, usize)) {
        self.add_covered_tile(tile, origin, None);
    }

    /// `frame` describes the whole input, so its coverage is evaluated at the tile's absolute positions.
    pub(crate) fn add_covered_tile(&mut self, tile: &Rgb32f, origin: (usize, usize), frame: Option<&crate::geometry::Frame>) {
        let coverage = frame.and_then(|f| f.warp.as_ref().map(|warp| (warp, f.out_to_oriented(self.input.0, self.input.1))));
        add_seed(&mut self.seed, tile, origin, self.input, self.threshold, self.diffusion, coverage);
    }

    /// The light field once every tile of the frame was added. `None` when `px_per_long` is unusable.
    pub fn finish(self, s: &DevelopSettings, px_per_long: f64) -> Option<Field> {
        if !usable(s, self.full, px_per_long) {
            return None;
        }
        Some(field_from_seed(self.seed, s, self.full, px_per_long))
    }
}

fn field_from_seed(mut seed: Rgb32f, s: &DevelopSettings, full: (usize, usize), px_per_long: f64) -> Field {
    let g = &s.effects.glow;
    let amount = bounded(g.amount, 0.0, 100.0, 0.0) / 100.0;
    let spread = bounded(g.spread, 0.0, 100.0, 50.0) / 100.0;
    let warmth = bounded(g.warmth, -100.0, 100.0, 0.0) / 100.0;
    let softness = bounded(g.softness, 0.0, 100.0, 50.0) / 100.0;
    let angle = bounded(g.direction, -180.0, 180.0, 0.0).to_radians();
    let scale = grid_scale(full.0, full.1);
    if g.style == GlowStyle::Halation {
        // Film-like halation is warm even around blue lamps, rather than a channelwise tint.
        for p in &mut seed.data {
            let l = p[0] * 0.2627 + p[1] * 0.6780 + p[2] * 0.0593;
            *p = [l; 3];
        }
    }
    let radius = ((0.001 + 0.039 * spread * spread) * (px_per_long * scale) as f32).clamp(0.0, GRID_EDGE as f32);
    let directional = matches!(g.style, GlowStyle::Motion | GlowStyle::Streak);
    let mut light = seed.clone();
    // Three separable box convolutions approximate a Gaussian in linear time.
    let blur_radius = if directional { radius * (0.02 + 0.28 * softness) } else { radius };
    for _ in 0..3 {
        light = smooth_blur(&light, blur_radius * 0.58);
    }
    if directional {
        light = trail(&light, radius * 4.0, angle, g.style == GlowStyle::Streak);
    }
    let tint = if g.style == GlowStyle::Halation {
        [1.6 + 0.4 * warmth, 0.35 + 0.15 * warmth, 0.08]
    } else {
        [1.0 + 0.35 * warmth, 1.0, 1.0 - 0.35 * warmth]
    };
    Field { seed, light, amount, tint, halation: g.style == GlowStyle::Halation }
}

impl Field {
    /// Add the light to `img`, the window of the frame `full` whose top-left pixel is `origin`.
    pub fn add_to(&self, img: &mut Rgb32f, origin: (usize, usize), full: (usize, usize)) {
        add_light(img, origin, full, self);
    }
}

pub fn apply(img: &mut Rgb32f, s: &DevelopSettings, px_per_long: f64) {
    let full = (img.width, img.height);
    if let Some(f) = field(img, s, full, px_per_long) {
        f.add_to(img, (0, 0), full);
    }
}

/// A pixel's contribution to the seed: its radiance times how far it crosses the extraction knee.
fn weighted(p: [f32; 3], threshold: f32, diffusion: bool) -> [f32; 3] {
    let p = p.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    // Rec.2020 luminance, the pipeline's scene-linear working space.
    let l = p[0] * 0.2627 + p[1] * 0.6780 + p[2] * 0.0593;
    // A luminance-only cutoff rejects saturated blue/red lamps that look bright.
    // A modest peak-channel contribution preserves those emitters, while the
    // perceptual knee leaves dark background pixels out at ordinary Range values.
    let peak = p[0].max(p[1]).max(p[2]);
    let brightness = (0.65 * l + 0.35 * peak).sqrt();
    let t = ((brightness - (threshold - 0.08)) / 0.16).clamp(0.0, 1.0);
    let mask = t * t * (3.0 - 2.0 * t);
    let weight = if diffusion { 0.25 + 0.75 * mask } else { mask };
    p.map(|v| v * weight)
}

/// The grid cells (of `cells`) that pixel `i` of `n` overlaps along an axis, each with the share of the
/// cell it covers. Cells have equal sizes, so every pixel weighs the same wherever it lies.
fn shares(i: usize, n: usize, cells: usize) -> impl Iterator<Item = (usize, f32)> {
    // in units where a cell is `n` long and a pixel `cells`
    let (a, b) = (i * cells, (i + 1) * cells);
    (a / n..=(b - 1) / n).map(move |c| (c, (b.min((c + 1) * n) - a.max(c * n)) as f32 / n as f32))
}

/// Add to `seed` the light of `img`, the pixels from `origin` on of an image of `full` pixels.
/// Area-averages the extracted radiance, rather than thresholding an already reduced image:
/// tiny bright lamps must contribute even when a grid cell mostly contains dark pixels.
fn add_seed(
    seed: &mut Rgb32f,
    img: &Rgb32f,
    origin: (usize, usize),
    full: (usize, usize),
    threshold: f32,
    diffusion: bool,
    coverage: Option<(&crate::optics::Warp, lightcraft_geom::Affine)>,
) {
    let (w, h) = (seed.width, seed.height);
    let (iw, ih) = (img.width.min(full.0.saturating_sub(origin.0)), img.height.min(full.1.saturating_sub(origin.1)));
    let coverage = match coverage.and_then(|(warp, map)| warp.block_coverage(&map, origin.0, origin.0 + iw, origin.1, origin.1 + ih)) {
        Some(false) => return,
        Some(true) => None,
        None => coverage,
    };
    let columns: Vec<(usize, usize, f32)> = (0..iw).flat_map(|x| shares(origin.0 + x, full.0, w).map(move |(cx, share)| (x, cx, share))).collect();
    for y in 0..ih {
        for (cy, sy) in shares(origin.1 + y, full.1, h) {
            for &(x, cx, sx) in &columns {
                if coverage.is_some_and(|(warp, map)| !warp.covers(&map, origin.0 + x, origin.1 + y)) {
                    continue;
                }
                let v = weighted(img.get(x, y), threshold, diffusion);
                let cell = &mut seed.data[cy * w + cx];
                for c in 0..3 {
                    cell[c] += v[c] * sx * sy;
                }
            }
        }
    }
}

#[cfg(test)]
fn extract_seed(img: &Rgb32f, w: usize, h: usize, threshold: f32, diffusion: bool) -> Rgb32f {
    let mut seed = Rgb32f::new(w, h);
    add_seed(&mut seed, img, (0, 0), (img.width, img.height), threshold, diffusion, None);
    seed
}

fn add_light(img: &mut Rgb32f, origin: (usize, usize), full: (usize, usize), f: &Field) {
    let (w, h) = (f.seed.width, f.seed.height);
    let (fw, fh) = (full.0.max(1), full.1.max(1));
    let width = img.width;
    par_rows(&mut img.data, width, |y, row| {
        for (x, p) in row.iter_mut().enumerate() {
            let gx = ((x + origin.0) as f32 + 0.5) * w as f32 / fw as f32 - 0.5;
            let gy = ((y + origin.1) as f32 + 0.5) * h as f32 / fh as f32 - 0.5;
            let glow = sample(&f.light, gx, gy);
            let source = sample(&f.seed, gx, gy);
            for c in 0..3 {
                let halo = if f.halation { (glow[c] - source[c]).max(0.0) } else { glow[c] };
                // Keep scene headroom: output conversion/tone mapping happens downstream.
                let v = p[c] + f.amount * halo * f.tint[c];
                if v.is_finite() {
                    p[c] = v;
                }
            }
        }
    });
}

fn box_blur(src: &Rgb32f, radius: usize) -> Rgb32f {
    let r = radius.min(GRID_EDGE) as isize;
    if r == 0 {
        return src.clone();
    }
    let mut tmp = Rgb32f::new(src.width, src.height);
    let mut out = tmp.clone();
    let div = (2 * r + 1) as f32;
    for y in 0..src.height {
        let mut sum = [0.0; 3];
        for k in -r..=r {
            let p = pixel_zero(src, k, y as isize);
            for c in 0..3 {
                sum[c] += p[c];
            }
        }
        for x in 0..src.width {
            tmp.set(x, y, sum.map(|v| v / div));
            let a = pixel_zero(src, x as isize - r, y as isize);
            let b = pixel_zero(src, x as isize + r + 1, y as isize);
            for c in 0..3 {
                sum[c] += b[c] - a[c];
            }
        }
    }
    for x in 0..src.width {
        let mut sum = [0.0; 3];
        for k in -r..=r {
            let p = pixel_zero(&tmp, x as isize, k);
            for c in 0..3 {
                sum[c] += p[c];
            }
        }
        for y in 0..src.height {
            out.set(x, y, sum.map(|v| (v / div).max(0.0)));
            let a = pixel_zero(&tmp, x as isize, y as isize - r);
            let b = pixel_zero(&tmp, x as isize, y as isize + r + 1);
            for c in 0..3 {
                sum[c] += b[c] - a[c];
            }
        }
    }
    out
}

/// Interpolate neighbouring box radii so small Spread/Softness changes never disappear
/// through rounding (especially in reduced previews).
fn smooth_blur(src: &Rgb32f, radius: f32) -> Rgb32f {
    let radius = radius.clamp(0.0, GRID_EDGE as f32);
    let lo = radius.floor() as usize;
    let fraction = radius - lo as f32;
    let mut out = box_blur(src, lo);
    if fraction > 0.0 {
        let upper = box_blur(src, lo.saturating_add(1));
        for (p, q) in out.data.iter_mut().zip(&upper.data) {
            for c in 0..3 {
                p[c] += fraction * (q[c] - p[c]);
            }
        }
    }
    out
}

fn sample(src: &Rgb32f, x: f32, y: f32) -> [f32; 3] {
    let (x, y) = (x.clamp(0.0, src.width.saturating_sub(1) as f32), y.clamp(0.0, src.height.saturating_sub(1) as f32));
    let (ix, iy) = (x.floor() as isize, y.floor() as isize);
    let (fx, fy) = (x - ix as f32, y - iy as f32);
    let (a, b, c, d) = (src.get_clamped(ix, iy), src.get_clamped(ix + 1, iy), src.get_clamped(ix, iy + 1), src.get_clamped(ix + 1, iy + 1));
    std::array::from_fn(|i| (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy)
}

fn pixel_zero(src: &Rgb32f, x: isize, y: isize) -> [f32; 3] {
    if x < 0 || y < 0 || x >= src.width as isize || y >= src.height as isize { [0.0; 3] } else { src.get(x as usize, y as usize) }
}

/// Sample with zero radiance outside the sensor, rather than repeating an edge lamp.
fn sample_zero(src: &Rgb32f, x: f32, y: f32) -> [f32; 3] {
    let (ix, iy) = (x.floor() as isize, y.floor() as isize);
    let (fx, fy) = (x - ix as f32, y - iy as f32);
    let (a, b, c, d) = (pixel_zero(src, ix, iy), pixel_zero(src, ix + 1, iy), pixel_zero(src, ix, iy + 1), pixel_zero(src, ix + 1, iy + 1));
    std::array::from_fn(|i| (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy)
}

/// A causal exponential light trail, evaluated in image order along its major axis.
/// Every pixel is visited once; a long trail cannot turn into 64 repeated point stamps.
/// Length is the distance over which about 95% of the scattered energy is distributed.
fn trail_pass(src: &Rgb32f, length: f32, direction: [f32; 2]) -> Rgb32f {
    let [dx, dy] = direction;
    let horizontal = dx.abs() >= dy.abs();
    let major = dx.abs().max(dy.abs()).max(1e-6);
    let [sx, sy] = [dx / major, dy / major];
    let decay = (-3.0 / (length * major).max(1e-3)).exp();
    let (extent, cross) = if horizontal { (src.width, src.height) } else { (src.height, src.width) };
    let forward = if horizontal { dx >= 0.0 } else { dy >= 0.0 };
    let mut out = Rgb32f::new(src.width, src.height);
    for step in 0..extent {
        let along = if forward { step } else { extent - 1 - step };
        for offset in 0..cross {
            let (x, y) = if horizontal { (along, offset) } else { (offset, along) };
            let previous = sample_zero(&out, x as f32 - sx, y as f32 - sy);
            let p = src.get(x, y);
            out.set(x, y, std::array::from_fn(|c| (1.0 - decay) * p[c] + decay * previous[c]));
        }
    }
    out
}

fn trail(src: &Rgb32f, length: f32, angle: f32, symmetric: bool) -> Rgb32f {
    if src.width == 0 || src.height == 0 || !length.is_finite() || length <= 0.0 || !angle.is_finite() {
        return src.clone();
    }
    let (dy, dx) = angle.sin_cos();
    let mut out = trail_pass(src, length, [dx, dy]);
    if symmetric {
        let other = trail_pass(src, length, [-dx, -dy]);
        for (a, b) in out.data.iter_mut().zip(&other.data) {
            for c in 0..3 {
                a[c] = (a[c] + b[c]) * 0.5;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn settings(style: GlowStyle) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.effects.glow.style = style;
        s.effects.glow.amount = 100.0;
        s.effects.glow.spread = 100.0;
        s
    }
    fn lamp() -> Rgb32f {
        Rgb32f::from_fn(129, 129, |x, y| if (60..69).contains(&x) && (60..69).contains(&y) { [4.0; 3] } else { [0.0; 3] })
    }
    /// The reporter's Motion settings must include saturated coloured light sources.
    #[test]
    fn motion_at_reported_settings_spreads_blue_lights() {
        let mut s = settings(GlowStyle::Motion);
        s.effects.glow.amount = 23.0;
        s.effects.glow.range = 81.0;
        s.effects.glow.spread = 47.0;
        s.effects.glow.warmth = 46.0;
        s.effects.glow.softness = 50.0;
        let src = Rgb32f::from_fn(129, 65, |x, y| if (61..68).contains(&x) && (29..36).contains(&y) { [0.0, 0.0, 1.0] } else { [0.0; 3] });
        let mut out = src.clone();
        apply(&mut out, &s, 129.0);
        assert!(out.get(72, 32)[2] > 0.001, "a blue light must have a continuous visible trail at Amount 23, Range 81");
        assert!(out.data.iter().all(|p| p[0] == 0.0 && p[1] == 0.0), "Motion preserves the light's colour");
    }
    #[test]
    fn directional_scattering_does_not_replicate_lights_on_the_frame_edge() {
        for symmetric in [false, true] {
            let src = Rgb32f::from_fn(257, 33, |x, y| if x == 0 && y == 16 { [1.0; 3] } else { [0.0; 3] });
            let out = trail(&src, 80.0, 0.0, symmetric);
            let energy: f32 = out.data.iter().map(|p| p[0]).sum();
            assert!(energy <= 1.001, "edge extension must not manufacture light: {energy}, symmetric={symmetric}");
        }
    }
    #[test]
    fn bloom_at_the_border_does_not_manufacture_light() {
        let mut src = Rgb32f::new(129, 65);
        src.set(0, 32, [1.0; 3]);
        let mut out = src.clone();
        apply(&mut out, &settings(GlowStyle::Bloom), 129.0);
        let total: f32 = out.data.iter().map(|p| p[0]).sum();
        assert!(total <= 2.001, "scattering plus the preserved source must not exceed twice the input energy: {total}");
    }

    #[test]
    fn a_long_sharp_motion_trail_has_no_repeated_point_gaps() {
        let src = Rgb32f::from_fn(384, 33, |x, y| if x == 32 && y == 16 { [1.0; 3] } else { [0.0; 3] });
        let out = trail(&src, 180.0, 0.0, false);
        for x in 33..180 {
            assert!(out.get(x, 16)[0] > 0.0, "the point trail contains a gap at {x}");
        }
    }

    #[test]
    fn small_softness_changes_are_not_rounded_away() {
        let mut s = settings(GlowStyle::Motion);
        s.effects.glow.spread = 47.0;
        s.effects.glow.softness = 0.0;
        let src = lamp();
        let mut a = src.clone();
        apply(&mut a, &s, 129.0);
        s.effects.glow.softness = 10.0;
        let mut b = src.clone();
        apply(&mut b, &s, 129.0);
        assert_ne!(a, b, "the first Softness steps must affect the trail even on a preview");
    }

    /// Grid cells hold a whole number of pixels only by chance: a lone lamp must seed as much light
    /// wherever it lies among them.
    #[test]
    fn a_lamp_seeds_the_same_light_wherever_it_lies() {
        let total = |x: usize, y: usize| {
            let mut img = Rgb32f::new(1000, 1000);
            img.set(x, y, [6.0; 3]);
            let (w, h) = grid_size(1000, 1000);
            extract_seed(&img, w, h, 0.5, false).data.iter().map(|p| p[1]).sum::<f32>()
        };
        let (a, b) = (total(499, 499), total(500, 500));
        assert!(a > 0.0 && (a - b).abs() < 0.001 * a, "{a} and {b}");
    }

    #[test]
    fn zero_disabled_and_dark_are_identity() {
        let src = lamp();
        let mut out = src.clone();
        apply(&mut out, &DevelopSettings::default(), 129.0);
        assert_eq!(out, src);
        let mut s = settings(GlowStyle::Bloom);
        s.set_section_enabled("effects", false);
        apply(&mut out, &s, 129.0);
        assert_eq!(out, src);
        for style in [GlowStyle::Bloom, GlowStyle::Diffusion, GlowStyle::Halation, GlowStyle::Motion, GlowStyle::Streak] {
            let mut black = Rgb32f::new(129, 129);
            apply(&mut black, &settings(style), 129.0);
            assert!(black.data.iter().all(|p| *p == [0.0; 3]));
        }
    }
    #[test]
    fn styles_scatter_light_with_distinct_shapes_and_color() {
        let mut bloom = lamp();
        apply(&mut bloom, &settings(GlowStyle::Bloom), 129.0);
        assert!(bloom.get(75, 64)[0] > 0.0);
        assert!((bloom.get(75, 64)[0] - bloom.get(64, 75)[0]).abs() < 1e-5);
        let mut halation = lamp();
        apply(&mut halation, &settings(GlowStyle::Halation), 129.0);
        let p = halation.get(75, 64);
        assert!(p[0] > p[1] && p[1] > p[2]);
        let mut motion = lamp();
        apply(&mut motion, &settings(GlowStyle::Motion), 129.0);
        assert!(motion.get(80, 64)[0] > motion.get(48, 64)[0]);
        let mut streak = lamp();
        apply(&mut streak, &settings(GlowStyle::Streak), 129.0);
        assert!((streak.get(80, 64)[0] - streak.get(48, 64)[0]).abs() < 1e-4);
        assert!(streak.get(80, 64)[0] > streak.get(64, 80)[0]);
    }
    #[test]
    fn radii_scale_with_resolution_and_strength_is_linear() {
        let mut s = settings(GlowStyle::Bloom);
        let source = |edge: usize| {
            Rgb32f::from_fn(edge, edge, |x, y| {
                if (edge * 7 / 16..edge * 9 / 16).contains(&x) && (edge * 7 / 16..edge * 9 / 16).contains(&y) { [2.0; 3] } else { [0.0; 3] }
            })
        };
        let mut small = source(256);
        let mut big = source(512);
        apply(&mut small, &s, 256.0);
        apply(&mut big, &s, 512.0);
        let energy =
            |out: &Rgb32f, base: &Rgb32f| out.data.iter().zip(&base.data).map(|(a, b)| (a[0] - b[0]) as f64).sum::<f64>() / out.data.len() as f64;
        assert!((energy(&small, &source(256)) - energy(&big, &source(512))).abs() < 0.001);
        let mut half = source(256);
        s.effects.glow.amount = 50.0;
        apply(&mut half, &s, 256.0);
        assert!((half.get(160, 128)[0] * 2.0 - small.get(160, 128)[0]).abs() < 1e-5);
        s.effects.glow.spread = 0.0;
        let mut tight = source(256);
        apply(&mut tight, &s, 256.0);
        assert!(small.get(160, 128)[0] > tight.get(160, 128)[0]);
    }

    #[test]
    fn range_warmth_direction_and_diffusion_work() {
        let mut s = settings(GlowStyle::Bloom);
        s.effects.glow.range = 0.0;
        let src = Rgb32f::filled(32, 32, [0.4; 3]);
        let mut a = src.clone();
        apply(&mut a, &s, 32.0);
        assert_eq!(a, src);
        s.effects.glow.range = 100.0;
        s.effects.glow.warmth = 100.0;
        apply(&mut a, &s, 32.0);
        assert!(a.get(16, 16)[0] > a.get(16, 16)[2]);
        let mut diffuse = Rgb32f::filled(32, 32, [0.02; 3]);
        apply(&mut diffuse, &settings(GlowStyle::Diffusion), 32.0);
        assert!(diffuse.get(16, 16)[0] > 0.02);
        s = settings(GlowStyle::Motion);
        s.effects.glow.direction = 90.0;
        let mut out = lamp();
        apply(&mut out, &s, 129.0);
        assert!(out.get(64, 80)[0] > out.get(80, 64)[0]);
    }
}

#[cfg(test)]
mod integration_tests {
    use super::tests::settings;
    use super::*;
    use crate::{DeepSamples, OutputDepth, PixelWindow, RenderRequest, SourceInfo, StageCache, render, render_cached};
    use std::sync::Arc;
    #[test]
    fn cached_deep_and_windowed_renders_use_glow() {
        let src = Arc::new(Rgb32f::from_fn(96, 64, |x, y| if x > 42 && x < 54 && y > 25 && y < 39 { [3.0; 3] } else { [0.01; 3] }));
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        let req = RenderRequest::fit(96, 64);
        let cache = StageCache::default();
        let before = render_cached(&src, &info, &s, &req, &cache);
        s.effects.glow.amount = 80.0;
        s.effects.glow.spread = 100.0;
        let after = render_cached(&src, &info, &s, &req, &cache);
        assert_ne!(before.image, after.image);
        assert_eq!(after.image, render(&src, &info, &s, &req).image);
        let win = PixelWindow { x: 32, y: 16, w: 32, h: 32 };
        let mut wr = req;
        wr.window = Some(win);
        assert_eq!(render(&src, &info, &s, &wr).image, after.image.crop(32, 16, 32, 32));
        let mut deep = req;
        deep.depth = OutputDepth::U16;
        let Some(d) = render(&src, &info, &s, &deep).deep else { panic!("missing deep render") };
        assert!(matches!(d.samples, DeepSamples::U16(_)));
        s.effects.glow.amount = 0.0;
        assert_eq!(before.image, render_cached(&src, &info, &s, &req, &cache).image);
    }

    #[test]
    fn alpha_preserving_windows_use_their_own_light_fields() {
        let (w, h) = (2000, 1280);
        // Straight black at 50% alpha, stored flattened onto white.
        let src = Arc::new(Rgb32f::from_fn(w, h, |_, _| [0.5; 3]));
        let alpha = lightcraft_raster::Plane { width: w, height: h, data: vec![0.5; w * h] };
        let info = SourceInfo { alpha: Some(Arc::new(alpha)), ..Default::default() };
        let s = settings(GlowStyle::Bloom);
        let win = PixelWindow { x: 800, y: 500, w: 32, h: 32 };
        let mut req = RenderRequest { window: Some(win), ..RenderRequest::fit(w, h) };
        let cache = crate::GlowFields::default();
        let opaque = crate::plan_shared(&src, &info, &s, &req);
        let opaque_field = crate::glow_field_in(&cache, &src, &info, &opaque).expect("flattened light");
        req.alpha = true;
        let straight = crate::plan_shared(&src, &info, &s, &req);
        let straight_field = crate::glow_field_in(&cache, &src, &info, &straight).expect("straight-colour light");
        let light = |field: &Field, p: &crate::Plan<'_>| {
            let mut pixel = Rgb32f::new(1, 1);
            field.add_to(&mut pixel, p.origin, (p.full.1, p.full.2));
            pixel.get(0, 0)[1]
        };
        assert!(light(&opaque_field, &opaque) > 0.1);
        assert!(light(&straight_field, &straight) < 1e-6);
        req.window = Some(PixelWindow { x: 1000, ..win });
        let panned = crate::plan_shared(&src, &info, &s, &req);
        let reused = crate::glow_field_in(&cache, &src, &info, &panned).expect("shared straight-colour light");
        assert!(Arc::ptr_eq(&straight_field, &reused));
        assert!(Arc::ptr_eq(&opaque_field, &crate::glow_field_in(&cache, &src, &info, &opaque).expect("shared flattened light")));

        let mut larger = RenderRequest { max_w: 3000, max_h: 1920, alpha: false, ..req };
        let mut blurred = s.clone();
        blurred.lens_blur.enabled = true;
        blurred.lens_blur.amount = 0.5;
        let fallback = crate::plan_shared(&src, &info, &blurred, &larger);
        assert!(fallback.glow_size.0 * fallback.glow_size.1 > crate::GLOW_WHOLE_PIXELS);
        assert!(crate::glow_tile_batches(&fallback, 0).is_none(), "Lens Blur requires a whole-frame read");
        let reduced_opaque = crate::glow_field_in(&cache, &src, &info, &fallback).expect("reduced flattened light");
        assert!(light(&reduced_opaque, &fallback) > 0.1);
        larger.alpha = true;
        let fallback = crate::plan_shared(&src, &info, &blurred, &larger);
        let reduced_straight = crate::glow_field_in(&cache, &src, &info, &fallback).expect("reduced straight-colour light");
        assert!(light(&reduced_straight, &fallback) < 1e-5);
    }

    #[test]
    fn canvas_gray_seeds_glow_only_where_the_photo_is_covered() {
        let (w, h) = (120, 80);
        let black = Rgb32f::new(w, h);
        let gray = Rgb32f::from_fn(w, h, |_, _| crate::geometry::BLANK);
        let info = SourceInfo::default();
        let mut s = settings(GlowStyle::Bloom);
        s.geometry.scale = 50.0;
        s.geometry.constrain_crop = false;
        for mut req in [RenderRequest::fit(w, h), RenderRequest::fit(2000, 1400)] {
            let plan = crate::plan(&black, &info, &s, &req);
            let (fw, fh) = (plan.w, plan.h);
            let warp = plan.frame.warp.as_ref().expect("the scaled photo has a warp");
            let map = plan.frame.out_to_oriented(fw, fh);
            let y = fh / 2;
            let edge = (0..fw).find(|&x| warp.covers(&map, x, y)).expect("the photo covers part of the frame");
            assert!(edge > 0, "the photo borders empty canvas");
            let x = edge + 2;
            if fw * fh > EXACT_WINDOW_PIXELS {
                req.window = Some(PixelWindow { x: x - 4, y: y - 4, w: 16, h: 16 });
            }
            let value = |src| {
                let p = crate::plan(src, &info, &s, &req);
                assert_eq!(p.glow_key.is_some(), req.window.is_some());
                let prep = crate::prepare_for_finish(src, &info, &p, &req);
                prep.img.get(x - p.origin.0, y - p.origin.1)[1]
            };
            assert!(value(&black) < 1e-6, "the canvas cannot light the black photo's edge");
            assert!(value(&gray) > crate::geometry::BLANK[1] + 0.1, "real gray at the same edge still emits light");
        }
    }

    #[test]
    fn native_highlights_survive_fit_previews_and_resized_exports() {
        let (w, h) = (192, 128);
        let src = Rgb32f::from_fn(w, h, |x, _| [if x % 2 == 0 { 0.0 } else { 0.9 }; 3]);
        let info = SourceInfo::default();
        let mut on = settings(GlowStyle::Bloom);
        on.effects.glow.range = 0.0;
        let mut off = on.clone();
        off.effects.glow.amount = 0.0;
        let added_light = |req| {
            let center = |s| {
                let p = crate::plan(&src, &info, s, &req);
                crate::prepare_for_finish(&src, &info, &p, &req).img.get(p.w / 2, p.h / 2)[1]
            };
            center(&on) - center(&off)
        };
        let native = added_light(RenderRequest::fit(w, h));
        assert!(native > 0.1);
        for req in [RenderRequest::fit(w / 2, h / 2), RenderRequest::fit(12, 8)] {
            let resized = added_light(req);
            assert!((resized - native).abs() < 0.02, "{resized} against {native} at source size");
        }
        let req = RenderRequest {
            depth: OutputDepth::F32Linear,
            omit_deep_preview: true,
            downscale: crate::Downscale::Sharp,
            ..RenderRequest::exact(w / 2, h / 2)
        };
        let export_center = |s| {
            let deep = render(&src, &info, s, &req).deep.expect("linear export");
            let DeepSamples::F32(samples) = deep.samples else { panic!("float samples expected") };
            samples[(deep.height / 2 * deep.width + deep.width / 2) * 3 + 1]
        };
        assert!(export_center(&on) > export_center(&off) + 0.1);
    }

    #[test]
    fn color_range_picks_match_the_mask_input_after_glow() {
        use crate::{Covered, color_range_sample, color_range_sample_area, masks};
        use lightcraft_develop::MaskShape;
        use lightcraft_geom::Point;
        let (w, h) = (24, 16);
        let src = Rgb32f::from_fn(w, h, |_, _| [0.25; 3]);
        let info = SourceInfo::default();
        let mut s = settings(GlowStyle::Bloom);
        s.effects.glow.range = 100.0;
        let req = RenderRequest::fit(w, h);
        let refine = 50.0;
        let center = Point::new(0.5, 0.5);
        let point = color_range_sample(&src, &info, &s, &req, center).expect("a point inside the image");
        let area =
            color_range_sample_area(&src, &info, &s, &req, [Point::new(0.25, 0.25), Point::new(0.75, 0.75)], Covered { colors: &[], refine }, 1)
                .expect("an area inside the image");
        let p = crate::plan(&src, &info, &s, &req);
        let prep = crate::prepare_for_finish(&src, &info, &p, &req);
        for samples in [vec![point], area.colors] {
            let shape = MaskShape::ColorRange { samples, refine };
            let mask = masks::shape_alpha(&shape, &p.frame, w, h, &prep.img, &prep.log_l, 0.0, None);
            assert!(mask.data[h / 2 * w + w / 2] > 0.95);
        }
    }

    /// An isolated 2 px highlight of a large frame keeps its halo in a window: the light field is
    /// extracted from full-resolution radiance, not from a reduced copy that smears the lamp below
    /// the extraction knee.
    #[test]
    fn an_isolated_tiny_highlight_keeps_its_halo_in_a_window_of_a_large_frame() {
        let (w, h) = (2000, 1400);
        assert!(w * h > EXACT_WINDOW_PIXELS);
        let (lx, ly) = (700, 500);
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| if x.abs_diff(lx) < 2 && y.abs_diff(ly) < 2 { [40.0, 36.0, 30.0] } else { [0.02; 3] }));
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 100.0;
        s.effects.glow.spread = 100.0;
        s.effects.glow.range = 0.0;
        let req = RenderRequest::fit(w, h);
        let full = render(&src, &info, &s, &req).image;
        let win = PixelWindow { x: 560, y: 380, w: 300, h: 260 };
        let mut wr = req;
        wr.window = Some(win);
        let part = render(&src, &info, &s, &wr).image;
        let crop = full.crop(win.x, win.y, win.w, win.h);
        let max_diff = part.data.iter().zip(&crop.data).flat_map(|(a, b)| (0..3).map(move |c| (a[c] as i32 - b[c] as i32).abs())).max().unwrap_or(0);
        let bare = {
            let mut off = s.clone();
            off.effects.glow.amount = 0.0;
            render(&src, &info, &off, &wr).image
        };
        assert_ne!(part.data, bare.data, "the lamp must light its surroundings in the window at all");
        assert!(max_diff <= 3, "window and full render differ by {max_diff} levels");
    }

    /// A corrected red pupil seeds no light in a window of a large frame either: the light field
    /// takes the whole frame's red-eye corrections, also for eyes outside the window.
    #[test]
    fn a_corrected_red_eye_seeds_no_light_in_a_window_of_a_large_frame() {
        let (w, h) = (2000, 1400);
        assert!(w * h > EXACT_WINDOW_PIXELS);
        let (cx, cy, pr) = (900.0_f32, 700.0_f32, 12.0_f32);
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            if d < pr {
                [30.0, 0.2, 0.2]
            } else if d < pr * 2.0 {
                [0.12, 0.1, 0.08]
            } else if d < 60.0 {
                [0.45, 0.3, 0.22]
            } else {
                [0.02; 3]
            }
        }));
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 100.0;
        s.effects.glow.spread = 100.0;
        s.effects.glow.range = 0.0;
        s.red_eye.push(lightcraft_develop::RedEye {
            center: lightcraft_geom::Point::new(0.45, 0.5),
            rx: 0.02,
            ry: 0.02,
            darken: 100.0,
            ..Default::default()
        });
        let req = RenderRequest::fit(w, h);
        let full = render(&src, &info, &s, &req).image;
        // a window beside the eye, which the eye's halo would reach
        let win = PixelWindow { x: 960, y: 600, w: 300, h: 200 };
        let mut wr = req;
        wr.window = Some(win);
        let part = render(&src, &info, &s, &wr).image;
        let crop = full.crop(win.x, win.y, win.w, win.h);
        let max_diff = part.data.iter().zip(&crop.data).flat_map(|(a, b)| (0..3).map(move |c| (a[c] as i32 - b[c] as i32).abs())).max().unwrap_or(0);
        assert!(max_diff <= 3, "window and full render differ by {max_diff} levels");
    }

    /// Noise reduction runs before Glow in a window's light field too: a fine pattern that noise
    /// reduction smooths below the extraction knee seeds no light in either render.
    #[test]
    fn noise_reduction_runs_before_the_light_field_of_a_window() {
        let (w, h) = (2000, 1400);
        assert!(w * h > EXACT_WINDOW_PIXELS);
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| {
            let patch = (600..800).contains(&x) && (400..600).contains(&y);
            if patch && (x + y) % 2 == 0 { [0.9; 3] } else { [0.02; 3] }
        }));
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 100.0;
        s.effects.glow.spread = 100.0;
        s.effects.glow.range = 0.0;
        s.detail.nr_luminance = 100.0;
        let req = RenderRequest::fit(w, h);
        let full = render(&src, &info, &s, &req).image;
        let win = PixelWindow { x: 820, y: 400, w: 300, h: 200 };
        let mut wr = req;
        wr.window = Some(win);
        let part = render(&src, &info, &s, &wr).image;
        let crop = full.crop(win.x, win.y, win.w, win.h);
        let max_diff = part.data.iter().zip(&crop.data).flat_map(|(a, b)| (0..3).map(move |c| (a[c] as i32 - b[c] as i32).abs())).max().unwrap_or(0);
        assert!(max_diff <= 3, "window and full render differ by {max_diff} levels");
    }

    /// An Exposure drag at 100% must not read the whole frame again on every tick.
    #[test]
    fn an_exposure_edit_reuses_the_light_field() {
        let (w, h) = (2000, 1400);
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, _| [0.02 + 0.00002 * x as f32; 3]));
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 80.0;
        let mut req = RenderRequest::fit(w, h);
        req.window = Some(PixelWindow { x: 560, y: 380, w: 300, h: 260 });
        let info = SourceInfo::default();
        let before = crate::plan_shared(&src, &info, &s, &req);
        let cache = crate::GlowFields::default();
        let field = crate::glow_field_in(&cache, &src, &info, &before).expect("a light field");
        let (key, planes) = (before.glow_key, before.pre_nr_key);
        s.light.exposure = 1.5;
        let after = crate::plan_shared(&src, &info, &s, &req);
        assert!(key.is_some());
        assert_eq!((key, planes), (after.glow_key, after.pre_nr_key));
        req.window = Some(PixelWindow { x: 900, y: 650, w: 300, h: 260 });
        let panned = crate::plan_shared(&src, &info, &s, &req);
        let reused = crate::glow_field_in(&cache, &src, &info, &panned).expect("a panned light field");
        assert!(Arc::ptr_eq(&field, &reused));
    }

    /// The cached light field depends on the photo's native size (its noise reduction runs at that
    /// scale), so two plans of the same pixels with different native sizes never share one.
    #[test]
    fn the_light_field_key_follows_the_native_size() {
        let (w, h) = (2000, 1400);
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, _| [0.02 + 0.00002 * x as f32; 3]));
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 80.0;
        let mut req = RenderRequest::fit(w, h);
        req.window = Some(PixelWindow { x: 560, y: 380, w: 300, h: 260 });
        let key = |native: usize| {
            let info = SourceInfo { native_long: Some(native), ..SourceInfo::default() };
            crate::plan(&src, &info, &s, &req).glow_key
        };
        assert!(key(2000).is_some());
        assert_ne!(key(2000), key(6000));
    }

    /// A setting that changes the pixels before Glow without moving a slider must not reuse the field.
    #[test]
    fn the_light_field_key_follows_the_process_and_turned_off_sections() {
        let (w, h) = (2000, 1400);
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, _| [0.02 + 0.00002 * x as f32; 3]));
        let info = SourceInfo::default();
        let mut req = RenderRequest::fit(w, h);
        req.window = Some(PixelWindow { x: 560, y: 380, w: 300, h: 260 });
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 80.0;
        s.optics.defringe_purple_amount = 5.0;
        let key = |s: &DevelopSettings| crate::plan(&src, &info, s, &req).glow_key;
        let mut off = s.clone();
        off.disabled_sections.push("optics".into());
        assert_ne!(key(&s), key(&off), "turning Optics off must rebuild the field");
        let mut old = s.clone();
        old.process = lightcraft_develop::Process::V2.version();
        assert_ne!(key(&s), key(&old), "the process changes white balance and healing");
        let mut outliers = s.clone();
        outliers.detail.nr_outliers = !s.detail.nr_outliers;
        assert_ne!(key(&s), key(&outliers), "the source is developed again without its hot photosites");
    }

    /// A light source missed by the old 512-pixel fingerprint must still change the field.
    #[test]
    fn a_borrowed_source_with_an_unsampled_lamp_gets_its_own_light_field() {
        let (w, h) = (2000, 1400);
        let mut src = Rgb32f::from_fn(w, h, |_, _| [0.02; 3]);
        let sampled = crate::optics::fingerprint(&src);
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 100.0;
        s.effects.glow.spread = 100.0;
        s.effects.glow.range = 0.0;
        let mut req = RenderRequest::fit(w, h);
        let win = PixelWindow { x: 1450, y: 650, w: 100, h: 100 };
        req.window = Some(win);
        let cache = crate::GlowFields::default();
        let light = |src: &Rgb32f| {
            let p = crate::plan(src, &info, &s, &req);
            let field = crate::glow_field_in(&cache, src, &info, &p).expect("a light field");
            let mut black = Rgb32f::new(win.w, win.h);
            field.add_to(&mut black, p.origin, (w, h));
            black.get(35, 50)[0]
        };
        let dark = light(&src);
        for y in 690..710 {
            for x in 1490..1510 {
                src.set(x, y, [3.0; 3]);
            }
        }
        assert_eq!(sampled, crate::optics::fingerprint(&src), "the old fingerprint misses this lamp");
        assert!(light(&src) > dark, "the changed source must scatter light beyond the lamp");
    }

    #[test]
    fn editing_a_shared_source_creates_a_new_glow_revision() {
        let mut src = Arc::new(Rgb32f::new(4, 4));
        let weak = Arc::downgrade(&src);
        let revision = crate::GlowSource::new(&src, Some(&weak));
        Arc::make_mut(&mut src).set(1, 1, [3.0; 3]);
        let changed = crate::GlowSource::new(&src, Some(&Arc::downgrade(&src)));
        assert!(!revision.matches(&changed));
    }

    /// Different matte values can change pre-Glow Lens Blur while the RGB source is unchanged.
    #[test]
    fn a_light_field_belongs_to_the_facts_of_its_source() {
        let (w, h) = (2000, 1400);
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| if (640..680).contains(&x) && (460..500).contains(&y) { [4.0; 3] } else { [0.02; 3] }));
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 80.0;
        s.lens_blur.enabled = true;
        s.lens_blur.amount = 30.0;
        let mut req = RenderRequest::fit(w, h);
        req.window = Some(PixelWindow { x: 560, y: 380, w: 300, h: 260 });
        let with_matte = |data| {
            let mut mattes = crate::masks::Mattes::default();
            mattes.push(crate::masks::MatteKind::Person, lightcraft_raster::Image { width: 2, height: 2, data });
            SourceInfo { mattes: Some(Arc::new(mattes)), ..Default::default() }
        };
        let first = with_matte(vec![255, 0, 0, 0]);
        let second = with_matte(vec![0, 0, 0, 255]);
        let a = crate::plan_shared(&src, &first, &s, &req);
        let b = crate::plan_shared(&src, &second, &s, &req);
        assert_ne!(a.glow_key, b.glow_key);
        assert_ne!(a.lin_key, b.lin_key, "a cached window must use the new field as well");
        let cache = crate::GlowFields::default();
        let field = |info, p| crate::glow_field_in(&cache, &src, info, p).expect("a light field");
        let first_field = field(&first, &a);
        assert!(!Arc::ptr_eq(&first_field, &field(&second, &b)));
        assert!(Arc::ptr_eq(&first_field, &field(&first, &a)));
    }

    #[test]
    fn glow_splits_batches_by_the_area_of_grown_reads() {
        use crate::{GLOW_TILE, GLOW_TILE_BATCH, GLOW_WHOLE_PIXELS};
        let src = Rgb32f::new(32, 32);
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.detail.nr_luminance = 100.0;
        let edge = GLOW_TILE * GLOW_TILE_BATCH;
        let p = crate::plan(&src, &info, &s, &RenderRequest::fit(edge, edge));
        let batches = crate::glow_tile_batches(&p, 0).expect("grown tiles fit individually");
        assert!(batches.iter().flatten().any(|(tile, read)| tile != read), "NR adds a read margin");
        assert!(batches.iter().all(|batch| batch.iter().map(|(_, read)| read.w * read.h).sum::<usize>() <= GLOW_WHOLE_PIXELS));
        assert_eq!(batches.iter().map(Vec::len).sum::<usize>(), (edge / GLOW_TILE).pow(2));
        assert!(batches.len() > (edge / GLOW_TILE).pow(2) / GLOW_TILE_BATCH);
    }

    #[test]
    fn glow_falls_back_when_a_complete_spot_read_exceeds_its_budget() {
        use lightcraft_develop::{Spot, SpotMode};
        use lightcraft_geom::Point;
        let src = Rgb32f::new(80, 60);
        let info = SourceInfo::default();
        let (w, h) = (8000, 6000);
        let mut s = DevelopSettings::default();
        s.spots.push(Spot {
            points: vec![Point::new(1000.0 / w as f64, 1000.0 / h as f64), Point::new(7000.0 / w as f64, 5000.0 / h as f64)],
            size: 100.0 / w as f64,
            source_offset: Some(Point::new(100.0 / w as f64, 0.0)),
            mode: SpotMode::Clone,
            ..Default::default()
        });
        let p = crate::plan(&src, &info, &s, &RenderRequest::fit(w, h));
        let tile = PixelWindow { x: 0, y: 0, w: crate::GLOW_TILE, h: crate::GLOW_TILE };
        let read = crate::spots::window_for_spot_reads(&s, &p.full.0, w, h, p.px_per_long, tile).expect("the whole patch fits the spot span");
        assert!(read.w * read.h > crate::GLOW_WHOLE_PIXELS);
        assert!(crate::glow_tile_batches(&p, 0).is_none());
    }

    /// A window of a frame too large to render whole takes its light from a whole-frame field that
    /// every window of the view shares, and matches the same crop of the full render closely.
    #[test]
    fn windows_of_a_large_frame_share_one_field_and_match_the_full_render() {
        let (w, h) = (2000, 1400);
        assert!(w * h > EXACT_WINDOW_PIXELS);
        let lamp = |x: usize, y: usize, cx: usize, cy: usize| x.abs_diff(cx) < 14 && y.abs_diff(cy) < 14;
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| {
            if lamp(x, y, 700, 500) || lamp(x, y, 1500, 900) { [6.0, 5.0, 4.0] } else { [0.02 + 0.00002 * x as f32; 3] }
        }));
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 80.0;
        s.effects.glow.spread = 100.0;
        let req = RenderRequest::fit(w, h);
        let full = render(&src, &info, &s, &req).image;
        let mut max_diff = 0i32;
        let mut keys = Vec::new();
        let mut fields = Vec::new();
        // (its own cache: parallel tests fill the shared one)
        let cache = crate::GlowFields::default();
        for win in [PixelWindow { x: 560, y: 380, w: 300, h: 260 }, PixelWindow { x: 1300, y: 760, w: 300, h: 260 }] {
            let mut wr = req;
            wr.window = Some(win);
            let plan = crate::plan(&src, &info, &s, &wr);
            assert_eq!((plan.w, plan.h), (win.w, win.h), "a window of a large frame must not render the whole frame");
            keys.push(plan.glow_key);
            fields.push(crate::glow_field_in(&cache, &src, &info, &plan).expect("a window of a large frame has a proxy field"));
            let part = render(&src, &info, &s, &wr).image;
            let crop = full.crop(win.x, win.y, win.w, win.h);
            for (a, b) in part.data.iter().zip(&crop.data) {
                for c in 0..3 {
                    max_diff = max_diff.max((a[c] as i32 - b[c] as i32).abs());
                }
            }
        }
        eprintln!("largest 8-bit difference between a window and the full render: {max_diff}");
        assert!(max_diff <= 3, "window and full render differ by {max_diff} levels");
        assert!(keys[0].is_some() && keys[0] == keys[1], "both windows share the same key");
        assert!(Arc::ptr_eq(&fields[0], &fields[1]), "the second window must reuse the cached whole-frame field");
        // the whole frame is not a window: it scatters its own pixels, bit for bit as before
        let whole = crate::plan(&src, &info, &s, &req);
        assert!(whole.glow_key.is_none());
        s.effects.glow.amount = 40.0;
        let mut wr = req;
        wr.window = Some(PixelWindow { x: 560, y: 380, w: 300, h: 260 });
        let other = crate::plan(&src, &info, &s, &wr);
        assert_ne!(other.glow_key, keys[0], "a Glow edit must not reuse the old field");
    }

    /// With Lens Blur on, a window of a frame too large to run whole takes its light from a reduced
    /// render of the frame, and still matches the same crop of the full render closely.
    #[test]
    fn a_window_under_lens_blur_of_a_very_large_frame_matches_the_full_render() {
        let (w, h) = (2600, 1700);
        let lamp = |x: usize, y: usize, cx: usize, cy: usize| x.abs_diff(cx) < 14 && y.abs_diff(cy) < 14;
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, y| {
            if lamp(x, y, 900, 650) || lamp(x, y, 1900, 1100) { [6.0, 5.0, 4.0] } else { [0.02 + 0.00002 * x as f32; 3] }
        }));
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 80.0;
        s.effects.glow.spread = 100.0;
        s.lens_blur.enabled = true;
        s.lens_blur.amount = 10.0;
        let req = RenderRequest::fit(w, h);
        let full = render(&src, &info, &s, &req).image;
        let win = PixelWindow { x: 760, y: 520, w: 300, h: 260 };
        let mut wr = req;
        wr.window = Some(win);
        let part = render(&src, &info, &s, &wr).image;
        let crop = full.crop(win.x, win.y, win.w, win.h);
        let max_diff = part.data.iter().zip(&crop.data).flat_map(|(a, b)| (0..3).map(move |c| (a[c] as i32 - b[c] as i32).abs())).max();
        eprintln!("largest 8-bit difference between a window and the full render: {max_diff:?}");
        assert!(max_diff.is_some_and(|d| d <= 3), "window and full render differ by {max_diff:?} levels");
    }

    /// Fine highlights light a window of a very large frame as they do the full render when Lens Blur is on
    /// but too weak to blur: the reduced render would average them below the extraction knee.
    #[test]
    fn a_lens_blur_too_weak_to_blur_keeps_fine_highlights() {
        let (w, h) = (3000, 2000);
        let src = Rgb32f::from_fn(w, h, |x, _| [if x % 2 == 0 { 0.0 } else { 0.9 }; 3]);
        let info = SourceInfo::default();
        let mut s = DevelopSettings::default();
        s.effects.glow.amount = 100.0;
        s.effects.glow.range = 0.0;
        let mut req = RenderRequest::fit(w, h);
        req.window = Some(PixelWindow { x: 760, y: 520, w: 64, h: 64 });
        let light = |s: &DevelopSettings| {
            let plan = crate::plan(&src, &info, s, &req);
            let field = crate::glow_field_in(&crate::GlowFields::default(), &src, &info, &plan).expect("a window's light field");
            let mut black = Rgb32f::new(64, 64);
            field.add_to(&mut black, plan.origin, (w, h));
            black.get(32, 32)[1]
        };
        let sharp = light(&s);
        assert!(sharp > 0.1, "the stripes glow: {sharp}");
        s.lens_blur.enabled = true;
        s.lens_blur.amount = 0.01;
        let weak = light(&s);
        assert!((weak - sharp).abs() < 0.01 * sharp, "{weak} against {sharp} without Lens Blur");
    }

    /// Dehaze in a window of a large frame reads the whole frame's airlight after Glow, as a render of
    /// the whole frame does; a window of a small frame renders it whole and keeps its own airlight.
    #[test]
    fn a_window_estimates_the_airlight_after_glow() {
        let (w, h) = (2000, 1400);
        let src = Arc::new(Rgb32f::from_fn(w, h, |x, _| [0.1 + 0.00005 * x as f32; 3]));
        let info = SourceInfo::default();
        let mut s = DevelopSettings { process: lightcraft_develop::Process::V28.version(), ..Default::default() };
        s.effects.dehaze = 50.0;
        s.effects.glow.range = 100.0;
        let mut req = RenderRequest::fit(w, h);
        req.window = Some(PixelWindow { x: 560, y: 380, w: 300, h: 260 });
        let air = |s: &DevelopSettings| crate::plan(&src, &info, s, &req).fixed_air.expect("a window of a large frame has an airlight proxy");
        let unlit = air(&s);
        s.effects.glow.amount = 100.0;
        assert!(air(&s) > unlit, "Glow brightens the frame Dehaze reads");
        let small = Arc::new(Rgb32f::from_fn(384, 384, |_, _| [0.1; 3]));
        let mut req = RenderRequest::fit(384, 384);
        req.window = Some(PixelWindow { x: 100, y: 100, w: 64, h: 64 });
        let plan = crate::plan(&small, &info, &s, &req);
        assert_eq!((plan.w, plan.h), (384, 384), "Glow renders a small frame whole");
        assert!(plan.fixed_air.is_none(), "a render of the whole frame estimates its own airlight");
    }
}
