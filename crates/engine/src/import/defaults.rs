use super::{Deserialize, Photo, Serialize, Session};

/// The develop settings a photo gets on import: raws start from their as-shot white balance with
/// default sharpening / colour noise reduction, and file-embedded lens corrections on (as the
/// camera intended); a user default preset ([`ImportDefaults`]) goes on top.
pub fn import_defaults(p: &Photo) -> lightcraft_develop::DevelopSettings {
    p.import_defaults()
}

impl Session {
    /// The settings import gave `p` ([`Photo::import_defaults`]), on Color when the profile they name was deleted from
    /// the library: going back to them must not bring a deleted profile back. What applies or shows them uses this.
    pub fn import_settings_of(&self, p: &Photo) -> lightcraft_develop::DevelopSettings {
        let mut d = p.import_defaults();
        if self.profile_was_deleted(&d.profile.id) {
            d.profile = crate::cmd::profile_delete::on_color(&d.profile);
        }
        d
    }
}

/// Does the photo still look as the camera rendered it (its embedded camera preview is then a
/// fair stand-in)? Not when a default preset or the camera's recorded detail
/// ([`ImportDefaults::camera_detail`]) changed it on import. As Shot counts as As Shot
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
    /// Start a raw from the sharpening, noise reduction, clarity and texture its camera recorded in the file
    /// (`crd:` XMP, [`crate::camera_detail`]), under the default preset; raws that record none keep the LightCraft
    /// default. Off by default, as Lightroom's Raw Defaults are Adobe Default until set to Camera Settings.
    pub camera_detail: bool,
    /// Per-camera raw defaults, keyed by the camera's make + model as shown in Info
    /// (`"Canon EOS R5"`).
    pub cameras: Vec<CameraDefault>,
    /// Preset applied to non-raw images (JPEG, PNG, TIFF, HEIC…; `None` = none).
    pub other_preset: Option<String>,
    /// Copyright notice given to imported photos that don't carry one (empty = none).
    pub copyright: String,
    /// Creator given to imported photos that don't name one (empty = none).
    pub creator: String,
    /// Metadata preset applied to every imported photo (`metadata.*`; `None` = none).
    pub metadata_preset: Option<String>,
    /// Auto import: a watched folder whose new photos are added as they arrive (`None` = off),
    /// copied into the library's Originals instead of added in place when `auto_copy`, and an
    /// album they go to.
    pub auto_folder: Option<String>,
    pub auto_copy: bool,
    /// The same preset or folder template as manual import. Older libraries file by day.
    pub auto_organize: Option<String>,
    pub auto_missing_date: super::MissingDate,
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

/// What gives a new photo its import look: the defaults and the presets they name.
#[derive(Clone, Copy)]
pub(crate) struct LookDefaults<'a> {
    pub defaults: &'a ImportDefaults,
    pub presets: &'a [lightcraft_develop::Preset],
}

impl<'a> LookDefaults<'a> {
    /// The session's own, as they are now.
    pub fn of(s: &'a Session) -> Self {
        LookDefaults { defaults: &s.import_defaults, presets: &s.presets }
    }

    /// The default preset a photo of `camera` gets ([`ImportDefaults::preset_for`]), when the library still has it.
    pub fn preset(&self, camera: &str, raw: bool) -> Option<&'a lightcraft_develop::Preset> {
        self.defaults.preset_for(raw, camera).and_then(|id| self.presets.iter().find(|x| x.id == id))
    }
}

/// [`LookDefaults`] kept from when an import started.
#[derive(Debug)]
pub(crate) struct StartDefaults {
    pub defaults: ImportDefaults,
    /// The presets the defaults name.
    pub presets: Vec<lightcraft_develop::Preset>,
}

impl StartDefaults {
    pub fn of(s: &Session) -> Self {
        let d = &s.import_defaults;
        let ids = [d.raw_preset.as_deref(), d.other_preset.as_deref()].into_iter().chain(d.cameras.iter().map(|c| c.preset.as_deref())).flatten();
        let presets = ids.filter_map(|id| s.presets.iter().find(|p| p.id == id)).cloned().collect();
        StartDefaults { defaults: d.clone(), presets }
    }

    pub fn look(&self) -> LookDefaults<'_> {
        LookDefaults { defaults: &self.defaults, presets: &self.presets }
    }
}

impl ImportDefaults {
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
/// default preset ([`ImportDefaults::preset_for`]), remembered as the photo's import look. Returns whether the photo
/// kept its own profile because the preset's is made for another camera ([`crate::presets::apply_preset_to_photo`]),
/// for the import's `keptOwnProfile`.
pub fn apply_import_defaults(s: &Session, p: &mut Photo) -> bool {
    apply_import_defaults_with(s, LookDefaults::of(s), p, None)
}

/// [`apply_import_defaults`] for a photo whose file recorded `camera` detail ([`crate::media::ProbeInfo::camera_detail`]):
/// its import look starts from it when [`ImportDefaults::camera_detail`] is on. The look comes from `look`.
pub(crate) fn apply_import_defaults_with(
    s: &Session,
    look: LookDefaults<'_>,
    p: &mut Photo,
    camera: Option<&lightcraft_develop::CameraDetail>,
) -> bool {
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
    apply_default_look(look, &s.lut_profiles, camera, p)
}

/// The develop part of [`apply_import_defaults`]: the camera defaults, then the matching default preset,
/// remembered as the photo's import look. The photo's metadata is left as it is. Returns whether the photo kept its
/// own profile because the preset's is made for another camera, as [`apply_import_defaults`] does.
pub fn apply_import_look(s: &Session, p: &mut Photo) -> bool {
    apply_default_look(LookDefaults::of(s), &s.lut_profiles, None, p)
}

/// [`apply_import_look`] from the defaults, presets and imported profiles as they were when an import started (an
/// import's worker predicts the settings a photo will end with from them), for a photo whose file recorded `camera`
/// detail. That detail is part of the import look, under the default preset: Reset and Before return to it, and the
/// photo counts as unedited.
pub(crate) fn apply_default_look(
    look: LookDefaults<'_>,
    luts: &[crate::cmd::lut_profiles::LutProfile],
    camera: Option<&lightcraft_develop::CameraDetail>,
    p: &mut Photo,
) -> bool {
    let base = p.camera_defaults();
    let mut start = base.clone();
    if let Some(c) = camera.filter(|_| look.defaults.camera_detail && p.develops_raw()) {
        c.apply_to(&mut start);
    }
    // a raw shown from its embedded JPEG gets the rendered-file default, not the raw one
    let preset = look.preset(&p.meta.camera, p.develops_raw());
    match preset {
        Some(pr) => {
            let fits = |id: &str| crate::presets::profile_fits(luts, id, &*p);
            let (look, kept) = crate::presets::apply_preset_to_photo(pr, &start, None, 1.0, &crate::media::source_info(p), &fits);
            let look = std::sync::Arc::new(look);
            p.develop = look.clone();
            p.import_look = (*look != base).then_some(look);
            kept
        }
        None => {
            let look = std::sync::Arc::new(start);
            p.develop = look.clone();
            p.import_look = (*look != base).then_some(look);
            false
        }
    }
}

/// Whether any default preset of `d` names the Auto white balance mode: an import may then end with a photo on the
/// numbers of the photo the preset was saved from, which its own pixels replace.
pub(crate) fn defaults_bring_auto_wb(d: &ImportDefaults, presets: &[lightcraft_develop::Preset]) -> bool {
    let ids = [d.raw_preset.as_deref(), d.other_preset.as_deref()].into_iter().chain(d.cameras.iter().map(|c| c.preset.as_deref())).flatten();
    ids.filter_map(|id| presets.iter().find(|p| p.id == id)).any(crate::presets::preset_brings_auto_wb)
}
