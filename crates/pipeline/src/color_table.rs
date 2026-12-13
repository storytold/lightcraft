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

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};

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

/// A profile's colour table.
#[derive(Clone, Debug, PartialEq)]
pub struct ColorTable {
    /// The table (encoded → encoded in its space; red fastest, domain 0–1).
    pub lut: Lut3d,
    pub primaries: TablePrimaries,
    pub transfer: TableTransfer,
    pub gamut: Gamut,
    /// The least and greatest Amount, as fractions (0 and 2: the slider's whole 0–200 %).
    pub amount: [f64; 2],
    /// The last few [`Self::bake`] results.
    pub cache: BakeCache,
}

/// [`ColorTable::bake`]'s cache: not part of the table's value (clones share it, equality ignores it).
#[derive(Clone, Default)]
pub struct BakeCache(Arc<Mutex<Cache>>);

impl PartialEq for BakeCache {
    fn eq(&self, _: &BakeCache) -> bool {
        true
    }
}

impl std::fmt::Debug for BakeCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BakeCache")
    }
}

impl ColorTable {
    /// A fingerprint of the table's content (stable across runs), for render cache keys.
    pub fn fingerprint(&self) -> u64 {
        let mut h = crate::imported::Fnv::new();
        h.str("color-table").u64(self.lut.size as u64);
        for v in self.lut.domain_min.iter().chain(&self.lut.domain_max) {
            h.u64(u64::from(v.to_bits()));
        }
        for px in &self.lut.data {
            for v in px {
                h.u64(u64::from(v.to_bits()));
            }
        }
        h.u64(self.primaries as u64).u64(self.transfer as u64).u64(self.gamut as u64).f64(self.amount[0]).f64(self.amount[1]);
        h.finish()
    }

    /// Profile Amount `percent` (0–200) as the fraction this table applies at: within its range.
    pub fn amount_fraction(&self, percent: f64) -> f64 {
        let k = if percent.is_finite() { (percent / 100.0).clamp(0.0, 2.0) } else { 1.0 };
        k.clamp(self.amount[0].min(2.0), self.amount[1].clamp(self.amount[0].min(2.0), 2.0))
    }

    /// The table applied at Amount `k` to `c`, encoded in its own space.
    pub fn apply_encoded(&self, c: [f64; 3], k: f64) -> [f64; 3] {
        let (base, target) = self.ends(c);
        let out: [f64; 3] = std::array::from_fn(|i| base[i] + (target[i] - base[i]) * k);
        match self.gamut {
            Gamut::Clip => out.map(|v| v.clamp(0.0, 1.0)),
            Gamut::Extend => out,
        }
    }

    /// What the Amount blends between, for an encoded input `c`: (at 0, at 1).
    fn ends(&self, c: [f64; 3]) -> ([f64; 3], [f64; 3]) {
        let cl = c.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
        let m = self.lut.apply(cl.map(|v| v as f32)).map(f64::from);
        match self.gamut {
            Gamut::Clip => (cl, m.map(|v| v.clamp(0.0, 1.0))),
            Gamut::Extend => (c, std::array::from_fn(|i| m[i] + (c[i] - cl[i]))),
        }
    }

    /// The table as a LUT over the per-pixel stage's output encoding (the sRGB curve on the linear
    /// RGB that `to_out` takes linear Rec.2020 to), at Amount `k` (the LUT is then used at 1).
    /// The last few are cached: an Amount drag re-blends without looking the table up again.
    pub fn bake(&self, to_out: &[[f32; 3]; 3], k: f64) -> Arc<Lut3d> {
        let key = Key { to_out: to_out.map(|r| r.map(f32::to_bits)), k: k.to_bits() };
        let mut cache = self.cache.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(l) = cache.baked.iter().find(|(kk, _)| *kk == key).map(|(_, l)| l.clone()) {
            return l;
        }
        let ends = match cache.ends.as_ref().filter(|(m, _)| *m == key.to_out) {
            Some((_, e)) => e.clone(),
            None => {
                let e = Arc::new(self.grid_ends(to_out));
                cache.ends = Some((key.to_out, e.clone()));
                e
            }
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
        if cache.baked.len() >= 4 {
            cache.baked.remove(0);
        }
        cache.baked.push((key, lut.clone()));
        lut
    }

    /// For every point of the output grid: what the Amount blends between, in the table's
    /// encoding, and the matrix back to linear output RGB.
    fn grid_ends(&self, to_out: &[[f32; 3]; 3]) -> GridEnds {
        let to_out = Mat3(to_out.map(|r| r.map(f64::from)));
        let out_to_2020 = to_out.inverse().unwrap_or(Mat3::IDENTITY);
        let space = self.primaries.space();
        let into = REC2020.to_space(&space).mul(&out_to_2020);
        let back = to_out.mul(&space.to_space(&REC2020));
        // at least the table's own resolution, and never coarser than a usual .cube LUT
        let n = self.lut.size.clamp(33, 65);
        let d = (n - 1) as f64;
        let pairs = (0..n * n * n)
            .into_par_iter()
            .map(|i| {
                let e = [i % n, i / n % n, i / (n * n)].map(|x| x as f64 / d);
                let t = into.apply(e.map(srgb_dec)).map(|x| self.transfer.encode(x));
                self.ends(t)
            })
            .collect();
        GridEnds { n, pairs, back }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    to_out: [[u32; 3]; 3],
    k: u64,
}

struct GridEnds {
    n: usize,
    pairs: Vec<([f64; 3], [f64; 3])>,
    back: Mat3,
}

#[derive(Default)]
struct Cache {
    ends: Option<([[u32; 3]; 3], Arc<GridEnds>)>,
    baked: Vec<(Key, Arc<Lut3d>)>,
}

static TABLES: LazyLock<RwLock<HashMap<String, Arc<ColorTable>>>> = LazyLock::new(Default::default);

/// Make `table` profile `id`'s colour table (replacing what it had).
pub fn register(id: &str, table: ColorTable) {
    TABLES.write().unwrap_or_else(PoisonError::into_inner).insert(id.to_string(), Arc::new(table));
}

/// Profile `id` no longer has a colour table.
pub fn unregister(id: &str) {
    TABLES.write().unwrap_or_else(PoisonError::into_inner).remove(id);
}

/// The colour table registered for profile `id`.
pub fn get(id: &str) -> Option<Arc<ColorTable>> {
    TABLES.read().unwrap_or_else(PoisonError::into_inner).get(id).cloned()
}
