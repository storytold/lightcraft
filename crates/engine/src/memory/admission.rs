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
//!   swap (or its container's) together, at least twice the memory (memory compression) unless a
//!   container limits memory and swap together; nothing on memory alone where the swap isn't known
//!   (macOS grows it as needed); and a hard limit on the process's address space (`ulimit -v`, a
//!   32-bit or wasm build): those nothing can stretch.
//!
//! So a 100–200 megapixel raw, a panorama or a scan opens as before on an ordinary computer
//! (a 200 MP raw's floor is under 3 GB). A preview is admitted as the loader will read it, decided by
//! the loader's own code from the header ([`Reads`]): a raw binned, or developed whole (in its
//! default crop alone where the developer demosaics only that), as [`crate::files::bin_factor`]
//! chooses, a JPEG decoded reduced or whole and converted fitted or whole as its decoder chooses, a
//! HEIF or an AVIF on the canvas it is coded at before its crop. A raw is decoded once: its samples are
//! held to the ceiling by its decoder, which counts what its header declares before it unpacks any
//! ([`Ceiling::raw_samples`]; no header is read before the decode, as a few formats' header reads
//! unpack the samples themselves), and what is developed from them is admitted after, from what was
//! decoded, so that a raw that can't be decoded (damaged, a variant not supported yet) still shows
//! its embedded preview unless its samples alone can't fit. A smaller
//! copy of the picture kept in the file, which the decoder picks and whose size the header doesn't
//! tell (a merged DNG's reduced copy, a HEIF's thumbnail), is read only when its decoder finds it
//! within what the ceiling holds, before reading it, and a raw's copy is then priced as a whole raw
//! is; a copy refused at that price is an error, not traded for the larger picture.
//! What it does not catch: a photo whose floor fits but whose render later needs more than the
//! computer has (the renderer has no error channel for an allocation that fails yet).

use super::total_ram;
use crate::merge::PhotoSize;
use lightcraft_sysmem::limits::{CgroupSwap, Installed, smaller};

/// Bytes a pixel of a decoded picture takes (linear RGB, 32-bit float: the frame every decode ends in).
const PICTURE_BYTES: u64 = 12;
/// Bytes a raw's sensor sample takes at the least while the raw is decoded (16-bit).
const SAMPLE_BYTES: u64 = 2;
/// Bytes a sample of a raw's normalized copy takes (32-bit float: [`Normalizes`]).
const NORMALIZED_BYTES: u64 = 4;
/// Bytes a pixel of a binned raw takes: its float picture and its clip mask.
const BINNED_BYTES: u64 = PICTURE_BYTES + 1;
/// Bytes a sample of a smaller copy of a raw kept in the file takes at the least while it is decoded and developed, as a
/// whole raw's is priced: the sample, and its share of the float pixel developed from it. The decoder keeps only copies
/// of a linear (demosaiced) image, with no CFA, so none is binned or demosaiced in a window: each is developed whole, a
/// pixel of 1 to 4 samples (the decoder refuses more). A copy past what the ceiling holds at this price can't be held
/// whatever its samples per pixel; one within it is priced by its own once its header is read ([`admit_raw`]).
const COPY_SAMPLE_BYTES: u64 = SAMPLE_BYTES + PICTURE_BYTES / 4;
/// Bytes a pixel of an image's embedded thumbnail takes at most while it is decoded: 16-bit RGBA samples, a
/// float copy of them (an HDR one is made linear), the float picture and its alpha.
const COPY_PIXEL_BYTES: u64 = 8 + 16 + PICTURE_BYTES + 4;

/// The most memory this process can ever have (bytes), whatever is free now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ceiling {
    /// The computer's memory, or its container's limit when smaller ([`total_ram`]; on Windows,
    /// where that is not known, the installed memory: [`lightcraft_sysmem::installed_memory`]).
    pub ram: Option<u64>,
    /// The swap beside it (Linux, Windows, FreeBSD), which lets a process use more than the memory it has,
    /// slowly: the computer's, held to its container's (cgroup v2 `memory.swap.max`). Where it isn't
    /// known (macOS grows its swap as needed), memory alone refuses nothing: only the hard limits below do.
    pub swap: Option<u64>,
    /// A hard limit on memory and swap together, which nothing stretches: a container's (cgroup v1
    /// `memory.memsw.limit_in_bytes`; cgroup v2: its memory limit, `ram`, plus `memory.swap.max`).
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
            Ceiling::new(
                total_ram().map(|b| u64::try_from(b).unwrap_or(u64::MAX)),
                lightcraft_sysmem::installed_memory(),
                lightcraft_sysmem::limits::cgroup_swap(),
                smaller(lightcraft_sysmem::address_space_limit(), pointer),
            )
        })
    }

    /// From the process's memory (`ram`: held to its container's limit), the computer's installed memory and
    /// swap, its container's swap limits and its address-space limit.
    fn new(ram: Option<u64>, installed: Option<Installed>, container: CgroupSwap, address_space: Option<u64>) -> Ceiling {
        let ram = ram.or(installed.map(|i| i.ram));
        // a v2 container's swap limit binds memory and swap together: it can't borrow more memory instead
        let v2 = container.swap.zip(ram).map(|(swap, ram)| ram.saturating_add(swap));
        Ceiling {
            ram,
            swap: installed.map(|i| i.swap.min(container.swap.unwrap_or(u64::MAX))),
            memory_and_swap: smaller(container.memory_and_swap, v2),
            address_space,
        }
    }

    /// Memory and swap together: the most a decode can ever be given short of an address-space limit (at
    /// least twice the memory, so a small swap file refuses nothing that opens today, but never past a hard
    /// limit on memory and swap together). With the swap unknown, only that hard limit, if any.
    fn reachable(self) -> Option<u64> {
        let (Some(ram), Some(swap)) = (self.ram, self.swap) else { return self.memory_and_swap };
        let soft = ram.saturating_mul(2).max(ram.saturating_add(swap));
        Some(soft.min(self.memory_and_swap.unwrap_or(u64::MAX)))
    }

    /// How many things of `bytes` each a decode can ever hold (`u64::MAX`: memory unknown).
    fn holds(self, bytes: u64) -> u64 {
        smaller(self.reachable(), self.address_space).map_or(u64::MAX, |room| room / bytes.max(1))
    }

    /// The most samples a raw's decoder may unpack (`lightcraft_raw::decode_within`): it refuses a raw that declares
    /// more before unpacking any, as their 16-bit samples alone can't be held ([`samples_refused`]). The decoder's own
    /// limit is lower unless the ceiling is under about 2 GB.
    pub(crate) fn raw_samples(self) -> usize {
        usize::try_from(self.holds(SAMPLE_BYTES)).unwrap_or(usize::MAX)
    }

    /// The most samples a smaller copy of a raw kept in the file may hold to be decoded instead of the
    /// whole raw: its decoder refuses a larger one before reading it (`lightcraft_raw::decode_reduced_within`).
    pub(crate) fn raw_copy_samples(self) -> usize {
        usize::try_from(self.holds(COPY_SAMPLE_BYTES)).unwrap_or(usize::MAX)
    }

    /// The most pixels an image's embedded thumbnail may have to be decoded instead of the image: its
    /// decoder refuses a larger one before reading it, whether or not the image itself is admitted
    /// (`lightcraft_codecs::decode_within`).
    pub(crate) fn image_copy_pixels(self) -> u64 {
        self.holds(COPY_PIXEL_BYTES)
    }
}

/// How a file's pixels are read for a request, as the loader will choose from the file's header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reads {
    /// Decoded at full size, then made smaller (PNG, TIFF and the other formats).
    Whole,
    /// Decoded at full size on a canvas of this many bytes at the size it is coded, which the file's own crop and turns
    /// then make the picture its header tells (a HEIF, an AVIF: [`lightcraft_codecs::decode_canvas_bytes`]), then made smaller.
    Coded(u64),
    /// A JPEG, holding these buffers ([`lightcraft_codecs::jpeg_decode_buffers`]: a reduced decode, a picture
    /// fitted while it is converted, or the whole frame).
    Jpeg(lightcraft_codecs::DecodeBuffers),
    /// A raw binned into a picture of this many pixels (the area [`lightcraft_raw::binned_area`] reads for the factor
    /// [`crate::files::bin_factor`] chooses from its header: its default crop, not its whole active area), or (`None`)
    /// developed whole; with the copy its opcode lists 1 and 2 make it normalize first ([`Normalizes`]), if it has them.
    /// `window`: developed whole, a Bayer mosaic demosaiced only in its default crop of this many pixels, beside the
    /// float copy of its active area it is demosaiced from (the developer's AHD window, at more than 600 px when no
    /// opcode list 3 is left), `None` otherwise.
    Raw { binned: Option<u64>, window: Option<u64>, lists: Option<Normalizes> },
}

/// What a raw with opcode lists 1 or 2 holds beside its mosaic while it is developed
/// (`lightcraft_raw::RawImage::normalized`): a float copy of its active area, which a binning reads while it fills its
/// picture, and while list 1 is applied a float copy of its whole sensor beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Normalizes {
    /// The samples of its active area.
    pub area: u64,
    /// The samples of its whole sensor when it has an opcode list 1, else 0.
    pub sensor: u64,
}

/// What a photo's decode holds at once, at the least (bytes), its header read:
/// - a raw: its mosaic's samples, beside the demosaiced picture of its whole active area (or, the lower when its
///   default crop alone is demosaiced, beside the float copy of its active area and the picture of its crop), or beside
///   the picture binned from it and the normalized copy the binning reads; or, while its opcode list 1 is applied,
///   beside its normalized copy and a float copy of its sensor ([`Normalizes`]);
/// - a JPEG: its decoded samples beside what the decoder holds to make them, or later beside the float picture
///   they are converted to ([`Reads::Jpeg`]);
/// - any other image: its full-size float picture (it is made smaller after it is decoded), or the canvas it is decoded
///   on at its coded size when that is larger ([`Reads::Coded`]).
pub fn decode_floor(size: PhotoSize, reads: Reads) -> u64 {
    let px = u64::from(size.width).saturating_mul(u64::from(size.height));
    let mosaic = size.samples.saturating_mul(SAMPLE_BYTES);
    let active = size.active.max(px);
    match reads {
        Reads::Raw { binned, window, lists } => {
            let area = lists.map_or(0, |l| l.area.saturating_mul(NORMALIZED_BYTES));
            // list 1 is applied to a float copy of the sensor, held while the normalized copy is made from it
            let sensor = lists.map_or(0, |l| l.sensor.saturating_mul(NORMALIZED_BYTES));
            let normalizing = if sensor > 0 { sensor.saturating_add(area) } else { 0 };
            let developing = match binned {
                None => {
                    let whole = active.saturating_mul(PICTURE_BYTES);
                    // (the lower of the two: a floor whichever way the developer takes)
                    let windowed = window.map(|crop| active.saturating_mul(NORMALIZED_BYTES).saturating_add(crop.saturating_mul(PICTURE_BYTES)));
                    windowed.map_or(whole, |w| w.min(whole))
                }
                // the binning reads the normalized copy (when the lists make one) while it fills its picture and mask
                Some(binned) => area.saturating_add(binned.saturating_mul(BINNED_BYTES)),
            };
            mosaic.saturating_add(developing.max(normalizing))
        }
        Reads::Jpeg(b) => b.samples.saturating_add(b.decoding.max(b.picture.saturating_mul(PICTURE_BYTES))),
        Reads::Whole => px.saturating_mul(PICTURE_BYTES),
        Reads::Coded(canvas) => px.saturating_mul(PICTURE_BYTES).max(canvas),
    }
}

/// Refuse a decode whose floor ([`decode_floor`]) is more than `ceiling` lets the process ever have
/// (see the module's notes for where the line is and why). Unknown memory refuses nothing.
pub fn admit_decode(size: PhotoSize, reads: Reads, ceiling: Ceiling) -> Result<(), String> {
    let need = decode_floor(size, reads);
    let reachable = ceiling.reachable();
    let gb = |b: u64| b as f64 / 1e9;
    let what = format!("not enough memory to open this {} × {} photo: it needs at least {:.1} GB", size.width, size.height, gb(need));
    match (reachable, ceiling.address_space) {
        (_, Some(limit)) if need > limit && reachable.is_none_or(|r| limit <= r) => {
            Err(format!("{what}, and LightCraft can use at most {:.1} GB here", gb(limit)))
        }
        (Some(r), _) if need > r => Err(format!("{what}, more than LightCraft can ever get from this computer's memory and swap ({:.1} GB)", gb(r))),
        _ => Ok(()),
    }
}

/// The photo's size and how it is read at most `edge` px on the long side, from the file's header without
/// decoding pixels; `None` when it can't be read, and for a raw: a raw is never priced from a header read before its
/// decode (a few formats' header reads unpack its samples themselves); its samples are held by its decoder's own cap
/// ([`Ceiling::raw_samples`]) and what is developed from them is admitted from what was decoded ([`admit_raw`]).
fn header(bytes: &[u8], edge: usize) -> Option<(PhotoSize, Reads)> {
    if lightcraft_raw::probe(bytes).is_some() {
        return None;
    }
    image_header(bytes, edge)
}

/// [`header`] of `bytes` read as an image, also when they are a raw's (the stand-in its embedded preview is read from:
/// [`admit_image`]).
fn image_header(bytes: &[u8], edge: usize) -> Option<(PhotoSize, Reads)> {
    let size = PhotoSize::of_image(bytes)?;
    let reads = match lightcraft_codecs::jpeg_decode_buffers(bytes, crate::files::fit_box(edge)) {
        Some(buffers) => Reads::Jpeg(buffers),
        None => lightcraft_codecs::decode_canvas_bytes(bytes).map_or(Reads::Whole, Reads::Coded),
    };
    Some((size, reads))
}

/// [`header`] of a raw whose header `info` was read from a file of `file` bytes.
fn raw_header(info: &lightcraft_raw::RawInfo, file: u64, edge: usize) -> Option<(PhotoSize, Reads)> {
    // binned as the loader bins it: the same selector, once lens corrections (applied later) are taken out, over the
    // area the binning reads (the selector only picks a factor that area gives blocks for)
    let no_list3 = info.opcodes.list3.iter().all(|op| op.is_lens_correction());
    let binned = no_list3
        .then(|| crate::files::header_bin_factor(info, edge))
        .flatten()
        .and_then(|k| lightcraft_raw::binned_area(info.crop, info.active_area, k))
        .map(|(_, w, h)| (w as u64).saturating_mul(h as u64));
    // developed whole with AHD (the loader's choice past 600 px), a Bayer mosaic is demosaiced in its default crop alone
    // (craft-develop's `ahd_window`, which needs no opcode list 3 and a mosaic of at least 4 × 4)
    let a = info.active_area;
    let bayer = info.cpp == 1 && info.cfa.as_ref().is_some_and(|c| c.is_bayer()) && a.width >= 4 && a.height >= 4;
    let window = (binned.is_none() && edge > 600 && no_list3 && bayer).then(|| {
        let c = info.crop.clipped(a.width, a.height);
        let (w, h) = if c.width == 0 || c.height == 0 { (a.width, a.height) } else { (c.width, c.height) };
        (w as u64).saturating_mul(h as u64)
    });
    // normalized first when it has opcode lists 1 or 2 (both developments do: binned and whole)
    let o = &info.opcodes;
    let lists = (!o.list1.is_empty() || !o.list2.is_empty()).then(|| {
        let samples = |w: usize, h: usize| (w as u64).saturating_mul(h as u64).saturating_mul(info.cpp.max(1) as u64);
        let sensor = if o.list1.is_empty() { 0 } else { samples(info.width, info.height) };
        Normalizes { area: samples(info.active_area.width, info.active_area.height), sensor }
    });
    Some((PhotoSize::of_raw(info, file)?, Reads::Raw { binned, window, lists }))
}

/// The error for a raw whose decoder refused it within [`Ceiling::raw_samples`] before unpacking its samples: they alone
/// need more than `ceiling` lets the process ever have.
pub(crate) fn samples_refused(ceiling: Ceiling) -> String {
    let room = smaller(ceiling.reachable(), ceiling.address_space).unwrap_or(u64::MAX);
    format!("not enough memory to open this raw photo: its samples alone need more than LightCraft can ever get here ({:.1} GB)", room as f64 / 1e9)
}

/// [`admit_file`] for a raw (or a smaller copy of it kept in the file) already decoded from a file of `file` bytes, from
/// its decoded header `info` ([`lightcraft_raw::RawImage::info`], which equals what its header probe reads), before
/// anything is developed from it.
pub(crate) fn admit_raw(info: &lightcraft_raw::RawInfo, file: u64, edge: usize, ceiling: Ceiling) -> Result<(), String> {
    let Some((size, reads)) = raw_header(info, file, edge) else { return Ok(()) };
    admit_decode(size, reads, ceiling)
}

/// [`admit_decode`] for the whole picture of the file `bytes` (not a smaller copy of it kept in the file:
/// [`Ceiling::raw_copy_samples`], [`Ceiling::image_copy_pixels`]), at most `edge` px on the long side,
/// against `ceiling` (the process's: [`Ceiling::of_process`]). A header that can't be read admits it: the
/// decode reports what is wrong with the file. A raw is admitted here too: [`admit_raw`] prices it once decoded.
pub(crate) fn admit_file(bytes: &[u8], edge: usize, ceiling: Ceiling) -> Result<(), String> {
    let Some((size, reads)) = header(bytes, edge) else { return Ok(()) };
    admit_decode(size, reads, ceiling)
}

/// [`admit_file`] of `bytes` read as an image, also when they are a raw's: the picture a raw that can't be decoded shows
/// instead (its embedded preview, or the file read as the TIFF it is), before that is decoded.
pub(crate) fn admit_image(bytes: &[u8], edge: usize, ceiling: Ceiling) -> Result<(), String> {
    let Some((size, reads)) = image_header(bytes, edge) else { return Ok(()) };
    admit_decode(size, reads, ceiling)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;
    const IMAGE: Reads = Reads::Whole;
    const NO_BIN: Reads = Reads::Raw { binned: None, window: None, lists: None };

    fn image(w: u32, h: u32) -> PhotoSize {
        PhotoSize::new(w, h, 1 << 20).unwrap()
    }

    /// A raw developed to `w` × `h` from a Bayer sensor a little larger (its masked borders).
    fn raw(w: u32, h: u32) -> PhotoSize {
        let sensor = u64::from(w + 64) * u64::from(h + 32);
        PhotoSize { samples: sensor, active: u64::from(w) * u64::from(h), whole: true, ..image(w, h) }
    }

    /// An 8-bit JPEG of `components` decoded whole, its picture `picture` px.
    fn jpeg(size: PhotoSize, components: u64, picture: u64) -> Reads {
        let px = u64::from(size.width) * u64::from(size.height);
        Reads::Jpeg(lightcraft_codecs::DecodeBuffers { samples: px * components, picture, decoding: 0 })
    }

    /// A computer with `gb` of memory and no swap.
    fn ram(gb: u64) -> Ceiling {
        Ceiling { ram: Some(gb * GB), swap: Some(0), ..Ceiling::default() }
    }

    /// Ordinary large photos open, at full size and as a preview, on an 8 GB computer: a 200 MP
    /// raw, a 400 MP panorama, a 300 MP scan, a 100 MP medium-format raw, binned or not.
    #[test]
    fn ordinary_large_photos_are_admitted() {
        let (big, medium) = (raw(17_320, 11_547), raw(11_664, 8_750));
        let (pano, cmyk) = (image(60_000, 8_000), image(12_000, 9_000));
        let cases = [
            ("200 MP raw", big, NO_BIN),
            ("200 MP raw, binned", big, Reads::Raw { binned: Some(big.active / 16), window: None, lists: None }),
            ("100 MP raw", medium, NO_BIN),
            ("400 MP panorama", image(40_000, 10_000), IMAGE),
            ("300 MP scan", image(20_000, 15_000), IMAGE),
            ("JPEG panorama", pano, jpeg(pano, 3, 480_000_000)),
            ("CMYK JPEG", cmyk, jpeg(cmyk, 4, 108_000_000)),
        ];
        for (what, size, reads) in cases {
            assert_eq!(admit_decode(size, reads, ram(8)), Ok(()), "{what}");
        }
    }

    /// A picture whose decode alone needs more than the computer's memory and swap (at least twice
    /// its memory) is refused, with a message that names memory and what the photo needs; a larger
    /// computer, or a larger swap, opens it.
    #[test]
    fn a_picture_past_memory_and_swap_is_refused() {
        let huge = image(30_000, 30_000); // 900 MP: a 10.8 GB float picture
        let why = admit_decode(huge, IMAGE, ram(4)).unwrap_err();
        assert!(why.contains("memory") && why.contains("30000 × 30000") && why.contains("10.8 GB"), "{why}");
        // the 8 GB is what LightCraft can get (twice a 4 GB memory with no swap), not memory and swap the computer has
        assert!(why.contains("8.0 GB") && why.contains("LightCraft can ever get") && !why.contains("together"), "{why}");
        assert!(admit_decode(huge, IMAGE, ram(8)).is_ok(), "within twice the memory");
        assert!(admit_decode(huge, IMAGE, Ceiling { swap: Some(2 * GB), ..ram(4) }).is_err(), "a small swap");
        assert!(admit_decode(huge, IMAGE, Ceiling { swap: Some(8 * GB), ..ram(4) }).is_ok(), "a large swap");
        assert!(admit_decode(huge, IMAGE, ram(32)).is_ok());
        assert!(admit_decode(huge, IMAGE, Ceiling::default()).is_ok(), "unknown memory refuses nothing");
    }

    /// A container's hard limit on memory and swap together binds, however much swap the computer has,
    /// and twice the memory doesn't stretch it: cgroup v1's, and cgroup v2's memory limit plus its
    /// `memory.swap.max` (0: none at all).
    #[test]
    fn a_container_limit_on_memory_and_swap_binds() {
        let huge = image(30_000, 30_000); // 10.8 GB
        let host_swap = Ceiling { swap: Some(32 * GB), ..ram(4) };
        assert!(admit_decode(huge, IMAGE, host_swap).is_ok());
        assert!(admit_decode(huge, IMAGE, Ceiling { memory_and_swap: Some(6 * GB), ..host_swap }).is_err(), "v1");
        let six = image(25_000, 20_000); // 6 GB: within twice the memory, past the hard limit
        assert!(admit_decode(six, IMAGE, ram(4)).is_ok());
        assert!(admit_decode(six, IMAGE, Ceiling { memory_and_swap: Some(5 * GB), ..ram(4) }).is_err(), "not twice the memory");
        // cgroup v2: a 4 GB container on a computer with 32 GB of swap
        let installed = Some(Installed { ram: 64 * GB, swap: 32 * GB });
        let v2 = |swap| Ceiling::new(Some(4 * GB), installed, CgroupSwap { swap, memory_and_swap: None }, None);
        assert!(admit_decode(six, IMAGE, v2(Some(0))).is_err(), "no swap at all: the container's memory alone");
        assert!(admit_decode(six, IMAGE, v2(Some(GB))).is_err(), "a small swap limit");
        assert!(admit_decode(six, IMAGE, v2(Some(4 * GB))).is_ok());
        assert!(admit_decode(huge, IMAGE, v2(None)).is_ok(), "no swap limit: the computer's swap");
    }

    /// A raw's floor is its development's: binned, the mosaic and a picture of a k-th the size, no more
    /// than developed whole.
    #[test]
    fn a_binned_raw_counts_its_binned_picture() {
        let r = raw(10_000, 6_000);
        let whole = decode_floor(r, NO_BIN);
        let binned = decode_floor(r, Reads::Raw { binned: Some((10_000 / 4) * (6_000 / 4)), window: None, lists: None });
        assert!(binned < whole);
        assert!(binned <= r.samples * SAMPLE_BYTES + (10_000 / 4) * (6_000 / 4) * BINNED_BYTES);
        assert!(binned > r.samples * SAMPLE_BYTES, "the mosaic is held beside it");
    }

    /// A hard address-space limit (`ulimit -v`, a 32-bit or wasm build) is no soft line: a floor
    /// past it is refused even on a computer with plenty of memory, and the message names the limit.
    #[test]
    fn an_address_space_limit_is_a_hard_line() {
        let wasm = Ceiling { address_space: Some(1 << 32), ..Ceiling::default() };
        let gigapixel = image(32_000, 31_000);
        let why = admit_decode(gigapixel, IMAGE, wasm).unwrap_err();
        assert!(why.contains("memory") && why.contains("4.3 GB"), "{why}");
        let limited = Ceiling { ram: Some(64 * GB), address_space: Some(4 * GB), ..Ceiling::default() };
        assert!(admit_decode(image(20_000, 20_000), IMAGE, limited).is_err());
        assert!(admit_decode(image(12_000, 8_000), IMAGE, limited).is_ok());
        let tighter_ram = Ceiling { ram: Some(GB), swap: Some(0), address_space: Some(4 * GB), ..Ceiling::default() };
        let why = admit_decode(image(20_000, 20_000), IMAGE, tighter_ram).unwrap_err();
        assert!(why.contains("computer's memory"), "the binding limit is named: {why}");
    }

    /// The floor grows with the picture and a raw's mosaic adds to its picture.
    #[test]
    fn the_floor_follows_the_size() {
        let small = decode_floor(image(4000, 3000), IMAGE);
        let big = decode_floor(image(8000, 6000), IMAGE);
        assert!(big > small * 3);
        assert!(decode_floor(raw(4000, 3000), NO_BIN) > small, "the mosaic beside the picture");
        assert!(decode_floor(image(u32::MAX, u32::MAX), IMAGE) > 0, "saturates, never wraps");
    }

    /// [`super::header`], and for a raw its price from its header (which the loader never reads before its decode:
    /// it admits what was decoded, [`admit_raw`], priced the same way).
    fn header(bytes: &[u8], edge: usize) -> Option<(PhotoSize, Reads)> {
        match lightcraft_raw::probe(bytes) {
            Some(_) => raw_header(&lightcraft_raw::probe_geometry(bytes).ok()?, bytes.len() as u64, edge),
            None => super::header(bytes, edge),
        }
    }

    /// The floor of the file `bytes` read at most `edge` px long, as its header says the loader reads it.
    fn floor_of(bytes: &[u8], edge: usize) -> u64 {
        let (size, reads) = header(bytes, edge).unwrap();
        decode_floor(size, reads)
    }

    /// [`admit_decode`] of the file `bytes` at its [`floor_of`].
    fn admit_header(bytes: &[u8], edge: usize, ceiling: Ceiling) -> Result<(), String> {
        let (size, reads) = header(bytes, edge).unwrap();
        admit_decode(size, reads, ceiling)
    }

    /// A ceiling whose memory and swap together are `bytes` (twice a memory of half of it, no swap).
    fn holding(bytes: u64) -> Ceiling {
        Ceiling { ram: Some(bytes / 2), swap: Some(0), ..Ceiling::default() }
    }

    /// A `w` × `h` mosaic DNG of `cfa`, mid grey.
    fn mosaic_dng(w: usize, h: usize, cfa: lightcraft_raw::Cfa) -> Vec<u8> {
        mosaic_dng_cropped(w, h, cfa, lightcraft_raw::Rect::new(0, 0, w, h))
    }

    /// [`mosaic_dng`] with the default crop `crop`.
    fn mosaic_dng_cropped(w: usize, h: usize, cfa: lightcraft_raw::Cfa, crop: lightcraft_raw::Rect) -> Vec<u8> {
        mosaic_dng_with(w, h, cfa, crop, lightcraft_raw::OpcodeLists::default())
    }

    /// [`mosaic_dng_cropped`] with the opcode lists `opcodes`.
    fn mosaic_dng_with(w: usize, h: usize, cfa: lightcraft_raw::Cfa, crop: lightcraft_raw::Rect, opcodes: lightcraft_raw::OpcodeLists) -> Vec<u8> {
        use lightcraft_raw::*;
        let raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16(vec![4000; w * h]),
            cfa: Some(cfa),
            bits: 14,
            black: BlackLevel::uniform(256.0),
            white: vec![16000.0],
            active_area: Rect::new(0, 0, w, h),
            crop,
            orientation: Orientation::Normal,
            color: ColorData { as_shot_neutral: Some([0.5, 1.0, 0.7]), ..Default::default() },
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes,
            metadata: Default::default(),
            lens_metadata: Default::default(),
        };
        write_dng(&raw, &DngWriteOptions::default()).unwrap()
    }

    /// A raw is priced as the loader bins it, by the loader's own choice: an X-Trans sensor bins only by 3, so
    /// a preview a 2× binning would serve but a 3× one would make too small is developed whole, and counted
    /// so, where a Bayer sensor of the same size bins by 2.
    #[test]
    fn a_raw_preview_is_priced_as_the_loader_bins_it() {
        // 200 px long, a 100 px preview: 2× keeps 100 px (at least 90 asked), 3× 66 (at least 75 asked)
        let (bayer, xtrans) =
            (mosaic_dng(200, 150, lightcraft_raw::Cfa::bayer("RGGB").unwrap()), mosaic_dng(200, 150, lightcraft_raw::Cfa::xtrans()));
        let bins = |bytes: &[u8]| crate::files::bin_factor(&lightcraft_raw::decode(bytes).unwrap(), 100);
        assert_eq!((bins(&bayer), bins(&xtrans)), (Some(2), None), "what the loader does");
        assert!(floor_of(&xtrans, 100) > floor_of(&bayer, 100));
        assert_eq!(floor_of(&xtrans, 100), floor_of(&xtrans, usize::MAX), "developed whole, counted whole");
        // a ceiling between the two: the Bayer preview is admitted and loads, the X-Trans one is refused
        let between = holding(floor_of(&bayer, 100) + (floor_of(&xtrans, 100) - floor_of(&bayer, 100)) / 2);
        assert!(crate::files::load_vec_reduced_within(bayer, 100, between).is_ok());
        let why = crate::files::load_vec_reduced_within(xtrans, 100, between).map(|_| ()).unwrap_err();
        assert!(why.contains("memory"), "{why}");
    }

    /// A binned raw is priced from the area the binning reads, its default crop, not its whole active area: a
    /// preview of a raw whose crop is a sixteenth of its sensor loads under a ceiling that holds that, and not the
    /// sensor's area binned.
    #[test]
    fn a_binned_raw_is_priced_from_its_default_crop() {
        let crop = lightcraft_raw::Rect::new(150, 110, 100, 75);
        let bytes = mosaic_dng_cropped(400, 300, lightcraft_raw::Cfa::bayer("RGGB").unwrap(), crop);
        let raw = lightcraft_raw::decode(&bytes).unwrap();
        assert_eq!(raw.crop, crop, "the fixture keeps its crop");
        assert_eq!(crate::files::bin_factor(&raw, 50), Some(2), "what the loader does");
        let (mosaic, active) = (400 * 300 * SAMPLE_BYTES, 400 * 300);
        // the 50 × 37 binned picture of the crop beside the mosaic, well under the active area binned
        assert_eq!(floor_of(&bytes, 50), mosaic + 50 * 37 * BINNED_BYTES);
        let from_active = mosaic + active / 4 * BINNED_BYTES;
        assert!(floor_of(&bytes, 50) < from_active);
        let between = holding((floor_of(&bytes, 50) + from_active) / 2);
        assert!(admit_header(&bytes, 50, between).is_ok());
        assert!(crate::files::load_vec_reduced_within(bytes, 50, between).is_ok(), "the binned preview loads");
    }

    /// A full-size Bayer raw whose default crop is much smaller than its active area is priced as the developer holds it:
    /// the float copy of its active area and the AHD window of its crop beside the mosaic, the lower of that and the
    /// whole area's picture. It loads under a ceiling just above that and is refused just below it; a preview developed
    /// whole with bilinear demosaicing, an X-Trans sensor or a crop near the whole area keep the whole area's price.
    #[test]
    fn a_full_size_bayer_raw_is_priced_by_the_window_it_demosaics() {
        use lightcraft_raw::{Cfa, Rect};
        let crop = Rect::new(150, 110, 100, 75);
        let bytes = mosaic_dng_cropped(400, 300, Cfa::bayer("RGGB").unwrap(), crop);
        let (mosaic, active) = (400 * 300 * SAMPLE_BYTES, 400 * 300);
        let held = mosaic + active * NORMALIZED_BYTES + 100 * 75 * PICTURE_BYTES;
        assert_eq!(floor_of(&bytes, usize::MAX), held, "the review's case: 0.81 MB held, not 1.68 MB");
        assert_eq!(floor_of(&bytes, 4000), held, "any edge past 600 px develops with AHD");
        // both sides of what it holds, at full size (export) and at the size of a 1:1 view
        for edge in [usize::MAX, 4000] {
            assert!(crate::files::load_vec_within(bytes.clone(), edge, holding(held + 2)).is_ok(), "{edge}: as before");
            let why = crate::files::load_vec_within(bytes.clone(), edge, holding(held - 2)).map(|_| ()).unwrap_err();
            assert!(why.contains("memory"), "{edge}: {why}");
        }
        // the lower of the two: a crop of nearly the whole area keeps the area's price
        let near = mosaic_dng_cropped(400, 300, Cfa::bayer("RGGB").unwrap(), Rect::new(2, 2, 396, 296));
        assert_eq!(floor_of(&near, usize::MAX), mosaic + active * PICTURE_BYTES);
        // no window: an X-Trans sensor, and a whole development at 600 px or less (bilinear)
        let xtrans = mosaic_dng_cropped(400, 300, Cfa::xtrans(), crop);
        assert_eq!(floor_of(&xtrans, usize::MAX), mosaic + active * PICTURE_BYTES);
        let raw = lightcraft_raw::decode(&bytes).unwrap();
        assert_eq!(crate::files::bin_factor(&raw, 600), None, "a 600 px read of a 100 px crop is developed whole");
        assert_eq!(floor_of(&bytes, 600), mosaic + active * PICTURE_BYTES);
    }

    /// Where the swap isn't known (macOS grows it as needed), memory alone refuses nothing; a hard limit on memory and
    /// swap together, or on the address space, still does.
    #[test]
    fn an_unknown_swap_refuses_nothing_on_memory_alone() {
        let huge = image(30_000, 30_000); // 10.8 GB
        let unknown = Ceiling { swap: None, ..ram(4) };
        assert!(admit_decode(huge, IMAGE, ram(4)).is_err(), "no swap: twice the memory");
        assert!(admit_decode(huge, IMAGE, unknown).is_ok());
        assert!(admit_decode(huge, IMAGE, Ceiling { memory_and_swap: Some(6 * GB), ..unknown }).is_err());
        assert!(admit_decode(huge, IMAGE, Ceiling { address_space: Some(8 * GB), ..unknown }).is_err());
        // as the process reads it: no installed swap known (macOS) leaves the swap unknown
        assert_eq!(Ceiling::new(Some(4 * GB), None, CgroupSwap::default(), None).swap, None);
        let freebsd = Ceiling::new(Some(4 * GB), Some(Installed { ram: 4 * GB, swap: 16 * GB }), CgroupSwap::default(), None);
        assert!(admit_decode(huge, IMAGE, freebsd).is_ok(), "a large swap read from the system");
        let small = Ceiling::new(Some(4 * GB), Some(Installed { ram: 4 * GB, swap: GB }), CgroupSwap::default(), None);
        assert!(admit_decode(huge, IMAGE, small).is_err());
    }

    /// A binned raw with opcode lists 1 or 2 is priced with the normalized copy of its active area the binning reads, and
    /// with list 1 the float copy of its sensor held while that copy is made; a raw without them keeps its crop's price.
    #[test]
    fn a_binned_raw_with_opcode_lists_is_priced_with_its_normalized_copy() {
        use lightcraft_raw::{Cfa, Opcode, OpcodeLists, Rect};
        let crop = Rect::new(150, 110, 100, 75);
        // a bad-pixel fix that changes nothing in a mid-grey mosaic
        let fix = || vec![Opcode::FixBadPixelsConstant { constant: 0, bayer_phase: 0 }];
        let dng = |opcodes| mosaic_dng_with(400, 300, Cfa::bayer("RGGB").unwrap(), crop, opcodes);
        let (plain, list2, list1) = (
            dng(OpcodeLists::default()),
            dng(OpcodeLists { list2: fix(), ..Default::default() }),
            dng(OpcodeLists { list1: fix(), ..Default::default() }),
        );
        for bytes in [&list1, &list2] {
            let raw = lightcraft_raw::decode(bytes).unwrap();
            assert!(!raw.opcodes.list1.is_empty() || !raw.opcodes.list2.is_empty(), "the fixture keeps its list");
            assert_eq!(crate::files::bin_factor(&raw, 50), Some(2), "what the loader does");
        }
        let (mosaic, area) = (400 * 300 * SAMPLE_BYTES, 400 * 300 * NORMALIZED_BYTES);
        assert_eq!(floor_of(&plain, 50), mosaic + 50 * 37 * BINNED_BYTES, "no lists: the crop's price, as before");
        assert!(floor_of(&list2, 50) >= floor_of(&plain, 50) + area, "the normalized copy beside the binned picture");
        assert!(floor_of(&list1, 50) >= mosaic + 400 * 300 * NORMALIZED_BYTES + area, "the sensor's float copy beside it");
        // a ceiling that holds the plain raw's preview but not the normalized copy: refused with a memory error
        let between = holding(floor_of(&plain, 50) + area / 2);
        assert!(crate::files::load_vec_reduced_within(plain, 50, between).is_ok(), "the plain preview loads");
        for bytes in [list2, list1] {
            let why = crate::files::load_vec_reduced_within(bytes.clone(), 50, between).map(|_| ()).unwrap_err();
            assert!(why.contains("memory"), "{why}");
            assert!(crate::files::load_vec_reduced_within(bytes, 50, Ceiling::default()).is_ok(), "as before");
        }
    }

    /// A raw, admitted from what was decoded, is priced as its header read prices it.
    #[test]
    fn a_decoded_raw_is_priced_as_its_header() {
        let crop = lightcraft_raw::Rect::new(150, 110, 100, 75);
        let bytes = mosaic_dng_cropped(400, 300, lightcraft_raw::Cfa::bayer("RGGB").unwrap(), crop);
        let info = lightcraft_raw::decode(&bytes).unwrap().info();
        for edge in [50, usize::MAX] {
            let floor = floor_of(&bytes, edge);
            let file = bytes.len() as u64;
            assert_eq!(admit_raw(&info, file, edge, holding(floor + 1)), Ok(()), "{edge}");
            assert_eq!(admit_raw(&info, file, edge, holding(floor - 2)), admit_header(&bytes, edge, holding(floor - 2)), "{edge}");
            assert!(admit_raw(&info, file, edge, holding(floor - 2)).is_err(), "{edge}");
        }
    }

    /// A JPEG is priced as its decoder reads it: its samples, beside a picture fitted while it is converted
    /// for a small preview, or a whole picture for one more than half its size.
    #[test]
    fn a_jpeg_preview_is_priced_as_its_decoder_reads_it() {
        use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta};
        let img = lightcraft_raster::Rgba8::from_fn(400, 300, |x, y| [(x % 251) as u8, (y % 241) as u8, 90, 255]);
        let bytes = lightcraft_codecs::encode_jpeg(&EncodeImage::rgba8(&img), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
        let samples = 400 * 300 * 3;
        // 150 px: fitted while converted (150 of 400 px); 300 px: converted whole, then fitted
        assert!(floor_of(&bytes, 150) < samples + 400 * 300 * PICTURE_BYTES);
        assert_eq!(floor_of(&bytes, 300), samples + 400 * 300 * PICTURE_BYTES, "the 8-bit samples and the whole picture");
        let between = holding((floor_of(&bytes, 150) + floor_of(&bytes, 300)) / 2);
        assert!(crate::files::load_vec_reduced_within(bytes.clone(), 150, between).is_ok());
        let why = crate::files::load_vec_reduced_within(bytes, 300, between).map(|_| ()).unwrap_err();
        assert!(why.contains("memory"), "{why}");
    }

    /// A JPEG that is only markers: a frame header `sof` of `precision` bits, `w` × `h`, with these sampling
    /// factors (one byte per component), and a scan of one byte.
    fn jpeg_markers(sof: u8, precision: u8, w: u16, h: u16, factors: &[u8]) -> Vec<u8> {
        jpeg_markers_scanning(sof, precision, w, h, factors, factors.len() as u8)
    }

    /// [`jpeg_markers`] whose first scan has only the first `scanned` components.
    fn jpeg_markers_scanning(sof: u8, precision: u8, w: u16, h: u16, factors: &[u8], scanned: u8) -> Vec<u8> {
        let n = factors.len() as u8;
        let mut b = vec![0xff, 0xd8, 0xff, sof, 0, 8 + 3 * n, precision];
        b.extend(h.to_be_bytes().into_iter().chain(w.to_be_bytes()));
        b.push(n);
        for (i, &f) in factors.iter().enumerate() {
            b.extend([i as u8 + 1, f, 0]);
        }
        b.extend([0xff, 0xda, 0, 6 + 2 * scanned, scanned]);
        for i in 0..scanned {
            b.extend([i + 1, 0]);
        }
        b.extend([0, 63, 0, 0x55, 0xff, 0xd9]);
        b
    }

    /// The decoder holds the coefficients of the whole image while it decodes a 12-bit frame, however small the
    /// reduction, and while it decodes a progressive one: they are counted beside the samples, while the picture
    /// they become is counted only after them.
    #[test]
    fn a_jpeg_decoded_through_its_whole_coefficients_counts_them() {
        let (w, h) = (20_000u64, 15_000u64);
        let px = w * h;
        let full = jpeg_markers(0xc2, 12, w as u16, h as u16, &[0x11; 3]);
        let sub = jpeg_markers(0xc2, 12, w as u16, h as u16, &[0x22, 0x11, 0x11]);
        let sequential = jpeg_markers(0xc1, 12, w as u16, h as u16, &[0x11; 3]);
        for bytes in [&full, &sequential] {
            // 32-bit coefficients of every sample of the three components
            assert!(floor_of(bytes, 256) >= px * 3 * 4, "{}", floor_of(bytes, 256));
        }
        assert!(floor_of(&sub, 256) >= px * 3 / 2 * 4 && floor_of(&sub, 256) < floor_of(&full, 256));
        // the case a small preview was admitted for and then held several gigabytes
        let why = admit_file(&full, 256, holding(2_000_000_000)).unwrap_err();
        assert!(why.contains("memory"), "{why}");
        // decoded whole, the coefficients are held beside the samples, the float picture after them
        let whole = floor_of(&full, usize::MAX);
        assert!(whole >= px * 3 * 2 + px * 3 * 8 && whole >= px * 3 * 2 + px * PICTURE_BYTES, "{whole}");
        // an 8-bit progressive frame keeps its (16-bit) coefficients beside a picture fitted while converted
        let progressive = jpeg_markers(0xc2, 8, 8000, 6000, &[0x11; 3]);
        let baseline = jpeg_markers(0xc0, 8, 8000, 6000, &[0x11; 3]);
        assert!(floor_of(&progressive, 256) >= 8000 * 6000 * 3 * 2 && floor_of(&baseline, 256) < 8000 * 6000 * 3 * 2);
        // a frame the picture outweighs costs what it did
        assert_eq!(floor_of(&progressive, usize::MAX), floor_of(&baseline, usize::MAX));
    }

    /// An arithmetic-coded 8-bit frame is decoded through the coefficients of the whole image, as a 12-bit one is:
    /// it is priced with them, and refused where they can't be held (its size is read for this, though import
    /// refuses the file). So is an 8-bit frame the decoder library hands to that decoder for its sampling whose
    /// first scan lacks a component, while one it reads a row of blocks at a time is priced as before.
    #[test]
    fn an_arithmetic_jpeg_counts_its_whole_coefficients() {
        let (w, h) = (20_000u64, 15_000u64);
        let px = w * h;
        for sof in [0xc9, 0xca] {
            let arithmetic = jpeg_markers(sof, 8, w as u16, h as u16, &[0x11; 3]);
            // 32-bit coefficients of every sample of the three components, beside the 8-bit samples
            assert!(floor_of(&arithmetic, 256) >= px * 3 * 4, "{sof:x}: {}", floor_of(&arithmetic, 256));
            assert!(floor_of(&arithmetic, 256) > floor_of(&jpeg_markers(0xc0, 8, w as u16, h as u16, &[0x11; 3]), 256));
            let why = admit_file(&arithmetic, 256, holding(2_000_000_000)).unwrap_err();
            assert!(why.contains("memory"), "{why}");
        }
        // a later component sampled finer than the first: the first scan holding every component is read in rows,
        // one holding only the first is decoded whole
        let (w, h) = (8000u16, 6000u16);
        let rows = jpeg_markers_scanning(0xc0, 8, w, h, &[0x11, 0x22, 0x11], 3);
        let split = jpeg_markers_scanning(0xc0, 8, w, h, &[0x11, 0x22, 0x11], 1);
        // 32-bit coefficients and planes of 1.5 samples a pixel (the second component sampled at the frame's size)
        assert!(floor_of(&split, 256) >= u64::from(w) * u64::from(h) * 3 / 2 * 8, "{}", floor_of(&split, 256));
        assert!(floor_of(&rows, 256) < floor_of(&split, 256) / 2);
    }

    /// The loader bins a raw by the factor admission priced, whatever its shape: a factor is chosen only where
    /// the binning gives a block on each side, else the raw is developed whole and priced so.
    #[test]
    fn a_thin_raw_bins_by_the_factor_it_is_priced_at() {
        let shapes = [(600, 6), (6, 600), (600, 2), (2, 600), (200, 150)];
        for (w, h) in shapes {
            for cfa in [lightcraft_raw::Cfa::bayer("RGGB").unwrap(), lightcraft_raw::Cfa::xtrans()] {
                let bytes = mosaic_dng(w, h, cfa);
                let raw = lightcraft_raw::decode(&bytes).unwrap();
                for edge in [64, 100] {
                    match crate::files::bin_factor(&raw, edge) {
                        Some(k) => assert!(raw.develop_binned_masked(k, 1.0).unwrap().is_some(), "{w} × {h} by {k}"),
                        None => assert_eq!(floor_of(&bytes, edge), floor_of(&bytes, usize::MAX), "{w} × {h} whole"),
                    }
                }
            }
        }
        // a Bayer strip 6 samples high still bins (by 6, not by 8), so a preview of it is priced binned
        let strip = mosaic_dng(600, 6, lightcraft_raw::Cfa::bayer("RGGB").unwrap());
        assert_eq!(crate::files::bin_factor(&lightcraft_raw::decode(&strip).unwrap(), 64), Some(6));
        assert!(floor_of(&strip, 64) < floor_of(&strip, usize::MAX));
    }

    /// A HEIC's thumbnail serves a small request where its primary image can't be held: the thumbnail is held
    /// to the ceiling before it is decoded, and without one that fits the primary image is refused.
    #[test]
    fn a_heic_thumbnail_is_admitted_on_its_own_size() {
        use craft_heif::testdata::{Spec, build};
        if !lightcraft_codecs::Format::Heif.can_decode() {
            lightcraft_testkit::skip!(Feature, "HEIF decoding is off in this build");
            return; // no decoder in this build: `heic_imports_as_a_normal_photo_or_says_why_not` checks the error
        }
        let photo = |x: u32, y: u32| [((x * 7 + y * 13) % 200 + 30) as u16, 110, 150];
        let flat = |_: u32, _: u32| [126u16, 128, 128];
        let with = build(&Spec { thumbnail: Some(&flat), ..Spec::new(256, 192, &photo) });
        let without = build(&Spec::new(256, 192, &photo));
        // the primary's float picture is past the ceiling, its 128 × 96 thumbnail's decode within it
        let primary = 256 * 192 * PICTURE_BYTES;
        let ceiling = holding(128 * 96 * COPY_PIXEL_BYTES);
        assert!(primary > 128 * 96 * COPY_PIXEL_BYTES);
        let load = |bytes: &Vec<u8>, ceiling| crate::files::load_vec_reduced_within(bytes.clone(), 100, ceiling).map(|(img, _, _)| img);
        let is_flat = |img: &lightcraft_raster::Rgb32f| img.data.iter().all(|p| (0..3).all(|c| (p[c] - img.data[0][c]).abs() < 1e-3));
        let thumb = load(&with, ceiling).unwrap();
        assert!(thumb.width.max(thumb.height) <= 100 && is_flat(&thumb), "the flat thumbnail");
        assert!(load(&without, ceiling).unwrap_err().contains("memory"), "no thumbnail: the primary is refused");
        let smaller = holding(128 * 96 * COPY_PIXEL_BYTES - COPY_PIXEL_BYTES);
        assert!(load(&with, smaller).unwrap_err().contains("memory"), "a thumbnail past the ceiling is not decoded");
        assert!(load(&with, Ceiling::default()).is_ok_and(|img| is_flat(&img)), "as before");
    }

    /// A HEIC whose primary image is admitted still holds its thumbnail to the ceiling before it is decoded: a
    /// thumbnail that costs more than the ceiling holds is not decoded, and the admitted primary is shown instead.
    /// A file whose thumbnail fits is read as before, from the thumbnail alone.
    #[test]
    fn a_heic_thumbnail_is_held_to_the_ceiling_when_its_primary_is_admitted() {
        use craft_heif::testdata::{Spec, TILE, build};
        if !lightcraft_codecs::Format::Heif.can_decode() {
            lightcraft_testkit::skip!(Feature, "HEIF decoding is off in this build");
            return;
        }
        // the primary is light on its left, dark on its right; its thumbnail, a 4 × 4 grid of one tile of its top left
        // corner (light), is flat and four times the primary's pixels: it costs more than the primary does
        let photo = |x: u32, _: u32| if x < TILE { [200u16, 128, 128] } else { [40, 128, 128] };
        let side = 2 * TILE;
        let file = build(&Spec { thumbnail_tile_repeats: 4, ..Spec::new(side, side, &photo) });
        let thumb_px = u64::from(4 * TILE).pow(2);
        let primary = floor_of(&file, 40);
        assert!(primary < thumb_px * COPY_PIXEL_BYTES, "the thumbnail costs more than the primary ({primary})");
        let load = |ceiling| crate::files::load_vec_reduced_within(file.clone(), 40, ceiling).map(|(img, _, _)| img);
        let is_flat = |img: &lightcraft_raster::Rgb32f| img.data.iter().all(|p| (0..3).all(|c| (p[c] - img.data[0][c]).abs() < 1e-3));
        // just short of the thumbnail's price: the primary is admitted, the thumbnail refused before it is decoded
        let short = holding(thumb_px * COPY_PIXEL_BYTES - 2);
        assert!(admit_file(&file, 40, short).is_ok(), "the primary is admitted");
        let img = load(short).unwrap();
        assert!(!is_flat(&img) && img.width.max(img.height) <= 40, "the primary, not the thumbnail past the ceiling");
        // at its price, and with memory unknown, the thumbnail is read as before
        assert!(load(holding(thumb_px * COPY_PIXEL_BYTES)).is_ok_and(|img| is_flat(&img)), "a thumbnail within the ceiling");
        assert!(load(Ceiling::default()).is_ok_and(|img| is_flat(&img)), "as before");
        // a ceiling that holds neither refuses the primary, and decodes nothing
        let neither = holding(primary - 2);
        assert!(load(neither).unwrap_err().contains("memory"), "both refused");
    }

    /// A cropped HEIC is priced at least at the canvas it is decoded on at its coded size, not only at the smaller
    /// picture its crop leaves: a ceiling that holds the cropped picture but not that canvas refuses it.
    #[test]
    fn a_cropped_heic_is_priced_at_its_coded_canvas() {
        use craft_heif::testdata::{Prop, Spec, build};
        if !lightcraft_codecs::Format::Heif.can_decode() {
            lightcraft_testkit::skip!(Feature, "HEIF decoding is off in this build");
            return;
        }
        let photo = |x: u32, y: u32| [((x * 7 + y * 13) % 200 + 30) as u16, 110, 150];
        let cropped = build(&Spec { props: vec![Prop::Clap(64, 48, 0, 0)], ..Spec::new(256, 192, &photo) });
        let whole = build(&Spec::new(256, 192, &photo));
        let (canvas, picture) = (256 * 192 * 3 * 2, 64 * 48 * PICTURE_BYTES);
        assert!(picture < canvas, "only the cropped picture would fit");
        assert!(floor_of(&cropped, usize::MAX) >= canvas, "priced at its coded canvas");
        assert_eq!(floor_of(&whole, usize::MAX), 256 * 192 * PICTURE_BYTES, "an uncropped one keeps its picture's price");
        let between = holding((picture + canvas) / 2);
        let load = |ceiling| crate::files::load_vec_reduced_within(cropped.clone(), usize::MAX, ceiling).map(|(img, _, _)| img);
        assert!(load(between).unwrap_err().contains("memory"), "refused before its canvas is decoded");
        assert!(load(Ceiling::default()).is_ok_and(|img| img.width.max(img.height) == 64), "as before");
    }

    /// An AVIF's boxes alone (no coded picture): one AV1 item stored at `w` × `h`, shown cropped to `clap` if given.
    fn avif_boxes(w: u32, h: u32, clap: Option<(u32, u32)>) -> Vec<u8> {
        let bx = |t: &[u8; 4], body: &[u8]| [&(8 + body.len() as u32).to_be_bytes()[..], t, body].concat();
        let full = |t: &[u8; 4], body: &[u8]| bx(t, &[&[0u8, 0, 0, 0][..], body].concat());
        let words = |v: &[u32]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
        let ftyp = bx(b"ftyp", b"avif\0\0\0\0avifmif1miaf");
        let infe = bx(b"infe", &[&[2u8, 0, 0, 0, 0, 1, 0, 0][..], b"av01", b"\0"].concat());
        let mut props = full(b"ispe", &words(&[w, h]));
        let mut assoc = vec![0x81u8];
        if let Some((cw, ch)) = clap {
            props.extend(bx(b"clap", &words(&[cw, 1, ch, 1, 0, 1, 0, 1])));
            assoc.push(0x82);
        }
        let ipma = full(b"ipma", &[&words(&[1])[..], &[0, 1, assoc.len() as u8], &assoc].concat());
        let meta = full(
            b"meta",
            &[
                full(b"hdlr", &[&[0u8; 4][..], b"pict", &[0; 13]].concat()),
                full(b"pitm", &[0, 1]),
                full(b"iinf", &[&[0u8, 1][..], &infe].concat()),
                bx(b"iprp", &[bx(b"ipco", &props), ipma].concat()),
            ]
            .concat(),
        );
        [ftyp, meta].concat()
    }

    /// A cropped AVIF is priced at least at the canvas its decoder fills at its stored size, not only at the smaller
    /// picture its crop leaves, as a HEIF is: a ceiling that holds the cropped picture but not that canvas refuses it
    /// before it is decoded.
    #[test]
    fn a_cropped_avif_is_priced_at_its_stored_canvas() {
        if !lightcraft_codecs::Format::Avif.can_decode() {
            lightcraft_testkit::skip!(Feature, "AVIF decoding is off in this build");
            return;
        }
        let cropped = avif_boxes(2048, 1536, Some((64, 48)));
        let whole = avif_boxes(64, 48, None);
        assert_eq!(lightcraft_codecs::read_size(&cropped).ok(), Some((64, 48)), "the fixture shows its crop");
        let (canvas, picture) = (2048 * 1536 * 3 * 2, 64 * 48 * PICTURE_BYTES);
        assert!(picture < canvas, "only the cropped picture would fit");
        assert!(floor_of(&cropped, usize::MAX) >= canvas, "priced at its stored canvas");
        assert_eq!(floor_of(&whole, usize::MAX), picture, "an uncropped one keeps its picture's price");
        let between = holding((picture + canvas) / 2);
        let why = crate::files::load_vec_reduced_within(cropped.clone(), usize::MAX, between).map(|_| ()).unwrap_err();
        assert!(why.starts_with("not enough memory"), "refused before its decode: {why}");
        let why = crate::files::load_vec_reduced_within(cropped, usize::MAX, Ceiling::default()).map(|_| ()).unwrap_err();
        assert!(!why.contains("memory"), "with room it is decoded (and has no picture to decode): {why}");
    }
}
