//! The pixels an import reads for the Auto white balance of photos whose settings come from a preset.
//!
//! A preset on Auto stores the numbers of the photo it was saved from, so each new photo is given its own Auto, worked
//! out on its thumbnail source. Decoding that source is the slow part, and it runs here, in [`ImportJob::prepare`] (on
//! the import's worker); [`commit_prepared`](super::commit_prepared) only measures what was read.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::job::PreparedItem;
use crate::media::{DecodedSource, FileLoader, ProbeInfo, SourceLevel, SourceRef};
use crate::presets::preset_brings_auto_wb;
use crate::sidecar::{DevelopPatch, SidecarData};
use lightcraft_develop::HotPixelStrength;
use lightcraft_raw::dcp::DcpProfile;
use serde_json::Value;

/// What a new photo's file gave for its Auto white balance: the thumbnail source it decodes to, or the Autos measured on
/// it, one for each conversion of a negative the photo's settings may end with. Auto depends on the pixels, the decoder's facts and the conversion of a negative alone
/// ([`lightcraft_pipeline::negative::positive`] reads nothing else), so the pixels are dropped as soon as it is measured
/// and a file holds a few bytes instead of the thumbnail's 3 MiB. A file that may convert a negative is read by
/// [`ScanReader`](super::negative_read::ScanReader), which knows its measurement; none of the import's reads keeps its
/// pixels (only a decode that gave no facts does).
pub(super) struct AutoRead {
    /// The decode. When `measured`, its image is empty and its facts are the ones Auto uses.
    src: DecodedSource,
    /// One Auto per distinct conversion; empty while the pixels are kept.
    measured: Vec<Measured>,
    /// The same file decoded separately for the import look's camera profile, infrared or hot-pixel setting.
    look: Option<Box<AutoRead>>,
    /// The profile the settings it was read for name ([`AutoReader::note_profiles`]): an imported camera profile, which may
    /// have been missing, or another one.
    named: Option<String>,
}

/// An Auto `(temp, tint)` and the conversion of a negative it was worked out on.
struct Measured {
    wb: (f64, f64),
    /// The `negative` settings of the photo that converts a negative; `None`: the Auto is that of the source as it is.
    negative: Option<lightcraft_develop::Negative>,
}

impl Measured {
    /// Whether the settings `d` give the positive this Auto was worked out on.
    fn fits(&self, d: &lightcraft_develop::DevelopSettings) -> bool {
        match &self.negative {
            None => !lightcraft_pipeline::negative::enabled(d),
            Some(n) => lightcraft_pipeline::negative::enabled(d) && d.negative == *n,
        }
    }
}

impl std::fmt::Debug for AutoRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoRead")
            .field("width", &self.src.image.width)
            .field("height", &self.src.image.height)
            .field("measured", &self.measured.iter().map(|m| m.wb).collect::<Vec<_>>())
            .finish()
    }
}

impl AutoRead {
    #[cfg(test)]
    pub(super) fn has_pixels(&self) -> bool {
        self.measured.is_empty()
    }

    /// Whether an Auto is that of a converted negative.
    #[cfg(test)]
    pub(super) fn converts(&self) -> bool {
        self.measured.iter().any(|m| m.negative.is_some())
    }

    /// The Auto of `src` as it is, measured now and its pixels dropped, unless `keep_pixels` or the decoder gave no
    /// facts to keep.
    fn new(src: DecodedSource, keep_pixels: bool) -> Self {
        if keep_pixels { AutoRead { src, measured: Vec::new(), look: None, named: None } } else { Self::measure(src, &[]) }
    }

    /// The Auto of `src` on the positive each of the settings `ds` gives, measured now and its pixels dropped (unless the
    /// decoder gave no facts to keep). One Auto is worked out for each distinct conversion among `ds`, and shared by the
    /// settings that have it. Each has the measurement of the scan, if there is one.
    pub(super) fn new_for(src: DecodedSource, ds: &[&lightcraft_develop::DevelopSettings]) -> Self {
        Self::measure(src, ds)
    }

    /// A failed read leaves the import look on its preset's numbers.
    pub(super) fn read_look(&mut self, from: &SourceRef, ds: &[&lightcraft_develop::DevelopSettings]) {
        self.look = from.load_source().ok().map(|src| Box::new(Self::new_for(src, ds)));
    }

    /// `ds` empty: the Auto of the source as it is.
    fn measure(src: DecodedSource, ds: &[&lightcraft_develop::DevelopSettings]) -> Self {
        let Some(info) = src.info.as_ref() else {
            return AutoRead { src, measured: Vec::new(), look: None, named: None };
        };
        let mut measured: Vec<Measured> = Vec::new();
        for d in ds {
            if measured.iter().any(|m| m.fits(d)) {
                continue;
            }
            let wb = lightcraft_pipeline::auto::auto_wb(&lightcraft_pipeline::negative::positive(&src.image, d), info);
            let negative = lightcraft_pipeline::negative::enabled(d).then(|| d.negative.clone());
            measured.push(Measured { wb, negative });
        }
        if ds.is_empty() {
            measured.push(Measured { wb: lightcraft_pipeline::auto::auto_wb(&src.image, info), negative: None });
        }
        // (what `normalize_wb` reads, and what decides whether the profile and lens the decode used fit a photo)
        let info = lightcraft_pipeline::SourceInfo {
            raw: info.raw,
            as_shot_temp: info.as_shot_temp,
            as_shot_tint: info.as_shot_tint,
            relative_wb: info.relative_wb,
            legacy_relative_wb: info.legacy_relative_wb,
            ..Default::default()
        };
        let empty = Arc::new(lightcraft_raster::Rgb32f::from_fn(0, 0, |_, _| [0.0; 3]));
        AutoRead {
            src: DecodedSource { image: empty, info: Some(info), denoised: None, camera_tone: None, ..src },
            measured,
            look: None,
            named: None,
        }
    }

    /// Store in `d`, the settings of photo `p`, the Auto white balance of this read, when it is the source they develop
    /// from (its camera profile, infrared, hot-pixel setting and chosen lens match the read). `false`: it is not, and
    /// `d` is unchanged.
    pub(super) fn apply(&self, s: &crate::Session, p: &lightcraft_catalog::Photo, d: &mut lightcraft_develop::DevelopSettings) -> bool {
        self.apply_own(s, p, d) || self.look.as_ref().is_some_and(|l| l.apply_own(s, p, d))
    }

    /// An Auto of photo `p` read for other settings than it has now, for a number a stage of the import leaves out: the
    /// photo's own on another camera profile or conversion, when [`AutoRead::apply`] has none for these. `None`: the
    /// session no longer decodes the file as it was read, so no settings of the photo have that Auto.
    pub(super) fn any_wb(&self, s: &crate::Session, p: &lightcraft_catalog::Photo) -> Option<lightcraft_develop::WhiteBalance> {
        if !self.is_current(s) {
            return self.look.as_ref().and_then(|look| look.any_wb(s, p));
        }
        let info = self.src.info_or(crate::media::source_info(p));
        let m = self.measured.iter().find(|m| m.fits(&p.develop)).or(self.measured.first())?;
        let mut d = (*p.develop).clone();
        crate::store_auto_wb(m.wb, &info, &mut d);
        Some(d.wb)
    }

    /// Whether the session has the camera profile this read was asked to decode with as it was then: not deleted, replaced or
    /// added since.
    fn is_current(&self, s: &crate::Session) -> bool {
        let now = self.named.as_deref().and_then(|id| s.media.camera_profile_named(id));
        self.src.camera_profile.as_deref() == now.as_ref().map(|(id, _)| id.as_str())
    }

    fn apply_own(&self, s: &crate::Session, p: &lightcraft_catalog::Photo, d: &mut lightcraft_develop::DevelopSettings) -> bool {
        if !s.media.decoded_fits(&self.src, p, d) {
            return false;
        }
        let info = self.src.info_or(crate::media::source_info(p));
        if self.measured.is_empty() {
            crate::work_out_auto_wb(&self.src.image, &info, d);
            return true;
        }
        // (right only while `d` gives a positive one of the Autos was worked out on; the camera profile deleted since the
        // decode is caught by `decoded_fits`)
        let Some(m) = self.measured.iter().find(|m| m.fits(d)) else { return false };
        crate::store_auto_wb(m.wb, &info, d);
        true
    }
}

/// The threads the reads run on, with the parallel work inside each decode, so that none of it queues on rayon's global
/// pool, which serves the interactive work (the loupe, exports) and has no priorities. Three quarters of the machine: half
/// made an import a third longer or more; and at least two threads: with one, a two-core machine took twice as long.
/// `None` where the threads can't start: the reads then run on the global pool.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn read_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        rayon::ThreadPoolBuilder::new().num_threads((cores * 3 / 4).max(2)).thread_name(|i| format!("lc-import-auto-{i}")).build().ok()
    })
    .as_ref()
}

/// The browser build has no threads of its own to start.
#[cfg(target_arch = "wasm32")]
fn read_pool() -> Option<&'static rayon::ThreadPool> {
    None
}

/// Run `work` (the decodes of a batch) on the reads' own pool, so its parallel parts stay there.
pub(super) fn on_read_pool<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    match read_pool() {
        Some(pool) => pool.install(work),
        None => work(),
    }
}

/// Which new photos the import reads, and how: taken from the session when the job is made.
#[derive(Clone)]
pub(super) struct AutoReader {
    /// Some preset this import can apply (the import's own, or a default one) names Auto.
    wanted: bool,
    /// The import's own preset names Auto: it applies to every file, whatever its sidecar says.
    own_preset: bool,
    /// The import's own preset converts a negative: every file is read by `ScanReader`, not here.
    own_negative: bool,
    /// The default presets that convert a negative (by id): a file they apply to is read by `ScanReader`, not here.
    negative_defaults: HashSet<String>,
    /// The camera profile the import's own preset names.
    own_profile: Option<String>,
    /// The infrared setting the import's own preset names, if any.
    own_infrared: Option<bool>,
    own_hot_pixels: HotPixelPatch,
    /// How to select a default preset for each file ([`super::ImportDefaults::preset_for`]).
    defaults: super::ImportDefaults,
    /// The default presets that name Auto (by id).
    auto_defaults: HashSet<String>,
    default_profiles: HashMap<String, String>,
    /// The default presets that turn on infrared (by id).
    infrared_defaults: HashSet<String>,
    hot_pixel_defaults: HashMap<String, HotPixelPatch>,
    /// The imported camera profiles those names stand for, as a decode takes them.
    profiles: HashMap<String, (String, Arc<DcpProfile>)>,
    /// The imported LUT profiles: one made for another camera does not go on a photo.
    luts: Vec<crate::cmd::lut_profiles::LutProfile>,
    loader: Option<FileLoader>,
}

/// The camera profile setting `preset` names.
fn profile_named(preset: &lightcraft_develop::Preset) -> Option<String> {
    preset.settings.get("profile").and_then(|p| p.get("id")).and_then(|id| id.as_str()).map(str::to_string)
}

fn infrared_named(preset: &lightcraft_develop::Preset) -> Option<bool> {
    preset.settings.get("infrared").and_then(serde_json::Value::as_bool)
}

/// The two fields that can change an import's effective hot-pixel correction.
#[derive(Clone, Copy, Default)]
struct HotPixelPatch {
    strength: Option<HotPixelStrength>,
    detail_enabled: Option<bool>,
}

impl HotPixelPatch {
    fn read(v: &Value) -> Self {
        Self {
            strength: v.pointer("/detail/nr_outliers").and_then(|value| serde_json::from_value(value.clone()).ok()),
            detail_enabled: v.get("disabled_sections").and_then(Value::as_array).map(|sections| !sections.iter().any(|s| s == "detail")),
        }
    }

    fn apply(self, d: &mut lightcraft_develop::DevelopSettings) {
        if let Some(strength) = self.strength {
            d.detail.hot_pixels = strength;
        }
        if let Some(enabled) = self.detail_enabled {
            d.set_section_enabled("detail", enabled);
        }
    }
}

impl AutoReader {
    pub(super) fn new(s: &crate::Session, opts: &super::ImportOptions) -> Self {
        let own_preset = opts.preset.as_ref().is_some_and(preset_brings_auto_wb);
        let d = &s.import_defaults;
        let wanted = own_preset || super::defaults::defaults_bring_auto_wb(d, &s.presets);
        let mut reader = AutoReader {
            wanted,
            own_preset,
            own_negative: opts.preset.as_ref().is_some_and(|p| p.settings.get("negative").is_some()),
            negative_defaults: HashSet::new(),
            own_profile: opts.preset.as_ref().and_then(profile_named),
            own_infrared: opts.preset.as_ref().and_then(infrared_named),
            own_hot_pixels: opts.preset.as_ref().map(|p| HotPixelPatch::read(&p.settings)).unwrap_or_default(),
            defaults: d.clone(),
            auto_defaults: HashSet::new(),
            default_profiles: HashMap::new(),
            infrared_defaults: HashSet::new(),
            hot_pixel_defaults: HashMap::new(),
            profiles: s.media.camera_profiles_by_id(),
            luts: s.lut_profiles.clone(),
            loader: s.media.file_loader.clone(),
        };
        // (also when no preset names Auto: a sidecar that selects Auto without numbers is read on the profile and
        // conversion the presets give the photo)
        let default_ids =
            [d.raw_preset.as_deref(), d.other_preset.as_deref()].into_iter().chain(d.cameras.iter().map(|c| c.preset.as_deref())).flatten();
        for p in default_ids.filter_map(|id| s.presets.iter().find(|p| p.id == id)) {
            if p.settings.get("negative").is_some() {
                reader.negative_defaults.insert(p.id.clone());
            }
            if preset_brings_auto_wb(p) {
                reader.auto_defaults.insert(p.id.clone());
            }
            if infrared_named(p) == Some(true) {
                reader.infrared_defaults.insert(p.id.clone());
            }
            if let Some(id) = profile_named(p) {
                reader.default_profiles.insert(p.id.clone(), id);
            }
            reader.hot_pixel_defaults.insert(p.id.clone(), HotPixelPatch::read(&p.settings));
        }
        reader
    }

    /// The imported camera profile the settings of the new photo `r` develop with ([`AutoReader::profile_id_of`]).
    fn profile_of(&self, r: &super::job::ReadyFile) -> Option<(String, Arc<DcpProfile>)> {
        self.profiles.get(self.profile_id_of(&r.info, r.sidecar.as_ref())?).cloned()
    }

    /// Note on `read`, just made for the new photo `r`, the profiles it was asked for, to tell at the commit whether they
    /// changed since.
    pub(super) fn note_profiles(&self, r: &super::job::ReadyFile, read: &mut AutoRead) {
        let look = self.default_profile_of(&r.info);
        read.named = if self.settings_may_need_read(r) { self.profile_id_of(&r.info, r.sidecar.as_ref()) } else { look }.map(str::to_string);
        if let Some(own) = &mut read.look {
            own.named = look.map(str::to_string);
        }
    }

    /// The id of the camera profile the settings of a new photo of `info` and `sidecar` select, imported or not, in the
    /// order [`Self::profile_of`] uses: the import's own preset's, else its sidecar's, else its default preset's (the order
    /// the commit applies them in). One that does not fit the photo's camera is passed over, as the commit leaves it off.
    fn profile_id_of<'a>(&'a self, info: &ProbeInfo, sidecar: Option<&'a SidecarData>) -> Option<&'a str> {
        let sidecar = sidecar.and_then(|sc| match sc.develop.as_ref()? {
            crate::sidecar::DevelopPatch::Full(d) => Some(d.profile.id.as_str()),
            crate::sidecar::DevelopPatch::Partial(v) => v.get("profile")?.get("id")?.as_str(),
        });
        let camera = crate::presets::photo_camera(&info.meta);
        let named = [self.own_profile.as_deref(), sidecar, self.default_profile_of(info)];
        named.into_iter().flatten().find(|id| crate::presets::profile_fits(&self.luts, id, camera))
    }

    /// The imported camera profile the default preset that applies to a file of `info` names: the one its import look
    /// develops with.
    fn default_profile_of(&self, info: &ProbeInfo) -> Option<&str> {
        self.default_profiles.get(self.default_for(info)?).map(String::as_str)
    }

    /// How the thumbnail source `r`'s import look develops from is read, when that needs a read of its own: the look
    /// names Auto and has different decode settings. `None`: the primary read serves it.
    pub(super) fn ask_look(&self, r: &super::job::ReadyFile) -> Option<SourceRef> {
        if !self.look_may_need_read(r) || !self.settings_may_need_read(r) {
            return None;
        }
        let look = self.default_profile_of(&r.info).and_then(|id| self.profiles.get(id)).cloned();
        let infrared = self.infrared_of(&r.info, r.sidecar.as_ref(), false);
        let hot_pixels = self.hot_pixels_of(r, false);
        let settings = self.profile_of(r);
        (infrared != self.infrared_of(&r.info, r.sidecar.as_ref(), true)
            || hot_pixels != self.hot_pixels_of(r, true)
            || look.as_ref().map(|p| &p.0) != settings.as_ref().map(|p| &p.0))
        .then(|| self.source_of(r, look, infrared, hot_pixels))
    }

    /// Whether the settings of the new photo `r` may end on an Auto a read has to work out: the import's preset names
    /// it, the default preset that applies to the file does and its sidecar leaves a number of it, or the sidecar
    /// selects Auto without numbers.
    fn settings_may_need_read(&self, r: &super::job::ReadyFile) -> bool {
        self.own_preset
            || (self.look_may_need_read(r) && !r.sidecar.as_ref().is_some_and(|sc| sc.states_wb_numbers()))
            || r.sidecar.as_ref().is_some_and(|sc| sc.selects_auto_alone())
    }

    /// Whether the settings (`settings`) or the import look of a new photo of `info` and `sidecar` use the infrared look.
    /// The default preset supplies Before's infrared mode. The sidecar and import preset can override it for the settings.
    fn infrared_of(&self, info: &ProbeInfo, sidecar: Option<&SidecarData>, settings: bool) -> bool {
        if !info.develops_raw() || !lightcraft_catalog::relative_wb_format(&info.format) {
            return false;
        }
        // an imported camera profile replaces the fitted look: the decode leaves infrared off under one, also when the
        // profile is no longer imported
        let profile = if settings { self.profile_id_of(info, sidecar) } else { self.default_profile_of(info) };
        if profile.is_some_and(crate::cmd::dcp_profiles::is_dcp_id) {
            return false;
        }
        let default = self.default_for(info).is_some_and(|id| self.infrared_defaults.contains(id));
        if !settings {
            return default;
        }
        self.own_infrared
            .or_else(|| match sidecar?.develop.as_ref()? {
                crate::sidecar::DevelopPatch::Full(d) => Some(d.infrared),
                crate::sidecar::DevelopPatch::Partial(v) => v.get("infrared").and_then(serde_json::Value::as_bool),
            })
            .unwrap_or(default)
    }

    fn hot_pixels_of(&self, r: &super::job::ReadyFile, settings: bool) -> HotPixelStrength {
        if !r.info.develops_raw() {
            return HotPixelStrength::Off;
        }
        let mut d = lightcraft_develop::DevelopSettings::for_raw(6500.0, 0.0);
        if let Some(default) = self.default_for(&r.info).and_then(|id| self.hot_pixel_defaults.get(id)) {
            default.apply(&mut d);
        }
        if settings {
            if let Some(develop) = r.sidecar.as_ref().and_then(|sc| sc.develop.as_ref()) {
                match develop {
                    DevelopPatch::Full(full) => {
                        d.detail.hot_pixels = full.detail.hot_pixels;
                        d.set_section_enabled("detail", full.section_enabled("detail"));
                    }
                    DevelopPatch::Partial(partial) => HotPixelPatch::read(partial).apply(&mut d),
                }
            }
            self.own_hot_pixels.apply(&mut d);
        }
        d.hot_pixel_strength()
    }

    fn source_of(
        &self,
        r: &super::job::ReadyFile,
        camera_profile: Option<(String, Arc<DcpProfile>)>,
        infrared: bool,
        hot_pixels: HotPixelStrength,
    ) -> SourceRef {
        SourceRef::File {
            path: r.stored.clone(),
            max_edge: SourceLevel::Thumb.max_edge(),
            loader: self.loader.clone(),
            fallback: None,
            denoise: None,
            camera_profile,
            hot_pixels,
            infrared,
            lens: None,
            reduced: None,
        }
    }

    /// How the thumbnail source of the new photo `r` is read for its Auto white balance. `None`: `r` has no Auto to read.
    pub(super) fn ask(&self, r: &super::job::ReadyFile) -> Option<SourceRef> {
        // (a sidecar that selects Auto without numbers needs its own Auto even when no preset brings one)
        if !self.wanted && !r.sidecar.as_ref().is_some_and(|sc| sc.selects_auto_alone()) {
            return None;
        }
        // (a sidecar that names a white balance replaces the develop settings' one, not the look's)
        let settings = self.settings_may_need_read(r);
        if !settings && !self.look_may_need_read(r) {
            return None;
        }
        let profile = if settings { self.profile_of(r) } else { self.default_profile_of(&r.info).and_then(|id| self.profiles.get(id)).cloned() };
        let infrared = self.infrared_of(&r.info, r.sidecar.as_ref(), settings);
        Some(self.source_of(r, profile, infrared, self.hot_pixels_of(r, settings)))
    }

    /// Whether a preset or sidecar may give this photo a negative conversion, sending it to the scan reader.
    pub(super) fn may_convert(&self, r: &super::job::ReadyFile) -> bool {
        self.own_negative
            || self.default_for(&r.info).is_some_and(|id| self.negative_defaults.contains(id))
            || r.sidecar.as_ref().is_some_and(|sc| sc.converts_negative())
    }

    /// Read the thumbnail source of every ready file in `items` that may end on a preset's Auto (several at once). A
    /// file whose sidecar names its own white balance does not, unless the import's preset names Auto after it, or the
    /// default preset's look (which the Before view shows) needs one. A file that does not decode has no read: the
    /// commit keeps the preset's numbers for it.
    ///
    /// A Cancel stops the decoding. A file that was to be read and was not is not imported with the preset's numbers
    /// as its Auto: it is left out of the import, not reported as a failure (what the import wrote for it, a copy or a
    /// Move's placed file and its backup, is removed), nor are the files skipped as copies of it reported as duplicates,
    /// and the result is `true`: the batch is cut short.
    pub(super) fn read(&self, items: &mut [PreparedItem], cancel: &std::sync::atomic::AtomicBool) -> bool {
        use rayon::prelude::*;
        use std::sync::atomic::Ordering::Relaxed;
        let mut asked: Vec<(usize, SourceRef, Option<SourceRef>)> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let PreparedItem::Ready(r) = it else { continue };
            // (a file that may convert a negative is read by `ScanReader`, which knows the measurement)
            if !self.may_convert(r)
                && let Some(from) = self.ask(r)
            {
                asked.push((i, from, self.ask_look(r)));
            }
        }
        if asked.is_empty() {
            return false;
        }
        // (a read is started only when no Cancel came before it; `None`: it was not). Each is measured as soon as it is
        // decoded (unless a negative may come first), so the thumbnails alive at once are those being decoded.
        let loaded: Vec<Option<Result<AutoRead, String>>> = on_read_pool(|| {
            let read_one = |(_, from, look): &(usize, SourceRef, Option<SourceRef>)| {
                (!cancel.load(Relaxed)).then(|| {
                    let mut read = AutoRead::new(from.load_source()?, false);
                    if let Some(look) = look {
                        read.read_look(look, &[]);
                    }
                    Ok(read)
                })
            };
            asked.par_iter().map(read_one).collect()
        });
        let mut cut = false;
        let mut gone = HashSet::new();
        for ((i, from, _), read) in asked.into_iter().zip(loaded) {
            let Some(slot) = items.get_mut(i) else { continue };
            match read {
                Some(Ok(mut read)) => {
                    if let PreparedItem::Ready(r) = slot {
                        self.note_profiles(r, &mut read);
                        r.auto_read = Some(read);
                    }
                }
                Some(Err(e)) => {
                    if let SourceRef::File { path, .. } = &from {
                        log::warn!("Auto white balance on imported photo {path}: {e}");
                    }
                }
                None => {
                    cut = true;
                    super::job::cancel_file(items, i, &mut gone);
                }
            }
        }
        super::job::cancel_copies(items, &gone);
        cut
    }

    /// Whether the default preset's look on a new photo like `r` names Auto: its Auto is worked out on the photo's
    /// pixels also when a sidecar has the settings' white balance.
    fn look_may_need_read(&self, r: &super::job::ReadyFile) -> bool {
        self.default_for(&r.info).is_some_and(|id| self.auto_defaults.contains(id))
    }

    /// The default preset that applies to the new photo `r` (its kind and camera).
    fn default_for(&self, info: &ProbeInfo) -> Option<&str> {
        self.defaults.preset_for(info.develops_raw(), &info.meta.camera)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::DevelopSettings;
    use lightcraft_raster::Rgb32f;

    fn thumbnail() -> (Arc<Rgb32f>, lightcraft_pipeline::SourceInfo) {
        let img = Rgb32f::from_fn(512, 341, |x, y| {
            let v = 0.05 + 0.7 * ((x * 3 + y) % 509) as f32 / 509.0;
            [v * 1.3, v * (0.9 + 0.1 * y as f32 / 341.0), v / 1.2]
        });
        let info = lightcraft_pipeline::SourceInfo { raw: true, as_shot_temp: 5200.0, as_shot_tint: 4.0, ..Default::default() };
        (Arc::new(img), info)
    }

    fn photo() -> lightcraft_catalog::Photo {
        lightcraft_catalog::Photo::new(
            lightcraft_catalog::PhotoId(1),
            lightcraft_catalog::Source::File { path: "x.dng".into() },
            "x.dng",
            "DNG",
            512,
            341,
            "2026-01-01T00:00:00",
        )
    }

    /// The measured Auto is the one the pixels give, and the read keeps no pixels.
    #[test]
    fn a_measured_read_stores_what_the_pixels_give() {
        let (full, info) = thumbnail();
        let s = crate::Session::new();
        let p = photo();
        let apply = |keep_pixels: bool| {
            let read = AutoRead::new(DecodedSource::new(full.clone(), Some(info.clone())), keep_pixels);
            let mut d = DevelopSettings::default();
            assert!(read.apply(&s, &p, &mut d));
            (read, d.wb)
        };
        let ((measured, compact), (kept, pixels)) = (apply(false), apply(true));
        assert!(!measured.has_pixels() && measured.src.image.data.is_empty() && kept.has_pixels());
        assert_eq!(compact, pixels);
        assert_ne!((pixels.temp, pixels.tint), (info.as_shot_temp, info.as_shot_tint), "the photo has an Auto of its own");
    }

    /// A negative conversion is not linear: settings that have one are not given a measured Auto.
    #[test]
    fn a_measured_read_is_not_used_for_a_negative_conversion() {
        let (full, info) = thumbnail();
        let s = crate::Session::new();
        let p = photo();
        let mut negative = DevelopSettings::default();
        negative.negative.enabled = true;
        let measured = AutoRead::new(DecodedSource::new(full.clone(), Some(info.clone())), false);
        assert!(measured.apply(&s, &p, &mut DevelopSettings::default()));
        assert!(!measured.apply(&s, &p, &mut negative.clone()));
        let whole = AutoRead::new(DecodedSource::new(full, Some(info)), true);
        assert!(whole.apply(&s, &p, &mut negative));
    }

    fn auto_preset(id: &str) -> lightcraft_develop::Preset {
        lightcraft_develop::Preset {
            id: id.into(),
            name: id.into(),
            group: "User Presets".into(),
            settings: serde_json::json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
            favorite: false,
            builtin: false,
        }
    }

    fn raw_file(preview_only: Option<&str>) -> super::super::job::ReadyFile {
        super::super::job::ReadyFile {
            path: "a.nef".into(),
            stored: "a.nef".into(),
            info: crate::media::ProbeInfo {
                kind: lightcraft_catalog::MediaKind::Raw,
                format: "NEF".into(),
                preview_only: preview_only.map(str::to_string),
                ..Default::default()
            },
            sidecar: None,
            placed: None,
            backup: None,
            input_hash: None,
            copy: None,
            generated_dng: false,
            raw_left: None,
            not_converted: None,
            written: Vec::new(),
            auto_read: None,
            scan: None,
        }
    }

    /// A raw shown from its embedded preview is a rendered file: it takes the rendered-file default preset, as
    /// [`apply_import_defaults`](super::super::defaults::apply_import_defaults) gives it.
    #[test]
    fn a_raw_shown_from_its_preview_takes_the_rendered_file_default() {
        let mut s = crate::Session::new();
        s.presets.extend([auto_preset("raw-default"), auto_preset("other-default")]);
        s.import_defaults.raw_preset = Some("raw-default".into());
        s.import_defaults.other_preset = Some("other-default".into());
        let reader = AutoReader::new(&s, &super::super::ImportOptions::default());
        assert_eq!(reader.default_for(&raw_file(None).info), Some("raw-default"));
        assert_eq!(reader.default_for(&raw_file(Some("unsupported variant")).info), Some("other-default"));
    }

    #[test]
    fn auto_reads_use_the_infrared_mode_of_each_import_setting() {
        use crate::sidecar::{DevelopPatch, SidecarData};
        use serde_json::json;

        let mut s = crate::Session::new();
        let mut default = auto_preset("raw-default");
        default.settings["infrared"] = json!(true);
        s.presets.push(default);
        s.import_defaults.raw_preset = Some("raw-default".into());
        let reader = |infrared: Option<bool>| {
            let preset = infrared.map(|infrared| {
                let mut preset = auto_preset("own-preset");
                preset.settings["infrared"] = json!(infrared);
                preset
            });
            AutoReader::new(&s, &super::super::ImportOptions { preset, ..Default::default() })
        };
        let mode = |from: Option<SourceRef>| match from {
            Some(SourceRef::File { infrared, .. }) => Some(infrared),
            _ => None,
        };
        let mut file = raw_file(None);
        assert_eq!(mode(reader(None).ask(&file)), Some(true));
        assert!(reader(None).ask_look(&file).is_none());

        let sidecar = |develop| Some(SidecarData { develop: Some(develop), ..Default::default() });
        file.sidecar = sidecar(DevelopPatch::Partial(json!({"infrared": true})));
        let stock = reader(Some(false));
        assert_eq!(mode(stock.ask(&file)), Some(false));
        assert_eq!(mode(stock.ask_look(&file)), Some(true));

        file.sidecar = sidecar(DevelopPatch::Partial(json!({"infrared": false})));
        assert_eq!(mode(reader(None).ask(&file)), Some(false));
        assert_eq!(mode(reader(None).ask_look(&file)), Some(true));
        assert_eq!(mode(reader(Some(true)).ask(&file)), Some(true));
        assert!(reader(Some(true)).ask_look(&file).is_none());

        file.sidecar = sidecar(DevelopPatch::Full(Box::default()));
        assert_eq!(mode(reader(None).ask(&file)), Some(true), "only Before needs Auto");
        assert_eq!(mode(reader(Some(true)).ask(&raw_file(Some("unsupported variant")))), Some(false));
        file.info.format = "DNG".into();
        assert_eq!(mode(reader(Some(true)).ask(&file)), Some(false));
    }

    #[test]
    fn auto_reads_use_the_requested_hot_pixel_strength() {
        use HotPixelStrength::{Aggressive, Normal, Off};
        use serde_json::json;

        let mut s = crate::Session::new();
        s.presets.push(auto_preset("raw-default"));
        s.import_defaults.raw_preset = Some("raw-default".into());
        let reader = AutoReader::new(&s, &super::super::ImportOptions::default());
        let mode = |source| match source {
            Some(SourceRef::File { hot_pixels, .. }) => Some(hot_pixels),
            _ => None,
        };
        let mut file = raw_file(None);
        file.sidecar =
            Some(SidecarData { develop: Some(DevelopPatch::Partial(json!({"detail": {"nr_outliers": "aggressive"}}))), ..Default::default() });
        assert_eq!(mode(reader.ask(&file)), Some(Aggressive));
        assert_eq!(mode(reader.ask_look(&file)), Some(Normal));
        file.sidecar = Some(SidecarData {
            develop: Some(DevelopPatch::Partial(json!({"detail": {"nr_outliers": "aggressive"}, "disabled_sections": ["detail"]}))),
            ..Default::default()
        });
        assert_eq!(mode(reader.ask(&file)), Some(Off));
        assert_eq!(mode(reader.ask_look(&file)), Some(Normal));
    }

    /// An imported camera profile that is no longer imported still replaces the fitted look in the decode.
    #[test]
    fn an_unavailable_camera_profile_still_turns_infrared_off() {
        use serde_json::json;

        let mut s = crate::Session::new();
        let mut default = auto_preset("raw-default");
        default.settings["infrared"] = json!(true);
        default.settings["profile"] = json!({"id": "dcp:gone"});
        s.presets.push(default);
        s.import_defaults.raw_preset = Some("raw-default".into());
        let mode = |reader: &AutoReader, file: &super::super::job::ReadyFile| match reader.ask(file) {
            Some(SourceRef::File { infrared, camera_profile, .. }) => Some((infrared, camera_profile.is_some())),
            _ => None,
        };
        let file = raw_file(None);
        assert_eq!(mode(&AutoReader::new(&s, &super::super::ImportOptions::default()), &file), Some((false, false)));

        let mut own = auto_preset("own-preset");
        own.settings["infrared"] = json!(true);
        own.settings["profile"] = json!({"id": "dcp:gone"});
        let reader = AutoReader::new(&s, &super::super::ImportOptions { preset: Some(own), ..Default::default() });
        assert_eq!(mode(&reader, &file), Some((false, false)));
        assert!(reader.ask_look(&file).is_none());
    }
}
