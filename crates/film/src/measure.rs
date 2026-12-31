//! What belongs to the scan rather than the film, measured once on the whole image: the film base
//! and each channel's black and white point, and a mid-tone balance that makes the scene average
//! grey. A host stores the result with the photo's settings, so every render of it (a draft, a
//! zoomed window, a full-size export) converts with the same numbers.

use crate::{Analysis, Converter, Encoding, Params, Tone};

/// How a scan is measured.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasureOptions {
    /// Fraction of each edge left out (film holder, sprocket holes, the border itself), 0..0.45.
    pub border: f32,
    /// Share of the brightest samples that may lie above the film base (dust, hot pixels).
    pub base_clip: f32,
    /// Shares of samples allowed beyond black and white.
    pub black_clip: f32,
    pub white_clip: f32,
    /// Bring each channel's median to the common one with a per-channel gamma (a grey scene
    /// average). Off: the black and white points are neutral and the scene keeps its own colour.
    pub neutral: bool,
    /// At most this many pixels are sampled (a regular grid over the image).
    pub max_samples: usize,
}

impl Default for MeasureOptions {
    fn default() -> Self {
        Self { border: 0.08, base_clip: 0.001, black_clip: 0.003, white_clip: 0.003, neutral: true, max_samples: 1_000_000 }
    }
}

/// A measured scan: scan values in linear light, 0..1, per channel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measurement {
    /// The film base: the unexposed film, scene black.
    pub base: [f32; 3],
    /// The brightest value that still counts as exposed (the positive's black).
    pub black: [f32; 3],
    /// The densest value (the positive's white).
    pub white: [f32; 3],
    /// Per-channel mid-tone gammas that neutralise the scene average (1 = none).
    pub balance: [f32; 3],
}

impl Measurement {
    /// The levels of this measurement for linear samples; with a `base` picked from the border,
    /// that base is black and the measured white point still applies. `None` when a channel has
    /// no range left between black and white.
    pub fn analysis(&self, base: Option<[f32; 3]>) -> Option<Analysis> {
        match base {
            Some(b) => Analysis::from_scan_values(b, b, self.white, Encoding::Linear),
            None => Analysis::from_scan_values(self.base, self.black, self.white, Encoding::Linear),
        }
    }
}

/// How far a frame's own white (or black) may lie from the neutral line of its roll, in stops of light in the
/// positive: 0.16 in natural log, the length of the difference over the three channels. A frame's light differs from
/// the roll's by about that much, a scene of one color by more.
const ROLL_COLOR_STOPS: f32 = 0.16 * core::f32::consts::LOG2_E;

/// The fewest frames that tell a roll's color: of two that differ, neither shows which one has the odd color.
pub const ROLL_FRAMES: usize = 3;

/// The color of a roll of film: the line of scan values, over the range from the roll's black to its white, on which
/// neutral tones lie. It goes through the medians of the frames' black and white points, so a few frames without a
/// neutral black or white don't move it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RollColor {
    /// Stops of light through the film (base 2 logarithms of scan values).
    black: [f32; 3],
    white: [f32; 3],
}

impl RollColor {
    /// The color of the roll whose frames measured `frames`; `None` for fewer than [`ROLL_FRAMES`].
    pub fn of(frames: &[Measurement]) -> Option<Self> {
        if frames.len() < ROLL_FRAMES {
            return None;
        }
        let median = |point: fn(&Measurement) -> [f32; 3], ch: usize| {
            let mut v: Vec<f32> = frames.iter().map(|m| stops(point(m))[ch]).collect();
            v.sort_by(f32::total_cmp);
            Some(0.5 * (v.get((v.len() - 1) / 2)? + v.get(v.len() / 2)?))
        };
        let line = |point: fn(&Measurement) -> [f32; 3]| Some([median(point, 0)?, median(point, 1)?, median(point, 2)?]);
        Some(Self { black: line(|m| m.black)?, white: line(|m| m.white)? })
    }

    /// `m`, one frame of the roll, with the levels it measured and the roll's color: its black and white points are
    /// brought within [`ROLL_COLOR_STOPS`] of the roll's line, at the lightness (the mean of the channels) they have.
    /// Points that close already stay as measured.
    pub fn on(&self, m: &Measurement) -> Measurement {
        let range = [0, 1, 2].map(|ch| self.black[ch] - self.white[ch]);
        let Some(a) = m.analysis(None).filter(|_| range.iter().all(|r| *r > 1e-3)) else { return *m };
        // where a point lies on the line, per channel: 0 the roll's black, 1 its white
        let places = |v: [f32; 3]| {
            let v = stops(v);
            [0, 1, 2].map(|ch| (self.black[ch] - v[ch]) / range[ch])
        };
        let mean = |v: [f32; 3]| (v[0] + v[1] + v[2]) / 3.0;
        let (black, white) = (places(m.black), places(m.white));
        let length = mean(white) - mean(black);
        if length <= 1e-3 {
            return *m;
        }
        // (the frame's Dynamic Range in the positive goes over `length` of the line)
        let shown = a.automatic_range(crate::NEGATIVE_GAMMA) / length;
        let near = |own: [f32; 3], place: [f32; 3]| {
            let at = mean(place);
            let off = place.map(|p| (p - at) * shown);
            let far = libm::sqrtf(off.iter().map(|o| o * o).sum());
            if far <= ROLL_COLOR_STOPS {
                return own;
            }
            let kept = ROLL_COLOR_STOPS / far;
            [0, 1, 2].map(|ch| unit(libm::exp2f(self.black[ch] - (at + (place[ch] - at) * kept) * range[ch])))
        };
        let (black, white) = (near(m.black, black), near(m.white, white));
        let next = Measurement { base: [0, 1, 2].map(|ch| m.base[ch].max(black[ch])), black, white, balance: m.balance };
        if next.analysis(None).is_some() { next } else { *m }
    }
}

/// Scan values as stops of light through the film.
fn stops(v: [f32; 3]) -> [f32; 3] {
    v.map(|v| libm::log2f(unit(v).max(crate::film::MIN_TRANSMITTANCE)))
}

/// One frame of a roll: a `w × h` scan of linear samples (row-major, 0..1 per channel) and the fraction of
/// each of its edges the measurement leaves out (0..0.45).
#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    pub pixels: &'a [[f32; 3]],
    pub w: usize,
    pub h: usize,
    pub border: f32,
}

/// Measures a `w × h` scan of linear samples (row-major, 0..1 per channel); `o.border` is left out.
pub fn measure(pixels: &[[f32; 3]], w: usize, h: usize, o: &MeasureOptions) -> Result<Measurement, String> {
    measure_pooled(&[Frame { pixels, w, h, border: o.border }], o)
}

/// Measures several frames together: each is sampled on its own (inside its own `border`, at most
/// `o.max_samples` pixels on a regular grid), and the samples of all of them are pooled together so
/// the black and white points and the balance are the roll's. Up to [`EXACT_CAP`] samples the
/// quantiles are exact rank statistics on the linear values; beyond that, samples spill into a
/// fixed-size log-spaced linear histogram. One frame gives the same measurement as [`measure`].
/// `o.border` is not read: each frame has its own. A frame with no samples (its border leaves no
/// pixels) is an error, as in [`measure`].
pub fn measure_pooled(frames: &[Frame], o: &MeasureOptions) -> Result<Measurement, String> {
    let mut pool = Pool::new();
    for f in frames {
        pool.add(f, o)?;
    }
    pool.finish(o)
}

/// Maximum number of samples kept verbatim in [`Pool`] before spilling to a bounded log-spaced
/// histogram (~24 MiB of `f32` channels). Covers a default single-frame [`measure`] call
/// (`max_samples = 1_000_000`) and small rolls with exact rank quantiles.
const EXACT_CAP: usize = 2_000_000;

/// The samples of the frames of a roll added so far, for a host that reads one frame at a time
/// ([`measure_pooled`] is the same for frames already in memory). Quantiles are exact rank
/// statistics on linear `[0, 1]` values while the total sample count is at most [`EXACT_CAP`],
/// then spill lazily into a fixed-size (~1.13 MiB) log-spaced linear histogram.
#[derive(Default)]
pub struct Pool {
    store: Store,
}

impl Pool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the samples of `f`: inside its own border, at most `o.max_samples` of them on a regular grid.
    pub fn add(&mut self, f: &Frame, o: &MeasureOptions) -> Result<(), String> {
        let (w, h) = (f.w, f.h);
        if f.pixels.len() < w.saturating_mul(h) {
            return Err("the image is smaller than its size says".into());
        }
        let border = if f.border.is_finite() { f.border.clamp(0.0, 0.45) } else { 0.0 };
        let (bx, by) = ((w as f32 * border) as usize, (h as f32 * border) as usize);
        let (x0, x1, y0, y1) = (bx, w.saturating_sub(bx), by, h.saturating_sub(by));
        if x1 <= x0 || y1 <= y0 {
            return Err("the border leaves no pixels to measure".into());
        }
        let area = (x1 - x0).saturating_mul(y1 - y0);
        let step = (libm::ceil(libm::sqrt(area as f64 / o.max_samples.max(1) as f64)) as usize).max(1);
        for y in (y0..y1).step_by(step) {
            for x in (x0..x1).step_by(step) {
                if let Some(p) = f.pixels.get(y * w + x) {
                    self.store.push(*p);
                }
            }
        }
        Ok(())
    }

    /// The measurement of all the samples added.
    pub fn finish(&self, o: &MeasureOptions) -> Result<Measurement, String> {
        const NO_TONAL_RANGE: &str = "the scan has no tonal range between black and white (a flat image, or the border leaves too little)";
        if self.store.count() == 0 {
            return Err("no pixels to measure".into());
        }
        let qs = [1.0 - o.base_clip.clamp(0.0, 0.5), 1.0 - o.black_clip.clamp(0.0, 0.5), o.white_clip.clamp(0.0, 0.5), 0.5];
        let mut m = Measurement { base: [0.0; 3], black: [0.0; 3], white: [0.0; 3], balance: [1.0; 3] };
        let mut median = [0.0; 3];
        for (ch, med) in median.iter_mut().enumerate() {
            let [base, black, white, mid] = self.store.quantiles(ch, qs).ok_or_else(|| "empty histogram".to_string())?;
            m.base[ch] = base;
            m.black[ch] = black;
            m.white[ch] = white;
            *med = mid;
            if m.white[ch] >= m.black[ch] {
                return Err(NO_TONAL_RANGE.into());
            }
        }
        // Ordered raw values can still lie below film::exposure's usable floor; validate in
        // analysis space so `Measurement::analysis(None)` is always `Some` for a returned measurement.
        if m.analysis(None).is_none() {
            return Err(NO_TONAL_RANGE.into());
        }
        if o.neutral {
            m.balance = neutral_balance(&m, median);
        }
        Ok(m)
    }
}

/// Clamps a linear channel sample to `[0, 1]`, mapping non-finite values to `0`.
fn unit(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// Exact sample storage up to [`EXACT_CAP`], spilling lazily into a bounded [`LogHistogram`].
enum Store {
    Exact([Vec<f32>; 3]),
    Hist(LogHistogram),
}

impl Default for Store {
    fn default() -> Self {
        Self::Exact(Default::default())
    }
}

impl Store {
    fn push(&mut self, rgb: [f32; 3]) {
        self.push_with_cap(rgb, EXACT_CAP);
    }

    fn push_with_cap(&mut self, rgb: [f32; 3], cap: usize) {
        let s = rgb.map(unit);
        match self {
            Self::Exact(cols) if cols.first().map_or(0, Vec::len) < cap => {
                for (col, v) in cols.iter_mut().zip(s) {
                    col.push(v);
                }
            }
            Self::Exact(cols) => {
                let mut hist = LogHistogram::new();
                for (col, bins) in cols.iter().zip(hist.bins.iter_mut()) {
                    for &v in col {
                        if let Some(b) = bins.get_mut(log_bin(v)) {
                            *b = b.saturating_add(1);
                        }
                    }
                }
                hist.count = cols.first().map_or(0, |c| c.len() as u64);
                hist.push_unit(s);
                *self = Self::Hist(hist);
            }
            Self::Hist(hist) => hist.push_unit(s),
        }
    }

    fn count(&self) -> u64 {
        match self {
            Self::Exact(cols) => cols.first().map_or(0, |c| c.len() as u64),
            Self::Hist(hist) => hist.count(),
        }
    }

    fn quantiles<const N: usize>(&self, ch: usize, qs: [f32; N]) -> Option<[f32; N]> {
        let mut out = [0.0; N];
        match self {
            Self::Exact(cols) => {
                let mut buf = cols.get(ch)?.clone();
                for (dst, q) in out.iter_mut().zip(qs) {
                    *dst = rank_quantile(&mut buf, q)?;
                }
            }
            Self::Hist(hist) => {
                for (dst, q) in out.iter_mut().zip(qs) {
                    *dst = hist.quantile(ch, q)?;
                }
            }
        }
        Some(out)
    }
}

/// The `ceil(q * len)`-th (1-indexed) smallest value in `buf` via partial selection.
fn rank_quantile(buf: &mut [f32], q: f32) -> Option<f32> {
    if buf.is_empty() {
        return None;
    }
    let k = (libm::ceil(f64::from(q.clamp(0.0, 1.0)) * buf.len() as f64).max(1.0) as usize).min(buf.len()) - 1;
    let (_, &mut val, _) = buf.select_nth_unstable_by(k, f32::total_cmp);
    Some(val)
}

/// Stops covered below `1.0` by [`LogHistogram`]: `[2^-24, 1.0)` (~5.96e-8 .. 1.0).
const OCTAVES: u32 = 24;
/// Mantissa bits retained per octave (`2048` sub-bins per stop; max relative midpoint error `<= 1/4096` in `[2^-24, 1.0)`; values below `2^-24` map to `0.0`).
const MANTISSA_BITS: u32 = 11;
const SHIFT: u32 = 23 - MANTISSA_BITS;
const MIN_BITS: u32 = (127 - OCTAVES) << 23;
const MIN_LINEAR: f32 = f32::from_bits(MIN_BITS);
const TOTAL_BINS: usize = 2 + (OCTAVES * (1 << MANTISSA_BITS)) as usize;

/// Maps a linear value (already clamped by [`unit`] or arbitrary `f32`) to its [`LogHistogram`] bin.
fn log_bin(v: f32) -> usize {
    let v = unit(v);
    if v < MIN_LINEAR {
        0
    } else if v >= 1.0 {
        TOTAL_BINS - 1
    } else {
        1 + ((v.to_bits() - MIN_BITS) >> SHIFT) as usize
    }
}

/// Representative linear value (bin midpoint) for a [`LogHistogram`] bin index.
fn log_bin_value(b: usize) -> f32 {
    if b == 0 {
        0.0
    } else if b >= TOTAL_BINS - 1 {
        1.0
    } else {
        let lo = f32::from_bits(MIN_BITS + (((b - 1) as u32) << SHIFT));
        let hi = f32::from_bits(MIN_BITS + ((b as u32) << SHIFT));
        0.5 * (lo + hi)
    }
}

/// Fixed-size IEEE-754 log-spaced histogram on linear `[0.0, 1.0]` (~1.13 MiB heap-allocated).
struct LogHistogram {
    bins: [Box<[u64]>; 3],
    count: u64,
}

impl LogHistogram {
    fn new() -> Self {
        Self {
            bins: [vec![0u64; TOTAL_BINS].into_boxed_slice(), vec![0u64; TOTAL_BINS].into_boxed_slice(), vec![0u64; TOTAL_BINS].into_boxed_slice()],
            count: 0,
        }
    }

    fn push_unit(&mut self, rgb: [f32; 3]) {
        for (bins, v) in self.bins.iter_mut().zip(rgb) {
            if let Some(b) = bins.get_mut(log_bin(v)) {
                *b = b.saturating_add(1);
            }
        }
        self.count = self.count.saturating_add(1);
    }

    fn count(&self) -> u64 {
        self.count
    }

    fn quantile(&self, ch: usize, q: f32) -> Option<f32> {
        if self.count == 0 {
            return None;
        }
        let bins = self.bins.get(ch)?;
        let target = libm::ceil(f64::from(q.clamp(0.0, 1.0)) * self.count as f64).max(1.0) as u64;
        let mut seen = 0u64;
        for (i, n) in bins.iter().enumerate() {
            seen = seen.saturating_add(*n);
            if seen >= target {
                return Some(log_bin_value(i));
            }
        }
        Some(1.0)
    }
}

/// Per-channel gammas that bring each channel's median positive to the geometric mean of the
/// three: the scene averages grey, black and white stay put.
fn neutral_balance(m: &Measurement, median: [f32; 3]) -> [f32; 3] {
    let Some(a) = m.analysis(None) else { return [1.0; 3] };
    let c = Converter::new(&a, &Params { tone: Tone::Linear, ..Params::default() }, Encoding::Linear, None);
    let out = c.convert(median).map(|v| v.clamp(1e-3, 0.999));
    let target = (libm::logf(out[0]) + libm::logf(out[1]) + libm::logf(out[2])) / 3.0;
    out.map(|v| {
        let b = target / libm::logf(v);
        if b.is_finite() { b.clamp(0.4, 2.5) } else { 1.0 }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RANGE_STOPS, film};

    const BASE: [f32; 3] = [0.6, 0.35, 0.15];

    /// A synthetic negative: a log ramp of scene exposures across the width, with a cast in the
    /// blue mid-tones the neutral balance should take out, framed by a border of film base.
    fn scan(w: usize, h: usize) -> Vec<[f32; 3]> {
        let mut px = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let inside = x >= w / 10 && x < w - w / 10 && y >= h / 10 && y < h - h / 10;
                let s = x as f32 / (w - 1) as f32;
                let e = libm::exp2f(s * RANGE_STOPS);
                px.push(if inside {
                    [
                        film::transmittance(e, BASE[0]),
                        film::transmittance(e, BASE[1]),
                        film::transmittance(libm::exp2f(libm::powf(s, 1.3) * RANGE_STOPS), BASE[2]),
                    ]
                } else {
                    BASE
                });
            }
        }
        px
    }

    #[test]
    fn measures_base_levels_and_balance_of_a_synthetic_negative() {
        let (w, h) = (300, 200);
        let px = scan(w, h);
        let m = measure(&px, w, h, &MeasureOptions { border: 0.12, ..MeasureOptions::default() }).unwrap();
        for ch in 0..3 {
            assert!(m.white[ch] < m.black[ch] && m.black[ch] <= m.base[ch] * 1.01, "{m:?}");
        }
        assert!(m.balance[2] != 1.0, "the blue cast gets a balance: {m:?}");
        // With the border in the measured area, the base is the border.
        let framed = measure(&px, w, h, &MeasureOptions { border: 0.0, ..MeasureOptions::default() }).unwrap();
        for ch in 0..3 {
            assert!((framed.base[ch] - BASE[ch]).abs() < 0.01, "{framed:?}");
        }
        let a = m.analysis(None).unwrap();
        assert!(a.white.iter().zip(a.black).all(|(w, b)| *w > b));
        // A picked base is black; the measured white point stays.
        let picked = m.analysis(Some(BASE)).unwrap();
        assert_eq!(picked.base, BASE);
        assert_eq!(picked.black, [1.0; 3]);
    }

    /// Pooling one frame is measuring it, and two frames of different exposure measure between their own.
    #[test]
    fn a_pooled_measurement_of_one_frame_is_its_own_and_two_frames_lie_between() {
        let (w, h) = (300, 200);
        let o = MeasureOptions { border: 0.12, ..MeasureOptions::default() };
        let px = scan(w, h);
        let alone = measure(&px, w, h, &o).unwrap();
        fn frame(pixels: &[[f32; 3]], w: usize, h: usize, border: f32) -> Frame<'_> {
            Frame { pixels, w, h, border }
        }
        let frame = |pixels| frame(pixels, w, h, o.border);
        assert_eq!(measure_pooled(&[frame(&px)], &o).unwrap(), alone);
        // a frame exposed one stop denser: its values are scaled toward the white point
        let dense: Vec<[f32; 3]> = px.iter().map(|p| p.map(|v| v * 0.5)).collect();
        let (a, b) = (measure(&dense, w, h, &o).unwrap(), alone);
        let pooled = measure_pooled(&[frame(&px), frame(&dense)], &o).unwrap();
        for ch in 0..3 {
            let (lo, hi) = (a.white[ch].min(b.white[ch]), a.white[ch].max(b.white[ch]));
            assert!(pooled.white[ch] >= lo * 0.999 && pooled.white[ch] <= hi * 1.001, "white {ch}: {pooled:?} {a:?} {b:?}");
            let (lo, hi) = (a.black[ch].min(b.black[ch]), a.black[ch].max(b.black[ch]));
            assert!(pooled.black[ch] >= lo * 0.999 && pooled.black[ch] <= hi * 1.001, "black {ch}: {pooled:?} {a:?} {b:?}");
        }
        // a frame with no pixels fails the roll
        assert!(measure_pooled(&[frame(&px), Frame { border: 0.1, w: 0, h: 0, pixels: &[] }], &o).is_err());
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        assert!(measure(&[], 0, 0, &MeasureOptions::default()).is_err());
        assert!(measure(&[[0.5; 3]; 4], 10, 10, &MeasureOptions::default()).is_err(), "short buffer");
        assert!(measure(&[[0.5; 3]; 100], 10, 10, &MeasureOptions::default()).is_err(), "flat image");
        let px = scan(40, 30);
        assert!(measure(&px, 40, 30, &MeasureOptions { border: f32::NAN, ..MeasureOptions::default() }).is_ok());
        // One sample has no range: an error too.
        assert!(measure(&px, 40, 30, &MeasureOptions { max_samples: 0, ..MeasureOptions::default() }).is_err());
        let nan = vec![[f32::NAN, f32::INFINITY, -1.0]; 100];
        assert!(measure(&nan, 10, 10, &MeasureOptions::default()).is_err());
    }

    #[test]
    fn dense_blue_negative_white_point_and_balance_are_exact() {
        let base = [0.6_f32, 0.35, 0.10];
        let gamma = [0.45_f32, 0.6, 0.95];
        let stops = 8.0_f32;
        let (w, h) = (1000, 100);
        let o = MeasureOptions { border: 0.12, ..MeasureOptions::default() };
        let mut px = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let inside = x >= w / 10 && x < w - w / 10 && y >= h / 10 && y < h - h / 10;
                let s = x as f32 / (w - 1) as f32;
                let e = libm::exp2f(s * stops);
                px.push(if inside {
                    [
                        film::transmittance_at(e, base[0], gamma[0]),
                        film::transmittance_at(e, base[1], gamma[1]),
                        film::transmittance_at(e, base[2], gamma[2]),
                    ]
                } else {
                    base
                });
            }
        }
        let m = measure(&px, w, h, &o).unwrap();
        let (bx, by) = ((w as f32 * o.border) as usize, (h as f32 * o.border) as usize);
        for ch in 0..3 {
            let mut samples = Vec::new();
            for y in by..h - by {
                for x in bx..w - bx {
                    samples.push(px[y * w + x][ch]);
                }
            }
            samples.sort_by(f32::total_cmp);
            let k = (libm::ceil(f64::from(o.white_clip) * samples.len() as f64).max(1.0) as usize).min(samples.len()) - 1;
            let exact_white = samples[k];
            assert!((m.white[ch] - exact_white).abs() < 1e-6, "ch {ch}: got {}, want {exact_white} ({m:?})", m.white[ch]);
            assert!((m.balance[ch] - 1.0).abs() < 1e-5, "ch {ch}: balance {m:?}");
        }
    }

    #[test]
    fn sub_floor_quantiles_with_no_usable_density_range_are_rejected() {
        let px = [[1e-6; 3], [2e-6; 3]];
        let err = measure(&px, 2, 1, &MeasureOptions { border: 0.0, ..MeasureOptions::default() }).unwrap_err();
        assert!(err.contains("no tonal range"), "{err}");
    }

    #[test]
    fn quantiles_above_the_exposure_floor_keep_their_exact_values() {
        let (dark, light) = (1.1e-5_f32, 2.0e-5_f32);
        let px = [[dark; 3], [light; 3]];
        let m = measure(&px, 2, 1, &MeasureOptions { border: 0.0, ..MeasureOptions::default() }).unwrap();
        assert_eq!(m.base, [light; 3]);
        assert_eq!(m.black, [light; 3]);
        assert_eq!(m.white, [dark; 3]);
        let a = m.analysis(None).expect("levels just above the exposure floor have a usable range");
        assert_eq!(a.base, [light; 3]);
        assert!(a.white.iter().zip(a.black).all(|(w, b)| *w > b));
    }

    #[test]
    fn log_histogram_boundaries_precision_and_large_counts() {
        assert_eq!(log_bin(0.0), 0);
        assert_eq!(log_bin_value(0), 0.0);
        assert_eq!(log_bin(f32::NAN), 0);
        assert_eq!(log_bin(-1.0), 0);
        assert_eq!(log_bin(MIN_LINEAR * 0.5), 0);
        assert_eq!(log_bin(MIN_LINEAR), 1);
        assert_eq!(log_bin(0.99999994), TOTAL_BINS - 2);
        assert_eq!(log_bin(1.0), TOTAL_BINS - 1);
        assert_eq!(log_bin_value(TOTAL_BINS - 1), 1.0);
        assert_eq!(log_bin(f32::INFINITY), 0);
        assert_eq!(log_bin(f32::NEG_INFINITY), 0);
        for v in [0.000981_f32, 0.003053, MIN_LINEAR, 0.99999994] {
            let round = log_bin_value(log_bin(v));
            let rel = (round - v).abs() / v;
            assert!(rel < 0.0005, "v={v}: round={round}, rel={rel}");
        }
        // Counts beyond u32::MAX keep quantiles separated across bins.
        let mut h = LogHistogram::new();
        let big = u64::from(u32::MAX) / 2 + 1;
        let (lo_b, hi_b) = (log_bin(0.001), log_bin(0.5));
        h.bins[0][lo_b] = big;
        h.bins[0][hi_b] = big;
        h.count = big.saturating_add(big);
        assert!(h.count() > u64::from(u32::MAX));
        assert_eq!(h.quantile(0, 0.25), Some(log_bin_value(lo_b)));
        assert_eq!(h.quantile(0, 0.75), Some(log_bin_value(hi_b)));
        assert_eq!(h.quantile(3, 0.5), None);
    }

    #[test]
    fn store_spills_from_exact_to_hist_without_losing_samples() {
        let cap = 100usize;
        let total = 150usize;
        let mut store = Store::default();
        let mut samples = Vec::with_capacity(total);
        for i in 0..total {
            let s = i as f32 / (total - 1) as f32;
            let rgb = [0.000981 + s * 0.5, 0.003053 + s * 0.4, 0.0005 + s * 0.2];
            samples.push(rgb);
            store.push_with_cap(rgb, cap);
            if i < cap {
                assert!(matches!(store, Store::Exact(_)), "expected Exact at {}", i + 1);
            } else {
                assert!(matches!(store, Store::Hist(_)), "expected Hist at {}", i + 1);
            }
        }
        assert_eq!(store.count(), total as u64);
        let qs = [0.003_f32, 0.1, 0.5, 0.9, 0.997];
        for ch in 0..3 {
            let mut col: Vec<f32> = samples.iter().map(|p| p[ch]).collect();
            let got = store.quantiles(ch, qs).unwrap();
            for (g, q) in got.iter().zip(qs) {
                let want = rank_quantile(&mut col, q).unwrap();
                let rel = (g - want).abs() / want;
                assert!(rel < 0.0005, "ch {ch} q {q}: got {g}, want {want}, rel {rel}");
            }
        }
    }
}
