//! A second copy of the masks' local Curves in a sidecar, for LightCraft versions without them (catalog format 37 and
//! older).
//!
//! Such a version reads `lc:settings` without [`Mask::curve`], and its next save replaces everything in `lc:`, so the
//! curves would be gone from the file with nothing said. It leaves properties of namespaces it doesn't know as they are,
//! so [`PROPERTY`] outlives that save, and [`restore`] puts the curves back on the masks they were drawn on. This
//! version owns the property: each save writes it again, or removes it when no mask has a curve.

use std::collections::BTreeMap;

use lightcraft_develop::{DevelopSettings, Mask, MaskShape, PointCurves};
use serde::{Deserialize, Serialize};

use crate::import::{ImportWarning, ImportWarningCode};

/// The property: JSON, a list of [`Saved`].
pub(super) const PROPERTY: &str = "lcKeep:maskCurves";

/// One mask's curve, and what tells the mask it belongs to.
#[derive(Serialize, Deserialize)]
struct Saved {
    id: u32,
    /// [`marks`] of the mask's shapes.
    shapes: Vec<String>,
    curve: PointCurves,
    /// The Curve's eye is off ([`Mask::disabled_sections`], which versions before the eyes drop too).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    off: bool,
}

/// What tells a mask's shapes from another mask's: a deleted mask's id can be given to a new one. Painting more strokes,
/// or clicking or computing a selection again, leaves the mark as it is.
pub(super) fn marks(mask: &Mask) -> Vec<String> {
    let mark = |shape: &MaskShape| {
        let json = match shape {
            MaskShape::Brush { strokes } => serde_json::to_string(&("brush", strokes.first())),
            MaskShape::Object { hint, .. } => serde_json::to_string(&("object", hint.first())),
            MaskShape::Prompt { text, .. } => serde_json::to_string(&("prompt", text)),
            shape => serde_json::to_string(shape),
        };
        format!("{:016x}", crate::aidefringe::fnv(json.unwrap_or_default().as_bytes()))
    };
    mask.components.iter().map(|c| mark(&c.shape)).collect()
}

/// The mask's section the curve is in.
const SECTION: &str = "curve";

/// `packet` with the curves of `develop`'s masks as [`PROPERTY`]; as it is when no mask has one.
pub(super) fn with_copy(packet: String, develop: &DevelopSettings) -> String {
    let copy = |m: &Mask| Saved { id: m.id, shapes: marks(m), curve: m.curve.clone(), off: !m.section_enabled(SECTION) };
    let saved: Vec<Saved> = develop.masks.iter().filter(|m| !m.curve.is_empty()).map(copy).collect();
    if saved.is_empty() {
        return packet;
    }
    // (numbers and hex digits only: nothing to escape)
    let Ok(json) = serde_json::to_string(&saved) else { return packet };
    super::with_property(packet, "lcKeep", lightcraft_meta::LC_KEEP_NS, &format!("\n   <{PROPERTY}>{json}</{PROPERTY}>"))
}

/// Put the curves of [`PROPERTY`] back on the masks of `settings` (a sidecar's `lc:settings`) that came without one.
/// A mask that is gone was deleted, and its curve with it. The warning says a curve was left out: a mask with its id is
/// there but shares no shape with the one it was made for, so it may be another mask.
pub(super) fn restore(settings: &mut DevelopSettings, properties: &BTreeMap<String, Vec<String>>) -> Option<ImportWarning> {
    let json = properties.get(PROPERTY)?.first()?;
    let left_out =
        || ImportWarning { path: String::new(), code: ImportWarningCode::UnmappedXmp, profile: None, mode: None, fields: vec!["Mask Curve".into()] };
    let Ok(saved) = serde_json::from_str::<Vec<Saved>>(json) else {
        // (the settings' own curves, if they have them, are read all the same)
        return settings.masks.iter().all(|m| m.curve.is_empty()).then(left_out);
    };
    let mut saved: BTreeMap<u32, Saved> = saved.into_iter().map(|s| (s.id, s)).collect();
    let (mut restored, mut all) = (false, true);
    for mask in &mut settings.masks {
        let Some(s) = saved.remove(&mask.id).filter(|s| mask.curve.is_empty() && !s.curve.is_empty()) else { continue };
        let now = marks(mask);
        if now == s.shapes || now.iter().any(|m| s.shapes.contains(m)) {
            mask.curve = s.curve;
            mask.set_section_enabled(SECTION, !s.off);
            restored = true;
        } else {
            all = false;
        }
    }
    // in range, as the rest of the file's settings are
    if restored && let Ok(checked) = DevelopSettings::from_untrusted_json(&settings.to_json()) {
        *settings = checked;
    }
    (!all).then(left_out)
}
