//! Keep a second copy of the mask Color Mixer when an older LightCraft saves the sidecar.

use std::collections::BTreeMap;

use lightcraft_develop::{DevelopSettings, Mixer};
use serde::{Deserialize, Serialize};

use super::mask_curves::marks;
use crate::import::{ImportWarning, ImportWarningCode};

pub(super) const PROPERTY: &str = "lcKeep:maskMixers";
const SECTION: &str = "mixer";

#[derive(Serialize, Deserialize)]
struct Saved {
    id: u32,
    shapes: Vec<String>,
    mixer: Mixer,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    off: bool,
}

pub(super) fn with_copy(packet: String, develop: &DevelopSettings) -> String {
    let saved: Vec<_> = develop
        .masks
        .iter()
        .filter(|m| !m.mixer.is_neutral())
        .map(|m| Saved { id: m.id, shapes: marks(m), mixer: m.mixer, off: !m.section_enabled(SECTION) })
        .collect();
    if saved.is_empty() {
        return packet;
    }
    let Ok(json) = serde_json::to_string(&saved) else { return packet };
    super::with_property(packet, "lcKeep", lightcraft_meta::LC_KEEP_NS, &format!("\n   <{PROPERTY}>{json}</{PROPERTY}>"))
}

pub(super) fn restore(settings: &mut DevelopSettings, properties: &BTreeMap<String, Vec<String>>) -> Option<ImportWarning> {
    let json = properties.get(PROPERTY)?.first()?;
    let left_out = || ImportWarning {
        path: String::new(),
        code: ImportWarningCode::UnmappedXmp,
        profile: None,
        mode: None,
        fields: vec!["Mask Color Mixer".into()],
    };
    let Ok(saved) = serde_json::from_str::<Vec<Saved>>(json) else {
        return settings.masks.iter().all(|m| m.mixer.is_neutral()).then(left_out);
    };
    let mut saved: BTreeMap<_, _> = saved.into_iter().map(|s| (s.id, s)).collect();
    let mut missing = false;
    for mask in settings.masks.iter_mut().filter(|m| m.mixer.is_neutral()) {
        let Some(s) = saved.remove(&mask.id) else { continue };
        let now = marks(mask);
        if now == s.shapes || now.iter().any(|m| s.shapes.contains(m)) {
            mask.mixer = s.mixer.clamped();
            mask.set_section_enabled(SECTION, !s.off);
        } else {
            missing = true;
        }
    }
    missing.then(left_out)
}
