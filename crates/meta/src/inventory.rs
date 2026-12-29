//! What the metadata blocks of a file hold, field by field and by the names those blocks use.
//!
//! [`crate::extract`] reads the fields LightCraft has a place for. A file can hold others (any XMP property, a maker
//! note, an IPTC dataset, a comment), and an export that copies it byte for byte passes all of them on. Export asks
//! here before such a copy under a metadata setting that leaves something out.

use crate::{heif, xmp::XmpValue};
use craft_tiff::{Ifd, ParseOptions, Tiff, Value, tags as t};
use std::collections::{BTreeMap, BTreeSet};

/// One field a file's metadata holds.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    /// An Exif or TIFF tag, from any directory but a GPS one.
    Exif(u16),
    /// A tag of a GPS directory.
    Gps(u16),
    /// The program or firmware that wrote the file: the Exif `Software` tag or `xmp:CreatorTool`.
    Software(String),
    /// An XMP property, `prefix:name`, or a field of a structure in one, `prefix:name/prefix:field`.
    Xmp(String),
    /// An IPTC-IIM dataset: record and number.
    Iptc(u8, u8),
    /// A Photoshop image resource that isn't one of the blocks above.
    Resource(u16),
    /// Any other block, described in words: a JPEG comment, a PNG text chunk.
    Block(String),
}

impl Field {
    /// Whether this is an IPTC dataset that names a place: the content location (code, name), city, sublocation,
    /// province or state, and country (code, name).
    pub fn is_iptc_place(&self) -> bool {
        matches!(self, Self::Iptc(2, 26 | 27 | 90 | 92 | 95 | 100 | 101))
    }
}

impl std::fmt::Display for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exif(t::MAKE) => f.write_str("the camera maker (Exif Make)"),
            Self::Exif(t::MODEL) => f.write_str("the camera model (Exif Model)"),
            Self::Exif(tag) => write!(f, "Exif tag {tag}"),
            Self::Gps(_) => f.write_str("a GPS position"),
            Self::Software(name) => write!(f, "the program that wrote it ({name})"),
            Self::Xmp(name) => write!(f, "XMP {name}"),
            Self::Iptc(record, dataset) => write!(f, "IPTC {record}:{dataset:02}"),
            Self::Resource(id) => write!(f, "Photoshop image resource {id}"),
            Self::Block(name) => f.write_str(name),
        }
    }
}

/// What [`inventory`] found in a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inventory {
    pub fields: BTreeSet<Field>,
    /// Why the file may hold more than `fields`; `None` when every block was read.
    pub unread: Option<&'static str>,
}

/// Every metadata field of a JPEG, PNG, WebP, TIFF, PSD/PSB, HEIF/AVIF or JPEG XL file, without decoding the picture.
/// What only describes how the picture is stored (a JFIF header, an ICC profile) is left out, and so is a text with
/// nothing in it. The fields of a JPEG thumbnail count as the file's own. Any other kind of file, and one that can't be read to its end, says so in [`Inventory::unread`].
pub fn inventory(bytes: &[u8]) -> Inventory {
    let mut found = Found::default();
    let fields = &mut found;
    let read = if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg(bytes, fields)
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(bytes, fields)
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        webp(bytes, fields)
    } else if bytes.starts_with(b"8BPS") {
        psd(bytes, fields)
    } else if heif::is_heif(bytes) {
        heif_items(bytes, fields)
    } else if bytes.starts_with(&[0xff, 0x0a]) {
        Ok(()) // a bare JPEG XL codestream has no metadata
    } else if bytes.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n") {
        jxl(bytes, fields)
    } else if Tiff::sniff(bytes).is_some() {
        tiff(bytes, fields)
    } else {
        Err("this kind of file can't be checked")
    };
    Inventory { fields: found.fields, unread: read.err() }
}

/// The fields collected so far.
#[derive(Default)]
struct Found {
    fields: BTreeSet<Field>,
    /// How many thumbnails the reader is inside of.
    depth: u8,
}

impl Found {
    fn insert(&mut self, field: Field) {
        self.fields.insert(field);
    }
}

/// `Err` says why there may be more than the fields collected so far.
type Read = Result<(), &'static str>;

const TRUNCATED: &str = "the file is damaged or incomplete";
const BAD_EXIF: &str = "its Exif can't be read in full";
const BAD_XMP: &str = "its XMP can't be read in full";
const BAD_IPTC: &str = "its IPTC data can't be read in full";
const BAD_RESOURCES: &str = "its Photoshop image resources can't be read in full";
const BAD_THUMBNAIL: &str = "a thumbnail in it can't be read in full";

/// `len` bytes at `at`, and the position after them.
fn take(b: &[u8], at: usize, len: usize) -> Result<(&[u8], usize), &'static str> {
    let end = at.checked_add(len).ok_or(TRUNCATED)?;
    Ok((b.get(at..end).ok_or(TRUNCATED)?, end))
}

fn number(big_endian: &[u8]) -> usize {
    big_endian.iter().fold(0, |n, &b| n << 8 | usize::from(b))
}

fn jpeg(b: &[u8], out: &mut Found) -> Read {
    let mut at = 2;
    loop {
        // a marker: 0xFF, any number of fill bytes, the code
        if b.get(at) != Some(&0xff) {
            return Err(TRUNCATED);
        }
        while b.get(at) == Some(&0xff) {
            at = at.saturating_add(1);
        }
        let (code, after) = take(b, at, 1)?;
        let marker = code.first().copied().unwrap_or_default();
        at = after;
        match marker {
            0xd9 if b.get(at..).is_some_and(|rest| rest.iter().all(|&b| b == 0)) => return Ok(()),
            0xd9 => return Err("other data follows the picture"),
            0x01 | 0xd0..=0xd8 => continue,
            _ => {}
        }
        let (len, body) = take(b, at, 2)?;
        let (payload, end) = take(b, body, number(len).checked_sub(2).ok_or(TRUNCATED)?)?;
        jpeg_segment(marker, payload, out)?;
        at = end;
        if marker == 0xda {
            // the coded picture runs to the next marker; a stuffed 0xFF is followed by 0x00, a restart by 0xD0..=0xD7
            let rest = b.get(at..).unwrap_or_default();
            let next = rest.windows(2).position(|w| matches!(w, [0xff, code] if !matches!(code, 0 | 0xd0..=0xd7)));
            at = at.saturating_add(next.ok_or(TRUNCATED)?);
        }
    }
}

/// A JPEG kept as a thumbnail, with metadata blocks of its own.
fn thumbnail(b: &[u8], out: &mut Found) -> Read {
    const DEEPEST: u8 = 2;
    if !b.starts_with(&[0xff, 0xd8]) || out.depth == DEEPEST {
        return Err(BAD_THUMBNAIL);
    }
    out.depth = out.depth.saturating_add(1);
    let read = jpeg(b, out);
    out.depth = out.depth.saturating_sub(1);
    read.map_err(|_| BAD_THUMBNAIL)
}

fn jpeg_segment(marker: u8, payload: &[u8], out: &mut Found) -> Read {
    let known = |sig: &[u8]| payload.strip_prefix(sig);
    match marker {
        0xe0 if known(b"JFIF\0").is_some() => {}
        0xe0 if known(b"JFXX\0").is_some() => match known(b"JFXX\0") {
            Some([0x10, jpeg @ ..]) => return thumbnail(jpeg, out),
            Some([0x11 | 0x13, ..]) => {} // pixels
            _ => return Err(BAD_THUMBNAIL),
        },
        0xe2 if known(b"ICC_PROFILE\0").is_some() => {}
        0xee if known(b"Adobe").is_some() => {}
        0xe1 => {
            if let Some(packet) = known(b"http://ns.adobe.com/xap/1.0/\0") {
                return xmp(packet, out);
            }
            if payload.starts_with(b"Exif\0") {
                return tiff(crate::strip_exif_header(payload), out);
            }
            let name = if known(b"http://ns.adobe.com/xmp/extension/\0").is_some() { "extended XMP" } else { "a JPEG APP1 block" };
            out.insert(Field::Block(name.into()));
        }
        0xed if known(b"Adobe_CM\0").is_some() => {} // the colour mode of a thumbnail Photoshop made
        0xed if known(b"Photoshop 3.0\0").is_some() => return resources(known(b"Photoshop 3.0\0").unwrap_or_default(), out),
        0xe0..=0xef => {
            out.insert(Field::Block(format!("a JPEG APP{} block", marker & 0x0f)));
        }
        0xfe => {
            out.insert(Field::Block("a JPEG comment".into()));
        }
        _ => {}
    }
    Ok(())
}

fn png(b: &[u8], out: &mut Found) -> Read {
    const PICTURE: [&[u8]; 19] = [
        b"IHDR", b"PLTE", b"IDAT", b"tRNS", b"cHRM", b"gAMA", b"iCCP", b"sBIT", b"sRGB", b"cICP", b"mDCV", b"cLLI", b"bKGD", b"hIST", b"pHYs",
        b"sPLT", b"acTL", b"fcTL", b"fdAT",
    ];
    let mut at = 8;
    loop {
        let (len, kind_at) = take(b, at, 4)?;
        let (kind, data_at) = take(b, kind_at, 4)?;
        let (data, crc_at) = take(b, data_at, number(len))?;
        (_, at) = take(b, crc_at, 4)?;
        match kind {
            b"IEND" if at == b.len() => return Ok(()),
            b"IEND" => return Err("other data follows the picture"),
            b"eXIf" => tiff(crate::strip_exif_header(data), out)?,
            // keyword, then "not compressed" and the method, then language and translated keyword, each ending in NUL
            b"iTXt" if data.starts_with(b"XML:com.adobe.xmp\0\0") => {
                let text = data.get(20..).unwrap_or_default().splitn(3, |&c| c == 0).nth(2);
                xmp(text.ok_or(BAD_XMP)?, out)?;
            }
            b"tEXt" | b"zTXt" | b"iTXt" => {
                let keyword = data.split(|&c| c == 0).next().unwrap_or_default();
                out.insert(Field::Block(format!("the PNG text \"{}\"", String::from_utf8_lossy(keyword))));
            }
            kind if PICTURE.contains(&kind) => {}
            kind => {
                out.insert(Field::Block(format!("the PNG chunk {}", String::from_utf8_lossy(kind))));
            }
        }
    }
}

fn webp(b: &[u8], out: &mut Found) -> Read {
    const PICTURE: [&[u8]; 7] = [b"VP8 ", b"VP8L", b"VP8X", b"ALPH", b"ANIM", b"ANMF", b"ICCP"];
    let little = |b: &[u8]| b.iter().rev().fold(0usize, |n, &b| n << 8 | usize::from(b));
    if little(take(b, 4, 4)?.0).checked_add(8) != Some(b.len()) {
        return Err(TRUNCATED);
    }
    let mut at = 12;
    while at < b.len() {
        let (kind, len_at) = take(b, at, 4)?;
        let (len, data_at) = take(b, len_at, 4)?;
        let (data, end) = take(b, data_at, little(len))?;
        at = end.saturating_add(end & 1); // chunks start at even positions
        match kind {
            b"EXIF" => tiff(crate::strip_exif_header(data), out)?,
            b"XMP " => xmp(data, out)?,
            kind if PICTURE.contains(&kind) => {}
            kind => {
                out.insert(Field::Block(format!("the WebP chunk {}", String::from_utf8_lossy(kind))));
            }
        }
    }
    Ok(())
}

/// The boxes of a JPEG XL container.
fn jxl(b: &[u8], out: &mut Found) -> Read {
    let mut at = 0;
    while at < b.len() {
        let (short, kind_at) = take(b, at, 4)?;
        let (kind, mut body) = take(b, kind_at, 4)?;
        let end = match number(short) {
            0 => b.len(),
            1 => {
                let (long, after) = take(b, body, 8)?;
                body = after;
                at.checked_add(number(long)).ok_or(TRUNCATED)?
            }
            n => at.checked_add(n).ok_or(TRUNCATED)?,
        };
        let data = b.get(body..end).ok_or(TRUNCATED)?;
        at = end;
        match kind {
            b"JXL " | b"ftyp" | b"jxlc" | b"jxlp" | b"jxll" | b"jxli" => {}
            b"Exif" => {
                let (skip, after) = take(data, 0, 4)?;
                let at = after.checked_add(number(skip)).ok_or(BAD_EXIF)?;
                tiff(crate::strip_exif_header(data.get(at..).ok_or(BAD_EXIF)?), out)?;
            }
            b"xml " => xmp(data, out)?,
            b"brob" => return Err("its metadata is compressed"),
            kind => {
                out.insert(Field::Block(format!("the JPEG XL box {}", String::from_utf8_lossy(kind))));
            }
        }
    }
    Ok(())
}

fn heif_items(bytes: &[u8], out: &mut Found) -> Read {
    use craft_heif::items::{Kind, exif_tiff, scan};
    const BAD_ITEMS: &str = "its metadata items can't be read in full";
    let items = scan(bytes).map_err(|_| BAD_ITEMS)?;
    let complete = items.complete();
    for item in items {
        let data = item.data.map_err(|_| BAD_ITEMS)?;
        match item.kind {
            _ if data.is_empty() => {}
            Kind::Exif => tiff(exif_tiff(&data).ok_or(BAD_EXIF)?, out)?,
            Kind::Xmp => xmp(&data, out)?,
            _ => return Err(BAD_ITEMS),
        }
    }
    if complete { Ok(()) } else { Err(BAD_ITEMS) }
}

fn psd(bytes: &[u8], out: &mut Found) -> Read {
    let head = craft_psd::Head::from_bytes(bytes).map_err(|_| BAD_RESOURCES)?;
    head.resources.iter().try_for_each(|r| resource(r.id, &r.name, &r.data, out))
}

/// A stream of Photoshop image resources: a JPEG's APP13 segment, or the one a TIFF keeps in tag 34377.
fn resources(b: &[u8], out: &mut Found) -> Read {
    let bad = |_| BAD_RESOURCES;
    let mut at = 0;
    while b.get(at..).is_some_and(|rest| rest.iter().any(|&b| b != 0)) {
        let (signature, id_at) = take(b, at, 4).map_err(bad)?;
        if signature != b"8BIM" {
            return Err(BAD_RESOURCES);
        }
        let (id, name_at) = take(b, id_at, 2).map_err(bad)?;
        let (name_len, _) = take(b, name_at, 1).map_err(bad)?;
        // the name, its length byte included, and the data are padded to an even size
        let (name, len_at) = take(b, name_at, number(name_len).saturating_add(1).next_multiple_of(2)).map_err(bad)?;
        let (len, data_at) = take(b, len_at, 4).map_err(bad)?;
        let (data, end) = take(b, data_at, number(len)).map_err(bad)?;
        resource(number(id) as u16, name.get(1..).unwrap_or_default(), data, out)?;
        at = end.saturating_add(data.len() & 1);
    }
    Ok(())
}

fn resource(id: u16, name: &[u8], data: &[u8], out: &mut Found) -> Read {
    if name.iter().any(|b| !b.is_ascii_whitespace() && *b != 0) {
        out.insert(Field::Block(format!("a name on Photoshop image resource {id}"))); // of a path, usually
    }
    match id {
        1028 => iptc(data, out),
        1058 | 1059 => tiff(crate::strip_exif_header(data), out),
        1060 => xmp(data, out),
        _ => {
            out.insert(Field::Resource(id));
            match (id, data) {
                // a thumbnail: 28 bytes about it, the first four of which say whether it is a JPEG
                (1033 | 1036, [0, 0, 0, 1, ..]) => thumbnail(data.get(28..).ok_or(BAD_THUMBNAIL)?, out),
                _ => Ok(()),
            }
        }
    }
}

/// IPTC-IIM datasets: 0x1C, record, number, a two-byte size (or the size of a longer size), the data.
fn iptc(b: &[u8], out: &mut Found) -> Read {
    let bad = |_| BAD_IPTC;
    let mut at = 0;
    while b.get(at..).is_some_and(|rest| rest.iter().any(|&b| b != 0)) {
        let (head, len_at) = take(b, at, 3).map_err(bad)?;
        let &[0x1c, record, dataset] = head else { return Err(BAD_IPTC) };
        let (len, mut data_at) = take(b, len_at, 2).map_err(bad)?;
        let mut len = number(len);
        if len & 0x8000 != 0 {
            let (long, after) = take(b, data_at, len & 0x7fff).map_err(bad)?;
            if long.len() > 4 {
                return Err(BAD_IPTC);
            }
            (len, data_at) = (number(long), after);
        }
        let data;
        (data, at) = take(b, data_at, len).map_err(bad)?;
        if data.iter().any(|b| !b.is_ascii_whitespace() && *b != 0) {
            out.insert(Field::Iptc(record, dataset));
        }
    }
    Ok(())
}

fn xmp(packet: &[u8], out: &mut Found) -> Read {
    let packet = std::str::from_utf8(packet).map_err(|_| BAD_XMP)?.trim_end_matches('\0');
    let xmp = crate::xmp::parse_xmp_with(packet, &[]).map_err(|_| BAD_XMP)?;
    let mut found = BTreeMap::new();
    let mut budget = 8 << 20;
    xmp.values.iter().try_for_each(|(name, value)| property(name, value, &mut found, &mut budget))?;
    for program in xmp.properties.get(CREATOR_TOOL).into_iter().flatten() {
        out.insert(Field::Software(program.trim().to_string()));
    }
    // `values` keeps one of a property that is stated twice, the flat list has the texts of both
    let complete = !xmp.properties_truncated && xmp.properties.iter().all(|(path, texts)| found.get(path).copied().unwrap_or(0) == texts.len());
    found.into_keys().filter(|path| path != CREATOR_TOOL).for_each(|path| out.insert(Field::Xmp(path)));
    if complete { Ok(()) } else { Err(BAD_XMP) }
}

const CREATOR_TOOL: &str = "xmp:CreatorTool";

/// The paths in an XMP property (its own, and those of the fields of a structure or of the structures in a list), with
/// the number of texts or list items at each. `budget` bounds the length of all paths together.
fn property(path: &str, value: &XmpValue, out: &mut BTreeMap<String, usize>, budget: &mut usize) -> Read {
    let list = matches!(value, XmpValue::Array(_));
    for item in value.items() {
        if list || matches!(item, XmpValue::Text(_)) {
            *budget = budget.checked_sub(path.len()).ok_or(BAD_XMP)?;
            let count = out.entry(path.to_string()).or_default();
            *count = count.saturating_add(1);
        }
        match item {
            XmpValue::Text(_) => {}
            XmpValue::Array(_) => property(path, item, out, budget)?,
            XmpValue::Struct(fields) => {
                for (name, field) in fields {
                    *budget = budget.checked_sub(path.len().saturating_add(name.len())).ok_or(BAD_XMP)?;
                    property(&format!("{path}/{name}"), field, out, budget)?;
                }
            }
        }
    }
    Ok(())
}

/// A TIFF stream: a whole file, or the Exif block of another kind of file.
fn tiff(data: &[u8], out: &mut Found) -> Read {
    let (parsed, complete) = Tiff::parse_with_status(data, &ParseOptions::default()).map_err(|_| BAD_EXIF)?;
    parsed.ifds.iter().try_for_each(|ifd| directory(ifd, Numbers::Tiff, parsed.order, data, out))?;
    if complete { Ok(()) } else { Err(BAD_EXIF) }
}

/// Which tags the numbers in a directory stand for: GPS and interoperability directories have some of their own.
#[derive(Clone, Copy)]
enum Numbers {
    Tiff,
    Gps,
    Interop,
}

/// A directory of the TIFF stream `data`, and the ones in it.
fn directory(ifd: &Ifd, numbers: Numbers, order: craft_tiff::ByteOrder, data: &[u8], out: &mut Found) -> Read {
    for entry in &ifd.entries {
        let block = || match &entry.value {
            Value::Byte(b) | Value::Undefined(b) => b.clone(),
            other => craft_tiff::writer::encode(order, other), // IPTC is often stored as LONGs
        };
        match (entry.tag, &entry.value) {
            (t::GPS_VERSION_ID, _) if matches!(numbers, Numbers::Gps) => {}
            (1..=31, _) if matches!(numbers, Numbers::Gps) => out.insert(Field::Gps(entry.tag)),
            // the rules the file follows, and the format and size of a related picture
            (1 | 2 | 4096..=4098, _) if matches!(numbers, Numbers::Interop) => {}
            (t::SUB_IFDS | t::EXIF_IFD | t::GPS_IFD | t::INTEROP_IFD, _) => {}
            (t::XMP, _) => xmp(&block(), out)?,
            (t::IPTC_NAA, _) => iptc(&block(), out)?,
            (t::PHOTOSHOP_IMAGE_RESOURCES, _) => resources(&block(), out)?,
            (_, Value::Ascii(s)) if s.trim_matches(|c: char| c == '\0' || c.is_whitespace()).is_empty() => {}
            (t::SOFTWARE, Value::Ascii(_)) => entry.value.as_strings().into_iter().for_each(|name| out.insert(Field::Software(name))),
            (tag, _) => out.insert(Field::Exif(tag)),
        }
    }
    if ifd.contains(t::JPEG_INTERCHANGE_FORMAT) {
        let number = |tag| ifd.u64(tag).and_then(|n| usize::try_from(n).ok()).ok_or(BAD_THUMBNAIL);
        let (at, len) = (number(t::JPEG_INTERCHANGE_FORMAT)?, number(t::JPEG_INTERCHANGE_FORMAT_LENGTH)?);
        if len > 0 {
            thumbnail(take(data, at, len).map_err(|_| BAD_THUMBNAIL)?.0, out)?;
        }
    }
    let of_its_own = [(&ifd.exif, Numbers::Tiff), (&ifd.gps, Numbers::Gps), (&ifd.interop, Numbers::Interop)];
    let pointed_to = of_its_own.into_iter().filter_map(|(child, numbers)| Some((child.as_deref()?, numbers)));
    let sub_ifds = ifd.sub_ifds.iter().map(|child| (child, Numbers::Tiff));
    sub_ifds.chain(pointed_to).try_for_each(|(child, numbers)| directory(child, numbers, order, data, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Metadata;

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        [&[0xff, marker][..], &u16::try_from(payload.len() + 2).unwrap().to_be_bytes(), payload].concat()
    }

    /// A JPEG whose picture is a stand-in (the reader doesn't decode it), with a stuffed 0xFF and a restart marker.
    fn jpeg_of(segments: &[Vec<u8>]) -> Vec<u8> {
        let scan = [segment(0xda, &[1, 1, 0, 0, 63, 0]), vec![7, 0xff, 0, 8, 0xff, 0xd0, 9]].concat();
        [&[0xff, 0xd8][..], &segment(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"), &segments.concat(), &scan, &[0xff, 0xd9]].concat()
    }

    fn xmp_segment(packet: &str) -> Vec<u8> {
        segment(0xe1, &[b"http://ns.adobe.com/xap/1.0/\0", packet.as_bytes()].concat())
    }

    fn exif_segment(m: &Metadata) -> Vec<u8> {
        segment(0xe1, &[&b"Exif\0\0"[..], &crate::write_exif(m)].concat())
    }

    fn dataset(record: u8, number: u8, text: &str) -> Vec<u8> {
        [&[0x1c, record, number][..], &u16::try_from(text.len()).unwrap().to_be_bytes(), text.as_bytes()].concat()
    }

    fn image_resource(id: u16, data: &[u8]) -> Vec<u8> {
        let pad = &[0][..data.len() % 2];
        [&b"8BIM"[..], &id.to_be_bytes(), &[0, 0], &u32::try_from(data.len()).unwrap().to_be_bytes(), data, pad].concat()
    }

    fn app13(resources: &[Vec<u8>]) -> Vec<u8> {
        segment(0xed, &[&b"Photoshop 3.0\0"[..], &resources.concat()].concat())
    }

    fn custom_packet(body: &str) -> String {
        format!(
            "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
             <rdf:Description xmlns:my='http://example.com/mine/' xmlns:Iptc4xmpExt='http://iptc.org/std/Iptc4xmpExt/2008-02-29/' \
             xmlns:dc='http://purl.org/dc/elements/1.1/' xmlns:tiff='http://ns.adobe.com/tiff/1.0/' xmlns:xmp='http://ns.adobe.com/xap/1.0/'>\
             {body}</rdf:Description></rdf:RDF></x:xmpmeta>"
        )
    }

    fn fields(bytes: &[u8]) -> Vec<Field> {
        let found = inventory(bytes);
        assert_eq!(found.unread, None, "{found:?}");
        found.fields.into_iter().collect()
    }

    #[test]
    fn a_picture_without_metadata_has_no_fields() {
        assert_eq!(fields(&jpeg_of(&[segment(0xe2, b"ICC_PROFILE\0\x01\x01profile"), segment(0xee, b"Adobe\0d\0\0\0\0\x01")])), []);
        assert_eq!(fields(&[0xff, 0x0a, 1, 2]), [], "a bare JPEG XL codestream");
    }

    /// Fields [`Metadata`] has no place for count as much as the ones it reads.
    #[test]
    fn every_block_of_a_jpeg_is_listed() {
        let iptc = [dataset(1, 90, "\x1b%G"), dataset(2, 80, "Sam"), dataset(2, 90, "Paris"), dataset(2, 105, " ")].concat();
        let file = jpeg_of(&[
            exif_segment(&Metadata { artist: Some("Sam".into()), software: Some("Firmware 1.0".into()), ..Default::default() }),
            xmp_segment(&custom_packet("<my:Client>Ann</my:Client>")),
            app13(&[image_resource(1028, &iptc), image_resource(1034, &[1])]),
            segment(0xe5, b"maker data"),
            segment(0xfe, b"a comment"),
            segment(0xe1, b"http://ns.adobe.com/xmp/extension/\0 the rest of a packet"),
        ]);
        let found = fields(&file);
        for want in [
            Field::Exif(t::ARTIST),
            Field::Software("Firmware 1.0".into()),
            Field::Iptc(2, 80),
            Field::Iptc(2, 90),
            Field::Resource(1034),
            Field::Block("a JPEG APP5 block".into()),
            Field::Block("a JPEG comment".into()),
            Field::Block("extended XMP".into()),
        ] {
            assert!(found.contains(&want), "{want:?} in {found:?}");
        }
        assert!(found.iter().any(|f| matches!(f, Field::Xmp(name) if name.ends_with("Client"))), "{found:?}");
        assert!(!found.contains(&Field::Iptc(2, 105)), "a blank text is no field: {found:?}");
    }

    /// A second Exif or XMP segment is metadata too, though [`crate::embedded`] keeps the first.
    #[test]
    fn repeated_blocks_are_all_read() {
        let named = |title: &str| xmp_segment(&crate::write_xmp(&Metadata { title: Some(title.into()), ..Default::default() }, None));
        let blank = xmp_segment(&custom_packet(""));
        assert!(fields(&jpeg_of(&[blank, named("Second")])).contains(&Field::Xmp("dc:title".into())));
        let maker = Metadata { make: Some("Maker".into()), ..Default::default() };
        assert!(fields(&jpeg_of(&[exif_segment(&Metadata::default()), exif_segment(&maker)])).contains(&Field::Exif(t::MAKE)));
    }

    /// A resource can have a name of its own, a path's for one.
    #[test]
    fn a_named_image_resource_is_listed() {
        let path = [&b"8BIM\x07\xd0\x05Uncle\0\0\0\x02"[..], &[0, 6]].concat();
        let found = fields(&jpeg_of(&[app13(&[path, image_resource(2001, &[0, 6])])]));
        assert_eq!(found, [Field::Resource(2000), Field::Resource(2001), Field::Block("a name on Photoshop image resource 2000".into())]);
    }

    /// A JFXX, Exif or Photoshop thumbnail is a JPEG that can have metadata of its own (review of #1704).
    #[test]
    fn metadata_in_a_thumbnail_counts_as_the_files_own() {
        let exif = |entries: craft_tiff::writer::IfdBuilder| {
            let upright = craft_tiff::writer::IfdBuilder::new().with(t::ORIENTATION, Value::Short(vec![1]));
            let stream = craft_tiff::writer::TiffWriter::default().write(&[upright, entries]).unwrap();
            segment(0xe1, &[&b"Exif\0\0"[..], &stream].concat())
        };
        let jfxx = |jpeg: &[u8]| jpeg_of(&[segment(0xe0, &[&b"JFXX\0\x10"[..], jpeg].concat())]);
        let in_exif = |jpeg: &[u8]| {
            // the writer has no thumbnails: the bytes go in as an undefined tag, and the pointer to them after it
            let built = |at: u32| {
                craft_tiff::writer::IfdBuilder::new()
                    .with(t::JPEG_INTERCHANGE_FORMAT, Value::Long(vec![at]))
                    .with(t::JPEG_INTERCHANGE_FORMAT_LENGTH, Value::Long(vec![jpeg.len() as u32]))
                    .with(60000, Value::Undefined(jpeg.to_vec()))
            };
            let first = exif(built(0));
            let at = first.windows(jpeg.len()).position(|w| w == jpeg).unwrap() - 10; // after the marker, length and Exif header
            jpeg_of(&[exif(built(at as u32))])
        };
        let in_photoshop = |jpeg: &[u8]| {
            let head = [&[0, 0, 0, 1][..], &[0; 24]].concat();
            jpeg_of(&[app13(&[image_resource(1036, &[&head, jpeg].concat())])])
        };
        let maker =
            Metadata { make: Some("Maker".into()), gps: Some(crate::Gps { latitude: 45.0, longitude: 7.0, altitude: None }), ..Default::default() };
        let (plain, named) = (jpeg_of(&[segment(0xed, b"Adobe_CM\0\x02")]), jpeg_of(&[exif_segment(&maker)]));
        for (what, file) in [("JFXX", &jfxx as &dyn Fn(&[u8]) -> Vec<u8>), ("Exif", &in_exif), ("Photoshop", &in_photoshop)] {
            assert!(fields(&file(&named)).contains(&Field::Exif(t::MAKE)), "{what}");
            assert!(crate::embeds_location(&file(&named)), "{what}");
            assert!(!fields(&file(&plain)).contains(&Field::Exif(t::MAKE)), "{what}: a thumbnail without metadata");
            assert!(!crate::embeds_location(&file(&plain)), "{what}");
            assert!(inventory(&file(&named[..named.len() - 2])).unread.is_some(), "{what}: a cut-off thumbnail");
        }
        assert_eq!(fields(&jfxx(&plain)), []);
        assert_eq!(fields(&jpeg_of(&[segment(0xe0, b"JFXX\0\x13\x01\x01rgb")])), [], "a thumbnail of pixels");
        assert!(inventory(&jfxx(&jfxx(&jfxx(&plain)))).unread.is_some(), "thumbnails in thumbnails have an end");
    }

    /// The GPS and interoperability directories have tags of their own; any other tag in them is read like elsewhere.
    #[test]
    fn a_camera_named_in_another_directory_is_listed() {
        let maker = craft_tiff::writer::IfdBuilder::new().with(t::MAKE, Value::Ascii("Maker".into()));
        for (pointer, usual) in [(t::INTEROP_IFD, 1), (t::GPS_IFD, t::GPS_VERSION_ID)] {
            let file = |child: craft_tiff::writer::IfdBuilder| {
                let mut main = craft_tiff::writer::IfdBuilder::new();
                let mut exif = craft_tiff::writer::IfdBuilder::new();
                exif.set_child(pointer, child.with(usual, Value::Ascii("R98".into())));
                main.set_child(t::EXIF_IFD, exif);
                craft_tiff::writer::TiffWriter::default().write(&[main]).unwrap()
            };
            assert_eq!(fields(&file(Default::default())), [], "{pointer}");
            assert_eq!(fields(&file(maker.clone())), [Field::Exif(t::MAKE)], "{pointer}");
        }
    }

    /// Every program is listed, not only the first (review of #1704).
    #[test]
    fn a_second_program_is_listed() {
        let (ours, camera) = (Field::Software("LightCraft".into()), Field::Software("Firmware 1.0".into()));
        let exif = craft_tiff::writer::IfdBuilder::new().with(t::SOFTWARE, Value::Ascii("LightCraft\0Firmware 1.0".into()));
        assert_eq!(fields(&craft_tiff::writer::TiffWriter::default().write(&[exif]).unwrap()), [camera.clone(), ours.clone()]);
        for programs in [
            "<xmp:CreatorTool>LightCraft</xmp:CreatorTool><xmp:CreatorTool>Firmware 1.0</xmp:CreatorTool>",
            "<xmp:CreatorTool><rdf:Seq><rdf:li>LightCraft</rdf:li><rdf:li>Firmware 1.0</rdf:li></rdf:Seq></xmp:CreatorTool>",
        ] {
            let found = inventory(&jpeg_of(&[xmp_segment(&custom_packet(programs))])).fields;
            assert!(found.contains(&ours) && found.contains(&camera), "{found:?}");
        }
    }

    /// A field of a structure keeps the property's name in front, also in a list, and a property stated twice isn't
    /// taken for one (review of #1704).
    #[test]
    fn fields_of_xmp_structures_are_listed() {
        let packet = |body: &str| inventory(&jpeg_of(&[xmp_segment(&custom_packet(body))]));
        let is_secret = |f: &Field| matches!(f, Field::Xmp(path) if path.starts_with("tiff:Orientation/") && path.ends_with("Secret"));
        let secret = "<my:Secret>Ann</my:Secret>";
        for body in [
            format!("<tiff:Orientation rdf:parseType='Resource'>{secret}</tiff:Orientation>"),
            format!("<tiff:Orientation><rdf:Description>{secret}</rdf:Description></tiff:Orientation>"),
            format!("<tiff:Orientation><rdf:Bag><rdf:li rdf:parseType='Resource'>{secret}</rdf:li></rdf:Bag></tiff:Orientation>"),
            "<tiff:Orientation my:Secret='Ann'>1</tiff:Orientation>".into(),
        ] {
            let found = packet(&body);
            assert!(found.fields.iter().any(is_secret), "{body}: {found:?}");
        }
        let list = |field: &str| format!("<tiff:Orientation><rdf:Bag><rdf:li rdf:parseType='Resource'>{field}</rdf:li></rdf:Bag></tiff:Orientation>");
        assert!(packet(&(list("<my:Known>1</my:Known>") + &list(secret))).unread.is_some(), "the second list");
        let whole = packet("<tiff:Orientation>1</tiff:Orientation><dc:subject><rdf:Bag/></dc:subject>");
        assert_eq!((whole.fields.into_iter().collect(), whole.unread), (vec![Field::Xmp("tiff:Orientation".into())], None));
    }

    #[test]
    fn a_file_that_cant_be_read_whole_says_so() {
        let good = jpeg_of(&[segment(0xfe, b"a comment")]);
        for (what, file) in [
            ("an unknown kind of file", b"GIF89a and the rest".to_vec()),
            ("nothing", Vec::new()),
            ("a cut-off JPEG", good[..good.len() - 2].to_vec()),
            ("a second picture after the first", [good.clone(), good.clone()].concat()),
            ("broken XMP", jpeg_of(&[xmp_segment("<x:xmpmeta><broken")])),
            ("XMP that isn't UTF-8", jpeg_of(&[segment(0xe1, b"http://ns.adobe.com/xap/1.0/\0\xff\xfe<\0")])),
            ("broken Exif", jpeg_of(&[segment(0xe1, b"Exif\0\0II*\0\x08\0\0\0\x09\0")])),
            ("broken IPTC", jpeg_of(&[app13(&[image_resource(1028, &[0x1c, 2, 80, 0, 99, b'S'])])])),
            ("broken image resources", jpeg_of(&[app13(&[b"8BIM\x04\x04".to_vec()])])),
            ("a WebP shorter than it says", b"RIFF\xff\0\0\0WEBPVP8 ".to_vec()),
            ("a cut-off PNG", b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec()),
        ] {
            assert!(inventory(&file).unread.is_some(), "{what}");
        }
        for cut in 0..good.len() {
            assert!(inventory(&good[..cut]).unread.is_some(), "cut at {cut}");
        }
    }

    #[test]
    fn png_webp_and_jpeg_xl_blocks_are_listed() {
        let exif = crate::write_exif(&Metadata { make: Some("Maker".into()), ..Default::default() });
        let packet = crate::write_xmp(&Metadata { title: Some("Dune".into()), ..Default::default() }, None);
        let wanted = [Field::Exif(t::MAKE), Field::Xmp("dc:title".into())];

        let chunk = |kind: &[u8], data: &[u8]| [&u32::try_from(data.len()).unwrap().to_be_bytes()[..], kind, data, &[0; 4]].concat();
        let xmp_text = [b"XML:com.adobe.xmp\0\0\0\0\0", packet.as_bytes()].concat();
        let text = chunk(b"tEXt", b"Author\0Sam");
        let png =
            [b"\x89PNG\r\n\x1a\n".to_vec(), chunk(b"IHDR", &[0; 13]), chunk(b"eXIf", &exif), chunk(b"iTXt", &xmp_text), text, chunk(b"IEND", b"")];
        let found = fields(&png.concat());
        assert!(wanted.iter().all(|f| found.contains(f)) && found.contains(&Field::Block("the PNG text \"Author\"".into())), "{found:?}");

        let chunk = |kind: &[u8], data: &[u8]| [kind, &u32::try_from(data.len()).unwrap().to_le_bytes(), data, &[0][..data.len() % 2]].concat();
        let body = [b"WEBP".to_vec(), chunk(b"VP8 ", &[1, 2, 3]), chunk(b"EXIF", &exif), chunk(b"XMP ", packet.as_bytes())].concat();
        let webp = [&b"RIFF"[..], &u32::try_from(body.len()).unwrap().to_le_bytes(), &body].concat();
        let found = fields(&webp);
        assert!(wanted.iter().all(|f| found.contains(f)), "{found:?}");

        let bx = |kind: &[u8], data: &[u8]| [&u32::try_from(data.len() + 8).unwrap().to_be_bytes()[..], kind, data].concat();
        let container = |boxes: &[Vec<u8>]| {
            [&b"\0\0\0\x0cJXL \r\n\x87\n"[..], &bx(b"ftyp", b"jxl \0\0\0\0jxl "), &bx(b"jxlc", &[0xff, 0x0a]), &boxes.concat()].concat()
        };
        assert_eq!(fields(&container(&[])), []);
        let found = fields(&container(&[bx(b"Exif", &[&[0; 4][..], &exif].concat()), bx(b"xml ", packet.as_bytes())]));
        assert!(wanted.iter().all(|f| found.contains(f)), "{found:?}");
        assert!(inventory(&container(&[bx(b"brob", b"Exif....")])).unread.is_some(), "a compressed box isn't read");
    }

    /// An IPTC-only city, or one only `LocationShown` names, is a location like the fields [`Metadata`] has
    /// (review of #1704).
    #[test]
    fn places_outside_the_usual_fields_are_locations() {
        let iptc = |number: u8| jpeg_of(&[app13(&[image_resource(1028, &dataset(2, number, "Paris"))])]);
        for place in [90, 92, 95, 101] {
            assert!(crate::embeds_location(&iptc(place)), "IPTC 2:{place}");
        }
        assert!(!crate::embeds_location(&iptc(80)), "a creator isn't a place");
        let shown = "<Iptc4xmpExt:LocationShown><rdf:Bag><rdf:li rdf:parseType='Resource'>\
                     <Iptc4xmpExt:City>Paris</Iptc4xmpExt:City></rdf:li></rdf:Bag></Iptc4xmpExt:LocationShown>";
        assert!(crate::embeds_location(&jpeg_of(&[xmp_segment(&custom_packet(shown))])));
        assert!(!crate::embeds_location(&jpeg_of(&[xmp_segment(&custom_packet("<my:Client>Ann</my:Client>"))])));
    }
}
