//! XMP packets (ISO 16684-1 / Adobe XMP Specification Part 1–2): read and write via `craft-metadata`.

use crate::Metadata;
use crate::convert::{to_craft, xmp_from_craft};
pub use craft_metadata::{CRS_NS, XmpError, XmpNamespace, XmpValue, XmpWrite, parse_xmp_with, write_xmp_with};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// LightCraft's XMP namespace URI (prefix `lc`).
pub const LC_NS: &str = "http://ns.lightcraft.app/lc/1.0/";

/// The namespace (prefix `lcKeep`) of what LightCraft writes beside `lc:settings` for its older versions to keep. They
/// replace everything in `lc:` when they save a sidecar, and leave a namespace they don't know as it is.
pub const LC_KEEP_NS: &str = "http://ns.lightcraft.app/lc-keep/1.0/";
pub(crate) const LC_KEEP: XmpNamespace<'static> = XmpNamespace { prefix: "lcKeep", uri: LC_KEEP_NS };

/// Camera Raw's defaults namespace: what a camera writes into its own raws as Camera Raw slider values (Nikon Z
/// bodies, from their Picture Control and noise reduction). Named so its properties read as `crd:…` whatever prefix
/// the file binds it to.
pub const CRD_NS: &str = "http://ns.adobe.com/camera-raw-defaults/1.0/";
const LC_NAMESPACES: &[XmpNamespace<'static>] = &[XmpNamespace { prefix: "lc", uri: LC_NS }, LC_KEEP, XmpNamespace { prefix: "crd", uri: CRD_NS }];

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
}

fn applied_to(regions: &XmpValue) -> Option<(f64, f64)> {
    let dims = regions.field("mwg-rs:AppliedToDimensions")?;
    let w = dims.field("stDim:w")?.text()?.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)?;
    let h = dims.field("stDim:h")?.text()?.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0)?;
    let unit = dims.field("stDim:unit").and_then(XmpValue::text).unwrap_or("pixel");
    (unit.is_empty() || unit.eq_ignore_ascii_case("pixel")).then_some((w, h))
}

pub fn parse_xmp(s: &str) -> Result<XmpData, XmpError> {
    parse_xmp_with(packet_only(s), LC_NAMESPACES).map(xmp_from_craft)
}

/// The text up to the packet's end marker (`<?xpacket end="w"?>`), which closes the packet (XMP Part 1, 7.3). An app
/// that writes a shorter packet over a longer sidecar without cutting the file leaves the old packet's tail after the
/// marker (`…<?xpacket end="w"?>1 0/0 0/0</aux:LensInfo>…`): that is not part of the packet, and reading it made the
/// whole sidecar unreadable. Text without the marker is read as it is.
fn packet_only(s: &str) -> &str {
    let Some(start) = s.find("<?xpacket end=") else { return s };
    s.get(start..).and_then(|rest| rest.find("?>")).and_then(|close| s.get(..start + close + 2)).unwrap_or(s)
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
