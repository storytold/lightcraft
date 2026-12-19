//! Decoding the text of a profile's colour table (`crs:Table_<id>` in a profile XMP file).
//!
//! The layout, worked out from test profiles built from our own synthetic tables:
//!
//! 1. Base-85 text, 5 characters → 4 bytes, alphabet [`ALPHABET`]. In a group the first character is
//!    the least significant digit; the 32-bit value is written little-endian. A last short group of
//!    `k` characters (2–4) gives `k − 1` bytes. Whitespace is skipped.
//! 2. A `u32` (LE) uncompressed length, then a zlib stream of exactly that many bytes.
//! 3. A header of four `u32`: `1, 1, 3, N` (`N` grid points per axis), then `N³` entries of three
//!    `u16` (R, G, B), red index slowest and blue fastest. Each stored value is the output minus the
//!    identity value of its grid point (`round(i · 65535 / (N − 1))` for the channel's own index),
//!    modulo 2¹⁶.
//! 4. 28 bytes: `u32` primaries, `u32` transfer curve, `u32` gamut handling, `f64` least and
//!    `f64` greatest Amount (fractions: 0 and 2 are an Amount of 0–200 %).

use super::{ColorTable, Gamut, TablePrimaries, TableTransfer};
use crate::lut::Lut3d;

/// The base-85 alphabet, digit 0 first.
pub const ALPHABET: &[u8; 85] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?`'|()[]{}@%$#";

/// Grid sizes accepted (points per axis).
pub const GRID: std::ops::RangeInclusive<usize> = 2..=64;

/// Bytes of the part after the grid: three `u32` and two `f64`.
const TAIL: usize = 28;
/// Bytes of the header: four `u32`.
const HEADER: usize = 16;
/// The most uncompressed bytes a table of the largest grid can need.
const MAX_BYTES: usize = HEADER + 64 * 64 * 64 * 6 + TAIL;

fn digit(c: u8) -> Option<u64> {
    ALPHABET.iter().position(|&a| a == c).map(|i| i as u64)
}

/// The bytes of base-85 text `text` (whitespace skipped).
pub fn base85(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 5 * 4 + 4);
    let mut group = [0u64; 5];
    let mut k = 0usize;
    for (at, c) in text.char_indices() {
        if c.is_whitespace() {
            continue;
        }
        let d = u8::try_from(c).ok().and_then(digit).ok_or_else(|| format!("character {c:?} at {at} is not part of its encoding"))?;
        if let Some(slot) = group.get_mut(k) {
            *slot = d;
        }
        k += 1;
        if k == 5 {
            let v = value(&group);
            let v = u32::try_from(v).map_err(|_| format!("group ending at {at} is out of range"))?;
            out.extend_from_slice(&v.to_le_bytes());
            group = [0; 5];
            k = 0;
        }
    }
    match k {
        0 => {}
        1 => return Err("it ends with a single character, which makes no byte".into()),
        _ => {
            let v = value(group.get(..k).unwrap_or(&[]));
            out.extend(v.to_le_bytes().iter().take(k - 1));
        }
    }
    Ok(out)
}

fn value(digits: &[u64]) -> u64 {
    digits.iter().rev().fold(0u64, |acc, &d| acc.saturating_mul(85).saturating_add(d))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

fn f64_at(b: &[u8], at: usize) -> Option<f64> {
    let s: [u8; 8] = b.get(at..at.checked_add(8)?)?.try_into().ok()?;
    Some(f64::from_le_bytes(s))
}

/// The identity value of grid index `i` of `n` (16-bit).
pub fn identity(i: usize, n: usize) -> u16 {
    let d = n.saturating_sub(1).max(1) as f64;
    (i as f64 * 65535.0 / d).round().clamp(0.0, 65535.0) as u16
}

/// Read a colour table from its text (the value of `crs:Table_<id>`): its facts (grid, space, curve, gamut rule,
/// Amount range) are read and its layout checked (stated length, header, the data ending where its grid says, the
/// tail) without decoding its values. The [`ColorTable`] keeps its text; its values are decoded by the first render
/// that needs them ([`ColorTable::lut`]) into the shared, bounded cache, so a library with many profiles decodes
/// only those in use.
pub fn decode(text: &str) -> Result<ColorTable, String> {
    let (data, n) = unpack(text)?;
    facts(text, &data, n)
}

/// The table's text as its uncompressed bytes, checked for its stated length, header and size; and its grid.
fn unpack(text: &str) -> Result<(Vec<u8>, usize), String> {
    let bytes = base85(text)?;
    let len = u32_at(&bytes, 0).ok_or("it is too short to hold its length")? as usize;
    if len > MAX_BYTES {
        return Err(format!("its stated size ({len} bytes) is larger than any table"));
    }
    let data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes.get(4..).unwrap_or(&[]), MAX_BYTES)
        .map_err(|e| format!("its compressed data is damaged ({:?})", e.status))?;
    if data.len() != len {
        return Err(format!("it holds {} bytes where it says {len}", data.len()));
    }
    let header: Vec<u32> = (0..4).filter_map(|i| u32_at(&data, i * 4)).collect();
    let [a, b, c, n] = header[..] else { return Err("it is too short to hold its header".into()) };
    if (a, b, c) != (1, 1, 3) {
        return Err(format!("its header ({a}, {b}, {c}) is of a kind LightCraft doesn't know"));
    }
    let n = n as usize;
    if !GRID.contains(&n) {
        return Err(format!("its grid of {n} points per axis is outside {}–{}", GRID.start(), GRID.end()));
    }
    let need = HEADER + n * n * n * 6 + TAIL;
    if data.len() < need {
        return Err(format!("it ends early: {} bytes for a grid of {n} needing {need}", data.len()));
    }
    Ok((data, n))
}

/// The facts in the tail of a table's bytes (`data`, of a grid of `n`, from [`unpack`]).
fn facts(text: &str, data: &[u8], n: usize) -> Result<ColorTable, String> {
    let tail_at = HEADER + n * n * n * 6;
    let field = |i: usize| u32_at(data, tail_at + i * 4).unwrap_or(u32::MAX);
    let primaries = TablePrimaries::from_code(field(0)).ok_or_else(|| format!("its colour space ({}) is one LightCraft doesn't know", field(0)))?;
    let transfer = TableTransfer::from_code(field(1)).ok_or_else(|| format!("its tone curve ({}) is one LightCraft doesn't know", field(1)))?;
    let gamut = Gamut::from_code(field(2)).ok_or_else(|| format!("its gamut handling ({}) is one LightCraft doesn't know", field(2)))?;
    let (lo, hi) = (f64_at(data, tail_at + 12).unwrap_or(f64::NAN), f64_at(data, tail_at + 20).unwrap_or(f64::NAN));
    if !(lo.is_finite() && hi.is_finite() && 0.0 <= lo && lo <= hi) {
        return Err(format!("its Amount range ({lo} to {hi}) isn't a range"));
    }
    Ok(ColorTable::from_parts(text, n, primaries, transfer, gamut, [lo, hi]))
}

/// The table's values (encoded → encoded in its space; red fastest, domain 0–1).
pub(crate) fn decode_values(text: &str) -> Result<Lut3d, String> {
    let (data, n) = unpack(text)?;
    let count = n * n * n;
    let ids: Vec<u16> = (0..n).map(|i| identity(i, n)).collect();
    // `Lut3d` keeps red fastest; the file keeps blue fastest
    let mut lut = vec![[0f32; 3]; count];
    for r in 0..n {
        for g in 0..n {
            for bl in 0..n {
                let k = (r * n + g) * n + bl;
                let at = HEADER + k * 6;
                let ch = |i: usize| {
                    let s: Option<[u8; 2]> = data.get(at + i * 2..at + i * 2 + 2).and_then(|s| s.try_into().ok());
                    s.map_or(0, u16::from_le_bytes)
                };
                let (Some(&ir), Some(&ig), Some(&ib)) = (ids.get(r), ids.get(g), ids.get(bl)) else { continue };
                let base = [ir, ig, ib];
                let v: [f32; 3] = std::array::from_fn(|i| f32::from(ch(i).wrapping_add(base[i])) / 65535.0);
                if let Some(slot) = lut.get_mut(r + n * (g + n * bl)) {
                    *slot = v;
                }
            }
        }
    }
    Ok(Lut3d { size: n, data: lut, domain_min: [0.0; 3], domain_max: [1.0; 3], title: None })
}

/// Encoding, the inverse of [`decode`]: what tests here and in other crates build their tables with.
pub mod encode {
    use super::{ALPHABET, identity};

    /// Base-85 text of `bytes`.
    pub fn base85(bytes: &[u8]) -> String {
        let mut s = String::new();
        for chunk in bytes.chunks(4) {
            let mut b = [0u8; 4];
            for (d, c) in b.iter_mut().zip(chunk) {
                *d = *c;
            }
            let mut v = u32::from_le_bytes(b) as usize;
            for _ in 0..=chunk.len() {
                s.extend(ALPHABET.get(v % 85).map(|&c| c as char));
                v /= 85;
            }
        }
        s
    }

    /// The text of a table of `n` points per axis whose output at encoded `(r, g, b)` is `f`.
    pub fn table(n: usize, f: impl Fn([f64; 3]) -> [f64; 3], tail: (u32, u32, u32, f64, f64)) -> String {
        let mut raw = Vec::new();
        for v in [1u32, 1, 3, n as u32] {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        let d = n.saturating_sub(1).max(1) as f64;
        for r in 0..n {
            for g in 0..n {
                for b in 0..n {
                    let out = f([r as f64 / d, g as f64 / d, b as f64 / d]);
                    for (c, i) in out.iter().zip([r, g, b]) {
                        let o = (c.clamp(0.0, 1.0) * 65535.0).round() as u16;
                        raw.extend_from_slice(&o.wrapping_sub(identity(i, n)).to_le_bytes());
                    }
                }
            }
        }
        for v in [tail.0, tail.1, tail.2] {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        raw.extend_from_slice(&tail.3.to_le_bytes());
        raw.extend_from_slice(&tail.4.to_le_bytes());
        packed(&raw, raw.len() as u32)
    }

    /// Base-85 text of `raw` compressed, after a stated length `len`.
    pub fn packed(raw: &[u8], len: u32) -> String {
        let mut bytes = len.to_le_bytes().to_vec();
        bytes.extend(miniz_oxide::deflate::compress_to_vec_zlib(raw, 6));
        base85(&bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::encode::{base85 as enc85, packed, table};
    use super::*;

    const SRGB: (u32, u32, u32, f64, f64) = (0, 1, 0, 0.0, 2.0);

    #[test]
    fn the_alphabet_has_85_distinct_characters() {
        let mut seen = std::collections::HashSet::new();
        assert!(ALPHABET.iter().all(|c| seen.insert(*c) && c.is_ascii_graphic()));
        assert_eq!((ALPHABET[0], ALPHABET[10], ALPHABET[36], ALPHABET[84]), (b'0', b'a', b'A', b'#'));
    }

    #[test]
    fn base85_digits_are_least_significant_first_and_little_endian() {
        // value 1 → "10000" (first character the units), bytes 01 00 00 00
        assert_eq!(base85("10000").unwrap(), vec![1, 0, 0, 0]);
        assert_eq!(base85("01000").unwrap(), 85u32.to_le_bytes().to_vec());
        assert_eq!(base85("#####").unwrap_err(), "group ending at 4 is out of range");
        // short groups: k characters → k − 1 bytes
        for len in 0..12usize {
            let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 200) as u8).collect();
            let text = enc85(&bytes);
            assert_eq!(base85(&text).unwrap(), bytes, "{len}");
            // whitespace anywhere is skipped
            let spaced: String = text.chars().flat_map(|c| [c, '\n', ' ']).collect();
            assert_eq!(base85(&spaced).unwrap(), bytes, "{len}");
        }
        assert!(base85("1").unwrap_err().contains("single character"));
        assert!(base85("12\"45").unwrap_err().contains("'\"'"));
        assert!(base85("12é45").is_err());
    }

    #[test]
    fn identity_tables_round_trip_at_every_grid() {
        for n in [2, 17, 32] {
            let t = decode(&table(n, |c| c, SRGB)).unwrap();
            assert_eq!(t.lut().unwrap().size, n);
            assert_eq!(t.lut().unwrap().data.len(), n * n * n);
            for (i, v) in t.lut().unwrap().data.iter().enumerate() {
                let (r, g, b) = (i % n, i / n % n, i / (n * n));
                let want = [r, g, b].map(|k| f32::from(identity(k, n)) / 65535.0);
                assert_eq!(*v, want, "n {n} at {i}");
            }
            assert_eq!((t.primaries, t.transfer, t.gamut, t.amount), (TablePrimaries::Srgb, TableTransfer::Srgb, Gamut::Clip, [0.0, 2.0]));
        }
    }

    #[test]
    fn stored_values_are_deltas_from_the_identity_and_the_grid_order_is_blue_fastest() {
        let n = 17;
        let f = |c: [f64; 3]| [c[1], c[0], 0.5 * c[2]];
        let t = decode(&table(n, f, SRGB)).unwrap();
        let lut = t.lut().unwrap();
        let d = n.saturating_sub(1).max(1) as f64;
        for r in 0..n {
            for g in 0..n {
                for b in 0..n {
                    let want = f([r as f64 / d, g as f64 / d, b as f64 / d]);
                    let got = lut.data[r + n * (g + n * b)];
                    for k in 0..3 {
                        assert!((got[k] as f64 - want[k]).abs() < 7.7e-6, "{r} {g} {b}: {got:?} {want:?}");
                    }
                }
            }
        }
        // by hand: N = 2, every stored value 0 is the identity, and a delta wraps modulo 2^16
        let mut raw: Vec<u8> = [1u32, 1, 3, 2].iter().flat_map(|v| v.to_le_bytes()).collect();
        for k in 0..8 {
            // entry 7 is (r, g, b) = (1, 1, 1): store red as 1 - 65535 = 2 (mod 2^16) → output 1
            let red: u16 = if k == 7 { 2 } else { 0 };
            raw.extend(red.to_le_bytes());
            raw.extend([0u8; 4]);
        }
        raw.extend([0u32, 1, 0].iter().flat_map(|v| v.to_le_bytes()));
        raw.extend(0f64.to_le_bytes());
        raw.extend(2f64.to_le_bytes());
        let t = decode(&packed(&raw, raw.len() as u32)).unwrap();
        assert_eq!(t.lut().unwrap().data[1], [1.0, 0.0, 0.0], "r=1 g=0 b=0 (red fastest in the LUT)");
        assert_eq!(t.lut().unwrap().data[4], [0.0, 0.0, 1.0], "r=0 g=0 b=1");
        assert_eq!(t.lut().unwrap().data[7], [1.0 / 65535.0, 1.0, 1.0], "the wrapped delta");
    }

    #[test]
    fn each_tail_field_is_read() {
        let cases = [
            ((1, 3, 0, 0.0, 2.0), TablePrimaries::AdobeRgb1998, TableTransfer::Gamma22, Gamut::Clip),
            ((2, 2, 1, 0.5, 1.5), TablePrimaries::ProPhoto, TableTransfer::Gamma18, Gamut::Extend),
            ((3, 1, 0, 1.0, 1.0), TablePrimaries::DisplayP3, TableTransfer::Srgb, Gamut::Clip),
            ((4, 4, 1, 0.0, 2.0), TablePrimaries::Rec2020, TableTransfer::Rec2020, Gamut::Extend),
        ];
        for (tail, p, tr, g) in cases {
            let t = decode(&table(2, |c| c, tail)).unwrap();
            assert_eq!((t.primaries, t.transfer, t.gamut, t.amount), (p, tr, g, [tail.3, tail.4]), "{tail:?}");
        }
        for (tail, word) in [
            ((5, 1, 0, 0.0, 2.0), "colour space (5)"),
            ((0, 0, 0, 0.0, 2.0), "tone curve (0)"),
            ((0, 5, 0, 0.0, 2.0), "tone curve (5)"),
            ((0, 1, 2, 0.0, 2.0), "gamut handling (2)"),
            ((0, 1, 0, 1.5, 1.0), "Amount range"),
            ((0, 1, 0, f64::NAN, 1.0), "Amount range"),
            ((0, 1, 0, -1.0, 1.0), "Amount range"),
        ] {
            let e = decode(&table(2, |c| c, tail)).unwrap_err();
            assert!(e.contains(word), "{tail:?}: {e}");
        }
    }

    fn raw_table(n: u32, header: [u32; 3]) -> Vec<u8> {
        let mut raw: Vec<u8> = [header[0], header[1], header[2], n].iter().flat_map(|v| v.to_le_bytes()).collect();
        raw.resize(raw.len() + (n as usize).pow(3) * 6, 0);
        raw.extend([0u32, 1, 0].iter().flat_map(|v| v.to_le_bytes()));
        raw.extend(0f64.to_le_bytes());
        raw.extend(2f64.to_le_bytes());
        raw
    }

    #[test]
    fn bad_headers_lengths_and_data_are_errors() {
        let ok = raw_table(3, [1, 1, 3]);
        assert!(decode(&packed(&ok, ok.len() as u32)).is_ok());
        for (n, h, word) in
            [(1, [1, 1, 3], "grid of 1"), (65, [1, 1, 3], "larger than any table"), (3, [2, 1, 3], "header (2, 1, 3)"), (3, [1, 1, 4], "header")]
        {
            let raw = raw_table(n, h);
            let e = decode(&packed(&raw, raw.len() as u32)).unwrap_err();
            assert!(e.contains(word), "{n} {h:?}: {e}");
        }
        // the stated length doesn't match
        let e = decode(&packed(&ok, ok.len() as u32 + 1)).unwrap_err();
        assert!(e.contains("where it says"), "{e}");
        assert!(decode(&packed(&ok, u32::MAX)).unwrap_err().contains("larger than any table"));
        // a grid past 64 whose size alone would pass: the header check refuses it
        let mut big = raw_table(2, [1, 1, 3]);
        big[12..16].copy_from_slice(&100u32.to_le_bytes());
        assert!(decode(&packed(&big, big.len() as u32)).unwrap_err().contains("grid of 100"));
        // truncated: the grid or the tail cut short
        for cut in [10, 20, ok.len() - 1] {
            let e = decode(&packed(&ok[..cut], cut as u32)).unwrap_err();
            assert!(e.contains("too short") || e.contains("ends early"), "{cut}: {e}");
        }
        // the text cut short, damaged, or nothing at all
        let text = packed(&ok, ok.len() as u32);
        for t in [&text[..text.len() / 2], &text[..7], "", "00000"] {
            assert!(decode(t).is_err(), "{t:?}");
        }
        let mut bytes = (ok.len() as u32).to_le_bytes().to_vec();
        bytes.extend(miniz_oxide::deflate::compress_to_vec_zlib(&ok, 6));
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0x5a;
        bytes[mid + 1] ^= 0xa5;
        assert!(decode(&enc85(&bytes)).is_err());
        // characters outside the alphabet
        let e = decode(&format!("{}~", &text[..10])).unwrap_err();
        assert!(e.contains("'~'"), "{e}");
    }
}
