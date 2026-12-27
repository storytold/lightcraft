//! As-shot white balance for raws that record none we can read: measured from the file's own embedded preview.
//!
//! The camera rendered its preview with its own white balance. Measure the median
//! green/red and green/blue ratios in corresponding neutral, unclipped mosaic cells.
//! Grey world is the fallback when the preview gives too few neutral references, also for a
//! strongly coloured scene: no gains at all would develop raw camera RGB as balanced (a strong green
//! cast), and a look fitted to the preview does not take that cast out (see [`as_shot_rgb`]).
use crate::{BlackLevel, Cfa, Rect};

/// Version of the estimate. Colour fitted on samples balanced at an estimate (a pooled camera profile) holds only for
/// the estimate it was fitted at: raise this whenever a change gives a file other gains, so such colour is fitted
/// again rather than applied at the new gains. Neither the render cache nor smart previews are keyed on it: raising it
/// also needs `RENDER_CACHE_VERSION` (engine `media/source.rs`) and the smart previews' `SOURCE_VERSION` (engine `smart.rs`) raised.
pub const VERSION: u32 = 1;
/// Preview pixels whose largest and smallest channel differ by less than this (8-bit codes) count as neutral.
const NEUTRAL_SPREAD: u8 = 12;
/// A preview is monochrome when nearly all its pixels ([`MONO_SHARE`]) carry the same chroma, (R-G, B-G) within this
/// many 8-bit codes of the preview's median: a grey image stored as RGB, also when it is toned or has a small accent
/// in colour. Its grey says nothing of which parts of the scene were neutral.
const MONO_SPREAD: i16 = 3;
/// Share of the pixels, in thousandths, that must carry the shared chroma for a monochrome preview. A colour preview
/// of a grey scene that falls under it is nearly all one chroma, so grey world then measures what its neutral cells
/// would.
const MONO_SHARE: usize = 990;
/// Minimum number of independent neutral cells.
const MIN_NEUTRAL: usize = 64;
/// Previews larger than this (pixels) are not decoded for the estimate.
const MAX_PREVIEW_PIXELS: usize = 1 << 24;

/// The raw frame the estimate looks at.
pub(crate) struct Frame<'a> {
    pub data: &'a [u16],
    pub width: usize,
    /// Black repeats and deltas start here. Crop, data and CFA use sensor coordinates.
    pub active_origin: (usize, usize),
    pub crop: Rect,
    pub cfa: &'a Cfa,
    pub black: &'a BlackLevel,
    pub white: f32,
}

impl Frame<'_> {
    fn black_at(&self, x: usize, y: usize) -> Option<f32> {
        Some(self.black.at(x.checked_sub(self.active_origin.0)?, y.checked_sub(self.active_origin.1)?, 0, 1))
    }
}

/// Gains [G/R, 1, G/B] in sensor space. A monochrome preview cannot
/// identify which parts of the original scene were actually neutral.
pub(crate) fn as_shot(bytes: &[u8], f: &Frame) -> Option<[f32; 3]> {
    if let Some(img) = preview(bytes)
        && img.layout() == craft_image_codecs::ChannelLayout::Rgb
        && let Some(rgb) = img.as_u8()
    {
        return as_shot_rgb(rgb, img.width() as usize, img.height() as usize, f);
    }
    grey_world(f)
}

fn median(v: &mut [f64]) -> f64 {
    *v.select_nth_unstable_by(v.len() / 2, f64::total_cmp).1
}

fn preview(bytes: &[u8]) -> Option<craft_image_codecs::Image> {
    let jpeg = crate::embedded_preview(bytes)?;
    let ic_opts = craft_image_codecs::DecodeOptions {
        limits: craft_image_codecs::Limits {
            max_width: 1 << 16,
            max_height: 1 << 16,
            max_pixels: MAX_PREVIEW_PIXELS as u64,
            max_alloc: (MAX_PREVIEW_PIXELS * 3) as u64,
        },
        keep_orientation: true,
    };
    craft_image_codecs::decode_as_with(craft_image_codecs::Format::Jpeg, &jpeg, &ic_opts).ok()
}

/// RGB preview of the default crop, also used for uncompressed MEF previews.
///
/// Grey world stands in when too few cells are neutral, however coloured the preview is. Withholding
/// it (no gains) was tried for strongly coloured previews of CRW and ERF, whose look is fitted to the
/// preview, but the fit keeps sensor grey neutral at the gains it trains on (the grey anchor of
/// `camera_preview::pairs::fit_matrix` in the engine), so without gains every such scene rendered green.
/// Grey world is exact when the scene's colours balance out and off when one hue dominates; no gains
/// are off by the sensor's green sensitivity on every scene (review of #5558).
pub(crate) fn as_shot_rgb(px: &[u8], pw: usize, ph: usize, f: &Frame) -> Option<[f32; 3]> {
    // a preview of no usable size shows nothing, as none does
    let usable = pw.checked_mul(ph).filter(|&n| n > 0 && n <= MAX_PREVIEW_PIXELS).and_then(|n| px.get(..n.checked_mul(3)?));
    let Some(px) = usable else { return grey_world(f) };
    // (as a preview stored as grey: [`as_shot`])
    if monochrome(px) {
        return grey_world(f);
    }
    from_rgb(px, pw, ph, f).or_else(|| grey_world(f))
}

/// Whether the RGB pixels `px` show one chroma, whatever its brightness ([`MONO_SPREAD`], [`MONO_SHARE`]): a grey,
/// toned grey or grey-with-an-accent preview, whose neutral-looking cells are no references.
fn monochrome(px: &[u8]) -> bool {
    let px = px.as_chunks::<3>().0;
    let chroma = |&[r, g, b]: &[u8; 3]| (i16::from(r) - i16::from(g), i16::from(b) - i16::from(g));
    // medians of R-G and B-G, from histograms (offset by 255)
    let mut hist = [[0usize; 511]; 2];
    for p in px {
        let (dr, db) = chroma(p);
        for (h, d) in hist.iter_mut().zip([dr, db]) {
            if let Some(n) = h.get_mut((d + 255) as usize) {
                *n += 1;
            }
        }
    }
    let half = px.len() / 2;
    let median = |h: &[usize; 511]| {
        let mut seen = 0;
        h.iter().position(|&n| {
            seen += n;
            seen > half
        })
    };
    let (Some(mr), Some(mb)) = (median(&hist[0]), median(&hist[1])) else {
        return false;
    };
    let (mr, mb) = (mr as i16 - 255, mb as i16 - 255);
    let shared = px.iter().map(chroma).filter(|&(dr, db)| (dr - mr).abs() <= MONO_SPREAD && (db - mb).abs() <= MONO_SPREAD).count();
    mostly(shared, px.len())
}

/// Whether `shared` of `all` pixels is at least [`MONO_SHARE`] per thousand, compared exactly: in `u128`, which holds
/// either count times a thousand whatever the width of `usize` (on a 32-bit target a 12 MP preview's do not fit, and a
/// saturated product would call a share of 58 % enough).
fn mostly(shared: usize, all: usize) -> bool {
    (shared as u128) * 1000 >= (all as u128) * (MONO_SHARE as u128)
}

/// A cell covers the same fractional rectangle in both images. Test the
/// individual preview pixels first. Averaging complementary colours could
/// turn a pattern aligned with the CFA into a false grey reference.
fn neutral(px: &[u8], stride: usize, cell: Rect) -> bool {
    for y in cell.y..cell.y + cell.height {
        let start = y.checked_mul(stride).and_then(|o| o.checked_add(cell.x)).and_then(|o| o.checked_mul(3));
        let end = start.zip(cell.width.checked_mul(3)).and_then(|(s, w)| s.checked_add(w));
        let Some(row) = start.zip(end).and_then(|(s, e)| px.get(s..e)) else {
            return false;
        };
        for p in row.as_chunks::<3>().0 {
            let lo = p[0].min(p[1]).min(p[2]);
            let hi = p[0].max(p[1]).max(p[2]);
            if lo < 30 || hi > 240 || hi - lo >= NEUTRAL_SPREAD {
                return false;
            }
        }
    }
    true
}

fn cell_means(f: &Frame, cell: Rect) -> Option<[f64; 3]> {
    let (mut sum, mut count) = ([0.0; 3], [0usize; 3]);
    let left = f.crop.x.checked_add(cell.x)?;
    let top = f.crop.y.checked_add(cell.y)?;
    if left.checked_add(cell.width)? > f.width {
        return None;
    }
    for y in top..top.checked_add(cell.height)? {
        let start = y.checked_mul(f.width)?.checked_add(left)?;
        for (i, &v) in f.data.get(start..start.checked_add(cell.width)?)?.iter().enumerate() {
            let v = f32::from(v);
            if v >= f.white * 0.98 {
                return None;
            }
            let x = left + i;
            let k = usize::from(f.cfa.color_at(x, y));
            *sum.get_mut(k)? += f64::from(v - f.black_at(x, y)?);
            count[k] += 1;
        }
    }
    if count.contains(&0) {
        return None;
    }
    let means = [0, 1, 2].map(|k| sum[k] / count[k] as f64);
    means.iter().all(|&m| m > 1.0).then_some(means)
}

fn from_rgb(px: &[u8], pw: usize, ph: usize, f: &Frame) -> Option<[f32; 3]> {
    // the preview must show the crop: aspect ratios within 3%
    let (ra, pa) = (f.crop.width as f64 / f.crop.height.max(1) as f64, pw as f64 / ph as f64);
    if (ra / pa - 1.0).abs() > 0.03 {
        return None;
    }
    // A full-size JPEG pixel covers only one CFA site. Use a shared
    // grid with at least a 2x2 Bayer cell per bin. Bound scratch storage
    // independently of the JPEG dimensions.
    let (gw, gh) = if pw <= f.crop.width / 2 && ph <= f.crop.height / 2 && pw * ph <= 1 << 21 {
        (pw, ph)
    } else {
        (pw.min(f.crop.width / 2).min(768), ph.min(f.crop.height / 2).min(768))
    };
    // Bound coordinate products even on 32-bit targets.
    gw.checked_mul(pw.max(f.crop.width))?;
    gh.checked_mul(ph.max(f.crop.height))?;
    let (mut gr, mut gb) = (Vec::new(), Vec::new());
    for y in 0..gh {
        for x in 0..gw {
            let cell = |w: usize, h: usize| {
                let left = (x * w).div_ceil(gw);
                let top = (y * h).div_ceil(gh);
                Rect::new(left, top, ((x + 1) * w).div_ceil(gw) - left, ((y + 1) * h).div_ceil(gh) - top)
            };
            if neutral(px, pw, cell(pw, ph))
                && let Some([r, g, b]) = cell_means(f, cell(f.crop.width, f.crop.height))
            {
                gr.push(g / r);
                gb.push(g / b);
            }
        }
    }
    if gr.len() < MIN_NEUTRAL {
        return None;
    }
    gains(median(&mut gr), median(&mut gb))
}

fn gains(gr: f64, gb: f64) -> Option<[f32; 3]> {
    let ok = |g: f64| g.is_finite() && (0.1..=10.0).contains(&g);
    (ok(gr) && ok(gb)).then_some([gr as f32, 1.0, gb as f32])
}

fn grey_world(f: &Frame) -> Option<[f32; 3]> {
    let c = f.crop;
    let (mut s, mut n) = ([0f64; 3], [0u64; 3]);
    for y in c.y..c.y.saturating_add(c.height) {
        for x in c.x..c.x.saturating_add(c.width).min(f.width) {
            let Some(&v) = f.data.get(y.checked_mul(f.width)?.checked_add(x)?) else { continue };
            let v = f32::from(v);
            if v >= f.white * 0.98 {
                continue;
            }
            let k = usize::from(f.cfa.color_at(x, y)).min(2);
            s[k] += f64::from((v - f.black_at(x, y)?).max(0.0));
            n[k] += 1;
        }
    }
    if n.contains(&0) {
        return None;
    }
    let m = [0, 1, 2].map(|k| s[k] / n[k] as f64);
    if m.iter().any(|v| *v <= 0.0) {
        return None;
    }
    gains(m[1] / m[0], m[1] / m[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review of #5558: the monochrome share holds for counts whose products overflow `usize` (a 12 MP preview's on
    /// a 32-bit target; here, counts near the top of this target's `usize`).
    #[test]
    fn the_monochrome_share_is_exact_for_large_counts() {
        for all in [12_000_000usize, usize::MAX / 1000 + 1, usize::MAX / 2, usize::MAX] {
            let at = |per_mille: usize| (all / 1000).saturating_mul(per_mille) + (all % 1000) * per_mille / 1000;
            assert!(!mostly(at(580), all), "{all}: 58 % is no monochrome preview");
            assert!(!mostly(at(MONO_SHARE - 1), all), "{all}: just under the share");
            assert!(mostly(at(MONO_SHARE) + 1, all), "{all}: at the share");
            assert!(mostly(all, all), "{all}: all of them");
        }
        assert!(!mostly(7_000_000, 12_000_000));
    }

    #[test]
    fn grey_world_balances_a_tinted_flat_frame() {
        // RGGB, R at 400, G at 800, B at 200 above a black of 100
        let (w, h) = (8, 8);
        let d: Vec<u16> = (0..w * h).map(|i| [500, 900, 900, 300][(i / w % 2) * 2 + i % 2]).collect();
        let cfa = crate::bayer("RGGB");
        let black = BlackLevel::uniform(100.0);
        let f = Frame { active_origin: (0, 0), data: &d, width: w, crop: Rect::new(0, 0, w, h), cfa: &cfa, black: &black, white: 4095.0 };
        assert_eq!(as_shot(b"not a raw", &f), Some([2.0, 1.0, 4.0]));
        // degenerate: everything clipped
        let d = vec![4095u16; w * h];
        let f = Frame { active_origin: (0, 0), data: &d, ..f };
        assert_eq!(as_shot(b"", &f), None);
        // a crop outside the data never panics
        let f = Frame { crop: Rect::new(4, 4, 100, 100), ..f };
        let _ = as_shot(b"", &f);
    }

    #[test]
    fn full_size_preview_must_share_cells_with_the_mosaic() {
        // The left half is neutral after applying the WB. The red wall
        // on the right would bias a grey-world estimate.
        let (w, h) = (48, 32);
        let mut d = vec![];
        let mut rgb = vec![];
        for y in 0..h {
            for x in 0..w {
                let neutral = x < w / 2;
                rgb.extend(if neutral { [105, 105, 105] } else { [190, 65, 60] });
                d.push([if neutral { 400 } else { 1600 }, 800, 800, 200][(y % 2) * 2 + x % 2]);
            }
        }
        let cfa = crate::bayer("RGGB");
        let black = BlackLevel::uniform(0.);
        let f = Frame { active_origin: (0, 0), data: &d, width: w, crop: Rect::new(0, 0, w, h), cfa: &cfa, black: &black, white: 4095. };
        assert_eq!(as_shot_rgb(&rgb, w, h, &f), Some([2., 1., 4.]));
    }

    #[test]
    fn complementary_colours_in_a_cell_are_not_a_neutral_reference() {
        // A striped pattern averages to grey in each 2x2 bin, but its two
        // colours land on different CFA sites. Only the grey strip is usable.
        let (w, h) = (64, 32);
        let mut data = Vec::new();
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let striped = x >= 16;
                rgb.extend(if !striped {
                    [110; 3]
                } else if x % 2 == 0 {
                    [180, 40, 40]
                } else {
                    [40, 180, 180]
                });
                data.push(if striped { [1600, 1600, 400, 400] } else { [400, 800, 800, 200] }[2 * (y % 2) + x % 2]);
            }
        }
        let cfa = crate::bayer("RGGB");
        let black = BlackLevel::uniform(0.);
        let f = Frame { active_origin: (0, 0), data: &data, width: w, crop: Rect::new(0, 0, w, h), cfa: &cfa, black: &black, white: 4095. };
        assert_eq!(as_shot_rgb(&rgb, w, h, &f), Some([2., 1., 4.]));
    }

    /// Review of #5558: a strongly coloured preview without neutral references still gives grey world. No gains
    /// would develop the camera RGB as balanced, a green cast here (green twice red and four times blue).
    #[test]
    fn saturated_subject_without_neutrals_falls_back_to_grey_world() {
        let (w, h) = (48, 32);
        let data: Vec<_> = (0..w * h).map(|i| [1600, 800, 800, 200][2 * (i / w % 2) + i % 2]).collect();
        let cfa = crate::bayer("RGGB");
        let black = BlackLevel::uniform(0.);
        let f = Frame { active_origin: (0, 0), data: &data, width: w, crop: Rect::new(0, 0, w, h), cfa: &cfa, black: &black, white: 4095. };
        let rgb = [190, 65, 60].repeat(w * h);
        assert!(grey_world(&f).is_some());
        assert_eq!(as_shot_rgb(&rgb, w, h, &f), grey_world(&f));
    }

    /// Review of #5558: a preview of no usable size (empty, larger than the limit, or shorter than its size says) gives
    /// grey world, as no preview does, never no gains.
    #[test]
    fn a_preview_of_no_usable_size_falls_back_to_grey_world() {
        let (w, h) = (48, 32);
        let data: Vec<_> = (0..w * h).map(|i| [1600, 800, 800, 200][2 * (i / w % 2) + i % 2]).collect();
        let cfa = crate::bayer("RGGB");
        let black = BlackLevel::uniform(0.);
        let f = Frame { active_origin: (0, 0), data: &data, width: w, crop: Rect::new(0, 0, w, h), cfa: &cfa, black: &black, white: 4095. };
        let grey = grey_world(&f);
        assert!(grey.is_some());
        let rgb = [110u8; 3].repeat(w * h);
        assert_eq!(as_shot_rgb(&rgb, 0, h, &f), grey, "empty");
        assert_eq!(as_shot_rgb(&rgb, MAX_PREVIEW_PIXELS + 1, 1, &f), grey, "over the limit");
        assert_eq!(as_shot_rgb(&rgb, usize::MAX, 2, &f), grey, "a size that overflows");
        assert_eq!(as_shot_rgb(&rgb, w, h + 1, &f), grey, "shorter than its size");
    }

    /// Review of #5558: a grey preview stored as RGB gives what one stored as grey does ([`as_shot`]: grey world).
    /// Every cell of it looks neutral, so the sensor regions of a coloured scene would be taken as grey references.
    #[test]
    fn a_grey_preview_stored_as_rgb_is_not_a_neutral_reference() {
        // three quarters of a blue-green wall, a quarter of grey (gains [2, 1, 4]); grey world sees them mixed
        let (w, h) = (64, 32);
        let mut data = Vec::new();
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let wall = x >= w / 4;
                data.push(if wall { [800, 800, 800, 800] } else { [400, 800, 800, 200] }[2 * (y % 2) + x % 2]);
                // (with the one-code noise a JPEG's chroma leaves)
                let v = 100 + (x % 64) as u8;
                rgb.extend([v, v + (x % 2) as u8, v]);
            }
        }
        let cfa = crate::bayer("RGGB");
        let black = BlackLevel::uniform(0.);
        let f = Frame { active_origin: (0, 0), data: &data, width: w, crop: Rect::new(0, 0, w, h), cfa: &cfa, black: &black, white: 4095. };
        let grey = grey_world(&f);
        assert!(grey.is_some() && from_rgb(&rgb, w, h, &f).is_some_and(|cells| Some(cells) != grey), "the cells would bias it");
        assert_eq!(as_shot_rgb(&rgb, w, h, &f), grey);
        // a toned grey preview (warm: R +4, G +2) is no more a reference
        let toned: Vec<u8> = rgb.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r + 4, g + 2, b]).collect();
        assert_eq!(as_shot_rgb(&toned, w, h, &f), grey, "toned");
        // nor is one with a small accent in colour (a 2x2 red patch)
        let mut accent = rgb.clone();
        for (x, y) in [(40, 10), (41, 10), (40, 11), (41, 11)] {
            accent[3 * (y * w + x)..3 * (y * w + x) + 3].copy_from_slice(&[190, 65, 60]);
        }
        assert_eq!(as_shot_rgb(&accent, w, h, &f), grey, "accent");
        // one coloured region is enough for the preview to count
        let mut coloured = rgb.clone();
        for p in coloured.as_chunks_mut::<3>().0.iter_mut().step_by(7) {
            *p = [190, 65, 60];
        }
        assert_ne!(as_shot_rgb(&coloured, w, h, &f), grey);
    }

    /// A colour preview of a mostly grey scene keeps its neutral references: a few per cent of colour is enough.
    #[test]
    fn a_colour_preview_of_a_mostly_grey_scene_keeps_its_neutral_references() {
        // grey (gains [2, 1, 4]) except a red wall in 3 of 64 columns, which pulls grey world off
        let (w, h) = (64, 32);
        let mut data = Vec::new();
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let red = x >= w - 3;
                data.push(if red { [3000, 800, 800, 200] } else { [400, 800, 800, 200] }[2 * (y % 2) + x % 2]);
                rgb.extend(if red { [190, 65, 60] } else { [110, 110, 110] });
            }
        }
        let cfa = crate::bayer("RGGB");
        let black = BlackLevel::uniform(0.);
        let f = Frame { active_origin: (0, 0), data: &data, width: w, crop: Rect::new(0, 0, w, h), cfa: &cfa, black: &black, white: 4095. };
        assert_ne!(grey_world(&f), Some([2., 1., 4.]), "the wall must bias grey world");
        assert_eq!(as_shot_rgb(&rgb, w, h, &f), Some([2., 1., 4.]));
    }

    #[test]
    fn odd_active_origin_uses_sensor_cfa_and_active_black() {
        let black = BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![50., 100., 200., 400.], ..Default::default() };
        let cfa = crate::bayer("RGGB");
        let mut data = vec![0; 20 * 20];
        for y in 1..19 {
            for x in 1..19 {
                let signal = [400, 800, 800, 200][2 * (y % 2) + x % 2];
                data[20 * y + x] = signal + black.at(x - 1, y - 1, 0, 1) as u16;
            }
        }
        let f = Frame { data: &data, width: 20, crop: Rect::new(2, 2, 16, 16), active_origin: (1, 1), cfa: &cfa, black: &black, white: 4095. };
        let expected = Some([2., 1., 4.]);
        assert_eq!(from_rgb(&[120; 8 * 8 * 3], 8, 8, &f), expected);
        assert_eq!(grey_world(&f), expected);
    }
}
