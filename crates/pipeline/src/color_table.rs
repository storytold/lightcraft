//! Colour tables of imported profiles written as XMP (issue #1001): a 3D table that maps colour
//! values *encoded* in its own space (primaries + tone curve, [`TablePrimaries`] /
//! [`TableTransfer`]) to encoded values in that same space, with an Amount range and a rule for
//! colours outside the space ([`Gamut`]). [`decode`] reads one from its text.
//!
//! **Where it applies.** Like a `.cube` LUT profile ([`crate::lut`]): at the end of the per-pixel
//! stage, on the output colour (output primaries, sRGB curve), and through the same field
//! ([`crate::finish::FinishParams::lut`]), so the CPU loop and the GPU kernel both apply it. The
//! table works in its own space, so for each render it is resampled ([`ColorTable::bake`]) into a
//! LUT over the output encoding: each grid point is taken to linear output RGB, to the table's
//! linear RGB (through linear Rec.2020; Bradford from D65 to D50 for ProPhoto/ROMM, as
//! [`lightcraft_color::RgbSpace::to_space`] does everywhere), encoded with the table's curve, looked
//! up (trilinear), blended with its input by the Amount *in the table's encoding*, and taken back
//! the same way. The Amount is baked in (the LUT is used at 1), clamped to the table's own range.
//!
//! **Gamut.** `Clip`: the table's input and its result are clamped to 0–1 of its space. `Extend`:
//! the table sees the clamped value and the part outside 0–1 is carried over unchanged (added back
//! to the table's output), so colours the space can't hold aren't flattened.

pub mod decode;

use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use lightcraft_color::{ADOBE_RGB, DISPLAY_P3, Mat3, PROPHOTO, REC2020, RgbSpace, SRGB};
use rayon::prelude::*;

pub use decode::decode;

use crate::lut::Lut3d;

/// The primaries a colour table works in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TablePrimaries {
    Srgb,
    /// The published 1998 primaries ("AdobeRGB-compatible (1998) primaries").
    AdobeRgb1998,
    /// ProPhoto / ROMM (D50 white).
    ProPhoto,
    DisplayP3,
    Rec2020,
}

impl TablePrimaries {
    /// From the file's code.
    pub fn from_code(c: u32) -> Option<TablePrimaries> {
        Some(match c {
            0 => TablePrimaries::Srgb,
            1 => TablePrimaries::AdobeRgb1998,
            2 => TablePrimaries::ProPhoto,
            3 => TablePrimaries::DisplayP3,
            4 => TablePrimaries::Rec2020,
            _ => return None,
        })
    }

    pub fn space(self) -> RgbSpace {
        match self {
            TablePrimaries::Srgb => SRGB,
            TablePrimaries::AdobeRgb1998 => ADOBE_RGB,
            TablePrimaries::ProPhoto => PROPHOTO,
            TablePrimaries::DisplayP3 => DISPLAY_P3,
            TablePrimaries::Rec2020 => REC2020,
        }
    }
}

/// The tone curve a colour table's values are encoded with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableTransfer {
    /// IEC 61966-2-1.
    Srgb,
    /// A pure power of 1.8.
    Gamma18,
    /// A pure power of 563/256 (≈ 2.2, as in the 1998 specification).
    Gamma22,
    /// Seen only with Rec.2020 primaries. **Assumed** to be the ITU-R BT.709 / BT.2020 OETF: no
    /// test profile pinned its exact shape down.
    Rec2020,
}

impl TableTransfer {
    /// From the file's code.
    pub fn from_code(c: u32) -> Option<TableTransfer> {
        Some(match c {
            1 => TableTransfer::Srgb,
            2 => TableTransfer::Gamma18,
            3 => TableTransfer::Gamma22,
            4 => TableTransfer::Rec2020,
            _ => return None,
        })
    }

    /// Linear → encoded, odd-symmetric and unbounded (values outside 0–1 continue the curve).
    pub fn encode(self, v: f64) -> f64 {
        let a = v.abs();
        let e = match self {
            TableTransfer::Srgb => srgb_encode(a),
            TableTransfer::Gamma18 => a.powf(1.0 / 1.8),
            TableTransfer::Gamma22 => a.powf(256.0 / 563.0),
            TableTransfer::Rec2020 => {
                if a < 0.018 {
                    4.5 * a
                } else {
                    1.099 * a.powf(0.45) - 0.099
                }
            }
        };
        e.copysign(v)
    }

    /// Encoded → linear (the inverse of [`Self::encode`]).
    pub fn decode(self, e: f64) -> f64 {
        let a = e.abs();
        let v = match self {
            TableTransfer::Srgb => srgb_decode(a),
            TableTransfer::Gamma18 => a.powf(1.8),
            TableTransfer::Gamma22 => a.powf(563.0 / 256.0),
            TableTransfer::Rec2020 => {
                if a < 0.081 {
                    a / 4.5
                } else {
                    ((a + 0.099) / 1.099).powf(1.0 / 0.45)
                }
            }
        };
        v.copysign(e)
    }
}

fn srgb_encode(a: f64) -> f64 {
    if a <= 0.003_130_8 { a * 12.92 } else { 1.055 * a.powf(1.0 / 2.4) - 0.055 }
}

fn srgb_decode(a: f64) -> f64 {
    if a <= 0.04045 { a / 12.92 } else { ((a + 0.055) / 1.055).powf(2.4) }
}

/// The sRGB curve, odd-symmetric and unbounded: the encoding of the per-pixel stage's output colour.
fn srgb_enc(v: f64) -> f64 {
    srgb_encode(v.abs()).copysign(v)
}

fn srgb_dec(e: f64) -> f64 {
    srgb_decode(e.abs()).copysign(e)
}

/// What a colour table does with colours outside 0–1 of its space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Gamut {
    /// Clamp them (input and output).
    Clip,
    /// Look up the clamped colour and carry the part outside 0–1 over.
    Extend,
}

impl Gamut {
    /// From the file's code.
    pub fn from_code(c: u32) -> Option<Gamut> {
        Some(match c {
            0 => Gamut::Clip,
            1 => Gamut::Extend,
            _ => return None,
        })
    }
}

/// A profile's colour table: what it is (its space, curve, gamut rule and Amount range) and the
/// text it is decoded from. The table's values aren't held here: they are decoded when a render
/// needs them and kept, with what renders bake from them, in one cache bounded by bytes across all
/// tables ([`CACHE_BUDGET`]), so a library with many profiles holds only the tables in use.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorTable {
    /// The table's text (the value of `crs:Table_<id>`), shared.
    text: Arc<str>,
    /// Points per axis of its grid.
    pub size: usize,
    pub primaries: TablePrimaries,
    pub transfer: TableTransfer,
    pub gamut: Gamut,
    /// The least and greatest Amount, as fractions (0 and 2: the slider's whole 0–200 %).
    pub amount: [f64; 2],
    /// A fingerprint of `text` (stable across runs).
    content: u64,
}

impl ColorTable {
    /// A fingerprint of the table's content (stable across runs), for render cache keys.
    pub fn fingerprint(&self) -> u64 {
        let mut h = crate::imported::Fnv::new();
        h.str("color-table-v2").u64(self.content).u64(self.size as u64);
        h.u64(self.primaries as u64).u64(self.transfer as u64).u64(self.gamut as u64).f64(self.amount[0]).f64(self.amount[1]);
        h.finish()
    }

    /// Whether its tone curve is one LightCraft assumes rather than knows ([`TableTransfer::Rec2020`]):
    /// the table applies, and what is said about it says so.
    pub fn curve_assumed(&self) -> bool {
        self.transfer == TableTransfer::Rec2020
    }

    /// Profile Amount `percent` (0–200) as the fraction this table applies at: within its range.
    pub fn amount_fraction(&self, percent: f64) -> f64 {
        let k = if percent.is_finite() { (percent / 100.0).clamp(0.0, 2.0) } else { 1.0 };
        k.clamp(self.amount[0].min(2.0), self.amount[1].clamp(self.amount[0].min(2.0), 2.0))
    }

    /// The table's values (encoded → encoded in its space; red fastest, domain 0–1), decoded now
    /// or taken from the cache (`None`: its text no longer decodes, which [`decode`] rules out).
    pub fn lut(&self) -> Option<Arc<Lut3d>> {
        let key = CacheKey::Table(self.content);
        if let Some(Cached::Table(l)) = cache_get(&key) {
            return Some(l);
        }
        // decoded outside the cache's lock
        let (lut, _) = decode::decode_values(&self.text).ok()?;
        let lut = Arc::new(lut);
        cache_put(key, Cached::Table(lut.clone()));
        Some(lut)
    }

    /// The table applied at Amount `k` to `c`, encoded in its own space.
    pub fn apply_encoded(&self, c: [f64; 3], k: f64) -> [f64; 3] {
        let Some(lut) = self.lut() else { return c };
        let (base, target) = self.ends(&lut, c);
        let out: [f64; 3] = std::array::from_fn(|i| base[i] + (target[i] - base[i]) * k);
        match self.gamut {
            Gamut::Clip => out.map(|v| v.clamp(0.0, 1.0)),
            Gamut::Extend => out,
        }
    }

    /// What the Amount blends between, for an encoded input `c`: (at 0, at 1).
    fn ends(&self, lut: &Lut3d, c: [f64; 3]) -> ([f64; 3], [f64; 3]) {
        let cl = c.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        let m = lut.apply(cl.map(|v| v as f32)).map(f64::from);
        match self.gamut {
            Gamut::Clip => (cl, m.map(|v| v.clamp(0.0, 1.0))),
            Gamut::Extend => (c, std::array::from_fn(|i| m[i] + (c[i] - cl[i]))),
        }
    }

    /// The table as a LUT over the per-pixel stage's output encoding (the sRGB curve on the linear
    /// RGB that `to_out` takes linear Rec.2020 to), at Amount `k` (the LUT is then used at 1).
    /// Results are kept in the shared cache: an Amount drag re-blends without looking the table up
    /// again. Nothing is computed under the cache's lock (two threads may compute the same result
    /// once each; the second one kept wins), so bakes on several threads, and bakes from inside the
    /// thread pool the work itself runs on, never wait on one another. `None`: the table's text no
    /// longer decodes.
    pub fn bake(&self, to_out: &[[f32; 3]; 3], k: f64) -> Option<Arc<Lut3d>> {
        let m = to_out.map(|r| r.map(f32::to_bits));
        let key = CacheKey::Baked(self.content, m, k.to_bits());
        if let Some(Cached::Baked(l)) = cache_get(&key) {
            return Some(l);
        }
        let ends_key = CacheKey::Ends(self.content, m);
        let ends = if let Some(Cached::Ends(e)) = cache_get(&ends_key) {
            e
        } else {
            let lut = self.lut()?;
            let e = Arc::new(self.grid_ends(&lut, to_out));
            cache_put(ends_key, Cached::Ends(e.clone()));
            e
        };
        let (n, back) = (ends.n, ends.back);
        let gamut = self.gamut;
        let transfer = self.transfer;
        let data: Vec<[f32; 3]> = ends
            .pairs
            .par_iter()
            .map(|(b, t)| {
                let mut v: [f64; 3] = std::array::from_fn(|i| b[i] + (t[i] - b[i]) * k);
                if gamut == Gamut::Clip {
                    v = v.map(|x| x.clamp(0.0, 1.0));
                }
                let lin = back.apply(v.map(|x| transfer.decode(x)));
                lin.map(|x| {
                    let e = srgb_enc(x) as f32;
                    if e.is_finite() { e } else { 0.0 }
                })
            })
            .collect();
        let lut = Arc::new(Lut3d { size: n, data, domain_min: [0.0; 3], domain_max: [1.0; 3], title: None });
        cache_put(key, Cached::Baked(lut.clone()));
        Some(lut)
    }

    /// For every point of the output grid: what the Amount blends between, in the table's
    /// encoding, and the matrix back to linear output RGB.
    fn grid_ends(&self, lut: &Lut3d, to_out: &[[f32; 3]; 3]) -> GridEnds {
        let to_out = Mat3(to_out.map(|r| r.map(f64::from)));
        let out_to_2020 = to_out.inverse().unwrap_or(Mat3::IDENTITY);
        let space = self.primaries.space();
        let into = REC2020.to_space(&space).mul(&out_to_2020);
        let back = to_out.mul(&space.to_space(&REC2020));
        // at least the table's own resolution, and never coarser than a usual .cube LUT
        let n = self.size.clamp(33, 65);
        let d = (n - 1) as f64;
        let pairs = (0..n * n * n)
            .into_par_iter()
            .map(|i| {
                let e = [i % n, i / n % n, i / (n * n)].map(|x| x as f64 / d);
                let t = into.apply(e.map(srgb_dec)).map(|x| self.transfer.encode(x));
                self.ends(lut, t)
            })
            .collect();
        GridEnds { n, pairs, back }
    }
}

struct GridEnds {
    n: usize,
    pairs: Vec<([f64; 3], [f64; 3])>,
    back: Mat3,
}

/// Most bytes the shared cache of decoded tables and their bakes holds (a decoded 64-point table
/// is about 3 MB, a 65-point grid's ends about 13 MB, a baked LUT about 3 MB).
pub const CACHE_BUDGET: usize = 96 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheKey {
    /// A table's decoded values (by its content).
    Table(u64),
    /// A table's grid ends for an output matrix.
    Ends(u64, [[u32; 3]; 3]),
    /// A baked LUT for an output matrix and an Amount.
    Baked(u64, [[u32; 3]; 3], u64),
}

#[derive(Clone)]
enum Cached {
    Table(Arc<Lut3d>),
    Ends(Arc<GridEnds>),
    Baked(Arc<Lut3d>),
}

impl Cached {
    fn bytes(&self) -> usize {
        let lut = |l: &Lut3d| l.data.len().saturating_mul(std::mem::size_of::<[f32; 3]>());
        match self {
            Cached::Table(l) | Cached::Baked(l) => lut(l),
            Cached::Ends(e) => e.pairs.len().saturating_mul(std::mem::size_of::<([f64; 3], [f64; 3])>()),
        }
        .saturating_add(64)
    }
}

/// The shared cache: entries with their last use, least recently used first out.
#[derive(Default)]
struct Cache {
    entries: Vec<(CacheKey, Cached, u64)>,
    bytes: usize,
    tick: u64,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);

fn cache_get(key: &CacheKey) -> Option<Cached> {
    let mut c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    c.tick = c.tick.wrapping_add(1);
    let tick = c.tick;
    let e = c.entries.iter_mut().find(|e| e.0 == *key)?;
    e.2 = tick;
    Some(e.1.clone())
}

fn cache_put(key: CacheKey, value: Cached) {
    let size = value.bytes();
    // (more than the whole budget: used once, not kept)
    if size > CACHE_BUDGET {
        return;
    }
    let mut c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    c.tick = c.tick.wrapping_add(1);
    let tick = c.tick;
    if let Some(i) = c.entries.iter().position(|e| e.0 == key) {
        let old = c.entries.swap_remove(i);
        c.bytes = c.bytes.saturating_sub(old.1.bytes());
    }
    while c.bytes.saturating_add(size) > CACHE_BUDGET {
        let Some(i) = c.entries.iter().enumerate().min_by_key(|(_, e)| e.2).map(|(i, _)| i) else { break };
        let old = c.entries.swap_remove(i);
        c.bytes = c.bytes.saturating_sub(old.1.bytes());
    }
    c.entries.push((key, value, tick));
    c.bytes = c.bytes.saturating_add(size);
}

/// What the shared cache holds now: (bytes, entries).
pub fn cache_usage() -> (usize, usize) {
    let c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    (c.bytes, c.entries.len())
}

impl ColorTable {
    /// A table read from `text` with these facts (see [`decode`]).
    pub(crate) fn from_parts(
        text: &str,
        size: usize,
        primaries: TablePrimaries,
        transfer: TableTransfer,
        gamut: Gamut,
        amount: [f64; 2],
    ) -> ColorTable {
        let mut h = crate::imported::Fnv::new();
        h.str(text);
        ColorTable { text: Arc::from(text), size, primaries, transfer, gamut, amount, content: h.finish() }
    }
}
