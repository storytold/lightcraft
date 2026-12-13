//! Live Photo pairing identifier of a still image.
//! An iPhone stores the UUID that ties a still to its companion movie in the Apple maker note
//! (tag 0x0011, `ContentIdentifier`) of the HEIC or JPEG's Exif. The movie carries the same
//! UUID in its QuickTime metadata (read by `lightcraft_codecs::live`).
//! Scope: reading that one value from a whole file; it never panics on hostile input.

use craft_tiff::{Tiff, tags};

/// Apple maker note header: `Apple iOS\0`, a two-byte version, then the byte-order mark `MM`/`II`.
const HEADER: &[u8] = b"Apple iOS\0";
/// Where the maker note's directory starts, counted from the note's own first byte.
const IFD_AT: usize = 14;
const CONTENT_IDENTIFIER: u16 = 0x0011;
const ASCII: u16 = 2;

/// The Live Photo content identifier of a HEIC / JPEG file's bytes, when its Exif has one.
pub fn content_identifier(file: &[u8]) -> Option<String> {
    let exif = crate::embedded(file).exif?;
    let tiff = Tiff::parse(crate::strip_exif_header(&exif)).ok()?;
    let note = tiff.exif()?.get(tags::MAKER_NOTE)?;
    let (craft_tiff::Value::Undefined(bytes) | craft_tiff::Value::Byte(bytes)) = &note.value else { return None };
    apple_content_identifier(bytes)
}

/// The identifier in an Apple maker note's bytes.
fn apple_content_identifier(note: &[u8]) -> Option<String> {
    if !note.starts_with(HEADER) || note.len() < IFD_AT + 2 {
        return None;
    }
    let big = match note.get(12..14)? {
        b"MM" => true,
        b"II" => false,
        _ => return None,
    };
    let u16_at = |at: usize| note.get(at..at + 2).map(|b| if big { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) });
    let u32_at = |at: usize| {
        note.get(at..at + 4).map(|b| if big { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) })
    };
    let entries = usize::from(u16_at(IFD_AT)?);
    for i in 0..entries {
        let at = IFD_AT + 2 + i * 12;
        if u16_at(at)? != CONTENT_IDENTIFIER || u16_at(at + 2)? != ASCII {
            continue;
        }
        let count = usize::try_from(u32_at(at + 4)?).ok()?;
        // Up to four bytes sit in the entry itself; longer values at an offset from the note's start.
        let value = if count <= 4 { note.get(at + 8..at + 8 + count)? } else { note.get(usize::try_from(u32_at(at + 8)?).ok()?..)?.get(..count)? };
        let text = std::str::from_utf8(value).ok()?.trim_end_matches('\0').trim();
        return (!text.is_empty()).then(|| text.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An Apple maker note (big-endian) holding one ASCII `ContentIdentifier` entry.
    fn note(id: &str) -> Vec<u8> {
        let mut n = HEADER.to_vec();
        n.extend_from_slice(&[0, 1, b'M', b'M']);
        n.extend_from_slice(&1u16.to_be_bytes());
        let value_at = (IFD_AT + 2 + 12 + 4) as u32;
        n.extend_from_slice(&CONTENT_IDENTIFIER.to_be_bytes());
        n.extend_from_slice(&ASCII.to_be_bytes());
        n.extend_from_slice(&((id.len() + 1) as u32).to_be_bytes());
        n.extend_from_slice(&value_at.to_be_bytes());
        n.extend_from_slice(&0u32.to_be_bytes());
        n.extend_from_slice(id.as_bytes());
        n.push(0);
        n
    }

    #[test]
    fn reads_the_identifier_from_an_apple_maker_note() {
        assert_eq!(apple_content_identifier(&note("8F3A1C52-0B7E-4D21-9A66-5C0E1D2B3F47")).as_deref(), Some("8F3A1C52-0B7E-4D21-9A66-5C0E1D2B3F47"));
    }

    #[test]
    fn other_makers_and_cut_off_notes_have_none() {
        assert_eq!(apple_content_identifier(b"Nikon\0\x02\x10\0\0MM\0\x01"), None);
        let full = note("8F3A1C52-0B7E-4D21-9A66-5C0E1D2B3F47");
        for cut in 0..full.len() {
            // Every truncation is refused or reads the value that is still whole, never panics.
            let _ = apple_content_identifier(&full[..cut]);
        }
        assert_eq!(apple_content_identifier(&full[..full.len() - 10]), None);
        assert_eq!(content_identifier(b"not an image"), None);
    }
}
