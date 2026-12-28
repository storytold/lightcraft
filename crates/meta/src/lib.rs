//! Photo metadata for LightCraft: EXIF (TIFF/raw files, JPEG APP1, PNG `eXIf`, WebP `EXIF`, HEIF items), XMP packets
//! (read + write, standard namespaces plus our own `lc:` namespace) and basic IPTC-IIM.
//!
//! Entry points:
//! - [`read_exif`] — a TIFF-structured Exif block → [`Metadata`]; [`from_tiff`] for an already parsed stream.
//! - [`embedded`] / [`jpeg_segments`] / [`png_chunks`] / [`webp_chunks`] — locate Exif / XMP / ICC / IPTC blocks.
//! - [`parse_xmp`] / [`write_xmp`] — XMP packets (interchange fields + the opaque `lc:settings` JSON).
//! - [`parse_iptc`] — IPTC-IIM record 2 datasets.
//! - [`parse_gpx`] — GPS track logs (GPX) for geotagging by capture time.
//! - [`extract`] — all of the above for a whole file (JPEG, PNG, WebP, TIFF/DNG/raw, PSD/PSB, Canon CR3,
//!   HEIF/HEIC/AVIF).
//! - [`cr3`] — the Canon CR3 container (metadata blocks, XMP, the JPEG and raw tracks).
//! - [`heif`] — the HEIF/HEIC/AVIF container's Exif and XMP items (no HEVC decoder needed).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod convert;
mod exif;
pub mod focus;
pub mod heif;
mod iptc;
pub mod mrw;
mod psd;
mod xmp;

pub use craft_metadata::DateTime;
pub use craft_metadata::cr3;
pub use craft_metadata::{Embedded, jpeg_segments, png_chunks, webp_chunks};
pub use craft_metadata::{Flash, Gps, RegionKind};
pub use craft_metadata::{GpxError, Match, TrackPoint, Tracklog, parse_gpx};
pub use craft_metadata::{TagRow, tag_rows};

/// Collect all EXIF/TIFF tag rows from a file (including PSD/PSB and HEIF containers).
pub fn file_tag_rows(bytes: &[u8]) -> Vec<TagRow> {
    if bytes.starts_with(b"8BPS") || heif::is_heif(bytes) {
        let Some(exif) = embedded(bytes).exif else { return Vec::new() };
        let data = strip_exif_header(&exif);
        return craft_tiff::Tiff::parse(data).map(|t| tag_rows(&t)).unwrap_or_default();
    }
    craft_metadata::file_tag_rows(bytes)
}

/// The orientation the Exif in `bytes` states in its first IFD, leaving out one only an XMP packet states: the photo
/// is shown by the Exif alone ([`extract`] still reports the XMP's).
pub fn exif_orientation(bytes: &[u8]) -> Option<Orientation> {
    embedded(bytes).exif.as_deref().and_then(exif::ifd0_orientation)
}

/// Sniff the container and collect its metadata blocks. Unknown containers yield an empty result.
pub fn embedded(bytes: &[u8]) -> Embedded {
    if bytes.starts_with(b"8BPS") {
        return psd::parse(bytes).unwrap_or_default();
    }
    if heif::is_heif(bytes) {
        return heif::metadata(bytes);
    }
    craft_metadata::embedded(bytes)
}
pub use exif::{from_tiff, read_exif, strip_exif_header, try_read_exif, try_read_exif_with, write_exif};
pub use focus::FocusPoint;
pub use iptc::parse_iptc;
pub use lightcraft_geom::{Orientation, Rect};
pub use xmp::{CRS_NS, LC_NS, RegionFrame, XmpData, XmpError, XmpValue, parse_xmp, write_xmp, write_xmp_lc};

/// Which properties [`merge_xmp`] takes from the fresh packet.
#[derive(Clone, Copy, Debug, Default)]
pub struct MergeRules<'a> {
    /// Always replaced: removed from the existing packet, written from the fresh one if stated.
    pub owned: &'a [&'a str],
    /// Replaced only when the fresh packet states them; otherwise the existing value stays.
    pub owned_if_present: &'a [&'a str],
}

/// Merge `fresh` into `existing` following `rules`.
pub fn merge_xmp(existing: &str, fresh: &str, rules: MergeRules) -> Result<String, XmpError> {
    let namespaces = [craft_metadata::XmpNamespace { prefix: "lc", uri: LC_NS }];
    craft_metadata::merge_xmp(
        existing,
        fresh,
        craft_metadata::MergeRules { owned: rules.owned, owned_if_present: rules.owned_if_present, namespaces: &namespaces },
    )
}

use serde::{Deserialize, Serialize};

/// A named region of interest on a photo (MWG Region Guidelines, `mwg-rs:Regions`): most often a face,
/// drawn by Lightroom, digiKam, Picasa or similar tools. Read-only for now — LightCraft does not write
/// regions yet (see `docs/xmp-interop.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Region {
    /// Normalized to the image's full, oriented frame (`Metadata::width`/`height`), y-down, 0..1 on
    /// both axes — MWG's own convention, and what `AppliedToDimensions` areas are converted to.
    pub rect: Rect,
    pub kind: RegionKind,
    /// `mwg-rs:Name` (e.g. the person's name).
    pub name: Option<String>,
    pub description: Option<String>,
    /// Names the user said are not this face's (compared like people: trimmed, ignoring capitalization), so they are
    /// never suggested for it again. Catalog only: never written to a sidecar or a file, carried over a metadata
    /// re-read ([`carry_rejections`]), and read as none from a catalog written before the field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejected: Vec<String>,
}

impl Region {
    /// Whether `name` is one of the names rejected for this face (trimmed, ignoring capitalization).
    pub fn rejects(&self, name: &str) -> bool {
        let key = name.trim().to_lowercase();
        self.rejected.iter().any(|r| r.trim().to_lowercase() == key)
    }
}

/// Keep the rejections of the regions that `new` is about to replace (a metadata re-read, a new face detection): each
/// region of `new` that is the same box as one of `old` (intersection over union of at least a half) takes that region's
/// rejections, when it has none of its own. Boxes are paired over all regions, the most alike first, so an unchanged box
/// is its old self before a box beside it can be, whether or not anything was rejected for it. Rejections live in the
/// catalog only, so neither a file nor the detector states them. The name a region of `new` has is not carried as a
/// rejection, as naming a face drops it: no face is both named and rejected as the same person.
pub fn carry_rejections(old: &[Region], new: &mut [Region]) {
    if old.iter().all(|o| o.rejected.is_empty()) {
        return;
    }
    // Taking the most alike pair of all, again and again, is the same as pairing any two boxes that are each other's
    // most alike among those left: no pair more alike has either of them. So the pairs are found by going from a box to
    // the one it is most like, and on from there, until two point at each other. Every step is one look through a list,
    // and no list of pairs is kept: thousands of boxes on one place have millions of them.
    let (mut old_left, mut new_left) = (vec![true; old.len()], vec![true; new.len()]);
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    // boxes of `old` and `new` in turn, each the most alike to the one before it
    let mut path: Vec<usize> = Vec::new();
    for start in 0..old.len() {
        if old_left[start] {
            path.push(start);
        }
        while let Some(&at) = path.last() {
            let of_old = path.len() % 2 == 1;
            let next = if of_old {
                most_alike(new, &new_left, &old[at].kind, |n| overlap(&old[at].rect, n))
            } else {
                most_alike(old, &old_left, &new[at].kind, |o| overlap(o, &new[at].rect))
            };
            let before = path.len().checked_sub(2).map(|i| path[i]);
            match next {
                Some(next) if before == Some(next) => {
                    let (i, j) = if of_old { (at, next) } else { (next, at) };
                    (old_left[i], new_left[j]) = (false, false);
                    pairs.push((i, j));
                    path.truncate(path.len() - 2);
                }
                Some(next) => path.push(next),
                None => {
                    // like nothing that is left, now or later
                    if of_old {
                        old_left[at] = false;
                    } else {
                        new_left[at] = false;
                    }
                    path.pop();
                }
            }
        }
    }
    for (i, j) in pairs {
        if new[j].rejected.is_empty() {
            new[j].rejected = old[i].rejected.clone();
            if let Some(name) = new[j].name.as_deref().map(|n| n.trim().to_lowercase()) {
                new[j].rejected.retain(|r| r.trim().to_lowercase() != name);
            }
        }
    }
}

/// The box among those of `regions` that are `left` and of this `kind` that `alike` rates highest, the first of equals.
/// `None` when none is at least half alike.
fn most_alike(regions: &[Region], left: &[bool], kind: &RegionKind, alike: impl Fn(&Rect) -> f64) -> Option<usize> {
    let mut best: Option<(f64, usize)> = None;
    for (i, region) in regions.iter().enumerate().filter(|(i, r)| left[*i] && r.kind == *kind) {
        let alike = alike(&region.rect);
        if alike >= 0.5 && best.is_none_or(|(most, _)| alike > most) {
            best = Some((alike, i));
        }
    }
    best.map(|(_, i)| i)
}

/// Intersection over union of two boxes (0 when they do not meet, or either is not a box).
fn overlap(a: &Rect, b: &Rect) -> f64 {
    let w = (a.x1.min(b.x1) - a.x0.max(b.x0)).max(0.0);
    let h = (a.y1.min(b.y1) - a.y0.max(b.y0)).max(0.0);
    let inter = w * h;
    let area = |r: &Rect| ((r.x1 - r.x0) * (r.y1 - r.y0)).max(0.0);
    let union = area(a) + area(b) - inter;
    if union > 0.0 && inter.is_finite() { inter / union } else { 0.0 }
}

macro_rules! fill {
    ($self:ident, $o:ident, $($f:ident),*) => { $( if $self.$f.is_none() { $self.$f = $o.$f.clone(); } )* };
}
macro_rules! overlay {
    ($self:ident, $o:ident, $($f:ident),*) => { $( if $o.$f.is_some() { $self.$f = $o.$f.clone(); } )* };
}

/// What was shot on a film photo, kept in LightCraft's own XMP namespace (`lc:filmStock`, `lc:filmCamera`,
/// `lc:filmLens`): no standard property names these. Exif `Make`, `Model` and `LensModel` name the device that made
/// the file. An export that writes the film camera into `Model` and `LensModel` keeps the device it replaced in
/// `scan_camera` and `scan_lens` (`lc:scanCamera`, `lc:scanLens`), so reading the file back restores them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilmNotes {
    pub stock: Option<String>,
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub scan_camera: Option<String>,
    pub scan_lens: Option<String>,
    /// The makers of the replaced camera and lens (`lc:scanMake`, `lc:scanLensMake`), kept apart as the catalog keeps them.
    pub scan_make: Option<String>,
    pub scan_lens_make: Option<String>,
}

impl FilmNotes {
    /// The `lc:` properties these notes are written as: the name after `lc:` and the text, for the ones set. The
    /// `scan*` ones are written when set to an empty text too: that records the replaced device had no such field,
    /// so a re-import does not take the film camera written in its place for the device.
    pub fn properties(&self) -> Vec<(&'static str, &str)> {
        let notes = [("filmStock", &self.stock), ("filmCamera", &self.camera), ("filmLens", &self.lens)];
        let scanner =
            [("scanCamera", &self.scan_camera), ("scanLens", &self.scan_lens), ("scanMake", &self.scan_make), ("scanLensMake", &self.scan_lens_make)];
        notes
            .into_iter()
            .filter_map(|(name, text)| text.as_deref().filter(|t| !t.trim().is_empty()).map(|t| (name, t)))
            .chain(scanner.into_iter().filter_map(|(name, text)| text.as_deref().map(|t| (name, t.trim()))))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Fill every unset member from `other`, keeping the ones already set.
    fn fill_missing(&mut self, other: &FilmNotes) {
        fill!(self, other, stock, camera, lens, scan_camera, scan_lens, scan_make, scan_lens_make);
    }
}

/// Everything LightCraft shows or searches about a photo. All fields are optional; unknown = `None`/empty.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Metadata {
    // camera
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial_number: Option<String>,
    pub software: Option<String>,
    // lens
    pub lens_make: Option<String>,
    pub lens_model: Option<String>,
    pub lens_serial_number: Option<String>,
    /// Min/max focal length (mm) and min/max f-number at those, as in Exif `LensSpecification`.
    pub lens_spec: Option<[f64; 4]>,
    // capture
    pub capture_time: Option<DateTime>,
    /// Seconds.
    pub exposure_time: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    /// Millimetres.
    pub focal_length: Option<f64>,
    pub focal_length_35mm: Option<f64>,
    pub flash: Option<Flash>,
    /// EV.
    pub exposure_bias: Option<f64>,
    /// Exif `ExposureProgram` code.
    pub exposure_program: Option<u16>,
    /// Exif `MeteringMode` code.
    pub metering_mode: Option<u16>,
    /// Exif `WhiteBalance` (0 auto, 1 manual).
    pub white_balance: Option<u16>,
    pub orientation: Option<Orientation>,
    pub gps: Option<Gps>,
    /// Pixel dimensions as recorded (not oriented).
    pub width: Option<u32>,
    pub height: Option<u32>,
    // descriptive / user
    pub artist: Option<String>,
    pub copyright: Option<String>,
    /// Copyright status (`xmpRights:Marked`): `true` = copyrighted, `false` = public domain, `None` = unknown.
    pub copyright_marked: Option<bool>,
    /// Rights usage terms (`xmpRights:UsageTerms`).
    pub usage_terms: Option<String>,
    /// Copyright info URL (`xmpRights:WebStatement`).
    pub copyright_url: Option<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    /// Accessibility text (`Iptc4xmpCore:AltTextAccessibility`).
    pub alt_text: Option<String>,
    /// Long accessibility description (`Iptc4xmpCore:ExtDescrAccessibility`).
    pub extended_description: Option<String>,
    /// Place within the city (`Iptc4xmpCore:Location`).
    pub sublocation: Option<String>,
    /// `photoshop:City`, `photoshop:State`, `photoshop:Country`.
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    pub keywords: Vec<String>,
    /// Hierarchical keywords, `|`-separated paths (`lr:hierarchicalSubject` convention).
    pub hierarchical_keywords: Vec<String>,
    /// -1 = rejected, 0 = unrated, 1..=5 stars.
    pub rating: Option<i8>,
    /// Colour label name (e.g. "Red").
    pub label: Option<String>,
    /// Face/pet/focus/barcode regions (`mwg-rs:Regions`), read from XMP only.
    pub regions: Vec<Region>,
    /// Where the camera focused, from its maker notes ([`focus`]; Sony only for now), on the upright photo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<FocusPoint>,
    /// What was shot on film, written to and read from XMP as `lc:` properties.
    #[serde(default, skip_serializing_if = "FilmNotes::is_empty")]
    pub film: FilmNotes,
}

/// How far (relative) a duration may be from an exact `1/n` second and still be shown as `1/n`:
/// absorbs decimal EXIF rationals such as `3333/10000` for 1/3 s without turning 0.3 s or
/// 1/2.8 s into a reciprocal they aren't.
pub const RECIPROCAL_TOLERANCE: f64 = 1e-3;

/// The one shutter-speed formatter for display (catalog `shutter`, Info panel, All Metadata):
/// a near-exact `1/n` second as `1/n` (`1/3`, `1/250`), anything else rounded to four
/// significant digits with trailing zeros dropped (`0.3`, `0.3571`, `2.5`, `30`). Display only:
/// export writes the exact duration. `None` for a time that isn't positive and finite.
pub fn format_exposure_time(t: f64) -> Option<String> {
    if !t.is_finite() || t <= 0.0 {
        return None;
    }
    let n = (1.0 / t).round();
    if n >= 2.0 && n.is_finite() && (1.0 / (n * t) - 1.0).abs() <= RECIPROCAL_TOLERANCE {
        return Some(format!("1/{n}"));
    }
    // four significant digits; whole seconds never lose digits
    let decimals = (3 - t.log10().floor() as i32).max(0) as usize;
    let text = format!("{t:.decimals$}");
    Some(if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text })
}

impl Metadata {
    /// Fill every empty field of `self` from `other`.
    pub fn fill_missing(&mut self, other: &Metadata) {
        fill!(
            self,
            other,
            make,
            model,
            serial_number,
            software,
            lens_make,
            lens_model,
            lens_serial_number,
            lens_spec,
            capture_time,
            exposure_time,
            f_number,
            iso,
            focal_length,
            focal_length_35mm,
            flash,
            exposure_bias,
            exposure_program,
            metering_mode,
            white_balance,
            orientation,
            gps,
            width,
            height
        );
        self.fill_missing_descriptive(other);
    }

    /// Fill descriptive metadata separately from the camera and image properties.
    fn fill_missing_descriptive(&mut self, other: &Metadata) {
        fill!(
            self,
            other,
            artist,
            copyright,
            copyright_marked,
            usage_terms,
            copyright_url,
            title,
            caption,
            alt_text,
            extended_description,
            sublocation,
            city,
            state,
            country,
            rating,
            label
        );
        if self.keywords.is_empty() {
            self.keywords = other.keywords.clone();
        }
        if self.hierarchical_keywords.is_empty() {
            self.hierarchical_keywords = other.hierarchical_keywords.clone();
        }
        if self.regions.is_empty() {
            self.regions = other.regions.clone();
        }
        if self.focus.is_none() {
            self.focus = other.focus.clone();
        }
        self.film.fill_missing(&other.film);
    }

    /// Replace the user-editable fields (rating, label, title, caption, artist, copyright, keywords, GPS) with
    /// `other`'s where `other` has them — the XMP-over-EXIF precedence rule.
    pub fn overlay_user_fields(&mut self, other: &Metadata) {
        overlay!(self, other, rating, label, title, caption, artist, copyright, copyright_marked, usage_terms, copyright_url, gps);
        if !other.keywords.is_empty() {
            self.keywords = other.keywords.clone();
        }
        if !other.hierarchical_keywords.is_empty() {
            self.hierarchical_keywords = other.hierarchical_keywords.clone();
        }
        if !other.regions.is_empty() {
            self.regions = other.regions.clone();
        }
    }

    /// Exposure time formatted like cameras show it: `1/250`, `0.3571`, `2.5″` (see [`format_exposure_time`]).
    pub fn exposure_display(&self) -> Option<String> {
        let t = self.exposure_time?;
        format_exposure_time(t).map(|text| if t >= 1.0 { format!("{text}″") } else { text })
    }

    /// Human name of the metering mode.
    pub fn metering_name(&self) -> Option<&'static str> {
        Some(match self.metering_mode? {
            1 => "Average",
            2 => "Center-weighted average",
            3 => "Spot",
            4 => "Multi-spot",
            5 => "Pattern",
            6 => "Partial",
            255 => "Other",
            _ => "Unknown",
        })
    }

    /// Human name of the exposure program.
    pub fn exposure_program_name(&self) -> Option<&'static str> {
        Some(match self.exposure_program? {
            1 => "Manual",
            2 => "Program AE",
            3 => "Aperture-priority AE",
            4 => "Shutter speed priority AE",
            5 => "Creative (slow speed)",
            6 => "Action (high speed)",
            7 => "Portrait",
            8 => "Landscape",
            9 => "Bulb",
            _ => "Not defined",
        })
    }
}

/// Read everything we understand from a whole file (JPEG, PNG, WebP, TIFF-based incl. DNG/raw).
/// Precedence: EXIF, then IPTC fills gaps, then XMP overrides user fields and fills the rest.
pub fn extract(bytes: &[u8]) -> Metadata {
    extract_with(bytes, RegionFrame::Detect)
}

/// [`extract`], reading face regions that don't say how the photo was turned in the frame `frame` says
/// ([`RegionFrame`]).
pub fn extract_with(bytes: &[u8], frame: RegionFrame) -> Metadata {
    let e = embedded(bytes);
    let exif = e.exif.as_deref().map(read_exif).unwrap_or_default();
    let xmp = e.xmp.as_deref().and_then(|xmp| parse_xmp(xmp).ok());
    extract_embedded(e, exif, xmp, frame)
}

/// Read metadata while reporting malformed PSD/PSB containers, embedded EXIF, or embedded XMP instead of treating
/// them as empty. Other container formats retain [`extract`]'s best-effort behavior.
pub fn try_extract(bytes: &[u8]) -> Result<Metadata, ExtractError> {
    let is_psd = bytes.starts_with(b"8BPS");
    let e = if is_psd { psd::parse(bytes).ok_or(ExtractError::MalformedPsd)? } else { embedded(bytes) };
    let exif = match e.exif.as_deref() {
        Some(exif) if is_psd => try_read_exif(exif).map_err(|_| ExtractError::MalformedPsd)?,
        Some(exif) => read_exif(exif),
        None => Metadata::default(),
    };
    let xmp = match e.xmp.as_deref() {
        Some(xmp) if is_psd => Some(parse_xmp(xmp).map_err(|_| ExtractError::MalformedPsd)?),
        Some(xmp) => parse_xmp(xmp).ok(),
        None => None,
    };
    Ok(extract_embedded(e, exif, xmp, RegionFrame::Detect))
}

fn extract_embedded(e: Embedded, mut m: Metadata, xmp: Option<XmpData>, frame: RegionFrame) -> Metadata {
    // the size the Exif states: a size only the XMP states may be the upright one, so it can't tell how the photo is stored
    let stored = m.width.zip(m.height);
    // and the orientation the Exif states: the photo is displayed by that alone, so an orientation only the XMP
    // states ([`Metadata::fill_missing`] reports it below) can't tell how the photo is stored either
    let exif_orientation = e.exif.as_deref().and_then(exif::ifd0_orientation);
    if let Some(i) = e.iptc.as_deref() {
        m.fill_missing(&parse_iptc(i));
    }
    if let Some(xmp) = xmp {
        m.overlay_user_fields(&xmp.metadata);
        m.fill_missing(&xmp.metadata);
        // boxes another app drew on the photo as stored go where the upright photo has them (#2674)
        if let (Some(drawn_on), Some(orientation)) = (xmp.region_frame_hint(), exif_orientation) {
            upright_regions(&mut m.regions, frame, drawn_on, orientation, stored);
        }
    }
    m
}

/// Turn regions drawn on a photo as it is stored onto the upright photo. MWG gives each box as a fraction of
/// `AppliedToDimensions` (`drawn_on`); some apps draw on the photo as stored and give the stored size there (Lightroom
/// says how it turned the photo per box with `mwg-rs:Rotation` instead, which [`parse_xmp`] reads). Whether a box
/// without that is on the stored photo is `frame`'s call; `stored` is the photo's size before `orientation` turns it,
/// when known. Returns whether the boxes were turned with `orientation`.
///
/// - [`RegionFrame::Detect`]: only for a quarter turn whose `drawn_on` has the shape of the stored photo rather than
///   the upright one. A square photo or `drawn_on`, a missing size, a half turn or a mirror (which don't change the
///   shape) leave the boxes as they are.
/// - [`RegionFrame::Stored`]: for every orientation but [`Orientation::Normal`], with or without `drawn_on`, except a
///   quarter turn whose `drawn_on` has the shape of the upright photo, which says the boxes are upright.
pub fn upright_regions(
    regions: &mut [Region],
    frame: RegionFrame,
    drawn_on: Option<(f64, f64)>,
    orientation: Orientation,
    stored: Option<(u32, u32)>,
) -> bool {
    if regions.is_empty() || orientation == Orientation::Normal {
        return false;
    }
    // wider than tall, for a size that isn't square
    let wide = |w: f64, h: f64| (w != h).then_some(w > h);
    let shapes = drawn_on.and_then(|(w, h)| wide(w, h)).zip(stored.and_then(|(w, h)| wide(f64::from(w), f64::from(h))));
    let turn = match frame {
        RegionFrame::Detect => orientation.swaps_axes() && shapes.is_some_and(|(d, s)| d == s),
        RegionFrame::Stored => !(orientation.swaps_axes() && shapes.is_some_and(|(d, s)| d != s)),
    };
    if turn {
        for r in regions.iter_mut() {
            r.rect = orientation.map_norm_rect(r.rect);
        }
    }
    turn
}

/// A container-level error reported by [`try_extract`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtractError {
    /// The PSD/PSB header, image-resource section, or embedded EXIF/XMP structure is malformed.
    MalformedPsd,
}

impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MalformedPsd => f.write_str("malformed PSD/PSB header, image-resource section, or embedded EXIF/XMP structure"),
        }
    }
}

impl std::error::Error for ExtractError {}

/// A lens name from its focal and aperture range (Exif LensSpecification, or a Nikon maker note's Lens), written the
/// way Lightroom shows a lens it has no name for: `50.0 mm f/1.8`, `18.0-135.0 mm f/3.5-5.6`.
pub fn lens_spec_name(spec: [f64; 4]) -> Option<String> {
    let [short, long, wide, narrow] = spec;
    if ![short, long, wide, narrow].iter().all(|v| v.is_finite() && *v > 0.0) || long < short {
        return None;
    }
    let focal = if (long - short).abs() < 0.05 { format!("{short:.1}") } else { format!("{short:.1}-{long:.1}") };
    let aperture = if (narrow - wide).abs() < 0.05 { format!("{wide:.1}") } else { format!("{wide:.1}-{narrow:.1}") };
    Some(format!("{focal} mm f/{aperture}"))
}

/// Does the file embed GPS or a place name anywhere it can be read from? Export's "remove location"
/// asks before copying an original byte for byte. For HEIF, HEIC and AVIF that is any EXIF or XMP
/// item, whichever image it describes (a thumbnail's too), and an item that can't be read counts
/// as a location; for other files, what [`extract`] reads.
pub fn embeds_location(bytes: &[u8]) -> bool {
    heif::embeds_location(bytes).unwrap_or_else(|| has_location(&extract(bytes)))
}

/// Location includes the place names removed by export, as well as GPS coordinates.
fn has_location(metadata: &Metadata) -> bool {
    metadata.gps.is_some()
        || [metadata.sublocation.as_deref(), metadata.city.as_deref(), metadata.state.as_deref(), metadata.country.as_deref()]
            .into_iter()
            .flatten()
            .any(|value| !value.trim().is_empty())
}

/// Lenient number parsing used by XMP/IPTC: `"28/10"`, `"2.8"`, `"+0.7"`.
#[cfg(test)]
pub(crate) fn parse_number(s: &str) -> Option<f64> {
    let s = s.trim();
    if let Some((n, d)) = s.split_once('/') {
        let (n, d) = (n.trim().parse::<f64>().ok()?, d.trim().parse::<f64>().ok()?);
        return (d != 0.0).then_some(n / d).filter(|v| v.is_finite());
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face_at(x: f64, rejected: &[&str]) -> Region {
        Region {
            rect: Rect { x0: x, y0: 0.2, x1: x + 0.2, y1: 0.5 },
            kind: RegionKind::Face,
            name: None,
            description: None,
            rejected: rejected.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn a_re_read_region_takes_the_rejections_of_the_same_box() {
        let old = [face_at(0.1, &["Ann"]), face_at(0.6, &["Bob"])];
        // the file's boxes come in another order and a hair off
        let mut new = [face_at(0.61, &[]), face_at(0.11, &[])];
        carry_rejections(&old, &mut new);
        assert_eq!(new[0].rejected, ["Bob"]);
        assert_eq!(new[1].rejected, ["Ann"]);
    }

    #[test]
    fn a_re_read_name_is_no_longer_rejected_for_the_face() {
        let old = [face_at(0.1, &["Ann", "Bob"]), face_at(0.6, &["Ann"])];
        let mut new = [Region { name: Some(" ANN".into()), ..face_at(0.1, &[]) }, face_at(0.6, &[])];
        carry_rejections(&old, &mut new);
        assert_eq!(new[0].rejected, ["Bob"], "the other rejections stay");
        assert_eq!(new[1].rejected, ["Ann"], "and so do those of a face the file does not name");
    }

    #[test]
    fn rejections_are_not_carried_to_another_box_or_given_twice() {
        let old = [face_at(0.1, &["Ann"])];
        let mut new = [face_at(0.7, &[]), face_at(0.1, &[]), face_at(0.1, &[])];
        carry_rejections(&old, &mut new);
        assert!(new[0].rejected.is_empty(), "a box elsewhere is another face");
        assert_eq!(new[1].rejected, ["Ann"]);
        assert!(new[2].rejected.is_empty(), "one old face hands its rejections to one new one");
    }

    #[test]
    fn an_unchanged_face_does_not_take_the_rejection_of_the_face_it_overlaps() {
        // the two boxes overlap by more than a half, and only the second face rejected a name
        let old = [face_at(0.1, &[]), face_at(0.15, &["Ann"])];
        let mut same = [face_at(0.1, &[]), face_at(0.15, &[])];
        carry_rejections(&old, &mut same);
        assert_eq!(same, old);
        // boxes that moved a little pair with the old box they are most like, whatever their order
        let mut moved = [face_at(0.11, &[]), face_at(0.151, &[])];
        carry_rejections(&old, &mut moved);
        assert!(moved[0].rejected.is_empty());
        assert_eq!(moved[1].rejected, ["Ann"]);
        // a new face beside unchanged ones is nobody's old self, though it overlaps the one that rejected a name
        let mut joined = [face_at(0.17, &[]), face_at(0.1, &[]), face_at(0.15, &[])];
        carry_rejections(&old, &mut joined);
        assert!(joined[0].rejected.is_empty() && joined[1].rejected.is_empty());
        assert_eq!(joined[2].rejected, ["Ann"]);
    }

    #[test]
    fn a_rejection_stays_on_its_own_among_identical_boxes_and_beside_an_overlapping_one() {
        let mut old = vec![face_at(0.1, &[]); 5];
        old[2].rejected = vec!["Ann".into()];
        old.insert(3, face_at(0.15, &["Bob"]));
        let mut same: Vec<Region> = old.iter().map(|r| Region { rejected: Vec::new(), ..r.clone() }).collect();
        let mut moved = same.clone();
        carry_rejections(&old, &mut same);
        assert_eq!(same, old);
        // the neighbour read first: it is still itself, and the identical boxes keep their order
        let neighbour = moved.remove(3);
        moved.insert(0, neighbour);
        carry_rejections(&old, &mut moved);
        assert_eq!(moved[0].rejected, ["Bob"]);
        assert_eq!(moved.iter().position(|r| r.rejected == ["Ann"]), Some(3), "the third of the identical boxes");
        assert_eq!(moved.iter().filter(|r| r.rejected.is_empty()).count(), 4);
    }

    /// What [`carry_rejections`] has to equal: every pair that is alike, the most alike first (equals in list order).
    fn carry_by_all_pairs(old: &[Region], new: &mut [Region]) {
        let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
        for (i, o) in old.iter().enumerate() {
            for (j, n) in new.iter().enumerate().filter(|(_, n)| n.kind == o.kind) {
                pairs.push((overlap(&o.rect, &n.rect), i, j));
            }
        }
        pairs.retain(|p| p.0 >= 0.5);
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then((a.1, a.2).cmp(&(b.1, b.2))));
        let (mut old_paired, mut new_paired) = (vec![false; old.len()], vec![false; new.len()]);
        for (_, i, j) in pairs {
            if !old_paired[i] && !new_paired[j] {
                (old_paired[i], new_paired[j]) = (true, true);
                if new[j].rejected.is_empty() {
                    new[j].rejected = old[i].rejected.clone();
                }
            }
        }
    }

    #[test]
    fn rejections_are_carried_as_pairing_every_two_boxes_would() {
        let mut seed = 7u64;
        let mut below = |n: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) % n
        };
        let mut carried = 0;
        for round in 0..2000 {
            // few places and sizes, so many boxes are identical or equally alike, and some are no box at all
            let mut boxes = |who: &str| -> Vec<Region> {
                let steps = 2 + below(12);
                (0..below(14))
                    .map(|i| {
                        let (x0, y0) = (below(steps) as f64 * 0.02, below(3) as f64 * 0.03);
                        let w = if below(30) == 0 { f64::NAN } else { below(4) as f64 * 0.05 + 0.1 };
                        Region {
                            rect: Rect { x0, y0, x1: x0 + w, y1: y0 + 0.2 },
                            kind: if below(5) == 0 { RegionKind::Pet } else { RegionKind::Face },
                            name: None,
                            description: None,
                            rejected: if below(3) == 0 { vec![format!("{who}{i}")] } else { Vec::new() },
                        }
                    })
                    .collect()
            };
            let (old, new) = (boxes("old"), boxes("new"));
            let (mut got, mut want) = (new.clone(), new.clone());
            carry_rejections(&old, &mut got);
            carry_by_all_pairs(&old, &mut want);
            let rejected = |all: &[Region]| all.iter().map(|r| r.rejected.clone()).collect::<Vec<_>>();
            assert_eq!(rejected(&got), rejected(&want), "round {round}: {old:?} to {new:?}");
            carried += usize::from(rejected(&got) != rejected(&new));
        }
        assert!(carried > 500, "the rounds carry something: {carried}");
    }

    #[test]
    fn ten_thousand_identical_boxes_keep_their_rejections_in_order() {
        let mut old = vec![face_at(0.1, &[]); 10_000];
        for i in [0, 4_321, 9_999] {
            old[i].rejected = vec![format!("Ann {i}")];
        }
        let mut new = vec![face_at(0.1, &[]); 10_000];
        carry_rejections(&old, &mut new);
        assert!(new == old);
    }

    #[test]
    fn rejections_compare_like_people_and_old_catalogs_read_as_none() {
        assert!(face_at(0.1, &[" ann "]).rejects("ANN"));
        assert!(!face_at(0.1, &["Ann"]).rejects("Anna"));
        let json = serde_json::to_string(&face_at(0.1, &[])).unwrap();
        assert!(!json.contains("rejected"), "an empty list is not written: {json}");
        let back: Region = serde_json::from_str(&json).unwrap();
        assert!(back.rejected.is_empty());
        let with: Region = serde_json::from_str(&serde_json::to_string(&face_at(0.1, &["Ann"])).unwrap()).unwrap();
        assert_eq!(with.rejected, ["Ann"]);
    }

    #[test]
    fn lens_names_from_a_spec_read_like_lightroom() {
        assert_eq!(lens_spec_name([50.0, 50.0, 1.8, 1.8]).as_deref(), Some("50.0 mm f/1.8"));
        assert_eq!(lens_spec_name([18.0, 135.0, 3.5, 5.6]).as_deref(), Some("18.0-135.0 mm f/3.5-5.6"));
        assert_eq!(lens_spec_name([24.0, 70.0, 2.8, 2.8]).as_deref(), Some("24.0-70.0 mm f/2.8"));
        assert_eq!(lens_spec_name([70.0, 210.0, 4.0, 5.6]).as_deref(), Some("70.0-210.0 mm f/4.0-5.6"));
        assert_eq!(lens_spec_name([0.0, 0.0, 0.0, 0.0]), None);
        assert_eq!(lens_spec_name([200.0, 80.0, 2.8, 2.8]), None);
        assert_eq!(lens_spec_name([f64::NAN, 50.0, 1.8, 1.8]), None);
    }

    #[test]
    fn numbers() {
        assert_eq!(parse_number("28/10"), Some(2.8));
        assert_eq!(parse_number(" +0.7 "), Some(0.7));
        assert_eq!(parse_number("1/0"), None);
        assert_eq!(parse_number("abc"), None);
        assert_eq!(parse_number("inf"), None);
    }

    #[test]
    fn exposure_time_formats_reciprocals_and_significant_digits() {
        for (t, want) in [
            (1.0 / 3.0, "1/3"),
            (1.0 / 250.0, "1/250"),
            (1.0 / 8000.0, "1/8000"),
            (0.5, "1/2"),
            (0.3, "0.3"),
            (0.4, "0.4"),
            (1.0 / 2.8, "0.3571"),
            (0.625, "0.625"),
            (0.003, "0.003"),
            (1.0, "1"),
            (1.3, "1.3"),
            (2.5, "2.5"),
            (30.0, "30"),
            (9.99996, "10"),
            (1800.0, "1800"),
        ] {
            assert_eq!(format_exposure_time(t).as_deref(), Some(want), "{t}");
        }
        for t in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(format_exposure_time(t), None, "{t}");
        }
    }

    #[test]
    fn exposure_time_reciprocal_tolerance() {
        // a camera's decimal rational for 1/3 s, and times just inside the tolerance either side
        assert_eq!(format_exposure_time(3333.0 / 10000.0).as_deref(), Some("1/3"));
        // a microsecond-level rational error still reads as 1/8000; above ~1/1000 s every time is
        // within the tolerance of some 1/n, which is how cameras show those speeds anyway
        assert_eq!(format_exposure_time(1.0 / 8000.0 * (1.0 + 1e-5)).as_deref(), Some("1/8000"));
        for n in [3.0, 10.0, 250.0] {
            let inside = 0.9 * RECIPROCAL_TOLERANCE;
            let outside = 1.1 * RECIPROCAL_TOLERANCE;
            let want = format!("1/{n}");
            assert_eq!(format_exposure_time(1.0 / n * (1.0 + inside)).as_deref(), Some(want.as_str()), "{n} +inside");
            assert_eq!(format_exposure_time(1.0 / n * (1.0 - inside)).as_deref(), Some(want.as_str()), "{n} -inside");
            assert_ne!(format_exposure_time(1.0 / n * (1.0 + outside)).as_deref(), Some(want.as_str()), "{n} +outside");
            assert_ne!(format_exposure_time(1.0 / n * (1.0 - outside)).as_deref(), Some(want.as_str()), "{n} -outside");
        }
    }

    #[test]
    fn exposure_display() {
        let mut m = Metadata { exposure_time: Some(1.0 / 250.0), ..Default::default() };
        assert_eq!(m.exposure_display().as_deref(), Some("1/250"));
        m.exposure_time = Some(0.5);
        assert_eq!(m.exposure_display().as_deref(), Some("1/2"));
        m.exposure_time = Some(0.3);
        assert_eq!(m.exposure_display().as_deref(), Some("0.3"));
        m.exposure_time = Some(2.0);
        assert_eq!(m.exposure_display().as_deref(), Some("2″"));
        m.exposure_time = Some(0.0);
        assert_eq!(m.exposure_display(), None);
    }

    #[test]
    fn try_extract_keeps_non_psd_exif_best_effort() {
        let payload = b"Exif\0\0not a TIFF stream";
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
        jpeg.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        jpeg.extend_from_slice(payload);
        jpeg.extend_from_slice(&[0xff, 0xd9]);

        assert!(matches!(try_extract(&jpeg), Ok(metadata) if metadata == Metadata::default()));
    }

    #[test]
    fn merge_rules() {
        let mut a = Metadata { make: Some("A".into()), title: Some("Original".into()), rating: Some(1), ..Default::default() };
        let b = Metadata {
            make: Some("B".into()),
            model: Some("M".into()),
            title: Some("Replacement".into()),
            caption: Some("Caption".into()),
            rating: Some(4),
            keywords: vec!["k".into()],
            ..Default::default()
        };
        a.fill_missing(&b);
        assert_eq!(a.make.as_deref(), Some("A"));
        assert_eq!(a.model.as_deref(), Some("M"));
        assert_eq!(a.title.as_deref(), Some("Original"));
        assert_eq!(a.caption.as_deref(), Some("Caption"));
        assert_eq!(a.keywords, vec!["k".to_string()]);
        assert_eq!(a.rating, Some(1));
        a.overlay_user_fields(&b);
        assert_eq!(a.rating, Some(4));
        assert_eq!(a.make.as_deref(), Some("A"));
        assert_eq!(a.keywords, vec!["k".to_string()]);
    }

    #[test]
    fn names() {
        let m = Metadata { metering_mode: Some(5), exposure_program: Some(3), ..Default::default() };
        assert_eq!(m.metering_name(), Some("Pattern"));
        assert_eq!(m.exposure_program_name(), Some("Aperture-priority AE"));
    }

    /// An MWG regions packet with one face, its box centred at (0.25, 0.4) and 0.1 × 0.15 of `AppliedToDimensions`
    /// `w` × `h`; `extra` goes on the region (e.g. Lightroom's `mwg-rs:Rotation`).
    fn regions_packet(w: u32, h: u32, extra: &str) -> String {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about="" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
                xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:stDim="http://ns.adobe.com/xap/1.0/sType/Dimensions#">
              <mwg-rs:Regions rdf:parseType="Resource">
                <mwg-rs:AppliedToDimensions rdf:parseType="Resource" stDim:w="{w}" stDim:h="{h}" stDim:unit="pixel"/>
                <mwg-rs:RegionList><rdf:Bag>
                  <rdf:li rdf:parseType="Resource" mwg-rs:Name="Hannah" mwg-rs:Type="Face"{extra}>
                    <mwg-rs:Area rdf:parseType="Resource" stArea:x="0.25" stArea:y="0.4" stArea:w="0.1" stArea:h="0.15" stArea:unit="normalized"/>
                  </rdf:li>
                </rdf:Bag></mwg-rs:RegionList>
              </mwg-rs:Regions>
            </rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    }

    fn near(r: Rect, b: [f64; 4]) -> bool {
        [r.x0 - b[0], r.y0 - b[1], r.x1 - b[2], r.y1 - b[3]].iter().all(|d| d.abs() < 1e-9)
    }

    /// The face's box as drawn: on the photo as stored, or on the upright one by apps that draw there.
    const DRAWN: [f64; 4] = [0.2, 0.325, 0.3, 0.475];
    /// The same box on the photo turned upright by Exif orientation 6 (a quarter turn clockwise).
    const TURNED_6: [f64; 4] = [0.525, 0.2, 0.675, 0.3];

    #[test]
    fn boxes_drawn_on_the_stored_photo_turn_with_its_orientation() {
        let region = || Region {
            rect: Rect { x0: DRAWN[0], y0: DRAWN[1], x1: DRAWN[2], y1: DRAWN[3] },
            kind: RegionKind::Face,
            name: None,
            description: None,
            rejected: Vec::new(),
        };
        let turned = |o: Orientation, drawn_on: (f64, f64), stored: (u32, u32)| {
            let mut regions = [region()];
            let did = upright_regions(&mut regions, RegionFrame::Detect, Some(drawn_on), o, Some(stored));
            (did, regions[0].rect)
        };
        // drawn on the 6000 × 4000 photo as stored: every quarter turn and its mirror image land elsewhere
        for (o, want) in [
            (Orientation::Rotate90, TURNED_6),
            (Orientation::Rotate270, [0.325, 0.7, 0.475, 0.8]),
            (Orientation::Transpose, [0.325, 0.2, 0.475, 0.3]),
            (Orientation::Transverse, [0.525, 0.7, 0.675, 0.8]),
        ] {
            let (did, r) = turned(o, (6000.0, 4000.0), (6000, 4000));
            assert!(did && near(r, want), "{o:?}: {r:?}");
            // a smaller copy of the photo as stored is the same frame
            assert!(near(turned(o, (1500.0, 1000.0), (6000, 4000)).1, want), "{o:?} on a smaller size");
        }
        // drawn on the upright photo (MWG's own frame), or where the shape can't tell the two apart: as they are
        for (o, drawn_on, stored) in [
            (Orientation::Rotate90, (4000.0, 6000.0), (6000, 4000)),
            (Orientation::Rotate90, (4000.0, 4000.0), (6000, 4000)),
            (Orientation::Rotate90, (4000.0, 4000.0), (4000, 4000)),
            (Orientation::Rotate180, (6000.0, 4000.0), (6000, 4000)),
            (Orientation::FlipH, (6000.0, 4000.0), (6000, 4000)),
            (Orientation::Normal, (6000.0, 4000.0), (6000, 4000)),
        ] {
            let (did, r) = turned(o, drawn_on, stored);
            assert!(!did && near(r, DRAWN), "{o:?} drawn on {drawn_on:?} of {stored:?}: {r:?}");
        }
    }

    /// Issue #2674: an app that doesn't say how the photo was turned (no `mwg-rs:Rotation`) drew the faces of a photo
    /// with Exif orientation 6 on its stored pixels, with the stored 6000 × 4000 as `AppliedToDimensions`. The boxes
    /// land on the faces of the upright photo, not where the stored photo had them.
    #[test]
    fn regions_drawn_on_the_stored_photo_are_read_onto_the_upright_one() {
        let jpeg = |packet: &str| {
            let mut j = vec![0xff, 0xd8];
            let mut seg = |payload: Vec<u8>| {
                j.extend([0xff, 0xe1]);
                j.extend(u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
                j.extend(payload);
            };
            // orientation 6, 6000 × 4000 as stored
            let mut ifd0 = craft_tiff::IfdBuilder::new();
            ifd0.set(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![6000]));
            ifd0.set(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![4000]));
            ifd0.set(craft_tiff::tags::ORIENTATION, craft_tiff::Value::Short(vec![6]));
            let sample_exif = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[ifd0]).unwrap();
            seg([b"Exif\0\0".as_slice(), &sample_exif].concat());
            seg([b"http://ns.adobe.com/xap/1.0/\0".as_slice(), packet.as_bytes()].concat());
            j.extend([0xff, 0xd9]);
            j
        };
        let read = |packet: &str| {
            let m = extract(&jpeg(packet));
            assert_eq!((m.orientation, m.width, m.height), (Some(Orientation::Rotate90), Some(6000), Some(4000)));
            assert_eq!(try_extract(&jpeg(packet)).unwrap().regions, m.regions);
            assert_eq!(m.regions.len(), 1);
            m.regions[0].rect
        };
        let stored = read(&regions_packet(6000, 4000, ""));
        assert!(near(stored, TURNED_6), "drawn on the photo as stored: {stored:?}");
        let upright = read(&regions_packet(4000, 6000, ""));
        assert!(near(upright, DRAWN), "drawn on the upright photo, MWG's way: {upright:?}");
        // Lightroom's boxes say how the photo was turned: turned once, by that
        let lightroom = read(&regions_packet(6000, 4000, r#" mwg-rs:Rotation="-1.57080""#));
        assert!(near(lightroom, TURNED_6), "Lightroom's −π/2: {lightroom:?}");
    }

    /// A JPEG of 6000 × 4000 pixels as stored, with Exif orientation `orientation`, carrying `packet`.
    fn jpeg_with_regions(orientation: u16, packet: &str) -> Vec<u8> {
        let mut j = vec![0xff, 0xd8];
        let mut seg = |payload: Vec<u8>| {
            j.extend([0xff, 0xe1]);
            j.extend(u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
            j.extend(payload);
        };
        let mut ifd0 = craft_tiff::IfdBuilder::new();
        ifd0.set(craft_tiff::tags::IMAGE_WIDTH, craft_tiff::Value::Long(vec![6000]));
        ifd0.set(craft_tiff::tags::IMAGE_LENGTH, craft_tiff::Value::Long(vec![4000]));
        ifd0.set(craft_tiff::tags::ORIENTATION, craft_tiff::Value::Short(vec![orientation]));
        let exif = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[ifd0]).unwrap();
        seg([b"Exif\0\0".as_slice(), &exif].concat());
        seg([b"http://ns.adobe.com/xap/1.0/\0".as_slice(), packet.as_bytes()].concat());
        j.extend([0xff, 0xd9]);
        j
    }

    /// The region frame setting: a half turn leaves no shape to tell the frame by, so it is the setting that says
    /// whether boxes without `mwg-rs:Rotation` are on the stored photo.
    #[test]
    fn stored_frame_turns_a_half_turn_that_detection_leaves() {
        let jpeg = jpeg_with_regions(3, &regions_packet(6000, 4000, ""));
        let rect = |frame| {
            let m = extract_with(&jpeg, frame);
            assert_eq!(m.regions.len(), 1);
            m.regions[0].rect
        };
        let written = rect(RegionFrame::Detect);
        assert!(near(written, DRAWN), "detect: {written:?}");
        assert_eq!(extract(&jpeg).regions, extract_with(&jpeg, RegionFrame::Detect).regions);
        let upright = rect(RegionFrame::Stored);
        assert_ne!(upright, written);
        assert_eq!(upright, Orientation::Rotate180.map_norm_rect(written), "where the upright photo has the face");
    }

    /// Under the stored frame the size still says so when the boxes are upright, and a box that says how Lightroom
    /// turned the photo is never turned again.
    #[test]
    fn stored_frame_keeps_boxes_the_size_or_a_rotation_says_are_upright() {
        let rect_in = |orientation, packet: &str, frame| extract_with(&jpeg_with_regions(orientation, packet), frame).regions[0].rect;
        let stored = |orientation, packet: &str| rect_in(orientation, packet, RegionFrame::Stored);
        // the quarter turn's size has the upright shape: as written
        assert!(near(stored(6, &regions_packet(4000, 6000, "")), DRAWN));
        // the stored shape: turned, as detection does
        assert!(near(stored(6, &regions_packet(6000, 4000, "")), TURNED_6));
        // a box with a rotation says how it was turned: read the same either way
        for (orientation, rotation) in [(6, "-1.57080"), (3, "3.14159")] {
            let packet = regions_packet(6000, 4000, &format!(r#" mwg-rs:Rotation="{rotation}""#));
            assert_eq!(stored(orientation, &packet), rect_in(orientation, &packet, RegionFrame::Detect), "orientation {orientation}");
        }
    }

    /// A size only the XMP states can't tell how the photo is stored: `tiff:ImageWidth` and `tiff:ImageLength` of the
    /// upright photo have the shape of boxes drawn on it upright, and those must not be turned.
    #[test]
    fn a_size_only_the_xmp_states_turns_no_regions() {
        // orientation 6, no pixel size
        let exif = write_exif(&Metadata { orientation: Some(Orientation::Rotate90), ..Default::default() });
        let exif = strip_exif_header(&exif);
        let packet = regions_packet(4000, 6000, "")
            .replace(r#"rdf:about="""#, r#"rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:ImageWidth="4000" tiff:ImageLength="6000""#);
        let mut j = vec![0xff, 0xd8];
        let mut seg = |payload: Vec<u8>| {
            j.extend([0xff, 0xe1]);
            j.extend(u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
            j.extend(payload);
        };
        seg([b"Exif\0\0".as_slice(), exif].concat());
        seg([b"http://ns.adobe.com/xap/1.0/\0".as_slice(), packet.as_bytes()].concat());
        j.extend([0xff, 0xd9]);
        let m = extract(&j);
        assert_eq!((m.orientation, m.width, m.height), (Some(Orientation::Rotate90), Some(4000), Some(6000)));
        assert_eq!(m.regions.len(), 1);
        assert!(near(m.regions[0].rect, DRAWN), "{:?}", m.regions[0].rect);
        assert_eq!(try_extract(&j).unwrap().regions, m.regions);
        // a TIFF-based file: the whole file is the Exif block, with the XMP in its first IFD
        let mut ifd0 = craft_tiff::IfdBuilder::new();
        ifd0.set(craft_tiff::tags::ORIENTATION, craft_tiff::Value::Short(vec![6]));
        ifd0.set(craft_tiff::tags::XMP, craft_tiff::Value::Byte(packet.into_bytes()));
        let m = extract(&craft_tiff::TiffWriter::default().write(&[ifd0]).unwrap());
        assert_eq!((m.orientation, m.width, m.height), (Some(Orientation::Rotate90), Some(4000), Some(6000)));
        assert!(near(m.regions[0].rect, DRAWN), "TIFF: {:?}", m.regions[0].rect);
    }

    /// A photo whose Exif has a size but no orientation, and whose XMP says `tiff:Orientation=6`: LightCraft
    /// displays it by the Exif alone, so it stays as stored, and boxes drawn on that stored frame are right as
    /// written. Turning them by an orientation only the XMP states put them where the photo isn't (review of #2857).
    #[test]
    fn an_orientation_only_the_xmp_states_turns_no_regions() {
        // 6000 × 4000 in the Exif, and no orientation
        let size_ifd = || {
            let mut sub = craft_tiff::IfdBuilder::new();
            sub.set(craft_tiff::tags::PIXEL_X_DIMENSION, craft_tiff::Value::Long(vec![6000]));
            sub.set(craft_tiff::tags::PIXEL_Y_DIMENSION, craft_tiff::Value::Long(vec![4000]));
            sub
        };
        let mut exif_ifd0 = craft_tiff::IfdBuilder::new();
        exif_ifd0.set_child(craft_tiff::tags::EXIF_IFD, size_ifd());
        let exif = craft_tiff::TiffWriter::new(craft_tiff::ByteOrder::Little, false).write(&[exif_ifd0]).unwrap();
        let packet = regions_packet(6000, 4000, "")
            .replace(r#"rdf:about="""#, r#"rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:Orientation="6""#);
        let mut j = vec![0xff, 0xd8];
        let mut seg = |payload: Vec<u8>| {
            j.extend([0xff, 0xe1]);
            j.extend(u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
            j.extend(payload);
        };
        seg([b"Exif\0\0".as_slice(), &exif].concat());
        seg([b"http://ns.adobe.com/xap/1.0/\0".as_slice(), packet.as_bytes()].concat());
        j.extend([0xff, 0xd9]);
        let m = extract(&j);
        assert_eq!((m.width, m.height), (Some(6000), Some(4000)));
        assert_eq!(m.orientation, Some(Orientation::Rotate90), "the XMP's orientation is still reported");
        assert_eq!(m.regions.len(), 1);
        assert!(near(m.regions[0].rect, DRAWN), "turned by an orientation the Exif doesn't state: {:?}", m.regions[0].rect);
        assert_eq!(try_extract(&j).unwrap().regions, m.regions);
        // a TIFF-based file: the first IFD has no orientation, its XMP (tag 700) has
        let mut ifd0 = craft_tiff::IfdBuilder::new();
        ifd0.set(craft_tiff::tags::XMP, craft_tiff::Value::Byte(packet.into_bytes()));
        ifd0.set_child(craft_tiff::tags::EXIF_IFD, size_ifd());
        let m = extract(&craft_tiff::TiffWriter::default().write(&[ifd0]).unwrap());
        assert_eq!(m.orientation, Some(Orientation::Rotate90));
        assert!(near(m.regions[0].rect, DRAWN), "TIFF: {:?}", m.regions[0].rect);
    }

    /// Film notes in a file's embedded XMP come back from `extract`, each filling a member the file's other
    /// metadata leaves unset.
    #[test]
    fn embedded_film_notes_are_extracted() {
        let meta = Metadata {
            film: FilmNotes { stock: Some("Portra 400".into()), scan_lens_make: Some("Optik".into()), ..Default::default() },
            ..Default::default()
        };
        let packet = write_xmp(&meta, None);
        let mut j = vec![0xff, 0xd8, 0xff, 0xe1];
        let payload = [b"http://ns.adobe.com/xap/1.0/\0".as_slice(), packet.as_bytes()].concat();
        j.extend(u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
        j.extend(payload);
        j.extend([0xff, 0xd9]);
        let film = extract(&j).film;
        assert_eq!((film.stock.as_deref(), film.scan_lens_make.as_deref(), film.camera), (Some("Portra 400"), Some("Optik"), None));

        let mut set = Metadata { film: FilmNotes { stock: Some("Ektar 100".into()), ..Default::default() }, ..Default::default() };
        set.fill_missing(&meta);
        assert_eq!((set.film.stock.as_deref(), set.film.scan_lens_make.as_deref()), (Some("Ektar 100"), Some("Optik")));
    }
}
