//! XMP sidecars: `<stem>.xmp` (default) or `<file>.xmp` next to the original.
//!
//! **Write** ([`Session::save_sidecar`], `photo.saveMetadataToFile`, or automatically after every
//! change when [`XmpPrefs::auto_write`] is on): rating, colour label, title, caption, copyright,
//! creator, keywords, capture time and GPS in the standard namespaces, plus our complete develop
//! settings (`lc:settings`, JSON), the pick/reject flag (`lc:flag`) and location
//! (`Iptc4xmpCore:Location` and `lc:location`), and, as the metadata policy allows, the film notes
//! (`lc:filmStock`, `lc:filmCamera` and `lc:filmLens`).
//! A sidecar is written only beside an original that is an existing file at an absolute path;
//! otherwise the save fails.
//!
//! An existing sidecar is never replaced wholesale (issue #92): LightCraft's properties
//! ([`OWNED`], [`OWNED_IF_STATED`], [`DEVELOP_OWNED`]) are merged into it ([`lightcraft_meta::merge_xmp`]) and
//! everything else — another editor's `crs:` develop settings, `xmpMM` history, unknown
//! namespaces — is kept byte for byte. A sidecar that can't be read as XMP is first copied to
//! `<name>.xmp.bak-<time>` (never overwritten), then replaced. Writes are atomic (temp file,
//! fsync, rename).
//!
//! **Older versions** read `lc:settings` without the fields they don't know and replace it on their next save. A
//! mask's local Curve and Color Mixer are also written where older versions keep them and read back from there. A mask
//! shape they don't know would make them read none of `lc:settings`, so Whole Photo (catalog format 46) is written as
//! a shape they do know ([`whole_photo`]).
//!
//! **Shared names** (Stem naming): `IMG_0001.CR3` and `IMG_0001.JPG` would share `IMG_0001.xmp`.
//! When two catalogued files map to one stem sidecar, it belongs to one of them (a raw first, then
//! the first by file name — [`Session::sidecar_naming`]); the others use `<file>.xmp`
//! (`IMG_0001.JPG.xmp`) for writing and reading, so neither overwrites the other. An import ranks
//! the files it is adding against the library the same way ([`ImportStems`]): a JPEG or a TIFF
//! arriving beside its raw's `IMG_0001.xmp` reads its own `<file>.xmp`, never the raw's packet
//! (issue #1905).
//!
//! **Read** (on import, and `photo.readMetadataFromFile`): the sidecar wins for metadata, except
//! the capture time: a time embedded in the file wins, and the sidecar's (`exif:DateTimeOriginal`,
//! else `photoshop:DateCreated`, else `xmp:CreateDate`) fills in only when the file has none; develop
//! settings are restored from `lc:settings` when present, else mapped from interoperable `crs:`
//! fields ([`crate::crs`]). Without a sidecar, a raw or a non-JPEG image gives the packet import takes
//! (`files::embedded_packet`, which includes one written from an Exif rating), and a JPEG gives the first complete
//! standard XMP APP1 in a bounded header (see `read_jpeg_xmp`). Only a raw's embedded packet gives develop settings:
//! a rendered file's are taken to be in its pixels already and are dropped, except a JPEG's `crs:` ones when the library
//! asks for them ([`XmpPrefs::jpeg_develop`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{ColorLabel, Flag, MediaKind, Op, Photo, PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rename::RealFs;
use crate::rename::sidecar::PacketVersion;
use crate::{EngineError, Result, Session};

mod mask_curves;
mod mask_mixers;
mod whole_photo;

/// Sidecar file naming.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SidecarNaming {
    /// `IMG_0001.xmp` (the common convention; shared by `IMG_0001.CR3` and `IMG_0001.JPG`).
    #[default]
    Stem,
    /// `IMG_0001.CR3.xmp` (unambiguous when raw+JPEG pairs live side by side).
    Full,
}

/// Library preferences for XMP sidecars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct XmpPrefs {
    /// Write the sidecar after every change to a photo's metadata or develop settings.
    pub auto_write: bool,
    pub naming: SidecarNaming,
    /// Which frame face regions in files that don't say how the photo was turned (no `mwg-rs:Rotation`) are drawn on
    /// ([`lightcraft_meta::RegionFrame`]). Read when a photo is imported or its metadata is read from the file; never
    /// written. A value `prefs.json` holds that isn't one of the frames reads as the default, so the library's other
    /// preferences still load.
    #[serde(deserialize_with = "lenient_region_frame")]
    pub region_frame: lightcraft_meta::RegionFrame,
    /// Apply the `crs:` settings embedded in a JPEG when it is imported or its metadata is read from the file, for
    /// originals saved with their settings and never rendered with them (#2993). Off by default: an exported JPEG
    /// often holds the settings its pixels already have, and nothing in most files tells the two apart.
    pub jpeg_develop: bool,
}

/// [`XmpPrefs::region_frame`] as `prefs.json` holds it, or the default ([`lightcraft_meta::RegionFrame::Detect`]) with
/// a log line when it isn't one of the frames (written by a newer build, or edited by hand).
fn lenient_region_frame<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<lightcraft_meta::RegionFrame, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value(value).unwrap_or_else(|e| {
        log::warn!("prefs.json xmp.regionFrame: {e}; detecting the frame from the region size");
        lightcraft_meta::RegionFrame::default()
    }))
}

/// The sidecar path for an original, by naming convention.
pub fn sidecar_path(original: &str, naming: SidecarNaming) -> PathBuf {
    match naming {
        SidecarNaming::Stem => Path::new(original).with_extension("xmp"),
        SidecarNaming::Full => PathBuf::from(format!("{original}.xmp")),
    }
}

/// Which of the sidecars a photo can have beside its file one is: its name after the photo's stem, as it is spelled
/// (`.xmp`, `.XMP` or `.CR3.xmp`). A folder can hold `IMG_1.XMP` and `IMG_1.xmp` side by side, as two files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidecarEnding(pub(crate) String);

impl SidecarEnding {
    /// That of `sidecar`, one beside `original`.
    pub(crate) fn of(sidecar: &Path, original: &str) -> Option<Self> {
        let (name, stem) = (sidecar.file_name()?.to_str()?, Path::new(original).file_stem()?.to_str()?);
        let (start, ending) = name.split_at_checked(stem.len())?;
        (start.to_lowercase() == stem.to_lowercase() && ending.starts_with('.')).then(|| Self(ending.to_string()))
    }

    /// The photo extension in it: none in `IMG_1.xmp`, `CR3` in `IMG_1.CR3.xmp`.
    fn photo_extension(&self) -> Option<&str> {
        Some(self.0.rsplit_once('.')?.0.trim_start_matches('.')).filter(|ext| !ext.is_empty())
    }

    /// The sidecar with this ending beside `original`; `None` when it would be another photo's, as `IMG_1.CR3.xmp` is
    /// beside `IMG_1.dng`.
    pub(crate) fn beside(&self, original: &str) -> Option<PathBuf> {
        let original = Path::new(original);
        let extension = original.extension().unwrap_or_default();
        let ours = self.photo_extension().is_none_or(|ext| extension.to_string_lossy().to_lowercase() == ext.to_lowercase());
        ours.then(|| original.with_file_name(format!("{}{}", original.file_stem().unwrap_or_default().to_string_lossy(), self.0)))
    }
}

/// Whether two paths in one folder name one file: spelled the same, or in letter case that the folder makes no
/// difference of.
pub(crate) fn one_file(a: &Path, b: &Path) -> bool {
    use crate::rename::MoveFs;
    let listed = |p: &Path| crate::rename::RealFs.listed(p);
    one_file_with(a, b, |_, _| a.is_file() && b.is_file() && !(listed(a) && listed(b)))
}

fn one_file_with(a: &Path, b: &Path, aliases: impl FnOnce(&std::ffi::OsStr, &std::ffi::OsStr) -> bool) -> bool {
    let (Some(name_a), Some(name_b)) = (a.file_name(), b.file_name()) else { return false };
    name_a == name_b || (name_a.to_string_lossy().to_lowercase() == name_b.to_string_lossy().to_lowercase() && aliases(name_a, name_b))
}

/// Compare spellings during a save. A listing can miss an entry that moved while it was being read, so an alias
/// also needs current evidence that both names lead to the same regular file through the same directory entry.
fn same_listed_sidecar(a: &Path, b: &Path, listed: impl Fn(&std::ffi::OsStr) -> Option<bool>) -> bool {
    use lightcraft_catalog::safe_file::{has_multiple_links, same_file_identity};
    one_file_with(a, b, |name_a, name_b| {
        let plain = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file());
        plain(a)
            && plain(b)
            && listed(name_a).zip(listed(name_b)).is_some_and(|(a, b)| !a || !b)
            && same_file_identity(a, b) == Some(true)
            && (!has_multiple_links(a) || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b))
    })
}

/// [`one_file`], going through the folder only when nothing else tells, as it is asked for each photo of an import. Two
/// entries that differ in letter case are never taken for one, also when they are links to one file or say the same.
fn one_entry(read: &Path, at: &Path) -> bool {
    use lightcraft_catalog::safe_file::{has_multiple_links, same_file_identity};
    let name = |path: &Path| path.file_name().map(|name| name.to_string_lossy().to_lowercase());
    if read == at || name(read) != name(at) {
        return read == at;
    }
    // (a folder that makes no difference of letter case has the file under every spelling. That this one is there proves
    // nothing yet: it can be a third file)
    if !read.with_extension("xMp").is_file() {
        return false;
    }
    let plain = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file());
    if plain(read) && plain(at) {
        match same_file_identity(read, at) {
            Some(false) => return false,
            // a file without other links has one name
            Some(true) if !has_multiple_links(read) => return true,
            // (Windows gives the name the entry has in the folder)
            Some(true) if cfg!(windows) => return std::fs::canonicalize(at).is_ok_and(|stored| stored.file_name() != at.file_name()),
            _ => {}
        }
    }
    one_file(read, at)
}

/// Whether `path` is the sidecar with `ending` beside the file of `p`.
fn is_sidecar_of(p: &Photo, ending: &SidecarEnding, path: &Path, same_file: impl FnOnce(&Path, &Path) -> bool) -> bool {
    file_path(p).and_then(|original| ending.beside(original)).is_some_and(|at| same_file(&at, path))
}

/// An existing sidecar for `original`: the preferred naming first, then the other one (also
/// accepting `.XMP` and `.Xmp`, and a full name whose photo extension differs in case, such as
/// `IMG_1.cr3.xmp` beside `IMG_1.CR3`, which a case-sensitive file system would otherwise miss).
pub fn find_sidecar(original: &str, naming: SidecarNaming) -> Option<PathBuf> {
    sidecar_candidates(original, naming).find(|p| p.is_file())
}

/// Where to look for a catalogued photo's sidecar: how the library names it, and whether the photo
/// may read the shared stem sidecar (`IMG_0001.xmp`) of its stem. A photo that shares its stem
/// with a file that owns that sidecar (see [`Session::sidecar_naming`]) reads its own `<file>.xmp`
/// and never the packet of the sibling that owns the stem one (issue #1523).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidecarLookup {
    pub naming: SidecarNaming,
    /// False when another file with the same stem owns the stem sidecar.
    pub owns_stem: bool,
    /// The library's [`XmpPrefs::region_frame`]: how a sidecar read for this photo reads its face regions.
    pub region_frame: lightcraft_meta::RegionFrame,
    /// The library's [`XmpPrefs::jpeg_develop`]: whether the develop settings embedded in the photo's own JPEG are read.
    pub jpeg_develop: bool,
}

impl SidecarLookup {
    /// The names a sidecar for `original` can have, in the order they are looked for: those of
    /// [`sidecar_candidates`], without the shared stem sidecar when the photo does not own it.
    pub(crate) fn candidates(self, original: &str) -> impl Iterator<Item = PathBuf> {
        let shared = (!self.owns_stem).then(|| xmp_cases(sidecar_path(original, SidecarNaming::Stem)));
        sidecar_candidates(original, self.naming).filter(move |p| shared.as_ref().is_none_or(|shared| !shared.contains(p)))
    }

    /// [`find_sidecar`], except that a photo that does not own its stem sidecar never reads it.
    pub fn find(self, original: &str) -> Option<PathBuf> {
        self.candidates(original).find(|p| p.is_file())
    }
}

/// Find the sidecar for a file an import is adding, by the ownership [`ImportStems`] worked out
/// (issue #1905): [`find_sidecar`] with the library's naming, except that a file which does not
/// own its stem sidecar reads its own `<file>.xmp` (the name it writes) and never the packet of
/// the sibling that owns the stem one.
pub(crate) fn find_sidecar_for_import(stems: &ImportStems, naming: SidecarNaming, original: &str) -> Option<PathBuf> {
    SidecarLookup { naming, owns_stem: stems.owns(original), region_frame: Default::default(), jpeg_develop: false }.find(original)
}

/// The names `original`'s sidecar can have, in the order they are looked for: under `naming`,
/// then under the other naming (the full name also with the photo extension in the other case),
/// each as `.xmp`, `.XMP` and `.Xmp`.
pub(crate) fn sidecar_candidates(original: &str, naming: SidecarNaming) -> impl Iterator<Item = PathBuf> {
    let other = if naming == SidecarNaming::Stem { SidecarNaming::Full } else { SidecarNaming::Stem };
    let ext = Path::new(original).extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
    let base = Path::new(original).with_extension("");
    let recased = |e: String| (e != ext).then(|| format!("{}.{e}", base.to_string_lossy()));
    let full_variants: Vec<String> = [recased(ext.to_lowercase()), recased(ext.to_uppercase())].into_iter().flatten().collect();
    [naming, other]
        .into_iter()
        .flat_map(move |n| {
            let mut v = vec![sidecar_path(original, n)];
            if n == SidecarNaming::Full {
                v.extend(full_variants.iter().map(|o| sidecar_path(o, n)));
            }
            v
        })
        .flat_map(xmp_cases)
}

/// The three ways one sidecar name can be written: `.xmp`, `.XMP` and `.Xmp`.
fn xmp_cases(p: PathBuf) -> [PathBuf; 3] {
    [p.clone(), p.with_extension("XMP"), p.with_extension("Xmp")]
}

/// A photo's packet as [`Session::read_sidecar_packet`] read it, to be merged by [`Session::sidecar_packet_op`].
pub(crate) struct PacketRead {
    /// Its text, for parsing it again for a reloaded photo; `None` once that is ruled out ([`Self::drop_spent_text`]).
    packet: Option<String>,
    from: PathBuf,
    orig: String,
    /// The packet parsed for the photo as it was read, with the file's orientation where the regions need it
    /// ([`SidecarData::with_file_orientation`]: read where the packet was, so a worker does it with the rest).
    first: SidecarData,
    /// How the library reads face regions, for parsing the packet again for a reloaded photo.
    region_frame: lightcraft_meta::RegionFrame,
    /// The file is a JPEG whose embedded develop settings the library asks for, for the same.
    jpeg_develop: bool,
}

impl PacketRead {
    /// The path of the photo's original.
    pub(crate) fn original(&self) -> &str {
        &self.orig
    }

    /// Whether the packet's crop or saved Upright needs the original's stored frame ([`SidecarData::needs_frame`]).
    pub(crate) fn needs_frame(&self) -> bool {
        self.first.needs_frame()
    }

    /// Let go of the XMP text the read no longer needs: the file's embedded packet in `probe`, which
    /// [`Session::sidecar_packet_op`] never reads, and the packet's own unless `probe` found another file than `photo`
    /// has, which reloads it ([`Session::sidecar_op_reloading`]). For a caller that keeps many reads: a padded packet
    /// can take a megabyte.
    pub(crate) fn drop_spent_text(&mut self, photo: &Photo, probe: &mut OriginalProbe) {
        for info in [&mut probe.full, &mut probe.frame].into_iter().flatten() {
            info.xmp = None;
        }
        if probe.full.as_ref().is_none_or(|info| !content_changed(photo, info)) {
            self.packet = None;
        }
    }

    /// Whether it still has the packet's text.
    #[cfg(test)]
    pub(crate) fn has_text(&self) -> bool {
        self.packet.is_some()
    }
}

/// What a probe of a photo's original found, to place a sidecar's crop or saved Upright by. Neither: there is
/// no frame.
#[derive(Default)]
pub(crate) struct OriginalProbe {
    /// The whole file, read and hashed: a changed file is reloaded from it.
    full: Option<crate::media::ProbeInfo>,
    /// The frame from the headers alone, of a file whose size and orientation are still the catalog's.
    frame: Option<crate::media::ProbeInfo>,
}

impl OriginalProbe {
    /// Whether it still has the file's embedded XMP text.
    #[cfg(test)]
    pub(crate) fn has_text(&self) -> bool {
        [&self.full, &self.frame].into_iter().flatten().any(|info| info.xmp.is_some())
    }

    /// The whole file at `path`, read and hashed through `full` (nothing without one, or when it can't be read): what an
    /// explicit reread looks at, whether or not the packet has a crop, since the file may have changed.
    pub(crate) fn whole(path: &str, full: Option<&crate::media::FileProbe>) -> Self {
        OriginalProbe { full: full.and_then(|probe| probe(path).ok()), frame: None }
    }

    /// Probe the original of `read` (the packet [`acquire_packet`] read) where its crop or saved Upright needs the
    /// file's frame, through the session's probes: nothing is probed otherwise, or without a full probe.
    pub(crate) fn for_packet(
        read: &PacketRead,
        frame: Option<&crate::media::FileProbe>,
        full: Option<&crate::media::FileProbe>,
        known: Option<(u32, u32, lightcraft_meta::Orientation)>,
    ) -> Self {
        match full {
            Some(full) if read.needs_frame() => Self::of(read.original(), frame, full, known),
            _ => OriginalProbe::default(),
        }
    }

    /// Probe `path`. With `known` (the shown size and orientation of the content the catalog holds) the headers
    /// are read first, and the file is read and hashed only if they say otherwise or can't be read.
    pub(crate) fn of(
        path: &str,
        frame: Option<&crate::media::FileProbe>,
        full: &crate::media::FileProbe,
        known: Option<(u32, u32, lightcraft_meta::Orientation)>,
    ) -> Self {
        if let (Some(frame), Some((width, height, orientation))) = (frame, known)
            && let Ok(light) = frame(path)
            && (light.width, light.height, light.frame_orientation) == (width, height, Some(orientation))
        {
            return OriginalProbe { full: None, frame: Some(light) };
        }
        OriginalProbe { full: full(path).ok(), frame: None }
    }
}

/// What a sidecar (or embedded XMP packet) says about a photo. `None` = not stated.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SidecarData {
    pub rating: Option<u8>,
    pub flag: Option<Flag>,
    pub label: Option<Option<ColorLabel>>,
    /// The label's text as written (`xmp:Label`), for [`SidecarData::resolve_label`].
    pub label_text: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    pub copyright: Option<String>,
    /// `xmpRights:Marked`: `Some(true)` copyrighted, `Some(false)` public domain.
    pub copyright_marked: Option<bool>,
    pub usage_terms: Option<String>,
    pub copyright_url: Option<String>,
    pub creator: Option<String>,
    /// `lc:filmStock`, `lc:filmCamera` and `lc:filmLens`: what was shot on a film photo.
    pub film_stock: Option<String>,
    pub film_camera: Option<String>,
    pub film_lens: Option<String>,
    /// `lc:scanCamera`, `lc:scanLens`: the device that made the file, when an export wrote the film camera and lens
    /// in its place as Exif `Model` and `LensModel`. [`merge_into`] puts them back as the photo's camera and lens.
    pub scan_camera: Option<String>,
    pub scan_lens: Option<String>,
    /// `lc:scanMake`, `lc:scanLensMake`: the makers of those, as the catalog keeps them apart from the names.
    pub scan_make: Option<String>,
    pub scan_lens_make: Option<String>,
    pub location: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    /// The position (`exif:GPSLatitude` / `exif:GPSLongitude`, signed degrees), when the packet has a valid one.
    pub gps: Option<(f64, f64)>,
    pub alt_text: Option<String>,
    pub extended_description: Option<String>,
    pub keywords: Option<Vec<String>>,
    pub regions: Option<Vec<lightcraft_meta::Region>>,
    /// The size the regions were drawn on, when they don't say how the photo was turned
    /// ([`lightcraft_meta::XmpData::regions_drawn_on`]), and how the photo's stored pixels turn upright: the
    /// sidecar's `tiff:Orientation`, or the file's own Exif orientation where the caller knows it. With both,
    /// [`merge_into`] puts boxes drawn on the photo as stored where the upright photo has them (#2674).
    pub regions_drawn_on: Option<(f64, f64)>,
    /// The regions have no `mwg-rs:Rotation` and the library reads them as drawn on the photo as stored
    /// ([`XmpPrefs::region_frame`]): then they turn with the orientation whether or not a size is stated.
    pub stored_regions: bool,
    pub orientation: Option<lightcraft_meta::Orientation>,
    /// Capture time (ISO 8601) from `exif:DateTimeOriginal`, `photoshop:DateCreated` or
    /// `xmp:CreateDate` (first found). Used only when the file itself has no capture time.
    pub captured: Option<String>,
    pub develop: Option<DevelopPatch>,
    /// The packet also has `lc:settings` that couldn't be read, so `develop` is its `crs:` settings instead.
    pub unread_own_settings: bool,
    /// The packet is one part of a file's XMP: it names an Extended XMP (`xmpNote:HasExtendedXMP`), which isn't read
    /// and may say more about `develop`, that the pixels have it already for one.
    pub continues: bool,
    /// Actionable diagnostics for foreign develop settings that were not fully carried over.
    /// These are surfaced in the photo import report and never persisted in the catalog.
    pub warnings: Vec<crate::import::ImportWarning>,
    /// The profile the packet names (`crs:Look`, as [`crate::profile_refs::look_ref`] reads it), which [`merge_into`]
    /// resolves in the library ([`resolved_develop`]).
    pub look: Option<Value>,
    /// LightCraft wrote the packet over one it had not read, and it still holds values the library that wrote it
    /// doesn't have ([`UNREAD`]). Also set when a sidecar without develop settings of ours goes over a packet in the
    /// file that has them ([`SidecarData::override_with`]): this read has to be recorded too.
    pub unread: bool,
    /// The sidecar beside the photo's file was read for it, and which of those there can be: not only the packet in the file
    /// itself, nor the copy a catalog import has.
    pub beside_file: Option<SidecarEnding>,
    /// The photo's other sidecar, when that is beside the file too and this read adds or takes away the photo's record of
    /// what was read or saved ([`Self::note_other`]).
    pub other_beside: Option<SidecarEnding>,
    /// Lightroom's saved Upright correction for the selected mode, waiting for the photo's frame
    /// ([`SidecarData::set_frame`]); `None` when the packet has none LightCraft can apply.
    pub upright: Option<crate::crs::SavedUpright>,
    /// A crop held because the source frame is unknown (or a straightened one, because only its
    /// size is), for scan acknowledgement only.
    pub unframed_crop: Option<Value>,
    /// The stored image the packet's crop and saved Upright refer to, when the caller knows it. A
    /// frame without a size (width and height 0) places a crop that isn't straightened, not an Upright.
    pub frame: Option<StoredFrame>,
    /// [`SidecarData::upright`] in the frame the file's orientation gives (before the photo's own
    /// Rotate Left / Right, which [`merge_into`] adds): set by [`SidecarData::set_frame`].
    pub placed_upright: Option<lightcraft_geom::Homography>,
}

/// A file's stored image: its size before orientation, and the orientation that turns it into the
/// image LightCraft shows before the photo's own Rotate Left / Right (the file's EXIF orientation,
/// as the decoder applies it). Lightroom's crop edges and saved Upright matrices refer to it.
/// A frame whose size is not known (a Lightroom catalog row without one) has a width and height of 0:
/// only the orientation is known then ([`StoredFrame::sized`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StoredFrame {
    pub orientation: lightcraft_geom::Orientation,
    pub width: f64,
    pub height: f64,
}

impl StoredFrame {
    /// Whether the size of the stored image is known.
    pub fn sized(&self) -> bool {
        self.width.is_finite() && self.height.is_finite() && self.width > 0.0 && self.height > 0.0
    }

    /// The stored image's width / height, when its size is known.
    pub fn aspect(&self) -> Option<f64> {
        self.sized().then_some(self.width / self.height)
    }

    /// The stored image of a file shown `shown_w × shown_h` after `orientation`.
    pub fn of_shown(orientation: lightcraft_geom::Orientation, shown_w: f64, shown_h: f64) -> Option<StoredFrame> {
        let ok = shown_w.is_finite() && shown_h.is_finite() && shown_w > 0.0 && shown_h > 0.0;
        let (width, height) = if orientation.swaps_axes() { (shown_h, shown_w) } else { (shown_w, shown_h) };
        ok.then_some(StoredFrame { orientation, width, height })
    }
}

/// Whether partial settings `v` hold a crop that depends on the frame it is read in: anything but
/// "no crop" (the whole image, not straightened), which is the same in every orientation.
fn crop_needs_frame(v: &Value) -> bool {
    let Some(g) = v.pointer("/crop/geometry") else { return false };
    let at = |k: &str, want: f64| g.pointer(k).and_then(Value::as_f64).is_some_and(|x| x == want);
    !(at("/rect/x0", 0.0)
        && at("/rect/y0", 0.0)
        && at("/rect/x1", 1.0)
        && at("/rect/y1", 1.0)
        && g.get("angle").and_then(Value::as_f64).is_none_or(|a| a == 0.0))
}

/// The stored image of the file at `path` as it is now, through the session's file probe `probe`
/// (the one import uses, inside its memory budget; never recorded: a file can change): `None` when
/// it can't be read.
pub fn probe_frame(probe: Option<&crate::media::FileProbe>, path: &str) -> Option<StoredFrame> {
    probe?(path).ok()?.stored_frame()
}

impl SidecarData {
    /// For a packet embedded in the original itself: drops the develop settings its pixels already hold. A raw keeps
    /// them. A rendered file doesn't, except a JPEG (by its content, not its name) when the library asks for them
    /// (`jpeg_develop`: both hold, see [`XmpPrefs::jpeg_develop`]), and then only `crs:` settings: [`parse_sidecar_with`] reads none from a packet
    /// marked `crs:AlreadyApplied`. A JPEG with `lc:settings`, readable or not, keeps nothing: no export writes them
    /// into one, so whether its pixels have them isn't known. Nor is it for a packet that [`SidecarData::continues`].
    pub(crate) fn drop_rendered_develop(&mut self, kind: MediaKind, jpeg_develop: bool) {
        let asked_for = jpeg_develop && matches!(self.develop, Some(DevelopPatch::Partial(_))) && !self.unread_own_settings && !self.continues;
        if kind != MediaKind::Raw && !asked_for {
            self.develop = None;
            self.upright = None;
            self.unread_own_settings = false;
            self.warnings.clear();
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DevelopPatch {
    /// Our own complete settings (`lc:settings`).
    Full(Box<DevelopSettings>),
    /// Mapped `crs:` fields (partial JSON, merged like a preset).
    Partial(Value),
}

/// Parse a sidecar / XMP packet. `target` selects how a `crs:` white balance is read
/// ([`crate::crs::Target`]: absolute Kelvin for raws with a measured illuminant, a shift from the
/// as-shot white for everything developed relative to it).
pub fn parse_sidecar(xmp: &str, target: crate::crs::Target) -> std::result::Result<SidecarData, String> {
    parse_sidecar_with(xmp, target, lightcraft_meta::RegionFrame::Detect)
}

/// [`parse_sidecar`], reading face regions that don't say how the photo was turned in the frame `frame` says.
pub fn parse_sidecar_with(xmp: &str, target: crate::crs::Target, frame: lightcraft_meta::RegionFrame) -> std::result::Result<SidecarData, String> {
    let d = lightcraft_meta::parse_xmp(xmp).map_err(|e| e.to_string())?;
    let hint = d.region_frame_hint();
    let stored_regions = frame == lightcraft_meta::RegionFrame::Stored && hint.is_some();
    let m = &d.metadata;
    let lc = |k: &str| d.properties.get(&format!("lc:{k}")).and_then(|v| v.first()).cloned();
    let mut out = SidecarData {
        title: m.title.clone(),
        caption: m.caption.clone(),
        copyright: m.copyright.clone(),
        copyright_marked: m.copyright_marked,
        usage_terms: m.usage_terms.clone(),
        copyright_url: m.copyright_url.clone(),
        creator: m.artist.clone(),
        film_stock: lc("filmStock"),
        film_camera: lc("filmCamera"),
        film_lens: lc("filmLens"),
        scan_camera: lc("scanCamera"),
        scan_lens: lc("scanLens"),
        scan_make: lc("scanMake"),
        scan_lens_make: lc("scanLensMake"),
        // LightCraft writes both with one value: where they differ another app changed the standard property
        // (keeping the `lc:` one it doesn't know), so that one wins; `lc:location` is for a sidecar with only it
        // or with a blank standard one (the parser reads that as missing)
        location: m.sublocation.clone().or_else(|| lc("location")),
        city: m.city.clone(),
        state: m.state.clone(),
        country: m.country.clone(),
        gps: lightcraft_catalog::rules::valid_gps(m.gps.as_ref().map(|g| (g.latitude, g.longitude))),
        alt_text: m.alt_text.clone(),
        extended_description: m.extended_description.clone(),
        keywords: (!m.keywords.is_empty() || !m.hierarchical_keywords.is_empty())
            .then(|| lightcraft_catalog::keywords::from_file(&m.keywords, &m.hierarchical_keywords)),
        // A sidecar that has `mwg-rs:Regions` at all (even an empty list) was written by an app that
        // knows about regions, so it's authoritative: its list, empty or not, replaces the catalog's.
        // One without it (most writers, LightCraft's own included, which keeps another app's
        // `mwg-rs:Regions` byte for byte but never writes one) says nothing about regions, and the
        // photo's are kept.
        regions: d.values.contains_key("mwg-rs:Regions").then(|| m.regions.clone()),
        regions_drawn_on: hint.flatten(),
        stored_regions,
        // by its local name, so an undeclared or unusual prefix doesn't hide it
        continues: d.values.keys().any(|k| k.rsplit([':', '}']).next() == Some("HasExtendedXMP")),
        // (only what the regions need: a packet that says nothing else still says nothing)
        orientation: m.orientation.filter(|_| stored_regions || hint.flatten().is_some()),
        captured: m.capture_time.map(|d| d.to_iso()),
        look: crate::profile_refs::look_ref(&d.properties),
        unread: lc(UNREAD).is_some(),
        ..Default::default()
    };
    if let Some(r) = m.rating {
        if r < 0 {
            out.flag = Some(Flag::Reject);
            out.rating = Some(0);
        } else {
            out.rating = Some(r.clamp(0, 5) as u8);
        }
    }
    // LightCraft never writes `-1` beside an `lc:flag` other than `reject`: a `-1` there is a reject another app made
    // after LightCraft's last save (keeping the `lc:` properties it doesn't know), which the older flag doesn't undo
    if let Some(f) = lc("flag").and_then(|f| Flag::parse(&f))
        && out.flag != Some(Flag::Reject)
    {
        out.flag = Some(f);
    }
    if let Some(l) = &m.label {
        out.label = Some(ColorLabel::parse(l.trim()));
        out.label_text = Some(l.trim().to_string());
    }
    let full =
        d.lc_settings.as_deref().and_then(|j| serde_json::from_str::<Value>(j).ok()).and_then(|v| DevelopSettings::from_untrusted_json(&v).ok());
    out.develop = match full {
        Some(mut s) => {
            // (first: the curves' copy knows its masks by the shapes they have here)
            whole_photo::restore(&mut s);
            out.warnings.extend(mask_curves::restore(&mut s, &d.properties));
            out.warnings.extend(mask_mixers::restore(&mut s, &d.properties));
            Some(DevelopPatch::Full(Box::new(s)))
        }
        None if crate::crs::has_adjustments(&d.properties) => {
            let (partial, unmapped) = crate::crs::to_partial_report(&d.properties, Some(&d.values), target, crate::crs_masks::DEFAULT_ASPECT);
            // Lightroom's default profiles are named by nearly every sidecar; our own starting look stands
            // in for them, so only another profile is worth a warning
            let profile = crate::crs::camera_profile_name(&d.properties)
                .filter(|name| !matches!(name.trim(), "Adobe Standard" | "Adobe Color"))
                .map(str::to_string);
            if let Some(name) = profile {
                out.warnings.push(crate::import::ImportWarning {
                    path: String::new(),
                    code: crate::import::ImportWarningCode::CameraProfile,
                    profile: Some(name),
                    mode: None,
                    fields: Vec::new(),
                });
            }
            // Lightroom's Upright: its saved matrix is kept when the photo's frame is known
            // ([`SidecarData::set_frame`]); until then, and whenever it can't be (Guided's guides
            // aren't read), the mode is solved again and the warning says so. Off loses nothing.
            if let Some(mode) = crate::crs::upright_at_risk(&d.properties) {
                out.warnings.push(crate::import::ImportWarning {
                    path: String::new(),
                    code: crate::import::ImportWarningCode::UprightGeometry,
                    profile: None,
                    mode: Some(mode),
                    fields: Vec::new(),
                });
            }
            out.upright = crate::crs::saved_upright(&d.properties);
            // (Upright's analysis record is placed, or reported by the `uprightGeometry` warning above)
            let other: Vec<&str> =
                unmapped.iter().map(String::as_str).filter(|name| *name != "CameraProfile" && !name.starts_with("Upright")).collect();
            // adjustments that may make the photo differ, and bookkeeping that cannot, are
            // separate warnings so the report never sells skipped digests as lost edits (#3050)
            let (adjustments, metadata): (Vec<&str>, Vec<&str>) = other.into_iter().partition(|name| !crate::crs::non_rendering(name));
            if !adjustments.is_empty() {
                out.warnings.push(crate::import::ImportWarning {
                    path: String::new(),
                    code: crate::import::ImportWarningCode::UnmappedXmp,
                    profile: None,
                    mode: None,
                    fields: adjustments.into_iter().map(str::to_string).collect(),
                });
            }
            if !metadata.is_empty() {
                out.warnings.push(crate::import::ImportWarning {
                    path: String::new(),
                    code: crate::import::ImportWarningCode::SkippedXmpMetadata,
                    profile: None,
                    mode: None,
                    fields: metadata.into_iter().map(str::to_string).collect(),
                });
            }
            // (`lc_settings` is only a plain text one; a property of another shape is there all the same)
            out.unread_own_settings = d.values.contains_key("lc:settings");
            Some(DevelopPatch::Partial(partial))
        }
        None => None,
    };
    Ok(out)
}

/// Whether `info`, a fresh probe of photo `p`'s file, shows content that a reload would take: another hash or
/// other dimensions than the catalog has. A physical Duplicate's stored hash is its original's plus `:dup<id>`, which its
/// file's own hash doesn't carry: the two are compared without it. A header-probed original has no stored hash, so a
/// whole-file probe's hash is never equal to it: such a photo whose file is as the import described it (same
/// modification time, size, dimensions, kind, format and preview state) is unchanged, as Reload from Disk takes it, and
/// keeps its path-based key (and with it its smart preview) instead of adopting the hash.
pub(crate) fn content_changed(p: &Photo, info: &crate::media::ProbeInfo) -> bool {
    info.width > 0
        && info.height > 0
        && (info.content_hash.as_deref() != crate::cmd::missing::stored_hash(p) || (info.width, info.height) != (p.width, p.height))
        && !crate::cmd::convert::unchanged_unhashed_source(p, info)
}

/// Photo `p` (`id`) with the reload ops in `ops` ([`crate::cmd::convert::reload_ops_held`]) applied:
/// what its file says now. Ops for other photos (the original or other virtual copies) are skipped.
fn reloaded(p: &Photo, id: PhotoId, ops: &[Op]) -> Photo {
    let mut q = p.clone();
    for op in ops {
        match op {
            Op::SetContent { id: of, width, height, file_size, content_hash, preview_only, preview_checked } if *of == id => {
                (q.width, q.height, q.file_size) = (*width, *height, *file_size);
                q.content_hash.clone_from(content_hash);
                q.preview_only.clone_from(preview_only);
                q.preview_checked.clone_from(preview_checked);
            }
            Op::SetMeta { id: of, meta } if *of == id => q.meta = (**meta).clone(),
            Op::SetCaptured { id: of, captured } if *of == id => q.captured.clone_from(captured),
            Op::SetEmbeddedLens { id: of, lens } if *of == id => q.embedded_lens.clone_from(lens),
            Op::SetAsShotWb { id: of, wb } if *of == id => q.as_shot_wb = *wb,
            Op::SetSourceWb { id: of, wb, relative } if *of == id => (q.as_shot_wb, q.source_relative_wb) = (*wb, *relative),
            Op::Relink { id: of, file_name, source, format, kind } if *of == id => {
                q.file_name.clone_from(file_name);
                q.source.clone_from(source);
                if let Some(format) = format {
                    q.format.clone_from(format);
                }
                q.kind = kind.unwrap_or(q.kind);
            }
            Op::Batch { ops } => q = reloaded(&q, id, ops),
            Op::SetDevelop { id: of, settings, edited, .. } if *of == id => {
                q.develop = settings.clone();
                q.edited.clone_from(edited);
            }
            _ => {}
        }
    }
    q
}

/// What [`merge_into`] did to a photo's develop settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// The develop settings changed.
    pub develop: bool,
    /// The settings named a profile made for another camera than the photo's, and the photo kept its own profile and
    /// Amount ([`crate::presets::kept_own_profile`]): the read counts it (`keptOwnProfile`).
    pub kept_own_profile: bool,
}

/// How far (in degrees, per axis) a sidecar's position may differ from the photo's and still be the same position:
/// the XMP writer rounds to a millionth of a minute (about 1.7e-8°), so this covers it with room to spare.
const GPS_SAME_DEGREES: f64 = 1e-7;

/// Apply sidecar data to a photo record (the sidecar wins, except that a capture time embedded in
/// the file is kept). The develop settings are read in the library's imported profiles `luts`
/// ([`resolved_develop`]) and keep the camera rule ([`crate::presets::fit_profile`]): every read of a
/// sidecar (Read Metadata from File, an import, Synchronize Folder's look for news, a catalogue
/// import) comes here, so all of them agree on what the photo ends with.
pub fn merge_into(p: &mut Photo, sc: &SidecarData, luts: &[crate::cmd::lut_profiles::LutProfile], now: &str) -> Merged {
    if p.captured.is_none() {
        p.captured = sc.captured.clone();
    }
    if let Some(r) = sc.rating {
        p.rating = r;
    }
    if let Some(f) = sc.flag {
        p.flag = f;
    }
    if let Some(l) = sc.label {
        p.label = l;
    }
    let m = &mut p.meta;
    for (src, dst) in [
        (&sc.title, &mut m.title),
        (&sc.caption, &mut m.caption),
        (&sc.copyright, &mut m.copyright),
        (&sc.usage_terms, &mut m.usage_terms),
        (&sc.copyright_url, &mut m.copyright_url),
        (&sc.creator, &mut m.creator),
        (&sc.film_stock, &mut m.film_stock),
        (&sc.film_camera, &mut m.film_camera),
        (&sc.film_lens, &mut m.film_lens),
        (&sc.location, &mut m.location),
        (&sc.city, &mut m.city),
        (&sc.state, &mut m.state),
        (&sc.country, &mut m.country),
        (&sc.alt_text, &mut m.alt_text),
        (&sc.extended_description, &mut m.extended_description),
    ] {
        if let Some(v) = src {
            *dst = v.clone();
        }
    }
    // the file names the film camera as its camera: the device it replaced is the photo's camera and lens, each from
    // its own record (an empty one says the device had none, a lens maker can stand without a lens name)
    if sc.scan_camera.is_some() || sc.scan_make.is_some() {
        m.camera = sc.scan_camera.clone().unwrap_or_default();
        m.make = sc.scan_make.clone().unwrap_or_default();
    }
    if sc.scan_lens.is_some() || sc.scan_lens_make.is_some() {
        m.lens = sc.scan_lens.clone().unwrap_or_default();
        m.lens_make = sc.scan_lens_make.clone().unwrap_or_default();
    }
    // a position another app (or LightCraft, with auto-write) put in the sidecar; a sidecar without one leaves the
    // photo's (from its file) as it is. The XMP writer rounds a position to a millionth of a minute (about 1.7e-8°), so
    // a position within GPS_SAME_DEGREES of the photo's on both axes is the same position and the photo keeps its own.
    if let Some((lat, lon)) = sc.gps {
        let same = m.gps.is_some_and(|(a, b)| (a - lat).abs() <= GPS_SAME_DEGREES && (b - lon).abs() <= GPS_SAME_DEGREES);
        if !same {
            m.gps = sc.gps;
        }
    }
    if let Some(marked) = sc.copyright_marked {
        m.copyright_status = lightcraft_catalog::CopyrightStatus::from_marked(Some(marked));
    }
    if let Some(k) = &sc.keywords {
        m.keywords = k.clone();
    }
    if let Some(r) = &sc.regions {
        m.regions = r.clone();
        // (the photo's size is the upright one)
        if let Some(o) = sc.orientation {
            let stored = if o.swaps_axes() { (p.height, p.width) } else { (p.width, p.height) };
            let frame = if sc.stored_regions { lightcraft_meta::RegionFrame::Stored } else { lightcraft_meta::RegionFrame::Detect };
            lightcraft_meta::upright_regions(&mut m.regions, frame, sc.regions_drawn_on, o, Some(stored));
        }
    }
    let merged = merge_develop(p, sc, luts, now);
    // the profile the photo has once another app's sidecar (no develop settings of ours) is read: its first save
    // beside that sidecar's profile reference keeps the reference while the photo still has it ([`ProfileAtSave`]).
    // A sidecar of ours with values no library had read is recorded too: they are read now, so the next save owns them.
    p.sidecar_read_profile = record_after_read(p, sc);
    merged
}

/// The develop half of [`merge_into`].
fn merge_develop(p: &mut Photo, sc: &SidecarData, luts: &[crate::cmd::lut_profiles::LutProfile], now: &str) -> Merged {
    let mut develop = match resolved_develop(sc, luts).as_ref() {
        Some(DevelopPatch::Full(s)) => (**s).clone(),
        Some(DevelopPatch::Partial(v)) => {
            let mut v = v.clone();
            if let Some(f) = sc.frame {
                // the crop and Lightroom's saved Upright are on the stored image: into the frame the
                // file's orientation and then the photo's own Rotate Left / Right give
                let user = p.develop.orientation;
                // (a frame without a size has no straightened crop here, see `hold_unframed_crop`: the
                // aspect cancels out of the rest)
                crate::crs::crop_in_frame(&mut v, f.orientation.then(user), f.aspect().unwrap_or(1.0));
                if let Some(h) = sc.placed_upright {
                    crate::crs::put_upright_transform(&mut v, lightcraft_pipeline::upright::turned(&h, user));
                }
            }
            if p.width > 0 && p.height > 0 {
                crate::crs_masks::refit_radials(&mut v, crate::crs_masks::DEFAULT_ASPECT, p.width as f64 / p.height as f64);
            }
            lightcraft_develop::apply_partial(&p.develop, &v, 1.0)
        }
        None => return Merged::default(),
    };
    // a profile made for another camera than the photo's stays off it
    let kept_own_profile = crate::presets::fit_profile(luts, &*p, &p.develop.profile, &mut develop);
    if develop == *p.develop {
        return Merged { develop: false, kept_own_profile };
    }
    p.develop = Arc::new(develop);
    p.edited = Some(now.to_string());
    Merged { develop: true, kept_own_profile }
}

/// The develop settings of `sc` as this library reads them: our own settings (`lc:settings`) name a profile by the id
/// it had in the library that wrote the sidecar, which in this one may be another profile's or no profile's. The
/// packet's `crs:Look` (written beside them, [`with_look`]) names the profile by UUID, name and group, and is resolved
/// like a preset's reference ([`crate::profile_refs::resolve`]); the profile it finds among `luts` replaces the id when
/// it is another. A reference that finds no imported profile here gives the photo an id no profile has or can be
/// given ([`unresolved_id`]), never the id as it is: a profile of this library with that id is not the one named (the
/// reference would have found it), and one imported later may be given it (ids are minted from names here). The photo
/// renders without a profile until the named one is imported and the sidecar read again, and a later save keeps the
/// reference ([`Session::profile_reference_known`]). Settings that name one of our built-in profiles or a `.cube`
/// profile of this library are left as they are (a reference beside them is another app's), and so are settings beside
/// a reference to one of the other app's own profiles, which ours never writes.
fn resolved_develop<'a>(sc: &'a SidecarData, luts: &[crate::cmd::lut_profiles::LutProfile]) -> std::borrow::Cow<'a, Option<DevelopPatch>> {
    if let (Some(look), Some(DevelopPatch::Full(s))) = (&sc.look, &sc.develop)
        && s.profile.id.starts_with("lut:")
        // a `.cube` profile of this library never has a reference of ours beside it: a `crs:Look` there is another app's
        && !luts.iter().any(|p| p.id == s.profile.id && p.look.is_none())
    {
        let id = match crate::profile_refs::resolve(look, luts) {
            crate::profile_refs::Resolved::Imported(id) => id,
            // one of the other app's own profiles: ours never writes a reference for those, so it is not ours and the
            // settings stay as they are
            crate::profile_refs::Resolved::BuiltIn(_) | crate::profile_refs::Resolved::OtherAppBuiltIn => {
                return std::borrow::Cow::Borrowed(&sc.develop);
            }
            // (whether or not a profile here has the id now: one imported later could be given it)
            crate::profile_refs::Resolved::NotImported => unresolved_id(look),
        };
        // (a profile without an Amount applies fully, as a preset naming it does, whether or not its id here is the
        // one the settings name)
        let fixed = luts.iter().find(|p| p.id == id).and_then(|p| p.look.as_ref()).is_some_and(|l| !l.supports_amount);
        if id == s.profile.id && (!fixed || s.profile.amount == 100.0) {
            return std::borrow::Cow::Borrowed(&sc.develop);
        }
        let mut s = s.clone();
        s.profile.id = id;
        if fixed {
            s.profile.amount = 100.0;
        }
        return std::borrow::Cow::Owned(Some(DevelopPatch::Full(s)));
    }
    std::borrow::Cow::Borrowed(&sc.develop)
}

/// The id a photo's settings name a profile by when its sidecar's reference (`look`, `crs:Look`) finds no profile in
/// this library and the id the sidecar's settings use is another profile's here: an imported profile's id that no
/// import ever gives (ids are `lut:` and a slug of letters, digits and dashes), so it is never a profile of this
/// library, and a save keeps the reference ([`Session::profile_reference_known`]).
fn unresolved_id(look: &serde_json::Value) -> String {
    let uuid = look.get("uuid").and_then(serde_json::Value::as_str).map(str::trim).filter(|u| !u.is_empty());
    let name = look.get("name").and_then(serde_json::Value::as_str).unwrap_or_default();
    format!("lut:~{}", uuid.map_or_else(|| name.trim().to_lowercase(), str::to_ascii_lowercase))
}

impl SidecarData {
    /// Whether the packet says nothing about the photo. The stored frame is the photo's, not the
    /// packet's: the import gives every sidecar one, an empty `.xmp` beside a turned photo too.
    pub fn says_nothing(&self) -> bool {
        *self == SidecarData { frame: self.frame, ..SidecarData::default() }
    }

    /// The photo's stored image (`None`: not known). With it, [`merge_into`] puts the packet's crop
    /// into LightCraft's frame (as the Lightroom catalog import does) and keeps Lightroom's saved
    /// Upright correction, so the `uprightGeometry` warning is dropped. Without it, or for a
    /// straightened crop on top of a saved Upright (not measured yet), the mode is solved again and
    /// the warning stays, as it does for a frame whose size isn't known. Returns whether the saved
    /// Upright will be kept.
    pub fn set_frame(&mut self, frame: Option<StoredFrame>) -> bool {
        // a size that isn't usable leaves the orientation alone: it is all an unstraightened crop needs
        self.frame = frame.map(|f| if f.sized() { f } else { StoredFrame { width: 0.0, height: 0.0, ..f } });
        self.placed_upright = None;
        self.unframed_crop = None;
        let (Some(saved), Some(f), Some(DevelopPatch::Partial(partial))) =
            (self.upright, self.frame.filter(StoredFrame::sized), self.develop.as_ref())
        else {
            return false;
        };
        if partial.pointer("/crop/geometry/angle").and_then(Value::as_f64).is_some_and(|a| a != 0.0) {
            return false;
        }
        self.placed_upright = crate::crs::upright_in_frame(&saved, f.orientation, f.width, f.height);
        if self.placed_upright.is_some() {
            self.warnings.retain(|w| w.code != crate::import::ImportWarningCode::UprightGeometry);
        }
        self.placed_upright.is_some()
    }

    /// Prepare geometry for an import or reread. Keep unframed crop coordinates out of the
    /// develop settings and retain a diagnostic for the import report.
    pub fn prepare_frame(&mut self, frame: Option<StoredFrame>) -> Option<Value> {
        self.set_frame(frame);
        self.hold_unframed_crop()
    }

    /// Whether the packet's crop or saved Upright needs the photo's stored frame. "No crop" (the
    /// whole image, not straightened) is the same in every frame.
    pub fn needs_frame(&self) -> bool {
        self.upright.is_some() || matches!(&self.develop, Some(DevelopPatch::Partial(v)) if crop_needs_frame(v))
    }

    /// When the file's orientation cannot be read, leave the photo's crop
    /// as it is rather than take Lightroom's crop edges in an unknown frame, and say so. The same
    /// when the orientation is known but not the size of the stored image and the crop is
    /// straightened: the straighten angle turns the crop with the image's aspect. A crop without an
    /// angle doesn't depend on the size, so it is kept. Returns the crop held (as the packet wrote it).
    pub fn hold_unframed_crop(&mut self) -> Option<Value> {
        let Some(DevelopPatch::Partial(partial)) = self.develop.as_mut() else { return None };
        let reason = match self.frame {
            None => "Crop (the file's orientation couldn't be read)",
            Some(f) if !f.sized() && partial.pointer("/crop/geometry/angle").and_then(Value::as_f64).is_some_and(|a| a != 0.0) => {
                "Crop (straightened, and the file's size couldn't be read)"
            }
            Some(_) => return None,
        };
        if !crop_needs_frame(partial) {
            return None;
        }
        let held = partial.as_object_mut()?.remove("crop")?;
        self.unframed_crop = Some(held.clone());
        self.warnings.push(crate::import::ImportWarning {
            path: String::new(),
            code: crate::import::ImportWarningCode::UnmappedXmp,
            profile: None,
            mode: None,
            fields: vec![reason.into()],
        });
        Some(held)
    }

    /// Whether the develop settings it carries state a white balance of their own: complete settings, or a partial that
    /// names numbers or a mode other than Auto. These are this photo's, whatever a preset brought before. A partial
    /// that names Auto alone (what a `crs:` Auto becomes) carries no numbers: Auto is then to be worked out.
    fn names_wb(&self) -> bool {
        match &self.develop {
            Some(DevelopPatch::Full(_)) => true,
            Some(DevelopPatch::Partial(v)) => v
                .get("wb")
                .and_then(Value::as_object)
                .is_some_and(|w| ["temp", "tint", "scale"].iter().any(|k| w.contains_key(*k)) || w.get("mode").is_some_and(|m| m != "auto")),
            None => false,
        }
    }

    /// Whether the develop settings it carries state both white balance numbers: nothing is left of what a preset
    /// brought before.
    pub(crate) fn states_wb_numbers(&self) -> bool {
        match &self.develop {
            Some(DevelopPatch::Full(_)) => true,
            Some(DevelopPatch::Partial(v)) => ["temp", "tint"].iter().all(|k| v.get("wb").is_some_and(|w| w.get(k).is_some())),
            None => false,
        }
    }

    /// Whether the develop settings it carries select Auto white balance without numbers (a partial that names the mode
    /// `auto` alone): the Auto is this photo's own only once worked out on its pixels.
    pub(crate) fn selects_auto_alone(&self) -> bool {
        match &self.develop {
            Some(DevelopPatch::Partial(v)) => !self.names_wb() && v.get("wb").and_then(|w| w.get("mode")).is_some_and(|m| m == "auto"),
            _ => false,
        }
    }

    /// Whether the develop settings it carries may convert a negative (a complete settings with the conversion on, or a
    /// partial that names a `negative` object).
    pub(crate) fn converts_negative(&self) -> bool {
        match &self.develop {
            Some(DevelopPatch::Full(d)) => lightcraft_pipeline::negative::enabled(d),
            Some(DevelopPatch::Partial(v)) => v.get("negative").is_some(),
            None => false,
        }
    }

    /// Read the label through the catalog's label names: other editors write the label's name
    /// (a custom set's "To Do" as well as "Red"); unknown names clear the label.
    pub fn resolve_label(mut self, cat: &lightcraft_catalog::Catalog) -> Self {
        if let Some(t) = &self.label_text {
            self.label = Some(if t.is_empty() { None } else { cat.label_from_name(t) });
        }
        self
    }

    /// Whether reading the packet is recorded on the photo ([`lightcraft_catalog::Photo::sidecar_read_profile`]).
    fn is_recorded(&self) -> bool {
        self.unread || !matches!(self.develop, Some(DevelopPatch::Full(_)))
    }

    /// Note the other sidecar beside `original`, the file of `p`, in a packet read for it, where this read adds a record or
    /// takes it away. A photo without a record takes each one with LightCraft's settings for its library's own
    /// ([`ProfileAtSave::ours`]): a new record has to go on saying so of that one, and one that goes must not begin to.
    /// `lookup` leaves out a stem sidecar that is another photo's.
    pub(crate) fn note_other(&mut self, p: &Photo, original: &str, lookup: SidecarLookup) {
        if p.sidecar_read_profile.is_none() == self.is_recorded() {
            self.other_beside = self.find_other(original, lookup);
        }
    }

    /// [`Self::note_other`] for a file that an import adds as `original`: the photo starts with an empty record.
    /// A sidecar with LightCraft's own settings may be recorded as saved.
    pub(crate) fn note_other_at_import(&mut self, original: &str) {
        let lookup = SidecarLookup { naming: SidecarNaming::Stem, owns_stem: true, region_frame: Default::default(), jpeg_develop: false };
        self.other_beside = if self.is_recorded() { None } else { self.find_other(original, lookup) };
    }

    /// A sidecar beside `original` that isn't the one read.
    fn find_other(&self, original: &str, lookup: SidecarLookup) -> Option<SidecarEnding> {
        let read = self.beside_file.as_ref()?.beside(original);
        let is_read = |at: &Path| read.as_deref().is_some_and(|read| one_entry(read, at));
        let other = |at: PathBuf| {
            let another = at.is_file() && !is_read(&at);
            another.then(|| SidecarEnding::of(&at, original)).flatten()
        };
        lookup.candidates(original).find_map(other)
    }

    /// Overlay fields supplied by `other` onto `self`: any field present in `other`
    /// replaces the one in `self`.
    pub fn override_with(&mut self, other: SidecarData) {
        self.unread |= other.beside_file.is_some() && other.is_recorded();
        self.beside_file = other.beside_file.or_else(|| self.beside_file.take());
        if other.rating.is_some() {
            self.rating = other.rating;
            if self.flag == Some(Flag::Reject) && other.flag.is_none() {
                self.flag = Some(Flag::None);
            }
        }
        if other.flag.is_some() {
            self.flag = other.flag;
        }
        if other.label.is_some() {
            self.label = other.label;
            self.label_text = other.label_text;
        }
        if other.title.is_some() {
            self.title = other.title;
        }
        if other.caption.is_some() {
            self.caption = other.caption;
        }
        if other.copyright.is_some() {
            self.copyright = other.copyright;
        }
        if other.copyright_marked.is_some() {
            self.copyright_marked = other.copyright_marked;
        }
        if other.usage_terms.is_some() {
            self.usage_terms = other.usage_terms;
        }
        if other.copyright_url.is_some() {
            self.copyright_url = other.copyright_url;
        }
        if other.creator.is_some() {
            self.creator = other.creator;
        }
        if other.film_stock.is_some() {
            self.film_stock = other.film_stock;
        }
        if other.film_camera.is_some() {
            self.film_camera = other.film_camera;
        }
        if other.film_lens.is_some() {
            self.film_lens = other.film_lens;
        }
        if other.scan_camera.is_some() {
            self.scan_camera = other.scan_camera;
        }
        if other.scan_lens.is_some() {
            self.scan_lens = other.scan_lens;
        }
        if other.scan_make.is_some() {
            self.scan_make = other.scan_make;
        }
        if other.scan_lens_make.is_some() {
            self.scan_lens_make = other.scan_lens_make;
        }
        if other.location.is_some() {
            self.location = other.location;
        }
        if other.city.is_some() {
            self.city = other.city;
        }
        if other.state.is_some() {
            self.state = other.state;
        }
        if other.country.is_some() {
            self.country = other.country;
        }
        // (no `if` here: with the film-scan fields main added above, `override_with` is at the complexity limit)
        self.gps = other.gps.or(self.gps);
        if other.alt_text.is_some() {
            self.alt_text = other.alt_text;
        }
        if other.extended_description.is_some() {
            self.extended_description = other.extended_description;
        }
        if other.keywords.is_some() {
            self.keywords = other.keywords;
        }
        if other.regions.is_some() {
            self.regions = other.regions;
            // The size the regions were drawn on describes them, so it always goes with them: a replacement with a
            // `mwg-rs:Rotation` or no `AppliedToDimensions` must not be turned by the earlier packet's size.
            self.regions_drawn_on = other.regions_drawn_on;
            // Read as drawn on the photo as stored (either packet), the orientation goes with them too. Under `Detect`
            // (neither packet is read as stored) the earlier packet's orientation stays, as it always has: it is also
            // the photo's own orientation.
            if self.stored_regions || other.stored_regions {
                self.stored_regions = other.stored_regions;
                self.orientation = other.orientation;
            }
        }
        if other.captured.is_some() {
            self.captured = other.captured;
        }
        if other.develop.is_some() {
            self.develop = other.develop;
            // (the profile reference goes with the settings it stands beside)
            self.look = other.look;
            self.upright = other.upright;
            self.warnings = other.warnings;
        } else {
            self.warnings.extend(other.warnings);
        }
    }

    /// Take the orientation of the photo file at `original` (LightCraft shows the photo turned by it, and the packet
    /// may not repeat it) when the regions need it: they were drawn on a stated size ([`SidecarData::regions_drawn_on`])
    /// or are read as drawn on the photo as stored ([`SidecarData::stored_regions`]). Only then is the file read
    /// ([`file_orientation`]).
    pub fn with_file_orientation(self, original: &str) -> Self {
        if self.regions_drawn_on.is_none() && !self.stored_regions {
            return self;
        }
        // Read as drawn on the photo as stored, the boxes turn only by an orientation the photo is shown by: the
        // file's Exif (a raw's decoder), not one only an XMP packet states, and normal when it states none.
        if self.stored_regions {
            return SidecarData { orientation: file_orientation_in(original, false), ..self };
        }
        SidecarData { orientation: file_orientation(original).or(self.orientation), ..self }
    }

    /// [`SidecarData::with_file_orientation`] without reading the file again: `done` is the same packet parsed
    /// again and already given the file's orientation, so what the file stated is taken from it.
    fn with_orientation_of(self, done: &SidecarData) -> Self {
        if self.regions_drawn_on.is_none() && !self.stored_regions {
            return self;
        }
        SidecarData { orientation: done.orientation, ..self }
    }
}

/// The orientation the photo file at `path` states, matching what the import stores on [`crate::media::ProbeInfo`]:
/// for a raw, the decoder's (`lightcraft_raw::probe_info`: CIFF for a CRW, the raw IFD for a MEF, …); otherwise Exif,
/// else XMP, as [`lightcraft_meta::extract`] reads it. A file shorter than [`ORIENTATION_SPAN`] is read whole. Most
/// non-raws state it in the Exif of their first [`ORIENTATION_SPAN`]; when that part doesn't, the Exif may come later
/// ([`late_orientation`]). A WebP's or PNG's chunks are always walked, since the last Exif chunk is the one that counts
/// ([`webp_orientation`], [`png_orientation`]).
fn file_orientation(path: &str) -> Option<lightcraft_meta::Orientation> {
    file_orientation_in(path, true)
}

/// [`file_orientation`] with `xmp` false leaves out an orientation only the file's XMP states: the photo is shown by
/// its Exif (a raw's decoder) alone, so that is the frame its stored pixels are in.
fn file_orientation_in(path: &str, xmp: bool) -> Option<lightcraft_meta::Orientation> {
    // not `File::open`: an original that is now a FIFO would wait for a writer (#5634)
    let mut file = crate::read_file::open_regular(path).ok()?;
    let mut head = Vec::new();
    (&mut file).take(ORIENTATION_SPAN).read_to_end(&mut head).ok()?;
    // Import takes a raw's orientation from the decoder, not from Exif IFD0 / XMP alone. Re-read and sync must do the
    // same, or face boxes turned at import are put back and Synchronize Folder reports changes every pass (#2857).
    if lightcraft_raw::probe(&head).is_some() {
        let bytes = if (head.len() as u64) < ORIENTATION_SPAN {
            head
        } else {
            file.rewind().ok()?;
            let mut all = Vec::new();
            file.read_to_end(&mut all).ok()?;
            all
        };
        return match lightcraft_raw::probe_info(&bytes) {
            Ok(raw) => Some(raw.orientation),
            // unsupported / preview-only: same fallback the import uses (`ProbeInfo::orientation` from meta)
            Err(_) if xmp => lightcraft_meta::extract(&bytes).orientation,
            Err(_) => lightcraft_meta::exif_orientation(&bytes),
        };
    }
    if (head.len() as u64) < ORIENTATION_SPAN {
        return if xmp { lightcraft_meta::extract(&head).orientation } else { lightcraft_meta::exif_orientation(&head) };
    }
    if head.get(..4) == Some(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        return webp_orientation(&mut file, xmp);
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return png_orientation(&mut file, xmp);
    }
    if let Some(o) = exif_orientation(&head, xmp) {
        return Some(o);
    }
    late_orientation(&mut file, &head, xmp).or_else(|| xmp.then(|| lightcraft_meta::extract(&head).orientation).flatten())
}

/// The orientation the Exif in `bytes` (a file, or the start of one) states, leaving out a separate XMP packet. With
/// `xmp_counts`, the one the Exif holds in tag 700 counts, as in [`lightcraft_meta::read_exif`]; without, only the
/// first IFD's own tag does, as [`lightcraft_meta::exif_orientation`] reads it (what the import's
/// [`crate::media::ProbeInfo::stated_orientation`] is).
fn exif_orientation(bytes: &[u8], xmp_counts: bool) -> Option<lightcraft_meta::Orientation> {
    if !xmp_counts {
        return lightcraft_meta::exif_orientation(bytes);
    }
    lightcraft_meta::embedded(bytes).exif.as_deref().map(lightcraft_meta::read_exif).and_then(|m| m.orientation)
}

/// The orientation of a JPEG, TIFF or PSD whose `head` has no Exif stating it, found by the file's structure without
/// reading its image data (a JPEG's Exif can follow other long segments, many TIFF writers put the first IFD after the
/// strips, and a PSD's image resources can outgrow `head`). As the import does, a JPEG takes its first Exif segment,
/// else, with `xmp_counts`, its first XMP segment; without it only the Exif (a TIFF IFD's own orientation tag) counts.
fn late_orientation(file: &mut (impl Read + Seek), head: &[u8], xmp_counts: bool) -> Option<lightcraft_meta::Orientation> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    file.rewind().ok()?;
    match head.get(..4)? {
        [0xff, 0xd8, ..] => {
            let (mut exif_seen, mut xmp) = (false, None);
            let exif = read_jpeg_app1(file, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS, |segment| {
                let embedded = lightcraft_meta::embedded(segment);
                if embedded.exif.is_some() && !exif_seen {
                    // the first Exif segment ends the walk if it states one; later ones don't count (the packet in its
                    // tag 700 only with `xmp_counts`, as [`exif_orientation`] reads it)
                    exif_seen = true;
                    return exif_orientation(segment, xmp_counts);
                }
                if xmp_counts && xmp.is_none() {
                    xmp = embedded.xmp.map(|x| lightcraft_meta::parse_xmp(&x).ok().and_then(|x| x.metadata.orientation));
                }
                None
            });
            // orientation is best effort: a walk cut short by a read error keeps what it found before it
            exif.ok().flatten().or(xmp.flatten())
        }
        b"II*\0" | b"MM\0*" => tiff_orientation(file, 0, len, xmp_counts),
        b"8BPS" => psd_orientation(file, xmp_counts),
        _ => None,
    }
}

/// A WebP's orientation as the import takes it: from its last `EXIF` chunk, else, with `xmp_counts`, its last `XMP `
/// chunk, in whichever order they come; without it only the Exif (its IFD's own orientation tag) counts. The chunk
/// headers are walked from the start of `file` (at most [`WEBP_CHUNK_STEPS`], ending at a chunk that runs past the end
/// of the file); then only the first IFD of the EXIF chunk is read, whatever its size ([`tiff_orientation`]), and the
/// XMP chunk if it is at most [`ORIENTATION_SPAN`].
fn webp_orientation(file: &mut (impl Read + Seek), xmp_counts: bool) -> Option<lightcraft_meta::Orientation> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    let (mut exif, mut xmp) = (None, None);
    let mut at = 12u64;
    for _ in 0..WEBP_CHUNK_STEPS {
        let mut header = [0; 8];
        if file.seek(SeekFrom::Start(at)).is_err() || file.read_exact(&mut header).is_err() {
            break;
        }
        let [a, b, c, d, s0, s1, s2, s3] = header;
        let size = u64::from(u32::from_le_bytes([s0, s1, s2, s3]));
        let Some(end) = at.checked_add(8 + size).filter(|&end| end <= len) else { break };
        match &[a, b, c, d] {
            b"EXIF" => exif = Some((at + 8, end)),
            b"XMP " => xmp = Some((at + 8, size)),
            _ => {}
        }
        // chunks are padded to an even size
        at = end + (size & 1);
    }
    if let Some(o) = exif.and_then(|(start, end)| exif_chunk_orientation(file, start, end, xmp_counts)) {
        return Some(o);
    }
    let (start, size) = xmp.filter(|_| xmp_counts)?;
    xmp_orientation(file, start, size)
}

/// How many chunks [`webp_orientation`] passes over (an animated WebP has one per frame).
const WEBP_CHUNK_STEPS: usize = 4096;

/// The orientation the Exif chunk from `start` to `end` in `file` states: its TIFF stream comes after an `Exif\0\0` if
/// the chunk starts with one (as `strip_exif_header` takes it).
fn exif_chunk_orientation(file: &mut (impl Read + Seek), start: u64, end: u64, xmp_counts: bool) -> Option<lightcraft_meta::Orientation> {
    let mut prefix = [0; 5];
    file.seek(SeekFrom::Start(start)).ok()?;
    let prefixed = start + 6 <= end && file.read_exact(&mut prefix).is_ok() && &prefix == b"Exif\0";
    tiff_orientation(file, if prefixed { start + 6 } else { start }, end, xmp_counts)
}

/// A PNG's orientation as the import takes it: from its last `eXIf` chunk, else, with `xmp_counts`, its last
/// uncompressed XMP `iTXt` chunk, wherever they come (a writer may put them after the image data); without it only the
/// Exif (its IFD's own orientation tag) counts. The chunk headers are walked from the start of `file` to `IEND` (at
/// most [`png_chunk_steps`], ending at a chunk that runs past the end of the file); then only the first IFD of the
/// `eXIf` chunk is read, whatever its size ([`tiff_orientation`]), and the `iTXt` chunk if it is at most
/// [`ORIENTATION_SPAN`].
fn png_orientation(file: &mut (impl Read + Seek), xmp_counts: bool) -> Option<lightcraft_meta::Orientation> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    let (mut exif, mut xmp) = (None, None);
    let mut at = 8u64;
    for _ in 0..png_chunk_steps(len) {
        let (mut header, mut key) = ([0; 8], [0; 19]);
        if at + 12 > len || file.seek(SeekFrom::Start(at)).is_err() || file.read_exact(&mut header).is_err() {
            break;
        }
        let [s0, s1, s2, s3, a, b, c, d] = header;
        let size = u64::from(u32::from_be_bytes([s0, s1, s2, s3]));
        let Some(end) = at.checked_add(8 + size).filter(|&end| end <= len) else { break };
        match &[a, b, c, d] {
            b"eXIf" => exif = Some((at + 8, end)),
            // the keyword, then compression flag 0
            b"iTXt" if size >= 20 && file.read_exact(&mut key).is_ok() && &key == b"XML:com.adobe.xmp\0\0" => xmp = Some((at + 8, size)),
            b"IEND" => break,
            _ => {}
        }
        // past the chunk's CRC
        at = end + 4;
    }
    if let Some(o) = exif.and_then(|(start, end)| exif_chunk_orientation(file, start, end, xmp_counts)) {
        return Some(o);
    }
    let (start, size) = xmp.filter(|_| xmp_counts)?;
    let chunk = read_within_span(file, start, size)?;
    // keyword\0 compression-flag compression-method language\0 translated\0 text
    let text = chunk.get(20..)?.splitn(3, |&c| c == 0).nth(2)?;
    lightcraft_meta::parse_xmp(&String::from_utf8_lossy(text)).ok()?.metadata.orientation
}

/// How many chunks [`png_orientation`] passes over in a file of `len` bytes: 4096 and one per KiB of the file, at most
/// 2^20. Image data is often split into many `IDAT` chunks (libpng writes 8 KiB ones by default), so the limit grows
/// with the file; each chunk costs two system calls, so a short file of empty chunks can't hold a worker for seconds.
fn png_chunk_steps(len: u64) -> u64 {
    (4096 + len / 1024).min(1 << 20)
}

/// A PSD's or PSB's orientation as the import takes it, from its image resources: the file's start up to their end is
/// read if it is at most [`PSD_RESOURCES_SPAN`]. They come before the layers and the image data, after the 26-byte
/// header and the colour-mode data; each of those two sections starts with its length. The XMP there counts, when the
/// Exif states no orientation, only with `xmp_counts`; without it only the Exif does.
fn psd_orientation(file: &mut (impl Read + Seek), xmp_counts: bool) -> Option<lightcraft_meta::Orientation> {
    let mut length = [0; 4];
    file.seek(SeekFrom::Start(26)).ok()?;
    file.read_exact(&mut length).ok()?;
    let resources = 30 + u64::from(u32::from_be_bytes(length));
    file.seek(SeekFrom::Start(resources)).ok()?;
    file.read_exact(&mut length).ok()?;
    let end = resources + 4 + u64::from(u32::from_be_bytes(length));
    if end > PSD_RESOURCES_SPAN {
        return None;
    }
    file.rewind().ok()?;
    let mut bytes = Vec::new();
    (&mut *file).take(end).read_to_end(&mut bytes).ok()?;
    if xmp_counts { lightcraft_meta::extract(&bytes).orientation } else { lightcraft_meta::exif_orientation(&bytes) }
}

/// How far into a PSD or PSB [`psd_orientation`] reads.
const PSD_RESOURCES_SPAN: u64 = 16 * 1024 * 1024;

/// The orientation the TIFF stream from `start` to `end` in `file` states in its first IFD (a TIFF file, or the Exif
/// block of a WebP's EXIF chunk; its offsets count from `start`, and nothing past `end` is read). Only the IFD's 12-byte
/// entries are read (at most 65535 of them, under 1 MiB): its orientation tag, else, with `xmp_counts` (as
/// [`lightcraft_meta::read_exif`] does), the XMP packet its tag 700 holds, read if it is at most [`ORIENTATION_SPAN`].
/// Without it only the IFD's own orientation tag counts.
fn tiff_orientation(file: &mut (impl Read + Seek), start: u64, end: u64, xmp_counts: bool) -> Option<lightcraft_meta::Orientation> {
    // where the `len` bytes at `offset` in the stream are in the file, when all of them are in the stream
    let within = |offset: u32, len: u64| {
        let at = start.checked_add(u64::from(offset))?;
        (at.checked_add(len)? <= end).then_some(at)
    };
    file.seek(SeekFrom::Start(within(0, 8)?)).ok()?;
    let mut header = [0; 8];
    file.read_exact(&mut header).ok()?;
    let [b0, b1, b2, b3, i0, i1, i2, i3] = header;
    let le = match &[b0, b1, b2, b3] {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let u16_of = |b: [u8; 2]| if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) };
    let u32_of = |b: [u8; 4]| if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) };
    let ifd = u32_of([i0, i1, i2, i3]);
    file.seek(SeekFrom::Start(within(ifd, 2)?)).ok()?;
    let mut count = [0; 2];
    file.read_exact(&mut count).ok()?;
    let count = u16_of(count);
    within(ifd, 2 + 12 * u64::from(count))?;
    let mut entries = vec![0; usize::from(count) * 12];
    file.read_exact(&mut entries).ok()?;
    let mut xmp = None;
    for &[t0, t1, y0, y1, c0, c1, c2, c3, v0, v1, v2, v3] in entries.as_chunks::<12>().0 {
        let (tag, kind, count) = (u16_of([t0, t1]), u16_of([y0, y1]), u32_of([c0, c1, c2, c3]));
        match (tag, kind) {
            // exactly one SHORT (with more, the field also holds a second value, or an offset to them all)
            (274, 3) if count == 1 => {
                let v = u16_of([v0, v1]);
                if (1..=8).contains(&v) {
                    return Some(lightcraft_meta::Orientation::from_exif(v));
                }
            }
            // BYTE or UNDEFINED, at an offset (a packet longer than the field's four bytes)
            (700, 1 | 7) if xmp_counts && count > 4 => xmp = Some((u32_of([v0, v1, v2, v3]), u64::from(count))),
            _ => {}
        }
    }
    let (offset, len) = xmp?;
    xmp_orientation(file, within(offset, len)?, len)
}

/// The orientation the XMP packet of `len` bytes at `at` in `file` states, read if it is at most [`ORIENTATION_SPAN`].
fn xmp_orientation(file: &mut (impl Read + Seek), at: u64, len: u64) -> Option<lightcraft_meta::Orientation> {
    let packet = read_within_span(file, at, len)?;
    lightcraft_meta::parse_xmp(&String::from_utf8_lossy(&packet)).ok()?.metadata.orientation
}

/// The `len` bytes at `at` in `file`, read if they are at most [`ORIENTATION_SPAN`].
fn read_within_span(file: &mut (impl Read + Seek), at: u64, len: u64) -> Option<Vec<u8>> {
    if len > ORIENTATION_SPAN {
        return None;
    }
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut bytes = Vec::new();
    (&mut *file).take(len).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// How much of a photo file [`file_orientation`] reads first.
const ORIENTATION_SPAN: u64 = 1 << 20;

/// The sidecar packet for a photo; the colour label is written by its name in `cat` (custom
/// label names included, as other editors do).
pub fn sidecar_packet(p: &Photo, cat: &lightcraft_catalog::Catalog) -> String {
    sidecar_packet_with(p, cat, false, None, crate::export::MetadataPolicy::All)
}

/// [`sidecar_packet`], without any location (GPS, sublocation, city, state, country) when
/// `remove_location` is set (an export with "Remove location info"). `rights` replaces the photo's rights
/// fields (an export's override, issue #5067): for an Original export it goes in the XMP sidecar, and the
/// copied original's own embedded metadata is unchanged. `policy` is the export's metadata policy for the film
/// fields: All writes the film stock, camera and lens, All except camera the stock only, Copyright and None none.
pub fn sidecar_packet_with(
    p: &Photo,
    cat: &lightcraft_catalog::Catalog,
    remove_location: bool,
    rights: Option<&crate::export::RightsOverride>,
    policy: crate::export::MetadataPolicy,
) -> String {
    use crate::export::MetadataPolicy;
    let nz = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    // Names in `dc:subject`, paths in `lr:hierarchicalSubject` (`keywords::to_file`).
    let keywords = lightcraft_catalog::keywords::to_file(&p.meta.keywords);
    let meta = lightcraft_meta::Metadata {
        software: Some("LightCraft".into()),
        title: nz(&p.meta.title),
        caption: nz(&p.meta.caption),
        alt_text: nz(&p.meta.alt_text),
        extended_description: nz(&p.meta.extended_description),
        sublocation: nz(&p.meta.location),
        city: nz(&p.meta.city),
        state: nz(&p.meta.state),
        country: nz(&p.meta.country),
        copyright: nz(&p.meta.copyright),
        copyright_marked: p.meta.copyright_status.marked(),
        usage_terms: nz(&p.meta.usage_terms),
        copyright_url: nz(&p.meta.copyright_url),
        artist: nz(&p.meta.creator),
        keywords: keywords.flat,
        hierarchical_keywords: keywords.hierarchical,
        // a reject with no stars is `xmp:Rating="-1"`, the XMP convention other apps read (and the
        // one a reject was read from); a rated reject keeps its stars, the reject in `lc:flag`
        rating: Some(if p.flag == Flag::Reject && p.rating == 0 { -1 } else { p.rating.min(5) as i8 }),
        label: p.label.map(|l| cat.label_name(l)),
        capture_time: p.captured.as_deref().and_then(lightcraft_meta::DateTime::parse_iso),
        gps: p.meta.gps.map(|(latitude, longitude)| lightcraft_meta::Gps { latitude, longitude, altitude: None }),
        ..Default::default()
    };
    let mut meta = meta;
    if let Some(r) = rights {
        r.apply(&mut meta);
    }
    if remove_location {
        (meta.sublocation, meta.city, meta.state, meta.country, meta.gps) = (None, None, None, None, None);
    }
    let settings = whole_photo::settings_json(&p.develop);
    let flag = match p.flag {
        Flag::None => "none",
        Flag::Pick => "pick",
        Flag::Reject => "reject",
    };
    let mut lc = vec![("settings", settings.as_str()), ("flag", flag)];
    if !remove_location && !p.meta.location.trim().is_empty() {
        lc.push(("location", p.meta.location.as_str()));
    }
    for (key, value) in [("filmStock", &p.meta.film_stock), ("filmCamera", &p.meta.film_camera), ("filmLens", &p.meta.film_lens)] {
        let allowed = match policy {
            MetadataPolicy::All => true,
            MetadataPolicy::AllExceptCamera => key == "filmStock",
            MetadataPolicy::Copyright | MetadataPolicy::None => false,
        };
        if allowed && !value.trim().is_empty() {
            lc.push((key, value.as_str()));
        }
    }
    let packet = mask_curves::with_copy(lightcraft_meta::write_xmp_lc(&meta, &lc), &p.develop);
    mask_mixers::with_copy(packet, &p.develop)
}

/// `packet` (a fresh sidecar packet from [`sidecar_packet_with`]) with `look` (a
/// [`crate::profile_refs::sidecar_look`] value) as its `crs:Look`: the profile's name, group, UUID
/// and amount, in the photo's description, where the other app and [`crate::profile_refs::look_ref`]
/// read them. `None` leaves the packet as it is.
pub fn with_look(packet: String, look: Option<&Value>) -> String {
    let Some(look) = look else { return packet };
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let text = |k: &str| look.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let Some(name) = text("name") else { return packet };
    // the amount as a fraction (1 = 100 %), as the field is stored
    let amount = look.get("amount").and_then(Value::as_f64).filter(|a| a.is_finite()).map_or(1.0, |a| (a / 100.0).clamp(0.0, 2.0));
    let mut attrs = format!(r#"crs:Name="{}" crs:Amount="{amount}""#, esc(name));
    if let Some(u) = text("uuid") {
        attrs += &format!(r#" crs:UUID="{}""#, esc(&u.to_ascii_uppercase()));
    }
    let group = text("group")
        .map(|g| format!(r#"<crs:Group><rdf:Alt><rdf:li xml:lang="x-default">{}</rdf:li></rdf:Alt></crs:Group>"#, esc(g)))
        .unwrap_or_default();
    let element = format!("\n   <crs:Look><rdf:Description {attrs}>{group}</rdf:Description></crs:Look>");
    with_property(packet, "crs", lightcraft_meta::CRS_NS, &element)
}

/// `packet` with `element`, a property in the namespace `uri` written with `prefix`, in its first description (the one a
/// merge takes the photo's properties from), which declares the namespace.
fn with_property(packet: String, prefix: &str, uri: &str, element: &str) -> String {
    let Some(start) = packet.find("<rdf:Description") else { return packet };
    let Some(close) = packet.get(start..).and_then(|t| t.find('>')).map(|i| start + i) else { return packet };
    let self_closing = packet.get(..close).is_some_and(|h| h.ends_with('/'));
    let head_end = if self_closing { close - 1 } else { close };
    let (Some(head), Some(tail)) = (packet.get(..head_end), packet.get(close + 1..)) else { return packet };
    let ns = if head.get(start..).is_some_and(|t| t.contains(&format!("xmlns:{prefix}="))) {
        String::new()
    } else {
        format!("\n    xmlns:{prefix}=\"{uri}\"")
    };
    if self_closing { format!("{head}{ns}>{element}\n  </rdf:Description>{tail}") } else { format!("{head}{ns}>{element}{tail}") }
}

/// The properties LightCraft writes and owns in a sidecar: replaced on every save (removed when
/// LightCraft has no value, so clearing a field clears it in the file too, unless it never read the
/// sidecar: [`unread_properties`]). All of them are read back on import and by Read Metadata from File.
pub const OWNED: &[&str] = &[
    "xmp:Rating",
    "xmp:Label",
    "dc:title",
    "dc:description",
    "dc:rights",
    "dc:creator",
    "dc:subject",
    "lr:hierarchicalSubject",
    "Iptc4xmpCore:Location",
    "Iptc4xmpCore:AltTextAccessibility",
    "Iptc4xmpCore:ExtDescrAccessibility",
    "photoshop:City",
    "photoshop:State",
    "photoshop:Country",
    "xmpRights:Marked",
    "xmpRights:UsageTerms",
    "xmpRights:WebStatement",
    "lc:*",
    mask_curves::PROPERTY,
    mask_mixers::PROPERTY,
];

/// Properties replaced only when LightCraft has a value (capture time; GPS, which a sidecar
/// without one leaves as the file has it): otherwise the sidecar's own value stays. Anything else LightCraft
/// writes (`xmp:CreatorTool`) goes only into new sidecars.
pub const OWNED_IF_STATED: &[&str] = &["exif:DateTimeOriginal", "photoshop:DateCreated", "exif:GPSLatitude", "exif:GPSLongitude"];

/// The `lc:` property that names the [`OWNED`] properties a save left in a sidecar because LightCraft had never read
/// them (`dc:title dc:description`), so later saves leave them too ([`unread_properties`]).
const UNREAD: &str = "unread";

/// The [`OWNED`] properties a save of `fresh` leaves in the sidecar `old`: those `old` states, `fresh` has no value
/// for, and LightCraft never read. An empty field in the library then says nothing about the file, where after a read
/// it says that the user cleared it. `read`: another app's sidecar was read into the photo since the last save
/// ([`ProfileAtSave::read`]), so nothing is unread. In a sidecar this library has saved, only what that save listed
/// ([`UNREAD`]) still is; a property LightCraft has had a value for since is off the list, so clearing it clears it in
/// the file. LightCraft's settings alone don't tell that: another library can have written them (`ours`,
/// [`ProfileAtSave::ours`]). A rating always has a value (0 is one), so it is always LightCraft's.
fn unread_properties(old: &str, fresh: &str, read: bool, ours: bool) -> Vec<&'static str> {
    const KEYWORDS: [&str; 2] = ["dc:subject", "lr:hierarchicalSubject"];
    if read {
        return Vec::new();
    }
    let parse = |t: &str| lightcraft_meta::parse_xmp(t.strip_prefix('\u{feff}').unwrap_or(t)).ok();
    let (Some(old), Some(fresh)) = (parse(old), parse(fresh)) else { return Vec::new() };
    let left = old.properties.get(&format!("lc:{UNREAD}")).and_then(|v| v.first()).map_or("", String::as_str);
    let unread = |name: &str| !ours || old.lc_settings.is_none() || left.split_ascii_whitespace().any(|n| n == name);
    // (one list of keywords, written in two ways: the file's paths beside LightCraft's names would be read as both)
    let keywords = KEYWORDS.iter().any(|n| fresh.properties.contains_key(*n));
    let stated = |name: &str| fresh.properties.contains_key(name) || (keywords && KEYWORDS.contains(&name));
    OWNED
        .iter()
        .copied()
        .filter(|name| !matches!(*name, "xmp:Rating" | "lc:*" | mask_curves::PROPERTY))
        .filter(|name| old.properties.contains_key(*name) && unread(name) && !stated(name))
        .collect()
}

/// `packet` (a fresh sidecar packet) with `unread` listed in it ([`UNREAD`]).
fn with_unread(packet: String, unread: &[&str]) -> String {
    if unread.is_empty() {
        return packet;
    }
    let settings = "<lc:settings>";
    packet.replacen(settings, &format!("<lc:{UNREAD}>{}</lc:{UNREAD}>\n   {settings}", unread.join(" ")), 1)
}

/// The other app's properties that stand beside LightCraft's develop settings, added to [`OWNED`] whenever the
/// packet written carries those settings (`lc:settings`, itself owned and replaced on every save): the profile
/// reference (`crs:Look`, [`with_look`]) is then LightCraft's, written when the photo's profile has one and removed
/// when it hasn't, so a reference to a profile the photo no longer uses never stays behind (the other app would keep
/// showing it, and LightCraft's own read would take it back, [`merge_into`]). A packet without
/// develop settings of ours leaves another app's reference as it is, and so does a save that doesn't change the
/// profile of a photo whose reference is another app's ([`look_reference_replaced`]).
pub const DEVELOP_OWNED: &[&str] = &["crs:Look"];

/// The properties a save of `fresh` replaces in an existing sidecar: [`OWNED`], plus [`GPS_OWNED`] /
/// [`CAPTURED_OWNED`] for a photo whose position / capture time is LightCraft's, plus [`DEVELOP_OWNED`] when `fresh`
/// carries LightCraft's develop settings.
pub fn owned_properties(fresh: &str, gps_owned: bool, captured_owned: bool) -> Vec<&'static str> {
    let develop_owned = lightcraft_meta::parse_xmp(fresh).is_ok_and(|d| d.lc_settings.is_some());
    OWNED
        .iter()
        .chain(if gps_owned { GPS_OWNED } else { &[] })
        .chain(if captured_owned { CAPTURED_OWNED } else { &[] })
        .chain(if develop_owned { DEVELOP_OWNED } else { &[] })
        .copied()
        .collect()
}

/// GPS properties added to [`OWNED`] for a photo whose position was set or cleared in LightCraft
/// ([`Session::gps_edited`]): its position is LightCraft's, so one cleared (or a geotag undone) is
/// removed from the sidecar instead of the old value staying (ported from PR #810).
pub const GPS_OWNED: &[&str] = &["exif:GPSLatitude", "exif:GPSLongitude", "exif:GPSAltitude", "exif:GPSAltitudeRef"];

/// Capture-time properties (the ones LightCraft writes) added to [`OWNED`] for a photo whose
/// capture time was edited in LightCraft ([`Session::captured_edited`]): an edit undone back to no
/// capture time is removed from the sidecar, as [`GPS_OWNED`] does for the position.
pub const CAPTURED_OWNED: &[&str] = &["exif:DateTimeOriginal", "photoshop:DateCreated"];

/// The profile `p` had when another app's packet was last read into it, and which sidecar beside its file that was, when
/// it was one: `.xmp/lc.color`. A save to another one then doesn't take it for read. Records made before that was kept
/// have none: they don't say what was read, and what a sidecar holds is not removed on a guess. An empty profile: no
/// packet was read ([`NONE_READ`]). `None`: the last one was LightCraft's own, saved or read, or the photo is from before
/// that was told apart.
pub(crate) fn sidecar_read(p: &Photo) -> Option<(&str, Option<SidecarEnding>)> {
    let (read, _, _, profile) = record_parts(p.sidecar_read_profile.as_deref()?);
    Some((profile, read.map(|ending| SidecarEnding(ending.to_string()))))
}

/// The other sidecar beside the file of `p` that was read before the one of [`sidecar_read`], and not saved since:
/// `.CR3.xmp//.xmp/lc.color`. What it says was read too.
pub(crate) fn sidecar_read_before(p: &Photo) -> Option<SidecarEnding> {
    record_parts(p.sidecar_read_profile.as_deref()?).1.map(|ending| SidecarEnding(ending.to_string()))
}

/// The sidecars that the record of `p` names as read, the last one first.
fn sidecars_read(p: &Photo) -> impl Iterator<Item = SidecarEnding> {
    [sidecar_read(p).and_then(|(_, read)| read), sidecar_read_before(p)].into_iter().flatten()
}

/// The other sidecar beside the file of `p` that this library saved since the one of [`sidecar_read`] was read, as after a
/// change of how sidecars are named: `.xmp/.CR3.xmp/lc.color`, or `/.CR3.xmp/lc.color` when the record names none that was
/// read. Any other sidecar with LightCraft's settings can be another library's.
pub(crate) fn sidecar_saved(p: &Photo) -> Option<SidecarEnding> {
    record_parts(p.sidecar_read_profile.as_deref()?).2.map(|ending| SidecarEnding(ending.to_string()))
}

/// A sidecar that a photo knows as its own, beside the file it is pointed at, as a search on a worker saw it. One that was
/// put in its place since is unread: the next save looks at that ([`ProfileAtSave::seen`]), as the relink, on the app's
/// drawing thread, must not wait for the drive. Relinking clears the photo's recorded sidecar endings
/// ([`Session::note_found_sidecars`]). A later read or save of the other sidecar can record its ending while
/// this observation is pending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundSidecar {
    /// Which of the sidecars beside the photo's file it is, so that it goes along when that is renamed: a photo can have two
    /// (`IMG_1.xmp` and `IMG_1.CR3.xmp`), and this says nothing of the other. More than one once a rename gave it
    /// another ending ([`Session::found_sidecar_moved`]).
    pub(crate) endings: Vec<SidecarEnding>,
    /// This library saved it, which doesn't say that it read all of it ([`UNREAD`]).
    pub(crate) saved: bool,
    /// What it held. `None` before the search looked.
    pub(crate) seen: Option<crate::rename::PacketVersion>,
}

/// The sidecars that a photo with the read record `record` and the file `path` knows as its own, for a search to look at
/// ([`SameFolders::seen_beside`]), the last one read first. Without a record, each one with LightCraft's settings is taken
/// for this library's ([`ProfileAtSave::ours`]), also one that ends in `.XMP`, as a save keeps that.
pub(crate) fn known_sidecars(record: Option<&str>, path: &str) -> Vec<FoundSidecar> {
    let known = |ending: &str, saved| FoundSidecar { endings: vec![SidecarEnding(ending.to_string())], saved, seen: None };
    let Some(record) = record else {
        let full = Path::new(path).extension().map(|extension| format!(".{}", extension.to_string_lossy()));
        let names = std::iter::once("").chain(full.as_deref());
        return names.flat_map(|name| [".xmp", ".XMP"].map(|xmp| known(&format!("{name}{xmp}"), true))).collect();
    };
    let (read, before, saved, _) = record_parts(record);
    [(read, false), (before, false), (saved, true)].into_iter().filter_map(|(ending, saved)| Some(known(ending?, saved))).collect()
}

/// The sidecar last read, the one read before it, the other one saved and the profile in a [`record`]. A file name holds
/// no `/`.
fn record_parts(record: &str) -> (Option<&str>, Option<&str>, Option<&str>, &str) {
    fn ending(rest: &str) -> Option<(&str, &str)> {
        rest.split_once('/').filter(|(ending, _)| ending.starts_with('.'))
    }
    let Some((read, rest)) = record.split_once('/').filter(|(read, _)| read.is_empty() || read.starts_with('.')) else {
        return (None, None, None, record);
    };
    let (before, rest) = rest.strip_prefix('/').and_then(ending).map_or((None, rest), |(before, rest)| (Some(before), rest));
    let (saved, profile) = ending(rest).map_or((None, rest), |(saved, profile)| (Some(saved), profile));
    (Some(read).filter(|read| !read.is_empty()), before, saved, profile)
}

/// The record of a photo that has neither read nor saved a sidecar beside its file: what one put there says is unread, also
/// when another LightCraft library wrote it.
pub(crate) const NONE_READ: &str = "";

/// What [`sidecar_read`] reads back for a packet read now into `p`, with the profile it has. Reading one sidecar changes
/// nothing about the other one, which was read before ([`sidecar_read_before`]) or this library saved ([`sidecar_saved`]).
/// A packet in the file itself is read only when there is no sidecar: one that is there later was not read or saved here.
pub(crate) fn read_record(p: &Photo, beside_file: Option<&SidecarEnding>) -> String {
    let profile = &p.develop.profile.id;
    let Some(read) = beside_file else { return record(profile, None, None, None) };
    let before = sidecars_read(p).find(|before| before != read);
    record(profile, Some(read), before.as_ref(), sidecar_saved(p).as_ref())
}

/// The record of `p` once the packet `sc` was read into it. LightCraft's own counts as saved here, unless the photo's other
/// sidecar was read and not saved since, or is there and `p` has a record: only a record can say that it was read, or was
/// not. A photo with a record keeps an empty record when LightCraft's own packet came from the original or a copy
/// left it behind. A photo without a record keeps `None` for LightCraft's own packet.
fn record_after_read(p: &Photo, sc: &SidecarData) -> Option<String> {
    let read = sc.beside_file.as_ref();
    if !sc.is_recorded() {
        let other_read = read.is_some_and(|read| sidecars_read(p).any(|before| before != *read));
        let other_there = p.sidecar_read_profile.is_some() && sc.other_beside.is_some();
        if other_read || other_there {
            return Some(read_record(p, read));
        }
        // (one put beside it later is not this library's)
        return p.sidecar_read_profile.as_ref().map(|_| record(NONE_READ, None, None, read));
    }
    match &sc.other_beside {
        Some(other) if p.sidecar_read_profile.is_none() => Some(record(&p.develop.profile.id, read, None, Some(other))),
        _ => Some(read_record(p, read)),
    }
}

/// What [`record_parts`] reads back. Each sidecar is named once. Without `read`, `before` is the one that was last read.
fn record(profile: &str, read: Option<&SidecarEnding>, before: Option<&SidecarEnding>, saved: Option<&SidecarEnding>) -> String {
    let (read, before) = if read.is_some() { (read, before.filter(|before| read != Some(*before))) } else { (before, None) };
    let saved = saved.filter(|saved| read != Some(*saved) && before != Some(*saved));
    let mut endings = read.map(|read| read.0.clone()).unwrap_or_default();
    if let Some(before) = before {
        endings = format!("{endings}//{}", before.0);
    }
    if let Some(saved) = saved {
        endings = format!("{endings}/{}", saved.0);
    }
    if endings.is_empty() { profile.to_string() } else { format!("{endings}/{profile}") }
}

/// The op for `p` once its sidecar was saved to `path`, one that was read, or any when the record names none. The record says
/// which one was saved, as another one can be put beside it later, and which other one was read. None stays only for a photo
/// whose two sidecars are both this library's, as it has no place for that (`other_beside`: there is another one,
/// `other_there`: one that the record doesn't know, as one that only a search saw: it can be another library's). No op when
/// the record stays as it is.
fn sidecar_settled(p: &Photo, path: &Path, other_there: bool, other_beside: bool, read_here: impl Fn(&SidecarEnding) -> bool) -> Option<Op> {
    let other = sidecars_read(p).find(|read| !read_here(read));
    let saved = file_path(p).and_then(|original| SidecarEnding::of(path, original));
    let profile = if other.is_some() || other_there {
        Some(record(sidecar_read(p).map_or(NONE_READ, |(profile, _)| profile), other.as_ref(), None, saved.as_ref()))
    } else {
        // (LightCraft's settings are in it now: no profile to go on comparing with)
        saved.filter(|_| !other_beside).map(|saved| record(NONE_READ, None, None, Some(&saved)))
    };
    (profile != p.sidecar_read_profile).then_some(Op::SetSidecarReadProfile { id: p.id, profile })
}

/// The op for `p` once its sidecar was saved to `path`, which is not the one that was read ([`sidecar_saved`]). `None`
/// when the record says so already, or `p` has none.
fn sidecar_saved_to(p: &Photo, path: &Path, saved_here: bool) -> Option<Op> {
    let (profile, read) = sidecar_read(p)?;
    if saved_here {
        return None;
    }
    let saved = SidecarEnding::of(path, file_path(p)?)?;
    Some(Op::SetSidecarReadProfile { id: p.id, profile: Some(record(profile, read.as_ref(), sidecar_read_before(p).as_ref(), Some(&saved))) })
}

/// The op for `p` when LightCraft moves its file: `read`, `before` and `saved` are the endings that the sidecars its record
/// names have beside the file's new name, or `None` for one that stays behind, as one found there has been neither read nor
/// saved. No op when the record names none, or stays as it is.
pub(crate) fn sidecar_moved(
    p: &Photo,
    planned: Option<&Option<String>>,
    read: Option<&SidecarEnding>,
    before: Option<&SidecarEnding>,
    saved: Option<&SidecarEnding>,
) -> Option<Op> {
    let (profile, ending) = sidecar_read(p)?;
    if ending.is_none() && sidecar_saved(p).is_none() {
        return None;
    }
    let profile = Some(record(profile, read, before, saved));
    (&profile != planned.unwrap_or(&p.sidecar_read_profile)).then_some(Op::SetSidecarReadProfile { id: p.id, profile })
}

/// The op for `p` when the packet it had read, or only `saved`, which a move of its file to `path` had left behind, is now at
/// `sidecar` beside it. `None` when `p` points at another file by now, or its record has no place left for it.
pub(crate) fn sidecar_returned(p: &Photo, path: &str, sidecar: &Path, saved: bool) -> Option<Op> {
    let (profile, was_read) = sidecar_read(p).filter(|_| file_path(p) == Some(path))?;
    let (before, was_saved) = (sidecar_read_before(p), sidecar_saved(p));
    let ending = SidecarEnding::of(sidecar, path)?;
    let (read, before, saved) = match saved {
        true if was_saved.is_none() => (was_read, before, Some(ending)),
        false if was_read.is_none() => (Some(ending), before, was_saved),
        false if before.is_none() => (was_read, Some(ending), was_saved),
        _ => return None,
    };
    let profile = Some(record(profile, read.as_ref(), before.as_ref(), saved.as_ref()));
    (profile != p.sidecar_read_profile).then_some(Op::SetSidecarReadProfile { id: p.id, profile })
}

/// The op for `p` when it is pointed at the file `path`, which LightCraft did not move it to (or a conversion wrote): a
/// sidecar beside that file which is not the one that was read, so what it says and the library has no value for counts
/// as unread ([`unread_properties`]). The profile recorded at the read stays. `None` when there is nothing to change:
/// `IMG_1.xmp` is also the sidecar of an `IMG_1.dng` made from `IMG_1.CR3`, but not of an `IMG_1-2.dng`. Each sidecar that
/// the record names is looked at for itself: that `.dng` has lost `IMG_1.CR3.xmp`, and still has `IMG_1.xmp`.
fn sidecar_unread_at(p: &Photo, path: &str, folders: &mut SameFolders) -> Option<Op> {
    let old = file_path(p).unwrap_or_default();
    let mut there = |ending: &SidecarEnding| folders.still_beside(ending, old, path);
    let Some((profile, read)) = sidecar_read(p) else {
        // (without a record, the one named after the photo's stem stands for all of them)
        return if there(&SidecarEnding(".xmp".to_string())) { None } else { sidecars_unnamed(p) };
    };
    let [read, before, saved] = [read, sidecar_read_before(p), sidecar_saved(p)].map(|ending| ending.filter(&mut there));
    let profile = Some(record(profile, read.as_ref(), before.as_ref(), saved.as_ref()));
    (profile != p.sidecar_read_profile).then_some(Op::SetSidecarReadProfile { id: p.id, profile })
}

/// The op that takes the names of its sidecars from the read record of `p`; `None` when it names none. A photo without a
/// record gets one, as having none stands for any sidecar with LightCraft's settings.
fn sidecars_unnamed(p: &Photo) -> Option<Op> {
    let profile = match sidecar_read(p) {
        Some((_, None)) if sidecar_saved(p).is_none() => return None,
        Some((profile, _)) => profile,
        None => NONE_READ,
    };
    Some(Op::SetSidecarReadProfile { id: p.id, profile: Some(profile.to_string()) })
}

/// Which folders are one folder under two paths (one of them through a link), each pair looked up once: a batch points
/// many photos of a few folders elsewhere, and the old folder can be on a drive that is slow to answer.
#[derive(Default)]
pub(crate) struct SameFolders(HashMap<(PathBuf, PathBuf), bool>);

#[cfg(test)]
thread_local! {
    /// How many times this thread asked the disk whether two sidecars are one, or what one holds (tests only).
    pub(crate) static ENTRIES_COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What the sidecar `at` holds now. Its content and not its date and size: a packet can be changed with both kept.
pub(crate) fn sidecar_content(at: &Path) -> Option<crate::rename::PacketVersion> {
    #[cfg(test)]
    ENTRIES_COMPARED.set(ENTRIES_COMPARED.get() + 1);
    crate::read_file::read_regular(at, SIDECAR_READ_MAX).ok().map(|bytes| crate::rename::PacketVersion::of(&bytes))
}

impl SameFolders {
    /// Whether the sidecar with `ending` beside the file `old` is the one beside `new`.
    pub(crate) fn same_sidecar(&mut self, ending: &SidecarEnding, old: &str, new: &str) -> bool {
        ending.beside(old).zip(ending.beside(new)).is_some_and(|(old, new)| self.same_entry(&old, &new))
    }

    /// Whether the sidecar with `ending` of the photo with the file `old` is beside `new` too: it is that one, or `new` is in
    /// the same folder with the same stem, as a file that only got another extension, and still has one with that ending.
    fn still_beside(&mut self, ending: &SidecarEnding, old: &str, new: &str) -> bool {
        let stem = SidecarEnding(".xmp".to_string());
        ending.beside(new).is_some() && (self.same_sidecar(ending, old, new) || self.same_sidecar(&stem, old, new))
    }

    /// Those of `known` ([`known_sidecars`] of the photo with the file `old`) that are beside `new` too, as they are now.
    pub(crate) fn seen_beside(&mut self, known: Vec<FoundSidecar>, old: &str, new: &str) -> Vec<FoundSidecar> {
        let (mut found, mut looked_at) = (Vec::new(), Vec::<PathBuf>::new());
        for mut sidecar in known {
            let same = sidecar.endings.first().filter(|ending| self.still_beside(ending, old, new));
            let Some(at) = same.and_then(|ending| ending.beside(new)) else { continue };
            // (one file answers to `.xmp` and `.XMP` where letter case makes no difference)
            if looked_at.iter().any(|other| one_entry(other, &at)) {
                continue;
            }
            sidecar.seen = sidecar_content(&at);
            if sidecar.seen.is_some() {
                found.push(sidecar);
                looked_at.push(at);
            }
        }
        found
    }

    fn same_entry(&mut self, a: &Path, b: &Path) -> bool {
        if a == b {
            return true;
        }
        #[cfg(test)]
        ENTRIES_COMPARED.set(ENTRIES_COMPARED.get() + 1);
        let (Some(folder_a), Some(folder_b)) = (a.parent(), b.parent()) else { return false };
        let same_folder = folder_a == folder_b
            || *self
                .0
                .entry((folder_a.to_path_buf(), folder_b.to_path_buf()))
                .or_insert_with(|| matches!((std::fs::canonicalize(folder_a), std::fs::canonicalize(folder_b)), (Ok(a), Ok(b)) if a == b));
        same_folder && one_file(a, b)
    }
}

/// What a sidecar save knows of the photo's profile, to tell whether the profile reference (`crs:Look`) in the existing
/// sidecar still stands ([`sidecar_contents`], [`look_reference_replaced`]).
pub(crate) struct ProfileAtSave<'a> {
    /// The photo's profile is one this library knows ([`Session::profile_reference_known`]), so the reference beside
    /// develop settings of ours ([`DEVELOP_OWNED`]) is replaced as they are; otherwise the existing reference is kept.
    pub known: bool,
    /// The profile the photo had when another app's sidecar (one without develop settings of ours) was last read into
    /// it, as recorded then ([`lightcraft_catalog::Photo::sidecar_read_profile`], [`merge_into`]): our read never
    /// applies the other app's reference. `None` when no such read is recorded (the sidecar appeared after the
    /// photo's last read and save, or the photo was catalogued before the record existed).
    pub at_read: Option<&'a str>,
    /// The sidecar the save goes to was read, last or before the photo's other one: what the library has no value for was
    /// then cleared in LightCraft ([`unread_properties`]).
    pub read: bool,
    /// Develop settings of LightCraft's in that sidecar are this library's, as far as the photo's record tells: it says
    /// that this library saved there ([`sidecar_saved`]), or the photo has no record ([`sidecar_read`]).
    pub ours: bool,
    /// What that sidecar held when it was found to be the one that was read or saved, where only that is known: what it holds
    /// instead by now was not read, and is not this library's.
    pub(crate) seen: Option<crate::rename::PacketVersion>,
    /// The imported profiles, which the other app's reference is resolved against
    /// ([`crate::profile_refs::resolve`]).
    pub luts: &'a [crate::cmd::lut_profiles::LutProfile],
}

/// Whether a save of `fresh` over the sidecar `old` replaces (or removes) the profile reference (`crs:Look`) `old`
/// holds. It does when `fresh` names a profile of its own, or when the photo's profile changed: beside our develop
/// settings (`lc:settings`), the photo has another profile now than the one `old` records (an explicit change), or the
/// reference is an imported profile's (written by us, [`with_look`]); beside the other app's settings (`old` has none
/// of ours, the photo's first save after the other app's sidecar was read), the photo has another profile now than
/// the one it had when the sidecar was read ([`ProfileAtSave::at_read`]) and than the one the reference resolves to
/// here. Otherwise the reference is another app's, which our read never applied, and the photo's profile is the one
/// it had beside it: a save that doesn't change the profile (a rating) keeps it. With no read recorded there is no
/// change to tell, and the reference is kept.
fn look_reference_replaced(old: &str, fresh: &str, profile: &ProfileAtSave) -> bool {
    let parse = |t: &str| lightcraft_meta::parse_xmp(t.strip_prefix('\u{feff}').unwrap_or(t)).ok();
    let Some(old) = parse(old) else { return true };
    let Some(fresh) = parse(fresh) else { return true };
    if crate::profile_refs::look_ref(&fresh.properties).is_some() {
        return true;
    }
    let Some(look) = crate::profile_refs::look_ref(&old.properties) else { return true };
    let profile_id = |settings: &str| {
        serde_json::from_str::<Value>(settings).ok().and_then(|v| v.pointer("/profile/id").and_then(Value::as_str).map(str::to_string))
    };
    match (old.lc_settings.as_deref().map(profile_id), fresh.lc_settings.as_deref().map(profile_id)) {
        // (an old reference beside settings of ours: theirs only when it stayed beside the same profile, not an
        // imported one)
        (Some(was), Some(now)) => was != now || was.is_some_and(|id| id.starts_with("lut:")),
        // the other app's settings and reference, which our read never applied: theirs while the photo keeps the
        // profile it had when they were read (or is given the one the reference names here)
        (None, Some(Some(now))) => {
            let Some(at_read) = profile.at_read else { return false };
            let named = match crate::profile_refs::resolve(&look, profile.luts) {
                crate::profile_refs::Resolved::Imported(id) | crate::profile_refs::Resolved::BuiltIn(id) => Some(id),
                crate::profile_refs::Resolved::OtherAppBuiltIn | crate::profile_refs::Resolved::NotImported => None,
            };
            now != at_read && named.is_none_or(|id| id != now)
        }
        // (no profile of ours to compare with)
        (None, _) => false,
        (Some(_), None) => true,
    }
}

/// Write `data` to `path` atomically: a temp file next to it, synced, then renamed over it.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    lightcraft_catalog::safe_file::write_atomic(path, data)
}

/// Copy `path` to a new `<name>.bak-<stamp>` (`-1`, `-2`… if taken; never overwriting).
fn backup(path: &Path, stamp: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    // only a plain file is copied aside: a link under the sidecar's name would have its target's
    // contents copied into a new, readable file
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::other(format!("{} is not a regular file", path.display())));
    }
    let bytes = crate::read_file::read_regular(path, SIDECAR_READ_MAX)?;
    let stamp: String = stamp.chars().filter(char::is_ascii_alphanumeric).collect();
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    for k in 0..1000 {
        let b = path.with_file_name(if k == 0 { format!("{name}.bak-{stamp}") } else { format!("{name}.bak-{stamp}-{k}") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&b) {
            Ok(mut f) => {
                f.write_all(&bytes)?;
                lightcraft_catalog::safe_file::sync_file(&f)?;
                return Ok(b);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free backup name"))
}

/// What [`Session::save_sidecar`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct SidecarSaved {
    pub path: PathBuf,
    /// An existing sidecar was merged into (its other contents kept).
    pub merged: bool,
    /// An existing sidecar that couldn't be read as XMP was copied here before being replaced.
    pub backup: Option<PathBuf>,
}

/// The new contents for the sidecar at `path`: `fresh` merged into the existing file, if any.
/// Returns (contents, merged, backup).
///
/// `profile`: what the save knows of the photo's profile, which decides whether the existing profile reference is
/// replaced ([`ProfileAtSave`]), and whether the existing sidecar was read ([`unread_properties`]).
fn sidecar_contents(
    path: &Path,
    bytes: &[u8],
    fresh: String,
    stamp: &str,
    gps_owned: bool,
    captured_owned: bool,
    profile: &ProfileAtSave,
) -> std::io::Result<(String, bool, Option<PathBuf>)> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok((fresh, false, None));
    }
    let mut owned = owned_properties(&fresh, gps_owned, captured_owned);
    let text = std::str::from_utf8(bytes);
    let same = profile.seen.is_none_or(|seen| seen == crate::rename::PacketVersion::of(bytes));
    let unread = text.map(|old| unread_properties(old, &fresh, profile.read && same, profile.ours && same)).unwrap_or_default();
    owned.retain(|p| !unread.contains(p));
    if !profile.known || text.is_ok_and(|old| !look_reference_replaced(old, &fresh, profile)) {
        owned.retain(|p| !DEVELOP_OWNED.contains(p));
    }
    let rules = lightcraft_meta::MergeRules { owned: &owned, owned_if_present: OWNED_IF_STATED };
    let why = match text {
        Ok(old) => match lightcraft_meta::merge_xmp(old, &with_unread(fresh.clone(), &unread), rules) {
            Ok(merged) => return Ok((merged, true, None)),
            // a readable sidecar whose merge fails (e.g. the merged packet exceeds the XMP limits), or one
            // that is valid but over the parser's complexity limits: fail the save and keep the file
            // as it is, rather than replace metadata that could be read
            // (text with no `rdf:RDF` element parses as empty metadata but holds nothing to keep: it is replaced
            // after a backup, as any sidecar that is not XMP)
            Err(why)
                if why == lightcraft_meta::XmpError::TooComplex
                    || (lightcraft_meta::parse_xmp(old.strip_prefix('\u{feff}').unwrap_or(old)).is_ok()
                        && !matches!(&why, lightcraft_meta::XmpError::Xml(m) if m.contains("no rdf:RDF element"))) =>
            {
                return Err(std::io::Error::other(format!("the sidecar is readable but could not be merged ({why}); it was left unchanged")));
            }
            Err(why) => why.to_string(),
        },
        Err(why) => why.to_string(),
    };
    let b = backup(path, stamp)?;
    log::warn!("{}: not readable as XMP ({why}); kept a copy as {} before replacing it", path.display(), b.display());
    Ok((fresh, false, Some(b)))
}

/// Key of the stem sidecar a file maps to: case-insensitive, and in a Windows path ([`windows_style`]) `\` and `/`
/// are one separator, as a library can hold one folder spelled both ways (a Windows import and a folder
/// synchronization; issue #4466), and files that share a stem must share a key whatever their spelling. A POSIX
/// path keeps a `\` as the character it is there: part of a name, not a separator (review of #4467).
pub(crate) fn stem_key(original: &str) -> String {
    sidecar_path(&separators_folded(original), SidecarNaming::Stem).to_string_lossy().to_lowercase()
}

/// A path written the Windows way: a drive (`C:\`, `C:/`) or a UNC share (`\\server`, or `//server` spelled with a `\`
/// somewhere, as a synchronization can write the root of a share with `/` and the rest with `\`). Only there is `\` a
/// separator; a `//`-rooted path with no `\` has nothing to fold either way.
fn windows_style(path: &str) -> bool {
    let b = path.as_bytes();
    let sep = |c: u8| c == b'\\' || c == b'/';
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && sep(b[2])) || (b.len() >= 2 && sep(b[0]) && sep(b[1]) && path.contains('\\'))
}

/// `path` with its separators written `/` when it is a Windows path ([`windows_style`]); as it is otherwise.
fn separators_folded(path: &str) -> std::borrow::Cow<'_, str> {
    if windows_style(path) && path.contains('\\') { path.replace('\\', "/").into() } else { path.into() }
}

/// Whether files `a` and `b` map to the same stem sidecar.
pub(crate) fn same_stem(a: &str, b: &str) -> bool {
    stem_key(a) == stem_key(b)
}

/// Where a plain path is cut to make its [`stem_key`]: at the dot of its extension, which is
/// what `with_extension` replaces. A plain path is ASCII and ends in its file's name with an
/// extension, which is what a library's paths are; `None` for any other shape.
fn plain_cut(original: &str) -> Option<usize> {
    let path = Path::new(original);
    let (name, stem, ext) = (path.file_name()?.to_str()?, path.file_stem()?.to_str()?, path.extension()?.to_str()?);
    // (the path ends in its file's name, as it stands: no `/.` or separator after it; and the
    // name has a stem and an extension of its own, which `..jpg` and `a.` have not)
    let plain = original.is_ascii() && original.ends_with(name) && !ext.is_empty() && !stem.is_empty() && stem != "." && stem != "..";
    let cut = original.len().checked_sub(ext.len().saturating_add(1))?;
    (plain && original.as_bytes().get(cut) == Some(&b'.')).then_some(cut)
}

/// [`stem_key`] written into `key`, which is reused: nothing is allocated for a plain path
/// ([`plain_cut`], of the path with its separators made `/`). Any other shape goes the long way.
fn stem_key_into(key: &mut String, original: &str) {
    key.clear();
    key.push_str(&separators_folded(original));
    match plain_cut(key) {
        Some(cut) => {
            key.truncate(cut);
            key.make_ascii_lowercase();
            key.push_str(".xmp");
        }
        None => {
            key.clear();
            key.push_str(&stem_key(original));
        }
    }
}

/// Photo `p`'s packet read from disk and parsed, with the file's orientation where the regions need it: the file
/// work of [`Session::read_sidecar_packet`], which needs nothing of the session, so a worker can do it. `Ok(None)`:
/// the photo has no file of its own or its files hold no packet. Errors name the file.
pub(crate) fn acquire_packet(
    p: &Photo,
    lookup: SidecarLookup,
    region_frame: lightcraft_meta::RegionFrame,
) -> std::result::Result<Option<PacketRead>, String> {
    // A copy shares its master's file: reading it would put the master's settings over the copy's own.
    if p.copy_of.is_some() {
        return Err(format!("{} is a virtual copy: its settings live only in the library", p.file_name));
    }
    let Some(orig) = file_path(p) else { return Ok(None) };
    let Some((packet, from)) = read_packet(orig, p.kind, lookup)? else { return Ok(None) };
    let jpeg_develop =
        lookup.jpeg_develop && p.kind == MediaKind::Image && from == Path::new(orig) && is_jpeg(orig).map_err(|e| format!("{orig}: {e}"))?;
    let mut first = parse_packet(p, &packet, &from, orig, region_frame, jpeg_develop)?.with_file_orientation(orig);
    first.note_other(p, orig, lookup);
    Ok(Some(PacketRead { packet: Some(packet), from, orig: orig.to_string(), first, region_frame, jpeg_develop }))
}

/// `packet` (from `from`) parsed for `photo`, whose original is `orig`. `jpeg_develop`: that is a JPEG whose embedded
/// develop settings the library asks for.
fn parse_packet(
    photo: &Photo,
    packet: &str,
    from: &Path,
    orig: &str,
    region_frame: lightcraft_meta::RegionFrame,
    jpeg_develop: bool,
) -> std::result::Result<SidecarData, String> {
    let mut sc = parse_sidecar_with(packet, crate::crs::Target::for_photo(photo), region_frame).map_err(|e| format!("{}: {e}", from.display()))?;
    sc.beside_file = (from != Path::new(orig)).then(|| SidecarEnding::of(from, orig)).flatten();
    // The file's own packet follows import's rule (a sidecar's develop settings are always read).
    if from == Path::new(orig) {
        sc.drop_rendered_develop(photo.kind, jpeg_develop);
    }
    Ok(sc)
}

fn file_path(p: &Photo) -> Option<&str> {
    match &p.source {
        Source::File { path } => Some(path),
        Source::Demo { .. } => None,
    }
}

/// The XMP packet that describes a photo on disk: its sidecar, else the packet embedded in the original. A raw or a
/// non-JPEG image gives the packet import takes from it (written from its Exif when only that states a rating); a
/// JPEG's is read from its header alone. `Ok(None)` when the files hold none; a file that can't be opened or read, or
/// a sidecar that isn't UTF-8 text, is an error naming it, not "no XMP".
pub fn read_packet(original: &str, kind: MediaKind, lookup: SidecarLookup) -> std::result::Result<Option<(String, PathBuf)>, String> {
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(sc) = lookup.find(original) {
        // A discovered sidecar keeps precedence even when reading it fails.
        let bytes = crate::read_file::read_regular(&sc, SIDECAR_READ_MAX).map_err(|e| failed(&sc, e))?;
        return match String::from_utf8(bytes) {
            Ok(packet) => Ok(Some((packet, sc))),
            Err(_) => Err(format!("{}: the sidecar isn't UTF-8 text", sc.display())),
        };
    }
    let in_original = |xmp: Option<String>| xmp.map(|x| (x, PathBuf::from(original)));
    if kind == MediaKind::Raw {
        let bytes = crate::read_file::read_regular(original, crate::read_file::MAX_MEDIA_BYTES).map_err(|e| failed(Path::new(original), e))?;
        return Ok(in_original(crate::files::embedded_packet(&bytes)));
    }
    if kind == MediaKind::Image {
        let read = || -> std::io::Result<Option<String>> {
            let mut file = crate::read_file::open_regular(original)?;
            let mut soi = [0; 2];
            let jpeg = read_all(&mut file, &mut soi)? && soi == [0xff, 0xd8];
            file.seek(SeekFrom::Start(0))?;
            if jpeg {
                return read_jpeg_xmp(&mut file, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS);
            }
            // HEIF, PSD, JPEG XL, PNG, TIFF and WebP can keep the packet anywhere in the file: read it whole, as import
            // does, and take the packet import takes (#5700)
            let len = file.metadata().map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX))?;
            let _permit = crate::memory::work_gate().acquire_urgent(len);
            let bytes = crate::read_file::read_open(file, crate::read_file::MAX_MEDIA_BYTES)?;
            Ok(crate::files::embedded_packet(&bytes))
        };
        return Ok(in_original(read().map_err(|e| failed(Path::new(original), e))?));
    }
    Ok(None)
}

/// Whether the file is a JPEG by its first bytes, as the probe of an import tells it ([`crate::media::ProbeInfo::jpeg`]).
fn is_jpeg(path: &str) -> std::io::Result<bool> {
    let mut start = Vec::new();
    crate::read_file::open_regular(path)?.take(64).read_to_end(&mut start)?;
    Ok(lightcraft_codecs::sniff(&start) == Some(lightcraft_codecs::Format::Jpeg))
}

/// Most bytes of a sidecar read whole (the opened file must be a regular file).
const SIDECAR_READ_MAX: u64 = 256 << 20;

/// The text of an XMP sidecar next to a photo being imported: `None` for one that is unreadable, not text, not a
/// regular file or over [`SIDECAR_READ_MAX`], so the photo imports without it (#6000).
pub(crate) fn read_import_sidecar(path: &std::path::Path) -> Option<String> {
    match crate::read_file::read_regular(path, SIDECAR_READ_MAX) {
        Ok(bytes) => String::from_utf8(bytes).ok(),
        Err(e) => {
            log::warn!("import: sidecar {}: {e}", path.display());
            None
        }
    }
}

const JPEG_XMP_HEADER_SPAN: u64 = 16 * 1024 * 1024;
const JPEG_XMP_HEADER_STEPS: usize = 4096;

/// Read from SOI at the current position, stopping at the first standard XMP packet or SOS/EOI.
/// The span includes SOI, segment headers and skipped payloads; each marker/fill step after SOI
/// consumes one iteration. Only a complete APP1 payload (at most 65533 bytes) reaches the shared
/// parser, in a single SOI+APP1 wrapper (at most 65539 bytes). This does not validate the whole JPEG.
/// `Ok(None)` when there is none, including a header that ends early; a read or seek that fails is an error.
fn read_jpeg_xmp(reader: &mut (impl Read + Seek), header_span: u64, marker_steps: usize) -> std::io::Result<Option<String>> {
    read_jpeg_app1(reader, header_span, marker_steps, |segment| lightcraft_meta::jpeg_segments(segment).xmp)
}

/// Like [`read_jpeg_xmp`], stopping at the first APP1 segment (in its SOI+APP1 wrapper) that `pick` finds something in.
fn read_jpeg_app1<T>(
    reader: &mut (impl Read + Seek),
    header_span: u64,
    marker_steps: usize,
    mut pick: impl FnMut(&[u8]) -> Option<T>,
) -> std::io::Result<Option<T>> {
    let mut header = reader.take(header_span);
    let mut soi = [0; 2];
    if !read_all(&mut header, &mut soi)? || soi != [0xff, 0xd8] {
        return Ok(None);
    }
    let mut filled = false;
    for _ in 0..marker_steps {
        if !filled {
            let mut prefix = [0];
            if !read_all(&mut header, &mut prefix)? || prefix != [0xff] {
                return Ok(None);
            }
        }
        let mut code = [0];
        if !read_all(&mut header, &mut code)? {
            return Ok(None);
        }
        let [marker] = code;
        filled = marker == 0xff;
        match marker {
            0xff | 0xd8 | 0xd0..=0xd7 | 0x01 => continue,
            0xd9 | 0xda => return Ok(None),
            _ => {}
        }
        let mut length = [0; 2];
        if !read_all(&mut header, &mut length)? {
            return Ok(None);
        }
        let Some(payload_len) = u16::from_be_bytes(length).checked_sub(2) else { return Ok(None) };
        let Some(remaining) = header.limit().checked_sub(u64::from(payload_len)) else { return Ok(None) };
        if marker != 0xe1 {
            // Seeking must spend the same span budget as reading, before the seek is attempted.
            header.set_limit(remaining);
            header.get_mut().seek(SeekFrom::Current(i64::from(payload_len)))?;
            continue;
        }
        let Some(segment_len) = 6usize.checked_add(usize::from(payload_len)) else { return Ok(None) };
        let [hi, lo] = length;
        let mut segment = Vec::with_capacity(segment_len);
        segment.extend_from_slice(&[0xff, 0xd8, 0xff, 0xe1, hi, lo]);
        segment.resize(segment_len, 0);
        let Some(payload) = segment.get_mut(6..) else { return Ok(None) };
        if !read_all(&mut header, payload)? {
            return Ok(None);
        }
        if let Some(found) = pick(&segment) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Fills `buf`: `false` when the reader ends first (a short file, or the header span spent), an error when a read
/// fails.
fn read_all(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<bool> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// Photo ids touched by an op (for auto-write).
pub(crate) fn op_photos(op: &Op, out: &mut Vec<PhotoId>) {
    match op {
        Op::SetRating { id, .. }
        | Op::SetFlag { id, .. }
        | Op::SetLabel { id, .. }
        | Op::SetDevelop { id, .. }
        | Op::SetMeta { id, .. }
        | Op::SetCaptured { id, .. }
            if !out.contains(id) =>
        {
            out.push(*id);
        }
        // (a change of the country code alone: a sidecar would be rewritten for what it cannot carry)
        Op::SetCountryCode { id, .. } if lightcraft_catalog::Meta::COUNTRY_CODE_IN_FILES && !out.contains(id) => out.push(*id),
        Op::Batch { ops } => ops.iter().for_each(|o| op_photos(o, out)),
        _ => {}
    }
}

/// Where a file stands in the order a shared stem sidecar is owned by: a raw first, then the file
/// name in lower case, then the catalog id (a file an import is adding has no id yet, and ranks
/// last among files of its kind and name: see [`ImportStems`]).
type Rank = (bool, String, u64);

/// Per stem key: the best of the library's files, and the best arriving file with its path.
type StemBest<'a> = HashMap<String, (Option<Rank>, Option<(Rank, &'a str)>)>;

/// The rank of the file at `path`, of kind `kind`, catalogued as `id`.
fn rank_of(path: &str, kind: MediaKind, id: u64) -> Rank {
    // folded as the stem key is, so a file ranks the same whichever way its path is spelled
    (kind != MediaKind::Raw, separators_folded(path).to_lowercase(), id)
}

/// A file's identity for telling an arriving file from its own record: the path with its separators folded, and in a
/// Windows path ([`windows_style`]) its drive letter's case too, as `C:` and `c:` are one drive there.
fn identity_of(path: &str) -> String {
    let mut id = separators_folded(path).into_owned();
    if windows_style(&id) {
        id[..1].make_ascii_lowercase();
    }
    id
}

/// Which photo owns each stem sidecar that several catalogued files map to (see
/// [`Session::sidecar_naming`]).
pub(crate) struct StemOwners(HashMap<String, PhotoId>);

impl StemOwners {
    /// The owners of every shared stem in the library, each file's key made the long way: what
    /// [`StemOwners::among`] must agree with for the photos it is asked about (this is how the
    /// owners were worked out before, for every write).
    #[cfg(test)]
    pub(crate) fn of(cat: &lightcraft_catalog::Catalog) -> StemOwners {
        let mut best: HashMap<String, (Rank, PhotoId, usize)> = HashMap::new();
        for p in cat.photos().filter(|p| p.copy_of.is_none()) {
            let Some(path) = file_path(p) else { continue };
            let rank = rank_of(path, p.kind, p.id.0);
            let e = best.entry(stem_key(path)).or_insert_with(|| (rank.clone(), p.id, 0));
            e.2 += 1;
            if rank < e.0 {
                (e.0, e.1) = (rank, p.id);
            }
        }
        StemOwners(best.into_iter().filter(|(_, v)| v.2 > 1).map(|(k, v)| (k, v.1)).collect())
    }

    /// The owners of the stems photos `ids` map to: all that naming those photos needs. The
    /// library is passed over once, and only files of those stems are looked at closer, so a
    /// sidecar written for one photo does not cost a table of the whole library.
    pub(crate) fn among(cat: &lightcraft_catalog::Catalog, ids: &[PhotoId]) -> StemOwners {
        let wanted: std::collections::HashSet<String> =
            ids.iter().filter_map(|id| cat.photo(*id)).filter_map(|p| file_path(p)).map(stem_key).collect();
        if wanted.is_empty() {
            return StemOwners(HashMap::new());
        }
        Self::where_wanted(cat, &wanted)
    }

    /// The owners of the shared stems in `wanted`.
    fn where_wanted(cat: &lightcraft_catalog::Catalog, wanted: &std::collections::HashSet<String>) -> StemOwners {
        // per stem: (raw first, then file name, then id) of the best candidate; and how many
        let mut best: HashMap<String, (Rank, PhotoId, usize)> = HashMap::new();
        let mut key = String::new();
        for p in cat.photos().filter(|p| p.copy_of.is_none()) {
            let Some(path) = file_path(p) else { continue };
            stem_key_into(&mut key, path);
            if !wanted.contains(key.as_str()) {
                continue;
            }
            let rank = rank_of(path, p.kind, p.id.0);
            let e = best.entry(key.clone()).or_insert_with(|| (rank.clone(), p.id, 0));
            e.2 += 1;
            if rank < e.0 {
                (e.0, e.1) = (rank, p.id);
            }
        }
        StemOwners(best.into_iter().filter(|(_, v)| v.2 > 1).map(|(k, v)| (k, v.1)).collect())
    }

    /// Whether photo `p` may read the shared stem sidecar of its stem: no other file owns it.
    fn owns(&self, p: &Photo) -> bool {
        file_path(p).is_none_or(|path| self.0.get(&stem_key(path)).is_none_or(|owner| *owner == p.id))
    }

    /// For photo `p` whose stem another catalogued file shares: whether `p` owns the stem sidecar.
    /// `None` when no other catalogued file has its stem.
    pub(crate) fn owns_shared(&self, p: &Photo) -> Option<bool> {
        file_path(p).and_then(|path| self.0.get(&stem_key(path))).map(|owner| *owner == p.id)
    }

    /// `naming` for photo `p`, except that a stem sidecar another file owns becomes Full.
    fn naming(&self, p: &Photo, naming: SidecarNaming) -> SidecarNaming {
        match (naming, file_path(p)) {
            (SidecarNaming::Stem, Some(path)) if self.0.get(&stem_key(path)).is_some_and(|owner| *owner != p.id) => SidecarNaming::Full,
            _ => naming,
        }
    }
}

/// The files the files an import adds are ranked against for the stem sidecars, batch after batch
/// ([`ImportStems::against`]): by stem key, each file's rank and its path as [`identity_of`].
#[derive(Default)]
pub(crate) struct StemRivals {
    seen: HashMap<String, Vec<(Rank, String)>>,
    /// Selected files known before the first batch, ordered so checking a future rival does
    /// not scan the remaining files. A file drops out of this set as its own batch begins.
    planned: HashMap<String, BTreeSet<(Rank, String)>>,
}

impl StemRivals {
    /// The files of library `cat`, passed over once.
    pub(crate) fn add_library(&mut self, cat: &lightcraft_catalog::Catalog) {
        for p in cat.photos().filter(|p| p.copy_of.is_none()) {
            if let Some(path) = file_path(p) {
                self.seen.entry(stem_key(path)).or_default().push((rank_of(path, p.kind, p.id.0), identity_of(path)));
            }
        }
    }

    /// Add the files a batch brought in (in the order they arrived): they rank after the library's.
    pub(crate) fn add<'a>(&mut self, arrived: impl Iterator<Item = (&'a str, MediaKind)>) {
        for (path, kind) in arrived {
            self.seen.entry(stem_key(path)).or_default().push((rank_of(path, kind, u64::MAX), identity_of(path)));
        }
    }

    pub(crate) fn plan(&mut self, path: &str, kind: MediaKind) {
        self.planned.entry(stem_key(path)).or_default().insert((rank_of(path, kind, u64::MAX), identity_of(path)));
    }

    pub(crate) fn consume(&mut self, path: &str, kind: impl FnOnce() -> MediaKind) {
        if self.planned.is_empty() {
            return;
        }
        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.planned.entry(stem_key(path)) {
            entry.get_mut().remove(&(rank_of(path, kind(), u64::MAX), identity_of(path)));
            if entry.get().is_empty() {
                entry.remove();
            }
        }
    }
}

/// Which of the files an import is adding may read the shared stem sidecar (`IMG_0001.xmp`) of
/// their stem, and which read their own `<file>.xmp` (`IMG_0001.TIF.xmp`) instead (issue #1905:
/// before, a JPEG or a TIFF imported beside its raw read the raw's packet and took its rating,
/// metadata and develop settings). The order is the one [`StemOwners`] applies to writing, with
/// the arriving files ranked against the library and against each other: a raw first, then the
/// file name in lower case. A file that is not catalogued yet has no id, and the id it draws when
/// the import commits is above every id in the library, so it loses a tie against a catalogued
/// file; between arriving files the order they arrive in stands for it.
pub(crate) struct ImportStems {
    /// The arriving files that own the stem sidecar of their stem, by path as it arrives.
    owners: HashSet<String>,
    /// For moves, each arriving owner and the library file whose stem sidecar it would take.
    pub(crate) displaces: HashMap<String, String>,
}

impl ImportStems {
    /// Work out [`ImportStems`] for the files `incoming`, in the order they arrive. `None` for a
    /// library already looked over (a job prepared twice): there is nothing to rank against, so
    /// every arriving file reads as it did before. The library is passed over once, and only the
    /// stems the arriving files map to are looked at closer.
    #[cfg(test)]
    pub(crate) fn for_import<'a>(cat: Option<&lightcraft_catalog::Catalog>, incoming: impl Iterator<Item = (&'a str, MediaKind)>) -> ImportStems {
        ImportStems::for_moves(cat, incoming, &HashSet::new())
    }

    /// [`ImportStems::for_import`] for files that move: the library's files at the paths in `leaving`
    /// (they move away in the same batch) are no rivals at the stems the files `incoming` arrive at.
    pub(crate) fn for_moves<'a>(
        cat: Option<&lightcraft_catalog::Catalog>,
        incoming: impl Iterator<Item = (&'a str, MediaKind)>,
        leaving: &HashSet<&str>,
    ) -> ImportStems {
        let (mut best, arriving_paths) = Self::arriving(incoming);
        if let Some(cat) = cat {
            let mut key = String::new();
            for p in cat.photos().filter(|p| p.copy_of.is_none()) {
                // (a file that leaves the stem in the same batch is not a rival either)
                let Some(path) = file_path(p).filter(|path| !leaving.contains(*path)) else { continue };
                stem_key_into(&mut key, path);
                let Some(e) = best.get_mut(key.as_str()) else { continue };
                // the arriving file's own record (a trashed photo imported again) is not a rival,
                // whichever separators and drive-letter case the record and the arriving path are spelled with
                if arriving_paths.contains(&identity_of(path)) {
                    continue;
                }
                let rank = rank_of(path, p.kind, p.id.0);
                if e.0.as_ref().is_none_or(|b| rank < *b) {
                    e.0 = Some(rank);
                }
            }
        }
        Self::owners(best, cat)
    }

    /// [`ImportStems::for_import`] for one batch of an import that prepares its files a few at a
    /// time: ranked against the library, the files its earlier batches brought in, and selected
    /// files the importer was able to rank ahead of time.
    pub(crate) fn against<'a>(rivals: &StemRivals, incoming: impl Iterator<Item = (&'a str, MediaKind)>) -> ImportStems {
        let (mut best, arriving_paths) = Self::arriving(incoming);
        for (key, e) in &mut best {
            // (the arriving file's own record, a trashed photo imported again, is not a rival)
            let others = rivals.seen.get(key).into_iter().flatten().filter(|(_, identity)| !arriving_paths.contains(identity));
            // A tie with a future file goes to the earlier arrival, just as in one batch.
            let future = rivals
                .planned
                .get(key)
                .and_then(BTreeSet::first)
                .map(|(rank, _)| rank)
                .filter(|rank| e.1.as_ref().is_some_and(|(arriving, _)| (rank.0, rank.1.as_str()) < (arriving.0, arriving.1.as_str())));
            e.0 = others.map(|(rank, _)| rank).chain(future).min().cloned();
        }
        Self::owners(best, None)
    }

    /// Per stem the best arriving file with its path (the library's best left for the caller), and
    /// the arriving paths as [`identity_of`] (a file's own record may spell them otherwise).
    fn arriving<'a>(incoming: impl Iterator<Item = (&'a str, MediaKind)>) -> (StemBest<'a>, HashSet<String>) {
        let mut best = StemBest::new();
        let mut arriving_paths: HashSet<String> = HashSet::new();
        for (arriving, (path, kind)) in incoming.enumerate() {
            arriving_paths.insert(identity_of(path));
            let e = best.entry(stem_key(path)).or_default();
            let rank = rank_of(path, kind, arriving as u64);
            if e.1.as_ref().is_none_or(|(b, _)| rank < *b) {
                e.1 = Some((rank, path));
            }
        }
        (best, arriving_paths)
    }

    /// The arriving files that beat the library's best at their stem.
    fn owners(best: StemBest<'_>, cat: Option<&lightcraft_catalog::Catalog>) -> ImportStems {
        let mut displaces = HashMap::new();
        let owners = best
            .into_values()
            .filter_map(|(in_library, arriving)| {
                let (rank, path) = arriving?;
                let wins = in_library.as_ref().is_none_or(|b| (rank.0, rank.1.as_str()) < (b.0, b.1.as_str()));
                // A move ranks actual catalog entries. Keep the winning rival's original spelling
                // for the recovery message, since the rank folds both case and path separators.
                if wins
                    && let Some((_, _, id)) = in_library
                    && let Some(photo) = cat.and_then(|cat| cat.photo(PhotoId(id)))
                    && let Some(owner) = file_path(photo)
                {
                    displaces.insert(path.to_string(), owner.to_string());
                }
                wins.then(|| path.to_string())
            })
            .collect();
        ImportStems { owners, displaces }
    }

    /// Whether the arriving file at `original` owns the stem sidecar of its stem.
    pub(crate) fn owns(&self, original: &str) -> bool {
        self.owners.contains(original)
    }
}

/// How the sidecar of each of photos `ids` is named in library `cat`, whose naming is `naming`
/// ([`Session::sidecar_namings`], for a thread that has the library and not the session).
pub(crate) fn namings_in(cat: &lightcraft_catalog::Catalog, naming: SidecarNaming, ids: &[PhotoId]) -> Vec<SidecarNaming> {
    lookups_in(cat, naming, Default::default(), ids).into_iter().map(|l| l.naming).collect()
}

/// [`namings_in`], with whether each photo may read the stem sidecar of its stem. They are for reading sidecars only:
/// [`Session::sidecar_lookups`] adds what a read of the photo's own file needs.
pub(crate) fn lookups_in(
    cat: &lightcraft_catalog::Catalog,
    naming: SidecarNaming,
    region_frame: lightcraft_meta::RegionFrame,
    ids: &[PhotoId],
) -> Vec<SidecarLookup> {
    let owners = StemOwners::among(cat, ids);
    ids.iter()
        .map(|id| match cat.photo(*id) {
            Some(p) => SidecarLookup { naming: owners.naming(p, naming), owns_stem: owners.owns(p), region_frame, jpeg_develop: false },
            None => SidecarLookup { naming, owns_stem: true, region_frame, jpeg_develop: false },
        })
        .collect()
}

/// Tracks packets written for copy families whose ownership changed in this session.
#[derive(Default)]
pub(crate) struct CopySidecars {
    written: HashMap<String, HashMap<PathBuf, (PhotoId, PacketVersion)>>,
    pending: BTreeMap<PhotoId, String>,
}

/// A photo assuming or relinquishing XMP ownership of its family's file.
pub(crate) struct CopySidecarChange {
    from: PhotoId,
    to: PhotoId,
    path: String,
}

impl Session {
    /// The sidecar naming for photo `id`: the library's, except under Stem naming when another
    /// catalogued file shares the stem (`IMG_0001.CR3` + `IMG_0001.JPG`) and owns the stem
    /// sidecar — a raw first, else the first by file name. The others use Full naming
    /// (`IMG_0001.JPG.xmp`), so their metadata never overwrites each other.
    /// [`Session::sidecar_naming`] for many photos, their stems' owners worked out once (per
    /// photo that is a pass over the whole catalog).
    pub fn sidecar_namings(&self, ids: &[PhotoId]) -> Vec<SidecarNaming> {
        namings_in(&self.catalog, self.xmp.naming, ids)
    }

    /// [`Session::sidecar_naming`] and the stem-sidecar ownership of photo `id`, for reading its sidecar.
    pub fn sidecar_lookup(&self, id: PhotoId) -> SidecarLookup {
        self.sidecar_lookups(&[id]).into_iter().next().unwrap_or(SidecarLookup {
            naming: self.xmp.naming,
            owns_stem: true,
            region_frame: self.xmp.region_frame,
            jpeg_develop: self.xmp.jpeg_develop,
        })
    }

    /// [`Session::sidecar_lookup`] for many photos, their stems' owners worked out once.
    pub fn sidecar_lookups(&self, ids: &[PhotoId]) -> Vec<SidecarLookup> {
        let mut lookups = lookups_in(&self.catalog, self.xmp.naming, self.xmp.region_frame, ids);
        lookups.iter_mut().for_each(|l| l.jpeg_develop = self.xmp.jpeg_develop);
        lookups
    }

    pub fn sidecar_naming(&self, id: PhotoId) -> SidecarNaming {
        match self.catalog.photo(id) {
            Some(p) if self.xmp.naming == SidecarNaming::Stem => StemOwners::among(&self.catalog, &[id]).naming(p, self.xmp.naming),
            _ => self.xmp.naming,
        }
    }

    /// Write the photo's XMP sidecar, merged into an existing one (see the module docs).
    pub fn save_sidecar(&mut self, id: PhotoId) -> Result<SidecarSaved> {
        self.save_sidecar_with(id, &StemOwners::among(&self.catalog, &[id]))
    }

    pub(crate) fn save_sidecar_with(&mut self, id: PhotoId, owners: &StemOwners) -> Result<SidecarSaved> {
        let refreshed = if self.copy_sidecars.pending.contains_key(&id) {
            self.refuse_while_trashing("XMP ownership handoff")?;
            self.persist_and_flush()?;
            Some(StemOwners::among(&self.catalog, &[id]))
        } else {
            None
        };
        let (preferred, candidates) = self.sidecar_write_paths(id, refreshed.as_ref().unwrap_or(owners))?;
        // A separated packet is still the photo's metadata. Repair it before a fresh write
        // occupies its destination; a failure preserves the queue and both existing packets.
        self.repair_sidecars_for_paths(&candidates, &RealFs)
            .map_err(|e| EngineError::Other(format!("{}: unfinished XMP repair: {e}", preferred.display())))?;
        self.write_sidecar_packet(id, preferred, &candidates, None)
    }

    fn sidecar_write_paths(&self, id: PhotoId, owners: &StemOwners) -> Result<(PathBuf, Vec<PathBuf>)> {
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        if p.copy_of.is_some() {
            return Err(EngineError::Other(format!("{} is a virtual copy: its settings live only in the library", p.file_name)));
        }
        let orig = file_path(p).ok_or_else(|| EngineError::Other(format!("{} is not a file on disk", p.file_name)))?;
        if Path::new(orig).is_relative() || !Path::new(orig).is_file() {
            return Err(EngineError::Other(format!("{}: the original {orig} is missing; no XMP sidecar is written", p.file_name)));
        }
        let naming = owners.naming(p, self.xmp.naming);
        let preferred = sidecar_path(orig, naming);
        let other = if naming == SidecarNaming::Stem { SidecarNaming::Full } else { SidecarNaming::Stem };
        let candidates = [naming, other]
            .into_iter()
            .filter(|n| *n != SidecarNaming::Stem || owners.naming(p, SidecarNaming::Stem) == SidecarNaming::Stem)
            .flat_map(|n| {
                let path = sidecar_path(orig, n);
                [path.clone(), path.with_extension("XMP")]
            })
            .collect();
        Ok((preferred, candidates))
    }

    fn write_sidecar_packet(
        &mut self,
        id: PhotoId,
        preferred: PathBuf,
        candidates: &[PathBuf],
        handoff: Option<(PhotoId, PacketVersion, &[u8])>,
    ) -> Result<SidecarSaved> {
        // Keep an existing packet's spelling/style so foreign properties survive this save and
        // subsequent Undo/Redo writes. Shared stems owned by another photo were excluded above.
        // On a case-insensitive volume `a.xmp` also answers for `a.XMP`: the spelling the folder
        // lists comes first, so the atomic write doesn't rename the packet.
        let existing: Vec<_> = candidates.iter().filter(|path| path.is_file()).cloned().collect();
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        let saved_before = sidecar_saved(p);
        // Use one listing for the save target and all record and search-observation comparisons. A new sidecar only
        // needs a listing if a check must resolve its spelling after the write.
        let recorded_paths: Vec<_> = {
            let found = self.found_sidecars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let found_endings = found.get(&id).into_iter().flatten().flat_map(|found| found.endings.iter().cloned());
            sidecars_read(p)
                .chain(saved_before.clone())
                .chain(found_endings)
                .filter_map(|ending| file_path(p).and_then(|original| ending.beside(original)))
                .collect()
        };
        let spellings = std::cell::LazyCell::new(|| {
            let candidates = existing.iter().chain(existing.is_empty().then_some(&preferred));
            let mut names: HashSet<_> = candidates.filter_map(|path| path.file_name().map(ToOwned::to_owned)).collect();
            let folded: HashSet<_> = names.iter().map(|name| name.to_string_lossy().to_lowercase()).collect();
            // A different spelling that only starts answering after this check cannot be taken for an alias.
            for path in &recorded_paths {
                if let Some(name) = path.file_name()
                    && !names.contains(name)
                    && folded.contains(&name.to_string_lossy().to_lowercase())
                    && path.is_file()
                {
                    names.insert(name.to_owned());
                }
            }
            crate::rename::listed_names(&preferred, names)
        });
        let listed = |name: &std::ffi::OsStr| spellings.as_ref().and_then(|names| names.get(name).copied());
        let same_file = |a: &Path, b: &Path| same_listed_sidecar(a, b, listed);
        let path = if handoff.is_some() {
            preferred.clone()
        } else {
            existing
                .iter()
                .find(|path| path.file_name().and_then(listed).unwrap_or(true))
                .or_else(|| existing.first())
                .cloned()
                .unwrap_or_else(|| preferred.clone())
        };
        self.validate_sidecar_packets_for_paths(std::slice::from_ref(&path), &RealFs)?;
        let err = |e: std::io::Error| EngineError::Other(format!("{}: {e}", path.display()));
        let existing_bytes;
        let bytes = if let Some((_, _, bytes)) = handoff {
            bytes
        } else {
            existing_bytes = match crate::read_file::read_regular(&path, SIDECAR_READ_MAX) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(e) => return Err(err(e)),
            };
            &existing_bytes
        };
        let gps_owned = self.gps_edited.contains(&id) || handoff.is_some_and(|(from, _, _)| self.gps_edited.contains(&from));
        let captured_owned = self.captured_edited.contains(&id) || handoff.is_some_and(|(from, _, _)| self.captured_edited.contains(&from));
        let read = sidecar_read(p);
        let read_here = |ending: &SidecarEnding| is_sidecar_of(p, ending, &path, same_file);
        let unnamed = matches!(read, Some((_, None)));
        let found = self.found_sidecars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let found_here = |found: &FoundSidecar| found.endings.iter().any(read_here);
        let of_photo = found.get(&id).map(Vec::as_slice).unwrap_or_default();
        let seen = of_photo.iter().find(|found| found_here(found)).cloned();
        let other_found = of_photo.iter().any(|found| !found_here(found));
        drop(found);
        // (where the record doesn't name this one, a search may have seen that it is one that was read or saved)
        let here = seen.as_ref().is_some_and(|found| !found.saved) || sidecars_read(p).any(|ending| read_here(&ending));
        let recorded_saved_here = saved_before.as_ref().is_some_and(read_here);
        let saved_here = seen.as_ref().is_some_and(|found| found.saved) || recorded_saved_here;
        // (a save to another sidecar of the photo changes nothing about the one that was read)
        let settled = here || seen.is_some() || (unnamed && !other_found);
        // A verified handoff gives the new owner a saved packet, including any fields still marked unread.
        let handed = handoff.map(|(_, version, _)| version);
        let profile = ProfileAtSave {
            known: self.profile_reference_known(&p.develop),
            at_read: read.as_ref().map(|(profile, _)| *profile).filter(|profile| *profile != NONE_READ),
            read: here && handed.is_none(),
            ours: read.is_none() || saved_here || handed.is_some(),
            seen: handed.or_else(|| seen.and_then(|found| found.seen)),
            luts: &self.lut_profiles,
        };
        // (without a record, a later save would take the other one for this library's by its settings: right for one that the
        // record says it saved, and a new record has no place to go on saying so)
        let mut others = existing.iter().filter(|other| !same_file(other, &path)).peekable();
        // (a photo without a record gets one when this is its only sidecar. With two there, both can be from before the record)
        let other_beside = others.peek().is_some();
        let was_saved = |other: &Path| saved_before.as_ref().is_some_and(|saved| is_sidecar_of(p, saved, other, same_file));
        let other_there = other_found || (read.is_some() && others.any(|other| !was_saved(other)));
        // our develop settings then stand beside the reference: from there on they say which profile it stood beside
        let record = if settled || read.is_none() {
            sidecar_settled(p, &path, other_there, other_beside, read_here)
        } else {
            sidecar_saved_to(p, &path, recorded_saved_here)
        };
        let (data, merged, backup) =
            sidecar_contents(&path, bytes, self.sidecar_packet_of(p), &(self.clock)(), gps_owned, captured_owned, &profile).map_err(err)?;
        if let Some((_, version, _)) = handoff {
            let mut unchanged = || crate::read_file::read_regular(&path, SIDECAR_READ_MAX).is_ok_and(|bytes| PacketVersion::of(&bytes) == version);
            if !unchanged() {
                return Err(EngineError::Other(format!("{} changed during the XMP handoff", path.display())));
            }
            lightcraft_catalog::safe_file::write_atomic_if_unchanged(&path, data.as_bytes(), &mut unchanged).map_err(err)?;
        } else {
            write_atomic(&path, data.as_bytes()).map_err(err)?;
        }
        if let Some(written) = file_path(p).and_then(|path| self.copy_sidecars.written.get_mut(path)) {
            written.insert(path.clone(), (id, PacketVersion::of(data.as_bytes())));
        }
        self.note_sidecar_write(&path, data.as_bytes());
        if let Some(op) = record
            && let Err(e) = self.apply_system(op)
        {
            log::warn!("{}: the save is not recorded: {e}", path.display());
        } else {
            self.forget_found_sidecar(id, &path, same_file);
        }
        Ok(SidecarSaved { path, merged, backup })
    }

    /// Commit the `ops` of reading the photos' packets, each of `reads` from its file, as one undo step. Only then are they
    /// read: a dropped or failed read leaves what a search saw of the sidecar, so one replaced since stays unread.
    pub(crate) fn commit_sidecar_reads(&mut self, label: &str, ops: Vec<Op>, reads: &[(PhotoId, PathBuf)]) -> Result<()> {
        self.commit_keeping_wb(label, Op::Batch { ops })?;
        for (id, from) in reads {
            self.forget_found_sidecar(*id, from, one_file);
        }
        Ok(())
    }

    /// Keep what a search on a worker saw of the sidecars of photos that are now pointed at other files, for the next save.
    /// Each of `relinks` is a photo, still at the file it is taken from, with those that it knows as its own and that are
    /// beside the other file too ([`SameFolders::seen_beside`]). Only the session knows it, so the photo's record stops naming
    /// them: after a restart, what they hold counts as unread. Not part of the undo step: undone after a save, it would say
    /// again that a sidecar was read which that save found replaced. Returns ops for that step, of the photos where nothing
    /// was seen: the sidecar beside the other file is unread. Asks the disk nothing: this is on the app's drawing thread.
    pub(crate) fn note_found_sidecars(&mut self, relinks: Vec<(PhotoId, Vec<FoundSidecar>)>) -> Result<Vec<Op>> {
        let (mut noted, mut found, mut unread) = (Vec::new(), Vec::new(), Vec::new());
        for (id, mut seen) in relinks {
            let Some(p) = self.catalog.photo(id) else { continue };
            // (an earlier search saw the sidecars of the file that the photo leaves now)
            self.found_sidecars.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&id);
            let Some(op) = sidecars_unnamed(p) else { continue };
            // (only what the record still says: the photo can have read another sidecar since the search)
            let known = known_sidecars(p.sidecar_read_profile.as_deref(), file_path(p).unwrap_or_default());
            seen.retain(|seen| known.iter().any(|known| known.endings == seen.endings && known.saved == seen.saved));
            if seen.is_empty() {
                unread.push(op);
            } else {
                noted.push(op);
                found.push((id, seen));
            }
        }
        if !noted.is_empty() {
            self.apply_system(Op::Batch { ops: noted })?;
            self.found_sidecars.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(found);
        }
        Ok(unread)
    }

    /// The op of [`sidecar_unread_at`]. What a search saw of the photo's sidecars is forgotten, but for one that is beside
    /// `path` too: another file's sidecar can hold the very same, and was not read for that.
    pub(crate) fn sidecar_unread_at(&self, p: &Photo, path: &str, folders: &mut SameFolders) -> Option<Op> {
        let found = || self.found_sidecars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // (taken out, as the drive can be slow to answer)
        let seen = found().remove(&p.id);
        if let Some(mut seen) = seen {
            let old = file_path(p).unwrap_or_default();
            seen.retain(|sidecar| sidecar.endings.iter().any(|ending| folders.still_beside(ending, old, path)));
            if !seen.is_empty() {
                found().insert(p.id, seen);
            }
        }
        sidecar_unread_at(p, path, folders)
    }

    /// The sidecar `path` of photo `id` was read or saved: how a search saw it says nothing any more. How it saw the photo's
    /// other sidecar still does.
    fn forget_found_sidecar(&self, id: PhotoId, path: &Path, same_file: impl Fn(&Path, &Path) -> bool) {
        let Some(p) = self.catalog.photo(id) else { return };
        let mut found = self.found_sidecars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(of_photo) = found.get_mut(&id) else { return };
        of_photo.retain(|found| !found.endings.iter().any(|ending| is_sidecar_of(p, ending, path, &same_file)));
        if of_photo.is_empty() {
            found.remove(&id);
        }
    }

    /// LightCraft moved photo `id`, and its sidecar with the ending `was` went along to where its ending is `now`: what a
    /// search saw of it holds under both names, as the move can still fail or be undone.
    pub(crate) fn found_sidecar_moved(&self, id: PhotoId, was: &SidecarEnding, now: &SidecarEnding) {
        let mut found = self.found_sidecars.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let of_photo = found.get_mut(&id).into_iter().flatten();
        for found in of_photo.filter(|found| found.endings.contains(was)) {
            if !found.endings.contains(now) {
                found.endings.push(now.clone());
            }
        }
    }

    pub(crate) fn copy_sidecar_change(&self, id: PhotoId, copy_of: Option<PhotoId>) -> Option<CopySidecarChange> {
        let photo = self.catalog.photo(id)?;
        let path = file_path(photo)?;
        let (from, to) = match (photo.copy_of, copy_of) {
            (Some(from), None) if self.catalog.photo(from).and_then(|p| file_path(p)) == Some(path) => (from, id),
            (None, Some(to)) => (id, to),
            _ => return None,
        };
        Some(CopySidecarChange { from, to, path: path.to_owned() })
    }

    pub(crate) fn queue_copy_sidecar_handoffs(&mut self, changes: Vec<CopySidecarChange>) {
        for CopySidecarChange { from, to, path } in changes {
            if self.catalog.photo(from).is_none_or(|p| p.copy_of == Some(to)) && self.is_copy_sidecar_owner(to, &path) {
                self.copy_sidecars.pending.remove(&from);
                self.copy_sidecars.written.entry(path.clone()).or_default();
                self.copy_sidecars.pending.insert(to, path);
            }
        }
    }

    fn is_copy_sidecar_owner(&self, id: PhotoId, path: &str) -> bool {
        self.catalog.photo(id).is_some_and(|p| p.copy_of.is_none() && file_path(p) == Some(path))
    }

    fn has_copy_sidecar_to_reconcile(&self, id: PhotoId, path: &str) -> bool {
        self.copy_sidecars.written.get(path).is_some_and(|packets| packets.values().any(|(from, _)| *from != id))
    }

    /// Publish an automatic handoff only after the new catalog owner is durable. Failed reads
    /// and writes stay pending, and a retry checks the current owner and exact packet again.
    pub(crate) fn finish_copy_sidecars(&mut self) -> usize {
        if self.copy_sidecars.pending.is_empty()
            || self.trash_busy()
            || (self.library.is_some() && !self.pending_log.is_empty())
            || self.flush_log().is_err()
        {
            return 0;
        }
        let mut written = 0;
        for (id, path) in std::mem::take(&mut self.copy_sidecars.pending) {
            if !self.xmp.auto_write || !self.is_copy_sidecar_owner(id, &path) || !self.has_copy_sidecar_to_reconcile(id, &path) {
                continue;
            }
            if self.interaction.as_ref().is_some_and(|drag| drag.photo == id) {
                self.copy_sidecars.pending.insert(id, path);
                continue;
            }
            match self.reconcile_copy_sidecars(id, &path) {
                Ok(count) => written += count,
                Err(e) => {
                    log::warn!("XMP ownership handoff: {e}");
                    self.copy_sidecars.pending.insert(id, path);
                }
            }
        }
        written
    }

    fn reconcile_copy_sidecars(&mut self, id: PhotoId, original: &str) -> Result<usize> {
        let Some(packets) = self.copy_sidecars.written.get(original) else { return Ok(0) };
        let (_, candidates) = self.sidecar_write_paths(id, &StemOwners::among(&self.catalog, &[id]))?;
        let handoffs: Vec<_> = candidates
            .iter()
            .filter_map(|path| {
                let handoff = packets.get(path).copied().filter(|(from, _)| *from != id)?;
                Some((path, handoff))
            })
            .collect();
        let mut written = 0;
        for (path, handoff) in handoffs {
            let bytes = match crate::read_file::read_regular(path, SIDECAR_READ_MAX) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(EngineError::Other(format!("{}: {e}", path.display()))),
            };
            if PacketVersion::of(&bytes) == handoff.1 {
                self.write_sidecar_packet(id, path.clone(), &candidates, Some((handoff.0, handoff.1, &bytes)))?;
                written += 1;
            }
        }
        Ok(written)
    }

    /// Whether a sidecar save of settings `d` knows what to say of the profile reference (`crs:Look`) beside them: their
    /// profile is ours, a camera profile or a profile imported in this library. An imported profile's id this library
    /// doesn't have (a sidecar read before its profile was imported, or after it was deleted) is the one case where the
    /// existing reference is all that names the profile: it is kept, and replaced once the profile resolves or the
    /// photo is given another profile.
    pub fn profile_reference_known(&self, d: &lightcraft_develop::DevelopSettings) -> bool {
        let id = d.profile.id.as_str();
        !id.starts_with("lut:") || self.lut_profiles.iter().any(|p| p.id == id)
    }

    /// The sidecar packet of photo `p`, with its profile's reference ([`with_look`]) when it uses a profile read
    /// from an XMP file.
    pub fn sidecar_packet_of(&self, p: &Photo) -> String {
        with_look(sidecar_packet(p, &self.catalog), crate::profile_refs::sidecar_look(&p.develop, &self.lut_profiles).as_ref())
    }

    /// The op that applies a photo's sidecar (or embedded XMP) to the catalog, if there is one. A virtual copy is
    /// refused, as [`Session::save_sidecar`] refuses it.
    pub fn read_sidecar_op(&self, id: PhotoId) -> Result<Option<(Op, PathBuf)>> {
        self.read_sidecar_op_with_warnings(id).map(|result| result.map(|(op, from, _)| (op, from)))
    }

    /// Like [`Session::read_sidecar_op`], retaining transient diagnostics for the command report.
    pub fn read_sidecar_op_with_warnings(&self, id: PhotoId) -> Result<Option<(Op, PathBuf, Vec<crate::import::ImportWarning>)>> {
        let Some(read) = self.read_sidecar_packet(id, self.sidecar_lookup(id))? else { return Ok(None) };
        // An explicit reread can follow an external EXIF change even without a crop. Refresh
        // content through the normal reload operations so decoded pixels and render keys agree.
        let probe = OriginalProbe::whole(read.original(), self.media.file_probe.as_ref());
        self.sidecar_packet_op(id, read, probe).map(Some)
    }

    /// The first half of [`Session::read_sidecar_op_with_warnings`]: the photo's packet, read and parsed, with the
    /// sidecar lookup already worked out ([`Session::sidecar_lookups`]: a folder of photos knows its owners once,
    /// instead of one pass over the catalog per photo). The original itself is not probed: the caller does that
    /// (a folder's read on a worker, and only where [`PacketRead::needs_frame`]) for [`Session::sidecar_packet_op`].
    /// A folder's paced read does this too on its worker ([`acquire_packet`]), so that the pump reads no file.
    pub(crate) fn read_sidecar_packet(&self, id: PhotoId, lookup: SidecarLookup) -> Result<Option<PacketRead>> {
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        acquire_packet(p, lookup, self.xmp.region_frame).map_err(EngineError::Other)
    }

    /// The second half of [`Session::read_sidecar_op_with_warnings`]: the op, source and warnings for a packet
    /// [`Session::read_sidecar_packet`] read, with `probe` what a look at the original as it is now found (nothing:
    /// it wasn't probed or can't be read, so there is no frame to place a crop or saved Upright in).
    pub(crate) fn sidecar_packet_op(
        &self,
        id: PhotoId,
        read: PacketRead,
        probe: OriginalProbe,
    ) -> Result<(Op, PathBuf, Vec<crate::import::ImportWarning>)> {
        let PacketRead { packet, from, orig, first, region_frame, jpeg_develop } = read;
        let OriginalProbe { full, frame } = probe;
        if let Some(info) = &full {
            self.note_orientation(info);
        }
        let (op, mut warnings, _) = self.sidecar_op_reloading(id, full.as_ref(), |base, changed| {
            // (the packet is parsed again for the reloaded photo; the orientation the file states was read with the
            // packet, and stays what it was)
            let mut sc = if changed {
                let packet = packet.as_deref().ok_or_else(|| EngineError::Other(format!("{orig}: the file changed: read it again")))?;
                let again =
                    parse_packet(base, packet, &from, &orig, region_frame, jpeg_develop).map_err(EngineError::Other)?.with_orientation_of(&first);
                SidecarData { other_beside: first.other_beside, ..again }
            } else {
                first
            };
            if sc.needs_frame() {
                sc.prepare_frame(full.as_ref().or(frame.as_ref()).and_then(crate::media::ProbeInfo::stored_frame));
            }
            Ok(sc)
        })?;
        for warning in &mut warnings {
            warning.path.clone_from(&orig);
        }
        Ok((op, from, warnings))
    }

    /// [`Self::sidecar_op`] for a sidecar read along with its file (`info`, a probe of it now): where the content
    /// changed, the reload's ops come first and the sidecar goes on top of what they read, so that decoded pixels,
    /// geometry and settings agree. `parsed` gives the sidecar for that state of the photo (and is told whether
    /// there is a reload). Also returns the sidecar's warnings and the crop it holds.
    pub(crate) fn sidecar_op_reloading(
        &self,
        id: PhotoId,
        info: Option<&crate::media::ProbeInfo>,
        parsed: impl FnOnce(&Photo, bool) -> Result<SidecarData>,
    ) -> Result<(Op, Vec<crate::import::ImportWarning>, Option<Value>)> {
        if self
            .copy_sidecars
            .pending
            .get(&id)
            .is_some_and(|path| self.is_copy_sidecar_owner(id, path) && self.has_copy_sidecar_to_reconcile(id, path))
        {
            return Err(EngineError::Other(
                "XMP is waiting for the virtual-copy ownership change to be saved. Try reading it again after saving.".into(),
            ));
        }
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        let mut content = Vec::new();
        if let Some(info) = info.filter(|info| content_changed(p, info)) {
            let targets = self.catalog.photos().map(|p| (p.id, false));
            let member = |target| if target == id { crate::cmd::convert::Member::Chosen } else { crate::cmd::convert::Member::Follows };
            crate::cmd::convert::reload_ops_held(&self.catalog, id, info, &mut content, &mut Vec::new(), targets, member);
        }
        // the sidecar goes on top of what the reload just read, not on the catalog's copy from
        // before it: its ops come last and would put the old camera fields, capture time and
        // develop settings (a lens correction the reload turned on) back
        let base = reloaded(p, id, &content);
        let sc = parsed(&base, !content.is_empty())?;
        let (warnings, held) = (sc.warnings.clone(), sc.unframed_crop.clone());
        content.push(self.sidecar_op_on(id, &base, sc));
        Ok((Op::Batch { ops: content }, warnings, held))
    }

    /// The op that applies what a sidecar says (already read and parsed, e.g. on a worker
    /// thread) to photo `id`: the sidecar wins. No file is read.
    pub fn sidecar_op(&self, id: PhotoId, sc: SidecarData) -> Result<Op> {
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        Ok(self.sidecar_op_on(id, p, sc))
    }

    /// [`Self::sidecar_op`] with `p` as photo `id`'s state before the sidecar is merged in.
    fn sidecar_op_on(&self, id: PhotoId, p: &lightcraft_catalog::Photo, sc: SidecarData) -> Op {
        let sc = sc.resolve_label(&self.catalog);
        let mut q = p.clone();
        let merged = merge_into(&mut q, &sc, &self.lut_profiles, &(self.clock)());
        if merged.kept_own_profile {
            self.note_kept_own_profile(id);
        }
        let mut ops = vec![
            Op::SetRating { id, rating: q.rating },
            Op::SetFlag { id, flag: q.flag },
            Op::SetLabel { id, label: q.label },
            Op::SetMeta { id, meta: Box::new(q.meta.clone()) },
        ];
        if q.captured != p.captured {
            ops.push(Op::SetCaptured { id, captured: q.captured.clone() });
        }
        if q.sidecar_read_profile != p.sidecar_read_profile {
            ops.push(Op::SetSidecarReadProfile { id, profile: q.sidecar_read_profile.clone() });
        }
        if merged.develop {
            let supplied = match &sc.develop {
                Some(DevelopPatch::Partial(v)) => crate::Supplied::of_partial(v),
                _ => crate::Supplied::ALL,
            };
            ops.extend(self.develop_op_reloaded(id, p, (*q.develop).clone(), "Read Metadata from File", supplied));
        }
        Op::Batch { ops }
    }

    /// Auto-write: sidecars for photos changed by `ops` (errors are logged, not returned).
    pub(crate) fn auto_write_sidecars(&mut self, ops: &[Op]) {
        let mut ids = Vec::new();
        ops.iter().for_each(|o| op_photos(o, &mut ids));
        self.auto_write_sidecar_ids(ids);
    }

    /// Gather changed IDs before the saves mutate retained physical repair queues.
    pub(crate) fn auto_write_sidecars_since(&mut self, log_start: usize) {
        let mut ids = Vec::new();
        if let Some(ops) = self.pending_log.get(log_start..) {
            ops.iter().for_each(|o| op_photos(o, &mut ids));
        }
        self.auto_write_sidecar_ids(ids);
    }

    /// Cancellation and an unchanged drag make no new log entry. The earlier
    /// commit still needs its sidecar, now from the restored settings.
    pub(super) fn write_deferred_sidecar(&mut self, id: PhotoId, deferred: bool) {
        if deferred && self.xmp.auto_write {
            self.auto_write_sidecar_ids(vec![id]);
        }
    }

    fn auto_write_sidecar_ids(&mut self, mut ids: Vec<PhotoId>) {
        // Only the dragged photo holds a live preview. Other photos need their sidecars
        // now, before the catalog save clears the command's ops.
        if let Some(drag) = &mut self.interaction {
            let before = ids.len();
            ids.retain(|id| *id != drag.photo);
            drag.deferred_sidecar |= ids.len() != before;
        }
        if ids.is_empty() {
            return;
        }
        let owners = StemOwners::among(&self.catalog, &ids);
        for id in ids {
            if self.copy_sidecars.pending.contains_key(&id) {
                self.unsaved_sidecars.insert(id);
                continue;
            }
            if self.catalog.photo(id).is_some_and(|p| file_path(p).is_some() && p.copy_of.is_none()) {
                match self.save_sidecar_with(id, &owners) {
                    Ok(_) => {
                        self.unsaved_sidecars.remove(&id);
                    }
                    Err(e) => {
                        // kept for a retry once the file is reachable: a network share that dropped out mustn't leave
                        // the sidecar silently behind the edit
                        log::warn!("auto-write XMP: {e}");
                        self.unsaved_sidecars.insert(id);
                    }
                }
            }
        }
    }

    /// How many photos have an automatic sidecar write waiting (it failed: the folder offline, read-only or full).
    pub fn unsaved_sidecars(&self) -> usize {
        self.unsaved_sidecars.len() + self.copy_sidecars.pending.keys().filter(|id| !self.unsaved_sidecars.contains(id)).count()
    }

    /// Write the waiting sidecars whose originals are reachable again (the availability cache answers without
    /// touching the disk for the others); photos that are gone, or with auto-write off, are dropped from the wait.
    /// Returns how many were written.
    pub fn retry_unsaved_sidecars(&mut self) -> usize {
        let mut written = self.finish_copy_sidecars();
        if !self.xmp.auto_write {
            self.unsaved_sidecars.clear();
            return 0;
        }
        let mut ready = Vec::new();
        for id in self.unsaved_sidecars.clone() {
            // A retry reads the current settings too. Leave a live preview
            // queued until it has been committed or cancelled.
            if self.interaction.as_ref().is_some_and(|drag| drag.photo == id) || self.copy_sidecars.pending.contains_key(&id) {
                continue;
            }
            match self.catalog.photo(id).filter(|p| p.copy_of.is_none()).and_then(|p| file_path(p).map(str::to_owned)) {
                None => {
                    self.unsaved_sidecars.remove(&id);
                }
                Some(path) if self.media.availability.exists(&path) == Some(true) => ready.push(id),
                Some(_) => {}
            }
        }
        if ready.is_empty() {
            return written;
        }
        let owners = StemOwners::among(&self.catalog, &ready);
        for id in ready {
            match self.save_sidecar_with(id, &owners) {
                Ok(_) => {
                    self.unsaved_sidecars.remove(&id);
                    written += 1;
                }
                Err(e) => log::debug!("retry XMP: {e}"),
            }
        }
        written
    }
}

#[cfg(test)]
mod tests {
    /// A physical Duplicate stores its original's hash plus `:dup<id>`: its unchanged file isn't reloaded.
    #[test]
    fn a_duplicates_unchanged_file_is_not_changed_content() {
        let mut p = lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(7),
            lightcraft_catalog::Source::File { path: "a.jpg".into() },
            "a.jpg",
            "JPEG",
            60,
            40,
            "2026-01-01T00:00:00",
        );
        p.content_hash = Some("abc123:dup7".into());
        let mut info = crate::media::ProbeInfo { width: 60, height: 40, content_hash: Some("abc123".into()), ..Default::default() };
        assert!(!super::content_changed(&p, &info));
        info.content_hash = Some("def456".into());
        assert!(super::content_changed(&p, &info));
        info.content_hash = Some("abc123".into());
        info.width = 61;
        assert!(super::content_changed(&p, &info));
    }

    /// The search for a photo's other sidecar, for each photo of an import, doesn't go through the folder: that would take a
    /// time that grows with the square of the photos in it (review of #6787). It still finds `photo.XMP` beside `photo.xmp`
    /// where those are two, a link to the same file or a copy of it as well, and with a `photo.xMp` there too. (Only a file
    /// with several links can take a look through the folder, where the system doesn't give the name of the entry.)
    #[test]
    fn looking_for_the_other_sidecar_of_an_imported_photo_does_not_list_its_folder() {
        for tells_case in [false, true] {
            let dir = crate::tests_xmp::temp_dir(&format!("other-sidecar-listings-{tells_case}"));
            #[cfg(windows)]
            if tells_case {
                let _ = std::process::Command::new("fsutil").args(["file", "setCaseSensitiveInfo"]).arg(dir.join(".")).arg("enable").output();
            }
            std::fs::write(dir.join("case.txt"), "").unwrap();
            if tells_case && dir.join("CASE.txt").is_file() {
                lightcraft_testkit::skip!(System, "the disk makes no difference of letter case");
                continue;
            }
            let settings = serde_json::to_string(&lightcraft_develop::DevelopSettings::default()).unwrap();
            let ours = lightcraft_meta::write_xmp(&Default::default(), Some(&settings));
            for other in ["", "jpg.xmp", "linked elsewhere", "linked XMP", "copied XMP", "linked XMP and xMp", "copied XMP and xMp"] {
                let before = crate::rename::LISTINGS.get();
                let stem = dir.join(format!("photo {other}").replace('.', " "));
                let sidecar = stem.with_extension("xmp");
                std::fs::write(&sidecar, &ours).unwrap();
                let there = match other {
                    "" | "linked elsewhere" => None,
                    "jpg.xmp" => Some(stem.with_extension(other)),
                    _ if !tells_case => continue,
                    _ => Some(stem.with_extension("XMP")),
                };
                let linked = other.starts_with("linked");
                let elsewhere = (other == "linked elsewhere").then(|| stem.with_extension("backup"));
                let third = other.ends_with("xMp").then(|| stem.with_extension("xMp"));
                for path in there.iter().chain(&elsewhere).chain(&third) {
                    if linked {
                        std::fs::hard_link(&sidecar, path).unwrap();
                    } else {
                        std::fs::write(path, &ours).unwrap();
                    }
                }
                let mut read = super::parse_sidecar(&ours, crate::crs::Target::Rendered).unwrap();
                read.beside_file = Some(super::SidecarEnding(".xmp".into()));
                read.note_other_at_import(&stem.with_extension("jpg").to_string_lossy());
                let expected = there.map(|there| super::SidecarEnding(if there.extension().unwrap() == "XMP" { ".XMP" } else { ".jpg.xmp" }.into()));
                assert_eq!(read.other_beside, expected, "{other:?}, tells case {tells_case}");
                if cfg!(windows) || !linked {
                    assert_eq!(crate::rename::LISTINGS.get(), before, "{other:?}, tells case {tells_case}");
                }
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_sidecar_that_returns_after_the_save_listing_keeps_its_own_entry() {
        let dir = crate::tests::TestDir::new("sidecar-returned-after-listing");
        let target = dir.join("photo.xmp");
        let recorded = dir.join("photo.XMP");
        std::fs::write(&target, b"unread packet").unwrap();
        if recorded.exists() {
            lightcraft_testkit::skip!(System, "this folder can't hold photo.XMP and photo.xmp");
            return;
        }
        for linked in [false, true] {
            if linked {
                std::fs::hard_link(&target, &recorded).unwrap();
            } else {
                std::fs::write(&recorded, b"read packet").unwrap();
            }
            let names = [&target, &recorded].into_iter().map(|path| path.file_name().unwrap().to_owned()).collect();
            let held = dir.join("photo.held");
            std::fs::rename(&recorded, &held).unwrap();
            let snapshot = crate::rename::listed_names(&target, names).unwrap();
            std::fs::rename(&held, &recorded).unwrap();
            let listed = |name: &std::ffi::OsStr| snapshot.get(name).copied();
            assert_eq!(listed(recorded.file_name().unwrap()), Some(false));
            assert!(!super::same_listed_sidecar(&recorded, &target, listed), "linked = {linked}");
            std::fs::remove_file(&recorded).unwrap();
        }
    }

    /// #6000: an import reads a sidecar through the same cap as every other sidecar read: a huge one is skipped, a
    /// small one is read.
    #[test]
    fn an_import_sidecar_over_the_cap_is_skipped() {
        let dir = crate::tests_xmp::temp_dir("import-sidecar-cap");
        let small = dir.join("small.xmp");
        std::fs::write(&small, "<x/>").unwrap();
        assert_eq!(super::read_import_sidecar(&small).as_deref(), Some("<x/>"));
        // sparse: no disk is used for the length
        let huge = dir.join("huge.xmp");
        std::fs::File::create(&huge).unwrap().set_len(super::SIDECAR_READ_MAX + 1).unwrap();
        assert_eq!(super::read_import_sidecar(&huge), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A JPEG whose path is now a FIFO with no writer is an error, not a wait for one (#5535). Read on a thread, so
    /// that a regression fails here instead of hanging the run.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_jpeg_that_became_a_fifo_is_refused_without_blocking() {
        let dir = crate::tests_xmp::temp_dir("jpeg-fifo");
        let fifo = dir.join("photo.jpg");
        // (no unsafe code in this crate: the coreutils tool makes the FIFO)
        if !std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
            lightcraft_testkit::skip!(System, "no mkfifo");
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let original = fifo.to_string_lossy().to_string();
        std::thread::spawn(move || {
            let lookup = super::SidecarLookup { naming: Default::default(), owns_stem: true, region_frame: Default::default(), jpeg_develop: false };
            let _ = tx.send(super::read_packet(&original, lightcraft_catalog::MediaKind::Image, lookup));
        });
        let read = rx.recv_timeout(std::time::Duration::from_secs(20)).expect("the read waits for a writer");
        let error = read.unwrap_err();
        assert!(error.contains("photo.jpg"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An original that is now a FIFO states no orientation, and the read doesn't wait for a writer (#5634): Read
    /// Metadata from File takes the orientation from the original even when a sidecar holds the packet.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_original_that_became_a_fifo_gives_no_orientation_without_blocking() {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = crate::tests_xmp::temp_dir("orientation-fifo");
        let fifo = dir.join("photo.jpg");
        if !std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
            lightcraft_testkit::skip!(System, "no mkfifo");
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let original = fifo.to_string_lossy().to_string();
        std::thread::spawn(move || {
            let _ = tx.send(super::file_orientation(&original));
        });
        let read = rx.recv_timeout(std::time::Duration::from_secs(20));
        if read.is_err() {
            // release a blocked open on regression without waiting for a reader ourselves
            let _ = std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&fifo);
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read.expect("the read waits for a writer"), None);
    }

    /// Under the stored frame, replacing the regions replaces what describes them too: a packet with no size or
    /// orientation of its own (`mwg-rs:Rotation`, or no `AppliedToDimensions`) is not turned by the packet it replaces.
    #[test]
    fn replacing_regions_drops_the_earlier_packets_size_and_orientation() {
        let mut base = super::SidecarData {
            regions: Some(Vec::new()),
            regions_drawn_on: Some((32.0, 24.0)),
            stored_regions: true,
            orientation: Some(lightcraft_meta::Orientation::Rotate90),
            ..Default::default()
        };
        base.override_with(super::SidecarData { regions: Some(Vec::new()), ..Default::default() });
        assert!(!base.stored_regions);
        assert!(base.regions_drawn_on.is_none());
        assert!(base.orientation.is_none());
    }

    /// Whatever the frame, replacing the regions replaces the size they were drawn on: a replacement that states none
    /// is not turned by the packet it replaces.
    #[test]
    fn replacing_regions_drops_the_earlier_drawn_on_size_under_detect() {
        let mut base = super::SidecarData { regions: Some(Vec::new()), regions_drawn_on: Some((32.0, 24.0)), ..Default::default() };
        base.override_with(super::SidecarData { regions: Some(Vec::new()), ..Default::default() });
        assert!(base.regions_drawn_on.is_none());
    }

    /// Issue #2674: a WebP keeps its EXIF and XMP chunks after the image data, a TIFF's first IFD can follow its strips
    /// and a JPEG's Exif other long segments, so the orientation can be past the first [`super::ORIENTATION_SPAN`] of
    /// the file. Every file gives what the import gives reading it whole: Exif over XMP wherever each is, a WebP's last
    /// EXIF chunk and a JPEG's first Exif segment, and none for a file that states none.
    #[test]
    fn the_file_orientation_is_found_after_the_image_data() {
        let dir = std::env::temp_dir().join(format!("lightcraft-file-orientation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
            orientation: Some(lightcraft_meta::Orientation::Rotate90),
            ..Default::default()
        });
        let span = super::ORIENTATION_SPAN as usize;
        let (o6, o8) = (Some(lightcraft_meta::Orientation::Rotate90), Some(lightcraft_meta::Orientation::Rotate270));
        // a WebP: VP8X, then `chunks`
        let webp = |chunks: &[(&[u8], Vec<u8>)]| {
            let mut w = b"RIFF\0\0\0\0WEBP".to_vec();
            for (id, data) in [(&b"VP8X"[..], vec![0; 10])].iter().chain(chunks) {
                w.extend_from_slice(id);
                w.extend_from_slice(&(data.len() as u32).to_le_bytes());
                w.extend_from_slice(data);
                if data.len() % 2 == 1 {
                    w.push(0);
                }
            }
            let size = u32::try_from(w.len() - 8).unwrap();
            w[4..8].copy_from_slice(&size.to_le_bytes());
            w
        };
        let image = |len: usize| (&b"VP8L"[..], vec![0; len]);
        let exif_chunk = (&b"EXIF"[..], [&b"Exif\0\0"[..], &exif].concat());
        // an EXIF chunk over the span (orientation 6 too), one stating no orientation, and an XMP packet stating 8
        let huge_exif = (&b"EXIF"[..], [&b"Exif\0\0"[..], &exif, &vec![0; span]].concat());
        let plain = lightcraft_meta::write_exif(&lightcraft_meta::Metadata::default());
        let plain_chunk = (&b"EXIF"[..], [&b"Exif\0\0"[..], &plain].concat());
        let packet = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { orientation: o8, ..Default::default() }, None);
        let xmp_chunk = (&b"XMP "[..], packet.clone().into_bytes());
        // the XMP packet padded with whitespace to `len` bytes
        let padded_xmp = |len: usize| {
            let mut p = packet.clone().into_bytes();
            p.resize(len, b' ');
            (&b"XMP "[..], p)
        };
        // an EXIF chunk holding only a TIFF header, whose IFD offset (16) points past the chunk's end into the next
        // chunk's data, where an IFD stating orientation 6 sits
        let stray_exif = (&b"EXIF"[..], b"II*\0\x10\0\0\0".to_vec());
        let stray_ifd = (&b"JUNK"[..], vec![1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
        // a TIFF whose first IFD follows more than the first MiB of image data: an orientation tag of `values` values
        // whose field starts with `value` (with more than two, it is an offset), a tag pointing elsewhere, and an XMP
        // packet (tag 700) stored after the IFD
        let tiff = |le: bool, orientation: Option<(u32, u16)>, xmp: Option<&str>| {
            let (u16_of, u32_of): (fn(u16) -> [u8; 2], fn(u32) -> [u8; 4]) =
                if le { (u16::to_le_bytes, u32::to_le_bytes) } else { (u16::to_be_bytes, u32::to_be_bytes) };
            let strips = span + 64;
            let mut entries = Vec::new();
            if let Some((values, value)) = orientation {
                entries.push((274u16, 3u16, values, [u16_of(value), [0, 0]].concat()));
            }
            entries.push((305, 2, 64, u32_of(4).to_vec()));
            let packet_at = 8 + strips + 2 + 12 * (entries.len() + usize::from(xmp.is_some())) + 4;
            if let Some(x) = xmp {
                entries.push((700, 7, x.len() as u32, u32_of(packet_at as u32).to_vec()));
            }
            let mut t = if le { b"II*\0".to_vec() } else { b"MM\0*".to_vec() };
            t.extend_from_slice(&u32_of(8 + strips as u32));
            t.resize(8 + strips, 0);
            t.extend_from_slice(&u16_of(entries.len() as u16));
            for (tag, kind, count, value) in entries {
                t.extend_from_slice(&u16_of(tag));
                t.extend_from_slice(&u16_of(kind));
                t.extend_from_slice(&u32_of(count));
                t.extend_from_slice(&value);
            }
            t.extend_from_slice(&[0; 4]);
            t.extend_from_slice(xmp.unwrap_or_default().as_bytes());
            t
        };
        // a JPEG: the APP1 payloads `early`, more than the first MiB of other segments, `late`, the image data
        let jpeg = |early: &[Vec<u8>], late: &[Vec<u8>]| {
            let app1 = |j: &mut Vec<u8>, payload: &Vec<u8>| {
                j.extend_from_slice(&[0xff, 0xe1]);
                j.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
                j.extend_from_slice(payload);
            };
            let mut j = vec![0xff, 0xd8];
            early.iter().for_each(|p| app1(&mut j, p));
            for _ in 0..17 {
                j.extend_from_slice(&[0xff, 0xef, 0xff, 0xff]);
                j.resize(j.len() + 0xfffd, 0);
            }
            late.iter().for_each(|p| app1(&mut j, p));
            j.extend_from_slice(&[0xff, 0xda, 0, 2, 0xff, 0xd9]);
            j
        };
        let exif_app1 = [&b"Exif\0\0"[..], &exif].concat();
        let plain_app1 = [&b"Exif\0\0"[..], &plain].concat();
        let xmp_app1 = [&b"http://ns.adobe.com/xap/1.0/\0"[..], packet.as_bytes()].concat();
        for (name, bytes, want) in [
            ("small.webp", webp(&[image(64), exif_chunk.clone()]), o6),
            ("large.webp", webp(&[image(span + 64), exif_chunk.clone(), xmp_chunk.clone()]), o6),
            // EXIF wins in whichever order the chunks come, and an XMP in the first MiB doesn't stop the search
            ("reversed.webp", webp(&[image(span + 64), xmp_chunk.clone(), exif_chunk.clone()]), o6),
            ("xmp-first.webp", webp(&[xmp_chunk.clone(), image(span + 64), exif_chunk.clone()]), o6),
            ("none.webp", webp(&[image(span + 64), exif_chunk.clone()])[..span + 100].to_vec(), None),
            ("xmp.webp", webp(&[image(span + 64), xmp_chunk.clone()]), o8),
            // an EXIF chunk of any size is read by its IFD: one over the span, one (without `Exif\0\0`, big-endian)
            // whose IFD is more than the span into it
            ("huge.webp", webp(&[image(span + 64), huge_exif, xmp_chunk.clone()]), o6),
            ("late-ifd.webp", webp(&[image(span + 64), (&b"EXIF"[..], tiff(false, Some((1, 6)), None)), xmp_chunk.clone()]), o6),
            // nothing outside the EXIF chunk is read for its IFD
            ("outside.webp", webp(&[image(span + 64), stray_exif, stray_ifd, xmp_chunk.clone()]), o8),
            // the last EXIF chunk counts, here a late one stating no orientation after one in the first MiB
            ("last-exif.webp", webp(&[exif_chunk, image(span + 64), plain_chunk, xmp_chunk]), o8),
            // an XMP chunk of the span is read
            ("span-xmp.webp", webp(&[image(64), padded_xmp(span)]), o8),
            ("le.tif", tiff(true, Some((1, 8)), None), o8),
            ("be.tif", tiff(false, Some((1, 8)), None), o8),
            ("offset.tif", tiff(true, Some((3, 8)), None), None),
            // the tag wins over the IFD's XMP; XMP fills in for no tag or an invalid one
            ("both.tif", tiff(true, Some((1, 6)), Some(&packet)), o6),
            ("xmp.tif", tiff(false, None, Some(&packet)), o8),
            ("invalid.tif", tiff(true, Some((1, 0)), Some(&packet)), o8),
            ("none.jpg", jpeg(&[], &[]), None),
            ("xmp-first.jpg", jpeg(std::slice::from_ref(&xmp_app1), std::slice::from_ref(&exif_app1)), o6),
            ("xmp-only.jpg", jpeg(&[], std::slice::from_ref(&xmp_app1)), o8),
            // the first Exif segment counts, though it states no orientation
            ("two-exif.jpg", jpeg(&[plain_app1], &[exif_app1, xmp_app1]), o8),
        ] {
            assert_eq!(lightcraft_meta::extract(&bytes).orientation, want, "import: {name}");
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(super::file_orientation(&path.to_string_lossy()), want, "{name}");
        }
        // a larger XMP chunk isn't read, where the import (reading the whole file) takes its orientation
        let over = webp(&[image(64), padded_xmp(span + 1)]);
        assert_eq!(lightcraft_meta::extract(&over).orientation, o8);
        std::fs::write(dir.join("over-xmp.webp"), over).unwrap();
        assert_eq!(super::file_orientation(&dir.join("over-xmp.webp").to_string_lossy()), None);
        assert_eq!(super::file_orientation(&dir.join("missing.webp").to_string_lossy()), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Issue #2674: the same for a PNG, whose `eXIf` and XMP `iTXt` chunks can follow the image data, and a PSD, whose
    /// image resources can outgrow the first [`super::ORIENTATION_SPAN`].
    #[test]
    fn a_png_or_psd_gives_the_orientation_the_import_gives() {
        let dir = std::env::temp_dir().join(format!("lightcraft-png-psd-orientation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let span = super::ORIENTATION_SPAN as usize;
        let (o6, o8) = (Some(lightcraft_meta::Orientation::Rotate90), Some(lightcraft_meta::Orientation::Rotate270));
        let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { orientation: o6, ..Default::default() });
        let plain = lightcraft_meta::write_exif(&lightcraft_meta::Metadata::default());
        let packet = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { orientation: o8, ..Default::default() }, None);
        // a PNG: its IHDR, then `chunks`, each with a CRC (nothing checks it)
        let png = |chunks: &[(&[u8], Vec<u8>)]| {
            let mut p = b"\x89PNG\r\n\x1a\n".to_vec();
            for (id, data) in [(&b"IHDR"[..], vec![0; 13])].iter().chain(chunks) {
                p.extend_from_slice(&(data.len() as u32).to_be_bytes());
                p.extend_from_slice(id);
                p.extend_from_slice(data);
                p.extend_from_slice(&[0; 4]);
            }
            p
        };
        let idat = |len: usize| (&b"IDAT"[..], vec![0; len]);
        let iend = (&b"IEND"[..], Vec::new());
        let exif_chunk = (&b"eXIf"[..], exif.clone());
        let plain_chunk = (&b"eXIf"[..], plain.clone());
        // an `iTXt` chunk: the keyword, compression flag `flag`, method, no language, no translated keyword, the text
        let itxt = |keyword: &[u8], flag: u8, text: &[u8]| (&b"iTXt"[..], [keyword, &[0, flag, 0, 0, 0], text].concat());
        let xmp_key = &b"XML:com.adobe.xmp"[..];
        let xmp_chunk = itxt(xmp_key, 0, packet.as_bytes());
        // the XMP packet padded with whitespace, in a chunk of `len` bytes
        let padded_xmp = |len: usize| {
            let mut p = packet.clone().into_bytes();
            p.resize(len - 22, b' ');
            itxt(xmp_key, 0, &p)
        };
        // a big-endian TIFF stream whose IFD, stating orientation 6, is more than the span into it
        let ifd = [0u8, 1, 1, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0];
        let late_ifd = [&b"MM\0*"[..], &(8 + span as u32).to_be_bytes(), &vec![0; span], &ifd].concat();
        // an `eXIf` holding only a TIFF header, whose IFD offset (20) points past the chunk's end into the next chunk's
        // data, where an IFD stating orientation 6 sits
        let stray_exif = (&b"eXIf"[..], b"II*\0\x14\0\0\0".to_vec());
        let stray_ifd = (&b"juNK"[..], vec![1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
        // a PSD: its header, `colour` bytes of colour-mode data, the image resources (id, data), `pixels` other bytes
        let psd = |colour: usize, resources: &[(u16, &[u8])], pixels: usize| {
            let mut section = Vec::new();
            for (id, data) in resources {
                section.extend_from_slice(b"8BIM");
                section.extend_from_slice(&id.to_be_bytes());
                section.extend_from_slice(&[0, 0]);
                section.extend_from_slice(&(data.len() as u32).to_be_bytes());
                section.extend_from_slice(data);
                if data.len() % 2 == 1 {
                    section.push(0);
                }
            }
            // a valid header: one RGB pixel, 8 bits
            let mut p = b"8BPS\0\x01".to_vec();
            p.resize(12, 0);
            p.extend_from_slice(&[0, 3, 0, 0, 0, 1, 0, 0, 0, 1, 0, 8, 0, 3]);
            p.extend_from_slice(&(colour as u32).to_be_bytes());
            p.resize(p.len() + colour, 0);
            p.extend_from_slice(&(section.len() as u32).to_be_bytes());
            p.extend_from_slice(&section);
            p.resize(p.len() + pixels, 0);
            p
        };
        let long = vec![0; span + 64];
        let (exif_res, plain_res, xmp_res, long_res) = ((1058, &exif[..]), (1058, &plain[..]), (1060, packet.as_bytes()), (1039, &long[..]));
        let late_png = png(&[idat(span + 64), exif_chunk.clone()]);
        let late_psd = psd(0, &[long_res, exif_res], 0);
        for (name, bytes, want) in [
            ("early.png", png(&[exif_chunk.clone(), idat(span + 64), iend.clone()]), o6),
            ("late.png", png(&[idat(span + 64), exif_chunk.clone(), xmp_chunk.clone(), iend.clone()]), o6),
            // the `eXIf` wins in whichever order the chunks come, and an XMP in the first MiB doesn't stop the search
            ("reversed.png", png(&[idat(span + 64), xmp_chunk.clone(), exif_chunk.clone(), iend.clone()]), o6),
            ("xmp-first.png", png(&[xmp_chunk.clone(), idat(span + 64), exif_chunk.clone(), iend.clone()]), o6),
            ("xmp.png", png(&[idat(span + 64), xmp_chunk.clone(), iend.clone()]), o8),
            ("none.png", png(&[idat(span + 64), iend.clone()]), None),
            // the `eXIf` is cut short, or comes after the end of the image
            ("cut.png", late_png[..late_png.len() - 6].to_vec(), None),
            ("after-iend.png", png(&[idat(span + 64), iend.clone(), exif_chunk.clone()]), None),
            // an `eXIf` of any size is read by its IFD: with `Exif\0\0`, over the span, and with its IFD past the span
            ("prefixed.png", png(&[idat(span + 64), (&b"eXIf"[..], [&b"Exif\0\0"[..], &exif].concat())]), o6),
            ("huge.png", png(&[idat(64), (&b"eXIf"[..], [&exif[..], &vec![0; span]].concat()), xmp_chunk.clone()]), o6),
            ("late-ifd.png", png(&[idat(span + 64), (&b"eXIf"[..], late_ifd), xmp_chunk.clone()]), o6),
            // nothing outside the `eXIf` is read for its IFD
            ("outside.png", png(&[idat(span + 64), stray_exif, stray_ifd, xmp_chunk.clone()]), o8),
            // the last `eXIf` counts, here a late one stating no orientation after one in the first MiB
            ("last-exif.png", png(&[exif_chunk.clone(), idat(span + 64), plain_chunk, xmp_chunk.clone()]), o8),
            // a compressed packet or another keyword isn't the XMP; a chunk of the span is read
            ("compressed.png", png(&[idat(span + 64), xmp_chunk.clone(), itxt(xmp_key, 1, packet.as_bytes())]), o8),
            ("only-compressed.png", png(&[idat(span + 64), itxt(xmp_key, 1, packet.as_bytes())]), None),
            ("other-text.png", png(&[idat(span + 64), itxt(b"Comment", 0, packet.as_bytes())]), None),
            ("short-text.png", png(&[idat(span + 64), xmp_chunk.clone(), (&b"iTXt"[..], b"XML:com.adobe.xmp\0\0".to_vec())]), o8),
            ("span-xmp.png", png(&[idat(64), padded_xmp(span)]), o8),
            ("late.psd", late_psd.clone(), o6),
            ("early.psd", psd(0, &[exif_res], span + 64), o6),
            // Exif wins in whichever order the resources come; XMP fills in for none, or none stating an orientation
            ("both.psd", psd(0, &[xmp_res, long_res, exif_res], 0), o6),
            ("xmp.psd", psd(768, &[long_res, xmp_res], 0), o8),
            ("plain.psd", psd(0, &[long_res, plain_res, xmp_res], 0), o8),
            ("none.psd", psd(0, &[long_res], span), None),
            // as at import, nothing is taken from resources that are cut short or state their Exif twice
            ("cut.psd", late_psd[..late_psd.len() - 1].to_vec(), None),
            ("two-exif.psd", psd(0, &[long_res, exif_res, exif_res], 0), None),
        ] {
            assert_eq!(lightcraft_meta::extract(&bytes).orientation, want, "import: {name}");
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(super::file_orientation(&path.to_string_lossy()), want, "{name}");
        }
        // a larger XMP chunk isn't read, where the import (reading the whole file) takes its orientation
        let over = png(&[idat(64), padded_xmp(span + 1)]);
        assert_eq!(lightcraft_meta::extract(&over).orientation, o8);
        std::fs::write(dir.join("over-xmp.png"), over).unwrap();
        assert_eq!(super::file_orientation(&dir.join("over-xmp.png").to_string_lossy()), None);
        std::fs::remove_dir_all(dir).unwrap();

        // the `eXIf` as the last chunk walked, and as the first one not: IHDR, `chunks` of empty `IDAT`, the `eXIf`
        let steps = super::png_chunk_steps;
        let split = |chunks: usize| png(&[vec![idat(0); chunks], vec![exif_chunk.clone()]].concat());
        let len = |chunks: usize| (8 + 25 + 12 * chunks + 12 + exif.len()) as u64;
        let walked = (0..).find(|&n| n as u64 + 2 == steps(len(n)) && n as u64 + 3 > steps(len(n + 1))).unwrap();
        let (last, past) = (split(walked), split(walked + 1));
        assert_eq!(last.len() as u64, len(walked));
        assert_eq!(super::png_orientation(&mut std::io::Cursor::new(&last), true), o6);
        assert_eq!(lightcraft_meta::extract(&past).orientation, o6);
        assert_eq!(super::png_orientation(&mut std::io::Cursor::new(&past), true), None);
        // image data split into chunks of a KiB is walked whatever its length, up to the limit
        let kib_chunks = png(&[vec![idat(1012); 6000], vec![exif_chunk.clone()]].concat());
        assert_eq!(super::png_orientation(&mut std::io::Cursor::new(&kib_chunks), true), o6);
        assert_eq!(steps(u64::MAX), 1 << 20);

        // image resources that end exactly at the limit, and a byte past it
        let limit = super::PSD_RESOURCES_SPAN as usize;
        let padding = vec![0; limit - 58 - exif.len().next_multiple_of(2)];
        let within = psd(0, &[(1039, &padding[..]), exif_res], 0);
        assert_eq!(within.len(), limit);
        assert_eq!(super::psd_orientation(&mut std::io::Cursor::new(&within), true), o6);
        let past = psd(1, &[(1039, &padding[..]), exif_res], 0);
        assert_eq!(lightcraft_meta::extract(&past).orientation, o6);
        assert_eq!(super::psd_orientation(&mut std::io::Cursor::new(&past), true), None);
    }

    #[test]
    fn sidecars_are_written_only_beside_an_existing_original() {
        let dir = std::env::temp_dir().join(format!("lightcraft-sidecar-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("IMG_1.jpg"), b"original").unwrap();
        let originals = [
            (r"\\192.0.2.1\share\IMG_1.jpg".to_string(), false),
            (dir.join("IMG_2.jpg").to_string_lossy().to_string(), false),
            (dir.join("IMG_1.jpg").to_string_lossy().to_string(), true),
        ];
        for (original, written) in originals {
            let _ = std::fs::remove_file(dir.join("IMG_1.xmp"));
            let mut s = Session::new();
            let p = Photo::new(PhotoId(1), Source::File { path: original.clone() }, "IMG_1.jpg", "JPEG", 4, 3, "2026-01-01T00:00:00");
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            assert_eq!(s.save_sidecar(PhotoId(1)).is_ok(), written, "{original}");
            assert_eq!(dir.join("IMG_1.xmp").is_file(), written, "{original}");
            assert!(!dir.join("IMG_2.xmp").exists(), "{original}");
            assert!(!Path::new(r"\\192.0.2.1\share\IMG_1.xmp").exists(), "{original}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A readable sidecar whose merged packet fails read-back (too many namespace declarations in scope) is kept: the
    /// save fails instead of moving it to a backup and writing fresh content only.
    #[test]
    fn a_readable_sidecar_that_cannot_be_merged_is_kept() {
        let dir = std::env::temp_dir().join(format!("lightcraft-sidecar-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let decls: String = (0..500).map(|i| format!(" xmlns:n{i}=\"urn:n:{i}\"")).collect();
        let old = format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"{decls}><rdf:Description rdf:about=\"\"/></rdf:RDF></x:xmpmeta>"
        );
        assert!(lightcraft_meta::parse_xmp(&old).is_ok(), "the existing sidecar is readable");
        let path = dir.join("a.xmp");
        std::fs::write(&path, &old).unwrap();
        let fresh = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() }, &[("settings", "{}")]);
        assert!(
            super::sidecar_contents(
                &path,
                &std::fs::read(&path).unwrap(),
                fresh,
                "t",
                false,
                false,
                &super::ProfileAtSave { known: true, at_read: Some("lc.color"), read: true, ours: false, seen: None, luts: &[] }
            )
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no backup was made");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Text that is not XMP at all (it parses as empty metadata, but has no `rdf:RDF` element) is backed up and replaced.
    #[test]
    fn a_sidecar_with_no_rdf_element_is_backed_up_and_replaced() {
        let dir = std::env::temp_dir().join(format!("lightcraft-sidecar-plain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.xmp");
        std::fs::write(&path, "not xml at all").unwrap();
        let fresh = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() }, &[("settings", "{}")]);
        let (data, merged, backup) = super::sidecar_contents(
            &path,
            &std::fs::read(&path).unwrap(),
            fresh.clone(),
            "t",
            false,
            false,
            &super::ProfileAtSave { known: true, at_read: Some("lc.color"), read: true, ours: false, seen: None, luts: &[] },
        )
        .unwrap();
        assert!(!merged && data == fresh);
        assert!(backup.is_some_and(|b| std::fs::read_to_string(b).unwrap() == "not xml at all"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A sidecar over the parser's namespace-declaration limit cannot be read or merged: the save fails and the file stays.
    #[test]
    fn a_sidecar_over_the_complexity_limit_is_kept() {
        let dir = std::env::temp_dir().join(format!("lightcraft-sidecar-complex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let decls: String = (0..600).map(|i| format!(" xmlns:n{i}=\"urn:n:{i}\"")).collect();
        let old = format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"{decls}><rdf:Description rdf:about=\"\"/></rdf:RDF></x:xmpmeta>"
        );
        assert_eq!(lightcraft_meta::parse_xmp(&old).unwrap_err(), lightcraft_meta::XmpError::TooComplex);
        let path = dir.join("a.xmp");
        std::fs::write(&path, &old).unwrap();
        let fresh = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() }, &[("settings", "{}")]);
        assert!(
            super::sidecar_contents(
                &path,
                &std::fs::read(&path).unwrap(),
                fresh,
                "t",
                false,
                false,
                &super::ProfileAtSave { known: true, at_read: Some("lc.color"), read: true, ours: false, seen: None, luts: &[] }
            )
            .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no backup was made");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A sidecar written by Lightroom Classic (names flat, paths in `lr:hierarchicalSubject`)
    /// gives the photo its keywords as paths.
    #[test]
    fn sidecar_keywords_keep_their_hierarchy() {
        let m = lightcraft_meta::Metadata {
            keywords: vec!["Lisbon".into(), "Places".into()],
            hierarchical_keywords: vec!["Places|Lisbon".into()],
            ..Default::default()
        };
        let sc = super::parse_sidecar(&lightcraft_meta::write_xmp(&m, None), crate::crs::Target::Rendered).unwrap();
        assert_eq!(sc.keywords, Some(vec!["Places|Lisbon".to_string()]));
    }

    /// Issue #2556: a sidecar's `lc:settings` colour-range mask keeps at most `MAX_COLOR_RANGE_SAMPLES` samples.
    #[test]
    fn sidecar_color_range_samples_are_capped() {
        use lightcraft_develop::{MAX_COLOR_RANGE_SAMPLES, Mask, MaskComponent, MaskOp, MaskShape};
        let samples: Vec<[f64; 3]> = (0..1000).map(|i| [i as f64 / 1000.0, 0.1, -0.1]).collect();
        let mut d = DevelopSettings::default();
        let shape = MaskShape::ColorRange { samples: samples.clone(), refine: 50.0 };
        d.masks.push(Mask { id: 1, components: vec![MaskComponent { name: None, op: MaskOp::Add, invert: false, shape }], ..Default::default() });
        let xmp = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata::default(), Some(&d.to_json().to_string()));
        let sc = super::parse_sidecar(&xmp, crate::crs::Target::Rendered).unwrap();
        let Some(DevelopPatch::Full(s)) = sc.develop else { panic!("expected full settings") };
        let Some(MaskShape::ColorRange { samples: got, .. }) = s.masks.first().and_then(|m| m.components.first()).map(|c| &c.shape) else {
            panic!("expected a colour range")
        };
        assert_eq!(got.as_slice(), &samples[..MAX_COLOR_RANGE_SAMPLES]);
    }

    use super::*;
    use lightcraft_catalog::Meta;

    fn photo() -> Photo {
        let mut p = Photo::new(PhotoId(7), Source::File { path: "/x/IMG_1.jpg".into() }, "IMG_1.jpg", "JPEG", 40, 30, "2026-01-01T00:00:00");
        p.rating = 4;
        p.flag = Flag::Pick;
        p.label = Some(ColorLabel::Purple);
        p.captured = Some("2025-06-07T08:09:10".into());
        p.meta = Meta {
            title: "Dune & sky".into(),
            caption: "Line <one>\nline two".into(),
            copyright: "© 2026 Me".into(),
            creator: "Ann Lee".into(),
            location: "Namib".into(),
            keywords: vec!["desert".into(), "red".into()],
            gps: Some((-24.75, 15.3)),
            ..Default::default()
        };
        let mut d = DevelopSettings::default();
        d.light.exposure = 0.75;
        d.effects.clarity = 22.0;
        d.crop.geometry.angle = 2.5;
        d.masks.push(lightcraft_develop::Mask { id: 1, ..Default::default() });
        p.develop = Arc::new(d);
        p
    }

    #[test]
    fn naming() {
        assert_eq!(sidecar_path("/a/b/IMG_1.CR3", SidecarNaming::Stem), PathBuf::from("/a/b/IMG_1.xmp"));
        assert_eq!(sidecar_path("/a/b/IMG_1.CR3", SidecarNaming::Full), PathBuf::from("/a/b/IMG_1.CR3.xmp"));
    }

    #[test]
    fn packet_roundtrip_restores_everything() {
        let p = photo();
        let x = sidecar_packet(&p, &lightcraft_catalog::Catalog::new());
        let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
        assert_eq!(sc.rating, Some(4));
        assert_eq!(sc.flag, Some(Flag::Pick));
        assert_eq!(sc.label, Some(Some(ColorLabel::Purple)));
        let mut q = Photo::new(PhotoId(7), p.source.clone(), "IMG_1.jpg", "JPEG", 40, 30, "2026-01-01T00:00:00");
        q.captured = p.captured.clone();
        q.meta.gps = p.meta.gps;
        assert!(merge_into(&mut q, &sc, &[], "now").develop);
        assert_eq!(q.develop, p.develop);
        assert_eq!(q.meta, p.meta);
        assert_eq!((q.rating, q.flag, q.label), (p.rating, p.flag, p.label));
        assert_eq!(q.edited.as_deref(), Some("now"));
    }

    #[test]
    fn a_location_another_app_changed_is_the_one_read() {
        // the other app rewrote the standard property and kept LightCraft's own, which it doesn't know
        let theirs = lightcraft_meta::Metadata { sublocation: Some("Harbour".into()), ..Default::default() };
        let edited = lightcraft_meta::write_xmp_lc(&theirs, &[("location", "Old Town")]);
        assert_eq!(parse_sidecar(&edited, crate::crs::Target::Rendered).unwrap().location.as_deref(), Some("Harbour"));
        // a sidecar with LightCraft's property alone still gives the location
        let only_lc = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata::default(), &[("location", "Old Town")]);
        assert_eq!(parse_sidecar(&only_lc, crate::crs::Target::Rendered).unwrap().location.as_deref(), Some("Old Town"));
    }

    #[test]
    fn a_sidecar_position_the_writer_rounded_leaves_the_photos_position_alone() {
        // 48°51'29.6" from Exif: the writer's millionth-of-a-minute rounding reads back a slightly different f64
        let mut p = photo();
        p.meta.gps = Some((48.0 + 51.0 / 60.0 + 29.6 / 3600.0, 2.0 + 17.0 / 60.0 + 40.2 / 3600.0));
        let sc = parse_sidecar(&sidecar_packet(&p, &lightcraft_catalog::Catalog::new()), crate::crs::Target::Rendered).unwrap();
        let mut q = p.clone();
        merge_into(&mut q, &sc, &[], "now");
        assert_eq!(q.meta.gps, p.meta.gps);
        // a sidecar that really moves the photo still wins
        let mut moved = sc;
        moved.gps = Some((48.86, 2.295));
        merge_into(&mut q, &moved, &[], "now");
        assert_eq!(q.meta.gps, Some((48.86, 2.295)));
    }

    #[test]
    fn export_rights_override_reaches_the_packet_only_when_given() {
        let p = photo();
        let cat = lightcraft_catalog::Catalog::new();
        let r = crate::export::RightsOverride { creator: Some("Studio X".into()), copyright: Some(String::new()), ..Default::default() };
        let artist = |x: &str| lightcraft_meta::parse_xmp(x).unwrap().metadata;
        let over = artist(&sidecar_packet_with(&p, &cat, false, Some(&r), crate::export::MetadataPolicy::All));
        assert_eq!((over.artist.as_deref(), over.copyright.as_deref()), (Some("Studio X"), None));
        let plain = artist(&sidecar_packet(&p, &cat));
        assert_eq!((plain.artist.as_deref(), plain.copyright.as_deref()), (Some("Ann Lee"), Some("© 2026 Me")));
    }

    /// Another app rejects a photo in a sidecar LightCraft wrote (Bridge writes `xmp:Rating="-1"` and keeps the
    /// `lc:` properties it doesn't know): the reject is read, not undone by the `lc:flag` LightCraft wrote before.
    #[test]
    fn a_reject_another_app_wrote_wins_over_an_older_lc_flag() {
        let cat = lightcraft_catalog::Catalog::new();
        for flag in [Flag::None, Flag::Pick] {
            let mut p = photo();
            p.flag = flag;
            let ours = sidecar_packet(&p, &cat);
            let rating = "<xmp:Rating>4</xmp:Rating>";
            assert!(ours.contains(rating), "{ours}");
            let theirs = ours.replace(rating, "<xmp:Rating>-1</xmp:Rating>");
            let sc = parse_sidecar(&theirs, crate::crs::Target::RawAbsolute).unwrap();
            assert_eq!((sc.rating, sc.flag), (Some(0), Some(Flag::Reject)), "lc:flag {flag:?}");
        }
    }

    #[test]
    fn deferred_crs_sidecar_keeps_existing_adjustments() {
        let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
            xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
            crs:Exposure2012="-999999" crs:IncrementalTemperature="-999999" crs:PerspectiveUpright="-999999" crs:Blacks2012="-22"/>"#;
        let sc = parse_sidecar(x, crate::crs::Target::Rendered).unwrap();
        let mut p = photo();
        let develop = std::sync::Arc::make_mut(&mut p.develop);
        develop.light.exposure = 1.25;
        develop.wb.temp = 7000.0;
        develop.geometry.upright = lightcraft_develop::Upright::Level;
        assert!(merge_into(&mut p, &sc, &[], "t").develop);
        assert_eq!(p.develop.light.exposure, 1.25);
        assert_eq!(p.develop.wb.temp, 7000.0);
        assert_eq!(p.develop.geometry.upright, lightcraft_develop::Upright::Level);
        assert_eq!(p.develop.light.blacks, -22.0);
        assert!(sc.warnings.iter().any(|w| w.fields.iter().any(|f| f == "Exposure2012")));
    }

    #[test]
    fn foreign_sidecar_rating_reject_label_and_crs() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
            xmp:Rating="-1" xmp:Label="Green" crs:Exposure2012="-0.40" crs:Vibrance="+12"/></rdf:RDF></x:xmpmeta>"#;
        let sc = parse_sidecar(x, crate::crs::Target::RawAbsolute).unwrap();
        assert_eq!((sc.rating, sc.flag, sc.label), (Some(0), Some(Flag::Reject), Some(Some(ColorLabel::Green))));
        let mut p = photo();
        let before = p.develop.clone();
        assert!(merge_into(&mut p, &sc, &[], "t").develop);
        assert_eq!(p.develop.light.exposure, -0.4);
        assert_eq!(p.develop.color.vibrance, 12.0);
        assert_eq!(p.develop.effects.clarity, before.effects.clarity, "crs partial keeps unrelated settings");
        assert_eq!(p.meta.title, "Dune & sky", "fields the sidecar doesn't state are kept");
    }

    /// A reject read from another app's `xmp:Rating="-1"` is written back as -1, so the photo is
    /// still rejected in that app after LightCraft saves the sidecar; a rated reject keeps its stars.
    #[test]
    fn a_reject_is_written_as_rating_minus_one() {
        let mut p = photo();
        (p.rating, p.flag) = (0, Flag::Reject);
        let x = sidecar_packet(&p, &lightcraft_catalog::Catalog::new());
        assert_eq!(lightcraft_meta::parse_xmp(&x).unwrap().metadata.rating, Some(-1), "{x}");
        let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
        assert_eq!((sc.rating, sc.flag), (Some(0), Some(Flag::Reject)));
        p.rating = 3;
        let x = sidecar_packet(&p, &lightcraft_catalog::Catalog::new());
        assert_eq!(lightcraft_meta::parse_xmp(&x).unwrap().metadata.rating, Some(3), "{x}");
    }

    #[test]
    fn op_photo_collection() {
        let mut v = Vec::new();
        op_photos(
            &Op::Batch {
                ops: vec![
                    Op::SetRating { id: PhotoId(1), rating: 2 },
                    Op::SetFlag { id: PhotoId(1), flag: Flag::Pick },
                    Op::SetLabel { id: PhotoId(3), label: None },
                ],
            },
            &mut v,
        );
        assert_eq!(v, vec![PhotoId(1), PhotoId(3)]);
        // Edit Capture Time (and its undo), alone and in a batch
        let mut v = Vec::new();
        op_photos(&Op::SetCaptured { id: PhotoId(4), captured: None }, &mut v);
        op_photos(
            &Op::Batch {
                ops: vec![
                    Op::SetCaptured { id: PhotoId(5), captured: Some("1987-06-05T04:03:02".into()) },
                    Op::SetCaptured { id: PhotoId(4), captured: Some("1987-06-05T04:03:02".into()) },
                ],
            },
            &mut v,
        );
        assert_eq!(v, vec![PhotoId(4), PhotoId(5)]);
    }
}

#[cfg(test)]
#[path = "sidecar/tests_repair_saves.rs"]
mod tests_repair_saves;

#[cfg(test)]
#[path = "sidecar/tests_repair_companions.rs"]
mod tests_repair_companions;

#[cfg(test)]
#[path = "sidecar/tests_repair_provenance.rs"]
mod tests_repair_provenance;

#[cfg(test)]
#[path = "sidecar/tests_stem_owners.rs"]
mod tests_stem_owners;

#[cfg(test)]
mod jpeg_header_tests {
    use super::{JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS, read_jpeg_xmp};
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    struct CountedReader {
        cursor: Cursor<Vec<u8>>,
        bytes_read: usize,
        largest_read: usize,
        seeks: usize,
        chunk: usize,
        read_error_at: Option<u64>,
        seek_error: bool,
    }

    impl CountedReader {
        fn new(bytes: Vec<u8>) -> Self {
            Self { cursor: Cursor::new(bytes), bytes_read: 0, largest_read: 0, seeks: 0, chunk: usize::MAX, read_error_at: None, seek_error: false }
        }
    }

    impl Read for CountedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.largest_read = self.largest_read.max(buf.len());
            if self.read_error_at.is_some_and(|at| self.cursor.position() >= at) {
                return Err(io::Error::other("injected header read failure"));
            }
            let len = buf.len().min(self.chunk);
            let read = self.cursor.read(&mut buf[..len])?;
            self.bytes_read += read;
            Ok(read)
        }
    }

    impl Seek for CountedReader {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.seeks += 1;
            if self.seek_error {
                return Err(io::Error::other("injected header seek failure"));
            }
            self.cursor.seek(pos)
        }
    }

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let len = u16::try_from(payload.len() + 2).unwrap();
        let mut bytes = vec![0xff, marker];
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    fn packet(rating: i8) -> String {
        lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { rating: Some(rating), ..Default::default() }, None)
    }

    fn xmp_segment(packet: &str) -> Vec<u8> {
        let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        payload.extend_from_slice(packet.as_bytes());
        segment(0xe1, &payload)
    }

    fn jpeg(packet: &str) -> Vec<u8> {
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(xmp_segment(packet));
        bytes
    }

    #[test]
    fn first_standard_packet_skips_other_segments_and_stops_before_tail() {
        let first = packet(2);
        let first_payload_len = xmp_segment(&first).len() - 4;
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(segment(0xe0, &[7; 17]));
        bytes.extend(segment(0xe1, b"Exif\0\0tiny"));
        let mut extended = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
        extended.extend_from_slice(&[0; 40]);
        extended.extend_from_slice(b"not a standard packet");
        bytes.extend(segment(0xe1, &extended));
        bytes.extend(xmp_segment(&first));
        let end = bytes.len();
        bytes.extend(xmp_segment(&packet(5)));
        bytes.extend_from_slice(&[0xff, 0xda, 0, 2]);
        bytes.extend_from_slice(&[3; 128]);
        let mut reader = CountedReader::new(bytes);
        reader.read_error_at = Some(end as u64);
        assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS).unwrap(), Some(first));
        assert_eq!(reader.cursor.position(), end as u64, "later packets and image bytes are not read");
        assert_eq!(reader.bytes_read, end - 17, "APP0 payload is skipped, not buffered");
        assert_eq!(reader.seeks, 1);
        assert_eq!(reader.largest_read, first_payload_len, "reads at most one complete APP1 payload at a time");
    }

    #[test]
    fn stops_at_sos_or_eoi_without_reading_later_xmp() {
        for stop in [0xda, 0xd9] {
            let mut bytes = vec![0xff, 0xd8, 0xff, stop];
            bytes.extend(xmp_segment(&packet(3)));
            let mut reader = CountedReader::new(bytes);
            reader.read_error_at = Some(4);
            assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS).unwrap(), None);
            assert_eq!((reader.bytes_read, reader.cursor.position(), reader.seeks), (4, 4, 0));
        }
    }

    #[test]
    fn rejects_incomplete_app1_even_when_partial_xmp_parses() {
        let expected = packet(4);
        let mut bytes = jpeg(&expected);
        let declared = u16::from_be_bytes([bytes[4], bytes[5]]) + 7;
        bytes[4..6].copy_from_slice(&declared.to_be_bytes());
        let partial = lightcraft_meta::jpeg_segments(&bytes).xmp.unwrap();
        assert_eq!(partial, expected, "the shared extractor tolerates a truncated declared payload");
        assert_eq!(super::parse_sidecar(&partial, crate::crs::Target::Rendered).unwrap().rating, Some(4));
        let len = bytes.len();
        let mut reader = CountedReader::new(bytes);
        assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS).unwrap(), None);
        assert_eq!(reader.bytes_read, len);
    }

    #[test]
    fn span_budget_counts_soi_headers_and_skipped_payloads() {
        let expected = packet(3);
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(segment(0xe0, &[9; 23]));
        bytes.extend(xmp_segment(&expected));
        let end = bytes.len();
        let mut exact = CountedReader::new(bytes.clone());
        assert_eq!(read_jpeg_xmp(&mut exact, end as u64, JPEG_XMP_HEADER_STEPS).unwrap(), Some(expected));
        assert_eq!(exact.cursor.position(), end as u64, "a complete early APP1 does not require EOI");
        assert_eq!(exact.bytes_read, end - 23);
        let mut short = CountedReader::new(bytes);
        assert_eq!(read_jpeg_xmp(&mut short, (end - 1) as u64, JPEG_XMP_HEADER_STEPS).unwrap(), None);
        assert_eq!((short.bytes_read, short.cursor.position(), short.seeks), (10, 33, 1), "reject before APP1 payload read");
        assert_eq!(short.largest_read, 2);
    }

    #[test]
    fn span_budget_rejects_skip_before_seeking() {
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(segment(0xe0, &[8; 18]));
        bytes.extend(xmp_segment(&packet(1)));
        let mut reader = CountedReader::new(bytes);
        assert_eq!(read_jpeg_xmp(&mut reader, 6, JPEG_XMP_HEADER_STEPS).unwrap(), None);
        assert_eq!((reader.bytes_read, reader.cursor.position(), reader.seeks), (6, 6, 0));
    }

    #[test]
    fn marker_budget_counts_fill_and_standalone_markers() {
        let expected = packet(1);
        // Two fill steps, SOI, TEM, RST3, then APP1: six steps after the initial SOI.
        let mut bytes = vec![0xff, 0xd8, 0xff, 0xff, 0xff, 0xd8, 0xff, 0x01, 0xff, 0xd3];
        bytes.extend(xmp_segment(&expected));
        for (steps, end) in [(0, 2), (5, 10)] {
            let mut reader = CountedReader::new(bytes.clone());
            assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, steps).unwrap(), None);
            assert_eq!((reader.bytes_read, reader.cursor.position()), (end, end as u64));
        }
        let mut reader = CountedReader::new(bytes);
        assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, 6).unwrap(), Some(expected));
    }

    #[test]
    fn rejects_invalid_headers_and_segment_lengths() {
        for bytes in [
            vec![],
            vec![0xff],
            b"\x89PNG\r\n\x1a\n".to_vec(),
            vec![0xff, 0xd8, 0, 0xe1, 0, 2],
            vec![0xff, 0xd8, 0xff, 0xe1, 0],
            vec![0xff, 0xd8, 0xff, 0xe1, 0, 0],
            vec![0xff, 0xd8, 0xff, 0xe1, 0, 1],
            vec![0xff, 0xd8, 0xff, 0xe1, 0, 3],
        ] {
            let len = bytes.len();
            let mut reader = CountedReader::new(bytes);
            assert_eq!(read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS).unwrap(), None);
            assert!(reader.bytes_read <= len);
        }
    }

    #[test]
    fn propagates_read_and_seek_failures() {
        for at in [0, 6] {
            let mut reader = CountedReader::new(jpeg(&packet(4)));
            reader.read_error_at = Some(at);
            let err = read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Other, "a failed read is an error, not \"no XMP\": {err}");
            assert_eq!(reader.bytes_read as u64, at);
        }
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend(segment(0xe0, &[1]));
        bytes.extend(xmp_segment(&packet(4)));
        let mut reader = CountedReader::new(bytes);
        reader.seek_error = true;
        let err = read_jpeg_xmp(&mut reader, JPEG_XMP_HEADER_SPAN, JPEG_XMP_HEADER_STEPS).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other, "a failed seek is an error, not \"no XMP\": {err}");
        assert_eq!((reader.bytes_read, reader.seeks), (6, 1));
    }

    #[test]
    fn handles_short_reads_without_bypassing_span_limit() {
        let expected = packet(2);
        let bytes = jpeg(&expected);
        let end = bytes.len();
        let mut exact = CountedReader::new(bytes.clone());
        exact.chunk = 1;
        assert_eq!(read_jpeg_xmp(&mut exact, end as u64, JPEG_XMP_HEADER_STEPS).unwrap(), Some(expected));
        assert_eq!(exact.bytes_read, end);
        for (span, read) in [(0, 0), (1, 1), (end - 1, 6)] {
            let mut reader = CountedReader::new(bytes.clone());
            reader.chunk = 1;
            assert_eq!(read_jpeg_xmp(&mut reader, span as u64, JPEG_XMP_HEADER_STEPS).unwrap(), None);
            assert_eq!(reader.bytes_read, read);
            assert!(reader.cursor.position() <= span as u64);
        }
    }
}
