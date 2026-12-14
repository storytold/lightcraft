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

mod batch;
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

/// A [`ColorTable`] as plain data ([`ColorTable::parts`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TableParts {
    text: String,
    amount: [f64; 2],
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
    /// A 128-bit digest of `text` (stable across runs): what [`Self::fingerprint`] is made from. The in-memory
    /// cache is keyed by the text itself, never by a digest, so two tables can't share an entry.
    content: u128,
}

impl ColorTable {
    /// A fingerprint of the table's content (stable across runs), for render cache keys: a 128-bit digest, so a table
    /// crafted to share another's fingerprint is out of reach.
    pub fn fingerprint(&self) -> u128 {
        let mut h = crate::imported::Digest::new();
        h.str("color-table-v3").u128(self.content).u64(self.size as u64);
        h.u64(self.primaries as u64).u64(self.transfer as u64).u64(self.gamut as u64).f64(self.amount[0]).f64(self.amount[1]);
        h.finish()
    }

    /// Its text and Amount range ([`TableParts`]): what crosses to a render worker. [`ColorTable::from_parts_checked`]
    /// reads the same table back.
    pub fn parts(&self) -> TableParts {
        TableParts { text: self.text.to_string(), amount: self.amount }
    }

    /// The table [`Self::parts`] was taken from: its text read again ([`decode`]), with the Amount range it had (a
    /// profile without an Amount narrows it to full strength).
    pub fn from_parts_checked(p: TableParts) -> Result<ColorTable, String> {
        let mut t = decode(&p.text)?;
        t.amount = p.amount;
        Ok(t)
    }

    /// Whether its values are in the shared cache now (decoded by a render, and not pushed out since).
    pub fn is_decoded(&self) -> bool {
        matches!(cache_peek(&CacheKey::Table(self.text.clone())), Some(Cached::Table(_)))
    }

    /// Why its values couldn't be decoded when a render first needed them (`None`: they could, or no render has
    /// needed them yet). Its facts were checked when it was read ([`decode`]), so this is not expected; a table it
    /// happens to stays failed (it isn't decoded again for every render) and renders without it.
    pub fn decode_error(&self) -> Option<String> {
        let failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
        failed.iter().find(|(t, _)| *t == self.text).map(|(_, e)| e.to_string())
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
    /// (the first render that needs them) or taken from the cache. `None`: they don't decode
    /// ([`Self::decode_error`] says why; the render goes on without the table).
    pub fn lut(&self) -> Option<Arc<Lut3d>> {
        let key = CacheKey::Table(self.text.clone());
        if let Some(Cached::Table(l)) = cache_get(&key) {
            return Some(l);
        }
        if self.decode_error().is_some() {
            return None;
        }
        // decoded outside the cache's lock
        match decode::decode_values(&self.text) {
            Ok(lut) => {
                let lut = Arc::new(lut);
                cache_put(key, Cached::Table(lut.clone()));
                Some(lut)
            }
            Err(e) => {
                let mut failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
                if failed.len() < MAX_FAILED && !failed.iter().any(|(t, _)| *t == self.text) {
                    failed.push((self.text.clone(), Arc::from(e.as_str())));
                }
                None
            }
        }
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
    ///
    /// `top` is the brightest linear output the LUT must cover: 1 (SDR white) unless an HDR render
    /// keeps what a table that clips gives above it ([`Self::domain`]); then its grid reaches past
    /// SDR white as far as the table's own space does (at most `top`), so a colour inside that
    /// space keeps its headroom and only one outside it is clipped (in the table's space, at each
    /// grid point, never in the output space first).
    /// Results are kept in the shared cache: an Amount drag re-blends without looking the table up
    /// again. Nothing is computed under the cache's lock (two threads may compute the same result
    /// once each; the second one kept wins), so bakes on several threads, and bakes from inside the
    /// thread pool the work itself runs on, never wait on one another. `None`: the table's text no
    /// longer decodes.
    pub fn bake(&self, to_out: &[[f32; 3]; 3], k: f64, top: f32) -> Option<Arc<Lut3d>> {
        let m = to_out.map(|r| r.map(f32::to_bits));
        let dom = self.domain(to_out, top);
        let m = (m, dom.map(f32::to_bits));
        let key = CacheKey::Baked(self.text.clone(), m, k.to_bits());
        if let Some(Cached::Baked(l)) = cache_get(&key) {
            return Some(l);
        }
        let ends_key = CacheKey::Ends(self.text.clone(), m);
        let ends = if let Some(Cached::Ends(e)) = cache_get(&ends_key) {
            e
        } else {
            let lut = self.lut()?;
            let e = Arc::new(self.grid_ends(&lut, to_out, dom));
            cache_put(ends_key, Cached::Ends(e.clone()));
            e
        };
        #[cfg(test)]
        computing::now();
        let (n, back, clip, transfer) = (ends.n, ends.back, self.gamut == Gamut::Clip, self.transfer);
        let mut data = vec![[0f32; 3]; ends.pairs.len()];
        data.par_chunks_mut(batch::BATCH)
            .zip(ends.pairs.par_chunks(batch::BATCH))
            .for_each(|(out, pairs)| batch::bake_batch(pairs, out, k, clip, transfer, &back));
        let lut = Arc::new(Lut3d { size: n, data, domain_min: [0.0; 3], domain_max: dom, title: None });
        cache_put(key, Cached::Baked(lut.clone()));
        Some(lut)
    }

    /// [`Self::bake`]'s values worked out one grid point at a time with the platform's `powf` (as bakes were before
    /// [`batch`]), not cached: what checks compare the bake with.
    #[cfg(test)]
    pub(crate) fn bake_per_point(&self, to_out: &[[f32; 3]; 3], k: f64, top: f32) -> Option<Lut3d> {
        let dom = self.domain(to_out, top);
        let ends = self.grid_ends(&*self.lut()?, to_out, dom);
        let data = ends
            .pairs
            .iter()
            .map(|(b, t)| {
                let mut v: [f64; 3] = std::array::from_fn(|i| b[i] + (t[i] - b[i]) * k);
                if self.gamut == Gamut::Clip {
                    v = v.map(|x| x.clamp(0.0, 1.0));
                }
                let lin = ends.back.apply(v.map(|x| self.transfer.decode(x)));
                lin.map(|x| {
                    let e = srgb_enc(x) as f32;
                    if e.is_finite() { e } else { 0.0 }
                })
            })
            .collect();
        Some(Lut3d { size: ends.n, data, domain_min: [0.0; 3], domain_max: dom, title: None })
    }

    /// The encoded output values a bake covers, per channel (from 0): SDR white (1) when `top` is 1
    /// or less, else as far as the brightest colour of the table's own space reaches in that
    /// channel of the output (the most of each row of the matrix from the table's linear RGB to
    /// the output's, over the table's cube), at most `top`, never below 1. Clipping in the output
    /// space before the table (the grid's 0–1) would flatten an HDR colour the table's space holds.
    pub fn domain(&self, to_out: &[[f32; 3]; 3], top: f32) -> [f32; 3] {
        if top.is_nan() || top <= 1.0 || self.gamut != Gamut::Clip {
            return [1.0; 3];
        }
        let to_out = Mat3(to_out.map(|r| r.map(f64::from)));
        let back = to_out.mul(&self.primaries.space().to_space(&REC2020));
        let white = self.transfer.decode(1.0);
        std::array::from_fn(|i| {
            let reach = back.0[i].iter().map(|v| v.max(0.0)).sum::<f64>() * white;
            let reach = if reach.is_finite() { reach.min(f64::from(top)) } else { 1.0 };
            (srgb_enc(reach) as f32).max(1.0)
        })
    }

    /// For every point of the output grid (over `dom`, see [`Self::domain`]): what the Amount
    /// blends between, in the table's encoding, and the matrix back to linear output RGB.
    fn grid_ends(&self, lut: &Lut3d, to_out: &[[f32; 3]; 3], dom: [f32; 3]) -> GridEnds {
        let to_out = Mat3(to_out.map(|r| r.map(f64::from)));
        let out_to_2020 = to_out.inverse().unwrap_or(Mat3::IDENTITY);
        let space = self.primaries.space();
        let into = REC2020.to_space(&space).mul(&out_to_2020);
        let back = to_out.mul(&space.to_space(&REC2020));
        // at least the table's own resolution, and never coarser than a usual .cube LUT
        let lower = self.size.clamp(LOWER_MIN + 1, LOWER_MAX + 1) - 1;
        // past SDR white ([`hdr_grid`]): the same points up to SDR white as an SDR bake, so a colour in SDR range
        // renders the same in an HDR render as in an SDR one, and above it as many cells as the bake's reach past SDR
        // white needs ([`hdr_cells_above`])
        let two = hdr_grid(&dom);
        let n = if two { lower + hdr_cells_above(lower, &dom) + 1 } else { lower + 1 };
        let knee = if two { lower } else { n - 1 };
        let pairs = (0..n * n * n)
            .into_par_iter()
            .map(|i| {
                let e = [i % n, i / n % n, i / (n * n)];
                let e: [f64; 3] = std::array::from_fn(|c| grid_value(e[c], n, knee, dom[c], two));
                let t = into.apply(e.map(srgb_dec)).map(|x| self.transfer.encode(x));
                self.ends(lut, t)
            })
            .collect();
        GridEnds { n, pairs, back }
    }
}

/// Whether a bake over `dom` ([`ColorTable::domain`]) reaches past SDR white: then its grid has two segments per
/// axis, the SDR bake's points up to SDR white and coarser ones above it ([`grid_value`], [`hdr_axis`]).
pub(crate) fn hdr_grid(dom: &[f32; 3]) -> bool {
    dom.iter().any(|d| *d > 1.0)
}

/// The fewest and most cells of a bake's grid per axis up to SDR white ([`ColorTable::grid_ends`]: the table's own
/// resolution, never coarser than a usual `.cube` LUT, never finer than 64 cells).
const LOWER_MIN: usize = 32;
const LOWER_MAX: usize = 64;
/// The fewest cells of a two-segment grid above SDR white.
const ABOVE_MIN: usize = 2;

/// How many cells per axis a two-segment grid ([`hdr_grid`]) whose SDR segment has `lower` cells has above SDR white,
/// for a bake over `dom` ([`ColorTable::domain`]): as many as the farthest reach past SDR white takes at the SDR
/// segment's spacing, at least [`ABOVE_MIN`], at most half of `lower` (a reach past 1.5 is spaced more coarsely).
/// A bake's cost grows with the cube of its points, and a table's space usually reaches little past the output's SDR
/// white (a Rec. 2020 table in sRGB about a quarter of SDR white in red, less in green and blue).
pub(crate) fn hdr_cells_above(lower: usize, dom: &[f32; 3]) -> usize {
    let reach = dom.iter().fold(0f32, |m, d| m.max(d - 1.0));
    let cells = (f64::from(reach.max(0.0)) * lower as f64).ceil();
    let most = lower.div_ceil(2).max(ABOVE_MIN);
    if cells.is_finite() { (cells as usize).clamp(ABOVE_MIN, most) } else { most }
}

/// How many of a bake's `n - 1` cells per axis lie below SDR white, for a bake over `dom`: the SDR segment of a
/// two-segment grid ([`ColorTable::grid_ends`] makes `n - 1 = lower + hdr_cells_above(lower, dom)`, which grows with
/// `lower`, and this gives `lower` back), else all of them. The CPU render ([`crate::finish::lut_hdr`]) and the GPU
/// one (`LUT_KNEE`) place a colour on the grid with it.
pub fn hdr_knee(n: usize, dom: &[f32; 3]) -> usize {
    let cells = n.saturating_sub(1);
    if !hdr_grid(dom) {
        return cells;
    }
    (LOWER_MIN..=LOWER_MAX).find(|lower| lower.saturating_add(hdr_cells_above(*lower, dom)) == cells).unwrap_or(cells)
}

/// The encoded value grid point `j` of `n` (per axis) stands for in a bake over `dom`: evenly spaced over 0–`dom`
/// when the bake stays within SDR white, else (`two`, [`hdr_grid`]) evenly up to SDR white at `knee` ([`hdr_knee`])
/// and evenly from there to `dom` (an axis whose `dom` is SDR white repeats it above the knee).
fn grid_value(j: usize, n: usize, knee: usize, dom: f32, two: bool) -> f64 {
    let (j, last, dom) = (j as f64, n.saturating_sub(1).max(1) as f64, f64::from(dom));
    if !two {
        return j / last * dom;
    }
    let knee = knee as f64;
    if j <= knee { j / knee.max(1.0) } else { 1.0 + (j - knee) / (last - knee).max(1.0) * (dom - 1.0) }
}

/// Where encoded value `c` (0–`dom`) lies on the even axis a LUT of `n` points over 0–`dom` is sampled on, for a bake
/// with two segments ([`hdr_grid`]) meeting at `knee` ([`hdr_knee`]): the point of [`grid_value`]'s grid it falls on,
/// as the even grid places it. The render takes a colour there before the LUT looks it up (on the CPU here, on the
/// GPU in `finish.wgsl`).
pub(crate) fn hdr_axis(c: f32, n: u32, knee: u32, dom: f32) -> f32 {
    let last = n.saturating_sub(1).max(1) as f32;
    let knee = knee as f32;
    let at = if c <= 1.0 || dom <= 1.0 { c.clamp(0.0, 1.0) * knee } else { knee + (c - 1.0) / (dom - 1.0) * (last - knee) };
    at / last * dom
}

struct GridEnds {
    n: usize,
    pairs: Vec<([f64; 3], [f64; 3])>,
    back: Mat3,
}

/// Most bytes the shared cache of decoded tables and their bakes holds (a decoded 64-point table
/// is about 3 MB, a 65-point grid's ends about 13 MB and a baked LUT about 3 MB; an HDR bake's
/// grid, [`hdr_grid`], at most 97 points: about 44 MB and 11 MB).
pub const CACHE_BUDGET: usize = 96 << 20;

/// What the cache holds an entry for: keyed by the table's whole text (shared, compared by content on lookup, at
/// once when it is the same allocation), so no two tables can ever share an entry, whatever their text.
#[derive(Clone, PartialEq, Eq)]
enum CacheKey {
    /// A table's decoded values.
    Table(Arc<str>),
    /// A table's grid ends for an output matrix and the grid's domain ([`ColorTable::domain`]).
    Ends(Arc<str>, ([[u32; 3]; 3], [u32; 3])),
    /// A baked LUT for an output matrix, the grid's domain and an Amount.
    Baked(Arc<str>, ([[u32; 3]; 3], [u32; 3]), u64),
}

impl CacheKey {
    /// What the key keeps alive: its table text, charged to every entry that holds it (an entry
    /// may be the text's last holder once the profile is gone, so the budget bounds texts too).
    fn bytes(&self) -> usize {
        let text = match self {
            CacheKey::Table(t) | CacheKey::Ends(t, _) | CacheKey::Baked(t, ..) => t.len(),
        };
        text.saturating_add(std::mem::size_of::<CacheKey>())
    }
}

/// What an entry is charged against [`CACHE_BUDGET`]: its value and its key.
fn entry_bytes(key: &CacheKey, value: &Cached) -> usize {
    key.bytes().saturating_add(value.bytes())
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

/// Tables whose values didn't decode when a render first needed them, and why (kept apart from the cache, so a
/// failure is remembered, and said, once: never pushed out and decoded again for every render). At most
/// [`MAX_FAILED`]; a table its facts were checked for ([`decode`]) isn't expected here at all.
static FAILED: LazyLock<Mutex<Vec<(Arc<str>, Arc<str>)>>> = LazyLock::new(Default::default);
const MAX_FAILED: usize = 64;

fn cache_get(key: &CacheKey) -> Option<Cached> {
    let mut c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    c.tick = c.tick.wrapping_add(1);
    let tick = c.tick;
    let e = c.entries.iter_mut().find(|e| e.0 == *key)?;
    e.2 = tick;
    Some(e.1.clone())
}

/// [`cache_get`] without counting as a use.
fn cache_peek(key: &CacheKey) -> Option<Cached> {
    let c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    c.entries.iter().find(|e| e.0 == *key).map(|e| e.1.clone())
}

fn cache_put(key: CacheKey, value: Cached) {
    let size = entry_bytes(&key, &value);
    // (more than the whole budget: used once, not kept)
    if size > CACHE_BUDGET {
        return;
    }
    let mut c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    c.tick = c.tick.wrapping_add(1);
    let tick = c.tick;
    if let Some(i) = c.entries.iter().position(|e| e.0 == key) {
        let old = c.entries.swap_remove(i);
        c.bytes = c.bytes.saturating_sub(entry_bytes(&old.0, &old.1));
    }
    while c.bytes.saturating_add(size) > CACHE_BUDGET {
        let Some(i) = c.entries.iter().enumerate().min_by_key(|(_, e)| e.2).map(|(i, _)| i) else { break };
        let old = c.entries.swap_remove(i);
        c.bytes = c.bytes.saturating_sub(entry_bytes(&old.0, &old.1));
    }
    c.entries.push((key, value, tick));
    c.bytes = c.bytes.saturating_add(size);
}

/// What the shared cache holds now: (bytes, entries).
pub fn cache_usage() -> (usize, usize) {
    let c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    (c.bytes, c.entries.len())
}

/// What the shared cache keeps alive now, counted afresh from its entries (not from its own tally): each entry's
/// value and key text.
#[cfg(test)]
pub(crate) fn cache_retained() -> usize {
    let c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    c.entries.iter().map(|(k, v, _)| entry_bytes(k, v)).sum()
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
        let mut h = crate::imported::Digest::new();
        h.str(text);
        let content = h.finish();
        #[cfg(test)]
        let content = computing::digest(content);
        ColorTable { text: Arc::from(text), size, primaries, transfer, gamut, amount, content }
    }
}

/// A test's look inside a bake while it computes (on the thread that bakes, before the bake's work).
#[cfg(test)]
pub(crate) mod computing {
    use std::cell::RefCell;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    }

    /// Run `f` (once) the next time a bake on this thread computes.
    pub(crate) fn on_next(f: impl FnOnce() + 'static) {
        HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    }

    thread_local! {
        static DIGEST: std::cell::Cell<Option<u128>> = const { std::cell::Cell::new(None) };
    }

    /// Tables read on this thread from now on get digest `d` whatever their text (`None`: their own): two tables
    /// whose digests collide, as a crafted text could make a weaker one do.
    pub(crate) fn force_digest(d: Option<u128>) {
        DIGEST.with(|c| c.set(d));
    }

    pub(super) fn digest(own: u128) -> u128 {
        DIGEST.with(|c| c.get()).unwrap_or(own)
    }

    thread_local! {
        static COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    /// How many bakes this thread has computed (not served from the cache).
    pub(crate) fn count() -> usize {
        COUNT.with(std::cell::Cell::get)
    }

    pub(super) fn now() {
        COUNT.with(|c| c.set(c.get().saturating_add(1)));
        if let Some(f) = HOOK.with(|h| h.borrow_mut().take()) {
            f();
        }
    }
}
