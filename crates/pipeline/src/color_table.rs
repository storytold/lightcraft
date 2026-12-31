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

use crate::finish::gamut_to;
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

    /// The file's code for this transfer curve (the inverse of [`Self::from_code`]).
    pub fn code(self) -> u32 {
        match self {
            TableTransfer::Srgb => 1,
            TableTransfer::Gamma18 => 2,
            TableTransfer::Gamma22 => 3,
            TableTransfer::Rec2020 => 4,
        }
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

/// Where a table's values come from: what the cache knows it by.
#[derive(Clone, Debug)]
enum Values {
    /// The text they are decoded from.
    Text(Arc<str>),
    /// A `.cube` LUT, as it is, and whether the render's output map keeps saturation
    /// ([`crate::finish::FinishParams::keep_saturation`]): it is part of what the bake's colours are.
    Cube(Arc<Lut3d>, bool),
}

impl PartialEq for Values {
    /// Texts by what they say, LUTs by being the same one (which a holder keeps alive, so no other takes its place).
    fn eq(&self, other: &Values) -> bool {
        match (self, other) {
            (Values::Text(a), Values::Text(b)) => a == b,
            (Values::Cube(a, x), Values::Cube(b, y)) => x == y && Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for Values {}

impl Values {
    fn bytes(&self) -> usize {
        match self {
            Values::Text(t) => t.len(),
            Values::Cube(l, _) => lut_bytes(l),
        }
    }
}

/// What a LUT keeps allocated: its samples' whole vector (spare capacity included) and its title, which a cache key
/// that holds the LUT keeps alive with it.
fn lut_bytes(l: &Lut3d) -> usize {
    let title = l.title.as_ref().map_or(0, String::capacity);
    l.data.capacity().saturating_mul(std::mem::size_of::<[f32; 3]>()).saturating_add(title)
}

/// A profile's colour table: what it is (its space, curve, gamut rule and Amount range) and the
/// text it is decoded from. The table's values aren't held here: they are decoded when a render
/// needs them and kept, with what renders bake from them, in one cache bounded by bytes across all
/// tables ([`CACHE_BUDGET`]), so a library with many profiles holds only the tables in use.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorTable {
    /// The table's text (the value of `crs:Table_<id>`), shared, or the LUT it was made of ([`Self::of_cube`]).
    values: Values,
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
    /// The cache its values and bakes are kept in ([`TableCache`]): the process's one shared cache. (Not part of what
    /// the table is: two tables of the same text are equal whatever cache they use.)
    cache: TableCache,
}

impl ColorTable {
    /// A `.cube` LUT as a colour table, for an SDR render whose output isn't sRGB and that bakes it (else, and in HDR:
    /// [`ContinueSpace`]). The format doesn't say which space a LUT is for, so every one is read as sRGB: the photo
    /// then has the same look in every output space. Outside sRGB, a colour gets what the colour an sRGB render maps it
    /// to gets, and the rest as far as the LUT keeps the colour ([`continued`]): an identity LUT leaves such a colour as
    /// it is, and a black-and-white one gives the grey it gives in sRGB, without a tint. (What a table of this kind does
    /// outside 0–1 of its space is never read from its [`Self::gamut`].)
    pub(crate) fn of_cube(lut: Arc<Lut3d>, keep_saturation: bool) -> ColorTable {
        ColorTable {
            size: lut.size,
            values: Values::Cube(lut, keep_saturation),
            primaries: TablePrimaries::Srgb,
            transfer: TableTransfer::Srgb,
            gamut: Gamut::Extend,
            amount: [0.0, 2.0],
            content: 0,
            cache: default_cache(),
        }
    }

    /// Whether this is a `.cube` LUT's table ([`Self::of_cube`]), whose colours outside sRGB are carried on by
    /// [`continued`] instead of by its [`Self::gamut`].
    fn is_cube(&self) -> bool {
        matches!(self.values, Values::Cube(..))
    }

    /// A fingerprint of the table's content (stable across runs), for render cache keys: a 128-bit digest, so a table
    /// crafted to share another's fingerprint is out of reach.
    pub fn fingerprint(&self) -> u128 {
        let mut h = crate::imported::Digest::new();
        h.str("color-table-v3").u128(self.content).u64(self.size as u64);
        h.u64(self.primaries as u64).u64(self.transfer as u64).u64(self.gamut as u64).f64(self.amount[0]).f64(self.amount[1]);
        h.finish()
    }

    /// Its text and Amount range ([`TableParts`]): what crosses to a render worker. [`ColorTable::from_parts_checked`]
    /// reads the same table back. (A LUT's has no text: it is made where it renders, never sent.)
    pub fn parts(&self) -> TableParts {
        let text = if let Values::Text(t) = &self.values { t.to_string() } else { String::new() };
        TableParts { text, amount: self.amount }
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
        matches!(self.cache.peek(&CacheKey::Table(self.values.clone())), Some(Cached::Table(_)))
    }

    /// Why its values couldn't be decoded when a render first needed them (`None`: they could, or no render has
    /// needed them yet). Its facts were checked when it was read ([`decode`]), so this is not expected; a table it
    /// happens to stays failed (it isn't decoded again for every render) and renders without it.
    pub fn decode_error(&self) -> Option<String> {
        let Values::Text(text) = &self.values else { return None };
        let failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
        failed.iter().find(|(t, _)| t == text).map(|(_, e)| e.to_string())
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
        let text = match &self.values {
            Values::Cube(l, _) => return Some(l.clone()),
            Values::Text(t) => t,
        };
        let key = CacheKey::Table(self.values.clone());
        if let Some(Cached::Table(l)) = self.cache.get(&key) {
            return Some(l);
        }
        if self.decode_error().is_some() {
            return None;
        }
        // decoded outside the cache's lock
        match decode::decode_values(text) {
            Ok(lut) => {
                let lut = Arc::new(lut);
                self.cache.put(key, Cached::Table(lut.clone()));
                Some(lut)
            }
            Err(e) => {
                let mut failed = FAILED.lock().unwrap_or_else(PoisonError::into_inner);
                if failed.len() < MAX_FAILED && !failed.iter().any(|(t, _)| t == text) {
                    failed.push((text.clone(), Arc::from(e.as_str())));
                }
                None
            }
        }
    }

    /// The table applied at Amount `k` to `c`, encoded in its own space.
    pub fn apply_encoded(&self, c: [f64; 3], k: f64) -> [f64; 3] {
        let Some(lut) = self.lut() else { return c };
        let (base, target) = self.ends(&lut, c, k);
        let out: [f64; 3] = std::array::from_fn(|i| base[i] + (target[i] - base[i]) * k);
        match self.gamut {
            Gamut::Clip => out.map(|v| v.clamp(0.0, 1.0)),
            Gamut::Extend => out,
        }
    }

    /// What the Amount blends between, for an encoded input `c`: (at 0, at 1). A `.cube` LUT's ([`Self::of_cube`]) are
    /// both what it gives at Amount `k`: what is cut depends on it. (It looks the LUT up once, in [`continued`].)
    fn ends(&self, lut: &Lut3d, c: [f64; 3], k: f64) -> ([f64; 3], [f64; 3]) {
        if let Values::Cube(_, keep) = self.values {
            let v = continued(lut, c, k, 1.0, [0.0; 3], keep);
            return (v, v);
        }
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
        let (lo, dom) = (self.domain_below(to_out, top), self.domain(to_out, top));
        let m = (m, lo.map(f32::to_bits), dom.map(f32::to_bits));
        let key = CacheKey::Baked(self.values.clone(), m, k.to_bits());
        if let Some(Cached::Baked(l)) = self.cache.get(&key) {
            return Some(l);
        }
        // (a LUT's are for one Amount only: [`Self::ends`])
        let ends_key = (!self.is_cube()).then(|| CacheKey::Ends(self.values.clone(), m));
        let ends = if let Some(Cached::Ends(e)) = ends_key.as_ref().and_then(|key| self.cache.get(key)) {
            e
        } else {
            let lut = self.lut()?;
            let e = Arc::new(self.grid_ends(&lut, to_out, (lo, dom), k));
            if let Some(key) = ends_key {
                self.cache.put(key, Cached::Ends(e.clone()));
            }
            e
        };
        #[cfg(test)]
        computing::now();
        let (n, back, clip, transfer) = (ends.n, ends.back, self.gamut == Gamut::Clip, self.transfer);
        let mut data = vec![[0f32; 3]; ends.pairs.len()];
        data.par_chunks_mut(batch::BATCH)
            .zip(ends.pairs.par_chunks(batch::BATCH))
            .for_each(|(out, pairs)| batch::bake_batch(pairs, out, k, clip, transfer, &back));
        if self.is_cube() {
            at_amount(&mut data, (n, lo, dom), k);
        }
        let lut = Arc::new(Lut3d { size: n, data, domain_min: lo, domain_max: dom, title: None });
        self.cache.put(key, Cached::Baked(lut.clone()));
        Some(lut)
    }

    /// A `.cube` LUT ([`Self::of_cube`]) baked for `to_out` at Amount `k` and the Amount to blend the result with, for
    /// an SDR render: [`Self::bake`] already has the Amount in the LUT's values, made so that blending at `k` gives the
    /// same colours ([`at_amount`]), and keeps that final LUT in the cache under the matrix and Amount, so a render
    /// with the same parameters neither bakes nor rewrites it again.
    pub(crate) fn bake_cube(&self, to_out: &[[f32; 3]; 3], k: f32) -> Option<(Arc<Lut3d>, f32)> {
        let lut = self.bake(to_out, f64::from(k), 1.0)?;
        // (below [`DIRECT_BELOW`] the values aren't rewritten: they are the blend already, used as they are)
        Some((lut, if f64::from(k) < DIRECT_BELOW { 1.0 } else { k }))
    }

    /// [`Self::bake`]'s values worked out one grid point at a time with the platform's `powf` (as bakes were before
    /// [`batch`]), not cached: what checks compare the bake with.
    #[cfg(test)]
    pub(crate) fn bake_per_point(&self, to_out: &[[f32; 3]; 3], k: f64, top: f32) -> Option<Lut3d> {
        let (lo, dom) = (self.domain_below(to_out, top), self.domain(to_out, top));
        let ends = self.grid_ends(&*self.lut()?, to_out, (lo, dom), k);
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
        Some(Lut3d { size: ends.n, data, domain_min: lo, domain_max: dom, title: None })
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

    /// The encoded output values a bake covers below 0, per channel (0 or less): 0 when `top` is 1 or less (an SDR
    /// render, or a profile made for SDR only) or the table extends its space, else as far down as a colour of the
    /// table's own space reaches in that channel of the output (the least of each row of the matrix from the table's
    /// linear RGB to the output's, over the table's cube: a colour of a wider space than the output's has negative
    /// output components), at least `-top`. With [`Self::domain`] it is everything the table's space holds in the
    /// output: an HDR colour inside it reaches the table as it is, never clamped in the output space first.
    pub fn domain_below(&self, to_out: &[[f32; 3]; 3], top: f32) -> [f32; 3] {
        if top.is_nan() || top <= 1.0 || self.gamut != Gamut::Clip {
            return [0.0; 3];
        }
        let to_out = Mat3(to_out.map(|r| r.map(f64::from)));
        let back = to_out.mul(&self.primaries.space().to_space(&REC2020));
        let white = self.transfer.decode(1.0);
        std::array::from_fn(|i| {
            let reach = back.0[i].iter().map(|v| v.min(0.0)).sum::<f64>() * white;
            let reach = if reach.is_finite() { reach.max(-f64::from(top)) } else { 0.0 };
            // (a reach too small to matter keeps the grid as it was: no segment below 0)
            let e = srgb_enc(reach) as f32;
            if e < -1e-4 { e } else { 0.0 }
        })
    }

    /// For every point of the output grid (over `lo`–`dom`, see [`Self::domain_below`] and [`Self::domain`]): what
    /// the Amount `k` blends between ([`Self::ends`]), in the table's encoding, and the matrix back to linear output RGB.
    fn grid_ends(&self, lut: &Lut3d, to_out: &[[f32; 3]; 3], (lo, dom): ([f32; 3], [f32; 3]), k: f64) -> GridEnds {
        let to_out = Mat3(to_out.map(|r| r.map(f64::from)));
        let out_to_2020 = to_out.inverse().unwrap_or(Mat3::IDENTITY);
        let space = self.primaries.space();
        let into = REC2020.to_space(&space).mul(&out_to_2020);
        let back = to_out.mul(&space.to_space(&REC2020));
        // at least the table's own resolution, and never coarser than a usual .cube LUT
        // (a LUT's bake is what an export differs from the sRGB one by, so it gets the finest grid)
        let least = if matches!(self.values, Values::Cube(..)) { LOWER_MAX } else { LOWER_MIN };
        let lower = self.size.clamp(least + 1, LOWER_MAX + 1) - 1;
        // past SDR white or below 0 ([`hdr_grid`]): the same points from 0 to SDR white as an SDR bake, so a colour in
        // SDR range renders the same in an HDR render as in an SDR one, and beyond them as many cells as the bake's
        // reach past SDR white and below 0 needs ([`hdr_cells_above`], [`hdr_cells_below`])
        let two = hdr_grid(&lo, &dom);
        let (below, above) = if two { (hdr_cells_below(lower, &lo, &dom), hdr_cells_above(lower, &dom)) } else { (0, 0) };
        let n = below + lower + above + 1;
        let knees = (below, below + lower);
        let pairs = (0..n * n * n)
            .into_par_iter()
            .map(|i| {
                let e = [i % n, i / n % n, i / (n * n)];
                let e: [f64; 3] = std::array::from_fn(|c| grid_value(e[c], n, knees, (lo[c], dom[c])));
                let t = into.apply(e.map(srgb_dec)).map(|x| self.transfer.encode(x));
                self.ends(lut, t, k)
            })
            .collect();
        GridEnds { n, pairs, back }
    }
}

/// The matrices between the output's linear RGB and a colour table's ([`ColorTable::clip_space`]): what an HDR render
/// holds a colour to the table's space with before a table that clips looks it up ([`Self::hold`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClipSpace {
    /// Linear output RGB to the table's linear RGB.
    pub into: [[f32; 3]; 3],
    /// The table's linear RGB to linear output RGB.
    pub back: [[f32; 3]; 3],
}

impl ClipSpace {
    /// Encoded output colour `e` (the sRGB curve, odd-symmetric) held to the table's space: taken to the table's linear
    /// RGB, clamped to its cube (0 to the table's white: what the table clips its input to, [`Gamut::Clip`]) and taken
    /// back. A colour the table's space holds comes back as it is; one outside it comes back as the colour the table
    /// clips it to, which lies inside the bake's domain ([`ColorTable::domain_below`], [`ColorTable::domain`]: the
    /// table's cube in the output). Clamping each output channel to that domain instead clips in the output space
    /// first, and gives another colour (an sRGB red of 3, linear, keeps Rec. 2020 green 0.207 here, 0.115 that way).
    /// The GPU does the same (`lut_hold` in `finish.wgsl`).
    pub fn hold(&self, e: [f32; 3]) -> [f32; 3] {
        let t = self.linear(e).map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        self.encoded(t)
    }

    /// The matrices between the linear output RGB `to_out` takes linear Rec. 2020 to and the linear RGB of `primaries`.
    fn of(primaries: TablePrimaries, to_out: &[[f32; 3]; 3]) -> ClipSpace {
        let to_out = Mat3(to_out.map(|r| r.map(f64::from)));
        let space = primaries.space();
        let into = REC2020.to_space(&space).mul(&to_out.inverse().unwrap_or(Mat3::IDENTITY));
        let back = to_out.mul(&space.to_space(&REC2020));
        ClipSpace { into: into.0.map(|r| r.map(|v| v as f32)), back: back.0.map(|r| r.map(|v| v as f32)) }
    }

    /// Encoded output colour `e` (the sRGB curve, odd-symmetric) in the table's linear RGB.
    fn linear(&self, e: [f32; 3]) -> [f32; 3] {
        crate::default_tone::mul3(&self.into, e.map(|v| lightcraft_color::transfer::srgb_to_linear(v.abs()).copysign(v)))
    }

    /// The table's linear RGB `t` as an encoded output colour: [`Self::linear`] back.
    fn encoded(&self, t: [f32; 3]) -> [f32; 3] {
        crate::default_tone::mul3(&self.back, t).map(|v| lightcraft_color::transfer::linear_to_srgb(v.abs()).copysign(v))
    }
}

/// How far a LUT's result may differ from the colour it was looked up for and still count as leaving it as it is (a
/// few `f32` steps: the lookup's own rounding), and the least squared chroma (distance from grey, squared) a colour has
/// for a hue to keep. `lut_continue` in `finish.wgsl` has the same two.
const UNCHANGED: f64 = 1e-6;
const NO_CHROMA: f64 = 1e-20;

/// Below this Amount (a fraction) a `.cube` LUT isn't baked for an output space but looked up directly in sRGB
/// ([`cube_is_baked`]): its colours then differ from the photo's by less than a part in a million, and the bake's
/// rewrite of its values for the Amount ([`at_amount`]) divides by it.
pub(crate) const DIRECT_BELOW: f64 = 1e-6;

/// The most a baked `.cube` LUT's values may change per unit of its input between neighbouring points
/// ([`grid_resolves`]): the bake's grid lies in the output's encoding, so for colours other than greys a steeper step
/// falls between its points and is smeared over a cell of it.
const STEEPEST: f32 = 4.0;
/// How far (in cells of the bake's grid) a LUT's point may lie from a point of the grid and still be on it.
const ON_GRID: f64 = 1e-3;
/// How far a LUT's value may lie outside 0–1 before the cut there counts.
const PAST_RANGE: f32 = 1e-4;

/// Whether an SDR render to a space other than sRGB bakes the `.cube` LUT `lut` at Amount `k` (a fraction) into a LUT
/// over its output encoding ([`ColorTable::bake_cube`]). It doesn't when the bake couldn't give what the LUT gives in
/// sRGB: an Amount with next to no effect ([`DIRECT_BELOW`]), one above 100 % (which takes colours past black or white,
/// where they are cut between the grid's points), or a LUT the grid can't hold ([`grid_resolves`]). Such a LUT is
/// looked up directly in sRGB, by [`ContinueSpace`].
pub(crate) fn cube_is_baked(lut: &Lut3d, k: f32) -> bool {
    (DIRECT_BELOW..=1.0).contains(&f64::from(k)) && grid_resolves(lut)
}

/// Whether the bake's grid ([`LOWER_MAX`] cells across 0–1) can hold `lut`, on every channel: its cells are no narrower
/// than the grid's, each of its points inside 0–1 is a point of the grid (a bend between two of them would be cut
/// short: the ends of a `DOMAIN_MIN`/`DOMAIN_MAX` span are such points), its values lie within 0–1 (the cut there is
/// a bend too) and none is a step steeper than [`STEEPEST`].
fn grid_resolves(lut: &Lut3d) -> bool {
    let (n, grid) = (lut.size.max(1), LOWER_MAX as f64);
    let cells = n.saturating_sub(1).max(1);
    let on_grid = (0..3).all(|c| {
        let lo = f64::from(lut.domain_min[c]);
        let step = (f64::from(lut.domain_max[c]) - lo) / cells as f64;
        // (a span that isn't a number fails the comparisons: not resolved)
        step.is_finite()
            && step * grid >= 1.0 - ON_GRID
            && (0..n).all(|j| {
                let at = lo + step * j as f64;
                !(at > 0.0 && at < 1.0) || (at * grid - (at * grid).round()).abs() <= ON_GRID
            })
    });
    if !on_grid {
        return false;
    }
    let most: [f32; 3] = std::array::from_fn(|c| STEEPEST * (lut.domain_max[c] - lut.domain_min[c]) / cells as f32);
    lut.data.iter().enumerate().all(|(i, v)| {
        // (to the next point along each axis, red fastest)
        let next = [(1, i % n), (n, i / n % n), (n * n, i / (n * n))];
        v.iter().all(|v| (-PAST_RANGE..=1.0 + PAST_RANGE).contains(v))
            && next.iter().zip(most).all(|(&(stride, at), most)| {
                at + 1 >= n || lut.data.get(i + stride).is_none_or(|w| v.iter().zip(w).all(|(a, b)| (a - b).abs() <= most))
            })
    })
}

/// The values `data` (a `.cube` LUT's bake at Amount `k`, `n` points per axis over `lo`–`hi`: [`ColorTable::bake`]) as
/// those of a LUT that gives the same colours when it is blended at `k`. The part of a colour outside 0–1 (grain near
/// white) then counts as much as it does where the LUT isn't baked, in sRGB. Blending at `k` undoes what the division
/// makes of rounding; below [`DIRECT_BELOW`] (and at 1, where it changes nothing) the values stay.
fn at_amount(data: &mut [[f32; 3]], (n, lo, hi): (usize, [f32; 3], [f32; 3]), k: f64) {
    if k == 1.0 || k < DIRECT_BELOW || n < 2 {
        return;
    }
    let k = k as f32;
    for (i, out) in data.iter_mut().enumerate() {
        let at = [i % n, i / n % n, i / (n * n)];
        *out = std::array::from_fn(|c| {
            let v = lo[c] + (hi[c] - lo[c]) * at[c] as f32 / (n - 1) as f32;
            v + (out[c] - v) / k
        });
    }
}

/// What `lut`, read as sRGB, gives `c` (in its encoding) at Amount `k` ([`ColorTable::of_cube`]) in a render up to
/// linear `peak`: in sRGB what an sRGB render has there, which is cut at 0 and 1 in SDR (`peak` 1) and, in HDR, at 0 and
/// the encoded `peak`, with the part above SDR white carried over. Outside it, what the colour an sRGB render maps `c`
/// to gets, and what that mapping took off `c`, as far as the LUT keeps the colour there. `grain` is what grain added
/// past the colour the LUT is looked up for: an sRGB render cuts the sum, so it is added before the cut.
fn continued(lut: &Lut3d, c: [f64; 3], k: f64, peak: f32, grain: [f64; 3], keep: bool) -> [f64; 3] {
    let sdr = peak <= 1.0;
    let top = if sdr { 1.0 } else { srgb_enc(f64::from(peak)) };
    let inside = c.iter().all(|v| (0.0..=top).contains(v));
    let near = if inside {
        c
    } else {
        let (near, _) = gamut_to(keep, c.map(|v| srgb_dec(v) as f32), crate::OutputSpace::Srgb.luma(), peak.max(1.0));
        near.map(|v| srgb_enc(f64::from(v)).clamp(0.0, top))
    };
    let shown = near.map(|v| v.min(1.0));
    let m = lut.apply(shown.map(|v| v as f32)).map(f64::from);
    let m: [f64; 3] = std::array::from_fn(|i| m[i] + (near[i] - shown[i]));
    // (cut to what sRGB shows, 0 to SDR white or the render's peak, before it goes to another space: a channel an
    // Amount above 100 takes below black is black in sRGB, whatever the other space has room for)
    let out: [f64; 3] = std::array::from_fn(|i| (near[i] + (m[i] - near[i]) * k + grain[i]).clamp(0.0, top));
    if inside {
        return out;
    }
    let hue = |v: [f64; 3]| v.map(|x| x - (v[0] + v[1] + v[2]) / 3.0);
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    // (all of it for the same colour or a stronger one, none for grey or an opposite hue; a LUT that leaves the colour
    // as it is keeps all of it, however little chroma it has: the ratio of two tiny chromas is as noisy as the values
    // are, so that case is decided from the values, and a colour with no chroma at all has no hue to keep)
    let before = dot(hue(near), hue(near));
    let unchanged = (0..3).all(|i| (m[i] - near[i]).abs() <= UNCHANGED);
    let kept = if unchanged {
        1.0
    } else if before > NO_CHROMA {
        (dot(hue(m), hue(near)) / before).clamp(0.0, 1.0)
    } else {
        0.0
    };
    // (at an Amount above 100 no more than all of it goes: the rest never turns into the opposite colour)
    let kept = (1.0 + (kept - 1.0) * k).max(0.0);
    std::array::from_fn(|i| out[i] + (c[i] - near[i]) * kept)
}

/// The space matrices and transfer curve an HDR render uses to apply a [`Gamut::Extend`] colour
/// table directly in its own encoding ([`Self::apply`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExtendSpace {
    /// Linear output RGB to the table's linear RGB and back.
    pub space: ClipSpace,
    /// The table's transfer curve.
    pub transfer: TableTransfer,
}

impl ExtendSpace {
    /// Apply the table's raw 3D LUT `l` (encoded → encoded in the table's space, domain 0–1) at
    /// Amount `k` to encoded output colour `e` (the sRGB curve, odd-symmetric): convert to the
    /// table's encoding, look up the clamped value, add the excess outside 0–1 back in the
    /// table's encoding, and convert back. The GPU does the same (`lut_extend` in `finish.wgsl`).
    pub fn apply(&self, l: &Lut3d, k: f32, e: [f32; 3]) -> [f32; 3] {
        let t = self.space.linear(e).map(|v| self.transfer.encode(f64::from(v)));
        let cl = t.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        let m = l.apply(cl.map(|v| v as f32)).map(f64::from);
        let kf = f64::from(k);
        // the excess is carried only for a finite channel (a non-finite one has none to carry: it starts from the
        // clamped value), and a non-finite result is held to 0 before the back matrix, as `ClipSpace::hold` does, so
        // one channel can't turn the others into NaN
        let out_t: [f64; 3] = std::array::from_fn(|i| {
            let base = if t[i].is_finite() { t[i] } else { cl[i] };
            base + (m[i] - cl[i]) * kf
        });
        let lin = out_t.map(|v| {
            let d = self.transfer.decode(v) as f32;
            if d.is_finite() { d } else { 0.0 }
        });
        self.space.encoded(lin)
    }
}

/// What a render whose output isn't sRGB applies a `.cube` LUT with ([`Self::apply`]) when it doesn't bake it
/// ([`ColorTable::bake_cube`]): an HDR render, or a LUT or Amount the bake couldn't give as sRGB does
/// ([`cube_is_baked`]). The LUT is read as sRGB there too, and what lies above SDR white is carried over in sRGB, as
/// an HDR render to sRGB carries it. Carried over in the output's own space, it would give a highlight the LUT colours
/// another colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContinueSpace {
    /// Linear output RGB to linear sRGB and back.
    pub space: ClipSpace,
    /// The brightest linear output of the render (1 for an SDR one).
    pub peak: f32,
    /// The sRGB render's map is V52's ([`crate::finish::FinishParams::keep_saturation`]).
    pub keep_saturation: bool,
}

impl ContinueSpace {
    /// For a render up to `peak` in the linear RGB `to_out` takes linear Rec. 2020 to.
    pub fn new(to_out: &[[f32; 3]; 3], peak: f32, keep_saturation: bool) -> ContinueSpace {
        ContinueSpace { space: ClipSpace::of(TablePrimaries::Srgb, to_out), peak, keep_saturation }
    }

    /// LUT `l` at Amount `k` on encoded output colour `e` (the sRGB curve, odd-symmetric), as [`continued`] has it. The
    /// GPU does the same (`lut_continue` in `finish.wgsl`).
    pub fn apply(&self, l: &Lut3d, k: f32, e: [f32; 3]) -> [f32; 3] {
        let srgb = |e: [f32; 3]| self.space.linear(e).map(|v| srgb_enc(f64::from(v)));
        let e = e.map(|v| if v.is_finite() { v } else { 0.0 });
        let top = if self.peak > 1.0 { lightcraft_color::transfer::linear_to_srgb(self.peak) } else { 1.0 };
        let held = e.map(|v| v.clamp(0.0, top));
        let c = srgb(held);
        let grain = if held == e {
            [0.0; 3]
        } else {
            // what grain takes below black or past the peak isn't a colour for the LUT: in HDR all of it is carried
            // over, in SDR what the Amount leaves of it (an sRGB render blends the colour with the LUT's, grain
            // included)
            let carried = if self.peak > 1.0 { 1.0 } else { 1.0 - f64::from(k) };
            let past = srgb(e);
            std::array::from_fn(|i| (past[i] - c[i]) * carried)
        };
        let out = continued(l, c, f64::from(k), self.peak, grain, self.keep_saturation);
        self.space.encoded(out.map(|v| srgb_dec(v) as f32))
    }
}

impl ColorTable {
    /// The matrices between the linear output RGB `to_out` takes linear Rec. 2020 to and the table's linear RGB, as
    /// its bake takes them ([`Self::bake`]).
    pub fn clip_space(&self, to_out: &[[f32; 3]; 3]) -> ClipSpace {
        ClipSpace::of(self.primaries, to_out)
    }
}

/// Whether a bake over `lo`–`dom` ([`ColorTable::domain_below`], [`ColorTable::domain`]) reaches past SDR white or
/// below 0: then its grid has up to three segments per axis, the SDR bake's points from 0 to SDR white and coarser ones
/// below and above them ([`grid_value`], [`hdr_axis`]).
pub(crate) fn hdr_grid(lo: &[f32; 3], dom: &[f32; 3]) -> bool {
    dom.iter().any(|d| *d > 1.0) || lo.iter().any(|d| *d < 0.0)
}

/// The fewest and most cells of a bake's grid per axis up to SDR white ([`ColorTable::grid_ends`]: the table's own
/// resolution, never coarser than a usual `.cube` LUT, never finer than 64 cells).
const LOWER_MIN: usize = 32;
const LOWER_MAX: usize = 64;
/// The fewest cells of a segment above SDR white or below 0.
const ABOVE_MIN: usize = 2;

/// How many cells a segment of a grid whose SDR segment has `lower` cells has for a reach of `reach` past its end: as
/// many as the reach takes at the SDR segment's spacing, at least [`ABOVE_MIN`], at most half of `lower` (a longer
/// reach is spaced more coarsely); none without a reach.
fn cells_for(lower: usize, reach: f32) -> usize {
    if reach.is_nan() || reach <= 0.0 {
        return 0;
    }
    let cells = (f64::from(reach) * lower as f64).ceil();
    let most = lower.div_ceil(2).max(ABOVE_MIN);
    if cells.is_finite() { (cells as usize).clamp(ABOVE_MIN, most) } else { most }
}

/// How many cells per axis a grid ([`hdr_grid`]) whose SDR segment has `lower` cells has above SDR white, for a bake
/// up to `dom` ([`ColorTable::domain`]): as many as the farthest reach past SDR white takes ([`cells_for`]), none when
/// it doesn't reach past it. A bake's cost grows with the cube of its points, and a table's space usually reaches
/// little past the output's SDR white (a Rec. 2020 table in sRGB about a quarter of SDR white in red, less in green
/// and blue).
pub(crate) fn hdr_cells_above(lower: usize, dom: &[f32; 3]) -> usize {
    cells_for(lower, dom.iter().fold(0f32, |m, d| m.max(d - 1.0)))
}

/// How many cells per axis a grid ([`hdr_grid`]) whose SDR segment has `lower` cells has below 0, for a bake over
/// `lo`–`dom` ([`ColorTable::domain_below`], [`ColorTable::domain`]): as many as the farthest reach below 0 takes
/// ([`cells_for`]), none when it doesn't reach below it (a table in the output's own space or a narrower one). The
/// segments past both ends share the cells one past SDR white may have (half of `lower`, each at least
/// [`ABOVE_MIN`]), so the largest grid stays about the size it is without this segment (99 points: its grid ends
/// about 47 MB, within [`CACHE_BUDGET`]). The total, `lower` with both segments, grows with `lower`, which
/// [`hdr_knees`] relies on.
pub(crate) fn hdr_cells_below(lower: usize, lo: &[f32; 3], dom: &[f32; 3]) -> usize {
    let wanted = cells_for(lower, lo.iter().fold(0f32, |m, d| m.max(-d)));
    if wanted == 0 {
        return 0;
    }
    let left = lower.div_ceil(2).max(ABOVE_MIN).saturating_sub(hdr_cells_above(lower, dom));
    wanted.min(left.max(ABOVE_MIN))
}

/// Where a bake's grid of `n` points per axis over `lo`–`dom` reaches 0 and SDR white (the indices of those points):
/// `(0, n - 1)` within SDR range, else the ends of the SDR segment of the grid [`ColorTable::grid_ends`] makes
/// (`n - 1 = below + lower + above`, which grows with `lower`: this finds `lower` back). The CPU render
/// ([`crate::finish::lut_hdr`]) and the GPU one (`LUT_KNEE0`, `LUT_KNEE`) place a colour on the grid with them.
pub fn hdr_knees(n: usize, lo: &[f32; 3], dom: &[f32; 3]) -> (usize, usize) {
    let cells = n.saturating_sub(1);
    if !hdr_grid(lo, dom) {
        return (0, cells);
    }
    (LOWER_MIN..=LOWER_MAX)
        .find_map(|lower| {
            let below = hdr_cells_below(lower, lo, dom);
            (below.saturating_add(lower).saturating_add(hdr_cells_above(lower, dom)) == cells).then_some((below, below + lower))
        })
        .unwrap_or((0, cells))
}

/// The encoded value grid point `j` of `n` (per axis) stands for in a bake over `lo`–`dom` (`span`) whose grid reaches 0
/// and SDR white at `knees` ([`hdr_knees`]): evenly spaced from `lo` to 0, from 0 to SDR white and from SDR white to
/// `dom`. Within SDR range (`knees` = `(0, n - 1)`, `span` = 0–1) that is the even grid over 0–1; an axis whose `lo` is 0
/// or whose `dom` is SDR white repeats it in the segment it doesn't reach.
fn grid_value(j: usize, n: usize, knees: (usize, usize), span: (f32, f32)) -> f64 {
    let (j, last) = (j as f64, n.saturating_sub(1).max(1) as f64);
    let (k0, k1) = (knees.0 as f64, knees.1 as f64);
    let (lo, dom) = (f64::from(span.0), f64::from(span.1));
    if j < k0 {
        lo - lo * j / k0.max(1.0)
    } else if j <= k1 {
        (j - k0) / (k1 - k0).max(1.0)
    } else {
        1.0 + (j - k1) / (last - k1).max(1.0) * (dom - 1.0)
    }
}

/// Where encoded value `c` (`lo`–`dom`) lies on the even axis a LUT of `n` points over `lo`–`dom` is sampled on, for a
/// bake whose grid reaches 0 and SDR white at `knees` ([`hdr_knees`]): the point of [`grid_value`]'s grid it falls on,
/// as the even grid places it. The render takes a colour there before the LUT looks it up (on the CPU here, on the GPU
/// in `finish.wgsl`).
pub(crate) fn hdr_axis(c: f32, n: u32, knees: (u32, u32), lo: f32, dom: f32) -> f32 {
    let last = n.saturating_sub(1).max(1) as f32;
    let (k0, k1) = (knees.0 as f32, knees.1 as f32);
    let at = if c < 0.0 && lo < 0.0 {
        (c.max(lo) - lo) / -lo * k0
    } else if c <= 1.0 || dom <= 1.0 {
        k0 + c.clamp(0.0, 1.0) * (k1 - k0)
    } else {
        k1 + (c.min(dom) - 1.0) / (dom - 1.0) * (last - k1)
    };
    lo + at / last * (dom - lo)
}

struct GridEnds {
    n: usize,
    pairs: Vec<([f64; 3], [f64; 3])>,
    back: Mat3,
}

/// Most bytes the shared cache of decoded tables and their bakes holds (a decoded 64-point table
/// is about 3 MB, a 65-point grid's ends about 13 MB and a baked LUT about 3 MB; an HDR bake's
/// grid, [`hdr_grid`], at most 99 points: about 47 MB and 12 MB).
pub const CACHE_BUDGET: usize = 96 << 20;

/// What the cache holds an entry for: keyed by the table's whole text (shared, compared by content on lookup, at
/// once when it is the same allocation), so no two tables can ever share an entry, whatever their text.
#[derive(Clone, PartialEq, Eq)]
enum CacheKey {
    /// A table's decoded values.
    Table(Values),
    /// A table's grid ends for an output matrix and the grid's domain ([`ColorTable::domain_below`],
    /// [`ColorTable::domain`]).
    Ends(Values, ([[u32; 3]; 3], [u32; 3], [u32; 3])),
    /// A baked LUT for an output matrix, the grid's domain and an Amount.
    Baked(Values, ([[u32; 3]; 3], [u32; 3], [u32; 3]), u64),
}

impl CacheKey {
    /// What the key keeps alive: its table's text or LUT, charged to every entry that holds it (an entry
    /// may be the text's last holder once the profile is gone, so the budget bounds texts too).
    fn bytes(&self) -> usize {
        let values = match self {
            CacheKey::Table(v) | CacheKey::Ends(v, _) | CacheKey::Baked(v, ..) => v.bytes(),
        };
        values.saturating_add(std::mem::size_of::<CacheKey>())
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
        match self {
            Cached::Table(l) | Cached::Baked(l) => lut_bytes(l),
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

/// A cache of decoded tables and their bakes ([`Cache`], bounded by [`CACHE_BUDGET`]), shared by every table that
/// holds it. Tables use the process's one cache; under `cfg(test)` each test thread's tables use one of that thread's
/// own, so what a test finds cached (or pushed out) never depends on what other tests, running at the same time, put
/// in it. A table's clones, and the threads they are used on, share its cache.
#[derive(Clone)]
struct TableCache(Arc<Mutex<Cache>>);

impl PartialEq for TableCache {
    /// (not part of what a table is)
    fn eq(&self, _: &TableCache) -> bool {
        true
    }
}

impl std::fmt::Debug for TableCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TableCache")
    }
}

#[cfg(not(test))]
static CACHE: LazyLock<TableCache> = LazyLock::new(|| TableCache(Arc::default()));

/// The cache a table read now uses ([`TableCache`]): the process's one.
#[cfg(not(test))]
fn default_cache() -> TableCache {
    CACHE.clone()
}

#[cfg(test)]
thread_local! {
    /// This test thread's cache ([`TableCache`]).
    static THREAD_CACHE: TableCache = TableCache(Arc::default());
}

/// The cache a table read now uses ([`TableCache`]): this test thread's own.
#[cfg(test)]
fn default_cache() -> TableCache {
    THREAD_CACHE.with(TableCache::clone)
}

/// Tables whose values didn't decode when a render first needed them, and why (kept apart from the cache, so a
/// failure is remembered, and said, once: never pushed out and decoded again for every render). At most
/// [`MAX_FAILED`]; a table its facts were checked for ([`decode`]) isn't expected here at all.
static FAILED: LazyLock<Mutex<Vec<(Arc<str>, Arc<str>)>>> = LazyLock::new(Default::default);
const MAX_FAILED: usize = 64;

impl TableCache {
    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, key: &CacheKey) -> Option<Cached> {
        let mut c = self.lock();
        c.tick = c.tick.wrapping_add(1);
        let tick = c.tick;
        let e = c.entries.iter_mut().find(|e| e.0 == *key)?;
        e.2 = tick;
        Some(e.1.clone())
    }

    /// [`Self::get`] without counting as a use.
    fn peek(&self, key: &CacheKey) -> Option<Cached> {
        let c = self.lock();
        c.entries.iter().find(|e| e.0 == *key).map(|e| e.1.clone())
    }

    fn put(&self, key: CacheKey, value: Cached) {
        let size = entry_bytes(&key, &value);
        // (more than the whole budget: used once, not kept)
        if size > CACHE_BUDGET {
            return;
        }
        let mut c = self.lock();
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

    fn usage(&self) -> (usize, usize) {
        let c = self.lock();
        (c.bytes, c.entries.len())
    }
}

/// What the shared cache holds now: (bytes, entries). (Under `cfg(test)`: this test thread's cache.)
pub fn cache_usage() -> (usize, usize) {
    default_cache().usage()
}

/// What the shared cache keeps alive now, counted afresh from its entries (not from its own tally): each entry's
/// value and key text. (This test thread's cache.)
#[cfg(test)]
pub(crate) fn cache_retained() -> usize {
    let c = default_cache();
    let c = c.lock();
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
        ColorTable { values: Values::Text(Arc::from(text)), size, primaries, transfer, gamut, amount, content, cache: default_cache() }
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
