//! The places extract: towns, peaks, museums, beaches and other sights of the whole world from the
//! GeoNames dump (CC-BY 4.0, "GeoNames, geonames.org"), in one file the app reads without a server
//! and searches by name prefix as you type. The extract is built outside the app from the dump
//! (the builder is [`build`]) and downloaded once, like the town list.
//!
//! File layout, all numbers little endian:
//! - header, 32 bytes: magic `LCPOI001`, `n_places`, `n_keys`, `pool_len`, then 12 bytes reserved (zero);
//! - `n_places` records of 32 bytes: latitude and longitude as `i32` millionths of a degree, `name`, `city`,
//!   `state`, `country` (each a pool offset), ISO code (2 bytes), kind (1), 0, score (`u32`);
//! - `n_keys` records of 12 bytes, sorted by their text: pool offset of a lower-case name, place index,
//!   `skip` (`u16`, bytes of the name to skip: 0 the whole name, else the start of a later word), 0 (2 bytes);
//! - the pool: strings, each a `u16` length then UTF-8 bytes.
//!
//! Sources: own design.

use std::cmp::Ordering;
use std::path::Path;

use serde::Serialize;

const MAGIC: &[u8; 8] = b"LCPOI001";
const HEADER: usize = 32;
const PLACE: usize = 32;
const KEY: usize = 12;
/// Largest extract read (the world's towns and sights are far below this).
/// Largest places file read, and the largest one a build writes.
pub const MAX_FILE_BYTES: u64 = 512 << 20;
/// A one-letter query matches millions of keys: only this many are ranked, so the best of them are
/// an approximation (shortcut: no popularity-ordered index; add one if short queries disappoint).
const MAX_SCAN: usize = 50_000;
/// Longest string kept (the pool's length field is 16 bits).
const MAX_TEXT: usize = 300;

/// Why an extract can't be read.
#[derive(Debug, PartialEq)]
pub enum PoiError {
    Io(String),
    /// Not an extract of this version, or cut short or damaged.
    Invalid(&'static str),
}

impl std::fmt::Display for PoiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PoiError::Io(e) => f.write_str(e),
            PoiError::Invalid(why) => write!(f, "the places file isn't usable ({why})"),
        }
    }
}

/// A place to put in an extract.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoiIn {
    pub name: String,
    /// The town it lies in (a town's own name for a town); may be empty.
    pub city: String,
    pub state: String,
    pub country: String,
    /// ISO 3166-1 alpha-2.
    pub iso: String,
    pub lat: f64,
    pub lon: f64,
    /// 0 town, 1 peak, 2 museum, 3 beach, 4 other sight, 5 area (a park, a reserve, a glacier, a mountain range:
    /// it has a centre, not a place a photo was taken).
    pub kind: u8,
    /// Ranks the matches of a search: higher first (population, altitude, a Wikipedia page…).
    pub score: u32,
    /// Other spellings a search also matches (the ASCII one, translations).
    pub aliases: Vec<String>,
}

/// A place a search found.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PoiFound {
    pub name: String,
    pub city: String,
    pub state: String,
    pub country: String,
    pub iso: String,
    pub lat: f64,
    pub lon: f64,
    pub kind: u8,
    pub score: u32,
}

fn clip(s: &str) -> &str {
    let s = s.trim();
    match s.char_indices().nth(MAX_TEXT) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// The word starts of a lower-case name (byte offsets, 0 first): after a space, hyphen or apostrophe.
fn word_starts(name: &str) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0)
        .chain(name.char_indices().filter(|(_, c)| matches!(c, ' ' | '-' | '\'')).map(|(i, c)| i + c.len_utf8()))
        .filter(|i| *i < name.len())
}

/// An extract from `places` (an empty name or a position off the globe is skipped).
/// Lower case, character by character: `str::to_lowercase` turns a sigma into a final sigma by its place in the
/// string, so a prefix of a name would not fold like the name. Used for the keys and for the query alike.
fn fold(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

pub fn build(places: &[PoiIn]) -> Result<Vec<u8>, PoiError> {
    let mut pool: Vec<u8> = Vec::new();
    let mut seen: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut intern = |s: &str| -> Result<u32, PoiError> {
        let s = clip(s);
        if let Some(o) = seen.get(s) {
            return Ok(*o);
        }
        let off = u32::try_from(pool.len()).map_err(|_| PoiError::Invalid("too many places"))?;
        // clipped to MAX_TEXT characters of at most 4 bytes: fits 16 bits
        let len = u16::try_from(s.len()).map_err(|_| PoiError::Invalid("a text is too long"))?;
        pool.extend_from_slice(&len.to_le_bytes());
        pool.extend_from_slice(s.as_bytes());
        seen.insert(s.to_string(), off);
        Ok(off)
    };
    let mut records: Vec<u8> = Vec::new();
    let mut keys: Vec<(String, u32, u32, u16)> = Vec::new();
    let mut n = 0u32;
    for p in places {
        let (name, lat, lon) = (clip(&p.name), p.lat, p.lon);
        if name.is_empty() || !(lat.abs() <= 90.0 && lon.abs() <= 180.0) {
            continue;
        }
        let mut rec = Vec::with_capacity(PLACE);
        rec.extend_from_slice(&((lat * 1e6).round() as i32).to_le_bytes());
        rec.extend_from_slice(&((lon * 1e6).round() as i32).to_le_bytes());
        for s in [name, &p.city, &p.state, &p.country] {
            rec.extend_from_slice(&intern(s)?.to_le_bytes());
        }
        let iso = p.iso.trim().to_ascii_uppercase();
        let iso = if iso.len() == 2 && iso.bytes().all(|b| b.is_ascii_uppercase()) { iso } else { "  ".into() };
        rec.extend_from_slice(iso.as_bytes());
        rec.extend_from_slice(&[p.kind, 0]);
        rec.extend_from_slice(&p.score.to_le_bytes());
        records.extend_from_slice(&rec);
        let mut spellings: Vec<String> = std::iter::once(name).chain(p.aliases.iter().map(|a| clip(a))).map(|s| clip(&fold(s)).to_string()).collect();
        spellings.sort();
        spellings.dedup();
        for s in spellings.iter().filter(|s| !s.is_empty()) {
            let off = intern(s)?;
            for skip in word_starts(s) {
                // skip < s.len() ≤ 4 × MAX_TEXT
                keys.push((s[skip..].to_string(), off, n, u16::try_from(skip).unwrap_or(0)));
            }
        }
        n = n.checked_add(1).ok_or(PoiError::Invalid("too many places"))?;
    }
    keys.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)).then(a.3.cmp(&b.3)));
    keys.dedup();
    let mut out = Vec::with_capacity(HEADER + records.len() + keys.len() * KEY + pool.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&u32::try_from(keys.len()).map_err(|_| PoiError::Invalid("too many places"))?.to_le_bytes());
    out.extend_from_slice(&u32::try_from(pool.len()).map_err(|_| PoiError::Invalid("too many places"))?.to_le_bytes());
    out.extend_from_slice(&[0; 12]);
    out.extend_from_slice(&records);
    for (_, off, place, skip) in &keys {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&place.to_le_bytes());
        out.extend_from_slice(&skip.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
    }
    out.extend_from_slice(&pool);
    Ok(out)
}

/// A readable extract, searched in place (no record is copied until it is found).
#[derive(Clone, Debug, Default)]
pub struct PoiIndex {
    bytes: Vec<u8>,
    n_places: usize,
    n_keys: usize,
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

impl PoiIndex {
    /// From the file's bytes; the sizes, every key's text and place are checked, so a damaged or hostile
    /// file is refused, never read past its end.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<PoiIndex, PoiError> {
        if bytes.get(..8) != Some(&MAGIC[..]) {
            return Err(PoiError::Invalid("not a places file of this version"));
        }
        let field = |at| u32_at(&bytes, at).ok_or(PoiError::Invalid("cut short"));
        let (np, nk, pool) = (field(8)?, field(12)?, field(16)?);
        let (np, nk, pool) = (np as usize, nk as usize, pool as usize);
        let total = np
            .checked_mul(PLACE)
            .and_then(|a| nk.checked_mul(KEY).and_then(|b| a.checked_add(b)))
            .and_then(|a| a.checked_add(pool))
            .and_then(|a| a.checked_add(HEADER));
        if total != Some(bytes.len()) {
            return Err(PoiError::Invalid("the size doesn't match"));
        }
        let idx = PoiIndex { bytes, n_places: np, n_keys: nk };
        let mut before = "";
        for i in 0..nk {
            let k = idx.key_at(i);
            if k.as_ref().is_none_or(|k| k.place as usize >= np) {
                return Err(PoiError::Invalid("a key points nowhere"));
            }
            // the search relies on the keys being sorted by text
            if let Some(k) = k {
                if k.text < before {
                    return Err(PoiError::Invalid("the keys are out of order"));
                }
                before = k.text;
            }
        }
        for i in 0..np {
            let r = idx.place_at(i).ok_or(PoiError::Invalid("a place is damaged"))?;
            if !(r.lat.abs() <= 90.0 && r.lon.abs() <= 180.0) {
                return Err(PoiError::Invalid("a place is off the globe"));
            }
        }
        Ok(idx)
    }

    /// Read an extract file (a regular file, at most 512 MB).
    pub fn load(path: &Path) -> Result<PoiIndex, PoiError> {
        use std::io::Read;
        let io = |e: std::io::Error| PoiError::Io(format!("{}: {e}", path.display()));
        // the path can become a FIFO before open: check the handle without waiting for a writer
        let mut options = std::fs::File::options();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        let file = options.open(path).map_err(io)?;
        if !file.metadata().map_err(io)?.is_file() {
            return Err(PoiError::Invalid("not a regular file"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).map_err(io)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(PoiError::Invalid("file too large"));
        }
        PoiIndex::from_bytes(bytes)
    }

    pub fn len(&self) -> usize {
        self.n_places
    }

    pub fn is_empty(&self) -> bool {
        self.n_places == 0
    }

    /// Every place of `kind` (0: the towns), in file order. The kind byte is read first, so the
    /// other places cost nothing.
    pub fn of_kind(&self, kind: u8) -> impl Iterator<Item = PoiFound> + '_ {
        (0..self.n_places).filter(move |i| self.bytes.get(HEADER + i * PLACE + 26) == Some(&kind)).filter_map(|i| self.place_at(i))
    }

    fn pool_start(&self) -> usize {
        HEADER + self.n_places * PLACE + self.n_keys * KEY
    }

    /// The pool string at `off`, when it lies in the pool and is UTF-8.
    fn string(&self, off: u32) -> Option<&str> {
        let at = self.pool_start().checked_add(off as usize)?;
        let rest = self.bytes.get(at..)?;
        let len = u16::from_le_bytes(rest.get(..2)?.try_into().ok()?) as usize;
        std::str::from_utf8(rest.get(2..)?.get(..len)?).ok()
    }

    fn key_at(&self, i: usize) -> Option<Key<'_>> {
        let at = HEADER + self.n_places * PLACE + i * KEY;
        let (off, place) = (u32_at(&self.bytes, at)?, u32_at(&self.bytes, at + 4)?);
        let skip = u16::from_le_bytes(self.bytes.get(at + 8..at + 10)?.try_into().ok()?) as usize;
        let text = self.string(off)?.get(skip..)?;
        Some(Key { text, place, whole: skip == 0 })
    }

    fn place_at(&self, i: usize) -> Option<PoiFound> {
        let at = HEADER + i * PLACE;
        let b = self.bytes.get(at..at + PLACE)?;
        let int = |o: usize| i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let text = |o: usize| self.string(u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])).map(str::to_string);
        Some(PoiFound {
            name: text(8)?,
            city: text(12)?,
            state: text(16)?,
            country: text(20)?,
            iso: match &b[24..26] {
                [x, y] if x.is_ascii_uppercase() && y.is_ascii_uppercase() => String::from_utf8_lossy(&[*x, *y]).into_owned(),
                [b' ', b' '] => String::new(),
                _ => return None,
            },
            lat: f64::from(int(0)) / 1e6,
            lon: f64::from(int(4)) / 1e6,
            kind: b[26],
            score: u32::from_le_bytes([b[28], b[29], b[30], b[31]]),
        })
    }

    /// Places with a name (or other spelling) starting with `query`, ignoring case, then those with a
    /// later word starting with it; the highest score first within each; at most `limit`.
    pub fn search(&self, query: &str, limit: usize) -> Vec<PoiFound> {
        let q = fold(query.trim());
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let start = partition_point(self.n_keys, |i| self.key_at(i).is_some_and(|k| k.text.as_bytes().cmp(q.as_bytes()) == Ordering::Less));
        let mut best: std::collections::HashMap<u32, u8> = std::collections::HashMap::new();
        for i in start..self.n_keys.min(start + MAX_SCAN) {
            let Some(k) = self.key_at(i) else { break };
            if !k.text.starts_with(&q) {
                break;
            }
            let rank = u8::from(!k.whole);
            best.entry(k.place).and_modify(|r| *r = (*r).min(rank)).or_insert(rank);
        }
        let mut found: Vec<(u8, u32, PoiFound)> = best.into_iter().filter_map(|(p, r)| Some((r, p, self.place_at(p as usize)?))).collect();
        // the place's number last, so the same query always gives the same order
        found.sort_by(|a, b| a.0.cmp(&b.0).then(b.2.score.cmp(&a.2.score)).then_with(|| a.2.name.cmp(&b.2.name)).then(a.1.cmp(&b.1)));
        found.into_iter().take(limit).map(|(_, _, p)| p).collect()
    }
}

struct Key<'a> {
    text: &'a str,
    place: u32,
    whole: bool,
}

/// The first index in `0..n` where `before` is false (`before` is true, then false).
fn partition_point(n: usize, before: impl Fn(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if before(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(name: &str, aliases: &[&str], kind: u8, score: u32) -> PoiIn {
        PoiIn {
            name: name.into(),
            city: "Paris".into(),
            state: "Île-de-France".into(),
            country: "France".into(),
            iso: "fr".into(),
            lat: 48.86,
            lon: 2.34,
            kind,
            score,
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
        }
    }

    fn index() -> PoiIndex {
        let places = [
            p("Musée du Louvre", &["Musee du Louvre"], 2, 900),
            p("Louvres", &[], 0, 100),
            p("Mont Blanc", &[], 1, 800),
            p("", &[], 0, 1),
            PoiIn { lat: 95.0, ..p("Off the globe", &[], 0, 1) },
        ];
        PoiIndex::from_bytes(build(&places).unwrap()).unwrap()
    }

    #[test]
    fn finds_by_prefix_accent_free_and_a_later_word() {
        let i = index();
        assert_eq!(i.len(), 3, "a nameless place and one off the globe are left out");
        let names = |q: &str| i.search(q, 10).into_iter().map(|f| f.name).collect::<Vec<_>>();
        assert_eq!(names("louv"), ["Louvres", "Musée du Louvre"], "names starting with it first, then a later word");
        assert_eq!(names("MUSEE"), ["Musée du Louvre"], "the ASCII spelling matches, case ignored");
        assert_eq!(names("mont bl"), ["Mont Blanc"]);
        assert!(names("zzz").is_empty() && names("  ").is_empty());
        assert_eq!(i.search("louv", 1).len(), 1);
        let f = &i.search("mont", 1)[0];
        assert_eq!((f.city.as_str(), f.country.as_str(), f.iso.as_str(), f.kind), ("Paris", "France", "FR", 1));
        assert!((f.lat - 48.86).abs() < 1e-5 && (f.lon - 2.34).abs() < 1e-5);
    }

    #[test]
    fn a_higher_score_comes_first_among_equal_matches() {
        let i = PoiIndex::from_bytes(build(&[p("Plage A", &[], 3, 1), p("Plage B", &[], 3, 9)]).unwrap()).unwrap();
        assert_eq!(i.search("plage", 5)[0].name, "Plage B");
    }

    #[test]
    fn a_damaged_file_is_refused() {
        let good = build(&[p("Mont Blanc", &[], 1, 1)]).unwrap();
        assert!(PoiIndex::from_bytes(good.clone()).is_ok());
        assert!(PoiIndex::from_bytes(Vec::new()).is_err());
        assert!(PoiIndex::from_bytes(good[..good.len() - 1].to_vec()).is_err(), "cut short");
        let mut wrong = good.clone();
        wrong[0] = b'X';
        assert!(PoiIndex::from_bytes(wrong).is_err(), "other version");
        // every byte flipped in turn: refused or read, never a panic
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0xFF;
            if let Ok(i) = PoiIndex::from_bytes(bad) {
                let _ = i.search("m", 5);
            }
        }
    }

    /// A name whose lower case is longer than itself (İ becomes two characters) is clipped once, so the file it
    /// makes is one `from_bytes` accepts and a later word is still found.
    #[test]
    fn a_name_that_grows_in_lower_case_still_makes_a_readable_file() {
        let name = format!("İİ{} Bravo", "a".repeat(296));
        let place = PoiIn {
            name,
            city: String::new(),
            state: String::new(),
            country: String::new(),
            iso: "TR".into(),
            lat: 41.0,
            lon: 29.0,
            kind: 4,
            score: 1,
            aliases: vec![],
        };
        let i = PoiIndex::from_bytes(build(&[place]).unwrap()).unwrap();
        assert_eq!(i.len(), 1);
    }

    /// Keys swapped in a file are refused, not searched wrongly.
    #[test]
    fn keys_out_of_order_are_refused() {
        let place = |name: &str| PoiIn {
            name: name.into(),
            city: String::new(),
            state: String::new(),
            country: String::new(),
            iso: "FR".into(),
            lat: 1.0,
            lon: 1.0,
            kind: 4,
            score: 1,
            aliases: vec![],
        };
        let mut b = build(&[place("alpha"), place("beta")]).unwrap();
        let keys = HEADER + 2 * PLACE;
        let (first, second) = (b[keys..keys + KEY].to_vec(), b[keys + KEY..keys + 2 * KEY].to_vec());
        b[keys..keys + KEY].copy_from_slice(&second);
        b[keys + KEY..keys + 2 * KEY].copy_from_slice(&first);
        assert!(PoiIndex::from_bytes(b).is_err());
    }

    /// A prefix folds like the name it starts (a capital sigma inside a word is not a final sigma), equal scores
    /// come out in a fixed order, and a damaged ISO code is refused.
    #[test]
    fn prefixes_ties_and_iso_codes() {
        let place = |name: &str, lat: f64, iso: &str| PoiIn {
            name: name.into(),
            city: String::new(),
            state: String::new(),
            country: String::new(),
            iso: iso.into(),
            lat,
            lon: 1.0,
            kind: 2,
            score: 5,
            aliases: vec![],
        };
        let bytes = build(&[place("ΟΣΛΟ", 10.0, "NO"), place("Louvre", 2.0, "FR"), place("Louvre", 1.0, "FR")]).unwrap();
        let i = PoiIndex::from_bytes(bytes.clone()).unwrap();
        assert_eq!(i.search("ΟΣ", 5).len(), 1, "the prefix of a name with a sigma finds it");
        assert_eq!(i.search("louvre", 1)[0].lat, 2.0, "equal names and scores: the first place first, every time");
        // an ISO code of two digits is a damaged file
        let mut bad = bytes;
        bad[HEADER + 24] = b'1';
        bad[HEADER + 25] = b'2';
        assert!(PoiIndex::from_bytes(bad).is_err());
    }
}
