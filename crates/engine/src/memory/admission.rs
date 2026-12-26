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
//!   swap (or its container's) together, at least twice the memory (swap that grows as needed,
//!   memory compression), and a hard limit on the process's address space (`ulimit -v`, a 32-bit or
//!   wasm build), which nothing can stretch.
//!
//! So a 100–200 megapixel raw, a panorama or a scan opens as before on an ordinary computer
//! (a 200 MP raw's floor is under 3 GB), and a preview of a file that can be reduced while it is read
//! (a JPEG other than CMYK, a raw that may be binned) is admitted at the preview's size, not the
//! original's. A raw that is not binned (no colour mosaic, opcodes defined at full size, a preview
//! more than about half its size) is developed whole, so it is counted whole. What it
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
    /// slowly: the computer's, held to its container's (cgroup v2 `memory.swap.max`). Where it isn't
    /// known (macOS grows its swap as needed), as much again as `ram`.
    pub swap: Option<u64>,
    /// Memory and swap together, as a container's cgroup v1 limits them (`memory.memsw.limit_in_bytes`).
    pub memory_and_swap: Option<u64>,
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
            let container = lightcraft_sysmem::limits::cgroup_swap();
            Ceiling {
                ram: total_ram().map(|b| u64::try_from(b).unwrap_or(u64::MAX)).or(installed.map(|i| i.ram)),
                swap: installed.map(|i| i.swap.min(container.swap.unwrap_or(u64::MAX))),
                memory_and_swap: container.memory_and_swap,
                address_space: lightcraft_sysmem::limits::smaller(lightcraft_sysmem::address_space_limit(), pointer),
            }
        })
    }

    /// Memory and swap together: the most a decode can ever be given short of a hard limit (at
    /// least twice the memory, so a small swap file refuses nothing that opens today).
    fn reachable(self) -> Option<u64> {
        let ram = self.ram?;
        let with_swap = ram.saturating_add(self.swap.unwrap_or(0)).min(self.memory_and_swap.unwrap_or(u64::MAX));
        Some(ram.saturating_mul(2).max(with_swap))
    }
}

/// How a file's pixels are read, as far as its header tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads {
    /// Decoded at full size, then made smaller (PNG, TIFF and the other formats).
    Whole,
    /// A JPEG of `components` colour components: a CMYK one (4) is converted at full size first,
    /// the others while they are read.
    Jpeg { components: u8 },
    /// A raw. `bins`: its mosaic may be binned to a smaller size (a colour mosaic of square pixels, no
    /// opcodes defined at full size left once lens corrections are taken out). `reduced_copy`: it may
    /// be read from a smaller copy of its image kept in the file (a thumbnail of a merged DNG).
    Raw { bins: bool, reduced_copy: bool },
}

/// What a photo's decode holds at once, at the least (bytes), its header read: decoded at most
/// `edge` px on the long side (`usize::MAX`: full size).
/// - a raw: its mosaic's samples, beside the demosaiced picture of its whole active area, or beside
///   the binned picture when a preview may be binned; a raw read from a smaller copy, that copy's
///   picture alone;
/// - a JPEG other than CMYK asked for smaller than it is: the picture of that size (it is reduced
///   while it is read);
/// - any other image: its full-size float picture (it is made smaller after it is decoded).
pub fn decode_floor(size: PhotoSize, reads: Reads, edge: usize) -> u64 {
    let (w, h) = (u64::from(size.width), u64::from(size.height));
    let long = w.max(h).max(1);
    let full = edge as u64 >= long;
    let px = w.saturating_mul(h);
    // the picture whose long side is `to` px (each side rounded, or rounded down, at least a pixel)
    let picture = |to: u64, round: fn(f64) -> f64| {
        let s = to as f64 / long as f64;
        let side = |v: u64| (round(v as f64 * s) as u64).max(1);
        side(w).saturating_mul(side(h))
    };
    let mosaic = size.samples.saturating_mul(SAMPLE_BYTES);
    let developed = mosaic.saturating_add(size.active.max(px).saturating_mul(PICTURE_BYTES));
    match reads {
        Reads::Raw { .. } if full => developed,
        _ if full => px.saturating_mul(PICTURE_BYTES),
        Reads::Raw { reduced_copy: true, .. } => picture(edge as u64, f64::round).saturating_mul(PICTURE_BYTES),
        Reads::Raw { bins, .. } => {
            // binned only by 2 or more, each block keeping at least `bin_need` px of the long side
            let need = crate::files::bin_need(edge) as u64;
            if bins && long / 2 >= need { mosaic.saturating_add(picture(need, f64::floor).saturating_mul(PICTURE_BYTES)) } else { developed }
        }
        Reads::Jpeg { components } if components != 4 => picture(edge as u64, f64::round).saturating_mul(PICTURE_BYTES),
        Reads::Jpeg { .. } | Reads::Whole => px.saturating_mul(PICTURE_BYTES),
    }
}

/// Refuse a decode whose floor ([`decode_floor`]) is more than `ceiling` lets the process ever have
/// (see the module's notes for where the line is and why). Unknown memory refuses nothing.
pub fn admit_decode(size: PhotoSize, reads: Reads, edge: usize, ceiling: Ceiling) -> Result<(), String> {
    let need = decode_floor(size, reads, edge);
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

/// The photo's size and how it is read, from the file's header without decoding pixels; `None`
/// when it can't be read.
fn header(bytes: &[u8], reduced_copy: bool) -> Option<(PhotoSize, Reads)> {
    if lightcraft_raw::probe(bytes).is_some() {
        let info = lightcraft_raw::probe_geometry(bytes).ok()?;
        let bins = info.cfa.is_some()
            && info.cpp == 1
            && (info.pixel_aspect - 1.0).abs() < 0.01
            && info.opcodes.list3.iter().all(|op| op.is_lens_correction());
        return Some((PhotoSize::of_raw(&info, bytes.len() as u64)?, Reads::Raw { bins, reduced_copy }));
    }
    let size = PhotoSize::from_header(bytes)?;
    let reads = match lightcraft_codecs::jpeg_components(bytes) {
        Some(components) => Reads::Jpeg { components },
        None => Reads::Whole,
    };
    Some((size, reads))
}

/// [`admit_decode`] for the file `bytes`, at most `edge` px on the long side, against `ceiling` (the
/// process's: [`Ceiling::of_process`]; `reduced_copy`: a raw may be read from a smaller copy kept in
/// the file). A header that can't be read admits it: the decode reports what is wrong with the file.
pub(crate) fn admit_file(bytes: &[u8], edge: usize, reduced_copy: bool, ceiling: Ceiling) -> Result<(), String> {
    let Some((size, reads)) = header(bytes, reduced_copy) else { return Ok(()) };
    admit_decode(size, reads, edge, ceiling)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;
    const FULL: usize = usize::MAX;
    const PREVIEW: usize = 2560;
    const IMAGE: Reads = Reads::Whole;
    const JPEG: Reads = Reads::Jpeg { components: 3 };
    const CMYK: Reads = Reads::Jpeg { components: 4 };
    const BINS: Reads = Reads::Raw { bins: true, reduced_copy: false };
    const NO_BIN: Reads = Reads::Raw { bins: false, reduced_copy: false };
    const REDUCED_COPY: Reads = Reads::Raw { bins: false, reduced_copy: true };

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
    /// raw, a 400 MP panorama, a 300 MP scan, a 100 MP medium-format raw, binned or not.
    #[test]
    fn ordinary_large_photos_are_admitted() {
        let cases = [("200 MP raw", raw(17_320, 11_547), BINS), ("100 MP raw", raw(11_664, 8_750), NO_BIN)];
        let more = [
            ("400 MP panorama", image(40_000, 10_000), IMAGE),
            ("300 MP scan", image(20_000, 15_000), IMAGE),
            ("JPEG panorama", image(60_000, 8_000), JPEG),
            ("CMYK JPEG", image(12_000, 9_000), CMYK),
        ];
        for (what, size, reads) in cases.into_iter().chain(more) {
            for edge in [FULL, PREVIEW, 256] {
                assert_eq!(admit_decode(size, reads, edge, ram(8)), Ok(()), "{what} at {edge}");
            }
        }
    }

    /// A picture whose decode alone needs more than the computer's memory and swap (at least twice
    /// its memory) is refused, with a message that names memory and what the photo needs; a larger
    /// computer, or a larger swap, opens it.
    #[test]
    fn a_picture_past_memory_and_swap_is_refused() {
        let huge = image(30_000, 30_000); // 900 MP: a 10.8 GB float picture
        let why = admit_decode(huge, IMAGE, FULL, ram(4)).unwrap_err();
        assert!(why.contains("memory") && why.contains("30000 × 30000") && why.contains("10.8 GB"), "{why}");
        assert!(admit_decode(huge, IMAGE, FULL, ram(8)).is_ok(), "within twice the memory");
        assert!(admit_decode(huge, IMAGE, FULL, Ceiling { swap: Some(2 * GB), ..ram(4) }).is_err(), "a small swap");
        assert!(admit_decode(huge, IMAGE, FULL, Ceiling { swap: Some(8 * GB), ..ram(4) }).is_ok(), "a large swap");
        assert!(admit_decode(huge, IMAGE, FULL, ram(32)).is_ok());
        assert!(admit_decode(huge, IMAGE, FULL, Ceiling::default()).is_ok(), "unknown memory refuses nothing");
    }

    /// A container that limits memory and swap together (cgroup v1) gets no more swap than that
    /// leaves, however much the computer has; never less than twice its memory.
    #[test]
    fn a_container_limit_on_memory_and_swap_binds() {
        let huge = image(30_000, 30_000); // 10.8 GB
        let host_swap = Ceiling { swap: Some(32 * GB), ..ram(4) };
        assert!(admit_decode(huge, IMAGE, FULL, host_swap).is_ok());
        assert!(admit_decode(huge, IMAGE, FULL, Ceiling { memory_and_swap: Some(6 * GB), ..host_swap }).is_err());
        let twice = Ceiling { memory_and_swap: Some(5 * GB), ..ram(6) };
        assert!(admit_decode(huge, IMAGE, FULL, twice).is_ok(), "at least twice the memory");
    }

    /// The reduced-size preview of a file that can be read smaller is admitted where its full size
    /// is not: a JPEG, and a raw that is binned (or read from a smaller copy kept in the file). A
    /// format decoded at full size first is not, and neither is a CMYK JPEG or a raw that is not binned.
    #[test]
    fn a_reduced_preview_is_admitted_where_full_size_is_not() {
        let small = ram(2);
        let jpeg = image(30_000, 30_000);
        assert!(admit_decode(jpeg, JPEG, FULL, small).is_err());
        assert!(admit_decode(jpeg, JPEG, PREVIEW, small).is_ok());
        assert!(admit_decode(jpeg, IMAGE, PREVIEW, small).is_err(), "a PNG decodes whole first");
        assert!(admit_decode(jpeg, CMYK, PREVIEW, small).is_err(), "a CMYK JPEG is converted whole first");
        let big_raw = raw(30_000, 20_000);
        assert!(admit_decode(big_raw, BINS, FULL, small).is_err());
        assert!(admit_decode(big_raw, BINS, PREVIEW, small).is_ok(), "binned: the mosaic and a small picture");
        assert!(admit_decode(big_raw, NO_BIN, PREVIEW, small).is_err(), "not binned: developed whole, then fitted");
        assert!(decode_floor(big_raw, REDUCED_COPY, PREVIEW) < decode_floor(big_raw, BINS, PREVIEW));
    }

    /// A raw is only binned by 2 or more: a preview more than about half its size is developed whole
    /// and counted so. A binned preview counts no more than binning makes.
    #[test]
    fn a_raw_preview_counts_what_its_development_holds() {
        let r = raw(4000, 3000);
        assert_eq!(decode_floor(r, BINS, PREVIEW), decode_floor(r, BINS, FULL), "2560 of 4000 px: not binned");
        assert!(decode_floor(r, BINS, 1000) < decode_floor(r, BINS, FULL));
        assert_eq!(decode_floor(r, NO_BIN, 1000), decode_floor(r, NO_BIN, FULL));
        // binned by 4 to 2500 px for a 2560 px preview: no more than the mosaic and that picture
        let r = raw(10_000, 6_000);
        let binned = (10_000u64 / 4) * (6_000 / 4) * PICTURE_BYTES;
        assert!(decode_floor(r, BINS, PREVIEW) <= r.samples * SAMPLE_BYTES + binned);
    }

    /// A hard address-space limit (`ulimit -v`, a 32-bit or wasm build) is no soft line: a floor
    /// past it is refused even on a computer with plenty of memory, and the message names the limit.
    #[test]
    fn an_address_space_limit_is_a_hard_line() {
        let wasm = Ceiling { address_space: Some(1 << 32), ..Ceiling::default() };
        let gigapixel = image(32_000, 31_000);
        let why = admit_decode(gigapixel, IMAGE, FULL, wasm).unwrap_err();
        assert!(why.contains("memory") && why.contains("4.3 GB"), "{why}");
        let limited = Ceiling { ram: Some(64 * GB), address_space: Some(4 * GB), ..Ceiling::default() };
        assert!(admit_decode(image(20_000, 20_000), IMAGE, FULL, limited).is_err());
        assert!(admit_decode(image(12_000, 8_000), IMAGE, FULL, limited).is_ok());
        let tighter_ram = Ceiling { ram: Some(GB), address_space: Some(4 * GB), ..Ceiling::default() };
        let why = admit_decode(image(20_000, 20_000), IMAGE, FULL, tighter_ram).unwrap_err();
        assert!(why.contains("computer's memory"), "the binding limit is named: {why}");
    }

    /// The floor grows with the picture and a raw's mosaic adds to its picture.
    #[test]
    fn the_floor_follows_the_size() {
        let small = decode_floor(image(4000, 3000), IMAGE, FULL);
        let big = decode_floor(image(8000, 6000), IMAGE, FULL);
        assert!(big > small * 3);
        assert!(decode_floor(raw(4000, 3000), BINS, FULL) > small, "the mosaic beside the picture");
        assert!(decode_floor(image(u32::MAX, u32::MAX), IMAGE, FULL) > 0, "saturates, never wraps");
    }
}
