//! Convert Negative: a scan of a film negative rendered as a positive ([`lightcraft_film`]), the
//! first thing the scene-linear stage does, so every later stage (white balance, tone, colour,
//! masks) edits the positive.
//!
//! The film model works per channel on what the scanner saw, in the channels of the scan's own
//! rendering: the source (linear Rec.2020) is taken to linear sRGB, converted, and taken back. A camera's film orange
//! lies outside sRGB, so a raw is converted in Rec.2020 itself ([`Channels`]). The scan's
//! measurement is part of the settings ([`Negative::measured`]), so a draft, a zoomed window and a
//! full-size export all convert with the same numbers.

use lightcraft_color::{Mat3, REC2020, SRGB};
use lightcraft_develop::{DevelopSettings, Negative, NegativeMeasurement, Process};
use lightcraft_film::rows::LANES;
use lightcraft_film::{Analysis, Converter, Encoding, Look, Measurement, Params, Preset, Sliders, Tables, Tone, WbPreset};
use lightcraft_raster::{Rgb32f, par_rows};

use crate::SourceInfo;
use crate::geometry::Frame;

pub use lightcraft_film as film;

/// The channels the film model converts a scan in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channels {
    /// Linear sRGB: what a scanner's file holds.
    Srgb,
    /// Linear Rec.2020, the source's own: a raw since [`CARRIED_FROM`]. The orange of color film through a camera has a
    /// blue below 0 in sRGB, and cut there it has no density left to convert.
    Rec2020,
}

impl Channels {
    /// The channels `s` converts a scan in; `raw`: the scan is a raw ([`SourceInfo::raw`]).
    pub fn of(s: &DevelopSettings, raw: bool) -> Channels {
        if raw && carries(s) { Channels::Rec2020 } else { Channels::Srgb }
    }

    /// Linear Rec.2020 to these channels.
    fn of_rec2020(self) -> Mat3 {
        match self {
            Channels::Srgb => REC2020.to_space(&SRGB),
            Channels::Rec2020 => Mat3::IDENTITY,
        }
    }

    fn to_rec2020(self) -> Mat3 {
        match self {
            Channels::Srgb => SRGB.to_space(&REC2020),
            Channels::Rec2020 => Mat3::IDENTITY,
        }
    }

    /// Scan values stored in the settings (linear sRGB, outside 0..1 for a color outside it) in these channels.
    fn read(self, stored: [f64; 3]) -> [f32; 3] {
        match self {
            Channels::Srgb => stored.map(|v| unit(v as f32)),
            Channels::Rec2020 => SRGB.to_space(&REC2020).apply(stored).map(|v| unit(v as f32)),
        }
    }

    /// Scan values of these channels as the settings store them.
    fn store(self, v: [f64; 3]) -> [f64; 3] {
        match self {
            Channels::Srgb => v,
            Channels::Rec2020 => REC2020.to_space(&SRGB).apply(v),
        }
    }
}

fn f32x3(v: [f64; 3]) -> [f32; 3] {
    v.map(|x| x as f32)
}

/// A scan sample inside 0..1 (not a number: 0).
fn unit(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// Whether `s` converts a negative: switched on, and its section not switched off with its eye
/// (`develop.sectionEnabled`), which keeps the settings for switching it on again.
pub fn enabled(s: &DevelopSettings) -> bool {
    s.negative.enabled && s.section_enabled("negative")
}

/// The first process that converts for the edits that follow: the positive keeps its tones above white as linear
/// values above 1, the Dynamic Range is automatic until one is set, and
/// the Standard preset's tone profile is [`Tone::Film`].
const CARRIED_FROM: Process = Process::OPEN_NEGATIVE;

/// Whether the conversion of `s` keeps the tones above white for the later stages ([`CARRIED_FROM`]).
pub fn carried(s: &DevelopSettings) -> bool {
    enabled(s) && carries(s)
}

/// Whether a roll gives the photo of `s` its color ([`with_roll_color`]); else one measurement of all its frames
/// ([`RollMeasure`]).
pub fn takes_roll_color(s: &DevelopSettings) -> bool {
    carries(s)
}

/// Whether a render of `s` takes `info` through a raw's rendering of a scene: its tone curve and the sliders fitted to
/// it. The positive of a negative ([`carried`]) has the film's tone and its own white, so a raw scan of one is finished
/// as any other scan is.
pub(crate) fn raw_tone(s: &DevelopSettings, info: &SourceInfo) -> bool {
    info.raw && !carried(s)
}

fn carries(s: &DevelopSettings) -> bool {
    s.process.process() >= CARRIED_FROM
}

/// What the positive of a scan depends on besides its pixels, for cache keys: the settings, and the channels a source
/// `info` converts in. `None` while `s` converts no negative.
pub fn cache_key(s: &DevelopSettings, info: &SourceInfo) -> Option<String> {
    enabled(s).then(|| format!("{:?} {} {:?}", s.negative, carried(s), Channels::of(s, info.raw)))
}

/// The film preset `n` names (Standard for a name no preset has).
pub fn preset_of(n: &Negative) -> &'static Preset {
    Preset::parse(&n.preset).unwrap_or_else(Preset::default_preset)
}

/// The conversion parameters and levels of `n`: the preset with the sliders on top, the advanced
/// controls when the panel is in Advanced, and the levels from the measurement (with a picked film
/// base as black), else from the film base alone. As the processes before [`CARRIED_FROM`] convert.
pub fn params(n: &Negative) -> (Params, Analysis) {
    params_for(n, false, Channels::Srgb)
}

/// [`params`], or with `open` the ones since [`CARRIED_FROM`]: the preset's open tone profile and the automatic range,
/// where none is chosen. The levels are in `channels`.
fn params_for(n: &Negative, open: bool, channels: Channels) -> (Params, Analysis) {
    // (numbers out of range or not numbers, and scan colours outside 0..1, never reach the film model)
    let n = &n.sanitized();
    let preset = preset_of(n);
    let f = |v: f64| v as f32;
    let sliders = Sliders {
        exposure: f(n.exposure),
        brightness: f(n.brightness),
        contrast: f(n.contrast),
        temp: f(n.temp),
        tint: f(n.tint),
        saturation: f(n.saturation),
    };
    let mut p = preset.params(&sliders);
    let picked = if n.advanced { n.base.map(|b| channels.read(b)) } else { None };
    if n.advanced {
        if let Some(t) = tone_stated(n) {
            p.tone = t;
        }
        if let Some(l) = Look::parse(&n.look) {
            p.look = l;
        }
        if let Some(wb) = WbPreset::parse(&n.wb) {
            p.wb = wb;
        }
        p.lights = f(n.highlights);
        p.darks = f(n.shadows);
        p.whites = f(n.whites);
        p.blacks = f(n.blacks);
        p.fade = f(n.fade);
        p.glow = f(n.glow);
        p.range = f(n.stated_range().unwrap_or(n.range));
        p.presat += f(n.separation) * SEPARATION_PER_STEP;
        let add = |base: [f32; 3], hue: f64, amount: f64| {
            let t = tint_offsets(f(hue), f(amount));
            [base[0] + t[0], base[1] + t[1], base[2] + t[2]]
        };
        [p.highs_red, p.highs_green, p.highs_blue] = add([p.highs_red, p.highs_green, p.highs_blue], n.highlight_hue, n.highlight_amount);
        [p.lows_red, p.lows_green, p.lows_blue] = add([p.lows_red, p.lows_green, p.lows_blue], n.shadow_hue, n.shadow_amount);
        [p.mids_red, p.mids_green, p.mids_blue] = add([p.mids_red, p.mids_green, p.mids_blue], n.mid_hue, n.mid_amount);
        p.highs_range = f(n.highlight_reach);
        p.lows_range = f(n.shadow_reach);
        p.soft_highs = f(n.highlight_rolloff);
        p.soft_lows = f(n.shadow_rolloff);
    }
    let measured = n.measured.and_then(|m| {
        let m = measurement_of(&m, channels);
        Some((m.analysis(picked)?, m.balance))
    });
    let (analysis, balance) = match measured {
        Some((a, balance)) => (a, Some(balance)),
        None => (Analysis::from_base(picked.unwrap_or_else(|| channels.read(preset.base_linear().map(f64::from))), p.film_gamma), None),
    };
    if open {
        if tone_stated(n).is_none() {
            p.tone = preset.open_tone();
        }
        if n.stated_range().is_none() {
            p.range = automatic_range(n, &analysis) as f32;
        }
    }
    if let Some(balance) = balance {
        // (a picked gray point states what is neutral: the scene-average balance, which acts
        // on the mid-tones after the white balance, would tint it again. One that can't be made
        // gray, on the film base for one, is ignored by the converter, and the balance stays. Whether it can depends on
        // the range, so this comes after it)
        p.balance = if gray_used(n, &analysis, &p, channels) { [1.0; 3] } else { balance };
    }
    (p, analysis)
}

/// The tone profile chosen in Advanced; `None`: the preset's.
fn tone_stated(n: &Negative) -> Option<Tone> {
    if n.advanced { Tone::parse(&n.tone) } else { None }
}

/// The tone profile the preset of `s` brings to the conversion of `s`'s process.
pub fn preset_tone(s: &DevelopSettings) -> Tone {
    let preset = preset_of(&s.negative);
    if carries(s) { preset.open_tone() } else { preset.tone }
}

/// Film-model pre-saturation units one step of the Color Separation slider (-50..50) adds to the
/// preset's own: the slider's range reaches 2 either way (4 in total) on the model's 1..5 scale. The
/// model clamps the sum to 1..5, so a preset near one end stops changing there.
pub const SEPARATION_PER_STEP: f32 = 0.04;

/// The film model's red, green and blue balance offsets (each -50..50, positive is more of that
/// channel) for a toning of `hue` degrees (0 red, 120 green, 240 blue) and `amount` (0..100).
/// The offsets are the hue's pure colour minus its channel mean, scaled so that full amount moves
/// the dominant channel by up to 50: they sum to zero, so toning shifts colour and leaves brightness
/// alone. Amount 0 returns zeros. The offsets are added to the preset's toning and the film model
/// clamps each channel of the sum to -50..50, so on a strongly toned preset the sum can lose part of
/// them.
pub fn tint_offsets(hue: f32, amount: f32) -> [f32; 3] {
    let h = if hue.is_finite() { hue.rem_euclid(360.0) / 60.0 } else { 0.0 };
    // the pure colour of the hue: a piecewise-linear hexagon ramp per channel
    let ch = |shift: f32| (((h + shift).rem_euclid(6.0) - 3.0).abs() - 1.0).clamp(0.0, 1.0);
    let c = [ch(0.0), ch(4.0), ch(2.0)];
    let mean = (c[0] + c[1] + c[2]) / 3.0;
    let k = if amount.is_finite() { amount.clamp(0.0, 100.0) / 100.0 * 50.0 * 1.5 } else { 0.0 };
    c.map(|v| (v - mean) * k)
}

/// Whether the converter uses the picked gray point of `n` (Advanced) to make that colour gray: it
/// can't for a sample that levels to black in a channel.
fn gray_used(n: &Negative, a: &Analysis, p: &Params, channels: Channels) -> bool {
    n.advanced && n.gray.is_some_and(|g| Converter::new(a, p, Encoding::Linear, Some(channels.read(g))).neutral_used())
}

/// Whether the picked gray point of `s` replaces the measured balance in its conversion: it is used (Advanced, and it
/// can be made gray), whatever kind of scan the photo is.
pub fn gray_overrides_balance(s: &DevelopSettings) -> bool {
    let n = &s.negative.sanitized();
    [false, true].into_iter().all(|raw| {
        let channels = Channels::of(s, raw);
        let (p, a) = params_for(n, carries(s), channels);
        gray_used(n, &a, &p, channels)
    })
}

fn measurement_of(m: &NegativeMeasurement, channels: Channels) -> Measurement {
    Measurement { base: channels.read(m.base), black: channels.read(m.black), white: channels.read(m.white), balance: f32x3(m.balance) }
}

/// The Dynamic Range the settings of a photo converted with `s` stand for, in stops: the one that was set, else the
/// automatic one of its process (from the measurement since [`CARRIED_FROM`], to a hundredth of a stop as the panel
/// shows it; 3 before). `raw`: the photo is a raw ([`SourceInfo::raw`]).
pub fn dynamic_range(s: &DevelopSettings, raw: bool) -> f64 {
    let n = &s.negative.sanitized();
    n.stated_range().unwrap_or_else(|| {
        if carries(s) { automatic_range(n, &params_for(n, false, Channels::of(s, raw)).1) } else { f64::from(film::DISPLAY_STOPS) }
    })
}

/// The stops of light by which the Dynamic Range `s` renders with puts the middle of the film's density range below
/// where [`film::SCENE_STOPS`] puts it; 0 for a range no longer than that. White stays white over any range, so a
/// longer one darkens everything under it.
pub(crate) fn range_lift(s: &DevelopSettings, raw: bool) -> f64 {
    // (half way up a range of `r` stops, `(2^(r/2) − 1) / (2^r − 1)` of white)
    let middle = |r: f64| 1.0 / ((r / 2.0).exp2() + 1.0);
    let [ordinary, longest] = [film::SCENE_STOPS, film::AUTOMATIC_STOPS[1]].map(f64::from);
    (middle(ordinary) / middle(dynamic_range(s, raw).clamp(ordinary, longest))).log2()
}

/// The automatic Dynamic Range of `n` with the levels `a`, to a hundredth of a stop, so that the number a user reads
/// off the slider and sets again renders the same.
fn automatic_range(n: &Negative, a: &Analysis) -> f64 {
    (f64::from(a.automatic_range(preset_of(n).gamma[film::GREEN])) * 100.0).round() / 100.0
}

/// The converter of `n`, for linear sRGB samples, as the processes before [`CARRIED_FROM`] convert.
pub fn converter(n: &Negative) -> Converter {
    let n = &n.sanitized();
    converter_with(n, params(n), Channels::Srgb)
}

fn converter_with(n: &Negative, (p, a): (Params, Analysis), channels: Channels) -> Converter {
    let neutral = if n.advanced { n.gray.map(|g| channels.read(g)) } else { None };
    Converter::new(&a, &p, Encoding::Linear, neutral)
}

/// The converter `s` renders with, for samples in `channels`.
fn rendering_converter(s: &DevelopSettings, channels: Channels) -> Converter {
    let n = &s.negative.sanitized();
    let c = converter_with(n, params_for(n, carries(s), channels), channels);
    if carries(s) { c.with_headroom() } else { c }
}

/// The conversion of `s` one pixel at a time, for stages that read only some of the source's
/// pixels.
pub struct Pixels {
    converter: Converter,
    tables: Box<Tables>,
    into: [[f32; 3]; 3],
    back: [[f32; 3]; 3],
}

impl Pixels {
    /// `None` when the settings convert no negative.
    pub fn of(s: &DevelopSettings, info: &SourceInfo) -> Option<Pixels> {
        if !enabled(s) {
            return None;
        }
        let channels = Channels::of(s, info.raw);
        let converter = rendering_converter(s, channels);
        let mut tables = Box::new(Tables::blank());
        converter.tables(&mut tables);
        Some(Pixels { converter, tables, into: channels.of_rec2020().to_f32(), back: channels.to_rec2020().to_f32() })
    }

    /// `px` (linear Rec.2020, a plain scan) as a positive.
    pub fn convert(&self, px: [f32; 3]) -> [f32; 3] {
        let mul = |m: &[[f32; 3]; 3], v: [f32; 3]| m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2]);
        let scan = mul(&self.into, px).map(unit);
        mul(&self.back, self.converter.convert_with(&self.tables, scan))
    }

    /// [`Pixels::convert`] on a whole row, [`LANES`] pixels at a time.
    pub fn convert_row(&self, row: &mut [[f32; 3]]) {
        let mut v = [[0.0f32; LANES]; 3];
        for run in row.chunks_mut(LANES) {
            for (i, px) in run.iter().enumerate() {
                for (lane, m) in v.iter_mut().zip(&self.into) {
                    lane[i] = unit(m[0] * px[0] + m[1] * px[1] + m[2] * px[2]);
                }
            }
            self.converter.convert_lanes(&self.tables, &mut v, run.len());
            for (i, px) in run.iter_mut().enumerate() {
                let p = [v[0][i], v[1][i], v[2][i]];
                *px = self.back.map(|m| m[0] * p[0] + m[1] * p[1] + m[2] * p[2]);
            }
        }
    }
}

/// Converts `img` (linear Rec.2020, a plain scan of a source `info`) in place when the settings convert a negative.
pub fn apply(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings) {
    apply_in(img, info, s, None);
}

/// [`apply`] for `img` as the output of `frame`: the blank canvas a lens or perspective warp leaves
/// around the photo is not film, so it stays as the warp made it. Coverage comes from the warp's
/// geometry, as in `local_tone::apply`, not from the pixel values.
pub fn apply_in(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings, frame: Option<&Frame>) {
    if !enabled(s) {
        return;
    }
    crate::timed("negative", || {
        let Some(pixels) = Pixels::of(s, info) else { return };
        let (w, h) = (img.width, img.height);
        let cover = frame.and_then(|f| f.warp.as_ref().map(|wp| (wp, f.out_to_oriented(w, h))));
        par_rows(&mut img.data, w, |y, row| {
            let Some((wp, o2t)) = &cover else { return pixels.convert_row(row) };
            for (x, px) in row.iter_mut().enumerate() {
                if wp.covers(o2t, x, y) {
                    *px = pixels.convert(*px);
                }
            }
        });
    });
}

/// The conversion of one source pixel (linear Rec.2020) to the positive the pipeline sees, for a
/// few samples (a picker): the identity while the settings convert no negative.
pub fn pixel_converter(s: &DevelopSettings, info: &SourceInfo) -> impl Fn([f32; 3]) -> [f32; 3] + use<> {
    let pixels = Pixels::of(s, info);
    move |px| pixels.as_ref().map_or(px, |p| p.convert(px))
}

/// `src` as the rest of the pipeline sees it: converted to a positive when the settings convert a
/// negative. For the automatic adjustments (Auto, auto white balance and its selector, the B&W
/// mix), which measure the source directly.
pub fn positive<'a>(src: &'a Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> std::borrow::Cow<'a, Rgb32f> {
    if !enabled(s) {
        return std::borrow::Cow::Borrowed(src);
    }
    let mut img = src.clone();
    apply(&mut img, info, s);
    std::borrow::Cow::Owned(img)
}

/// The colour of one source pixel (linear Rec.2020) in `channels`, clamped to 0..1 as [`apply`] reads it. The
/// picker stores [`scan_colour_mean`] of a neighbourhood, built from this.
fn scan_colour(rec2020: [f32; 3], channels: Channels) -> [f64; 3] {
    channels.of_rec2020().apply(rec2020.map(f64::from)).map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 })
}

/// The picker's colour for a neighbourhood of source pixels (linear Rec.2020): each pixel is taken
/// to `channels` and clamped to 0..1 as [`apply`] does before it converts, then the colours are
/// averaged. Clamping the average instead would store a colour no rendered pixel has.
pub fn scan_colour_mean(pixels: &[[f32; 3]], channels: Channels) -> [f64; 3] {
    let mut acc = [0.0f64; 3];
    for px in pixels {
        let c = scan_colour(*px, channels);
        for i in 0..3 {
            acc[i] += c[i];
        }
    }
    channels.store(acc.map(|v| v / pixels.len().max(1) as f64))
}

/// The scan's pixels in linear sRGB, 0..1, whatever the scan is, for [`lightcraft_film::find_frame`].
pub fn scan_values(src: &Rgb32f) -> Vec<[f32; 3]> {
    let m = Channels::Srgb.of_rec2020().to_f32();
    src.data.iter().map(|v| m.map(|r| unit(r[0] * v[0] + r[1] * v[1] + r[2] * v[2]))).collect()
}

/// Whether a measurement of a photo with settings `s` leaves out what the scan shows beside the film: since
/// [`CARRIED_FROM`].
pub fn leaves_out_holder(s: &DevelopSettings) -> bool {
    carries(s)
}

/// Measures `src` (linear Rec.2020: the area to measure, which the caller has cut from the scan, as the oriented
/// scan cropped to the photo's crop) as a negative for a photo with settings `s`, leaving `border` (a fraction of
/// each edge) out. `neutral` brings each channel's median to the common one (a grey scene
/// average); off, the scene keeps its own colour ([`Negative::measure_neutral`]). `raw`: the photo is a raw
/// ([`SourceInfo::raw`]).
///
/// `border` is 0 to 0.45 (the film model's limit); anything else, including not a number, is an
/// error.
pub fn measure(src: &Rgb32f, s: &DevelopSettings, raw: bool, border: f64, neutral: bool) -> Result<NegativeMeasurement, String> {
    let mut roll = RollMeasure::new(Channels::of(s, raw), neutral);
    roll.add_photo(src, s, border)?;
    roll.finish()
}

/// The blocks the measurement of a `w × h` scan reads: the scan inside `border` of each edge (a fraction of it, cut
/// in whole pixels), in blocks all of one size, `step` pixels square (or the whole side, when that is shorter), the
/// smallest `step` with no more than `max_samples` blocks. What is left of a side after its whole blocks, less than
/// one block, is left out evenly at both ends, so every block counts as many pixels as the next. A scan of no more
/// pixels than `max_samples` is read pixel by pixel (`step` 1). The grid has no border of its own, so the film
/// measurement keeps every block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeasureGrid {
    xs: std::ops::Range<usize>,
    ys: std::ops::Range<usize>,
    bw: usize,
    bh: usize,
}

impl MeasureGrid {
    /// The grid of a `w × h` scan, or `None` when `border` (0 to 0.45, else none) leaves no pixels.
    pub fn new(w: usize, h: usize, border: f64, max_samples: usize) -> Option<Self> {
        let border = if border.is_finite() { (border as f32).clamp(0.0, 0.45) } else { 0.0 };
        let (bx, by) = ((w as f32 * border) as usize, (h as f32 * border) as usize);
        let (xs, ys) = (bx..w.saturating_sub(bx), by..h.saturating_sub(by));
        Self::of(xs, ys, max_samples)
    }

    /// The grid of the scan's columns `xs` and rows `ys`, or `None` when there are none.
    fn of(xs: std::ops::Range<usize>, ys: std::ops::Range<usize>, max_samples: usize) -> Option<Self> {
        if xs.is_empty() || ys.is_empty() {
            return None;
        }
        let max = max_samples.max(1);
        let blocks = |len: usize, step: usize| (len / step.min(len)).max(1);
        let fits = |step: usize| blocks(xs.len(), step).saturating_mul(blocks(ys.len(), step)) <= max;
        let mut step = (((xs.len() as f64 * ys.len() as f64) / max as f64).sqrt().ceil() as usize).max(1);
        while !fits(step) {
            step += 1;
        }
        while step > 1 && fits(step - 1) {
            step -= 1;
        }
        let whole = |inside: std::ops::Range<usize>| {
            let size = step.min(inside.len());
            let used = blocks(inside.len(), step) * size;
            let start = inside.start + (inside.len() - used) / 2;
            (start..start + used, size)
        };
        let ((xs, bw), (ys, bh)) = (whole(xs), whole(ys));
        Some(Self { xs, ys, bw, bh })
    }

    /// The number of blocks across and down.
    pub fn size(&self) -> (usize, usize) {
        (self.xs.len() / self.bw, self.ys.len() / self.bh)
    }

    /// The scan's columns that block column `i` reads.
    pub fn cols(&self, i: usize) -> std::ops::Range<usize> {
        Self::block(&self.xs, i, self.bw)
    }

    /// The scan's rows that block row `j` reads.
    pub fn rows(&self, j: usize) -> std::ops::Range<usize> {
        Self::block(&self.ys, j, self.bh)
    }

    fn block(inside: &std::ops::Range<usize>, i: usize, size: usize) -> std::ops::Range<usize> {
        let start = inside.start.saturating_add(i.saturating_mul(size)).min(inside.end);
        start..start.saturating_add(size).min(inside.end)
    }
}

/// The most blocks a scan is reduced to for [`lightcraft_film::film_window`]: about 320 on the long side.
const WINDOW_CELLS: usize = 70_000;

/// The frames of a roll, each as [`measure`] measured it and the channels it was measured in, with the roll's color:
/// each keeps its own levels, and a black or white point whose color is far from the roll's is brought near it
/// ([`lightcraft_film::RollColor`]). A mid-tone balance is the roll's too, the median of the frames'. Frames of
/// different channels came from different devices, so each kind has a color of its own. `false`: too few frames of its
/// kind to tell the roll's color, so the frame is as it was measured.
pub fn with_roll_color(frames: &[(Channels, NegativeMeasurement)]) -> Vec<(NegativeMeasurement, bool)> {
    let of = |channels: Channels| {
        let roll: Vec<_> = frames.iter().filter(|(c, _)| *c == channels).map(|(_, m)| m).collect();
        let color = lightcraft_film::RollColor::of(&roll.iter().map(|m| measurement_of(m, channels)).collect::<Vec<_>>())?;
        let balance = [0, 1, 2].map(|ch| {
            let mut v: Vec<f64> = roll.iter().map(|m| m.balance[ch]).collect();
            v.sort_by(f64::total_cmp);
            (v[(v.len() - 1) / 2] * v[v.len() / 2]).sqrt()
        });
        Some((color, balance))
    };
    let (srgb, rec2020) = (of(Channels::Srgb), of(Channels::Rec2020));
    let on_roll = |(channels, m): &(Channels, NegativeMeasurement)| {
        let Some((color, balance)) = (if *channels == Channels::Srgb { &srgb } else { &rec2020 }) else { return (*m, false) };
        let own = measurement_of(m, *channels);
        let next = color.on(&own);
        // (levels that stay are kept as stored, not as read back from f32)
        let store = |stored: [f64; 3], own: [f32; 3], next: [f32; 3]| if own == next { stored } else { channels.store(next.map(f64::from)) };
        let m = NegativeMeasurement {
            base: store(m.base, own.base, next.base),
            black: store(m.black, own.black, next.black),
            white: store(m.white, own.white, next.white),
            balance: *balance,
        };
        (m, true)
    };
    frames.iter().map(on_roll).collect()
}

/// The one measurement that the frames of a roll share up to the process before [`CARRIED_FROM`]: their samples pooled
/// ([`lightcraft_film::Pool`]), added one frame at a time, so the pool keeps their histogram and not the scans. The engine reads up to `read_batch()`
/// scans at once and adds them in turn.
pub struct RollMeasure {
    pool: lightcraft_film::Pool,
    options: lightcraft_film::MeasureOptions,
    channels: Channels,
}

impl RollMeasure {
    /// `neutral` is [`Negative::measure_neutral`] for the one measurement, made in `channels`.
    pub fn new(channels: Channels, neutral: bool) -> Self {
        Self { pool: lightcraft_film::Pool::new(), options: lightcraft_film::MeasureOptions { neutral, ..Default::default() }, channels }
    }

    /// Adds the samples of `src` (as [`measure`] reads it), the scan of a photo with settings `s`, inside `border` of each of
    /// its edges: 0 to 0.45, else an error. Since [`CARRIED_FROM`], a scan that shows the film holder or bare light inside
    /// the border is read inside the film's window instead ([`lightcraft_film::film_window`]). A border of 0 reads all of `src`.
    pub fn add_photo(&mut self, src: &Rgb32f, s: &DevelopSettings, border: f64) -> Result<(), String> {
        if leaves_out_holder(s) && border > 0.0 && border <= 0.45 {
            let (w, h) = (src.width, src.height);
            if let Some(grid) = MeasureGrid::new(w, h, 0.0, WINDOW_CELLS)
                && let (cw, ch) = grid.size()
                && let Some(window) = lightcraft_film::film_window(&self.blocks(src, &grid), cw, ch, border)
            {
                return self.add_window(src, &grid, &window);
            }
        }
        self.add(src, border)
    }

    /// Adds the samples of `src` in `window`, found in the blocks of `cells`.
    fn add_window(&mut self, src: &Rgb32f, cells: &MeasureGrid, window: &lightcraft_film::Window) -> Result<(), String> {
        let span =
            |cells: std::ops::Range<usize>, block: &dyn Fn(usize) -> std::ops::Range<usize>| block(cells.start).start..block(cells.end - 1).end;
        let (xs, ys) = (span(window.cols.clone(), &|i| cells.cols(i)), span(window.rows.clone(), &|j| cells.rows(j)));
        let grid = MeasureGrid::of(xs, ys, self.options.max_samples).ok_or("the border leaves no pixels to measure")?;
        let (sw, _) = grid.size();
        let center = |r: std::ops::Range<usize>| r.start + r.len() / 2;
        let film: Vec<[f32; 3]> = self
            .blocks(src, &grid)
            .into_iter()
            .enumerate()
            .filter(|(i, _)| {
                let (x, y) = (center(grid.cols(i % sw)), center(grid.rows(i / sw)));
                !window.is_holder((x - cells.xs.start) / cells.bw, (y - cells.ys.start) / cells.bh)
            })
            .map(|(_, v)| v)
            .collect();
        self.pool.add(&lightcraft_film::measure::Frame { pixels: &film, w: film.len(), h: 1, border: 0.0 }, &self.options)
    }

    /// Adds the samples of `src` inside `border` of each of its edges, whatever they show.
    fn add(&mut self, src: &Rgb32f, border: f64) -> Result<(), String> {
        if !border.is_finite() || !(0.0..=0.45).contains(&border) {
            return Err(format!("the border must be between 0 and 0.45 of each edge, not {border}"));
        }
        let o = &self.options;
        // Each sample is the mean of a block of the scan inside the border ([`MeasureGrid`]), in linear
        // light, before the conversion and its clamp, so grain in a dense channel averages out instead of
        // setting its white point (#6577).
        let (w, h) = (src.width, src.height);
        let grid = MeasureGrid::new(w, h, border, o.max_samples).ok_or("the border leaves no pixels to measure")?;
        let (sw, sh) = grid.size();
        let px = self.blocks(src, &grid);
        self.pool.add(&lightcraft_film::measure::Frame { pixels: &px, w: sw, h: sh, border: 0.0 }, o)
    }

    /// The means of the blocks of `grid` in the channels measured in, 0 to 1.
    fn blocks(&self, src: &Rgb32f, grid: &MeasureGrid) -> Vec<[f32; 3]> {
        use rayon::prelude::*;
        let m = self.channels.of_rec2020().to_f32();
        let w = src.width;
        let (sw, sh) = grid.size();
        (0..sh)
            .into_par_iter()
            .flat_map_iter(|y| {
                let rows = grid.rows(y);
                (0..sw).map(move |x| {
                    let cols = grid.cols(x);
                    let (mut sum, mut n) = ([0.0f64; 3], 0usize);
                    for v in rows.clone().filter_map(|r| src.data.get(r * w + cols.start..r * w + cols.end)).flatten() {
                        if v.iter().all(|c| c.is_finite()) {
                            (0..3).for_each(|c| sum[c] += f64::from(v[c]));
                            n += 1;
                        }
                    }
                    let v = sum.map(|s| (s / n.max(1) as f64) as f32);
                    m.map(|r| unit(r[0] * v[0] + r[1] * v[1] + r[2] * v[2]))
                })
            })
            .collect()
    }

    /// The one measurement of the frames added.
    pub fn finish(&self) -> Result<NegativeMeasurement, String> {
        let m = self.pool.finish(&self.options)?;
        let d = |v: [f32; 3]| self.channels.store(v.map(f64::from));
        Ok(NegativeMeasurement { base: d(m.base), black: d(m.black), white: d(m.white), balance: m.balance.map(f64::from) })
    }
}

/// A scan pixel (linear Rec.2020) whose channels sit at `u` between the default conversion's
/// black (0, the film base) and white (1), for tests of the stages that read the converted photo.
#[cfg(test)]
pub(crate) fn scan_of(u: [f32; 3]) -> [f32; 3] {
    let preset = preset_of(&Negative::default());
    let (base, gamma) = (preset.base_linear(), preset.scan_gamma());
    let srgb = [0, 1, 2].map(|ch| base[ch] * (-u[ch] * lightcraft_film::RANGE_STOPS * gamma[ch]).exp2());
    Channels::Srgb.to_rec2020().to_f32().map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_film::{RANGE_STOPS, film};

    // The conversion of a scan that is not a raw.
    fn apply(img: &mut Rgb32f, s: &DevelopSettings) {
        super::apply(img, &SourceInfo::default(), s);
    }
    fn positive<'a>(src: &'a Rgb32f, s: &DevelopSettings) -> std::borrow::Cow<'a, Rgb32f> {
        super::positive(src, &SourceInfo::default(), s)
    }
    fn pixel_converter(s: &DevelopSettings) -> impl Fn([f32; 3]) -> [f32; 3] + use<> {
        super::pixel_converter(s, &SourceInfo::default())
    }
    fn measure(src: &Rgb32f, border: f64, neutral: bool) -> Result<NegativeMeasurement, String> {
        super::measure(src, &DevelopSettings::default(), false, border, neutral)
    }
    fn dynamic_range(s: &DevelopSettings) -> f64 {
        super::dynamic_range(s, false)
    }
    fn scan_colour(px: [f32; 3]) -> [f64; 3] {
        super::scan_colour(px, Channels::Srgb)
    }
    fn to_rec2020() -> Mat3 {
        Channels::Srgb.to_rec2020()
    }

    const BASE: [f32; 3] = [0.6, 0.35, 0.15];

    /// A negative of a grey ramp (left dark, right bright), in linear Rec.2020, with a border of
    /// unexposed film.
    fn scan(w: usize, h: usize) -> Rgb32f {
        let back = to_rec2020().to_f32();
        let mut img = Rgb32f::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let inside = x >= w / 10 && x < w - w / 10 && y >= h / 10 && y < h - h / 10;
                let s = x as f32 / (w - 1) as f32;
                let e = (s * RANGE_STOPS).exp2();
                let srgb = if inside { [0, 1, 2].map(|ch| film::transmittance(e, BASE[ch])) } else { BASE };
                img.data[y * w + x] = back.map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2]);
            }
        }
        img
    }

    /// What `earlier_processes_convert_as_they_did` expects: Standard, then Portra 400 edited.
    const PINNED_A: [[f32; 3]; 5] = [
        [0.0031889002, 0.0033492416, 0.00349676],
        [0.09207726, 0.10159425, 0.11098391],
        [0.3550675, 0.39731786, 0.43850172],
        [0.84584093, 0.9227565, 0.98761964],
        [1.0, 1.0, 1.0],
    ];
    const PINNED_B: [[f32; 3]; 5] = [
        [7.6458906e-5, 0.00021351558, 2.0436526e-5],
        [0.05200165, 0.06206683, 0.05641032],
        [0.33608925, 0.39858562, 0.3667024],
        [0.9982356, 0.9995371, 0.9635153],
        [0.99824756, 0.99954027, 0.9637641],
    ];

    fn advanced() -> Negative {
        Negative { enabled: true, advanced: true, ..Negative::default() }
    }

    /// The positive of the scan colour that `u` (0 dark .. 1 bright exposure) gives each channel.
    fn positive_of(n: &Negative, u: [f32; 3]) -> [f32; 3] {
        converter(n).convert(scan_of(u))
    }

    #[test]
    fn a_tint_hue_raises_its_channel_over_the_others_and_zero_amount_changes_nothing() {
        let red = tint_offsets(0.0, 100.0);
        assert!(red[0] > 0.0 && red[0] > red[1] && red[0] > red[2], "{red:?}");
        let blue = tint_offsets(240.0, 60.0);
        assert!(blue[2] > blue[0] && blue[2] > blue[1], "{blue:?}");
        let yellow = tint_offsets(60.0, 100.0);
        assert!(yellow[0] > 0.0 && yellow[1] > 0.0 && yellow[2] < 0.0, "{yellow:?}");
        assert!(tint_offsets(360.0, 100.0).iter().zip(red).all(|(a, b)| (a - b).abs() < 1e-4), "360 degrees is red again");
        assert_eq!(tint_offsets(200.0, 0.0), [0.0; 3]);
        for h in [0.0, 45.0, 130.0, 275.0, 359.0] {
            let o = tint_offsets(h, 100.0);
            assert!(o.iter().all(|v| v.abs() <= 50.0 + 1e-3) && o.iter().sum::<f32>().abs() < 1e-3, "{h}: {o:?}");
        }
        assert_eq!(tint_offsets(f32::NAN, f32::NAN), [0.0; 3]);
    }

    #[test]
    fn the_new_controls_at_their_defaults_leave_the_film_parameters_as_the_preset_gives_them() {
        let preset_only = preset_of(&Negative::default()).params(&lightcraft_film::Sliders::default());
        assert_eq!(params(&advanced()).0, preset_only);
        for name in ["Portra 400", "Ektar 100", "Monochrome"] {
            let n = Negative { preset: name.into(), ..advanced() };
            assert_eq!(params(&n).0, preset_of(&n).params(&lightcraft_film::Sliders::default()), "{name}");
        }
    }

    #[test]
    fn simple_ignores_the_new_controls() {
        let n = Negative { highlight_amount: 80.0, shadow_rolloff: 90.0, separation: 40.0, mid_amount: 50.0, advanced: false, ..advanced() };
        assert_eq!(params(&n).0, params(&Negative { advanced: false, ..advanced() }).0);
    }

    #[test]
    fn a_warm_highlight_tint_warms_the_highlights_and_leaves_the_shadows_nearly_alone() {
        let plain = advanced();
        let warm = Negative { highlight_hue: 30.0, highlight_amount: 100.0, ..plain.clone() };
        let (bright, dark) = ([0.95; 3], [0.05; 3]);
        let tilt = |n: &Negative, u| {
            let c = positive_of(n, u);
            c[0] - c[2]
        };
        let (hi_gain, lo_gain) = (tilt(&warm, bright) - tilt(&plain, bright), tilt(&warm, dark) - tilt(&plain, dark));
        assert!(hi_gain > 0.03, "highlights get redder than blue: {hi_gain}");
        assert!(lo_gain.abs() < hi_gain / 4.0, "shadows stay: {lo_gain} against {hi_gain}");
    }

    #[test]
    fn a_cool_shadow_tint_moves_the_shadows_and_reach_widens_it() {
        let plain = advanced();
        let blue = |reach| Negative { shadow_hue: 240.0, shadow_amount: 100.0, shadow_reach: reach, ..plain.clone() };
        let gain = |n: &Negative, u: f32| {
            let (a, b) = (positive_of(n, [u; 3]), positive_of(&plain, [u; 3]));
            (a[2] - a[0]) - (b[2] - b[0])
        };
        assert!(gain(&blue(30.0), 0.05) > 0.02, "{}", gain(&blue(30.0), 0.05));
        assert!(gain(&blue(100.0), 0.5) > gain(&blue(30.0), 0.5), "a wider reach tones the mid-tones more");
    }

    #[test]
    fn a_mid_tone_tint_moves_the_mid_tones() {
        let plain = advanced();
        let green = Negative { mid_hue: 120.0, mid_amount: 100.0, ..plain.clone() };
        let (a, b) = (positive_of(&green, [0.5; 3]), positive_of(&plain, [0.5; 3]));
        assert!(a[1] - a[0].max(a[2]) > b[1] - b[0].max(b[2]) + 0.02, "{a:?} {b:?}");
    }

    #[test]
    fn a_mid_tone_tint_colours_a_monochrome_conversion() {
        let plain = Negative { preset: "Monochrome".into(), ..advanced() };
        let at = |n: &Negative| positive_of(n, [0.5; 3]);
        let grey = at(&plain);
        assert!(grey[0] == grey[1] && grey[1] == grey[2], "{grey:?}");
        let tinted = |hue: f64| at(&Negative { mid_hue: hue, mid_amount: 100.0, ..plain.clone() });
        let (red, green, blue) = (tinted(0.0), tinted(120.0), tinted(240.0));
        assert!(red[0] > red[1] && red[0] > red[2], "{red:?}");
        assert!(green[1] > green[0] && green[1] > green[2], "{green:?}");
        assert!(blue[2] > blue[0] && blue[2] > blue[1], "{blue:?}");
    }

    #[test]
    fn roll_offs_flatten_the_curve_into_black_and_into_white() {
        let plain = advanced();
        let soft_lows = Negative { shadow_rolloff: 100.0, ..plain.clone() };
        let soft_highs = Negative { highlight_rolloff: 100.0, ..plain.clone() };
        let y = |n: &Negative, u: f32| positive_of(n, [u; 3])[1];
        assert!(y(&soft_lows, 0.1) < y(&plain, 0.1) && y(&soft_lows, 0.6) == y(&plain, 0.6), "{} {}", y(&soft_lows, 0.1), y(&plain, 0.1));
        assert!(y(&soft_highs, 0.9) > y(&plain, 0.9) && y(&soft_highs, 0.1) == y(&plain, 0.1), "{} {}", y(&soft_highs, 0.9), y(&plain, 0.9));
    }

    #[test]
    fn more_separation_means_more_chroma() {
        let chroma = |sep: f64| {
            let c = positive_of(&Negative { separation: sep, ..advanced() }, [0.35, 0.5, 0.65]);
            c.iter().cloned().fold(f32::MIN, f32::max) - c.iter().cloned().fold(f32::MAX, f32::min)
        };
        assert!(chroma(40.0) > chroma(0.0) && chroma(0.0) > chroma(-40.0), "{} {} {}", chroma(-40.0), chroma(0.0), chroma(40.0));
    }

    /// Two tones the conversion puts above white, and what the Edit panel makes of them.
    #[test]
    fn exposure_and_highlights_bring_back_tones_above_white() {
        // (over dark tones: Highlights works by the frame's range)
        let bright = |x| if x < 32 { 1.05 } else { 1.15 };
        let src = Rgb32f::from_fn(64, 64, |x, y| scan_of([if y < 32 { x as f32 / 80.0 } else { bright(x) }; 3]));
        let gap = |process: Process, edit: &dyn Fn(&mut DevelopSettings)| {
            let mut s = DevelopSettings { process: process.version(), ..Default::default() };
            s.negative.enabled = true;
            edit(&mut s);
            let img = crate::render(&src, &crate::SourceInfo::default(), &s, &crate::RenderRequest::fit(64, 64)).image;
            i32::from(img.get(56, 56)[1]) - i32::from(img.get(8, 56)[1])
        };
        let edits: [(&str, &dyn Fn(&mut DevelopSettings)); 2] =
            [("Exposure", &|s| s.light.exposure = -2.0), ("Highlights", &|s| s.light.highlights = -100.0)];
        for (name, edit) in edits {
            assert!(gap(Process::V48, edit) <= 1, "{name}: V48 clips both to one tone");
            assert!(gap(CARRIED_FROM, edit) > 1, "{name}: {}", gap(CARRIED_FROM, edit));
        }
    }

    /// A raw scan of a gray negative, on each kind of raw tone, renders as the same scan in a TIFF does: the positive has
    /// the film's tone, and the sliders act on it.
    #[test]
    fn a_raw_scans_positive_takes_no_raw_tone_curve() {
        let src = Rgb32f::from_fn(64, 16, |x, _| [0.6 * (-(x as f32) / 64.0 * 3.6).exp2(); 3]);
        let edits: [(&str, &dyn Fn(&mut DevelopSettings)); 4] = [
            ("no edit", &|_| ()),
            ("Exposure", &|s| s.light.exposure = 1.0),
            ("Light", &|s| (s.light.contrast, s.light.whites, s.light.blacks) = (40.0, 30.0, -30.0)),
            ("HDR", &|s| s.hdr.enabled = true),
        ];
        let tone = crate::tone::default_raw_camera_tone();
        let raws = [
            SourceInfo { raw: true, ..Default::default() },
            SourceInfo { raw: true, camera_tone: tone, ..Default::default() },
            SourceInfo { raw: true, camera_tone: tone, camera_tone_rgb: true, ..Default::default() },
            SourceInfo { raw: true, default_tone: Some(0.0), ..Default::default() },
        ];
        for (name, edit) in edits {
            for (i, info) in raws.iter().enumerate() {
                let furthest = |process: Process| {
                    let mut s = DevelopSettings { process: process.version(), ..Default::default() };
                    let measured = Some(super::measure(&src, &s, true, 0.0, false).unwrap());
                    s.negative = Negative { enabled: true, measured, ..Default::default() };
                    edit(&mut s);
                    let req = crate::RenderRequest { depth: crate::OutputDepth::F32Hdr, ..crate::RenderRequest::fit(64, 16) };
                    let render = |info: &SourceInfo| match crate::render(&src, info, &s, &req).deep.unwrap().samples {
                        crate::DeepSamples::F32(v) => v,
                        _ => panic!("a float render"),
                    };
                    render(info).iter().zip(render(&SourceInfo::default())).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max)
                };
                assert!(furthest(CARRIED_FROM) < 1e-3, "{name}, raw {i}: {}", furthest(CARRIED_FROM));
                assert!(furthest(Process::V48) > 0.02, "{name}, raw {i}: earlier processes keep the curve");
            }
        }
    }

    /// A scan with each layer's own ramp, whose orange has a blue below 0 in sRGB: down the frame blue gets denser, across
    /// it red and green.
    fn orange_ramp() -> Rgb32f {
        let base = [0.6, 0.2, 0.012];
        Rgb32f::from_fn(64, 64, |x, y| {
            let (across, down) = (x as f32 / 63.0, y as f32 / 63.0);
            [base[0] * (-across).exp2(), base[1] * (-across).exp2(), base[2] * (-3.0 * down).exp2()]
        })
    }

    /// The orange of a raw scan whose blue is below 0 in sRGB: the blue layer still has its tones, measured, picked and
    /// converted in the same channels.
    #[test]
    fn a_raw_scans_orange_outside_srgb_keeps_its_blue_layer() {
        let src = orange_ramp();
        assert!(scan_values(&src).iter().all(|v| v[2] == 0.0), "no blue in sRGB");
        assert!(measure(&src, 0.0, false).is_err(), "so nothing to measure there");
        let raw = SourceInfo { raw: true, ..Default::default() };
        let mut s = DevelopSettings::default();
        let channels = Channels::of(&s, true);
        s.negative = Negative { enabled: true, measured: Some(super::measure(&src, &s, true, 0.0, false).unwrap()), ..Default::default() };
        let convert = |s: &DevelopSettings| super::positive(&src, &raw, s).into_owned();
        let image = convert(&s);
        for x in [4, 32, 60] {
            for y in 8..56 {
                let (above, here) = (image.get(x, y)[2], image.get(x, y + 1)[2]);
                assert!(here > above, "blue at {x}, {y}: {above} then {here}");
            }
        }
        // the base picked in the corner and the gray point picked half way are what the conversion reads
        let pick = |x: usize, y: usize| Some(scan_colour_mean(&[src.get(x, y)], channels));
        s.negative = Negative { advanced: true, base: pick(0, 0), gray: pick(32, 24), ..s.negative };
        let image = convert(&s);
        assert!(image.get(0, 0).iter().all(|v| v.abs() < 1e-3), "{:?}", image.get(0, 0));
        let [r, g, b] = image.get(32, 24);
        assert!(r > 0.01 && (r - g).abs() < 0.02 * r && (r - b).abs() < 0.02 * r, "{:?}", [r, g, b]);
    }

    /// When the same pixels are rendered as another kind of source, a cached render is the fresh one, whichever came first.
    #[test]
    fn a_cached_positive_is_not_reused_in_other_channels() {
        use crate::{RenderRequest, StageCache, render, render_cached};
        // (Dehaze and Highlights measure the whole positive, which caches outside the `StageCache` keep by the pixels:
        // each render that has to be fresh gets a source of its own, one value of it changed out of sight)
        let mut nudge = 0.0;
        let mut scan = || {
            nudge += 1e-5;
            let mut src = orange_ramp();
            src.data[0][0] *= 1.0 + nudge;
            std::sync::Arc::new(src)
        };
        let edits: [(&str, &dyn Fn(&mut DevelopSettings)); 3] =
            [("no edit", &|_| ()), ("Dehaze", &|s| s.effects.dehaze = 40.0), ("Highlights", &|s| s.light.highlights = -60.0)];
        let req = RenderRequest::fit(64, 64);
        for (name, edit) in edits {
            let mut s = DevelopSettings::default();
            s.negative.enabled = true;
            edit(&mut s);
            for raw in [false, true] {
                let [before, info] = [!raw, raw].map(|raw| SourceInfo { raw, ..Default::default() });
                let (src, cache) = (scan(), StageCache::default());
                let first = render_cached(&src, &before, &s, &req, &cache).image;
                let cached = render_cached(&src, &info, &s, &req, &cache).image;
                assert!(cached != first, "{name}, raw {raw}: the channels show");
                assert!(cached == render(&scan(), &info, &s, &req).image, "{name}, raw {raw}");
            }
        }
    }

    /// The range is worked out from the measurement until one is set, and the number the panel then shows renders the
    /// same when it is set. Before [`CARRIED_FROM`] it is 3 whatever was measured.
    #[test]
    fn the_dynamic_range_is_automatic_until_one_is_set() {
        let scan = scan(200, 100);
        let negative = Negative { measured: Some(measure(&scan, 0.15, false).unwrap()), ..advanced() };
        let mut s = DevelopSettings { negative, ..Default::default() };
        let render = |s: &DevelopSettings| {
            let mut img = scan.clone();
            apply(&mut img, s);
            img
        };
        let automatic = dynamic_range(&s);
        assert!(automatic > 3.5 && automatic < 7.0, "{automatic}");
        let image = render(&s);
        lightcraft_develop::controls::set(&mut s, lightcraft_develop::controls::RANGE, automatic);
        assert_eq!(render(&s), image);
        lightcraft_develop::controls::set(&mut s, lightcraft_develop::controls::RANGE, 3.0);
        assert_eq!(dynamic_range(&s), 3.0);
        let three = render(&s);
        assert!(three.data[100 * 50 + 100][1] > image.data[100 * 50 + 100][1], "fewer stops: brighter mid-tones");
        // Simple leaves it alone
        s.negative.advanced = false;
        assert_eq!((dynamic_range(&s), render(&s)), (automatic, image));
        // an older process
        s.process = Process::V48.version();
        assert_eq!(dynamic_range(&s), 3.0);
        let old = render(&s);
        s.negative.advanced = true;
        assert_eq!(render(&s), old, "3 set and 3 by default are one number there");
    }

    /// Standard has another tone profile since [`CARRIED_FROM`]; a profile chosen in Advanced, and a film stock's own,
    /// are the same in every process.
    #[test]
    fn only_standards_own_tone_profile_depends_on_the_process() {
        let tone = |process: Process, preset: &str, tone: &str| {
            let negative = Negative { preset: preset.into(), tone: tone.into(), range: 5.0, ..advanced() };
            let mut img = scan(100, 40);
            apply(&mut img, &DevelopSettings { process: process.version(), negative, ..Default::default() });
            // (a mid-tone: nothing above white is kept there)
            img.data[100 * 20 + 60]
        };
        let (old, new) = (Process::V48, CARRIED_FROM);
        assert_ne!(tone(old, "Standard", ""), tone(new, "Standard", ""));
        assert_eq!(tone(old, "Standard", "lab_standard"), tone(old, "Standard", ""));
        assert_eq!(tone(new, "Standard", "film"), tone(new, "Standard", ""));
        assert_eq!(tone(old, "Standard", "lab_standard"), tone(new, "Standard", "lab_standard"));
        assert_eq!(tone(old, "Portra 400", ""), tone(new, "Portra 400", ""));
    }

    /// The render of a converted ramp whose tones run past white: under white and still apart in SDR, over it in HDR,
    /// and in both the same where the roll-off has not started.
    #[test]
    fn a_converted_photo_rolls_off_into_white_in_sdr_only() {
        let src = Rgb32f::from_fn(256, 8, |x, _| scan_of([x as f32 / 220.0; 3]));
        let render = |edit: &dyn Fn(&mut DevelopSettings)| {
            let mut s = DevelopSettings::default();
            s.negative.enabled = true;
            edit(&mut s);
            let depth = if s.hdr.enabled { crate::OutputDepth::F32Hdr } else { crate::OutputDepth::F32Linear };
            let req = crate::RenderRequest { depth, ..crate::RenderRequest::fit(256, 8) };
            let deep = crate::render(&src, &crate::SourceInfo::default(), &s, &req).deep.unwrap();
            let crate::DeepSamples::F32(v) = deep.samples else { panic!("float samples") };
            (0..256).map(|x| v[(4 * 256 + x) * 3 + 1]).collect::<Vec<_>>()
        };
        let sdr = render(&|_| {});
        let hdr = render(&|s| s.hdr.enabled = true);
        let knee = crate::finish::ROLLOFF_KNEE;
        assert!(sdr.iter().all(|v| *v < 1.0));
        let bright: Vec<_> = (0..256).filter(|x| hdr[*x] > 1.0).collect();
        assert!(bright.len() > 20, "the ramp runs past white");
        assert!(bright.windows(2).all(|w| sdr[w[1]] > sdr[w[0]]), "SDR keeps them apart");
        for x in (0..256).filter(|x| sdr[*x] < 0.98 * knee) {
            assert!((sdr[x] - hdr[x]).abs() < 2e-3, "at {x}: {} {}", sdr[x], hdr[x]);
        }
        // lowering Exposure in Edit gives the tones past white as the conversion made them, half as bright
        let lower = render(&|s| s.light.exposure = -1.0);
        let x = (0..256).find(|x| hdr[*x] > 1.2).unwrap();
        assert!((lower[x] / hdr[x] - 0.5).abs() < 0.02, "{} {}", lower[x], hdr[x]);
    }

    /// Blacks below 0 on a converted photo is the operator after the tone map, as on any rendered photo from V50: the
    /// tone map must leave it out, or it would act twice.
    #[test]
    fn blacks_below_zero_is_not_in_the_tone_map_as_well() {
        for raw in [false, true] {
            let info = crate::SourceInfo { raw, ..Default::default() };
            let mut s = DevelopSettings::default();
            s.negative.enabled = true;
            let plain = [1.0, 4.0].map(|peak| crate::finish::base_tone(&s, &info, peak).apply(0.02));
            s.light.blacks = -60.0;
            assert!(crate::light_v3::applies(&s, &info));
            assert_eq!([1.0, 4.0].map(|peak| crate::finish::base_tone(&s, &info, peak).apply(0.02)), plain, "raw {raw}");
        }
    }

    /// Photos converted before [`CARRIED_FROM`] keep their look: every earlier process gives the positive that
    /// main gave when V48 was the latest, for tones from black to past white.
    #[test]
    fn earlier_processes_convert_as_they_did() {
        let scans = [0.02f32, 0.3, 0.6, 0.95, 1.3].map(|u| scan_of([0.9 * u, u, 1.05 * u]));
        let portra = Negative { preset: "Portra 400".into(), range: 5.0, exposure: 0.5, glow: 30.0, blacks: -10.0, ..advanced() };
        let cases: [(Negative, [[f32; 3]; 5]); 2] = [(Negative { enabled: true, ..Negative::default() }, PINNED_A), (portra, PINNED_B)];
        for process in Process::ALL.into_iter().filter(|p| *p < CARRIED_FROM) {
            for (negative, pinned) in &cases {
                let s = DevelopSettings { process: process.version(), negative: negative.clone(), ..Default::default() };
                let convert = pixel_converter(&s);
                for (scan, want) in scans.iter().zip(pinned) {
                    let got = convert(*scan);
                    assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 2e-5), "{process:?} {}: {got:?}, not {want:?}", negative.preset);
                }
            }
        }
    }

    /// Update to Current Process changes the positive, so nothing cached of the old one is reused.
    #[test]
    fn a_process_that_converts_another_way_has_another_cache_key() {
        let info = SourceInfo::default();
        let on = |process: Process| {
            let mut s = DevelopSettings { process: process.version(), ..Default::default() };
            s.negative.enabled = true;
            cache_key(&s, &info)
        };
        assert_ne!(on(Process::V48), on(CARRIED_FROM));
        assert_eq!(on(Process::V41), on(Process::V48));
        assert_eq!(cache_key(&DevelopSettings::default(), &info), None);
    }

    #[test]
    fn off_leaves_the_image_alone() {
        let mut img = scan(60, 40);
        let before = img.clone();
        apply(&mut img, &DevelopSettings::default());
        assert_eq!(img.data, before.data);
    }

    #[test]
    fn a_measured_negative_turns_positive_and_grey_stays_grey() {
        let (w, h) = (120, 80);
        let mut img = scan(w, h);
        let measured = measure(&img, 0.12, true).unwrap();
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        s.negative.measured = Some(measured);
        apply(&mut img, &s);
        let at = |x: usize| img.data[h / 2 * w + x];
        let (dark, bright) = (at(w / 5), at(w - w / 5));
        let luma = |c: [f32; 3]| c[0] + c[1] + c[2];
        assert!(luma(bright) > luma(dark) + 0.3, "the denser side is the brighter one now: {dark:?} {bright:?}");
        let mid = at(w / 2);
        for (a, b) in [(0, 1), (1, 2), (0, 2)] {
            assert!((mid[a] - mid[b]).abs() < 0.03, "a grey scene stays grey: {mid:?}");
        }
        assert!(img.data.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn the_border_is_the_base_and_converts_to_black() {
        let (w, h) = (60, 40);
        let mut img = scan(w, h);
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        s.negative.advanced = true;
        s.negative.base = Some(scan_colour(img.data[0]));
        apply(&mut img, &s);
        assert!(img.data[0].iter().all(|v| v.abs() < 1e-3), "{:?}", img.data[0]);
        // The same base ignored by the Simple panel: the preset's base is not this scan's.
        let mut simple = scan(w, h);
        s.negative.advanced = false;
        apply(&mut simple, &s);
        let gap = simple.data.iter().flatten().zip(img.data.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(gap > 1e-4, "{:?} {:?}", simple.data[0], img.data[0]);
        let mid = scan(w, h).data[h / 2 * w + w / 2];
        let mut inner = scan(w, h);
        s.negative.advanced = true;
        apply(&mut inner, &s);
        assert!(inner.data[h / 2 * w + w / 2].iter().sum::<f32>() > 0.05, "the interior is not black (scan {mid:?})");
    }

    #[test]
    fn a_picked_gray_is_gray_in_advanced_and_ignored_in_simple() {
        let (w, h) = (60, 40);
        let at = w * h / 2 + w / 3;
        let raw = scan(w, h);
        let pick = scan_colour(raw.data[at]);
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        s.negative.gray = Some(pick);
        let spread = |c: [f32; 3]| c.iter().cloned().fold(f32::MIN, f32::max) - c.iter().cloned().fold(f32::MAX, f32::min);
        let (mut simple, mut adv) = (raw.clone(), raw.clone());
        apply(&mut simple, &s);
        s.negative.advanced = true;
        apply(&mut adv, &s);
        assert!(spread(adv.data[at]) < 0.02, "{:?}", adv.data[at]);
        let mut none = raw.clone();
        s.negative.advanced = false;
        s.negative.gray = None;
        apply(&mut none, &s);
        assert_eq!(simple.data, none.data, "Simple ignores the gray point");
    }

    /// With a measurement whose balance is not neutral, the picked gray still comes out gray.
    #[test]
    fn a_picked_gray_stays_gray_with_a_measured_balance() {
        let (w, h) = (60, 40);
        let at = w * h / 2 + w / 3;
        let raw = scan(w, h);
        let mut measured = measure(&raw, 0.12, true).unwrap();
        measured.balance = [0.8, 1.0, 1.25];
        let mut s = DevelopSettings {
            negative: Negative {
                enabled: true,
                advanced: true,
                measured: Some(measured),
                gray: Some(scan_colour(raw.data[at])),
                ..Negative::default()
            },
            ..DevelopSettings::default()
        };
        let spread = |c: [f32; 3]| c.iter().cloned().fold(f32::MIN, f32::max) - c.iter().cloned().fold(f32::MAX, f32::min);
        let mut img = raw.clone();
        apply(&mut img, &s);
        assert!(spread(img.data[at]) < 0.02, "{:?}", img.data[at]);
        // without the pick the balance is applied
        s.negative.gray = None;
        let mut balanced = raw.clone();
        apply(&mut balanced, &s);
        assert!(spread(balanced.data[at]) > 0.02, "{:?}", balanced.data[at]);
    }

    /// A gray point that can't be made gray (the film base levels to black) is ignored by the converter, so it
    /// leaves the measured balance as it is.
    #[test]
    fn a_gray_point_that_cannot_neutralise_keeps_the_measured_balance() {
        let raw = scan(60, 40);
        let mut measured = measure(&raw, 0.12, true).unwrap();
        measured.balance = [0.8, 1.0, 1.25];
        let base = measured.base.map(f64::from);
        let mut n = Negative { enabled: true, advanced: true, measured: Some(measured), gray: Some(base), ..Negative::default() };
        let gray_overrides_balance = |n: &Negative| gray_overrides_balance(&DevelopSettings { negative: n.clone(), ..Default::default() });
        assert!(!gray_overrides_balance(&n), "the base is black: nothing to make gray");
        assert_eq!(params(&n).0.balance, f32x3([0.8, 1.0, 1.25].map(f64::from)));
        n.gray = Some(scan_colour(raw.data[60 * 40 / 2 + 20]));
        assert!(gray_overrides_balance(&n));
        assert_eq!(params(&n).0.balance, [1.0; 3]);
        n.advanced = false;
        assert!(!gray_overrides_balance(&n), "Simple ignores the gray point");
    }

    /// Whether a gray point next to black can be made gray depends on the range, so the balance goes by the range that
    /// renders: a pick the automatic range can't use leaves the measured balance, though 3 stops could use it.
    #[test]
    fn a_gray_point_next_to_black_is_judged_at_the_range_that_renders() {
        let mut measured = measure(&scan(200, 100), 0.12, true).unwrap();
        measured.balance = [0.8, 1.0, 1.25];
        let settings = |red: f64| {
            let gray = Some([red, measured.white[1], measured.white[2]]);
            DevelopSettings { negative: Negative { measured: Some(measured), gray, ..advanced() }, ..Default::default() }
        };
        let split = (1..4000)
            .map(|i| settings(measured.black[0] * (1.0 - f64::from(i) * 1e-8)))
            .find(|s| gray_overrides_balance(s) != gray_used(&s.negative, &params(&s.negative).1, &params(&s.negative).0, Channels::Srgb))
            .expect("a pick that one range can use and the other can't");
        let (p, a) = params_for(&split.negative, true, Channels::Srgb);
        assert_eq!(p.balance == [1.0; 3], converter_with(&split.negative, (p, a), Channels::Srgb).neutral_used());
        assert_eq!(gray_overrides_balance(&split), rendering_converter(&split, Channels::Srgb).neutral_used());
    }

    #[test]
    fn simple_ignores_the_advanced_choices_and_advanced_applies_them() {
        let raw = scan(60, 40);
        let run = |advanced: bool| {
            let mut img = raw.clone();
            let negative = Negative { enabled: true, advanced, tone: "linear".into(), blacks: 40.0, fade: 80.0, ..Negative::default() };
            apply(&mut img, &DevelopSettings { negative, ..DevelopSettings::default() });
            img
        };
        let plain = {
            let mut img = raw.clone();
            apply(&mut img, &DevelopSettings { negative: Negative { enabled: true, ..Negative::default() }, ..DevelopSettings::default() });
            img
        };
        assert_eq!(run(false).data, plain.data);
        assert_ne!(run(true).data, plain.data);
    }

    /// The Advanced flag alone changes nothing: with every Advanced-only choice at its default, Advanced converts as
    /// Simple does (what lets a flag-only edit leave an Auto white balance alone).
    #[test]
    fn the_advanced_flag_alone_leaves_the_positive_alone() {
        let raw = scan(60, 40);
        for preset in lightcraft_film::PRESETS.iter() {
            let run = |advanced: bool| {
                let mut img = raw.clone();
                let negative = Negative { enabled: true, advanced, preset: preset.name.into(), ..Negative::default() };
                apply(&mut img, &DevelopSettings { negative, ..DevelopSettings::default() });
                img
            };
            assert_eq!(run(true).data, run(false).data, "{}", preset.name);
        }
    }

    #[test]
    fn the_sections_eye_switches_the_conversion_off_and_keeps_it() {
        let raw = scan(30, 20);
        let mut s = DevelopSettings { negative: Negative { enabled: true, ..Negative::default() }, ..DevelopSettings::default() };
        assert!(enabled(&s));
        s.disabled_sections.push("negative".into());
        assert!(!enabled(&s), "the eye is off");
        assert!(matches!(positive(&raw, &s), std::borrow::Cow::Borrowed(_)), "the automatic adjustments see the scan");
        let mut img = raw.clone();
        apply(&mut img, &s);
        assert_eq!(img.data, raw.data, "renders show the scan");
        assert!(!crate::lin_needs_cpu_stage(&crate::SourceInfo::default(), &s));
        assert!(s.negative.enabled, "the conversion is kept for switching the section on again");
    }

    #[test]
    fn an_unknown_preset_is_standard() {
        let n = Negative { preset: "no such film".into(), ..Negative::default() };
        assert_eq!(preset_of(&n).name, preset_of(&Negative::default()).name);
    }

    #[test]
    fn positive_borrows_when_off_and_matches_apply_when_on() {
        let raw = scan(30, 20);
        assert!(matches!(positive(&raw, &DevelopSettings::default()), std::borrow::Cow::Borrowed(_)));
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        let mut applied = raw.clone();
        apply(&mut applied, &s);
        assert_eq!(positive(&raw, &s).data, applied.data);
    }

    #[test]
    fn the_picker_clamps_each_pixel_before_it_averages() {
        // two sRGB samples either side of the clamp: 1.8 renders as 1.0 and -0.4 as 0.0
        let back = to_rec2020().to_f32();
        let px = |g: f32| back.map(|r| (r[0] + r[1] + r[2]) * g);
        let mean = scan_colour_mean(&[px(1.8), px(-0.4)], Channels::Srgb);
        for c in mean {
            assert!((c - 0.5).abs() < 1e-5, "{mean:?}");
        }
        // clamping the average would give (1.8 - 0.4) / 2 = 0.7
        assert!(scan_colour([0, 1, 2].map(|i| (px(1.8)[i] + px(-0.4)[i]) / 2.0)).iter().all(|c| (c - 0.7).abs() < 1e-5));
    }

    #[test]
    fn a_pixel_converts_as_the_image_does() {
        let raw = scan(30, 20);
        let mut s = DevelopSettings::default();
        let off = pixel_converter(&s);
        assert_eq!(off(raw.data[40]), raw.data[40]);
        s.negative.enabled = true;
        let mut img = raw.clone();
        apply(&mut img, &s);
        let on = pixel_converter(&s);
        assert_eq!(on(raw.data[40]), img.data[40]);
    }

    #[test]
    fn a_photo_of_any_width_converts_every_pixel_as_it_does_alone() {
        let mut s = DevelopSettings::default();
        s.negative.enabled = true;
        let mut grey = s.clone();
        grey.negative.preset = "Monochrome".into();
        let legacy = DevelopSettings { process: Process::V48.version(), ..s.clone() };
        // Narrower than a run of the row conversion, one run, and a last run that is not full.
        for (s, w) in [&s, &grey, &legacy].into_iter().flat_map(|s| [1, LANES - 1, LANES, 2 * LANES + 3].map(|w| (s, w))) {
            let mut raw = scan(w, 20);
            raw.data[w * 7] = [f32::NAN, 0.1, 0.1];
            let highlight = raw.data.len() - 1;
            raw.data[highlight] = scan_of([1.15; 3]);
            let mut img = raw.clone();
            apply(&mut img, s);
            let alone = pixel_converter(s);
            for (i, (a, b)) in raw.data.iter().zip(&img.data).enumerate() {
                assert_eq!(alone(*a), *b, "width {w}, pixel {i}, preset {:?}", s.negative.preset);
            }
        }
    }

    #[test]
    fn the_cpu_stage_runs_for_a_negative_only_when_it_is_on() {
        let info = crate::SourceInfo::default();
        let mut s = DevelopSettings::default();
        assert!(!crate::lin_needs_cpu_stage(&info, &s) && !crate::lin_needs_cpu(&s, &info));
        s.negative.enabled = true;
        assert!(crate::lin_needs_cpu_stage(&info, &s) && crate::lin_needs_cpu(&s, &info));
    }

    #[test]
    fn measure_rejects_a_border_that_is_not_one_and_ignores_bad_pixels() {
        let mut img = scan(60, 40);
        for b in [f64::NAN, -0.1, 0.5, f64::INFINITY] {
            assert!(measure(&img, b, true).is_err(), "{b}");
        }
        img.data[100] = [f32::NAN, f32::INFINITY, -5.0];
        let m = measure(&img, 0.12, true).unwrap();
        for c in [m.base, m.black, m.white, m.balance].into_iter().flatten() {
            assert!(c.is_finite());
        }
    }

    /// A scan larger than the measurement reads is measured in blocks: grain in a dense channel moves the white point
    /// by the noise of a block's mean, not by the tail of single pixels' noise, so it moves less than when every pixel
    /// is read. Here the blue channel of the sky passes 0.0008 and grain adds up to ±0.0005 to each pixel; before, one
    /// pixel of each block was read and the white point moved as much as with every pixel (#6577).
    #[test]
    fn grain_in_a_dense_channel_moves_the_white_point_less_measured_in_blocks() {
        let (w, h) = (480, 320);
        let (base, sky) = ([0.31f32, 0.083, 0.020], [0.020f32, 0.0019, 0.0008]);
        let negative = |noise: f32| {
            let back = to_rec2020().to_f32();
            let mut seed = 0x6577u32;
            let mut draw = move || {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as f32 / u32::MAX as f32 - 0.5
            };
            let mut img = Rgb32f::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    // a log ramp from the base to the sky over two thirds of the width, then flat sky
                    let t = (x as f32 / (w as f32 * 2.0 / 3.0)).min(1.0);
                    let srgb = [0, 1, 2].map(|c| (base[c].ln() + t * (sky[c].ln() - base[c].ln())).exp() + noise * (draw() + draw()));
                    img.data[y * w + x] = back.map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2]);
                }
            }
            img
        };
        let white = |img: &Rgb32f, max_samples: usize| {
            let mut roll = RollMeasure::new(Channels::Srgb, true);
            roll.options.max_samples = max_samples;
            roll.add(img, 0.08).unwrap();
            roll.finish().unwrap().white
        };
        let (clean, grainy) = (negative(0.0), negative(0.0005));
        // grain's move of the white point, in density, with every pixel read and with 10 000 samples (4 × 4 blocks of
        // this scan, as a 16 MP scan is of the default)
        let moved = |max_samples: usize| {
            let (a, b) = (white(&clean, max_samples), white(&grainy, max_samples));
            [0, 1, 2].map(|c| (a[c] / b[c]).log10().abs())
        };
        let (pixels, blocks) = (moved(w * h), moved(10_000));
        for c in 1..3 {
            assert!(
                blocks[c] < 0.5 * pixels[c],
                "channel {c}: grain moved the white point by {:.3} density in blocks and {:.3} reading every pixel",
                blocks[c],
                pixels[c]
            );
        }
    }

    /// What the border leaves out stays out of the blocks at its edge: a scan whose size isn't a multiple of the block
    /// measures the same whatever its border holds. (At 398 × 398 in 4 × 4 blocks, the last block on the right and at
    /// the bottom reaches into a border of 0.08, and lies inside one of 0.008.)
    #[test]
    fn the_blocks_at_the_border_read_nothing_of_it() {
        let (w, h) = (398, 398);
        let with_border = |border: f64, edge: [f32; 3]| {
            let back = to_rec2020().to_f32();
            let (bx, by) = ((w as f32 * border as f32) as usize, (h as f32 * border as f32) as usize);
            let mut img = Rgb32f::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let inside = (bx..w - bx).contains(&x) && (by..h - by).contains(&y);
                    let t = x as f32 / w as f32;
                    let srgb = if inside { [0.3, 0.1, 0.03].map(|v: f32| v * (1.0 - 0.9 * t)) } else { edge };
                    img.data[y * w + x] = back.map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2]);
                }
            }
            let mut roll = RollMeasure::new(Channels::Srgb, true);
            roll.options.max_samples = 10_000;
            roll.add(&img, border).unwrap();
            roll.finish().unwrap()
        };
        // (at 0.008 the border is 3 pixels: less than a block, so the last block on each side lies in it)
        for border in [0.08, 0.008] {
            assert_eq!(with_border(border, [0.9, 0.9, 0.9]), with_border(border, [0.0, 0.0, 0.0]), "border {border}");
        }
    }

    /// Every block is measured: a scan whose second half of colour lies only in the blocks a second thinning of an
    /// oversized grid would drop (201 × 199 at 10 000 samples: odd columns of blocks of 2) measures apart from one
    /// without it.
    #[test]
    fn colour_only_in_every_other_column_of_blocks_is_measured() {
        let (w, h) = (201, 199);
        let measure = |stripes: bool| {
            let back = to_rec2020().to_f32();
            let mut img = Rgb32f::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let t = y as f32 / h as f32;
                    let base = if stripes && (x / 2) % 2 == 1 { [0.05, 0.2, 0.4] } else { [0.3, 0.1, 0.03] };
                    let srgb = base.map(|v: f32| v * (1.0 - 0.9 * t));
                    img.data[y * w + x] = back.map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2]);
                }
            }
            let mut roll = RollMeasure::new(Channels::Srgb, true);
            roll.options.max_samples = 10_000;
            roll.add(&img, 0.0).unwrap();
            roll.finish().unwrap()
        };
        assert_ne!(measure(true), measure(false), "the stripes are measured");
    }

    /// The measurement's blocks fit `max_samples`, so the film measurement keeps them all. They are all of one size,
    /// they meet, and what they leave of the scan inside the border is less than a block, split evenly between the two
    /// ends. (An inside of 201 × 199 at 10 000 samples has 101 × 100 blocks of 2 when they're rounded up: one too many.)
    #[test]
    fn the_measurement_blocks_fit_the_samples_and_cover_the_inside() {
        for (w, h, border) in [(201, 199, 0.0), (2381, 2379, 0.08), (398, 398, 0.008), (100, 40, 0.08), (5000, 7, 0.0), (1191, 1191, 0.08)] {
            let grid = MeasureGrid::new(w, h, border, 10_000).unwrap();
            let (sw, sh) = grid.size();
            assert!(sw * sh <= 10_000, "{w} × {h}: {sw} × {sh} blocks");
            let (bx, by) = ((w as f32 * border as f32) as usize, (h as f32 * border as f32) as usize);
            let (cols, rows) = ((0..sw).map(|i| grid.cols(i)).collect::<Vec<_>>(), (0..sh).map(|j| grid.rows(j)).collect::<Vec<_>>());
            for (blocks, lo, hi) in [(cols, bx, w - bx), (rows, by, h - by)] {
                let (n, block) = (blocks.len(), |i: usize| blocks[i].clone());
                let size = block(0).len();
                assert!((0..n).all(|i| block(i).len() == size), "{w} × {h}: the blocks are of one size");
                assert!((1..n).all(|i| block(i).start == block(i - 1).end), "{w} × {h}: the blocks meet");
                let (before, after) = (block(0).start - lo, hi - block(n - 1).end);
                assert!(before + after < size && before.abs_diff(after) <= 1, "{w} × {h}: {before} and {after} left of {size}");
            }
        }
        assert!(MeasureGrid::new(10, 10, 0.45, 10_000).is_some());
        assert!(MeasureGrid::new(2, 2, 0.45, 10_000).is_some());
        assert!(MeasureGrid::new(1, 1, 0.45, 10_000).is_some());
        assert!(MeasureGrid::new(0, 5, 0.0, 10_000).is_none());
    }

    /// A dense stripe along the right and bottom edges of what is measured counts by its area: one pixel wide, 0.2 %
    /// of it, is under the 0.3 % the white point is taken from and moves it much less than four pixels, 0.8 %, do. (As
    /// the short last block of each row and column, counted as a whole block, the one-pixel stripe was 0.4 % and set
    /// the white point.) 1191 × 1191 with the default border of 8 % leaves 1001 × 1001, in blocks of 2.
    #[test]
    fn a_stripe_along_the_edge_counts_by_its_area() {
        let (w, h, border) = (1191, 1191, 0.08);
        let (bx, by) = ((w as f32 * border as f32) as usize, (h as f32 * border as f32) as usize);
        let measure = |width: usize| {
            let back = to_rec2020().to_f32();
            let mut img = Rgb32f::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let stripe = x + width >= w - bx && x < w - bx || y + width >= h - by && y < h - by;
                    let t = x as f32 / w as f32;
                    let srgb = if stripe { [0.0005; 3] } else { [0.3, 0.1, 0.03].map(|v: f32| v * (1.0 - 0.9 * t)) };
                    img.data[y * w + x] = back.map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2]);
                }
            }
            let mut roll = RollMeasure::new(Channels::Srgb, false);
            roll.add(&img, border).unwrap();
            roll.finish().unwrap().white
        };
        let (plain, thin, wide) = (measure(0), measure(1), measure(4));
        for ch in 0..3 {
            assert!((thin[ch] - plain[ch]).abs() < 0.5 * (wide[ch] - plain[ch]).abs(), "{ch}: {plain:?} {thin:?} {wide:?}");
        }
    }

    /// What a test scan of a picture on film shows around it.
    #[derive(Clone, Copy, Default)]
    struct Around {
        /// Widths of the holder on the left, top, right and bottom, as shares of the scan's sides.
        holder: [f32; 4],
        /// Film base with sprocket holes along the top and bottom of the film, and a strip of bare light at its left.
        light: bool,
        /// Degrees the film and its holder are turned.
        angle: f32,
        /// A lamp in the picture, opaque on the film, at the edge of the scan.
        lamp: bool,
    }

    /// A 480 × 320 scan of a picture with every exposure from the base to 5 stops over it everywhere, and `around` it.
    fn scan_with(around: Around) -> Rgb32f {
        let (w, h) = (480usize, 320usize);
        let back = to_rec2020().to_f32();
        let (sin, cos) = around.angle.to_radians().sin_cos();
        let [left, top, right, bottom] = around.holder;
        Rgb32f::from_fn(w, h, |x, y| {
            let (dx, dy) = (x as f32 - 240.0, y as f32 - 160.0);
            let (u, v) = ((dx * cos + dy * sin) / 480.0 + 0.5, (dy * cos - dx * sin) / 320.0 + 0.5);
            // (the place on the film, 0 to 1 between the holder's edges)
            let (s, t) = ((u - left) / (1.0 - left - right), (v - top) / (1.0 - top - bottom));
            let holder = [(left, u < left), (top, v < top), (right, u > 1.0 - right), (bottom, v > 1.0 - bottom)].iter().any(|&(n, o)| n > 0.0 && o);
            let hole = (0.05..0.11).contains(&t.min(1.0 - t)) && (s * 12.0).fract() < 0.5;
            let srgb = if holder {
                [0.001; 3]
            } else if around.light && (s < 0.03 || hole) {
                [1.0; 3]
            } else if around.light && t.min(1.0 - t) < 0.14 {
                BASE
            } else if around.lamp && (u - 0.5).hypot(v) < 0.25 {
                [0.0005; 3]
            } else {
                let e = (5.0 * ((x * 37 + y * 61) % 101) as f32 / 100.0).exp2();
                BASE.map(|b| film::transmittance(e, b))
            };
            back.map(|r| r[0] * srgb[0] + r[1] * srgb[1] + r[2] * srgb[2])
        })
    }

    /// The largest move of a black or white point between two measurements, in stops of light.
    fn apart(a: &NegativeMeasurement, b: &NegativeMeasurement) -> f64 {
        (0..3).flat_map(|c| [(a.white[c], b.white[c]), (a.black[c], b.black[c])]).map(|(p, q)| (p / q).log2().abs()).fold(0.0, f64::max)
    }

    /// The film holder, bare light and sprocket holes around the film are not measured with it, alone or in a roll. The
    /// processes before measured them, and still do.
    #[test]
    fn what_is_around_the_film_is_not_measured() {
        let border = lightcraft_develop::DEFAULT_MEASURE_BORDER;
        let (now, before) = (DevelopSettings::default(), DevelopSettings { process: Process::V52.version(), ..Default::default() });
        let picture = measure(&scan_with(Around::default()), border, false).unwrap();
        for (what, around) in [
            ("a holder on two sides", Around { holder: [0.2, 0.0, 0.15, 0.0], ..Default::default() }),
            ("a holder on four sides", Around { holder: [0.2, 0.15, 0.12, 0.2], ..Default::default() }),
            ("a tilted frame", Around { holder: [0.2, 0.2, 0.2, 0.2], angle: 4.0, ..Default::default() }),
            ("a holder, bare light and holes", Around { holder: [0.15, 0.1, 0.1, 0.1], light: true, ..Default::default() }),
        ] {
            let img = scan_with(around);
            let m = measure(&img, border, false).unwrap();
            assert!(apart(&m, &picture) < 0.2, "{what}: {m:?}, the picture alone {picture:?}");
            let mut roll = RollMeasure::new(Channels::Srgb, false);
            roll.add_photo(&img, &now, border).unwrap();
            roll.add_photo(&img, &now, border).unwrap();
            assert!(apart(&roll.finish().unwrap(), &picture) < 0.2, "{what}, in a roll");
            let old = super::measure(&img, &before, false, border, false).unwrap();
            assert!(apart(&old, &picture) > 1.0, "{what}: the process before measures it");
        }
    }

    /// A picture that fills the scan is measured whole, also when a lamp in it is as opaque as a holder; so is any scan
    /// with a border of 0.
    #[test]
    fn a_scan_without_a_holder_is_measured_whole() {
        let border = lightcraft_develop::DEFAULT_MEASURE_BORDER;
        let whole = |img: &Rgb32f, border: f64| {
            let mut roll = RollMeasure::new(Channels::Srgb, false);
            roll.add(img, border).unwrap();
            roll.finish().unwrap()
        };
        let plain = scan_with(Around::default());
        assert_eq!(measure(&plain, border, false).unwrap(), whole(&plain, border));
        let night = scan_with(Around { lamp: true, ..Default::default() });
        let lamp = measure(&night, border, false).unwrap();
        assert!(apart(&lamp, &whole(&night, border)) < 0.2, "the lamp stays white: {lamp:?}");
        let held = scan_with(Around { holder: [0.2, 0.0, 0.2, 0.0], ..Default::default() });
        assert_eq!(measure(&held, 0.0, false).unwrap(), whole(&held, 0.0));
    }

    #[test]
    fn hostile_settings_never_poison_the_image() {
        let mut img = scan(30, 20);
        img.data[3] = [f32::NAN, f32::INFINITY, -5.0];
        img.data[4] = [f32::NEG_INFINITY, f32::NAN, 1e30];
        let negative = Negative {
            enabled: true,
            advanced: true,
            preset: "no such film".into(),
            tone: "nope".into(),
            exposure: f64::NAN,
            range: f64::INFINITY,
            brightness: 1e300,
            contrast: f64::NEG_INFINITY,
            temp: f64::NAN,
            tint: -1e9,
            saturation: f64::INFINITY,
            highlights: f64::NAN,
            shadows: 1e9,
            whites: f64::NAN,
            blacks: -1e9,
            fade: f64::INFINITY,
            glow: f64::NAN,
            wb: "nope".into(),
            look: "nope".into(),
            base: Some([f64::NAN, -1.0, 1e30]),
            gray: Some([f64::NAN, 0.0, 9.0]),
            measured: Some(NegativeMeasurement { base: [0.0; 3], black: [f64::NAN; 3], white: [1.0; 3], balance: [f64::INFINITY; 3] }),
            measure_neutral: true,
            measure_border: f64::NAN,
            separation: f64::NAN,
            highlight_hue: f64::INFINITY,
            highlight_amount: 1e9,
            highlight_reach: f64::NAN,
            shadow_amount: -1e9,
            mid_hue: f64::NAN,
            highlight_rolloff: f64::INFINITY,
            ..Negative::default()
        };
        apply(&mut img, &DevelopSettings { negative, ..DevelopSettings::default() });
        assert!(img.data.iter().flatten().all(|v| v.is_finite()), "{:?}", &img.data[..6]);
        assert!(measure(&Rgb32f::new(0, 0), 0.08, true).is_err());
    }
}
