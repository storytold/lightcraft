//! XMP packets (ISO 16684-1 / Adobe XMP Specification Part 1–2): read and write via `craft-metadata`.

use crate::Metadata;
use crate::convert::{to_craft, xmp_from_craft};
pub use craft_metadata::{CRS_NS, XmpError, XmpNamespace, XmpValue, XmpWrite, parse_xmp_with, write_xmp_with};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// LightCraft's XMP namespace URI (prefix `lc`).
pub const LC_NS: &str = "http://ns.lightcraft.app/lc/1.0/";

/// Camera Raw's defaults namespace: what a camera writes into its own raws as Camera Raw slider values (Nikon Z
/// bodies, from their Picture Control and noise reduction). Named so its properties read as `crd:…` whatever prefix
/// the file binds it to.
pub const CRD_NS: &str = "http://ns.adobe.com/camera-raw-defaults/1.0/";
const LC_NAMESPACES: &[XmpNamespace<'static>] = &[XmpNamespace { prefix: "lc", uri: LC_NS }, XmpNamespace { prefix: "crd", uri: CRD_NS }];

/// Result of [`parse_xmp`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct XmpData {
    pub metadata: Metadata,
    /// The opaque `lc:settings` JSON string, if present.
    pub lc_settings: Option<String>,
    /// Every property found, keyed `prefix:name`.
    pub properties: BTreeMap<String, Vec<String>>,
    /// Every top-level property with its full structure.
    pub values: BTreeMap<String, XmpValue>,
}

/// Which frame face regions that don't say how the photo was turned (no `mwg-rs:Rotation`) are drawn on. Apps differ:
/// some draw on the upright photo (MWG's own frame), others on the stored pixels, before the Exif orientation turns them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegionFrame {
    /// Tell from the shape of `AppliedToDimensions`: only a quarter turn whose size has the shape of the stored photo
    /// is turned ([`crate::upright_regions`]).
    #[default]
    Detect,
    /// The boxes are on the photo as stored: every orientation but Normal turns them, whether or not a size is stated,
    /// except a quarter turn whose stated size has the upright photo's shape.
    Stored,
}

impl XmpData {
    /// Whether the packet's regions leave their frame open: `None` when there are no regions or one of them says how
    /// the photo was turned (`mwg-rs:Rotation`, Lightroom's: those boxes are upright already), else `Some` of the
    /// pixel size they were drawn on (`mwg-rs:AppliedToDimensions`), if the packet states one. So when any box in a
    /// packet has a `mwg-rs:Rotation`, none of the packet's boxes is turned by [`crate::upright_regions`] under either
    /// [`RegionFrame`].
    pub fn region_frame_hint(&self) -> Option<Option<(f64, f64)>> {
        let regions = self.values.get("mwg-rs:Regions")?;
        let turned = regions.field("mwg-rs:RegionList").is_some_and(|l| l.items().iter().any(|r| r.field("mwg-rs:Rotation").is_some()));
        if turned { None } else { Some(applied_to(regions)) }
    }

    /// The pixel size the packet's regions were drawn on (`mwg-rs:AppliedToDimensions`), unless one of them says how
    /// the photo was turned (`mwg-rs:Rotation`).
    pub fn regions_drawn_on(&self) -> Option<(f64, f64)> {
        self.region_frame_hint().flatten()
    }

    /// Which way to turn the regions of a photo whose pixels were turned after they were drawn
    /// ([`crate::place_regions`]). Apple's face regions say how each face leans on the frame they were drawn on
    /// (`apple-fi:AngleInfoRoll`, degrees): about 270 on a photo shot upright on a phone held the usual way (Exif
    /// orientation 6), about 90 on one held the other way (8), about 180 on one held upside down (3). Only faces count:
    /// a focus area doesn't say how the photo was held.
    pub fn regions_turn(&self) -> RegionsTurn {
        use crate::Orientation::{Rotate90, Rotate180, Rotate270};
        let regions = self.values.get("mwg-rs:Regions").and_then(|r| r.field("mwg-rs:RegionList")).map_or(&[][..], XmpValue::items);
        let faces: Vec<_> = regions.iter().filter(|r| is_face(r)).map(apple_roll).collect();
        let leaning = |around: f64| faces.iter().flatten().filter(|roll| (around - 45.0..around + 45.0).contains(*roll)).count();
        let (usual, other, upside_down) = (leaning(270.0), leaning(90.0), leaning(180.0));
        let sideways = if other > usual { Rotate270 } else { Rotate90 };
        // most of them, not one: a face can lie on its side or upside down, or be something Apple took for one
        let most = |n: usize| n * 2 > faces.len();
        RegionsTurn {
            told: if most(upside_down) { Some(Rotate180) } else { most(usual.max(other)).then_some(sideways) },
            sideways: regions.iter().any(is_apple).then_some(sideways),
        }
    }
}

/// How a photo's pixels were turned after its regions were drawn ([`XmpData::regions_turn`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionsTurn {
    /// The turn most of the faces tell, counting those that don't say how they lean.
    pub told: Option<crate::Orientation>,
    /// The quarter turn of a photo known to have had one, for regions with Apple's face data: the one more of the faces
    /// tell, or the usual way a phone is held. `None` for regions without that data.
    pub sideways: Option<crate::Orientation>,
}

/// Whether Apple's camera wrote the region: it has a field of Apple's face data (`apple-fi:AngleInfoRoll`, …).
fn is_apple(region: &XmpValue) -> bool {
    matches!(region.field("mwg-rs:Extensions"), Some(XmpValue::Struct(ext)) if ext.iter().any(|(k, _)| k.starts_with("apple-fi:")))
}

fn is_face(region: &XmpValue) -> bool {
    region.field("mwg-rs:Type").and_then(XmpValue::text).is_some_and(|t| t.eq_ignore_ascii_case("face"))
}

/// The lean Apple gives a region (`apple-fi:AngleInfoRoll`), from 0 up to 360 degrees.
fn apple_roll(region: &XmpValue) -> Option<f64> {
    let XmpValue::Struct(ext) = region.field("mwg-rs:Extensions")? else { return None };
    let (_, roll) = ext.iter().find(|(k, _)| k.ends_with(":AngleInfoRoll"))?;
    roll.text()?.trim().parse::<f64>().ok().filter(|r| r.is_finite()).map(|r| r.rem_euclid(360.0))
}

fn applied_to(regions: &XmpValue) -> Option<(f64, f64)> {
    let dims = regions.field("mwg-rs:AppliedToDimensions")?;
    let w = dims.field("stDim:w")?.text()?.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)?;
    let h = dims.field("stDim:h")?.text()?.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)?;
    let unit = dims.field("stDim:unit").and_then(XmpValue::text).unwrap_or("pixel");
    (unit.is_empty() || unit.eq_ignore_ascii_case("pixel")).then_some((w, h))
}

pub fn parse_xmp(s: &str) -> Result<XmpData, XmpError> {
    parse_xmp_with(s, LC_NAMESPACES).map(xmp_from_craft)
}

pub fn write_xmp(meta: &Metadata, lc_settings: Option<&str>) -> String {
    let settings = lc_settings.map(|s| [("settings", s)]);
    write_xmp_lc(meta, settings.as_ref().map_or(&[], |a| a.as_slice()))
}

/// [`write_xmp`] with more `lc:` properties. The film notes of `meta` are written too, unless `lc` names one itself.
pub fn write_xmp_lc(meta: &Metadata, lc: &[(&str, &str)]) -> String {
    let film = meta.film.properties();
    let all: Vec<(&str, &str)> = lc.iter().copied().chain(film.into_iter().filter(|(name, _)| !lc.iter().any(|(k, _)| k == name))).collect();
    write_xmp_with(&to_craft(meta), &XmpWrite { toolkit: "LightCraft", namespace: Some(XmpNamespace { prefix: "lc", uri: LC_NS }), properties: &all })
}
