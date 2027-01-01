//! What the White Balance Selector samples (`develop.wbPick`), what it reads there (`develop.wbSample`) and the
//! loupe the app draws from it: one sampler, so the numbers shown come from the pixels a pick uses. The Channel
//! Mixer's Neutral pick samples with it too.
//!
//! The samples are read from the preview-level source (2560 px long edge). The loupe never decodes: it reads that
//! source when it is in memory ([`Session::wb_loupe_sample`]), and loads it on a thread of its own otherwise
//! ([`Session::wb_load_job`]).

use std::ops::Range;

use lightcraft_catalog::PhotoId;
use lightcraft_develop::DevelopSettings;
use lightcraft_geom::Orientation;
use lightcraft_pipeline::SourceInfo;
use lightcraft_preview::Hash128;
use lightcraft_raster::Rgb32f;

use crate::Session;
use crate::media::{DecodedSource, SourceRef};

/// The smallest sample side, in source pixels; also the least any photo is read with.
pub const SIZE_MIN: usize = 5;
/// The largest sample size that can be asked for.
pub const SIZE_MAX: usize = 101;
/// The sample size when none is given: the area of 5 × 5 pixels of a 512 px thumbnail.
pub const SIZE_DEFAULT: usize = 25;
/// Sizes are given in pixels of a source this long.
const SIZE_BASE: f64 = 2560.0;

/// Cells of the loupe's grid across the sample at most, and around it on each side.
const SAMPLE_CELLS_MAX: usize = 25;
const MARGIN_CELLS: usize = 4;

/// Whether `size` can be asked for: odd, so the sample is centred on a pixel.
pub fn valid_size(size: usize) -> bool {
    (SIZE_MIN..=SIZE_MAX).contains(&size) && size % 2 == 1
}

/// The side in pixels of the square read for `size` on a source `long_edge` pixels long: scaled from a 2560 px
/// source, to the nearest odd number, and never below [`SIZE_MIN`].
pub fn actual_side(size: usize, long_edge: usize) -> usize {
    let exact = size.min(SIZE_MAX) as f64 * long_edge as f64 / SIZE_BASE;
    let side = ((exact - 1.0) / 2.0).round().max(0.0) as usize * 2 + 1;
    side.clamp(SIZE_MIN, SIZE_MAX)
}

/// The pixels of the oriented picture of a source, read without making it.
struct Oriented<'a> {
    src: &'a Rgb32f,
    orientation: Orientation,
    width: usize,
    height: usize,
}

impl<'a> Oriented<'a> {
    fn new(src: &'a Rgb32f, orientation: Orientation) -> Option<Oriented<'a>> {
        let (width, height) = if orientation.swaps_axes() { (src.height, src.width) } else { (src.width, src.height) };
        (width > 0 && height > 0).then_some(Oriented { src, orientation, width, height })
    }

    /// The pixel at `(x, y)` of the oriented picture, the edge pixel outside it.
    fn get(&self, x: isize, y: isize) -> [f32; 3] {
        let x = x.clamp(0, self.width as isize - 1) as usize;
        let y = y.clamp(0, self.height as isize - 1) as usize;
        let (sx, sy) = lightcraft_raster::oriented_source(self.orientation, self.src.width, self.src.height, x, y);
        self.src.get(sx, sy)
    }

    /// The pixel under normalized `(x, y)`.
    fn at(&self, x: f64, y: f64) -> (isize, isize) {
        ((x.clamp(0.0, 1.0) * self.width as f64) as isize, (y.clamp(0.0, 1.0) * self.height as f64) as isize)
    }
}

/// The mean colour of the `side` × `side` square at normalized `(x, y)` of the source turned by `orientation`,
/// with `convert` applied to each pixel before the mean (a negative's positive).
pub(crate) fn sample_point_with(
    src: &Rgb32f,
    orientation: Orientation,
    x: f64,
    y: f64,
    side: usize,
    convert: impl Fn([f32; 3]) -> [f32; 3],
) -> [f32; 3] {
    let mut acc = [0.0f32; 3];
    let Some(o) = Oriented::new(src, orientation) else { return acc };
    let (cx, cy) = o.at(x, y);
    let half = (side / 2) as isize;
    let count = ((2 * half + 1) * (2 * half + 1)) as f32;
    for dy in -half..=half {
        for dx in -half..=half {
            let c = convert(o.get(cx + dx, cy + dy));
            for i in 0..3 {
                acc[i] += c[i] / count;
            }
        }
    }
    acc
}

/// How a sampled colour is shown and read: the photo's current white balance, then sRGB. Nothing else of the edit
/// (exposure, tone) is applied.
struct Display {
    wb: Option<[[f32; 3]; 3]>,
    to_srgb: lightcraft_color::Mat3,
}

impl Display {
    fn new(info: &SourceInfo, d: &DevelopSettings) -> Display {
        Display {
            wb: lightcraft_pipeline::local::wb_matrix_for(info, &d.effective()),
            to_srgb: lightcraft_color::REC2020.to_space(&lightcraft_color::SRGB),
        }
    }

    /// Encoded sRGB, 0..1.
    fn encode(&self, c: [f32; 3]) -> [f32; 3] {
        let c = self.wb.map_or(c, |m| m.map(|r| r[0] * c[0] + r[1] * c[1] + r[2] * c[2]));
        self.to_srgb.apply_f32(c).map(|v| lightcraft_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)).clamp(0.0, 1.0))
    }
}

/// What the selector reads at a point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WbReading {
    /// The side of the square read, in pixels of the source.
    pub size: usize,
    /// Its mean colour in sRGB with the current white balance, in percent.
    pub rgb: [f32; 3],
}

/// [`WbReading`] with the pixels around it, for the loupe.
#[derive(Clone, Debug)]
pub struct WbLoupeSample {
    pub reading: WbReading,
    /// Cells on each side of the square grid.
    pub cells: usize,
    /// The cells, across and down, that make up the sample.
    pub sample: Range<usize>,
    /// The cells' colours (sRGB), row by row.
    pub colors: Vec<[u8; 3]>,
}

struct Sampling<'a> {
    src: &'a Rgb32f,
    d: &'a DevelopSettings,
    display: Display,
    x: f64,
    y: f64,
    side: usize,
}

impl<'a> Sampling<'a> {
    fn new(src: &'a Rgb32f, info: &SourceInfo, d: &'a DevelopSettings, x: f64, y: f64, size: usize) -> Sampling<'a> {
        Sampling { src, d, display: Display::new(info, d), x, y, side: actual_side(size, src.width.max(src.height)) }
    }

    fn reading(&self, convert: &impl Fn([f32; 3]) -> [f32; 3]) -> WbReading {
        let mean = sample_point_with(self.src, self.d.orientation, self.x, self.y, self.side, convert);
        WbReading { size: self.side, rgb: self.display.encode(mean).map(|v| v * 100.0) }
    }

    /// The grid: the sample's pixels shared out over up to [`SAMPLE_CELLS_MAX`] cells each way (so its outline
    /// falls on cell edges), with [`MARGIN_CELLS`] cells of its surroundings on every side.
    fn loupe(&self, convert: &impl Fn([f32; 3]) -> [f32; 3]) -> Option<WbLoupeSample> {
        let o = Oriented::new(self.src, self.d.orientation)?;
        let side = self.side as isize;
        let inner = self.side.clamp(1, SAMPLE_CELLS_MAX);
        let cells = inner + 2 * MARGIN_CELLS;
        let (inner_i, margin) = (inner as isize, MARGIN_CELLS as isize);
        // pixels in a margin cell
        let outer = ((side + inner_i / 2) / inner_i).max(1);
        // where cell `i` starts, in pixels from the sample's first
        let edge = |i: isize| {
            if i < margin {
                (i - margin) * outer
            } else if i <= margin + inner_i {
                (i - margin) * side / inner_i
            } else {
                side + (i - margin - inner_i) * outer
            }
        };
        let (cx, cy) = o.at(self.x, self.y);
        let (x0, y0) = (cx - side / 2, cy - side / 2);
        let mut colors = Vec::with_capacity(cells * cells);
        for j in 0..cells as isize {
            for i in 0..cells as isize {
                let (xs, ys) = (edge(i)..edge(i + 1), edge(j)..edge(j + 1));
                let count = ((xs.end - xs.start) * (ys.end - ys.start)).max(1) as f32;
                let mut acc = [0.0f32; 3];
                for dy in ys {
                    for dx in xs.clone() {
                        let c = convert(o.get(x0 + dx, y0 + dy));
                        for k in 0..3 {
                            acc[k] += c[k] / count;
                        }
                    }
                }
                colors.push(self.display.encode(acc).map(|v| (v * 255.0).round() as u8));
            }
        }
        Some(WbLoupeSample { reading: self.reading(convert), cells, sample: MARGIN_CELLS..MARGIN_CELLS + inner, colors })
    }
}

impl Session {
    /// The selector's reading of photo `id` at normalized `(x, y)` of the oriented photo, loading the source if
    /// need be, for the read-only `develop.wbSample`.
    pub(crate) fn wb_reading_now(&mut self, id: PhotoId, x: f64, y: f64, size: usize) -> Result<WbReading, String> {
        let (src, info) = self.wb_source_now(id, false)?;
        let d = self.develop_of(id).unwrap_or_default();
        let convert = lightcraft_pipeline::negative::pixel_converter(&d, &info);
        Ok(Sampling::new(&src, &info, &d, x, y, size).reading(&convert))
    }

    /// The loupe at normalized `(x, y)` of photo `id`, from memory alone: `None` when the source it reads isn't
    /// there (then [`Session::wb_load_job`] loads it). Its reading is what `develop.wbSample` gives.
    pub fn wb_loupe_sample(&mut self, id: PhotoId, x: f64, y: f64, size: usize) -> Option<WbLoupeSample> {
        let (src, info) = self.wb_source_cached(id)?;
        let d = self.develop_of(id)?;
        let convert = lightcraft_pipeline::negative::pixel_converter(&d, &info);
        Sampling::new(&src, &info, &d, x, y, size).loupe(&convert)
    }
}

/// What selects the decode of a photo's source: its file, decoder and lens profile, hot pixel setting, camera
/// profile, measured look and denoised picture.
#[derive(Clone, PartialEq)]
pub struct WbSourceKey {
    pub(crate) identity: Hash128,
    /// As [`crate::media::RenderJob::last_read`].
    pub(crate) last_read: u64,
    pub(crate) hot_pixels: bool,
    /// What the Hot Pixel Limit adds to the keys of the photo's renders ([`crate::files::hot_pixel_key`]): a load that
    /// began under another limit is not this decode.
    pub(crate) hot_limit: u64,
    /// The lens profile chosen by hand, which the identity leaves out.
    pub(crate) lens: Option<Box<lightcraft_develop::EmbeddedLens>>,
    pub(crate) camera_profile: Option<String>,
    /// The measured camera profiles there are, for a raw.
    pub(crate) profiles: u64,
    /// Whether the photo is decoded for a measured look.
    pub(crate) look: bool,
    pub(crate) denoise: Option<String>,
}

/// A load of the selector's source, to run off the UI thread.
#[derive(Clone)]
pub struct WbLoadJob {
    pub(crate) id: PhotoId,
    pub(crate) key: WbSourceKey,
    pub(crate) source: SourceRef,
}

impl WbLoadJob {
    pub fn load(self) -> WbLoaded {
        let WbLoadJob { id, key, source } = self;
        WbLoaded { id, key, result: source.load_source() }
    }
}

/// A finished [`WbLoadJob`], for [`Session::wb_finish_load`].
pub struct WbLoaded {
    pub(crate) id: PhotoId,
    pub(crate) key: WbSourceKey,
    pub(crate) result: Result<DecodedSource, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sampler reads in place what turning the whole picture first would give.
    #[test]
    fn the_sampler_reads_the_oriented_picture_without_making_it() {
        let src = Rgb32f::from_fn(23, 17, |x, y| [x as f32 / 23.0, y as f32 / 17.0, ((x * 7 + y * 3) % 11) as f32 / 11.0]);
        for exif in 1..=8 {
            let orientation = Orientation::from_exif(exif);
            let turned = src.oriented(orientation);
            for (x, y) in [(0.0, 0.0), (0.21, 0.83), (0.5, 0.5), (1.0, 0.4)] {
                let inside = sample_point_with(&src, orientation, x, y, 5, |p| p);
                let made = sample_point_with(&turned, Orientation::Normal, x, y, 5, |p| p);
                assert_eq!(inside, made, "orientation {exif} at ({x}, {y})");
            }
        }
    }
}
