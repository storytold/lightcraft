//! XMP sidecars: `<stem>.xmp` (default) or `<file>.xmp` next to the original.
//!
//! **Write** ([`Session::save_sidecar`], `photo.saveMetadataToFile`, or automatically after every
//! change when [`XmpPrefs::auto_write`] is on): rating, colour label, title, caption, copyright,
//! creator, keywords, capture time and GPS in the standard namespaces, plus our complete develop
//! settings (`lc:settings`, JSON), the pick/reject flag (`lc:flag`) and location (`lc:location`), and, as the
//! metadata policy allows, the film notes (`lc:filmStock`, `lc:filmCamera` and `lc:filmLens`).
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
//! a rendered file's are already in its pixels and are dropped.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lightcraft_catalog::{ColorLabel, Flag, MediaKind, Op, Photo, PhotoId, Source};
use lightcraft_develop::DevelopSettings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{EngineError, Result, Session};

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
    SidecarLookup { naming, owns_stem: stems.owns(original), region_frame: Default::default() }.find(original)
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
    /// The photo file's own orientation, read from the file for a photo whose catalog doesn't know it yet (one
    /// catalogued before it was kept; see [`Session::read_sidecar_op`]): [`merge_into`] keeps it.
    pub file_orientation: Option<lightcraft_meta::Orientation>,
    /// Capture time (ISO 8601) from `exif:DateTimeOriginal`, `photoshop:DateCreated` or
    /// `xmp:CreateDate` (first found). Used only when the file itself has no capture time.
    pub captured: Option<String>,
    pub develop: Option<DevelopPatch>,
    /// Actionable diagnostics for foreign develop settings that were not fully carried over.
    /// These are surfaced in the photo import report and never persisted in the catalog.
    pub warnings: Vec<crate::import::ImportWarning>,
    /// The profile the packet names (`crs:Look`, as [`crate::profile_refs::look_ref`] reads it), which [`merge_into`]
    /// resolves in the library ([`resolved_develop`]).
    pub look: Option<Value>,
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
        location: lc("location").or_else(|| m.sublocation.clone()),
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
        // (only what the regions need: a packet that says nothing else still says nothing)
        orientation: m.orientation.filter(|_| stored_regions || hint.flatten().is_some()),
        captured: m.capture_time.map(|d| d.to_iso()),
        look: crate::profile_refs::look_ref(&d.properties),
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
        Some(s) => Some(DevelopPatch::Full(Box::new(s))),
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
            let upright = crate::crs::has_saved_upright_transform(&d.properties);
            if upright {
                let mode = d
                    .properties
                    .get("crs:PerspectiveUpright")
                    .and_then(|values| values.first())
                    .map(String::as_str)
                    .map(|mode| match mode {
                        "0" => crate::import::ImportUprightMode::Off,
                        "1" => crate::import::ImportUprightMode::Auto,
                        "2" => crate::import::ImportUprightMode::Level,
                        "3" => crate::import::ImportUprightMode::Vertical,
                        "4" => crate::import::ImportUprightMode::Full,
                        "5" => crate::import::ImportUprightMode::Guided,
                        _ => crate::import::ImportUprightMode::Unknown,
                    })
                    .unwrap_or(crate::import::ImportUprightMode::Unknown);
                out.warnings.push(crate::import::ImportWarning {
                    path: String::new(),
                    code: crate::import::ImportWarningCode::UprightGeometry,
                    profile: None,
                    mode: Some(mode),
                    fields: Vec::new(),
                });
            }
            let other: Vec<&str> = unmapped
                .iter()
                .map(String::as_str)
                .filter(|name| {
                    *name != "CameraProfile"
                        && !name.starts_with("UprightTransform_")
                        && !matches!(*name, "UprightTransformCount" | "UprightCenterNormX" | "UprightCenterNormY" | "UprightVersion")
                })
                .collect();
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
            Some(DevelopPatch::Partial(partial))
        }
        None => None,
    };
    Ok(out)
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
    if sc.file_orientation.is_some() {
        m.file_orientation = sc.file_orientation;
    }
    if let Some(r) = &sc.regions {
        // the detector's unnamed boxes are never written to the file (`file_regions`): reading it keeps them
        let detected: Vec<lightcraft_meta::Region> =
            m.regions.iter().filter(|r| r.name.as_deref().is_none_or(|n| n.trim().is_empty()) && is_detected(r)).cloned().collect();
        m.regions = upright(r.clone(), sc, (p.width, p.height));
        // …except one on a face the file has a box for (named in another library, say): the file's box stands for it
        let overlaps = |a: &lightcraft_meta::Rect, b: &lightcraft_meta::Rect| overlap(a, b) >= SAME_PLACE;
        let kept: Vec<lightcraft_meta::Region> = detected
            .into_iter()
            .filter(|d| !m.regions.iter().any(|f| f.kind == lightcraft_meta::RegionKind::Face && overlaps(&d.rect, &f.rect)))
            .collect();
        m.regions.extend(kept);
    }
    let merged = merge_develop(p, sc, luts, now);
    // the profile the photo has once another app's sidecar (no develop settings of ours) is read: its first save
    // beside that sidecar's profile reference keeps the reference while the photo still has it ([`ProfileAtSave`])
    p.sidecar_read_profile = (!matches!(sc.develop, Some(DevelopPatch::Full(_)))).then(|| p.develop.profile.id.clone());
    merged
}

/// `regions`, read from the packet `sc` of a photo of upright size `width` × `height`, on the upright photo.
fn upright(mut regions: Vec<lightcraft_meta::Region>, sc: &SidecarData, (width, height): (u32, u32)) -> Vec<lightcraft_meta::Region> {
    if let Some(o) = sc.orientation {
        let stored = if o.swaps_axes() { (height, width) } else { (width, height) };
        let frame = if sc.stored_regions { lightcraft_meta::RegionFrame::Stored } else { lightcraft_meta::RegionFrame::Detect };
        lightcraft_meta::upright_regions(&mut regions, frame, sc.regions_drawn_on, o, Some(stored));
    }
    regions
}

/// Two boxes are on the same face when their [`overlap`] is at least this: what they share is at least half of what
/// either covers.
const SAME_PLACE: f64 = 0.5;

/// The intersection over union of two boxes, 0 to 1.
fn overlap(a: &lightcraft_meta::Rect, b: &lightcraft_meta::Rect) -> f64 {
    let common = a.intersect(b).area();
    let all = a.area() + b.area() - common;
    if all > 0.0 { common / all } else { 0.0 }
}

/// The develop half of [`merge_into`].
fn merge_develop(p: &mut Photo, sc: &SidecarData, luts: &[crate::cmd::lut_profiles::LutProfile], now: &str) -> Merged {
    let mut develop = match resolved_develop(sc, luts).as_ref() {
        Some(DevelopPatch::Full(s)) => (**s).clone(),
        Some(DevelopPatch::Partial(v)) => {
            let mut v = v.clone();
            if p.width > 0 && p.height > 0 {
                crate::crs_masks::refit_radials(&mut v, crate::crs_masks::DEFAULT_ASPECT, p.width as f64 / p.height as f64);
            }
            lightcraft_develop::apply_partial(&p.develop, &v, 1.0)
        }
        None => return Merged::default(),
    };
    // a profile made for another camera than the photo's stays off it
    let kept_own_profile = crate::presets::fit_profile(luts, crate::presets::photo_camera(&p.meta), &p.develop.profile, &mut develop);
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
    /// Whether the develop settings it carries state a white balance of their own: complete settings, or a partial that
    /// names numbers or a mode other than Auto. These are this photo's, whatever a preset brought before. A partial
    /// that names Auto alone (what a `crs:` Auto becomes) carries no numbers: Auto is then to be worked out.
    pub(crate) fn names_wb(&self) -> bool {
        match &self.develop {
            Some(DevelopPatch::Full(_)) => true,
            Some(DevelopPatch::Partial(v)) => v
                .get("wb")
                .and_then(Value::as_object)
                .is_some_and(|w| ["temp", "tint", "scale"].iter().any(|k| w.contains_key(*k)) || w.get("mode").is_some_and(|m| m != "auto")),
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

    /// Overlay fields supplied by `other` onto `self`: any field present in `other`
    /// replaces the one in `self`.
    pub fn override_with(&mut self, other: SidecarData) {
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
            self.warnings = other.warnings;
        } else {
            self.warnings.extend(other.warnings);
        }
    }

    /// Take the orientation of the photo file at `original` (LightCraft shows the photo turned by it, and the packet
    /// may not repeat it) when the regions need it: they were drawn on a stated size ([`SidecarData::regions_drawn_on`])
    /// or are read as drawn on the photo as stored ([`SidecarData::stored_regions`]). Only then is the file read
    /// ([`file_orientation_in`]).
    pub fn with_file_orientation(self, original: &str) -> Self {
        self.with_orientation_known(None, original)
    }

    /// [`SidecarData::with_file_orientation`], taking the orientation the catalog keeps for the photo
    /// (`Meta::file_orientation`, the import's) when it says how the photo was turned, so the file isn't read for it.
    pub fn with_orientation_known(self, known: Option<lightcraft_meta::Orientation>, original: &str) -> Self {
        self.with_orientation_read(known, original, None)
    }

    /// [`SidecarData::with_orientation_known`], from the file's `bytes` when they were read already: another read could
    /// find another file there, whose orientation isn't the one of the packet's.
    fn with_orientation_read(self, known: Option<lightcraft_meta::Orientation>, original: &str, bytes: Option<&[u8]>) -> Self {
        if self.regions_drawn_on.is_none() && !self.stored_regions {
            return self;
        }
        if known.is_some_and(|o| o != lightcraft_meta::Orientation::Normal) {
            return SidecarData { orientation: known, ..self };
        }
        // Read as drawn on the photo as stored, the boxes turn only by an orientation the photo is shown by: the
        // file's Exif (a raw's decoder), not one only an XMP packet states, and normal when it states none.
        let stated = bytes.map_or_else(|| file_orientation_in(original, false), |b| orientation_in(b, false));
        if self.stored_regions {
            return SidecarData { orientation: stated, ..self };
        }
        // (as the import: what its size was turned by, else what its metadata states)
        let upright_by = || bytes.map_or_else(|| upright_orientation(original, crate::read_file::MAX_MEDIA_BYTES), crate::files::orientations);
        let other = || bytes.map_or_else(|| file_orientation(original), |b| orientation_in(b, true));
        let kept = || known.or_else(|| upright_by().kept).or_else(other);
        SidecarData { orientation: regions_orientation(None, stated, kept).or(self.orientation), ..self }
    }
}

/// The orientation face boxes drawn on a stated size are read by, the same on import, by Read Metadata from File and by
/// Synchronize Folder: the one the photo's size was made upright by (`upright_by`) when that is a turn, else the one the
/// file's Exif states (a HEIF's header says "normal" whatever its Exif says, its decoder having turned the pixels), else
/// `other`.
pub(crate) fn regions_orientation(
    upright_by: Option<lightcraft_meta::Orientation>,
    stated: Option<lightcraft_meta::Orientation>,
    other: impl FnOnce() -> Option<lightcraft_meta::Orientation>,
) -> Option<lightcraft_meta::Orientation> {
    upright_by.filter(|o| *o != lightcraft_meta::Orientation::Normal).or(stated).or_else(other)
}

/// The orientations of the photo file at `path` by the import's rules ([`crate::files::orientations_of_file`]): a raw
/// is read whole, up to `max` bytes (none past that, and then none are known); another image only where its
/// orientation is. Nothing but its orientation is worked out.
/// For a photo whose [`lightcraft_catalog::Meta::file_orientation`] isn't known.
fn upright_orientation(path: &str, max: u64) -> crate::files::Orientations {
    crate::files::orientations_of_file(path, max)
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
            crate::read_file::read_open(file, crate::read_file::MAX_MEDIA_BYTES).ok()?
        };
        return orientation_in(&bytes, xmp);
    }
    if (head.len() as u64) < ORIENTATION_SPAN {
        return orientation_in(&head, xmp);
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

/// [`file_orientation_in`] of a whole file's bytes.
fn orientation_in(bytes: &[u8], xmp: bool) -> Option<lightcraft_meta::Orientation> {
    if lightcraft_raw::probe(bytes).is_some()
        && let Ok(raw) = lightcraft_raw::probe_info(bytes)
    {
        return Some(raw.orientation);
    }
    // not a raw, or one unsupported / preview-only: what the import uses (`ProbeInfo::orientation` from meta)
    if xmp { lightcraft_meta::extract(bytes).orientation } else { lightcraft_meta::exif_orientation(bytes) }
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
    // the regions go into the photo's own sidecar only: an export's packet describes the picture as exported, which a
    // crop or a resize leaves the boxes no longer fit
    // the file's own orientation, as the catalog keeps it, decides how the boxes are written (`with_regions`); this never
    // reads the photo file (for a raw that would be the whole file). A save reads it only for a photo catalogued before
    // the orientation was kept ([`with_writing_orientation`])
    with_regions(packet_without_regions(p, cat), p, p.meta.file_orientation)
}

/// [`sidecar_packet`] without the photo's face regions and names.
fn packet_without_regions(p: &Photo, cat: &lightcraft_catalog::Catalog) -> String {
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
    let settings = serde_json::to_string(&*p.develop).unwrap_or_default();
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
    lightcraft_meta::write_xmp_lc(&meta, &lc)
}

/// The regions a sidecar carries: every region of the photo except the unnamed faces LightCraft's own detector
/// found (its bookkeeping, marked `Detected by …`), which are not worth a file write until someone names them.
fn file_regions(p: &Photo) -> Vec<&lightcraft_meta::Region> {
    p.meta.regions.iter().filter(|r| is_written(r)).collect()
}

/// Whether a sidecar carries `r` ([`file_regions`]).
fn is_written(r: &lightcraft_meta::Region) -> bool {
    let named = r.name.as_deref().is_some_and(|n| !n.trim().is_empty());
    (named || !is_detected(r)) && writable_rect(r.rect).is_some()
}

/// One of the detector's boxes (`Detected by …`; see [`crate::cmd::face_detect::MARK`]).
fn is_detected(r: &lightcraft_meta::Region) -> bool {
    r.description.as_deref().is_some_and(|d| d.starts_with(crate::cmd::face_detect::MARK))
}

/// A box as it is written: each coordinate clipped to the photo (an infinite one becomes its edge), kept only if it
/// still has an area as written. One with none left (empty, entirely off the photo, narrower than the six decimals
/// it is written with, a coordinate that isn't a number) is never written, nor is its name, and a photo with only such
/// boxes has none to write.
fn writable_rect(r: lightcraft_meta::Rect) -> Option<(f64, f64, f64, f64)> {
    let (x0, y0) = (r.x0.clamp(0.0, 1.0), r.y0.clamp(0.0, 1.0));
    let (x1, y1) = (r.x1.clamp(0.0, 1.0), r.y1.clamp(0.0, 1.0));
    // (`clamp` keeps NaN, which fails these comparisons)
    (x1 - x0 >= SMALLEST_WRITTEN && y1 - y0 >= SMALLEST_WRITTEN).then_some((x0, y0, x1, y1))
}

/// The smallest width or height a box is written with: `stArea:w`/`h` have six decimals, and a smaller size would be
/// written as 0, which a reader drops.
const SMALLEST_WRITTEN: f64 = 1e-6;

/// The packets a save of a photo's sidecar chooses from ([`fit_to_old`]).
#[derive(Clone)]
struct Fresh {
    /// The photo's packet ([`sidecar_packet`]).
    packet: String,
    /// The same with its face boxes on the upright photo, when `packet` has them in the frame the file is stored in
    /// with no rotation (Exif 5, 7): only the list's `AppliedToDimensions` tells that frame, so a save that has to
    /// leave the size out, or keeps an entry whose `mwg-rs:Rotation` makes readers ignore the size, writes this one.
    upright: Option<String>,
    /// `packet` leaves the photo's face boxes and names out because the frame to write them in can't be told: the
    /// file's region list and `Iptc4xmpExt:PersonInImage` stay as they are.
    keep_faces: bool,
    /// What the file's entries hold besides what LightCraft writes ([`other_fields`]), for each region of `packet`, in
    /// order (nothing for one the file doesn't have).
    others: Vec<String>,
}

impl Fresh {
    /// Each packet with `look` as its profile reference ([`with_look`]).
    fn with_look(self, look: Option<&Value>) -> Self {
        Fresh { packet: with_look(self.packet, look), upright: self.upright.map(|u| with_look(u, look)), ..self }
    }
}

impl From<String> for Fresh {
    fn from(packet: String) -> Self {
        Fresh { packet, upright: None, keep_faces: false, others: Vec::new() }
    }
}

/// [`Fresh`] for a save of `p`'s sidecar.
fn sidecar_packets(p: &Photo, cat: &lightcraft_catalog::Catalog) -> Fresh {
    let upright = unrotated_stored_frame(p, p.meta.file_orientation)
        .then(|| with_regions(packet_without_regions(p, cat), p, None))
        .filter(|_| !file_regions(p).is_empty());
    Fresh { packet: sidecar_packet(p, cat), upright, keep_faces: false, others: Vec::new() }
}

/// `p` with the orientation its face boxes are written by ([`with_regions`]): the catalog's
/// ([`lightcraft_catalog::Meta::file_orientation`]), else, for a photo catalogued before it was kept that has boxes to
/// write, its file's at `original`, as Read Metadata from File reads them back (the import's rule: a raw is read whole,
/// within the media limit; another image only where its orientation is). `None` when it has boxes to write and the
/// orientation can't be told: an upright box would land elsewhere in an application that places boxes on the photo as
/// stored, so none is written.
pub(crate) fn with_writing_orientation<'a>(p: &'a Photo, original: &str) -> Option<std::borrow::Cow<'a, Photo>> {
    if p.meta.file_orientation.is_some() || file_regions(p).is_empty() {
        return Some(std::borrow::Cow::Borrowed(p));
    }
    let probe = upright_orientation(original, crate::read_file::MAX_MEDIA_BYTES);
    let o = probe.kept.or(probe.read_by)?;
    let mut q = p.clone();
    q.meta.file_orientation = Some(o);
    Some(std::borrow::Cow::Owned(q))
}

/// A region's name, lower-cased, `None` for one without.
fn name_key(r: &lightcraft_meta::Region) -> Option<String> {
    r.name.as_deref().map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty())
}

/// For each region of `file`, the one of `known` that is the same face (or pet…): of its kind and on the same place
/// ([`SAME_PLACE`]), else, among those left over, of its kind and with its name (a box moved). Each is used once.
fn paired(file: &[lightcraft_meta::Region], known: &[lightcraft_meta::Region]) -> Vec<Option<usize>> {
    paired_beyond(vec![None; file.len()], file, known, |_| true)
}

/// [`paired`], with the pairs in `pairs` (one for each region of `file`) known already, and a name alone pairing only
/// the regions of `known` that `by_name` takes.
fn paired_beyond(
    mut pairs: Vec<Option<usize>>,
    file: &[lightcraft_meta::Region],
    known: &[lightcraft_meta::Region],
    by_name: impl Fn(&lightcraft_meta::Region) -> bool,
) -> Vec<Option<usize>> {
    let mut free = vec![true; known.len()];
    for pair in &mut pairs {
        *pair = pair.filter(|j| free.get_mut(*j).is_some_and(std::mem::take));
    }
    for by_place in [true, false] {
        for (f, pair) in file.iter().zip(&mut pairs).filter(|(_, pair)| pair.is_none()) {
            let candidates = known.iter().enumerate().filter(|(j, k)| k.kind == f.kind && free.get(*j) == Some(&true));
            *pair = if by_place {
                candidates
                    .map(|(j, k)| (j, overlap(&f.rect, &k.rect)))
                    .filter(|(_, o)| *o >= SAME_PLACE)
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(j, _)| j)
            } else {
                let name = name_key(f);
                candidates.filter(|(_, k)| name.is_some() && name_key(k) == name && by_name(k)).map(|(j, _)| j).next()
            };
            if let Some(slot) = pair.and_then(|j| free.get_mut(j)) {
                *slot = false;
            }
        }
    }
    pairs
}

/// The regions a save writes for `p` over a sidecar that has `file` (on the upright photo): the photo's, with what
/// another application did to the file's list since LightCraft last read or wrote it. What was done here is told by
/// the regions the photo had before ([`lightcraft_catalog::Meta::regions_before_edit`]):
/// - a region only the file has was added there, and is kept, unless the photo had it before: then it was removed here;
/// - one only the photo has was removed there, and stays out, when the file is known to have had it
///   ([`lightcraft_catalog::Meta::regions_in_sidecar`]) and it wasn't edited here since;
/// - one that differs is the file's when it wasn't edited here, and the photo's when it was. A name is never given up
///   for a missing one, except one that was cleared here.
///
/// A box of the file's that only has the name of one removed, renamed or moved here can be another face, put there by
/// the other application, so it is kept: both are written. A name alone tells a box only of a face nothing was done to
/// here (then the other application moved it).
///
/// A region moved here is the file's still, wherever it went ([`lightcraft_catalog::Meta::regions_moved`]). Each is
/// returned with the index of the one in `file` it is, `None` for one the file doesn't have.
fn regions_to_write(p: &Photo, file: &[lightcraft_meta::Region]) -> Vec<(lightcraft_meta::Region, Option<usize>)> {
    let own: Vec<lightcraft_meta::Region> = file_regions(p).into_iter().cloned().collect();
    let before = p.meta.regions_before_edit.as_deref();
    // (one moved onto the place another left can be equal to that one as it was)
    let moved_to = |r: &lightcraft_meta::Region| p.meta.regions_moved.iter().any(|(_, to)| *to == r.rect);
    let edited = |r: &lightcraft_meta::Region| before.is_some_and(|b| !b.contains(r)) || moved_to(r);
    let was = paired_beyond(vec![None; file.len()], file, before.unwrap_or_default(), |_| false);
    let was: Vec<_> = was.into_iter().map(|j| j.and_then(|j| before.and_then(|b| b.get(j)))).collect();
    let moved = |was: &lightcraft_meta::Region| {
        let (_, to) = p.meta.regions_moved.iter().find(|(from, _)| *from == was.rect)?;
        own.iter().position(|r| r.rect == *to && r.kind == was.kind)
    };
    let now = paired_beyond(was.iter().map(|w| w.and_then(moved)).collect(), file, &own, |r| !edited(r));
    let mut out: Vec<_> = own.iter().map(|r| (r.clone(), None)).collect();
    let mut added = Vec::new();
    for (i, ((f, now), was)) in file.iter().zip(&now).zip(was).enumerate() {
        let Some((ours, (slot, in_file))) = now.and_then(|j| own.get(j).zip(out.get_mut(j))) else {
            if was.is_none() {
                added.push((f.clone(), Some(i)));
            }
            continue;
        };
        *in_file = Some(i);
        if edited(ours) {
            if name_key(ours).is_none() && was.is_none_or(|w| name_key(w).is_none()) {
                slot.name.clone_from(&f.name);
            }
        } else if name_key(f).is_some() || name_key(ours).is_none() {
            *slot = f.clone();
        }
    }
    let removed_there = |i: usize, r: &lightcraft_meta::Region| p.meta.regions_in_sidecar && !now.contains(&Some(i)) && !edited(r);
    let kept = out.into_iter().zip(&own).enumerate().filter(|(i, (_, ours))| !removed_there(*i, ours)).map(|(_, (r, _))| r);
    kept.chain(added).collect()
}

impl SidecarData {
    /// What Synchronize Folder takes from `p`'s sidecar. With `auto_write` (changes are written to sidecars automatically),
    /// not its regions while `p`'s have changes made here that no save has written: such a save failed, and the library is
    /// ahead. [`lightcraft_catalog::Meta::regions_before_edit`] tells it, kept with the library, so also after it was
    /// closed. The next save puts both together ([`regions_to_write`]). Without `auto_write`, unsaved changes are the
    /// person's to give up, as with the other metadata.
    pub(crate) fn beside_unsaved_regions(self, p: &Photo, auto_write: bool) -> Self {
        let unsaved = |before: &[lightcraft_meta::Region]| !before.iter().eq(file_regions(p));
        if auto_write && p.meta.regions_before_edit.as_deref().is_some_and(unsaved) {
            SidecarData { regions: None, regions_drawn_on: None, stored_regions: false, ..self }
        } else {
            self
        }
    }
}

/// The photos whose regions `op` ([`Session::sidecar_op`]) took from a sidecar, or that had none to settle.
fn regions_read(op: &Op, ids: &mut Vec<PhotoId>) {
    match op {
        Op::Batch { ops } => ops.iter().for_each(|op| regions_read(op, ids)),
        Op::SetMeta { id, meta } if meta.regions_in_sidecar && meta.regions_before_edit.is_none() => ids.push(*id),
        _ => {}
    }
}

/// What a sidecar says of regions, read for a save over it ([`Session::regions_in`]).
struct InFile {
    /// Its regions, on the upright photo as a read would take them.
    regions: Vec<lightcraft_meta::Region>,
    /// [`other_fields`] of each.
    others: Option<Vec<String>>,
    /// The names in its `Iptc4xmpExt:PersonInImage`.
    people: Vec<String>,
}

/// The regions a photo has moved since [`lightcraft_catalog::Meta::regions_before_edit`] (`before`), once an op made it
/// `now`: those it `was` keeping, and the one the op moved ([`lightcraft_catalog::Meta::regions_moved`]).
fn moved_regions(was: &Photo, now: &Photo, before: Option<&[lightcraft_meta::Region]>) -> Vec<(lightcraft_meta::Rect, lightcraft_meta::Rect)> {
    let mut moves = was.meta.regions_moved.clone();
    let (a, b) = (&was.meta.regions, &now.meta.regions);
    // the photo's file was turned, and every box with it (or that undone or redone): the sidecar has them where they were
    let same_but_place = |(a, b): (&lightcraft_meta::Region, &lightcraft_meta::Region)| (&a.kind, &a.name) == (&b.kind, &b.name);
    if was.meta.file_orientation != now.meta.file_orientation && a.len() == b.len() && a.iter().zip(b).all(same_but_place) {
        moves.retain(|(_, at)| !a.iter().any(|r| r.rect == *at));
        for (from, to) in a.iter().zip(b) {
            let first = was.meta.regions_moved.iter().find(|(_, at)| *at == from.rect).map(|(first, _)| *first);
            let unmoved = || before.is_some_and(|b| b.iter().any(|r| r.rect == from.rect)).then_some(from.rect);
            if let Some(first) = first.or_else(unmoved).filter(|first| *first != to.rect) {
                moves.push((first, to.rect));
            }
        }
        return moves;
    }
    let mut changed = a.iter().zip(b).filter(|(a, b)| a != b);
    // one region of the list with another box, the others as they were: a move, or its undo or redo
    if a.len() == b.len()
        && let (Some((from, to)), None) = (changed.next(), changed.next())
        && from.kind == to.kind
        && from.rect != to.rect
    {
        if let Some((_, at)) = moves.iter_mut().find(|(_, at)| *at == from.rect) {
            *at = to.rect;
        } else if before.is_some_and(|b| b.iter().any(|r| r.rect == from.rect)) && !moves.iter().any(|(old, _)| *old == from.rect) {
            moves.push((from.rect, to.rect));
        }
        moves.retain(|(old, at)| old != at);
    }
    moves
}

/// Whether `a` and `b` are the same regions as a sidecar carries them (its boxes have six decimals), in any order.
fn same_regions(a: &[lightcraft_meta::Region], b: &[lightcraft_meta::Region]) -> bool {
    let near = |x: f64, y: f64| (x - y).abs() < 1e-5;
    let same = |a: &lightcraft_meta::Region, b: &lightcraft_meta::Region| {
        let (r, s) = (a.rect, b.rect);
        let name = |r: &lightcraft_meta::Region| r.name.as_deref().and_then(written_name);
        name(a) == name(b) && near(r.x0, s.x0) && near(r.y0, s.y0) && near(r.x1, s.x1) && near(r.y1, s.y1)
    };
    a.len() == b.len() && a.iter().zip(paired(a, b)).all(|(r, j)| j.and_then(|j| b.get(j)).is_some_and(|s| same(r, s)))
}

/// Why a save left the sidecar's faces as they were ([`SidecarSaved::faces_left`]).
const ORIENTATION_UNREAD: &str =
    "the file's orientation can't be read, so its face regions and names were not written; the sidecar's are left as they are";
const LIST_KEPT: &str = "the sidecar's face regions can't be combined with the photo's, so the photo's face regions and names were not written; the sidecar's are left as they are";

/// [`Fresh`] for a save of `p`'s sidecar next to its file at `original` ([`with_writing_orientation`]).
fn packets_for_save(p: &Photo, cat: &lightcraft_catalog::Catalog, original: &str) -> Fresh {
    match with_writing_orientation(p, original) {
        Some(q) => sidecar_packets(&q, cat),
        None => {
            log::warn!("{original}: its orientation can't be read, so its face regions were not written; the sidecar's are left as they are");
            Fresh { packet: packet_without_regions(p, cat), upright: None, keep_faces: true, others: Vec::new() }
        }
    }
}

/// Whether `p`'s boxes are written in the frame its file is stored in with no rotation: a quarter turn and a mirror
/// (Exif 5, 7) on a photo that isn't square, which the reader tells from an upright packet by the list's size only.
fn unrotated_stored_frame(p: &Photo, orientation: Option<lightcraft_meta::Orientation>) -> bool {
    matches!(orientation, Some(lightcraft_meta::Orientation::Transpose | lightcraft_meta::Orientation::Transverse))
        && p.width > 0
        && p.height > 0
        && p.width != p.height
}

/// The people named on the photo's faces that are written ([`file_regions`]), as written ([`written_name`]), each
/// once (case-insensitive), in region order.
fn face_names(p: &Photo) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for r in file_regions(p).into_iter().filter(|r| r.kind == lightcraft_meta::RegionKind::Face) {
        let Some(n) = r.name.as_deref().and_then(written_name) else { continue };
        if !names.iter().any(|m| m.to_lowercase() == n.to_lowercase()) {
            names.push(n);
        }
    }
    names
}

/// A region's name as the sidecar carries it: without the characters XML 1.0 can't ([`xml_char`]), trimmed; `None`
/// when nothing is left.
fn written_name(n: &str) -> Option<String> {
    let n: String = n.chars().filter(|c| xml_char(*c)).collect();
    let n = n.trim();
    (!n.is_empty()).then(|| n.to_string())
}

/// Whether XML 1.0 can carry `c` in an element's content.
fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || !((c as u32) < 0x20 || c == '\u{fffe}' || c == '\u{ffff}')
}

/// Text for an XML element's content; the characters XML 1.0 can't carry are dropped ([`xml_char`]).
fn xml_text(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars().filter(|c| xml_char(*c)) {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            c => o.push(c),
        }
    }
    o
}

/// `packet` with the photo's regions (`mwg-rs:Regions`, MWG Region Guidelines 2.0) and the names on its faces
/// (`Iptc4xmpExt:PersonInImage`) added to its description. Nothing is added for a photo without regions.
///
/// `AppliedToDimensions` is the photo's upright size (its `width` × `height`). The boxes are written the way
/// Lightroom Classic writes them, which [`lightcraft_meta::parse_xmp`] turns back upright: for a file whose Exif
/// orientation is 3, 6 or 8 (`orientation`), in the frame of the photo as stored, with that turn as `mwg-rs:Rotation`
/// (π, −π/2, +π/2), as the MWG guidelines place regions on the stored image. A photo turned a quarter and mirrored
/// (5, 7) and not square is written in the stored frame too, with the stored size as `AppliedToDimensions` and no
/// rotation (MWG has no way to say "mirrored"): the reader tells it from an upright packet by that size and turns
/// it back with the file's orientation (#2674). One mirrored without a turn (2, 4), or a square one, looks the
/// same either way, so it is written on the upright photo, as the reader takes it; MWG readers that apply the
/// mirror place those boxes mirrored. Boxes on the upright photo are written with a rotation of 0, so they are read as
/// upright under either [`lightcraft_meta::RegionFrame`].
fn with_regions(packet: String, p: &Photo, orientation: Option<lightcraft_meta::Orientation>) -> String {
    let regions = file_regions(p);
    if regions.is_empty() {
        return packet;
    }
    let mut x = String::from("   <mwg-rs:Regions rdf:parseType=\"Resource\">\n");
    // a photo turned a quarter and mirrored (Exif 5, 7) and not square: in the frame of the photo as stored, with the
    // stored size, which the reader tells from the upright size and turns back (#2674)
    let mirrored_turn = unrotated_stored_frame(p, orientation);
    let (dw, dh) = if mirrored_turn { (p.height, p.width) } else { (p.width, p.height) };
    if dw > 0 && dh > 0 {
        x.push_str(&format!(
            "    <mwg-rs:AppliedToDimensions rdf:parseType=\"Resource\">\n     <stDim:w>{dw}</stDim:w>\n     <stDim:h>{dh}</stDim:h>\n     <stDim:unit>pixel</stDim:unit>\n    </mwg-rs:AppliedToDimensions>\n"
        ));
    }
    x.push_str("    <mwg-rs:RegionList>\n     <rdf:Bag>\n");
    for r in &regions {
        let Some((x0, y0, x1, y1)) = writable_rect(r.rect) else {
            continue;
        };
        x.push_str("      <rdf:li rdf:parseType=\"Resource\">\n");
        // stArea:x/y are the box's centre (MWG Region Guidelines §Area); (ux, uy, uw, uh) on the upright photo
        let (ux, uy, uw, uh) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, x1 - x0, y1 - y0);
        let (cx, cy, w, h, rotation) = match orientation {
            Some(lightcraft_meta::Orientation::Rotate90) => (uy, 1.0 - ux, uh, uw, Some("-1.57080")),
            Some(lightcraft_meta::Orientation::Rotate270) => (1.0 - uy, ux, uh, uw, Some("1.57080")),
            Some(lightcraft_meta::Orientation::Rotate180) => (1.0 - ux, 1.0 - uy, uw, uh, Some("3.14159")),
            // the stored frame is the upright one mirrored across a diagonal: 5 across the main one, 7 the other
            Some(lightcraft_meta::Orientation::Transpose) if mirrored_turn => (uy, ux, uh, uw, None),
            Some(lightcraft_meta::Orientation::Transverse) if mirrored_turn => (1.0 - uy, 1.0 - ux, uh, uw, None),
            // on the upright photo, and said to be: with no rotation stated, a library that reads such boxes as drawn on
            // the photo as stored ([`XmpPrefs::region_frame`]) would turn or mirror them
            _ => (ux, uy, uw, uh, Some("0.00000")),
        };
        x.push_str(&format!(
            "       <mwg-rs:Area rdf:parseType=\"Resource\">\n        <stArea:x>{cx:.6}</stArea:x>\n        <stArea:y>{cy:.6}</stArea:y>\n        <stArea:w>{w:.6}</stArea:w>\n        <stArea:h>{h:.6}</stArea:h>\n        <stArea:unit>normalized</stArea:unit>\n       </mwg-rs:Area>\n"
        ));
        if let Some(r) = rotation {
            x.push_str(&format!("       <mwg-rs:Rotation>{r}</mwg-rs:Rotation>\n"));
        }
        let kind = match &r.kind {
            lightcraft_meta::RegionKind::Face => "Face",
            lightcraft_meta::RegionKind::Pet => "Pet",
            lightcraft_meta::RegionKind::Focus => "Focus",
            lightcraft_meta::RegionKind::BarCode => "BarCode",
            lightcraft_meta::RegionKind::Other(t) => t.as_str(),
        };
        if !kind.trim().is_empty() {
            x.push_str(&format!("       <mwg-rs:Type>{}</mwg-rs:Type>\n", xml_text(kind)));
        }
        if let Some(n) = r.name.as_deref().and_then(written_name) {
            x.push_str(&format!("       <mwg-rs:Name>{}</mwg-rs:Name>\n", xml_text(&n)));
        }
        if let Some(d) = r.description.as_deref().filter(|d| !d.trim().is_empty() && !d.starts_with(crate::cmd::face_detect::MARK)) {
            x.push_str(&format!("       <mwg-rs:Description>{}</mwg-rs:Description>\n", xml_text(d)));
        }
        x.push_str(REGION_ENTRY_CLOSE);
    }
    x.push_str("     </rdf:Bag>\n    </mwg-rs:RegionList>\n   </mwg-rs:Regions>\n");
    x.push_str(&people_block(&face_names(p)));
    into_description(packet, &x)
}

/// `xml` added to the packet's one description, just before it closes.
fn into_description(packet: String, xml: &str) -> String {
    match packet.rfind("  </rdf:Description>") {
        Some(at) => match (packet.get(..at), packet.get(at..)) {
            (Some(before), Some(after)) => format!("{before}{xml}{after}"),
            _ => packet,
        },
        None => packet,
    }
}

/// A region list that says the photo has none: a missing one says nothing, and a reader keeps the regions it knows.
const NO_REGIONS: &str =
    "   <mwg-rs:Regions rdf:parseType=\"Resource\">\n    <mwg-rs:RegionList>\n     <rdf:Bag/>\n    </mwg-rs:RegionList>\n   </mwg-rs:Regions>\n";

const PEOPLE_OPEN: &str = "   <Iptc4xmpExt:PersonInImage>\n";
const PEOPLE_CLOSE: &str = "   </Iptc4xmpExt:PersonInImage>\n";

/// `Iptc4xmpExt:PersonInImage` listing `names`, or nothing for none.
fn people_block(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let mut x = format!("{PEOPLE_OPEN}    <rdf:Bag>\n");
    for n in names {
        x.push_str(&format!("     <rdf:li>{}</rdf:li>\n", xml_text(n)));
    }
    x.push_str("    </rdf:Bag>\n");
    x.push_str(PEOPLE_CLOSE);
    x
}

/// `fresh` (packets from [`sidecar_packets`]) fitted to the sidecar it replaces, `old`, for the two properties whose
/// right value depends on what the file already says:
/// - `Iptc4xmpExt:PersonInImage`: the names on the photo's faces, plus the names in the file's list that are not the
///   name of a face region in the file (typed in another application). A name that belonged to one of the file's
///   faces goes with it, so clearing a face's name clears it from the list too.
/// - `mwg-rs:Regions`: when the packet has no regions but the file has regions LightCraft can read, they were removed
///   here (the save has put those another application added in the packet: [`regions_to_write`]), and an empty list says so: a missing list says
///   nothing to a reader, so another library that read them would keep them. The detector's unnamed boxes are never
///   written, so a photo left with only those counts as cleared too; reading the file back keeps them ([`merge_into`]).
///   A file with no list keeps none, unless the packet says the photo's were removed ([`Session::save_sidecar`]); one
///   with an empty list keeps it, and one with a list LightCraft reads nothing from keeps it as it is
///   ([`OWNED_IF_STATED`]). Entries of the file's list that LightCraft can't read (boxes in
///   pixels with no size, say) are kept whenever the list is written ([`unreadable_regions`]); if they can't be singled
///   out, the file's list is left as it is.
///
/// Returned with whether the file's region list was left as it is although the packet had one of its own to say.
fn fit_to_old(old: &str, fresh: Fresh) -> (String, bool) {
    let old = old.strip_prefix('\u{feff}').unwrap_or(old);
    // (a file that isn't XMP can't be merged either: `sidecar_contents` handles it)
    let Ok(data) = lightcraft_meta::parse_xmp(old) else {
        return (fresh.packet, fresh.keep_faces);
    };
    // the file's list as it is: kept whole when the file's region list is (below), so the two still name the same people
    let listed: Vec<String> = data
        .values
        .get("Iptc4xmpExt:PersonInImage")
        .map(|v| v.items().iter().filter_map(|i| i.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default();
    // the photo's faces can't be written: the file's stay as they are, and the names with them
    if fresh.keep_faces {
        return (into_description(fresh.packet, &people_block(&listed)), true);
    }
    // its regions; if they can't be read, every name in its list is kept as typed in elsewhere
    let regions = parse_sidecar(old, crate::crs::Target::Rendered).ok().and_then(|sc| sc.regions);
    let readable = regions.as_ref().map_or(0, Vec::len);
    let carried = unreadable_regions(old, &data, readable);
    // the list's size goes when kept pixel boxes had none (below), and says nothing when a kept entry has a rotation:
    // boxes only that size tells the frame of go upright
    let others = fresh.others;
    let fresh = match fresh.upright {
        Some(upright) if carried.as_ref().is_some_and(Carried::size_untold) => upright,
        _ => fresh.packet,
    };
    let fresh = with_other_fields(&fresh, &others);
    let lower = |s: &str| s.trim().to_lowercase();
    // only faces' names: a pet called Rex says nothing about a person called Rex typed in elsewhere
    let face_names: Vec<String> =
        regions.iter().flatten().filter(|r| r.kind == lightcraft_meta::RegionKind::Face).filter_map(|r| r.name.as_deref()).map(lower).collect();
    let typed: Vec<String> = listed.iter().filter(|t| !face_names.contains(&lower(t))).cloned().collect();
    // entries LightCraft can't read that it can't single out: the file's region list stays as it is, written or cleared
    let mut keep_old = carried.is_none();

    // the packet's own list, taken out
    let mut names: Vec<String> = lightcraft_meta::parse_xmp(&fresh)
        .ok()
        .and_then(|d| d.values.get("Iptc4xmpExt:PersonInImage").map(|v| v.items().iter().filter_map(|i| i.text().map(str::to_string)).collect()))
        .unwrap_or_default();
    let mut fresh = match (fresh.find(PEOPLE_OPEN), fresh.find(PEOPLE_CLOSE)) {
        (Some(a), Some(b)) if b > a => match (fresh.get(..a), fresh.get(b.saturating_add(PEOPLE_CLOSE.len())..)) {
            (Some(before), Some(after)) => format!("{before}{after}"),
            _ => fresh,
        },
        _ => fresh,
    };
    for t in typed {
        if !names.iter().any(|n| lower(n) == lower(&t)) {
            names.push(t);
        }
    }
    if fresh.contains(REGIONS_OPEN) {
        // boxes in pixels are placed by the list's size: under another size they would mean other places (one off the
        // photo could land on it), so the file's list stays as it is
        let resized = carried.as_ref().is_some_and(|c| c.pixels && c.dims.is_some() && c.dims.as_ref().and_then(dims_of) != stated_dims(&fresh));
        match carried {
            Some(_) if resized => {
                log::warn!("a face region list with boxes in pixels of another size was left as it is; its own regions were not written to it");
                fresh = cut(fresh, REGIONS_OPEN, REGIONS_CLOSE);
                keep_old = true;
            }
            // the file's entries LightCraft can't read go on after the photo's own, as they were
            Some(c) => {
                if !c.items.is_empty() {
                    let items: String = c.items.iter().map(|i| format!("      {i}\n")).collect();
                    fresh = fresh.replacen(REGION_LIST_CLOSE, &format!("{items}{REGION_LIST_CLOSE}"), 1);
                }
                // boxes in pixels that had no size to go by keep having none, rather than taking the photo's
                if c.pixels_without_size {
                    fresh = cut(fresh, DIMS_OPEN, DIMS_CLOSE);
                }
            }
            // entries it can't read that it can't single out either: rather than lose them, the file's list stays
            None => {
                log::warn!("a face region list LightCraft can't fully read was left as it is; its own regions were not written to it");
                fresh = cut(fresh, REGIONS_OPEN, REGIONS_CLOSE);
            }
        }
    } else {
        // the photo has none left to write and the file held regions LightCraft read: say so, keeping the entries it
        // can't read. A file stating an empty list is given it again, so the save leaves it where it was rather than
        // moving it about. A list LightCraft read nothing from is neither: it stays as it is.
        let empty_list = data.values.get("mwg-rs:Regions").and_then(|v| v.field("mwg-rs:RegionList")).is_some_and(|l| l.items().is_empty());
        // A list of entries it can't read only is given again too, as it was, for the same reason.
        if (empty_list || readable > 0 || carried.as_ref().is_some_and(|c| !c.items.is_empty()))
            && let Some(c) = carried
        {
            let dims = match (&c.dims, c.items.is_empty()) {
                (Some((w, h)), false) => format!(
                    "    <mwg-rs:AppliedToDimensions rdf:parseType=\"Resource\">\n     <stDim:w>{}</stDim:w>\n     <stDim:h>{}</stDim:h>\n     <stDim:unit>pixel</stDim:unit>\n    </mwg-rs:AppliedToDimensions>\n",
                    xml_text(w),
                    xml_text(h)
                ),
                _ => String::new(),
            };
            let list = if c.items.is_empty() {
                "     <rdf:Bag/>\n".to_string()
            } else {
                let items: String = c.items.iter().map(|i| format!("      {i}\n")).collect();
                format!("     <rdf:Bag>\n{items}     </rdf:Bag>\n")
            };
            fresh = into_description(fresh, &format!("{REGIONS_OPEN}{dims}    <mwg-rs:RegionList>\n{list}    </mwg-rs:RegionList>\n{REGIONS_CLOSE}"));
        }
    }
    let fitted = into_description(fresh.clone(), &people_block(if keep_old { &listed } else { &names }));
    // the file's own entries went in as text: never write a packet that doesn't parse as namespaced XML
    let opts = roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 1 << 20, ..Default::default() };
    if roxmltree::Document::parse_with_options(&fitted, opts).is_err() || lightcraft_meta::parse_xmp(&fitted).is_err() {
        log::warn!("a face region list couldn't be written with the file's own entries; the file's list was left as it is");
        return (into_description(cut(fresh, REGIONS_OPEN, REGIONS_CLOSE), &people_block(&listed)), true);
    }
    (fitted, keep_old)
}

/// A list's `AppliedToDimensions` as numbers, `None` when either isn't one.
fn dims_of((w, h): &(String, String)) -> Option<(f64, f64)> {
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// The `AppliedToDimensions` of the region list in `packet`, as numbers.
fn stated_dims(packet: &str) -> Option<(f64, f64)> {
    let data = lightcraft_meta::parse_xmp(packet).ok()?;
    let d = data.values.get("mwg-rs:Regions")?.field("mwg-rs:AppliedToDimensions")?;
    dims_of(&(d.field("stDim:w")?.text()?.to_string(), d.field("stDim:h")?.text()?.to_string()))
}

const REGIONS_OPEN: &str = "   <mwg-rs:Regions rdf:parseType=\"Resource\">\n";
const REGIONS_CLOSE: &str = "   </mwg-rs:Regions>\n";
const REGION_ENTRY_CLOSE: &str = "      </rdf:li>\n";
const REGION_LIST_CLOSE: &str = "     </rdf:Bag>\n    </mwg-rs:RegionList>\n";
const DIMS_OPEN: &str = "    <mwg-rs:AppliedToDimensions";
const DIMS_CLOSE: &str = "    </mwg-rs:AppliedToDimensions>\n";
const MWG_RS: &str = "http://www.metadataworkinggroup.com/schemas/regions/";
const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

/// `text` without its first `open … close` (both included), or `text` itself without one.
fn cut(text: String, open: &str, close: &str) -> String {
    let Some(a) = text.find(open) else { return text };
    let Some(b) = text.get(a..).and_then(|t| t.find(close)).map(|b| a + b + close.len()) else { return text };
    match (text.get(..a), text.get(b..)) {
        (Some(before), Some(after)) => format!("{before}{after}"),
        _ => text,
    }
}

/// The entries of a sidecar's region list that LightCraft can't read into the catalog (boxes in pixels with no size
/// to go by, off the photo, without an area…), to be kept when the list is written again.
struct Carried {
    /// Each entry's own text from the file, with the namespaces it uses declared on it.
    items: Vec<String>,
    /// The list's `AppliedToDimensions` (width, height), as written.
    dims: Option<(String, String)>,
    /// One of them is in pixels.
    pixels: bool,
    /// One of them is in pixels and the list has no size.
    pixels_without_size: bool,
    /// One of them has a `mwg-rs:Rotation`: a reader then takes the whole list as marked by rotation, not by its size
    /// ([`lightcraft_meta::XmpData::regions_drawn_on`]), even though it can't read that entry.
    rotation: bool,
}

impl Carried {
    /// The list, written with these entries, can't tell its frame by its size: boxes only that size tells the frame of
    /// (Exif 5, 7) must go upright.
    fn size_untold(&self) -> bool {
        self.pixels_without_size || self.rotation
    }
}

/// [`Carried`] for the sidecar `old` (parsed as `data`, `readable` regions of it read), or `None` when its list has
/// entries LightCraft can't read but they can't be singled out (a list in an unusual form).
fn unreadable_regions(old: &str, data: &lightcraft_meta::XmpData, readable: usize) -> Option<Carried> {
    let regions = data.values.get("mwg-rs:Regions");
    let n = regions.and_then(|r| r.field("mwg-rs:RegionList")).map_or(0, |l| l.items().len());
    let dims = regions
        .and_then(|r| r.field("mwg-rs:AppliedToDimensions"))
        .and_then(|d| Some((d.field("stDim:w")?.text()?.to_string(), d.field("stDim:h")?.text()?.to_string())));
    let mut carried = Carried { items: Vec::new(), dims, pixels: false, pixels_without_size: false, rotation: false };
    if n <= readable {
        return Some(carried);
    }
    let doc = region_document(old)?;
    let mut any_pixels = false;
    for li in region_entries(&doc)? {
        let item = with_namespaces(old, &li)?;
        let alone = entry_alone(&item, carried.dims.as_ref());
        if readable_alone(&alone) {
            continue;
        }
        let parsed = lightcraft_meta::parse_xmp(&alone).ok();
        let entry =
            parsed.as_ref().and_then(|d| d.values.get("mwg-rs:Regions")).and_then(|r| r.field("mwg-rs:RegionList")).and_then(|l| l.items().first());
        any_pixels |= entry
            .and_then(|i| i.field("mwg-rs:Area"))
            .and_then(|a| a.field("stArea:unit"))
            .and_then(|u| u.text())
            .is_some_and(|u| u.eq_ignore_ascii_case("pixel"));
        // the test `regions_drawn_on` makes of every entry, this one included
        carried.rotation |= entry.is_some_and(|i| i.field("mwg-rs:Rotation").is_some());
        carried.items.push(item);
    }
    // every entry accounted for: those read, and those kept as they are
    if carried.items.len() != n - readable {
        return None;
    }
    carried.pixels = any_pixels;
    carried.pixels_without_size = any_pixels && carried.dims.is_none();
    Some(carried)
}

/// A sidecar's text as an XML document, for a look at its region list. (It was parsed whole already, within the
/// reader's limits; this is a second look at the same text.)
fn region_document(old: &str) -> Option<roxmltree::Document<'_>> {
    let opts = roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: 1 << 20, ..Default::default() };
    roxmltree::Document::parse_with_options(old, opts).ok()
}

/// Whether `n` is the element `name` of namespace `ns`.
fn is_element(n: &roxmltree::Node, ns: &str, name: &str) -> bool {
    n.is_element() && n.tag_name().namespace() == Some(ns) && n.tag_name().name() == name
}

/// The entries of the region list in `doc`.
fn region_entries<'a, 'i>(doc: &'a roxmltree::Document<'i>) -> Option<Vec<roxmltree::Node<'a, 'i>>> {
    let list = doc.descendants().find(|n| is_element(n, MWG_RS, "RegionList"))?;
    let container = list.children().find(roxmltree::Node::is_element)?;
    Some(container.children().filter(|n| is_element(n, RDF, "li")).collect())
}

/// A packet with nothing but the list entry `item` (its text, [`with_namespaces`]), in a list of size `dims`.
fn entry_alone(item: &str, dims: Option<&(String, String)>) -> String {
    let dims = dims.map_or(String::new(), |(w, h)| {
        format!("<mwg-rs:AppliedToDimensions rdf:parseType=\"Resource\"><stDim:w>{}</stDim:w><stDim:h>{}</stDim:h><stDim:unit>pixel</stDim:unit></mwg-rs:AppliedToDimensions>", xml_text(w), xml_text(h))
    });
    format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"{RDF}\"><rdf:Description rdf:about=\"\" xmlns:mwg-rs=\"{MWG_RS}\" xmlns:stArea=\"http://ns.adobe.com/xmp/sType/Area#\" xmlns:stDim=\"http://ns.adobe.com/xap/1.0/sType/Dimensions#\"><mwg-rs:Regions rdf:parseType=\"Resource\">{dims}<mwg-rs:RegionList><rdf:Bag>{item}</rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions></rdf:Description></rdf:RDF></x:xmpmeta>"
    )
}

/// Whether LightCraft reads a region from the packet `alone` ([`entry_alone`]).
fn readable_alone(alone: &str) -> bool {
    parse_sidecar(alone, crate::crs::Target::Rendered).ok().and_then(|sc| sc.regions).is_some_and(|r| !r.is_empty())
}

/// What the entries LightCraft reads in the region list of the sidecar `old` hold besides the fields it writes itself
/// (`mwg-rs:Extensions` with another application's face id, say), as elements to put in the entry when it is written
/// again: one text for each of the `readable` regions, in order. `None` when they can't be singled out.
fn other_fields(old: &str, data: &lightcraft_meta::XmpData, readable: usize) -> Option<Vec<String>> {
    let regions = data.values.get("mwg-rs:Regions");
    let dims = regions
        .and_then(|r| r.field("mwg-rs:AppliedToDimensions"))
        .and_then(|d| Some((d.field("stDim:w")?.text()?.to_string(), d.field("stDim:h")?.text()?.to_string())));
    let doc = region_document(old)?;
    let entries = region_entries(&doc)?;
    let all = entries.len() == readable;
    let mut others = Vec::new();
    for li in entries {
        if all || readable_alone(&entry_alone(&with_namespaces(old, &li)?, dims.as_ref())) {
            others.push(entry_other_fields(old, &li)?);
        }
    }
    (others.len() == readable).then_some(others)
}

/// [`other_fields`] of one entry, whose fields are elements or attributes of it, or of a `rdf:Description` in it.
fn entry_other_fields(old: &str, li: &roxmltree::Node) -> Option<String> {
    let ours = |ns: Option<&str>, name: &str| {
        ns == Some(MWG_RS) && ["Area", "Type", "Name", "Description", "Rotation"].contains(&name)
            || ns.is_none_or(|ns| ns == RDF || ns == "http://www.w3.org/XML/1998/namespace")
    };
    let mut fields = String::new();
    let inner = li.children().find(|n| is_element(n, RDF, "Description"));
    for holder in std::iter::once(*li).chain(inner) {
        for a in holder.attributes().filter(|a| !ours(a.namespace(), a.name())) {
            let (ns, name) = (a.namespace()?, a.name());
            let uri = ns.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
            // (as a property element, which says the same: the entry it goes into has none of its fields as attributes)
            fields.push_str(&format!("       <f:{name} xmlns:f=\"{uri}\">{}</f:{name}>\n", xml_text(a.value())));
        }
        for e in holder.children().filter(|e| e.is_element() && !ours(e.tag_name().namespace(), e.tag_name().name())) {
            fields.push_str(&format!("       {}\n", with_namespaces(old, &e)?));
        }
    }
    Some(fields)
}

/// `packet` (from [`with_regions`]) with `others` put in its regions' entries, in order.
fn with_other_fields(packet: &str, others: &[String]) -> String {
    let mut out = String::with_capacity(packet.len());
    let mut others = others.iter();
    for (i, part) in packet.split(REGION_ENTRY_CLOSE).enumerate() {
        if i > 0 {
            out.push_str(others.next().map_or("", String::as_str));
            out.push_str(REGION_ENTRY_CLOSE);
        }
        out.push_str(part);
    }
    out
}

/// The attribute names in a start tag (`xmlns` ones too, which the XML reader doesn't list as attributes), whatever
/// whitespace stands around their `=`. What is inside a value is not looked at.
fn attribute_names(start_tag: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = start_tag;
    while let Some(at) = rest.find(['"', '\'']) {
        let (head, tail) = rest.split_at(at);
        names.extend(head.trim_end().strip_suffix('=').and_then(|h| h.split_whitespace().next_back()));
        let mut quoted = tail.chars();
        let Some(quote) = quoted.next() else { break };
        rest = quoted.as_str().split_once(quote).map_or("", |(_, after)| after);
    }
    names
}

/// The text of the element `node` of `doc`, with the namespaces its names use (and it doesn't declare itself) declared
/// on it, so it can stand in another packet. `None` if its text can't be taken out.
fn with_namespaces(doc: &str, node: &roxmltree::Node) -> Option<String> {
    let text = doc.get(node.range())?;
    let qname_of = |at: usize| doc.get(at..).map(|t| t.split(|c: char| c.is_whitespace() || c == '/' || c == '>').next().unwrap_or(""));
    // the element's start tag, where its own declarations are
    let tag_end = node.children().next().map_or(node.range().end, |c| c.range().start).min(node.range().end);
    let start_tag = doc.get(node.range().start..tag_end)?;
    let own_qname = qname_of(node.range().start + 1)?;
    // each prefix used in it, bound as it is where the element starts: one that an element inside binds again keeps
    // that binding in its own start tag, and one bound only inside needs nothing here
    let mut used: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let mut note = |prefix: &str| {
        if let Some(uri) = node.lookup_namespace_uri((!prefix.is_empty()).then_some(prefix)) {
            used.insert(prefix.to_string(), uri.to_string());
        }
    };
    for e in node.descendants().filter(roxmltree::Node::is_element) {
        let q = qname_of(e.range().start + 1)?;
        note(q.split_once(':').map_or("", |(p, _)| p));
        for a in e.attributes() {
            if let Some((prefix, _)) = doc.get(a.range_qname())?.split_once(':') {
                note(prefix);
            }
        }
    }
    let own = attribute_names(start_tag);
    let mut decls = String::new();
    for (prefix, uri) in used.iter().filter(|(p, _)| p.as_str() != "xml" && p.as_str() != "xmlns") {
        let attr = if prefix.is_empty() { "xmlns".to_string() } else { format!("xmlns:{prefix}") };
        if own.contains(&attr.as_str()) {
            continue;
        }
        decls.push_str(&format!(" {attr}=\"{}\"", uri.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")));
    }
    let rest = text.get(1 + own_qname.len()..)?;
    Some(format!("<{own_qname}{decls}{rest}"))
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
    // into the first description (the one a merge takes the photo's properties from), declaring the namespace
    let Some(start) = packet.find("<rdf:Description") else { return packet };
    let Some(close) = packet.get(start..).and_then(|t| t.find('>')).map(|i| start + i) else { return packet };
    let self_closing = packet.get(..close).is_some_and(|h| h.ends_with('/'));
    let head_end = if self_closing { close - 1 } else { close };
    let (Some(head), Some(tail)) = (packet.get(..head_end), packet.get(close + 1..)) else { return packet };
    let ns = if head.get(start..).is_some_and(|t| t.contains("xmlns:crs=")) {
        String::new()
    } else {
        format!("\n    xmlns:crs=\"{}\"", lightcraft_meta::CRS_NS)
    };
    if self_closing { format!("{head}{ns}>{element}\n  </rdf:Description>{tail}") } else { format!("{head}{ns}>{element}{tail}") }
}

/// The properties LightCraft writes and owns in a sidecar: replaced on every save (removed when
/// LightCraft has no value, so clearing a field clears it in the file too). All of them are read
/// back on import and by Read Metadata from File.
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
    // the names on the photo's faces, with any another application listed kept (see `fit_to_old`)
    "Iptc4xmpExt:PersonInImage",
    "lc:*",
];

/// Properties replaced only when LightCraft has a value (capture time; GPS, which a sidecar
/// without one leaves as the file has it): otherwise the sidecar's own value stays. Anything else LightCraft
/// writes (`xmp:CreatorTool`) goes only into new sidecars.
///
/// `mwg-rs:Regions` is one of them. A packet states it when the photo has regions to write ([`with_regions`]), and
/// states an empty list when the photo's last readable region in the file was removed ([`fit_to_old`]); otherwise
/// the file's list stays as it is: one that never had a list gets none, an empty one stays empty, and a list
/// LightCraft could read nothing from (boxes in pixels with no size, say) is not thrown away by a save.
pub const OWNED_IF_STATED: &[&str] = &["exif:DateTimeOriginal", "photoshop:DateCreated", "exif:GPSLatitude", "exif:GPSLongitude", "mwg-rs:Regions"];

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
    /// Why the photo's face regions and names weren't written, and the sidecar's are left as they are: its file's
    /// orientation can't be read (a photo catalogued before it was kept: [`with_writing_orientation`]), or the
    /// sidecar's list can't be written again without losing entries LightCraft can't read ([`fit_to_old`]).
    pub faces_left: Option<&'static str>,
}

impl SidecarSaved {
    /// The `facesNotWritten` entry of a save command's result for photo `id`, when its faces weren't written.
    pub(crate) fn faces_not_written(&self, id: PhotoId) -> Option<Value> {
        self.faces_left.map(|why| serde_json::json!({"id": id.0, "path": self.path.display().to_string(), "error": why}))
    }
}

/// The new contents for the sidecar at `path`: `fresh` merged into what is there (`existing`), if anything.
/// Returns (contents, merged, backup, whether the file's face regions were left as they are: [`fit_to_old`]).
///
/// `profile`: what the save knows of the photo's profile, which decides whether the existing profile reference is
/// replaced ([`ProfileAtSave`]).
fn sidecar_contents(
    path: &Path,
    existing: Option<&[u8]>,
    fresh: impl Into<Fresh>,
    stamp: &str,
    gps_owned: bool,
    captured_owned: bool,
    profile: &ProfileAtSave,
) -> std::io::Result<(String, bool, Option<PathBuf>, bool)> {
    let fresh: Fresh = fresh.into();
    let Some(bytes) = existing.filter(|b| !b.iter().all(u8::is_ascii_whitespace)) else {
        return Ok((fresh.packet, false, None, fresh.keep_faces));
    };
    let mut owned = owned_properties(&fresh.packet, gps_owned, captured_owned);
    let text = std::str::from_utf8(bytes);
    if !profile.known || text.is_ok_and(|old| !look_reference_replaced(old, &fresh.packet, profile)) {
        owned.retain(|p| !DEVELOP_OWNED.contains(p));
    }
    let rules = lightcraft_meta::MergeRules { owned: &owned, owned_if_present: OWNED_IF_STATED };
    let why = match text {
        Ok(old) => {
            let (fitted, kept) = fit_to_old(old, fresh.clone());
            match lightcraft_meta::merge_xmp(old, &fitted, rules) {
                Ok(merged) => return Ok((merged, true, None, kept)),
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
            }
        }
        Err(why) => why.to_string(),
    };
    let b = backup(path, stamp)?;
    log::warn!("{}: not readable as XMP ({why}); kept a copy as {} before replacing it", path.display(), b.display());
    Ok((fresh.packet, false, Some(b), fresh.keep_faces))
}

/// Key of the stem sidecar a file maps to: case-insensitive, and in a Windows path ([`windows_style`]) `\` and `/`
/// are one separator, as a library can hold one folder spelled both ways (a Windows import and a folder
/// synchronization; issue #4466), and files that share a stem must share a key whatever their spelling. A POSIX
/// path keeps a `\` as the character it is there: part of a name, not a separator (review of #4467).
fn stem_key(original: &str) -> String {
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
    read_packet_with(original, kind, lookup, None)
}

/// [`read_packet`], with a raw's bytes when they were read already (`raw`).
fn read_packet_with(
    original: &str,
    kind: MediaKind,
    lookup: SidecarLookup,
    raw: Option<&[u8]>,
) -> std::result::Result<Option<(String, PathBuf)>, String> {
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
        if let Some(bytes) = raw {
            return Ok(in_original(crate::files::embedded_packet(bytes)));
        }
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
pub(crate) struct StemRivals(HashMap<String, Vec<(Rank, String)>>);

impl StemRivals {
    /// The files of library `cat`, passed over once.
    pub(crate) fn of_library(cat: &lightcraft_catalog::Catalog) -> StemRivals {
        let mut rivals = StemRivals::default();
        for p in cat.photos().filter(|p| p.copy_of.is_none()) {
            if let Some(path) = file_path(p) {
                rivals.0.entry(stem_key(path)).or_default().push((rank_of(path, p.kind, p.id.0), identity_of(path)));
            }
        }
        rivals
    }

    /// Add the files a batch brought in (in the order they arrived): they rank after the library's.
    pub(crate) fn add<'a>(&mut self, arrived: impl Iterator<Item = (&'a str, MediaKind)>) {
        for (path, kind) in arrived {
            self.0.entry(stem_key(path)).or_default().push((rank_of(path, kind, u64::MAX), identity_of(path)));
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
    /// time: ranked against `rivals`, the library as the import found it and the files its earlier
    /// batches brought in. A JPEG arriving in a later batch than its raw, or beside a raw the
    /// library has, never takes the raw's packet.
    pub(crate) fn against<'a>(rivals: &StemRivals, incoming: impl Iterator<Item = (&'a str, MediaKind)>) -> ImportStems {
        let (mut best, arriving_paths) = Self::arriving(incoming);
        for (key, e) in &mut best {
            // (the arriving file's own record, a trashed photo imported again, is not a rival)
            let others = rivals.0.get(key).into_iter().flatten().filter(|(_, identity)| !arriving_paths.contains(identity));
            e.0 = others.map(|(rank, _)| rank).min().cloned();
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

/// [`namings_in`], with whether each photo may read the stem sidecar of its stem.
pub(crate) fn lookups_in(
    cat: &lightcraft_catalog::Catalog,
    naming: SidecarNaming,
    region_frame: lightcraft_meta::RegionFrame,
    ids: &[PhotoId],
) -> Vec<SidecarLookup> {
    let owners = StemOwners::among(cat, ids);
    ids.iter()
        .map(|id| match cat.photo(*id) {
            Some(p) => SidecarLookup { naming: owners.naming(p, naming), owns_stem: owners.owns(p), region_frame },
            None => SidecarLookup { naming, owns_stem: true, region_frame },
        })
        .collect()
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
        lookups_in(&self.catalog, self.xmp.naming, self.xmp.region_frame, &[id]).into_iter().next().unwrap_or(SidecarLookup {
            naming: self.xmp.naming,
            owns_stem: true,
            region_frame: self.xmp.region_frame,
        })
    }

    /// [`Session::sidecar_lookup`] for many photos, their stems' owners worked out once.
    pub fn sidecar_lookups(&self, ids: &[PhotoId]) -> Vec<SidecarLookup> {
        lookups_in(&self.catalog, self.xmp.naming, self.xmp.region_frame, ids)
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
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        if p.copy_of.is_some() {
            return Err(EngineError::Other(format!("{} is a virtual copy: its settings live only in the library", p.file_name)));
        }
        let orig = file_path(p).ok_or_else(|| EngineError::Other(format!("{} is not a file on disk", p.file_name)))?;
        // A relative path would be taken from the working directory.
        if Path::new(orig).is_relative() || !Path::new(orig).is_file() {
            return Err(EngineError::Other(format!("{}: the original {orig} is missing; no XMP sidecar is written", p.file_name)));
        }
        let naming = owners.naming(p, self.xmp.naming);
        let preferred = sidecar_path(orig, naming);
        let other = if naming == SidecarNaming::Stem { SidecarNaming::Full } else { SidecarNaming::Stem };
        let candidates: Vec<PathBuf> = [naming, other]
            .into_iter()
            .filter(|n| *n != SidecarNaming::Stem || owners.naming(p, SidecarNaming::Stem) == SidecarNaming::Stem)
            .flat_map(|n| {
                let path = sidecar_path(orig, n);
                [path.clone(), path.with_extension("XMP")]
            })
            .collect();
        // A separated packet is still the photo's metadata. Repair it before a fresh write
        // occupies its destination; a failure preserves the queue and both existing packets.
        self.repair_sidecars_for_paths(&candidates, &crate::rename::RealFs)
            .map_err(|e| EngineError::Other(format!("{}: unfinished XMP repair: {e}", preferred.display())))?;
        // Keep an existing packet's spelling/style so foreign properties survive this save and
        // subsequent Undo/Redo writes. Shared stems owned by another photo were excluded above.
        // On a case-insensitive volume `a.xmp` also answers for `a.XMP`: the spelling the folder
        // lists comes first, so the atomic write doesn't rename the packet.
        use crate::rename::MoveFs;
        let existing: Vec<PathBuf> = candidates.into_iter().filter(|path| path.is_file()).collect();
        let listed = existing.iter().find(|path| crate::rename::RealFs.listed(path)).cloned();
        let path = listed.or_else(|| existing.into_iter().next()).unwrap_or(preferred);
        self.validate_sidecar_packets_for_paths(std::slice::from_ref(&path), &crate::rename::RealFs)?;
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        let err = |e: std::io::Error| EngineError::Other(format!("{}: {e}", path.display()));
        let (gps_owned, captured_owned) = (self.gps_edited.contains(&id), self.captured_edited.contains(&id));
        let read = p.sidecar_read_profile.is_some();
        let profile =
            ProfileAtSave { known: self.profile_reference_known(&p.develop), at_read: p.sidecar_read_profile.as_deref(), luts: &self.lut_profiles };
        let look = crate::profile_refs::sidecar_look(&p.develop, &self.lut_profiles);
        let original = file_path(p).unwrap_or_default();
        // read once: the faces to write and the merge go by the same contents
        let old = match crate::read_file::read_regular(&path, SIDECAR_READ_MAX) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            // can't see what is there: never overwrite it blindly
            Err(e) => return Err(err(e)),
        };
        let in_file = old.as_deref().and_then(|b| std::str::from_utf8(b).ok()).and_then(|t| self.regions_in(t, p, original));
        // what the photo has to say of its regions: any it has, or that it has none any more
        let none_left = file_regions(p).is_empty();
        let to_say = !none_left || p.meta.regions_before_edit.is_some();
        // regions it had, from the photo's own file (which a save leaves as it is) or a sidecar that is gone, removed here
        let cleared = none_left && (p.meta.regions_in_sidecar || p.meta.regions_before_edit.as_ref().is_some_and(|b| !b.is_empty()));
        let listed = !none_left || cleared || in_file.is_some();
        let mut list_unreadable = false;
        let (fresh, settled) = match in_file {
            Some(InFile { regions, others, people }) => {
                let mut q = (**p).clone();
                let to_write = regions_to_write(p, &regions);
                q.meta.regions = to_write.iter().map(|(r, _)| r.clone()).collect();
                // the file says it all already: its list stays as it is, with whatever else its entries hold
                if same_regions(&q.meta.regions, &regions) && face_names(&q).iter().all(|n| people.contains(n)) {
                    (Fresh { packet: packet_without_regions(p, &self.catalog), upright: None, keep_faces: true, others: Vec::new() }, true)
                } else if let Some(others) = others {
                    let written = to_write.iter().filter(|(r, _)| is_written(r));
                    let others = written.map(|(_, i)| i.and_then(|i| others.get(i)).cloned().unwrap_or_default()).collect();
                    (Fresh { others, ..packets_for_save(&q, &self.catalog, original) }, false)
                } else {
                    // what else its entries hold would be lost: the list stays
                    list_unreadable = true;
                    (Fresh { packet: packet_without_regions(p, &self.catalog), upright: None, keep_faces: true, others: Vec::new() }, false)
                }
            }
            // no list there to clear, so the packet has to say that the photo has none
            None if cleared => {
                let fresh = packets_for_save(p, &self.catalog, original);
                (Fresh { packet: into_description(fresh.packet, NO_REGIONS), ..fresh }, false)
            }
            None => (packets_for_save(p, &self.catalog, original), !to_say),
        };
        let unread = fresh.keep_faces && !list_unreadable;
        let fresh = fresh.with_look(look.as_ref());
        let (data, merged, backup, kept) =
            sidecar_contents(&path, old.as_deref(), fresh, &(self.clock)(), gps_owned, captured_owned, &profile).map_err(err)?;
        let faces_left = (kept && !settled).then_some(if unread { ORIENTATION_UNREAD } else { LIST_KEPT });
        let in_sidecar = faces_left.is_none() && to_say;
        // (a waiting write is tried again every few seconds: one with nothing new leaves the file alone)
        if old.as_deref() != Some(data.as_bytes()) {
            write_atomic(&path, data.as_bytes()).map_err(err)?;
        }
        if in_sidecar {
            self.note_regions_settled(&[id], listed);
        }
        self.note_sidecar_write(&path, data.as_bytes());
        // our develop settings now stand beside the reference: from here on they say which profile it stood beside
        if read && let Err(e) = self.apply_system(Op::SetSidecarReadProfile { id, profile: None }) {
            log::warn!("{}: the profile read with its sidecar stays recorded: {e}", path.display());
        }
        Ok(SidecarSaved { path, merged, backup, faces_left })
    }

    /// What the sidecar text `xmp` of photo `p` at `original` says of regions; `None` when it has no list LightCraft can
    /// read.
    fn regions_in(&self, xmp: &str, p: &Photo, original: &str) -> Option<InFile> {
        let xmp = xmp.strip_prefix('\u{feff}').unwrap_or(xmp);
        let sc = parse_sidecar_with(xmp, crate::crs::Target::Rendered, self.xmp.region_frame).ok()?;
        let sc = sc.with_orientation_known(p.meta.file_orientation, original);
        let regions = upright(sc.regions.clone()?, &sc, (p.width, p.height));
        let data = lightcraft_meta::parse_xmp(xmp).ok()?;
        let people = data.values.get("Iptc4xmpExt:PersonInImage");
        let people = people.map(|v| v.items().iter().filter_map(|i| i.text()).map(|t| t.trim().to_string()).collect()).unwrap_or_default();
        let others = if regions.is_empty() { Some(Vec::new()) } else { other_fields(xmp, &data, regions.len()) };
        Some(InFile { others, regions, people })
    }

    /// After an op that set photos' metadata (an edit, an undo, a redo): keep what each photo's regions were before
    /// the first edit its sidecar doesn't have yet ([`lightcraft_catalog::Meta::regions_before_edit`]). The op itself
    /// never decides it: an undo brings back a photo's metadata from before a save, and the file has changed since.
    pub(crate) fn settle_regions(&mut self) {
        let mut ops = Vec::new();
        for was in std::mem::take(&mut self.regions_to_settle) {
            let Some(now) = self.catalog.photo(was.id) else { continue };
            let edited = file_regions(&was) != file_regions(now);
            let before = match &was.meta.regions_before_edit {
                None if edited => Some(file_regions(&was).into_iter().cloned().collect()),
                kept => kept.clone(),
            };
            let regions_in_sidecar = was.meta.regions_in_sidecar;
            let regions_moved = moved_regions(&was, now, before.as_deref());
            let meta = lightcraft_catalog::Meta { regions_before_edit: before, regions_in_sidecar, regions_moved, ..now.meta.clone() };
            if now.meta != meta {
                ops.push(Op::SetMeta { id: was.id, meta: Box::new(meta) });
            }
        }
        self.apply_region_bookkeeping(ops);
    }

    /// The sidecars of `ids` say what the photos' regions are: written, or just read. None was edited here since.
    /// `listed`: they have a region list (a photo that never had regions gets none).
    fn note_regions_settled(&mut self, ids: &[PhotoId], listed: bool) {
        let ops = ids.iter().filter_map(|id| self.catalog.photo(*id)).filter_map(|p| {
            let meta =
                lightcraft_catalog::Meta { regions_before_edit: None, regions_in_sidecar: listed, regions_moved: Vec::new(), ..p.meta.clone() };
            (meta != p.meta).then(|| Op::SetMeta { id: p.id, meta: Box::new(meta) })
        });
        self.apply_region_bookkeeping(ops.collect());
    }

    /// Photo `id` gets another file, whose sidecar may never have had the photo's regions.
    pub(crate) fn forget_regions_in_sidecar(&mut self, id: PhotoId) {
        let Some(p) = self.catalog.photo(id).filter(|p| p.meta.regions_in_sidecar) else { return };
        let meta = lightcraft_catalog::Meta { regions_in_sidecar: false, ..p.meta.clone() };
        self.apply_region_bookkeeping(vec![Op::SetMeta { id, meta: Box::new(meta) }]);
    }

    /// Bookkeeping, as [`Session::auto_version`]: saved with the library, not an undo step.
    fn apply_region_bookkeeping(&mut self, ops: Vec<Op>) {
        if ops.is_empty() {
            return;
        }
        let op = Op::Batch { ops };
        match self.catalog.apply(op.clone()) {
            Ok(_) => self.pending_log.push(op),
            Err(e) => log::warn!("the photos' earlier face regions weren't kept: {e}"),
        }
    }

    /// Commit `ops`, reads of photos' sidecars ([`Session::sidecar_op`]), as one undo step. A photo whose sidecar has a
    /// region list, whether or not it changed the photo's, has none edited here any more.
    pub(crate) fn commit_sidecar_read(&mut self, label: &str, ops: Vec<Op>) -> Result<()> {
        let mut read = Vec::new();
        ops.iter().for_each(|op| regions_read(op, &mut read));
        self.commit_keeping_wb(label, Op::Batch { ops })?;
        self.note_regions_settled(&read, true);
        Ok(())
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

    /// [`Session::sidecar_packet_of`] for photo `p`'s file at `original`, its face boxes written by the file's orientation
    /// ([`with_writing_orientation`]), and left out when that can't be told.
    pub(crate) fn sidecar_packet_for(&self, p: &Photo, original: &str) -> String {
        let look = crate::profile_refs::sidecar_look(&p.develop, &self.lut_profiles);
        packets_for_save(p, &self.catalog, original).with_look(look.as_ref()).packet
    }

    /// The op that applies a photo's sidecar (or embedded XMP) to the catalog, if there is one.
    pub fn read_sidecar_op(&self, id: PhotoId) -> Result<Option<(Op, PathBuf)>> {
        self.read_sidecar_op_with_warnings(id).map(|result| result.map(|(op, from, _)| (op, from)))
    }

    /// Like [`Session::read_sidecar_op`], retaining transient diagnostics for the command report.
    pub fn read_sidecar_op_with_warnings(&self, id: PhotoId) -> Result<Option<(Op, PathBuf, Vec<crate::import::ImportWarning>)>> {
        self.read_sidecar_op_named(id, self.sidecar_lookup(id))
    }

    /// [`Session::read_sidecar_op_with_warnings`] with the sidecar lookup already worked out ([`Session::sidecar_lookups`]): a
    /// folder of photos knows its owners once, instead of one pass over the catalog per photo.
    pub(crate) fn read_sidecar_op_named(
        &self,
        id: PhotoId,
        lookup: SidecarLookup,
    ) -> Result<Option<(Op, PathBuf, Vec<crate::import::ImportWarning>)>> {
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        let Some(orig) = file_path(p) else { return Ok(None) };
        // A photo catalogued before the file's orientation was kept gets it here, so its face boxes are written in the
        // frame the file is stored in from then on. Only a photo with boxes to write needs it: the file isn't read for
        // one without. It is probed by the import's rule, within the media limit.
        let unknown = p.meta.file_orientation.is_none();
        // a raw with no sidecar is read whole for its embedded XMP: every orientation comes from the same bytes
        let raw_bytes = (p.kind == MediaKind::Raw && lookup.find(orig).is_none())
            .then(|| crate::read_file::read_regular(orig, crate::read_file::MAX_MEDIA_BYTES))
            .transpose()
            .map_err(|e| EngineError::Other(format!("{orig}: {e}")))?;
        let kept = || match &raw_bytes {
            Some(bytes) => crate::files::orientations(bytes).kept,
            None => upright_orientation(orig, crate::read_file::MAX_MEDIA_BYTES).kept,
        };
        let Some((packet, from)) = read_packet_with(orig, p.kind, lookup, raw_bytes.as_deref()).map_err(EngineError::Other)? else {
            // no packet at all: the orientation alone is news for a photo with boxes to write (not an op of
            // [`Session::sidecar_op`], which records that a sidecar was read)
            let Some(o) = (unknown && !file_regions(p).is_empty()).then(kept).flatten() else { return Ok(None) };
            let meta = lightcraft_catalog::Meta { file_orientation: Some(o), ..p.meta.clone() };
            return Ok(Some((Op::Batch { ops: vec![Op::SetMeta { id, meta: Box::new(meta) }] }, PathBuf::from(orig), Vec::new())));
        };
        let mut sc = parse_sidecar_with(&packet, crate::crs::Target::for_photo(p), self.xmp.region_frame)
            .map_err(|e| EngineError::Other(format!("{}: {e}", from.display())))?;
        // A rendered file's own packet describes adjustments already baked into its pixels: as import does, only a raw
        // keeps the develop settings in its embedded XMP (a sidecar's are always read).
        if p.kind != MediaKind::Raw && from == Path::new(orig) {
            sc.develop = None;
            sc.warnings.clear();
        }
        // the photo has boxes to write once this is read: its own, or the packet's
        let boxes = !file_regions(p).is_empty() || sc.regions.as_ref().is_some_and(|r| !r.is_empty());
        let backfill = (unknown && boxes).then(kept).flatten();
        // the boxes are read by the orientation the import reads them by; only the one it keeps is stored
        let known = p.meta.file_orientation.or(backfill);
        // (`raw_bytes` are the packet's own: with a sidecar there are none)
        let sc = SidecarData { file_orientation: backfill, ..sc.with_orientation_read(known, orig, raw_bytes.as_deref()) };
        let mut warnings = sc.warnings.clone();
        for warning in &mut warnings {
            warning.path = orig.to_string();
        }
        let op = self.sidecar_op(id, sc)?;
        Ok(Some((op, from, warnings)))
    }

    /// The op that applies what a sidecar says (already read and parsed, e.g. on a worker
    /// thread) to photo `id`: the sidecar wins. No file is read.
    pub fn sidecar_op(&self, id: PhotoId, sc: SidecarData) -> Result<Op> {
        let p = self.catalog.photo(id).ok_or(lightcraft_catalog::CatalogError::NoPhoto(id))?;
        let sc = sc.resolve_label(&self.catalog);
        let mut q = (**p).clone();
        let merged = merge_into(&mut q, &sc, &self.lut_profiles, &(self.clock)());
        if merged.kept_own_profile {
            self.note_kept_own_profile(id);
        }
        if sc.regions.is_some() {
            q.meta.regions_before_edit = None;
            q.meta.regions_in_sidecar = true;
            q.meta.regions_moved.clear();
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
            ops.extend(self.develop_op(id, (*q.develop).clone(), "Read Metadata from File"));
        }
        Ok(Op::Batch { ops })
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
            if self.catalog.photo(id).is_some_and(|p| file_path(p).is_some() && p.copy_of.is_none()) {
                match self.save_sidecar_with(id, &owners) {
                    Ok(r) if r.faces_left.is_none() => {
                        self.unsaved_sidecars.remove(&id);
                    }
                    // the rest was written; the faces wait until they can be, as a write that failed does
                    Ok(_) => {
                        self.unsaved_sidecars.insert(id);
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
        self.unsaved_sidecars.len()
    }

    /// Write the waiting sidecars whose originals are reachable again (the availability cache answers without
    /// touching the disk for the others); photos that are gone, or with auto-write off, are dropped from the wait.
    /// Returns how many were written.
    pub fn retry_unsaved_sidecars(&mut self) -> usize {
        if !self.xmp.auto_write {
            self.unsaved_sidecars.clear();
            return 0;
        }
        let mut ready = Vec::new();
        for id in self.unsaved_sidecars.clone() {
            // A retry reads the current settings too. Leave a live preview
            // queued until it has been committed or cancelled.
            if self.interaction.as_ref().is_some_and(|drag| drag.photo == id) {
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
            return 0;
        }
        let owners = StemOwners::among(&self.catalog, &ready);
        let mut written = 0;
        for id in ready {
            match self.save_sidecar_with(id, &owners) {
                Ok(r) if r.faces_left.is_none() => {
                    self.unsaved_sidecars.remove(&id);
                    written += 1;
                }
                Ok(_) => {}
                Err(e) => log::debug!("retry XMP: {e}"),
            }
        }
        written
    }
}

#[cfg(test)]
mod tests {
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
            let lookup = super::SidecarLookup { naming: Default::default(), owns_stem: true, region_frame: Default::default() };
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
                Some(old.as_bytes()),
                fresh,
                "t",
                false,
                false,
                &super::ProfileAtSave { known: true, at_read: Some("lc.color"), luts: &[] }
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
        let (data, merged, backup, _) = super::sidecar_contents(
            &path,
            Some(b"not xml at all"),
            fresh.clone(),
            "t",
            false,
            false,
            &super::ProfileAtSave { known: true, at_read: Some("lc.color"), luts: &[] },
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
                Some(old.as_bytes()),
                fresh,
                "t",
                false,
                false,
                &super::ProfileAtSave { known: true, at_read: Some("lc.color"), luts: &[] }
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

    /// The contents of the sidecar at `path` after a save of `fresh` over it.
    fn contents_over(path: &Path, fresh: impl Into<Fresh>) -> std::io::Result<(String, bool, Option<PathBuf>)> {
        let existing = std::fs::read(path).ok();
        sidecar_contents(path, existing.as_deref(), fresh, "now", false, false, &ProfileAtSave { known: true, at_read: None, luts: &[] })
            .map(|(x, merged, backup, _)| (x, merged, backup))
    }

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

    fn region(
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        kind: lightcraft_meta::RegionKind,
        name: Option<&str>,
        description: Option<&str>,
    ) -> lightcraft_meta::Region {
        lightcraft_meta::Region {
            rect: lightcraft_meta::Rect { x0, y0, x1, y1 },
            kind,
            name: name.map(str::to_string),
            description: description.map(str::to_string),
        }
    }

    #[test]
    fn named_faces_are_written_and_read_back() {
        use lightcraft_meta::RegionKind::{Face, Pet};
        let mut p = photo();
        let detected = format!("{}YuNet 2023mar", crate::cmd::face_detect::MARK);
        p.meta.regions = vec![
            region(0.1, 0.2, 0.3, 0.5, Face, Some("Mimì & <Rodolfo>"), None),
            // a face the detector found and someone named: written, without the detector's note
            region(0.5, 0.1, 0.6, 0.3, Face, Some("Anna Netrebko, soprano"), Some(&detected)),
            // the detector's unnamed box: LightCraft's bookkeeping, not written
            region(0.7, 0.7, 0.8, 0.9, Face, None, Some(&detected)),
            region(0.2, 0.6, 0.4, 0.9, Pet, Some("Rex"), Some("the dog")),
            // another application's unnamed face: kept
            region(0.0, 0.0, 0.1, 0.1, Face, None, None),
        ];
        let x = sidecar_packet(&p, &lightcraft_catalog::Catalog::new());
        assert!(x.contains("<stDim:w>40</stDim:w>") && x.contains("<stDim:h>30</stDim:h>"), "{x}");
        assert!(!x.contains("Detected by"), "{x}");
        let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
        let mut want = p.meta.regions.clone();
        want.remove(2);
        want[1].description = None;
        let got = sc.regions.clone().expect("regions read back");
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(&want) {
            assert_eq!((&g.kind, &g.name, &g.description), (&w.kind, &w.name, &w.description));
            for (a, b) in [(g.rect.x0, w.rect.x0), (g.rect.y0, w.rect.y0), (g.rect.x1, w.rect.x1), (g.rect.y1, w.rect.y1)] {
                assert!((a - b).abs() < 1e-5, "{g:?} vs {w:?}");
            }
        }
        let d = lightcraft_meta::parse_xmp(&x).unwrap();
        let people: Vec<&str> =
            d.values.get("Iptc4xmpExt:PersonInImage").map(|v| v.items().iter().filter_map(|i| i.text()).collect()).unwrap_or_default();
        assert_eq!(people, ["Mimì & <Rodolfo>", "Anna Netrebko, soprano"]);
    }

    #[test]
    fn upright_boxes_on_a_turned_photo_come_back_as_written() {
        // a portrait shot stored landscape (Exif orientation 6): the catalog's size and boxes are upright
        let mut p = Photo::new(PhotoId(3), Source::File { path: "/x/IMG_3.jpg".into() }, "IMG_3.jpg", "JPEG", 30, 40, "2026-01-01T00:00:00");
        p.meta.regions = vec![region(0.1, 0.2, 0.3, 0.4, lightcraft_meta::RegionKind::Face, Some("Ann"), None)];
        let x = sidecar_packet(&p, &lightcraft_catalog::Catalog::new());
        let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
        let sc = SidecarData { orientation: Some(lightcraft_meta::Orientation::from_exif(6)), ..sc };
        let mut q = Photo::new(PhotoId(3), p.source.clone(), "IMG_3.jpg", "JPEG", 30, 40, "2026-01-01T00:00:00");
        merge_into(&mut q, &sc, &[], "now");
        let r = q.meta.regions[0].rect;
        assert!((r.x0 - 0.1).abs() < 1e-5 && (r.y0 - 0.2).abs() < 1e-5 && (r.x1 - 0.3).abs() < 1e-5 && (r.y1 - 0.4).abs() < 1e-5, "{r:?}");
    }

    /// The boxes LightCraft writes come back where they were whichever way the library reads boxes that don't say how the
    /// photo was turned (`regionFrame`), for every orientation and shape of photo.
    #[test]
    fn written_boxes_come_back_in_place_under_either_region_frame() {
        use lightcraft_meta::{Orientation, RegionFrame};
        for (w, h) in [(30, 40), (40, 40)] {
            for o in (1..=8).map(Orientation::from_exif) {
                let mut p = photo();
                (p.width, p.height) = (w, h);
                p.meta.regions = vec![region(0.1, 0.2, 0.3, 0.45, lightcraft_meta::RegionKind::Face, Some("Ann"), None)];
                p.meta.file_orientation = Some(o);
                let fresh = sidecar_packets(&p, &lightcraft_catalog::Catalog::new());
                for x in [Some(fresh.packet), fresh.upright].into_iter().flatten() {
                    for frame in [RegionFrame::Detect, RegionFrame::Stored] {
                        let sc = parse_sidecar_with(&x, crate::crs::Target::Rendered, frame).unwrap();
                        let mut q = photo();
                        (q.width, q.height) = (w, h);
                        merge_into(&mut q, &SidecarData { orientation: Some(o), ..sc }, &[], "now");
                        let r = q.meta.regions[0].rect;
                        let off = [r.x0 - 0.1, r.y0 - 0.2, r.x1 - 0.3, r.y1 - 0.45].into_iter().fold(0.0, |m: f64, d| m.max(d.abs()));
                        assert!(off < 1e-5, "{w}x{h} {o:?} {frame:?}: {r:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn saving_fits_regions_and_names_to_the_sidecar_it_replaces() {
        use lightcraft_meta::RegionKind::Face;
        // Lightroom-style regions, a face name also in PersonInImage, a name typed in elsewhere, and another app's field
        let old = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
            xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:Iptc4xmpExt="http://iptc.org/std/Iptc4xmpExt/2008-02-29/"
            xmlns:photomechanic="http://ns.camerabits.com/photomechanic/1.0/" photomechanic:ColorClass="1">
           <mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource">
            <mwg-rs:Area stArea:x="0.5" stArea:y="0.5" stArea:w="0.2" stArea:h="0.2" stArea:unit="normalized"/>
            <mwg-rs:Type>Face</mwg-rs:Type><mwg-rs:Name>Old Name</mwg-rs:Name></rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>
           <Iptc4xmpExt:PersonInImage><rdf:Bag><rdf:li>Old Name</rdf:li><rdf:li>Typed In Elsewhere</rdf:li></rdf:Bag></Iptc4xmpExt:PersonInImage>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let dir = std::env::temp_dir().join(format!("lc-fit-regions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.xmp");
        std::fs::write(&path, old).unwrap();
        // what a save of `p` leaves in the file: (regions stated?, face names, PersonInImage)
        let save = |p: &Photo| -> (bool, Vec<String>, Vec<String>) {
            let (x, merged, _) = contents_over(&path, sidecar_packet(p, &lightcraft_catalog::Catalog::new())).unwrap();
            assert!(merged);
            assert!(x.contains("photomechanic:ColorClass=\"1\""), "{x}");
            std::fs::write(&path, &x).unwrap();
            let d = lightcraft_meta::parse_xmp(&x).unwrap();
            let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
            let people = d
                .values
                .get("Iptc4xmpExt:PersonInImage")
                .map(|v| v.items().iter().filter_map(|i| i.text().map(str::to_string)).collect())
                .unwrap_or_default();
            (sc.regions.is_some(), sc.regions.unwrap_or_default().into_iter().filter_map(|r| r.name).collect(), people)
        };
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();

        // renamed here: the regions follow, the old face's name leaves the list, the typed-in name stays
        let mut p = photo();
        p.meta.regions = vec![region(0.4, 0.4, 0.6, 0.6, Face, Some("New Name"), None)];
        assert_eq!(save(&p), (true, s(&["New Name"]), s(&["New Name", "Typed In Elsewhere"])));
        // the name cleared: it leaves the list too, the box stays
        p.meta.regions[0].name = None;
        assert_eq!(save(&p), (true, s(&[]), s(&["Typed In Elsewhere"])));
        // named again, then the box removed: the file says the photo has no regions now
        p.meta.regions[0].name = Some("Jane".into());
        assert_eq!(save(&p), (true, s(&["Jane"]), s(&["Jane", "Typed In Elsewhere"])));
        p.meta.regions.clear();
        assert_eq!(save(&p), (true, s(&[]), s(&["Typed In Elsewhere"])));
        // saving again changes nothing
        let before = std::fs::read_to_string(&path).unwrap();
        save(&p);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sidecar_that_never_had_regions_gets_none() {
        let dir = std::env::temp_dir().join(format!("lc-no-regions-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.xmp");
        let mut p = photo();
        std::fs::write(&path, sidecar_packet(&p, &lightcraft_catalog::Catalog::new())).unwrap();
        // only the detector's unnamed box: catalog-only
        let detected = format!("{}YuNet 2023mar", crate::cmd::face_detect::MARK);
        p.meta.regions = vec![region(0.1, 0.1, 0.2, 0.2, lightcraft_meta::RegionKind::Face, None, Some(&detected))];
        let (x, _, _) = contents_over(&path, sidecar_packet(&p, &lightcraft_catalog::Catalog::new())).unwrap();
        assert!(!x.contains("mwg-rs:Regions") && !x.contains("PersonInImage"), "{x}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn boxes_on_a_turned_file_are_written_as_lightroom_writes_them() {
        use lightcraft_meta::Orientation::{FlipH, FlipV, Normal, Rotate90, Rotate180, Rotate270, Transpose, Transverse};
        // a 40 × 30 photo (upright)
        let mut p = photo();
        let upright = region(0.1, 0.2, 0.3, 0.6, lightcraft_meta::RegionKind::Face, Some("Ann"), None);
        p.meta.regions = vec![upright.clone()];
        for (o, rotation, area, size) in [
            (Rotate90, Some("-1.57080"), [0.4, 0.8, 0.4, 0.2], (40, 30)),
            (Rotate270, Some("1.57080"), [0.6, 0.2, 0.4, 0.2], (40, 30)),
            (Rotate180, Some("3.14159"), [0.8, 0.6, 0.2, 0.4], (40, 30)),
            (Normal, Some("0.00000"), [0.2, 0.4, 0.2, 0.4], (40, 30)),
            // mirrored without a turn: upright (MWG can't tell it apart)
            (FlipH, Some("0.00000"), [0.2, 0.4, 0.2, 0.4], (40, 30)),
            (FlipV, Some("0.00000"), [0.2, 0.4, 0.2, 0.4], (40, 30)),
            // mirrored and turned: the stored frame, with the stored size
            (Transpose, None, [0.4, 0.2, 0.4, 0.2], (30, 40)),
            (Transverse, None, [0.6, 0.8, 0.4, 0.2], (30, 40)),
        ] {
            let x = with_regions(packet_without_regions(&p, &lightcraft_catalog::Catalog::new()), &p, Some(o));
            assert_eq!(x.contains("<mwg-rs:Rotation>"), rotation.is_some(), "{o:?}: {x}");
            if let Some(r) = rotation {
                assert!(x.contains(&format!("<mwg-rs:Rotation>{r}</mwg-rs:Rotation>")), "{o:?}: {x}");
            }
            for (tag, v) in ["x", "y", "w", "h"].iter().zip(area) {
                assert!(x.contains(&format!("<stArea:{tag}>{v:.6}</stArea:{tag}>")), "{o:?} {tag}: {x}");
            }
            assert!(x.contains(&format!("<stDim:w>{}</stDim:w>", size.0)) && x.contains(&format!("<stDim:h>{}</stDim:h>", size.1)), "{o:?}: {x}");
            // read back as LightCraft reads a sidecar (the file's orientation known): the same box, upright
            let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap().with_orientation_known(Some(o), "/no/such/file");
            let mut q = photo();
            merge_into(&mut q, &sc, &[], "now");
            let got = q.meta.regions[0].rect;
            let want = upright.rect;
            assert!(
                [(got.x0, want.x0), (got.y0, want.y0), (got.x1, want.x1), (got.y1, want.y1)].iter().all(|(a, b)| (a - b).abs() < 1e-5),
                "{o:?}: {got:?}"
            );
        }
        // a square photo mirrored and turned looks the same either way: upright, as the reader takes it
        let mut sq = photo();
        (sq.width, sq.height) = (30, 30);
        sq.meta.regions = vec![upright.clone()];
        let x = with_regions(packet_without_regions(&sq, &lightcraft_catalog::Catalog::new()), &sq, Some(Transpose));
        assert!(x.contains("<stArea:x>0.200000</stArea:x>") && x.contains("<stArea:y>0.400000</stArea:y>"), "{x}");
    }

    /// A sidecar with Lightroom-style regions (in the order given, upright) and `people` as PersonInImage.
    fn sidecar_with(regions: &[(f64, f64, f64, f64, Option<&str>)], people: &[&str]) -> String {
        let mut items = String::new();
        for (cx, cy, w, h, name) in regions {
            items.push_str(&format!(
                "<rdf:li rdf:parseType=\"Resource\"><mwg-rs:Area stArea:x=\"{cx}\" stArea:y=\"{cy}\" stArea:w=\"{w}\" stArea:h=\"{h}\" stArea:unit=\"normalized\"/><mwg-rs:Type>Face</mwg-rs:Type>{}</rdf:li>",
                name.map(|n| format!("<mwg-rs:Name>{n}</mwg-rs:Name>")).unwrap_or_default()
            ));
        }
        let people: String = people.iter().map(|n| format!("<rdf:li>{n}</rdf:li>")).collect();
        let people = if people.is_empty() {
            String::new()
        } else {
            format!("<Iptc4xmpExt:PersonInImage><rdf:Bag>{people}</rdf:Bag></Iptc4xmpExt:PersonInImage>")
        };
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
            xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:Iptc4xmpExt="http://iptc.org/std/Iptc4xmpExt/2008-02-29/"
            xmlns:photomechanic="http://ns.camerabits.com/photomechanic/1.0/" photomechanic:ColorClass="1">
           <mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:RegionList><rdf:Bag>{items}</rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>
           {people}
          </rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    }

    /// A scratch sidecar path, unique to the test.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-regions-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("a.xmp")
    }

    /// Save `p` over `path` as the app does; the new contents.
    fn save_over(path: &Path, p: &Photo) -> String {
        let (x, _, _) = contents_over(path, sidecar_packets(p, &lightcraft_catalog::Catalog::new())).unwrap();
        std::fs::write(path, &x).unwrap();
        x
    }

    #[test]
    fn a_cleared_photo_states_an_empty_list_only_when_its_file_had_regions() {
        let detected = format!("{}YuNet 2023mar", crate::cmd::face_detect::MARK);
        let det = || region(0.6, 0.6, 0.7, 0.7, lightcraft_meta::RegionKind::Face, None, Some(&detected));
        let stated = |x: &str| parse_sidecar(x, crate::crs::Target::Rendered).unwrap().regions;

        // the file had a readable face; the photo has none left, or only the detector's boxes: an empty list
        for left in [vec![], vec![det()]] {
            let path = scratch("cleared");
            std::fs::write(&path, sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Ann"))], &[])).unwrap();
            let mut p = photo();
            p.meta.regions = left.clone();
            let x = save_over(&path, &p);
            assert_eq!(stated(&x), Some(vec![]), "{left:?}: {x}");
            assert!(x.contains("photomechanic:ColorClass=\"1\""));
            // saving again leaves it as it is
            assert_eq!(save_over(&path, &p), x);
        }
        // a file with no list: none, with or without the detector's boxes
        for left in [vec![], vec![det()]] {
            let path = scratch("never");
            let mut p = photo();
            std::fs::write(&path, sidecar_packet(&p, &lightcraft_catalog::Catalog::new())).unwrap();
            p.meta.regions = left;
            let x = save_over(&path, &p);
            assert!(!x.contains("mwg-rs:Regions"), "{x}");
        }
        // a file stating an empty list keeps it
        let path = scratch("empty");
        std::fs::write(&path, sidecar_with(&[], &[])).unwrap();
        let x = save_over(&path, &photo());
        assert_eq!(stated(&x), Some(vec![]), "{x}");
        // a list LightCraft reads nothing from (pixel areas with no size): a save leaves it alone
        let path = scratch("unreadable");
        let old = sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Ann"))], &[]).replace("stArea:unit=\"normalized\"", "stArea:unit=\"pixel\"");
        std::fs::write(&path, &old).unwrap();
        assert_eq!(stated(&old), Some(vec![]), "the reader can't use pixel areas without a size");
        let x = save_over(&path, &photo());
        assert!(x.contains("stArea:unit=\"pixel\"") && x.contains("<mwg-rs:Name>Ann</mwg-rs:Name>"), "kept: {x}");
        // a catalog box is clipped to the photo; one with no area left (a coordinate that isn't a number, empty,
        // entirely off the photo, or infinite on the same side) counts as none, while one an infinite edge clips to
        // the photo's edge is written
        for bad in [
            region(f64::NAN, 0.1, 0.2, 0.2, lightcraft_meta::RegionKind::Face, Some("Nan"), None),
            region(0.3, 0.3, 0.3, 0.5, lightcraft_meta::RegionKind::Face, Some("Flat"), None),
            region(1.2, 1.2, 1.5, 1.5, lightcraft_meta::RegionKind::Face, Some("Off"), None),
            region(f64::NEG_INFINITY, 0.1, f64::INFINITY, 0.2, lightcraft_meta::RegionKind::Face, Some("Inf"), None),
            region(f64::INFINITY, 0.1, f64::INFINITY, 0.2, lightcraft_meta::RegionKind::Face, Some("BothInf"), None),
        ] {
            let path = scratch("bad");
            let mut p = photo();
            std::fs::write(&path, sidecar_packet(&p, &lightcraft_catalog::Catalog::new())).unwrap();
            p.meta.regions = vec![bad.clone()];
            let x = save_over(&path, &p);
            // (−∞..+∞ clips to the photo's width and is written: x 0..1, y as given)
            if bad.name.as_deref() == Some("Inf") {
                let r = stated(&x).unwrap_or_default();
                assert_eq!(r.len(), 1, "{x}");
                let g = r[0].rect;
                assert!([(g.x0, 0.0), (g.y0, 0.1), (g.x1, 1.0), (g.y1, 0.2)].iter().all(|(a, b)| (a - b).abs() < 1e-5), "{g:?}");
            } else {
                assert!(!x.contains("mwg-rs:Regions"), "{bad:?}: {x}");
            }
        }
    }

    /// An entry LightCraft can't read: a box in pixels in a list with no size, named "Pixel Box", with a field of a
    /// namespace of its own declared on the description (as another app would write it).
    const PIXEL_ENTRY: &str = r#"<rdf:li rdf:parseType="Resource"><mwg-rs:Area stArea:x="120" stArea:y="80" stArea:w="40" stArea:h="40" stArea:unit="pixel"/><mwg-rs:Type>Face</mwg-rs:Type><mwg-rs:Name>Pixel Box</mwg-rs:Name><other:note>kept as is &amp; untouched</other:note></rdf:li>"#;

    /// [`sidecar_with`] plus [`PIXEL_ENTRY`] at the end of its list.
    fn sidecar_with_pixel_entry(regions: &[(f64, f64, f64, f64, Option<&str>)]) -> String {
        sidecar_with(regions, &[])
            .replace("</rdf:Bag></mwg-rs:RegionList>", &format!("{PIXEL_ENTRY}</rdf:Bag></mwg-rs:RegionList>"))
            .replace("photomechanic:ColorClass", "xmlns:other=\"http://example.com/other/\" photomechanic:ColorClass")
    }

    /// The region entries a sidecar has, readable or not, by name.
    fn entry_names(x: &str) -> Vec<String> {
        let d = lightcraft_meta::parse_xmp(x).unwrap();
        d.values
            .get("mwg-rs:Regions")
            .and_then(|r| r.field("mwg-rs:RegionList"))
            .map(|l| l.items().iter().map(|i| i.field("mwg-rs:Name").and_then(|n| n.text()).unwrap_or("").to_string()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn entries_lightcraft_cant_read_are_kept_when_the_list_is_written() {
        use lightcraft_meta::RegionKind::Face;
        let detected = format!("{}YuNet 2023mar", crate::cmd::face_detect::MARK);
        let path = scratch("pixel-entry");
        std::fs::write(&path, sidecar_with_pixel_entry(&[(0.5, 0.5, 0.2, 0.2, Some("Ann"))])).unwrap();
        // as imported: Ann (the pixel box can't be read), and a face the detector found
        let mut p = photo();
        merge_into(&mut p, &parse_sidecar(&std::fs::read_to_string(&path).unwrap(), crate::crs::Target::Rendered).unwrap(), &[], "now");
        assert_eq!(p.meta.regions.len(), 1);
        p.meta.regions.push(region(0.05, 0.05, 0.15, 0.15, Face, None, Some(&detected)));

        // naming the detected face writes the list: Ann, the new face, and the pixel box as it was
        p.meta.regions[1].name = Some("Bob".into());
        let x = save_over(&path, &p);
        assert_eq!(entry_names(&x), ["Ann", "Bob", "Pixel Box"], "{x}");
        assert!(x.contains("stArea:x=\"120\"") && x.contains("stArea:unit=\"pixel\"") && x.contains("kept as is &amp; untouched"), "{x}");
        // its boxes in pixels had no size to go by and still have none (the photo's would give them one)
        assert!(!x.contains("AppliedToDimensions"), "{x}");
        // still readable: the catalog's two, nothing else
        let read: Vec<Option<String>> =
            parse_sidecar(&x, crate::crs::Target::Rendered).unwrap().regions.unwrap().into_iter().map(|r| r.name).collect();
        assert_eq!(read, [Some("Ann".to_string()), Some("Bob".to_string())]);
        // a second save changes nothing
        assert_eq!(save_over(&path, &p), x);

        // removing Ann, then Bob: the pixel box stays through both
        p.meta.regions.remove(0);
        assert_eq!(entry_names(&save_over(&path, &p)), ["Bob", "Pixel Box"]);
        p.meta.regions.clear();
        let x = save_over(&path, &p);
        assert_eq!(entry_names(&x), ["Pixel Box"], "{x}");
        assert!(x.contains("kept as is &amp; untouched"), "{x}");
        assert_eq!(parse_sidecar(&x, crate::crs::Target::Rendered).unwrap().regions, Some(vec![]));
        assert_eq!(save_over(&path, &p), x, "stable");
        // and a face named again joins it
        p.meta.regions.push(region(0.3, 0.3, 0.4, 0.4, Face, Some("Cy"), None));
        assert_eq!(entry_names(&save_over(&path, &p)), ["Cy", "Pixel Box"]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn boxes_go_upright_when_a_kept_pixel_entry_takes_the_lists_size_away() {
        use lightcraft_meta::Orientation::{Rotate90, Transpose, Transverse};
        let upright = lightcraft_meta::Rect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.6 };
        let read_back = |x: &str, o| {
            let sc = parse_sidecar(x, crate::crs::Target::Rendered).unwrap().with_orientation_known(Some(o), "/no/such/file");
            let mut q = photo();
            merge_into(&mut q, &sc, &[], "now");
            q.meta.regions.iter().find(|r| r.name.as_deref() == Some("Ann")).map(|r| r.rect).unwrap()
        };
        let near = |g: lightcraft_meta::Rect| [(g.x0, 0.1), (g.y0, 0.2), (g.x1, 0.3), (g.y1, 0.6)].iter().all(|(a, b)| (a - b).abs() < 1e-5);
        for o in [Transpose, Transverse, Rotate90] {
            let mut p = photo();
            p.meta.file_orientation = Some(o);
            p.meta.regions =
                vec![lightcraft_meta::Region { rect: upright, kind: lightcraft_meta::RegionKind::Face, name: Some("Ann".into()), description: None }];

            // a sidecar with a pixel box and no size: the list keeps having no size, so the boxes can't be in a frame
            // only the size tells (5, 7) and go upright; a rotation still says Lightroom's frame (6)
            let path = scratch("upright-fallback");
            std::fs::write(&path, sidecar_with_pixel_entry(&[])).unwrap();
            let x = save_over(&path, &p);
            assert!(!x.contains("AppliedToDimensions") && x.contains("stArea:unit=\"pixel\""), "{o:?}: {x}");
            assert!(near(read_back(&x, o)), "{o:?}: {:?} {x}", read_back(&x, o));
            assert_eq!(x.contains("<mwg-rs:Rotation>-1.57080<"), o == Rotate90, "{o:?}");
            assert_eq!(save_over(&path, &p), x, "{o:?}: stable");

            // with no pixel box to keep, the list has its size and 5, 7 are in the stored frame
            let path = scratch("stored-frame");
            std::fs::write(&path, sidecar_with(&[], &[])).unwrap();
            let x = save_over(&path, &p);
            assert!(x.contains("AppliedToDimensions"), "{o:?}: {x}");
            if o != Rotate90 {
                assert!(x.contains("<stDim:w>30</stDim:w>"), "{o:?}: stored size: {x}");
            }
            assert!(near(read_back(&x, o)), "{o:?}: {:?}", read_back(&x, o));
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    /// Review of #4512: a kept entry LightCraft can't read but that has a `mwg-rs:Rotation` makes readers take the
    /// whole list as marked by rotation, its size ignored. Boxes on an Exif 5 or 7 photo, which only that size would
    /// put in the stored frame, are written upright then.
    #[test]
    fn boxes_go_upright_when_a_kept_entry_has_a_rotation() {
        use lightcraft_meta::Orientation::{Transpose, Transverse};
        let upright = lightcraft_meta::Rect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.6 };
        let ann = |x: &str, o| {
            let sc = parse_sidecar(x, crate::crs::Target::Rendered).unwrap().with_orientation_known(Some(o), "/no/such/file");
            let mut q = photo();
            merge_into(&mut q, &sc, &[], "now");
            q.meta.regions.iter().find(|r| r.name.as_deref() == Some("Ann")).map(|r| r.rect).unwrap()
        };
        let near = |g: lightcraft_meta::Rect| [(g.x0, 0.1), (g.y0, 0.2), (g.x1, 0.3), (g.y1, 0.6)].iter().all(|(a, b)| (a - b).abs() < 1e-5);
        // a zero-width box (unreadable, so kept as it is), with or without a rotation of 0
        let with_entry = |rotation: bool| {
            let x = sidecar_with(&[(0.5, 0.5, 0.0, 0.2, None)], &[]);
            let end = "<mwg-rs:Type>Face</mwg-rs:Type></rdf:li>";
            if rotation { x.replacen(end, "<mwg-rs:Type>Face</mwg-rs:Type><mwg-rs:Rotation>0</mwg-rs:Rotation></rdf:li>", 1) } else { x }
        };
        for o in [Transpose, Transverse] {
            let mut p = photo();
            p.meta.file_orientation = Some(o);
            p.meta.regions =
                vec![lightcraft_meta::Region { rect: upright, kind: lightcraft_meta::RegionKind::Face, name: Some("Ann".into()), description: None }];

            let path = scratch("kept-rotation");
            std::fs::write(&path, with_entry(true)).unwrap();
            let x = save_over(&path, &p);
            assert!(x.contains("stArea:w=\"0\"") && x.contains("<mwg-rs:Rotation>0</mwg-rs:Rotation>"), "{o:?}: kept: {x}");
            assert_eq!(parse_sidecar(&x, crate::crs::Target::Rendered).unwrap().regions_drawn_on, None, "{o:?}: readers ignore the size");
            assert!(near(ann(&x, o)), "{o:?}: {:?} {x}", ann(&x, o));
            assert_eq!(save_over(&path, &p), x, "{o:?}: stable");

            // without the rotation the list's size tells the stored frame, which the boxes are written in
            let path = scratch("kept-no-rotation");
            std::fs::write(&path, with_entry(false)).unwrap();
            let x = save_over(&path, &p);
            assert!(x.contains("stArea:w=\"0\"") && x.contains("<stDim:w>30</stDim:w>"), "{o:?}: stored frame: {x}");
            assert!(near(ann(&x, o)), "{o:?}: {:?}", ann(&x, o));
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    #[test]
    fn a_kept_entry_keeps_its_size_when_the_list_had_one() {
        // an entry off the photo in a list with a size: unreadable, kept, and the list keeps its size when cleared
        let path = scratch("off-photo");
        let old = sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Ann")), (5.0, 5.0, 0.1, 0.1, Some("Off"))], &[]).replace(
            "<mwg-rs:RegionList>",
            "<mwg-rs:AppliedToDimensions stDim:w=\"300\" stDim:h=\"200\" stDim:unit=\"pixel\" xmlns:stDim=\"http://ns.adobe.com/xap/1.0/sType/Dimensions#\"/><mwg-rs:RegionList>",
        );
        std::fs::write(&path, &old).unwrap();
        let mut p = photo();
        merge_into(&mut p, &parse_sidecar(&old, crate::crs::Target::Rendered).unwrap(), &[], "now");
        assert_eq!(p.meta.regions.len(), 1, "Off can't be read");
        p.meta.regions.clear();
        let x = save_over(&path, &p);
        assert_eq!(entry_names(&x), ["Off"], "{x}");
        assert!(x.contains("<stDim:w>300</stDim:w>") && x.contains("<stDim:h>200</stDim:h>"), "{x}");
        assert_eq!(save_over(&path, &p), x, "stable");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_list_whose_unreadable_entries_cant_be_singled_out_is_left_as_it_is() {
        // LightCraft's reader takes a sidecar roxmltree won't parse (one with a DTD): the unreadable entry can't be
        // singled out, so rather than lose it the save leaves the file's list as it is
        let path = scratch("odd-list");
        let old = sidecar_with_pixel_entry(&[(0.5, 0.5, 0.2, 0.2, Some("Ann"))]).replace(
            "</rdf:Description>",
            "<Iptc4xmpExt:PersonInImage><rdf:Bag><rdf:li>Ann</rdf:li></rdf:Bag></Iptc4xmpExt:PersonInImage></rdf:Description>",
        );
        let odd = format!("<!DOCTYPE x:xmpmeta []>\n{old}");
        assert!(lightcraft_meta::parse_xmp(&odd).is_ok(), "LightCraft's reader takes it");
        assert!(unreadable_regions(&odd, &lightcraft_meta::parse_xmp(&odd).unwrap(), 1).is_none(), "roxmltree doesn't");
        let mut p = photo();
        // Ann renamed, or her box removed: either way the list and the names the file has stay together
        for regions in [vec![region(0.4, 0.4, 0.6, 0.6, lightcraft_meta::RegionKind::Face, Some("New"), None)], vec![]] {
            std::fs::write(&path, &odd).unwrap();
            p.meta.regions = regions;
            let (x, _, _) = contents_over(&path, sidecar_packet(&p, &lightcraft_catalog::Catalog::new())).unwrap();
            assert_eq!(entry_names(&x), ["Ann", "Pixel Box"], "the file's list is left: {x}");
            assert_eq!(people_in(&x), ["Ann"], "and the names that go with it: {x}");
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// The `Iptc4xmpExt:PersonInImage` names a packet lists.
    fn people_in(x: &str) -> Vec<String> {
        let d = lightcraft_meta::parse_xmp(x).unwrap();
        d.values.get("Iptc4xmpExt:PersonInImage").map(|v| v.items().iter().filter_map(|i| i.text().map(str::to_string)).collect()).unwrap_or_default()
    }

    #[test]
    fn a_box_too_small_to_write_takes_its_name_with_it() {
        use lightcraft_meta::RegionKind::Face;
        let mut p = photo();
        // narrower than the six decimals a box is written with: it would be written as 0 wide, and dropped on reading
        p.meta.regions = vec![region(0.25, 0.2, 0.2500004, 0.4, Face, Some("Tiny"), None), region(0.5, 0.5, 0.6, 0.6, Face, Some("Ann"), None)];
        let x = sidecar_packet(&p, &lightcraft_catalog::Catalog::new());
        assert_eq!((entry_names(&x), people_in(&x)), (vec!["Ann".to_string()], vec!["Ann".to_string()]), "{x}");
    }

    #[test]
    fn names_are_listed_once_as_written() {
        use lightcraft_meta::RegionKind::Face;
        let mut p = photo();
        // a control character XML can't carry is dropped: "a\u{1}b" is written "ab", and a name of nothing else isn't one
        p.meta.regions = vec![
            region(0.1, 0.1, 0.2, 0.2, Face, Some("a\u{1}b"), None),
            region(0.3, 0.3, 0.4, 0.4, Face, Some("ab"), None),
            region(0.5, 0.5, 0.6, 0.6, Face, Some("\u{2}"), None),
        ];
        let x = sidecar_packet(&p, &lightcraft_catalog::Catalog::new());
        assert_eq!(people_in(&x), ["ab"], "{x}");
        assert_eq!(entry_names(&x), ["ab", "ab", ""], "{x}");
    }

    #[test]
    fn a_person_typed_in_elsewhere_stays_when_a_pet_has_the_same_name() {
        let path = scratch("pet-name");
        let old =
            sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Rex"))], &["Rex"]).replace("<mwg-rs:Type>Face</mwg-rs:Type>", "<mwg-rs:Type>Pet</mwg-rs:Type>");
        std::fs::write(&path, &old).unwrap();
        let mut p = photo();
        merge_into(&mut p, &parse_sidecar(&old, crate::crs::Target::Rendered).unwrap(), &[], "now");
        assert_eq!(p.meta.regions[0].kind, lightcraft_meta::RegionKind::Pet);
        assert_eq!(people_in(&save_over(&path, &p)), ["Rex"]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn boxes_in_pixels_of_another_size_keep_the_files_list() {
        // a box in pixels off a 300 × 200 photo: unreadable, and on the photo if the list took a 600 × 400 size
        let path = scratch("pixels-resized");
        let off = r#"<rdf:li rdf:parseType="Resource"><mwg-rs:Area stArea:x="450" stArea:y="80" stArea:w="40" stArea:h="40" stArea:unit="pixel"/><mwg-rs:Type>Face</mwg-rs:Type><mwg-rs:Name>Off</mwg-rs:Name></rdf:li>"#;
        let old = sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Ann"))], &["Ann"])
            .replace("</rdf:Bag></mwg-rs:RegionList>", &format!("{off}</rdf:Bag></mwg-rs:RegionList>"))
            .replace(
                "<mwg-rs:RegionList>",
                "<mwg-rs:AppliedToDimensions stDim:w=\"300\" stDim:h=\"200\" stDim:unit=\"pixel\" xmlns:stDim=\"http://ns.adobe.com/xap/1.0/sType/Dimensions#\"/><mwg-rs:RegionList>",
            );
        std::fs::write(&path, &old).unwrap();
        let mut p = photo();
        (p.width, p.height) = (600, 400);
        p.meta.regions = vec![region(0.1, 0.1, 0.2, 0.2, lightcraft_meta::RegionKind::Face, Some("New"), None)];
        let x = save_over(&path, &p);
        assert_eq!((entry_names(&x), people_in(&x)), (vec!["Ann".to_string(), "Off".to_string()], vec!["Ann".to_string()]), "{x}");
        let read: Vec<String> =
            parse_sidecar(&x, crate::crs::Target::Rendered).unwrap().regions.unwrap_or_default().into_iter().filter_map(|r| r.name).collect();
        assert_eq!(read, ["Ann"], "Off stays off the photo");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_kept_entry_keeps_the_namespaces_its_fields_had() {
        // an entry off the photo (kept as written) with a field in `p` as the description binds it, then a field
        // binding `p` again for itself
        let path = scratch("rebound-prefix");
        let old = sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Ann")), (5.0, 5.0, 0.1, 0.1, Some("Off"))], &[])
            .replace(
                "<mwg-rs:Name>Off</mwg-rs:Name>",
                "<mwg-rs:Name>Off</mwg-rs:Name><p:a>outer</p:a><p:b xmlns:p=\"urn:inner\">inner</p:b><q:c>own</q:c>",
            )
            .replace("photomechanic:ColorClass", "xmlns:p=\"urn:outer\" photomechanic:ColorClass");
        // and one in `q`, which the entry itself binds, with spaces round the `=`
        let (before, entry) = old.split_at(old.rfind("<rdf:li").unwrap());
        let old = format!("{before}{}", entry.replacen("<rdf:li", "<rdf:li xmlns:q = 'urn:q'", 1));
        std::fs::write(&path, &old).unwrap();
        let mut p = photo();
        p.meta.regions = vec![region(0.1, 0.1, 0.2, 0.2, lightcraft_meta::RegionKind::Face, Some("New"), None)];
        let x = save_over(&path, &p);
        assert_eq!(entry_names(&x), ["New", "Off"], "{x}");
        let doc = roxmltree::Document::parse(&x).unwrap();
        let ns = |text: &str| doc.descendants().find(|n| n.is_element() && n.text() == Some(text)).and_then(|n| n.tag_name().namespace());
        assert_eq!((ns("outer"), ns("inner"), ns("own")), (Some("urn:outer"), Some("urn:inner"), Some("urn:q")), "{x}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn reading_back_keeps_the_detectors_boxes_but_not_on_a_face_the_file_has() {
        let detected = format!("{}YuNet 2023mar", crate::cmd::face_detect::MARK);
        let mut p = photo();
        p.meta.regions = vec![
            // the same face as the file's Ann (named in another library)
            region(0.41, 0.41, 0.6, 0.6, lightcraft_meta::RegionKind::Face, None, Some(&detected)),
            // a face the file doesn't have
            region(0.05, 0.05, 0.15, 0.15, lightcraft_meta::RegionKind::Face, None, Some(&detected)),
            // a box another app drew, gone from the file now
            region(0.7, 0.7, 0.9, 0.9, lightcraft_meta::RegionKind::Face, None, None),
        ];
        let sc = parse_sidecar(&sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Ann"))], &[]), crate::crs::Target::Rendered).unwrap();
        merge_into(&mut p, &sc, &[], "now");
        let got: Vec<(Option<&str>, f64)> = p.meta.regions.iter().map(|r| (r.name.as_deref(), r.rect.x0)).collect();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got[0].0, Some("Ann"));
        assert!((got[1].1 - 0.05).abs() < 1e-9, "{got:?}");
    }

    /// A random box: one in ten is odd. It hangs off an edge (written clipped), or has no area left after clipping
    /// (a coordinate that isn't a number, empty, entirely off the photo: not written).
    fn box_at(next: &mut impl FnMut(usize) -> usize) -> lightcraft_meta::Rect {
        if next(10) == 0 {
            match next(4) {
                0 => lightcraft_meta::Rect { x0: f64::NAN, y0: 0.1, x1: 0.2, y1: 0.3 },
                1 => lightcraft_meta::Rect { x0: 0.5, y0: 0.5, x1: 0.5, y1: 0.9 },
                2 => lightcraft_meta::Rect { x0: 1.1, y0: 1.1, x1: 1.4, y1: 1.4 },
                _ => lightcraft_meta::Rect { x0: -0.2, y0: 0.9, x1: 0.1, y1: 1.3 },
            }
        } else {
            let (x, y) = (next(80) as f64 / 100.0, next(80) as f64 / 100.0);
            lightcraft_meta::Rect { x0: x, y0: y, x1: x + 0.02 + next(18) as f64 / 100.0, y1: y + 0.02 + next(18) as f64 / 100.0 }
        }
    }

    #[test]
    fn a_detector_box_gives_way_at_an_intersection_over_union_of_one_half() {
        let detected = format!("{}YuNet 2023mar", crate::cmd::face_detect::MARK);
        // the file's face: 0.2 × 0.2 at (0.4, 0.4)
        let sc = parse_sidecar(&sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Ann"))], &[]), crate::crs::Target::Rendered).unwrap();
        // the same size, moved right: 60 % of each box in common is IoU 0.12·0.2 / (2·0.04 − 0.024) ≈ 0.43 (kept);
        // 70 % is 0.14·0.2 / (0.08 − 0.028) ≈ 0.54 (dropped)
        for (shift, kept) in [(0.08, true), (0.06, false), (0.0, false), (0.2, true)] {
            let mut p = photo();
            p.meta.regions = vec![region(0.4 + shift, 0.4, 0.6 + shift, 0.6, lightcraft_meta::RegionKind::Face, None, Some(&detected))];
            merge_into(&mut p, &sc, &[], "now");
            assert_eq!(p.meta.regions.len(), if kept { 2 } else { 1 }, "shift {shift}: {:?}", p.meta.regions);
        }
    }

    /// Hundreds of random edits, each saved over the last sidecar: the file always says exactly what the catalog
    /// would write, reading it back gives the catalog's boxes, the names typed elsewhere survive, and a second save
    /// changes nothing. Bad boxes, odd names and clears included.
    #[test]
    fn random_edits_keep_the_sidecar_and_the_catalog_in_step() {
        use lightcraft_meta::RegionKind::{Face, Pet};
        let detected = format!("{}YuNet 2023mar", crate::cmd::face_detect::MARK);
        let names = [
            "Ann",
            "ann",
            "Mimì",
            "A & B <c> \"d\" 'e'",
            "  Padded  ",
            "",
            "   ",
            "x,y]z|{w}",
            "Ünïcödé 名前",
            "a\u{1}b",
            "Rodolfo [tenor]",
            "Very Long Name Very Long Name Very Long Name Very Long Name Very Long Name Very Long Name",
        ];
        // eight runs by default; LC_REGION_FUZZ_RUNS=n for more
        let runs: u64 = std::env::var("LC_REGION_FUZZ_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(8);
        for run in 0..runs {
            let mut seed: u64 = 0x5eed_1234_abcd ^ run.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut next = move |n: usize| -> usize {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((seed >> 33) as usize) % n.max(1)
            };
            let path = scratch(&format!("random-{run}"));
            // start from a sidecar another app wrote: a named face and a name typed in elsewhere
            let start = sidecar_with(&[(0.5, 0.5, 0.2, 0.2, Some("Lightroom Face"))], &["Typed Elsewhere", "Lightroom Face"])
                .replace("</rdf:Bag></mwg-rs:RegionList>", &format!("{PIXEL_ENTRY}</rdf:Bag></mwg-rs:RegionList>"))
                .replace("photomechanic:ColorClass", "xmlns:other=\"http://example.com/other/\" photomechanic:ColorClass");
            std::fs::write(&path, start).unwrap();
            let mut p = photo();
            merge_into(&mut p, &parse_sidecar(&std::fs::read_to_string(&path).unwrap(), crate::crs::Target::Rendered).unwrap(), &[], "now");
            let clean = |n: &str| n.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_string();
            let mut had_regions = true;
            for step in 0..400 {
                let n = p.meta.regions.len();
                match next(8) {
                    0 => {
                        let rect = box_at(&mut next);
                        let kind = if next(8) == 0 { Pet } else { Face };
                        p.meta.regions.push(lightcraft_meta::Region { rect, kind, name: Some(names[next(names.len())].into()), description: None });
                    }
                    1 => {
                        let rect = box_at(&mut next);
                        p.meta.regions.push(lightcraft_meta::Region { rect, kind: Face, name: None, description: Some(detected.clone()) });
                    }
                    2 if n > 0 => p.meta.regions[next(n)].name = Some(names[next(names.len())].into()),
                    3 if n > 0 => p.meta.regions[next(n)].name = None,
                    4 if n > 0 => {
                        p.meta.regions.remove(next(n));
                    }
                    5 if n > 0 => {
                        let from = p.meta.regions[next(n)].name.clone();
                        let to = names[next(names.len())];
                        for r in &mut p.meta.regions {
                            if r.name == from {
                                r.name = Some(to.into());
                            }
                        }
                    }
                    6 => p.meta.regions.clear(),
                    _ => p.rating = next(6) as u8, // a save that changes no region
                }

                let x = save_over(&path, &p);
                let sc = parse_sidecar(&x, crate::crs::Target::Rendered).unwrap();
                let want: Vec<&lightcraft_meta::Region> = file_regions(&p);
                // the file's list is exactly what the catalog writes (or an empty one once it had regions)
                match &sc.regions {
                    Some(got) => {
                        assert_eq!(got.len(), want.len(), "run {run} step {step}: {x}");
                        for (g, w) in got.iter().zip(&want) {
                            let wr = w.rect.intersect(&lightcraft_meta::Rect::UNIT);
                            assert!(
                                [(g.rect.x0, wr.x0), (g.rect.y0, wr.y0), (g.rect.x1, wr.x1), (g.rect.y1, wr.y1)]
                                    .iter()
                                    .all(|(a, b)| (a - b).abs() < 1e-5),
                                "run {run} step {step}: {g:?} vs {w:?}"
                            );
                            let wn = w.name.as_deref().map(clean).filter(|n| !n.is_empty());
                            assert_eq!(g.name.as_deref().map(str::trim), wn.as_deref(), "run {run} step {step}");
                            assert_eq!(g.kind, w.kind, "run {run} step {step}");
                        }
                    }
                    None => assert!(want.is_empty() && !had_regions, "run {run} step {step}: list missing: {x}"),
                }
                had_regions |= sc.regions.as_ref().is_some_and(|r| !r.is_empty());
                // the entry LightCraft can't read is there, last, every time
                assert_eq!(entry_names(&x).last().map(String::as_str), Some("Pixel Box"), "run {run} step {step}: {x}");
                assert_eq!(entry_names(&x).len(), want.len() + 1, "run {run} step {step}");
                assert!(x.contains("kept as is &amp; untouched"), "run {run} step {step}");
                // the names on the faces, each once, then the one typed elsewhere
                let d = lightcraft_meta::parse_xmp(&x).unwrap();
                let people: Vec<String> = d
                    .values
                    .get("Iptc4xmpExt:PersonInImage")
                    .map(|v| v.items().iter().filter_map(|i| i.text().map(str::to_string)).collect())
                    .unwrap_or_default();
                let mut expect: Vec<String> = Vec::new();
                for r in file_regions(&p).into_iter().filter(|r| r.kind == Face) {
                    let n = clean(r.name.as_deref().unwrap_or(""));
                    if !n.is_empty() && !expect.iter().any(|e| e.to_lowercase() == n.to_lowercase()) {
                        expect.push(n);
                    }
                }
                if !expect.iter().any(|e| e.to_lowercase() == "typed elsewhere") {
                    expect.push("Typed Elsewhere".into());
                }
                let people: Vec<String> = people.iter().map(|n| clean(n)).collect();
                assert_eq!(people, expect, "run {run} step {step}: {x}");
                // reading the file back gives the catalog's boxes: the written ones, then the detector's not on a written face
                let mut q = p.clone();
                merge_into(&mut q, &sc, &[], "now");
                let written = want.len();
                assert!(q.meta.regions.len() >= written, "run {run} step {step}");
                for d in &q.meta.regions[written..] {
                    assert!(is_detected(d) && d.name.as_deref().is_none_or(|n| n.trim().is_empty()), "run {run} step {step}: {d:?}");
                }
                // and a second save changes nothing
                assert_eq!(save_over(&path, &p), x, "run {run} step {step}: not stable");
            }
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    #[test]
    fn a_save_takes_the_orientation_from_the_catalog_and_never_reads_the_file() {
        let mut p = photo();
        p.meta.regions = vec![region(0.1, 0.2, 0.3, 0.6, lightcraft_meta::RegionKind::Face, Some("Ann"), None)];
        // no file at the photo's path: the catalog's orientation is enough
        p.meta.file_orientation = Some(lightcraft_meta::Orientation::Rotate90);
        assert!(sidecar_packet(&p, &lightcraft_catalog::Catalog::new()).contains("<mwg-rs:Rotation>-1.57080</mwg-rs:Rotation>"));
        // a turned file the catalog knows nothing about: not read, the boxes are written upright
        let dir = std::env::temp_dir().join(format!("lc-no-read-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.jpg");
        let img = lightcraft_raster::Rgba8::from_fn(32, 24, |_, _| [1, 2, 3, 255]);
        let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
            orientation: Some(lightcraft_meta::Orientation::Rotate90),
            ..Default::default()
        });
        let bytes = lightcraft_codecs::encode_jpeg(
            &lightcraft_codecs::EncodeImage::rgba8(&img),
            90,
            Default::default(),
            &lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() },
        )
        .unwrap();
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(upright_orientation(&file.to_string_lossy(), u64::MAX).kept, Some(lightcraft_meta::Orientation::Rotate90));
        p.source = Source::File { path: file.to_string_lossy().into() };
        p.meta.file_orientation = None;
        assert!(!sidecar_packet(&p, &lightcraft_catalog::Catalog::new()).contains("<mwg-rs:Rotation>-1.57080<"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_image_that_fails_to_read_is_unreadable_not_a_missing_packet() {
        // an image that opens but can't be read: unreadable, so no orientation-only update reports it read
        let dir = std::env::temp_dir().join(format!("lc-jpeg-unreadable-{}", std::process::id()));
        let fake = dir.join("a.jpg");
        std::fs::create_dir_all(&fake).unwrap();
        let lookup = SidecarLookup { naming: SidecarNaming::Stem, owns_stem: true, region_frame: Default::default() };
        assert!(read_packet(&fake.to_string_lossy(), MediaKind::Image, lookup).is_err(), "a directory opened as a JPEG");
        // a clean scan without a packet stays a missing packet
        let plain = dir.join("b.jpg");
        std::fs::write(&plain, [0xff, 0xd8, 0xff, 0xd9]).unwrap();
        let lookup = SidecarLookup { naming: SidecarNaming::Stem, owns_stem: true, region_frame: Default::default() };
        assert_eq!(read_packet(&plain.to_string_lossy(), MediaKind::Image, lookup), Ok(None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_orientation_backfill_reads_no_more_than_its_limit() {
        let dir = std::env::temp_dir().join(format!("lc-upright-limit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.jpg");
        let img = lightcraft_raster::Rgba8::from_fn(32, 24, |_, _| [1, 2, 3, 255]);
        let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
            orientation: Some(lightcraft_meta::Orientation::Rotate90),
            ..Default::default()
        });
        let bytes = lightcraft_codecs::encode_jpeg(
            &lightcraft_codecs::EncodeImage::rgba8(&img),
            90,
            Default::default(),
            &lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() },
        )
        .unwrap();
        std::fs::write(&file, &bytes).unwrap();
        let path = file.to_string_lossy();
        let turned = Some(lightcraft_meta::Orientation::Rotate90);
        assert_eq!(upright_orientation(&path, crate::read_file::MAX_MEDIA_BYTES), crate::files::Orientations { kept: turned, read_by: turned });
        // a file past the limit isn't read (nor held in memory) at all
        assert_eq!(upright_orientation(&path, bytes.len() as u64 - 1), crate::files::Orientations::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exports_carry_no_regions() {
        let mut p = photo();
        p.meta.regions = vec![region(0.1, 0.2, 0.3, 0.5, lightcraft_meta::RegionKind::Face, Some("Ann"), None)];
        let x = sidecar_packet_with(&p, &lightcraft_catalog::Catalog::new(), false, None, crate::export::MetadataPolicy::All);
        assert!(!x.contains("mwg-rs:Regions>") && !x.contains("PersonInImage>"), "{x}");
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
