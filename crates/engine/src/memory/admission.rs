//! Whether a photo can be decoded at all on this computer, decided once from its header before any
//! pixel is decoded (issue #4790).
//!
//! A header can claim a picture (up to the decoders' own limit of about a gigapixel) whose decode
//! needs more memory than the process can ever be given. Its allocations can't fail gracefully: the
//! first that the system refuses ends the process (an abort, not a panic, so unsaved work is lost).
//! [`admit_decode`] refuses such a photo with an error that names memory, in the main loader
//! ([`crate::files::load`]: opening, previews, thumbnails and export, in the app, the CLI,
//! automation and the web), so they report it as they report any photo that can't be read. Decodes
//! outside it are not checked: merge frames, a watermark image, map tiles, a raw's embedded preview
//! read on its own, and the mosaic-only raw decodes of DNG export, convert and denoise.
//!
//! The line is drawn so that no photo that opens today is refused:
//! - the need is a floor, not an estimate: only buffers every decode at that size holds at once
//!   ([`decode_floor`]: the full-size float picture, a raw's mosaic beside it), never the
//!   working memory around them, which differs with the edit and the platform;
//! - it is compared with what the process can ever have, never with what is free now
//!   ([`Ceiling`], read once per process): the computer's memory (or its container's limit) and its
//!   swap together, at least twice the memory (swap that grows as needed, memory compression), and
//!   a hard limit on the process's address space (`ulimit -v`, a 32-bit or wasm build), which
//!   nothing can stretch.
//!
//! So a 100–200 megapixel raw, a panorama or a scan opens as before on an ordinary computer
//! (a 200 MP raw's floor is under 3 GB), and a preview of a file that can be reduced while it is read
//! (a JPEG, a raw that is binned) is admitted at the preview's size, not the original's. What it
//! does not catch: a photo whose floor fits but whose render later needs more than the computer has
//! (the renderer has no error channel for an allocation that fails yet).

use super::total_ram;
use crate::merge::PhotoSize;

/// Bytes a pixel of a decoded picture takes (linear RGB, 32-bit float: the frame every decode ends in).
const PICTURE_BYTES: u64 = 12;
/// Bytes a raw's sensor sample takes at the least while the raw is decoded (16-bit).
const SAMPLE_BYTES: u64 = 2;

/// The most memory this process can ever have (bytes), whatever is free now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ceiling {
    /// The computer's memory, or its container's limit when smaller ([`total_ram`]; on Windows,
    /// where that is not known, the installed memory: [`lightcraft_sysmem::installed_memory`]).
    pub ram: Option<u64>,
    /// The swap beside it (Linux, Windows), which lets a process use more than the memory it has,
    /// slowly. Where it isn't known (macOS grows its swap as needed), as much again as `ram`.
    pub swap: Option<u64>,
    /// A hard limit on what the process can map: `ulimit -v` / `ulimit -d`
    /// ([`lightcraft_sysmem::address_space_limit`]), or the 4 GB a 32-bit or wasm build can address.
    pub address_space: Option<u64>,
}

impl Ceiling {
    /// This process's, read once (the computer's memory and the process's limits don't change
    /// while it runs; on macOS and FreeBSD reading them starts a process).
    pub fn of_process() -> Ceiling {
        static CEILING: std::sync::OnceLock<Ceiling> = std::sync::OnceLock::new();
        *CEILING.get_or_init(|| {
            let pointer = (usize::BITS < 64).then_some(1u64 << 32);
            let installed = lightcraft_sysmem::installed_memory();
            Ceiling {
                ram: total_ram().map(|b| u64::try_from(b).unwrap_or(u64::MAX)).or(installed.map(|i| i.ram)),
                swap: installed.map(|i| i.swap),
                address_space: lightcraft_sysmem::limits::smaller(lightcraft_sysmem::address_space_limit(), pointer),
            }
        })
    }

    /// Memory and swap together: the most a decode can ever be given short of a hard limit (at
    /// least twice the memory, so a small swap file refuses nothing that opens today).
    fn reachable(self) -> Option<u64> {
        let ram = self.ram?;
        Some(ram.saturating_mul(2).max(ram.saturating_add(self.swap.unwrap_or(0))))
    }
}

/// What a photo's decode holds at once, at the least (bytes), its header read: decoded at most
/// `edge` px on the long side (`usize::MAX`: full size), and `reduced_raw` when a raw may be read
/// from a smaller copy of its image kept in the file (a thumbnail of a merged DNG).
/// - a raw: its mosaic's samples, beside the demosaiced picture of its whole active area at full
///   size, or beside the binned picture of the size asked for when smaller;
/// - a JPEG asked for smaller than it is: the picture of that size (it is reduced while it is read);
/// - any other image: its full-size float picture (it is made smaller after it is decoded).
pub fn decode_floor(size: PhotoSize, jpeg: bool, edge: usize, reduced_raw: bool) -> u64 {
    let (w, h) = (u64::from(size.width), u64::from(size.height));
    let long = w.max(h).max(1);
    let full = edge as u64 >= long;
    let px = w.saturating_mul(h);
    // the picture of the size asked for (each side rounded, at least a pixel)
    let fitted = if full {
        px
    } else {
        let s = edge as f64 / long as f64;
        let side = |v: u64| ((v as f64 * s).round() as u64).max(1);
        side(w).saturating_mul(side(h))
    };
    if size.whole {
        let mosaic = if reduced_raw && !full { 0 } else { size.samples.saturating_mul(SAMPLE_BYTES) };
        let picture = if full { size.active.max(px) } else { fitted };
        mosaic.saturating_add(picture.saturating_mul(PICTURE_BYTES))
    } else if jpeg && !full {
        fitted.saturating_mul(PICTURE_BYTES)
    } else {
        px.saturating_mul(PICTURE_BYTES)
    }
}

/// Refuse a decode whose floor ([`decode_floor`]) is more than `ceiling` lets the process ever have
/// (see the module's notes for where the line is and why). Unknown memory refuses nothing.
pub fn admit_decode(size: PhotoSize, jpeg: bool, edge: usize, reduced_raw: bool, ceiling: Ceiling) -> Result<(), String> {
    let need = decode_floor(size, jpeg, edge, reduced_raw);
    let reachable = ceiling.reachable();
    let gb = |b: u64| b as f64 / 1e9;
    let what = format!("not enough memory to open this {} × {} photo: it needs at least {:.1} GB", size.width, size.height, gb(need));
    match (reachable, ceiling.address_space) {
        (_, Some(limit)) if need > limit && reachable.is_none_or(|r| limit <= r) => {
            Err(format!("{what}, and LightCraft can use at most {:.1} GB here", gb(limit)))
        }
        (Some(r), _) if need > r => Err(format!("{what}, more than this computer's memory and swap together ({:.1} GB)", gb(r))),
        _ => Ok(()),
    }
}

/// [`admit_decode`] for the file `bytes`, at most `edge` px on the long side, against this process's
/// [`Ceiling`]. A header that can't be read admits it: the decode reports what is wrong with the file.
pub(crate) fn admit_file(bytes: &[u8], edge: usize, reduced_raw: bool) -> Result<(), String> {
    let Some(size) = PhotoSize::from_header(bytes) else { return Ok(()) };
    let jpeg = lightcraft_codecs::sniff(bytes) == Some(lightcraft_codecs::Format::Jpeg);
    admit_decode(size, jpeg, edge, reduced_raw, Ceiling::of_process())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;
    const FULL: usize = usize::MAX;
    const PREVIEW: usize = 2560;

    fn image(w: u32, h: u32) -> PhotoSize {
        PhotoSize::new(w, h, 1 << 20).unwrap()
    }

    /// A raw developed to `w` × `h` from a Bayer sensor a little larger (its masked borders).
    fn raw(w: u32, h: u32) -> PhotoSize {
        let sensor = u64::from(w + 64) * u64::from(h + 32);
        PhotoSize { samples: sensor, active: u64::from(w) * u64::from(h), whole: true, ..image(w, h) }
    }

    fn ram(gb: u64) -> Ceiling {
        Ceiling { ram: Some(gb * GB), ..Ceiling::default() }
    }

    /// Ordinary large photos open, at full size and as a preview, on an 8 GB computer: a 200 MP
    /// raw, a 400 MP panorama, a 300 MP scan, a 100 MP medium-format raw.
    #[test]
    fn ordinary_large_photos_are_admitted() {
        let cases = [("200 MP raw", raw(17_320, 11_547), false), ("100 MP raw", raw(11_664, 8_750), false)];
        let more = [
            ("400 MP panorama", image(40_000, 10_000), false),
            ("300 MP scan", image(20_000, 15_000), false),
            ("JPEG panorama", image(60_000, 8_000), true),
        ];
        for (what, size, jpeg) in cases.into_iter().chain(more) {
            for edge in [FULL, PREVIEW, 256] {
                assert_eq!(admit_decode(size, jpeg, edge, false, ram(8)), Ok(()), "{what} at {edge}");
            }
        }
    }

    /// A picture whose decode alone needs more than the computer's memory and swap (at least twice
    /// its memory) is refused, with a message that names memory and what the photo needs; a larger
    /// computer, or a larger swap, opens it.
    #[test]
    fn a_picture_past_memory_and_swap_is_refused() {
        let huge = image(30_000, 30_000); // 900 MP: a 10.8 GB float picture
        let why = admit_decode(huge, false, FULL, false, ram(4)).unwrap_err();
        assert!(why.contains("memory") && why.contains("30000 × 30000") && why.contains("10.8 GB"), "{why}");
        assert!(admit_decode(huge, false, FULL, false, ram(8)).is_ok(), "within twice the memory");
        assert!(admit_decode(huge, false, FULL, false, Ceiling { swap: Some(2 * GB), ..ram(4) }).is_err(), "a small swap");
        assert!(admit_decode(huge, false, FULL, false, Ceiling { swap: Some(8 * GB), ..ram(4) }).is_ok(), "a large swap");
        assert!(admit_decode(huge, false, FULL, false, ram(32)).is_ok());
        assert!(admit_decode(huge, false, FULL, false, Ceiling::default()).is_ok(), "unknown memory refuses nothing");
    }

    /// The reduced-size preview of a file that can be read smaller is admitted where its full size
    /// is not: a JPEG, and a raw that is binned (or read from a smaller copy kept in the file). A
    /// format decoded at full size first is not.
    #[test]
    fn a_reduced_preview_is_admitted_where_full_size_is_not() {
        let small = ram(2);
        let jpeg = image(30_000, 30_000);
        assert!(admit_decode(jpeg, true, FULL, false, small).is_err());
        assert!(admit_decode(jpeg, true, PREVIEW, false, small).is_ok());
        assert!(admit_decode(jpeg, false, PREVIEW, false, small).is_err(), "a PNG decodes whole first");
        let big_raw = raw(30_000, 20_000);
        assert!(admit_decode(big_raw, false, FULL, false, small).is_err());
        assert!(admit_decode(big_raw, false, PREVIEW, false, small).is_ok(), "binned: the mosaic and a small picture");
        assert!(decode_floor(big_raw, false, PREVIEW, true) < decode_floor(big_raw, false, PREVIEW, false));
    }

    /// A hard address-space limit (`ulimit -v`, a 32-bit or wasm build) is no soft line: a floor
    /// past it is refused even on a computer with plenty of memory, and the message names the limit.
    #[test]
    fn an_address_space_limit_is_a_hard_line() {
        let wasm = Ceiling { address_space: Some(1 << 32), ..Ceiling::default() };
        let gigapixel = image(32_000, 31_000);
        let why = admit_decode(gigapixel, false, FULL, false, wasm).unwrap_err();
        assert!(why.contains("memory") && why.contains("4.3 GB"), "{why}");
        let limited = Ceiling { ram: Some(64 * GB), swap: None, address_space: Some(4 * GB) };
        assert!(admit_decode(image(20_000, 20_000), false, FULL, false, limited).is_err());
        assert!(admit_decode(image(12_000, 8_000), false, FULL, false, limited).is_ok());
        let tighter_ram = Ceiling { ram: Some(GB), swap: None, address_space: Some(4 * GB) };
        let why = admit_decode(image(20_000, 20_000), false, FULL, false, tighter_ram).unwrap_err();
        assert!(why.contains("computer's memory"), "the binding limit is named: {why}");
    }

    /// The floor grows with the picture and a raw's mosaic adds to its picture.
    #[test]
    fn the_floor_follows_the_size() {
        let small = decode_floor(image(4000, 3000), false, FULL, false);
        let big = decode_floor(image(8000, 6000), false, FULL, false);
        assert!(big > small * 3);
        assert!(decode_floor(raw(4000, 3000), false, FULL, false) > small, "the mosaic beside the picture");
        assert!(decode_floor(image(u32::MAX, u32::MAX), false, FULL, false) > 0, "saturates, never wraps");
    }
}
