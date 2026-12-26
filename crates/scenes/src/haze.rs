//! A hazy valley for measuring Dehaze (issue #1237): ridges that fade with distance into a bright
//! bluish-grey airlight, a sky, a sharp bright/dark edge and a neutral grey patch in the foreground.
//!
//! The scene layers use `I = J·t + A·(1 − t)` with a known airlight and transmission.
//! Procedural fixture adapted from Matthew James Sivak's LightCraft PR #1286
//! (`7988b8bd04`). It uses only LightCraft's existing noise generator.

use lightcraft_color::transfer::{decode_srgb8, linear_to_srgb};
use lightcraft_color::{REC2020, SRGB};
use lightcraft_raster::{Rgb32f, Rgba8};
use rayon::prelude::*;

use crate::noise::fbm;

/// The airlight every layer blends towards, linear sRGB (a bright bluish grey).
const AIRLIGHT: [f32; 3] = [0.62, 0.68, 0.78];

/// Where the measurement features sit, in normalised image coordinates (`0..1` across and down).
#[derive(Clone, Copy, Debug, PartialEq)]
struct HazeLayout {
    bright_x0: f32,
    edge_x: f32,
    dark_x1: f32,
    block_y0: f32,
    block_y1: f32,
    // The neutral grey patch under the foreground haze: [x0, y0, x1, y1].
    grey: [f32; 4],
    foreground_t: f32,
}

/// The layout of [`hazy_valley`].
const HAZE_LAYOUT: HazeLayout =
    HazeLayout { bright_x0: 0.58, edge_x: 0.71, dark_x1: 0.86, block_y0: 0.74, block_y1: 0.93, grey: [0.12, 0.76, 0.26, 0.92], foreground_t: 0.87 };

/// Ridges from far to near: (crest base `v`, crest amplitude, frequency, transmission, albedo).
const RIDGES: [(f32, f32, f32, f32, [f32; 3]); 4] = [
    (0.34, 0.07, 3.0, 0.22, [0.10, 0.12, 0.09]),
    (0.44, 0.07, 4.0, 0.45, [0.08, 0.11, 0.05]),
    (0.55, 0.06, 5.0, 0.68, [0.12, 0.10, 0.05]),
    (0.66, 0.05, 6.0, 0.87, [0.09, 0.13, 0.04]),
];

const SEED: u32 = 1237;

/// Render the hazy valley at `w × h` (meant for 3:2; any size works), linear Rec.2020.
pub fn hazy_valley(w: usize, h: usize) -> Rgb32f {
    valley(w, h, false)
}

/// [`hazy_valley`] with the haze in front of its ridges and blocks gone: what removing all of it would show.
pub fn clear_valley(w: usize, h: usize) -> Rgb32f {
    valley(w, h, true)
}

fn valley(w: usize, h: usize, clear: bool) -> Rgb32f {
    let mut img = Rgb32f::new(w, h);
    if w == 0 || h == 0 {
        return img;
    }
    let to2020 = SRGB.to_space(&REC2020);
    img.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let u = (x as f32 + 0.5) / w as f32;
            let v = (y as f32 + 0.5) / h as f32;
            *px = to2020.apply_f32(shade(u, v, clear)).map(|c| c.max(0.0));
        }
    });
    img
}

/// `clear` behind haze with a known answer: transmission `far` at the top of the frame to `near` at the bottom, in a
/// bluish-grey light as bright as the scene's own bright parts.
pub fn lay_haze(clear: &Rgb32f, far: f32, near: f32) -> Rgb32f {
    let bright = percentile(&sorted_luminance(clear.data.iter().map(|c| (c[0] + c[1] + c[2]) / 3.0)), 98);
    let light = [0.93, 1.0, 1.1].map(|c| c * bright);
    let rows = clear.height.saturating_sub(1).max(1) as f32;
    Rgb32f::from_fn(clear.width, clear.height, |x, y| {
        let t = far + (near - far) * y as f32 / rows;
        let c = clear.get(x, y);
        std::array::from_fn(|i| c[i] * t + light[i] * (1.0 - t))
    })
}

fn hazed(j: [f32; 3], t: f32) -> [f32; 3] {
    let a = AIRLIGHT;
    [j[0] * t + a[0] * (1.0 - t), j[1] * t + a[1] * (1.0 - t), j[2] * t + a[2] * (1.0 - t)]
}

fn shade(u: f32, v: f32, clear: bool) -> [f32; 3] {
    let l = HAZE_LAYOUT;
    let hazed = |j, t| hazed(j, if clear { 1.0 } else { t });
    // The measurement features sit in the nearest layer.
    let in_blocks = (l.block_y0..l.block_y1).contains(&v);
    if in_blocks && (l.bright_x0..l.edge_x).contains(&u) {
        return hazed([0.85, 0.85, 0.82], l.foreground_t);
    }
    if in_blocks && (l.edge_x..l.dark_x1).contains(&u) {
        return hazed([0.015, 0.015, 0.02], l.foreground_t);
    }
    let [gx0, gy0, gx1, gy1] = l.grey;
    if (gx0..gx1).contains(&u) && (gy0..gy1).contains(&v) {
        return hazed([0.18, 0.18, 0.18], l.foreground_t);
    }
    // Nearest ridge whose crest is above this point.
    for (k, &(base, amp, freq, t, albedo)) in RIDGES.iter().enumerate().rev() {
        let seed = SEED.wrapping_add(k as u32 * 17);
        let crest = base + amp * (fbm(u * freq, 0.5, seed, 4) * 0.5 + 0.5);
        if v >= crest {
            // Contrasty texture: lit faces and dark gullies.
            let tex = fbm(u * 24.0, v * 24.0, seed ^ 0x7e, 4) * 0.5 + 0.5;
            let light = 0.25 + 2.2 * tex * tex;
            return hazed([albedo[0] * light, albedo[1] * light, albedo[2] * light], t);
        }
    }
    // Sky: the airlight at the horizon, bluer and a little darker towards the zenith.
    let elev = (1.0 - v / RIDGES[0].0).clamp(0.0, 1.0);
    let zenith = [0.30, 0.45, 0.80];
    let a = AIRLIGHT;
    let s = elev.powf(0.8);
    let wisp = 1.0 + 0.04 * fbm(u * 3.0, v * 9.0, SEED ^ 0x5c, 3);
    [(a[0] + (zenith[0] - a[0]) * s) * wisp, (a[1] + (zenith[1] - a[1]) * s) * wisp, (a[2] + (zenith[2] - a[2]) * s) * wisp]
}

// ---- measuring a render of the valley (shared by the Dehaze tests and `examples/dehaze_report.rs`)

/// A pixel is clipped to black when every channel is at most this (8-bit, display encoded).
pub const CLIP_BLACK: u8 = 2;
/// A halo pixel is darker than the interior of its block by more than this (8-bit luma).
const HALO_STEP: f32 = 10.0;

/// Linear sRGB of an 8-bit sRGB pixel.
fn linear8(p: [u8; 4]) -> [f32; 3] {
    [decode_srgb8(p[0]), decode_srgb8(p[1]), decode_srgb8(p[2])]
}

/// Relative luminance (Rec.709 weights) of a linear sRGB colour.
fn luminance709(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Relative luminance (linear) of an 8-bit sRGB pixel.
pub fn luminance8(p: [u8; 4]) -> f32 {
    luminance709(linear8(p))
}

/// Display-encoded luminance of an 8-bit sRGB pixel, 0..255.
fn luma8(p: [u8; 4]) -> f32 {
    linear_to_srgb(luminance8(p).clamp(0.0, 1.0)) * 255.0
}

/// The value `pct` % of the way up the sorted `v` (index `len·pct/100`, clamped; 0 when empty).
fn percentile(sorted: &[f32], pct: usize) -> f32 {
    let i = (sorted.len().saturating_mul(pct) / 100).min(sorted.len().saturating_sub(1));
    sorted.get(i).copied().unwrap_or(0.0)
}

fn sorted_luminance(pixels: impl Iterator<Item = f32>) -> Vec<f32> {
    let mut values: Vec<_> = pixels.collect();
    values.sort_unstable_by(f32::total_cmp);
    values
}

/// Linear luminance at each requested percentile.
pub fn luminance_percentiles<const N: usize>(img: &Rgba8, points: [usize; N]) -> [f32; N] {
    let sorted = sorted_luminance(img.data.iter().copied().map(luminance8));
    points.map(|p| percentile(&sorted, p))
}

/// Share (%) of the pixels of `img` clipped to black ([`CLIP_BLACK`]).
pub fn black_pct(img: &Rgba8) -> f32 {
    let n = img.data.iter().filter(|p| p[0] <= CLIP_BLACK && p[1] <= CLIP_BLACK && p[2] <= CLIP_BLACK).count();
    100.0 * n as f32 / img.data.len().max(1) as f32
}

/// Width in pixels (mean over the middle rows of the blocks) of the band next to the valley's
/// bright/dark edge that is more than 10 display levels darker than the interior of its block.
/// Returns widths on the dark side and the bright side, in that order.
pub fn halo_widths(img: &Rgba8) -> (f32, f32) {
    let l = HAZE_LAYOUT;
    let (w, h) = (img.width as f32, img.height as f32);
    let px = |u: f32| (u * w - 0.5).ceil() as usize;
    let (edge, bright0, dark1) = (px(l.edge_x), px(l.bright_x0), px(l.dark_x1));
    let span = l.block_y1 - l.block_y0;
    let (y0, y1) = (((l.block_y0 + span * 0.25) * h) as usize, ((l.block_y1 - span * 0.25) * h) as usize);
    let (mut dark_sum, mut bright_sum, mut rows) = (0.0f32, 0.0f32, 0.0f32);
    for y in y0..y1.min(img.height) {
        let luma = |x: usize| luma8(img.get(x, y));
        // Interiors: the outer half of each block, away from the edge.
        let dark_ref = percentile(&sorted_luminance((dark1 - (dark1 - edge) / 2..dark1.saturating_sub(2)).map(luma)), 50);
        let bright_ref = percentile(&sorted_luminance((bright0 + 2..bright0 + (edge - bright0) / 2).map(luma)), 50);
        dark_sum += (edge..dark1).take_while(|&x| luma(x) < dark_ref - HALO_STEP).count() as f32;
        bright_sum += (bright0..edge).rev().take_while(|&x| luma(x) < bright_ref - HALO_STEP).count() as f32;
        rows += 1.0;
    }
    (dark_sum / rows.max(1.0), bright_sum / rows.max(1.0))
}

/// Mean CIELAB distance (ΔE*ab) between two renders of the same size.
pub fn mean_distance(a: &Rgba8, b: &Rgba8) -> f32 {
    let distance = |(p, q): (&[u8; 4], &[u8; 4])| {
        let (p, q) = (lab(linear8(*p)), lab(linear8(*q)));
        (0..3).map(|i| (p[i] - q[i]).powi(2)).sum::<f32>().sqrt()
    };
    a.data.iter().zip(&b.data).map(distance).sum::<f32>() / a.data.len().max(1) as f32
}

/// CIE L*C*h° (D65) of the mean colour of the inner part of the valley's grey patch.
pub fn grey_lch(img: &Rgba8) -> [f32; 3] {
    let [x0, y0, x1, y1] = HAZE_LAYOUT.grey;
    let (w, h) = (img.width as f32, img.height as f32);
    let (mx, my) = ((x1 - x0) * 0.2, (y1 - y0) * 0.2);
    let (xa, xb) = (((x0 + mx) * w) as usize, ((x1 - mx) * w) as usize);
    let (ya, yb) = (((y0 + my) * h) as usize, ((y1 - my) * h) as usize);
    let (mut sum, mut n) = ([0.0f32; 3], 0.0f32);
    for y in ya..yb.min(img.height) {
        for x in xa..xb.min(img.width) {
            let c = linear8(img.get(x, y));
            sum = [sum[0] + c[0], sum[1] + c[1], sum[2] + c[2]];
            n += 1.0;
        }
    }
    let c = sum.map(|v| v / n.max(1.0));
    let [l, a, b] = lab(c);
    [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

/// CIE L*a*b* (D65) of a linear sRGB colour.
fn lab(c: [f32; 3]) -> [f32; 3] {
    let x = 0.4124 * c[0] + 0.3576 * c[1] + 0.1805 * c[2];
    let y = luminance709(c);
    let z = 0.0193 * c[0] + 0.1192 * c[1] + 0.9505 * c[2];
    let f = |t: f32| if t > 0.008_856 { t.cbrt() } else { 7.787 * t + 16.0 / 116.0 };
    let (fx, fy, fz) = (f(x / 0.950_47), f(y), f(z / 1.088_83));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// Signed difference `a − b` of two hues (degrees), in −180..180.
pub fn hue_diff(a: f32, b: f32) -> f32 {
    (a - b + 180.0).rem_euclid(360.0) - 180.0
}
