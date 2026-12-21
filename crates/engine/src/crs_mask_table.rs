//! Lightroom's AI selections (`Mask/Image`: Subject, Sky, Object, People…) as it stored them.
//!
//! Lightroom keeps the selection a model computed under the name the component gives it
//! (`crs:MaskDigest`), in one of two places: a sidecar's packet holds it as the top-level property
//! `crs:Table_<digest>`, and a DNG holds it in the file itself, named by IFD0 tags 52540–52542
//! ([`Dng`]). Read here from black-box observation of Lightroom's own files (no Adobe code or
//! documentation):
//!
//! - A packet's text is a base-85 encoding: groups of five characters, each a 32-bit little-endian
//!   word whose base-85 digits are written least significant first, with Z85's alphabet except that
//!   `&`, `<` and `>` (which XML would escape) are `` ` ``, `'` and `|`.
//! - The bytes, from either place, are a 16-byte header (four little-endian `u32`, `2, 1, 0, 0` in
//!   every table seen) followed by a TIFF: one 8-bit grey image, tiled and compressed with JPEG XL
//!   (52546, as in DNG 1.7) in a packet, or in Deflate strips with horizontal differencing in a
//!   DNG. 255 is fully selected.
//! - The image is the selection's bounding box. The component places it: `crs:Origin` (`x,y`, its
//!   top-left corner) within `crs:WholeImageArea` (`top,left,bottom,right` as rationals) of a
//!   `crs:FullMaskSize` (`width,height`) mask over the photo as stored, before its orientation.
//!
//! The selection becomes our model-segmentation storage ([`SegMask`]: logits on a grid over the
//! box), so it renders like an Object selection made here and needs no model. Like Lightroom's
//! other mask positions it is on the stored image; [`turn_seg`] puts it in the photo's frame.

use std::borrow::Cow;
use std::collections::BTreeMap;

use lightcraft_develop::SegMask;
use lightcraft_geom::Orientation;
use lightcraft_meta::XmpValue;
use serde_json::{Value, json};

use crate::crs_masks::Values;

/// Z85 with XML-safe stand-ins for `&`, `<`, `>`.
const ALPHABET: &[u8; 85] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?`'|()[]{}@%$#";
/// Longest table text read (a selection seen so far takes about 70 KB).
const MAX_TEXT: usize = 32 << 20;
/// Largest selection image decoded.
const MAX_PIXELS: u64 = 64 << 20;
/// How far a selection's box may stick out of the image (a fraction of it) before its placement is taken as wrong.
const BOX_SLACK: f64 = 0.01;
/// Longest side of a selection image (Lightroom's seen so far are 2880 px wide): bounds the grid's resampling.
const MAX_EDGE: u64 = 1 << 15;
/// Most tiles a selection image may claim. Strips are counted the same way (as tiles the image's
/// width wide), so this bounds them too.
const MAX_TILES: u64 = 4096;
/// Most tables one DNG's IFD0 may name (one per stored selection; the files seen so far name one).
const MAX_TABLES: usize = 16;
/// IFD0 tags of a DNG's own selections: the digests (16 bytes each), then each table's byte offset
/// and byte count in the file, the three lists in step.
const DIGESTS: u16 = 52540;
const OFFSETS: u16 = 52541;
const COUNTS: u16 = 52542;
/// TIFF compression and predictor codes. `NONE` (1) serves for both: no compression, no predictor.
/// Deflate (8) is a zlib stream; JPEG XL (52546) as in DNG 1.7; horizontal differencing (2)
/// keeps a row to its own width: its first sample as it is, each later one as the difference from
/// the one before it in the same row, wrapping mod 256.
const NONE: u64 = 1;
const DEFLATE: u64 = 8;
const JPEG_XL: u64 = 52546;
const H_DIFF: u64 = 2;
/// Logit of a fully selected (or unselected) cell: well inside [`SegMask`]'s ±15.9.
const FULL: f32 = 13.8;

/// The bytes a table's text encodes, `None` when it isn't one.
pub fn decode_text(s: &str) -> Option<Vec<u8>> {
    let b = s.trim().as_bytes();
    if b.is_empty() || !b.len().is_multiple_of(5) || b.len() > MAX_TEXT {
        return None;
    }
    let mut lut = [u8::MAX; 256];
    for (i, c) in ALPHABET.iter().enumerate() {
        lut[*c as usize] = i as u8;
    }
    let mut out = Vec::with_capacity(b.len() / 5 * 4);
    for g in b.as_chunks::<5>().0 {
        let mut v: u64 = 0;
        for c in g.iter().rev() {
            let d = lut[*c as usize];
            if d == u8::MAX {
                return None;
            }
            v = v * 85 + u64::from(d);
        }
        out.extend_from_slice(&u32::try_from(v).ok()?.to_le_bytes());
    }
    Some(out)
}

/// A DNG's own selections, keyed by the digest a component names (`crs:MaskDigest`, lower-case
/// hex). Lightroom writes them in the file rather than in the packet: IFD0 lists the digests, the
/// byte offset of each table and its byte count, in step (tags 52540, 52541, 52542). A table that
/// is there is held as the file holds it, the same 16-byte header and TIFF a packet table's text
/// encodes; one the file names but can't show (out of bounds, over the cap) is held as `None`, so a
/// component naming it is reported rather than quietly guessed.
#[derive(Clone, Debug, Default)]
pub struct Dng {
    tables: BTreeMap<String, Option<Vec<u8>>>,
}

impl Dng {
    /// No tables: a sidecar, a preset, a file that names none.
    pub const EMPTY: Dng = Dng { tables: BTreeMap::new() };

    /// The selections `file` (a whole file's bytes) stores in its IFD0. Nothing is decoded here; a
    /// file that isn't a TIFF, or names nothing, costs the one IFD the tags live in.
    pub fn of(file: &[u8]) -> Dng {
        // IFD0 only: the selections are never in a sub-IFD, and a DNG's other IFDs are previews
        let opts = lightcraft_tiff::ParseOptions { max_ifds: 1, follow_children: false, ..Default::default() };
        let Ok(tiff) = lightcraft_tiff::Tiff::parse_with(file, &opts) else { return Dng::EMPTY };
        let Some(ifd0) = tiff.ifds.first() else { return Dng::EMPTY };
        let (Some(digests), Some(offsets), Some(counts)) = (ifd0.bytes(DIGESTS), ifd0.get(OFFSETS), ifd0.get(COUNTS)) else {
            return Dng::EMPTY;
        };
        // the three lists are about the same tables, in the same order: a file that can't say the
        // same count three times says nothing we can trust
        let n = offsets.count();
        if n > MAX_TABLES || counts.count() != n || digests.len() != 16 * n {
            return Dng::EMPTY;
        }
        let mut tables = BTreeMap::new();
        for i in 0..n {
            let (Some(d), Some(at), Some(len)) = (digests.get(i * 16..i * 16 + 16), offsets.value.get_u64(i), counts.value.get_u64(i)) else {
                continue;
            };
            let key: String = d.iter().map(|b| format!("{b:02x}")).collect();
            tables.insert(key, table_bytes(file, at, len));
        }
        Dng { tables }
    }

    /// The table `digest` names, as the file holds it.
    pub fn get(&self, digest: &str) -> Option<&[u8]> {
        self.tables.get(&digest.to_ascii_lowercase()).and_then(Option::as_deref)
    }

    /// Whether the file names a table for `digest`, readable or not: its selection is in the file.
    pub fn names(&self, digest: &str) -> bool {
        self.tables.contains_key(&digest.to_ascii_lowercase())
    }
}

/// The file's bytes `at .. at + len`, when they are there and small enough to read: `None` for a
/// table the file names but can't show.
fn table_bytes(file: &[u8], at: u64, len: u64) -> Option<Vec<u8>> {
    let (at, len) = (usize::try_from(at).ok()?, usize::try_from(len).ok()?);
    if len > MAX_TEXT {
        return None;
    }
    file.get(at..at.checked_add(len)?).map(<[u8]>::to_vec)
}

/// The grey selection image in a table's bytes: `(width, height, values 0..1)`.
pub fn decode_image(bytes: &[u8]) -> Option<(usize, usize, Vec<f32>)> {
    let tiff = bytes.get(16..)?;
    let parsed = lightcraft_tiff::Tiff::parse(tiff).ok()?;
    let ifd = parsed.ifds.first()?;
    let u = |tag: u16, i: usize| ifd.get(tag).and_then(|e| e.value.get_u64(i));
    let (w, h) = (u(0x100, 0)?, u(0x101, 0)?);
    let bits = u(0x102, 0).unwrap_or(1);
    let compression = u(0x103, 0).unwrap_or(NONE);
    let samples = u(0x115, 0).unwrap_or(1);
    let predictor = u(0x13D, 0).unwrap_or(NONE);
    if w == 0
        || h == 0
        || w > MAX_EDGE
        || h > MAX_EDGE
        || w.checked_mul(h)? > MAX_PIXELS
        || bits != 8
        || samples != 1
        || !matches!(compression, NONE | DEFLATE | JPEG_XL)
    {
        return None;
    }
    // differencing sits in the stored bytes of an uncompressed or Deflate image; a JPEG XL tile is
    // coded whole, so there is nothing here to undo (and no other predictor is one we can read)
    let differenced = match (compression, predictor) {
        (_, NONE) => false,
        (NONE | DEFLATE, H_DIFF) => true,
        _ => return None,
    };
    // tiles, or strips as tiles the image's width wide
    let (tw, th, offsets, counts) = match (u(0x142, 0), u(0x143, 0)) {
        (Some(tw), Some(th)) => (tw, th, 0x144, 0x145),
        _ => (w, u(0x116, 0).unwrap_or(h).min(h), 0x111, 0x117),
    };
    if tw == 0 || th == 0 {
        return None;
    }
    let (across, down) = (w.div_ceil(tw), h.div_ceil(th));
    let n = across.checked_mul(down)?;
    if n > MAX_TILES || tw.checked_mul(th)? > MAX_PIXELS {
        return None;
    }
    let (w, h, tw, th) = (w as usize, h as usize, tw as usize, th as usize);
    let mut out = vec![0.0f32; w * h];
    for t in 0..n as usize {
        let (off, len) = (usize::try_from(u(offsets, t)?).ok()?, usize::try_from(u(counts, t)?).ok()?);
        let data = tiff.get(off..off.checked_add(len)?)?;
        let (x0, y0) = ((t % across as usize) * tw, (t / across as usize) * th);
        place(
            &mut out,
            (w, h),
            (x0, y0),
            (tw.min(w.saturating_sub(x0)), th.min(h.saturating_sub(y0))),
            &decode_tile(data, compression, tw, th, differenced)?,
        )?;
    }
    Some((w, h, out))
}

/// Copy the `need` (width, height) part of a decoded `tile` (`(width, height, values)`) to `at` in the `size` image
/// `out`. `None` when the tile is smaller than that: its rows would land shifted, or leave a hole.
fn place(out: &mut [f32], size: (usize, usize), at: (usize, usize), need: (usize, usize), tile: &(usize, usize, Vec<f32>)) -> Option<()> {
    let (tile_w, tile_h, values) = tile;
    if *tile_w < need.0 || *tile_h < need.1 || values.len() < tile_w.checked_mul(*tile_h)? {
        return None;
    }
    for y in 0..need.1 {
        for x in 0..need.0 {
            if let (Some(dst), Some(src)) = (out.get_mut((at.1 + y) * size.0 + at.0 + x), values.get(y * tile_w + x)) {
                *dst = *src;
            }
        }
    }
    Some(())
}

/// One tile's values 0..1 as `(width, height, values)`. `differenced` undoes horizontal
/// differencing, which leaves a row its own `tw` bytes; a table's last strip can hold fewer than
/// `th` rows, and `place` needs exactly the rows it asks for, so the height returned is the one the
/// bytes hold.
fn decode_tile(data: &[u8], compression: u64, tw: usize, th: usize, differenced: bool) -> Option<(usize, usize, Vec<f32>)> {
    if compression == JPEG_XL {
        let d = lightcraft_codecs::decode(data, lightcraft_codecs::DecodeOptions { max_size: None, max_pixels: MAX_PIXELS }).ok()?;
        // the decoder hands back linear light: Lightroom's tiles declare a linear transfer, so that is the stored
        // selection (a tile declaring another transfer would come back linearised)
        let v = d.image.data.iter().map(|p| p[0].clamp(0.0, 1.0)).collect();
        return (d.image.width > 0 && d.image.height > 0).then_some((d.image.width, d.image.height, v));
    }
    // a row is its `tw` samples, differenced or not: differencing keeps no extra byte per row
    let row = tw;
    let raw: Cow<[u8]> = match compression {
        NONE => data.into(),
        // the stream is stopped at what the tile could hold, so a small one cannot unpack the memory
        DEFLATE => miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, row.checked_mul(th)?).ok()?.into(),
        _ => return None,
    };
    if !raw.len().is_multiple_of(row) {
        return None;
    }
    let rows = raw.len() / row;
    if rows == 0 || rows > th {
        return None;
    }
    let mut v: Vec<f32> = Vec::with_capacity(rows * tw);
    for r in raw.chunks_exact(row) {
        if differenced {
            // the row's first sample is stored as it is, so running the sum from 0 over the whole
            // row gives every sample back
            let mut prev = 0u8;
            v.extend(r.iter().map(|&d| {
                prev = prev.wrapping_add(d);
                f32::from(prev) / 255.0
            }));
        } else {
            v.extend(r.iter().map(|&b| f32::from(b) / 255.0));
        }
    }
    Some((tw, rows, v))
}

fn pair(m: &XmpValue, k: &str) -> Option<(f64, f64)> {
    let s = m.field(k).and_then(XmpValue::text)?;
    let (a, b) = s.split_once(',')?;
    let (a, b) = (a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?);
    (a.is_finite() && b.is_finite()).then_some((a, b))
}

/// `top,left,bottom,right` as rationals (`0/1,0/1,1920/1,2880/1`).
fn area(m: &XmpValue) -> Option<[f64; 4]> {
    let s = m.field("crs:WholeImageArea").and_then(XmpValue::text)?;
    let v: Vec<f64> = s
        .split(',')
        .map(|r| {
            let (n, d) = r.split_once('/').unwrap_or((r, "1"));
            let (n, d) = (n.trim().parse::<f64>().ok()?, d.trim().parse::<f64>().ok()?);
            (d != 0.0).then(|| n / d).filter(|x| x.is_finite())
        })
        .collect::<Option<_>>()?;
    let [t, l, b, r] = v[..] else { return None };
    (b > t && r > l).then_some([t, l, b, r])
}

/// The `Mask/Image` component `m` as one of our shapes, from the selection stored for it (in
/// `values`, the packet, or in `dng`, the file itself; `None`: no readable selection for it).
pub fn image_mask(values: &Values, dng: &Dng, m: &XmpValue) -> Option<Value> {
    let digest = m.field("crs:MaskDigest").and_then(XmpValue::text).filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()))?;
    // the packet's own table wins where a DNG carries a copy too; a packet table that can't be read
    // is not replaced by that copy
    let bytes: Cow<[u8]> = match values.get(&format!("crs:Table_{digest}")).and_then(XmpValue::text) {
        Some(text) => decode_text(text)?.into(),
        None => dng.get(digest)?.into(),
    };
    let (w, h, px) = decode_image(&bytes)?;
    // where the selection sits: without its corner, or with a box outside the image, it would land in the wrong place
    let (ox, oy) = pair(m, "crs:Origin")?;
    let [t, l, b, r] = area(m).or_else(|| pair(m, "crs:FullMaskSize").map(|(fw, fh)| [0.0, 0.0, fh, fw])).filter(|a| a[2] > a[0] && a[3] > a[1])?;
    let rect = [(ox - l) / (r - l), (oy - t) / (b - t), (ox + w as f64 - l) / (r - l), (oy + h as f64 - t) / (b - t)];
    if !rect.iter().all(|v| v.is_finite() && (-BOX_SLACK..=1.0 + BOX_SLACK).contains(v)) {
        return None;
    }
    let side = w.max(h).clamp(16, lightcraft_develop::segmask::MAX_SIDE);
    let logits = grid(w, h, &px, side);
    let seg = serde_json::to_value(SegMask::from_logits_in(side, &logits, rect)).ok()?;
    // Subject and Sky keep their name (a selection by description, its segmentation the stored one); other kinds
    // are a selection of their own
    Some(match m.field("crs:MaskSubType").and_then(XmpValue::text) {
        Some("1") => json!({"kind": "prompt", "text": "subject", "seg": seg}),
        Some("2") => json!({"kind": "prompt", "text": "sky", "seg": seg}),
        _ => json!({"kind": "object", "hint": [], "seg": seg}),
    })
}

/// Whether `m` names a selection that is stored, in the packet (`crs:Table_<MaskDigest>`) or in the
/// file (`dng`), readable or not.
pub fn stored(values: &Values, dng: &Dng, m: &XmpValue) -> bool {
    m.field("crs:MaskDigest").and_then(XmpValue::text).is_some_and(|d| values.contains_key(&format!("crs:Table_{d}")) || dng.names(d))
}

/// `side × side` logits from a `w × h` image of values 0..1, one axis at a time ([`taps`]); the longer axis goes
/// first, so the image in between is at most the shorter axis × `side`.
fn grid(w: usize, h: usize, px: &[f32], side: usize) -> Vec<f32> {
    let at = |x: usize, y: usize| px.get(y * w + x).copied().unwrap_or(0.0);
    let (across, down) = (taps(w, side), taps(h, side));
    let mut out = vec![0.0f32; side * side];
    if w <= h {
        let mut mid = vec![0.0f32; w * side];
        for (gy, t) in down.iter().enumerate() {
            for x in 0..w {
                mid[gy * w + x] = t.iter().map(|&(y, k)| at(x, y) * k).sum();
            }
        }
        for gy in 0..side {
            for (gx, t) in across.iter().enumerate() {
                out[gy * side + gx] = t.iter().map(|&(x, k)| mid.get(gy * w + x).copied().unwrap_or(0.0) * k).sum();
            }
        }
    } else {
        let mut mid = vec![0.0f32; side * h];
        for y in 0..h {
            for (gx, t) in across.iter().enumerate() {
                mid[y * side + gx] = t.iter().map(|&(x, k)| at(x, y) * k).sum();
            }
        }
        for (gy, t) in down.iter().enumerate() {
            for gx in 0..side {
                out[gy * side + gx] = t.iter().map(|&(y, k)| mid.get(y * side + gx).copied().unwrap_or(0.0) * k).sum();
            }
        }
    }
    out.into_iter().map(logit).collect()
}

/// The `n` samples of one axis brought to `m` cells: for each cell, the samples it takes and their weights. Fewer
/// cells than samples, a cell averages the samples it covers (a strand of hair thinner than a cell still counts);
/// more, it interpolates between the two nearest.
fn taps(n: usize, m: usize) -> Vec<Vec<(usize, f32)>> {
    let last = n.saturating_sub(1);
    let s = n as f64 / m as f64;
    (0..m)
        .map(|i| {
            if s > 1.0 {
                let (a, b) = (i as f64 * s, (i + 1) as f64 * s);
                (a.floor() as usize..(b.ceil() as usize).min(n))
                    .map(|j| (j, ((b.min(j as f64 + 1.0) - a.max(j as f64)) / s) as f32))
                    .filter(|&(_, k)| k > 0.0)
                    .collect()
            } else {
                let x = ((i as f64 + 0.5) * s - 0.5).max(0.0);
                let (j, f) = ((x.floor() as usize).min(last), (x - x.floor()) as f32);
                vec![(j, 1.0 - f), ((j + 1).min(last), f)]
            }
        })
        .collect()
}

fn logit(p: f32) -> f32 {
    let p = p.clamp(1e-6, 1.0 - 1e-6);
    (p / (1.0 - p)).ln().clamp(-FULL, FULL)
}

/// Turn a stored segmentation (`seg` JSON, on the image before `o`) into the frame `o` gives: its
/// rectangle's corners and its grid's cells go through the orientation. Left as it is when it
/// can't be read.
pub fn turn_seg(seg: &mut Value, o: Orientation) {
    if o == Orientation::Normal {
        return;
    }
    let Ok(s) = serde_json::from_value::<SegMask>(seg.clone()) else { return };
    let (Some(logits), Some(r)) = (s.logits(), s.bounds()) else { return };
    let side = s.side as usize;
    let mut out = vec![-FULL; side * side];
    for y in 0..side {
        for x in 0..side {
            let (u, v) = o.map(x as f64 + 0.5, y as f64 + 0.5, side as f64, side as f64);
            let (u, v) = (u.floor().clamp(0.0, (side - 1) as f64) as usize, v.floor().clamp(0.0, (side - 1) as f64) as usize);
            if let (Some(d), Some(src)) = (out.get_mut(v * side + u), logits.get(y * side + x)) {
                *d = *src;
            }
        }
    }
    let (a, b) = (o.map(r[0], r[1], 1.0, 1.0), o.map(r[2], r[3], 1.0, 1.0));
    let rect = [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)];
    if let Ok(v) = serde_json::to_value(SegMask::from_logits_in(side, &out, rect)) {
        *seg = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Encode bytes as a table's text (the inverse of [`decode_text`]).
    fn encode(bytes: &[u8]) -> String {
        let mut s = String::new();
        for w in bytes.chunks(4) {
            let mut b = [0u8; 4];
            b[..w.len()].copy_from_slice(w);
            let mut v = u32::from_le_bytes(b) as u64;
            for _ in 0..5 {
                s.push(ALPHABET[(v % 85) as usize] as char);
                v /= 85;
            }
        }
        s
    }

    #[test]
    fn the_alphabet_is_85_distinct_xml_safe_characters() {
        let mut seen = std::collections::BTreeSet::new();
        for c in ALPHABET {
            assert!(seen.insert(*c));
            assert!(!b"&<>\"\\ ".contains(c), "{}", *c as char);
        }
    }

    #[test]
    fn text_decodes_as_lightroom_writes_it() {
        // the header and TIFF signature as they open every table seen
        let b = decode_text("20000100000000000000iMH4080000").unwrap();
        assert_eq!(&b[..16], &[2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&b[16..], b"II*\x00\x08\x00\x00\x00");
        let bytes: Vec<u8> = (0..=255u8).collect();
        assert_eq!(decode_text(&encode(&bytes)).unwrap(), bytes);
    }

    #[test]
    fn hostile_text_is_refused() {
        for s in ["", "abcd", "&&&&&", "#####", "0000\"", "00000 0000"] {
            assert_eq!(decode_text(s), None, "{s:?}");
        }
        assert_eq!(decode_image(&decode_text("20000100000000000000").unwrap()), None);
        assert_eq!(decode_image(&[0; 40]), None);
    }

    /// An uncompressed 8-bit grey TIFF of `w × h` with these samples, behind the 16-byte header.
    fn tiff(w: u32, h: u32, samples: &[u8]) -> Vec<u8> {
        let mut t = b"II*\x00\x08\x00\x00\x00".to_vec();
        let entries: [(u16, u16, u32); 8] =
            [(0x100, 4, w), (0x101, 4, h), (0x102, 3, 8), (0x103, 3, 1), (0x106, 3, 1), (0x111, 4, 0), (0x115, 3, 1), (0x117, 4, w * h)];
        let data_at = 8 + 2 + entries.len() as u32 * 12 + 4;
        t.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, typ, v) in entries {
            let v = if tag == 0x111 { data_at } else { v };
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&typ.to_le_bytes());
            t.extend_from_slice(&1u32.to_le_bytes());
            t.extend_from_slice(&v.to_le_bytes());
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(samples);
        let mut out = [2u32, 1, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        out.extend(t);
        out
    }

    /// The attributes of the test's `Mask/Image` component: a Subject selection at (2, 1) of an 8 × 4 mask.
    const SUBJECT_AT_2_1: &str = r#"crs:MaskSubType="1" crs:MaskDigest="ABCD" crs:MaskBlendMode="1" crs:Origin="2,1" crs:WholeImageArea="0/1,0/1,4/1,8/1" crs:FullMaskSize="8,4""#;

    fn component(xmp_attrs: &str) -> (Values, XmpValue) {
        component_with(SUBJECT_AT_2_1, xmp_attrs)
    }

    fn component_with(mask_attrs: &str, xmp_attrs: &str) -> (Values, XmpValue) {
        let d = lightcraft_meta::parse_xmp(&packet(mask_attrs, xmp_attrs)).unwrap();
        let c = d.values.get("crs:MaskGroupBasedCorrections").unwrap().items()[0].clone();
        let m = c.field("crs:CorrectionMasks").unwrap().items()[0].clone();
        (d.values, m)
    }

    /// A packet that holds one `Mask/Image` component and nothing else.
    fn packet(mask_attrs: &str, xmp_attrs: &str) -> String {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" {xmp_attrs}>
            <crs:MaskGroupBasedCorrections><rdf:Seq><rdf:li><rdf:Description crs:What="Correction">
            <crs:CorrectionMasks><rdf:Seq><rdf:li crs:What="Mask/Image" {mask_attrs}/></rdf:Seq></crs:CorrectionMasks>
            </rdf:Description></rdf:li></rdf:Seq></crs:MaskGroupBasedCorrections></rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    }

    #[test]
    fn a_stored_selection_becomes_a_segmentation_over_its_box() {
        // a 4 × 2 selection, its left half selected, placed at (2, 1) in an 8 × 4 mask
        let text = encode(&tiff(4, 2, &[255, 255, 0, 0, 255, 255, 0, 0]));
        let (values, m) = component(&format!("crs:Table_ABCD=\"{text}\""));
        let shape = image_mask(&values, &Dng::EMPTY, &m).expect("decoded");
        assert_eq!((shape["kind"].as_str(), shape["text"].as_str()), (Some("prompt"), Some("subject")), "a Subject keeps its name");
        let seg: SegMask = serde_json::from_value(shape["seg"].clone()).unwrap();
        assert_eq!(seg.bounds(), Some([0.25, 0.25, 0.75, 0.75]));
        let (side, l) = (seg.side as usize, seg.logits().unwrap());
        let row = side / 2;
        assert!(l[row * side + side / 8] > 5.0 && l[row * side + side - 1 - side / 8] < -5.0, "selected left, not right");
    }

    #[test]
    fn a_correction_takes_the_stored_selection_with_its_blend_mode() {
        let text = encode(&tiff(4, 2, &[255, 255, 0, 0, 255, 255, 0, 0]));
        let (values, _) = component(&format!("crs:Table_ABCD=\"{text}\""));
        let (masks, skipped) = crate::crs_masks::masks(&values, &Dng::EMPTY, crate::crs_masks::DEFAULT_ASPECT);
        assert!(skipped.is_empty(), "{skipped:?}");
        let c = &masks[0]["components"][0];
        assert_eq!((c["op"].as_str(), c["shape"]["kind"].as_str()), (Some("subtract"), Some("prompt")));
        // without the table: Subject our way, as before
        let (values, _) = component("");
        let (masks, _) = crate::crs_masks::masks(&values, &Dng::EMPTY, crate::crs_masks::DEFAULT_ASPECT);
        assert_eq!(masks[0]["components"][0]["shape"]["kind"], "subject");
    }

    #[test]
    fn a_missing_or_damaged_selection_is_none() {
        let (values, m) = component("");
        assert_eq!(image_mask(&values, &Dng::EMPTY, &m), None);
        let (values, m) = component("crs:Table_ABCD=\"0000\"");
        assert_eq!(image_mask(&values, &Dng::EMPTY, &m), None);
    }

    #[test]
    fn a_tile_smaller_than_its_place_is_refused() {
        // a 4 × 2 tile placed at (2, 1) of an 8 × 4 image, then one a pixel too narrow or too short
        let mut out = vec![0.0; 32];
        assert_eq!(place(&mut out, (8, 4), (2, 1), (4, 2), &(4, 2, vec![1.0; 8])), Some(()));
        assert_eq!(out.iter().filter(|v| **v == 1.0).count(), 8);
        assert_eq!((out[8 + 2], out[2 * 8 + 5], out[8 + 1]), (1.0, 1.0, 0.0));
        assert_eq!(place(&mut out, (8, 4), (2, 1), (4, 2), &(3, 2, vec![1.0; 6])), None);
        assert_eq!(place(&mut out, (8, 4), (2, 1), (4, 2), &(4, 1, vec![1.0; 4])), None);
        assert_eq!(place(&mut out, (8, 4), (2, 1), (4, 2), &(4, 2, vec![1.0; 7])), None, "fewer values than it claims");
        // an edge tile need only cover the part inside the image
        assert_eq!(place(&mut out, (8, 4), (6, 3), (2, 1), &(4, 2, vec![1.0; 8])), Some(()));
    }

    #[test]
    fn a_thin_part_of_a_large_selection_survives_the_grid() {
        // a strand one pixel wide in a selection three times the grid's width: sampling every third column
        // would miss it, averaging what each cell covers keeps a third of it
        let side = lightcraft_develop::segmask::MAX_SIDE;
        let (w, h) = (3 * side, 16);
        let px: Vec<f32> = (0..w * h).map(|i| if i % w == 3 { 1.0 } else { 0.0 }).collect();
        let g = grid(w, h, &px, side);
        let row = side / 2 * side;
        let p = 1.0 / (1.0 + (-g[row + 1]).exp());
        assert!((p - 1.0 / 3.0).abs() < 0.01, "the cell over columns 3..6: {p}");
        assert!(g[row] <= -FULL + 1e-3 && g[row + 2] <= -FULL + 1e-3, "its neighbours stay unselected");
        // a small selection is interpolated as before: a 2 × 2 image's corners fill the grid's corners
        let g = grid(2, 2, &[1.0, 0.0, 0.0, 0.0], 16);
        assert!(g[0] >= FULL - 1e-3 && g[15] <= -FULL + 1e-3 && g[255] <= -FULL + 1e-3);
    }

    #[test]
    fn an_overlong_selection_is_refused() {
        // within the pixel budget but longer than any mask: refused before its resampling is set up
        let row = |w: u64| tiff(w as u32, 1, &vec![255; w as usize]);
        assert_eq!(decode_image(&row(MAX_EDGE)).map(|(w, h, _)| (w, h)), Some((MAX_EDGE as usize, 1)));
        assert_eq!(decode_image(&row(MAX_EDGE + 1)), None);
    }

    /// A table's bytes: the 16-byte header, then a little-endian TIFF of one IFD with `tags` (`(tag, type, values)`:
    /// type 3 short or 4 long, several values only as longs). The values of `offsets` are replaced by the positions
    /// of `blobs`, which follow the IFD.
    fn tiff_ifd(tags: &[(u16, u16, Vec<u32>)], offsets: u16, blobs: &[Vec<u8>]) -> Vec<u8> {
        let ifd_end = 8 + 2 + 12 * tags.len() + 4;
        let arrays: usize =
            tags.iter().map(|(tag, _, v)| if *tag == offsets { blobs.len() } else { v.len() }).filter(|n| *n > 1).map(|n| 4 * n).sum();
        let mut at = (ifd_end + arrays) as u32;
        let positions: Vec<u32> = blobs
            .iter()
            .map(|b| {
                let p = at;
                at += b.len() as u32;
                p
            })
            .collect();
        let (mut t, mut extra) = (b"II*\x00\x08\x00\x00\x00".to_vec(), Vec::new());
        t.extend_from_slice(&(tags.len() as u16).to_le_bytes());
        for (tag, typ, values) in tags {
            let values = if *tag == offsets { &positions } else { values };
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&typ.to_le_bytes());
            t.extend_from_slice(&(values.len() as u32).to_le_bytes());
            if values.len() > 1 {
                t.extend_from_slice(&((ifd_end + extra.len()) as u32).to_le_bytes());
                values.iter().for_each(|v| extra.extend_from_slice(&v.to_le_bytes()));
            } else {
                t.extend_from_slice(&values[0].to_le_bytes());
            }
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend(extra);
        blobs.iter().for_each(|b| t.extend_from_slice(b));
        let mut out = [2u32, 1, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        out.extend(t);
        out
    }

    #[test]
    fn a_tiled_jpeg_xl_selection_decodes() {
        // as Lightroom stores them: tiles coded in JPEG XL, here 6 × 3 in 4 × 2 tiles whose edge tiles are coded at
        // the full tile size. This encoder declares sRGB, so the values come back linearised (Lightroom's declare a
        // linear transfer, which leaves them as stored)
        use zune_core::{bit_depth::BitDepth, colorspace::ColorSpace, options::EncoderOptions};
        let (w, h, tw, th) = (6usize, 3usize, 4usize, 2usize);
        let value = |x: usize, y: usize| (x * 40 + y * 13) as u8;
        let mut tiles = Vec::new();
        for ty in 0..2 {
            for tx in 0..2 {
                let px: Vec<u8> = (0..th).flat_map(|y| (0..tw).map(move |x| value((tx * tw + x).min(w - 1), (ty * th + y).min(h - 1)))).collect();
                let mut out = Vec::new();
                zune_jpegxl::JxlSimpleEncoder::new(&px, EncoderOptions::new(tw, th, ColorSpace::Luma, BitDepth::Eight)).encode(&mut out).unwrap();
                tiles.push(out);
            }
        }
        let counts = tiles.iter().map(|t| t.len() as u32).collect();
        let tags = [
            (0x100, 4, vec![w as u32]),
            (0x101, 4, vec![h as u32]),
            (0x102, 3, vec![8]),
            (0x103, 3, vec![JPEG_XL as u32]),
            (0x106, 3, vec![1]),
            (0x115, 3, vec![1]),
            (0x142, 4, vec![tw as u32]),
            (0x143, 4, vec![th as u32]),
            (0x144, 4, vec![]),
            (0x145, 4, counts),
        ];
        let (gw, gh, px) = decode_image(&tiff_ifd(&tags, 0x144, &tiles)).expect("decoded");
        assert_eq!((gw, gh), (w, h));
        for y in 0..h {
            for x in 0..w {
                let v = f32::from(value(x, y)) / 255.0;
                let want = if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
                assert!((px[y * w + x] - want).abs() < 1e-3, "({x}, {y}): {} for {want}", px[y * w + x]);
            }
        }
    }

    /// A `w` × `h` selection in strips of `band` rows (the last one holding the rows the full ones
    /// leave over), as stored and as Deflate-compressed horizontal differencing (how a DNG keeps its
    /// own): a differenced row is its own width, its first sample stored as it is and each later one
    /// as its difference from the sample before it in the row, wrapping mod 256.
    fn strips(w: usize, h: usize, band: usize) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let plain: Vec<Vec<u8>> = (0..h.div_ceil(band))
            .map(|i| (i * band..((i + 1) * band).min(h)).flat_map(|y| (0..w).map(move |x| (x * 37 + y * 91) as u8)).collect())
            .collect();
        let packed = plain
            .iter()
            .map(|b| {
                let mut d = Vec::with_capacity(b.len());
                for row in b.chunks(w) {
                    let mut prev = 0u8;
                    for &v in row {
                        d.push(v.wrapping_sub(prev));
                        prev = v;
                    }
                }
                miniz_oxide::deflate::compress_to_vec_zlib(&d, 6)
            })
            .collect();
        (plain, packed)
    }

    /// A table holding `strips` as the strips of a `w` × `h` image, `band` rows to a strip, under
    /// `compression` and `predictor`.
    fn strip_table(w: usize, h: usize, band: usize, strips: &[Vec<u8>], compression: u32, predictor: Option<u32>) -> Vec<u8> {
        let mut tags = vec![
            (0x100, 4, vec![w as u32]),
            (0x101, 4, vec![h as u32]),
            (0x102, 3, vec![8]),
            (0x103, 3, vec![compression]),
            (0x115, 3, vec![1]),
            (0x116, 4, vec![band as u32]),
            (0x111, 4, vec![]),
            (0x117, 4, strips.iter().map(|b| b.len() as u32).collect()),
        ];
        if let Some(p) = predictor {
            tags.push((0x13D, 3, vec![p]));
        }
        tiff_ifd(&tags, 0x111, strips)
    }

    /// The same selection in strips, stored as it is and stored Deflate-compressed with horizontal
    /// differencing (how a DNG keeps its own): the two must decode to the same values.
    #[test]
    fn a_deflate_selection_in_strips_decodes_as_the_same_image_stored_raw() {
        let (w, h, band) = (6usize, 3usize, 2usize);
        let (plain, packed) = strips(w, h, band);
        let raw = decode_image(&strip_table(w, h, band, &plain, 1, None)).expect("the uncompressed strips decode");
        let zipped = decode_image(&strip_table(w, h, band, &packed, 8, Some(2))).expect("the Deflate strips decode");
        assert_eq!((zipped.0, zipped.1), (raw.0, raw.1), "the same size");
        assert_eq!(zipped.2, raw.2, "differencing undoes to the same selection");
        assert!(zipped.2.iter().any(|&v| v > 0.5) && zipped.2.iter().any(|&v| v < 0.5), "both levels are there");
        // a stream cut short is refused, not half a selection
        let mut cut = packed.clone();
        let last = cut.len() - 1;
        let half = cut[last].len() / 2;
        cut[last].truncate(half);
        assert_eq!(decode_image(&strip_table(w, h, band, &cut, 8, Some(2))), None, "a truncated Deflate stream");
        // and one that unpacks to more than the strip holds is stopped at the strip's own size
        let mut bomb = packed.clone();
        bomb[0] = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0u8; 1 << 20], 6);
        assert_eq!(decode_image(&strip_table(w, h, band, &bomb, 8, Some(2))), None, "a Deflate bomb");
    }

    /// A selection of the shape the files hold: wider than the grid by far, a width that is no
    /// power of two (so a byte added to a row shears every row after it), and a height that leaves
    /// a short last strip.
    #[test]
    fn a_deflate_selection_ends_with_a_short_strip() {
        let (w, h, band) = (1023usize, 300usize, 128usize);
        let (plain, packed) = strips(w, h, band);
        assert_eq!(plain.len(), h.div_ceil(band), "one strip per band of rows");
        assert_eq!(plain.last().unwrap().len(), w * (h % band), "the last strip holds the rows the others leave over");
        let raw = decode_image(&strip_table(w, h, band, &plain, 1, None)).expect("the uncompressed strips decode");
        let zipped = decode_image(&strip_table(w, h, band, &packed, 8, Some(2))).expect("the Deflate strips decode");
        assert_eq!((zipped.0, zipped.1), (w, h), "the whole image");
        assert_eq!(zipped.2, raw.2, "the short strip lands with the rest");
        assert!(zipped.2[(h - 1) * w..].iter().any(|&v| v > 0.0), "its last row is there, not left blank");
    }

    #[test]
    fn a_hostile_selection_image_is_refused() {
        // a 4 × 2 strip image; each case breaks one thing about it
        let strip = |change: &dyn Fn(&mut Vec<(u16, u16, Vec<u32>)>)| {
            let mut tags = vec![
                (0x100, 4, vec![4]),
                (0x101, 4, vec![2]),
                (0x102, 3, vec![8]),
                (0x103, 3, vec![1]),
                (0x111, 4, vec![]),
                (0x115, 3, vec![1]),
                (0x117, 4, vec![8]),
            ];
            change(&mut tags);
            decode_image(&tiff_ifd(&tags, 0x111, &[vec![255; 8]]))
        };
        let set =
            |tag: u16, v: Vec<u32>| move |tags: &mut Vec<(u16, u16, Vec<u32>)>| tags.iter_mut().filter(|t| t.0 == tag).for_each(|t| t.2 = v.clone());
        assert!(strip(&|_| {}).is_some(), "the unbroken image decodes");
        for (what, case) in [
            ("16-bit samples", strip(&set(0x102, vec![16]))),
            ("three samples", strip(&set(0x115, vec![3]))),
            ("old-style JPEG", strip(&set(0x103, vec![6]))),
            // a Deflate tile whose bytes aren't a zlib stream (a real one is decoded below)
            ("a corrupt Deflate stream", strip(&set(0x103, vec![8]))),
            ("a predictor we can't undo", strip(&|tags| tags.push((0x13D, 3, vec![3])))),
            (
                "differenced JPEG XL",
                strip(&|tags| {
                    tags.retain(|t| t.0 != 0x103);
                    tags.push((0x103, 3, vec![52546]));
                    tags.push((0x13D, 3, vec![2]));
                }),
            ),
            ("a strip longer than the file", strip(&set(0x117, vec![4096]))),
            ("no width", strip(&|tags| tags.retain(|t| t.0 != 0x100))),
        ] {
            assert_eq!(case, None, "{what}");
        }
        // more tiles than allowed (1 × 1 tiles over 128 × 64), refused before any is read
        let tags = [
            (0x100, 4, vec![128]),
            (0x101, 4, vec![64]),
            (0x102, 3, vec![8]),
            (0x103, 3, vec![1]),
            (0x115, 3, vec![1]),
            (0x142, 4, vec![1]),
            (0x143, 4, vec![1]),
        ];
        assert_eq!(decode_image(&tiff_ifd(&tags, 0, &[])), None);
    }

    /// A `crs:MaskDigest` as the packet writes it, and the 16 bytes the DNG's tag holds for it.
    const DIGEST_HEX: &str = "ABCDEF0123456789ABCDEF0123456789";
    const DIGEST_BYTES: [u8; 16] = [0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89];
    /// A digest the test's DNG never names.
    const OTHER_HEX: &str = "11111111111111111111111111111111";

    /// The test's Subject component, naming `digest`.
    fn subject_naming(digest: &str) -> String {
        SUBJECT_AT_2_1.replace(r#"crs:MaskDigest="ABCD""#, &format!(r#"crs:MaskDigest="{digest}""#))
    }

    /// One IFD0 entry, values of one type, several of them only as longs.
    fn ifd_entry(out: &mut Vec<u8>, tag: u16, typ: u16, count: u32, value: u32) {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&typ.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&value.to_le_bytes());
    }

    /// A minimal DNG: IFD0 carrying `DNGVersion` and the three tags that name the selection `tables`
    /// (`(16-byte digest, the table's bytes)`), the tables themselves end to end after the lists, the
    /// last ending where the file does. `spoil` rewrites the offsets and the counts before they are
    /// written, for the files that lie about where their tables are.
    fn dng_table(tables: &[([u8; 16], Vec<u8>)], spoil: impl FnOnce(&mut Vec<u32>, &mut Vec<u32>)) -> Vec<u8> {
        let n = tables.len();
        // a list of one value sits inside its entry; a longer one follows the digests, and the
        // tables follow everything the IFD points at
        let (lists_at, mut at) = (62 + 16 * n, 62 + 16 * n + if n == 1 { 0 } else { 8 * n });
        let (mut offsets, mut counts) = (Vec::new(), Vec::new());
        for (_, t) in tables {
            offsets.push(at as u32);
            counts.push(t.len() as u32);
            at += t.len();
        }
        spoil(&mut offsets, &mut counts);
        let (one, two) = (offsets.first().copied().unwrap_or(0), counts.first().copied().unwrap_or(0));
        let mut out = b"II*\x00\x08\x00\x00\x00".to_vec();
        out.extend_from_slice(&4u16.to_le_bytes());
        ifd_entry(&mut out, 50706, 1, 4, u32::from_le_bytes([1, 7, 0, 0]));
        ifd_entry(&mut out, 52540, 1, (16 * n) as u32, 62);
        ifd_entry(&mut out, 52541, 4, offsets.len() as u32, if n == 1 { one } else { lists_at as u32 });
        ifd_entry(&mut out, 52542, 4, counts.len() as u32, if n == 1 { two } else { (lists_at + 4 * n) as u32 });
        out.extend_from_slice(&0u32.to_le_bytes());
        for (d, _) in tables {
            out.extend_from_slice(d);
        }
        if n > 1 {
            for o in &offsets {
                out.extend_from_slice(&o.to_le_bytes());
            }
            for c in &counts {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        for (_, t) in tables {
            out.extend_from_slice(t);
        }
        out
    }

    #[test]
    fn a_dng_that_names_its_selection_gives_the_stored_one() {
        // a Subject whose selection the file keeps in itself, named by the digest the component gives
        let half = tiff(4, 2, &[255, 255, 0, 0, 255, 255, 0, 0]);
        let dng = Dng::of(&dng_table(&[(DIGEST_BYTES, half)], |_, _| {}));
        assert!(dng.names(DIGEST_HEX) && dng.get(DIGEST_HEX).is_some(), "the file names the digest");
        // through the path a file's own packet comes in on: the stored selection, not our guess
        let sc = crate::sidecar::parse_sidecar_with(&packet(&subject_naming(DIGEST_HEX), ""), crate::crs::Target::Any, &dng)
            .expect("a packet holding one mask");
        let Some(crate::sidecar::DevelopPatch::Partial(settings)) = sc.develop else {
            panic!("a crs: packet reads as mapped settings, not {:?}", sc.develop)
        };
        let shape = &settings["masks"][0]["components"][0]["shape"];
        assert_eq!((shape["kind"].as_str(), shape["text"].as_str()), (Some("prompt"), Some("subject")), "the stored selection, still a Subject");
        assert!(shape["seg"].is_object(), "and holding what the file stored");
        // a digest the file doesn't name: our Subject as before, and nothing reported
        let (values, _) = component_with(&subject_naming(OTHER_HEX), "");
        let (masks, skipped) = crate::crs_masks::masks(&values, &dng, crate::crs_masks::DEFAULT_ASPECT);
        assert_eq!(masks[0]["components"][0]["shape"]["kind"], "subject", "our Subject stands in");
        assert!(skipped.is_empty(), "{skipped:?}");
        // where both hold the table, the packet's own wins: this one is selected everywhere, the
        // file's copy only on its left
        let all = encode(&tiff(4, 2, &[255; 8]));
        let (values, m) = component_with(&subject_naming(DIGEST_HEX), &format!("crs:Table_{DIGEST_HEX}=\"{all}\""));
        let seg: SegMask = serde_json::from_value(image_mask(&values, &dng, &m).expect("decoded")["seg"].clone()).unwrap();
        assert!(seg.logits().unwrap().iter().all(|&v| v > 5.0), "the packet's table, not the file's copy");
    }

    #[test]
    fn a_dng_that_names_an_unreadable_selection_is_reported() {
        // a table the file names but keeps past its own end
        let file = dng_table(&[(DIGEST_BYTES, tiff(4, 2, &[255; 8]))], |o, _| o[0] = 1 << 20);
        let dng = Dng::of(&file);
        assert!(dng.names(DIGEST_HEX), "the selection is in the file");
        assert_eq!(dng.get(DIGEST_HEX), None, "and can't be read");
        let (values, m) = component_with(&subject_naming(DIGEST_HEX), "");
        assert_eq!(image_mask(&values, &dng, &m), None);
        let (masks, skipped) = crate::crs_masks::masks(&values, &dng, crate::crs_masks::DEFAULT_ASPECT);
        assert_eq!(masks[0]["components"][0]["shape"]["kind"], "subject", "our Subject stands in");
        assert_eq!(skipped, vec!["AI mask (stored selection unreadable)".to_string()], "and the import says so");
    }

    #[test]
    fn a_hostile_dng_table_directory_is_refused() {
        let good = || dng_table(&[(DIGEST_BYTES, tiff(4, 2, &[255; 8]))], |_, _| {});
        assert!(Dng::of(&good()).get(DIGEST_HEX).is_some(), "the honest file reads");
        for (what, spoil) in [
            ("an offset past the end", (|o: &mut Vec<u32>, _| o[0] = 1 << 20) as fn(&mut _, &mut _)),
            ("a count that runs off the end of arithmetic", |o: &mut Vec<u32>, c: &mut Vec<u32>| {
                o[0] = u32::MAX - 4;
                c[0] = u32::MAX;
            }),
            ("a count over the cap on a table", |_: &mut Vec<u32>, c: &mut Vec<u32>| c[0] = MAX_TEXT as u32 + 1),
        ] {
            let dng = Dng::of(&dng_table(&[(DIGEST_BYTES, tiff(4, 2, &[255; 8]))], spoil));
            assert!(dng.names(DIGEST_HEX), "{what}: the digest is still named");
            assert_eq!(dng.get(DIGEST_HEX), None, "{what}");
        }
        // lists that don't say the same count agree on nothing, so nothing is named
        for (what, spoil) in [
            ("an offset list too long", (|o: &mut Vec<u32>, _| o.push(0)) as fn(&mut _, &mut _)),
            ("a count list too short", |_: &mut Vec<u32>, c: &mut Vec<u32>| c.clear()),
        ] {
            let dng = Dng::of(&dng_table(&[(DIGEST_BYTES, tiff(4, 2, &[255; 8]))], spoil));
            assert!(!dng.names(DIGEST_HEX), "{what}");
            assert!(!dng.names(OTHER_HEX), "{what}");
        }
        // a DNG that names no selection, and a file that isn't a TIFF, name nothing
        assert!(!Dng::of(&dng_table(&[], |_, _| {})).names(DIGEST_HEX), "no tables");
        assert!(!Dng::of(&[0u8; 64]).names(DIGEST_HEX), "not a TIFF");
    }

    #[test]
    fn a_selection_that_cannot_be_placed_is_refused_and_reported() {
        let text = encode(&tiff(4, 2, &[255, 255, 0, 0, 255, 255, 0, 0]));
        let table = format!("crs:Table_ABCD=\"{text}\"");
        let without_origin = SUBJECT_AT_2_1.replace(r#"crs:Origin="2,1" "#, "");
        let outside = SUBJECT_AT_2_1.replace(r#"crs:Origin="2,1""#, r#"crs:Origin="6,3""#);
        for (what, attrs) in [("no origin", without_origin.as_str()), ("a box past the image", outside.as_str())] {
            let (values, m) = component_with(attrs, &table);
            assert_eq!(image_mask(&values, &Dng::EMPTY, &m), None, "{what}");
            // our Subject stands in, and the import says the stored one wasn't used
            let (masks, skipped) = crate::crs_masks::masks(&values, &Dng::EMPTY, crate::crs_masks::DEFAULT_ASPECT);
            assert_eq!(masks[0]["components"][0]["shape"]["kind"], "subject", "{what}");
            assert_eq!(skipped, vec!["AI mask (stored selection unreadable)".to_string()], "{what}");
        }
        // a readable one is not reported
        let (values, _) = component(&table);
        assert!(crate::crs_masks::masks(&values, &Dng::EMPTY, crate::crs_masks::DEFAULT_ASPECT).1.is_empty());
    }

    #[test]
    fn a_stored_selection_keeps_its_kind() {
        let text = encode(&tiff(4, 2, &[255; 8]));
        let table = format!("crs:Table_ABCD=\"{text}\"");
        for (subtype, kind, label) in [("1", "prompt", Some("subject")), ("2", "prompt", Some("sky")), ("3", "object", None)] {
            let attrs = SUBJECT_AT_2_1.replace(r#"crs:MaskSubType="1""#, &format!(r#"crs:MaskSubType="{subtype}""#));
            let (values, m) = component_with(&attrs, &table);
            let shape = image_mask(&values, &Dng::EMPTY, &m).expect("decoded");
            assert_eq!((shape["kind"].as_str(), shape["text"].as_str()), (Some(kind), label), "subtype {subtype}");
            assert!(shape["seg"].is_object(), "subtype {subtype}");
        }
    }

    #[test]
    fn a_turned_segmentation_keeps_what_it_selects() {
        // left column selected over the box [0.1, 0.2, 0.5, 0.6] of the stored image
        let side = 16;
        let logits: Vec<f32> = (0..side * side).map(|i| if i % side < 4 { FULL } else { -FULL }).collect();
        let mut v = serde_json::to_value(SegMask::from_logits_in(side, &logits, [0.1, 0.2, 0.5, 0.6])).unwrap();
        // Exif 8: the stored image's left edge is the upright photo's bottom
        turn_seg(&mut v, Orientation::from_exif(8));
        let s: SegMask = serde_json::from_value(v).unwrap();
        let b = s.bounds().unwrap();
        for (got, want) in b.iter().zip([0.2, 0.5, 0.6, 0.9]) {
            assert!((got - want).abs() < 1e-9, "{b:?}");
        }
        let l = s.logits().unwrap();
        assert!(l[(side - 1) * side + side / 2] > 5.0, "bottom row selected");
        assert!(l[side / 2] < -5.0, "top row not");
    }
}
