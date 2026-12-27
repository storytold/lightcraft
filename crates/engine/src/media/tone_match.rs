//! Matching a camera JPEG's tone and colour to LightCraft's own render of the same photo.

use lightcraft_color::transfer::{decode_srgb8, encode_srgb8};
use lightcraft_raster::Rgba8;
use rayon::prelude::*;

/// Cells along the long edge of the gain map.
const GRID: usize = 48;
/// Added to both sides of a gain so near-black cells do not give wild ratios (linear light).
const EPS: f32 = 1e-3;
/// What one cell's gain may be (0.25x to 4x).
const GAIN: (f32, f32) = (0.25, 4.0);
/// The aspect ratios of the two pictures may differ by this much (relative) and still be matched.
const ASPECT_TOLERANCE: f32 = 0.02;

/// Gives the camera's full-size JPEG `image` LightCraft's tone and colour at low frequency, taken
/// from `reference` (LightCraft's own whole-frame render of the same photo, usually much smaller).
///
/// Zoomed in on an unedited raw, the loupe shows the camera JPEG until the window render arrives;
/// cameras with a dynamic-range optimiser (Sony DRO) lift shadows in it, which LightCraft's
/// camera-look fit deliberately leaves out, so the picture flickered between two exposures
/// (issue #5629). This keeps the JPEG's fine detail (grain, sharpness) and takes the brightness and
/// colour of each region from the reference: a low-resolution map of per-channel gains, each the
/// ratio of the reference's local mean to the JPEG's in linear light, smoothed so a small
/// misalignment between the two does not show, and applied with bilinear interpolation.
///
/// Returns whether it was applied. Pictures that are empty or of different shapes (the aspect
/// ratios differ by more than 2 %) are left untouched.
pub(super) fn match_tone(image: &mut Rgba8, reference: &Rgba8) -> bool {
    let (w, h) = (image.width, image.height);
    let (rw, rh) = (reference.width, reference.height);
    if w == 0 || h == 0 || rw == 0 || rh == 0 || image.data.len() < w.saturating_mul(h) || reference.data.len() < rw.saturating_mul(rh) {
        return false;
    }
    let (a, b) = (w as f32 / h as f32, rw as f32 / rh as f32);
    if (a - b).abs() > ASPECT_TOLERANCE * a.max(b) {
        return false;
    }
    // the grid follows the reference's shape and is no finer than either picture's pixels
    let (long, short) = (GRID, ((GRID as f32 * rw.min(rh) as f32 / rw.max(rh) as f32).round() as usize).max(1));
    let (mut gx, mut gy) = if rw >= rh { (long, short) } else { (short, long) };
    gx = gx.min(w).min(rw).max(1);
    gy = gy.min(h).min(rh).max(1);

    let mut want = cell_means(reference, gx, gy);
    let mut have = cell_means(image, gx, gy);
    smooth(&mut want, gx, gy);
    smooth(&mut have, gx, gy);
    let gains: Vec<[f32; 3]> =
        want.iter().zip(&have).map(|(r, i)| std::array::from_fn(|c| ((r[c] + EPS) / (i[c] + EPS)).clamp(GAIN.0, GAIN.1))).collect();

    // per column: the two cells it lies between and the weight of the second
    let axis = |n: usize, g: usize| -> Vec<(usize, usize, f32)> {
        (0..n)
            .map(|i| {
                let p = ((i as f32 + 0.5) / n as f32 * g as f32 - 0.5).clamp(0.0, (g - 1) as f32);
                let lo = (p.floor() as usize).min(g - 1);
                (lo, (lo + 1).min(g - 1), p - lo as f32)
            })
            .collect()
    };
    let (cols, rows) = (axis(w, gx), axis(h, gy));
    image.data.par_chunks_mut(w).zip(rows.par_iter()).for_each(|(row, &(y0, y1, fy))| {
        for (px, &(x0, x1, fx)) in row.iter_mut().zip(&cols) {
            let g = |x: usize, y: usize, c: usize| gains.get(y * gx + x).map_or(1.0, |v| v[c]);
            for (c, v) in px.iter_mut().take(3).enumerate() {
                let top = g(x0, y0, c) + (g(x1, y0, c) - g(x0, y0, c)) * fx;
                let bottom = g(x0, y1, c) + (g(x1, y1, c) - g(x0, y1, c)) * fx;
                let gain = top + (bottom - top) * fy;
                *v = encode_srgb8(decode_srgb8(*v) * gain);
            }
        }
    });
    true
}

/// The mean linear RGB of each of the `gx` x `gy` cells the picture is divided into (every cell
/// holds at least one pixel: the grid is no finer than the picture).
fn cell_means(img: &Rgba8, gx: usize, gy: usize) -> Vec<[f32; 3]> {
    let (w, h) = (img.width, img.height);
    let cells = gx * gy;
    let sums = img
        .data
        .par_chunks(w)
        .take(h)
        .enumerate()
        .fold(
            || vec![[0f64; 4]; cells],
            |mut acc, (y, row)| {
                let cy = (y * gy / h).min(gy - 1);
                for (x, px) in row.iter().enumerate() {
                    let cx = (x * gx / w).min(gx - 1);
                    if let Some(cell) = acc.get_mut(cy * gx + cx) {
                        for (sum, &v) in cell.iter_mut().zip(px.iter()).take(3) {
                            *sum += f64::from(decode_srgb8(v));
                        }
                        cell[3] += 1.0;
                    }
                }
                acc
            },
        )
        .reduce(
            || vec![[0f64; 4]; cells],
            |mut a, b| {
                for (x, y) in a.iter_mut().zip(&b) {
                    for (s, t) in x.iter_mut().zip(y) {
                        *s += t;
                    }
                }
                a
            },
        );
    sums.iter().map(|s| std::array::from_fn(|c| (s[c] / s[3].max(1.0)) as f32)).collect()
}

/// A [1 2 1] blur along both axes, twice, the edges clamped.
fn smooth(grid: &mut [[f32; 3]], gx: usize, gy: usize) {
    for _ in 0..2 {
        for horizontal in [true, false] {
            let src = grid.to_vec();
            let (n, stride) = if horizontal { (gx, 1) } else { (gy, gx) };
            for y in 0..gy {
                for x in 0..gx {
                    let i = y * gx + x;
                    let at = if horizontal { x } else { y };
                    let prev = if at == 0 { i } else { i - stride };
                    let next = if at + 1 >= n { i } else { i + stride };
                    grid[i] = std::array::from_fn(|c| (src[prev][c] + 2.0 * src[i][c] + src[next][c]) / 4.0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_color::transfer::encode_srgb8;

    fn image(w: usize, h: usize, f: impl Fn(usize, usize) -> [f32; 3]) -> Rgba8 {
        let mut data = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = f(x, y);
                data.push([encode_srgb8(r), encode_srgb8(g), encode_srgb8(b), 255]);
            }
        }
        Rgba8 { width: w, height: h, data }
    }

    /// The scene: a smooth dark-to-bright ramp across the frame (linear light).
    fn ramp(t: f32) -> [f32; 3] {
        let v = 0.05 + 0.6 * t;
        [v, v * 0.9, v * 0.8]
    }

    /// The camera's lift in the dark half, plus a fine checker.
    fn camera(w: usize, h: usize) -> Rgba8 {
        image(w, h, |x, y| {
            let t = x as f32 / w as f32;
            let lift = if t < 0.5 { 1.8 } else { 1.0 };
            let checker = if (x + y) % 2 == 0 { 0.004 } else { -0.004 };
            ramp(t).map(|v| v * lift + checker)
        })
    }

    #[test]
    fn a_lifted_camera_jpeg_takes_the_tone_of_the_render_and_keeps_its_detail() {
        let reference = image(300, 200, |x, _| ramp(x as f32 / 300.0));
        let mut jpeg = camera(600, 400);
        let original = jpeg.clone();
        // the mean difference to the reference at the same places in the frame
        let error = |img: &Rgba8| {
            let mut sum = 0.0;
            let mut n = 0.0;
            for y in (0..200).step_by(5) {
                for x in (0..300).step_by(5) {
                    let a = img.data[(y * 2) * 600 + x * 2];
                    let b = reference.data[y * 300 + x];
                    sum += (0..3).map(|c| (f32::from(a[c]) - f32::from(b[c])).abs()).sum::<f32>();
                    n += 3.0;
                }
            }
            sum / n
        };
        // the contrast between neighbouring pixels in a flat area on the bright side
        let detail = |img: &Rgba8| {
            let mut sum = 0.0;
            for y in 100..300 {
                for x in 450..550 {
                    sum += (f32::from(img.data[y * 600 + x][1]) - f32::from(img.data[y * 600 + x + 1][1])).abs();
                }
            }
            sum / 20_000.0
        };
        assert!(match_tone(&mut jpeg, &reference));
        assert!(error(&jpeg) < error(&original) / 2.0, "{} vs {}", error(&jpeg), error(&original));
        assert!(detail(&jpeg) > detail(&original) / 2.0, "{} vs {}", detail(&jpeg), detail(&original));
    }

    #[test]
    fn pictures_of_different_shapes_are_left_alone() {
        let reference = image(300, 200, |x, _| ramp(x as f32 / 300.0));
        let mut jpeg = camera(600, 600);
        let original = jpeg.clone();
        assert!(!match_tone(&mut jpeg, &reference));
        assert_eq!(jpeg.data, original.data);
    }

    #[test]
    fn degenerate_sizes_do_not_panic() {
        let sizes = [(0, 0), (1, 1), (1, 40), (40, 1), (3, 200)];
        for &(w, h) in &sizes {
            for &(rw, rh) in &sizes {
                let mut a = image(w, h, |x, y| ramp((x + y) as f32 / 50.0));
                let b = image(rw, rh, |x, y| ramp((x + y) as f32 / 50.0));
                let _ = match_tone(&mut a, &b);
            }
        }
    }
}
