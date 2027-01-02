//! Keep a second copy of the mask Color Mixer when an older LightCraft saves the sidecar.

use std::collections::BTreeMap;

use lightcraft_develop::{DevelopSettings, Mask, Mixer};
use serde::{Deserialize, Serialize};

use super::mask_curves::{MaskSection, SavedSection, marks, restore_sections, told_apart};
use crate::import::{ImportWarning, ImportWarningCode};

pub(super) const PROPERTY: &str = "lcKeep:maskMixers";
const SECTION: &str = "mixer";

#[derive(Serialize, Deserialize)]
struct Saved {
    id: u32,
    shapes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    invert: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    components: Option<Vec<String>>,
    mixer: Mixer,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    off: bool,
}

struct MixerSection;

impl MaskSection for MixerSection {
    type Value = Mixer;
    const SECTION: &'static str = SECTION;
    fn is_empty(value: &Mixer) -> bool {
        value.is_neutral()
    }
    fn get(mask: &Mask) -> &Mixer {
        &mask.mixer
    }
    fn set(mask: &mut Mask, value: Mixer) {
        mask.mixer = value;
    }
}

pub(super) fn with_copy(packet: String, develop: &DevelopSettings) -> String {
    let saved: Vec<_> = develop
        .masks
        .iter()
        .filter(|m| !m.mixer.is_neutral())
        .map(|m| Saved {
            id: m.id,
            shapes: marks(m),
            invert: told_apart(m, &develop.masks).0,
            components: told_apart(m, &develop.masks).1,
            mixer: m.mixer,
            off: !m.section_enabled(SECTION),
        })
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
    let sections = saved
        .into_iter()
        .map(|s| SavedSection { id: s.id, shapes: s.shapes, invert: s.invert, components: s.components, value: s.mixer.clamped(), off: s.off })
        .collect();
    restore_sections::<MixerSection>(&mut settings.masks, sections).then(left_out)
}
