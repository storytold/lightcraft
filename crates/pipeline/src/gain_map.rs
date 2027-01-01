//! The HDR rendition of a photo stored as an SDR picture with a gain map (Ultra HDR, ISO 21496-1).
//!
//! The source stays the file's SDR base, which is what every SDR render shows. A render of an HDR
//! edit first brightens the resampled source by the map, in full: the tone map then holds the
//! highlights to the headroom limit, as it does a raw's. The metadata and what a code means are
//! `craft-gainmap`'s; this samples the map through the render's geometry.

use std::borrow::Cow;

use craft_gainmap::{GainImage, GainMapMeta};
use lightcraft_color::Mat3;
use lightcraft_develop::DevelopSettings;
use lightcraft_geom::{Orientation, Point};
use lightcraft_raster::{Rgb32f, par_rows};

use crate::SourceInfo;
use crate::geometry::Frame;

/// A source's gain map, ready to apply to its pixels in the working space.
#[derive(Clone, PartialEq)]
pub struct GainMap {
    width: usize,
    height: usize,
    /// 1 (one gain for all three colours) or 3.
    channels: usize,
    codes: Vec<u8>,
    /// The gain of each code, in stops.
    stops: Vec<[f32; 3]>,
    /// 1 / gamma: a code's share of the range of gains is its fraction of 255 to this power.
    exponent: [f32; 3],
    base_offset: [f32; 3],
    alternate_offset: [f32; 3],
    /// Working space to the primaries the gains apply in, and back. One gain scales a colour alike in
    /// any primaries with the same white, but what it takes below zero is cut off in these.
    primaries: [Matrix; 2],
    /// The file's EXIF orientation: the map is stored as its pixels are.
    orientation: Orientation,
    /// Hash of everything above, for the render caches.
    key: u64,
}

impl std::fmt::Debug for GainMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let GainMap { width, height, channels, orientation, .. } = self;
        write!(f, "GainMap({width}×{height}×{channels}, {orientation:?})")
    }
}

type Matrix = [[f32; 3]; 3];

/// How many codes an 8-bit map has.
const CODES: usize = 256;

/// The gain of each code in stops, read off `craft-gainmap`'s own arithmetic: what it makes of 1.0
/// with no offsets. `None` for metadata it refuses or gains out of a float's range.
fn stops_of(meta: &GainMapMeta) -> Option<Vec<[f32; 3]>> {
    let channels = if meta.multichannel { 3 } else { 1 };
    let ramp = GainImage { width: CODES, height: 1, channels, data: (0..=u8::MAX).flat_map(|c| std::iter::repeat_n(c, channels)).collect() };
    let meta = GainMapMeta { base_offset: [0.0; 3], alternate_offset: [0.0; 3], ..*meta };
    let mut gains = vec![[1.0f32; 3]; CODES];
    craft_gainmap::apply(&mut gains, CODES, 1, &ramp, &meta, 1.0).ok()?;
    let stops: Vec<[f32; 3]> = gains.into_iter().map(|g| g.map(f32::log2)).collect();
    stops.iter().flatten().all(|v| v.is_finite()).then_some(stops)
}

fn transformed(m: &Matrix, p: [f32; 3]) -> [f32; 3] {
    m.map(|r| r[0] * p[0] + r[1] * p[1] + r[2] * p[2])
}

impl GainMap {
    /// The map `gain` with its metadata, for a file whose gains apply in the primaries `to_working`
    /// takes to linear Rec.2020 and whose pixels are turned by `orientation` for display. `None`
    /// when the map and its metadata don't make a usable gain.
    pub fn new(gain: GainImage, meta: &GainMapMeta, to_working: &Mat3, orientation: Orientation) -> Option<GainMap> {
        let GainImage { width, height, channels, data: codes } = gain;
        let len = width.checked_mul(height)?.checked_mul(channels)?;
        if len == 0 || codes.len() != len || channels != if meta.multichannel { 3 } else { 1 } {
            return None;
        }
        let primaries = [to_working.inverse()?.to_f32(), to_working.to_f32()];
        let (base_offset, alternate_offset) = (meta.base_offset, meta.alternate_offset);
        let (stops, exponent) = (stops_of(meta)?, meta.gamma.map(|g| 1.0 / g));
        let map = GainMap { width, height, channels, codes, stops, exponent, base_offset, alternate_offset, primaries, orientation, key: 0 };
        Some(map.keyed())
    }

    fn keyed(mut self) -> GainMap {
        let bits = |v: &[f32; 3]| v.map(f32::to_bits);
        self.key = crate::hash_of((
            (self.width, self.height, self.channels, &self.codes),
            self.stops.iter().map(bits).collect::<Vec<_>>(),
            [bits(&self.exponent), bits(&self.base_offset), bits(&self.alternate_offset)],
            self.primaries.map(|m| m.map(|r| r.map(f32::to_bits))),
            self.orientation.to_exif(),
        ));
        self
    }

    pub fn bytes(&self) -> usize {
        self.codes.capacity().saturating_add(self.stops.capacity().saturating_mul(std::mem::size_of::<[f32; 3]>()))
    }

    /// The map with a long side of at most `edge`, its gains averaged: a picture that size shows no
    /// more of it, and sampling the whole map would alias. The mean is of the light the codes add,
    /// not of the codes: those count stops, and their mean would darken fine highlights.
    pub fn fitted(&self, edge: usize) -> Cow<'_, GainMap> {
        let long = self.width.max(self.height);
        if long <= edge.max(1) {
            return Cow::Borrowed(self);
        }
        let side = |n: usize| ((n as f64 * edge.max(1) as f64 / long as f64).round() as usize).max(1);
        let (w, h, ch) = (side(self.width), side(self.height), self.channels);
        let gains: Vec<[f32; 3]> = self.stops.iter().map(|s| s.map(f32::exp2)).collect();
        let gain = |code: usize, c: usize| gains.get(code).map_or(1.0, |g| f64::from(g[c]));
        // (the gain never falls from one code to the next, so the nearest is one of the two around it)
        let nearest = |mean: f64, c: usize| {
            let above = gains.partition_point(|g| f64::from(g[c]) < mean).min(CODES - 1);
            let below = above.saturating_sub(1);
            if mean - gain(below, c) < gain(above, c) - mean { below as u8 } else { above as u8 }
        };
        // (the codes under cell `i` of `cells`, one at least)
        let under = |i: usize, cells: usize, n: usize| i * n / cells..((i + 1) * n).div_ceil(cells);
        let mut codes = vec![0u8; w * h * ch];
        par_rows(&mut codes, w * ch, |y, row| {
            let ys = under(y, h, self.height);
            for (i, out) in row.iter_mut().enumerate() {
                let (xs, c) = (under(i / ch, w, self.width), i % ch);
                let n = (xs.len() * ys.len()) as f64;
                let sum: f64 = ys.clone().flat_map(|y| xs.clone().map(move |x| (x, y))).map(|(x, y)| gain(usize::from(self.code(x, y, c)), c)).sum();
                *out = nearest(sum / n, c);
            }
        });
        Cow::Owned(GainMap { width: w, height: h, codes, stops: self.stops.clone(), ..*self }.keyed())
    }

    fn code(&self, x: usize, y: usize, channel: usize) -> u8 {
        self.codes.get((y * self.width + x) * self.channels + channel).copied().unwrap_or(0)
    }

    /// The gain in stops at (`u`, `v`), 0..1 across the stored picture: the codes interpolated, then
    /// read, as `craft-gainmap` does.
    fn stops_at(&self, (u, v): (f32, f32)) -> [f32; 3] {
        let at = |t: f32, n: usize| {
            let f = (t * n as f32 - 0.5).clamp(0.0, (n - 1) as f32);
            let i = f as usize;
            (i, (i + 1).min(n - 1), f - i as f32)
        };
        let ((x0, x1, tx), (y0, y1, ty)) = (at(u, self.width), at(v, self.height));
        let gain = |c: usize| {
            let row = |y: usize| {
                let (a, b) = (f32::from(self.code(x0, y, c)), f32::from(self.code(x1, y, c)));
                a + (b - a) * tx
            };
            let code = row(y0) + (row(y1) - row(y0)) * ty;
            let stop = |i: usize| self.stops.get(i.min(CODES - 1)).map_or(0.0, |s| s[c]);
            if self.exponent[c] != 1.0 {
                // (the gain curves between two whole codes too, which a line between them would miss)
                let part = (code / f32::from(u8::MAX)).clamp(0.0, 1.0).powf(self.exponent[c]);
                return stop(0) + (stop(CODES - 1) - stop(0)) * part;
            }
            let i = (code as usize).min(CODES - 1);
            stop(i) + (stop(i + 1) - stop(i)) * (code - i as f32)
        };
        if self.channels == 3 { [gain(0), gain(1), gain(2)] } else { [gain(0); 3] }
    }

    /// The HDR rendition of the pixel `p` (linear Rec.2020), whose gains are `stops`.
    fn lit(&self, p: [f32; 3], stops: [f32; 3]) -> [f32; 3] {
        let [into, back] = &self.primaries;
        let gained = |p: [f32; 3]| std::array::from_fn(|c| (p[c] + self.base_offset[c]) * stops[c].exp2() - self.alternate_offset[c]);
        let own = if self.channels == 3 {
            gained(transformed(into, p))
        } else {
            // (one gain needs no other primaries, which would mix the colours, until something is cut off)
            let lit = gained(p);
            let own = transformed(into, lit);
            if own.iter().all(|v| *v >= 0.0) {
                return lit;
            }
            own
        };
        transformed(back, own.map(|v| v.max(0.0)))
    }
}

/// The source's gain map when a render with settings `s` applies it: those of an HDR edit's HDR
/// rendition ([`crate::settings_for`] turns HDR off for every other render).
fn active<'a>(info: &'a SourceInfo, s: &DevelopSettings) -> Option<&'a GainMap> {
    info.gain_map.as_deref().filter(|_| s.hdr.enabled)
}

/// Whether a render with settings `s` applies the source's gain map.
pub fn enabled(info: &SourceInfo, s: &DevelopSettings) -> bool {
    active(info, s).is_some()
}

/// What the gain map adds to the key of a cached stage (`None`: it isn't applied).
pub(crate) fn key(info: &SourceInfo, s: &DevelopSettings) -> Option<u64> {
    active(info, s).map(|m| m.key)
}

/// Turn the resampled SDR base `img`, the output of `frame` under settings `s`, into the photo's
/// HDR rendition. Blank canvas (outside a lens or perspective warp) is left alone.
pub(crate) fn apply_in(img: &mut Rgb32f, info: &SourceInfo, s: &DevelopSettings, frame: &Frame) {
    let Some(map) = active(info, s) else { return };
    crate::timed("gain map", || {
        let (w, h) = (img.width, img.height);
        let o2t = frame.out_to_oriented(w, h);
        let (ow, oh) = (frame.ow.max(1e-9), frame.oh.max(1e-9));
        // the whole photo's long side in pixels of this output
        let long = ow.max(oh) / o2t.determinant().abs().sqrt().max(1e-9);
        let map = map.fitted(long.ceil() as usize);
        let (user, stored) = (frame.orient.inverse(), map.orientation.inverse());
        let stops_at = |p: Point| {
            let (u, v) = user.map(p.x / ow, p.y / oh, 1.0, 1.0);
            let (u, v) = stored.map(u, v, 1.0, 1.0);
            map.stops_at((u as f32, v as f32))
        };
        // Lateral CA correction reads red and blue at places of their own, so their gains are there too.
        // (Approximate where `lit` works in other primaries, whose red and blue mix the planes: for a map with a
        // gain per colour, and for a single gain where something is cut off at zero.)
        let apart = frame.warp.as_ref().filter(|wp| wp.per_channel());
        par_rows(&mut img.data, w, |y, row| {
            for (x, px) in row.iter_mut().enumerate() {
                let at = match &frame.warp {
                    Some(wp) => wp.frame(&o2t, x, y),
                    None => {
                        let p = o2t.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                        Some((p, p))
                    }
                };
                let Some((corrected, green)) = at else { continue };
                let mut stops = stops_at(green);
                if let Some(wp) = apart {
                    for ch in [0usize, 2] {
                        stops[ch] = stops_at(wp.corrected_to_source(corrected, ch))[ch];
                    }
                }
                *px = map.lit(*px, stops);
            }
        });
    });
}
