use super::{Deserialize, Photo, Serialize, Session};

/// The develop settings a photo gets on import: raws start from their as-shot white balance with
/// default sharpening / colour noise reduction, and file-embedded lens corrections on (as the
/// camera intended); a user default preset ([`ImportDefaults`]) goes on top.
pub fn import_defaults(p: &Photo) -> lightcraft_develop::DevelopSettings {
    p.import_defaults()
}

/// Does the photo still look as the camera rendered it (its embedded camera preview is then a
/// fair stand-in)? Not when a default preset changed it on import. As Shot counts as As Shot
/// whatever numbers it stores ([`Photo::develop_matches`]), as for [`Photo::is_edited`]. Remove Hot Pixels doesn't
/// count: raws imported since the box exists start with it on, older ones with it off (#4255), and the camera's JPEG
/// is the picture as imported either way.
pub fn has_import_look(p: &Photo) -> bool {
    let mut defaults = p.camera_defaults();
    defaults.detail.nr_outliers = p.develop.detail.nr_outliers;
    p.develop_matches(defaults)
}

/// User defaults applied on import (Settings → Import; saved in the library's `prefs.json`).
/// Presets are referenced by id; a preset that no longer exists is ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportDefaults {
    /// Preset applied to raw files (`None` = the LightCraft default).
    pub raw_preset: Option<String>,
    /// Use a camera's own default (below) when the photo's camera has one.
    pub per_camera: bool,
    /// Per-camera raw defaults, keyed by the camera's make + model as shown in Info
    /// (`"Canon EOS R5"`).
    pub cameras: Vec<CameraDefault>,
    /// Preset applied to non-raw images (JPEG, PNG, TIFF, HEIC…; `None` = none).
    pub other_preset: Option<String>,
    /// Copyright notice given to imported photos that don't carry one (empty = none).
    pub copyright: String,
    /// Creator given to imported photos that don't name one (empty = none).
    pub creator: String,
    /// Use camera-specific creator credits for new imports, Auto Import and folder synchronization.
    pub use_creator_rules: bool,
    pub creator_rules: Vec<CreatorRule>,
    /// Metadata preset applied to every imported photo (`metadata.*`; `None` = none).
    pub metadata_preset: Option<String>,
    /// Auto import: a watched folder whose new photos are added as they arrive (`None` = off),
    /// copied into the library's Originals instead of added in place when `auto_copy`, and an
    /// album they go to.
    pub auto_folder: Option<String>,
    pub auto_copy: bool,
    pub auto_album: Option<String>,
    /// Open the import review when a camera or memory card is connected.
    pub show_on_card: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CameraDefault {
    /// Make + model (`Meta::camera`).
    pub camera: String,
    /// Preset id; `None` = the LightCraft default for this camera.
    pub preset: Option<String>,
}

/// An Exif make and either the recorded or displayed model, optionally narrowed to a single body.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatorRule {
    pub make: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub serial_number: String,
    pub creator: String,
}

impl ImportDefaults {
    /// A misspelled serial number key would assign the same credit to every body.
    /// Check the entire replacement before changing the settings.
    pub(crate) fn set_creator_rules(&mut self, value: &serde_json::Value) -> Result<(), String> {
        let entries = value.as_array().ok_or("creatorRules must be an array")?;
        let mut keys = std::collections::HashSet::new();
        let mut rules = Vec::new();
        for entry in entries {
            let object = entry.as_object().ok_or("a creator rule must be an object")?;
            if let Some(key) = object.keys().find(|k| !matches!(k.as_str(), "make" | "model" | "serialNumber" | "creator")) {
                return Err(format!("unknown creator rule field `{key}`"));
            }
            let mut rule: CreatorRule = serde_json::from_value(entry.clone()).map_err(|e| format!("invalid creator rule: {e}"))?;
            for field in [&mut rule.make, &mut rule.model, &mut rule.serial_number, &mut rule.creator] {
                *field = field.trim().to_owned();
            }
            if rule.make.is_empty() || rule.model.is_empty() || rule.creator.is_empty() {
                return Err("a creator rule needs a make, model and creator".into());
            }
            if !keys.insert((rule.make.to_ascii_lowercase(), rule.model.to_ascii_lowercase(), rule.serial_number.clone())) {
                return Err("duplicate camera and serial number in creator rules".into());
            }
            rules.push(rule);
        }
        self.creator_rules = rules;
        Ok(())
    }

    /// The catalog stores the make separately and the make and model joined by a space.
    /// Prefer a matching serial, then the original Exif spelling, regardless of rule order.
    pub(super) fn camera_creator(&self, meta: &lightcraft_catalog::Meta) -> Option<&str> {
        let make = meta.make.trim();
        let model = meta.camera.strip_prefix(make)?.strip_prefix(char::is_whitespace)?.trim();
        let displayed = meta.camera_model_name();
        let serial = meta.serial_number.trim();
        self.creator_rules
            .iter()
            .filter(|rule| {
                rule.make.eq_ignore_ascii_case(make)
                    && (rule.model.eq_ignore_ascii_case(model) || rule.model.eq_ignore_ascii_case(&displayed))
                    && (rule.serial_number.is_empty() || rule.serial_number == serial)
            })
            .max_by_key(|rule| (!rule.serial_number.is_empty(), rule.model.eq_ignore_ascii_case(model)))
            .map(|rule| rule.creator.as_str())
    }

    /// Fill a missing credit before the general creator default. As elsewhere, a
    /// non-blank external sidecar wins over embedded metadata. A blank XMP
    /// value must not erase the general default when camera rules are off.
    pub(super) fn fill_creator(&self, meta: &mut lightcraft_catalog::Meta, sidecar: Option<&mut crate::sidecar::SidecarData>, use_rules: bool) {
        let match_camera = use_rules && !self.creator_rules.is_empty();
        if !match_camera && self.creator.trim().is_empty() {
            return;
        }
        if let Some(sc) = sidecar {
            if sc.creator.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                return;
            }
            sc.creator = None;
        }
        if match_camera
            && meta.creator.trim().is_empty()
            && let Some(creator) = self.camera_creator(meta)
        {
            meta.creator = creator.to_owned();
        }
    }

    /// The preset id that applies to a photo of this kind and camera, if any.
    pub fn preset_for(&self, raw: bool, camera: &str) -> Option<&str> {
        if !raw {
            return self.other_preset.as_deref();
        }
        if self.per_camera
            && let Some(c) = self.cameras.iter().find(|c| !camera.is_empty() && c.camera.eq_ignore_ascii_case(camera))
        {
            return c.preset.as_deref();
        }
        self.raw_preset.as_deref()
    }
}

/// Give a freshly imported photo its default settings: the camera defaults, then the matching
/// default preset ([`ImportDefaults::preset_for`]), remembered as the photo's import look.
pub fn apply_import_defaults(s: &Session, p: &mut Photo) {
    // metadata defaults fill gaps only: the file's own copyright / creator win
    let d = &s.import_defaults;
    if p.meta.copyright.trim().is_empty() && !d.copyright.trim().is_empty() {
        p.meta.copyright = d.copyright.trim().to_string();
    }
    if p.meta.creator.trim().is_empty() && !d.creator.trim().is_empty() {
        p.meta.creator = d.creator.trim().to_string();
    }
    if let Some(mp) = d.metadata_preset.as_ref().and_then(|n| s.metadata_presets.iter().find(|m| m.name.eq_ignore_ascii_case(n))) {
        crate::cmd::metadata::apply_to(&mut p.meta, &mp.fields);
    }
    apply_import_look(s, p);
}

/// The develop part of [`apply_import_defaults`]: the camera defaults, then the matching default preset,
/// remembered as the photo's import look. The photo's metadata is left as it is.
pub fn apply_import_look(s: &Session, p: &mut Photo) {
    let base = p.camera_defaults();
    // a raw shown from its embedded JPEG gets the rendered-file default, not the raw one
    let raw = p.develops_raw();
    let preset = s.import_defaults.preset_for(raw, &p.meta.camera).and_then(|id| s.presets.iter().find(|x| x.id == id));
    match preset {
        Some(pr) => {
            let look = std::sync::Arc::new(crate::presets::apply_preset_to_photo(pr, &base, None, 1.0, &crate::media::source_info(p)));
            p.develop = look.clone();
            p.import_look = (*look != base).then_some(look);
        }
        None => {
            p.develop = std::sync::Arc::new(base);
            p.import_look = None;
        }
    }
}
