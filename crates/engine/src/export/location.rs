//! XMP checks for byte-for-byte Original copies with Remove Location enabled.

use lightcraft_meta::{Embedded, embedded, parse_xmp_inventory};

const STANDARD: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXTENDED: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const MISSING_EXTENSION: &str = "the XMP announces Extended XMP that the file doesn't hold in full under the same GUID";

fn check_packet(xmp: &str, what: &str, guid: Option<&str>) -> Result<bool, String> {
    let packet = parse_xmp_inventory(xmp).map_err(|e| format!("malformed {what}: {e}"))?;
    if packet.properties_truncated {
        return Err(format!("the {what} property inventory exceeds the size limit"));
    }
    if let Some(reference) = packet.extended_xmp_guid()
        && !guid.is_some_and(|guid| guid.eq_ignore_ascii_case(reference))
    {
        return Err(MISSING_EXTENSION.into());
    }
    Ok(packet.has_location_metadata())
}

pub(super) fn embedded_xmp_has_location(bytes: &[u8]) -> Result<bool, String> {
    if let Some(chunks) = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n") {
        return png_has_location(chunks);
    }
    let blocks = embedded(bytes);
    if bytes.starts_with(&[0xff, 0xd8]) {
        return jpeg_has_location(bytes, &blocks);
    }
    let guid = blocks.xmp_extended_guid.as_deref();
    for (what, xmp) in [("embedded XMP", blocks.xmp.as_deref()), ("Extended XMP", blocks.xmp_extended.as_deref())] {
        if let Some(xmp) = xmp
            && check_packet(xmp, what, guid)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn jpeg_has_location(bytes: &[u8], blocks: &Embedded) -> Result<bool, String> {
    let guid = blocks.xmp_extended_guid.as_deref();
    let markers = lightcraft_meta::jpeg_markers(bytes);
    if markers.is_empty() {
        return Err("could not inspect JPEG metadata segments".into());
    }
    for (marker, payload) in markers {
        if marker != 0xe1 {
            continue;
        }
        if let Some(packet) = payload.strip_prefix(STANDARD) {
            let xmp = std::str::from_utf8(packet).map_err(|_| "malformed embedded XMP: invalid UTF-8")?;
            if check_packet(xmp, "embedded XMP", guid)? {
                return Ok(true);
            }
        }
        // The shared reader assembles only the referenced extension. Every extension segment
        // must belong to that verified assembly before the original bytes can be copied.
        if let Some(chunk) = payload.strip_prefix(EXTENDED)
            && !(chunk.len() >= 40 && guid.is_some_and(|guid| chunk[..32].eq_ignore_ascii_case(guid.as_bytes())))
        {
            return Err(MISSING_EXTENSION.into());
        }
    }
    blocks.xmp_extended.as_deref().map_or(Ok(false), |xmp| check_packet(xmp, "Extended XMP", guid))
}

fn png_has_location(mut chunks: &[u8]) -> Result<bool, String> {
    const INVALID: &str = "incomplete PNG chunk inventory";
    loop {
        let (length, rest) = chunks.split_first_chunk::<4>().ok_or(INVALID)?;
        let (kind, rest) = rest.split_first_chunk::<4>().ok_or(INVALID)?;
        let (data, rest) = rest.split_at_checked(u32::from_be_bytes(*length) as usize).ok_or(INVALID)?;
        chunks = rest.get(4..).ok_or(INVALID)?; // skip CRC
        if kind == b"IEND" {
            return if data.is_empty() && chunks.is_empty() { Ok(false) } else { Err(INVALID.into()) };
        }
        if kind == b"iTXt"
            && let Some(fields) = data.strip_prefix(b"XML:com.adobe.xmp\0")
            && png_text_has_location(fields)?
        {
            return Ok(true);
        }
    }
}

fn png_text_has_location(fields: &[u8]) -> Result<bool, String> {
    let (flags, rest) = fields.split_first_chunk::<2>().ok_or("truncated PNG XMP header")?;
    let text = rest.splitn(3, |&byte| byte == 0).nth(2).ok_or("truncated PNG XMP language fields")?;
    let inflated;
    let text = match flags {
        [0, 0] => text,
        [1, 0] => {
            inflated =
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(text, 4 << 20).map_err(|_| "invalid or oversized compressed PNG XMP")?;
            &inflated
        }
        _ => return Err("unknown PNG XMP compression".into()),
    };
    check_packet(std::str::from_utf8(text).map_err(|_| "invalid PNG XMP text")?, "embedded XMP", None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_png_text_is_checked_after_an_earlier_empty_packet() {
        let chunk = |kind: &[u8; 4], data: &[u8]| [u32::try_from(data.len()).unwrap().to_be_bytes().as_slice(), kind, data, &[0; 4]].concat();
        let packet = |body: &str| {
            format!(
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/">{body}</rdf:Description></rdf:RDF>"#
            )
        };
        let clean = packet("");
        let first = chunk(b"iTXt", &[b"XML:com.adobe.xmp\0\0\0\0\0".as_slice(), clean.as_bytes()].concat());
        for (text, located) in [(clean, false), (packet("<exif:GPSLatitude>37,46N</exif:GPSLatitude>"), true)] {
            let compressed = miniz_oxide::deflate::compress_to_vec_zlib(text.as_bytes(), 6);
            let second = chunk(b"iTXt", &[b"XML:com.adobe.xmp\0\x01\0\0\0".as_slice(), &compressed].concat());
            let chunks = [first.as_slice(), &second, &chunk(b"IEND", &[])].concat();
            assert_eq!(png_has_location(&chunks).unwrap(), located);
        }
    }
}
