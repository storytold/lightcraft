//! Process V30 Dehaze estimates atmospheric veil from a white-balanced proxy of the whole frame.
//! The dark channel prior (He, Sun and Tang, CVPR 2009) estimates haze over patches.
//! Guided image filtering (He, Sun and Tang, ECCV 2010) refines that estimate at each output pixel.
//! The map and recovery follow Matthew James Sivak's #1286. Andrew Frahn's #1283 supplies
//! the eased response and the limit on the veil a pixel can lose, applied here to RGB airlight.

use std::sync::{Arc, Mutex, Weak};

use lightcraft_color::luminance_2020;
use lightcraft_develop::{DevelopSettings, Process};
use lightcraft_raster::resample::Filter;
use lightcraft_raster::{Plane, Rgb32f, morph, par_rows};

use crate::geometry::Frame;
use crate::haze_around::AroundMap;
use crate::{SourceInfo, finish::exposure_scale};

/// Maximum long edge of the whole-frame proxy, in pixels.
const PROXY_EDGE: usize = 768;
const AIR_TOP: f32 = 0.001;
const AIR_SKIP_BRIGHT: f32 = 0.01;
/// Relative range below the brightness cut that counts as tied with it, about one 8-bit level at white.
const AIR_TIE: f32 = 0.005;
/// Least share of pixels that must lie below the tied range for it to be skipped. Fewer are dark
/// outliers, not enough of the scene to estimate the airlight from.
const AIR_MIN_BELOW: f32 = 0.1;
const AIR_NEUTRAL: f32 = 0.7;
const PATCH: f32 = 0.012;
const GUIDE_RADIUS: f32 = 0.05;
const GUIDE_EPS: f32 = 1e-3;
const COMP_MAX_EV: f32 = 1.4;
const COMP_POWER: f32 = 0.55;
const COMP_STEP: usize = 7;

/// Minimum airlight channel in the square-root encoding.
const AIR_FLOOR: f32 = 0.05;
/// Maximum normalised dark channel, in the square-root encoding.
pub const G_MAX: f32 = 1.5;
/// Number of compensation entries, spaced evenly across positive amounts.
pub const COMP_N: usize = 20;
/// Haze removal strength at +100.
pub const OMEGA: f32 = 0.95;
/// Minimum transmission at +100.
pub const T_FLOOR: f32 = 0.35;
/// Range around the airlight colour where recovery fades out.
pub const SKY_K: f32 = 0.3;
/// Share of input chromaticity blended back after recovery.
pub const CHROMA_KEEP: f32 = 0.5;
/// Maximum mixing strength at −100.
pub const VEIL: f32 = 0.45;
/// Maximum linear, pre-exposure channel of the negative veil target.
const VEIL_TOP: f32 = 1.0;
/// Maximum share of any pixel channel that positive Dehaze can subtract.
pub const VEIL_LIMIT: f32 = 0.9;

/// What Dehaze measures over the whole output frame, by process.
#[derive(Clone, Debug, PartialEq)]
pub enum FrameHaze {
    /// V30's veil.
    Veil(HazeMap),
    /// The light around every place, from V38 ([`crate::haze_around`]).
    Around(AroundMap),
}

impl FrameHaze {
    /// The planes' values, interleaved pixel by pixel as the GPU binds them.
    pub fn interleaved(&self) -> Vec<f32> {
        match self {
            Self::Veil(m) => m.a.data.iter().zip(&m.b.data).flat_map(|(&a, &b)| [a, b]).collect(),
            Self::Around(m) => m.cells.as_flattened().to_vec(),
        }
    }

    /// Number of values [`Self::interleaved`] holds.
    pub fn values(&self) -> usize {
        match self {
            Self::Veil(m) => 2 * m.a.data.len(),
            Self::Around(m) => 3 * m.cells.len(),
        }
    }

    /// Bytes occupied by this measurement and its planes.
    fn bytes(&self) -> usize {
        self.values() * std::mem::size_of::<f32>() + std::mem::size_of::<Self>()
    }
}

/// Guided-filter coefficients and airlight, sampled over the full output frame.
#[derive(Clone, Debug, PartialEq)]
pub struct HazeMap {
    /// Refined haze is `clamp(a * normalised_dark + b, 0, 1)`.
    pub a: Plane,
    pub b: Plane,
    /// RGB airlight in the square-root encoding.
    pub air: [f32; 3],
    /// Median exposure compensation at slider amounts +5, +10, …, +100.
    pub comp: [f32; COMP_N],
}

impl HazeMap {
    /// Measure airlight and haze on a white-balanced, scene-linear proxy, before exposure.
    fn build(img: &Rgb32f) -> Self {
        let (w, h) = (img.width, img.height);
        if w == 0 || h == 0 || img.data.len() != w.saturating_mul(h) {
            return Self { a: Plane::new(1, 1), b: Plane::new(1, 1), air: [1.0; 3], comp: [1.0; COMP_N] };
        }
        let long = w.max(h) as f32;
        let radius = ((PATCH * long).round() as usize).max(1);
        let encoded = img.map(|p| p.map(encode));
        let dark = morph::min_filter(&encoded.map(crate::local::dark_of), radius);
        let picked = airlight(&encoded, &dark);
        let neutral = luminance_2020(picked);
        let air = picked.map(|c| (c + (neutral - c) * AIR_NEUTRAL).max(AIR_FLOOR));
        let guide = encoded.map(|p| normalised_dark(p, air));
        let patch = morph::min_filter(&guide, radius);
        let sigma = (GUIDE_RADIUS * long / 3f32.sqrt()).max(1.0);
        let (a, b) = crate::masks::guided_cross_coeffs(&guide, &patch, sigma, GUIDE_EPS);
        let mut map = Self { a, b, air, comp: [1.0; COMP_N] };
        map.comp = map.measure_comp(img, &encoded, &guide);
        map
    }

    /// Proxy dimensions.
    pub fn size(&self) -> (usize, usize) {
        (self.a.width, self.a.height)
    }

    /// RGB airlight in pre-exposure linear light.
    fn air_lin(&self) -> [f32; 3] {
        self.air.map(decode)
    }

    /// Coefficients at a frame-normalised position over proxy pixel centres, clamped at the edges.
    fn coeffs(&self, nx: f32, ny: f32) -> (f32, f32) {
        let (w, h) = self.size();
        let (x0, x1, fx) = axis(nx, w);
        let (y0, y1, fy) = axis(ny, h);
        let bilinear = |p: &Plane| {
            let at = |x, y: usize| p.data.get(y.saturating_mul(w).saturating_add(x)).copied().unwrap_or(0.0);
            let column = |x| mix(at(x, y0), at(x, y1), fy);
            mix(column(x0), column(x1), fx)
        };
        (bilinear(&self.a), bilinear(&self.b))
    }

    /// Compensation at positive slider amount `k`, interpolated from the proxy measurements.
    fn comp(&self, k: f32) -> f32 {
        if !k.is_finite() || k <= 0.0 {
            return 1.0;
        }
        let f = k.min(1.0) * COMP_N as f32;
        let i = f as usize;
        let lo = if i == 0 { 1.0 } else { self.comp[i - 1] };
        mix(lo, self.comp.get(i).copied().unwrap_or(lo), f - i as f32)
    }

    fn measure_comp(&self, img: &Rgb32f, encoded: &Rgb32f, guide: &Plane) -> [f32; COMP_N] {
        let samples: Vec<_> = (0..img.data.len())
            .step_by(COMP_STEP)
            .map(|i| {
                let c = img.data[i].map(positive);
                let d = refined_dark(self.a.data[i], self.b.data[i], guide.data[i]);
                (c, d, sky_weight(encoded.data[i], self.air))
            })
            .collect();
        let before = median(samples.iter().map(|(c, ..)| luminance_2020(*c)).collect());
        let max = 2f32.powf(COMP_MAX_EV);
        let air = self.air_lin();
        let mut lut = [1.0; COMP_N];
        par_rows(&mut lut, 1, |i, out| {
            let k = (i + 1) as f32 / COMP_N as f32;
            let after = median(samples.iter().map(|&(c, d, sky)| luminance_2020(recover(c, air, d, sky, ease(k)))).collect());
            out[0] = if before > 0.0 && after > 0.0 { (before / after).clamp(1.0, max).powf(COMP_POWER) } else { 1.0 };
        });
        lut
    }
}

pub(crate) fn axis(n: f32, len: usize) -> (usize, usize, f32) {
    let n = if n.is_finite() { n } else { 0.5 };
    let last = len.saturating_sub(1);
    let p = (n * len as f32 - 0.5).clamp(0.0, last as f32);
    let i = p as usize;
    (i, (i + 1).min(last), p - i as f32)
}

pub(crate) fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub(crate) fn positive(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Encode linear light with a square root.
fn encode(v: f32) -> f32 {
    positive(v).sqrt()
}

/// Decode square-root-encoded light.
fn decode(v: f32) -> f32 {
    let v = positive(v);
    v * v
}

pub(crate) fn min_channel(c: [f32; 3]) -> f32 {
    c[0].min(c[1]).min(c[2])
}

fn max_channel(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2])
}

fn normalised_dark(e: [f32; 3], air: [f32; 3]) -> f32 {
    min_channel(std::array::from_fn(|i| e[i] / air[i])).min(G_MAX)
}

fn refined_dark(a: f32, b: f32, guide: f32) -> f32 {
    positive(a * guide + b).min(1.0)
}

fn airlight(encoded: &Rgb32f, dark: &Plane) -> [f32; 3] {
    let ys: Vec<f32> = encoded.data.iter().copied().map(luminance_2020).collect();
    // Exclude the brightest pixels before ranking by dark channel. This keeps clipped
    // highlights and the sun from defining the airlight colour. The cut is a value, so every
    // pixel tied or nearly tied with it goes too (a clipped area wider than the skipped share
    // would otherwise stay: resampling and compression leave it slightly uneven). A flat or
    // nearly flat image has too little below that range and keeps its tied pixels.
    let brightest = ((ys.len() as f32 * AIR_SKIP_BRIGHT) as usize).min(ys.len() - 1);
    let limit = order_statistic(ys.clone(), ys.len() - 1 - brightest);
    let tied = limit * (1.0 - AIR_TIE);
    let below = ys.iter().filter(|y| **y < tied).count();
    let skip_ties = brightest > 0 && below >= (ys.len() as f32 * AIR_MIN_BELOW) as usize;
    let eligible = || encoded.data.iter().zip(&dark.data).zip(&ys).filter(|&(_, y)| if skip_ties { *y < tied } else { *y <= limit }).map(|(p, _)| p);
    let candidates: Vec<f32> = eligible().map(|(_, d)| *d).collect();
    let rank = (candidates.len() as f32 * AIR_TOP).ceil() as usize;
    let index = candidates.len().saturating_sub(rank);
    let cutoff = order_statistic(candidates, index);
    let selected: Vec<[f32; 3]> = eligible().filter(|(_, d)| **d >= cutoff).map(|(p, _)| *p).collect();
    std::array::from_fn(|i| median(selected.iter().map(|p| p[i]).collect()))
}

fn order_statistic(mut values: Vec<f32>, i: usize) -> f32 {
    if i < values.len() { *values.select_nth_unstable_by(i, f32::total_cmp).1 } else { 0.0 }
}

fn median(mut values: Vec<f32>) -> f32 {
    values.retain(|v| v.is_finite());
    let i = values.len() / 2;
    order_statistic(values, i)
}

fn sky_weight(e: [f32; 3], air: [f32; 3]) -> f32 {
    let distance = max_channel(std::array::from_fn(|i| (e[i] - air[i]).abs())) / max_channel(air);
    let t = (distance / SKY_K).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ease(k: f32) -> f32 {
    k * (0.4 + 0.6 * k)
}

fn recover(c: [f32; 3], air: [f32; 3], d: f32, sky: f32, strength: f32) -> [f32; 3] {
    let t = (1.0 - OMEGA * strength * d * d).max(mix(1.0, T_FLOOR, strength));
    let removed = (1.0 - t) * sky;
    // Use a single veil fraction bounded by every channel so even a dark neighbour
    // retains its shadows and the removed veil keeps its RGB airlight colour.
    let limit = VEIL_LIMIT * min_channel(std::array::from_fn(|i| c[i] / air[i])).max(0.0);
    let veil = (removed / (t + removed)).min(limit);
    std::array::from_fn(|i| ((c[i] - air[i] * veil) / (1.0 - veil)).max(0.0))
}

/// The negative veil's pre-exposure target, capped at scene white while retaining its hue.
fn veil_air(map: &HazeMap) -> [f32; 3] {
    let air = map.air_lin();
    let scale = (VEIL_TOP / max_channel(air)).min(1.0);
    air.map(|v| v * scale)
}

/// Target of negative Dehaze on both renderers, in square-root light after the
/// display shoulder, and its linear luminance before exposure for shadow protection.
pub fn veil_target(map: &HazeMap, gain: f32, knee: f32) -> ([f32; 3], f32) {
    let veil = veil_air(map);
    let exposed = veil.map(|v| v * gain);
    let scale = exposure_scale(exposed, gain, knee);
    (exposed.map(|v| encode(v * scale)), luminance_2020(veil))
}

/// Dehaze on the pixels of one render, by process.
pub(crate) enum Render<'a> {
    Veil(VeilRender<'a>),
    Around(crate::haze_around::Render<'a>),
}

impl<'a> Render<'a> {
    pub(crate) fn new(haze: &'a FrameHaze, gain: f32, knee: f32) -> Option<Self> {
        if !gain.is_finite() || gain <= 0.0 {
            return None;
        }
        Some(match haze {
            FrameHaze::Veil(map) => Self::Veil(VeilRender::new(map, gain, knee)),
            FrameHaze::Around(map) => Self::Around(crate::haze_around::Render::new(map, gain, knee)),
        })
    }

    /// Returns the recovered pixel. Negative amounts take and return compressed light.
    pub(crate) fn apply(&self, color: [f32; 3], k: f32, nx: f32, ny: f32, shoulder: f32) -> [f32; 3] {
        match self {
            Self::Veil(render) => render.apply(color, k, nx, ny, shoulder),
            Self::Around(render) => render.apply(color, k, nx, ny, shoulder),
        }
    }
}

/// Parameters of V30's veil shared by the pixels of one render.
pub(crate) struct VeilRender<'a> {
    map: &'a HazeMap,
    gain: f32,
    air_exposed: [f32; 3],
    veil_sqrt: [f32; 3],
    veil_luma: f32,
}

impl<'a> VeilRender<'a> {
    fn new(map: &'a HazeMap, gain: f32, knee: f32) -> Self {
        let air_exposed = map.air_lin().map(|v| v * gain);
        let (veil_sqrt, veil_luma) = veil_target(map, gain, knee);
        Self { map, gain, air_exposed, veil_sqrt, veil_luma }
    }

    fn apply(&self, color: [f32; 3], k: f32, nx: f32, ny: f32, shoulder: f32) -> [f32; 3] {
        let k = k.clamp(-1.0, 1.0);
        let strength = ease(k.abs());
        let lin = color.map(|v| v / self.gain);
        let encoded = lin.map(encode);
        let (a, b) = self.map.coeffs(nx, ny);
        let dark = refined_dark(a, b, normalised_dark(encoded, self.map.air));

        let (out, input) = if k > 0.0 {
            let sky = sky_weight(encoded, self.map.air);
            let comp = mix(1.0, self.map.comp(k), sky);
            let mut out = recover(color, self.air_exposed, dark, sky, strength).map(|v| v * comp);
            let (before, after) = (luminance_2020(color), luminance_2020(out));
            if before > 1e-9 && after > 1e-9 {
                let scale = after / before;
                out = std::array::from_fn(|i| mix(out[i], color[i] * scale, CHROMA_KEEP));
            }
            (out, color)
        } else {
            let input = color.map(|v| v * shoulder);
            // Bound the mixture by the pixel's own lightness. Dark pixels then retain
            // their depth even when the proxy spreads a bright veil across an edge.
            let darkness = encode(luminance_2020(lin) / self.veil_luma).min(1.0);
            let amount = VEIL * strength * dark.min(darkness);
            if amount == 0.0 {
                return input;
            }
            let out = std::array::from_fn(|i| decode(mix(encode(input[i]), self.veil_sqrt[i], amount)));
            (out, input)
        };
        if input.iter().chain(&out).all(|v| v.is_finite()) { out } else { input }
    }
}

/// Whether the settings select the whole-frame Dehaze model.
pub(crate) fn active(s: &DevelopSettings) -> bool {
    s.process.process() >= Process::V30
}

/// Whether active global or local Dehaze needs a proxy.
pub(crate) fn wanted(s: &DevelopSettings) -> bool {
    let nonzero = |v: f64| v.is_finite() && v != 0.0;
    active(s)
        && ((s.section_enabled("effects") && nonzero(s.effects.dehaze))
            || s.masks.iter().any(|m| m.visible && !m.components.is_empty() && nonzero(m.adjust.dehaze)))
}

/// Proxy size for a full output frame at its native resolution.
fn proxy_size(frame: &Frame) -> (usize, usize) {
    let (w, h) = frame.native_size();
    let edge = (w.max(h).round() as usize).clamp(1, PROXY_EDGE);
    frame.fit(edge, edge)
}

/// Maximum number of maps kept by the cache.
const CACHE_KEEP: usize = 6;

struct CacheEntry {
    key: u64,
    local_tone: Option<Weak<crate::local_tone::LocalTone>>,
    map: Arc<FrameHaze>,
}

static CACHE: Mutex<Vec<CacheEntry>> = Mutex::new(Vec::new());

fn cache() -> std::sync::MutexGuard<'static, Vec<CacheEntry>> {
    CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Bytes occupied by cached haze maps.
pub fn cache_bytes() -> usize {
    cache().iter().map(|e| e.map.bytes()).sum()
}

/// Drop cached haze maps.
pub fn clear_cache() {
    cache().clear();
}

/// Measure or reuse the full-frame proxy. Exposure, slider amounts and render quality
/// are independent of the proxy; geometry, white balance and pre-exposure source transforms
/// are part of its key.
pub(crate) fn for_frame(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, frame: &Frame) -> Arc<FrameHaze> {
    let mut frame = frame.clone();
    // A filter without negative lobes: overshoot at hard edges would rise above a clipped area
    // and take its place as the brightest share that the airlight estimate skips.
    frame.downscale = Filter::Bilinear;
    let (w, h) = proxy_size(&frame);
    let local_tone = info.local_tone.as_ref().filter(|_| crate::local_tone::enabled(info, s));
    let wb = crate::local::wb_matrix_for(info, s).map(|m| m.map(|r| r.map(f32::to_bits)));
    let negative = crate::negative::enabled(s).then(|| format!("{:?}", s.negative));
    let key =
        crate::hash_of((src.data.as_ptr() as usize, crate::optics::fingerprint(src), format!("{frame:?}"), w, h, wb, negative, s.process.process()));
    let find =
        |entries: &[CacheEntry]| entries.iter().position(|e| e.key == key && e.local_tone.as_ref().map(Weak::as_ptr) == local_tone.map(Arc::as_ptr));
    {
        let mut entries = cache();
        if let Some(i) = find(&entries) {
            let e = entries.remove(i);
            let map = e.map.clone();
            entries.push(e);
            return map;
        }
    }

    let around = s.process.process() >= Process::V38;
    let build = |img: &Rgb32f| match around {
        true => FrameHaze::Around(AroundMap::measure(img, frame.px_per_long(w))),
        false => FrameHaze::Veil(HazeMap::build(img)),
    };
    let map = Arc::new(crate::timed("haze map", || {
        if src.data.is_empty() || src.width == 0 || src.height == 0 {
            return build(src);
        }
        let mut proxy = frame.sample(src, w, h);
        crate::negative::apply_in(&mut proxy, s, Some(&frame));
        crate::local_tone::apply_in(&mut proxy, info, s, &frame);
        crate::local::white_balance(&mut proxy, info, s);
        build(&proxy)
    }));
    let mut entries = cache();
    if let Some(i) = find(&entries) {
        entries.remove(i);
    }
    entries.push(CacheEntry { key, local_tone: local_tone.map(Arc::downgrade), map: map.clone() });
    if entries.len() > CACHE_KEEP {
        entries.remove(0);
    }
    map
}
