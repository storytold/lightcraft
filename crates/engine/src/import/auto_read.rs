//! The pixels an import reads for the Auto white balance of photos whose settings come from a preset.
//!
//! A preset on Auto stores the numbers of the photo it was saved from, so each new photo is given its own Auto, worked
//! out on its thumbnail source. Decoding that source is the slow part, and it runs here, in [`ImportJob::prepare`] (on
//! the import's worker); [`commit_prepared`](super::commit_prepared) only measures what was read.

use std::collections::HashMap;
use std::sync::Arc;

use super::job::PreparedItem;
use crate::media::{DecodedSource, FileLoader, SourceLevel, SourceRef};
use crate::presets::preset_brings_auto_wb;
use lightcraft_raw::dcp::DcpProfile;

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
    /// The same file read on the camera profile its import look develops with, when that is not the settings' one.
    look: Option<Box<AutoRead>>,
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
        if keep_pixels { AutoRead { src, measured: Vec::new(), look: None } } else { Self::measure(src, &[]) }
    }

    /// The Auto of `src` on the positive each of the settings `ds` gives, measured now and its pixels dropped (unless the
    /// decoder gave no facts to keep). One Auto is worked out for each distinct conversion among `ds`, and shared by the
    /// settings that have it. Each has the measurement of the scan, if there is one.
    pub(super) fn new_for(src: DecodedSource, ds: &[&lightcraft_develop::DevelopSettings]) -> Self {
        Self::measure(src, ds)
    }

    /// `ds` empty: the Auto of the source as it is.
    fn measure(src: DecodedSource, ds: &[&lightcraft_develop::DevelopSettings]) -> Self {
        let Some(info) = src.info.as_ref() else {
            return AutoRead { src, measured: Vec::new(), look: None };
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
        AutoRead { src: DecodedSource { image: empty, info: Some(info), denoised: None, camera_tone: None, ..src }, measured, look: None }
    }

    /// Store in `d`, the settings of photo `p`, the Auto white balance of this read, when it is the source they develop
    /// from (their camera profile and the photo's chosen lens are those the read was made with). `false`: it is not, and
    /// `d` is unchanged.
    pub(super) fn apply(&self, s: &crate::Session, p: &lightcraft_catalog::Photo, d: &mut lightcraft_develop::DevelopSettings) -> bool {
        self.apply_own(s, p, d) || self.look.as_ref().is_some_and(|l| l.apply_own(s, p, d))
    }

    fn apply_own(&self, s: &crate::Session, p: &lightcraft_catalog::Photo, d: &mut lightcraft_develop::DevelopSettings) -> bool {
        if !s.media.decoded_fits(&self.src, p, &d.profile.id) {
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
    negative_defaults: std::collections::HashSet<String>,
    /// The camera profile the import's own preset names.
    own_profile: Option<String>,
    /// The default presets ([`super::ImportDefaults::preset_for`]) and the camera profile each names.
    defaults: super::ImportDefaults,
    /// The default presets that name Auto (by id).
    auto_defaults: std::collections::HashSet<String>,
    default_profiles: HashMap<String, String>,
    /// The imported camera profiles those names stand for, as a decode takes them.
    profiles: HashMap<String, (String, Arc<DcpProfile>)>,
    loader: Option<FileLoader>,
}

/// The camera profile setting `preset` names.
fn profile_named(preset: &lightcraft_develop::Preset) -> Option<String> {
    preset.settings.get("profile").and_then(|p| p.get("id")).and_then(|id| id.as_str()).map(str::to_string)
}

impl AutoReader {
    pub(super) fn new(s: &crate::Session, opts: &super::ImportOptions) -> Self {
        let own_preset = opts.preset.as_ref().is_some_and(preset_brings_auto_wb);
        let wanted = own_preset || super::defaults::defaults_bring_auto_wb(&s.import_defaults, &s.presets);
        let mut reader = AutoReader {
            wanted,
            own_preset,
            own_negative: false,
            negative_defaults: Default::default(),
            own_profile: None,
            defaults: super::ImportDefaults::default(),
            auto_defaults: Default::default(),
            default_profiles: HashMap::new(),
            profiles: s.media.camera_profiles_by_id(),
            loader: s.media.file_loader.clone(),
        };
        // (also when no preset names Auto: a sidecar that selects Auto without numbers is read on the profile and
        // conversion the presets give the photo)
        let d = &s.import_defaults;
        let default_ids =
            [d.raw_preset.as_deref(), d.other_preset.as_deref()].into_iter().chain(d.cameras.iter().map(|c| c.preset.as_deref())).flatten();
        let in_play: Vec<&lightcraft_develop::Preset> =
            opts.preset.iter().chain(default_ids.filter_map(|id| s.presets.iter().find(|p| p.id == id))).collect();
        reader.own_negative = opts.preset.as_ref().is_some_and(|p| p.settings.get("negative").is_some());
        reader.negative_defaults = in_play.iter().filter(|p| p.settings.get("negative").is_some()).map(|p| p.id.clone()).collect();
        reader.own_profile = opts.preset.as_ref().and_then(profile_named);
        reader.defaults = d.clone();
        reader.auto_defaults = in_play.iter().filter(|p| preset_brings_auto_wb(p)).map(|p| p.id.clone()).collect();
        for p in &in_play {
            if let Some(id) = profile_named(p) {
                reader.default_profiles.insert(p.id.clone(), id);
            }
        }
        reader
    }

    /// The imported camera profile the settings of the new photo `r` develop with: the import's own preset's, else its
    /// sidecar's, else its default preset's (the order the commit applies them in).
    fn profile_of(&self, r: &super::job::ReadyFile) -> Option<(String, Arc<DcpProfile>)> {
        let sidecar = r.sidecar.as_ref().and_then(|sc| match sc.develop.as_ref()? {
            crate::sidecar::DevelopPatch::Full(d) => Some(d.profile.id.as_str()),
            crate::sidecar::DevelopPatch::Partial(v) => v.get("profile")?.get("id")?.as_str(),
        });
        let id = self.own_profile.as_deref().or(sidecar).or_else(|| self.default_profile_of(r))?;
        self.profiles.get(id).cloned()
    }

    /// The imported camera profile the default preset that applies to `r` names: the one its import look develops with.
    fn default_profile_of(&self, r: &super::job::ReadyFile) -> Option<&str> {
        self.default_profiles.get(self.default_for(r)?).map(String::as_str)
    }

    /// How the thumbnail source `r`'s import look develops from is read, when that needs a read of its own: the look
    /// names Auto and another camera profile than the settings do. `None`: the settings' read serves it.
    fn ask_look(&self, r: &super::job::ReadyFile) -> Option<SourceRef> {
        if !self.look_may_need_read(r) || !self.settings_may_need_read(r) {
            return None;
        }
        let look = self.default_profile_of(r).and_then(|id| self.profiles.get(id)).cloned();
        (look.as_ref().map(|p| &p.0) != self.profile_of(r).as_ref().map(|p| &p.0)).then(|| self.source_of(r, look))
    }

    /// Whether the settings of the new photo `r` may end on an Auto a read has to work out: the import's preset names
    /// it, or its sidecar states no white balance for a preset to replace and either the default preset that applies
    /// to the file names Auto or the sidecar selects Auto without numbers.
    fn settings_may_need_read(&self, r: &super::job::ReadyFile) -> bool {
        self.own_preset
            || (!r.sidecar.as_ref().is_some_and(|sc| sc.names_wb())
                && (self.look_may_need_read(r) || r.sidecar.as_ref().is_some_and(|sc| sc.selects_auto_alone())))
    }

    /// The thumbnail source of `r` decoded with `camera_profile`.
    fn source_of(&self, r: &super::job::ReadyFile, camera_profile: Option<(String, Arc<DcpProfile>)>) -> SourceRef {
        SourceRef::File {
            path: r.stored.clone(),
            max_edge: SourceLevel::Thumb.max_edge(),
            loader: self.loader.clone(),
            fallback: None,
            denoise: None,
            camera_profile,
            outliers: r.info.kind == lightcraft_catalog::MediaKind::Raw,
            lens: None,
            // (on as imported when the file has a CA map, `Photo::camera_defaults`; without one it asks for nothing)
            sony_ca: r.info.kind == lightcraft_catalog::MediaKind::Raw,
            reduced: None,
        }
    }

    /// How the thumbnail source of the new photo `r` is read for its Auto white balance, and whether its settings may
    /// convert a negative (from the import's preset, the default preset that applies to it, or its sidecar), so that the
    /// Auto is worked out on the positive once the scan is measured. `None`: `r` has no Auto to read.
    pub(super) fn ask(&self, r: &super::job::ReadyFile) -> Option<(SourceRef, bool)> {
        // (a sidecar that selects Auto without numbers needs its own Auto even when no preset brings one)
        if !self.wanted && !r.sidecar.as_ref().is_some_and(|sc| sc.selects_auto_alone()) {
            return None;
        }
        // (a sidecar that names a white balance replaces the develop settings' one, not the look's)
        let settings = self.settings_may_need_read(r);
        if !settings && !self.look_may_need_read(r) {
            return None;
        }
        let profile = if settings { self.profile_of(r) } else { self.default_profile_of(r).and_then(|id| self.profiles.get(id)).cloned() };
        let from = self.source_of(r, profile);
        let converts = self.own_negative
            || self.default_for(r).is_some_and(|id| self.negative_defaults.contains(id))
            || r.sidecar.as_ref().is_some_and(|sc| sc.converts_negative());
        Some((from, converts))
    }

    /// Read the thumbnail source of every ready file in `items` that may end on a preset's Auto (several at once). A
    /// file whose sidecar names its own white balance does not, unless the import's preset names Auto after it, or the
    /// default preset's look (which the Before view shows) needs one. A file that does not decode has no read: the
    /// commit keeps the preset's numbers for it.
    ///
    /// A Cancel stops the decoding. A file that was to be read and was not is not imported with the preset's numbers
    /// as its Auto: it is left out of the import, not reported as a failure (its copy, if a Move placed one, is rolled back), and the result is
    /// `true`: the batch is cut short.
    pub(super) fn read(&self, items: &mut [PreparedItem], cancel: &std::sync::atomic::AtomicBool) -> bool {
        use rayon::prelude::*;
        use std::sync::atomic::Ordering::Relaxed;
        let mut asked: Vec<(usize, SourceRef, Option<SourceRef>)> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let PreparedItem::Ready(r) = it else { continue };
            // (a file that may convert a negative is read by `ScanReader`, which knows the measurement)
            if let Some((from, false)) = self.ask(r) {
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
                    // (the look's read is only that: its failure leaves the look on the preset's numbers)
                    read.look = look.as_ref().and_then(|l| l.load_source().ok()).map(|src| Box::new(AutoRead::new(src, false)));
                    Ok(read)
                })
            };
            asked.par_iter().map(read_one).collect()
        });
        let mut cut = false;
        for ((i, from, _), read) in asked.into_iter().zip(loaded) {
            let Some(slot) = items.get_mut(i) else { continue };
            match read {
                Some(Ok(read)) => {
                    if let PreparedItem::Ready(r) = slot {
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
                    if let PreparedItem::Ready(r) = std::mem::replace(slot, PreparedItem::Cancelled) {
                        r.undo_disk();
                    }
                }
            }
        }
        cut
    }

    /// Whether the default preset's look on a new photo like `r` names Auto: its Auto is worked out on the photo's
    /// pixels also when a sidecar has the settings' white balance.
    fn look_may_need_read(&self, r: &super::job::ReadyFile) -> bool {
        self.default_for(r).is_some_and(|id| self.auto_defaults.contains(id))
    }

    /// The default preset that applies to the new photo `r` (its kind and camera).
    fn default_for(&self, r: &super::job::ReadyFile) -> Option<&str> {
        self.defaults.preset_for(r.info.develops_raw(), &r.info.meta.camera)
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

    /// A raw shown from its embedded preview is a rendered file: it takes the rendered-file default preset, as
    /// [`apply_import_defaults`](super::super::defaults::apply_import_defaults) gives it.
    #[test]
    fn a_raw_shown_from_its_preview_takes_the_rendered_file_default() {
        let preset = |id: &str| lightcraft_develop::Preset {
            id: id.into(),
            name: id.into(),
            group: "User Presets".into(),
            settings: serde_json::json!({"wb": {"mode": "auto", "temp": 3000.0, "tint": 40.0, "scale": "kelvin"}}),
            favorite: false,
            builtin: false,
        };
        let mut s = crate::Session::new();
        s.presets.extend([preset("raw-default"), preset("other-default")]);
        s.import_defaults.raw_preset = Some("raw-default".into());
        s.import_defaults.other_preset = Some("other-default".into());
        let reader = AutoReader::new(&s, &super::super::ImportOptions::default());
        let file = |preview_only: Option<&str>| super::super::job::ReadyFile {
            path: "a.nef".into(),
            stored: "a.nef".into(),
            info: crate::media::ProbeInfo {
                kind: lightcraft_catalog::MediaKind::Raw,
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
            written: Vec::new(),
            auto_read: None,
            scan: None,
        };
        assert_eq!(reader.default_for(&file(None)), Some("raw-default"));
        assert_eq!(reader.default_for(&file(Some("unsupported variant"))), Some("other-default"));
    }
}
